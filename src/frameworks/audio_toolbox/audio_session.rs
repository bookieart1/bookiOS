/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `AudioSession.h` (Audio Session) // TODO: is this the real name?

use crate::abi::GuestFunction;
use crate::dyld::{export_c_func, FunctionExports};
use crate::frameworks::carbon_core::OSStatus;
use crate::frameworks::core_audio_types::{debug_fourcc, fourcc};
use crate::frameworks::core_foundation::cf_run_loop::{CFRunLoopMode, CFRunLoopRef};
use crate::frameworks::core_foundation::cf_string::CFStringRef;
use crate::frameworks::foundation::ns_string;
use crate::mem::{guest_size_of, ConstVoidPtr, GuestUSize, MutPtr, MutVoidPtr};
use crate::Environment;

type AudioSessionInterruptionListener = GuestFunction;
type AudioSessionPropertyListener = GuestFunction;

const kAudioSessionBadPropertySizeError: OSStatus = fourcc(b"!siz") as _;

/// Usually a FourCC.
type AudioSessionPropertyID = u32;
const kAudioSessionProperty_OtherAudioIsPlaying: AudioSessionPropertyID = fourcc(b"othr");
const kAudioSessionProperty_AudioCategory: AudioSessionPropertyID = fourcc(b"acat");
const kAudioSessionProperty_CurrentHardwareSampleRate: AudioSessionPropertyID = fourcc(b"chsr");
const kAudioSessionProperty_CurrentHardwareOutputNumberChannels: AudioSessionPropertyID =
    fourcc(b"choc");
const kAudioSessionProperty_CurrentHardwareOutputVolume: AudioSessionPropertyID = fourcc(b"chov");
const kAudioSessionProperty_PreferredHardwareIOBufferDuration: AudioSessionPropertyID =
    fourcc(b"iobd");
const kAudioSessionProperty_PreferredHardwareSampleRate: AudioSessionPropertyID = fourcc(b"hwsr");
const kAudioSessionProperty_OverrideAudioRoute: AudioSessionPropertyID = fourcc(b"ovrd");
const kAudioSessionProperty_AudioRoute: AudioSessionPropertyID = fourcc(b"rout");
// This process has no audio-input capture path. Historical Audio Session
// reports that fact as a UInt32 Boolean rather than treating the property as
// unsupported.
const kAudioSessionProperty_AudioInputAvailable: AudioSessionPropertyID = fourcc(b"aiav");
// No other app's audio plays inside the emulator, so there's nothing to mix.
const kAudioSessionProperty_OverrideCategoryMixWithOthers: AudioSessionPropertyID = fourcc(b"cmix");

const kAudioSessionCategory_SoloAmbientSound: u32 = fourcc(b"solo");
const kAudioSessionProperty_CurrentHardwareIOBufferDuration: u32 = fourcc(b"chbd");

pub struct State {
    audio_session_category: u32,
    pub current_hardware_sample_rate: f64,
    pub current_hardware_output_number_channels: u32,
    current_hardware_output_volume: f32,
    current_hardware_io_buffer_duration: f32,
}
pub(crate) fn sample_rate(env: &Environment) -> f64 {
    env.framework_state.audio_toolbox.audio_session.current_hardware_sample_rate
}

#[test]
fn session_rate_rejects_invalid_changes() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    assert!(set_sample_rate(env, 48000.0));
    for rate in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        assert!(!set_sample_rate(env, rate));
        assert_eq!(sample_rate(env), 48000.0);
    }
}

pub(crate) fn set_sample_rate(env: &mut Environment, rate: f64) -> bool {
    if !rate.is_finite() || rate <= 0.0 { return false; }
    env.framework_state.audio_toolbox.audio_session.current_hardware_sample_rate = rate;
    true
}

pub(crate) fn category(env: &Environment) -> u32 {
    env.framework_state.audio_toolbox.audio_session.audio_session_category
}

pub(crate) fn set_category(env: &mut Environment, category: u32) {
    env.framework_state.audio_toolbox.audio_session.audio_session_category = category;
}

impl Default for State {
    fn default() -> Self {
        // TODO: Check values from a real device
        State {
            // This is the default value.
            audio_session_category: kAudioSessionCategory_SoloAmbientSound,
            // Values taken from an iOS 2 simulator
            current_hardware_sample_rate: 44100.0,
            current_hardware_output_number_channels: 2,
            current_hardware_output_volume: 1.0,
            // Value was checked on both iOS Simulator and iPhone 3GS
            current_hardware_io_buffer_duration: 0.023220,
        }
    }
}

fn AudioSessionInitialize(
    _env: &mut Environment,
    in_run_loop: CFRunLoopRef,
    in_run_loop_mode: CFRunLoopMode,
    in_interruption_listener: AudioSessionInterruptionListener,
    in_client_data: MutVoidPtr,
) -> OSStatus {
    let result = 0; // success
    log!(
        "TODO: AudioSessionInitialize({:?}, {:?}, {:?}, {:?}) -> {:?}",
        in_run_loop,
        in_run_loop_mode,
        in_interruption_listener,
        in_client_data,
        result
    );
    result
}

fn AudioSessionGetPropertySize(
    env: &mut Environment,
    in_ID: AudioSessionPropertyID,
    out_data_size: MutPtr<u32>,
) -> OSStatus {
    let size = get_audio_session_property_size(in_ID);
    env.mem.write(out_data_size, size);
    0 // Success
}

fn AudioSessionGetProperty(
    env: &mut Environment,
    in_ID: AudioSessionPropertyID,
    io_data_size: MutPtr<u32>,
    out_data: MutVoidPtr,
) -> OSStatus {
    let required_size = get_audio_session_property_size(in_ID);
    let io_data_size_value = env.mem.read(io_data_size);
    if io_data_size_value != required_size {
        log!("Warning: AudioSessionGetProperty() failed");
        return kAudioSessionBadPropertySizeError;
    }

    let state = &env.framework_state.audio_toolbox.audio_session;
    match in_ID {
        kAudioSessionProperty_OtherAudioIsPlaying => {
            let value: u32 = 0;
            env.mem.write(out_data.cast(), value);
        }
        kAudioSessionProperty_AudioCategory => {
            let value: u32 = state.audio_session_category;
            env.mem.write(out_data.cast(), value);
        }
        kAudioSessionProperty_CurrentHardwareSampleRate => {
            let value: f64 = state.current_hardware_sample_rate;
            env.mem.write(out_data.cast(), value);
        }
        kAudioSessionProperty_CurrentHardwareOutputNumberChannels => {
            let value: u32 = state.current_hardware_output_number_channels;
            env.mem.write(out_data.cast(), value);
        }
        kAudioSessionProperty_CurrentHardwareOutputVolume => {
            let value: f32 = state.current_hardware_output_volume;
            env.mem.write(out_data.cast(), value);
        }
        kAudioSessionProperty_CurrentHardwareIOBufferDuration => {
            let value: f32 = state.current_hardware_io_buffer_duration;
            env.mem.write(out_data.cast(), value);
        }
        kAudioSessionProperty_AudioRoute => {
            // The built-in speaker, as on a device with nothing plugged in.
            // Apps may or may not release this string, so it's a static one,
            // which ignores releases.
            let value: CFStringRef = ns_string::get_static_str(env, "Speaker");
            env.mem.write(out_data.cast(), value);
        }
        kAudioSessionProperty_AudioInputAvailable => {
            let value: u32 = 0;
            env.mem.write(out_data.cast(), value);
        }
        _ => unreachable!(),
    }

    let result = 0; // success
    log_dbg!(
        "AudioSessionGetProperty({:?}, {:?} ({:?}), {:?} ({:?})) -> {:?})",
        in_ID,
        io_data_size,
        io_data_size_value,
        out_data,
        env.mem.bytes_at(out_data.cast(), io_data_size_value),
        result
    );
    result
}

fn AudioSessionSetProperty(
    env: &mut Environment,
    in_ID: AudioSessionPropertyID,
    in_data_size: u32,
    in_data: ConstVoidPtr,
) -> OSStatus {
    let required_size: GuestUSize = match in_ID {
        kAudioSessionProperty_AudioCategory => guest_size_of::<u32>(),
        kAudioSessionProperty_PreferredHardwareIOBufferDuration => guest_size_of::<f32>(),
        kAudioSessionProperty_PreferredHardwareSampleRate => guest_size_of::<f64>(),
        kAudioSessionProperty_OverrideAudioRoute |
        kAudioSessionProperty_OverrideCategoryMixWithOthers => guest_size_of::<u32>(),
        _ => unimplemented!("Unimplemented property ID: {}", debug_fourcc(in_ID)),
    };
    if in_data_size != required_size {
        log!("Warning: AudioSessionSetProperty() failed");
        return kAudioSessionBadPropertySizeError;
    }
    if in_ID == kAudioSessionProperty_OverrideAudioRoute {
        // The emulated route is already Speaker, also after clearing the override.
        let route = env.mem.read(in_data.cast::<u32>());
        return if route == 0 || route == fourcc(b"spkr") { 0 } else { -50 };
    }
    if in_ID == kAudioSessionProperty_AudioCategory {
        let value = env.mem.read(in_data.cast::<u32>());
        set_category(env, value);
        return 0;
    }
    if in_ID == kAudioSessionProperty_PreferredHardwareSampleRate {
        let rate = env.mem.read(in_data.cast::<f64>());
        return if set_sample_rate(env, rate) { 0 } else { -50 };
    }

    let result = 0; // success
    log!(
        "TODO: AudioSessionSetProperty({:?}, {:?}, {:?} ({:?})) -> {:?}",
        in_ID,
        in_data_size,
        in_data,
        env.mem.bytes_at(in_data.cast(), in_data_size),
        result
    );
    result
}

fn AudioSessionSetActive(_env: &mut Environment, active: bool) -> OSStatus {
    let result = 0; // success
    log!("TODO: AudioSessionSetActive({:?}) -> {:?}", active, result);
    result
}

fn AudioSessionAddPropertyListener(
    _env: &mut Environment,
    inID: AudioSessionPropertyID,
    inProc: AudioSessionPropertyListener,
    inClientData: MutVoidPtr,
) -> OSStatus {
    let result = 0; // success
    log!(
        "TODO: AudioSessionAddPropertyListener({:?}, {:?}, {:?}) -> {}",
        inID,
        inProc,
        inClientData,
        result
    );
    result
}
fn AudioSessionRemovePropertyListenerWithUserData(
    _env: &mut Environment,
    in_property_id: AudioSessionPropertyID,
    in_listener: AudioSessionPropertyListener,
    in_client_data: MutVoidPtr,
) -> OSStatus {
    let result = 0; // success
    log!(
        "TODO: AudioSessionRemovePropertyListenerWithUserData({:?}, {:?}, {:?}) -> {}",
        in_property_id,
        in_listener,
        in_client_data,
        result
    );
    result
}

/// Helper function to get AudioSession Property size by id
fn get_audio_session_property_size(in_ID: AudioSessionPropertyID) -> GuestUSize {
    match in_ID {
        kAudioSessionProperty_OtherAudioIsPlaying => guest_size_of::<u32>(),
        kAudioSessionProperty_AudioCategory => guest_size_of::<u32>(),
        kAudioSessionProperty_CurrentHardwareSampleRate => guest_size_of::<f64>(),
        kAudioSessionProperty_CurrentHardwareOutputNumberChannels => guest_size_of::<u32>(),
        kAudioSessionProperty_CurrentHardwareOutputVolume => guest_size_of::<f32>(),
        kAudioSessionProperty_CurrentHardwareIOBufferDuration => guest_size_of::<f32>(),
        kAudioSessionProperty_AudioRoute => guest_size_of::<CFStringRef>(),
        kAudioSessionProperty_AudioInputAvailable => guest_size_of::<u32>(),
        _ => unimplemented!("Unimplemented property ID: {}", debug_fourcc(in_ID)),
    }
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(AudioSessionInitialize(_, _, _, _)),
    export_c_func!(AudioSessionGetProperty(_, _, _)),
    export_c_func!(AudioSessionGetPropertySize(_, _)),
    export_c_func!(AudioSessionSetProperty(_, _, _)),
    export_c_func!(AudioSessionSetActive(_)),
    export_c_func!(AudioSessionAddPropertyListener(_, _, _)),
    export_c_func!(AudioSessionRemovePropertyListenerWithUserData(_, _, _)),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase28_category_shared_across_legacy_and_objc_calls() {
        use crate::objc::{id, msg, msg_class};
        let env = &mut Environment::new_fake_for_test_with_thread();
        env.bundle.set_fake_identity_for_test();
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;
        let session: id = msg_class![env; AVAudioSession sharedInstance];
        let size = env.mem.alloc_and_write(4u32);
        let value = env.mem.alloc_and_write(fourcc(b"ambi"));
        let prop = kAudioSessionProperty_AudioCategory;
        assert_eq!(category(env), fourcc(b"solo"));
        assert_eq!(AudioSessionSetProperty(env, prop, 2, value.cast_const().cast()), kAudioSessionBadPropertySizeError);
        assert_eq!(category(env), fourcc(b"solo"));
        assert_eq!(AudioSessionSetProperty(env, prop, 4, value.cast_const().cast()), 0);
        let name: id = msg![env; session category];
        assert_eq!(ns_string::to_rust_string(env, name), "AVAudioSessionCategoryAmbient");
        let playback = ns_string::get_static_str(env, "AVAudioSessionCategoryPlayback");
        let error: MutPtr<id> = crate::mem::Ptr::null();
        let ok: bool = msg![env; session setCategory:playback error:error];
        assert!(ok);
        assert_eq!(AudioSessionGetProperty(env, prop, size, value.cast()), 0);
        assert_eq!(env.mem.read(value), fourcc(b"medi"));
        assert_eq!(env.framework_state.audio_toolbox.audio_session.current_hardware_output_volume, 1.0);
    }

    #[test]
    fn phase32_audio_route_override() {
        let env = &mut Environment::new_fake_for_test();
        for (v, status) in [(0,0), (fourcc(b"spkr"),0), (1,-50)] {
            let ptr = env.mem.alloc_and_write(v).cast_const().cast();
            assert_eq!(AudioSessionSetProperty(env, fourcc(b"ovrd"), 4, ptr), status);
            assert_eq!(AudioSessionSetProperty(env, fourcc(b"ovrd"), 2, ptr), kAudioSessionBadPropertySizeError);
        }
    }

    #[test]
    fn audio_input_available_uses_historical_uint32_shape() {
        assert_eq!(
            get_audio_session_property_size(kAudioSessionProperty_AudioInputAvailable),
            guest_size_of::<u32>()
        );
        let mut env = Environment::new_fake_for_test();
        let size = env.mem.alloc_and_write(guest_size_of::<u32>());
        let value = env.mem.alloc_and_write(u32::MAX);
        assert_eq!(
            AudioSessionGetProperty(
                &mut env,
                kAudioSessionProperty_AudioInputAvailable,
                size,
                value.cast(),
            ),
            0
        );
        assert_eq!(env.mem.read(value), 0);
    }
}
