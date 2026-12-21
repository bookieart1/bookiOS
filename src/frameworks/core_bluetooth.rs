//! CoreBluetooth availability for guests without an emulated radio.
//! No host scan, permission request, or emulated connection is made.
use crate::dyld::HostDylib;
use crate::objc::{id, msg, msg_class, msg_super, nil, objc_classes, ClassExports, HostObject, NSZonePtr};

pub const DYLIB: HostDylib = HostDylib {
    path: "/System/Library/Frameworks/CoreBluetooth.framework/CoreBluetooth",
    aliases: &[],
    class_exports: &[CLASSES],
    constant_exports: &[],
    function_exports: &[],
};

struct Central {
    delegate: id,
    queue: crate::mem::MutVoidPtr,
    pending: usize,
    active: bool,
}
impl HostObject for Central {}

fn deliver_connected(env: &mut crate::Environment, manager: id) {
    loop {
        let state = env.objc.borrow_mut::<Central>(manager);
        if state.pending == 0 {
            state.active = false;
            break;
        }
        state.pending -= 1;
        let delegate = state.delegate;
        if delegate == nil || !env.objc.object_has_method_named(
            &env.mem, delegate, "centralManager:didRetrieveConnectedPeripherals:",
        ) {
            continue;
        }
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let devices: id = msg_class![env; NSArray array];
        () = msg![env; delegate centralManager:manager didRetrieveConnectedPeripherals:devices];
        () = msg![env; pool drain];
    }
}

const CLASSES: ClassExports = objc_classes! {
(env, this, _cmd);

@implementation CBCentralManager: NSObject
+ (id)allocWithZone:(NSZonePtr)_zone {
    env.objc.alloc_object(this, Box::new(Central { delegate: nil, queue: crate::mem::MutVoidPtr::null(), pending: 0, active: false }), &mut env.mem)
}

- (id)initWithDelegate:(id)delegate queue:(id)_queue {
    let queue = _queue.cast_void();
    crate::libc::dispatch::dispatch_retain(env, queue);
    let host = env.objc.borrow_mut::<Central>(this);
    host.delegate = delegate;
    let prior = std::mem::replace(&mut host.queue, queue);
    crate::libc::dispatch::dispatch_release(env, prior);
    // The scheduler has no dispatch queues. Report unsupported on a later
    // main-loop turn, after the owner has installed this manager.
    let run_loop: id = msg_class![env; NSRunLoop mainRunLoop];
    let selector = env.objc.lookup_selector("_touchHLEReportRadioState:").unwrap();
    crate::frameworks::foundation::ns_run_loop::add_perform_request(
        env, run_loop, this, selector, nil, Some(0.0), false,
    );
    this
}
- (())dealloc {
    let queue = env.objc.borrow::<Central>(this).queue;
    crate::libc::dispatch::dispatch_release(env, queue);
    msg_super![env; this dealloc]
}
// The original API delivers the connected device list via the delegate.
// An emulator with no Bluetooth devices has a genuinely empty list.
- (())retrieveConnectedPeripherals {
    let state = env.objc.borrow_mut::<Central>(this);
    state.pending = state.pending.checked_add(1).unwrap();
    if state.active {
        return;
    }
    state.active = true;
    let queue = state.queue;
    let selector = env.objc.lookup_selector("_touchHLEConnectedDevices:").unwrap();
    if crate::libc::dispatch::is_main_queue(env, queue) {
        let run_loop: id = msg_class![env; NSRunLoop mainRunLoop];
        crate::frameworks::foundation::ns_run_loop::add_perform_request(
            env, run_loop, this, selector, nil, Some(0.0), false,
        );
    } else {
        // One cooperative worker per outstanding batch for this manager.
        // A caller on the main thread may be waiting for its delegate.
        crate::frameworks::foundation::ns_thread::detach_new_thread_inner(
            env, selector, this, nil, false,
        );
    }
}
- (())_touchHLEConnectedDevices:(id)_arg {
    let queue = env.objc.borrow::<Central>(this).queue;
    if crate::libc::dispatch::is_main_queue(env, queue) {
        deliver_connected(env, this);
    } else {
        crate::libc::dispatch::with_queue(env, queue, |env| deliver_connected(env, this));
    }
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

#[cfg(test)]
#[test]
fn phase28_unsupported_radio_defers_and_serializes_retrieval() {
    let env = &mut crate::Environment::new_fake_for_test_with_thread();
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let manager: id = msg_class![env; CBCentralManager alloc];
    let manager: id = msg![env; manager initWithDelegate:nil queue:nil];
    () = msg![env; manager retrieveConnectedPeripherals];
    () = msg![env; manager retrieveConnectedPeripherals];
    let handler = env.objc.lookup_selector("_touchHLEConnectedDevices:").unwrap();
    let run_loop: id = msg_class![env; NSRunLoop mainRunLoop];
    assert_eq!(crate::frameworks::foundation::ns_run_loop::pending_perform_request_count(
        env, run_loop, manager, handler), 1);
    assert_eq!(env.objc.borrow::<Central>(manager).pending, 2);
    let state: i32 = msg![env; manager state];
    assert_eq!(state, 2);
    crate::objc::release(env, manager);
    crate::objc::release(env, pool);
}
