/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! AVAudioPlayer
//!
//! Implemented using Audio Queue Services based on [the PlayingAudio example](https://developer.apple.com/library/archive/documentation/MusicAudio/Conceptual/AudioQueueProgrammingGuide/AQPlayback/PlayingAudio.html)

use crate::dyld::HostFunction;
use crate::frameworks::audio_toolbox::audio_file::{
    self, guest_audio_file_read_from_vec, kAudioFilePropertyDataFormat,
    kAudioFilePropertyPacketSizeUpperBound, kAudioFileReadPermission, AudioFileClose,
    AudioFileGetProperty, AudioFileID, open_for_playback, AudioFileReadPackets,
};
use crate::frameworks::audio_toolbox::audio_queue::{
    kAudioQueueParam_Volume, AudioQueueAllocateBuffer, AudioQueueBufferRef, AudioQueueDispose,
    AudioQueueEnqueueBuffer, AudioQueueGetParameter, AudioQueueNewOutput, AudioQueueOutputCallback,
    AudioQueuePause, AudioQueueRef, AudioQueueSetParameter, AudioQueueStart, AudioQueueStop,
};
use crate::frameworks::carbon_core::eofErr;
use crate::frameworks::core_audio_types::AudioStreamBasicDescription;
use crate::frameworks::core_foundation::cf_run_loop::kCFRunLoopCommonModes;
use crate::frameworks::foundation::ns_error::NSOSStatusErrorDomain;
use crate::frameworks::foundation::{ns_string, NSInteger, NSTimeInterval, NSUInteger};
use crate::mem::{guest_size_of, ConstVoidPtr, GuestUSize, MutPtr, MutVoidPtr, Ptr};
use crate::objc::{
    autorelease, id, msg, msg_class, nil, objc_classes, release, retain, todo_objc_setter, Class,
    ClassExports, HostObject, NSZonePtr,
};
use crate::Environment;

const kNumberBuffers: usize = 3;

struct AVAudioPlayerHostObject {
    delegate: id,
    source_data: id,
    audio_file_url: id,
    output_callback: AudioQueueOutputCallback,
    audio_file_id: Option<AudioFileID>,
    audio_desc: Option<AudioStreamBasicDescription>,
    audio_queue: Option<AudioQueueRef>,
    audio_queue_buffers: Option<MutPtr<AudioQueueBufferRef>>,
    num_packets_to_read: u32,
    current_packet: i64,
    // The time set by calling setCurrentTime is stored here in case it's set
    // before prepareToPlay is called; so it can be applied when it's called
    set_current_time: NSTimeInterval,
    volume: f32,
    is_playing: bool,
    drained: bool,
    num_of_loops: NSInteger,
    // Prefetch may cross EOF before playback even starts. Keep the
    // configured count independent of the remaining passes in the queue.
    loops_remaining: NSInteger,
}
impl HostObject for AVAudioPlayerHostObject {}

// The first few playback events distinguish separate cues from an explicit
// rewind of the same player. Never log file paths or samples.
fn trace_player(env: &mut Environment, player: id, action: &str, seconds: f64) {
    if !env.options.display_trace || env.framework_state.avfoundation.player_events >= 24 { return; }
    env.framework_state.avfoundation.player_events += 1;
    let state = env.objc.borrow::<AVAudioPlayerHostObject>(player);
    log!("player-event t={:.1} player={player:?} action={action} requested={seconds:.4} playing={} prepared={} drained={}",
        crate::performance_process_elapsed_ms(), state.is_playing,
        state.audio_queue_buffers.is_some(), state.drained);
}

fn player_drained(env: &mut Environment, data: MutVoidPtr, queue: AudioQueueRef) {
    let player: id = data.cast();
    let host = env.objc.borrow::<AVAudioPlayerHostObject>(player);
    if host.audio_queue != Some(queue) || host.is_playing {
        return;
    }
    let delegate = host.delegate;
    // Only the actual end of output makes the queue stale. A pause or
    // reaching EOF during prefetch must not rewind buffered audio.
    let host = env.objc.borrow_mut::<AVAudioPlayerHostObject>(player);
    host.drained = true;
    host.set_current_time = 0.0;
    if delegate != nil && env.objc.get_host_object(delegate).is_some() && env.objc.object_has_method_named(
        &env.mem, delegate, "audioPlayerDidFinishPlaying:successfully:",
    ) {
        retain(env, player);
        () = msg![env; delegate audioPlayerDidFinishPlaying:player successfully:true];
        release(env, player);
    }
}

fn log_pang_lifetime(env: &mut Environment, this: id, event: &str) {
    if env.bundle.bundle_identifier_optional() != Some("com.playerx.pang") {
        return;
    }
    let sequence = {
        let state = &mut env.framework_state.avfoundation;
        if state.pang_lifetime_diagnostic_events >= 96 {
            return;
        }
        state.pang_lifetime_diagnostic_events += 1;
        state.pang_lifetime_diagnostic_events
    };
    let (url, file, queue, buffers, playing) = {
        let object = env.objc.borrow::<AVAudioPlayerHostObject>(this);
        (
            object.audio_file_url,
            object.audio_file_id,
            object.audio_queue,
            object.audio_queue_buffers,
            object.is_playing,
        )
    };
    let refcount = env.objc.refcount_for_diagnostics(this);
    let regs = env.cpu.regs();
    log!(
        "Pang bounded AVAudioPlayer lifetime diagnostic: sequence={sequence} event={event} object={this:?} refcount={refcount:?} url={url:?} file={file:?} queue={queue:?} buffers={buffers:?} playing={playing} thread={} pc={:#010x} lr={:#010x}",
        env.current_thread,
        regs[crate::cpu::Cpu::PC],
        regs[crate::cpu::Cpu::LR]
    );
}

// AVAudioPlayer.stop releases resources but keeps the audible cursor.
// Natural completion can precede the drain callback by one run-loop turn.
fn playback_position(env: &mut Environment, this: id, stopping: bool) -> NSTimeInterval {
    let host_object = env.objc.borrow::<AVAudioPlayerHostObject>(this);
    // current_packet is the read-ahead cursor, often several buffers ahead.
    let start = host_object.set_current_time;
    let loops = host_object.num_of_loops;
    let (Some(desc), Some(queue), Some(file)) =
        (host_object.audio_desc, host_object.audio_queue, host_object.audio_file_id)
        else { return start; };
    if host_object.drained || desc.sample_rate <= 0.0 { return start; }
    let frames = super::super::audio_toolbox::audio_queue::played_frames(env, queue).unwrap_or(0);
    let length = audio_file::State::get(&mut env.framework_state).audio_files
        .get(&file).unwrap().audio_file.estimated_duration() * desc.sample_rate;
    let position = start * desc.sample_rate + frames as f64;
    if length > 0.0 && loops != 0 && (loops < 0 || position < length * (loops as f64 + 1.0)) {
        (position % length) / desc.sample_rate
    } else if length > 0.0 {
        if stopping && position >= length * (loops.max(0) as f64 + 1.0) {
            return 0.0;
        }
        position.min(length) / desc.sample_rate
    } else {
        position / desc.sample_rate
    }
}

pub const CLASSES: ClassExports = objc_classes! {

(env, this, _cmd);

@implementation AVAudioPlayer: NSObject

+ (id)allocWithZone:(NSZonePtr)_zone {
    let symb = "__touchHLE_AVAudioPlayerOutputBufferHelper";
    let hf: HostFunction = &(_touchHLE_AVAudioPlayerOutputBufferHelper as fn(&mut Environment, _, _, _) -> _);
    let callback = env
        .dyld
        .create_guest_function(&mut env.mem, symb, hf);

    let host_object = Box::new(AVAudioPlayerHostObject {
        delegate: nil,
        source_data: nil,
        audio_file_url: nil,
        output_callback: callback,
        audio_file_id: None,
        audio_desc: None,
        audio_queue: None,
        audio_queue_buffers: None,
        num_packets_to_read: 0,
        current_packet: 0,
        set_current_time: 0.0,
        volume: 1.0,
        is_playing: false,
        drained: false,
        loops_remaining: 0,
        num_of_loops: 0
    });
    let object = env.objc.alloc_object(this, host_object, &mut env.mem);
    log_pang_lifetime(env, object, "alloc");
    object
}

- (id)initWithContentsOfURL:(id)url // NSURL*
                      error:(MutPtr<id>)out_error { // NSError**
    let path: id = msg![env; url path];
    let path_str = ns_string::to_rust_string(env, path);
    log_dbg!("[(AVAudioPlayer*){:?} initWithContentsOfURL:{:?} {} outError:{:?}]", this, url, path_str, out_error);

    retain(env, url);
    env.objc.borrow_mut::<AVAudioPlayerHostObject>(this).audio_file_url = url;

    // Check for errors. Return nil and write them to error if there are
    let tmp_afi_ptr: MutPtr<AudioFileID> = env.mem.alloc(guest_size_of::<AudioFileID>()).cast();
    let status = open_for_playback(env, url, kAudioFileReadPermission, 0, tmp_afi_ptr) as NSInteger;
    if status == 0 {
        let audio_file_id = env.mem.read(tmp_afi_ptr);
        env.objc.borrow_mut::<AVAudioPlayerHostObject>(this).audio_file_id = Some(audio_file_id);
    }
    env.mem.free(tmp_afi_ptr.cast());
    if status != 0 {
        if !out_error.is_null() {
            let domain = ns_string::get_static_str(env, NSOSStatusErrorDomain);
            let error = msg_class![env; NSError alloc];
            let error = msg![env; error initWithDomain:domain code:status userInfo:nil];
            autorelease(env, error);
            env.mem.write(out_error, error);
        }
        log_pang_lifetime(env, this, "init-url-error");
        release(env, this);
        return nil;
    }

    // Some legacy callers inspect the error slot even on success. Replace
    // residual stack bits with nil, without reading or releasing their value.
    if !out_error.is_null() {
        env.mem.write(out_error, nil);
    }
    log_pang_lifetime(env, this, "init-url-success");
    this
}

- (id)initWithData:(id)data // NSData*
             error:(MutPtr<id>)out_error { // NSError**
    let bytes: ConstVoidPtr = msg![env; data bytes];
    let length: NSUInteger = msg![env; data length];
    let data_vec = env
        .mem
        .bytes_at(bytes.cast(), length)
        .to_vec();

    assert_eq!(env.objc.borrow::<AVAudioPlayerHostObject>(this).audio_file_url, nil);

    match guest_audio_file_read_from_vec(env, data_vec) {
        Ok(audio_file_id) => {
            assert!(env.objc.borrow::<AVAudioPlayerHostObject>(this).audio_file_id.is_none());
            env.objc.borrow_mut::<AVAudioPlayerHostObject>(this).audio_file_id = Some(audio_file_id);
            if !out_error.is_null() {
                env.mem.write(out_error, nil);
            }
            let source: id = msg![env; data copy];
            env.objc.borrow_mut::<AVAudioPlayerHostObject>(this).source_data = source;
            log_pang_lifetime(env, this, "init-data-success");
            this
        }
        Err(_) => {
            let domain = ns_string::get_static_str(env, NSOSStatusErrorDomain);
            let error = msg_class![env; NSError alloc];
            let code = -1; // TODO: set a proper code
            let error = msg![env; error initWithDomain:domain code:code userInfo:nil];
            autorelease(env, error);
            if !out_error.is_null() {
                env.mem.write(out_error, error);
            }

            log_pang_lifetime(env, this, "init-data-error");
            release(env, this);
            nil
        }
    }
}

- (())setDelegate:(id)delegate {
    env.objc.borrow_mut::<AVAudioPlayerHostObject>(this).delegate = delegate;
}
- (id)delegate {
    env.objc.borrow::<AVAudioPlayerHostObject>(this).delegate
}
- (id)data {
    env.objc.borrow::<AVAudioPlayerHostObject>(this).source_data
}

- (id)url {
    // Retained by URL initialization and preserved by stop. Data-backed
    // players have no URL; reading the property does not transfer ownership.
    env.objc.borrow::<AVAudioPlayerHostObject>(this).audio_file_url
}
- (())setMeteringEnabled:(bool)enabled {
    todo_objc_setter!(this, enabled);
}

- (f32)volume {
    let aq_ref = env.objc.borrow_mut::<AVAudioPlayerHostObject>(this).audio_queue;
    if aq_ref.is_none() {
        // TODO: is it correct? can we always return it instead of querying?
        return env.objc.borrow_mut::<AVAudioPlayerHostObject>(this).volume;
    }

    let tmp: MutPtr<f32> = env.mem.alloc(guest_size_of::<f32>()).cast();
    let status = AudioQueueGetParameter(env, aq_ref.unwrap(), kAudioQueueParam_Volume, tmp);
    assert_eq!(status, 0);
    let res = env.mem.read(tmp);
    env.mem.free(tmp.cast());
    res
}
- (())setVolume:(f32)volume {
    let host_object = env.objc.borrow_mut::<AVAudioPlayerHostObject>(this);
    host_object.volume = volume;
    if let Some(aq_ref) = host_object.audio_queue {
        let status = AudioQueueSetParameter(env, aq_ref, kAudioQueueParam_Volume, volume);
        assert_eq!(status, 0);
    }
}

- (bool)prepareToPlay {
    log_pang_lifetime(env, this, "prepare-enter");
    if env.objc.borrow::<AVAudioPlayerHostObject>(this).drained {
        let seek = env.objc.borrow::<AVAudioPlayerHostObject>(this).set_current_time;
        () = msg![env; this stop];
        env.objc.borrow_mut::<AVAudioPlayerHostObject>(this).set_current_time = seek;
    }
    let audio_queue = env.objc.borrow_mut::<AVAudioPlayerHostObject>(this).audio_queue;
    if audio_queue.is_some() {
        return true;
    }

    let Some(audio_file_id) = env.objc.borrow::<AVAudioPlayerHostObject>(this).audio_file_id else {
        return false;
    };
    let callback = env.objc.borrow::<AVAudioPlayerHostObject>(this).output_callback;

    let size = guest_size_of::<AudioStreamBasicDescription>();
    let tmp_size_ptr: MutPtr<GuestUSize> = env.mem.alloc(guest_size_of::<GuestUSize>()).cast();
    env.mem.write(tmp_size_ptr, size);
    let tmp_data_ptr: MutPtr<AudioStreamBasicDescription> = env.mem.alloc(size).cast();
    let status = AudioFileGetProperty(
        env, audio_file_id, kAudioFilePropertyDataFormat, tmp_size_ptr, tmp_data_ptr.cast()
    );
    assert_eq!(status, 0);
    assert_eq!(size, env.mem.read(tmp_size_ptr));
    let audio_desc = env.mem.read(tmp_data_ptr);
    log_dbg!("audio_desc {:?}", audio_desc);
    env.objc.borrow_mut::<AVAudioPlayerHostObject>(this).audio_desc = Some(audio_desc);

    let aq_ref_ptr: MutPtr<AudioQueueRef> = env.mem.alloc(guest_size_of::<AudioQueueRef>()).cast();
    let common_modes = ns_string::get_static_str(env, kCFRunLoopCommonModes);
    let status = AudioQueueNewOutput(
        env, tmp_data_ptr.cast_const(), callback, this.cast(),
        Ptr::null(), common_modes, 0, aq_ref_ptr
    );
    assert_eq!(status, 0);
    let aq_ref = env.mem.read(aq_ref_ptr);
    env.objc.borrow_mut::<AVAudioPlayerHostObject>(this).audio_queue = Some(aq_ref);

    // Reapply the previously set current time and volume in case
    // setVolume/setCurrentTime were called before prepareToPlay
    let volume = env.objc.borrow::<AVAudioPlayerHostObject>(this).volume;
    () = msg![env; this setVolume:volume];
    let set_current_time = env.objc.borrow::<AVAudioPlayerHostObject>(this).set_current_time;
    () = msg![env; this setCurrentTime:set_current_time];

    let size = guest_size_of::<u32>();
    env.mem.write(tmp_size_ptr, size);
    let prop_size_ptr: MutPtr<u32> = env.mem.alloc(size).cast();
    let status = AudioFileGetProperty(
        env, audio_file_id, kAudioFilePropertyPacketSizeUpperBound, tmp_size_ptr, prop_size_ptr.cast()
    );
    assert_eq!(status, 0);
    assert_eq!(size, env.mem.read(tmp_size_ptr));
    let prop_size = env.mem.read(prop_size_ptr);
    env.mem.free(prop_size_ptr.cast());

    let (buffer_byte_size, num_packets_to_read) = derive_buffer_size(audio_desc, prop_size, 0.5);
    env.objc.borrow_mut::<AVAudioPlayerHostObject>(this).num_packets_to_read = num_packets_to_read;

    let buffers: MutPtr<AudioQueueBufferRef> = env.mem.alloc(kNumberBuffers as GuestUSize * guest_size_of::<AudioQueueBufferRef>()).cast();
    env.objc.borrow_mut::<AVAudioPlayerHostObject>(this).audio_queue_buffers = Some(buffers);

    env.objc.borrow_mut::<AVAudioPlayerHostObject>(this).is_playing = true;
    for i in 0..kNumberBuffers {
        let status = AudioQueueAllocateBuffer(env, aq_ref, buffer_byte_size, buffers + i as u32);
        assert_eq!(status, 0);

        _touchHLE_AVAudioPlayerOutputBufferHelper(env, this.cast(), aq_ref, env.mem.read(buffers + i as u32));
    }
    env.objc.borrow_mut::<AVAudioPlayerHostObject>(this).is_playing = false;

    env.mem.free(tmp_size_ptr.cast());
    env.mem.free(aq_ref_ptr.cast());
    env.mem.free(tmp_data_ptr.cast());
    log_pang_lifetime(env, this, "prepare-complete");
    true
}

- (bool)isPlaying {
    log_pang_lifetime(env, this, "is-playing");
    env.objc.borrow::<AVAudioPlayerHostObject>(this).is_playing
}

- (bool)play {
    trace_player(env, this, "play", 0.0);
    #[cfg(any(windows, target_os = "ios"))]
    {
        use crate::audio::openal::meter::{record, Stage};
        record(Stage::Player);
    }
    let ready: bool = msg![env; this prepareToPlay];
    if !ready {
        return false;
    }
    let Some(aq_ref) = env.objc.borrow::<AVAudioPlayerHostObject>(this).audio_queue else {
        return false;
    };

    env.objc.borrow_mut::<AVAudioPlayerHostObject>(this).is_playing = true;

    let status = AudioQueueStart(env, aq_ref, Ptr::null());
    assert_eq!(status, 0);

    log_pang_lifetime(env, this, "play");
    true
}

- (())pause {
    trace_player(env, this, "pause", 0.0);
    env.objc.borrow_mut::<AVAudioPlayerHostObject>(this).is_playing = false;
    if let Some(aq_ref) = env.objc.borrow::<AVAudioPlayerHostObject>(this).audio_queue {
        AudioQueuePause(env, aq_ref);
    }
    log_pang_lifetime(env, this, "pause");
}

- (())stop {
    log_pang_lifetime(env, this, "stop-enter");
    let &mut AVAudioPlayerHostObject {
        audio_queue,
        audio_queue_buffers,
        ..
    } = env.objc.borrow_mut::<AVAudioPlayerHostObject>(this);
    if audio_queue.is_none() {
        // already being stopped
        log_pang_lifetime(env, this, "stop-no-queue");
        return;
    }
    let resume_time = playback_position(env, this, true);
    AudioQueueDispose(env, audio_queue.unwrap(), true);
    env.mem.free(audio_queue_buffers.unwrap().cast());

    let &AVAudioPlayerHostObject { source_data, audio_file_url, output_callback, num_of_loops, volume, audio_file_id, delegate, .. } = env.objc.borrow(this);
    *env.objc.borrow_mut::<AVAudioPlayerHostObject>(this) = AVAudioPlayerHostObject {
        delegate,
        source_data,
        audio_file_url,
        output_callback,
        num_of_loops,
        loops_remaining: num_of_loops,
        audio_file_id,
        audio_desc: None,
        audio_queue: None,
        audio_queue_buffers: None,
        num_packets_to_read: 0,
        current_packet: 0,
        set_current_time: resume_time,
        volume,
        is_playing: false,
        drained: false,
    };
    log_pang_lifetime(env, this, "stop-complete");
}

// Channel count belongs to the source, even before a queue is prepared
// and after stop discards the output format.
- (NSUInteger)numberOfChannels {
    let Some(file) = env.objc.borrow::<AVAudioPlayerHostObject>(this).audio_file_id else {
        return 0;
    };
    audio_file::State::get(&mut env.framework_state)
        .audio_files.get(&file)
        .map_or(0, |entry| entry.audio_file.audio_description().channels_per_frame)
}

- (NSInteger)numberOfLoops {
    env.objc.borrow::<AVAudioPlayerHostObject>(this).num_of_loops
}

- (())setNumberOfLoops:(NSInteger)numberOfLoops {
    log_dbg!("[(AVAudioPlayer *) {:?} setNumberOfLoops:{:?}]", this, numberOfLoops);
    let host = env.objc.borrow_mut::<AVAudioPlayerHostObject>(this);
    host.num_of_loops = numberOfLoops;
    host.loops_remaining = numberOfLoops;
}

- (())dealloc {
    log_pang_lifetime(env, this, "dealloc-enter");
    () = msg![env; this stop];
    let &AVAudioPlayerHostObject {source_data, audio_file_url, audio_file_id, ..} = env.objc.borrow(this);
    release(env, source_data);
    release(env, audio_file_url);
    if let Some(audio_file_id) = audio_file_id {
        AudioFileClose(env, audio_file_id);
    }
    log_pang_lifetime(env, this, "dealloc-before-object-release");
    env.objc.dealloc_object(this, &mut env.mem)
}

- (NSTimeInterval)currentTime {
    playback_position(env, this, false)
}
- (())setCurrentTime:(NSTimeInterval)currentTime {
    let currentTime = if currentTime.is_finite() && currentTime >= 0.0 { currentTime } else { 0.0 };
    if env.objc.borrow::<AVAudioPlayerHostObject>(this).audio_queue_buffers.is_some() {
        trace_player(env, this, "seek", currentTime);
    }
    let old = env.objc.borrow::<AVAudioPlayerHostObject>(this);
    if old.audio_queue_buffers.is_some() && !old.drained {
        // Changing just the packet index leaves the old prefetch audible
        // until it runs out and can then replay the beginning a second time.
        let playing = old.is_playing;
        let untouched = !playing && old.set_current_time == currentTime;
        let queue = old.audio_queue;
        // A game may prepare, pause and seek to the same starting point.
        // Keep BOTH the prefetched samples and their advanced read cursor.
        // A paused queue that previously started must still be rewound.
        if untouched && queue.is_some_and(|q|
            super::super::audio_toolbox::audio_queue::played_frames(env, q).is_none()
        ) {
            return;
        }
        () = msg![env; this stop];
        env.objc.borrow_mut::<AVAudioPlayerHostObject>(this).set_current_time = currentTime;
        if playing {
            let _: bool = msg![env; this play];
        }
        return;
    }
    let host_object = env.objc.borrow_mut::<AVAudioPlayerHostObject>(this);
    host_object.set_current_time = currentTime;
    if let (Some(audio_desc), Some(audio_file_id)) = (host_object.audio_desc, host_object.audio_file_id) {
        let duration = audio_file::State::get(&mut env.framework_state).audio_files.get(&audio_file_id).unwrap().audio_file.estimated_duration();
        let new_current_frame = audio_desc.sample_rate * currentTime;
        if currentTime > duration || audio_desc.frames_per_packet == 0 {
            host_object.current_packet = 0;
            host_object.set_current_time = 0.0;
        } else {
            host_object.current_packet = (new_current_frame / (audio_desc.frames_per_packet as f64)) as i64;
            host_object.set_current_time = host_object.current_packet as f64
                * audio_desc.frames_per_packet as f64 / audio_desc.sample_rate;
        }
    }
    log_dbg!("[(AVAudioPlayer *) {:?} setCurrentTime: {}]", this, currentTime);
}

- (NSTimeInterval)duration {
    let host_object = env.objc.borrow::<AVAudioPlayerHostObject>(this);
    let audio_file_id = host_object.audio_file_id.unwrap();
    let audio_file = &audio_file::State::get(&mut env.framework_state)
        .audio_files
        .get(&audio_file_id)
        .unwrap()
        .audio_file;
    audio_file.estimated_duration()
}

@end

};

// Listing 3-7 from `Deriving a playback audio queue buffer size`
// from the Apple's guide
fn derive_buffer_size(
    audio_desc: AudioStreamBasicDescription,
    max_packet_size: u32,
    seconds: f64,
) -> (u32, u32) {
    let mut out_buffer_size;

    const max_buffer_size: u32 = 0x50000;
    const min_buffer_size: u32 = 0x4000;

    if audio_desc.frames_per_packet != 0 {
        let num_packets_to_time =
            audio_desc.sample_rate / audio_desc.frames_per_packet as f64 * seconds;
        out_buffer_size = num_packets_to_time as u32 * max_packet_size;
    } else {
        out_buffer_size = if max_buffer_size > max_packet_size {
            max_buffer_size
        } else {
            max_packet_size
        }
    }

    if out_buffer_size > max_buffer_size && out_buffer_size > max_packet_size {
        out_buffer_size = max_buffer_size
    } else if out_buffer_size < min_buffer_size {
        out_buffer_size = min_buffer_size
    }

    let out_num_packets_to_read = out_buffer_size / max_packet_size;
    (out_buffer_size, out_num_packets_to_read)
}

/// (*void)(void *in_user_data, AudioQueueRef in_aq, AudioQueueBufferRef in_buf)
fn _touchHLE_AVAudioPlayerOutputBufferHelper(
    env: &mut Environment,
    in_user_data: MutVoidPtr,
    in_aq: AudioQueueRef,
    in_buf: AudioQueueBufferRef,
) {
    let av_audio_player: id = in_user_data.cast();
    let class: Class = msg![env; av_audio_player class];
    log_dbg!(
        "_touchHLE_AVAudioPlayerOutputBufferHelper on object of class: {}",
        env.objc.get_class_name(class)
    );
    let audio_player_class = env.objc.get_known_class("AVAudioPlayer", &mut env.mem);
    assert!(env.objc.class_is_subclass_of(class, audio_player_class));

    let &AVAudioPlayerHostObject {
        audio_file_id,
        audio_queue,
        num_packets_to_read,
        current_packet,
        is_playing,
        ..
    } = env.objc.borrow(av_audio_player);
    let aq = audio_queue.unwrap();
    assert_eq!(aq, in_aq);

    if !is_playing {
        return;
    }

    let num_bytes_ptr: MutPtr<u32> = env.mem.alloc(guest_size_of::<u32>()).cast();
    let num_packets_ptr: MutPtr<u32> = env.mem.alloc(guest_size_of::<u32>()).cast();
    env.mem.write(num_packets_ptr, num_packets_to_read);
    let mut audio_queue_buffer = env.mem.read(in_buf);
    let status = AudioFileReadPackets(
        env,
        audio_file_id.unwrap(),
        false,
        num_bytes_ptr,
        Ptr::null(),
        current_packet,
        num_packets_ptr,
        audio_queue_buffer.audio_data,
    );
    let num_packets = env.mem.read(num_packets_ptr);
    let num_bytes = env.mem.read(num_bytes_ptr);
    env.mem.free(num_packets_ptr.cast());
    env.mem.free(num_bytes_ptr.cast());

    if num_packets > 0 {
        assert!(status == 0 || status == eofErr);
        audio_queue_buffer.audio_data_byte_size = num_bytes;
        env.mem.write(in_buf, audio_queue_buffer);
        let status = AudioQueueEnqueueBuffer(env, aq, in_buf, 0, Ptr::null());
        assert_eq!(status, 0);
        env.objc
            .borrow_mut::<AVAudioPlayerHostObject>(av_audio_player)
            .current_packet = current_packet + num_packets as i64;
    } else {
        // Reading compressed packets at the end gives no error.
        assert!(status == 0 || status == eofErr);
        let number_of_loops = env
            .objc
            .borrow::<AVAudioPlayerHostObject>(av_audio_player)
            .loops_remaining;
        if number_of_loops == 0 || current_packet == 0 {
            crate::frameworks::audio_toolbox::audio_queue::on_running_queue_drain(
                env, aq, player_drained,
            );
            let status = AudioQueueStop(env, aq, false);
            assert_eq!(status, 0);
            env.objc
                .borrow_mut::<AVAudioPlayerHostObject>(av_audio_player)
                .is_playing = false;
        } else {
            if number_of_loops > 0 {
                env.objc
                    .borrow_mut::<AVAudioPlayerHostObject>(av_audio_player)
                    .loops_remaining -= 1;
            }
            env.objc
                .borrow_mut::<AVAudioPlayerHostObject>(av_audio_player)
                .current_packet = 0;
            _touchHLE_AVAudioPlayerOutputBufferHelper(env, in_user_data, in_aq, in_buf);
        }
    }
}

#[cfg(test)]
pub(super) const TEST_CLASSES: ClassExports = objc_classes! {
    (env, this, _cmd);
    @implementation DrainTestDelegate: NSObject
    - (())audioPlayerDidFinishPlaying:(id)player successfully:(bool)success {
        assert!(success);
        let playing: bool = msg![env; player isPlaying];
        assert!(!playing);
        let delegate: id = msg![env; player delegate];
        assert_eq!(delegate, this);
        () = msg![env; player stop];
        () = msg![env; player setDelegate:nil];
    }
    @end
};

#[cfg(test)]
mod tests {
    #[test]
    fn prepared_rewind_does_not_repeat_the_opening_after_prefetch() {
        use crate::frameworks::audio_toolbox::audio_queue::handle_with_callback;
        let env = &mut Environment::new_fake_for_test_with_thread();
        env.bundle.set_fake_identity_for_test();
        env.install_device_free_audio_for_test();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let mut wav = std::io::Cursor::new(Vec::new());
        let mut writer = hound::WavWriter::new(&mut wav, hound::WavSpec {
            channels: 1, sample_rate: 44100, bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        }).unwrap();
        for i in 0..44100 * 4 {
            writer.write_sample(if i < 22050 { 8192i16 } else { -8192i16 }).unwrap();
        }
        writer.finalize().unwrap();
        let bytes = wav.into_inner();
        let length = bytes.len() as u32;
        let raw = env.mem.alloc(length);
        env.mem.bytes_at_mut(raw.cast(), length).copy_from_slice(&bytes);
        let data: id = msg_class![env; NSData dataWithBytesNoCopy:raw length:length];
        let player: id = msg_class![env; AVAudioPlayer alloc];
        let error: MutPtr<id> = Ptr::null();
        let player: id = msg![env; player initWithData:data error:error];
        let ready: bool = msg![env; player prepareToPlay];
        assert!(ready);
        () = msg![env; player pause];
        () = msg![env; player setCurrentTime:0.0f64];
        let queue = env.objc.borrow::<AVAudioPlayerHostObject>(player).audio_queue.unwrap();
        let started: bool = msg![env; player play];
        assert!(started);
        let mut samples = vec![0.0; 44100];
        for block in 0..5 {
            env.openal_manager.mix_for_test(&mut samples);
            let expected = if block == 0 { 1.0 } else { -1.0 };
            assert!(samples[100..44000].iter().all(|s| s * expected > 0.01), "block {block}");
            handle_with_callback(env, queue, |env, _, data, q, buffer| {
                _touchHLE_AVAudioPlayerOutputBufferHelper(env, data, q, buffer);
            });
        }
        () = msg![env; player pause];
        () = msg![env; player setCurrentTime:0.0f64];
        let restarted: bool = msg![env; player play];
        assert!(restarted);
        env.openal_manager.mix_for_test(&mut samples);
        assert!(samples[100..44000].iter().all(|s| *s > 0.01));
        () = msg![env; player stop];
        release(env, player);
        release(env, pool);
        env.mem.free(stack.cast());
    }
    use super::*;

    #[cfg(windows)]
    #[test]
    fn phase28_local_scoops_resource_output() {
        use sha2::{Digest, Sha256};
        use std::io::Read;
        let file = std::path::Path::new("C:/Users/booki/Documents/Codex/iDared-IPAs/Full Library")
            .join("com.eeenmachine.scoops-iOS3.0-(Clutch-2.0.4).ipa");
        if !file.is_file() {
            eprintln!("No local Scoops package, skipping local evidence");
            return;
        }
        let mut archive = zip::ZipArchive::new(std::fs::File::open(file).unwrap()).unwrap();
        let env = &mut Environment::new_fake_for_test_with_thread();
        env.bundle.set_fake_identity_for_test();
        env.install_device_free_audio_for_test();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        for (name, expected) in [
            ("scoop_hit.wav", "4873885cc9e37f9102e7be1fe1bca906442cc2cf0f903d9ebe4ac3ea04e08c2a"),
            ("veg_hit.wav", "f954d5479088129d98bee3dc02112c33ef74602ecb701899230d431a99609d6b"),
            ("scoops.mp3", "44f6e336d5c8a8eb3205c4b0549287e1b797b6a816aeee03743759c3ecb6aa07"),
        ] {
            let mut bytes = Vec::new();
            archive.by_name(&format!("Payload/Scoops.app/{name}")).unwrap()
                .take(1_000_000).read_to_end(&mut bytes).unwrap();
            assert_eq!(format!("{:x}", Sha256::digest(&bytes)), expected);
            let length = bytes.len() as u32;
            let raw = env.mem.alloc(length);
            env.mem.bytes_at_mut(raw.cast(), length).copy_from_slice(&bytes);
            let data: id = msg_class![env; NSData dataWithBytesNoCopy:raw length:length];
            let player: id = msg_class![env; AVAudioPlayer alloc];
            let error: MutPtr<id> = Ptr::null();
            let player: id = msg![env; player initWithData:data error:error];
            assert_ne!(player, nil, "{name}");
            let ok: bool = msg![env; player play];
            assert!(ok, "{name}");
            let mut samples = vec![0.0; 44100 * 2];
            env.openal_manager.mix_for_test(&mut samples);
            assert!(samples.iter().all(|s| s.is_finite()));
            let peak = samples.iter().fold(0.0f32, |v, s| v.max(s.abs()));
            assert!(peak > 0.001, "{name} peak {peak}");
            () = msg![env; player stop];
            release(env, player);
            env.openal_manager.mix_for_test(&mut samples);
            assert!(samples.iter().all(|&s| s == 0.0));
        }
        release(env, pool);
    }

    #[test]
    fn phase28_audio_prepare_without_source_returns_false() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;
        let player: id = msg_class![env; AVAudioPlayer alloc];
        let prepared: bool = msg![env; player prepareToPlay];
        let started: bool = msg![env; player play];
        assert!(!prepared && !started);
        assert!(env.objc.borrow::<AVAudioPlayerHostObject>(player).audio_queue.is_none());
        release(env, player);
    }

    #[test]
    fn phase28_data_backed_audio_player_has_no_url_and_mixes_short_pcm() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        env.bundle.set_fake_identity_for_test();
        env.install_device_free_audio_for_test();
        // NSData's initializer forwards five ABI arguments, so this fixture
        // needs guest stack space in addition to its synthetic thread.
        let stack = env.mem.alloc(0x1000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x1000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let mut wav = std::io::Cursor::new(Vec::new());
        let mut writer = hound::WavWriter::new(
            &mut wav,
            hound::WavSpec {
                channels: 1,
                sample_rate: 22050,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        for sample in [16384i16, 16384, -16384, -16384] {
            writer.write_sample(sample).unwrap();
        }
        writer.finalize().unwrap();
        let wav = wav.into_inner();
        let length = wav.len() as u32;
        let bytes = env.mem.alloc(length);
        env.mem
            .bytes_at_mut(bytes.cast(), length)
            .copy_from_slice(&wav);
        let data: id = msg_class![env; NSData dataWithBytesNoCopy:bytes length:length];
        let player: id = msg_class![env; AVAudioPlayer alloc];
        let error: MutPtr<id> = env.mem.alloc(4).cast();
        env.mem.write(error, id::from_bits(16));
        let player: id = msg![env; player initWithData:data error:error];
        assert_eq!(env.mem.read(error), nil);
        assert_ne!(player, nil);
        let url: id = msg![env; player url];
        assert_eq!(url, nil);
        let source: id = msg![env; player data];
        let source_len: NSUInteger = msg![env; source length];
        assert_eq!(source_len, length);
        let ready: bool = msg![env; player prepareToPlay];
        assert!(ready);
        let queue = env.objc.borrow::<AVAudioPlayerHostObject>(player).audio_queue;
        assert!(queue.is_some());
        let again: bool = msg![env; player prepareToPlay];
        assert!(again);
        let before_output: f64 = msg![env; player currentTime];
        assert_eq!(before_output, 0.0);
        assert_eq!(env.objc.borrow::<AVAudioPlayerHostObject>(player).audio_queue, queue);
        let playing: bool = msg![env; player isPlaying];
        assert!(!playing);
        let mut samples = [1.0; 20];
        env.openal_manager.mix_for_test(&mut samples);
        assert_eq!(samples, [0.0; 20]);
        let started: bool = msg![env; player play];
        assert!(started);
        env.openal_manager.mix_for_test(&mut samples[..8]);
        let halfway: f64 = msg![env; player currentTime];
        assert!((halfway - 2.0 / 22050.0).abs() < 1e-8);
        let repeated: bool = msg![env; player play];
        assert!(repeated);
        env.openal_manager.mix_for_test(&mut samples[8..]);
        assert!(samples[0] > 0.2 && samples[8] < -0.2, "{samples:?}");
        assert_eq!(&samples[16..], &[0.0; 4]);
        // Simulate a guest that requests a graceful stop during the final
        // refill. No second run-loop tick should be needed to drain an empty queue.
        use crate::frameworks::audio_toolbox::audio_queue::{fully_stopped_for_test, handle_with_callback};
        let queue = queue.unwrap();
        let mut callbacks = 0;
        handle_with_callback(env, queue, |env, _, _, q, _| {
            callbacks += 1;
            assert_eq!(AudioQueueStop(env, q, false), 0);
        });
        assert_eq!(callbacks, 1);
        assert!(fully_stopped_for_test(env, queue));
        () = msg![env; player stop];
        () = msg![env; player setVolume:0.5f32];
        let restarted: bool = msg![env; player play];
        assert!(restarted);
        let mut quieter = [0.0; 20];
        env.openal_manager.mix_for_test(&mut quieter);
        for (a, b) in samples.iter().zip(quieter) {
            assert!((a * 0.5 - b).abs() < 0.0001);
        }
        () = msg![env; player stop];
        let gain: f32 = msg![env; player volume];
        assert_eq!(gain, 0.5);
        // A one-shot effect can be replayed after natural completion without
        // a delegate or an explicit stop between plays.
        for _ in 0..3 {
            let started: bool = msg![env; player play];
            assert!(started);
            let q = env.objc.borrow::<AVAudioPlayerHostObject>(player).audio_queue.unwrap();
            let mut effect = [0.0; 20];
            env.openal_manager.mix_for_test(&mut effect);
            assert_eq!(effect, quieter, "silent or changed replay after natural completion");
            handle_with_callback(env, q, |env, _, data, queue, buffer| {
                _touchHLE_AVAudioPlayerOutputBufferHelper(env, data, queue, buffer);
            });
            let playing: bool = msg![env; player isPlaying];
            assert!(!playing);
        }
        // Explicit seek after draining starts halfway through the clip.
        // Pausing before the mixer pull must preserve that prepared queue.
        let half = 2.0f64 / 22050.0;
        () = msg![env; player setCurrentTime:half];
        let started: bool = msg![env; player play];
        assert!(started);
        let prepared = env.objc.borrow::<AVAudioPlayerHostObject>(player).audio_queue;
        () = msg![env; player pause];
        let mut paused = [0.0; 20];
        env.openal_manager.mix_for_test(&mut paused);
        assert_eq!(paused, [0.0; 20]);
        let resumed: bool = msg![env; player play];
        assert!(resumed);
        assert_eq!(env.objc.borrow::<AVAudioPlayerHostObject>(player).audio_queue, prepared);
        env.openal_manager.mix_for_test(&mut paused);
        assert!(paused[0] < -0.1, "{paused:?}");
        assert_eq!(&paused[8..], &[0.0; 12]);
        () = msg![env; player stop];
        let delegate: id = msg_class![env; DrainTestDelegate new];
        () = msg![env; player setDelegate:delegate];
        let started: bool = msg![env; player play];
        assert!(started);
        let q = env.objc.borrow::<AVAudioPlayerHostObject>(player).audio_queue.unwrap();
        env.openal_manager.mix_for_test(&mut quieter);
        let before: id = msg![env; player delegate];
        assert_eq!(before, delegate);
        handle_with_callback(env, q, |env, _, data, queue, buffer| {
            _touchHLE_AVAudioPlayerOutputBufferHelper(env, data, queue, buffer);
        });
        let after: id = msg![env; player delegate];
        assert_eq!(after, nil);
        assert!(env.objc.borrow::<AVAudioPlayerHostObject>(player).audio_queue.is_none());
        release(env, delegate);
        let initial: NSInteger = msg![env; player numberOfLoops];
        assert_eq!(initial, 0);
        () = msg![env; player setNumberOfLoops:1i32];
        for _ in 0..2 {
            let started: bool = msg![env; player play];
            assert!(started);
            let mut twice = [0.0; 36];
            env.openal_manager.mix_for_test(&mut twice);
            assert_eq!(&twice[..16], &quieter[..16]);
            assert_eq!(&twice[16..32], &quieter[..16]);
            assert_eq!(&twice[32..], &[0.0; 4]);
            let loops: NSInteger = msg![env; player numberOfLoops];
            assert_eq!(loops, 1);
            () = msg![env; player stop];
        }
        () = msg![env; player setNumberOfLoops:(-1i32)];
        let started: bool = msg![env; player play];
        assert!(started);
        // The queue primes two buffers. Give the run loop its normal refill
        // opportunity between blocks instead of draining three in one callback.
        let queue = env.objc.borrow::<AVAudioPlayerHostObject>(player).audio_queue.unwrap();
        let mut refills = 0;
        for _ in 0..6 {
            let mut pass = [0.0; 16];
            env.openal_manager.mix_for_test(&mut pass);
            assert_eq!(&pass, &quieter[..16]);
            handle_with_callback(env, queue, |env, _, data, q, buffer| {
                refills += 1;
                _touchHLE_AVAudioPlayerOutputBufferHelper(env, data, q, buffer);
            });
        }
        assert!(refills >= 4);
        // Let the mixer finish the second block *inside* the callback for
        // the first. A late refill must not replay the already heard block.
        () = msg![env; player stop];
        let started: bool = msg![env; player play];
        assert!(started);
        let queue = env.objc.borrow::<AVAudioPlayerHostObject>(player).audio_queue.unwrap();
        // One stereo frame into block two makes the first recyclable.
        let mut first = [0.0; 18];
        env.openal_manager.mix_for_test(&mut first);
        assert_eq!(&first[..16], &quieter[..16]);
        assert_eq!(&first[16..], &quieter[..2]);
        let mut calls = 0;
        handle_with_callback(env, queue, |env, _, data, q, buffer| {
            calls += 1;
            let mut last = [0.0; 20];
            env.openal_manager.mix_for_test(&mut last);
            assert_eq!(&last[..14], &quieter[2..16]);
            assert_eq!(&last[14..], &[0.0; 6]);
            _touchHLE_AVAudioPlayerOutputBufferHelper(env, data, q, buffer);
        });
        assert_eq!(calls, 1);
        let mut fresh = [0.0; 36];
        env.openal_manager.mix_for_test(&mut fresh);
        // Two new blocks (one prefetched, one from this callback).
        assert_eq!(&fresh[..16], &quieter[..16]);
        assert_eq!(&fresh[16..32], &quieter[..16]);
        assert_eq!(&fresh[32..], &[0.0; 4], "consumed audio replayed after a late refill");
        () = msg![env; player stop];
        () = msg![env; player setNumberOfLoops:0i32];
        let ready: bool = msg![env; player prepareToPlay];
        assert!(ready);
        () = msg![env; player setCurrentTime:half];
        let started: bool = msg![env; player play];
        assert!(started);
        let mut seek_output = [0.0; 4];
        env.openal_manager.mix_for_test(&mut seek_output);
        assert!(seek_output[0] < -0.1, "old prefetch after seek");
        () = msg![env; player setCurrentTime:0.0f64];
        env.openal_manager.mix_for_test(&mut seek_output);
        assert!(seek_output[0] > 0.1, "live seek did not replace stale audio");
        () = msg![env; player stop];
        // Stop after one source frame. A new queue must start on the
        // second frame and cross the polarity change one frame later.
        let stopped: f64 = msg![env; player currentTime];
        assert!((stopped - 1.0 / 22050.0).abs() < 1e-8, "{stopped}");
        let started: bool = msg![env; player play];
        assert!(started);
        let mut restart = [0.0; 8];
        env.openal_manager.mix_for_test(&mut restart);
        assert!(restart[0] > 0.1 && restart[4] < -0.1, "{restart:?}");
        () = msg![env; player stop];
        () = msg![env; player setCurrentTime:0.0f64];
        let rewound: f64 = msg![env; player currentTime];
        assert_eq!(rewound, 0.0);
        let url: id = msg![env; player url];
        assert_eq!(url, nil);
        release(env, player);
        release(env, pool);
        env.mem.free(error.cast());
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
        env.mem.free(stack);
    }

    #[test]
    fn phase23_audio_missing_file_reports_error_only_if_requested() {
        let env = &mut Environment::new_fake_for_test_with_thread();
        let stack = env.mem.alloc(0x10000);
        env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let path = ns_string::get_static_str(env, "/definitely-absent-phase23.wav");
        let url: id = msg_class![env; NSURL fileURLWithPath:path];
        let slot: MutPtr<id> = env.mem.alloc(4).cast();
        for out in [slot, MutPtr::null()] {
            env.mem.write(slot, nil);
            let player: id = msg_class![env; AVAudioPlayer alloc];
            let player: id = msg![env; player initWithContentsOfURL:url error:out];
            assert_eq!(player, nil);
            assert_eq!(env.mem.read(slot) == nil, out.is_null());
        }
        release(env, pool);
        env.mem.free(slot.cast());
    }

    #[test]
    fn url_getter_borrows_stored_url_and_survives_stop() {
        let mut env = Environment::new_fake_for_test_with_thread();
        let env = &mut env;
        let pool: id = msg_class![env; NSAutoreleasePool new];
        let path = ns_string::get_static_str(env, "/fixture.wav");
        let url: id = msg_class![env; NSURL fileURLWithPath:path];
        let player: id = msg_class![env; AVAudioPlayer alloc];
        let absent: id = msg![env; player url];
        assert_eq!(absent, nil);
        // Seed the same retained state as URL initialization, without opening
        // a host audio device or claiming to exercise filesystem decoding.
        retain(env, url);
        env.objc
            .borrow_mut::<AVAudioPlayerHostObject>(player)
            .audio_file_url = url;
        let count = env.objc.get_refcount(url);
        for _ in 0..3 {
            let actual: id = msg![env; player url];
            assert_eq!(actual, url);
            assert_eq!(env.objc.get_refcount(url), count);
            () = msg![env; player stop];
        }
        release(env, player);
        assert_eq!(env.objc.get_refcount(url).get(), count.get() - 1);
        release(env, pool);
    }
}
