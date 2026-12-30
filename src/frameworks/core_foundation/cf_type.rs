/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `CFType` (type-generic functions etc).

use super::{CFHashCode, CFIndex};
use crate::dyld::{export_c_func, FunctionExports};
use crate::frameworks::foundation::NSUInteger;
use crate::objc::ObjC;
use crate::{msg, objc};
use crate::Environment;
#[cfg(test)]
use crate::msg_class;

pub type CFTypeRef = objc::id;
pub type CFTypeID = u32;

/// Stable, opaque identity for the toll-free bridged CFString/NSString family.
/// The numeric value is private to this process; only equality is meaningful.
pub(crate) const CF_STRING_TYPE_ID: CFTypeID = 0x5354_5201;
/// Stable, opaque identity for the toll-free bridged CFNumber/NSNumber family.
pub(crate) const CF_NUMBER_TYPE_ID: CFTypeID = 0x4E55_4D01;
pub(crate) const CF_BOOLEAN_TYPE_ID: CFTypeID = 0x424F_4F01;

/// Core Foundation type identifiers are opaque and process-local. Toll-free
/// bridged class clusters must share one identity even when their concrete
/// Objective-C subclasses differ (for example constant, mutable and ordinary
/// strings). Families without a public GetTypeID implementation still use the
/// stable dynamic class as their process-local identity.
pub fn CFGetTypeID(env: &mut Environment, object: CFTypeRef) -> CFTypeID {
    assert!(!object.is_null());
    if crate::frameworks::foundation::ns_value::is_cf_boolean(env, object) {
        return CF_BOOLEAN_TYPE_ID;
    }
    let object_class = ObjC::read_isa(object, &env.mem);
    let string_class = env.objc.get_known_class("NSString", &mut env.mem);
    if env.objc.class_is_subclass_of(object_class, string_class) {
        CF_STRING_TYPE_ID
    } else {
        let number_class = env.objc.get_known_class("NSNumber", &mut env.mem);
        if env.objc.class_is_subclass_of(object_class, number_class) {
            CF_NUMBER_TYPE_ID
        } else {
            object_class.to_bits()
        }
    }
}

pub fn CFRetain(env: &mut Environment, object: CFTypeRef) -> CFTypeRef {
    assert!(!object.is_null()); // not allowed, unlike for normal objc objects
    objc::retain(env, object)
}

pub fn CFRelease(env: &mut Environment, object: CFTypeRef) {
    if object.is_null() {
        return;
    }
    // Some apps try to release the same object twice when closing. The first
    // release clears the memory, so we can detect this and skip the already
    // freed object.
    if ObjC::read_isa(object, &env.mem).is_null() {
        log!(
            "Warning: CFRelease called on already-freed object {:?}",
            object
        );
        return;
    }
    objc::release(env, object);
}

/// Garbage collection was unavailable to iPhone applications. In the
/// reference-counted runtime this historical compatibility function returns
/// the same object without changing its retain count or ownership.
pub fn CFMakeCollectable(_env: &mut Environment, object: CFTypeRef) -> CFTypeRef {
    object
}

pub fn CFGetRetainCount(env: &mut Environment, object: CFTypeRef) -> CFIndex {
    let count: NSUInteger = msg![env; object retainCount];
    count as CFIndex
}

pub fn CFEqual(env: &mut Environment, object1: CFTypeRef, object2: CFTypeRef) -> bool {
    if object1 == object2 {
        return true;
    }
    // CFTypeRef is bridged to id here. Match CFHash by using the
    // receiver's equality implementation, including for non-string keys.
    msg![env; object1 isEqual:object2]
}

pub fn CFHash(env: &mut Environment, object: CFTypeRef) -> CFHashCode {
    msg![env; object hash]
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(CFGetTypeID(_)),
    export_c_func!(CFRetain(_)),
    export_c_func!(CFRelease(_)),
    export_c_func!(CFMakeCollectable(_)),
    export_c_func!(CFGetRetainCount(_)),
    export_c_func!(CFEqual(_, _)),
    export_c_func!(CFHash(_)),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::objc::{id, msg, msg_class, nil, release};

    #[test]
    fn phase28_cf_equal_supports_distinct_types_and_string_values() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let object: id = msg_class![env; NSObject new];
        let a = crate::frameworks::foundation::ns_string::get_static_str(env, "abc");
        let b: id = msg_class![env; NSMutableString stringWithString:a];
        assert!(CFEqual(env, object, object));
        assert!(!CFEqual(env, object, a));
        assert!(!CFEqual(env, a, object));
        assert!(CFEqual(env, a, b));
        assert!(CFEqual(env, b, a));
        release(env, object);
        release(env, pool);
    }

    #[test]
    fn make_collectable_is_an_ownership_neutral_identity_operation() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let object: id = msg_class![env; NSObject new];
        let before: NSUInteger = msg![env; object retainCount];
        assert_eq!(CFMakeCollectable(env, object), object);
        let after: NSUInteger = msg![env; object retainCount];
        assert_eq!(after, before);
        assert_eq!(CFMakeCollectable(env, nil), nil);
        release(env, object);
    }
}

#[cfg(test)]
#[test]
fn phase7_cf_equal_accepts_distinct_string_instances() {
    use crate::frameworks::foundation::ns_string::get_static_str;
    let env = &mut Environment::new_fake_for_test_with_thread();
    let pool: crate::objc::id = msg_class![env; NSAutoreleasePool new];
    let a = get_static_str(env, "abc");
    let b: crate::objc::id = msg_class![env; NSMutableString stringWithString:a];
    let c = get_static_str(env, "def");
    assert_ne!(a, b);
    assert!(CFEqual(env, a, b));
    assert!(!CFEqual(env, b, c));
    crate::objc::release(env, pool);
}
