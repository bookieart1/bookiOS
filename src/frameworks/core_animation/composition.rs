/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! The implementation of layer compositing.
//!
//! This is completely original; I don't think Apple document how this works and
//! I haven't attempted to reverse-engineer the details. As such, it probably
//! diverges wildly from what the real iPhone OS does.
#![allow(clippy::zero_ptr)] // alas, as you know, opengl

use super::ca_eagl_layer::find_fullscreen_eagl_layer;
use super::ca_layer::{CALayerHostObject, ContentsGravity};
use crate::frameworks::core_animation::animation;
use crate::frameworks::core_graphics::cg_color::CGColorHostObject;
use crate::frameworks::core_graphics::{cg_bitmap_context, cg_image, CGFloat, CGRect};
use crate::gles::gles11_raw as gles11; // constants only
use crate::gles::gles11_raw::types::*;
use crate::gles::present::{present_frame, FpsCounter, TextureCoordinates};
use crate::gles::util::to_pot_texture_dim;
use crate::gles::GLES; // constants only
use crate::image::Image;
use crate::matrix::Matrix;
use crate::mem::SafeWrite;
use crate::objc::{id, msg, msg_class, nil, ObjC};
use crate::Environment;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct State {
    /// The texture, its framebuffer, and the texture's size.
    texture_framebuffer: Option<(GLuint, GLuint, (u32, u32))>,
    recomposite_next: Option<Instant>,
    fps_counter: Option<FpsCounter>,
    misc_gl_objects: Option<MiscGlObjects>,
    input_diagnostic_remaining: u8,
    input_diagnostic_emitted: u8,
    startup_presentation_attempts: u16,
    startup_frame_presented: bool,
    focused_gl_frames: u8,
}

impl State {
    pub(super) fn request_input_diagnostic_capture(&mut self) {
        const TOTAL_BUDGET: u8 = 24;
        const FRAMES_PER_INPUT: u8 = 8;
        let available = TOTAL_BUDGET.saturating_sub(self.input_diagnostic_emitted);
        self.input_diagnostic_remaining = self
            .input_diagnostic_remaining
            .max(FRAMES_PER_INPUT.min(available));
    }

    fn begin_input_diagnostic_frame(&mut self) -> bool {
        if self.input_diagnostic_remaining == 0 || self.input_diagnostic_emitted >= 24 {
            return false;
        }
        self.input_diagnostic_remaining -= 1;
        self.input_diagnostic_emitted += 1;
        true
    }

    fn begin_focused_gl_frame(&mut self, bundle_identifier: Option<&str>) -> bool {
        if !matches!(
            bundle_identifier,
            Some(
                "com.robtop.magegame"
                    | "com.joystickgenerals.STActionPig"
                    | "9X8UEF6RBG.com.GrumpyFace.Wispin"
            )
        ) || self.focused_gl_frames >= 12
        {
            return false;
        }
        self.focused_gl_frames += 1;
        true
    }
}

struct MiscGlObjects {
    /// Texture containing a single rounded corner.
    rounded_corner_texture: GLuint,
    /// [BASIC_SQUARE_POINTS], used as both vertex and texture co-ords for
    /// drawing simple textured quads.
    basic_square_buffer: GLuint,
    /// [FLIPPED_SQUARE_POINTS], used as texture co-ords for some textured
    /// quads.
    #[allow(dead_code)]
    flipped_square_buffer: GLuint,
    /// 9-patch rounded corner texture co-ords (always the same).
    rounded_vertex_buffer: GLuint,
    /// 9-patch rounded corner vertex co-ords (varies with ratio of corner
    /// radius to overall rectangle size).
    rounded_tex_coord_buffer: GLuint,
    /// Index buffer for 9-patch (first 6 elements can be used for square).
    index_buffer: GLuint,
}

unsafe fn load_matrix(gles: &mut dyn GLES, matrix: Matrix<4>) {
    gles.LoadMatrixf(matrix.columns().as_ptr() as *const _);
}

unsafe fn assert_compositor_gl_clean(
    gles: &mut dyn GLES,
    _guest_gl_state: &crate::frameworks::opengles::State,
    stage: &str,
    layer: id,
) {
    let error = gles.GetError();
    let framebuffer_status = gles.CheckFramebufferStatusOES(gles11::FRAMEBUFFER_OES);
    let status_error = gles.GetError();
    if error != gles11::NO_ERROR
        || status_error != gles11::NO_ERROR
        || framebuffer_status != gles11::FRAMEBUFFER_COMPLETE_OES
    {
        // This is deliberately emitted only at the terminal internal-compositor
        // failure, not for every guest GL call. It tells the ActionPig/Forlorn/
        // Wispin investigation which compositor boundary first became invalid
        // without misattributing the error to a guessed guest call site.
        let mut framebuffer = 0;
        let mut renderbuffer = 0;
        let mut texture = 0;
        let mut active_texture = 0;
        let mut viewport = [0; 4];
        gles.GetIntegerv(gles11::FRAMEBUFFER_BINDING_OES, &mut framebuffer);
        gles.GetIntegerv(gles11::RENDERBUFFER_BINDING_OES, &mut renderbuffer);
        gles.GetIntegerv(gles11::TEXTURE_BINDING_2D, &mut texture);
        gles.GetIntegerv(gles11::ACTIVE_TEXTURE, &mut active_texture);
        gles.GetIntegerv(gles11::VIEWPORT, viewport.as_mut_ptr());
        log!(
            "Bounded internal-compositor GL diagnostic: owner=internal-compositor stage={stage:?} layer={layer:?} operation-boundary={stage:?} first_error={error:#x} framebuffer={framebuffer:#x} framebuffer_status={framebuffer_status:#x} renderbuffer={renderbuffer:#x} texture={texture:#x} active_texture={active_texture:#x} viewport={viewport:?} status_query_error={status_error:#x}"
        );
    }
    assert!(
        error == gles11::NO_ERROR
            && status_error == gles11::NO_ERROR
            && framebuffer_status == gles11::FRAMEBUFFER_COMPLETE_OES,
        "Core Animation compositor failure at stage {stage:?}, layer {layer:?}: prior GL error {error:#x}, framebuffer status {framebuffer_status:#x}, status-query GL error {status_error:#x}"
    );
}

/// For use by `NSRunLoop`: call this 60 times per second. Composites the app's
/// visible layers (i.e. UI) and presents it to the screen. Does nothing if
/// composition isn't in use or it's too soon (the latter check is skipped if
/// `force` is set to [true]).
///
/// Returns the time a recomposite is due, if any.
pub fn recomposite_if_necessary(env: &mut Environment, force: bool) -> Option<Instant> {
    let mut animation_state = animation::State::default();
    let windows = env.framework_state.uikit.ui_view.ui_window.windows.clone();
    let visible_window_count = windows
        .iter()
        .filter(|&&window| !msg![env; window isHidden])
        .count();
    if env.bundle.bundle_identifier_optional() == Some("com.turner.bringmesandwiches") {
        let state = &mut env.framework_state.core_animation.composition;
        state.startup_presentation_attempts = state.startup_presentation_attempts.saturating_add(1);
        if matches!(state.startup_presentation_attempts, 1 | 2 | 4 | 8 | 16 | 32) {
            log!(
                "Bring Me Sandwiches bounded presentation diagnostic: attempt={} windows={} visible_windows={} force={} first_frame_presented={}",
                state.startup_presentation_attempts,
                windows.len(),
                visible_window_count,
                force,
                state.startup_frame_presented
            );
        }
    }
    if visible_window_count == 0 {
        log_dbg!("No visible windows, skipping composition");
        return None;
    }

    if find_fullscreen_eagl_layer(env) != nil {
        // No composition done, EAGLContext will present directly.
        log_dbg!("Using CAEAGLLayer fast path, skipping composition");
        return None;
    }

    if env.options.print_fps {
        env.framework_state
            .core_animation
            .composition
            .fps_counter
            .get_or_insert_with(FpsCounter::start)
            .count_frame(format_args!("Core Animation compositor"));
    }

    let now = Instant::now();
    let interval = 1.0 / 60.0; // 60Hz
    let new_recomposite_next = if let Some(recomposite_next) = env
        .framework_state
        .core_animation
        .composition
        .recomposite_next
    {
        if !force && recomposite_next > now {
            log_dbg!("Not recompositing yet, wait {:?}", recomposite_next - now);
            return Some(recomposite_next);
        }

        // See NSTimer implementation for a discussion of what this does.
        let overdue_by = now.duration_since(recomposite_next);
        log_dbg!("Recompositing, overdue by {:?}", overdue_by);
        // TODO: Use `.div_duration_f64()` once that is stabilized.
        let advance_by = (overdue_by.as_secs_f64() / interval).max(1.0).ceil();
        assert!(advance_by == (advance_by as u32) as f64);
        let advance_by = advance_by as u32;
        if advance_by > 1 {
            log_dbg!("Warning: compositor is lagging. It is overdue by {}s and has missed {} interval(s)!", overdue_by.as_secs_f64(), advance_by - 1);
        }
        let advance_by = Duration::from_secs_f64(interval)
            .checked_mul(advance_by)
            .unwrap();
        Some(recomposite_next.checked_add(advance_by).unwrap())
    } else {
        Some(now.checked_add(Duration::from_secs_f64(interval)).unwrap())
    };
    env.framework_state
        .core_animation
        .composition
        .recomposite_next = new_recomposite_next;

    let bundle_identifier = env.bundle.bundle_identifier_optional().map(str::to_owned);
    let diagnostic_layer_checks = {
        let state = &mut env.framework_state.core_animation.composition;
        state.begin_input_diagnostic_frame()
            || state.begin_focused_gl_frame(bundle_identifier.as_deref())
    };

    let window_layers: Vec<id> = windows
        .into_iter()
        .map(|window| {
            let layer: id = msg![env; window layer];
            // Ensure layer bitmaps are up to date.
            display_layers(env, layer);
            layer
        })
        .collect();

    let screen_bounds: CGRect = {
        let screen: id = msg_class![env; UIScreen mainScreen];
        msg![env; screen bounds]
    };
    let scale_hack: u32 = env.options.scale_hack.get();
    // The app picker is drawn at the screen's real resolution, so its text is
    // sharp. For apps this is 1.
    let ui_scale = env.window().ui_scale();
    let fb_width = (screen_bounds.size.width * ui_scale).round() as u32 * scale_hack;
    let fb_height = (screen_bounds.size.height * ui_scale).round() as u32 * scale_hack;
    let (pot_width, pot_height) = to_pot_texture_dim(fb_width, fb_height);
    let current_rotation = env.window().current_rotation();
    let present_frame_args = (
        env.window().gl_viewport(),
        env.window().rotation_matrix(),
        env.window().virtual_cursor_visible_at(),
        env.window().home_button_overlay(),
    );

    // TODO: draw status bar if it's not hidden

    // Initial state for layer tree traversal (see composite_layer_recursive)
    let cumulative_transform = Matrix::<4>::identity();
    let opacity = 1.0;

    let window = env.window.as_mut().unwrap();
    // The view attached before swap may still belong to the last presenter.
    // Use the drawable captured from this compositor's own context.
    let trace = env.options.display_trace;
    let default_fb = window.internal_ctx_default_framebuffer();
    let mut gles = window.make_internal_gl_ctx_current();
    if trace {
        unsafe {
            // The previous target may have been detached during a rotation.
            // Only check pending errors until the new target has been bound.
            let incoming = gles.GetError();
            assert_eq!(incoming, gles11::NO_ERROR, "compositor-entry error {incoming:#x}");
        }
    }

    // Set up GL objects needed for render-to-texture. We could draw directly
    // to the screen instead, but this way we can reuse the code for scaling and
    // rotating the screen and drawing the virtual cursor.
    let cached = env
        .framework_state
        .core_animation
        .composition
        .texture_framebuffer;
    let texture = if let Some((texture, framebuffer, _)) =
        cached.filter(|&(_, _, size)| size == (pot_width, pot_height))
    {
        unsafe {
            gles.BindFramebufferOES(gles11::FRAMEBUFFER_OES, framebuffer);
        };
        texture
    } else {
        // The size changed, e.g. the window was rotated.
        if let Some((texture, framebuffer, _)) = cached {
            unsafe {
                gles.DeleteFramebuffersOES(1, &framebuffer);
                gles.DeleteTextures(1, &texture);
            }
        }
        let mut texture = 0;
        let mut framebuffer = 0;
        unsafe {
            gles.GenTextures(1, &mut texture);
            gles.BindTexture(gles11::TEXTURE_2D, texture);
            gles.TexImage2D(
                gles11::TEXTURE_2D,
                0,
                gles11::RGBA as _,
                pot_width as _,
                pot_height as _,
                0,
                gles11::RGBA,
                gles11::UNSIGNED_BYTE,
                std::ptr::null(),
            );
            gles.TexParameteri(
                gles11::TEXTURE_2D,
                gles11::TEXTURE_MIN_FILTER,
                gles11::LINEAR as _,
            );
            gles.TexParameteri(
                gles11::TEXTURE_2D,
                gles11::TEXTURE_MAG_FILTER,
                gles11::LINEAR as _,
            );

            // iOS and PowerVR only support NPOT texture with CLAMP_TO_EDGE
            // It doesn't matter for texture data from an image, we don't
            // want to deal with striping from NPOT to POT conversion.
            gles.TexParameteri(
                gles11::TEXTURE_2D,
                gles11::TEXTURE_WRAP_S,
                gles11::CLAMP_TO_EDGE as _,
            );

            gles.TexParameteri(
                gles11::TEXTURE_2D,
                gles11::TEXTURE_WRAP_T,
                gles11::CLAMP_TO_EDGE as _,
            );

            gles.GenFramebuffersOES(1, &mut framebuffer);
            gles.BindFramebufferOES(gles11::FRAMEBUFFER_OES, framebuffer);
            gles.FramebufferTexture2DOES(
                gles11::FRAMEBUFFER_OES,
                gles11::COLOR_ATTACHMENT0_OES,
                gles11::TEXTURE_2D,
                texture,
                0,
            );
            assert_compositor_gl_clean(
                gles.as_mut(),
                &env.framework_state.opengles,
                "framebuffer-create",
                nil,
            );
            assert_eq!(
                gles.CheckFramebufferStatusOES(gles11::FRAMEBUFFER_OES),
                gles11::FRAMEBUFFER_COMPLETE_OES
            );
        }
        env.framework_state
            .core_animation
            .composition
            .texture_framebuffer = Some((texture, framebuffer, (pot_width, pot_height)));
        texture
    };

    // Set up various other GL objects that will be reused on every frame.
    let misc_gl_objects = env
        .framework_state
        .core_animation
        .composition
        .misc_gl_objects
        .get_or_insert_with(|| {
            let dimension = 512usize; // way larger than any reasonable corner
            let mut image = Image::from_pixel_vec(
                vec![255u8; dimension * dimension * 4],
                (dimension as _, dimension as _),
            );
            image.round_corners(dimension as _, /* four_corners: */ false);

            let mut rounded_corner_texture = 0;
            unsafe {
                gles.GenTextures(1, &mut rounded_corner_texture);
                gles.BindTexture(gles11::TEXTURE_2D, rounded_corner_texture);
                // GENERATE_MIPMAP must be set before the texture upload.
                gles.TexParameteri(
                    gles11::TEXTURE_2D,
                    gles11::GENERATE_MIPMAP,
                    gles11::TRUE as _,
                );
                upload_rgba8_pixels(gles.as_mut(), image.pixels(), (dimension as _, dimension as _));
                gles.TexParameteri(
                    gles11::TEXTURE_2D,
                    gles11::TEXTURE_MIN_FILTER,
                    gles11::LINEAR_MIPMAP_LINEAR as _,
                );
                gles.TexParameteri(
                    gles11::TEXTURE_2D,
                    gles11::TEXTURE_WRAP_S,
                    gles11::CLAMP_TO_EDGE as _,
                );
                gles.TexParameteri(
                    gles11::TEXTURE_2D,
                    gles11::TEXTURE_WRAP_T,
                    gles11::CLAMP_TO_EDGE as _,
                );
            }

            let [basic_square_buffer, flipped_square_buffer, rounded_vertex_buffer, rounded_tex_coord_buffer, index_buffer] = unsafe {
                let mut array_buffers = [0; 5];
                gles.GenBuffers(5, array_buffers.as_mut_ptr());
                array_buffers
            };
            unsafe {
                gles.BindBuffer(gles11::ARRAY_BUFFER, basic_square_buffer);
                upload_slice(gles.as_mut(), gles11::ARRAY_BUFFER, &BASIC_SQUARE_POINTS, gles11::STATIC_DRAW);
                gles.BindBuffer(gles11::ARRAY_BUFFER, flipped_square_buffer);
                upload_slice(gles.as_mut(), gles11::ARRAY_BUFFER, &FLIPPED_SQUARE_POINTS, gles11::STATIC_DRAW);
                gles.BindBuffer(gles11::ARRAY_BUFFER, rounded_vertex_buffer);
                upload_slice(gles.as_mut(), gles11::ARRAY_BUFFER, &[0f32; FLOATS_PER_9PATCH], gles11::DYNAMIC_DRAW);
                gles.BindBuffer(gles11::ARRAY_BUFFER, rounded_tex_coord_buffer);
                upload_slice(
                    gles.as_mut(),
                    gles11::ARRAY_BUFFER,
                    &make_9patch_coords([0.0, 1.0, 1.0, 0.0], [0.0, 1.0, 1.0, 0.0]),
                    gles11::STATIC_DRAW,
                );
                // Prevent accidental subsequent use.
                gles.BindBuffer(gles11::ARRAY_BUFFER, 0);

                gles.BindBuffer(gles11::ELEMENT_ARRAY_BUFFER, index_buffer);
                upload_slice(gles.as_mut(), gles11::ELEMENT_ARRAY_BUFFER, &make_9patch_indices(), gles11::STATIC_DRAW);
                // Prevent accidental subsequent use.
                gles.BindBuffer(gles11::ELEMENT_ARRAY_BUFFER, 0);
            }

            MiscGlObjects {
                rounded_corner_texture,
                basic_square_buffer,
                flipped_square_buffer,
                rounded_vertex_buffer,
                rounded_tex_coord_buffer,
                index_buffer,
            }
        });

    let index_buffer = misc_gl_objects.index_buffer;
    // Clear the framebuffer and set up state to prepare for rendering
    unsafe {
        if trace {
            assert_compositor_gl_clean(gles.as_mut(), &env.framework_state.opengles, "intermediate-setup", nil);
        }
        gles.Viewport(0, 0, fb_width as _, fb_height as _);
        gles.ClearColor(0.0, 0.0, 0.0, 1.0);
        gles.Clear(gles11::COLOR_BUFFER_BIT);
        if trace {
            assert_compositor_gl_clean(gles.as_mut(), &env.framework_state.opengles, "intermediate-clear", nil);
        }
        gles.Color4f(1.0, 1.0, 1.0, 1.0);

        gles.MatrixMode(gles11::PROJECTION);
        // Scale down screen-space to normalized device co-ordinates, shift the
        // origin to be at the top-left rather than the center, and flip the
        // Y axis (OpenGL's points up, Core Animation's points down).
        // Using the projection matrix for this is more convenient than adding
        // an extra multiply to composite_layer_recursive.
        load_matrix(
            gles.as_mut(),
            Matrix::from(&Matrix::scale_2d(
                2.0 / screen_bounds.size.width,
                -2.0 / screen_bounds.size.height,
            ))
            .multiply(&Matrix::translate_3d(-1.0, 1.0, 0.0)),
        );
        gles.MatrixMode(gles11::MODELVIEW);
        gles.LoadIdentity();

        // One index buffer to rule them all
        gles.BindBuffer(gles11::ELEMENT_ARRAY_BUFFER, index_buffer);
    }
    std::mem::drop(gles);

    // Assumes the windows in the list are ordered back-to-front.
    // TODO: this may not be correct once we support windowLevel.
    for root_layer in window_layers {
        // Here's where the actual drawing happens
        unsafe {
            composite_layer_recursive(
                env,
                &mut animation_state,
                root_layer,
                cumulative_transform,
                opacity,
                diagnostic_layer_checks,
                [fb_width as f32 / screen_bounds.size.width, fb_height as f32 / screen_bounds.size.height],
                [0, 0, fb_width as i32, fb_height as i32],
                fb_height as i32,
                false,
            );
        }
    }

    // Re-borrow
    let window = env.window.as_mut().unwrap();
    let mut gles = window.make_internal_gl_ctx_current();

    // Clean up some GL state
    unsafe {
        gles.Viewport(0, 0, fb_width as _, fb_height as _);
        gles.Color4f(1.0, 1.0, 1.0, 1.0);
        gles.Disable(gles11::BLEND);
        gles.MatrixMode(gles11::PROJECTION);
        gles.LoadIdentity();
        gles.MatrixMode(gles11::MODELVIEW);
        gles.LoadIdentity();
        gles.BindBuffer(gles11::ARRAY_BUFFER, 0);
        gles.BindBuffer(gles11::ELEMENT_ARRAY_BUFFER, 0);
        assert_compositor_gl_clean(
            gles.as_mut(),
            &env.framework_state.opengles,
            "frame-cleanup",
            nil,
        );
    }

    // Present our rendered frame (bound to TEXTURE_2D). This copies it to the
    // default framebuffer (0) so we need to unbind our internal framebuffer.
    unsafe {
        gles.BindTexture(gles11::TEXTURE_2D, texture);
        gles.BindFramebufferOES(gles11::FRAMEBUFFER_OES, default_fb);
        if trace {
            assert_compositor_gl_clean(gles.as_mut(), &env.framework_state.opengles, "screen-bind", nil);
        }
        present_frame(
            gles.as_mut(),
            present_frame_args.0,
            present_frame_args.1,
            present_frame_args.2,
            present_frame_args.3,
            Some(&TextureCoordinates::normalized(
                fb_width,
                fb_height,
                pot_width,
                pot_height,
                current_rotation,
            )),
        );
        #[cfg(windows)]
        if trace && env.options.test_es2 {
            crate::frameworks::opengles::trace_window_pair(gles.as_mut(), present_frame_args.0, false);
        }
        if trace {
            assert_compositor_gl_clean(gles.as_mut(), &env.framework_state.opengles, "screen-draw", nil);
        }
    }
    std::mem::drop(gles);
    window.swap_game_frame(false);
    if trace {
        // The compositor remains current, never sample an application's context.
        let mut gles = window.make_internal_gl_ctx_current();
        unsafe {
            assert_compositor_gl_clean(gles.as_mut(), &env.framework_state.opengles, "screen-swap", nil);
        }
    }

    if env.bundle.bundle_identifier_optional() == Some("com.turner.bringmesandwiches")
        && !env
            .framework_state
            .core_animation
            .composition
            .startup_frame_presented
    {
        env.framework_state
            .core_animation
            .composition
            .startup_frame_presented = true;
        log!(
            "Bring Me Sandwiches bounded presentation diagnostic: first compositor frame presented after {} attempts",
            env.framework_state
                .core_animation
                .composition
                .startup_presentation_attempts
        );
    }

    animation_state.update_started_and_finished_animations(env);

    new_recomposite_next
}

/// Call `displayIfNeeded` on all relevant layers in the tree, so their bitmaps
/// are up to date before compositing.
fn display_layers(env: &mut Environment, root_layer: id) {
    // Tell layers to redraw themselves if needed.

    fn traverse(objc: &ObjC, layer: id, layers_needing_display: &mut Vec<id>) {
        let host_obj = objc.borrow::<CALayerHostObject>(layer);
        if host_obj.hidden {
            return;
        }
        if host_obj.needs_display {
            layers_needing_display.push(layer);
        }
        for &layer in &host_obj.sublayers {
            traverse(objc, layer, layers_needing_display);
        }
    }

    let mut layers_needing_display = Vec::new();
    traverse(&env.objc, root_layer, &mut layers_needing_display);

    for layer in layers_needing_display {
        () = msg![env; layer displayIfNeeded];
    }
}

/// Traverses the layer tree and draws each layer.
unsafe fn composite_layer_recursive(
    env: &mut Environment,
    animation_state: &mut animation::State,
    layer: id,
    cumulative_transform: Matrix<4>,
    opacity: CGFloat,
    diagnostic_layer_checks: bool,
    pixel_scale: [f32; 2],
    parent_clip: [i32; 4],
    fb_height: i32,
    parent_masked: bool,
) {
    // TODO: back-to-front drawing is not efficient, could we use front-to-back?

    // This is both acting as the presentationLayer and the private render layer
    // It might need to be reworked in the future into a guest presentationLayer
    let host_obj = animation_state.create_presentation_layer(env, layer);

    if host_obj.hidden {
        return;
    }

    let window = env.window.as_mut().unwrap();
    let mut gles = window.make_internal_gl_ctx_current();

    if diagnostic_layer_checks {
        assert_compositor_gl_clean(
            gles.as_mut(),
            &env.framework_state.opengles,
            "layer-entry",
            layer,
        );
    }

    let opacity = opacity * host_obj.opacity;
    let cumulative_transform = {
        let CALayerHostObject { bounds, .. } = host_obj;

        // Update the transform to match this layer's co-ordinate space.
        let cumulative_transform =
            <Matrix<4> as From<_>>::from(host_obj.superlayer_to_layer_transform())
                .multiply(&cumulative_transform);

        // Reposition and scale the unit quad (see ARRAY_BUFFER binding)
        // so it will have the right size in this layer's co-ordinate space.
        gles.MatrixMode(gles11::MODELVIEW);
        load_matrix(
            gles.as_mut(),
            Matrix::<4>::from(&Matrix::scale_2d(bounds.size.width, bounds.size.height))
                .multiply(&Matrix::translate_3d(bounds.origin.x, bounds.origin.y, 0.0))
                .multiply(&cumulative_transform),
        );

        cumulative_transform
    };
    if diagnostic_layer_checks {
        assert_compositor_gl_clean(
            gles.as_mut(),
            &env.framework_state.opengles,
            "layer-transform",
            layer,
        );
    }

    let masked = host_obj.masks_to_bounds;
    #[cfg(windows)]
    if env.options.display_trace && crate::phase1::automated() {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        use std::sync::atomic::Ordering::Relaxed;

        if host_obj.delegate!=nil && env.objc.get_host_object(host_obj.delegate).is_some() {
            let name=env.objc.get_class_name(crate::objc::ObjC::read_isa(host_obj.delegate,&env.mem));
            if let Some((data,w,h)) = &env.objc.borrow::<CALayerHostObject>(layer).presented_pixels {
                static SCANS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
                let n=SCANS.fetch_add(1,Relaxed);
                if n < 1800 && n % 100 == 0 && *w > 0 {
                    let mut area=[*w,*h,0,0];
                    for (i,px) in data.chunks_exact(4).enumerate() {
                        if px[3]>0 {
                            let x=i as u32 % w;let y=i as u32 / w;
                            area=[area[0].min(x),area[1].min(y),area[2].max(x),area[3].max(y)];
                        }
                    }
                    log!("pixels37 {n} {area:?} bounds={:?} position={:?} affine={:?} contents={:?} gravity={:?}",host_obj.bounds,host_obj.position,host_obj.affine_transform,host_obj.contents,host_obj.contents_gravity);
                }
            }
            if matches!(name,"UIView"|"EAGLView"|"UIWindow") || host_obj.presented_pixels.is_some() {
                let rect = intersect_mask(&cumulative_transform,host_obj.bounds,pixel_scale,[-4096,-4096,4096,4096]);
                thread_local! {static ROOTS: std::cell::RefCell<std::collections::HashSet<(u32,[i32;4],bool,usize)>>=Default::default();}
                let gl = host_obj.presented_pixels.is_some();
                if ROOTS.with(|s|s.borrow().len() < 80) && ROOTS.with(|s|s.borrow_mut().insert((layer.to_bits(),rect,gl,host_obj.sublayers.len()))) {
                    log!("tree37 {name} layer={layer:?} rect={rect:?} gl={gl} alpha={opacity} opaque={} clip={parent_clip:?} cg={} children={:?}",host_obj.opaque,host_obj.cg_context.is_some(),host_obj.sublayers);
                }
            }
            if matches!(name,"UITableView"|"UIButton"|"UIScrollView"|"UIImageView"|"UILabel") {
                let r=intersect_mask(&cumulative_transform,host_obj.bounds,pixel_scale,[-4096,-4096,4096,4096]);
                thread_local! {static SHAPES: std::cell::RefCell<std::collections::HashSet<(u32,[i32;4])>>=Default::default();}
                if N.load(Relaxed)<225 && SHAPES.with(|s|s.borrow_mut().insert((host_obj.delegate.to_bits(),r))) {
                    N.fetch_add(1,Relaxed);
                    log!("shape28 {} {:?} {r:?} masked={masked} parent={parent_clip:?}",name,host_obj.delegate);
                }
            }
        }
    }
    let clip = if masked {
        let [x, y, right, bottom] = intersect_mask(
            &cumulative_transform, host_obj.bounds, pixel_scale, parent_clip);
        if right <= x || bottom <= y { return; }
        gles.Enable(gles11::SCISSOR_TEST);
        gles.Scissor(x, fb_height - bottom, right - x, bottom - y);
        [x, y, right, bottom]
    } else { parent_clip };

    // Draw background color, if any
    let have_background = if let Some(background_color) = host_obj.background_color {
        let misc = env
            .framework_state
            .core_animation
            .composition
            .misc_gl_objects
            .as_ref()
            .unwrap();

        let CGColorHostObject { r, g, b, a, .. } = background_color;
        gles.Color4f(
            r * a * opacity,
            g * a * opacity,
            b * a * opacity,
            a * opacity,
        );
        gles.Enable(gles11::BLEND);
        gles.BlendFunc(gles11::ONE, gles11::ONE_MINUS_SRC_ALPHA);

        let radius = host_obj.corner_radius;
        if radius == 0.0 {
            gles.Disable(gles11::TEXTURE_2D);
            gles.DisableClientState(gles11::TEXTURE_COORD_ARRAY);

            gles.EnableClientState(gles11::VERTEX_ARRAY);
            gles.BindBuffer(gles11::ARRAY_BUFFER, misc.basic_square_buffer);
            gles.VertexPointer(2, gles11::FLOAT, 0, 0 as *const GLvoid);

            gles.DrawElements(
                gles11::TRIANGLES,
                SQUARE_INDICES.len() as _,
                gles11::UNSIGNED_BYTE,
                0 as *const GLvoid,
            );
        } else {
            gles.Enable(gles11::TEXTURE_2D);
            gles.BindTexture(gles11::TEXTURE_2D, misc.rounded_corner_texture);
            gles.EnableClientState(gles11::TEXTURE_COORD_ARRAY);
            gles.BindBuffer(gles11::ARRAY_BUFFER, misc.rounded_tex_coord_buffer);
            gles.TexCoordPointer(2, gles11::FLOAT, 0, 0 as *const GLvoid);

            gles.EnableClientState(gles11::VERTEX_ARRAY);
            gles.BindBuffer(gles11::ARRAY_BUFFER, misc.rounded_vertex_buffer);
            upload_slice(
                gles.as_mut(),
                gles11::ARRAY_BUFFER,
                &make_9patch_coords(
                    [
                        0.0,
                        (radius / host_obj.bounds.size.width).min(0.5),
                        (1.0 - radius / host_obj.bounds.size.width).max(0.5),
                        1.0,
                    ],
                    [
                        0.0,
                        (radius / host_obj.bounds.size.height).min(0.5),
                        (1.0 - radius / host_obj.bounds.size.height).max(0.5),
                        1.0,
                    ],
                ),
                gles11::DYNAMIC_DRAW,
            );
            gles.VertexPointer(2, gles11::FLOAT, 0, 0 as *const GLvoid);

            gles.DrawElements(
                gles11::TRIANGLES,
                INDICES_PER_9PATCH as _,
                gles11::UNSIGNED_BYTE,
                0 as *const GLvoid,
            );
        };

        true
    } else {
        false
    };
    if diagnostic_layer_checks {
        assert_compositor_gl_clean(
            gles.as_mut(),
            &env.framework_state.opengles,
            "layer-background",
            layer,
        );
    }

    let need_texture = host_obj.presented_pixels.is_some()
        || host_obj.contents != nil
        || host_obj.cg_context.is_some();
    let need_update = need_texture
        && (!host_obj.gles_texture_is_up_to_date
            || host_obj.contents != host_obj.gles_texture_contents);

    if need_texture {
        if let Some(texture) = host_obj.gles_texture {
            gles.BindTexture(gles11::TEXTURE_2D, texture);
        } else {
            assert!(!host_obj.gles_texture_is_up_to_date);
            let mut texture = 0;
            gles.GenTextures(1, &mut texture);
            gles.BindTexture(gles11::TEXTURE_2D, texture);
            // Update original layer texture
            env.objc.borrow_mut::<CALayerHostObject>(layer).gles_texture = Some(texture);
        }
    }
    if diagnostic_layer_checks {
        assert_compositor_gl_clean(
            gles.as_mut(),
            &env.framework_state.opengles,
            "layer-texture-bind",
            layer,
        );
    }

    // Update original layer texture with CAEAGLLayer pixels (slow path), if any
    if need_update {
        let original_host_obj = env.objc.borrow_mut::<CALayerHostObject>(layer);
        if let Some((ref mut pixels, width, height)) = original_host_obj.presented_pixels {
            // The pixels are always RGBA, but if the layer is opaque then the
            // alpha channel is meant to be ignored. glTexImage2D() has no
            // option to ignore it, so let's manually set them to 255.
            if original_host_obj.opaque {
                let mut i = 3;
                while i < pixels.len() {
                    pixels[i] = 255;
                    i += 4;
                }
            }

            if diagnostic_layer_checks {
                let (rgb, opaque) = crate::frameworks::opengles::layer_sample(pixels);
                log!("EAGL composite upload layer={layer:?} size={width}x{height} rgb={rgb:08x} opaque={opaque} image_override={}", host_obj.contents != nil);
            }
            upload_rgba8_pixels(gles.as_mut(), pixels, (width, height));
        }
    }

    // Update texture with CGImageRef or CGContextRef pixels, if any
    if need_update {
        if host_obj.contents != nil {
            let image = cg_image::borrow_image(&env.objc, host_obj.contents);

            // No special handling for opacity is needed here: the alpha channel
            // on an image is meaningful and won't be ignored.
            upload_rgba8_pixels(gles.as_mut(), image.pixels(), image.dimensions());
        } else if let Some(cg_context) = host_obj.cg_context.filter(|_| {
            // A view can acquire a backing context before its first GL present.
            // Do not overwrite the submitted drawable with that fallback bitmap.
            host_obj.presented_pixels.is_none()
        }) {
            // Make sure this is in sync with the code in ca_layer.rs that
            // sets up the context!
            let (width, height, data) = cg_bitmap_context::get_data(&env.objc, cg_context);
            let size = width * height * 4;
            let pixels = env.mem.bytes_at(data.cast(), size);
            upload_rgba8_pixels(gles.as_mut(), pixels, (width, height));
        }
    }

    if need_update {
        // Update original layer fields
        let original_host_obj = env.objc.borrow_mut::<CALayerHostObject>(layer);
        original_host_obj.gles_texture_is_up_to_date = true;
        original_host_obj.gles_texture_contents = host_obj.contents;
    }
    if diagnostic_layer_checks {
        assert_compositor_gl_clean(
            gles.as_mut(),
            &env.framework_state.opengles,
            "layer-texture-upload",
            layer,
        );
    }

    // Filter changes also affect already-uploaded textures. Layer textures
    // have no mip chain, so trilinear uses linear sampling at the base level.
    if need_texture {
        for (parameter, filter) in [
            (gles11::TEXTURE_MIN_FILTER, host_obj.min_filter),
            (gles11::TEXTURE_MAG_FILTER, host_obj.mag_filter),
        ] {
            let mode = if filter == super::ca_layer::kCAFilterNearest {
                gles11::NEAREST
            } else {
                gles11::LINEAR
            };
            gles.TexParameteri(gles11::TEXTURE_2D, parameter, mode as _);
        }
        let misc = env
            .framework_state
            .core_animation
            .composition
            .misc_gl_objects
            .as_ref()
            .unwrap();

        let (content_width, content_height, u_max, v_max) = {
            let (w, h) = if let Some((_, w, h)) = &host_obj.presented_pixels {
                (*w, *h)
            } else if host_obj.contents != nil {
                let image = cg_image::borrow_image(&env.objc, host_obj.contents);
                image.dimensions()
            } else if let Some(cg_context) = host_obj.cg_context {
                let (w, h, _) = cg_bitmap_context::get_data(&env.objc, cg_context);
                (w, h)
            } else {
                (1, 1)
            };
            let (pw, ph) = to_pot_texture_dim(w, h);
            (
                w as f32,
                h as f32,
                w as f32 / pw as f32,
                h as f32 / ph as f32,
            )
        };

        gles.Color4f(opacity, opacity, opacity, opacity);
        // `opaque` doesn't affect images set as contents: their alpha
        // channel is kept.
        let opaque = host_obj.opaque && host_obj.contents == nil;
        if opacity == 1.0 && opaque && !have_background {
            gles.Disable(gles11::BLEND);
        } else {
            gles.Enable(gles11::BLEND);
            gles.BlendFunc(gles11::ONE, gles11::ONE_MINUS_SRC_ALPHA);
        }

        gles.EnableClientState(gles11::VERTEX_ARRAY);
        gles.BindBuffer(gles11::ARRAY_BUFFER, misc.basic_square_buffer);
        gles.VertexPointer(2, gles11::FLOAT, 0, 0 as *const GLvoid);

        gles.EnableClientState(gles11::TEXTURE_COORD_ARRAY);
        gles.BindBuffer(gles11::ARRAY_BUFFER, 0);

        // Resolve the historical contents-gravity contract into a destination
        // rectangle. Aspect-fill is clipped by narrowing the source rectangle;
        // the other non-resize modes preserve the content's natural point size.
        let mut source = host_obj.contents_rect;
        let bounds = host_obj.bounds;
        let selected_width = content_width * source.size.width;
        let selected_height = content_height * source.size.height;
        let contents_scale = if host_obj.contents_scale > 0.0 {
            host_obj.contents_scale
        } else {
            1.0
        };
        let natural_width = selected_width / contents_scale;
        let natural_height = selected_height / contents_scale;
        let destination = match host_obj.contents_gravity {
            ContentsGravity::Resize => bounds,
            ContentsGravity::ResizeAspect if natural_width > 0.0 && natural_height > 0.0 => {
                let scale =
                    (bounds.size.width / natural_width).min(bounds.size.height / natural_height);
                let width = natural_width * scale;
                let height = natural_height * scale;
                CGRect {
                    origin: crate::frameworks::core_graphics::CGPoint {
                        x: bounds.origin.x + (bounds.size.width - width) / 2.0,
                        y: bounds.origin.y + (bounds.size.height - height) / 2.0,
                    },
                    size: crate::frameworks::core_graphics::CGSize { width, height },
                }
            }
            ContentsGravity::ResizeAspectFill
                if selected_width > 0.0
                    && selected_height > 0.0
                    && bounds.size.width > 0.0
                    && bounds.size.height > 0.0 =>
            {
                let source_aspect = selected_width / selected_height;
                let bounds_aspect = bounds.size.width / bounds.size.height;
                if source_aspect > bounds_aspect {
                    let fraction = bounds_aspect / source_aspect;
                    source.origin.x += source.size.width * (1.0 - fraction) / 2.0;
                    source.size.width *= fraction;
                } else if source_aspect < bounds_aspect {
                    let fraction = source_aspect / bounds_aspect;
                    source.origin.y += source.size.height * (1.0 - fraction) / 2.0;
                    source.size.height *= fraction;
                }
                bounds
            }
            gravity => {
                let width = natural_width;
                let height = natural_height;
                let x = match gravity {
                    ContentsGravity::Left
                    | ContentsGravity::TopLeft
                    | ContentsGravity::BottomLeft => bounds.origin.x,
                    ContentsGravity::Right
                    | ContentsGravity::TopRight
                    | ContentsGravity::BottomRight => bounds.origin.x + bounds.size.width - width,
                    _ => bounds.origin.x + (bounds.size.width - width) / 2.0,
                };
                let y = match gravity {
                    ContentsGravity::Top | ContentsGravity::TopLeft | ContentsGravity::TopRight => {
                        bounds.origin.y
                    }
                    ContentsGravity::Bottom
                    | ContentsGravity::BottomLeft
                    | ContentsGravity::BottomRight => bounds.origin.y + bounds.size.height - height,
                    _ => bounds.origin.y + (bounds.size.height - height) / 2.0,
                };
                CGRect {
                    origin: crate::frameworks::core_graphics::CGPoint { x, y },
                    size: crate::frameworks::core_graphics::CGSize { width, height },
                }
            }
        };
        gles.MatrixMode(gles11::MODELVIEW);
        load_matrix(
            gles.as_mut(),
            Matrix::<4>::from(&Matrix::scale_2d(
                destination.size.width,
                destination.size.height,
            ))
            .multiply(&Matrix::translate_3d(
                destination.origin.x,
                destination.origin.y,
                0.0,
            ))
            .multiply(&cumulative_transform),
        );

        // The part of the image to show (contentsRect), from its top-left.
        let CGRect { origin, size } = source;
        let (u0, u1) = (origin.x * u_max, (origin.x + size.width) * u_max);
        let (top, bottom) = (origin.y, origin.y + size.height);

        // Normal images will have top-to-bottom row order, but OpenGL ES
        // expects bottom-to-top, so flip the UVs in that case.
        let tex_coords: [f32; 8] = if host_obj.contents != nil {
            let (v_top, v_bottom) = (top * v_max, bottom * v_max);
            [u0, v_bottom, u0, v_top, u1, v_bottom, u1, v_top]
        } else {
            let (v_top, v_bottom) = ((1.0 - top) * v_max, (1.0 - bottom) * v_max);
            [u0, v_bottom, u0, v_top, u1, v_bottom, u1, v_top]
        };

        gles.TexCoordPointer(2, gles11::FLOAT, 0, tex_coords.as_ptr() as *const GLvoid);
        gles.Enable(gles11::TEXTURE_2D);
        if diagnostic_layer_checks {
            assert_compositor_gl_clean(
                gles.as_mut(),
                &env.framework_state.opengles,
                "layer-pre-texture-draw",
                layer,
            );
        }
        let center = host_obj.contents_center;
        let nine_slice = host_obj.contents_gravity == ContentsGravity::Resize
            && (center.origin.x != 0.0 || center.origin.y != 0.0 ||
                center.size.width != 1.0 || center.size.height != 1.0);
        if nine_slice {
            // The element buffer already contains nine indexed quads. Preserve
            // edge widths in points and stretch only the central span.
            let (x, u) = stretch_edges(center.origin.x, center.size.width, natural_width,
                                       destination.size.width, u0, u1);
            let (y, v) = stretch_edges(center.origin.y, center.size.height, natural_height,
                                       destination.size.height, tex_coords[3], tex_coords[1]);
            let positions = make_9patch_coords(x, y);
            let uv = make_9patch_coords(u, v);
            gles.VertexPointer(2, gles11::FLOAT, 0, positions.as_ptr().cast());
            gles.TexCoordPointer(2, gles11::FLOAT, 0, uv.as_ptr().cast());
            gles.DrawElements(gles11::TRIANGLES, INDICES_PER_9PATCH as _,
                              gles11::UNSIGNED_BYTE, 0 as *const GLvoid);
        } else {
            gles.DrawElements(gles11::TRIANGLES, SQUARE_INDICES.len() as _,
                              gles11::UNSIGNED_BYTE, 0 as *const GLvoid);
        }
        if diagnostic_layer_checks {
            assert_compositor_gl_clean(
                gles.as_mut(),
                &env.framework_state.opengles,
                "layer-post-texture-draw",
                layer,
            );
        }
    }
    if diagnostic_layer_checks {
        assert_compositor_gl_clean(
            gles.as_mut(),
            &env.framework_state.opengles,
            "post-input-layer-draw",
            layer,
        );
    }
    std::mem::drop(gles);

    // Only descendants inherit this transform. The parent clip and image
    // remain in the original layer space.
    let child_space = host_obj.child_space();
    let cumulative_transform = <Matrix<4> as From<_>>::from(child_space).multiply(&cumulative_transform);
    // avoid holding mutable borrow while recursing
    let mut sublayers = env
        .objc
        .borrow::<CALayerHostObject>(layer)
        .sublayers
        .clone();
    // Higher zPosition is drawn on top. The sort is stable, so layers with
    // the same zPosition keep their order.
    sublayers.sort_by(|&a, &b| {
        let a = env.objc.borrow::<CALayerHostObject>(a).z_position;
        let b = env.objc.borrow::<CALayerHostObject>(b).z_position;
        a.total_cmp(&b)
    });
    for &child_layer in &sublayers {
        composite_layer_recursive(
            env,
            animation_state,
            child_layer,
            cumulative_transform,
            opacity,
            diagnostic_layer_checks,
            pixel_scale,
            clip,
            fb_height,
            masked || parent_masked,
        )
    }
    if masked {
        let mut gl = env.window.as_mut().unwrap().make_internal_gl_ctx_current();
        let [x, y, right, bottom] = parent_clip;
        gl.Scissor(x, fb_height - bottom, right - x, bottom - y);
        if !parent_masked { gl.Disable(gles11::SCISSOR_TEST); }
    }
}

// Scissor coordinates are in the intermediate target before host rotation.
// Exact for axis-aligned and quarter-turn rectangles. A skew or arbitrary
// angle receives a conservative enclosing rectangle, not a curved stencil.
fn intersect_mask(matrix: &Matrix<4>, bounds: CGRect, scale: [f32; 2], parent: [i32; 4]) -> [i32; 4] {
    let mut low = [f32::INFINITY; 2];
    let mut high = [f32::NEG_INFINITY; 2];
    for dx in [0.0, bounds.size.width] {
        for dy in [0.0, bounds.size.height] {
            let p = matrix.transform([bounds.origin.x + dx, bounds.origin.y + dy, 0.0, 1.0]);
            for axis in 0..2 {
                let coord = p[axis] * scale[axis];
                low[axis] = low[axis].min(coord);
                high[axis] = high[axis].max(coord);
            }
        }
    }
    [parent[0].max(low[0].round() as i32), parent[1].max(low[1].round() as i32),
     parent[2].min(high[0].round() as i32), parent[3].min(high[1].round() as i32)]
}

fn stretch_edges(start: f32, span: f32, natural: f32, dest: f32, lo: f32, hi: f32)
    -> ([f32; 4], [f32; 4])
{
    let start = start.clamp(0.0, 1.0);
    let end = (start + span).clamp(start, 1.0);
    let ratio = natural / dest.max((start + 1.0 - end) * natural).max(f32::EPSILON);
    ([0.0, start * ratio, 1.0 - (1.0 - end) * ratio, 1.0],
     [lo, lo + (hi - lo) * start, lo + (hi - lo) * end, hi])
}

#[test]
fn phase23_mask_intersection_and_caps() {
    use crate::frameworks::core_graphics::{CGPoint, CGSize};
    let rect = CGRect { origin: CGPoint { x: 2.0, y: 3.0 }, size: CGSize { width: 6.0, height: 9.0 } };
    assert_eq!(intersect_mask(&Matrix::identity(), rect, [2.0, 2.0], [0, 8, 12, 25]), [4, 8, 12, 24]);
    let transform = Matrix::translate_3d(-10.0, 0.0, 0.0);
    assert!(intersect_mask(&transform, rect, [1.0, 1.0], [0, 0, 50, 50])[2] < 0);
    let (pos, uv) = stretch_edges(0.25, 0.5, 20.0, 40.0, 1.0, 0.0);
    assert_eq!(pos, [0.0, 0.125, 0.875, 1.0]);
    assert_eq!(uv, [1.0, 0.75, 0.25, 0.0]);
    assert_eq!(stretch_edges(0.25, 0.5, 20.0, 4.0, 0.0, 1.0).0, [0.0, 0.5, 0.5, 1.0]);
}

const FLOATS_PER_POINT: usize = 2;
const BASIC_SQUARE_POINTS: [f32; 4 * FLOATS_PER_POINT] = [0.0, 1.0, 0.0, 0.0, 1.0, 1.0, 1.0, 0.0];
const SQUARE_INDICES: [u8; 6] = [0, 1, 2, 2, 1, 3];
const FLIPPED_SQUARE_POINTS: [f32; 4 * FLOATS_PER_POINT] = [0.0, 0.0, 0.0, 1.0, 1.0, 0.0, 1.0, 1.0];
const FLOATS_PER_9PATCH: usize = BASIC_SQUARE_POINTS.len() * 3 * 3;
const INDICES_PER_9PATCH: usize = SQUARE_INDICES.len() * 3 * 3;

fn make_9patch_coords(x_edges: [f32; 4], y_edges: [f32; 4]) -> [f32; FLOATS_PER_9PATCH] {
    let mut out_points = [0.0; FLOATS_PER_9PATCH];
    #[allow(clippy::chunks_exact_to_as_chunks)]
    for (i, out_points_chunk) in out_points
        .chunks_exact_mut(BASIC_SQUARE_POINTS.len())
        .enumerate()
    {
        let (x, y) = (i % 3, i / 3);

        for (dst_xy, src_xy) in out_points_chunk
            .chunks_exact_mut(2)
            .zip(BASIC_SQUARE_POINTS.chunks_exact(2))
        {
            let (x1, x2) = (x_edges[x], x_edges[x + 1]);
            let (y1, y2) = (y_edges[y], y_edges[y + 1]);
            dst_xy[0] = x1 + src_xy[0] * (x2 - x1);
            dst_xy[1] = y1 + src_xy[1] * (y2 - y1);
        }
    }
    out_points
}

fn make_9patch_indices() -> [u8; INDICES_PER_9PATCH] {
    let mut out_indices = [0; SQUARE_INDICES.len() * 3 * 3];
    #[allow(clippy::chunks_exact_to_as_chunks)]
    for (i, out_indices_chunk) in out_indices
        .chunks_exact_mut(SQUARE_INDICES.len())
        .enumerate()
    {
        for (out_index, in_index) in out_indices_chunk
            .iter_mut()
            .zip(SQUARE_INDICES.iter().copied())
        {
            *out_index = in_index + i as u8 * (BASIC_SQUARE_POINTS.len() / FLOATS_PER_POINT) as u8;
        }
    }
    out_indices
}

unsafe fn upload_slice<T: SafeWrite>(
    gles: &mut dyn GLES,
    target: GLenum,
    data: &[T],
    usage: GLenum,
) {
    gles.BufferData(
        target,
        std::mem::size_of_val(data) as _,
        data.as_ptr() as *const _,
        usage,
    )
}

unsafe fn upload_rgba8_pixels(gles: &mut dyn GLES, pixels: &[u8], dimensions: (u32, u32)) {
    gles.PixelStorei(gles11::UNPACK_ALIGNMENT, 1);
    let (width, height) = dimensions;
    let (pot_width, pot_height) = to_pot_texture_dim(width, height);
    if (pot_width, pot_height) == (width, height) {
        gles.TexImage2D(
            gles11::TEXTURE_2D,
            0,
            gles11::RGBA as _,
            width as _,
            height as _,
            0,
            gles11::RGBA,
            gles11::UNSIGNED_BYTE,
            pixels.as_ptr() as *const _,
        );
    } else {
        gles.TexImage2D(
            gles11::TEXTURE_2D,
            0,
            gles11::RGBA as _,
            pot_width as _,
            pot_height as _,
            0,
            gles11::RGBA,
            gles11::UNSIGNED_BYTE,
            std::ptr::null(),
        );
        gles.TexSubImage2D(
            gles11::TEXTURE_2D,
            0,
            0,
            0,
            width as _,
            height as _,
            gles11::RGBA,
            gles11::UNSIGNED_BYTE,
            pixels.as_ptr() as *const _,
        );
    }
    gles.TexParameteri(
        gles11::TEXTURE_2D,
        gles11::TEXTURE_MIN_FILTER,
        gles11::LINEAR as _,
    );
    gles.TexParameteri(
        gles11::TEXTURE_2D,
        gles11::TEXTURE_MAG_FILTER,
        gles11::LINEAR as _,
    );

    // iOS and PowerVR only support NPOT texture with CLAMP_TO_EDGE
    // It doesn't matter for texture data from an image, we don't
    // want to deal with striping from NPOT to POT conversion.
    gles.TexParameteri(
        gles11::TEXTURE_2D,
        gles11::TEXTURE_WRAP_S,
        gles11::CLAMP_TO_EDGE as _,
    );
    gles.TexParameteri(
        gles11::TEXTURE_2D,
        gles11::TEXTURE_WRAP_T,
        gles11::CLAMP_TO_EDGE as _,
    );
}
