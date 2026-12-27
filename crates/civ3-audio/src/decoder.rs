//! Audio file decoding via `symphonia` (WAV PCM/8-bit/16-bit/ADPCM and MP3).
//!
//! Short WAV sound effects are decoded into memory ([`DecodedWav`]) alongside
//! RIFF `smpl` loop/root-note metadata. MP3 music and large streaming WAVs are
//! decoded incrementally packet-by-packet via [`StreamDecoder`] so large files
//! never block startup or consume megabytes of uncompressed PCM.

use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use symphonia::core::audio::{Audio, GenericAudioBufferRef};
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::codecs::CodecParameters;
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::Time;

use crate::dsp::clamp_i16;

#[derive(Debug, Clone)]
pub struct DecodeError(pub String);

impl core::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DecodeError {}

/// Error returned by cheap header-only file validation on the caller thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeError {
    FileOpen(String),
    InvalidFormat(String),
}

/// Metadata extracted cheaply from an audio file header without decoding PCM.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AudioProbe {
    pub duration_ms: u32,
}

fn probe_wav_file(file: &mut File) -> Result<AudioProbe, ProbeError> {
    file.seek(SeekFrom::Start(0))
        .map_err(|e| ProbeError::FileOpen(format!("seek wav: {e}")))?;
    let mut riff = [0u8; 12];
    file.read_exact(&mut riff)
        .map_err(|e| ProbeError::InvalidFormat(format!("truncated RIFF header: {e}")))?;
    if &riff[0..4] != b"RIFF" || &riff[8..12] != b"WAVE" {
        return Err(ProbeError::InvalidFormat("not a RIFF WAVE file".into()));
    }

    let mut fmt_tag: Option<u16> = None;
    let mut channels: u16 = 0;
    let mut sample_rate: u32 = 0;
    let mut avg_bytes_per_sec: u32 = 0;
    let mut block_align: u16 = 0;
    let mut fact_samples: u32 = 0;
    let mut data_bytes: Option<u32> = None;

    for _ in 0..64 {
        let mut hdr = [0u8; 8];
        match file.read_exact(&mut hdr) {
            Ok(()) => {}
            Err(_) => break,
        }
        let tag = &hdr[0..4];
        let size = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
        let padded_size = u64::from(size) + u64::from(size & 1);

        if tag == b"fmt " && size >= 16 {
            let mut fmt = [0u8; 16];
            file.read_exact(&mut fmt)
                .map_err(|e| ProbeError::InvalidFormat(format!("truncated fmt chunk: {e}")))?;
            fmt_tag = Some(u16::from_le_bytes([fmt[0], fmt[1]]));
            channels = u16::from_le_bytes([fmt[2], fmt[3]]);
            sample_rate = u32::from_le_bytes([fmt[4], fmt[5], fmt[6], fmt[7]]);
            avg_bytes_per_sec = u32::from_le_bytes([fmt[8], fmt[9], fmt[10], fmt[11]]);
            block_align = u16::from_le_bytes([fmt[12], fmt[13]]);
            let rem = padded_size.saturating_sub(16);
            if rem > 0 {
                let _ = file.seek(SeekFrom::Current(rem as i64));
            }
        } else if tag == b"fact" && size >= 4 {
            let mut fb = [0u8; 4];
            if file.read_exact(&mut fb).is_ok() {
                fact_samples = u32::from_le_bytes(fb);
            }
            let rem = padded_size.saturating_sub(4);
            if rem > 0 {
                let _ = file.seek(SeekFrom::Current(rem as i64));
            }
        } else if tag == b"data" {
            data_bytes = Some(size);
            if fmt_tag.is_some() {
                break;
            }
            let _ = file.seek(SeekFrom::Current(padded_size as i64));
        } else {
            let _ = file.seek(SeekFrom::Current(padded_size as i64));
        }

        if fmt_tag.is_some() && data_bytes.is_some() {
            break;
        }
    }

    let Some(tag) = fmt_tag else {
        return Err(ProbeError::InvalidFormat("WAV missing fmt chunk".into()));
    };
    let Some(bytes) = data_bytes else {
        return Err(ProbeError::InvalidFormat("WAV missing data chunk".into()));
    };
    if channels == 0 || sample_rate == 0 {
        return Err(ProbeError::InvalidFormat("WAV invalid channels/sample_rate".into()));
    }

    let duration_ms = if (tag == 1 || tag == 3) && block_align > 0 {
        let frames = u64::from(bytes) / u64::from(block_align);
        ((frames * 1000) / u64::from(sample_rate)) as u32
    } else if fact_samples > 0 {
        ((u64::from(fact_samples) * 1000) / u64::from(sample_rate)) as u32
    } else if avg_bytes_per_sec > 0 {
        ((u64::from(bytes) * 1000) / u64::from(avg_bytes_per_sec)) as u32
    } else {
        0
    };
    Ok(AudioProbe { duration_ms })
}

fn mpeg_bitrate_kbps(version: u8, layer: u8, idx: usize) -> u32 {
    const V1_L1: [u32; 16] = [0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448, 0];
    const V1_L2: [u32; 16] = [0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 0];
    const V1_L3: [u32; 16] = [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0];
    const V2_L1: [u32; 16] = [0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256, 0];
    const V2_L23: [u32; 16] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0];
    if idx >= 15 {
        return 0;
    }
    match (version, layer) {
        (3, 3) => V1_L1[idx],
        (3, 2) => V1_L2[idx],
        (3, 1) => V1_L3[idx],
        (0 | 2, 3) => V2_L1[idx],
        (0 | 2, 1 | 2) => V2_L23[idx],
        _ => 0,
    }
}

fn probe_mp3_file(file: &mut File) -> Result<AudioProbe, ProbeError> {
    let file_len = file
        .metadata()
        .map_err(|e| ProbeError::FileOpen(format!("stat mp3: {e}")))?
        .len();
    if file_len < 4 {
        return Err(ProbeError::InvalidFormat("MP3 file too short".into()));
    }
    file.seek(SeekFrom::Start(0))
        .map_err(|e| ProbeError::FileOpen(format!("seek mp3: {e}")))?;

    let mut id3 = [0u8; 10];
    let mut audio_start = 0u64;
    if file.read_exact(&mut id3).is_ok()
        && &id3[0..3] == b"ID3"
        && ((id3[6] | id3[7] | id3[8] | id3[9]) & 0x80) == 0
    {
        let tag_size = (u64::from(id3[6]) << 21)
            | (u64::from(id3[7]) << 14)
            | (u64::from(id3[8]) << 7)
            | u64::from(id3[9]);
        let footer = if (id3[5] & 0x10) != 0 { 10 } else { 0 };
        audio_start = 10u64.saturating_add(tag_size).saturating_add(footer);
    }

    file.seek(SeekFrom::Start(audio_start.min(file_len)))
        .map_err(|e| ProbeError::FileOpen(format!("seek mp3 frames: {e}")))?;
    let mut buf = vec![0u8; 16_384.min(file_len.saturating_sub(audio_start) as usize)];
    let n = file
        .read(&mut buf)
        .map_err(|e| ProbeError::FileOpen(format!("read mp3 header: {e}")))?;
    let scan = &buf[..n];

    for i in 0..scan.len().saturating_sub(3) {
        let h0 = scan[i];
        let h1 = scan[i + 1];
        let h2 = scan[i + 2];
        if h0 != 0xFF || (h1 & 0xE0) != 0xE0 {
            continue;
        }
        let version = (h1 >> 3) & 3;
        let layer = (h1 >> 1) & 3;
        let br_idx = ((h2 >> 4) & 0x0F) as usize;
        let sr_idx = ((h2 >> 2) & 0x03) as usize;
        if version == 1 || layer == 0 || br_idx == 15 || sr_idx == 3 {
            continue;
        }
        let kbps = mpeg_bitrate_kbps(version, layer, br_idx);
        let frame_offset = audio_start.saturating_add(i as u64);
        let audio_bytes = file_len.saturating_sub(frame_offset);
        let duration_ms = if kbps > 0 {
            ((audio_bytes.saturating_mul(8)) / u64::from(kbps)) as u32
        } else {
            0
        };
        return Ok(AudioProbe { duration_ms });
    }

    Err(ProbeError::InvalidFormat("no MPEG audio sync header found".into()))
}

/// Validates a WAV or MP3 file header cheaply without decoding the audio payload.
pub fn probe_audio_header(path: &Path, expect_mp3: bool) -> Result<AudioProbe, ProbeError> {
    let mut file =
        File::open(path).map_err(|e| ProbeError::FileOpen(format!("{}: {e}", path.display())))?;
    if expect_mp3 {
        probe_mp3_file(&mut file).or_else(|_| probe_wav_file(&mut file))
    } else {
        probe_wav_file(&mut file).or_else(|_| probe_mp3_file(&mut file))
    }
}

/// Validates an `.amb` container header cheaply without parsing MIDI or decoding child WAVs.
pub fn probe_amb_header(path: &Path) -> Result<(), ProbeError> {
    let mut file =
        File::open(path).map_err(|e| ProbeError::FileOpen(format!("{}: {e}", path.display())))?;
    let mut buf = [0u8; 64];
    let n = file
        .read(&mut buf)
        .map_err(|e| ProbeError::FileOpen(format!("{}: {e}", path.display())))?;
    let slice = &buf[..n];
    let start = slice.iter().position(|&b| b != 0).unwrap_or(slice.len());
    if slice.len().saturating_sub(start) < 4 {
        return Err(ProbeError::InvalidFormat("empty or truncated .amb file".into()));
    }
    let tag = &slice[start..start + 4];
    if matches!(
        tag,
        b"prgm" | b"kmap" | b"glbl" | b"chnl" | b"trak" | b"ctrl" | b"MThd"
    ) {
        Ok(())
    } else {
        Err(ProbeError::InvalidFormat(format!("unexpected .amb leading tag {tag:?}")))
    }
}

/// Preloaded decoded WAV sound effect in signed 16-bit PCM.
#[derive(Clone, Debug)]
pub struct DecodedWav {
    pub sample_rate: u32,
    pub channels: u16,
    /// Interleaved `i16` samples (`frames * channels`).
    pub samples: Vec<i16>,
    /// Optional RIFF `smpl` loop range `(start_frame, end_frame_exclusive)`.
    pub loop_range: Option<(usize, usize)>,
    /// Unity MIDI root note from RIFF `smpl` chunk (default 60 = middle C,
    /// matching `sound.dll` `0x10033D59`).
    pub root_note: u8,
}

impl DecodedWav {
    pub fn frame_count(&self) -> usize {
        if self.channels == 0 {
            0
        } else {
            self.samples.len() / usize::from(self.channels)
        }
    }

    pub fn duration_ms(&self) -> u32 {
        if self.sample_rate == 0 {
            return 0;
        }
        ((self.frame_count() as u64 * 1000) / u64::from(self.sample_rate)) as u32
    }
}

/// Extracted RIFF container metadata (`smpl` chunk and raw `data` slice for
/// format `0x55` MP3-in-WAV fallback).
struct RiffMeta {
    loop_range: Option<(usize, usize)>,
    root_note: u8,
    format_tag: u16,
    data_range: Option<(usize, usize)>,
}

fn inspect_riff_metadata(bytes: &[u8]) -> RiffMeta {
    let mut meta = RiffMeta {
        loop_range: None,
        root_note: 60,
        format_tag: 0,
        data_range: None,
    };
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return meta;
    }
    let mut pos = 12usize;
    while pos + 8 <= bytes.len() {
        let tag = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        let payload_start = pos + 8;
        let payload_end = payload_start.saturating_add(size).min(bytes.len());
        let payload = &bytes[payload_start..payload_end];

        if tag == b"fmt " && payload.len() >= 2 {
            meta.format_tag = u16::from_le_bytes([payload[0], payload[1]]);
        } else if tag == b"data" {
            meta.data_range = Some((payload_start, payload_end));
        } else if tag == b"smpl" && payload.len() >= 36 {
            // RIFF smpl chunk:
            // +12: dwMIDIUnityNote, +28: cSampleLoops, +36: loop structs (24 bytes each:
            // +8: dwStart, +12: dwEnd inclusive). Matches sound.dll 0x10033CDB..0x10033D46.
            let unity = u32::from_le_bytes([
                payload[12],
                payload[13],
                payload[14],
                payload[15],
            ]);
            if unity <= 127 {
                meta.root_note = unity as u8;
            }
            let num_loops = u32::from_le_bytes([
                payload[28],
                payload[29],
                payload[30],
                payload[31],
            ]);
            if num_loops > 0 && payload.len() >= 36 + 16 {
                let start = u32::from_le_bytes([
                    payload[36 + 8],
                    payload[36 + 9],
                    payload[36 + 10],
                    payload[36 + 11],
                ]) as usize;
                let end = u32::from_le_bytes([
                    payload[36 + 12],
                    payload[36 + 13],
                    payload[36 + 14],
                    payload[36 + 15],
                ]) as usize;
                if end >= start {
                    meta.loop_range = Some((start, end + 1));
                }
            }
        }

        let advance = 8usize.saturating_add(size).saturating_add(size & 1);
        if advance == 0 || pos.saturating_add(advance) <= pos {
            break;
        }
        pos = pos.saturating_add(advance);
    }
    meta
}

fn open_symphonia(
    source: Box<dyn MediaSource>,
    ext_hint: Option<&str>,
) -> Result<(Box<dyn FormatReader>, Box<dyn AudioDecoder>, u32, u32, u16, Option<u64>), DecodeError> {
    let mss = MediaSourceStream::new(source, MediaSourceStreamOptions::default());
    let mut hint = Hint::new();
    if let Some(ext) = ext_hint {
        hint.with_extension(ext);
    }
    let format = symphonia::default::get_probe()
        .probe(&hint, mss, FormatOptions::default(), MetadataOptions::default())
        .map_err(|e| DecodeError(format!("probe failed: {e}")))?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or_else(|| DecodeError("no audio track found".into()))?;
    let track_id = track.id;
    let n_frames = track.num_frames;
    let audio_params = match track.codec_params.as_ref() {
        Some(CodecParameters::Audio(p)) => p.clone(),
        _ => return Err(DecodeError("track has no audio codec parameters".into())),
    };
    let sample_rate = match audio_params.sample_rate {
        Some(0) => return Err(DecodeError("invalid audio sample rate 0".into())),
        Some(r) => r,
        None => 22_050,
    };
    let channels = audio_params
        .channels
        .as_ref()
        .map(|c| c.count() as u16)
        .unwrap_or(1)
        .max(1);
    let decoder = symphonia::default::get_codecs()
        .make_audio_decoder(&audio_params, &AudioDecoderOptions::default())
        .map_err(|e| DecodeError(format!("codec init failed: {e}")))?;
    Ok((format, decoder, track_id, sample_rate, channels, n_frames))
}

/// Decodes a whole WAV (or MP3-in-WAV) file from disk into a [`DecodedWav`].
pub fn decode_wav_file(path: &Path) -> Result<DecodedWav, DecodeError> {
    let bytes = std::fs::read(path)
        .map_err(|e| DecodeError(format!("reading {}: {e}", path.display())))?;
    decode_wav_bytes(bytes, path.extension().and_then(|e| e.to_str()))
}

/// Decodes a whole WAV (or MP3-in-WAV / MP3) buffer in memory into [`DecodedWav`].
pub fn decode_wav_bytes(bytes: Vec<u8>, ext_hint: Option<&str>) -> Result<DecodedWav, DecodeError> {
    let meta = inspect_riff_metadata(&bytes);

    let opened = open_symphonia(Box::new(Cursor::new(bytes.clone())), ext_hint).or_else(|first_err| {
        // Fallback for format 0x55 (MP3 wrapped in RIFF WAVE, e.g. CCM2 Elvis):
        // hand the raw `data` chunk payload to Symphonia's MP3 reader+decoder.
        if meta.format_tag == 0x55 {
            if let Some((start, end)) = meta.data_range {
                let mp3_bytes = bytes[start..end].to_vec();
                return open_symphonia(Box::new(Cursor::new(mp3_bytes)), Some("mp3"));
            }
        }
        Err(first_err)
    });

    let (mut format, mut decoder, track_id, mut sample_rate, mut channels, _n_frames) = opened?;
    let mut samples: Vec<i16> = Vec::new();
    let mut tmp: Vec<i16> = Vec::new();

    loop {
        let packet = match format.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(SymError::ResetRequired) => {
                decoder.reset();
                continue;
            }
            Err(_) => break,
        };
        if packet.track_id != track_id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(decoded) => {
                let spec = decoded.spec();
                let rate = spec.rate();
                if rate == 0 {
                    return Err(DecodeError("decoded packet has sample rate 0".into()));
                }
                sample_rate = rate;
                channels = (spec.channels().count() as u16).max(1);
                tmp.clear();
                decoded.copy_to_vec_interleaved(&mut tmp);
                samples.extend_from_slice(&tmp);
            }
            Err(SymError::DecodeError(_)) => continue,
            Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(_) => break,
        }
    }

    if sample_rate == 0 {
        return Err(DecodeError("invalid audio sample rate 0".into()));
    }
    let total_frames = if channels == 0 { 0 } else { samples.len() / usize::from(channels) };
    let loop_range = meta.loop_range.and_then(|(s, e)| {
        let e = e.min(total_frames);
        (s < e).then_some((s, e))
    });

    Ok(DecodedWav {
        sample_rate,
        channels,
        samples,
        loop_range,
        root_note: meta.root_note,
    })
}

/// Incremental packet-by-packet decoder for streaming MP3 music and large WAVs.
///
/// Decodes directly into contiguous planar `f32` buffers (reading Symphonia's
/// `GenericAudioBufferRef::F32` planes zero-copy for MP3) so live streaming
/// avoids `f32 -> i16 -> VecDeque -> f64` roundtrips.
pub struct StreamDecoder {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    sample_rate: u32,
    channels: u16,
    total_frames: Option<u64>,
    frames_delivered: u64,
    /// Optional backing file path for reopen fallback if `format.seek(0)` fails
    /// on malformed VBR/third-party mod MP3s.
    reopen_path: Option<PathBuf>,
    buf_l: Vec<f32>,
    buf_r: Vec<f32>,
    buf_pos: usize,
    planar_scratch: Vec<Vec<f32>>,
    eof: bool,
}

impl StreamDecoder {
    pub fn open(path: &Path) -> Result<Self, DecodeError> {
        let (format, decoder, track_id, sample_rate, channels, total_frames) =
            Self::open_file_inner(path)?;
        Ok(Self {
            format,
            decoder,
            track_id,
            sample_rate,
            channels,
            total_frames,
            frames_delivered: 0,
            reopen_path: Some(path.to_path_buf()),
            buf_l: Vec::with_capacity(2304),
            buf_r: Vec::with_capacity(2304),
            buf_pos: 0,
            planar_scratch: Vec::new(),
            eof: false,
        })
    }

    fn open_file_inner(
        path: &Path,
    ) -> Result<(Box<dyn FormatReader>, Box<dyn AudioDecoder>, u32, u32, u16, Option<u64>), DecodeError> {
        let file = File::open(path)
            .map_err(|e| DecodeError(format!("opening {}: {e}", path.display())))?;
        let ext = path.extension().and_then(|e| e.to_str());
        open_symphonia(Box::new(file), ext).or_else(|first_err| {
            // Fallback for format 0x55 (MP3 wrapped in RIFF WAVE, e.g. CCM2):
            // inspect RIFF metadata and stream the raw `data` chunk as MP3.
            let bytes = std::fs::read(path).map_err(|_| first_err.clone())?;
            let meta = inspect_riff_metadata(&bytes);
            if meta.format_tag == 0x55 {
                if let Some((start, end)) = meta.data_range {
                    let mp3_bytes = bytes[start..end].to_vec();
                    return open_symphonia(Box::new(Cursor::new(mp3_bytes)), Some("mp3"));
                }
            }
            Err(first_err)
        })
    }

    pub fn from_bytes(bytes: Vec<u8>, ext_hint: Option<&str>) -> Result<Self, DecodeError> {
        let meta = inspect_riff_metadata(&bytes);
        let opened = open_symphonia(Box::new(Cursor::new(bytes.clone())), ext_hint).or_else(
            |first_err| {
                if meta.format_tag == 0x55 {
                    if let Some((start, end)) = meta.data_range {
                        let mp3_bytes = bytes[start..end].to_vec();
                        return open_symphonia(Box::new(Cursor::new(mp3_bytes)), Some("mp3"));
                    }
                }
                Err(first_err)
            },
        );
        let (format, decoder, track_id, sample_rate, channels, total_frames) = opened?;
        Ok(Self {
            format,
            decoder,
            track_id,
            sample_rate,
            channels,
            total_frames,
            frames_delivered: 0,
            reopen_path: None,
            buf_l: Vec::with_capacity(2304),
            buf_r: Vec::with_capacity(2304),
            buf_pos: 0,
            planar_scratch: Vec::new(),
            eof: false,
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn is_eof(&self) -> bool {
        self.eof && self.buf_pos >= self.buf_l.len()
    }

    pub fn frames_delivered(&self) -> u64 {
        self.frames_delivered
    }

    pub fn duration_ms(&self) -> u32 {
        match self.total_frames {
            Some(frames) if self.sample_rate > 0 => {
                ((frames * 1000) / u64::from(self.sample_rate)) as u32
            }
            _ => 0,
        }
    }

    pub fn position_ms(&self) -> u32 {
        if self.sample_rate == 0 {
            return 0;
        }
        ((self.frames_delivered * 1000) / u64::from(self.sample_rate)) as u32
    }

    pub fn seek_ms(&mut self, ms: u32) {
        let secs = i64::from(ms / 1000);
        let nanos = (ms % 1000) * 1_000_000;
        let Some(time) = Time::try_new(secs, nanos) else {
            return;
        };
        let to = SeekTo::Time { time, track_id: Some(self.track_id) };
        if self.format.seek(SeekMode::Accurate, to).is_ok() {
            self.decoder.reset();
            self.buf_l.clear();
            self.buf_r.clear();
            self.buf_pos = 0;
            self.eof = false;
            self.frames_delivered = (u64::from(ms) * u64::from(self.sample_rate)) / 1000;
        } else if ms == 0 {
            // Reopen fallback for third-party / VBR MP3s whose format reader rejects seek(0).
            if let Some(path) = self.reopen_path.clone() {
                if let Ok((format, decoder, track_id, sample_rate, channels, total_frames)) =
                    Self::open_file_inner(&path)
                {
                    self.format = format;
                    self.decoder = decoder;
                    self.track_id = track_id;
                    self.sample_rate = sample_rate;
                    self.channels = channels;
                    self.total_frames = total_frames;
                    self.buf_l.clear();
                    self.buf_r.clear();
                    self.buf_pos = 0;
                    self.eof = false;
                    self.frames_delivered = 0;
                }
            }
        }
    }

    pub fn rewind(&mut self) {
        self.seek_ms(0);
    }

    /// Reads up to `dst_l.len().min(dst_r.len())` planar stereo `f32` frames
    /// directly into `dst_l` and `dst_r`, returning the number of frames read
    /// (`0` indicates EOF).
    pub fn read_planar_f32(&mut self, dst_l: &mut [f32], dst_r: &mut [f32]) -> usize {
        let target = dst_l.len().min(dst_r.len());
        if target == 0 {
            return 0;
        }
        let mut written = 0usize;

        // 1. Drain any buffered tail from the previous packet.
        let buffered = self.buf_l.len().saturating_sub(self.buf_pos);
        if buffered > 0 {
            let take = buffered.min(target);
            dst_l[..take].copy_from_slice(&self.buf_l[self.buf_pos..self.buf_pos + take]);
            dst_r[..take].copy_from_slice(&self.buf_r[self.buf_pos..self.buf_pos + take]);
            self.buf_pos += take;
            written += take;
            if self.buf_pos >= self.buf_l.len() {
                self.buf_l.clear();
                self.buf_r.clear();
                self.buf_pos = 0;
            }
        }

        // 2. Decode subsequent packets directly into `dst_l`/`dst_r`, spilling
        //    only the tail of the final packet into `self.buf_l`/`self.buf_r`.
        while written < target && !self.eof {
            let Some(packet) = self.next_audio_packet() else {
                self.eof = true;
                break;
            };
            match self.decoder.decode(&packet) {
                Ok(decoded) => {
                    let spec = decoded.spec();
                    let rate = spec.rate();
                    if rate > 0 {
                        self.sample_rate = rate;
                    }
                    let ch = spec.channels().count().max(1);
                    self.channels = ch as u16;
                    let rem = target - written;

                    match decoded {
                        GenericAudioBufferRef::F32(buf) => {
                            let Some(pl0) = buf.plane(0) else { continue };
                            let pl1 = buf.plane(1).unwrap_or(pl0);
                            let n = pl0.len().min(pl1.len());
                            if n == 0 {
                                continue;
                            }
                            let direct = n.min(rem);
                            dst_l[written..written + direct].copy_from_slice(&pl0[..direct]);
                            dst_r[written..written + direct].copy_from_slice(&pl1[..direct]);
                            written += direct;
                            if direct < n {
                                self.buf_l.clear();
                                self.buf_r.clear();
                                self.buf_l.extend_from_slice(&pl0[direct..n]);
                                self.buf_r.extend_from_slice(&pl1[direct..n]);
                                self.buf_pos = 0;
                            }
                        }
                        GenericAudioBufferRef::S16(buf) => {
                            const SCALE: f32 = 1.0 / 32_768.0;
                            let Some(pl0) = buf.plane(0) else { continue };
                            let pl1 = buf.plane(1).unwrap_or(pl0);
                            let n = pl0.len().min(pl1.len());
                            if n == 0 {
                                continue;
                            }
                            let direct = n.min(rem);
                            for i in 0..direct {
                                dst_l[written + i] = f32::from(pl0[i]) * SCALE;
                                dst_r[written + i] = f32::from(pl1[i]) * SCALE;
                            }
                            written += direct;
                            if direct < n {
                                self.buf_l.clear();
                                self.buf_r.clear();
                                self.buf_l.reserve(n - direct);
                                self.buf_r.reserve(n - direct);
                                for i in direct..n {
                                    self.buf_l.push(f32::from(pl0[i]) * SCALE);
                                    self.buf_r.push(f32::from(pl1[i]) * SCALE);
                                }
                                self.buf_pos = 0;
                            }
                        }
                        other => {
                            other.copy_to_vecs_planar::<f32>(&mut self.planar_scratch);
                            let Some(pl0) = self.planar_scratch.first() else { continue };
                            let pl1 = self.planar_scratch.get(1).unwrap_or(pl0);
                            let n = pl0.len().min(pl1.len());
                            if n == 0 {
                                continue;
                            }
                            let direct = n.min(rem);
                            dst_l[written..written + direct].copy_from_slice(&pl0[..direct]);
                            dst_r[written..written + direct].copy_from_slice(&pl1[..direct]);
                            written += direct;
                            if direct < n {
                                self.buf_l.clear();
                                self.buf_r.clear();
                                self.buf_l.extend_from_slice(&pl0[direct..n]);
                                self.buf_r.extend_from_slice(&pl1[direct..n]);
                                self.buf_pos = 0;
                            }
                        }
                    }
                }
                Err(SymError::DecodeError(_)) => continue,
                Err(_) => {
                    self.eof = true;
                    break;
                }
            }
        }

        self.frames_delivered = self.frames_delivered.saturating_add(written as u64);
        written
    }

    fn next_audio_packet(&mut self) -> Option<symphonia::core::packet::Packet> {
        loop {
            match self.format.next_packet() {
                Ok(Some(p)) => {
                    if p.track_id == self.track_id {
                        return Some(p);
                    }
                }
                Ok(None) => return None,
                Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    return None;
                }
                Err(SymError::ResetRequired) => {
                    self.decoder.reset();
                }
                Err(_) => return None,
            }
        }
    }

    /// Returns the next decoded stereo `f32` frame, or `None` at EOF.
    #[inline]
    pub fn next_frame_f32(&mut self) -> Option<(f32, f32)> {
        if self.buf_pos < self.buf_l.len() {
            let l = self.buf_l[self.buf_pos];
            let r = self.buf_r[self.buf_pos];
            self.buf_pos += 1;
            self.frames_delivered = self.frames_delivered.saturating_add(1);
            return Some((l, r));
        }
        let mut l = [0.0_f32; 1];
        let mut r = [0.0_f32; 1];
        if self.read_planar_f32(&mut l, &mut r) == 1 {
            Some((l[0], r[0]))
        } else {
            None
        }
    }

    /// Returns the next decoded stereo `i16` frame `(left, right)`, or `None` at EOF.
    pub fn next_frame(&mut self) -> Option<(i16, i16)> {
        let (l, r) = self.next_frame_f32()?;
        Some((clamp_i16(f64::from(l) * 32_768.0), clamp_i16(f64::from(r) * 32_768.0)))
    }
}

/// Capacity in stereo frames for each per-stream decoded planar `f32` ring
/// (`131_072` frames = `2.972 s` at 44,100 Hz, 1 MiB for left + right planes).
pub const PCM_STREAM_RING_FRAMES: usize = 131_072;

/// Refill low-water mark (~1.48 s remaining at 44,100 Hz) at which the mixer
/// wakes `civ3r-native-audio-decode` to top the stream back up to 2.97 s.
pub const PCM_STREAM_LOW_WATER_FRAMES: usize = 65_536;

#[repr(align(64))]
struct CachePaddedUsize(AtomicUsize);

/// Lock-free, `#![forbid(unsafe_code)]`, cache-line-padded SPSC planar `f32`
/// ring connecting `civ3r-native-audio-decode` (producer) to
/// `civ3r-native-audio` (consumer).
pub struct PcmStreamRing {
    left: Box<[AtomicU32]>,
    right: Box<[AtomicU32]>,
    mask: usize,
    read: CachePaddedUsize,
    write: CachePaddedUsize,
    sample_rate: AtomicU32,
    duration_ms: AtomicU32,
    auto_loop: AtomicBool,
    eof: AtomicBool,
    closed: AtomicBool,
    wake_pending: AtomicBool,
    /// Consumer-side position tracking: source frame at `base_read_cursor`.
    base_frame: AtomicU64,
    base_read_cursor: AtomicU64,
    /// Lock-free single-writer seek handshake (`read` owned only by consumer,
    /// `write` owned only by producer).
    seek_req_gen: AtomicU32,
    seek_target_ms: AtomicU32,
    seek_ack_gen: AtomicU32,
}

impl PcmStreamRing {
    pub fn new(sample_rate: u32, duration_ms: u32, auto_loop: bool) -> Self {
        Self::with_capacity(PCM_STREAM_RING_FRAMES, sample_rate, duration_ms, auto_loop)
    }

    pub fn with_capacity(
        capacity_pow2: usize,
        sample_rate: u32,
        duration_ms: u32,
        auto_loop: bool,
    ) -> Self {
        assert!(capacity_pow2.is_power_of_two() && capacity_pow2 >= 256);
        let left = (0..capacity_pow2).map(|_| AtomicU32::new(0)).collect();
        let right = (0..capacity_pow2).map(|_| AtomicU32::new(0)).collect();
        Self {
            left,
            right,
            mask: capacity_pow2 - 1,
            read: CachePaddedUsize(AtomicUsize::new(0)),
            write: CachePaddedUsize(AtomicUsize::new(0)),
            sample_rate: AtomicU32::new(sample_rate),
            duration_ms: AtomicU32::new(duration_ms),
            auto_loop: AtomicBool::new(auto_loop),
            eof: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            wake_pending: AtomicBool::new(false),
            base_frame: AtomicU64::new(0),
            base_read_cursor: AtomicU64::new(0),
            seek_req_gen: AtomicU32::new(0),
            seek_target_ms: AtomicU32::new(0),
            seek_ack_gen: AtomicU32::new(0),
        }
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.left.len()
    }

    #[inline]
    pub fn len(&self) -> usize {
        let w = self.write.0.load(Ordering::Acquire);
        let r = self.read.0.load(Ordering::Acquire);
        w.wrapping_sub(r)
    }

    #[inline]
    pub fn free(&self) -> usize {
        self.capacity().saturating_sub(self.len())
    }

    #[inline]
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn set_sample_rate(&self, rate: u32) {
        if rate > 0 {
            self.sample_rate.store(rate, Ordering::Relaxed);
        }
    }

    #[inline]
    pub fn duration_ms(&self) -> u32 {
        self.duration_ms.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn auto_loop(&self) -> bool {
        self.auto_loop.load(Ordering::Acquire)
    }

    #[inline]
    pub fn set_auto_loop(&self, enabled: bool) {
        self.auto_loop.store(enabled, Ordering::Release);
    }

    #[inline]
    pub fn is_eof(&self) -> bool {
        self.eof.load(Ordering::Acquire)
    }

    #[inline]
    pub fn set_eof(&self, eof: bool) {
        self.eof.store(eof, Ordering::Release);
    }

    #[inline]
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    #[inline]
    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
    }

    #[inline]
    pub fn try_claim_wake(&self) -> bool {
        !self.wake_pending.swap(true, Ordering::AcqRel)
    }

    #[inline]
    pub fn clear_wake(&self) {
        self.wake_pending.store(false, Ordering::Release);
    }

    /// Returns `true` when buffered frames dropped below the low-water mark and
    /// the stream has not reached EOF.
    #[inline]
    pub fn needs_refill(&self) -> bool {
        !self.is_eof() && self.len() < (self.capacity() / 2).min(PCM_STREAM_LOW_WATER_FRAMES)
    }

    /// Producer (`civ3r-native-audio-decode`): pushes up to `free()` planar frames
    /// with a single `Acquire` load and a single `Release` store.
    pub fn push_planar(&self, src_l: &[f32], src_r: &[f32]) -> usize {
        let count = src_l.len().min(src_r.len());
        if count == 0 {
            return 0;
        }
        let w = self.write.0.load(Ordering::Relaxed);
        let r = self.read.0.load(Ordering::Acquire);
        let avail = self.capacity().saturating_sub(w.wrapping_sub(r));
        let n = count.min(avail);
        if n == 0 {
            return 0;
        }
        let start = w & self.mask;
        let first = n.min(self.capacity() - start);
        for i in 0..first {
            self.left[start + i].store(src_l[i].to_bits(), Ordering::Relaxed);
            self.right[start + i].store(src_r[i].to_bits(), Ordering::Relaxed);
        }
        let second = n - first;
        for i in 0..second {
            self.left[i].store(src_l[first + i].to_bits(), Ordering::Relaxed);
            self.right[i].store(src_r[first + i].to_bits(), Ordering::Relaxed);
        }
        self.write.0.store(w.wrapping_add(n), Ordering::Release);
        n
    }

    /// Consumer (`civ3r-native-audio`): pops up to `dst_l.len().min(dst_r.len())`
    /// planar frames with a single `Acquire` load and a single `Release` store.
    pub fn pop_planar(&self, dst_l: &mut [f32], dst_r: &mut [f32]) -> usize {
        let count = dst_l.len().min(dst_r.len());
        if count == 0 {
            return 0;
        }
        let r = self.read.0.load(Ordering::Relaxed);
        let w = self.write.0.load(Ordering::Acquire);
        let avail = w.wrapping_sub(r);
        let n = count.min(avail);
        if n == 0 {
            return 0;
        }
        let start = r & self.mask;
        let first = n.min(self.capacity() - start);
        for i in 0..first {
            dst_l[i] = f32::from_bits(self.left[start + i].load(Ordering::Relaxed));
            dst_r[i] = f32::from_bits(self.right[start + i].load(Ordering::Relaxed));
        }
        let second = n - first;
        for i in 0..second {
            dst_l[first + i] = f32::from_bits(self.left[i].load(Ordering::Relaxed));
            dst_r[first + i] = f32::from_bits(self.right[i].load(Ordering::Relaxed));
        }
        self.read.0.store(r.wrapping_add(n), Ordering::Release);
        n
    }

    /// Consumer: requests an asynchronous seek to `target_ms`. While
    /// `is_seek_pending(gen)` is `true`, the consumer must not call `pop_planar`.
    pub fn request_seek_ms(&self, target_ms: u32) -> u32 {
        let prev = self.seek_req_gen.load(Ordering::Relaxed);
        let next = prev.wrapping_add(1).max(1);
        self.seek_target_ms.store(target_ms, Ordering::Relaxed);
        self.seek_req_gen.store(next, Ordering::Release);
        next
    }

    #[inline]
    pub fn is_seek_pending(&self, expected_gen: u32) -> bool {
        self.seek_ack_gen.load(Ordering::Acquire) != expected_gen
    }

    /// Producer: checks if a newer seek generation has been requested.
    #[inline]
    pub fn pending_seek(&self, last_ack_gen: u32) -> Option<(u32, u32)> {
        let req = self.seek_req_gen.load(Ordering::Acquire);
        if req != last_ack_gen {
            Some((req, self.seek_target_ms.load(Ordering::Relaxed)))
        } else {
            None
        }
    }

    /// Producer: empties buffered frames while consumer is paused on seek,
    /// without touching `read` (strict single-writer SPSC ownership).
    pub fn reset_for_seek(&self, new_base_frame: u64) {
        let r = self.read.0.load(Ordering::Acquire);
        self.write.0.store(r, Ordering::Relaxed);
        self.eof.store(false, Ordering::Relaxed);
        self.base_read_cursor.store(r as u64, Ordering::Relaxed);
        self.base_frame.store(new_base_frame, Ordering::Release);
    }

    /// Producer: publishes completion of seek generation `req_gen` after
    /// pre-filling post-seek frames.
    pub fn ack_seek(&self, req_gen: u32) {
        self.seek_ack_gen.store(req_gen, Ordering::Release);
    }

    /// Consumer: computes exact playback position in ms based on frames consumed.
    pub fn position_ms(&self, local_seek_gen: u32) -> u32 {
        if self.is_seek_pending(local_seek_gen) {
            return self.seek_target_ms.load(Ordering::Relaxed);
        }
        let rate = self.sample_rate();
        if rate == 0 {
            return 0;
        }
        let r = self.read.0.load(Ordering::Relaxed);
        let base_r = self.base_read_cursor.load(Ordering::Acquire) as usize;
        let base_f = self.base_frame.load(Ordering::Acquire);
        let consumed = base_f.saturating_add(r.wrapping_sub(base_r) as u64);
        let raw_ms = ((consumed * 1000) / u64::from(rate)) as u32;
        let dur = self.duration_ms();
        if self.auto_loop() && dur > 0 {
            raw_ms % dur
        } else {
            raw_ms
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_real_civ3_wav_adpcm_mp3_in_wav_and_mp3_if_present() {
        let Ok(root) = std::env::var("CIV3_INSTALL") else {
            return;
        };
        let root = Path::new(&root);
        if !root.is_dir() {
            return;
        }

        // 1. Standard 22050 Hz mono 16-bit WAV
        let wav = root.join("Sounds/Button.wav");
        if wav.is_file() {
            let d = decode_wav_file(&wav).expect("decode Button.wav");
            assert_eq!(d.sample_rate, 22_050);
            assert_eq!(d.channels, 1);
            assert!(d.frame_count() > 100);
        }

        // 2. Real Civ3 MP3 music via StreamDecoder
        let mp3 = root.join("Sounds/Build/Ancient/AncEC.mp3");
        if mp3.is_file() {
            let mut st = StreamDecoder::open(&mp3).expect("open AncEC.mp3");
            assert_eq!(st.sample_rate(), 44_100);
            let mut non_zero = 0usize;
            for _ in 0..44_100 {
                if let Some((l, r)) = st.next_frame() {
                    if l != 0 || r != 0 {
                        non_zero += 1;
                    }
                }
            }
            assert!(non_zero > 1000, "MP3 should produce non-zero PCM");
        }

        // 3. CCM2 format-0x55 MP3-in-WAV (if present)
        let elvis = root.join("Conquests/Scenarios/CCM2/Art/Units/Elvis/(Blue Suede Shoes).wav");
        if elvis.is_file() {
            let d = decode_wav_file(&elvis).expect("decode Elvis MP3-in-WAV");
            assert!(d.frame_count() > 1000);
            let p = probe_audio_header(&elvis, false).expect("probe Elvis MP3-in-WAV");
            assert!(p.duration_ms > 100);
        }
    }

    #[test]
    fn header_probes_validate_and_reject_cheaply() {
        let dir = std::env::temp_dir().join(format!("civ3-probe-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Missing file -> FileOpen
        let missing = dir.join("missing.wav");
        assert!(matches!(probe_audio_header(&missing, false), Err(ProbeError::FileOpen(_))));
        assert!(matches!(probe_amb_header(&missing), Err(ProbeError::FileOpen(_))));

        // Corrupt garbage -> InvalidFormat
        let junk = dir.join("junk.wav");
        std::fs::write(&junk, b"not a wav or mp3 file at all").unwrap();
        assert!(matches!(probe_audio_header(&junk, false), Err(ProbeError::InvalidFormat(_))));
        assert!(matches!(probe_audio_header(&junk, true), Err(ProbeError::InvalidFormat(_))));
        assert!(matches!(probe_amb_header(&junk), Err(ProbeError::InvalidFormat(_))));

        // Valid synthetic 44100 Hz mono 16-bit WAV (exact 500 ms = 22050 frames = 44100 bytes)
        let valid_wav = dir.join("ok.wav");
        let mut bytes = crate::mixer::make_wav_header(44_100, 1, 44_100).to_vec();
        bytes.resize(44 + 44_100, 0);
        std::fs::write(&valid_wav, &bytes).unwrap();
        let p = probe_audio_header(&valid_wav, false).expect("probe valid wav");
        assert_eq!(p.duration_ms, 500);

        // Valid .amb with optional CCM2 leading zero pad
        let valid_amb = dir.join("ok.amb");
        std::fs::write(&valid_amb, b"\0prgm\x00\x00\x00\x00").unwrap();
        probe_amb_header(&valid_amb).expect("probe padded amb");

        // Real Civ3 assets if present
        let root = std::env::var("CIV3_INSTALL").unwrap_or_default();
        let root = Path::new(&root);
        if root.is_dir() {
            let wav = root.join("Sounds/Button.wav");
            if wav.is_file() {
                let p = probe_audio_header(&wav, false).expect("probe Button.wav");
                let d = decode_wav_file(&wav).expect("decode Button.wav");
                assert_eq!(p.duration_ms, d.duration_ms());
            }
            let mp3 = root.join("Sounds/Build/Ancient/AncEC.mp3");
            if mp3.is_file() {
                let p = probe_audio_header(&mp3, true).expect("probe AncEC.mp3");
                assert!(p.duration_ms > 10_000);
            }
            let menu = root.join("Conquests/Sounds/Menu/Menu1.mp3");
            if menu.is_file() {
                let p = probe_audio_header(&menu, true).expect("probe Menu1.mp3");
                assert!(p.duration_ms > 10_000);
            }
            let amb = root.join("Art/Units/Cavalry/CavalryAttack.amb");
            if amb.is_file() {
                probe_amb_header(&amb).expect("probe CavalryAttack.amb");
            }
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_zero_sample_rate_wav_in_preload_and_stream_decoders() {
        let mut wav = crate::mixer::make_wav_header(0, 1, 8).to_vec();
        wav.extend_from_slice(&[0u8; 8]);
        assert!(decode_wav_bytes(wav.clone(), Some("wav")).is_err());
        assert!(StreamDecoder::from_bytes(wav, Some("wav")).is_err());
    }

    #[test]
    fn stream_decoder_supports_format_0x55_mp3_in_wav_fallback() {
        // Minimal valid MPEG-1 Layer III frame (128 kbps, 44100 Hz, mono, 417 bytes).
        let mut mp3 = vec![0u8; 417 * 2];
        for frame_idx in 0..2 {
            let off = frame_idx * 417;
            // Sync 0xFFE + MPEG1 (11) + Layer III (01) + no CRC (1) = 0xFF 0xFB
            // Bitrate index 9 (128 kbps) + 44100 Hz (00) + padding 0 + private 0 = 0x90
            // Mono (11) + mode_ext 0 + copy 0 + orig 0 + emph 0 = 0xC0
            mp3[off] = 0xFF;
            mp3[off + 1] = 0xFB;
            mp3[off + 2] = 0x90;
            mp3[off + 3] = 0xC0;
        }
        // Wrap raw MP3 payload inside a RIFF WAVE container with format tag 0x55.
        let mut wav = Vec::new();
        let data_len = mp3.len() as u32;
        let riff_len = 4 + (8 + 16) + (8 + data_len);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&riff_len.to_le_bytes());
        wav.extend_from_slice(b"WAVE");
        wav.extend_from_slice(b"fmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&0x0055u16.to_le_bytes()); // WAVE_FORMAT_MPEGLAYER3
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&44_100u32.to_le_bytes());
        wav.extend_from_slice(&16_000u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&0u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        wav.extend_from_slice(&mp3);

        let mut st = StreamDecoder::from_bytes(wav.clone(), Some("wav"))
            .expect("StreamDecoder::from_bytes should fall back to MP3 for format 0x55");
        assert_eq!(st.sample_rate(), 44_100);
        assert!(st.next_frame().is_some());

        let dir = std::env::temp_dir().join(format!("civ3-mp3wav-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("elvis.wav");
        std::fs::write(&p, &wav).unwrap();
        let mut st_file = StreamDecoder::open(&p)
            .expect("StreamDecoder::open should fall back to MP3 for format 0x55");
        assert_eq!(st_file.sample_rate(), 44_100);
        assert!(st_file.next_frame().is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pcm_stream_ring_transfers_planar_f32_across_threads_and_handles_seek() {
        use std::sync::Arc;

        let ring = Arc::new(PcmStreamRing::with_capacity(1024, 44_100, 10_000, false));
        let total = 25_000usize;
        let prod_ring = Arc::clone(&ring);

        let producer = std::thread::spawn(move || {
            let mut sent = 0usize;
            let mut buf_l = vec![0.0_f32; 333];
            let mut buf_r = vec![0.0_f32; 333];
            while sent < total {
                let n = (total - sent).min(333);
                for i in 0..n {
                    buf_l[i] = (sent + i) as f32;
                    buf_r[i] = -((sent + i) as f32);
                }
                let mut off = 0;
                while off < n {
                    let pushed = prod_ring.push_planar(&buf_l[off..n], &buf_r[off..n]);
                    off += pushed;
                    if pushed == 0 {
                        std::thread::yield_now();
                    }
                }
                sent += n;
            }
            prod_ring.set_eof(true);
        });

        let mut got = 0usize;
        let mut out_l = vec![0.0_f32; 257];
        let mut out_r = vec![0.0_f32; 257];
        while got < total {
            let n = ring.pop_planar(&mut out_l, &mut out_r);
            for i in 0..n {
                assert_eq!(out_l[i], (got + i) as f32);
                assert_eq!(out_r[i], -((got + i) as f32));
            }
            got += n;
            if n == 0 {
                std::thread::yield_now();
            }
        }
        producer.join().unwrap();
        assert!(ring.is_eof());
        assert_eq!(ring.len(), 0);

        // Seek handshake empties old data and publishes post-seek frames cleanly.
        let seek_gen = ring.request_seek_ms(2_000);
        assert!(ring.is_seek_pending(seek_gen));
        assert_eq!(ring.pending_seek(0), Some((seek_gen, 2_000)));
        ring.reset_for_seek(88_200);
        assert_eq!(ring.push_planar(&[0.25, 0.5], &[-0.25, -0.5]), 2);
        ring.ack_seek(seek_gen);
        assert!(!ring.is_seek_pending(seek_gen));
        assert_eq!(ring.position_ms(seek_gen), 2_000);
        assert_eq!(ring.pop_planar(&mut out_l[..2], &mut out_r[..2]), 2);
        assert_eq!(&out_l[..2], &[0.25, 0.5]);
        assert_eq!(&out_r[..2], &[-0.25, -0.5]);
    }
}
