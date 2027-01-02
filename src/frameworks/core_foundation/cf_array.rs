/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `CFArray` and `CFMutableArray`.
//!
//! These are toll-free bridged to `NSArray` and `NSMutableArray` in Apple's
//! implementation. Here they are the same types.

use super::cf_allocator::{kCFAllocatorDefault, CFAllocatorRef};
use super::CFIndex;
use crate::dyld::{export_c_func, FunctionExports, ConstantExports, HostConstant};
use crate::abi::CallFromHost;
use crate::mem::ConstPtr;
// Same 32-bit layout and callback signatures as the dictionary value callbacks.
use crate::frameworks::foundation::ns_dictionary::CFDictionaryValueCallBacks as CFArrayCallBacks;
use crate::frameworks::foundation::{ns_array, NSUInteger};
use crate::mem::ConstVoidPtr;
use crate::objc::{id, msg, msg_class};
use crate::Environment;

#[allow(dead_code)]
pub type CFArrayRef = super::CFTypeRef;
pub type CFMutableArrayRef = super::CFTypeRef;

pub const CONSTANTS: ConstantExports = &[(
    "_kCFTypeArrayCallBacks",
    HostConstant::Custom(|env| {
        let common = super::cf_dictionary::create_default_callback_functions(&mut env.mem, &mut env.dyld);
        env.mem.alloc_and_write(CFArrayCallBacks {
            version: 0,
            retain: common.retain,
            release: common.release,
            copy_desc: common.copy_desc,
            equal: common.equal,
        }).cast_void().cast_const()
    }),
)];

fn CFArrayCreate(
    env: &mut Environment,
    allocator: CFAllocatorRef,
    values: ConstPtr<ConstVoidPtr>,
    count: CFIndex,
    callbacks: ConstPtr<CFArrayCallBacks>,
) -> CFArrayRef {
    assert!(allocator == kCFAllocatorDefault || env.mem.read(allocator).is_system_default());
    let count = u32::try_from(count).expect("negative CFArray element count");
    if count > 0 {
        let bytes = count.checked_mul(crate::mem::guest_size_of::<ConstVoidPtr>()).unwrap();
        let _ = env.mem.bytes_at(values.cast(), bytes);
    }
    let callbacks = if callbacks.is_null() {
        None
    } else {
        let table = env.mem.read(callbacks);
        assert!(table.version == 0);
        Some(table)
    };
    let mut items: Vec<id> = (0..count).map(|i| env.mem.read(values + i).cast_mut().cast()).collect();
    let mut cleanup = None;
    let mut copy = None;
    let mut equal = None;
    if let Some(table) = callbacks {
        let eq = table.equal;
        if !eq.to_ptr().is_null() {
            equal = Some(eq);
        }
        let retain = table.retain;
        if !retain.to_ptr().is_null() {
            copy = Some((allocator, retain));
            for item in &mut items {
                *item = retain.call_from_host(env, (allocator, *item));
            }
        }
        let release = table.release;
        if !release.to_ptr().is_null() {
            cleanup = Some((allocator,release));
        }
    }
    ns_array::from_cf_values(env,items,copy,cleanup,equal)
}

fn CFArrayCreateMutable(
    env: &mut Environment,
    allocator: CFAllocatorRef,
    capacity: CFIndex,
    callbacks: ConstVoidPtr,
) -> CFMutableArrayRef {
    assert!(allocator == kCFAllocatorDefault || env.mem.read(allocator).is_system_default()); // unimplemented
    assert!(
        capacity >= 0,
        "CFArrayCreateMutable capacity must not be negative"
    );
    let table = if callbacks.is_null() {
        None
    } else {
        let table = env.mem.read(callbacks.cast::<CFArrayCallBacks>());
        assert!(table.version == 0);
        Some(table)
    };

    let array: id = msg_class![env; _touchHLE_NSMutableArray_non_retaining new];
    if let Some(table) = table {
        let (copy, cleanup, equal) = (table.retain, table.release, table.equal);
        ns_array::configure_cf_array(
            env, array,
            (!copy.to_ptr().is_null()).then_some((allocator, copy)),
            (!cleanup.to_ptr().is_null()).then_some((allocator, cleanup)),
            (!equal.to_ptr().is_null()).then_some(equal),
        );
    }
    // Apple CF-550.43 CFArray.c uses growable deque storage even for
    // positive capacities. Let Vec allocate lazily as elements arrive.
    array
}

fn CFArrayGetCount(env: &mut Environment, array: CFArrayRef) -> CFIndex {
    let count: NSUInteger = msg![env; array count];
    count.try_into().unwrap()
}

fn CFArrayGetValueAtIndex(env: &mut Environment, array: CFArrayRef, idx: CFIndex) -> ConstVoidPtr {
    let idx: NSUInteger = idx.try_into().unwrap();
    let value: id = msg![env; array objectAtIndex:idx];
    value.cast().cast_const()
}

fn CFArrayGetValues(
    env: &mut Environment,
    array: CFArrayRef,
    range: super::CFRange,
    output: crate::mem::MutPtr<ConstVoidPtr>,
) {
    let start = range.location;
    let length = range.length;
    let count = CFArrayGetCount(env, array);
    assert!(
        start >= 0 && start <= count && length >= 0 && length <= count - start,
        "CFArrayGetValues range outside array"
    );
    if length == 0 {
        return;
    }
    assert!(!output.is_null());
    let bytes = (length as u32)
        .checked_mul(crate::mem::guest_size_of::<ConstVoidPtr>())
        .unwrap();
    let _ = env.mem.bytes_at(output.cast::<u8>().cast_const(), bytes);
    // These are borrowed values. Null-callback arrays may store raw pointers.
    for offset in 0..length {
        let value = CFArrayGetValueAtIndex(env, array, start + offset);
        env.mem.write(output + offset as u32, value);
    }
}

fn CFArrayAppendValue(env: &mut Environment, array: CFMutableArrayRef, value: ConstVoidPtr) {
    let value: id = value.cast().cast_mut();
    msg![env; array addObject:value]
}

fn CFArraySetValueAtIndex(
    env: &mut Environment,
    array: CFMutableArrayRef,
    idx: CFIndex,
    value: ConstVoidPtr,
) {
    let idx: NSUInteger = idx.try_into().unwrap();
    let value: id = value.cast().cast_mut();
    let count: NSUInteger = msg![env; array count];
    if idx == count {
        msg![env; array addObject:value]
    } else {
        msg![env; array replaceObjectAtIndex:idx withObject:value]
    }
}

fn CFArrayRemoveValueAtIndex(env: &mut Environment, array: CFMutableArrayRef, idx: CFIndex) {
    let idx: NSUInteger = idx.try_into().unwrap();
    msg![env; array removeObjectAtIndex:idx]
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(CFArrayCreate(_, _, _, _)),
    export_c_func!(CFArrayCreateMutable(_, _, _)),
    export_c_func!(CFArrayGetCount(_)),
    export_c_func!(CFArrayGetValues(_, _, _)),
    export_c_func!(CFArrayGetValueAtIndex(_, _)),
    export_c_func!(CFArrayAppendValue(_, _)),
    export_c_func!(CFArraySetValueAtIndex(_, _, _)),
    export_c_func!(CFArrayRemoveValueAtIndex(_, _)),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positive_capacity_permits_removal_and_reinsertion() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let array = CFArrayCreateMutable(&mut env, kCFAllocatorDefault, 2, ConstVoidPtr::null());
        let first = ConstVoidPtr::from_bits(0x10);
        let second = ConstVoidPtr::from_bits(0x20);
        let third = ConstVoidPtr::from_bits(0x30);

        CFArrayAppendValue(&mut env, array, first);
        CFArrayAppendValue(&mut env, array, second);
        assert_eq!(CFArrayGetCount(&mut env, array), 2);
        CFArrayRemoveValueAtIndex(&mut env, array, 0);
        CFArrayAppendValue(&mut env, array, third);
        assert_eq!(CFArrayGetCount(&mut env, array), 2);
        assert_eq!(CFArrayGetValueAtIndex(&mut env, array, 1), third);

        crate::objc::release(&mut env, array);
    }

    #[test]
    fn phase33_positive_capacity_allows_growth() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let array = CFArrayCreateMutable(&mut env, kCFAllocatorDefault, 10, ConstVoidPtr::null());
        for i in 1..=33 {
            CFArrayAppendValue(&mut env, array, ConstVoidPtr::from_bits(i));
        }
        assert_eq!(CFArrayGetCount(&mut env, array), 33);
        for i in 0..33 {
            assert_eq!(CFArrayGetValueAtIndex(&mut env, array, i), ConstVoidPtr::from_bits(i as u32 + 1));
        }
        crate::objc::release(&mut env, array);
    }

    #[test]
    #[should_panic(expected = "CFArrayCreateMutable capacity must not be negative")]
    fn negative_capacity_is_rejected() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let _ = CFArrayCreateMutable(&mut env, kCFAllocatorDefault, -1, ConstVoidPtr::null());
    }
}

#[test]
fn phase3_bulk_range_export() {
    assert!(crate::dyld::search_host_dylibs(|d| d.function_exports, "_CFArrayGetValues").is_some());
}

#[test]
fn phase3_bulk_range_contents() {
    use super::CFRange;
    let env = &mut Environment::new_fake_for_test_with_thread();
    let a = CFArrayCreateMutable(env, kCFAllocatorDefault, 3, ConstVoidPtr::null());
    for v in [0x10, 0x20, 0x30] {
        CFArrayAppendValue(env, a, ConstVoidPtr::from_bits(v));
    }
    let output = env.mem.calloc(12).cast::<ConstVoidPtr>();
    CFArrayGetValues(
        env,
        a,
        CFRange {
            location: 1,
            length: 2,
        },
        output,
    );
    CFArrayGetValues(
        env,
        a,
        CFRange {
            location: 3,
            length: 0,
        },
        output,
    );
    assert_eq!(env.mem.read(output).to_bits(), 0x20);
    assert_eq!(env.mem.read(output + 1).to_bits(), 0x30);
    assert!(env.mem.read(output + 2).is_null());
    crate::objc::release(env, a);
    env.mem.free(output.cast());
}

#[test]
fn phase28_cfarray_null_callbacks_copy_opaque_slots() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let first = ConstVoidPtr::from_bits(0x21);
    let values = env.mem.alloc_and_write(first);
    let a = CFArrayCreate(env, kCFAllocatorDefault, values.cast_const(), 1, ConstPtr::null());
    env.mem.free(values.cast());
    assert_eq!(CFArrayGetCount(env,a),1);
    assert_eq!(CFArrayGetValueAtIndex(env,a,0),first);
    crate::objc::release(env,a);
    let a = CFArrayCreate(env,kCFAllocatorDefault,ConstPtr::null(),0,ConstPtr::null());
    assert_eq!(CFArrayGetCount(env,a),0);
    crate::objc::release(env,a);
}

#[test]
fn phase28_mutable_cfarray_copies_table_and_balances_guest_callbacks() {
    fn with_guest_test(test: impl FnOnce(&mut Environment) + 'static) {
        use corosensei::{Coroutine, CoroutineResult};
        let mut env = Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        env.threads[0].stack = Some(stack.to_bits()..=stack.to_bits() + 0xffff);
        let mut coroutine = Coroutine::new(move |yielder, mut env: Environment| {
            env.with_yielder(yielder, move |env| test(env));
            env
        });
        for _ in 0..10_000 {
            match coroutine.resume(env) {
                CoroutineResult::Return(_) => return,
                CoroutineResult::Yield(next) => {
                    assert!(matches!(
                        next.threads[0].blocked_by,
                        crate::environment::ThreadBlock::NotBlocked
                    ));
                    env = next;
                }
            }
        }
        panic!("dispatch guest fixture exceeded its yield budget");
    }
    with_guest_test(|env| {
        use crate::objc::release;
        // Increment the input word and return the following slot on retain.
        // Increment that following slot on release. Raw words are not objects.
        let code = env.mem.alloc(36).cast::<u32>();
        for (i, word) in [
            0xe5912000u32, 0xe2822001, 0xe5812000, 0xe2810004, 0xe12fff1e,
            0xe5912000, 0xe2822001, 0xe5812000, 0xe12fff1e
        ].into_iter().enumerate() {
            env.mem.write(code + i as u32, word);
        }
        let table = env.mem.calloc(20).cast::<u32>();
        env.mem.write(table + 1, code.to_bits());
        env.mem.write(table + 2, (code + 5).to_bits());
        let array = CFArrayCreateMutable(env, kCFAllocatorDefault, 2, table.cast_const().cast());
        env.mem.free(table.cast());
        let slots = env.mem.calloc(16).cast::<u32>();
        let a = slots.cast_const().cast();
        let b = (slots + 2).cast_const().cast();
        CFArrayAppendValue(env, array, a);
        assert_eq!(CFArrayGetValueAtIndex(env, array, 0).to_bits(), (slots + 1).to_bits());
        CFArraySetValueAtIndex(env, array, 0, b);
        assert_eq!(env.mem.read(slots + 1), 1);
        CFArraySetValueAtIndex(env, array, 1, a);
        CFArrayRemoveValueAtIndex(env, array, 0);
        assert_eq!(env.mem.read(slots + 3), 1);
        release(env, array);
        assert_eq!(env.mem.read(slots), 2);
        assert_eq!(env.mem.read(slots + 1), 2);
        env.mem.free(slots.cast());
        env.mem.free(code.cast());
    });
}
