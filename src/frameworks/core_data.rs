/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! The Core Data framework.
//!
//! Programmatically constructed model metadata. Unsupported persistent stores
//! fail explicitly so clients can take their store-unavailable path.

use crate::dyld::{ConstantExports, HostConstant, HostDylib};
use crate::frameworks::foundation::{ns_error::NSCocoaErrorDomain, ns_string};
use crate::mem::MutPtr;
use crate::objc::{id, msg, msg_class, nil, objc_classes, release, retain, ClassExports, HostObject, NSZonePtr};
use crate::Environment;
use std::collections::HashMap;

#[derive(Default)]
struct Model {
    entities: id,
    localization: id,
    configurations: HashMap<String, id>,
}
impl HostObject for Model {}

#[derive(Default)]
struct Entity {
    name: id,
    class_name: id,
    properties: id,
}
impl HostObject for Entity {}

#[derive(Default)]
struct Property {
    name: id,
    optional: bool,
    indexed: bool,
    attribute_type: u32,
    default_value: id,
}
impl HostObject for Property {}

#[derive(Default)]
struct Coordinator {
    model: id,
}
impl HostObject for Coordinator {}

fn set_copy(env: &mut Environment, object: id, value: id,
            field: impl FnOnce(&mut Environment, id) -> &mut id) {
    let copy: id = msg![env; value copy];
    let old = std::mem::replace(field(env, object), copy);
    release(env, old);
}

pub const DYLIB: HostDylib = HostDylib {
    path: "/System/Library/Frameworks/CoreData.framework/CoreData",
    aliases: &[],
    class_exports: &[CLASSES],
    constant_exports: &[CONSTANTS],
    function_exports: &[],
};

const CONSTANTS: ConstantExports = &[
    ("_NSSQLiteStoreType", HostConstant::NSString("SQLite")),
    ("_NSBinaryStoreType", HostConstant::NSString("Binary")),
    ("_NSInMemoryStoreType", HostConstant::NSString("InMemory")),
    (
        "_NSInferMappingModelAutomaticallyOption",
        HostConstant::NSString("NSInferMappingModelAutomaticallyOption"),
    ),
    (
        "_NSMigratePersistentStoresAutomaticallyOption",
        HostConstant::NSString("NSMigratePersistentStoresAutomaticallyOption"),
    ),
    (
        "_NSManagedObjectContextDidSaveNotification",
        HostConstant::NSString("NSManagedObjectContextDidSaveNotification"),
    ),
];

// Read metadata only. Never instantiate classes named by an archive or claim
// that a persistent store was opened. Validate references before allocating.
struct ModelEntry<'a> {
    name: &'a str,
    class: &'a str,
    properties: Vec<(&'a str, Option<u32>, bool, Option<&'a plist::Value>)>,
}

fn compiled_entries(root: &plist::Value) -> Option<Vec<ModelEntry<'_>>> {
    let fields = root.as_dictionary()?;
    let objects = fields.get("$objects")?.as_array()?;
    let lookup = |v: &plist::Value| {
        let index = usize::try_from(v.as_uid()?.get()).ok()?;
        if index == 0 { return None; } // Keyed archive's null object.
        objects.get(index)
    };
    let class = |d: &plist::Dictionary| lookup(d.get("$class")?)?.as_dictionary()?.get("$classname")?.as_string();
    let values = |v: &plist::Value| lookup(v)?.as_dictionary()?.get("NS.objects")?.as_array();
    let model = lookup(fields.get("$top")?.as_dictionary()?.get("root")?)?.as_dictionary()?;
    if class(model)? != "NSManagedObjectModel" { return None; }
    let mut entries = Vec::new();
    let mut remaining = objects.len();
    for item in values(model.get("NSEntities")?)? {
        remaining = remaining.checked_sub(1)?;
        let entity = lookup(item)?.as_dictionary()?;
        if class(entity)? != "NSEntityDescription" { return None; }
        let name = lookup(entity.get("NSEntityName")?)?.as_string()?;
        let managed = lookup(entity.get("NSClassNameForEntity")?)?.as_string()?;
        let mut properties = Vec::new();
        for item in values(entity.get("NSProperties")?)? {
            remaining = remaining.checked_sub(1)?;
            let prop = lookup(item)?.as_dictionary()?;
            let key = lookup(prop.get("NSPropertyName")?)?.as_string()?;
            let kind = match class(prop)? {
                "NSAttributeDescription" => Some(u32::try_from(prop.get("NSAttributeType")?.as_unsigned_integer()?).ok()?),
                "NSRelationshipDescription" => None,
                _ => return None,
            };
            let default = match prop.get("NSDefaultValue") {
                Some(v) if v.as_uid()?.get() != 0 => Some(lookup(v)?),
                _ => None,
            };
            properties.push((key, kind, prop.get("NSIsOptional").and_then(plist::Value::as_boolean).unwrap_or(false), default));
        }
        entries.push(ModelEntry { name, class: managed, properties });
    }
    Some(entries)
}

fn read_model(env: &mut Environment, url: id) -> Option<plist::Value> {
    use crate::frameworks::foundation::ns_url;
    let local: bool = msg![env; url isFileURL];
    if !local { return None; }
    let path = ns_url::to_rust_path(env, url);
    let load = |p: &crate::fs::GuestPath| {
        let size = env.fs.size(p).ok()?;
        if !(1..=16777216).contains(&size) { return None; }
        plist::Value::from_reader(std::io::Cursor::new(env.fs.read(p).ok()?)).ok()
    };
    if !env.fs.is_dir(&path) { return load(&path); }
    let info = load(&path.join("VersionInfo.plist"))?;
    let name = info.as_dictionary()?.get("NSManagedObjectModel_CurrentVersionName")?.as_string()?;
    load(&path.join(model_filename(name)?))
}

fn model_filename(name: &str) -> Option<String> {
    if matches!(name, "" | "." | "..") || name.contains(['/', '\\', '\0']) { return None; }
    Some(format!("{name}.mom"))
}

fn materialize_entities(env: &mut Environment, entries: Vec<ModelEntry<'_>>) -> id {
    use crate::frameworks::foundation::ns_array;
    let mut entities = Vec::new();
    for entry in entries {
        let entity: id = msg_class![env; NSEntityDescription new];
        let state = Entity {
            name: ns_string::from_rust_string(env, entry.name.to_owned()),
            class_name: ns_string::from_rust_string(env, entry.class.to_owned()),
            properties: nil,
        };
        *env.objc.borrow_mut::<Entity>(entity) = state;
        let mut properties = Vec::new();
        for (key, kind, optional, default) in entry.properties {
            let prop: id = if kind.is_some() { msg_class![env; NSAttributeDescription new] }
                else { msg_class![env; NSRelationshipDescription new] };
            let default_value = match default {
                Some(plist::Value::String(s)) => ns_string::from_rust_string(env, s.clone()),
                Some(v) => {
                    let n: id = if let Some(b) = v.as_boolean() { msg_class![env; NSNumber numberWithBool:b] }
                        else if let Some(i) = v.as_signed_integer() { msg_class![env; NSNumber numberWithLongLong:i] }
                        else if let Some(x) = v.as_real() { msg_class![env; NSNumber numberWithDouble:x] }
                        else { nil };
                    retain(env, n);
                    n
                }
                None => nil,
            };
            let name = ns_string::from_rust_string(env, key.to_owned());
            *env.objc.borrow_mut::<Property>(prop) = Property { name, default_value, optional,
                attribute_type: kind.unwrap_or_default(), ..Default::default() };
            properties.push(prop);
        }
        let array = ns_array::from_vec(env, properties);
        env.objc.borrow_mut::<Entity>(entity).properties = array;
        entities.push(entity);
    }
    ns_array::from_vec(env, entities)
}

const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation NSPersistentStoreCoordinator: NSObject
+ (id)allocWithZone:(NSZonePtr)_zone {
    env.objc.alloc_object(this, Box::<Coordinator>::default(), &mut env.mem)
}
- (id)initWithManagedObjectModel:(id)model {
    retain(env, model);
    env.objc.borrow_mut::<Coordinator>(this).model = model;
    this
}
- (id)managedObjectModel {
    env.objc.borrow::<Coordinator>(this).model
}
- (id)persistentStores {
    // No store type can be opened yet.
    msg_class![env; NSArray array]
}
- (id)addPersistentStoreWithType:(id)_kind configuration:(id)_config URL:(id)_url options:(id)_options error:(MutPtr<id>)error {
    log!("Core Data persistent stores are not implemented");
    if !error.is_null() {
        let domain = ns_string::get_static_str(env, NSCocoaErrorDomain);
        // NSPersistentStoreUnsupportedTypeError
        let failure: id = msg_class![env; NSError errorWithDomain:domain code:134000i32 userInfo:nil];
        env.mem.write(error, failure);
    }
    nil
}
- (())dealloc {
    let model = env.objc.borrow::<Coordinator>(this).model;
    release(env, model);
    env.objc.dealloc_object(this, &mut env.mem)
}
@end

@implementation NSManagedObject: NSObject
@end

@implementation NSManagedObjectModel: NSObject
+ (id)allocWithZone:(NSZonePtr)_zone {
    env.objc.alloc_object(this, Box::<Model>::default(), &mut env.mem)
}
- (id)initWithContentsOfURL:(id)url {
    let archive = read_model(env, url);
    let Some(entries) = archive.as_ref().and_then(compiled_entries) else {
        log!("Unavailable or unsupported compiled Core Data model");
        release(env, this);
        return nil;
    };
    log!("Core Data model metadata: {} entities", entries.len());
    let array = materialize_entities(env, entries);
    env.objc.borrow_mut::<Model>(this).entities = array;
    this
}
- (())setEntities:(id)entities {
    set_copy(env, this, entities, |env, obj| &mut env.objc.borrow_mut::<Model>(obj).entities);
}
- (id)entities {
    env.objc.borrow::<Model>(this).entities
}
- (())setLocalizationDictionary:(id)dictionary {
    set_copy(env, this, dictionary, |env, obj| &mut env.objc.borrow_mut::<Model>(obj).localization);
}
- (id)localizationDictionary {
    env.objc.borrow::<Model>(this).localization
}
- (())setEntities:(id)entities forConfiguration:(id)config {
    if config == nil {
        () = msg![env; this setEntities:entities];
        return;
    }
    let key = ns_string::to_rust_string(env, config).into_owned();
    let copy: id = msg![env; entities copy];
    let configs = &mut env.objc.borrow_mut::<Model>(this).configurations;
    let old = if copy == nil { configs.remove(&key) } else { configs.insert(key, copy) };
    if let Some(old) = old { release(env, old); }
}
- (id)entitiesForConfiguration:(id)config {
    if config == nil { return env.objc.borrow::<Model>(this).entities; }
    let key = ns_string::to_rust_string(env, config);
    env.objc.borrow::<Model>(this).configurations.get(key.as_ref()).copied().unwrap_or(nil)
}
- (())dealloc {
    let state = std::mem::take(env.objc.borrow_mut::<Model>(this));
    release(env, state.entities);
    release(env, state.localization);
    for array in state.configurations.into_values() { release(env, array); }
    env.objc.dealloc_object(this, &mut env.mem)
}
@end

@implementation NSEntityDescription: NSObject
+ (id)allocWithZone:(NSZonePtr)_zone {
    env.objc.alloc_object(this, Box::<Entity>::default(), &mut env.mem)
}
- (())setName:(id)value {
    set_copy(env, this, value, |env, obj| &mut env.objc.borrow_mut::<Entity>(obj).name);
}
- (id)name { env.objc.borrow::<Entity>(this).name }
- (())setManagedObjectClassName:(id)value {
    set_copy(env, this, value, |env, obj| &mut env.objc.borrow_mut::<Entity>(obj).class_name);
}
- (id)managedObjectClassName { env.objc.borrow::<Entity>(this).class_name }
- (())setProperties:(id)value {
    set_copy(env, this, value, |env, obj| &mut env.objc.borrow_mut::<Entity>(obj).properties);
}
- (id)properties { env.objc.borrow::<Entity>(this).properties }
- (())dealloc {
    let state = std::mem::take(env.objc.borrow_mut::<Entity>(this));
    for obj in [state.name, state.class_name, state.properties] { release(env, obj); }
    env.objc.dealloc_object(this, &mut env.mem)
}
@end

@implementation NSPropertyDescription: NSObject
+ (id)allocWithZone:(NSZonePtr)_zone {
    env.objc.alloc_object(this, Box::<Property>::default(), &mut env.mem)
}
- (())setName:(id)value {
    set_copy(env, this, value, |env, obj| &mut env.objc.borrow_mut::<Property>(obj).name);
}
- (id)name { env.objc.borrow::<Property>(this).name }
- (())setOptional:(bool)value { env.objc.borrow_mut::<Property>(this).optional = value; }
- (bool)isOptional { env.objc.borrow::<Property>(this).optional }
- (())setIndexed:(bool)value { env.objc.borrow_mut::<Property>(this).indexed = value; }
- (bool)isIndexed { env.objc.borrow::<Property>(this).indexed }
- (())dealloc {
    let state = std::mem::take(env.objc.borrow_mut::<Property>(this));
    release(env, state.name);
    release(env, state.default_value);
    env.objc.dealloc_object(this, &mut env.mem)
}
@end

@implementation NSRelationshipDescription: NSPropertyDescription
@end

@implementation NSAttributeDescription: NSPropertyDescription
- (())setAttributeType:(u32)value { env.objc.borrow_mut::<Property>(this).attribute_type = value; }
- (u32)attributeType { env.objc.borrow::<Property>(this).attribute_type }
- (())setDefaultValue:(id)value {
    set_copy(env, this, value, |env, obj| &mut env.objc.borrow_mut::<Property>(obj).default_value);
}
- (id)defaultValue { env.objc.borrow::<Property>(this).default_value }
@end

};

#[cfg(test)]
mod tests {
    #[test]
    fn core_data_model_version_is_a_single_component() {
        assert_eq!(super::model_filename("Model 2").as_deref(), Some("Model 2.mom"));
        for name in ["", ".", "..", "../Model", "a\\b", "x\0y"] {
            assert!(super::model_filename(name).is_none());
        }
    }

    #[test]
    fn core_data_compiled_model_checks_class_and_reference() {
        use plist::{Dictionary, Uid, Value};
        let uid = |n| Value::Uid(Uid::new(n));
        let dict = |pairs: Vec<(&str, Value)>| Value::Dictionary(
            pairs.into_iter().map(|(k,v)| (k.to_owned(), v)).collect::<Dictionary>()
        );
        let archive = |class: &str, target| dict(vec![
            ("$top", dict(vec![("root", uid(1))])),
            ("$objects", Value::Array(vec![
                "$null".into(),
                dict(vec![("$class", uid(2)), ("NSEntities", uid(3))]),
                dict(vec![("$classname", "NSManagedObjectModel".into())]),
                dict(vec![("NS.objects", Value::Array(vec![uid(4)]))]),
                dict(vec![("$class", uid(5)), ("NSEntityName", uid(6)),
                          ("NSClassNameForEntity", uid(target)), ("NSProperties", uid(8))]),
                dict(vec![("$classname", class.into())]),
                "Item".into(), "SavedItem".into(),
                dict(vec![("NS.objects", Value::Array(vec![]))]),
            ])),
        ]);
        let valid = archive("NSEntityDescription", 7);
        let entries = super::compiled_entries(&valid).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!((entries[0].name, entries[0].class), ("Item", "SavedItem"));
        for target in [0, 1, 9, u64::MAX] {
            assert!(super::compiled_entries(&archive("NSEntityDescription", target)).is_none());
        }
        assert!(super::compiled_entries(&archive("Other", 7)).is_none());
    }
    use super::{msg, nil, ns_string};
    use crate::objc::{id, msg_class, release};
    use crate::Environment;

    #[test]
    fn core_data_model_copies_collections_and_reports_unsupported_store() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let name = ns_string::get_static_str(env, "Score");
        let attr: id = msg_class![env; NSAttributeDescription new];
        () = msg![env; attr setName:name];
        () = msg![env; attr setAttributeType:200u32];
        () = msg![env; attr setOptional:true];
        () = msg![env; attr setIndexed:true];
        let entity: id = msg_class![env; NSEntityDescription new];
        let props: id = msg_class![env; NSMutableArray arrayWithObject:attr];
        () = msg![env; entity setProperties:props];
        () = msg![env; props removeAllObjects];
        let copied: id = msg![env; entity properties];
        let property: id = msg![env; copied objectAtIndex:0u32];
        let ty: u32 = msg![env; property attributeType];
        let optional: bool = msg![env; property isOptional];
        let indexed: bool = msg![env; property isIndexed];
        assert!(indexed);
        assert_eq!((ty, optional), (200, true));
        let model: id = msg_class![env; NSManagedObjectModel new];
        let dictionary: id = msg_class![env; NSDictionary dictionaryWithObject:name forKey:name];
        () = msg![env; model setLocalizationDictionary:dictionary];
        let localized: id = msg![env; model localizationDictionary];
        let label: id = msg![env; localized objectForKey:name];
        assert_eq!(label, name);
        let all: id = msg_class![env; NSArray arrayWithObject:entity];
        () = msg![env; model setEntities:all forConfiguration:name];
        let subset: id = msg![env; model entitiesForConfiguration:name];
        let first: id = msg![env; subset objectAtIndex:0u32];
        assert_eq!(first, entity);
        let coordinator: id = msg_class![env; NSPersistentStoreCoordinator alloc];
        let coordinator: id = msg![env; coordinator initWithManagedObjectModel:model];
        let error = env.mem.alloc(4).cast::<id>();
        let store: id = msg![env; coordinator addPersistentStoreWithType:name configuration:nil URL:nil options:nil error:error];
        assert_eq!(store, nil);
        let stores: id = msg![env; coordinator persistentStores];
        assert_ne!(stores, nil);
        let count: u32 = msg![env; stores count];
        assert_eq!(count, 0);
        let failure = env.mem.read(error);
        let code: i32 = msg![env; failure code];
        assert_eq!(code, 134000);
        env.mem.free(error.cast());
        for obj in [coordinator, model, entity, attr, pool] { release(env, obj); }
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn persistent_store_coordinator_has_real_class_identity_and_allocation() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let object: id = msg_class![env; NSPersistentStoreCoordinator new];
        assert!(!object.is_null());
        release(env, object);
    }

    #[test]
    fn phase28_core_data_class_and_distinct_migration_keys() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let class: id = msg_class![env; NSManagedObject class];
        assert!(!class.is_null());
        let mut keys = std::collections::HashSet::new();
        for &(symbol, ref value) in super::CONSTANTS {
            if symbol.ends_with("Option") {
                let super::HostConstant::NSString(name) = value else { panic!() };
                assert_eq!(&symbol[1..], *name);
                assert!(keys.insert(*name));
            }
        }
        assert_eq!(keys.len(), 2);
    }

    #[test]
    fn managed_object_model_has_real_class_identity_and_allocation() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let object: id = msg_class![env; NSManagedObjectModel new];
        assert!(!object.is_null());
        release(env, object);
    }
}
