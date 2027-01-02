/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Implementation of OpenGL ES 1.1 on top of OpenGL 2.1 compatibility profile.
//!
//! The standard graphics drivers on most desktop operating systems do not
//! provide OpenGL ES 1.1, so we must provide it ourselves somehow.
//!
//! OpenGL ES 1.1 is based on OpenGL 1.5. Much of its core functionality (e.g.
//! the fixed-function pipeline) is considered legacy and not available in the
//! "core profile" for modern OpenGL versions, nor is it available at all in
//! later versions of OpenGL ES. However, OpenGL also has the "compatibility
//! profile" which still offers this legacy functionality.
//!
//! OpenGL 2.1 is the latest version that has a compatibility profile available
//! on macOS. It's also a version supported on various other OSes.
//! It is therefore a convenient target for our implementation.

use super::gl21compat_raw as gl21;
use super::gl21compat_raw::types::*;
use super::gles11_raw as gles11; // constants only
use super::gles_generic::GLES;
use super::util::{
    fixed_to_float, matrix_fixed_to_float, try_decode_pvrtc, PalettedTextureFormat, ParamTable,
    ParamType,
};
use super::GLESContext;
use crate::window::{GLContext, GLVersion, Window};
use std::collections::HashSet;
use std::ffi::CStr;

// At 16 bits, geometry just inside the far plane can round to the clear
// value and fail LESS. Keep the original depth test and report actual storage.
#[cfg(windows)]
fn desktop_storage_format(format: GLenum) -> GLenum {
    match format {
        gl21::DEPTH_COMPONENT16 => gl21::DEPTH_COMPONENT24,
        other => other,
    }
}

#[cfg(all(test, windows))]
#[test]
fn phase29_desktop_depth_precision() {
    let depth = (1.0_f64 + 54.999947 / 55.0) / 2.0;
    assert_eq!((depth * 65535.0).round(), 65535.0);
    assert!((depth * 16777215.0).round() < 16777215.0);
    assert_eq!(desktop_storage_format(gl21::DEPTH_COMPONENT16), gl21::DEPTH_COMPONENT24);
    const STENCIL_INDEX8_OES: GLenum = 0x8D48;
    for format in [gl21::DEPTH_COMPONENT24, gl21::RGBA8, STENCIL_INDEX8_OES, 0] {
        assert_eq!(desktop_storage_format(format), format);
    }
}

/// List of capabilities shared by OpenGL ES 1.1 and OpenGL 2.1.
///
/// Note: There can be arbitrarily many lights or clip planes, depending on
/// implementation limits. We might eventually need to check those rather than
/// just providing the minimum.
pub const CAPABILITIES: &[GLenum] = &[
    gl21::ALPHA_TEST,
    gl21::BLEND,
    gl21::COLOR_LOGIC_OP,
    gl21::CLIP_PLANE0,
    gl21::CLIP_PLANE1,
    gl21::CLIP_PLANE2,
    gl21::CLIP_PLANE3,
    gl21::CLIP_PLANE4,
    gl21::CLIP_PLANE5,
    gl21::LIGHT0,
    gl21::LIGHT1,
    gl21::LIGHT2,
    gl21::LIGHT3,
    gl21::LIGHT4,
    gl21::LIGHT5,
    gl21::LIGHT6,
    gl21::LIGHT7,
    gl21::COLOR_MATERIAL,
    gl21::CULL_FACE,
    gl21::DEPTH_TEST,
    gl21::DITHER,
    gl21::FOG,
    gl21::LIGHTING,
    gl21::LINE_SMOOTH,
    gl21::MULTISAMPLE,
    gl21::NORMALIZE,
    gl21::POINT_SMOOTH,
    gl21::POLYGON_OFFSET_FILL,
    gl21::RESCALE_NORMAL,
    gl21::SAMPLE_ALPHA_TO_COVERAGE,
    gl21::SAMPLE_ALPHA_TO_ONE,
    gl21::SAMPLE_COVERAGE,
    gl21::SCISSOR_TEST,
    gl21::STENCIL_TEST,
    gl21::TEXTURE_2D,
    // Same as POINT_SPRITE_OES from the GLES extension
    gl21::POINT_SPRITE,
];

pub const UNSUPPORTED_CAPABILITIES: &[GLenum] = &[
    0x8620, // GL_VERTEX_PROGRAM_NV
    gl21::TEXTURE,
];

pub struct ArrayInfo {
    /// Enum used by `glEnableClientState`, `glDisableClientState` and
    /// `glGetBoolean`.
    pub name: GLenum,
    /// Buffer binding enum for `glGetInteger`.
    pub buffer_binding: GLenum,
    /// Size enum for `glGetInteger`.
    size: Option<GLenum>,
    /// Stride enum for `glGetInteger`.
    stride: GLenum,
    /// Pointer enum for `glGetPointer`.
    pub pointer: GLenum,
}

struct ArrayStateBackup {
    size: Option<GLint>,
    stride: GLsizei,
    pointer: *const GLvoid,
    buffer_binding: GLuint,
}

/// List of arrays shared by OpenGL ES 1.1 and OpenGL 2.1.
///
/// TODO: GL_POINT_SIZE_ARRAY_OES?
pub const ARRAYS: &[ArrayInfo] = &[
    ArrayInfo {
        name: gl21::COLOR_ARRAY,
        buffer_binding: gl21::COLOR_ARRAY_BUFFER_BINDING,
        size: Some(gl21::COLOR_ARRAY_SIZE),
        stride: gl21::COLOR_ARRAY_STRIDE,
        pointer: gl21::COLOR_ARRAY_POINTER,
    },
    ArrayInfo {
        name: gl21::NORMAL_ARRAY,
        buffer_binding: gl21::NORMAL_ARRAY_BUFFER_BINDING,
        size: None,
        stride: gl21::NORMAL_ARRAY_STRIDE,
        pointer: gl21::NORMAL_ARRAY_POINTER,
    },
    ArrayInfo {
        name: gl21::TEXTURE_COORD_ARRAY,
        buffer_binding: gl21::TEXTURE_COORD_ARRAY_BUFFER_BINDING,
        size: Some(gl21::TEXTURE_COORD_ARRAY_SIZE),
        stride: gl21::TEXTURE_COORD_ARRAY_STRIDE,
        pointer: gl21::TEXTURE_COORD_ARRAY_POINTER,
    },
    ArrayInfo {
        name: gl21::VERTEX_ARRAY,
        buffer_binding: gl21::VERTEX_ARRAY_BUFFER_BINDING,
        size: Some(gl21::VERTEX_ARRAY_SIZE),
        stride: gl21::VERTEX_ARRAY_STRIDE,
        pointer: gl21::VERTEX_ARRAY_POINTER,
    },
];

fn is_matrix_palette_array(array: GLenum) -> bool {
    array == gl21::MATRIX_INDEX_ARRAY_ARB || array == gl21::WEIGHT_ARRAY_ARB
}

// Both APIs expose these limits as two ordinary floating-point values.
// Let desktop GL perform the integer conversion for a glGetIntegerv call.
fn integer_range_query(pname: GLenum) -> bool {
    matches!(pname, gl21::SMOOTH_POINT_SIZE_RANGE | gl21::ALIASED_POINT_SIZE_RANGE
        | gl21::SMOOTH_LINE_WIDTH_RANGE | gl21::ALIASED_LINE_WIDTH_RANGE)
}

#[test]
fn phase25_integer_point_and_line_queries_are_pairs() {
    for name in [0x0b12, 0x0b22, 0x846d, 0x846e] {
        assert!(integer_range_query(name));
        assert_eq!(GET_PARAMS.get_type_info(name), (ParamType::Float, 2));
    }
    for name in [gl21::CURRENT_COLOR, gl21::MODELVIEW_MATRIX, gl21::POINT_SIZE, 0xffff] {
        assert!(!integer_range_query(name));
    }
}

#[test]
fn blend_equation_query_returns_one_enum() {
    assert_eq!(GET_PARAMS.get_type_info(0x8009), (ParamType::Int, 1));
}

/// Table of `glGet` parameters shared by OpenGL ES 1.1 and OpenGL 2.1.
const GET_PARAMS: ParamTable = ParamTable(&[
    (gl21::ACTIVE_TEXTURE, ParamType::Int, 1),
    (gl21::ALIASED_POINT_SIZE_RANGE, ParamType::Float, 2),
    (gl21::ALIASED_LINE_WIDTH_RANGE, ParamType::Float, 2),
    (gl21::ALPHA_BITS, ParamType::Int, 1),
    (gl21::ALPHA_TEST, ParamType::Boolean, 1),
    (gl21::ALPHA_TEST_FUNC, ParamType::Int, 1),
    (gl21::ALPHA_TEST_REF, ParamType::FloatSpecial, 1), // TODO correct type
    (gl21::ARRAY_BUFFER_BINDING, ParamType::Int, 1),
    (gl21::BLEND, ParamType::Boolean, 1),
    (gl21::BLEND_DST, ParamType::Int, 1),
    (gl21::BLEND_EQUATION, ParamType::Int, 1),
    (gl21::BLEND_SRC, ParamType::Int, 1),
    (gl21::BLUE_BITS, ParamType::Int, 1),
    (gl21::CLIENT_ACTIVE_TEXTURE, ParamType::Int, 1),
    // TODO: arbitrary number of clip planes?
    (gl21::CLIP_PLANE0, ParamType::Boolean, 1),
    (gl21::CLIP_PLANE1, ParamType::Boolean, 1),
    (gl21::CLIP_PLANE2, ParamType::Boolean, 1),
    (gl21::CLIP_PLANE3, ParamType::Boolean, 1),
    (gl21::CLIP_PLANE4, ParamType::Boolean, 1),
    (gl21::CLIP_PLANE5, ParamType::Boolean, 1),
    (gl21::COLOR_ARRAY, ParamType::Boolean, 1),
    (gl21::COLOR_ARRAY_BUFFER_BINDING, ParamType::Int, 1),
    (gl21::COLOR_ARRAY_SIZE, ParamType::Int, 1),
    (gl21::COLOR_ARRAY_STRIDE, ParamType::Int, 1),
    (gl21::COLOR_ARRAY_TYPE, ParamType::Int, 1),
    (gl21::COLOR_CLEAR_VALUE, ParamType::FloatSpecial, 4), // TODO correct type
    (gl21::COLOR_LOGIC_OP, ParamType::Boolean, 1),
    (gl21::COLOR_MATERIAL, ParamType::Boolean, 1),
    (gl21::COLOR_WRITEMASK, ParamType::Boolean, 4),
    // TODO: COMPRESSED_TEXTURE_FORMATS (needs to return only supported formats)
    (gl21::CULL_FACE, ParamType::Boolean, 1),
    (gl21::CULL_FACE_MODE, ParamType::Int, 1),
    (gl21::CURRENT_COLOR, ParamType::FloatSpecial, 4), // TODO correct type
    // TODO: CURRENT_NORMAL (has special type conversion behavior)
    (gl21::CURRENT_TEXTURE_COORDS, ParamType::Float, 4),
    (gl21::DEPTH_BITS, ParamType::Int, 1),
    // TODO: DEPTH_CLEAR_VALUE (has special type conversion behavior)
    (gl21::DEPTH_FUNC, ParamType::Int, 1),
    // TODO: DEPTH_RANGE (has special type conversion behavior)
    (gl21::DEPTH_TEST, ParamType::Boolean, 1),
    (gl21::DEPTH_WRITEMASK, ParamType::Boolean, 1),
    (gl21::DITHER, ParamType::Boolean, 1),
    (gl21::ELEMENT_ARRAY_BUFFER_BINDING, ParamType::Int, 1),
    (gl21::FOG, ParamType::Boolean, 1),
    // TODO: FOG_COLOR (has special type conversion behavior)
    (gl21::FOG_HINT, ParamType::Int, 1),
    (gl21::FOG_MODE, ParamType::Int, 1),
    (gl21::FOG_DENSITY, ParamType::Float, 1),
    (gl21::FOG_START, ParamType::Float, 1),
    (gl21::FOG_END, ParamType::Float, 1),
    (gl21::FRONT_FACE, ParamType::Int, 1),
    (gl21::GREEN_BITS, ParamType::Int, 1),
    // TODO: LIGHT_MODEL_AMBIENT (has special type conversion behavior)
    (gl21::LIGHT_MODEL_TWO_SIDE, ParamType::Boolean, 1),
    // TODO: arbitrary number of lights?
    (gl21::LIGHT0, ParamType::Boolean, 1),
    (gl21::LIGHT1, ParamType::Boolean, 1),
    (gl21::LIGHT2, ParamType::Boolean, 1),
    (gl21::LIGHT3, ParamType::Boolean, 1),
    (gl21::LIGHT4, ParamType::Boolean, 1),
    (gl21::LIGHT5, ParamType::Boolean, 1),
    (gl21::LIGHT6, ParamType::Boolean, 1),
    (gl21::LIGHT7, ParamType::Boolean, 1),
    (gl21::LIGHTING, ParamType::Boolean, 1),
    (gl21::LINE_SMOOTH, ParamType::Boolean, 1),
    (gl21::LINE_SMOOTH_HINT, ParamType::Int, 1),
    (gl21::LINE_WIDTH, ParamType::Float, 1),
    (gl21::LOGIC_OP_MODE, ParamType::Int, 1),
    (gl21::MATRIX_MODE, ParamType::Int, 1),
    (gl21::MAX_CLIP_PLANES, ParamType::Int, 1),
    (gl21::MAX_LIGHTS, ParamType::Int, 1),
    (gl21::MAX_MODELVIEW_STACK_DEPTH, ParamType::Int, 1),
    (gl21::MAX_PROJECTION_STACK_DEPTH, ParamType::Int, 1),
    (gl21::MAX_TEXTURE_MAX_ANISOTROPY_EXT, ParamType::Float, 1),
    (gl21::MAX_TEXTURE_SIZE, ParamType::Int, 1),
    (gl21::MAX_TEXTURE_STACK_DEPTH, ParamType::Int, 1),
    (gl21::MAX_TEXTURE_UNITS, ParamType::Int, 1),
    (gl21::MAX_VIEWPORT_DIMS, ParamType::Int, 1),
    (gl21::MODELVIEW_MATRIX, ParamType::Float, 16),
    (gl21::MODELVIEW_STACK_DEPTH, ParamType::Int, 1),
    (gl21::MULTISAMPLE, ParamType::Boolean, 1),
    (gl21::NORMAL_ARRAY, ParamType::Boolean, 1),
    (gl21::NORMAL_ARRAY_BUFFER_BINDING, ParamType::Int, 1),
    (gl21::NORMAL_ARRAY_STRIDE, ParamType::Int, 1),
    (gl21::NORMAL_ARRAY_TYPE, ParamType::Int, 1),
    (gl21::NORMALIZE, ParamType::Boolean, 1),
    (gl21::PACK_ALIGNMENT, ParamType::Int, 1),
    (gl21::PERSPECTIVE_CORRECTION_HINT, ParamType::Int, 1),
    (gl21::POINT_DISTANCE_ATTENUATION, ParamType::Float, 3),
    (gl21::POINT_FADE_THRESHOLD_SIZE, ParamType::Float, 1),
    (gl21::POINT_SIZE, ParamType::Float, 1),
    // TODO: POINT_SIZE_ARRAY_OES etc? (not shared)
    (gl21::POINT_SIZE_MAX, ParamType::Float, 1),
    (gl21::POINT_SIZE_MIN, ParamType::Float, 1),
    (gl21::POINT_SIZE_RANGE, ParamType::Float, 2),
    (gl21::POINT_SMOOTH, ParamType::Boolean, 2),
    (gl21::POINT_SMOOTH_HINT, ParamType::Int, 2),
    (gl21::POINT_SPRITE, ParamType::Boolean, 1),
    (gl21::POLYGON_OFFSET_FACTOR, ParamType::Float, 1),
    (gl21::POLYGON_OFFSET_FILL, ParamType::Boolean, 1),
    (gl21::POLYGON_OFFSET_UNITS, ParamType::Float, 1),
    (gl21::PROJECTION_MATRIX, ParamType::Float, 16),
    (gl21::PROJECTION_STACK_DEPTH, ParamType::Int, 1),
    (gl21::RED_BITS, ParamType::Int, 1),
    (gl21::RESCALE_NORMAL, ParamType::Boolean, 1),
    (gl21::SAMPLE_ALPHA_TO_COVERAGE, ParamType::Boolean, 1),
    (gl21::SAMPLE_ALPHA_TO_ONE, ParamType::Boolean, 1),
    (gl21::SAMPLE_BUFFERS, ParamType::Int, 1),
    (gl21::SAMPLE_COVERAGE, ParamType::Boolean, 1),
    (gl21::SAMPLE_COVERAGE_INVERT, ParamType::Boolean, 1),
    (gl21::SAMPLE_COVERAGE_VALUE, ParamType::Float, 1),
    (gl21::SAMPLES, ParamType::Int, 1),
    (gl21::SCISSOR_BOX, ParamType::Int, 4),
    (gl21::SCISSOR_TEST, ParamType::Boolean, 1),
    (gl21::SHADE_MODEL, ParamType::Int, 1),
    (gl21::SMOOTH_LINE_WIDTH_RANGE, ParamType::Float, 2),
    (gl21::SMOOTH_POINT_SIZE_RANGE, ParamType::Float, 2),
    (gl21::STENCIL_BITS, ParamType::Int, 1),
    (gl21::STENCIL_CLEAR_VALUE, ParamType::Int, 1),
    (gl21::STENCIL_FAIL, ParamType::Int, 1),
    (gl21::STENCIL_FUNC, ParamType::Int, 1),
    (gl21::STENCIL_PASS_DEPTH_FAIL, ParamType::Int, 1),
    (gl21::STENCIL_PASS_DEPTH_PASS, ParamType::Int, 1),
    (gl21::STENCIL_REF, ParamType::Int, 1),
    (gl21::STENCIL_TEST, ParamType::Boolean, 1),
    (gl21::STENCIL_VALUE_MASK, ParamType::Int, 1),
    (gl21::STENCIL_WRITEMASK, ParamType::Int, 1),
    (gl21::SUBPIXEL_BITS, ParamType::Int, 1),
    (gl21::TEXTURE_2D, ParamType::Boolean, 1),
    (gl21::TEXTURE_BINDING_2D, ParamType::Int, 1),
    (gl21::TEXTURE_COORD_ARRAY, ParamType::Boolean, 1),
    (gl21::TEXTURE_COORD_ARRAY_BUFFER_BINDING, ParamType::Int, 1),
    (gl21::TEXTURE_COORD_ARRAY_SIZE, ParamType::Int, 1),
    (gl21::TEXTURE_COORD_ARRAY_STRIDE, ParamType::Int, 1),
    (gl21::TEXTURE_COORD_ARRAY_TYPE, ParamType::Int, 1),
    (gl21::TEXTURE_MATRIX, ParamType::Float, 16),
    (gl21::TEXTURE_STACK_DEPTH, ParamType::Int, 1),
    (gl21::UNPACK_ALIGNMENT, ParamType::Int, 1),
    (gl21::VIEWPORT, ParamType::Int, 4),
    (gl21::VERTEX_ARRAY, ParamType::Boolean, 1),
    (gl21::VERTEX_ARRAY_BUFFER_BINDING, ParamType::Int, 1),
    (gl21::VERTEX_ARRAY_SIZE, ParamType::Int, 1),
    (gl21::VERTEX_ARRAY_STRIDE, ParamType::Int, 1),
    (gl21::VERTEX_ARRAY_TYPE, ParamType::Int, 1),
    // OES_vertex_array_object -> APPLE_vertex_array_object
    (gl21::VERTEX_ARRAY_BINDING_APPLE, ParamType::Int, 1),
    // OES_framebuffer_object -> EXT_framebuffer_object
    (gl21::FRAMEBUFFER_BINDING_EXT, ParamType::Int, 1),
    (gl21::MAX_RENDERBUFFER_SIZE_EXT, ParamType::Int, 1),
    (gl21::RENDERBUFFER_BINDING_EXT, ParamType::Int, 1),
    // EXT_texture_lod_bias
    (gl21::MAX_TEXTURE_LOD_BIAS_EXT, ParamType::Float, 1),
    // OES_matrix_palette -> ARB_matrix_palette
    (gl21::MAX_PALETTE_MATRICES_ARB, ParamType::Int, 1),
    // OES_matrix_palette -> ARB_vertex_blend
    (gl21::MAX_VERTEX_UNITS_ARB, ParamType::Int, 1),
]);

/// Parameters that only exist in OpenGL ES 2.0, which apps sometimes query to
/// find out whether they can use shaders. OpenGL ES 1.1 rejects them with
/// `GL_INVALID_ENUM` and leaves the result untouched.
const ES2_ONLY_GET_PARAMS: &[GLenum] = &[
    gl21::CURRENT_PROGRAM,
    0x8DF8, // GL_SHADER_BINARY_FORMATS
    0x8DF9, // GL_NUM_SHADER_BINARY_FORMATS
    0x8DFA, // GL_SHADER_COMPILER
    0x8DFB, // GL_MAX_VERTEX_UNIFORM_VECTORS
    0x8DFC, // GL_MAX_VARYING_VECTORS
    0x8DFD, // GL_MAX_FRAGMENT_UNIFORM_VECTORS
    gl21::MAX_VERTEX_ATTRIBS,
    gl21::MAX_TEXTURE_IMAGE_UNITS,
    gl21::MAX_VERTEX_TEXTURE_IMAGE_UNITS,
    gl21::MAX_COMBINED_TEXTURE_IMAGE_UNITS,
];

#[test]
fn phase28_es1_rejects_program_query_without_rejecting_matrix_state() {
    assert!(ES2_ONLY_GET_PARAMS.contains(&0x8B8D));
    assert!(!ES2_ONLY_GET_PARAMS.contains(&gl21::MODELVIEW_MATRIX));
    assert!(!ES2_ONLY_GET_PARAMS.contains(&gl21::TEXTURE_BINDING_2D));
}

const UNSUPPORTED_GET_PARAMS: ParamTable = ParamTable(&[
    (gl21::COMPRESSED_TEXTURE_FORMATS, ParamType::Int, 0), // Dynamically sized
]);

const POINT_PARAMS: ParamTable = ParamTable(&[
    (gl21::POINT_SIZE_MIN, ParamType::Float, 1),
    (gl21::POINT_SIZE_MAX, ParamType::Float, 1),
    (gl21::POINT_DISTANCE_ATTENUATION, ParamType::Float, 3),
    (gl21::POINT_FADE_THRESHOLD_SIZE, ParamType::Float, 1),
    (gl21::POINT_SMOOTH, ParamType::Boolean, 1),
]);

/// Table of `glFog` parameters shared by OpenGL ES 1.1 and OpenGL 2.1.
const FOG_PARAMS: ParamTable = ParamTable(&[
    // Despite only having f, fv, x and xv setters in OpenGL ES 1.1, this is
    // an integer! (You're meant to use the x/xv setter.)
    (gl21::FOG_MODE, ParamType::Int, 1),
    (gl21::FOG_DENSITY, ParamType::Float, 1),
    (gl21::FOG_START, ParamType::Float, 1),
    (gl21::FOG_END, ParamType::Float, 1),
    (gl21::FOG_COLOR, ParamType::FloatSpecial, 4), // TODO correct type
]);

/// Table of `glLight` parameters shared by OpenGL ES 1.1 and OpenGL 2.1.
const LIGHT_PARAMS: ParamTable = ParamTable(&[
    (gl21::AMBIENT, ParamType::Float, 4),
    (gl21::DIFFUSE, ParamType::Float, 4),
    (gl21::SPECULAR, ParamType::Float, 4),
    (gl21::POSITION, ParamType::Float, 4),
    (gl21::SPOT_CUTOFF, ParamType::Float, 1),
    (gl21::SPOT_DIRECTION, ParamType::Float, 3),
    (gl21::SPOT_EXPONENT, ParamType::Float, 1),
    (gl21::CONSTANT_ATTENUATION, ParamType::Float, 1),
    (gl21::LINEAR_ATTENUATION, ParamType::Float, 1),
    (gl21::QUADRATIC_ATTENUATION, ParamType::Float, 1),
]);

const LIGHT_MODEL_PARAMS: ParamTable = ParamTable(&[
    (gl21::LIGHT_MODEL_AMBIENT, ParamType::Float, 4),
    (gl21::LIGHT_MODEL_TWO_SIDE, ParamType::Boolean, 1),
]);

/// Table of `glMaterial` parameters shared by OpenGL ES 1.1 and OpenGL 2.1.
const MATERIAL_PARAMS: ParamTable = ParamTable(&[
    (gl21::AMBIENT, ParamType::Float, 4),
    (gl21::DIFFUSE, ParamType::Float, 4),
    (gl21::SPECULAR, ParamType::Float, 4),
    (gl21::EMISSION, ParamType::Float, 4),
    (gl21::SHININESS, ParamType::Float, 1),
    // Not a true parameter: it's equivalent to calling glMaterial twice, once
    // for GL_AMBIENT and once for GL_DIFFUSE.
    (gl21::AMBIENT_AND_DIFFUSE, ParamType::Float, 4),
]);

/// Table of `glTexEnv` parameters for the `GL_TEXTURE_ENV` target shared by
/// OpenGL ES 1.1 and OpenGL 2.1.
const TEX_ENV_PARAMS: ParamTable = ParamTable(&[
    (gl21::TEXTURE_ENV_MODE, ParamType::Int, 1),
    (gl21::COORD_REPLACE, ParamType::Int, 1),
    (gl21::COMBINE_RGB, ParamType::Int, 1),
    (gl21::COMBINE_ALPHA, ParamType::Int, 1),
    (gl21::SRC0_RGB, ParamType::Int, 1),
    (gl21::SRC1_RGB, ParamType::Int, 1),
    (gl21::SRC2_RGB, ParamType::Int, 1),
    (gl21::SRC0_ALPHA, ParamType::Int, 1),
    (gl21::SRC1_ALPHA, ParamType::Int, 1),
    (gl21::SRC2_ALPHA, ParamType::Int, 1),
    (gl21::OPERAND0_RGB, ParamType::Int, 1),
    (gl21::OPERAND1_RGB, ParamType::Int, 1),
    (gl21::OPERAND2_RGB, ParamType::Int, 1),
    (gl21::OPERAND0_ALPHA, ParamType::Int, 1),
    (gl21::OPERAND1_ALPHA, ParamType::Int, 1),
    (gl21::OPERAND2_ALPHA, ParamType::Int, 1),
    (gl21::TEXTURE_ENV_COLOR, ParamType::Float, 4),
    (gl21::RGB_SCALE, ParamType::Float, 1),
    (gl21::ALPHA_SCALE, ParamType::Float, 1),
]);

/// Table of `glTexParameter` parameters.
const TEX_PARAMS: ParamTable = ParamTable(&[
    (gl21::TEXTURE_MIN_FILTER, ParamType::Int, 1),
    (gl21::TEXTURE_MAG_FILTER, ParamType::Int, 1),
    (gl21::TEXTURE_WRAP_S, ParamType::Int, 1),
    (gl21::TEXTURE_WRAP_T, ParamType::Int, 1),
    (gl21::GENERATE_MIPMAP, ParamType::Int, 1),
    (gl21::TEXTURE_MAX_ANISOTROPY_EXT, ParamType::Float, 1),
    (gl21::MAX_TEXTURE_MAX_ANISOTROPY_EXT, ParamType::Float, 1),
]);

const UNSUPPORTED_TEX_PARAMS: ParamTable =
    ParamTable(&[(gl21::TEXTURE_MAX_LEVEL, ParamType::Float, 1)]);

mod points;
mod byte_vertices;
mod palette;
pub struct GLES1OnGL2State {
    #[cfg(windows)]
    glass_program: [Option<GLuint>;2],
    #[cfg(windows)]
    mask_program: [Option<GLuint>;11],
    #[cfg(windows)]
    raw_env1: [f32;2],
    palette: palette::Palette,
    byte_vertex: bool,
    byte_texcoords: HashSet<GLenum>,
    inactive_byte: HashSet<GLuint>,
    point_sizes: points::Sizes,
    inactive_sizes: std::collections::HashMap<GLuint, points::Sizes>,
    /// An error this layer raised itself, which glGetError() returns before
    /// any from the underlying OpenGL.
    pending_error: Option<GLenum>,
    pointer_is_fixed_point: [bool; ARRAYS.len()],
    fixed_point_texture_units: HashSet<GLenum>,
    fixed_point_translation_buffers: [Vec<GLfloat>; ARRAYS.len()],
}

pub struct GLES1OnGL2Context {
    gl_ctx: GLContext,
    state: GLES1OnGL2State,
    is_loaded: bool,
}
// The generated GL 2.1 table only has APPLE VAO slots. On Windows,
// resolve all four from one namespace, with matching signatures. Never mix
// families within a context or report success for a missing operation.
fn load_desktop_gl(mut get: impl FnMut(&'static str) -> *const std::ffi::c_void) {
    #[cfg(windows)]
    {
        // Use the same ES2 core entry points as a native shader context.
        touchHLE_gl_bindings::gles20::load_with(&mut get);
        let apple = [
            "glBindVertexArrayAPPLE", "glDeleteVertexArraysAPPLE",
            "glGenVertexArraysAPPLE", "glIsVertexArrayAPPLE",
        ];
        let core = [
            "glBindVertexArray", "glDeleteVertexArrays",
            "glGenVertexArrays", "glIsVertexArray",
        ];
        let mut vao = apple.map(&mut get);
        if vao.iter().any(|p| p.is_null()) {
            let alternative = core.map(&mut get);
            if alternative.iter().all(|p| !p.is_null()) {
                vao = alternative;
            }
        }
        gl21::load_with(|name| match apple.iter().position(|&s| s == name) {
            Some(i) => vao[i],
            None => get(name),
        });
    }
    #[cfg(not(windows))]
    gl21::load_with(get);
}

impl GLESContext for GLES1OnGL2Context {
    fn description() -> &'static str {
        "OpenGL ES 1.1 via touchHLE GLES1-on-GL2 layer"
    }

    fn new(window: &mut Window) -> Result<Self, String> {
        Ok(Self {
            gl_ctx: window.create_gl_context(GLVersion::GL21Compat)?,
            state: GLES1OnGL2State {
                #[cfg(windows)]
                glass_program: [None;2],
                #[cfg(windows)]
                mask_program: [None;11],
                #[cfg(windows)]
                raw_env1: [0.;2],
                palette: Default::default(),
                byte_vertex: false,
                byte_texcoords: HashSet::new(),
                inactive_byte: Default::default(),
                point_sizes: Default::default(),
                inactive_sizes: Default::default(),
                pending_error: None,
                pointer_is_fixed_point: [false; ARRAYS.len()],
                fixed_point_texture_units: HashSet::new(),
                fixed_point_translation_buffers: [Vec::new(), Vec::new(), Vec::new(), Vec::new()],
            },
            is_loaded: false,
        })
    }

    fn make_current<'gl_ctx, 'win: 'gl_ctx>(
        &'gl_ctx mut self,
        window: &'win mut Window,
    ) -> Box<dyn GLES + 'gl_ctx> {
        if self.gl_ctx.is_current() && self.is_loaded {
            return Box::new(GLES1OnGL2 {
                state: &mut self.state,
            });
        }

        unsafe {
            window.make_gl_context_current(&self.gl_ctx);
        }
        load_desktop_gl(|s| window.gl_get_proc_address(s));
        self.is_loaded = true;

        Box::new(GLES1OnGL2 {
            state: &mut self.state,
        })
    }

    unsafe fn make_current_unchecked_for_window<'gl_ctx>(
        &'gl_ctx mut self,
        make_current_fn: &mut dyn FnMut(&GLContext),
        loader_fn: &mut dyn FnMut(&'static str) -> *const std::ffi::c_void,
    ) -> Box<dyn GLES + 'gl_ctx> {
        if self.gl_ctx.is_current() && self.is_loaded {
            return Box::new(GLES1OnGL2 {
                state: &mut self.state,
            });
        }

        make_current_fn(&self.gl_ctx);
        load_desktop_gl(loader_fn);
        self.is_loaded = true;

        Box::new(GLES1OnGL2 {
            state: &mut self.state,
        })
    }
}

pub struct GLES1OnGL2<'a> {
    state: &'a mut GLES1OnGL2State,
}

#[cfg(windows)]
impl GLES1OnGL2<'_> {
    unsafe fn begin_channel_mask(&mut self)->bool {
        if gl21::IsEnabled(gl21::BLEND)==0 {return false;}
        let mut active=0;
        gl21::GetIntegerv(gl21::ACTIVE_TEXTURE,&mut active);
        if active!=gl21::TEXTURE0 as i32 {gl21::ActiveTexture(gl21::TEXTURE0);}
        let mut c=[0f32;4];
        gl21::GetTexEnvfv(gl21::TEXTURE_ENV,gl21::TEXTURE_ENV_COLOR,c.as_mut_ptr());
        let mut source=0;
        gl21::GetTexEnviv(gl21::TEXTURE_ENV,gl21::SOURCE0_RGB,&mut source);
        let mut op=0;
        gl21::GetTexEnviv(gl21::TEXTURE_ENV,gl21::COMBINE_RGB,&mut op);
        let enabled=gl21::IsEnabled(gl21::TEXTURE_2D)!=0;
        if active!=gl21::TEXTURE0 as i32 {gl21::ActiveTexture(active as _);}
        if !enabled {return false;}
        let offset_mask=c==[0.125,0.375,0.625,0.625] && source==gl21::TEXTURE as i32 && op==gl21::MODULATE as i32;
        if offset_mask {
            let mut units=0;
            gl21::GetIntegerv(gl21::MAX_TEXTURE_UNITS,&mut units);
            if units<3 {return false;}
            let mut vectors=[[0f32;4];2];
            for (i,v) in vectors.iter_mut().enumerate() {
                gl21::ActiveTexture(gl21::TEXTURE1+i as u32);
                if gl21::IsEnabled(gl21::TEXTURE_2D)==0 {gl21::ActiveTexture(active as _);return false;}
                gl21::GetTexEnvfv(gl21::TEXTURE_ENV,gl21::TEXTURE_ENV_COLOR,v.as_mut_ptr());
            }
            gl21::ActiveTexture(active as _);
            if self.state.mask_program[5].is_none() {log!("ART_OFFSET globals={vectors:?}");}
        }
        let coverage=c==[0.125,0.375,0.625,0.25] && source==gl21::TEXTURE as i32 && op==gl21::REPLACE as i32;
        let projected=c==[0.125,0.375,0.625,0.375] && source==gl21::TEXTURE as i32;
        let cloud=c==[0.125,0.375,0.625,0.5] && source==gl21::TEXTURE as i32;
        let packed=c[..3]==[0.125,0.375,0.625] && (c[3]==0.0625 || c[3]==0.9375) && source==gl21::TEXTURE as i32;
        let red_only=packed && c[3]==0.9375;
        let weighted=c==[0.125,0.375,0.625,0.1875] && source==gl21::TEXTURE as i32;
        let glyph=c[..3]==[0.125,0.375,0.625] && (c[3]==0.3125 || c[3]==0.4375) && source==gl21::TEXTURE as i32 && op==gl21::REPLACE as i32;
        let indicator=glyph && c[3]==0.4375;
        let split=if glyph {false} else if weighted || packed || projected || cloud || c==[0.125,0.375,0.625,0.875] && source==gl21::TEXTURE as i32 {true}
            else if offset_mask || coverage || c==[0.125,0.375,0.625,0.75] && source==gl21::PRIMARY_COLOR as i32 {false}
            else {return false};
        let mut current=0;
        if split {
            gl21::ActiveTexture(gl21::TEXTURE1);
            let secondary=gl21::IsEnabled(gl21::TEXTURE_2D)!=0;
            gl21::ActiveTexture(active as _);
            if !secondary || op!=if weighted || packed || cloud || projected {gl21::REPLACE as i32} else {gl21::MODULATE as i32} {return false;}
        }
        gl21::GetIntegerv(gl21::CURRENT_PROGRAM,&mut current);
        if current!=0 {return false;}
        let offset=self.state.raw_env1;
        let slot=&mut self.state.mask_program[if glyph {9+indicator as usize} else if weighted {8} else if packed {6+red_only as usize} else if offset_mask {5} else if projected {4} else if coverage {3} else if cloud {2} else {split as usize}];
        if let Some(id)=*slot {
            if id==0 {return false;}
            gl21::UseProgram(id);
            if glyph {gl21::Uniform2f(gl21::GetUniformLocation(id,b"delta\0".as_ptr().cast()),offset[0],offset[1]);}
            return true;
        }
        *slot=Some(0);
        let mut rgba=[0f32;4];
        gl21::GetFloatv(gl21::CURRENT_COLOR,rgba.as_mut_ptr());
        let mut textures=[0i32;2];
        for (unit,binding) in textures.iter_mut().enumerate() {
            gl21::ActiveTexture(gl21::TEXTURE0+unit as u32);
            gl21::GetIntegerv(gl21::TEXTURE_BINDING_2D,binding);
        }
        gl21::ActiveTexture(active as _);
        log!("ART_COLOR split={split} rgba={rgba:?} textures={textures:?} array={} lighting={}",gl21::IsEnabled(gl21::COLOR_ARRAY),gl21::IsEnabled(gl21::LIGHTING));
        let src=if indicator {
            "#version 120\nuniform sampler2D rgbTex;uniform vec2 delta;void main(){vec2 uv=gl_TexCoord[0].xy;float a=texture2D(rgbTex,uv).a*gl_Color.a;float b=texture2D(rgbTex,uv+delta).a*gl_Color.a;gl_FragColor=vec4(gl_Color.rgb*a,(1.0-a)*(1.0-b));}"
        } else if glyph {
            "#version 120\nuniform sampler2D rgbTex;uniform vec2 delta;void main(){vec2 uv=gl_TexCoord[0].xy;float a=texture2D(rgbTex,uv).a;float b=texture2D(rgbTex,uv+delta).a;gl_FragColor=vec4(mix(gl_Color.rgb,vec3(1.0),a),max(a,b));}"
        } else if weighted {
            "#version 120\nuniform sampler2D rgbTex; void main(){float w=dot(gl_Color,gl_TextureEnvColor[1]);gl_FragColor=vec4(w*vec3(1.0,0.9,0.8),0.75*(1.0-w))*texture2D(rgbTex,gl_TexCoord[0].xy).r;}"
        } else if red_only {
            "#version 120\nuniform sampler2D rgbTex; void main(){gl_FragColor=gl_Color*texture2D(rgbTex,gl_TexCoord[0].xy).r;}"
        } else if packed {
            "#version 120\nuniform sampler2D rgbTex; void main(){gl_FragColor=gl_Color*texture2D(rgbTex,gl_TexCoord[0].xy);}"
        } else if offset_mask {
            "#version 120\nuniform sampler2D rgbTex; void main(){vec2 uv=gl_TexCoord[0].xy;uv.x-=dot(gl_TextureEnvColor[1].rgb,gl_Color.rgb);gl_FragColor=vec4(gl_TextureEnvColor[2].rgb,texture2D(rgbTex,uv).r*gl_Color.a);}"
        } else if projected {
            "#version 120\nuniform sampler2D rgbTex; void main(){float a=texture2D(rgbTex,gl_TexCoord[0].xy).r;float b=texture2D(rgbTex,gl_TexCoord[1].xy).r;gl_FragColor=vec4(gl_Color.rgb*mix(a,b,gl_Color.a),1.0);}"
        } else if coverage {
            "#version 120\nuniform sampler2D rgbTex; void main(){gl_FragColor=texture2D(rgbTex,gl_TexCoord[0].xy).rrrr;}"
        } else if cloud {
            "#version 120\nuniform sampler2D rgbTex,maskTex; void main(){float a=texture2D(rgbTex,gl_TexCoord[0].xy).a;float b=texture2D(rgbTex,gl_TexCoord[1].xy).a;gl_FragColor=vec4((a+b-a*b)*texture2D(maskTex,gl_TexCoord[1].xy).a);}"
        } else if split {
            "#version 120\nuniform sampler2D rgbTex,maskTex; void main(){vec2 uv=gl_TexCoord[0].xy;gl_FragColor=gl_Color*vec4(texture2D(rgbTex,uv).rgb,texture2D(maskTex,uv).r);}"
        } else {
            "#version 120\nuniform sampler2D rgbTex; void main(){gl_FragColor=vec4(gl_Color.rgb,texture2D(rgbTex,gl_TexCoord[0].xy).r);}"
        };
        let shader=gl21::CreateShader(gl21::FRAGMENT_SHADER);
        if shader==0 {return false;}
        gl21::ShaderSource(shader,1,&src.as_ptr().cast(),&(src.len() as i32));
        gl21::CompileShader(shader);
        let mut ok=0;
        gl21::GetShaderiv(shader,gl21::COMPILE_STATUS,&mut ok);
        if ok==0 {gl21::DeleteShader(shader);return false;}
        let p=gl21::CreateProgram();
        if p==0 {gl21::DeleteShader(shader);return false;}
        gl21::AttachShader(p,shader);
        gl21::DeleteShader(shader);
        if packed {
            let vs="#version 120\nvoid main(){vec2 v=gl_MultiTexCoord1.xy;vec4 c=vec4(floor(v.x),fract(v.x),floor(v.y),fract(v.y))*vec4(0.000488281,2.0,0.000488281,2.0);gl_Position=ftransform();gl_TexCoord[0]=gl_MultiTexCoord0;gl_FrontColor=c;gl_BackColor=c;}";
            let v=gl21::CreateShader(gl21::VERTEX_SHADER);
            if v==0 {gl21::DeleteProgram(p);return false;}
            gl21::ShaderSource(v,1,&vs.as_ptr().cast(),&(vs.len() as i32));
            gl21::CompileShader(v);
            gl21::GetShaderiv(v,gl21::COMPILE_STATUS,&mut ok);
            if ok!=0 {gl21::AttachShader(p,v);}
            gl21::DeleteShader(v);
            if ok==0 {gl21::DeleteProgram(p);return false;}
        }
        gl21::LinkProgram(p);
        gl21::GetProgramiv(p,gl21::LINK_STATUS,&mut ok);
        log!("ART_MASK split={split} linked={ok}");
        if ok==0 {gl21::DeleteProgram(p);return false;}
        gl21::UseProgram(p);
        gl21::Uniform1i(gl21::GetUniformLocation(p,b"rgbTex\0".as_ptr().cast()),0);
        if glyph {log!("ART_GLYPH indicator={indicator} offset={offset:?}");gl21::Uniform2f(gl21::GetUniformLocation(p,b"delta\0".as_ptr().cast()),offset[0],offset[1]);}
        if split {gl21::Uniform1i(gl21::GetUniformLocation(p,b"maskTex\0".as_ptr().cast()),1);}
        *slot=Some(p);
        true
    }

    unsafe fn begin_rim_glass(&mut self)->bool {
        if gl21::IsEnabled(gl21::BLEND)==0 || gl21::IsEnabled(gl21::NORMAL_ARRAY)==0 {return false;}
        let mut color=[0f32;4];
        gl21::GetTexEnvfv(gl21::TEXTURE_ENV,gl21::TEXTURE_ENV_COLOR,color.as_mut_ptr());
        let eight=color==[0.1875,0.3125,0.6875,0.5625];
        if !eight && color != [0.1875,0.3125,0.6875,0.8125] {return false;}
        let mut source=0;
        gl21::GetTexEnviv(gl21::TEXTURE_ENV,gl21::SOURCE0_RGB,&mut source);
        if source!=gl21::CONSTANT as i32 {return false;}
        let mut current=0;
        gl21::GetIntegerv(gl21::CURRENT_PROGRAM,&mut current);
        if current!=0 {return false;}
        let program=*self.state.glass_program[eight as usize].get_or_insert_with(|| {
            let p=gl21::CreateProgram();
            if p==0 {return 0;}
            let bias=if eight {"0.0"} else {"1.0/6.0"};
            let response=if eight {"0.75*(1.0-t)+pow(t,8.0)"} else {"1.125*(1.0-t)+pow(t,16.0)"};
            for (kind,src) in [
                (gl21::VERTEX_SHADER, "#version 120\nvarying vec3 normalDir; void main(){gl_Position=ftransform();normalDir=mat3(gl_ModelViewProjectionMatrix)*(gl_Normal+vec3(BIAS,0.0,0.0));gl_FrontColor=gl_Color;}"),
                (gl21::FRAGMENT_SHADER, "#version 120\nvarying vec3 normalDir; void main(){float facing=normalize(normalDir).z;float t=facing*facing;gl_FragColor=gl_Color*(RESPONSE);}")
            ] {
                let src=src.replace("BIAS",bias).replace("RESPONSE",response);
                let shader=gl21::CreateShader(kind);
                if shader==0 {gl21::DeleteProgram(p);return 0;}
                gl21::ShaderSource(shader,1,&src.as_ptr().cast(),&(src.len() as i32));
                gl21::CompileShader(shader);
                let mut ok=0;
                gl21::GetShaderiv(shader,gl21::COMPILE_STATUS,&mut ok);
                if ok!=0 {gl21::AttachShader(p,shader);}
                gl21::DeleteShader(shader);
                if ok==0 {gl21::DeleteProgram(p);return 0;}
            }
            gl21::LinkProgram(p);
            let mut ok=0;
            gl21::GetProgramiv(p,gl21::LINK_STATUS,&mut ok);
            log!("ART_RIM eight={eight} linked={ok}");
            if ok==0 {gl21::DeleteProgram(p);return 0;}
            p
        });
        if program==0 {return false;}
        gl21::UseProgram(program);
        true
    }
}

// Offset is relative to the buffer captured when the pointer was set.
// GL stride zero means tightly packed. End is exclusive.
fn fixed_array_span(offset: usize, first: usize, count: usize, size: usize, stride: usize) -> Option<usize> {
    let width = size.checked_mul(4)?;
    let last = first.checked_add(count.checked_sub(1)?)?;
    let advance = last.checked_mul(if stride == 0 { width } else { stride })?;
    offset.checked_add(advance)?.checked_add(width)
}

#[test]
fn phase28_fixed_array_span_covers_offset_stride_and_last_component() {
    assert_eq!(fixed_array_span(8, 2, 3, 2, 16), Some(80));
    assert_eq!(fixed_array_span(0, 1, 3, 3, 0), Some(48));
    assert_eq!(fixed_array_span(usize::MAX, 0, 1, 4, 0), None);
    assert_eq!(fixed_array_span(0, 0, 0, 4, 0), None);
}

impl GLES1OnGL2<'_> {
    /// If `pname` only exists in OpenGL ES 2.0, raise `GL_INVALID_ENUM` and
    /// return `true`, so the caller leaves the result untouched.
    fn reject_es2_only_get_param(&mut self, func: &str, pname: GLenum) -> bool {
        if !ES2_ONLY_GET_PARAMS.contains(&pname) {
            return false;
        }
        log_dbg!(
            "{}({:#x}): OpenGL ES 2.0 only, GL_INVALID_ENUM",
            func,
            pname
        );
        self.state.pending_error = Some(gl21::INVALID_ENUM);
        true
    }

    /// If any arrays with fixed-point data are in use at the time of a draw
    /// call, this function will convert the data to floating-point and
    /// replace the pointers. [Self::restore_fixed_point_arrays] can be called
    /// after to restore the original state.
    unsafe fn translate_fixed_point_arrays(
        &mut self,
        first: GLint,
        count: GLsizei,
    ) -> [Option<ArrayStateBackup>; ARRAYS.len()] {
        let mut backups: [Option<ArrayStateBackup>; ARRAYS.len()] = Default::default();
        if count == 0 || !self.state.pointer_is_fixed_point.iter().any(|&x| x) {
            return backups;
        }
        assert!(first >= 0 && count > 0);
        let mut previous_binding = 0;
        gl21::GetIntegerv(gl21::ARRAY_BUFFER_BINDING, &mut previous_binding);
        for (i, array_info) in ARRAYS.iter().enumerate() {
            // Decide whether we need to do anything for this array

            if !self.state.pointer_is_fixed_point[i] {
                continue;
            }

            // There is one texture co-ordinates pointer per texture unit.
            let old_client_active_texture = if array_info.name == gl21::TEXTURE_COORD_ARRAY {
                // Is the texture unit involved in this draw call fixed-point?
                // If not, we don't need to do anything.
                let mut active_texture: GLenum = 0;
                gl21::GetIntegerv(
                    gl21::ACTIVE_TEXTURE,
                    &mut active_texture as *mut _ as *mut _,
                );
                if !self
                    .state
                    .fixed_point_texture_units
                    .contains(&active_texture)
                {
                    continue;
                }

                // Make sure our glTexCoordPointer call will affect that unit.
                let mut old_client_active_texture: GLenum = 0;
                gl21::GetIntegerv(
                    gl21::CLIENT_ACTIVE_TEXTURE,
                    &mut old_client_active_texture as *mut _ as *mut _,
                );
                gl21::ClientActiveTexture(active_texture);
                Some(old_client_active_texture)
            } else {
                None
            };

            let mut is_active = gl21::FALSE;
            gl21::GetBooleanv(array_info.name, &mut is_active);
            if is_active != gl21::TRUE {
                if let Some(old) = old_client_active_texture {
                    gl21::ClientActiveTexture(old);
                }
                continue;
            }

            let mut buffer_binding = 0;
            gl21::GetIntegerv(array_info.buffer_binding, &mut buffer_binding);

            // Get and back up data

            let size = array_info.size.map(|size_enum| {
                let mut size: GLint = 0;
                gl21::GetIntegerv(size_enum, &mut size);
                size
            });
            let mut stride: GLsizei = 0;
            gl21::GetIntegerv(array_info.stride, &mut stride);
            let old_pointer = {
                let mut pointer: *mut GLvoid = std::ptr::null_mut();
                // The second argument to glGetPointerv must be a mutable
                // pointer, but gl_generator generates the wrong signature
                // by mistake, see https://github.com/brendanzab/gl-rs/issues/541
                #[allow(clippy::unnecessary_mut_passed)]
                gl21::GetPointerv(array_info.pointer, &mut pointer);
                pointer.cast_const()
            };

            backups[i] = Some(ArrayStateBackup {
                size,
                stride,
                pointer: old_pointer,
                buffer_binding: buffer_binding.try_into().unwrap(),
            });

            let size = size.unwrap_or_else(|| {
                assert!(array_info.name == gl21::NORMAL_ARRAY);
                3
            });
            let stride = if stride == 0 {
                // tightly packed mode
                size * 4 // sizeof(gl::FLOAT)
            } else {
                stride
            };

            let pointer = if buffer_binding != 0 {
                // Several arrays may refer to different buffers. ARRAY_BUFFER
                // at draw time need not be any of them.
                gl21::BindBuffer(gl21::ARRAY_BUFFER, buffer_binding as GLuint);
                let mut byte_len = 0;
                gl21::GetBufferParameteriv(gl21::ARRAY_BUFFER, gl21::BUFFER_SIZE, &mut byte_len);
                let end = fixed_array_span(old_pointer as usize, first as usize, count as usize,
                    size as usize, stride as usize).expect("invalid fixed array range");
                assert!(byte_len >= 0 && end <= byte_len as usize, "fixed array outside captured buffer");
                #[cfg(windows)]
                if crate::phase1::automated() {
                    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
                    if N.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 8 {
                        log!("fixed28 slot={} draw={} captured={} bytes={} end={}", i, previous_binding, buffer_binding, byte_len, end);
                    }
                }
                let mapped = gl21::MapBuffer(gl21::ARRAY_BUFFER, gl21::READ_ONLY);
                assert!(!mapped.is_null());
                mapped.add(old_pointer as usize)
            } else {
                old_pointer
            };

            let buffer = &mut self.state.fixed_point_translation_buffers[i];
            buffer.clear();
            buffer.resize(((first + count) * size).try_into().unwrap(), 0.0);

            {
                assert!(first >= 0 && count >= 0 && size >= 0 && stride >= 0);
                let first = first as usize;
                let count = count as usize;
                let size = size as usize;
                let stride = stride as usize;
                for j in first..(first + count) {
                    let vector_ptr: *const GLvoid = pointer.add(j * stride);
                    let vector_ptr: *const GLfixed = vector_ptr.cast();
                    for k in 0..size {
                        buffer[j * size + k] = fixed_to_float(vector_ptr.add(k).read_unaligned());
                    }
                }
            }

            if buffer_binding != 0 {
                assert_eq!(gl21::UnmapBuffer(gl21::ARRAY_BUFFER), gl21::TRUE);
            }
            // Host addresses below must never be taken for buffer offsets.
            gl21::BindBuffer(gl21::ARRAY_BUFFER, 0);

            let buffer_ptr: *const GLfloat = buffer.as_ptr();
            let buffer_ptr: *const GLvoid = buffer_ptr.cast();
            match array_info.name {
                gl21::COLOR_ARRAY => gl21::ColorPointer(size, gl21::FLOAT, 0, buffer_ptr),
                gl21::NORMAL_ARRAY => {
                    assert!(size == 3);
                    gl21::NormalPointer(gl21::FLOAT, 0, buffer_ptr)
                }
                gl21::TEXTURE_COORD_ARRAY => {
                    gl21::TexCoordPointer(size, gl21::FLOAT, 0, buffer_ptr)
                }
                gl21::VERTEX_ARRAY => gl21::VertexPointer(size, gl21::FLOAT, 0, buffer_ptr),
                _ => unreachable!(),
            }

            if let Some(old_client_active_texture) = old_client_active_texture {
                gl21::ClientActiveTexture(old_client_active_texture);
            }
        }
        gl21::BindBuffer(gl21::ARRAY_BUFFER, previous_binding as GLuint);
        backups
    }
    unsafe fn restore_fixed_point_arrays(
        &mut self,
        from_backup: [Option<ArrayStateBackup>; ARRAYS.len()],
    ) {
        if from_backup.iter().all(Option::is_none) { return; }
        let mut previous_binding = 0;
        gl21::GetIntegerv(gl21::ARRAY_BUFFER_BINDING, &mut previous_binding);
        for (i, backup) in from_backup.into_iter().enumerate() {
            let array_info = &ARRAYS[i];
            let Some(ArrayStateBackup {
                size,
                stride,
                pointer,
                buffer_binding,
            }) = backup
            else {
                continue;
            };

            gl21::BindBuffer(gl21::ARRAY_BUFFER, buffer_binding);

            match array_info.name {
                gl21::COLOR_ARRAY => {
                    gl21::ColorPointer(size.unwrap(), gl21::FLOAT, stride, pointer)
                }
                gl21::NORMAL_ARRAY => {
                    assert!(size.is_none());
                    gl21::NormalPointer(gl21::FLOAT, stride, pointer)
                }
                gl21::TEXTURE_COORD_ARRAY => {
                    let mut active_texture: GLenum = 0;
                    gl21::GetIntegerv(
                        gl21::ACTIVE_TEXTURE,
                        &mut active_texture as *mut _ as *mut _,
                    );
                    assert!(self
                        .state
                        .fixed_point_texture_units
                        .contains(&active_texture));
                    let mut old_client_active_texture: GLenum = 0;
                    gl21::GetIntegerv(
                        gl21::CLIENT_ACTIVE_TEXTURE,
                        &mut old_client_active_texture as *mut _ as *mut _,
                    );
                    gl21::ClientActiveTexture(active_texture);
                    gl21::TexCoordPointer(size.unwrap(), gl21::FLOAT, stride, pointer);
                    gl21::ClientActiveTexture(old_client_active_texture)
                }
                gl21::VERTEX_ARRAY => {
                    gl21::VertexPointer(size.unwrap(), gl21::FLOAT, stride, pointer)
                }
                _ => unreachable!(),
            }
        }
        gl21::BindBuffer(gl21::ARRAY_BUFFER, previous_binding as GLuint);
    }
}

// Shade models and pixel formats are not switchable capabilities.
fn invalid_enable_token(cap: GLenum) -> bool {
    matches!(cap, gl21::FLAT | gl21::ALPHA)
}

#[test]
fn phase28_pixel_format_is_not_an_alpha_test() {
    assert!(invalid_enable_token(gl21::ALPHA));
    assert!(invalid_enable_token(gl21::FLAT));
    assert!(!invalid_enable_token(gl21::ALPHA_TEST));
    assert!(!invalid_enable_token(gl21::BLEND));
}

// GL_ALPHA names a pixel format. It cannot be used in either factor
// position. Do not submit it as SRC_ALPHA or change the active factors.
fn reject_pixel_format_blend(error: &mut Option<GLenum>, src: GLenum, dst: GLenum) -> bool {
    if src == gl21::ALPHA || dst == gl21::ALPHA {
        error.get_or_insert(gl21::INVALID_ENUM);
        true
    } else {
        false
    }
}

#[test]
fn phase28_invalid_alpha_blend_leaves_existing_error_and_valid_pairs_untouched() {
    let mut error = None;
    for (src, dst) in [
        (gl21::ONE, gl21::ZERO),
        (gl21::SRC_ALPHA, gl21::ONE_MINUS_SRC_ALPHA),
        (gl21::DST_ALPHA, gl21::ONE_MINUS_DST_ALPHA),
        (gl21::SRC_ALPHA_SATURATE, gl21::ONE),
    ] {
        assert!(!reject_pixel_format_blend(&mut error, src, dst));
        assert_eq!(error, None);
    }
    assert!(reject_pixel_format_blend(&mut error, 0x1906, 0x0303));
    assert_eq!(error.take(), Some(gl21::INVALID_ENUM));
    assert!(reject_pixel_format_blend(&mut error, gl21::ONE, gl21::ALPHA));
    assert_eq!(error.take(), Some(gl21::INVALID_ENUM));
    error = Some(gl21::INVALID_OPERATION);
    assert!(reject_pixel_format_blend(&mut error, gl21::ALPHA, gl21::ONE));
    assert_eq!(error, Some(gl21::INVALID_OPERATION));
}

#[cfg(windows)]
unsafe fn trace_material_units(count:i32) {
    thread_local! {
        static SEEN: std::cell::RefCell<std::collections::HashSet<[i32;3]>> = Default::default();
    }
    let mut active=0;
    gl21::GetIntegerv(gl21::ACTIVE_TEXTURE,&mut active);
    let mut units=[0i32;3];
    for (i,t) in units.iter_mut().enumerate() {
        gl21::ActiveTexture(gl21::TEXTURE0+i as u32);
        if gl21::IsEnabled(gl21::TEXTURE_2D)!=0 {gl21::GetIntegerv(gl21::TEXTURE_BINDING_2D,t);}
    }
    gl21::ActiveTexture(active as _);
    SEEN.with(|v| {
        let mut s=v.borrow_mut();
        if s.len()<1024 && s.insert(units) {log!("ART_UNITS {units:?} n={count}");}
    });
}

impl GLES for GLES1OnGL2<'_> {
    fn palette_entry_points_available(&self) -> bool {
        // draw_skin transforms vertices on the CPU. Its VBO input reader
        // needs buffer queries and readback, even without ARB_matrix_palette.
        gl21::BindBuffer::is_loaded()
            && gl21::GetBufferParameteriv::is_loaded()
            && gl21::GetBufferSubData::is_loaded()
    }

    unsafe fn driver_description(&self) -> String {
        let version = CStr::from_ptr(gl21::GetString(gl21::VERSION) as *const _);
        let vendor = CStr::from_ptr(gl21::GetString(gl21::VENDOR) as *const _);
        let renderer = CStr::from_ptr(gl21::GetString(gl21::RENDERER) as *const _);
        // OpenGL's version string is just a number, so let's contextualize it.
        format!(
            "OpenGL {} / {} / {}",
            version.to_string_lossy(),
            vendor.to_string_lossy(),
            renderer.to_string_lossy()
        )
    }
    // Generic state manipulation
    fn reject_program_query(&mut self) {
        self.state.pending_error.get_or_insert(gl21::INVALID_OPERATION);
    }
    unsafe fn GetError(&mut self) -> GLenum {
        if let Some(error) = self.state.pending_error.take() {
            return error;
        }
        gl21::GetError()
    }
    unsafe fn Enable(&mut self, cap: GLenum) {
        if cap == 0x8840 { self.state.palette.enabled = true; return; }
        if invalid_enable_token(cap) {
            self.state.pending_error.get_or_insert(gl21::INVALID_ENUM);
            return;
        }
        if ARRAYS.iter().any(|&ArrayInfo { name, .. }| name == cap) {
            log_dbg!("Tolerating glEnable({:#x}) of client state", cap);
        } else if cap == gl21::PERSPECTIVE_CORRECTION_HINT
            || cap == gl21::SMOOTH
            || cap == gl21::BLEND_EQUATION
            || cap == gl21::TEXTURE
        {
            log_dbg!("Tolerating glEnable({:#x})", cap);
        } else {
            assert!(
                CAPABILITIES.contains(&cap),
                "Unexpected capability for glEnable({cap:#x})"
            );
        }
        gl21::Enable(cap);
    }
    unsafe fn IsEnabled(&mut self, cap: GLenum) -> GLboolean {
        if let Some(v) = self.state.palette.param(cap) {
            return (v != 0) as _;
        }
        if cap == points::ARRAY { return self.state.point_sizes.enabled as _; }
        assert!(
            CAPABILITIES.contains(&cap) || ARRAYS.iter().any(|&ArrayInfo { name, .. }| name == cap)
        );
        gl21::IsEnabled(cap)
    }
    unsafe fn Disable(&mut self, cap: GLenum) {
        if invalid_enable_token(cap) {
            self.state.pending_error.get_or_insert(gl21::INVALID_ENUM);
            return;
        }
        if cap == 0x8840 {
            self.state.palette.enabled = false;
            return;
        }
        if CAPABILITIES.contains(&cap) {
            log_dbg!("glDisable{:#x}", cap);
        } else if ARRAYS.iter().any(|&ArrayInfo { name, .. }| name == cap) {
            log_dbg!("Tolerating glDisable({:#x}) of client state", cap);
        } else if UNSUPPORTED_CAPABILITIES.contains(&cap) {
            log_dbg!("Tolerating glDisable({:#x}) of unsupported capability", cap);
        } else if GET_PARAMS.contains(cap) || UNSUPPORTED_GET_PARAMS.contains(cap) {
            log_dbg!("Tolerating glDisable({:#x}) of parameter", cap);
        } else {
            panic!("Unexpected glDisable({cap:#x})");
        }
        gl21::Disable(cap);
    }
    unsafe fn ClientActiveTexture(&mut self, texture: GLenum) {
        gl21::ClientActiveTexture(texture);
    }
    unsafe fn EnableClientState(&mut self, array: GLenum) {
        if self.state.palette.client(array, true) { return; }
        if array == points::ARRAY { self.state.point_sizes.enabled = true; return; }
        if CAPABILITIES.contains(&array) {
            log_dbg!(
                "Tolerating glEnableClientState({:#x}) of a capability",
                array
            );
        } else {
            assert!(
                ARRAYS.iter().any(|&ArrayInfo { name, .. }| name == array)
                    || is_matrix_palette_array(array)
            );
        }
        gl21::EnableClientState(array);
    }
    unsafe fn DisableClientState(&mut self, array: GLenum) {
        if self.state.palette.client(array, false) { return; }
        if array == points::ARRAY { self.state.point_sizes.enabled = false; return; }
        if CAPABILITIES.contains(&array) {
            log_dbg!(
                "Tolerating glDisableClientState({:#x}) of a capability",
                array
            );
        } else {
            assert!(
                ARRAYS.iter().any(|&ArrayInfo { name, .. }| name == array)
                    || is_matrix_palette_array(array)
            );
        }
        gl21::DisableClientState(array);
    }
    unsafe fn GetBooleanv(&mut self, pname: GLenum, params: *mut GLboolean) {
        if let Some(v) = self.state.palette.param(pname) { *params = (v != 0) as _; return; }
        if let Some(v) = self.state.point_sizes.param(pname) { *params=(v!=0) as _; return; }
        if self.reject_es2_only_get_param("glGetBooleanv", pname) {
            return;
        }
        let (type_, count) = GET_PARAMS.get_type_info(pname);
        match type_ {
            ParamType::Boolean => {
                gl21::GetBooleanv(pname, params);
            }
            ParamType::Float => {
                assert_eq!(count, 1); // TODO
                let mut f: GLfloat = 0.0;
                gl21::GetFloatv(pname, &mut f);
                *params = if f == 0.0 { gl21::FALSE } else { gl21::TRUE };
            }
            ParamType::Int => {
                assert_eq!(count, 1); // TODO
                let mut i: GLint = 0;
                gl21::GetIntegerv(pname, &mut i);
                *params = if i == 0 { gl21::FALSE } else { gl21::TRUE };
            }
            _ => unimplemented!("TODO: type conversion for {:?}", type_),
        }
    }
    // TODO: GetFixedv
    unsafe fn GetFloatv(&mut self, pname: GLenum, params: *mut GLfloat) {
        if let Some(v) = self.state.palette.param(pname) { *params = v as _; return; }
        if let Some(v) = self.state.point_sizes.param(pname) { *params=v as _; return; }
        if self.reject_es2_only_get_param("glGetFloatv", pname) {
            return;
        }
        let (type_, count) = GET_PARAMS.get_type_info(pname);
        match type_ {
            // Desktop GL converts each signed origin and extent to float.
            // Other integer queries can require different conversions.
            ParamType::Int if matches!(pname, gl21::SCISSOR_BOX | gl21::VIEWPORT) => {
                debug_assert_eq!(count, 4);
                gl21::GetFloatv(pname, params);
            }
            ParamType::Float | ParamType::FloatSpecial => {
                gl21::GetFloatv(pname, params);
            }
            _ => unimplemented!("TODO: type conversion for {:?}", type_),
        }
    }
    unsafe fn GetIntegerv(&mut self, pname: GLenum, params: *mut GLint) {
        // OES_read_format describes the preferred pair at the GLES
        // boundary. Use the same lossless byte path as our RGBA readback.
        // The desktop 2.1 driver need not expose the GLES query tokens.
        match pname {
            0x8b9b => { *params = gl21::RGBA as GLint; return; }
            0x8b9a => { *params = gl21::UNSIGNED_BYTE as GLint; return; }
            _ => {}
        }
        if let Some(v) = self.state.palette.param(pname) { *params = v; return; }
        if pname == gl21::VERTEX_ARRAY_TYPE && self.state.byte_vertex {
            *params = gl21::BYTE as _;
            return;
        }
        if pname == gl21::TEXTURE_COORD_ARRAY_TYPE && !self.state.byte_texcoords.is_empty() {
            let mut unit = 0;
            gl21::GetIntegerv(gl21::CLIENT_ACTIVE_TEXTURE, &mut unit);
            if self.state.byte_texcoords.contains(&(unit as GLenum)) {
                *params = gl21::BYTE as _;
                return;
            }
        }
        if let Some(v) = self.state.point_sizes.param(pname) { *params=v; return; }
        if self.reject_es2_only_get_param("glGetIntegerv", pname) {
            return;
        }

        let (type_, _count) = GET_PARAMS.get_type_info(pname);

        // Float parameters that can be queried as integers.
        let allowed_float = type_ == ParamType::Float
            && (integer_range_query(pname)
                || pname == gl21::POINT_SIZE_MAX
                || pname == gl21::MAX_TEXTURE_MAX_ANISOTROPY_EXT
                || pname == gl21::MAX_TEXTURE_LOD_BIAS_EXT);

        assert!(type_ == ParamType::Int || allowed_float);

        gl21::GetIntegerv(pname, params);
    }
    unsafe fn GetTexEnviv(&mut self, target: GLenum, pname: GLenum, params: *mut GLint) {
        let (type_, _count) = TEX_ENV_PARAMS.get_type_info(pname);
        assert!(type_ == ParamType::Int);
        assert_eq!(target, gl21::TEXTURE_ENV);
        gl21::GetTexEnviv(target, pname, params);
    }
    unsafe fn GetTexEnvfv(&mut self, target: GLenum, pname: GLenum, params: *mut GLfloat) {
        let (type_, _count) = TEX_ENV_PARAMS.get_type_info(pname);
        assert!(type_ == ParamType::Float);
        assert_eq!(target, gl21::TEXTURE_ENV);
        gl21::GetTexEnvfv(target, pname, params);
    }
    unsafe fn GetPointerv(&mut self, pname: GLenum, params: *mut *const GLvoid) {
        if let Some(v) = self.state.palette.pointer(pname) { *params = v as _; return; }
        if pname == points::POINTER { *params=self.state.point_sizes.pointer as _; return; }
        assert!(ARRAYS
            .iter()
            .any(|&ArrayInfo { pointer, .. }| pname == pointer));
        // The second argument to glGetPointerv must be a mutable pointer,
        // but gl_generator generates the wrong signature by mistake, see
        // https://github.com/brendanzab/gl-rs/issues/541
        gl21::GetPointerv(pname, params as *mut _ as *const _);
    }
    unsafe fn Hint(&mut self, target: GLenum, mode: GLenum) {
        assert!([
            gl21::FOG_HINT,
            gl21::GENERATE_MIPMAP_HINT,
            gl21::LINE_SMOOTH_HINT,
            gl21::PERSPECTIVE_CORRECTION_HINT,
            gl21::POINT_SMOOTH_HINT
        ]
        .contains(&target));
        if mode == 0x0 {
            log_dbg!("Tolerating glHint({:#x}, {:#x})", target, mode);
        } else {
            assert!(
                [gl21::FASTEST, gl21::NICEST, gl21::DONT_CARE].contains(&mode),
                "Unexpected mode in glHint({target:#x}, {mode:#x})"
            );
        }
        gl21::Hint(target, mode);
    }
    unsafe fn Finish(&mut self) {
        gl21::Finish();
    }
    unsafe fn Flush(&mut self) {
        gl21::Flush();
    }
    unsafe fn GetString(&mut self, name: GLenum) -> *const GLubyte {
        gl21::GetString(name)
    }

    // Other state manipulation
    unsafe fn AlphaFunc(&mut self, func: GLenum, ref_: GLclampf) {
        assert!([
            gl21::NEVER,
            gl21::LESS,
            gl21::EQUAL,
            gl21::LEQUAL,
            gl21::GREATER,
            gl21::NOTEQUAL,
            gl21::GEQUAL,
            gl21::ALWAYS
        ]
        .contains(&func));
        gl21::AlphaFunc(func, ref_)
    }
    unsafe fn AlphaFuncx(&mut self, func: GLenum, ref_: GLclampx) {
        self.AlphaFunc(func, fixed_to_float(ref_))
    }
    unsafe fn BlendFunc(&mut self, sfactor: GLenum, dfactor: GLenum) {
        if reject_pixel_format_blend(&mut self.state.pending_error, sfactor, dfactor) {
            return;
        }
        let common_factors = [
            gl21::ZERO,
            gl21::ONE,
            gl21::SRC_ALPHA,
            gl21::ONE_MINUS_SRC_ALPHA,
            gl21::DST_ALPHA,
            gl21::ONE_MINUS_DST_ALPHA,
        ];
        let sfactors = [
            gl21::DST_COLOR,
            gl21::ONE_MINUS_DST_COLOR,
            gl21::SRC_ALPHA_SATURATE,
        ];
        let dfactors = [gl21::SRC_COLOR, gl21::ONE_MINUS_SRC_COLOR];
        assert!(
            common_factors.contains(&sfactor)
                || sfactors.contains(&sfactor)
                || dfactors.contains(&sfactor)
        );
        assert!(
            common_factors.contains(&dfactor)
                || sfactors.contains(&dfactor)
                || dfactors.contains(&dfactor)
        );
        if sfactors.contains(&dfactor) {
            log_dbg!("Tolerating sfactor {:#x} in dfactor argument", dfactor);
        }
        if dfactors.contains(&sfactor) {
            log_dbg!("Tolerating dfactor {:#x} in sfactor argument", sfactor);
        }
        gl21::BlendFunc(sfactor, dfactor);
    }
    unsafe fn BlendEquationOES(&mut self, mode: GLenum) {
        let functions = [
            gl21::FUNC_ADD,
            gl21::FUNC_SUBTRACT,
            gl21::FUNC_REVERSE_SUBTRACT,
        ];
        assert!(functions.contains(&mode));
        gl21::BlendEquation(mode);
    }
    unsafe fn ColorMask(
        &mut self,
        red: GLboolean,
        green: GLboolean,
        blue: GLboolean,
        alpha: GLboolean,
    ) {
        gl21::ColorMask(red, green, blue, alpha)
    }
    unsafe fn ClipPlanef(&mut self, plane: GLenum, equation: *const GLfloat) {
        let mut max_planes = 0;
        gl21::GetIntegerv(gl21::MAX_CLIP_PLANES, &mut max_planes);
        assert!(gl21::CLIP_PLANE0 <= plane && plane < (gl21::CLIP_PLANE0 + max_planes as u32));

        let mut equation_double: [GLdouble; 4] = [0.0; 4];
        #[allow(clippy::needless_range_loop)]
        for i in 0..4 {
            equation_double[i] = *equation.wrapping_add(i) as GLdouble;
        }
        gl21::ClipPlane(plane, &equation_double as _)
    }
    unsafe fn ClipPlanex(&mut self, plane: GLenum, equation: *const GLfixed) {
        let mut max_planes = 0;
        gl21::GetIntegerv(gl21::MAX_CLIP_PLANES, &mut max_planes);
        assert!(gl21::CLIP_PLANE0 <= plane && plane < (gl21::CLIP_PLANE0 + max_planes as u32));

        let mut equation_double: [GLdouble; 4] = [0.0; 4];
        #[allow(clippy::needless_range_loop)]
        for i in 0..4 {
            equation_double[i] = fixed_to_float(*equation.wrapping_add(i)) as GLdouble;
        }
        gl21::ClipPlane(plane, &equation_double as _)
    }
    unsafe fn CullFace(&mut self, mode: GLenum) {
        if mode == gl21::CCW {
            log_dbg!("Tolerating glCullFace({:#x})", mode);
        } else {
            assert!(
                [gl21::FRONT, gl21::BACK, gl21::FRONT_AND_BACK].contains(&mode),
                "Unexpected glCullFace({mode:#x})"
            );
        }
        gl21::CullFace(mode);
    }
    unsafe fn DepthFunc(&mut self, func: GLenum) {
        assert!([
            gl21::NEVER,
            gl21::LESS,
            gl21::EQUAL,
            gl21::LEQUAL,
            gl21::GREATER,
            gl21::NOTEQUAL,
            gl21::GEQUAL,
            gl21::ALWAYS
        ]
        .contains(&func));
        gl21::DepthFunc(func)
    }
    unsafe fn DepthMask(&mut self, flag: GLboolean) {
        gl21::DepthMask(flag)
    }
    unsafe fn FrontFace(&mut self, mode: GLenum) {
        assert!(mode == gl21::CW || mode == gl21::CCW);
        gl21::FrontFace(mode);
    }
    unsafe fn DepthRangef(&mut self, near: GLclampf, far: GLclampf) {
        gl21::DepthRange(near.into(), far.into())
    }
    unsafe fn DepthRangex(&mut self, near: GLclampx, far: GLclampx) {
        gl21::DepthRange(fixed_to_float(near).into(), fixed_to_float(far).into())
    }
    unsafe fn PolygonOffset(&mut self, factor: GLfloat, units: GLfloat) {
        gl21::PolygonOffset(factor, units)
    }
    unsafe fn PolygonOffsetx(&mut self, factor: GLfixed, units: GLfixed) {
        gl21::PolygonOffset(fixed_to_float(factor), fixed_to_float(units))
    }
    unsafe fn SampleCoverage(&mut self, value: GLclampf, invert: GLboolean) {
        gl21::SampleCoverage(value, invert)
    }
    unsafe fn SampleCoveragex(&mut self, value: GLclampx, invert: GLboolean) {
        gl21::SampleCoverage(fixed_to_float(value), invert)
    }
    unsafe fn ShadeModel(&mut self, mode: GLenum) {
        assert!(mode == gl21::FLAT || mode == gl21::SMOOTH);
        gl21::ShadeModel(mode);
    }
    unsafe fn Scissor(&mut self, x: GLint, y: GLint, width: GLsizei, height: GLsizei) {
        gl21::Scissor(x, y, width, height)
    }
    unsafe fn Viewport(&mut self, x: GLint, y: GLint, width: GLsizei, height: GLsizei) {
        gl21::Viewport(x, y, width, height)
    }
    unsafe fn LineWidth(&mut self, val: GLfloat) {
        gl21::LineWidth(val)
    }
    unsafe fn LineWidthx(&mut self, val: GLfixed) {
        gl21::LineWidth(fixed_to_float(val))
    }
    unsafe fn StencilFunc(&mut self, func: GLenum, ref_: GLint, mask: GLuint) {
        assert!([
            gl21::NEVER,
            gl21::LESS,
            gl21::EQUAL,
            gl21::LEQUAL,
            gl21::GREATER,
            gl21::NOTEQUAL,
            gl21::GEQUAL,
            gl21::ALWAYS
        ]
        .contains(&func));
        gl21::StencilFunc(func, ref_, mask);
    }
    unsafe fn StencilOp(&mut self, sfail: GLenum, dpfail: GLenum, dppass: GLenum) {
        for enum_ in [sfail, dpfail, dppass].iter() {
            assert!([
                gl21::KEEP,
                gl21::ZERO,
                gl21::REPLACE,
                gl21::INCR,
                gl21::DECR,
                gl21::INVERT,
            ]
            .contains(enum_));
        }
        gl21::StencilOp(sfail, dpfail, dppass);
    }
    unsafe fn StencilMask(&mut self, mask: GLuint) {
        gl21::StencilMask(mask);
    }
    unsafe fn LogicOp(&mut self, opcode: GLenum) {
        assert!([
            gl21::CLEAR,
            gl21::SET,
            gl21::COPY,
            gl21::COPY_INVERTED,
            gl21::NOOP,
            gl21::INVERT,
            gl21::AND,
            gl21::NAND,
            gl21::OR,
            gl21::NOR,
            gl21::XOR,
            gl21::EQUIV,
            gl21::AND_REVERSE,
            gl21::AND_INVERTED,
            gl21::OR_REVERSE,
            gl21::OR_INVERTED,
        ]
        .contains(&opcode));
        gl21::LogicOp(opcode);
    }

    // Points
    unsafe fn PointSize(&mut self, size: GLfloat) {
        gl21::PointSize(size)
    }
    unsafe fn PointSizex(&mut self, size: GLfixed) {
        gl21::PointSize(fixed_to_float(size))
    }
    unsafe fn PointSizePointerOES(
        &mut self,
        type_: GLenum,
        stride: GLsizei,
        pointer: *const GLvoid,
    ) {
        if !matches!(type_, gl21::FLOAT | gles11::FIXED) {
            self.state.pending_error.get_or_insert(gl21::INVALID_ENUM);
            return;
        }
        if stride < 0 {
            self.state.pending_error.get_or_insert(gl21::INVALID_VALUE);
            return;
        }
        let mut buffer = 0;
        gl21::GetIntegerv(gl21::ARRAY_BUFFER_BINDING, &mut buffer);
        self.state.point_sizes = points::Sizes {
            enabled: self.state.point_sizes.enabled, format:type_, stride,
            pointer:pointer as usize, buffer:buffer as _,
        };
    }
    unsafe fn PointParameterf(&mut self, pname: GLenum, param: GLfloat) {
        gl21::PointParameterf(pname, param)
    }
    unsafe fn PointParameterx(&mut self, pname: GLenum, param: GLfixed) {
        POINT_PARAMS.setx(
            |param| gl21::PointParameterf(pname, param),
            |_| unreachable!(), // no integer parameters exist
            pname,
            param,
        );
    }
    unsafe fn PointParameterfv(&mut self, pname: GLenum, params: *const GLfloat) {
        gl21::PointParameterfv(pname, params)
    }
    unsafe fn PointParameterxv(&mut self, pname: GLenum, params: *const GLfixed) {
        POINT_PARAMS.setxv(
            |params| gl21::PointParameterfv(pname, params),
            |_| unreachable!(), // no integer parameters exist
            pname,
            params,
        );
    }

    // Lighting and materials
    unsafe fn Fogf(&mut self, pname: GLenum, param: GLfloat) {
        FOG_PARAMS.assert_component_count(pname, 1);
        gl21::Fogf(pname, param);
    }
    unsafe fn Fogx(&mut self, pname: GLenum, param: GLfixed) {
        FOG_PARAMS.setx(
            |param| gl21::Fogf(pname, param),
            |param| gl21::Fogi(pname, param),
            pname,
            param,
        )
    }
    unsafe fn Fogfv(&mut self, pname: GLenum, params: *const GLfloat) {
        FOG_PARAMS.assert_known_param(pname);
        gl21::Fogfv(pname, params);
    }
    unsafe fn Fogxv(&mut self, pname: GLenum, params: *const GLfixed) {
        FOG_PARAMS.setxv(
            |params| gl21::Fogfv(pname, params),
            |params| gl21::Fogiv(pname, params),
            pname,
            params,
        )
    }
    unsafe fn Lightf(&mut self, light: GLenum, pname: GLenum, param: GLfloat) {
        LIGHT_PARAMS.assert_component_count(pname, 1);
        gl21::Lightf(light, pname, param);
    }
    unsafe fn Lightx(&mut self, light: GLenum, pname: GLenum, param: GLfixed) {
        LIGHT_PARAMS.setx(
            |param| gl21::Lightf(light, pname, param),
            |param| gl21::Lighti(light, pname, param),
            pname,
            param,
        )
    }
    unsafe fn Lightfv(&mut self, light: GLenum, pname: GLenum, params: *const GLfloat) {
        LIGHT_PARAMS.assert_known_param(pname);
        gl21::Lightfv(light, pname, params);
    }
    unsafe fn Lightxv(&mut self, light: GLenum, pname: GLenum, params: *const GLfixed) {
        LIGHT_PARAMS.setxv(
            |params| gl21::Lightfv(light, pname, params),
            |params| gl21::Lightiv(light, pname, params),
            pname,
            params,
        )
    }
    unsafe fn LightModelf(&mut self, pname: GLenum, param: GLfloat) {
        LIGHT_MODEL_PARAMS.assert_component_count(pname, 1);
        gl21::LightModelf(pname, param)
    }
    unsafe fn LightModelx(&mut self, pname: GLenum, param: GLfixed) {
        LIGHT_MODEL_PARAMS.setx(
            |param| gl21::LightModelf(pname, param),
            |param| gl21::LightModeli(pname, param),
            pname,
            param,
        )
    }
    unsafe fn LightModelfv(&mut self, pname: GLenum, params: *const GLfloat) {
        LIGHT_MODEL_PARAMS.assert_known_param(pname);
        gl21::LightModelfv(pname, params)
    }
    unsafe fn LightModelxv(&mut self, pname: GLenum, params: *const GLfixed) {
        LIGHT_MODEL_PARAMS.setxv(
            |param| gl21::LightModelfv(pname, param),
            |param| gl21::LightModeliv(pname, param),
            pname,
            params,
        )
    }
    unsafe fn Materialf(&mut self, face: GLenum, pname: GLenum, param: GLfloat) {
        assert!(face == gl21::FRONT_AND_BACK);
        MATERIAL_PARAMS.assert_component_count(pname, 1);
        gl21::Materialf(face, pname, param);
    }
    unsafe fn Materialx(&mut self, face: GLenum, pname: GLenum, param: GLfixed) {
        assert!(face == gl21::FRONT_AND_BACK);
        MATERIAL_PARAMS.setx(
            |param| gl21::Materialf(face, pname, param),
            |_| unreachable!(), // no integer parameters exist
            pname,
            param,
        )
    }
    unsafe fn Materialfv(&mut self, face: GLenum, pname: GLenum, params: *const GLfloat) {
        if face == gl21::FRONT || face == gl21::BACK {
            log!(
                "App is calling glMaterialfv({:#x}, {:#x}, {:?}) with wrong face value, ignoring",
                face,
                pname,
                params
            );
            return;
        }
        assert!(face == gl21::FRONT_AND_BACK);
        MATERIAL_PARAMS.assert_known_param(pname);
        gl21::Materialfv(face, pname, params);
    }
    unsafe fn Materialxv(&mut self, face: GLenum, pname: GLenum, params: *const GLfixed) {
        assert!(face == gl21::FRONT_AND_BACK);
        MATERIAL_PARAMS.setxv(
            |params| gl21::Materialfv(face, pname, params),
            |_| unreachable!(), // no integer parameters exist
            pname,
            params,
        )
    }

    // Buffers
    unsafe fn IsBuffer(&mut self, buffer: GLuint) -> GLboolean {
        gl21::IsBuffer(buffer)
    }
    unsafe fn GenBuffers(&mut self, n: GLsizei, buffers: *mut GLuint) {
        gl21::GenBuffers(n, buffers)
    }
    unsafe fn DeleteBuffers(&mut self, n: GLsizei, buffers: *const GLuint) {
        for i in 0..n {
            let deleted = *buffers.add(i as usize);
            if deleted == 0 { continue; }
            self.state.inactive_sizes.retain(|_, sizes| sizes.buffer != deleted);
            if deleted == self.state.point_sizes.buffer {
                self.state.point_sizes = Default::default();
            }
        }
        gl21::DeleteBuffers(n, buffers)
    }
    unsafe fn BindBuffer(&mut self, target: GLenum, buffer: GLuint) {
        assert!(target == gl21::ARRAY_BUFFER || target == gl21::ELEMENT_ARRAY_BUFFER);
        gl21::BindBuffer(target, buffer)
    }
    unsafe fn BufferData(
        &mut self,
        target: GLenum,
        size: GLsizeiptr,
        data: *const GLvoid,
        usage: GLenum,
    ) {
        assert!(target == gl21::ARRAY_BUFFER || target == gl21::ELEMENT_ARRAY_BUFFER);
        gl21::BufferData(target, size, data, usage)
    }

    unsafe fn BufferSubData(
        &mut self,
        target: GLenum,
        offset: GLintptr,
        size: GLsizeiptr,
        data: *const GLvoid,
    ) {
        assert!(target == gl21::ARRAY_BUFFER || target == gl21::ELEMENT_ARRAY_BUFFER);
        gl21::BufferSubData(target, offset, size, data)
    }

    // Non-pointers
    unsafe fn Color4f(&mut self, red: GLfloat, green: GLfloat, blue: GLfloat, alpha: GLfloat) {
        gl21::Color4f(red, green, blue, alpha)
    }
    unsafe fn Color4x(&mut self, red: GLfixed, green: GLfixed, blue: GLfixed, alpha: GLfixed) {
        gl21::Color4f(
            fixed_to_float(red),
            fixed_to_float(green),
            fixed_to_float(blue),
            fixed_to_float(alpha),
        )
    }
    unsafe fn Color4ub(&mut self, red: GLubyte, green: GLubyte, blue: GLubyte, alpha: GLubyte) {
        gl21::Color4ub(red, green, blue, alpha)
    }
    unsafe fn Normal3f(&mut self, nx: GLfloat, ny: GLfloat, nz: GLfloat) {
        gl21::Normal3f(nx, ny, nz)
    }
    unsafe fn Normal3x(&mut self, nx: GLfixed, ny: GLfixed, nz: GLfixed) {
        gl21::Normal3f(fixed_to_float(nx), fixed_to_float(ny), fixed_to_float(nz))
    }

    // Pointers
    unsafe fn ColorPointer(
        &mut self,
        size: GLint,
        type_: GLenum,
        stride: GLsizei,
        pointer: *const GLvoid,
    ) {
        assert!(size == 4);
        if type_ == gles11::FIXED {
            // Translation deferred until draw call
            self.state.pointer_is_fixed_point[0] = true;
            gl21::ColorPointer(size, gl21::FLOAT, stride, pointer)
        } else {
            assert!(type_ == gl21::UNSIGNED_BYTE || type_ == gl21::FLOAT);
            self.state.pointer_is_fixed_point[0] = false;
            gl21::ColorPointer(size, type_, stride, pointer)
        }
    }
    unsafe fn NormalPointer(&mut self, type_: GLenum, stride: GLsizei, pointer: *const GLvoid) {
        if type_ == gles11::FIXED {
            // Translation deferred until draw call
            self.state.pointer_is_fixed_point[1] = true;
            gl21::NormalPointer(gl21::FLOAT, stride, pointer)
        } else {
            assert!(type_ == gl21::BYTE || type_ == gl21::SHORT || type_ == gl21::FLOAT);
            self.state.pointer_is_fixed_point[1] = false;
            gl21::NormalPointer(type_, stride, pointer)
        }
    }
    unsafe fn TexCoordPointer(
        &mut self,
        size: GLint,
        type_: GLenum,
        stride: GLsizei,
        pointer: *const GLvoid,
    ) {
        assert!(size == 2 || size == 3 || size == 4);
        let mut active_texture: GLenum = 0;
        gl21::GetIntegerv(
            gl21::CLIENT_ACTIVE_TEXTURE,
            &mut active_texture as *mut _ as *mut _,
        );
        if stride < 0 {
            self.state.pending_error.get_or_insert(gl21::INVALID_VALUE);
            return;
        }
        if ![gles11::FIXED, gl21::SHORT, gl21::BYTE, gl21::FLOAT].contains(&type_) {
            self.state.pending_error.get_or_insert(gl21::INVALID_ENUM);
            return;
        }
        self.state.byte_texcoords.remove(&active_texture);
        if type_ == gles11::FIXED {
            self.state.fixed_point_texture_units.insert(active_texture);
            self.state.pointer_is_fixed_point[2] = true;
            gl21::TexCoordPointer(size, gl21::FLOAT, stride, pointer)
        } else {
            self.state.fixed_point_texture_units.remove(&active_texture);
            if self.state.fixed_point_texture_units.is_empty() {
                self.state.pointer_is_fixed_point[2] = false;
            }
            if type_ == gl21::BYTE {
                self.state.byte_texcoords.insert(active_texture);
                gl21::TexCoordPointer(size, gl21::FLOAT, stride, pointer)
            } else {
                gl21::TexCoordPointer(size, type_, stride, pointer)
            }
        }
    }
    unsafe fn VertexPointer(
        &mut self,
        size: GLint,
        type_: GLenum,
        stride: GLsizei,
        pointer: *const GLvoid,
    ) {
        assert!(size == 2 || size == 3 || size == 4);
        if stride < 0 {
            self.state.pending_error.get_or_insert(gl21::INVALID_VALUE);
            return;
        }
        self.state.byte_vertex = type_ == gl21::BYTE;
        if self.state.byte_vertex {
            // Desktop GL lacks GL_BYTE for glVertexPointer. Keep only a
            // placeholder here. The guest draw prepares the real data.
            self.state.pointer_is_fixed_point[3] = false;
            gl21::VertexPointer(size, gl21::FLOAT, stride, pointer);
        } else if type_ == gles11::FIXED {
            // Translation deferred until draw call
            self.state.pointer_is_fixed_point[3] = true;
            gl21::VertexPointer(size, gl21::FLOAT, stride, pointer)
        } else {
            assert!(type_ == gl21::SHORT || type_ == gl21::FLOAT);
            self.state.pointer_is_fixed_point[3] = false;
            gl21::VertexPointer(size, type_, stride, pointer)
        }
    }

    unsafe fn CurrentPaletteMatrixOES(&mut self, slot: GLuint) {
        if (slot as usize) < self.state.palette.matrices.len() {
            self.state.palette.current = slot as usize;
        } else {
            self.state.pending_error.get_or_insert(gl21::INVALID_VALUE);
        }
    }
    unsafe fn LoadPaletteFromModelViewMatrixOES(&mut self) {
        let p = &mut self.state.palette;
        gl21::GetFloatv(gl21::MODELVIEW_MATRIX, p.matrices[p.current].as_mut_ptr());
    }
    unsafe fn MatrixIndexPointerOES(&mut self, size: GLint, kind: GLenum, stride: GLsizei, ptr: *const GLvoid) {
        self.define_input(true, size, kind, stride, ptr);
    }
    unsafe fn WeightPointerOES(&mut self, size: GLint, kind: GLenum, stride: GLsizei, ptr: *const GLvoid) {
        self.define_input(false, size, kind, stride, ptr);
    }
    #[cfg(windows)]
    unsafe fn pilot_mesh(&mut self, mem:&crate::mem::Mem, mode:GLenum, n:i32, ty:GLenum, ptr:usize) {
        if !(1..=16384).contains(&n) || ty!=gl21::UNSIGNED_SHORT { return; }
        let get=|p| {let mut v=0; gl21::GetIntegerv(p,&mut v); v};
        let ib=get(gl21::ELEMENT_ARRAY_BUFFER_BINDING);
        let vb=get(gl21::VERTEX_ARRAY_BUFFER_BINDING);
        let vs=get(gl21::VERTEX_ARRAY_STRIDE);
        let uv=get(gl21::TEXTURE_COORD_ARRAY_STRIDE);
        let col=gl21::IsEnabled(gl21::COLOR_ARRAY);
        let uv_on=gl21::IsEnabled(gl21::TEXTURE_COORD_ARRAY);
        let Some(raw)=points::bytes(Some(mem),gl21::ELEMENT_ARRAY_BUFFER,ib as _,ptr,0,n as usize*2) else {return};
        let ids=raw.chunks_exact(2).map(|v|u16::from_ne_bytes([v[0],v[1]])).collect::<Vec<_>>();
        let distinct=ids.iter().collect::<std::collections::HashSet<_>>().len();
        let pairs=ids.chunks_exact(6).filter(|q|{
            let mut a=[q[0],q[1],q[2]];
            let mut b=[q[3],q[4],q[5]];
            a.sort_unstable(); b.sort_unstable();
            a[0]!=a[1] && a[1]!=a[2] && b[0]!=b[1] && b[1]!=b[2] &&
                a.iter().filter(|v|b.contains(v)).count()==2
        }).count();
        if vb > 0 && vs == 20 && uv == vs && get(gl21::VERTEX_ARRAY_SIZE) == 2
            && get(gl21::VERTEX_ARRAY_TYPE) == gl21::FLOAT as i32
            && get(gl21::TEXTURE_COORD_ARRAY_BUFFER_BINDING) == vb {
            let mut start = std::ptr::null_mut();
            gl21::GetPointerv(gl21::VERTEX_ARRAY_POINTER, &mut start);
            let end = *ids.iter().max().unwrap() as usize + 1;
            if end <= 4096 {
                if let Some(data) = points::bytes(None, gl21::ARRAY_BUFFER, vb as _, start as usize, 0, end * 20) {
                    let samples = data.chunks_exact(20).take(8).map(|v| {
                        let read = |i: usize| f32::from_ne_bytes(v[i..i+4].try_into().unwrap());
                        (read(0), read(4), read(8), read(12), v[19])
                    }).collect::<Vec<_>>();
                    log!("quad28 n={n} vertices={end} samples={samples:?}");
                    if crate::phase1::probe("frameAudit") {
                        let active = get(gl21::ACTIVE_TEXTURE);
                        let client = get(gl21::CLIENT_ACTIVE_TEXTURE);
                        for i in 0..2 {
                            gl21::ActiveTexture(gl21::TEXTURE0 + i);
                            gl21::ClientActiveTexture(gl21::TEXTURE0 + i);
                            let mut p = std::ptr::null_mut();
                            gl21::GetPointerv(gl21::TEXTURE_COORD_ARRAY_POINTER, &mut p);
                            let mut matrix = [0f32; 16];
                            gl21::GetFloatv(gl21::TEXTURE_MATRIX, matrix.as_mut_ptr());
                            let mut color = [0f32; 4];
                            gl21::GetTexEnvfv(gl21::TEXTURE_ENV, gl21::TEXTURE_ENV_COLOR, color.as_mut_ptr());
                            let mut params = [0; 11];
                            for (slot, name) in params.iter_mut().zip([gl21::TEXTURE_ENV_MODE, gl21::COMBINE_RGB, gl21::COMBINE_ALPHA, gl21::SOURCE0_ALPHA, gl21::SOURCE1_ALPHA, gl21::OPERAND0_ALPHA, gl21::OPERAND1_ALPHA, gl21::SOURCE0_RGB, gl21::SOURCE1_RGB, gl21::OPERAND0_RGB, gl21::OPERAND1_RGB]) {
                                gl21::GetTexEnviv(gl21::TEXTURE_ENV, name, slot);
                            }
                            let rgba = data.chunks_exact(20).step_by(4).take(16).map(|v| &v[16..20]).collect::<Vec<_>>();
                            log!("atlas29 n={n} unit={i} enabled={} tex={} uv={p:?} uvOn={} env={params:x?} constant={color:?} rgba={rgba:?}",gl21::IsEnabled(gl21::TEXTURE_2D),get(gl21::TEXTURE_BINDING_2D),gl21::IsEnabled(gl21::TEXTURE_COORD_ARRAY));
                        }
                        gl21::ActiveTexture(active as _);
                        gl21::ClientActiveTexture(client as _);
                    }
                }
            }
        }
        if vb>0 && get(gl21::VERTEX_ARRAY_TYPE)==gl21::FLOAT as i32 && get(gl21::VERTEX_ARRAY_SIZE)==3 && (12..=64).contains(&vs) {
            let mut ptr_v=std::ptr::null_mut();
            gl21::GetPointerv(gl21::VERTEX_ARRAY_POINTER,&mut ptr_v);
            let lo=*ids.iter().min().unwrap() as usize;
            let hi=*ids.iter().max().unwrap() as usize;
            let stride=vs as usize;
            if hi-lo<8192 {
                if let Some(data)=points::bytes(None,gl21::ARRAY_BUFFER,vb as _,ptr_v as usize,lo*stride,(hi-lo)*stride+12) {
                    let mut min=[f32::INFINITY;3];
                    let mut max=[f32::NEG_INFINITY;3];
                    let mut examples=Vec::new();
                    for &id in &ids {
                        let start=(id as usize-lo)*stride;
                        let v:[f32;3]=std::array::from_fn(|j|{
                            let k=start+4*j;
                            f32::from_ne_bytes(data[k..k+4].try_into().unwrap())
                        });
                        for j in 0..3 { min[j]=min[j].min(v[j]); max[j]=max[j].max(v[j]); }
                        if examples.len()<4 { examples.push(v); }
                    }
                    let mut mv=[0f32;16];
                    gl21::GetFloatv(gl21::MODELVIEW_MATRIX,mv.as_mut_ptr());
                    log!("ART_EXTENT n={n} min={min:?} max={max:?} examples={examples:?} mv={mv:?}");
                }
                if uv_on!=0 && get(gl21::TEXTURE_COORD_ARRAY_BUFFER_BINDING)==vb && get(gl21::TEXTURE_COORD_ARRAY_TYPE)==gl21::FLOAT as i32 && uv==vs {
                    let mut uv_ptr=std::ptr::null_mut();
                    gl21::GetPointerv(gl21::TEXTURE_COORD_ARRAY_POINTER,&mut uv_ptr);
                    if let Some(data)=points::bytes(None,gl21::ARRAY_BUFFER,vb as _,uv_ptr as usize,lo*stride,(hi-lo)*stride+8) {
                        let coords=ids.iter().take(12).map(|id|{
                            let i=(*id as usize-lo)*stride;
                            [f32::from_ne_bytes(data[i..i+4].try_into().unwrap()),f32::from_ne_bytes(data[i+4..i+8].try_into().unwrap())]
                        }).collect::<Vec<_>>();
                        log!("ART_UVS n={n} first={coords:?}");
                    }
                }
            }
        }
        log!("ART_MESH n={n} mode={mode} vb={vb} ib={ib} stride={vs} uv={uv}/{uv_on} color={col} distinct={distinct} pairs={pairs} first={:?}",&ids[..ids.len().min(12)]);
    }
    // Only the observed Cordy layout. Read the currently bound VBO without
    // mapping or modifying it. Reject offsets and spans outside the store.
    #[cfg(windows)]
    unsafe fn pilot_positions(&mut self, ids: &[u16]) -> Option<Vec<[f32;3]>> {
        let get = |p| { let mut v = 0; gl21::GetIntegerv(p, &mut v); v };
        let buf = get(gl21::VERTEX_ARRAY_BUFFER_BINDING);
        if buf <= 0 || buf != get(gl21::ARRAY_BUFFER_BINDING)
            || get(gl21::VERTEX_ARRAY_SIZE) != 3 || get(gl21::VERTEX_ARRAY_STRIDE) != 20
            || get(gl21::VERTEX_ARRAY_TYPE) != gl21::FLOAT as i32 || ids.len() > 2048 {
            return None;
        }
        let mut pointer: *mut GLvoid = std::ptr::null_mut();
        gl21::GetPointerv(gl21::VERTEX_ARRAY_POINTER, &mut pointer);
        let lo = *ids.iter().min()? as usize;
        let hi = *ids.iter().max()? as usize;
        if hi-lo > 4095 { return None; }
        let raw = points::bytes(None, gl21::ARRAY_BUFFER, buf as _, pointer as usize,
            lo * 20, (hi-lo)*20 + 12)?;
        Some(ids.iter().map(|&id| {
            let i = (id as usize - lo)*20;
            std::array::from_fn(|k| {
                let start = i+4*k;
                f32::from_le_bytes(raw[start..start+4].try_into().unwrap())
            })
        }).collect())
    }

    unsafe fn palette_draw(&mut self, mem: &crate::mem::Mem, mode: GLenum,
        first: GLint, count: GLsizei, indices: Option<(GLenum, usize)>) -> bool {
        if !self.state.palette.enabled { return false; }
        if self.draw_skin(mem, mode, first, count, indices).is_none() {
            self.state.pending_error.get_or_insert(gl21::INVALID_OPERATION);
        }
        true
    }

    unsafe fn byte_vertex_draw(&mut self, mem: &crate::mem::Mem, mode: GLenum,
        first: GLint, count: GLsizei, indices: Option<(GLenum, usize)>) -> bool {
        if self.state.byte_texcoords.is_empty() && !self.state.byte_vertex {
            return false;
        }
        if gl21::IsEnabled(gl21::VERTEX_ARRAY) == gl21::FALSE {
            return false;
        }
        if self.draw_byte_vertices(mem, mode, first, count, indices).is_none() {
            self.state.pending_error.get_or_insert(gl21::INVALID_OPERATION);
        }
        true
    }

    unsafe fn point_array_draw(&mut self, mem:&crate::mem::Mem, first:GLint, count:GLsizei,
        indices:Option<(GLenum,usize)>) -> bool {
        if !self.state.point_sizes.enabled { return false; }
        self.draw_points(Some(mem), first, count, indices);
        true
    }

    // Drawing
    unsafe fn DrawArrays(&mut self, mode: GLenum, first: GLint, count: GLsizei) {
        #[cfg(windows)]
        if crate::phase1::art28() { trace_material_units(count); }
        if mode == gl21::POINTS && self.state.point_sizes.enabled { return self.draw_points(None, first, count, None); }
        assert!([
            gl21::POINTS,
            gl21::LINE_STRIP,
            gl21::LINE_LOOP,
            gl21::LINES,
            gl21::TRIANGLE_STRIP,
            gl21::TRIANGLE_FAN,
            gl21::TRIANGLES
        ]
        .contains(&mode));

        let fixed_point_arrays_state_backup = self.translate_fixed_point_arrays(first, count);

        gl21::DrawArrays(mode, first, count);

        self.restore_fixed_point_arrays(fixed_point_arrays_state_backup);
    }
    unsafe fn DrawElements(
        &mut self,
        mode: GLenum,
        count: GLsizei,
        type_: GLenum,
        indices: *const GLvoid,
    ) {
        if mode == gl21::POINTS && self.state.point_sizes.enabled { return self.draw_points(None, 0, count, Some((type_,indices as usize))); }
        assert!([
            gl21::POINTS,
            gl21::LINE_STRIP,
            gl21::LINE_LOOP,
            gl21::LINES,
            gl21::TRIANGLE_STRIP,
            gl21::TRIANGLE_FAN,
            gl21::TRIANGLES
        ]
        .contains(&mode));
        assert!(type_ == gl21::UNSIGNED_BYTE || type_ == gl21::UNSIGNED_SHORT);

        let fixed_point_arrays_state_backup = if self
            .state
            .pointer_is_fixed_point
            .iter()
            .any(|&is_fixed| is_fixed)
        {
            // Scan the index buffer to find the range of data that may need
            // fixed-point translation.
            // TODO: Would it be more efficient to turn this into a
            // non-indexed draw-call instead?

            let mut index_buffer_binding = 0;
            gl21::GetIntegerv(
                gl21::ELEMENT_ARRAY_BUFFER_BINDING,
                &mut index_buffer_binding,
            );
            let indices = if index_buffer_binding != 0 {
                let mapped_buffer = gl21::MapBuffer(gl21::ELEMENT_ARRAY_BUFFER, gl21::READ_ONLY);
                assert!(!mapped_buffer.is_null());
                // in this case the indices is actually an offest!
                mapped_buffer.add(indices as usize)
            } else {
                indices
            };

            let mut first = usize::MAX;
            let mut last = usize::MIN;
            assert!(count >= 0);
            match type_ {
                gl21::UNSIGNED_BYTE => {
                    let indices_ptr: *const GLubyte = indices.cast();
                    for i in 0..(count as usize) {
                        let index = indices_ptr.add(i).read_unaligned();
                        first = first.min(index as usize);
                        last = last.max(index as usize);
                    }
                }
                gl21::UNSIGNED_SHORT => {
                    let indices_ptr: *const GLushort = indices.cast();
                    for i in 0..(count as usize) {
                        let index = indices_ptr.add(i).read_unaligned();
                        first = first.min(index as usize);
                        last = last.max(index as usize);
                    }
                }
                _ => unreachable!(),
            }

            let (first, count) = if first == usize::MAX && last == usize::MIN {
                assert!(count == 0);
                (0, 0)
            } else {
                (
                    first.try_into().unwrap(),
                    (last + 1 - first).try_into().unwrap(),
                )
            };

            if index_buffer_binding != 0 {
                gl21::UnmapBuffer(gl21::ELEMENT_ARRAY_BUFFER);
            }

            Some(self.translate_fixed_point_arrays(first, count))
        } else {
            None
        };

        #[cfg(windows)]
        if crate::phase1::art28() { trace_material_units(count); }
        #[cfg(windows)]
        let adapted = (crate::phase1::art28() && self.begin_rim_glass())
            || (crate::phase1::art28() && self.begin_channel_mask());
        gl21::DrawElements(mode, count, type_, indices);
        #[cfg(windows)]
        if adapted {gl21::UseProgram(0);}

        if let Some(fixed_point_arrays_state_backup) = fixed_point_arrays_state_backup {
            self.restore_fixed_point_arrays(fixed_point_arrays_state_backup);
        }
    }

    // Clearing
    unsafe fn Clear(&mut self, mask: GLbitfield) {
        assert!(
            mask & !(gl21::COLOR_BUFFER_BIT | gl21::DEPTH_BUFFER_BIT | gl21::STENCIL_BUFFER_BIT)
                == 0
        );
        gl21::Clear(mask)
    }
    unsafe fn ClearColor(
        &mut self,
        red: GLclampf,
        green: GLclampf,
        blue: GLclampf,
        alpha: GLclampf,
    ) {
        gl21::ClearColor(red, green, blue, alpha)
    }
    unsafe fn ClearColorx(
        &mut self,
        red: GLclampx,
        green: GLclampx,
        blue: GLclampx,
        alpha: GLclampx,
    ) {
        gl21::ClearColor(
            fixed_to_float(red),
            fixed_to_float(green),
            fixed_to_float(blue),
            fixed_to_float(alpha),
        )
    }
    unsafe fn ClearDepthf(&mut self, depth: GLclampf) {
        gl21::ClearDepth(depth.into())
    }
    unsafe fn ClearDepthx(&mut self, depth: GLclampx) {
        self.ClearDepthf(fixed_to_float(depth))
    }
    unsafe fn ClearStencil(&mut self, s: GLint) {
        gl21::ClearStencil(s)
    }

    // Textures
    unsafe fn PixelStorei(&mut self, pname: GLenum, param: GLint) {
        assert!(pname == gl21::PACK_ALIGNMENT || pname == gl21::UNPACK_ALIGNMENT);
        assert!(param == 1 || param == 2 || param == 4 || param == 8);
        gl21::PixelStorei(pname, param)
    }
    unsafe fn ReadPixels(
        &mut self,
        x: GLint,
        y: GLint,
        width: GLsizei,
        height: GLsizei,
        format: GLenum,
        type_: GLenum,
        pixels: *mut GLvoid,
    ) {
        gl21::ReadPixels(x, y, width, height, format, type_, pixels)
    }
    unsafe fn GenTextures(&mut self, n: GLsizei, textures: *mut GLuint) {
        gl21::GenTextures(n, textures)
    }
    unsafe fn DeleteTextures(&mut self, n: GLsizei, textures: *const GLuint) {
        gl21::DeleteTextures(n, textures)
    }
    unsafe fn ActiveTexture(&mut self, texture: GLenum) {
        gl21::ActiveTexture(texture)
    }
    unsafe fn IsTexture(&mut self, texture: GLuint) -> GLboolean {
        gl21::IsTexture(texture)
    }
    unsafe fn BindTexture(&mut self, target: GLenum, texture: GLuint) {
        if !matches!(target, gl21::TEXTURE_2D | gl21::TEXTURE_CUBE_MAP) {
            log!(
                "Tolerating unhandled texture target 0x{:x} in glBindTexture",
                target
            );
            return;
        }
        #[cfg(windows)]
        if crate::phase1::art28() {
            thread_local! {
                static BINDS: std::cell::RefCell<std::collections::HashMap<(i32,u32),u32>> = Default::default();
            }
            let mut unit=0;
            gl21::GetIntegerv(gl21::ACTIVE_TEXTURE,&mut unit);
            let u=unit-gl21::TEXTURE0 as i32;
            BINDS.with(|b| {
                let mut b=b.borrow_mut();
                if b.len()<2048 {
                    let n=b.entry((u,texture)).or_default();
                    *n=n.saturating_add(1);
                    if n.is_power_of_two() {log!("ART_BIND u={u} tex={texture} times={n}");}
                }
            });
        }
        gl21::BindTexture(target, texture)
    }
    unsafe fn TexParameteri(&mut self, target: GLenum, pname: GLenum, param: GLint) {
        assert!(matches!(target, gl21::TEXTURE_2D | gl21::TEXTURE_CUBE_MAP));
        if UNSUPPORTED_TEX_PARAMS.contains(pname) {
            log_dbg!(
                "Tolerating TexParameteri({:#x}, {:#x}) of parameter",
                target,
                pname
            );
        } else {
            TEX_PARAMS.assert_known_param(pname);
        }
        gl21::TexParameteri(target, pname, param);
    }
    unsafe fn TexParameterf(&mut self, target: GLenum, pname: GLenum, param: GLfloat) {
        assert!(matches!(target, gl21::TEXTURE_2D | gl21::TEXTURE_CUBE_MAP));
        TEX_PARAMS.assert_known_param(pname);
        gl21::TexParameterf(target, pname, param);
    }
    unsafe fn TexParameterx(&mut self, target: GLenum, pname: GLenum, param: GLfixed) {
        assert!(matches!(target, gl21::TEXTURE_2D | gl21::TEXTURE_CUBE_MAP));
        TEX_PARAMS.setx(
            |param| gl21::TexParameterf(target, pname, param),
            |param| gl21::TexParameteri(target, pname, param),
            pname,
            param,
        )
    }
    unsafe fn TexParameteriv(&mut self, target: GLenum, pname: GLenum, params: *const GLint) {
        assert!(matches!(target, gl21::TEXTURE_2D | gl21::TEXTURE_CUBE_MAP));
        TEX_PARAMS.assert_known_param(pname);
        gl21::TexParameteriv(target, pname, params);
    }
    unsafe fn TexParameterfv(&mut self, target: GLenum, pname: GLenum, params: *const GLfloat) {
        assert!(matches!(target, gl21::TEXTURE_2D | gl21::TEXTURE_CUBE_MAP));
        TEX_PARAMS.assert_known_param(pname);
        gl21::TexParameterfv(target, pname, params);
    }
    unsafe fn TexParameterxv(&mut self, target: GLenum, pname: GLenum, params: *const GLfixed) {
        assert!(matches!(target, gl21::TEXTURE_2D | gl21::TEXTURE_CUBE_MAP));
        TEX_PARAMS.setxv(
            |params| gl21::TexParameterfv(target, pname, params),
            |params| gl21::TexParameteriv(target, pname, params),
            pname,
            params,
        )
    }
    unsafe fn GetTexParameteriv(&mut self, target: GLenum, pname: GLenum, params: *mut GLint) {
        assert!(matches!(target, gl21::TEXTURE_2D | gl21::TEXTURE_CUBE_MAP));
        TEX_PARAMS.assert_known_param(pname);
        gl21::GetTexParameteriv(target, pname, params);
    }
    unsafe fn TexImage2D(
        &mut self,
        target: GLenum,
        level: GLint,
        internalformat: GLint,
        width: GLsizei,
        height: GLsizei,
        border: GLint,
        format: GLenum,
        type_: GLenum,
        pixels: *const GLvoid,
    ) {
        assert!(matches!(target, gl21::TEXTURE_2D | gl21::TEXTURE_CUBE_MAP_POSITIVE_X..=gl21::TEXTURE_CUBE_MAP_NEGATIVE_Z));
        assert!(level >= 0);
        // Desktop GL accepts BGRA input but requires RGBA storage, like
        // the iOS native path. Keep input byte order intact.
        let internalformat = if format == gl21::BGRA && internalformat as GLenum == gl21::BGRA {
            gl21::RGBA as GLint
        } else {
            internalformat
        };
        assert!(
            internalformat as GLenum == gl21::ALPHA
                || internalformat as GLenum == gl21::RGB
                || internalformat as GLenum == gl21::RGBA
                || internalformat as GLenum == gl21::LUMINANCE
                || internalformat as GLenum == gl21::LUMINANCE_ALPHA
        );
        assert!(border == 0);
        assert!(
            format == gl21::ALPHA
                || format == gl21::RGB
                || format == gl21::RGBA
                || format == gl21::LUMINANCE
                || format == gl21::LUMINANCE_ALPHA
                || format == gl21::BGRA
        );
        assert!(
            type_ == gl21::UNSIGNED_BYTE
                || type_ == gl21::UNSIGNED_SHORT_5_6_5
                || type_ == gl21::UNSIGNED_SHORT_4_4_4_4
                || type_ == gl21::UNSIGNED_SHORT_5_5_5_1
        );
        gl21::TexImage2D(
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
    }
    unsafe fn TexSubImage2D(
        &mut self,
        target: GLenum,
        level: GLint,
        xoffset: GLint,
        yoffset: GLint,
        width: GLsizei,
        height: GLsizei,
        format: GLenum,
        type_: GLenum,
        pixels: *const GLvoid,
    ) {
        assert!(matches!(target, gl21::TEXTURE_2D | gl21::TEXTURE_CUBE_MAP_POSITIVE_X..=gl21::TEXTURE_CUBE_MAP_NEGATIVE_Z));
        assert!(level >= 0);
        assert!(
            format == gl21::ALPHA
                || format == gl21::RGB
                || format == gl21::RGBA
                || format == gl21::LUMINANCE
                || format == gl21::LUMINANCE_ALPHA
                || format == gl21::BGRA
        );
        assert!(
            type_ == gl21::UNSIGNED_BYTE
                || type_ == gl21::UNSIGNED_SHORT_5_6_5
                || type_ == gl21::UNSIGNED_SHORT_4_4_4_4
                || type_ == gl21::UNSIGNED_SHORT_5_5_5_1
        );
        gl21::TexSubImage2D(
            target, level, xoffset, yoffset, width, height, format, type_, pixels,
        )
    }
    unsafe fn CompressedTexImage2D(
        &mut self,
        target: GLenum,
        level: GLint,
        internalformat: GLenum,
        width: GLsizei,
        height: GLsizei,
        border: GLint,
        image_size: GLsizei,
        data: *const GLvoid,
    ) {
        let data = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), image_size as usize) };
        // IMG_texture_compression_pvrtc (only on Imagination/Apple GPUs)
        // TODO: It would be more efficient to use hardware decoding where
        // available (I just don't have a suitable device to try this on)
        if try_decode_pvrtc(
            self,
            target,
            level,
            internalformat,
            width,
            height,
            border,
            data,
        ) {
            log_dbg!("Decoded PVRTC");
        // OES_compressed_paletted_texture is only in OpenGL ES, so we'll need
        // to decompress those formats.
        } else if let Some(PalettedTextureFormat {
            index_is_nibble,
            palette_entry_format,
            palette_entry_type,
        }) = PalettedTextureFormat::get_info(internalformat)
        {
            // This should be invalid use? (TODO)
            assert!(border == 0);

            let palette_entry_size = match palette_entry_type {
                gl21::UNSIGNED_BYTE => match palette_entry_format {
                    gl21::RGB => 3,
                    gl21::RGBA => 4,
                    _ => unreachable!(),
                },
                gl21::UNSIGNED_SHORT_5_6_5
                | gl21::UNSIGNED_SHORT_4_4_4_4
                | gl21::UNSIGNED_SHORT_5_5_5_1 => 2,
                _ => unreachable!(),
            };
            let palette_entry_count = match index_is_nibble {
                true => 16,
                false => 256,
            };
            let palette_size = palette_entry_size * palette_entry_count;

            let index_count = width as usize * height as usize;
            let (index_word_size, index_word_count) = match index_is_nibble {
                true => (1, index_count.div_ceil(2)),
                false => (4, index_count.div_ceil(4)),
            };
            let indices_size = index_word_size * index_word_count;

            // TODO: support multiple miplevels in one image
            assert!(level == 0);
            assert_eq!(data.len(), palette_size + indices_size);
            let (palette, indices) = data.split_at(palette_size);

            let mut decoded = Vec::<u8>::with_capacity(palette_entry_size * index_count);
            for i in 0..index_count {
                let index = if index_is_nibble {
                    (indices[i / 2] >> ((1 - (i % 2)) * 4)) & 0xf
                } else {
                    indices[i]
                } as usize;
                let palette_entry = &palette[index * palette_entry_size..][..palette_entry_size];
                decoded.extend_from_slice(palette_entry);
            }
            assert!(decoded.len() == palette_entry_size * index_count);

            log_dbg!("Decoded paletted texture");
            gl21::TexImage2D(
                target,
                level,
                palette_entry_format as _,
                width,
                height,
                border,
                palette_entry_format,
                palette_entry_type,
                decoded.as_ptr() as *const _,
            )
        } else {
            unimplemented!("CompressedTexImage2D internalformat: {:#x}", internalformat);
        }
    }
    unsafe fn CopyTexImage2D(
        &mut self,
        target: GLenum,
        level: GLint,
        internalformat: GLenum,
        x: GLint,
        y: GLint,
        width: GLsizei,
        height: GLsizei,
        border: GLint,
    ) {
        assert!(matches!(target, gl21::TEXTURE_2D | gl21::TEXTURE_CUBE_MAP_POSITIVE_X..=gl21::TEXTURE_CUBE_MAP_NEGATIVE_Z));
        assert!(level >= 0);
        assert!(
            internalformat as GLenum == gl21::ALPHA
                || internalformat as GLenum == gl21::RGB
                || internalformat as GLenum == gl21::RGBA
                || internalformat as GLenum == gl21::LUMINANCE
                || internalformat as GLenum == gl21::LUMINANCE_ALPHA
        );
        assert!(border == 0);
        gl21::CopyTexImage2D(target, level, internalformat, x, y, width, height, border)
    }
    unsafe fn CopyTexSubImage2D(
        &mut self,
        target: GLenum,
        level: GLint,
        xoffset: GLint,
        yoffset: GLint,
        x: GLint,
        y: GLint,
        width: GLsizei,
        height: GLsizei,
    ) {
        assert!(matches!(target, gl21::TEXTURE_2D | gl21::TEXTURE_CUBE_MAP_POSITIVE_X..=gl21::TEXTURE_CUBE_MAP_NEGATIVE_Z));
        assert!(level >= 0);
        gl21::CopyTexSubImage2D(target, level, xoffset, yoffset, x, y, width, height)
    }
    unsafe fn TexEnvf(&mut self, target: GLenum, pname: GLenum, param: GLfloat) {
        match target {
            gl21::TEXTURE_ENV => {
                TEX_ENV_PARAMS.assert_component_count(pname, 1);
                gl21::TexEnvf(target, pname, param)
            }
            gl21::TEXTURE_FILTER_CONTROL_EXT => {
                assert!(pname == gl21::TEXTURE_LOD_BIAS_EXT);
                gl21::TexEnvf(target, pname, param)
            }
            gl21::POINT_SPRITE => {
                assert!(pname == gl21::COORD_REPLACE);
                gl21::TexEnvf(target, pname, param)
            }
            gl21::TEXTURE_2D => {
                // This is not a valid TexEnvf target, but we're tolerating it
                // for a Driver case.
                assert_eq!(pname, gl21::TEXTURE_ENV_MODE);
                log_dbg!(
                    "Tolerating glTexEnvf(GL_TEXTURE_2D, TEXTURE_ENV_MODE, {})",
                    param
                );
                gl21::TexEnvf(target, pname, param)
            }
            _ => unimplemented!("TexEnvf target {}", target.to_string()),
        }
    }
    unsafe fn TexEnvx(&mut self, target: GLenum, pname: GLenum, param: GLfixed) {
        match target {
            gl21::TEXTURE_ENV => TEX_ENV_PARAMS.setx(
                |param| gl21::TexEnvf(target, pname, param),
                |param| gl21::TexEnvi(target, pname, param),
                pname,
                param,
            ),
            gl21::TEXTURE_FILTER_CONTROL_EXT => {
                assert!(pname == gl21::TEXTURE_LOD_BIAS_EXT);
                gl21::TexEnvf(target, pname, fixed_to_float(param))
            }
            gl21::POINT_SPRITE => {
                assert!(pname == gl21::COORD_REPLACE);
                gl21::TexEnvf(target, pname, fixed_to_float(param))
            }
            _ => unimplemented!(),
        }
    }
    unsafe fn TexEnvi(&mut self, target: GLenum, pname: GLenum, param: GLint) {
        match target {
            gl21::TEXTURE_ENV => {
                TEX_ENV_PARAMS.assert_component_count(pname, 1);
                gl21::TexEnvi(target, pname, param)
            }
            gl21::TEXTURE_FILTER_CONTROL_EXT => {
                assert!(pname == gl21::TEXTURE_LOD_BIAS_EXT);
                gl21::TexEnvi(target, pname, param)
            }
            gl21::POINT_SPRITE => {
                assert!(pname == gl21::COORD_REPLACE);
                gl21::TexEnvi(target, pname, param)
            }
            gl21::TEXTURE_2D => {
                // This is not a valid TexEnvi target, but we're tolerating it
                // for a Rayman 2 case.
                assert!(pname == gl21::TEXTURE_ENV_MODE);
                log_dbg!(
                    "Tolerating glTexEnvi(GL_TEXTURE_2D, TEXTURE_ENV_MODE, {})",
                    param
                );
                gl21::TexEnvi(target, pname, param)
            }
            _ => unimplemented!("target 0x{:X}, pname 0x{:X}", target, pname),
        }
    }
    unsafe fn TexEnvfv(&mut self, target: GLenum, pname: GLenum, params: *const GLfloat) {
        #[cfg(windows)]
        if target==gl21::TEXTURE_ENV && pname==gl21::TEXTURE_ENV_COLOR && crate::phase1::art28() {
            // Signed UV offsets would otherwise be clamped by fixed function GL.
            let mut active=0;
            gl21::GetIntegerv(gl21::ACTIVE_TEXTURE,&mut active);
            if active==gl21::TEXTURE1 as i32 {self.state.raw_env1=[*params,*params.add(1)];}
        }
        if target == gles11::TEXTURE_FILTER_CONTROL_EXT {
            assert!(pname == gl21::TEXTURE_LOD_BIAS_EXT);
            unsafe {
                if !CStr::from_ptr(gl21::GetString(gl21::EXTENSIONS) as _)
                    .to_str()
                    .unwrap()
                    .contains("EXT_texture_lod_bias")
                {
                    log_dbg!("GL_EXT_texture_lod_bias is unsupported, skipping TexEnvfv({:#x}, {:#x}, ...) call", target, pname);
                    return;
                }
            };
        }
        match target {
            gl21::TEXTURE_ENV => {
                TEX_ENV_PARAMS.assert_known_param(pname);
                gl21::TexEnvfv(target, pname, params)
            }
            gl21::TEXTURE_FILTER_CONTROL_EXT => {
                assert!(pname == gl21::TEXTURE_LOD_BIAS_EXT);
                gl21::TexEnvfv(target, pname, params)
            }
            gl21::POINT_SPRITE => {
                assert!(pname == gl21::COORD_REPLACE);
                gl21::TexEnvfv(target, pname, params)
            }
            _ => unimplemented!(),
        }
    }
    unsafe fn TexEnvxv(&mut self, target: GLenum, pname: GLenum, params: *const GLfixed) {
        match target {
            gl21::TEXTURE_ENV => TEX_ENV_PARAMS.setxv(
                |params| gl21::TexEnvfv(target, pname, params),
                |params| gl21::TexEnviv(target, pname, params),
                pname,
                params,
            ),
            gl21::TEXTURE_FILTER_CONTROL_EXT => {
                assert!(pname == gl21::TEXTURE_LOD_BIAS_EXT);
                let param = fixed_to_float(params.read());
                gl21::TexEnvfv(target, pname, &param)
            }
            gl21::POINT_SPRITE => {
                assert!(pname == gl21::COORD_REPLACE);
                let param = fixed_to_float(params.read());
                gl21::TexEnvfv(target, pname, &param)
            }
            _ => unimplemented!(),
        }
    }
    unsafe fn TexEnviv(&mut self, target: GLenum, pname: GLenum, params: *const GLint) {
        match target {
            gl21::TEXTURE_ENV => {
                TEX_ENV_PARAMS.assert_known_param(pname);
                gl21::TexEnviv(target, pname, params)
            }
            gl21::TEXTURE_FILTER_CONTROL_EXT => {
                assert!(pname == gl21::TEXTURE_LOD_BIAS_EXT);
                gl21::TexEnviv(target, pname, params)
            }
            gl21::POINT_SPRITE => {
                assert!(pname == gl21::COORD_REPLACE);
                gl21::TexEnviv(target, pname, params)
            }
            _ => unimplemented!(),
        }
    }

    unsafe fn MultiTexCoord4f(
        &mut self,
        target: GLenum,
        s: GLfloat,
        t: GLfloat,
        r: GLfloat,
        q: GLfloat,
    ) {
        gl21::MultiTexCoord4f(target, s, t, r, q)
    }
    unsafe fn MultiTexCoord4x(
        &mut self,
        target: GLenum,
        s: GLfixed,
        t: GLfixed,
        r: GLfixed,
        q: GLfixed,
    ) {
        gl21::MultiTexCoord4f(
            target,
            fixed_to_float(s),
            fixed_to_float(t),
            fixed_to_float(r),
            fixed_to_float(q),
        )
    }

    // Matrix stack operations
    unsafe fn MatrixMode(&mut self, mode: GLenum) {
        self.state.palette.editing = mode == 0x8840;
        if self.state.palette.editing { return; }
        if mode == gl21::MODELVIEW_MATRIX {
            log_dbg!("Tolerating glMatrixMode({:#x}) of unsupported mode", mode);
        } else {
            assert!(mode == gl21::MODELVIEW || mode == gl21::PROJECTION || mode == gl21::TEXTURE);
        }
        gl21::MatrixMode(mode);
    }
    unsafe fn LoadIdentity(&mut self) {
        self.state.palette.modify(|| gl21::LoadIdentity());
    }
    unsafe fn LoadMatrixf(&mut self, m: *const GLfloat) {
        self.state.palette.modify(|| gl21::LoadMatrixf(m));
    }
    unsafe fn LoadMatrixx(&mut self, m: *const GLfixed) {
        let matrix = matrix_fixed_to_float(m);
        self.state.palette.modify(|| gl21::LoadMatrixf(matrix.as_ptr()));
    }
    unsafe fn MultMatrixf(&mut self, m: *const GLfloat) {
        self.state.palette.modify(|| gl21::MultMatrixf(m));
    }
    unsafe fn MultMatrixx(&mut self, m: *const GLfixed) {
        let matrix = matrix_fixed_to_float(m);
        self.state.palette.modify(|| gl21::MultMatrixf(matrix.as_ptr()));
    }
    unsafe fn PushMatrix(&mut self) {
        if self.state.palette.editing { self.state.pending_error.get_or_insert(gl21::INVALID_OPERATION); return; }
        gl21::PushMatrix();
    }
    unsafe fn PopMatrix(&mut self) {
        if self.state.palette.editing { self.state.pending_error.get_or_insert(gl21::INVALID_OPERATION); return; }
        gl21::PopMatrix();
    }
    unsafe fn Orthof(
        &mut self,
        left: GLfloat,
        right: GLfloat,
        bottom: GLfloat,
        top: GLfloat,
        near: GLfloat,
        far: GLfloat,
    ) {
        self.state.palette.modify(|| gl21::Ortho(
            left.into(),
            right.into(),
            bottom.into(),
            top.into(),
            near.into(),
            far.into(),
        ));
    }
    unsafe fn Orthox(
        &mut self,
        left: GLfixed,
        right: GLfixed,
        bottom: GLfixed,
        top: GLfixed,
        near: GLfixed,
        far: GLfixed,
    ) {
        self.state.palette.modify(|| gl21::Ortho(
            fixed_to_float(left).into(),
            fixed_to_float(right).into(),
            fixed_to_float(bottom).into(),
            fixed_to_float(top).into(),
            fixed_to_float(near).into(),
            fixed_to_float(far).into(),
        ));
    }
    unsafe fn Frustumf(
        &mut self,
        left: GLfloat,
        right: GLfloat,
        bottom: GLfloat,
        top: GLfloat,
        near: GLfloat,
        far: GLfloat,
    ) {
        self.state.palette.modify(|| gl21::Frustum(
            left.into(),
            right.into(),
            bottom.into(),
            top.into(),
            near.into(),
            far.into(),
        ));
    }
    unsafe fn Frustumx(
        &mut self,
        left: GLfixed,
        right: GLfixed,
        bottom: GLfixed,
        top: GLfixed,
        near: GLfixed,
        far: GLfixed,
    ) {
        self.state.palette.modify(|| gl21::Frustum(
            fixed_to_float(left).into(),
            fixed_to_float(right).into(),
            fixed_to_float(bottom).into(),
            fixed_to_float(top).into(),
            fixed_to_float(near).into(),
            fixed_to_float(far).into(),
        ));
    }
    unsafe fn Rotatef(&mut self, angle: GLfloat, x: GLfloat, y: GLfloat, z: GLfloat) {
        self.state.palette.modify(|| gl21::Rotatef(angle, x, y, z));
    }
    unsafe fn Rotatex(&mut self, angle: GLfixed, x: GLfixed, y: GLfixed, z: GLfixed) {
        self.state.palette.modify(|| gl21::Rotatef(
            fixed_to_float(angle),
            fixed_to_float(x),
            fixed_to_float(y),
            fixed_to_float(z),
        ));
    }
    unsafe fn Scalef(&mut self, x: GLfloat, y: GLfloat, z: GLfloat) {
        self.state.palette.modify(|| gl21::Scalef(x, y, z));
    }
    unsafe fn Scalex(&mut self, x: GLfixed, y: GLfixed, z: GLfixed) {
        self.state.palette.modify(|| gl21::Scalef(fixed_to_float(x), fixed_to_float(y), fixed_to_float(z)));
    }
    unsafe fn Translatef(&mut self, x: GLfloat, y: GLfloat, z: GLfloat) {
        self.state.palette.modify(|| gl21::Translatef(x, y, z));
    }
    unsafe fn Translatex(&mut self, x: GLfixed, y: GLfixed, z: GLfixed) {
        self.state.palette.modify(|| gl21::Translatef(fixed_to_float(x), fixed_to_float(y), fixed_to_float(z)));
    }

    // OES_vertex_array_object -> APPLE_vertex_array_object
    unsafe fn BindVertexArrayOES(&mut self, array: GLuint) {
        #[cfg(windows)]
        assert!(gl21::BindVertexArrayAPPLE::is_loaded(), "Windows GL entry unavailable: glBindVertexArrayAPPLE");
        let old = points::active_array();
        gl21::BindVertexArrayAPPLE(array);
        self.switch_point_array(old);
    }
    unsafe fn DeleteVertexArraysOES(&mut self, n: GLsizei, arrays: *const GLuint) {
        #[cfg(windows)]
        assert!(gl21::DeleteVertexArraysAPPLE::is_loaded(), "Windows GL entry unavailable: glDeleteVertexArraysAPPLE");
        let old = points::active_array();
        gl21::DeleteVertexArraysAPPLE(n, arrays);
        self.switch_point_array(old);
        for i in 0..n {
            let name = *arrays.add(i as usize);
            if name != 0 {
                self.state.inactive_byte.remove(&name);
                self.state.inactive_sizes.remove(&name);
                self.state.palette.inactive.remove(&name);
            }
        }
    }
    unsafe fn GenVertexArraysOES(&mut self, n: GLsizei, arrays: *mut GLuint) {
        #[cfg(windows)]
        assert!(gl21::GenVertexArraysAPPLE::is_loaded(), "Windows GL entry unavailable: glGenVertexArraysAPPLE");
        gl21::GenVertexArraysAPPLE(n, arrays)
    }
    unsafe fn IsVertexArrayOES(&mut self, array: GLuint) -> GLboolean {
        #[cfg(windows)]
        assert!(gl21::IsVertexArrayAPPLE::is_loaded(), "Windows GL entry unavailable: glIsVertexArrayAPPLE");
        gl21::IsVertexArrayAPPLE(array)
    }

    // OES_framebuffer_object -> EXT_framebuffer_object
    unsafe fn GenFramebuffersOES(&mut self, n: GLsizei, framebuffers: *mut GLuint) {
        gl21::GenFramebuffersEXT(n, framebuffers)
    }
    unsafe fn GenRenderbuffersOES(&mut self, n: GLsizei, renderbuffers: *mut GLuint) {
        gl21::GenRenderbuffersEXT(n, renderbuffers)
    }
    unsafe fn IsFramebufferOES(&mut self, renderbuffer: GLuint) -> GLboolean {
        gl21::IsFramebufferEXT(renderbuffer)
    }
    unsafe fn IsRenderbufferOES(&mut self, renderbuffer: GLuint) -> GLboolean {
        gl21::IsRenderbufferEXT(renderbuffer)
    }
    unsafe fn BindFramebufferOES(&mut self, target: GLenum, framebuffer: GLuint) {
        gl21::BindFramebufferEXT(target, framebuffer)
    }
    unsafe fn BindRenderbufferOES(&mut self, target: GLenum, renderbuffer: GLuint) {
        gl21::BindRenderbufferEXT(target, renderbuffer)
    }
    unsafe fn RenderbufferStorageOES(
        &mut self,
        target: GLenum,
        internalformat: GLenum,
        width: GLsizei,
        height: GLsizei,
    ) {
        #[cfg(windows)]
        let internalformat = desktop_storage_format(internalformat);
        gl21::RenderbufferStorageEXT(target, internalformat, width, height)
    }
    unsafe fn FramebufferRenderbufferOES(
        &mut self,
        target: GLenum,
        attachment: GLenum,
        renderbuffertarget: GLenum,
        renderbuffer: GLuint,
    ) {
        gl21::FramebufferRenderbufferEXT(target, attachment, renderbuffertarget, renderbuffer)
    }
    unsafe fn FramebufferTexture2DOES(
        &mut self,
        target: GLenum,
        attachment: GLenum,
        textarget: GLenum,
        texture: GLuint,
        level: i32,
    ) {
        gl21::FramebufferTexture2DEXT(target, attachment, textarget, texture, level)
    }
    unsafe fn GetFramebufferAttachmentParameterivOES(
        &mut self,
        target: GLenum,
        attachment: GLenum,
        pname: GLenum,
        params: *mut GLint,
    ) {
        gl21::GetFramebufferAttachmentParameterivEXT(target, attachment, pname, params)
    }
    unsafe fn GetRenderbufferParameterivOES(
        &mut self,
        target: GLenum,
        pname: GLenum,
        params: *mut GLint,
    ) {
        gl21::GetRenderbufferParameterivEXT(target, pname, params)
    }
    unsafe fn CheckFramebufferStatusOES(&mut self, target: GLenum) -> GLenum {
        gl21::CheckFramebufferStatusEXT(target)
    }
    unsafe fn DeleteFramebuffersOES(&mut self, n: GLsizei, framebuffers: *const GLuint) {
        gl21::DeleteFramebuffersEXT(n, framebuffers)
    }
    unsafe fn DeleteRenderbuffersOES(&mut self, n: GLsizei, renderbuffers: *const GLuint) {
        gl21::DeleteRenderbuffersEXT(n, renderbuffers)
    }
    unsafe fn GenerateMipmapOES(&mut self, target: GLenum) {
        gl21::GenerateMipmapEXT(target)
    }
    unsafe fn GetBufferParameteriv(&mut self, target: GLenum, pname: GLenum, params: *mut GLint) {
        gl21::GetBufferParameteriv(target, pname, params)
    }
    unsafe fn CurrentMapPointer(&mut self, target: GLenum) -> *mut GLvoid {
        let mut ptr = std::ptr::null_mut();
        gl21::GetBufferPointerv(target, 0x88bd, &mut ptr);
        ptr
    }
    unsafe fn MapBufferOES(&mut self, target: GLenum, access: GLenum) -> *mut GLvoid {
        gl21::MapBuffer(target, access)
    }
    unsafe fn UnmapBufferOES(&mut self, target: GLenum) -> GLboolean {
        gl21::UnmapBuffer(target)
    }
}
