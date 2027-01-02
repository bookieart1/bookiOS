/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `NSTimer`.

use super::ns_run_loop::NSDefaultRunLoopMode;
use super::NSTimeInterval;
use super::{ns_run_loop, ns_string};
use crate::objc::{
    autorelease, id, msg, msg_class, msg_send, nil, objc_classes, release, retain, ClassExports,
    HostObject, SEL,
};
use crate::Environment;
use std::time::{Duration, Instant};

struct NSTimerHostObject {
    ns_interval: NSTimeInterval,
    /// Copy of `ns_interval` in Rust's type for time intervals. Keep in sync!
    rust_interval: Duration,
    /// Strong reference
    target: id,
    selector: SEL,
    /// Invocation-based timers call `-invoke` without the timer argument.
    invokes_invocation: bool,
    /// Strong reference
    user_info: id,
    repeats: bool,
    due_by: Option<Instant>,
    invalidated: bool,
    /// If the timer is currently running its callback, this is set so that the
    /// re-entering the run loop from inside the callback doesn't cause an
    /// infinite loop.
    is_running_callback: bool,
    /// Weak reference
    run_loop: id,
}
impl HostObject for NSTimerHostObject {}

// Keep distant dates dormant even on hosts with a narrower Instant range.
fn timer_duration(seconds: f64) -> Duration {
    Duration::from_secs_f64(seconds.max(0.0).min(1.0e11))
}

fn next_tick(now: Instant, overdue: Duration, interval: Duration) -> Instant {
    // Advance strictly past now, including exact multiples and long suspensions.
    let period = interval.as_nanos().max(1);
    let delta = period - overdue.as_nanos() % period;
    now + Duration::new((delta / 1_000_000_000) as u64, (delta % 1_000_000_000) as u32)
}

pub(crate) fn set_delay(env: &mut Environment, timer: id, seconds: f64) {
    let host = env.objc.borrow_mut::<NSTimerHostObject>(timer);
    if !host.invalidated {
        host.due_by = Some(Instant::now() + timer_duration(seconds));
    }
}

/// Caller owns the timer. Only the convenience factories autorelease it.
pub(crate) fn new_timer(
    env: &mut Environment,
    class: id,
    ns_interval: NSTimeInterval,
    target: id,
    selector: SEL,
    user_info: id,
    repeats: bool,
) -> id {
    let ns_interval = ns_interval.max(0.0001);
    #[cfg(windows)]
    if crate::phase1::probe("audioFlow") {
        log!("audioFlow timer target={target:?} selector={selector:?} interval={ns_interval} repeats={repeats}");
    }
    let rust_interval = timer_duration(ns_interval);
    let due_by = Instant::now().checked_add(rust_interval).unwrap();

    retain(env, target);
    retain(env, user_info);

    let host_object = Box::new(NSTimerHostObject {
        ns_interval,
        rust_interval,
        target,
        selector,
        invokes_invocation: false,
        user_info,
        repeats,
        due_by: Some(due_by),
        run_loop: nil,
        invalidated: false,
        is_running_callback: false,
    });
    env.objc.alloc_object(class, host_object, &mut env.mem)
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

// NSTimer doesn't seem to be an abstract class?
@implementation NSTimer: NSObject

+ (id)alloc {
    let selector = env.objc.lookup_selector("fire").unwrap();
    let host_object = Box::new(NSTimerHostObject {
        ns_interval: 0.0001,
        rust_interval: Duration::from_secs_f64(0.0001),
        target: nil,
        selector,
        invokes_invocation: false,
        user_info: nil,
        repeats: false,
        due_by: None,
        run_loop: nil,
        invalidated: false,
        is_running_callback: false,
    });
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

+ (id)timerWithTimeInterval:(NSTimeInterval)ns_interval
                     target:(id)target
                   selector:(SEL)selector
                   userInfo:(id)user_info
                    repeats:(bool)repeats {
    let new = new_timer(
        env,
        this,
        ns_interval,
        target,
        selector,
        user_info,
        repeats,
    );

    log_dbg!(
        "New {} timer {:?}, interval {}s, target [{:?} {}], user info {:?}",
        if repeats { "repeating" } else { "single-use" },
        new,
        ns_interval,
        target,
        selector.as_str(&env.mem),
        user_info,
    );

    autorelease(env, new)
}

+ (id)scheduledTimerWithTimeInterval:(NSTimeInterval)interval
                              target:(id)target
                            selector:(SEL)selector
                            userInfo:(id)user_info
                             repeats:(bool)repeats {
    let timer = msg![env; this timerWithTimeInterval:interval
                                              target:target
                                            selector:selector
                                            userInfo:user_info
                                             repeats:repeats];

    let run_loop: id = msg_class![env; NSRunLoop currentRunLoop];
    let mode: id = ns_string::get_static_str(env, NSDefaultRunLoopMode);
    let _: () = msg![env; run_loop addTimer:timer forMode:mode];

    timer
}

+ (id)scheduledTimerWithTimeInterval:(NSTimeInterval)interval
                          invocation:(id)invocation
                             repeats:(bool)repeats {
    let selector = env.objc.lookup_selector("invoke").unwrap();
    let timer = new_timer(env, this, interval, invocation, selector, nil, repeats);
    env.objc.borrow_mut::<NSTimerHostObject>(timer).invokes_invocation = true;
    let timer = autorelease(env, timer);
    let run_loop: id = msg_class![env; NSRunLoop currentRunLoop];
    let mode: id = ns_string::get_static_str(env, NSDefaultRunLoopMode);
    let _: () = msg![env; run_loop addTimer:timer forMode:mode];
    timer
}

- (id)initWithFireDate:(id)fire_date
              interval:(NSTimeInterval)interval
                target:(id)target
              selector:(SEL)selector
              userInfo:(id)user_info
               repeats:(bool)repeats {
    let delay: NSTimeInterval = msg![env; fire_date timeIntervalSinceNow];
    let due_by = Instant::now() + timer_duration(delay);
    let interval = interval.max(0.0001);
    retain(env, target);
    retain(env, user_info);
    let new_host_object = NSTimerHostObject {
        ns_interval: interval,
        rust_interval: timer_duration(interval.max(0.0001)),
        target,
        selector,
        invokes_invocation: false,
        user_info,
        repeats,
        due_by: Some(due_by),
        run_loop: nil,
        invalidated: false,
        is_running_callback: false,
    };
    let old_host_object = std::mem::replace(
        env.objc.borrow_mut::<NSTimerHostObject>(this),
        new_host_object,
    );
    release(env, old_host_object.target);
    release(env, old_host_object.user_info);
    this
}

- (())dealloc {
    let &NSTimerHostObject {
        target,
        user_info,
        ..
    } = env.objc.borrow(this);
    release(env, target);
    release(env, user_info);
    env.objc.dealloc_object(this, &mut env.mem)
}

- (NSTimeInterval)timeInterval {
    let host_object = env.objc.borrow::<NSTimerHostObject>(this);
    if host_object.repeats {
        host_object.ns_interval
    } else {
        0.0 // this is the documented behaviour!
    }
}
- (id)userInfo {
    env.objc.borrow::<NSTimerHostObject>(this).user_info
}
- (bool)isValid {
    env.objc.borrow::<NSTimerHostObject>(this).due_by.is_some()
}

- (())invalidate {
    let timer = env.objc.borrow_mut::<NSTimerHostObject>(this);
    if timer.invalidated { return; }
    timer.invalidated = true;
    timer.due_by = None;
    let run_loop = timer.run_loop;
    let target = std::mem::replace(&mut timer.target, nil);
    let info = std::mem::replace(&mut timer.user_info, nil);
    retain(env, this);
    if run_loop != nil {
        ns_run_loop::remove_timer(env, run_loop, this);
    }
    release(env, target);
    release(env, info);
    release(env, this);
}

- (())fire {
    let host = env.objc.borrow_mut::<NSTimerHostObject>(this);
    if host.due_by.is_none() || host.is_running_callback { return; }
    host.is_running_callback = true;
    let (target, selector, repeats, invocation) =
        (host.target, host.selector, host.repeats, host.invokes_invocation);
    retain(env, this);
    retain(env, target);
    let pool: id = msg_class![env; NSAutoreleasePool new];
    if invocation {
        let _: () = msg![env; target invoke];
    } else {
        let _: () = msg_send(env, (target, selector, this));
    }
    if !repeats {
        () = msg![env; this invalidate];
    }
    env.objc.borrow_mut::<NSTimerHostObject>(this).is_running_callback = false;
    release(env, target);
    release(env, this);
    release(env, pool);
}

- (())setFireDate:(id)fire_date {
    let delay: NSTimeInterval = msg![env; fire_date timeIntervalSinceNow];
    set_delay(env, this, delay);
}

// TODO: more constructors
// TODO: more accessors

@end

};

/// For use by `CADisplayLink`
pub fn set_time_interval(env: &mut Environment, timer: id, interval: NSTimeInterval) {
    let host_object = env.objc.borrow_mut::<NSTimerHostObject>(timer);
    host_object.ns_interval = interval;
    host_object.rust_interval = timer_duration(interval.max(0.0001));
}

/// For use by `NSRunLoop`
pub(super) fn set_run_loop(env: &mut Environment, timer: id, run_loop: id) {
    let host_object = env.objc.borrow_mut::<NSTimerHostObject>(timer);
    assert!(host_object.run_loop == nil); // TODO: what do we do here?
    host_object.run_loop = run_loop;
}

pub(super) fn clear_run_loop(env: &mut Environment, timer: id, run_loop: id) {
    let host = env.objc.borrow_mut::<NSTimerHostObject>(timer);
    assert_eq!(host.run_loop, run_loop);
    host.run_loop = nil;
}

/// For use by `NSRunLoop`: check if a timer is due to fire and fire it if
/// necessary.
///
/// Returns the next firing time, if any.
pub(super) fn handle_timer(env: &mut Environment, timer: id) -> Option<Instant> {
    let &NSTimerHostObject {
        ns_interval,
        rust_interval,
        target,
        selector,
        repeats,
        invokes_invocation,
        due_by,
        is_running_callback,
        run_loop,
        ..
    } = env.objc.borrow(timer);

    // If a timer is already running its callback, we don't want to re-enter it
    // and cause an infinite loop.
    if is_running_callback {
        return None;
    }

    // Invalidated timers should be removed from the run loop, but if a timer
    // is invalidated from another timer earlier in the current tick of the
    // run loop it might still be run.
    let due_by = due_by?;

    let now = Instant::now();

    if due_by > now {
        return Some(due_by);
    }

    let overdue_by = now.duration_since(due_by);

    // Timer may be released when it's invalidated, so we need to retain it so
    // it's still around to pass to the timer target.
    retain(env, timer);
    retain(env, target);

    // Advancing the timer before sending its message seems like a good idea
    // considering this function is potentially re-entrant.
    let new_due_by = if repeats {
        // When rescheduling a repeating timer, the next firing should be based
        // on when the timer should have fired, not when it actually fired, so
        // that there is no drift over time.
        //
        // For example, if a timer has an interval of 60s and starts at 00:00,
        // the first firing would be scheduled for 01:00, and the second firing
        // should be scheduled for 02:00, even if the first firing was at 01:01.
        //
        // However: if the timer handling is delayed past a whole interval, it
        // should not try to catch up. For example, if the first firing is
        // scheduled for 01:00 but happens at 02:30, then the next firing should
        // be scheduled for 03:00.
        Some(next_tick(now, overdue_by, rust_interval))
    } else {
        ns_run_loop::remove_timer(env, run_loop, timer);
        None
    };
    env.objc.borrow_mut::<NSTimerHostObject>(timer).due_by = new_due_by;
    env.objc
        .borrow_mut::<NSTimerHostObject>(timer)
        .is_running_callback = true;

    log_dbg!(
        "Timer {:?} fired, sending {:?} message to {:?}",
        timer,
        selector.as_str(&env.mem),
        target
    );
    let selector_name = selector.as_str(&env.mem).to_owned();
    env.diagnostic_selector_event(
        "timer-fire",
        run_loop,
        target,
        &selector_name,
        timer,
        Some(ns_interval),
    );

    let pool: id = msg_class![env; NSAutoreleasePool new];

    // Signature should be `- (void)timerDidFire:(NSTimer *)which`.
    if invokes_invocation {
        let _: () = msg![env; target invoke];
    } else {
        let _: () = msg_send(env, (target, selector, timer));
    }

    env.objc
        .borrow_mut::<NSTimerHostObject>(timer)
        .is_running_callback = false;

    if !repeats {
        () = msg![env; timer invalidate];
    }
    release(env, target);
    let next = env.objc.borrow::<NSTimerHostObject>(timer).due_by;
    release(env, timer);
    release(env, pool);

    next
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn development_256_timer_set_fire_date_reschedules_without_changing_interval() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let date: id = msg_class![env; NSDate alloc];
        let date: id = msg![env; date initWithTimeIntervalSinceNow:5.0];
        let timer: id = msg_class![env; NSTimer new];
        {
            let host = env.objc.borrow_mut::<NSTimerHostObject>(timer);
            host.ns_interval = 30.0;
            host.rust_interval = Duration::from_secs(30);
            host.repeats = true;
        }
        let before = Instant::now();
        () = msg![env; timer setFireDate:date];
        let host = env.objc.borrow::<NSTimerHostObject>(timer);
        let due = host.due_by.unwrap();
        assert!(due >= before.checked_add(Duration::from_secs(4)).unwrap());
        assert!(due <= Instant::now().checked_add(Duration::from_secs(6)).unwrap());
        assert_eq!(host.ns_interval, 30.0);
        release(env, timer);
        release(env, date);
    }
}

#[test]
fn phase33_timer_invalidation_is_final() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let class = env.objc.get_known_class("NSTimer", &mut env.mem);
    let target: id = msg_class![env; NSObject new];
    let selector = env.objc.lookup_selector("fire").unwrap();
    let timer = new_timer(env, class, f64::INFINITY, target, selector, target, true);
    assert_eq!(env.objc.get_refcount(target).get(), 3);
    () = msg![env; timer invalidate];
    assert_eq!(env.objc.get_refcount(target).get(), 1);
    set_delay(env, timer, 0.);
    () = msg![env; timer fire];
    () = msg![env; timer invalidate];
    let valid: bool = msg![env; timer isValid];
    assert!(!valid);
    release(env, timer);
    release(env, target);
    let now = Instant::now();
    let period = Duration::from_micros(100);
    assert_eq!(next_tick(now, Duration::from_secs(600000), period), now + period);
    assert_eq!(next_tick(now, Duration::from_micros(151), period), now + Duration::from_micros(49));
}

#[cfg(test)]
pub(crate) fn test_deadline(env: &Environment, timer: id) -> Option<Instant> {
    env.objc.borrow::<NSTimerHostObject>(timer).due_by
}
