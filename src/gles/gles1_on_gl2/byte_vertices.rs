// Desktop GL 2.1 cannot consume signed byte positions or UVs directly.
use super::*;

fn expand(data: &[u8], size: usize, stride: usize, end: usize) -> Option<Vec<f32>> {
    let mut out = Vec::with_capacity(end.checked_mul(size)?);
    for index in 0..end {
        let start = index.checked_mul(stride)?;
        out.extend(
            data.get(start..start.checked_add(size)?)?
                .iter()
                .map(|&b| b as i8 as f32),
        );
    }
    Some(out)
}

impl GLES1OnGL2<'_> {
    pub(super) unsafe fn draw_byte_vertices(
        &mut self,
        mem: &crate::mem::Mem,
        mode: GLenum,
        first: GLint,
        count: GLsizei,
        indices: Option<(GLenum, usize)>,
    ) -> Option<()> {
        let get = |p| {
            let mut v = 0;
            gl21::GetIntegerv(p, &mut v);
            v
        };
        if count == 0 {
            return Some(());
        }
        if count < 0 || first < 0 {
            self.state.pending_error.get_or_insert(gl21::INVALID_VALUE);
            return Some(());
        }
        let end = if let Some((kind, offset)) = indices {
            let unit = match kind {
                gl21::UNSIGNED_BYTE => 1,
                gl21::UNSIGNED_SHORT => 2,
                _ => {
                    self.state.pending_error.get_or_insert(gl21::INVALID_ENUM);
                    return Some(());
                }
            };
            let length = (count as usize).checked_mul(unit)?;
            if length > 16 << 20 {
                return None;
            }
            let ids = points::bytes(
                Some(mem),
                gl21::ELEMENT_ARRAY_BUFFER,
                get(gl21::ELEMENT_ARRAY_BUFFER_BINDING) as _,
                offset,
                0,
                length,
            )?;
            ids.chunks_exact(unit)
                .map(|v| {
                    if unit == 1 {
                        v[0] as usize
                    } else {
                        u16::from_le_bytes([v[0], v[1]]) as usize
                    }
                })
                .max()?
                + 1
        } else {
            first.checked_add(count)? as usize
        };
        let prepare = |texture: bool| {
            let size = get(if texture {
                gl21::TEXTURE_COORD_ARRAY_SIZE
            } else {
                gl21::VERTEX_ARRAY_SIZE
            }) as usize;
            let stride = get(if texture {
                gl21::TEXTURE_COORD_ARRAY_STRIDE
            } else {
                gl21::VERTEX_ARRAY_STRIDE
            });
            let step = if stride == 0 { size } else { stride as usize };
            let span = (end - 1).checked_mul(step)?.checked_add(size)?;
            if span > 16 << 20 || end > 1 << 20 || !(2..=4).contains(&size) {
                return None;
            }
            let mut pointer: *mut GLvoid = std::ptr::null_mut();
            gl21::GetPointerv(
                if texture {
                    gl21::TEXTURE_COORD_ARRAY_POINTER
                } else {
                    gl21::VERTEX_ARRAY_POINTER
                },
                &mut pointer,
            );
            let buffer = get(if texture {
                gl21::TEXTURE_COORD_ARRAY_BUFFER_BINDING
            } else {
                gl21::VERTEX_ARRAY_BUFFER_BINDING
            }) as GLuint;
            let data = points::bytes(Some(mem), gl21::ARRAY_BUFFER, buffer, pointer as _, 0, span)?;
            let vertices = expand(&data, size, step, end)?;
            Some((size as GLint, stride, pointer, buffer, vertices))
        };
        // Stage all arrays before replacing any pointers. Restore the client
        // unit even if a later array fails bounds validation.
        let mut arrays = Vec::new();
        if self.state.byte_vertex {
            arrays.push((None, prepare(false)?));
        }
        let original = get(gl21::CLIENT_ACTIVE_TEXTURE) as GLenum;
        for &unit in &self.state.byte_texcoords {
            gl21::ClientActiveTexture(unit);
            if gl21::IsEnabled(gl21::TEXTURE_COORD_ARRAY) != gl21::FALSE {
                let uv = prepare(true);
                gl21::ClientActiveTexture(original);
                arrays.push((Some(unit), uv?));
            } else {
                gl21::ClientActiveTexture(original);
            }
        }
        let previous = get(gl21::ARRAY_BUFFER_BINDING) as GLuint;
        gl21::BindBuffer(gl21::ARRAY_BUFFER, 0);
        for (unit, (size, _, _, _, values)) in &arrays {
            if let Some(unit) = unit {
                gl21::ClientActiveTexture(*unit);
                gl21::TexCoordPointer(*size, gl21::FLOAT, 0, values.as_ptr().cast());
            } else {
                gl21::VertexPointer(*size, gl21::FLOAT, 0, values.as_ptr().cast());
            }
        }
        gl21::ClientActiveTexture(original);
        gl21::BindBuffer(gl21::ARRAY_BUFFER, previous);
        if mode == gl21::POINTS && self.state.point_sizes.enabled {
            self.draw_points(Some(mem), first, count, indices);
        } else if let Some((kind, offset)) = indices {
            self.DrawElements(mode, count, kind, offset as _);
        } else {
            self.DrawArrays(mode, first, count);
        }
        for (unit, (size, stride, pointer, buffer, _)) in &arrays {
            gl21::BindBuffer(gl21::ARRAY_BUFFER, *buffer);
            if let Some(unit) = unit {
                gl21::ClientActiveTexture(*unit);
                gl21::TexCoordPointer(*size, gl21::FLOAT, *stride, *pointer);
            } else {
                gl21::VertexPointer(*size, gl21::FLOAT, *stride, *pointer);
            }
        }
        gl21::ClientActiveTexture(original);
        gl21::BindBuffer(gl21::ARRAY_BUFFER, previous);
        Some(())
    }
}

#[test]
fn phase28_byte_uvs_preserve_overlapping_stride() {
    assert_eq!(
        expand(&[255, 0, 1, 127], 2, 1, 3).unwrap(),
        [-1., 0., 0., 1., 1., 127.]
    );
    assert!(expand(&[255, 0, 1], 2, 1, 3).is_none());
}

#[test]
fn phase28_byte_positions_preserve_sign_stride_and_indices() {
    assert_eq!(
        expand(&[128, 0, 127, 44, 255, 2, 3], 3, 4, 2).unwrap(),
        [-128., 0., 127., -1., 2., 3.]
    );
    assert_eq!(
        expand(&[0, 1, 255, 128], 2, 2, 2).unwrap(),
        [0., 1., -1., -128.]
    );
    assert_eq!(expand(&[0, 1, 2], 2, 2, 2), None);
}
