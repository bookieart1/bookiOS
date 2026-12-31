//! Things from `NSObjCRuntime.h`.

use super::ns_string;
use crate::dyld::{export_c_func, FunctionExports};
use crate::mem::{ConstPtr, SafeRead};
use crate::objc::{autorelease, id, nil, release, retain, Class, SEL};
use crate::Environment;

/// Prefix of the 32-bit Objective-C 2 runtime's protocol_t structure. The
/// compiler-emitted protocol object's mangled name immediately follows isa.
#[repr(C, packed)]
struct GuestProtocol {
    _isa: Class,
    mangled_name: ConstPtr<u8>,
}
unsafe impl SafeRead for GuestProtocol {}

fn NSStringFromSelector(env: &mut Environment, selector: SEL) -> id {
    // An optional callback can be absent when serializing a transition.
    if selector.is_null() {
        return nil;
    }
    // TODO: caching?
    let string = selector.as_str(&env.mem).to_string();
    ns_string::from_rust_string(env, string)
}

fn NSSelectorFromString(env: &mut Environment, string: id) -> SEL {
    if string == nil {
        return SEL::null();
    }
    // TODO: avoid copy?
    let string = ns_string::to_rust_string(env, string);
    env.objc.register_host_selector(string.into(), &mut env.mem)
}

pub fn NSStringFromClass(env: &mut Environment, class: Class) -> id {
    if class.is_null() {
        return nil;
    }
    // TODO: caching?
    let string = env.objc.get_class_name(class).to_string();
    ns_string::from_rust_string(env, string)
}

fn NSStringFromProtocol(env: &mut Environment, protocol: ConstPtr<GuestProtocol>) -> id {
    if protocol.is_null() {
        return nil;
    }
    let protocol = env.mem.read(protocol);
    let name = env
        .mem
        .cstr_at_utf8(protocol.mangled_name)
        .expect("Objective-C protocol name is not valid UTF-8")
        .to_owned();
    ns_string::from_rust_string(env, name)
}

fn NSClassFromString(env: &mut Environment, string: id) -> Class {
    if string == nil {
        env.diagnostic_campaign_event("class-lookup", "NSClassFromString:nil", [0; 8]);
        return nil;
    }
    // TODO: avoid copy?
    let requested = ns_string::to_rust_string(env, string);
    let previously_registered = env
        .objc
        .all_classes()
        .any(|(name, _)| name == &requested);
    let result = env.objc.lookup_class(&requested, &mut env.mem).unwrap_or(nil);
    let detail = format!(
        "NSClassFromString request={requested:?} registered-before={previously_registered} result={:#010x}",
        result.to_bits()
    );
    env.diagnostic_campaign_event(
        "class-lookup",
        &detail,
        [
            string.to_bits(),
            result.to_bits(),
            u32::from(previously_registered),
            0,
            0,
            0,
            0,
            0,
        ],
    );

    result
}

fn objc_retainAutoreleasedReturnValue(env: &mut Environment, object: id) -> id {
    // ARC's optimized return-value handshake transfers the caller a +1 claim.
    retain(env, object)
}

fn objc_retainAutoreleaseReturnValue(env: &mut Environment, object: id) -> id {
    // Used when a retained object crosses a +0 return boundary. The retain
    // keeps it alive through the return and the active pool balances that
    // claim at the normal autorelease point.
    let object = retain(env, object);
    autorelease(env, object)
}

fn objc_retainAutorelease(env: &mut Environment, object: id) -> id {
    let object = retain(env, object);
    autorelease(env, object)
}

fn objc_release(env: &mut Environment, object: id) {
    release(env, object)
}

fn objc_autoreleaseReturnValue(env: &mut Environment, object: id) -> id {
    autorelease(env, object)
}

fn objc_retain(env: &mut Environment, object: id) -> id {
    retain(env, object)
}

fn objc_retainBlock(env: &mut Environment, block: id) -> id {
    // ARC must move stack captures to owned storage. A plain retain would
    // leave the caller with a dangling pointer after the stack unwinds.
    if block == nil { return nil; }
    crate::msg![env; block copy]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frameworks::foundation::ns_string;
    use crate::{msg, msg_class};

    #[test]
    fn optional_selector_round_trip() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let none = NSSelectorFromString(env, nil);
        assert!(none.is_null());
        assert_eq!(NSStringFromSelector(env, none), nil);
        let sel = env.objc.register_host_selector("didFinish:".into(), &mut env.mem);
        let name = NSStringFromSelector(env, sel);
        assert_eq!(NSSelectorFromString(env, name), sel);
    }

    #[test]
    fn dispatch_arc_retain_block_exports_and_handles_nil() {
        let mut env = Environment::new_fake_for_test_with_thread();
        assert!(FUNCTIONS.iter().any(|(name, _)| *name == "_objc_retainBlock"));
        assert_eq!(objc_retainBlock(&mut env, nil), nil);
    }

    #[test]
    fn class_from_string_returns_known_class_or_nil() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let known = ns_string::from_rust_string(&mut env, "NSObject".to_owned());
        let missing = ns_string::from_rust_string(
            &mut env,
            "DefinitelyNotAnIPhoneOSClass".to_owned(),
        );
        assert!(!NSClassFromString(&mut env, known).is_null());
        assert!(NSClassFromString(&mut env, missing).is_null());
        assert!(NSClassFromString(&mut env, nil).is_null());
    }

    #[test]
    fn autoreleased_return_value_claim_is_exported() {
        assert!(FUNCTIONS
            .iter()
            .any(|(name, _)| *name == "_objc_retainAutoreleasedReturnValue"));
    }

    #[test]
    fn arc_release_helper_is_exported() {
        assert!(FUNCTIONS.iter().any(|(name, _)| *name == "_objc_release"));
    }

    #[test]
    fn arc_autorelease_return_helper_is_exported() {
        assert!(FUNCTIONS
            .iter()
            .any(|(name, _)| *name == "_objc_autoreleaseReturnValue"));
    }

    #[test]
    fn arc_retain_helper_is_exported() {
        assert!(FUNCTIONS.iter().any(|(name, _)| *name == "_objc_retain"));
    }

    #[test]
    fn development_255_osmos_retain_autorelease_return_value_is_exported() {
        assert!(FUNCTIONS
            .iter()
            .any(|(name, _)| *name == "_objc_retainAutoreleaseReturnValue"));
    }

    #[test]
    fn phase28_retain_autorelease_balances_at_pool_drain() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let after_pool = env.objc.live_object_count();
        let object: id = msg_class![env; NSObject new];

        assert!(FUNCTIONS.iter().any(|(n, _)| *n == "_objc_retainAutorelease"));
        assert_eq!(objc_retainAutorelease(env, crate::objc::nil), crate::objc::nil);
        let returned = objc_retainAutorelease(env, object);
        assert_eq!(returned, object);
        assert_eq!(env.objc.get_refcount(object).get(), 2);

        release(env, object);
        () = msg![env; pool drain];
        assert_eq!(env.objc.live_object_count(), after_pool - 1);
    }

    #[test]
    fn development_255_osmos_retain_autorelease_return_value_balances_at_pool_drain() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let after_pool = env.objc.live_object_count();
        let object: id = msg_class![env; NSObject new];

        let returned = objc_retainAutoreleaseReturnValue(env, object);
        assert_eq!(returned, object);
        assert_eq!(env.objc.get_refcount(object).get(), 2);

        release(env, object);
        () = msg![env; pool drain];
        assert_eq!(env.objc.live_object_count(), after_pool - 1);
    }
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(NSStringFromSelector(_)),
    export_c_func!(NSSelectorFromString(_)),
    export_c_func!(NSClassFromString(_)),
    export_c_func!(NSStringFromClass(_)),
    export_c_func!(NSStringFromProtocol(_)),
    export_c_func!(objc_retainAutoreleasedReturnValue(_)),
    export_c_func!(objc_retainAutoreleaseReturnValue(_)),
    export_c_func!(objc_retainAutorelease(_)),
    export_c_func!(objc_release(_)),
    export_c_func!(objc_autoreleaseReturnValue(_)),
    export_c_func!(objc_retain(_)),
    export_c_func!(objc_retainBlock(_)),
];
