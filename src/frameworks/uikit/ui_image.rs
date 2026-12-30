/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `UIImage`.

use crate::dyld::{export_c_func, FunctionExports};
use crate::frameworks::core_graphics::cg_context::{
    CGContextClipToRect, CGContextDrawImage, CGContextRestoreGState, CGContextSaveGState,
};
use crate::frameworks::core_graphics::cg_image::{
    self, CGImageGetHeight, CGImageGetWidth, CGImageRef, CGImageRelease, CGImageRetain,
};
use crate::frameworks::core_graphics::{CGFloat, CGPoint, CGRect, CGSize};
use crate::frameworks::foundation::ns_string::get_static_str;
use crate::frameworks::foundation::{ns_data, ns_string, NSInteger};
use crate::frameworks::uikit::ui_graphics::UIGraphicsGetCurrentContext;
use crate::fs::GuestPath;
use crate::image::Image;
use crate::mem::MutVoidPtr;
use crate::objc::{
    autorelease, id, msg, msg_class, msg_send, nil, objc_classes, release, retain, ClassExports,
    HostObject, NSZonePtr, SEL,
};
use crate::Environment;
use std::collections::HashMap;

const CACHE_SIZE: usize = 60;

fn image_fingerprint(bytes: &[u8]) -> String {
    let mut result = String::new();
    for byte in bytes.iter().take(16) {
        use std::fmt::Write;
        write!(&mut result, "{byte:02x}").unwrap();
    }
    result
}

#[derive(Default)]
pub struct State {
    /// Cache of images for `[UIImage imageNamed:]` method.
    /// Images are explicitly retained.
    cached_images: HashMap<String, id>,
}
impl State {
    fn get(env: &Environment) -> &Self {
        &env.framework_state.uikit.ui_image
    }
    fn get_mut(env: &mut Environment) -> &mut Self {
        &mut env.framework_state.uikit.ui_image
    }
}

struct UIImageHostObject {
    caps: (NSInteger, NSInteger),
    cg_image: CGImageRef,
}
impl HostObject for UIImageHostObject {}
#[cfg(windows)]
pub(crate) fn probe_size(env:&Environment,image:id)->Option<(u32,u32)> {
    let host=env.objc.get_host_object(image)?.as_any().downcast_ref::<UIImageHostObject>()?;
    if host.cg_image == nil {return None;}
    Some(cg_image::borrow_image(&env.objc,host.cg_image).dimensions())
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation UIImage: NSObject

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::new(UIImageHostObject { cg_image: nil, caps: (0, 0) });
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

+ (id)imageWithCGImage:(CGImageRef)cg_image {
    let new: id = msg![env; this alloc];
    let new: id = msg![env; new initWithCGImage:cg_image];
    autorelease(env, new)
}

+ (id)imageNamed:(id)name { // NSString*
    if name == nil {
        return nil;
    }
    // TODO: figure out whether this is actually correct in all cases
    let bundle: id = msg_class![env; NSBundle mainBundle];
    let path: id = msg![env; bundle pathForResource:name ofType:nil];
    let name_str = ns_string::to_rust_string(env, name).to_string();
    if path == nil {
        log!("Warning: [UIImage imageNamed:{:?}] => nil", name_str);
        return nil;
    }
    // TODO: find a better eviction policy
    if State::get(env).cached_images.len() > CACHE_SIZE {
        let cache = std::mem::take(&mut State::get_mut(env).cached_images);
        log_dbg!("Evicting {} images from UIImage cache.", cache.len());
        for (_, img) in cache {
            release(env, img);
        }
    }
    if !State::get(env).cached_images.contains_key(&name_str) {
        let img = msg![env; this imageWithContentsOfFile:path];
        retain(env, img);
        State::get_mut(env).cached_images.insert(name_str.clone(), img);
    }
    *State::get(env).cached_images.get(&name_str).unwrap()
}

+ (id)imageWithContentsOfFile:(id)path { // NSString*
    let new: id = msg![env; this alloc];
    let new: id = msg![env; new initWithContentsOfFile:path];
    autorelease(env, new)
}

+ (id)imageWithData:(id)data { // NSData*
    let new: id = msg![env; this alloc];
    let new: id = msg![env; new initWithData:data];
    autorelease(env, new)
}

- (())dealloc {
    let &UIImageHostObject { cg_image, .. } = env.objc.borrow(this);
    // A guest may release an autoreleased image and consume the cache's
    // retain. Forget that address before it can be reused. Ordinary eviction
    // already took the map, so this never releases the same image twice.
    let cache = &mut State::get_mut(env).cached_images;
    if !cache.is_empty() {
        cache.retain(|_, value| *value != this);
    }
    CGImageRelease(env, cg_image);

    env.objc.dealloc_object(this, &mut env.mem)
}

- (id)initWithCGImage:(CGImageRef)cg_image {
    CGImageRetain(env, cg_image);
    env.objc.borrow_mut::<UIImageHostObject>(this).cg_image = cg_image;
    this
}

- (id)initWithContentsOfFile:(id)path { // NSString*
    if path == nil {
        return nil;
    }
    let path = ns_string::to_rust_string(env, path); // TODO: avoid copy
    let Ok(bytes) = env.fs.read(GuestPath::new(&path)) else {
        log!("Warning: couldn't read image file at {:?}, returning nil", path);
        release(env, this);
        return nil;
    };
    let image = match Image::from_bytes(&bytes) {
        Ok(image) => image,
        Err(error) => {
            // UIImage's failable initializers return nil for undecodable data.
            // Preserve a bounded fingerprint so unsupported valid formats can
            // be distinguished from missing/corrupt resources without dumping
            // asset contents into the log.
            log!(
                "UIImage could not decode file {:?}: len={}, prefix={}, error={:?}; returning nil",
                path,
                bytes.len(),
                image_fingerprint(&bytes),
                error,
            );
            release(env, this);
            return nil;
        }
    };
    let cg_image = cg_image::from_image(env, image);
    env.objc.borrow_mut::<UIImageHostObject>(this).cg_image = cg_image;
    this
}

- (id)initWithData:(id)data { // NSData*
    if data == nil {
        release(env, this);
        return nil;
    }
    let length: u32 = msg![env; data length];
    if length == 0 {
        log!("UIImage initWithData received empty data; returning nil");
        release(env, this);
        return nil;
    }
    let slice = ns_data::to_rust_slice(env, data);
    let image = match Image::from_bytes(slice) {
        Ok(image) => image,
        Err(error) => {
            log!(
                "UIImage could not decode NSData {:?}: len={}, prefix={}, error={:?}; returning nil",
                data,
                slice.len(),
                image_fingerprint(slice),
                error,
            );
            release(env, this);
            return nil;
        }
    };
    let cg_image = cg_image::from_image(env, image);
    env.objc.borrow_mut::<UIImageHostObject>(this).cg_image = cg_image;
    this
}

- (id)stretchableImageWithLeftCapWidth:(NSInteger)left
                          topCapHeight:(NSInteger)top {
    // The same cached source can be used with different borders.
    let image = env.objc.borrow::<UIImageHostObject>(this).cg_image;
    let copy: id = msg_class![env; UIImage imageWithCGImage:image];
    env.objc.borrow_mut::<UIImageHostObject>(copy).caps = (left, top);
    copy
}
- (NSInteger)leftCapWidth {
    env.objc.borrow::<UIImageHostObject>(this).caps.0
}
- (NSInteger)topCapHeight {
    env.objc.borrow::<UIImageHostObject>(this).caps.1
}

// TODO: more init methods
// TODO: more accessors

- (CGImageRef)CGImage {
    env.objc.borrow::<UIImageHostObject>(this).cg_image
}

// TODO: should have UIImageOrientation type
- (NSInteger)imageOrientation {
    // FIXME: load image orientation info from file?
    0 // UIImageOrientationUp
}

- (CGSize)size {
    let image = env.objc.borrow::<UIImageHostObject>(this).cg_image;
    let (width, height) = cg_image::borrow_image(&env.objc, image).dimensions();
    CGSize {
        width: width as _,
        height: height as _,
    }
}

- (CGFloat)scale {
    // TODO: support other scales, such as @2x
    1.0
}

- (())drawInRect:(CGRect)rect {
    #[cfg(windows)]
    if crate::phase1::automated() {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if true && N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)<96 {
            log!("pixels26 ui-rect lr={:x}",env.cpu.regs()[14]);
        }
    }
    let context = UIGraphicsGetCurrentContext(env);
    let image = env.objc.borrow::<UIImageHostObject>(this).cg_image;
    if let Some(rendered) = stretch_for_size(env, this, rect.size) {
        draw_ui_image(env, context, rect, rendered);
        CGImageRelease(env, rendered);
    } else {
        draw_ui_image(env, context, rect, image);
    }
}

- (())drawAtPoint:(CGPoint)point {
    #[cfg(windows)]
    if crate::phase1::automated() {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if true && N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)<96 {
            log!("pixels26 ui-point lr={:x}",env.cpu.regs()[14]);
        }
    }
    let context = UIGraphicsGetCurrentContext(env);
    if context == nil {
        log!("Warning: [(UIImage*){:?} drawAtPoint:{:?}] is called with nil context, ignoring.", this, point);
        return;
    }
    let image = env.objc.borrow::<UIImageHostObject>(this).cg_image;
    let rect = CGRect {
        origin: point,
        size: CGSize {
            width: CGImageGetWidth(env, image) as CGFloat,
            height: CGImageGetHeight(env, image) as CGFloat,
        }
    };
    draw_ui_image(env, context, rect, image);
}

- (())drawAsPatternInRect:(CGRect)rect {
    let context = UIGraphicsGetCurrentContext(env);
    if context == nil {
        log!("Warning: [(UIImage*){:?} drawAsPatternInRect:{:?}] is called with nil context, ignoring.", this, rect);
        return;
    }
    let image = env.objc.borrow::<UIImageHostObject>(this).cg_image;
    let tile_width = CGImageGetWidth(env, image) as CGFloat;
    let tile_height = CGImageGetHeight(env, image) as CGFloat;
    if tile_width <= 0.0
        || tile_height <= 0.0
        || rect.size.width <= 0.0
        || rect.size.height <= 0.0
        || !tile_width.is_finite()
        || !tile_height.is_finite()
        || !rect.origin.x.is_finite()
        || !rect.origin.y.is_finite()
        || !rect.size.width.is_finite()
        || !rect.size.height.is_finite()
    {
        return;
    }

    let max_x = rect.origin.x + rect.size.width;
    let max_y = rect.origin.y + rect.size.height;
    if !max_x.is_finite() || !max_y.is_finite() {
        return;
    }
    CGContextSaveGState(env, context);
    CGContextClipToRect(env, context, rect);
    let mut y = rect.origin.y;
    while y < max_y {
        let mut x = rect.origin.x;
        while x < max_x {
            CGContextDrawImage(
                env,
                context,
                CGRect {
                    origin: CGPoint { x, y },
                    size: CGSize {
                        width: tile_width,
                        height: tile_height,
                    },
                },
                image,
            );
            let next_x = x + tile_width;
            if next_x <= x {
                break;
            }
            x = next_x;
        }
        let next_y = y + tile_height;
        if next_y <= y {
            break;
        }
        y = next_y;
    }
    CGContextRestoreGState(env, context);
}

@end

// Undocumented class used in NIBs
// TODO: It's not clear _why_ placeholder is needed?
@implementation UIImageNibPlaceholder: UIImage

// NSCoding implementation
- (id)initWithCoder:(id)coder {
    release(env, this);

    // TODO: decode other attributes
    let key_ns_string = get_static_str(env, "UIResourceName");
    let resource_name: id = msg![env; coder decodeObjectForKey:key_ns_string];

    let res = msg_class![env; UIImage imageNamed:resource_name];
    // TODO: It is not clear if we need to additionally retain here?
    retain(env, res)
}

@end

};

fn UIImageWriteToSavedPhotosAlbum(
    env: &mut Environment,
    image: id,
    completionTarget: id,
    completionSelector: SEL,
    contextInfo: MutVoidPtr,
) {
    log_dbg!(
        "UIImageWriteToSavedPhotosAlbum image:{:?} completionTarget:{:?} completionSelector:{:?}",
        image,
        completionTarget,
        completionSelector,
    );

    let cg_image = if image != nil {
        msg![env; image CGImage]
    } else {
        nil
    };

    if cg_image != nil {
        write_to_saved_photos_album_inner(env, cg_image);
    } else {
        log!("UIImageWriteToSavedPhotosAlbum: image has no CGImage, skipping save");
    }

    // Call completion handler
    if completionTarget != nil && !completionSelector.is_null() {
        let _: () = msg_send(
            env,
            (
                completionTarget,
                completionSelector,
                image,
                nil,
                contextInfo,
            ),
        );
    }
}

fn UIImagePNGRepresentation(env: &mut Environment, image: id) -> id {
    if image == nil {
        return nil;
    }

    let cg_image: CGImageRef = msg![env; image CGImage];
    if cg_image == nil {
        return nil;
    }
    let Some(png) = cg_image::borrow_image(&env.objc, cg_image).to_png() else {
        log!("Warning: UIImagePNGRepresentation could not encode the image");
        return nil;
    };

    let length = png.len().try_into().unwrap();
    let guest_bytes = env.mem.alloc(length);
    env.mem
        .bytes_at_mut(guest_bytes.cast(), length)
        .copy_from_slice(&png);
    msg_class![env; NSData dataWithBytesNoCopy:guest_bytes length:length]
}

/// Helper function to simplify UIImageWriteToSavedPhotosAlbum
/// Allows several failure points to do an early return
fn write_to_saved_photos_album_inner(env: &mut Environment, cg_image: CGImageRef) {
    let (w, h, png_data) = {
        let img = cg_image::borrow_image(&env.objc, cg_image);
        let (w_u32, h_u32) = img.dimensions();
        let Some(png_data) = img.to_png() else {
            log!("Warning: UIImageWriteToSavedPhotosAlbum could not encode PNG");
            return;
        };
        (w_u32, h_u32, png_data)
    };
    let base = crate::paths::user_data_base_path();
    let album_dir = base.join(crate::paths::PHOTO_ALBUM_DIR);

    if let Err(e) = std::fs::create_dir_all(&album_dir) {
        log!(
            "Warning: UIImageWriteToSavedPhotosAlbum failed to create {:?}: {:?}",
            album_dir,
            e
        );
        return;
    }
    // Find next IMG_####.PNG
    let mut max_index: u32 = 0;
    if let Ok(entries) = std::fs::read_dir(&album_dir) {
        for entry_res in entries {
            let Ok(entry) = entry_res else { continue };
            let name_os = entry.file_name();
            let Some(name) = name_os.to_str() else {
                continue;
            };

            // Accept IMG_0001.PNG / IMG_0001.png etc
            if name.starts_with("IMG_") {
                if let Some(dot_idx) = name.rfind('.') {
                    let num_str = &name[4..dot_idx];
                    if let Ok(n) = num_str.parse::<u32>() {
                        max_index = max_index.max(n);
                    }
                }
            }
        }
    }

    let next_index = max_index + 1;
    let file_name = format!("IMG_{:04}.PNG", next_index);
    let file_path = album_dir.join(file_name);

    if let Err(e) = std::fs::write(&file_path, &png_data) {
        log!(
            "Warning: UIImageWriteToSavedPhotosAlbum failed to write {:?}: {:?}",
            file_path,
            e
        );
        return;
    }
    log_dbg!(
        "UIImageWriteToSavedPhotosAlbum: wrote {:?} ({}×{})",
        file_path,
        w,
        h
    );
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(UIImagePNGRepresentation(_)),
    export_c_func!(UIImageWriteToSavedPhotosAlbum(_, _, _, _)),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase28_deallocated_named_image_cannot_survive_in_cache() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let image: id = msg_class![env; UIImage alloc];
        let other: id = msg_class![env; UIImage alloc];
        autorelease(env, image);
        retain(env, image);
        let cache = &mut State::get_mut(env).cached_images;
        cache.insert("image".into(), image);
        cache.insert("control".into(), other);
        // Simulate the extra release seen in a guest image-loading routine.
        release(env, image);
        assert!(env.objc.get_host_object(image).is_some());
        release(env, pool);
        assert!(env.objc.get_host_object(image).is_none());
        let cache = &State::get(env).cached_images;
        assert!(!cache.contains_key("image"));
        assert_eq!(cache.get("control"), Some(&other));
        assert_eq!(env.objc.get_refcount(other).get(), 1);
        let remaining = std::mem::take(&mut State::get_mut(env).cached_images);
        for (_, image) in remaining {
            release(env, image);
        }
        assert!(env.objc.get_host_object(other).is_none());
    }

    #[test]
    fn image_named_nil_returns_nil_without_touching_the_bundle() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let image: id = msg_class![env; UIImage imageNamed:nil];
        assert_eq!(image, nil);
        assert!(State::get(env).cached_images.is_empty());
    }
}

// A CGContext backed by a view is sampled in the opposite row order from
// layer contents. Only UIImage painting inside that drawRect scope is tested.
// A nested offscreen context, raw Quartz and GL uploads keep their own order.
fn draw_ui_image(
    env: &mut Environment,
    context: crate::frameworks::core_graphics::cg_context::CGContextRef,
    rect: CGRect,
    image: CGImageRef,
) {
    #[cfg(windows)]
    if env.options.test_view_image_rows
        && env.framework_state.uikit.ui_graphics.view_context == Some(context)
    {
        use crate::frameworks::core_graphics::cg_bitmap_context;
        if crate::phase1::automated() {
            static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            if N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)<24 {
                log!("coverage26 view image rect={rect:?} lr={:#x}",env.cpu.regs()[14]);
            }
        }
        cg_bitmap_context::draw_image_rows(env, context, rect, image, true);
        return;
    }
    {
        use crate::frameworks::core_graphics::{cg_bitmap_context, cg_context::CGContextGetCTM};
        // A guest may push a raw bitmap whose axes have already been
        // converted to UIKit coordinates. Keep the image upright there.
        let transform = CGContextGetCTM(env, context);
        if transform.a > 0.0 && transform.d < 0.0 && transform.b == 0.0 && transform.c == 0.0 {
            cg_bitmap_context::draw_image_rows(env, context, rect, image, true);
            return;
        }
    }
    CGContextDrawImage(env, context, rect, image);
}

#[test]
fn phase28_top_down_image_draw_preserves_atlas_rows_and_raw_quartz() {
    use crate::frameworks::core_graphics::{
        cg_bitmap_context::CGBitmapContextCreate,
        cg_color_space::{CGColorSpaceCreateDeviceRGB, CGColorSpaceRelease},
        cg_context::{CGContextGetCTM, CGContextRelease, CGContextScaleCTM, CGContextTranslateCTM},
        cg_image::kCGImageAlphaPremultipliedLast,
    };
    let env = &mut Environment::new_fake_for_test_with_thread();
    let rgb = CGColorSpaceCreateDeviceRGB(env);
    let data = env.mem.alloc(24);
    let ctx = CGBitmapContextCreate(env, data, 2, 2, 8, 12, rgb, kCGImageAlphaPremultipliedLast);
    CGColorSpaceRelease(env, rgb);
    let red_green = [255,0,0,255, 0,255,0,255];
    let blue_white = [0,0,255,255, 255,255,255,255];
    let image = cg_image::from_image(env, Image::from_pixel_vec([red_green,blue_white].concat(),(2,2)));
    let rect = CGRect { origin: CGPoint::default(), size: CGSize {width:2.,height:2.} };
    CGContextTranslateCTM(env, ctx, 0., 2.);
    CGContextScaleCTM(env, ctx, 1., -1.);
    let before = CGContextGetCTM(env, ctx);
    for quartz in [false, true] {
        env.mem.bytes_at_mut(data.cast(),24).fill(0);
        if quartz {
            CGContextDrawImage(env,ctx,rect,image);
        } else {
            draw_ui_image(env,ctx,rect,image);
        }
        assert_eq!(before, CGContextGetCTM(env, ctx));
        let bytes = env.mem.bytes_at(data.cast(),24);
        let (top,bottom)=if !quartz {(red_green,blue_white)} else {(blue_white,red_green)};
        assert_eq!(&bytes[..8], top);
        assert_eq!(&bytes[8..12], [0;4]);
        assert_eq!(&bytes[12..20], bottom);
        assert_eq!(&bytes[20..], [0;4]);
    }
    // Undo the guest flip. Regular contexts must agree with raw Quartz.
    CGContextScaleCTM(env, ctx, 1., -1.);
    CGContextTranslateCTM(env, ctx, 0., -2.);
    env.mem.bytes_at_mut(data.cast(),24).fill(0);
    CGContextDrawImage(env,ctx,rect,image);
    let reference = env.mem.bytes_at(data.cast(),24).to_vec();
    assert!(reference.iter().any(|&v| v != 0));
    env.mem.bytes_at_mut(data.cast(),24).fill(0);
    draw_ui_image(env,ctx,rect,image);
    assert_eq!(env.mem.bytes_at(data.cast(),24),reference.as_slice());
    CGImageRelease(env,image);
    CGContextRelease(env,ctx);
    env.mem.free(data);
}


// Legacy UIImage caps select a single stretchable column and row. Keep
// axes without caps at source size for the existing renderer to scale.
fn stretch_axis(src: u32, dst: u32, cap: NSInteger) -> (u32, u32) {
    if cap <= 0 || cap as u32 >= src || dst < src {
        (src, 0)
    } else {
        (dst, cap as u32)
    }
}

fn source_pixel(x: u32, cap: u32, extra: u32) -> u32 {
    x - x.saturating_sub(cap).min(extra)
}

pub(super) fn has_caps(env: &Environment, image: id) -> bool {
    env.objc.get_host_object(image)
        .and_then(|obj| obj.as_any().downcast_ref::<UIImageHostObject>())
        .is_some_and(|obj| obj.caps != (0, 0))
}

/// Returns an owned raster only for a capped image changing size.
pub(super) fn stretch_for_size(env: &mut Environment, image: id, size: CGSize) -> Option<CGImageRef> {
    let host = env.objc.get_host_object(image)?.as_any().downcast_ref::<UIImageHostObject>()?;
    if host.caps == (0, 0) || host.cg_image == nil { return None; }
    let src = cg_image::borrow_image(&env.objc, host.cg_image);
    let (sw, sh) = src.dimensions();
    let (w, left) = stretch_axis(sw, size.width.round() as u32, host.caps.0);
    let (h, top) = stretch_axis(sh, size.height.round() as u32, host.caps.1);
    if (w, h) == (sw, sh) || w == 0 || h == 0 || w.checked_mul(h)? > 4_194_304 {
        return None;
    }
    let bytes = src.pixels();
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        let row = source_pixel(y, top, h - sh) * sw;
        for x in 0..w {
            let i = ((row + source_pixel(x, left, w - sw)) * 4) as usize;
            out.extend_from_slice(&bytes[i..i+4]);
        }
    }
    Some(cg_image::from_image(env, Image::from_pixel_vec(out, (w, h))))
}
