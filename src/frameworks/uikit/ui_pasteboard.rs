/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `UIPasteboard`.

use crate::dyld::HostConstant;
use crate::frameworks::foundation::{ns_string, NSInteger, NSUInteger};
use crate::objc::{
    id, msg, msg_class, nil, objc_classes, release, retain, ClassExports, HostObject, NSZonePtr,
};
use std::collections::HashMap;

const UIPASTEBOARD_NAME_GENERAL: &str = "com.apple.UIKit.pboard.general";
const UIPASTEBOARD_NAME_FIND: &str = "com.apple.UIKit.pboard.find";

pub const CONSTANTS: &[(&str, HostConstant)] = &[
    (
        "_UIPasteboardNameGeneral",
        HostConstant::NSString(UIPASTEBOARD_NAME_GENERAL),
    ),
    (
        "_UIPasteboardNameFind",
        HostConstant::NSString(UIPASTEBOARD_NAME_FIND),
    ),
];

#[derive(Default)]
pub struct State {
    named: HashMap<String, id>,
    unique_counter: u64,
}

#[derive(Debug)]
struct PasteboardHostObject {
    name: id,
    string: id,
    // The single-item setters replace the whole item.
    item: Option<(String, id, bool)>,
    persistent: bool,
    change_count: NSUInteger,
}
impl HostObject for PasteboardHostObject {}

fn text_type(key: &str) -> bool {
    matches!(key, "public.text" | "public.plain-text" | "public.utf8-plain-text")
}

// Transfer both owned references before releasing the previous item.
// A guest release can re-enter this board. No host clipboard is involved.
fn replace_item(env: &mut crate::Environment, board: id, string: id, item: Option<(String, id, bool)>) {
    let host = env.objc.borrow_mut::<PasteboardHostObject>(board);
    let previous = std::mem::replace(&mut host.item, item);
    let old = std::mem::replace(&mut host.string, string);
    host.change_count = host.change_count.wrapping_add(1);
    release(env, old);
    if let Some((_, object, _)) = previous { release(env, object); }
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation UIPasteboard: NSObject

+ (id)allocWithZone:(NSZonePtr)_zone {
    env.objc.alloc_object(
        this,
        Box::new(PasteboardHostObject {
            name: nil,
            string: nil,
            item: None,
            persistent: false,
            change_count: 0,
        }),
        &mut env.mem,
    )
}

+ (id)pasteboardWithName:(id)name create:(bool)create {
    if name == nil {
        return nil;
    }
    let key = ns_string::to_rust_string(env, name).into_owned();
    if let Some(&pasteboard) = env.framework_state.uikit.ui_pasteboard.named.get(&key) {
        return pasteboard;
    }
    if !create {
        return nil;
    }

    let pasteboard: id = msg![env; this alloc];
    let pasteboard: id = msg![env; pasteboard initWithName:name];
    // The registry owns the allocation. Callers receive a non-owning,
    // singleton-style reference, as they do on iPhone OS.
    env.framework_state
        .uikit
        .ui_pasteboard
        .named
        .insert(key, pasteboard);
    pasteboard
}

+ (id)generalPasteboard {
    let name = ns_string::get_static_str(env, UIPASTEBOARD_NAME_GENERAL);
    let pasteboard: id = msg![env; this pasteboardWithName:name create:true];
    env.objc.borrow_mut::<PasteboardHostObject>(pasteboard).persistent = true;
    pasteboard
}

+ (id)pasteboardWithUniqueName {
    let counter = env.framework_state.uikit.ui_pasteboard.unique_counter;
    env.framework_state.uikit.ui_pasteboard.unique_counter = counter.wrapping_add(1);
    let name = ns_string::from_rust_string(env, format!("com.touchHLE.pboard.{counter}"));
    let pasteboard: id = msg![env; this pasteboardWithName:name create:true];
    release(env, name);
    pasteboard
}

+ (())removePasteboardWithName:(id)name {
    if name == nil {
        return;
    }
    let key = ns_string::to_rust_string(env, name).into_owned();
    if let Some(pasteboard) = env.framework_state.uikit.ui_pasteboard.named.remove(&key) {
        release(env, pasteboard);
    }
}

- (id)initWithName:(id)name {
    retain(env, name);
    env.objc.borrow_mut::<PasteboardHostObject>(this).name = name;
    this
}

- (id)name {
    env.objc.borrow::<PasteboardHostObject>(this).name
}

- (bool)isPersistent {
    env.objc.borrow::<PasteboardHostObject>(this).persistent
}

- (())setPersistent:(bool)persistent {
    env.objc.borrow_mut::<PasteboardHostObject>(this).persistent = persistent;
}

- (NSInteger)changeCount {
    env.objc.borrow::<PasteboardHostObject>(this).change_count as NSInteger
}

- (id)string {
    env.objc.borrow::<PasteboardHostObject>(this).string
}

- (())setString:(id)string {
    let copy: id = msg![env; string copy];
    replace_item(env, this, copy, None);
}

- (id)strings {
    let string = env.objc.borrow::<PasteboardHostObject>(this).string;
    if string == nil {
        nil
    } else {
        msg_class![env; NSArray arrayWithObject:string]
    }
}

- (())setStrings:(id)strings {
    let count: NSUInteger = if strings == nil { 0 } else { msg![env; strings count] };
    let first: id = if count == 0 { nil } else { msg![env; strings objectAtIndex:0u32] };
    () = msg![env; this setString:first];
}

- (id)dataForPasteboardType:(id)pasteboard_type {
    if pasteboard_type == nil {
        return nil;
    }
    let key = ns_string::to_rust_string(env, pasteboard_type).into_owned();
    let host = env.objc.borrow::<PasteboardHostObject>(this);
    if let Some((ty, value, true)) = &host.item {
        if *ty == key { return *value; }
    }
    let text = host.string;
    if text != nil && text_type(&key) {
        let encoding = ns_string::NSUTF8StringEncoding;
        return msg![env; text dataUsingEncoding:encoding];
    }
    nil
}

- (id)valueForPasteboardType:(id)pasteboard_type {
    if pasteboard_type == nil { return nil; }
    let key = ns_string::to_rust_string(env, pasteboard_type).into_owned();
    let host = env.objc.borrow::<PasteboardHostObject>(this);
    if host.string != nil && text_type(&key) { return host.string; }
    host.item.as_ref().filter(|(ty, _, _)| *ty == key).map_or(nil, |(_, value, _)| *value)
}

- (())setValue:(id)value forPasteboardType:(id)pasteboard_type {
    if pasteboard_type == nil || value == nil { return; }
    let key = ns_string::to_rust_string(env, pasteboard_type).into_owned();
    let string_class: id = msg_class![env; NSString class];
    let is_string: bool = msg![env; value isKindOfClass:string_class];
    if text_type(&key) {
        if is_string { () = msg![env; this setString:value]; }
        return;
    }
    let data_class: id = msg_class![env; NSData class];
    let binary: bool = msg![env; value isKindOfClass:data_class];
    let object: id = if is_string || binary { msg![env; value copy] } else { retain(env, value) };
    replace_item(env, this, nil, Some((key, object, binary)));
}

- (())setData:(id)data forPasteboardType:(id)pasteboard_type {
    if pasteboard_type == nil || data == nil { return; }
    let key = ns_string::to_rust_string(env, pasteboard_type).into_owned();
    let snapshot: id = msg![env; data copy];
    let string = if key == "public.utf8-plain-text" {
        let bytes = crate::frameworks::foundation::ns_data::to_rust_slice(env, snapshot);
        let decoded = std::str::from_utf8(bytes).ok().map(str::to_owned);
        decoded.map_or(nil, |s| ns_string::from_rust_string(env, s))
    } else { nil };
    replace_item(env, this, string, Some((key, snapshot, true)));
}

- (bool)containsPasteboardTypes:(id)pasteboard_types {
    if pasteboard_types == nil {
        return false;
    }
    let count: NSUInteger = msg![env; pasteboard_types count];
    for index in 0..count {
        let pasteboard_type: id = msg![env; pasteboard_types objectAtIndex:index];
        if pasteboard_type == nil {
            continue;
        }
        let key = ns_string::to_rust_string(env, pasteboard_type).into_owned();
        let host = env.objc.borrow::<PasteboardHostObject>(this);
        if host.item.as_ref().is_some_and(|(ty, _, _)| ty == &key) {
            return true;
        }
        if host.string != nil && text_type(&key)
        {
            return true;
        }
    }
    false
}

- (())dealloc {
    let (name, string, data) = {
        let host = env.objc.borrow_mut::<PasteboardHostObject>(this);
        (host.name, host.string, host.item.take())
    };
    if name != nil {
        release(env, name);
    }
    if string != nil {
        release(env, string);
    }
    if let Some((_, value, _)) = data {
        release(env, value);
    }
    env.objc.dealloc_object(this, &mut env.mem)
}

@end

};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Environment;

    #[test]
    fn named_pasteboards_obey_create_identity_and_string_state() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let name = ns_string::from_rust_string(env, "test.board".to_owned());
        let missing: id = msg_class![env; UIPasteboard pasteboardWithName:name create:false];
        assert_eq!(missing, nil);
        let created: id = msg_class![env; UIPasteboard pasteboardWithName:name create:true];
        let found: id = msg_class![env; UIPasteboard pasteboardWithName:name create:false];
        assert_eq!(created, found);

        let value = ns_string::from_rust_string(env, "hello".to_owned());
        () = msg![env; created setString:value];
        let actual: id = msg![env; found string];
        assert_eq!(ns_string::to_rust_string(env, actual), "hello");
        let change_count: NSInteger = msg![env; found changeCount];
        assert_eq!(change_count, 1);

        () = msg_class![env; UIPasteboard removePasteboardWithName:name];
        let missing_again: id = msg_class![env; UIPasteboard pasteboardWithName:name create:false];
        assert_eq!(missing_again, nil);
        release(env, value);
        release(env, name);
    }

    #[test]
    fn typed_data_round_trips_and_increments_change_count() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let board: id = msg_class![env; UIPasteboard pasteboardWithUniqueName];
        let data: id = msg_class![env; NSData data];
        let pasteboard_type = ns_string::from_rust_string(env, "com.example.test".to_owned());
        () = msg![env; board setData:data forPasteboardType:pasteboard_type];
        let actual: id = msg![env; board dataForPasteboardType:pasteboard_type];
        assert_eq!(actual, data);
        let value: id = msg![env; board valueForPasteboardType:pasteboard_type];
        assert_eq!(value, data);
        let change_count: NSInteger = msg![env; board changeCount];
        assert_eq!(change_count, 1);
        release(env, pasteboard_type);
    }

    #[test]
    fn contains_pasteboard_types_matches_typed_and_string_values() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let board: id = msg_class![env; UIPasteboard pasteboardWithUniqueName];
        let value = ns_string::from_rust_string(env, "hello".to_owned());
        () = msg![env; board setString:value];
        let text_type = ns_string::from_rust_string(env, "public.utf8-plain-text".to_owned());
        let types: id = msg_class![env; NSArray arrayWithObject:text_type];
        assert!(msg![env; board containsPasteboardTypes:types]);
        release(env, text_type);
        release(env, value);
    }
}
