/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */

//! The AVFoundation framework.

mod av_asset;
mod av_audio_player;
mod av_audio_session;
mod av_capture;
mod av_player_layer;

pub const DYLIB: crate::dyld::HostDylib = crate::dyld::HostDylib {
    path: "/System/Library/Frameworks/AVFoundation.framework/AVFoundation",
    aliases: &[],
    class_exports: &[
        av_asset::CLASSES,
        av_audio_player::CLASSES,
        #[cfg(test)]
        av_audio_player::TEST_CLASSES,
        av_audio_session::CLASSES,
        av_player_layer::CLASSES,
    ],
    constant_exports: &[
        av_asset::CONSTANTS,
        av_player_layer::CONSTANTS,
        av_audio_session::CONSTANTS,
        av_capture::CONSTANTS,
    ],
    function_exports: &[],
};

#[derive(Default)]
pub struct State {
    av_audio_session: av_audio_session::State,
    pang_lifetime_diagnostic_events: u8,
    player_events: u8,
}
