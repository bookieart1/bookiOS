/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! EAGL.

use crate::dyld::{export_c_func, ConstantExports, FunctionExports, HostConstant};
use crate::frameworks::core_animation::ca_eagl_layer::{
    find_fullscreen_eagl_layer, get_pixels_vec_for_presenting, present_pixels,
};
use crate::frameworks::core_graphics::{CGRect, CGSize};
use crate::frameworks::foundation::ns_string::get_static_str;
use crate::frameworks::foundation::NSUInteger;
use crate::gles::gles11_raw as gles11; // constants only
use crate::gles::gles11_raw::types::*;
use crate::gles::present::{present_frame, FpsCounter, TextureCoordinates};
use crate::gles::util::to_pot_texture_dim;
use crate::gles::{create_gles1_ctx, gles1_on_gl2, GLESContext, GLES};
use crate::mem::MutPtr;
use crate::objc::{id, msg, nil, objc_classes, release, retain, ClassExports, HostObject};
use crate::options::Options;
use crate::Environment;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

// These are used by the EAGLDrawable protocol implemented by CAEAGLayer.
// Since these have the ABI of constant symbols rather than literal constants,
// the values shouldn't matter, and haven't been checked against real iPhone OS.
pub const kEAGLDrawablePropertyColorFormat: &str = "ColorFormat";
pub const kEAGLDrawablePropertyRetainedBacking: &str = "RetainedBacking";
pub const kEAGLColorFormatRGBA8: &str = "RGBA8";
pub const kEAGLColorFormatRGB565: &str = "RGB565";

pub const CONSTANTS: ConstantExports = &[
    (
        "_kEAGLDrawablePropertyColorFormat",
        HostConstant::NSString(kEAGLDrawablePropertyColorFormat),
    ),
    (
        "_kEAGLDrawablePropertyRetainedBacking",
        HostConstant::NSString(kEAGLDrawablePropertyRetainedBacking),
    ),
    (
        "_kEAGLColorFormatRGBA8",
        HostConstant::NSString(kEAGLColorFormatRGBA8),
    ),
    (
        "_kEAGLColorFormatRGB565",
        HostConstant::NSString(kEAGLColorFormatRGB565),
    ),
];

/// Reports the EAGL implementation version. This predates the class-level API
/// query and is used by several early OpenGL ES 1 applications during launch.
/// Both output pointers are optional in the historical C contract.
fn EAGLGetVersion(env: &mut Environment, major: MutPtr<u32>, minor: MutPtr<u32>) {
    if !major.is_null() {
        env.mem.write(major, 1);
    }
    if !minor.is_null() {
        env.mem.write(minor, 0);
    }
}

pub const FUNCTIONS: FunctionExports = &[export_c_func!(EAGLGetVersion(_, _))];

type EAGLRenderingAPI = u32;
const kEAGLRenderingAPIOpenGLES1: EAGLRenderingAPI = 1;
#[allow(dead_code)]
const kEAGLRenderingAPIOpenGLES2: EAGLRenderingAPI = 2;
#[allow(dead_code)]
const kEAGLRenderingAPIOpenGLES3: EAGLRenderingAPI = 3;

pub(super) type BufferMappings = Rc<RefCell<HashMap<GLuint, (MutPtr<GLvoid>, u32)>>>;

// Contexts own their group. Members are non-owning and removed before
// releasing any drawable that could trigger a nested guest callback.
struct Sharegroup {
    members: Vec<id>,
}
impl HostObject for Sharegroup {}

pub(super) struct EAGLContextHostObject {
    group: id,
    pub(super) gles_ctx: Option<Box<dyn GLESContext>>,
    /// Mapping of OpenGL ES renderbuffer names to `EAGLDrawable` instances
    /// (always `CAEAGLLayer*`). Retains the instance so it won't dangle.
    renderbuffer_drawable_bindings: Rc<RefCell<HashMap<GLuint, id>>>,
    fps_counter: Option<FpsCounter>,
    next_frame_due: Option<Instant>,
    pub(super) client_arrays: HashMap<u32, super::gles_guest::probe::Client>,
    pub(super) api: u32,
    pub(super) guest_error: u32,
    pub(super) draw_textures: Rc<RefCell<HashMap<GLuint, DrawTexture>>>,
    pub(super) indices: Rc<RefCell<HashMap<GLuint, Vec<u8>>>>,
    pub(super) mapped_buffers: BufferMappings,
    /// On iOS, the framebuffer object SDL bound as current for this
    /// context's own view right after it was created. There is no true
    /// "default framebuffer" 0 on iOS the way there is on desktop GL: SDL
    /// creates a dedicated FBO/renderbuffer pair backing each context's own
    /// `CAEAGLLayer`-backed view. Framebuffer objects are never shared
    /// between GL contexts even within a sharegroup, so this ID is only
    /// meaningful when this same context is current, which is exactly the
    /// case where we need it (see present_renderbuffer below). Always 0 on
    /// other platforms, where binding 0 is genuinely the default
    /// framebuffer.
    pub(super) drawable_framebuffer: GLuint,
    /// Presentation count used for a fixed set of bounded GL-state milestones.
    diagnostic_present_snapshots: u16,
}
impl HostObject for EAGLContextHostObject {}

// Drawable bounds are in points. The guest's backing scale is independent
// of the optional host supersampling multiplier.
fn drawable_pixels(size: CGSize, scale: f32, multiplier: u32) -> Option<(u32, u32)> {
    if !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let dimension = |points: f32| {
        let pixels = (f64::from(points) * f64::from(scale)).round() * f64::from(multiplier);
        (points >= 0.0 && pixels <= f64::from(i32::MAX)).then_some(pixels as u32)
    };
    Some((dimension(size.width)?, dimension(size.height)?))
}

#[test]
fn phase24_drawable_scale_is_applied_once_per_dimension() {
    let size = CGSize { width: 480.0, height: 320.0 };
    assert_eq!(drawable_pixels(size, 1.0, 1), Some((480, 320)));
    assert_eq!(drawable_pixels(size, 2.0, 1), Some((960, 640)));
    assert_eq!(drawable_pixels(size, 1.5, 2), Some((1440, 960)));
    for bad in [f32::NAN, -1.0, f32::INFINITY, f32::MAX] {
        assert_eq!(drawable_pixels(size, bad, 1), None);
    }
}

// A render thread can dispatch drawable setup synchronously to the main
// thread. Use the receiver for that call when the thread has no binding.
// Never install it as the guest thread's current context for later GL calls.
fn storage_context(current: &Option<id>, receiver: id) -> id {
    current.unwrap_or(receiver)
}

fn storage_gl(env: &mut Environment, receiver: id) -> Option<Box<dyn GLES + '_>> {
    let current = env.framework_state.opengles.current_ctx_for_thread(env.current_thread);
    let ctx = env.objc.borrow_mut::<EAGLContextHostObject>(storage_context(current, receiver));
    Some(ctx.gles_ctx.as_deref_mut()?.make_current(env.window.as_mut()?))
}

fn create_guest_context(env: &mut Environment, api: u32) -> Option<Box<dyn GLESContext>> {
    if api != kEAGLRenderingAPIOpenGLES2 || !env.options.native_es2 {
        return Some(create_gles1_ctx(env));
    }
    let result = env.on_parent_stack_in_coroutine(|window, _| {
        crate::gles::gles1_native::GLES1NativeContext::programmable(window)
    });
    match result {
        Ok(ctx) => Some(ctx),
        Err(err) => {
            log!("Native ES2 unavailable: {}", err);
            None
        }
    }
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation EAGLSharegroup: NSObject
@end

@implementation EAGLContext: NSObject

+ (id)alloc {
    let host_object = Box::new(EAGLContextHostObject {
        group: nil,
        gles_ctx: None,
        client_arrays: Default::default(),
        api: 1,
        guest_error: 0,
        draw_textures: Default::default(),
        renderbuffer_drawable_bindings: Rc::new(RefCell::new(HashMap::new())),
        fps_counter: None,
        next_frame_due: None,
        indices: Default::default(),
        mapped_buffers: Default::default(),
        drawable_framebuffer: 0,
        diagnostic_present_snapshots: 0,
    });
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

+ (id)currentContext {
    env.framework_state.opengles.current_ctx_for_thread(env.current_thread).unwrap_or(nil)
}
+ (bool)setCurrentContext:(id)context { // EAGLContext*
    #[cfg(windows)]
    if crate::phase1::probe("frameAudit") {
        static SAMPLES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if SAMPLES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 24 {
            log!("bind29 thread={} context={context:?} lr={:x}", env.current_thread, env.cpu.regs()[crate::cpu::Cpu::LR]);
        }
    }
    retain(env, context);

    let current_ctx = env.framework_state.opengles.current_ctx_for_thread(env.current_thread);

    if let Some(old_ctx) = std::mem::take(current_ctx) {
        release(env, old_ctx);
    }

    // reborrow
    let current_ctx = env.framework_state.opengles.current_ctx_for_thread(env.current_thread);

    if context != nil {
        *current_ctx = Some(context);
    }

    true
}

- (id)initWithAPI:(EAGLRenderingAPI)api sharegroup:(id)group {
    if group == nil {
        return msg![env; this initWithAPI:api];
    }

    // The first context determines the API for its entire sharegroup.
    // Choose a surviving context, even if the creator was released.
    let Some(member) = env.objc.get_host_object(group)
        .and_then(|h| h.as_any().downcast_ref::<Sharegroup>())
        .and_then(|g| g.members.first().copied()) else {
        release(env, this);
        return nil;
    };
    let parent = env.objc.borrow::<EAGLContextHostObject>(member);
    if parent.api != api || parent.gles_ctx.is_none() {
        log!("EAGL refused incompatible sharegroup for API {}", api);
        release(env, this);
        return nil;
    }

    let window = env.window.as_mut().expect("OpenGL ES is not supported in headless mode");
    let prev_context = env.objc.borrow_mut::<EAGLContextHostObject>(member).gles_ctx.as_mut().unwrap();

    // This is sort of a hack - we set the "current" context, then immediately
    // drop it. Since we know all the code between here and creating the new
    // context, we know that there won't be any context switches, so it's fine
    // to do this.
    {
        let _prev_ctx = prev_context.make_current(window);
    }
    env.window.as_mut().unwrap().set_share_with_current_context(true);

    let Some(mut gles1_ins) = create_guest_context(env, api) else {
        env.window.as_mut().unwrap().set_share_with_current_context(false);
        release(env, this);
        return nil;
    };

    let window = env.window.as_mut().expect("OpenGL ES is not supported in headless mode");
    let drawable_framebuffer = {
        let mut gles1_ctx = gles1_ins.make_current(window);
        log!("Driver info: {} (guest API {})", unsafe { gles1_ctx.driver_description() }, api);
        let mut framebuffer: GLint = 0;
        if cfg!(target_os = "ios") {
            unsafe {
                gles1_ctx.GetIntegerv(gles11::FRAMEBUFFER_BINDING_OES, &mut framebuffer);
            }
        }
        framebuffer as GLuint
    };

    let host_object = env.objc.borrow_mut::<EAGLContextHostObject>(this);
    host_object.api = api;
    host_object.gles_ctx = Some(gles1_ins);
    host_object.drawable_framebuffer = drawable_framebuffer;
    window.note_display("shared-context-created", None);

    env.window.as_mut().unwrap().set_share_with_current_context(false);

    env.objc.borrow_mut::<EAGLContextHostObject>(this).indices = env.objc.borrow::<EAGLContextHostObject>(member).indices.clone();
    let mappings = env.objc.borrow::<EAGLContextHostObject>(member).mapped_buffers.clone();
    env.objc.borrow_mut::<EAGLContextHostObject>(this).mapped_buffers = mappings;
    env.objc.borrow_mut::<EAGLContextHostObject>(this).draw_textures = env.objc.borrow::<EAGLContextHostObject>(member).draw_textures.clone();
    env.objc.borrow_mut::<EAGLContextHostObject>(this).renderbuffer_drawable_bindings = env.objc.borrow::<EAGLContextHostObject>(member).renderbuffer_drawable_bindings.clone();
    retain(env, group);
    env.objc.borrow_mut::<Sharegroup>(group).members.push(this);
    env.objc.borrow_mut::<EAGLContextHostObject>(this).group = group;
    this
}

- (id)initWithAPI:(EAGLRenderingAPI)api {
    #[cfg(windows)]
    let probe = api == kEAGLRenderingAPIOpenGLES2 && env.options.test_es2
        && matches!(env.options.gles1_implementation, Some(crate::gles::GLESImplementation::GLES1OnGL2));
    #[cfg(not(windows))]
    let probe = false;
    let native = api == kEAGLRenderingAPIOpenGLES2 && env.options.native_es2;
    if api != kEAGLRenderingAPIOpenGLES1 && !probe && !native {
        log!(
            "Unavailable EAGL API {}, returning nil",
            api
        );
        release(env, this);
        return nil;
    }

    let Some(mut gles1_ins) = create_guest_context(env, api) else {
        env.window.as_mut().unwrap().set_share_with_current_context(false);
        release(env, this);
        return nil;
    };

    let window = env.window.as_mut().expect("OpenGL ES is not supported in headless mode");
    let drawable_framebuffer = {
        let mut gles1_ctx = gles1_ins.make_current(window);
        log!("Driver info: {} (guest API {})", unsafe { gles1_ctx.driver_description() }, api);
        let mut framebuffer: GLint = 0;
        if cfg!(target_os = "ios") {
            unsafe {
                gles1_ctx.GetIntegerv(gles11::FRAMEBUFFER_BINDING_OES, &mut framebuffer);
            }
        }
        framebuffer as GLuint
    };

    window.note_display("context-created", None);
    let class = env.objc.get_known_class("EAGLSharegroup", &mut env.mem);
    let group = env.objc.alloc_object(class, Box::new(Sharegroup { members: vec![this] }), &mut env.mem);
    let host_object = env.objc.borrow_mut::<EAGLContextHostObject>(this);
    host_object.api = api;
    host_object.gles_ctx = Some(gles1_ins);
    host_object.drawable_framebuffer = drawable_framebuffer;
    host_object.group = group;

    this
}

- (EAGLRenderingAPI)API {
    env.objc.borrow::<EAGLContextHostObject>(this).api
}

- (id)sharegroup {
    env.objc.borrow::<EAGLContextHostObject>(this).group
}

- (())dealloc {
    let group = env.objc.borrow::<EAGLContextHostObject>(this).group;
    if group != nil {
        env.objc.borrow_mut::<Sharegroup>(group).members.retain(|&ctx| ctx != this);
        release(env, group);
    }
    let host_obj = env.objc.borrow_mut::<EAGLContextHostObject>(this);
    if Rc::strong_count(&host_obj.mapped_buffers) == 1 {
        for (_, (guest, _)) in host_obj.mapped_buffers.borrow_mut().drain() {
            env.mem.free(guest);
        }
    }
    if Rc::strong_count(&host_obj.renderbuffer_drawable_bindings) == 1 {
        let bindings = std::mem::take(&mut host_obj.renderbuffer_drawable_bindings);
        for (_renderbuffer, drawable) in bindings.take() {
            crate::frameworks::core_animation::ca_layer::set_launch_storage(env, drawable, None);
            release(env, drawable);
        }
    }
    env.objc.dealloc_object(this, &mut env.mem);
}

- (bool)renderbufferStorage:(NSUInteger)target
               fromDrawable:(id)drawable { // EAGLDrawable (always CAEAGLayer*)
    assert!(target == gles11::RENDERBUFFER_OES);

    // Passing nil is the documented way to detach the drawable from the
    // currently bound renderbuffer. It must not allocate new storage.
    if drawable == nil {
        let renderbuffer = {
            let Some(mut gles) = storage_gl(env, this) else { return false; };
            let mut renderbuffer = 0;
            unsafe {
                gles.GetIntegerv(gles11::RENDERBUFFER_BINDING_OES, &mut renderbuffer);
            }
            renderbuffer as GLuint
        };
        let bindings = env
            .objc
            .borrow::<EAGLContextHostObject>(this)
            .renderbuffer_drawable_bindings
            .clone();
        let old_drawable = bindings.borrow_mut().remove(&renderbuffer);
        if let Some(old_drawable) = old_drawable {
            crate::frameworks::core_animation::ca_layer::set_launch_storage(env, old_drawable, None);
            release(env, old_drawable);
        }
        log!(
            "EAGL drawable storage detached: context={:?} renderbuffer={}",
            this,
            renderbuffer
        );
        return true;
    }

    let props: id = msg![env; drawable drawableProperties];

    let format_key = get_static_str(env, kEAGLDrawablePropertyColorFormat);
    let format_rgba8 = get_static_str(env, kEAGLColorFormatRGBA8);
    let format_rgb565 = get_static_str(env, kEAGLColorFormatRGB565);

    let format: id = msg![env; props objectForKey:format_key];
    // Theoretically this should map formats like:
    // - kColorFormatRGBA8 => RGBA8_OES
    // - kColorFormatRGB565 => RGB565_OES
    // However, the specification of EXT_framebuffer_object allows the
    // implementation to arbitrarily restrict which formats can be rendered to,
    // and it seems like RGB565 isn't supported, at least on a machine with
    // Intel HD Graphics 615 running macOS Monterey. I don't think RGBA8 is
    // guaranteed either, but it at least seems to work.
    if !msg![env; format isEqual:format_rgba8] && !msg![env; format isEqual:format_rgb565] {
        log!("[renderbufferStorage:{:?} fromDrawable:{:?}] Warning: unhandled format {:?}, using RGBA8", target, drawable, format);
    }
    let internalformat = gles11::RGBA8_OES;

    let (width, height) = {
        let bounds: CGRect = msg![env; drawable bounds];
        let scale: f32 = msg![env; drawable contentsScale];
        let Some(size) = drawable_pixels(bounds.size, scale, env.options.scale_hack.get()) else {
            return false;
        };
        size
    };

    let (renderbuffer, framebuffer) = {
        let Some(mut gles) = storage_gl(env, this) else { return false; };
        unsafe {
            let mut renderbuffer = 0;
            gles.GetIntegerv(gles11::RENDERBUFFER_BINDING_OES, &mut renderbuffer);
            if renderbuffer == 0 { return false; }
            gles.RenderbufferStorageOES(target, internalformat, width.try_into().unwrap(), height.try_into().unwrap());
            let mut framebuffer = 0;
            gles.GetIntegerv(gles11::FRAMEBUFFER_BINDING_OES, &mut framebuffer);
            (renderbuffer as _, framebuffer as GLuint)
        }
    };

    log!(
        "EAGL drawable storage: context={:?} drawable={:?} size={}x{} renderbuffer={} framebuffer={}",
        this,
        drawable,
        width,
        height,
        renderbuffer,
        framebuffer
    );

    retain(env, drawable);
    let host_obj = env.objc.borrow_mut::<EAGLContextHostObject>(this);
    let maybe_old_drawable = host_obj.renderbuffer_drawable_bindings.borrow_mut().insert(
        renderbuffer,
        drawable
    );
    if let Some(old_drawable) = maybe_old_drawable {
        crate::frameworks::core_animation::ca_layer::set_launch_storage(env, old_drawable, None);
        release(env, old_drawable);
    }
    let native = env.options.native_es2 && env.objc.borrow::<EAGLContextHostObject>(this).api == 2;
    crate::frameworks::core_animation::ca_layer::set_es2_compositor(env, drawable, native);
    crate::frameworks::core_animation::ca_layer::set_launch_storage(env, drawable, Some((width, height)));

    true
}

- (bool)presentRenderbuffer:(NSUInteger)target {
    assert!(target == gles11::RENDERBUFFER_OES);

    // The presented frame should be displayed ASAP, but the next one must be
    // delayed, so this needs to be checked before returning.
    let sleep_for = limit_framerate(&mut env.objc.borrow_mut::<EAGLContextHostObject>(this).next_frame_due, &env.options);

    if env.options.print_fps {
        env
            .objc
            .borrow_mut::<EAGLContextHostObject>(this)
            .fps_counter
            .get_or_insert_with(FpsCounter::start)
            .count_frame(format_args!("EAGLContext {this:?}"));
    }

    env.framework_state.uikit.ui_view.ui_window.first_game_present = true;
    env.framework_state.uikit.ui_view.ui_window.late_rotation = None;
    let milestone_snapshot = {
        let host = env.objc.borrow_mut::<EAGLContextHostObject>(this);
        host.diagnostic_present_snapshots = host.diagnostic_present_snapshots.saturating_add(1);
        let frame = host.diagnostic_present_snapshots;
        matches!(frame, 1 | 2 | 3 | 8 | 16 | 32 | 64 | 128).then_some(frame)
    };
    let input_snapshot = env
        .framework_state
        .opengles
        .take_input_diagnostic_snapshot();
    let diagnostic_snapshot = input_snapshot
        .map(|sample| ("post-input", sample as u16))
        .or_else(|| milestone_snapshot.map(|frame| ("milestone", frame)));

    #[cfg(windows)]
    if let Some(frame @ (16 | 128)) = milestone_snapshot {
        if crate::phase1::automated() {
            crate::frameworks::core_animation::ca_eagl_layer::audit_layers(env,frame);
        }
    }
    let native_shader = env.options.native_es2 && env.objc.borrow::<EAGLContextHostObject>(this).api == 2;


    // Unclear from documentation if this method requires the context to be
    // current, but it would be weird if it didn't?
    let window = env.window.as_mut().expect("OpenGL ES is not supported in headless mode");
    let mut gles = super::sync_context(&mut env.framework_state.opengles, &mut env.objc, window, env.current_thread);

    let renderbuffer: GLuint = unsafe {
        let mut renderbuffer = 0;
        gles.GetIntegerv(gles11::RENDERBUFFER_BINDING_OES, &mut renderbuffer);
        renderbuffer as _
    };

    // Avoid ES1 matrix, texture environment and client array queries on ES2.
    if let Some((reason, snapshot)) = diagnostic_snapshot.filter(|_| !native_shader) {
        let (render_width, render_height) = unsafe { get_renderbuffer_size(gles.as_mut()) };
        let viewport: [GLint; 4] = unsafe { get_ints(gles.as_mut(), gles11::VIEWPORT) };
        let scissor: [GLint; 4] = unsafe { get_ints(gles.as_mut(), gles11::SCISSOR_BOX) };
        let framebuffer = unsafe { get_int(gles.as_mut(), gles11::FRAMEBUFFER_BINDING_OES) };
        let framebuffer_status = unsafe {
            gles.CheckFramebufferStatusOES(gles11::FRAMEBUFFER_OES)
        };
        if env.options.display_trace && framebuffer_status == gles11::FRAMEBUFFER_COMPLETE_OES {
            let attachment = unsafe { color_target(gles.as_mut(), framebuffer) };
            echo!("display-trace color-target reason={reason} sample={snapshot} framebuffer={framebuffer} attachment={attachment:?} presented={renderbuffer}");
        }
        let texture_2d = unsafe { get_int(gles.as_mut(), gles11::TEXTURE_BINDING_2D) };
        let matrix_mode = unsafe { get_int(gles.as_mut(), gles11::MATRIX_MODE) };
        let scissor_enabled = unsafe { gles.IsEnabled(gles11::SCISSOR_TEST) } != gles11::FALSE;
        let blend_enabled = unsafe { gles.IsEnabled(gles11::BLEND) } != gles11::FALSE;
        let blend_src = unsafe { get_int(gles.as_mut(), gles11::BLEND_SRC) };
        let blend_dst = unsafe { get_int(gles.as_mut(), gles11::BLEND_DST) };
        let active_texture = unsafe { get_int(gles.as_mut(), gles11::ACTIVE_TEXTURE) };
        let client_active_texture = unsafe {
            get_int(gles.as_mut(), gles11::CLIENT_ACTIVE_TEXTURE)
        };
        let texture_env = unsafe {
            get_tex_env_int(gles.as_mut(), gles11::TEXTURE_ENV, gles11::TEXTURE_ENV_MODE)
        };
        let vertex_buffer = unsafe {
            get_int(gles.as_mut(), gles11::VERTEX_ARRAY_BUFFER_BINDING)
        };
        let vertex_size = unsafe { get_int(gles.as_mut(), gles11::VERTEX_ARRAY_SIZE) };
        let vertex_type = unsafe { get_int(gles.as_mut(), gles11::VERTEX_ARRAY_TYPE) };
        let vertex_stride = unsafe { get_int(gles.as_mut(), gles11::VERTEX_ARRAY_STRIDE) };
        let vertex_pointer = unsafe { get_ptr(gles.as_mut(), gles11::VERTEX_ARRAY_POINTER) };
        let vertex_enabled = unsafe { get_bool(gles.as_mut(), gles11::VERTEX_ARRAY) };
        let texcoord_buffer = unsafe {
            get_int(gles.as_mut(), gles11::TEXTURE_COORD_ARRAY_BUFFER_BINDING)
        };
        let texcoord_size = unsafe { get_int(gles.as_mut(), gles11::TEXTURE_COORD_ARRAY_SIZE) };
        let texcoord_type = unsafe { get_int(gles.as_mut(), gles11::TEXTURE_COORD_ARRAY_TYPE) };
        let texcoord_stride = unsafe {
            get_int(gles.as_mut(), gles11::TEXTURE_COORD_ARRAY_STRIDE)
        };
        let texcoord_pointer = unsafe { get_ptr(gles.as_mut(), gles11::TEXTURE_COORD_ARRAY_POINTER) };
        let texcoord_enabled = unsafe { get_bool(gles.as_mut(), gles11::TEXTURE_COORD_ARRAY) };
        let array_buffer = unsafe { get_int(gles.as_mut(), gles11::ARRAY_BUFFER_BINDING) };
        let element_buffer = unsafe {
            get_int(gles.as_mut(), gles11::ELEMENT_ARRAY_BUFFER_BINDING)
        };
        let modelview: [GLfloat; 16] = unsafe { get_floats(gles.as_mut(), gles11::MODELVIEW_MATRIX) };
        let projection: [GLfloat; 16] = unsafe { get_floats(gles.as_mut(), gles11::PROJECTION_MATRIX) };
        let texture_matrix: [GLfloat; 16] = unsafe { get_floats(gles.as_mut(), gles11::TEXTURE_MATRIX) };
        log!(
            "EAGL present diagnostic reason={} sequence={}: context={:?} renderbuffer={} size={}x{} framebuffer={} status={:#x} viewport={:?} scissor-enabled={} scissor={:?} texture2d={} matrix-mode={:#x} blend-enabled={} blend={:#x}/{:#x} active-texture={:#x} client-active-texture={:#x} texenv={:#x} buffers=[array={},element={}] vertex=[enabled={},buffer={},size={},type={:#x},stride={},pointer={:?}] texcoord=[enabled={},buffer={},size={},type={:#x},stride={},pointer={:?}] modelview={:?} projection={:?} texture-matrix={:?}",
            reason,
            snapshot,
            this,
            renderbuffer,
            render_width,
            render_height,
            framebuffer,
            framebuffer_status,
            viewport,
            scissor_enabled,
            scissor,
            texture_2d,
            matrix_mode,
            blend_enabled,
            blend_src,
            blend_dst,
            active_texture,
            client_active_texture,
            texture_env,
            array_buffer,
            element_buffer,
            vertex_enabled,
            vertex_buffer,
            vertex_size,
            vertex_type,
            vertex_stride,
            vertex_pointer,
            texcoord_enabled,
            texcoord_buffer,
            texcoord_size,
            texcoord_type,
            texcoord_stride,
            texcoord_pointer,
            modelview,
            projection,
            texture_matrix
        );
    }

    std::mem::drop(gles);

    let Some(&drawable) = env
        .objc
        .borrow::<EAGLContextHostObject>(this)
        .renderbuffer_drawable_bindings
        .borrow()
        .get(&renderbuffer) else {
        log_dbg!("Can't present a renderbuffer {:?} not bound to a drawable!", renderbuffer);
        return false;
    };

    // A layer can be used by successive contexts. The layer being
    // presented determines the path even after switching current contexts.
    if env.options.native_es2 {
        crate::frameworks::core_animation::ca_layer::set_es2_compositor(env, drawable, native_shader);
    }
    let fullscreen_layer = find_fullscreen_eagl_layer(env);
    // We're presenting to the opaque CAEAGLLayer that covers the screen.
    // We can use the fast path where we skip composition and present directly.
    if env.options.display_trace {
        env.window.as_mut().unwrap().note_display("present", Some(drawable == fullscreen_layer));
    }
    if drawable == fullscreen_layer {
        log_dbg!(
            "Layer {:?} is the fullscreen layer, presenting renderbuffer {:?} directly (fast path).",
            drawable,
            renderbuffer,
        );
        // re-borrow
        unsafe {
            present_renderbuffer(env, this);
        }
        crate::frameworks::core_animation::ca_layer::mark_direct_present(env, drawable);
    } else {
        if fullscreen_layer != nil {
            // If there's a single layer that covers the screen, and this isn't
            // it, there's no point in presenting the output because it won't be
            // seen. Using a noisy log because it's a weird scenario and might
            // indicate a bug.
            log!(
                "Layer {:?} is not the fullscreen layer {:?}, skipping presentation of renderbuffer {:?}!",
                drawable,
                fullscreen_layer,
                renderbuffer,
            );
            if let Some(sleep_for) = sleep_for {
                env.sleep(sleep_for);
            }
            return true;
        }

        // The very slow and inefficient path: not only does glReadPixels()
        // block the thread until rendering finishes, but the result has to be
        // copied back to system RAM, and then will have to be copied to VRAM
        // again during composition. find_fullscreen_eagl_layer() exists to
        // avoid this.
        log_dbg!(
            "There is no fullscreen layer, presenting renderbuffer {:?} to layer {:?} by copying to RAM (slow path).",
            renderbuffer,
            drawable,
        );
        let pixels_vec = get_pixels_vec_for_presenting(env, drawable);
        // re-borrow
        let (pixels_vec, width, height) = {
            let mut gles = super::sync_context(&mut env.framework_state.opengles, &mut env.objc, env.window.as_mut().unwrap(), env.current_thread);
            unsafe {
                read_renderbuffer(gles.as_mut(), pixels_vec)
            }
        };
        if let Some((reason, sequence)) = diagnostic_snapshot {
            let (rgb, opaque) = super::layer_sample(&pixels_vec);
            log!("EAGL composite source reason={reason} sequence={sequence} layer={drawable:?} size={width}x{height} rgb={rgb:08x} opaque={opaque}");
        }
        present_pixels(env, drawable, pixels_vec, width, height);
    }

    if let Some(sleep_for) = sleep_for {
        env.sleep(sleep_for);
    }

    true
}

@end

};

/// Implement framerate limiting.
///
/// The real iPhone OS seems to force 60Hz v-sync in `presentRenderbuffer:`.
/// touchHLE does not force v-sync, and its users might not have 60Hz monitors
/// in any case, so to avoid excessive FPS or games running too fast, we need
/// to simulate it.
///
/// V-sync is essentially a limiter with no "slop", or allowance for frames
/// arriving late: if the frame misses a 60Hz interval, it must wait until the
/// next one. This is quite harsh: if frames consistently arrive very slightly
/// late, the framerate is halved!
///
/// Most games already use NSTimer, which is itself a v-sync-like limiter.
/// For the remainder, let's do something a bit kinder, for the benefit of users
/// with slow systems or which are using high scale hack settings: allow at most
/// an interval's worth of accumulated slop. Allowing infinite accumulation of
/// slop is not desirable, because if the game is running slowly for a long time
/// and suddenly speeds back up, it will then run too fast for a long time.
fn limit_framerate(next_frame_due: &mut Option<Instant>, options: &Options) -> Option<Duration> {
    let interval = {
        let fps = options.fps_limit?;
        1.0 / fps
    };
    let interval_rust = Duration::from_secs_f64(interval);

    let &mut Some(current_frame_due) = next_frame_due else {
        // First frame presented: no delay yet.
        *next_frame_due = Some(Instant::now() + interval_rust);
        return None;
    };

    let now = Instant::now();
    *next_frame_due = if now > current_frame_due + interval_rust {
        // Too much slop has accumulated. Make the next frame wait for the next
        // interval.
        log_dbg!("Too much slop accumulated, skipping an interval.");
        Some(
            current_frame_due
                + Duration::from_secs_f64(
                    interval * (((now - current_frame_due).as_secs_f64() / interval).ceil()),
                ),
        )
    } else {
        // Time next frame based on when the current frame was due, not
        // the current time, so as to allow some slop.
        Some(current_frame_due + interval_rust)
    };

    if now < current_frame_due {
        // Frame was presented early, delay it to maintain framerate limit.
        Some(current_frame_due.saturating_duration_since(now))
    } else {
        // Frame was presented on time or late, don't delay.
        None
    }
}

// These helper functions make the state backup code easier to read, but
// more importantly, they make it free of mutable variables that wouldn't
// get caught by Rust's unused variable warnings, which are useful to check
// we actually restore the stuff we back up.

unsafe fn get_ptr(gles: &mut dyn GLES, pname: GLenum) -> *const GLvoid {
    let mut ptr = std::ptr::null();
    gles.GetPointerv(pname, &mut ptr);
    ptr
}
unsafe fn get_bool(gles: &mut dyn GLES, pname: GLenum) -> bool {
    let mut value = gles11::FALSE;
    gles.GetBooleanv(pname, &mut value);
    value != gles11::FALSE
}
// Sample only complete named framebuffers. A texture with the same numeric
// name as a renderbuffer does not identify the same image.
unsafe fn color_target(gles: &mut dyn GLES, framebuffer: GLint) -> Option<(GLenum, GLuint)> {
    if framebuffer == 0 {
        return None;
    }
    let mut kind = 0;
    gles.GetFramebufferAttachmentParameterivOES(
        gles11::FRAMEBUFFER_OES, gles11::COLOR_ATTACHMENT0_OES,
        gles11::FRAMEBUFFER_ATTACHMENT_OBJECT_TYPE_OES, &mut kind,
    );
    if kind == 0 {
        return None;
    }
    let mut name = 0;
    gles.GetFramebufferAttachmentParameterivOES(
        gles11::FRAMEBUFFER_OES, gles11::COLOR_ATTACHMENT0_OES,
        gles11::FRAMEBUFFER_ATTACHMENT_OBJECT_NAME_OES, &mut name,
    );
    Some((kind as GLenum, name as GLuint))
}

// Safety: caller's responsibility to use appropriate N.
unsafe fn get_ints<const N: usize>(gles: &mut dyn GLES, pname: GLenum) -> [GLint; N] {
    let mut res = [0; N];
    gles.GetIntegerv(pname, res.as_mut_ptr());
    res
}
// Safety: caller's responsibility to only use this for scalars.
unsafe fn get_int(gles: &mut dyn GLES, pname: GLenum) -> GLint {
    get_ints::<1>(gles, pname)[0]
}
// Safety: caller's responsibility to use appropriate N.
unsafe fn get_tex_env_ints<const N: usize>(
    gles: &mut dyn GLES,
    target: GLenum,
    pname: GLenum,
) -> [GLint; N] {
    let mut res = [0; N];
    gles.GetTexEnviv(target, pname, res.as_mut_ptr());
    res
}
// Safety: caller's responsibility to only use this for scalars.
unsafe fn get_tex_env_int(gles: &mut dyn GLES, target: GLenum, pname: GLenum) -> GLint {
    get_tex_env_ints::<1>(gles, target, pname)[0]
}
// Safety: caller's responsibility to use appropriate N.
unsafe fn get_floats<const N: usize>(gles: &mut dyn GLES, pname: GLenum) -> [GLfloat; N] {
    let mut res = [0.0; N];
    gles.GetFloatv(pname, res.as_mut_ptr());
    res
}
unsafe fn get_renderbuffer_size(gles: &mut dyn GLES) -> (GLsizei, GLsizei) {
    let mut width: GLint = 0;
    let mut height: GLint = 0;
    gles.GetRenderbufferParameterivOES(
        gles11::RENDERBUFFER_OES,
        gles11::RENDERBUFFER_WIDTH_OES,
        &mut width,
    );
    gles.GetRenderbufferParameterivOES(
        gles11::RENDERBUFFER_OES,
        gles11::RENDERBUFFER_HEIGHT_OES,
        &mut height,
    );
    (width, height)
}

/// Copies the pixels in a renderbuffer bound to `GL_RENDERBUFFER_BINDING_OES`
/// (which should be provided by the app) to a provided [Vec], trying to avoid
/// noticeably modifying OpenGL ES state while doing so.
///
/// This uses `glReadPixels()`, with all the associated performance risks. Any
/// existing content in the [Vec] will bereplaced. The format is RGBA8.
/// The returned values are the [Vec], the width and height.
///
/// The provided context must be current.
unsafe fn read_renderbuffer(gles: &mut dyn GLES, mut pixel_buffer: Vec<u8>) -> (Vec<u8>, u32, u32) {
    let renderbuffer: GLuint = get_int(gles, gles11::RENDERBUFFER_BINDING_OES) as _;
    let (width, height) = get_renderbuffer_size(gles);
    let width_u32: u32 = width.try_into().unwrap();
    let height_u32: u32 = height.try_into().unwrap();

    // To avoid confusing the guest app, we need to be able to undo any
    // state changes we make.
    let old_framebuffer: GLuint = get_int(gles, gles11::FRAMEBUFFER_BINDING_OES) as _;

    // Create a framebuffer we can use to read from the renderbuffer
    let mut src_framebuffer = 0;
    gles.GenFramebuffersOES(1, &mut src_framebuffer);
    gles.BindFramebufferOES(gles11::FRAMEBUFFER_OES, src_framebuffer);
    gles.FramebufferRenderbufferOES(
        gles11::FRAMEBUFFER_OES,
        gles11::COLOR_ATTACHMENT0_OES,
        gles11::RENDERBUFFER_OES,
        renderbuffer,
    );

    // Force completion of any pending draws before reading
    gles.Finish();
    let old_pack_alignment = get_int(gles, gles11::PACK_ALIGNMENT);
    gles.PixelStorei(gles11::PACK_ALIGNMENT, 1);

    // Read the pixels
    let size = (width_u32 as usize)
        .checked_mul(height_u32 as usize)
        .unwrap()
        .checked_mul(4)
        .unwrap();
    // Keep the allocation initialized even if the driver declines the read.
    // Reused storage needs no clearing when dimensions are unchanged.
    pixel_buffer.resize(size, 0);
    let before = Instant::now();
    gles.ReadPixels(
        0,
        0,
        width,
        height,
        gles11::RGBA,
        gles11::UNSIGNED_BYTE,
        pixel_buffer.as_mut_ptr() as *mut _,
    );
    gles.PixelStorei(gles11::PACK_ALIGNMENT, old_pack_alignment);
    log_dbg!(
        "glReadPixels(0, 0, {}, {}, …) took {:?}",
        width,
        height,
        Instant::now().saturating_duration_since(before)
    );
    #[cfg(windows)]
    crate::phase1::sample_layer(&pixel_buffer, width_u32, height_u32);
    #[cfg(windows)]
    if (width_u32,height_u32) == (480,320) {
        crate::phase1::cordy_ram(&pixel_buffer);
    }

    // Clean up the framebuffer object since we no longer need it.
    gles.DeleteFramebuffersOES(1, &src_framebuffer);

    // Restore the framebuffer binding
    gles.BindFramebufferOES(gles11::FRAMEBUFFER_OES, old_framebuffer);

    (pixel_buffer, width_u32, height_u32)
}

/// Copies the pixels in a renderbuffer bound to `GL_RENDERBUFFER_BINDING_OES`
/// (which should be provided by the app) to a texture and presents it with
/// [present_frame], trying to avoid noticeably modifying OpenGL ES state while
/// doing so. The front and back buffers are then swapped.
unsafe fn present_renderbuffer(env: &mut Environment, _context: id) {
    let capture_frame_signature = env.options.diagnostic_campaign.is_enabled()
        && env.bundle.bundle_identifier_optional() == Some("com.universomo.TrenchBuild")
        && env.diagnostics.as_ref().is_some_and(|recorder| recorder.presents < 160);
    let mut frame_signature = None;
    // Save these for when we need to draw the frame
    let viewport = env.window.as_mut().unwrap().gl_viewport();
    let rotation_matrix = env.window.as_mut().unwrap().rotation_matrix();
    let virtual_cursor_visible_at = env.window.as_mut().unwrap().virtual_cursor_visible_at();
    let home_button = env.window.as_mut().unwrap().home_button_overlay();
    let current_rotation = env.window.as_mut().unwrap().current_rotation();

    // All the drawing below happens in the thread's current context, which
    // isn't necessarily the one presentRenderbuffer: was sent to. On iOS the
    // framebuffer we finally draw into is one of a context's own objects, so
    // it has to be the current context's: the receiver's framebuffer name
    // would mean some other object, or nothing, in the current context, and
    // the frame would never reach the screen. (Elsewhere it's always 0.)
    let current_context = env
        .framework_state
        .opengles
        .current_ctx_for_thread(env.current_thread)
        .unwrap();
    let drawable_framebuffer = env
        .objc
        .borrow::<EAGLContextHostObject>(current_context)
        .drawable_framebuffer;
    env.diagnostic_campaign_event(
        "eagl-presentation",
        "present entry context,drawable-fbo,viewport,current-rotation",
        [
            current_context.to_bits(),
            drawable_framebuffer,
            viewport.0 as u32,
            viewport.1 as u32,
            viewport.2 as u32,
            viewport.3 as u32,
            current_rotation as u32,
            0,
        ],
    );

    #[cfg(windows)]
    let programmable = env.options.test_es2 && env.objc.borrow::<EAGLContextHostObject>(current_context).api == 2;
    let gles_ctx = super::get_thread_context(
        &mut env.framework_state.opengles,
        &mut env.objc,
        env.current_thread,
    );

    let mut gles_boxed = gles_ctx.make_current(env.window.as_mut().unwrap());
    let gles = gles_boxed.as_mut();

    // We can't directly copy the content of the renderbuffer to the default
    // framebuffer (the window), but if we attach it to a framebuffer object, we
    // can use glCopyTexImage2D() to copy it to a texture, which we can then
    // draw to the default framebuffer via a textured quad, which can be
    // rotated, scaled or letterboxed as appropriate.

    let renderbuffer: GLuint = get_int(gles, gles11::RENDERBUFFER_BINDING_OES) as _;
    let (render_width, render_height) = get_renderbuffer_size(gles);
    let (texture_width, texture_height) = to_pot_texture_dim(render_width as _, render_height as _);

    // To avoid confusing the guest app, we need to be able to undo any
    // state changes we make. Texture bindings, matrices, environments and
    // texture-coordinate arrays are per texture unit in GLES1, so snapshot
    // every supported unit before selecting a private canonical unit.
    let old_framebuffer: GLuint = get_int(gles, gles11::FRAMEBUFFER_BINDING_OES) as _;
    let old_active_texture = get_int(gles, gles11::ACTIVE_TEXTURE) as GLenum;
    let old_client_active_texture = get_int(gles, gles11::CLIENT_ACTIVE_TEXTURE) as GLenum;
    struct TextureUnitState {
        binding: GLuint,
        texture_2d_enabled: bool,
        matrix: [GLfloat; 16],
        env_mode: GLint,
        env_color: [GLfloat; 4],
        texcoord_enabled: bool,
        texcoord_binding: GLuint,
        texcoord_size: GLint,
        texcoord_type: GLenum,
        texcoord_stride: GLsizei,
        texcoord_pointer: *const GLvoid,
    }
    let texture_unit_count = get_int(gles, gles11::MAX_TEXTURE_UNITS).max(1) as usize;
    let mut texture_units = Vec::with_capacity(texture_unit_count);
    for index in 0..texture_unit_count {
        let unit = gles11::TEXTURE0 + index as GLenum;
        gles.ActiveTexture(unit);
        gles.ClientActiveTexture(unit);
        let mut env_color = [0.0; 4];
        gles.GetTexEnvfv(
            gles11::TEXTURE_ENV,
            gles11::TEXTURE_ENV_COLOR,
            env_color.as_mut_ptr(),
        );
        texture_units.push(TextureUnitState {
            binding: get_int(gles, gles11::TEXTURE_BINDING_2D) as _,
            texture_2d_enabled: gles.IsEnabled(gles11::TEXTURE_2D) != gles11::FALSE,
            matrix: get_floats(gles, gles11::TEXTURE_MATRIX),
            env_mode: get_tex_env_int(gles, gles11::TEXTURE_ENV, gles11::TEXTURE_ENV_MODE),
            env_color,
            texcoord_enabled: get_bool(gles, gles11::TEXTURE_COORD_ARRAY),
            texcoord_binding: get_int(gles, gles11::TEXTURE_COORD_ARRAY_BUFFER_BINDING) as _,
            texcoord_size: get_int(gles, gles11::TEXTURE_COORD_ARRAY_SIZE),
            texcoord_type: get_int(gles, gles11::TEXTURE_COORD_ARRAY_TYPE) as _,
            texcoord_stride: get_int(gles, gles11::TEXTURE_COORD_ARRAY_STRIDE) as _,
            texcoord_pointer: get_ptr(gles, gles11::TEXTURE_COORD_ARRAY_POINTER),
        });
        // Isolate the presenter quad from higher guest texture stages.
        if index != 0 {
            gles.Disable(gles11::TEXTURE_2D);
            gles.DisableClientState(gles11::TEXTURE_COORD_ARRAY);
        }
    }
    let mut mask = [gles11::FALSE; 4];
    gles.GetBooleanv(gles11::COLOR_WRITEMASK, mask.as_mut_ptr());
    gles.ColorMask(gles11::TRUE, gles11::TRUE, gles11::TRUE, gles11::TRUE);
    gles.ActiveTexture(gles11::TEXTURE0);
    gles.ClientActiveTexture(gles11::TEXTURE0);

    // Create a framebuffer we can use to read from the renderbuffer
    let mut src_framebuffer = 0;
    gles.GenFramebuffersOES(1, &mut src_framebuffer);
    gles.BindFramebufferOES(gles11::FRAMEBUFFER_OES, src_framebuffer);
    gles.FramebufferRenderbufferOES(
        gles11::FRAMEBUFFER_OES,
        gles11::COLOR_ATTACHMENT0_OES,
        gles11::RENDERBUFFER_OES,
        renderbuffer,
    );

    // Create a texture with a copy of the pixels in the framebuffer
    let mut texture: GLuint = 0;
    gles.GenTextures(1, &mut texture);
    gles.BindTexture(gles11::TEXTURE_2D, texture);
    gles.TexImage2D(
        gles11::TEXTURE_2D,
        0,
        gles11::RGBA as _,
        texture_width as _,
        texture_height as _,
        0,
        gles11::RGBA,
        gles11::UNSIGNED_BYTE,
        std::ptr::null(),
    );

    // Force completion of any pending draws targeting the renderbuffer before
    // copying from it. Tile-based deferred renderers (this includes Apple's
    // GPUs, as well as e.g. ARM Mali) don't always resolve their tile cache
    // to memory in time for CopyTexSubImage2D to see it, causing it to read
    // stale/blank data despite the app having genuinely rendered a frame.
    gles.Finish();
    if capture_frame_signature && render_width >= 4 && render_height >= 4 {
        let mut sample = [0u8; 4 * 4 * 4];
        gles.ReadPixels(
            (render_width / 2 - 2) as _,
            (render_height / 2 - 2) as _,
            4,
            4,
            gles11::RGBA,
            gles11::UNSIGNED_BYTE,
            sample.as_mut_ptr().cast(),
        );
        let signature = sample.iter().fold(0x811c9dc5u32, |hash, byte| {
            (hash ^ u32::from(*byte)).wrapping_mul(0x01000193)
        });
        let nonzero = sample.iter().filter(|&&byte| byte != 0).count() as u32;
        frame_signature = Some((signature, nonzero));
    }
    #[cfg(windows)]
    crate::phase1::edge(gles,(0,0,render_width as _,render_height as _),true);
    #[cfg(windows)]
    crate::phase1::cordy_probe(gles,"source",0,(0,0,render_width as _,render_height as _));
    gles.CopyTexSubImage2D(
        gles11::TEXTURE_2D,
        0,
        0,
        0,
        0,
        0,
        render_width as _,
        render_height as _,
    );
    // The texture will not have any mip levels so we must ensure the filter
    // does not use them, else rendering will fail.
    gles.TexParameteri(
        gles11::TEXTURE_2D,
        gles11::TEXTURE_MIN_FILTER,
        gles11::LINEAR as _,
    );

    // Clean up the framebuffer object since we no longer need it.
    // This also sets the framebuffer bindings back to zero, so rendering
    // will go to the default framebuffer (the window).
    gles.DeleteFramebuffersOES(1, &src_framebuffer);

    // Reset various things that could affect the quad or virtual cursor we're
    // going to draw. Back up the old state while doing so, so it can be
    // restored later. The app's subsequent drawing will be messed up if we
    // don't restore it.
    let old_arrays = {
        let mut old_arrays = [gles11::FALSE; gles1_on_gl2::ARRAYS.len()];
        for (is_enabled, info) in old_arrays.iter_mut().zip(gles1_on_gl2::ARRAYS.iter()) {
            gles.GetBooleanv(info.name, is_enabled);
            gles.DisableClientState(info.name);
        }
        old_arrays
    };
    let old_capabilities = {
        let mut old_capabilities = [gles11::FALSE; gles1_on_gl2::CAPABILITIES.len()];
        for (is_enabled, &name) in old_capabilities
            .iter_mut()
            .zip(gles1_on_gl2::CAPABILITIES.iter())
        {
            gles.GetBooleanv(name, is_enabled);
            gles.Disable(name);
        }
        old_capabilities
    };
    let old_matrix_mode: GLenum = get_int(gles, gles11::MATRIX_MODE) as _;
    // Guest matrix stacks may already be full. A failed Push followed by
    // LoadIdentity and Pop destroys guest state on shallow native ES stacks.
    // Preserve the tops without changing stack depth. Texture unit state
    // is already snapshotted above.
    let modelview_top: [GLfloat; 16] = get_floats(gles, gles11::MODELVIEW_MATRIX);
    let projection_top: [GLfloat; 16] = get_floats(gles, gles11::PROJECTION_MATRIX);
    for mode in [gles11::MODELVIEW, gles11::PROJECTION, gles11::TEXTURE] {
        gles.MatrixMode(mode);
        gles.LoadIdentity();
    }
    let old_color: [GLfloat; 4] = get_floats(gles, gles11::CURRENT_COLOR);
    gles.Color4f(1.0, 1.0, 1.0, 1.0);

    // Back up other things that will be modified while drawing.
    let old_viewport: (GLint, GLint, GLsizei, GLsizei) = {
        let [x, y, width, height] = get_ints(gles, gles11::VIEWPORT);
        (x, y, width as _, height as _)
    };
    let old_clear_color: [GLfloat; 4] = get_floats(gles, gles11::COLOR_CLEAR_VALUE);
    let old_array_buffer: GLuint = get_int(gles, gles11::ARRAY_BUFFER_BINDING) as _;
    let old_vertex_array_binding: GLuint = get_int(gles, gles11::VERTEX_ARRAY_BUFFER_BINDING) as _;
    let old_vertex_array_size: GLint = get_int(gles, gles11::VERTEX_ARRAY_SIZE);
    let old_vertex_array_type: GLenum = get_int(gles, gles11::VERTEX_ARRAY_TYPE) as _;
    let old_vertex_array_stride: GLsizei = get_int(gles, gles11::VERTEX_ARRAY_STRIDE) as _;
    let old_vertex_array_pointer = get_ptr(gles, gles11::VERTEX_ARRAY_POINTER);
    let old_tex_coord_array_binding: GLuint =
        get_int(gles, gles11::TEXTURE_COORD_ARRAY_BUFFER_BINDING) as _;
    let old_tex_coord_array_size: GLint = get_int(gles, gles11::TEXTURE_COORD_ARRAY_SIZE);
    let old_tex_coord_array_type: GLenum = get_int(gles, gles11::TEXTURE_COORD_ARRAY_TYPE) as _;
    let old_tex_coord_array_stride: GLsizei =
        get_int(gles, gles11::TEXTURE_COORD_ARRAY_STRIDE) as _;
    let old_tex_coord_array_pointer = get_ptr(gles, gles11::TEXTURE_COORD_ARRAY_POINTER);
    let old_blend_sfactor: GLenum = get_int(gles, gles11::BLEND_SRC) as _;
    let old_blend_dfactor: GLenum = get_int(gles, gles11::BLEND_DST) as _;

    let old_tex_env_mode = get_tex_env_int(gles, gles11::TEXTURE_ENV, gles11::TEXTURE_ENV_MODE);
    // if the mode is REPLACE, we don't have to reset the other texture
    // environment values
    let tex_env_mode_arr = [gles11::REPLACE; 1];
    gles.TexEnviv(
        gles11::TEXTURE_ENV,
        gles11::TEXTURE_ENV_MODE,
        tex_env_mode_arr.as_ptr().cast(),
    );

    // On iOS, framebuffer 0 (bound implicitly by DeleteFramebuffersOES above)
    // is not a real on-screen framebuffer the way it is on desktop GL: SDL
    // gives this context its own dedicated FBO for its view, captured in
    // drawable_framebuffer when the context was created (see initWithAPI:
    // above). Rebind it here so the quad below actually lands somewhere
    // visible instead of an incomplete/unbound framebuffer.
    if cfg!(target_os = "ios") {
        gles.BindFramebufferOES(gles11::FRAMEBUFFER_OES, drawable_framebuffer);
    }

    // Draw the quad
    let mut draw_quad = || {
        present_frame(
            gles,
            viewport,
            rotation_matrix,
            virtual_cursor_visible_at,
            home_button,
            Some(&TextureCoordinates::normalized(
                render_width as _,
                render_height as _,
                texture_width,
                texture_height,
                current_rotation,
            )),
        );
    };
    #[cfg(windows)]
    if programmable {
        super::gles_guest::probe::with_fixed_quad(draw_quad);
    } else {
        draw_quad();
    }
    #[cfg(not(windows))]
    draw_quad();

    #[cfg(windows)]
    if env.options.display_trace && env.options.test_es2 { super::trace_window_pair(gles, viewport, true); }
    #[cfg(all(test,windows))]
    phase1_gl::sample(gles, viewport);
    gles.ColorMask(mask[0], mask[1], mask[2], mask[3]);
    // Clean up the texture
    gles.DeleteTextures(1, &texture);

    // Restore all the state saved before rendering
    for (&is_enabled, info) in old_arrays.iter().zip(gles1_on_gl2::ARRAYS.iter()) {
        match is_enabled {
            gles11::TRUE => gles.EnableClientState(info.name),
            gles11::FALSE => gles.DisableClientState(info.name),
            _ => unreachable!(),
        }
    }
    for (&is_enabled, &name) in old_capabilities
        .iter()
        .zip(gles1_on_gl2::CAPABILITIES.iter())
    {
        match is_enabled {
            gles11::TRUE => gles.Enable(name),
            gles11::FALSE => gles.Disable(name),
            _ => unreachable!(),
        }
    }
    gles.MatrixMode(gles11::MODELVIEW);
    gles.LoadMatrixf(modelview_top.as_ptr());
    gles.MatrixMode(gles11::PROJECTION);
    gles.LoadMatrixf(projection_top.as_ptr());
    gles.MatrixMode(gles11::TEXTURE);
    gles.LoadMatrixf(texture_units[0].matrix.as_ptr());
    gles.MatrixMode(old_matrix_mode);
    gles.Color4f(old_color[0], old_color[1], old_color[2], old_color[3]);
    gles.Viewport(
        old_viewport.0,
        old_viewport.1,
        old_viewport.2,
        old_viewport.3,
    );
    gles.ClearColor(
        old_clear_color[0],
        old_clear_color[1],
        old_clear_color[2],
        old_clear_color[3],
    );
    // GL_ARRAY_BUFFER is implicitly used by the Pointer functions but is also
    // an independent binding.
    gles.BindBuffer(gles11::ARRAY_BUFFER, old_vertex_array_binding);
    gles.VertexPointer(
        old_vertex_array_size,
        old_vertex_array_type,
        old_vertex_array_stride,
        old_vertex_array_pointer,
    );
    gles.BindBuffer(gles11::ARRAY_BUFFER, old_tex_coord_array_binding);
    gles.TexCoordPointer(
        old_tex_coord_array_size,
        old_tex_coord_array_type,
        old_tex_coord_array_stride,
        old_tex_coord_array_pointer,
    );
    gles.BindBuffer(gles11::ARRAY_BUFFER, old_array_buffer);
    gles.BlendFunc(old_blend_sfactor, old_blend_dfactor);

    let old_tex_env_mode_arr = [old_tex_env_mode; 1];
    gles.TexEnviv(
        gles11::TEXTURE_ENV,
        gles11::TEXTURE_ENV_MODE,
        old_tex_env_mode_arr.as_ptr().cast(),
    );

    std::mem::drop(gles_boxed);

    // SDL2's documentation warns 0 should be bound to the draw framebuffer
    // when swapping the window, so this is the perfect moment.
    env.window.as_mut().unwrap().swap_game_frame(true);

    let mut gles_boxed = gles_ctx.make_current(env.window.as_mut().unwrap());
    let gles = gles_boxed.as_mut();

    // Restore the other bindings and every per-unit GLES1 state value. The
    // presenter must be state-neutral even when the guest leaves split active
    // server/client selectors or uses nonzero units.
    for (index, state) in texture_units.iter().enumerate() {
        let unit = gles11::TEXTURE0 + index as GLenum;
        gles.ActiveTexture(unit);
        if state.texture_2d_enabled {
            gles.Enable(gles11::TEXTURE_2D);
        } else {
            gles.Disable(gles11::TEXTURE_2D);
        }
        gles.BindTexture(gles11::TEXTURE_2D, state.binding);
        gles.MatrixMode(gles11::TEXTURE);
        gles.LoadMatrixf(state.matrix.as_ptr());
        let mode = [state.env_mode];
        gles.TexEnviv(gles11::TEXTURE_ENV, gles11::TEXTURE_ENV_MODE, mode.as_ptr());
        gles.TexEnvfv(
            gles11::TEXTURE_ENV,
            gles11::TEXTURE_ENV_COLOR,
            state.env_color.as_ptr(),
        );

        gles.ClientActiveTexture(unit);
        if state.texcoord_enabled {
            gles.EnableClientState(gles11::TEXTURE_COORD_ARRAY);
        } else {
            gles.DisableClientState(gles11::TEXTURE_COORD_ARRAY);
        }
        gles.BindBuffer(gles11::ARRAY_BUFFER, state.texcoord_binding);
        gles.TexCoordPointer(
            state.texcoord_size,
            state.texcoord_type,
            state.texcoord_stride,
            state.texcoord_pointer,
        );
    }
    gles.ActiveTexture(old_active_texture);
    gles.ClientActiveTexture(old_client_active_texture);
    gles.MatrixMode(old_matrix_mode);
    gles.BindBuffer(gles11::ARRAY_BUFFER, old_array_buffer);
    gles.BindFramebufferOES(gles11::FRAMEBUFFER_OES, old_framebuffer);
    // On iOS, SDL's swap binds its view's own renderbuffer in the current
    // context, which is the app's here, before presenting it. Apps often bind
    // their color renderbuffer once and then just call presentRenderbuffer:
    // every frame, so if it isn't rebound, every later present finds SDL's
    // renderbuffer bound, is rejected, and the screen stays black.
    gles.BindRenderbufferOES(gles11::RENDERBUFFER_OES, renderbuffer);
    std::mem::drop(gles_boxed);
    if let Some((signature, nonzero)) = frame_signature {
        env.diagnostic_campaign_event(
            "unity-frame-signature",
            "Trench Run center 4x4 RGBA readback hash/nonzero/render-size",
            [signature, nonzero, render_width as u32, render_height as u32, renderbuffer, drawable_framebuffer, current_context.to_bits(), 0],
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drawable_setup_preserves_thread_binding() {
        let receiver = id::from_bits(0x1000);
        let other = id::from_bits(0x2000);
        let unbound = None;
        assert_eq!(storage_context(&unbound, receiver), receiver);
        assert_eq!(unbound, None);
        assert_eq!(storage_context(&Some(other), receiver), other);
        assert_eq!(storage_context(&Some(receiver), receiver), receiver);
    }

    #[test]
    fn eagl_get_version_reports_opengles_one_and_accepts_null_outputs() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let major = env.mem.alloc_and_write(u32::MAX);
        let minor = env.mem.alloc_and_write(u32::MAX);

        EAGLGetVersion(&mut env, major, minor);
        assert_eq!(env.mem.read(major), 1);
        assert_eq!(env.mem.read(minor), 0);

        EAGLGetVersion(&mut env, MutPtr::null(), minor);
        EAGLGetVersion(&mut env, major, MutPtr::null());
        assert_eq!(env.mem.read(major), 1);
        assert_eq!(env.mem.read(minor), 0);
    }
}

#[cfg(test)]
#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "Live SDL window needs the macOS main thread. Covered by the Windows graphics suite."
)]
fn phase4_readback_restores_guest_packing_and_framebuffer() {
    use crate::gles::gles11_raw::*;
    let mut env = Environment::new_fake_for_test_with_thread();
    env.window = Some(Box::new(crate::window::Window::new(
        "Phase 4 - readback contract",
        None,
        None,
        &env.options,
    )));
    let mut gl = env.window.as_mut().unwrap().make_internal_gl_ctx_current();
    let g = &mut *gl;
    unsafe {
        let (mut rb, mut fb) = (0, 0);
        g.GenRenderbuffersOES(1, &mut rb);
        g.BindRenderbufferOES(RENDERBUFFER_OES, rb);
        g.RenderbufferStorageOES(RENDERBUFFER_OES, RGBA8_OES, 5, 3);
        let mut window_fb = 0;
        g.GenFramebuffersOES(1, &mut window_fb);
        g.BindFramebufferOES(FRAMEBUFFER_OES, window_fb);
        let names = super::gles_guest::FramebufferNames(window_fb);
        assert_eq!(names.guest(get_int(g, FRAMEBUFFER_BINDING_OES) as GLuint), 0);
        g.GenFramebuffersOES(1, &mut fb);
        let game = names.guest(fb);
        assert_ne!(game, 0);
        g.BindFramebufferOES(FRAMEBUFFER_OES, names.host(game).unwrap());
        assert_eq!(names.guest(get_int(g, FRAMEBUFFER_BINDING_OES) as GLuint), game);
        g.FramebufferRenderbufferOES(
            FRAMEBUFFER_OES,
            COLOR_ATTACHMENT0_OES,
            RENDERBUFFER_OES,
            rb,
        );
        assert_eq!(
            g.CheckFramebufferStatusOES(FRAMEBUFFER_OES),
            FRAMEBUFFER_COMPLETE_OES
        );
        assert_eq!(color_target(g, fb as GLint), Some((RENDERBUFFER_OES, rb)));
        assert_eq!(color_target(g, 0), None);
        let mut other = 0;
        g.GenRenderbuffersOES(1, &mut other);
        g.BindRenderbufferOES(RENDERBUFFER_OES, other);
        g.RenderbufferStorageOES(RENDERBUFFER_OES, RGBA8_OES, 5, 3);
        assert_ne!(rb, other);
        assert_eq!(color_target(g, fb as GLint), Some((RENDERBUFFER_OES, rb)));
        assert_eq!(get_int(g, RENDERBUFFER_BINDING_OES), other as i32);
        g.BindRenderbufferOES(RENDERBUFFER_OES, rb);
        g.DeleteRenderbuffersOES(1, &other);
        g.ClearColor(1.0, 0.0, 1.0, 1.0);
        g.Clear(COLOR_BUFFER_BIT);
        assert_eq!(g.GetError(), NO_ERROR);
        let mut pixels = Vec::new();
        for alignment in [8, 4, 2, 1] {
            g.PixelStorei(PACK_ALIGNMENT, alignment);
            let (data, w, h) = read_renderbuffer(g, pixels);
            assert_eq!((w, h, data.len()), (5, 3, 60));
            assert!(data.chunks_exact(4).all(|px| px == [255, 0, 255, 255]));
            assert_eq!(get_int(g, FRAMEBUFFER_BINDING_OES), fb as i32);
            assert_eq!(get_int(g, RENDERBUFFER_BINDING_OES), rb as i32);
            assert_eq!(get_int(g, PACK_ALIGNMENT), alignment);
            assert_eq!(g.GetError(), NO_ERROR);
            pixels = data;
        }
        g.DeleteFramebuffersOES(1, &names.host(game).unwrap());
        assert_eq!(g.IsFramebufferOES(fb), FALSE);
        assert_eq!(g.IsFramebufferOES(window_fb), TRUE);
        g.DeleteFramebuffersOES(1, &window_fb);
        g.DeleteRenderbuffersOES(1, &rb);
    }
}

#[cfg(all(test,windows))]
#[path="phase1_gl.rs"]
mod phase1_gl;

// Shared texture metadata is independent of the framebuffer and viewport.
#[derive(Default)]
pub(super) struct DrawTexture {
    pub pvrtc: HashMap<(GLenum, GLint), (GLenum, GLsizei, GLsizei)>,
    pub size: [GLsizei;2],
    pub crop: [GLint;4],
}

impl DrawTexture {
    fn coords(&self) -> [f32;8] {
        let [x,y,w,h]=self.crop.map(|v|v as f32);
        let [tw,th]=self.size.map(|v|v.max(1) as f32);
        [x/tw,y/th,(x+w)/tw,y/th,x/tw,(y+h)/th,(x+w)/tw,(y+h)/th]
    }
}

#[test]
fn draw_texture_negative_crop_and_default() {
    assert_eq!(DrawTexture::default().coords(), [0.;8]);
    let t=DrawTexture{size:[128,64],crop:[32,64,64,-32],..Default::default()};
    assert_eq!(t.coords(),[0.25,1.,0.75,1.,0.25,0.5,0.75,0.5]);
}

// Draw into the current viewport using window coordinates. Keep fragment
// operations (including scissor, blending and depth test) under guest control.
pub(super) unsafe fn draw_texture(g:&mut dyn GLES, textures:&HashMap<GLuint,DrawTexture>, rect:[f32;5]) {
    use gles11::*;
    let [x,y,z,w,h]=rect;
    let [vx,vy,vw,vh]=get_ints(g,VIEWPORT);
    if vw<=0 || vh<=0 || w<=0. || h<=0. {return}
    let left=2.*(x-vx as f32)/vw as f32-1.;
    let bottom=2.*(y-vy as f32)/vh as f32-1.;
    let right=left+2.*w/vw as f32;
    let top=bottom+2.*h/vh as f32;
    let z=z.clamp(0.,1.)*2.-1.;
    let points=[left,bottom,z,right,bottom,z,left,top,z,right,top,z];
    let active=get_int(g,ACTIVE_TEXTURE);
    let client=get_int(g,CLIENT_ACTIVE_TEXTURE);
    let buffer=get_int(g,ARRAY_BUFFER_BINDING);
    let mode=get_int(g,MATRIX_MODE);
    let mv=get_floats::<16>(g,MODELVIEW_MATRIX);
    let pr=get_floats::<16>(g,PROJECTION_MATRIX);
    let vertex=(get_int(g,VERTEX_ARRAY_BUFFER_BINDING),get_int(g,VERTEX_ARRAY_SIZE),
        get_int(g,VERTEX_ARRAY_TYPE),get_int(g,VERTEX_ARRAY_STRIDE),get_ptr(g,VERTEX_ARRAY_POINTER));
    let arrays=[VERTEX_ARRAY,NORMAL_ARRAY,COLOR_ARRAY].map(|a|(a,get_bool(g,a)));
    let caps=[CULL_FACE,LIGHTING,FOG,POLYGON_OFFSET_FILL].map(|a|(a,g.IsEnabled(a)!=FALSE));
    for (cap,on) in caps {if on {g.Disable(cap)}}
    g.DisableClientState(COLOR_ARRAY);
    g.DisableClientState(NORMAL_ARRAY);
    g.EnableClientState(VERTEX_ARRAY);
    g.BindBuffer(ARRAY_BUFFER,0);
    g.VertexPointer(3,FLOAT,0,points.as_ptr().cast());
    g.MatrixMode(MODELVIEW);g.LoadIdentity();
    g.MatrixMode(PROJECTION);g.LoadIdentity();
    g.MatrixMode(TEXTURE);
    let mut units=Vec::new();
    for i in 0..get_int(g,MAX_TEXTURE_UNITS) {
        let u=TEXTURE0+i as GLenum;
        g.ActiveTexture(u);
        g.ClientActiveTexture(u);
        let on=get_bool(g,TEXTURE_COORD_ARRAY);
        let saved=if g.IsEnabled(TEXTURE_2D)!=FALSE {
            let t=get_int(g,TEXTURE_BINDING_2D) as GLuint;
            let coords=Box::new(textures.get(&t).map(DrawTexture::coords).unwrap_or_default());
            let old=(get_int(g,TEXTURE_COORD_ARRAY_BUFFER_BINDING),get_int(g,TEXTURE_COORD_ARRAY_SIZE),
                get_int(g,TEXTURE_COORD_ARRAY_TYPE),get_int(g,TEXTURE_COORD_ARRAY_STRIDE),
                get_ptr(g,TEXTURE_COORD_ARRAY_POINTER),get_floats::<16>(g,TEXTURE_MATRIX),coords);
            g.LoadIdentity();
            g.EnableClientState(TEXTURE_COORD_ARRAY);
            g.TexCoordPointer(2,FLOAT,0,old.6.as_ptr().cast());
            Some(old)
        } else {g.DisableClientState(TEXTURE_COORD_ARRAY);None};
        units.push((u,on,saved));
    }
    g.DrawArrays(TRIANGLE_STRIP,0,4);
    for (unit,on,saved) in units {
        g.ActiveTexture(unit);
        g.ClientActiveTexture(unit);
        if let Some((b,n,t,s,p,m,_coords))=saved {
            g.BindBuffer(ARRAY_BUFFER,b as _);
            g.TexCoordPointer(n,t as _,s,p);
            g.LoadMatrixf(m.as_ptr());
        }
        if on {g.EnableClientState(TEXTURE_COORD_ARRAY)}else{g.DisableClientState(TEXTURE_COORD_ARRAY)}
    }
    g.ActiveTexture(active as _);
    g.ClientActiveTexture(client as _);
    g.BindBuffer(ARRAY_BUFFER,vertex.0 as _);
    g.VertexPointer(vertex.1,vertex.2 as _,vertex.3,vertex.4);
    g.BindBuffer(ARRAY_BUFFER,buffer as _);
    for (a,on) in arrays {if on {g.EnableClientState(a)}else{g.DisableClientState(a)}}
    for (cap,on) in caps {if on {g.Enable(cap)}}
    g.MatrixMode(MODELVIEW);g.LoadMatrixf(mv.as_ptr());
    g.MatrixMode(PROJECTION);g.LoadMatrixf(pr.as_ptr());
    g.MatrixMode(mode as _);
}
