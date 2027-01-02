/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `UIEvent`.

use super::ui_touch::UITouchHostObject;
use crate::frameworks::foundation::{NSTimeInterval, NSUInteger};
use crate::mem::MutVoidPtr;
use crate::objc::{
    id, msg, msg_class, nil, objc_classes, release, retain, ClassExports, HostObject, NSZonePtr,
};
use crate::Environment;

pub(super) struct UIEventHostObject {
    /// `NSSet<UITouch*>*`
    pub(super) touches: id,
    // Non-owning dispatch snapshot. Sets live in the input sample's pool.
    pub(super) delivery: Vec<(id, id, id, super::ui_touch::UITouchPhase)>,
    pub(super) timestamp: NSTimeInterval,
}
impl HostObject for UIEventHostObject {}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation UIEvent: NSObject

+ (id)allocWithZone:(NSZonePtr)_zone {
    let host_object = Box::new(UIEventHostObject {
        touches: nil,
        delivery: Vec::new(),
        timestamp: 0.0,
    });
    env.objc.alloc_object(this, host_object, &mut env.mem)
}

- (())dealloc {
    let &UIEventHostObject { touches, .. } = env.objc.borrow(this);
    release(env, touches);
    env.objc.dealloc_object(this, &mut env.mem);
}

- (NSTimeInterval)timestamp {
    env.objc.borrow::<UIEventHostObject>(this).timestamp
}

- (id)touchesForView:(id)view_ {
    let &UIEventHostObject { touches, .. } = env.objc.borrow(this);

    let touches_for_view: id = msg_class![env; NSMutableSet allocWithZone:(MutVoidPtr::null())];

    let touches_arr: id = msg![env; touches allObjects];
    let touches_count: NSUInteger = msg![env; touches_arr count];
    for i in 0..touches_count {
        let touch: id = msg![env; touches_arr objectAtIndex:i];
        let &UITouchHostObject { view, .. } = env.objc.borrow(touch);
        if view_ == view {
            let _: () = msg![env; touches_for_view addObject:touch];
            if !msg![env; view isMultipleTouchEnabled] {
                break;
            }
        }
    }

    crate::objc::autorelease(env, touches_for_view);
    touches_for_view
}

- (id)touchesForWindow:(id)window {
    let touches = env.objc.borrow::<UIEventHostObject>(this).touches;
    let subset: id = msg_class![env; NSMutableSet allocWithZone:(MutVoidPtr::null())];
    let array: id = msg![env; touches allObjects];
    let count: NSUInteger = msg![env; array count];
    for i in 0..count {
        let touch: id = msg![env; array objectAtIndex:i];
        if env.objc.borrow::<UITouchHostObject>(touch).window == window {
            () = msg![env; subset addObject:touch];
        }
    }
    crate::objc::autorelease(env, subset)
}

- (id)allTouches {
    let &UIEventHostObject { touches, .. } = env.objc.borrow(this);
    touches
}

// TODO: more accessors

@end

};

/// For use by [super::ui_touch]: create a `UIEvent` with a set of `UITouch*`
pub(super) fn new_event(env: &mut Environment, touches: id, timestamp: NSTimeInterval) -> id {
    let event: id = msg_class![env; UIEvent alloc];
    retain(env, touches);
    // The changed touches and their event describe one sample. Reading
    // uptime again here would count time spent processing the same input.
    let borrow = env.objc.borrow_mut::<UIEventHostObject>(event);
    borrow.touches = touches;
    borrow.timestamp = timestamp;
    event
}
