/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Handling of Objective-C messaging (`objc_msgSend` and friends).
//!
//! Resources:
//! - Apple's [Objective-C Runtime Programming Guide](https://developer.apple.com/library/archive/documentation/Cocoa/Conceptual/ObjCRuntimeGuide/Articles/ocrtHowMessagingWorks.html)
//! - [Apple's documentation of `objc_msgSend`](https://developer.apple.com/documentation/objectivec/1456712-objc_msgsend)
//! - Mike Ash's [objc_msgSend's New Prototype](https://www.mikeash.com/pyblog/objc_msgsends-new-prototype.html)
//! - Peter Steinberger's [Calling Super at Runtime in Swift](https://steipete.com/posts/calling-super-at-runtime/) explains `objc_msgSendSuper2`

use super::{id, nil, Class, ObjC, IMP, SEL};
use crate::abi::{CallFromHost, GuestRet};
use crate::environment::ThreadId;
use crate::libc::pthread::cond::{
    pthread_cond_broadcast, pthread_cond_destroy, pthread_cond_init, pthread_cond_t,
    pthread_cond_wait,
};
use crate::libc::pthread::mutex::{
    pthread_mutex_destroy, pthread_mutex_init, pthread_mutex_lock, pthread_mutex_t,
    pthread_mutex_unlock,
};
use crate::mem::{guest_size_of, ConstPtr, MutPtr, MutVoidPtr, SafeRead};
use crate::objc::classes::InitializationStatus;
use crate::objc::methods::Method;
use crate::Environment;
use std::any::TypeId;

pub(super) struct ThreadInitializer {
    mutex: MutPtr<pthread_mutex_t>,
    cond: MutPtr<pthread_cond_t>,
    tid: ThreadId,
    waiters: u32,
}

fn literal_fits(start: u32, size: u32, address: u32) -> bool {
    address % 4 == 0 && address.checked_sub(start)
        .and_then(|offset| offset.checked_add(20)).is_some_and(|end| end <= size)
}

// Guest-linked Blocks runtimes supply their own Objective-C classes and
// methods. Static global literals never went through NSObject allocation.
// Initialize their class and leave dispatch, copying and ownership to it.
fn guest_block_instance(env: &Environment, receiver: id, class: Class) -> bool {
    // Called only for receivers without host storage.
    // PLBlocks also owns its stack and heap representations, including
    // the transitions between them. Dispatch only for real linked classes.
    if env.objc.get_host_object(class).is_some_and(|host|
        host.as_any().is::<super::ClassHostObject>())
        && env.objc.classes.get("PLBlock").is_some_and(|&base|
            env.objc.class_is_subclass_of(class, base))
    {
        return true;
    }
    let address = receiver.to_bits();
    env.bins.iter().any(|bin| {
        let in_section = |name: &str, addr: u32, bytes: u32| bin.sections.iter().any(|s|
            s.name == name && addr.checked_sub(s.addr)
                .and_then(|off| off.checked_add(bytes)).is_some_and(|end| end <= s.size));
        bin.sections.iter().any(|s| matches!(s.name.as_str(), "__data" | "__const")
            && literal_fits(s.addr, s.size, address))
            && in_section("__objc_data", class.to_bits(), 20)
            && env.objc.try_get_class_name(class).is_some()
            && env.mem.read(receiver.cast::<u32>() + 1) & (1 << 28) != 0
            && in_section("__text", env.mem.read(receiver.cast::<u32>() + 3) & !1, 2)
    })
}

#[test]
fn static_literal_fits_entire_header() {
    assert!(literal_fits(0x1000, 24, 0x1004));
    assert!(!literal_fits(0x1000, 23, 0x1004));
    assert!(!literal_fits(0x1000, 24, 0xffc));
    assert!(!literal_fits(0x1000, 24, 0x1001));
    assert!(!literal_fits(0, 24, u32::MAX - 3));
}

pub fn maybe_initialize_class(env: &mut Environment, receiver: id) {
    let Some(class_host_object) = env.objc.get_host_object(receiver) else {
        let isa = ObjC::try_read_isa(receiver, &env.mem).unwrap_or(nil);
        let class_name = env
            .objc
            .try_get_class_name(receiver)
            .or_else(|| env.objc.try_get_class_name(isa))
            .unwrap_or("<unregistered>");
        let detail = format!(
            "maybe_initialize_class missing-host-object receiver={:#010x} isa={:#010x} class={class_name:?}",
            receiver.to_bits(),
            isa.to_bits()
        );
        env.diagnostic_campaign_event(
            "class-host-map",
            &detail,
            [receiver.to_bits(), isa.to_bits(), 0, 0, 0, 0, 0, 0],
        );
        panic!("Class initialization requires a registered receiver {receiver:?}");
    };
    let Some(&super::ClassHostObject {
        superclass,
        is_metaclass,
        is_initialized,
        ..
    }) = class_host_object.as_any().downcast_ref()
    else {
        // If it's here, there's one of two cases:
        //
        // 1: The receiver is an instance. The class should then have already
        // called +initialize since you need to call +alloc to create an
        // instance (this also needs to be upheld for instances created with
        // class_createInstance(), whenever we implement that)
        //
        // 2: The reciever is a fake/unimplemented class. There's no reason to
        // send +initialize to those, so we don't bother.
        return;
    };

    if is_metaclass || is_initialized == InitializationStatus::Initialized {
        // On the offchance that this is a metaclass, we don't need to send
        // +initialize to it. We also don't need to send it if the class is
        // already initialized.
        return;
    }

    // This class is not initialized, but there might be classes above it in the
    // hierarchy that also need to be checked, so check those first.
    if !superclass.is_null() {
        maybe_initialize_class(env, superclass);
    }

    // Initializing a superclass may have reentered this subclass.
    let is_initialized = env.objc.borrow::<super::ClassHostObject>(receiver).is_initialized;
    if is_initialized == InitializationStatus::Initialized {
        return;
    }

    if is_initialized == InitializationStatus::Initializing {
        let ThreadInitializer {
            mutex, cond, tid, ..
        } = *env.objc.initializer_threads.get(&receiver).unwrap();

        // The current thread is already initializing, so let it call other
        // messages while it does so.
        if tid == env.current_thread {
            return;
        }

        env.objc
            .initializer_threads
            .get_mut(&receiver)
            .unwrap()
            .waiters += 1;
        // We are waiting for another thread to initialize, wait for it to
        // broadcast that it has finished.
        pthread_mutex_lock(env, mutex);
        loop {
            let class_host_object = env.objc.get_host_object(receiver).unwrap();
            let &super::ClassHostObject { is_initialized, .. } =
                class_host_object.as_any().downcast_ref().unwrap();
            if is_initialized == InitializationStatus::Initialized {
                break;
            }
            pthread_cond_wait(env, cond, mutex);
        }
        pthread_mutex_unlock(env, mutex);

        let ThreadInitializer {
            ref mut waiters, ..
        } = *env.objc.initializer_threads.get_mut(&receiver).unwrap();
        *waiters -= 1;
        if *waiters == 0 {
            // We're the last waiter for this initialize, so clean up state on
            // the way out.
            pthread_cond_destroy(env, cond);
            pthread_mutex_destroy(env, mutex);
            env.objc.initializer_threads.remove(&receiver);
        }
    } else {
        log_dbg!(
            "Initializing {:?} on thread {}",
            env.objc.try_get_class_name(receiver),
            env.current_thread
        );
        // Guest root classes need not inherit NSObject or implement
        // +initialize. Preserve inherited initializers for subclasses.
        if !env.objc.object_has_method_named(&env.mem, receiver, "initialize") {
            env.objc.borrow_mut::<super::ClassHostObject>(receiver).is_initialized =
                InitializationStatus::Initialized;
            return;
        }
        let regs = *env.cpu.regs();

        let mutex = env.mem.alloc(guest_size_of::<pthread_mutex_t>()).cast();
        let cond = env.mem.alloc(guest_size_of::<pthread_cond_t>()).cast();
        pthread_mutex_init(env, mutex, ConstPtr::null());
        pthread_cond_init(env, cond, ConstPtr::null());
        env.objc.initializer_threads.insert(
            receiver,
            ThreadInitializer {
                mutex,
                cond,
                tid: env.current_thread,
                waiters: 0,
            },
        );

        let super::ClassHostObject { is_initialized, .. } = env.objc.borrow_mut(receiver);
        *is_initialized = InitializationStatus::Initializing;
        () = msg![env; receiver initialize];
        let super::ClassHostObject { is_initialized, .. } = env.objc.borrow_mut(receiver);
        *is_initialized = InitializationStatus::Initialized;
        env.cpu.regs_mut().copy_from_slice(&regs);
        log_dbg!(
            "Done initializing {:?} on thread {}",
            env.objc.try_get_class_name(receiver),
            env.current_thread
        );
        if env.objc.initializer_threads.get(&receiver).unwrap().waiters == 0 {
            // Nobody ended up waiting for this initializer, so we can just
            // destroy it.
            pthread_cond_destroy(env, cond);
            pthread_mutex_destroy(env, mutex);
            env.objc.initializer_threads.remove(&receiver);
        } else {
            pthread_mutex_lock(env, mutex);
            pthread_cond_broadcast(env, cond);
            pthread_mutex_unlock(env, mutex);
        }
    }
}

// OpenFeint's offline orientation helper is a local membership test.
// Preserve normal dispatch if the original SDK is loaded. Its overlay
// restrictions are irrelevant when no OpenFeint UI is present.
type OrientationHelper = fn(&mut Environment, id, SEL, i32, ConstPtr<i32>, u32) -> bool;
const OFFLINE_ORIENTATION: OrientationHelper = |env, _, _, requested, list, count| {
    if list.is_null() || !(1..=4).contains(&requested) { return false; }
    assert!(count <= 1024, "implausible orientation list length {count}");
    (0..count).any(|i| env.mem.read(list + i) == requested)
};

/// Lookup the implementation of a method for a given class.
/// This does not (and cannot) perform type checking!
/// The is_super arg skips the first class if set.
/// The receiver arg is purely for logging and can be set to nil if the lookup
/// did not originate from a message.
pub fn lookup_imp_for_class(
    env: &mut Environment,
    orig_class: Class,
    selector: SEL,
    receiver: id,
    is_super: bool,
    forwarded_result: &mut u32,
) -> Option<IMP> {
    let mut class = orig_class;
    loop {
        if class == nil {
            assert!(class != orig_class);

            let (name, is_metaclass) = {
                let class_host_object = env.objc.get_host_object(orig_class).unwrap();
                let class_host_object = class_host_object
                    .as_any()
                    .downcast_ref::<super::ClassHostObject>()
                    .unwrap();
                (class_host_object.name.clone(), class_host_object.is_metaclass)
            };
            let selector_name = selector.as_str(&env.mem).to_owned();

            if receiver != nil {
                // Only ordinary instance sends can enter this bounded forwarding
                // path. Keep reflection, super sends and missing hooks strict.
                if !is_super && !is_metaclass
                    && !matches!(selector_name.as_str(), "methodSignatureForSelector:" | "forwardInvocation:")
                    && env.objc.class_has_method_named(orig_class, "forwardInvocation:")
                    && env.objc.class_has_method_named(orig_class, "methodSignatureForSelector:")
                {
                    if let Some(word) = crate::frameworks::foundation::ns_invocation::try_forward_word(env, receiver, selector) {
                        *forwarded_result = word;
                        return None;
                    }
                }
                env.diagnostic_dispatch_failure(receiver, orig_class, &selector_name);
                panic!(
                    "{} {:?} ({}class \"{}\", {:?}){} does not respond to selector \"{}\"!",
                    if is_metaclass { "Class" } else { "Object" },
                    receiver,
                    if is_metaclass { "meta" } else { "" },
                    name,
                    orig_class,
                    if is_super { "'s superclass" } else { "" },
                    selector_name,
                );
            } else {
                panic!(
                    "Instances of {}class \"{}\" ({:?}){} does not respond to selector \"{}\"!",
                    if is_metaclass { "meta" } else { "" },
                    name,
                    orig_class,
                    if is_super { "'s superclass" } else { "" },
                    selector_name,
                );
            }
        }

        let host_object = env.objc.get_host_object(class).unwrap();

        if let Some(&super::ClassHostObject {
            superclass,
            ref methods,
            ref name,
            ..
        }) = host_object.as_any().downcast_ref()
        {
            // Skip method lookup on first iteration if this is the super-call
            // variant of objc_msgSend (look up the superclass first)
            if is_super && class == orig_class {
                class = superclass;
                continue;
            }

            if let Some(Method { imp, .. }) = methods.get(&selector) {
                log_dbg!("Found method on: {}", name);
                return Some(imp.clone());
            } else {
                class = superclass;
            }
        } else if let Some(&super::UnimplementedClass {
            ref name,
            is_metaclass,
        }) = host_object.as_any().downcast_ref()
        {
            // Class-introspection queries are valid even when the represented
            // framework class itself is not implemented. Let NSObject answer
            // this one inherited query; all other use of the placeholder keeps
            // the existing fail-fast behavior.
            // Only inspect the selector string on the placeholder path.
            // Ordinary method lookup already uses the interned selector.
            if is_metaclass && selector.as_str(&env.mem) == "instancesRespondToSelector:" {
                let ns_object = env.objc.get_known_class("NSObject", &mut env.mem);
                class = ObjC::read_isa(ns_object, &env.mem);
                continue;
            }
            panic!(
                "Class \"{}\" ({:?}) is unimplemented. Lookup to {} method \"{}\".",
                name,
                class,
                if is_metaclass { "class" } else { "instance" },
                selector.as_str(&env.mem),
            );
        } else if let Some(&super::FakeClass {
            ref name,
            is_metaclass,
        }) = host_object.as_any().downcast_ref()
        {
            if is_metaclass && name == "OpenFeint"
                && selector.as_str(&env.mem) == "shouldAutorotateToInterfaceOrientation:withSupportedOrientations:andCount:" {
                return Some(IMP::Host(&OFFLINE_ORIENTATION));
            }
            let name = name.clone();
            let occurrence = env.objc.next_fake_lookup_occurrence(class, selector);
            if occurrence <= 32 || occurrence.is_power_of_two() {
                if occurrence <= 32 {
                    log!(
                        "Lookup for faked class \"{}\" ({:?}) {} method \"{}\". Behaving as if message was sent to nil.",
                        name,
                        class,
                        if is_metaclass { "class" } else { "instance" },
                        selector.as_str(&env.mem),
                    );
                } else {
                    log!(
                        "Lookup for faked class \"{}\" ({:?}) {} method \"{}\" (occurrence #{occurrence}; intermediate identical lookups omitted). Behaving as if message was sent to nil.",
                        name,
                        class,
                        if is_metaclass { "class" } else { "instance" },
                        selector.as_str(&env.mem),
                    );
                }
            }
            return None;
        } else {
            if receiver != nil {
                panic!(
                    "Item {class:?} in superclass chain of object {receiver:?}'s class {orig_class:?} has an unexpected host object type."
                );
            } else {
                panic!(
                    "Item {class:?} in superclass chain of class {orig_class:?} has an unexpected host object type."
                );
            }
        }
    }
}

// Preserve the end of long teardown sequences without logging guest values.
#[cfg(windows)]
thread_local! {
    static QUIT_CALLS: std::cell::RefCell<std::collections::VecDeque<(usize, id, String, u32)>> =
        std::cell::RefCell::new(std::collections::VecDeque::new());
}
#[cfg(windows)]
pub(crate) fn dump_quit_calls() {
    QUIT_CALLS.with(|calls| {
        for (thread, receiver, selector, caller) in calls.borrow().iter() {
            log!("quit-call t={thread} {receiver:?} {selector} lr={caller:#x}");
        }
    });
}

/// The core implementation of `objc_msgSend`, the main function of Objective-C.
///
/// Note that while only two parameters (usually receiver and selector) are
/// defined by the wrappers over this function, a call to an `objc_msgSend`
/// variant may have additional arguments to be forwarded (or rather, left
/// untouched) by `objc_msgSend` when it tail-calls the method implementation it
/// looks up. This is invisible to the Rust type system; we're relying on
/// [crate::abi::CallFromGuest] here.
///
/// Similarly, the return value of `objc_msgSend` is whatever value is returned
/// by the method implementation. We are relying on CallFromGuest not
/// overwriting it.
#[allow(non_snake_case)]
fn objc_msgSend_inner(
    env: &mut Environment,
    receiver: id,
    selector: SEL,
    super2: Option<Class>,
    tolerate_type_mismatch: bool,
    skip_initialize: bool,
) {
    #[cfg(windows)]
    if crate::phase1::load_trace::active() {
        crate::phase1::load_trace::note(env.current_thread, selector.as_str(&env.mem), env.cpu.regs()[14]);
    }
    #[cfg(windows)]
    if env.quit_deadline.is_some() && env.options.display_trace && crate::phase1::automated() {
        QUIT_CALLS.with(|calls| {
            let mut calls = calls.borrow_mut();
            if calls.len() == 48 {
                calls.pop_front();
            }
            calls.push_back((env.current_thread, receiver, selector.as_str(&env.mem).to_string(), env.cpu.regs()[14]));
        });
    }
    let diagnostic_call = env.diagnostic_objc_begin(
        receiver.to_bits(),
        selector.as_ptr().to_bits(),
        env.objc.message_type_info.is_some(),
    );
    log_dbg!(
        "Dispatching {} for {:?}",
        selector.as_str(&env.mem),
        receiver
    );
    let message_type_info = env.objc.message_type_info.take();
    #[cfg(windows)]
    if env.options.display_trace && receiver != nil && super2.is_none() {
        trace_dispatch(env, receiver, selector, message_type_info.is_some());
    }

    if receiver == nil {
        // https://developer.apple.com/library/archive/documentation/Cocoa/Conceptual/ObjectiveC/Chapters/ocObjectsClasses.html#//apple_ref/doc/uid/TP30001163-CH11-SW7
        log_dbg!("[nil {}]", selector.as_str(&env.mem));
        env.cpu.regs_mut()[0..2].fill(0);
        env.diagnostic_end(diagnostic_call, false);
        return;
    }

    let orig_class = super2.unwrap_or_else(|| ObjC::read_isa(receiver, &env.mem));
    if orig_class == nil {
        let selector_name = selector.as_str(&env.mem).to_owned();
        env.diagnostic_dispatch_failure(receiver, orig_class, &selector_name);
        panic!(
            "Cannot send selector {:?} to receiver {receiver:?}: its isa is nil (the object may have been deallocated or corrupted)",
            selector_name
        );
    }
    // Only a Block marker can enter the Block ownership path. Ordinary
    // instances need neither a BlockLiteral read nor an owned selector.
    let block_marker = env.objc.is_block_marker(orig_class);
    if super2.is_none() && block_marker {
        let selector_name = selector.as_str(&env.mem).to_owned();
        if let Some(returns_object) = crate::libc::dispatch::try_objc_block_message(
            env,
            receiver.cast(),
            &selector_name,
        ) {
            env.diagnostic_end(diagnostic_call, returns_object);
            return;
        }
    }
    if env.options.direct_instances && super2.is_none() && message_type_info.is_none()
        && env.objc.lookup_selector("init") == Some(selector)
        && env.objc.get_host_object(receiver).is_none()
    {
        env.objc.register_direct_instance(receiver, orig_class, &mut env.mem);
    }
    if !skip_initialize {
        // Block literals can reside on a guest stack or in static storage.
        // Their class is registered, but they are not alloc-created objects.
        // Ordinary instances already ran +initialize on allocation. Inspect
        // their storage once rather than repeating the lookup for each check.
        if block_marker {
            maybe_initialize_class(env, orig_class);
        } else if let Some(host) = env.objc.get_host_object(receiver) {
            if host.as_any().is::<super::ClassHostObject>() {
                maybe_initialize_class(env, receiver);
            }
        } else if guest_block_instance(env, receiver, orig_class) {
            maybe_initialize_class(env, orig_class);
        } else {
            maybe_initialize_class(env, receiver);
        }
    }

    // Traverse the chain of superclasses to find the method implementation.
    let mut forwarded_result = 0;
    let Some(imp) = lookup_imp_for_class(env, orig_class, selector, receiver, super2.is_some(), &mut forwarded_result)
    else {
        // Only a validated one-word proxy result overrides the nil/void path.
        env.cpu.regs_mut()[0..2].copy_from_slice(&[forwarded_result, 0]);
        env.diagnostic_end(diagnostic_call, false);
        return;
    };

    match imp {
        IMP::Host(host_imp) => {
            // TODO: do type checks when calling GuestIMPs too.
            // That requires using Objective-C type strings,
            // rather than Rust types, and should probably
            // warn rather than panicking,
            // because apps might rely on type punning.
            if let Some((sent_type_id, sent_type_desc)) = message_type_info {
                let (expected_type_id, expected_type_desc) = host_imp.type_info();
                if sent_type_id != expected_type_id {
                    if host_imp.accepts_discarded_return(sent_type_id) {
                        log_dbg!(
                            "Discarding the register return from {} with matching arguments",
                            selector.as_str(&env.mem)
                        );
                        host_imp.call_from_guest(env);
                        if diagnostic_call.is_some() {
                            env.diagnostic_end(diagnostic_call, host_imp.returns_object());
                        }
                        return;
                    }
                    let msg = format!(
                        "\
Type mismatch when sending message {} to {:?}!
- Message has type: {:?} / {}
- Method expects type: {:?} / {}",
                        selector.as_str(&env.mem),
                        receiver,
                        sent_type_id,
                        sent_type_desc,
                        expected_type_id,
                        expected_type_desc
                    );
                    if tolerate_type_mismatch {
                        log!("Warning: {}", msg);
                    } else {
                        panic!("{}", msg);
                    }
                }
            }
            host_imp.call_from_guest(env);
            if diagnostic_call.is_some() {
                env.diagnostic_end(diagnostic_call, host_imp.returns_object());
            }
        }
        // We can't create a new stack frame, because that would
        // interfere with pass-through of stack arguments.
        IMP::Guest(guest_imp) => {
            guest_imp.call_without_pushing_stack_frame(env);
            // A guest copyWithZone: can call +allocWithZone: directly, bypassing
            // NSObject +alloc. Only check after a verified pool has parked an object.
            if env.objc.pooled_allocator == Some(selector) && super2.is_none()
                && message_type_info.is_none()
            {
                let obj = id::from_bits(env.cpu.regs()[0]);
                if env.objc.pool_checkout(obj, receiver, &mut env.mem, env.current_thread)
                    && env.options.display_trace {
                    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
                    if N.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 8 {
                        log!("guest zone checkout obj={obj:?} class={}", env.objc.get_class_name(receiver));
                    }
                }
            }
            env.diagnostic_end(diagnostic_call, false);
        }
    }
}

// Keep diagnostic formatting and temporary arrays off the recursive
// dispatch path while the guest or a host implementation is executing.
#[cfg(windows)]
#[inline(never)]
fn trace_dispatch(env: &mut Environment, receiver: id, selector: SEL, internal: bool) {
        let sel = selector.as_str(&env.mem);
        // Stack addresses differ across host coroutines. Compare only messages
        // observed on the same guest thread, and report high water marks.
        thread_local! {
            static DEPTH: std::cell::RefCell<std::collections::HashMap<usize,(usize,usize)>> =
                std::cell::RefCell::new(std::collections::HashMap::new());
        }
        let here = std::ptr::addr_of!(internal) as usize;
        DEPTH.with(|depth| {
            let mut m = depth.borrow_mut();
            let (base, peak) = m.entry(env.current_thread).or_insert((here,0));
            let used = base.saturating_sub(here);
            if used > *peak + 131072 {
                *peak = used;
                log!("host-depth thread={} bytes={} selector={} caller={:#x}", env.current_thread,used,sel,env.cpu.regs()[14]);
            }
        });
        // Skip the Windows UI observer for common collection, value and
        // text messages. This only gates logging, never method dispatch.
        if !matches!(sel, "pointerValue" | "unsignedIntValue" | "objectAtIndex:" | "count" | "objectForKey:" | "addObject:" |
            "countByEnumeratingWithState:objects:count:" | "floatValue" | "intValue" |
            "integerValue" | "doubleValue" | "boolValue" | "hash" | "isEqual:" |
            "isEqualToString:" | "length" | "characterAtIndex:" | "class" |
            "isKindOfClass:" | "respondsToSelector:" | "alloc" | "init" |
            "stringWithFormat:" | "copy" | "setObject:forKey:" | "position" |
            "setPosition:" | "depth" | "setDepth:" | "screenPosition" | "setScreenPosition:") {
        if matches!(sel, "tickRunning:" | "setupFromPos:" | "setCamPosition:" | "calcSpeed2f:::")
            && crate::phase1::automated()
        {
            static CLOCK: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            if CLOCK.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 60 {
                let r = env.cpu.regs();
                log!("step28 {sel} arg={} next={} lr={:#x}",
                    f32::from_bits(r[2]), f32::from_bits(r[3]), r[14]);
            }
        }
        // Bounded samples of camera input before GL transforms.
        if matches!(sel, "setWorldPosition:" | "setWorldXPosition:" | "setWorldYPosition:" | "setOffset:" | "setDeltaTime:")
            && crate::phase1::automated()
        {
            static WORLD: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            static OFFSET: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let counter = if sel == "setOffset:" { &OFFSET } else { &WORLD };
            let n = counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if n < 48 || (n < 100000 && n % 100 == 0) {
                let regs = env.cpu.regs();
                let name = env.objc.try_get_class_name(ObjC::read_isa(receiver, &env.mem)).unwrap_or("?");
                log!("world28 {n} {name} {receiver:?} {sel} x={} y={} lr={:#x}",
                    f32::from_bits(regs[2]), f32::from_bits(regs[3]), regs[14]);
            }
        }
        if matches!(sel, "setX:" | "setY:" | "x" | "y" | "setValue:forKey:" | "setCurrentFrame:") {
            let c = ObjC::read_isa(receiver, &env.mem);
            if c != nil && matches!(env.objc.try_get_class_name(c), Some("MovieClip"|"FlashPoint")) {
                static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
                if N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)<64 {
                    let fld = |key: &str| env.objc.object_lookup_ivar(&env.mem,receiver,&key.to_owned()).map(|(p,_)|p);
                    let f = |key: &str| fld(key).map(|addr| f32::from_bits(env.mem.read(addr))).unwrap_or(0.0);
                    let h = fld("tileGrid").map(|addr| f32::from_bits(env.mem.read(addr+1))).unwrap_or(0.0);
                    let r = env.cpu.regs();
                    log!("grid26 {receiver:?} {sel} r2={:#x} asFloat={} x={} y={} grid={}x{} lr={:#x} internal={}",r[2],f32::from_bits(r[2]),f("x"),f("y"),f("tileGrid"),h,r[14],internal);
                }
            }
        }
    #[cfg(windows)]
    if env.options.display_trace && receiver != nil
        && matches!(sel, "touchesBegan:withEvent:" | "touchesEnded:withEvent:" |
            "ccTouchesBegan:withEvent:" | "ccTouchesEnded:withEvent:" |
            "ccTouchBegan:withEvent:" | "ccTouchEnded:withEvent:" |
            "setTouchDelegate:" | "setDispatchEvents:" | "setIsTouchEnabled:" |
            "addTargetedDelegate:priority:swallowsTouches:" | "addStandardDelegate:priority:")
        && crate::phase1::automated() {
        static INPUTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if INPUTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 128 {
            let name = env.objc.try_get_class_name(ObjC::read_isa(receiver, &env.mem)).unwrap_or("?");
            let regs = env.cpu.regs();
            log!("delivery28 {name} {receiver:?} {sel} arg={:#x} lr={:#x}", regs[2],regs[14]);
        }
    }
    #[cfg(windows)]
    if crate::phase1::automated() {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if matches!(sel, "setCurrentFrame:" | "setTotalFrames:" | "setMinFrame:" | "setMaxFrame:") && N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)<96 {
            if matches!(sel, "setCurrentFrame:" | "setTotalFrames:" | "setMinFrame:" | "setMaxFrame:") {
                let c = ObjC::read_isa(receiver,&env.mem);
                if c!=nil && env.objc.try_get_class_name(c)==Some("MovieClip") {
                    let word = |key: &str| env.objc.object_lookup_ivar(&env.mem,receiver,&key.to_owned())
                        .map(|(addr,_)|env.mem.read(addr)).unwrap_or(0);
                    let f = |key: &str| f32::from_bits(word(key));
                    log!("frames26 {receiver:?} {sel} lr={:#x} requested={} raw={} prev={} total={} min={} max={} fps={} speed={} frames={:#x}",env.cpu.regs()[14],f32::from_bits(env.cpu.regs()[2]),env.cpu.regs()[2],f("currentFrame"),word("totalFrames"),f("minFrame"),f("maxFrame"),f("fps"),f("speed"),word("frames"));
                }
            }
        }
    }
        #[cfg(windows)]
        if receiver != nil && env.options.display_trace && crate::phase1::automated() &&
            matches!(sel, "_autologinComplete:error:"|"initWithPositionFase:Mundo:ToView:"|"retain"|"release"|"autorelease"|"dealloc"|"addTarget:action:forControlEvents:"|"performSelector:withObject:afterDelay:"|"performSelectorOnMainThread:withObject:waitUntilDone:"|"invoke"|"setArgument:atIndex:"|"retainArguments"|"setSelector:"|"initWithDomain:code:userInfo:"|"postNotification:"|"initWithName:object:userInfo:") {
            let regs=env.cpu.regs();
            let name=env.objc.try_get_class_name(ObjC::read_isa(receiver,&env.mem)).unwrap_or("?");
            if matches!(name, "FaseBotao"|"NSError"|"NSInvocation"|"NGUser"|"NGError") ||
                !matches!(sel,"retain"|"release"|"autorelease"|"dealloc"|"setSelector:") {
                static SEEN:std::sync::atomic::AtomicUsize=std::sync::atomic::AtomicUsize::new(0);
                if SEEN.fetch_add(1,std::sync::atomic::Ordering::Relaxed)<380 {
                    let rc=env.objc.refcount_for_diagnostics(receiver);
                    log!("producer28 {name} {receiver:?} {sel} {rc:?} r2={:#x} r3={:#x} lr={:#x} host={}",regs[2],regs[3],regs[14],internal);
                }
            }
        }
        #[cfg(windows)]
        if env.options.display_trace && receiver != nil && crate::phase1::automated()
            && matches!(sel,"viewWillAppear:"|"viewDidAppear:"|"viewDidLoad"|"viewDidUnload"|"loadView"|"setView:"|"awakeFromNib"|"viewWillDisappear:") {
            static COUNT:std::sync::atomic::AtomicUsize=std::sync::atomic::AtomicUsize::new(0);
            if COUNT.fetch_add(1,std::sync::atomic::Ordering::Relaxed)<130 {
                let name=env.objc.try_get_class_name(ObjC::read_isa(receiver,&env.mem)).unwrap_or("?");
                let regs=env.cpu.regs();
                log!("appearance28 {name} {receiver:?} {sel} r2={:#x} lr={:#x} host={}",regs[2],regs[14],internal);
            }
        }
        if receiver != nil && matches!(sel, "remove"|"removeEntity:"|"unregisterEntity:forEvent:"|"dealloc"|"invalidate"|"playGame"|"fadeOut"|"controllerDidReturn:"|"initWithFrame:") {
            let regs=env.cpu.regs();
            let name=env.objc.try_get_class_name(ObjC::read_isa(receiver,&env.mem)).unwrap_or("?");
            if match sel {
                "remove"=>name.contains("Entity"),
                "initWithFrame:"=>name=="UIButton",
                "dealloc"=>name.contains("Entity") || name=="NSTimer" || name=="UIButton" || name=="UIImageView",
                _=>true,
            } {
                static COUNT:std::sync::atomic::AtomicUsize=std::sync::atomic::AtomicUsize::new(0);
                if COUNT.fetch_add(1,std::sync::atomic::Ordering::Relaxed)<800 {
                    let rc=env.objc.refcount_for_diagnostics(receiver);
                    let arg=id::from_bits(regs[2]);
                    let arg_rc=env.objc.refcount_for_diagnostics(arg);
                    log!("evt28 {receiver:?} {name} {sel} {rc:?} r2={arg:?} {arg_rc:?} r3={:#x} lr={:#x} internal={}",regs[3],regs[14],internal);
                }
            }
        }
        if matches!(sel,"setTitleView:"|"pushNavigationItem:animated:"|"setLeftBarButtonItem:"|"setNavigationBarHidden:"|"setTintColor:"|"navigationItem"|"setRightBarButtonItem:"|"hideMenu"|"menuFadeComplete:finished:context:"|"presentModalViewController:animated:"|"dismissModalViewControllerAnimated:"|"setAnimationDidStopSelector:"|"animationDidStop:finished:"|"hideMenuAnimated:"|"setArray:"|"removeFromSuperview"|"cancelLevelPicker") && receiver!=nil {
            static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            if (sel!="removeFromSuperview" || !internal) && COUNT.fetch_add(1,std::sync::atomic::Ordering::Relaxed)<96 {
                let c=ObjC::read_isa(receiver,&env.mem);
                let name=if c==nil { "nil" } else {env.objc.try_get_class_name(c).unwrap_or("?")};
                let regs=env.cpu.regs();
                log!("p28-modal {name} {receiver:?} {sel} r2={:#x} r3={:#x} lr={:#x} internal={}",regs[2],regs[3],regs[14],internal);
            }
        }
        if matches!(sel,"setStatusBarOrientation:"|"setStatusBarOrientation:animated:"|"setView:"|"setRootViewController:"|"shouldAutorotateToInterfaceOrientation:"|"insertSubview:atIndex:"|"setTransform:"|"addSubview:"|"setBounds:"|"viewDidAppear:"|"viewWillAppear:") {
            static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            if COUNT.fetch_add(1,std::sync::atomic::Ordering::Relaxed)<160 {
                let c=ObjC::read_isa(receiver,&env.mem);
                let name=if c==nil { "nil" } else {env.objc.try_get_class_name(c).unwrap_or("?")};
                let regs=env.cpu.regs();
                log!("mount26 {name} {receiver:?} {sel} r2={:#x} r3={:#x} lr={:#x} internal={}",regs[2],regs[3],regs[14],internal);
            }
        }
    }
}

// A per-runtime, two-way cache for Body and MainBody. Only verified methods on initialized
// classes qualify. Registration and IMP mutation invalidate all entries.
// The ivar offset still comes from guest memory on every use.
#[cfg(windows)]
#[derive(Clone, Copy)]
pub(super) struct RopeEntry {
    class: Class,
    selector: SEL,
    stret: bool,
    offset: ConstPtr<u32>,
    expected: u32,
    word: bool,
    branch: Option<crate::abi::GuestFunction>,
    owner: Option<id>,
}

#[cfg(windows)]
fn resolve_rope(env: &Environment, receiver: id, class: Class, sel: SEL, stret: bool) -> Option<RopeEntry> {
    let info = env.objc.get_host_object(class)?.as_any().downcast_ref::<super::ClassHostObject>()?;
    if info.is_metaclass {
        if stret { return None; }
        let owner = env.objc.get_host_object(receiver)?.as_any().downcast_ref::<super::ClassHostObject>()?;
        if owner.is_metaclass || owner.name != info.name || owner.is_initialized != InitializationStatus::Initialized {
            return None;
        }
        let method = info.methods.get(&sel)?;
        let IMP::Guest(imp) = method.imp else { return None };
        if !rope_class_branch(&info.name, sel.as_str(&env.mem), imp.addr_with_thumb_bit(), &method.types) {
            return None;
        }
        return Some(RopeEntry { class, selector: sel, stret, offset: ConstPtr::null(),
            expected: 0, word: false, branch: Some(imp), owner: Some(receiver) });
    }
    if info.is_initialized != InitializationStatus::Initialized { return None; }
    // Preserve the original guest routine, including every physics step.
    // A direct branch through objc_msgSend keeps the caller's return address.
    if !stret {
        if let Some(method) = info.methods.get(&sel) {
            if let IMP::Guest(imp) = method.imp {
                if rope_branch(&info.name, sel.as_str(&env.mem), imp.addr_with_thumb_bit(), &method.types) {
                    return Some(RopeEntry { class, selector: sel, stret, offset: ConstPtr::null(),
                        expected: 0, word: false, branch: Some(imp), owner: None });
                }
            }
        }
    }
    // MainBody overrides gravity but inherits the storage accessors.
    // Only consult the immediate parent for a missing local selector.
    let info = if info.name == "MainBody" && info.instance_size == 112 {
        if info.methods.contains_key(&sel) { return None; }
        let parent = env.objc.get_host_object(info.superclass)?.as_any().downcast_ref::<super::ClassHostObject>()?;
        if parent.is_metaclass || parent.name != "Body" || parent.is_initialized != InitializationStatus::Initialized {
            return None;
        }
        parent
    } else { info };
    let body = info.name == "Body" && info.instance_size == 28;
    let connection = info.name == "BodyConnection" && info.instance_size == 16;
    if !body && !connection { return None; }
    let method = info.methods.get(&sel)?;
    let IMP::Guest(imp) = method.imp else { return None };
    let name = sel.as_str(&env.mem);
    if !stret {
        if let Some((off, ty)) = body_word(body, name, imp.addr_with_thumb_bit(), &method.types) {
            let ivar = info.ivars.get(name)?;
            if ivar.type_ != ty { return None; }
            return Some(RopeEntry { class, selector: sel, stret, offset: ivar.offset, expected: off, word: true, owner: None, branch: None });
        }
    }
    if !body || !body_signature(stret, name, &method.types) { return None; }
    let (field, off) = body_field(name, imp.addr_with_thumb_bit())?;
    let ivar = info.ivars.get(field)?;
    if ivar.type_ != r#"{?="x"f"y"f}"# { return None; }
    Some(RopeEntry { class, selector: sel, stret, offset: ivar.offset, expected: off, word: false, owner: None, branch: None })
}

#[cfg(windows)]
pub(crate) fn body_accessor(env: &mut Environment, stret: bool) -> Option<crate::abi::GuestFunction> {
    if env.objc.message_type_info.is_some() { return None; }
    let regs = env.cpu.regs();
    let first = usize::from(stret);
    let receiver = id::from_bits(regs[first]);
    if receiver == nil { return None; }
    let class = ObjC::read_isa(receiver, &env.mem);
    let sel = <SEL as GuestRet>::from_regs(&regs[first+1..first+2]);
    let bits = regs[first+1];
    // Fold higher bits so the verified position and corpo2 selectors
    // do not evict each other on every spring update.
    let slot = ((bits ^ (bits >> 9)) & 63) as usize;
    let matches = |e: RopeEntry| e.class == class && e.selector == sel && e.stret == stret
        && e.owner.is_none_or(|o| o == receiver);
    let entry = match env.objc.rope_cache[slot] {
        Some(e) if matches(e) => e,
        first => match env.objc.rope_cache[slot + 64] {
            Some(e) if matches(e) => e,
            _ => {
                let e = resolve_rope(env, receiver, class, sel, stret)?;
                env.objc.rope_cache[slot + 64] = first;
                env.objc.rope_cache[slot] = Some(e);
                e
            }
        }
    };
    if let Some(imp) = entry.branch { return Some(imp); }
    let off = env.mem.read(entry.offset);
    if off != entry.expected { return None; }
    let address = receiver.to_bits().checked_add(off)?;
    let ret = crate::abi::GuestFunction::from_addr_with_thumb_bit(regs[crate::cpu::Cpu::LR]);
    if entry.word {
        env.cpu.regs_mut()[0] = env.mem.read(ConstPtr::<u32>::from_bits(address));
    } else if stret {
        let dst = MutVoidPtr::from_bits(regs[0]);
        if dst.is_null() { return None; }
        env.mem.memmove(dst, ConstPtr::from_bits(address), 8);
    } else {
        let pair = [regs[2], regs[3]];
        env.mem.write(crate::mem::MutPtr::<u32>::from_bits(address), pair[0]);
        env.mem.write(crate::mem::MutPtr::<u32>::from_bits(address+4), pair[1]);
    }
    Some(ret)
}

#[cfg(windows)]
#[test]
fn phase28_objc_replacing_method_flushes_rope_cache() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let class = env.objc.get_known_class("NSObject", &mut env.mem);
    let selector = env.objc.register_host_selector("trialWord".into(), &mut env.mem);
    let types = env.mem.alloc_and_write_cstr(b"I8@0:4").cast_const();
    let guest = |addr| IMP::Guest(crate::abi::GuestFunction::from_addr_with_thumb_bit(addr));
    super::classes::class_replaceMethod(env, class, selector, guest(0x101), types);
    env.objc.rope_cache[0] = Some(RopeEntry {
        class, selector, stret: false, offset: ConstPtr::null(), expected: 4, word: true, owner: None, branch: None,
    });
    super::classes::class_replaceMethod(env, class, selector, guest(0x201), types);
    assert!(env.objc.rope_cache.iter().all(Option::is_none));
    let child = env.objc.get_known_class("UIResponder", &mut env.mem);
    env.objc.rope_cache[0] = Some(RopeEntry {
        class: child, selector, stret: false, offset: ConstPtr::null(), expected: 4, word: true, owner: None, branch: None,
    });
    assert!(super::classes::class_addMethod(env, child, selector, guest(0x301), types));
    assert!(env.objc.rope_cache.iter().all(Option::is_none));
}

#[cfg(windows)]
fn rope_class_branch(class: &str, sel: &str, imp: u32, types: &str) -> bool {
    matches!((class, sel, imp, types),
        ("PhysicsEngine", "iteratePosition:DeltaT:", 0x3b9a9, "v16@0:4@8f12") |
        ("SpringBufferLink", "iterateSpringBuffer:And:DistEq:kElastic:kAmort:DeltaT:",
            0x3bdf9, "v32@0:4@8@12f16f20f24f28"))
}

#[cfg(windows)]
#[test]
fn phase28_objc_iteration_guards() {
    assert!(rope_class_branch("PhysicsEngine","iteratePosition:DeltaT:",0x3b9a9,"v16@0:4@8f12"));
    assert!(!rope_class_branch("Body","iteratePosition:DeltaT:",0x3b9a9,"v16@0:4@8f12"));
    assert!(!rope_class_branch("PhysicsEngine","iteratePosition:DeltaT:",0x3b9a8,"v16@0:4@8f12"));
}

#[cfg(windows)]
fn rope_branch(class: &str, sel: &str, imp: u32, types: &str) -> bool {
    matches!((class, sel, imp, types),
        ("Body", "applyGravity:DeltaT:", 0x3c379, "v20@0:4{?=ff}8f16") |
        ("MainBody", "applyGravity:DeltaT:", 0x3f60d, "v20@0:4{?=ff}8f16") |
        ("Body", "applyAirResistenceTempo:", 0x3c2c1, "v12@0:4f8") |
        ("MainBody", "applyAirResistenceTempo:", 0x3f74d, "v12@0:4f8") |
        ("SpringBufferLink", "iterateSpringBufferByTime:", 0x3bc29, "v12@0:4f8"))
}

#[cfg(windows)]
#[test]
fn phase28_objc_body_does_not_replace_child_gravity() {
    let ty = "v20@0:4{?=ff}8f16";
    assert!(rope_branch("MainBody","applyGravity:DeltaT:",0x3f60d,ty));
    assert!(!rope_branch("MainBody","applyGravity:DeltaT:",0x3c379,ty));
    assert!(!rope_branch("Body","applyGravity:DeltaT:",0x3c379,"v12@0:4f8"));
}

#[cfg(windows)]
fn body_word(body: bool, name: &str, imp: u32, types: &str) -> Option<(u32, &'static str)> {
    match (body, name, imp, types) {
        (true, "mass", 0x3c431, "f8@0:4") => Some((4, "f")),
        (true, "type", 0x3c4fd, "i8@0:4") => Some((24, "i")),
        (false, "corpo1", 0x3ba99, "@8@0:4") => Some((4, r#"@"Body""#)),
        (false, "corpo2", 0x3bac5, "@8@0:4") => Some((8, r#"@"Body""#)),
        (false, "balanceDistance", 0x3baf1, "f8@0:4") => Some((12, "f")),
        _ => None,
    }
}

#[cfg(windows)]
#[test]
fn phase28_objc_word_getter_guards() {
    assert_eq!(body_word(false,"corpo2",0x3bac5,"@8@0:4"),Some((8,r#"@"Body""#)));
    assert_eq!(body_word(true,"corpo2",0x3bac5,"@8@0:4"),None);
    assert_eq!(body_word(true,"mass",0x3c431,"i8@0:4"),None);
    assert_eq!(body_word(false,"balanceDistance",0x3baf0,"f8@0:4"),None);
}

#[cfg(windows)]
fn body_field(name: &str, imp: u32) -> Option<(&'static str, u32)> {
    match (name, imp) {
        ("position", 0x3c45d) | ("setPosition:", 0x3c481) => Some(("position", 8)),
        ("velocity", 0x3c4ad) | ("setVelocity:", 0x3c4d1) => Some(("velocity", 16)),
        _ => None,
    }
}

#[cfg(windows)]
#[test]
fn phase28_objc_body_rejects_replaced_or_mismatched_accessors() {
    assert_eq!(body_field("velocity", 0x3c4ad), Some(("velocity", 16)));
    assert_eq!(body_field("position", 0x3c4ad), None);
    assert_eq!(body_field("setPosition:", 0x3c481), Some(("position", 8)));
    assert_eq!(body_field("velocity", 0x3c4ac), None);
}

#[cfg(windows)]
fn body_signature(stret: bool, name: &str, types: &str) -> bool {
    matches!((stret, name, types),
        (true, "position" | "velocity", "{?=ff}8@0:4") |
        (false, "setPosition:" | "setVelocity:", "v16@0:4{?=ff}8"))
}

#[test]
#[cfg(windows)]
fn phase28_objc_body_accessor_abi_is_strict() {
    assert!(body_signature(true, "velocity", "{?=ff}8@0:4"));
    assert!(body_signature(false, "setPosition:", "v16@0:4{?=ff}8"));
    assert!(!body_signature(false, "velocity", "{?=ff}8@0:4"));
    assert!(!body_signature(true, "velocity", "{?=dd}8@0:4"));
    assert!(!body_signature(true, "acceleration", "{?=ff}8@0:4"));
}

/// Standard variant of `objc_msgSend`. See [objc_msgSend_inner].
#[allow(non_snake_case)]
pub(crate) fn objc_msgSend(env: &mut Environment, receiver: id, selector: SEL) {
    objc_msgSend_inner(
        env, receiver, selector, /* super2: */ None, /* tolerate_type_mismatch: */ false,
        /* skip_initialize: */ false,
    )
}

#[allow(non_snake_case)]
pub(crate) fn _touchHLE_objc_msgSend_tolerant(env: &mut Environment, receiver: id, selector: SEL) {
    objc_msgSend_inner(
        env, receiver, selector, /* super2: */ None, /* tolerate_type_mismatch: */ true,
        /* skip_initialize: */ false,
    )
}

/// Variant of `objc_msgSend` that does not trigger `+initialize`.
#[allow(non_snake_case)]
pub(crate) fn _touchHLE_objc_msgSend_no_initialize(
    env: &mut Environment,
    receiver: id,
    selector: SEL,
) {
    objc_msgSend_inner(
        env, receiver, selector, /* super2: */ None, /* tolerate_type_mismatch: */ false,
        /* skip_initialize: */ true,
    )
}

/// Variant of `objc_msgSend` for methods that return a struct via a pointer.
/// See [objc_msgSend_inner].
///
/// The first parameter here is the pointer for the struct return. This is an
/// ABI detail that is usually hidden and handled behind-the-scenes by
/// [crate::abi], but `objc_msgSend` is a special case because of the
/// pass-through behaviour. Of course, the pass-through only works if the [IMP]
/// also has the pointer parameter. The caller therefore has to pick the
/// appropriate `objc_msgSend` variant depending on the method it wants to call.
pub(super) fn objc_msgSend_stret(
    env: &mut Environment,
    _stret: MutVoidPtr,
    receiver: id,
    selector: SEL,
) {
    objc_msgSend_inner(
        env, receiver, selector, /* super2: */ None, /* tolerate_type_mismatch: */ false,
        /* skip_initialize: */ false,
    )
}

#[allow(non_snake_case)]
pub(crate) fn _touchHLE_objc_msgSend_stret_tolerant(
    env: &mut Environment,
    _stret: MutVoidPtr,
    receiver: id,
    selector: SEL,
) {
    objc_msgSend_inner(
        env, receiver, selector, /* super2: */ None, /* tolerate_type_mismatch: */ true,
        /* skip_initialize: */ false,
    )
}

#[repr(C, packed)]
/// A pointer to this struct replaces the normal receiver parameter for
/// `objc_msgSendSuper2` and [msg_send_super2].
pub struct objc_super {
    pub receiver: id,
    /// If this is used with `objc_msgSendSuper` (not implemented here, TODO),
    /// this is a pointer to the superclass to look up the method on.
    /// If this is used with `objc_msgSendSuper2`, this is a pointer to a class
    /// and the superclass will be looked up from it.
    pub class: Class,
}
unsafe impl SafeRead for objc_super {}

/// Variant of `objc_msgSend` for supercalls. See [objc_msgSend_inner].
///
/// This variant has a weird ABI because it needs to receive an additional piece
/// of information (a class pointer), but it can't actually take this as an
/// extra parameter, because that would take one of the argument slots reserved
/// for arguments passed onto the method implementation. Hence the [objc_super]
/// pointer in place of the normal [id].
#[allow(non_snake_case)]
pub(super) fn objc_msgSendSuper2(
    env: &mut Environment,
    super_ptr: ConstPtr<objc_super>,
    selector: SEL,
) {
    let objc_super { receiver, class } = env.mem.read(super_ptr);

    // Rewrite first argument to match the normal ABI.
    crate::abi::write_next_arg(&mut 0, env.cpu.regs_mut(), &mut env.mem, receiver);

    objc_msgSend_inner(
        env,
        receiver,
        selector,
        /* super2: */ Some(class),
        /* tolerate_type_mismatch: */ false,
        /* skip_initialize: */ false,
    )
}

/// Struct-returning variant of [`objc_msgSendSuper2`].
///
/// On 32-bit ARM the hidden result pointer occupies r0, so the `objc_super *`
/// and selector arrive in r1 and r2. The eventual method implementation must
/// instead see the receiver in r1 while the hidden pointer remains untouched.
#[allow(non_snake_case)]
pub(super) fn objc_msgSendSuper2_stret(
    env: &mut Environment,
    _stret: MutVoidPtr,
    super_ptr: ConstPtr<objc_super>,
    selector: SEL,
) {
    let objc_super { receiver, class } = env.mem.read(super_ptr);

    // Preserve the hidden result pointer in r0 and replace only the normal
    // receiver argument (r1 for a struct-returning call).
    crate::abi::write_next_arg(&mut 1, env.cpu.regs_mut(), &mut env.mem, receiver);

    objc_msgSend_inner(
        env,
        receiver,
        selector,
        /* super2: */ Some(class),
        /* tolerate_type_mismatch: */ false,
        /* skip_initialize: */ false,
    )
}

/// Trait that assists with type-checking of [msg_send]'s arguments.
///
/// - Statically constrains the types of [msg_send]'s arguments so that the
///   first two are always [id] and [SEL].
/// - Provides the type ID to enable dynamic type checking of subsequent
///   arguments and the return type.
///
/// See `impl_HostIMP` for implementations. See also [MsgSendSuperSignature].
pub trait MsgSendSignature: 'static {
    /// Get the [TypeId] and a human-readable description for this signature.
    fn type_info() -> (TypeId, &'static str) {
        #[cfg(debug_assertions)]
        let type_name = std::any::type_name::<Self>();
        // Avoid wasting space on type names in release builds. At the time of
        // writing this saves about 36KB.
        #[cfg(not(debug_assertions))]
        let type_name = "[description unavailable in release builds]";
        (TypeId::of::<Self>(), type_name)
    }
}

/// Wrapper around [objc_msgSend] which, together with [msg], makes it easy to
/// send messages in host code. Warning: all types are inferred from the
/// call-site and they may not be checked, so be very sure you get them correct!
pub fn msg_send<R, P>(env: &mut Environment, args: P) -> R
where
    fn(&mut Environment, id, SEL): CallFromHost<R, P>,
    fn(&mut Environment, MutVoidPtr, id, SEL): CallFromHost<R, P>,
    (R, P): MsgSendSignature,
    R: GuestRet,
{
    // Provide type info for dynamic type checking.
    env.objc.message_type_info = Some(<(R, P) as MsgSendSignature>::type_info());
    if R::SIZE_IN_MEM.is_some() {
        (objc_msgSend_stret as fn(&mut Environment, MutVoidPtr, id, SEL)).call_from_host(env, args)
    } else {
        (objc_msgSend as fn(&mut Environment, id, SEL)).call_from_host(env, args)
    }
}

pub fn msg_send_no_type_checking<R, P>(env: &mut Environment, args: P) -> R
where
    fn(&mut Environment, id, SEL): CallFromHost<R, P>,
    fn(&mut Environment, MutVoidPtr, id, SEL): CallFromHost<R, P>,
    (R, P): MsgSendSignature,
    R: GuestRet,
{
    if R::SIZE_IN_MEM.is_some() {
        (_touchHLE_objc_msgSend_stret_tolerant as fn(&mut Environment, MutVoidPtr, id, SEL))
            .call_from_host(env, args)
    } else {
        (_touchHLE_objc_msgSend_tolerant as fn(&mut Environment, id, SEL)).call_from_host(env, args)
    }
}

/// Variant of [msg_send] which does not trigger `+initialize` on the receiver.
///
/// This is meant for sending `+load`: the Objective-C runtime guarantees that
/// `+load` runs before `+initialize`, so it must not go through the normal
/// [msg_send] path (which would call `maybe_initialize_class` first).
pub fn msg_send_no_initialize<R, P>(env: &mut Environment, args: P) -> R
where
    fn(&mut Environment, id, SEL): CallFromHost<R, P>,
    (R, P): MsgSendSignature,
    R: GuestRet,
{
    assert!(
        R::SIZE_IN_MEM.is_none(),
        "msg_send_no_initialize does not support struct returns"
    );
    // Provide type info for dynamic type checking.
    env.objc.message_type_info = Some(<(R, P) as MsgSendSignature>::type_info());
    (_touchHLE_objc_msgSend_no_initialize as fn(&mut Environment, id, SEL))
        .call_from_host(env, args)
}

/// Counterpart of [MsgSendSignature] for [msg_send_super2].
pub trait MsgSendSuperSignature: 'static {
    /// Signature with the [objc_super] pointer replaced by [id].
    type WithoutSuper: MsgSendSignature;
}

/// [msg_send] but for super-calls (calls [objc_msgSendSuper2]). You probably
/// want to use [msg_super] rather than calling this directly.
pub fn msg_send_super2<R, P>(env: &mut Environment, args: P) -> R
where
    fn(&mut Environment, ConstPtr<objc_super>, SEL): CallFromHost<R, P>,
    fn(&mut Environment, MutVoidPtr, ConstPtr<objc_super>, SEL): CallFromHost<R, P>,
    (R, P): MsgSendSuperSignature,
    R: GuestRet,
{
    // Provide type info for dynamic type checking.
    env.objc.message_type_info = Some(<(R, P) as MsgSendSuperSignature>::WithoutSuper::type_info());
    if R::SIZE_IN_MEM.is_some() {
        (objc_msgSendSuper2_stret
            as fn(&mut Environment, MutVoidPtr, ConstPtr<objc_super>, SEL))
            .call_from_host(env, args)
    } else {
        (objc_msgSendSuper2 as fn(&mut Environment, ConstPtr<objc_super>, SEL))
            .call_from_host(env, args)
    }
}

/// Macro for sending a message which imitates the Objective-C messaging syntax.
/// See [msg_send] for the underlying implementation. Warning: all types are
/// inferred from the call-site and they may not be checked, so be very sure you
/// get them correct!
///
/// ```ignore
/// msg![env; foo setBar:bar withQux:qux];
/// ```
///
/// desugars to:
///
/// ```ignore
/// {
///     let sel = env.objc.lookup_selector("setFoo:withBar").unwrap();
///     msg_send(env, (foo, sel, bar, qux))
/// }
/// ```
///
/// Note that argument values that aren't a bare single identifier like `foo`
/// need to be bracketed.
///
/// See also [msg_class], if you want to send a message to a class.
#[macro_export]
macro_rules! msg {
    [$env:expr; $receiver:tt $name:ident $(: $arg1:tt $($($namen:ident)?: $argn:tt)*)?] => {
        {
            let sel = $crate::objc::selector!($($arg1;)? $name $($(, $($namen)?)*)?);
            let sel = $env.objc.lookup_selector(sel)
                .expect("Unknown selector");
            let args = ($receiver, sel, $($arg1, $($argn),*)?);
            $crate::objc::msg_send($env, args)
        }
    }
}
pub use crate::msg; // #[macro_export] is weird...

/// Variant of [msg] for super-calls.
///
/// Unlike the other variants, this macro can only be used within
/// [crate::objc::objc_classes], because it relies on that macro defining a
/// constant containing the name of the current class.
///
/// ```ignore
/// msg_super![env; this init]
/// ```
///
/// desugars to something like this, if the current class is `SomeClass`:
///
/// ```ignore
/// {
///     let super_arg_ptr = push_to_stack(env, objc_super {
///         receiver: this,
///         class: env.objc.get_known_class("SomeClass", &mut env.mem),
///     });
///     let sel = env.objc.lookup_selector("init").unwrap();
///     let res = msg_send_super2(env, (super_arg_ptr, sel));
///     pop_from_stack::<objc_super>(env);
///     res
/// }
/// ```
#[macro_export]
macro_rules! msg_super {
    [$env:expr; $receiver:tt $name:ident $(: $arg1:tt $($($namen:ident)?: $argn:tt)*)?] => {
        {
            let class = $env.objc.get_known_class(
                _OBJC_CURRENT_CLASS,
                &mut $env.mem
            );
            let sel = $crate::objc::selector!($($arg1;)? $name $($(, $($namen)?)*)?);
            let sel = $env.objc.lookup_selector(sel)
                .expect("Unknown selector");

            let sp = &mut $env.cpu.regs_mut()[$crate::cpu::Cpu::SP];
            let old_sp = *sp;
            *sp -= $crate::mem::guest_size_of::<$crate::objc::objc_super>();
            let super_ptr = $crate::mem::Ptr::from_bits(*sp);
            $env.mem.write(super_ptr, $crate::objc::objc_super {
                receiver: $receiver,
                class,
            });

            let args = (super_ptr.cast_const(), sel, $($arg1, $($argn),*)?);
            let res = $crate::objc::msg_send_super2($env, args);

            $env.cpu.regs_mut()[$crate::cpu::Cpu::SP] = old_sp;

            res
        }
    }
}
pub use crate::msg_super; // #[macro_export] is weird...

/// Variant of [msg] for sending a message to a named class. Useful for calling
/// class methods, especially `new`.
///
/// ```ignore
/// msg_class![env; SomeClass alloc]
/// ```
///
/// desugars to:
///
/// ```ignore
/// msg![env; (env.objc.get_known_class("SomeClass", &mut env.mem)) alloc]
/// ```
#[macro_export]
macro_rules! msg_class {
    [$env:expr; $receiver_class:ident $name:ident $(: $arg1:tt $($($namen:ident)?: $argn:tt)*)?] => {
        {
            let class = $env.objc.get_known_class(
                stringify!($receiver_class),
                &mut $env.mem
            );
            $crate::objc::msg![$env; class $name $(: $arg1 $($($namen)?: $argn)*)?]
        }
    }
}
pub use crate::msg_class; // #[macro_export] is weird...

/// Shorthand for `let _: id = msg![env; object retain];`
pub fn retain(env: &mut Environment, object: id) -> id {
    if object == nil {
        // fast path
        return nil;
    }
    msg![env; object retain]
}

/// Shorthand for `() = msg![env; object release];`
pub fn release(env: &mut Environment, object: id) {
    if object == nil {
        // fast path
        return;
    }
    msg![env; object release]
}

/// Shorthand for `let _: id = msg![env; object autorelease];`
pub fn autorelease(env: &mut Environment, object: id) -> id {
    if object == nil {
        // fast path
        return nil;
    }
    msg![env; object autorelease]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frameworks::core_graphics::{CGPoint, CGRect, CGSize};
    use crate::mem::guest_size_of;
    use crate::objc::release;

    #[test]
    fn super2_struct_return_preserves_hidden_pointer_and_rewrites_receiver() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        // Large host-to-guest returns reserve their result buffer on the guest
        // stack. The lightweight test environment deliberately has no stack,
        // so provide one just as the other ABI-focused tests do.
        let stack_size = 0x1000;
        let stack = env.mem.alloc(stack_size);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + stack_size;
        let frame = CGRect {
            origin: CGPoint { x: 3.0, y: 4.0 },
            size: CGSize {
                width: 50.0,
                height: 60.0,
            },
        };
        let label: id = msg_class![env; UILabel alloc];
        let label: id = msg![env; label initWithFrame:frame];

        let class = env.objc.get_known_class("UILabel", &mut env.mem);
        let selector = env.objc.lookup_selector("bounds").unwrap();
        let super_ptr = env.mem.alloc(guest_size_of::<objc_super>()).cast();
        env.mem.write(
            super_ptr,
            objc_super {
                receiver: label,
                class,
            },
        );

        let bounds: CGRect =
            msg_send_super2(env, (super_ptr.cast_const(), selector));
        let bounds_origin = bounds.origin;
        let bounds_size = bounds.size;
        let expected_size = frame.size;
        assert_eq!(bounds_origin, CGPoint { x: 0.0, y: 0.0 });
        assert_eq!(bounds_size, expected_size);

        env.mem.free(super_ptr.cast());
        release(env, label);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn unimplemented_class_allows_safe_instance_method_introspection() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let placeholder = env
            .objc
            .link_class("UIPopoverController", false, &mut env.mem);
        let absent = env
            .objc
            .register_host_selector("initWithContentViewController".to_owned(), &mut env.mem);
        let responds: bool = msg![env; placeholder instancesRespondToSelector:absent];
        assert!(!responds);
    }

    #[test]
    fn development_256_objc_message_may_discard_matching_scalar_return() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let string = crate::frameworks::foundation::ns_string::get_static_str(
            &mut env,
            "discarded-return",
        );

        // NSUInteger is returned in r0. A caller that treats the same
        // no-argument selector as void may safely ignore that register.
        () = msg![&mut env; string length];
    }

    #[test]
    #[should_panic(expected = "Type mismatch when sending message")]
    fn development_256_objc_discarded_return_does_not_hide_argument_mismatch() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let string = crate::frameworks::foundation::ns_string::get_static_str(
            &mut env,
            "argument-check",
        );

        // hasPrefix: expects an object argument, not an integer. Discarding
        // its Boolean return must not make this incompatible call acceptable.
        () = msg![&mut env; string hasPrefix:1u32];
    }

    #[test]
    fn development_256_fake_lookup_sampling_is_per_method_and_per_guest() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let class = env.objc.get_known_class("NSObject", &mut env.mem);
        let first = env.objc.lookup_selector("description").unwrap();
        let second = env.objc.lookup_selector("hash").unwrap();

        let retained = (1..=720_639)
            .filter(|_| {
                let occurrence = env.objc.next_fake_lookup_occurrence(class, first);
                occurrence <= 32 || occurrence.is_power_of_two()
            })
            .count();
        assert_eq!(retained, 46);
        assert_eq!(env.objc.next_fake_lookup_occurrence(class, second), 1);

        let mut next_guest = Environment::new_fake_for_test_with_thread();
        let next_class = next_guest
            .objc
            .get_known_class("NSObject", &mut next_guest.mem);
        let next_first = next_guest.objc.lookup_selector("description").unwrap();
        assert_eq!(
            next_guest
                .objc
                .next_fake_lookup_occurrence(next_class, next_first),
            1
        );
    }
}

#[test]
fn phase24_offline_orientation_uses_supplied_values_only() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let sel = env.objc.register_host_selector(
        "shouldAutorotateToInterfaceOrientation:withSupportedOrientations:andCount:".to_owned(), &mut env.mem);
    let data = env.mem.alloc(8).cast::<i32>();
    env.mem.write(data, 4);
    env.mem.write(data + 1, 3);
    let list: ConstPtr<i32> = data.cast_const();
    for v in 0..=5 {
        assert_eq!(OFFLINE_ORIENTATION(env, nil, sel, v, list, 2), v == 3 || v == 4);
        assert_eq!(OFFLINE_ORIENTATION(env, nil, sel, v, list, 1), v == 4);
    }
    assert!(!OFFLINE_ORIENTATION(env, nil, sel, 4, list, 0));
    assert!(!OFFLINE_ORIENTATION(env, nil, sel, 4, ConstPtr::null(), 1));
    env.mem.free(data.cast());
}
