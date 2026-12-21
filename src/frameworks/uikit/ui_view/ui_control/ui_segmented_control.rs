/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `UISegmentedControl`.

use super::{send_actions, UIControlEventValueChanged};
use crate::frameworks::core_graphics::{CGPoint, CGRect};
use crate::frameworks::foundation::{NSInteger, NSUInteger};
use crate::objc::{
    id, impl_HostObject_with_superclass, msg, msg_class, msg_super, nil, objc_classes, release,
    retain, Class, ClassExports, NSZonePtr,
};
use crate::Environment;

const UISegmentedControlNoSegment: NSInteger = -1;

struct Segment {
    archived: id,
    title: id,
    image: id,
    enabled: bool,
    width: f32,
}

impl Default for Segment {
    fn default() -> Self {
        Self {
            archived: nil,
            title: nil,
            image: nil,
            enabled: true,
            width: 0.0,
        }
    }
}

pub struct UISegmentedControlHostObject {
    superclass: super::UIControlHostObject,
    segments: Vec<Segment>,
    selected_segment_index: NSInteger,
    momentary: bool,
    style: NSInteger,
    tint_color: id,
}
impl_HostObject_with_superclass!(UISegmentedControlHostObject);

impl Default for UISegmentedControlHostObject {
    fn default() -> Self {
        Self {
            superclass: Default::default(),
            segments: Vec::new(),
            selected_segment_index: UISegmentedControlNoSegment,
            momentary: false,
            style: 0,
            tint_color: nil,
        }
    }
}

fn segment_for_item(env: &mut Environment, item: id) -> Segment {
    assert_ne!(item, nil);
    let string_class: Class = msg_class![env; NSString class];
    let image_class: Class = msg_class![env; UIImage class];
    if msg![env; item isKindOfClass:string_class] {
        Segment {
            title: retain(env, item),
            ..Default::default()
        }
    } else if msg![env; item isKindOfClass:image_class] {
        Segment {
            image: retain(env, item),
            ..Default::default()
        }
    } else {
        panic!(
            "UISegmentedControl item {:?} is neither an NSString nor UIImage",
            item
        );
    }
}

fn release_segment(env: &mut Environment, segment: Segment) {
    if segment.archived != nil {
        () = msg![env; (segment.archived) removeFromSuperview];
        release(env, segment.archived);
    }
    release(env, segment.title);
    release(env, segment.image);
}

fn checked_index(host: &UISegmentedControlHostObject, index: NSUInteger) -> usize {
    let index = usize::try_from(index).unwrap();
    assert!(index < host.segments.len());
    index
}

// Archives contain two orderings: the segment list is logical, the
// subview array is back-to-front and can be the exact reverse.
#[derive(Default)]
struct ArchivedSegment {
    superclass: super::UIControlHostObject,
    info: id,
    label: id,
}
impl_HostObject_with_superclass!(ArchivedSegment);

fn sync_archived(env: &mut Environment, control: id) {
    let host = env.objc.borrow::<UISegmentedControlHostObject>(control);
    let selected = host.selected_segment_index;
    let rows: Vec<_> = host.segments.iter().enumerate()
        .filter(|(_, s)| s.archived != nil)
        .map(|(i, s)| (i as NSInteger, s.archived, s.title, s.enabled)).collect();
    for (i, child, title, enabled) in rows {
        let label = env.objc.borrow::<ArchivedSegment>(child).label;
        if label == nil { continue; }
        let fg: id = msg_class![env; UIColor whiteColor];
        let bg: id = if i == selected {
            msg_class![env; UIColor colorWithRed:0.12f32 green:0.35f32 blue:0.65f32 alpha:1.0f32]
        } else {
            msg_class![env; UIColor colorWithWhite:0.23f32 alpha:1.0f32]
        };
        let alpha = if enabled { 1.0f32 } else { 0.5f32 };
        () = msg![env; child setAlpha:alpha];
        () = msg![env; label setText:title];
        () = msg![env; label setTextColor:fg];
        () = msg![env; label setBackgroundColor:bg];
    }
}

// Prefer the decoded frames, including nonuniform widths. Never let a
// drag ending above or below a row toggle an unrelated mode.
fn tracked_index(env: &mut Environment, control: id, bounds: CGRect, point: CGPoint) -> Option<usize> {
    let x = point.x - bounds.origin.x;
    let y = point.y - bounds.origin.y;
    if !(x >= 0.0 && x < bounds.size.width && y >= 0.0 && y < bounds.size.height) {
        return None;
    }
    let host = env.objc.borrow::<UISegmentedControlHostObject>(control);
    let count = host.segments.len();
    if count == 0 { return None; }
    if host.segments.iter().all(|s| s.archived != nil) {
        let children: Vec<id> = host.segments.iter().map(|s| s.archived).collect();
        for (i, child) in children.into_iter().enumerate() {
            let frame: CGRect = msg![env; child frame];
            if point.x >= frame.origin.x && point.x < frame.origin.x + frame.size.width {
                return Some(i);
            }
        }
        return None;
    }
    Some(((x / bounds.size.width * count as f32) as usize).min(count - 1))
}

fn load_segments(env: &mut Environment, control: id, items: id) {
    let count: NSUInteger = msg![env; items count];
    let mut decoded = Vec::new();
    for i in 0..count {
        let child: id = msg![env; items objectAtIndex:i];
        let segment = if let Some(obj) = env.objc.get_host_object(child)
            .and_then(|o| o.as_any().downcast_ref::<ArchivedSegment>()) {
            let info = obj.info;
            let mut segment = if info == nil { Segment::default() } else { segment_for_item(env, info) };
            segment.archived = retain(env, child);
            let frame: CGRect = msg![env; child frame];
            segment.width = frame.size.width;
            () = msg![env; child setUserInteractionEnabled:false];
            segment
        } else {
            segment_for_item(env, child)
        };
        decoded.push(segment);
    }
    env.objc.borrow_mut::<UISegmentedControlHostObject>(control).segments = decoded;
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation UISegmentedControl: UIControl

+ (id)allocWithZone:(NSZonePtr)_zone {
    env.objc.alloc_object(this, Box::<UISegmentedControlHostObject>::default(), &mut env.mem)
}

- (id)initWithFrame:(CGRect)frame {
    msg_super![env; this initWithFrame:frame]
}

- (id)initWithItems:(id)items { // NSArray<NSString* or UIImage*>*
    let frame = CGRect::default();
    let this: id = msg_super![env; this initWithFrame:frame];
    if items == nil {
        return this;
    }
    let count: NSUInteger = msg![env; items count];
    let mut segments = Vec::with_capacity(usize::try_from(count).unwrap());
    for index in 0..count {
        let item: id = msg![env; items objectAtIndex:index];
        segments.push(segment_for_item(env, item));
    }
    env.objc.borrow_mut::<UISegmentedControlHostObject>(this).segments = segments;
    this
}

- (id)initWithCoder:(id)coder {
    use crate::frameworks::foundation::ns_string::get_static_str;
    let this: id = msg_super![env; this initWithCoder:coder];
    let key = get_static_str(env, "UISegments");
    let items: id = msg![env; coder decodeObjectForKey:key];
    if items != nil {
        load_segments(env, this, items);
        let key = get_static_str(env, "UISegmentedControlStyle");
        let style: NSInteger = msg![env; coder decodeIntegerForKey:key];
        let key = get_static_str(env, "UISegmentedControlTintColor");
        let tint: id = msg![env; coder decodeObjectForKey:key];
        retain(env, tint);
        let host = env.objc.borrow_mut::<UISegmentedControlHostObject>(this);
        host.style = style;
        host.tint_color = tint;
        let key = get_static_str(env, "UISelectedSegmentIndex");
        if msg![env; coder containsValueForKey:key] {
            let index: NSInteger = msg![env; coder decodeIntegerForKey:key];
            () = msg![env; this setSelectedSegmentIndex:index];
        } else {
            sync_archived(env, this);
        }
    }
    this
}

- (())dealloc {
    let host = env.objc.borrow_mut::<UISegmentedControlHostObject>(this);
    let tint = host.tint_color;
    let segments = std::mem::take(&mut host.segments);
    for segment in segments {
        release_segment(env, segment);
    }
    release(env, tint);
    msg_super![env; this dealloc]
}

- (NSUInteger)numberOfSegments {
    env.objc.borrow::<UISegmentedControlHostObject>(this).segments.len().try_into().unwrap()
}

- (())insertSegmentWithTitle:(id)title atIndex:(NSUInteger)index animated:(bool)_animated {
    let len = env.objc.borrow::<UISegmentedControlHostObject>(this).segments.len();
    let index = usize::try_from(index).unwrap();
    assert!(index <= len);
    let segment = Segment { title: retain(env, title), ..Default::default() };
    env.objc.borrow_mut::<UISegmentedControlHostObject>(this).segments.insert(index, segment);
}

- (())insertSegmentWithImage:(id)image atIndex:(NSUInteger)index animated:(bool)_animated {
    let len = env.objc.borrow::<UISegmentedControlHostObject>(this).segments.len();
    let index = usize::try_from(index).unwrap();
    assert!(index <= len);
    let segment = Segment { image: retain(env, image), ..Default::default() };
    env.objc.borrow_mut::<UISegmentedControlHostObject>(this).segments.insert(index, segment);
}

- (())removeSegmentAtIndex:(NSUInteger)index animated:(bool)_animated {
    let index = {
        let host = env.objc.borrow::<UISegmentedControlHostObject>(this);
        checked_index(host, index)
    };
    let host = env.objc.borrow_mut::<UISegmentedControlHostObject>(this);
    let segment = host.segments.remove(index);
    if host.selected_segment_index == index as NSInteger {
        host.selected_segment_index = UISegmentedControlNoSegment;
    } else if host.selected_segment_index > index as NSInteger {
        host.selected_segment_index -= 1;
    }
    release_segment(env, segment);
}

- (())removeAllSegments {
    let host = env.objc.borrow_mut::<UISegmentedControlHostObject>(this);
    let segments = std::mem::take(&mut host.segments);
    host.selected_segment_index = UISegmentedControlNoSegment;
    for segment in segments {
        release_segment(env, segment);
    }
}

- (id)titleForSegmentAtIndex:(NSUInteger)index {
    let host = env.objc.borrow::<UISegmentedControlHostObject>(this);
    host.segments[checked_index(host, index)].title
}

- (())setTitle:(id)title forSegmentAtIndex:(NSUInteger)index {
    let index = {
        let host = env.objc.borrow::<UISegmentedControlHostObject>(this);
        checked_index(host, index)
    };
    retain(env, title);
    let host = env.objc.borrow_mut::<UISegmentedControlHostObject>(this);
    let old_title = std::mem::replace(&mut host.segments[index].title, title);
    let old_image = std::mem::replace(&mut host.segments[index].image, nil);
    release(env, old_title);
    release(env, old_image);
    sync_archived(env, this);
}

- (id)imageForSegmentAtIndex:(NSUInteger)index {
    let host = env.objc.borrow::<UISegmentedControlHostObject>(this);
    host.segments[checked_index(host, index)].image
}

- (())setImage:(id)image forSegmentAtIndex:(NSUInteger)index {
    let index = {
        let host = env.objc.borrow::<UISegmentedControlHostObject>(this);
        checked_index(host, index)
    };
    retain(env, image);
    let host = env.objc.borrow_mut::<UISegmentedControlHostObject>(this);
    let old_image = std::mem::replace(&mut host.segments[index].image, image);
    let old_title = std::mem::replace(&mut host.segments[index].title, nil);
    release(env, old_image);
    release(env, old_title);
    sync_archived(env, this);
}

- (NSInteger)selectedSegmentIndex {
    env.objc.borrow::<UISegmentedControlHostObject>(this).selected_segment_index
}

- (())setSelectedSegmentIndex:(NSInteger)index {
    let count = env.objc.borrow::<UISegmentedControlHostObject>(this).segments.len() as NSInteger;
    assert!(index == UISegmentedControlNoSegment || (0..count).contains(&index));
    env.objc.borrow_mut::<UISegmentedControlHostObject>(this).selected_segment_index = index;
    sync_archived(env, this);
}

- (bool)isMomentary {
    env.objc.borrow::<UISegmentedControlHostObject>(this).momentary
}

- (())setMomentary:(bool)momentary {
    env.objc.borrow_mut::<UISegmentedControlHostObject>(this).momentary = momentary;
}

- (NSInteger)segmentedControlStyle {
    env.objc.borrow::<UISegmentedControlHostObject>(this).style
}

- (())setSegmentedControlStyle:(NSInteger)style {
    env.objc.borrow_mut::<UISegmentedControlHostObject>(this).style = style;
}

- (id)tintColor {
    env.objc.borrow::<UISegmentedControlHostObject>(this).tint_color
}

- (())setTintColor:(id)tint_color {
    retain(env, tint_color);
    let old = std::mem::replace(
        &mut env.objc.borrow_mut::<UISegmentedControlHostObject>(this).tint_color,
        tint_color,
    );
    release(env, old);
}

- (bool)isEnabledForSegmentAtIndex:(NSUInteger)index {
    let host = env.objc.borrow::<UISegmentedControlHostObject>(this);
    host.segments[checked_index(host, index)].enabled
}

- (())setEnabled:(bool)enabled forSegmentAtIndex:(NSUInteger)index {
    let index = {
        let host = env.objc.borrow::<UISegmentedControlHostObject>(this);
        checked_index(host, index)
    };
    env.objc.borrow_mut::<UISegmentedControlHostObject>(this).segments[index].enabled = enabled;
    sync_archived(env, this);
}

- (f32)widthForSegmentAtIndex:(NSUInteger)index {
    let host = env.objc.borrow::<UISegmentedControlHostObject>(this);
    host.segments[checked_index(host, index)].width
}

- (())setWidth:(f32)width forSegmentAtIndex:(NSUInteger)index {
    let index = {
        let host = env.objc.borrow::<UISegmentedControlHostObject>(this);
        checked_index(host, index)
    };
    env.objc.borrow_mut::<UISegmentedControlHostObject>(this).segments[index].width = width.max(0.0);
}

- (())endTrackingWithTouch:(id)touch withEvent:(id)event {
    let bounds: CGRect = msg![env; this bounds];
    let point: CGPoint = msg![env; touch locationInView:this];
    if let Some(index) = tracked_index(env, this, bounds, point) {
        let host = env.objc.borrow::<UISegmentedControlHostObject>(this);
        let momentary = host.momentary;
        if host.segments[index].enabled && (momentary || host.selected_segment_index != index as NSInteger) {
            env.objc.borrow_mut::<UISegmentedControlHostObject>(this).selected_segment_index = index as NSInteger;
            sync_archived(env, this);
            send_actions(env, this, event, UIControlEventValueChanged);
            if momentary {
                env.objc.borrow_mut::<UISegmentedControlHostObject>(this).selected_segment_index = UISegmentedControlNoSegment;
                sync_archived(env, this);
            }
        }
    }
    () = msg_super![env; this endTrackingWithTouch:touch withEvent:event];
}

@end

// Undocumented class used by UISegmentedControl
@implementation UISegment: UIControl

 + (id)allocWithZone:(NSZonePtr)_zone {
    env.objc.alloc_object(this, Box::<ArchivedSegment>::default(), &mut env.mem)
}

- (id)initWithCoder:(id)coder {
    use crate::frameworks::foundation::ns_string::get_static_str;
    use crate::frameworks::uikit::ui_font::UITextAlignmentCenter;
    let this: id = msg_super![env; this initWithCoder:coder];
    let key = get_static_str(env, "UISegmentInfo");
    let info: id = msg![env; coder decodeObjectForKey:key];
    if info != nil {
        retain(env, info);
        env.objc.borrow_mut::<ArchivedSegment>(this).info = info;
        let string_class: Class = msg_class![env; NSString class];
        if msg![env; info isKindOfClass:string_class] {
            let mut rect: CGRect = msg![env; this bounds];
            rect.origin.x = rect.origin.x + 0.5;
            rect.size.width = (rect.size.width - 1.0).max(0.0);
            let label: id = msg_class![env; UILabel alloc];
            let label: id = msg![env; label initWithFrame:rect];
            let font: id = msg_class![env; UIFont boldSystemFontOfSize:12.0f32];
            () = msg![env; label setFont:font];
            () = msg![env; label setTextAlignment:UITextAlignmentCenter];
            () = msg![env; label setText:info];
            () = msg![env; this addSubview:label];
            env.objc.borrow_mut::<ArchivedSegment>(this).label = label;
        }
    }
    this
}
- (())dealloc {
    let state = env.objc.borrow::<ArchivedSegment>(this);
    let (info, label) = (state.info, state.label);
    release(env, info);
    release(env, label);
    msg_super![env; this dealloc]
}

@end
};

#[test]
fn phase28_segments_use_logical_array_order_and_real_selection() {
    use crate::frameworks::foundation::{ns_string::get_static_str, ns_array};
    let env = &mut Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let frame = CGRect::default();
    let control: id = msg_class![env; UISegmentedControl alloc];
    let control: id = msg![env; control initWithFrame:frame];
    let mut logical = Vec::new();
    for text in ["Left", "Right"] {
        let view: id = msg_class![env; UISegment alloc];
        let view: id = msg![env; view initWithFrame:frame];
        let title = get_static_str(env, text);
        retain(env, title);
        env.objc.borrow_mut::<ArchivedSegment>(view).info = title;
        logical.push(view);
    }
    let mut bounds = frame;
    bounds.size.width = 160.0;
    bounds.size.height = 25.0;
    for (child, x, width) in [(logical[0], 0.0, 100.0), (logical[1], 100.0, 60.0)] {
        let mut rect = bounds;
        rect.origin.x = x;
        rect.size.width = width;
        () = msg![env; child setFrame:rect];
    }
    for &child in logical.iter().rev() {
        () = msg![env; control addSubview:child];
    }
    let items = ns_array::from_vec(env, logical);
    load_segments(env, control, items);
    release(env, items);
    for (x,y,expected) in [(90.0, 11.0, Some(0)), (100.0, 11.0, Some(1)),
            (160.0, 11.0, None), (20.0, -1.0, None), (10.0, 25.0, None)] {
        assert_eq!(tracked_index(env, control, bounds, CGPoint{x,y}), expected);
    }
    let count: NSUInteger = msg![env; control numberOfSegments];
    assert_eq!(count, 2);
    let title: id = msg![env; control titleForSegmentAtIndex:0u32];
    assert_eq!(title, get_static_str(env, "Left"));
    () = msg![env; control setSelectedSegmentIndex:1i32];
    let selected: NSInteger = msg![env; control selectedSegmentIndex];
    assert_eq!(selected, 1);
    () = msg![env; control removeSegmentAtIndex:0u32 animated:false];
    let selected: NSInteger = msg![env; control selectedSegmentIndex];
    assert_eq!(selected, 0);
    release(env, control);
    release(env, pool);
    env.mem.free(stack);
}
