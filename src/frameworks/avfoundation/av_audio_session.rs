/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! AVAudioSession

use crate::dyld::{ConstantExports, HostConstant};
use crate::frameworks::foundation::ns_string;
use crate::mem::MutPtr;
use crate::frameworks::audio_toolbox::audio_session;
use crate::frameworks::core_audio_types::fourcc;
use crate::objc::{id, objc_classes, ClassExports, TrivialHostObject};
use crate::todo_objc_setter;

type AVAudioSessionCategory = id; // NSString *

#[derive(Default)]
pub struct State {
    /// [AVAudioSession sharedInstance]
    shared_instance: Option<id>,
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

// This is a singleton.
@implementation AVAudioSession: NSObject

+ (id)sharedInstance {
    if let Some(audio_session) =
        env.framework_state.avfoundation.av_audio_session.shared_instance {
        audio_session
    } else {
        let new = env.objc.alloc_static_object(
            this,
            Box::new(TrivialHostObject),
            &mut env.mem
        );
        env.framework_state.avfoundation.av_audio_session.shared_instance = Some(new);
        new
    }
}

- (id)retain { this }
- (())release {}
- (id)autorelease { this }

- (())setDelegate:(id)delegate {
    todo_objc_setter!(this, delegate);
}

- (bool)setPreferredHardwareSampleRate:(f64)rate error:(MutPtr<id>)_error {
    audio_session::set_sample_rate(env, rate)
}

- (f64)currentHardwareSampleRate {
    audio_session::sample_rate(env)
}

- (f64)preferredHardwareSampleRate {
    audio_session::sample_rate(env)
}

- (id)category {
    let code = audio_session::category(env);
    let name = CATEGORIES.iter().find(|(_, value)| *value == code)
        .map_or(AVAudioSessionCategorySoloAmbient, |(name, _)| *name);
    ns_string::get_static_str(env, name)
}

- (bool)setCategory:(AVAudioSessionCategory)category
              error:(MutPtr<id>)_error {
    let text = ns_string::to_rust_string(env, category);
    if let Some((_, code)) = CATEGORIES.iter().find(|(name, _)| *name == text) {
        audio_session::set_category(env, *code);
    } else {
        log_once!("Unrecognized guest audio category");
    }
    true
}

- (bool)setActive:(bool)active
            error:(MutPtr<id>)error { // NSError **
    log!(
        "TODO: [(AVAudioSession *){:?} setActive:{} error:{:?}] -> true",
        this,
        active,
        error
    );
    true
}

@end

};

// Values might not be correct, but as these are linked symbol constants, it
// shouldn't matter.
const AVAudioSessionCategoryAmbient: &str = "AVAudioSessionCategoryAmbient";
const AVAudioSessionCategoryMultiRoute: &str = "AVAudioSessionCategoryMultiRoute";
const AVAudioSessionCategoryPlayAndRecord: &str = "AVAudioSessionCategoryPlayAndRecord";
const AVAudioSessionCategoryPlayback: &str = "AVAudioSessionCategoryPlayback";
const AVAudioSessionCategoryRecord: &str = "AVAudioSessionCategoryRecord";
const AVAudioSessionCategorySoloAmbient: &str = "AVAudioSessionCategorySoloAmbient";
const AVAudioSessionCategoryAudioProcessing: &str = "AVAudioSessionCategoryAudioProcessing";

// Both API families address the same guest session. These values never
// change the host recording permissions or audio route.
const CATEGORIES: &[(&str, u32)] = &[
    (AVAudioSessionCategoryAmbient, fourcc(b"ambi")),
    (AVAudioSessionCategorySoloAmbient, fourcc(b"solo")),
    (AVAudioSessionCategoryPlayback, fourcc(b"medi")),
    (AVAudioSessionCategoryRecord, fourcc(b"reca")),
    (AVAudioSessionCategoryPlayAndRecord, fourcc(b"plar")),
    (AVAudioSessionCategoryAudioProcessing, fourcc(b"proc")),

];

/// `AVAudioSessionCategory` constants
pub const CONSTANTS: ConstantExports = &[
    (
        "_AVAudioSessionCategoryAmbient",
        HostConstant::NSString(AVAudioSessionCategoryAmbient),
    ),
    (
        "_AVAudioSessionCategoryMultiRoute",
        HostConstant::NSString(AVAudioSessionCategoryMultiRoute),
    ),
    (
        "_AVAudioSessionCategoryPlayAndRecord",
        HostConstant::NSString(AVAudioSessionCategoryPlayAndRecord),
    ),
    (
        "_AVAudioSessionCategoryPlayback",
        HostConstant::NSString(AVAudioSessionCategoryPlayback),
    ),
    (
        "_AVAudioSessionCategoryRecord",
        HostConstant::NSString(AVAudioSessionCategoryRecord),
    ),
    (
        "_AVAudioSessionCategorySoloAmbient",
        HostConstant::NSString(AVAudioSessionCategorySoloAmbient),
    ),
    (
        "_AVAudioSessionCategoryAudioProcessing",
        HostConstant::NSString(AVAudioSessionCategoryAudioProcessing),
    ),
];
