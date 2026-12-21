// Desktop GL 2.1 cannot consume signed byte positions directly.
use super::*;

fn expand(data: &[u8], size: usize, stride: usize, end: usize) -> Option<Vec<f32>> {
    let mut out = Vec::with_capacity(end.checked_mul(size)?);
    for index in 0..end {
        let start = index.checked_mul(stride)?;
        out.extend(data.get(start..start.checked_add(size)?)?.iter().map(|&b| b as i8 as f32));
    }
    Some(out)
}

impl GLES1OnGL2<'_> {
    pub(super) unsafe fn draw_byte_vertices(&mut self, mem: &crate::mem::Mem, mode: GLenum,
        first: GLint, count: GLsizei, indices: Option<(GLenum, usize)>) -> Option<()> {
        let get = |p| { let mut v = 0; gl21::GetIntegerv(p, &mut v); v };
        if count == 0 { return Some(()); }
        if count < 0 || first < 0 {
            self.state.pending_error.get_or_insert(gl21::INVALID_VALUE);
            return Some(());
        }
        let end = if let Some((kind, offset)) = indices {
            let unit = match kind {
                gl21::UNSIGNED_BYTE => 1,
                gl21::UNSIGNED_SHORT => 2,
                _ => { self.state.pending_error.get_or_insert(gl21::INVALID_ENUM); return Some(()); }
            };
            let length = (count as usize).checked_mul(unit)?;
            if length > 16 << 20 { return None; }
            let ids = points::bytes(Some(mem), gl21::ELEMENT_ARRAY_BUFFER,
                get(gl21::ELEMENT_ARRAY_BUFFER_BINDING) as _, offset, 0, length)?;
            ids.chunks_exact(unit).map(|v| if unit == 1 { v[0] as usize }
                else { u16::from_le_bytes([v[0], v[1]]) as usize }).max()? + 1
        } else { first.checked_add(count)? as usize };
        let size = get(gl21::VERTEX_ARRAY_SIZE) as usize;
        let stride = get(gl21::VERTEX_ARRAY_STRIDE);
        let step = if stride == 0 { size } else { stride as usize };
        let span = (end - 1).checked_mul(step)?.checked_add(size)?;
        if span > 16 << 20 || end > 1 << 20 || !(2..=4).contains(&size) { return None; }
        let mut pointer: *mut GLvoid = std::ptr::null_mut();
        gl21::GetPointerv(gl21::VERTEX_ARRAY_POINTER, &mut pointer);
        let buffer = get(gl21::VERTEX_ARRAY_BUFFER_BINDING) as GLuint;
        let data = points::bytes(Some(mem), gl21::ARRAY_BUFFER, buffer, pointer as _, 0, span)?;
        let vertices = expand(&data, size, step, end)?;
        let previous = get(gl21::ARRAY_BUFFER_BINDING) as GLuint;
        gl21::BindBuffer(gl21::ARRAY_BUFFER, 0);
        gl21::VertexPointer(size as _, gl21::FLOAT, 0, vertices.as_ptr().cast());
        gl21::BindBuffer(gl21::ARRAY_BUFFER, previous);
        if mode == gl21::POINTS && self.state.point_sizes.enabled {
            self.draw_points(Some(mem), first, count, indices);
        } else if let Some((kind, offset)) = indices {
            self.DrawElements(mode, count, kind, offset as _);
        } else {
            self.DrawArrays(mode, first, count);
        }
        gl21::BindBuffer(gl21::ARRAY_BUFFER, buffer);
        gl21::VertexPointer(size as _, gl21::FLOAT, stride, pointer);
        gl21::BindBuffer(gl21::ARRAY_BUFFER, previous);
        Some(())
    }
}

#[test]
fn phase28_byte_positions_preserve_sign_stride_and_indices() {
    assert_eq!(expand(&[128,0,127,44,255,2,3],3,4,2).unwrap(), [-128.,0.,127.,-1.,2.,3.]);
    assert_eq!(expand(&[0,1,255,128],2,2,2).unwrap(), [0.,1.,-1.,-128.]);
    assert_eq!(expand(&[0,1,2],2,2,2), None);
}
