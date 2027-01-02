/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Bounded first implementation of the Audio Converter Services lifecycle.

use super::audio_unit::{AudioBuffer, AudioBufferList};
use crate::abi::{CallFromHost, GuestFunction};
use std::collections::HashMap;

use crate::dyld::{export_c_func, FunctionExports};
use crate::frameworks::carbon_core::{paramErr, OSStatus};
use crate::frameworks::core_audio_types::{fourcc, AudioStreamBasicDescription};
use crate::mem::{ConstVoidPtr, ConstPtr, MutPtr, MutVoidPtr, Ptr};
use crate::Environment;

type AudioConverterRef = MutVoidPtr;

const K_AUDIO_CONVERTER_ERR_FORMAT_NOT_SUPPORTED: OSStatus = fourcc(b"fmt?") as i32;

#[derive(Default)]
pub struct State {
    revision: u64,
    converters: HashMap<AudioConverterRef, AudioConverterHostObject>,
}

impl State {
    fn is_current(&self, key: AudioConverterRef, revision: u64) -> bool {
        self.converters.get(&key).is_some_and(|host| host.revision == revision)
    }
}

#[derive(Copy, Clone)]
struct AudioConverterHostObject {
    revision: u64,
    source: AudioStreamBasicDescription,
    destination: AudioStreamBasicDescription,
    phase: f64,
    held: Option<f32>,
    packet: Packet,
    channel_map: [i32; 2],
}

fn AudioConverterNew(
    env: &mut Environment,
    source_format: ConstPtr<AudioStreamBasicDescription>,
    destination_format: ConstPtr<AudioStreamBasicDescription>,
    out_converter: MutPtr<AudioConverterRef>,
) -> OSStatus {
    if source_format.is_null() || destination_format.is_null() || out_converter.is_null() {
        return paramErr;
    }
    env.mem.write(out_converter, Ptr::null());
    let source = env.mem.read(source_format);
    let destination = env.mem.read(destination_format);
    log!(
        "AudioConverterNew source={:?} destination={:?}",
        source,
        destination
    );

    if source != destination && !mono_pcm(source, destination) && !mono_ima(source, destination) {
        log!("AudioConverterNew: conversion is not supported yet");
        return K_AUDIO_CONVERTER_ERR_FORMAT_NOT_SUPPORTED;
    }

    let converter = env.mem.alloc(1);
    let registry = &mut env.framework_state.audio_toolbox.audio_converter;
    registry.revision = registry.revision.wrapping_add(1);
    let revision = registry.revision;
    let previous = env
        .framework_state
        .audio_toolbox
        .audio_converter
        .converters
        .insert(
            converter,
            AudioConverterHostObject {
                revision,
                source,
                destination,
                phase: 0.0,
                held: None,
                packet: Packet::empty(),
                channel_map: [0, 0],
            },
        );
    assert!(previous.is_none());
    env.mem.write(out_converter, converter);
    0
}

// AudioConverter.h kAudioConverterChannelMap. A reset flushes buffered
// data but preserves channel assignments.
fn AudioConverterSetProperty(
    env: &mut Environment, converter: AudioConverterRef, property: u32,
    size: u32, data: ConstVoidPtr,
) -> OSStatus {
    let Some(host) = env.framework_state.audio_toolbox.audio_converter.converters.get_mut(&converter)
        else { return paramErr };
    if property != fourcc(b"chmp") {
        log_once!("Unsupported converter property {property:#x}");
        return fourcc(b"prop") as i32;
    }
    let channels = host.destination.channels_per_frame;
    if host.source.channels_per_frame != 1 || !(1..=2).contains(&channels) {
        return K_AUDIO_CONVERTER_ERR_FORMAT_NOT_SUPPORTED;
    }
    if size != channels * 4 { return fourcc(b"!siz") as i32; }
    if data.is_null() { return paramErr; }
    let mut map = [0; 2];
    for i in 0..channels {
        let index = env.mem.read(data.cast::<i32>() + i);
        if !matches!(index, -1 | 0) { return paramErr; }
        map[i as usize] = index;
    }
    host.channel_map = map;
    0
}

fn AudioConverterReset(env: &mut Environment, converter: AudioConverterRef) -> OSStatus {
    let registry = &mut env.framework_state.audio_toolbox.audio_converter;
    let Some(host) = registry.converters.get_mut(&converter)
    else {
        return paramErr;
    };
    registry.revision = registry.revision.wrapping_add(1);
    host.revision = registry.revision;
    host.phase = 0.0;
    host.held = None;
    host.packet = Packet::empty();
    0
}

fn AudioConverterDispose(env: &mut Environment, converter: AudioConverterRef) -> OSStatus {
    if env
        .framework_state
        .audio_toolbox
        .audio_converter
        .converters
        .remove(&converter)
        .is_none()
    {
        return paramErr;
    }
    env.mem.free(converter);
    0
}

fn mono_pcm(src: AudioStreamBasicDescription, dst: AudioStreamBasicDescription) -> bool {
    [src, dst].iter().all(|f| {
        f.format_id == fourcc(b"lpcm")
            && f.channels_per_frame > 0
            && f.frames_per_packet == 1
            && f.bytes_per_packet == f.bytes_per_frame
            && f.sample_rate.is_finite()
            && f.sample_rate > 0.0
    }) && src.channels_per_frame == 1
        && src.bits_per_channel == 16
        && src.bytes_per_frame == 2
        && src.format_flags == 12
        && dst.bytes_per_frame == 4
        && ((dst.channels_per_frame == 1 && dst.bits_per_channel == 32 && dst.format_flags & 3 == 1)
            || (dst.channels_per_frame == 2 && dst.bits_per_channel == 16 && dst.format_flags == 12))
        && src.sample_rate <= dst.sample_rate
}

fn mono_ima(mut src: AudioStreamBasicDescription, dst: AudioStreamBasicDescription) -> bool {
    if src.format_id != fourcc(b"ima4") || src.frames_per_packet != 64
        || src.bytes_per_packet != 34 || src.bytes_per_frame != 0 || src.format_flags != 0 {
        return false;
    }
    // Validate the decoded PCM against the same channel and rate constraints.
    src.format_id = fourcc(b"lpcm");
    src.bits_per_channel = 16;
    src.frames_per_packet = 1;
    src.bytes_per_packet = 2;
    src.bytes_per_frame = 2;
    src.format_flags = 12;
    mono_pcm(src, dst)
}

#[derive(Copy, Clone)]
struct Packet {
    samples: [i16; 64],
    next: usize,
}

impl Packet {
    fn empty() -> Self {
        Self { samples: [0; 64], next: 64 }
    }

    // An output slice can end partway through any decoded packet, even
    // halfway through repeating a sample for a higher destination rate.
    fn render(&mut self, input: &[u8], output: &mut [u8], step: f64, phase: &mut f64) -> usize {
        let mut packets = input.chunks_exact(34);
        let mut written = 0;
        for dest in output.chunks_exact_mut(4) {
            if self.next == 64 {
                let Some(packet) = packets.next() else { break };
                self.samples = crate::audio::decode_ima4(packet.try_into().unwrap());
                self.next = 0;
            }
            dest.copy_from_slice(&(self.samples[self.next] as f32 / 32768.0).to_le_bytes());
            written += 1;
            *phase += step;
            if *phase >= 1.0 {
                *phase -= 1.0;
                self.next += 1;
            }
        }
        written
    }
}

#[test]
fn ima4_carries_partial_packets_and_repeated_samples() {
    let mut p = Packet::empty();
    let mut phase = 0.0;
    let mut out = [0u8; 256 * 4];
    let mut first = [0u8; 34];
    first[0] = 64;
    let mut second = first;
    second[0] = 128;
    assert_eq!(p.render(&first, &mut out[..12], 0.5, &mut phase), 3);
    assert_eq!(p.render(&[], &mut out[12..], 0.5, &mut phase), 125);
    assert_eq!(p.render(&second, &mut out[512..], 0.5, &mut phase), 128);
    assert!(out[..512].chunks_exact(4).all(|v| v == 0.5f32.to_le_bytes()));
    assert!(out[512..].chunks_exact(4).all(|v| v == (-1.0f32).to_le_bytes()));
}

// Retain a partly consumed sample across requests. Never request more source
// frames than fit in the destination, including when a clip loops mid-buffer.
fn expand_pcm(
    input: &[u8],
    output: &mut [u8],
    step: f64,
    phase: &mut f64,
    held: &mut Option<f32>,
) -> usize {
    let mut samples = input.chunks_exact(2);
    let mut written = 0;
    for dest in output.chunks_exact_mut(4) {
        if held.is_none() {
            let Some(pair) = samples.next() else { break };
            *held = Some(i16::from_le_bytes([pair[0], pair[1]]) as f32 / 32768.0);
        }
        dest.copy_from_slice(&held.unwrap().to_le_bytes());
        written += 1;
        *phase += step;
        if *phase >= 1.0 {
            *phase -= 1.0;
            *held = None;
        }
    }
    written
}

// Both accepted destinations have four bytes per frame. The internal
// float is an exact representation of each decoded signed 16-bit value.
fn interleave_mono_i16(data: &mut [u8], map: [i32; 2]) {
    for frame in data.chunks_exact_mut(4) {
        let sample = (f32::from_le_bytes((*frame).try_into().unwrap()) * 32768.0) as i16;
        let [lo, hi] = sample.to_le_bytes();
        for (out, index) in frame.chunks_exact_mut(2).zip(map) {
            out.copy_from_slice(&if index == -1 { [0, 0] } else { [lo, hi] });
        }
    }
}

#[test]
fn phase33_stereo_expansion_across_callback_slices() {
    let src = AudioStreamBasicDescription {
        sample_rate: 22050.0, format_id: fourcc(b"lpcm"), format_flags: 12,
        bytes_per_frame: 2, bytes_per_packet: 2, frames_per_packet: 1,
        bits_per_channel: 16, channels_per_frame: 1, _reserved: 0,
    };
    let dst = AudioStreamBasicDescription { sample_rate: 44100.0, bytes_per_frame: 4,
        bytes_per_packet: 4, channels_per_frame: 2, ..src };
    assert!(mono_pcm(src, dst));
    assert!(!mono_pcm(src, AudioStreamBasicDescription { format_flags: 14, ..dst }));
    let mut phase = 0.0;
    let mut held = None;
    let mut bytes = [0; 24];
    assert_eq!(expand_pcm(&[0, 128, 255, 127], &mut bytes[..12], 0.5, &mut phase, &mut held), 3);
    assert_eq!(expand_pcm(&[5, 0], &mut bytes[12..], 0.5, &mut phase, &mut held), 3);
    interleave_mono_i16(&mut bytes, [0, 0]);
    assert_eq!(bytes.as_slice(), [i16::MIN, i16::MAX, 5].map(|x| x.to_le_bytes().repeat(4)).concat());
    let mut env = Environment::new_fake_for_test_with_thread();
    let source = env.mem.alloc_and_write(src).cast_const();
    let dest = env.mem.alloc_and_write(dst).cast_const();
    let handle = env.mem.alloc_and_write(MutVoidPtr::null());
    assert_eq!(AudioConverterNew(&mut env, source, dest, handle), 0);
    let c = env.mem.read(handle);
    let map = env.mem.alloc(8).cast::<i32>();
    env.mem.write(map, -1);
    env.mem.write(map + 1, 0);
    let prop = fourcc(b"chmp");
    let ptr = map.cast_const().cast();
    assert_eq!(AudioConverterSetProperty(&mut env, c, prop, 8, ptr), 0);
    env.mem.write(map + 1, 1);
    assert_ne!(AudioConverterSetProperty(&mut env, c, prop, 8, ptr), 0);
    assert_ne!(AudioConverterSetProperty(&mut env, c, prop, 4, ptr), 0);
    let prior = env.framework_state.audio_toolbox.audio_converter.converters[&c].revision;
    assert_eq!(AudioConverterReset(&mut env, c), 0);
    let registry = &env.framework_state.audio_toolbox.audio_converter;
    assert!(!registry.is_current(c, prior));
    let current = registry.converters[&c].revision;
    assert!(registry.is_current(c, current));
    let routing = env.framework_state.audio_toolbox.audio_converter.converters[&c].channel_map;
    let mut sample = 0.5f32.to_le_bytes();
    interleave_mono_i16(&mut sample, routing);
    assert_eq!(sample, [0, 0, 0, 64]);
    assert_eq!(AudioConverterDispose(&mut env, c), 0);
    assert!(!env.framework_state.audio_toolbox.audio_converter.is_current(c, current));
    assert_eq!(AudioConverterNew(&mut env, source, dest, handle), 0);
    let next = env.mem.read(handle);
    assert!(!env.framework_state.audio_toolbox.audio_converter.is_current(next, current));
    assert_eq!(AudioConverterDispose(&mut env, next), 0);
}

fn AudioConverterFillComplexBuffer(
    env: &mut Environment,
    converter: AudioConverterRef,
    callback: GuestFunction,
    user: MutVoidPtr,
    count: MutPtr<u32>,
    output: MutPtr<AudioBufferList<1>>,
    _descriptions: MutVoidPtr,
) -> OSStatus {
    let Some(mut state) = env
        .framework_state
        .audio_toolbox
        .audio_converter
        .converters
        .get(&converter)
        .copied()
    else {
        return paramErr;
    };
    if count.is_null() || output.is_null() || callback.to_ptr().is_null() {
        return paramErr;
    }
    let ima = mono_ima(state.source, state.destination);
    if !ima && !mono_pcm(state.source, state.destination) {
        return K_AUDIO_CONVERTER_ERR_FORMAT_NOT_SUPPORTED;
    }
    let mut list = env.mem.read(output);
    let dest = list.buffers[0].data;
    let frames = env.mem.read(count);
    if list.number_buffers != 1
        || dest.is_null()
        || frames > list.buffers[0].data_byte_size / 4
        || frames > 1048576
    {
        return paramErr;
    }
    let step = state.source.sample_rate / state.destination.sample_rate;
    let mut data = vec![0; frames as usize * 4];
    let stride = state.source.bytes_per_packet;
    let mut done = if ima {
        state.packet.render(&[], &mut data, step, &mut state.phase)
    } else {
        expand_pcm(&[], &mut data, step, &mut state.phase, &mut state.held)
    };
    let mut status = 0;
    while done < frames as usize {
        let request =
            1 + (((frames as usize - done - 1) as f64 * step + state.phase).floor() as u32);
        let request = if ima { (request + 63) / 64 } else { request };
        let size = env.mem.alloc_and_write(request);
        let input = env.mem.alloc_and_write(AudioBufferList {
            number_buffers: 1,
            buffers: [AudioBuffer {
                number_channels: 1,
                data_byte_size: request * stride,
                data: Ptr::null(),
            }],
        });
        status = callback.call_from_host(
            env,
            (converter, size, input.cast_void(), MutVoidPtr::null(), user),
        );
        let n = env.mem.read(size);
        let src = env.mem.read(input);
        env.mem.free(input.cast_void());
        env.mem.free(size.cast_void());
        // Guest code can reset or dispose the converter and reuse its
        // address. Check before consuming callback data or writing output.
        let registry = &env.framework_state.audio_toolbox.audio_converter;
        if !registry.is_current(converter, state.revision) {
            return paramErr;
        }
        if status != 0 || n == 0 {
            break;
        }
        if n > request
            || src.number_buffers != 1
            || src.buffers[0].data.is_null()
            || src.buffers[0].data_byte_size < n * stride
        {
            status = paramErr;
            break;
        }
        let input = env.mem.bytes_at(src.buffers[0].data.cast_const().cast(), n * stride);
        done += if ima {
            state.packet.render(input, &mut data[done * 4..], step, &mut state.phase)
        } else {
            expand_pcm(input, &mut data[done * 4..], step, &mut state.phase, &mut state.held)
        };
    }
    if state.destination.channels_per_frame == 2 {
        interleave_mono_i16(&mut data[..done * 4], state.channel_map);
    } else if state.channel_map[0] == -1 {
        data[..done * 4].fill(0);
    }
    let bytes = done as u32 * 4;
    env.mem
        .bytes_at_mut(dest.cast(), bytes)
        .copy_from_slice(&data[..done * 4]);
    list.buffers[0].number_channels = state.destination.channels_per_frame;
    list.buffers[0].data_byte_size = bytes;
    env.mem.write(output, list);
    env.mem.write(count, done as u32);
    if let Some(host) = env
        .framework_state
        .audio_toolbox
        .audio_converter
        .converters
        .get_mut(&converter)
    {
        // Channel mapping may have changed inside the callback.
        host.phase = state.phase;
        host.held = state.held;
        host.packet = state.packet;
    }
    status
}

#[test]
fn mono_pcm_carries_sample_between_slices() {
    let mut phase = 0.0;
    let mut held = None;
    let mut out = [0; 16];
    assert_eq!(
        expand_pcm(&[0, 64], &mut out[..4], 0.5, &mut phase, &mut held),
        1
    );
    assert_eq!(
        expand_pcm(&[0, 128], &mut out[4..], 0.5, &mut phase, &mut held),
        3
    );
    assert_eq!(
        &out[..],
        [0.5f32, 0.5, -1.0, -1.0]
            .map(f32::to_le_bytes)
            .concat()
            .as_slice()
    );
    assert!(held.is_none());
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(AudioConverterFillComplexBuffer(_, _, _, _, _, _)),
    export_c_func!(AudioConverterNew(_, _, _)),
    export_c_func!(AudioConverterReset(_)),
    export_c_func!(AudioConverterSetProperty(_, _, _, _)),
    export_c_func!(AudioConverterDispose(_)),
];
