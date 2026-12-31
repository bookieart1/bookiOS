/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! `AudioFile.h` (Audio File Services)

use crate::abi::{CallFromHost, GuestFunction};
use crate::audio; // Keep this module namespaced to avoid confusion
use crate::dyld::{export_c_func, FunctionExports};
use crate::frameworks::carbon_core::{eofErr, OSStatus};
use crate::frameworks::core_audio_types::{
    debug_fourcc, fourcc, kAudioFormatAppleLossless, kAudioFormatMPEG4AAC, kAudioFormatMPEGLayer3,
    AudioStreamBasicDescription,
};
use crate::frameworks::core_foundation::cf_url::CFURLRef;
use crate::frameworks::foundation::ns_url::to_rust_path;
use crate::mem::{guest_size_of, GuestUSize, MutPtr, MutVoidPtr, SafeRead};
use crate::Environment;
use std::collections::HashMap;

#[derive(Default)]
pub struct State {
    pub audio_files: HashMap<AudioFileID, AudioFileHostObject>,
}
impl State {
    pub fn get(framework_state: &mut crate::frameworks::State) -> &mut Self {
        &mut framework_state.audio_toolbox.audio_file
    }
}

pub struct AudioFileHostObject {
    pub audio_file: audio::AudioFile,
}

#[repr(C, packed)]
pub struct OpaqueAudioFileID {
    _filler: u8,
}
unsafe impl SafeRead for OpaqueAudioFileID {}

pub type AudioFileID = MutPtr<OpaqueAudioFileID>;

#[repr(C, packed)]
struct AudioFilePacketTableInfo {
    number_valid_frames: i64,
    priming_frames: i32,
    remainder_frames: i32,
}
unsafe impl SafeRead for AudioFilePacketTableInfo {}

#[repr(C, packed)]
#[derive(Copy, Clone)]
struct AudioFramePacketTranslation {
    frame: i64,
    packet: i64,
    frame_offset_in_packet: u32,
}
unsafe impl SafeRead for AudioFramePacketTranslation {}

#[allow(dead_code)]
const kAudioFileFileNotFoundError: OSStatus = -43;
pub const kAudioFileBadPropertySizeError: OSStatus = fourcc(b"!siz") as _;
const kAudioFileUnsupportedPropertyError: OSStatus = fourcc(b"pty?") as _;
const kAudioFileUnsupportedFileTypeError: OSStatus = fourcc(b"typ?") as _;
const kAudioFileUnspecifiedError: OSStatus = fourcc(b"wht?") as _;

type AudioFilePermissions = i8;
pub const kAudioFileReadPermission: AudioFilePermissions = 1;

/// Usually a FourCC.
type AudioFileTypeID = u32;
const kAudioFileWAVEType: AudioFileTypeID = fourcc(b"WAVE");
const kAudioFileCAFType: AudioFileTypeID = fourcc(b"caff");
const kAudioFileAAC_ADTSType: AudioFileTypeID = fourcc(b"adts");
const kAUdioFileAIFFType: AudioFileTypeID = fourcc(b"AIFF");

/// Usually a FourCC.
type AudioFilePropertyID = u32;
pub const kAudioFilePropertyFileFormat: AudioFilePropertyID = fourcc(b"ffmt");
pub const kAudioFilePropertyDataFormat: AudioFilePropertyID = fourcc(b"dfmt");
const kAudioFilePropertyAudioDataByteCount: AudioFilePropertyID = fourcc(b"bcnt");
const kAudioFilePropertyAudioDataPacketCount: AudioFilePropertyID = fourcc(b"pcnt");
pub const kAudioFilePropertyPacketSizeUpperBound: AudioFilePropertyID = fourcc(b"pkub");
const kAudioFilePropertyEstimatedDuration: AudioFilePropertyID = fourcc(b"edur");
const kAudioFilePropertyPacketTableInfo: AudioFilePropertyID = fourcc(b"pnfo");
const kAudioFilePropertyPacketToFrame: AudioFilePropertyID = fourcc(b"pkfr");
const kAudioFilePropertyFrameToPacket: AudioFilePropertyID = fourcc(b"frpk");

pub fn AudioFileOpenURL(
    env: &mut Environment, url: CFURLRef, permissions: AudioFilePermissions,
    hint: AudioFileTypeID, out: MutPtr<AudioFileID>,
) -> OSStatus {
    open_url(env, url, permissions, hint, out, true)
}

pub fn open_for_playback(
    env: &mut Environment, url: CFURLRef, permissions: AudioFilePermissions,
    hint: AudioFileTypeID, out: MutPtr<AudioFileID>,
) -> OSStatus {
    open_url(env, url, permissions, hint, out, false)
}

fn open_url(
    env: &mut Environment,
    in_file_ref: CFURLRef,
    in_permissions: AudioFilePermissions,
    in_file_type_hint: AudioFileTypeID,
    out_audio_file: MutPtr<AudioFileID>,
    native_packets: bool,
) -> OSStatus {
    return_if_null!(in_file_ref);

    assert!(in_permissions == kAudioFileReadPermission); // writing TODO
    #[cfg(windows)]
    if env.options.display_trace && crate::phase1::automated() {
        static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        if COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 10 {
            log!("coverage26 audio hint={in_file_type_hint:#x}");
        }
    }

    // The hint is optional and is supposed to only be used for certain file
    // formats that can't be uniquely identified, which we don't support so far.
    // Hints for well-known types are ignored as well.
    match in_file_type_hint {
        0 => {}
        kAudioFileCAFType => {
            log!("Ignoring 'caff' file type hint for AudioFileOpenURL()");
        }
        // ADTS already has a byte-level detector in audio::sniff_file_type.
        // The caller's hint alone does not prove that the file can be decoded.
        kAudioFileAAC_ADTSType | kAudioFileWAVEType => {}
        kAUdioFileAIFFType => {
            log!("Ignoring 'AIFF' file type hint for AudioFileOpenURL()");
        }
        _ => unimplemented!(),
    }

    let path = to_rust_path(env, in_file_ref);
    #[cfg(windows)]
    if crate::phase1::probe("audioFlow") { log!("audioFlow opening {path:?}"); }
    let open = if native_packets { audio::AudioFile::open_native_packets } else { audio::AudioFile::open_for_packets };
    let audio_file = match open(path.as_ref(), &env.fs) {
        Ok(audio_file) => audio_file,
        Err(error) => {
            log!(
                "Warning: AudioFileOpenURL() for path {:?} failed",
                in_file_ref
            );
            return match error {
                audio::AudioFileOpenError::FileDecodeError => kAudioFileUnsupportedFileTypeError,
                _ => kAudioFileUnspecifiedError,
            };
        }
    };

    let host_object = AudioFileHostObject { audio_file };

    let guest_audio_file = env.mem.alloc_and_write(OpaqueAudioFileID { _filler: 0 });
    State::get(&mut env.framework_state)
        .audio_files
        .insert(guest_audio_file, host_object);

    env.mem.write(out_audio_file, guest_audio_file);

    log_dbg!(
        "AudioFileOpenURL() opened path {:?}, new audio file handle: {:?}",
        in_file_ref,
        guest_audio_file
    );

    0 // success
}

pub fn AudioFileOpenWithCallbacks(
    env: &mut Environment,
    client_data: MutVoidPtr,
    // typedef OSStatus (*AudioFile_ReadProc)
    //      (void *inClientData,
    //       SInt64 inPosition,
    //       UInt32 requestCount,
    //       void *buffer,
    //       UInt32 *actualCount);
    read_callback: GuestFunction,
    // typedef OSStatus (*AudioFile_WriteProc)
    //      (void *inClientData,
    //       SInt64 inPosition,
    //       UInt32 requestCount,
    //       const void *buffer,
    //       UInt32 *actualCount);
    _write_callback: GuestFunction,
    // typedef SInt64 (*AudioFile_GetSizeProc)(void *inClientData);
    getsize_callback: GuestFunction,
    // typedef OSStatus (*AudioFile_SetSizeProc)
    //      (void *inClientData, SInt64 inSize);
    _setsize_callback: GuestFunction,
    in_file_type_hint: AudioFileTypeID,
    out_audio_file: MutPtr<AudioFileID>,
) -> OSStatus {
    if _write_callback.to_ptr().is_null() || _setsize_callback.to_ptr().is_null() {
        log_dbg!("AudioFileOpenWithCallbacks() called with (unsupported) write({:?})/set_size({:?}) callbacks!",
            _write_callback,
            _setsize_callback);
    }
    // The hint is optional and is supposed to only be used for certain file
    // formats that can't be uniquely identified, which we don't support so far.
    if in_file_type_hint != 0 {
        log!("Ignoring file type hint for AudioFileOpenWithCallbacks()");
    }

    // TODO: We're just reading in the whole file at once and parsing it here,
    // this should change when streaming parsing is implemented.
    let size: i64 = getsize_callback.call_from_host(env, (client_data,));
    let Ok(size) = u32::try_from(size) else { return kAudioFileBadPropertySizeError };
    let data_vec = match read_callback_data(env, size, |env, pos, len, data, count| {
        read_callback.call_from_host(env, (client_data, pos, len, data, count))
    }) {
        Ok(bytes) => bytes,
        Err(status) => return status,
    };

    let Ok(guest_audio_file) = guest_audio_file_read_from_vec(env, data_vec) else {
        log!("Warning: AudioFileOpenWithCallbacks() failed parse");
        return kAudioFileUnsupportedFileTypeError;
    };

    env.mem.write(out_audio_file, guest_audio_file);

    log_dbg!(
        "AudioFileOpenWithCallbacks() opened, new audio file handle: {:?}",
        guest_audio_file
    );

    0 // success
}

// The client owns neither temporary pointer. Copy each successful read
// before releasing scratch space, including when parsing later fails.
fn read_callback_data(
    env: &mut Environment,
    size: u32,
    mut read: impl FnMut(&mut Environment, i64, u32, MutPtr<u8>, MutPtr<u32>) -> OSStatus,
) -> Result<Vec<u8>, OSStatus> {
    if size == 0 { return Err(kAudioFileUnsupportedFileTypeError); }
    let data = env.mem.alloc(size).cast::<u8>();
    let count = env.mem.alloc_and_write(0u32);
    let mut pos = 0;
    let result = loop {
        let remaining = size - pos;
        env.mem.write(count, 0);
        let status = read(env, i64::from(pos), remaining, data + pos, count);
        if status != 0 { break Err(status); }
        let n = env.mem.read(count);
        if n == 0 { break Err(eofErr); }
        if n > remaining { break Err(kAudioFileBadPropertySizeError); }
        pos += n;
        if pos == size { break Ok(env.mem.bytes_at(data, size).to_vec()); }
    };
    env.mem.free(count.cast());
    env.mem.free(data.cast());
    result
}

#[test]
fn phase28_callback_file_reads_short_buffers_errors_and_releases_storage() {
    let env = &mut Environment::new_fake_for_test_with_thread();
    let bytes = b"sound";
    let mut positions = Vec::new();
    let result = read_callback_data(env, 5, |env, pos, len, data, count| {
        positions.push(pos);
        let n = len.min(2);
        env.mem.bytes_at_mut(data, n).copy_from_slice(&bytes[pos as usize..][..n as usize]);
        env.mem.write(count, n);
        0
    });
    assert_eq!(result.unwrap(), bytes);
    assert_eq!(positions, [0, 2, 4]);
    let mut addresses = std::collections::HashSet::new();
    for i in 0..32 {
        let (status, actual, expected) = [(0, 0, eofErr), (0, 6, kAudioFileBadPropertySizeError),
            (-43, 1, -43)][i % 3];
        let result = read_callback_data(env, 5, |env, _, _, data, count| {
            addresses.insert((data.to_bits(), count.to_bits()));
            env.mem.write(count, actual);
            status
        });
        assert_eq!(result, Err(expected));
    }
    assert!(addresses.len() < 32);
    assert!(read_callback_data(env, 0, |_,_,_,_,_| unreachable!()).is_err());
}

/// The size of a property, or [None] if it's not supported. Unsupported
/// properties are errors, not panics: on a device, files don't have every
/// property (e.g. only some formats have a magic cookie), and apps expect
/// that.
pub(super) fn property_size(property_id: AudioFilePropertyID) -> Option<GuestUSize> {
    Some(match property_id {
        kAudioFilePropertyFileFormat => guest_size_of::<u32>(),
        kAudioFilePropertyDataFormat => guest_size_of::<AudioStreamBasicDescription>(),
        kAudioFilePropertyAudioDataByteCount => guest_size_of::<u64>(),
        kAudioFilePropertyAudioDataPacketCount => guest_size_of::<u64>(),
        kAudioFilePropertyPacketSizeUpperBound => guest_size_of::<u32>(),
        kAudioFilePropertyEstimatedDuration => guest_size_of::<f64>(),
        kAudioFilePropertyPacketTableInfo => guest_size_of::<AudioFilePacketTableInfo>(),
        kAudioFilePropertyPacketToFrame | kAudioFilePropertyFrameToPacket => {
            guest_size_of::<AudioFramePacketTranslation>()
        }
        _ => return None,
    })
}

fn AudioFileGetPropertyInfo(
    env: &mut Environment,
    in_audio_file: AudioFileID,
    in_property_id: AudioFilePropertyID,
    out_data_size: MutPtr<u32>,
    is_writable: MutPtr<u32>,
) -> OSStatus {
    return_if_null!(in_audio_file);

    // Our files don't have e.g. a magic cookie or channel layout. Saying so
    // also skips some code we don't want to run in Touch & Go.
    let Some(size) = property_size(in_property_id) else {
        log!(
            "AudioFileGetPropertyInfo({}): unsupported property",
            debug_fourcc(in_property_id)
        );
        if !out_data_size.is_null() {
            env.mem.write(out_data_size, 0);
        }
        if !is_writable.is_null() {
            env.mem.write(is_writable, 0);
        }
        return kAudioFileUnsupportedPropertyError;
    };
    if !out_data_size.is_null() {
        env.mem.write(out_data_size, size);
    }
    if !is_writable.is_null() {
        env.mem.write(is_writable, 0); // TODO: probably not always correct
    }
    0 // success
}

pub fn AudioFileGetProperty(
    env: &mut Environment,
    in_audio_file: AudioFileID,
    in_property_id: AudioFilePropertyID,
    io_data_size: MutPtr<u32>,
    out_property_data: MutVoidPtr,
) -> OSStatus {
    return_if_null!(in_audio_file);

    let Some(required_size) = property_size(in_property_id) else {
        log!(
            "AudioFileGetProperty({}): unsupported property",
            debug_fourcc(in_property_id)
        );
        return kAudioFileUnsupportedPropertyError;
    };
    if env.mem.read(io_data_size) != required_size {
        log!(
            "Warning: AudioFileGetProperty({}) failed, {} != {}",
            debug_fourcc(in_property_id),
            env.mem.read(io_data_size),
            required_size
        );
        return kAudioFileBadPropertySizeError;
    }

    let host_object = State::get(&mut env.framework_state)
        .audio_files
        .get_mut(&in_audio_file)
        .unwrap();

    match in_property_id {
        kAudioFilePropertyFileFormat => {
            if let Some(file_type) = host_object.audio_file.file_type() {
                env.mem.write(out_property_data.cast(), fourcc(&file_type));
            } else {
                log!("AudioFileGetProperty(kAudioFilePropertyFileFormat): unknown file type");
                return kAudioFileUnsupportedPropertyError;
            }
        }
        kAudioFilePropertyDataFormat => {
            let mut desc = AudioStreamBasicDescription::from_audio_description(
                host_object.audio_file.audio_description(),
            );
            if let Some(format) = host_object.audio_file.compressed_format() {
                desc.format_id = match format {
                    audio::CompressedFormat::Aac => kAudioFormatMPEG4AAC,
                    audio::CompressedFormat::Mp3 => kAudioFormatMPEGLayer3,
                    audio::CompressedFormat::Alac => kAudioFormatAppleLossless,
                };
                desc.format_flags = 0;
                desc.bytes_per_packet = 0;
                desc.frames_per_packet = format.frames_per_packet();
                desc.bytes_per_frame = 0;
                desc.bits_per_channel = 0;
            }
            env.mem.write(out_property_data.cast(), desc);
        }
        kAudioFilePropertyAudioDataByteCount => {
            let byte_count: u64 = host_object.audio_file.byte_count();
            env.mem.write(out_property_data.cast(), byte_count);
        }
        kAudioFilePropertyAudioDataPacketCount => {
            let packet_count: u64 = host_object
                .audio_file
                .compressed_packet_count()
                .unwrap_or_else(|| host_object.audio_file.packet_count());
            env.mem.write(out_property_data.cast(), packet_count);
        }
        kAudioFilePropertyPacketSizeUpperBound => {
            let packet_size_upper_bound: u32 = host_object
                .audio_file
                .compressed_packet_size()
                .unwrap_or_else(|| host_object.audio_file.packet_size_upper_bound());
            env.mem
                .write(out_property_data.cast(), packet_size_upper_bound);
        }
        kAudioFilePropertyEstimatedDuration => {
            let estimated_duration = host_object.audio_file.estimated_duration();
            env.mem.write(out_property_data.cast(), estimated_duration);
        }
        kAudioFilePropertyPacketTableInfo => {
            // Native fixed-size packets can contain trailing padding.
            let number_valid_frames = host_object
                .audio_file
                .valid_frames()
                .try_into()
                .unwrap_or(i64::MAX);
            env.mem.write(
                out_property_data.cast(),
                AudioFilePacketTableInfo {
                    number_valid_frames,
                    priming_frames: 0,
                    remainder_frames: (host_object.audio_file.packet_count()
                        * u64::from(host_object.audio_file.audio_description().frames_per_packet))
                        .saturating_sub(host_object.audio_file.valid_frames()) as i32,
                },
            );
        }
        kAudioFilePropertyPacketToFrame | kAudioFilePropertyFrameToPacket => {
            let mut translation: AudioFramePacketTranslation =
                env.mem.read(out_property_data.cast());
            let frames_per_packet = host_object
                .audio_file
                .compressed_format()
                .map(|format| format.frames_per_packet())
                .unwrap_or_else(|| host_object.audio_file.audio_description().frames_per_packet)
                .max(1);
            let frames_per_packet = i64::from(frames_per_packet);

            if in_property_id == kAudioFilePropertyPacketToFrame {
                translation.frame = translation.packet.saturating_mul(frames_per_packet);
                translation.frame_offset_in_packet = 0;
            } else if translation.frame < 0 {
                translation.packet = -1;
                translation.frame_offset_in_packet = 0;
            } else {
                translation.packet = translation.frame / frames_per_packet;
                translation.frame_offset_in_packet =
                    (translation.frame % frames_per_packet) as u32;
            }
            env.mem.write(out_property_data.cast(), translation);
        }
        _ => unreachable!(),
    }

    0 // success
}

pub fn AudioFileReadBytes(
    env: &mut Environment,
    in_audio_file: AudioFileID,
    _in_use_cache: bool,
    in_starting_byte: i64,
    io_num_bytes: MutPtr<u32>,
    out_buffer: MutVoidPtr,
) -> OSStatus {
    return_if_null!(in_audio_file);

    let host_object = State::get(&mut env.framework_state)
        .audio_files
        .get_mut(&in_audio_file)
        .unwrap();

    let bytes_to_read = env.mem.read(io_num_bytes);
    let buffer_slice = env.mem.bytes_at_mut(out_buffer.cast(), bytes_to_read);

    let Ok(bytes_read) = host_object.audio_file.read_bytes(in_starting_byte as u64, buffer_slice) else {
        env.mem.write(io_num_bytes, 0);
        return kAudioFileUnspecifiedError;
    };
    env.mem.write(io_num_bytes, bytes_read.try_into().unwrap());

    if bytes_read < bytes_to_read as usize {
        eofErr
    } else {
        0 // success
    }
}

#[repr(C, packed)]
pub(super) struct AudioStreamPacketDescription {
    pub(super) start_offset: i64,
    variable_frames_in_packet: u32,
    pub(super) data_byte_size: u32,
}
unsafe impl SafeRead for AudioStreamPacketDescription {}

/// Read packets of a file decoded from a compressed format (see
/// [audio::CompressedFormat]), which apps see as variable-size.
fn read_compressed_packets(
    env: &mut Environment,
    in_audio_file: AudioFileID,
    io_num_bytes: MutPtr<u32>,
    max_bytes: Option<u32>,
    out_packet_descriptions: MutVoidPtr,
    in_starting_packet: i64,
    io_num_packets: MutPtr<u32>,
    out_buffer: MutVoidPtr,
) -> OSStatus {
    let host_object = State::get(&mut env.framework_state)
        .audio_files
        .get_mut(&in_audio_file)
        .unwrap();
    let packets = host_object.audio_file.compressed_packets(
        in_starting_packet.try_into().unwrap(),
        env.mem.read(io_num_packets),
        max_bytes,
    );
    let total: u32 = packets.iter().map(|&(_, size)| size).sum();
    if let Some(&(first_offset, _)) = packets.first() {
        let buffer = env.mem.bytes_at_mut(out_buffer.cast(), total);
        if host_object.audio_file.read_bytes(first_offset, buffer) != Ok(total as usize) {
            env.mem.write(io_num_bytes, 0);
            env.mem.write(io_num_packets, 0);
            return kAudioFileUnspecifiedError;
        }
    }

    let descriptions: MutPtr<AudioStreamPacketDescription> = out_packet_descriptions.cast();
    let mut start_offset = 0;
    for (i, &(_, size)) in packets.iter().enumerate() {
        if !descriptions.is_null() {
            env.mem.write(
                descriptions + i.try_into().unwrap(),
                AudioStreamPacketDescription {
                    start_offset,
                    variable_frames_in_packet: 0,
                    data_byte_size: size,
                },
            );
        }
        start_offset += i64::from(size);
    }
    env.mem.write(io_num_bytes, total);
    env.mem
        .write(io_num_packets, packets.len().try_into().unwrap());
    0 // success
}

fn AudioFileReadPacketData(
    env: &mut Environment,
    in_audio_file: AudioFileID,
    in_use_cache: bool,
    io_num_bytes: MutPtr<u32>,
    out_packet_descriptions: MutVoidPtr,
    in_starting_packet: i64,
    io_num_packets: MutPtr<u32>,
    out_buffer: MutVoidPtr,
) -> OSStatus {
    return_if_null!(in_audio_file);

    let host_object = State::get(&mut env.framework_state)
        .audio_files
        .get_mut(&in_audio_file)
        .unwrap();
    if host_object.audio_file.compressed_format().is_some() {
        // The buffer's size is passed in.
        let max_bytes = env.mem.read(io_num_bytes);
        return read_compressed_packets(
            env,
            in_audio_file,
            io_num_bytes,
            Some(max_bytes),
            out_packet_descriptions,
            in_starting_packet,
            io_num_packets,
            out_buffer,
        );
    }

    // The newer API takes a byte capacity as well as the packet count.
    // Never write part of a fixed-size packet to fill the remainder.
    return_if_null!(io_num_bytes);
    return_if_null!(io_num_packets);
    let capacity = env.mem.read(io_num_bytes);
    let requested = env.mem.read(io_num_packets);
    let packet_size = host_object.audio_file.packet_size_fixed();
    let count = requested.min(capacity / packet_size);
    env.mem.write(io_num_packets, count);
    if count == 0 {
        env.mem.write(io_num_bytes, 0);
        return 0;
    }
    AudioFileReadPackets(
        env,
        in_audio_file,
        in_use_cache,
        io_num_bytes,
        out_packet_descriptions,
        in_starting_packet,
        io_num_packets,
        out_buffer,
    )
}

pub fn AudioFileReadPackets(
    env: &mut Environment,
    in_audio_file: AudioFileID,
    in_use_cache: bool,
    out_num_bytes: MutPtr<u32>,
    out_packet_descriptions: MutVoidPtr,
    in_starting_packet: i64,
    io_num_packets: MutPtr<u32>,
    out_buffer: MutVoidPtr,
) -> OSStatus {
    return_if_null!(in_audio_file);

    let host_object = State::get(&mut env.framework_state)
        .audio_files
        .get_mut(&in_audio_file)
        .unwrap();
    if host_object.audio_file.compressed_format().is_some() {
        return read_compressed_packets(
            env,
            in_audio_file,
            out_num_bytes,
            None,
            out_packet_descriptions,
            in_starting_packet,
            io_num_packets,
            out_buffer,
        );
    }

    // Packet descriptions are only needed for variable-size packets.
    if !out_packet_descriptions.is_null() {
        log!("Warning: ignoring non-null out_packet_descriptions in AudioFileReadPackets()");
    }

    let host_object = State::get(&mut env.framework_state)
        .audio_files
        .get_mut(&in_audio_file)
        .unwrap();
    let packet_size = host_object.audio_file.packet_size_fixed();

    let packets_to_read = env.mem.read(io_num_packets);

    let starting_byte = i64::from(packet_size)
        .checked_mul(in_starting_packet)
        .unwrap();
    let bytes_to_read = packets_to_read.checked_mul(packet_size).unwrap();

    env.mem.write(out_num_bytes, bytes_to_read);
    let res = AudioFileReadBytes(
        env,
        in_audio_file,
        in_use_cache,
        starting_byte,
        out_num_bytes,
        out_buffer,
    );

    let bytes_read = env.mem.read(out_num_bytes);
    let packets_read = bytes_read / packet_size;
    env.mem.write(io_num_packets, packets_read);

    res
}

pub fn AudioFileClose(env: &mut Environment, in_audio_file: AudioFileID) -> OSStatus {
    return_if_null!(in_audio_file);

    let Some(_host_object) = State::get(&mut env.framework_state)
        .audio_files
        .remove(&in_audio_file)
    else {
        log!(
            "Bad AudioFileClose for {:?} (likely double close), ignoring!",
            in_audio_file
        );
        return kAudioFileUnspecifiedError;
    };
    env.mem.free(in_audio_file.cast());
    log_dbg!(
        "AudioFileClose() destroyed audio file handle: {:?}",
        in_audio_file
    );
    0 // success
}

fn AudioFileStreamOpen(
    _env: &mut Environment,
    _in_client_data: MutVoidPtr,
    _in_property_listener_proc: MutVoidPtr,
    _in_packets_proc: MutVoidPtr,
    _in_file_type_hint: AudioFileTypeID,
    _out_audio_file_stream: MutVoidPtr,
) -> OSStatus {
    log!("TODO: AudioFileStreamOpen(), returning kAudioFileUnspecifiedError!");
    kAudioFileUnspecifiedError
}

pub const FUNCTIONS: FunctionExports = &[
    export_c_func!(AudioFileOpenURL(_, _, _, _)),
    export_c_func!(AudioFileGetPropertyInfo(_, _, _, _)),
    export_c_func!(AudioFileGetProperty(_, _, _, _)),
    export_c_func!(AudioFileReadBytes(_, _, _, _, _)),
    export_c_func!(AudioFileReadPackets(_, _, _, _, _, _, _)),
    export_c_func!(AudioFileReadPacketData(_, _, _, _, _, _, _)),
    export_c_func!(AudioFileOpenWithCallbacks(_, _, _, _, _, _, _)),
    export_c_func!(AudioFileClose(_)),
    export_c_func!(AudioFileStreamOpen(_, _, _, _, _)),
];

/// Helper function. Used by `AudioFileOpenWithCallbacks()` function and
/// `[AVAudioPlayer initWithData:error:]` method.
pub(crate) fn guest_audio_file_read_from_vec(
    env: &mut Environment,
    data_vec: Vec<u8>,
) -> Result<AudioFileID, audio::AudioFileOpenError> {
    let audio_file = audio::AudioFile::from_packet_source(data_vec)?;
    let guest_audio_file = env.mem.alloc_and_write(OpaqueAudioFileID { _filler: 0 });

    let host_object = AudioFileHostObject { audio_file };

    State::get(&mut env.framework_state)
        .audio_files
        .insert(guest_audio_file, host_object);

    Ok(guest_audio_file)
}

#[test]
fn phase28_wav_and_adts_hints_do_not_create_handles_for_missing_data() {
    use crate::frameworks::foundation::ns_string::from_rust_string;
    use crate::objc::{id, msg, msg_class, release};
    let env = &mut Environment::new_fake_for_test_with_thread();
    env.bundle.set_fake_identity_for_test();
    let stack = env.mem.alloc(0x10000);
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = stack.to_bits() + 0x10000;
    let pool: id = msg_class![env; NSAutoreleasePool new];
    let path = from_rust_string(env, "/no-such-audio-file.aac".to_owned());
    let url: id = msg_class![env; NSURL fileURLWithPath:path];
    assert!(!url.is_null());
    let out = env.mem.alloc(4).cast::<AudioFileID>();
    let mut results = Vec::new();
    for hint in [0, kAudioFileCAFType, kAUdioFileAIFFType, kAudioFileWAVEType, 0x61647473] {
        let status = AudioFileOpenURL(env, url, kAudioFileReadPermission, hint, out);
        assert_ne!(status, 0);
        results.push(status);
        assert!(State::get(&mut env.framework_state).audio_files.is_empty());
    }
    assert!(results.iter().all(|status| *status == results[0]));
    release(env, path);
    release(env, pool);
    env.mem.free(out.cast());
    env.cpu.regs_mut()[crate::cpu::Cpu::SP] = 0;
    env.mem.free(stack);
}

#[test]
fn phase28_audio_packet_capacity_limits_whole_stereo_frames() {
    use crate::mem::Ptr;
    let env = &mut Environment::new_fake_for_test_with_thread();
    let mut bytes = b"RIFF\x2c\0\0\0WAVEfmt \x10\0\0\0\x01\0\x02\0\x22\x56\0\0\x88\x58\x01\0\x04\0\x10\0data\x08\0\0\0".to_vec();
    bytes.extend_from_slice(&[1,2,3,4,5,6,7,8]);
    let file = guest_audio_file_read_from_vec(env, bytes).unwrap();
    let capacity = env.mem.alloc_and_write(0u32);
    let packets = env.mem.alloc_and_write(0u32);
    let dst = env.mem.alloc(8);
    for limit in [5u32, 3, 0, 4, 7, 8] {
        env.mem.write(capacity, limit);
        env.mem.write(packets, 2);
        env.mem.bytes_at_mut(dst.cast(), 8).fill(99);
        let result = AudioFileReadPacketData(env, file, false, capacity, Ptr::null(), 0, packets, dst);
        let n = limit / 4 * 4;
        assert_eq!(result, 0);
        assert_eq!(env.mem.read(capacity), n);
        assert_eq!(env.mem.read(packets), n / 4);
        let data = env.mem.bytes_at(dst.cast(), 8);
        assert_eq!(&data[..n as usize], &[1,2,3,4,5,6,7,8][..n as usize]);
        assert!(data[n as usize..].iter().all(|&b| b == 99));
    }
    assert_eq!(AudioFileClose(env, file), 0);
    env.mem.free(dst);
    env.mem.free(capacity.cast());
    env.mem.free(packets.cast());
}
