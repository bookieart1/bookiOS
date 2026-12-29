/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `NSPredicate`.

use super::ns_string;
use crate::objc::{
    autorelease, id, msg, msg_class, nil, objc_classes, release, ClassExports, HostObject, NSZonePtr,
};

struct NSPredicateHostObject {
    format: id,
    pattern: Option<LikePattern>,
}
impl HostObject for NSPredicateHostObject {}

enum Arguments {
    Variadic(crate::abi::DotDotDot),
    Array(id),
}

// Support the case-sensitive SELF LIKE %@ with one wildcard.
// Preserve the previous fallback for other predicates and escaped patterns.
fn pattern_filter(env: &mut crate::Environment, format: id, args: Arguments) -> Option<LikePattern> {
    if format == nil || !ns_string::to_rust_string(env, format).eq_ignore_ascii_case("SELF LIKE %@") {
        return None;
    }
    let pattern: id = match args {
        Arguments::Variadic(args) => args.start().next(env),
        Arguments::Array(array) => {
            if array == nil { return None; }
            let count: u32 = msg![env; array count];
            if count == 0 { return None; }
            msg![env; array objectAtIndex:0u32]
        }
    };
    let class: id = msg_class![env; NSString class];
    if pattern == nil || !{ let ok: bool = msg![env; pattern isKindOfClass:class]; ok } { return None; }
    let pattern = ns_string::to_rust_string(env, pattern);
    LikePattern::parse(&pattern)
}

struct LikePattern {
    prefix: String,
    suffix: String,
}

impl LikePattern {
    fn parse(pattern: &str) -> Option<Self> {
        if pattern.contains(['?', '\\', '[', ']']) { return None; }
        let (prefix, suffix) = pattern.split_once('*')?;
        if suffix.contains('*') { return None; }
        Some(Self { prefix: prefix.to_owned(), suffix: suffix.to_owned() })
    }

    fn matches(&self, value: &str) -> bool {
        value.strip_prefix(&self.prefix).is_some_and(|rest| rest.ends_with(&self.suffix))
    }
}

fn init_with_format(env: &mut crate::Environment, this: id, format: id, args: Arguments) -> id {
    let pattern = pattern_filter(env, format, args);
    let format = if format == nil {
        nil
    } else {
        msg![env; format copy]
    };
    *env.objc.borrow_mut(this) = NSPredicateHostObject { format, pattern };
    this
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation NSPredicate: NSObject

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::new(NSPredicateHostObject { format: nil, pattern: None });
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

+ (id)predicateWithFormat:(id)format, ...args {
    let predicate: id = msg![env; this alloc];
    let predicate = init_with_format(env, predicate, format, Arguments::Variadic(args));
    autorelease(env, predicate)
}

+ (id)predicateWithFormat:(id)format argumentArray:(id)arguments {
    let predicate: id = msg![env; this alloc];
    let predicate = init_with_format(env, predicate, format, Arguments::Array(arguments));
    autorelease(env, predicate)
}

- (id)initWithFormat:(id)format, ...args {
    init_with_format(env, this, format, Arguments::Variadic(args))
}

- (id)initWithFormat:(id)format argumentArray:(id)arguments {
    init_with_format(env, this, format, Arguments::Array(arguments))
}

- (id)predicateFormat {
    env.objc.borrow::<NSPredicateHostObject>(this).format
}

- (bool)evaluateWithObject:(id)object {
    if env.objc.borrow::<NSPredicateHostObject>(this).pattern.is_some() {
        let class: id = msg_class![env; NSString class];
        if object == nil || !{ let ok: bool = msg![env; object isKindOfClass:class]; ok } { return false; }
        let value = ns_string::to_rust_string(env, object);
        let host = env.objc.borrow::<NSPredicateHostObject>(this);
        return host.pattern.as_ref().unwrap().matches(&value);
    }
    // This is a compatibility fallback until predicate parsing is implemented.
    // Returning true preserves the candidate set instead of discarding data.
    log_once!("TODO: NSPredicate evaluation is not implemented; accepting the object");
    true
}

- (())dealloc {
    let format = env.objc.borrow::<NSPredicateHostObject>(this).format;
    release(env, format);
    env.objc.dealloc_object(this, &mut env.mem)
}

@end

// Public predicate subclasses also participate in runtime class checks.
// This does not supply the expression or compound constructors.
@implementation NSComparisonPredicate: NSPredicate
@end

@implementation NSCompoundPredicate: NSPredicate
@end

};

#[cfg(test)]
#[test]
fn phase28_predicate_classes_have_distinct_identity_and_shared_base() {
    let env = &mut crate::Environment::new_fake_for_test_with_thread();
    let base: id = msg_class![env; NSPredicate class];
    let cmp: id = msg_class![env; NSComparisonPredicate class];
    let group: id = msg_class![env; NSCompoundPredicate class];
    assert_ne!(cmp, group);
    assert_eq!(env.objc.get_superclass(cmp), base);
    assert_eq!(env.objc.get_superclass(group), base);
}

#[cfg(test)]
#[test]
fn phase28_predicate_directory_pattern() {
    use crate::{abi::DotDotDot, mem::ConstVoidPtr, Environment};
    let env = &mut Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let fmt = ns_string::get_static_str(env, "SELF like %@");
    let pat = ns_string::get_static_str(env, "*_Env.xml");
    let files: id = msg_class![env; NSMutableArray array];
    for name in ["Swaggie_Characters.xml","Swaggie_Control.xml","Swaggie_Env.xml","Swaggie_Info.xml","Swaggie_Paths.xml","Swaggie_ENV.xml","Swaggie_Env.xml.bak"] {
        let item = ns_string::get_static_str(env, name);
        let _: () = msg![env; files addObject:item];
    }
    let number: id = msg_class![env; NSNumber numberWithInt:7i32];
    let _: () = msg![env; files addObject:number];
    let args: id = msg_class![env; NSArray arrayWithObject:pat];
    let p: id = msg_class![env; NSPredicate predicateWithFormat:fmt argumentArray:args];
    let other: id = msg_class![env; NSPredicate alloc];
    env.cpu.regs_mut()[3] = pat.to_bits();
    let va = DotDotDot::for_test(3, ConstVoidPtr::from_bits(env.cpu.regs()[crate::cpu::Cpu::SP]));
    init_with_format(env, other, fmt, Arguments::Variadic(va));
    for predicate in [p,other] {
        let result: id = msg![env; files filteredArrayUsingPredicate:predicate];
        let n: u32 = msg![env; result count];
        assert_eq!(n,1);
        let only: id = msg![env; result objectAtIndex:0u32];
        assert_eq!(ns_string::to_rust_string(env,only),"Swaggie_Env.xml");
    }
    let unsupported = ns_string::get_static_str(env, "SELF == %@");
    assert!(pattern_filter(env,unsupported,Arguments::Array(args)).is_none());
    let nested = ns_string::get_static_str(env, "*_?nv.xml");
    let complex: id = msg_class![env; NSArray arrayWithObject:nested];
    assert!(pattern_filter(env,fmt,Arguments::Array(complex)).is_none());
    for (wildcard, keep, reject) in [
        ("Attract_*.xml","Attract_TY.xml","Char_TY.xml"),
        ("Rang_Attract*.xml","Rang_Attract_Ironbark.xml","Rang_Ironbark.xml"),
        ("Item_*.xml","Item_X.xml","Other_Item_X.xml"),
    ] {
        let pattern = ns_string::get_static_str(env, wildcard);
        let bindings: id = msg_class![env; NSArray arrayWithObject:pattern];
        let pred: id = msg_class![env; NSPredicate predicateWithFormat:fmt argumentArray:bindings];
        let yes = ns_string::get_static_str(env,keep);
        let no = ns_string::get_static_str(env,reject);
        let accepted: bool = msg![env; pred evaluateWithObject:yes];
        let rejected: bool = msg![env; pred evaluateWithObject:no];
        assert!(accepted && !rejected);
    }
    assert!(!LikePattern::parse("ab*bc").unwrap().matches("abc"));
    assert!(LikePattern::parse("A*.xml").unwrap().matches("A.xml"));
    assert!(LikePattern::parse("A*.xml").unwrap().matches("A\u{e9}.xml"));
    assert!(LikePattern::parse("a*b*c").is_none());
    release(env,other);
    let _: () = msg![env; pool drain];
    env.mem.free(stack);
}
