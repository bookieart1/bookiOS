//! CoreBluetooth availability for guests without an emulated radio.
//! No host scan, permission request, or emulated connection is made.
use crate::dyld::HostDylib;
use crate::objc::{id, msg, msg_class, nil, objc_classes, ClassExports, HostObject, NSZonePtr};

pub const DYLIB: HostDylib = HostDylib {
    path: "/System/Library/Frameworks/CoreBluetooth.framework/CoreBluetooth",
    aliases: &[],
    class_exports: &[CLASSES],
    constant_exports: &[],
    function_exports: &[],
};

struct Central {
    delegate: id,
}
impl HostObject for Central {}

const CLASSES: ClassExports = objc_classes! {
(env, this, _cmd);

@implementation CBCentralManager: NSObject
+ (id)allocWithZone:(NSZonePtr)_zone {
    env.objc.alloc_object(this, Box::new(Central { delegate: nil }), &mut env.mem)
}

- (id)initWithDelegate:(id)delegate queue:(id)_queue {
    env.objc.borrow_mut::<Central>(this).delegate = delegate;
    // The scheduler has no dispatch queues. Report unsupported on a later
    // main-loop turn, after the owner has installed this manager.
    let run_loop: id = msg_class![env; NSRunLoop mainRunLoop];
    let selector = env.objc.lookup_selector("_touchHLEReportRadioState:").unwrap();
    crate::frameworks::foundation::ns_run_loop::add_perform_request(
        env, run_loop, this, selector, nil, Some(0.0), false,
    );
    this
}
- (id)delegate {
    env.objc.borrow::<Central>(this).delegate
}
- (())setDelegate:(id)value {
    env.objc.borrow_mut::<Central>(this).delegate = value;
}
- (i32)state {
    2 // CBCentralManagerStateUnsupported
}
// This manager always reports an unsupported radio. There is no scan
// to cancel. Stopping must leave the pending state callback intact.
- (())stopScan {
}

- (())_touchHLEReportRadioState:(id)_arg {
    let delegate = env.objc.borrow::<Central>(this).delegate;
    if delegate != nil {
        () = msg![env; delegate centralManagerDidUpdateState:this];
    }
}
@end
};

#[cfg(test)]
#[test]
fn phase23_no_radio_schedules_state() {
    let env = &mut crate::Environment::new_fake_for_test_with_thread();
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let manager: id = msg_class![env; CBCentralManager alloc];
    let manager: id = msg![env; manager initWithDelegate:nil queue:nil];
    let state: i32 = msg![env; manager state];
    assert_eq!(state, 2);
    let run_loop: id = msg_class![env; NSRunLoop mainRunLoop];
    let selector = env.objc.lookup_selector("_touchHLEReportRadioState:").unwrap();
    assert_eq!(crate::frameworks::foundation::ns_run_loop::pending_perform_request_count(
        env, run_loop, manager, selector), 1);
    crate::objc::release(env, manager);
    crate::objc::release(env, pool);
}

#[cfg(test)]
#[test]
fn phase28_stopping_an_idle_scan_is_idempotent_and_keeps_status_callback() {
    let env = &mut crate::Environment::new_fake_for_test_with_thread();
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let manager: id = msg_class![env; CBCentralManager alloc];
    let manager: id = msg![env; manager initWithDelegate:nil queue:nil];
    for _ in 0..2 {
        () = msg![env; manager stopScan];
        let state: i32 = msg![env; manager state];
        assert_eq!(state, 2);
    }
    let run_loop: id = msg_class![env; NSRunLoop mainRunLoop];
    let selector = env.objc.lookup_selector("_touchHLEReportRadioState:").unwrap();
    assert_eq!(crate::frameworks::foundation::ns_run_loop::pending_perform_request_count(
        env, run_loop, manager, selector), 1);
    crate::objc::release(env, manager);
    crate::objc::release(env, pool);
}
