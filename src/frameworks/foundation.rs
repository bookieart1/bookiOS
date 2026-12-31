/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! The Foundation framework.
//!
//! A concept that Foundation really likes is "class clusters": abstract classes
//! with private concrete implementations. Apple has their own explanation of it
//! in [Cocoa Core Competencies](https://developer.apple.com/library/archive/documentation/General/Conceptual/DevPedia-CocoaCore/ClassCluster.html).
//! Being aware of this concept will make common types like `NSArray` and
//! `NSString` easier to understand.

use crate::dyld::{export_c_func, FunctionExports};
use crate::objc::{id, nil, Class, NSZonePtr, TrivialHostObject};
use crate::Environment;

pub mod _nib_archive_decoder;
pub mod ns_array;
pub mod ns_assertion_handler;
pub mod ns_autorelease_pool;
pub mod ns_bundle;
pub mod ns_cache;
pub mod ns_calendar;
pub mod ns_character_set;
pub mod ns_coder;
pub mod ns_data;
pub mod ns_date;
pub mod ns_date_formatter;
pub mod ns_dictionary;
pub mod ns_enumerator;
pub mod ns_error;
pub mod ns_exception;
pub mod ns_file_handle;
pub mod ns_file_manager;
pub mod ns_garbage_collector;
pub mod ns_http_cookie_storage;
pub mod ns_index_path;
pub mod ns_index_set;
pub mod ns_invocation;
pub mod ns_key_value_observing;
pub mod ns_keyed_archiver;
pub mod ns_keyed_unarchiver;
pub mod ns_locale;
pub mod ns_lock;
pub mod ns_log;
pub mod ns_method_signature;
pub mod ns_notification;
pub mod ns_notification_center;
pub mod ns_null;
pub mod ns_number_formatter;
pub mod ns_objc_runtime;
pub mod ns_object;
pub mod ns_operation;
pub mod ns_port;
pub mod ns_predicate;
pub mod ns_process_info;
pub mod ns_property_list_serialization;
pub mod ns_run_loop;
pub mod ns_scanner;
pub mod ns_set;
pub mod ns_sort_descriptor;
pub mod ns_stream;
pub mod ns_string;
pub mod ns_thread;
pub mod ns_time_zone;
pub mod ns_timer;
pub mod ns_ubiquitous_key_value_store;
pub mod ns_url;
pub mod ns_url_cache;
pub mod ns_url_connection;
pub mod ns_url_request;
pub mod ns_user_defaults;
pub mod ns_value;
pub mod ns_xml_parser;

fn NSAllocateObject(
    env: &mut Environment,
    class: Class,
    extra_bytes: NSUInteger,
    _zone: NSZonePtr,
) -> id {
    if class == nil {
        return nil;
    }
    env.objc.alloc_object_with_extra_bytes(
        class,
        extra_bytes,
        Box::new(TrivialHostObject),
        &mut env.mem,
    )
}

pub const DYLIB: crate::dyld::HostDylib = crate::dyld::HostDylib {
    path: "/System/Library/Frameworks/Foundation.framework/Foundation",
    aliases: &[],
    class_exports: &[
        _nib_archive_decoder::CLASSES,
        ns_array::CLASSES,
        ns_assertion_handler::CLASSES,
        ns_autorelease_pool::CLASSES,
        ns_bundle::CLASSES,
        ns_cache::CLASSES,
        ns_calendar::CLASSES,
        ns_character_set::CLASSES,
        ns_coder::CLASSES,
        ns_data::CLASSES,
        ns_date::CLASSES,
        ns_date_formatter::CLASSES,
        ns_dictionary::CLASSES,
        ns_enumerator::CLASSES,
        ns_error::CLASSES,
        ns_exception::CLASSES,
        ns_file_handle::CLASSES,
        ns_file_manager::CLASSES,
        ns_garbage_collector::CLASSES,
        ns_http_cookie_storage::CLASSES,
        ns_index_path::CLASSES,
        ns_index_set::CLASSES,
        ns_invocation::CLASSES,
        #[cfg(test)]
        ns_invocation::FORWARD_TEST_CLASSES,
        ns_keyed_archiver::CLASSES,
        ns_keyed_unarchiver::CLASSES,
        ns_locale::CLASSES,
        ns_lock::CLASSES,
        ns_notification::CLASSES,
        ns_notification_center::CLASSES,
        ns_null::CLASSES,
        ns_number_formatter::CLASSES,
        ns_method_signature::CLASSES,
        ns_object::CLASSES,
        ns_operation::CLASSES,
        ns_port::CLASSES,
        ns_process_info::CLASSES,
        ns_predicate::CLASSES,
        ns_property_list_serialization::CLASSES,
        ns_run_loop::CLASSES,
        ns_scanner::CLASSES,
        ns_set::CLASSES,
        ns_sort_descriptor::CLASSES,
        ns_stream::CLASSES,
        ns_string::CLASSES,
        ns_thread::CLASSES,
        ns_timer::CLASSES,
        ns_time_zone::CLASSES,
        ns_url::CLASSES,
        ns_url_cache::CLASSES,
        ns_url_connection::CLASSES,
        ns_url_request::CLASSES,
        ns_ubiquitous_key_value_store::CLASSES,
        ns_user_defaults::CLASSES,
        ns_value::CLASSES,
        ns_xml_parser::CLASSES,
    ],
    constant_exports: &[
        ns_error::CONSTANTS,
        ns_stream::CONSTANTS,
        ns_calendar::CONSTANTS,
        ns_exception::CONSTANTS,
        ns_file_manager::CONSTANTS,
        ns_http_cookie_storage::CONSTANTS,
        ns_key_value_observing::CONSTANTS,
        ns_keyed_unarchiver::CONSTANTS,
        ns_locale::CONSTANTS,
        ns_run_loop::CONSTANTS,
        ns_url_connection::CONSTANTS,
        ns_ubiquitous_key_value_store::CONSTANTS,
        ns_user_defaults::CONSTANTS,
    ],
    function_exports: &[
        FUNCTIONS,
        ns_exception::FUNCTIONS,
        ns_file_manager::FUNCTIONS,
        ns_log::FUNCTIONS,
        ns_method_signature::FUNCTIONS,
        ns_objc_runtime::FUNCTIONS,
    ],
};

#[derive(Default)]
pub struct State {
    predefined_sets: std::collections::HashMap<i32, crate::objc::id>,
    ns_assertion_handler: ns_assertion_handler::State,
    ns_bundle: ns_bundle::State,
    ns_calendar: ns_calendar::State,
    ns_date: ns_date::State,
    ns_exception: ns_exception::State,
    ns_file_manager: ns_file_manager::State,
    decoding_files: std::collections::HashSet<(usize, String)>,
    ns_http_cookie_storage: ns_http_cookie_storage::State,
    ns_key_value_observing: ns_key_value_observing::State,
    ns_locale: ns_locale::State,
    ns_notification_center: ns_notification_center::State,
    ns_null: ns_null::State,
    ns_operation: ns_operation::State,
    ns_process_info: ns_process_info::State,
    ns_string: ns_string::State,
    ns_thread: ns_thread::State,
    ns_time_zone: ns_time_zone::State,
    ns_url_cache: ns_url_cache::State,
    ns_ubiquitous_key_value_store: ns_ubiquitous_key_value_store::State,
    ns_user_defaults: ns_user_defaults::State,
    ns_value: ns_value::State,
}

#[derive(Default)]
pub struct ThreadLocalState {
    finalizer_depth: usize,
    pending_finalizers: Vec<crate::objc::id>,
    ns_autorelease_pool: ns_autorelease_pool::ThreadLocalState,
    ns_run_loop: ns_run_loop::ThreadLocalState,
}

pub type NSInteger = i32;
pub type NSUInteger = u32;

// this should be equal to NSIntegerMax
pub const NSNotFound: i32 = 0x7fffffff;

#[derive(Debug, Clone, Copy)]
#[repr(C, packed)]
pub struct NSRange {
    pub location: NSUInteger,
    pub length: NSUInteger,
}
unsafe impl crate::mem::SafeRead for NSRange {}
crate::abi::impl_GuestRet_for_large_struct!(NSRange);
impl crate::abi::GuestArg for NSRange {
    const REG_COUNT: usize = 2;

    fn from_regs(regs: &[u32]) -> Self {
        NSRange {
            location: crate::abi::GuestArg::from_regs(&regs[0..1]),
            length: crate::abi::GuestArg::from_regs(&regs[1..2]),
        }
    }
    fn to_regs(self, regs: &mut [u32]) {
        self.location.to_regs(&mut regs[0..1]);
        self.length.to_regs(&mut regs[1..2]);
    }
}

fn NSStringFromRange(env: &mut Environment, range: NSRange) -> id {
    let loc = range.location;
    let len = range.length;
    let string = format!("{{{loc}, {len}}}");
    ns_string::from_rust_string(env, string)
}

fn NSRangeFromString(env: &mut Environment, string: id) -> NSRange {
    if string.is_null() {
        return NSRange {
            location: 0,
            length: 0,
        };
    }

    let text = ns_string::to_rust_string(env, string);
    let text = text.trim();
    let text = text
        .strip_prefix('{')
        .and_then(|value| value.strip_suffix('}'))
        .unwrap_or(text);
    let mut fields = text.split(',').map(str::trim);
    let parsed = fields
        .next()
        .and_then(|location| location.parse::<NSUInteger>().ok())
        .zip(
            fields
                .next()
                .and_then(|length| length.parse::<NSUInteger>().ok()),
        )
        .filter(|_| fields.next().is_none());
    parsed.map_or(
        NSRange {
            location: 0,
            length: 0,
        },
        |(location, length)| NSRange { location, length },
    )
}

pub type NSComparisonResult = NSInteger;
pub const NSOrderedAscending: NSComparisonResult = -1;
pub const NSOrderedSame: NSComparisonResult = 0;
pub const NSOrderedDescending: NSComparisonResult = 1;

/// Number of seconds.
pub type NSTimeInterval = f64;

/// UTF-16 code unit.
#[allow(non_camel_case_types)]
pub type unichar = u16;

/// Utility to help with implementing the `hash` method, which various classes
/// in Foundation have to do.
fn hash_helper<T: std::hash::Hash>(hashable: &T) -> NSUInteger {
    use std::hash::Hasher;

    // Rust documentation says DefaultHasher::new() should always return the
    // same instance, so this should give consistent hashes.
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    hashable.hash(&mut hasher);
    let hash_u64: u64 = hasher.finish();
    (hash_u64 as u32) ^ ((hash_u64 >> 32) as u32)
}

const FUNCTIONS: FunctionExports = &[
    export_c_func!(NSAllocateObject(_, _, _)),
    export_c_func!(NSStringFromRange(_)),
    export_c_func!(NSRangeFromString(_)),
];

#[cfg(test)]
mod range_tests {
    use super::*;
    use crate::mem::Ptr;
    use crate::msg;
    use crate::objc::release;

    #[test]
    fn range_string_round_trip_and_malformed_input() {
        let mut env = Environment::new_fake_for_test();
        let string = ns_string::from_rust_string(&mut env, "{12, 34}".to_owned());
        let parsed = NSRangeFromString(&mut env, string);
        assert_eq!((parsed.location, parsed.length), (12, 34));

        let malformed = ns_string::from_rust_string(&mut env, "not a range".to_owned());
        let parsed = NSRangeFromString(&mut env, malformed);
        assert_eq!((parsed.location, parsed.length), (0, 0));
    }

    #[test]
    fn dev_245_nsallocateobject_allocates_requested_class_and_handles_null() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let class = env.objc.get_known_class("NSObject", &mut env.mem);
        let object = NSAllocateObject(env, class, 32, Ptr::null());
        assert_ne!(object, nil);
        let actual_class: Class = msg![env; object class];
        assert_eq!(actual_class, class);
        release(env, object);
        assert_eq!(NSAllocateObject(env, nil, 0, Ptr::null()), nil);
    }
}
