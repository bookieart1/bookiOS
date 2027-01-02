/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `CFRunLoopTimer`.
//!
//! It's toll-free bridged with `NSTimer`.

use crate::abi::CallFromHost;
use crate::abi::GuestFunction;
use crate::dyld::{export_c_func, FunctionExports};
use crate::frameworks::core_foundation::cf_allocator::{kCFAllocatorDefault, CFAllocatorRef};
use crate::frameworks::core_foundation::cf_run_loop::{CFRunLoopMode, CFRunLoopRef};
use crate::frameworks::core_foundation::time::{CFAbsoluteTime, CFTimeInterval};
use crate::frameworks::core_foundation::CFIndex;
use crate::frameworks::foundation::ns_timer;
use crate::mem::{MutPtr, MutVoidPtr, SafeRead};
use crate::objc::{
    id, msg, msg_class, nil, objc_classes, Class, ClassExports, HostObject, NSZonePtr,
};
use crate::Environment;

type CFRunLoopTimerRef = super::CFTypeRef;
type CFOptionFlags = u32;

// void (*void)(CFRunLoopTimerRef timer, void *info)
type CFRunLoopTimerCallBack = GuestFunction;

#[repr(C, packed)]
pub struct CFRunLoopTimerContext {
    version: CFIndex,
    info: MutVoidPtr,
    retain_callback: GuestFunction,
    release_callback: GuestFunction,
    copy_desc_callback: GuestFunction,
}
unsafe impl SafeRead for CFRunLoopTimerContext {}

fn CFRunLoopTimerCreate(
    env: &mut Environment,
    allocator: CFAllocatorRef,
    fire_date: CFAbsoluteTime,
    interval: CFTimeInterval,
    flags: CFOptionFlags,
    order: CFIndex,
    callout: CFRunLoopTimerCallBack,
    context_ptr: MutPtr<CFRunLoopTimerContext>,
) -> CFRunLoopTimerRef {
    assert!(allocator == kCFAllocatorDefault || env.mem.read(allocator).is_system_default()); // unimplemented
    assert_eq!(flags, 0);
    assert_eq!(order, 0);

    let mut cleanup = GuestFunction::null_ptr();
    let info: MutVoidPtr = if !context_ptr.is_null() {
        let context = env.mem.read(context_ptr);
        let version = context.version;
        assert_eq!(version, 0);

        cleanup = context.release_callback;
        let retain = context.retain_callback;
        if retain.to_ptr().is_null() {
            context.info
        } else {
            retain.call_from_host(env, (context.info,))
        }
    } else {
        MutVoidPtr::null()
    };

    let target: id = msg_class![env; _touchHLE_CFTimerTarget alloc];
    let target: id = msg![env; target initWithCallout:callout info:info];

    env.objc.borrow_mut::<CFTimerTargetHostObject>(target).cleanup = cleanup;
    let selector = env.objc.lookup_selector("timerFireMethod:").unwrap();

    // The CF Create rule gives the caller its own reference, independent of
    // the run loop and any autorelease pool active during construction.
    let class = env.objc.get_known_class("NSTimer", &mut env.mem);
    let timer = ns_timer::new_timer(env, class, interval, target, selector, nil, interval > 0.0);
    CFRunLoopTimerSetNextFireDate(env, timer, fire_date);
    crate::objc::release(env, target); // The timer retained its callback adapter.
    timer
}

fn CFRunLoopAddTimer(
    env: &mut Environment,
    run_loop: CFRunLoopRef,
    timer: CFRunLoopTimerRef,
    mode: CFRunLoopMode,
) {
    let run_loop_class: Class = msg![env; run_loop class];
    assert_eq!(
        run_loop_class,
        env.objc.get_known_class("NSRunLoop", &mut env.mem)
    );

    () = msg![env; run_loop addTimer:timer forMode:mode];
}

fn CFRunLoopTimerSetNextFireDate(
    env: &mut Environment, timer: CFRunLoopTimerRef, when: CFAbsoluteTime,
) {
    if !CFRunLoopTimerIsValid(env, timer) {
        return;
    }
    let now = std::time::SystemTime::now()
        .duration_since(super::time::apple_epoch()).unwrap_or_default().as_secs_f64();
    ns_timer::set_delay(env, timer, when - now);
}

fn CFRunLoopTimerInvalidate(env: &mut Environment, timer: CFRunLoopTimerRef) {
    () = msg![env; timer invalidate];
}

fn CFRunLoopTimerIsValid(env: &mut Environment, timer: CFRunLoopTimerRef) -> bool {
    msg![env; timer isValid]
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(CFRunLoopTimerCreate(_, _, _, _, _, _, _)),
    export_c_func!(CFRunLoopAddTimer(_, _, _)),
    export_c_func!(CFRunLoopTimerSetNextFireDate(_, _)),
    export_c_func!(CFRunLoopTimerInvalidate(_)),
    export_c_func!(CFRunLoopTimerIsValid(_)),
];

/// Belongs to _touchHLE_CFTimerTarget
struct CFTimerTargetHostObject {
    cleanup: GuestFunction,
    callout: GuestFunction,
    info: MutVoidPtr,
}
impl HostObject for CFTimerTargetHostObject {}

/// _touchHLE_CFTimerTarget serves as a convenience
/// object for performing a callout from a timer.
pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation _touchHLE_CFTimerTarget: NSObject

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::new(CFTimerTargetHostObject {
        cleanup: GuestFunction::null_ptr(),
        callout: GuestFunction::null_ptr(),
        info: MutVoidPtr::null()
    });
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

- (id)initWithCallout:(GuestFunction)callout info:(MutVoidPtr)info {
    let host_object: &mut CFTimerTargetHostObject = env.objc.borrow_mut(this);
    host_object.callout = callout;
    host_object.info = info;
    this
}

- (())dealloc {
    let host = env.objc.borrow::<CFTimerTargetHostObject>(this);
    let (cleanup, info) = (host.cleanup, host.info);
    if !cleanup.to_ptr().is_null() {
        let _: () = cleanup.call_from_host(env, (info,));
    }
    env.objc.dealloc_object(this, &mut env.mem)
}

- (())timerFireMethod:(id)timer { // NSTimer *
    let &CFTimerTargetHostObject {
        callout,
        info,
        ..
    } = env.objc.borrow(this);
    () = callout.call_from_host(env, (timer, info));
}

@end

};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frameworks::core_foundation::CFRelease;
    use crate::frameworks::foundation::{ns_run_loop, ns_string};
    use crate::objc::release;

    #[test]
    fn phase33_first_fire_date_is_independent_of_repeat_period() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let now = std::time::SystemTime::now()
            .duration_since(super::super::time::apple_epoch()).unwrap().as_secs_f64();
        let timer = CFRunLoopTimerCreate(env, kCFAllocatorDefault, now + 120., 0.1,
            0, 0, GuestFunction::null_ptr(), MutPtr::null());
        let next = ns_timer::test_deadline(env, timer).unwrap();
        assert!(next > std::time::Instant::now() + std::time::Duration::from_secs(110));
        CFRunLoopTimerInvalidate(env, timer);
        CFRelease(env, timer);
    }

    #[test]
    fn phase28_cf_reschedule_preserves_interval_and_cannot_revive_invalid_timer() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let timer = CFRunLoopTimerCreate(
            env, kCFAllocatorDefault, 0., 5., 0, 0, GuestFunction::null_ptr(), MutPtr::null(),
        );
        let now: f64 = msg_class![env; NSDate timeIntervalSinceReferenceDate];
        CFRunLoopTimerSetNextFireDate(env, timer, now + 30.);
        let interval: f64 = msg![env; timer timeInterval];
        assert_eq!(interval, 5.);
        assert!(CFRunLoopTimerIsValid(env, timer));
        CFRunLoopTimerInvalidate(env, timer);
        CFRunLoopTimerSetNextFireDate(env, timer, now);
        assert!(!CFRunLoopTimerIsValid(env, timer));
        CFRelease(env, timer);
        release(env, pool);
        env.mem.free(stack);
    }

    #[test]
    fn phase26e_timer_create_survives_the_factory_pool() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let timer = CFRunLoopTimerCreate(
            env, kCFAllocatorDefault, 0.0, 0.1, 0, 0, GuestFunction::null_ptr(), MutPtr::null(),
        );
        release(env, pool);
        assert!(env.objc.get_host_object(timer).is_some());
        assert!(CFRunLoopTimerIsValid(env, timer));
        CFRelease(env, timer);
        assert!(env.objc.get_host_object(timer).is_none());
    }

    #[test]
    fn phase26e_timer_invalidate_and_release_inside_callback() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let run_loop: id = msg_class![env; NSRunLoop currentRunLoop];
        let mode = ns_string::get_static_str(env, ns_run_loop::NSDefaultRunLoopMode);
        let timer = CFRunLoopTimerCreate(
            env, kCFAllocatorDefault, 0.0, 0.1, 0, 0, GuestFunction::null_ptr(), MutPtr::null(),
        );
        CFRunLoopAddTimer(env, run_loop, timer, mode);
        release(env, pool);
        let pool: id = msg_class![env; NSAutoreleasePool new];
        // Model the run-loop snapshot and the firing guard around guest code.
        crate::objc::retain(env, timer);
        crate::objc::retain(env, timer);
        CFRunLoopTimerInvalidate(env, timer);
        assert!(!ns_run_loop::contains_timer(env, run_loop, timer, mode));
        CFRelease(env, timer);
        release(env, timer);
        assert!(env.objc.get_host_object(timer).is_some());
        release(env, timer);
        assert!(env.objc.get_host_object(timer).is_none());
        release(env, pool);
    }
}
