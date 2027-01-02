/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `AudioQueue.h` (Audio Queue Services)
//!
//! The audio playback here is mapped onto OpenAL Soft for convenience.
//! Apple's implementation probably uses Core Audio instead.

use super::audio_file::AudioStreamPacketDescription;
use crate::abi::{CallFromHost, GuestFunction};
use crate::audio::openal as al;
use crate::audio::openal::al_types::*;
use crate::audio::openal::{OpenAL, OpenALManager};
use crate::audio::{decode_ima4, Mp3StreamDecoder, PacketStreamDecoder};
use crate::dyld::{export_c_func, FunctionExports};
use crate::frameworks::carbon_core::OSStatus;
use crate::frameworks::core_audio_types::{
    debug_fourcc, fourcc, kAudioFormatAppleIMA4, kAudioFormatAppleLossless,
    kAudioFormatFlagIsBigEndian, kAudioFormatFlagIsFloat, kAudioFormatFlagIsPacked,
    kAudioFormatFlagIsSignedInteger, kAudioFormatLinearPCM, kAudioFormatMPEG4AAC,
    kAudioFormatMPEGLayer3, kAudioTimeStampHostTimeValid, kAudioTimeStampSampleTimeValid,
    AudioStreamBasicDescription, AudioTimeStamp,
};
use crate::frameworks::core_foundation::cf_run_loop::{
    kCFRunLoopCommonModes, CFRunLoopGetMain, CFRunLoopMode, CFRunLoopRef,
};
use crate::frameworks::foundation::ns_run_loop;
use crate::frameworks::foundation::ns_string::get_static_str;
use crate::mem::{
    guest_size_of, ConstPtr, ConstVoidPtr, GuestUSize, Mem, MutPtr, MutVoidPtr, Ptr, SafeRead,
};
use crate::objc::msg;
use crate::Environment;
use std::collections::{HashMap, VecDeque};

#[derive(Default)]
pub struct State {
    next_queue_id: u64,
    audio_queues: HashMap<AudioQueueRef, AudioQueueHostObject>,
}
impl State {
    fn get(framework_state: &mut crate::frameworks::State) -> &mut Self {
        &mut framework_state.audio_toolbox.audio_queue
    }
    fn get_with_context<'s, 'm: 's>(
        framework_state: &'s mut crate::frameworks::State,
        manager: &'m mut OpenALManager,
    ) -> (&'s mut Self, OpenAL<'s>) {
        (
            &mut framework_state.audio_toolbox.audio_queue,
            framework_state
                .audio_toolbox
                .al_context
                .make_al_context_current(manager),
        )
    }
}

struct AudioQueueHostObject {
    queue_id: u64,
    format: AudioStreamBasicDescription,
    callback_proc: AudioQueueOutputCallback,
    callback_user_data: MutVoidPtr,
    on_drain: Option<fn(&mut Environment, MutVoidPtr, AudioQueueRef)>,
    /// Weak reference
    run_loop: CFRunLoopRef,
    volume: f32,
    buffers: Vec<AudioQueueBufferRef>,
    /// There is also a queue of OpenAL buffers, which must be kept in sync:
    /// the nth item in this queue must also be the nth item in the OpenAL
    /// queue, though the OpenAL queue may be shorter.
    buffer_queue: VecDeque<AudioQueueBufferRef>,
    is_running: AudioQueueIsRunning,
    al_source: Option<ALuint>,
    al_unused_buffers: Vec<ALuint>,
    running_listeners: Vec<(u64, AudioQueuePropertyListenerProc, MutVoidPtr)>,
    listener_id: u64,
    is_running_handler: bool,
    dispose_when_stopped: bool,
    /// Frames in the buffers OpenAL has finished playing since the queue was
    /// last reset, for `AudioQueueGetCurrentTime()`.
    frames_played: u64,
    /// Whether the queue has been started and not stopped since (pausing
    /// doesn't count), for `AudioQueueGetCurrentTime()`.
    started: bool,
    /// For MP3 the app streams itself, rather than from a file touchHLE has
    /// already decoded.
    mp3_decoder: Option<Mp3StreamDecoder>,
    /// The offsets and sizes of the packets in each enqueued buffer, if the
    /// app gave them.
    packets: HashMap<AudioQueueBufferRef, Vec<(u64, u32)>>,
    magic_cookie: Option<Vec<u8>>,
    /// For AAC and ALAC the app streams itself. [None] if not tried yet,
    /// `Some(None)` if the format couldn't be decoded.
    packet_decoder: Option<Option<PacketStreamDecoder>>,
    /// Output format requested for pull-style offline rendering.
    offline_render_format: Option<AudioStreamBasicDescription>,
    /// Decoded PCM waiting to be copied into an offline-render buffer.
    offline_render_data: VecDeque<u8>,
}

/// Track whether the audio queue is meant to be running, in order to handle
/// OpenAL stop events caused by running out of data:
/// - If it's running, the OpenAL source can be restarted.
/// - If it's stopping asynchronously, the audio queue stop can be completed.
#[derive(PartialEq, Eq, Clone, Copy)]
enum AudioQueueIsRunning {
    Running,
    Stopping,
    Stopped,
}

#[repr(C, packed)]
pub struct OpaqueAudioQueue {
    _filler: u8,
}
unsafe impl SafeRead for OpaqueAudioQueue {}

pub type AudioQueueRef = MutPtr<OpaqueAudioQueue>;

#[repr(C, packed)]
pub struct AudioQueueBuffer {
    audio_data_bytes_capacity: u32,
    pub audio_data: MutVoidPtr,
    pub audio_data_byte_size: u32,
    user_data: MutVoidPtr,
    packet_description_capacity: u32,
    /// Should be a `MutPtr<AudioStreamPacketDescription>`, but that's not
    /// implemented yet.
    _packet_descriptions: MutVoidPtr,
    _packet_description_count: u32,
}
unsafe impl SafeRead for AudioQueueBuffer {}

pub type AudioQueueBufferRef = MutPtr<AudioQueueBuffer>;

#[repr(C, packed)]
pub struct OpaqueAudioQueueTimeline {
    _filler: u8,
}
unsafe impl SafeRead for OpaqueAudioQueueTimeline {}

pub type AudioQueueTimelineRef = MutPtr<OpaqueAudioQueueTimeline>;

/// (*void)(void *in_user_data, AudioQueueRef in_aq, AudioQueueBufferRef in_buf)
pub type AudioQueueOutputCallback = GuestFunction;

type AudioQueueParameterID = u32;
pub const kAudioQueueParam_Volume: AudioQueueParameterID = 1;

type AudioQueueParameterValue = f32;

pub type AudioQueuePropertyID = u32;
pub const kAudioQueueProperty_IsRunning: AudioQueuePropertyID = fourcc(b"aqrn");
const kAudioQueueProperty_MagicCookie: AudioQueuePropertyID = fourcc(b"aqmc");
const kAudioQueueProperty_HardwareCodecPolicy: AudioQueuePropertyID = fourcc(b"aqcp");

/// (*void)(void *in_user_data, AudioQueueRef in_aq, AudioQueuePropertyID in_id)
type AudioQueuePropertyListenerProc = GuestFunction;

const kAudioQueueErr_InvalidBuffer: OSStatus = -66687;
const kAudioQueueErr_InvalidProperty: OSStatus = -66684;
const kAudioQueueErr_InvalidPropertySize: OSStatus = -66683;
const kAudioQueueErr_CannotStart: OSStatus = -66681;
const kAudioQueueErr_InvalidDevice: OSStatus = -66680;
const kAudioQueueErr_BufferInQueue: OSStatus = -66679;
const kAudioQueueErr_InvalidRunState: OSStatus = -66678;

pub fn AudioQueueNewOutput(
    env: &mut Environment,
    in_format: ConstPtr<AudioStreamBasicDescription>,
    in_callback_proc: AudioQueueOutputCallback,
    in_user_data: MutVoidPtr,
    in_callback_run_loop: CFRunLoopRef,
    in_callback_run_loop_mode: CFRunLoopMode,
    in_flags: u32,
    out_aq: MutPtr<AudioQueueRef>,
) -> OSStatus {
    // reserved
    assert!(in_flags == 0);
    // NULL is a synonym of kCFRunLoopCommonModes here
    assert!(
        in_callback_run_loop_mode.is_null() || {
            let common_modes = get_static_str(env, kCFRunLoopCommonModes);
            msg![env; in_callback_run_loop_mode isEqual:common_modes]
        }
    );

    let in_callback_run_loop = if in_callback_run_loop.is_null() {
        // FIXME: According to the documentation, "one of the audio queue's
        // internal threads" should be used if you don't specify a run loop.
        // We should have an "internal thread" instead of using the main thread.
        CFRunLoopGetMain(env)
    } else {
        in_callback_run_loop
    };

    let mut format = env.mem.read(in_format);
    if env.bundle.bundle_identifier().starts_with("com.ea.candcra")
        && format.format_id == fourcc(b".mp3")
    {
        log!("Applying game-specific hack for C&C Red Alert: Fixing hardcoded audio format from .mp3 to PCM.");
        format = AudioStreamBasicDescription {
            sample_rate: 44100.0,
            format_id: kAudioFormatLinearPCM,
            format_flags: 12,
            bytes_per_packet: 4,
            frames_per_packet: 1,
            bytes_per_frame: 4,
            channels_per_frame: 2,
            bits_per_channel: 16,
            _reserved: 0,
        }
    }

    let state = State::get(&mut env.framework_state);
    state.next_queue_id += 1;
    let host_object = AudioQueueHostObject {
        queue_id: state.next_queue_id,
        format,
        callback_proc: in_callback_proc,
        callback_user_data: in_user_data,
        run_loop: in_callback_run_loop,
        volume: 1.0,
        buffers: Vec::new(),
        buffer_queue: VecDeque::new(),
        is_running: AudioQueueIsRunning::Stopped,
        al_source: None,
        al_unused_buffers: Vec::new(),
        running_listeners: Vec::new(),
        listener_id: 0,
        is_running_handler: false,
        on_drain: None,
        dispose_when_stopped: false,
        frames_played: 0,
        started: false,
        mp3_decoder: None,
        packets: HashMap::new(),
        magic_cookie: None,
        packet_decoder: None,
        offline_render_format: None,
        offline_render_data: VecDeque::new(),
    };

    let aq_ref = env.mem.alloc_and_write(OpaqueAudioQueue { _filler: 0 });
    State::get(&mut env.framework_state)
        .audio_queues
        .insert(aq_ref, host_object);
    env.mem.write(out_aq, aq_ref);

    ns_run_loop::add_audio_queue(env, in_callback_run_loop, aq_ref);

    log_if_broken_audio_format(&format);

    if !is_supported_audio_format(&format) {
        log_dbg!("Warning: Audio queue {:?} will be ignored because its format is not yet supported: {:#?}", aq_ref, format);
    }

    log_dbg!(
        "AudioQueueNewOutput() for format {:#?}, new audio queue handle: {:?}",
        format,
        aq_ref,
    );

    0 // success
}

pub fn AudioQueueGetParameter(
    env: &mut Environment,
    in_aq: AudioQueueRef,
    in_param_id: AudioQueueParameterID,
    out_value: MutPtr<AudioQueueParameterValue>,
) -> OSStatus {
    return_if_null!(in_aq);

    assert!(in_param_id == kAudioQueueParam_Volume); // others unimplemented

    let state = State::get(&mut env.framework_state);
    let host_object = state.audio_queues.get_mut(&in_aq).unwrap();

    env.mem.write(out_value, host_object.volume);

    0 // success
}

pub fn AudioQueueSetParameter(
    env: &mut Environment,
    in_aq: AudioQueueRef,
    in_param_id: AudioQueueParameterID,
    in_value: AudioQueueParameterValue,
) -> OSStatus {
    #[cfg(any(windows, target_os = "ios"))]
    if in_param_id == kAudioQueueParam_Volume { crate::audio::openal::meter::gain(in_value); }
    return_if_null!(in_aq);

    assert!(in_param_id == kAudioQueueParam_Volume); // others unimplemented

    let state = State::get(&mut env.framework_state);
    let host_object = state.audio_queues.get_mut(&in_aq).unwrap();

    host_object.volume = in_value;
    log_dbg!(
        "AudioQueueSetParameter kAudioQueueParam_Volume is set to {}",
        host_object.volume
    );
    if let Some(al_source) = host_object.al_source {
        let context = env
            .framework_state
            .audio_toolbox
            .make_al_context_current(&mut env.openal_manager);

        // If not clamped, OpenAL generates an error.
        // While Apple's docs states that this range is expected,
        // setting outside of range values do not generate errors
        // (tested on both macOS and iOS).
        let in_value = in_value.clamp(0.0, 1.0);

        unsafe {
            context.Sourcef(al_source, al::AL_MAX_GAIN, in_value);
            assert!(context.GetError() == 0);
        }
    }

    0 // success
}

fn AudioQueueAllocateBufferWithPacketDescriptions(
    env: &mut Environment,
    in_aq: AudioQueueRef,
    in_buffer_byte_size: GuestUSize,
    _in_number_packet_desc: GuestUSize,
    out_buffer: MutPtr<AudioQueueBufferRef>,
) -> OSStatus {
    // TODO: support packet descriptions
    AudioQueueAllocateBuffer(env, in_aq, in_buffer_byte_size, out_buffer)
}

pub fn AudioQueueAllocateBuffer(
    env: &mut Environment,
    in_aq: AudioQueueRef,
    in_buffer_byte_size: GuestUSize,
    out_buffer: MutPtr<AudioQueueBufferRef>,
) -> OSStatus {
    return_if_null!(in_aq);

    let host_object = State::get(&mut env.framework_state)
        .audio_queues
        .get_mut(&in_aq)
        .unwrap();

    let packet_description_capacity = if env
        .bundle
        .bundle_identifier()
        .starts_with("com.ea.candcra")
    {
        log!("Applying game-specific hack for C&C Red Alert: Setting packet description capacity to 1024.");
        1024
    } else {
        0
    };

    let audio_data = env.mem.alloc(in_buffer_byte_size);
    let buffer_ptr = env.mem.alloc_and_write(AudioQueueBuffer {
        audio_data_bytes_capacity: in_buffer_byte_size,
        audio_data,
        audio_data_byte_size: 0,
        user_data: Ptr::null(),
        packet_description_capacity,
        _packet_descriptions: Ptr::null(),
        _packet_description_count: 0,
    });
    host_object.buffers.push(buffer_ptr);
    env.mem.write(out_buffer, buffer_ptr);

    0 // success
}

fn AudioQueueEnqueueBufferWithParameters(
    env: &mut Environment,
    in_aq: AudioQueueRef,
    in_buffer: AudioQueueBufferRef,
    in_num_packet_descs: u32,
    in_packet_descs: MutVoidPtr,
    in_trim_frames_at_start: u32,
    in_trim_frames_at_end: u32,
    in_num_param_values: u32,
    in_param_values: MutVoidPtr,
    in_start_time: ConstPtr<AudioTimeStamp>,
    out_actual_start_time: MutPtr<AudioTimeStamp>,
) -> OSStatus {
    // TODO
    assert_eq!(in_trim_frames_at_start, 0);
    assert_eq!(in_trim_frames_at_end, 0);
    assert_eq!(in_num_param_values, 0);
    assert!(in_param_values.is_null());
    assert!(in_start_time.is_null());
    assert!(out_actual_start_time.is_null());
    AudioQueueEnqueueBuffer(env, in_aq, in_buffer, in_num_packet_descs, in_packet_descs)
}

pub fn AudioQueueEnqueueBuffer(
    env: &mut Environment,
    in_aq: AudioQueueRef,
    in_buffer: AudioQueueBufferRef,
    in_num_packet_descs: u32,
    in_packet_descs: MutVoidPtr,
) -> OSStatus {
    return_if_null!(in_aq);

    // Only used for compressed data the app parsed itself.
    let descs: ConstPtr<AudioStreamPacketDescription> = in_packet_descs.cast_const().cast();
    let packets: Vec<(u64, u32)> = if descs.is_null() {
        Vec::new()
    } else {
        (0..in_num_packet_descs)
            .map(|i| {
                let desc = env.mem.read(descs + i);
                let start = u64::try_from(desc.start_offset).unwrap_or(u64::MAX);
                (start, desc.data_byte_size)
            })
            .collect()
    };

    let host_object = State::get(&mut env.framework_state)
        .audio_queues
        .get_mut(&in_aq)
        .unwrap();

    if !host_object.buffers.contains(&in_buffer) {
        return kAudioQueueErr_InvalidBuffer;
    }

    host_object.buffer_queue.push_back(in_buffer);
    host_object.packets.insert(in_buffer, packets);
    log_dbg!("New buffer enqueued: {:?}", in_buffer);

    0 // success
}

fn AudioQueueAddPropertyListener(
    env: &mut Environment,
    in_aq: AudioQueueRef,
    in_id: AudioQueuePropertyID,
    in_proc: AudioQueuePropertyListenerProc,
    in_user_data: MutVoidPtr,
) -> OSStatus {
    return_if_null!(in_aq);

    if in_id == kAudioQueueProperty_IsRunning {
        let host_object = State::get(&mut env.framework_state)
            .audio_queues
            .get_mut(&in_aq)
            .unwrap();

        if in_proc.to_ptr().is_null() { return -50; }
        if !host_object.running_listeners.iter().any(|&(_, f, p)|
            f.to_ptr() == in_proc.to_ptr() && p == in_user_data)
        {
            host_object.listener_id += 1;
            host_object.running_listeners.push((host_object.listener_id, in_proc, in_user_data));
        }
    } else {
        log!(
            "TODO: AudioQueueAddPropertyListener({:?}, {}, {:?}, {:?})",
            in_aq,
            debug_fourcc(in_id),
            in_proc,
            in_user_data
        );
    }
    0 // success
}
fn AudioQueueRemovePropertyListener(
    env: &mut Environment,
    in_aq: AudioQueueRef,
    in_id: AudioQueuePropertyID,
    in_proc: AudioQueuePropertyListenerProc,
    in_user_data: MutVoidPtr,
) -> OSStatus {
    return_if_null!(in_aq);

    if in_id == kAudioQueueProperty_IsRunning {
        let host_object = State::get(&mut env.framework_state)
            .audio_queues
            .get_mut(&in_aq)
            .unwrap();

        host_object.running_listeners.retain(|&(_, f, p)|
            f.to_ptr() != in_proc.to_ptr() || p != in_user_data);
    } else {
        log!(
            "TODO: AudioQueueRemovePropertyListener({:?}, {}, {:?}, {:?})",
            in_aq,
            debug_fourcc(in_id),
            in_proc,
            in_user_data
        );
    }
    0 // success
}

/// The size of a property, or [None] if it's not supported (which is an
/// error for the app, not a panic).
fn property_size(property_id: AudioQueuePropertyID) -> Option<GuestUSize> {
    match property_id {
        kAudioQueueProperty_IsRunning => Some(guest_size_of::<u32>()),
        _ => None,
    }
}

fn AudioQueueGetPropertySize(
    env: &mut Environment,
    in_aq: AudioQueueRef,
    in_property_id: AudioQueuePropertyID,
    out_data_size: MutPtr<u32>,
) -> OSStatus {
    return_if_null!(in_aq);

    let Some(size) = property_size(in_property_id) else {
        log!(
            "TODO: AudioQueueGetPropertySize({}): unsupported property",
            debug_fourcc(in_property_id)
        );
        return kAudioQueueErr_InvalidProperty;
    };
    env.mem.write(out_data_size, size);
    0 // success
}

fn AudioQueueGetProperty(
    env: &mut Environment,
    in_aq: AudioQueueRef,
    in_property_id: AudioQueuePropertyID,
    out_property_data: MutVoidPtr,
    io_data_size: MutPtr<u32>,
) -> OSStatus {
    return_if_null!(in_aq);

    let Some(required_size) = property_size(in_property_id) else {
        log!(
            "TODO: AudioQueueGetProperty({}): unsupported property",
            debug_fourcc(in_property_id)
        );
        return kAudioQueueErr_InvalidProperty;
    };
    if env.mem.read(io_data_size) != required_size {
        log!("Warning: AudioQueueGetProperty() failed");
        return kAudioQueueErr_InvalidPropertySize;
    }

    let host_object = State::get(&mut env.framework_state)
        .audio_queues
        .get_mut(&in_aq)
        .unwrap();

    match in_property_id {
        kAudioQueueProperty_IsRunning => {
            let is_running: u32 = match host_object.is_running {
                AudioQueueIsRunning::Running => 1,
                AudioQueueIsRunning::Stopping => 1,
                AudioQueueIsRunning::Stopped => 0,
            };
            env.mem.write(out_property_data.cast(), is_running);
        }
        _ => unreachable!(),
    }

    0 // success
}

// The mixer already renders mono and interleaved left/right in this order.
// Do not acknowledge layouts that would require reordering or downmixing.
fn native_queue_layout(bytes: &[u8], channels: u32) -> OSStatus {
    if bytes.len() < 12 {
        return kAudioQueueErr_InvalidPropertySize;
    }
    let word = |i: usize| u32::from_le_bytes(bytes[i..i+4].try_into().unwrap());
    let (tag, bitmap, count) = (word(0), word(4), word(8));
    let supported = match tag {
        0 => {
            if count as usize > (bytes.len() - 12) / 20 {
                return kAudioQueueErr_InvalidPropertySize;
            }
            match (channels, count) {
                (1, 1) => matches!(word(12), 3 | 42),
                (2, 2) => word(12) == 1 && word(32) == 2,
                _ => false,
            }
        }
        0x10000 => matches!((channels, bitmap), (1, 4) | (2, 3)),
        0x640001 => channels == 1,
        0x650002 => channels == 2,
        _ => false,
    };
    if supported { 0 } else { kAudioQueueErr_InvalidProperty }
}

#[test]
fn native_layout_checks_order_channel_count_and_description_bounds() {
    let check = |words: &[u32], channels| {
        let data: Vec<_> = words.iter().flat_map(|n| n.to_le_bytes()).collect();
        native_queue_layout(&data, channels)
    };
    assert_eq!(check(&[0x640001, 0, 0], 1), 0);
    assert_eq!(check(&[0x650002, 0, 0], 2), 0);
    assert_eq!(check(&[0x650002, 0, 0], 1), kAudioQueueErr_InvalidProperty);
    assert_eq!(check(&[0x10000, 3, 0], 2), 0);
    assert_eq!(check(&[0, 0, 2, 1, 0, 0, 0, 0, 2, 0, 0, 0, 0], 2), 0);
    assert_ne!(check(&[0, 0, 2, 2, 0, 0, 0, 0, 1, 0, 0, 0, 0], 2), 0);
    assert_eq!(check(&[0, 0, u32::MAX], 1), kAudioQueueErr_InvalidPropertySize);
    assert_eq!(check(&[], 1), kAudioQueueErr_InvalidPropertySize);
}

fn AudioQueueSetProperty(
    env: &mut Environment,
    in_aq: AudioQueueRef,
    in_property_id: AudioQueuePropertyID,
    in_property_data: ConstVoidPtr,
    in_data_size: u32,
) -> OSStatus {
    return_if_null!(in_aq);

    if in_property_id == fourcc(b"aqcl") {
        if in_property_data.is_null() || !(12..=52).contains(&in_data_size) {
            return kAudioQueueErr_InvalidPropertySize;
        }
        let Some(queue) = State::get(&mut env.framework_state).audio_queues.get(&in_aq) else {
            return kAudioQueueErr_InvalidDevice;
        };
        let channels = queue.format.channels_per_frame;
        let bytes = env.mem.bytes_at(in_property_data.cast(), in_data_size);
        let result = native_queue_layout(bytes, channels);
        log_dbg!("Queue layout for {channels} channels: {result}");
        if result != 0 {
            log!("Unsupported audio layout header {:?}, channels={channels}", &bytes[..12]);
        }
        return result;
    }
    if in_property_id == kAudioQueueProperty_MagicCookie && !in_property_data.is_null() {
        let cookie = env
            .mem
            .bytes_at(in_property_data.cast(), in_data_size)
            .to_vec();
        let host_object = State::get(&mut env.framework_state)
            .audio_queues
            .get_mut(&in_aq)
            .unwrap();
        host_object.magic_cookie = Some(cookie);
        host_object.packet_decoder = None;
        return 0; // success
    }

    if in_property_id == kAudioQueueProperty_HardwareCodecPolicy {
        if in_property_data.is_null() || in_data_size != guest_size_of::<u32>() {
            return kAudioQueueErr_InvalidPropertySize;
        }
        let policy: u32 = env.mem.read(in_property_data.cast());
        if policy > 4 {
            return kAudioQueueErr_InvalidProperty;
        }
        // touchHLE always performs audio decoding in software. Accept the
        // caller's hardware/software preference as a capability hint so old
        // decoders do not abandon an otherwise valid audio queue.
        return 0;
    }

    log!(
        "TODO: AudioQueueSetProperty({:?}, {}, {:?}, {}) -> kAudioQueueErr_InvalidDevice",
        in_aq,
        debug_fourcc(in_property_id),
        in_property_data,
        in_data_size
    );

    // Error value shouldn't matter that much,
    // this one is closest to a notion of "unsupported"
    kAudioQueueErr_InvalidDevice
}

fn AudioQueueSetOfflineRenderFormat(
    env: &mut Environment,
    in_aq: AudioQueueRef,
    in_format: ConstPtr<AudioStreamBasicDescription>,
    _in_layout: ConstVoidPtr,
) -> OSStatus {
    return_if_null!(in_aq);
    if in_format.is_null() {
        return kAudioQueueErr_InvalidDevice;
    }

    // Offline rendering changes the format of samples returned by
    // AudioQueueOfflineRender; it does not change normal queue playback.
    let format = env.mem.read(in_format);
    if format.format_id != kAudioFormatLinearPCM || format.bytes_per_frame == 0 {
        return kAudioQueueErr_InvalidDevice;
    }
    let queue = State::get(&mut env.framework_state)
        .audio_queues
        .get_mut(&in_aq)
        .unwrap();
    queue.offline_render_format = Some(format);
    queue.offline_render_data.clear();
    log!(
        "AudioQueueSetOfflineRenderFormat accepted output format {:?}",
        format
    );
    0
}

fn AudioQueueOfflineRender(
    env: &mut Environment,
    in_aq: AudioQueueRef,
    _in_timestamp: ConstPtr<AudioTimeStamp>,
    io_buffer: AudioQueueBufferRef,
    in_number_frames: u32,
) -> OSStatus {
    return_if_null!(in_aq);
    if io_buffer.is_null() {
        return kAudioQueueErr_InvalidBuffer;
    }

    let Some(format) = State::get(&mut env.framework_state)
        .audio_queues
        .get(&in_aq)
        .and_then(|queue| queue.offline_render_format)
    else {
        return kAudioQueueErr_InvalidRunState;
    };

    let mut buffer = env.mem.read(io_buffer);
    let requested_bytes = in_number_frames.saturating_mul(format.bytes_per_frame);
    let bytes_to_write = requested_bytes.min(buffer.audio_data_bytes_capacity);

    while State::get(&mut env.framework_state)
        .audio_queues
        .get(&in_aq)
        .is_some_and(|queue| queue.offline_render_data.len() < bytes_to_write as usize)
    {
        let decoded = {
            let queue = State::get(&mut env.framework_state)
                .audio_queues
                .get_mut(&in_aq)
                .unwrap();
            let Some(buffer_ref) = queue.buffer_queue.pop_front() else {
                break;
            };
            let input = env.mem.read(buffer_ref);
            let packets = queue.packets.remove(&buffer_ref).unwrap_or_default();
            let input_bytes = env
                .mem
                .bytes_at(input.audio_data.cast(), input.audio_data_byte_size);
            let mp3 = if queue.format.format_id == kAudioFormatMPEGLayer3 {
                queue
                    .mp3_decoder
                    .get_or_insert_with(Mp3StreamDecoder::new)
                    .decode(input_bytes)
                    .map(|(pcm, _, _)| pcm)
            } else {
                None
            };
            let pcm = mp3.unwrap_or_else(|| {
                if is_app_compressed(&queue.format, &packets) {
                    decode_app_packets(queue, input_bytes, &packets).2
                } else {
                    decode_buffer(
                        &env.mem,
                        &queue.format,
                        input.audio_data.cast(),
                        input.audio_data_byte_size,
                    )
                    .2
                }
            });
            queue.offline_render_data.extend(pcm);
            (queue.callback_proc, queue.callback_user_data, buffer_ref)
        };

        let (callback, user_data, buffer_ref) = decoded;
        let () = callback.call_from_host(env, (user_data, in_aq, buffer_ref));
        if !State::get(&mut env.framework_state)
            .audio_queues
            .contains_key(&in_aq)
        {
            return kAudioQueueErr_InvalidRunState;
        }
    }

    let queue = State::get(&mut env.framework_state)
        .audio_queues
        .get_mut(&in_aq)
        .unwrap();
    let produced = bytes_to_write.min(queue.offline_render_data.len() as u32);
    let output = env.mem.bytes_at_mut(buffer.audio_data.cast(), produced);
    copy_offline_pcm(&mut queue.offline_render_data, output);
    buffer.audio_data_byte_size = produced;
    env.mem.write(io_buffer, buffer);

    log_dbg!(
        "AudioQueueOfflineRender({:?}, {:?}, {}) decoded {} bytes",
        in_aq,
        io_buffer,
        in_number_frames,
        produced
    );
    offline_render_completion_status(in_number_frames, produced)
}

// A render may straddle the ring boundary. Keep surplus decoded samples for
// the next call without processing each byte separately or rotating the ring.
fn copy_offline_pcm(pcm: &mut VecDeque<u8>, output: &mut [u8]) {
    let (front, back) = pcm.as_slices();
    let n = output.len();
    let split = front.len().min(n);
    output[..split].copy_from_slice(&front[..split]);
    output[split..].copy_from_slice(&back[..n - split]);
    drop(pcm.drain(..n));
}

#[test]
fn phase28_offline_pcm_preserves_wrap_partial_and_empty_reads() {
    let mut pcm = VecDeque::with_capacity(16);
    let cap = pcm.capacity();
    pcm.extend((0..cap).map(|i| i as u8));
    pcm.drain(..cap-3);
    pcm.extend([10, 11, 12, 13, 14]);
    assert!(!pcm.as_slices().1.is_empty());
    let expected = pcm.iter().copied().collect::<Vec<_>>();
    let mut output = [0; 8];
    copy_offline_pcm(&mut pcm, &mut []);
    copy_offline_pcm(&mut pcm, &mut output[..2]);
    copy_offline_pcm(&mut pcm, &mut output[2..6]);
    assert_eq!(pcm.len(), 2);
    copy_offline_pcm(&mut pcm, &mut output[6..]);
    assert_eq!(output.as_slice(), expected.as_slice());
    assert!(pcm.is_empty());
}

fn offline_render_completion_status(requested_frames: u32, produced_bytes: u32) -> OSStatus {
    // A zero-frame render is a valid probe/no-op. Older Unity audio startup
    // uses it before creating a channel and requires a successful status.
    if requested_frames == 0 {
        return 0;
    }
    if produced_bytes == 0 {
        kAudioQueueErr_InvalidRunState
    } else {
        0
    }
}

fn queue_uses_openal_rendering(
    offline_render_format: Option<AudioStreamBasicDescription>,
) -> bool {
    offline_render_format.is_none()
}

#[cfg(test)]
mod development_255_tests {
    use super::*;

    #[test]
    fn development_255_zero_frame_offline_render_is_a_successful_no_op() {
        assert_eq!(offline_render_completion_status(0, 0), 0);
        assert_eq!(
            offline_render_completion_status(1, 0),
            kAudioQueueErr_InvalidRunState
        );
    }

    #[test]
    fn development_255_offline_audio_queue_has_a_single_buffer_consumer() {
        let offline_format = AudioStreamBasicDescription {
            sample_rate: 44_100.0,
            format_id: kAudioFormatLinearPCM,
            format_flags: 0,
            bytes_per_packet: 2,
            frames_per_packet: 1,
            bytes_per_frame: 2,
            channels_per_frame: 1,
            bits_per_channel: 16,
            _reserved: 0,
        };
        assert!(!queue_uses_openal_rendering(Some(offline_format)));
        assert!(queue_uses_openal_rendering(None));
    }
}

pub fn log_if_broken_audio_format(format: &AudioStreamBasicDescription) {
    let bytes_per_channel = format.bits_per_channel / 8;
    let expected_bytes_per_packet = format.bytes_per_frame * format.frames_per_packet;
    let expected_bytes_per_frame = format.channels_per_frame * bytes_per_channel;
    if format.bytes_per_packet < expected_bytes_per_packet
        || format.bytes_per_frame < expected_bytes_per_frame
    {
        log!(
            "Warning: Stream format has non-sensical values: {:?}",
            format
        );
    }
}

/// Check if the format of an audio queue is one we currently support.
/// If not, we should skip trying to play it rather than crash.
pub fn is_supported_audio_format(format: &AudioStreamBasicDescription) -> bool {
    let &AudioStreamBasicDescription {
        format_id,
        format_flags,
        channels_per_frame,
        bits_per_channel,
        bytes_per_frame,
        ..
    } = format;
    match format_id {
        kAudioFormatAppleIMA4 => (channels_per_frame == 1) || (channels_per_frame == 2),
        // Only from files touchHLE has already decoded (see
        // crate::audio::CompressedFormat).
        kAudioFormatMPEG4AAC | kAudioFormatMPEGLayer3 | kAudioFormatAppleLossless => {
            (channels_per_frame == 1) || (channels_per_frame == 2)
        }
        kAudioFormatLinearPCM => {
            let float = (format_flags & kAudioFormatFlagIsFloat) != 0;
            let supported_sample = if float {
                bits_per_channel == 32
            } else {
                bits_per_channel == 8 || bits_per_channel == 16 || bits_per_channel == 32
            };
            (channels_per_frame == 1 || channels_per_frame == 2)
                && supported_sample
                && ((format_flags & kAudioFormatFlagIsPacked) != 0
                    || ((bits_per_channel / 8) * channels_per_frame) == bytes_per_frame)
                && (format_flags & kAudioFormatFlagIsBigEndian) == 0
        }
        _ => false,
    }
}

/// Decode an [AudioQueueBuffer] or [super::audio_unit::AudioBuffer]'s content
/// to raw PCM suitable for an OpenAL buffer.
pub fn decode_buffer(
    mem: &Mem,
    format: &AudioStreamBasicDescription,
    audio_data: MutPtr<u8>,
    audio_data_byte_size: GuestUSize,
) -> (ALenum, ALsizei, Vec<u8>) {
    let data_slice = mem.bytes_at(audio_data, audio_data_byte_size);

    assert!(is_supported_audio_format(format));

    match format.format_id {
        kAudioFormatAppleIMA4 => {
            assert!(data_slice.len().is_multiple_of(34));
            let mut out_pcm = Vec::<u8>::with_capacity((data_slice.len() / 34) * 64 * 2);
            let packets = data_slice.chunks(34);

            if format.channels_per_frame == 1 {
                for packet in packets {
                    let pcm_packet: [i16; 64] = decode_ima4(packet.try_into().unwrap());
                    let pcm_bytes: &[u8] = unsafe {
                        std::slice::from_raw_parts(pcm_packet.as_ptr() as *const u8, 128)
                    };
                    out_pcm.extend_from_slice(pcm_bytes);
                }

                (al::AL_FORMAT_MONO16, format.sample_rate as ALsizei, out_pcm)
            } else {
                let mut peekable_packets = packets.peekable();
                while peekable_packets.peek().is_some() {
                    let left = peekable_packets.next().unwrap();
                    let left_pcm_packet: [i16; 64] = decode_ima4(left.try_into().unwrap());
                    let right = peekable_packets.next().unwrap();
                    let right_pcm_packet: [i16; 64] = decode_ima4(right.try_into().unwrap());
                    for (l, r) in left_pcm_packet.iter().zip(right_pcm_packet.iter()) {
                        out_pcm.extend_from_slice(&l.to_le_bytes());
                        out_pcm.extend_from_slice(&r.to_le_bytes());
                    }
                }

                (
                    al::AL_FORMAT_STEREO16,
                    format.sample_rate as ALsizei,
                    out_pcm,
                )
            }
        }
        kAudioFormatMPEG4AAC | kAudioFormatMPEGLayer3 | kAudioFormatAppleLossless => {
            // The packets hold 16-bit PCM (see crate::audio::CompressedFormat).
            let frame_size = format.channels_per_frame as usize * 2;
            let data_slice = &data_slice[..data_slice.len() - data_slice.len() % frame_size];
            let al_format = if format.channels_per_frame == 1 {
                al::AL_FORMAT_MONO16
            } else {
                al::AL_FORMAT_STEREO16
            };
            (
                al_format,
                format.sample_rate as ALsizei,
                data_slice.to_owned(),
            )
        }
        kAudioFormatLinearPCM => {
            // The end of the data might be misaligned (this happens in Crash
            // Bandicoot Nitro Kart 3D somehow).
            let misaligned_by = data_slice.len() % (format.bytes_per_frame as usize);
            let data_slice = if misaligned_by != 0 {
                &data_slice[..data_slice.len() - misaligned_by]
            } else {
                data_slice
            };

            let bytes_per_channel = format.bits_per_channel / 8;
            let actual_bytes_per_frame = format.channels_per_frame * bytes_per_channel;
            let actual_channels_per_frame = format.bytes_per_frame / bytes_per_channel;

            if (format.format_flags & kAudioFormatFlagIsFloat) != 0 {
                // RemoteIO's historical canonical/default stream is 32-bit
                // float PCM. OpenAL on our supported targets is fed PCM16, so
                // perform the same bounded sample conversion used for 32-bit
                // integer PCM rather than rejecting an otherwise valid ASBD.
                assert_eq!(bytes_per_channel, 4);
                let sample_bytes = data_slice.len() - data_slice.len() % 4;
                let mut pcm16 = Vec::with_capacity(sample_bytes / 2);
                for bytes in data_slice[..sample_bytes].chunks_exact(4) {
                    let sample = f32::from_le_bytes(bytes.try_into().unwrap());
                    let sample = if sample.is_finite() {
                        sample.clamp(-1.0, 1.0)
                    } else {
                        0.0
                    };
                    let sample = (sample * i16::MAX as f32).round() as i16;
                    pcm16.extend_from_slice(&sample.to_le_bytes());
                }
                let al_format = if format.channels_per_frame == 1 {
                    al::AL_FORMAT_MONO16
                } else {
                    al::AL_FORMAT_STEREO16
                };
                return (al_format, format.sample_rate as ALsizei, pcm16);
            }

            // In case the audio format has inconsistent values, we apply some
            // processing before passing it to OpenAL.
            // This is the case in Resident Evil 4
            let processed_data: Vec<u8> = if actual_bytes_per_frame == format.bytes_per_frame {
                data_slice.to_owned()
            } else {
                let actual_frame_count = data_slice.len() / actual_bytes_per_frame as usize;
                let processed_frame_count = format.bytes_per_frame as usize * actual_frame_count;
                let mut processed_data = Vec::<u8>::with_capacity(processed_frame_count);
                for frame in data_slice.chunks(actual_bytes_per_frame as usize) {
                    // Fetch only frame bytes
                    let frame_bytes = &frame[frame.len() - format.bytes_per_frame as usize..];
                    // Change from big to little endian
                    // It's been observed in Resident Evil 4 that, although the
                    // audio format doesn't say anything about it being in big
                    // endian, the data in the buffer has their values in big
                    // endian and must be converted to little endian before
                    // passing them to OpenAL.
                    match format.bytes_per_frame {
                        1 => processed_data.extend(
                            &u8::from_be_bytes(frame_bytes.try_into().unwrap()).to_le_bytes(),
                        ),
                        2 => processed_data.extend_from_slice(
                            &u16::from_be_bytes(frame_bytes.try_into().unwrap()).to_le_bytes(),
                        ),
                        4 => processed_data.extend_from_slice(
                            &u32::from_be_bytes(frame_bytes.try_into().unwrap()).to_le_bytes(),
                        ),
                        8 => processed_data.extend_from_slice(
                            &u64::from_be_bytes(frame_bytes.try_into().unwrap()).to_le_bytes(),
                        ),
                        16 => processed_data.extend_from_slice(
                            &u128::from_be_bytes(frame_bytes.try_into().unwrap()).to_le_bytes(),
                        ),
                        _ => unimplemented!(),
                    };
                }
                processed_data
            };

            let f = match (actual_channels_per_frame, format.bits_per_channel) {
                (1, 8) => al::AL_FORMAT_MONO8,
                (1, 16) => al::AL_FORMAT_MONO16,
                (2, 8) => al::AL_FORMAT_STEREO8,
                (2, 16) => al::AL_FORMAT_STEREO16,
                (2, 32) => {
                    assert!((format.format_flags & kAudioFormatFlagIsSignedInteger) != 0);
                    assert!(processed_data.len().is_multiple_of(4));
                    let new_size = (processed_data.len() / 4) * 2; // size from 32-bit to 16-bit
                    let mut new_processed_data = Vec::<u8>::with_capacity(new_size);
                    // Fixed point (e.g. 8.24, audio units' canonical format)
                    // has 1.0 at 1 << fraction bits, integers at 1 << 31.
                    let fraction_bits = (format.format_flags >> 7) & 0x3f;
                    let shift = if fraction_bits == 0 {
                        16
                    } else {
                        fraction_bits.saturating_sub(15)
                    };
                    for chunk in processed_data.chunks(4) {
                        let val: i32 = i32::from_le_bytes(chunk.try_into().unwrap());
                        let new_val = (val >> shift).clamp(i16::MIN.into(), i16::MAX.into()) as i16;
                        new_processed_data.extend(new_val.to_le_bytes());
                    }
                    return (
                        al::AL_FORMAT_STEREO16,
                        format.sample_rate as ALsizei,
                        new_processed_data,
                    );
                }
                _ => unreachable!(),
            };
            (f, format.sample_rate as ALsizei, processed_data)
        }
        _ => unreachable!(),
    }
}

#[cfg(windows)]
fn windows_pcm_depth(frames: u32, hz: f64) -> usize {
    if frames == 0 || !hz.is_finite() || hz <= 0.0 { return 2; }
    (0.2 * hz / f64::from(frames)).ceil().clamp(2.0,4.0) as usize
}

#[cfg(all(windows,test))]
#[test]
fn phase28_pcm_depth_is_bounded() {
    assert_eq!(windows_pcm_depth(0,44100.0),2);
    assert_eq!(windows_pcm_depth(1024,f64::NAN),2);
    assert_eq!(windows_pcm_depth(2048,44100.0),4);
    assert_eq!(windows_pcm_depth(4096,44100.0),3);
    assert_eq!(windows_pcm_depth(8192,44100.0),2);
}

/// Ensure an audio queue has an OpenAL source and at least one queued OpenAL
/// buffer.
/// Returns the number of frames decoded.
fn prime_audio_queue(env: &mut Environment, in_aq: AudioQueueRef) -> Result<u32, ()> {
    let (state, context) =
        State::get_with_context(&mut env.framework_state, &mut env.openal_manager);

    let host_object = state.audio_queues.get_mut(&in_aq).unwrap();

    if !is_supported_audio_format(&host_object.format) {
        return Err(());
    }

    if host_object.al_source.is_none() {
        // If not clamped, OpenAL generates an error.
        // While Apple's docs states that this range is expected,
        // setting outside of range values do not generate errors
        // (tested on both macOS and iOS).
        let volume = host_object.volume.clamp(0.0, 1.0);
        let mut al_source = 0;
        unsafe {
            context.GenSources(1, &mut al_source);
            context.Sourcef(al_source, al::AL_MAX_GAIN, volume);
            assert!(context.GetError() == 0);
        };
        host_object.al_source = Some(al_source);
    }
    let al_source = host_object.al_source.unwrap();

    let mut frames_prepared = 0;
    loop {
        let mut al_buffers_queued = 0;
        let mut al_buffers_processed = 0;
        unsafe {
            context.GetSourcei(al_source, al::AL_BUFFERS_QUEUED, &mut al_buffers_queued);
            context.GetSourcei(
                al_source,
                al::AL_BUFFERS_PROCESSED,
                &mut al_buffers_processed,
            );
            assert!(context.GetError() == 0);
        }
        let al_buffers_queued: usize = al_buffers_queued.try_into().unwrap();
        let al_buffers_processed: usize = al_buffers_processed.try_into().unwrap();

        assert!(al_buffers_queued <= host_object.buffer_queue.len());
        let unprocessed_buffers = al_buffers_queued - al_buffers_processed;

        let depth = 2;
        #[cfg(windows)]
        let depth = if crate::phase1::bounce_audio()
            && host_object.offline_render_format.is_none()
            && host_object.format.format_id == kAudioFormatLinearPCM
            && host_object.format.bytes_per_frame != 0
        {
            let supplied = host_object.buffer_queue.len();
            crate::phase1::render_stat(3, supplied as u32);
            crate::phase1::render_stat(4, unprocessed_buffers as u32);
            host_object.buffer_queue.front().map_or(depth, |buffer| {
                let frames = env.mem.read(*buffer).audio_data_byte_size / host_object.format.bytes_per_frame;
                let hz = host_object.format.sample_rate;
                crate::phase1::render_stat(5, (1000.0 * f64::from(frames) / hz) as u32);
                windows_pcm_depth(frames, hz)
            })
        } else { depth };
        if unprocessed_buffers >= depth || al_buffers_queued == host_object.buffer_queue.len() {
            break;
        }

        let next_buffer_idx = al_buffers_queued;
        let next_buffer_ref = host_object.buffer_queue[next_buffer_idx];
        let next_buffer = env.mem.read(next_buffer_ref);

        log_dbg!(
            "Decoding buffer {:?} for queue {:?}",
            next_buffer_ref,
            in_aq
        );

        let next_al_buffer = host_object.al_unused_buffers.pop().unwrap_or_else(|| {
            let mut al_buffer = 0;
            unsafe { context.GenBuffers(1, &mut al_buffer) };
            assert!(unsafe { context.GetError() } == 0);
            al_buffer
        });

        let mp3 = if host_object.format.format_id == kAudioFormatMPEGLayer3 {
            let data = env.mem.bytes_at(
                next_buffer.audio_data.cast(),
                next_buffer.audio_data_byte_size,
            );
            let decoder = host_object
                .mp3_decoder
                .get_or_insert_with(Mp3StreamDecoder::new);
            decoder.decode(data)
        } else {
            None
        };
        let (al_format, al_frequency, data) = match mp3 {
            Some((pcm, sample_rate, channels)) => (
                if channels == 1 {
                    al::AL_FORMAT_MONO16
                } else {
                    al::AL_FORMAT_STEREO16
                },
                sample_rate as ALsizei,
                pcm,
            ),
            None => {
                let packets = host_object
                    .packets
                    .get(&next_buffer_ref)
                    .cloned()
                    .unwrap_or_default();
                if is_app_compressed(&host_object.format, &packets) {
                    let data = env.mem.bytes_at(
                        next_buffer.audio_data.cast(),
                        next_buffer.audio_data_byte_size,
                    );
                    decode_app_packets(host_object, data, &packets)
                } else {
                    decode_buffer(
                        &env.mem,
                        &host_object.format,
                        next_buffer.audio_data.cast(),
                        next_buffer.audio_data_byte_size,
                    )
                }
            }
        };
        unsafe {
            context.BufferData(
                next_al_buffer,
                al_format,
                data.as_ptr() as *const ALvoid,
                data.len().try_into().unwrap(),
                al_frequency,
            )
        };
        if host_object.is_running != AudioQueueIsRunning::Stopped {
            // Graceful stops must also play the last prefetched block if
            // the mixer drained during the callback that discovered EOF.
            // The mixer may consume the last block during a guest refill.
            // Resume at the new samples atomically, never at a consumed prefix.
            let resumed = context.append_audio_unit_buffer(al_source, next_al_buffer);
            if resumed && env.options.display_trace {
                log!("AudioQueue resumed at fresh buffer {:?} index {}", in_aq, next_buffer_idx);
            }
        } else {
            unsafe { context.SourceQueueBuffers(al_source, 1, &next_al_buffer) };
        }
        assert!(unsafe { context.GetError() } == 0);

        let bytes_per_frame = match al_format {
            al::AL_FORMAT_MONO8 => 1,
            al::AL_FORMAT_MONO16 | al::AL_FORMAT_STEREO8 => 2,
            _ => 4,
        };
        frames_prepared += (data.len() / bytes_per_frame) as u32;
    }
    Ok(frames_prepared)
}

/// Whether an AAC or ALAC buffer is compressed data the app parsed itself,
/// rather than from a file touchHLE has already decoded, whose packets are
/// all full-size 16-bit PCM except maybe the last.
fn is_app_compressed(format: &AudioStreamBasicDescription, packets: &[(u64, u32)]) -> bool {
    if !matches!(
        format.format_id,
        kAudioFormatMPEG4AAC | kAudioFormatAppleLossless
    ) {
        return false;
    }
    let decoded_size = format.frames_per_packet * format.channels_per_frame * 2;
    packets
        .first()
        .is_some_and(|&(_, size)| size != decoded_size)
}

/// Decodes AAC or ALAC the app parsed itself, or makes silence of the same
/// length if it can't, e.g. for HE-AAC.
fn decode_app_packets(
    host_object: &mut AudioQueueHostObject,
    data: &[u8],
    packets: &[(u64, u32)],
) -> (ALenum, ALsizei, Vec<u8>) {
    let format = &host_object.format;
    let sample_rate = format.sample_rate as u32;
    let channels = format.channels_per_frame;
    let is_aac = format.format_id == kAudioFormatMPEG4AAC;
    let frames_per_packet = match format.frames_per_packet {
        0 if is_aac => 1024,
        0 => 4096,
        frames => frames,
    };
    // kAppleLosslessFormatFlag_16BitSourceData etc.
    let bit_depth = match format.format_flags {
        2 => 20,
        3 => 24,
        4 => 32,
        _ => 16,
    };
    let cookie = host_object.magic_cookie.as_deref();
    let decoder = host_object.packet_decoder.get_or_insert_with(|| {
        let decoder = if is_aac {
            PacketStreamDecoder::new_aac(sample_rate, channels, cookie)
        } else {
            PacketStreamDecoder::new_alac(
                sample_rate,
                channels,
                bit_depth,
                frames_per_packet,
                cookie,
            )
        };
        if decoder.is_none() {
            log!("Warning: can't decode this audio queue's format, it will be silent.");
        }
        decoder
    });
    let (pcm, sample_rate, channels) = decoder
        .as_mut()
        .and_then(|decoder| decoder.decode(data, packets))
        .unwrap_or_else(|| {
            let len = packets.len() * frames_per_packet as usize * channels as usize * 2;
            (vec![0; len], sample_rate, channels)
        });
    let al_format = if channels == 1 {
        al::AL_FORMAT_MONO16
    } else {
        al::AL_FORMAT_STEREO16
    };
    (al_format, sample_rate as ALsizei, pcm)
}

/// The number of frames in an OpenAL buffer.
fn al_buffer_frames(context: &OpenAL<'_>, al_buffer: ALuint) -> u64 {
    let get = |param| {
        let mut value = 0;
        // GetBufferi() writes through its *const pointer.
        unsafe { context.GetBufferi(al_buffer, param, (&raw mut value).cast_const()) };
        value
    };
    let (size, bits, channels) = (get(al::AL_SIZE), get(al::AL_BITS), get(al::AL_CHANNELS));
    let bytes_per_frame = (bits / 8) * channels;
    if bytes_per_frame <= 0 {
        return 0;
    }
    (size / bytes_per_frame).try_into().unwrap_or(0)
}

fn unqueue_buffers<F: FnMut(ALuint)>(al_source: ALuint, context: &OpenAL<'_>, mut callback: F) {
    loop {
        let mut al_buffers_processed = 0;
        unsafe {
            context.GetSourcei(
                al_source,
                al::AL_BUFFERS_PROCESSED,
                &mut al_buffers_processed,
            );
            assert!(context.GetError() == 0);
        }
        if al_buffers_processed == 0 {
            break;
        }

        let mut al_buffer = 0;
        unsafe {
            context.SourceUnqueueBuffers(al_source, 1, &mut al_buffer);
            assert!(context.GetError() == 0);
        }

        callback(al_buffer);
    }
}

// Helper function to dispose of audio queue immediately
fn dispose_audio_queue_now(env: &mut Environment, in_aq: AudioQueueRef) -> OSStatus {
    let (state, context) =
        State::get_with_context(&mut env.framework_state, &mut env.openal_manager);

    let mut host_object = state.audio_queues.remove(&in_aq).unwrap();
    log_dbg!("Disposing of audio queue {:?}", in_aq);

    env.mem.free(in_aq.cast());

    for buffer_ptr in host_object.buffers {
        let buffer = env.mem.read(buffer_ptr);
        env.mem.free(buffer.audio_data);
        env.mem.free(buffer_ptr.cast());
    }

    if let Some(al_source) = host_object.al_source {
        unsafe {
            context.SourceStop(al_source);
            assert!(context.GetError() == 0);
        }

        unqueue_buffers(al_source, &context, |al_buffer| {
            host_object.al_unused_buffers.push(al_buffer)
        });

        unsafe {
            context.DeleteBuffers(
                host_object.al_unused_buffers.len().try_into().unwrap(),
                host_object.al_unused_buffers.as_ptr(),
            );
            assert!(context.GetError() == 0);
            context.DeleteSources(1, &al_source);
            assert!(context.GetError() == 0);
        }
    }

    ns_run_loop::remove_audio_queue(env, host_object.run_loop, in_aq);

    0 // success
}

/// For use by `NSRunLoop`: check the status of an audio queue, recycle buffers,
/// call callbacks, push new buffers etc.
pub fn handle_audio_queue(env: &mut Environment, in_aq: AudioQueueRef) {
    handle_with_callback(env, in_aq, |env, callback, data, queue, buffer| {
        let () = callback.call_from_host(env, (data, queue, buffer));
    });
}

#[cfg(test)]
pub(crate) fn fully_stopped_for_test(env: &mut Environment, queue: AudioQueueRef) -> bool {
    let host = &State::get(&mut env.framework_state).audio_queues[&queue];
    !host.started && !host.is_running_handler && host.is_running == AudioQueueIsRunning::Stopped
}

pub(crate) fn on_running_queue_drain(
    env: &mut Environment,
    queue: AudioQueueRef,
    callback: fn(&mut Environment, MutVoidPtr, AudioQueueRef),
) {
    let host = State::get(&mut env.framework_state).audio_queues.get_mut(&queue).unwrap();
    // Short clips can hit EOF while prefetching, before playback starts.
    if host.is_running == AudioQueueIsRunning::Running {
        host.on_drain = Some(callback);
    }
}

pub(crate) fn handle_with_callback(
    env: &mut Environment,
    in_aq: AudioQueueRef,
    mut refill: impl FnMut(&mut Environment, AudioQueueOutputCallback, MutVoidPtr, AudioQueueRef, AudioQueueBufferRef),
) {
    // Collect used buffers and call the user callback so the app can provide
    // new buffers.

    let (state, context) =
        State::get_with_context(&mut env.framework_state, &mut env.openal_manager);

    let host_object = state.audio_queues.get_mut(&in_aq).unwrap();
    if !queue_uses_openal_rendering(host_object.offline_render_format) {
        return;
    }
    let Some(al_source) = host_object.al_source else {
        return;
    };
    if !is_supported_audio_format(&host_object.format) {
        return;
    }
    if host_object.is_running_handler {
        // Already running, prevent infinite loop from reentrancy
        return;
    }

    let queue_id = host_object.queue_id;
    host_object.is_running_handler = true;

    let mut buffers_to_reuse = Vec::new();

    unqueue_buffers(al_source, &context, |al_buffer| {
        host_object.frames_played += al_buffer_frames(&context, al_buffer);
        host_object.al_unused_buffers.push(al_buffer);
        let buffer_ref = host_object.buffer_queue.pop_front().unwrap();
        buffers_to_reuse.push(buffer_ref);
    });

    let &mut AudioQueueHostObject {
        callback_proc,
        callback_user_data,
        ..
    } = host_object;

    for buffer_ref in buffers_to_reuse.drain(..) {
        log_dbg!(
            "Recyling buffer {:?} for queue {:?}. Calling callback {:?} with user data {:?}.",
            buffer_ref,
            in_aq,
            callback_proc,
            callback_user_data
        );

        refill(env, callback_proc, callback_user_data, in_aq, buffer_ref);

        if !State::get(&mut env.framework_state)
            .audio_queues
            .get(&in_aq)
            .is_some_and(|queue| queue.queue_id == queue_id)
        {
            return;
        }
    }

    // A refill callback may stop or pause this queue. Re-read the state
    // before attempting underrun recovery so it cannot undo that request.
    let queue = State::get(&mut env.framework_state).audio_queues.get_mut(&in_aq).unwrap();
    let is_running = queue.is_running;
    if is_running == AudioQueueIsRunning::Stopped {
        queue.is_running_handler = false;
        return;
    }
    _ = prime_audio_queue(env, in_aq);

    let context = env
        .framework_state
        .audio_toolbox
        .make_al_context_current(&mut env.openal_manager);

    // Running queues resume only on fresh data. SourcePlay here can
    // rewind a block that finished between prime and the state query.
    if is_running == AudioQueueIsRunning::Stopping {
        let mut al_source_state = 0;
        unsafe {
            context.GetSourcei(al_source, al::AL_SOURCE_STATE, &mut al_source_state);
            assert!(context.GetError() == 0);
        }

        // If OpenAL still says the source is stopped, it must have run out of
        // data, and therefore it's time to complete the "asynchronous stop".
        if al_source_state == al::AL_STOPPED {
            log_dbg!(
                "OpenAL source stopped for queue {:?}, completing asynchronous stop.",
                in_aq
            );
            let queue = State::get(&mut env.framework_state).audio_queues.get_mut(&in_aq).unwrap();
            let completion = queue.on_drain.take();
            let data = queue.callback_user_data;
            finish_stopping_audio_queue(env, in_aq);
            if !State::get(&mut env.framework_state).audio_queues
                .get(&in_aq).is_some_and(|q| q.queue_id == queue_id) { return; }
            if let Some(callback) = completion {
                if let Some(queue) = State::get(&mut env.framework_state).audio_queues.get_mut(&in_aq) {
                    queue.is_running_handler = false;
                    // The callback may synchronously dispose this queue or start another.
                    if !queue.started { callback(env, data, in_aq); }
                }
                return;
            }

            if !State::get(&mut env.framework_state)
                .audio_queues
                .contains_key(&in_aq)
            {
                return;
            }
        }
    }

    if let Some(host_object) = State::get(&mut env.framework_state)
        .audio_queues
        .get_mut(&in_aq)
    {
        host_object.is_running_handler = false;
    }
}

fn AudioQueuePrime(
    env: &mut Environment,
    in_aq: AudioQueueRef,
    _in_number_of_frames_to_prepare: u32,
    out_number_of_frames_prepared: MutPtr<u32>,
) -> OSStatus {
    return_if_null!(in_aq);

    let uses_openal = State::get(&mut env.framework_state)
        .audio_queues
        .get(&in_aq)
        .is_some_and(|queue| queue_uses_openal_rendering(queue.offline_render_format));
    if !uses_openal {
        if !out_number_of_frames_prepared.is_null() {
            env.mem.write(out_number_of_frames_prepared, 0);
        }
        return 0;
    }

    match prime_audio_queue(env, in_aq) {
        Ok(frames_prepared) => {
            if !out_number_of_frames_prepared.is_null() {
                env.mem
                    .write(out_number_of_frames_prepared, frames_prepared);
            }
            0 // success
        }
        Err(_) => {
            log!("Warning: Cannot prime audio queue!");
            kAudioQueueErr_CannotStart
        }
    }
}

fn notify_aq_is_running(env: &mut Environment, in_aq: AudioQueueRef) {
    let host_object = State::get(&mut env.framework_state)
        .audio_queues
        .get_mut(&in_aq)
        .unwrap();

    let id = host_object.queue_id;
    let running = host_object.is_running;
    // An earlier callback can unregister a sibling, replace it with the same
    // arguments, stop playback or dispose the entire queue.
    for (token, in_proc, in_user_data) in host_object.running_listeners.clone() {
        let Some(queue) = State::get(&mut env.framework_state).audio_queues.get(&in_aq)
            else { return; };
        if queue.queue_id != id || queue.is_running != running { return; }
        if !queue.running_listeners.iter().any(|entry| entry.0 == token) { continue; }
        <GuestFunction as CallFromHost<(), (MutVoidPtr, Ptr<OpaqueAudioQueue, true>, u32)>>::
        call_from_host(
            &in_proc, env, (in_user_data, in_aq, kAudioQueueProperty_IsRunning)
        );
    }
}

pub fn AudioQueueStart(
    env: &mut Environment,
    in_aq: AudioQueueRef,
    in_device_start_time: ConstPtr<AudioTimeStamp>,
) -> OSStatus {
    #[cfg(any(windows, target_os = "ios"))]
    {
        use crate::audio::openal::meter::{record, Stage};
        record(Stage::Queue);
    }
    return_if_null!(in_aq);

    assert!(in_device_start_time.is_null()); // TODO

    // OpenAL SourcePlay rewinds an already playing source. Repeated queue
    // starts must preserve its cursor. Paused queues use Stopped and resume
    // below, and refill still handles underruns independently.
    if State::get(&mut env.framework_state).audio_queues.get(&in_aq)
        .is_some_and(|q| q.is_running == AudioQueueIsRunning::Running) {
        return 0;
    }

    let uses_openal = State::get(&mut env.framework_state)
        .audio_queues
        .get(&in_aq)
        .is_some_and(|queue| queue_uses_openal_rendering(queue.offline_render_format));
    if uses_openal {
        _ = prime_audio_queue(env, in_aq);
    }

    let (state, context) =
        State::get_with_context(&mut env.framework_state, &mut env.openal_manager);

    let host_object = state.audio_queues.get_mut(&in_aq).unwrap();

    host_object.is_running = AudioQueueIsRunning::Running;
    host_object.started = true;

    if uses_openal && is_supported_audio_format(&host_object.format) {
        let al_source = host_object.al_source.unwrap();
        unsafe { context.SourcePlay(al_source) };
        assert!(unsafe { context.GetError() } == 0);
    } else if uses_openal {
        log!(
            "AudioQueueStart: Unsupported format {:?}",
            host_object.format
        );
    }

    notify_aq_is_running(env, in_aq);

    0 // success
}

pub fn AudioQueuePause(env: &mut Environment, in_aq: AudioQueueRef) -> OSStatus {
    return_if_null!(in_aq);

    let (state, context) =
        State::get_with_context(&mut env.framework_state, &mut env.openal_manager);

    let host_object = state.audio_queues.get_mut(&in_aq).unwrap();
    // FIXME: is this correct? is it notifiable?
    host_object.is_running = AudioQueueIsRunning::Stopped;
    if let Some(al_source) = host_object.al_source {
        unsafe { context.SourcePause(al_source) };
        assert!(unsafe { context.GetError() } == 0);
    }

    0 // success
}

fn finish_stopping_audio_queue(env: &mut Environment, in_aq: AudioQueueRef) {
    // OpenAL stop is not done here because it would be redundant in the case
    // of an asynchronous stop, where the audio queue stopping is triggered by
    // the OpenAL queue stopping.
    AudioQueueReset(env, in_aq);

    let (id, changed, is_running_handler, dispose_when_stopped) = {
        let host_object = State::get(&mut env.framework_state)
            .audio_queues
            .get_mut(&in_aq)
            .unwrap();
        let changed = host_object.is_running != AudioQueueIsRunning::Stopped;
        host_object.is_running = AudioQueueIsRunning::Stopped;
        host_object.started = false;
        (
            host_object.queue_id, changed,
            host_object.is_running_handler,
            host_object.dispose_when_stopped,
        )
    };

    if changed { notify_aq_is_running(env, in_aq); }

    if dispose_when_stopped && State::get(&mut env.framework_state).audio_queues
        .get(&in_aq).is_some_and(|q| q.queue_id == id) {
        if is_running_handler {
            log_dbg!(
                "Completing deferred AudioQueueDispose for queue {:?}.",
                in_aq
            );
        }
        dispose_audio_queue_now(env, in_aq);
    }
}

pub fn AudioQueueStop(env: &mut Environment, in_aq: AudioQueueRef, in_immediate: bool) -> OSStatus {
    return_if_null!(in_aq);

    if in_immediate {
        log_dbg!("Performing immediate AudioQueueStop for {:?}.", in_aq);

        let (state, context) =
            State::get_with_context(&mut env.framework_state, &mut env.openal_manager);

        let host_object = state.audio_queues.get_mut(&in_aq).unwrap();
        if let Some(al_source) = host_object.al_source {
            unsafe { context.SourceStop(al_source) };
            assert!(unsafe { context.GetError() } == 0);
        };

        finish_stopping_audio_queue(env, in_aq);
    } else {
        let state = State::get(&mut env.framework_state);
        let host_object = state.audio_queues.get_mut(&in_aq).unwrap();
        if host_object.is_running != AudioQueueIsRunning::Stopped {
            log_dbg!("Starting asynchronous AudioQueueStop for {:?}.", in_aq);
            host_object.is_running = AudioQueueIsRunning::Stopping;
        } else {
            log_dbg!(
                "Ignoring asynchronous AudioQueueStop for {:?} (already stopped).",
                in_aq
            );
        }
    }

    0 // success
}

fn AudioQueueReset(env: &mut Environment, in_aq: AudioQueueRef) -> OSStatus {
    return_if_null!(in_aq);

    let (state, context) =
        State::get_with_context(&mut env.framework_state, &mut env.openal_manager);

    log_dbg!("Resetting queue {:?}.", in_aq);

    let host_object = state.audio_queues.get_mut(&in_aq).unwrap();

    if let Some(al_source) = host_object.al_source {
        unsafe {
            let mut al_source_state = 0;
            context.GetSourcei(al_source, al::AL_SOURCE_STATE, &mut al_source_state);
            assert!(context.GetError() == 0);
            if al_source_state != al::AL_STOPPED {
                // If the source is not already stopped, it must be stopped in
                // order to be able to clear its buffer queue. Note that the
                // audio queue may still be considered "running".
                context.SourceStop(al_source);
                assert!(context.GetError() == 0);
            }
        }

        unqueue_buffers(al_source, &context, |al_buffer| {
            host_object.al_unused_buffers.push(al_buffer);
            host_object.buffer_queue.pop_front().unwrap();
        });
    }

    host_object.buffer_queue.clear();
    host_object.frames_played = 0;
    if let Some(decoder) = &mut host_object.mp3_decoder {
        decoder.reset();
    }
    if let Some(Some(decoder)) = &mut host_object.packet_decoder {
        decoder.reset();
    }

    0 // success
}

fn AudioQueueCreateTimeline(
    env: &mut Environment,
    in_aq: AudioQueueRef,
    out_timeline: MutPtr<AudioQueueTimelineRef>,
) -> OSStatus {
    return_if_null!(in_aq);
    return_if_null!(out_timeline);

    // A timeline only matters for reporting discontinuities, e.g. when the
    // output device changes, which never happens here.
    let timeline = env
        .mem
        .alloc_and_write(OpaqueAudioQueueTimeline { _filler: 0 });
    env.mem.write(out_timeline, timeline);
    0 // success
}

fn AudioQueueDisposeTimeline(
    env: &mut Environment,
    in_aq: AudioQueueRef,
    in_timeline: AudioQueueTimelineRef,
) -> OSStatus {
    return_if_null!(in_aq);
    return_if_null!(in_timeline);

    env.mem.free(in_timeline.cast());
    0 // success
}

pub(crate) fn played_frames(env: &mut Environment, queue: AudioQueueRef) -> Option<u64> {
    let (state, context) =
        State::get_with_context(&mut env.framework_state, &mut env.openal_manager);
    let host = state.audio_queues.get(&queue)?;
    if !host.started {
        return None;
    }
    let mut offset = 0;
    if let Some(source) = host.al_source {
        unsafe { context.GetSourcei(source, al::AL_SAMPLE_OFFSET, &mut offset) };
    }
    Some(host.frames_played + u64::try_from(offset).unwrap_or(0))
}

fn AudioQueueGetCurrentTime(
    env: &mut Environment,
    in_aq: AudioQueueRef,
    _in_timeline: AudioQueueTimelineRef,
    out_time_stamp: MutPtr<AudioTimeStamp>,
    out_timeline_discontinuity: MutPtr<u8>, // Boolean*
) -> OSStatus {
    return_if_null!(in_aq);

    let host_time = crate::libc::mach::time::mach_absolute_time(env);

    let Some(sample_time) = played_frames(env, in_aq) else {
        return kAudioQueueErr_InvalidRunState;
    };

    if !out_time_stamp.is_null() {
        env.mem.write(
            out_time_stamp,
            AudioTimeStamp {
                sample_time: sample_time as f64,
                host_time,
                flags: kAudioTimeStampSampleTimeValid | kAudioTimeStampHostTimeValid,
                ..Default::default()
            },
        );
    }
    if !out_timeline_discontinuity.is_null() {
        env.mem.write(out_timeline_discontinuity, 0);
    }
    0 // success
}

fn AudioQueueFlush(_env: &mut Environment, in_aq: AudioQueueRef) -> OSStatus {
    return_if_null!(in_aq);
    // TODO
    0 // success
}

fn AudioQueueFreeBuffer(
    env: &mut Environment,
    in_aq: AudioQueueRef,
    in_buffer: AudioQueueBufferRef,
) -> OSStatus {
    return_if_null!(in_aq);

    let host_object = State::get(&mut env.framework_state)
        .audio_queues
        .get_mut(&in_aq)
        .unwrap();

    if host_object.buffer_queue.contains(&in_buffer) {
        return kAudioQueueErr_BufferInQueue;
    }

    if let Some(index) = host_object.buffers.iter().position(|x| x == &in_buffer) {
        host_object.buffers.remove(index);

        log_dbg!("Freeing buffer: {:?}", in_buffer);

        let buffer = env.mem.read(in_buffer);
        env.mem.free(buffer.audio_data);
        env.mem.free(in_buffer.cast());

        0 // success
    } else {
        kAudioQueueErr_InvalidBuffer
    }
}

pub fn AudioQueueDispose(
    env: &mut Environment,
    in_aq: AudioQueueRef,
    in_immediate: bool,
) -> OSStatus {
    return_if_null!(in_aq);

    if in_immediate {
        dispose_audio_queue_now(env, in_aq)
    } else {
        let host_object = State::get(&mut env.framework_state)
            .audio_queues
            .get_mut(&in_aq)
            .unwrap();

        host_object.dispose_when_stopped = true;

        if host_object.is_running != AudioQueueIsRunning::Stopped {
            log_dbg!(
                "Deferring AudioQueueDispose for {:?} until queue stops.",
                in_aq
            );
            host_object.is_running = AudioQueueIsRunning::Stopping;
            0 // success (async)
        } else {
            // Already stopped, dispose immediately.
            dispose_audio_queue_now(env, in_aq)
        }
    }
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(AudioQueueNewOutput(_, _, _, _, _, _, _)),
    export_c_func!(AudioQueueGetParameter(_, _, _)),
    export_c_func!(AudioQueueSetParameter(_, _, _)),
    export_c_func!(AudioQueueAllocateBufferWithPacketDescriptions(_, _, _, _)),
    export_c_func!(AudioQueueAllocateBuffer(_, _, _)),
    export_c_func!(AudioQueueEnqueueBuffer(_, _, _, _)),
    export_c_func!(AudioQueueEnqueueBufferWithParameters(
        _,
        _,
        _,
        _,
        _,
        _,
        _,
        _,
        _,
        _
    )),
    export_c_func!(AudioQueueAddPropertyListener(_, _, _, _)),
    export_c_func!(AudioQueueRemovePropertyListener(_, _, _, _)),
    export_c_func!(AudioQueueGetPropertySize(_, _, _)),
    export_c_func!(AudioQueueGetProperty(_, _, _, _)),
    export_c_func!(AudioQueueSetProperty(_, _, _, _)),
    export_c_func!(AudioQueueSetOfflineRenderFormat(_, _, _)),
    export_c_func!(AudioQueueOfflineRender(_, _, _, _)),
    export_c_func!(AudioQueuePrime(_, _, _)),
    export_c_func!(AudioQueueStart(_, _)),
    export_c_func!(AudioQueuePause(_)),
    export_c_func!(AudioQueueStop(_, _)),
    export_c_func!(AudioQueueReset(_)),
    export_c_func!(AudioQueueFlush(_)),
    export_c_func!(AudioQueueCreateTimeline(_, _)),
    export_c_func!(AudioQueueDisposeTimeline(_, _)),
    export_c_func!(AudioQueueGetCurrentTime(_, _, _, _)),
    export_c_func!(AudioQueueFreeBuffer(_, _)),
    export_c_func!(AudioQueueDispose(_, _)),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn float_pcm_is_supported_and_converted_to_pcm16() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let format = AudioStreamBasicDescription {
            sample_rate: 44_100.0,
            format_id: kAudioFormatLinearPCM,
            format_flags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
            bytes_per_packet: 8,
            frames_per_packet: 1,
            bytes_per_frame: 8,
            channels_per_frame: 2,
            bits_per_channel: 32,
            _reserved: 0,
        };
        let bytes: [u8; 16] = [
            0x00, 0x00, 0x80, 0x3f, // 1.0
            0x00, 0x00, 0x80, 0xbf, // -1.0
            0x00, 0x00, 0x00, 0x3f, // 0.5
            0x00, 0x00, 0xc0, 0x7f, // NaN
        ];
        let data: MutPtr<u8> = env.mem.alloc(bytes.len() as GuestUSize).cast();
        env.mem
            .bytes_at_mut(data, bytes.len() as GuestUSize)
            .copy_from_slice(&bytes);

        assert!(is_supported_audio_format(&format));
        let (al_format, frequency, decoded) =
            decode_buffer(&env.mem, &format, data.cast(), bytes.len() as GuestUSize);
        assert_eq!(al_format, al::AL_FORMAT_STEREO16);
        assert_eq!(frequency, 44_100);
        assert_eq!(
            decoded,
            [
                i16::MAX.to_le_bytes(),
                (-i16::MAX).to_le_bytes(),
                16384i16.to_le_bytes(),
                0i16.to_le_bytes(),
            ]
            .concat()
        );
    }
}
