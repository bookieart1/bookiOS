/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `UIAccelerometer`.
//!
//! Useful resources:
//! - [Apple's documentation for UIAcceleration](https://developer.apple.com/documentation/uikit/uiacceleration) has a really nice diagram of how the accelerometer axes relate to an iPhone.

use crate::frameworks::foundation::NSTimeInterval;
use crate::objc::{
    autorelease, id, msg, msg_class, nil, objc_classes, release, ClassExports, HostObject,
    NSZonePtr, TrivialHostObject, SEL,
};
use crate::Environment;
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct State {
    /// [UIAccelerometer sharedAccelerometer]
    shared_accelerometer: Option<id>,
    /// Something implementing UIAccelerometerDelegate, weak reference
    delegate: Option<id>,
    update_interval: Option<NSTimeInterval>,
    due_by: Option<Instant>,
    motion: MotionSummary,
}

#[derive(Default)]
struct MotionSummary {
    count: u32,
    zeros: u32,
    invalid: u32,
    changed: u32,
    previous: Option<[f32; 3]>,
    returned: u32,
}

impl MotionSummary {
    // Record activity, never the physical readings, in ordinary logs.
    fn observe(&mut self, values: [f32; 3]) -> bool {
        if self.count >= 1024 {
            return false;
        }
        self.count += 1;
        if !values.iter().all(|v| v.is_finite()) {
            self.invalid += 1;
        } else {
            if values == [0.0; 3] {
                self.zeros += 1;
            }
            if self.previous.replace(values).is_some_and(|p| p != values) {
                self.changed += 1;
            }
        }
        matches!(self.count, 1 | 8 | 64 | 256 | 1024)
    }
}

type UIAccelerationValue = f64;

pub(crate) const DEFAULT_UPDATE_INTERVAL: f64 = 1.0 / 60.0;

struct UIAccelerationHostObject {
    x: UIAccelerationValue,
    y: UIAccelerationValue,
    z: UIAccelerationValue,
    timestamp: NSTimeInterval,
}
impl HostObject for UIAccelerationHostObject {}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

// This is a singleton.
@implementation UIAccelerometer: NSObject

+ (id)sharedAccelerometer {
    if let Some(accelerometer) =
        env.framework_state.uikit.ui_accelerometer.shared_accelerometer {
        accelerometer
    } else {
        let new = env.objc.alloc_static_object(
            this,
            Box::new(TrivialHostObject),
            &mut env.mem
        );
        env.framework_state.uikit.ui_accelerometer.shared_accelerometer = Some(new);
        new
   }
}
- (id)retain { this }
- (())release {}
- (id)autorelease { this }

// TODO: more accessors

- (id)delegate {
    env.framework_state.uikit.ui_accelerometer.delegate.unwrap_or(nil)
}
- (())setDelegate:(id)delegate {
    let next = (delegate != nil).then_some(delegate);
    let state = &mut env.framework_state.uikit.ui_accelerometer;
    if state.delegate != next {
        // An overdue callback belongs to the old receiver. Grant the new
        // receiver its normal first interval, even after stop and restart.
        state.due_by = None;
        state.delegate = next;
        if next.is_some() {
            if let Some(window) = env.window.as_ref() {
                window.print_accelerometer_notice(&env.options);
            }
        }
    }
}

- (NSTimeInterval)updateInterval {
    env.framework_state.uikit.ui_accelerometer.update_interval.unwrap_or(DEFAULT_UPDATE_INTERVAL)
}
- (())setUpdateInterval:(NSTimeInterval)interval {
    // The system can limit this value, and must (some apps pass 0 and this can
    // cause a division-by-zero. 60Hz has been chosen here to match 60fps.
    let interval = interval.max(1.0 / 60.0);
    env.framework_state.uikit.ui_accelerometer.update_interval = Some(interval);
}

@end

@implementation UIAcceleration: NSObject

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::new(UIAccelerationHostObject {
        x: 0.0,
        y: 0.0,
        z: 0.0,
        timestamp: 0.0,
    });
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

- (UIAccelerationValue)x {
    env.objc.borrow::<UIAccelerationHostObject>(this).x
}
- (UIAccelerationValue)y {
    env.objc.borrow::<UIAccelerationHostObject>(this).y
}
- (UIAccelerationValue)z {
    env.objc.borrow::<UIAccelerationHostObject>(this).z
}
- (NSTimeInterval)timestamp {
    env.objc.borrow::<UIAccelerationHostObject>(this).timestamp
}

@end

};

/// For use by `NSRunLoop` via [super::handle_events]: check if an accelerometer
/// update is due and send one if appropriate.
///
/// Returns the time an accelerometer update is due, if any.
pub(super) fn handle_accelerometer(env: &mut Environment) -> Option<Instant> {
    // Home can terminate the guest inside the same event pass that would
    // deliver a motion sample. Its weak delegate may already be gone, even
    // during a nested run loop inside applicationWillTerminate:.
    if env.quit_deadline.is_some() || env.return_to_app_picker {
        return None;
    }
    let state = &mut env.framework_state.uikit.ui_accelerometer;

    let delegate = state.delegate?;

    let ns_interval = state.update_interval.unwrap_or(DEFAULT_UPDATE_INTERVAL);
    let rust_interval = Duration::from_secs_f64(ns_interval);

    let now = Instant::now();
    if let Some(due_by) = state.due_by {
        if due_by > now {
            return Some(due_by);
        }

        // See NSTimer implementation for a discussion of what this does.
        // I don't know if iPhone OS uses this approach for accelerometer
        // updates, but there's no obvious reason not to.
        let overdue_by = now.duration_since(due_by);
        // TODO: Use `.div_duration_f64()` once that is stabilized.
        let advance_by = (overdue_by.as_secs_f64() / ns_interval).max(1.0).ceil();
        assert!(advance_by == (advance_by as u32) as f64);
        let advance_by = advance_by as u32;
        if advance_by > 1 {
            log_dbg!("Warning: Accelerometer is lagging. It is overdue by {}s and has missed {} interval(s)!", overdue_by.as_secs_f64(), advance_by - 1);
        }
        let advance_by = rust_interval.checked_mul(advance_by).unwrap();
        let new_due_by = due_by.checked_add(advance_by).unwrap();
        state.due_by = Some(new_due_by);
    } else {
        // In Resident Evil 4 the delegate is set before it fully initializes.
        // If the first message is sent immediately, it crashes.
        // This change prevents it by not sending the first message until the
        // time interval first passes
        let new_due_by = now.checked_add(rust_interval).unwrap();
        state.due_by = Some(new_due_by);
        if new_due_by > now {
            return Some(new_due_by);
        }
    };

    // UIKit creates and drains autorelease pools when handling events.
    let pool: id = msg_class![env; NSAutoreleasePool new];

    let (x, y, z, timestamp) = sample_acceleration(env);
    let acceleration: id = msg_class![env; UIAcceleration alloc];
    *env.objc.borrow_mut(acceleration) = UIAccelerationHostObject {
        x: x.into(),
        y: y.into(),
        z: z.into(),
        timestamp,
    };
    autorelease(env, acceleration);

    let accelerometer: id = msg_class![env; UIAccelerometer sharedAccelerometer];

    log_dbg!(
        "Sending [{:?} accelerometer:{:?} didAccelerate:{:?}]",
        delegate,
        accelerometer,
        acceleration,
    );
    let sel: SEL = env
        .objc
        .register_host_selector("accelerometer:didAccelerate:".to_string(), &mut env.mem);
    let responds: bool = msg![env; delegate respondsToSelector:sel];
    if responds {
        let _: () = msg![env; delegate accelerometer:accelerometer
                                       didAccelerate:acceleration];
        if env.options.display_trace {
            let summary = &mut env.framework_state.uikit.ui_accelerometer.motion;
            summary.returned = summary.returned.saturating_add(1);
            if matches!(summary.returned, 1 | 8 | 64 | 256 | 1024) {
                log!("motion-delivery callbacks_returned={}", summary.returned);
            }
        }
        #[cfg(windows)]
        crate::phase1::motion_callback(x, y, z);
    }

    release(env, pool);

    env.framework_state.uikit.ui_accelerometer.due_by
}

#[test]
fn accelerometer_scheduling_ends_when_shutdown_begins() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    env.framework_state.uikit.ui_accelerometer.delegate = Some(id::from_bits(16));
    assert!(handle_accelerometer(env).is_some());
    env.framework_state.uikit.ui_accelerometer.due_by = Some(Instant::now());
    env.quit_deadline = Some(Instant::now() + Duration::from_secs(5));
    assert_eq!(handle_accelerometer(env), None);
    env.quit_deadline = None;
    env.return_to_app_picker = true;
    assert_eq!(handle_accelerometer(env), None);
}

/// Samples the same real/simulated device acceleration and monotonic timestamp
/// used by the legacy UIAccelerometer delivery path. Core Motion's polling API
/// reuses this so both historical APIs observe one consistent sensor source.
pub(crate) fn sample_acceleration(
    env: &mut Environment,
) -> (f64, f64, f64, NSTimeInterval) {
    // Headless mode has no input surface. A flat, stationary device is its
    // deterministic simulated sensor value and keeps guest ABI tests usable.
    let (x, y, z) = env
        .window
        .as_ref()
        .map(|window| window.get_acceleration(&env.options))
        .unwrap_or((0.0, 0.0, -1.0));
    let process_info = msg_class![env; NSProcessInfo processInfo];
    let timestamp: NSTimeInterval = msg![env; process_info systemUptime];
    if env.options.display_trace {
        let summary = &mut env.framework_state.uikit.ui_accelerometer.motion;
        if summary.observe([x, y, z]) {
            log!("motion-input samples={} zero={} nonfinite={} changes={}",
                summary.count, summary.zeros, summary.invalid, summary.changed);
        }
    }
    env.diagnostic_motion_sample(x.into(), y.into(), z.into(), timestamp);
    (x.into(), y.into(), z.into(), timestamp)
}

#[test]
fn motion_receiver_change_never_inherits_a_pending_callback() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let manager: id = msg_class![env; UIAccelerometer sharedAccelerometer];
    let first: id = msg_class![env; NSObject new];
    let second: id = msg_class![env; NSObject new];
    () = msg![env; manager setDelegate:first];
    let due = handle_accelerometer(env).unwrap();
    () = msg![env; manager setDelegate:first];
    assert_eq!(env.framework_state.uikit.ui_accelerometer.due_by, Some(due));
    env.framework_state.uikit.ui_accelerometer.due_by = Some(Instant::now());
    () = msg![env; manager setDelegate:second];
    assert_eq!(env.framework_state.uikit.ui_accelerometer.due_by, None);
    let start = Instant::now();
    assert!(handle_accelerometer(env).unwrap() > start);
    () = msg![env; manager setDelegate:nil];
    assert_eq!(env.framework_state.uikit.ui_accelerometer.due_by, None);
    assert_eq!(handle_accelerometer(env), None);
    () = msg![env; manager setDelegate:second];
    assert!(handle_accelerometer(env).is_some());
    () = msg![env; manager setDelegate:nil];
    release(env, second);
    release(env, first);
}

#[test]
fn motion_summary_is_bounded_and_distinguishes_zero_from_invalid() {
    let mut summary = MotionSummary::default();
    assert!(summary.observe([0.; 3]));
    assert!(!summary.observe([f32::NAN; 3]));
    let mut reports = 1;
    for _ in 0..1500 {
        reports += usize::from(summary.observe([0., 0., -1.]));
    }
    assert_eq!((summary.count, summary.zeros, summary.invalid, summary.changed), (1024, 1, 1, 1));
    assert_eq!(reports, 5);
}
