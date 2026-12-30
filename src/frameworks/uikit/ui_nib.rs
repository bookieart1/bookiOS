/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `UINib` and loading of nib files.
//!
//! Resources:
//! - Apple's [Resource Programming Guide](https://developer.apple.com/library/archive/documentation/Cocoa/Conceptual/LoadingResources/CocoaNibs/CocoaNibs.html) is very helpful.
//! - GitHub user 0xced's [reverse-engineering of UIClassSwapper](https://gist.github.com/0xced/45daf79b62ad6a20be1c).

use crate::frameworks::foundation::ns_string::{get_static_str, to_rust_string};
use crate::frameworks::foundation::{ns_string, NSUInteger};
use crate::frameworks::uikit::ui_view::ui_control::UIControlEvents;
use crate::fs::GuestPathBuf;
use crate::mem::ConstVoidPtr;
use crate::objc::{
    autorelease, id, impl_HostObject_with_superclass, msg, msg_class, msg_super, nil, objc_classes,
    release, retain, Class, ClassExports, HostObject,
};
use crate::Environment;

#[derive(Default)]
struct UINibHostObject {
    /// `NSString*`
    nib_name: id,
    /// `NSBundle*`
    bundle: id,
    /// File's Owner
    /// (weak, non-retaining)
    file_owner: id,
}
impl HostObject for UINibHostObject {}

pub(super) fn full_screen_owner(env: &Environment, nib: id) -> bool {
    use super::ui_view_controller::UIViewControllerHostObject;
    env.objc.get_host_object(nib)
        .and_then(|h| h.as_any().downcast_ref::<UINibHostObject>())
        .and_then(|n| env.objc.get_host_object(n.file_owner))
        .and_then(|h| h.as_any().downcast_ref::<UIViewControllerHostObject>())
        .is_some_and(|host| host.archived_full_screen)
}

#[derive(Default)]
struct UIProxyHostObject {
    first_responder: bool,
}
impl HostObject for UIProxyHostObject {}

fn event_target(env: &Environment, destination: id) -> id {
    // Keep placeholders alive in the decoded object graph, but connect a
    // First Responder action through the live responder chain at dispatch.
    if destination != nil && env.objc.get_host_object(destination)
        .and_then(|h| h.as_any().downcast_ref::<UIProxyHostObject>())
        .is_some_and(|proxy| proxy.first_responder)
    {
        nil
    } else {
        destination
    }
}

#[derive(Default)]
struct UIRuntimeConnectionHostObject {
    destination: id,
    label: id,
    source: id,
}
impl HostObject for UIRuntimeConnectionHostObject {}

#[derive(Default)]
struct UIRuntimeEventConnectionHostObject {
    superclass: UIRuntimeConnectionHostObject,
    event_mask: UIControlEvents,
}
impl_HostObject_with_superclass!(UIRuntimeEventConnectionHostObject);

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation UINib: NSObject

+ (id)nibWithNibName:(id)nib_name // NSString *
              bundle:(id)bundle { //NSBundle *
    let bundle: id = if bundle == nil {
        msg_class![env; NSBundle mainBundle]
    } else {
        bundle
    };

    retain(env, nib_name);
    retain(env, bundle);
    let host_object = Box::new(UINibHostObject {
        nib_name,
        bundle,
        file_owner: nil
    });
    let new = env.objc.alloc_object(this, host_object, &mut env.mem);

    autorelease(env, new)
}

- (())dealloc {
    let &UINibHostObject {
        nib_name,
        bundle,
        ..
    } = env.objc.borrow(this);
    release(env, nib_name);
    release(env, bundle);
    env.objc.dealloc_object(this, &mut env.mem)
}

- (id)instantiateWithOwner:(id)owner
                   options:(id)options { // NSDictionary *
    assert!(owner != nil); // TODO
    assert!(options == nil); // TODO

    let bundle = env.objc.borrow::<UINibHostObject>(this).bundle;
    let nib_name = env.objc.borrow::<UINibHostObject>(this).nib_name;
    let type_: id = get_static_str(env, "nib");
    let path: id  = msg![env; bundle pathForResource:nib_name ofType:type_];

    assert!(path != nil);
    assert!(msg![env; path isAbsolutePath]);
    let nib_path = to_rust_string(env, path).to_string();

    assert!(env.objc.borrow::<UINibHostObject>(this).file_owner == nil);
    env.objc.borrow_mut::<UINibHostObject>(this).file_owner = owner;

    let unarchiver = load_nib_file(env, this, GuestPathBuf::from(nib_path)).unwrap();
    let top_level_objects_key = get_static_str(env, "UINibTopLevelObjectsKey");
    let top_level_objects = msg![env; unarchiver decodeObjectForKey:top_level_objects_key];
    release(env, unarchiver);
    env.objc.borrow_mut::<UINibHostObject>(this).file_owner = nil;

    top_level_objects
}

@end

// An undocumented type that nib files reference by name. NSKeyedUnarchiver will
// find and instantiate this class.
@implementation UIProxyObject: NSObject

+ (id)allocWithZone:(crate::objc::NSZonePtr)_zone {
    env.objc.alloc_object(this, Box::<UIProxyHostObject>::default(), &mut env.mem)
}

// NSCoding implementation
- (id)initWithCoder:(id)coder {
    let id_key = get_static_str(env, "UIProxiedObjectIdentifier");
    let id_nss: id = msg![env; coder decodeObjectForKey:id_key];
    let id = to_rust_string(env, id_nss);

    if id == "IBFilesOwner" {
        // The file owner is usually the UIApplication instance.
        // Replacing the proxy with that instance is important so that the
        // "delegate" outlet can be connected between it and the
        // UIApplicationDelegate.
        //
        // TODO: Below implementation could still be "wrong".
        // Other options to consider:
        // - The name "UIProxyObject" implies that it might be intended to
        //   proxy messages to another object, rather than be replaced by it.
        //   Check what iPhone OS does?
        // - If this object is meant to be replaced, it's probably meant to
        //   be done _after_ the call to `initWithCoder:`
        let delegate: id = msg![env; coder delegate];
        // TODO: can this happen?
        assert!(delegate != nil);
        let ui_nib_class: Class = msg_class![env; UINib class];
        let delegate_class: Class = msg![env; delegate class];
        assert!(msg![env; delegate_class isSubclassOfClass:ui_nib_class]);
        let file_owner = env.objc.borrow::<UINibHostObject>(delegate).file_owner;
        assert!(file_owner != nil);
        release(env, this);
        // NSKeyedUnarchiver holds ownership of already instantiated objects
        // and release them on dealloc. But here we replace a proxy object with
        // a file owner! Thus, we must retain it on behalf of the coder.
        retain(env, file_owner);
        file_owner
    } else if id == "IBFirstResponder" {
        env.objc.borrow_mut::<UIProxyHostObject>(this).first_responder = true;
        this
    } else {
        log!("TODO: UIProxyObject replacement for {}, instance {:?} left unreplaced", id, this);
        this
    }
}

@end

// Another undocumented type used by nib files. This one seems to be used to
// instantiate types that don't implement NSCoding (i.e. don't respond to
// initWithCoder:). See the link at the top of this file.
@implementation UIClassSwapper: NSObject

// NSCoding implementation
- (id)initWithCoder:(id)coder {

    let name_key = get_static_str(env, "UIClassName");
    let name_nss: id = msg![env; coder decodeObjectForKey:name_key];
    let name = to_rust_string(env, name_nss);

    let orig_key = get_static_str(env, "UIOriginalClassName");
    let orig_nss: id = msg![env; coder decodeObjectForKey:orig_key];
    let orig = to_rust_string(env, orig_nss);

    let class = env.objc.get_known_class(&name, &mut env.mem);

    let object: id = msg![env; class alloc];
    let object: id = if orig == "UICustomObject" {
        msg![env; object init]
    } else {
        msg![env; object initWithCoder:coder]
    };
    release(env, this);
    // TODO: autorelease the object?
    object
}

@end

// Another undocumented type used by nib files. This one's purpose seems to be
// to connect outlets once all the objects are deserialized.
@implementation UIRuntimeConnection: NSObject

+ (id)alloc {
    let host_object = Box::<UIRuntimeConnectionHostObject>::default();
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

// NSCoding implementation
- (id)initWithCoder:(id)coder {

    let destination_key = get_static_str(env, "UIDestination");
    let destination: id = msg![env; coder decodeObjectForKey: destination_key];

    let label_key = get_static_str(env, "UILabel");
    let label: id = msg![env; coder decodeObjectForKey: label_key];

    let source_key = get_static_str(env, "UISource");
    let source: id = msg![env; coder decodeObjectForKey: source_key];

    retain(env, destination);
    retain(env, source);
    retain(env, label);
    let host_obj = env.objc.borrow_mut::<UIRuntimeConnectionHostObject>(this);
    host_obj.destination = destination;
    host_obj.label = label;
    host_obj.source = source;

    this
}

- (())dealloc {
    let &UIRuntimeConnectionHostObject {
        destination,
        label,
        source
    } = env.objc.borrow(this);
    release(env, destination);
    release(env, label);
    release(env, source);

    env.objc.dealloc_object(this, &mut env.mem)
}

@end

// Another undocumented type referenced by nib files by name.
// Example taken from a nib file:
// 298 => {
//   "$classes" => [
//     0 => "UIRuntimeEventConnection"
//     1 => "UIRuntimeConnection"
//     2 => "NSObject"
//   ]
//   "$classname" => "UIRuntimeEventConnection"
// }
// 299 => {
//   "$class" => <CFKeyedArchiverUID ... [0x1de8cba20]>{value = 298}
//   "UIDestination" => <CFKeyedArchiverUID ... [0x1de8cba20]>{value = 7}
//   "UIEventMask" => 64
//   "UILabel" => <CFKeyedArchiverUID ... [0x1de8cba20]>{value = 300}
//   "UISource" => <CFKeyedArchiverUID ... [0x1de8cba20]>{value = 178}
// }
@implementation UIRuntimeEventConnection: UIRuntimeConnection

+ (id)alloc {
    let host_object = Box::<UIRuntimeEventConnectionHostObject>::default();
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

- (())connect {
    let &UIRuntimeConnectionHostObject {
        destination,
        label,
        source
    } = env.objc.borrow(this);
    let &UIRuntimeEventConnectionHostObject {
        superclass: _,
        event_mask
    } = env.objc.borrow(this);

    // An action name can occur only in the archive, before any class or
    // compiled selector references it. Intern it just like NSSelectorFromString.
    let selector = to_rust_string(env, label).into_owned();
    let action = env.objc.register_host_selector(selector, &mut env.mem);

    let destination = event_target(env, destination);
    () = msg![env; source addTarget:destination action:action forControlEvents:event_mask];
}

// NSCoding implementation
- (id)initWithCoder:(id)coder {
    let this: id = msg_super![env; this initWithCoder: coder];

    let event_mask_key = get_static_str(env, "UIEventMask");
    let event_mask: i32 = msg![env; coder decodeIntForKey: event_mask_key];

    let host_obj = env.objc.borrow_mut::<UIRuntimeEventConnectionHostObject>(this);
    host_obj.event_mask = event_mask as UIControlEvents;

    this
}

@end

// Another undocumented type referenced by nib files by name.
// Example taken from a nib file:
// 29 => {
//   "$classes" => [
//     0 => "UIRuntimeOutletConnection"
//     1 => "UIRuntimeConnection"
//     2 => "NSObject"
//   ]
//   "$classname" => "UIRuntimeOutletConnection"
// }
// 30 => {
//   "$class" => <CFKeyedArchiverUID ... [0x1de8cba20]>{value = 29}
//   "UIDestination" => <CFKeyedArchiverUID ... [0x1de8cba20]>{value = 11}
//   "UILabel" => <CFKeyedArchiverUID ... [0x1de8cba20]>{value = 31}
//   "UISource" => <CFKeyedArchiverUID ... [0x1de8cba20]>{value = 7}
// }
@implementation UIRuntimeOutletConnection: UIRuntimeConnection

- (())connect {
    let &UIRuntimeConnectionHostObject {
        destination,
        label,
        source
    } = env.objc.borrow(this);

    () = msg![env; source setValue:destination forKey:label];
}

@end

};

fn receives_nib_awake(env: &Environment, owner: id, object: id) -> bool {
    object != owner && crate::objc::ObjC::try_read_isa(object, &env.mem)
        .and_then(|class| env.objc.try_get_class_name(class)) != Some("UIProxyObject")
}

#[test]
fn nib_archived_action_need_not_be_pre_registered() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let button: id = msg_class![env; UIControl new];
    let connection: id = msg_class![env; UIRuntimeEventConnection new];
    let name = "archiveOnlyAction:";
    assert!(env.objc.lookup_selector(name).is_none());
    let label = get_static_str(env, name);
    let object = env.objc.borrow_mut::<UIRuntimeEventConnectionHostObject>(connection);
    object.superclass = UIRuntimeConnectionHostObject { destination: nil, label, source: button };
    object.event_mask = 64;
    () = msg![env; connection connect];
    assert!(env.objc.lookup_selector(name).is_some());
    () = msg![env; button sendActionsForControlEvents:64u32];
    release(env, connection);
    () = msg![env; pool drain];
    env.mem.free(stack);
}

#[test]
fn nib_action_uses_live_responder_after_archive_release() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let root: id = msg_class![env; UIView new];
    let parent: id = msg_class![env; UIView new];
    () = msg![env; root addSubview:parent];
    let button: id = msg_class![env; UIControl new];
    let proxy: id = msg_class![env; UIProxyObject new];
    assert_eq!(event_target(env, button), button);
    assert_eq!(event_target(env, proxy), proxy);
    env.objc.borrow_mut::<UIProxyHostObject>(proxy).first_responder = true;
    let connection: id = msg_class![env; UIRuntimeEventConnection new];
    let label = get_static_str(env, "removeFromSuperview");
    let source = retain(env, button);
    let object = env.objc.borrow_mut::<UIRuntimeEventConnectionHostObject>(connection);
    object.superclass = UIRuntimeConnectionHostObject { destination: proxy, label, source };
    object.event_mask = 64;
    () = msg![env; connection connect];
    release(env, connection);
    assert!(env.objc.get_host_object(proxy).is_none());
    () = msg![env; parent addSubview:button];
    () = msg![env; button sendActionsForControlEvents:64u32];
    let attached: id = msg![env; button superview];
    assert_eq!(attached, parent);
    let outer: id = msg![env; parent superview];
    assert_eq!(outer, nil);
    release(env, root);
    release(env, button);
    release(env, parent);
    () = msg![env; pool drain];
    env.mem.free(stack);
}

#[test]
fn nib_awake_excludes_existing_owner_and_proxies_only() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let owner: id = msg_class![env; NSObject new];
    let child: id = msg_class![env; NSObject new];
    let proxy: id = msg_class![env; UIProxyObject new];
    assert!(!receives_nib_awake(env, owner, owner));
    assert!(!receives_nib_awake(env, owner, proxy));
    assert!(receives_nib_awake(env, owner, child));
    assert!(receives_nib_awake(env, child, owner));
    release(env, proxy);
    release(env, child);
    release(env, owner);
}

/// Takes a [GuestPathBuf] where a nib file is located and deserializes it.
/// Returns an empty [Err] if the file couldn't be loaded or an [Ok] wrapping
/// an instance of NSCoder (NSKeyedUnarchiver or _touchHLE_NIBArchiveDecoder
/// depending on the NIB file format).
/// The unarchiver should later be manually [release]d
fn load_nib_file(env: &mut Environment, ui_nib: id, path: GuestPathBuf) -> Result<id, ()> {
    let path = ns_string::from_rust_string(env, path.as_str().to_string());
    assert!(msg![env; path isAbsolutePath]);
    let ns_data: id = msg_class![env; NSData dataWithContentsOfFile:path];
    if ns_data == nil {
        // Apparently it's permitted to specify the nib file key in the
        // Info.plist, yet not have it point to a valid nib file?!
        log!("Warning: couldn't load nib file {:?}", path);
        return Err(());
    };

    let len: NSUInteger = msg![env; ns_data length];
    assert!(len >= 10);
    let bytes: ConstVoidPtr = msg![env; ns_data bytes];
    let unarchiver = if env.mem.bytes_at(bytes.cast(), 10) == b"NIBArchive" {
        let decoder: id = msg_class![env; _touchHLE_NIBArchiveDecoder alloc];
        msg![env; decoder _touchHLE_initForReadingWithData:ns_data]
    } else {
        let unarchiver = msg_class![env; NSKeyedUnarchiver alloc];
        msg![env; unarchiver initForReadingWithData:ns_data]
    };

    // ui_nib will hold a file's owner,
    // which will replace corresponding UIProxyObject
    () = msg![env; unarchiver setDelegate:ui_nib];

    // The top-level keys in a nib file's keyed archive appear to be
    // UINibAccessibilityConfigurationsKey, UINibConnectionsKey,
    // UINibObjectsKey, UINibTopLevelObjectsKey and UINibVisibleWindowsKey.
    // Each corresponds to an NSArray.

    // Deserializing the list of objects
    // ensures everything else is deserialized.
    let objects_key = get_static_str(env, "UINibObjectsKey");
    let objects: id = msg![env; unarchiver decodeObjectForKey:objects_key];

    // Connect all the outlets with UIRuntimeOutletConnection
    let conns_key = get_static_str(env, "UINibConnectionsKey");
    let conns: id = msg![env; unarchiver decodeObjectForKey:conns_key];
    let conns_count: NSUInteger = msg![env; conns count];
    for i in 0..conns_count {
        let conn: id = msg![env; conns objectAtIndex:i];
        () = msg![env; conn connect];
    }

    // UIKit wakes objects created by this archive. The owner has already
    // replaced its proxy for outlet connections and may load a nested nib.
    let owner = env.objc.borrow::<UINibHostObject>(ui_nib).file_owner;
    let enumerator: id = msg![env; objects objectEnumerator];
    loop {
        let next: id = msg![env; enumerator nextObject];
        if next == nil {
            break;
        }
        if receives_nib_awake(env, owner, next) {
            () = msg![env; next awakeFromNib];
        }
    }

    {
        let enumerator: id = msg![env; objects objectEnumerator];
        loop {
            let next: id = msg![env; enumerator nextObject];
            if next == nil { break; }
            super::ui_view_controller::finish_decoded_view(env, next);
        }
    }

    // Make visible windows visible
    let visibles_key = get_static_str(env, "UINibVisibleWindowsKey");
    let visibles: id = msg![env; unarchiver decodeObjectForKey:visibles_key];
    let visibles_count: NSUInteger = msg![env; visibles count];
    for i in 0..visibles_count {
        let visible: id = msg![env; visibles objectAtIndex:i];
        () = msg![env; visible setHidden:false];
    }

    Ok(unarchiver)
}
