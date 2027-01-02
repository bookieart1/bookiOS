/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `AudioServices.h` (Audio Services)

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::audio::openal as al;
use crate::audio::openal::al_types::*;
use crate::audio::openal::{OpenAL, OpenALManager};

use super::audio_queue::decode_buffer;
use crate::abi::{CallFromHost, GuestFunction};
use crate::frameworks::core_foundation::cf_run_loop::CFRunLoopGetMain;
use crate::frameworks::foundation::ns_run_loop::{NSDefaultRunLoopMode, NSRunLoopCommonModes};
use crate::frameworks::uikit::ui_application::UITrackingRunLoopMode;
use crate::objc::{id, nil};
use crate::dyld::{export_c_func, FunctionExports};
use crate::frameworks::carbon_core::OSStatus;
use crate::frameworks::core_audio_types::{fourcc, AudioStreamBasicDescription};
use crate::frameworks::core_foundation::cf_url::CFURLRef;
use crate::frameworks::foundation::ns_url::to_rust_path;
use crate::mem::{GuestUSize, MutPtr, MutVoidPtr};
use crate::{audio, Environment};

/// Usually a FourCC.
type AudioServicesPropertyID = u32;
type SystemSoundID = u32;

const kAudioServicesUnsupportedPropertyError: OSStatus = fourcc(b"pty?") as _;
const kSystemSoundID_Vibrate: SystemSoundID = 0x00000FFF;
const kAudioServicesSystemSoundUnspecifiedError: OSStatus = -1500;

const INITIAL_SYSTEM_SOUND_ID: SystemSoundID = 0x1001;

struct SystemSoundData {
    al_source: ALuint,
    al_buffer: ALuint,
}

struct Completion {
    run_loop: id,
    mode: String,
    callback: GuestFunction,
    context: MutVoidPtr,
    pending: bool,
    vibration_end: Option<Instant>,
}

impl Completion {
    fn active(&self, run_loop: id, tracking: bool, private: Option<&String>) -> bool {
        self.pending && self.run_loop == run_loop && match private {
            Some(name) => name == &self.mode,
            None => self.mode == NSRunLoopCommonModes
                || self.mode == if tracking { UITrackingRunLoopMode } else { NSDefaultRunLoopMode },
        }
    }
}

pub struct State {
    completions: HashMap<SystemSoundID, Completion>,
    sounds: HashMap<SystemSoundID, SystemSoundData>,
    data_top: SystemSoundID,
}

impl Default for State {
    fn default() -> Self {
        Self {
            completions: Default::default(),
            sounds: Default::default(),
            data_top: INITIAL_SYSTEM_SOUND_ID,
        }
    }
}

impl State {
    fn get_with_context<'s, 'm: 's>(
        framework_state: &'s mut crate::frameworks::State,
        manager: &'m mut OpenALManager,
    ) -> (&'s mut Self, OpenAL<'s>) {
        let toolbox = &mut framework_state.audio_toolbox;
        (
            &mut toolbox.audio_services,
            toolbox.al_context.make_al_context_current(manager),
        )
    }
}

fn AudioServicesCreateSystemSoundID(
    env: &mut Environment,
    file: CFURLRef,
    out_system_sound_id: MutPtr<SystemSoundID>,
) -> OSStatus {
    let path = to_rust_path(env, file);
    let Ok(mut audio_file) = audio::AudioFile::open_for_reading(&path, &env.fs) else {
        log!(
            "Warning: Failed to open audio file {:?} for AudioServicesCreateSystemSoundID()",
            path
        );
        return kAudioServicesSystemSoundUnspecifiedError;
    };

    let mut data = vec![0; audio_file.byte_count().try_into().unwrap()];
    let format =
        AudioStreamBasicDescription::from_audio_description(audio_file.audio_description());
    let size = audio_file.read_bytes(0, data.as_mut_slice()).unwrap();
    let tmp = env.mem.alloc(size as GuestUSize);
    env.mem
        .bytes_at_mut(tmp.cast(), size as GuestUSize)
        .copy_from_slice(data.as_slice());
    let (al_format, al_frequency, data) =
        decode_buffer(&env.mem, &format, tmp.cast(), size as GuestUSize);
    env.mem.free(tmp.cast());

    let (state, context) =
        State::get_with_context(&mut env.framework_state, &mut env.openal_manager);

    // TODO: This should only support linear pcm and ima4, but also supports
    // mp3 here since AudioFile supports it. We also aren't checking for length.
    let mut al_source = 0;
    unsafe {
        context.GenSources(1, &mut al_source);
        assert!(context.GetError() == 0);
    }

    let mut al_buffer = 0;
    unsafe {
        context.GenBuffers(1, &mut al_buffer);
        context.BufferData(
            al_buffer,
            al_format,
            data.as_ptr() as *const ALvoid,
            data.len().try_into().unwrap(),
            al_frequency,
        );
        context.Sourcei(al_source, al::AL_BUFFER, al_buffer.try_into().unwrap());
        assert!(context.GetError() == 0);
    }
    let sys_data = SystemSoundData {
        al_source,
        al_buffer,
    };
    state.sounds.insert(state.data_top, sys_data);
    env.mem.write(out_system_sound_id, state.data_top);
    state.data_top = state.data_top.checked_add(1).unwrap();
    0
}

fn AudioServicesGetProperty(
    _env: &mut Environment,
    in_property_id: AudioServicesPropertyID,
    _in_specifier_size: u32,
    _in_specifier: crate::mem::ConstVoidPtr,
    _io_property_data_size: MutPtr<u32>,
    _out_property_data: MutVoidPtr,
) -> OSStatus {
    // Crash Bandicoot Nitro Kart 3D tries to use this property ID, which does
    // not seem to be documented anywhere? Assuming this is a bug.
    if in_property_id == 0xfff {
        kAudioServicesUnsupportedPropertyError
    } else {
        unimplemented!();
    }
}

fn AudioServicesAddSystemSoundCompletion(
    env: &mut Environment,
    sound: SystemSoundID,
    run_loop: id,
    mode: id,
    callback: GuestFunction,
    context: MutVoidPtr,
) -> OSStatus {
    if callback.addr_with_thumb_bit() == 0
        || (sound != kSystemSoundID_Vibrate
            && !env.framework_state.audio_toolbox.audio_services.sounds.contains_key(&sound))
    {
        return kAudioServicesSystemSoundUnspecifiedError;
    }
    #[cfg(windows)]
    if env.options.display_trace && sound == kSystemSoundID_Vibrate {
        log_once!("reach33 vibration completion registered");
    }
    let run_loop = if run_loop == nil { CFRunLoopGetMain(env) } else { run_loop };
    let mode = if mode == nil {
        NSDefaultRunLoopMode.to_owned()
    } else {
        crate::frameworks::foundation::ns_string::to_rust_string(env, mode).into_owned()
    };
    env.framework_state.audio_toolbox.audio_services.completions.insert(sound, Completion {
        run_loop, mode, callback, context, pending: false, vibration_end: None,
    });
    0
}

fn AudioServicesRemoveSystemSoundCompletion(env: &mut Environment, sound: SystemSoundID) {
    env.framework_state.audio_toolbox.audio_services.completions.remove(&sound);
}

pub(crate) fn has_pending(env: &Environment, run_loop: id, tracking: bool, name: Option<&String>) -> bool {
    env.framework_state.audio_toolbox.audio_services.completions.values()
        .any(|c| c.active(run_loop, tracking, name))
}

pub(crate) fn deliver(env: &mut Environment, run_loop: id, tracking: bool, name: Option<&String>) -> bool {
    if !has_pending(env, run_loop, tracking, name) {
        return false;
    }
    // Never hold the OpenAL guard across guest execution. A completion may
    // remove itself, dispose another sound, replay, or run a nested loop.
    let state = &mut env.framework_state.audio_toolbox.audio_services;
    let pulse = state.completions.get_mut(&kSystemSoundID_Vibrate).filter(|c| {
        c.active(run_loop, tracking, name)
            && c.vibration_end.is_some_and(|end| Instant::now() >= end)
    });
    let ready = if let Some(c) = pulse {
        c.pending = false;
        c.vibration_end = None;
        #[cfg(windows)]
        if env.options.display_trace {
            log_once!("reach33 vibration completion delivered");
        }
        Some((kSystemSoundID_Vibrate, c.callback, c.context))
    } else if state.completions.iter().any(|(&sound, c)| {
        sound != kSystemSoundID_Vibrate && c.active(run_loop, tracking, name)
    }) {
        let (state, context) = State::get_with_context(&mut env.framework_state, &mut env.openal_manager);
        state.completions.iter_mut().find_map(|(&sound, c)| {
            if !c.active(run_loop, tracking, name) {
                return None;
            }
            let source = state.sounds.get(&sound)?.al_source;
            let mut status = 0;
            unsafe {
                context.GetSourcei(source, al::AL_SOURCE_STATE, &mut status);
                if context.GetError() != 0 || status != al::AL_STOPPED {
                    return None;
                }
            }
            c.pending = false;
            Some((sound, c.callback, c.context))
        })
    } else {
        None
    };
    if let Some((sound, callback, context)) = ready {
        <GuestFunction as CallFromHost<(), (SystemSoundID, MutVoidPtr)>>::call_from_host(
            &callback, env, (sound, context),
        );
        true
    } else {
        false
    }
}

fn AudioServicesPlaySystemSound(env: &mut Environment, sys_sound_id: SystemSoundID) {
    #[cfg(any(windows, target_os = "ios"))]
    {
        use crate::audio::openal::meter::{record, Stage};
        record(Stage::System);
    }
    // Zero is the unset slot before resource initialization. A void
    // playback request cannot produce audio for an unassigned identifier.
    // Do not initialize an OpenAL context or report a successful creation.
    if sys_sound_id == 0 {
        log_once!("AudioServicesPlaySystemSound: unassigned sound 0");
        return;
    }
    if sys_sound_id == kSystemSoundID_Vibrate {
        // Model a short pulse on hosts without a vibration backend. This
        // interval is approximate. Replaying restarts the pending pulse.
        let state = &mut env.framework_state.audio_toolbox.audio_services;
        if let Some(c) = state.completions.get_mut(&sys_sound_id) {
            c.pending = true;
            c.vibration_end = Some(Instant::now() + Duration::from_millis(400));
        }
    } else {
        let (state, context) =
            State::get_with_context(&mut env.framework_state, &mut env.openal_manager);

        if let Some(SystemSoundData {
            al_source,
            al_buffer: _,
        }) = state.sounds.get(&sys_sound_id)
        {
            unsafe {
                let al_source = *al_source;
                context.SourcePlay(al_source);
                assert!(context.GetError() == 0);
            }
            // Very short buffers can already be stopped when SourcePlay returns.
            if let Some(completion) = state.completions.get_mut(&sys_sound_id) {
                completion.pending = true;
            }
        } else {
            panic!(
                "Incorrect/unsupported system sound {:x} played!",
                sys_sound_id
            );
        }
    }
    // TODO: implement other system sounds
}

fn AudioServicesDisposeSystemSoundID(
    env: &mut Environment,
    sys_sound_id: SystemSoundID,
) -> OSStatus {
    AudioServicesRemoveSystemSoundCompletion(env, sys_sound_id);
    let (state, context) =
        State::get_with_context(&mut env.framework_state, &mut env.openal_manager);

    if let Some(SystemSoundData {
        al_source,
        al_buffer,
    }) = state.sounds.remove(&sys_sound_id)
    {
        unsafe {
            context.SourceStop(al_source);
            context.DeleteSources(1, &al_source as *const ALuint);
            context.DeleteBuffers(1, &al_buffer as *const ALuint);
            assert!(context.GetError() == 0);
        }
        0
    } else {
        // This is also true of kSystemSoundID_Vibrate.
        log!("Tried to dispose of invalid system sound {}!", sys_sound_id);
        kAudioServicesSystemSoundUnspecifiedError
    }
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(AudioServicesAddSystemSoundCompletion(_, _, _, _, _)),
    export_c_func!(AudioServicesRemoveSystemSoundCompletion(_)),
    export_c_func!(AudioServicesCreateSystemSoundID(_, _)),
    export_c_func!(AudioServicesGetProperty(_, _, _, _, _)),
    export_c_func!(AudioServicesPlaySystemSound(_)),
    export_c_func!(AudioServicesDisposeSystemSoundID(_)),
];


#[test]
fn phase28_unassigned_sound_does_not_allocate_or_consume_an_id() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    for _ in 0..3 { AudioServicesPlaySystemSound(env, 0); }
    let sounds = &env.framework_state.audio_toolbox.audio_services;
    assert!(sounds.sounds.is_empty());
    assert_eq!(sounds.data_top, INITIAL_SYSTEM_SOUND_ID);
}
