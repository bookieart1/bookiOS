/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `AudioUnit.h` (Audio Unit Services)
//!
//! [Audio Unit Programming Guide](https://developer.apple.com/library/archive/documentation/MusicAudio/Conceptual/AudioUnitProgrammingGuide/TheAudioUnit/TheAudioUnit.html)

use std::time::Instant;

use crate::audio::openal::al_types::{ALuint, ALvoid};
use crate::audio::openal::AL_BUFFERS_PROCESSED;

use crate::abi::CallFromHost;
use crate::dyld::FunctionExports;
use crate::environment::Environment;
use crate::export_c_func;
use crate::frameworks::audio_toolbox::audio_components;
use crate::frameworks::audio_toolbox::audio_queue::{
    is_supported_audio_format, log_if_broken_audio_format,
};
use crate::frameworks::carbon_core::{paramErr, OSStatus};
use crate::frameworks::core_audio_types::{
    kAudioTimeStampHostTimeValid, kAudioTimeStampSampleTimeValid, AudioStreamBasicDescription,
    AudioTimeStamp,
};
use crate::frameworks::core_foundation::cf_run_loop::CFRunLoopGetMain;
use crate::frameworks::foundation::ns_run_loop;
use crate::mem::{guest_size_of, ConstVoidPtr, MutPtr, MutVoidPtr, SafeRead};

use super::audio_components::{AURenderCallbackStruct, AudioComponentInstance};
use super::audio_queue::decode_buffer;
use super::audio_session;

pub type AudioUnit = AudioComponentInstance;
type AudioUnitPropertyID = u32;
type AudioUnitScope = u32;
type AudioUnitElement = u32;

#[repr(C, packed)]
pub struct AudioBufferList<const COUNT: usize> {
    pub number_buffers: u32,
    pub buffers: [AudioBuffer; COUNT],
}
unsafe impl SafeRead for AudioBufferList<1> {}
unsafe impl SafeRead for AudioBufferList<2> {}

#[repr(C, packed)]
pub struct AudioBuffer {
    pub number_channels: u32,
    pub data_byte_size: u32,
    pub data: MutVoidPtr,
}

// TODO: Other scopes
const kAudioUnitScope_Global: AudioUnitScope = 0;
const kAudioUnitScope_Input: AudioUnitScope = 1;
const kAudioUnitScope_Output: AudioUnitScope = 2;

const kAudioUnitProperty_ClassInfo: AudioUnitPropertyID = 0;
const kAudioUnitProperty_SampleRate: AudioUnitPropertyID = 2;
const kAudioUnitProperty_SetRenderCallback: AudioUnitPropertyID = 23;
const kAudioUnitProperty_MaximumFramesPerSlice: AudioUnitPropertyID = 14;
const kAudioUnitProperty_StreamFormat: AudioUnitPropertyID = 8;
const kAudioUnitProperty_MakeConnection: AudioUnitPropertyID = 1;
const kAudioUnitProperty_ElementCount: AudioUnitPropertyID = 11;

const kAudioUnitProperty_ShouldAllocateBuffer: AudioUnitPropertyID = 51;

const kAudioOutputUnitProperty_IsRunning: AudioUnitPropertyID = 2001;
const kAudioOutputUnitProperty_EnableIO: AudioUnitPropertyID = 2003;
const kAudioOutputUnitProperty_SetInputCallback: AudioUnitPropertyID = 2005;

// AudioUnit error returned when a property is used with a scope on which it
// is not valid. kAudioUnitProperty_ClassInfo is defined only on global scope.
const kAudioUnitErr_InvalidScope: OSStatus = -10866;

// VoiceProcessingIO only.
const kAUVoiceIOProperty_BypassVoiceProcessing: AudioUnitPropertyID = 2100;
const kAUVoiceIOProperty_VoiceProcessingEnableAGC: AudioUnitPropertyID = 2101;
const kAUVoiceIOProperty_DuckNonVoiceAudio: AudioUnitPropertyID = 2102;

/// Output units' element (bus) 0 is the speaker, element 1 the microphone.
const OUTPUT_ELEMENT: AudioUnitElement = 0;
const INPUT_ELEMENT: AudioUnitElement = 1;

const kAudioUnitRenderAction_PreRender: u32 = 1 << 2;
const kAudioUnitRenderAction_PostRender: u32 = 1 << 3;
const kAudioUnitRenderAction_PostRenderError: u32 = 1 << 8;

#[derive(Copy, Clone, Debug)]
#[repr(C, packed)]
struct AudioUnitConnection {
    source_audio_unit: AudioUnit,
    source_output_number: u32,
    dest_input_number: u32,
}
unsafe impl SafeRead for AudioUnitConnection {}

fn AudioUnitAddRenderNotify(
    env: &mut Environment,
    in_unit: AudioUnit,
    in_proc: audio_components::AURenderCallback,
    in_proc_user_data: MutVoidPtr,
) -> OSStatus {
    if in_proc.to_ptr().is_null() {
        return paramErr;
    }
    let Some(host) = audio_components::State::get(&mut env.framework_state)
        .audio_component_instances
        .get_mut(&in_unit)
    else {
        return paramErr;
    };
    host.render_notifies.push(AURenderCallbackStruct {
        input_proc: in_proc,
        input_proc_ref_con: in_proc_user_data.cast_const(),
    });
    0
}

fn AudioUnitRemoveRenderNotify(
    env: &mut Environment,
    in_unit: AudioUnit,
    in_proc: audio_components::AURenderCallback,
    in_proc_user_data: MutVoidPtr,
) -> OSStatus {
    let Some(host) = audio_components::State::get(&mut env.framework_state)
        .audio_component_instances
        .get_mut(&in_unit)
    else {
        return paramErr;
    };
    let Some(index) = host.render_notifies.iter().position(|notify| {
        notify.input_proc.addr_with_thumb_bit() == in_proc.addr_with_thumb_bit()
            && notify.input_proc_ref_con.to_bits() == in_proc_user_data.to_bits()
    }) else {
        return paramErr;
    };
    host.render_notifies.remove(index);
    0
}

pub(super) fn AudioUnitInitialize(env: &mut Environment, in_unit: AudioUnit) -> OSStatus {
    let Some(kind) = audio_components::State::get(&mut env.framework_state)
        .audio_component_instances
        .get(&in_unit)
        .map(|host| host.kind)
    else {
        return paramErr;
    };
    if kind == audio_components::AudioComponentKind::Output {
        let run_loop = CFRunLoopGetMain(env);
        ns_run_loop::add_audio_unit(env, run_loop, in_unit);
    }
    0 // success
}

pub(super) fn AudioUnitUninitialize(env: &mut Environment, in_unit: AudioUnit) -> OSStatus {
    if rendering(env, in_unit) { return CANNOT_DO_IN_CURRENT_CONTEXT; }
    let Some(kind) = audio_components::State::get(&mut env.framework_state)
        .audio_component_instances
        .get(&in_unit)
        .map(|host| host.kind)
    else {
        return paramErr;
    };
    if kind == audio_components::AudioComponentKind::Mixer3D {
        return 0;
    }
    let run_loop = CFRunLoopGetMain(env);
    let status = AudioOutputUnitStop(env, in_unit);
    if status != 0 { return status; }
    match ns_run_loop::remove_audio_unit(env, run_loop, in_unit) {
        Ok(_) => 0,
        Err(_) => paramErr, // TODO: handle different errors
    }
}

fn stream_format_for_element(
    host: &audio_components::AudioComponentInstanceHostObject,
    scope: AudioUnitScope,
    element: AudioUnitElement,
) -> Option<AudioStreamBasicDescription> {
    match (host.kind, scope, element) {
        (_, kAudioUnitScope_Global, OUTPUT_ELEMENT) => Some(host.global_stream_format),
        (_, kAudioUnitScope_Output, OUTPUT_ELEMENT) => Some(
            host.output_stream_format
                .unwrap_or(host.global_stream_format),
        ),
        (audio_components::AudioComponentKind::Output, kAudioUnitScope_Input, OUTPUT_ELEMENT) => {
            Some(
                host.input_stream_format
                    .unwrap_or(host.global_stream_format),
            )
        }
        // RemoteIO's second element is its input side. Microphone rendering is
        // not implemented, but querying the existing bus format is valid and
        // does not promise that capture will succeed.
        (audio_components::AudioComponentKind::Output, kAudioUnitScope_Input, INPUT_ELEMENT)
        | (audio_components::AudioComponentKind::Output, kAudioUnitScope_Output, INPUT_ELEMENT) => {
            Some(host.global_stream_format)
        }
        (audio_components::AudioComponentKind::Mixer3D, kAudioUnitScope_Input, element)
            if element < host.input_element_count =>
        {
            let mut mono = host.global_stream_format;
            mono.channels_per_frame = 1;
            mono.format_flags = 9;
            Some(host.mixer_input_stream_formats[element as usize].unwrap_or(mono))
        }
        _ => None,
    }
}

pub(super) fn AudioUnitSetProperty(
    env: &mut Environment,
    in_unit: AudioUnit,
    in_id: AudioUnitPropertyID,
    in_scope: AudioUnitScope,
    in_element: AudioUnitElement,
    in_data: ConstVoidPtr,
    in_data_size: u32,
) -> OSStatus {
    if env.options.display_trace {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        if COUNT.fetch_add(1, Ordering::Relaxed) < 24 {
            log!("unit-set {in_unit:?} property={in_id} scope={in_scope} bus={in_element} size={in_data_size}");
        }
    }
    // The current slice owns a snapshot of the source and its bus count.
    // Guest callbacks can reenter here. Keep topology stable until they
    // return, including direct connections made outside AUGraph.
    if matches!(in_id, kAudioUnitProperty_MakeConnection | kAudioUnitProperty_ElementCount
        | kAudioUnitProperty_MaximumFramesPerSlice)
        && rendering(env, in_unit)
    {
        return CANNOT_DO_IN_CURRENT_CONTEXT;
    }
    if in_id == kAudioUnitProperty_MakeConnection {
        if !matches!(in_scope, kAudioUnitScope_Global | kAudioUnitScope_Input)
            || in_data_size != guest_size_of::<AudioUnitConnection>()
        {
            return paramErr;
        }
        let connection = env.mem.read(in_data.cast::<AudioUnitConnection>());
        let source = connection.source_audio_unit;
        let source_output = connection.source_output_number;
        let dest_input = connection.dest_input_number;
        let state = audio_components::State::get(&mut env.framework_state);
        if source_output != 0
            || dest_input != in_element
            || !state.audio_component_instances.contains_key(&source)
        {
            return paramErr;
        }
        let Some(destination) = state.audio_component_instances.get_mut(&in_unit) else {
            return paramErr;
        };
        destination.connected_source = Some(source);
        log_dbg!(
            "AudioUnitSetProperty({:?}, kAudioUnitProperty_MakeConnection, source={:?}, source-output={}, dest-input={}) -> 0",
            in_unit,
            source,
            source_output,
            dest_input
        );
        return 0;
    }

    let Some(host_object) = audio_components::State::get(&mut env.framework_state)
        .audio_component_instances
        .get_mut(&in_unit)
    else {
        return paramErr;
    };

    let result;
    match in_id {
        kAudioUnitProperty_MaximumFramesPerSlice => {
            if in_scope != kAudioUnitScope_Global { return kAudioUnitErr_InvalidScope; }
            if in_element != OUTPUT_ELEMENT || in_data.is_null()
                || in_data_size != guest_size_of::<u32>() { return paramErr; }
            let frames = env.mem.read(in_data.cast::<u32>());
            if frames == 0 { return paramErr; }
            host_object.maximum_frames_per_slice = frames;
            result = 0;
        }
        kAudioUnitProperty_ClassInfo if in_scope != kAudioUnitScope_Global => {
            result = kAudioUnitErr_InvalidScope;
            log_dbg!(
                "AudioUnitSetProperty({:?}, kAudioUnitProperty_ClassInfo, {:?}, {:?}, {:?}, {:?}) -> {:?}",
                in_unit,
                in_scope,
                in_element,
                in_data,
                in_data_size,
                result
            );
        }
        kAudioUnitProperty_SetRenderCallback => {
            if !matches!(in_scope, kAudioUnitScope_Global | kAudioUnitScope_Input)
                || in_data.is_null()
                || in_data_size != guest_size_of::<AURenderCallbackStruct>()
            {
                return paramErr;
            }
            let render_callback = env.mem.read(in_data.cast::<AURenderCallbackStruct>());
            let callback =
                (!render_callback.input_proc.to_ptr().is_null()).then_some(render_callback);
            if host_object.kind == audio_components::AudioComponentKind::Mixer3D {
                let Some(slot) = host_object.mixer_callbacks.get_mut(in_element as usize) else {
                    return paramErr;
                };
                *slot = callback;
                host_object.mixer_fraction[in_element as usize] = 0.0;
            } else if in_element == OUTPUT_ELEMENT {
                host_object.render_callback = callback;
            } else {
                return paramErr;
            }
            result = 0;
            log_dbg!("AudioUnitSetProperty({:?}, kAudioUnitProperty_SetRenderCallback, {:?}, {:?}, {:?}, {:?}) -> {:?}", in_unit, in_scope, in_element, render_callback, in_data_size, result);
        }
        kAudioUnitProperty_ElementCount => {
            if host_object.kind != audio_components::AudioComponentKind::Mixer3D
                || in_scope != kAudioUnitScope_Input
                || in_element != OUTPUT_ELEMENT
                || in_data_size != guest_size_of::<u32>()
            {
                result = paramErr;
            } else {
                let count = env.mem.read(in_data.cast::<u32>());
                if count == 0 || count > 4096 {
                    result = paramErr;
                } else {
                    host_object.input_element_count = count;
                    host_object.mixer_fraction.resize(count as usize, 0.0);
                    host_object.mixer_callbacks.resize(count as usize, None);
                    host_object
                        .mixer_parameters
                        .resize(count as usize, [0., 0., 1., 0., 1., 1.]);
                    host_object
                        .mixer_input_stream_formats
                        .resize(count as usize, None);
                    result = 0;
                }
            }
            log_dbg!(
                "AudioUnitSetProperty({:?}, kAudioUnitProperty_ElementCount, {:?}, {:?}, ..., {:?}) -> {:?}",
                in_unit,
                in_scope,
                in_element,
                in_data_size,
                result
            );
        }
        kAudioUnitProperty_StreamFormat
            if host_object.kind == audio_components::AudioComponentKind::Output
                && in_element == INPUT_ELEMENT =>
        {
            // The format the app wants microphone input in.
            result = if in_data_size == guest_size_of::<AudioStreamBasicDescription>() {
                0
            } else {
                paramErr
            };
            log!("TODO: Ignoring AudioUnitSetProperty({:?}, kAudioUnitProperty_StreamFormat, {:?}, {:?}, ...) for microphone input, which isn't supported", in_unit, in_scope, in_element);
        }
        kAudioUnitProperty_SampleRate | kAudioUnitProperty_StreamFormat => {
            if in_data.is_null() { return paramErr; }
            let stream_format = if in_id == kAudioUnitProperty_SampleRate {
                if in_data_size != guest_size_of::<f64>() { return paramErr; }
                let rate = env.mem.read(in_data.cast::<f64>());
                if !rate.is_finite() || rate <= 0.0 { return paramErr; }
                let Some(mut fmt) = stream_format_for_element(host_object, in_scope, in_element)
                    else { return paramErr };
                fmt.sample_rate = rate;
                fmt
            } else {
                if in_data_size != guest_size_of::<AudioStreamBasicDescription>() { return paramErr; }
                env.mem.read(in_data.cast::<AudioStreamBasicDescription>())
            };
            if env.options.display_trace {
                log!("unit-format {:?} scope={in_scope} bus={in_element} {:?}", host_object.kind, stream_format);
            }
            log_if_broken_audio_format(&stream_format);
            result = match (host_object.kind, in_scope, in_element) {
                (_, kAudioUnitScope_Global, OUTPUT_ELEMENT) => {
                    host_object.global_stream_format = stream_format;
                    0
                }
                (_, kAudioUnitScope_Output, OUTPUT_ELEMENT) => {
                    host_object.output_stream_format = Some(stream_format);
                    0
                }
                (
                    audio_components::AudioComponentKind::Output,
                    kAudioUnitScope_Input,
                    OUTPUT_ELEMENT,
                ) => {
                    host_object.input_stream_format = Some(stream_format);
                    0
                }
                (audio_components::AudioComponentKind::Mixer3D, kAudioUnitScope_Input, element)
                    if element < host_object.input_element_count =>
                {
                    host_object.mixer_input_stream_formats[element as usize] = Some(stream_format);
                    0
                }
                _ => paramErr,
            };
            log_dbg!("AudioUnitSetProperty({:?}, kAudioUnitProperty_StreamFormat, {:?}, {:?}, {:?}, {:?}) -> {:?}", in_unit, in_scope, in_element, stream_format, in_data_size, result);
        }
        kAudioOutputUnitProperty_EnableIO => {
            assert_eq!(in_data_size, guest_size_of::<u32>());
            let enabled = env.mem.read(in_data.cast::<u32>());
            if (in_scope, in_element) == (kAudioUnitScope_Input, INPUT_ELEMENT) {
                // Microphone input. It's accepted, but the app never gets any.
                log!("TODO: Ignoring AudioUnitSetProperty({:?}, kAudioOutputUnitProperty_EnableIO, ...) = {} for microphone input, which isn't supported", in_unit, enabled);
            } else {
                assert_eq!(
                    (in_scope, in_element),
                    (kAudioUnitScope_Output, OUTPUT_ELEMENT)
                );
                // Output is enabled by default.
                assert_eq!(enabled, 1);
            }
            result = 0;
            log_dbg!("AudioUnitSetProperty({:?}, kAudioOutputUnitProperty_EnableIO, {:?}, {:?}, {:?}, {:?}) -> {:?}", in_unit, in_scope, in_element, enabled, in_data_size, result);
        }
        kAudioOutputUnitProperty_SetInputCallback
        | kAudioUnitProperty_ShouldAllocateBuffer
        | kAUVoiceIOProperty_BypassVoiceProcessing
        | kAUVoiceIOProperty_VoiceProcessingEnableAGC
        | kAUVoiceIOProperty_DuckNonVoiceAudio => {
            // Microphone input and voice processing, which aren't supported.
            result = 0;
            log!(
                "TODO: Ignoring AudioUnitSetProperty({:?}, {}, {:?}, {:?}, ...)",
                in_unit,
                in_id,
                in_scope,
                in_element
            );
        }
        _ => unimplemented!(
            "AudioUnitSetProperty() for property {}, scope {}, element {}",
            in_id,
            in_scope,
            in_element
        ),
    };

    result
}

fn AudioUnitGetProperty(
    env: &mut Environment,
    in_unit: AudioUnit,
    in_id: AudioUnitPropertyID,
    in_scope: AudioUnitScope,
    in_element: AudioUnitElement,
    out_data: MutVoidPtr,
    io_data_size: MutPtr<u32>,
) -> OSStatus {
    if env.options.display_trace {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        if COUNT.fetch_add(1, Ordering::Relaxed) < 24 {
            log!("unit-get {in_unit:?} property={in_id} scope={in_scope} bus={in_element}");
        }
    }
    let Some(host_object) = audio_components::State::get(&mut env.framework_state)
        .audio_component_instances
        .get_mut(&in_unit)
    else {
        return paramErr;
    };

    match in_id {
        kAudioOutputUnitProperty_IsRunning => {
            if host_object.kind != audio_components::AudioComponentKind::Output
                || in_scope != kAudioUnitScope_Global
                || in_element != OUTPUT_ELEMENT
                || io_data_size.is_null()
                || out_data.is_null()
                || env.mem.read(io_data_size) < guest_size_of::<u32>()
            {
                return paramErr;
            }
            let running = u32::from(host_object.started);
            env.mem.write(out_data.cast(), running);
            env.mem.write(io_data_size, guest_size_of::<u32>());
        }
        kAudioUnitProperty_ElementCount => {
            if in_element != OUTPUT_ELEMENT {
                return paramErr;
            }
            assert_eq!(env.mem.read(io_data_size), guest_size_of::<u32>());
            let count = match (host_object.kind, in_scope) {
                (audio_components::AudioComponentKind::Mixer3D, kAudioUnitScope_Input) => {
                    host_object.input_element_count
                }
                (_, kAudioUnitScope_Global | kAudioUnitScope_Output) => 1,
                _ => return paramErr,
            };
            env.mem.write(out_data.cast(), count);
            env.mem.write(io_data_size, guest_size_of::<u32>());
        }
        kAudioUnitProperty_MaximumFramesPerSlice => {
            if in_scope != kAudioUnitScope_Global { return kAudioUnitErr_InvalidScope; }
            if in_element != OUTPUT_ELEMENT || io_data_size.is_null() || out_data.is_null()
                || env.mem.read(io_data_size) < guest_size_of::<u32>() {
                return paramErr;
            }
            let max_frames: u32 = host_object.maximum_frames_per_slice;
            env.mem.write(out_data.cast(), max_frames);
            env.mem.write(io_data_size.cast(), guest_size_of::<u32>());
        }
        kAudioUnitProperty_StreamFormat => {
            if io_data_size.is_null() || out_data.is_null()
                || env.mem.read(io_data_size) < guest_size_of::<AudioStreamBasicDescription>() {
                return paramErr;
            }
            let Some(stream_format) = stream_format_for_element(host_object, in_scope, in_element)
            else {
                return paramErr;
            };
            env.mem.write(out_data.cast(), stream_format);
            env.mem.write(
                io_data_size.cast(),
                guest_size_of::<AudioStreamBasicDescription>(),
            );
        }
        kAudioUnitProperty_SampleRate => {
            if io_data_size.is_null() || out_data.is_null()
                || env.mem.read(io_data_size) < guest_size_of::<f64>() { return paramErr; }
            let Some(stream_format) = stream_format_for_element(host_object, in_scope, in_element)
            else {
                return paramErr;
            };
            let sample_rate = stream_format.sample_rate;
            env.mem.write(out_data.cast(), sample_rate);
            env.mem.write(io_data_size.cast(), guest_size_of::<f64>());
        }
        _ => unimplemented!("in_id {}", in_id),
    };
    0 // success
}

// A guest callback may try to dispose its own graph while render_audio_unit
// still owns the output source and temporary buffers.
pub(super) fn rendering(env: &mut Environment, unit: AudioUnit) -> bool {
    audio_components::State::get(&mut env.framework_state).audio_component_instances.iter()
        .any(|(&key, host)| host.is_running_handler && (key == unit || host.connected_source == Some(unit)))
}

pub(super) const CANNOT_DO_IN_CURRENT_CONTEXT: OSStatus = -10863;

pub(super) fn AudioOutputUnitStart(env: &mut Environment, ci: AudioUnit) -> OSStatus {
    let Some(host) = audio_components::State::get(&mut env.framework_state)
        .audio_component_instances.get(&ci) else { return paramErr };
    if host.kind != audio_components::AudioComponentKind::Output { return paramErr; }
    if host.started { return 0; }
    audio_session::begin_output(env);
    let context = env
        .framework_state
        .audio_toolbox
        .make_al_context_current(env.openal_manager.as_mut());

    let mut source: ALuint = 0;
    unsafe {
        context.GenSources(1, &mut source);
        context.SourcePlay(source);
        assert_eq!(context.GetError(), 0);
    }

    let audio_components_state = audio_components::State::get(&mut env.framework_state);
    let audio_unit_state = audio_components_state
        .audio_component_instances
        .get_mut(&ci)
        .expect("validated Audio Unit disappeared");
    audio_unit_state.al_source = Some(source);
    audio_unit_state.last_render_time = Some(Instant::now());
    audio_unit_state.started = true;
    if env.options.display_trace {
        log!("unit-start {:?} callback={} connected={:?}", ci,
            audio_unit_state.render_callback.is_some(), audio_unit_state.connected_source);
    }

    let result = 0; // Success
    log_dbg!("AudioOutputUnitStart({:?}) -> {:?}", ci, result);
    result
}

pub(super) fn AudioOutputUnitStop(env: &mut Environment, ci: AudioUnit) -> OSStatus {
    if rendering(env, ci) { return CANNOT_DO_IN_CURRENT_CONTEXT; }
    let at_state = &mut env.framework_state.audio_toolbox;
    let audio_components_state = &mut at_state.audio_components;

    let result = if let Some(audio_unit_state) = audio_components_state
        .audio_component_instances
        .get_mut(&ci)
    {
        audio_unit_state.started = false;
        audio_unit_state.last_render_time = None;

        if let Some(al_source) = audio_unit_state.al_source {
            let context = at_state.al_context.make_al_context_current(env.openal_manager.as_mut());
            unsafe {
                context.DeleteSources(1, &al_source);
                assert_eq!(context.GetError(), 0);
            }
        }
        audio_unit_state.al_source = None;
        0 // success
    } else {
        paramErr
    };
    log_dbg!("AudioOutputUnitStop({:?}) -> {:?}", ci, result);
    result
}

// A rate change affects how many source frames the voice advances.
// Carry the fractional remainder separately for each mixer input.
fn voice_frames(frames: u32, rate: f32, fraction: &mut f64) -> u32 {
    let exact = f64::from(frames) * f64::from(rate) + *fraction;
    *fraction = exact.fract();
    exact.floor() as u32
}

fn stretch_voice(input: &[u8], frames: usize) -> Vec<u8> {
    let count = input.len() / 4;
    if count == 0 {
        return Vec::new();
    }
    let sample = |i: usize| f32::from_le_bytes(input[i * 4..i * 4 + 4].try_into().unwrap());
    let mut result = Vec::with_capacity(frames * 4);
    for i in 0..frames {
        let point = i as f64 * count as f64 / frames as f64;
        let index = point as usize;
        let left = sample(index);
        let right = sample((index + 1).min(count - 1));
        result.extend_from_slice(&(left + (right - left) * point.fract() as f32).to_le_bytes());
    }
    result
}

#[test]
fn variable_voice_rate_keeps_fractional_progress() {
    let mut fraction = 0.0;
    assert_eq!(voice_frames(3, 0.5, &mut fraction), 1);
    assert_eq!(voice_frames(3, 0.5, &mut fraction), 2);
    assert_eq!(voice_frames(3, 2.0, &mut fraction), 6);
    let input = [0.0f32, 1.0].map(f32::to_le_bytes).concat();
    assert_eq!(stretch_voice(&input, 4), [0.0f32, 0.5, 1.0, 1.0].map(f32::to_le_bytes).concat());
}

fn mix_mono(stereo: &mut [f32], mono: &[u8], db: f32, degrees: f32) {
    let gain = 10f32.powf(db.clamp(-120., 20.) / 20.);
    let pan = degrees.to_radians().sin();
    for (pair, sample) in stereo.chunks_exact_mut(2).zip(mono.chunks_exact(4)) {
        let v = f32::from_le_bytes(sample.try_into().unwrap()) * gain;
        if v.is_finite() {
            pair[0] += v * (1. - pan.max(0.));
            pair[1] += v * (1. + pan.min(0.));
        }
    }
}

fn parameter(
    env: &mut Environment,
    unit: AudioUnit,
    id: u32,
    scope: u32,
    bus: u32,
) -> Option<&mut f32> {
    let host = audio_components::State::get(&mut env.framework_state)
        .audio_component_instances
        .get_mut(&unit)?;
    match (host.kind, scope, id, bus) {
        (audio_components::AudioComponentKind::Output, 0, 14, 0) => Some(&mut host.volume),
        (audio_components::AudioComponentKind::Mixer3D, 1, 0 | 3 | 4 | 5, _) => host
            .mixer_parameters
            .get_mut(bus as usize)?
            .get_mut(id as usize),
        _ => None,
    }
}
fn AudioUnitSetParameter(
    env: &mut Environment,
    unit: AudioUnit,
    id: u32,
    scope: u32,
    bus: u32,
    value: f32,
    offset: u32,
) -> OSStatus {
    if env.options.display_trace {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        if COUNT.fetch_add(1, Ordering::Relaxed) < 24 {
            log!("unit-param {unit:?} id={id} scope={scope} bus={bus} value={value} offset={offset}");
        }
    }
    if !value.is_finite() || offset != 0 {
        return paramErr;
    }
    let Some(slot) = parameter(env, unit, id, scope, bus) else {
        return paramErr;
    };
    if id == 4 && !(0.5..=2.0).contains(&value) {
        return paramErr;
    }
    if id == 5 && value != 0.0 && value != 1.0 { return paramErr; }
    *slot = value;
    0
}
fn AudioUnitGetParameter(
    env: &mut Environment,
    unit: AudioUnit,
    id: u32,
    scope: u32,
    bus: u32,
    out: MutPtr<f32>,
) -> OSStatus {
    if out.is_null() {
        return paramErr;
    }
    let Some(value) = parameter(env, unit, id, scope, bus).copied() else {
        return paramErr;
    };
    env.mem.write(out, value);
    0
}

// Short polling sleeps can otherwise starve output before the first
// run-loop iteration. Never run a direct callback inside a guest mutex.
fn due_output(state: &audio_components::State, useconds: u32, period: Option<f64>) -> Option<AudioUnit> {
    let units = &state.audio_component_instances;
    if units.values().any(|u| u.is_running_handler) { return None; }
    units.iter().filter_map(|(&unit, u)| {
        if !u.started || u.kind != audio_components::AudioComponentKind::Output {
            return None;
        }
        let last = u.last_render_time?;
        let interval = if u.render_callback.is_some() { period.unwrap_or(0.020) } else { 0.020 };
        if last.elapsed().as_secs_f64() < interval { return None; }
        let mixer = useconds == 0 && u.render_callback.is_none()
            && u.connected_source.and_then(|key| units.get(&key))
                .is_some_and(|source| source.kind == audio_components::AudioComponentKind::Mixer3D);
        (mixer || (period.is_some() && u.render_callback.is_some())).then_some((last, unit))
    }).min_by_key(|(time, _)| *time).map(|(_, unit)| unit)
}

pub(crate) fn polling_interval(env: &mut Environment) -> Option<std::time::Duration> {
    if env.current_thread != 0 { return None; }
    let units = &audio_components::State::get(&mut env.framework_state).audio_component_instances;
    if units.values().any(|u| u.is_running_handler)
        || !units.values().any(|u| u.started && u.render_callback.is_some())
        || env.mutex_state.owns_any(0) {
        return None;
    }
    audio_session::output_period(env).map(std::time::Duration::from_secs_f64)
}

pub(crate) fn service_yielding_output(env: &mut Environment, useconds: u32) {
    if env.current_thread != 0 { return; }
    let period = audio_session::output_period(env);
    let state = audio_components::State::get(&mut env.framework_state);
    if env.options.display_trace && state.audio_component_instances.values().any(|u| u.started) {
        let locked = env.mutex_state.owns_any(0);
        let rendering = state.audio_component_instances.values().any(|u| u.is_running_handler);
        static TRACE: std::sync::Once = std::sync::Once::new();
        TRACE.call_once(|| { log!("polling output sleep={useconds}us locked={locked} rendering={rendering}"); });
    }
    if let Some(unit) = due_output(state, useconds, period) {
        if state.audio_component_instances[&unit].render_callback.is_some()
            && env.mutex_state.owns_any(0) {
            return;
        }
        if env.options.display_trace {
            static TRACE: std::sync::Once = std::sync::Once::new();
            TRACE.call_once(|| { log!("AudioUnit cooperative render during usleep({useconds})"); });
        }
        render_audio_unit(env, unit);
    }
}

#[test]
fn phase33_yielding_audio_lifetime() {
    let mut state = audio_components::State::default();
    let key = AudioUnit::from_bits(123);
    state.audio_component_instances.insert(key, audio_components::AudioComponentInstanceHostObject {
        kind: audio_components::AudioComponentKind::Output,
        started: true,
        last_render_time: Some(Instant::now() - std::time::Duration::from_secs(1)),
        render_callback: Some(AURenderCallbackStruct {
            input_proc: crate::abi::GuestFunction::from_addr_with_thumb_bit(123),
            input_proc_ref_con: crate::mem::ConstVoidPtr::null(),
        }),
        ..Default::default()
    });
    assert_eq!(due_output(&state, 1000, None), None);
    assert_eq!(due_output(&state, 1000, Some(0.012)), Some(key));
    state.audio_component_instances.get_mut(&key).unwrap().is_running_handler = true;
    assert_eq!(due_output(&state, 0, Some(0.012)), None);
    let out = state.audio_component_instances.get_mut(&key).unwrap();
    out.is_running_handler = false;
    out.started = false;
    assert_eq!(due_output(&state, 1000, Some(0.012)), None);
}

pub fn render_audio_unit(env: &mut Environment, audio_unit: AudioUnit) {
    // At most four slices after a delayed pump. Re-read state after every
    // callback, and retain fractional time across normal run-loop passes.
    for _ in 0..4 {
        let unit = &env.framework_state.audio_toolbox.audio_components.audio_component_instances;
        let Some(u) = unit.get(&audio_unit) else { return };
        if !u.started || u.is_running_handler { return; }
        let period = audio_session::output_period(env).filter(|_| u.render_callback.is_some());
        let Some(seconds) = period else {
            return render_slice(env, audio_unit, None);
        };
        let Some(last) = u.last_render_time else { return };
        let rate = render_sample_rate(u.input_stream_format.as_ref(),
            u.output_stream_format.as_ref(), &u.global_stream_format,
            env.framework_state.audio_toolbox.audio_session.current_hardware_sample_rate);
        let seconds = if rate.is_finite() && rate >= 1.0 {
            seconds.min(f64::from(u.maximum_frames_per_slice.clamp(1, 2048)) / rate)
        } else { seconds };
        let dt = std::time::Duration::from_secs_f64(seconds);
        if last.elapsed() < dt { return; }
        let next = if last.elapsed() > dt * 4 { Instant::now() - dt * 3 } else { last + dt };
        render_slice(env, audio_unit, Some((seconds, next)));
    }
}

fn render_slice(env: &mut Environment, audio_unit: AudioUnit, fixed: Option<(f64, Instant)>) {
    if env.bundle.bundle_identifier().starts_with("com.ea.simcity") {
        // If enabled, we have some random crashes inside AURenderCallback ;(
        log_dbg!("Applying game-specific hack for SimCity: skipping rendering of audio units");
        return;
    }

    let at_state = &mut env.framework_state.audio_toolbox;
    let context = at_state
        .al_context
        .make_al_context_current(env.openal_manager.as_mut());

    let audio_session::State {
        current_hardware_sample_rate,
        ..
    } = at_state.audio_session;

    let audio_components_state = &mut at_state.audio_components;
    let Some(output_snapshot) = audio_components_state
        .audio_component_instances
        .get(&audio_unit)
        .cloned()
    else {
        return;
    };

    if !output_snapshot.started {
        return;
    }

    if output_snapshot.is_running_handler {
        return;
    }

    let callback_snapshot = if output_snapshot.render_callback.is_none() {
        output_snapshot.connected_source.and_then(|source| {
            audio_components_state
                .audio_component_instances
                .get(&source)
                .cloned()
        })
    } else {
        None
    };
    let effective = callback_snapshot.as_ref().unwrap_or(&output_snapshot);
    let mixing = effective.kind == audio_components::AudioComponentKind::Mixer3D;
    if !mixing && effective.render_callback.is_none() {
        log!(
            "Warning: started AudioUnit {:?} has neither a render callback nor a connected source callback; skipping render",
            audio_unit
        );
        return;
    };
    let audio_unit_host_object = audio_components_state
        .audio_component_instances
        .get_mut(&audio_unit)
        .expect("validated Audio Unit disappeared");
    audio_unit_host_object.is_running_handler = true;

    let input_stream_format = effective.input_stream_format;
    let output_stream_format = effective.output_stream_format;
    let stream_format = if input_stream_format.is_some()
        && output_stream_format.is_some()
        && input_stream_format != output_stream_format
    {
        unimplemented!("AudioUnit {:?} has non default and different input {:?} and output {:?} stream formats, conversion is needed", audio_unit, input_stream_format, output_stream_format);
    } else {
        // For purposes, the only important part is that format is supported
        // and playable by OpenAL. Thus, it doesn't really matter if input or
        // output format is defined by the application.
        // (but not both at the same time, see the check above)
        input_stream_format
            .unwrap_or(output_stream_format.unwrap_or(effective.global_stream_format))
    };
    let sample_rate = render_sample_rate(
        input_stream_format.as_ref(),
        output_stream_format.as_ref(),
        &effective.global_stream_format,
        current_hardware_sample_rate,
    );

    assert!(is_supported_audio_format(&stream_format));

    let al_source = audio_unit_host_object.al_source.unwrap();
    let mut al_buffers = Vec::new();
    unsafe {
        let mut buffers_processed = 0;
        context.GetSourcei(al_source, AL_BUFFERS_PROCESSED, &mut buffers_processed);
        while buffers_processed > 0 {
            let mut al_buffer = 0;
            context.SourceUnqueueBuffers(al_source, 1, &mut al_buffer);
            al_buffers.push(al_buffer);
            context.GetSourcei(al_source, AL_BUFFERS_PROCESSED, &mut buffers_processed);
        }
        assert_eq!(context.GetError(), 0);
    }

    let now = Instant::now();

    // Calculate number of frames by checking how much time passed since
    // the last render. Limit to 100ms to prevent delay from adding up
    // if it's been too long since the last render.
    // Ace Combat Xi relies on it being 2048 frames (at 48000Hz, 42ms) or under
    // If it's higher, flawed game logic causes it to call memset in a loop for
    // every frame over 2048 until it reaches the provided frame number.
    // TODO: Verify if this behavior is right
    let elapsed_time = now.duration_since(audio_unit_host_object.last_render_time.unwrap());
    #[cfg(windows)]
    if crate::phase1::bounce_audio() && elapsed_time.as_secs_f64() * sample_rate > 2048.0 {
        crate::phase1::render_stat(2, 1);
    }
    let requested = fixed.map_or_else(
        || (elapsed_time.as_secs_f64() * sample_rate) as u32,
        |(seconds, _)| ((seconds * sample_rate).round() as u32).max(1),
    );
    let number_frames = slice_frames(requested, output_snapshot.maximum_frames_per_slice,
        effective.maximum_frames_per_slice);
    if env.options.display_trace && number_frames < requested.min(2048) { log_once!("reach33 bounded oversized slice"); }
    if fixed.is_some() && env.options.display_trace {
        static TRACE: std::sync::Once = std::sync::Once::new();
        TRACE.call_once(|| { log!("direct output rate={sample_rate} frames={number_frames}"); });
    }
    // Preserve up to three more slices when the client buffer is smaller
    // than one pump interval. Never accumulate unbounded debt after a stall.
    let mut next_time = fixed.map_or(now, |(_, next)| next);
    if number_frames < requested && sample_rate.is_finite() && sample_rate >= 1.0 {
        let debt = (requested - number_frames).min(3 * number_frames);
        next_time -= std::time::Duration::from_secs_f64(f64::from(debt) / sample_rate);
    }

    let bytes_per_channel = stream_format.bits_per_channel / 8;
    let actual_bytes_per_frame = stream_format.channels_per_frame * bytes_per_channel;

    let buffer_size = number_frames * actual_bytes_per_frame;

    // Alloc callback arguments
    let action_flags = env.mem.alloc_and_write(0);

    let (audio_buffer_list, buffer1Data, buffer2Data): (
        MutVoidPtr,
        MutVoidPtr,
        Option<MutVoidPtr>,
    ) = if input_stream_format.is_some() {
        let bufferData = env.mem.alloc(buffer_size);
        let audio_buffer_list: AudioBufferList<1> = AudioBufferList {
            number_buffers: 1,
            buffers: [AudioBuffer {
                number_channels: stream_format.channels_per_frame,
                data_byte_size: buffer_size,
                data: bufferData,
            }],
        };
        (
            env.mem.alloc_and_write(audio_buffer_list).cast(),
            bufferData,
            None,
        )
    } else {
        // Resident Evil 4 expects 2 buffers
        // though it copies the same data to both
        let buffer1Data = env.mem.alloc(buffer_size);
        let buffer2Data = env.mem.alloc(buffer_size);
        let audio_buffer_list: AudioBufferList<2> = AudioBufferList {
            number_buffers: 2,
            buffers: [
                AudioBuffer {
                    number_channels: stream_format.channels_per_frame,
                    data_byte_size: buffer_size,
                    data: buffer1Data,
                },
                AudioBuffer {
                    number_channels: stream_format.channels_per_frame,
                    data_byte_size: buffer_size,
                    data: buffer2Data,
                },
            ],
        };
        (
            env.mem.alloc_and_write(audio_buffer_list).cast(),
            buffer1Data,
            Some(buffer2Data),
        )
    };

    // Run render callback

    let mut render_notifies = audio_unit_host_object.render_notifies.clone();
    if let Some(source) = callback_snapshot.as_ref() {
        render_notifies.extend(source.render_notifies.iter().copied());
    }
    let frames_rendered = audio_unit_host_object.frames_rendered;
    let host_time = crate::libc::mach::time::mach_absolute_time(env);
    let time_stamp = env.mem.alloc_and_write(AudioTimeStamp {
        sample_time: frames_rendered as f64,
        host_time,
        flags: kAudioTimeStampSampleTimeValid | kAudioTimeStampHostTimeValid,
        ..Default::default()
    });
    env.mem
        .write(action_flags, kAudioUnitRenderAction_PreRender);
    for notify in render_notifies.iter().copied() {
        // AURenderCallbackStruct has the guest's packed ABI. Copy its fields
        // before invoking a method so Rust never creates an aligned reference
        // into that packed representation.
        let input_proc = notify.input_proc;
        let input_proc_ref_con = notify.input_proc_ref_con;
        let _: OSStatus = input_proc.call_from_host(
            env,
            (
                input_proc_ref_con,
                action_flags,
                time_stamp.cast_const(),
                0u32,
                number_frames,
                audio_buffer_list,
            ),
        );
    }
    env.mem.write(action_flags, 0);
    let render_status: OSStatus = if mixing {
        let source = output_snapshot.connected_source.unwrap();
        let mut mix = vec![0.0f32; number_frames as usize * 2];
        let scratch = env.mem.alloc(number_frames * 4);
        let list = env
            .mem
            .alloc(guest_size_of::<AudioBufferList<1>>())
            .cast::<AudioBufferList<1>>();
        let mut status = 0;
        for bus in 0..effective.input_element_count {
            let Some(host) = audio_components::State::get(&mut env.framework_state)
                .audio_component_instances
                .get(&source)
            else {
                break;
            };
            // k3DMixerParam_Enable gates the source, not just the volume.
            // A disabled bus must not advance the guest's sample cursor.
            let Some(&params) = host.mixer_parameters.get(bus as usize) else { break };
            if params[5] == 0.0 { continue; }
            let Some(Some(cb)) = host.mixer_callbacks.get(bus as usize).copied() else {
                continue;
            };
            let Some(fmt) = stream_format_for_element(host, kAudioUnitScope_Input, bus) else {
                continue;
            };
            if fmt.channels_per_frame != 1
                || fmt.bits_per_channel != 32
                || fmt.format_flags & 3 != 1
                || fmt.bytes_per_frame != 4
                || fmt.sample_rate != sample_rate
            {
                continue;
            }
            let limit = host.maximum_frames_per_slice.clamp(1, 2048);
            let host = audio_components::State::get(&mut env.framework_state)
                .audio_component_instances.get_mut(&source).unwrap();
            let needed = voice_frames(number_frames, params[4], &mut host.mixer_fraction[bus as usize]);
            let mut data = Vec::new();
            let mut consumed = 0;
            while consumed < needed {
                let chunk = (needed - consumed).min(limit).min(number_frames);
                env.mem.bytes_at_mut(scratch.cast(), chunk * 4).fill(0);
                env.mem.write(list, AudioBufferList {
                    number_buffers: 1,
                    buffers: [AudioBuffer {
                        number_channels: 1,
                        data_byte_size: chunk * 4,
                        data: scratch,
                    }],
                });
                env.mem.write(action_flags, 0u32);
                let mut stamp = env.mem.read(time_stamp);
                stamp.sample_time = frames_rendered as f64 + consumed as f64;
                env.mem.write(time_stamp, stamp);
                let proc = cb.input_proc;
                let rc: OSStatus = proc.call_from_host(
                    env,
                    (cb.input_proc_ref_con, action_flags, time_stamp.cast_const(), bus, chunk, list.cast_void()),
                );
                if rc != 0 {
                    status = rc;
                    break;
                }
                let out = env.mem.read(list);
                let returned_data = out.buffers[0].data;
                if out.number_buffers != 1 || returned_data != scratch {
                    break;
                }
                if chunk == number_frames && needed == number_frames {
                    if env.mem.read(action_flags) & 16 == 0 {
                        let bytes = out.buffers[0].data_byte_size.min(chunk * 4);
                        mix_mono(&mut mix, env.mem.bytes_at(scratch.cast_const().cast(), bytes), params[3], params[0]);
                    }
                    break;
                }
                if env.mem.read(action_flags) & 16 == 0 {
                    let bytes = out.buffers[0].data_byte_size.min(chunk * 4);
                    data.extend_from_slice(env.mem.bytes_at(scratch.cast_const().cast(), bytes));
                }
                consumed += chunk;
                data.resize(consumed as usize * 4, 0);
                if consumed < needed && !audio_components::State::get(&mut env.framework_state)
                    .audio_component_instances.get(&source)
                    .filter(|h| h.mixer_parameters.get(bus as usize).is_some_and(|p| p[5] != 0.0))
                    .and_then(|h| h.mixer_callbacks.get(bus as usize))
                    .is_some_and(|entry| entry.is_some_and(|v| {
                        let context = v.input_proc_ref_con;
                        let original = cb.input_proc_ref_con;
                        context == original && v.input_proc.to_ptr() == cb.input_proc.to_ptr()
                    })) {
                    break;
                }
            }
            let mut stamp = env.mem.read(time_stamp);
            stamp.sample_time = frames_rendered as f64;
            env.mem.write(time_stamp, stamp);
            if data.is_empty() { continue; }
            if needed != number_frames {
                data.resize(needed as usize * 4, 0);
                data = stretch_voice(&data, number_frames as usize);
            }
            mix_mono(&mut mix, &data, params[3], params[0]);
        }
        env.mem.free(list.cast_void());
        env.mem.free(scratch);
        for (dst, v) in env
            .mem
            .bytes_at_mut(buffer1Data.cast(), buffer_size)
            .chunks_exact_mut(4)
            .zip(mix)
        {
            dst.copy_from_slice(&(v * output_snapshot.volume).to_le_bytes());
        }
        if let Some(other) = buffer2Data {
            env.mem.bytes_at_mut(other.cast(), buffer_size).fill(0);
        }
        status
    } else {
        let cb = effective.render_callback.unwrap();
        let proc = cb.input_proc;
        proc.call_from_host(
            env,
            (
                cb.input_proc_ref_con,
                action_flags,
                time_stamp.cast_const(),
                0u32,
                number_frames,
                audio_buffer_list,
            ),
        )
    };

    let at_state = &mut env.framework_state.audio_toolbox;
    let context = at_state
        .al_context
        .make_al_context_current(env.openal_manager.as_mut());

    let (al_format, _sample_rate, processed_data) =
        decode_buffer(&env.mem, &stream_format, buffer1Data.cast(), buffer_size);

    unsafe {
        // Get an unqueued buffer or create a new one
        let al_buffer = al_buffers.pop().unwrap_or_else(|| {
            let mut al_buffer = 0;
            context.GenBuffers(1, &mut al_buffer);
            al_buffer
        });

        context.BufferData(
            al_buffer,
            al_format,
            processed_data.as_ptr() as *const ALvoid,
            processed_data.len().try_into().unwrap(),
            sample_rate as i32,
        );
        let _resumed = context.append_audio_unit_buffer(al_source, al_buffer);
        #[cfg(windows)]
        if _resumed && crate::phase1::bounce_audio() {
            crate::phase1::render_stat(1, 1);
        }

        // TODO: Play buffer 2 (In RE4 its the same as buffer 1 though)

        // Clear unused buffers
        if !al_buffers.is_empty() {
            context.DeleteBuffers(al_buffers.len() as i32, al_buffers.as_ptr());
        }

        assert_eq!(context.GetError(), 0);
    }

    let mut post_flags = kAudioUnitRenderAction_PostRender;
    if render_status != 0 {
        post_flags |= kAudioUnitRenderAction_PostRenderError;
    }
    env.mem.write(action_flags, post_flags);
    for notify in render_notifies.iter().copied() {
        let input_proc = notify.input_proc;
        let input_proc_ref_con = notify.input_proc_ref_con;
        let _: OSStatus = input_proc.call_from_host(
            env,
            (
                input_proc_ref_con,
                action_flags,
                time_stamp.cast_const(),
                0u32,
                number_frames,
                audio_buffer_list,
            ),
        );
    }

    // TODO: Do something with the action flags?
    env.mem.free(action_flags.cast_void());
    env.mem.free(time_stamp.cast_void());

    env.mem.free(buffer1Data.cast_void());
    if let Some(buffer2Data) = buffer2Data {
        env.mem.free(buffer2Data.cast_void());
    }

    env.mem.free(audio_buffer_list.cast_void());

    let audio_unit_host_object = audio_components::State::get(&mut env.framework_state)
        .audio_component_instances
        .get_mut(&audio_unit)
        .unwrap();
    // Reborrow as mutable to update the last render time

    audio_unit_host_object.last_render_time = Some(next_time);
    audio_unit_host_object.frames_rendered += u64::from(number_frames);
    audio_unit_host_object.is_running_handler = false;
}

fn slice_frames(requested: u32, output: u32, source: u32) -> u32 {
    requested.min(output.min(source).clamp(1, 2048))
}

fn render_sample_rate(
    input_stream_format: Option<&AudioStreamBasicDescription>,
    output_stream_format: Option<&AudioStreamBasicDescription>,
    global_stream_format: &AudioStreamBasicDescription,
    current_hardware_sample_rate: f64,
) -> f64 {
    if let Some(input_stream_format) = input_stream_format {
        input_stream_format.sample_rate
    } else if output_stream_format.is_some() {
        // TODO: confirm that this is the general behaviour
        // (and not only RE4 thing)
        current_hardware_sample_rate
    } else {
        // A newly-created RemoteIO unit already has a valid global stream
        // format. Apps are not required to install an input/output bus
        // override before starting it, so render that default at its own
        // sample rate rather than asserting that an override exists.
        global_stream_format.sample_rate
    }
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(AudioUnitInitialize(_)),
    export_c_func!(AudioUnitUninitialize(_)),
    export_c_func!(AudioUnitSetParameter(_, _, _, _, _, _)),
    export_c_func!(AudioUnitGetParameter(_, _, _, _, _)),
    export_c_func!(AudioUnitAddRenderNotify(_, _, _)),
    export_c_func!(AudioUnitRemoveRenderNotify(_, _, _)),
    export_c_func!(AudioUnitSetProperty(_, _, _, _, _, _)),
    export_c_func!(AudioUnitGetProperty(_, _, _, _, _, _)),
    export_c_func!(AudioOutputUnitStart(_)),
    export_c_func!(AudioOutputUnitStop(_)),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_remote_io_format_supplies_render_sample_rate() {
        let host = audio_components::AudioComponentInstanceHostObject::default();
        let global_stream_format = host.global_stream_format;
        let expected_sample_rate = global_stream_format.sample_rate;
        assert_eq!(
            render_sample_rate(None, None, &global_stream_format, 48_000.0),
            expected_sample_rate
        );
    }

    #[test]
    fn phase33_both_callback_limits_apply() {
        assert_eq!(slice_frames(1800, 1024, 4096), 1024);
        assert_eq!(slice_frames(1800, 1024, 128), 128);
        assert_eq!(slice_frames(70, 1024, 128), 70);
        assert_eq!(slice_frames(5000, 4096, 4096), 2048);
    }

    #[test]
    fn phase33_rate_is_per_bus_and_preserves_format() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let unit = AudioUnit::from_bits(123);
        let host = audio_components::AudioComponentInstanceHostObject {
            kind: audio_components::AudioComponentKind::Mixer3D, ..Default::default()
        };
        let before = stream_format_for_element(&host, 2, 0).unwrap();
        let input = stream_format_for_element(&host, 1, 0).unwrap();
        audio_components::State::get(&mut env.framework_state).audio_component_instances.insert(unit,host);
        for rate in [24000.0f64, f64::NAN, 0.0] {
            let ptr = env.mem.alloc_and_write(rate).cast_const().cast();
            assert_eq!(AudioUnitSetProperty(env,unit,2,2,0,ptr,8), if rate == 24000.0 {0} else {paramErr});
        }
        let size = env.mem.alloc_and_write(4u32);
        let out = env.mem.alloc_and_write(19f64);
        assert_eq!(AudioUnitGetProperty(env,unit,2,2,0,out.cast(),size),paramErr);
        assert_eq!(env.mem.read(out),19.0);
        env.mem.write(size,8);
        assert_eq!(AudioUnitGetProperty(env,unit,2,2,0,out.cast(),size),0);
        assert_eq!(env.mem.read(out),24000.0);
        let host = &audio_components::State::get(&mut env.framework_state).audio_component_instances[&unit];
        assert_eq!(stream_format_for_element(host,1,0),Some(input));
        assert_eq!(stream_format_for_element(host,2,0),Some(AudioStreamBasicDescription { sample_rate:24000.0,..before }));
    }

    #[test]
    fn phase2_output_running_reports_lifecycle_and_validates_capacity() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let unit = AudioUnit::from_bits(0x1234);
        let output = audio_components::AudioComponentKind::Output;
        let mixer = audio_components::AudioComponentKind::Mixer3D;
        let global = kAudioUnitScope_Global;
        for (kind, started, size, scope, expected) in [
            (output, false, 4, global, Some(0u32)),
            (output, true, 8, global, Some(1)),
            (output, true, 2, global, None),
            (output, true, 4, kAudioUnitScope_Input, None),
            (mixer, false, 4, global, None),
        ] {
            let host = audio_components::AudioComponentInstanceHostObject {
                kind,
                started,
                ..Default::default()
            };
            audio_components::State::get(&mut env.framework_state)
                .audio_component_instances
                .insert(unit, host);
            let value = env.mem.alloc_and_write(77u32);
            let capacity = env.mem.alloc_and_write(size);
            let code = AudioUnitGetProperty(
                &mut env,
                unit,
                2001,
                scope,
                OUTPUT_ELEMENT,
                value.cast_void(),
                capacity,
            );
            assert_eq!(code, if expected.is_some() { 0 } else { paramErr });
            assert_eq!(env.mem.read(value), expected.unwrap_or(77));
            assert_eq!(
                env.mem.read(capacity),
                if expected.is_some() { 4 } else { size }
            );
        }
    }

    #[test]
    fn phase33_render_keeps_source_and_bus_count_stable() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let output = AudioUnit::from_bits(0x100);
        let source = AudioUnit::from_bits(0x200);
        let other = AudioUnit::from_bits(0x300);
        let units = &mut audio_components::State::get(&mut env.framework_state).audio_component_instances;
        units.insert(output, audio_components::AudioComponentInstanceHostObject {
            connected_source: Some(source),
            ..Default::default()
        });
        for key in [source, other] {
            units.insert(key, audio_components::AudioComponentInstanceHostObject {
                kind: audio_components::AudioComponentKind::Mixer3D,
                ..Default::default()
            });
        }
        let connection = env.mem.alloc_and_write(AudioUnitConnection {
            source_audio_unit: other, source_output_number: 0, dest_input_number: 0,
        });
        let two = env.mem.alloc_and_write(2u32).cast_const().cast_void();
        let one = env.mem.alloc_and_write(1u32).cast_const().cast_void();
        let count = kAudioUnitProperty_ElementCount;
        assert_eq!(AudioUnitSetProperty(&mut env, source, count, 1, 0, two, 4), 0);
        for active in [true, false] {
            audio_components::State::get(&mut env.framework_state).audio_component_instances
                .get_mut(&output).unwrap().is_running_handler = active;
            let expected = if active { CANNOT_DO_IN_CURRENT_CONTEXT } else { 0 };
            assert_eq!(AudioUnitSetProperty(&mut env, source, count, 1, 0, one, 4), expected);
            assert_eq!(AudioUnitSetProperty(&mut env, output, kAudioUnitProperty_MakeConnection,
                1, 0, connection.cast_const().cast_void(), 12), expected);
            let units = &audio_components::State::get(&mut env.framework_state).audio_component_instances;
            assert_eq!(units[&source].mixer_parameters.len(), if active { 2 } else { 1 });
            assert_eq!(units[&output].connected_source, Some(if active { source } else { other }));
        }
    }

    #[test]
    fn connected_mixer_handles_independent_voices() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let sink = AudioUnit::from_bits(0x100);
        let source = AudioUnit::from_bits(0x200);
        let units =
            &mut audio_components::State::get(&mut env.framework_state).audio_component_instances;
        units.insert(sink, Default::default());
        units.insert(
            source,
            audio_components::AudioComponentInstanceHostObject {
                kind: audio_components::AudioComponentKind::Mixer3D,
                ..Default::default()
            },
        );
        let connection = env.mem.alloc_and_write(AudioUnitConnection {
            source_audio_unit: source,
            source_output_number: 0,
            dest_input_number: 0,
        });
        assert_eq!(
            AudioUnitSetProperty(
                &mut env,
                sink,
                1,
                1,
                0,
                connection.cast_const().cast_void(),
                12
            ),
            0
        );
        assert_eq!(
            audio_components::State::get(&mut env.framework_state).audio_component_instances[&sink]
                .connected_source,
            Some(source)
        );
        assert_eq!(AudioUnitSetParameter(&mut env, source, 4, 1, 0, 1.25, 0), 0);
        assert_eq!(AudioUnitSetParameter(&mut env, source, 4, 1, 0, 0.0, 0), paramErr);
        assert_eq!(parameter(&mut env, source, 4, 1, 0).copied(), Some(1.25));
        let count = env.mem.alloc_and_write(2u32).cast_const().cast();
        assert_eq!(AudioUnitSetProperty(&mut env, source, 11, 1, 0, count, 4), 0);
        assert_eq!(AudioUnitSetParameter(&mut env, source, 5, 1, 0, 0.0, 0), 0);
        assert_eq!(parameter(&mut env, source, 5, 1, 0).copied(), Some(0.0));
        assert_eq!(parameter(&mut env, source, 5, 1, 1).copied(), Some(1.0));
        assert_eq!(AudioUnitSetParameter(&mut env, source, 5, 1, 0, 1.0, 0), 0);
        assert_eq!(parameter(&mut env, source, 5, 1, 0).copied(), Some(1.0));
        assert_eq!(parameter(&mut env, source, 4, 1, 0).copied(), Some(1.25));
        let mut mix = [0.; 2];
        mix_mono(&mut mix, &0.25f32.to_le_bytes(), 0., 0.);
        mix_mono(&mut mix, &0.5f32.to_le_bytes(), 0., 90.);
        assert_eq!(mix, [0.25, 0.75]);
    }

    #[test]
    fn mixer_input_element_count_round_trips() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let unit = AudioUnit::from_bits(0x1234);
        let host = audio_components::AudioComponentInstanceHostObject {
            kind: audio_components::AudioComponentKind::Mixer3D,
            ..Default::default()
        };
        audio_components::State::get(&mut env.framework_state)
            .audio_component_instances
            .insert(unit, host);
        let value = env.mem.alloc_and_write(32u32);
        assert_eq!(
            AudioUnitSetProperty(
                &mut env,
                unit,
                kAudioUnitProperty_ElementCount,
                kAudioUnitScope_Input,
                OUTPUT_ELEMENT,
                value.cast_const().cast_void(),
                guest_size_of::<u32>(),
            ),
            0
        );
        let out = env.mem.alloc(guest_size_of::<u32>()).cast::<u32>();
        let size = env.mem.alloc_and_write(guest_size_of::<u32>());
        assert_eq!(
            AudioUnitGetProperty(
                &mut env,
                unit,
                kAudioUnitProperty_ElementCount,
                kAudioUnitScope_Input,
                OUTPUT_ELEMENT,
                out.cast_void(),
                size,
            ),
            0
        );
        assert_eq!(env.mem.read(out), 32);
    }

    #[test]
    fn mixer_stream_formats_are_independent_per_input_bus() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let unit = AudioUnit::from_bits(0x1234);
        let host = audio_components::AudioComponentInstanceHostObject {
            kind: audio_components::AudioComponentKind::Mixer3D,
            ..Default::default()
        };
        let default_format = host.global_stream_format;
        let default_sample_rate = default_format.sample_rate;
        audio_components::State::get(&mut env.framework_state)
            .audio_component_instances
            .insert(unit, host);

        let count = env.mem.alloc_and_write(2u32);
        assert_eq!(
            AudioUnitSetProperty(
                &mut env,
                unit,
                kAudioUnitProperty_ElementCount,
                kAudioUnitScope_Input,
                OUTPUT_ELEMENT,
                count.cast_const().cast_void(),
                guest_size_of::<u32>(),
            ),
            0
        );

        let mut bus_one_format = default_format;
        bus_one_format.sample_rate = 22_050.0;
        bus_one_format.channels_per_frame = 1;
        let format = env.mem.alloc_and_write(bus_one_format);
        assert_eq!(
            AudioUnitSetProperty(
                &mut env,
                unit,
                kAudioUnitProperty_StreamFormat,
                kAudioUnitScope_Input,
                1,
                format.cast_const().cast_void(),
                guest_size_of::<AudioStreamBasicDescription>(),
            ),
            0
        );

        let out = env
            .mem
            .alloc(guest_size_of::<AudioStreamBasicDescription>())
            .cast::<AudioStreamBasicDescription>();
        let size = env
            .mem
            .alloc_and_write(guest_size_of::<AudioStreamBasicDescription>());
        assert_eq!(
            AudioUnitGetProperty(
                &mut env,
                unit,
                kAudioUnitProperty_StreamFormat,
                kAudioUnitScope_Input,
                1,
                out.cast_void(),
                size,
            ),
            0
        );
        let actual = env.mem.read(out);
        let actual_sample_rate = actual.sample_rate;
        let actual_channels = actual.channels_per_frame;
        assert_eq!(actual_sample_rate, 22_050.0);
        assert_eq!(actual_channels, 1);

        env.mem
            .write(size, guest_size_of::<AudioStreamBasicDescription>());
        assert_eq!(
            AudioUnitGetProperty(
                &mut env,
                unit,
                kAudioUnitProperty_StreamFormat,
                kAudioUnitScope_Input,
                0,
                out.cast_void(),
                size,
            ),
            0
        );
        let bus_zero = env.mem.read(out);
        let bus_zero_sample_rate = bus_zero.sample_rate;
        assert_eq!(bus_zero_sample_rate, default_sample_rate);

        env.mem
            .write(size, guest_size_of::<AudioStreamBasicDescription>());
        assert_eq!(
            AudioUnitGetProperty(
                &mut env,
                unit,
                kAudioUnitProperty_StreamFormat,
                kAudioUnitScope_Input,
                2,
                out.cast_void(),
                size,
            ),
            paramErr
        );
    }
}
