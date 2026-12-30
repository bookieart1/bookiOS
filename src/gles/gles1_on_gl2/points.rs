//! Desktop fallback for OES_point_size_array on the compatibility context.
//! Read the current array at draw time. Never dereference guest addresses
//! outside Mem. Buffer offsets refer to the binding at pointer definition.
use super::*;

pub(super) const ARRAY: GLenum = 0x8b9c;
pub(super) const POINTER: GLenum = 0x898c;

#[derive(Clone, Copy)]
pub(super) struct Sizes {
    pub enabled: bool,
    pub format: GLenum,
    pub stride: GLsizei,
    pub pointer: usize,
    pub buffer: GLuint,
}
impl Default for Sizes {
    fn default() -> Self {
        Self {
            enabled: false,
            format: gl21::FLOAT,
            stride: 0,
            pointer: 0,
            buffer: 0,
        }
    }
}
impl Sizes {
    pub fn param(&self, name: GLenum) -> Option<i32> {
        match name {
            ARRAY => Some(self.enabled as i32),
            0x898a => Some(self.format as i32),
            0x898b => Some(self.stride),
            0x8b9f => Some(self.buffer as i32),
            _ => None,
        }
    }
}

// Reading only the bounded span also avoids keeping the GL buffer mapped
// while the driver consumes the guest's other vertex attributes.
pub(super) unsafe fn bytes(
    mem: Option<&crate::mem::Mem>,
    target: GLenum,
    buffer: GLuint,
    ptr: usize,
    start: usize,
    length: usize,
) -> Option<Vec<u8>> {
    let offset = ptr.checked_add(start)?;
    let end = offset.checked_add(length)?;
    if buffer == 0 {
        if ptr == 0 {
            return None;
        }
        let m = mem?;
        let base = m.host_ptr_to_guest_ptr((ptr as *const u8).cast()).to_bits();
        let addr = base.checked_add(start.try_into().ok()?)?;
        addr.checked_add(length.try_into().ok()?)?;
        return Some(
            m.bytes_at(crate::mem::ConstPtr::<u8>::from_bits(addr), length as u32)
                .to_vec(),
        );
    }
    let mut old = 0;
    gl21::GetIntegerv(
        if target == gl21::ARRAY_BUFFER {
            gl21::ARRAY_BUFFER_BINDING
        } else {
            gl21::ELEMENT_ARRAY_BUFFER_BINDING
        },
        &mut old,
    );
    if old as u32 != buffer {
        gl21::BindBuffer(target, buffer);
    }
    let mut capacity = 0;
    gl21::GetBufferParameteriv(target, gl21::BUFFER_SIZE, &mut capacity);
    let result = if capacity >= 0 && end <= capacity as usize {
        let mut data = vec![0u8; length];
        gl21::GetBufferSubData(target, offset as _, length as _, data.as_mut_ptr().cast());
        Some(data)
    } else {
        None
    };
    if old as u32 != buffer {
        gl21::BindBuffer(target, old as u32);
    }
    result
}

impl GLES1OnGL2<'_> {
    pub(super) unsafe fn draw_points(
        &mut self,
        mem: Option<&crate::mem::Mem>,
        first: i32,
        count: i32,
        indices: Option<(GLenum, usize)>,
    ) {
        if first < 0 || count < 0 || first.checked_add(count).is_none() {
            self.state.pending_error.get_or_insert(gl21::INVALID_VALUE);
            return;
        }
        if count == 0 {
            return;
        }
        let mut saved = 0f32;
        gl21::GetFloatv(gl21::POINT_SIZE, &mut saved);
        let sizes = self.state.point_sizes;
        let stride = if sizes.stride == 0 {
            4
        } else {
            sizes.stride as usize
        };
        let mut index_buf = 0;
        if indices.is_some() {
            gl21::GetIntegerv(gl21::ELEMENT_ARRAY_BUFFER_BINDING, &mut index_buf);
        }
        // Bound temporary storage even for large point clouds and sparse indices.
        let mut done = 0usize;
        let ok = (|| -> Option<()> {
            while done < count as usize {
                let n = (count as usize - done).min(1024);
                let ids: Vec<usize> = if let Some((ty, ptr)) = indices {
                    let w = match ty {
                        gl21::UNSIGNED_BYTE => 1,
                        gl21::UNSIGNED_SHORT => 2,
                        _ => return None,
                    };
                    bytes(
                        mem,
                        gl21::ELEMENT_ARRAY_BUFFER,
                        index_buf as _,
                        ptr,
                        done * w,
                        n * w,
                    )?
                    .chunks_exact(w)
                    .map(|b| {
                        if w == 1 {
                            b[0] as usize
                        } else {
                            u16::from_le_bytes([b[0], b[1]]) as usize
                        }
                    })
                    .collect()
                } else {
                    (first as usize + done..first as usize + done + n).collect()
                };
                let mut part = &ids[..];
                while !part.is_empty() {
                    let lo = *part.iter().min()?;
                    let hi = *part.iter().max()?;
                    let span = (hi - lo).checked_mul(stride)?.checked_add(4)?;
                    let (base, len, used) = if span > 1024 * 1024 {
                        (part[0], 4, 1)
                    } else {
                        (lo, span, part.len())
                    };
                    let data = bytes(
                        mem,
                        gl21::ARRAY_BUFFER,
                        sizes.buffer,
                        sizes.pointer,
                        base.checked_mul(stride)?,
                        len,
                    )?;
                    for &id in &part[..used] {
                        let offset = (id - base) * stride;
                        let word = data[offset..offset + 4].try_into().ok()?;
                        let size = if sizes.format == gles11::FIXED {
                            fixed_to_float(i32::from_le_bytes(word))
                        } else {
                            f32::from_le_bytes(word)
                        };
                        if size.is_finite() && size > 0.0 {
                            gl21::PointSize(size);
                            let backup = self.translate_fixed_point_arrays(id as _, 1);
                            gl21::DrawArrays(gl21::POINTS, id as _, 1);
                            self.restore_fixed_point_arrays(backup);
                        }
                    }
                    part = &part[used..];
                }
                done += n;
            }
            Some(())
        })();
        gl21::PointSize(saved);
        if ok.is_none() {
            self.state
                .pending_error
                .get_or_insert(gl21::INVALID_OPERATION);
        }
    }
}

// Read actual bindings, so invalid binds leave both kinds of array state
// untouched. Querying the binding does not consume guest errors.
pub(super) unsafe fn active_array() -> GLuint {
    let mut name = 0;
    gl21::GetIntegerv(0x85b5, &mut name);
    name as GLuint
}
impl GLES1OnGL2<'_> {
    pub(super) unsafe fn switch_point_array(&mut self, old: GLuint) {
        let next = active_array();
        if next != old {
            self.state.palette.switch(old,next);
            if self.state.byte_vertex {
                self.state.inactive_byte.insert(old);
            } else {
                self.state.inactive_byte.remove(&old);
            }
            self.state.byte_vertex = self.state.inactive_byte.remove(&next);
            self.state
                .inactive_sizes
                .insert(old, self.state.point_sizes);
            self.state.point_sizes = self.state.inactive_sizes.remove(&next).unwrap_or_default();
        }
    }
}
