/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `NSObject`, the root of most class hierarchies in Objective-C.
//!
//! Resources:
//! - Apple's [Advanced Memory Management Programming Guide](https://developer.apple.com/library/archive/documentation/Cocoa/Conceptual/MemoryMgmt/Articles/MemoryMgmt.html)
//!   explains how reference counting works. Note that we are interested in what
//!   it calls "manual retain-release", not ARC.
//! - Apple's [Key-Value Coding Programming Guide](https://developer.apple.com/library/archive/documentation/Cocoa/Conceptual/KeyValueCoding/SearchImplementation.html)
//!   explains the algorithm `setValue:forKey:` should follow.
//!
//! See also: [crate::objc], especially the `objects` module.

use super::ns_string::{from_rust_string, to_rust_string};
use super::{ns_key_value_observing, NSTimeInterval, NSUInteger};
use crate::abi::GuestFunction;
use crate::cpu::Cpu;
use crate::frameworks::foundation::ns_run_loop::{
    add_perform_request, cancel_all_perform_requests_for_target, cancel_perform_requests,
    run_loop_for_thread,
};
use crate::frameworks::foundation::ns_thread::{detach_new_thread_inner, thread_id_for_ns_thread};
use crate::libc::semaphore::{host_destroy_semaphore, sem_wait};
use crate::mem::MutVoidPtr;
use crate::objc::{
    autorelease, id, msg, msg_class, msg_send, msg_send_no_type_checking, nil, objc_classes,
    release, retain, Class, ClassExports, NSZonePtr, ObjC, TrivialHostObject, SEL, TYPE_BOOL,
    TYPE_CHAR, TYPE_CLASS, TYPE_DOUBLE, TYPE_FLOAT, TYPE_ID, TYPE_INT, TYPE_LONG, TYPE_LONGLONG,
    TYPE_SEL, TYPE_SHORT, TYPE_UCHAR, TYPE_UINT, TYPE_ULONG, TYPE_ULONGLONG, TYPE_UNDEF,
    TYPE_USHORT, TYPE_VOID,
};
use crate::Environment;

// Three unsigned bytes occupy one ARM argument register. Require the
// exact named structure from the method, not merely another three-byte box.
fn three_byte_struct(types: &str, encoding: &[u8], bytes: &[u8]) -> Option<u32> {
    let start = types.find('{')?;
    let spec = types[start..].trim_end_matches(|c: char| c.is_ascii_digit());
    let name = spec.strip_prefix('{')?.strip_suffix("=CCC}")?;
    if name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        || spec.as_bytes() != encoding || bytes.len() != 3 {
        return None;
    }
    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], 0]))
}

// After self and _cmd, a flat unsigned pair occupies r2 and r3.
fn unsigned_pair(types: &str, encoding: &[u8], bytes: &[u8]) -> Option<(u32, u32)> {
    let spec = types[types.find('{')?..].trim_end_matches(|c: char| c.is_ascii_digit());
    let name = spec.strip_prefix('{')?.strip_suffix("=II}")?;
    if name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'?')
        || spec.as_bytes() != encoding || bytes.len() != 8 {
        return None;
    }
    Some((u32::from_le_bytes(bytes[..4].try_into().ok()?),
          u32::from_le_bytes(bytes[4..].try_into().ok()?)))
}

#[test]
fn phase32_pair_layout() {
    let ty = "v16@0:4{_ccBlendFunc=II}8";
    let src = b"{_ccBlendFunc=II}";
    assert_eq!(unsigned_pair(ty, src, &[1,0,0,0,3,3,0,0]), Some((1,771)));
    assert_eq!(unsigned_pair(ty, b"{other=II}", &[0;8]), None);
    assert_eq!(unsigned_pair(ty, src, &[0;7]), None);
}

// Exact, unqualified, flat three-float setter. On 32-bit ARM the
// first two words travel in r2/r3, the third at the top of the stack.
#[derive(Debug, PartialEq)]
struct TripleFloat([u32; 3]);

impl crate::abi::GuestArg for TripleFloat {
    const REG_COUNT: usize = 3;
    fn from_regs(regs: &[u32]) -> Self {
        Self(regs[..3].try_into().unwrap())
    }
    fn to_regs(self, regs: &mut [u32]) {
        regs[..3].copy_from_slice(&self.0);
    }
}

fn triple_float(types: &str, encoding: &[u8], bytes: &[u8]) -> Option<TripleFloat> {
    let start = types.find('{')?;
    let dest = types[start..].trim_end_matches(|c: char| c.is_ascii_digit());
    let name = dest.strip_prefix('{')?.strip_suffix("=fff}")?;
    if name.is_empty() || !name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'?')
        || dest.as_bytes() != encoding || bytes.len() != 12
    {
        return None;
    }
    Some(TripleFloat(std::array::from_fn(|i| {
        u32::from_le_bytes(bytes[4 * i..4 * i + 4].try_into().unwrap())
    })))
}

// The generic tokenizer intentionally collapses every aggregate to
// a single brace. Require exact legacy iPhone CGPoint float layout.
fn point_setter(types: &str) -> bool {
    types.trim_end_matches(|c: char| c.is_ascii_digit()).ends_with("{CGPoint=ff}")
}

pub(super) fn unbox_point(env: &Environment, value: id) -> Option<crate::frameworks::core_graphics::CGPoint> {
    use super::ns_value::NSValueHostObject;
    use crate::frameworks::core_graphics::CGPoint;
    match env.objc.get_host_object(value)?.as_any().downcast_ref::<NSValueHostObject>()? {
        NSValueHostObject::CGPoint(point) => Some(*point),
        NSValueHostObject::Raw { bytes, obj_c_type } if bytes.len() == 8 &&
            env.mem.cstr_at(*obj_c_type) == b"{CGPoint=ff}" => Some(CGPoint {
            x: f32::from_le_bytes(bytes[..4].try_into().unwrap()),
            y: f32::from_le_bytes(bytes[4..].try_into().unwrap()),
        }),
        _ => None,
    }
}

fn write_unsigned_byte(env: &mut Environment, value: id, field: MutVoidPtr) {
    let byte: u8 = msg![env; value unsignedCharValue];
    env.mem.write(field.cast(), byte);
}

fn write_inline_pair(env: &mut Environment, value: id, field: MutVoidPtr, point: bool) {
    if point {
        let point = unbox_point(env, value).expect("CGPoint ivar requires a matching point value");
        env.mem.write(field.cast(), point);
    } else {
        let size = unbox_size(env, value).expect("CGSize ivar requires a matching size value");
        env.mem.write(field.cast(), size);
    }
}

fn size_setter(types: &str) -> bool {
    types.trim_end_matches(|c: char| c.is_ascii_digit()).ends_with("{CGSize=ff}")
}

pub(super) fn unbox_size(env: &Environment, value: id) -> Option<crate::frameworks::core_graphics::CGSize> {
    use super::ns_value::NSValueHostObject;
    use crate::frameworks::core_graphics::CGSize;
    match env.objc.get_host_object(value)?.as_any().downcast_ref::<NSValueHostObject>()? {
        NSValueHostObject::CGSize(size) => Some(*size),
        NSValueHostObject::Raw { bytes, obj_c_type } if bytes.len() == 8 &&
            env.mem.cstr_at(*obj_c_type) == b"{CGSize=ff}" => Some(CGSize {
            width: f32::from_le_bytes(bytes[..4].try_into().unwrap()),
            height: f32::from_le_bytes(bytes[4..].try_into().unwrap()),
        }),
        _ => None,
    }
}

/// Decode the top-level Objective-C type tokens in a method encoding while
/// ignoring stack offsets and the contents of compound types.  Old games use
/// both compact encodings (v@:@) and offset-bearing encodings (v12@0:4i8).
pub(super) fn method_type_tokens(types: &str) -> Vec<char> {
    fn skip_balanced(bytes: &[u8], index: &mut usize, open: u8, close: u8) {
        let mut depth = 1usize;
        while *index < bytes.len() && depth != 0 {
            match bytes[*index] {
                b'"' => {
                    *index += 1;
                    while *index < bytes.len() && bytes[*index] != b'"' {
                        *index += 1;
                    }
                }
                value if value == open => depth += 1,
                value if value == close => depth -= 1,
                _ => {}
            }
            *index += 1;
        }
    }

    fn consume_type(bytes: &[u8], index: &mut usize) -> Option<char> {
        while *index < bytes.len() && b"rnNoORV".contains(&bytes[*index]) {
            *index += 1;
        }
        let first = *bytes.get(*index)?;
        *index += 1;
        match first {
            b'@' => {
                if bytes.get(*index) == Some(&b'?') {
                    *index += 1;
                } else if bytes.get(*index) == Some(&b'"') {
                    *index += 1;
                    while *index < bytes.len() && bytes[*index] != b'"' {
                        *index += 1;
                    }
                    *index += usize::from(*index < bytes.len());
                }
            }
            b'^' => {
                let _ = consume_type(bytes, index);
            }
            b'[' => skip_balanced(bytes, index, b'[', b']'),
            b'{' => skip_balanced(bytes, index, b'{', b'}'),
            b'(' => skip_balanced(bytes, index, b'(', b')'),
            b'b' => {
                while *index < bytes.len() && bytes[*index].is_ascii_digit() {
                    *index += 1;
                }
            }
            _ => {}
        }
        Some(first as char)
    }

    let bytes = types.as_bytes();
    let mut index = 0usize;
    let mut tokens = Vec::new();
    while index < bytes.len() {
        while index < bytes.len()
            && (bytes[index].is_ascii_digit() || matches!(bytes[index], b'+' | b'-' | b' ' | b'\t'))
        {
            index += 1;
        }
        if let Some(token) = consume_type(bytes, &mut index) {
            tokens.push(token);
        }
    }
    tokens
}

/// The `NSMethodSignature*` of an instance method of `class`, or nil if
/// there's no such method.
fn method_signature(env: &mut Environment, class: Class, sel: SEL) -> id {
    if !env.objc.class_has_method(class, sel) {
        return nil;
    }
    let sig = if let Some(&sig) = env.objc.class_get_method_signature(class, sel) {
        sig
    } else {
        // Host methods carry a compact type encoding generated from their Rust
        // signature. NSMethodSignature copies the encoding, so this temporary
        // guest C string can be released immediately after construction.
        let Some(types) = env
            .objc
            .class_get_method_types(class, sel)
            .map(str::to_owned)
        else {
            return nil;
        };
        let sig = env.mem.alloc_and_write_cstr(types.as_bytes()).cast_const();
        let result = msg_class![env; NSMethodSignature signatureWithObjCTypes:sig];
        env.mem.free(sig.cast_mut().cast());
        return result;
    };
    log_dbg!(
        "method signature: '{}' -> {:?}",
        sel.as_str(&env.mem),
        env.mem.cstr_at_utf8(sig)
    );
    msg_class![env; NSMethodSignature signatureWithObjCTypes:sig]
}

fn perform_selector_on_thread(
    env: &mut Environment,
    receiver: id,
    sel: SEL,
    thread: id,
    arg: id,
    wait: bool,
) {
    log_dbg!(
        "performSelector:{} onThread:{:?} withObject:{:?} waitUntilDone:{}",
        sel.as_str(&env.mem),
        thread,
        arg,
        wait
    );

    let Some(thread_id) = thread_id_for_ns_thread(env, thread) else {
        assert!(!wait, "cannot wait synchronously on an unstarted NSThread");
        super::ns_thread::queue_before_start(env, thread, receiver, sel, arg);
        return;
    };
    if wait && thread_id == env.current_thread {
        if sel.as_str(&env.mem).ends_with(':') {
            () = msg_send_no_type_checking(env, (receiver, sel, arg));
        } else {
            () = msg_send(env, (receiver, sel));
        }
        return;
    }

    let run_loop_class = env.objc.get_known_class("NSRunLoop", &mut env.mem);
    let run_loop = run_loop_for_thread(env, run_loop_class, thread_id);
    let sem = add_perform_request(env, run_loop, receiver, sel, arg, None, wait);
    if wait {
        sem_wait(env, sem);
        host_destroy_semaphore(env, sem);
    }
}

// A guest can release an arbitrarily long linked list from dealloc.
// Bound native recursion while draining the same guest thread's work
// before the outermost release returns. Headless fixtures may lack a thread.
fn finalize_object(env: &mut Environment, this: id) {
    let Some(thread) = env.threads.get_mut(env.current_thread) else {
        return run_finalizer(env, this);
    };
    let state = &mut thread.framework_state.foundation;
    if state.finalizer_depth >= 24 {
        state.pending_finalizers.push(this);
        return;
    }
    state.finalizer_depth += 1;
    run_finalizer(env, this);
    if env.get_tl_framework_state().foundation.finalizer_depth == 1 {
        while let Some(next) = env.get_tl_framework_state().foundation.pending_finalizers.pop() {
            run_finalizer(env, next);
        }
    }
    env.get_tl_framework_state().foundation.finalizer_depth -= 1;
}

fn run_finalizer(env: &mut Environment, this: id) {
    let class = ObjC::read_isa(this, &env.mem);
    env.objc.mark_dealloc_call(this, env.current_thread, true);
    () = msg![env; this dealloc];
    let parked = env.objc.mark_dealloc_call(this, env.current_thread, false);
    // Some framework classes free their host object directly and
    // never call NSObject.dealloc. Do not detach from a live pool.
    if env.objc.get_host_object(this).is_none() {
        crate::objc::objc_removeAssociatedObjects(env, this);
    }
    if parked && env.objc.note_returned_dealloc(this,class,&env.mem) && env.options.display_trace {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if N.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 10 {
            log!("p28-pool returned obj={:?} class={}",this,env.objc.get_class_name(class));
        }
    }
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation NSObject

+ (id)alloc {
    let obj: id = msg![env; this allocWithZone:(MutVoidPtr::null())];
    if env.objc.pool_checkout(obj,this,&mut env.mem,env.current_thread) && env.options.display_trace {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if N.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 10 {
            log!("p28-pool checkout obj={:?} class={}",obj,env.objc.get_class_name(this));
        }
    }
    obj
}
+ (id)allocWithZone:(NSZonePtr)_zone { // struct _NSZone*
    log_dbg!("[{:?} allocWithZone:]", this);
    let obj = env.objc.alloc_object(this, Box::new(TrivialHostObject), &mut env.mem);
    if env.options.objc_cxx_members {
        crate::objc::construct_object_members(env, obj, this)
    } else {
        obj
    }
}

+ (id)new {
    let new_object: id = msg![env; this alloc];
    msg![env; new_object init]
}

+ (Class)class {
    this
}
+ (Class)superclass {
    env.objc.get_superclass(this)
}
+ (id)self {
    this
}
// A class object is an instance of its metaclass. Sending it +class
// returns itself, so the instance implementations below cannot be reused.
// See Apple objc4-532.2/runtime/NSObject.mm, lines 1335-1356.
+ (bool)isMemberOfClass:(Class)class {
    ObjC::read_isa(this, &env.mem) == class
}
+ (bool)isKindOfClass:(Class)class {
    env.objc.class_is_subclass_of(ObjC::read_isa(this, &env.mem), class)
}
+ (bool)isSubclassOfClass:(Class)class {
    env.objc.class_is_subclass_of(this, class)
}
+ (bool)conformsToProtocol:(crate::mem::ConstVoidPtr)protocol {
    env.objc.class_conforms_to_protocol(this, protocol, &env.mem)
}

+ (i32)version {
    crate::objc::class_getVersion(env, this)
}
+ (())setVersion:(i32)version {
    crate::objc::class_setVersion(env, this, version)
}

// See the instance method section for the normal versions of these.
+ (id)retain {
    this // classes are not refcounted
}
+ (())release {
    // classes are not refcounted
}
+ (())autorelease {
    // classes are not refcounted
}

// Class objects are immutable singleton objects. Foundation collections copy
// keys through NSCopying, so NSObject supplies this class-side implementation.
+ (id)copyWithZone:(NSZonePtr)_zone {
    this
}

+ (bool)instancesRespondToSelector:(SEL)selector {
    if env.objc.is_unimplemented_class(this) || env.objc.is_fake_class(this) {
        false
    } else {
        env.objc.class_has_method(this, selector)
    }
}

+ (())cancelPreviousPerformRequestsWithTarget:(id)target selector:(SEL)selector object:(id)arg {
    let run_loop: id = msg_class![env; NSRunLoop currentRunLoop];
    cancel_perform_requests(env, run_loop, target, selector, arg);
}

+ (())cancelPreviousPerformRequestsWithTarget:(id)target {
    let run_loop: id = msg_class![env; NSRunLoop currentRunLoop];
    cancel_all_perform_requests_for_target(env, run_loop, target);
}

+ (bool)accessInstanceVariablesDirectly {
    true
}

+ (id)description {
    let name = env.objc.get_class_name(this);
    let str = from_rust_string(env, name.to_string());
    autorelease(env, str)
}

+ (id)debugDescription {
    msg![env; this description]
}

+ (id)instanceMethodSignatureForSelector:(SEL)sel {
    method_signature(env, this, sel)
}

+ (GuestFunction)instanceMethodForSelector:(SEL)selector {
    ObjC::class_get_method_guest_function(env, this, selector)
}

+ (())initialize {
    // Do nothing
}

+ (())load {
    // NSObject's implementation is effectively a no-op. A few older
    // frameworks explicitly call [super load] from their own +load method.
}

- (id)init {
    this
}

- (NSUInteger)retainCount {
    if env.objc.has_static_lifetime(this) {
        NSUInteger::MAX
    } else if env.objc.inside_final_release(this, env.current_thread) {
        1
    } else {
        env.objc.get_refcount(this).into()
    }
}

- (id)retain {
    log_dbg!("[{:?} retain]", this);
    if !env.objc.has_static_lifetime(this) {
        let before = env.objc.refcount_for_diagnostics(this).unwrap_or(0);
        env.objc.increment_refcount(this, &env.mem, env.current_thread);
        let after = env.objc.refcount_for_diagnostics(this).unwrap_or(0);
        env.diagnostic_object_lifetime("retain", this, before, after);
    }
    this
}
- (())release {
    log_dbg!("[{:?} release]", this);
    let regs = env.cpu.regs();
    let (pc, lr) = (regs[Cpu::PC], regs[Cpu::LR]);
    if !env.objc.has_static_lifetime(this) {
        let before = env.objc.refcount_for_diagnostics(this).unwrap_or(0);
        let reached_zero = env
            .objc
            .decrement_refcount(this, env.current_thread, pc, lr);
        let after = env.objc.refcount_for_diagnostics(this).unwrap_or(0);
        env.diagnostic_object_lifetime(
            if reached_zero { "release-to-zero" } else { "release" },
            this,
            before,
            after,
        );
        if reached_zero {
            finalize_object(env, this);
        }
    }
}
- (id)autorelease {
    if !env.objc.has_static_lifetime(this) {
        let refcount = env.objc.refcount_for_diagnostics(this).unwrap_or(0);
        env.diagnostic_object_lifetime("autorelease-scheduled", this, refcount, refcount);
        () = msg_class![env; NSAutoreleasePool addObject:this];
    }
    this
}

- (())dealloc {
    log_dbg!("[{:?} dealloc]", this);
    env.diagnostic_object_lifetime("dealloc", this, 0, 0);
    if env.options.objc_cxx_members {
        crate::objc::destroy_object_members(env, this);
    }
    crate::objc::objc_removeAssociatedObjects(env, this);
    ns_key_value_observing::forget_object(env, this);
    env.objc.dealloc_object(this, &mut env.mem)
}

- (id)self {
    this
}
- (Class)class {
    ObjC::read_isa(this, &env.mem)
}
- (Class)superclass {
    let class = ObjC::read_isa(this, &env.mem);
    env.objc.get_superclass(class)
}
- (bool)isMemberOfClass:(Class)class {
    let this_class: Class = msg![env; this class];
    class == this_class
}
- (bool)isKindOfClass:(Class)class {
    let this_class: Class = msg![env; this class];
    env.objc.class_is_subclass_of(this_class, class)
}
- (bool)conformsToProtocol:(crate::mem::ConstVoidPtr)protocol {
    let class = ObjC::read_isa(this, &env.mem);
    env.objc.class_conforms_to_protocol(class, protocol, &env.mem)
}

- (NSUInteger)hash {
    this.to_bits()
}

// To not confuse with isEqualTo:, which is
// a category of NSWhoseSpecifier!
// Reference https://nshipster.com/equality
- (bool)isEqual:(id)other {
    this == other
}

- (id)description {
    let class = ObjC::read_isa(this, &env.mem);
    let name = env.objc.get_class_name(class);
    let description = format!("<{name}: {this:?}>");
    let string = from_rust_string(env, description);
    autorelease(env, string)
}

- (id)debugDescription {
    msg![env; this description]
}

// TODO: localized description methods also? (not sure if NSObject has them)

// Objective-C allocations use the default guest heap.
- (NSZonePtr)zone {
    crate::libc::malloc::NSDefaultMallocZone(env).cast()
}

// Helper for NSCopying
- (id)copy {
    msg![env; this copyWithZone:(MutVoidPtr::null())]
}

// Helper for NSMutableCopying
- (id)mutableCopy {
    msg![env; this mutableCopyWithZone:(MutVoidPtr::null())]
}

// NSKeyValueCoding
// https://developer.apple.com/library/archive/documentation/Cocoa/Conceptual/KeyValueCoding/SearchImplementation.html
- (id)valueForKey:(id)key { // NSString*
    let key_string = to_rust_string(env, key); // TODO: avoid copy?
    assert!(key_string.is_ascii()); // TODO: do we have to handle non-ASCII keys?
    if key_string.is_empty() {
        let sel = env.objc.lookup_selector("valueForUndefinedKey:").unwrap();
        return msg_send(env, (this, sel, key));
    }
    let camel_case_key_string = format!("{}{}", key_string.as_bytes()[0].to_ascii_uppercase() as char, &key_string[1..]);
    let class: Class = msg![env; this class];

    // Search the standard KVC getter names in order.
    let getter = [
        format!("get{camel_case_key_string}"),
        key_string.to_string(),
        format!("is{camel_case_key_string}"),
        format!("_{key_string}"),
    ].into_iter().find_map(|name| {
        env.objc.lookup_selector(&name).filter(|&sel| env.objc.class_has_method(class, sel))
    });

    if let Some(sel) = getter {
        // Preserve the full return encoding for structure-valued getters.
        // The getter may carry stack offsets after the return type.
        let encoding = env.objc.class_get_method_types(class, sel).unwrap_or("");
        if encoding.starts_with("{CGRect={CGPoint=ff}{CGSize=ff}}") {
            let rect: crate::frameworks::core_graphics::CGRect = msg_send(env, (this, sel));
            return msg_class![env; NSValue valueWithCGRect:rect];
        }
        if encoding.starts_with("{CGAffineTransform=ffffff}") {
            let transform: crate::frameworks::core_graphics::cg_affine_transform::CGAffineTransform =
                msg_send(env, (this, sel));
            return msg_class![env; NSValue valueWithCGAffineTransform:transform];
        }
        if encoding.starts_with("{CGPoint=ff}") {
            let point: crate::frameworks::core_graphics::CGPoint = msg_send(env, (this, sel));
            return msg_class![env; NSValue valueWithCGPoint:point];
        }
        if encoding.starts_with("{CGSize=ff}") {
            let size: crate::frameworks::core_graphics::CGSize = msg_send(env, (this, sel));
            return msg_class![env; NSValue valueWithCGSize:size];
        }
        let return_type = encoding.chars().next().unwrap_or(TYPE_UNDEF);
        return match return_type {
            TYPE_ID | TYPE_CLASS => msg_send(env, (this, sel)),
            TYPE_BOOL => {
                let value: bool = msg_send(env, (this, sel));
                msg_class![env; NSNumber numberWithBool:value]
            },
            TYPE_CHAR => {
                let value: i8 = msg_send(env, (this, sel));
                msg_class![env; NSNumber numberWithChar:value]
            },
            TYPE_UCHAR => {
                let value: u8 = msg_send(env, (this, sel));
                msg_class![env; NSNumber numberWithUnsignedInt:(value as u32)]
            },
            TYPE_SHORT => {
                let value: i16 = msg_send(env, (this, sel));
                msg_class![env; NSNumber numberWithShort:value]
            },
            TYPE_USHORT => {
                let value: u16 = msg_send(env, (this, sel));
                msg_class![env; NSNumber numberWithUnsignedShort:value]
            },
            TYPE_INT | TYPE_LONG => {
                let value: i32 = msg_send(env, (this, sel));
                msg_class![env; NSNumber numberWithInt:value]
            },
            TYPE_UINT | TYPE_ULONG => {
                let value: u32 = msg_send(env, (this, sel));
                msg_class![env; NSNumber numberWithUnsignedInt:value]
            },
            TYPE_LONGLONG => {
                let value: i64 = msg_send(env, (this, sel));
                msg_class![env; NSNumber numberWithLongLong:value]
            },
            TYPE_ULONGLONG => {
                let value: u64 = msg_send(env, (this, sel));
                msg_class![env; NSNumber numberWithUnsignedLongLong:value]
            },
            TYPE_FLOAT => {
                let value: f32 = msg_send(env, (this, sel));
                msg_class![env; NSNumber numberWithFloat:value]
            },
            TYPE_DOUBLE => {
                let value: f64 = msg_send(env, (this, sel));
                msg_class![env; NSNumber numberWithDouble:value]
            },
            _ => unimplemented!("valueForKey: getter {} has unsupported return type {}", sel.as_str(&env.mem), return_type),
        };
    }

    // With direct ivar access enabled, use the standard KVC ivar search order.
    let access_sel = env.objc.lookup_selector("accessInstanceVariablesDirectly").unwrap();
    let access_ivars: bool = msg_send(env, (class, access_sel));
    if access_ivars {
        let ivar = env.objc.object_lookup_ivar(&env.mem, this, &format!("_{key_string}"))
            .or_else(|| env.objc.object_lookup_ivar(&env.mem, this, &format!("_is{camel_case_key_string}")))
            .or_else(|| env.objc.object_lookup_ivar(&env.mem, this, &key_string.to_string()))
            .or_else(|| env.objc.object_lookup_ivar(&env.mem, this, &format!("is{camel_case_key_string}")))
            .map(|(ivar_ptr, ivar_type)| (ivar_ptr, ivar_type.to_owned()));
        if let Some((ivar_ptr, ivar_type)) = ivar {
            return match ivar_type.chars().next().unwrap_or(TYPE_UNDEF) {
                TYPE_ID | TYPE_CLASS => {
                    let value: id = env.mem.read(ivar_ptr.cast());
                    value
                },
                TYPE_BOOL => {
                    let value: bool = env.mem.read(ivar_ptr.cast());
                    msg_class![env; NSNumber numberWithBool:value]
                },
                TYPE_CHAR => {
                    let value: i8 = env.mem.read(ivar_ptr.cast());
                    msg_class![env; NSNumber numberWithChar:value]
                },
                TYPE_UCHAR => {
                    let value: u8 = env.mem.read(ivar_ptr.cast());
                    msg_class![env; NSNumber numberWithUnsignedInt:(value as u32)]
                },
                TYPE_SHORT => {
                    let value: i16 = env.mem.read(ivar_ptr.cast());
                    msg_class![env; NSNumber numberWithShort:value]
                },
                TYPE_USHORT => {
                    let value: u16 = env.mem.read(ivar_ptr.cast());
                    msg_class![env; NSNumber numberWithUnsignedShort:value]
                },
                TYPE_INT | TYPE_LONG => {
                    let value: i32 = env.mem.read(ivar_ptr.cast());
                    msg_class![env; NSNumber numberWithInt:value]
                },
                TYPE_UINT | TYPE_ULONG => {
                    let value: u32 = env.mem.read(ivar_ptr.cast());
                    msg_class![env; NSNumber numberWithUnsignedInt:value]
                },
                TYPE_LONGLONG => {
                    let value: i64 = env.mem.read(ivar_ptr.cast());
                    msg_class![env; NSNumber numberWithLongLong:value]
                },
                TYPE_ULONGLONG => {
                    let value: u64 = env.mem.read(ivar_ptr.cast());
                    msg_class![env; NSNumber numberWithUnsignedLongLong:value]
                },
                TYPE_FLOAT => {
                    let value: f32 = env.mem.read(ivar_ptr.cast());
                    msg_class![env; NSNumber numberWithFloat:value]
                },
                TYPE_DOUBLE => {
                    let value: f64 = env.mem.read(ivar_ptr.cast());
                    msg_class![env; NSNumber numberWithDouble:value]
                },
                ivar_type => unimplemented!("valueForKey: ivar {} has unsupported type {}", key_string, ivar_type),
            };
        }
    }

    let sel = env.objc.lookup_selector("valueForUndefinedKey:").unwrap();
    msg_send(env, (this, sel, key))
}

- (id)valueForKeyPath:(id)key_path { // NSString*
    // A key path is evaluated one key at a time. This is deliberately built
    // on valueForKey: so dictionaries, accessor methods, scalar boxing and
    // direct-ivar lookup all keep their existing KVC semantics.
    let key_path = to_rust_string(env, key_path).into_owned();
    let mut value = this;
    for component in key_path.split('.') {
        if value == nil {
            break;
        }
        let key = from_rust_string(env, component.to_owned());
        value = msg![env; value valueForKey:key];
        release(env, key);
    }
    value
}

- (())setValue:(id)value
 forKeyPath:(id)key_path { // NSString*
    // Follow Foundation's default KVC contract: resolve every relationship
    // with valueForKey:, then apply the existing setValue:forKey: behavior to
    // the final object. This keeps accessor lookup, scalar unboxing, direct
    // ivar access, and undefined-key handling in one place.
    let key_path = to_rust_string(env, key_path).into_owned();
    let mut components = key_path.split('.').peekable();
    let mut destination = this;
    while let Some(component) = components.next() {
        let key = from_rust_string(env, component.to_owned());
        if components.peek().is_some() {
            destination = msg![env; destination valueForKey:key];
        } else {
            () = msg![env; destination setValue:value forKey:key];
        }
        release(env, key);
    }
}

- (id)dictionaryWithValuesForKeys:(id)keys { // NSArray*
    let count: NSUInteger = msg![env; keys count];
    let dictionary: id = msg_class![env; NSMutableDictionary dictionaryWithCapacity:count];
    for index in 0..count {
        let key: id = msg![env; keys objectAtIndex:index];
        let mut value: id = msg![env; this valueForKey:key];
        if value == nil {
            value = msg_class![env; NSNull null];
        }
        () = msg![env; dictionary setObject:value forKey:key];
    }
    dictionary
}

- (())setValuesForKeysWithDictionary:(id)keyed_values { // NSDictionary*
    // Objective-C messages sent to nil return zero/nil, so the equivalent
    // allKeys/count sequence is an intentional no-op for a nil argument.
    if keyed_values == nil {
        return;
    }
    // allKeys is a snapshot, so this remains well-defined even if the source
    // and receiver are the same mutable dictionary.
    let keys: id = msg![env; keyed_values allKeys];
    let count: NSUInteger = msg![env; keys count];
    for index in 0..count {
        let key: id = msg![env; keys objectAtIndex:index];
        let value: id = msg![env; keyed_values objectForKey:key];
        () = msg![env; this setValue:value forKey:key];
    }
}

- (id)valueForUndefinedKey:(id)key { // NSString*
    // TODO: Raise NSUnknownKeyException.
    let class: Class = ObjC::read_isa(this, &env.mem);
    let class_name_string = env.objc.get_class_name(class).to_owned();
    let key_string = to_rust_string(env, key);
    let mut fields = env.objc.debug_all_class_ivars_as_strings(class);
    fields.sort_unstable();
    fields.truncate(32);
    panic!("Object {:?} of class {:?} ({:?}) does not have a value for {} ({:?}), declared fields (first 32): {:?}",
        this, class_name_string, class, key_string, key, fields);
}

- (())setValue:(id)value
       forKey:(id)key { // NSString*
    let key_string = to_rust_string(env, key); // TODO: avoid copy?
    assert!(key_string.is_ascii()); // TODO: do we have to handle non-ASCII keys?
    let camel_case_key_string = format!("{}{}", key_string.as_bytes()[0].to_ascii_uppercase() as char, &key_string[1..]);

    let class = msg![env; this class];

    // TODO: If value is nil, the target ivar/method argument type must be
    // checked. If it's non-object type, invoke setNilValueForKey:
    // Object properties and setValue:forUndefinedKey: take nil as it is.
    let is_ns_value = value != nil && {
        let value_class = msg![env; value class];
        let ns_value_class = env.objc.get_known_class("NSValue", &mut env.mem);
        env.objc.class_is_subclass_of(value_class, ns_value_class)
    };

    #[cfg(windows)]
    if crate::phase1::automated() {
        static H: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if H.fetch_add(1, std::sync::atomic::Ordering::Relaxed)<12 {
            log!("coverage26 KVC setter {:?} boxed={is_ns_value}",env.objc.try_get_class_name(class));
        }
    }
    // Look for the first accessor named set<Key>: or _set<Key>, in that order.
    // If found, invoke it with the input value (or unwrapped value, as needed)
    // and finish.
    if let Some(sel) = env.objc.lookup_selector(&format!("set{camel_case_key_string}:")).filter(|&sel| env.objc.class_has_method(class, sel))
        .or_else(|| env.objc.lookup_selector(&format!("_set{camel_case_key_string}:"))).filter(|&sel| env.objc.class_has_method(class, sel)
    ) {
        // KVC extracts a scalar according to the destination. XML loaders
        // commonly supply numeric text. Passing the object itself to a float
        // setter would instead reinterpret its address as a tiny float.
        if value != nil && !is_ns_value {
            let string = env.objc.get_known_class("NSString", &mut env.mem);
            let actual = ObjC::read_isa(value, &env.mem);
            if env.objc.class_is_subclass_of(actual, string) {
                let method = env.objc.get_class_method(class, sel);
                if matches!(method_type_tokens(&method.types).as_slice(),
                    [TYPE_VOID, TYPE_ID | TYPE_CLASS, TYPE_SEL, TYPE_FLOAT])
                {
                    let number: f32 = msg![env; value floatValue];
                    #[cfg(windows)]
                    if crate::phase1::automated() {
                        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
                        if N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)<36 {
                            log!("coverage26 KVC extracted {:?} {key_string} {number}",env.objc.try_get_class_name(class));
                        }
                    }
                    () = msg_send(env, (this, sel, number));
                    return;
                }
            }
        }
        if is_ns_value {
            // NSValue is also an object. Only scalar destinations unbox it.
            // Find the selector's first (and only) argument type:
            let types = env.objc.get_class_method(class, sel).types.clone();
            let tokens = method_type_tokens(&types);
            assert_eq!(tokens.first(), Some(&TYPE_VOID));
            assert!(matches!(tokens.get(1), Some(&TYPE_ID | &TYPE_CLASS)));
            assert_eq!(tokens.get(2), Some(&TYPE_SEL));
            let argument_type = tokens.get(3).copied();
            assert_eq!(tokens.len(), 4, "KVC setter must have exactly one explicit argument");

            match argument_type.unwrap() {
                TYPE_ID | TYPE_CLASS => {
                    () = msg_send(env, (this, sel, value));
                },
                TYPE_CHAR => {
                    let value: i8 = msg![env; value charValue];
                    () = msg_send(env, (this, sel, value));
                },
                TYPE_UCHAR => {
                    let value: u8 = msg![env; value unsignedCharValue];
                    () = msg_send(env, (this, sel, value));
                },
                TYPE_BOOL => {
                    let value: bool = msg![env; value boolValue];
                    () = msg_send(env, (this, sel, value));
                },
                TYPE_DOUBLE => {
                    let value: f64 = msg![env; value doubleValue];
                    () = msg_send(env, (this, sel, value));
                },
                TYPE_FLOAT => {
                    let value: f32 = msg![env; value floatValue];
                    () = msg_send(env, (this, sel, value));
                },
                TYPE_INT => {
                    let value: i32 = msg![env; value intValue];
                    () = msg_send(env, (this, sel, value));
                },
                TYPE_LONGLONG => {
                    let value: i64 = msg![env; value longLongValue];
                    () = msg_send(env, (this, sel, value));
                },
                TYPE_UINT => {
                    let value: u32 = msg![env; value unsignedIntValue];
                    () = msg_send(env, (this, sel, value));
                },
                TYPE_ULONGLONG => {
                    let value: u64 = msg![env; value unsignedLongLongValue];
                    () = msg_send(env, (this, sel, value));
                },
                '{' if types.trim_end_matches(|c:char| c.is_ascii_digit()).ends_with("=II}") => {
                    use super::ns_value::NSValueHostObject;
                    let (a,b) = match env.objc.get_host_object(value)
                        .and_then(|obj|obj.as_any().downcast_ref::<NSValueHostObject>()) {
                        Some(NSValueHostObject::Raw {bytes,obj_c_type}) =>
                            unsigned_pair(&types,env.mem.cstr_at(*obj_c_type),bytes),
                        _ => None,
                    }.expect("expected a matching unsigned pair");
                    () = msg_send(env,(this,sel,a,b));
                }
                '{' if types.trim_end_matches(|c: char| c.is_ascii_digit()).ends_with("{CGRect={CGPoint=ff}{CGSize=ff}}") => {
                    let rect: crate::frameworks::core_graphics::CGRect = msg![env; value CGRectValue];
                    () = msg_send(env, (this, sel, rect));
                }
                '{' if types.trim_end_matches(|c: char| c.is_ascii_digit()).ends_with("{CGAffineTransform=ffffff}") => {
                    let affine: crate::frameworks::core_graphics::cg_affine_transform::CGAffineTransform =
                        msg![env; value CGAffineTransformValue];
                    () = msg_send(env, (this, sel, affine));
                }
                '{' if point_setter(&types) => {
                    let point = unbox_point(env, value).expect("CGPoint setter requires a matching point value");
                    () = msg_send(env, (this, sel, point));
                }
                '{' if size_setter(&types) => {
                    let size = unbox_size(env, value).expect("CGSize setter requires a matching size value");
                    () = msg_send(env, (this, sel, size));
                }
                '{' if types.trim_end_matches(|c:char| c.is_ascii_digit()).ends_with("=CCC}") => {
                    use super::ns_value::NSValueHostObject;
                    let word = match env.objc.get_host_object(value)
                        .and_then(|obj|obj.as_any().downcast_ref::<NSValueHostObject>()) {
                        Some(NSValueHostObject::Raw {bytes,obj_c_type}) =>
                            three_byte_struct(&types,env.mem.cstr_at(*obj_c_type),bytes),
                        _ => None,
                    }.expect("expected a matching three-byte value");
                    () = msg_send(env,(this,sel,word));
                }
                '{' => {
                    use super::ns_value::NSValueHostObject;
                    let triple = match env.objc.get_host_object(value)
                        .and_then(|o| o.as_any().downcast_ref::<NSValueHostObject>()) {
                        Some(NSValueHostObject::Raw { bytes, obj_c_type }) =>
                            triple_float(&types, env.mem.cstr_at(*obj_c_type), bytes),
                        _ => None,
                    };
                    if let Some(triple) = triple {
                        () = msg_send(env, (this, sel, triple));
                    } else {
                        unimplemented!("Unsupported KVC aggregate setter {types} for {key_string}");
                    }
                }
                argument_type => unimplemented!("TODO: [(NSObject*){:?} setValue:{:?} forKey:{:?}]: Received an NSValue which must be unwrapped to type {}", this, value, key, argument_type)
            };
        } else {
            () = msg_send(env, (this, sel, value));
        }
        return;
    }

    // If no simple accessor is found, and if the class method
    // accessInstanceVariablesDirectly returns YES, look for an instance
    // variable with a name like _<key>, _is<Key>, <key>, or is<Key>,
    // in that order.
    // If found, set the variable directly with the input value
    // (or unwrapped value) and finish.
    let sel = env.objc.lookup_selector("accessInstanceVariablesDirectly").unwrap();
    let accessInstanceVariablesDirectly = msg_send(env, (class, sel));
    if accessInstanceVariablesDirectly {
        let keys = [format!("_{key_string}"), format!("_is{camel_case_key_string}"),
                    key_string.to_string(), format!("is{camel_case_key_string}")];
        if let Some((ivar_key, (ivar_ptr, ivar_type))) = keys.iter().find_map(|k|
            env.objc.object_lookup_ivar(&env.mem, this, k).map(|field| (k, field))
        ) {
            if ivar_type == "C" {
                // An unboxed byte can be the last field of an odd-sized instance.
                // Never store a whole object pointer into a scalar destination.
                assert!(is_ns_value && env.objc.checked_inline_byte(&env.mem, this, ivar_key),
                    "Invalid unsigned byte value or ivar storage");
                write_unsigned_byte(env, value, ivar_ptr.cast());
                return;
            }
            if matches!(ivar_type, "{CGPoint=ff}" | "{CGPoint=\"x\"f\"y\"f}" |
                                   "{CGSize=ff}" | "{CGSize=\"width\"f\"height\"f}") {
                assert!(is_ns_value && env.objc.checked_inline_pair(&env.mem, this, ivar_key),
                    "Invalid boxed value or pair ivar storage");
                write_inline_pair(env, value, ivar_ptr.cast(), ivar_type.starts_with("{CGPoint="));
                return;
            }
            if is_ns_value {
                // If value is a NSValue, it must be unwrapped
                match ivar_type.chars().next().unwrap() {
                    TYPE_ID | TYPE_CLASS => {
                        let old: id = env.mem.read(ivar_ptr.cast());
                        retain(env, value);
                        env.mem.write(ivar_ptr.cast(), value);
                        release(env, old);
                    },
                    TYPE_CHAR => {
                        let value: i8 = msg![env; value charValue];
                        env.mem.write(ivar_ptr.cast(), value);
                    },
                    TYPE_BOOL => {
                        let value: bool = msg![env; value boolValue];
                        env.mem.write(ivar_ptr.cast(), value);
                    },
                    TYPE_DOUBLE => {
                        let value: f64 = msg![env; value doubleValue];
                        env.mem.write(ivar_ptr.cast(), value);
                    },
                    TYPE_FLOAT => {
                        let value: f32 = msg![env; value floatValue];
                        env.mem.write(ivar_ptr.cast(), value);
                    },
                    TYPE_INT => {
                        let value: i32 = msg![env; value intValue];
                        env.mem.write(ivar_ptr.cast(), value);
                    },
                    TYPE_LONGLONG => {
                        let value: i64 = msg![env; value longLongValue];
                        env.mem.write(ivar_ptr.cast(), value);
                    },
                    TYPE_UINT => {
                        let value: u32 = msg![env; value unsignedIntValue];
                        env.mem.write(ivar_ptr.cast(), value);
                    },
                    TYPE_ULONGLONG => {
                        let value: u64 = msg![env; value unsignedLongLongValue];
                        env.mem.write(ivar_ptr.cast(), value);
                    },
                    _ => unimplemented!("TODO: [(NSObject*){:?} setValue:{:?} forKey:{:?}]: Received an NSValue which must be unwrapped to type {}", this, value, key, ivar_type)
                };
            } else {
                retain(env, value);
                env.mem.write(ivar_ptr.cast(), value);
            };
            return;
        }
    }

    // Upon finding no accessor or instance variable,
    // invoke setValue:forUndefinedKey:.
    // This raises an exception by default, but a subclass of NSObject
    // may provide key-specific behavior.
    let sel = env.objc.lookup_selector("setValue:forUndefinedKey:").unwrap();
    () = msg_send(env, (this, sel, value, key));
}

- (())setValue:(id)_value
forUndefinedKey:(id)key { // NSString*
    // TODO: Raise NSUnknownKeyException
    let class: Class = ObjC::read_isa(this, &env.mem);
    let class_name_string = env.objc.get_class_name(class).to_owned(); // TODO: Avoid copying
    let key_string = to_rust_string(env, key);
    panic!("Object {:?} of class {:?} ({:?}) does not have a setter for {} ({:?})\
        \nAvailable selectors: {}\nAvailable ivars: {}",
        this, class_name_string, class, key_string, key,
        env.objc.debug_all_class_selectors_as_strings(&env.mem, class).join(", "),
        env.objc.debug_all_class_ivars_as_strings(class).join(", "));
}

// NSKeyValueObserving
- (())addObserver:(id)observer
       forKeyPath:(id)key_path // NSString *
          options:(NSUInteger)options
          context:(MutVoidPtr)context {
    ns_key_value_observing::add_observer(env, this, observer, key_path, options, context);
}
- (())removeObserver:(id)observer
          forKeyPath:(id)key_path { // NSString *
    ns_key_value_observing::remove_observer(env, this, observer, key_path, None);
}
- (())removeObserver:(id)observer
          forKeyPath:(id)key_path // NSString *
             context:(MutVoidPtr)context {
    ns_key_value_observing::remove_observer(env, this, observer, key_path, Some(context));
}
- (())willChangeValueForKey:(id)key { // NSString *
    ns_key_value_observing::will_change(env, this, key);
}
- (())didChangeValueForKey:(id)key { // NSString *
    ns_key_value_observing::did_change(env, this, key);
}

- (id)methodSignatureForSelector:(SEL)sel {
    let class = ObjC::read_isa(this, &env.mem);
    method_signature(env, class, sel)
}

- (bool)respondsToSelector:(SEL)selector {
    env.objc.object_has_method(&env.mem, this, selector)
}

- (id)performSelector:(SEL)sel {
    assert!(!sel.is_null());
    msg_send_no_type_checking(env, (this, sel))
}

- (id)performSelector:(SEL)sel
           withObject:(id)o1 {
    assert!(!sel.is_null());
    msg_send_no_type_checking(env, (this, sel, o1))
}

- (id)performSelector:(SEL)sel
           withObject:(id)o1
           withObject:(id)o2 {
    assert!(!sel.is_null());
    msg_send_no_type_checking(env, (this, sel, o1, o2))
}

- (())performSelectorInBackground:(SEL)sel
                       withObject:(id)arg {
    detach_new_thread_inner(env, sel, this, arg, /* tolerate_type_mismatch: */ true)
}

- (())performSelector:(SEL)sel withObject:(id)arg afterDelay:(NSTimeInterval)delay inModes:(id)modes {
    let run_loop: id = msg_class![env; NSRunLoop currentRunLoop];
    super::ns_run_loop::schedule_in_modes(env, run_loop, this, sel, arg, delay, 0, modes);
}

- (())performSelector:(SEL)sel withObject:(id)arg afterDelay:(NSTimeInterval)delay {
    let run_loop: id = msg_class![env; NSRunLoop currentRunLoop];
    add_perform_request(env, run_loop, this, sel, arg, Some(delay), false);
}

- (())performSelector:(SEL)sel
              onThread:(id)thread
            withObject:(id)arg
         waitUntilDone:(bool)wait {
    perform_selector_on_thread(env, this, sel, thread, arg, wait);
}

- (())performSelector:(SEL)sel
              onThread:(id)thread
            withObject:(id)arg
         waitUntilDone:(bool)wait
                 modes:(id)_modes {
    // The emulated run loop currently has a single effective mode, so all
    // accepted mode arrays map to that queue. Scheduling and wait semantics
    // are otherwise shared with the four-argument API.
    perform_selector_on_thread(env, this, sel, thread, arg, wait);
}

- (())performSelectorOnMainThread:(SEL)sel withObject:(id)arg waitUntilDone:(bool)wait {
    log_dbg!("performSelectorOnMainThread:{} withObject:{:?} waitUntilDone:{}", sel.as_str(&env.mem), arg, wait);
    if wait && env.current_thread == 0 {
        if sel.as_str(&env.mem).ends_with(':') {
            // Like performSelector:withObject:, the method may take a
            // non-object argument.
            () = msg_send_no_type_checking(env, (this, sel, arg));
        } else {
            // As on a device, a method without one ignores the argument.
            () = msg_send(env, (this, sel));
        }
        return;
    }
    if env.bundle.bundle_identifier().starts_with("com.gameloft.POP") && (sel == env.objc.lookup_selector("startMovie:").unwrap() || sel == env.objc.lookup_selector("stopMovie").unwrap()) && wait {
        log!("Applying game-specific hack for PoP: WW: ignoring performSelectorOnMainThread:SEL({}) waitUntilDone:true", sel.as_str(&env.mem));
        return;
    }
    if env.bundle.bundle_identifier().starts_with("com.gameloft.Asphalt5") && (sel == env.objc.lookup_selector("startMovie:").unwrap() || sel == env.objc.lookup_selector("stopMovie:").unwrap()) && wait {
        log!("Applying game-specific hack for Asphalt5: ignoring performSelectorOnMainThread:SEL({}) waitUntilDone:true", sel.as_str(&env.mem));
        return;
    }
    if env.bundle.bundle_identifier().starts_with("com.gameloft.SplinterCell") && sel == env.objc.lookup_selector("startMovie:").unwrap() && wait {
        log!("Applying game-specific hack for SplinterCell: ignoring performSelectorOnMainThread:SEL({}) waitUntilDone:true", sel.as_str(&env.mem));
        return;
    }
    if env.bundle.bundle_identifier().starts_with("com.gameloft.AssassinsCreed") && sel == env.objc.lookup_selector("moviePlayerInit:").unwrap() && wait {
        log!("Applying game-specific hack for AssassinsCreed: ignoring performSelectorOnMainThread:SEL(moviePlayerInit:) waitUntilDone:true");
        return;
    }
    if env.bundle.bundle_identifier().starts_with("com.gameloft.Ferrari") && wait {
        if sel == env.objc.lookup_selector("startMovie:").unwrap() {
            log!("Applying game-specific hack for Ferrari GT: ignoring performSelectorOnMainThread:SEL({}) waitUntilDone:true", sel.as_str(&env.mem));
            return;
        }
        if sel == env.objc.lookup_selector("initTextInput:").unwrap() || sel == env.objc.lookup_selector("removeTextField:").unwrap() {
            log!("Applying game-specific hack for Ferrari GT: performing performSelectorOnMainThread:SEL({}) waitUntilDone:true on thread {}", sel.as_str(&env.mem), env.current_thread);
            () = msg_send(env, (this, sel, arg));
            return;
        }
    }
    if env.bundle.bundle_identifier().starts_with("com.gameloft.HOS2") && wait {
        if sel == env.objc.lookup_selector("loadMovie:").unwrap() || sel == env.objc.lookup_selector("sendGameInfo").unwrap() || sel == env.objc.lookup_selector("setStatusBar:").unwrap() {
            log!("Applying game-specific hack for HOS2: performing performSelectorOnMainThread:SEL({}) waitUntilDone:true on thread {}", sel.as_str(&env.mem), env.current_thread);
            if sel.as_str(&env.mem).ends_with(':') {
                () = msg_send(env, (this, sel, arg));
            } else {
                assert!(arg.is_null());
                () = msg_send(env, (this, sel));
            }
            return;
        }
        if sel == env.objc.lookup_selector("startMovie:").unwrap() || sel == env.objc.lookup_selector("stopMovie:").unwrap() {
            log!("Applying game-specific hack for HOS2: ignoring performSelectorOnMainThread:SEL({}) waitUntilDone:true", sel.as_str(&env.mem));
            return;
        }
    }

    let run_loop: id = msg_class![env; NSRunLoop mainRunLoop];
    let sem = add_perform_request(env, run_loop, this, sel, arg, None, wait);
    if wait {
        sem_wait(env, sem);
        host_destroy_semaphore(env, sem);
    }
}

- (GuestFunction)methodForSelector:(SEL)selector {
    let isa = ObjC::read_isa(this, &env.mem);
    ObjC::class_get_method_guest_function(env, isa, selector)
}

// UINibLoadingAdditions protocol
- (())awakeFromNib {
    // no-op
}

@end

// The literal's isa must participate in NSObject category dispatch and
// signature lookup. Ownership is still handled by the Blocks runtime.
@implementation NSBlock: NSObject
@end
@implementation __NSStackBlock__: NSBlock
@end
@implementation __NSGlobalBlock__: NSBlock
@end
@implementation __NSMallocBlock__: NSBlock
@end

};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::objc::release;

    #[test]
    fn deep_final_release_drains_owned_children_before_returning() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let mut child: id = msg_class![env; NSMutableArray new];
        let mut objects = vec![child];
        for _ in 0..512 {
            let parent: id = msg_class![env; NSMutableArray new];
            () = msg![env; parent addObject:child];
            release(env, child);
            objects.push(parent);
            child = parent;
        }
        release(env, child);
        assert!(objects.into_iter().all(|obj| env.objc.get_host_object(obj).is_none()));
        let state = &env.get_tl_framework_state().foundation;
        assert_eq!(state.finalizer_depth, 0);
        assert!(state.pending_finalizers.is_empty());
    }

    #[test]
    fn phase28_instance_self_preserves_identity_and_ownership() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let obj: id = msg_class![env; NSMutableArray new];
        let before: NSUInteger = msg![env; obj retainCount];
        let same: id = msg![env; obj self];
        let after: NSUInteger = msg![env; obj retainCount];
        assert_eq!(same, obj);
        assert_eq!(before, after);
        let cls: id = msg_class![env; NSMutableArray class];
        let same_class: id = msg_class![env; NSMutableArray self];
        assert_eq!(same_class, cls);
        release(env, obj);
    }

    #[test]
    fn phase28_unsigned_byte_writes_do_not_touch_neighbors() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let data = env.mem.alloc(3);
        for v in [0u32, 128, 255] {
            let value: id = msg_class![env; NSNumber numberWithUnsignedInt:v];
            env.mem.bytes_at_mut(data.cast(), 3).fill(0x5a);
            write_unsigned_byte(env, value, (data.cast::<u8>() + 1u32).cast());
            assert_eq!(env.mem.bytes_at(data.cast(), 3), &[0x5a, v as u8, 0x5a]);
        }
        () = msg![env; pool drain];
        env.mem.free(data);
        env.mem.free(stack);
    }

    #[test]
    fn phase28_size_setter_rejects_unrelated_same_size_boxes() {
        use crate::frameworks::core_graphics::{CGSize, CGPoint};
        assert!(size_setter("v16@0:4{CGSize=ff}8"));
        assert!(size_setter("v@:{CGSize=ff}"));
        assert!(!size_setter("v16@0:4{CGPoint=ff}8"));
        assert!(!size_setter("v24@0:4{CGSize=dd}8"));
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let size = CGSize { width: -1.25, height: 42.75 };
        let value: id = msg_class![env; NSValue valueWithCGSize:size];
        assert_eq!(unbox_size(env,value),Some(size));
        let point = CGPoint { x: -1.25, y: 42.75 };
        let value: id = msg_class![env; NSValue valueWithCGPoint:point];
        assert_eq!(unbox_size(env,value),None);
        let storage = env.mem.alloc_and_write(size);
        let kind = env.mem.alloc_and_write_cstr(b"{CGSize=ff}");
        let ptr:crate::mem::ConstVoidPtr = storage.cast_const().cast();
        let value: id = msg_class![env; NSValue valueWithBytes:ptr objCType:(kind.cast_const())];
        env.mem.free(storage.cast());
        env.mem.free(kind.cast());
        assert_eq!(unbox_size(env,value),Some(size));
        release(env,pool);
        env.cpu.regs_mut()[Cpu::SP]=0;
        env.mem.free(stack);
    }

    #[test]
    fn phase28_three_bytes_are_one_word_with_no_padding_read() {
        let t = "v11@0:4{_ccColor3B=CCC}8";
        let source = b"{_ccColor3B=CCC}";
        assert_eq!(three_byte_struct(t, source, &[0x12,0xff,0x45]),Some(0x0045ff12));
        assert_eq!(three_byte_struct(t, source, &[1,2,3,4]),None);
        assert_eq!(three_byte_struct(t, source, &[1,2]),None);
        assert_eq!(three_byte_struct(t, b"{Other=CCC}", &[1,2,3]),None);
        assert_eq!(three_byte_struct("v11@0:4{A=ccc}8", b"{A=ccc}", &[1,2,3]),None);
        assert_eq!(three_byte_struct("v11@0:4{X={A=CCC}}8", b"{X={A=CCC}}", &[1,2,3]),None);
    }

    #[test]
    fn phase28_triple_float_requires_exact_flat_layout() {
        use crate::abi::GuestArg;
        let words = [0.0f32.to_bits(), (-2000.0f32).to_bits(), 3.5f32.to_bits()];
        let bytes = words.map(u32::to_le_bytes).concat();
        let setter = "v20@0:4{Vector=fff}8";
        let kind = b"{Vector=fff}";
        let value = triple_float(setter, kind, &bytes).unwrap();
        let mut regs = [1, 2, 3, 4];
        value.to_regs(&mut regs);
        assert_eq!(regs[..3],words);
        assert_eq!(regs[3],4);
        assert_eq!(TripleFloat::from_regs(&regs),TripleFloat(words));
        let mut env = crate::Environment::new_fake_for_test_with_thread();
        let mut regs = [0u32; 16];
        let stack: crate::mem::MutPtr<u32> = env.mem.alloc(12).cast();
        env.mem.write(stack, 0xaaaaaaaa_u32);
        env.mem.write(stack+2, 0xcccccccc_u32);
        regs[13] = (stack+2).to_bits();
        let old_sp = crate::abi::extend_stack_for_args(5,&mut regs);
        let mut offset = 2;
        crate::abi::write_next_arg(&mut offset,&mut regs,&mut env.mem,
            TripleFloat(words));
        assert_eq!(offset, 5);
        assert_eq!(regs[..4], [0,0,words[0],words[1]]);
        assert_eq!(regs[13], old_sp-4);
        assert_eq!(env.mem.read(stack+1),words[2]);
        assert_eq!(env.mem.read(stack),0xaaaaaaaa);
        assert_eq!(env.mem.read(stack+2),0xcccccccc);
        env.mem.free(stack.cast());
        assert!(triple_float(setter, b"{Color=fff}", &bytes).is_none());
        assert!(triple_float(setter, kind, &bytes[..8]).is_none());
        assert!(triple_float("v@:{A=iii}", b"{A=iii}", &bytes).is_none());
        assert!(triple_float("v@:{V={A=fff}}", b"{V={A=fff}}", &bytes).is_none());
    }

    #[test]
    fn phase28_point_setter_rejects_unrelated_same_size_boxes() {
        use crate::frameworks::core_graphics::{CGPoint, CGSize};
        assert!(point_setter("v16@0:4{CGPoint=ff}8"));
        assert!(point_setter("v@:{CGPoint=ff}"));
        assert!(!point_setter("v16@0:4{CGSize=ff}8"));
        assert!(!point_setter("v24@0:4{CGPoint=dd}8"));
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let point = CGPoint { x: -1.25, y: 42.75 };
        let value: id = msg_class![env; NSValue valueWithCGPoint:point];
        let fields = env.mem.alloc(16);
        env.mem.bytes_at_mut(fields.cast(), 16).fill(0xa5);
        let inner = MutVoidPtr::from_bits(fields.to_bits() + 4);
        write_inline_pair(env, value, inner, true);
        assert_eq!(env.mem.read(inner.cast::<CGPoint>()), point);
        let bytes = env.mem.bytes_at(fields.cast(), 16);
        assert_eq!(&bytes[..4], &[0xa5; 4]);
        assert_eq!(&bytes[12..], &[0xa5; 4]);
        env.mem.free(fields);
        assert_eq!(unbox_point(env,value),Some(point));
        let size = CGSize { width: -1.25, height: 42.75 };
        let value: id = msg_class![env; NSValue valueWithCGSize:size];
        assert_eq!(unbox_point(env,value),None);
        let storage = env.mem.alloc_and_write(point);
        let kind = env.mem.alloc_and_write_cstr(b"{CGPoint=ff}");
        let ptr:crate::mem::ConstVoidPtr = storage.cast_const().cast();
        let value: id = msg_class![env; NSValue valueWithBytes:ptr objCType:(kind.cast_const())];
        env.mem.free(storage.cast());
        env.mem.free(kind.cast());
        assert_eq!(unbox_point(env,value),Some(point));
        release(env,pool);
        env.cpu.regs_mut()[Cpu::SP]=0;
        env.mem.free(stack);
    }

    #[test]
    fn method_type_parser_handles_offsets_and_compound_arguments() {
        assert_eq!(method_type_tokens("v12@0:4i8"), vec!['v', '@', ':', 'i']);
        assert_eq!(
            method_type_tokens("v24@0:4{CGPoint=ff}8"),
            vec!['v', '@', ':', '{']
        );
        assert_eq!(
            method_type_tokens("v@:@\"NSString\""),
            vec!['v', '@', ':', '@']
        );
        assert_eq!(method_type_tokens("v16@0:4@?8"), vec!['v', '@', ':', '@']);
    }

    #[test]
    fn instance_description_is_inherited_without_replacing_overrides() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;

        let object: id = msg_class![env; NSObject new];
        let description: id = msg![env; object description];
        let description = to_rust_string(env, description);
        assert!(description.starts_with("<NSObject: 0x"));
        assert!(description.ends_with('>'));

        let string = from_rust_string(env, "override".to_string());
        let string_description: id = msg![env; string description];
        assert_eq!(string_description, string);

        release(env, object);
        release(env, string);
    }

    #[test]
    fn set_values_for_keys_with_dictionary_uses_normal_kvc_setters() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let source: id = msg_class![env; NSMutableDictionary new];
        let target: id = msg_class![env; NSMutableDictionary new];
        let key = from_rust_string(env, "score".to_owned());
        let value = from_rust_string(env, "100".to_owned());
        () = msg![env; source setObject:value forKey:key];

        () = msg![env; target setValuesForKeysWithDictionary:source];
        let copied: id = msg![env; target objectForKey:key];
        assert_eq!(copied, value);

        // A nil source has no keys and must leave the receiver unchanged.
        () = msg![env; target setValuesForKeysWithDictionary:nil];
        let still_copied: id = msg![env; target objectForKey:key];
        assert_eq!(still_copied, value);

        release(env, value);
        release(env, key);
        release(env, target);
        release(env, source);
    }

    #[test]
    fn phase28_object_zone_matches_the_default_guest_allocator() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let object: id = msg_class![env; NSObject new];
        let zone: NSZonePtr = msg![env; object zone];
        assert!(!zone.is_null());
        assert_eq!(zone, crate::libc::malloc::NSDefaultMallocZone(env).cast());
        let copy: id = msg_class![env; NSObject allocWithZone:zone];
        release(env, object);
        let other: NSZonePtr = msg![env; copy zone];
        assert_eq!(other, zone);
        release(env, copy);
    }

    #[test]
    fn class_objects_inherit_copy_with_zone_and_return_themselves() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let class = env
            .objc
            .get_known_class("NSMutableDictionary", &mut env.mem);

        let copied: id = msg![env; class copyWithZone:(MutVoidPtr::null())];
        assert_eq!(copied, class);
    }

    #[test]
    fn dev_243_class_versions_default_to_zero_and_remain_independent_and_signed() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let object_class = env.objc.get_known_class("NSObject", &mut env.mem);
        let dictionary_class = env
            .objc
            .get_known_class("NSDictionary", &mut env.mem);

        let object_default: i32 = msg![env; object_class version];
        let dictionary_default: i32 = msg![env; dictionary_class version];
        assert_eq!(object_default, 0);
        assert_eq!(dictionary_default, 0);

        () = msg![env; object_class setVersion:(-7i32)];
        () = msg![env; dictionary_class setVersion:42i32];
        let object_version: i32 = msg![env; object_class version];
        let dictionary_version: i32 = msg![env; dictionary_class version];
        assert_eq!(object_version, -7);
        assert_eq!(dictionary_version, 42);
        assert_eq!(crate::objc::class_getVersion(env, object_class), -7);
        assert_eq!(crate::objc::class_getVersion(env, dictionary_class), 42);

        crate::objc::class_setVersion(env, object_class, i32::MIN);
        let round_trip: i32 = msg![env; object_class version];
        assert_eq!(round_trip, i32::MIN);
        assert_eq!(crate::objc::class_getVersion(env, nil), 0);
        crate::objc::class_setVersion(env, nil, 99);
    }
}
