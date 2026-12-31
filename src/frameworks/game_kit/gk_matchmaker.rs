/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Legacy invitation registration. There is no Game Center connection, so
//! no accepted invitation, remote player or match is generated here.

use crate::objc::{
    id, msg, msg_class, nil, objc_classes, release, ClassExports, HostObject, NSZonePtr,
};

#[derive(Default)]
struct Matchmaker {
    invite_handler: id,
}
impl HostObject for Matchmaker {}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation GKMatchmaker: NSObject

+ (id)allocWithZone:(NSZonePtr)_zone {
    env.objc.alloc_object(this, Box::<Matchmaker>::default(), &mut env.mem)
}

+ (id)sharedMatchmaker {
    if let Some(existing) = env.framework_state.game_kit.matchmaker {
        return existing;
    }
    let maker: id = msg_class![env; GKMatchmaker new];
    env.framework_state.game_kit.matchmaker = Some(maker);
    maker
}

// The offline matchmaker never queues a match search. Cancel is
// idempotent and independent of the long-lived invitation handler.
- (())cancel {
}

- (id)inviteHandler {
    env.objc.borrow::<Matchmaker>(this).invite_handler
}

- (())setInviteHandler:(id)handler {
    // Use the same Block ownership machinery as guest copy/release. The
    // compiler helpers can call back into guest code, including this setter.
    let copy: id = if handler == nil { nil } else { msg![env; handler copy] };
    let old = std::mem::replace(&mut env.objc.borrow_mut::<Matchmaker>(this).invite_handler, copy);
    release(env, old);
}

- (())dealloc {
    let handler = std::mem::replace(&mut env.objc.borrow_mut::<Matchmaker>(this).invite_handler, nil);
    release(env, handler);
    env.objc.dealloc_object(this, &mut env.mem);
}

@end

};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Environment;

    #[test]
    fn phase28_invite_handler_is_copied_and_scoped_to_one_guest() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let maker: id = msg_class![env; GKMatchmaker sharedMatchmaker];
        let other: id = msg_class![env; GKMatchmaker sharedMatchmaker];
        assert_ne!(maker, nil);
        assert_eq!(maker, other);
        let empty: id = msg![env; maker inviteHandler];
        assert_eq!(empty, nil);
        let local: id = msg_class![env; GKLocalPlayer localPlayer];
        let signed_in: bool = msg![env; local isAuthenticated];
        assert!(!signed_in);

        // A 32-bit stack Block with one integer capture. The invoke slot
        // deliberately stays null. Registration must never run the block.
        for index in 0..3 {
            let marker = env.mem.alloc_and_write(0u32).cast();
            env.objc.set_block_marker(index, marker);
        }
        let descriptor = env.mem.alloc(8).cast::<u32>();
        env.mem.write(descriptor, 0);
        env.mem.write(descriptor + 1, 24);
        let words = env.mem.alloc(24).cast::<u32>();
        for i in 0..6 {
            env.mem.write(words + i, 0);
        }
        env.mem.write(words, env.objc.block_marker(0).to_bits());
        env.mem.write(words + 4, descriptor.to_bits());
        env.mem.write(words + 5, 77);
        let handler: id = words.cast();
        () = msg![env; maker setInviteHandler:handler];
        let stored: id = msg![env; other inviteHandler];
        assert_ne!(stored, nil);
        assert_ne!(stored, handler);
        env.mem.write(words + 5, 88);
        assert_eq!(env.mem.read(stored.cast::<u32>() + 5), 77);
        () = msg![env; maker setInviteHandler:stored];
        () = msg![env; maker cancel];
        () = msg![env; other cancel];
        let same: id = msg![env; maker inviteHandler];
        assert_eq!(same, stored);
        () = msg![env; maker setInviteHandler:nil];
        let cleared: id = msg![env; other inviteHandler];
        assert_eq!(cleared, nil);
        let still_offline: bool = msg![env; local isAuthenticated];
        assert!(!still_offline);
        env.mem.free(words.cast());
        env.mem.free(descriptor.cast());
    }
}
