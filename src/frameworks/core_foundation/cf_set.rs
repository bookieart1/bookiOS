/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Pointer sets created without callbacks. Keep pointer identity separate
//! from objective-C equality. A physics body is not an Objective-C object.

use super::cf_allocator::{kCFAllocatorDefault, CFAllocatorRef};
use super::{CFIndex, CFTypeRef};
use crate::frameworks::foundation::ns_set::{is_foundation_set, borrowed_members};
use crate::objc::msg;
use crate::dyld::{export_c_func, FunctionExports};
use crate::frameworks::foundation::ns_dictionary::CFDictionaryKeyCallBacks as SetCallbacks;
use crate::mem::{ConstPtr, ConstVoidPtr, MutPtr};
use crate::objc::{objc_classes, ClassExports, HostObject};
use crate::Environment;
use std::collections::HashSet;

struct PointerSet {
    values: HashSet<ConstVoidPtr>,
}
impl HostObject for PointerSet {}

pub const CLASSES: ClassExports = objc_classes! {
(env, this, _cmd);
@implementation _touchHLE_CFPointerSet: NSObject
- (u32)count {
    env.objc.borrow::<PointerSet>(this).values.len().try_into().unwrap()
}
@end
};

fn CFSetCreateMutable(
    env: &mut Environment,
    allocator: CFAllocatorRef,
    capacity: CFIndex,
    callbacks: ConstPtr<SetCallbacks>,
) -> CFTypeRef {
    assert!(allocator == kCFAllocatorDefault || env.mem.read(allocator).is_system_default());
    assert!(capacity >= 0, "negative CFSet capacity");
    if !callbacks.is_null() {
        let table = env.mem.read(callbacks);
        assert!(table.version == 0);
        let fields = [table.retain, table.release, table.copy_desc, table.equal, table.hash];
        assert!(fields.iter().all(|f| f.to_ptr().is_null()), "custom CFSet callbacks unsupported");
    }
    let class = env.objc.get_known_class("_touchHLE_CFPointerSet", &mut env.mem);
    env.objc.alloc_object(class, Box::new(PointerSet {
        values: HashSet::new(),
    }), &mut env.mem)
}

fn CFSetAddValue(env: &mut Environment, set: CFTypeRef, value: ConstVoidPtr) {
    if is_foundation_set(env, set) {
        let object: crate::objc::id = value.cast_mut().cast();
        () = msg![env; set addObject:object]; return;
    }
    let host = env.objc.borrow_mut::<PointerSet>(set);
    // CF-550.43 CFSetCreateMutable does not impose a membership limit.
    host.values.insert(value);
}

fn CFSetContainsValue(env: &mut Environment, set: CFTypeRef, value: ConstVoidPtr) -> bool {
    if is_foundation_set(env, set) {
        let object: crate::objc::id = value.cast_mut().cast();
        return msg![env; set containsObject:object];
    }
    env.objc.borrow::<PointerSet>(set).values.contains(&value)
}

fn CFSetRemoveValue(env: &mut Environment, set: CFTypeRef, value: ConstVoidPtr) {
    if is_foundation_set(env, set) {
        let object: crate::objc::id = value.cast_mut().cast();
        () = msg![env; set removeObject:object]; return;
    }
    env.objc.borrow_mut::<PointerSet>(set).values.remove(&value);
}

fn CFSetRemoveAllValues(env: &mut Environment, set: CFTypeRef) {
    if is_foundation_set(env, set) {
        () = msg![env; set removeAllObjects]; return;
    }
    env.objc.borrow_mut::<PointerSet>(set).values.clear();
}

fn CFSetGetCount(env: &mut Environment, set: CFTypeRef) -> CFIndex {
    if is_foundation_set(env, set) {
        let count: u32 = msg![env; set count]; return count.try_into().unwrap();
    }
    env.objc.borrow::<PointerSet>(set).values.len().try_into().unwrap()
}

fn CFSetGetValues(env: &mut Environment, set: CFTypeRef, out: MutPtr<ConstVoidPtr>) {
    if is_foundation_set(env, set) {
        let items = borrowed_members(env, set);
        if items.is_empty() { return; }
        let len = u32::try_from(items.len()).unwrap();
        let _ = env.mem.bytes_at(out.cast_const().cast(), len.checked_mul(4).unwrap());
        for (i, item) in items.into_iter().enumerate() {
            env.mem.write(out + i as u32, item.cast_const().cast());
        }
        return;
    }
    let values = &env.objc.borrow::<PointerSet>(set).values;
    if values.is_empty() { return; }
    let len: u32 = values.len().try_into().unwrap();
    let _ = env.mem.bytes_at(out.cast_const().cast(), len.checked_mul(4).unwrap());
    for (i, &value) in values.iter().enumerate() {
        env.mem.write(out + i as u32, value);
    }
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(CFSetCreateMutable(_, _, _)),
    export_c_func!(CFSetAddValue(_, _)),
    export_c_func!(CFSetContainsValue(_, _)),
    export_c_func!(CFSetGetCount(_)),
    export_c_func!(CFSetGetValues(_, _)),
    export_c_func!(CFSetRemoveValue(_, _)),
    export_c_func!(CFSetRemoveAllValues(_)),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::objc::{id, msg, msg_class};
    use crate::frameworks::core_foundation::{CFRelease, CFRetain};

    #[test]
    fn phase33_pointer_set_grows_and_preserves_identity() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let set = CFSetCreateMutable(env, kCFAllocatorDefault, 1, ConstPtr::null());
        for i in 1..=32 {
            let p = ConstVoidPtr::from_bits(i);
            CFSetAddValue(env, set, p);
            CFSetAddValue(env, set, p);
        }
        assert_eq!(CFSetGetCount(env, set), 32);
        CFSetRemoveValue(env, set, ConstVoidPtr::from_bits(1));
        assert_eq!(CFSetGetCount(env, set), 31);
        assert!(CFSetContainsValue(env, set, ConstVoidPtr::from_bits(32)));
        crate::objc::release(env, set);
    }

    #[test]
    fn phase28_cf_set_bridges_foundation_equality_and_borrowed_values() {
        use crate::frameworks::foundation::ns_string;
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stored = ns_string::from_rust_string(env, "scores".into());
        let equal = ns_string::from_rust_string(env, "scores".into());
        let a: id = msg_class![env; NSSet setWithObject:stored];
        let b: id = msg_class![env; NSMutableSet new];
        let ptr: ConstVoidPtr = stored.cast_const().cast();
        let other: ConstVoidPtr = equal.cast_const().cast();
        CFSetAddValue(env,b,ptr);
        let buf = env.mem.alloc(4).cast();
        for set in [a,b] {
            assert_eq!(CFSetGetCount(env,set),1);
            assert!(CFSetContainsValue(env,set,other));
            let before = env.objc.get_refcount(stored);
            CFSetGetValues(env,set,buf);
            assert_eq!(env.mem.read(buf),ptr);
            assert_eq!(env.objc.get_refcount(stored),before);
        }
        CFSetRemoveValue(env,b,other);
        assert_eq!(CFSetGetCount(env,b),0);
        CFSetAddValue(env,b,other);
        CFSetRemoveAllValues(env,b);
        assert_eq!(CFSetGetCount(env,b),0);
        assert_eq!(CFSetGetCount(env,a),1);
        env.mem.free(buf.cast());
        for item in [b,stored,equal] { CFRelease(env,item); }
    }

    #[test]
    #[should_panic(expected = "custom CFSet callbacks unsupported")]
    fn phase28_pointer_set_rejects_custom_callbacks() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let callbacks = env.mem.alloc(24).cast::<u32>();
        for i in 0..6 { env.mem.write(callbacks+i, if i==5 {0x901u32} else {0u32}); }
        CFSetCreateMutable(env,kCFAllocatorDefault,0,callbacks.cast_const().cast());
    }

    #[test]
    fn phase28_unbounded_pointer_set_with_empty_callbacks() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let callbacks = env.mem.alloc(24).cast::<u32>();
        for i in 0..6 { env.mem.write(callbacks+i,0u32); }
        let set = CFSetCreateMutable(env,kCFAllocatorDefault,0,callbacks.cast_const().cast());
        env.mem.free(callbacks.cast());
        for i in 1..=256 { CFSetAddValue(env,set,ConstVoidPtr::from_bits(i)); }
        assert_eq!(CFSetGetCount(env,set),256);
        CFSetRemoveAllValues(env,set);
        CFSetGetValues(env,set,MutPtr::null());
        CFRelease(env,set);
    }

    #[test]
    fn phase28_pointer_set_never_messages_or_owns_values() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let set = CFSetCreateMutable(env, kCFAllocatorDefault, 2, ConstPtr::null());
        let raw = ConstVoidPtr::from_bits(0x123);
        let object: id = msg_class![env; NSObject new];
        let ptr = object.cast_const().cast();
        CFSetAddValue(env,set,raw);
        CFSetAddValue(env,set,ptr);
        CFSetAddValue(env,set,raw);
        assert!(CFSetContainsValue(env,set,raw));
        assert_eq!(CFSetGetCount(env,set),2);
        let count: u32 = msg![env; set count];
        assert_eq!(count,2);
        let buffer = env.mem.alloc(8).cast();
        CFSetGetValues(env,set,buffer);
        assert_eq!(HashSet::from([env.mem.read(buffer), env.mem.read(buffer+1)]),HashSet::from([raw,ptr]));
        env.mem.free(buffer.cast());
        assert_eq!(env.objc.get_refcount(object).get(),1);
        CFRelease(env,object);
        CFSetRemoveValue(env,set,ptr);
        CFSetRemoveValue(env,set,ptr);
        assert!(!CFSetContainsValue(env,set,ptr));
        assert_eq!(CFSetGetCount(env,set),1);
        CFRetain(env,set);
        CFRelease(env,set);
        CFSetRemoveAllValues(env,set);
        assert_eq!(CFSetGetCount(env,set),0);
        CFRelease(env,set);
        assert!(env.objc.get_host_object(set).is_none());
    }
}
