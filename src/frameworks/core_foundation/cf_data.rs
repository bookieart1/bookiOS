/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `CFData` and `CFMutableData`.
//!
//! These are toll-free bridged to `NSData` and `NSMutableData` in Apple's
//! implementation. Here they are the same types.

use super::cf_allocator::{kCFAllocatorDefault, CFAllocatorRef};
use super::{CFIndex, CFRange};
use crate::dyld::FunctionExports;
use crate::export_c_func;
use crate::frameworks::foundation::{NSRange, NSUInteger};
use crate::mem::{ConstPtr, ConstVoidPtr, MutPtr, MutVoidPtr};
use crate::objc::{id, msg, msg_class};
use crate::Environment;

pub type CFDataRef = super::CFTypeRef;

pub fn CFDataCreate(
    env: &mut Environment,
    allocator: CFAllocatorRef,
    bytes: ConstPtr<u8>,
    length: CFIndex,
) -> CFDataRef {
    assert!(allocator == kCFAllocatorDefault || env.mem.read(allocator).is_system_default()); // unimplemented
    let bytes: ConstVoidPtr = bytes.cast();
    let length: NSUInteger = length.try_into().unwrap();
    let new: id = msg_class![env; NSData alloc];
    msg![env; new initWithBytes:bytes length:length]
}

fn CFDataCreateWithBytesNoCopy(
    env: &mut Environment,
    allocator: CFAllocatorRef,
    bytes: ConstPtr<u8>,
    length: CFIndex,
    deallocator: CFAllocatorRef,
) -> CFDataRef {
    assert!(allocator == kCFAllocatorDefault || env.mem.read(allocator).is_system_default()); // unimplemented
    assert!(env.mem.read(deallocator).is_null()); // unimplemented
    let bytes: MutVoidPtr = bytes.cast().cast_mut();
    let length: NSUInteger = length.try_into().unwrap();
    let new: id = msg_class![env; NSData alloc];
    msg![env; new initWithBytesNoCopy:bytes length:length freeWhenDone:false]
}

pub fn CFDataGetLength(env: &mut Environment, data: CFDataRef) -> CFIndex {
    let len: NSUInteger = msg![env; data length];
    len.try_into().unwrap()
}

pub fn CFDataGetBytePtr(env: &mut Environment, data: CFDataRef) -> ConstPtr<u8> {
    let ptr: ConstVoidPtr = msg![env; data bytes];
    ptr.cast()
}

fn CFDataGetBytes(env: &mut Environment, data: CFDataRef, range: CFRange, buffer: MutPtr<u8>) {
    let range = NSRange {
        location: range.location.try_into().unwrap(),
        length: range.length.try_into().unwrap(),
    };
    msg![env; data getBytes:buffer range:range]
}

fn CFDataCreateMutable(env: &mut Environment, allocator: CFAllocatorRef, capacity: CFIndex) -> CFDataRef {
    if capacity < 0 || (allocator != kCFAllocatorDefault && !env.mem.read(allocator).is_system_default()) {
        return crate::objc::nil;
    }
    let data: id = msg_class![env; NSMutableData alloc];
    msg![env; data initWithCapacity:(capacity as NSUInteger)]
}

fn CFDataAppendBytes(env: &mut Environment, data: CFDataRef, bytes: ConstPtr<u8>, count: CFIndex) {
    if count > 0 {
        () = msg![env; data appendBytes:bytes length:(count as NSUInteger)];
    }
}

fn CFDataSetLength(env: &mut Environment, data: CFDataRef, length: CFIndex) {
    if let Ok(length) = NSUInteger::try_from(length) {
        () = msg![env; data setLength:length];
    }
}

fn CFDataGetMutableBytePtr(env: &mut Environment, data: CFDataRef) -> MutPtr<u8> {
    let bytes: MutVoidPtr = msg![env; data mutableBytes];
    bytes.cast()
}

#[test]
fn mutable_data_length_and_pointer_share_storage() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let data = CFDataCreateMutable(env, kCFAllocatorDefault, 71);
    assert_eq!(CFDataGetLength(env, data), 0);
    CFDataSetLength(env, data, 70);
    let ptr = CFDataGetMutableBytePtr(env, data);
    env.mem.write(ptr, 42u8);
    CFDataSetLength(env, data, 71);
    let bytes = CFDataGetBytePtr(env, data);
    assert_eq!(env.mem.read(bytes), 42);
    assert_eq!(env.mem.read(bytes + 70), 0);
    crate::objc::release(env, data);
}

// Legacy CF accepts binary data as well as XML. Share Foundation's
// decoder but transfer ownership directly, including the failure string.
fn CFPropertyListCreateFromXMLData(env: &mut Environment, allocator: CFAllocatorRef,
    data: CFDataRef, options: super::CFOptionFlags, error: MutPtr<id>) -> id {
    let supported = allocator == kCFAllocatorDefault || env.mem.read(allocator).is_system_default();
    crate::frameworks::foundation::ns_property_list_serialization::parse_owned(
        env, if supported { data } else { crate::objc::nil }, options, MutPtr::null(), error)
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(CFPropertyListCreateFromXMLData(_, _, _, _)),
    export_c_func!(CFDataCreateMutable(_, _)),
    export_c_func!(CFDataAppendBytes(_, _, _)),
    export_c_func!(CFDataSetLength(_, _)),
    export_c_func!(CFDataGetMutableBytePtr(_)),
    export_c_func!(CFDataCreate(_, _, _)),
    export_c_func!(CFDataCreateWithBytesNoCopy(_, _, _, _)),
    export_c_func!(CFDataGetLength(_)),
    export_c_func!(CFDataGetBytePtr(_)),
    export_c_func!(CFDataGetBytes(_, _, _)),
];
