/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `NSDate`.

use super::ns_string::{from_rust_ordering, from_rust_string};
use super::{NSComparisonResult, NSTimeInterval};
use crate::frameworks::core_foundation::time::{
    apple_epoch, CFAbsoluteTimeGetGregorianDate, SECS_FROM_UNIX_TO_APPLE_EPOCHS,
};
use crate::objc::{
    autorelease, id, msg, msg_class, nil, objc_classes, release, retain, ClassExports, HostObject,
    NSZonePtr,
};

use crate::frameworks::foundation::ns_keyed_unarchiver::decode_current_date;
use std::ops::{Add, Sub};
use std::time::{Duration, SystemTime};

#[derive(Default)]
pub struct State {
    distant_future: Option<id>,
    distant_past: Option<id>,
}

#[derive(Default)]
pub(super) struct NSDateHostObject {
    pub(super) time_interval: NSTimeInterval,
}
impl HostObject for NSDateHostObject {}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation NSDate: NSObject

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::<NSDateHostObject>::default();
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

+ (NSTimeInterval)timeIntervalSinceReferenceDate {
    SystemTime::now()
        .duration_since(apple_epoch())
        .unwrap()
        .as_secs_f64()
}

+ (id)date {
    let new: id = msg![env; this alloc];
    let new: id = msg![env; new init];
    log_dbg!("[NSDate date] => {:?} ({:?}s)", new, env.objc.borrow::<NSDateHostObject>(this).time_interval);
    autorelease(env, new)
}

+ (id)distantFuture {
    if let Some(existing) = env.framework_state.foundation.ns_date.distant_future {
        return existing;
    }
    // As of 2024, this approximately corresponds to 20 years into the future.
    // While `distantFuture` docs are talking in terms of centuries,
    // this should be OK to use for our purposes.
    let time_interval = SystemTime::now()
        .duration_since(apple_epoch())
        .unwrap()
        .as_secs_f64() * 2.0;
    let host_object = Box::new(NSDateHostObject {
        time_interval
    });
    let new = env.objc.alloc_static_object(this, host_object, &mut env.mem);
    env.framework_state.foundation.ns_date.distant_future = Some(new);

    log_dbg!("[(NSDate*){:?} distantFuture]: date {:?} (time_interval: {})", this, new, time_interval);

    new
}

+ (id)distantPast {
    if let Some(existing) = env.framework_state.foundation.ns_date.distant_past {
        return existing;
    }
    // This corresponds to the Unix epoch from Apple's reference date.
    // While `distantPast` docs are talking in terms of centuries,
    // for our purposes it is OK to use the Unix epoch as a distant past.
    let time_interval = -(SECS_FROM_UNIX_TO_APPLE_EPOCHS as f64);
    let host_object = Box::new(NSDateHostObject {
        time_interval
    });
    let new = env.objc.alloc_static_object(this, host_object, &mut env.mem);
    env.framework_state.foundation.ns_date.distant_past = Some(new);

    log_dbg!("[(NSDate*){:?} distantPast]: date {:?} (time_interval: {})", this, new, time_interval);

    new
}

+ (id)dateWithTimeIntervalSinceNow:(NSTimeInterval)secs {
    let now: id = msg_class![env; NSDate date];
    msg![env; now addTimeInterval:secs]
}

+ (id)dateWithTimeIntervalSince1970:(NSTimeInterval)secs {
    let new: id = msg![env; this alloc];
    let new: id = msg![env; new initWithTimeIntervalSince1970:secs];
    autorelease(env, new)
}

+ (id)dateWithTimeInterval:(NSTimeInterval)secs
                 sinceDate:(id)date { // NSDate *
    let new: id = msg![env; this alloc];
    let new: id = msg![env; new initWithTimeInterval:secs sinceDate:date];
    autorelease(env, new)
}

+ (id)dateWithTimeIntervalSinceReferenceDate:(NSTimeInterval)secs {
    let new: id = msg![env; this alloc];
    let new: id = msg![env; new initWithTimeIntervalSinceReferenceDate:secs];
    autorelease(env, new)
}

- (id)init {
    // "Date objects are immutable, representing an invariant time interval
    // relative to an absolute reference date (00:00:00 UTC on 1 January 2001)."
    let time_interval = SystemTime::now()
        .duration_since(apple_epoch())
        .unwrap()
        .as_secs_f64();
    env.objc.borrow_mut::<NSDateHostObject>(this).time_interval = time_interval;
    this
}

- (id)initWithTimeInterval:(NSTimeInterval)secs
                 sinceDate:(id)date { // NSDate *
    // Match timeIntervalSinceDate: for an absent reference.
    let base: NSTimeInterval = if date == nil { 0.0 } else {
        msg![env; date timeIntervalSinceReferenceDate]
    };
    let time_interval = base + secs;
    env.objc.borrow_mut::<NSDateHostObject>(this).time_interval = time_interval;
    this
}

- (id)initWithTimeIntervalSinceNow:(NSTimeInterval)secs {
    let time_interval = SystemTime::now()
        .duration_since(apple_epoch())
        .unwrap()
        .as_secs_f64();
    env.objc.borrow_mut::<NSDateHostObject>(this).time_interval = time_interval + secs;
    this
}

- (id)initWithTimeIntervalSinceReferenceDate:(NSTimeInterval)secs {
    env.objc.borrow_mut::<NSDateHostObject>(this).time_interval = secs;
    this
}

- (id)initWithTimeIntervalSince1970:(NSTimeInterval)secs {
    let time_interval = -(SECS_FROM_UNIX_TO_APPLE_EPOCHS as f64) + secs;
    env.objc.borrow_mut::<NSDateHostObject>(this).time_interval = time_interval;
    this
}

// NSCoding implementation
- (id)initWithCoder:(id)coder {
    release(env, this);
    // Note: Assuming NSKeyedUnarchiver as coder here
    decode_current_date(env, coder)
}

- (())encodeWithCoder:(id)coder {
    let key = super::ns_string::get_static_str(env, "NS.time");
    let time_interval = env.objc.borrow::<NSDateHostObject>(this).time_interval;
    () = msg![env; coder encodeDouble:time_interval forKey:key];
}

- (NSTimeInterval)timeIntervalSinceDate:(id)anotherDate {
    // Legacy callers may subtract a missing reminder date before deciding
    // whether to display it. Treat the absent interval as zero, as for
    // a nil receiver. This is a compatibility choice for undefined input.
    if anotherDate == nil {
        return env.objc.borrow::<NSDateHostObject>(this).time_interval;
    }
    let host_object = env.objc.borrow::<NSDateHostObject>(this);
    let another_date_host_object = env.objc.borrow::<NSDateHostObject>(anotherDate);
    let result =  host_object.time_interval-another_date_host_object.time_interval;
    log_dbg!("[(NSDate*){:?} ({:?}s) timeIntervalSinceDate:{:?} ({:?}s)] => {}", this, host_object.time_interval, anotherDate, another_date_host_object.time_interval, result);
    result
}

- (NSTimeInterval)timeIntervalSinceReferenceDate {
    env.objc.borrow::<NSDateHostObject>(this).time_interval
}

- (NSTimeInterval)timeIntervalSinceNow {
    let host_object = env.objc.borrow::<NSDateHostObject>(this);
    let time_interval = SystemTime::now()
        .duration_since(apple_epoch())
        .unwrap()
        .as_secs_f64();
    host_object.time_interval - time_interval
}

- (NSTimeInterval)timeIntervalSince1970 {
    let time_interval = env.objc.borrow::<NSDateHostObject>(this).time_interval;
    let new_time = if time_interval >= 0.0 {
        apple_epoch().add(Duration::from_secs_f64(time_interval))
    } else {
        apple_epoch().sub(Duration::from_secs_f64(-time_interval))
    };
    new_time
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

- (id)addTimeInterval:(NSTimeInterval)seconds {
    let interval = env.objc.borrow::<NSDateHostObject>(this).time_interval + seconds;
    let date = msg_class![env; NSDate date];
    env.objc.borrow_mut::<NSDateHostObject>(date).time_interval = interval;
    date
}

// Modern spelling of addTimeInterval:. Both return a distinct, autoreleased
// immutable date whose absolute time is offset from the receiver.
- (id)dateByAddingTimeInterval:(NSTimeInterval)seconds {
    msg![env; this addTimeInterval:seconds]
}

- (NSComparisonResult)compare:(id)anotherDate { // NSDate *
    let host_object = env.objc.borrow::<NSDateHostObject>(this);
    let another_date_host_object = env.objc.borrow::<NSDateHostObject>(anotherDate);
    from_rust_ordering(host_object.time_interval.total_cmp(&another_date_host_object.time_interval))
}

// NSCopying implementation
- (id)copyWithZone:(NSZonePtr)_zone {
    retain(env, this)
}

- (id)description {
    let time_interval = env.objc.borrow::<NSDateHostObject>(this).time_interval;
    let greg_date = CFAbsoluteTimeGetGregorianDate(env, time_interval, nil);
    // Format similar to NSDate description: "YYYY-MM-DD HH:MM:SS +0000"
    let year = greg_date.year;
    let month = greg_date.month;
    let day = greg_date.day;
    let hours = greg_date.hours;
    let minutes = greg_date.minutes;
    let seconds = greg_date.seconds;
    let secs_int = seconds as i32;
    // TODO: Use actual timezone instead of +0000
    let desc = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} +0000",
        year, month, day, hours, minutes, secs_int
    );
    let desc_string = from_rust_string(env, desc);
    autorelease(env, desc_string)
}

@end

};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Environment;

    #[test]
    fn phase28_reference_interval_only_applies_to_absent_date() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let a: id = msg_class![env; NSDate alloc];
        let a: id = msg![env; a initWithTimeIntervalSinceReferenceDate:28.0f64];
        let b: id = msg_class![env; NSDate alloc];
        let b: id = msg![env; b initWithTimeIntervalSinceReferenceDate:37.0f64];
        for (base, expected) in [(nil, 9.0), (a, 37.0)] {
            let c: id = msg_class![env; NSDate alloc];
            let c: id = msg![env; c initWithTimeInterval:9.0f64 sinceDate:base];
            let value: f64 = msg![env; c timeIntervalSinceReferenceDate];
            assert_eq!(value, expected);
            release(env, c);
        }
        let diff: f64 = msg![env; a timeIntervalSinceDate:b];
        let probe: f64 = msg![env; a timeIntervalSinceDate:nil];
        let reverse: f64 = msg![env; b timeIntervalSinceDate:a];
        let equal: f64 = msg![env; b timeIntervalSinceDate:b];
        assert_eq!((diff, reverse, equal, probe), (-9.0, 9.0, 0.0, 28.0));
        release(env, a);
        release(env, b);
        env.mem.free(stack);
    }

    #[test]
    fn date_keyed_archive_round_trip_preserves_reference_interval() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        // Keyed archiving forwards Objective-C arguments through the guest ABI,
        // so the synthetic thread needs stack space for those nested calls.
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let date: id = msg_class![env; NSDate dateWithTimeIntervalSinceReferenceDate:12345.25f64];
        let data: id = msg_class![env; NSKeyedArchiver archivedDataWithRootObject:date];
        let decoded: id = msg_class![env; NSKeyedUnarchiver unarchiveObjectWithData:data];
        let actual: f64 = msg![env; decoded timeIntervalSinceReferenceDate];
        assert_eq!(actual, 12345.25);
        release(env, pool);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn distant_boundary_dates_survive_autorelease_pool_drains() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let first_pool: id = msg_class![env; NSAutoreleasePool new];
        let future: id = msg_class![env; NSDate distantFuture];
        let past: id = msg_class![env; NSDate distantPast];
        release(env, first_pool);

        let second_pool: id = msg_class![env; NSAutoreleasePool new];
        let future_again: id = msg_class![env; NSDate distantFuture];
        let past_again: id = msg_class![env; NSDate distantPast];
        assert_eq!(future, future_again);
        assert_eq!(past, past_again);
        let future_time: f64 = msg![env; future_again timeIntervalSince1970];
        let past_time: f64 = msg![env; past_again timeIntervalSince1970];
        assert!(future_time > past_time);
        release(env, second_pool);
    }
}
