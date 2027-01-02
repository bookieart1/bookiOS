/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `CALayer`.

use crate::dyld::{ConstantExports, HostConstant};
use crate::frameworks::core_animation::ca_transaction;
use crate::frameworks::core_animation::ca_transform_3d::CATransform3D;
use crate::frameworks::core_foundation::time::CFTimeInterval;
use crate::frameworks::core_graphics::cg_affine_transform::{
    CGAffineTransform, CGAffineTransformIdentity,
};
use crate::frameworks::core_graphics::cg_bitmap_context::{
    CGBitmapContextCreate, CGBitmapContextGetHeight, CGBitmapContextGetWidth,
};
use crate::frameworks::core_graphics::cg_color::{CGColorHostObject, CGColorRef};
use crate::frameworks::core_graphics::cg_color_space::CGColorSpaceCreateDeviceRGB;
use crate::frameworks::core_graphics::cg_context::{
    set_ctm, CGContextClearRect, CGContextGetCTM, CGContextRef, CGContextRelease,
    CGContextScaleCTM, CGContextTranslateCTM,
};
use crate::frameworks::core_graphics::cg_image::{
    kCGImageAlphaPremultipliedLast, kCGImageByteOrder32Big,
};
use crate::frameworks::core_graphics::{CGFloat, CGPoint, CGRect, CGSize};
use crate::frameworks::foundation::ns_string::{self, get_static_str, to_rust_string};
use crate::mem::{GuestUSize, Ptr};
use crate::objc::{
    autorelease, id, msg, msg_class, msg_super, nil, objc_classes, release, retain, todo_objc_setter,
    ClassExports, HostObject, ObjC,
};
use crate::Environment;
use std::collections::{HashMap, HashSet};

#[derive(Clone)]
pub(super) struct CALayerHostObject {
    /// Possibly nil, usually a UIView. This is a weak reference.
    pub(super) delegate: id,
    /// Sublayers in back-to-front order. These are strong references.
    pub(super) sublayers: Vec<id>,
    /// The superlayer. This is a weak reference.
    superlayer: id,
    ever_attached: bool,
    pub(super) bounds: CGRect,
    pub(super) position: CGPoint,
    pub(super) anchor_point: CGPoint,
    pub(super) affine_transform: CGAffineTransform,
    sublayer_transform: CATransform3D,
    pub(super) hidden: bool,
    pub(super) opaque: bool,
    pub(super) opacity: f32,
    /// Scale between layer coordinates and backing pixels. On historical iOS
    /// CALayer defaults to 1.0; UIKit may set a different value explicitly.
    pub(super) contents_scale: CGFloat,
    pub(super) z_position: CGFloat,
    pub(super) background_color: Option<CGColorHostObject>,
    pub(super) corner_radius: CGFloat,
    pub(super) border_color: Option<CGColorHostObject>,
    pub(super) border_width: CGFloat,
    pub(super) needs_display: bool,
    pub(super) needs_display_on_bounds_change: bool,
    /// `CGImageRef*`
    pub(super) contents: id,
    /// The part of `contents` to show, in unit co-ordinates.
    pub(super) masks_to_bounds: bool,
    pub(super) contents_center: CGRect,
    pub(super) contents_rect: CGRect,
    pub(super) contents_gravity: ContentsGravity,
    pub(super) min_filter: &'static str,
    pub(super) mag_filter: &'static str,
    /// Optional media object retained by AVPlayerLayer. Core Animation owns
    /// the storage so AVFoundation subclasses keep the exact CALayer host
    /// representation required by inherited layer behavior.
    media_player: id,
    video_gravity: id,
    /// For CAEAGLLayer only
    pub(super) drawable_properties: id,
    /// Last storage allocation in guest pixels, for the opt-in launch check.
    launch_storage: Option<(u32, u32)>,
    direct_presented: bool,
    pub(super) needs_es2_compositor: bool,
    /// For CAEAGLLayer only (internal state for compositor)
    pub(super) presented_pixels: Option<(Vec<u8>, u32, u32)>,
    /// Internal, only exposed when calling `drawLayer:inContext:`
    pub(super) cg_context: Option<CGContextRef>,
    /// Internal state for compositor
    pub(super) gles_texture: Option<crate::gles::gles11_raw::types::GLuint>,
    /// Internal state for compositor
    pub(super) gles_texture_is_up_to_date: bool,
    /// Internal state for compositor: the `contents` the texture was made
    /// from, which an animation can change without `setContents:`.
    pub(super) gles_texture_contents: id,
    pub(super) animations: HashMap<String, id>, // CAAnimation*
    pub(super) anonymous_animations: HashSet<id>, // CAAnimation*
}
impl HostObject for CALayerHostObject {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ContentsGravity {
    Center,
    Top,
    Bottom,
    Left,
    Right,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    Resize,
    ResizeAspect,
    ResizeAspectFill,
}

impl ContentsGravity {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Center => "center",
            Self::Top => "top",
            Self::Bottom => "bottom",
            Self::Left => "left",
            Self::Right => "right",
            Self::TopLeft => "topLeft",
            Self::TopRight => "topRight",
            Self::BottomLeft => "bottomLeft",
            Self::BottomRight => "bottomRight",
            Self::Resize => "resize",
            Self::ResizeAspect => "resizeAspect",
            Self::ResizeAspectFill => "resizeAspectFill",
        }
    }
}

// UIView indices exclude independent CALayers, including decorations.
pub(crate) fn view_insertion_slot(env: &Environment, parent: id, previous: Option<id>, index: usize) -> u32 {
    let layers = &env.objc.borrow::<CALayerHostObject>(parent).sublayers;
    previous.and_then(|child| layers.iter().position(|&v| v == child))
        .map(|pos| pos + 1).unwrap_or(index.min(layers.len())) as u32
}

// Preserve manually inserted layers and both children's ownership.
pub(crate) fn swap_children(env: &mut Environment, parent: id, a: id, b: id) -> bool {
    let layers = &mut env.objc.borrow_mut::<CALayerHostObject>(parent).sublayers;
    let Some(i) = layers.iter().position(|&v| v == a) else { return false };
    let Some(j) = layers.iter().position(|&v| v == b) else { return false };
    layers.swap(i, j);
    true
}

pub(crate) fn set_es2_compositor(env: &mut Environment, layer: id, required: bool) {
    env.objc.borrow_mut::<CALayerHostObject>(layer).needs_es2_compositor = required;
}

pub(crate) fn set_launch_storage(env: &mut Environment, layer: id, size: Option<(u32, u32)>) {
    env.objc.borrow_mut::<CALayerHostObject>(layer).direct_presented = false;
    let window = &env.framework_state.uikit.ui_view.ui_window;
    if env.options.layout_swapped_drawable && !window.launch_layout_closed && !window.launch_drawable_refit {
        let scale = env.options.scale_hack.get();
        env.objc.borrow_mut::<CALayerHostObject>(layer).launch_storage =
            size.map(|(w, h)| (w / scale, h / scale));
    }
}

// A controller can be mounted as a separate strip over another
// controller's screen. Inspect backing geometry without re-entering
// guest frame/transform overrides during appearance callbacks.
pub(crate) fn origin_aligned_size(env: &Environment, layer: id) -> Option<CGSize> {
    let h = env.objc.borrow::<CALayerHostObject>(layer);
    let size = h.bounds.size;
    (!h.hidden && h.opacity > 0.0 && h.affine_transform == CGAffineTransformIdentity
        && h.bounds.origin.x == 0.0 && h.bounds.origin.y == 0.0
        && h.position.x == size.width * h.anchor_point.x
        && h.position.y == size.height * h.anchor_point.y).then_some(size)
}

pub(crate) fn mount_geometry(env: &Environment, layer: id) -> (CGSize, CGAffineTransform) {
    let host = env.objc.borrow::<CALayerHostObject>(layer);
    (host.bounds.size, host.affine_transform)
}

pub(crate) fn visible_drawable(env: &Environment, layer: id) -> bool {
    let host = env.objc.borrow::<CALayerHostObject>(layer);
    !host.hidden && host.opacity > 0.0 && host.presented_pixels.is_some()
}

pub(crate) fn mark_direct_present(env: &mut Environment, layer: id) {
    env.objc.borrow_mut::<CALayerHostObject>(layer).direct_presented = true;
}

pub(crate) fn presented_direct_size(env: &Environment, layer: id) -> Option<CGSize> {
    if !env.objc.borrow::<CALayerHostObject>(layer).direct_presented {
        return None;
    }
    origin_aligned_size(env, layer)
}

pub(crate) fn visible_launch_layer(env: &Environment, layer: id) -> Option<bool> {
    let host = env.objc.get_host_object(layer)?.as_any().downcast_ref::<CALayerHostObject>()?;
    if host.hidden {
        return None;
    }
    let size = host.bounds.size;
    Some(host.launch_storage.is_some_and(|stored| swapped_extent(stored, (size.width, size.height))))
}

fn swapped_extent((w, h): (u32, u32), (bw, bh): (f32, f32)) -> bool {
    // Match renderbufferStorage:fromDrawable: even after a floating-point rotation.
    w != h && w > 0 && h > 0 && bw.round() == h as f32 && bh.round() == w as f32
}

#[cfg(test)]
#[test]
fn phase20_swapped_drawable_requires_two_inverted_pixel_extents() {
    assert!(swapped_extent((320, 480), (480.0, 320.00003)));
    assert!(swapped_extent((480, 320), (319.99997, 480.0)));
    assert!(!swapped_extent((320, 480), (320.0, 480.0)));
    assert!(!swapped_extent((320, 480), (480.0, 320.5)));
    assert!(!swapped_extent((0, 480), (480.0, 0.0)));
    assert!(!swapped_extent((320, 320), (320.0, 320.0)));
    assert!(!swapped_extent((320, 480), (480.0, f32::NAN)));
}

impl CALayerHostObject {
    fn attach_to(&mut self, parent: id) {
        self.superlayer = parent;
        self.ever_attached = true;
    }

    // A new standalone layer has no prior visible geometry to interpolate.
    // Preserve delegate-driven actions and subsequent moves/reparenting.
    fn initializing_geometry(&self) -> bool {
        !self.ever_attached && self.superlayer == nil && self.delegate == nil
    }

    // Animation and layout need drawable dimensions, not a second copy of
    // the pixel data. Keep ownership on the original throughout rendering.
    pub(super) fn layout_snapshot(&mut self) -> Self {
        let pixels = self.presented_pixels.take();
        let mut snapshot = self.clone();
        snapshot.presented_pixels = pixels.as_ref().map(|(_, w, h)| (Vec::new(), *w, *h));
        self.presented_pixels = pixels;
        snapshot
    }

    /// Internal helper method: generate a transformation matrix to transform
    /// from the superlayer's co-ordinate space (the space that the layer's
    /// position is specified in) to the layer's internal co-ordinate space
    /// (the space that the layer's bounds and its sublayers' positions are
    /// specified in).
    pub(super) fn child_space(&self) -> CGAffineTransform {
        let t = self.sublayer_transform.affine_part();
        if t == CGAffineTransformIdentity { return t; }
        let x = self.bounds.origin.x + self.bounds.size.width * self.anchor_point.x;
        let y = self.bounds.origin.y + self.bounds.size.height * self.anchor_point.y;
        CGAffineTransform::make_translation(-x, -y)
            .concat(t)
            .concat(CGAffineTransform::make_translation(x, y))
    }

    pub(super) fn superlayer_to_layer_transform(&self) -> CGAffineTransform {
        CGAffineTransform::make_translation(-self.bounds.origin.x, -self.bounds.origin.y)
            .concat(CGAffineTransform::make_translation(
                -self.bounds.size.width * self.anchor_point.x,
                -self.bounds.size.height * self.anchor_point.y,
            ))
            .concat(self.affine_transform)
            .concat(CGAffineTransform::make_translation(
                self.position.x,
                self.position.y,
            ))
    }
}

// Snapshot the model tree in the receiver's own coordinates. GPU-only
// surfaces have no bitmap backing here. Do not read the host framebuffer.
fn snapshot_layer(env: &mut Environment, layer: id, ctx: CGContextRef, root: bool) {
    use crate::frameworks::core_graphics::{
        cg_bitmap_context::CGBitmapContextCreateImage, cg_context::*, cg_image::CGImageRelease,
    };
    let model = env.objc.borrow::<CALayerHostObject>(layer);
    if model.hidden || model.opacity <= 0.0 { return; }
    () = msg![env; layer displayIfNeeded];
    let model = env.objc.borrow_mut::<CALayerHostObject>(layer).layout_snapshot();
    CGContextSaveGState(env, ctx);
    if !root {
        CGContextConcatCTM(env, ctx, model.superlayer_to_layer_transform());
    }
    if model.masks_to_bounds {
        CGContextClipToRect(env, ctx, model.bounds);
    }
    let group = model.opacity < 1.0;
    if group {
        CGContextMultiplyAlpha(env, ctx, model.opacity);
        CGContextBeginTransparencyLayer(env, ctx, Ptr::null());
    }
    let bounds = model.bounds;
    if bounds.size.width > 0.0 && bounds.size.height > 0.0 {
        if let Some(ref c) = model.background_color {
            CGContextSetRGBFillColor(env, ctx, c.r, c.g, c.b, c.a);
            CGContextFillRect(env, ctx, bounds);
        }
        if model.contents != nil {
            CGContextDrawImage(env, ctx, bounds, model.contents);
        } else if let Some(source) = model.cg_context {
            let image = CGBitmapContextCreateImage(env, source);
            if !image.is_null() {
                CGContextDrawImage(env, ctx, bounds, image);
                CGImageRelease(env, image);
            }
        }
    }
    CGContextConcatCTM(env, ctx, model.child_space());
    let mut children = model.sublayers;
    // Drawing callbacks may detach siblings.
    for &child in &children { retain(env, child); }
    children.sort_by(|a,b| env.objc.borrow::<CALayerHostObject>(*a).z_position
        .total_cmp(&env.objc.borrow::<CALayerHostObject>(*b).z_position));
    for child in children {
        snapshot_layer(env, child, ctx, false);
        release(env, child);
    }
    if group { CGContextEndTransparencyLayer(env, ctx); }
    CGContextRestoreGState(env, ctx);
}

fn layer_filter(env: &mut Environment, filter: id) -> &'static str {
    if filter == nil { return kCAFilterLinear; }
    match to_rust_string(env, filter).as_ref() {
        "linear" | kCAFilterLinear => kCAFilterLinear,
        "nearest" | kCAFilterNearest => kCAFilterNearest,
        "trilinear" | kCAFilterTrilinear => kCAFilterTrilinear,
        other => panic!("unknown layer filter {other:?}"),
    }
}

pub const kCAFilterLinear: &str = "kCAFilterLinear";
pub const kCAFilterNearest: &str = "kCAFilterNearest";
pub const kCAFilterTrilinear: &str = "kCAFilterTrilinear";

pub const CONSTANTS: ConstantExports = &[
    ("_kCAFilterLinear", HostConstant::NSString(kCAFilterLinear)),
    (
        "_kCAFilterNearest",
        HostConstant::NSString(kCAFilterNearest),
    ),
    (
        "_kCAFilterTrilinear",
        HostConstant::NSString(kCAFilterTrilinear),
    ),
    ("_kCAGravityCenter", HostConstant::NSString("center")),
    ("_kCAGravityTop", HostConstant::NSString("top")),
    ("_kCAGravityBottom", HostConstant::NSString("bottom")),
    ("_kCAGravityLeft", HostConstant::NSString("left")),
    ("_kCAGravityRight", HostConstant::NSString("right")),
    ("_kCAGravityTopLeft", HostConstant::NSString("topLeft")),
    ("_kCAGravityTopRight", HostConstant::NSString("topRight")),
    (
        "_kCAGravityBottomLeft",
        HostConstant::NSString("bottomLeft"),
    ),
    (
        "_kCAGravityBottomRight",
        HostConstant::NSString("bottomRight"),
    ),
    ("_kCAGravityResize", HostConstant::NSString("resize")),
    (
        "_kCAGravityResizeAspect",
        HostConstant::NSString("resizeAspect"),
    ),
    (
        "_kCAGravityResizeAspectFill",
        HostConstant::NSString("resizeAspectFill"),
    ),
];

fn has_draw_delegate(env: &Environment, delegate: id) -> bool {
    delegate != nil && env.objc.class_has_method_named(
        ObjC::read_isa(delegate, &env.mem), "drawLayer:inContext:",
    )
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation CALayer: NSObject

+ (id)alloc {
    let host_object = Box::new(CALayerHostObject {
        delegate: nil,
        sublayers: Vec::new(),
        superlayer: nil,
        ever_attached: false,
        bounds: CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize { width: 0.0, height: 0.0 }
        },
        position: CGPoint { x: 0.0, y: 0.0 },
        anchor_point: CGPoint { x: 0.5, y: 0.5 },
        affine_transform: CGAffineTransformIdentity,
        sublayer_transform: CGAffineTransformIdentity.into(),
        hidden: false,
        opaque: false,
        opacity: 1.0,
        contents_scale: 1.0,
        z_position: 0.0,
        background_color: None, // transparency
        corner_radius: 0.0,
        border_color: None,
        border_width: 0.0,
        needs_display: false,
        needs_display_on_bounds_change: false,
        contents: nil,
        masks_to_bounds: false,
        contents_center: CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize { width: 1.0, height: 1.0 }
        },
        contents_rect: CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize { width: 1.0, height: 1.0 }
        },
        contents_gravity: ContentsGravity::Resize,
        min_filter: kCAFilterLinear,
        mag_filter: kCAFilterLinear,
        media_player: nil,
        video_gravity: nil,
        drawable_properties: nil,
        launch_storage: None,
        direct_presented: false,
        needs_es2_compositor: false,
        presented_pixels: None,
        cg_context: None,
        gles_texture: None,
        gles_texture_is_up_to_date: false,
        gles_texture_contents: nil,
        animations: HashMap::new(),
        anonymous_animations: HashSet::new(),
    });
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

+ (id)layer {
    let new_layer: id = msg![env; this alloc];
    msg![env; new_layer init]
}

- (())dealloc {
    let &mut CALayerHostObject {
        drawable_properties,
        contents,
        media_player,
        video_gravity,
        superlayer,
        cg_context,
        ref mut sublayers,
        ..
    } = env.objc.borrow_mut(this);
    let sublayers = std::mem::take(sublayers);

    let host = env.objc.borrow_mut::<CALayerHostObject>(this);
    let anonymous = std::mem::take(&mut host.anonymous_animations);
    let keyed = std::mem::take(&mut host.animations);
    for animation in anonymous.into_iter().chain(keyed.into_values()) {
        super::ca_animation::interrupt_ui_group(env, animation);
        release(env, animation);
    }

    if drawable_properties != nil {
        release(env, drawable_properties);
    }

    if contents != nil {
        release(env, contents);
    }

    if media_player != nil {
        release(env, media_player);
    }
    release(env, video_gravity);

    if let Some(cg_context) = cg_context {
        CGContextRelease(env, cg_context);
    }

    assert!(superlayer == nil);
    for sublayer in sublayers {
        env.objc.borrow_mut::<CALayerHostObject>(sublayer).superlayer = nil;
        release(env, sublayer);
    }

    env.objc.dealloc_object(this, &mut env.mem)
}

- (id)delegate {
    env.objc.borrow::<CALayerHostObject>(this).delegate
}
- (())setDelegate:(id)delegate {
    env.objc.borrow_mut::<CALayerHostObject>(this).delegate = delegate;
}

- (id)superlayer {
    env.objc.borrow::<CALayerHostObject>(this).superlayer
}
// TODO: sublayers accessors

- (())addSublayer:(id)layer {
    if env.objc.borrow::<CALayerHostObject>(layer).superlayer == this {
        () = msg![env; this bringSublayerToFront:layer];
    } else {
        retain(env, layer);
        () = msg![env; layer removeFromSuperlayer];
        env.objc.borrow_mut::<CALayerHostObject>(layer).attach_to(this);
        env.objc.borrow_mut::<CALayerHostObject>(this).sublayers.push(layer);
    }
}

- (())insertSublayer:(id)layer atIndex:(u32)idx {
    retain(env, layer);
    () = msg![env; layer removeFromSuperlayer];
    env.objc.borrow_mut::<CALayerHostObject>(layer).attach_to(this);

    let CALayerHostObject { ref mut sublayers, .. } = env.objc.borrow_mut(this);
    sublayers.insert(idx.try_into().unwrap(), layer);
}

- (())insertSublayer:(id)layer below:(id)sibling {
    retain(env, layer);
    () = msg![env; layer removeFromSuperlayer];
    env.objc.borrow_mut::<CALayerHostObject>(layer).attach_to(this);

    let CALayerHostObject { ref mut sublayers, .. } = env.objc.borrow_mut(this);
    let idx = sublayers.iter().position(|&sublayer| sublayer == sibling).unwrap();
    sublayers.insert(idx, layer);
}

- (())removeFromSuperlayer {
    let CALayerHostObject { ref mut superlayer, .. } = env.objc.borrow_mut(this);
    let superlayer = std::mem::take(superlayer);
    if superlayer == nil {
        return;
    }

    let CALayerHostObject { ref mut sublayers, .. } = env.objc.borrow_mut(superlayer);
    let idx = sublayers.iter().position(|&sublayer| sublayer == this).unwrap();
    let sublayer = sublayers.remove(idx);
    assert!(sublayer == this);
    release(env, this);
}

- (CGRect)bounds {
    env.objc.borrow::<CALayerHostObject>(this).bounds
}
- (())setBounds:(CGRect)bounds {
    let host_object = env.objc.borrow_mut::<CALayerHostObject>(this);
    let old_bounds = std::mem::replace(&mut host_object.bounds, bounds);
    if old_bounds != bounds && !host_object.initializing_geometry() && is_implicit_animation_enabled(env, this) {
        let old_bounds: id = msg_class![env; NSValue valueWithCGRect:old_bounds];
        let bounds: id = msg_class![env; NSValue valueWithCGRect:bounds];
        add_default_implied_basic_animation(env, this, "bounds", old_bounds, bounds);
    }
    if env.objc.borrow::<CALayerHostObject>(this).needs_display_on_bounds_change {
        () = msg![env; this setNeedsDisplay];
    }
}

- (CGPoint)position {
    env.objc.borrow::<CALayerHostObject>(this).position
}
- (())setPosition:(CGPoint)position {
    let host_object = env.objc.borrow_mut::<CALayerHostObject>(this);
    let old_position = std::mem::replace(&mut host_object.position, position);
    if old_position != position && !host_object.initializing_geometry() && is_implicit_animation_enabled(env, this) {
        let old_position: id = msg_class![env; NSValue valueWithCGPoint:old_position];
        let position: id = msg_class![env; NSValue valueWithCGPoint:position];
        add_default_implied_basic_animation(env, this, "position", old_position, position);
    }
}

- (CGPoint)anchorPoint {
    env.objc.borrow::<CALayerHostObject>(this).anchor_point
}
- (())setAnchorPoint:(CGPoint)anchor_point {
    let host_object = env.objc.borrow_mut::<CALayerHostObject>(this);
    let old_anchor_point = std::mem::replace(&mut host_object.anchor_point, anchor_point);
    if is_implicit_animation_enabled(env, this) && old_anchor_point != anchor_point {
        let old_anchor_point: id = msg_class![env; NSValue valueWithCGPoint:old_anchor_point];
        let anchor_point: id = msg_class![env; NSValue valueWithCGPoint:anchor_point];
        add_default_implied_basic_animation(env, this, "anchorPoint", old_anchor_point, anchor_point);
    }
}

- (CGAffineTransform)affineTransform {
    env.objc.borrow::<CALayerHostObject>(this).affine_transform
}
// The host type encoding cannot describe these struct returns. Keep
// their typed calls here, where the property and its ABI are known.
// Core Animation exposes these paths on the layer. Generic KVC would
// split them at the dot and ask an opaque NSValue for "scale".
- (id)valueForKeyPath:(id)key_path {
    let path = to_rust_string(env, key_path).into_owned();
    let component = match path.as_str() {
        "transform.rotation" | "transform.rotation.z" => 2,
        "transform.scale" | "transform.scale.x" => 3,
        "transform.scale.y" => 5,
        _ => return msg_super![env; this valueForKeyPath:key_path],
    };
    let t: CGAffineTransform = msg![env; this affineTransform];
    let scalar = super::animation::transform_components(t)[component];
    msg_class![env; NSNumber numberWithFloat:scalar]
}
- (())setValue:(id)value forKeyPath:(id)key_path {
    let path = to_rust_string(env, key_path).into_owned();
    let indices: &[usize] = match path.as_str() {
        "transform.rotation" | "transform.rotation.z" => &[2],
        "transform.scale" => &[3, 5],
        "transform.scale.x" => &[3],
        "transform.scale.y" => &[5],
        _ => {
            () = msg_super![env; this setValue:value forKeyPath:key_path];
            return;
        }
    };
    let scalar: CGFloat = msg![env; value floatValue];
    let t: CGAffineTransform = msg![env; this affineTransform];
    let mut parts = super::animation::transform_components(t);
    for &i in indices {
        parts[i] = scalar;
    }
    let result = super::animation::transform_from_components(&parts);
    () = msg![env; this setAffineTransform:result];
}

- (id)valueForKey:(id)key {
    match to_rust_string(env, key).as_ref() {
        "transform" => {
            let value: CATransform3D = msg![env; this transform];
            msg_class![env; NSValue valueWithCATransform3D:value]
        }
        "sublayerTransform" => {
            let value: CATransform3D = msg![env; this sublayerTransform];
            msg_class![env; NSValue valueWithCATransform3D:value]
        }
        "position" | "anchorPoint" => {
            let point: CGPoint = if to_rust_string(env, key) == "position" {
                msg![env; this position]
            } else {
                msg![env; this anchorPoint]
            };
            msg_class![env; NSValue valueWithCGPoint:point]
        }
        "bounds" => {
            let rect: CGRect = msg![env; this bounds];
            msg_class![env; NSValue valueWithCGRect:rect]
        }
        _ => msg_super![env; this valueForKey:key],
    }
}
- (())setValue:(id)value forKey:(id)key {
    match to_rust_string(env, key).as_ref() {
        "transform" => {
            let t: CATransform3D = msg![env; value CATransform3DValue];
            () = msg![env; this setTransform:t];
        }
        "sublayerTransform" => {
            let t: CATransform3D = msg![env; value CATransform3DValue];
            () = msg![env; this setSublayerTransform:t];
        }
        "position" => {
            let point: CGPoint = msg![env; value CGPointValue];
            () = msg![env; this setPosition:point];
        }
        "anchorPoint" => {
            let point: CGPoint = msg![env; value CGPointValue];
            () = msg![env; this setAnchorPoint:point];
        }
        "bounds" => {
            let rect: CGRect = msg![env; value CGRectValue];
            () = msg![env; this setBounds:rect];
        }
        _ => () = msg_super![env; this setValue:value forKey:key],
    }
}

- (CATransform3D)sublayerTransform {
    env.objc.borrow::<CALayerHostObject>(this).sublayer_transform
}
- (())setSublayerTransform:(CATransform3D)transform {
    if !transform.is_affine() {
        log_once!("Only the affine part of sublayerTransform is rendered.");
    }
    env.objc.borrow_mut::<CALayerHostObject>(this).sublayer_transform = transform;
}

- (CATransform3D)transform {
    env.objc.borrow::<CALayerHostObject>(this).affine_transform.into()
}
- (())setTransform:(CATransform3D)transform {
    if !transform.is_affine() {
        log_once!("Warning: only the 2D part of 3D layer transforms is supported.");
    }
    () = msg![env; this setAffineTransform:(transform.affine_part())];
}
- (())setAffineTransform:(CGAffineTransform)affine_transform {
    let host_object = env.objc.borrow_mut::<CALayerHostObject>(this);
    let old_affine_transform = std::mem::replace(&mut host_object.affine_transform, affine_transform);
    if is_implicit_animation_enabled(env, this) && old_affine_transform != affine_transform {
        let start: CATransform3D = old_affine_transform.into();
        let end: CATransform3D = affine_transform.into();
        let from: id = msg_class![env; NSValue valueWithCATransform3D:start];
        let to: id = msg_class![env; NSValue valueWithCATransform3D:end];
        add_default_implied_basic_animation(env, this, "transform", from, to);
    }
}

- (CGRect)frame {
    let host_obj @ &CALayerHostObject {
        bounds,
        ..
    } = env.objc.borrow(this);
    host_obj.superlayer_to_layer_transform().apply_to_rect(CGRect {
        origin: CGPoint { x: bounds.origin.x, y: bounds.origin.y },
        size: bounds.size,
    })
}
- (())setFrame:(CGRect)frame {
    let CALayerHostObject {
        anchor_point,
        affine_transform,
        ..
    } = env.objc.borrow_mut(this);

    let inverse_transform = CGAffineTransform::make_translation(
        -frame.size.width * anchor_point.x,
        -frame.size.height * anchor_point.y,
    )
    .concat(*affine_transform).invert();

    // Not the same as ::apply_to_size() as this does not ignore translation.
    let transformed_size = inverse_transform.apply_to_rect(CGRect {
        origin: CGPoint { x: 0.0, y: 0.0 },
        size: frame.size
    }).size;
    let transformed_offset = inverse_transform.apply_to_point(CGPoint { x: 0.0, y: 0.0 });

    let new_position = CGPoint {
        x: frame.origin.x + transformed_offset.x,
        y: frame.origin.y + transformed_offset.y,
    };
    () = msg![env; this setPosition:new_position];
    let new_bounds = CGRect {
        origin: CGPoint { x: 0.0, y: 0.0 },
        size: transformed_size,
    };
    () = msg![env; this setBounds:new_bounds];
}

- (bool)isHidden {
    env.objc.borrow::<CALayerHostObject>(this).hidden
}
- (())setHidden:(bool)hidden {
    let host_object = env.objc.borrow_mut::<CALayerHostObject>(this);
    let old_hidden = std::mem::replace(&mut host_object.hidden, hidden);
    if is_implicit_animation_enabled(env, this) && old_hidden != hidden {
        // i kinda hate this
        let old_hidden: id = msg_class![env; NSNumber numberWithBool:old_hidden];
        let hidden: id = msg_class![env; NSNumber numberWithBool:hidden];
        add_default_implied_basic_animation(env, this, "hidden", old_hidden, hidden);
    }
}

- (bool)isOpaque {
    env.objc.borrow::<CALayerHostObject>(this).opaque
}
- (())setOpaque:(bool)opaque {
    env.objc.borrow_mut::<CALayerHostObject>(this).opaque = opaque;
}

- (CGFloat)zPosition {
    env.objc.borrow::<CALayerHostObject>(this).z_position
}
- (())setZPosition:(CGFloat)z_position {
    env.objc.borrow_mut::<CALayerHostObject>(this).z_position = z_position;
}

- (f32)opacity {
    env.objc.borrow::<CALayerHostObject>(this).opacity
}

- (CGFloat)contentsScale {
    env.objc.borrow::<CALayerHostObject>(this).contents_scale
}

- (())setContentsScale:(CGFloat)scale {
    assert!(scale.is_finite() && scale > 0.0);
    env.objc.borrow_mut::<CALayerHostObject>(this).contents_scale = scale;
}
- (())setOpacity:(f32)opacity {
    let host_object = env.objc.borrow_mut::<CALayerHostObject>(this);
    let old_opacity = std::mem::replace(&mut host_object.opacity, opacity);
    if is_implicit_animation_enabled(env, this) && old_opacity != opacity {
        let old_opacity: id = msg_class![env; NSNumber numberWithFloat:old_opacity];
        let opacity: id = msg_class![env; NSNumber numberWithFloat:opacity];
        add_default_implied_basic_animation(env, this, "opacity", old_opacity, opacity);
    }
}

- (CGColorRef)backgroundColor {
    if let Some(bg_color) = env.objc.borrow::<CALayerHostObject>(this).background_color {
        bg_color.autoreleased_snapshot(env)
    } else {
        nil
    }
}
- (())setBackgroundColor:(CGColorRef)new_color_ref {
    // Accept solid UIKit colors and pass their backing color to animations too.
    let new_color_ref = if new_color_ref == nil {
        nil
    } else {
        crate::frameworks::uikit::ui_color::solid_layer_color(env, new_color_ref)
            .unwrap_or(new_color_ref)
    };
    let old_color_ref = msg![env; this backgroundColor];
    let new_color = if new_color_ref == nil {
        None
    } else {
        Some(env.objc.borrow::<CGColorHostObject>(new_color_ref).layer_value())
    };
    let host_object = env.objc.borrow_mut::<CALayerHostObject>(this);
    host_object.background_color = new_color;
    if is_implicit_animation_enabled(env, this) && old_color_ref != nil && new_color_ref != nil {
        add_default_implied_basic_animation(env, this, "backgroundColor", old_color_ref, new_color_ref);
    }
}

- (CGFloat)cornerRadius {
    env.objc.borrow::<CALayerHostObject>(this).corner_radius
}
- (())setCornerRadius:(CGFloat)corner_radius {
    let host_object = env.objc.borrow_mut::<CALayerHostObject>(this);
    let old_corner_radius = std::mem::replace(&mut host_object.corner_radius, corner_radius);
    if is_implicit_animation_enabled(env, this) && old_corner_radius != corner_radius {
        let old_corner_radius: id = msg_class![env; NSNumber numberWithFloat:old_corner_radius];
        let corner_radius: id = msg_class![env; NSNumber numberWithFloat:corner_radius];
        add_default_implied_basic_animation(env, this, "cornerRadius", old_corner_radius, corner_radius);
    }
}

- (CGColorRef)borderColor {
    if let Some(color) = env.objc.borrow::<CALayerHostObject>(this).border_color {
        color.autoreleased_snapshot(env)
    } else {
        nil
    }
}
- (())setBorderColor:(CGColorRef)new_color_ref {
    let color = if new_color_ref == nil {
        None
    } else {
        Some(env.objc.borrow::<CGColorHostObject>(new_color_ref).layer_value())
    };
    env.objc.borrow_mut::<CALayerHostObject>(this).border_color = color;
    // Storage and query semantics are implemented. Border compositing remains
    // a separate rendering limitation until a game demonstrates it matters.
}

- (CGFloat)borderWidth {
    env.objc.borrow::<CALayerHostObject>(this).border_width
}
- (())setBorderWidth:(CGFloat)width {
    env.objc.borrow_mut::<CALayerHostObject>(this).border_width = width;
}

- (bool)needsDisplay {
    env.objc.borrow::<CALayerHostObject>(this).needs_display
}
- (())setNeedsDisplay {
    env.objc.borrow_mut::<CALayerHostObject>(this).needs_display = true;
}

- (())setNeedsDisplayInRect:(CGRect)_rect {
    // The compositor stores a single dirty bit rather than a damage region.
    // Redrawing the complete layer is the correct conservative superset.
    env.objc.borrow_mut::<CALayerHostObject>(this).needs_display = true;
}

- (bool)needsDisplayOnBoundsChange {
    env.objc.borrow::<CALayerHostObject>(this).needs_display_on_bounds_change
}
- (())setNeedsDisplayOnBoundsChange:(bool)value {
    env.objc.borrow_mut::<CALayerHostObject>(this).needs_display_on_bounds_change = value;
}

- (())renderInContext:(CGContextRef)context {
    if !context.is_null() {
        snapshot_layer(env, this, context, true);
    }
}

- (())drawInContext:(CGContextRef)context {
    let delegate = env.objc.borrow::<CALayerHostObject>(this).delegate;
    if has_draw_delegate(env, delegate) {
        () = msg![env; delegate drawLayer:this inContext:context];
    }
}

- (())displayIfNeeded {
    let &mut CALayerHostObject {
        ref mut needs_display,
        delegate,
        ..
    } = env.objc.borrow_mut(this);
    if !std::mem::take(needs_display) {
        return;
    }

    if delegate != nil {
        let class = ObjC::read_isa(delegate, &env.mem);
        if env.objc.class_has_method_named(class, "displayLayer:") {
            () = msg![env; delegate displayLayer:this];
            return;
        }
    }
    // A layer subclass can draw its own backing without a delegate.
    // Keep contents-only layers free of empty bitmap allocations.
    let class = ObjC::read_isa(this, &env.mem);
    let base = env.objc.get_known_class("CALayer", &mut env.mem);
    let draw = env.objc.lookup_selector("drawInContext:").unwrap();
    if !env.objc.class_overrides_method_of_superclass(class, draw, base)
        && !has_draw_delegate(env, delegate) {
        return;
    }

    let &mut CALayerHostObject {
        cg_context,
        ref mut gles_texture_is_up_to_date,
        bounds: CGRect { origin, size },
        ..
    } = env.objc.borrow_mut(this);

    // The app picker draws at the screen's real resolution, so its text is
    // sharp. For apps this is 1.
    let scale = env.window.as_ref().map_or(1.0, |window| window.ui_scale());

    // TODO: more correctly handle non-integer sizes?
    let int_width = (size.width * scale).round() as GuestUSize;
    let int_height = (size.height * scale).round() as GuestUSize;

    // Hidden or transitional views can have an empty pixel extent. Defer
    // bitmap drawing without dropping a previous backing store. A resize
    // must still redraw even if needsDisplayOnBoundsChange is false.
    if int_width == 0 || int_height == 0 {
        env.objc.borrow_mut::<CALayerHostObject>(this).needs_display = true;
        return;
    }
    *gles_texture_is_up_to_date = false;

    let need_new_context = cg_context.is_none_or(|existing|
            CGBitmapContextGetWidth(env, existing) != int_width ||
            CGBitmapContextGetHeight(env, existing) != int_height
    );
    let cg_context = if need_new_context {
        if let Some(old_context) = cg_context {
            CGContextRelease(env, old_context);
        }

        // Make sure this is in sync with the code in composition.rs that
        // uploads the texture!
        // TODO: is this the right color space?
        let color_space = CGColorSpaceCreateDeviceRGB(env);
        let cg_context = CGBitmapContextCreate(
            env,
            Ptr::null(),
            int_width,
            int_height,
            8, // bpp
            int_width.checked_mul(4).unwrap(),
            color_space,
            kCGImageByteOrder32Big | kCGImageAlphaPremultipliedLast
        );
        env.objc.borrow_mut::<CALayerHostObject>(this).cg_context = Some(cg_context);
        cg_context
    } else {
        cg_context.unwrap()
    };

    let ctm = CGContextGetCTM(env, cg_context);
    CGContextScaleCTM(env, cg_context, scale, scale);
    CGContextTranslateCTM(env, cg_context, -origin.x, -origin.y);
    // TODO: move clearing to UIKit (clearsContextBeforeDrawing)?
    CGContextClearRect(env, cg_context, CGRect { origin, size });
    () = msg![env; this drawInContext:cg_context];
    set_ctm(env, cg_context, ctm);
}

// CGImageRef*
- (id)sublayers {
    let sublayers = env.objc.borrow::<CALayerHostObject>(this).sublayers.clone();
    if sublayers.is_empty() {
        return nil;
    }
    for &sublayer in &sublayers {
        retain(env, sublayer);
    }
    let array = crate::frameworks::foundation::ns_array::from_vec(env, sublayers);
    autorelease(env, array)
}

- (id)contents {
    env.objc.borrow::<CALayerHostObject>(this).contents
}
- (())setContents:(id)new_contents {
    let host_obj = env.objc.borrow_mut::<CALayerHostObject>(this);
    host_obj.gles_texture_is_up_to_date = false;
    let old_contents = std::mem::replace(&mut host_obj.contents, new_contents);
    retain(env, new_contents);
    release(env, old_contents);
}

- (bool)masksToBounds {
    env.objc.borrow::<CALayerHostObject>(this).masks_to_bounds
}
- (())setMasksToBounds:(bool)mask {
    env.objc.borrow_mut::<CALayerHostObject>(this).masks_to_bounds = mask;
}
- (CGRect)contentsCenter {
    env.objc.borrow::<CALayerHostObject>(this).contents_center
}
- (())setContentsCenter:(CGRect)rect {
    env.objc.borrow_mut::<CALayerHostObject>(this).contents_center = rect;
}

- (CGRect)contentsRect {
    env.objc.borrow::<CALayerHostObject>(this).contents_rect
}
- (())setContentsRect:(CGRect)rect {
    // TODO: implicit animation
    env.objc.borrow_mut::<CALayerHostObject>(this).contents_rect = rect;
}

- (id)contentsGravity {
    get_static_str(env, env.objc.borrow::<CALayerHostObject>(this).contents_gravity.as_str())
}
- (())setContentsGravity:(id)gravity {
    let value = to_rust_string(env, gravity);
    let gravity = match value.as_ref() {
        "center" => ContentsGravity::Center,
        "top" => ContentsGravity::Top,
        "bottom" => ContentsGravity::Bottom,
        "left" => ContentsGravity::Left,
        "right" => ContentsGravity::Right,
        "topLeft" => ContentsGravity::TopLeft,
        "topRight" => ContentsGravity::TopRight,
        "bottomLeft" => ContentsGravity::BottomLeft,
        "bottomRight" => ContentsGravity::BottomRight,
        "resize" => ContentsGravity::Resize,
        "resizeAspect" => ContentsGravity::ResizeAspect,
        "resizeAspectFill" => ContentsGravity::ResizeAspectFill,
        _ => panic!("unsupported CALayer contentsGravity {value:?}"),
    };
    env.objc.borrow_mut::<CALayerHostObject>(this).contents_gravity = gravity;
}

- (())setEdgeAntialiasingMask:(u32)mask {
    todo_objc_setter!(this, mask);
}

- (id)magnificationFilter {
    get_static_str(env, env.objc.borrow::<CALayerHostObject>(this).mag_filter)
}
- (())setMagnificationFilter:(id)filter {
    let value = layer_filter(env, filter);
    env.objc.borrow_mut::<CALayerHostObject>(this).mag_filter = value;
}

- (id)minificationFilter {
    get_static_str(env, env.objc.borrow::<CALayerHostObject>(this).min_filter)
}
- (())setMinificationFilter:(id)filter {
    let value = layer_filter(env, filter);
    env.objc.borrow_mut::<CALayerHostObject>(this).min_filter = value;
}

- (bool)containsPoint:(CGPoint)point {
    let bounds: CGRect = msg![env; this bounds];
    let x_range = bounds.origin.x..(bounds.origin.x + bounds.size.width);
    let y_range = bounds.origin.y..(bounds.origin.y + bounds.size.height);
    let CGPoint {x, y} = point;
    x_range.contains(&x) && y_range.contains(&y)
}

- (CGPoint)convertPoint:(CGPoint)point
              fromLayer:(id)other { // CALayer*

    if this == other {
        return point;
    }

    let res = transform_for_conversion(env, this, other).apply_to_point(point);
    log_dbg!("Converted {point:?} from {other:?} to {this:?}: {res:?}");
    res
}
- (CGPoint)convertPoint:(CGPoint)point
                toLayer:(id)other { // CALayer*
    if this == other {
        return point;
    }

    let res = transform_for_conversion(env, other, this).apply_to_point(point);
    log_dbg!("Converted {point:?} from {this:?} to {other:?}: {res:?}");
    res
}
- (CGRect)convertRect:(CGRect)rect
            fromLayer:(id)other { // CALayer*

    if this == other {
        return rect;
    }

    let res = transform_for_conversion(env, this, other).apply_to_rect(rect);
    log_dbg!("Converted {rect:?} from {other:?} to {this:?}: {res:?}");
    res
}
- (CGRect)convertRect:(CGRect)rect
              toLayer:(id)other { // CALayer*
    if this == other {
        return rect;
    }

    let res = transform_for_conversion(env, other, this).apply_to_rect(rect);
    log_dbg!("Converted {rect:?} from {this:?} to {other:?}: {res:?}");
    res
}

- (())addAnimation:(id)anim // CAAnimation*
            forKey:(id)key { // NSString*
    // Like Core Animation, keep a copy, so the app can reuse the original.
    let anim: id = msg![env; anim copy];
    super::ca_animation::attach_completion(env, anim);
    let duration: CFTimeInterval = msg![env; anim duration];
    if duration == 0.0 {
        // From the docs:
        //  If the duration property of the animation is zero or negative, the
        //  duration is changed to the current value of the
        //  kCATransactionAnimationDuration transaction property (if set) or to
        //  the default value of 0.25 seconds.
        let duration: CFTimeInterval = msg_class![env; CATransaction animationDuration];
        () = msg![env; anim setDuration:duration];
    }

    if key == nil {
        log_dbg!("[(CALayer*){:?} addAnimation:{:?} forKey:{:?}]", this, anim, key);
        let inserted = env.objc.borrow_mut::<CALayerHostObject>(this).anonymous_animations.insert(anim);
        assert!(inserted);
    } else {
        let key_string = to_rust_string(env, key);
        log_dbg!("[(CALayer*){:?} addAnimation:{:?} forKey:{:?} ({:?})]", this, anim, key, key_string);
        let host_obj = env.objc.borrow_mut::<CALayerHostObject>(this);
        // An animation with the same key replaces the old one.
        if let Some(old) = host_obj.animations.insert(key_string.to_string(), anim) {
            super::ca_animation::retire_completion(env, old);
            release(env, old);
        }
    }
}

- (id)animationForKey:(id)key { // NSString*
    let key_string = to_rust_string(env, key);
    let host_obj = env.objc.borrow::<CALayerHostObject>(this);
    host_obj.animations.get(&*key_string).copied().unwrap_or(nil)
}

- (())removeAnimationForKey:(id)key { // NSString*
    let key_string = to_rust_string(env, key);
    log_dbg!("[(CALayer*){:?} removeAnimationForKey:{:?} ({:?})]", this, key, key_string);
    if let Some(anim) = env.objc.borrow_mut::<CALayerHostObject>(this).animations.remove(&*key_string) {
        super::ca_animation::retire_completion(env, anim);
        release(env, anim);
    };
}

- (())removeAllAnimations {
    log_dbg!("[(CALayer*){:?} removeAllAnimations]", this);
    let host_obj = env.objc.borrow_mut::<CALayerHostObject>(this);
    let animations: Vec<id> = host_obj.animations.drain().map(|(_, anim)| anim)
        .chain(host_obj.anonymous_animations.drain())
        .collect();
    for anim in animations {
        super::ca_animation::interrupt_ui_group(env, anim);
        release(env, anim);
    }
}

// TODO: more

@end

};

pub(crate) fn video_gravity(env: &Environment, layer: id) -> id {
    env.objc.borrow::<CALayerHostObject>(layer).video_gravity
}

pub(crate) fn set_video_gravity(env: &mut Environment, layer: id, owned: id) {
    let host = env.objc.borrow_mut::<CALayerHostObject>(layer);
    let old = std::mem::replace(&mut host.video_gravity, owned);
    release(env, old);
}

pub(crate) fn media_player(env: &Environment, layer: id) -> id {
    env.objc.borrow::<CALayerHostObject>(layer).media_player
}

pub(crate) fn set_media_player(env: &mut Environment, layer: id, player: id) {
    let previous = env.objc.borrow::<CALayerHostObject>(layer).media_player;
    if previous == player {
        return;
    }
    retain(env, player);
    env.objc.borrow_mut::<CALayerHostObject>(layer).media_player = player;
    release(env, previous);
}

pub fn remove_anonymous_animation(env: &mut Environment, layer: id, animation: id) {
    let removed = env
        .objc
        .borrow_mut::<CALayerHostObject>(layer)
        .anonymous_animations
        .remove(&animation);
    // It may already be gone, e.g. after -removeAllAnimations.
    if removed {
        release(env, animation);
    }
}

fn transform_for_conversion(env: &mut Environment, this: id, other: id) -> CGAffineTransform {
    // The convertPoint methods can be used in two ways:
    // - If two layers are provided (one as the receiver, one as a parameter),
    //   then the layers are required to have a common ancestor, and it will be
    //   used to provide a reference for converting the point/rect.
    // - If one layer is provided, and the other layer is nil, then the layer
    //   is resolved to the co-ordinate space of the origin of the layer at the
    //   top of the hierarchy. This is effectively the same as screen space, or
    //   the co-ordinate space that windows live in.
    let need_common_ancestor = this != nil && other != nil;
    assert!(!(this == nil && other == nil));

    // This algorithm attempts to efficiently find the common ancestor of the
    // two layers by walking up each layer's superlayer chain, one at a time,
    // alternating between layers until it finds a match.
    // For the single-layer case, it of course only walks its superlayer chain.

    // Maps of layer pointers to transforms that map that layer's co-ordinate
    // space to that of the starting layer for the iteration.
    let mut this_map = HashMap::from([(this, CGAffineTransformIdentity)]);
    let mut other_map = HashMap::from([(other, CGAffineTransformIdentity)]);
    // Current iteration state.
    let mut this_superlayer = this;
    let mut this_transform = CGAffineTransformIdentity;
    let mut other_superlayer = other;
    let mut other_transform = CGAffineTransformIdentity;
    let (common_ancestor, this_transform, other_transform) = loop {
        if this_superlayer != nil {
            let this_hostobj: &CALayerHostObject = env.objc.borrow(this_superlayer);
            let next = this_hostobj.superlayer;
            let next_transform =
                this_transform.concat(this_hostobj.superlayer_to_layer_transform());
            let next_transform = if next == nil { next_transform } else {
                next_transform.concat(env.objc.borrow::<CALayerHostObject>(next).child_space())
            };
            if need_common_ancestor && next != nil {
                if let Some(&other_transform) = other_map.get(&next) {
                    break (next, next_transform, other_transform);
                }
                this_map.insert(next, next_transform);
            }
            this_superlayer = next;
            this_transform = next_transform;
        }

        if other_superlayer != nil {
            let other_hostobj: &CALayerHostObject = env.objc.borrow(other_superlayer);
            let next = other_hostobj.superlayer;
            let next_transform =
                other_transform.concat(other_hostobj.superlayer_to_layer_transform());
            let next_transform = if next == nil { next_transform } else {
                next_transform.concat(env.objc.borrow::<CALayerHostObject>(next).child_space())
            };
            if need_common_ancestor && next != nil {
                if let Some(&this_transform) = this_map.get(&next) {
                    break (next, this_transform, next_transform);
                }
                other_map.insert(next, next_transform);
            }
            other_superlayer = next;
            other_transform = next_transform;
        }

        if this_superlayer == nil && other_superlayer == nil {
            if need_common_ancestor {
                panic!("Layers {this:?} and {other:?} have no common ancestor!");
            } else {
                break (nil, this_transform, other_transform);
            }
        }
    };

    assert!((common_ancestor == nil) != need_common_ancestor);
    if need_common_ancestor {
        log_dbg!("{this:?} and {other:?}'s common ancestor: {common_ancestor:?}",);
    }
    log_dbg!("{this:?}'s transform in {common_ancestor:?}: {this_transform:?}");
    log_dbg!("{other:?}'s transform in {common_ancestor:?}: {other_transform:?}");
    let other_to_this = other_transform.concat(this_transform.invert());
    log_dbg!("Transform from {other:?} to {this:?}: {other_to_this:?}");
    other_to_this
}

fn add_default_implied_basic_animation(
    env: &mut Environment,
    layer: id,
    key_path: &'static str,
    from_value: id,
    to_value: id,
) {
    let from_value = if ca_transaction::ThreadLocalState::get_current_transaction(env)
        .is_some_and(|transaction| transaction.begins_from_current_state())
    {
        presentation_value(env, layer, key_path)
    } else {
        from_value
    };
    let key_path = get_static_str(env, key_path);
    let animation = msg_class![env; CABasicAnimation animationWithKeyPath:key_path];
    () = msg![env; animation setFromValue: from_value];
    () = msg![env; animation setToValue: to_value];
    ca_transaction::ThreadLocalState::add_animation(env, layer, animation);
}

/// UIKit's legacy `setAnimationBeginsFromCurrentState:` starts a replacement
/// animation at the value currently being displayed, rather than at the model
/// layer's previous destination. Only properties that this CALayer model can
/// already animate are converted here.
fn presentation_value(env: &mut Environment, layer: id, key_path: &str) -> id {
    let presentation = super::animation::State::sample(env, layer);
    match key_path {
        "transform" => {
            let value: CATransform3D = presentation.affine_transform.into();
            msg_class![env; NSValue valueWithCATransform3D:value]
        }
        "bounds" => {
            let value = presentation.bounds;
            msg_class![env; NSValue valueWithCGRect:value]
        }
        "position" => {
            let value = presentation.position;
            msg_class![env; NSValue valueWithCGPoint:value]
        }
        "anchorPoint" => {
            let value = presentation.anchor_point;
            msg_class![env; NSValue valueWithCGPoint:value]
        }
        "hidden" => {
            let value = presentation.hidden;
            msg_class![env; NSNumber numberWithBool:value]
        }
        "opacity" => {
            let value = presentation.opacity;
            msg_class![env; NSNumber numberWithFloat:value]
        }
        "cornerRadius" => {
            let value = presentation.corner_radius;
            msg_class![env; NSNumber numberWithFloat:value]
        }
        "backgroundColor" => presentation.background_color.map_or(nil, |color| {
            color.autoreleased_snapshot(env)
        }),
        _ => unreachable!("unsupported implicit animation key path {key_path:?}"),
    }
}

// TODO: Remove once CAActions are implemented
fn is_implicit_animation_enabled(env: &mut Environment, layer: id) -> bool {
    // CALayers have implicit animations enabled by default, but UIKit doesn't
    // unless there's an active UIView animation block, and animations haven't
    // been turned off.
    if ca_transaction::ThreadLocalState::get_current_transaction(env)
        .is_some_and(|transaction| transaction.disables_actions())
    {
        return false;
    }
    let delegate = msg![env; layer delegate];
    let uiview_class = env.objc.get_known_class("UIView", &mut env.mem);
    let delegate_is_uiview: bool = msg![env; delegate isKindOfClass:uiview_class];
    let ui_view = &env.framework_state.uikit.ui_view;
    !delegate_is_uiview || (ui_view.animation_block_count > 0 && !ui_view.animations_disabled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composition_layout_keeps_pixels_only_on_original_layer() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let layer: id = msg_class![env; CALayer new];
        let original = env.objc.borrow_mut::<CALayerHostObject>(layer);
        assert!(original.layout_snapshot().presented_pixels.is_none());
        let bytes = vec![51; 5 * 3 * 4];
        let ptr = bytes.as_ptr();
        original.presented_pixels = Some((bytes, 5, 3));
        for _ in 0..3 {
            let (copy, w, h) = original.layout_snapshot().presented_pixels.unwrap();
            assert_eq!((copy.capacity(), w, h), (0, 5, 3));
            let (pixels, _, _) = original.presented_pixels.as_ref().unwrap();
            assert_eq!(pixels.as_ptr(), ptr);
            assert_eq!(pixels.as_slice(), &[51; 60]);
        }
        release(env, layer);
    }

    #[test]
    fn phase28_plain_layer_does_not_allocate_an_empty_bitmap() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let layer: id = msg_class![env; CALayer new];
        let delegate: id = msg_class![env; NSObject new];
        env.objc.borrow_mut::<CALayerHostObject>(layer).bounds.size = CGSize { width: 20.0, height: 12.0 };
        for target in [nil, delegate] {
            () = msg![env; layer setDelegate:target];
            () = msg![env; layer setNeedsDisplay];
            () = msg![env; layer displayIfNeeded];
            assert!(env.objc.borrow::<CALayerHostObject>(layer).cg_context.is_none());
        }
        () = msg![env; layer setDelegate:nil];
        release(env, delegate);
        release(env, layer);
    }

    #[test]
    fn phase6_empty_layer_defers_until_drawable_and_preserves_backing() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let delegate: id = msg_class![env; UIView new];
        let layer: id = msg_class![env; CALayer new];
        () = msg![env; layer setDelegate:delegate];
        let resize = |env: &mut Environment, width: f32, height: f32| {
            let mut rect = CGRect::default();
            rect.size.width = width;
            rect.size.height = height;
            () = msg![env; layer setBounds:rect];
            () = msg![env; layer displayIfNeeded];
            env.objc.borrow::<CALayerHostObject>(layer).cg_context
        };
        () = msg![env; layer setNeedsDisplay];
        for (w, h) in [(320.0, 0.0),(0.0, 480.0),(0.25, 9.0),(0.0, 0.0)] {
            assert!(resize(env, w, h).is_none());
            let dirty: bool = msg![env; layer needsDisplay];
            assert!(dirty);
        }
        let backing = resize(env, 24.0, 11.0).unwrap();
        assert_eq!(CGBitmapContextGetWidth(env, backing), 24);
        assert_eq!(CGBitmapContextGetHeight(env, backing), 11);
        let dirty: bool = msg![env; layer needsDisplay];
        assert!(!dirty);
        () = msg![env; layer setNeedsDisplay];
        assert_eq!(resize(env, 24.0, 0.0),Some(backing));
        assert_eq!(CGBitmapContextGetHeight(env, backing), 11);
        let resized = resize(env, 16.0, 8.0).unwrap();
        assert_eq!(CGBitmapContextGetWidth(env, resized), 16);
        assert_eq!(CGBitmapContextGetHeight(env, resized), 8);
        () = msg![env; layer setDelegate:nil];
        release(env, layer);
        release(env, delegate);
        release(env, pool);
    }

    #[test]
    fn phase23_child_space_is_about_parent_anchor() {
        let env = &mut crate::Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let layer: id = msg_class![env; CALayer new];
        let bounds = CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: 100.0, height: 40.0 } };
        env.objc.borrow_mut::<CALayerHostObject>(layer).bounds = bounds;
        let t: CATransform3D = CGAffineTransform::make_scale(2.0, 2.0).into();
        () = msg![env; layer setSublayerTransform:t];
        let roundtrip: CATransform3D = msg![env; layer sublayerTransform];
        assert_eq!(roundtrip, t);
        let child = env.objc.borrow::<CALayerHostObject>(layer).child_space();
        assert_eq!(child.apply_to_point(CGPoint { x: 60.0, y: 24.0 }), CGPoint { x: 70.0, y: 28.0 });
        release(env, layer);
        release(env, pool);
    }

    #[test]
    fn phase30_snapshot_offsets_child_clips_and_restores_state() {
        use crate::frameworks::core_graphics::{cg_color::from_rgba, cg_image::kCGImageAlphaOnly};
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let data = env.mem.calloc(4);
        let ctx = CGBitmapContextCreate(env, data, 4, 1, 8, 4, Ptr::null(), kCGImageAlphaOnly);
        let parent: id = msg_class![env; CALayer new];
        let child: id = msg_class![env; CALayer new];
        let color = from_rgba(env, (1., 0., 0., 1.));
        () = msg![env; child setBackgroundColor:color];
        release(env, color);
        () = msg![env; parent addSublayer:child];
        let layer = env.objc.borrow_mut::<CALayerHostObject>(parent);
        layer.bounds.size = CGSize { width: 2., height: 1. };
        layer.masks_to_bounds = true;
        layer.opacity = 0.5;
        let sub = env.objc.borrow_mut::<CALayerHostObject>(child);
        sub.bounds.size = CGSize { width: 2., height: 1. };
        sub.position = CGPoint { x: 2., y: 0.5 };
        CGContextTranslateCTM(env, ctx, 1., 0.);
        let initial = CGContextGetCTM(env, ctx);
        () = msg![env; parent renderInContext:ctx];
        assert_eq!(env.mem.bytes_at(data.cast(), 4), [0, 0, 127, 0]);
        assert_eq!(CGContextGetCTM(env, ctx), initial);
        () = msg![env; child setHidden:true];
        () = msg![env; parent renderInContext:ctx];
        assert_eq!(env.mem.bytes_at(data.cast(), 4), [0, 0, 127, 0]);
        release(env, child);
        release(env, parent);
        CGContextRelease(env, ctx);
        env.mem.free(data);
        release(env, pool);
        env.mem.free(stack);
    }

    #[test]
    fn contents_scale_defaults_to_one_and_round_trips() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let layer: id = msg_class![env; CALayer new];
        let initial: CGFloat = msg![env; layer contentsScale];
        assert_eq!(initial, 1.0);
        () = msg![env; layer setContentsScale:2.0_f32];
        let updated: CGFloat = msg![env; layer contentsScale];
        assert_eq!(updated, 2.0);
        release(env, layer);
    }

    #[test]
    fn border_properties_default_and_round_trip() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let layer: id = msg_class![env; CALayer new];
        let initial_width: CGFloat = msg![env; layer borderWidth];
        let initial_color: id = msg![env; layer borderColor];
        assert_eq!(initial_width, 0.0);
        assert_eq!(initial_color, nil);

        () = msg![env; layer setBorderWidth:2.5_f32];
        () = msg![env; layer setBorderColor:nil];
        let width: CGFloat = msg![env; layer borderWidth];
        assert_eq!(width, 2.5);
        let cleared: id = msg![env; layer borderColor];
        assert_eq!(cleared, nil);
        release(env, layer);
    }

    #[test]
    fn phase33_animation_sample_does_not_consume_start_or_stop() {
        use super::super::ca_animation::{get_animation_start_time, get_animation_stopped};
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let layer: id = msg_class![env; CALayer new];
        let key = get_static_str(env, "opacity");
        let anim: id = msg_class![env; CABasicAnimation animationWithKeyPath:key];
        let from: id = msg_class![env; NSNumber numberWithFloat:0.0f32];
        () = msg![env; anim setFromValue:from];
        () = msg![env; layer addAnimation:anim forKey:key];
        let copy: id = msg![env; layer animationForKey:key];
        let _ = presentation_value(env, layer, "opacity");
        assert!(get_animation_start_time(env, copy).is_none());
        *get_animation_start_time(env, copy) = Some(-100.0);
        let _ = presentation_value(env, layer, "opacity");
        assert!(!*get_animation_stopped(env, copy));
        let mut pass = super::super::animation::State::default();
        pass.create_presentation_layer(env, layer);
        pass.update_started_and_finished_animations(env);
        let current: id = msg![env; layer animationForKey:key];
        assert_eq!(current, nil);
        release(env, layer);
        release(env, pool);
    }

    #[test]
    fn phase33_implicit_transform_presents_old_value_and_replaces_it() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let layer: id = msg_class![env; CALayer new];
        let key = get_static_str(env, "transform");
        let end = CGAffineTransform::make_scale(2.0, 3.0);
        () = msg![env; layer setAffineTransform:end];
        ca_transaction::ThreadLocalState::commit_implicit_transaction(env);
        let first: id = msg![env; layer animationForKey:key];
        assert_ne!(first, nil);
        let model: CGAffineTransform = msg![env; layer affineTransform];
        assert_eq!(model, end);
        let shown = presentation_value(env, layer, "transform");
        let t: CATransform3D = msg![env; shown CATransform3DValue];
        assert!((t.affine_part().a - 1.0).abs() < 0.01);
        () = msg![env; layer setAffineTransform:CGAffineTransformIdentity];
        ca_transaction::ThreadLocalState::commit_implicit_transaction(env);
        let second: id = msg![env; layer animationForKey:key];
        assert_ne!(second, nil);
        assert_ne!(second, first);
        () = msg![env; layer removeAllAnimations];
        () = msg_class![env; CATransaction begin];
        () = msg_class![env; CATransaction setDisableActions:true];
        () = msg![env; layer setAffineTransform:end];
        () = msg_class![env; CATransaction commit];
        let none: id = msg![env; layer animationForKey:key];
        assert_eq!(none, nil);
        release(env, layer);
        release(env, pool);
        env.mem.free(stack);
    }

    #[test]
    fn phase24_layer_kvc_geometry_and_scalar_fallback() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let layer: id = msg_class![env; CALayer new];
        let t: CATransform3D = CGAffineTransform::make_scale(1.5, 2.0).into();
        let boxed: id = msg_class![env; NSValue valueWithCATransform3D:t];
        for name in ["transform", "sublayerTransform"] {
            let key = get_static_str(env, name);
            () = msg![env; layer setValue:boxed forKey:key];
            let got: id = msg![env; layer valueForKey:key];
            let value: CATransform3D = msg![env; got CATransform3DValue];
            assert_eq!(value.affine_part(), t.affine_part());
        }
        let key = get_static_str(env, "opacity");
        let got: id = msg![env; layer valueForKey:key];
        let opacity: CGFloat = msg![env; got floatValue];
        assert_eq!(opacity, 1.0);
        release(env, layer);
        release(env, pool);
        env.mem.free(stack);
    }

    #[test]
    fn phase24_layer_transform_paths_roundtrip() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let layer: id = msg_class![env; CALayer new];
        let initial = CGAffineTransform::make_translation(8.0, -5.0);
        () = msg![env; layer setAffineTransform:initial];
        for (name, v) in [("transform.rotation", 0.25f32), ("transform.scale", 2.0),
                          ("transform.scale.y", 3.0)] {
            let key = get_static_str(env, name);
            let value: id = msg_class![env; NSNumber numberWithFloat:v];
            () = msg![env; layer setValue:value forKeyPath:key];
        }
        for (name, want) in [("transform.rotation.z", 0.25f32), ("transform.scale", 2.0),
                             ("transform.scale.x", 2.0), ("transform.scale.y", 3.0), ("opacity", 1.0)] {
            let key = get_static_str(env, name);
            let number: id = msg![env; layer valueForKeyPath:key];
            let got: CGFloat = msg![env; number floatValue];
            assert!((got - want).abs() < 1e-5, "{name}: {got}");
        }
        let t: CGAffineTransform = msg![env; layer affineTransform];
        assert_eq!((t.tx, t.ty), (8.0, -5.0));
        release(env, layer);
        release(env, pool);
        env.mem.free(stack);
    }

    #[test]
    fn phase24_layer_filter_independence() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let layer: id = msg_class![env; CALayer new];
        let linear = get_static_str(env, kCAFilterLinear);
        let nearest = get_static_str(env, kCAFilterNearest);
        let initial: id = msg![env; layer magnificationFilter];
        assert_eq!(initial, linear);
        () = msg![env; layer setMagnificationFilter:nearest];
        let mag: id = msg![env; layer magnificationFilter];
        let min: id = msg![env; layer minificationFilter];
        assert_eq!((mag, min), (nearest, linear));
        () = msg![env; layer setMinificationFilter:nearest];
        () = msg![env; layer setMagnificationFilter:linear];
        let min: id = msg![env; layer minificationFilter];
        assert_eq!(min, nearest);
        release(env, layer);
    }

    #[test]
    fn dev_245_contents_gravity_defaults_and_round_trips() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let layer: id = msg_class![env; CALayer new];
        let resize = ns_string::get_static_str(env, "resize");
        let bottom_right = ns_string::get_static_str(env, "bottomRight");
        let initial: id = msg![env; layer contentsGravity];
        assert_eq!(initial, resize);
        () = msg![env; layer setContentsGravity:bottom_right];
        let updated: id = msg![env; layer contentsGravity];
        assert_eq!(updated, bottom_right);
        release(env, layer);
    }

    #[test]
    fn dev_246_rect_invalidation_marks_the_layer_for_display() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;
        let layer: id = msg_class![env; CALayer new];
        let dirty = CGRect {
            origin: CGPoint { x: 3.0, y: 4.0 },
            size: CGSize {
                width: 5.0,
                height: 6.0,
            },
        };
        () = msg![env; layer setNeedsDisplayInRect:dirty];
        let needs_display: bool = msg![env; layer needsDisplay];
        assert!(needs_display);
        release(env, layer);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }
}
