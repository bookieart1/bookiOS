/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Audio file decoding and OpenAL bindings.
//!
//! The audio file decoding support is an abstraction over various libraries
//! (currently [hound] and [symphonia]), usage of which should be
//! confined to this module.
//!
//! Resources:
//! - [Apple Core Audio Format Specification 1.0](https://developer.apple.com/library/archive/documentation/MusicAudio/Reference/CAFSpec/CAF_intro/CAF_intro.html)

mod ima4;
pub mod openal;
mod symphonia_formats;

pub use symphonia_formats::{Mp3StreamDecoder, PacketStreamDecoder};

pub use ima4::decode_ima4;

use crate::fs::{Fs, GuestPath};
use std::io::Cursor;

#[derive(Debug)]
pub enum AudioFileOpenError {
    FileReadError,
    FileDecodeError,
}

#[derive(Debug)]
pub enum AudioFormat {
    AppleIma4,
    LinearPcm {
        is_float: bool,
        is_little_endian: bool,
    },
}
/// A compressed format that [AudioFile] decodes to PCM when opening a file.
///
/// Apps still see the file as compressed, as on a real device: its packets
/// are variable-size, each holding [Self::frames_per_packet] frames. Unlike on
/// a real device though, the packets' contents are the decoded 16-bit PCM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompressedFormat {
    Aac,
    Mp3,
    Alac,
}

impl CompressedFormat {
    pub fn frames_per_packet(self) -> u32 {
        match self {
            CompressedFormat::Aac => 1024,
            CompressedFormat::Mp3 => 1152,
            CompressedFormat::Alac => 4096,
        }
    }
}

/// Fields have the same meanings as in the Core Audio Format's
/// Audio Description chunk, which is in turn similar to Core Audio Types'
/// `AudioStreamBasicDescription`.
#[derive(Debug)]
pub struct AudioDescription {
    /// Hz
    pub sample_rate: f64,
    pub format: AudioFormat,
    pub bytes_per_packet: u32,
    pub frames_per_packet: u32,
    pub channels_per_frame: u32,
    pub bits_per_channel: u32,
}

/// The inner file, and the file type as a FourCC (`AudioFileTypeID`), if known.
pub struct AudioFile(AudioFileInner, Option<[u8; 4]>);
enum AudioFileInner {
    Ima4 { data: Vec<u8>, rate: f64, channels: u32, valid: u64 },
    Wave { spec: hound::WavSpec, data: Vec<u8>, start: usize },
    Symphonia(symphonia_formats::SymphoniaDecodedToPcm),
    PendingMusic { stream: Box<MusicStream>, info: MusicInfo },
}

#[derive(Clone, Copy)]
struct MusicInfo {
    format: CompressedFormat,
    rate: u32,
    channels: u32,
    pcm_bytes: u64,
}

enum MusicDecoder {
    Aac(PacketStreamDecoder),
    Mp3(Mp3StreamDecoder),
}

// Packet-backed streams share the same decoded PCM offsets as the eager path.
struct MusicStream {
    decoder: MusicDecoder,
    packets: Vec<(u64, u32)>,
    pcm: Vec<u8>,
    source: Vec<u8>,
    next: usize,
    failed: bool,
    skip_bytes: usize,
}

impl MusicStream {
    // Keep previously decoded PCM for backwards reads. Decode intermediate
    // packets on forward seeks to preserve overlap and the MP3 bit reservoir.
    fn fill(&mut self, end: usize, info: MusicInfo) -> Result<(), ()> {
        while self.pcm.len() < end {
            if self.failed { return Err(()); }
            self.failed = true;
            let packet = self.packets.get(self.next).ok_or(())?;
            let (data, rate, channels) = match &mut self.decoder {
                MusicDecoder::Aac(d) => d.decode(&self.source, std::slice::from_ref(packet)),
                MusicDecoder::Mp3(d) => {
                    let start = packet.0 as usize;
                    d.decode(&self.source[start..start + packet.1 as usize])
                }
            }.ok_or(())?;
            if rate != info.rate || channels != info.channels
                || data.len() != info.format.frames_per_packet() as usize * channels as usize * 2 {
                return Err(());
            }
            let remaining = info.pcm_bytes as usize - self.pcm.len();
            let skip = std::mem::take(&mut self.skip_bytes);
            self.pcm.extend_from_slice(&data[skip..][..remaining.min(data.len() - skip)]);
            self.next += 1;
            self.failed = false;
            if self.next == self.packets.len() {
                self.source = Vec::new();
                self.packets = Vec::new();
            }
        }
        Ok(())
    }
}

// Only MPEG-1 Layer III with a validated Info packet and complete frame table.
// Keep other formats, short effects and inconsistent tags on the original path.
fn pending_mp3(bytes: &[u8]) -> Option<(MusicInfo, MusicStream)> {
    use symphonia_formats::mp3_frame_header;
    if bytes.len() < 131072 { return None; }
    let mut start = 0usize;
    if bytes.starts_with(b"ID3") {
        if !matches!(bytes[3], 3 | 4) || bytes[5] != 0 { return None; }
        for &byte in &bytes[6..10] {
            if byte >= 128 { return None; }
            start = start * 128 + byte as usize;
        }
        start += 10;
    }
    let data = bytes.get(start..)?;
    let (skip, rate, channels) = mp3_frame_header(data)?;
    if data[1] != 0xfb || channels != 2 || data.get(36..40)? != b"Info" { return None; }
    let field = |i: usize| Some(u32::from_be_bytes(data.get(i..i+4)?.try_into().ok()?));
    if field(40)? & 3 != 3 || field(48)? as usize != data.len() { return None; }
    let count = field(44)? as usize;
    if !(2..=65536).contains(&count) || count > data.len()/96 { return None; }
    let mut packets = Vec::with_capacity(count);
    let mut pos = skip;
    for _ in 0..count {
        let frame = data.get(pos..)?;
        let (len, sr, ch) = mp3_frame_header(frame)?;
        if frame[1] != 0xfb || rate != sr || channels != ch || frame[2] >> 4 != data[2] >> 4 {
            return None;
        }
        packets.push(((start + pos) as u64, len as u32));
        pos += len;
    }
    if pos != data.len() { return None; }
    let frames = count as u64 * 1152;
    let (delay, padding) = symphonia_formats::mp3_trim(&data[..data.len().min(16384)], frames)?;
    let samples = frames.checked_sub((delay + padding) as u64)?;
    if samples < 2304 { return None; }
    let info = MusicInfo {
        format: CompressedFormat::Mp3, rate, channels,
        pcm_bytes: samples * channels as u64 * 2,
    };
    Some((info, MusicStream {
        skip_bytes: delay * channels as usize * 2,
        decoder: MusicDecoder::Mp3(Mp3StreamDecoder::new()), packets,
        pcm: Vec::new(), source: Vec::new(), next: 0, failed: false,
    }))
}

fn pending_caf(bytes: &[u8]) -> Option<(MusicInfo, MusicStream)> {
    if bytes.get(..8)? != b"caff\0\x01\0\0" { return None; }
    let mut rest = &bytes[8..];
    let (mut desc, mut table, mut payload, mut cookie) = (None, None, None, None);
    while !rest.is_empty() {
        let size = usize::try_from(u64::from_be_bytes(rest.get(4..12)?.try_into().ok()?)).ok()?;
        let data = rest.get(12..)?.get(..size)?;
        let slot = match &rest[..4] {
            b"desc" => Some(&mut desc),
            b"pakt" => Some(&mut table),
            b"data" => Some(&mut payload),
            b"kuki" => Some(&mut cookie),
            _ => None,
        };
        if let Some(slot) = slot {
            if slot.replace(data).is_some() { return None; }
        }
        rest = &rest[12 + size..];
    }
    let d = desc?;
    let t = table?;
    if d.len() != 32 || d.get(8..12)? != b"aac " || cookie?.is_empty() { return None; }
    let rate = f64::from_be_bytes(d[..8].try_into().ok()?);
    let field = |b: &[u8], i: usize| -> Option<u32> {
        Some(u32::from_be_bytes(b.get(i..i+4)?.try_into().ok()?))
    };
    let channels = field(d, 24)?;
    if !matches!(channels, 1 | 2) || !matches!(rate as u32, 22050 | 32000 | 44100 | 48000)
        || rate.fract() != 0.0 || field(d, 12)? != 0 || field(d, 16)? != 0
        || field(d, 20)? != 1024 || field(d, 28)? != 0 { return None; }
    let count = u64::from_be_bytes(t.get(..8)?.try_into().ok()?);
    let valid = u64::from_be_bytes(t.get(8..16)?.try_into().ok()?);
    let total = valid.checked_add(field(t, 16)? as u64)?.checked_add(field(t, 20)? as u64)?;
    if !(1..=32768).contains(&count) || count * 1024 != total { return None; }
    let mut lengths = t.get(24..)?.iter();
    let audio = payload?;
    // Skip the four-byte edit count. It is a revision counter, not a flag.
    let mut remaining = audio.len().checked_sub(4)?;
    let mut offset = (audio.as_ptr() as usize).checked_sub(bytes.as_ptr() as usize)? + 4;
    let mut packets = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let mut size = 0usize;
        for index in 0..3 {
            let byte = *lengths.next()?;
            if (index == 0 && byte == 128) || (index == 2 && byte & 128 != 0) { return None; }
            size = (size << 7) | (byte & 127) as usize;
            if size > 65535 { return None; }
            if byte & 128 == 0 { break; }
        }
        if size == 0 { return None; }
        remaining = remaining.checked_sub(size)?;
        packets.push((offset as u64, size as u32));
        offset += size;
    }
    if remaining != 0 || lengths.next().is_some() { return None; }
    let info = MusicInfo { format: CompressedFormat::Aac, rate: rate as u32, channels, pcm_bytes: total * channels as u64 * 2 };
    let config = symphonia_formats::audio_specific_config(cookie?)?;
    let freq = match info.rate { 48000 => 3, 44100 => 4, 32000 => 5, 22050 => 7, _ => return None };
    let expected = (2u16 << 11) | (freq << 7) | ((channels as u16) << 3);
    if config != expected.to_be_bytes() { return None; }
    let decoder = PacketStreamDecoder::new_aac(info.rate, channels, cookie)?;
    Some((info, MusicStream {
        skip_bytes: 0,
        decoder: MusicDecoder::Aac(decoder), packets, pcm: Vec::new(), source: Vec::new(), next: 0, failed: false,
    }))
}

/// Guess a file's type (`AudioFileTypeID`) from its first bytes.
fn sniff_file_type(bytes: &[u8]) -> Option<[u8; 4]> {
    let at = |offset: usize, magic: &[u8]| bytes.get(offset..offset + magic.len()) == Some(magic);
    if at(0, b"RIFF") && at(8, b"WAVE") {
        Some(*b"WAVE")
    } else if at(0, b"caff") {
        Some(*b"caff")
    } else if at(0, b"FORM") && at(8, b"AIFC") {
        Some(*b"AIFC")
    } else if at(0, b"FORM") {
        Some(*b"AIFF")
    } else if at(4, b"ftyp") {
        Some(*b"m4af")
    } else if at(0, b"ID3") || (bytes.len() >= 2 && bytes[0] == 0xff && bytes[1] & 0xe0 == 0xe0) {
        // ADTS AAC also starts with 0xfff, but layer bits 00 mean it's not MP3.
        if bytes[1] & 0x06 == 0 && !at(0, b"ID3") {
            Some(*b"adts")
        } else {
            Some(*b"MPG3")
        }
    } else {
        None
    }
}

/// Compact format evidence for a file which none of the decoders accepted.
/// This deliberately reports only container metadata, never sample contents.
fn failed_audio_format_description(bytes: &[u8]) -> String {
    if bytes.get(..4) == Some(b"RIFF") && bytes.get(8..12) == Some(b"WAVE") {
        let mut pos = 12usize;
        while pos.checked_add(8).is_some_and(|end| end <= bytes.len()) {
            let size = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
            let start = pos + 8;
            let Some(end) = start.checked_add(size) else {
                break;
            };
            if &bytes[pos..pos + 4] == b"fmt " && end <= bytes.len() && size >= 16 {
                let u16_at = |offset| {
                    u16::from_le_bytes(bytes[start + offset..start + offset + 2].try_into().unwrap())
                };
                let u32_at = |offset| {
                    u32::from_le_bytes(bytes[start + offset..start + offset + 4].try_into().unwrap())
                };
                return format!(
                    "RIFF/WAVE tag={:#06x} channels={} rate={} block-align={} bits={} bytes={}",
                    u16_at(0),
                    u16_at(2),
                    u32_at(4),
                    u16_at(12),
                    u16_at(14),
                    bytes.len()
                );
            }
            let Some(next) = end.checked_add(size & 1) else {
                break;
            };
            pos = next;
        }
        return format!("RIFF/WAVE without a valid fmt chunk; bytes={}", bytes.len());
    }

    if bytes.get(..4) == Some(b"FORM") && bytes.get(8..12) == Some(b"AIFC") {
        let mut pos = 12usize;
        while pos.checked_add(8).is_some_and(|end| end <= bytes.len()) {
            let size = u32::from_be_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
            let start = pos + 8;
            let Some(end) = start.checked_add(size) else {
                break;
            };
            if &bytes[pos..pos + 4] == b"COMM" && end <= bytes.len() && size >= 22 {
                let channels = u16::from_be_bytes(bytes[start..start + 2].try_into().unwrap());
                let frames = u32::from_be_bytes(bytes[start + 2..start + 6].try_into().unwrap());
                let bits = u16::from_be_bytes(bytes[start + 6..start + 8].try_into().unwrap());
                let compression = &bytes[start + 18..start + 22];
                return format!(
                    "AIFC compression={} channels={} frames={} bits={} bytes={}",
                    String::from_utf8_lossy(compression), channels, frames, bits, bytes.len()
                );
            }
            pos = end.saturating_add(size & 1);
        }
        return format!("AIFC without a valid COMM chunk; bytes={}", bytes.len());
    }

    let magic = bytes
        .iter()
        .take(12)
        .map(|byte| format!("{byte:02x}"))
        .collect::<Vec<_>>()
        .join("");
    format!("unrecognized/unsupported container magic={magic} bytes={}", bytes.len())
}

fn wav_to_pcm16<R: std::io::Read>(
    reader: hound::WavReader<R>,
) -> Result<symphonia_formats::SymphoniaDecodedToPcm, AudioFileOpenError> {
    let spec = reader.spec();
    let samples: Result<Vec<i16>, _> = match spec.sample_format {
        hound::SampleFormat::Float => reader
            .into_samples::<f32>()
            .map(|s| s.map(|s| (s.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16))
            .collect(),
        hound::SampleFormat::Int => {
            let shift = spec.bits_per_sample.saturating_sub(16);
            reader
                .into_samples::<i32>()
                .map(|s| s.map(|s| (s >> shift) as i16))
                .collect()
        }
    };
    let samples = samples.map_err(|_| AudioFileOpenError::FileDecodeError)?;
    Ok(symphonia_formats::SymphoniaDecodedToPcm {
        bytes: samples.iter().flat_map(|s| s.to_le_bytes()).collect(),
        sample_rate: spec.sample_rate,
        channels: spec.channels.into(),
        compressed_format: None,
    })
}

/// Decode ordinary integer PCM from a RIFF/WAVE file whose chunk layout is
/// legal but rejected by the stricter `hound` reader. Old iPhone games often
/// shipped assets made by permissive desktop tools, and Audio File Services
/// accepted chunks in an order that some modern readers do not.
///
/// This fallback deliberately supports only uncompressed 8- and 16-bit PCM.
/// It validates the format and frame size, ignores unknown bounded chunks and
/// never guesses a compressed codec.
fn riff_pcm_to_pcm16(bytes: &[u8]) -> Option<symphonia_formats::SymphoniaDecodedToPcm> {
    if bytes.get(..4)? != b"RIFF" || bytes.get(8..12)? != b"WAVE" {
        return None;
    }

    let mut format = None;
    let mut data = None;
    let mut pos = 12usize;
    while pos.checked_add(8)? <= bytes.len() {
        let chunk_type = bytes.get(pos..pos + 4)?;
        let declared_size =
            u32::from_le_bytes(bytes.get(pos + 4..pos + 8)?.try_into().ok()?) as usize;
        let start = pos + 8;
        let declared_end = start.checked_add(declared_size)?;

        if chunk_type == b"data" {
            // Some historical encoders left a stale data length in an
            // otherwise usable file. Audio File Services consumed the full
            // frames available at EOF, so do the same bounded clamping here.
            data = Some(bytes.get(start..declared_end.min(bytes.len()))?);
        } else {
            let chunk = bytes.get(start..declared_end)?;
            if chunk_type == b"fmt " && chunk.len() >= 16 {
                let u16_at = |offset| {
                    Some(u16::from_le_bytes(
                        chunk.get(offset..offset + 2)?.try_into().ok()?,
                    ))
                };
                let u32_at = |offset| {
                    Some(u32::from_le_bytes(
                        chunk.get(offset..offset + 4)?.try_into().ok()?,
                    ))
                };
                format = Some((
                    u16_at(0)?,
                    u16_at(2)?,
                    u32_at(4)?,
                    u16_at(12)?,
                    u16_at(14)?,
                ));
            }
        }

        if declared_end >= bytes.len() {
            break;
        }
        pos = declared_end.checked_add(declared_size & 1)?;
    }

    let (format_tag, channels, sample_rate, block_align, bits_per_sample) = format?;
    if format_tag != 1 || channels == 0 || sample_rate == 0 || !matches!(bits_per_sample, 8 | 16)
    {
        return None;
    }
    let expected_block_align = channels.checked_mul(bits_per_sample / 8)?;
    if block_align != expected_block_align || block_align == 0 {
        return None;
    }

    let data = data?;
    let complete_len = data.len() - data.len() % usize::from(block_align);
    let data = &data[..complete_len];
    let pcm16 = match bits_per_sample {
        8 => data
            .iter()
            .flat_map(|&sample| ((i16::from(sample) - 128) << 8).to_le_bytes())
            .collect(),
        16 => data.to_vec(),
        _ => unreachable!(),
    };
    Some(symphonia_formats::SymphoniaDecodedToPcm {
        bytes: pcm16,
        sample_rate,
        channels: channels.into(),
        compressed_format: None,
    })
}

/// Symphonia can't read 8-bit linear PCM in CAF files, so convert it to
/// 16-bit here. CAF's integer samples are always signed.
fn caf_pcm8_to_pcm16(bytes: &[u8]) -> Option<symphonia_formats::SymphoniaDecodedToPcm> {
    let u32_at = |at: usize| Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    if bytes.get(..4)? != b"caff" {
        return None;
    }
    let mut desc = None;
    let mut pos = 8;
    while pos + 12 <= bytes.len() {
        let chunk_type = &bytes[pos..pos + 4];
        let size = i64::from_be_bytes(bytes[pos + 4..pos + 12].try_into().unwrap());
        let start = pos + 12;
        // A size of -1 means the chunk (always data) runs to the end.
        let end = if size < 0 {
            bytes.len()
        } else {
            start.checked_add(size.try_into().ok()?)?.min(bytes.len())
        };
        match chunk_type {
            b"desc" => {
                let rate = f64::from_bits(u64::from_be_bytes(
                    bytes.get(start..start + 8)?.try_into().ok()?,
                ));
                let format_id = bytes.get(start + 8..start + 12)?;
                let is_float = u32_at(start + 12)? & 1 != 0;
                let channels = u32_at(start + 24)?;
                let bits = u32_at(start + 28)?;
                if format_id != b"lpcm" || is_float || bits != 8 || channels == 0 {
                    return None;
                }
                desc = Some((rate, channels));
            }
            b"data" => {
                let (rate, channels) = desc?;
                // Skip the edit count.
                let samples = bytes.get(start + 4..end)?;
                return Some(symphonia_formats::SymphoniaDecodedToPcm {
                    bytes: samples
                        .iter()
                        .flat_map(|&s| (i16::from(s as i8) << 8).to_le_bytes())
                        .collect(),
                    sample_rate: rate as u32,
                    channels,
                    compressed_format: None,
                });
            }
            _ => (),
        }
        pos = end;
    }
    None
}

/// Reads linear PCM in AIFF files as 16-bit. Symphonia isn't used as it
/// rejects files iOS plays, such as ones whose SSND chunk is shorter than
/// COMM's frame count says (UConnect's sounds): the frames are read to the
/// end of the file here instead.
fn aiff_to_pcm16(bytes: &[u8]) -> Option<symphonia_formats::SymphoniaDecodedToPcm> {
    let u32_at = |at: usize| Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    let form_type = bytes.get(8..12)?;
    if bytes.get(..4)? != b"FORM" || (form_type != b"AIFF" && form_type != b"AIFC") {
        return None;
    }
    let is_aifc = form_type == b"AIFC";
    let (mut comm, mut data_range) = (None, None);
    let mut pos = 12;
    while pos + 8 <= bytes.len() {
        let start = pos + 8;
        let size = usize::try_from(u32_at(pos + 4)?).ok()?;
        let end = start.checked_add(size)?;
        if end > bytes.len() {
            return None;
        }
        match &bytes[pos..pos + 4] {
            b"COMM" => {
                let channels = u16::from_be_bytes(bytes.get(start..start + 2)?.try_into().ok()?);
                let frames = u32_at(start + 2)?;
                let bits = u16::from_be_bytes(bytes.get(start + 6..start + 8)?.try_into().ok()?);
                // 80-bit extended float: 15-bit exponent, 64-bit mantissa.
                let exp = u16::from_be_bytes(bytes.get(start + 8..start + 10)?.try_into().ok()?);
                let mantissa =
                    u64::from_be_bytes(bytes.get(start + 10..start + 18)?.try_into().ok()?);
                let shift = (16383 + 63u32).checked_sub(u32::from(exp & 0x7fff))?;
                let rate = mantissa.checked_shr(shift)?;
                if channels == 0 || bits > 32 {
                    return None;
                }
                let compression = if is_aifc {
                    match bytes.get(start + 18..start + 22)? {
                        b"NONE" | b"twos" => *b"twos",
                        b"sowt" => *b"sowt",
                        b"ima4" => *b"ima4",
                        _ => return None,
                    }
                } else {
                    *b"twos"
                };
                if bits == 0 && compression != *b"ima4" {
                    return None;
                }
                comm = Some((channels, frames, bits, rate, compression));
            }
            b"SSND" => {
                let data_start = start
                    .checked_add(8)?
                    .checked_add(usize::try_from(u32_at(start)?).ok()?)?;
                if data_start > end {
                    return None;
                }
                data_range = Some(data_start..end);
            }
            _ => (),
        }
        // Chunks are padded to an even size.
        pos = end.checked_add(size & 1)?;
    }
    let (channels, frames, bits, rate, compression) = comm?;
    let samples = bytes.get(data_range?)?;
    if compression == *b"ima4" {
        if !matches!(bits, 0 | 16) {
            return None;
        }
        let channels_usize = usize::from(channels);
        let packet_group_bytes = 34usize.checked_mul(channels_usize)?;
        let packet_groups = samples.len() / packet_group_bytes;
        let available_frames = packet_groups.checked_mul(64)?;
        // Apple IMA4 AIFC often reports packet groups, not PCM frames.
        // Infer that convention only for an exact whole-payload match.
        // Other encoders use the decoded count, including a short tail.
        let declared = usize::try_from(frames).ok()?;
        let packet_count = declared == packet_groups && samples.len() % packet_group_bytes == 0;
        if bits == 0 && (!packet_count || packet_groups == 0) {
            return None;
        }
        let frame_count = if packet_count {
            available_frames
        } else {
            declared.min(available_frames)
        };
        let mut pcm = Vec::with_capacity(frame_count.checked_mul(channels_usize)?.checked_mul(2)?);
        #[cfg(windows)]
        if crate::phase1::automated() {
            static SEEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            if SEEN.fetch_add(1,std::sync::atomic::Ordering::Relaxed) < 20 {
                log!("ima28 channels={channels} bits={bits} packets={packet_groups} declared={declared} frames={frame_count} rate={rate}");
            }
        }
        let mut written_frames = 0usize;
        for packet_group in samples.chunks_exact(packet_group_bytes) {
            if written_frames >= frame_count {
                break;
            }
            let decoded: Vec<[i16; 64]> = packet_group
                .chunks_exact(34)
                .map(|packet| decode_ima4(packet.try_into().unwrap()))
                .collect();
            let frames_here = (frame_count - written_frames).min(64);
            for frame in 0..frames_here {
                for channel in &decoded {
                    pcm.extend_from_slice(&channel[frame].to_le_bytes());
                }
            }
            written_frames += frames_here;
        }
        return Some(symphonia_formats::SymphoniaDecodedToPcm {
            bytes: pcm,
            sample_rate: rate.try_into().ok()?,
            channels: channels.into(),
            compressed_format: None,
        });
    }
    let width = usize::from(bits).div_ceil(8);
    let len = usize::try_from(frames).ok()? * usize::from(channels) * width;
    let samples = &samples[..len.min(samples.len() / width * width)];
    let little_endian = compression == *b"sowt";
    Some(symphonia_formats::SymphoniaDecodedToPcm {
        // Samples are signed and big-endian: keep the top 16 bits.
        bytes: samples
            .chunks(width)
            .flat_map(|s| {
                if little_endian {
                    [s[0], s.get(1).copied().unwrap_or(0)]
                } else {
                    [s.get(1).copied().unwrap_or(0), s[0]]
                }
            })
            .collect(),
        sample_rate: rate.try_into().ok()?,
        channels: channels.into(),
        compressed_format: None,
    })
}

impl AudioFile {
    // AudioFile clients commonly open an entire soundtrack just for metadata.
    // Leave eager sound effects and unrecognized streams on their existing path.
    pub fn open_for_packets(path: &GuestPath, fs: &Fs) -> Result<Self, AudioFileOpenError> {
        Self::open_inner(path, fs, true)
    }

    // Direct AudioFile clients can supply their own IMA decoder. Preserve
    // the encoded packet boundaries, including the final padding packet.
    pub fn open_native_packets(path: &GuestPath, fs: &Fs) -> Result<Self, AudioFileOpenError> {
        let bytes = fs.read(path).map_err(|_| AudioFileOpenError::FileReadError)?;
        if let Some(inner) = Self::ima_packets(&bytes) {
            return Ok(Self(inner, Some(*b"caff")));
        }
        Self::from_packet_source(bytes)
    }

    fn ima_packets(bytes: &[u8]) -> Option<AudioFileInner> {
        if bytes.get(..8)? != b"caff\0\x01\0\0" || bytes.get(28..32)? != b"ima4" { return None; }
        let mut rest = &bytes[8..];
        let (mut desc, mut payload, mut table) = (None, None, None);
        while !rest.is_empty() {
            let len = usize::try_from(u64::from_be_bytes(rest.get(4..12)?.try_into().ok()?)).ok()?;
            let chunk = rest.get(12..)?.get(..len)?;
            match &rest[..4] {
                b"desc" => { if desc.replace(chunk).is_some() { return None; } }
                b"data" => { if payload.replace(chunk.get(4..)?).is_some() { return None; } }
                b"pakt" => { if table.replace(chunk).is_some() { return None; } }
                _ => {}
            }
            rest = &rest[12+len..];
        }
        let d = desc?;
        if d.len()!=32 || &d[8..12]!=b"ima4" { return None; }
        let rate = f64::from_be_bytes(d[..8].try_into().ok()?);
        let channels = u32::from_be_bytes(d[24..28].try_into().ok()?);
        if !matches!(channels, 1|2) || !(1.0..=384000.0).contains(&rate)
            || d[12..16]!=[0;4] || d[16..20]!=(34*channels).to_be_bytes()
            || d[20..24]!=64u32.to_be_bytes() || d[28..]!=[0;4] { return None; }
        let data = payload?;
        let size = 34*channels as usize;
        if data.is_empty() || data.len()%size != 0 { return None; }
        let frames = (data.len()/size) as u64 * 64;
        let valid = if let Some(t) = table {
            if t.len()!=24 || t[16..20]!=[0;4] { return None; }
            let n = u64::from_be_bytes(t[8..16].try_into().ok()?);
            let tail = u32::from_be_bytes(t[20..24].try_into().ok()?);
            if n.checked_add(u64::from(tail))? != frames { return None; }
            n
        } else { frames };
        Some(AudioFileInner::Ima4 { data:data.to_vec(), rate, channels, valid })
    }

    pub fn valid_frames(&self) -> u64 {
        match self.0 {
            AudioFileInner::Ima4 { valid, .. } => valid,
            _ => self.packet_count(),
        }
    }

    pub fn from_packet_source(bytes: Vec<u8>) -> Result<Self, AudioFileOpenError> {
        if let Some((info, mut stream)) = symphonia_formats::m4a_stream(&bytes) {
            if stream.fill(1, info).is_ok() {
                return Ok(Self(AudioFileInner::PendingMusic { stream: Box::new(stream), info }, Some(*b"m4af")));
            }
        }
        if let Some((info, mut stream)) = pending_caf(&bytes).or_else(|| pending_mp3(&bytes)) {
            let file_type = if info.format == CompressedFormat::Aac { Some(*b"caff") } else { sniff_file_type(&bytes) };
            stream.source = bytes;
            if stream.fill(1, info).is_ok() {
                return Ok(Self(AudioFileInner::PendingMusic { stream: Box::new(stream), info }, file_type));
            }
            return Self::read_from_vec(stream.source);
        }
        Self::read_from_vec(bytes)
    }

    pub fn open_for_reading<P: AsRef<GuestPath>>(
        path: P,
        fs: &Fs,
    ) -> Result<Self, AudioFileOpenError> {
        Self::open_inner(path.as_ref(), fs, false)
    }

    fn open_inner(path: &GuestPath, fs: &Fs, packets: bool) -> Result<Self, AudioFileOpenError> {
        // TODO: it would be better not to load the whole file at once
        let Ok(bytes) = fs.read(path) else {
            // TODO: Handle other FS related errors?
            return Err(AudioFileOpenError::FileReadError);
        };

        let format_description = failed_audio_format_description(&bytes);
        let open = if packets { Self::from_packet_source } else { Self::read_from_vec };
        match open(bytes) {
            Ok(audio_file) => Ok(audio_file),
            Err(error) => {
                log!(
                    "Could not decode audio file at path {:?}: {:?}; {}.",
                    path,
                    error,
                    format_description
                );
                Err(AudioFileOpenError::FileReadError)
            }
        }
    }

    pub fn read_from_vec(bytes: Vec<u8>) -> Result<Self, AudioFileOpenError> {
        let file_type = sniff_file_type(&bytes);
        Self::read_from_vec_inner(bytes).map(|inner| AudioFile(inner, file_type))
    }

    fn read_from_vec_inner(bytes: Vec<u8>) -> Result<AudioFileInner, AudioFileOpenError> {
        if let Ok(reader) = hound::WavReader::new(Cursor::new(&bytes)) {
            let spec = reader.spec();
            if spec.sample_format == hound::SampleFormat::Int
                && matches!(spec.bits_per_sample, 8 | 16)
            {
                // Hound accepts some stale data lengths at open, then fails
                // halfway through the first read. Use the same complete-frame
                // fallback as rejected headers only for a proven short payload.
                let declared = u64::from(reader.len()) * u64::from(spec.bits_per_sample / 8);
                let start = reader.into_inner().position();
                if declared > (bytes.len() as u64).saturating_sub(start) {
                    return riff_pcm_to_pcm16(&bytes)
                        .map(AudioFileInner::Symphonia)
                        .ok_or(AudioFileOpenError::FileDecodeError);
                }
                // Packed unsigned 8-bit and signed little-endian 16-bit PCM
                // are already in guest order. Keep only the declared payload
                // accessible, excluding any metadata after the data chunk.
                let start = start as usize;
                let mut data = bytes;
                data.truncate(start + declared as usize);
                Ok(AudioFileInner::Wave { spec, data, start })
            } else {
                // Other sample formats are converted to 16-bit up front.
                Ok(AudioFileInner::Symphonia(wav_to_pcm16(reader)?))
            }
        // TODO: Real MP3/MP4/Non-linear PCM container handling. Currently we
        // are immediately decoding the entire file to PCM and acting as if
        // it's a PCM file, simply because because this is easier. Full MP3
        // support would require a lot of changes in Audio Toolbox.
        } else if let Some(pcm) = riff_pcm_to_pcm16(&bytes) {
            Ok(AudioFileInner::Symphonia(pcm))
        } else if let Some(pcm) = aiff_to_pcm16(&bytes) {
            Ok(AudioFileInner::Symphonia(pcm))
        } else if let Some(pcm) = caf_pcm8_to_pcm16(&bytes) {
            Ok(AudioFileInner::Symphonia(pcm))
        } else if let Ok(pcm) = symphonia_formats::decode_symphonia_to_pcm(Cursor::new(bytes)) {
            Ok(AudioFileInner::Symphonia(pcm))
        } else {
            Err(AudioFileOpenError::FileDecodeError)
        }
    }

    pub fn audio_description(&self) -> AudioDescription {
        match self.0 {
            AudioFileInner::Ima4 { rate, channels, .. } => AudioDescription {
                sample_rate: rate, format: AudioFormat::AppleIma4, bytes_per_packet: 34*channels,
                frames_per_packet: 64, channels_per_frame: channels, bits_per_channel: 0,
            },
            AudioFileInner::PendingMusic { info, .. } => AudioDescription {
                sample_rate: info.rate.into(),
                format: AudioFormat::LinearPcm { is_float: false, is_little_endian: true },
                bytes_per_packet: info.channels * 2,
                frames_per_packet: 1,
                channels_per_frame: info.channels,
                bits_per_channel: 16,
            },
            AudioFileInner::Wave { spec, .. } => {
                let hound::WavSpec {
                    channels,
                    sample_rate,
                    bits_per_sample,
                    sample_format,
                } = spec;
                // Other formats were converted in read_from_vec().
                assert!(matches!(bits_per_sample, 8 | 16));
                assert!(sample_format == hound::SampleFormat::Int);

                AudioDescription {
                    sample_rate: sample_rate.into(),
                    format: AudioFormat::LinearPcm {
                        is_float: false,
                        is_little_endian: true,
                    },
                    bytes_per_packet: u32::from(channels * bits_per_sample / 8),
                    frames_per_packet: 1,
                    channels_per_frame: channels.into(),
                    bits_per_channel: bits_per_sample as u32,
                }
            }
            AudioFileInner::Symphonia(symphonia_formats::SymphoniaDecodedToPcm {
                sample_rate,
                channels,
                ..
            }) => AudioDescription {
                sample_rate: f64::from(sample_rate),
                format: AudioFormat::LinearPcm {
                    is_float: false,
                    is_little_endian: true,
                },
                bytes_per_packet: channels * 2,
                frames_per_packet: 1,
                channels_per_frame: channels,
                bits_per_channel: 16,
            },
        }
    }

    /// The file type as a FourCC (`AudioFileTypeID`), if known.
    pub fn file_type(&self) -> Option<[u8; 4]> {
        self.1
    }

    /// The compressed format the file was decoded from, if any.
    pub fn compressed_format(&self) -> Option<CompressedFormat> {
        match self.0 {
            AudioFileInner::PendingMusic { info, .. } => Some(info.format),
            AudioFileInner::Wave { .. } => None,
            AudioFileInner::Ima4 { .. } => None,
            AudioFileInner::Symphonia(ref pcm) => pcm.compressed_format,
        }
    }

    /// For a file decoded from a compressed format: the size of a packet as
    /// apps see it (see [CompressedFormat]). The last packet may be shorter.
    pub fn compressed_packet_size(&self) -> Option<u32> {
        let format = self.compressed_format()?;
        let AudioDescription {
            bytes_per_packet, ..
        } = self.audio_description();
        Some(format.frames_per_packet() * bytes_per_packet)
    }

    /// For a file decoded from a compressed format: the number of packets as
    /// apps see them (see [CompressedFormat]).
    pub fn compressed_packet_count(&self) -> Option<u64> {
        let packet_size = u64::from(self.compressed_packet_size()?);
        Some(self.byte_count().div_ceil(packet_size))
    }

    /// For a file decoded from a compressed format: the byte offsets and sizes
    /// of up to `max_packets` packets from `start_packet`, stopping before the
    /// total size would exceed `max_bytes`, if given.
    pub fn compressed_packets(
        &self,
        start_packet: u64,
        max_packets: u32,
        max_bytes: Option<u32>,
    ) -> Vec<(u64, u32)> {
        let packet_size = self.compressed_packet_size().unwrap();
        let byte_count = self.byte_count();
        let mut packets = Vec::new();
        let mut total: u32 = 0;
        for i in 0..u64::from(max_packets) {
            let offset = (start_packet + i) * u64::from(packet_size);
            if offset >= byte_count {
                break;
            }
            let size = u64::from(packet_size).min(byte_count - offset) as u32;
            if max_bytes.is_some_and(|max_bytes| total + size > max_bytes) {
                break;
            }
            packets.push((offset, size));
            total += size;
        }
        packets
    }

    pub fn byte_count(&self) -> u64 {
        match self.0 {
            AudioFileInner::PendingMusic { info, .. } => info.pcm_bytes,
            AudioFileInner::Ima4 { ref data, .. } => data.len() as u64,
            AudioFileInner::Wave { ref data, start, .. } => (data.len() - start) as u64,
            AudioFileInner::Symphonia(symphonia_formats::SymphoniaDecodedToPcm {
                ref bytes,
                ..
            }) => bytes.len() as u64,
        }
    }

    pub fn packet_count(&self) -> u64 {
        match self.0 {
            AudioFileInner::PendingMusic { .. }
            | AudioFileInner::Wave { .. }
            | AudioFileInner::Ima4 { .. }
            | AudioFileInner::Symphonia(symphonia_formats::SymphoniaDecodedToPcm { .. }) => {
                // never variable-size
                self.byte_count() / u64::from(self.packet_size_fixed())
            }
        }
    }

    /// Returns the packet size if this audio format has a constant packet size,
    /// panics if not.
    pub fn packet_size_fixed(&self) -> u32 {
        let AudioDescription {
            bytes_per_packet, ..
        } = self.audio_description();
        assert!(bytes_per_packet != 0);
        bytes_per_packet
    }

    pub fn packet_size_upper_bound(&self) -> u32 {
        self.packet_size_fixed() // variable size not implemented
    }

    /// Read `buffer.len()` bytes of audio data from byte offset `offset`.
    /// Returns the number of bytes read.
    pub fn read_bytes(&mut self, offset: u64, buffer: &mut [u8]) -> Result<usize, ()> {
        if buffer.is_empty() || offset >= self.byte_count() { return Ok(0); }
        let bytes = match &mut self.0 {
            AudioFileInner::PendingMusic { stream, info } => {
                let end = offset.saturating_add(buffer.len() as u64).min(info.pcm_bytes);
                stream.fill(end as usize, *info)?;
                stream.pcm.as_slice()
            }
            AudioFileInner::Wave { data, start, .. } => &data[*start..],
            AudioFileInner::Ima4 { data, .. } => data.as_slice(),
            AudioFileInner::Symphonia(pcm) => pcm.bytes.as_slice(),
        };
        if offset >= bytes.len() as u64 {
            return Ok(0);
        }
        let available = &bytes[offset as usize..];
        let count = available.len().min(buffer.len());
        buffer[..count].copy_from_slice(&available[..count]);
        Ok(count)
    }

    pub fn estimated_duration(&self) -> f64 {
        let AudioDescription {
            sample_rate,
            bytes_per_packet,
            frames_per_packet,
            ..
        } = self.audio_description();
        assert!(bytes_per_packet != 0); // TODO
        self.byte_count() as f64 * frames_per_packet as f64
            / (bytes_per_packet as f64 * sample_rate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_ima_packet_reads_preserve_stride_and_tail() {
        let mut bytes = b"caff\0\x01\0\0desc".to_vec();
        bytes.extend(32u64.to_be_bytes());
        bytes.extend(22050f64.to_be_bytes());
        bytes.extend(b"ima4");
        for v in [0u32,34,64,1,0] { bytes.extend(v.to_be_bytes()); }
        bytes.extend(b"pakt");
        for v in [24u64,0,123,5] { bytes.extend(v.to_be_bytes()); }
        bytes.extend(b"data");
        bytes.extend(72u64.to_be_bytes());
        bytes.extend([0;4]);
        bytes.extend(0u8..68);
        let mut audio = AudioFile(AudioFile::ima_packets(&bytes).unwrap(),Some(*b"caff"));
        assert_eq!(audio.packet_count(),2);
        assert_eq!(audio.valid_frames(),123);
        let mut buf = [0;40];
        assert_eq!(audio.read_bytes(34,&mut buf),Ok(34));
        assert_eq!((buf[0],buf[33],buf[34]),(34,67,0));
        bytes.pop();
        assert!(AudioFile::ima_packets(&bytes).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn phase33_deferred_m4a_matches_eager_pcm_and_packet_counts() {
        use std::io::Read;
        use sha2::{Digest, Sha256};
        let root = std::path::Path::new("C:/Users/booki/Documents/Codex/iDared-IPAs/Full Library");
        for (file, name, hash) in [
            ("NyxQuest 1.02.ipa","Payload/NyxQuest_IPHONE.app/content2/Musics/Track4.m4a","74e0aca5b032fc171444b5491dc1cb5e02a09fde1c47cdee9d9493e392ae042c"),
            ("Catacombs - Below IOS 7.ipa","Payload/Catacombs.app/Medieval-DarkHymn.m4a","18d5664812bf7fdc3e99bb4b29a52711ef13a62c9acd7ca840e5cfc8d5cbb9e5"),
            ("NinJump (2010).ipa","Payload/NinJump.app/music/shared/main.m4a","74cbb194044104dd58370395ae00bde6723f9d3752c22e58142bda37dcfce8fa"),
        ] {
            if !root.join(file).is_file() { continue; }
            let mut archive = zip::ZipArchive::new(std::fs::File::open(root.join(file)).unwrap()).unwrap();
            let mut bytes = Vec::new();
            archive.by_name(name).unwrap().read_to_end(&mut bytes).unwrap();
            assert_eq!(format!("{:x}", Sha256::digest(&bytes)), hash);
            assert!(symphonia_formats::m4a_stream(&bytes).is_some(), "{name}");
            assert!(symphonia_formats::m4a_stream(&bytes[..bytes.len()/2]).is_none());
            let mut eager = AudioFile::read_from_vec(bytes.clone()).unwrap();
            let mut lazy = AudioFile::from_packet_source(bytes).unwrap();
            let AudioFileInner::PendingMusic { stream, .. } = &lazy.0 else { panic!("{name}") };
            assert_eq!(stream.next, 1);
            for offset in [8192, 3, 4097] {
                let mut a = [0; 33];
                let mut b = [0; 33];
                assert_eq!(lazy.read_bytes(offset, &mut a), eager.read_bytes(offset, &mut b));
                assert_eq!(a, b);
            }
            assert_eq!(lazy.byte_count(), eager.byte_count(), "{name}");
            assert_eq!(lazy.compressed_packet_count(), eager.compressed_packet_count());
            assert_eq!(lazy.estimated_duration(), eager.estimated_duration());
            let mut a = vec![0; 8191];
            let mut b = vec![0; 8191];
            assert_eq!(lazy.read_bytes(lazy.byte_count(), &mut a), Ok(0));
            assert!(matches!(lazy.0, AudioFileInner::PendingMusic { .. }));
            for offset in (0..eager.byte_count()).step_by(8191) {
                let count = eager.read_bytes(offset, &mut a).unwrap();
                assert_eq!(lazy.read_bytes(offset, &mut b), Ok(count), "{name}");
                assert_eq!(a[..count], b[..count]);
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn phase28_deferred_mp3_matches_eager_pcm_and_packet_counts() {
        use std::io::Read;
        use sha2::{Digest, Sha256};
        let root = std::path::Path::new("C:/Users/booki/Documents/Codex/iDared-IPAs/Full Library");
        for (file, name, hash) in [
            ("Gravity Guy - Below IOS 7.ipa","Payload/GSwitch.app/gs_menuMusic.mp3","52e966d871a2879197199b693dbe32c6c99047fdd59f24ce4c85a80bacedcc00"),
            ("Gravity Guy - Below IOS 7.ipa","Payload/GSwitch.app/gs_ingameMusic.mp3","042263f110c13e35238f6396f08d3fd0439844a317b8b73ec0f5f6d1ce46500e"),
            ("8bitninja-v1.2-(CaferiusArch-Clutch-1.3.2).ipa","Payload/8bitninja.app/music_mp3/music.mp3","ffd8a39bf7bd5dd7bf147fe12cf8397abd8cfadad6e4c7fb3857908e6cdfc0c7"),
        ] {
            if !root.join(file).is_file() { continue; }
            let mut archive = zip::ZipArchive::new(std::fs::File::open(root.join(file)).unwrap()).unwrap();
            let mut bytes = Vec::new();
            archive.by_name(name).unwrap().read_to_end(&mut bytes).unwrap();
            assert_eq!(format!("{:x}", Sha256::digest(&bytes)), hash);
            assert!(pending_mp3(&bytes).is_some(), "{name}");
            assert!(pending_mp3(&bytes[..bytes.len()-1]).is_none());
            let mut eager = AudioFile::read_from_vec(bytes.clone()).unwrap();
            let mut lazy = AudioFile::from_packet_source(bytes).unwrap();
            let AudioFileInner::PendingMusic { stream, .. } = &lazy.0 else { panic!("{name}") };
            assert_eq!(stream.next, 1);
            for offset in [8192, 3, 4097] {
                let mut a = [0; 33];
                let mut b = [0; 33];
                assert_eq!(lazy.read_bytes(offset, &mut a), eager.read_bytes(offset, &mut b));
                assert_eq!(a, b);
            }
            assert_eq!(lazy.byte_count(), eager.byte_count(), "{name}");
            assert_eq!(lazy.compressed_packet_count(), eager.compressed_packet_count());
            assert_eq!(lazy.estimated_duration(), eager.estimated_duration());
            let mut a = vec![0; 8191];
            let mut b = vec![0; 8191];
            assert_eq!(lazy.read_bytes(lazy.byte_count(), &mut a), Ok(0));
            assert!(matches!(lazy.0, AudioFileInner::PendingMusic { .. }));
            for offset in (0..eager.byte_count()).step_by(8191) {
                let count = eager.read_bytes(offset, &mut a).unwrap();
                assert_eq!(lazy.read_bytes(offset, &mut b), Ok(count), "{name}");
                assert_eq!(a[..count], b[..count]);
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn phase28_deferred_caf_matches_eager_pcm_and_packet_counts() {
        use std::io::Read;
        use sha2::{Digest, Sha256};
        let root = std::path::Path::new("C:/Users/booki/Documents/Codex/iDared-IPAs/Full Library");
        for (file, name, hash) in [
            ("Solomons Boneyard - Below IOS 7.ipa", "Payload/SB.app/music/menu.caf", "ea8c8d382ef2d1e00849cf47c76e9f529b1f811c5e5f9127d904331104c13b78"),
            ("Robot Wants Kitty.ipa", "Payload/RwK.app/music/gameplay3.caf", "9c9e1f5b7ed7c90f0d4f8b88df733524dac2d2efddcaf96df07b455ce1e304c2"),
            ("Zuma HD-(com.popcap.ios.ZumaHD)-1.1-(iOS_3.2)-5e12609e18446fe76f75891dfadc09d7.ipa", "Payload/ZumaHD.app/music/MUSIC_WON4.caf", "1b3c28c6c031b539f22f935449e26bd7988fed18ed39770bbe92765e30dd9725"),
            ("com.limbicsoftware.towermadness_1.20_ios-4.3_madness_432474c3.ipa", "Payload/Madness.app/menu.caf", "99f5018b7e3fc8b531466aa7459ff38fefbfc5c7777fbaae82faab1a81c2bf1b"),
        ] {
            if !root.join(file).is_file() { continue; }
            let mut archive = zip::ZipArchive::new(std::fs::File::open(root.join(file)).unwrap()).unwrap();
            let mut bytes = Vec::new();
            archive.by_name(name).unwrap().read_to_end(&mut bytes).unwrap();
            assert_eq!(format!("{:x}", Sha256::digest(&bytes)), hash);
            assert!(pending_caf(&bytes[..bytes.len()-1]).is_none());
            let mut broken = bytes.clone();
            let table = broken.windows(4).position(|w| w == b"pakt").unwrap();
            broken[table+36..table+39].fill(0x80);
            assert!(pending_caf(&broken).is_none());
            let mut eager = AudioFile::read_from_vec(bytes.clone()).unwrap();
            let mut lazy = AudioFile::from_packet_source(bytes).unwrap();
            let AudioFileInner::PendingMusic { stream, .. } = &lazy.0 else { panic!("{name}") };
            assert_eq!(stream.next, 1);
            for offset in [8192, 3, 4097] {
                let mut a = [0; 33];
                let mut b = [0; 33];
                assert_eq!(lazy.read_bytes(offset, &mut a), eager.read_bytes(offset, &mut b));
                assert_eq!(a, b);
            }
            assert_eq!(lazy.byte_count(), eager.byte_count(), "{name}");
            assert_eq!(lazy.compressed_packet_count(), eager.compressed_packet_count());
            assert_eq!(lazy.estimated_duration(), eager.estimated_duration());
            let mut a = vec![0; 8191];
            let mut b = vec![0; 8191];
            assert_eq!(lazy.read_bytes(lazy.byte_count(), &mut a), Ok(0));
            assert!(matches!(lazy.0, AudioFileInner::PendingMusic { .. }));
            for offset in (0..eager.byte_count()).step_by(8191) {
                let count = eager.read_bytes(offset, &mut a).unwrap();
                assert_eq!(lazy.read_bytes(offset, &mut b), Ok(count), "{name}");
                assert_eq!(a[..count], b[..count]);
            }
        }
    }

    #[test]
    fn file_types() {
        assert_eq!(sniff_file_type(b"RIFF\0\0\0\0WAVEfmt "), Some(*b"WAVE"));
        assert_eq!(sniff_file_type(b"caff\0\x01\0\0"), Some(*b"caff"));
        assert_eq!(sniff_file_type(b"FORM\0\0\0\0AIFF"), Some(*b"AIFF"));
        assert_eq!(sniff_file_type(b"FORM\0\0\0\0AIFC"), Some(*b"AIFC"));
        assert_eq!(sniff_file_type(b"\0\0\0\x20ftypM4A "), Some(*b"m4af"));
        assert_eq!(sniff_file_type(b"ID3\x03\0"), Some(*b"MPG3"));
        assert_eq!(sniff_file_type(&[0xff, 0xfb, 0x90, 0x00]), Some(*b"MPG3"));
        assert_eq!(sniff_file_type(&[0xff, 0xf1, 0x50, 0x80]), Some(*b"adts"));
        assert_eq!(sniff_file_type(b"OggS"), None);
        assert_eq!(sniff_file_type(b""), None);
    }

    #[test]
    fn failed_wave_diagnostic_reports_bounded_format_metadata() {
        let bytes = [
            b'R', b'I', b'F', b'F', 0, 0, 0, 0, b'W', b'A', b'V', b'E', b'f', b'm', b't',
            b' ', 16, 0, 0, 0, 2, 0, 1, 0, 0x22, 0x56, 0, 0, 0, 0, 0, 0, 0x00, 0x01, 4,
            0,
        ];
        assert_eq!(
            failed_audio_format_description(&bytes),
            "RIFF/WAVE tag=0x0002 channels=1 rate=22050 block-align=256 bits=4 bytes=36"
        );
    }

    #[test]
    fn compressed_packets() {
        // 2.5 AAC packets of 16-bit stereo
        let file = AudioFile(
            AudioFileInner::Symphonia(symphonia_formats::SymphoniaDecodedToPcm {
                bytes: vec![0; 2560 * 4],
                sample_rate: 44100,
                channels: 2,
                compressed_format: Some(CompressedFormat::Aac),
            }),
            None,
        );
        assert_eq!(file.compressed_packet_count(), Some(3));
        assert_eq!(
            file.compressed_packets(0, 10, None),
            vec![(0, 4096), (4096, 4096), (8192, 2048)]
        );
        assert_eq!(file.compressed_packets(0, 10, Some(8191)), vec![(0, 4096)]);
    }

    #[test]
    fn wav_24_bit_is_read_as_16_bit() {
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 22050,
            bits_per_sample: 24,
            sample_format: hound::SampleFormat::Int,
        };
        let mut bytes = Cursor::new(Vec::new());
        let mut writer = hound::WavWriter::new(&mut bytes, spec).unwrap();
        writer.write_sample(0x123456).unwrap();
        writer.finalize().unwrap();

        let mut file = AudioFile::read_from_vec(bytes.into_inner()).unwrap();
        let mut sample = [0; 2];
        assert_eq!(file.read_bytes(0, &mut sample), Ok(2));
        assert_eq!(i16::from_le_bytes(sample), 0x1234);
    }

    #[test]
    fn phase28_wav_arbitrary_byte_reads() {
        let mut bytes = b"RIFF\x2c\0\0\0WAVEfmt \x10\0\0\0\x01\0\x02\0\x22\x56\0\0\x88\x58\x01\0\x04\0\x10\0data\x08\0\0\0".to_vec();
        bytes.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        bytes.extend_from_slice(b"JUNK");
        for (channels, bits) in [(2u16, 16u16), (1, 8), (2, 8), (1, 16)] {
            let stride = channels * bits / 8;
            bytes[22..24].copy_from_slice(&channels.to_le_bytes());
            bytes[28..32].copy_from_slice(&(22050 * u32::from(stride)).to_le_bytes());
            bytes[32..34].copy_from_slice(&stride.to_le_bytes());
            bytes[34..36].copy_from_slice(&bits.to_le_bytes());
            let mut file = AudioFile::read_from_vec(bytes.clone()).unwrap();
            let mut pair = [0; 2];
            assert_eq!(file.read_bytes(2, &mut pair), Ok(2));
            assert_eq!(pair, [3, 4]);
            for offset in 0..=10usize {
                for len in 0..=10 {
                    let mut dst = [99; 10];
                    let count = len.min(8usize.saturating_sub(offset));
                    assert_eq!(file.read_bytes(offset as u64, &mut dst[..len]), Ok(count));
                    assert_eq!(&dst[..count], &bytes[44+offset..44+offset+count]);
                    assert!(dst[count..].iter().all(|&b| b == 99));
                }
            }
        }
    }

    #[test]
    fn phase28_wav_bounded_data_and_partial_frame() {
        let mut bytes = b"RIFF\x2c\0\0\0WAVEfmt \x10\0\0\0\x01\0\x02\0\x22\x56\0\0\x88\x58\x01\0\x04\0\x10\0data\x08\0\0\0".to_vec();
        bytes.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        for len in [8usize, 7, 4] {
            let mut file = AudioFile::read_from_vec(bytes[..44+len].to_vec()).unwrap();
            let expected = len / 4 * 4;
            assert_eq!(file.byte_count(), expected as u64);
            let mut buf = [99; 8];
            assert_eq!(file.read_bytes(0, &mut buf), Ok(expected));
            assert_eq!(&buf[..expected], &bytes[44..44+expected]);
            assert!(buf[expected..].iter().all(|&x| x == 99));
            assert_eq!(file.read_bytes(expected as u64, &mut buf), Ok(0));
        }
    }

    #[test]
    fn wav_pcm_fallback_accepts_data_before_fmt_and_converts_unsigned_8_bit() {
        let mut bytes = b"RIFF\0\0\0\0WAVEdata\x04\0\0\0\0\x80\xff\x40fmt \x10\0\0\0"
            .to_vec();
        bytes.extend_from_slice(&[
            1, 0, // PCM
            1, 0, // mono
            0x22, 0x56, 0, 0, // 22050 Hz
            0x22, 0x56, 0, 0, // 22050 bytes/s
            1, 0, // block align
            8, 0, // bits/sample
        ]);
        let riff_size = u32::try_from(bytes.len() - 8).unwrap().to_le_bytes();
        bytes[4..8].copy_from_slice(&riff_size);
        let pcm = riff_pcm_to_pcm16(&bytes).unwrap();
        assert_eq!(pcm.sample_rate, 22050);
        assert_eq!(pcm.channels, 1);
        assert_eq!(
            pcm.bytes,
            [0x00, 0x80, 0x00, 0x00, 0x00, 0x7f, 0x00, 0xc0]
        );
    }

    #[test]
    fn aifc_uncompressed_none_is_read_as_signed_big_endian_pcm() {
        let mut bytes = b"FORM\0\0\0\0AIFCCOMM\0\0\0\x16".to_vec();
        bytes.extend_from_slice(&[
            0, 1, // mono
            0, 0, 0, 2, // two frames
            0, 16, // 16-bit
            0x40, 0x0e, 0xac, 0x44, 0, 0, 0, 0, 0, 0, // 44100 extended
            b'N', b'O', b'N', b'E', // uncompressed AIFC
        ]);
        bytes.extend_from_slice(b"SSND\0\0\0\x0c\0\0\0\0\0\0\0\0\x12\x34\xfe\xdc");
        let form_size = u32::try_from(bytes.len() - 8).unwrap().to_be_bytes();
        bytes[4..8].copy_from_slice(&form_size);

        let pcm = aiff_to_pcm16(&bytes).unwrap();
        assert_eq!(pcm.sample_rate, 44100);
        assert_eq!(pcm.channels, 1);
        assert_eq!(pcm.bytes, [0x34, 0x12, 0xdc, 0xfe]);
    }

    #[test]
    fn phase28_aifc_packet_count_matches_full_stereo_payload_and_rejects_bad_zero_width() {
        let mut bytes = b"FORM\0\0\0\0AIFCCOMM\0\0\0\x16".to_vec();
        bytes.extend_from_slice(&[
            0,2, 0,0,0,2, 0,0,
            0x40,0x0e,0xac,0x44,0,0,0,0,0,0,b'i',b'm',b'a',b'4',
        ]);
        bytes.extend_from_slice(b"SSND\0\0\0\x90\0\0\0\0\0\0\0\0");
        for header in [0x10u8, 0xf0, 0x20, 0xe0] {
            bytes.push(header);
            bytes.extend_from_slice(&[0;33]);
        }
        let len = (bytes.len() as u32 - 8).to_be_bytes();
        bytes[4..8].copy_from_slice(&len);
        for bits in [0,16] {
            bytes[27] = bits;
            let pcm = aiff_to_pcm16(&bytes).unwrap();
            assert_eq!((pcm.channels,pcm.sample_rate,pcm.bytes.len()),(2,44100,512));
            assert_eq!(&pcm.bytes[..4], &[0,0x10,0,0xf0]);
            assert_eq!(&pcm.bytes[256..260], &[0,0x20,0,0xe0]);
        }
        bytes[25] = 65;
        assert_eq!(aiff_to_pcm16(&bytes).unwrap().bytes.len(),260);
        bytes[27] = 0;
        assert!(aiff_to_pcm16(&bytes).is_none());
        bytes[25] = 2;
        bytes[38..42].copy_from_slice(b"NONE");
        assert!(aiff_to_pcm16(&bytes).is_none());
    }

    #[test]
    fn aifc_ima4_packets_are_decoded_and_interleaved_as_pcm16() {
        let mut bytes = b"FORM\0\0\0\0AIFCCOMM\0\0\0\x16".to_vec();
        bytes.extend_from_slice(&[
            0, 1, // mono
            0, 0, 0, 64, // one 64-frame packet
            0, 16, // decoded sample size
            0x40, 0x0d, 0xac, 0x44, 0, 0, 0, 0, 0, 0, // 22050 extended
            b'i', b'm', b'a', b'4',
        ]);
        let packet = [0u8; 34];
        bytes.extend_from_slice(b"SSND\0\0\0\x2a\0\0\0\0\0\0\0\0");
        bytes.extend_from_slice(&packet);
        let form_size = u32::try_from(bytes.len() - 8).unwrap().to_be_bytes();
        bytes[4..8].copy_from_slice(&form_size);

        let pcm = aiff_to_pcm16(&bytes).unwrap();
        assert_eq!(pcm.sample_rate, 22050);
        assert_eq!(pcm.channels, 1);
        let expected: Vec<u8> = decode_ima4(&packet)
            .into_iter()
            .flat_map(i16::to_le_bytes)
            .collect();
        assert_eq!(pcm.bytes, expected);
    }
}
