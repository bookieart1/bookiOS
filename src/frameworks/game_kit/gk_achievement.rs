/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Bounded offline `GKAchievement` behavior.

use crate::abi::{CallFromHost, GuestFunction};
use crate::dyld::{ConstantExports, HostConstant};
use crate::frameworks::foundation::{ns_string, NSInteger};
use crate::mem::{MutPtr, MutVoidPtr, SafeRead};
use crate::objc::{id, msg, msg_class, msg_super, nil, objc_classes, release, ClassExports, HostObject, NSZonePtr};
use crate::Environment;

const GK_ERROR_DOMAIN: &str = "GKErrorDomain";
const GK_ERROR_NOT_AUTHENTICATED: NSInteger = 6;

#[repr(C)]
struct BlockLiteral {
    _isa: MutVoidPtr,
    _flags: i32,
    _reserved: i32,
    invoke: GuestFunction,
    _descriptor: MutVoidPtr,
}
unsafe impl SafeRead for BlockLiteral {}

pub(super) fn not_authenticated_error(env: &mut Environment) -> id {
    let domain = ns_string::get_static_str(env, GK_ERROR_DOMAIN);
    msg_class![env; NSError errorWithDomain:domain
                              code:GK_ERROR_NOT_AUTHENTICATED
                          userInfo:nil]
}

#[derive(Default)]
struct Achievement {
    identifier: id,
    percent: f64,
    banner: bool,
}
impl HostObject for Achievement {}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation GKAchievement: NSObject

+ (id)allocWithZone:(NSZonePtr)_zone {
    env.objc.alloc_object(this, Box::<Achievement>::default(), &mut env.mem)
}

+ (())loadAchievementsWithCompletionHandler:(MutPtr<BlockLiteral>)completion_handler {
    if completion_handler.is_null() {
        return;
    }
    // touchHLE does not authenticate a Game Center local player. Native
    // GameKit therefore completes this optional service request with
    // GKErrorNotAuthenticated rather than inventing achievement data.
    let error = not_authenticated_error(env);
    let invoke = env.mem.read(completion_handler).invoke;
    assert_ne!(invoke.addr_without_thumb_bit(), 0);
    () = invoke.call_from_host(env, (completion_handler.cast_void(), nil, error));
}

- (id)initWithIdentifier:(id)identifier {
    if identifier == nil {
        release(env, this);
        return nil;
    }
    () = msg![env; this setIdentifier:identifier];
    this
}

- (id)identifier {
    env.objc.borrow::<Achievement>(this).identifier
}

- (())setIdentifier:(id)value {
    let copy: id = msg![env; value copy];
    let previous = std::mem::replace(&mut env.objc.borrow_mut::<Achievement>(this).identifier, copy);
    release(env, previous);
}

- (f64)percentComplete {
    env.objc.borrow::<Achievement>(this).percent
}

- (())setPercentComplete:(f64)percent {
    env.objc.borrow_mut::<Achievement>(this).percent = percent;
}

- (bool)isCompleted {
    env.objc.borrow::<Achievement>(this).percent >= 100.0
}

- (bool)showsCompletionBanner {
    env.objc.borrow::<Achievement>(this).banner
}

- (())setShowsCompletionBanner:(bool)value {
    env.objc.borrow_mut::<Achievement>(this).banner = value;
}

// Mirror the offline load path. This is a one-error callback, not the
// two-object load callback. Never change player or server status.
- (())reportAchievementWithCompletionHandler:(MutPtr<BlockLiteral>)completion {
    if !completion.is_null() {
        let error = not_authenticated_error(env);
        let invoke = env.mem.read(completion).invoke;
        assert_ne!(invoke.addr_without_thumb_bit(), 0);
        () = invoke.call_from_host(env, (completion.cast_void(), error));
    }
}

- (())dealloc {
    let identifier = env.objc.borrow::<Achievement>(this).identifier;
    release(env, identifier);
    env.objc.dealloc_object(this, &mut env.mem);
}


@end

@implementation GKAchievementViewController: UINavigationController

// Non-retaining, distinct from the navigation controller's delegate.
- (())setAchievementDelegate:(id)delegate {
    let delegates = &mut env.framework_state.game_kit.achievement_delegates;
    if delegate == nil {
        delegates.remove(&this);
    } else {
        delegates.insert(this, delegate);
    }
}

- (id)achievementDelegate {
    env.framework_state.game_kit.achievement_delegates.get(&this).copied().unwrap_or(nil)
}

- (())dealloc {
    env.framework_state.game_kit.achievement_delegates.remove(&this);
    msg_super![env; this dealloc]
}

@end

};

#[test]
fn achievement_controller_delegate_is_assigned_and_cleared() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let controller: id = msg_class![env; GKAchievementViewController new];
    let other: id = msg_class![env; NSObject new];
    let before = env.objc.get_refcount(other).get();
    for value in [other, nil, other] {
        () = msg![env; controller setAchievementDelegate:value];
        let read: id = msg![env; controller achievementDelegate];
        assert_eq!(read, value);
        assert_eq!(env.objc.get_refcount(other).get(), before);
    }
    release(env, controller);
    assert!(env.framework_state.game_kit.achievement_delegates.is_empty());
    release(env, other);
    env.mem.free(stack);
}

pub const CONSTANTS: ConstantExports = &[(
    "_GKErrorDomain",
    HostConstant::NSString(GK_ERROR_DOMAIN),
)];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase26c_achievement_copies_identifier_and_tracks_local_progress() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let name = ns_string::mutable_from_rust_string(env, "first".into());
        let a: id = msg_class![env; GKAchievement alloc];
        let a: id = msg![env; a initWithIdentifier:name];
        let copy: id = msg![env; a identifier];
        assert_ne!(copy, name);
        assert_eq!(ns_string::to_rust_string(env, copy), "first");
        let start: f64 = msg![env; a percentComplete];
        assert_eq!(start, 0.0);
        for value in [30.0f64, 100.0, 0.0] {
            () = msg![env; a setPercentComplete:value];
            let actual: f64 = msg![env; a percentComplete];
            let done: bool = msg![env; a isCompleted];
            assert_eq!((actual, done), (value, value == 100.0));
        }
        () = msg![env; a setIdentifier:copy];
        () = msg![env; a setShowsCompletionBanner:true];
        let banner: bool = msg![env; a showsCompletionBanner];
        assert!(banner);
        release(env, name);
        release(env, a);
        release(env, pool);
    }


    #[test]
    fn development_255_gamekit_offline_achievement_error_contract() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        // NSError's three-argument factory is a five-word Objective-C call
        // after self and _cmd. Give host-to-guest dispatch the same synthetic
        // stack space used by the other NSError contract fixtures.
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let error = not_authenticated_error(env);
        let code: NSInteger = msg![env; error code];
        let domain: id = msg![env; error domain];
        assert_eq!(code, GK_ERROR_NOT_AUTHENTICATED);
        assert_eq!(ns_string::to_rust_string(env, domain), GK_ERROR_DOMAIN);
        release(env, pool);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }
}
