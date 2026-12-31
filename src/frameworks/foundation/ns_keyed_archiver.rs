/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `NSKeyedArchiver` and serialization of its object graph format.
//!
//! Resources:
//! - You can get a good intuitive grasp of how the format works just by staring
//!   at a pretty-print of a simple archive file from something that can parse
//!   plists, e.g. `plutil -p` or `println!("{:#?}", plist::Value::...);`.
//! - Apple's [Archives and Serializations Programming Guide](https://developer.apple.com/library/archive/documentation/Cocoa/Conceptual/Archiving/Articles/archives.html)

use std::collections::HashMap;
use std::io::Cursor;

use plist::{to_writer_binary, Dictionary, Uid, Value};

use crate::frameworks::foundation::ns_keyed_unarchiver::NSKeyedArchiveRootObjectKey;
use crate::frameworks::foundation::ns_string::{get_static_str, to_rust_string};
use crate::frameworks::foundation::{NSInteger, NSUInteger};
use crate::frameworks::core_graphics::{CGPoint, CGRect, CGSize};
use crate::frameworks::uikit::ui_geometry::{NSStringFromCGPoint, NSStringFromCGRect, NSStringFromCGSize};
use crate::mem::{ConstPtr, GuestUSize};
use crate::objc::{
    id, msg, msg_class, nil, objc_classes, release, retain, ClassExports, HostObject, NSZonePtr,
};
use crate::Environment;

struct NSKeyedArchiverHostObject {
    plist: Dictionary,
    encoded_data: id, // NSData *
    output_data: id,  // NSMutableData * supplied to initForWritingWithMutableData:
    current_key: Option<Uid>,
    /// map of id => Uid
    already_archived: HashMap<id, Uid>,
    // Conditional edges must never cause their target to be traversed.
    conditional: HashMap<id, Vec<(Option<Uid>, String)>>,
}
impl HostObject for NSKeyedArchiverHostObject {}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation NSKeyedArchiver: NSCoder

+ (id)allocWithZone:(NSZonePtr)_zone {
    let mut plist = Dictionary::new();
    // Archives made by NSKeyedArchiver have the plist pre-populated with these
    plist.insert("$archiver".into(), "NSKeyedArchiver".into());
    // The $objects begins with nil, stored as the string "$null".
    plist.insert("$objects".into(), Value::Array(vec![Value::String("$null".into())]));
    plist.insert("$top".into(), Dictionary::new().into());
    plist.insert("$version".into(), 100000.into());
    // Map nil to the first element in the $objects array ("$null")
    let mut already_archived = HashMap::new();
    already_archived.insert(nil, Uid::new(0));
    env.objc.alloc_object(this, Box::new(NSKeyedArchiverHostObject {
        plist,
        encoded_data: nil,
        output_data: nil,
        current_key: None,
        already_archived,
        conditional: HashMap::new(),
    }), &mut env.mem)
}

+ (id)archivedDataWithRootObject:(id)root_object { // NSCoding *
    let key = get_static_str(env, NSKeyedArchiveRootObjectKey);
    let instance: id = msg_class![env; NSKeyedArchiver new];
    () = msg![env; instance encodeObject:root_object forKey:key];
    let data: id = msg![env; instance encodedData];
    let data: id = msg_class![env; NSData dataWithData:data];
    release(env, instance);
    data
}

+ (bool)archiveRootObject:(id)root_object // NSCoding *
                   toFile:(id)file { // NSString *
    log_dbg!("[NSKeyedArchiver archiveRootObject:{:?} toFile:{:?}('{}')]", root_object, file, to_rust_string(env, file));
    let data: id = msg![env; this archivedDataWithRootObject:root_object];
    msg![env; data writeToFile:file atomically:true]
}

- (bool)allowsKeyedCoding {
    true
}

- (id)initForWritingWithMutableData:(id)data { // NSMutableData *
    if data == nil {
        release(env, this);
        return nil;
    }
    retain(env, data);
    let old_output_data = {
        let host_object = env.objc.borrow_mut::<NSKeyedArchiverHostObject>(this);
        std::mem::replace(&mut host_object.output_data, data)
    };
    release(env, old_output_data);
    this
}

- (())encodeConditionalObject:(id)object
                       forKey:(id)key {
    let key = normalize_key(env, key);
    let host = env.objc.borrow_mut::<NSKeyedArchiverHostObject>(this);
    let uid = match host.already_archived.get(&object) {
        Some(uid) => *uid,
        None => {
            host.conditional.entry(object).or_default().push((host.current_key, key.clone()));
            Uid::new(0)
        }
    };
    let scope = get_value_to_encode_for_current_key(env, this);
    assert!(!scope.contains_key(&key));
    scope.insert(key, Value::Uid(uid));
}

- (())encodeObject:(id)object // NSCoding *
            forKey:(id)key { // NSString *
    let key = normalize_key(env, key);
    encode_object_for_key(env, this, object, key);
}

- (())encodeInt32:(i32)val forKey:(id)key {
    #[cfg(windows)]
    if env.options.display_trace {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if N.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 8 {
            log!("archive32 integer lr={:#x}", env.cpu.regs()[14]);
        }
    }
    () = msg![env; this encodeInt:val forKey:key];
}

- (())encodeInt:(i32)val
         forKey:(id)key {
    let key = normalize_key(env, key);
    let scope = get_value_to_encode_for_current_key(env, this);
    assert!(!scope.contains_key(&key));
    scope.insert(key, Value::Integer(val.into()));
}

- (())encodeInteger:(NSInteger)val
             forKey:(id)key {
    let key = normalize_key(env, key);
    let scope = get_value_to_encode_for_current_key(env, this);
    assert!(!scope.contains_key(&key));
    scope.insert(key, Value::Integer(val.into()));
}

- (())encodeBool:(bool)val
          forKey:(id)key {
    let key = normalize_key(env, key);
    let scope = get_value_to_encode_for_current_key(env, this);
    assert!(!scope.contains_key(&key));
    scope.insert(key, Value::Boolean(val));
}

- (())encodeFloat:(f32)val
           forKey:(id)key {
    let key = normalize_key(env, key);
    let scope = get_value_to_encode_for_current_key(env, this);
    assert!(!scope.contains_key(&key));
    scope.insert(key, Value::Real(val.into()));
}

- (())encodeDouble:(f64)val
            forKey:(id)key {
    let key = normalize_key(env, key);
    let scope = get_value_to_encode_for_current_key(env, this);
    assert!(!scope.contains_key(&key));
    scope.insert(key, Value::Real(val));
}

- (())encodeCGPoint:(CGPoint)point
              forKey:(id)key {
    let point_string = NSStringFromCGPoint(env, point);
    () = msg![env; this encodeObject:point_string forKey:key];
}

- (())encodeCGSize:(CGSize)size
             forKey:(id)key {
    let string = NSStringFromCGSize(env, size);
    () = msg![env; this encodeObject:string forKey:key];
}

- (())encodeCGRect:(CGRect)rect
             forKey:(id)key {
    let rect_string = NSStringFromCGRect(env, rect);
    () = msg![env; this encodeObject:rect_string forKey:key];
}

- (())encodeBytes:(ConstPtr<u8>)bytes
           length:(NSUInteger)length
           forKey:(id)key { // NSString *
    let key = normalize_key(env, key);
    // Empty NSData may expose a null bytes pointer.
    let data = if length == 0 {
        Vec::new()
    } else {
        env.mem.bytes_at(bytes.cast(), length).to_vec()
    };
    let scope = get_value_to_encode_for_current_key(env, this);
    assert!(!scope.contains_key(&key));
    scope.insert(key, Value::Data(data));
}

- (())finishEncoding {
    let plist = &env.objc.borrow::<NSKeyedArchiverHostObject>(this).plist;
    let mut buffer = Vec::new();
    let cursor = Cursor::new(&mut buffer);
    to_writer_binary(cursor, plist).unwrap();
    let len = buffer.len() as GuestUSize;
    let guest_buffer = env.mem.alloc(len);
    env.mem.bytes_at_mut(guest_buffer.cast(), len).copy_from_slice(&buffer[..]);
    let encoded_data: id = msg_class![env; NSData dataWithBytesNoCopy:guest_buffer length:len];
    let (old_encoded_data, output_data) = {
        let host_object = env.objc.borrow_mut::<NSKeyedArchiverHostObject>(this);
        let old_encoded_data = std::mem::replace(&mut host_object.encoded_data, encoded_data);
        (old_encoded_data, host_object.output_data)
    };
    retain(env, encoded_data);
    release(env, old_encoded_data);

    if output_data != nil {
        () = msg![env; output_data setLength:0u32];
        () = msg![env; output_data appendData:encoded_data];
    }
}

- (id)encodedData {
    if env.objc.borrow::<NSKeyedArchiverHostObject>(this).encoded_data == nil {
        () = msg![env; this finishEncoding];
    }
    env.objc.borrow::<NSKeyedArchiverHostObject>(this).encoded_data
}

- (())dealloc {
    let NSKeyedArchiverHostObject { encoded_data, output_data, .. } = *env.objc.borrow::<NSKeyedArchiverHostObject>(this);
    release(env, encoded_data);
    release(env, output_data);
    env.objc.dealloc_object(this, &mut env.mem);
}

@end

};

fn normalize_key(env: &mut Environment, key: id) -> String {
    assert_ne!(key, nil);
    let key = to_rust_string(env, key);
    assert!(!key.starts_with('$')); // TODO: Mangle keys with $ prefix
    key.to_string()
}

pub fn set_value_to_encode_for_current_key(env: &mut Environment, archiver: id, value: Value) {
    assert_eq!(
        env.objc
            .borrow::<NSKeyedArchiverHostObject>(archiver)
            .encoded_data,
        nil
    );
    let host_object = env.objc.borrow_mut::<NSKeyedArchiverHostObject>(archiver);
    let current_key_idx = host_object.current_key.unwrap().get() as usize;
    host_object
        .plist
        .get_mut("$objects")
        .unwrap()
        .as_array_mut()
        .unwrap()[current_key_idx] = value;
}

pub fn get_value_to_encode_for_current_key(env: &mut Environment, archiver: id) -> &mut Dictionary {
    assert_eq!(
        env.objc
            .borrow::<NSKeyedArchiverHostObject>(archiver)
            .encoded_data,
        nil
    );
    let host_object = env.objc.borrow_mut::<NSKeyedArchiverHostObject>(archiver);
    match host_object.current_key {
        Some(uid) => host_object
            .plist
            .get_mut("$objects")
            .unwrap()
            .as_array_mut()
            .unwrap()
            .get_mut(uid.get() as usize)
            .unwrap(),
        None => host_object.plist.get_mut("$top").unwrap(),
    }
    .as_dictionary_mut()
    .unwrap()
}

pub fn encode_object(env: &mut Environment, archiver: id, object: id) -> Uid {
    let class = msg![env; object class];
    let host_object = env.objc.borrow_mut::<NSKeyedArchiverHostObject>(archiver);
    if let Some(existing_uid) = host_object.already_archived.get(&object).cloned() {
        // Object has already been archived, just insert a UID reference
        existing_uid
    } else {
        // Object has not been archived yet, encode it and insert reference
        host_object
            .plist
            .get_mut("$objects")
            .unwrap()
            .as_array_mut()
            .unwrap()
            .push(Dictionary::new().into());
        let len = host_object.plist["$objects"].as_array().unwrap().len();
        let new_uid = Uid::new(len as u64 - 1);
        // Publish identity before encodeWithCoder: can walk back to this
        // object. Back edges are UID references, never new definitions.
        host_object.already_archived.insert(object, new_uid);
        if let Some(refs) = host_object.conditional.remove(&object) {
            for (owner, key) in refs {
                let scope = match owner {
                    None => host_object.plist.get_mut("$top").unwrap(),
                    Some(owner) => &mut host_object.plist.get_mut("$objects").unwrap()
                        .as_array_mut().unwrap()[owner.get() as usize],
                };
                scope.as_dictionary_mut().unwrap().insert(key, Value::Uid(new_uid));
            }
        }
        if object == class {
            // If the class selector returns itself, we're encoding a Class
            let mut classname = None;
            let mut classes = Vec::new();
            let mut current_class = class;
            while current_class != nil {
                let class_name = env.objc.get_class_name(current_class);
                // We don't want to encode classes of our private
                // implementations! Instead, we only encode `public`
                // classes. We also assume following general inheritance chain:
                // Class1 -> ... -> ClassN -> _touchHLE_ClassA ->
                // ... -> _touchHLE_ClassZ
                // In that case an instance of _touchHLE_ClassZ would be
                // encoded as instance of ClassN. And classes Class1 to
                // ClassN would be encoded as well.
                if !class_name.starts_with("_touchHLE") {
                    if classname.is_none() {
                        classname = Some(Value::String(class_name.into()));
                    }
                    classes.push(Value::String(class_name.into()));
                }
                current_class = env.objc.get_superclass(current_class);
            }
            let host_object = env.objc.borrow_mut::<NSKeyedArchiverHostObject>(archiver);
            let entry = host_object
                .plist
                .get_mut("$objects")
                .unwrap()
                .as_array_mut()
                .unwrap()
                .get_mut(new_uid.get() as usize)
                .unwrap()
                .as_dictionary_mut()
                .unwrap();
            entry.insert("$classes".into(), Value::Array(classes));
            entry.insert("$classname".into(), classname.unwrap());
        } else {
            let previous_key = env
                .objc
                .borrow_mut::<NSKeyedArchiverHostObject>(archiver)
                .current_key
                .replace(new_uid);
            let class: id = msg![env; object class];
            // TODO: it seems that NSString class itself is _not_ encoded??
            let str_class = env.objc.get_known_class("NSString", &mut env.mem);
            if !env.objc.class_is_subclass_of(class, str_class) {
                encode_object_for_key(env, archiver, class, "$class".into());
            }
            () = msg![env; object encodeWithCoder:archiver];
            env.objc
                .borrow_mut::<NSKeyedArchiverHostObject>(archiver)
                .current_key = previous_key;
        }
        new_uid
    }
}

fn encode_object_for_key(env: &mut Environment, archiver: id, object: id, normalized_key: String) {
    let uid = encode_object(env, archiver, object);
    let scope = get_value_to_encode_for_current_key(env, archiver);
    assert!(!scope.contains_key(&normalized_key));
    scope.insert(normalized_key, Value::Uid(uid));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frameworks::core_graphics::{CGPoint, CGRect, CGSize};

    #[test]
    fn phase263_signed_archive_roundtrip() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        for value in [i32::MIN, -12, 0, 42, i32::MAX] {
            let writer: id = msg_class![env; NSKeyedArchiver new];
            let key = get_static_str(env, "value");
            () = msg![env; writer encodeInt32:value forKey:key];
            let data: id = msg![env; writer encodedData];
            let reader: id = msg_class![env; NSKeyedUnarchiver alloc];
            let reader: id = msg![env; reader initForReadingWithData:data];
            let actual: i32 = msg![env; reader decodeInt32ForKey:key];
            assert_eq!(actual, value);
            () = msg![env; reader finishDecoding];
            release(env, reader);
            release(env, writer);
        }
        release(env, pool);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn phase28_keyed_conditional_references_follow_only_unconditional_owners() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let archiver: id = msg_class![env; NSKeyedArchiver new];
        let early = get_static_str(env, "before");
        let late = get_static_str(env, "after");
        let owner = get_static_str(env, "owner");
        let missing = get_static_str(env, "missing");
        let source: id = msg_class![env; NSMutableArray new];
        let orphan: id = msg_class![env; NSObject new];
        () = msg![env; archiver encodeConditionalObject:orphan forKey:missing];
        () = msg![env; archiver encodeConditionalObject:source forKey:early];
        () = msg![env; archiver encodeObject:source forKey:owner];
        () = msg![env; archiver encodeConditionalObject:source forKey:late];
        let data: id = msg![env; archiver encodedData];
        let reader: id = msg_class![env; NSKeyedUnarchiver alloc];
        let reader: id = msg![env; reader initForReadingWithData:data];
        let actual: id = msg![env; reader decodeObjectForKey:owner];
        assert_ne!(actual, nil);
        for key in [early, late, missing] {
            let edge: id = msg![env; reader decodeObjectForKey:key];
            assert_eq!(edge, if key == missing { nil } else { actual });
        }
        for obj in [reader, archiver, orphan, source, pool] {
            release(env, obj);
        }
        env.mem.free(stack);
    }

    #[test]
    fn phase28_empty_data_archives_without_reading_a_null_pointer() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let source: id = msg_class![env; NSMutableData new];
        let data: id = msg_class![env; NSKeyedArchiver archivedDataWithRootObject:source];
        let copy: id = msg_class![env; NSKeyedUnarchiver unarchiveObjectWithData:data];
        assert_ne!(copy, nil);
        let size: NSUInteger = msg![env; copy length];
        assert_eq!(size, 0);
        release(env, source);
        release(env, pool);
        env.mem.free(stack);
    }

    #[test]
    fn phase24_keyed_archive_back_reference_preserves_identity() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let source: id = msg_class![env; NSMutableArray new];
        () = msg![env; source addObject:source];
        let data: id = msg_class![env; NSKeyedArchiver archivedDataWithRootObject:source];
        let copy: id = msg_class![env; NSKeyedUnarchiver unarchiveObjectWithData:data];
        assert_ne!(source, copy);
        let child: id = msg![env; copy objectAtIndex:0u32];
        assert_eq!(child, copy);
        () = msg![env; source removeAllObjects];
        () = msg![env; copy removeAllObjects];
        release(env, source);
        release(env, pool);
        env.mem.free(stack);
    }

    #[test]
    fn cgpoint_category_round_trips_through_keyed_archive() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        // encodeCGPoint:forKey: places its final Objective-C argument on the
        // ARM stack, so host-to-guest dispatch needs synthetic stack space.
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let key = get_static_str(env, "point");
        let archiver: id = msg_class![env; NSKeyedArchiver new];
        let expected = CGPoint { x: 1.5, y: -2.25 };
        () = msg![env; archiver encodeCGPoint:expected forKey:key];
        let data: id = msg![env; archiver encodedData];
        let unarchiver: id = msg_class![env; NSKeyedUnarchiver alloc];
        let unarchiver: id = msg![env; unarchiver initForReadingWithData:data];
        let actual: CGPoint = msg![env; unarchiver decodeCGPointForKey:key];
        assert_eq!(actual, expected);
        release(env, unarchiver);
        release(env, archiver);
        release(env, pool);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }


    #[test]
    fn phase24_size_category_round_trips_through_keyed_archive() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        // encodeCGSize:forKey: places its final Objective-C argument on the
        // ARM stack, so host-to-guest dispatch needs synthetic stack space.
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let key = get_static_str(env, "size");
        let archiver: id = msg_class![env; NSKeyedArchiver new];
        let expected = CGSize { width: 480.5, height: 320.25 };
        () = msg![env; archiver encodeCGSize:expected forKey:key];
        let data: id = msg![env; archiver encodedData];
        let unarchiver: id = msg_class![env; NSKeyedUnarchiver alloc];
        let unarchiver: id = msg![env; unarchiver initForReadingWithData:data];
        let actual: CGSize = msg![env; unarchiver decodeCGSizeForKey:key];
        assert_eq!(actual, expected);
        release(env, unarchiver);
        release(env, archiver);
        release(env, pool);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }


    #[test]
    fn cgrect_category_round_trips_through_keyed_archive() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let key = get_static_str(env, "rect");
        let archiver: id = msg_class![env; NSKeyedArchiver new];
        let expected = CGRect {
            origin: CGPoint { x: -3.5, y: 8.25 },
            size: CGSize { width: 320.0, height: 44.0 },
        };
        () = msg![env; archiver encodeCGRect:expected forKey:key];
        let data: id = msg![env; archiver encodedData];
        let unarchiver: id = msg_class![env; NSKeyedUnarchiver alloc];
        let unarchiver: id = msg![env; unarchiver initForReadingWithData:data];
        let actual: CGRect = msg![env; unarchiver decodeCGRectForKey:key];
        assert_eq!(actual, expected);
        release(env, unarchiver);
        release(env, archiver);
        release(env, pool);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }
}
