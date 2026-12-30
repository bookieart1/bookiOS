/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `CFNumber`.
//!
//! This is toll-free bridged to `NSNumber` in Apple's implementation.
//! Here it is the same type.

use super::cf_allocator::{kCFAllocatorDefault, CFAllocatorRef};
use super::cf_type::{CFTypeID, CF_BOOLEAN_TYPE_ID, CF_NUMBER_TYPE_ID};
use super::{CFComparisonResult, CFIndex, CFTypeRef};
use crate::dyld::{export_c_func, ConstantExports, FunctionExports, HostConstant};
use crate::frameworks::foundation::ns_value::{cf_number_type, is_conversion_lossless};
use crate::mem::{ConstVoidPtr, MutVoidPtr};
use crate::objc::{id, msg, msg_class};
use crate::Environment;

pub type CFNumberType = CFIndex;
pub const kCFNumberSInt8Type: CFNumberType = 1;
pub const kCFNumberSInt16Type: CFNumberType = 2;
pub const kCFNumberSInt32Type: CFNumberType = 3;
pub const kCFNumberSInt64Type: CFNumberType = 4;
pub const kCFNumberFloat32Type: CFNumberType = 5;
pub const kCFNumberFloat64Type: CFNumberType = 6;
pub const kCFNumberCharType: CFNumberType = 7;
pub const kCFNumberShortType: CFNumberType = 8;
pub const kCFNumberIntType: CFNumberType = 9;
pub const kCFNumberLongType: CFNumberType = 10;
pub const kCFNumberLongLongType: CFNumberType = 11;
pub const kCFNumberFloatType: CFNumberType = 12;
pub const kCFNumberDoubleType: CFNumberType = 13;
pub const kCFNumberCFIndexType: CFNumberType = 14;
pub const kCFNumberNSIntegerType: CFNumberType = 15;
pub const kCFNumberCGFloatType: CFNumberType = 16;

type CFNumberRef = CFTypeRef;
// Note: on iOS SDK side this type is defined as a pointer to an opaque struct
type CFBooleanRef = CFNumberRef;

fn CFNumberCreate(
    env: &mut Environment,
    allocator: CFAllocatorRef,
    type_: CFNumberType,
    value_ptr: ConstVoidPtr,
) -> CFNumberRef {
    // TODO: unique some common numbers to improve performance
    assert!(allocator == kCFAllocatorDefault || env.mem.read(allocator).is_system_default()); // unimplemented
    log_dbg!("CFNumberCreate type {}", type_);
    let num = msg_class![env; NSNumber alloc];
    match type_ {
        kCFNumberSInt32Type | kCFNumberIntType => {
            let val: i32 = env.mem.read(value_ptr.cast());
            msg![env; num initWithInt:val]
        }
        kCFNumberSInt8Type | kCFNumberCharType => {
            let val: i8 = env.mem.read(value_ptr.cast());
            msg![env; num initWithChar:val]
        }
        kCFNumberSInt16Type | kCFNumberShortType => {
            let val: i16 = env.mem.read(value_ptr.cast());
            msg![env; num initWithShort:val]
        }
        kCFNumberFloat32Type | kCFNumberFloatType => {
            let val: f32 = env.mem.read(value_ptr.cast());
            msg![env; num initWithFloat:val]
        }
        kCFNumberFloat64Type | kCFNumberDoubleType => {
            let val: f64 = env.mem.read(value_ptr.cast());
            msg![env; num initWithDouble:val]
        }
        kCFNumberSInt64Type | kCFNumberLongLongType => {
            let val: i64 = env.mem.read(value_ptr.cast());
            msg![env; num initWithLongLong:val]
        }
        kCFNumberLongType | kCFNumberCFIndexType | kCFNumberNSIntegerType => {
            // The guest ABI is 32-bit, so long, CFIndex and NSInteger are i32.
            let val: i32 = env.mem.read(value_ptr.cast());
            msg![env; num initWithLong:val]
        }
        kCFNumberCGFloatType => {
            // CGFloat is float on the 32-bit guest ABI.
            let val: f32 = env.mem.read(value_ptr.cast());
            msg![env; num initWithFloat:val]
        }
        _ => unimplemented!("type {}", type_),
    }
}

fn CFNumberGetValue(
    env: &mut Environment,
    num: CFNumberRef,
    type_: CFNumberType,
    value_ptr: MutVoidPtr,
) -> bool {
    match type_ {
        kCFNumberSInt32Type | kCFNumberIntType => {
            let val: i32 = msg![env; num intValue];
            env.mem.write(value_ptr.cast(), val);
            is_conversion_lossless(env, num, type_)
        }
        kCFNumberSInt8Type | kCFNumberCharType => {
            let val: i8 = msg![env; num charValue];
            env.mem.write(value_ptr.cast(), val);
            is_conversion_lossless(env, num, type_)
        }
        kCFNumberSInt16Type | kCFNumberShortType => {
            let val: i16 = msg![env; num shortValue];
            env.mem.write(value_ptr.cast(), val);
            is_conversion_lossless(env, num, type_)
        }
        kCFNumberFloat32Type | kCFNumberFloatType => {
            let val: f32 = msg![env; num floatValue];
            env.mem.write(value_ptr.cast(), val);
            is_conversion_lossless(env, num, type_)
        }
        kCFNumberSInt64Type | kCFNumberLongLongType => {
            let val: i64 = msg![env; num longLongValue];
            env.mem.write(value_ptr.cast(), val);
            is_conversion_lossless(env, num, type_)
        }
        kCFNumberFloat64Type | kCFNumberDoubleType => {
            let val: f64 = msg![env; num doubleValue];
            env.mem.write(value_ptr.cast(), val);
            is_conversion_lossless(env, num, type_)
        }
        kCFNumberLongType | kCFNumberCFIndexType | kCFNumberNSIntegerType => {
            let val: i32 = msg![env; num longValue];
            env.mem.write(value_ptr.cast(), val);
            is_conversion_lossless(env, num, type_)
        }
        kCFNumberCGFloatType => {
            let val: f32 = msg![env; num floatValue];
            env.mem.write(value_ptr.cast(), val);
            is_conversion_lossless(env, num, type_)
        }
        _ => unimplemented!("type {}", type_),
    }
}

fn CFNumberGetType(env: &mut Environment, num: CFNumberRef) -> CFNumberType {
    cf_number_type(env, num)
}

fn CFBooleanGetTypeID(_env: &mut Environment) -> CFTypeID {
    CF_BOOLEAN_TYPE_ID
}

fn CFNumberGetTypeID(_env: &mut Environment) -> CFTypeID {
    CF_NUMBER_TYPE_ID
}

fn CFNumberCompare(
    env: &mut Environment,
    num1: CFNumberRef,
    num2: CFNumberRef,
    context: MutVoidPtr,
) -> CFComparisonResult {
    assert!(context.is_null()); // always NULL according to the docs
    msg![env; num1 compare:num2]
}

fn CFBooleanGetValue(env: &mut Environment, boolean: CFBooleanRef) -> bool {
    msg![env; boolean boolValue]
}

fn nonfinite_ref(env: &mut Environment, value: f64) -> ConstVoidPtr {
    let number = crate::frameworks::foundation::ns_value::nonfinite_number(env, value);
    env.mem.alloc_and_write(number).cast_void().cast_const()
}

#[test]
fn phase28_cf_number_constants_match_boxed_special_values() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let mut numbers = Vec::new();
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let addr = nonfinite_ref(env, value);
        let expected: id = env.mem.read(addr.cast());
        let n: id = msg_class![env; NSNumber alloc];
        let boxed: id = msg![env; n initWithDouble:value];
        assert_eq!(expected, boxed);
        assert!(!numbers.contains(&boxed));
        numbers.push(boxed);
        crate::objc::release(env, boxed);
        let actual: f64 = msg![env; expected doubleValue];
        assert!(actual == value || (actual.is_nan() && value.is_nan()));
    }
}

pub const CONSTANTS: ConstantExports = &[
    ("_kCFNumberPositiveInfinity", HostConstant::Custom(|env| nonfinite_ref(env, f64::INFINITY))),
    ("_kCFNumberNegativeInfinity", HostConstant::Custom(|env| nonfinite_ref(env, f64::NEG_INFINITY))),
    ("_kCFNumberNaN", HostConstant::Custom(|env| nonfinite_ref(env, f64::NAN))),
    (
        "_kCFBooleanFalse",
        HostConstant::Custom(|env| {
            let num = msg_class![env; NSNumber alloc];
            let num: id = msg![env; num initWithBool:false];
            // Apparently, it's a pointer to pointer
            env.mem.alloc_and_write(num).cast_void().cast_const()
        }),
    ),
    (
        "_kCFBooleanTrue",
        HostConstant::Custom(|env| {
            let num = msg_class![env; NSNumber alloc];
            let num: id = msg![env; num initWithBool:true];
            // Apparently, it's a pointer to pointer
            env.mem.alloc_and_write(num).cast_void().cast_const()
        }),
    ),
];

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(CFNumberCreate(_, _, _)),
    export_c_func!(CFNumberGetTypeID()),
    export_c_func!(CFBooleanGetTypeID()),
    export_c_func!(CFNumberGetType(_)),
    export_c_func!(CFNumberGetValue(_, _, _)),
    export_c_func!(CFNumberCompare(_, _, _)),
    export_c_func!(CFBooleanGetValue(_)),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn development_cf_boolean_identity_is_distinct_from_numeric_zero_and_one() {
        use super::super::cf_type::CFGetTypeID;
        let env = &mut Environment::new_fake_for_test_with_thread();
        let boolean = CFBooleanGetTypeID(env);
        let number = CFNumberGetTypeID(env);
        assert_ne!(boolean, number);
        for value in [false, true] {
            let flag: id = msg_class![env; NSNumber numberWithBool:value];
            let integer: id = msg_class![env; NSNumber numberWithInt:(i32::from(value))];
            let byte: id = msg_class![env; NSNumber numberWithChar:(i8::from(value))];
            assert_eq!(CFGetTypeID(env, flag), boolean);
            assert_eq!(CFBooleanGetValue(env, flag), value);
            assert_eq!(CFGetTypeID(env, integer), number);
            assert_eq!(CFGetTypeID(env, byte), number);
        }
    }

    #[test]
    fn get_type_reports_canonical_storage_categories() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;

        let integer: id = msg_class![env; NSNumber numberWithInt:123i32];
        let max_unsigned = u32::MAX;
        let unsigned: id = msg_class![env; NSNumber numberWithUnsignedInt:max_unsigned];
        let float: id = msg_class![env; NSNumber numberWithFloat:1.25f32];
        let double: id = msg_class![env; NSNumber numberWithDouble:1.25f64];

        assert_eq!(CFNumberGetType(env, integer), kCFNumberSInt32Type);
        assert_eq!(CFNumberGetType(env, unsigned), kCFNumberSInt64Type);
        assert_eq!(CFNumberGetType(env, float), kCFNumberFloat32Type);
        assert_eq!(CFNumberGetType(env, double), kCFNumberFloat64Type);
    }

    #[test]
    fn get_value_supports_64_bit_and_guest_sized_number_types() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;

        let large: id = msg_class![env; NSNumber numberWithLongLong:(-4_294_967_297i64)];
        let large_out = env.mem.alloc_and_write(0i64);
        assert!(CFNumberGetValue(
            env,
            large,
            kCFNumberLongLongType,
            large_out.cast()
        ));
        assert_eq!(env.mem.read(large_out), -4_294_967_297i64);

        let guest_long: id = msg_class![env; NSNumber numberWithLong:(-123_456i32)];
        let long_out = env.mem.alloc_and_write(0i32);
        assert!(CFNumberGetValue(
            env,
            guest_long,
            kCFNumberLongType,
            long_out.cast()
        ));
        assert_eq!(env.mem.read(long_out), -123_456i32);
    }
}
