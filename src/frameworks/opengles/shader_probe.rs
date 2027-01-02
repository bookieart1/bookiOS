/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
// ES2 contexts only. Shared native path unless comparing desktop renderers.
// All host objects belong to the current GL context. Only buffer offsets or staged copies
// are accepted for attributes, never raw guest addresses as native pointers.
use super::*;
use touchHLE_gl_bindings::gles20 as gl;

pub(super) fn active(env: &mut Environment) -> bool {
    env.framework_state
        .opengles
        .current_ctx_for_thread(env.current_thread)
        .is_some_and(|ctx| env.objc.borrow::<EAGLContextHostObject>(ctx).api == 2)
}
fn run<T: Default>(env: &mut Environment, f: impl FnOnce(&mut Mem) -> T) -> T {
    if !active(env) {
        guest_error(env, gles11::INVALID_OPERATION);
        return T::default();
    }
    with_ctx_and_mem(env, |_, mem| f(mem))
}
fn glCreateShader(env: &mut Environment, kind: GLuint) -> GLuint {
    run(env, |_| unsafe { gl::CreateShader(kind) })
}
fn glCreateProgram(env: &mut Environment) -> GLuint {
    run(env, |_| unsafe { gl::CreateProgram() })
}
fn glShaderSource(
    env: &mut Environment,
    shader: GLuint,
    n: GLsizei,
    strings: ConstPtr<ConstPtr<u8>>,
    lengths: ConstPtr<GLint>,
) {
    if !(0..=4096).contains(&n) {
        guest_error(env, gles11::INVALID_VALUE);
        return;
    }
    run(env, |mem| {
        let mut source = Vec::new();
        for i in 0..n as u32 {
            let p = mem.read(strings + i);
            let len = if lengths.is_null() {
                -1
            } else {
                mem.read(lengths + i)
            };
            source.extend_from_slice(if len < 0 {
                mem.cstr_at(p)
            } else {
                mem.bytes_at(p, len as u32)
            });
        }
        if !source.windows(8).any(|w| w == b"#version") {
            source.splice(0..0, b"#version 100\n".iter().copied());
        }
        let n = i32::try_from(source.len()).unwrap();
        unsafe { gl::ShaderSource(shader, 1, &source.as_ptr().cast(), &n) }
    })
}
fn glCompileShader(env: &mut Environment, s: GLuint) {
    run(env, |_| unsafe { gl::CompileShader(s) })
}
fn glGetShaderiv(env: &mut Environment, s: GLuint, key: GLenum, out: MutPtr<GLint>) {
    run(env, |mem| unsafe {
        let mut val = 0;
        gl::GetShaderiv(s, key, &mut val);
        mem.write(out, val);
    })
}
pub(super) fn program_info(env: &mut Environment, p: GLuint, key: GLenum, out: MutPtr<GLint>) {
    // Restrict desktop queries to scalar ES2 properties.
    if !matches!(key, 0x8b80 | 0x8b82..=0x8b87 | 0x8b89 | 0x8b8a) {
        guest_error(env, gles11::INVALID_ENUM);
        return;
    }
    run(env, |mem| unsafe {
        let mut val = 0;
        gl::GetProgramiv(p, key, &mut val);
        mem.write(out, val);
    })
}
fn glAttachShader(env: &mut Environment, p: GLuint, s: GLuint) {
    run(env, |_| unsafe { gl::AttachShader(p, s) })
}
fn glBindAttribLocation(env: &mut Environment, p: GLuint, i: GLuint, name: ConstPtr<u8>) {
    run(env, |mem| {
        let s = std::ffi::CString::new(mem.cstr_at(name)).unwrap();
        unsafe { gl::BindAttribLocation(p, i, s.as_ptr()) }
    })
}
fn glLinkProgram(env: &mut Environment, p: GLuint) {
    run(env, |_| unsafe {
        gl::LinkProgram(p);
        let mut linked = 0;
        gl::GetProgramiv(p, gl::LINK_STATUS, &mut linked);
        if linked == 0 {
            log!("ES2 link failed for program {}", p);
        }
    })
}
fn glBlendFuncSeparate(env: &mut Environment, sr: GLenum, dr: GLenum, sa: GLenum, da: GLenum) {
    run(env, |_| unsafe { gl::BlendFuncSeparate(sr, dr, sa, da) })
}
fn glBlendEquationSeparate(env: &mut Environment, rgb: GLenum, alpha: GLenum) {
    run(env, |_| unsafe { gl::BlendEquationSeparate(rgb, alpha) })
}
fn glBlendColor(env: &mut Environment, r: f32, g: f32, b: f32, a: f32) {
    run(env, |_| unsafe { gl::BlendColor(r, g, b, a) })
}
fn glDetachShader(env: &mut Environment, program: GLuint, shader: GLuint) {
    run(env, |_| unsafe { gl::DetachShader(program, shader) })
}

fn glStencilFuncSeparate(env: &mut Environment, face: GLenum, func: GLenum, reference: GLint, mask: GLuint) {
    run(env, |_| unsafe { gl::StencilFuncSeparate(face, func, reference, mask) })
}

fn glStencilOpSeparate(env: &mut Environment, face: GLenum, fail: GLenum, zfail: GLenum, pass: GLenum) {
    run(env, |_| unsafe { gl::StencilOpSeparate(face, fail, zfail, pass) })
}

fn glStencilMaskSeparate(env: &mut Environment, face: GLenum, mask: GLuint) {
    run(env, |_| unsafe { gl::StencilMaskSeparate(face, mask) })
}

fn glValidateProgram(env: &mut Environment, p: GLuint) {
    run(env, |_| unsafe { gl::ValidateProgram(p) })
}

// Only scalar queries. GL 2.1 counts components where ES 2 counts vec4s.
pub(super) fn scalar(env: &mut Environment, name: GLenum) -> Option<GLint> {
    if !active(env) { return None; }
    let (key, scale) = match name {
        0x8dfb..=0x8dfd if env.options.native_es2 => (name, 1),
        0x8dfb => (0x8b4a, 4), // vertex uniforms
        0x8dfc => (0x8b4b, 4), // varying floats
        0x8dfd => (0x8b49, 4), // fragment uniforms
        0x8800..=0x8803 | 0x8ca3..=0x8ca5 | 0x0b91..=0x0b98 => (name, 1),
        0x851c | 0x8869 | 0x8872 | 0x8b4c | 0x8b4d | 0x8b8d | 0x8514 => (name, 1),
        _ => return None,
    };
    Some(run(env, |_| unsafe {
        let mut n = 0;
        gl::GetIntegerv(key, &mut n);
        n / scale
    }))
}
fn glUseProgram(env: &mut Environment, p: GLuint) {
    run(env, |_| unsafe { gl::UseProgram(p) })
}
pub(super) fn array(env: &mut Environment, i: GLuint, on: bool) {
    run(env, |_| unsafe {
        if on {
            gl::EnableVertexAttribArray(i)
        } else {
            gl::DisableVertexAttribArray(i)
        }
    })
}
#[derive(Clone, Copy)]
pub(crate) struct Client {
    size: i32,
    kind: u32,
    normalized: u8,
    stride: i32,
    data: ConstVoidPtr,
    width: u32,
}
pub(super) fn context(env: &mut Environment) -> &mut EAGLContextHostObject {
    let ctx = env
        .framework_state
        .opengles
        .current_ctx_for_thread(env.current_thread)
        .unwrap();
    env.objc.borrow_mut::<EAGLContextHostObject>(ctx)
}
// Client arrays are uploaded through temporary buffers. Never report
// the resulting driver-side binding or format as guest state.
pub(super) fn attribute_state(env: &mut Environment, index: GLuint, key: GLenum, out: MutPtr<GLint>) {
    let max = run(env, |_| unsafe {
        let mut max = 0;
        gl::GetIntegerv(gl::MAX_VERTEX_ATTRIBS, &mut max);
        max
    });
    if index >= max as u32 {
        guest_error(env, gles11::INVALID_VALUE);
        return;
    }
    let client = context(env).client_arrays.get(&index).copied();
    let mut values = [0; 4];
    let width = match key {
        0x8626 => 4, // CURRENT_VERTEX_ATTRIB
        0x8622..=0x8625 | 0x886a | 0x889f => 1,
        _ => {
            guest_error(env, gles11::INVALID_ENUM);
            return;
        }
    };
    match (client, key) {
        (Some(c), 0x8623) => values[0] = c.size,
        (Some(c), 0x8624) => values[0] = c.stride,
        (Some(c), 0x8625) => values[0] = c.kind as i32,
        (Some(c), 0x886a) => values[0] = i32::from(c.normalized != 0),
        (Some(_), 0x889f) => values[0] = 0,
        _ => run(env, |_| unsafe { gl::GetVertexAttribiv(index, key, values.as_mut_ptr()) }),
    }
    for j in 0..width {
        env.mem.write(out + j, values[j as usize]);
    }
}

pub(super) fn pointer(
    env: &mut Environment,
    i: GLuint,
    n: GLint,
    k: GLenum,
    norm: GLboolean,
    stride: GLsizei,
    data: ConstVoidPtr,
) {
    #[cfg(windows)]
    if crate::phase1::automated() && env.options.test_es2 {
        thread_local! {
            static FORMATS: std::cell::RefCell<std::collections::HashSet<(u32,i32,u32,u8,i32)>> = Default::default();
        }
        FORMATS.with(|seen| {
            let mut seen = seen.borrow_mut();
            if seen.len() < 96 && seen.insert((i,n,k,norm,stride)) {
                log!("ES2 layout index={} size={} kind={:#x} norm={} stride={} offset={:#x}", i,n,k,norm,stride,data.to_bits());
            }
        });
    }
    let unit = match k {
        gl::FLOAT => 4,
        gl::BYTE | gl::UNSIGNED_BYTE => 1,
        gl::SHORT | gl::UNSIGNED_SHORT => 2,
        _ => {
            guest_error(env, gles11::INVALID_ENUM);
            return;
        }
    };
    let (max, bound) = run(env, |_| unsafe {
        let (mut max, mut b) = (0, 0);
        gl::GetIntegerv(gl::MAX_VERTEX_ATTRIBS, &mut max);
        gl::GetIntegerv(gl::ARRAY_BUFFER_BINDING, &mut b);
        (max, b)
    });
    if i >= max as u32 || !(1..=4).contains(&n) || stride < 0 {
        guest_error(env, gles11::INVALID_VALUE);
        return;
    }
    if bound == 0 {
        context(env).client_arrays.insert(
            i,
            Client {
                size: n,
                kind: k,
                normalized: norm,
                stride,
                data,
                width: n as u32 * unit,
            },
        );
    } else {
        context(env).client_arrays.remove(&i);
        run(env, |_| unsafe {
            gl::VertexAttribPointer(i, n, k, norm, stride, data.to_bits() as usize as *const _)
        });
    }
}

// Resolve client pointers only at draw time. Host storage must never retain
// a guest address between draws. Bound ranges include interleaved padding.
pub(super) fn draw(
    env: &mut Environment,
    mode: GLenum,
    first: i32,
    count: i32,
    indices: Option<(u32, ConstVoidPtr)>,
) {
    if count < 0 || first < 0 {
        guest_error(env, gles11::INVALID_VALUE);
        return;
    }
    if count == 0 {
        return;
    }
    let native = env.options.native_es2;
    let clients = context(env).client_arrays.clone();
    let mirrors = native.then(|| context(env).indices.clone());
    let ok = run(env, |mem| unsafe {
        #[cfg(windows)]
        if crate::phase1::automated() {
            static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let i = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if i < 16 || i.is_power_of_two() {
                let mut state = [0; 4];
                for (slot, key) in state.iter_mut().zip([gl::CURRENT_PROGRAM, gl::FRAMEBUFFER_BINDING, gl::ELEMENT_ARRAY_BUFFER_BINDING, gl::TEXTURE_BINDING_2D]) {
                    gl::GetIntegerv(key, slot);
                }
                let mut vp = [0; 4];
                gl::GetIntegerv(gl::VIEWPORT, vp.as_mut_ptr());
                log!("ES2 draw {} state {:?} viewport {:?} clients {} indices {:?} count {} depth {}", i, state, vp, clients.len(), indices.map(|v|v.0), count, gl::IsEnabled(gl::DEPTH_TEST));
            }
        }
        let mut index_data = Vec::new();
        let mut offset = std::ptr::null();
        let highest = if let Some((kind, ptr)) = indices {
            let unit = match kind {
                gl::UNSIGNED_BYTE => 1,
                gl::UNSIGNED_SHORT => 2,
                gl::UNSIGNED_INT => 4,
                _ => return false,
            };
            let Some(bytes) = (count as u32).checked_mul(unit) else {
                return false;
            };
            if bytes > 32 * 1024 * 1024 {
                return false;
            }
            let mut bound = 0;
            gl::GetIntegerv(gl::ELEMENT_ARRAY_BUFFER_BINDING, &mut bound);
            let data = if bound == 0 {
                if ptr.is_null() || ptr.to_bits().checked_add(bytes).is_none() {
                    return false;
                }
                let data = mem.bytes_at(ptr.cast(), bytes);
                offset = data.as_ptr().cast();
                data
            } else {
                let mut size = 0;
                gl::GetBufferParameteriv(gl::ELEMENT_ARRAY_BUFFER, gl::BUFFER_SIZE, &mut size);
                if size < 0 || ptr.to_bits().saturating_add(bytes) > size as u32 {
                    return false;
                }
                offset = ptr.to_bits() as usize as *const _;
                if clients.is_empty() {
                    gl::DrawElements(mode, count, kind, offset);
                    return true;
                }
                if let Some(mirrors) = &mirrors {
                    // ES2 has no GetBufferSubData. Use exactly the bytes we validate
                    // for the draw as well, even if another context reused a name.
                    let table = mirrors.borrow();
                    let Some(store) = table.get(&(bound as u32)) else { return false };
                    if store.len() != size as usize { return false; }
                    let start = ptr.to_bits() as usize;
                    index_data.extend_from_slice(&store[start..start + bytes as usize]);
                } else {
                    index_data.resize(bytes as usize, 0u8);
                    // Desktop readback is needed only for mixed client attributes
                    // with buffer-backed indices. Native ES2 has no such call.
                    touchHLE_gl_bindings::gl21compat::GetBufferSubData(
                        gl::ELEMENT_ARRAY_BUFFER,
                        ptr.to_bits() as isize,
                        bytes as isize,
                        index_data.as_mut_ptr().cast(),
                    );
                }
                &index_data
            };
            data.chunks_exact(unit as usize)
                .map(|chunk| {
                    let mut bytes = [0; 4];
                    bytes[..chunk.len()].copy_from_slice(chunk);
                    u32::from_le_bytes(bytes)
                })
                .max()
                .unwrap()
        } else {
            first as u32 + count as u32 - 1
        };
        let mut arrays = Vec::new();
        for (i, c) in clients {
            let mut enabled = 0;
            gl::GetVertexAttribiv(i, gl::VERTEX_ATTRIB_ARRAY_ENABLED, &mut enabled);
            if enabled == 0 {
                continue;
            }
            let stride = if c.stride == 0 {
                c.width
            } else {
                c.stride as u32
            };
            let Some(bytes) = highest
                .checked_mul(stride)
                .and_then(|n| n.checked_add(c.width))
            else {
                return false;
            };
            if bytes > 32 * 1024 * 1024
                || c.data.is_null()
                || c.data.to_bits().checked_add(bytes).is_none()
            {
                return false;
            }
            arrays.push((i, c, mem.bytes_at(c.data.cast(), bytes)));
        }
        let mut old = 0;
        gl::GetIntegerv(gl::ARRAY_BUFFER_BINDING, &mut old);
        let mut buffers = vec![0; arrays.len()];
        if !buffers.is_empty() {
            gl::GenBuffers(buffers.len() as i32, buffers.as_mut_ptr());
            for ((i, c, bytes), buf) in arrays.into_iter().zip(&buffers) {
                gl::BindBuffer(gl::ARRAY_BUFFER, *buf);
                gl::BufferData(
                    gl::ARRAY_BUFFER,
                    bytes.len() as isize,
                    bytes.as_ptr().cast(),
                    gl::STREAM_DRAW,
                );
                gl::VertexAttribPointer(
                    i,
                    c.size,
                    c.kind,
                    c.normalized,
                    c.stride,
                    std::ptr::null(),
                );
            }
        }
        if let Some((kind, _)) = indices {
            if native && !index_data.is_empty() {
                let mut saved = 0;
                gl::GetIntegerv(gl::ELEMENT_ARRAY_BUFFER_BINDING, &mut saved);
                gl::BindBuffer(gl::ELEMENT_ARRAY_BUFFER, 0);
                gl::DrawElements(mode, count, kind, index_data.as_ptr().cast());
                gl::BindBuffer(gl::ELEMENT_ARRAY_BUFFER, saved as u32);
            } else {
                gl::DrawElements(mode, count, kind, offset);
            }
        } else {
            gl::DrawArrays(mode, first, count)
        }
        if !buffers.is_empty() {
            gl::BindBuffer(gl::ARRAY_BUFFER, old as u32);
            gl::DeleteBuffers(buffers.len() as i32, buffers.as_ptr());
        }
        true
    });
    if !ok {
        guest_error(env, gles11::INVALID_OPERATION)
    }
}
pub(super) fn attrib_location(env: &mut Environment, p: GLuint, name: ConstPtr<u8>) -> GLint {
    run(env, |mem| {
        let name = std::ffi::CString::new(mem.cstr_at(name)).unwrap();
        let location = unsafe { gl::GetAttribLocation(p, name.as_ptr()) };
        static TRACES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if TRACES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 16 {
            log!("ES2 attribute program={} location={}", p, location);
        }
        location
    })
}
fn glGetUniformLocation(env: &mut Environment, p: GLuint, name: ConstPtr<u8>) -> GLint {
    if !active(env) {
        guest_error(env, gles11::INVALID_OPERATION);
        return -1;
    }
    run(env, |mem| {
        let name = std::ffi::CString::new(mem.cstr_at(name)).unwrap();
        unsafe { gl::GetUniformLocation(p, name.as_ptr()) }
    })
}

// Uniforms and attributes share the same output contract. Keep metadata in
// host locals so guest outputs may be unaligned or omitted independently.
fn active_variable(env: &mut Environment, program: GLuint, index: GLuint, capacity: GLsizei,
    length: MutPtr<GLsizei>, size: MutPtr<GLint>, kind: MutPtr<GLenum>, name: MutPtr<u8>, uniform: bool) {
    if capacity < 0 {
        guest_error(env, gles11::INVALID_VALUE);
        return;
    }
    run(env, |mem| unsafe {
        let (mut n, mut count, mut token) = (-1, 0, 0);
        let dst = if capacity == 0 { std::ptr::null_mut() }
                  else { mem.ptr_at_mut(name, capacity as u32).cast() };
        if uniform {
            gl::GetActiveUniform(program, index, capacity, &mut n, &mut count, &mut token, dst);
        } else {
            gl::GetActiveAttrib(program, index, capacity, &mut n, &mut count, &mut token, dst);
        }
        if n < 0 { return; }
        if !length.is_null() { mem.write(length, n); }
        if !size.is_null() { mem.write(size, count); }
        if !kind.is_null() { mem.write(kind, token); }
    });
}
fn glGetActiveUniform(env: &mut Environment, p: GLuint, i: GLuint, cap: GLsizei,
    len: MutPtr<GLsizei>, size: MutPtr<GLint>, kind: MutPtr<GLenum>, name: MutPtr<u8>) {
    active_variable(env, p, i, cap, len, size, kind, name, true)
}
pub(super) fn active_attrib(env: &mut Environment, p: GLuint, i: GLuint, cap: GLsizei,
    len: MutPtr<GLsizei>, size: MutPtr<GLint>, kind: MutPtr<GLenum>, name: MutPtr<u8>) {
    active_variable(env, p, i, cap, len, size, kind, name, false)
}
fn glUniform1f(env: &mut Environment, loc: GLint, x: f32) {
    run(env, |_| unsafe { gl::Uniform1f(loc, x) })
}
fn glUniform1fv(env: &mut Environment, loc: GLint, n: GLsizei, v: ConstPtr<f32>) {
    upload(env, n, 1, v, |ptr| unsafe { gl::Uniform1fv(loc, n, ptr) })
}
fn glUniform1iv(env: &mut Environment, loc: GLint, n: GLsizei, v: ConstPtr<i32>) {
    upload(env, n, 1, v, |ptr| unsafe { gl::Uniform1iv(loc, n, ptr) })
}
fn glUniform2f(env: &mut Environment, loc: GLint, x: f32, y: f32) {
    run(env, |_| unsafe { gl::Uniform2f(loc, x, y) })
}
fn glUniform2fv(env: &mut Environment, loc: GLint, n: GLsizei, v: ConstPtr<f32>) {
    upload(env, n, 2, v, |ptr| unsafe { gl::Uniform2fv(loc, n, ptr) })
}
fn glUniform2i(env: &mut Environment, loc: GLint, x: i32, y: i32) {
    run(env, |_| unsafe { gl::Uniform2i(loc, x, y) })
}
fn glUniform2iv(env: &mut Environment, loc: GLint, n: GLsizei, v: ConstPtr<i32>) {
    upload(env, n, 2, v, |ptr| unsafe { gl::Uniform2iv(loc, n, ptr) })
}
fn glUniform3f(env: &mut Environment, loc: GLint, x: f32, y: f32, z: f32) {
    run(env, |_| unsafe { gl::Uniform3f(loc, x, y, z) })
}
fn glUniform3fv(env: &mut Environment, loc: GLint, n: GLsizei, v: ConstPtr<f32>) {
    upload(env, n, 3, v, |ptr| unsafe { gl::Uniform3fv(loc, n, ptr) })
}
fn glUniform3i(env: &mut Environment, loc: GLint, x: i32, y: i32, z: i32) {
    run(env, |_| unsafe { gl::Uniform3i(loc, x, y, z) })
}
fn glUniform3iv(env: &mut Environment, loc: GLint, n: GLsizei, v: ConstPtr<i32>) {
    upload(env, n, 3, v, |ptr| unsafe { gl::Uniform3iv(loc, n, ptr) })
}
fn glUniform4i(env: &mut Environment, loc: GLint, x: i32, y: i32, z: i32, w: i32) {
    run(env, |_| unsafe { gl::Uniform4i(loc, x, y, z, w) })
}
fn glUniform4iv(env: &mut Environment, loc: GLint, n: GLsizei, v: ConstPtr<i32>) {
    upload(env, n, 4, v, |ptr| unsafe { gl::Uniform4iv(loc, n, ptr) })
}
fn glUniform1i(env: &mut Environment, loc: GLint, x: GLint) {
    run(env, |_| unsafe { gl::Uniform1i(loc, x) })
}
fn glUniform4f(env: &mut Environment, loc: GLint, x: f32, y: f32, z: f32, w: f32) {
    run(env, |_| unsafe { gl::Uniform4f(loc, x, y, z, w) })
}
fn upload<T: crate::mem::SafeRead>(
    env: &mut Environment,
    count: i32,
    components: u32,
    data: ConstPtr<T>,
    call: impl FnOnce(*const T),
) {
    let Some(len) = u32::try_from(count)
        .ok()
        .and_then(|n| n.checked_mul(components))
    else {
        guest_error(env, gles11::INVALID_VALUE);
        return;
    };
    if count == 0 {
        return;
    }
    run(env, |mem| call(mem.ptr_at(data, len)))
}
fn glUniform4fv(env: &mut Environment, loc: GLint, n: GLsizei, v: ConstPtr<f32>) {
    upload(env, n, 4, v, |ptr| unsafe { gl::Uniform4fv(loc, n, ptr) })
}
fn glUniformMatrix3fv(
    env: &mut Environment,
    loc: GLint,
    n: GLsizei,
    t: GLboolean,
    v: ConstPtr<f32>,
) {
    if t != 0 {
        guest_error(env, gles11::INVALID_VALUE);
        return;
    }
    upload(env, n, 9, v, |ptr| unsafe {
        gl::UniformMatrix3fv(loc, n, 0, ptr)
    })
}
fn glUniformMatrix4fv(
    env: &mut Environment,
    loc: GLint,
    n: GLsizei,
    t: GLboolean,
    v: ConstPtr<f32>,
) {
    if t != 0 {
        guest_error(env, gles11::INVALID_VALUE);
        return;
    }
    upload(env, n, 16, v, |ptr| unsafe {
        gl::UniformMatrix4fv(loc, n, 0, ptr)
    })
}
fn glDeleteShader(env: &mut Environment, s: GLuint) {
    run(env, |_| unsafe { gl::DeleteShader(s) })
}
fn glDeleteProgram(env: &mut Environment, p: GLuint) {
    run(env, |_| unsafe { gl::DeleteProgram(p) })
}
fn info_log(
    env: &mut Environment,
    obj: GLuint,
    n: GLsizei,
    len: MutPtr<GLsizei>,
    out: MutPtr<u8>,
    program: bool,
) {
    if n < 0 {
        guest_error(env, gles11::INVALID_VALUE);
        return;
    }
    run(env, |mem| unsafe {
        let mut size = 0;
        let dst = if n == 0 {
            std::ptr::null_mut()
        } else {
            mem.ptr_at_mut(out, n as u32).cast()
        };
        if program {
            gl::GetProgramInfoLog(obj, n, &mut size, dst)
        } else {
            gl::GetShaderInfoLog(obj, n, &mut size, dst)
        }
        if !len.is_null() {
            mem.write(len, size)
        }
    })
}
fn glGetShaderInfoLog(
    env: &mut Environment,
    s: GLuint,
    n: GLsizei,
    len: MutPtr<GLsizei>,
    out: MutPtr<u8>,
) {
    info_log(env, s, n, len, out, false)
}
fn glGetProgramInfoLog(
    env: &mut Environment,
    p: GLuint,
    n: GLsizei,
    len: MutPtr<GLsizei>,
    out: MutPtr<u8>,
) {
    info_log(env, p, n, len, out, true)
}

// The window quad uses fixed-function arrays on desktop. Save generic array
// enablement and the current shader around those draws, not around the guest.
pub(in crate::frameworks::opengles) unsafe fn with_fixed_quad(f: impl FnOnce()) {
    let mut program = 0;
    gl::GetIntegerv(gl::CURRENT_PROGRAM, &mut program);
    let mut count = 0;
    gl::GetIntegerv(gl::MAX_VERTEX_ATTRIBS, &mut count);
    let mut enabled = Vec::new();
    for i in 0..count as u32 {
        let mut on = 0;
        gl::GetVertexAttribiv(i, gl::VERTEX_ATTRIB_ARRAY_ENABLED, &mut on);
        if on != 0 {
            gl::DisableVertexAttribArray(i);
            enabled.push(i)
        }
    }
    gl::UseProgram(0);
    f();
    gl::UseProgram(program as u32);
    for i in enabled {
        gl::EnableVertexAttribArray(i)
    }
}
pub(crate) const PROBE: FunctionExports = &[
    export_c_func!(glGetUniformLocation(_, _)),
    export_c_func!(glGetActiveUniform(_, _, _, _, _, _, _)),
    export_c_func!(glUniform1f(_, _)),
    export_c_func!(glUniform1fv(_, _, _)),
    export_c_func!(glUniform1iv(_, _, _)),
    export_c_func!(glUniform2f(_, _, _)),
    export_c_func!(glUniform2fv(_, _, _)),
    export_c_func!(glUniform2i(_, _, _)),
    export_c_func!(glUniform2iv(_, _, _)),
    export_c_func!(glUniform3f(_, _, _, _)),
    export_c_func!(glUniform3fv(_, _, _)),
    export_c_func!(glUniform3i(_, _, _, _)),
    export_c_func!(glUniform3iv(_, _, _)),
    export_c_func!(glUniform4i(_, _, _, _, _)),
    export_c_func!(glUniform4iv(_, _, _)),
    export_c_func!(glUniform1i(_, _)),
    export_c_func!(glUniform4f(_, _, _, _, _)),
    export_c_func!(glUniform4fv(_, _, _)),
    export_c_func!(glUniformMatrix3fv(_, _, _, _)),
    export_c_func!(glUniformMatrix4fv(_, _, _, _)),
    export_c_func!(glDeleteShader(_)),
    export_c_func!(glDeleteProgram(_)),
    export_c_func!(glGetShaderInfoLog(_, _, _, _)),
    export_c_func!(glGetProgramInfoLog(_, _, _, _)),
    export_c_func!(glCreateShader(_)),
    export_c_func!(glCreateProgram()),
    export_c_func!(glShaderSource(_, _, _, _)),
    export_c_func!(glCompileShader(_)),
    export_c_func!(glGetShaderiv(_, _, _)),
    export_c_func!(glAttachShader(_, _)),
    export_c_func!(glBindAttribLocation(_, _, _)),
    export_c_func!(glLinkProgram(_)),
    export_c_func!(glUseProgram(_)),
    export_c_func!(glDetachShader(_, _)),
    export_c_func!(glStencilFuncSeparate(_, _, _, _)),
    export_c_func!(glStencilOpSeparate(_, _, _, _)),
    export_c_func!(glStencilMaskSeparate(_, _)),
    export_c_func!(glValidateProgram(_)),
    export_c_func!(glBlendFuncSeparate(_, _, _, _)),
    export_c_func!(glBlendEquationSeparate(_, _)),
    export_c_func!(glBlendColor(_, _, _, _)),
];
