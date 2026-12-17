/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `GKLocalPlayer`.

use crate::dyld::{ConstantExports, HostConstant};
use crate::objc::{id, nil, objc_classes, ClassExports};
use crate::libc::dispatch::{copy_block_for_later, dispose_copied_block, BlockLiteral};
use crate::mem::MutPtr;
use crate::objc::msg_class;
use crate::Environment;

// Deliver only the batch pending at entry. A callback can schedule another
// request. Never keep a framework-state borrow across a guest callback.
pub(crate) fn complete_pending(env: &mut Environment) {
    let pending = std::mem::take(&mut env.framework_state.game_kit.pending);
    for handler in pending {
        let error = super::gk_achievement::not_authenticated_error(env);
        handler.invoke_with_error(env, error);
        dispose_copied_block(env, handler);
    }
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

// TODO: proper inheritance chain
@implementation GKLocalPlayer: NSObject

+ (id)localPlayer {
    if let Some(player) = env.framework_state.game_kit.local {
        return player;
    }
    let player: id = msg_class![env; GKLocalPlayer new];
    env.framework_state.game_kit.local = Some(player);
    player
}

- (bool)isAuthenticated { false }
- (id)playerID { nil }
- (id)alias { nil }

- (())authenticateWithCompletionHandler:(MutPtr<BlockLiteral>)handler {
    if !handler.is_null() {
        let copy = copy_block_for_later(env, handler);
        env.framework_state.game_kit.pending.push(copy);
    }
}

@end

};

pub const GKPlayerAuthenticationDidChangeNotificationName: &str =
    "GKPlayerAuthenticationDidChangeNotificationName";

/// `NSNotificationName` values.
pub const CONSTANTS: ConstantExports = &[(
    "_GKPlayerAuthenticationDidChangeNotificationName",
    HostConstant::NSString(GKPlayerAuthenticationDidChangeNotificationName),
)];
