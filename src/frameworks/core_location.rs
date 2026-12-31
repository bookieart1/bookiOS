/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! The Core Location framework.
//!
//! Proper implementation of this framework _could_ make sense on Android,
//! but it seems like early iOS games were using it exclusively to
//! ~~spy on~~ track users without actual location-based gameplay.
//!
//! Some apps (e.g. maps) would _require_ location support to work properly,
//! but it is not the current focus of the touchHLE. The current focus is,
//! you know, **GAMES**.

use crate::dyld::{ConstantExports, HostConstant, HostDylib};
use crate::objc::{id, objc_classes, ClassExports};

pub const DYLIB: HostDylib = HostDylib {
    path: "/System/Library/Frameworks/CoreLocation.framework/CoreLocation",
    aliases: &[],
    class_exports: &[CLASSES],
    constant_exports: &[CONSTANTS],
    function_exports: &[],
};

type CLLocationAccuracy = f64;
type CLLocationDegrees = f64;
type CLLocationDistance = f64;

const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation CLLocationManager: NSObject

// Both the original instance API and later class API query the
// emulated service. There is no provider for guest location updates.
+ (bool)locationServicesEnabled {
    false
}

+ (bool)headingAvailable {
    false
}

- (bool)locationServicesEnabled {
    false
}

// No stored fix is available while the location provider is disabled.
- (id)location {
    crate::objc::nil
}

- (())setDelegate:(id)_delegate {
    // TODO
}

- (bool)headingAvailable {
    false
}

- (())startUpdatingHeading {
    // TODO
}
- (())stopUpdatingHeading {
    // TODO
}

- (())startUpdatingLocation {
    // TODO
}
- (())stopUpdatingLocation {
    // TODO
}

- (())setDesiredAccuracy:(CLLocationAccuracy)_acc {
    // TODO
}
- (())setHeadingFilter:(CLLocationDegrees)_filter {
    // TODO
}
- (())setDistanceFilter:(CLLocationDistance)_filter {
    // TODO
}

@end

@implementation CLHeading: NSObject
// TODO
@end

};

const CONSTANTS: ConstantExports = &[
    (
        "_kCLHeadingFilterNone",
        HostConstant::Custom(|env| env.mem.alloc_and_write(-1f64).cast().cast_const()),
    ),
    (
        "_kCLLocationAccuracyBest",
        HostConstant::Custom(|env| env.mem.alloc_and_write(-1f64).cast().cast_const()),
    ),
    (
        "_kCLLocationAccuracyThreeKilometers",
        HostConstant::Custom(|env| env.mem.alloc_and_write(3000f64).cast().cast_const()),
    ),
    (
        "_kCLLocationAccuracyHundredMeters",
        HostConstant::Custom(|env| env.mem.alloc_and_write(100f64).cast().cast_const()),
    ),
    (
        "_kCLLocationAccuracyNearestTenMeters",
        HostConstant::Custom(|env| env.mem.alloc_and_write(10f64).cast().cast_const()),
    ),
    (
        "_kCLLocationAccuracyKilometer",
        HostConstant::Custom(|env| env.mem.alloc_and_write(1000f64).cast().cast_const()),
    ),
];


#[test]
fn phase28_accuracy_constants_are_double_meters_even_without_a_provider() {
    let env = &mut crate::Environment::new_fake_for_test_with_thread();
    for (name,expected) in [
        ("_kCLLocationAccuracyBest",-1.0f64),
        ("_kCLLocationAccuracyNearestTenMeters",10.0),
        ("_kCLLocationAccuracyHundredMeters",100.0),
        ("_kCLLocationAccuracyKilometer",1000.0),
        ("_kCLLocationAccuracyThreeKilometers",3000.0),
    ] {
        let mut values = CONSTANTS.iter().filter(|(key,_)| *key == name);
        let Some((_, HostConstant::Custom(create))) = values.next() else { panic!("missing {name}") };
        let addr = create(env);
        let value: CLLocationAccuracy = env.mem.read(addr.cast());
        assert_eq!(value,expected);
        assert!(values.next().is_none());
    }
}
