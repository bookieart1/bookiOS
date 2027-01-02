/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `UITouch`.

use super::ui_event;
use crate::frameworks::core_graphics::{CGPoint, CGRect};
use crate::frameworks::foundation::{NSInteger, NSTimeInterval, NSUInteger};
use crate::mem::MutVoidPtr;
use crate::objc::{
    autorelease, id, msg, msg_class, nil, objc_classes, release, retain, ClassExports, HostObject,
    NSZonePtr,
};
use crate::window::{Coords, Event, FingerId};
use crate::Environment;
use std::collections::hash_map::{Entry, HashMap};
use std::collections::HashSet;

pub type UITouchPhase = NSInteger;
pub const UITouchPhaseBegan: UITouchPhase = 0;
pub const UITouchPhaseMoved: UITouchPhase = 1;
pub const UITouchPhaseStationary: UITouchPhase = 2;
pub const UITouchPhaseEnded: UITouchPhase = 3;

#[derive(Default)]
pub struct State {
    pub(super) current_touches: HashMap<FingerId, id>,
    implode_coordinate_events: u8,
    holds: HoldTrace,
    last_sample: NSTimeInterval,
}

#[derive(Default)]
struct HoldTrace {
    started: u8,
    active: HashMap<id, Hold>,
}

struct Hold {
    sequence: u8,
    start: std::time::Instant,
    origin: (f32, f32),
    moves: u32,
    max_distance: f32,
}

impl HoldTrace {
    fn begin(&mut self, touch: id, point: (f32, f32)) -> Option<u8> {
        if self.started >= 64 { return None; }
        self.started += 1;
        self.active.insert(touch, Hold {
            sequence: self.started, start: std::time::Instant::now(),
            origin: point, moves: 0, max_distance: 0.0,
        });
        Some(self.started)
    }

    fn moved(&mut self, touch: id, point: (f32, f32)) {
        if let Some(hold) = self.active.get_mut(&touch) {
            hold.moves = hold.moves.saturating_add(1);
            let distance = (point.0 - hold.origin.0).hypot(point.1 - hold.origin.1);
            hold.max_distance = hold.max_distance.max(distance);
        }
    }
}

// Only log elapsed time, routing and movement size. No raw finger IDs,
// typed text, or absolute touch positions. Times refer to UIKit dispatch.
pub(crate) fn trace_delivery(env: &mut Environment, action: &str, touch: id, view: id, x: f32, y: f32) {
    if !env.options.display_trace { return; }
    let state = &mut env.framework_state.uikit.ui_touch;
    match action {
        "began-delivered" | "began-rejected-existing" | "began-rejected-exclusive" | "began-without-view" => {
            if let Some(seq) = state.holds.begin(touch, (x,y)) {
                let class = crate::objc::ObjC::try_read_isa(view, &env.mem)
                    .and_then(|c| env.objc.try_get_class_name(c)).unwrap_or("none");
                log!("touch-route seq={seq} action={action} target={class} active={} process_ms={:.1}",
                    state.current_touches.len(), crate::performance_process_elapsed_ms());
            }
        }
        "moved-delivered" | "moved-without-view" => state.holds.moved(touch, (x,y)),
        "ended-delivered" | "ended-without-view" => {
            if let Some(hold) = state.holds.active.remove(&touch) {
                log!("touch-route seq={} action={action} held_ms={} moves={} max_points={:.1} active={}",
                    hold.sequence, hold.start.elapsed().as_millis(), hold.moves, hold.max_distance,
                    state.current_touches.len());
            }
        }
        _ => {}
    }
}

#[test]
fn hold_trace_keeps_simultaneous_paths_separate_and_caps_output() {
    let mut trace = HoldTrace::default();
    let a = id::from_bits(1);
    let b = id::from_bits(2);
    assert_eq!(trace.begin(a, (1., 1.)), Some(1));
    assert_eq!(trace.begin(b, (8., 9.)), Some(2));
    trace.moved(a, (4., 5.));
    trace.moved(a, (1., 1.));
    assert_eq!(trace.active[&a].max_distance, 5.);
    assert_eq!(trace.active.remove(&b).unwrap().moves, 0);
    assert_eq!(trace.active.remove(&a).unwrap().moves, 2);
    for _ in 2..64 {
        assert!(trace.begin(a, (0., 0.)).is_some());
        trace.active.remove(&a);
    }
    assert_eq!(trace.begin(b, (0., 0.)), None);
    assert!(trace.active.is_empty());
}

pub(super) struct UITouchHostObject {
    /// Strong reference to the `UIView`
    pub(super) view: id,
    /// Strong reference to the `UIWindow`, used as a reference for co-ordinate
    /// space conversion
    pub(super) window: id,
    /// Relative to the screen
    pub(super) location: CGPoint,
    /// Relative to the screen
    previous_location: CGPoint,
    pub(super) timestamp: NSTimeInterval,
    pub(super) phase: UITouchPhase,
}
impl HostObject for UITouchHostObject {}

fn convert_touch_location(
    env: &mut Environment,
    screen_location: CGPoint,
    touch_window: id,
    target_view: id,
) -> (CGPoint, CGPoint) {
    let location_in_window: CGPoint =
        msg![env; touch_window convertPoint:screen_location fromWindow:nil];
    if target_view == nil {
        return (location_in_window, location_in_window);
    }

    // A touch keeps the window in which it began, while application code is
    // allowed to rearrange or detach views before the sequence finishes.  A
    // target that is still in that window can use the ordinary shared-tree
    // conversion.  Otherwise convert from the screen coordinate space: asking
    // CALayer to bridge two disconnected trees has no defined common ancestor
    // and must not be used as a substitute for UITouch's retained location.
    let target_window: id = msg![env; target_view window];
    let converted = if target_window == touch_window {
        msg![env; target_view convertPoint:location_in_window fromView:touch_window]
    } else {
        msg![env; target_view convertPoint:screen_location fromView:nil]
    };
    #[cfg(windows)]
    if env.options.display_trace && crate::phase1::automated() {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if N.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 48 {
            log!("touchspace28 screen={screen_location:?} window={location_in_window:?} target={target_view:?} local={converted:?}");
        }
    }
    (location_in_window, converted)
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation UITouch: NSObject

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::new(UITouchHostObject {
        view: nil,
        window: nil,
        location: CGPoint { x: 0.0, y: 0.0 },
        previous_location: CGPoint { x: 0.0, y: 0.0 },
        timestamp: 0.0,
        phase: UITouchPhaseBegan,
    });
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

- (())dealloc {
    let &mut UITouchHostObject { view, window, .. } = env.objc.borrow_mut(this);
    release(env, view);
    release(env, window);
    env.objc.dealloc_object(this, &mut env.mem)
}

- (id)gestureRecognizers {
    let view = env.objc.borrow::<UITouchHostObject>(this).view;
    super::ui_gesture_recognizer::recognizers_for_touch(env, view)
}

- (CGPoint)locationInView:(id)that_view { // UIView*
    let &UITouchHostObject { location, window, .. } = env.objc.borrow(this);
    let (location_in_window, converted) =
        convert_touch_location(env, location, window, that_view);
    if env.bundle.bundle_identifier_optional() == Some("com.iugo.Implode") {
        let sequence = {
            let state = &mut env.framework_state.uikit.ui_touch;
            if state.implode_coordinate_events >= 64 {
                return converted;
            }
            state.implode_coordinate_events += 1;
            state.implode_coordinate_events
        };
        let host = env.objc.borrow::<UITouchHostObject>(this);
        let target = host.view;
        let phase = host.phase;
        let timestamp = host.timestamp;
        let location = host.location;
        let previous_location = host.previous_location;
        let screen_x = location.x;
        let screen_y = location.y;
        let previous_x = previous_location.x;
        let previous_y = previous_location.y;
        let window_x = location_in_window.x;
        let window_y = location_in_window.y;
        let converted_x = converted.x;
        let converted_y = converted.y;
        log!(
            "Implode bounded touch-coordinate diagnostic: sequence={sequence} touch={this:?} view={that_view:?} target={:?} phase={} timestamp={:.6} screen=({:.3},{:.3}) previous=({:.3},{:.3}) window=({:.3},{:.3}) converted=({:.3},{:.3})",
            target,
            phase,
            timestamp,
            screen_x,
            screen_y,
            previous_x,
            previous_y,
            window_x,
            window_y,
            converted_x,
            converted_y
        );
    }
    converted
}
- (CGPoint)previousLocationInView:(id)that_view { // UIView*
    let &UITouchHostObject { previous_location, window, .. } = env.objc.borrow(this);
    convert_touch_location(env, previous_location, window, that_view).1
}

- (id)view {
    env.objc.borrow::<UITouchHostObject>(this).view
}

- (NSTimeInterval)timestamp {
    env.objc.borrow::<UITouchHostObject>(this).timestamp
}

- (NSUInteger)tapCount {
    1 // TODO: support double-taps etc
}

- (UITouchPhase)phase {
    env.objc.borrow::<UITouchHostObject>(this).phase
}

@end

};

/// [super::handle_events] will forward touch events to this function.
#[cfg(test)]
fn handle_event(env: &mut Environment, event: Event) {
    handle_sample(env, event, std::time::Instant::now());
}

pub(super) fn handle_sample(env: &mut Environment, event: Event, sampled: std::time::Instant) {
    // Use the same time base as NSProcessInfo.systemUptime. Keep all parts
    // of a mixed batch together, even across nested guest callbacks.
    let state = &mut env.framework_state.uikit.ui_touch;
    let timestamp = sampled.saturating_duration_since(env.startup_time)
        .as_secs_f64().max(state.last_sample);
    state.last_sample = timestamp;
    dispatch_sample(env, event, timestamp);
}

fn dispatch_sample(env: &mut Environment, event: Event, timestamp: NSTimeInterval) {
    // before processing anything, we mark all current touches as stationary
    let current_touches = &env.framework_state.uikit.ui_touch.current_touches;
    for &touch in (*current_touches).values() {
        env.objc.borrow_mut::<UITouchHostObject>(touch).phase = UITouchPhaseStationary;
    }
    match event {
        Event::TouchesDown(map) => handle_touches_down(env, map, timestamp),
        Event::TouchesMove(map) => handle_touches_move(env, map, timestamp),
        Event::TouchesUp(map) => handle_touches_up(env, map, timestamp),
        _ => unreachable!(),
    }
}

// Preserve changed subsets separately from allTouches (including stationary
// fingers). Each override gets one opportunity to forward the event to super.
fn route_changes(env: &mut Environment, event: id, groups: HashMap<id, id>, phase: UITouchPhase) {
    if groups.is_empty() { return; }
    for (view, touches) in groups {
        let touch: id = msg![env; touches anyObject];
        let window = env.objc.borrow::<UITouchHostObject>(touch).window;
        env.objc.borrow_mut::<ui_event::UIEventHostObject>(event)
            .delivery.push((window, view, touches, phase));
    }
    let app: id = msg_class![env; UIApplication sharedApplication];
    if app == nil {
        send_to_windows(env, event);
    } else {
        () = msg![env; app sendEvent:event];
    }
    env.objc.borrow_mut::<ui_event::UIEventHostObject>(event).delivery.clear();
}

pub(super) fn send_to_windows(env: &mut Environment, event: id) {
    if event == nil { return; }
    let mut windows = Vec::new();
    for &(window, ..) in &env.objc.borrow::<ui_event::UIEventHostObject>(event).delivery {
        if !windows.contains(&window) { windows.push(window); }
    }
    for window in windows {
        () = msg![env; window sendEvent:event];
    }
}

pub(super) fn send_to_views(env: &mut Environment, window: id, event: id) {
    if event == nil { return; }
    let changes = env.objc.borrow::<ui_event::UIEventHostObject>(event).delivery.clone();
    for (owner, view, touches, phase) in changes {
        if owner != window { continue; }
        super::ui_gesture_recognizer::process_touches(env, view, event, phase);
        if phase == UITouchPhaseBegan {
            () = msg![env; view touchesBegan:touches withEvent:event];
        } else if phase == UITouchPhaseMoved {
            () = msg![env; view touchesMoved:touches withEvent:event];
        } else if phase == UITouchPhaseEnded {
            () = msg![env; view touchesEnded:touches withEvent:event];
        }
    }
}

fn handle_touches_down(env: &mut Environment, map: HashMap<FingerId, Coords>, timestamp: NSTimeInterval) {
    // A repeated down is movement of the existing finger. Split before
    // allocating new UITouches so map iteration order cannot discard a
    // different finger that started in the same batch.
    let current = &env.framework_state.uikit.ui_touch.current_touches;
    if !current.is_empty() && map.keys().any(|finger| current.contains_key(finger)) {
        let (moves, starts): (HashMap<_, _>, HashMap<_, _>) =
            map.into_iter().partition(|(finger, _)| current.contains_key(finger));
        handle_touches_move(env, moves, timestamp);
        if !starts.is_empty() {
            dispatch_sample(env, Event::TouchesDown(starts), timestamp);
        }
        return;
    }

    // Capture a few frames after user interaction. This is a bounded,
    // subsystem-wide diagnostic used to correlate visible GL corruption with
    // the exact state transition that triggered it.
    env.framework_state
        .opengles
        .request_input_diagnostic_capture();
    env.framework_state
        .core_animation
        .request_input_diagnostic_capture();

    // UIKit creates and drains autorelease pools when handling events.
    let pool: id = msg_class![env; NSAutoreleasePool new];

    let touches: id = msg_class![env; NSMutableSet allocWithZone:(MutVoidPtr::null())];
    autorelease(env, touches);

    for (finger_id, coords) in map {
        log_dbg!("Finger {:?} touch down: {:?}", finger_id, coords);

        let location = CGPoint {
            x: coords.0,
            y: coords.1,
        };

        // TODO: is this the correct state of the UITouch and UIEvent during
        //       hit testing?

        let new_touch: id = msg_class![env; UITouch alloc];
        *env.objc.borrow_mut(new_touch) = UITouchHostObject {
            view: nil,
            window: nil,
            location,
            previous_location: location,
            timestamp,
            phase: UITouchPhaseBegan,
        };
        autorelease(env, new_touch);

        let _: () = msg![env; touches addObject:new_touch];

        let _ = &env
            .framework_state
            .uikit
            .ui_touch
            .current_touches
            .insert(finger_id, new_touch);
        retain(env, new_touch);
    }

    let all_touches: id = msg_class![env; NSMutableSet allocWithZone:(MutVoidPtr::null())];
    autorelease(env, all_touches);
    for &touch in env
        .framework_state
        .uikit
        .ui_touch
        .current_touches
        .clone()
        .values()
    {
        let _: () = msg![env; all_touches addObject:touch];
    }

    let event = ui_event::new_event(env, all_touches, timestamp);
    autorelease(env, event);

    // views with existing touches (see isMultipleTouchEnabled check below)
    let views_with_existing_touches: HashSet<id> = env
        .framework_state
        .uikit
        .ui_touch
        .current_touches
        .values()
        .map(|&touch| env.objc.borrow::<UITouchHostObject>(touch).view)
        .collect();

    // view to set of touches for this view
    let mut view_touches: HashMap<id, id> = HashMap::new();

    let touches_arr: id = msg![env; touches allObjects];
    let touches_count: NSUInteger = msg![env; touches_arr count];
    for i in 0..touches_count {
        let touch: id = msg![env; touches_arr objectAtIndex:i];
        let &UITouchHostObject { location, .. } = env.objc.borrow(touch);

        // Assumes the windows in the list are ordered back-to-front.
        // TODO: this may not be correct once we support windowLevel.
        let windows = env.framework_state.uikit.ui_view.ui_window.windows.clone();
        let Some((window, location_in_window)) = windows.into_iter().rev().find_map(|window| {
            // Hidden windows don't get touches.
            if msg![env; window isHidden] {
                return None;
            }
            let location_in_window: CGPoint =
                msg![env; window convertPoint:location fromWindow:nil];
            if msg![env; window pointInside:location_in_window withEvent:event] {
                Some((window, location_in_window))
            } else {
                None
            }
        }) else {
            log!(
                "Couldn't find a window for touch at {:?}, discarding",
                location,
            );
            continue;
        };

        let view: id = msg![env; window hitTest:location_in_window withEvent:event];
        #[cfg(windows)]
        if crate::phase1::automated() && view != nil {
            let class = crate::objc::ObjC::read_isa(view, &env.mem);
            log!("replay hit {} at {:?}", env.objc.get_class_name(class), location_in_window);
            if env.options.display_trace {
                // A transient overlay can appear between presentation milestones.
                thread_local! { static SAMPLES: std::cell::Cell<u16> = const {std::cell::Cell::new(0)}; }
                SAMPLES.with(|n| {
                    if n.get()<5 {
                        n.set(n.get()+1);
                        log!("Touch layer sample {}",n.get());
                        crate::frameworks::core_animation::ca_eagl_layer::audit_layers(env,0);
                    }
                });
            }
            if view == window || env.objc.get_class_name(class) == "UIView" {
                crate::frameworks::uikit::ui_view::log_bounded_view_hierarchy(env, "p28-replay");
            }
        }
        let responder = env.framework_state.uikit.ui_responder.first_responder;
        if env.window.is_some() && (env.options.display_trace || responder != nil) {
            let field = responder.to_bits();
            let target = view.to_bits();
            let recover = view != nil && responder != nil
                && super::ui_view::ui_control::ui_text_field::owns_editing_session(env, responder);
            env.on_parent_stack_in_coroutine(move |w, opts| {
                if opts.display_trace { w.trace_text_focus("down", field, target); }
                if recover { w.recover_text_input_on_touch(field, target); }
            });
        }
        if view == nil {
            trace_delivery(env, "began-without-view", touch, nil, location.x, location.y);
            log!(
                "Couldn't find a view for touch at {:?} in window {:?}, discarding",
                location_in_window,
                window,
            );
            continue;
        } else {
            log_dbg!(
                "Found view {:?} ({}) with frame {:?} for touch at {:?} in window {:?}",
                view,
                {
                    let class: crate::objc::Class = msg![env; view class];
                    env.objc.get_class_name(class).to_owned()
                },
                {
                    let f: CGRect = msg![env; view frame];
                    f
                },
                location_in_window,
                window,
            );
        }

        // Exclusive tracking belongs to one view within its window. A
        // second finger on that view still follows its own multitouch policy.
        let conflicts = env.framework_state.uikit.ui_touch.current_touches.values().any(|&other| {
            let held = env.objc.borrow::<UITouchHostObject>(other);
            held.view != nil && held.view != view && held.window == window
                && (env.objc.borrow::<super::ui_view::UIViewHostObject>(held.view).exclusive_touch
                    || env.objc.borrow::<super::ui_view::UIViewHostObject>(view).exclusive_touch)
        });
        if conflicts {
            env.diagnostic_touch_event(
                "began-rejected-exclusive",
                touch,
                view,
                env.framework_state.uikit.ui_touch.current_touches.len(),
                location.x,
                location.y,
            );
            continue;
        }

        let is_multi_touch_enabled: bool = msg![env; view isMultipleTouchEnabled];
        let gesture_requires_multi =
            super::ui_gesture_recognizer::view_requires_multiple_touches(env, view);
        if !is_multi_touch_enabled && !gesture_requires_multi {
            // When a view has multi-touch disabled, it can only have one active
            // touch at once. So, we can only report a new touch to the view if
            // there are no other touches currently associated with it, and if
            // there are multiple new touches for this view, we can only report
            // one of them.
            let view_has_other_new_touches = view_touches.contains_key(&view);
            let view_has_existing_touches = views_with_existing_touches.contains(&view);
            if view_has_other_new_touches || view_has_existing_touches {
                env.diagnostic_touch_event(
                    "began-rejected-existing",
                    touch,
                    view,
                    env.framework_state.uikit.ui_touch.current_touches.len(),
                    location.x,
                    location.y,
                );
                log!(
                    "Ignoring new touch {:?} for view {:?}, !isMultipleTouchEnabled",
                    touch,
                    view
                );
                // The touch will continue to be tracked until it ends, but the
                // view will be nil, so messages sent to it will be ignored.
                // TODO: Figure out if/how these should be delivered elsewhere
                //       in the responder chain.
                // FIXME: The fact the view is nil might be observed via
                //        touchesForView:nil or allTouches on UIEvent.
                //        This might cause problems. What does the real OS do?
                //        Does this need to be prevented?
                continue;
            }
        }

        // Only create the set after the isMultipleTouchEnabled checks so we
        // won't end up with an empty set.
        if let Entry::Vacant(e) = view_touches.entry(view) {
            let touches: id = msg_class![env; NSMutableSet allocWithZone:(MutVoidPtr::null())];
            autorelease(env, touches);
            e.insert(touches);
        }
        let touches: id = *view_touches.get(&view).unwrap();
        let _: () = msg![env; touches addObject:touch];

        retain(env, view);
        retain(env, window);
        {
            let new_touch = env.objc.borrow_mut::<UITouchHostObject>(touch);
            new_touch.view = view;
            new_touch.window = window;
        }
        env.diagnostic_touch_event(
            "began-delivered",
            touch,
            view,
            env.framework_state.uikit.ui_touch.current_touches.len(),
            location.x,
            location.y,
        );
    }

    route_changes(env, event, view_touches, UITouchPhaseBegan);
    release(env, pool);
}

fn handle_touches_move(env: &mut Environment, map: HashMap<FingerId, Coords>, timestamp: NSTimeInterval) {
    let pool: id = msg_class![env; NSAutoreleasePool new];

    let touches: id = msg_class![env; NSMutableSet allocWithZone:(MutVoidPtr::null())];
    autorelease(env, touches);

    // view to set of touches for this view
    let mut view_touches: HashMap<id, id> = HashMap::new();

    for (finger_id, coords) in map {
        let Some(&touch) = env
            .framework_state
            .uikit
            .ui_touch
            .current_touches
            .get(&finger_id)
        else {
            log!(
                "Warning: Finger {:?} touch move event received but no current touch, ignoring.",
                finger_id
            );
            continue;
        };

        let location = CGPoint {
            x: coords.0,
            y: coords.1,
        };

        let view = env.objc.borrow::<UITouchHostObject>(touch).view;
        let host_object = env.objc.borrow_mut::<UITouchHostObject>(touch);

        if host_object.location == location {
            continue;
        }

        log_dbg!("Finger {:?} touch move: {:?}", finger_id, coords);

        host_object.previous_location = host_object.location;
        host_object.location = location;
        host_object.timestamp = timestamp;
        assert_eq!(host_object.phase, UITouchPhaseStationary);
        host_object.phase = UITouchPhaseMoved;

        let _: () = msg![env; touches addObject:touch];

        // A touch that hit no view remains tracked until it ends, but UIKit
        // has no responder or gesture recognizer to deliver it to.
        if view == nil {
            env.diagnostic_touch_event(
                "moved-without-view",
                touch,
                nil,
                env.framework_state.uikit.ui_touch.current_touches.len(),
                location.x,
                location.y,
            );
            continue;
        }

        env.diagnostic_touch_event(
            "moved-delivered",
            touch,
            view,
            env.framework_state.uikit.ui_touch.current_touches.len(),
            location.x,
            location.y,
        );

        if let Entry::Vacant(e) = view_touches.entry(view) {
            let touches: id = msg_class![env; NSMutableSet allocWithZone:(MutVoidPtr::null())];
            autorelease(env, touches);
            e.insert(touches);
        }
        let touches: id = *view_touches.get(&view).unwrap();
        let _: () = msg![env; touches addObject:touch];
    }

    let all_touches: id = msg_class![env; NSMutableSet allocWithZone:(MutVoidPtr::null())];
    autorelease(env, all_touches);
    for &touch in env
        .framework_state
        .uikit
        .ui_touch
        .current_touches
        .clone()
        .values()
    {
        let _: () = msg![env; all_touches addObject:touch];
    }

    let event = ui_event::new_event(env, all_touches, timestamp);
    autorelease(env, event);

    route_changes(env, event, view_touches, UITouchPhaseMoved);
    release(env, pool);
}

fn handle_touches_up(env: &mut Environment, map: HashMap<FingerId, Coords>, timestamp: NSTimeInterval) {
    let pool: id = msg_class![env; NSAutoreleasePool new];

    let touches: id = msg_class![env; NSMutableSet allocWithZone:(MutVoidPtr::null())];
    autorelease(env, touches);

    // We need to construct all touches set _BEFORE_ removing touches!
    // (as removed one are reported as the part of the event)
    let all_touches: id = msg_class![env; NSMutableSet allocWithZone:(MutVoidPtr::null())];
    autorelease(env, all_touches);
    for &touch in env
        .framework_state
        .uikit
        .ui_touch
        .current_touches
        .clone()
        .values()
    {
        let _: () = msg![env; all_touches addObject:touch];
    }

    // view to set of touches for this view
    let mut view_touches: HashMap<id, id> = HashMap::new();

    for (finger_id, coords) in map {
        let Some(&touch) = env
            .framework_state
            .uikit
            .ui_touch
            .current_touches
            .get(&finger_id)
        else {
            log!(
                "Warning: Finger {:?} touch up event received but no current touch, ignoring.",
                finger_id
            );
            continue;
        };

        log_dbg!("Finger {:?} touch up: {:?}", finger_id, coords);

        let location = CGPoint {
            x: coords.0,
            y: coords.1,
        };

        let view = env.objc.borrow::<UITouchHostObject>(touch).view;
        let host_object = env.objc.borrow_mut::<UITouchHostObject>(touch);
        host_object.previous_location = host_object.location;
        host_object.location = location;
        host_object.timestamp = timestamp;
        assert_eq!(host_object.phase, UITouchPhaseStationary);
        host_object.phase = UITouchPhaseEnded;

        let _: () = msg![env; touches addObject:touch];

        if view != nil {
            if let Entry::Vacant(e) = view_touches.entry(view) {
                let touches: id = msg_class![env; NSMutableSet allocWithZone:(MutVoidPtr::null())];
                autorelease(env, touches);
                e.insert(touches);
            }
            let touches: id = *view_touches.get(&view).unwrap();
            let _: () = msg![env; touches addObject:touch];
        }

        let _ = &env
            .framework_state
            .uikit
            .ui_touch
            .current_touches
            .remove(&finger_id);
        env.diagnostic_touch_event(
            if view == nil {
                "ended-without-view"
            } else {
                "ended-delivered"
            },
            touch,
            view,
            env.framework_state.uikit.ui_touch.current_touches.len(),
            location.x,
            location.y,
        );
        release(env, touch); // only owner now should be the NSSet
    }

    let event = ui_event::new_event(env, all_touches, timestamp);
    autorelease(env, event);

    route_changes(env, event, view_touches, UITouchPhaseEnded);
    release(env, pool);
}

#[cfg(test)]
mod development_256_tests {
    use super::*;
    use crate::frameworks::core_graphics::CGSize;

    #[test]
    fn gesture_recognizers_follow_touch_target_and_enabled_ancestors() {
        let mut env = crate::Environment::new_fake_for_test_with_thread();
        env.bundle.set_fake_identity_for_test();
        let env = &mut env;
        let stack = env.mem.alloc(0x10000).cast::<u8>();
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = (stack + 0x10000).to_bits();
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let parent: id = msg_class![env; UIView new];
        let child: id = msg_class![env; UIView new];
        () = msg![env; parent addSubview:child];
        let touch: id = msg_class![env; UITouch alloc];
        retain(env, child);
        env.objc.borrow_mut::<UITouchHostObject>(touch).view = child;
        let none: id = msg![env; touch gestureRecognizers];
        assert_eq!(none, nil);
        let tap: id = msg_class![env; UITapGestureRecognizer new];
        let pan: id = msg_class![env; UIPanGestureRecognizer new];
        () = msg![env; parent addGestureRecognizer:tap];
        () = msg![env; child addGestureRecognizer:pan];
        let both: id = msg![env; touch gestureRecognizers];
        let count: u32 = msg![env; both count];
        assert_eq!(count, 2);
        () = msg![env; pan setEnabled:false];
        let active: id = msg![env; touch gestureRecognizers];
        let count: u32 = msg![env; active count];
        let first: id = msg![env; active objectAtIndex:0u32];
        assert_eq!((count, first), (1, tap));
        for object in [touch, tap, pan, child, parent] {
            release(env, object);
        }
        () = msg![env; pool drain];
    }

    #[test]
    fn development_256_uitouch_converts_locations_after_target_view_is_detached() {
        let mut env = crate::Environment::new_fake_for_test_with_thread();
        env.bundle.set_fake_identity_for_test();
        let env = &mut env;
        let stack = env.mem.alloc(0x1000).cast::<u8>();
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = (stack + 0x1000).to_bits();

        let window_frame = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize {
                width: 320.0,
                height: 480.0,
            },
        };
        let view_frame = CGRect {
            origin: CGPoint { x: 10.0, y: 20.0 },
            size: CGSize {
                width: 100.0,
                height: 100.0,
            },
        };
        let window: id = msg_class![env; UIWindow alloc];
        let window: id = msg![env; window initWithFrame:window_frame];
        let view: id = msg_class![env; UIView alloc];
        let view: id = msg![env; view initWithFrame:view_frame];
        () = msg![env; window addSubview:view];

        let touch: id = msg_class![env; UITouch alloc];
        retain(env, window);
        retain(env, view);
        *env.objc.borrow_mut::<UITouchHostObject>(touch) = UITouchHostObject {
            view,
            window,
            location: CGPoint { x: 25.0, y: 36.0 },
            previous_location: CGPoint { x: 24.0, y: 34.0 },
            timestamp: 1.0,
            phase: UITouchPhaseEnded,
        };

        () = msg![env; view removeFromSuperview];
        let detached_window: id = msg![env; view window];
        assert_eq!(detached_window, nil);
        let current: CGPoint = msg![env; touch locationInView:view];
        let previous: CGPoint = msg![env; touch previousLocationInView:view];
        assert_eq!(current, CGPoint { x: 15.0, y: 16.0 });
        assert_eq!(previous, CGPoint { x: 14.0, y: 14.0 });

        release(env, touch);
        release(env, view);
        release(env, window);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack.cast());
    }
}

#[cfg(test)]
mod phase1_ownership {
    use super::*;
    use crate::frameworks::core_graphics::CGSize;

    fn setup() -> (Environment,id,id) {
        let mut e=Environment::new_fake_for_test_with_thread();
        e.bundle.set_fake_identity_for_test();
        let env=&mut e;
        let stack=env.mem.alloc(0x4000).cast::<u8>();
        env.cpu.regs_mut()[crate::cpu::Cpu::SP]=(stack+0x4000).to_bits();
        let _:id=msg_class![env; NSAutoreleasePool new];
        let rect=CGRect{origin:CGPoint{x:0., y:0.},size:CGSize{width:320.,height:480.}};
        let w:id=msg_class![env; UIWindow alloc];
        let w:id=msg![env; w initWithFrame:rect];
        let v:id=msg_class![env; UIView alloc];
        let v:id=msg![env; v initWithFrame:rect];
        ()=msg![env; v setMultipleTouchEnabled:true];
        ()=msg![env; w addSubview:v];
        ()=msg![env; w setHidden:false];
        (e,w,v)
    }
    fn depth(env:&mut Environment)->usize{
        crate::frameworks::foundation::ns_autorelease_pool::phase1_depth(env)
    }
    #[test]
    fn touch_pan_velocity_and_translation_follow_the_same_rotated_axes() {
        use crate::frameworks::core_graphics::cg_affine_transform::CGAffineTransform;
        let (mut e, _, v) = setup();
        let env = &mut e;
        let pan: id = msg_class![env; UIPanGestureRecognizer new];
        () = msg![env; v addGestureRecognizer:pan];
        let rotation = CGAffineTransform { a:0., b:1., c:-1., d:0., tx:5., ty:10. };
        () = msg![env; v setTransform:rotation];
        let at = |x| HashMap::from([(FingerId::Touch(9), (x,240.))]);
        handle_event(env, Event::TouchesDown(at(160.)));
        handle_event(env, Event::TouchesMove(at(192.)));
        let screen: CGPoint = msg![env; pan velocityInView:nil];
        let local: CGPoint = msg![env; pan velocityInView:v];
        let delta: CGPoint = msg![env; pan translationInView:v];
        assert!(screen.x > 0. && screen.y == 0.);
        assert_eq!(delta, CGPoint { x:0., y:-32. });
        assert!(local.x.abs() < 0.001 && (local.y + screen.x).abs() < screen.x * 0.0001);
        handle_event(env, Event::TouchesUp(at(192.)));
        release(env, pan);
    }

    #[test]
    fn touch_pinch_velocity_uses_moving_sample_in_either_order() {
        let (mut e, _, v) = setup();
        let env = &mut e;
        let pinch: id = msg_class![env; UIPinchGestureRecognizer new];
        () = msg![env; v addGestureRecognizer:pinch];
        let a = FingerId::Touch(17);
        let b = FingerId::Touch(21);
        handle_event(env, Event::TouchesDown(HashMap::from([(a,(80.,100.)),(b,(160.,100.))])));
        for (finger,x) in [(b,200.),(a,40.)] {
            handle_event(env, Event::TouchesMove(HashMap::from([(finger,(x,100.))])));
            let velocity: f32 = msg![env; pinch velocity];
            assert!(velocity.is_finite() && velocity > 0.);
        }
        handle_event(env, Event::TouchesUp(HashMap::from([(a,(40.,100.)),(b,(200.,100.))])));
        release(env, pinch);
    }

    #[test]
    fn phase14_reordered_target_stays_live_until_retained_event_dies() {
        let (mut e, w, v) = setup();
        let env = &mut e;
        let finger = FingerId::Touch(12);
        let at = |x| HashMap::from([(finger, (x, 35.0))]);
        () = msg![env; v setTag:42i32];
        // Assign after attachment so re-adding enters the controller reorder path.
        let vc: id = msg_class![env; UIViewController new];
        () = msg![env; vc setView:v];
        let start = env.objc.get_refcount(v).get();
        let inner: id = msg_class![env; NSAutoreleasePool new];
        handle_event(env, Event::TouchesDown(at(25.0)));
        let touch = env.framework_state.uikit.ui_touch.current_touches[&finger];
        let set: id = msg_class![env; NSMutableSet new];
        () = msg![env; set addObject:touch];
        let sample: NSTimeInterval = msg![env; touch timestamp];
        let event = ui_event::new_event(env, set, sample);
        release(env, set);
        () = msg![env; w addSubview:v];
        let found: id = msg![env; w viewWithTag:42i32];
        assert_eq!(found, v);
        handle_event(env, Event::TouchesMove(at(105.0)));
        assert_eq!(env.framework_state.uikit.ui_touch.current_touches[&finger], touch);
        let original: NSTimeInterval = msg![env; event timestamp];
        assert_eq!(original, sample);
        let point: CGPoint = msg![env; touch locationInView:v];
        assert_eq!(point, CGPoint { x: 105.0, y: 35.0 });
        handle_event(env, Event::TouchesUp(at(105.0)));
        let subset: id = msg![env; event touchesForView:v];
        let count: NSUInteger = msg![env; subset count];
        assert_eq!(count, 1);
        release(env, inner);
        assert_eq!(env.objc.borrow::<UITouchHostObject>(touch).view, v);
        assert!(env.framework_state.uikit.ui_touch.current_touches.is_empty());
        release(env, event);
        assert!(env.objc.get_host_object(touch).is_none());
        assert_eq!(env.objc.get_refcount(v).get(), start);
        release(env, vc);
    }

    #[test]
    fn phase1_duplicate_down_balances_pool(){
        let (mut e,_,_)=setup();
        let down=||Event::TouchesDown(HashMap::from([(FingerId::Mouse,(20.,30.))]));
        handle_event(&mut e,down());
        let n=depth(&mut e);
        handle_event(&mut e,down());
        assert_eq!(depth(&mut e),n);
    }
    #[test]
    fn phase1_retained_event_owns_until_final_release(){
        let(mut e,_,v)=setup();
        let env=&mut e;
        let pool:id=msg_class![env; NSAutoreleasePool new];
        let touch:id=msg_class![env; UITouch alloc];
        retain(env,v);
        env.objc.borrow_mut::<UITouchHostObject>(touch).view=v;
        let set:id=msg_class![env; NSMutableSet new];
        ()=msg![env;set addObject:touch];
        let event=ui_event::new_event(env,set,12.375);
        let time: NSTimeInterval = msg![env; event timestamp];
        assert_eq!(time, 12.375);
        release(env,set);
        let subset:id=msg![env;event touchesForView:v];
        let count:NSUInteger=msg![env;subset count];
        assert_eq!(count,1);
        retain(env,event);
        autorelease(env,event);
        release(env,pool);
        assert_eq!(env.objc.get_refcount(touch).get(),2);
        let live:id=msg![env;event allTouches];
        assert_eq!(live,set);
        release(env,event);
        assert!(env.objc.get_host_object(event).is_none());
        assert_eq!(env.objc.get_refcount(touch).get(),1);
        release(env,touch);
    }
    #[test]
    fn phase28_button_pan_cannot_jump_between_scroll_views() {
        let (mut e,_,root) = setup();
        let env=&mut e;
        assert!(env.options.test_button_pan);
        let one:id=msg_class![env;UIScrollView new];
        let two:id=msg_class![env;UIScrollView new];
        let button:id=msg_class![env;UIButton new];
        let frame=CGRect{origin:CGPoint::default(),size:CGSize{width:200.,height:100.}};
        for scroll in [two,one] {
            ()=msg![env;scroll setFrame:frame];
            ()=msg![env;root addSubview:scroll];
            ()=msg![env;scroll setContentSize:(CGSize{width:200.,height:360.})];
        }
        ()=msg![env;button setFrame:frame];
        ()=msg![env;one addSubview:button];
        let refs=env.objc.get_refcount(one);
        let at=|y|HashMap::from([(FingerId::Touch(7),(80.,y))]);
        handle_event(env,Event::TouchesDown(at(80.)));
        handle_event(env,Event::TouchesMove(at(60.)));
        let dragging:bool=msg![env;one isDragging];
        assert!(dragging);
        ()=msg![env;two addSubview:button];
        handle_event(env,Event::TouchesMove(at(40.)));
        handle_event(env,Event::TouchesUp(at(40.)));
        for scroll in [one,two] {
            let moving:bool=msg![env;scroll isDragging];
            assert!(!moving);
        }
        let offset:CGPoint=msg![env;two contentOffset];
        assert_eq!(offset,CGPoint::default());
        assert_eq!(env.objc.get_refcount(one),refs);
        release(env,button);
        for scroll in [one,two] {
            ()=msg![env;scroll removeFromSuperview];
            release(env,scroll);
            assert!(env.objc.get_host_object(scroll).is_none());
        }
    }

    #[test]
    fn phase28_button_cancel_releases_scroll_and_suppresses_late_tap() {
        for distance in [2., 30.] {
            let (mut e,_,root) = setup();
            let env = &mut e;
            let scroll: id = msg_class![env; UIScrollView new];
            let button: id = msg_class![env; UIButton new];
            let marker: id = msg_class![env; UIView new];
            let frame = CGRect { origin: CGPoint::default(), size: CGSize { width:200.,height:100. } };
            () = msg![env; scroll setFrame:frame];
            () = msg![env; button setFrame:frame];
            () = msg![env; root addSubview:marker];
            () = msg![env; root addSubview:scroll];
            () = msg![env; scroll addSubview:button];
            () = msg![env; scroll setContentSize:(CGSize { width:200.,height:240. })];
            let action=env.objc.register_host_selector("removeFromSuperview".into(), &mut env.mem);
            ()=msg![env;button addTarget:marker action:action forControlEvents:(1u32 << 6)];
            let refs=env.objc.get_refcount(scroll);
            let at=|y|HashMap::from([(FingerId::Touch(6),(85.,y))]);
            handle_event(env,Event::TouchesDown(at(80.)));
            handle_event(env,Event::TouchesMove(at(80.-distance)));
            ()=msg![env;button touchesCancelled:nil withEvent:nil];
            handle_event(env,Event::TouchesUp(at(80.-distance)));
            let dragging:bool=msg![env;scroll isDragging];
            let owner:id=msg![env;marker superview];
            assert!(!dragging);
            assert_eq!(owner,root);
            assert_eq!(env.objc.get_refcount(scroll),refs);
            ()=msg![env;scroll removeFromSuperview];
            ()=msg![env;marker removeFromSuperview];
            for v in [button,scroll,marker] { release(env,v); }
        }
    }

    #[test]
    fn phase28_button_drag_scrolls_without_changing_the_original_hit_view() {
        for (enabled, cancel, delayed, distance, expect_pan) in [
            (true,true,true,30.,true),
            (true,true,true,2.,false),
            (true,false,true,30.,false),
            (true,true,false,30.,false),
            (false,true,true,30.,false),
        ] {
            let (mut e,_,root) = setup();
            let env = &mut e;
            assert!(env.options.test_button_pan);
            let scroll: id = msg_class![env; UIScrollView new];
            let button: id = msg_class![env; UIButton new];
            let frame = CGRect { origin: CGPoint::default(), size: CGSize { width:200.,height:100. } };
            () = msg![env; scroll setFrame:frame];
            () = msg![env; button setFrame:frame];
            () = msg![env; root addSubview:scroll];
            () = msg![env; scroll addSubview:button];
            () = msg![env; scroll setContentSize:(CGSize { width:200.,height:240. })];
            () = msg![env; scroll setScrollEnabled:enabled];
            () = msg![env; scroll setCanCancelContentTouches:cancel];
            () = msg![env; scroll setDelaysContentTouches:delayed];
            let marker:id=msg_class![env;UIView new];
            ()=msg![env;root addSubview:marker];
            let action=env.objc.register_host_selector("removeFromSuperview".into(), &mut env.mem);
            ()=msg![env;button addTarget:marker action:action forControlEvents:(1u32 << 6)];
            let f=FingerId::Touch(6);
            let at=|y|HashMap::from([(f,(85.,y))]);
            handle_event(env,Event::TouchesDown(at(80.)));
            let touch=env.framework_state.uikit.ui_touch.current_touches[&f];
            handle_event(env,Event::TouchesMove(at(80.-distance)));
            let offset:CGPoint=msg![env; scroll contentOffset];
            let tracking:bool=msg![env;button tracking];
            let dragging:bool=msg![env;scroll isDragging];
            assert_eq!(env.objc.borrow::<UITouchHostObject>(touch).view,button);
            assert_eq!(tracking,!expect_pan);
            assert_eq!(dragging,expect_pan);
            assert_eq!({offset.y},if expect_pan {distance}else{0.});
            handle_event(env,Event::TouchesUp(at(80.-distance)));
            let dragging:bool=msg![env;scroll isDragging];
            assert!(!dragging);
            let owner:id=msg![env; marker superview];
            assert_eq!(owner,if expect_pan {root}else{nil});
            ()=msg![env; marker removeFromSuperview];
            release(env,marker);
            assert!(env.objc.get_host_object(touch).is_none());
            () = msg![env; scroll removeFromSuperview];
            release(env,button);
            release(env,scroll);
        }
    }

    #[test]
    fn exclusive_touch_keeps_ownership_until_release() {
        let (mut e, w, v) = setup();
        let env = &mut e;
        let rect = CGRect {
            origin: CGPoint { x: 160., y: 0. },
            size: CGSize { width: 160., height: 480. },
        };
        let other: id = msg_class![env; UIView alloc];
        let other: id = msg![env; other initWithFrame:rect];
        () = msg![env; w addSubview:other];
        env.options.display_trace = true;
        let enabled: bool = msg![env; v isExclusiveTouch];
        assert!(!enabled);
        let at = |i, x| HashMap::from([(FingerId::Touch(i), (x, 40.))]);
        let owner = |env: &Environment, i| {
            let t = env.framework_state.uikit.ui_touch.current_touches[&FingerId::Touch(i)];
            env.objc.borrow::<UITouchHostObject>(t).view
        };
        for exclusive in [true, false] {
            () = msg![env; v setExclusiveTouch:exclusive];
            handle_event(env, Event::TouchesDown(at(1, 25.)));
            handle_event(env, Event::TouchesDown(at(2, 200.)));
            handle_event(env, Event::TouchesDown(at(3, 30.)));
            assert_eq!(owner(env, 1), v);
            assert_eq!(owner(env, 2), if exclusive { nil } else { other });
            assert_eq!(owner(env, 3), v);
            handle_event(env, Event::TouchesUp(at(1, 25.)));
            handle_event(env, Event::TouchesUp(at(3, 30.)));
            assert_eq!(owner(env, 2), if exclusive { nil } else { other });
            handle_event(env, Event::TouchesUp(at(2, 200.)));
            handle_event(env, Event::TouchesDown(at(4, 200.)));
            handle_event(env, Event::TouchesDown(at(5, 25.)));
            assert_eq!(owner(env, 4), other);
            assert_eq!(owner(env, 5), if exclusive { nil } else { v });
            handle_event(env, Event::TouchesUp(at(4, 200.)));
            handle_event(env, Event::TouchesUp(at(5, 25.)));
            assert!(env.framework_state.uikit.ui_touch.holds.active.is_empty());
            assert_eq!(env.framework_state.uikit.ui_touch.holds.started, if exclusive { 5 } else { 10 });
        }
    }

    #[test]
    fn queued_input_uses_sample_time_and_does_not_rewind() {
        use std::time::Duration;
        let (mut e, _, _) = setup();
        let a = FingerId::Touch(1);
        let at = |x| HashMap::from([(a, (x, 35.))]);
        let start = e.startup_time;
        handle_sample(&mut e, Event::TouchesDown(at(20.)), start);
        let touch = e.framework_state.uikit.ui_touch.current_touches[&a];
        assert_eq!(e.objc.borrow::<UITouchHostObject>(touch).timestamp, 0.);
        handle_sample(&mut e, Event::TouchesMove(at(40.)), start + Duration::from_millis(4300));
        assert_eq!(e.objc.borrow::<UITouchHostObject>(touch).timestamp, 4.3);
        handle_sample(&mut e, Event::TouchesMove(at(30.)), start);
        assert_eq!(e.objc.borrow::<UITouchHostObject>(touch).timestamp, 4.3);
        handle_sample(&mut e, Event::TouchesUp(at(30.)), start + Duration::from_secs(5));
        assert!(e.framework_state.uikit.ui_touch.current_touches.is_empty());
    }

    #[test]
    fn mixed_touch_down_preserves_existing_fingers_and_accepts_new_one() {
        let (mut e, _, view) = setup();
        let env = &mut e;
        let a = FingerId::Touch(1);
        let b = FingerId::Touch(2);
        let c = FingerId::Touch(3);
        handle_event(env, Event::TouchesDown(HashMap::from([(a, (25., 35.))])));
        let original = env.framework_state.uikit.ui_touch.current_touches[&a];
        let mut batch = HashMap::from([(a, (28., 35.)), (b, (55., 75.))]);
        handle_event(env, Event::TouchesDown(batch.clone()));
        assert_eq!(env.framework_state.uikit.ui_touch.current_touches.len(), 2);
        batch.insert(c, (70., 80.));
        batch.insert(a, (32., 40.));
        handle_event(env, Event::TouchesDown(batch.clone()));
        let active = &env.framework_state.uikit.ui_touch.current_touches;
        assert_eq!(active.len(), 3);
        assert_eq!(active[&a], original);
        for (finger, &(x, y)) in &batch {
            let touch = env.objc.borrow::<UITouchHostObject>(active[finger]);
            assert_eq!(touch.view, view);
            assert_eq!((touch.location.x, touch.location.y), (x, y));
        }
        handle_event(env, Event::TouchesUp(batch));
        assert!(env.framework_state.uikit.ui_touch.current_touches.is_empty());
        assert!(env.objc.get_host_object(original).is_none());
    }

    #[test]
    fn phase1_sustained_drag_taps_and_two_fingers(){
        let(mut e,w,v)=setup();
        let env=&mut e;
        let counts=|e:&mut Environment| (e.objc.get_refcount(w).get(),e.objc.get_refcount(v).get());
        let before=counts(env);
        let mut leaked=0;
        for j in 0..128 {
            let f=FingerId::Touch(4);
            let mut map=HashMap::from([(f,(25.,35.))]);
            if j%2==0 {map.insert(FingerId::Touch(7),(55.,75.));}
            handle_event(env,Event::TouchesDown(map.clone()));
            let touch=env.framework_state.uikit.ui_touch.current_touches[&f];
            assert_eq!(env.objc.borrow::<UITouchHostObject>(touch).view,v);
            if j%4!=1 {
                for x in 26..46 {
                    map.insert(f,(x as f32,35.));
                    handle_event(env,Event::TouchesMove(map.clone()));
                }
            }
            if j==127 {()=msg![env;v removeFromSuperview];}
            handle_event(env,Event::TouchesUp(map));
            assert!(env.framework_state.uikit.ui_touch.current_touches.is_empty());
            if env.objc.get_host_object(touch).is_some(){leaked+=1;}
        }
        ()=msg![env; w addSubview:v];
        eprintln!("phase1 primary touches still alive={leaked}/128 window/view before={before:?} after={:?}",counts(env));
        assert_eq!(leaked,0);
        assert_eq!(counts(env),before);
    }
}
