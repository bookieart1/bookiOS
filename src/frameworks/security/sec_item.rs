/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! A small, guest-local subset of iOS Keychain Services.

use crate::dyld::{export_c_func, ConstantExports, FunctionExports, HostConstant};
use crate::frameworks::foundation::ns_string;
use crate::frameworks::foundation::NSUInteger;
use crate::fs::{GuestPath, GuestPathBuf};
use crate::mem::{ConstVoidPtr, MutPtr};
use crate::objc::{id, msg, msg_class, nil, retain, Class};
use crate::Environment;
use serde::{Deserialize, Serialize};

type OSStatus = i32;

const ERR_SEC_SUCCESS: OSStatus = 0;
const ERR_SEC_PARAM: OSStatus = -50;
const ERR_SEC_DUPLICATE_ITEM: OSStatus = -25299;
const ERR_SEC_ITEM_NOT_FOUND: OSStatus = -25300;
const ERR_SEC_UNIMPLEMENTED: OSStatus = -4;

const STORE_SCHEMA: u32 = 1;
const STORE_PREFIX: &str = ".touchHLE-keychain-k1-";
const STORE_SUFFIX: &str = ".binary.plist";

const K_SEC_ATTR_ACCESS_GROUP: &str = "agrp";
const K_SEC_ATTR_ACCESSIBLE: &str = "pdmn";
const K_SEC_ATTR_ACCESSIBLE_AFTER_FIRST_UNLOCK_THIS_DEVICE_ONLY: &str = "cku";
const K_SEC_ATTR_ACCESSIBLE_ALWAYS: &str = "dk";
const K_SEC_ATTR_ACCOUNT: &str = "acct";
const K_SEC_ATTR_APPLICATION_LABEL: &str = "klbl";
const K_SEC_ATTR_AUTHENTICATION_TYPE: &str = "atyp";
const K_SEC_ATTR_AUTHENTICATION_TYPE_DEFAULT: &str = "dflt";
const K_SEC_ATTR_GENERIC: &str = "gena";
const K_SEC_ATTR_IS_INVISIBLE: &str = "invi";
const K_SEC_ATTR_LABEL: &str = "labl";
const K_SEC_ATTR_SECURITY_DOMAIN: &str = "sdmn";
const K_SEC_ATTR_SERVER: &str = "srvr";
const K_SEC_ATTR_SERVICE: &str = "svce";
const K_SEC_ATTR_TYPE: &str = "type";
const K_SEC_CLASS: &str = "class";
const K_SEC_CLASS_CERTIFICATE: &str = "cert";
const K_SEC_CLASS_GENERIC_PASSWORD: &str = "genp";
const K_SEC_CLASS_IDENTITY: &str = "idnt";
const K_SEC_CLASS_INTERNET_PASSWORD: &str = "inet";
const K_SEC_CLASS_KEY: &str = "keys";
const K_SEC_MATCH_LIMIT: &str = "m_Limit";
const K_SEC_MATCH_LIMIT_ALL: &str = "m_LimitAll";
const K_SEC_MATCH_LIMIT_ONE: &str = "m_LimitOne";
const K_SEC_RETURN_ATTRIBUTES: &str = "r_Attributes";
const K_SEC_RETURN_REF: &str = "r_Ref";
const K_SEC_RETURN_PERSISTENT_REF: &str = "r_PersistentRef";
const K_SEC_RETURN_DATA: &str = "r_Data";
const K_SEC_VALUE_DATA: &str = "v_Data";

pub const CONSTANTS: ConstantExports = &[
    (
        "_kSecAttrAccessGroup",
        HostConstant::NSString(K_SEC_ATTR_ACCESS_GROUP),
    ),
    (
        "_kSecAttrAccessible",
        HostConstant::NSString(K_SEC_ATTR_ACCESSIBLE),
    ),
    (
        "_kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly",
        HostConstant::NSString(K_SEC_ATTR_ACCESSIBLE_AFTER_FIRST_UNLOCK_THIS_DEVICE_ONLY),
    ),
    (
        "_kSecAttrAccessibleAlways",
        HostConstant::NSString(K_SEC_ATTR_ACCESSIBLE_ALWAYS),
    ),
    ("_kSecAttrAccount", HostConstant::NSString(K_SEC_ATTR_ACCOUNT)),
    (
        "_kSecAttrApplicationLabel",
        HostConstant::NSString(K_SEC_ATTR_APPLICATION_LABEL),
    ),
    (
        "_kSecAttrAuthenticationType",
        HostConstant::NSString(K_SEC_ATTR_AUTHENTICATION_TYPE),
    ),
    (
        "_kSecAttrAuthenticationTypeDefault",
        HostConstant::NSString(K_SEC_ATTR_AUTHENTICATION_TYPE_DEFAULT),
    ),
    ("_kSecAttrDescription", HostConstant::NSString("desc")),
    ("_kSecAttrGeneric", HostConstant::NSString(K_SEC_ATTR_GENERIC)),
    (
        "_kSecAttrIsInvisible",
        HostConstant::NSString(K_SEC_ATTR_IS_INVISIBLE),
    ),
    ("_kSecAttrLabel", HostConstant::NSString(K_SEC_ATTR_LABEL)),
    (
        "_kSecAttrSecurityDomain",
        HostConstant::NSString(K_SEC_ATTR_SECURITY_DOMAIN),
    ),
    ("_kSecAttrServer", HostConstant::NSString(K_SEC_ATTR_SERVER)),
    ("_kSecAttrService", HostConstant::NSString(K_SEC_ATTR_SERVICE)),
    ("_kSecAttrType", HostConstant::NSString(K_SEC_ATTR_TYPE)),
    // Security/SecItemConstants.c. Clients build attribute dictionaries even
    // when the operation itself is unsupported. Keep key queries fail-closed.
    ("_kSecAttrApplicationTag", HostConstant::NSString("atag")),
    ("_kSecAttrKeyType", HostConstant::NSString(K_SEC_ATTR_TYPE)),
    ("_kSecAttrKeyTypeRSA", HostConstant::NSString("42")),
    ("_kSecClass", HostConstant::NSString(K_SEC_CLASS)),
    (
        "_kSecClassCertificate",
        HostConstant::NSString(K_SEC_CLASS_CERTIFICATE),
    ),
    (
        "_kSecClassGenericPassword",
        HostConstant::NSString(K_SEC_CLASS_GENERIC_PASSWORD),
    ),
    (
        "_kSecClassIdentity",
        HostConstant::NSString(K_SEC_CLASS_IDENTITY),
    ),
    (
        "_kSecClassInternetPassword",
        HostConstant::NSString(K_SEC_CLASS_INTERNET_PASSWORD),
    ),
    ("_kSecClassKey", HostConstant::NSString(K_SEC_CLASS_KEY)),
    ("_kSecMatchLimit", HostConstant::NSString(K_SEC_MATCH_LIMIT)),
    (
        "_kSecMatchLimitAll",
        HostConstant::NSString(K_SEC_MATCH_LIMIT_ALL),
    ),
    (
        "_kSecMatchLimitOne",
        HostConstant::NSString(K_SEC_MATCH_LIMIT_ONE),
    ),
    // SecRandom.h defines the default generator token itself as NULL. Exporting
    // the symbol still matters: a missing non-lazy-symbol slot makes clients
    // dereference address zero before they can load that defined NULL value.
    ("_kSecRandomDefault", HostConstant::NullPtr),
    (
        "_kSecReturnAttributes",
        HostConstant::NSString(K_SEC_RETURN_ATTRIBUTES),
    ),
    ("_kSecReturnRef", HostConstant::NSString(K_SEC_RETURN_REF)),
    ("_kSecReturnPersistentRef", HostConstant::NSString(K_SEC_RETURN_PERSISTENT_REF)),
    ("_kSecReturnData", HostConstant::NSString(K_SEC_RETURN_DATA)),
    ("_kSecValueData", HostConstant::NSString(K_SEC_VALUE_DATA)),
];

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(SecItemAdd(_, _)),
    export_c_func!(SecItemCopyMatching(_, _)),
    export_c_func!(SecItemDelete(_)),
];

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(untagged)]
enum InternetPasswordItemType {
    String(String),
    UnsignedInt(u32),
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct InternetPasswordRecord {
    account: Option<String>,
    authentication_type: Option<String>,
    security_domain: Option<String>,
    server: Option<String>,
    item_type: Option<InternetPasswordItemType>,
    value_data: Vec<u8>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct GenericPasswordRecord {
    account: Option<String>,
    service: Option<String>,
    generic: Option<Vec<u8>>,
    value_data: Vec<u8>,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum PasswordClass {
    Internet,
    Generic,
}

#[derive(Debug, Deserialize, Serialize)]
struct StoreFile {
    schema: u32,
    generation: u64,
    records: Vec<InternetPasswordRecord>,
    #[serde(default)]
    generic_password_records: Vec<GenericPasswordRecord>,
}

struct Query {
    class: PasswordClass,
    account: Option<String>,
    authentication_type: Option<String>,
    security_domain: Option<String>,
    server: Option<String>,
    item_type: Option<InternetPasswordItemType>,
    service: Option<String>,
    generic: Option<Vec<u8>>,
    value_data: Option<Vec<u8>>,
    return_data: bool,
    return_attributes: bool,
}

fn k(env: &mut Environment, value: &'static str) -> id {
    ns_string::get_static_str(env, value)
}

fn get(env: &mut Environment, dictionary: id, key: &'static str) -> id {
    let key = k(env, key);
    msg![env; dictionary objectForKey:key]
}

fn is_instance_of(env: &mut Environment, object: id, class_name: &'static str) -> bool {
    if object == nil {
        return false;
    }
    let class: Class = match class_name {
        "NSDictionary" => msg_class![env; NSDictionary class],
        "NSString" => msg_class![env; NSString class],
        "NSNumber" => msg_class![env; NSNumber class],
        "NSData" => msg_class![env; NSData class],
        _ => unreachable!(),
    };
    msg![env; object isKindOfClass:class]
}

fn optional_string(
    env: &mut Environment,
    dictionary: id,
    key: &'static str,
) -> Result<Option<String>, OSStatus> {
    let object = get(env, dictionary, key);
    if object == nil {
        return Ok(None);
    }
    if !is_instance_of(env, object, "NSString") {
        return Err(ERR_SEC_PARAM);
    }
    Ok(Some(ns_string::to_rust_string(env, object).into_owned()))
}

fn optional_data(
    env: &mut Environment,
    dictionary: id,
    key: &'static str,
) -> Result<Option<Vec<u8>>, OSStatus> {
    let object = get(env, dictionary, key);
    if object == nil {
        return Ok(None);
    }
    if !is_instance_of(env, object, "NSData") {
        return Err(ERR_SEC_PARAM);
    }
    let length: NSUInteger = msg![env; object length];
    if length == 0 {
        return Ok(Some(Vec::new()));
    }
    let bytes: ConstVoidPtr = msg![env; object bytes];
    if bytes.is_null() {
        return Err(ERR_SEC_PARAM);
    }
    Ok(Some(env.mem.bytes_at(bytes.cast(), length).to_vec()))
}

fn optional_item_type(
    env: &mut Environment,
    dictionary: id,
) -> Result<Option<InternetPasswordItemType>, OSStatus> {
    let object = get(env, dictionary, K_SEC_ATTR_TYPE);
    if object == nil {
        return Ok(None);
    }
    if is_instance_of(env, object, "NSString") {
        return Ok(Some(InternetPasswordItemType::String(
            ns_string::to_rust_string(env, object).into_owned(),
        )));
    }
    if is_instance_of(env, object, "NSNumber") {
        let value: u32 = msg![env; object unsignedIntValue];
        return Ok(Some(InternetPasswordItemType::UnsignedInt(value)));
    }
    Err(ERR_SEC_PARAM)
}

fn parse_query(env: &mut Environment, dictionary: id) -> Result<Query, OSStatus> {
    if !is_instance_of(env, dictionary, "NSDictionary") {
        return Err(ERR_SEC_PARAM);
    }

    let class = get(env, dictionary, K_SEC_CLASS);
    if class == nil || !is_instance_of(env, class, "NSString") {
        return Err(ERR_SEC_PARAM);
    }
    let internet_password = k(env, K_SEC_CLASS_INTERNET_PASSWORD);
    let generic_password = k(env, K_SEC_CLASS_GENERIC_PASSWORD);
    let internet_matches: bool = msg![env; class isEqual:internet_password];
    let generic_matches: bool = msg![env; class isEqual:generic_password];
    let class = if internet_matches {
        PasswordClass::Internet
    } else if generic_matches {
        PasswordClass::Generic
    } else {
        return Err(ERR_SEC_UNIMPLEMENTED);
    };

    let match_limit = get(env, dictionary, K_SEC_MATCH_LIMIT);
    if match_limit != nil {
        if !is_instance_of(env, match_limit, "NSString") {
            return Err(ERR_SEC_PARAM);
        }
        let one = k(env, K_SEC_MATCH_LIMIT_ONE);
        let is_one: bool = msg![env; match_limit isEqual:one];
        if !is_one {
            return Err(ERR_SEC_UNIMPLEMENTED);
        }
    }

    fn flag(env: &mut Environment, dictionary: id, key: &'static str) -> Result<bool, OSStatus> {
        let object = get(env, dictionary, key);
        if object == nil {
            return Ok(false);
        }
        if !is_instance_of(env, object, "NSNumber") {
            return Err(ERR_SEC_PARAM);
        }
        Ok(msg![env; object boolValue])
    }

    // This backend only supplies attributes and data, never opaque references.
    if flag(env, dictionary, K_SEC_RETURN_REF)? || flag(env, dictionary, K_SEC_RETURN_PERSISTENT_REF)? {
        return Err(ERR_SEC_UNIMPLEMENTED);
    }
    Ok(Query {
        class,
        account: optional_string(env, dictionary, K_SEC_ATTR_ACCOUNT)?,
        authentication_type: optional_string(env, dictionary, K_SEC_ATTR_AUTHENTICATION_TYPE)?,
        security_domain: optional_string(env, dictionary, K_SEC_ATTR_SECURITY_DOMAIN)?,
        server: optional_string(env, dictionary, K_SEC_ATTR_SERVER)?,
        item_type: optional_item_type(env, dictionary)?,
        service: optional_string(env, dictionary, K_SEC_ATTR_SERVICE)?,
        generic: optional_data(env, dictionary, K_SEC_ATTR_GENERIC)?,
        value_data: optional_data(env, dictionary, K_SEC_VALUE_DATA)?,
        return_data: flag(env, dictionary, K_SEC_RETURN_DATA)?,
        return_attributes: flag(env, dictionary, K_SEC_RETURN_ATTRIBUTES)?,
    })
}

fn record_matches(record: &InternetPasswordRecord, query: &Query) -> bool {
    query.account.as_ref().is_none_or(|value| record.account.as_ref() == Some(value))
        && query
            .authentication_type
            .as_ref()
            .is_none_or(|value| record.authentication_type.as_ref() == Some(value))
        && query
            .security_domain
            .as_ref()
            .is_none_or(|value| record.security_domain.as_ref() == Some(value))
        && query.server.as_ref().is_none_or(|value| record.server.as_ref() == Some(value))
        && query
            .item_type
            .as_ref()
            .is_none_or(|value| record.item_type.as_ref() == Some(value))
}

fn record_identity_matches(a: &InternetPasswordRecord, b: &InternetPasswordRecord) -> bool {
    a.account == b.account
        && a.authentication_type == b.authentication_type
        && a.security_domain == b.security_domain
        && a.server == b.server
        && a.item_type == b.item_type
}

fn generic_record_matches(record: &GenericPasswordRecord, query: &Query) -> bool {
    query.account.as_ref().is_none_or(|value| record.account.as_ref() == Some(value))
        && query.service.as_ref().is_none_or(|value| record.service.as_ref() == Some(value))
        && query.generic.as_ref().is_none_or(|value| record.generic.as_ref() == Some(value))
}

fn generic_record_identity_matches(a: &GenericPasswordRecord, b: &GenericPasswordRecord) -> bool {
    a.account == b.account && a.service == b.service && a.generic == b.generic
}

fn store_directory(env: &Environment) -> GuestPathBuf {
    env.fs.home_directory().join("Library").join("Preferences")
}

fn generation_from_name(name: &str) -> Option<u64> {
    let number = name.strip_prefix(STORE_PREFIX)?.strip_suffix(STORE_SUFFIX)?;
    u64::from_str_radix(number, 16).ok()
}

fn store_path(directory: &GuestPath, generation: u64) -> GuestPathBuf {
    directory.join(format!(
        "{STORE_PREFIX}{generation:016x}{STORE_SUFFIX}"
    ))
}

fn load_store(env: &Environment) -> StoreFile {
    let directory = store_directory(env);
    let newest = env
        .fs
        .enumerate(&directory)
        .ok()
        .and_then(|names| names.filter_map(generation_from_name).max());
    let Some(generation) = newest else {
        return StoreFile {
            schema: STORE_SCHEMA,
            generation: 0,
            records: Vec::new(),
            generic_password_records: Vec::new(),
        };
    };
    let path = store_path(&directory, generation);
    let Ok(bytes) = env.fs.read(&path) else {
        return StoreFile {
            schema: STORE_SCHEMA,
            generation: 0,
            records: Vec::new(),
            generic_password_records: Vec::new(),
        };
    };
    match plist::from_bytes::<StoreFile>(&bytes) {
        Ok(store) if store.schema == STORE_SCHEMA && store.generation == generation => store,
        _ => StoreFile {
            schema: STORE_SCHEMA,
            generation: 0,
            records: Vec::new(),
            generic_password_records: Vec::new(),
        },
    }
}

fn save_store(env: &mut Environment, store: &mut StoreFile) -> Result<(), OSStatus> {
    let directory = store_directory(env);
    env.fs
        .create_dir_all(&directory)
        .map_err(|_| ERR_SEC_PARAM)?;
    let old_generation = store.generation;
    store.generation = old_generation.checked_add(1).ok_or(ERR_SEC_PARAM)?;
    let mut bytes = Vec::new();
    if plist::to_writer_binary(&mut bytes, store).is_err() {
        store.generation = old_generation;
        return Err(ERR_SEC_PARAM);
    }
    let final_path = store_path(&directory, store.generation);
    let temporary_path = directory.join(format!(
        "{STORE_PREFIX}{:016x}.tmp",
        store.generation
    ));
    if env.fs.write(&temporary_path, &bytes).is_err()
        || env.fs.rename(&temporary_path, &final_path).is_err()
    {
        let _ = env.fs.remove(&temporary_path);
        store.generation = old_generation;
        return Err(ERR_SEC_PARAM);
    }
    if old_generation != 0 {
        let _ = env.fs.remove(store_path(&directory, old_generation));
    }
    Ok(())
}

fn SecItemAdd(env: &mut Environment, attributes: id, result: MutPtr<id>) -> OSStatus {
    if !result.is_null() {
        env.mem.write(result, nil);
        return ERR_SEC_PARAM;
    }
    let query = match parse_query(env, attributes) {
        Ok(query) => query,
        Err(status) => return status,
    };
    let Some(value_data) = query.value_data else {
        return ERR_SEC_PARAM;
    };
    let mut store = load_store(env);
    match query.class {
        PasswordClass::Internet => {
            let record = InternetPasswordRecord {
                account: query.account,
                authentication_type: query.authentication_type,
                security_domain: query.security_domain,
                server: query.server,
                item_type: query.item_type,
                value_data,
            };
            if store.records.iter().any(|existing| record_identity_matches(existing, &record)) {
                return ERR_SEC_DUPLICATE_ITEM;
            }
            store.records.push(record);
        }
        PasswordClass::Generic => {
            let record = GenericPasswordRecord {
                account: query.account,
                service: query.service,
                generic: query.generic,
                value_data,
            };
            if store.generic_password_records.iter().any(|existing| {
                generic_record_identity_matches(existing, &record)
            }) {
                return ERR_SEC_DUPLICATE_ITEM;
            }
            store.generic_password_records.push(record);
        }
    }
    match save_store(env, &mut store) {
        Ok(()) => ERR_SEC_SUCCESS,
        Err(status) => status,
    }
}

fn data_object(env: &mut Environment, value_data: &[u8]) -> id {
    let length: NSUInteger = value_data.len().try_into().unwrap();
    let bytes = if length == 0 {
        ConstVoidPtr::null()
    } else {
        let guest_bytes = env.mem.alloc(length);
        env.mem
            .bytes_at_mut(guest_bytes.cast(), length)
            .copy_from_slice(value_data);
        guest_bytes.cast_const()
    };
    let data: id = msg_class![env; NSData dataWithBytes:bytes length:length];
    if length != 0 {
        env.mem.free(bytes.cast_mut());
    }
    data
}

// Single-result lookups return a dictionary when attributes were requested.
// Include only fields actually stored by this guest, never query controls.
// https://developer.apple.com/documentation/security/item-return-result-keys
enum Match<'a> {
    Internet(&'a InternetPasswordRecord),
    Generic(&'a GenericPasswordRecord),
}

impl Match<'_> {
    fn data(&self) -> &[u8] {
        match self {
            Self::Internet(r) => &r.value_data,
            Self::Generic(r) => &r.value_data,
        }
    }

    fn copy_attributes(&self, env: &mut Environment, with_data: bool) -> id {
        use crate::objc::release;
        fn put(env: &mut Environment, dict: id, name: &'static str, value: id) {
            let key = k(env, name);
            () = msg![env; dict setObject:value forKey:key];
        }
        fn string(env: &mut Environment, dict: id, name: &'static str, value: Option<&str>) {
            if let Some(text) = value {
                let field = ns_string::from_rust_string(env, text.to_owned());
                put(env, dict, name, field);
                crate::objc::release(env, field);
            }
        }
        let dict: id = msg_class![env; NSMutableDictionary new];
        let class = match self {
            Self::Generic(r) => {
                string(env, dict, K_SEC_ATTR_ACCOUNT, r.account.as_deref());
                string(env, dict, K_SEC_ATTR_SERVICE, r.service.as_deref());
                if let Some(bytes) = &r.generic {
                    let field = data_object(env, bytes);
                    put(env, dict, K_SEC_ATTR_GENERIC, field);
                }
                K_SEC_CLASS_GENERIC_PASSWORD
            }
            Self::Internet(r) => {
                string(env, dict, K_SEC_ATTR_ACCOUNT, r.account.as_deref());
                string(env, dict, K_SEC_ATTR_SERVER, r.server.as_deref());
                string(env, dict, K_SEC_ATTR_SECURITY_DOMAIN, r.security_domain.as_deref());
                string(env, dict, K_SEC_ATTR_AUTHENTICATION_TYPE, r.authentication_type.as_deref());
                match &r.item_type {
                    Some(InternetPasswordItemType::String(t)) => {
                        string(env, dict, K_SEC_ATTR_TYPE, Some(t));
                    }
                    Some(InternetPasswordItemType::UnsignedInt(n)) => {
                        let n = *n;
                        let number: id = msg_class![env; NSNumber numberWithUnsignedInt:n];
                        put(env, dict, K_SEC_ATTR_TYPE, number);
                    }
                    None => {}
                }
                K_SEC_CLASS_INTERNET_PASSWORD
            }
        };
        let class = k(env, class);
        put(env, dict, K_SEC_CLASS, class);
        if with_data {
            let data = data_object(env, self.data());
            put(env, dict, K_SEC_VALUE_DATA, data);
        }
        let result: id = msg![env; dict copy];
        release(env, dict);
        result
    }
}

fn SecItemCopyMatching(
    env: &mut Environment,
    query_dictionary: id,
    result: MutPtr<id>,
) -> OSStatus {
    if !result.is_null() {
        env.mem.write(result, nil);
    }
    let query = match parse_query(env, query_dictionary) {
        Ok(query) => query,
        Err(status) => return status,
    };
    if !(query.return_data || query.return_attributes) || result.is_null() || query.value_data.is_some() {
        return ERR_SEC_PARAM;
    }
    let store = load_store(env);
    let found = match query.class {
        PasswordClass::Internet => store.records.iter()
            .find(|record| record_matches(record, &query))
            .map(Match::Internet),
        PasswordClass::Generic => store.generic_password_records.iter()
            .find(|record| generic_record_matches(record, &query))
            .map(Match::Generic),
    };
    let Some(found) = found else {
        return ERR_SEC_ITEM_NOT_FOUND;
    };
    let object = if query.return_attributes {
        found.copy_attributes(env, query.return_data)
    } else {
        let data = data_object(env, found.data());
        retain(env, data);
        data
    };
    env.mem.write(result, object);
    ERR_SEC_SUCCESS
}

fn SecItemDelete(env: &mut Environment, query_dictionary: id) -> OSStatus {
    let query = match parse_query(env, query_dictionary) {
        Ok(query) => query,
        Err(status) => return status,
    };
    if query.return_data || query.value_data.is_some() {
        return ERR_SEC_PARAM;
    }
    let mut store = load_store(env);
    let removed = match query.class {
        PasswordClass::Internet => {
            let original_len = store.records.len();
            store.records.retain(|record| !record_matches(record, &query));
            store.records.len() != original_len
        }
        PasswordClass::Generic => {
            let original_len = store.generic_password_records.len();
            store.generic_password_records.retain(|record| !generic_record_matches(record, &query));
            store.generic_password_records.len() != original_len
        }
    };
    if !removed {
        return ERR_SEC_ITEM_NOT_FOUND;
    }
    match save_store(env, &mut store) {
        Ok(()) => ERR_SEC_SUCCESS,
        Err(status) => status,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::Fs;
    use crate::objc::{msg, msg_class, release};
    use std::path::Path;

    const OPENFEINT_ITEM_TYPE_OAUT: u32 = 0x6f61_7574;

    fn test_root(label: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "idared-keychain-k1-{label}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ))
    }

    fn env_for(root: &Path) -> Environment {
        std::fs::create_dir_all(root).unwrap();
        let mut env = Environment::new_fake_for_test_with_thread();
        *env.fs = Fs::new_fake_fs_with_writable_host_root(root);
        env.bundle.set_fake_identity_for_test();
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;
        env
    }

    fn query(env: &mut Environment, account: &str, server: &str, data: Option<&[u8]>) -> id {
        let dictionary: id = msg_class![env; NSMutableDictionary new];
        let class_key = k(env, K_SEC_CLASS);
        let class_value = k(env, K_SEC_CLASS_INTERNET_PASSWORD);
        let account_key = k(env, K_SEC_ATTR_ACCOUNT);
        let account_value = ns_string::from_rust_string(env, account.to_owned());
        let server_key = k(env, K_SEC_ATTR_SERVER);
        let server_value = ns_string::from_rust_string(env, server.to_owned());
        () = msg![env; dictionary setObject:class_value forKey:class_key];
        () = msg![env; dictionary setObject:account_value forKey:account_key];
        () = msg![env; dictionary setObject:server_value forKey:server_key];
        if let Some(data) = data {
            let length: NSUInteger = data.len().try_into().unwrap();
            let bytes = env.mem.alloc(length);
            env.mem
                .bytes_at_mut(bytes.cast(), length)
                .copy_from_slice(data);
            let const_bytes = bytes.cast_const();
            let value: id = msg_class![env; NSData dataWithBytes:const_bytes length:length];
            env.mem.free(bytes);
            let data_key = k(env, K_SEC_VALUE_DATA);
            () = msg![env; dictionary setObject:value forKey:data_key];
        }
        dictionary
    }

    fn request_data(env: &mut Environment, dictionary: id) {
        let return_key = k(env, K_SEC_RETURN_DATA);
        let yes: id = msg_class![env; NSNumber numberWithBool:true];
        let limit_key = k(env, K_SEC_MATCH_LIMIT);
        let limit_one = k(env, K_SEC_MATCH_LIMIT_ONE);
        () = msg![env; dictionary setObject:yes forKey:return_key];
        () = msg![env; dictionary setObject:limit_one forKey:limit_key];
    }

    fn exact_wrapper_query(
        env: &mut Environment,
        account: &str,
        data: Option<&[u8]>,
    ) -> id {
        let dictionary: id = msg_class![env; NSMutableDictionary new];
        let entries = [
            (K_SEC_CLASS, k(env, K_SEC_CLASS_INTERNET_PASSWORD)),
            (
                K_SEC_ATTR_ACCOUNT,
                ns_string::from_rust_string(env, account.to_owned()),
            ),
            (
                K_SEC_ATTR_SECURITY_DOMAIN,
                ns_string::from_rust_string(env, "api.openfeint.com".to_owned()),
            ),
            (
                K_SEC_ATTR_SERVER,
                ns_string::from_rust_string(env, "openfeint.com".to_owned()),
            ),
            (
                K_SEC_ATTR_AUTHENTICATION_TYPE,
                k(env, K_SEC_ATTR_AUTHENTICATION_TYPE_DEFAULT),
            ),
        ];
        for (key, value) in entries {
            let key = k(env, key);
            () = msg![env; dictionary setObject:value forKey:key];
        }
        let item_type_key = k(env, K_SEC_ATTR_TYPE);
        let item_type: id =
            msg_class![env; NSNumber numberWithUnsignedInt:OPENFEINT_ITEM_TYPE_OAUT];
        () = msg![env; dictionary setObject:item_type forKey:item_type_key];
        if let Some(data) = data {
            let length: NSUInteger = data.len().try_into().unwrap();
            let bytes = env.mem.alloc(length);
            env.mem
                .bytes_at_mut(bytes.cast(), length)
                .copy_from_slice(data);
            let const_bytes = bytes.cast_const();
            let value: id = msg_class![env; NSData dataWithBytes:const_bytes length:length];
            env.mem.free(bytes);
            let data_key = k(env, K_SEC_VALUE_DATA);
            () = msg![env; dictionary setObject:value forKey:data_key];
        }
        dictionary
    }

    fn exact_wrapper_delete_query(env: &mut Environment, account: &str) -> id {
        let dictionary: id = msg_class![env; NSMutableDictionary new];
        let entries = [
            (K_SEC_CLASS, k(env, K_SEC_CLASS_INTERNET_PASSWORD)),
            (
                K_SEC_ATTR_ACCOUNT,
                ns_string::from_rust_string(env, account.to_owned()),
            ),
            (
                K_SEC_ATTR_SECURITY_DOMAIN,
                ns_string::from_rust_string(env, "api.openfeint.com".to_owned()),
            ),
            (
                K_SEC_ATTR_SERVER,
                ns_string::from_rust_string(env, "openfeint.com".to_owned()),
            ),
        ];
        for (key, value) in entries {
            let key = k(env, key);
            () = msg![env; dictionary setObject:value forKey:key];
        }
        dictionary
    }

    fn empty_dictionary(env: &mut Environment) -> id {
        msg_class![env; NSMutableDictionary new]
    }

    fn set_object(env: &mut Environment, dictionary: id, object: id, key: id) {
        () = msg![env; dictionary setObject:object forKey:key];
    }

    fn copied_bytes(env: &mut Environment, data: id) -> Vec<u8> {
        let length: NSUInteger = msg![env; data length];
        if length == 0 {
            return Vec::new();
        }
        let bytes: ConstVoidPtr = msg![env; data bytes];
        env.mem.bytes_at(bytes.cast(), length).to_vec()
    }

    fn generic_password_query(
        env: &mut Environment,
        account: &str,
        service: &str,
        value: Option<&[u8]>,
    ) -> id {
        let dictionary = empty_dictionary(env);
        let class_key = k(env, K_SEC_CLASS);
        let class_value = k(env, K_SEC_CLASS_GENERIC_PASSWORD);
        set_object(env, dictionary, class_value, class_key);
        let account_key = k(env, K_SEC_ATTR_ACCOUNT);
        let account_value = ns_string::from_rust_string(env, account.to_owned());
        set_object(env, dictionary, account_value, account_key);
        let service_key = k(env, K_SEC_ATTR_SERVICE);
        let service_value = ns_string::from_rust_string(env, service.to_owned());
        set_object(env, dictionary, service_value, service_key);
        if let Some(value) = value {
            let length = value.len() as u32;
            let bytes = env.mem.alloc(length);
            env.mem.bytes_at_mut(bytes.cast(), length).copy_from_slice(value);
            let const_bytes = bytes.cast_const();
            let data: id = msg_class![env; NSData dataWithBytes:const_bytes length:length];
            env.mem.free(bytes.cast());
            let value_key = k(env, K_SEC_VALUE_DATA);
            set_object(env, dictionary, data, value_key);
        }
        dictionary
    }

    #[test]
    fn phase28_item_result_shape_follows_both_flags_and_survives_drain() {
        let root = test_root("mixed-results");
        let env = &mut env_for(&root);
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let add = generic_password_query(env, "unit", "test", Some(b"a\0b"));
        assert_eq!(SecItemAdd(env, add, MutPtr::null()), ERR_SEC_SUCCESS);
        let find = generic_password_query(env, "unit", "test", None);
        let key = k(env, K_SEC_RETURN_ATTRIBUTES);
        let wrong = k(env, "invalid");
        set_object(env, find, wrong, key);
        let result = env.mem.alloc_and_write(wrong);
        assert_eq!(SecItemCopyMatching(env, find, result), ERR_SEC_PARAM);
        assert_eq!(env.mem.read(result), nil);
        let yes: id = msg_class![env; NSNumber numberWithBool:true];
        for name in [K_SEC_RETURN_REF, K_SEC_RETURN_PERSISTENT_REF] {
            let query = generic_password_query(env, "unit", "test", None);
            let reference = k(env, name);
            set_object(env, query, yes, reference);
            assert_eq!(SecItemCopyMatching(env, query, result), ERR_SEC_UNIMPLEMENTED);
            assert_eq!(env.mem.read(result), nil);
        }
        set_object(env, find, yes, key);
        assert_eq!(SecItemCopyMatching(env, find, result), ERR_SEC_SUCCESS);
        let attrs = env.mem.read(result);
        assert_eq!(get(env, attrs, K_SEC_VALUE_DATA), nil);
        assert_eq!(get(env, attrs, K_SEC_RETURN_ATTRIBUTES), nil);
        assert_eq!(optional_string(env, attrs, K_SEC_ATTR_SERVICE).unwrap().as_deref(), Some("test"));
        release(env, attrs);
        request_data(env, find);
        assert_eq!(SecItemCopyMatching(env, find, result), ERR_SEC_SUCCESS);
        let combined = env.mem.read(result);
        let add_web = query(env, "internet", "test.invalid", Some(b"web"));
        assert_eq!(SecItemAdd(env, add_web, MutPtr::null()), ERR_SEC_SUCCESS);
        let web = query(env, "internet", "test.invalid", None);
        request_data(env, web);
        set_object(env, web, yes, key);
        assert_eq!(SecItemCopyMatching(env, web, result), ERR_SEC_SUCCESS);
        let web_result = env.mem.read(result);
        for value in [find, add, add_web, web, pool] {
            release(env, value);
        }
        let key = k(env, K_SEC_VALUE_DATA);
        let bytes: id = msg![env; combined valueForKey:key];
        assert_eq!(copied_bytes(env, bytes), b"a\0b");
        assert_eq!(optional_string(env, web_result, K_SEC_ATTR_SERVER).unwrap().as_deref(), Some("test.invalid"));
        let payload = get(env, web_result, K_SEC_VALUE_DATA);
        assert_ne!(payload, nil);
        assert_eq!(copied_bytes(env, payload), b"web");
        release(env, combined);
        release(env, web_result);
        env.mem.free(result.cast());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn development_255_parapanic_generic_password_status_and_crud_contract() {
        let root = test_root("generic-password");
        let mut env = env_for(&root);
        let find = generic_password_query(&mut env, "device", "parapanic", None);
        request_data(&mut env, find);
        let result = env.mem.alloc_and_write(nil);
        assert_eq!(
            SecItemCopyMatching(&mut env, find, result),
            ERR_SEC_ITEM_NOT_FOUND
        );
        assert_eq!(env.mem.read(result), nil);

        let add = generic_password_query(&mut env, "device", "parapanic", Some(b"payload"));
        assert_eq!(SecItemAdd(&mut env, add, MutPtr::null()), ERR_SEC_SUCCESS);
        assert_eq!(SecItemCopyMatching(&mut env, find, result), ERR_SEC_SUCCESS);
        let returned = env.mem.read(result);
        assert_eq!(copied_bytes(&mut env, returned), b"payload");
        release(&mut env, returned);
        let delete = generic_password_query(&mut env, "device", "parapanic", None);
        assert_eq!(SecItemDelete(&mut env, delete), ERR_SEC_SUCCESS);
        env.mem.free(result.cast());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn phase28_key_query_symbols_are_available_without_key_storage() {
        constants_and_exports_cover_observed_keychain_surfaces();
        for (symbol, expected) in [
            ("_kSecAttrApplicationTag", "atag"),
            ("_kSecAttrKeyType", "type"),
            ("_kSecAttrKeyTypeRSA", "42"),
            ("_kSecReturnRef", "r_Ref"),
            ("_kSecReturnPersistentRef", "r_PersistentRef"),
        ] {
            assert!(CONSTANTS.iter().any(|(name, value)| {
                *name == symbol && matches!(value, HostConstant::NSString(s) if *s == expected)
            }));
        }
    }

    #[test]
    fn constants_and_exports_cover_observed_keychain_surfaces() {
        assert_eq!(CONSTANTS.len(), 34);
        let names: Vec<_> = CONSTANTS.iter().map(|(name, _)| *name).collect();
        for required in [
            "_kSecAttrAccessGroup",
            "_kSecAttrAccessible",
            "_kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly",
            "_kSecAttrAccessibleAlways",
            "_kSecAttrAccount",
            "_kSecAttrApplicationLabel",
            "_kSecAttrApplicationTag",
            "_kSecAttrKeyType",
            "_kSecAttrKeyTypeRSA",
            "_kSecAttrAuthenticationType",
            "_kSecAttrAuthenticationTypeDefault",
            "_kSecAttrDescription",
            "_kSecAttrGeneric",
            "_kSecAttrIsInvisible",
            "_kSecAttrLabel",
            "_kSecAttrSecurityDomain",
            "_kSecAttrServer",
            "_kSecAttrService",
            "_kSecAttrType",
            "_kSecClass",
            "_kSecClassCertificate",
            "_kSecClassGenericPassword",
            "_kSecClassIdentity",
            "_kSecClassInternetPassword",
            "_kSecClassKey",
            "_kSecMatchLimit",
            "_kSecMatchLimitAll",
            "_kSecMatchLimitOne",
            "_kSecRandomDefault",
            "_kSecReturnAttributes",
            "_kSecReturnData",
            "_kSecValueData",
        ] {
            assert!(names.contains(&required));
        }
        assert_eq!(FUNCTIONS.len(), 3);
    }

    #[test]
    fn exact_mpoauth_wrapper_shape_contract() {
        let root = test_root("exact-wrapper-red-green");
        let mut env = env_for(&root);
        let add = exact_wrapper_query(&mut env, "oauth-token", Some(b"value-1"));
        let add_status = SecItemAdd(&mut env, add, MutPtr::null());
        println!("K1_CQ2_EXACT_ADD_STATUS={add_status}");
        assert_eq!(add_status, ERR_SEC_SUCCESS);
        assert_eq!(
            SecItemAdd(&mut env, add, MutPtr::null()),
            ERR_SEC_DUPLICATE_ITEM
        );

        let find = exact_wrapper_query(&mut env, "oauth-token", None);
        request_data(&mut env, find);
        let result = env.mem.alloc_and_write(nil);
        assert_eq!(
            SecItemCopyMatching(&mut env, find, result),
            ERR_SEC_SUCCESS
        );
        let returned = env.mem.read(result);
        assert_ne!(returned, nil);
        assert_eq!(copied_bytes(&mut env, returned), b"value-1");
        release(&mut env, returned);
        env.mem.free(result.cast());

        let delete = exact_wrapper_delete_query(&mut env, "oauth-token");
        assert_eq!(SecItemDelete(&mut env, delete), ERR_SEC_SUCCESS);
        let result = env.mem.alloc_and_write(nil);
        assert_eq!(
            SecItemCopyMatching(&mut env, find, result),
            ERR_SEC_ITEM_NOT_FOUND
        );
        assert_eq!(env.mem.read(result), nil);
        env.mem.free(result.cast());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn add_find_duplicate_delete_and_status_contract() {
        let root = test_root("crud");
        let mut env = env_for(&root);
        let add = query(&mut env, "player", "api.openfeint.com", Some(b"token-1"));
        assert_eq!(SecItemAdd(&mut env, add, MutPtr::null()), ERR_SEC_SUCCESS);
        assert_eq!(
            SecItemAdd(&mut env, add, MutPtr::null()),
            ERR_SEC_DUPLICATE_ITEM
        );

        let find = query(&mut env, "player", "api.openfeint.com", None);
        request_data(&mut env, find);
        let result = env.mem.alloc_and_write(nil);
        assert_eq!(
            SecItemCopyMatching(&mut env, find, result),
            ERR_SEC_SUCCESS
        );
        let returned = env.mem.read(result);
        assert_ne!(returned, nil);
        assert_eq!(copied_bytes(&mut env, returned), b"token-1");
        release(&mut env, returned);
        env.mem.free(result.cast());

        let delete = query(&mut env, "player", "api.openfeint.com", None);
        assert_eq!(SecItemDelete(&mut env, delete), ERR_SEC_SUCCESS);
        assert_eq!(SecItemDelete(&mut env, delete), ERR_SEC_ITEM_NOT_FOUND);
        let result = env.mem.alloc_and_write(nil);
        assert_eq!(
            SecItemCopyMatching(&mut env, find, result),
            ERR_SEC_ITEM_NOT_FOUND
        );
        assert_eq!(env.mem.read(result), nil);
        env.mem.free(result.cast());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn records_persist_across_environments_and_are_container_isolated() {
        let root_a = test_root("persist-a");
        let root_b = test_root("persist-b");
        {
            let mut env = env_for(&root_a);
            let add = exact_wrapper_query(&mut env, "persistent-token", Some(b"saved"));
            assert_eq!(SecItemAdd(&mut env, add, MutPtr::null()), ERR_SEC_SUCCESS);
        }
        {
            let mut env = env_for(&root_a);
            let find = exact_wrapper_query(&mut env, "persistent-token", None);
            request_data(&mut env, find);
            let result = env.mem.alloc_and_write(nil);
            assert_eq!(
                SecItemCopyMatching(&mut env, find, result),
                ERR_SEC_SUCCESS
            );
            let returned = env.mem.read(result);
            assert_eq!(copied_bytes(&mut env, returned), b"saved");
            release(&mut env, returned);
            env.mem.free(result.cast());
        }
        {
            let mut env = env_for(&root_b);
            let find = exact_wrapper_query(&mut env, "persistent-token", None);
            request_data(&mut env, find);
            let result = env.mem.alloc_and_write(nil);
            assert_eq!(
                SecItemCopyMatching(&mut env, find, result),
                ERR_SEC_ITEM_NOT_FOUND
            );
            assert_eq!(env.mem.read(result), nil);
            env.mem.free(result.cast());
        }
        std::fs::remove_dir_all(root_a).unwrap();
        std::fs::remove_dir_all(root_b).unwrap();
    }

    #[test]
    fn schema_one_string_item_type_remains_readable_while_numeric_stays_typed() {
        #[derive(Serialize)]
        struct LegacyInternetPasswordRecord {
            account: Option<String>,
            authentication_type: Option<String>,
            security_domain: Option<String>,
            server: Option<String>,
            item_type: Option<String>,
            value_data: Vec<u8>,
        }

        #[derive(Serialize)]
        struct LegacyStoreFile {
            schema: u32,
            generation: u64,
            records: Vec<LegacyInternetPasswordRecord>,
        }

        let legacy = LegacyStoreFile {
            schema: STORE_SCHEMA,
            generation: 1,
            records: vec![LegacyInternetPasswordRecord {
                account: Some("legacy".to_owned()),
                authentication_type: None,
                security_domain: None,
                server: Some("openfeint.com".to_owned()),
                item_type: Some("legacy-type".to_owned()),
                value_data: b"legacy-value".to_vec(),
            }],
        };
        let mut legacy_bytes = Vec::new();
        plist::to_writer_binary(&mut legacy_bytes, &legacy).unwrap();
        let decoded: StoreFile = plist::from_bytes(&legacy_bytes).unwrap();
        assert_eq!(decoded.schema, STORE_SCHEMA);
        assert_eq!(decoded.records.len(), 1);
        assert_eq!(
            decoded.records[0].item_type,
            Some(InternetPasswordItemType::String(
                "legacy-type".to_owned()
            ))
        );

        let typed = StoreFile {
            schema: STORE_SCHEMA,
            generation: 2,
            records: vec![InternetPasswordRecord {
                account: Some("typed".to_owned()),
                authentication_type: None,
                security_domain: None,
                server: Some("openfeint.com".to_owned()),
                item_type: Some(InternetPasswordItemType::UnsignedInt(
                    OPENFEINT_ITEM_TYPE_OAUT,
                )),
                value_data: b"typed-value".to_vec(),
            }],
            generic_password_records: Vec::new(),
        };
        let mut typed_bytes = Vec::new();
        plist::to_writer_binary(&mut typed_bytes, &typed).unwrap();
        let typed_decoded: StoreFile = plist::from_bytes(&typed_bytes).unwrap();
        assert_eq!(typed_decoded.records, typed.records);
    }

    #[test]
    fn exact_wrapper_pointer_and_item_type_rejections_remain_bounded() {
        let root = test_root("exact-pointer-type-rejections");
        let mut env = env_for(&root);
        let add = exact_wrapper_query(&mut env, "pointer-test", Some(b"value"));
        let sentinel = k(&mut env, "sentinel");
        let result = env.mem.alloc_and_write(sentinel);
        assert_eq!(SecItemAdd(&mut env, add, result), ERR_SEC_PARAM);
        assert_eq!(env.mem.read(result), nil);
        env.mem.free(result.cast());

        let wrong_type = exact_wrapper_query(&mut env, "wrong-type", Some(b"value"));
        let item_type_key = k(&mut env, K_SEC_ATTR_TYPE);
        let null_bytes = ConstVoidPtr::null();
        let zero_length: NSUInteger = 0;
        let not_a_number: id = {
            let env = &mut env;
            msg_class![env; NSData dataWithBytes:null_bytes length:zero_length]
        };
        set_object(&mut env, wrong_type, not_a_number, item_type_key);
        assert_eq!(
            SecItemAdd(&mut env, wrong_type, MutPtr::null()),
            ERR_SEC_PARAM
        );

        let find = exact_wrapper_query(&mut env, "pointer-test", None);
        request_data(&mut env, find);
        assert_eq!(
            SecItemCopyMatching(&mut env, find, MutPtr::null()),
            ERR_SEC_PARAM
        );
        let directory = store_directory(&env);
        if let Ok(mut entries) = env.fs.enumerate(directory) {
            assert!(entries.all(|name| generation_from_name(name).is_none()));
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn malformed_and_out_of_scope_queries_fail_without_writing() {
        let root = test_root("invalid");
        let mut env = env_for(&root);
        assert_eq!(SecItemAdd(&mut env, nil, MutPtr::null()), ERR_SEC_PARAM);
        let dictionary = empty_dictionary(&mut env);
        let class_key = k(&mut env, K_SEC_CLASS);
        let unsupported = ns_string::from_rust_string(&mut env, "cert".to_owned());
        set_object(&mut env, dictionary, unsupported, class_key);
        assert_eq!(
            SecItemAdd(&mut env, dictionary, MutPtr::null()),
            ERR_SEC_UNIMPLEMENTED
        );
        let directory = store_directory(&env);
        if let Ok(mut entries) = env.fs.enumerate(directory) {
            assert!(entries.all(|name| generation_from_name(name).is_none()));
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn bounded_internet_password_contract_is_independent_of_openfeint_rollback() {
        let root = test_root("reversal");
        let mut env = env_for(&root);
        env.options.openfeint_compatibility_profile =
            crate::options::OpenFeintCompatibilityProfile::Baseline;
        let add = exact_wrapper_query(&mut env, "profile-off", Some(b"secret"));
        assert_eq!(
            SecItemAdd(&mut env, add, MutPtr::null()),
            ERR_SEC_SUCCESS
        );
        let query = exact_wrapper_query(&mut env, "profile-off", None);
        request_data(&mut env, query);
        let output = env.mem.alloc_and_write(nil);
        assert_eq!(SecItemCopyMatching(&mut env, query, output), ERR_SEC_SUCCESS);
        let returned = env.mem.read(output);
        release(&mut env, returned);
        env.mem.free(output.cast());
        std::fs::remove_dir_all(root).unwrap();
    }
}
