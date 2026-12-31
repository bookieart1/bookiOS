/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! UIKit NIB Archives decoder. This is _not_ a part of public API!
//!
//! Resources:
//! - [UIKit NIB Archives](https://www.mothersruin.com/software/Archaeology/reverse/uinib.html)
//! - [NibArchive File Format](https://github.com/matsmattsson/nibsqueeze/blob/master/NibArchive.md)

use crate::environment::Environment;
use crate::frameworks::core_graphics::{CGPoint, CGRect, CGSize};
use crate::frameworks::foundation::ns_string::{from_rust_string, get_static_str, to_rust_string};
use crate::frameworks::foundation::{NSInteger, NSUInteger};
use crate::mem::ConstVoidPtr;
use crate::objc::{
    autorelease, id, msg, msg_class, nil, objc_classes, release, retain, ClassExports, HostObject,
    NSZonePtr,
};
use crate::frameworks::uikit::ui_geometry::UIEdgeInsets;
use nibarchive::{NIBArchive, Value, ValueVariant};

struct NIBArchiveDecoderHostObject {
    archive: NIBArchive,
    current_object_idx: Option<u32>,
    /// linear map of idx => id
    already_unarchived: Vec<Option<id>>,
    delegate: id,
}
impl HostObject for NIBArchiveDecoderHostObject {}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation _touchHLE_NIBArchiveDecoder: NSCoder

+ (id)allocWithZone:(NSZonePtr)_zone { // struct _NSZone*
    let unarchiver = Box::new(NIBArchiveDecoderHostObject {
        archive: NIBArchive::new_unchecked(
            Default::default(), Default::default(), Default::default(), Default::default()
        ),
        current_object_idx: None,
        already_unarchived: Vec::new(),
        delegate: nil,
    });
    env.objc.alloc_object(this, unarchiver, &mut env.mem)
}

- (id)_touchHLE_initForReadingWithData:(id)data {
    if data == nil {
        return nil;
    }

    let length: NSUInteger = msg![env; data length];
    let bytes: ConstVoidPtr = msg![env; data bytes];

    let archive: NIBArchive = NIBArchive::from_bytes(env.mem.bytes_at(bytes.cast(), length)).unwrap();

    // for (i, object) in archive.objects().iter().enumerate() {
    //     let class_name = object.class_name(archive.class_names()).name();
    //     println!("[{i}] Object of a class '{class_name}':");
    //
    //     let values: &[nibarchive::Value] = object.values(archive.values());
    //     for (j, value) in values.iter().enumerate() {
    //         let key = value.key(archive.keys());
    //         let inner_value = value.value();
    //         println!("-- [{j}] {key}: {inner_value:?}");
    //     }
    // }

    let host_obj = env.objc.borrow_mut::<NIBArchiveDecoderHostObject>(this);
    assert!(host_obj.already_unarchived.is_empty());
    assert!(host_obj.current_object_idx.is_none());

    let objects_count = archive.objects().len();

    host_obj.already_unarchived = vec![None; objects_count];
    host_obj.archive = archive;

    // we start from the 'top'
    host_obj.current_object_idx = Some(0);

    this
}

- (())dealloc {
    let host_obj: &mut NIBArchiveDecoderHostObject = env.objc.borrow_mut(this);
    let already_unarchived = std::mem::take(&mut host_obj.already_unarchived);

    for &object in already_unarchived.iter().flatten() {
        release(env, object);
    }

    env.objc.dealloc_object(this, &mut env.mem)
}

// TODO: implement calls to delegate methods
// weak/non-retaining
- (())setDelegate:(id)delegate { // id<?>
    let host_object = env.objc.borrow_mut::<NIBArchiveDecoderHostObject>(this);
    host_object.delegate = delegate;
}
- (id)delegate {
    env.objc.borrow::<NIBArchiveDecoderHostObject>(this).delegate
}

// These methods drive most of the decoding. They get called in two cases:
// - By the code that initiates the unarchival, e.g. UINib, to retrieve
//   top-level objects.
// - By the object currently being unarchived, i.e. something that had
//   `initWithCoder:` called on it, to retrieve objects from its scope.
// They are all from the NSCoder abstract class and they return default values
// if the key is unknown.

- (bool)decodeBoolForKey:(id)key { // NSString *
    get_value_to_decode_for_key(env, this, key).is_some_and(|value| {
        let &ValueVariant::Bool(b) = value.value() else {
            unreachable!()
        };
        b
    })
}

- (f64)decodeDoubleForKey:(id)key {
    get_value_to_decode_for_key(env, this, key).map_or(0.0, |v| match v.value() {
        ValueVariant::Double(n) => *n,
        ValueVariant::Float(n) => f64::from(*n),
        _ => panic!("expected floating point NIB value"),
    })
}

- (f32)decodeFloatForKey:(id)key { // NSString *
    // TODO: Check bounds, raise NSRangeException if it doesn't fit
    get_value_to_decode_for_key(env, this, key).map_or(
        0.0,
        |value| {
            let &ValueVariant::Float(f) = value.value() else {
                unreachable!()
            };
            f
        }
    )
}

- (NSInteger)decodeIntegerForKey:(id)key { // NSString *
    // TODO: Check bounds, raise NSRangeException if it doesn't fit
    get_value_to_decode_for_key(env, this, key).map_or(
        0,
        |value| {
            match value.value() {
                ValueVariant::Int8(i) => (*i).into(),
                ValueVariant::Int16(i) => (*i).into(),
                ValueVariant::Int32(i) => *i,
                ValueVariant::Int64(i) => (*i).try_into().unwrap(),
                _ => unreachable!() // Not sure what should happen here?
            }
        }
    )
}
- (i32)decodeIntForKey:(id)key { // NSString *
    msg![env; this decodeIntegerForKey:key]
}


- (id)decodeObjectForKey:(id)key { // NSString*
    let Some(val) = get_value_to_decode_for_key(env, this, key) else {
        return nil;
    };
    if matches!(val.value(), ValueVariant::Nil) {
        return nil;
    }
    let &ValueVariant::ObjectRef(idx) = val.value() else {
        panic!("Non-object archive value requested for {:?}", crate::frameworks::foundation::ns_string::to_rust_string(env, key))
    };

    let object = unarchive_obj(env, this, idx);

    // on behalf of the caller
    retain(env, object);
    autorelease(env, object)
}

- (bool)containsValueForKey:(id)key { // NSString*
    assert!(key != nil);
    get_value_to_decode_for_key(env, this, key).is_some()
}

// These come from a category in UIKit's UIGeometry.h
- (CGPoint)decodeCGPointForKey:(id)key { // NSString*
    let val = get_value_to_decode_for_key(env, this, key).unwrap();
    let ValueVariant::Data(data) = val.value() else {
        unreachable!()
    };
    assert_eq!(6, data[0]);
    let x = f32::from_le_bytes(data[1..5].try_into().unwrap());
    let y = f32::from_le_bytes(data[5..9].try_into().unwrap());
    log_dbg!("decoded CGPoint {} {}", x, y);
    CGPoint { x, y }
}
- (UIEdgeInsets)decodeUIEdgeInsetsForKey:(id)key {
    let Some(value) = get_value_to_decode_for_key(env, this, key) else {
        return UIEdgeInsets::default();
    };
    let ValueVariant::Data(data) = value.value() else {
        return UIEdgeInsets::default();
    };
    if data.len() != 17 || data[0] != 6 {
        return UIEdgeInsets::default();
    }
    let field = |i: usize| f32::from_le_bytes(data[i..i+4].try_into().unwrap());
    UIEdgeInsets { top: field(1), left: field(5), bottom: field(9), right: field(13) }
}
- (CGRect)decodeCGRectForKey:(id)key { // NSString*
    let val = get_value_to_decode_for_key(env, this, key).unwrap();
    let ValueVariant::Data(data) = val.value() else {
        unreachable!()
    };
    assert_eq!(6, data[0]);
    let x = f32::from_le_bytes(data[1..5].try_into().unwrap());
    let y = f32::from_le_bytes(data[5..9].try_into().unwrap());
    let width = f32::from_le_bytes(data[9..13].try_into().unwrap());
    let height = f32::from_le_bytes(data[13..17].try_into().unwrap());
    log_dbg!("decoded CGRect {} {} {} {}", x, y, width, height);
    CGRect {
        origin: CGPoint { x, y },
        size: CGSize { width, height },
    }
}

@end

};

fn borrow_host_obj(env: &mut Environment, unarchiver: id) -> &mut NIBArchiveDecoderHostObject {
    env.objc.borrow_mut(unarchiver)
}

fn get_value_to_decode_for_key(env: &mut Environment, unarchiver: id, key: id) -> Option<&Value> {
    let key = to_rust_string(env, key); // TODO: avoid copying string
    let host_obj = borrow_host_obj(env, unarchiver);
    let current_idx = host_obj.current_object_idx.unwrap();

    let obj = host_obj
        .archive
        .objects()
        .get(current_idx as usize)
        .unwrap();
    obj.values(host_obj.archive.values())
        .iter()
        .find(|&val| val.key(host_obj.archive.keys()) == &key)
        .map(|v| v as _)
}

/// Emit a bounded description of the object currently being decoded.
///
/// This is used only at a decisive UIKit archive boundary (for example, a
/// navigation controller whose encoded view is absent). It deliberately logs
/// keys and value kinds rather than recursively decoding objects, so gathering
/// evidence cannot change archive behavior or retain additional guest objects.
pub fn log_current_object_keys(env: &mut Environment, unarchiver: id, reason: &str) {
    const MAX_KEYS: usize = 32;

    let host_obj = borrow_host_obj(env, unarchiver);
    let Some(current_idx) = host_obj.current_object_idx else {
        log!("bounded nib diagnostic reason={reason:?}: no current object");
        return;
    };
    let object = host_obj
        .archive
        .objects()
        .get(current_idx as usize)
        .unwrap();
    let class_name = object.class_name(host_obj.archive.class_names()).name();
    let values = object.values(host_obj.archive.values());
    let summaries: Vec<String> = values
        .iter()
        .take(MAX_KEYS)
        .map(|value| {
            let key = value.key(host_obj.archive.keys());
            let kind = match value.value() {
                ValueVariant::Bool(_) => "bool",
                ValueVariant::Float(_) => "float",
                ValueVariant::Double(_) => "double",
                ValueVariant::Int8(_) => "int8",
                ValueVariant::Int16(_) => "int16",
                ValueVariant::Int32(_) => "int32",
                ValueVariant::Int64(_) => "int64",
                ValueVariant::Data(_) => "data",
                ValueVariant::Nil => "nil",
                ValueVariant::ObjectRef(_) => "object-ref",
            };
            format!("{key}:{kind}")
        })
        .collect();
    log!(
        "bounded nib diagnostic reason={reason:?} object-index={current_idx} class={class_name:?} keys={summaries:?}{}",
        if values.len() > MAX_KEYS {
            " (truncated)"
        } else {
            ""
        }
    );
}

fn unarchive_obj(env: &mut Environment, unarchiver: id, idx: u32) -> id {
    let host_obj = borrow_host_obj(env, unarchiver);
    if let Some(existing) = host_obj.already_unarchived[idx as usize] {
        return existing;
    }

    let object = host_obj.archive.objects().get(idx as usize).unwrap();
    let class_name = object.class_name(host_obj.archive.class_names()).name();

    log_dbg!(
        "Unarchiving object of a class '{}' at index {}",
        class_name,
        idx
    );

    let class = {
        // get_known_class needs &mut ObjC, so we can't call it
        // while holding a reference to the class name, since it
        // is ultimately owned by ObjC via the host object
        let class_name = class_name.to_string();
        env.objc.get_known_class(&class_name, &mut env.mem)
    };

    let host_obj = borrow_host_obj(env, unarchiver); // reborrow
    let old_current_idx = host_obj.current_object_idx;
    host_obj.current_object_idx = Some(idx);

    let new_object: id = msg![env; class alloc];
    let new_object: id = msg![env; new_object initWithCoder:unarchiver];

    let host_obj = borrow_host_obj(env, unarchiver); // reborrow
    host_obj.current_object_idx = old_current_idx;

    let host_obj = borrow_host_obj(env, unarchiver); // reborrow
    host_obj.already_unarchived[idx as usize] = Some(new_object);
    new_object
}

pub fn decode_current_array(env: &mut Environment, unarchiver: id) -> Vec<id> {
    let host_obj = borrow_host_obj(env, unarchiver);
    let current_idx = host_obj.current_object_idx.unwrap();

    let mut indicies = vec![];

    let object = host_obj
        .archive
        .objects()
        .get(current_idx as usize)
        .unwrap();
    let values: &[Value] = object.values(host_obj.archive.values());
    for (i, value) in values.iter().enumerate() {
        let key = value.key(host_obj.archive.keys());
        let inner_value = value.value();
        if i == 0 {
            assert_eq!("NSInlinedValue", key);
            let &ValueVariant::Bool(b) = inner_value else {
                unreachable!()
            };
            assert!(b); //  Can this ever be false?
            continue;
        }
        assert_eq!("UINibEncoderEmptyKey", key);

        let &ValueVariant::ObjectRef(next_idx) = inner_value else {
            unreachable!()
        };
        indicies.push(next_idx);
    }

    let mut array: Vec<id> = vec![];
    for next_idx in indicies {
        let host_obj = borrow_host_obj(env, unarchiver); // reborrow
        let old_current_idx = host_obj.current_object_idx;
        host_obj.current_object_idx = Some(next_idx);

        let next_obj = unarchive_obj(env, unarchiver, next_idx);
        retain(env, next_obj);
        array.push(next_obj);

        let host_obj = borrow_host_obj(env, unarchiver); // reborrow
        host_obj.current_object_idx = old_current_idx;
    }
    array
}

pub fn decode_current_dict(env: &mut Environment, unarchiver: id) -> Vec<(id, id)> {
    // Trick: dict is an array of key-value-key-value sequence
    let array = decode_current_array(env, unarchiver);
    // Note: we need to release as `dict_from_keys_and_objects`
    // would retain them later
    for &obj in &array {
        release(env, obj);
    }
    array
        .as_chunks::<2>()
        .0
        .iter()
        .map(|chunks| (chunks[0], chunks[1]))
        .collect()
}

pub fn decode_current_string(env: &mut Environment, unarchiver: id) -> id {
    let host_obj = borrow_host_obj(env, unarchiver);
    let current_idx = host_obj.current_object_idx.unwrap();

    let object = host_obj
        .archive
        .objects()
        .get(current_idx as usize)
        .unwrap();
    let values: &[Value] = object.values(host_obj.archive.values());
    assert_eq!(1, values.len());

    let value = &values[0];
    let key = value.key(host_obj.archive.keys());
    assert_eq!("NS.bytes", key);

    let inner_value = value.value();
    let ValueVariant::Data(inner_data) = inner_value else {
        unreachable!()
    };

    let str = String::from_utf8(inner_data.clone()).unwrap();
    log_dbg!("decode_current_string {str}");
    from_rust_string(env, str)
}

pub fn decode_current_number(env: &mut Environment, unarchiver: id) -> id {
    let host_obj = borrow_host_obj(env, unarchiver);
    let current_idx = host_obj.current_object_idx.unwrap();

    let object = host_obj
        .archive
        .objects()
        .get(current_idx as usize)
        .unwrap();
    let values: &[Value] = object.values(host_obj.archive.values());
    assert_eq!(1, values.len());

    let value = &values[0];
    let key = value.key(host_obj.archive.keys());

    match key.as_str() {
        "NS.intval" => {
            let ns_key: id = get_static_str(env, "NS.intval");
            let int: NSInteger = msg![env; unarchiver decodeIntegerForKey:ns_key];
            release(env, ns_key);
            let num = msg_class![env; NSNumber alloc];
            msg![env; num initWithInteger:int]
        }
        _ => unimplemented!("decode_current_number: {key}"),
    }
}

#[test]
fn phase26c_text_overlay_decodes_omitted_geometry_and_is_not_a_touch_target() {
    use crate::objc::msg_class;
    let env = &mut crate::Environment::new_fake_for_test_with_thread();
    env.bundle.set_fake_identity_for_test();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let decoder: id = msg_class![env; _touchHLE_NIBArchiveDecoder alloc];
    let host = borrow_host_obj(env, decoder);
    host.archive = NIBArchive::new_unchecked(
        vec![nibarchive::Object::new(0, 0, 3)],
        vec!["UIOpaque".into(), "UIUserInteractionDisabled".into(), "UIAutoresizeSubviews".into()],
        (0..3).map(|k| Value::new(k, ValueVariant::Bool(true))).collect(),
        vec![nibarchive::ClassName::new("UITextSelectionView".into(), vec![])],
    );
    host.already_unarchived = vec![None];
    let overlay = unarchive_obj(env, decoder, 0);
    let enabled: bool = msg![env; overlay isUserInteractionEnabled];
    let rect: CGRect = msg![env; overlay bounds];
    assert!(!enabled);
    assert_eq!({rect.size.width}, 0.0);
    assert_eq!({rect.size.height}, 0.0);
    assert_eq!(unarchive_obj(env, decoder, 0), overlay);
    release(env, decoder);
    release(env, pool);
}

#[test]
fn phase26c_font_decodes_double_size_and_keeps_identity() {
    use crate::objc::msg_class;
    let env = &mut crate::Environment::new_fake_for_test_with_thread();
    env.bundle.set_fake_identity_for_test();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let decoder: id = msg_class![env; _touchHLE_NIBArchiveDecoder alloc];
    let host = borrow_host_obj(env, decoder);
    host.archive = NIBArchive::new_unchecked(
        vec![nibarchive::Object::new(0,0,2)],
        vec!["UIFontPointSize".into(), "UIFontTraits".into()],
        vec![Value::new(0, ValueVariant::Double(15.5)), Value::new(1, ValueVariant::Int8(2))],
        vec![nibarchive::ClassName::new("UIFont".into(), vec![])],
    );
    host.already_unarchived = vec![None];
    let font = unarchive_obj(env, decoder, 0);
    assert_eq!(font, unarchive_obj(env, decoder, 0));
    let size: f32 = msg![env; font pointSize];
    let name: id = msg![env; font fontName];
    assert_eq!(size, 15.5);
    assert_eq!(to_rust_string(env, name), "Helvetica-Bold");
    release(env, decoder);
    release(env, pool);
}


// Binary NIBs keep connections in inline arrays. Read only the archive graph:
// decoding an outlet here would initialize other guest views out of order.
pub(crate) fn current_view_owner(env: &Environment, coder: id) -> Option<id> {
    let host = env.objc.get_host_object(coder)?.as_any()
        .downcast_ref::<NIBArchiveDecoderHostObject>()?;
    binary_owner_view(&host.archive, host.current_object_idx?).then_some(host.delegate)
}

fn binary_owner_view(archive: &NIBArchive, view: u32) -> bool {
    fn check(a: &NIBArchive, view: u32) -> Option<bool> {
        let values = |idx: u32| Some(a.objects().get(idx as usize)?.values(a.values()));
        let class = |idx: u32| Some(a.objects().get(idx as usize)?.class_name(a.class_names()).name());
        let reference = |idx, key: &str| {
            let mut fields = values(idx)?.iter().filter(|v| v.key(a.keys()) == key);
            let &ValueVariant::ObjectRef(target) = fields.next()?.value() else { return None };
            fields.next().is_none().then_some(target)
        };
        let string = |idx| {
            if class(idx)? != "NSString" { return None; }
            let [field] = values(idx)? else { return None };
            if field.key(a.keys()) != "NS.bytes" { return None; }
            let ValueVariant::Data(bytes) = field.value() else { return None };
            std::str::from_utf8(bytes).ok()
        };
        let entries = |key: &str| {
            let idx = reference(0, key)?;
            if class(idx)? != "NSArray" { return None; }
            let (marker, refs) = values(idx)?.split_first()?;
            if marker.key(a.keys()) != "NSInlinedValue"
                || !matches!(marker.value(), ValueVariant::Bool(true)) {
                return None;
            }
            refs.iter().map(|field| match field.value() {
                &ValueVariant::ObjectRef(id) if field.key(a.keys()) == "UINibEncoderEmptyKey" => Some(id),
                _ => None,
            }).collect::<Option<Vec<u32>>>()
        };
        if !entries("UINibTopLevelObjectsKey")?.contains(&view) { return Some(false); }
        let mut found = false;
        for link in entries("UINibConnectionsKey")? {
            if class(link)? != "UIRuntimeOutletConnection" { continue; }
            if string(reference(link, "UILabel")?)? != "view" { continue; }
            let owner = reference(link, "UISource")?;
            if class(owner)? != "UIProxyObject" ||
                string(reference(owner, "UIProxiedObjectIdentifier")?)? != "IBFilesOwner" {
                continue;
            }
            if found || reference(link, "UIDestination")? != view { return Some(false); }
            found = true;
        }
        Some(found)
    }
    check(archive, view).unwrap_or(false)
}

#[test]
fn phase28_binary_nib_only_accepts_unique_files_owner_root_view() {
    use ValueVariant::{Bool, Data, ObjectRef as Ref};
    let fixture = |root, destination, owner: &[u8], label: &[u8], duplicate: bool| {
        let mut links = vec![(2, Bool(true)), (3, Ref(3))];
        if duplicate { links.push((3, Ref(3))); }
        let graph = [
            (0, vec![(0, Ref(1)), (1, Ref(2))]),
            (1, vec![(2, Bool(true)), (3, Ref(root))]),
            (1, links),
            (2, vec![(4, Ref(4)), (5, Ref(5)), (6, Ref(destination))]),
            (3, vec![(7, Data(label.to_vec()))]),
            (4, vec![(8, Ref(6))]),
            (3, vec![(7, Data(owner.to_vec()))]),
            (5, vec![]),
            (5, vec![]),
        ];
        let mut objects = vec![];
        let mut values = vec![];
        for (class, fields) in graph {
            objects.push(nibarchive::Object::new(class, values.len() as _, fields.len() as _));
            values.extend(fields.into_iter().map(|(k, v)| Value::new(k,v)));
        }
        NIBArchive::new_unchecked(
            objects,
            ["UINibTopLevelObjectsKey", "UINibConnectionsKey", "NSInlinedValue",
             "UINibEncoderEmptyKey", "UILabel", "UISource", "UIDestination",
             "NS.bytes", "UIProxiedObjectIdentifier"].into_iter().map(String::from).collect(),
            values,
            ["NSObject", "NSArray", "UIRuntimeOutletConnection", "NSString",
             "UIProxyObject", "UIClassSwapper"].into_iter()
                .map(|n| nibarchive::ClassName::new(n.into(), vec![])).collect(),
        )
    };
    let owner = b"IBFilesOwner";
    let ok = fixture(7,7,owner,b"view",false);
    assert!(binary_owner_view(&ok, 7));
    assert!(!binary_owner_view(&ok, 8));
    assert!(!binary_owner_view(&fixture(8,7,owner,b"view",false), 7));
    assert!(!binary_owner_view(&fixture(7,8,owner,b"view",false), 7));
    assert!(!binary_owner_view(&fixture(7,7,b"IBFirstResponder",b"view",false), 7));
    assert!(!binary_owner_view(&fixture(7,7,owner,b"overlay",false), 7));
    assert!(!binary_owner_view(&fixture(7,7,owner,b"view",true), 7));
}
