use super::*;
use crate::objc::msg_class;
use gles11::*;
use std::cell::Cell;
thread_local! {static PIXELS:Cell<[[u8;4];2]>=const{Cell::new([[0;4];2])};}
pub(super) unsafe fn sample(g: &mut dyn GLES, (x, y, w, h): (u32, u32, u32, u32)) {
    let mut pair = [[0u8; 4]; 2];
    for (i, px) in pair.iter_mut().enumerate() {
        g.ReadPixels(
            (x + w * (1 + 2 * i as u32) / 4) as _,
            (y + h / 2) as _,
            1,
            1,
            RGBA,
            UNSIGNED_BYTE,
            px.as_mut_ptr().cast(),
        );
    }
    PIXELS.set(pair);
}
#[test]
fn phase1_gl_present_preserves_pixels_and_state() {
    exercise_present(false);
}

#[test]
fn phase14_readback_then_direct_present_preserves_guest_state() {
    exercise_present(true);
}

fn exercise_present(read_back: bool) {
    let mut e = Environment::new_fake_for_test_with_thread();
    e.bundle.set_fake_identity_for_test();
    let env = &mut e;
    env.window = Some(Box::new(crate::window::Window::new(
        "Phase1 - synthetic GLES",
        None,
        None,
        &env.options,
    )));
    let ctx: id = msg_class![env;EAGLContext alloc];
    let gl =
        crate::gles::create_gles1_ctx_no_parent_stack(env.window.as_mut().unwrap(), &env.options);
    env.objc.borrow_mut::<EAGLContextHostObject>(ctx).gles_ctx = Some(gl);
    let ok: bool = msg_class![env; EAGLContext setCurrentContext:ctx];
    assert!(ok);
    unsafe {
        let mut fb = 0;
        let mut rb = 0;
        let mut tex = 0;
        let mut results = vec![];
        let coords = [0.5f32; 12];
        for case in 0..4 {
            let mut b = super::super::get_thread_context(
                &mut env.framework_state.opengles,
                &mut env.objc,
                env.current_thread,
            )
            .make_current(env.window.as_mut().unwrap());
            let g = b.as_mut();
            let n = get_int(g, MAX_TEXTURE_UNITS);
            assert!(n >= 2);
            if case == 0 {
                let mut vao = 0;
                g.GenVertexArraysOES(1, &mut vao);
                assert_ne!(vao, 0);
                g.BindVertexArrayOES(vao);
                assert_eq!(g.IsVertexArrayOES(vao), TRUE);
                g.EnableClientState(VERTEX_ARRAY);
                g.BindVertexArrayOES(0);
                assert!(!get_bool(g, VERTEX_ARRAY));
                g.BindVertexArrayOES(vao);
                assert!(get_bool(g, VERTEX_ARRAY));
                g.BindVertexArrayOES(0);
                g.DeleteVertexArraysOES(1, &vao);
                assert_eq!(g.IsVertexArrayOES(vao), FALSE);
                assert_eq!(g.GetError(), 0);
                g.GenFramebuffersOES(1, &mut fb);
                g.BindFramebufferOES(FRAMEBUFFER_OES, fb);
                g.GenRenderbuffersOES(1, &mut rb);
                g.BindRenderbufferOES(RENDERBUFFER_OES, rb);
                g.RenderbufferStorageOES(RENDERBUFFER_OES, 0x8056, 64, 64);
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
                g.GenTextures(1, &mut tex);
            }
            g.ColorMask(TRUE, TRUE, TRUE, TRUE);
            g.ClearColor(1., 0., 0., 1.);
            g.Clear(COLOR_BUFFER_BIT);
            g.Enable(SCISSOR_TEST);
            g.Scissor(32, 0, 32, 64);
            g.ClearColor(0., 1., 0., 1.);
            g.Clear(COLOR_BUFFER_BIT);
            g.Disable(SCISSOR_TEST);
            g.ActiveTexture(TEXTURE1);
            g.ClientActiveTexture(TEXTURE1);
            g.TexCoordPointer(2, FLOAT, 0, coords.as_ptr().cast());
            g.EnableClientState(TEXTURE_COORD_ARRAY);
            g.ClientActiveTexture(TEXTURE0);
            g.BindTexture(TEXTURE_2D, tex);
            let blue = [0u8, 0, 255, 255];
            g.TexImage2D(
                TEXTURE_2D,
                0,
                RGBA as _,
                1,
                1,
                0,
                RGBA,
                UNSIGNED_BYTE,
                blue.as_ptr().cast(),
            );
            g.TexParameteri(TEXTURE_2D, TEXTURE_MIN_FILTER, NEAREST as _);
            g.TexEnvi(TEXTURE_ENV, TEXTURE_ENV_MODE, REPLACE as _);
            g.MatrixMode(TEXTURE);
            g.LoadIdentity();
            g.Translatef(0.25, 0.25, 0.);
            let matrix = get_floats::<16>(g, TEXTURE_MATRIX);
            if case & 1 != 0 {
                g.Enable(TEXTURE_2D)
            } else {
                g.Disable(TEXTURE_2D)
            }
            g.BindFramebufferOES(FRAMEBUFFER_OES, 0);
            g.ClearColor(0., 0., 0., 1.);
            g.Clear(COLOR_BUFFER_BIT);
            g.BindFramebufferOES(FRAMEBUFFER_OES, fb);
            let red = if case & 2 != 0 { FALSE } else { TRUE };
            g.ColorMask(red, TRUE, TRUE, TRUE);
            if read_back {
                g.PixelStorei(PACK_ALIGNMENT, 8);
                let (pixels, w, h) = read_renderbuffer(g, Vec::new());
                assert_eq!((w, h, pixels.len()), (64, 64, 64 * 64 * 4));
                assert_eq!(&pixels[..3], &[255, 0, 0]);
                assert_eq!(&pixels[63 * 4..63 * 4 + 3], &[0, 255, 0]);
                assert_eq!(get_int(g, PACK_ALIGNMENT), 8);
                assert_eq!(get_int(g, FRAMEBUFFER_BINDING_OES), fb as i32);
            }
            assert_eq!(g.GetError(), 0);
            drop(b);
            present_renderbuffer(env, ctx);
            results.push(PIXELS.get());
            let mut b = super::super::get_thread_context(
                &mut env.framework_state.opengles,
                &mut env.objc,
                env.current_thread,
            )
            .make_current(env.window.as_mut().unwrap());
            let g = b.as_mut();
            assert_eq!(g.GetError(), 0);
            if read_back {
                assert_eq!(get_int(g, PACK_ALIGNMENT), 8);
            }
            assert_eq!(get_int(g, ACTIVE_TEXTURE), TEXTURE1 as i32);
            assert_eq!(get_int(g, CLIENT_ACTIVE_TEXTURE), TEXTURE0 as i32);
            assert_eq!(get_int(g, TEXTURE_BINDING_2D), tex as i32);
            assert_eq!(get_int(g, FRAMEBUFFER_BINDING_OES), fb as i32);
            assert_eq!(get_int(g, RENDERBUFFER_BINDING_OES), rb as i32);
            assert_eq!(get_floats::<16>(g, TEXTURE_MATRIX), matrix);
            assert_eq!(g.IsEnabled(TEXTURE_2D) != FALSE, case & 1 != 0);
            let mut mask = [0; 4];
            g.GetBooleanv(COLOR_WRITEMASK, mask.as_mut_ptr());
            assert_eq!(mask, [red, TRUE, TRUE, TRUE]);
            g.ClientActiveTexture(TEXTURE1);
            assert!(get_bool(g, TEXTURE_COORD_ARRAY));
            assert_eq!(
                get_ptr(g, TEXTURE_COORD_ARRAY_POINTER) as usize,
                coords.as_ptr() as usize
            );
            g.ClientActiveTexture(TEXTURE0);
            // A subsequent guest clear must still obey its red mask.
            g.ClearColor(0., 0., 1., 1.);
            g.Clear(COLOR_BUFFER_BIT);
            sample(g, (0, 0, 64, 64));
            assert_eq!(
                PIXELS.get()[0],
                [if red == TRUE { 0 } else { 255 }, 0, 255, 255]
            );
        }
        eprintln!("phase1 normal, texture, mask, both: {results:?}");
        for pair in results {
            assert_eq!(&pair[0][..3], &[255, 0, 0]);
            assert_eq!(&pair[1][..3], &[0, 255, 0]);
        }
    }
}
