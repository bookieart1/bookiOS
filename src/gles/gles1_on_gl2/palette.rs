//! Windows lab. Emulate OES_matrix_palette in eye space, before projection.
//! https://registry.khronos.org/OpenGL/extensions/OES/OES_matrix_palette.txt
use super::*;
type Matrix = [f32; 16];
const ID: Matrix = [
    1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.,
];
const LIMIT: usize = 32;
const UNITS: i32 = 4;

#[derive(Clone, Copy, Default)]
pub(super) struct Array {
    enabled: bool,
    size: i32,
    kind: u32,
    stride: i32,
    ptr: usize,
    buffer: u32,
}
#[derive(Clone, Copy)]
pub(super) struct Inputs {
    index: Array,
    weight: Array,
}
impl Default for Inputs {
    fn default() -> Self {
        Self {
            index: Array {
                kind: gl21::UNSIGNED_BYTE,
                ..Default::default()
            },
            weight: Array {
                kind: gl21::FLOAT,
                ..Default::default()
            },
        }
    }
}
pub(super) struct Palette {
    pub enabled: bool,
    pub editing: bool,
    pub current: usize,
    pub matrices: [Matrix; LIMIT],
    pub inputs: Inputs,
    pub inactive: std::collections::HashMap<GLuint, Inputs>,
    traced: bool,
}
impl Default for Palette {
    fn default() -> Self {
        Self {
            enabled: false,
            editing: false,
            current: 0,
            matrices: [ID; LIMIT],
            inputs: Default::default(),
            inactive: Default::default(),
            traced: false,
        }
    }
}
impl Palette {
    pub fn param(&self, name: GLenum) -> Option<i32> {
        let Inputs {
            index: i,
            weight: w,
        } = self.inputs;
        Some(match name {
            0x8840 => self.enabled as _,
            0x8842 => LIMIT as _,
            0x86a4 => UNITS,
            0x8843 => self.current as _,
            gl21::MATRIX_MODE if self.editing => 0x8840,
            0x8844 => i.enabled as _,
            0x8846 => i.size,
            0x8847 => i.kind as _,
            0x8848 => i.stride,
            0x8b9e => i.buffer as _,
            0x86ad => w.enabled as _,
            0x86ab => w.size,
            0x86a9 => w.kind as _,
            0x86aa => w.stride,
            0x889e => w.buffer as _,
            _ => return None,
        })
    }
    pub fn pointer(&self, p: GLenum) -> Option<usize> {
        match p {
            0x8849 => Some(self.inputs.index.ptr),
            0x86ac => Some(self.inputs.weight.ptr),
            _ => None,
        }
    }
    pub fn switch(&mut self, old: u32, next: u32) {
        self.inactive.insert(old, self.inputs);
        self.inputs = self.inactive.remove(&next).unwrap_or_default();
    }
    pub fn client(&mut self, cap: u32, on: bool) -> bool {
        match cap {
            0x8844 => self.inputs.index.enabled = on,
            0x86ad => self.inputs.weight.enabled = on,
            _ => return false,
        }
        true
    }
    // Execute the same desktop matrix operation, temporarily substituting
    // this slot. No use of GL stack space even with a full modelview stack.
    pub unsafe fn modify(&mut self, op: impl FnOnce()) {
        if !self.editing {
            return op();
        }
        let mode = int(gl21::MATRIX_MODE);
        let mut old = ID;
        gl21::GetFloatv(gl21::MODELVIEW_MATRIX, old.as_mut_ptr());
        gl21::MatrixMode(gl21::MODELVIEW);
        let slot = &mut self.matrices[self.current];
        gl21::LoadMatrixf(slot.as_ptr());
        op();
        gl21::GetFloatv(gl21::MODELVIEW_MATRIX, slot.as_mut_ptr());
        gl21::LoadMatrixf(old.as_ptr());
        gl21::MatrixMode(mode);
    }
}
unsafe fn int(p: u32) -> u32 {
    let mut v = 0;
    gl21::GetIntegerv(p, &mut v);
    v as _
}
struct Stream {
    data: Vec<u8>,
    kind: u32,
    step: usize,
    size: usize,
}
impl Array {
    unsafe fn stream(self, mem: &crate::mem::Mem, begin: usize, end: usize) -> Option<Stream> {
        let unit = match self.kind {
            gl21::UNSIGNED_BYTE | gl21::BYTE => 1,
            gl21::SHORT => 2,
            gl21::FLOAT | gles11::FIXED => 4,
            _ => return None,
        };
        if !(1..=4).contains(&self.size) || self.stride < 0 {
            return None;
        }
        let size = self.size as usize;
        let step = if self.stride == 0 {
            size * unit
        } else {
            self.stride as usize
        };
        let len = (end - begin - 1)
            .checked_mul(step)?
            .checked_add(size * unit)?;
        if len > 16 << 20 {
            return None;
        }
        let data = points::bytes(
            Some(mem),
            gl21::ARRAY_BUFFER,
            self.buffer,
            self.ptr,
            begin.checked_mul(step)?,
            len,
        )?;
        Some(Stream {
            data,
            kind: self.kind,
            step,
            size,
        })
    }
    unsafe fn capture(normal: bool) -> Self {
        let info = &ARRAYS[if normal { 1 } else { 3 }];
        let mut ptr = std::ptr::null_mut::<GLvoid>();
        gl21::GetPointerv(info.pointer, &mut ptr);
        Self {
            enabled: gl21::IsEnabled(info.name) != 0,
            size: if normal {
                3
            } else {
                int(gl21::VERTEX_ARRAY_SIZE) as _
            },
            kind: int(if normal {
                gl21::NORMAL_ARRAY_TYPE
            } else {
                gl21::VERTEX_ARRAY_TYPE
            }),
            stride: int(info.stride) as _,
            ptr: ptr as _,
            buffer: int(info.buffer_binding),
        }
    }
}
impl Stream {
    fn vector(&self, id: usize, normal: bool) -> [f32; 4] {
        let mut out = [0., 0., 0., 1.];
        let b = &self.data[id * self.step..];
        for (j, x) in out[..self.size].iter_mut().enumerate() {
            *x = match self.kind {
                gl21::BYTE => {
                    let v = b[j] as i8 as f32;
                    if normal {
                        ((2. * v) + 1.) / 255.
                    } else {
                        v
                    }
                }
                gl21::SHORT => {
                    let v = i16::from_le_bytes(b[j * 2..j * 2 + 2].try_into().unwrap()) as f32;
                    if normal {
                        ((2. * v) + 1.) / 65535.
                    } else {
                        v
                    }
                }
                gles11::FIXED => {
                    fixed_to_float(i32::from_le_bytes(b[j * 4..j * 4 + 4].try_into().unwrap()))
                }
                gl21::FLOAT => f32::from_le_bytes(b[j * 4..j * 4 + 4].try_into().unwrap()),
                _ => unreachable!(),
            }
        }
        out
    }
}
// Multiply by the inverse transpose of the blended linear transform.
// A singular matrix has no well-defined normal.
fn normal(m: &Matrix, n: [f32; 4]) -> [f32; 3] {
    let [a, b, c, _, d, e, f, _, g, h, i, _, ..] = *m;
    let u = [e * i - h * f, g * f - d * i, d * h - g * e];
    let v = [h * c - b * i, a * i - g * c, g * b - a * h];
    let w = [b * f - e * c, d * c - a * f, a * e - d * b];
    let det = a * u[0] + b * u[1] + c * u[2];
    if det == 0. {
        return [0.; 3];
    }
    std::array::from_fn(|j| (u[j] * n[0] + v[j] * n[1] + w[j] * n[2]) / det)
}
fn blend(mats: &[Matrix], idx: &[u8], weight: [f32; 4]) -> Option<Matrix> {
    let mut m = [0.; 16];
    for (&id, w) in idx.iter().zip(weight) {
        if w == 0. {
            continue;
        }
        for (x, y) in m.iter_mut().zip(mats.get(id as usize)?) {
            *x += w * y;
        }
    }
    Some(m)
}
fn point(m: &Matrix, v: [f32; 4]) -> [f32; 4] {
    std::array::from_fn(|j| m[j] * v[0] + m[4 + j] * v[1] + m[8 + j] * v[2] + m[12 + j] * v[3])
}
impl GLES1OnGL2<'_> {
    pub(super) unsafe fn define_input(
        &mut self,
        index: bool,
        size: i32,
        kind: u32,
        stride: i32,
        pointer: *const GLvoid,
    ) {
        if !(1..=UNITS).contains(&size) || stride < 0 {
            self.state.pending_error.get_or_insert(gl21::INVALID_VALUE);
            return;
        }
        if !(if index {
            kind == gl21::UNSIGNED_BYTE
        } else {
            kind == gl21::FLOAT || kind == gles11::FIXED
        }) {
            self.state.pending_error.get_or_insert(gl21::INVALID_ENUM);
            return;
        }
        let input = &mut self.state.palette.inputs;
        let dst = if index {
            &mut input.index
        } else {
            &mut input.weight
        };
        *dst = Array {
            enabled: dst.enabled,
            size,
            kind,
            stride,
            ptr: pointer as _,
            buffer: int(gl21::ARRAY_BUFFER_BINDING),
        };
    }
    pub(super) unsafe fn draw_skin(
        &mut self,
        mem: &crate::mem::Mem,
        mode: u32,
        first: i32,
        count: i32,
        indices: Option<(u32, usize)>,
    ) -> Option<()> {
        if first < 0 || count < 0 || first.checked_add(count).is_none() {
            self.state.pending_error.get_or_insert(gl21::INVALID_VALUE);
            return Some(());
        }
        if count == 0 {
            return Some(());
        }
        let Inputs { index, weight } = self.state.palette.inputs;
        if !index.enabled || !weight.enabled || index.size == 0 || weight.size != index.size {
            return Some(());
        }
        let pos = Array::capture(false);
        if !pos.enabled {
            return Some(());
        }
        let norm = Array::capture(true);
        let mut begin = first as usize;
        let mut end = begin + count as usize;
        let mut used = Vec::new();
        if let Some((kind, offset)) = indices {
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
            let data = points::bytes(
                Some(mem),
                gl21::ELEMENT_ARRAY_BUFFER,
                int(gl21::ELEMENT_ARRAY_BUFFER_BINDING),
                offset,
                0,
                length,
            )?;
            begin = usize::MAX;
            end = 0;
            for entry in data.chunks_exact(unit) {
                let id = if unit == 1 {
                    entry[0] as usize
                } else {
                    u16::from_le_bytes([entry[0], entry[1]]) as usize
                };
                if used.len() <= id {
                    used.resize(id + 1, false);
                }
                used[id] = true;
                begin = begin.min(id);
                end = end.max(id + 1);
            }
        }
        if end > 1 << 20 {
            return None;
        }
        let fix = self.state.pointer_is_fixed_point;
        let mut src = pos;
        if self.state.byte_vertex {
            src.kind = gl21::BYTE;
        } else if fix[3] {
            src.kind = gles11::FIXED;
        }
        let positions = src.stream(mem, begin, end)?;
        let ids = index.stream(mem, begin, end)?;
        let weights = weight.stream(mem, begin, end)?;
        let mut vertices = vec![[0.; 4]; end];
        let mut normals = Vec::new();
        let ns = if norm.enabled {
            normals.resize(end, [0.; 3]);
            let mut src = norm;
            if fix[1] {
                src.kind = gles11::FIXED;
            }
            Some(src.stream(mem, begin, end)?)
        } else {
            None
        };
        for i in begin..end {
            if !used.is_empty() && !used[i] {
                continue;
            }
            let j = i - begin;
            let o = j * ids.step;
            let m = blend(
                &self.state.palette.matrices,
                &ids.data[o..o + ids.size],
                weights.vector(j, false),
            )?;
            vertices[i] = point(&m, positions.vector(j, false));
            if let Some(n) = &ns {
                normals[i] = normal(&m, n.vector(j, true));
            }
        }
        if !self.state.palette.traced {
            log!(
                "Software palette draw: {} vertices, {} influences, normals {}",
                end - begin,
                index.size,
                norm.enabled
            );
            self.state.palette.traced = true;
        }
        // The vertex and normal data are already in eye space. Leave the
        // guest's projection, textures, index stream and draw order alone.
        let old = int(gl21::ARRAY_BUFFER_BINDING);
        let matrix_mode = int(gl21::MATRIX_MODE);
        let mut saved = ID;
        gl21::GetFloatv(gl21::MODELVIEW_MATRIX, saved.as_mut_ptr());
        gl21::MatrixMode(gl21::MODELVIEW);
        gl21::LoadIdentity();
        let mut stream = 0;
        #[cfg(windows)]
        // Keep CPU-skinned geometry in driver-owned storage for the draw.
        // Some Windows drivers stall or flash stale triangles with client arrays.
        if !crate::phase1::probe("depthBase") && mode != gl21::POINTS {
            gl21::GenBuffers(1, &mut stream);
        }
        gl21::BindBuffer(gl21::ARRAY_BUFFER, stream);
        if stream != 0 {
            let size = std::mem::size_of_val(vertices.as_slice()) as isize;
            let extra = std::mem::size_of_val(normals.as_slice()) as isize;
            gl21::BufferData(gl21::ARRAY_BUFFER, size + extra, std::ptr::null(), gl21::STREAM_DRAW);
            gl21::BufferSubData(gl21::ARRAY_BUFFER, 0, size, vertices.as_ptr().cast());
            gl21::VertexPointer(4, gl21::FLOAT, 0, std::ptr::null());
            if norm.enabled {
                gl21::BufferSubData(gl21::ARRAY_BUFFER, size, extra, normals.as_ptr().cast());
                gl21::NormalPointer(gl21::FLOAT, 0, size as _);
            }
        } else {
            gl21::VertexPointer(4, gl21::FLOAT, 0, vertices.as_ptr().cast());
            if norm.enabled {
                gl21::NormalPointer(gl21::FLOAT, 0, normals.as_ptr().cast());
            }
        }
        gl21::BindBuffer(gl21::ARRAY_BUFFER, old);
        self.state.pointer_is_fixed_point[3] = false;
        self.state.pointer_is_fixed_point[1] = false;
        if mode == gl21::POINTS && self.state.point_sizes.enabled {
            self.draw_points(Some(mem), first, count, indices);
        } else if let Some((kind, addr)) = indices {
            self.DrawElements(mode, count, kind, addr as _);
        } else {
            self.DrawArrays(mode, first, count);
        }
        self.state.pointer_is_fixed_point = fix;
        gl21::BindBuffer(gl21::ARRAY_BUFFER, pos.buffer);
        gl21::VertexPointer(pos.size, pos.kind, pos.stride, pos.ptr as _);
        if norm.enabled {
            gl21::BindBuffer(gl21::ARRAY_BUFFER, norm.buffer);
            gl21::NormalPointer(norm.kind, norm.stride, norm.ptr as _);
        }
        gl21::BindBuffer(gl21::ARRAY_BUFFER, old);
        if stream != 0 { gl21::DeleteBuffers(1, &stream); }
        gl21::LoadMatrixf(saved.as_ptr());
        gl21::MatrixMode(matrix_mode);
        Some(())
    }
}
#[test]
fn phase28_palette_weight_order_and_inverse_transpose() {
    let mut b = ID;
    b[12] = 8.;
    b[0] = 3.;
    b[1] = 2.;
    let m = blend(&[ID, b], &[1, 0], [0.5, 0.5, 0., 0.]).unwrap();
    assert_eq!(point(&m, [1., 2., 3., 1.]), [6., 3., 3., 1.]);
    assert_eq!(normal(&m, [0., 1., 0., 0.]), [-0.5, 1., 0.]);
    assert!(blend(&[ID], &[1], [1.; 4]).is_none());
}
#[test]
fn phase28_palette_vao_and_fixed_weights() {
    let mut p = Palette::default();
    p.client(0x8844, true);
    p.switch(0, 5);
    assert_eq!(p.param(0x8844), Some(0));
    p.switch(5, 0);
    assert_eq!(p.param(0x8844), Some(1));
    let s = Stream {
        data: vec![0, 0, 0, 0, 1, 0, 128, 0, 0],
        kind: gles11::FIXED,
        step: 5,
        size: 1,
    };
    assert_eq!(s.vector(1, false)[0], 0.5);
}
