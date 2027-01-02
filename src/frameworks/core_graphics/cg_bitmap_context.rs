/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `CGBitmapContext.h`

use super::cg_affine_transform::{CGAffineTransform, CGAffineTransformIdentity};
use super::cg_color_space::{
    get_static_color_space, kCGColorSpaceGenericGray, kCGColorSpaceGenericRGB,
    CGColorSpaceHostObject, CGColorSpaceRef,
};
use super::cg_context::{
    blend_mode_name, kCGBlendModeClear, kCGBlendModeColor, kCGBlendModeCopy, kCGBlendModeDarken, kCGBlendModeLighten,
    kCGBlendModeMultiply, kCGBlendModeNormal, kCGBlendModeScreen, kCGBlendModeSourceAtop,
    kCGBlendModeSourceIn, kCGBlendModeSourceOut, CGBlendMode, CGContextHostObject, CGContextRef,
    CGContextSubclass,
};
use super::cg_image::{
    self, kCGBitmapAlphaInfoMask, kCGBitmapByteOrderMask, kCGImageAlphaFirst, kCGImageAlphaLast,
    kCGImageAlphaNone, kCGImageAlphaNoneSkipFirst, kCGImageAlphaNoneSkipLast, kCGImageAlphaOnly,
    kCGImageAlphaPremultipliedFirst, kCGImageAlphaPremultipliedLast, kCGImageByteOrder32Big,
    kCGImageByteOrder32Little, kCGImageByteOrderDefault, CGBitmapInfo, CGImageAlphaInfo,
    CGImageByteOrderInfo, CGImageRef,
};
use super::cg_path::kCGLineCapButt;
use super::{CGFloat, CGPoint, CGRect};
use crate::dyld::{export_c_func, FunctionExports};
use crate::image::{gamma_decode, gamma_encode, Image};
use crate::mem::{GuestUSize, Mem, MutVoidPtr, Ptr};
use crate::objc::ObjC;
use crate::Environment;

#[derive(Copy, Clone)]
pub(super) struct CGBitmapContextData {
    pub(super) data: MutVoidPtr,
    pub(super) data_is_owned: bool,
    width: GuestUSize,
    height: GuestUSize,
    bits_per_component: GuestUSize,
    bytes_per_row: GuestUSize,
    color_space: &'static str,
    alpha_info: CGImageAlphaInfo,
    byte_order: CGImageByteOrderInfo,
}

pub(super) struct TransparencyGroup {
    pub(super) parent: CGBitmapContextData,
    shadow: Option<super::cg_context::Shadow>,
    alpha: CGFloat,
    mode: CGBlendMode,
    clips: Vec<super::cg_context::ClipPath>,
}

// Draw into a transparent buffer in device space. Applying the parent
// opacity, clip and shadow when each child is painted would darken overlaps.
pub(super) fn begin_group(env: &mut Environment, context: CGContextRef) {
    let ctx = env.objc.borrow_mut::<CGContextHostObject>(context);
    let CGContextSubclass::CGBitmapContext(parent) = ctx.subclass;
    let mut layer = parent;
    // Opaque targets need a separate coverage channel inside the group.
    if pixel_offsets(&parent).3.is_none() {
        layer.alpha_info = kCGImageAlphaPremultipliedLast;
        layer.byte_order = kCGImageByteOrderDefault;
        layer.bytes_per_row = layer.width.checked_mul(bytes_per_pixel(&layer)).unwrap();
    }
    layer.data = env.mem.calloc(layer.bytes_per_row.checked_mul(layer.height).unwrap());
    layer.data_is_owned = true;
    ctx.groups.push(TransparencyGroup {
        parent,
        shadow: ctx.shadow.take(),
        alpha: std::mem::replace(&mut ctx.global_alpha, 1.0),
        mode: std::mem::replace(&mut ctx.blend_mode, kCGBlendModeNormal),
        clips: std::mem::take(&mut ctx.clip_paths),
    });
    ctx.subclass = CGContextSubclass::CGBitmapContext(layer);
}

pub(super) fn end_group(env: &mut Environment, context: CGContextRef) {
    let ctx = env.objc.borrow_mut::<CGContextHostObject>(context);
    let group = ctx.groups.pop().expect("Unbalanced end of transparency layer");
    let CGContextSubclass::CGBitmapContext(layer) = ctx.subclass;
    ctx.subclass = CGContextSubclass::CGBitmapContext(group.parent);
    ctx.blend_mode = group.mode;
    ctx.global_alpha = group.alpha;
    ctx.shadow = group.shadow;
    ctx.clip_paths = group.clips;
    let mut bytes = get_pixels(&layer, &mut env.mem).to_vec();
    env.mem.free(layer.data);
    let bpp = bytes_per_pixel(&layer);
    let mut dst = CGBitmapContextDrawer::new(&env.objc, &mut env.mem, context);
    dst.paint(|drawer| {
        for row in 0..layer.height {
            for x in 0..layer.width {
                let offset = (row * layer.bytes_per_row + x * bpp) as usize;
                let pixel = get_pixel(&layer, &mut bytes, offset);
                if pixel.3 == 0.0 && group.mode == kCGBlendModeNormal {
                    continue;
                }
                let pos = (x as i32, (layer.height - 1 - row) as i32);
                if pixel_offsets(&group.parent).3.is_none() {
                    if pixel.3 != 0.0 {
                        let scale = |v| gamma_decode((gamma_encode(v) / pixel.3).min(1.0));
                        let mut source = (scale(pixel.0), scale(pixel.1), scale(pixel.2), pixel.3);
                        if group.parent.color_space == kCGColorSpaceGenericRGB {
                            let dst_index = (row * group.parent.bytes_per_row + x * bytes_per_pixel(&group.parent)) as usize;
                            let old = get_pixel(&group.parent, drawer.pixels, dst_index);
                            source = blend_straight(old, source, group.mode);
                        }
                        drawer.put_pixel(pos, source, true);
                    }
                } else {
                    drawer.put_pixel(pos, pixel, true);
                }
            }
        }
    });
}

pub fn CGBitmapContextCreate(
    env: &mut Environment,
    data: MutVoidPtr,
    width: GuestUSize,
    height: GuestUSize,
    bits_per_component: GuestUSize,
    bytes_per_row: GuestUSize,
    color_space: CGColorSpaceRef,
    bitmap_info: u32,
) -> CGContextRef {
    env.diagnostic_campaign_event(
        "bitmap-context",
        "CGBitmapContextCreate arguments: data,width,height,bpc,row-bytes,color-space,bitmap-info",
        [
            data.to_bits(),
            width,
            height,
            bits_per_component,
            bytes_per_row,
            color_space.to_bits(),
            bitmap_info,
            0,
        ],
    );
    // Core Graphics rejects degenerate bitmap storage. In particular, it must
    // not derive a stride or touch a caller-owned buffer for zero geometry.
    if width == 0 || height == 0 {
        return Ptr::null();
    }
    assert!(bits_per_component == 8); // TODO: support other bit depths

    let color_space = if color_space.is_null() {
        assert_eq!(
            bitmap_info, kCGImageAlphaOnly,
            "NULL color space requires alpha-only bitmap"
        );
        // Internal marker only; this is not a fabricated guest color space.
        "alpha-only"
    } else {
        env.objc.borrow::<CGColorSpaceHostObject>(color_space).name
    };

    let unsupported_format = || {
        panic!(
            "Unsupported CGBitmapContext format: color-space={color_space:?} bitmap-info={bitmap_info:#010x} width={width} height={height} bits-per-component={bits_per_component} bytes-per-row={bytes_per_row} data={data:?}"
        )
    };
    let component_count = match color_space {
        "alpha-only" => 1,
        kCGColorSpaceGenericRGB => components_for_rgb(bitmap_info)
            .unwrap_or_else(|()| unsupported_format()),
        kCGColorSpaceGenericGray => components_for_gray(bitmap_info)
            .unwrap_or_else(|()| unsupported_format()),
        _ => unimplemented!("support other color spaces"),
    };
    let minimum_bytes_per_row = width.checked_mul(component_count).unwrap();
    if !data.is_null() && (bytes_per_row == 0 || bytes_per_row < minimum_bytes_per_row) {
        return Ptr::null();
    }

    let (data, data_is_owned, bytes_per_row) = if data.is_null() {
        let bytes_per_row = if bytes_per_row == 0 {
            minimum_bytes_per_row
        } else {
            bytes_per_row
        };
        let total_size = bytes_per_row.checked_mul(height).unwrap();
        let data = env.mem.alloc(total_size);
        (data, true, bytes_per_row)
    } else {
        assert!(bytes_per_row != 0);
        (data, false, bytes_per_row)
    };

    assert!(bytes_per_row >= minimum_bytes_per_row);
    let host_object = CGContextHostObject {
        shadow: None,
        subclass: CGContextSubclass::CGBitmapContext(CGBitmapContextData {
            data,
            data_is_owned,
            width,
            height,
            bits_per_component,
            bytes_per_row,
            color_space,
            alpha_info: bitmap_info & kCGBitmapAlphaInfoMask,
            byte_order: bitmap_info & kCGBitmapByteOrderMask,
        }),
        // TODO: is this the correct default?
        fill_gray: true,
        stroke_gray: true,
        rgb_fill_color: (0.0, 0.0, 0.0, 1.0),
        rgb_stroke_color: (0.0, 0.0, 0.0, 1.0),
        font: Ptr::null(),
        font_size: 14.0,
        transform: CGAffineTransformIdentity,
        blend_mode: kCGBlendModeNormal,
        text_transform: None,
        text_position: CGPoint { x: 0.0, y: 0.0 },
        text_drawing_mode: super::cg_context::kCGTextFill,
        text_encoding: 0,
        state_stack: Vec::new(),
        global_alpha: 1.0,
        groups: Vec::new(),
        line_cap: kCGLineCapButt,
        line_join: super::cg_path::kCGLineJoinMiter,
        miter_limit: 10.0,
        line_width: 1.0,
        rendering_intent: 0,
        path: Ptr::null(),
        clip_paths: Vec::new(),
        should_antialias: true,
        allows_antialiasing: true,
    };
    let isa = env
        .objc
        .get_known_class("_touchHLE_CGContext", &mut env.mem);
    env.objc
        .alloc_object(isa, Box::new(host_object), &mut env.mem)
}

fn CGBitmapContextGetData(env: &mut Environment, context: CGContextRef) -> MutVoidPtr {
    let host_obj = env.objc.borrow::<CGContextHostObject>(context);
    let CGContextSubclass::CGBitmapContext(bitmap_data) = host_obj.subclass;
    bitmap_data.data
}

pub fn CGBitmapContextGetWidth(env: &mut Environment, context: CGContextRef) -> GuestUSize {
    let host_obj = env.objc.borrow::<CGContextHostObject>(context);
    let CGContextSubclass::CGBitmapContext(bitmap_data) = host_obj.subclass;
    bitmap_data.width
}

pub fn CGBitmapContextGetHeight(env: &mut Environment, context: CGContextRef) -> GuestUSize {
    let host_obj = env.objc.borrow::<CGContextHostObject>(context);
    let CGContextSubclass::CGBitmapContext(bitmap_data) = host_obj.subclass;
    bitmap_data.height
}

fn CGBitmapContextGetBytesPerRow(env: &mut Environment, context: CGContextRef) -> GuestUSize {
    let host_obj = env.objc.borrow::<CGContextHostObject>(context);
    let CGContextSubclass::CGBitmapContext(bitmap_data) = host_obj.subclass;
    bitmap_data.bytes_per_row
}

pub fn CGBitmapContextCreateImage(env: &mut Environment, context: CGContextRef) -> CGImageRef {
    // Core Graphics treats a NULL context as an invalid input and returns
    // NULL. This is especially important after a rejected bitmap creation:
    // callers must not turn that earlier validation result into a host panic.
    if context.is_null() {
        return Ptr::null();
    }
    // TODO: Image::from_pixel_vec() should not exist, and this function should
    // support any bitmap format.
    let host_obj = env.objc.borrow::<CGContextHostObject>(context);
    let CGContextSubclass::CGBitmapContext(bitmap_data) = host_obj.subclass;
    if bitmap_data.alpha_info == kCGImageAlphaOnly {
        let mut pixels = Vec::new();
        for row in env
            .mem
            .bytes_at(
                bitmap_data.data.cast(),
                bitmap_data
                    .bytes_per_row
                    .checked_mul(bitmap_data.height)
                    .unwrap(),
            )
            .chunks(bitmap_data.bytes_per_row as usize)
        {
            for &alpha in &row[..bitmap_data.width as usize] {
                pixels.extend([0, 0, 0, alpha]);
            }
        }
        return cg_image::from_image(
            env,
            Image::from_pixel_vec(pixels, (bitmap_data.width, bitmap_data.height)),
        );
    }
    if bitmap_data.bits_per_component == 8
        && bitmap_data.color_space == kCGColorSpaceGenericGray
        && bitmap_data.alpha_info == kCGImageAlphaNone
    {
        let row_bytes = env.mem.bytes_at(
            bitmap_data.data.cast(),
            bitmap_data.bytes_per_row * bitmap_data.height,
        );
        let mut pixels =
            Vec::with_capacity((bitmap_data.width * bitmap_data.height * 4) as usize);
        for row in row_bytes.chunks(bitmap_data.bytes_per_row as usize) {
            for &gray in &row[..bitmap_data.width as usize] {
                pixels.extend([gray, gray, gray, 255]);
            }
        }
        return cg_image::from_gray_snapshot(
            env,
            Image::from_pixel_vec(pixels, (bitmap_data.width, bitmap_data.height)),
        );
    }
    assert!(
        bitmap_data.bits_per_component == 8
            && bitmap_data.color_space == kCGColorSpaceGenericRGB
            && matches!(
                bitmap_data.alpha_info,
                kCGImageAlphaNoneSkipLast
                    | kCGImageAlphaPremultipliedLast
                    | kCGImageAlphaNoneSkipFirst
                    | kCGImageAlphaPremultipliedFirst
            )
    );
    // Convert to RGBA.
    let (r, g, b, a) = pixel_offsets(&bitmap_data);
    let row_bytes = env.mem.bytes_at(
        bitmap_data.data.cast(),
        bitmap_data.bytes_per_row * bitmap_data.height,
    );
    let mut pixels = Vec::with_capacity((bitmap_data.width * bitmap_data.height * 4) as usize);
    for row in row_bytes.chunks(bitmap_data.bytes_per_row as usize) {
        for pixel in row[..(bitmap_data.width * 4) as usize].chunks(4) {
            pixels.extend([pixel[r], pixel[g], pixel[b], a.map_or(255, |a| pixel[a])]);
        }
    }
    cg_image::from_image(
        env,
        Image::from_pixel_vec(pixels, (bitmap_data.width, bitmap_data.height)),
    )
}

fn components_for_rgb(bitmap_info: CGBitmapInfo) -> Result<GuestUSize, ()> {
    let byte_order = bitmap_info & kCGBitmapByteOrderMask;
    if byte_order == kCGImageByteOrder32Little {
        // Only makes sense for 4-byte pixels. See pixel_offsets.
        return match components_for_rgb(bitmap_info & !kCGBitmapByteOrderMask) {
            Ok(4) => Ok(4),
            _ => Err(()),
        };
    }
    if byte_order != kCGImageByteOrderDefault && byte_order != kCGImageByteOrder32Big {
        return Err(()); // TODO: handle other byte orders
    }

    let alpha_info = bitmap_info & kCGBitmapAlphaInfoMask;
    if (alpha_info | byte_order) != bitmap_info {
        return Err(()); // TODO: handle other cases (float)
    }
    match alpha_info & kCGBitmapAlphaInfoMask {
        kCGImageAlphaNone => Ok(3), // RGB
        kCGImageAlphaPremultipliedLast
        | kCGImageAlphaPremultipliedFirst
        | kCGImageAlphaLast
        | kCGImageAlphaFirst
        | kCGImageAlphaNoneSkipLast
        | kCGImageAlphaNoneSkipFirst => Ok(4), // RGBA/ARGB/RGBX/XRGB
        kCGImageAlphaOnly => Ok(1), // A
        _ => Err(()),               // unknown values
    }
}

fn components_for_gray(bitmap_info: CGBitmapInfo) -> Result<GuestUSize, ()> {
    let byte_order = bitmap_info & kCGBitmapByteOrderMask;
    if byte_order != kCGImageByteOrderDefault && byte_order != kCGImageByteOrder32Big {
        return Err(()); // TODO: handle other byte orders
    }

    let alpha_info = bitmap_info & kCGBitmapAlphaInfoMask;
    if (alpha_info | byte_order) != bitmap_info {
        return Err(()); // TODO: handle other cases (float)
    }
    match alpha_info & kCGBitmapAlphaInfoMask {
        kCGImageAlphaNone => Ok(1), // gray
        kCGImageAlphaPremultipliedLast
        | kCGImageAlphaPremultipliedFirst
        | kCGImageAlphaLast
        | kCGImageAlphaFirst
        | kCGImageAlphaNoneSkipLast
        | kCGImageAlphaNoneSkipFirst => Ok(2), // gray + alpha
        kCGImageAlphaOnly => Ok(1), // A
        _ => Err(()),               // unknown values
    }
}

fn bytes_per_pixel(data: &CGBitmapContextData) -> GuestUSize {
    let &CGBitmapContextData {
        bits_per_component,
        color_space,
        alpha_info,
        ..
    } = data;
    assert!(bits_per_component == 8);
    match color_space {
        "alpha-only" => 1,
        kCGColorSpaceGenericRGB => components_for_rgb(alpha_info).unwrap(),
        kCGColorSpaceGenericGray => components_for_gray(alpha_info).unwrap(),
        _ => unimplemented!("support other color spaces"),
    }
}

fn get_pixels<'a>(data: &CGBitmapContextData, mem: &'a mut Mem) -> &'a mut [u8] {
    let pixel_data_size = data.height.checked_mul(data.bytes_per_row).unwrap();
    mem.bytes_at_mut(data.data.cast(), pixel_data_size)
}

// W3C Compositing and Blending 1, sections 10.2 and 10.2.3.
// The source supplies hue and saturation. Shift all three channels by the
// same amount to preserve backdrop luminance, then clip towards that gray.
fn color_blend_rgb(background: [f32; 3], source: [f32; 3]) -> [f32; 3] {
    let lum = |[r, g, b]: [f32; 3]| 0.30 * r + 0.59 * g + 0.11 * b;
    let light = lum(background).clamp(0.0, 1.0);
    let delta = light - lum(source);
    let rgb = source.map(|c| c + delta);
    let low = rgb[0].min(rgb[1]).min(rgb[2]);
    let high = rgb[0].max(rgb[1]).max(rgb[2]);
    let scale = if low < 0.0 {
        light / (light - low)
    } else if high > 1.0 {
        (1.0 - light) / (high - light)
    } else {
        1.0
    };
    rgb.map(|c| (light + (c - light) * scale).clamp(0.0, 1.0))
}

/// Blends two RGBA non gamma-encoded values, with straight alpha,
/// using a blend mode.
fn blend_straight(
    bg: (f32, f32, f32, f32),
    fg: (f32, f32, f32, f32),
    blend_mode: CGBlendMode,
) -> (f32, f32, f32, f32) {
    if blend_mode == kCGBlendModeClear {
        let remaining = 1.0 - fg.3;
        return (bg.0, bg.1, bg.2, bg.3 * remaining);
    }
    if blend_mode == kCGBlendModeColor {
        if fg.3 == 0.0 { return bg; }
        if bg.3 == 0.0 { return fg; }
        let rgb = color_blend_rgb([bg.0, bg.1, bg.2], [fg.0, fg.1, fg.2]);
        let mix = |c, b| c * (1.0 - bg.3) + b * bg.3;
        let src = (mix(fg.0, rgb[0]), mix(fg.1, rgb[1]), mix(fg.2, rgb[2]), fg.3);
        return blend_straight(bg, src, kCGBlendModeNormal);
    }
    assert_eq!(blend_mode, kCGBlendModeNormal); // TODO
    if fg.3 == 0.0 {
        // If fg.3 == 0.0 we attempt to blend fully transparent color.
        bg
    } else {
        let neg_fg_a = 1.0 - fg.3;
        let new_a = fg.3 + bg.3 * neg_fg_a; // Can't be 0 if fg.3 != 0
        (
            (fg.0 * fg.3 + bg.0 * bg.3 * neg_fg_a) / new_a,
            (fg.1 * fg.3 + bg.1 * bg.3 * neg_fg_a) / new_a,
            (fg.2 * fg.3 + bg.2 * bg.3 * neg_fg_a) / new_a,
            new_a,
        )
    }
}

/// Blends two RGBA non gamma-encoded values, with premultiplied alpha,
/// using a blend mode.
/// See [Blending](https://www.w3.org/TR/compositing-1/#blending) for details.
fn blend_premultiplied(
    bg: (f32, f32, f32, f32),
    fg: (f32, f32, f32, f32),
    blend_mode: CGBlendMode,
) -> (f32, f32, f32, f32) {
    if blend_mode == kCGBlendModeCopy {
        return fg;
    }
    if blend_mode == kCGBlendModeClear {
        let remaining = 1.0 - fg.3;
        return (
            bg.0 * remaining,
            bg.1 * remaining,
            bg.2 * remaining,
            bg.3 * remaining,
        );
    }

    let neg_bg_a = 1.0 - bg.3;
    let neg_fg_a = 1.0 - fg.3;
    let standard_alpha = fg.3 + bg.3 * neg_fg_a;

    // Blend
    let (blend_res, keep_fg_out, keep_bg_out, new_a) = match blend_mode {
        kCGBlendModeNormal => (
            (bg.3 * fg.0, bg.3 * fg.1, bg.3 * fg.2),
            true,
            true,
            standard_alpha,
        ),
        kCGBlendModeColor => {
            if fg.3 == 0.0 { return bg; }
            if bg.3 == 0.0 { return fg; }
            let [r, g, b] = color_blend_rgb(
                [bg.0 / bg.3, bg.1 / bg.3, bg.2 / bg.3],
                [fg.0 / fg.3, fg.1 / fg.3, fg.2 / fg.3],
            );
            let overlap = bg.3 * fg.3;
            ((r * overlap, g * overlap, b * overlap), true, true, standard_alpha)
        }
        kCGBlendModeMultiply => (
            (bg.0 * fg.0, bg.1 * fg.1, bg.2 * fg.2),
            true,
            true,
            standard_alpha,
        ),
        kCGBlendModeScreen => (
            (
                fg.3 * bg.0 + bg.3 * fg.0 - bg.0 * fg.0,
                fg.3 * bg.1 + bg.3 * fg.1 - bg.1 * fg.1,
                fg.3 * bg.2 + bg.3 * fg.2 - bg.2 * fg.2,
            ),
            true,
            true,
            standard_alpha,
        ),
        kCGBlendModeDarken => (
            (
                (fg.3 * bg.0).min(bg.3 * fg.0),
                (fg.3 * bg.1).min(bg.3 * fg.1),
                (fg.3 * bg.2).min(bg.3 * fg.2),
            ),
            true,
            true,
            standard_alpha,
        ),
        kCGBlendModeLighten => (
            (
                (fg.3 * bg.0).max(bg.3 * fg.0),
                (fg.3 * bg.1).max(bg.3 * fg.1),
                (fg.3 * bg.2).max(bg.3 * fg.2),
            ),
            true,
            true,
            standard_alpha,
        ),
        kCGBlendModeSourceIn => (
            (bg.3 * fg.0, bg.3 * fg.1, bg.3 * fg.2),
            false,
            false,
            fg.3 * bg.3,
        ),
        kCGBlendModeSourceOut => ((0.0, 0.0, 0.0), true, false, fg.3 * neg_bg_a),
        kCGBlendModeSourceAtop => ((bg.3 * fg.0, bg.3 * fg.1, bg.3 * fg.2), false, true, bg.3),
        _ => unimplemented!(
            "blend mode {} / {}",
            blend_mode,
            blend_mode_name(blend_mode)
        ),
    };

    // Compose
    let fg_out = if keep_fg_out { neg_bg_a } else { 0.0 };
    let bg_out = if keep_bg_out { neg_fg_a } else { 0.0 };
    (
        fg.0 * fg_out + blend_res.0 + bg.0 * bg_out,
        fg.1 * fg_out + blend_res.1 + bg.1 * bg_out,
        fg.2 * fg_out + blend_res.2 + bg.2 * bg_out,
        new_a,
    )
}

/// per component offsets (r, g, b, a)
fn pixel_offsets(data: &CGBitmapContextData) -> (usize, usize, usize, Option<usize>) {
    let (r, g, b, a) = pixel_offsets_big_endian(data);
    if data.byte_order == kCGImageByteOrder32Little {
        // The same 32-bit pixel with its bytes the other way round.
        (3 - r, 3 - g, 3 - b, a.map(|a| 3 - a))
    } else {
        (r, g, b, a)
    }
}

fn pixel_offsets_big_endian(data: &CGBitmapContextData) -> (usize, usize, usize, Option<usize>) {
    match data.color_space {
        "alpha-only" => (0, 0, 0, Some(0)),
        kCGColorSpaceGenericRGB => {
            match data.alpha_info {
                kCGImageAlphaNone => (0, 1, 2, None),
                kCGImageAlphaPremultipliedLast | kCGImageAlphaLast => (0, 1, 2, Some(3)),
                kCGImageAlphaPremultipliedFirst | kCGImageAlphaFirst => (1, 2, 3, Some(0)),
                kCGImageAlphaNoneSkipLast => (0, 1, 2, None),
                kCGImageAlphaNoneSkipFirst => (1, 2, 3, None),
                kCGImageAlphaOnly => (0, 0, 0, Some(0)),
                _ => unreachable!(), // checked by bytes_per_pixel
            }
        }
        kCGColorSpaceGenericGray => {
            // TODO: this is probably isn't doing RGB to grayscale conversion
            // properly
            match data.alpha_info {
                kCGImageAlphaNone => (0, 0, 0, None),
                kCGImageAlphaPremultipliedLast | kCGImageAlphaLast => (0, 0, 0, Some(1)),
                kCGImageAlphaPremultipliedFirst | kCGImageAlphaFirst => (1, 1, 1, Some(0)),
                kCGImageAlphaNoneSkipLast => (0, 0, 0, None),
                kCGImageAlphaNoneSkipFirst => (1, 1, 1, None),
                kCGImageAlphaOnly => (0, 0, 0, Some(0)),
                _ => unreachable!(), // checked by bytes_per_pixel
            }
        }
        _ => unimplemented!(),
    }
}

/// Get gamma-decoded RGBA value.
fn get_pixel(
    data: &CGBitmapContextData,
    pixels: &mut [u8],
    first_component_idx: usize,
) -> (f32, f32, f32, f32) {
    let pixel_offset = pixel_offsets(data);
    let pixel = (
        pixels[first_component_idx + pixel_offset.0] as f32 / 255.0,
        pixels[first_component_idx + pixel_offset.1] as f32 / 255.0,
        pixels[first_component_idx + pixel_offset.2] as f32 / 255.0,
        if let Some(alpha_offest) = pixel_offset.3 {
            pixels[first_component_idx + alpha_offest] as f32 / 255.0
        } else {
            1.0
        },
    );

    (
        gamma_decode(pixel.0),
        gamma_decode(pixel.1),
        gamma_decode(pixel.2),
        pixel.3,
    )
}

fn put_pixel(
    data: &CGBitmapContextData,
    pixels: &mut [u8],
    coords: (i32, i32),
    pixel: (CGFloat, CGFloat, CGFloat, CGFloat),
    blend: bool,
    blend_mode: CGBlendMode,
    coverage: CGFloat,
) {
    let (x, y) = coords;
    if x < 0 || y < 0 {
        return;
    }
    let (x, y) = (x as GuestUSize, y as GuestUSize);
    if x >= data.width || y >= data.height {
        return;
    }

    // CG's co-ordinate system puts the origin in the bottom-left corner, but it
    // *seems* like the rows are nonetheless in top-to-bottom order?
    let y = data.height - 1 - y;

    let pixel_size = bytes_per_pixel(data);
    let first_component_idx = (y * data.bytes_per_row + x * pixel_size) as usize;

    let bg_pixel = get_pixel(data, pixels, first_component_idx);

    // Blending like this must be done in linear RGB, so this must come before
    // gamma encoding.
    // Copy replaces every destination format, including opaque RGB.
    // The partial-clip interpolation below still applies.
    let (r, g, b, a) = if blend && blend_mode != kCGBlendModeCopy {
        match data.alpha_info {
            kCGImageAlphaNone if data.color_space == kCGColorSpaceGenericGray
                && blend_mode == kCGBlendModeNormal => {
                // Gray samples store coverage directly. A translucent fill
                // darkens an existing gray ramp instead of replacing it.
                let alpha = pixel.3.clamp(0.0, 1.0) * coverage;
                let gray = gamma_encode(pixel.0) * alpha
                    + (pixels[first_component_idx] as f32 / 255.0) * (1.0 - alpha);
                pixels[first_component_idx] = (gray.clamp(0.0, 1.0) * 255.0).round() as u8;
                return;
            }
            kCGImageAlphaNone | kCGImageAlphaNoneSkipFirst | kCGImageAlphaNoneSkipLast
                if blend_mode == kCGBlendModeColor && data.color_space == kCGColorSpaceGenericRGB => {
                blend_straight(bg_pixel, pixel, blend_mode)
            }
            kCGImageAlphaLast | kCGImageAlphaFirst => blend_straight(bg_pixel, pixel, blend_mode),
            kCGImageAlphaPremultipliedLast | kCGImageAlphaPremultipliedFirst => {
                blend_premultiplied(bg_pixel, pixel, blend_mode)
            }
            kCGImageAlphaOnly => blend_premultiplied(
                (0.0, 0.0, 0.0, bg_pixel.3),
                (0.0, 0.0, 0.0, pixel.3),
                blend_mode,
            ),
            _ => {
                assert_eq!(blend_mode, kCGBlendModeNormal); // TODO
                pixel
            }
        }
    } else {
        pixel
    };

    // A partial clip interpolates the operation's result with the old
    // destination. Scaling just the source alpha would lose the destination
    // on clear and copy. Mix straight pixels using associated weights.
    let (r, g, b, a) = if coverage < 1.0 {
        let old = 1.0 - coverage;
        let alpha = bg_pixel.3 * old + a * coverage;
        let (wa, wb) = match data.alpha_info {
            kCGImageAlphaFirst | kCGImageAlphaLast if alpha > 0.0 => {
                (old * bg_pixel.3 / alpha, coverage * a / alpha)
            }
            _ => (old, coverage),
        };
        (
            bg_pixel.0 * wa + r * wb,
            bg_pixel.1 * wa + g * wb,
            bg_pixel.2 * wa + b * wb,
            alpha,
        )
    } else {
        (r, g, b, a)
    };
    // Alpha is always linear.
    let (r, g, b) = (gamma_encode(r), gamma_encode(g), gamma_encode(b));
    let pixel_offset = pixel_offsets(data);
    match data.alpha_info {
        kCGImageAlphaOnly => {
            pixels[first_component_idx] = (a * 255.0) as u8;
        }
        _ => {
            pixels[first_component_idx + pixel_offset.0] = (r * 255.0) as u8;
            pixels[first_component_idx + pixel_offset.1] = (g * 255.0) as u8;
            pixels[first_component_idx + pixel_offset.2] = (b * 255.0) as u8;
            if let Some(alpha_offset) = pixel_offset.3 {
                pixels[first_component_idx + alpha_offset] = (a * 255.0) as u8;
            }
        }
    }
}

/// Abstract interface for use by host code that wants to draw in a bitmap
/// context.
pub struct CGBitmapContextDrawer<'a> {
    global_alpha: CGFloat,
    shadow: Option<super::cg_context::Shadow>,
    coverage: Option<Vec<f32>>,
    bitmap_info: CGBitmapContextData,
    rgb_fill_color: (CGFloat, CGFloat, CGFloat, CGFloat),
    blend_mode: CGBlendMode,
    transform: CGAffineTransform,
    clip_paths: Vec<super::cg_context::ClipPath>,
    pixels: &'a mut [u8],
}
impl CGBitmapContextDrawer<'_> {
    pub fn new<'a>(
        objc: &ObjC,
        mem: &'a mut Mem,
        context: CGContextRef,
    ) -> CGBitmapContextDrawer<'a> {
        let &CGContextHostObject {
            subclass: CGContextSubclass::CGBitmapContext(bitmap_info),
            rgb_fill_color,
            transform,
            blend_mode,
            ref clip_paths,
            global_alpha,
            shadow,
            ..
        } = objc.borrow(context);

        let pixels = get_pixels(&bitmap_info, mem);

        CGBitmapContextDrawer {
            bitmap_info,
            global_alpha,
            shadow,
            coverage: None,
            rgb_fill_color,
            blend_mode,
            transform,
            clip_paths: clip_paths.clone(),
            pixels,
        }
    }

    pub fn width(&self) -> GuestUSize {
        self.bitmap_info.width
    }
    pub fn height(&self) -> GuestUSize {
        self.bitmap_info.height
    }
    /// UIKit image snapshots store row zero at the top. Apply the
    /// device-space reflection to this drawer only, after the caller's CTM.
    pub(crate) fn use_top_left_rows(&mut self) {
        self.transform.b = -self.transform.b;
        self.transform.d = -self.transform.d;
        self.transform.ty = self.height() as CGFloat - self.transform.ty;
    }

    /// How much the current transform scales things up, at least 1. Text is
    /// rasterized at this scale so that it's sharp.
    pub fn transform_scale(&self) -> CGFloat {
        let CGAffineTransform { a, b, c, d, .. } = self.transform;
        a.hypot(b).max(c.hypot(d)).max(1.0)
    }
    // A drawing operation casts one shadow, even for overlapping glyphs.
    // Rasterize alpha before clipping, then clip the displaced mask and source
    // independently. Device offsets are independent of the current transform.
    pub fn paint(&mut self, mut rasterize: impl FnMut(&mut Self)) {
        if let Some(shadow) = self.shadow.filter(|s| s.color.3 > 0.0 && self.blend_mode == kCGBlendModeNormal) {
            let (w, h) = (self.width() as usize, self.height() as usize);
            self.coverage = Some(vec![0.0; w * h]);
            rasterize(self);
            let mut mask = self.coverage.take().unwrap();
            let radius = (shadow.blur.max(0.0) * 0.5).round() as usize;
            if radius > 0 {
                blur_mask(&mut mask, w, h, radius.min(w.max(h)));
            }
            let dx = shadow.offset.width.round() as i32;
            let dy = shadow.offset.height.round() as i32;
            let (r, g, b, a) = shadow.color;
            for (i, coverage) in mask.into_iter().enumerate() {
                if coverage <= 0.0 { continue; }
                let x = ((i % w) as i32).saturating_add(dx);
                let y = ((i / w) as i32).saturating_add(dy);
                let color = self.linear_color((r, g, b, a * coverage));
                self.put_pixel((x, y), color, true);
            }
        }
        rasterize(self);
    }

    /// Get the current fill color. The returned color is linear RGB, not sRGB.
    /// It has premultiplied alpha if the context does.
    pub fn rgb_fill_color(&self) -> (CGFloat, CGFloat, CGFloat, CGFloat) {
        let multiply_by = match self.bitmap_info.alpha_info {
            kCGImageAlphaPremultipliedLast | kCGImageAlphaPremultipliedFirst => {
                self.rgb_fill_color.3
            }
            _ => 1.0,
        };
        // Multiplying before decoding matches the Simulator's output.
        (
            gamma_decode(self.rgb_fill_color.0 * multiply_by),
            gamma_decode(self.rgb_fill_color.1 * multiply_by),
            gamma_decode(self.rgb_fill_color.2 * multiply_by),
            self.rgb_fill_color.3, // alpha is always linear
        )
    }
    /// Convert an sRGB Core Graphics color into this bitmap's linear storage
    /// convention, including premultiplication when required.
    pub fn linear_color(
        &self,
        color: (CGFloat, CGFloat, CGFloat, CGFloat),
    ) -> (CGFloat, CGFloat, CGFloat, CGFloat) {
        let multiply_by = match self.bitmap_info.alpha_info {
            kCGImageAlphaPremultipliedLast | kCGImageAlphaPremultipliedFirst => color.3,
            _ => 1.0,
        };
        (
            gamma_decode(color.0 * multiply_by),
            gamma_decode(color.1 * multiply_by),
            gamma_decode(color.2 * multiply_by),
            color.3,
        )
    }

    pub fn user_point_at_pixel(&self, x: i32, y: i32) -> CGPoint {
        self.transform.invert().apply_to_point(CGPoint {
            x: x as CGFloat + 0.5,
            y: y as CGFloat + 0.5,
        })
    }
    /// Set the pixel at `coords` to `color`. `color` must be linear RGB, not
    /// sRGB! Note that `coords` are absolute: you must do transformation
    /// yourself.
    pub fn put_pixel(
        &mut self,
        coords: (i32, i32),
        color: (CGFloat, CGFloat, CGFloat, CGFloat),
        blend: bool,
    ) {
        if let Some(mask) = &mut self.coverage {
            let (x, y) = coords;
            let w = self.bitmap_info.width;
            if x >= 0 && y >= 0 && (x as u32) < w && (y as u32) < self.bitmap_info.height {
                let dst = &mut mask[y as usize * w as usize + x as usize];
                *dst += (1.0 - *dst) * color.3.clamp(0.0, 1.0);
            }
            return;
        }
        let point = CGPoint {
            x: coords.0 as CGFloat + 0.5,
            y: coords.1 as CGFloat + 0.5,
        };
        let mut coverage = if blend { self.global_alpha } else { 1.0 };
        for clip in &self.clip_paths {
            coverage *= clip.coverage(point);
            if coverage == 0.0 {
                return;
            }
        }
        put_pixel(
            &self.bitmap_info,
            self.pixels,
            coords,
            color,
            blend,
            self.blend_mode,
            coverage,
        )
    }

    /// Takes a [CGRect] and applies the current transform to it, and iterates
    /// over the transformed, clipped, absolute integer pixel co-ordinates in
    /// raster order for the target bitmap while providing floating-point
    /// co-ordinates from (0,0) to (1,1) as a reference for sampling e.g. a
    /// texture.
    pub fn iter_transformed_pixels(
        &self,
        untransformed_rect: CGRect,
    ) -> impl Iterator<Item = ((i32, i32), (f32, f32))> {
        let bounding_rect = self.transform.apply_to_rect(untransformed_rect);

        let x_start = bounding_rect.origin.x.round().max(0.0) as GuestUSize;
        let y_start = bounding_rect.origin.y.round().max(0.0) as GuestUSize;
        let x_end = (bounding_rect.origin.x + bounding_rect.size.width)
            .round()
            .min(self.width() as f32) as GuestUSize;
        let y_end = (bounding_rect.origin.y + bounding_rect.size.height)
            .round()
            .min(self.height() as f32) as GuestUSize;

        let inverse_transform = self.transform.invert();

        // TODO: Doing a matrix multiply per-pixel is not optimally efficient.
        // A scanline rasterizer would be better, though we should probably use
        // an existing library for this.
        (y_start..y_end).flat_map(move |y| {
            (x_start..x_end).flat_map(move |x| {
                let untransformed = inverse_transform.apply_to_point(CGPoint {
                    x: x as f32 + 0.5,
                    y: y as f32 + 0.5,
                });
                let x_within =
                    (untransformed.x - untransformed_rect.origin.x) / untransformed_rect.size.width;
                let y_within = (untransformed.y - untransformed_rect.origin.y)
                    / untransformed_rect.size.height;
                if !(0.0..1.0).contains(&x_within) || !(0.0..1.0).contains(&y_within) {
                    None
                } else {
                    Some(((x as i32, y as i32), (x_within, y_within)))
                }
            })
        })
    }
}

#[cfg(test)]
#[test]
fn test_iter_transformed_pixels() {
    use super::CGSize;

    fn make_context(
        width: GuestUSize,
        height: GuestUSize,
        transform: CGAffineTransform,
    ) -> CGBitmapContextDrawer<'static> {
        CGBitmapContextDrawer {
            bitmap_info: CGBitmapContextData {
                data: crate::mem::Ptr::null(),
                data_is_owned: false,
                width,
                height,
                bits_per_component: 8,
                bytes_per_row: 3 * width,
                color_space: "kCGColorSpaceGenericRGB",
                alpha_info: 0,
                byte_order: kCGImageByteOrderDefault,
            },
            rgb_fill_color: (0.0, 0.0, 0.0, 0.0),
            blend_mode: kCGBlendModeNormal,
            transform,
            clip_paths: Vec::new(),
            pixels: &mut [],
            global_alpha: 1.0,
            shadow: None,
            coverage: None,
        }
    }

    let square_2x2_at_0_0 = CGRect {
        origin: CGPoint { x: 0.0, y: 0.0 },
        size: CGSize {
            width: 2.0,
            height: 2.0,
        },
    };
    let square_2x2_at_2_2 = CGRect {
        origin: CGPoint { x: 2.0, y: 2.0 },
        size: CGSize {
            width: 2.0,
            height: 2.0,
        },
    };
    let square_4x4_at_0_0 = CGRect {
        origin: CGPoint { x: 0.0, y: 0.0 },
        size: CGSize {
            width: 4.0,
            height: 4.0,
        },
    };

    let upright_square_2x2_at_0_0 = [
        ((0, 0), (0.25, 0.25)),
        ((1, 0), (0.75, 0.25)),
        ((0, 1), (0.25, 0.75)),
        ((1, 1), (0.75, 0.75)),
    ];
    let inverted_square_2x2_at_0_0 = [
        ((0, 0), (0.75, 0.75)),
        ((1, 0), (0.25, 0.75)),
        ((0, 1), (0.75, 0.25)),
        ((1, 1), (0.25, 0.25)),
    ];
    let corner_pixel_of_upright_square_2x2_at_1_1 = [((1, 1), (0.25, 0.25))];

    // Constructed by hand so the results are precise
    let rotation_by_180deg = CGAffineTransform {
        a: -1.0,
        c: 0.0,
        b: 0.0,
        d: -1.0,
        tx: 0.0,
        ty: 0.0,
    };

    assert!(make_context(2, 2, CGAffineTransformIdentity)
        .iter_transformed_pixels(square_2x2_at_0_0)
        .eq(upright_square_2x2_at_0_0.into_iter()));
    assert!(
        make_context(2, 2, CGAffineTransform::make_translation(-2.0, -2.0))
            .iter_transformed_pixels(square_2x2_at_2_2)
            .eq(upright_square_2x2_at_0_0.into_iter())
    );
    assert!(
        make_context(2, 2, CGAffineTransform::make_translation(-1.0, -1.0))
            .iter_transformed_pixels(square_2x2_at_2_2)
            .eq(corner_pixel_of_upright_square_2x2_at_1_1.into_iter())
    );
    assert!(make_context(2, 2, CGAffineTransform::make_scale(0.5, 0.5))
        .iter_transformed_pixels(square_4x4_at_0_0)
        .eq(upright_square_2x2_at_0_0.into_iter()));
    assert!(make_context(2, 2, rotation_by_180deg.translate(-2.0, -2.0))
        .iter_transformed_pixels(square_2x2_at_0_0)
        .eq(inverted_square_2x2_at_0_0.into_iter()));
}

/// Implementation of `CGContextFillRect` (`clear` == [false]) and
/// `CGContextClearRect` (`clear` == [true]) for `CGBitmapContext`.
pub(super) fn fill_rect(env: &mut Environment, context: CGContextRef, rect: CGRect, clear: bool) {
    let mut drawer = CGBitmapContextDrawer::new(&env.objc, &mut env.mem, context);
    let color = if clear {
        (0.0, 0.0, 0.0, 0.0)
    } else {
        drawer.rgb_fill_color()
    };
    if clear { drawer.shadow = None; }
    drawer.paint(|drawer| {
        // TODO: correct anti-aliasing
        for ((x, y), _) in drawer.iter_transformed_pixels(rect) {
            drawer.put_pixel((x, y), color, /* blend: */ !clear)
        }
    });

}

/// Implementation of `CGContextFillEllipseInRect`
pub(super) fn fill_ellipse(env: &mut Environment, context: CGContextRef, rect: CGRect) {
    let mut drawer = CGBitmapContextDrawer::new(&env.objc, &mut env.mem, context);
    let color = drawer.rgb_fill_color();

    drawer.paint(|drawer| {
        for ((x, y), (u, v)) in drawer.iter_transformed_pixels(rect) {
            let dx_sqr = (2.0 * u - 1.0).powi(2);
            let dy_sqr = (2.0 * v - 1.0).powi(2);

            // TODO: correct anti-aliasing
            if dx_sqr + dy_sqr <= 1.0 {
                drawer.put_pixel((x, y), color, /* blend: */ true);
            }
        }
    });

}

/// Implementation of `CGContextDrawImage` for `CGBitmapContext`.
pub(super) fn draw_image(
    env: &mut Environment,
    context: CGContextRef,
    rect: CGRect,
    image: CGImageRef,
) {
    draw_image_rows(env, context, rect, image, false);
}

pub(crate) fn draw_image_rows(
    env: &mut Environment,
    context: CGContextRef,
    rect: CGRect,
    image: CGImageRef,
    view_rows: bool,
) {
    let image = cg_image::borrow_image(&env.objc, image);

    let mut drawer = CGBitmapContextDrawer::new(&env.objc, &mut env.mem, context);

    //let _ = std::fs::write(
    //  format!(
    //      "image-{:?}-{:?}.data",
    //      (image as *const _ as *const ()),
    //      image.dimensions()
    //  ),
    //  image.pixels()
    //);

    //let _ = std::fs::write(
    //  format!(
    //      "bitmap-{:?}-{:?}-before.data",
    //      (image as *const _ as *const ()),
    //      (drawer.width(), drawer.height())
    //  ),
    //  &drawer.pixels
    //);

    let (image_width, image_height) = image.dimensions();
    #[cfg(windows)]
    if crate::phase1::automated() {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if true && N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)<96 {
            log!("pixels26 draw {}x{} dst={}x{} addr={:?} ctm={:?} rect={:?} lr={:x}",image_width,image_height,drawer.width(),drawer.height(),drawer.bitmap_info.data,drawer.transform,rect,env.cpu.regs()[14]);
        }
    }

    // TODO: non-nearest-neighbour filtering? (what does CG actually do?)

    drawer.paint(|drawer| {
        for ((x, y), (texel_x, texel_y)) in drawer.iter_transformed_pixels(rect) {
            let texel_x = (image_width as f32 * texel_x) as i32;
            // Quartz orders bitmap and image rows oppositely.
            let sample_y = if view_rows { texel_y } else { 1.0 - texel_y };
            let texel_y = (image_height as f32 * sample_y) as i32;
            // FIXME: might need alpha format conversion here
            if let Some(color) = image.get_pixel((texel_x, texel_y)) {
                drawer.put_pixel((x, y), color, /* blend: */ true)
            }
        }
    });

    //let _ = std::fs::write(
    //  format!(
    //      "bitmap-{:?}-{:?}-after.data",
    //      (image as *const _ as *const ()),
    //      (drawer.width(), drawer.height())
    //  ),
    //  &drawer.pixels
    //);
}

#[allow(rustdoc::broken_intra_doc_links)] // https://github.com/rust-lang/rust/issues/83049
/// Shortcut for [crate::frameworks::core_animation::composition]. This is a
/// workaround for not having a `&mut Environment` that should eventually be
/// removed somehow (TODO).
pub fn get_data(objc: &ObjC, context: CGContextRef) -> (GuestUSize, GuestUSize, MutVoidPtr) {
    let host_obj = objc.borrow::<CGContextHostObject>(context);
    let CGContextSubclass::CGBitmapContext(bitmap_data) = host_obj.subclass;
    (bitmap_data.width, bitmap_data.height, bitmap_data.data)
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(CGBitmapContextCreate(_, _, _, _, _, _, _)),
    export_c_func!(CGBitmapContextCreateImage(_)),
    export_c_func!(CGBitmapContextGetData(_)),
    export_c_func!(CGBitmapContextGetWidth(_)),
    export_c_func!(CGBitmapContextGetHeight(_)),
    export_c_func!(CGBitmapContextGetBytesPerRow(_)),
];

#[cfg(test)]
mod blend_mode_tests {
    use super::*;

    fn assert_pixel_near(actual: (f32, f32, f32, f32), expected: (f32, f32, f32, f32)) {
        for (actual, expected) in [actual.0, actual.1, actual.2, actual.3]
            .into_iter()
            .zip([expected.0, expected.1, expected.2, expected.3])
        {
            assert!((actual - expected).abs() < 0.000_001);
        }
    }

    #[test]
    fn phase28_color_bitmap_keeps_row_padding_and_opaque_luminance() {
        for info in [kCGImageAlphaLast, kCGImageAlphaPremultipliedLast, kCGImageAlphaNoneSkipLast] {
            let mut env = Environment::new_fake_for_test_with_thread();
            let data = env.mem.alloc(8);
            env.mem.bytes_at_mut(data.cast(), 8).copy_from_slice(&[0,255,0,255,11,22,33,44]);
            let rgb = get_static_color_space(&mut env, kCGColorSpaceGenericRGB);
            let context = CGBitmapContextCreate(&mut env, data, 1, 1, 8, 8, rgb,
                info | kCGImageByteOrder32Big);
            let mut drawer = CGBitmapContextDrawer::new(&env.objc, &mut env.mem, context);
            drawer.blend_mode = kCGBlendModeColor;
            drawer.put_pixel((0, 0), (0.0, 0.0, 0.0, 1.0), true);
            drop(drawer);
            let samples = env.mem.bytes_at(data.cast(), 8);
            let y = (gamma_encode(0.59)*255.0) as u8;
            assert_eq!(samples, &[y,y,y,255,11,22,33,44]);
            crate::frameworks::core_foundation::CFRelease(&mut env, context);
            env.mem.free(data);
        }
    }

    #[test]
    fn phase28_color_mode_preserves_luminosity_and_coverage() {
        let red = (1.0, 0.0, 0.0, 1.0);
        let none = (0.0, 0.0, 0.0, 0.0);
        for l in [0.0f32, 0.15, 0.3, 0.65, 1.0] {
            let base = (l, l, l, 1.0);
            let expected = if l <= 0.3 {
                (l / 0.3, 0.0, 0.0, 1.0)
            } else {
                let c = (l - 0.3) / 0.7;
                (1.0, c, c, 1.0)
            };
            assert_pixel_near(blend_premultiplied(base, red, kCGBlendModeColor), expected);
            assert_pixel_near(blend_straight(base, red, kCGBlendModeColor), expected);
        }
        assert_pixel_near(blend_premultiplied(none, red, kCGBlendModeColor), red);
        assert_pixel_near(blend_premultiplied(red, none, kCGBlendModeColor), red);
        let bg = (0.15, 0.15, 0.15, 0.5);
        let fg = (0.5, 0.0, 0.0, 0.5);
        assert_pixel_near(blend_premultiplied(bg, fg, kCGBlendModeColor),
            (0.575, 0.075, 0.075, 0.75));
        assert_pixel_near(blend_straight((0.3,0.3,0.3,0.5), (1.0,0.0,0.0,0.5), kCGBlendModeColor),
            (0.575 / 0.75, 0.1, 0.1, 0.75));
    }

    #[test]
    fn clear_blend_removes_covered_premultiplied_destination() {
        let background = (0.4, 0.2, 0.1, 0.5);
        assert_eq!(
            blend_premultiplied(background, (0.8, 0.7, 0.6, 1.0), kCGBlendModeClear),
            (0.0, 0.0, 0.0, 0.0)
        );
        assert_pixel_near(
            blend_premultiplied(background, (0.0, 0.0, 0.0, 0.25), kCGBlendModeClear),
            (0.3, 0.15, 0.075, 0.375)
        );
    }

    #[test]
    fn clear_blend_preserves_straight_color_while_reducing_alpha_for_coverage() {
        assert_pixel_near(
            blend_straight((0.8, 0.4, 0.2, 0.6), (1.0, 1.0, 1.0, 0.5), kCGBlendModeClear),
            (0.8, 0.4, 0.2, 0.3)
        );
    }

    #[test]
    fn dev_244_zero_bitmap_geometry_returns_null_before_storage_access() {
        let mut env = Environment::new_fake_for_test();
        let context = CGBitmapContextCreate(
            &mut env,
            Ptr::from_bits(0x1234),
            0,
            32,
            8,
            0,
            Ptr::null(),
            kCGImageAlphaOnly,
        );
        assert!(context.is_null());
    }

    #[test]
    fn dev_249_create_image_returns_null_for_null_context() {
        let mut env = Environment::new_fake_for_test();
        assert!(CGBitmapContextCreateImage(&mut env, Ptr::null()).is_null());
    }

    #[test]
    fn phase26_gray_fill_preserves_a_half_strength_reflection_ramp() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let data = env.mem.alloc(6);
        env.mem.bytes_at_mut(data.cast(), 6).copy_from_slice(&[0, 11, 128, 22, 255, 33]);
        let gray = get_static_color_space(&mut env, kCGColorSpaceGenericGray);
        let context = CGBitmapContextCreate(&mut env, data, 1, 3, 8, 2, gray, kCGImageAlphaNone);
        let mut drawer = CGBitmapContextDrawer::new(&env.objc, &mut env.mem, context);
        for y in 0..3 {
            drawer.put_pixel((0, y), (0.0, 0.0, 0.0, 0.5), true);
        }
        drawer.put_pixel((0, 1), (1.0, 1.0, 1.0, 0.0), true);
        drop(drawer);
        assert_eq!(env.mem.bytes_at(data.cast(), 6), [0, 11, 64, 22, 128, 33]);
        crate::frameworks::core_foundation::CFRelease(&mut env, context);
        env.mem.free(data);
    }

    #[test]
    fn phase26_padded_gray_bitmap_supplies_independent_mask_samples() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let data = env.mem.alloc(8);
        env.mem.bytes_at_mut(data.cast(), 8).copy_from_slice(&[0, 255, 90, 91, 255, 64, 92, 93]);
        let gray = get_static_color_space(&mut env, kCGColorSpaceGenericGray);
        let context = CGBitmapContextCreate(&mut env, data, 2, 2, 8, 4, gray, kCGImageAlphaNone);
        let mask = CGBitmapContextCreateImage(&mut env, context);
        env.mem.bytes_at_mut(data.cast(), 8).fill(0);
        let source = cg_image::from_image(&mut env, Image::from_pixel_vec(vec![255; 16], (2, 2)));
        let result = cg_image::CGImageCreateWithMask(&mut env, source, mask);
        assert_eq!(cg_image::borrow_image(&env.objc, result).pixels(),
            [0,0,0,0, 255,255,255,255, 255,255,255,255, 64,64,64,64]);
        cg_image::CGImageRelease(&mut env, result);
        cg_image::CGImageRelease(&mut env, source);
        cg_image::CGImageRelease(&mut env, mask);
        crate::frameworks::core_foundation::CFRelease(&mut env, context);
        env.mem.free(data);
    }

    #[test]
    fn dev_249_opaque_generic_gray_snapshot_expands_to_rgba() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let data = env.mem.alloc(2);
        env.mem.bytes_at_mut(data.cast(), 2).copy_from_slice(&[0x20, 0xe0]);
        let gray = get_static_color_space(&mut env, kCGColorSpaceGenericGray);
        let context = CGBitmapContextCreate(
            &mut env,
            data,
            2,
            1,
            8,
            2,
            gray,
            kCGImageAlphaNone,
        );
        let image = CGBitmapContextCreateImage(&mut env, context);
        assert_eq!(
            cg_image::borrow_image(&env.objc, image).pixels(),
            [0x20, 0x20, 0x20, 0xff, 0xe0, 0xe0, 0xe0, 0xff]
        );
    }
}

// Two separable box passes approximate a soft Gaussian falloff. Outside
// pixels contribute zero. Scratch storage is a single scanline.
fn blur_mask(mask: &mut [f32], w: usize, h: usize, radius: usize) {
    let mut input = vec![0.0; w.max(h)];
    for _ in 0..2 {
        for (len, stride, lines, step) in [(w, 1, h, w), (h, w, w, 1)] {
            for row in 0..lines {
                let start = row * step;
                for i in 0..len { input[i] = mask[start + i * stride]; }
                let mut sum: f32 = input[..radius.min(len)].iter().sum();
                for i in 0..len {
                    if i + radius < len { sum += input[i + radius]; }
                    if i > radius { sum -= input[i - radius - 1]; }
                    mask[start + i * stride] = (sum / (2 * radius + 1) as f32).clamp(0.0, 1.0);
                }
            }
        }
    }
}

#[test]
fn phase24_blur_preserves_mass_and_softens_both_axes() {
    let mut pixels = [0.0; 81];
    pixels[40] = 1.0;
    blur_mask(&mut pixels, 9, 9, 2);
    assert!((pixels.iter().sum::<f32>() - 1.0).abs() < 0.0001);
    assert!(pixels[40] > pixels[41] && pixels[41] > pixels[42] && pixels[42] > 0.0);
    assert!((pixels[39] - pixels[49]).abs() < 0.00001);
}
