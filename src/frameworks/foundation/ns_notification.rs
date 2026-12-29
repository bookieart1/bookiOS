/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `NSNotification`.

use crate::objc::{
    autorelease, id, msg, nil, objc_classes, release, retain, ClassExports, HostObject, NSZonePtr,
};

/// `NSString*`
pub type NSNotificationName = id;

struct NSNotificationHostObject {
    name: id,
    object: id,
    user_info: id,
}
impl HostObject for NSNotificationHostObject {}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation NSNotification: NSObject

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::new(NSNotificationHostObject {
        name: nil,
        object: nil,
        user_info: nil,
    });
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

+ (id)notificationWithName:(NSNotificationName)name
                    object:(id)object {
    msg![env; this notificationWithName:name object:object userInfo:nil]
}
+ (id)notificationWithName:(NSNotificationName)name
                    object:(id)object
                  userInfo:(id)user_info {
    let new: id = msg![env; this alloc];
    let new: id = msg![env; new initWithName:name object:object userInfo:user_info];
    autorelease(env, new)
}

- (id)initWithName:(NSNotificationName)name
            object:(id)object
          userInfo:(id)user_info { // NSDictionary*
    retain(env, name);
    retain(env, object);
    let user_info: id = msg![env; user_info copy];
    *env.objc.borrow_mut(this) = NSNotificationHostObject { name, object, user_info };
    this
}
- (())dealloc {
    let &NSNotificationHostObject { name, object, user_info } = env.objc.borrow(this);
    release(env, name);
    release(env, object);
    release(env, user_info);
    env.objc.dealloc_object(this, &mut env.mem);
}

- (id)name {
    env.objc.borrow::<NSNotificationHostObject>(this).name
}
- (id)object {
    env.objc.borrow::<NSNotificationHostObject>(this).object
}
- (id)userInfo {
    env.objc.borrow::<NSNotificationHostObject>(this).user_info
}
// TODO: setters

@end

};

// A sender posting synchronously from its own dealloc can be observed during
// delivery, but cannot be retained. Detach it before a saved note can escape.
pub(super) fn post_from_finalizer(env: &mut crate::Environment, center: id,
    name: id, sender: id, info: id) {
    use crate::objc::msg_class;
    assert!(env.objc.inside_final_release(sender, env.current_thread));
    let note: id = msg_class![env; NSNotification alloc];
    let note: id = msg![env; note initWithName:name object:nil userInfo:info];
    env.objc.borrow_mut::<NSNotificationHostObject>(note).object = sender;
    () = msg![env; center postNotification:note];
    env.objc.borrow_mut::<NSNotificationHostObject>(note).object = nil;
    release(env, note);
}

#[test]
fn phase28_finalizer_post_preserves_zero_ownership_and_ordinary_posts() {
    use crate::objc::msg_class;
    let env = &mut crate::Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x1000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;
    let center: id = msg_class![env; NSNotificationCenter defaultCenter];
    let name = super::ns_string::get_static_str(env, "final-release");
    let sender: id = msg_class![env; NSObject new];
    () = msg![env; center postNotificationName:name object:sender];
    assert_eq!(env.objc.refcount_for_diagnostics(sender), Some(1));
    let thread = env.current_thread;
    assert!(env.objc.decrement_refcount(sender, thread, 0, 0));
    env.objc.mark_dealloc_call(sender, thread, true);
    () = msg![env; center postNotificationName:name object:sender];
    assert!(env.objc.inside_final_release(sender, thread));
    env.objc.mark_dealloc_call(sender, thread, false);
    env.objc.dealloc_object(sender, &mut env.mem);
    env.mem.free(stack);
}
