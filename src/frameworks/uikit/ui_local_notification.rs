/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `UILocalNotification`.

use crate::dyld::{ConstantExports, HostConstant};
use crate::frameworks::foundation::{ns_string::get_static_str, NSInteger, NSUInteger};
use crate::objc::{id, msg, objc_classes, release, ClassExports, HostObject, NSZonePtr};

#[derive(Default)]
struct UILocalNotificationHostObject {
    fire_date: id,
    time_zone: id,
    alert_body: id,
    alert_action: id,
    has_action: bool,
    alert_launch_image: id,
    sound_name: id,
    user_info: id,
    repeat_interval: NSUInteger,
    application_icon_badge_number: NSInteger,
}
impl HostObject for UILocalNotificationHostObject {}

fn set_copied(
    env: &mut crate::Environment,
    this: id,
    field: fn(&mut UILocalNotificationHostObject) -> &mut id,
    value: id,
) {
    let value: id = msg![env; value copy];
    let old = std::mem::replace(field(env.objc.borrow_mut(this)), value);
    release(env, old);
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation UILocalNotification: NSObject

+ (id)allocWithZone:(NSZonePtr)_zone {
    env.objc.alloc_object(this, Box::new(UILocalNotificationHostObject {
        has_action: true,
        ..Default::default()
    }), &mut env.mem)
}

- (())dealloc {
    let host = std::mem::take(env.objc.borrow_mut::<UILocalNotificationHostObject>(this));
    for value in [host.fire_date, host.time_zone, host.alert_body, host.alert_action,
                  host.alert_launch_image, host.sound_name] {
        release(env, value);
    }
    release(env, host.user_info);
    env.objc.dealloc_object(this, &mut env.mem)
}

- (())setFireDate:(id)date { // NSDate *
    set_copied(env, this, |host| &mut host.fire_date, date);
}
- (id)fireDate { env.objc.borrow::<UILocalNotificationHostObject>(this).fire_date }
- (())setTimeZone:(id)time_zone { // NSTimeZone *
    set_copied(env, this, |host| &mut host.time_zone, time_zone);
}
- (id)timeZone { env.objc.borrow::<UILocalNotificationHostObject>(this).time_zone }
- (())setAlertBody:(id)body { // NSString *
    set_copied(env, this, |host| &mut host.alert_body, body);
}
- (id)alertBody { env.objc.borrow::<UILocalNotificationHostObject>(this).alert_body }
- (bool)hasAction {
    env.objc.borrow::<UILocalNotificationHostObject>(this).has_action
}
- (())setHasAction:(bool)value {
    env.objc.borrow_mut::<UILocalNotificationHostObject>(this).has_action = value;
}
- (())setAlertAction:(id)action { // NSString *
    set_copied(env, this, |host| &mut host.alert_action, action);
}
- (id)alertAction { env.objc.borrow::<UILocalNotificationHostObject>(this).alert_action }
- (())setAlertLaunchImage:(id)image { // NSString *
    set_copied(env, this, |host| &mut host.alert_launch_image, image);
}
- (id)alertLaunchImage { env.objc.borrow::<UILocalNotificationHostObject>(this).alert_launch_image }
- (())setSoundName:(id)name { // NSString *
    set_copied(env, this, |host| &mut host.sound_name, name);
}
- (id)soundName { env.objc.borrow::<UILocalNotificationHostObject>(this).sound_name }
- (())setUserInfo:(id)user_info {
    set_copied(env, this, |host| &mut host.user_info, user_info);
}
- (id)userInfo { env.objc.borrow::<UILocalNotificationHostObject>(this).user_info }
- (())setRepeatInterval:(NSUInteger)repeat_interval {
    env.objc.borrow_mut::<UILocalNotificationHostObject>(this).repeat_interval = repeat_interval;
}
- (NSUInteger)repeatInterval {
    env.objc.borrow::<UILocalNotificationHostObject>(this).repeat_interval
}
- (())setApplicationIconBadgeNumber:(NSInteger)badge_number {
    env.objc.borrow_mut::<UILocalNotificationHostObject>(this).application_icon_badge_number = badge_number;
}
- (NSInteger)applicationIconBadgeNumber {
    env.objc.borrow::<UILocalNotificationHostObject>(this).application_icon_badge_number
}

@end

};

pub const CONSTANTS: ConstantExports = &[(
    "_UILocalNotificationDefaultSoundName",
    HostConstant::Custom(|env| get_static_str(env, "default").cast().cast_const()),
)];

#[cfg(test)]
#[test]
fn phase28_has_action_is_independent_of_the_action_caption() {
    use crate::objc::msg_class;
    let env = &mut crate::Environment::new_fake_for_test_with_thread();
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let a: id = msg_class![env; UILocalNotification new];
    let b: id = msg_class![env; UILocalNotification new];
    let caption = get_static_str(env, "Open");
    let initial: bool = msg![env; a hasAction];
    assert!(initial);
    () = msg![env; a setAlertAction:caption];
    for value in [false, true] {
        () = msg![env; a setHasAction:value];
        let actual: bool = msg![env; a hasAction];
        let untouched: bool = msg![env; b hasAction];
        let text: id = msg![env; a alertAction];
        let equal: bool = msg![env; text isEqualToString:caption];
        assert_eq!((actual, untouched, equal), (value, true, true));
    }
    release(env, b);
    release(env, a);
    release(env, pool);
}
