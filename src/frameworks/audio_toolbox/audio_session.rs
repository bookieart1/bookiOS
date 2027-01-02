/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `AudioSession.h` (Audio Session) // TODO: is this the real name?

use crate::abi::GuestFunction;
use crate::dyld::{export_c_func, FunctionExports};
use crate::frameworks::carbon_core::OSStatus;
use crate::frameworks::core_audio_types::fourcc;
use crate::frameworks::core_foundation::cf_run_loop::{CFRunLoopMode, CFRunLoopRef};
use crate::frameworks::core_foundation::cf_string::CFStringRef;
use crate::frameworks::foundation::ns_string;
use crate::mem::{guest_size_of, ConstVoidPtr, GuestUSize, MutPtr, MutVoidPtr};
use crate::Environment;

type AudioSessionInterruptionListener = GuestFunction;
type AudioSessionPropertyListener = GuestFunction;

const kAudioSessionUnsupportedPropertyError: OSStatus = fourcc(b"pty?") as _;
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

const kAudioSessionProperty_OtherMixableAudioShouldDuck: u32 = fourcc(b"duck");
const kAudioSessionCategory_SoloAmbientSound: u32 = fourcc(b"solo");
const kAudioSessionProperty_CurrentHardwareIOBufferDuration: u32 = fourcc(b"chbd");

pub struct State {
    audio_session_category: u32,
    pub current_hardware_sample_rate: f64,
    pub current_hardware_output_number_channels: u32,
    current_hardware_output_volume: f32,
    current_hardware_io_buffer_duration: f32,
    preferred_io_buffer_duration: f32,
    requested_buffer: bool,
    negotiated: bool,
    mix_override: u32,
    duck_others: u32,
    listeners: Vec<(u32, GuestFunction, MutVoidPtr)>,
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

pub(crate) fn buffer_duration(env: &Environment, preferred: bool) -> f64 {
    let state = &env.framework_state.audio_toolbox.audio_session;
    if preferred { state.preferred_io_buffer_duration as f64 }
    else { state.current_hardware_io_buffer_duration as f64 }
}

pub(crate) fn prefer_buffer_duration(env: &mut Environment, seconds: f32) -> bool {
    if !seconds.is_finite() || seconds <= 0.0 { return false; }
    let state = &mut env.framework_state.audio_toolbox.audio_session;
    state.preferred_io_buffer_duration = seconds;
    state.requested_buffer = true;
    true
}

// Negotiate the virtual output at start, leaving preference readback intact.
pub(super) fn begin_output(env: &mut Environment) {
    let state = &mut env.framework_state.audio_toolbox.audio_session;
    if !state.requested_buffer { return; }
    let rate = state.current_hardware_sample_rate;
    if !(8000.0..=192000.0).contains(&rate) { return; }
    let target = state.preferred_io_buffer_duration as f64 * rate;
    let frames = [64, 128, 256, 512, 1024].into_iter()
        .min_by(|&a, &b| (target - a as f64).abs().total_cmp(&(target - b as f64).abs())).unwrap();
    state.negotiated = true;
    state.current_hardware_io_buffer_duration = (frames as f64 / rate) as f32;
    if env.options.display_trace {
        log!("audio output preference={} rate={rate} frames={frames}", state.preferred_io_buffer_duration);
    }
}

pub(super) fn output_period(env: &Environment) -> Option<f64> {
    let state = &env.framework_state.audio_toolbox.audio_session;
    state.negotiated.then_some(state.current_hardware_io_buffer_duration as f64)
}

#[test]
fn phase33_buffer_negotiation() {
    let env = &mut Environment::new_fake_for_test();
    assert_eq!(output_period(env), None);
    assert!(prefer_buffer_duration(env, 0.012));
    begin_output(env);
    assert_eq!((output_period(env).unwrap() * 44100.0).round(), 512.0);
    assert_eq!(buffer_duration(env, true), 0.012f32 as f64);
}

pub(crate) fn category(env: &Environment) -> u32 {
    env.framework_state.audio_toolbox.audio_session.audio_session_category
}

pub(crate) fn set_category(env: &mut Environment, category: u32) {
    let state = &mut env.framework_state.audio_toolbox.audio_session;
    if state.audio_session_category != category {
        state.mix_override = 0;
        state.audio_session_category = category;
    }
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
            preferred_io_buffer_duration: 0.023220,
            requested_buffer: false,
            negotiated: false,
            mix_override: 0,
            duck_others: 0,
            listeners: Vec::new(),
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
    if out_data_size.is_null() { return -50; }
    let Some(size) = get_audio_session_property_size(in_ID) else { return kAudioSessionUnsupportedPropertyError; };
    env.mem.write(out_data_size, size);
    0 // Success
}

fn AudioSessionGetProperty(
    env: &mut Environment,
    in_ID: AudioSessionPropertyID,
    io_data_size: MutPtr<u32>,
    out_data: MutVoidPtr,
) -> OSStatus {
    if io_data_size.is_null() || out_data.is_null() { return -50; }
    let Some(required_size) = get_audio_session_property_size(in_ID) else { return kAudioSessionUnsupportedPropertyError; };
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
        kAudioSessionProperty_PreferredHardwareIOBufferDuration => {
            env.mem.write(out_data.cast(), state.preferred_io_buffer_duration);
        }
        kAudioSessionProperty_OtherMixableAudioShouldDuck => {
            env.mem.write(out_data.cast(), state.duck_others);
        }
        kAudioSessionProperty_OverrideCategoryMixWithOthers => {
            env.mem.write(out_data.cast(), state.mix_override);
        }
        kAudioSessionProperty_CurrentHardwareSampleRate
        | kAudioSessionProperty_PreferredHardwareSampleRate => {
            let value: f64 = state.current_hardware_sample_rate;
            env.mem.write(out_data.cast(), value);
        }
        key if key == fourcc(b"chic") => env.mem.write(out_data.cast(), 0u32),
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
        kAudioSessionProperty_OverrideCategoryMixWithOthers |
        kAudioSessionProperty_OtherMixableAudioShouldDuck => guest_size_of::<u32>(),
        _ => return kAudioSessionUnsupportedPropertyError,
    };
    if in_data_size != required_size {
        log!("Warning: AudioSessionSetProperty() failed");
        return kAudioSessionBadPropertySizeError;
    }
    if in_data.is_null() { return -50; }
    if in_ID == kAudioSessionProperty_PreferredHardwareIOBufferDuration {
        let seconds = env.mem.read(in_data.cast::<f32>());
        return if prefer_buffer_duration(env, seconds) { 0 } else { -50 };
    }
    if in_ID == kAudioSessionProperty_OtherMixableAudioShouldDuck {
        let value = env.mem.read(in_data.cast::<u32>());
        if value > 1 { return -50; }
        // There is no second guest audio session to attenuate.
        let state = &mut env.framework_state.audio_toolbox.audio_session;
        state.duck_others = value;
        if value == 1 && state.audio_session_category == fourcc(b"medi") {
            state.mix_override = 1;
        }
        return 0;
    }
    if in_ID == kAudioSessionProperty_OverrideCategoryMixWithOthers {
        let value = env.mem.read(in_data.cast::<u32>());
        if value > 1 { return -50; }
        let state = &mut env.framework_state.audio_toolbox.audio_session;
        if value != 0 && ![fourcc(b"medi"), fourcc(b"plar")].contains(&state.audio_session_category) {
            return kAudioSessionUnsupportedPropertyError;
        }
        state.mix_override = value;
        return 0;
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
    debug_assert_eq!(in_ID, kAudioSessionProperty_PreferredHardwareSampleRate);
    let rate = env.mem.read(in_data.cast::<f64>());
    if set_sample_rate(env, rate) { 0 } else { -50 }
}

fn AudioSessionSetActive(_env: &mut Environment, active: bool) -> OSStatus {
    let result = 0; // success
    log!("TODO: AudioSessionSetActive({:?}) -> {:?}", active, result);
    result
}

// The virtual route, gain and channel counts are fixed. Registration
// alone is not a route change. Never synthesize one on category writes.
fn listener_property(key: u32) -> bool {
    [fourcc(b"roch"), fourcc(b"chic"), fourcc(b"choc"), fourcc(b"chov"),
     fourcc(b"aiav"), fourcc(b"died")].contains(&key)
}

fn AudioSessionAddPropertyListener(
    env: &mut Environment, key: u32, callback: AudioSessionPropertyListener, data: MutVoidPtr,
) -> OSStatus {
    if !listener_property(key) { return kAudioSessionUnsupportedPropertyError; }
    if callback.to_ptr().is_null() { return -50; }
    let entries = &mut env.framework_state.audio_toolbox.audio_session.listeners;
    if !entries.iter().any(|&(k, f, p)| k == key && f.to_ptr() == callback.to_ptr() && p == data) {
        entries.push((key, callback, data));
    }
    0
}

fn AudioSessionRemovePropertyListenerWithUserData(
    env: &mut Environment, key: u32, callback: AudioSessionPropertyListener, data: MutVoidPtr,
) -> OSStatus {
    if !listener_property(key) { return kAudioSessionUnsupportedPropertyError; }
    if callback.to_ptr().is_null() { return -50; }
    env.framework_state.audio_toolbox.audio_session.listeners.retain(|&(k, f, p)|
        k != key || f.to_ptr() != callback.to_ptr() || p != data);
    0
}

fn AudioSessionRemovePropertyListener(env: &mut Environment, key: u32) -> OSStatus {
    if !listener_property(key) { return kAudioSessionUnsupportedPropertyError; }
    env.framework_state.audio_toolbox.audio_session.listeners.retain(|&(k, _, _)| k != key);
    0
}

#[test]
fn listener_removal_distinguishes_context_and_property() {
    let env = &mut Environment::new_fake_for_test();
    let f = GuestFunction::from_addr_with_thumb_bit(0x1001);
    let a = env.mem.alloc_and_write(0u32).cast();
    let b = MutVoidPtr::null();
    let route = fourcc(b"roch");
    for (key, data) in [(route,a), (route,a), (route,b), (fourcc(b"chov"),a)] {
        assert_eq!(AudioSessionAddPropertyListener(env,key,f,data),0);
    }
    assert_eq!(env.framework_state.audio_toolbox.audio_session.listeners.len(),3);
    assert_eq!(AudioSessionRemovePropertyListenerWithUserData(env,route,f,a),0);
    let remaining = &env.framework_state.audio_toolbox.audio_session.listeners;
    assert_eq!(remaining.len(),2);
    assert_eq!(remaining[0].2,b);
    assert_eq!(AudioSessionRemovePropertyListener(env,route),0);
    assert_eq!(env.framework_state.audio_toolbox.audio_session.listeners.len(),1);
}

/// Helper function to get AudioSession Property size by id
fn get_audio_session_property_size(in_ID: AudioSessionPropertyID) -> Option<GuestUSize> {
    Some(match in_ID {
        kAudioSessionProperty_OtherAudioIsPlaying => guest_size_of::<u32>(),
        kAudioSessionProperty_AudioCategory => guest_size_of::<u32>(),
        kAudioSessionProperty_PreferredHardwareIOBufferDuration => guest_size_of::<f32>(),
        kAudioSessionProperty_OverrideCategoryMixWithOthers |
        kAudioSessionProperty_OtherMixableAudioShouldDuck => guest_size_of::<u32>(),
        kAudioSessionProperty_PreferredHardwareSampleRate
        | kAudioSessionProperty_CurrentHardwareSampleRate => guest_size_of::<f64>(),
        key if key == fourcc(b"chic") => guest_size_of::<u32>(),
        kAudioSessionProperty_CurrentHardwareOutputNumberChannels => guest_size_of::<u32>(),
        kAudioSessionProperty_CurrentHardwareOutputVolume => guest_size_of::<f32>(),
        kAudioSessionProperty_CurrentHardwareIOBufferDuration => guest_size_of::<f32>(),
        kAudioSessionProperty_AudioRoute => guest_size_of::<CFStringRef>(),
        kAudioSessionProperty_AudioInputAvailable => guest_size_of::<u32>(),
        _ => return None,
    })
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(AudioSessionInitialize(_, _, _, _)),
    export_c_func!(AudioSessionGetProperty(_, _, _)),
    export_c_func!(AudioSessionGetPropertySize(_, _)),
    export_c_func!(AudioSessionSetProperty(_, _, _)),
    export_c_func!(AudioSessionSetActive(_)),
    export_c_func!(AudioSessionAddPropertyListener(_, _, _)),
    export_c_func!(AudioSessionRemovePropertyListener(_)),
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
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let error_slot = env.mem.alloc_and_write(id::from_bits(42));
        let original: f64 = msg![env; session IOBufferDuration];
        let ok: bool = msg![env; session setPreferredIOBufferDuration:0.01f64 error:error_slot];
        assert!(ok && env.mem.read(error_slot).is_null());
        let seconds = env.mem.alloc_and_write(0.0f32);
        let capacity = env.mem.alloc_and_write(4u32);
        assert_eq!(AudioSessionGetProperty(env, fourcc(b"iobd"), capacity, seconds.cast()), 0);
        assert_eq!(env.mem.read(seconds), 0.01);
        let ok: bool = msg![env; session setPreferredIOBufferDuration:(-1.0f64) error:error_slot];
        assert!(!ok && !env.mem.read(error_slot).is_null());
        let preferred: f64 = msg![env; session preferredIOBufferDuration];
        let actual: f64 = msg![env; session IOBufferDuration];
        assert_eq!(preferred, 0.01f32 as f64);
        assert_eq!(actual, original);
        crate::objc::release(env, pool);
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
            Some(guest_size_of::<u32>())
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

#[test]
fn phase33_audio_session_preference_roundtrip() {
    let env = &mut Environment::new_fake_for_test();
    let duration = fourcc(b"iobd");
    let size = env.mem.alloc_and_write(0u32);
    let out = env.mem.alloc_and_write(0f32);
    for seconds in [0.012f32, -1.0, f32::NAN, f32::INFINITY] {
        let data = env.mem.alloc_and_write(seconds).cast_const().cast();
        assert_eq!(AudioSessionSetProperty(env, duration, 4, data),
            if seconds == 0.012 { 0 } else { -50 });
        assert_eq!(AudioSessionGetPropertySize(env, duration, size), 0);
        assert_eq!(env.mem.read(size), 4);
        assert_eq!(AudioSessionGetProperty(env, duration, size, out.cast()), 0);
        assert_eq!(env.mem.read(out), 0.012);
    }
    assert_eq!(AudioSessionGetProperty(env, fourcc(b"chbd"), size, out.cast()), 0);
    assert_eq!(env.mem.read(out), 0.023220);
    env.mem.write(size, 2);
    assert_eq!(AudioSessionGetProperty(env, duration, size, out.cast()), kAudioSessionBadPropertySizeError);
    assert_eq!(env.mem.read(out), 0.023220);
    let rate = env.mem.alloc_and_write(48000f64);
    let result = env.mem.alloc_and_write(0f64);
    let key = fourcc(b"hwsr");
    assert_eq!(AudioSessionSetProperty(env, key, 8, rate.cast_const().cast()), 0);
    assert_eq!(AudioSessionGetPropertySize(env, key, size), 0);
    assert_eq!(env.mem.read(size), 8);
    assert_eq!(AudioSessionGetProperty(env, key, size, result.cast()), 0);
    assert_eq!(env.mem.read(result), 48000.0);
}

#[test]
fn phase33_session_mixing_flags_are_distinct() {
    let env = &mut Environment::new_fake_for_test();
    let size = env.mem.alloc_and_write(4u32);
    let out = env.mem.alloc_and_write(0u32);
    for (id, value, status) in [(fourcc(b"duck"),1u32,0), (fourcc(b"cmix"),0,0), (fourcc(b"duck"),2,-50)] {
        let input = env.mem.alloc_and_write(value);
        assert_eq!(AudioSessionSetProperty(env,id,4,input.cast_const().cast()),status);
    }
    for (key, value) in [(fourcc(b"duck"),1), (fourcc(b"cmix"),0)] {
        assert_eq!(AudioSessionGetPropertySize(env,key,size),0);
        assert_eq!(AudioSessionGetProperty(env,key,size,out.cast()),0);
        assert_eq!(env.mem.read(out),value);
    }
}

#[test]
fn phase33_audio_property_failure_preserves_buffers() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let size = env.mem.alloc_and_write(4u32);
    let out = env.mem.alloc_and_write(42u32);
    let unknown = fourcc(b"????");
    let error = kAudioSessionUnsupportedPropertyError;
    assert_eq!(AudioSessionGetPropertySize(env, unknown, size), error);
    assert_eq!(AudioSessionGetProperty(env, unknown, size, out.cast()), error);
    for prop in [unknown, kAudioSessionProperty_CurrentHardwareOutputVolume] {
        assert_eq!(AudioSessionSetProperty(env, prop, 4, out.cast_const().cast()), error);
    }
    assert_eq!(env.mem.read(size), 4);
    assert_eq!(env.mem.read(out), 42);
    env.mem.free(size.cast());
    env.mem.free(out.cast());
}
