/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `UIGraphics.h`

use crate::dyld::{export_c_func, FunctionExports};
use crate::frameworks::core_graphics::cg_context::{
    paint_ui_rect, CGBlendMode, kCGBlendModeCopy,
    CGContextRef, CGContextRelease, CGContextRetain, CGContextScaleCTM,
};
use crate::frameworks::core_graphics::cg_bitmap_context::{
    CGBitmapContextCreate, CGBitmapContextCreateImage,
};
use crate::frameworks::core_graphics::cg_color_space::{
    CGColorSpaceCreateDeviceRGB, CGColorSpaceRelease,
};
use crate::frameworks::core_graphics::cg_image::{
    kCGImageAlphaPremultipliedLast, CGImageRelease,
};
use crate::frameworks::core_graphics::{CGFloat, CGRect, CGSize};
use crate::mem::Ptr;
use crate::objc::{id, msg_class, nil};
use crate::Environment;

#[derive(Default)]
pub(super) struct State {
    pub(super) context_stack: Vec<CGContextRef>,
    // Non-owning. The outer drawLayer call already pushed this context.
    pub(super) view_context: Option<CGContextRef>,
    pub(super) image_contexts: Vec<CGContextRef>,
    focused_context_events: u8,
}

fn log_focused_context_event(env: &mut Environment, event: &str, context: CGContextRef) {
    if !matches!(
        env.bundle.bundle_identifier_optional(),
        Some("com.geekbeach.amonsteratemyhomework" | "com.gamevil.airpenguin")
    ) {
        return;
    }
    let (sequence, depth, image_depth) = {
        let state = &mut env.framework_state.uikit.ui_graphics;
        if state.focused_context_events >= 96 {
            return;
        }
        state.focused_context_events += 1;
        (
            state.focused_context_events,
            state.context_stack.len(),
            state.image_contexts.len(),
        )
    };
    let regs = env.cpu.regs();
    log!(
        "Focused UIKit graphics-context diagnostic: sequence={sequence} event={event} context={context:?} stack_depth={depth} image_depth={image_depth} thread={} pc={:#010x} lr={:#010x}",
        env.current_thread,
        regs[crate::cpu::Cpu::PC],
        regs[crate::cpu::Cpu::LR]
    );
}

pub fn UIGraphicsPushContext(env: &mut Environment, context: CGContextRef) {
    CGContextRetain(env, context);
    env.framework_state
        .uikit
        .ui_graphics
        .context_stack
        .push(context);
    log_focused_context_event(env, "push", context);
}
pub fn UIGraphicsPopContext(env: &mut Environment) {
    let context = env.framework_state.uikit.ui_graphics.context_stack.pop();
    let context = context.unwrap();
    log_focused_context_event(env, "pop", context);
    CGContextRelease(env, context);
}
pub fn UIGraphicsGetCurrentContext(env: &mut Environment) -> CGContextRef {
    let context = env.framework_state
        .uikit
        .ui_graphics
        .context_stack
        .last()
        .copied()
        .unwrap_or(nil);
    if context.is_null() {
        log_focused_context_event(env, "get-nil", context);
    }
    context
}

fn UIRectFrame(env: &mut Environment, rect: CGRect) {
    UIRectFrameUsingBlendMode(env, rect, kCGBlendModeCopy);
}

fn UIRectFrameUsingBlendMode(env: &mut Environment, rect: CGRect, mode: CGBlendMode) {
    let context = UIGraphicsGetCurrentContext(env);
    paint_ui_rect(env, context, rect, mode, true);
}

fn UIRectFill(env: &mut Environment, rect: CGRect) {
    UIRectFillUsingBlendMode(env, rect, kCGBlendModeCopy);
}

fn UIRectFillUsingBlendMode(env: &mut Environment, rect: CGRect, mode: CGBlendMode) {
    let context = UIGraphicsGetCurrentContext(env);
    paint_ui_rect(env, context, rect, mode, false);
}

fn UIGraphicsBeginImageContext(env: &mut Environment, size: CGSize) {
    UIGraphicsBeginImageContextWithOptions(env, size, false, 1.0)
}

fn UIGraphicsBeginImageContextWithOptions(
    env: &mut Environment,
    size: CGSize,
    opaque: bool,
    scale: CGFloat,
) {
    assert!(size.width > 0.0 && size.height > 0.0);
    let scale = if scale == 0.0 {
        let screen: id = msg_class![env; UIScreen mainScreen];
        crate::objc::msg![env; screen scale]
    } else {
        scale
    };
    assert!(scale > 0.0 && scale.is_finite());
    let width = (size.width * scale).ceil() as u32;
    let height = (size.height * scale).ceil() as u32;
    let color_space = CGColorSpaceCreateDeviceRGB(env);
    let bitmap_info = if opaque {
        crate::frameworks::core_graphics::cg_image::kCGImageAlphaNoneSkipLast
    } else {
        kCGImageAlphaPremultipliedLast
    };
    let context = CGBitmapContextCreate(
        env,
        Ptr::null(),
        width,
        height,
        8,
        0,
        color_space,
        bitmap_info,
    );
    CGColorSpaceRelease(env, color_space);
    assert!(!context.is_null());
    if scale != 1.0 {
        CGContextScaleCTM(env, context, scale, scale);
    }
    UIGraphicsPushContext(env, context);
    CGContextRelease(env, context);
    env.framework_state
        .uikit
        .ui_graphics
        .image_contexts
        .push(context);
    log_focused_context_event(env, "begin-image", context);
}

fn UIGraphicsGetImageFromCurrentImageContext(env: &mut Environment) -> id {
    let context = UIGraphicsGetCurrentContext(env);
    if context.is_null()
        || env
            .framework_state
            .uikit
            .ui_graphics
            .image_contexts
            .last()
            .copied()
            != Some(context)
    {
        return nil;
    }
    let image = CGBitmapContextCreateImage(env, context);
    let ui_image: id = msg_class![env; UIImage imageWithCGImage:image];
    CGImageRelease(env, image);
    ui_image
}

fn UIGraphicsEndImageContext(env: &mut Environment) {
    let context = env
        .framework_state
        .uikit
        .ui_graphics
        .image_contexts
        .pop()
        .expect("UIGraphicsEndImageContext without a matching begin");
    log_focused_context_event(env, "end-image", context);
    assert_eq!(UIGraphicsGetCurrentContext(env), context);
    UIGraphicsPopContext(env);
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(UIRectFrame(_)),
    export_c_func!(UIRectFrameUsingBlendMode(_, _)),
    export_c_func!(UIRectFill(_)),
    export_c_func!(UIRectFillUsingBlendMode(_, _)),
    export_c_func!(UIGraphicsPushContext(_)),
    export_c_func!(UIGraphicsPopContext()),
    export_c_func!(UIGraphicsGetCurrentContext()),
    export_c_func!(UIGraphicsBeginImageContext(_)),
    export_c_func!(UIGraphicsBeginImageContextWithOptions(_, _, _)),
    export_c_func!(UIGraphicsGetImageFromCurrentImageContext()),
    export_c_func!(UIGraphicsEndImageContext()),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dev_244_image_context_lifecycle_is_balanced_and_extracts_image() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        UIGraphicsBeginImageContext(
            env,
            CGSize {
                width: 8.0,
                height: 4.0,
            },
        );
        assert!(!UIGraphicsGetCurrentContext(env).is_null());
        assert_ne!(UIGraphicsGetImageFromCurrentImageContext(env), nil);
        UIGraphicsEndImageContext(env);
        assert!(UIGraphicsGetCurrentContext(env).is_null());
    }
}

#[test]
fn phase23_image_view_pair() {
    use crate::objc::{msg, release};
    let env = &mut Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let mut image = |width| {
        UIGraphicsBeginImageContext(env, CGSize { width, height: 3.0 });
        let snapshot = UIGraphicsGetImageFromCurrentImageContext(env);
        UIGraphicsEndImageContext(env);
        snapshot
    };
    let a = image(8.0);
    let b = image(7.0);
    let v: id = msg_class![env; UIImageView alloc];
    let v: id = msg![env; v initWithImage:a highlightedImage:b];
    let layer: id = msg![env; v layer];
    for (state, expected) in [(false, a), (true, b), (false, a)] {
        () = msg![env; v setHighlighted:state];
        let contents: id = msg![env; layer contents];
        let cg: id = msg![env; expected CGImage];
        assert_eq!(contents, cg);
        let frame: crate::frameworks::core_graphics::CGRect = msg![env; v frame];
        let width = frame.size.width;
        assert_eq!(width, 8.0);
    }
    release(env, v);
    release(env, pool);
}

#[cfg(test)]
#[test]
fn phase23_pattern_background() {
    use crate::frameworks::core_graphics::{
        cg_context::{CGContextFillRect, CGContextSetRGBFillColor},
        cg_image::borrow_image, CGPoint, CGRect,
    };
    use crate::objc::{msg, release};
    let env = &mut Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let rect = |width, height| CGRect {
        origin: CGPoint { x: 0.0, y: 0.0 },
        size: CGSize { width, height },
    };
    UIGraphicsBeginImageContext(env, rect(2.0, 1.0).size);
    let ctx = UIGraphicsGetCurrentContext(env);
    CGContextSetRGBFillColor(env, ctx, 1.0, 0.0, 0.0, 1.0);
    CGContextFillRect(env, ctx, rect(1.0, 1.0));
    let tile = UIGraphicsGetImageFromCurrentImageContext(env);
    UIGraphicsEndImageContext(env);
    let color: id = msg_class![env; UIColor colorWithPatternImage:tile];
    assert_eq!(super::ui_color::get_rgba(&env.objc, color), (1., 0., 0., 1.));
    assert!(super::ui_color::solid_layer_color(env, color).is_none());
    let frame = rect(5.0, 2.0);
    let view: id = msg_class![env; UIView alloc];
    let view: id = msg![env; view initWithFrame:frame];
    () = msg![env; view setBackgroundColor:color];
    let stored: id = msg![env; view backgroundColor];
    assert_eq!(stored, color);
    let layer: id = msg![env; view layer];
    release(env, pool);
    let pool: id = msg_class![env; NSAutoreleasePool new];
    UIGraphicsBeginImageContext(env, frame.size);
    let ctx = UIGraphicsGetCurrentContext(env);
    for show in [true, false] {
        if !show {
            () = msg![env; view setBackgroundColor:nil];
            let cleared: id = msg![env; view backgroundColor];
            assert_eq!(cleared, nil);
        }
        () = msg![env; view drawLayer:layer inContext:ctx];
        let image = UIGraphicsGetImageFromCurrentImageContext(env);
        let cg: id = msg![env; image CGImage];
        let data = borrow_image(&env.objc, cg).pixels();
        assert_eq!(data.len(), 40);
        for (i, pixel) in data.chunks_exact(4).enumerate() {
            let filled = show && (i % 5) % 2 == 0;
            assert_eq!(pixel, if filled { &[255, 0, 0, 255] } else { &[0, 0, 0, 0] });
        }
    }
    UIGraphicsEndImageContext(env);
    release(env, view);
    release(env, pool);
}

#[cfg(test)]
#[test]
fn phase26_view_rows_follow_view_scope_only() {
    use crate::frameworks::core_graphics::{
        cg_context::CGContextDrawImage, cg_image, CGPoint, CGRect,
    };
    use crate::objc::{msg, release};
    let env = &mut Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let source = vec![
        255, 0, 0, 255, 0, 255, 0, 255,
        0, 0, 255, 255, 255, 255, 0, 255,
    ];
    let reversed = [&source[8..], &source[..8]].concat();
    let bitmap = crate::image::Image::from_pixel_vec(source.clone(), (2, 2));
    let cg = cg_image::from_image(env, bitmap);
    let image: id = msg_class![env; UIImage imageWithCGImage:cg];
    let rect = CGRect {
        origin: CGPoint { x: 0.0, y: 0.0 },
        size: CGSize { width: 2.0, height: 2.0 },
    };
    let sample = |env: &mut Environment| {
        let snapshot = UIGraphicsGetImageFromCurrentImageContext(env);
        let raw: id = msg![env; snapshot CGImage];
        cg_image::borrow_image(&env.objc, raw).pixels().to_vec()
    };
    UIGraphicsBeginImageContext(env, rect.size);
    let ctx = UIGraphicsGetCurrentContext(env);
    CGContextDrawImage(env, ctx, rect, cg);
    let normal = sample(env);
    assert_eq!(normal, source);
    let opposite = reversed;
    env.framework_state.uikit.ui_graphics.view_context = Some(ctx);
    () = msg![env; image drawInRect:rect];
    assert_eq!(sample(env), opposite);
    UIGraphicsBeginImageContext(env, rect.size);
    () = msg![env; image drawAtPoint:(rect.origin)];
    assert_eq!(sample(env), normal);
    UIGraphicsEndImageContext(env);
    CGContextDrawImage(env, ctx, rect, cg);
    assert_eq!(sample(env), normal);
    () = msg![env; image drawAtPoint:(rect.origin)];
    assert_eq!(sample(env), opposite);
    env.framework_state.uikit.ui_graphics.view_context = None;
    () = msg![env; image drawInRect:rect];
    assert_eq!(sample(env), normal);
    UIGraphicsEndImageContext(env);
    CGImageRelease(env, cg);
    release(env, pool);
}

#[test]
fn phase28_fit_width_measure_draw_and_clip() {
    use crate::frameworks::core_graphics::{cg_image::borrow_image, CGPoint};
    use crate::frameworks::foundation::ns_string::from_rust_string;
    use crate::objc::{msg, release};
    let env = &mut Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let label = from_rust_string(env, "High Score".to_owned());
    let font: id = msg_class![env; UIFont systemFontOfSize:22.0f32];
    let actual = env.mem.alloc(4).cast::<CGFloat>();
    let mode = 2i32;
    let point = CGPoint { x: 4.0, y: 2.0 };
    let normal: CGSize = msg![env; label sizeWithFont:font];
    let absent: crate::mem::MutPtr<CGFloat> = Ptr::null();
    let wide: CGSize = msg![env; label sizeWithFont:font minFontSize:9.0f32
        actualFontSize:absent forWidth:300.0f32 lineBreakMode:mode];
    assert!(wide.width == normal.width);
    let full: CGSize = msg![env; label sizeWithFont:font forWidth:300.0f32 lineBreakMode:mode];
    assert_eq!(full, normal);
    let short: CGSize = msg![env; label sizeWithFont:font forWidth:39.0f32 lineBreakMode:mode];
    assert!(short.width > 0.0 && short.width <= 39.0 && short.height == normal.height);
    let width = 39.0f32;
    let measured: CGSize = msg![env; label sizeWithFont:font minFontSize:12.0f32
        actualFontSize:actual forWidth:width lineBreakMode:mode];
    assert_eq!(env.mem.read(actual), 12.0);
    let mut rows = Vec::new();
    for adjustment in [0i32, 1, 2] {
        env.mem.write(actual, -1.0);
        UIGraphicsBeginImageContext(env, CGSize { width: 96.0, height: 48.0 });
        let ctx = UIGraphicsGetCurrentContext(env);
        crate::frameworks::core_graphics::cg_context::CGContextSetRGBFillColor(
            env, ctx, 1.0, 1.0, 1.0, 1.0,
        );
        let drawn: CGSize = msg![env; label drawAtPoint:point forWidth:width withFont:font
            minFontSize:12.0f32 actualFontSize:actual lineBreakMode:mode baselineAdjustment:adjustment];
        assert_eq!(env.mem.read(actual), 12.0);
        assert!(drawn.width == measured.width);
        assert!(drawn.height == measured.height);
        let image = UIGraphicsGetImageFromCurrentImageContext(env);
        let cg: id = msg![env; image CGImage];
        let data = borrow_image(&env.objc, cg).pixels();
        let mut first = None;
        for (i, pixel) in data.chunks_exact(4).enumerate() {
            if pixel[3] > 0 {
                assert!((4..43).contains(&(i % 96)));
                first.get_or_insert(i / 96);
            }
        }
        let expected = data.to_vec();
        let first_row = first.expect("ink");
        if adjustment == 2 {
            assert!(first_row < 12, "top-aligned text must begin near the top");
        }
        rows.push(first_row);
        UIGraphicsEndImageContext(env);
        UIGraphicsBeginImageContext(env, CGSize { width: 96.0, height: 48.0 });
        let ctx = UIGraphicsGetCurrentContext(env);
        crate::frameworks::core_graphics::cg_context::CGContextSetRGBFillColor(
            env, ctx, 1.0, 1.0, 1.0, 1.0,
        );
        let fixed: CGSize = msg![env; label drawAtPoint:point forWidth:width withFont:font
            fontSize:12.0f32 lineBreakMode:mode baselineAdjustment:adjustment];
        assert_eq!((fixed.width, fixed.height), (drawn.width, drawn.height));
        let image = UIGraphicsGetImageFromCurrentImageContext(env);
        let cg: id = msg![env; image CGImage];
        assert!(borrow_image(&env.objc, cg).pixels() == expected.as_slice());
        UIGraphicsEndImageContext(env);
    }
    assert!(rows[0] != rows[2] && rows[1] != rows[2]);
    let original: CGFloat = msg![env; font pointSize];
    assert_eq!(original, 22.0);
    env.mem.free(actual.cast());
    release(env, label);
    release(env, pool);
    env.mem.free(stack);
}

#[test]
fn empty_ui_image_has_no_extent_or_pixels() {
    use crate::objc::{msg, release};
    use crate::frameworks::core_graphics::{CGPoint, CGRect};
    let env = &mut Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(4096);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 4096;
    let empty: id = msg_class![env; UIImage new];
    let size: CGSize = msg![env; empty size];
    assert_eq!(size, CGSize::default());
    let rect = CGRect { origin: CGPoint::default(), size: CGSize { width: 20., height: 10. } };
    UIGraphicsBeginImageContext(env, rect.size);
    () = msg![env; empty drawInRect:rect];
    () = msg![env; empty drawAtPoint:(rect.origin)];
    () = msg![env; empty drawAsPatternInRect:rect];
    UIGraphicsEndImageContext(env);
    release(env, empty);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
    env.mem.free(stack);
}
