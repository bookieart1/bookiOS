/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `NSKeyedUnarchiver` and deserialization of its object graph format.
//!
//! Resources:
//! - You can get a good intuitive grasp of how the format works just by staring
//!   at a pretty-print of a simple nib file from something that can parse
//!   plists, e.g. `plutil -p` or `println!("{:#?}", plist::Value::...);`.
//! - Apple's [Archives and Serializations Programming Guide](https://developer.apple.com/library/archive/documentation/Cocoa/Conceptual/Archiving/Articles/archives.html)

use super::ns_string::{from_rust_string, get_static_str, to_rust_string, NSUTF8StringEncoding};
use crate::dyld::{ConstantExports, HostConstant};
use crate::frameworks::core_graphics::{CGPoint, CGRect, CGSize};
use crate::frameworks::foundation::{NSInteger, NSUInteger};
use crate::frameworks::uikit::ui_geometry::{
    UIEdgeInsets, UIEdgeInsetsFromString,
    CGPointFromString, CGRectFromString, CGSizeFromString,
};
use crate::mem::{ConstPtr, ConstVoidPtr, GuestUSize, MutPtr, MutVoidPtr};
use crate::objc::{
    autorelease, id, msg, msg_class, nil, objc_classes, release, retain, ClassExports, HostObject,
    NSZonePtr,
};
use crate::Environment;
use plist::{Dictionary, Uid, Value};
use std::io::Cursor;

pub const NSKeyedArchiveRootObjectKey: &str = "root";

pub const CONSTANTS: ConstantExports = &[(
    "_NSKeyedArchiveRootObjectKey",
    HostConstant::NSString(NSKeyedArchiveRootObjectKey),
)];

struct NSKeyedUnarchiverHostObject {
    plist: Dictionary,
    current_key: Option<Uid>,
    /// linear map of Uid => id
    already_unarchived: Vec<Option<id>>,
    /// Something responding to NSKeyedUnarchiverDelegate
    delegate: id,
    /// Stores the buffers decoded by `decodeBytesForKey:returnedLength:`
    /// Instead of reusing the same buffer, we allocate different ones that get
    /// freed on dealloc. A similar behavior has been observed in real iOS.
    temporary_buffers: Vec<MutVoidPtr>,
    /// Whether finishDecoding has completed. Finalization is idempotent so an
    /// application's defensive second call cannot duplicate delegate events.
    finished: bool,
}
impl HostObject for NSKeyedUnarchiverHostObject {}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation NSKeyedUnarchiver: NSCoder

+ (id)allocWithZone:(NSZonePtr)_zone { // struct _NSZone*
    let unarchiver = Box::new(NSKeyedUnarchiverHostObject {
        plist: Dictionary::new(),
        current_key: None,
        already_unarchived: Vec::new(),
        delegate: nil,
        temporary_buffers: Vec::new(),
        finished: false,
    });
    env.objc.alloc_object(this, unarchiver, &mut env.mem)
}

+ (id)unarchiveObjectWithFile:(id)path { // NSString *
    if path == nil { return nil; }
    // Use the same lexical resolution as the guest filesystem. A recursive
    // initWithCoder: can reopen a relative save via an absolute spelling.
    let file = to_rust_string(env, path);
    let key = (env.current_thread, archive_path(&file, env.fs.working_directory()));
    if !env.framework_state.foundation.decoding_files.insert(key.clone()) {
        log_once!("Prevented recursive keyed file decode on the same guest thread");
        return nil;
    }
    let data: id = msg_class![env; NSData dataWithContentsOfFile:path];
    if data == nil {
        env.framework_state.foundation.decoding_files.remove(&key);
        return nil;
    }
    if env.options.display_trace { log_once!("Begin decoding existing keyed file"); }
    let value: id = msg![env; this unarchiveObjectWithData:data];
    env.framework_state.foundation.decoding_files.remove(&key);
    if env.options.display_trace { log_once!("Finished decoding existing keyed file"); }
    value
}

+ (id)unarchiveObjectWithData:(id)data { // NSData *
    let new: id = msg![env; this alloc];
    let new: id = msg![env; new initForReadingWithData:data];
    let root_key = get_static_str(env, NSKeyedArchiveRootObjectKey);
    let result: id = msg![env; new decodeObjectForKey:root_key];
    // decodeObjectForKey: already balances the caller's reference.
    // Release the owner of the UID cache, not the returned object again.
    () = msg![env; new finishDecoding];
    release(env, new);
    result
}

// TODO: other init methods.

- (bool)allowsKeyedCoding {
    true
}

- (id)initForReadingWithData:(id)data { // NSData *
    if data == nil {
        return nil;
    }

    let length: NSUInteger = msg![env; data length];
    let bytes: ConstVoidPtr = msg![env; data bytes];
    let slice = env.mem.bytes_at(bytes.cast(), length);

    let host_obj = env.objc.borrow_mut::<NSKeyedUnarchiverHostObject>(this);
    assert!(host_obj.already_unarchived.is_empty());
    assert!(host_obj.current_key.is_none());
    assert!(host_obj.plist.is_empty());

    let plist = Value::from_reader(Cursor::new(slice)).unwrap();
    let plist = plist.into_dictionary().unwrap();
    assert!(plist["$version"].as_unsigned_integer() == Some(100000));
    assert!(plist["$archiver"].as_string() == Some("NSKeyedArchiver"));

    let key_count = plist["$objects"].as_array().unwrap().len();

    host_obj.already_unarchived = vec![None; key_count];
    host_obj.plist = plist;
    host_obj.finished = false;

    this
}

- (())dealloc {
    let host_obj = borrow_host_obj(env, this);
    let already_unarchived = std::mem::take(&mut host_obj.already_unarchived);
    let temporary_buffers = std::mem::take(&mut host_obj.temporary_buffers);

    for &object in already_unarchived.iter().flatten() {
        release(env, object);
    }

    for &buffer in temporary_buffers.iter() {
        env.mem.free(buffer);
    }

    env.objc.dealloc_object(this, &mut env.mem)
}

// TODO: implement calls to delegate methods
// weak/non-retaining
- (())setDelegate:(id)delegate { // id<NSKeyedUnarchiverDelegate>
    let host_object = env.objc.borrow_mut::<NSKeyedUnarchiverHostObject>(this);
    host_object.delegate = delegate;
}
- (id)delegate {
    env.objc.borrow::<NSKeyedUnarchiverHostObject>(this).delegate
}

- (())finishDecoding {
    let (delegate, already_finished) = {
        let host = env.objc.borrow::<NSKeyedUnarchiverHostObject>(this);
        (host.delegate, host.finished)
    };
    if already_finished {
        return;
    }
    // Mark first so a delegate that reenters finishDecoding cannot cause a
    // second notification pair.
    env.objc.borrow_mut::<NSKeyedUnarchiverHostObject>(this).finished = true;
    if delegate == nil {
        return;
    }
    let will_finish = env.objc.register_host_selector(
        "unarchiverWillFinish:".to_owned(),
        &mut env.mem,
    );
    let did_finish = env.objc.register_host_selector(
        "unarchiverDidFinish:".to_owned(),
        &mut env.mem,
    );
    let responds: bool = msg![env; delegate respondsToSelector:will_finish];
    if responds {
        () = msg![env; delegate unarchiverWillFinish:this];
    }
    let responds: bool = msg![env; delegate respondsToSelector:did_finish];
    if responds {
        () = msg![env; delegate unarchiverDidFinish:this];
    }
}

// These methods drive most of the decoding. They get called in two cases:
// - By the code that initiates the unarchival, e.g. UINib, to retrieve
//   top-level objects.
// - By the object currently being unarchived, i.e. something that had
//   `initWithCoder:` called on it, to retrieve objects from its scope.
// They are all from the NSCoder abstract class and they return default values
// if the key is unknown.

- (bool)decodeBoolForKey:(id)key { // NSString *
    get_value_to_decode_for_key(env, this, key)
        .is_some_and(|value| value.as_boolean().unwrap())
}

- (f64)decodeDoubleForKey:(id)key { // NSString *
    get_value_to_decode_for_key(env, this, key).map_or(
        0.0,
        |value| value.as_real().unwrap()
    )
}

- (f32)decodeFloatForKey:(id)key { // NSString *
    // TODO: Check bounds, raise NSRangeException if it doesn't fit
    get_value_to_decode_for_key(env, this, key).map_or(
        0.0,
        |value| value.as_real().unwrap()
    ) as f32
}

- (NSInteger)decodeIntegerForKey:(id)key { // NSString *
    // TODO: Check bounds, raise NSRangeException if it doesn't fit
    get_value_to_decode_for_key(env, this, key).map_or(
        0,
        |value| value.as_signed_integer().unwrap()
    ).try_into().unwrap()
}

- (i32)decodeIntForKey:(id)key { // NSString *
    // TODO: Check bounds, raise NSRangeException if it doesn't fit
    get_value_to_decode_for_key(env, this, key).map_or(
        0,
        |value| value.as_signed_integer().unwrap()
    ).try_into().unwrap()
}

- (i32)decodeInt32ForKey:(id)key { // NSString *
    // TODO: Check bounds, raise NSRangeException if it doesn't fit
    get_value_to_decode_for_key(env, this, key).map_or(
        0,
        |value| value.as_signed_integer().unwrap()
    ).try_into().unwrap()
}

- (i64)decodeInt64ForKey:(id)key { // NSString *
    get_value_to_decode_for_key(env, this, key).map_or(
        0,
        |value| value.as_signed_integer().unwrap()
    )
}

- (id)decodeObjectForKey:(id)key { // NSString*
    let diagnostic_key = to_rust_string(env, key).to_string();
    let Some(next_uid) = get_value_to_decode_for_key(env, this, key) else {
        env.diagnostic_selector_event("unarchive-missing", this, nil, &diagnostic_key, nil, None);
        return nil;
    };
    let next_uid = next_uid.as_uid().copied().unwrap();
    let object = unarchive_key(env, this, next_uid);

    // on behalf of the caller
    retain(env, object);
    let object = autorelease(env, object);
    env.diagnostic_selector_event("unarchive-result", this, object, &diagnostic_key, object, None);
    object
}

- (ConstPtr<u8>)decodeBytesForKey:(id)key returnedLength:(MutPtr<NSUInteger>)length {
    assert!(key != nil);
    let Some(data) = get_value_to_decode_for_key(env, this, key)
        .and_then(|value| value.as_data())
        .map(|data| data.to_vec()) else {
            env.mem.write(length, 0);
            return ConstPtr::null();
    };
    let len: GuestUSize = data.len().try_into().unwrap();
    let guest_bytes: MutVoidPtr = env.mem.alloc(len);
    env.objc.borrow_mut::<NSKeyedUnarchiverHostObject>(this)
        .temporary_buffers
        .push(guest_bytes);
    env.mem
        .bytes_at_mut(guest_bytes.cast(), len)
        .copy_from_slice(data.as_slice());
    env.mem.write(length, len);
    guest_bytes.cast().cast_const()
}

- (bool)containsValueForKey:(id)key { // NSString*
    assert!(key != nil);
    get_value_to_decode_for_key(env, this, key).is_some()
}

// TODO: add more decode methods

// These come from a category in UIKit's UIGeometry.h
- (CGPoint)decodeCGPointForKey:(id)key { // NSString*
    let string: id = msg![env; this decodeObjectForKey:key];
    CGPointFromString(env, string)
}
- (CGSize)decodeCGSizeForKey:(id)key { // NSString*
    let string: id = msg![env; this decodeObjectForKey:key];
    CGSizeFromString(env, string)
}
- (UIEdgeInsets)decodeUIEdgeInsetsForKey:(id)key {
    let string: id = msg![env; this decodeObjectForKey:key];
    UIEdgeInsetsFromString(env, string)
}
- (CGRect)decodeCGRectForKey:(id)key { // NSString*
    let string: id = msg![env; this decodeObjectForKey:key];
    CGRectFromString(env, string)
}

@end

};

fn archive_path(file: &str, cwd: &crate::fs::GuestPath) -> String {
    use crate::fs::{resolve_path, GuestPath};
    let base = if cwd.as_str().is_empty() { GuestPath::new("/") } else { cwd };
    resolve_path(GuestPath::new(file), Some(base)).join("/")
}

#[test]
fn phase33_recursive_save_paths_match_filesystem() {
    let cwd = crate::fs::GuestPath::new("/app/Documents");
    let key = archive_path("save", cwd);
    for path in ["./save", "/app//Documents/save", "../Documents/save", "level/../save"] {
        assert_eq!(key, archive_path(path, cwd));
    }
    assert_ne!(key, archive_path("other/save", cwd));
    assert_ne!(key, archive_path("Save", cwd));
}

fn borrow_host_obj(env: &mut Environment, unarchiver: id) -> &mut NSKeyedUnarchiverHostObject {
    env.objc.borrow_mut(unarchiver)
}

fn get_value_to_decode_for_key(env: &mut Environment, unarchiver: id, key: id) -> Option<&Value> {
    let key = to_rust_string(env, key); // TODO: avoid copying string
    let host_obj = borrow_host_obj(env, unarchiver);
    let scope = match host_obj.current_key {
        Some(current_uid) => {
            &host_obj.plist["$objects"].as_array().unwrap()[current_uid.get() as usize]
        }
        None => &host_obj.plist["$top"],
    }
    .as_dictionary()
    .unwrap();
    scope.get(&key)
}

/// The core of the implementation: unarchive something by its uid.
///
/// This is recursive in practice: the `initWithCoder:` messages sent by this
/// function will be received by objects which will then send
/// `decodeXXXWithKey:` messages back to the unarchiver, which will then call
/// this function (and so on).
///
/// The object returned is retained only by the archiver. Remember to retain and
/// possibly autorelease it as appropriate.
fn unarchive_key(env: &mut Environment, unarchiver: id, key: Uid) -> id {
    // UID 0 is the keyed-archive null sentinel. Its `$objects` entry is the
    // marker string "$null", not an NSString value to expose to the app.
    if key.get() == 0 {
        return nil;
    }

    let host_obj = borrow_host_obj(env, unarchiver);
    if let Some(existing) = host_obj.already_unarchived[key.get() as usize] {
        return existing;
    }

    let objects = host_obj.plist["$objects"].as_array().unwrap();

    let item = &objects[key.get() as usize];
    let new_object = match item {
        // The most general kind of item: a dictionary that contains the info
        // needed to invoke `initWithCoder:` on a class implementing NSCoding.
        Value::Dictionary(dict) => {
            let class_key = dict["$class"].as_uid().copied().unwrap();
            let class;
            if let Some(existing) = host_obj.already_unarchived[class_key.get() as usize] {
                class = existing;
            } else {
                let class_dict = &objects[class_key.get() as usize];
                let class_dict = class_dict.as_dictionary().unwrap();

                let class_name = class_dict["$classname"].as_string().unwrap();

                class = {
                    // get_known_class needs &mut ObjC, so we can't call it
                    // while holding a reference to the class name, since it
                    // is ultimately owned by ObjC via the host object
                    let class_name = class_name.to_string();
                    env.objc.get_known_class(&class_name, &mut env.mem)
                };
                let host_obj = borrow_host_obj(env, unarchiver); // reborrow

                host_obj.already_unarchived[class_key.get() as usize] = Some(class);
            };

            let host_obj = borrow_host_obj(env, unarchiver); // reborrow
            let old_current_key = host_obj.current_key;
            host_obj.current_key = Some(key);

            let new_object: id = msg![env; class alloc];
            // A recursive decode may need the object being initialized.
            // Cache the allocation now, then replace it with the actual
            // init result below (class clusters may substitute an object).
            borrow_host_obj(env, unarchiver).already_unarchived[key.get() as usize] = Some(new_object);
            let new_object: id = msg![env; new_object initWithCoder:unarchiver];

            let host_obj = borrow_host_obj(env, unarchiver); // reborrow
            host_obj.current_key = old_current_key;

            new_object
        }
        Value::Data(bytes) => {
            // A primitive UID entry has no $class or NS.data wrapper.
            let bytes = bytes.clone();
            let data: id = msg_class![env; NSData alloc];
            if bytes.is_empty() {
                msg![env; data init]
            } else {
                let len: GuestUSize = bytes.len().try_into().unwrap();
                let buf = env.mem.alloc(len);
                env.mem.bytes_at_mut(buf.cast(), len).copy_from_slice(&bytes);
                msg![env; data initWithBytesNoCopy:buf length:len freeWhenDone:true]
            }
        }
        Value::String(s) => {
            let s = s.to_string();
            from_rust_string(env, s)
        }
        Value::Integer(int) => {
            let int = *int;
            // Similar logic to deserialize_plist()
            let number: id = msg_class![env; NSNumber alloc];
            // TODO: is this the correct order of preference? does it matter?
            if let Some(int64) = int.as_signed() {
                let longlong: i64 = int64;
                msg![env; number initWithLongLong:longlong]
            } else if let Some(uint64) = int.as_unsigned() {
                let ulonglong: u64 = uint64;
                msg![env; number initWithUnsignedLongLong:ulonglong]
            } else {
                unreachable!(); // according to plist crate docs
            }
        }
        Value::Boolean(val) => {
            let val = *val;
            let number: id = msg_class![env; NSNumber alloc];
            msg![env; number initWithBool:val]
        }
        Value::Real(val) => {
            let val = *val;
            let number: id = msg_class![env; NSNumber alloc];
            msg![env; number initWithDouble:val]
        }
        _ => unimplemented!("Unarchive: {:#?}", item),
    };

    let host_obj = borrow_host_obj(env, unarchiver); // reborrow
    host_obj.already_unarchived[key.get() as usize] = Some(new_object);
    new_object
}

/// Shortcut for use by `[_touchHLE_NSArray initWithCoder:]`.
///
/// The objects are to be considered retained by the `Vec`.
pub fn decode_current_array(env: &mut Environment, unarchiver: id) -> Vec<id> {
    let keys = keys_for_key(env, unarchiver, "NS.objects");

    keys.into_iter()
        .map(|key| {
            let new_object = unarchive_key(env, unarchiver, key);
            // object is retained by the Vec
            retain(env, new_object)
        })
        .collect()
}

/// Shortcut for use by `[_touchHLE_NSMutableDictionary initWithCoder:]`.
///
/// Similar to `decode_current_array`, but for dictionaries.
/// The keys and objects are not retained!
pub fn decode_current_dict(env: &mut Environment, unarchiver: id) -> Vec<(id, id)> {
    let keys = keys_for_key(env, unarchiver, "NS.keys");
    let vals = keys_for_key(env, unarchiver, "NS.objects");
    log_dbg!("decode_current_dict: keys {:?}, vals {:?}", keys, vals);

    let keys: Vec<id> = keys
        .into_iter()
        .map(|key| unarchive_key(env, unarchiver, key))
        .collect();
    let vals: Vec<id> = vals
        .into_iter()
        .map(|val| unarchive_key(env, unarchiver, val))
        .collect();

    keys.into_iter().zip(vals).collect()
}

/// Shortcut for use by `[NSDate initWithCoder:]`.
pub fn decode_current_date(env: &mut Environment, unarchiver: id) -> id {
    let key = get_static_str(env, "NS.time");
    let timestamp = get_value_to_decode_for_key(env, unarchiver, key)
        .unwrap()
        .as_real()
        .unwrap();

    let date: id = msg_class![env; NSDate alloc];
    msg![env; date initWithTimeIntervalSinceReferenceDate:timestamp]
}

/// Shortcut for use by `[NSData initWithCoder:]`.
pub fn decode_current_data(env: &mut Environment, unarchiver: id, is_mutable: bool) -> id {
    let key = get_static_str(env, "NS.data");
    // TODO: avoid copying (twice!)
    let bytes = get_value_to_decode_for_key(env, unarchiver, key)
        .unwrap()
        .as_data()
        .unwrap()
        .to_vec();
    let len: GuestUSize = bytes.len().try_into().unwrap();
    let guest_bytes: MutVoidPtr = env.mem.alloc(len);
    env.mem
        .bytes_at_mut(guest_bytes.cast(), len)
        .copy_from_slice(bytes.as_slice());

    assert!(is_mutable); // TODO
    let data: id = msg_class![env; NSMutableData alloc];
    msg![env; data initWithBytesNoCopy:guest_bytes length:len freeWhenDone:true]
}

/// Shortcut for use by `[NSString initWithCoder:]`.
/// TODO: mutability
pub fn decode_current_string(env: &mut Environment, unarchiver: id) -> id {
    let bytes_key = get_static_str(env, "NS.bytes");
    if let Some(bytes) = get_value_to_decode_for_key(env, unarchiver, bytes_key)
        .and_then(Value::as_data)
        .map(ToOwned::to_owned)
    {
        // TODO: avoid copying (twice!)
        let len: GuestUSize = bytes.len().try_into().unwrap();
        let guest_bytes: ConstPtr<u8> = env.mem.alloc(len).cast().cast_const();
        env.mem
            .bytes_at_mut(guest_bytes.cast_mut(), len)
            .copy_from_slice(bytes.as_slice());

        let str: id = msg_class![env; NSString alloc];
        // TODO: use initWithBytesNoCopy: once implemented
        let res = msg![env; str initWithBytes:guest_bytes length:len encoding:NSUTF8StringEncoding];
        env.mem.free(guest_bytes.cast().cast_mut());
        return res;
    }

    // Older keyed UIKit archives encode mutable strings directly under
    // `NS.string` rather than as UTF-8 bytes.
    let string_key = get_static_str(env, "NS.string");
    let string = get_value_to_decode_for_key(env, unarchiver, string_key)
        .and_then(Value::as_string)
        .expect("archived NSString has neither NS.bytes nor NS.string")
        .to_owned();
    from_rust_string(env, string)
}

/// Shortcut for use by `[NSNumber initWithCoder:]`.
pub fn decode_current_number(env: &mut Environment, unarchiver: id) -> id {
    let num: id = msg_class![env; NSNumber alloc];
    let int_key = get_static_str(env, "NS.intval");
    let dbl_key = get_static_str(env, "NS.dblval");
    let bool_key = get_static_str(env, "NS.boolval");
    if let Some(value) = get_value_to_decode_for_key(env, unarchiver, int_key) {
        // TODO: deal with type coercion
        if let Some(longlong) = value.as_signed_integer() {
            msg![env; num initWithLongLong:longlong]
        } else if let Some(unsigned_longlong) = value.as_unsigned_integer() {
            msg![env; num initWithUnsignedLongLong:unsigned_longlong]
        } else {
            unreachable!()
        }
    } else if let Some(value) = get_value_to_decode_for_key(env, unarchiver, dbl_key) {
        // TODO: deal with type coercion
        let double = value.as_real().unwrap();
        msg![env; num initWithDouble:double]
    } else if let Some(value) = get_value_to_decode_for_key(env, unarchiver, bool_key) {
        // TODO: deal with type coercion
        let boolean = value.as_boolean().unwrap();
        msg![env; num initWithBool:boolean]
    } else {
        unimplemented!()
    }
}

fn keys_for_key(env: &mut Environment, unarchiver: id, key: &str) -> Vec<Uid> {
    let host_obj = borrow_host_obj(env, unarchiver);
    let objects = host_obj.plist["$objects"].as_array().unwrap();
    let item = &objects[host_obj.current_key.unwrap().get() as usize];
    let keys = item.as_dictionary().unwrap()[key].as_array().unwrap();
    keys.iter()
        .map(|value| value.as_uid().copied().unwrap())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserved_uid_zero_decodes_as_nil_instead_of_the_marker_string() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let unarchiver: id = msg_class![env; NSKeyedUnarchiver alloc];
        {
            let host = borrow_host_obj(env, unarchiver);
            host.plist.insert(
                "$objects".into(),
                Value::Array(vec![Value::String("$null".into())]),
            );
            host.already_unarchived = vec![None];
        }

        assert_eq!(unarchive_key(env, unarchiver, Uid::new(0)), nil);
        release(env, unarchiver);
    }

    #[test]
    fn dev_243_finish_decoding_is_supported_and_idempotent_without_a_delegate() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let unarchiver: id = msg_class![env; NSKeyedUnarchiver new];

        () = msg![env; unarchiver finishDecoding];
        () = msg![env; unarchiver finishDecoding];

        assert!(env
            .objc
            .borrow::<NSKeyedUnarchiverHostObject>(unarchiver)
            .finished);
        release(env, unarchiver);
    }
}

// Read the current archive's links without decoding additional guest objects.
// The view may create its GL surface before the outlets have been connected.
pub(crate) fn current_view_owner(env: &Environment, coder: id) -> Option<id> {
    let Some(host) = env.objc.get_host_object(coder)?.as_any()
        .downcast_ref::<NSKeyedUnarchiverHostObject>() else {
        return super::_nib_archive_decoder::current_view_owner(env, coder);
    };
    is_owner_view(&host.plist, host.current_key?).then_some(host.delegate)
}

fn is_owner_view(plist: &Dictionary, key: Uid) -> bool {
    fn check(plist: &Dictionary, key: Uid) -> Option<bool> {
        let objects = plist.get("$objects")?.as_array()?;
        let top = plist.get("$top")?.as_dictionary()?;
        let resolve = |v: &Value| objects.get(v.as_uid()?.get() as usize);
        let list = |name: &str| resolve(top.get(name)?)?.as_dictionary()?.get("NS.objects")?.as_array();
        let roots = list("UINibTopLevelObjectsKey")?;
        if !roots.iter().any(|v| v.as_uid() == Some(&key)) {
            return Some(false);
        }
        let mut found = false;
        for reference in list("UINibConnectionsKey")? {
            let conn = resolve(reference)?.as_dictionary()?;
            if resolve(conn.get("UILabel")?)?.as_string()? != "view" {
                continue;
            }
            let source = resolve(conn.get("UISource")?)?.as_dictionary()?;
            if resolve(source.get("UIProxiedObjectIdentifier")?)?.as_string()? != "IBFilesOwner" {
                continue;
            }
            if found || conn.get("UIDestination")?.as_uid()? != &key {
                return Some(false);
            }
            found = true;
        }
        Some(found)
    }
    check(plist, key).unwrap_or(false)
}

#[test]
fn phase26e_only_a_unique_controller_view_outlet_qualifies() {
    let uid = |i| Value::Uid(Uid::new(i));
    let array = |items| Value::Dictionary(Dictionary::from_iter([("NS.objects".to_owned(), Value::Array(items))]));
    let mut top = Dictionary::new();
    top.insert("UINibTopLevelObjectsKey".into(), uid(1));
    top.insert("UINibConnectionsKey".into(), uid(2));
    let mut src = Dictionary::new();
    src.insert("UIProxiedObjectIdentifier".into(), uid(5));
    let mut link = Dictionary::new();
    link.insert("UISource".into(), uid(4));
    link.insert("UIDestination".into(), uid(7));
    link.insert("UILabel".into(), uid(6));
    let mut objects = vec![Value::from("null"), array(vec![uid(7)]), array(vec![uid(3)]),
        Value::Dictionary(link), Value::Dictionary(src), Value::from("IBFilesOwner"),
        Value::from("view"), Value::from("root"), Value::from("embedded")];
    let check = |items: &[Value], i| {
        let mut p = Dictionary::new();
        p.insert("$top".into(), Value::Dictionary(top.clone()));
        p.insert("$objects".into(), Value::Array(items.to_vec()));
        is_owner_view(&p, Uid::new(i))
    };
    assert!(check(&objects, 7));
    assert!(!check(&objects, 8));
    objects[1] = array(vec![uid(8)]);
    assert!(!check(&objects, 7));
    objects[1] = array(vec![uid(7)]);
    objects[2] = array(vec![uid(3), uid(3)]);
    assert!(!check(&objects, 7));
    objects[2] = array(vec![uid(3)]);
    objects[6] = Value::from("overlay");
    assert!(!check(&objects, 7));
    objects[6] = Value::from("view");
    objects[5] = Value::from("IBFirstResponder");
    assert!(!check(&objects, 7));
}
