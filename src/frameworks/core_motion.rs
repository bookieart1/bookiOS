/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! The Core Motion framework.

use crate::abi::impl_GuestRet_for_large_struct;
use crate::dyld::HostDylib;
use crate::frameworks::foundation::NSTimeInterval;
use crate::frameworks::uikit::ui_accelerometer::{
    sample_acceleration, DEFAULT_UPDATE_INTERVAL,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::objc::{msg, msg_class, release};

    #[test]
    fn phase28_unavailable_gyro_never_interferes_with_accelerometer() {
        let env = &mut crate::Environment::new_fake_for_test_with_thread();
        let manager: id = msg_class![env; CMMotionManager new];
        () = msg![env; manager startAccelerometerUpdates];
        () = msg![env; manager setGyroUpdateInterval:0.25f64];
        let dt: NSTimeInterval = msg![env; manager gyroUpdateInterval];
        assert_eq!(dt, 0.25);
        for _ in 0..2 {
            () = msg![env; manager startGyroUpdates];
            let available: bool = msg![env; manager isGyroAvailable];
            let active: bool = msg![env; manager isGyroActive];
            let sample: id = msg![env; manager gyroData];
            assert_eq!((available, active, sample), (false, false, nil));
            () = msg![env; manager stopGyroUpdates];
            let accel: bool = msg![env; manager isAccelerometerActive];
            assert!(accel);
        }
        () = msg![env; manager stopAccelerometerUpdates];
        release(env, manager);
    }

    #[test]
    fn device_motion_interval_is_stable_without_claiming_motion_availability() {
        let mut env = crate::Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let manager: id = msg_class![env; CMMotionManager new];
        () = msg![env; manager setDeviceMotionUpdateInterval:0.25f64];
        let interval: NSTimeInterval = msg![env; manager deviceMotionUpdateInterval];
        assert_eq!(interval, 0.25);
        let available: bool = msg![env; manager isDeviceMotionAvailable];
        assert!(!available);
        () = msg![env; manager startDeviceMotionUpdates];
        let active: bool = msg![env; manager isDeviceMotionActive];
        let sample: id = msg![env; manager deviceMotion];
        assert!(!active);
        assert_eq!(sample, nil);
        () = msg![env; manager stopDeviceMotionUpdates];
        release(env, manager);
    }
}
use crate::mem::{SafeRead, MutPtr};
use crate::abi::CallFromHost;
use crate::libc::dispatch::{BlockLiteral, CopiedBlock, copy_block_for_later, dispose_copied_block};
use crate::objc::{msg, retain};
use std::time::{Instant, Duration};
use crate::Environment;
use crate::objc::{
    id, impl_HostObject_with_superclass, nil, objc_classes, release, ClassExports, HostObject,
    NSZonePtr,
};

#[derive(Copy, Clone, Debug, Default, PartialEq)]
#[repr(C, packed)]
pub struct CMAcceleration {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}
unsafe impl SafeRead for CMAcceleration {}
impl_GuestRet_for_large_struct!(CMAcceleration);

#[derive(Default)]
struct CMLogItemHostObject {
    timestamp: NSTimeInterval,
}
impl HostObject for CMLogItemHostObject {}

#[derive(Default)]
struct CMAccelerometerDataHostObject {
    superclass: CMLogItemHostObject,
    acceleration: CMAcceleration,
}
impl_HostObject_with_superclass!(CMAccelerometerDataHostObject);

#[derive(Default)]
pub(super) struct State {
    // Weak manager references. Deallocation and stop remove registrations.
    next: u64,
    active: Vec<(id, u64)>,
}

struct Subscription {
    queue: id,
    handler: Option<CopiedBlock>,
    due: Instant,
}

fn next_sample(interval: f64) -> Instant {
    let now = Instant::now();
    Duration::try_from_secs_f64(interval).ok()
        .and_then(|dt| now.checked_add(dt))
        .unwrap_or_else(|| now + Duration::from_secs_f64(DEFAULT_UPDATE_INTERVAL))
}

fn cancel(env: &mut Environment, manager: id) {
    env.framework_state.core_motion.active.retain(|&(owner, _)| owner != manager);
    let host = env.objc.borrow_mut::<CMMotionManagerHostObject>(manager);
    let subscription = host.subscription.take();
    host.accelerometer_active = false;
    let data = std::mem::replace(&mut host.accelerometer_data, nil);
    if let Some(sub) = subscription {
        if let Some(block) = sub.handler { dispose_copied_block(env, block); }
        release(env, sub.queue);
    }
    release(env, data);
}

// Main scheduler, not a concurrent worker. Coalesce missed updates while a
// queue is suspended. Never expose a mutable polling object as a sample.
pub(crate) fn deliver(env: &mut Environment) -> Option<Instant> {
    let mut wake = None;
    for key @ (manager, _) in env.framework_state.core_motion.active.clone() {
        if !env.framework_state.core_motion.active.contains(&key) { continue; }
        let host = env.objc.borrow::<CMMotionManagerHostObject>(manager);
        let Some(sub) = &host.subscription else { continue };
        if sub.handler.is_none() { continue; }
        if sub.due > Instant::now() {
            wake = Some(sub.due.min(wake.unwrap_or(sub.due)));
            continue;
        }
        let queue = sub.queue;
        retain(env, manager);
        retain(env, queue);
        let suspended: bool = msg![env; queue isSuspended];
        if !suspended && env.framework_state.core_motion.active.contains(&key) {
            let host = env.objc.borrow_mut::<CMMotionManagerHostObject>(manager);
            let interval = host.accelerometer_update_interval;
            let sub = host.subscription.as_mut().unwrap();
            let Some(handler) = sub.handler.take() else {
                release(env, queue);
                release(env, manager);
                continue;
            };
            sub.due = next_sample(interval);
            wake = Some(sub.due.min(wake.unwrap_or(sub.due)));
            let (x,y,z,timestamp) = sample_acceleration(env);
            let class = env.objc.get_known_class("CMAccelerometerData", &mut env.mem);
            let sample = env.objc.alloc_object(class, Box::new(CMAccelerometerDataHostObject {
                superclass: CMLogItemHostObject { timestamp },
                acceleration: CMAcceleration { x,y,z },
            }), &mut env.mem);
            let block = handler.block();
            let invoke = env.mem.read(block).invoke;
            crate::frameworks::foundation::ns_operation::with_current_queue(env, queue, |env| {
                () = invoke.call_from_host(env, (block.cast_void(), sample, nil));
            });
            release(env, sample);
            // A callback can stop and restart the same manager.
            if env.framework_state.core_motion.active.contains(&key) {
                env.objc.borrow_mut::<CMMotionManagerHostObject>(manager).subscription.as_mut().unwrap().handler = Some(handler);
            } else {
                dispose_copied_block(env, handler);
            }
        }
        release(env, queue);
        release(env, manager);
    }
    wake
}

struct CMMotionManagerHostObject {
    subscription: Option<Subscription>,
    accelerometer_active: bool,
    accelerometer_update_interval: NSTimeInterval,
    /// Strong reference to the latest polling sample while active.
    accelerometer_data: id,
    gyro_update_interval: NSTimeInterval,
    device_motion_update_interval: NSTimeInterval,
    device_motion_active: bool,
}
impl Default for CMMotionManagerHostObject {
    fn default() -> Self {
        Self {
            subscription: None,
            accelerometer_active: false,
            accelerometer_update_interval: DEFAULT_UPDATE_INTERVAL,
            accelerometer_data: nil,
            gyro_update_interval: DEFAULT_UPDATE_INTERVAL,
            device_motion_update_interval: DEFAULT_UPDATE_INTERVAL,
            device_motion_active: false,
        }
    }
}
impl HostObject for CMMotionManagerHostObject {}

pub const DYLIB: HostDylib = HostDylib {
    path: "/System/Library/Frameworks/CoreMotion.framework/CoreMotion",
    aliases: &[],
    class_exports: &[CLASSES],
    constant_exports: &[],
    function_exports: &[],
};

const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation CMLogItem: NSObject

+ (id)allocWithZone:(NSZonePtr)_zone {
    env.objc.alloc_object(this, Box::<CMLogItemHostObject>::default(), &mut env.mem)
}

- (NSTimeInterval)timestamp {
    env.objc.borrow::<CMLogItemHostObject>(this).timestamp
}

- (())dealloc {
    env.objc.dealloc_object(this, &mut env.mem);
}

@end

@implementation CMAccelerometerData: CMLogItem

+ (id)allocWithZone:(NSZonePtr)_zone {
    env.objc.alloc_object(
        this,
        Box::<CMAccelerometerDataHostObject>::default(),
        &mut env.mem,
    )
}

- (CMAcceleration)acceleration {
    env.objc.borrow::<CMAccelerometerDataHostObject>(this).acceleration
}

- (())dealloc {
    env.objc.dealloc_object(this, &mut env.mem);
}

@end

@implementation CMMotionManager: NSObject

+ (id)allocWithZone:(NSZonePtr)_zone {
    env.objc.alloc_object(
        this,
        Box::<CMMotionManagerHostObject>::default(),
        &mut env.mem,
    )
}

- (bool)isGyroAvailable {
    // It could make sense to implement gyroscope support at least for Android.
    log!("TODO: [(CMMotionManager *){:?} isGyroAvailable] -> false", this);
    false
}
// Some games start every available API before polling the active
// status. The emulated device has no gyroscope. Do not invent samples
// from its accelerometer or start a sampling thread.
- (())startGyroUpdates {}
- (())stopGyroUpdates {}
- (bool)isGyroActive { false }
- (id)gyroData { nil }
- (NSTimeInterval)gyroUpdateInterval {
    env.objc.borrow::<CMMotionManagerHostObject>(this).gyro_update_interval
}
- (())setGyroUpdateInterval:(NSTimeInterval)interval {
    let interval = if interval.is_finite() {
        interval.max(DEFAULT_UPDATE_INTERVAL)
    } else {
        DEFAULT_UPDATE_INTERVAL
    };
    env.objc.borrow_mut::<CMMotionManagerHostObject>(this).gyro_update_interval = interval;
}

- (bool)isDeviceMotionAvailable {
    log!("TODO: [(CMMotionManager *){:?} isDeviceMotionAvailable] -> false", this);
    // According to docs, this is functionally equivalent to `isGyroAvailable`
    // method. (All devices have accelerometer, but only some do have gyro).
    false
}

- (NSTimeInterval)deviceMotionUpdateInterval {
    env.objc
        .borrow::<CMMotionManagerHostObject>(this)
        .device_motion_update_interval
}

- (())setDeviceMotionUpdateInterval:(NSTimeInterval)interval {
    let interval = if interval <= 0.0 {
        DEFAULT_UPDATE_INTERVAL
    } else {
        interval.max(DEFAULT_UPDATE_INTERVAL)
    };
    env.objc
        .borrow_mut::<CMMotionManagerHostObject>(this)
        .device_motion_update_interval = interval;
}

- (())startDeviceMotionUpdates {
    // Device motion requires a gyroscope. This emulated device reports that
    // capability as unavailable, so starting cannot produce samples.
    env.objc
        .borrow_mut::<CMMotionManagerHostObject>(this)
        .device_motion_active = false;
}

- (())stopDeviceMotionUpdates {
    env.objc
        .borrow_mut::<CMMotionManagerHostObject>(this)
        .device_motion_active = false;
}

- (bool)isDeviceMotionActive {
    env.objc
        .borrow::<CMMotionManagerHostObject>(this)
        .device_motion_active
}

- (id)deviceMotion {
    nil
}
- (bool)isAccelerometerAvailable {
    // According to https://developer.apple.com/documentation/coremotion/getting-raw-accelerometer-events?language=objc,
    // every iOS device has an accelerometer, but on real hardware this method
    // can still return false if the device isn't ready to produce data yet.
    // Here we always return true since we don't model that readiness state.
    true
}

- (())startAccelerometerUpdates {
    let already_active = env
        .objc
        .borrow::<CMMotionManagerHostObject>(this)
        .accelerometer_active;
    if already_active {
        return;
    }

    if let Some(window) = env.window.as_ref() {
        window.print_accelerometer_notice(&env.options);
    }
    let data_class = env
        .objc
        .get_known_class("CMAccelerometerData", &mut env.mem);
    let data = env.objc.alloc_object(
        data_class,
        Box::<CMAccelerometerDataHostObject>::default(),
        &mut env.mem,
    );
    let host = env.objc.borrow_mut::<CMMotionManagerHostObject>(this);
    host.accelerometer_active = true;
    host.accelerometer_data = data;
}

- (())startAccelerometerUpdatesToQueue:(id)queue withHandler:(MutPtr<BlockLiteral>)block {
    if queue == nil || block.is_null() { return; }
    retain(env, queue);
    let handler = copy_block_for_later(env, block);
    cancel(env, this);
    () = msg![env; this startAccelerometerUpdates];
    let host = env.objc.borrow_mut::<CMMotionManagerHostObject>(this);
    host.subscription = Some(Subscription {
        queue, handler: Some(handler),
        due: next_sample(host.accelerometer_update_interval),
    });
    let state = &mut env.framework_state.core_motion;
    state.next += 1;
    state.active.push((this, state.next));
}

- (())stopAccelerometerUpdates {
    cancel(env, this);
}

- (bool)isAccelerometerActive {
    env.objc
        .borrow::<CMMotionManagerHostObject>(this)
        .accelerometer_active
}

- (NSTimeInterval)accelerometerUpdateInterval {
    env.objc
        .borrow::<CMMotionManagerHostObject>(this)
        .accelerometer_update_interval
}

- (())setAccelerometerUpdateInterval:(NSTimeInterval)interval {
    // A zero interval is documented as requesting the platform default. Clamp
    // invalid/high-frequency requests to the same 60 Hz floor as
    // UIAccelerometer.
    let interval = if interval <= 0.0 {
        DEFAULT_UPDATE_INTERVAL
    } else {
        interval.max(DEFAULT_UPDATE_INTERVAL)
    };
    env.objc
        .borrow_mut::<CMMotionManagerHostObject>(this)
        .accelerometer_update_interval = interval;
}

- (id)accelerometerData {
    let data = {
        let host = env.objc.borrow::<CMMotionManagerHostObject>(this);
        if !host.accelerometer_active {
            return nil;
        }
        host.accelerometer_data
    };
    let (x, y, z, timestamp) = sample_acceleration(env);
    *env.objc.borrow_mut::<CMAccelerometerDataHostObject>(data) =
        CMAccelerometerDataHostObject {
            superclass: CMLogItemHostObject { timestamp },
            acceleration: CMAcceleration { x, y, z },
        };
    data
}

- (())dealloc {
    cancel(env, this);
    env.objc.dealloc_object(this, &mut env.mem);
}

@end

};
