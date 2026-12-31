/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `CGImage.h`

use super::cg_color_space::{
    kCGColorSpaceGenericRGB, kCGColorSpaceModelRGB, CGColorSpaceCreateWithName,
    CGColorSpaceGetModel, CGColorSpaceRef,
};
use super::cg_data_provider::{self, CGDataProviderRef};
use super::cg_geometry::{CGPointZero, CGRectIntegral, CGRectIntersection, CGRectNull};
use super::{CGFloat, CGRect, CGSize};
use crate::dyld::{export_c_func, FunctionExports};
use crate::frameworks::core_foundation::{CFRelease, CFRetain, CFTypeRef};
use crate::frameworks::foundation::ns_string;
use crate::image::Image;
use crate::mem::{ConstPtr, GuestUSize};
use crate::objc::{autorelease, nil, objc_classes, ClassExports, HostObject, ObjC};
use crate::Environment;

pub type CGImageAlphaInfo = u32;
pub const kCGImageAlphaNone: CGImageAlphaInfo = 0;
pub const kCGImageAlphaPremultipliedLast: CGImageAlphaInfo = 1;
pub const kCGImageAlphaPremultipliedFirst: CGImageAlphaInfo = 2;
pub const kCGImageAlphaLast: CGImageAlphaInfo = 3;
pub const kCGImageAlphaFirst: CGImageAlphaInfo = 4;
pub const kCGImageAlphaNoneSkipLast: CGImageAlphaInfo = 5;
pub const kCGImageAlphaNoneSkipFirst: CGImageAlphaInfo = 6;
pub const kCGImageAlphaOnly: CGImageAlphaInfo = 7;

pub type CGImageByteOrderInfo = u32;
pub const kCGImageByteOrderMask: CGImageByteOrderInfo = 0x7000;
pub const kCGImageByteOrderDefault: CGImageByteOrderInfo = 0 << 12;
#[allow(dead_code)]
pub const kCGImageByteOrder16Little: CGImageByteOrderInfo = 1 << 12;
pub const kCGImageByteOrder32Little: CGImageByteOrderInfo = 2 << 12;
#[allow(dead_code)]
pub const kCGImageByteOrder16Big: CGImageByteOrderInfo = 3 << 12;
pub const kCGImageByteOrder32Big: CGImageByteOrderInfo = 4 << 12;

pub type CGBitmapInfo = u32;
pub const kCGBitmapAlphaInfoMask: CGBitmapInfo = 0x1F; // huh, it's not 0x7?
pub const kCGBitmapByteOrderMask: CGBitmapInfo = kCGImageByteOrderMask;
// TODO: other stuff in this enum (for now, always assert the rest is 0)

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

// CGImage seems to be a CFType-based type, but in our implementation those
// are just Objective-C types, so we need a class for it, but its name is not
// visible anywhere.
@implementation _touchHLE_CGImage: NSObject
@end

};

struct CGImageHostObject {
    image: Image,
    // Expanded RGBA pixels alone cannot distinguish a DeviceGray snapshot
    // from gray-looking RGB artwork or an already masked image.
    kind: ImageKind,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum ImageKind {
    Color,
    OpaqueGray,
    Masked,
}
impl HostObject for CGImageHostObject {}

pub type CGImageRef = CFTypeRef;
pub fn CGImageRelease(env: &mut Environment, c: CGImageRef) {
    if !c.is_null() {
        CFRelease(env, c);
    }
}
pub fn CGImageRetain(env: &mut Environment, c: CGImageRef) -> CGImageRef {
    if !c.is_null() {
        CFRetain(env, c)
    } else {
        c
    }
}

/// Shortcut for use by `UIImage`: directly construct a `CGImage` instance from
/// an [Image] instance.
pub fn from_image(env: &mut Environment, image: Image) -> CGImageRef {
    make_image(env, image, ImageKind::Color)
}

pub(super) fn from_gray_snapshot(env: &mut Environment, image: Image) -> CGImageRef {
    make_image(env, image, ImageKind::OpaqueGray)
}

fn make_image(env: &mut Environment, image: Image, kind: ImageKind) -> CGImageRef {
    let host_obj = Box::new(CGImageHostObject { image, kind });
    let class = env.objc.get_known_class("_touchHLE_CGImage", &mut env.mem);
    env.objc.alloc_object(class, host_obj, &mut env.mem)
}

/// Shortcut for use by `CGBitmapContext` etc: borrow the [Image] from a
/// `CGImage` instance.
pub fn borrow_image(objc: &ObjC, image: CGImageRef) -> &Image {
    &objc.borrow::<CGImageHostObject>(image).image
}

/// Coverage of an ordinary image, in storage order. A gray image uses
/// the sample directly. A color sprite uses alpha, never its brightness.
/// This does not represent an inverse CGImageMaskCreate stencil.
pub(super) fn clip_samples(objc: &ObjC, image: CGImageRef) -> (u32, u32, std::rc::Rc<[u8]>) {
    let source = objc.borrow::<CGImageHostObject>(image);
    let component = match source.kind {
        ImageKind::OpaqueGray => 0,
        ImageKind::Color => 3,
        ImageKind::Masked => unimplemented!("clipping with an already masked image"),
    };
    let (w, h) = source.image.dimensions();
    let bytes = source.image.pixels().chunks_exact(4).map(|p| p[component]).collect();
    (w, h, bytes)
}

/// Shortcut used by the app picker, counterpart to [borrow_image].
/// FIXME: This should not exist!
pub fn borrow_image_mut(objc: &mut ObjC, image: CGImageRef) -> &mut Image {
    &mut objc.borrow_mut::<CGImageHostObject>(image).image
}

// An ordinary gray image supplies coverage directly. CGImageMaskCreate
// stencils would use inverse coverage and are not represented by this path.
pub(super) fn CGImageCreateWithMask(
    env: &mut Environment,
    image: CGImageRef,
    mask: CGImageRef,
) -> CGImageRef {
    if image.is_null() || mask.is_null() {
        return nil;
    }
    let source = env.objc.borrow::<CGImageHostObject>(image);
    let coverage = env.objc.borrow::<CGImageHostObject>(mask);
    if source.kind == ImageKind::Masked || coverage.kind != ImageKind::OpaqueGray {
        return nil;
    }
    let (w, h) = source.image.dimensions();
    let (mw, mh) = coverage.image.dimensions();
    if [w, h, mw, mh].contains(&0) {
        return nil;
    }
    // Match pixel centers using nearest sampling, including 1 x N gradients.
    // The image storage is top-first, with all channels premultiplied.
    let sample = |i: u32, size: u32, extent: u32| {
        ((u64::from(i) * u64::from(size) + u64::from(size / 2)) / u64::from(extent)) as usize
    };
    let gray = coverage.image.pixels();
    let mut pixels = source.image.pixels().to_vec();
    for (y, row) in pixels.chunks_exact_mut(w as usize * 4).enumerate() {
        let offset = sample(y as u32, mh, h) * mw as usize;
        for (x, pixel) in row.chunks_exact_mut(4).enumerate() {
            let alpha = u16::from(gray[(offset + sample(x as u32, mw, w)) * 4]);
            for component in pixel {
                *component = ((u16::from(*component) * alpha + 127) / 255) as u8;
            }
        }
    }
    make_image(env, Image::from_pixel_vec(pixels, (w, h)), ImageKind::Masked)
}

fn CGImageCreate(
    env: &mut Environment,
    width: GuestUSize,
    height: GuestUSize,
    bits_per_component: GuestUSize,
    bits_per_pixel: GuestUSize,
    bytes_per_row: GuestUSize,
    colorspace: CGColorSpaceRef,
    bitmap_info: CGBitmapInfo,
    provider: CGDataProviderRef,
    decode: ConstPtr<CGFloat>,
    _should_interpolate: bool, // TODO
    _intent: i32,              // TODO (should be CGColorRenderingIntent)
) -> CGImageRef {
    log_dbg!(
        "CGImageCreate w {}, h {}, bpc {}, bpp {}, bpr {}, bi {}",
        width,
        height,
        bits_per_component,
        bits_per_pixel,
        bytes_per_row,
        bitmap_info
    );
    assert!(decode.is_null()); // TODO
    assert_eq!(CGColorSpaceGetModel(env, colorspace), kCGColorSpaceModelRGB);
    if bits_per_component == 5 && bits_per_pixel == 16 {
        let order = bitmap_info & kCGBitmapByteOrderMask;
        let alpha = bitmap_info & kCGBitmapAlphaInfoMask;
        log_dbg!("RGB555 order {order:#x}, alpha {alpha}");
        assert!(matches!(order, kCGImageByteOrder16Little | kCGImageByteOrder16Big | kCGImageByteOrderDefault));
        assert!(matches!(alpha, kCGImageAlphaNoneSkipFirst | kCGImageAlphaNoneSkipLast | kCGImageAlphaNone));
        let src = cg_data_provider::borrow_bytes(env, provider);
        let stride = bytes_per_row as usize;
        let row_size = width as usize * 2;
        assert!(stride >= row_size && src.len() >= stride * height as usize);
        let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
        for y in 0..height as usize {
            for pair in src[y*stride..y*stride+row_size].chunks_exact(2) {
                let pair = [pair[0], pair[1]];
                let mut word = if order == kCGImageByteOrder16Little {
                    u16::from_le_bytes(pair)
                } else {
                    u16::from_be_bytes(pair)
                };
                if alpha == kCGImageAlphaNoneSkipLast { word >>= 1; }
                for shift in [10, 5, 0] {
                    let channel = ((word >> shift) & 31) as u8;
                    rgba.push((channel << 3) | (channel >> 2));
                }
                rgba.push(255);
            }
        }
        return from_image(env, Image::from_pixel_vec(rgba, (width, height)));
    }
    assert_eq!(bits_per_component, 8);
    assert_eq!(bits_per_pixel, 32);
    assert_eq!(width as u64 * 4, bytes_per_row as u64);

    let mut pixels = cg_data_provider::borrow_bytes(env, provider).to_vec();
    assert_eq!(pixels.len() as u64, width as u64 * height as u64 * 4);

    let byte_order = bitmap_info & kCGBitmapByteOrderMask;
    let alpha_info = bitmap_info & kCGBitmapAlphaInfoMask;
    assert_eq!(alpha_info | byte_order, bitmap_info); // TODO
    match byte_order {
        kCGImageByteOrderDefault | kCGImageByteOrder32Big => {
            match alpha_info {
                kCGImageAlphaPremultipliedLast => {}
                kCGImageAlphaLast => premultiply_straight_rgba(&mut pixels),
                kCGImageAlphaNone => {
                    // Four-byte opaque RGB data has an unused final byte.
                    // Normalize that byte because Image stores RGBA.
                    for chunk in pixels.as_chunks_mut::<4>().0 {
                        chunk[3] = 0xFF;
                    }
                }
                _ => unimplemented!("CGImageCreate alpha info {alpha_info}"),
            }
        }
        kCGImageByteOrder32Little => {
            // TODO: fix CGImageGetAlphaInfo()
            assert_eq!(alpha_info, kCGImageAlphaNoneSkipFirst); // TODO
            for chunk in pixels.as_chunks_mut::<4>().0 {
                // XRGB in 32 little endian -> RGBX in 32 big endian
                chunk.swap(0, 2);
                // Assume opaque, even though it is undefined
                chunk[3] = 0xFF;
            }
        }
        _ => unimplemented!("{byte_order}"),
    }

    let image = Image::from_pixel_vec(pixels, (width, height));
    from_image(env, image)
}

fn premultiply_straight_rgba(pixels: &mut [u8]) {
    for [red, green, blue, alpha] in pixels.as_chunks_mut::<4>().0 {
        let alpha = u16::from(*alpha);
        *red = ((u16::from(*red) * alpha + 127) / 255) as u8;
        *green = ((u16::from(*green) * alpha + 127) / 255) as u8;
        *blue = ((u16::from(*blue) * alpha + 127) / 255) as u8;
    }
}

fn CGImageCreateCopy(env: &mut Environment, image: CGImageRef) -> CGImageRef {
    if image.is_null() { return nil; }
    let source = env.objc.borrow::<CGImageHostObject>(image);
    let (copy, kind) = (source.image.clone(), source.kind);
    make_image(env, copy, kind)
}

fn CGImageCreateCopyWithColorSpace(
    env: &mut Environment,
    image: CGImageRef,
    color_space: CGColorSpaceRef,
) -> CGImageRef {
    let image_color_space = CGImageGetColorSpace(env, image);
    assert_eq!(
        CGColorSpaceGetModel(env, image_color_space),
        CGColorSpaceGetModel(env, color_space)
    );
    CGImageCreateCopy(env, image)
}

fn CGImageCreateWithPNGDataProvider(
    env: &mut Environment,
    source: CGDataProviderRef,
    decode: ConstPtr<CGFloat>,
    _should_interpolate: bool, // TODO
    _intent: i32,              // TODO (should be CGColorRenderingIntent)
) -> CGImageRef {
    if source.is_null() { return nil; }
    assert!(decode.is_null()); // TODO

    let bytes = cg_data_provider::borrow_bytes(env, source);
    let Ok(image) = Image::from_bytes(bytes) else {
        // Docs don't say what happens on failure, but this would make sense.
        return nil;
    };

    from_image(env, image)
}

fn CGImageCreateWithJPEGDataProvider(
    env: &mut Environment,
    source: CGDataProviderRef,
    decode: ConstPtr<CGFloat>,
    _should_interpolate: bool, // TODO
    _intent: i32,              // TODO (should be CGColorRenderingIntent)
) -> CGImageRef {
    if source.is_null() { return nil; }
    assert!(decode.is_null());

    let bytes = cg_data_provider::borrow_bytes(env, source);
    let Ok(image) = Image::from_bytes(bytes) else {
        // Docs don't say what happens on failure, but this would make sense.
        return nil;
    };

    from_image(env, image)
}

fn CGImageGetAlphaInfo(_env: &mut Environment, _image: CGImageRef) -> CGImageAlphaInfo {
    // our Image type always returns premultiplied RGBA
    // (the premultiplied part must match what the real UIImage does, but
    // considering CgBI's design, maybe the order doesn't?)
    kCGImageAlphaPremultipliedLast
}

fn CGImageGetColorSpace(env: &mut Environment, _image: CGImageRef) -> CGColorSpaceRef {
    // Caller must release
    // FIXME: what if a loaded image is not sRGB?

    let srgb_name = ns_string::get_static_str(env, kCGColorSpaceGenericRGB);
    CGColorSpaceCreateWithName(env, srgb_name)
}

pub fn CGImageGetWidth(env: &mut Environment, image: CGImageRef) -> GuestUSize {
    if image.is_null() {
        return 0;
    }
    let (width, _height) = env
        .objc
        .borrow::<CGImageHostObject>(image)
        .image
        .dimensions();
    width
}
pub fn CGImageGetHeight(env: &mut Environment, image: CGImageRef) -> GuestUSize {
    if image.is_null() {
        return 0;
    }
    let (_width, height) = env
        .objc
        .borrow::<CGImageHostObject>(image)
        .image
        .dimensions();
    height
}
fn CGImageGetBitsPerPixel(_env: &mut Environment, _image: CGImageRef) -> GuestUSize {
    32
}
fn CGImageGetBytesPerRow(env: &mut Environment, image: CGImageRef) -> GuestUSize {
    if image.is_null() {
        return 0;
    }
    let (width, _height) = env
        .objc
        .borrow::<CGImageHostObject>(image)
        .image
        .dimensions();
    width * 4
}

fn CGImageGetDataProvider(env: &mut Environment, image: CGImageRef) -> CGDataProviderRef {
    // CGImageGetDataProvider() seems to be intended to return the underlying
    // data provider that is retained by the CGImage. That's not how CGImage is
    // implemented here though, so instead we make a data provider that
    // retains the CGImage: exactly the opposite approach!
    let cg_data_provider = cg_data_provider::from_cg_image(env, image);
    // CGImageGetDataProvider() isn't meant to return a new object, so the
    // caller won't free this. The CGImage can't retain the CGDataProvider
    // without causing a cycle, so let's autorelease it instead.
    autorelease(env, cg_data_provider)
}

fn CGImageGetBitsPerComponent(_: &mut Environment, _: CGImageRef) -> GuestUSize {
    8 // Fix this when we support anything else
}

fn CGImageCreateWithImageInRect(
    env: &mut Environment,
    image: CGImageRef,
    rect: CGRect,
) -> CGImageRef {
    let (img_w, img_h) = borrow_image(&env.objc, image).dimensions();
    log_dbg!(
        "CGImageCreateWithImageInRect: rect {:?}, img dim {:?}",
        rect,
        (img_w, img_h)
    );
    let rect = CGRectIntegral(env, rect);
    let intersect = CGRectIntersection(
        env,
        rect,
        CGRect {
            origin: CGPointZero,
            size: CGSize {
                width: img_w as CGFloat,
                height: img_h as CGFloat,
            },
        },
    );
    assert!(intersect != CGRectNull);
    let (x, y, w, h) = (
        intersect.origin.x as u32,
        intersect.origin.y as u32,
        intersect.size.width as u32,
        intersect.size.height as u32,
    );
    assert_eq!(32, CGImageGetBitsPerPixel(env, image));
    let mut new_pixels = Vec::with_capacity((w * h * 4) as usize);
    let old_pixels = borrow_image(&env.objc, image).pixels();
    for i in 0..h {
        new_pixels.extend_from_slice(
            &old_pixels[((y + i) * img_w * 4 + x * 4) as usize..][..(w * 4) as usize],
        );
    }
    // Note: instead of keeping reference to the orig image,
    // we're creating a copy here
    let new_img = Image::from_pixel_vec(new_pixels, (w, h));
    let kind = env.objc.borrow::<CGImageHostObject>(image).kind;
    make_image(env, new_img, kind)
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(CGImageRelease(_)),
    export_c_func!(CGImageRetain(_)),
    export_c_func!(CGImageCreate(_, _, _, _, _, _, _, _, _, _, _)),
    export_c_func!(CGImageCreateCopy(_)),
    export_c_func!(CGImageCreateCopyWithColorSpace(_, _)),
    export_c_func!(CGImageCreateWithPNGDataProvider(_, _, _, _)),
    export_c_func!(CGImageCreateWithJPEGDataProvider(_, _, _, _)),
    export_c_func!(CGImageGetAlphaInfo(_)),
    export_c_func!(CGImageGetColorSpace(_)),
    export_c_func!(CGImageGetWidth(_)),
    export_c_func!(CGImageGetHeight(_)),
    export_c_func!(CGImageGetBitsPerPixel(_)),
    export_c_func!(CGImageGetBytesPerRow(_)),
    export_c_func!(CGImageGetDataProvider(_)),
    export_c_func!(CGImageGetBitsPerComponent(_)),
    export_c_func!(CGImageCreateWithImageInRect(_, _)),
    export_c_func!(CGImageCreateWithMask(_, _)),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase28_absent_image_has_no_extent_or_stride() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        assert_eq!(CGImageGetWidth(env, nil), 0);
        assert_eq!(CGImageGetHeight(env, nil), 0);
        assert_eq!(CGImageGetBytesPerRow(env, nil), 0);
        let image = from_image(env, Image::from_pixel_vec(vec![0; 24], (2, 3)));
        assert_eq!(CGImageGetWidth(env, image), 2);
        assert_eq!(CGImageGetHeight(env, image), 3);
        assert_eq!(CGImageGetBytesPerRow(env, image), 8);
        CGImageRelease(env, image);
    }

    #[test]
    fn phase26_gray_mask_scales_and_outlives_inputs() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let source = from_image(
            &mut env,
            Image::from_pixel_vec([80, 40, 20, 100].repeat(6), (2, 3)),
        );
        let mask = from_gray_snapshot(
            &mut env,
            Image::from_pixel_vec(vec![0,0,0,255, 128,128,128,255, 255,255,255,255], (1, 3)),
        );
        assert_eq!(CGImageCreateWithMask(&mut env, mask, source), nil);
        assert_eq!(CGImageCreateWithMask(&mut env, source, nil), nil);
        let result = CGImageCreateWithMask(&mut env, source, mask);
        assert_ne!(result, nil);
        assert_eq!(CGImageCreateWithMask(&mut env, result, mask), nil);
        assert_eq!(borrow_image(&env.objc, source).pixels(), [80, 40, 20, 100].repeat(6));
        CGImageRelease(&mut env, mask);
        CGImageRelease(&mut env, source);
        let output = borrow_image(&env.objc, result);
        assert_eq!(output.dimensions(), (2, 3));
        assert_eq!(output.pixels(), [
            0,0,0,0, 0,0,0,0, 40,20,10,50, 40,20,10,50, 80,40,20,100, 80,40,20,100,
        ]);
        CGImageRelease(&mut env, result);
    }

    #[test]
    fn dev_244_straight_alpha_last_rgba_is_premultiplied() {
        let mut pixels = [200, 100, 50, 128, 17, 18, 19, 0, 1, 2, 3, 255];
        premultiply_straight_rgba(&mut pixels);
        assert_eq!(pixels, [100, 50, 25, 128, 0, 0, 0, 0, 1, 2, 3, 255]);
    }
}
