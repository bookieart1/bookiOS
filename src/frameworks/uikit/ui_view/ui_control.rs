/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `UIControl`.
//!
//! Useful resources:
//! - The [Target-Action section](https://developer.apple.com/library/archive/documentation/General/Conceptual/CocoaEncyclopedia/Target-Action/Target-Action.html) of Apple's "Concepts in Objective-C Programming".

pub mod ui_button;
pub mod ui_segmented_control;
pub mod ui_slider;
pub mod ui_switch;
pub mod ui_text_field;

use crate::frameworks::core_graphics::CGPoint;
use crate::frameworks::foundation::{NSInteger, NSUInteger};
use crate::objc::{
    id, impl_HostObject_with_superclass, msg, msg_send, msg_super, nil, objc_classes, release,
    retain, ClassExports, NSZonePtr, SEL,
};
use crate::Environment;

// TODO: There are many members of this enum missing.
pub type UIControlEvents = NSUInteger;
const UIControlEventTouchDown: UIControlEvents = 1 << 0;
const UIControlEventTouchDragInside: UIControlEvents = 1 << 2;
const UIControlEventTouchDragOutside: UIControlEvents = 1 << 3;
const UIControlEventTouchDragEnter: UIControlEvents = 1 << 4;
const UIControlEventTouchDragExit: UIControlEvents = 1 << 5;
pub const UIControlEventTouchUpInside: UIControlEvents = 1 << 6;
const UIControlEventTouchUpOutside: UIControlEvents = 1 << 7;
pub const UIControlEventValueChanged: UIControlEvents = 1 << 12;
pub const UIControlEventEditingDidBegin: UIControlEvents = 1 << 16;
pub const UIControlEventEditingChanged: UIControlEvents = 1 << 17;
pub const UIControlEventEditingDidEnd: UIControlEvents = 1 << 18;
pub const UIControlEventEditingDidEndOnExit: UIControlEvents = 1 << 19;

// TODO: Add the other UIControlContentVerticalAlignment enums
pub type UIControlContentVerticalAlignment = NSInteger;
const UIControlContentVerticalAlignmentCenter: UIControlContentVerticalAlignment = 0;

// TODO: Add the other UIControlContentHorizontalAlignment enums
pub type UIControlContentHorizontalAlignment = NSInteger;
const UIControlContentHorizontalAlignmentCenter: UIControlContentHorizontalAlignment = 0;

pub(super) struct UIControlHostObject {
    superclass: super::UIViewHostObject,
    enabled: bool,
    selected: bool,
    highlighted: bool,
    contentHorizontalAlignment: UIControlContentHorizontalAlignment,
    contentVerticalAlignment: UIControlContentVerticalAlignment,
    /// `UITouch*` of the touch currently being tracked, [nil] if none
    tracked_touch: id,
    tracking: bool,
    // Pinned only during a touch on a direct child of a scroll view.
    pan_parent: id,
    pan_anchor: CGPoint,
    pan_started: bool,
    /// See `addTarget:action:forControlEvents:`. The target is a weak
    /// reference!
    action_targets: Vec<(id, SEL, UIControlEvents)>,
}
impl_HostObject_with_superclass!(UIControlHostObject);
impl Default for UIControlHostObject {
    fn default() -> Self {
        UIControlHostObject {
            superclass: Default::default(),
            enabled: true,
            selected: false,
            highlighted: false,
            contentHorizontalAlignment: UIControlContentHorizontalAlignmentCenter,
            contentVerticalAlignment: UIControlContentVerticalAlignmentCenter,
            tracked_touch: nil,
            tracking: false,
            pan_parent: nil,
            pan_anchor: CGPoint::default(),
            pan_started: false,
            action_targets: Vec::new(),
        }
    }
}

type UIControlState = NSUInteger;
pub const UIControlStateNormal: UIControlState = 0;
const UIControlStateHighlighted: UIControlState = 1 << 0;
const UIControlStateDisabled: UIControlState = 1 << 1;
const UIControlStateSelected: UIControlState = 1 << 2;
#[allow(dead_code)]
const UIControlStateFocused: UIControlState = 1 << 3;

// Observe only a direct button child of a scrolling container.
// The UITouch keeps its original view even after control cancellation.
fn scroll_parent(env: &Environment, this: id) -> Option<id> {
    use super::ui_scroll_view::UIScrollViewHostObject;
    if !env.options.test_button_pan ||
        !env.objc.get_host_object(this)?.as_any().is::<ui_button::UIButtonHostObject>() {
        return None;
    }
    let parent = env.objc.borrow::<super::UIViewHostObject>(this).superview;
    if parent != nil && env.objc.get_host_object(parent)?.as_any().is::<UIScrollViewHostObject>() {
        Some(parent)
    } else {None}
}

fn end_button_pan(env: &mut Environment, this: id, touches: id, event: id, cancelled: bool) -> bool {
    let host = env.objc.borrow_mut::<UIControlHostObject>(this);
    let parent = std::mem::take(&mut host.pan_parent);
    if parent == nil {return false;}
    let started = std::mem::take(&mut host.pan_started);
    if started {
        let touch = std::mem::take(&mut host.tracked_touch);
        release(env,touch);
        if cancelled || scroll_parent(env,this)!=Some(parent) {
            ()=msg![env; parent touchesCancelled:touches withEvent:event];
        } else {
            ()=msg![env; parent touchesEnded:touches withEvent:event];
        }
    }
    release(env,parent);
    started
}

/// Returns whether there were any actions to send.
pub(super) fn send_actions(
    env: &mut Environment,
    this: id,
    event: id,
    control_event: UIControlEvents,
) -> bool {
    log_dbg!(
        "Control event {:?} in control {:?} for event {:?}",
        control_event,
        this,
        event,
    );

    let UIControlHostObject { action_targets, .. } = env.objc.borrow(this);
    let action_targets: Vec<_> = action_targets
        .iter()
        .filter(|&(_target, _action, for_control_events)| (for_control_events & control_event) != 0)
        .map(|&(target, action, _for_control_events)| (target, action))
        .collect();

    let any = !action_targets.is_empty();
    for (target, action) in action_targets {
        () = msg![env; this sendAction:action to:target forEvent:event];
    }
    any
}

// A bar item is the public sender even when a child control receives the touch.
pub(in crate::frameworks::uikit) fn dispatch_control_action(
    env: &mut Environment,
    control: id,
    sender: id,
    action: SEL,
    target: id,
    event: id,
) {
    let target = control_action_target(env, control, action, target);
    if target == nil { return; }

    let sel_str = action.as_str(&env.mem);
    let colon_count = sel_str.bytes().filter(|&b| b == b':').count();
    match colon_count {
        // - (IBAction)action;
        0 => {
            log_dbg!(
                "Sending {:?} ({:?}) message to {:?} (no args)",
                action,
                sel_str,
                target
            );
            () = msg_send(env, (target, action));
        }
        // - (IBAction)action:(id)sender;
        1 => {
            log_dbg!(
                "Sending {:?} ({:?}) message to {:?} (one arg: {:?})",
                action,
                sel_str,
                target,
                sender
            );
            () = msg_send(env, (target, action, sender));
        }
        // - (IBAction)action:(id)sender forEvent:(UIEvent*)event;
        2 => {
            log_dbg!(
                "Sending {:?} ({:?}) message to {:?} (two args: {:?}, {:?})",
                action,
                sel_str,
                target,
                sender,
                event
            );
            () = msg_send(env, (target, action, sender, event));
        }
        _ => panic!(),
    };
}

fn control_action_target(env: &mut Environment, this: id, action: SEL, target: id) -> id {
    if target != nil {
        target
    } else {
        let first = env.framework_state.uikit.ui_responder.first_responder;
        let mut candidate: id = if first != nil {
            first
        } else {
            msg![env; this nextResponder]
        };
        let mut found = nil;
        // A malformed responder cycle must not hang the emulator. If a stale
        // first responder no longer leads into the active hierarchy, UIKit can
        // still resolve the action from the sending control's chain.
        for start in [candidate, msg![env; this nextResponder]] {
            candidate = start;
            for _ in 0..64 {
                if candidate == nil {
                    break;
                }
                let responds: bool = msg![env; candidate respondsToSelector:action];
                if responds {
                    found = candidate;
                    break;
                }
                candidate = msg![env; candidate nextResponder];
            }
            if found != nil {
                break;
            }
        }
        // A control can implement its own untargeted action. Preserve
        // first-responder and ancestor precedence, then try the sender.
        if found == nil && msg![env; this respondsToSelector:action] {
            found = this;
        }
        if found == nil {
            log!(
                "UIControl could not resolve nil target for action {:?} ({:?})",
                action,
                action.as_str(&env.mem),
            );
            return nil;
        }
        found
    }
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

// abstract class
@implementation UIControl: UIView

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::<UIControlHostObject>::default();
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

- (())dealloc {
    let UIControlHostObject {
        superclass,
        enabled: _,
        selected: _,
        highlighted: _,
        contentHorizontalAlignment: _,
        contentVerticalAlignment: _,
        tracking: _,
        pan_parent,
        pan_anchor: _,
        pan_started: _,
        action_targets: _, // targets are weak references, nothing to do
        tracked_touch,
    } = std::mem::take(env.objc.borrow_mut(this));

    // UIView must still see its owned layer, subviews and gesture recognizers.
    env.objc.borrow_mut::<UIControlHostObject>(this).superclass = superclass;

    release(env, tracked_touch);
    release(env, pan_parent);

    msg_super![env; this dealloc]
}

- (UIControlState)state {
    let &UIControlHostObject {
        highlighted,
        enabled,
        selected,
        ..
    } = env.objc.borrow(this);
    // TODO: focussed
    let mut state = 0; // aka UIControlStateNormal
    if highlighted {
        state |= UIControlStateHighlighted;
    }
    if !enabled {
        state |= UIControlStateDisabled;
    }
    if selected {
        state |= UIControlStateSelected;
    }
    state
}

- (bool)isEnabled {
    env.objc.borrow::<UIControlHostObject>(this).enabled
}
- (())setEnabled:(bool)enabled {
    env.objc.borrow_mut::<UIControlHostObject>(this).enabled = enabled;
}

- (bool)isSelected {
    env.objc.borrow::<UIControlHostObject>(this).selected
}
- (())setSelected:(bool)selected {
    env.objc.borrow_mut::<UIControlHostObject>(this).selected = selected;
}

- (bool)isHighlighted {
    env.objc.borrow::<UIControlHostObject>(this).highlighted
}
- (())setHighlighted:(bool)highlighted {
    env.objc.borrow_mut::<UIControlHostObject>(this).highlighted = highlighted;
}

- (NSInteger)contentHorizontalAlignment {
    env.objc.borrow::<UIControlHostObject>(this).contentHorizontalAlignment
}

- (())setContentHorizontalAlignment:(UIControlContentHorizontalAlignment)contentHorizontalAlignment {
    env.objc.borrow_mut::<UIControlHostObject>(this).contentHorizontalAlignment = contentHorizontalAlignment;
}

- (NSInteger)contentVerticalAlignment {
    env.objc.borrow::<UIControlHostObject>(this).contentVerticalAlignment
}

- (())setContentVerticalAlignment:(UIControlContentVerticalAlignment)contentVerticalAlignment {
    env.objc.borrow_mut::<UIControlHostObject>(this).contentVerticalAlignment = contentVerticalAlignment;
}

// Highlight can also be set programmatically. Use the current tracked
// contact and the control's own hit region instead of visual state.
- (bool)isTouchInside {
    let host = env.objc.borrow::<UIControlHostObject>(this);
    let touch = host.tracked_touch;
    if !host.tracking || touch == nil {
        return false;
    }
    let position: CGPoint = msg![env; touch locationInView:this];
    msg![env; this pointInside:position withEvent:nil]
}

- (bool)tracking {
    env.objc.borrow::<UIControlHostObject>(this).tracking
}

- (())cancelTrackingWithEvent:(id)_event {
    // default implementation, subclasses can override this
}

- (bool)beginTrackingWithTouch:(id)_touch // UITouch*
                     withEvent:(id)_event { // UIEvent*
    // default implementation, subclasses can override this
    true
}
- (bool)continueTrackingWithTouch:(id)_touch // UITouch*
                        withEvent:(id)_event { // UIEvent*
    // default implementation, subclasses can override this
    true
}
- (())endTrackingWithTouch:(id)_touch // UITouch*
                  withEvent:(id)_event { // UIEvent*
    // default implementation, subclasses can override this, must call super
    // (for some reason, the docs say this default implementation updates the
    // tracking property? why here?)
    env.objc.borrow_mut::<UIControlHostObject>(this).tracking = false;
}

- (())touchesBegan:(id)touches // NSSet* of UITouch*
         withEvent:(id)event { // UIEvent*
    if !msg![env; this isEnabled] {
        return;
    }

    // UIControl's documentation implies that only one touch is ever tracked
    // at once.
    let touch: id = msg![env; touches anyObject];
    if !msg![env; this beginTrackingWithTouch:touch withEvent:event] {
        return;
    }

    if env.options.test_button_pan {
        end_button_pan(env,this,nil,event,true);
        if let Some(parent) = scroll_parent(env,this) {
            retain(env,parent);
            let pos: CGPoint = msg![env; touch locationInView:parent];
            let button = env.objc.borrow_mut::<UIControlHostObject>(this);
            button.pan_anchor = pos;
            button.pan_parent = parent;
        }
    }
    retain(env, touch);
    let host_obj = env.objc.borrow_mut::<UIControlHostObject>(this);
    host_obj.tracking = true;
    let old_touch = std::mem::replace(&mut host_obj.tracked_touch, touch);
    release(env, old_touch);
    if old_touch != nil {
        log!("Got new touch {:?} but old touch {:?} has not yet ended!", touch, old_touch);
    }
    // Not sure if this is the right place to set this.
    () = msg![env; this setHighlighted:true];

    // TODO: unclear if this is meant to be affected by tracking
    send_actions(env, this, event, UIControlEventTouchDown);
}
- (())touchesMoved:(id)touches // NSSet* of UITouch*
         withEvent:(id)event { // UIEvent*
    if !msg![env; this isEnabled] {
        return;
    }

    let touch: id = msg![env; touches anyObject];
    let tracked_touch = env.objc.borrow::<UIControlHostObject>(this).tracked_touch;
    if tracked_touch != touch {
        return;
    }
    let parent = env.objc.borrow::<UIControlHostObject>(this).pan_parent;
    if parent != nil {
        use crate::frameworks::core_graphics::{CGRect, CGSize};
        let host = env.objc.borrow::<UIControlHostObject>(this);
        let anchor = host.pan_anchor;
        let started = host.pan_started;
        if scroll_parent(env,this) != Some(parent) {
            if started { return; }
            end_button_pan(env,this,touches,event,true);
        } else {
        let current: CGPoint = msg![env; touch locationInView:parent];
        let delta = ((current.x-anchor.x).abs(),(current.y-anchor.y).abs());
        let bounds: CGRect = msg![env; parent bounds];
        let size: CGSize = msg![env; parent contentSize];
        let eligible = (size.height>bounds.size.height && delta.1>delta.0 && delta.1>=10.)
            || (size.width>bounds.size.width && delta.0>delta.1 && delta.0>=10.);
        let enabled:bool = msg![env; parent isScrollEnabled];
        let can_cancel:bool = msg![env; parent canCancelContentTouches];
        let delays:bool = msg![env; parent delaysContentTouches];
        if started || (eligible && enabled && can_cancel && delays) {
            if !started {
                let host = env.objc.borrow_mut::<UIControlHostObject>(this);
                host.pan_started=true;
                host.tracking=false;
                ()=msg![env;this cancelTrackingWithEvent:event];
                ()=msg![env;this setHighlighted:false];
                send_actions(env,this,event,1<<8);
            }
            if env.objc.borrow::<UIControlHostObject>(this).tracked_touch==touch
                && scroll_parent(env,this)==Some(parent) {
                ()=msg![env;parent touchesMoved:touches withEvent:event];
            }
            return;
        }
    }
    }
    if !msg![env; this continueTrackingWithTouch:touch withEvent:event] {
        end_button_pan(env,this,touches,event,true);
        release(env, tracked_touch);
        env.objc.borrow_mut::<UIControlHostObject>(this).tracked_touch = nil;
        env.objc.borrow_mut::<UIControlHostObject>(this).tracking = false;
        () = msg![env; this setHighlighted:false];
    }

    let old_pos: CGPoint = msg![env; touch previousLocationInView:this];
    let new_pos: CGPoint = msg![env; touch locationInView:this];
    let was_inside = msg![env; this pointInside:old_pos withEvent:event];
    let is_inside = msg![env; this pointInside:new_pos withEvent:event];

    // TODO: unclear if this is meant to be affected by tracking
    send_actions(env, this, event, match (was_inside, is_inside) {
        (true, true) => UIControlEventTouchDragInside,
        (false, false) => UIControlEventTouchDragOutside,
        (false, true) => UIControlEventTouchDragEnter,
        (true, false) => UIControlEventTouchDragExit,
    });
}
- (())touchesCancelled:(id)touches withEvent:(id)event {
    let tracked = env.objc.borrow::<UIControlHostObject>(this).tracked_touch;
    if tracked == nil { return; }
    if touches != nil {
        let contains: bool = msg![env; touches containsObject:tracked];
        if !contains { return; }
    }
    if end_button_pan(env, this, touches, event, true) { return; }
    let host = env.objc.borrow_mut::<UIControlHostObject>(this);
    host.tracked_touch = nil;
    host.tracking = false;
    () = msg![env; this cancelTrackingWithEvent:event];
    () = msg![env; this setHighlighted:false];
    send_actions(env,this,event,1<<8);
    release(env,tracked);
}
- (())touchesEnded:(id)touches // NSSet* of UITouch*
         withEvent:(id)event { // UIEvent*
    let touch: id = msg![env; touches anyObject];
    let tracked_touch = env.objc.borrow::<UIControlHostObject>(this).tracked_touch;
    if tracked_touch != touch {
        return;
    }
    if env.options.test_button_pan && end_button_pan(env,this,touches,event,false) {
        return;
    }
    () = msg![env; this endTrackingWithTouch:touch withEvent:event];
    release(env, tracked_touch);
    env.objc.borrow_mut::<UIControlHostObject>(this).tracked_touch = nil;
    () = msg![env; this setHighlighted:false];

    let new_pos: CGPoint = msg![env; touch locationInView:this];
    let is_inside = msg![env; this pointInside:new_pos withEvent:event];

    // TODO: unclear if this is meant to be affected by tracking
    send_actions(env, this, event, match is_inside {
        true => UIControlEventTouchUpInside,
        false => UIControlEventTouchUpOutside,
    });
}

- (())addTarget:(id)target
         action:(SEL)action
forControlEvents:(UIControlEvents)events {
    // The target is a *weak* reference. A nil target is meaningful: UIKit
    // resolves it through the current responder chain when the action fires.

    // The selector must be for a method with zero to two arguments
    let sel_str = action.as_str(&env.mem);
    let colon_count = sel_str.bytes().filter(|&b| b == b':').count();
    assert!([0, 1, 2].contains(&colon_count));

    env.objc.borrow_mut::<UIControlHostObject>(this).action_targets.push((target, action, events));
}

- (())removeTarget:(id)target
            action:(SEL)action
  forControlEvents:(UIControlEvents)events {
    // A missing target or action is a wildcard. Other event bits for the
    #[cfg(windows)]
    if env.options.display_trace && crate::phase1::automated() {
        static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 16 {
            log!("control26 remove target={target:?} action={action:?} events={events:#x}");
        }
    }
    // same registration remain active. Targets are weak, even on removal.
    if events == 0 {
        return;
    }
    let control = env.objc.borrow_mut::<UIControlHostObject>(this);
    control.action_targets.retain_mut(|(registered, selector, mask)| {
        if (target == nil || target == *registered)
            && (action.is_null() || action == *selector)
        {
            *mask &= !events;
            *mask != 0
        } else {
            true
        }
    });
}

- (())sendActionsForControlEvents:(UIControlEvents)events {
    // Programmatic action dispatch has no originating UIEvent. Deliver every
    // registered target whose event mask intersects the requested mask.
    send_actions(env, this, nil, events);
}

- (())sendAction:(SEL)action
              to:(id)target
        forEvent:(id)event { // UIEvent*
    dispatch_control_action(env, this, this, action, target, event);
}

// TODO: more triggers/targets/actions stuff

@end

};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{msg_class, Environment};

    #[test]
    fn phase28_touch_inside_tracks_geometry_independently_of_highlight() {
        use crate::frameworks::core_graphics::{CGRect,CGSize};
        use crate::frameworks::uikit::ui_touch::UITouchHostObject;
        let env = &mut Environment::new_fake_for_test_with_thread();
        env.bundle.set_fake_identity_for_test();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let win: id = msg_class![env; UIWindow new];
        let c: id = msg_class![env; UIControl new];
        let rect=CGRect{origin:CGPoint{x:10.,y:20.},size:CGSize{width:80.,height:40.}};
        () = msg![env; c setFrame:rect];
        () = msg![env; win addSubview:c];
        () = msg![env; c setHighlighted:true];
        let inside: bool = msg![env; c isTouchInside];
        assert!(!inside);
        let t: id = msg_class![env; UITouch new];
        retain(env,win);
        env.objc.borrow_mut::<UITouchHostObject>(t).window=win;
        let host=env.objc.borrow_mut::<UIControlHostObject>(c);
        host.tracking=true;
        host.tracked_touch=t;
        () = msg![env; c setHighlighted:false];
        for (x,expected) in [(30.,true),(110.,false),(25.,true)] {
            env.objc.borrow_mut::<UITouchHostObject>(t).location=CGPoint{x,y:30.};
            let inside: bool = msg![env; c isTouchInside];
            assert_eq!(inside,expected);
        }
        env.objc.borrow_mut::<UIControlHostObject>(c).tracking=false;
        let inside: bool = msg![env; c isTouchInside];
        assert!(!inside);
        () = msg![env; c removeFromSuperview];
        release(env,c);
        release(env,win);
        release(env,pool);
    }

    #[test]
    fn ui_control_alignment_defaults_and_round_trips() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;

        let control: id = msg_class![env; UIControl new];
        let horizontal: NSInteger = msg![env; control contentHorizontalAlignment];
        let vertical: NSInteger = msg![env; control contentVerticalAlignment];
        assert_eq!(horizontal, UIControlContentHorizontalAlignmentCenter);
        assert_eq!(vertical, UIControlContentVerticalAlignmentCenter);

        for value in 1..=3 {
            () = msg![env; control setContentHorizontalAlignment:value];
            let stored: NSInteger = msg![env; control contentHorizontalAlignment];
            assert_eq!(stored, value);
        }
        let vertical: NSInteger = msg![env; control contentVerticalAlignment];
        assert_eq!(vertical, UIControlContentVerticalAlignmentCenter);

        release(env, control);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn phase28_untargeted_control_sender_fallback_and_ancestor_precedence() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let parent: id = msg_class![env; UIView new];
        let button: id = msg_class![env; UIControl new];
        () = msg![env; parent addSubview:button];
        let clear = env.objc.register_host_selector("removeFromSuperview".to_owned(), &mut env.mem);
        () = msg![env; button sendAction:clear to:nil forEvent:nil];
        let ancestor: id = msg![env; button superview];
        assert_eq!(ancestor, parent);
        let action = env.objc.register_host_selector("cancelTrackingWithEvent:".to_owned(), &mut env.mem);
        assert_eq!(control_action_target(env, button, action, nil), button);
        assert_eq!(control_action_target(env, button, clear, nil), parent);
        assert_eq!(control_action_target(env, button, clear, button), button);
        release(env, button);
        release(env, parent);
        release(env, pool);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn phase26_remove_control_actions_masks_weak_targets_and_wildcards() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let button: id = msg_class![env; UIButton new];
        let parent: id = msg_class![env; UIView new];
        () = msg![env; parent addSubview:button];
        let first = env.objc.register_host_selector("removeFromSuperview".to_owned(), &mut env.mem);
        let second = env.objc.register_host_selector("setNeedsDisplay".to_owned(), &mut env.mem);
        let any = <SEL as crate::abi::GuestArg>::from_regs(&[0]);
        let both = UIControlEventTouchDown | UIControlEventTouchUpInside;
        let original = env.objc.get_refcount(parent).get();
        for (target, action) in [(button,first), (button,first), (parent,first), (parent,second), (nil,second)] {
            () = msg![env; button addTarget:target action:action forControlEvents:both];
        }
        () = msg![env; button removeTarget:button action:first forControlEvents:UIControlEventTouchUpInside];
        let remaining = env.objc.borrow::<UIControlHostObject>(button).action_targets.clone();
        assert_eq!(remaining, vec![
            (button,first,UIControlEventTouchDown), (button,first,UIControlEventTouchDown),
            (parent,first,both), (parent,second,both), (nil,second,both),
        ]);
        let all = UIControlEvents::MAX;
        () = msg![env; button removeTarget:parent action:any forControlEvents:all];
        assert_eq!(env.objc.get_refcount(parent).get(), original);
        () = msg![env; button removeTarget:nil action:second forControlEvents:all];
        let zero = 0u32;
        () = msg![env; button removeTarget:nil action:any forControlEvents:zero];
        () = msg![env; button sendActionsForControlEvents:UIControlEventTouchUpInside];
        let current: id = msg![env; button superview];
        assert_eq!(current, parent);
        () = msg![env; button sendActionsForControlEvents:UIControlEventTouchDown];
        let current: id = msg![env; button superview];
        assert_eq!(current, nil);
        () = msg![env; button removeTarget:nil action:any forControlEvents:all];
        () = msg![env; button removeTarget:nil action:any forControlEvents:all];
        assert!(env.objc.borrow::<UIControlHostObject>(button).action_targets.is_empty());
        release(env, button);
        release(env, parent);
        release(env, pool);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn development_255_send_actions_for_control_events_dispatches_matching_actions() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;

        let parent: id = msg_class![env; UIView new];
        let control: id = msg_class![env; UIControl new];
        () = msg![env; parent addSubview:control];
        let action = env
            .objc
            .register_host_selector("removeFromSuperview".to_owned(), &mut env.mem);
        () = msg![env; control addTarget:control
                            action:action
                  forControlEvents:UIControlEventTouchUpInside];
        let superview: id = msg![env; control superview];
        assert_eq!(superview, parent);

        () = msg![env; control sendActionsForControlEvents:UIControlEventTouchUpInside];
        let superview: id = msg![env; control superview];
        assert_eq!(superview, nil);

        release(env, control);
        release(env, parent);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }
}
