/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `UIScrollView`.

pub mod ui_table_view;
pub mod ui_text_view;
use crate::frameworks::core_graphics::{CGFloat, CGPoint, CGRect, CGSize};
use crate::frameworks::foundation::NSInteger;
use crate::frameworks::uikit::ui_geometry::UIEdgeInsets;
use crate::objc::{
    id, impl_HostObject_with_superclass, msg, msg_class, msg_send, msg_super, nil, objc_classes, todo_objc_setter,
    ClassExports, NSZonePtr, SEL,
};
use crate::Environment;

type UIScrollViewIndicatorStyle = NSInteger;

use crate::dyld::{ConstantExports, HostConstant};

const NORMAL: CGFloat = 0.998;
const FAST: CGFloat = 0.99;
pub const CONSTANTS: ConstantExports = &[
    (
        "_UIScrollViewDecelerationRateNormal",
        HostConstant::Custom(|env| env.mem.alloc_and_write(NORMAL).cast().cast_const()),
    ),
    (
        "_UIScrollViewDecelerationRateFast",
        HostConstant::Custom(|env| env.mem.alloc_and_write(FAST).cast().cast_const()),
    ),
];

pub struct UIScrollViewHostObject {
    superclass: super::UIViewHostObject,
    /// UIScrollViewDelegate, weak reference
    delegate: id,
    delays_content_touches: bool,
    can_cancel_content_touches: bool,
    bounces: bool,
    // Configuration is observable even though inertial scrolling isn't simulated yet.
    deceleration_rate: CGFloat,
    always_vertical: bool,
    always_horizontal: bool,
    elastic_drag: bool,
    scroll_enabled: bool,
    dragging: bool,
    zoom: CGFloat,
    minimum_zoom: CGFloat,
    maximum_zoom: CGFloat,
    bounces_zoom: bool,
    zooming: bool,
    show_indicators: [bool; 2],
    indicator_style: UIScrollViewIndicatorStyle,
    flashing_layers: Vec<id>,
    content_offset: CGPoint,
    content_size: CGSize,
}
impl_HostObject_with_superclass!(UIScrollViewHostObject);
impl Default for UIScrollViewHostObject {
    fn default() -> Self {
        UIScrollViewHostObject {
            superclass: Default::default(),
            delegate: nil,
            delays_content_touches: true,
            can_cancel_content_touches: true,
            bounces: true,
            deceleration_rate: NORMAL,
            always_vertical: false,
            always_horizontal: false,
            elastic_drag: false,
            scroll_enabled: true,
            dragging: false,
            zoom: 1.0,
            minimum_zoom: 1.0,
            maximum_zoom: 1.0,
            bounces_zoom: true,
            zooming: false,
            show_indicators: [true; 2],
            indicator_style: 0,
            flashing_layers: Vec::new(),
            content_offset: CGPoint { x: 0.0, y: 0.0 },
            content_size: CGSize {
                width: 0.0,
                height: 0.0,
            },
        }
    }
}

fn hide_indicators(env: &mut Environment, scroll: id) {
    let layers = std::mem::take(&mut env.objc.borrow_mut::<UIScrollViewHostObject>(scroll).flashing_layers);
    for layer in layers {
        () = msg![env; layer removeFromSuperlayer];
        crate::objc::release(env, layer);
    }
}

fn flash_rect(bounds: CGRect, content: CGSize, vertical: bool) -> Option<CGRect> {
    let CGSize {width: w, height: h} = bounds.size;
    let CGPoint {x, y} = bounds.origin;
    let (span, total, offset) = if vertical { (h, content.height, y) } else { (w, content.width, x) };
    if !(w > 8.0 && h > 8.0 && total > span) || ![w,h,x,y,total].iter().all(|v| v.is_finite()) {
        return None;
    }
    let track = span - 8.0;
    let length = (track * (span / total)).max(12.0).min(track);
    let start = 4.0 + (track - length) * (offset / (total - span)).clamp(0.0, 1.0);
    let (dx, dy, width, height) = if vertical {
        (w - 5.0, start, 3.0, length)
    } else {
        (start, h - 5.0, length, 3.0)
    };
    Some(CGRect { origin: CGPoint { x: x + dx, y: y + dy }, size: CGSize { width, height } })
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation UIScrollView: UIView

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::<UIScrollViewHostObject>::default();
    let obj = env.objc.alloc_object(this, host_object, &mut env.mem);
    if env.options.objc_cxx_members {
        crate::objc::construct_object_members(env, obj, this)
    } else {
        obj
    }
}

- (())dealloc {
    hide_indicators(env, this);
    msg_super![env; this dealloc]
}


- (id)delegate {
    env.objc.borrow::<UIScrollViewHostObject>(this).delegate
}
- (())setDelegate:(id)delegate {
    env.objc.borrow_mut::<UIScrollViewHostObject>(this).delegate = delegate;
}

- (bool)delaysContentTouches {
    env.objc.borrow::<UIScrollViewHostObject>(this).delays_content_touches
}
- (())setDelaysContentTouches:(bool)delays_content_touches {
    env.objc.borrow_mut::<UIScrollViewHostObject>(this).delays_content_touches = delays_content_touches;
}

- (bool)canCancelContentTouches {
    env.objc.borrow::<UIScrollViewHostObject>(this).can_cancel_content_touches
}
- (())setCanCancelContentTouches:(bool)can_cancel_content_touches {
    env.objc.borrow_mut::<UIScrollViewHostObject>(this).can_cancel_content_touches = can_cancel_content_touches;
}

- (CGFloat)decelerationRate {
    env.objc.borrow::<UIScrollViewHostObject>(this).deceleration_rate
}
- (())setDecelerationRate:(CGFloat)value {
    env.objc.borrow_mut::<UIScrollViewHostObject>(this).deceleration_rate = value;
}

- (bool)bounces {
    env.objc.borrow::<UIScrollViewHostObject>(this).bounces
}
- (())setBounces:(bool)bounces {
    env.objc.borrow_mut::<UIScrollViewHostObject>(this).bounces = bounces;
}

- (bool)alwaysBounceVertical {
    env.objc.borrow::<UIScrollViewHostObject>(this).always_vertical
}
- (())setAlwaysBounceVertical:(bool)value {
    env.objc.borrow_mut::<UIScrollViewHostObject>(this).always_vertical = value;
}
- (bool)alwaysBounceHorizontal {
    env.objc.borrow::<UIScrollViewHostObject>(this).always_horizontal
}
- (())setAlwaysBounceHorizontal:(bool)value {
    env.objc.borrow_mut::<UIScrollViewHostObject>(this).always_horizontal = value;
}

- (bool)isScrollEnabled {
    env.objc.borrow::<UIScrollViewHostObject>(this).scroll_enabled
}
- (bool)bouncesZoom {
    env.objc.borrow::<UIScrollViewHostObject>(this).bounces_zoom
}
- (())setBouncesZoom:(bool)value {
    env.objc.borrow_mut::<UIScrollViewHostObject>(this).bounces_zoom = value;
}
- (bool)isZooming {
    env.objc.borrow::<UIScrollViewHostObject>(this).zooming
}
- (CGFloat)minimumZoomScale {
    env.objc.borrow::<UIScrollViewHostObject>(this).minimum_zoom
}
- (CGFloat)maximumZoomScale {
    env.objc.borrow::<UIScrollViewHostObject>(this).maximum_zoom
}
- (CGFloat)zoomScale {
    env.objc.borrow::<UIScrollViewHostObject>(this).zoom
}
- (())setMinimumZoomScale:(CGFloat)scale {
    if scale.is_finite() && scale > 0.0 {
        let obj = env.objc.borrow_mut::<UIScrollViewHostObject>(this);
        obj.minimum_zoom = scale;
        obj.maximum_zoom = obj.maximum_zoom.max(scale);
        if obj.zoom < scale { zoom(env, this, scale, None, false); }
    }
}
- (())setMaximumZoomScale:(CGFloat)scale {
    if scale.is_finite() && scale > 0.0 {
        let obj = env.objc.borrow_mut::<UIScrollViewHostObject>(this);
        obj.maximum_zoom = scale;
        obj.minimum_zoom = obj.minimum_zoom.min(scale);
        if obj.zoom > scale { zoom(env, this, scale, None, false); }
    }
}
- (())setZoomScale:(CGFloat)scale {
    zoom(env, this, scale, None, false);
}
- (())setZoomScale:(CGFloat)scale animated:(bool)animated {
    zoom(env, this, scale, None, animated);
}
- (())zoomToRect:(CGRect)rect animated:(bool)animated {
    if rect.size.width > 0.0 && rect.size.height > 0.0 {
        let bounds: CGRect = msg![env; this bounds];
        let scale = (bounds.size.width / rect.size.width).min(bounds.size.height / rect.size.height);
        let center = CGPoint {
            x: rect.origin.x + rect.size.width * 0.5,
            y: rect.origin.y + rect.size.height * 0.5,
        };
        zoom(env, this, scale, Some(center), animated);
    }
}

- (bool)scrollEnabled {
    env.objc.borrow::<UIScrollViewHostObject>(this).scroll_enabled
}
- (())setScrollEnabled:(bool)scroll_enabled {
    env.objc.borrow_mut::<UIScrollViewHostObject>(this).scroll_enabled = scroll_enabled;
}

- (bool)isDragging {
    env.objc.borrow::<UIScrollViewHostObject>(this).dragging
}

- (())setDirectionalLockEnabled:(bool)enabled {
    todo_objc_setter!(this, enabled);
}

- (())setPagingEnabled:(bool)enabled {
    todo_objc_setter!(this, enabled);
}

- (bool)showsHorizontalScrollIndicator {
    env.objc.borrow::<UIScrollViewHostObject>(this).show_indicators[0]
}
- (bool)showsVerticalScrollIndicator {
    env.objc.borrow::<UIScrollViewHostObject>(this).show_indicators[1]
}
- (())setShowsHorizontalScrollIndicator:(bool)value {
    env.objc.borrow_mut::<UIScrollViewHostObject>(this).show_indicators[0] = value;
    if !value { hide_indicators(env, this); }
}
- (())setShowsVerticalScrollIndicator:(bool)value {
    env.objc.borrow_mut::<UIScrollViewHostObject>(this).show_indicators[1] = value;
    if !value { hide_indicators(env, this); }
}

// Use layers. Indicators must not become guest subviews or capture touches.
// Repeated flashes renew a single pending removal on the main run loop.
- (())flashScrollIndicators {
    use crate::frameworks::foundation::ns_run_loop;
    use crate::frameworks::core_graphics::cg_color::CGColorRef;
    let selector = env.objc.lookup_selector("_touchHLEEndIndicatorFlash:").unwrap();
    let run_loop: id = msg_class![env; NSRunLoop mainRunLoop];
    ns_run_loop::cancel_perform_requests(env, run_loop, this, selector, nil);
    hide_indicators(env, this);
    let bounds: CGRect = msg![env; this bounds];
    let content: CGSize = msg![env; this contentSize];
    let obj = env.objc.borrow::<UIScrollViewHostObject>(this);
    let visible = obj.show_indicators;
    let white: CGFloat = if obj.indicator_style == 2 { 1.0 } else { 0.0 };
    for (axis, show) in visible.into_iter().enumerate() {
        if !show { continue; }
        let Some(frame) = flash_rect(bounds, content, axis == 1) else { continue; };
        let color: id = msg_class![env; UIColor colorWithWhite:white alpha:0.55f32];
        let cg: CGColorRef = msg![env; color CGColor];
        let parent: id = msg![env; this layer];
        let layer: id = msg_class![env; CALayer new];
        () = msg![env; layer setFrame:frame];
        () = msg![env; layer setBackgroundColor:cg];
        () = msg![env; parent addSublayer:layer];
        env.objc.borrow_mut::<UIScrollViewHostObject>(this).flashing_layers.push(layer);
    }
    if !env.objc.borrow::<UIScrollViewHostObject>(this).flashing_layers.is_empty() {
        ns_run_loop::add_perform_request(env, run_loop, this, selector, nil, Some(0.65), false);
    }
}
- (())_touchHLEEndIndicatorFlash:(id)_arg {
    hide_indicators(env, this);
}

- (())setContentInset:(UIEdgeInsets)insets {
    todo_objc_setter!(this, insets);
}

- (())setScrollsToTop:(bool)value {
    todo_objc_setter!(this, value);
}

- (CGPoint)contentOffset {
    env.objc.borrow::<UIScrollViewHostObject>(this).content_offset
}
- (())setContentOffset:(CGPoint)offset {
    hide_indicators(env, this);
    env.objc.borrow_mut::<UIScrollViewHostObject>(this).content_offset = offset;
    // Bounds origin should be equals to the content offset
    let mut bounds: CGRect = msg![env; this bounds];
    bounds.origin = offset;
    () = msg![env; this setBounds:bounds];
    () = msg![env; this setNeedsDisplay];
}

// UIKit's animated variant has the same final-state contract as the plain
// setter. touchHLE does not synthesize intermediate animation frames yet, so
// complete the transition synchronously while still delivering the delegate
// notifications that historical clients use to advance their UI state.
- (())setContentOffset:(CGPoint)offset animated:(bool)animated {
    let old_offset: CGPoint = msg![env; this contentOffset];
    env.diagnostic_campaign_event(
        "scroll-view",
        "setContentOffset:animated: view,old-x,old-y,new-x,new-y,animated",
        [
            this.to_bits(), old_offset.x.to_bits(), old_offset.y.to_bits(),
            offset.x.to_bits(), offset.y.to_bits(), u32::from(animated), 0, 0,
        ],
    );
    () = msg![env; this setContentOffset:offset];
    if old_offset != offset {
        tell_delegate(env, this, "scrollViewDidScroll:");
        if animated {
            tell_delegate(env, this, "scrollViewDidEndScrollingAnimation:");
        }
    }
}

// Scrolls as little as needed to show the rect. TODO: animate, rather than
// jumping straight there.
- (())scrollRectToVisible:(CGRect)rect animated:(bool)animated {
    let bounds: CGRect = msg![env; this bounds];
    let content_size: CGSize = msg![env; this contentSize];
    let offset: CGPoint = msg![env; this contentOffset];
    let scroll = |offset: CGFloat, start: CGFloat, length: CGFloat, view: CGFloat,
                  content: CGFloat| {
        let offset = if start < offset {
            start
        } else if start + length > offset + view {
            (start + length - view).min(start)
        } else {
            offset
        };
        offset.min(content - view).max(0.0)
    };
    let new_offset = CGPoint {
        x: scroll(offset.x, rect.origin.x, rect.size.width, bounds.size.width,
                  content_size.width),
        y: scroll(offset.y, rect.origin.y, rect.size.height, bounds.size.height,
                  content_size.height),
    };
    if new_offset == offset {
        return;
    }
    () = msg![env; this setContentOffset:new_offset];
    tell_delegate(env, this, "scrollViewDidScroll:");
    if animated {
        tell_delegate(env, this, "scrollViewDidEndScrollingAnimation:");
    }
}

- (CGSize)contentSize {
    env.objc.borrow::<UIScrollViewHostObject>(this).content_size
}
- (())setContentSize:(CGSize)size {
    hide_indicators(env, this);
    env.objc.borrow_mut::<UIScrollViewHostObject>(this).content_size = size;
}

- (())setIndicatorStyle:(UIScrollViewIndicatorStyle)style {
    env.objc.borrow_mut::<UIScrollViewHostObject>(this).indicator_style = style;
}
- (UIScrollViewIndicatorStyle)indicatorStyle {
    env.objc.borrow::<UIScrollViewHostObject>(this).indicator_style
}

- (())touchesMoved:(id)touches // NSSet* of UITouch*
         withEvent:(id)_event { // UIEvent*
    let scroll_enabled: bool = msg![env; this scrollEnabled];
    if !scroll_enabled {
        return;
    }
    env.objc.borrow_mut::<UIScrollViewHostObject>(this).dragging = true;

    let touch_arr: id = msg![env; touches allObjects];
    // Assume single finger touches for now
    let touch: id = msg![env; touch_arr objectAtIndex:0u32];
    let bounds: CGRect = msg![env; this bounds];

    let prev_location: CGPoint = msg![env; touch previousLocationInView:this];
    let prev_x = prev_location.x;
    let prev_y = prev_location.y;

    let new_location: CGPoint = msg![env; touch locationInView:this];
    let y = new_location.y;
    let x = new_location.x;

    let delta_y = y - prev_y;
    let delta_x = x - prev_x;

    let offset: CGPoint = msg![env; this contentOffset];
    let content_size: CGSize = msg![env; this contentSize];

    let obj = env.objc.borrow_mut::<UIScrollViewHostObject>(this);
    let new_content_offset = obj.drag_offset(
        offset, CGPoint { x: delta_x, y: delta_y }, content_size, bounds.size,
    );

    // Trigger rerender only if required.
    log_dbg!("content offset: old {:?}, new {:?}", offset, new_content_offset);
    if new_content_offset != offset {
        () = msg![env; this setContentOffset:new_content_offset];

        let delegate: id = msg![env; this delegate];
        let sel: SEL = env
            .objc
            .register_host_selector("scrollViewDidScroll:".to_string(), &mut env.mem);
        let responds: bool = msg![env; delegate respondsToSelector:sel];
        if responds {
            () = msg![env; delegate scrollViewDidScroll:this];
        }
    }
}

- (())touchesEnded:(id)_touches withEvent:(id)_event {
    finish_drag(env, this);
}

- (())touchesCancelled:(id)_touches withEvent:(id)_event {
    finish_drag(env, this);
}

@end

};

impl UIScrollViewHostObject {
    fn drag_offset(&mut self, old: CGPoint, delta: CGPoint, content: CGSize, view: CGSize) -> CGPoint {
        // Approximate resistance for an explicitly enabled, non-scrolling axis.
        // Keep the existing hard edges on longer documents.
        let axis = |pos: CGFloat, step: CGFloat, extent: CGFloat, size: CGFloat, always: bool| {
            if self.bounces && always && extent <= size && size > 0.0 {
                (pos - step * 0.5).clamp(-size * 0.5, size * 0.5)
            } else {
                (pos - step).min(extent - size).max(0.0)
            }
        };
        let x = axis(old.x, delta.x, content.width, view.width, self.always_horizontal);
        let y = axis(old.y, delta.y, content.height, view.height, self.always_vertical);
        self.elastic_drag = (content.width <= view.width && x != 0.0)
            || (content.height <= view.height && y != 0.0);
        CGPoint { x, y }
    }
}

fn finish_drag(env: &mut Environment, this: id) {
    let obj = env.objc.borrow_mut::<UIScrollViewHostObject>(this);
    obj.dragging = false;
    if !std::mem::take(&mut obj.elastic_drag) {
        return;
    }
    let old: CGPoint = msg![env; this contentOffset];
    let content: CGSize = msg![env; this contentSize];
    let bounds: CGRect = msg![env; this bounds];
    let offset = CGPoint {
        x: old.x.min(content.width - bounds.size.width).max(0.0),
        y: old.y.min(content.height - bounds.size.height).max(0.0),
    };
    // Like setContentOffset:animated:, settle synchronously.
    if offset != old {
        () = msg![env; this setContentOffset:offset];
        tell_delegate(env, this, "scrollViewDidScroll:");
    }
}

#[test]
fn phase26c_scroll_rates_are_guest_floats_and_independent() {
    use crate::objc::{msg_class, release};
    let env = &mut Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    for (name, value) in CONSTANTS {
        let HostConstant::Custom(make) = value else { panic!() };
        let addr = make(env);
        let float: f32 = env.mem.read(addr.cast());
        assert_eq!(float, match *name {
            "_UIScrollViewDecelerationRateNormal" => 0.998,
            "_UIScrollViewDecelerationRateFast" => 0.99,
            _ => panic!(),
        });
    }
    let a: id = msg_class![env; UIScrollView new];
    let b: id = msg_class![env; UIScrollView new];
    for rate in [FAST, 0.994, NORMAL] {
        () = msg![env; a setDecelerationRate:rate];
        let result: f32 = msg![env; a decelerationRate];
        let other: f32 = msg![env; b decelerationRate];
        assert_eq!(result, rate);
        assert_eq!(other, NORMAL);
    }
    release(env, a);
    release(env, b);
    () = msg![env; pool drain];
}

#[test]
fn phase26b_short_axis_bounce_and_settle() {
    use crate::objc::{msg_class, release};
    let env = &mut Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let zero = CGPoint { x: 0.0, y: 0.0 };
    let size = CGSize { width: 100.0, height: 80.0 };
    let frame = CGRect { origin: zero, size };
    let scroll: id = msg_class![env; UIScrollView alloc];
    let scroll: id = msg![env; scroll initWithFrame:frame];
    let h: bool = msg![env; scroll alwaysBounceHorizontal];
    let v: bool = msg![env; scroll alwaysBounceVertical];
    assert!(!h && !v);
    for vertical in [true, false] {
        let horizontal = !vertical;
        () = msg![env; scroll setAlwaysBounceVertical:vertical];
        () = msg![env; scroll setAlwaysBounceHorizontal:horizontal];
        let v: bool = msg![env; scroll alwaysBounceVertical];
        let h: bool = msg![env; scroll alwaysBounceHorizontal];
        assert_eq!((v, h), (vertical, horizontal));
        for enabled in [false, true] {
            () = msg![env; scroll setBounces:enabled];
            let obj = env.objc.borrow_mut::<UIScrollViewHostObject>(scroll);
            let delta = CGPoint { x: 10.0, y: -12.0 };
            let point = obj.drag_offset(zero, delta, size, size);
            assert_eq!(point.x < 0.0, enabled && horizontal);
            assert_eq!(point.y > 0.0, enabled && vertical);
            () = msg![env; scroll setContentOffset:point];
            if vertical {
                () = msg![env; scroll touchesEnded:nil withEvent:nil];
            } else {
                () = msg![env; scroll touchesCancelled:nil withEvent:nil];
            }
            let final_offset: CGPoint = msg![env; scroll contentOffset];
            assert_eq!(final_offset, zero);
        }
    }
    release(env, scroll);
    release(env, pool);
    env.mem.free(stack);
}

/// Sends `selector` (taking the scroll view) to the delegate, if it has it.
fn tell_delegate(env: &mut Environment, this: id, selector: &str) {
    let delegate: id = msg![env; this delegate];
    let sel = env
        .objc
        .register_host_selector(selector.to_string(), &mut env.mem);
    let responds: bool = msg![env; delegate respondsToSelector:sel];
    if responds {
        () = msg_send(env, (delegate, sel, this));
    }
}

fn responds(env: &mut Environment, delegate: id, name: &str) -> bool {
    if delegate == nil { return false; }
    let sel = env.objc.register_host_selector(name.to_string(), &mut env.mem);
    msg![env; delegate respondsToSelector:sel]
}

// Programmatic zoom uses the same synchronous completion model as animated scrolling.
fn zoom(env: &mut Environment, this: id, scale: CGFloat, center: Option<CGPoint>, animated: bool) {
    use crate::objc::{release, retain};
    let obj = env.objc.borrow::<UIScrollViewHostObject>(this);
    if obj.zooming || !scale.is_finite() || scale <= 0.0 { return; }
    let scale = scale.clamp(obj.minimum_zoom, obj.maximum_zoom);
    let old = obj.zoom;
    let delegate = obj.delegate;
    if scale == old && center.is_none() { return; }
    if !responds(env, delegate, "viewForZoomingInScrollView:") { return; }
    retain(env, delegate);
    env.objc.borrow_mut::<UIScrollViewHostObject>(this).zooming = true;
    let view: id = msg![env; delegate viewForZoomingInScrollView:this];
    if view != nil && view != this {
        retain(env, view);
        if animated && responds(env, delegate, "scrollViewWillBeginZooming:withView:") {
            () = msg![env; delegate scrollViewWillBeginZooming:this withView:view];
        }
        apply_zoom(env, this, view, old, scale, center);
        env.objc.borrow_mut::<UIScrollViewHostObject>(this).zooming = false;
        if animated && responds(env, delegate, "scrollViewDidEndZooming:withView:atScale:") {
            () = msg![env; delegate scrollViewDidEndZooming:this withView:view atScale:scale];
        }
        release(env, view);
    } else {
        env.objc.borrow_mut::<UIScrollViewHostObject>(this).zooming = false;
    }
    release(env, delegate);
}

fn apply_zoom(env: &mut Environment, this: id, view: id, old: CGFloat, scale: CGFloat, center: Option<CGPoint>) {
    use crate::frameworks::core_graphics::cg_affine_transform::CGAffineTransform;
    let viewport: CGRect = msg![env; this bounds];
    let child: CGRect = msg![env; view bounds];
    let half = CGPoint { x: viewport.size.width * 0.5, y: viewport.size.height * 0.5 };
    let center = center.unwrap_or(CGPoint {
        x: (viewport.origin.x + half.x) / old,
        y: (viewport.origin.y + half.y) / old,
    });
    let size = CGSize { width: child.size.width * scale, height: child.size.height * scale };
    let offset = CGPoint {
        x: (center.x * scale - half.x).max(0.0).min((size.width - viewport.size.width).max(0.0)),
        y: (center.y * scale - half.y).max(0.0).min((size.height - viewport.size.height).max(0.0)),
    };
    let position = CGPoint { x: size.width * 0.5, y: size.height * 0.5 };
    env.objc.borrow_mut::<UIScrollViewHostObject>(this).zoom = scale;
    let transform = CGAffineTransform::make_scale(scale, scale);
    () = msg![env; view setTransform:transform];
    () = msg![env; view setCenter:position];
    () = msg![env; this setContentSize:size];
    () = msg![env; this setContentOffset:offset];
    if scale != old { tell_delegate(env, this, "scrollViewDidZoom:"); }
    if offset != viewport.origin { tell_delegate(env, this, "scrollViewDidScroll:"); }
}

#[test]
fn phase24_zoom_positions_content_and_clamps_edges() {
    use crate::objc::{msg_class, release};
    let env = &mut Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let frame = CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: 100.0, height: 80.0 } };
    let scroll: id = msg_class![env; UIScrollView alloc];
    let scroll: id = msg![env; scroll initWithFrame:frame];
    let child: id = msg_class![env; UIView alloc];
    let child: id = msg![env; child initWithFrame:frame];
    () = msg![env; scroll addSubview:child];
    apply_zoom(env, scroll, child, 1.0, 2.0, None);
    let offset: CGPoint = msg![env; scroll contentOffset];
    assert_eq!(offset, CGPoint { x: 50.0, y: 40.0 });
    let size: CGSize = msg![env; scroll contentSize];
    assert_eq!(size, CGSize { width: 200.0, height: 160.0 });
    apply_zoom(env, scroll, child, 2.0, 2.0, Some(CGPoint { x: 999.0, y: -10.0 }));
    let offset: CGPoint = msg![env; scroll contentOffset];
    assert_eq!(offset, CGPoint { x: 100.0, y: 0.0 });
    release(env, child);
    release(env, scroll);
    release(env, pool);
    env.mem.free(stack);
}

#[test]
fn phase28_clips_to_bounds_drives_layer_and_scroll_defaults() {
    use crate::objc::{msg_class, release};
    let env = &mut Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let plain: id = msg_class![env; UIView new];
    let scroll: id = msg_class![env; UIScrollView new];
    for (view, initial) in [(plain, false), (scroll, true)] {
        let layer: id = msg![env; view layer];
        let masked: bool = msg![env; layer masksToBounds];
        assert_eq!(masked, initial);
        for expected in [initial, !initial, initial] {
            () = msg![env; view setClipsToBounds:expected];
            let clipped: bool = msg![env; view clipsToBounds];
            let masked: bool = msg![env; layer masksToBounds];
            assert_eq!((clipped, masked), (expected, expected));
        }
        let changed = !initial;
        () = msg![env; layer setMasksToBounds:changed];
        let clipped: bool = msg![env; view clipsToBounds];
        assert_eq!(clipped, changed);
        release(env, view);
    }
    () = msg![env; pool drain];
    env.mem.free(stack);
}

#[test]
fn phase28_flash_has_one_expiration_no_touch_view_and_no_content_movement() {
    use crate::frameworks::foundation::ns_run_loop;
    use crate::objc::release;
    let env = &mut Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let frame = CGRect { origin: CGPoint { x: 0.0, y: 0.0 }, size: CGSize { width: 100.0, height: 80.0 } };
    let scroll: id = msg_class![env; UIScrollView alloc];
    let scroll: id = msg![env; scroll initWithFrame:frame];
    let run_loop: id = msg_class![env; NSRunLoop mainRunLoop];
    let selector = env.objc.lookup_selector("_touchHLEEndIndicatorFlash:").unwrap();
    () = msg![env; scroll flashScrollIndicators];
    assert_eq!(ns_run_loop::pending_perform_request_count(env, run_loop, scroll, selector), 0);
    let content = CGSize {width: 200.0, height: 160.0};
    let offset = CGPoint {x: 0.0, y: 80.0};
    () = msg![env; scroll setContentSize:content];
    () = msg![env; scroll setContentOffset:offset];
    () = msg![env; scroll setShowsHorizontalScrollIndicator:false];
    for _ in 0..3 {
        () = msg![env; scroll flashScrollIndicators];
        assert_eq!(ns_run_loop::pending_perform_request_count(env, run_loop, scroll, selector), 1);
        let obj = env.objc.borrow::<UIScrollViewHostObject>(scroll);
        assert_eq!(obj.flashing_layers.len(), 1);
        assert_eq!(obj.content_offset, offset);
        let indicator = obj.flashing_layers[0];
        let rect: CGRect = msg![env; indicator frame];
        assert_eq!({rect.origin}, CGPoint {x: 95.0, y: 120.0});
        let views: id = msg![env; scroll subviews];
        let count: u32 = msg![env; views count];
        assert_eq!(count, 0);
    }
    ns_run_loop::cancel_perform_requests(env, run_loop, scroll, selector, nil);
    () = msg![env; scroll _touchHLEEndIndicatorFlash:nil];
    assert!(env.objc.borrow::<UIScrollViewHostObject>(scroll).flashing_layers.is_empty());
    release(env, scroll);
    release(env, pool);
    env.mem.free(stack);
}
