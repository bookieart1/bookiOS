/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `UIButton`.

use super::{UIControlState, UIControlStateNormal};
use crate::frameworks::core_graphics::{CGFloat, CGPoint, CGRect, CGSize};
use crate::frameworks::foundation::ns_string::{from_rust_string, get_static_str, to_rust_string};
use crate::frameworks::foundation::{NSInteger, NSUInteger};
use crate::frameworks::uikit::ui_font::UITextAlignmentCenter;
use crate::frameworks::uikit::ui_geometry::UIEdgeInsets;
use crate::objc::{
    autorelease, id, impl_HostObject_with_superclass, msg, msg_class, msg_super, nil, objc_classes,
    release, retain, todo_objc_setter, ClassExports, HostObject, NSZonePtr,
};
use crate::Environment;
use std::collections::HashMap;

fn inset_title(mut bounds: CGRect, edges: UIEdgeInsets) -> CGRect {
    bounds.origin.x += edges.left;
    bounds.origin.y += edges.top;
    bounds.size.width = (bounds.size.width - edges.left - edges.right).max(0.0);
    bounds.size.height = (bounds.size.height - edges.top - edges.bottom).max(0.0);
    bounds
}

#[test]
fn phase28_inset_button_title_moves_without_resizing_button() {
    let bounds = CGRect { origin: CGPoint { x: 1.0, y: 2.0 }, size: CGSize { width: 60.0, height: 64.0 } };
    let title = inset_title(bounds, UIEdgeInsets { top: 46.0, left: 2.0, bottom: 0.0, right: 0.0 });
    assert_eq!((title.origin.x, title.origin.y), (3.0, 48.0));
    assert_eq!((title.size.width, title.size.height), (58.0, 18.0));
    assert_eq!((bounds.size.width, bounds.size.height), (60.0, 64.0));
}

type UIButtonType = NSInteger;
pub const UIButtonTypeCustom: UIButtonType = 0;
pub const UIButtonTypeRoundedRect: UIButtonType = 1;
#[allow(dead_code)]
const UIButtonTypeDetailDisclosure: UIButtonType = 2;
#[allow(dead_code)]
const UIButtonTypeInfoLight: UIButtonType = 3;
#[allow(dead_code)]
const UIButtonTypeInfoDark: UIButtonType = 4;
#[allow(dead_code)]
const UIButtonTypeContactAdd: UIButtonType = 5;

// Host object for an intermediate object
// used for decoding of UIButton from a NIB
#[derive(Default)]
struct UIButtonContentHostObject {
    /// `NSString*`
    title: id,
    /// `UIColor*`
    title_color: id,
    /// `UIImage*`
    image: id,
    /// `UIImage*`
    background_image: id,
}
impl HostObject for UIButtonContentHostObject {}

pub struct UIButtonHostObject {
    superclass: super::UIControlHostObject,
    type_: UIButtonType,
    content_edge_insets: UIEdgeInsets,
    title_edge_insets: UIEdgeInsets,
    /// `UILabel*`
    title_label: id,
    /// `UIImageView*`
    image_view: id,
    /// `UIImageView*`
    background_image_view: id,
    /// Values are `UIString*`
    titles_for_states: HashMap<UIControlState, id>,
    /// Values are `UIColor*`
    title_colors_for_states: HashMap<UIControlState, id>,
    /// Values are `UIColor*`
    title_shadow_colors_for_states: HashMap<UIControlState, id>,
    title_shadow_offset: CGSize,
    reverses_title_shadow: bool,
    /// Values are `UIImage*`
    images_for_states: HashMap<UIControlState, id>,
    /// Values are `UIImage*`
    background_images_for_states: HashMap<UIControlState, id>,
}
impl_HostObject_with_superclass!(UIButtonHostObject);
impl Default for UIButtonHostObject {
    fn default() -> Self {
        UIButtonHostObject {
            superclass: Default::default(),
            type_: UIButtonTypeCustom,
            content_edge_insets: UIEdgeInsets::default(),
            title_edge_insets: UIEdgeInsets::default(),
            title_label: nil,
            image_view: nil,
            background_image_view: nil,
            titles_for_states: HashMap::new(),
            title_colors_for_states: HashMap::new(),
            title_shadow_colors_for_states: HashMap::new(),
            title_shadow_offset: CGSize::default(),
            reverses_title_shadow: false,
            images_for_states: HashMap::new(),
            background_images_for_states: HashMap::new(),
        }
    }
}

// Foreground button art is distinct from the stretchable background.
// Preserve the full control bounds for hit testing. This handles image-only
// controls and leaves combined title/image layout to the legacy path.
fn foreground_rect(bounds: CGRect, size: CGSize, h: NSInteger, v: NSInteger) -> CGRect {
    fn axis(origin: CGFloat, span: CGFloat, pixels: CGFloat, alignment: NSInteger) -> (CGFloat, CGFloat) {
        if pixels <= 0.0 || pixels >= span || alignment == 3 {
            return (origin, span);
        }
        let offset = match alignment {
            0 => ((span - pixels) * 0.5).floor(),
            1 => 0.0,
            2 => span - pixels,
            _ => return (origin, span),
        };
        (origin + offset, pixels)
    }
    let (x, width) = axis(bounds.origin.x, bounds.size.width, size.width, h);
    let (y, height) = axis(bounds.origin.y, bounds.size.height, size.height, v);
    CGRect { origin: CGPoint { x, y }, size: CGSize { width, height } }
}

fn reverse_label_shadow(env: &mut Environment, this: id) {
    let label = env.objc.borrow::<UIButtonHostObject>(this).title_label;
    let mut offset: CGSize = msg![env; label shadowOffset];
    offset.height = -offset.height;
    () = msg![env; label setShadowOffset:offset];
}

fn update(env: &mut Environment, this: id) {
    let title_label: id = msg![env; this titleLabel];
    let title: id = msg![env; this currentTitle];
    () = msg![env; title_label setText:title];
    let title_color: id = msg![env; this currentTitleColor];
    () = msg![env; title_label setTextColor:title_color];
    let title_shadow_color: id = msg![env; this currentTitleShadowColor];
    () = msg![env; title_label setShadowColor:title_shadow_color];

    let image_view: id = msg![env; this imageView];
    let image: id = msg![env; this currentImage];
    let previous: id = msg![env; image_view image];
    () = msg![env; image_view setImage:image];
    if image != previous {
        () = msg![env; this setNeedsLayout];
    }

    let background_image_view: id = msg![env; this backgroundImageView];
    let background_image: id = msg![env; this currentBackgroundImage];
    () = msg![env; background_image_view setImage:background_image];
    #[cfg(windows)]
    if env.options.display_trace && crate::phase1::automated() {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        use std::sync::atomic::Ordering::Relaxed;

        use crate::frameworks::uikit::ui_image::probe_size;
        if (image!=nil || background_image!=nil) && N.fetch_add(1,Relaxed)<90 {
            log!("button28 {this:?} front={:?} bg={:?}",probe_size(env,image),probe_size(env,background_image));
        }
    }
}

fn init_common(env: &mut Environment, this: id) -> id {
    () = msg![env; this setOpaque:false];
    let bg_color: id = msg_class![env; UIColor clearColor];

    let title_label: id = msg_class![env; UILabel new];
    () = msg![env; title_label setBackgroundColor:bg_color];
    () = msg![env; title_label setTextAlignment:UITextAlignmentCenter];

    let text_color: id = msg_class![env; UIColor whiteColor];

    let image_view: id = msg_class![env; UIImageView new];
    let background_image_view: id = msg_class![env; UIImageView new];

    let host_obj = env.objc.borrow_mut::<UIButtonHostObject>(this);
    host_obj.title_label = title_label;
    host_obj.image_view = image_view;
    host_obj.background_image_view = background_image_view;
    host_obj.titles_for_states.insert(UIControlStateNormal, nil);
    host_obj
        .title_colors_for_states
        .insert(UIControlStateNormal, text_color);
    host_obj
        .title_shadow_colors_for_states
        .insert(UIControlStateNormal, nil);
    host_obj.images_for_states.insert(UIControlStateNormal, nil);
    host_obj
        .background_images_for_states
        .insert(UIControlStateNormal, nil);

    () = msg![env; this addSubview:background_image_view];
    () = msg![env; this addSubview:title_label];
    () = msg![env; this addSubview:image_view];
    update(env, this);

    this
}
// TODO: refactor this to be a part of common init
fn set_type(env: &mut Environment, button: id, type_: UIButtonType) {
    match type_ {
        UIButtonTypeCustom => (),
        UIButtonTypeRoundedRect => {
            let bg_color: id = msg_class![env; UIColor whiteColor];
            // TODO: set blue background image in highlighted state
            // TODO: image highlighting?
            () = msg![env; button setBackgroundColor:bg_color];
            // On the real iPhone OS, this is a semi-dark, desaturated blue.
            // Should we match it?
            let text_color: id = msg_class![env; UIColor blackColor];
            () = msg![env; button setTitleColor:text_color
                                       forState:UIControlStateNormal];
            let layer: id = msg![env; button layer];
            () = msg![env; layer setCornerRadius:(10.0 as CGFloat)];
            // TODO: set border, once supported
        }
        _ => {
            log!("TODO: UIButtonType {}", type_);
        }
    }
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation UIButton: UIControl

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::<UIButtonHostObject>::default();
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

+ (id)buttonWithType:(UIButtonType)type_ {
    let button: id = msg![env; this new];
    set_type(env, button, type_);
    autorelease(env, button)
}

- (id)initWithFrame:(CGRect)frame {
    let this: id = msg_super![env; this initWithFrame:frame];

    // UIButton already installed its label and image views when a
    // factory-created button was first initialized. Keep those children.
    if env.objc.borrow::<UIButtonHostObject>(this).title_label != nil {
        return this;
    }
    let bg_color: id = msg_class![env; UIColor clearColor];
    () = msg![env; this setBackgroundColor:bg_color];

    let this: id = init_common(env, this);
    // TODO: check which type is a default one
    set_type(env, this, UIButtonTypeCustom);
    this
}

- (id)initWithCoder:(id)coder {
    let this: id = msg_super![env; this initWithCoder:coder];

    let this = init_common(env, this);

    let key_ns_string = get_static_str(env, "UIButtonType");
    let type_: i32 = msg![env; coder decodeIntForKey:key_ns_string];
    set_type(env, this, type_);

    let font_key = get_static_str(env, "UIFont");
    let font: id = msg![env; coder decodeObjectForKey:font_key];
    if font != nil {
        let label = env.objc.borrow::<UIButtonHostObject>(this).title_label;
        () = msg![env; label setFont:font];
    }

    let key = get_static_str(env, "UITitleEdgeInsets");
    let has_title_insets: bool = msg![env; coder containsValueForKey:key];
    if has_title_insets {
        let insets: UIEdgeInsets = msg![env; coder decodeUIEdgeInsetsForKey:key];
        () = msg![env; this setTitleEdgeInsets:insets];
    }

    let key_ns_string = get_static_str(env, "UIButtonStatefulContent");
    let dict: id = msg![env; coder decodeObjectForKey:key_ns_string];
    // A button may be populated by its controller after the nib loads.
    if dict == nil {
        update(env, this);
        return this;
    }
    log_dbg!("UIButtonStatefulContent dict: {}", {
        let desc: id = msg![env; dict description];
        to_rust_string(env, desc)
    });

    // The keys are `NSNumber*`s of the states, the values are the
    // `UIButtonContent*`s for them.
    let states: id = msg![env; dict allKeys];
    let state_count: NSUInteger = msg![env; states count];
    for i in 0..state_count {
        let key: id = msg![env; states objectAtIndex:i];
        let state: UIControlState = msg![env; key unsignedIntegerValue];
        let button_content: id = msg![env; dict objectForKey:key];

        let title: id = msg![env; button_content title];
        if title != nil {
            log_dbg!("UIButton initWithCoder: title {}", to_rust_string(env, title));
            () = msg![env; this setTitle:title forState:state];
        }

        let title_color: id = msg![env; button_content titleColor];
        if title_color != nil {
            log_dbg!("UIButton initWithCoder: title_color {}", to_rust_string(env, title_color));
            () = msg![env; this setTitleColor:title_color forState:state];
        }

        let image: id = msg![env; button_content image];
        if image != nil {
            () = msg![env; this setImage:image forState:state];
        }

        let background_image: id = msg![env; button_content backgroundImage];
        if background_image != nil {
            () = msg![env; this setBackgroundImage:background_image forState:state];
        }
    }

    // TODO: decode other properties
    update(env, this);

    this
}

- (())dealloc {
    let UIButtonHostObject {
        superclass,
        type_: _,
        content_edge_insets: _,
        title_edge_insets: _,
        title_label,
        image_view,
        background_image_view,
        titles_for_states,
        title_colors_for_states,
        title_shadow_colors_for_states,
        title_shadow_offset: _,
        reverses_title_shadow: _,
        images_for_states,
        background_images_for_states
    } = std::mem::take(env.objc.borrow_mut(this));

    // UIView must still see its owned layer, subviews and gesture recognizers.
    env.objc.borrow_mut::<UIButtonHostObject>(this).superclass = superclass;

    release(env, title_label);
    release(env, image_view);
    release(env, background_image_view);
    for (_state, title) in titles_for_states {
        release(env, title);
    }
    for (_state, color) in title_colors_for_states {
        release(env, color);
    }
    for (_state, color) in title_shadow_colors_for_states {
        release(env, color);
    }
    for (_state, image) in images_for_states {
        release(env, image);
    }
    for (_state, background_image) in background_images_for_states {
        release(env, background_image);
    }
    msg_super![env; this dealloc]
}

- (())layoutSubviews {
    let host_object = env.objc.borrow_mut::<UIButtonHostObject>(this);
    let title_label = host_object.title_label;
    let background_image_view = host_object.background_image_view;
    let image_view = host_object.image_view;
    let bounds: CGRect = msg![env; this bounds];

    let edges = env.objc.borrow::<UIButtonHostObject>(this).title_edge_insets;
    let title_rect = inset_title(bounds, edges);
    () = msg![env; title_label setFrame:title_rect];
    () = msg![env; background_image_view setFrame:bounds];
    let image: id = msg![env; image_view image];
    let title: id = msg![env; title_label text];
    let image_rect = if image != nil && title == nil {
        let size: CGSize = msg![env; image size];
        let host = env.objc.borrow::<UIButtonHostObject>(this);
        foreground_rect(bounds, size, host.superclass.contentHorizontalAlignment,
            host.superclass.contentVerticalAlignment)
    } else {
        bounds
    };
    () = msg![env; image_view setFrame:image_rect];
}

- (UIButtonType)buttonType {
    env.objc.borrow_mut::<UIButtonHostObject>(this).type_
}

- (UIEdgeInsets)titleEdgeInsets {
    env.objc.borrow::<UIButtonHostObject>(this).title_edge_insets
}
- (())setTitleEdgeInsets:(UIEdgeInsets)edges {
    env.objc.borrow_mut::<UIButtonHostObject>(this).title_edge_insets = edges;
    () = msg![env; this setNeedsLayout];
}

- (UIEdgeInsets)contentEdgeInsets {
    env.objc.borrow::<UIButtonHostObject>(this).content_edge_insets
}
- (())setContentEdgeInsets:(UIEdgeInsets)content_edge_insets {
    env.objc.borrow_mut::<UIButtonHostObject>(this).content_edge_insets = content_edge_insets;
}

- (id)titleLabel {
    env.objc.borrow_mut::<UIButtonHostObject>(this).title_label
}

- (id)imageView {
    env.objc.borrow_mut::<UIButtonHostObject>(this).image_view
}

- (id)backgroundImageView {
    env.objc.borrow_mut::<UIButtonHostObject>(this).background_image_view
}
- (())setEnabled:(bool)enabled {
    () = msg_super![env; this setEnabled:enabled];
    update(env, this);
}

- (CGSize)titleShadowOffset {
    env.objc.borrow::<UIButtonHostObject>(this).title_shadow_offset
}
- (())setTitleShadowOffset:(CGSize)offset {
    let highlighted: bool = msg![env; this isHighlighted];
    let host = env.objc.borrow_mut::<UIButtonHostObject>(this);
    host.title_shadow_offset = offset;
    let mut shown = offset;
    if highlighted && host.reverses_title_shadow {
        shown.height = -shown.height;
    }
    let label = host.title_label;
    () = msg![env; label setShadowOffset:shown];
}
- (bool)reversesTitleShadowWhenHighlighted {
    env.objc.borrow::<UIButtonHostObject>(this).reverses_title_shadow
}
- (())setReversesTitleShadowWhenHighlighted:(bool)value {
    let host = env.objc.borrow_mut::<UIButtonHostObject>(this);
    if host.reverses_title_shadow == value { return; }
    host.reverses_title_shadow = value;
    let highlighted: bool = msg![env; this isHighlighted];
    if highlighted { reverse_label_shadow(env, this); }
}
- (())setSelected:(bool)selected {
    () = msg_super![env; this setSelected:selected];
    update(env, this);
}
- (())setHighlighted:(bool)highlighted {
    let old: bool = msg![env; this isHighlighted];
    () = msg_super![env; this setHighlighted:highlighted];
    if old != highlighted && env.objc.borrow::<UIButtonHostObject>(this).reverses_title_shadow {
        reverse_label_shadow(env, this);
    }
    update(env, this);
}
- (())setAdjustsImageWhenHighlighted:(bool)adjusts {
    todo_objc_setter!(this, adjusts);
}
- (())setAdjustsImageWhenDisabled:(bool)adjusts {
    todo_objc_setter!(this, adjusts);
}
- (())setShowsTouchWhenHighlighted:(bool)shows {
    todo_objc_setter!(this, shows);
}
// Legacy UIButton font and titleLabel.font share a single owner.
- (id)font {
    let label = env.objc.borrow::<UIButtonHostObject>(this).title_label;
    msg![env; label font]
}
- (())setFont:(id)font { // UIFont*
    let label = env.objc.borrow_mut::<UIButtonHostObject>(this).title_label;
    () = msg![env; label setFont:font];
    update(env, this);
}
// TODO: observe focussing somehow

- (id)currentTitle {
    let state: UIControlState = msg![env; this state];
    msg![env; this titleForState:state]
}
- (id)titleForState:(UIControlState)state {
    let host_obj = env.objc.borrow::<UIButtonHostObject>(this);
    host_obj.titles_for_states.get(&state).or_else(|| {
        // " If no title has been set for the specific state,
        //   this method returns the title associated with the
        //   UIControlStateNormal state. "
        // https://developer.apple.com/documentation/uikit/uibutton/1624022-titleforstate
        // " If you don’t set the value for UIControlStateNormal,
        //   then the property defaults to a system value. "
        // https://developer.apple.com/documentation/uikit/uibutton/1624018-settitle?language=objc
        host_obj.titles_for_states.get(&UIControlStateNormal)
    }).copied().unwrap_or(nil)
}
- (())setTitle:(id)title // NSString*
      forState:(UIControlState)state {
    retain(env, title);
    let host_obj = env.objc.borrow_mut::<UIButtonHostObject>(this);
    if let Some(old) = host_obj.titles_for_states.insert(state, title) {
        release(env, old);
    }
    update(env, this);
}

- (id)currentBackgroundImage {
    let state: UIControlState = msg![env; this state];
    msg![env; this backgroundImageForState:state]
}
- (id)backgroundImageForState:(UIControlState)state {
    let host_obj = env.objc.borrow::<UIButtonHostObject>(this);
    host_obj.background_images_for_states.get(&state).or_else(|| {
        // " In general, if a property is not specified for a state,
        //   the default is to use the UIControlStateNormal value.
        //   If the UIControlStateNormal value is not set, then the property
        //   defaults to a system value. "
        // https://developer.apple.com/documentation/uikit/uibutton/1624016-setbackgroundimage?language=objc
        host_obj.background_images_for_states.get(&UIControlStateNormal)
    }).copied().unwrap_or(nil)
}
- (())setBackgroundImage:(id)image forState:(UIControlState)state {
    retain(env,image);
    let host_obj = env.objc.borrow_mut::<UIButtonHostObject>(this);
    if let Some(old) = host_obj.background_images_for_states.insert(state, image) {
        release(env, old);
    }
    update(env, this);
}

- (id)currentTitleColor {
    let state: UIControlState = msg![env; this state];
    msg![env; this titleColorForState:state]
}
- (id)titleColorForState:(UIControlState)state {
    let host_obj = env.objc.borrow::<UIButtonHostObject>(this);
    host_obj.title_colors_for_states.get(&state).or_else(|| {
        // " In general, if a property is not specified for a state,
        //   the default is to use the UIControlStateNormal value. "
        // https://developer.apple.com/documentation/uikit/uibutton/1623993-settitlecolor?language=objc
        host_obj.title_colors_for_states.get(&UIControlStateNormal)
    }).copied().unwrap_or_else(|| {
        // " If you don’t set the value for UIControlStateNormal,
        //   then the property defaults to a system value. "
        // https://developer.apple.com/documentation/uikit/uibutton/1623993-settitlecolor?language=objc
        // This value was taken from an iOS 2 Simulator
        msg_class![env; UIColor whiteColor]
    })
}
- (())setTitleColor:(id)color // UIColor*
      forState:(UIControlState)state {
    retain(env, color);
    let host_obj = env.objc.borrow_mut::<UIButtonHostObject>(this);
    if let Some(old) = host_obj.title_colors_for_states.insert(state, color) {
        release(env, old);
    }
    update(env, this);
}

- (id)currentTitleShadowColor {
    let state: UIControlState = msg![env; this state];
    msg![env; this titleShadowColorForState:state]
}
- (id)titleShadowColorForState:(UIControlState)state {
    let host_obj = env.objc.borrow::<UIButtonHostObject>(this);
    host_obj
        .title_shadow_colors_for_states
        .get(&state)
        .or_else(|| host_obj.title_shadow_colors_for_states.get(&UIControlStateNormal))
        .copied()
        .unwrap_or(nil)
}
- (())setTitleShadowColor:(id)color // UIColor*
            forState:(UIControlState)state {
    retain(env, color);
    let host_obj = env.objc.borrow_mut::<UIButtonHostObject>(this);
    if let Some(old) = host_obj.title_shadow_colors_for_states.insert(state, color) {
        release(env, old);
    }
    update(env, this);
}

- (id)currentImage {
    let state: UIControlState = msg![env; this state];
    msg![env; this imageForState:state]
}
- (id)imageForState:(UIControlState)state {
    let host_obj = env.objc.borrow::<UIButtonHostObject>(this);
    host_obj.images_for_states.get(&state).or_else(|| {
        // " If you don’t specify an image for the other states,
        //   the button uses the image associated with UIControlStateNormal.
        //   If you don’t specify an image for the UIControlStateNormal state,
        //   the button uses a system value."
        // https://developer.apple.com/documentation/uikit/uibutton/1623997-setimage?language=objc
        host_obj.images_for_states.get(&UIControlStateNormal)
    }).copied().unwrap_or(nil)
}
- (())setImage:(id)image // UIImage*
      forState:(UIControlState)state {
    retain(env, image);
    let host_obj = env.objc.borrow_mut::<UIButtonHostObject>(this);
    if let Some(old) = host_obj.images_for_states.insert(state, image) {
        release(env, old);
    }
    update(env, this);
}

// TODO: actions, etc

- (id)hitTest:(CGPoint)point
    withEvent:(id)event { // UIEvent* (possibly nil)
    // Hide subviews from hit testing so event goes straight to this control
    if msg![env; this pointInside:point withEvent:event] {
        this
    } else {
        nil
    }
}

@end

// Undocumented classes used by NIBs

@implementation UIRoundedRectButton: UIButton
// TODO: rendering of round corners
@end

@implementation UIButtonContent: NSObject

+ (id)alloc {
    let host_object = Box::<UIButtonContentHostObject>::default();
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

// NSCoding implementation
- (id)initWithCoder:(id)coder {
    let title_key = get_static_str(env, "UITitle");
    let title: id = msg![env; coder decodeObjectForKey:title_key];
    log_dbg!("UIButtonContent: UITitle -> {}", to_rust_string(env, title));

    let title_color_key = get_static_str(env, "UITitleColor");
    let title_color: id = msg![env; coder decodeObjectForKey:title_color_key];
    log_dbg!("UIButtonContent: UITitleColor -> {:?}", title_color);

    let image_key = get_static_str(env, "UIImage");
    let image: id = msg![env; coder decodeObjectForKey:image_key];

    let background_image_key = get_static_str(env, "UIBackgroundImage");
    let background_image: id = msg![env; coder decodeObjectForKey:background_image_key];

    // TODO: decode other properties

    retain(env, title);
    retain(env, title_color);
    retain(env, image);
    retain(env, background_image);
    let host_obj = env.objc.borrow_mut::<UIButtonContentHostObject>(this);
    host_obj.title = title;
    host_obj.title_color = title_color;
    host_obj.image = image;
    host_obj.background_image = background_image;

    this
}

- (id)title {
    env.objc.borrow::<UIButtonContentHostObject>(this).title
}
- (id)titleColor {
    env.objc.borrow::<UIButtonContentHostObject>(this).title_color
}
- (id)image {
    env.objc.borrow::<UIButtonContentHostObject>(this).image
}
- (id)backgroundImage {
    env.objc.borrow::<UIButtonContentHostObject>(this).background_image
}

- (id)description {
    let title = env.objc.borrow::<UIButtonContentHostObject>(this).title;
    let title_color = env.objc.borrow::<UIButtonContentHostObject>(this).title_color;
    let desc_str = format!(
        "UIButtonContent({this:?}, title {title:?}, title_color {title_color:?})"
    );
    let desc = from_rust_string(env, desc_str);
    autorelease(env, desc)
}

- (())dealloc {
    let &UIButtonContentHostObject {
        title,
        title_color,
        image,
        background_image,
    } = env.objc.borrow(this);
    release(env, title);
    release(env, title_color);
    release(env, image);
    release(env, background_image);

    env.objc.dealloc_object(this, &mut env.mem)
}

@end

};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{msg_class, Environment};

    #[test]
    fn phase28_button_art_center_fill_edges() {
        let bounds = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize { width: 140.0, height: 32.0 },
        };
        let back = CGSize { width: 59.0, height: 32.0 };
        let play = CGSize { width: 56.0, height: 32.0 };
        assert_eq!(foreground_rect(bounds, back, 0, 0).size, back);
        assert_eq!({ foreground_rect(bounds, back, 0, 0).origin.x }, 40.0);
        assert_eq!({ foreground_rect(bounds, play, 0, 0).origin.x }, 42.0);
        assert_eq!({ foreground_rect(bounds, play, 1, 0).origin.x }, 0.0);
        assert_eq!({ foreground_rect(bounds, back, 2, 0).origin.x }, 81.0);
        assert_eq!(foreground_rect(bounds, play, 3, 3), bounds);
        assert_eq!(foreground_rect(bounds, bounds.size, 0, 0), bounds);
    }

    #[test]
    fn phase28_button_shadow_reverses_only_on_state_changes() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        env.bundle.set_fake_identity_for_test();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let button: id = msg_class![env; UIButton new];
        let label: id = msg![env; button titleLabel];
        let normal = CGSize { width: 2., height: 3. };
        () = msg![env; button setTitleShadowOffset:normal];
        () = msg![env; button setReversesTitleShadowWhenHighlighted:true];
        for pressed in [true, true, false, true] {
            () = msg![env; button setHighlighted:pressed];
            let actual: CGSize = msg![env; label shadowOffset];
            assert_eq!({ actual.width }, 2.);
            assert_eq!({ actual.height }, if pressed { -3. } else { 3. });
        }
        () = msg![env; button setReversesTitleShadowWhenHighlighted:false];
        let actual: CGSize = msg![env; label shadowOffset];
        assert_eq!(actual, normal);
        release(env,button);
        release(env,pool);
    }

    #[test]
    fn phase28_button_legacy_font_tracks_the_label_in_both_directions() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        env.bundle.set_fake_identity_for_test();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let button: id = msg_class![env; UIButton new];
        let label: id = msg![env; button titleLabel];
        let font: id = msg_class![env; UIFont systemFontOfSize:13.0f32];
        () = msg![env; button setFont:font];
        let current: id = msg![env; label font];
        assert_ne!(font,nil);
        assert_eq!(current,font);
        let other: id = msg_class![env; UIFont systemFontOfSize:19.0f32];
        () = msg![env; label setFont:other];
        let current: id = msg![env; button font];
        assert_eq!(current,other);
        release(env,button);
        release(env,pool);
    }

    #[test]
    fn ui_button_content_edge_insets_defaults_and_round_trips() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;

        let button: id = msg_class![env; UIButton new];
        let default: UIEdgeInsets = msg![env; button contentEdgeInsets];
        assert_eq!(default, UIEdgeInsets::default());

        let value = UIEdgeInsets {
            top: 1.25,
            left: -2.5,
            bottom: 3.75,
            right: 4.5,
        };
        () = msg![env; button setContentEdgeInsets:value];
        let stored: UIEdgeInsets = msg![env; button contentEdgeInsets];
        assert_eq!(stored, value);

        release(env, button);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }
}
