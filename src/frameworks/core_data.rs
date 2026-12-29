/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! The Core Data framework.
//!
//! Class identity and public string constants are modeled. This is enough for inherited
//! NSObject allocation to behave correctly while keeping every unsupported
//! persistence operation visible instead of pretending that a store exists.

use crate::dyld::{ConstantExports, HostConstant, HostDylib};
use crate::objc::{objc_classes, ClassExports};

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

const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation NSPersistentStoreCoordinator: NSObject
@end

@implementation NSManagedObject: NSObject
@end

@implementation NSManagedObjectModel: NSObject
@end

};

#[cfg(test)]
mod tests {
    use crate::objc::{id, msg_class, release};
    use crate::Environment;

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
