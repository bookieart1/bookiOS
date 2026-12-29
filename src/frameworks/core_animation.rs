/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! The Core Animation framework.
//!
//! Useful resources:
//! - Apple's [Core Animation Programming Guide](https://developer.apple.com/library/archive/documentation/Cocoa/Conceptual/CoreAnimation_guide/Introduction/Introduction.html)

pub mod ca_animation;
pub mod ca_display_link;
pub mod ca_eagl_layer;
pub mod ca_layer;
pub mod ca_media_timing_function;
pub mod ca_scroll_layer;
pub mod ca_transaction;
pub mod ca_transform_3d;

mod animation;
mod composition;

pub use composition::recomposite_if_necessary;

use crate::dyld::{export_c_func, FunctionExports};
use crate::frameworks::core_foundation::time::CFTimeInterval;
use crate::Environment;
use std::time::Instant;

pub const DYLIB: crate::dyld::HostDylib = crate::dyld::HostDylib {
    // Core Animation is considered its own framework, but it technically lives
    // in a binary called QuartzCore, which does not contain anything else of
    // interest in iPhone OS 2 and 3. (iOS 5 adds Core Image to QuartzCore.)
    path: "/System/Library/Frameworks/QuartzCore.framework/QuartzCore",
    aliases: &[],
    class_exports: &[
        ca_animation::CLASSES,
        ca_display_link::CLASSES,
        ca_eagl_layer::CLASSES,
        ca_layer::CLASSES,
        ca_media_timing_function::CLASSES,
        ca_scroll_layer::CLASSES,
        ca_transaction::CLASSES,
    ],
    constant_exports: &[
        ca_animation::CONSTANTS,
        ca_layer::CONSTANTS,
        ca_media_timing_function::CONSTANTS,
        ca_transaction::CONSTANTS,
        ca_transform_3d::CONSTANTS,
    ],
    function_exports: &[FUNCTIONS, ca_transform_3d::FUNCTIONS],
};

#[derive(Default)]
pub struct State {
    completed: Vec<crate::libc::dispatch::CopiedBlock>,
    ca_media_timing_function: ca_media_timing_function::State,
    composition: composition::State,
}

impl State {
    pub(crate) fn request_input_diagnostic_capture(&mut self) {
        self.composition.request_input_diagnostic_capture();
    }
}

#[derive(Default)]
pub struct ThreadLocalState {
    ca_transaction: ca_transaction::ThreadLocalState,
}

// This function should call mach_absolute_time() and convert the result into
// seconds. Since in our implementation, mach_absolute_time() returns, in
// nanoseconds, Instant::now, we can just do the same in seconds and save
// the calls to the guest functions.
pub fn CACurrentMediaTime(env: &mut Environment) -> CFTimeInterval {
    Instant::now()
        .duration_since(env.startup_time)
        .as_secs_f64()
}

pub const FUNCTIONS: FunctionExports = &[export_c_func!(CACurrentMediaTime())];

#[cfg(test)]
pub(crate) fn finish_test_animation(env: &mut crate::Environment, layer: crate::objc::id) {
    use crate::frameworks::core_animation::ca_layer::CALayerHostObject;
    let ids: Vec<_> = env.objc.borrow::<CALayerHostObject>(layer)
        .anonymous_animations.iter().copied().collect();
    assert!(!ids.is_empty());
    let mut first = animation::State::default();
    let _ = first.create_presentation_layer(env, layer);
    first.update_started_and_finished_animations(env);
    for id in ids {
        let start = ca_animation::get_animation_start_time(env, id).as_mut().unwrap();
        *start -= 2.0;
    }
    let mut next = animation::State::default();
    let _ = next.create_presentation_layer(env, layer);
    next.update_started_and_finished_animations(env);
    assert!(env.objc.borrow::<CALayerHostObject>(layer).anonymous_animations.is_empty());
}
