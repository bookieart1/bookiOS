/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `UIImageView`.

use crate::frameworks::core_animation::ca_animation::kCAAnimationDiscrete;
use crate::frameworks::core_graphics::cg_image::CGImageRef;
use crate::frameworks::core_graphics::{CGPoint, CGRect, CGSize};
use crate::frameworks::foundation::ns_string::get_static_str;
use crate::frameworks::foundation::{ns_array, NSInteger, NSTimeInterval, NSUInteger};
use crate::objc::{
    id, impl_HostObject_with_superclass, msg, msg_class, msg_super, nil, objc_classes, release,
    retain, ClassExports, NSZonePtr,
};

/// The layer animation key for `startAnimating`.
const ANIMATION_KEY: &str = "contents";

fn image_gravity(mode: NSInteger) -> &'static str {
    match mode {
        1 => "resizeAspect",
        2 => "resizeAspectFill",
        4 => "center",
        5 => "top",
        6 => "bottom",
        7 => "left",
        8 => "right",
        9 => "topLeft",
        10 => "topRight",
        11 => "bottomLeft",
        12 => "bottomRight",
        _ => "resize",
    }
}

#[test]
fn image_layout_distinguishes_fitting_from_stretching() {
    assert_eq!(image_gravity(0), "resize");
    assert_eq!(image_gravity(1), "resizeAspect");
    assert_eq!(image_gravity(2), "resizeAspectFill");
    assert_eq!(image_gravity(4), "center");
    assert_eq!(image_gravity(11), "bottomLeft");
}

#[derive(Default)]
struct UIImageViewHostObject {
    superclass: super::UIViewHostObject,
    /// `UIImage*`
    image: id,
    highlighted_image: id,
    highlighted: bool,
    /// `NSArray<UIImage*>*`
    animation_images: id,
    animation_duration: NSTimeInterval,
    animation_repeat_count: NSInteger,
}
impl_HostObject_with_superclass!(UIImageViewHostObject);

fn display_image(env: &mut crate::Environment, view: id) {
    let layer: id = msg![env; view layer];
    let host = env.objc.borrow::<UIImageViewHostObject>(view);
    let image = if host.highlighted && host.highlighted_image != nil {
        host.highlighted_image
    } else {
        host.image
    };
    let cg_image: CGImageRef = msg![env; image CGImage];
    if super::super::ui_image::has_caps(env, image) {
        let bounds: CGRect = msg![env; layer bounds];
        if let Some(rendered) = super::super::ui_image::stretch_for_size(env, image, bounds.size) {
            () = msg![env; layer setContents:rendered];
            crate::frameworks::core_graphics::cg_image::CGImageRelease(env, rendered);
            return;
        }
    }
    () = msg![env; layer setContents:cg_image];
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation UIImageView: UIView

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::<UIImageViewHostObject>::default();
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

- (id)initWithFrame:(CGRect)frame {
    let this: id = msg_super![env; this initWithFrame:frame];
    // Not sure if UIImageView does this unconditionally, or only for images
    // with alpha channels.
    () = msg![env; this setOpaque:false];
    // Unlike UIView, touches go through by default.
    () = msg![env; this setUserInteractionEnabled:false];
    this
}

- (())dealloc {
    let &UIImageViewHostObject {
        superclass: _,
        image,
        highlighted_image,
        highlighted: _,
        animation_images,
        animation_duration: _,
        animation_repeat_count: _,
    } = env.objc.borrow(this);
    release(env, image);
    release(env, highlighted_image);
    release(env, animation_images);
    msg_super![env; this dealloc]
}

// NSCoding implementation
- (id)initWithCoder:(id)coder {
    let this: id = msg_super![env; this initWithCoder:coder];

    let mode_key = get_static_str(env, "UIContentMode");
    if msg![env; coder containsValueForKey:mode_key] {
        let mode: NSInteger = msg![env; coder decodeIntegerForKey:mode_key];
        if (0..=12).contains(&mode) {
            () = msg![env; this setContentMode:mode];
        }
    }

    let key_ns_string = get_static_str(env, "UIImage");
    let image: id = msg![env; coder decodeObjectForKey:key_ns_string];

    () = msg![env; this setImage:image];

    this
}

- (())setContentMode:(NSInteger)mode {
    () = msg_super![env; this setContentMode:mode];
    let layer: id = msg![env; this layer];
    let gravity = get_static_str(env, image_gravity(mode));
    () = msg![env; layer setContentsGravity:gravity];
}

- (id)initWithImage:(id)image { // UIImage*
    let size: CGSize = msg![env; image size];
    let frame = CGRect {
        origin: CGPoint { x: 0.0, y: 0.0 },
        size
    };
    let this = msg_super![env; this initWithFrame:frame];
    () = msg![env; this setImage:image];
    // Not sure if UIImageView does this unconditionally, or only for images
    // with alpha channels.
    () = msg![env; this setOpaque:false];
    // Unlike UIView, touches go through by default.
    () = msg![env; this setUserInteractionEnabled:false];
    this
}

- (id)initWithImage:(id)image highlightedImage:(id)highlighted {
    let view: id = msg![env; this initWithImage:image];
    () = msg![env; view setHighlightedImage:highlighted];
    view
}

- (())layoutSubviews {
    () = msg_super![env; this layoutSubviews];
    let host = env.objc.borrow::<UIImageViewHostObject>(this);
    let image = if host.highlighted && host.highlighted_image != nil {
        host.highlighted_image
    } else { host.image };
    if super::super::ui_image::has_caps(env, image) {
        display_image(env, this);
    }
}

- (id)image {
    env.objc.borrow::<UIImageViewHostObject>(this).image
}

- (())setImage:(id)new_image { // UIImage*
    let image = retain(env, new_image);
    let old = std::mem::replace(&mut env.objc.borrow_mut::<UIImageViewHostObject>(this).image, image);
    display_image(env, this);
    release(env, old);
}

- (id)highlightedImage {
    env.objc.borrow::<UIImageViewHostObject>(this).highlighted_image
}
- (())setHighlightedImage:(id)image {
    let image = retain(env, image);
    let host = env.objc.borrow_mut::<UIImageViewHostObject>(this);
    let old = std::mem::replace(&mut host.highlighted_image, image);
    if host.highlighted {
        display_image(env, this);
    }
    release(env, old);
}
- (bool)isHighlighted {
    env.objc.borrow::<UIImageViewHostObject>(this).highlighted
}
- (())setHighlighted:(bool)highlighted {
    let host = env.objc.borrow_mut::<UIImageViewHostObject>(this);
    if host.highlighted != highlighted {
        host.highlighted = highlighted;
        display_image(env, this);
    }
}

- (id)animationImages {
    env.objc.borrow::<UIImageViewHostObject>(this).animation_images
}
- (())setAnimationImages:(id)images { // NSArray<UIImage *>*
    let images: id = msg![env; images copy];
    let host_obj = env.objc.borrow_mut::<UIImageViewHostObject>(this);
    let old = std::mem::replace(&mut host_obj.animation_images, images);
    release(env, old);
}

- (NSTimeInterval)animationDuration {
    env.objc.borrow::<UIImageViewHostObject>(this).animation_duration
}
- (())setAnimationDuration:(NSTimeInterval)duration {
    env.objc.borrow_mut::<UIImageViewHostObject>(this).animation_duration = duration;
}

- (NSInteger)animationRepeatCount {
    env.objc.borrow::<UIImageViewHostObject>(this).animation_repeat_count
}
- (())setAnimationRepeatCount:(NSInteger)count {
    env.objc.borrow_mut::<UIImageViewHostObject>(this).animation_repeat_count = count;
}

// Like UIKit, this shows the images with a keyframe animation of the
// layer's contents.
- (())startAnimating {
    let &UIImageViewHostObject {
        animation_images,
        animation_duration,
        animation_repeat_count,
        ..
    } = env.objc.borrow(this);
    let count: NSUInteger = msg![env; animation_images count];
    if count == 0 {
        return;
    }
    let mut cg_images = Vec::new();
    for i in 0..count {
        let image: id = msg![env; animation_images objectAtIndex:i];
        let cg_image: id = msg![env; image CGImage];
        // The array takes ownership of a reference.
        retain(env, cg_image);
        cg_images.push(cg_image);
    }
    let values = ns_array::from_vec(env, cg_images);

    // The default is 30 images a second.
    let duration = if animation_duration > 0.0 {
        animation_duration
    } else {
        count as NSTimeInterval / 30.0
    };
    // A repeat count of 0 means forever.
    let repeat_count = if animation_repeat_count > 0 {
        animation_repeat_count as f32
    } else {
        f32::MAX
    };

    let key = get_static_str(env, ANIMATION_KEY);
    let mode = get_static_str(env, kCAAnimationDiscrete);
    let animation: id = msg_class![env; CAKeyframeAnimation animationWithKeyPath:key];
    () = msg![env; animation setValues:values];
    () = msg![env; animation setCalculationMode:mode];
    () = msg![env; animation setDuration:duration];
    () = msg![env; animation setRepeatCount:repeat_count];
    release(env, values);

    let layer: id = msg![env; this layer];
    () = msg![env; layer addAnimation:animation forKey:key];
}

- (())stopAnimating {
    let key = get_static_str(env, ANIMATION_KEY);
    let layer: id = msg![env; this layer];
    () = msg![env; layer removeAnimationForKey:key];
}

- (bool)isAnimating {
    let key = get_static_str(env, ANIMATION_KEY);
    let layer: id = msg![env; this layer];
    let animation: id = msg![env; layer animationForKey:key];
    animation != nil
}

@end

};

#[cfg(test)]
#[test]
fn phase8_highlight_selects_layer_contents_without_losing_the_normal_image() {
    use crate::frameworks::core_graphics::cg_image::{from_image, CGImageRelease};
    use crate::image::Image;
    use crate::Environment;
    let env = &mut Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let a = from_image(env, Image::from_pixel_vec(vec![255, 0, 0, 255], (1, 1)));
    let b = from_image(env, Image::from_pixel_vec(vec![0, 0, 255, 255], (1, 1)));
    let normal: id = msg_class![env; UIImage imageWithCGImage:a];
    let alternate: id = msg_class![env; UIImage imageWithCGImage:b];
    let view: id = msg_class![env; UIImageView alloc];
    let view: id = msg![env; view initWithImage:normal];
    let layer: id = msg![env; view layer];
    () = msg![env; view setHighlightedImage:alternate];
    () = msg![env; view setHighlightedImage:alternate];
    release(env, pool);
    let pool: id = msg_class![env; NSAutoreleasePool new];
    for (state, expected) in [(false, a), (true, b), (false, a), (true, b)] {
        () = msg![env; view setHighlighted:state];
        let actual: bool = msg![env; view isHighlighted];
        let contents: id = msg![env; layer contents];
        let stored: id = msg![env; view image];
        assert_eq!((actual, contents, stored), (state, expected, normal));
    }
    () = msg![env; view setHighlightedImage:nil];
    let fallback: id = msg![env; layer contents];
    assert_eq!(fallback, a);
    release(env, view);
    release(env, pool);
    assert_eq!(env.objc.get_refcount(a).get(), 1);
    assert_eq!(env.objc.get_refcount(b).get(), 1);
    CGImageRelease(env, a);
    CGImageRelease(env, b);
}


#[test]
fn phase28_stretch_preserves_corners_and_shared_source_on_resize() {
    use crate::frameworks::core_graphics::cg_image::{borrow_image, from_image, CGImageRelease};
    use crate::image::Image;
    let env = &mut crate::Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let pixels = (0u8..9).flat_map(|c| [c, 0, 0, 255]).collect();
    let raw = from_image(env, Image::from_pixel_vec(pixels, (3, 3)));
    let source: id = msg_class![env; UIImage imageWithCGImage:raw];
    let frame: id = msg![env; source stretchableImageWithLeftCapWidth:1i32 topCapHeight:1i32];
    assert_ne!(source, frame);
    let original_cap: NSInteger = msg![env; source leftCapWidth];
    assert_eq!(original_cap, 0);
    let view: id = msg_class![env; UIImageView alloc];
    let view: id = msg![env; view initWithImage:frame];
    let layer: id = msg![env; view layer];
    for (w, h) in [(7u32, 5u32), (4, 6), (3, 3)] {
        let bounds = CGRect { origin: CGPoint::default(), size: CGSize { width: w as _, height: h as _ } };
        () = msg![env; view setBounds:bounds];
        () = msg![env; view layoutIfNeeded];
        let current: id = msg![env; layer contents];
        let raster = borrow_image(&env.objc, current);
        assert_eq!(raster.dimensions(), (w, h));
        for y in 0..h {
            for x in 0..w {
                let edge = |n: u32, len: u32| -> u8 { if n == 0 { 0 } else if n == len - 1 { 2 } else { 1 } };
                assert_eq!(raster.pixels()[((y*w+x)*4) as usize],
                    edge(y, h)*3 + edge(x, w));
            }
        }
    }
    () = msg![env; view setImage:source];
    let stored: id = msg![env; layer contents];
    assert_eq!(stored, raw);
    release(env, view);
    release(env, pool);
    assert_eq!(env.objc.get_refcount(raw).get(), 1);
    CGImageRelease(env, raw);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
    env.mem.free(stack);
}
