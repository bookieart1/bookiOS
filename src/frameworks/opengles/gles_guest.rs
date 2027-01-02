/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Wrapper functions exposing OpenGL ES to the guest.
//!
//! This code is intentionally somewhat lax with calculating array sizes when
//! obtainining a pointer with [Mem::ptr_at]. For large chunks of data, e.g. the
//! `pixels` parameter of `glTexImage2D`, it's worth being precise, but for
//! `glFoofv(pname, param)` where `param` is a pointer to one to four `GLfloat`s
//! depending on the value of `pname`, using the upper bound (4 in this case)
//! every time is never going to cause a problem in practice.

use touchHLE_gl_bindings::gles11::{
    ARRAY_BUFFER, ARRAY_BUFFER_BINDING, ELEMENT_ARRAY_BUFFER, ELEMENT_ARRAY_BUFFER_BINDING,
    WRITE_ONLY_OES,
};

use crate::dyld::{export_c_func, export_c_func_aliased, FunctionExports};
use crate::frameworks::opengles::eagl::EAGLContextHostObject;
use crate::gles::{gles11_raw as gles11, GLES}; // constants only
use crate::gles::util::float_to_fixed;
use crate::mem::{ConstPtr, ConstVoidPtr, GuestISize, GuestUSize, Mem, MutPtr, MutVoidPtr, Ptr};
use crate::Environment;

use std::slice::from_raw_parts;

// These types are the same size in guest code (32-bit) and host code (64-bit).
use crate::gles::gles11_raw::types::{
    GLbitfield, GLboolean, GLclampf, GLclampx, GLenum, GLfixed, GLfloat, GLint, GLsizei, GLubyte,
    GLuint, GLvoid,
};
// These types have different sizes, so some care is needed.
use crate::gles::gles11_raw::types::{GLintptr as HostGLintptr, GLsizeiptr as HostGLsizeiptr};
type GuestGLsizeiptr = GuestISize;
type GuestGLintptr = GuestISize;

/// List of compressed formats supported by our emulation.
/// Currently, it's all the PVRTC and all paletted ones.
const SUPPORTED_COMPRESSED_TEXTURE_FORMATS: &[GLenum] = &[
    // PVRTC
    gles11::COMPRESSED_RGBA_PVRTC_2BPPV1_IMG,
    gles11::COMPRESSED_RGBA_PVRTC_4BPPV1_IMG,
    gles11::COMPRESSED_RGB_PVRTC_2BPPV1_IMG,
    gles11::COMPRESSED_RGB_PVRTC_4BPPV1_IMG,
    // Paletted texture
    gles11::PALETTE4_R5_G6_B5_OES,
    gles11::PALETTE4_RGB5_A1_OES,
    gles11::PALETTE4_RGB8_OES,
    gles11::PALETTE4_RGBA4_OES,
    gles11::PALETTE4_RGBA8_OES,
    gles11::PALETTE8_R5_G6_B5_OES,
    gles11::PALETTE8_RGB5_A1_OES,
    gles11::PALETTE8_RGB8_OES,
    gles11::PALETTE8_RGBA4_OES,
    gles11::PALETTE8_RGBA8_OES,
];

/// Sync the current context and performs a function `f` within it.
///
/// In case of missing EAGL context for a current thread,
/// returns a default value.
fn with_ctx_and_mem<T, U: Default>(env: &mut Environment, f: T) -> U
where
    T: FnOnce(&mut dyn GLES, &mut Mem) -> U,
{
    if env
        .framework_state
        .opengles
        .current_ctx_for_thread(env.current_thread)
        .is_none()
    {
        log!(
            "Warning: No EAGLContext for thread {}! Ignoring OpenGL ES call, returning default value.",
            env.current_thread
        );
        return U::default();
    }

    let mut gles = super::sync_context(
        &mut env.framework_state.opengles,
        &mut env.objc,
        env.window
            .as_mut()
            .expect("OpenGL ES is not supported in headless mode"),
        env.current_thread,
    );

    //panic_on_gl_errors(&mut *gles);
    let res = f(gles.as_mut(), &mut env.mem);
    //panic_on_gl_errors(&mut *gles);
    #[allow(clippy::let_and_return)]
    res
}

/// Version of with_ctx_and_mem which panics on a missing context.
///
/// Needed because for return types such as `*mut GLvoid` we cannnot
/// return a default value in case EAGL context is missing for
/// a current thread.
fn with_ctx_and_mem_no_skip<T, U>(env: &mut Environment, f: T) -> U
where
    T: FnOnce(&mut dyn GLES, &mut Mem) -> U,
{
    let mut gles = super::sync_context(
        &mut env.framework_state.opengles,
        &mut env.objc,
        env.window
            .as_mut()
            .expect("OpenGL ES is not supported in headless mode"),
        env.current_thread,
    );

    //panic_on_gl_errors(&mut **gles);
    let res = f(gles.as_mut(), &mut env.mem);
    //panic_on_gl_errors(&mut **gles);
    #[allow(clippy::let_and_return)]
    res
}

/// Useful for debugging
#[allow(dead_code)]
fn panic_on_gl_errors(gles: &mut dyn GLES) {
    let mut did_error = false;
    loop {
        let err = unsafe { gles.GetError() };
        if err == 0 {
            break;
        }
        did_error = true;
        echo!("glGetError() => {:#x}", err);
    }
    if did_error {
        panic!();
    }
}

// Generic state manipulation
fn glGetError(env: &mut Environment) -> GLenum {
    let ignore_gl_errors = env.options.ignore_gl_errors;
    let Some(ctx) = *env.framework_state.opengles.current_ctx_for_thread(env.current_thread)
        else { return 0; };
    let pending = std::mem::take(&mut env.objc.borrow_mut::<EAGLContextHostObject>(ctx).guest_error);
    if pending != 0 && !ignore_gl_errors {
        env.framework_state.opengles.note_gl_error_observation(pending, "guest glGetError");
        return pending;
    }
    let err = with_ctx_and_mem(env, |gles, _mem| {
        let err = unsafe { gles.GetError() };
        if err != 0 {
            if ignore_gl_errors {
                log_once!(
                    "Warning: Guest error reporting is ignored for glGetError(), returning 0."
                );
                return 0;
            }
            log!("Warning: glGetError() returned {:#x}", err);
        }
        err
    });
    env.framework_state
        .opengles
        .note_gl_error_observation(err, "guest glGetError");
    err
}
fn glEnable(env: &mut Environment, cap: GLenum) {
    env.framework_state.opengles.note_visual_call("glEnable", [cap, 0, 0, 0]);
    with_ctx_and_mem(env, |gles, _mem| {
        unsafe { gles.Enable(cap) };
    });
}
fn glIsEnabled(env: &mut Environment, cap: GLenum) -> GLboolean {
    with_ctx_and_mem(env, |gles, _mem| unsafe { gles.IsEnabled(cap) })
}
fn glDisable(env: &mut Environment, cap: GLenum) {
    env.framework_state.opengles.note_visual_call("glDisable", [cap, 0, 0, 0]);
    with_ctx_and_mem(env, |gles, _mem| {
        unsafe { gles.Disable(cap) };
    });
}
fn glClientActiveTexture(env: &mut Environment, texture: GLenum) {
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.ClientActiveTexture(texture)
    })
}
fn glEnableClientState(env: &mut Environment, array: GLenum) {
    with_ctx_and_mem(env, |gles, _mem| {
        unsafe { gles.EnableClientState(array) };
    });
}
fn glDisableClientState(env: &mut Environment, array: GLenum) {
    with_ctx_and_mem(env, |gles, _mem| {
        unsafe { gles.DisableClientState(array) };
    });
}
// Keep every query type consistent with the guest extension set.
// Never let a longer host format list write beyond the guest's allocation.
fn format_query(env: &mut Environment, key: GLenum, mut put: impl FnMut(&mut Mem, GuestUSize, GLenum)) -> bool {
    if !matches!(key, gles11::NUM_COMPRESSED_TEXTURE_FORMATS | gles11::COMPRESSED_TEXTURE_FORMATS) {
        return false;
    }
    if env.framework_state.opengles.current_ctx_for_thread(env.current_thread).is_none() {
        return true;
    }
    let formats = if env.options.test_es2 && probe::active(env) {
        &SUPPORTED_COMPRESSED_TEXTURE_FORMATS[..4] // PVRTC only
    } else {
        SUPPORTED_COMPRESSED_TEXTURE_FORMATS
    };
    if key == gles11::NUM_COMPRESSED_TEXTURE_FORMATS {
        put(&mut env.mem, 0, formats.len() as GLenum);
    } else {
        for (i, &value) in formats.iter().enumerate() {
            put(&mut env.mem, i as GuestUSize, value);
        }
    }
    true
}

fn glGetBooleanv(env: &mut Environment, pname: GLenum, params: MutPtr<GLboolean>) {
    if format_query(env, pname, |mem, i, value| mem.write(params + i, (value != 0) as GLboolean)) {
        return;
    }
    if env.options.test_es2 {
        if let Some(value) = probe::scalar(env, pname) {
            env.mem.write(params, (value != 0) as GLboolean);
            return;
        }
    }
    if pname == gles11::FRAMEBUFFER_BINDING_OES {
        let Some(binding) = guest_fb_binding(env) else { return };
        env.mem.write(params, (binding != 0) as GLboolean);
        return;
    }
    with_ctx_and_mem(env, |gles, mem| {
        let params = mem.ptr_at_mut(params, 16 /* upper bound */);
        unsafe { gles.GetBooleanv(pname, params) };
    });
}
// Preserve the 2.61 guest ceiling on every host without
// modifying texture uploads or advertising more than the driver supports.
fn trial_texture_limit(driver: GLint) -> GLint {
    driver.min(2048)
}

#[cfg(test)]
#[test]
fn phase32_texture_limit_preserves_smaller_hosts() {
    for (driver, expected) in [(0,0), (1024,1024), (2048,2048), (4096,2048), (16384,2048)] {
        assert_eq!(trial_texture_limit(driver), expected);
    }
}

fn glGetFloatv(env: &mut Environment, pname: GLenum, params: MutPtr<GLfloat>) {
    if format_query(env, pname, |mem, i, value| mem.write(params + i, value as GLfloat)) {
        return;
    }
    if env.options.test_es2 {
        if let Some(value) = probe::scalar(env, pname) {
            env.mem.write(params, value as GLfloat);
            return;
        }
    }
    if pname == gles11::FRAMEBUFFER_BINDING_OES {
        let Some(binding) = guest_fb_binding(env) else { return };
        env.mem.write(params, binding as GLfloat);
        return;
    }
    if pname == 0x0d33 && env.options.trial_texture_limit {
        return with_ctx_and_mem(env, |gles, mem| {
            let mut driver = 0;
            unsafe { gles.GetIntegerv(pname, &mut driver) };
            let reported = trial_texture_limit(driver);
            #[cfg(windows)]
            log!("texture ceiling driver={driver} guest={reported}");
            mem.write(params, reported as GLfloat);
        });
    }
    with_ctx_and_mem(env, |gles, mem| {
        let params = mem.ptr_at_mut(params, 16 /* upper bound */);
        unsafe { gles.GetFloatv(pname, params) };
    });
}
fn glGetFixedv(env: &mut Environment, pname: GLenum, params: MutPtr<GLfixed>) {
    if pname == gles11::FRAMEBUFFER_BINDING_OES {
        let Some(binding) = guest_fb_binding(env) else { return };
        env.mem.write(params, float_to_fixed(binding as GLfloat));
        return;
    }
    // These are the three sixteen-component, floating-point state queries in
    // OpenGL ES 1.1. Query the host's equivalent state and perform the S15.16
    // conversion required by the guest API. Other glGetFixedv parameter types
    // need their own historical conversion rules and remain explicit gaps.
    assert!(matches!(
        pname,
        gles11::MODELVIEW_MATRIX | gles11::PROJECTION_MATRIX | gles11::TEXTURE_MATRIX
    ));
    with_ctx_and_mem(env, |gles, mem| {
        let mut floats = [0.0; 16];
        unsafe { gles.GetFloatv(pname, floats.as_mut_ptr()) };
        for (index, value) in floats.into_iter().enumerate() {
            mem.write(params + index as GuestUSize, float_to_fixed(value));
        }
    });
}
#[path = "shader_probe.rs"]
pub(crate) mod probe;

// ES2 entry points can be looked up even when the active context is ES1.
// Leave the guest destination untouched and never expose the host shader.
fn glGetProgramiv(env: &mut Environment, _program: GLuint, _pname: GLenum, _params: MutPtr<GLint>) {
    if env.options.test_es2 && probe::active(env) { return probe::program_info(env, _program, _pname, _params); }
    with_ctx_and_mem(env, |gles, _| gles.reject_program_query());
}
// Generic vertex attributes require an ES2 context, just like program queries.
// Reject them as a group without touching guest output buffers or host arrays.
fn glGetVertexAttribiv(env: &mut Environment, _index: GLuint, _pname: GLenum, _out: MutPtr<GLint>) {
    if env.options.test_es2 && probe::active(env) { return probe::attribute_state(env, _index, _pname, _out); }
    with_ctx_and_mem(env, |gles, _| gles.reject_program_query());
}
fn glGetActiveAttrib(env: &mut Environment, _program: GLuint, _index: GLuint, _capacity: GLsizei,
    _length: MutPtr<GLsizei>, _size: MutPtr<GLint>, _kind: MutPtr<GLenum>, _name: MutPtr<u8>) {
    if env.options.test_es2 && probe::active(env) {
        return probe::active_attrib(env, _program, _index, _capacity, _length, _size, _kind, _name);
    }
    with_ctx_and_mem(env, |gles, _| gles.reject_program_query());
}
fn glGetAttribLocation(env: &mut Environment, _program: GLuint, _name: ConstPtr<u8>) -> GLint {
    if env.options.test_es2 && probe::active(env) { return probe::attrib_location(env, _program, _name); }
    with_ctx_and_mem(env, |gles, _| gles.reject_program_query());
    -1
}
fn glEnableVertexAttribArray(env: &mut Environment, _index: GLuint) {
    if env.options.test_es2 && probe::active(env) { return probe::array(env, _index, true); }
    with_ctx_and_mem(env, |gles, _| gles.reject_program_query());
}
fn glDisableVertexAttribArray(env: &mut Environment, _index: GLuint) {
    if env.options.test_es2 && probe::active(env) { return probe::array(env, _index, false); }
    with_ctx_and_mem(env, |gles, _| gles.reject_program_query());
}
fn glVertexAttribPointer(env: &mut Environment, _index: GLuint, _size: GLint, _kind: GLenum,
    _normalized: GLboolean, _stride: GLsizei, _data: ConstVoidPtr) {
    if env.options.test_es2 && probe::active(env) { return probe::pointer(env, _index, _size, _kind, _normalized, _stride, _data); }
    with_ctx_and_mem(env, |gles, _| gles.reject_program_query());
}
fn glGetIntegerv(env: &mut Environment, pname: GLenum, params: MutPtr<GLint>) {
    if format_query(env, pname, |mem, i, value| mem.write(params + i, value as GLint)) {
        return;
    }
    if env.options.test_es2 {
        if let Some(value) = probe::scalar(env, pname) {
            env.mem.write(params, value);
            return;
        }
    }
    if pname == gles11::FRAMEBUFFER_BINDING_OES {
        let Some(binding) = guest_fb_binding(env) else { return };
        env.mem.write(params, binding as GLint);
        return;
    }
    if pname == 0x0d33 && env.options.trial_texture_limit {
        return with_ctx_and_mem(env, |gles, mem| {
            let mut driver = 0;
            unsafe { gles.GetIntegerv(pname, &mut driver) };
            let reported = trial_texture_limit(driver);
            #[cfg(windows)]
            log!("texture ceiling driver={driver} guest={reported}");
            mem.write(params, reported as GLint);
        });
    }
    with_ctx_and_mem(env, |gles, mem| {
        match pname {
            // MAX_COLOR_ATTACHMENTS_EXT or MAX_COLOR_ATTACHMENTS_OES
            0x8cdf => {
                // According to [OES_framebuffer_object](https://registry.khronos.org/OpenGL/extensions/OES/OES_framebuffer_object.txt),
                // MAX_COLOR_ATTACHMENTS_OES is not supported in the extension,
                // but we return 1 to match the real device.
                mem.write(params, 1 as _);
            }
            // MAX_SAMPLES or MAX_SAMPLES_ANGLE
            0x8d57 => {
                // TODO: handle GetBooleanv and GetFloatv as well
                // 1 is an initial value
                // TODO: This is an OpenGL ES 2.0 extension, not supported yet
                mem.write(params, 1 as _);
            }
            _ => {
                let params = mem.ptr_at_mut(params, 16 /* upper bound */);
                unsafe { gles.GetIntegerv(pname, params) };
            }
        }
    });
}
fn glGetPointerv(env: &mut Environment, pname: GLenum, params: MutPtr<ConstVoidPtr>) {
    use crate::gles::gles1_on_gl2::{ArrayInfo, ARRAYS};
    let buffer_binding = if pname == 0x8849 { 0x8b9e } else if pname == 0x86ac { 0x889e } else if pname == 0x898c { 0x8b9f } else {
        let &ArrayInfo { buffer_binding, .. } =
            ARRAYS.iter().find(|info| info.pointer == pname).unwrap();
        buffer_binding
    };
    with_ctx_and_mem(env, |gles, mem| {
        // params always points to just one pointer for this function
        let mut host_pointer_or_offset = std::ptr::null();
        let guest_pointer_or_offset = unsafe {
            gles.GetPointerv(pname, &mut host_pointer_or_offset);
            translate_pointer_or_offset_to_guest(gles, mem, host_pointer_or_offset, buffer_binding)
        };
        mem.write(params, guest_pointer_or_offset);
    });
}
fn glGetTexEnviv(env: &mut Environment, target: GLenum, pname: GLenum, params: MutPtr<GLint>) {
    with_ctx_and_mem(env, |gles, mem| {
        let params = mem.ptr_at_mut(params, 16 /* upper bound */);
        unsafe { gles.GetTexEnviv(target, pname, params) };
    });
}
fn glGetTexEnvfv(env: &mut Environment, target: GLenum, pname: GLenum, params: MutPtr<GLfloat>) {
    with_ctx_and_mem(env, |gles, mem| {
        let params = mem.ptr_at_mut(params, 16 /* upper bound */);
        unsafe { gles.GetTexEnvfv(target, pname, params) };
    });
}

fn glGetTexParameteriv(
    env: &mut Environment,
    target: GLenum,
    pname: GLenum,
    params: MutPtr<GLint>,
) {
    if target == gles11::TEXTURE_2D && pname == gles11::TEXTURE_CROP_RECT_OES {
        let mut crop = [0;4];
        update_texture(env, |info| crop = info.crop);
        for (i, value) in crop.into_iter().enumerate() { env.mem.write(params + i as u32, value); }
        return;
    }
    with_ctx_and_mem(env, |gles, mem| {
        // Every GLES 1.1 texture parameter queried by this entry point is a
        // single scalar. Keep the guest write bounded accordingly.
        let params = mem.ptr_at_mut(params, 1);
        unsafe { gles.GetTexParameteriv(target, pname, params) };
    });
}

fn glHint(env: &mut Environment, target: GLenum, mode: GLenum) {
    with_ctx_and_mem(env, |gles, _mem| unsafe { gles.Hint(target, mode) })
}
fn glFinish(env: &mut Environment) {
    #[cfg(windows)]
    let _timer = crate::phase1::timed(4);
    with_ctx_and_mem(env, |gles, _mem| unsafe { gles.Finish() })
}
fn glFlush(env: &mut Environment) {
    with_ctx_and_mem(env, |gles, _mem| unsafe { gles.Flush() })
}
// Expose only limited NPOT behavior, even on drivers supporting unrestricted NPOT.
fn supports_limited_npot(extensions: &[u8]) -> bool {
    extensions.split(|c| c.is_ascii_whitespace()).any(|token| matches!(token,
        b"GL_APPLE_texture_2D_limited_npot" | b"GL_ARB_texture_non_power_of_two" | b"GL_OES_texture_npot"))
}

#[test]
fn phase4_npot_exact_capability_tokens() {
    assert!(supports_limited_npot(b"GL_X GL_ARB_texture_non_power_of_two GL_B"));
    assert!(supports_limited_npot(b"GL_APPLE_texture_2D_limited_npot"));
    assert!(!supports_limited_npot(b"GL_OES_texture_npot_extra GL_APPLE_texture_max_level"));
    assert!(!supports_limited_npot(b""));
}

fn limited_texture_profile(base: &[u8], driver: &[u8]) -> Option<Vec<u8>> {
    if !supports_limited_npot(driver) || supports_limited_npot(base) {
        return None;
    }
    let mut result = base.to_vec();
    if !result.is_empty() && !result.last().unwrap().is_ascii_whitespace() {
        result.push(b' ');
    }
    result.extend_from_slice(b"GL_APPLE_texture_2D_limited_npot ");
    Some(result)
}

#[test]
fn phase28_limited_texture_profile_requires_host_support() {
    let base = b"GL_X ";
    assert!(limited_texture_profile(base, b"").is_none());
    assert!(limited_texture_profile(base, b"GL_OES_texture_npot_extra").is_none());
    let host = b"GL_OES_texture_npot";
    let profile = limited_texture_profile(base, host).unwrap();
    assert_eq!(profile, b"GL_X GL_APPLE_texture_2D_limited_npot ");
    assert!(limited_texture_profile(&profile, host).is_none());
    assert_eq!(limited_texture_profile(b"GL_X", host).unwrap(), profile);
}

// Keep the rest of the emulated profile intact, including extension order.
fn without_palette(extensions: &[u8]) -> Vec<u8> {
    without_extension(extensions, b"GL_OES_matrix_palette")
}

fn without_extension(extensions: &[u8], omitted: &[u8]) -> Vec<u8> {
    extensions
        .split(|&b| b == b' ')
        .filter(|&word| word != omitted)
        .collect::<Vec<_>>()
        .join(&b' ')
}

#[test]
fn phase26c_visual_matrix_palette_removes_only_an_exact_token() {
    let token = b"GL_OES_matrix_palette";
    assert!(without_palette(token).is_empty());
    assert_eq!(without_palette(b"A GL_OES_matrix_palette B "), b"A B ");
    assert_eq!(without_palette(b"GL_OES_matrix_palette_extra GL_test"), b"GL_OES_matrix_palette_extra GL_test");
    assert_eq!(without_palette(b"GL_OES_matrix_palette GL_OES_point_sprite"), b"GL_OES_point_sprite");
}

// Storage and resolve below are single-sample on every backend. Advertising
// multisampling can make a guest draw to a target that never gets presented.
const GUEST_EXTENSIONS: &[u8] = b"GL_APPLE_texture_max_level GL_EXT_discard_framebuffer GL_EXT_texture_filter_anisotropic GL_EXT_texture_lod_bias GL_IMG_read_format GL_IMG_texture_compression_pvrtc GL_IMG_texture_format_BGRA8888 GL_OES_blend_subtract GL_OES_compressed_paletted_texture GL_OES_depth24 GL_OES_framebuffer_object GL_OES_mapbuffer GL_OES_matrix_palette GL_OES_point_size_array GL_OES_point_sprite GL_OES_read_format GL_OES_rgb8_rgba8 GL_OES_texture_mirrored_repeat GL_OES_vertex_array_object ";

#[test]
fn phase28_single_sample_profile_keeps_unrelated_extensions() {
    let tokens: Vec<_> = GUEST_EXTENSIONS.split(|&b| b == b' ').collect();
    assert!(!tokens.contains(&b"GL_APPLE_framebuffer_multisample".as_slice()));
    // Keep capability reporting conservative pending end-to-end drawing checks.
    assert!(!tokens.contains(&b"GL_OES_draw_texture".as_slice()));
    assert!(tokens.contains(&b"GL_OES_framebuffer_object".as_slice()));
    assert!(tokens.contains(&b"GL_APPLE_texture_max_level".as_slice()));
}

fn glGetString(env: &mut Environment, name: GLenum) -> ConstPtr<GLubyte> {
    // A thread with no current context cannot use another thread's strings.
    // Its null answer must not survive creation of the first context either.
    if env.framework_state.opengles.current_ctx_for_thread(env.current_thread).is_none() {
        return ConstPtr::null();
    }
    // A single guest may switch between ES1 and ES2 on the same thread.
    // Keep the historical ES1 strings intact and do not advertise ES1-only
    // extensions or claim a particular mobile GPU for the experimental API.
    if env.options.test_es2 && probe::active(env) {
        let bytes: &[u8] = match name {
            gles11::VERSION => b"OpenGL ES 2.0 iDared",
            0x8b8c => b"OpenGL ES GLSL ES 1.00",
            gles11::VENDOR => b"iDared",
            gles11::RENDERER => b"Experimental ES2",
            gles11::EXTENSIONS => b"GL_IMG_texture_compression_pvrtc",
            _ => { guest_error(env, 0x0500); return ConstPtr::null(); }
        };
        let key = name | 0x80000000;
        return *env.framework_state.opengles.strings_cache.entry(key)
            .or_insert_with(|| env.mem.alloc_and_write_cstr(bytes).cast_const());
    }
    if !matches!(name, gles11::VENDOR | gles11::RENDERER | gles11::VERSION | gles11::EXTENSIONS) {
        guest_error(env, 0x0500); // GL_INVALID_ENUM
        return ConstPtr::null();
    }
    let res = if let Some(&str) = env.framework_state.opengles.strings_cache.get(&name) {
        str
    } else {
        #[cfg(windows)]
        let software_palette = env.options.test_palette;
        #[cfg(not(windows))]
        let software_palette = false;
        let trace = env.options.display_trace;
        let limited = env.options.limited_npot && name == gles11::EXTENSIONS;
        let new_str = with_ctx_and_mem(env, |gles, mem| {
            // Those values are extracted from the iPod touch 2nd gen, iOS 4.2.1
            let s: &[u8] = match name {
                gles11::VENDOR => {
                    b"Imagination Technologies"
                }
                gles11::RENDERER => {
                    b"PowerVR MBXLite with VGPLite"
                }
                gles11::VERSION => {
                    b"OpenGL ES-CM 1.1 (76)"
                }
                gles11::EXTENSIONS => GUEST_EXTENSIONS,
                _ => unreachable!(),
            };
            let filtered;
            let s = if name == gles11::EXTENSIONS && !software_palette && !gles.palette_entry_points_available() {
                log!("Matrix palette omitted because the driver lacks required entry points");
                filtered = without_palette(s);
                &filtered[..]
            } else {
                s
            };
            if trace && name == gles11::EXTENSIONS {
                echo!("display-trace graphics palette={} draw_texture=false multisample=false",
                    s.split(|&b| b == b' ').any(|t| t == b"GL_OES_matrix_palette"));
            }
            if limited {
                let ptr = unsafe { gles.GetString(gles11::EXTENSIONS) };
                let driver = if ptr.is_null() {
                    &[][..]
                } else {
                    unsafe { std::ffi::CStr::from_ptr(ptr.cast()).to_bytes() }
                };
                if let Some(profile) = limited_texture_profile(s, driver) {
                    log!("Limited non-power-of-two texture profile enabled");
                    return mem.alloc_and_write_cstr(&profile).cast_const();
                }
            }
            mem.alloc_and_write_cstr(s).cast_const()
        });
        env.framework_state
            .opengles
            .strings_cache
            .insert(name, new_str);
        new_str
    };
    log_dbg!("glGetString({}) => {:?}", name, res);
    res
}

// Other state manipulation
fn glAlphaFunc(env: &mut Environment, func: GLenum, ref_: GLclampf) {
    with_ctx_and_mem(env, |gles, _mem| unsafe { gles.AlphaFunc(func, ref_) })
}
fn glAlphaFuncx(env: &mut Environment, func: GLenum, ref_: GLclampx) {
    with_ctx_and_mem(env, |gles, _mem| unsafe { gles.AlphaFuncx(func, ref_) })
}
fn glBlendFunc(env: &mut Environment, sfactor: GLenum, dfactor: GLenum) {
    env.framework_state.opengles.note_visual_call("glBlendFunc", [sfactor, dfactor, 0, 0]);
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.BlendFunc(sfactor, dfactor)
    })
}
fn glBlendEquation(env: &mut Environment, mode: GLenum) {
    glBlendEquationOES(env, mode)
}
fn glBlendEquationOES(env: &mut Environment, mode: GLenum) {
    with_ctx_and_mem(env, |gles, _mem| unsafe { gles.BlendEquationOES(mode) })
}
fn glColorMask(
    env: &mut Environment,
    red: GLboolean,
    green: GLboolean,
    blue: GLboolean,
    alpha: GLboolean,
) {
    env.framework_state.opengles.note_visual_call(
        "glColorMask",
        [red as u32, green as u32, blue as u32, alpha as u32],
    );
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.ColorMask(red, green, blue, alpha)
    })
}
fn glClipPlanef(env: &mut Environment, plane: GLenum, equation: ConstPtr<GLfloat>) {
    with_ctx_and_mem(env, |gles, mem| {
        let equation = mem.ptr_at(equation, 4 /* upper bound */);
        unsafe { gles.ClipPlanef(plane, equation) }
    })
}
fn glClipPlanex(env: &mut Environment, plane: GLenum, equation: ConstPtr<GLfixed>) {
    with_ctx_and_mem(env, |gles, mem| {
        let equation = mem.ptr_at(equation, 4 /* upper bound */);
        unsafe { gles.ClipPlanex(plane, equation) }
    })
}
fn glCullFace(env: &mut Environment, mode: GLenum) {
    with_ctx_and_mem(env, |gles, _mem| unsafe { gles.CullFace(mode) })
}
fn glDepthFunc(env: &mut Environment, func: GLenum) {
    with_ctx_and_mem(env, |gles, _mem| unsafe { gles.DepthFunc(func) })
}
fn glDepthMask(env: &mut Environment, flag: GLboolean) {
    with_ctx_and_mem(env, |gles, _mem| unsafe { gles.DepthMask(flag) })
}
fn glDepthRangef(env: &mut Environment, near: GLclampf, far: GLclampf) {
    with_ctx_and_mem(env, |gles, _mem| unsafe { gles.DepthRangef(near, far) })
}
fn glDepthRangex(env: &mut Environment, near: GLclampx, far: GLclampx) {
    with_ctx_and_mem(env, |gles, _mem| unsafe { gles.DepthRangex(near, far) })
}
fn glFrontFace(env: &mut Environment, mode: GLenum) {
    with_ctx_and_mem(env, |gles, _mem| unsafe { gles.FrontFace(mode) })
}
fn glPolygonOffset(env: &mut Environment, factor: GLfloat, units: GLfloat) {
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.PolygonOffset(factor, units)
    })
}
fn glPolygonOffsetx(env: &mut Environment, factor: GLfixed, units: GLfixed) {
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.PolygonOffsetx(factor, units)
    })
}
fn glSampleCoverage(env: &mut Environment, value: GLclampf, invert: GLboolean) {
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.SampleCoverage(value, invert)
    })
}
fn glSampleCoveragex(env: &mut Environment, value: GLclampx, invert: GLboolean) {
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.SampleCoveragex(value, invert)
    })
}
fn glShadeModel(env: &mut Environment, mode: GLenum) {
    with_ctx_and_mem(env, |gles, _mem| unsafe { gles.ShadeModel(mode) })
}
fn glScissor(env: &mut Environment, x: GLint, y: GLint, width: GLsizei, height: GLsizei) {
    env.framework_state.opengles.note_visual_call(
        "glScissor",
        [x as u32, y as u32, width as u32, height as u32],
    );
    // apply scale hack: assume framebuffer's size is larger than the app thinks
    // and scale scissor appropriately
    let factor = env.options.scale_hack.get() as GLsizei;
    let (x, y) = (x * factor, y * factor);
    let (width, height) = (width * factor, height * factor);
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.Scissor(x, y, width, height)
    })
}
fn glViewport(env: &mut Environment, x: GLint, y: GLint, width: GLsizei, height: GLsizei) {
    #[cfg(windows)]
    if env.options.display_trace && crate::phase1::automated() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static SAMPLES: AtomicUsize = AtomicUsize::new(0);
        let sample = SAMPLES.fetch_add(1, Ordering::Relaxed);
        if sample < 16 || matches!(sample, 30 | 60 | 120 | 240) {
            echo!("viewport32 {sample} origin={x},{y} size={width}x{height} lr={:#x} registers={:x?}",
                env.cpu.regs()[14], &env.cpu.regs()[4..12]);
        }
    }
    env.framework_state.opengles.note_visual_call(
        "glViewport",
        [x as u32, y as u32, width as u32, height as u32],
    );
    // apply scale hack: assume framebuffer's size is larger than the app thinks
    // and scale viewport appropriately
    let factor = env.options.scale_hack.get() as GLsizei;
    let (x, y) = (x * factor, y * factor);
    let (width, height) = (width * factor, height * factor);
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.Viewport(x, y, width, height)
    })
}
fn glLineWidth(env: &mut Environment, val: GLfloat) {
    with_ctx_and_mem(env, |gles, _mem| unsafe { gles.LineWidth(val) })
}
fn glLineWidthx(env: &mut Environment, val: GLfixed) {
    with_ctx_and_mem(env, |gles, _mem| unsafe { gles.LineWidthx(val) })
}
fn glStencilFunc(env: &mut Environment, func: GLenum, ref_: GLint, mask: GLuint) {
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.StencilFunc(func, ref_, mask)
    });
}
fn glStencilOp(env: &mut Environment, sfail: GLenum, dpfail: GLenum, dppass: GLenum) {
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.StencilOp(sfail, dpfail, dppass)
    });
}
fn glStencilMask(env: &mut Environment, mask: GLuint) {
    with_ctx_and_mem(env, |gles, _mem| unsafe { gles.StencilMask(mask) });
}
fn glLogicOp(env: &mut Environment, opcode: GLenum) {
    with_ctx_and_mem(env, |gles, _mem| unsafe { gles.LogicOp(opcode) });
}
// Points
fn glPointSize(env: &mut Environment, size: GLfloat) {
    with_ctx_and_mem(env, |gles, _mem| unsafe { gles.PointSize(size) })
}
fn glPointSizex(env: &mut Environment, size: GLfixed) {
    with_ctx_and_mem(env, |gles, _mem| unsafe { gles.PointSizex(size) })
}
fn glPointParameterf(env: &mut Environment, pname: GLenum, param: GLfloat) {
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.PointParameterf(pname, param)
    })
}
fn glPointParameterx(env: &mut Environment, pname: GLenum, param: GLfixed) {
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.PointParameterx(pname, param)
    })
}
fn glPointParameterfv(env: &mut Environment, pname: GLenum, params: ConstPtr<GLfloat>) {
    with_ctx_and_mem(env, |gles, mem| {
        let params = mem.ptr_at(params, 4 /* upper bound */);
        unsafe { gles.PointParameterfv(pname, params) }
    })
}
fn glPointParameterxv(env: &mut Environment, pname: GLenum, params: ConstPtr<GLfixed>) {
    with_ctx_and_mem(env, |gles, mem| {
        let params = mem.ptr_at(params, 4 /* upper bound */);
        unsafe { gles.PointParameterxv(pname, params) }
    })
}

// Lighting and materials
fn glFogf(env: &mut Environment, pname: GLenum, param: GLfloat) {
    with_ctx_and_mem(env, |gles, _mem| unsafe { gles.Fogf(pname, param) })
}
fn glFogx(env: &mut Environment, pname: GLenum, param: GLfixed) {
    with_ctx_and_mem(env, |gles, _mem| unsafe { gles.Fogx(pname, param) })
}
fn glFogfv(env: &mut Environment, pname: GLenum, params: ConstPtr<GLfloat>) {
    with_ctx_and_mem(env, |gles, mem| {
        let params = mem.ptr_at(params, 4 /* upper bound */);
        unsafe { gles.Fogfv(pname, params) }
    })
}
fn glFogxv(env: &mut Environment, pname: GLenum, params: ConstPtr<GLfixed>) {
    with_ctx_and_mem(env, |gles, mem| {
        let params = mem.ptr_at(params, 4 /* upper bound */);
        unsafe { gles.Fogxv(pname, params) }
    })
}
fn glLightf(env: &mut Environment, light: GLenum, pname: GLenum, param: GLfloat) {
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.Lightf(light, pname, param)
    })
}
fn glLightx(env: &mut Environment, light: GLenum, pname: GLenum, param: GLfixed) {
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.Lightx(light, pname, param)
    })
}
fn glLightfv(env: &mut Environment, light: GLenum, pname: GLenum, params: ConstPtr<GLfloat>) {
    with_ctx_and_mem(env, |gles, mem| {
        let params = mem.ptr_at(params, 4 /* upper bound */);
        unsafe { gles.Lightfv(light, pname, params) }
    })
}
fn glLightxv(env: &mut Environment, light: GLenum, pname: GLenum, params: ConstPtr<GLfixed>) {
    with_ctx_and_mem(env, |gles, mem| {
        let params = mem.ptr_at(params, 4 /* upper bound */);
        unsafe { gles.Lightxv(light, pname, params) }
    })
}
fn glLightModelf(env: &mut Environment, pname: GLenum, param: GLfloat) {
    with_ctx_and_mem(env, |gles, _mem| unsafe { gles.LightModelf(pname, param) })
}
fn glLightModelx(env: &mut Environment, pname: GLenum, param: GLfixed) {
    with_ctx_and_mem(env, |gles, _mem| unsafe { gles.LightModelx(pname, param) })
}
fn glLightModelfv(env: &mut Environment, pname: GLenum, params: ConstPtr<GLfloat>) {
    with_ctx_and_mem(env, |gles, mem| {
        let params = mem.ptr_at(params, 4 /* upper bound */);
        unsafe { gles.LightModelfv(pname, params) }
    })
}
fn glLightModelxv(env: &mut Environment, pname: GLenum, params: ConstPtr<GLfixed>) {
    with_ctx_and_mem(env, |gles, mem| {
        let params = mem.ptr_at(params, 4 /* upper bound */);
        unsafe { gles.LightModelxv(pname, params) }
    })
}
fn glMaterialf(env: &mut Environment, face: GLenum, pname: GLenum, param: GLfloat) {
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.Materialf(face, pname, param)
    })
}
fn glMaterialx(env: &mut Environment, face: GLenum, pname: GLenum, param: GLfixed) {
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.Materialx(face, pname, param)
    })
}
fn glMaterialfv(env: &mut Environment, face: GLenum, pname: GLenum, params: ConstPtr<GLfloat>) {
    with_ctx_and_mem(env, |gles, mem| {
        let params = mem.ptr_at(params, 4 /* upper bound */);
        unsafe { gles.Materialfv(face, pname, params) }
    })
}
fn glMaterialxv(env: &mut Environment, face: GLenum, pname: GLenum, params: ConstPtr<GLfixed>) {
    with_ctx_and_mem(env, |gles, mem| {
        let params = mem.ptr_at(params, 4 /* upper bound */);
        unsafe { gles.Materialxv(face, pname, params) }
    })
}

// Buffers
fn glIsBuffer(env: &mut Environment, buffer: GLuint) -> GLboolean {
    with_ctx_and_mem(env, |gles, _mem| unsafe { gles.IsBuffer(buffer) })
}
fn glGenBuffers(env: &mut Environment, n: GLsizei, buffers: MutPtr<GLuint>) {
    if n < 0 {
        guest_error(env, gles11::INVALID_VALUE);
        return;
    }
    with_ctx_and_mem(env, |gles, mem| {
        let n_usize: GuestUSize = n.try_into().unwrap();
        let buffers = mem.ptr_at_mut(buffers, n_usize);
        unsafe { gles.GenBuffers(n, buffers) }
    })
}
// Only mirror native ES2 index allocations. Keep one bounded copy per
// sharegroup for sizing transient uploads of guest vertex arrays.
fn mirror_name(env: &mut Environment, target: GLenum) -> Option<GLuint> {
    if !env.options.native_es2 || !matches!(target, ARRAY_BUFFER | ELEMENT_ARRAY_BUFFER)
        || !probe::active(env) { return None; }
    if target == ARRAY_BUFFER && probe::context(env).indices.borrow().is_empty() { return None; }
    let name = _get_currently_bound_buffer_object_name(env, target);
    (name != 0).then_some(name)
}

fn glDeleteBuffers(env: &mut Environment, n: GLsizei, buffers: ConstPtr<GLuint>) {
    if n < 0 {
        guest_error(env, gles11::INVALID_VALUE);
        return;
    }
    with_ctx_and_mem(env, |gles, mem| {
        let n_usize: GuestUSize = n.try_into().unwrap();
        let buffers = mem.ptr_at(buffers, n_usize);
        unsafe { gles.DeleteBuffers(n, buffers) }
    });
    if env.options.native_es2 && probe::active(env) {
        let mirrors = probe::context(env).indices.clone();
        let mut table = mirrors.borrow_mut();
        for i in 0..n as u32 { table.remove(&env.mem.read(buffers + i)); }
    }
    if let Some(table) = mappings(env) {
        if !table.borrow().is_empty() {
            for i in 0..n as u32 {
                let name = env.mem.read(buffers + i);
                if let Some((ptr, _)) = table.borrow_mut().remove(&name) {
                    env.mem.free(ptr);
                }
            }
        }
    }
}
fn glBindBuffer(env: &mut Environment, target: GLenum, buffer: GLuint) {
    with_ctx_and_mem(env, |gles, _mem| unsafe { gles.BindBuffer(target, buffer) })
}
#[cfg(windows)]
fn trace_buffer_upload(target: GLenum, size: GuestGLsizeiptr, data: *const GLvoid, sub:bool) {
    if !crate::phase1::art28() || size<256 { return; }
    thread_local! {
        static SEEN: std::cell::RefCell<std::collections::HashSet<(GLenum,GuestGLsizeiptr,bool,bool)>> = Default::default();
    }
    SEEN.with(|s| {
        let mut s=s.borrow_mut();
        let empty=data.is_null();
        if s.len()<1024 && s.insert((target,size,sub,empty)) {
            log!("ART_BUFFER target={target:x} size={size} sub={sub} empty={empty}");
        }
    });
}
fn glBufferData(
    env: &mut Environment,
    target: GLenum,
    size: GuestGLsizeiptr,
    data: ConstPtr<GLvoid>,
    usage: GLenum,
) {
    if size < 0 {
        guest_error(env, gles11::INVALID_VALUE);
        return;
    }
    let mapped = mappings(env).and_then(|table| {
        if table.borrow().is_empty() || !matches!(target, ARRAY_BUFFER | ELEMENT_ARRAY_BUFFER) {
            return None;
        }
        let name = _get_currently_bound_buffer_object_name(env, target);
        let active = table.borrow().contains_key(&name);
        active.then_some((table, name))
    });
    with_ctx_and_mem(env, |gles, mem| unsafe {
        let data = if data.is_null() {
            std::ptr::null()
        } else {
            mem.ptr_at(data.cast::<u8>(), size.try_into().unwrap())
                .cast()
        };
        #[cfg(windows)]
        trace_buffer_upload(target,size,data,false);
        gles.BufferData(target, size as HostGLsizeiptr, data, usage);
        // A successful replacement unmaps the old store. An invalid
        // request can leave it intact, so ask without consuming GL errors.
        if let Some((table, name)) = mapped {
            let mut active = 1;
            gles.GetBufferParameteriv(target, gles11::BUFFER_MAPPED_OES, &mut active);
            if active == 0 {
                if let Some((ptr, _)) = table.borrow_mut().remove(&name) {
                    mem.free(ptr);
                }
            }
        }
    });
    if let Some(name) = mirror_name(env, target) {
        if !matches!(usage, 0x88e0 | 0x88e4 | 0x88e8) { return; }
        let mirrors = probe::context(env).indices.clone();
        let mut table = mirrors.borrow_mut();
        table.remove(&name);
        if target == ELEMENT_ARRAY_BUFFER && size > 0
            && table.values().map(Vec::len).sum::<usize>() + size as usize <= 32 * 1024 * 1024 {
            let bytes = if data.is_null() { vec![0; size as usize] }
                else { env.mem.bytes_at(data.cast(), size as u32).to_vec() };
            table.insert(name, bytes);
        }
    }
}

fn glBufferSubData(
    env: &mut Environment,
    target: GLenum,
    offset: GuestGLintptr,
    size: GuestGLsizeiptr,
    data: ConstPtr<GLvoid>,
) {
    if size < 0 || offset < 0 {
        guest_error(env, gles11::INVALID_VALUE);
        return;
    }
    with_ctx_and_mem(env, |gles, mem| unsafe {
        let data = if data.is_null() {
            std::ptr::null()
        } else {
            mem.ptr_at(data.cast::<u8>(), size.try_into().unwrap())
                .cast()
        };
        #[cfg(windows)]
        trace_buffer_upload(target,size,data,true);
        gles.BufferSubData(target, offset as HostGLintptr, size as HostGLsizeiptr, data)
    });
    if let Some(name) = mirror_name(env, target) {
        let mirrors = probe::context(env).indices.clone();
        let mut table = mirrors.borrow_mut();
        if let Some(store) = table.get_mut(&name) {
            if offset >= 0 && size > 0 && !data.is_null() {
                if let Some(dst) = store.get_mut(offset as usize..offset as usize + size as usize) {
                    dst.copy_from_slice(env.mem.bytes_at(data.cast(), size as u32));
                }
            }
        }
    }
}

// OES_vertex_array_object
fn glBindVertexArrayOES(env: &mut Environment, array: GLuint) {
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.BindVertexArrayOES(array)
    })
}
fn glDeleteVertexArraysOES(env: &mut Environment, n: GLsizei, arrays: ConstPtr<GLuint>) {
    if n < 0 {
        guest_error(env, gles11::INVALID_VALUE);
        return;
    }
    with_ctx_and_mem(env, |gles, mem| {
        let n_usize: GuestUSize = n.try_into().unwrap();
        let arrays = mem.ptr_at(arrays, n_usize);
        unsafe { gles.DeleteVertexArraysOES(n, arrays) }
    })
}
fn glGenVertexArraysOES(env: &mut Environment, n: GLsizei, arrays: MutPtr<GLuint>) {
    if n < 0 {
        guest_error(env, gles11::INVALID_VALUE);
        return;
    }
    with_ctx_and_mem(env, |gles, mem| {
        let n_usize: GuestUSize = n.try_into().unwrap();
        let arrays = mem.ptr_at_mut(arrays, n_usize);
        unsafe { gles.GenVertexArraysOES(n, arrays) }
    })
}
fn glIsVertexArrayOES(env: &mut Environment, array: GLuint) -> GLboolean {
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.IsVertexArrayOES(array)
    })
}

// Non-pointers
fn glColor4f(env: &mut Environment, red: GLfloat, green: GLfloat, blue: GLfloat, alpha: GLfloat) {
    env.framework_state.opengles.note_visual_call(
        "glColor4f",
        [red.to_bits(), green.to_bits(), blue.to_bits(), alpha.to_bits()],
    );
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.Color4f(red, green, blue, alpha)
    })
}
fn glColor4x(env: &mut Environment, red: GLfixed, green: GLfixed, blue: GLfixed, alpha: GLfixed) {
    env.framework_state.opengles.note_visual_call(
        "glColor4x",
        [red as u32, green as u32, blue as u32, alpha as u32],
    );
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.Color4x(red, green, blue, alpha)
    })
}
fn glColor4ub(env: &mut Environment, red: GLubyte, green: GLubyte, blue: GLubyte, alpha: GLubyte) {
    env.framework_state.opengles.note_visual_call(
        "glColor4ub",
        [red as u32, green as u32, blue as u32, alpha as u32],
    );
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.Color4ub(red, green, blue, alpha)
    })
}
fn glNormal3f(env: &mut Environment, nx: GLfloat, ny: GLfloat, nz: GLfloat) {
    with_ctx_and_mem(env, |gles, _mem| unsafe { gles.Normal3f(nx, ny, nz) })
}
fn glNormal3x(env: &mut Environment, nx: GLfixed, ny: GLfixed, nz: GLfixed) {
    with_ctx_and_mem(env, |gles, _mem| unsafe { gles.Normal3x(nx, ny, nz) })
}

// Pointers

/// Helper for implementing OpenGL pointer setting functions.
///
/// One of the ugliest things in OpenGL is that, depending on dynamic state
/// (`ARRAY_BUFFER_BINDING` or `ELEMENT_ARRAY_BUFFER_BINDING`), the pointer
/// parameter of certain functions is either a pointer or an offset!
///
/// See also: [translate_pointer_or_offset_to_guest]
unsafe fn translate_pointer_or_offset_to_host(
    gles: &mut dyn GLES,
    mem: &Mem,
    pointer_or_offset: ConstVoidPtr,
    which_binding: GLenum,
) -> *const GLvoid {
    let mut buffer_binding = 0;
    gles.GetIntegerv(which_binding, &mut buffer_binding);
    if buffer_binding != 0 {
        let offset = pointer_or_offset.to_bits();
        offset as usize as *const _
    } else if pointer_or_offset.is_null() {
        std::ptr::null()
    } else {
        let pointer = pointer_or_offset;
        // We need to use an unchecked version of ptr_at to avoid crashing here
        // if dynamic state was disabled.
        // Also, bounds checking is hopeless here
        mem.unchecked_ptr_at(pointer.cast::<u8>(), 0)
            .cast::<GLvoid>()
    }
}

/// Helper for implementing OpenGL pointer retrieval.
///
/// Reverse of [translate_pointer_or_offset_to_host]. Depending on the value
/// of `VERTEX_ARRAY_BUFFER_BINDING`/`NORMAL_ARRAY_BUFFER_BINDING`/etc
/// (not to be confused with `ARRAY_BUFFER_BINDING`, only used when *setting*),
/// the pointer retrieved with `glGetPointerv` may actually be an offset.
///
/// See also: [translate_pointer_or_offset_to_host]
unsafe fn translate_pointer_or_offset_to_guest(
    gles: &mut dyn GLES,
    mem: &Mem,
    pointer_or_offset: *const GLvoid,
    which_binding: GLenum,
) -> ConstVoidPtr {
    let mut buffer_binding = 0;
    gles.GetIntegerv(which_binding, &mut buffer_binding);
    if buffer_binding != 0 {
        let offset = pointer_or_offset as usize;
        Ptr::from_bits(u32::try_from(offset).unwrap())
    } else if pointer_or_offset.is_null() {
        Ptr::null()
    } else {
        let pointer = pointer_or_offset;
        mem.host_ptr_to_guest_ptr(pointer)
    }
}

fn glColorPointer(
    env: &mut Environment,
    size: GLint,
    type_: GLenum,
    stride: GLsizei,
    pointer: ConstVoidPtr,
) {
    with_ctx_and_mem(env, |gles, mem| unsafe {
        let pointer =
            translate_pointer_or_offset_to_host(gles, mem, pointer, gles11::ARRAY_BUFFER_BINDING);
        gles.ColorPointer(size, type_, stride, pointer)
    })
}
fn glNormalPointer(env: &mut Environment, type_: GLenum, stride: GLsizei, pointer: ConstVoidPtr) {
    with_ctx_and_mem(env, |gles, mem| unsafe {
        let pointer =
            translate_pointer_or_offset_to_host(gles, mem, pointer, gles11::ARRAY_BUFFER_BINDING);
        gles.NormalPointer(type_, stride, pointer)
    })
}
fn glTexCoordPointer(
    env: &mut Environment,
    size: GLint,
    type_: GLenum,
    stride: GLsizei,
    pointer: ConstVoidPtr,
) {
    env.framework_state.opengles.note_visual_call(
        "glTexCoordPointer",
        [size as u32, type_, stride as u32, pointer.to_bits()],
    );
    with_ctx_and_mem(env, |gles, mem| unsafe {
        let pointer =
            translate_pointer_or_offset_to_host(gles, mem, pointer, gles11::ARRAY_BUFFER_BINDING);
        gles.TexCoordPointer(size, type_, stride, pointer)
    })
}
fn glVertexPointer(
    env: &mut Environment,
    size: GLint,
    type_: GLenum,
    stride: GLsizei,
    pointer: ConstVoidPtr,
) {
    env.framework_state.opengles.note_visual_call(
        "glVertexPointer",
        [size as u32, type_, stride as u32, pointer.to_bits()],
    );
    with_ctx_and_mem(env, |gles, mem| unsafe {
        let pointer =
            translate_pointer_or_offset_to_host(gles, mem, pointer, gles11::ARRAY_BUFFER_BINDING);
        gles.VertexPointer(size, type_, stride, pointer)
    })
}
fn glPointSizePointerOES(
    env: &mut Environment,
    type_: GLenum,
    stride: GLsizei,
    pointer: ConstVoidPtr,
) {
    env.framework_state.opengles.note_visual_call(
        "glPointSizePointerOES",
        [type_, stride as u32, pointer.to_bits(), 0],
    );
    with_ctx_and_mem(env, |gles, mem| unsafe {
        let pointer =
            translate_pointer_or_offset_to_host(gles, mem, pointer, gles11::ARRAY_BUFFER_BINDING);
        gles.PointSizePointerOES(type_, stride, pointer)
    })
}

// OES_matrix_palette
fn glCurrentPaletteMatrixOES(env: &mut Environment, matrix_palette_index: GLuint) {
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.CurrentPaletteMatrixOES(matrix_palette_index)
    })
}
fn glLoadPaletteFromModelViewMatrixOES(env: &mut Environment) {
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.LoadPaletteFromModelViewMatrixOES()
    })
}
fn glMatrixIndexPointerOES(
    env: &mut Environment,
    size: GLint,
    type_: GLenum,
    stride: GLsizei,
    pointer: ConstVoidPtr,
) {
    with_ctx_and_mem(env, |gles, mem| unsafe {
        let pointer =
            translate_pointer_or_offset_to_host(gles, mem, pointer, gles11::ARRAY_BUFFER_BINDING);
        gles.MatrixIndexPointerOES(size, type_, stride, pointer)
    })
}
fn glWeightPointerOES(
    env: &mut Environment,
    size: GLint,
    type_: GLenum,
    stride: GLsizei,
    pointer: ConstVoidPtr,
) {
    with_ctx_and_mem(env, |gles, mem| unsafe {
        let pointer =
            translate_pointer_or_offset_to_host(gles, mem, pointer, gles11::ARRAY_BUFFER_BINDING);
        gles.WeightPointerOES(size, type_, stride, pointer)
    })
}

// Drawing
fn probe_framebuffer_before_draw(env: &mut Environment, call: &str) {
    if env.diagnostics.is_none() { return; }
    let context = *env.framework_state.opengles.current_ctx_for_thread(env.current_thread);
    if context.is_none() { return; }
    let Some(sample) = env.framework_state.opengles.take_framebuffer_probe() else { return; };
    let caller = env.cpu.regs()[14];
    let (status, framebuffer, viewport, attachments) = with_ctx_and_mem(env, |gles, _| unsafe {
        let status = gles.CheckFramebufferStatusOES(gles11::FRAMEBUFFER_OES);
        let mut framebuffer = 0;
        let mut viewport = [0; 4];
        let mut attachments = [0; 6];
        // Inspect attachment object types/names only on the failing boundary.
        if status != gles11::FRAMEBUFFER_COMPLETE_OES {
            gles.GetIntegerv(gles11::FRAMEBUFFER_BINDING_OES, &mut framebuffer);
            gles.GetIntegerv(gles11::VIEWPORT, viewport.as_mut_ptr());
            if framebuffer != 0 {
                for (i, attachment) in [gles11::COLOR_ATTACHMENT0_OES, gles11::DEPTH_ATTACHMENT_OES, gles11::STENCIL_ATTACHMENT_OES].into_iter().enumerate() {
                    gles.GetFramebufferAttachmentParameterivOES(gles11::FRAMEBUFFER_OES, attachment, gles11::FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE_OES, &mut attachments[i * 2]);
                    if attachments[i * 2] != 0 { // GL_NONE
                        gles.GetFramebufferAttachmentParameterivOES(gles11::FRAMEBUFFER_OES, attachment, gles11::FRAMEBUFFER_ATTACHMENT_OBJECT_NAME_OES, &mut attachments[i * 2 + 1]);
                    }
                }
            }
        }
        (status, framebuffer, viewport, attachments)
    });
    if status != gles11::FRAMEBUFFER_COMPLETE_OES {
        env.framework_state.opengles.framebuffer_fault_captured = true;
        log!("First incomplete guest framebuffer: sample={sample}, before={call}, caller={caller:#x}, thread={}, context={context:?}, status={status:#x}, fbo={framebuffer}, viewport={viewport:?}, color/depth/stencil type+name={attachments:x?}; GL error flag untouched", env.current_thread);
        env.framework_state.opengles.log_gl_error_candidates("before incomplete guest draw", 0x506);
    } else if sample == 1 || sample == 512 {
        log!("Bounded framebuffer probe: sample={sample}/512, before={call}, context={context:?}, complete; GL error flag untouched");
    }
}

unsafe fn log_input_draw_state(
    gles: &mut dyn GLES,
    sample: u8,
    call: &str,
    mode: GLenum,
    count: GLsizei,
    detail: u32,
) {
    let mut viewport = [0; 4];
    let mut active_texture = 0;
    let mut client_active_texture = 0;
    let mut texture_binding = 0;
    let mut array_buffer = 0;
    let mut element_buffer = 0;
    let mut matrix_mode = 0;
    gles.GetIntegerv(gles11::VIEWPORT, viewport.as_mut_ptr());
    gles.GetIntegerv(gles11::ACTIVE_TEXTURE, &mut active_texture);
    gles.GetIntegerv(gles11::CLIENT_ACTIVE_TEXTURE, &mut client_active_texture);
    gles.GetIntegerv(gles11::TEXTURE_BINDING_2D, &mut texture_binding);
    gles.GetIntegerv(gles11::ARRAY_BUFFER_BINDING, &mut array_buffer);
    gles.GetIntegerv(gles11::ELEMENT_ARRAY_BUFFER_BINDING, &mut element_buffer);
    gles.GetIntegerv(gles11::MATRIX_MODE, &mut matrix_mode);
    let blend = gles.IsEnabled(gles11::BLEND);
    let texture_2d = gles.IsEnabled(gles11::TEXTURE_2D);
    let vertex_enabled = gles.IsEnabled(gles11::VERTEX_ARRAY);
    let texcoord_enabled = gles.IsEnabled(gles11::TEXTURE_COORD_ARRAY);
    let mut vertex = [0; 3];
    let mut texcoord = [0; 3];
    let mut vertex_buffer = 0;
    let mut texcoord_buffer = 0;
    let mut vertex_pointer = std::ptr::null();
    let mut texcoord_pointer = std::ptr::null();
    gles.GetIntegerv(gles11::VERTEX_ARRAY_SIZE, &mut vertex[0]);
    gles.GetIntegerv(gles11::VERTEX_ARRAY_TYPE, &mut vertex[1]);
    gles.GetIntegerv(gles11::VERTEX_ARRAY_STRIDE, &mut vertex[2]);
    gles.GetIntegerv(gles11::VERTEX_ARRAY_BUFFER_BINDING, &mut vertex_buffer);
    gles.GetPointerv(gles11::VERTEX_ARRAY_POINTER, &mut vertex_pointer);
    gles.GetIntegerv(gles11::TEXTURE_COORD_ARRAY_SIZE, &mut texcoord[0]);
    gles.GetIntegerv(gles11::TEXTURE_COORD_ARRAY_TYPE, &mut texcoord[1]);
    gles.GetIntegerv(gles11::TEXTURE_COORD_ARRAY_STRIDE, &mut texcoord[2]);
    gles.GetIntegerv(gles11::TEXTURE_COORD_ARRAY_BUFFER_BINDING, &mut texcoord_buffer);
    gles.GetPointerv(gles11::TEXTURE_COORD_ARRAY_POINTER, &mut texcoord_pointer);
    log!(
        "OpenGL ES bounded draw snapshot #{sample}: {call}, mode {mode:#x}, count {count}, detail {detail:#x}, viewport {:?}, active/client texture {active_texture:#x}/{client_active_texture:#x}, texture {texture_binding}, array/element buffers {array_buffer}/{element_buffer}, matrix {matrix_mode:#x}, blend {blend}, texture2D {texture_2d}, vertex=[enabled={vertex_enabled},buffer={vertex_buffer},size={},type={:#x},stride={},pointer={vertex_pointer:?}], texcoord=[enabled={texcoord_enabled},buffer={texcoord_buffer},size={},type={:#x},stride={},pointer={texcoord_pointer:?}]",
        viewport, vertex[0], vertex[1], vertex[2], texcoord[0], texcoord[1], texcoord[2]
    );
}

fn glDrawArrays(env: &mut Environment, mode: GLenum, first: GLint, count: GLsizei) {
    #[cfg(windows)]
    let _timer = crate::phase1::timed(1);
    probe_framebuffer_before_draw(env, "glDrawArrays");
    env.framework_state.opengles.note_visual_call(
        "glDrawArrays",
        [mode, first as u32, count as u32, 0],
    );
    env.framework_state.opengles.note_gl_error_candidate(
        "glDrawArrays",
        [mode, first as u32, count as u32, 0],
    );
    if env.options.test_es2 && probe::active(env) { return probe::draw(env,mode,first,count,None); }
    let diagnostic_sample = env
        .framework_state
        .opengles
        .take_input_draw_diagnostic();
    with_ctx_and_mem(env, |gles, mem| unsafe {
        if let Some(sample) = diagnostic_sample {
            log_input_draw_state(gles, sample, "glDrawArrays", mode, count, first as u32);
        }
        let fog_state_backup = clamp_fog_state_values(gles);
        #[cfg(windows)]
        crate::phase1::audit_quad(gles, mem, first, count, mode);
        if !gles.palette_draw(mem, mode, first, count, None)
            && !gles.byte_vertex_draw(mem, mode, first, count, None)
            && (mode != gles11::POINTS || !gles.point_array_draw(mem, first, count, None)) {
            #[cfg(windows)]
            let sample=crate::phase1::art_draw(gles,count);
            gles.DrawArrays(mode, first, count);
            #[cfg(windows)]
            crate::phase1::art_after(gles,sample);
            #[cfg(windows)]
            crate::phase1::cordy_probe(gles,"arrays",count,(0,0,480,320));
        }
        #[cfg(windows)]
        crate::phase1::frame_audit(gles, "draw", count);
        restore_fog_state_values(gles, fog_state_backup);
    })
}
fn glDrawElements(
    env: &mut Environment,
    mode: GLenum,
    count: GLsizei,
    type_: GLenum,
    indices: ConstVoidPtr,
) {
    #[cfg(windows)]
    let _timer = crate::phase1::timed(1);
    probe_framebuffer_before_draw(env, "glDrawElements");
    env.framework_state.opengles.note_visual_call(
        "glDrawElements",
        [mode, count as u32, type_, indices.to_bits()],
    );
    env.framework_state.opengles.note_gl_error_candidate(
        "glDrawElements",
        [mode, count as u32, type_, indices.to_bits()],
    );
    if env.options.test_es2 && probe::active(env) { return probe::draw(env,mode,0,count,Some((type_,indices))); }
    let diagnostic_sample = env
        .framework_state
        .opengles
        .take_input_draw_diagnostic();
    let guest_indices = indices.to_bits();
    with_ctx_and_mem(env, |gles, mem| unsafe {
        if let Some(sample) = diagnostic_sample {
            log_input_draw_state(
                gles,
                sample,
                "glDrawElements",
                mode,
                count,
                guest_indices,
            );
        }
        #[cfg(windows)]
        if diagnostic_sample.is_some() && crate::phase1::automated() {
            let mut ib = 0;
            gles.GetIntegerv(gles11::ELEMENT_ARRAY_BUFFER_BINDING, &mut ib);
            if ib > 0 {
                gles.pilot_mesh(mem, mode, count, type_, guest_indices as usize);
            }
        }
        let fog_state_backup = clamp_fog_state_values(gles);
        let indices = translate_pointer_or_offset_to_host(
            gles,
            mem,
            indices,
            gles11::ELEMENT_ARRAY_BUFFER_BINDING,
        );
        if !gles.palette_draw(mem, mode, 0, count, Some((type_, indices as usize)))
            && !gles.byte_vertex_draw(mem, mode, 0, count, Some((type_, indices as usize)))
            && (mode != gles11::POINTS || !gles.point_array_draw(mem, 0, count, Some((type_, indices as usize)))) {
            #[cfg(windows)]
            let restore = if mode == gles11::TRIANGLES && crate::phase1::cordy_local() {
                crate::phase1::cordy_vertices(gles, mem, guest_indices, type_, count)
            } else { None };
            #[cfg(windows)]
            let sample=crate::phase1::art_draw(gles,count);
            #[cfg(windows)]
            if sample.is_some() {gles.pilot_mesh(mem,mode,count,type_,indices as usize);}
            gles.DrawElements(mode, count, type_, indices);
            #[cfg(windows)]
            crate::phase1::art_after(gles,sample);
            #[cfg(windows)]
            {
                if let Some(matrix) = restore { gles.LoadMatrixf(matrix.as_ptr()); }
                crate::phase1::cordy_probe(gles,"elements",count,(0,0,480,320));
            }
        }
        #[cfg(windows)]
        crate::phase1::frame_audit(gles, "draw", count);
        restore_fog_state_values(gles, fog_state_backup);
    })
}

// Clearing
fn glClear(env: &mut Environment, mask: GLbitfield) {
    probe_framebuffer_before_draw(env, "glClear");
    env.framework_state.opengles.note_visual_call("glClear", [mask, 0, 0, 0]);
    env.framework_state
        .opengles
        .note_gl_error_candidate("glClear", [mask, 0, 0, 0]);
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.Clear(mask);
        #[cfg(windows)]
        crate::phase1::cordy_probe(gles,"clear",mask as i32,(0,0,480,320));
    });
}
fn glClearColor(
    env: &mut Environment,
    red: GLclampf,
    green: GLclampf,
    blue: GLclampf,
    alpha: GLclampf,
) {
    env.framework_state.opengles.note_visual_call(
        "glClearColor",
        [red.to_bits(), green.to_bits(), blue.to_bits(), alpha.to_bits()],
    );
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.ClearColor(red, green, blue, alpha)
    });
}
fn glClearColorx(
    env: &mut Environment,
    red: GLclampx,
    green: GLclampx,
    blue: GLclampx,
    alpha: GLclampx,
) {
    env.framework_state.opengles.note_visual_call(
        "glClearColorx",
        [red as u32, green as u32, blue as u32, alpha as u32],
    );
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.ClearColorx(red, green, blue, alpha)
    });
}
fn glClearDepthf(env: &mut Environment, depth: GLclampf) {
    with_ctx_and_mem(env, |gles, _mem| unsafe { gles.ClearDepthf(depth) });
}
fn glClearDepthx(env: &mut Environment, depth: GLclampx) {
    with_ctx_and_mem(env, |gles, _mem| unsafe { gles.ClearDepthx(depth) });
}
fn glClearStencil(env: &mut Environment, s: GLint) {
    with_ctx_and_mem(env, |gles, _mem| unsafe { gles.ClearStencil(s) });
}

// Matrix stack operations
fn glMatrixMode(env: &mut Environment, mode: GLenum) {
    env.framework_state
        .opengles
        .note_visual_call("glMatrixMode", [mode, 0, 0, 0]);
    with_ctx_and_mem(env, |gles, _mem| {
        unsafe { gles.MatrixMode(mode) };
    });
}
fn glLoadIdentity(env: &mut Environment) {
    with_ctx_and_mem(env, |gles, _mem| {
        unsafe { gles.LoadIdentity() };
    });
}
fn glLoadMatrixf(env: &mut Environment, m: ConstPtr<GLfloat>) {
    env.framework_state
        .opengles
        .note_visual_call("glLoadMatrixf", [m.to_bits(), 0, 0, 0]);
    with_ctx_and_mem(env, |gles, mem| {
        let m = mem.ptr_at(m, 16);
        unsafe { gles.LoadMatrixf(m) };
    });
}
fn glLoadMatrixx(env: &mut Environment, m: ConstPtr<GLfixed>) {
    env.framework_state
        .opengles
        .note_visual_call("glLoadMatrixx", [m.to_bits(), 0, 0, 0]);
    with_ctx_and_mem(env, |gles, mem| {
        let m = mem.ptr_at(m, 16);
        unsafe { gles.LoadMatrixx(m) };
    });
}
fn glMultMatrixf(env: &mut Environment, m: ConstPtr<GLfloat>) {
    env.framework_state
        .opengles
        .note_visual_call("glMultMatrixf", [m.to_bits(), 0, 0, 0]);
    with_ctx_and_mem(env, |gles, mem| {
        let m = mem.ptr_at(m, 16);
        unsafe { gles.MultMatrixf(m) };
    });
}
fn glMultMatrixx(env: &mut Environment, m: ConstPtr<GLfixed>) {
    env.framework_state
        .opengles
        .note_visual_call("glMultMatrixx", [m.to_bits(), 0, 0, 0]);
    with_ctx_and_mem(env, |gles, mem| {
        let m = mem.ptr_at(m, 16);
        unsafe { gles.MultMatrixx(m) };
    });
}
fn glPushMatrix(env: &mut Environment) {
    with_ctx_and_mem(env, |gles, _mem| {
        unsafe { gles.PushMatrix() };
    });
}
fn glPopMatrix(env: &mut Environment) {
    with_ctx_and_mem(env, |gles, _mem| {
        unsafe { gles.PopMatrix() };
    });
}
fn glOrthof(
    env: &mut Environment,
    left: GLfloat,
    right: GLfloat,
    bottom: GLfloat,
    top: GLfloat,
    near: GLfloat,
    far: GLfloat,
) {
    with_ctx_and_mem(env, |gles, _mem| {
        unsafe { gles.Orthof(left, right, bottom, top, near, far) };
    });
}
fn glOrthox(
    env: &mut Environment,
    left: GLfixed,
    right: GLfixed,
    bottom: GLfixed,
    top: GLfixed,
    near: GLfixed,
    far: GLfixed,
) {
    with_ctx_and_mem(env, |gles, _mem| {
        unsafe { gles.Orthox(left, right, bottom, top, near, far) };
    });
}
fn glFrustumf(
    env: &mut Environment,
    left: GLfloat,
    right: GLfloat,
    bottom: GLfloat,
    top: GLfloat,
    near: GLfloat,
    far: GLfloat,
) {
    with_ctx_and_mem(env, |gles, _mem| {
        unsafe { gles.Frustumf(left, right, bottom, top, near, far) };
    });
}
fn glFrustumx(
    env: &mut Environment,
    left: GLfixed,
    right: GLfixed,
    bottom: GLfixed,
    top: GLfixed,
    near: GLfixed,
    far: GLfixed,
) {
    with_ctx_and_mem(env, |gles, _mem| {
        unsafe { gles.Frustumx(left, right, bottom, top, near, far) };
    });
}
fn glRotatef(env: &mut Environment, angle: GLfloat, x: GLfloat, y: GLfloat, z: GLfloat) {
    with_ctx_and_mem(env, |gles, _mem| {
        unsafe { gles.Rotatef(angle, x, y, z) };
    });
}
fn glRotatex(env: &mut Environment, angle: GLfixed, x: GLfixed, y: GLfixed, z: GLfixed) {
    with_ctx_and_mem(env, |gles, _mem| {
        unsafe { gles.Rotatex(angle, x, y, z) };
    });
}
fn glScalef(env: &mut Environment, x: GLfloat, y: GLfloat, z: GLfloat) {
    with_ctx_and_mem(env, |gles, _mem| {
        unsafe { gles.Scalef(x, y, z) };
    });
}
fn glScalex(env: &mut Environment, x: GLfixed, y: GLfixed, z: GLfixed) {
    with_ctx_and_mem(env, |gles, _mem| {
        unsafe { gles.Scalex(x, y, z) };
    });
}
fn glTranslatef(env: &mut Environment, x: GLfloat, y: GLfloat, z: GLfloat) {
    with_ctx_and_mem(env, |gles, _mem| {
        unsafe { gles.Translatef(x, y, z) };
    });
}
fn glTranslatex(env: &mut Environment, x: GLfixed, y: GLfixed, z: GLfixed) {
    with_ctx_and_mem(env, |gles, _mem| {
        unsafe { gles.Translatex(x, y, z) };
    });
}

// Textures
fn glPixelStorei(env: &mut Environment, pname: GLenum, param: GLint) {
    if !matches!(pname, gles11::PACK_ALIGNMENT | gles11::UNPACK_ALIGNMENT) {
        return guest_error(env, gles11::INVALID_ENUM);
    }
    if !matches!(param, 1 | 2 | 4 | 8) {
        return guest_error(env, gles11::INVALID_VALUE);
    }
    with_ctx_and_mem(env, |gles, _mem| unsafe { gles.PixelStorei(pname, param) })
}
fn glReadPixels(
    env: &mut Environment,
    x: GLint,
    y: GLint,
    width: GLsizei,
    height: GLsizei,
    format: GLenum,
    type_: GLenum,
    pixels: MutVoidPtr,
) {
    if width < 0 || height < 0 {
        guest_error(env, gles11::INVALID_VALUE);
        return;
    }
    let Some(size) = transfer_bytes(env, width, height, format, type_, gles11::PACK_ALIGNMENT) else { return };
    #[cfg(windows)]
    let _timer = crate::phase1::timed(3);
    with_ctx_and_mem(env, |gles, mem| {
        let pixels = {
            mem.ptr_at_mut(pixels.cast::<u8>(), size).cast::<GLvoid>()
        };
        unsafe { gles.ReadPixels(x, y, width, height, format, type_, pixels) }
    })
}
fn glGenTextures(env: &mut Environment, n: GLsizei, textures: MutPtr<GLuint>) {
    if n < 0 {
        guest_error(env, gles11::INVALID_VALUE);
        return;
    }
    with_ctx_and_mem(env, |gles, mem| {
        let n_usize: GuestUSize = n.try_into().unwrap();
        let textures = mem.ptr_at_mut(textures, n_usize);
        unsafe { gles.GenTextures(n, textures) }
    })
}
fn glDeleteTextures(env: &mut Environment, n: GLsizei, textures: ConstPtr<GLuint>) {
    if n < 0 {
        guest_error(env, gles11::INVALID_VALUE);
        return;
    }
    if n > 0 {
        if let Some(ctx) = *env.framework_state.opengles.current_ctx_for_thread(env.current_thread) {
            let mut map = env.objc.borrow::<EAGLContextHostObject>(ctx).draw_textures.borrow_mut();
            for i in 0..n {let name = env.mem.read(textures + i as u32); if name != 0 {map.remove(&name);}}
        }
    }
    with_ctx_and_mem(env, |gles, mem| {
        let n_usize: GuestUSize = n.try_into().unwrap();
        let textures = mem.ptr_at(textures, n_usize);
        unsafe { gles.DeleteTextures(n, textures) }
    })
}
fn glActiveTexture(env: &mut Environment, texture: GLenum) {
    with_ctx_and_mem(env, |gles, _mem| unsafe { gles.ActiveTexture(texture) })
}
fn glIsTexture(env: &mut Environment, texture: GLuint) -> GLboolean {
    with_ctx_and_mem(env, |gles, _mem| unsafe { gles.IsTexture(texture) })
}
fn update_texture(env: &mut Environment, update: impl FnOnce(&mut super::eagl::DrawTexture)) {
    update_image(env, gles11::TEXTURE_2D, update)
}
fn update_image(env: &mut Environment, target: GLenum, update: impl FnOnce(&mut super::eagl::DrawTexture)) {
    let Some(ctx) = *env.framework_state.opengles.current_ctx_for_thread(env.current_thread) else {return};
    let name = match target {
        gles11::TEXTURE_2D => with_ctx_and_mem(env, |g,_| unsafe {
            let mut binding = 0;
            g.GetIntegerv(gles11::TEXTURE_BINDING_2D, &mut binding);
            binding as GLuint
        }),
        0x8515..=0x851a if env.options.test_es2 => {
            let Some(cube) = probe::scalar(env, 0x8514) else { return };
            cube as GLuint
        }
        _ => return,
    };
    let mut map = env.objc.borrow::<EAGLContextHostObject>(ctx).draw_textures.borrow_mut();
    update(map.entry(name).or_default());
}

// OES_draw_texture uses window coordinates. Z is normalized, never scaled.
fn draw_rect([x,y,z,w,h]: [f32; 5], scale: f32) -> Option<[f32; 5]> {
    (w > 0.0 && h > 0.0).then_some([x*scale, y*scale, z, w*scale, h*scale])
}

fn guest_error(env: &mut Environment, error: GLenum) {
    if let Some(ctx) = *env.framework_state.opengles.current_ctx_for_thread(env.current_thread) {
        let slot = &mut env.objc.borrow_mut::<EAGLContextHostObject>(ctx).guest_error;
        if *slot == 0 { *slot = error; }
    }
}

fn draw_tex(env: &mut Environment, values: [f32; 5]) {
    let Some(ctx) = *env.framework_state.opengles.current_ctx_for_thread(env.current_thread) else { return };
    let Some(rect) = draw_rect(values, env.options.scale_hack.get() as f32) else {
        guest_error(env, 0x0501); // GL_INVALID_VALUE
        return;
    };
    let map = env.objc.borrow::<EAGLContextHostObject>(ctx).draw_textures.clone();
    with_ctx_and_mem(env, |g,_| unsafe { super::eagl::draw_texture(g,&map.borrow(),rect) });
}

macro_rules! draw_tex_entry {
    ($scalar:ident, $vector:ident, $ty:ty, $convert:expr) => {
        fn $scalar(env: &mut Environment, x:$ty, y:$ty, z:$ty, w:$ty, h:$ty) {
            draw_tex(env, [x,y,z,w,h].map($convert))
        }
        fn $vector(env: &mut Environment, ptr: ConstPtr<$ty>) {
            let values: [$ty; 5] = std::array::from_fn(|i| env.mem.read(ptr + i as u32));
            draw_tex(env, values.map($convert))
        }
    }
}
draw_tex_entry!(glDrawTexiOES, glDrawTexivOES, GLint, |v| v as f32);
draw_tex_entry!(glDrawTexsOES, glDrawTexsvOES, i16, f32::from);
draw_tex_entry!(glDrawTexfOES, glDrawTexfvOES, GLfloat, |v| v);
draw_tex_entry!(glDrawTexxOES, glDrawTexxvOES, GLfixed, crate::gles::util::fixed_to_float);

#[test]
fn phase33_draw_texture_coordinates() {
    let fixed = [-32768,65536,32768,131072,163840].map(crate::gles::util::fixed_to_float);
    assert_eq!(draw_rect(fixed, 2.0), Some([-1.0,2.0,0.5,4.0,5.0]));
    assert_eq!(draw_rect([0.0,0.0,0.0,-1.0,2.0], 1.0), None);
}

fn glBindTexture(env: &mut Environment, target: GLenum, texture: GLuint) {
    env.framework_state
        .opengles
        .note_visual_call("glBindTexture", [target, texture, 0, 0]);
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.BindTexture(target, texture)
    })
}
fn glTexParameteri(env: &mut Environment, target: GLenum, pname: GLenum, param: GLint) {
    // Crop rectangles require a four-component vector.
    if pname == gles11::TEXTURE_CROP_RECT_OES {
        return;
    }
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.TexParameteri(target, pname, param)
    })
}
fn glTexParameterf(env: &mut Environment, target: GLenum, pname: GLenum, param: GLfloat) {
    // See above.
    if pname == gles11::TEXTURE_CROP_RECT_OES {
        return;
    }
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.TexParameterf(target, pname, param)
    })
}
fn glTexParameterx(env: &mut Environment, target: GLenum, pname: GLenum, param: GLfixed) {
    // See above.
    if pname == gles11::TEXTURE_CROP_RECT_OES {
        return;
    }
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.TexParameterx(target, pname, param)
    })
}
fn glTexParameteriv(env: &mut Environment, target: GLenum, pname: GLenum, params: ConstPtr<GLint>) {
    // See above.
    if pname == gles11::TEXTURE_CROP_RECT_OES {
        if target == gles11::TEXTURE_2D {
            let v = [0u32,1,2,3].map(|i| env.mem.read(params + i));
            update_texture(env, |info| info.crop = v);
        }
        return;
    }
    with_ctx_and_mem(env, |gles, mem| unsafe {
        let params = mem.ptr_at(params, 1 /* upper bound */);
        gles.TexParameteriv(target, pname, params)
    })
}
fn glTexParameterfv(
    env: &mut Environment,
    target: GLenum,
    pname: GLenum,
    params: ConstPtr<GLfloat>,
) {
    // See above.
    if pname == gles11::TEXTURE_CROP_RECT_OES {
        if target == gles11::TEXTURE_2D {
            let v = [0u32,1,2,3].map(|i| env.mem.read(params + i));
            update_texture(env, |info| info.crop = v.map(|x| x.round() as i32));
        }
        return;
    }
    with_ctx_and_mem(env, |gles, mem| unsafe {
        let params = mem.ptr_at(params, 1 /* upper bound */);
        gles.TexParameterfv(target, pname, params)
    })
}
fn glTexParameterxv(
    env: &mut Environment,
    target: GLenum,
    pname: GLenum,
    params: ConstPtr<GLfixed>,
) {
    // See above.
    if pname == gles11::TEXTURE_CROP_RECT_OES {
        if target == gles11::TEXTURE_2D {
            let v = [0u32,1,2,3].map(|i| env.mem.read(params + i));
            update_texture(env, |info| info.crop = v.map(|x| x / 65536));
        }
        return;
    }
    with_ctx_and_mem(env, |gles, mem| unsafe {
        let params = mem.ptr_at(params, 1 /* upper bound */);
        gles.TexParameterxv(target, pname, params)
    })
}
// Only the start of the next row needs alignment. Do not require trailing
// padding after the final row, or let a transfer wrap the guest address space.
fn pixel_span(row: u32, height: u32, alignment: u32) -> Option<u32> {
    if height < 2 { return Some(row * height); }
    let stride = row.checked_add(alignment - 1)? & !(alignment - 1);
    stride.checked_mul(height - 1)?.checked_add(row)
}

fn transfer_bytes(env: &mut Environment, width: GLsizei, height: GLsizei,
                  format: GLenum, kind: GLenum, alignment: GLenum) -> Option<u32> {
    let channels = match format {
        gles11::ALPHA | gles11::LUMINANCE => 1,
        gles11::LUMINANCE_ALPHA => 2,
        gles11::RGB => 3,
        gles11::RGBA | gles11::BGRA_EXT => 4,
        _ => { guest_error(env, gles11::INVALID_ENUM); return None; }
    };
    let bpp = match kind {
        gles11::UNSIGNED_BYTE => channels,
        gles11::UNSIGNED_SHORT_5_6_5 | gles11::UNSIGNED_SHORT_4_4_4_4
            | gles11::UNSIGNED_SHORT_5_5_5_1 => 2,
        _ => { guest_error(env, gles11::INVALID_ENUM); return None; }
    };
    let span = (width as u32).checked_mul(bpp).and_then(|row| {
        let align = if height > 1 && row % 8 != 0 {
            with_ctx_and_mem(env, |gles, _| unsafe {
                let mut a = 4;
                gles.GetIntegerv(alignment, &mut a);
                a as u32
            })
        } else { 1 };
        if !matches!(align, 1 | 2 | 4 | 8) { return None; }
        pixel_span(row, height as u32, align)
    });
    if span.is_none() { guest_error(env, gles11::INVALID_VALUE); }
    span
}

#[test]
fn pixel_rows_only_pad_between_scanlines() {
    assert_eq!(pixel_span(3, 3, 4), Some(11));
    assert_eq!(pixel_span(4, 2, 8), Some(12));
    assert_eq!(pixel_span(4, 0, 8), Some(0));
    assert_eq!(pixel_span(u32::MAX, 1, 8), Some(u32::MAX));
    assert_eq!(pixel_span(u32::MAX, 2, 8), None);
    assert_eq!(pixel_span(8, u32::MAX, 1), None);
}

fn glTexImage2D(
    env: &mut Environment,
    target: GLenum,
    level: GLint,
    internalformat: GLint,
    width: GLsizei,
    height: GLsizei,
    border: GLint,
    format: GLenum,
    type_: GLenum,
    pixels: ConstVoidPtr,
) {
    if width < 0 || height < 0 || border != 0 || level < 0 {
        guest_error(env, gles11::INVALID_VALUE);
        return;
    }
    let size = if pixels.is_null() {
        0 // No guest read. Leave allocation-only formats to the driver.
    } else {
        let Some(size) = transfer_bytes(env, width, height, format, type_, gles11::UNPACK_ALIGNMENT) else { return };
        size
    };
    if width > 0 && height > 0 {
        update_image(env, target, |info| {
            if level == 0 && target == gles11::TEXTURE_2D { info.size = [width,height]; }
            info.pvrtc.remove(&(target, level));
        });
    }
    #[cfg(windows)]
    let _timer = crate::phase1::timed(2);
    env.framework_state.opengles.note_visual_call(
        "glTexImage2D",
        [
            target,
            ((level as u32) << 16) | (internalformat as u32 & 0xffff),
            ((width as u32) << 16) | (height as u32 & 0xffff),
            pixels.to_bits(),
        ],
    );
    #[cfg(windows)]
    if crate::phase1::automated() {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if true && N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)<96 {
            log!("pixels26 tex {}x{} addr={:?} fmt={:x} lr={:x}",width,height,pixels,format,env.cpu.regs()[14]);
        }
    }
    with_ctx_and_mem(env, |gles, mem| unsafe {
        let pixels = if pixels.is_null() {
            std::ptr::null()
        } else {
            #[cfg(windows)]
            if level == 0 && crate::phase1::automated() {
            static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            if COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 48 {
                let mut tex = 0;
                gles.GetIntegerv(gles11::TEXTURE_BINDING_2D, &mut tex);
                log!("upload28 tex={tex} {width}x{height} type_={type_:x}");
            }
        }
            #[cfg(windows)]
            if level==0 && target==gles11::TEXTURE_2D && crate::phase1::art28() {
                crate::phase1::art_upload(gles,width,height,format,mem.bytes_at(pixels.cast::<u8>(),size));
            }
            mem.ptr_at(pixels.cast::<u8>(), size).cast::<GLvoid>()
        };
        gles.TexImage2D(
            target,
            level,
            internalformat,
            width,
            height,
            border,
            format,
            type_,
            pixels,
        )
    })
}
fn glTexSubImage2D(
    env: &mut Environment,
    target: GLenum,
    level: GLint,
    xoffset: GLint,
    yoffset: GLint,
    width: GLsizei,
    height: GLsizei,
    format: GLenum,
    type_: GLenum,
    pixels: ConstVoidPtr,
) {
    if width < 0 || height < 0 || level < 0 {
        guest_error(env, gles11::INVALID_VALUE);
        return;
    }
    let Some(size) = transfer_bytes(env, width, height, format, type_, gles11::UNPACK_ALIGNMENT) else { return };
    #[cfg(windows)]
    let _timer = crate::phase1::timed(2);
    env.framework_state.opengles.note_visual_call(
        "glTexSubImage2D",
        [
            target,
            ((xoffset as u32) << 16) | (yoffset as u32 & 0xffff),
            ((width as u32) << 16) | (height as u32 & 0xffff),
            pixels.to_bits(),
        ],
    );
    with_ctx_and_mem(env, |gles, mem| unsafe {
        let pixels = if pixels.is_null() {
            std::ptr::null()
        } else {
            mem.ptr_at(pixels.cast::<u8>(), size).cast::<GLvoid>()
        };
        gles.TexSubImage2D(
            target, level, xoffset, yoffset, width, height, format, type_, pixels,
        )
    })
}
// IMG_texture_compression_pvrtc v1.3. Reject malformed blocks before
// invoking the software decoder. Small mip levels still occupy four blocks.
fn valid_pvrtc(level: GLint, w: GLsizei, h: GLsizei, fmt: GLenum, bytes: GLsizei) -> bool {
    if !(0..=14).contains(&level) || !(1..=16384).contains(&w) || !(1..=16384).contains(&h)
        || !(w as u32).is_power_of_two() || !(h as u32).is_power_of_two() { return false; }
    let (min_w, divisor) = if fmt & 1 == 1 { (16, 4) } else { (8, 2) };
    bytes == w.max(min_w) * h.max(8) / divisor
}
fn glCompressedTexSubImage2D(env: &mut Environment, target: GLenum, level: GLint,
    x: GLint, y: GLint, w: GLsizei, h: GLsizei, format: GLenum, bytes: GLsizei, data: ConstVoidPtr) {
    if !(0x8c00..=0x8c03).contains(&format) {
        guest_error(env, gles11::INVALID_ENUM);
        return;
    }
    let mut image = None;
    update_image(env, target, |info| image = info.pvrtc.get(&(target, level)).copied());
    if x != 0 || y != 0 || image != Some((format, w, h)) {
        guest_error(env, gles11::INVALID_OPERATION);
        return;
    }
    // The extension permits only complete replacements. Preserve the existing
    // level's dimensions, format and all texture parameters.
    glCompressedTexImage2D(env, target, level, format, w, h, 0, bytes, data)
}
fn glCompressedTexImage2D(
    env: &mut Environment,
    target: GLenum,
    level: GLint,
    internalformat: GLenum,
    width: GLsizei,
    height: GLsizei,
    border: GLint,
    image_size: GLsizei,
    data: ConstVoidPtr,
) {
    if width < 0 || height < 0 || image_size < 0 || border != 0 {
        guest_error(env, gles11::INVALID_VALUE);
        return;
    }
    if (0x8c00..=0x8c03).contains(&internalformat) {
        if border != 0 || !valid_pvrtc(level, width, height, internalformat, image_size) || data.is_null() {
            guest_error(env, gles11::INVALID_VALUE);
            return;
        }
    }
    if width > 0 && height > 0 {
        update_image(env, target, |info| {
            if level == 0 && target == gles11::TEXTURE_2D { info.size = [width,height]; }
            if (0x8c00..=0x8c03).contains(&internalformat) {
                info.pvrtc.insert((target, level), (internalformat, width, height));
            } else { info.pvrtc.remove(&(target, level)); }
        });
    }
    env.framework_state.opengles.note_visual_call(
        "glCompressedTexImage2D",
        [target, internalformat, ((width as u32) << 16) | (height as u32 & 0xffff), image_size as u32],
    );
    with_ctx_and_mem(env, |gles, mem| unsafe {
        #[cfg(windows)]
        if level == 0 && crate::phase1::automated() {
            static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            if COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 48 {
                let mut tex = 0;
                gles.GetIntegerv(gles11::TEXTURE_BINDING_2D, &mut tex);
                log!("upload28 tex={tex} {width}x{height} internalformat={internalformat:x}");
            }
        }
        #[cfg(windows)]
        if level==0 && target==gles11::TEXTURE_2D && crate::phase1::art28() && !data.is_null() && image_size>0 {
            crate::phase1::art_upload(gles,width,height,internalformat,mem.bytes_at(data.cast::<u8>(),image_size as u32));
            if crate::phase1::cordy_local() && width==512 && height==512 && internalformat==0x8c00 && border==0 {
                let mut tex=0;
                gles.GetIntegerv(gles11::TEXTURE_BINDING_2D,&mut tex);
                if let Some(pixels)=crate::phase1::unity_art::cordy_font(tex,mem.bytes_at(data.cast::<u8>(),image_size as u32)) {
                    return gles.TexImage2D(target,level,gles11::RGBA as _,width,height,border,gles11::RGBA,gles11::UNSIGNED_BYTE,pixels.as_ptr().cast());
                }
            }
        }
        let data = mem
            .ptr_at(data.cast::<u8>(), image_size.try_into().unwrap())
            .cast();
        gles.CompressedTexImage2D(
            target,
            level,
            internalformat,
            width,
            height,
            border,
            image_size,
            data,
        )
    })
}
fn glCopyTexImage2D(
    env: &mut Environment,
    target: GLenum,
    level: GLint,
    internalformat: GLenum,
    x: GLint,
    y: GLint,
    width: GLsizei,
    height: GLsizei,
    border: GLint,
) {
    if width > 0 && height > 0 {
        update_image(env, target, |info| {
            if level == 0 && target == gles11::TEXTURE_2D { info.size = [width,height]; }
            info.pvrtc.remove(&(target, level));
        });
    }
    env.framework_state.opengles.note_visual_call(
        "glCopyTexImage2D",
        [target, internalformat, ((width as u32) << 16) | (height as u32 & 0xffff), ((x as u32) << 16) | (y as u32 & 0xffff)],
    );
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.CopyTexImage2D(target, level, internalformat, x, y, width, height, border)
    })
}
fn glCopyTexSubImage2D(
    env: &mut Environment,
    target: GLenum,
    level: GLint,
    xoffset: GLint,
    yoffset: GLint,
    x: GLint,
    y: GLint,
    width: GLsizei,
    height: GLsizei,
) {
    env.framework_state.opengles.note_visual_call(
        "glCopyTexSubImage2D",
        [target, ((xoffset as u32) << 16) | (yoffset as u32 & 0xffff), ((width as u32) << 16) | (height as u32 & 0xffff), ((x as u32) << 16) | (y as u32 & 0xffff)],
    );
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.CopyTexSubImage2D(target, level, xoffset, yoffset, x, y, width, height)
    })
}
fn glTexEnvf(env: &mut Environment, target: GLenum, pname: GLenum, param: GLfloat) {
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.TexEnvf(target, pname, param)
    })
}
fn glTexEnvx(env: &mut Environment, target: GLenum, pname: GLenum, param: GLfixed) {
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.TexEnvx(target, pname, param)
    })
}
fn glTexEnvi(env: &mut Environment, target: GLenum, pname: GLenum, param: GLint) {
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.TexEnvi(target, pname, param)
    })
}
fn glTexEnvfv(env: &mut Environment, target: GLenum, pname: GLenum, params: ConstPtr<GLfloat>) {
    assert!(
        target == gles11::TEXTURE_ENV || target == gles11::TEXTURE_FILTER_CONTROL_EXT,
        "target {target:#x}, pname {pname:#x}"
    );
    // TODO: GL_POINT_SPRITE_OES
    with_ctx_and_mem(env, |gles, mem| {
        let params = mem.ptr_at(params, 4 /* upper bound */);
        unsafe { gles.TexEnvfv(target, pname, params) }
    })
}
fn glTexEnvxv(env: &mut Environment, target: GLenum, pname: GLenum, params: ConstPtr<GLfixed>) {
    // TODO: GL_POINT_SPRITE_OES
    assert!(target == gles11::TEXTURE_ENV);
    with_ctx_and_mem(env, |gles, mem| {
        let params = mem.ptr_at(params, 4 /* upper bound */);
        unsafe { gles.TexEnvxv(target, pname, params) }
    })
}
fn glTexEnviv(env: &mut Environment, target: GLenum, pname: GLenum, params: ConstPtr<GLint>) {
    // TODO: GL_POINT_SPRITE_OES
    assert!(target == gles11::TEXTURE_ENV);
    with_ctx_and_mem(env, |gles, mem| {
        let params = mem.ptr_at(params, 4 /* upper bound */);
        unsafe { gles.TexEnviv(target, pname, params) }
    })
}

fn glMultiTexCoord4f(
    env: &mut Environment,
    target: GLenum,
    s: GLfloat,
    t: GLfloat,
    r: GLfloat,
    q: GLfloat,
) {
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.MultiTexCoord4f(target, s, t, r, q)
    })
}
fn glMultiTexCoord4x(
    env: &mut Environment,
    target: GLenum,
    s: GLfixed,
    t: GLfixed,
    r: GLfixed,
    q: GLfixed,
) {
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.MultiTexCoord4x(target, s, t, r, q)
    })
}

// SDL owns a nonzero window framebuffer on iOS. Hide exactly that
// name from guest calls. Bindings inside the renderer stay in host space.
// On hosts without a reserved name the translation is the identity.
#[derive(Clone, Copy)]
pub(super) struct FramebufferNames(pub(super) GLuint);

impl FramebufferNames {
    fn current(env: &mut Environment) -> Self {
        let ctx = *env.framework_state.opengles.current_ctx_for_thread(env.current_thread);
        Self(ctx.map_or(0, |c| env.objc.borrow::<EAGLContextHostObject>(c).drawable_framebuffer))
    }

    pub(super) fn guest(self, host: GLuint) -> GLuint {
        if self.0 == 0 || host < self.0 { host }
        else if host == self.0 { 0 }
        else { host - 1 }
    }

    pub(super) fn host(self, guest: GLuint) -> Option<GLuint> {
        if self.0 == 0 || guest < self.0 { Some(guest) }
        else { guest.checked_add(1) }
    }
}

#[test]
fn framebuffer_names_keep_window_private_and_guest_targets_distinct() {
    for reserved in [0, 1, 5, GLuint::MAX] {
        let names = FramebufferNames(reserved);
        assert_eq!(names.guest(reserved), 0);
        assert_eq!(names.host(0), Some(0));
        for host in [1, 2, 3, 4, 5, 6, 7, GLuint::MAX] {
            if host != reserved { assert_eq!(names.host(names.guest(host)), Some(host)); }
        }
        if reserved != 0 { assert_eq!(names.host(GLuint::MAX), None); }
    }
    assert_eq!(FramebufferNames(1).host(1), Some(2));
}

#[test]
fn early_graphics_query_neither_populates_nor_reads_shared_cache() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    assert!(glGetString(env, gles11::EXTENSIONS).is_null());
    assert!(env.framework_state.opengles.strings_cache.is_empty());
    let ptr = env.mem.alloc_and_write_cstr(b"example");
    env.framework_state.opengles.strings_cache.insert(gles11::EXTENSIONS, ptr.cast_const());
    assert!(glGetString(env, gles11::EXTENSIONS).is_null());
    env.framework_state.opengles.strings_cache.clear();
    env.mem.free(ptr.cast());
}

#[test]
fn framebuffer_queries_without_context_leave_storage_untouched() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let output = env.mem.alloc_and_write(47i32);
    glGetIntegerv(env, gles11::FRAMEBUFFER_BINDING_OES, output);
    assert_eq!(env.mem.read(output), 47);
    env.mem.free(output.cast());
}

fn guest_fb_binding(env: &mut Environment) -> Option<GLuint> {
    let names = FramebufferNames::current(env);
    with_ctx_and_mem(env, |g,_| {
        let mut host = 0;
        unsafe { g.GetIntegerv(gles11::FRAMEBUFFER_BINDING_OES, &mut host) };
        Some(names.guest(host as GLuint))
    })
}

// OES_framebuffer_object
fn glGenFramebuffersOES(env: &mut Environment, n: GLsizei, framebuffers: MutPtr<GLuint>) {
    if n < 0 {
        guest_error(env, gles11::INVALID_VALUE);
        return;
    }
    let names = FramebufferNames::current(env);
    with_ctx_and_mem(env, |gles, mem| {
        let n_usize: GuestUSize = n.try_into().unwrap();
        let out = mem.ptr_at_mut(framebuffers, n_usize);
        if names.0 == 0 || n == 0 {
            unsafe { gles.GenFramebuffersOES(n, out) }
        } else {
            let mut ids = vec![0; n_usize as usize];
            unsafe { gles.GenFramebuffersOES(n, ids.as_mut_ptr()) }
            for (i, id) in ids.into_iter().enumerate() {
                mem.write(framebuffers + i as GuestUSize, names.guest(id));
            }
        }
    })
}
fn glGenRenderbuffersOES(env: &mut Environment, n: GLsizei, renderbuffers: MutPtr<GLuint>) {
    if n < 0 {
        guest_error(env, gles11::INVALID_VALUE);
        return;
    }
    with_ctx_and_mem(env, |gles, mem| {
        let n_usize: GuestUSize = n.try_into().unwrap();
        let renderbuffers = mem.ptr_at_mut(renderbuffers, n_usize);
        unsafe { gles.GenRenderbuffersOES(n, renderbuffers) }
    })
}
fn glIsFramebufferOES(env: &mut Environment, framebuffer: GLuint) -> GLboolean {
    let Some(framebuffer) = FramebufferNames::current(env).host(framebuffer) else { return gles11::FALSE };
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.IsFramebufferOES(framebuffer)
    })
}
fn glIsRenderbufferOES(env: &mut Environment, renderbuffer: GLuint) -> GLboolean {
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.IsRenderbufferOES(renderbuffer)
    })
}
fn glBindFramebufferOES(env: &mut Environment, target: GLenum, framebuffer: GLuint) {
    let Some(framebuffer) = FramebufferNames::current(env).host(framebuffer) else { return };
    env.framework_state.opengles.note_gl_error_candidate(
        "glBindFramebufferOES",
        [target, framebuffer, 0, 0],
    );
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.BindFramebufferOES(target, framebuffer)
    })
}
fn glBindRenderbufferOES(env: &mut Environment, target: GLenum, renderbuffer: GLuint) {
    env.framework_state.opengles.note_gl_error_candidate(
        "glBindRenderbufferOES",
        [target, renderbuffer, 0, 0],
    );
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.BindRenderbufferOES(target, renderbuffer)
    })
}
fn sample_depth_storage(samples: u8, target: GLenum, format: GLenum, width: GLsizei, height: GLsizei) -> bool {
    // GL_RENDERBUFFER_OES, GL_DEPTH_COMPONENT16, GL_DEPTH_COMPONENT24_OES.
    samples < 3 && target == 0x8d41 && matches!(format, 0x81a5 | 0x81a6)
        && width > 0 && height > 0
}

#[test]
fn development_depth_sample_is_bounded_and_excludes_color() {
    for format in [0x81a5, 0x81a6] {
        assert!(sample_depth_storage(2, 0x8d41, format, 480, 320));
        assert!(!sample_depth_storage(3, 0x8d41, format, 480, 320));
        assert!(!sample_depth_storage(0, 0x8d40, format, 480, 320));
        assert!(!sample_depth_storage(0, 0x8d41, format, 0, 320));
        assert!(!sample_depth_storage(0, 0x8d41, format, 480, -1));
    }
    assert!(!sample_depth_storage(0, 0x8d41, 0x8058, 480, 320));
}

fn glRenderbufferStorageOES(
    env: &mut Environment,
    target: GLenum,
    internalformat: GLenum,
    width: GLsizei,
    height: GLsizei,
) {
    // apply scale hack: give the app a larger framebuffer than it asked for
    let factor = env.options.scale_hack.get() as GLsizei;
    let (width, height) = (width * factor, height * factor);
    env.framework_state.opengles.note_gl_error_candidate(
        "glRenderbufferStorageOES",
        [target, internalformat, width as u32, height as u32],
    );
    let samples = &mut env.framework_state.opengles.depth_storage_samples;
    let sample = sample_depth_storage(*samples, target, internalformat, width, height);
    if sample {
        *samples += 1;
    }
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.RenderbufferStorageOES(target, internalformat, width, height);
        if sample {
            // Read only an existing bound object. Never consume GetError or
            // rebind a buffer. Failed storage may leave the old allocation.
            let mut binding = 0;
            gles.GetIntegerv(0x8ca7, &mut binding); // GL_RENDERBUFFER_BINDING_OES
            if binding != 0 {
                let mut bits = -1;
                gles.GetRenderbufferParameterivOES(target, 0x8d54, &mut bits); // GL_RENDERBUFFER_DEPTH_SIZE_OES
                log!("Depth storage: requested=0x{:x} bound_bits={} dimensions={}x{}", internalformat, bits, width, height);
            }
        }
    })
}

fn glRenderbufferStorageMultisampleAPPLE(
    env: &mut Environment,
    target: GLenum,
    _samples: GLsizei,
    internalformat: GLenum,
    width: GLsizei,
    height: GLsizei,
) {
    // Older clients can call this directly without checking extensions.
    // This fallback cannot resolve between separate draw and display targets.
    glRenderbufferStorageOES(env, target, internalformat, width, height);
}

fn glResolveMultisampleFramebufferAPPLE(_env: &mut Environment) {
    #[cfg(windows)]
    log_once!("Requested multisample resolve with single-sample storage");
    // The fallback above renders directly into a single-sample framebuffer,
    // so there is nothing to resolve here.
}
fn glFramebufferRenderbufferOES(
    env: &mut Environment,
    target: GLenum,
    attachment: GLenum,
    renderbuffertarget: GLenum,
    renderbuffer: GLuint,
) {
    env.framework_state.opengles.note_gl_error_candidate(
        "glFramebufferRenderbufferOES",
        [target, attachment, renderbuffertarget, renderbuffer],
    );
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.FramebufferRenderbufferOES(target, attachment, renderbuffertarget, renderbuffer)
    })
}
fn glFramebufferTexture2DOES(
    env: &mut Environment,
    target: GLenum,
    attachment: GLenum,
    textarget: GLenum,
    texture: GLuint,
    level: i32,
) {
    env.framework_state.opengles.note_gl_error_candidate(
        "glFramebufferTexture2DOES",
        [target, attachment, textarget, texture],
    );
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.FramebufferTexture2DOES(target, attachment, textarget, texture, level)
    })
}
fn glGetFramebufferAttachmentParameterivOES(
    env: &mut Environment,
    target: GLenum,
    attachment: GLenum,
    pname: GLenum,
    params: MutPtr<GLint>,
) {
    with_ctx_and_mem(env, |gles, mem| {
        let params = mem.ptr_at_mut(params, 1);
        unsafe { gles.GetFramebufferAttachmentParameterivOES(target, attachment, pname, params) }
    })
}
fn glGetRenderbufferParameterivOES(
    env: &mut Environment,
    target: GLenum,
    pname: GLenum,
    params: MutPtr<GLint>,
) {
    let factor = env.options.scale_hack.get() as GLint;
    with_ctx_and_mem(env, |gles, mem| {
        let params = mem.ptr_at_mut(params, 1);
        unsafe { gles.GetRenderbufferParameterivOES(target, pname, params) };
        // apply scale hack: scale down the reported size of the framebuffer,
        // assuming the framebuffer's true size is larger than it should be
        if pname == gles11::RENDERBUFFER_WIDTH_OES || pname == gles11::RENDERBUFFER_HEIGHT_OES {
            unsafe { params.write_unaligned(params.read_unaligned() / factor) }
        }
    })
}
fn glCheckFramebufferStatusOES(env: &mut Environment, target: GLenum) -> GLenum {
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.CheckFramebufferStatusOES(target)
    })
}
fn glDeleteFramebuffersOES(env: &mut Environment, n: GLsizei, framebuffers: ConstPtr<GLuint>) {
    if n < 0 {
        guest_error(env, gles11::INVALID_VALUE);
        return;
    }
    let names = FramebufferNames::current(env);
    with_ctx_and_mem(env, |gles, mem| {
        let n_usize: GuestUSize = n.try_into().unwrap();
        let raw = mem.ptr_at(framebuffers, n_usize);
        if names.0 == 0 || n == 0 {
            unsafe { gles.DeleteFramebuffersOES(n, raw) }
        } else {
            let host: Vec<_> = (0..n_usize).filter_map(|i| names.host(mem.read(framebuffers + i))).collect();
            unsafe { gles.DeleteFramebuffersOES(host.len() as GLsizei, host.as_ptr()) }
        }
    })
}
fn glDeleteRenderbuffersOES(env: &mut Environment, n: GLsizei, renderbuffers: ConstPtr<GLuint>) {
    if n < 0 {
        guest_error(env, gles11::INVALID_VALUE);
        return;
    }
    with_ctx_and_mem(env, |gles, mem| {
        let n_usize: GuestUSize = n.try_into().unwrap();
        let renderbuffers = mem.ptr_at(renderbuffers, n_usize);
        unsafe { gles.DeleteRenderbuffersOES(n, renderbuffers) }
    })
}
fn glDiscardFramebufferEXT(
    _env: &mut Environment,
    target: GLenum,
    num_attachments: GLsizei,
    _attachments: ConstPtr<GLenum>,
) {
    // Only a hint that the contents are no longer needed, which an
    // implementation is allowed to ignore.
    log_dbg!(
        "glDiscardFramebufferEXT({:#x}, {})",
        target,
        num_attachments
    );
}
fn glGenerateMipmapOES(env: &mut Environment, target: GLenum) {
    with_ctx_and_mem(env, |gles, _mem| unsafe { gles.GenerateMipmapOES(target) })
}

fn glGetBufferParameteriv(
    env: &mut Environment,
    target: GLenum,
    pname: GLenum,
    params: MutPtr<GLint>,
) {
    let params = env.mem.ptr_at_mut(params, 1);
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        gles.GetBufferParameteriv(target, pname, params)
    })
}

const BUFFER_MAP_POINTER_OES: GLenum = 0x88BD;

fn mappings(env: &mut Environment) -> Option<super::eagl::BufferMappings> {
    let ctx = (*env.framework_state.opengles.current_ctx_for_thread(env.current_thread))?;
    Some(env.objc.borrow::<EAGLContextHostObject>(ctx).mapped_buffers.clone())
}

fn glGetBufferPointervOES(
    env: &mut Environment,
    target: GLenum,
    pname: GLenum,
    params: MutPtr<MutVoidPtr>,
) {
    if !matches!(target, ARRAY_BUFFER | ELEMENT_ARRAY_BUFFER) || pname != BUFFER_MAP_POINTER_OES {
        guest_error(env, gles11::INVALID_ENUM);
        return;
    }
    let Some(table) = mappings(env) else { return };
    let name = _get_currently_bound_buffer_object_name(env, target);
    if name == 0 {
        guest_error(env, gles11::INVALID_OPERATION);
        return;
    }
    let ptr = table.borrow().get(&name).map(|v| v.0).unwrap_or_else(MutVoidPtr::null);
    env.mem.write(params, ptr);
}

fn glMapBufferOES(env: &mut Environment, target: GLenum, access: GLenum) -> MutPtr<GLvoid> {
    if !matches!(target, ARRAY_BUFFER | ELEMENT_ARRAY_BUFFER) || access != WRITE_ONLY_OES {
        guest_error(env, gles11::INVALID_ENUM);
        return MutPtr::null();
    }
    let Some(table) = mappings(env) else { return MutPtr::null() };
    let name = _get_currently_bound_buffer_object_name(env, target);
    if name == 0 || table.borrow().contains_key(&name) {
        guest_error(env, gles11::INVALID_OPERATION);
        return MutPtr::null();
    }
    let size = _get_buffer_size(env, target);
    if size <= 0 { return MutPtr::null(); }
    let host = with_ctx_and_mem_no_skip(env, |gles, _| unsafe {
        gles.MapBufferOES(target, access)
    });
    if host.is_null() { return MutPtr::null(); }
    let size = size as u32;
    let guest: MutVoidPtr = env.mem.alloc(size).cast();
    // OES_mapbuffer preserves bytes not changed by the guest. Keep the
    // staging copy, but never store a driver pointer across guest calls.
    unsafe {
        env.mem.bytes_at_mut(guest.cast(), size)
            .copy_from_slice(from_raw_parts(host.cast::<u8>(), size as usize));
    }
    table.borrow_mut().insert(name, (guest, size));
    #[cfg(windows)]
    if env.options.display_trace && crate::phase1::automated() {
        log_once!("map33 mapped guest buffer");
    }
    guest
}

fn glUnmapBufferOES(env: &mut Environment, target: GLenum) -> GLboolean {
    if !matches!(target, ARRAY_BUFFER | ELEMENT_ARRAY_BUFFER) {
        guest_error(env, gles11::INVALID_ENUM);
        return gles11::FALSE;
    }
    let Some(table) = mappings(env) else { return gles11::FALSE };
    let name = _get_currently_bound_buffer_object_name(env, target);
    let Some((guest, size)) = table.borrow_mut().remove(&name) else {
        guest_error(env, gles11::INVALID_OPERATION);
        return gles11::FALSE;
    };
    let result = with_ctx_and_mem(env, |gles, mem| unsafe {
        let mut current_size = 0;
        gles.GetBufferParameteriv(target, gles11::BUFFER_SIZE, &mut current_size);
        let host = gles.CurrentMapPointer(target);
        if host.is_null() || current_size != size as i32 {
            if !host.is_null() { gles.UnmapBufferOES(target); }
            return gles11::FALSE;
        }
        host.cast::<u8>().copy_from_nonoverlapping(
            mem.bytes_at(guest.cast(), size).as_ptr(), size as usize);
        gles.UnmapBufferOES(target)
    });
    if env.options.native_es2 && probe::active(env) {
        let mirrors = probe::context(env).indices.clone();
        let mut table = mirrors.borrow_mut();
        if let Some(store) = table.get_mut(&name) {
            if result != gles11::FALSE && store.len() == size as usize {
                store.copy_from_slice(env.mem.bytes_at(guest.cast(), size));
            } else {
                table.remove(&name);
            }
        }
    }
    env.mem.free(guest);
    result
}
/// If fog is enabled, check if the values for start and end distances
/// are equal. Apple platforms (even modern Mac OS) seem to handle that
/// gracefully, however, both Windows and Android have issues in those cases.
/// This workaround is required so Doom 2 RPG renders correctly.
/// It prevents divisions by zero in levels where fog is used and both
/// values are set to 10000.
unsafe fn clamp_fog_state_values(gles: &mut dyn GLES) -> Option<(f32, f32)> {
    let mut fogEnabled: GLboolean = 0;
    gles.GetBooleanv(gles11::FOG, &mut fogEnabled);
    if fogEnabled != 0 {
        let mut fogStart: GLfloat = 0.0;
        let mut fogEnd: GLfloat = 0.0;
        gles.GetFloatv(gles11::FOG_START, &mut fogStart);
        gles.GetFloatv(gles11::FOG_END, &mut fogEnd);
        if fogStart == fogEnd {
            let newFogStart = fogEnd - 0.001;
            gles.Fogf(gles11::FOG_START, newFogStart);
            return Some((fogStart, fogEnd));
        }
    }
    None
}
unsafe fn restore_fog_state_values(gles: &mut dyn GLES, from_backup: Option<(f32, f32)>) {
    if let Some((fogStart, fogEnd)) = from_backup {
        gles.Fogf(gles11::FOG_START, fogStart);
        gles.Fogf(gles11::FOG_END, fogEnd);
    }
}

pub const FUNCTIONS: FunctionExports = &[
    // Generic state manipulation
    export_c_func!(glGetError()),
    export_c_func!(glGetProgramiv(_, _, _)),
    export_c_func!(glGetVertexAttribiv(_, _, _)),
    export_c_func!(glGetActiveAttrib(_, _, _, _, _, _, _)),
    export_c_func!(glGetAttribLocation(_, _)),
    export_c_func!(glEnableVertexAttribArray(_)),
    export_c_func!(glDisableVertexAttribArray(_)),
    export_c_func!(glVertexAttribPointer(_, _, _, _, _, _)),
    export_c_func!(glEnable(_)),
    export_c_func!(glIsEnabled(_)),
    export_c_func!(glDisable(_)),
    export_c_func!(glClientActiveTexture(_)),
    export_c_func!(glEnableClientState(_)),
    export_c_func!(glDisableClientState(_)),
    export_c_func!(glGetBooleanv(_, _)),
    export_c_func!(glGetFloatv(_, _)),
    export_c_func!(glGetFixedv(_, _)),
    export_c_func!(glGetIntegerv(_, _)),
    export_c_func!(glGetPointerv(_, _)),
    export_c_func!(glGetTexEnviv(_, _, _)),
    export_c_func!(glGetTexEnvfv(_, _, _)),
    export_c_func!(glGetTexParameteriv(_, _, _)),
    export_c_func!(glHint(_, _)),
    export_c_func!(glFinish()),
    export_c_func!(glFlush()),
    export_c_func!(glGetString(_)),
    // Other state manipulation
    export_c_func!(glAlphaFunc(_, _)),
    export_c_func!(glAlphaFuncx(_, _)),
    export_c_func!(glBlendFunc(_, _)),
    export_c_func!(glBlendEquation(_)),
    export_c_func!(glBlendEquationOES(_)),
    export_c_func!(glColorMask(_, _, _, _)),
    export_c_func!(glClipPlanef(_, _)),
    export_c_func!(glClipPlanex(_, _)),
    export_c_func!(glCullFace(_)),
    export_c_func!(glDepthFunc(_)),
    export_c_func!(glDepthMask(_)),
    export_c_func!(glDepthRangef(_, _)),
    export_c_func!(glDepthRangex(_, _)),
    export_c_func!(glFrontFace(_)),
    export_c_func!(glPolygonOffset(_, _)),
    export_c_func!(glPolygonOffsetx(_, _)),
    export_c_func!(glSampleCoverage(_, _)),
    export_c_func!(glSampleCoveragex(_, _)),
    export_c_func!(glShadeModel(_)),
    export_c_func!(glScissor(_, _, _, _)),
    export_c_func!(glViewport(_, _, _, _)),
    export_c_func!(glLineWidth(_)),
    export_c_func!(glLineWidthx(_)),
    export_c_func!(glStencilFunc(_, _, _)),
    export_c_func!(glStencilOp(_, _, _)),
    export_c_func!(glStencilMask(_)),
    export_c_func!(glLogicOp(_)),
    // Points
    export_c_func!(glPointSize(_)),
    export_c_func!(glPointSizex(_)),
    export_c_func!(glPointParameterf(_, _)),
    export_c_func!(glPointParameterx(_, _)),
    export_c_func!(glPointParameterfv(_, _)),
    export_c_func!(glPointParameterxv(_, _)),
    // Lighting and materials
    export_c_func!(glFogf(_, _)),
    export_c_func!(glFogx(_, _)),
    export_c_func!(glFogfv(_, _)),
    export_c_func!(glFogxv(_, _)),
    export_c_func!(glLightf(_, _, _)),
    export_c_func!(glLightx(_, _, _)),
    export_c_func!(glLightfv(_, _, _)),
    export_c_func!(glLightxv(_, _, _)),
    export_c_func!(glLightModelf(_, _)),
    export_c_func!(glLightModelfv(_, _)),
    export_c_func!(glLightModelx(_, _)),
    export_c_func!(glLightModelxv(_, _)),
    export_c_func!(glMaterialf(_, _, _)),
    export_c_func!(glMaterialx(_, _, _)),
    export_c_func!(glMaterialfv(_, _, _)),
    export_c_func!(glMaterialxv(_, _, _)),
    // Buffers
    export_c_func!(glIsBuffer(_)),
    export_c_func!(glGenBuffers(_, _)),
    export_c_func!(glDeleteBuffers(_, _)),
    export_c_func!(glBindBuffer(_, _)),
    export_c_func!(glBufferData(_, _, _, _)),
    export_c_func!(glBufferSubData(_, _, _, _)),
    // OES_vertex_array_object
    export_c_func!(glBindVertexArrayOES(_)),
    export_c_func!(glDeleteVertexArraysOES(_, _)),
    export_c_func!(glGenVertexArraysOES(_, _)),
    export_c_func!(glIsVertexArrayOES(_)),
    // Non-pointers
    export_c_func!(glColor4f(_, _, _, _)),
    export_c_func!(glColor4x(_, _, _, _)),
    export_c_func!(glColor4ub(_, _, _, _)),
    export_c_func!(glNormal3f(_, _, _)),
    export_c_func!(glNormal3x(_, _, _)),
    // Pointers
    export_c_func!(glColorPointer(_, _, _, _)),
    export_c_func!(glNormalPointer(_, _, _)),
    export_c_func!(glTexCoordPointer(_, _, _, _)),
    export_c_func!(glVertexPointer(_, _, _, _)),
    export_c_func!(glPointSizePointerOES(_, _, _)),
    // OES_matrix_palette
    export_c_func!(glCurrentPaletteMatrixOES(_)),
    export_c_func!(glLoadPaletteFromModelViewMatrixOES()),
    export_c_func!(glMatrixIndexPointerOES(_, _, _, _)),
    export_c_func!(glWeightPointerOES(_, _, _, _)),
    // Drawing
    export_c_func!(glDrawTexsOES(_, _, _, _, _)),
    export_c_func!(glDrawTexfOES(_, _, _, _, _)),
    export_c_func!(glDrawTexxOES(_, _, _, _, _)),
    export_c_func!(glDrawTexsvOES(_)),
    export_c_func!(glDrawTexfvOES(_)),
    export_c_func!(glDrawTexxvOES(_)),
    export_c_func!(glDrawTexivOES(_)),
    export_c_func!(glDrawTexiOES(_, _, _, _, _)),
    export_c_func!(glDrawArrays(_, _, _)),
    export_c_func!(glDrawElements(_, _, _, _)),
    // Clearing
    export_c_func!(glClear(_)),
    export_c_func!(glClearColor(_, _, _, _)),
    export_c_func!(glClearColorx(_, _, _, _)),
    export_c_func!(glClearDepthf(_)),
    export_c_func!(glClearDepthx(_)),
    export_c_func!(glClearStencil(_)),
    // Matrix stack operations
    export_c_func!(glMatrixMode(_)),
    export_c_func!(glLoadIdentity()),
    export_c_func!(glLoadMatrixf(_)),
    export_c_func!(glLoadMatrixx(_)),
    export_c_func!(glMultMatrixf(_)),
    export_c_func!(glMultMatrixx(_)),
    export_c_func!(glPushMatrix()),
    export_c_func!(glPopMatrix()),
    export_c_func!(glOrthof(_, _, _, _, _, _)),
    export_c_func!(glOrthox(_, _, _, _, _, _)),
    export_c_func!(glFrustumf(_, _, _, _, _, _)),
    export_c_func!(glFrustumx(_, _, _, _, _, _)),
    export_c_func!(glRotatef(_, _, _, _)),
    export_c_func!(glRotatex(_, _, _, _)),
    export_c_func!(glScalef(_, _, _)),
    export_c_func!(glScalex(_, _, _)),
    export_c_func!(glTranslatef(_, _, _)),
    export_c_func!(glTranslatex(_, _, _)),
    // Textures
    export_c_func!(glPixelStorei(_, _)),
    export_c_func!(glReadPixels(_, _, _, _, _, _, _)),
    export_c_func!(glGenTextures(_, _)),
    export_c_func!(glDeleteTextures(_, _)),
    export_c_func!(glActiveTexture(_)),
    export_c_func!(glIsTexture(_)),
    export_c_func!(glBindTexture(_, _)),
    export_c_func!(glTexParameteri(_, _, _)),
    export_c_func!(glTexParameterf(_, _, _)),
    export_c_func!(glTexParameterx(_, _, _)),
    export_c_func!(glTexParameteriv(_, _, _)),
    export_c_func!(glTexParameterfv(_, _, _)),
    export_c_func!(glTexParameterxv(_, _, _)),
    export_c_func!(glTexImage2D(_, _, _, _, _, _, _, _, _)),
    export_c_func!(glTexSubImage2D(_, _, _, _, _, _, _, _, _)),
    export_c_func!(glCompressedTexSubImage2D(_, _, _, _, _, _, _, _, _)),
    export_c_func!(glCompressedTexImage2D(_, _, _, _, _, _, _, _)),
    export_c_func!(glCopyTexImage2D(_, _, _, _, _, _, _, _)),
    export_c_func!(glCopyTexSubImage2D(_, _, _, _, _, _, _, _)),
    export_c_func!(glTexEnvf(_, _, _)),
    export_c_func!(glTexEnvx(_, _, _)),
    export_c_func!(glTexEnvi(_, _, _)),
    export_c_func!(glTexEnvfv(_, _, _)),
    export_c_func!(glTexEnvxv(_, _, _)),
    export_c_func!(glTexEnviv(_, _, _)),
    export_c_func!(glMultiTexCoord4f(_, _, _, _, _)),
    export_c_func!(glMultiTexCoord4x(_, _, _, _, _)),
    // OES_framebuffer_object
    export_c_func!(glGenFramebuffersOES(_, _)),
    export_c_func!(glGenRenderbuffersOES(_, _)),
    export_c_func!(glIsFramebufferOES(_)),
    export_c_func!(glIsRenderbufferOES(_)),
    export_c_func!(glBindFramebufferOES(_, _)),
    export_c_func!(glBindRenderbufferOES(_, _)),
    export_c_func!(glRenderbufferStorageOES(_, _, _, _)),
    export_c_func!(glRenderbufferStorageMultisampleAPPLE(_, _, _, _, _)),
    export_c_func!(glResolveMultisampleFramebufferAPPLE()),
    export_c_func!(glFramebufferRenderbufferOES(_, _, _, _)),
    export_c_func!(glFramebufferTexture2DOES(_, _, _, _, _)),
    export_c_func!(glGetFramebufferAttachmentParameterivOES(_, _, _, _)),
    export_c_func!(glGetRenderbufferParameterivOES(_, _, _)),
    export_c_func!(glCheckFramebufferStatusOES(_)),
    // OpenGL ES 2 exposes the same framebuffer API without the OES suffix.
    // Its object names, enum values and behavior are compatible with the OES
    // entry points used by our OpenGL ES backend.
    export_c_func_aliased!("glGenFramebuffers", glGenFramebuffersOES(_, _)),
    export_c_func_aliased!("glGenRenderbuffers", glGenRenderbuffersOES(_, _)),
    export_c_func_aliased!("glIsFramebuffer", glIsFramebufferOES(_)),
    export_c_func_aliased!("glIsRenderbuffer", glIsRenderbufferOES(_)),
    export_c_func_aliased!("glBindFramebuffer", glBindFramebufferOES(_, _)),
    export_c_func_aliased!("glBindRenderbuffer", glBindRenderbufferOES(_, _)),
    export_c_func_aliased!(
        "glRenderbufferStorage",
        glRenderbufferStorageOES(_, _, _, _)
    ),
    export_c_func_aliased!(
        "glFramebufferRenderbuffer",
        glFramebufferRenderbufferOES(_, _, _, _)
    ),
    export_c_func_aliased!(
        "glFramebufferTexture2D",
        glFramebufferTexture2DOES(_, _, _, _, _)
    ),
    export_c_func_aliased!(
        "glGetFramebufferAttachmentParameteriv",
        glGetFramebufferAttachmentParameterivOES(_, _, _, _)
    ),
    export_c_func_aliased!(
        "glGetRenderbufferParameteriv",
        glGetRenderbufferParameterivOES(_, _, _)
    ),
    export_c_func_aliased!(
        "glCheckFramebufferStatus",
        glCheckFramebufferStatusOES(_)
    ),
    export_c_func_aliased!("glDeleteFramebuffers", glDeleteFramebuffersOES(_, _)),
    export_c_func_aliased!("glDeleteRenderbuffers", glDeleteRenderbuffersOES(_, _)),
    export_c_func_aliased!("glGenerateMipmap", glGenerateMipmapOES(_)),
    export_c_func!(glDeleteFramebuffersOES(_, _)),
    export_c_func!(glDeleteRenderbuffersOES(_, _)),
    export_c_func!(glDiscardFramebufferEXT(_, _, _)),
    export_c_func!(glGenerateMipmapOES(_)),
    export_c_func!(glGetBufferParameteriv(_, _, _)),
    export_c_func!(glGetBufferPointervOES(_, _, _)),
    export_c_func!(glMapBufferOES(_, _)),
    export_c_func!(glUnmapBufferOES(_)),
];

fn _get_currently_bound_buffer_object_name(env: &mut Environment, target: GLenum) -> GLuint {
    with_ctx_and_mem(env, |gles, _mem| unsafe {
        let pname = match target {
            ARRAY_BUFFER => ARRAY_BUFFER_BINDING,
            ELEMENT_ARRAY_BUFFER => ELEMENT_ARRAY_BUFFER_BINDING,
            _ => panic!(),
        };
        let mut currently_bound_buffer_name: GLint = 0;
        gles.GetIntegerv(pname, &mut currently_bound_buffer_name);
        currently_bound_buffer_name.try_into().unwrap()
    })
}

fn _get_buffer_size(env: &mut Environment, target: GLenum) -> GLint {
    with_ctx_and_mem(env, |gles, _mem| {
        let mut buffer_size: GLint = 0;
        unsafe { gles.GetBufferParameteriv(target, gles11::BUFFER_SIZE, &mut buffer_size) }
        buffer_size
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_point_matrix_query_is_exported() {
        assert!(FUNCTIONS.iter().any(|(name, _)| *name == "_glGetFixedv"));
        assert_eq!(float_to_fixed(1.0), 0x0001_0000);
        assert_eq!(float_to_fixed(-0.5), -0x0000_8000);
        assert_eq!(float_to_fixed(GLfloat::INFINITY), GLfixed::MAX);
        assert_eq!(float_to_fixed(GLfloat::NEG_INFINITY), GLfixed::MIN);
    }
}

#[cfg(all(test, windows))]
#[test]
fn phase33_live_mapping_lifetime() {
    use crate::objc::{id, msg, msg_class, nil, release};
    let env = &mut Environment::new_fake_for_test_with_thread();
    assert!(glMapBufferOES(env, ARRAY_BUFFER, WRITE_ONLY_OES).is_null());
    env.window = Some(Box::new(crate::window::Window::new(
        "Mapping lifetime", None, None, &env.options,
    )));
    let a: id = msg_class![env; EAGLContext alloc];
    let a: id = msg![env; a initWithAPI:1u32];
    let _: bool = msg_class![env; EAGLContext setCurrentContext:a];
    let name = env.mem.alloc_and_write(0u32);
    glGenBuffers(env, 1, name);
    let n = env.mem.read(name);
    glBindBuffer(env, ARRAY_BUFFER, n);
    let data = env.mem.alloc_and_write(0x11223344u32);
    glBufferData(env, ARRAY_BUFFER, 4, data.cast_const().cast(), gles11::DYNAMIC_DRAW);
    let ptr = glMapBufferOES(env, ARRAY_BUFFER, WRITE_ONLY_OES);
    assert!(!ptr.is_null());
    env.mem.write(ptr.cast(), 0x55u8);
    assert!(glMapBufferOES(env, ARRAY_BUFFER, WRITE_ONLY_OES).is_null());
    assert_eq!(glGetError(env), gles11::INVALID_OPERATION);
    let b: id = msg_class![env; EAGLContext alloc];
    let group: id = msg![env; a sharegroup];
    assert!(group != nil && group != a);
    let b: id = msg![env; b initWithAPI:1u32 sharegroup:group];
    assert_ne!(b, nil);
    let same: id = msg![env; b sharegroup];
    assert_eq!(same, group);
    let _: bool = msg_class![env; EAGLContext setCurrentContext:b];
    glBindBuffer(env, ARRAY_BUFFER, n);
    let out = env.mem.alloc_and_write(MutVoidPtr::null());
    glGetBufferPointervOES(env, ARRAY_BUFFER, BUFFER_MAP_POINTER_OES, out);
    assert_eq!(env.mem.read(out), ptr);
    assert_eq!(glUnmapBufferOES(env, ARRAY_BUFFER), gles11::TRUE);
    let again = glMapBufferOES(env, ARRAY_BUFFER, WRITE_ONLY_OES);
    assert_eq!(env.mem.read(again.cast::<u32>()), 0x11223355);
    glBufferData(env, ARRAY_BUFFER, 16, ConstPtr::null(), gles11::DYNAMIC_DRAW);
    glGetBufferPointervOES(env, ARRAY_BUFFER, BUFFER_MAP_POINTER_OES, out);
    assert!(env.mem.read(out).is_null());
    assert!(!glMapBufferOES(env, ARRAY_BUFFER, WRITE_ONLY_OES).is_null());
    glDeleteBuffers(env, 1, name.cast_const());
    assert!(mappings(env).unwrap().borrow().is_empty());
    assert_eq!(glGetError(env), 0);
    let _: bool = msg_class![env; EAGLContext setCurrentContext:nil];
    release(env, b);
    release(env, a);
    env.mem.free(name.cast());
    env.mem.free(data.cast());
    env.mem.free(out.cast());
}
