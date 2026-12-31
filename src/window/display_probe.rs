//! Isolated display contract. No game is running and no guest graphics state is touched.
//! The same sequence can run in a dedicated development build and a Windows test.
use super::*;
use crate::gles::{gles11_raw as gl, present::TextureCoordinates};
use DeviceOrientation::*;

const RED: [u8; 4] = [255, 0, 0, 255];
const GREEN: [u8; 4] = [0, 255, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];
const WHITE: [u8; 4] = [255; 4];

unsafe fn texture(g: &mut dyn GLES, size: i32, data: *const u8) -> u32 {
    let mut id = 0;
    g.GenTextures(1, &mut id);
    g.BindTexture(gl::TEXTURE_2D, id);
    for key in [gl::TEXTURE_MIN_FILTER, gl::TEXTURE_MAG_FILTER] {
        g.TexParameteri(gl::TEXTURE_2D, key, gl::NEAREST as _);
    }
    g.TexImage2D(
        gl::TEXTURE_2D,
        0,
        gl::RGBA as _,
        size,
        size,
        0,
        gl::RGBA,
        gl::UNSIGNED_BYTE,
        data.cast(),
    );
    id
}

unsafe fn target(g: &mut dyn GLES) -> u32 {
    let tex = texture(g, 16, std::ptr::null());
    let mut fb = 0;
    g.GenFramebuffersOES(1, &mut fb);
    g.BindFramebufferOES(gl::FRAMEBUFFER_OES, fb);
    g.FramebufferTexture2DOES(
        gl::FRAMEBUFFER_OES,
        gl::COLOR_ATTACHMENT0_OES,
        gl::TEXTURE_2D,
        tex,
        0,
    );
    assert_ne!(fb, 0);
    assert_eq!(
        g.CheckFramebufferStatusOES(gl::FRAMEBUFFER_OES),
        gl::FRAMEBUFFER_COMPLETE_OES
    );
    g.ClearColor(0., 0., 0., 1.);
    g.Clear(gl::COLOR_BUFFER_BIT);
    assert_eq!(g.GetError(), gl::NO_ERROR);
    fb
}

unsafe fn corners(g: &mut dyn GLES, fb: u32) -> [[u8; 4]; 4] {
    g.BindFramebufferOES(gl::FRAMEBUFFER_OES, fb);
    let mut pixels = [[0; 4]; 4];
    for ((x, y), p) in [(2, 2), (13, 2), (2, 13), (13, 13)]
        .into_iter()
        .zip(&mut pixels)
    {
        g.ReadPixels(
            x,
            y,
            1,
            1,
            gl::RGBA,
            gl::UNSIGNED_BYTE,
            p.as_mut_ptr().cast(),
        );
    }
    assert_eq!(g.GetError(), gl::NO_ERROR);
    pixels
}

unsafe fn draw(g: &mut dyn GLES, fb: u32, src: u32, direction: DeviceOrientation) {
    g.BindFramebufferOES(gl::FRAMEBUFFER_OES, fb);
    g.BindTexture(gl::TEXTURE_2D, src);
    g.Enable(gl::TEXTURE_2D);
    present_frame(
        g,
        (0, 0, 16, 16),
        Matrix::<2>::identity(),
        None,
        None,
        Some(&TextureCoordinates::normalized(2, 2, 2, 2, direction)),
    );
    g.DisableClientState(gl::VERTEX_ARRAY);
    g.DisableClientState(gl::TEXTURE_COORD_ARRAY);
}

// The extra targets and textures die with this test-only window and its contexts.
pub(crate) fn run(options: &Options) {
    let mut w = Window::new("iDared display self-test", None, None, options);
    echo!("display-probe start version=1");
    let mut primary = create_gles1_ctx_no_parent_stack(&mut w, options);
    let (owned, wrong, empty, pattern);
    unsafe {
        let mut g = w.make_internal_gl_ctx_current();
        owned = target(&mut *g);
        wrong = target(&mut *g);
        let mut id = 0;
        g.GenFramebuffersOES(1, &mut id);
        empty = id;
        let pixels = [RED, GREEN, BLUE, WHITE];
        pattern = texture(&mut *g, 2, pixels.as_ptr().cast());
    }
    let (outside, guest_screen, guest_pattern);
    unsafe {
        let mut g = primary.make_current(&mut w);
        let mut fb = 0;
        g.GetIntegerv(gl::FRAMEBUFFER_BINDING_OES, &mut fb);
        guest_screen = fb as u32;
        let pixels = [RED, GREEN, BLUE, WHITE];
        guest_pattern = texture(&mut *g, 2, pixels.as_ptr().cast());
        outside = target(&mut *g);
        g.ClearColor(0., 1., 0., 1.);
        g.Clear(gl::COLOR_BUFFER_BIT);
        assert_eq!(g.GetError(), gl::NO_ERROR);
    }
    w.set_share_with_current_context(true);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        create_gles1_ctx_no_parent_stack(&mut w, options)
    }));
    w.set_share_with_current_context(false);
    let mut loader = result.unwrap_or_else(|e| std::panic::resume_unwind(e));
    let second;
    unsafe {
        let mut g = loader.make_current(&mut w);
        second = target(&mut *g);
        g.ClearColor(0., 0., 1., 1.);
        g.Clear(gl::COLOR_BUFFER_BIT);
        assert_eq!(g.GetError(), gl::NO_ERROR);
    }
    unsafe {
        let mut g = w.make_internal_gl_ctx_current();
        // Negative control 1. The driver only reports the error on a later check.
        g.BindFramebufferOES(gl::FRAMEBUFFER_OES, empty);
        assert_ne!(
            g.CheckFramebufferStatusOES(gl::FRAMEBUFFER_OES),
            gl::FRAMEBUFFER_COMPLETE_OES
        );
        assert_eq!(g.GetError(), gl::NO_ERROR);
        g.Clear(gl::COLOR_BUFFER_BIT);
        g.BindFramebufferOES(gl::FRAMEBUFFER_OES, owned);
        assert_eq!(
            g.CheckFramebufferStatusOES(gl::FRAMEBUFFER_OES),
            gl::FRAMEBUFFER_COMPLETE_OES
        );
        assert_eq!(g.GetError(), 0x506);
        assert_eq!(g.GetError(), gl::NO_ERROR);
        // Negative control 2. A stale window target can also be complete but wrong.
        draw(&mut *g, wrong, pattern, Portrait);
        assert_eq!(corners(&mut *g, wrong), [RED, GREEN, BLUE, WHITE]);
        assert_eq!(corners(&mut *g, owned), [[0, 0, 0, 255]; 4]);
        echo!("display-probe negatives late=0x506 current=complete silent_wrong_target=detected");
    }
    for (orientation, expected) in [
        (Portrait, [RED, GREEN, BLUE, WHITE]),
        (LandscapeLeft, [BLUE, RED, WHITE, GREEN]),
        (LandscapeRight, [GREEN, WHITE, RED, BLUE]),
        (PortraitUpsideDown, [WHITE, BLUE, GREEN, RED]),
        (Portrait, [RED, GREEN, BLUE, WHITE]),
    ] {
        unsafe {
            assert_eq!(
                corners(&mut *primary.make_current(&mut w), outside),
                [GREEN; 4]
            );
            assert_eq!(
                corners(&mut *loader.make_current(&mut w), second),
                [BLUE; 4]
            );
            let mut g = w.make_internal_gl_ctx_current();
            let fb = choose_screen_target(Some(owned), wrong);
            draw(&mut *g, fb, pattern, orientation);
            let actual = corners(&mut *g, owned);
            assert_eq!(actual, expected);
            echo!("display-probe pass rotation={orientation:?} corners={actual:?}");
        }
    }
    // Read the real back buffer before each swap. Contents after a swap
    // need not survive. These checks do not claim to see the panel itself.
    let screen = w.internal_ctx_default_framebuffer();
    for n in 0..2 {
        unsafe {
            let mut g = primary.make_current(&mut w);
            draw(&mut *g, guest_screen, guest_pattern, Portrait);
            assert_eq!(corners(&mut *g, guest_screen), [RED, GREEN, BLUE, WHITE]);
        }
        w.note_display("probe-guest", Some(true));
        w.swap_window();
        unsafe {
            let mut g = w.make_internal_gl_ctx_current();
            draw(&mut *g, screen, pattern, Portrait);
            assert_eq!(corners(&mut *g, screen), [RED, GREEN, BLUE, WHITE]);
        }
        w.note_display("probe-internal", Some(false));
        w.swap_window();
        echo!("display-probe swap-pair={n} pass");
    }
    // Return to the compositor before releasing either synthetic guest.
    drop(loader);
    drop(primary);
    echo!("display-probe complete contexts=3 passes=5 negatives=2");
}

#[cfg(all(test, windows))]
#[test]
fn phase25_launch_image_preserves_all_four_corners_after_rotation() {
    let mut w = Window::new("iDared launch image", None, None, &Options::default());
    let mut g = w.make_internal_gl_ctx_current();
    unsafe {
        let fb = target(&mut *g);
        // Top left/right then bottom left/right, as uploaded by display_splash.
        let pixels = [RED, GREEN, BLUE, WHITE];
        let pattern = texture(&mut *g, 2, pixels.as_ptr().cast());
        for key in [gl::TEXTURE_WRAP_S, gl::TEXTURE_WRAP_T] {
            g.TexParameteri(gl::TEXTURE_2D, key, gl::CLAMP_TO_EDGE as _);
        }
        for (direction, expected) in [
            (Portrait, [BLUE, WHITE, RED, GREEN]),
            (LandscapeLeft, [RED, BLUE, GREEN, WHITE]),
            (LandscapeRight, [WHITE, GREEN, BLUE, RED]),
            (PortraitUpsideDown, [GREEN, RED, WHITE, BLUE]),
        ] {
            g.BindFramebufferOES(gl::FRAMEBUFFER_OES, fb);
            g.BindTexture(gl::TEXTURE_2D, pattern);
            present_frame(
                &mut *g,
                (0, 0, 16, 16),
                Matrix::identity(),
                None,
                None,
                Some(&TextureCoordinates::launch_image(direction)),
            );
            assert_eq!(corners(&mut *g, fb), expected);
        }
    }
}

#[cfg(all(test, windows))]
#[test]
fn phase18_multi_context_pixels_and_stale_target_controls() {
    let mut options = Options::default();
    options.display_trace = true;
    run(&options);
}

#[cfg(all(test, windows))]
#[test]
fn phase18_real_window_landscape_tap_and_portrait_restore() {
    let options = Options::default();
    let mut w = Window::new("iDared orientation and input", None, None, &options);
    for (orientation, size, expected) in [
        (Portrait, (320, 480), (80., 120.)),
        (LandscapeLeft, (480, 320), (240., 120.)),
        (LandscapeRight, (480, 320), (80., 360.)),
        (PortraitUpsideDown, (320, 480), (240., 360.)),
        (Portrait, (320, 480), (80., 120.)),
    ] {
        w.rotate_device(orientation);
        assert_eq!(w.window.drawable_size(), size);
        let (x, y, width, height) = w.viewport();
        assert_eq!((width, height), size);
        let p = (x as f32 + width as f32 / 4., y as f32 + height as f32 / 4.);
        assert_eq!(transform_input_coords(&w, p, false), expected);
        let center = (x as f32 + width as f32 / 2., y as f32 + height as f32 / 2.);
        assert_eq!(transform_input_coords(&w, center, false), (160., 240.));
    }
}

#[cfg(all(test, windows))]
#[test]
fn phase18_flat_is_a_shading_mode_and_invalid_enable() {
    let options = Options::default();
    let mut w = Window::new("iDared invalid capability", None, None, &options);
    let mut g = w.make_internal_gl_ctx_current();
    unsafe {
        g.ShadeModel(gl::SMOOTH);
        assert_eq!(g.GetError(), gl::NO_ERROR);
        g.Enable(gl::FLAT);
        assert_eq!(g.GetError(), gl::INVALID_ENUM);
        assert_eq!(g.GetError(), gl::NO_ERROR);
        let mut mode = 0;
        g.GetIntegerv(gl::SHADE_MODEL, &mut mode);
        assert_eq!(mode as u32, gl::SMOOTH);
        g.ShadeModel(gl::FLAT);
        g.Disable(gl::FLAT);
        assert_eq!(g.GetError(), gl::INVALID_ENUM);
        g.GetIntegerv(gl::SHADE_MODEL, &mut mode);
        assert_eq!(mode as u32, gl::FLAT);
        assert_eq!(g.GetError(), gl::NO_ERROR);
    }
}

// Short per-window labels. Zero means unavailable. The labels describe
// pointer equality within a handoff, never lifetimes across deallocation.
#[derive(Default)]
pub(super) struct DisplayIds(Vec<usize>);
impl DisplayIds {
    pub(super) fn tag(&mut self, raw: usize) -> usize {
        if raw == 0 {
            return 0;
        }
        if let Some(i) = self.0.iter().position(|&v| v == raw) {
            return i + 1;
        }
        if self.0.len() >= 64 {
            return 0;
        }
        self.0.push(raw);
        self.0.len()
    }
}

// The pinned SDL UIKit implementation uses an SDLEAGLContext with a strong
// sdlView property. Never force the controller to load a view for diagnostics.
// Called synchronously on the window thread with SDL's borrowed objects.
#[cfg(target_os = "ios")]
pub(super) unsafe fn native_views(context: HostObjcId, window: HostObjcId) -> (usize, usize) {
    use std::os::raw::c_char;
    #[link(name = "objc")]
    extern "C" {
        fn sel_registerName(name: *const c_char) -> HostObjcId;
        fn objc_msgSend();
    }
    let send: unsafe extern "C" fn(HostObjcId, HostObjcId) -> HostObjcId =
        std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
    let responds: unsafe extern "C" fn(HostObjcId, HostObjcId, HostObjcId) -> bool =
        std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
    let get = |receiver: HostObjcId, name: &'static [u8]| {
        let prop = sel_registerName(name.as_ptr().cast());
        if !receiver.is_null()
            && responds(
                receiver,
                sel_registerName(b"respondsToSelector:\0".as_ptr().cast()),
                prop,
            )
        {
            send(receiver, prop)
        } else {
            std::ptr::null_mut()
        }
    };
    let controller = get(window, b"rootViewController\0");
    (
        get(context, b"sdlView\0") as usize,
        get(controller, b"viewIfLoaded\0") as usize,
    )
}

#[cfg(any(test, target_os = "ios"))]
pub(super) fn compositor_presented(compositor: usize, swapped: usize) -> bool {
    compositor != 0 && compositor == swapped
}

#[test]
fn protect_composed_startup_frames_until_a_direct_swap() {
    // Artwork, then a UIKit frame with no remaining splash pixels, then
    // a game GL frame. The first two are owned by the compositor.
    let frames = [1, 1, 3].map(|owner| compositor_presented(1, owner));
    assert_eq!(frames, [true, true, false]);
    assert!(!compositor_presented(0, 0));
}

// Only restore a view owned by the window's compositor when
// first attachment of a *different* context displaced that exact view.
#[cfg(any(test, target_os = "ios"))]
pub(super) fn displaced_art(before: (usize, usize), after: (usize, usize)) -> bool {
    before.0 != 0 && before.0 == before.1 && after.0 != 0
        && after.0 == after.1 && before.0 != after.0
}

#[test]
fn only_restore_an_actually_displaced_launch_view() {
    assert!(displaced_art((2, 2), (3, 3)));
    for pair in [((2,2),(3,2)), ((0,0),(3,3)), ((2,2),(2,2)), ((2,2),(3,4)), ((1,2),(3,3))] {
        assert!(!displaced_art(pair.0, pair.1));
    }
}

#[cfg(target_os = "ios")]
pub(super) unsafe fn restore_art_view(view: usize) -> bool {
    use std::os::raw::c_char;
    #[link(name = "objc")]
    extern "C" {
        fn sel_registerName(name: *const c_char) -> HostObjcId;
        fn objc_msgSend();
    }
    let responds: unsafe extern "C" fn(HostObjcId, HostObjcId, HostObjcId) -> bool =
        std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
    let present: unsafe extern "C" fn(HostObjcId, HostObjcId) =
        std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
    let selector = sel_registerName(b"presentAsWindowView\0".as_ptr().cast());
    let view = view as HostObjcId;
    if view.is_null() || !responds(view, sel_registerName(b"respondsToSelector:\0".as_ptr().cast()), selector) {
        return false;
    }
    present(view, selector);
    true
}

#[test]
fn phase18_display_labels_and_options_are_bounded_and_independent() {
    let mut ids = DisplayIds::default();
    assert_eq!(ids.tag(0), 0);
    for i in 1..=64 {
        assert_eq!(ids.tag(1234 + i), i);
    }
    assert_eq!(ids.tag(9234), 0);
    assert_eq!(ids.tag(1236), 2);
    let mut o = Options::default();
    assert!(!o.display_trace && !o.display_self_test);
    assert_eq!(o.parse_argument("--display-trace"), Ok(true));
    assert!(o.display_trace && !o.display_self_test);
    assert_eq!(o.parse_argument("--display-self-test"), Ok(true));
    assert!(o.display_self_test);
}
