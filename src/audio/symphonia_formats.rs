/*
 * This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/.
 */
//! Quick-and-dirty decoding of miscellaneous formats (MP3, AAC) to linear PCM.
//!
//! This should be the only module in touchHLE that makes use of [symphonia].
//! For AAC, Only the LC profile and MPEG-4 container format are supported (see
//! feature list in Cargo.toml).

use std::io::Cursor;
use symphonia::core::audio::{AudioSpec, Channels, Position};
use symphonia::core::codecs::audio::well_known::{
    CODEC_ID_AAC, CODEC_ID_ADPCM_IMA_QT, CODEC_ID_ADPCM_IMA_WAV, CODEC_ID_ALAC, CODEC_ID_MP3,
    CODEC_ID_PCM_S16LE,
};
use symphonia::core::codecs::audio::{AudioCodecParameters, AudioDecoder};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::packet::Packet;
use symphonia::core::units::{Duration, Timestamp};

use super::CompressedFormat;

/// PCM data decoded from an miscellaneous format file.
pub struct SymphoniaDecodedToPcm {
    /// 16-bit little-endian PCM samples, grouped in frames (one sample per
    /// channel in each frame).
    pub bytes: Vec<u8>,
    /// Sample rate in Hz.
    pub sample_rate: u32,
    /// Channel count.
    pub channels: u32,
    /// The compressed format it was decoded from, if any.
    pub compressed_format: Option<CompressedFormat>,
}

// Symphonia's packet reader assumes whole ADPCM blocks, but some old
// game effects end with just part of a block. Decode its actual duration.
// Restrict this path to the coefficient table supported by the decoder.
fn ms_wave(bytes: &[u8]) -> Option<Result<SymphoniaDecodedToPcm, ()>> {
    if bytes.get(..4)? != b"RIFF" || bytes.get(8..12)? != b"WAVE" {
        return None;
    }
    let word = |s: &[u8]| u16::from_le_bytes([s[0], s[1]]);
    let dword = |s: &[u8]| u32::from_le_bytes([s[0], s[1], s[2], s[3]]);
    let mut chunks = bytes.get(12..8usize.checked_add(dword(&bytes[4..]) as usize)?)?;
    let (mut fmt, mut fact, mut data) = (None, None, None);
    while chunks.len() >= 8 {
        let n = dword(&chunks[4..]) as usize;
        let body = chunks.get(8..8usize.checked_add(n)?)?;
        match &chunks[..4] {
            b"fmt " => fmt = Some(body),
            b"fact" if n >= 4 => fact = Some(dword(body)),
            b"data" => data = Some(body),
            _ => {}
        }
        if chunks.len() == 8 + n { break; }
        // Some encoders put LIST directly after an odd-sized data chunk.
        // Only skip the RIFF pad when present. Still validate the LIST
        // length on the next iteration and never decode metadata as audio.
        let tail = &chunks[8 + n..];
        let unpadded = &chunks[..4] == b"data" && tail.starts_with(b"LIST");
        chunks = tail.get(if unpadded { 0 } else { n & 1 }..)?;
    }
    let fmt = fmt?;
    if fmt.len() < 2 || word(fmt) != 2 { return None; }
    let data = data?;
    Some((|| {
        use symphonia::core::codecs::audio::well_known::CODEC_ID_ADPCM_MS;
        const COEFFS: [i16; 14] = [256,0,512,-256,0,0,192,64,240,0,460,-208,392,-232];
        if fmt.len() < 50 || word(&fmt[14..]) != 4 || word(&fmt[16..]) != 32
            || word(&fmt[20..]) != 7
            || !fmt[22..50].chunks_exact(2).map(|s| word(s) as i16).eq(COEFFS) {
            return Err(());
        }
        let channels = word(&fmt[2..]) as usize;
        let sample_rate = dword(&fmt[4..]);
        let align = word(&fmt[12..]) as usize;
        let frames = word(&fmt[18..]) as usize;
        if !(1..=2).contains(&channels) || sample_rate == 0 || align < 7 * channels
            || frames != 2 + (align - 7 * channels) * 2 / channels || data.is_empty() {
            return Err(());
        }
        let mut params = AudioCodecParameters::new();
        params.for_codec(CODEC_ID_ADPCM_MS)
            .with_sample_rate(sample_rate)
            .with_channels(Channels::Positioned(if channels == 1 {
                Position::FRONT_CENTER
            } else {
                Position::FRONT_LEFT | Position::FRONT_RIGHT
            }))
            .with_frames_per_block(frames as u64)
            .with_max_frames_per_packet(frames as u64);
        let mut decoder = symphonia::default::get_codecs()
            .make_audio_decoder(&params, &Default::default()).map_err(|_| ())?;
        let mut bytes = Vec::new();
        let mut tmp = Vec::new();
        for block in data.chunks(align) {
            if block.len() < 7 * channels { return Err(()); }
            let valid = 2 + (block.len() - 7 * channels) * 2 / channels;
            let mut packet = block.to_vec();
            packet.resize(align, 0);
            let packet = Packet::new(0, Timestamp::ZERO, Duration::new(frames as u64), packet);
            let audio = decoder.decode(&packet).map_err(|_| ())?;
            tmp.clear();
            audio.copy_bytes_to_vec_interleaved_as::<i16>(&mut tmp);
            bytes.extend_from_slice(tmp.get(..valid * channels * 2).ok_or(())?);
        }
        if let Some(n) = fact.filter(|&n| n != 0) {
            let n = (n as usize).checked_mul(channels * 2).ok_or(())?;
            if n > bytes.len() { return Err(()); }
            bytes.truncate(n);
        }
        Ok(SymphoniaDecodedToPcm {
            bytes, sample_rate, channels: channels as u32, compressed_format: None,
        })
    })())
}

#[test]
fn phase28_ms_wave_short_tail_stereo_order_and_invalid_predictor() {
    fn fixture(channels: u16, align: u16, frames: u16, samples: &[u8]) -> Vec<u8> {
        let mut wav = b"RIFF0000WAVEfmt ".to_vec();
        wav.extend(50u32.to_le_bytes());
        for n in [2, channels, 22050, 0, 11025, 0, align, 4, 32, frames, 7] {
            wav.extend(n.to_le_bytes());
        }
        for n in [256i16,0,512,-256,0,0,192,64,240,0,460,-208,392,-232] {
            wav.extend(n.to_le_bytes());
        }
        wav.extend(b"data");
        wav.extend((samples.len() as u32).to_le_bytes());
        wav.extend(samples);
        let size = (wav.len() - 8) as u32;
        wav[4..8].copy_from_slice(&size.to_le_bytes());
        wav
    }
    let mono = fixture(1, 512, 1012, &[0,16,0,2,0,1,0,0x1f]);
    let pcm = decode_symphonia_to_pcm(Cursor::new(mono.clone())).unwrap();
    assert_eq!(pcm.bytes, [1,0,2,0,18,0,2,0]);
    for padded in [false, true] {
        let mut odd = fixture(1, 512, 1012, &[0,16,0,2,0,1,0]);
        if padded { odd.push(0); }
        odd.extend_from_slice(b"LIST\x04\0\0\0INFO");
        let size = (odd.len() - 8) as u32;
        odd[4..8].copy_from_slice(&size.to_le_bytes());
        assert_eq!(ms_wave(&odd).unwrap().unwrap().bytes, [1,0,2,0]);
        odd.pop();
        assert!(ms_wave(&odd).is_none());
    }
    let mut corrupt = mono.clone();
    corrupt[78] = 7;
    assert!(ms_wave(&corrupt).unwrap().is_err());
    let mut bad_table = mono;
    bad_table[43] = 0;
    assert!(ms_wave(&bad_table).unwrap().is_err());
    let stereo = fixture(2, 16, 4, &[0,0,16,0,16,0,4,0,5,0,2,0,3,0,0x11,0xff]);
    let pcm = ms_wave(&stereo).unwrap().unwrap();
    assert_eq!(pcm.channels, 2);
    assert_eq!(pcm.bytes, [2,0,3,0,4,0,5,0,20,0,21,0,4,0,5,0]);
}

pub fn decode_symphonia_to_pcm(file: Cursor<Vec<u8>>) -> Result<SymphoniaDecodedToPcm, ()> {
    if let Some(result) = ms_wave(file.get_ref()) {
        return result;
    }
    let mss = MediaSourceStream::new(Box::new(file), Default::default());

    // If this failed, the container format is not supported.
    let mut probed = symphonia::default::get_probe()
        .probe(
            &Default::default(),
            mss,
            Default::default(),
            Default::default(),
        )
        .map_err(|_| ())?;

    let track = probed
        .tracks()
        .iter()
        .find(|t| {
            if let Some(codec_params) = &t.codec_params {
                if let Some(audio_codec_params) = codec_params.audio() {
                    audio_codec_params.codec == CODEC_ID_AAC
                        || audio_codec_params.codec == CODEC_ID_ADPCM_IMA_WAV
                        || audio_codec_params.codec == CODEC_ID_ADPCM_IMA_QT
                        || audio_codec_params.codec == CODEC_ID_ALAC
                        || audio_codec_params.codec == CODEC_ID_MP3
                        || audio_codec_params.codec == CODEC_ID_PCM_S16LE
                } else {
                    false
                }
            } else {
                false
            }
        })
        .ok_or(())?;
    let track_id = track.id;

    // Not sure why this would fail, maybe an unusual AAC track.
    let audio_codec_params = track.codec_params.as_ref().unwrap().audio().unwrap();
    let compressed_format = match audio_codec_params.codec {
        CODEC_ID_AAC => Some(CompressedFormat::Aac),
        CODEC_ID_MP3 => Some(CompressedFormat::Mp3),
        CODEC_ID_ALAC => Some(CompressedFormat::Alac),
        _ => None,
    };
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(audio_codec_params, &Default::default())
        .map_err(|_| ())?;

    let mut out_pcm = Vec::<u8>::new();
    let mut audio_spec: Option<AudioSpec> = None;
    {
        let mut tmp_raw_s16_buf: Option<Vec<u8>> = None;
        loop {
            let packet = match probed.next_packet() {
                Ok(packet) => match packet {
                    Some(packet) => packet,
                    // "If Ok(None) is returned, the media has ended and
                    // no more packets will be produced until the reader
                    // is seeked to a new position."
                    None => break,
                },
                // Assume I/O errors can only mean end-of-file, because the
                // entire file is in-memory.
                Err(symphonia::core::errors::Error::IoError(_)) => break,
                Err(_) => return Err(()),
            };

            if packet.track_id != track_id {
                continue;
            }
            let Ok(decoded_packet) = decoder.decode(&packet) else {
                break;
            };

            // For some reason, the "audio spec" (number of channels etc)
            // is reported per-packet? This is weird because it must be the same
            // for all of them.
            let audio_spec = audio_spec.get_or_insert_with(|| decoded_packet.spec().clone());
            assert_eq!(audio_spec, decoded_packet.spec());

            // Note that this assumes every packet's buffer's capacity is the
            // same, which is a dubious assumption, but Symphonia's own example
            // code does it, so maybe it's fine?
            let tmp_raw_s16_buf = tmp_raw_s16_buf
                .get_or_insert_with(|| Vec::with_capacity(decoded_packet.capacity()));
            tmp_raw_s16_buf.clear();
            decoded_packet.copy_bytes_to_vec_interleaved_as::<i16>(tmp_raw_s16_buf);

            out_pcm.extend_from_slice(tmp_raw_s16_buf);
        }
    }
    let audio_spec = audio_spec.ok_or(())?;
    Ok(SymphoniaDecodedToPcm {
        bytes: out_pcm,
        sample_rate: audio_spec.rate(),
        channels: audio_spec.channels().count().try_into().unwrap(),
        compressed_format,
    })
}

/// Decodes MP3 that an app parses itself and streams through an audio queue.
pub struct Mp3StreamDecoder(Box<dyn AudioDecoder>);

impl Mp3StreamDecoder {
    pub fn new() -> Self {
        let mut params = AudioCodecParameters::new();
        params.for_codec(CODEC_ID_MP3);
        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(&params, &Default::default())
            .unwrap();
        Mp3StreamDecoder(decoder)
    }

    /// For when the app jumps to another part of the stream.
    pub fn reset(&mut self) {
        self.0.reset();
    }

    /// Decodes `data` to 16-bit PCM, returning it with its sample rate and
    /// channel count, or [None] if `data` isn't a run of whole MP3 frames.
    pub fn decode(&mut self, data: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
        // Data from files touchHLE decoded itself is already PCM.
        let (_, sample_rate, channels) = mp3_frame_header(data)?;
        let mut rest = data;
        while !rest.is_empty() {
            rest = &rest[mp3_frame_header(rest)?.0..];
        }

        let mut out_pcm = Vec::new();
        let mut tmp_raw_s16_buf = Vec::new();
        let mut rest = data;
        while !rest.is_empty() {
            let (len, _, _) = mp3_frame_header(rest).unwrap();
            let packet = Packet::new(0, Timestamp::ZERO, Duration::ZERO, &rest[..len]);
            rest = &rest[len..];
            // A bad frame is skipped, as a device would.
            if let Ok(decoded) = self.0.decode(&packet) {
                tmp_raw_s16_buf.clear();
                decoded.copy_bytes_to_vec_interleaved_as::<i16>(&mut tmp_raw_s16_buf);
                out_pcm.extend_from_slice(&tmp_raw_s16_buf);
            }
        }
        Some((out_pcm, sample_rate, channels))
    }
}

/// Decodes AAC or ALAC packets that an app parses itself and streams through
/// an audio queue.
pub struct PacketStreamDecoder(Box<dyn AudioDecoder>);

impl PacketStreamDecoder {
    /// AAC-LC, configured by the magic cookie if there is one.
    pub fn new_aac(sample_rate: u32, channels: u32, cookie: Option<&[u8]>) -> Option<Self> {
        let mut params = AudioCodecParameters::new();
        params.for_codec(CODEC_ID_AAC).with_sample_rate(sample_rate);
        params.with_channels(if channels == 1 {
            Channels::Positioned(Position::FRONT_CENTER)
        } else {
            Channels::Positioned(Position::FRONT_LEFT | Position::FRONT_RIGHT)
        });
        if let Some(config) = cookie.and_then(audio_specific_config) {
            params.with_extra_data(config.into());
        }
        Self::with_params(&params)
    }

    /// ALAC, configured by the magic cookie, or Apple's usual settings if
    /// there isn't one.
    pub fn new_alac(
        sample_rate: u32,
        channels: u32,
        bit_depth: u8,
        frames_per_packet: u32,
        cookie: Option<&[u8]>,
    ) -> Option<Self> {
        let config = match cookie {
            Some(cookie) => alac_specific_config(cookie)?.to_vec(),
            None => {
                let mut config = frames_per_packet.to_be_bytes().to_vec();
                // Version, bit depth, pb, mb, kb, channels, max run.
                config.extend_from_slice(&[0, bit_depth, 40, 10, 14, channels as u8, 0, 255]);
                // Max frame bytes and average bit rate: unknown.
                config.extend_from_slice(&[0; 8]);
                config.extend_from_slice(&sample_rate.to_be_bytes());
                config
            }
        };
        let mut params = AudioCodecParameters::new();
        params
            .for_codec(CODEC_ID_ALAC)
            .with_extra_data(config.into());
        Self::with_params(&params)
    }

    fn with_params(params: &AudioCodecParameters) -> Option<Self> {
        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(params, &Default::default())
            .ok()?;
        Some(PacketStreamDecoder(decoder))
    }

    /// For when the app jumps to another part of the stream.
    pub fn reset(&mut self) {
        self.0.reset();
    }

    /// Decodes the `packets` (offsets and sizes) in `data` to 16-bit PCM,
    /// returning it with its sample rate and channel count, or [None] if no
    /// packet could be decoded.
    pub fn decode(&mut self, data: &[u8], packets: &[(u64, u32)]) -> Option<(Vec<u8>, u32, u32)> {
        let mut out_pcm = Vec::new();
        let mut tmp_raw_s16_buf = Vec::new();
        let mut spec = None;
        for &(offset, size) in packets {
            let Some(bytes) = usize::try_from(offset)
                .ok()
                .and_then(|start| data.get(start..start.checked_add(size as usize)?))
            else {
                continue;
            };
            let packet = Packet::new(0, Timestamp::ZERO, Duration::ZERO, bytes);
            // A bad packet is skipped, as a device would.
            if let Ok(decoded) = self.0.decode(&packet) {
                spec.get_or_insert((decoded.spec().rate(), decoded.spec().channels().count()));
                tmp_raw_s16_buf.clear();
                decoded.copy_bytes_to_vec_interleaved_as::<i16>(&mut tmp_raw_s16_buf);
                out_pcm.extend_from_slice(&tmp_raw_s16_buf);
            }
        }
        let (sample_rate, channels) = spec?;
        Some((out_pcm, sample_rate, channels.try_into().unwrap()))
    }
}

/// Demux once, retaining compressed packets instead of decoding an entire
/// long track at open. Admit only single-track AAC-LC with complete frames.
/// Decline edits, trim and unknown durations rather than changing seek offsets.
pub(super) fn m4a_stream(bytes: &[u8]) -> Option<(super::MusicInfo, super::MusicStream)> {
    use super::{MusicInfo, MusicStream, MusicDecoder};
    if bytes.len() < 131072 || bytes.get(4..12)? != b"ftypM4A " { return None; }
    let mss = MediaSourceStream::new(Box::new(Cursor::new(bytes.to_vec())), Default::default());
    let mut reader = symphonia::default::get_probe()
        .probe(&Default::default(), mss, Default::default(), Default::default()).ok()?;
    let [track] = reader.tracks() else { return None; };
    let params = track.codec_params.as_ref()?.audio()?;
    let config = params.extra_data.as_deref()?;
    if params.codec != CODEC_ID_AAC || config.len() < 2 { return None; }
    let flags = u16::from_be_bytes([config[0], config[1]]);
    let rate = params.sample_rate?;
    let freq = match rate { 48000 => 3, 44100 => 4, 32000 => 5, 22050 => 7, _ => return None };
    let channels = u32::from((flags >> 3) & 15);
    if !matches!(channels, 1 | 2) || flags != (2 << 11) | (freq << 7) | ((channels as u16) << 3) {
        return None;
    }
    let frames = track.num_frames?;
    if frames % 1024 != 0 || !(2..=65536).contains(&(frames / 1024)) { return None; }
    let decoder = MusicDecoder::Aac(PacketStreamDecoder::with_params(params)?);
    let id = track.id;
    let mut packets = Vec::new();
    let mut source = Vec::with_capacity(bytes.len());
    while let Some(pkt) = reader.next_packet().ok()? {
        let len = pkt.data.len();
        if pkt.track_id != id || pkt.trim_start != Duration::ZERO || pkt.trim_end != Duration::ZERO
            || pkt.dur.get() != 1024 || len == 0 || len > 65535
            || source.len().checked_add(len)? > bytes.len() || packets.len() >= 65536 {
            return None;
        }
        packets.push((source.len() as u64, len as u32));
        source.extend_from_slice(&pkt.data);
    }
    if packets.len() as u64 * 1024 != frames { return None; }
    let info = MusicInfo { format: CompressedFormat::Aac, rate, channels,
        pcm_bytes: frames * u64::from(channels) * 2 };
    Some((info, MusicStream {
        decoder, packets, source, next: 0, failed: false, skip_bytes: 0, pcm: Vec::new(),
    }))
}

/// The AudioSpecificConfig in an AAC magic cookie, which on iOS is an MPEG-4
/// ES descriptor, maybe in an `esds` atom.
pub(super) fn audio_specific_config(cookie: &[u8]) -> Option<&[u8]> {
    let mut rest = match cookie.windows(4).position(|w| w == b"esds") {
        // Skip the atom's name, version and flags.
        Some(at) => cookie.get(at + 8..)?,
        None => cookie,
    };
    loop {
        let (&tag, after_tag) = rest.split_first()?;
        // The length is in 7-bit pieces, with the top bit meaning "more".
        let mut len = 0usize;
        let mut header = 0;
        loop {
            let &byte = after_tag.get(header)?;
            len = (len << 7) | usize::from(byte & 0x7f);
            header += 1;
            if byte & 0x80 == 0 || header == 4 {
                break;
            }
        }
        let body = after_tag.get(header..)?;
        match tag {
            // ES descriptor: ID, flags, then optional fields.
            0x03 => {
                let flags = *body.get(2)?;
                let mut skip = 3;
                if flags & 0x80 != 0 {
                    skip += 2;
                }
                if flags & 0x40 != 0 {
                    skip += 1 + usize::from(*body.get(skip)?);
                }
                if flags & 0x20 != 0 {
                    skip += 2;
                }
                rest = body.get(skip..)?;
            }
            // Decoder config: object type, stream type, buffer size, rates.
            0x04 => rest = body.get(13..)?,
            // Decoder specific info, which is the AudioSpecificConfig.
            0x05 => return body.get(..len),
            _ => return None,
        }
    }
}

/// The 24-byte ALACSpecificConfig in an ALAC magic cookie, which may be in
/// `frma` and `alac` atoms.
fn alac_specific_config(mut cookie: &[u8]) -> Option<&[u8]> {
    for atom in [b"frma", b"alac"] {
        if cookie.get(4..8) == Some(&atom[..]) {
            cookie = cookie.get(12..)?;
        }
    }
    cookie.get(..24)
}

// Ask the same demuxer as eager decoding to validate the tag and its CRC.
// Only a prefix is needed for Info metadata. Reject any timing disagreement.
pub(super) fn mp3_trim(prefix: &[u8], frames: u64) -> Option<(usize, usize)> {
    let mss = MediaSourceStream::new(Box::new(Cursor::new(prefix.to_vec())), Default::default());
    let reader = symphonia::default::get_probe()
        .probe(&Default::default(), mss, Default::default(), Default::default()).ok()?;
    let track = reader.tracks().first()?;
    if track.codec_params.as_ref()?.audio()?.codec != CODEC_ID_MP3 { return None; }
    let delay = track.delay.unwrap_or(0);
    let padding = track.padding.unwrap_or(0);
    if track.num_frames?.checked_add(u64::from(delay) + u64::from(padding))? != frames
        || delay >= 1152 || padding > 4095 { return None; }
    Some((delay as usize, padding as usize))
}

/// The length, sample rate and channel count of the MPEG Layer III frame
/// `data` starts with, if it starts with one that fits in it.
pub(super) fn mp3_frame_header(data: &[u8]) -> Option<(usize, u32, u32)> {
    const MPEG1_KBPS: [u32; 15] = [
        0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
    ];
    const MPEG2_KBPS: [u32; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];

    let &[b0, b1, b2, b3, ..] = data else {
        return None;
    };
    // Frame sync and Layer III.
    if b0 != 0xFF || b1 & 0xE0 != 0xE0 || (b1 >> 1) & 3 != 1 {
        return None;
    }
    // 0 is MPEG-2.5, 2 is MPEG-2, 3 is MPEG-1, 1 is reserved.
    let version = (b1 >> 3) & 3;
    let bitrate_index = usize::from(b2 >> 4);
    let sample_rate_index = usize::from((b2 >> 2) & 3);
    if version == 1 || bitrate_index == 0 || bitrate_index == 15 || sample_rate_index == 3 {
        return None;
    }
    let (kbps, sample_rate, coefficient) = match version {
        3 => (
            MPEG1_KBPS[bitrate_index],
            [44100, 48000, 32000][sample_rate_index],
            144,
        ),
        2 => (
            MPEG2_KBPS[bitrate_index],
            [22050, 24000, 16000][sample_rate_index],
            72,
        ),
        _ => (
            MPEG2_KBPS[bitrate_index],
            [11025, 12000, 8000][sample_rate_index],
            72,
        ),
    };
    let padding = u32::from((b2 >> 1) & 1);
    let len = (coefficient * kbps * 1000 / sample_rate + padding) as usize;
    let channels = if b3 >> 6 == 3 { 1 } else { 2 };
    (len <= data.len()).then_some((len, sample_rate, channels))
}

#[cfg(windows)]
#[test]
fn phase28_local_ms_reference() {
    use sha2::{Digest,Sha256};
    use std::io::Read;
    let base=std::path::Path::new("C:/Users/booki/Documents/Codex/iDared-IPAs/Full Library");
    let mut mismatch=0;
    for (file,resource,encoded,n,pcm) in [
        ("BouncyMouse-v1.20.06-(Clutch-1.3).ipa","Payload/bouncymouse.app/awman.wav","c7b9ea71ad00e1c524cbdc483ec34ef9c7aa5051af448fc9ba3a434dfddf3de1",49152usize,"ca1aef0b665ece010e05df25ad22a1e8ec50a58de666fdd1c31b416bc72de0ae"),
        ("BouncyMouse-v1.20.06-(Clutch-1.3).ipa","Payload/bouncymouse.app/awman_chick.wav","819bb97a1d620cb75adb3bb1c50ecf745c95d3196d0c137ce928a6b1135cb53f",82238usize,"c2654654b311d3a438dfe179db33eee0cd21700835bceba1f0143ac91fe181d5"),
        ("BouncyMouse-v1.20.06-(Clutch-1.3).ipa","Payload/bouncymouse.app/bird1.wav","ed5574eb1f794a5efeeacd54a4e53146c4c57e695c8097663d6f8ae259da97e7",25600usize,"5b236664662c41e126c5af7464eaa07ee87e148af113e373ae207c26fb65d15e"),
        ("BouncyMouse-v1.20.06-(Clutch-1.3).ipa","Payload/bouncymouse.app/boing1.wav","13d73bacb9e345ecb638db17d005f89f9b8a64e22ae63463c6aa85e321d8f9c1",27120usize,"e532c9d98a3992ec720b783d8c616e4693736757c67d3d7d1d41a19fdac8e36e"),
        ("BouncyMouse-v1.20.06-(Clutch-1.3).ipa","Payload/bouncymouse.app/boing2.wav","49343576fa8d4caa6030baea170ad081616650840f754ccb9dd2f0d733f09e2f",35812usize,"09f2dea23edad71c0769130c4b8794d3eb31714d910a9ac459ef50b2b23c0578"),
        ("BouncyMouse-v1.20.06-(Clutch-1.3).ipa","Payload/bouncymouse.app/boing3.wav","cd51139582326e48827a41b75343602e7c451568a7a8e58711450afd6dd9d05a",39688usize,"efd5aa5df2f9d05f92c0a155ec78e9b7f0214ee7a0c58488ad8fc4dcf54b50e1"),
        ("BouncyMouse-v1.20.06-(Clutch-1.3).ipa","Payload/bouncymouse.app/cheese0.wav","b86131786370267f88c214b35760d56507389af8ba32b8d59c22d3564f0370ec",34208usize,"7964f9556093d7be4053b085a84e64f30e5ef8b5e247864dd2fd0b506c1a4d06"),
        ("BouncyMouse-v1.20.06-(Clutch-1.3).ipa","Payload/bouncymouse.app/cheese1.wav","98aaac6af0ab31c2a3ffb27c064e4986b529062e8268c5fe8e2aa0ba4b81b64a",35246usize,"09bf9dc66dc46f7285afdde36ba30004321201029240fd042e9cc4cd16b37564"),
        ("BouncyMouse-v1.20.06-(Clutch-1.3).ipa","Payload/bouncymouse.app/cheese2.wav","6c6a96c54aa7fdfc7a5c539c4344642ecd00dc5bb944f3c5280b6a74b2b6de7f",31358usize,"2a0052ab368c4e9ff466513669065cbf915c2e91f71ed5177b5bb46c03736009"),
        ("BouncyMouse-v1.20.06-(Clutch-1.3).ipa","Payload/bouncymouse.app/cheese3.wav","7e50fc7b058a08ecb677a2429012de326c2f700f1686bd346c56bc786352aca5",28766usize,"140681b4161869afa28b7a9c61f5ae299cbc6d2ec067961546153edb7c7709a9"),
        ("BouncyMouse-v1.20.06-(Clutch-1.3).ipa","Payload/bouncymouse.app/cheese4.wav","b5ace7d0bd33d9e4ec460b88e6bf781ad519051adeba30a61b5a5616a81e7d9b",28766usize,"0d4558ebc4683878b399bbeaf227729e91481097c5fbe3e0baf88eb68fa44368"),
        ("BouncyMouse-v1.20.06-(Clutch-1.3).ipa","Payload/bouncymouse.app/cheese5.wav","173dd3f1e10bae811c54ddb9b130de350939377c497493da343c233ba7606a1e",26952usize,"524b59a183b79955b10dec40f5e23d1879efad9ea14c6d80a49b94d3a8758619"),
        ("BouncyMouse-v1.20.06-(Clutch-1.3).ipa","Payload/bouncymouse.app/cheese6.wav","5cd40022a3fb9c6a0a4fda67e84499a68eadf8ba30b96f4e6fb5ba25911330e1",26952usize,"9230daf868ee210a85078664bd48f6d4d84c3ee750475e125fce69bac7e4b1ec"),
        ("BouncyMouse-v1.20.06-(Clutch-1.3).ipa","Payload/bouncymouse.app/cheese7.wav","17a705593e54f2383c7b89bfd22d35a7db3546b9ce07253e8999c2f1a9150f48",26952usize,"386ffde770d16e3824033ebbfeccb5904fe71e1278daa65daa83eac786b8b43d"),
        ("BouncyMouse-v1.20.06-(Clutch-1.3).ipa","Payload/bouncymouse.app/chick.wav","1bfe6446cc84b42bd59542b4bded58d3c9d31f00c8d8ba7566a6b8884f844534",49410usize,"eab4a9ca8c065bb69acabe7cddca644ef8b620e8e55fe4550c9ea6961e87e6e6"),
        ("BouncyMouse-v1.20.06-(Clutch-1.3).ipa","Payload/bouncymouse.app/drown.wav","e867a766caf1f8793a65b3a2de152adfc180c93b2dd76a90f0515415700944af",90410usize,"3d9b8b83134d87a160d59d6cc2267be15276c4da03cef2940ecde09da6eeac25"),
        ("BouncyMouse-v1.20.06-(Clutch-1.3).ipa","Payload/bouncymouse.app/jump1.wav","a7bd3882a988600b677968ce62f64b9bc9ea7c61303b1620fa83ce0e1f291e21",32256usize,"f1b6a19429dac392651d5432f3f418f6aec1ce97f35924448e359a58bc55a49c"),
        ("BouncyMouse-v1.20.06-(Clutch-1.3).ipa","Payload/bouncymouse.app/jump1_chick.wav","97579d9fe50c149e7302fe24daeba2c36718c2914fdca1e5fe288c7763dc4291",24848usize,"8244317e2f6fa3c2fd5186a4afcff6d3935499b66198bbdab0e9ed8ec760ba74"),
        ("BouncyMouse-v1.20.06-(Clutch-1.3).ipa","Payload/bouncymouse.app/jump2.wav","d1a8adf253493ca975c2981833e1c3a6f7a0f888209d92d78e6ea6e4e59f4cf5",25344usize,"ff7b12413f989d974dbc92e2d6502b99592a494a9a8aea02902354fa6a915d23"),
        ("BouncyMouse-v1.20.06-(Clutch-1.3).ipa","Payload/bouncymouse.app/jump2_chick.wav","5329884e350d79a2a1fabcb28fc29b916559608ef90e7a3c193ca3f87cbb9c60",18734usize,"34ffd23401f059309c4cb984d48be7f690b589a838dca2338a4a97b16e556a75"),
        ("BouncyMouse-v1.20.06-(Clutch-1.3).ipa","Payload/bouncymouse.app/jump3.wav","f664081ac1dfd84e8f1f2671cdfa5821545f02d6fce44fb372dd0ab0b616d7a3",34560usize,"46c5e63f2c2180440157bbf6267d563da9d03db3adeeb0352cdbf6a4b60657f6"),
        ("BouncyMouse-v1.20.06-(Clutch-1.3).ipa","Payload/bouncymouse.app/jump3_chick.wav","a4c34bb3b3f8c73171aed2e53050ae7dd41cbdf56d34bc141bab9e0e266dc836",29872usize,"4c845441c14fbd7d124636debf4ff14a3f9d2f09396bf79c81736c541c17f28b"),
        ("BouncyMouse-v1.20.06-(Clutch-1.3).ipa","Payload/bouncymouse.app/jump4.wav","c4eba30750d5eab44c0cb38015baab772677ac8d9f604e29f5149c640df355a4",34560usize,"183f13acccec42acd9523bb6a8931f9adf13ff31db42c3f5636bfe01adff2ff7"),
        ("BouncyMouse-v1.20.06-(Clutch-1.3).ipa","Payload/bouncymouse.app/mouse_flying.wav","9487eecdf536f2856ba31776cef550e0f2ab98ded8c417571079d16529003f50",77726usize,"e7513cf9c1862f4b102ca67ac0e507a7308cdf53abb40a8e8826cfa36fc0502d"),
        ("BouncyMouse-v1.20.06-(Clutch-1.3).ipa","Payload/bouncymouse.app/ohno.wav","2ee3f8ccf7d427b0ecdeebc4a345d90bcc97a15ff758c14fd1ba728c94e1687b",52224usize,"4fcf7867f7446161efa814ef0ac0fdb7965b203f11db11bd45d79417028dccd3"),
        ("BouncyMouse-v1.20.06-(Clutch-1.3).ipa","Payload/bouncymouse.app/ok.wav","d8921353426fef049d0af954f11089e3cbb8ca608992aa7797ce0e266d0272be",63052usize,"bb77fdc9ac169026d154534e8c3968aea776ae5c9d995a0327d22536eb2c3926"),
        ("BouncyMouse-v1.20.06-(Clutch-1.3).ipa","Payload/bouncymouse.app/ow.wav","a668d7131f0e14652706318e68dee382ea507fb6e1706b6d19fb5e1701a5d33a",29952usize,"1c99e85f8181c851ebfca6040aff2f55e9155e83359b87d3e559130d026c5e24"),
        ("BouncyMouse-v1.20.06-(Clutch-1.3).ipa","Payload/bouncymouse.app/ow_chick.wav","59bad1ba5b4369a8d1e2959d1ce9b3d13241765efdf54f63c0a76c2a41b545f5",38702usize,"b16c9860f89181869b4a35069c41fada2fdb45e994fb3e33c52b6f35289402fc"),
        ("BouncyMouse-v1.20.06-(Clutch-1.3).ipa","Payload/bouncymouse.app/pow.wav","d285f7acdf15c3304e863656365925f75d60d140ac1bb9f6d5a922f8956cf010",52992usize,"4a164c646dda52324334f419cdad26b7026ce671ba16bf2db76da7019caaa154"),
        ("BouncyMouse-v1.20.06-(Clutch-1.3).ipa","Payload/bouncymouse.app/waterdrop1.wav","6e0a10fffcd5b86aa3ad3c42913d8bc4ebaa426bda8b6149a2842b0306d400b2",89644usize,"21b3f842e0a5f84545703361dbd64924c399d95cedff18954d0cef6492bb5309"),
        ("BouncyMouse-v1.20.06-(Clutch-1.3).ipa","Payload/bouncymouse.app/yay.wav","8e031af8c6b36ac53729c3f07ee921686dbf86387b272cd97e77d070a2927b44",83138usize,"4ce86a9ea570baf5c5fe1d6b44523a2e44d6f79e6dd2ccc6eae487d30024b1a4"),
        ("Cartoon Wars-Gunner - Below IOS 7.ipa","Payload/CW-Gunner.app/s_13.wav","e6ceb0ef1f14748b223d3f885f6df418ae9312f81c597492a2b2c00fee14aa51",33576usize,"54dff889aac0df20e060021c3558bb8f2faca4ac177ff0648776aa0744b9bc7d"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_bullseye_appear.wav","89158541ac202303d4628996898ac135cca6ff793b7e3e2fb06a77fb94f7a54f",68748usize,"b3c0ad55df2b54b7e4edeae02ecdd137e2e12eb75875c8cff62af8680a5e43fe"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_bullseyehit_01.wav","907174e5ac7f39e05b0a901ebbd5a7b7708b3d32a15e1ca07b101b9487429dfb",133452usize,"0a142e56763fa6d4beffea158c6c20947ddcf0b5402200dc8d16b2e62e47e875"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_bullseyehit_02.wav","b2e627ec525099356138c018c3e7d2d31bd8931b4324c963da6011c00acdbcad",113232usize,"4764db4530fba3b17ed07e98fe69262232003c87163dfc6e7c32f42b8d8f2891"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_bunyip_activate01.wav","c468448eebb5e79b7638e42bd5865a5aba2ed79d8d21b35d31ea2559c41e91e1",343740usize,"0a53ba4516b763d2463d57dd70ba2c2aa4fc727106e4efc1c235d9f40f88a520"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_countin.wav","e0d8583e9c06689275eff96ecccdbb0e8779baa2475100cc76aa6f4c454a2a54",8088usize,"3a5fc90d08b60489cd8a19ff38aceccdf0fc817c3554d846cef682061161b5c4"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_deflect_1.wav","c83c76ab7468faeb6c8be19bb0636dfcd3426cae4bc79f383d124e80cd1b28ec",72792usize,"8181888c96cb41728ec7781fc78327526fb8b75b99cad0e2b49bd23d4a6a7225"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_enemy_target_hit_01.wav","9597619122c8df0164344f10a900c553cd19a3da912c46c28bc4490efc85bba8",105144usize,"953871c97e34f5c1028f68704630f6485a3f9698732ea6bacc848eda9d51bb12"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_enemy_target_hit_02.wav","fce1dcb27f4a3d31a30772cb9524b9c24945d4d88a8dddab76f57c948ea51ed5",97056usize,"3b49f11519b3846c6e06cfc0405fde5f0aa609aa0948498e4804979d2a951250"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_enemy_target_hit_03.wav","76dd2f5135549ed16e58927bbf5c89dfb2b378eaece537b5516aefefb0ac4c2f",105144usize,"33d751671424fcded846cf0b1952e1d63d84ceab21ef8df447a806064b41020e"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_enemy_target_hit_04.wav","01854569caffd1b93659efc89291ca938c2684bd061ca10fc6d596ce14e9401b",113232usize,"e390b4ea1c00f6c5cb299b7354a3a23688b420dc22a8ccef73453464406c3954"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_enemy_target_hit_05.wav","8c981370ba1fbe2f74705259b100a13a5baca1c568ce396225c4171dbebea20c",125364usize,"fadaafa2f0c2584832e7518f5c64e13ac248842e850dbce98223917f85eff742"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_enemy_target_hit_06.wav","4b1b7255c733530296e9287e1d743b19059c93532f52eaef86ebd69e701e7b37",121320usize,"aded61cd3729cdc66d24e9b18516b4a4d611192850d4378143f62b681815a816"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_friend_hit_01.wav","fb85d598d2a50f6bcd318d6620ba4a85a090a8f4ea6571b9029e3fd157824480",109188usize,"f39cd368a3666b1f6af15b6b70172f4e656c123e5fae6af647fc704f018dddbd"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_friend_hit_02.wav","14e3120d39fed471c72e73552cd2bf7507087571269fd0bff1401ecdd84e41d6",121320usize,"bcb896a517394ec7f3ff42a4cb1faa222391f08b558034344cb67a0e4984ed71"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_friend_hit_03.wav","58d91d018a506cddf01ad813cd37fa90498a2757b734144df24aa8b8638a9c26",101100usize,"80d34fb7d621dd8af6171c5e221f1c33c43f17e38f3bea2259576558f9895b6a"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_heartbeat.wav","62dcfa25273105d30414b6ca79f14eb6c7239a357d4826b264cf686661e885bd",1585248usize,"3c7de09792666a3b71b6e0164f7a6b2016cf2313bf74269750f29e09b3c52097"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_menu_healthloss_01.wav","b4529ed50151e366ddbb6eb5f8c95d61821a830be556fc93bf75b8f26d572a70",48528usize,"1fb8aae69dc6bfb7a1d98e228a2068f504aed3ffa8599f8596d2d2b860417f69"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_menu_healthloss_02.wav","75bb2738588f2b6f12e9c2241b047db1b046d27850a130866013a332972f58c3",93012usize,"ea5088ae938fc4e658ff351e0f230f5d8c243047463535ef5dc9dc605b15d908"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_menu_healthloss_03.wav","fdf82f202a7f1cc28feb74b339a112654c5f1185d2cbf9909caa217f7815f340",88968usize,"c4e90b0a5fba67eed04e1a92a9143b73a5d359d1ff76c4e776b8d29a5c058810"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_menu_healthloss_04.wav","1940789549214a7aa6f93e610dd358e820d3568b8d19a231b77a542fec634a09",64704usize,"b9d8b273f682283fcadebccb3cf83c8e59c65cd9a99fe3a9bf19d520c4e700ae"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_menu_scoreticker.wav","dc50a2238d025b3c4b5c65e99636ae40a517b78104e14409d505ad7ffead2da4",8088usize,"cb018c2fa87bf9a1d8bf06bd8c51330b4e10f1d2d51d2531d732e7fa2bc82461"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_menu_start.wav","db606939b719e6a271b114affba8ac03ad5e89c197c7dbfc5587b7677e0e3bc7",186024usize,"45b183e2e9442a25ccf40dede6bfb64a6328415fadc95b54e8bac0cceb0a7f24"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_opal01.wav","67069b4fa0b2f8ee19faee8cefaa8e1853e0e7f5b356aadeff3a0b1be5155e30",60660usize,"a85fc13e66f77498192df19b5d7503716a2da71ca8a27f1211ee11f5b6c313c4"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_opal02.wav","fde0c96153c2e04fbcafdc008428d245dc72fe6c64d55b0ac4ffaaafeb852fdd",44484usize,"0f7384a9d6f29caffb5dccb38fd462844d71f4e4f8d7b10f2b0eb1533c9fea13"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_opal03.wav","8dbf2d0494bce0798b3acec5904c79e9a64843eb3e7ee56342f2dd735ec7ea66",56616usize,"bbca9707a3f48a432432985155828c293d2379764358db0208973564e17c7603"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_opal04.wav","d0e169d7a7d6b5a7559cdf941a69c192d93da3ce7e8862ca6e741d9514d816a0",60660usize,"6b9bdf400ca7805009d66e783f4172487e3686ea8e4946f8ca62c9aa4f918e6b"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_outhouse_appear.wav","4e252918a2cbd516fe06d4c41d281ccaff0374d7571609e59d5add5adbfeccc0",194112usize,"cd6a0dd6a03e44dc25ed0acc98fc3fb228f00389597fe76d0af489beb2473ed0"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_outhouse_hit.wav","6d401073fd5a30ec05801dd92beeed0b570deff80cbdaf04217792a24c1437f2",125364usize,"3acdaf75b52be7fd95536867497073dcab6ce728460de08838b6fddfc858fccf"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_rang_throw_1.wav","23c38447f688a5014bd58f347653e99ff5cb7da09dc07fed6c20ecb8539a73a1",76836usize,"93ec6069a371fac87c4fc099be08c7de7b5acc3b14975c076366629af2942c17"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_rang_throw_2.wav","40670f5323aaef69bcdb0fe0ddc7688978f42b142f4e595fe68aeb4e384f6d07",84924usize,"032b4ed94207f47f1c27f00c6eb4605c570d1a3326f0e874694ec37f183cf524"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_rang_throw_3.wav","21ceaa7bcf70fc1930400d42ca2d03587d0cf8d6c30db97421fbfc5e14042224",80880usize,"d652f84818e81698d9c9e23a6d806231863d61c7037ac52e26a33b5bd3ab7d09"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_rang_throw_4.wav","6a59d496dd722e0afd36cb9fe482b3f19ff6d98919755f9fef33579943cbc6aa",72792usize,"2b4a28c5bf0eb7c1770d09caed04632dcf8f3147ac05c80919ac0b61858889b8"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_rang_throw_5.wav","754d9a550ff76a5d89270be3e73738580f0ddcb88502d8889b7340ba4aadcc92",72792usize,"e61d388a26f4bffb36f423125c9cab07b6e11632667d51f9d4bbec3ce2ebf452"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_rang_throw_6.wav","47f093d4a61df5ce5c25e158a93ed613a01a14ebf12dc47cacba04affdbbf22e",56616usize,"48ff8bf0473c8932bda284ebae055a2950cc06ff466105e025477500db64c3ff"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_rang_throw_7.wav","5c4035d5544c32db805184c672955ab049eed027ac799e2c87776a9589d4a0e8",56616usize,"f5a6fa76e983d6c246026af1eadadf8351c2130112f379dea7f7475b550ad484"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_roundwin.wav","817598879b0f04de0e6d87b5a02894ba5b8606c197f952ecb414761cd60bfb3c",881592usize,"aa68ef592a17ab96f1129b7b194d63bb8b2fe33d60c1e17352b0581802e0cb83"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_targetmove_1.wav","dd17f6cfd7c9a1caa80f8edffecef6059225ec48a594ab45a661b12efd2a6cba",28308usize,"699b3f4ecc1bfb2d7d8d64372bca0ad26795148145c06acc96d751a536838d43"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_targetmove_2.wav","b2522f60bf55f4134b5fc9b2c6db3c8affc4d96c28b7e3e2359417da914ac677",97056usize,"605c7740167ef20fe1167d74636e829b4f2c4db86fb0e38525b2ca2224e6b414"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_targetmove_3.wav","877d1c0dff782d79ba617cc395c34e33ef427dd94b5a4f722b4f8460dc451606",84924usize,"aec675c49772247698ba3b50625fc88a0264da3a3fe53ce2620ada4648c9b175"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_targetretreat_1.wav","c54b42ac878f2eca708b4b87a0e88510073c9b8ddef1ea2331079b7981289bb9",80880usize,"b3d242ef4001c4d7d0c9fe48f80c3d6462905ac1f3017c27695d203aa3b08f16"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_thunderender_activate.wav","52ab7590947fe2ba96cc59c150947a1925c4b6dcd1886af201aa7eeef448c9f8",84924usize,"f799c21a8d1b0d9d25c772164cb766841bbbb081eeccf50c21659a8dab8b7f24"),
        ("com.krome.BoomerangBlast-iOS4.2-(Clutch-2.0.4).ipa","Payload/BB.app/BundlePacks/Audio/SFX/bbfx_thunderender_fire.wav","5d52245a0d9da52e9396777a5cd78a59c01d966108cd5db19f3f5e71d249a9da",133452usize,"8ea75ab1f5ea684da22f70fa9d0d4a00778ca3a29796531159409931739019e2"),
        ("Mystery.Agency.Secrets.of.the.Orient-v1.0.ipa","Payload/MA_II.app/Data-Global/sfx/ATMO_IN_Bidde_VAR_1_PART2_wind_short.wav","711600b6a8b9adb38c4f2dccc247db4deb46cfb5df8a3aec7dc7a1f25619fb2e",371736usize,"3789d06813e9e1cc2a68ea1929a81898d8ab6b0cacdda9fafbdfbfe42284063a"),
        ("Mystery.Agency.Secrets.of.the.Orient-v1.0.ipa","Payload/MA_II.app/Data-Global/sfx/ATMO_IN_Bidde_VAR_5_PART2_car_short.wav","b4c59a37ff066dc60e90116bbe9b536fbf7956b9acf4110d67e0c1d6a99b7e73",444624usize,"d3a010ddf368c675b631537a49cad2b212fa4c344e15223145f05f16dbf819cd"),
        ("Mystery.Agency.Secrets.of.the.Orient-v1.0.ipa","Payload/MA_II.app/Data-Global/sfx/ATMO_IN_KANALISATION_PART2_wind_water_drops_short.wav","8145455be3ac0c3bee9448ee2f19750ee688d98d2f144641574bf0de837e287c",271148usize,"9da3b8ea931fa99f6659dc4f65e06ba0b50d56ed49d1b116b148c0a3ec4b56a3"),
        ("Mystery.Agency.Secrets.of.the.Orient-v1.0.ipa","Payload/MA_II.app/Data-Global/sfx/ATMO_IN_KANALISATION_PART2_wind_water_drops_short_2.wav","778763f4cb26151e9bb4907d1bec06559f3b6e4fb3d099b1d5b1c5b05ac79fcb",251868usize,"03d11053fc0cdf27ab1f69319d2bb0d25ac5983ba1f447f2e3a22f106fe65b11"),
        ("Mystery.Agency.Secrets.of.the.Orient-v1.0.ipa","Payload/MA_II.app/Data-Global/sfx/ATMO_OUT_LANDSCH_VAR1_PART2_leaves_short.wav","546479840974306c7b7c8f1b419d2d950ed451273889597c67cac5c5d7006897",414336usize,"d165d24973a28d1f1103dbff14dcf8a69db10d47999627ced02bb51bd790be95"),
        ("Mystery.Agency.Secrets.of.the.Orient-v1.0.ipa","Payload/MA_II.app/Data-Global/sfx/Catacomb_part_B_wind_short.wav","63aea6888ecd6f180dd72b3c5e01748818ee1ed5f7b9bb196882dc06633aafce",225124usize,"bf1827da109d6ac88cb788c0cba0189e3801ec0903fb54e577c4b731d545a033"),
        ("Mystery.Agency.Secrets.of.the.Orient-v1.0.ipa","Payload/MA_II.app/Data-Global/sfx/Catacomb_part_B_wind_short_2.wav","3a38fb8044311fd800409c0f950341cfda0116b8791a465afbc14563a9abbc41",292068usize,"7ddfb7086d4d9ad5847e4b690ba046d92c2b4737a1c1a72280e4ebeadb9bbff9"),
        ("Mystery.Agency.Secrets.of.the.Orient-v1.0.ipa","Payload/MA_II.app/Data-Global/sfx/MG_Dance_hit.wav","f04d6609826fb3732dd18b83da402f3624868fa76baa32f32384d1f426c4ab4b",57600usize,"0ed7f40c5a331d4284ef49c5f3f00423f601b6464beaf075bed298e23e69efb5"),
        ("Mystery.Agency.Secrets.of.the.Orient-v1.0.ipa","Payload/MA_II.app/Data-Global/sfx/Willow_Creek_part_B_car_short.wav","8dba8e4147efed5bf3df7d8bc96984d753dedc2c3c0a46ea5c44b0e7c9758e43",558592usize,"d4cb0e0186963153311163cceb18d774a3397b5cfe5a4a04f941ea1e3b766c04"),
        ("Mystery.Agency.Secrets.of.the.Orient-v1.0.ipa","Payload/MA_II.app/Data-Global/sfx/Willow_Creek_part_B_car_short_2.wav","45b94613dc671fcba05c412925279fc65125ebbda94aa9e3dcc0c432edbd4f60",556636usize,"28688f6a633991300d641de35b44707f3d163c0c2e54270a23fb6e2f1aaf3b74"),
        ("Mystery.Agency.Secrets.of.the.Orient-v1.0.ipa","Payload/MA_II.app/Data-Global/sfx/action_click_out_wood.wav","d8d8f2200ccbe1f27590193c8339b2479ad2060cd51668da57d21f33bc4f6210",9216usize,"c1f99c6c3820fca92a64f1ee191fe959e09e5931f74127b4565032c970b9e2e6"),
        ("Mystery.Agency.Secrets.of.the.Orient-v1.0.ipa","Payload/MA_II.app/Data-Global/sfx/action_crystal_sparkle_6027-44-1.wav","404afc1e83e3424b37b2b28284cb96dcc8aab8d1b4b03c119d0213bde7bd084f",350208usize,"930fde82e03848cf12c9ab81c29532358ded85c20e7883cf59c7594b07af7e13"),
        ("Mystery.Agency.Secrets.of.the.Orient-v1.0.ipa","Payload/MA_II.app/Data-Global/sfx/action_diode_blink_WB02-66-2.wav","1178a9f980dddc844104d6c900605ac6e32b64e1bc3fcfff3e8bbdce32adc496",5760usize,"b10b09819b8144cef47e19815688d77ae77bb5d94a183d9d0da4020804cb7c62"),
        ("Mystery.Agency.Secrets.of.the.Orient-v1.0.ipa","Payload/MA_II.app/Data-Global/sfx/action_dust_explode_6039_51_3.wav","fa4a107a2a589c78c20d37f6d2d0bc91e62a4e12324771f225c3db16393e2d6e",54648usize,"7c59febf764edf0bbecacec987cf89ac539a419a9ceb4bfa7ca8440a77ee0001"),
        ("Mystery.Agency.Secrets.of.the.Orient-v1.0.ipa","Payload/MA_II.app/Data-Global/sfx/action_glass_move.wav","9be31eabbf1364db80f2c565abdc8fde39b8ed1f21086b686fab31d823c64840",12672usize,"86ab43f72a40763336a306488e1aab194fd71f750b7dbd69e2bedb9a6204a84e"),
        ("Mystery.Agency.Secrets.of.the.Orient-v1.0.ipa","Payload/MA_II.app/Data-Global/sfx/action_turn_page_paper_long.wav","1cb63495229b737069c45492effd9590c256fc3979eb461aba7c25bde7a25bf3",118656usize,"ae18dbbcabd6611112a8510419d582049b4d21bc7e6af0498e689ac5c83548b6"),
        ("Mystery.Agency.Secrets.of.the.Orient-v1.0.ipa","Payload/MA_II.app/Data-Global/sfx/animal_cat_6003_39_2.wav","c225fd9c833be09e253834b584592b6c06a4006dcb64abe42fba691231c06fea",43776usize,"75ef99bb281b3948f59ba534eed6a1924a3ea898dac6758f7998756c930a4917"),
        ("Mystery.Agency.Secrets.of.the.Orient-v1.0.ipa","Payload/MA_II.app/Data-Global/sfx/animal_cat_6003_39_3.wav","ea963cbf2519817933fc2f51f8ba85c218c1deb43f078fa9a9715e22cff98c84",39168usize,"2025df79c27db9c0cefa766480d53ac65ef0d4fc45ff06ec5acbe655321f38ad"),
        ("Mystery.Agency.Secrets.of.the.Orient-v1.0.ipa","Payload/MA_II.app/Data-Global/sfx/animal_rats_call_cheep.wav","031dc0e8178122cfb40849cfa95b8ad51f6198bed15ec263c72c5eac6a9a5bfc",74996usize,"a3a3799afe1673c3b46ecca12c39ffdd5eabaa9c1c11d558d57f514ca15dedcf"),
        ("Mystery.Agency.Secrets.of.the.Orient-v1.0.ipa","Payload/MA_II.app/Data-Global/sfx/atmo_bueroatmo_office.wav","a3646d291138bc406f2f2b63dbe80a6c69e3b110d9b975aaa7072868b5e6ba14",882000usize,"f5bdeec53da27f4cf7a7b03cee417a83531e74df1bfb147897c65b6e1864a864"),
        ("Mystery.Agency.Secrets.of.the.Orient-v1.0.ipa","Payload/MA_II.app/Data-Global/sfx/atmo_dummy_aussen_part1_barking_dog_short.wav","284c200c4d778b0365f1c54f90ce93608a00c77e786f85b7f0d642e46b696f15",136368usize,"dfdbeffe604f229b876a789208c44987ee5793dc7554bca8805ff6288dcb4748"),
        ("Mystery.Agency.Secrets.of.the.Orient-v1.0.ipa","Payload/MA_II.app/Data-Global/sfx/bestaetigung_drop_hit_wood_button.wav","39a5377d2328fae4d1731593408b7fd5a44d21328ae77ba5264b17256713353d",5824usize,"443f4f703d9db2463788c9ca29577b5ff6380ae2e1956c06339165f19513d4b4"),
        ("Mystery.Agency.Secrets.of.the.Orient-v1.0.ipa","Payload/MA_II.app/Data-Global/sfx/bus_drive_by_6033_4_1.wav","b2e0643c9b69577c1f9aa037f16dc235463f3867f2dedd7eff49a4a926ca1851",1122048usize,"a01b29e02a7dceceebfd70620ccee385b809dadb0f2c57dd950a35ad4f2c2b4a"),
        ("Mystery.Agency.Secrets.of.the.Orient-v1.0.ipa","Payload/MA_II.app/Data-Global/sfx/minigame_stoneplate1_move.wav","08d9c5bf4087e557ce14eb9dc7abc294458f8b5d7f387e2898f5713aa6bb4bac",23040usize,"b204082a6cf8ab5137b529e736a3183278990ccd5751edd53c4d49427ea8ef62"),
        ("Mystery.Agency.Secrets.of.the.Orient-v1.0.ipa","Payload/MA_II.app/Data-Global/sfx/minigame_stoneplate2_move.wav","494027d026b45995bdc9087a839c3e18124013c13ef655839b2ca5e088124eac",19584usize,"20046392ccb3d8c1c2a3c30ee92c7d343a12cb76a95c36c79c69a87312678c30"),
        ("Mystery.Agency.Secrets.of.the.Orient-v1.0.ipa","Payload/MA_II.app/Data-Global/sfx/object_glass_vial_liquid.wav","fee8edef57b493a9d63055f0d578599b0e49a9158a26a7ee03026627715986d2",27648usize,"6a7e71c3e52dd81f39f20f74dd81dec66871269467f4fe2b9bbb24bd0e1fbca3"),
        ("Mystery.Agency.Secrets.of.the.Orient-v1.0.ipa","Payload/MA_II.app/Data-Global/sfx/scene_clock_tick.wav","d14cfadc1245c297a5fb62ed260127e4eae27d2fbd718e40b2384780aac6e736",135936usize,"13b4925cd8e832e2f1a51099ccd0cd7ed84009ce8f191c1b3c5b8a8a1ef2ea3c"),
        ("Mystery.Agency.Secrets.of.the.Orient-v1.0.ipa","Payload/MA_II.app/Data-Global/sfx/undo_drop_hit_button.wav","281c3d5572b8aab8e5db6837d78bc6303712654203f39210ab25519fa428d55f",12672usize,"6bda65f1f465b102c4bd9a7efbfd604cfb0628c9d3c5602f1454f111cfd7d7ca"),
        ("Mystery.Agency.Secrets.of.the.Orient-v1.0.ipa","Payload/MA_II.app/Data-Global/sfx/wind_chime_6037_94_1.wav","9ef39e6c24b86a6804e4e1e585dfee16c4e34a582f8790517e78fb23fbd441cb",1294848usize,"cf656947585c9069cfd4bdddfcc537bd14e0aba6e545838226613890836d1d3c"),
        ("Mystery.Agency.Secrets.of.the.Orient-v1.0.ipa","Payload/MA_II.app/Data-Global/sfx/zwinker_click_button.wav","83c84191066fa997a6231ecb66266315b22db6b75c690ffd6610809c0be6c17f",12672usize,"fd1bc2bd4f8c55cc5aafa278e57fc75608bd2f2f76c3dee221b308e7cc0dfacf"),
        ("Ski Jumping Winter Sports 2011 - Below IOS 7.ipa","Payload/SkiJumping.app/files/sfx/applause_6013-42-1.wav","75dea86617aaeef88f848cb0e914ae4aee5fc5bba07169e0b1c02327a07bbf00",339560usize,"f8ecc7f96c26743f03f72fe2fec94fce9d8d60250b254384c1bc7b57a9b887af"),
        ("Ski Jumping Winter Sports 2011 - Below IOS 7.ipa","Payload/SkiJumping.app/files/sfx/background_wind_light_6036-66.wav","c789e5e9e0b1c0a251b63983012718b40fc53a3a4fc77f3daddf5bb4eb104b81",282476usize,"cd72c30ddd15711b6c4fb0cbfa5122b999ae2dcd5fd6f9d0e68a9e2c32fb9cf0"),
        ("Ski Jumping Winter Sports 2011 - Below IOS 7.ipa","Payload/SkiJumping.app/files/sfx/background_wind_strong_6040-95.wav","bbf0e1f1f2593bdc8a485547681a7f8df519000cf7a804cab12a0c91ea3e9c3a",449592usize,"3b97c5b1566528a9c2fed7f82228c08e0a692dad93563d09add98dc5986421a2"),
        ("Ski Jumping Winter Sports 2011 - Below IOS 7.ipa","Payload/SkiJumping.app/files/sfx/bestaetigung_drop_hit_wood_button.wav","618a4926c1a0a07ca037632e5d68bf770f6f7dea1001ba766aa3f56ceec344fb",5824usize,"888b21522475ee4e7824017db82ec88ee332552514d8ed029f775e89d91a9865"),
        ("Ski Jumping Winter Sports 2011 - Below IOS 7.ipa","Payload/SkiJumping.app/files/sfx/cowbell_6027-16-2.wav","d140d171d5e4220f77692c93e6e36fbded6750ff7e423f55e997639840c60e3d",172080usize,"6cc289a1b68d336275a864359bf4bee4fc2917d86e8f735cde3d47384f197d0d"),
        ("Ski Jumping Winter Sports 2011 - Below IOS 7.ipa","Payload/SkiJumping.app/files/sfx/cowbell_6027-16-2_muted.wav","4bb14611fcc9e911512052165f959e832d05f32c12f4773fd6ad6cada70c7215",172112usize,"23ab043db028f67823e3c9948b56dbec4a1ac93f55df89c87fa75616a7f4024a"),
        ("Ski Jumping Winter Sports 2011 - Below IOS 7.ipa","Payload/SkiJumping.app/files/sfx/sfx_aufsetzen.wav","68c79a9057ee0c9489c64451da2e684dcfe0fc0668f8370d034101cada2f8243",62530usize,"cd85412efbc64b3906fd792e11dd07fed2b7d2525352f5a057e6a3df4990449d"),
        ("Ski Jumping Winter Sports 2011 - Below IOS 7.ipa","Payload/SkiJumping.app/files/sfx/sfx_signal.wav","9777a5a39686ba0c2833dea25828fe9a730003b7ea017e3bb5603aa67d151da9",83752usize,"66a847cb756fcffea21b54b669037b5d95603a642e9e27aa19e2eb03ec6fb9b5"),
        ("Ski Jumping Winter Sports 2011 - Below IOS 7.ipa","Payload/SkiJumping.app/files/sfx/sfx_signal_lights_green.wav","2981a7867be6034c0ac2ae1056a8623a9ed7348bebec7fb396fac7abcc68c61a",23836usize,"73941479654375b8a395026364052ca2fc9f3b58b3cc9cc4686bf6f7d200ea5f"),
        ("Ski Jumping Winter Sports 2011 - Below IOS 7.ipa","Payload/SkiJumping.app/files/sfx/sfx_signal_lights_red_yellow.wav","62d784b1ac05f97b82bef17657ad9fef3525d350f7517576f62dd57e70d56a86",28604usize,"45c41312559dc6a0e317720af39e89a3d3b941c07990260f56520234517ca3e3"),
        ("Ski Jumping Winter Sports 2011 - Below IOS 7.ipa","Payload/SkiJumping.app/files/sfx/sfx_sturz.wav","2baf248ef35259dae50eecb719e7162911242c43d3dfafb031a1505ec87e5504",106788usize,"2f43e8deb332c4cce728ada8d8c8338b2e8850f66866a902bfe1809a5383afdd"),
        ("Ski Jumping Winter Sports 2011 - Below IOS 7.ipa","Payload/SkiJumping.app/files/sfx/skiing_jump_scratch_6031-59-1.wav","0d4ea4901ac18ff986930ab1ffb7d2369fccb26e7936cd4b1da59c943c0f5256",35512usize,"56937713d97c25fe3105592c22f446a4517e6d631e099866c0890bd01de87b6b"),
        ("Ski Jumping Winter Sports 2011 - Below IOS 7.ipa","Payload/SkiJumping.app/files/sfx/skiing_loop_6031-59-2.wav","6e8c43a9b9c162b7a0f3bdaa3e10fd550845ab302ce5e8e39e3927324cf5ef76",28788usize,"371dbdd7e3e19d0db008c1fab2efc6d5916321500e0c3b928320a1121a86f7b4"),
        ("Ski Jumping Winter Sports 2011 - Below IOS 7.ipa","Payload/SkiJumping.app/files/sfx/skiing_loop_hill_6031-59-2.wav","23873630da399459f0cdf2288f8db75fa212e4a16a5fe161c7a50352b06b0e6e",43004usize,"88653ee55c07e469070aed51bf41df851d6f86927d0792e65500bc72e7f73294"),
        ("Ski Jumping Winter Sports 2011 - Below IOS 7.ipa","Payload/SkiJumping.app/files/sfx/skiing_loop_scratch_6031-59-2.wav","a8ca6f7348052df38f869468b00872b24831984e8faefddb57750abc664b429e",31048usize,"639a0474a9a33f14557a43882675a7bdb7c900cf96459310a1fe7607bf8a20d1"),
        ("Ski Jumping Winter Sports 2011 - Below IOS 7.ipa","Payload/SkiJumping.app/files/sfx/skiing_stop_6031-61-1.wav","2a0180f31fbec27e1b41872a8310d4192b4123edba81afec2a151a243fe69714",86944usize,"a1dd4d1a22f2be420447b916e13223d128cb8bd2e4ce42c3f5b67e0c1ca00ecb"),
        ("Ski Jumping Winter Sports 2011 - Below IOS 7.ipa","Payload/SkiJumping.app/files/sfx/spinner_6032-67-4.wav","a19d94f8d3d58e28dce603ff0faeb24697f7bffb51fd1dfe6f169f84e27aeedc",208520usize,"2b6a4b4388587ab23c34c68006cb4e78cfd6e9332af132e2437568bbc0a78632"),
        ("Ski Jumping Winter Sports 2011 - Below IOS 7.ipa","Payload/SkiJumping.app/files/sfx/spinner_6032-67-4_muted.wav","a3d0cf35ba5f486b19eb5a69888d6b4c7c8b97027abd9203cf88b36ae937ceb5",208556usize,"67dba913e1668c85ac1a1d6f18212268c6230071e30ece11240c03ee273a3143"),
        ("Ski Jumping Winter Sports 2011 - Below IOS 7.ipa","Payload/SkiJumping.app/files/sfx/toot_6032-67-3.wav","a99a33514e6ceac760a7267d03b590fdb820e2ca7263e8e576ae25bb6c4b07cc",74920usize,"16f5a9665737b05781a59f6a4915f05f2c242c979195752a915b80f894fa121d"),
        ("Ski Jumping Winter Sports 2011 - Below IOS 7.ipa","Payload/SkiJumping.app/files/sfx/toot_6032-67-3_muted.wav","5cdf93c9fff9130f2b140f9c95eb69f1daa08fc333217c3971da62088ed90392",74948usize,"69ad879ac97fa529736f7f9cdbb378229c2ff1c5de6f3991a551e121b4beb5fd"),
    ] {
        let mut z=zip::ZipArchive::new(std::fs::File::open(base.join(file)).unwrap()).unwrap();
        let mut b=Vec::new();
        z.by_name(resource).unwrap().read_to_end(&mut b).unwrap();
        assert_eq!(format!("{:x}",Sha256::digest(&b)), encoded);
        let result=ms_wave(&b).unwrap().unwrap();
        assert_eq!(result.bytes.len(),n,"{resource}");
        if format!("{:x}",Sha256::digest(&result.bytes))!=pcm { mismatch+=1; }
    }
    assert_eq!(mismatch,0,"PCM differences vs reference");
}
