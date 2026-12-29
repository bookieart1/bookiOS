/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `GKLeaderboard`.

use crate::objc::{id, msg, msg_super, nil, objc_classes, release, ClassExports};

// Legacy clients can configure a controller before they know whether
// authentication is available. This state does not connect to Game Center.
#[derive(Default)]
pub(super) struct Presentation {
    category: id,
    delegate: id, // assign, independent of UINavigationController.delegate
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation GKLeaderboard: NSObject

- (id)init {
    // TODO
    nil
}

@end

@implementation GKLeaderboardViewController: UINavigationController

- (())setCategory:(id)category {
    let copy: id = msg![env; category copy];
    let state = env.framework_state.game_kit.leaderboards.entry(this).or_default();
    let previous = std::mem::replace(&mut state.category, copy);
    release(env, previous);
}

- (id)category {
    env.framework_state.game_kit.leaderboards.get(&this).map_or(nil, |s| s.category)
}

- (())setLeaderboardDelegate:(id)delegate {
    env.framework_state.game_kit.leaderboards.entry(this).or_default().delegate = delegate;
}

- (id)leaderboardDelegate {
    env.framework_state.game_kit.leaderboards.get(&this).map_or(nil, |s| s.delegate)
}

- (())dealloc {
    if let Some(state) = env.framework_state.game_kit.leaderboards.remove(&this) {
        release(env, state.category);
    }
    msg_super![env; this dealloc]
}

@end

};

#[test]
fn leaderboard_configuration_is_local_and_released() {
    use crate::objc::msg_class;
    let env = &mut crate::Environment::new_fake_for_test_with_thread();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let controller: id = msg_class![env; GKLeaderboardViewController new];
    let other: id = msg_class![env; GKLeaderboardViewController new];
    let name = crate::frameworks::foundation::ns_string::get_static_str(env, "scores");
    let before = env.objc.get_refcount(other).get();
    () = msg![env; controller setLeaderboardDelegate:other];
    () = msg![env; controller setCategory:name];
    let read: id = msg![env; controller category];
    let delegate: id = msg![env; controller leaderboardDelegate];
    let untouched: id = msg![env; other category];
    assert_eq!((read, delegate, untouched), (name, other, nil));
    assert_eq!(env.objc.get_refcount(other).get(), before);
    release(env, controller);
    assert!(env.framework_state.game_kit.leaderboards.is_empty());
    release(env, other);
    env.mem.free(stack);
}
