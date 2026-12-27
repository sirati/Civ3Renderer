//! Deterministic 44100 Hz stereo `f64` audio mixer implementing `sound.dll`'s
//! software mixer, DirectSound streaming buffers, fades, looping, `.amb` unit
//! animation sequencer, and Type 8 music playlists.
//!
//! Shared identically between live `cpal` playback ([`crate::output`]) and
//! offline numerical equality tests.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::amb::{parse_amb, AmbAction, AmbScript, AmbSequencer, ResolvedProgram};
use crate::decoder::{decode_wav_file, DecodedWav, PcmStreamRing, StreamDecoder};
use crate::dsp::{
    clamp_i16, pitch_ratio_from_cents, sw_pan_gains, sw_pan_gains_from_fixed, sw_volume_fixed,
    DsGainLut, MIX_SAMPLE_RATE,
};
use crate::path::{resolve_amb_wav, resolve_game_path, resolve_output_path};
use crate::wire::{
    Op, RequestHeader, Response, SoundHandle, SoundKind, STATE_DS_BUFFER, STATE_LOADED,
    STATE_LOOPING, STATE_PLAYING, STATE_PLAYLIST_HAS_QUEUED,
};

/// Maximum simultaneous polyphonic software voices per `WaveSound`
/// (`sound.dll` allocates 16 slots at `inner + 0x238`, stride `0x110`).
pub const MAX_VOICES_PER_SOUND: usize = 16;

/// Coalescing window (milliseconds) for repeated starts of the exact same sound
/// sample. When the game triggers the same sound file again within this window
/// while the previous start is still playing (e.g. many cities celebrating "We
/// Love the King Day" on the same turn), the duplicate start is suppressed and
/// the already-playing voice continues cleanly without phase/clipping artefacts.
pub const SAME_SOUND_DEDUP_MS: u32 = 50;

/// [`SAME_SOUND_DEDUP_MS`] expressed in 44100 Hz mixer frames.
pub const SAME_SOUND_DEDUP_FRAMES: u64 =
    (SAME_SOUND_DEDUP_MS as u64 * MIX_SAMPLE_RATE as u64) / 1000;

/// `SNDERR` constants matching `sound.dll`.
pub const SNDERR_OK: u32 = 0;
pub const SNDERR_NOT_INIT: u32 = 1;
pub const SNDERR_FILE_OPEN: u32 = 8;
pub const SNDERR_INVALID_PARAM: u32 = 0x0A;
pub const SNDERR_UNSUPPORTED: u32 = 0x0B;
pub const SNDERR_ALREADY_PLAYING: u32 = 0x0E;
pub const SNDERR_ALREADY_LOADED: u32 = 0x0F;
pub const SNDERR_INVALID_FORMAT: u32 = 0x12;
pub const SNDERR_NO_OBJECT: u32 = 0x13;
pub const SNDERR_UNLOADED: u32 = 0x14;
pub const SNDERR_EMPTY_SLOT: u32 = 0x24;

/// Converts a 44100 Hz frame count to microseconds.
#[inline]
fn mix_frames_to_us(frames: f64) -> u64 {
    if frames <= 0.0 || !frames.is_finite() {
        return 0;
    }
    ((frames * 1_000_000.0) / f64::from(MIX_SAMPLE_RATE)).ceil() as u64
}

/// Immutable per-handle playback status record stored in the double-buffered
/// atomic snapshot so the game thread computes `is_playing` and
/// `get_position_ms` purely from the monotonic computer clock without waiting
/// on the audio thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HandleStatus {
    pub kind: SoundKind,
    /// Static `QueryState` flags (`STATE_LOADED`, `STATE_LOOPING`,
    /// `STATE_DS_BUFFER`, `STATE_PLAYLIST_HAS_QUEUED`).
    pub state_flags: u32,
    /// Accumulated `WaveSound` flags (`0x01`, `0x02`, `0x04`, `0x100`, ...)
    /// used by caller-side `Load` validation.
    pub wave_flags: u32,
    /// Known sample/stream duration in milliseconds.
    pub duration_ms: u32,
    /// Configured fade-out duration in milliseconds (from `Op::SetFadeMs`, default 1000).
    pub fade_out_ms: u32,
    /// Whether the handle is currently active (playing or paused mid-play).
    pub playing: bool,
    /// Whether stream playback is individually paused (`Op::Pause`).
    pub paused: bool,
    /// Whether playback loops indefinitely.
    pub looping: bool,
    /// Whether `QueryState` reports stream position in `extra2`.
    pub report_position: bool,
    /// Monotonic timestamp (µs since runtime epoch) when `base_pos_ms` was anchored.
    pub anchor_us: u64,
    /// Stream position in ms at `anchor_us`.
    pub base_pos_ms: u32,
    /// Absolute monotonic timestamp (µs since runtime epoch) at which playback
    /// naturally stops (one-shot WAV EOF, non-looping stream EOF, or fade-out
    /// hitting zero). `u64::MAX` means open-ended (looping, unknown duration,
    /// or `.amb` sequencer whose end is driven by engine events).
    pub stop_at_us: u64,
}

impl HandleStatus {
    pub fn new(kind: SoundKind) -> Self {
        Self {
            kind,
            state_flags: 0,
            wave_flags: 0,
            duration_ms: 0,
            fade_out_ms: if kind == SoundKind::Playlist { 2000 } else { 1000 },
            playing: false,
            paused: false,
            looping: false,
            report_position: false,
            anchor_us: 0,
            base_pos_ms: 0,
            stop_at_us: 0,
        }
    }

    /// Projects `QueryState` at host monotonic timestamp `now_us`.
    pub fn project(
        &self,
        now_us: u64,
        global_paused: bool,
        global_paused_at_us: u64,
    ) -> Response {
        let eff_now_us = if global_paused { now_us.min(global_paused_at_us) } else { now_us };
        let is_playing = self.playing && (self.paused || eff_now_us < self.stop_at_us);
        let mut bits = self.state_flags;
        if is_playing {
            bits |= STATE_PLAYING;
        }
        let pos_ms = if !self.report_position {
            0
        } else if !self.playing || self.paused {
            self.base_pos_ms
        } else {
            let elapsed_ms = (eff_now_us.saturating_sub(self.anchor_us) / 1000) as u32;
            let raw = self.base_pos_ms.saturating_add(elapsed_ms);
            if self.duration_ms > 0 {
                if self.looping {
                    raw % self.duration_ms
                } else {
                    raw.min(self.duration_ms)
                }
            } else {
                raw
            }
        };
        Response { snderr: SNDERR_OK, value: bits, extra1: self.duration_ms, extra2: pos_ms }
    }
}

/// What kind of asset to decode on the background decoder thread.
#[derive(Clone, Debug)]
pub enum DecodeKind {
    WavePreload,
    WaveStream { auto_loop: bool },
    Amb { flags_58: u32 },
}

/// Request sent from the audio thread to the background decoder thread so heavy
/// disk I/O, path resolution, canonicalization, and `symphonia` decoding never
/// block the game thread or stall mixing.
#[derive(Clone, Debug)]
pub struct DecodeJob {
    pub handle: SoundHandle,
    pub load_gen: u64,
    pub raw_path: String,
    pub base_dir: Option<PathBuf>,
    pub kind: DecodeKind,
}

/// Decoded asset returned by the background decoder thread to the audio thread.
pub enum DecodedPayload {
    Wav {
        canonical_path: PathBuf,
        wav: Arc<DecodedWav>,
    },
    Stream(StreamDecoder),
    BufferedStream {
        ring: Arc<PcmStreamRing>,
        duration_ms: u32,
    },
    Amb {
        script: AmbScript,
        resolved_programs: Vec<ResolvedProgram>,
        child_wavs: Vec<(PathBuf, Arc<DecodedWav>)>,
        root_notes: Vec<u8>,
        flags_58: u32,
    },
}

/// Completed background decode ready to install on the audio thread.
pub struct DecodedResult {
    pub handle: SoundHandle,
    pub load_gen: u64,
    pub raw_path: String,
    pub duration_ms: u32,
    pub payload: Result<DecodedPayload, u32>,
}

fn decode_cached_wav_with_cache(
    path: &Path,
    wav_cache: &mut HashMap<PathBuf, Arc<DecodedWav>>,
) -> Result<(PathBuf, Arc<DecodedWav>), u32> {
    let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if let Some(cached) = wav_cache.get(&key) {
        return Ok((key, cached.clone()));
    }
    let decoded = decode_wav_file(&key).map_err(|e| {
        log::warn!("civ3-audio: failed decoding WAV {}: {e}", key.display());
        SNDERR_INVALID_FORMAT
    })?;
    let arc = Arc::new(decoded);
    if wav_cache.len() < 2048 {
        wav_cache.insert(key.clone(), arc.clone());
    }
    Ok((key, arc))
}

/// Executes one [`DecodeJob`] on the background decoder thread using its own
/// private decoded-WAV cache (no shared locks).
pub fn execute_decode_job(
    job: DecodeJob,
    wav_cache: &mut HashMap<PathBuf, Arc<DecodedWav>>,
) -> DecodedResult {
    let Some(host_path) = resolve_game_path(&job.raw_path, job.base_dir.as_deref()) else {
        log::debug!("civ3-audio: file not found on decode thread: {}", job.raw_path);
        return DecodedResult {
            handle: job.handle,
            load_gen: job.load_gen,
            raw_path: job.raw_path,
            duration_ms: 0,
            payload: Err(SNDERR_FILE_OPEN),
        };
    };
    let mut duration_ms = 0u32;
    let payload = match job.kind {
        DecodeKind::WavePreload => {
            decode_cached_wav_with_cache(&host_path, wav_cache).map(|(canonical_path, wav)| {
                duration_ms = wav.duration_ms();
                DecodedPayload::Wav { canonical_path, wav }
            })
        }
        DecodeKind::WaveStream { .. } => StreamDecoder::open(&host_path)
            .map(|dec| {
                duration_ms = dec.duration_ms();
                DecodedPayload::Stream(dec)
            })
            .map_err(|e| {
                log::warn!("civ3-audio: stream open failed for {}: {e}", host_path.display());
                SNDERR_INVALID_FORMAT
            }),
        DecodeKind::Amb { flags_58 } => decode_amb_assets(&host_path, flags_58, wav_cache),
    };
    DecodedResult {
        handle: job.handle,
        load_gen: job.load_gen,
        raw_path: job.raw_path,
        duration_ms,
        payload,
    }
}

fn decode_amb_assets(
    amb_path: &Path,
    flags_58: u32,
    wav_cache: &mut HashMap<PathBuf, Arc<DecodedWav>>,
) -> Result<DecodedPayload, u32> {
    let bytes = std::fs::read(amb_path).map_err(|_| SNDERR_FILE_OPEN)?;
    let script = parse_amb(&bytes).map_err(|e| {
        log::warn!("civ3-audio: failed parsing .amb {}: {e}", amb_path.display());
        SNDERR_INVALID_FORMAT
    })?;

    let relative = (flags_58 & 1) != 0;
    let mut child_wavs: Vec<(PathBuf, Arc<DecodedWav>)> = Vec::new();
    let mut root_notes: Vec<u8> = Vec::new();
    let mut wav_index_by_path: HashMap<PathBuf, usize> = HashMap::new();
    let mut resolved_programs: Vec<ResolvedProgram> = Vec::new();

    for prgm in &script.programs {
        let kmap = script
            .keymaps
            .iter()
            .find(|k| k.name == prgm.keymap_name)
            .or_else(|| {
                script
                    .keymaps
                    .iter()
                    .find(|k| k.name.eq_ignore_ascii_case(&prgm.keymap_name))
            });
        let mut note_map = [None; 128];
        let mut all_wavs = Vec::new();
        let (kmap_flags, release_ms) = if let Some(km) = kmap {
            for entry in &km.entries {
                if let Some(wp) = resolve_amb_wav(amb_path, &entry.wav_name, relative) {
                    let idx = if let Some(&existing) = wav_index_by_path.get(&wp) {
                        existing
                    } else if let Ok((canon, wav)) = decode_cached_wav_with_cache(&wp, wav_cache) {
                        let idx = child_wavs.len();
                        root_notes.push(wav.root_note);
                        child_wavs.push((canon, wav));
                        wav_index_by_path.insert(wp, idx);
                        idx
                    } else {
                        continue;
                    };
                    all_wavs.push(idx);
                    let lo = entry.low_note.min(entry.high_note) as usize;
                    let hi = entry.high_note.max(entry.low_note).min(127) as usize;
                    for slot in &mut note_map[lo..=hi] {
                        *slot = Some(idx);
                    }
                }
            }
            (km.flags, km.release_ms)
        } else {
            (0, 250)
        };

        resolved_programs.push(ResolvedProgram {
            id: prgm.id,
            flags: prgm.flags,
            pitch_min: prgm.pitch_min,
            pitch_max: prgm.pitch_max,
            vol_min: prgm.vol_min,
            vol_max: prgm.vol_max,
            kmap_flags,
            release_ms,
            note_map,
            all_wavs,
        });
    }

    Ok(DecodedPayload::Amb { script, resolved_programs, child_wavs, root_notes, flags_58 })
}

#[derive(Clone, Copy, Debug)]
enum FadeState {
    Ramping {
        /// Current normalized level in `[0.0, 1.0]`.
        current: f64,
        /// Target normalized level in `[0.0, 1.0]`.
        target: f64,
        /// Increment per 44100 Hz sample frame.
        step_per_frame: f64,
        /// Stop voice/stream automatically once target 0.0 is reached (`Op::FadeOut`).
        stop_at_zero: bool,
        /// Clear `Option<FadeState>` back to `None` when the ramp reaches `target`
        /// (restoring normal `SetVolume` tracking after a fade-in / restore ramp).
        clear_on_done: bool,
    },
    /// Completed a non-stopping fade (`Op::Fade` / `Op::PlaylistFade`) and holds
    /// the attenuated level (e.g. `0.0` while Diplomacy or a Wonder movie ducks
    /// music) without stopping playback.
    Held(f64),
}

impl FadeState {
    fn new(
        start: f64,
        target: f64,
        duration_ms: u32,
        stop_at_zero: bool,
        clear_on_done: bool,
    ) -> Self {
        let frames = (f64::from(duration_ms.max(1)) * f64::from(MIX_SAMPLE_RATE)) / 1000.0;
        let step_per_frame = (target - start) / frames;
        Self::Ramping { current: start, target, step_per_frame, stop_at_zero, clear_on_done }
    }

    #[inline]
    fn current_level(&self) -> f64 {
        match *self {
            Self::Ramping { current, .. } => current,
            Self::Held(level) => level,
        }
    }

    #[inline]
    fn is_stop_at_zero(&self) -> bool {
        matches!(self, Self::Ramping { stop_at_zero: true, .. })
    }

    /// Remaining frames until a stopping fade-out finishes, or `None` for
    /// non-stopping fades (`Op::Fade`, `Op::PlaylistFade`, `Held`).
    #[inline]
    fn stop_remaining_frames(&self) -> Option<f64> {
        match *self {
            Self::Ramping { current, target, step_per_frame, stop_at_zero: true, .. } => {
                if step_per_frame < 0.0 {
                    Some(((current - target) / -step_per_frame).max(0.0))
                } else if current <= target {
                    Some(0.0)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// Advances a ramping fade by 1 frame. Returns `Some(stop_now)` if the ramp
    /// reached its target (`stop_now == true` means stop playback; otherwise
    /// check `clear_on_done` vs transitioning to `Held(target)`).
    #[inline]
    fn step_ramping(&mut self) -> Option<(bool, bool, f64)> {
        let Self::Ramping { current, target, step_per_frame, stop_at_zero, clear_on_done } = self
        else {
            return None;
        };
        *current += *step_per_frame;
        let done = if *step_per_frame >= 0.0 {
            *current >= *target
        } else {
            *current <= *target
        };
        if done {
            *current = *target;
            Some((*stop_at_zero && *target <= 0.0, *clear_on_done, *target))
        } else {
            None
        }
    }
}

/// One active polyphonic voice on the software mixer bus.
#[derive(Clone, Debug)]
struct SwVoice {
    wav: Arc<DecodedWav>,
    pos: f64,
    step: f64,
    volume: i32,
    pan: i32,
    looping: bool,
    fade: Option<FadeState>,
    /// Optional owner tag for `.amb` gated Note-Off matching: `(amb_handle, ch, note)`.
    amb_gate: Option<(SoundHandle, u8, u8)>,
    /// Parent sound handle (used to report `is_playing` and stop non-ringout voices).
    owner: SoundHandle,
    /// Engine frame counter (`AudioEngine::total_frames_rendered`) when this voice started.
    started_at_frame: u64,
}

impl SwVoice {
    /// Renders one 44100 Hz stereo frame into `(sum_l, sum_r)`. Returns `false`
    /// if the voice finished and should be removed.
    #[inline]
    fn mix_frame(&mut self, sum_l: &mut f64, sum_r: &mut f64) -> bool {
        let total_frames = self.wav.frame_count();
        if total_frames == 0 {
            return false;
        }

        // Handle looping / end-of-buffer.
        let (loop_start, loop_end) = self.wav.loop_range.unwrap_or((0, total_frames));
        if self.looping && loop_end > loop_start {
            let span = (loop_end - loop_start) as f64;
            while self.pos >= loop_end as f64 {
                self.pos -= span;
            }
        } else if self.pos >= total_frames as f64 {
            return false;
        }

        // Compute linear gains.
        let (gl, gr) = if let Some(fade) = &mut self.fade {
            let fixed = (fade.current_level() * 65_536.0).round() as i32;
            let gains = sw_pan_gains_from_fixed(fixed, self.pan);
            if let Some((stop_now, clear_on_done, target)) = fade.step_ramping() {
                if stop_now {
                    self.fade = None;
                    return false;
                } else if clear_on_done {
                    self.fade = None;
                } else {
                    self.fade = Some(FadeState::Held(target));
                }
            }
            gains
        } else {
            sw_pan_gains(self.volume, self.pan)
        };

        let i0 = self.pos as usize;
        let frac = self.pos - i0 as f64;
        let i1 = if i0 + 1 < total_frames {
            i0 + 1
        } else if self.looping && loop_end > loop_start {
            loop_start
        } else {
            i0
        };

        if self.wav.channels == 1 {
            let s0 = f64::from(self.wav.samples[i0]);
            let s1 = f64::from(self.wav.samples[i1]);
            let s = s0 + frac * (s1 - s0);
            *sum_l += s * gl;
            *sum_r += s * gr;
        } else {
            let ch = usize::from(self.wav.channels);
            let l0 = f64::from(self.wav.samples[i0 * ch]);
            let r0 = f64::from(self.wav.samples[i0 * ch + 1]);
            let l1 = f64::from(self.wav.samples[i1 * ch]);
            let r1 = f64::from(self.wav.samples[i1 * ch + 1]);
            let sl = l0 + frac * (l1 - l0);
            let sr = r0 + frac * (r1 - r0);
            *sum_l += sl * gl;
            *sum_r += sr * gr;
        }

        self.pos += self.step;
        true
    }
}

/// Backing source for an active streaming track: either a synchronous
/// [`StreamDecoder`] (offline tests / equality harness) or a lock-free
/// [`PcmStreamRing`] fed by `civ3r-native-audio-decode` (live playback).
enum StreamSource {
    Direct(StreamDecoder),
    Buffered {
        ring: Arc<PcmStreamRing>,
        local_seek_gen: u32,
    },
}

/// Active DirectSound-semantics streaming track (MP3 music or large streaming WAV).
struct StreamState {
    source: StreamSource,
    /// Resampler phase if source stream rate != 44100 Hz.
    src_pos: f64,
    cur_frame: (f32, f32),
    next_frame: (f32, f32),
    primed: bool,
    /// `true` while stream is positioned at frame 0 (avoids redundant rewind on first `Play`).
    at_start: bool,
    playing: bool,
    paused: bool,
    looping: bool,
    volume: i32,
    pan: i32,
    fade: Option<FadeState>,
    /// Optional next stream handle chained seamlessly at EOF (Type 8 playlist).
    chained_next: Option<SoundHandle>,
    /// Optional owning playlist handle notified when `chained_next` promotes.
    playlist_owner: Option<SoundHandle>,
}

impl Drop for StreamState {
    fn drop(&mut self) {
        if let StreamSource::Buffered { ring, .. } = &self.source {
            ring.close();
        }
    }
}

impl StreamState {
    fn new(decoder: StreamDecoder) -> Self {
        Self {
            source: StreamSource::Direct(decoder),
            src_pos: 0.0,
            cur_frame: (0.0, 0.0),
            next_frame: (0.0, 0.0),
            primed: false,
            at_start: true,
            playing: false,
            paused: false,
            looping: false,
            volume: 127,
            pan: 0,
            fade: None,
            chained_next: None,
            playlist_owner: None,
        }
    }

    fn new_buffered(ring: Arc<PcmStreamRing>) -> Self {
        Self {
            source: StreamSource::Buffered { ring, local_seek_gen: 0 },
            src_pos: 0.0,
            cur_frame: (0.0, 0.0),
            next_frame: (0.0, 0.0),
            primed: false,
            at_start: true,
            playing: false,
            paused: false,
            looping: false,
            volume: 127,
            pan: 0,
            fade: None,
            chained_next: None,
            playlist_owner: None,
        }
    }

    #[inline]
    fn sample_rate(&self) -> u32 {
        match &self.source {
            StreamSource::Direct(dec) => dec.sample_rate(),
            StreamSource::Buffered { ring, .. } => ring.sample_rate(),
        }
    }

    #[inline]
    fn duration_ms(&self) -> u32 {
        match &self.source {
            StreamSource::Direct(dec) => dec.duration_ms(),
            StreamSource::Buffered { ring, .. } => ring.duration_ms(),
        }
    }

    #[inline]
    fn position_ms(&self) -> u32 {
        match &self.source {
            StreamSource::Direct(dec) => dec.position_ms(),
            StreamSource::Buffered { ring, local_seek_gen } => ring.position_ms(*local_seek_gen),
        }
    }

    fn sync_auto_loop(&self) {
        if let StreamSource::Buffered { ring, .. } = &self.source {
            let allow_auto =
                self.looping && self.chained_next.is_none() && self.playlist_owner.is_none();
            ring.set_auto_loop(allow_auto);
        }
    }

    fn seek_ms(&mut self, ms: u32) -> bool {
        self.src_pos = 0.0;
        self.primed = false;
        self.at_start = ms == 0;
        match &mut self.source {
            StreamSource::Direct(dec) => {
                dec.seek_ms(ms);
                false
            }
            StreamSource::Buffered { ring, local_seek_gen } => {
                *local_seek_gen = ring.request_seek_ms(ms);
                true
            }
        }
    }

    fn rewind(&mut self) -> bool {
        self.seek_ms(0)
    }

    /// Pulls one raw source-rate stereo `f32` frame for non-44100 Hz interpolation.
    /// Returns `Ok(Some(frame))`, `Ok(None)` on true EOF, or `Err(())` when a
    /// buffered stream is temporarily waiting on the background decode thread.
    fn pull_raw_frame(&mut self, wake_decode: &mut bool) -> Result<Option<(f32, f32)>, ()> {
        match &mut self.source {
            StreamSource::Direct(dec) => Ok(dec.next_frame_f32()),
            StreamSource::Buffered { ring, local_seek_gen } => {
                if ring.is_seek_pending(*local_seek_gen) {
                    *wake_decode = true;
                    return Err(());
                }
                let mut l = [0.0_f32; 1];
                let mut r = [0.0_f32; 1];
                let n = ring.pop_planar(&mut l, &mut r);
                if ring.needs_refill() && ring.try_claim_wake() {
                    *wake_decode = true;
                }
                if n == 1 {
                    Ok(Some((l[0], r[0])))
                } else if ring.is_eof() {
                    Ok(None)
                } else {
                    if ring.try_claim_wake() {
                        *wake_decode = true;
                    }
                    Err(())
                }
            }
        }
    }

    /// Reads up to `dst_l.len().min(dst_r.len())` planar 44100 Hz stereo `f32`
    /// frames into `dst_l`/`dst_r`. Returns `(frames_written, hit_eof)`.
    fn pull_44100_planar_f32(
        &mut self,
        dst_l: &mut [f32],
        dst_r: &mut [f32],
        wake_decode: &mut bool,
    ) -> (usize, bool) {
        let count = dst_l.len().min(dst_r.len());
        if count == 0 {
            return (0, false);
        }
        self.at_start = false;
        let rate = self.sample_rate();
        if rate == MIX_SAMPLE_RATE {
            match &mut self.source {
                StreamSource::Direct(dec) => {
                    let mut written = 0usize;
                    while written < count {
                        let got = dec.read_planar_f32(&mut dst_l[written..count], &mut dst_r[written..count]);
                        written += got;
                        if written < count {
                            if self.looping
                                && self.chained_next.is_none()
                                && self.playlist_owner.is_none()
                            {
                                dec.rewind();
                                let again = dec.read_planar_f32(
                                    &mut dst_l[written..count],
                                    &mut dst_r[written..count],
                                );
                                if again == 0 {
                                    return (written, true);
                                }
                                written += again;
                            } else {
                                return (written, true);
                            }
                        }
                    }
                    return (written, false);
                }
                StreamSource::Buffered { ring, local_seek_gen } => {
                    if ring.is_seek_pending(*local_seek_gen) {
                        dst_l[..count].fill(0.0);
                        dst_r[..count].fill(0.0);
                        *wake_decode = true;
                        return (count, false);
                    }
                    let got = ring.pop_planar(&mut dst_l[..count], &mut dst_r[..count]);
                    if ring.needs_refill() && ring.try_claim_wake() {
                        *wake_decode = true;
                    }
                    if got == count {
                        return (count, false);
                    }
                    if ring.is_eof() {
                        if self.looping
                            && self.chained_next.is_none()
                            && self.playlist_owner.is_none()
                        {
                            *local_seek_gen = ring.request_seek_ms(0);
                            *wake_decode = true;
                            dst_l[got..count].fill(0.0);
                            dst_r[got..count].fill(0.0);
                            return (count, false);
                        }
                        return (got, true);
                    }
                    // Transient decode lag: emit silence without firing false EOF.
                    dst_l[got..count].fill(0.0);
                    dst_r[got..count].fill(0.0);
                    if ring.try_claim_wake() {
                        *wake_decode = true;
                    }
                    return (count, false);
                }
            }
        }

        // Non-44100 Hz streaming WAV fallback (linear interpolation).
        let step = f64::from(rate) / f64::from(MIX_SAMPLE_RATE);
        let can_loop_standalone =
            self.looping && self.chained_next.is_none() && self.playlist_owner.is_none();
        let mut written = 0usize;
        while written < count {
            if !self.primed {
                match self.pull_raw_frame(wake_decode) {
                    Ok(Some(f)) => {
                        self.cur_frame = f;
                        self.next_frame = match self.pull_raw_frame(wake_decode) {
                            Ok(Some(nf)) => nf,
                            _ => f,
                        };
                        self.src_pos = 0.0;
                        self.primed = true;
                    }
                    Ok(None) => return (written, true),
                    Err(()) => {
                        dst_l[written..count].fill(0.0);
                        dst_r[written..count].fill(0.0);
                        return (count, false);
                    }
                }
            }
            while self.src_pos >= 1.0 {
                self.src_pos -= 1.0;
                self.cur_frame = self.next_frame;
                match self.pull_raw_frame(wake_decode) {
                    Ok(Some(f)) => self.next_frame = f,
                    Ok(None) => {
                        if can_loop_standalone {
                            if self.rewind() {
                                *wake_decode = true;
                                dst_l[written..count].fill(0.0);
                                dst_r[written..count].fill(0.0);
                                return (count, false);
                            }
                            match self.pull_raw_frame(wake_decode) {
                                Ok(Some(f)) => {
                                    self.cur_frame = f;
                                    self.next_frame = match self.pull_raw_frame(wake_decode) {
                                        Ok(Some(nf)) => nf,
                                        _ => f,
                                    };
                                    self.src_pos = 0.0;
                                    break;
                                }
                                _ => return (written, true),
                            }
                        } else {
                            return (written, true);
                        }
                    }
                    Err(()) => {
                        dst_l[written..count].fill(0.0);
                        dst_r[written..count].fill(0.0);
                        return (count, false);
                    }
                }
            }
            let frac = self.src_pos as f32;
            dst_l[written] = self.cur_frame.0 + frac * (self.next_frame.0 - self.cur_frame.0);
            dst_r[written] = self.cur_frame.1 + frac * (self.next_frame.1 - self.cur_frame.1);
            self.src_pos += step;
            written += 1;
        }
        (written, false)
    }
}

struct WaveObject {
    kind: SoundKind,
    flags: u32,
    volume: i32,
    pan: i32,
    pitch_cents: i32,
    looping: bool,
    fade_out_ms: u32,
    fade_in_ms: u32,
    wav: Option<Arc<DecodedWav>>,
    stream: Option<StreamState>,
    /// Set when `fade_out` was requested on a SW-mixed sound (or before async stream open completes).
    active_fade: Option<FadeState>,
    /// Generation counter bumped on every load/unload so stale background decodes are ignored.
    load_gen: u64,
    /// Active in-flight background decode generation (if any).
    loading_gen: Option<u64>,
    /// Set if `Play` arrived while an async background decode was still in flight.
    pending_play: bool,
    /// Whether the in-flight async load will open a streaming decoder (`STATE_DS_BUFFER`).
    pending_is_stream: bool,
    /// Header-probed duration (ms) available immediately before background decode completes.
    probed_duration_ms: u32,
    /// Deferred seek requested while async stream open was still in flight.
    pending_seek_ms: Option<u32>,
    /// Deferred next playlist track chained while current stream open was still in flight.
    chained_next_pending: Option<SoundHandle>,
    /// Owning playlist handle recorded before async stream open completes.
    playlist_owner_pending: Option<SoundHandle>,
    /// Optional index into `PlaylistObject::synced_tracks` for autonomous advancement.
    playlist_track_idx: Option<usize>,
}

impl WaveObject {
    fn new(kind: SoundKind) -> Self {
        Self {
            kind,
            flags: 0,
            volume: 127,
            pan: 0,
            pitch_cents: 0,
            looping: false,
            fade_out_ms: 1000,
            fade_in_ms: 1000,
            wav: None,
            stream: None,
            active_fade: None,
            load_gen: 0,
            loading_gen: None,
            pending_play: false,
            pending_is_stream: false,
            probed_duration_ms: 0,
            pending_seek_ms: None,
            chained_next_pending: None,
            playlist_owner_pending: None,
            playlist_track_idx: None,
        }
    }

    fn is_ds_stream(&self) -> bool {
        self.stream.is_some() || (self.loading_gen.is_some() && self.pending_is_stream)
    }

    fn is_loaded(&self) -> bool {
        self.wav.is_some() || self.stream.is_some() || self.loading_gen.is_some()
    }

    fn duration_ms(&self) -> u32 {
        if let Some(w) = &self.wav {
            w.duration_ms()
        } else if let Some(s) = &self.stream {
            let d = s.duration_ms();
            if d > 0 { d } else { self.probed_duration_ms }
        } else if self.loading_gen.is_some() {
            self.probed_duration_ms
        } else {
            0
        }
    }

    fn position_ms(&self) -> u32 {
        if let Some(s) = &self.stream {
            s.position_ms()
        } else if self.loading_gen.is_some() {
            self.pending_seek_ms.unwrap_or(0)
        } else {
            0
        }
    }

    fn playlist_owner(&self) -> Option<SoundHandle> {
        self.stream
            .as_ref()
            .and_then(|s| s.playlist_owner)
            .or(self.playlist_owner_pending)
    }
}

struct AmbObject {
    sequencer: Option<AmbSequencer>,
    child_wavs: Vec<Arc<DecodedWav>>,
    root_notes: Vec<u8>,
    flags_58: u32,
    ms_per_frame: u32,
    volume: i32,
    pan: i32,
    looping: bool,
    load_gen: u64,
    loading_gen: Option<u64>,
    pending_play: bool,
    pending_anim_frame: Option<(u32, u32, u32)>,
}

impl AmbObject {
    fn new() -> Self {
        Self {
            sequencer: None,
            child_wavs: Vec::new(),
            root_notes: Vec::new(),
            flags_58: 0,
            ms_per_frame: 0,
            volume: 127,
            pan: 0,
            looping: false,
            load_gen: 0,
            loading_gen: None,
            pending_play: false,
            pending_anim_frame: None,
        }
    }
}

struct PlaylistObject {
    current: Option<SoundHandle>,
    queued: Option<SoundHandle>,
    volume: i32,
    scaled_volume: i32,
    /// Full track list synced from `PlaylistObj.tracks[0..40]` via
    /// `Op::PlaylistSyncTracks` so the native engine advances playlists
    /// autonomously during game-thread stalls or track decode errors.
    synced_tracks: Vec<String>,
    /// Index into `synced_tracks` of the currently active track.
    current_track_idx: usize,
    /// Consecutive track decode failures (prevents infinite loops when all
    /// tracks in a playlist are unreadable).
    consecutive_errors: usize,
}

impl PlaylistObject {
    fn new() -> Self {
        Self {
            current: None,
            queued: None,
            volume: 127,
            scaled_volume: 127,
            synced_tracks: Vec::new(),
            current_track_idx: 0,
            consecutive_errors: 0,
        }
    }

    fn find_track_index(&self, raw_path: &str) -> Option<usize> {
        self.synced_tracks
            .iter()
            .position(|p| p.eq_ignore_ascii_case(raw_path))
    }
}

enum SoundSlot {
    Wave(WaveObject),
    Amb(AmbObject),
    Playlist(PlaylistObject),
    Stub(SoundKind),
}

/// Optional WAV file capture writer (matches `WaveDevice::slot 21/22` and
/// `CIV3R_AUDIO_DUMP`). Periodically flushes the RIFF header so the WAV stays
/// readable even if a live session is terminated by signal.
struct WavRecorder {
    file: std::fs::File,
    data_bytes: u32,
    bytes_since_flush: u32,
}

impl WavRecorder {
    const HEADER_FLUSH_BYTES: u32 = MIX_SAMPLE_RATE * 4; // ~1 second of stereo i16

    fn create(path: &Path) -> std::io::Result<Self> {
        use std::io::Write;
        let mut file = std::fs::File::create(path)?;
        // Write placeholder 44-byte RIFF/WAVE header (44100 Hz, 16-bit stereo).
        let hdr = make_wav_header(MIX_SAMPLE_RATE, 2, 0);
        file.write_all(&hdr)?;
        Ok(Self { file, data_bytes: 0, bytes_since_flush: 0 })
    }

    fn write_samples(&mut self, samples: &[i16]) {
        use std::io::Write;
        let bytes: &[u8] = bytemuck::cast_slice(samples);
        if self.file.write_all(bytes).is_ok() {
            let n = bytes.len() as u32;
            self.data_bytes = self.data_bytes.saturating_add(n);
            self.bytes_since_flush = self.bytes_since_flush.saturating_add(n);
            if self.bytes_since_flush >= Self::HEADER_FLUSH_BYTES {
                self.flush_header();
                self.bytes_since_flush = 0;
            }
        }
    }

    fn flush_header(&mut self) {
        use std::io::{Seek, SeekFrom, Write};
        let hdr = make_wav_header(MIX_SAMPLE_RATE, 2, self.data_bytes);
        if self.file.seek(SeekFrom::Start(0)).is_ok() {
            let _ = self.file.write_all(&hdr);
            let _ = self.file.seek(SeekFrom::End(0));
            let _ = self.file.flush();
        }
    }

    fn finish(mut self) {
        self.flush_header();
    }
}

/// Builds a canonical 44-byte RIFF PCM WAV header.
pub fn make_wav_header(sample_rate: u32, channels: u16, data_bytes: u32) -> [u8; 44] {
    let mut h = [0u8; 44];
    let block_align = channels * 2;
    let byte_rate = sample_rate * u32::from(block_align);
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&data_bytes.saturating_add(36).to_le_bytes());
    h[8..12].copy_from_slice(b"WAVE");
    h[12..16].copy_from_slice(b"fmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM
    h[22..24].copy_from_slice(&channels.to_le_bytes());
    h[24..28].copy_from_slice(&sample_rate.to_le_bytes());
    h[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    h[32..34].copy_from_slice(&block_align.to_le_bytes());
    h[34..36].copy_from_slice(&16u16.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&data_bytes.to_le_bytes());
    h
}

/// Core deterministic Civ3 audio engine.
pub struct AudioEngine {
    next_handle: SoundHandle,
    next_internal_handle: SoundHandle,
    next_internal_load_gen: u64,
    sounds: HashMap<SoundHandle, SoundSlot>,
    sw_voices: Vec<SwVoice>,
    /// Cache of decoded short WAVs keyed by canonical host path so repeated
    /// `.amb` and SFX loads are near-instant and share immutable `Arc<DecodedWav>`.
    wav_cache: HashMap<PathBuf, Arc<DecodedWav>>,
    /// Secondary cache keyed by raw game path string so repeated async `Op::Load`
    /// hits RAM on the mixer thread with zero filesystem syscalls.
    wav_cache_by_raw: HashMap<String, Arc<DecodedWav>>,
    /// Bit-exact DirectSound volume & pan gain LUT.
    ds_gain_lut: DsGainLut,
    master_volume: i32,
    wave_open: bool,
    midi_open: bool,
    wave_paused: bool,
    midi_paused: bool,
    /// When `true` (live runtime in `output.rs`), autonomous playlist advances
    /// queue [`DecodeJob`]s for `civ3r-native-audio-decode` instead of touching
    /// disk synchronously on the mixer thread.
    async_decode_mode: bool,
    pending_decode_jobs: Vec<DecodeJob>,
    /// Set when any buffered stream requested a seek/rewind outside `render_*`.
    pending_decode_wake: bool,
    base_dir: Option<PathBuf>,
    amb_rng_seed: u32,
    amb_actions_scratch: Vec<AmbAction>,
    stream_handles_scratch: Vec<SoundHandle>,
    amb_handles_scratch: Vec<SoundHandle>,
    stream_l_scratch: Vec<f32>,
    stream_r_scratch: Vec<f32>,
    render_l_scratch: Vec<f32>,
    render_r_scratch: Vec<f32>,
    record_i16_scratch: Vec<i16>,
    promoted_scratch: Vec<(SoundHandle, SoundHandle, Option<SoundHandle>, usize)>,
    autonomous_eof_scratch: Vec<(SoundHandle, SoundHandle, usize)>,
    faded_out_scratch: Vec<(SoundHandle, SoundHandle)>,
    stopped_scratch: Vec<SoundHandle>,
    recorder: Option<WavRecorder>,
    /// Monotonic 44100 Hz frame clock used for deterministic voice deduplication.
    total_frames_rendered: u64,
    /// Handles whose playback/load status changed since the last snapshot flip.
    dirty_handles: Vec<SoundHandle>,
    /// Set when global pause/close changed and all live handles should refresh.
    global_dirty: bool,
    /// Set on `ReleaseAll` to wipe the snapshot completely.
    clear_all_dirty: bool,
}

impl AudioEngine {
    pub fn new() -> Self {
        Self {
            next_handle: 1,
            next_internal_handle: 0x8000_0001,
            next_internal_load_gen: 0x8000_0000_0000_0001,
            sounds: HashMap::new(),
            sw_voices: Vec::with_capacity(64),
            wav_cache: HashMap::new(),
            wav_cache_by_raw: HashMap::new(),
            ds_gain_lut: DsGainLut::new(),
            master_volume: 127,
            wave_open: false,
            midi_open: false,
            wave_paused: false,
            midi_paused: false,
            async_decode_mode: false,
            pending_decode_jobs: Vec::new(),
            pending_decode_wake: false,
            base_dir: None,
            amb_rng_seed: 1,
            amb_actions_scratch: Vec::with_capacity(32),
            stream_handles_scratch: Vec::with_capacity(8),
            amb_handles_scratch: Vec::with_capacity(8),
            stream_l_scratch: vec![0.0_f32; 512],
            stream_r_scratch: vec![0.0_f32; 512],
            render_l_scratch: Vec::with_capacity(512),
            render_r_scratch: Vec::with_capacity(512),
            record_i16_scratch: Vec::new(),
            promoted_scratch: Vec::with_capacity(4),
            autonomous_eof_scratch: Vec::with_capacity(4),
            faded_out_scratch: Vec::with_capacity(4),
            stopped_scratch: Vec::with_capacity(16),
            recorder: None,
            total_frames_rendered: 0,
            dirty_handles: Vec::with_capacity(16),
            global_dirty: false,
            clear_all_dirty: false,
        }
    }

    /// Enables asynchronous decode job queueing for autonomous playlist
    /// advancement (used by the live async audio thread in [`crate::output`]).
    pub fn set_async_decode_mode(&mut self, enabled: bool) {
        self.async_decode_mode = enabled;
    }

    /// Drains any autonomous [`DecodeJob`]s queued during rendering or error recovery.
    pub fn take_pending_decode_jobs(&mut self) -> Vec<DecodeJob> {
        std::mem::take(&mut self.pending_decode_jobs)
    }

    /// Returns and clears whether any command requested a wake of the decode thread
    /// (e.g. `SetPositionMs` or `Play` rewind on a buffered stream).
    pub fn take_decode_wake(&mut self) -> bool {
        std::mem::replace(&mut self.pending_decode_wake, false)
    }

    fn alloc_internal_load_gen(&mut self) -> u64 {
        let g = self.next_internal_load_gen;
        self.next_internal_load_gen = self.next_internal_load_gen.wrapping_add(1).max(0x8000_0000_0000_0001);
        g
    }

    #[inline]
    fn mark_dirty(&mut self, handle: SoundHandle) {
        if handle != 0 {
            self.dirty_handles.push(handle);
        }
    }

    /// Returns whether any sound status or global pause state changed since the
    /// last call to [`Self::take_dirty_state`].
    #[inline]
    pub fn has_dirty(&self) -> bool {
        self.clear_all_dirty || self.global_dirty || !self.dirty_handles.is_empty()
    }

    /// Drains pending snapshot dirty flags: `(clear_all, global_refresh, handles)`.
    pub fn take_dirty_state(&mut self) -> (bool, bool, Vec<SoundHandle>) {
        let clear = std::mem::take(&mut self.clear_all_dirty);
        let global = std::mem::take(&mut self.global_dirty);
        let handles = std::mem::take(&mut self.dirty_handles);
        (clear, global, handles)
    }

    pub fn is_wave_paused(&self) -> bool {
        self.wave_paused
    }

    fn alloc_internal_handle(&mut self) -> SoundHandle {
        let h = self.next_internal_handle;
        let next = self.next_internal_handle.wrapping_add(1);
        self.next_internal_handle = if (next & 0x8000_0000) == 0 || next == 0x8000_0000 {
            0x8000_0001
        } else {
            next
        };
        h
    }

    fn canonicalize_wav_arc(&mut self, canonical_path: PathBuf, wav: Arc<DecodedWav>) -> Arc<DecodedWav> {
        if let Some(existing) = self.wav_cache.get(&canonical_path) {
            return existing.clone();
        }
        if self.wav_cache.len() < 2048 {
            self.wav_cache.insert(canonical_path, wav.clone());
        }
        wav
    }

    /// Sets an explicit base directory for resolving relative game paths
    /// (defaults to process CWD when unset).
    pub fn set_base_dir(&mut self, dir: impl Into<PathBuf>) {
        self.base_dir = Some(dir.into());
    }

    /// Sets a deterministic seed for `.amb` random pitch/volume variations
    /// (useful for reproducible equality tests).
    pub fn set_rng_seed(&mut self, seed: u32) {
        self.amb_rng_seed = seed;
    }

    /// Starts recording all rendered 44100 Hz 16-bit stereo frames to `path`.
    pub fn start_recording(&mut self, path: &Path) -> std::io::Result<()> {
        self.stop_recording();
        self.recorder = Some(WavRecorder::create(path)?);
        Ok(())
    }

    /// Finalizes and closes any active WAV recording.
    pub fn stop_recording(&mut self) {
        if let Some(rec) = self.recorder.take() {
            rec.finish();
        }
    }

    fn alloc_handle(&mut self) -> SoundHandle {
        let h = self.next_handle;
        self.next_handle = self.next_handle.wrapping_add(1).max(1);
        h
    }

    fn resolve_path(&self, raw: &str) -> Option<PathBuf> {
        resolve_game_path(raw, self.base_dir.as_deref())
    }

    fn load_cached_wav(&mut self, path: &Path) -> Result<Arc<DecodedWav>, u32> {
        let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        if let Some(cached) = self.wav_cache.get(&key) {
            return Ok(cached.clone());
        }
        let decoded = decode_wav_file(&key).map_err(|e| {
            log::warn!("civ3-audio: failed decoding WAV {}: {e}", key.display());
            SNDERR_INVALID_FORMAT
        })?;
        let arc = Arc::new(decoded);
        if self.wav_cache.len() < 2048 {
            self.wav_cache.insert(key, arc.clone());
        }
        Ok(arc)
    }

    /// Returns `true` if an active software voice for the exact same decoded
    /// sample (`Arc::ptr_eq`) was already started within [`SAME_SOUND_DEDUP_FRAMES`].
    fn has_recent_voice_for_wav(&self, wav: &Arc<DecodedWav>) -> bool {
        self.sw_voices.iter().any(|v| {
            Arc::ptr_eq(&v.wav, wav)
                && self.total_frames_rendered.saturating_sub(v.started_at_frame)
                    < SAME_SOUND_DEDUP_FRAMES
        })
    }

    /// Returns whether `handle` is currently playing (SW voice, active stream,
    /// active `.amb` sequencer, active playlist track, or pending play while an
    /// async decode finishes).
    pub fn is_playing(&self, handle: SoundHandle) -> bool {
        match self.sounds.get(&handle) {
            Some(SoundSlot::Wave(w)) => {
                if let Some(s) = &w.stream {
                    s.playing
                } else if w.loading_gen.is_some() {
                    w.pending_play
                } else {
                    self.sw_voices.iter().any(|v| v.owner == handle)
                }
            }
            Some(SoundSlot::Amb(a)) => {
                a.pending_play
                    || a.sequencer.as_ref().is_some_and(|s| s.playing)
                    || self.sw_voices.iter().any(|v| v.owner == handle)
            }
            Some(SoundSlot::Playlist(p)) => p.current.is_some_and(|h| self.is_playing(h)),
            _ => false,
        }
    }

    fn voice_end_us(v: &SwVoice, now_us: u64) -> u64 {
        let fade_end_us = v
            .fade
            .as_ref()
            .and_then(FadeState::stop_remaining_frames)
            .map_or(u64::MAX, |rem| now_us.saturating_add(mix_frames_to_us(rem)));
        let eof_end_us = if v.looping {
            u64::MAX
        } else {
            let total = v.wav.frame_count() as f64;
            let rem_src = (total - v.pos).max(0.0);
            let rem_mix = rem_src / v.step.max(1e-9);
            now_us.saturating_add(mix_frames_to_us(rem_mix))
        };
        fade_end_us.min(eof_end_us)
    }

    /// Computes a self-contained, clock-projectable [`HandleStatus`] for `handle`
    /// at monotonic timestamp `now_us`.
    pub fn snapshot_handle(&self, handle: SoundHandle, now_us: u64) -> Option<HandleStatus> {
        let slot = self.sounds.get(&handle)?;
        let st = match slot {
            SoundSlot::Wave(w) => {
                let mut state_flags = 0u32;
                if w.is_loaded() {
                    state_flags |= STATE_LOADED;
                }
                if w.looping {
                    state_flags |= STATE_LOOPING;
                }
                if w.is_ds_stream() {
                    state_flags |= STATE_DS_BUFFER;
                }
                let duration_ms = w.duration_ms();
                if let Some(s) = &w.stream {
                    let looping = s.looping && s.chained_next.is_none();
                    let base_pos_ms = s.position_ms();
                    let stop_at_us = if !s.playing {
                        0
                    } else if s.paused {
                        u64::MAX
                    } else {
                        let fade_end_us = s
                            .fade
                            .as_ref()
                            .and_then(FadeState::stop_remaining_frames)
                            .map_or(u64::MAX, |rem| now_us.saturating_add(mix_frames_to_us(rem)));
                        let eof_end_us = if !looping && duration_ms > 0 && s.chained_next.is_none() {
                            let rem_ms = duration_ms.saturating_sub(base_pos_ms);
                            now_us.saturating_add(u64::from(rem_ms).saturating_mul(1000))
                        } else {
                            u64::MAX
                        };
                        fade_end_us.min(eof_end_us)
                    };
                    HandleStatus {
                        kind: w.kind,
                        state_flags,
                        wave_flags: w.flags,
                        duration_ms,
                        fade_out_ms: w.fade_out_ms,
                        playing: s.playing,
                        paused: s.paused,
                        looping,
                        report_position: true,
                        anchor_us: now_us,
                        base_pos_ms,
                        stop_at_us,
                    }
                } else if w.loading_gen.is_some() {
                    let base_pos_ms = w.pending_seek_ms.unwrap_or(0);
                    let stop_at_us = if !w.pending_play {
                        0
                    } else if let Some(rem) =
                        w.active_fade.as_ref().and_then(FadeState::stop_remaining_frames)
                    {
                        now_us.saturating_add(mix_frames_to_us(rem))
                    } else if w.looping || duration_ms == 0 {
                        u64::MAX
                    } else {
                        let rem_ms = duration_ms.saturating_sub(base_pos_ms);
                        now_us.saturating_add(u64::from(rem_ms).saturating_mul(1000))
                    };
                    HandleStatus {
                        kind: w.kind,
                        state_flags,
                        wave_flags: w.flags,
                        duration_ms,
                        fade_out_ms: w.fade_out_ms,
                        playing: w.pending_play,
                        paused: false,
                        looping: w.looping,
                        report_position: w.pending_is_stream,
                        anchor_us: now_us,
                        base_pos_ms,
                        stop_at_us,
                    }
                } else {
                    let mut any_voice = false;
                    let mut max_end_us = 0u64;
                    for v in &self.sw_voices {
                        if v.owner == handle {
                            any_voice = true;
                            max_end_us = max_end_us.max(Self::voice_end_us(v, now_us));
                        }
                    }
                    HandleStatus {
                        kind: w.kind,
                        state_flags,
                        wave_flags: w.flags,
                        duration_ms,
                        fade_out_ms: w.fade_out_ms,
                        playing: any_voice,
                        paused: false,
                        looping: w.looping,
                        report_position: false,
                        anchor_us: now_us,
                        base_pos_ms: 0,
                        stop_at_us: if any_voice { max_end_us } else { 0 },
                    }
                }
            }
            SoundSlot::Amb(a) => {
                let mut state_flags = 0u32;
                if a.sequencer.is_some() || a.loading_gen.is_some() {
                    state_flags |= STATE_LOADED;
                }
                if a.looping {
                    state_flags |= STATE_LOOPING;
                }
                let seq_playing = a.pending_play || a.sequencer.as_ref().is_some_and(|s| s.playing);
                let (playing, stop_at_us) = if seq_playing {
                    (true, u64::MAX)
                } else {
                    let mut any_voice = false;
                    let mut max_end_us = 0u64;
                    for v in &self.sw_voices {
                        if v.owner == handle {
                            any_voice = true;
                            max_end_us = max_end_us.max(Self::voice_end_us(v, now_us));
                        }
                    }
                    (any_voice, if any_voice { max_end_us } else { 0 })
                };
                HandleStatus {
                    kind: SoundKind::Amb,
                    state_flags,
                    wave_flags: a.flags_58,
                    duration_ms: 0,
                    fade_out_ms: 1000,
                    playing,
                    paused: false,
                    looping: a.looping,
                    report_position: false,
                    anchor_us: now_us,
                    base_pos_ms: 0,
                    stop_at_us,
                }
            }
            SoundSlot::Playlist(p) => {
                let mut state_flags = 0u32;
                if p.current.is_some() || p.queued.is_some() {
                    state_flags |= STATE_LOADED;
                }
                if p.queued.is_some() {
                    state_flags |= STATE_PLAYLIST_HAS_QUEUED;
                }
                if let Some(cur) = p.current.and_then(|h| self.snapshot_handle(h, now_us)) {
                    HandleStatus {
                        kind: SoundKind::Playlist,
                        state_flags,
                        wave_flags: 0,
                        duration_ms: cur.duration_ms,
                        fade_out_ms: 2000,
                        playing: cur.playing,
                        paused: cur.paused,
                        looping: cur.looping,
                        report_position: cur.report_position,
                        anchor_us: cur.anchor_us,
                        base_pos_ms: cur.base_pos_ms,
                        stop_at_us: cur.stop_at_us,
                    }
                } else {
                    HandleStatus {
                        kind: SoundKind::Playlist,
                        state_flags,
                        wave_flags: 0,
                        duration_ms: 0,
                        fade_out_ms: 2000,
                        playing: false,
                        paused: false,
                        looping: false,
                        report_position: false,
                        anchor_us: now_us,
                        base_pos_ms: 0,
                        stop_at_us: 0,
                    }
                }
            }
            SoundSlot::Stub(kind) => HandleStatus::new(*kind),
        };
        Some(st)
    }

    /// Snapshots all live handles (used on rare global events like `WavePause`/`WaveResume`).
    pub fn snapshot_all_handles(&self, now_us: u64) -> Vec<(SoundHandle, HandleStatus)> {
        self.sounds
            .keys()
            .filter_map(|&h| self.snapshot_handle(h, now_us).map(|st| (h, st)))
            .collect()
    }

    /// Starts an asynchronous load on `handle` without touching disk on the
    /// game or mixer threads. Returns `None` on an instant `wav_cache_by_raw`
    /// hit, or `Some(DecodeJob)` to hand to `civ3r-native-audio-decode`.
    pub fn begin_async_load(
        &mut self,
        handle: SoundHandle,
        load_gen: u64,
        raw_path: String,
        extra_flags: u32,
        want_stream: bool,
        probed_duration_ms: u32,
    ) -> Option<DecodeJob> {
        self.sw_voices.retain(|v| v.owner != handle);
        let base_dir = self.base_dir.clone();
        match self.sounds.get_mut(&handle) {
            Some(SoundSlot::Amb(a)) => {
                a.flags_58 |= extra_flags;
                let flags_58 = a.flags_58;
                a.sequencer = None;
                a.child_wavs.clear();
                a.root_notes.clear();
                a.load_gen = load_gen;
                a.loading_gen = Some(load_gen);
                a.pending_play = false;
                a.pending_anim_frame = None;
                self.mark_dirty(handle);
                Some(DecodeJob {
                    handle,
                    load_gen,
                    raw_path,
                    base_dir,
                    kind: DecodeKind::Amb { flags_58 },
                })
            }
            Some(SoundSlot::Wave(w)) => {
                w.flags |= extra_flags;
                if (extra_flags & 2) != 0 {
                    w.looping = true;
                }
                let auto_loop = w.looping;
                w.load_gen = load_gen;
                w.pending_play = false;
                w.pending_seek_ms = None;
                w.active_fade = None;
                w.probed_duration_ms = probed_duration_ms;
                w.pending_is_stream = want_stream;
                if !want_stream {
                    // Instant hit if this raw path was already decoded in memory
                    // (zero filesystem syscalls on game or mixer threads).
                    if let Some(cached) = self.wav_cache_by_raw.get(&raw_path).cloned() {
                        if let Some(SoundSlot::Wave(w)) = self.sounds.get_mut(&handle) {
                            w.stream = None;
                            w.wav = Some(cached);
                            w.loading_gen = None;
                        }
                        self.mark_dirty(handle);
                        return None;
                    }
                }
                if let Some(SoundSlot::Wave(w)) = self.sounds.get_mut(&handle) {
                    w.wav = None;
                    w.stream = None;
                    w.loading_gen = Some(load_gen);
                }
                self.mark_dirty(handle);
                Some(DecodeJob {
                    handle,
                    load_gen,
                    raw_path,
                    base_dir,
                    kind: if want_stream {
                        DecodeKind::WaveStream { auto_loop }
                    } else {
                        DecodeKind::WavePreload
                    },
                })
            }
            _ => None,
        }
    }

    /// Starts an asynchronous streaming track load for a Type 8 `MusicPlaylist`.
    pub fn begin_async_playlist_queue(
        &mut self,
        pl_handle: SoundHandle,
        track_handle: SoundHandle,
        load_gen: u64,
        raw_path: String,
        probed_duration_ms: u32,
    ) -> Option<DecodeJob> {
        let (cur_handle, scaled_vol, track_idx) = match self.sounds.get(&pl_handle) {
            Some(SoundSlot::Playlist(p)) if p.queued.is_none() => {
                (p.current, p.scaled_volume, p.find_track_index(&raw_path))
            }
            _ => return None,
        };

        let mut w = WaveObject::new(SoundKind::Wave);
        w.flags = 0x102;
        w.looping = true;
        w.volume = scaled_vol;
        w.load_gen = load_gen;
        w.loading_gen = Some(load_gen);
        w.pending_is_stream = true;
        w.probed_duration_ms = probed_duration_ms;
        w.playlist_owner_pending = Some(pl_handle);
        w.playlist_track_idx = track_idx;
        self.sounds.insert(track_handle, SoundSlot::Wave(w));

        if let Some(SoundSlot::Playlist(p)) = self.sounds.get_mut(&pl_handle) {
            p.queued = Some(track_handle);
        }
        if let Some(cur) = cur_handle {
            if let Some(SoundSlot::Wave(cw)) = self.sounds.get_mut(&cur) {
                if let Some(cst) = &mut cw.stream {
                    cst.chained_next = Some(track_handle);
                    cst.sync_auto_loop();
                } else {
                    cw.chained_next_pending = Some(track_handle);
                }
            }
            self.mark_dirty(cur);
        }
        self.mark_dirty(track_handle);
        self.mark_dirty(pl_handle);
        Some(DecodeJob {
            handle: track_handle,
            load_gen,
            raw_path,
            base_dir: self.base_dir.clone(),
            kind: DecodeKind::WaveStream { auto_loop: false },
        })
    }

    /// Installs a completed background [`DecodedResult`] onto the mixer thread,
    /// discarding stale generations, kicking off any `pending_play` immediately,
    /// and promoting/advancing playlists on decode failure instead of stalling.
    pub fn finish_async_decode(&mut self, result: DecodedResult) {
        let handle = result.handle;
        let raw_path = result.raw_path;
        let reported_dur = result.duration_ms;
        match result.payload {
            Ok(DecodedPayload::Wav { canonical_path, wav }) => {
                let wav = self.canonicalize_wav_arc(canonical_path, wav);
                if !raw_path.is_empty() && self.wav_cache_by_raw.len() < 2048 {
                    self.wav_cache_by_raw.insert(raw_path, wav.clone());
                }
                let should_play = match self.sounds.get_mut(&handle) {
                    Some(SoundSlot::Wave(w)) if w.load_gen == result.load_gen => {
                        w.stream = None;
                        w.wav = Some(wav);
                        w.loading_gen = None;
                        let p = w.pending_play;
                        w.pending_play = false;
                        p
                    }
                    _ => return,
                };
                if should_play {
                    let _ = self.cmd_play(handle);
                }
                self.mark_dirty(handle);
            }
            Ok(DecodedPayload::Stream(dec)) => {
                self.install_decoded_stream(handle, result.load_gen, StreamState::new(dec), reported_dur);
            }
            Ok(DecodedPayload::BufferedStream { ring, duration_ms }) => {
                let dur = if duration_ms > 0 { duration_ms } else { reported_dur };
                self.install_decoded_stream(
                    handle,
                    result.load_gen,
                    StreamState::new_buffered(ring),
                    dur,
                );
            }
            Ok(DecodedPayload::Amb {
                script,
                resolved_programs,
                child_wavs,
                root_notes,
                flags_58,
            }) => {
                let canonical_wavs: Vec<Arc<DecodedWav>> = child_wavs
                    .into_iter()
                    .map(|(p, w)| self.canonicalize_wav_arc(p, w))
                    .collect();
                let seed = self.amb_rng_seed;
                self.amb_rng_seed = self.amb_rng_seed.wrapping_add(1);
                let mut seq = AmbSequencer::new(&script, resolved_programs, seed);
                let pending_frame = match self.sounds.get_mut(&handle) {
                    Some(SoundSlot::Amb(a)) if a.load_gen == result.load_gen => {
                        a.flags_58 |= flags_58;
                        seq.flags_58 = a.flags_58;
                        seq.ms_per_frame = a.ms_per_frame;
                        seq.volume = a.volume;
                        seq.pan = a.pan;
                        seq.looping = a.looping;
                        let play_now = a.pending_play;
                        a.pending_play = false;
                        if play_now {
                            seq.start();
                        }
                        a.sequencer = Some(seq);
                        a.child_wavs = canonical_wavs;
                        a.root_notes = root_notes;
                        a.loading_gen = None;
                        let frame = a.pending_anim_frame.take();
                        if play_now { frame } else { None }
                    }
                    _ => return,
                };
                if let Some((frame, f58, mpf)) = pending_frame {
                    self.cmd_amb_set_anim_frame(handle, frame, f58, mpf);
                }
                self.mark_dirty(handle);
            }
            Err(err) => {
                log::warn!(
                    "civ3-audio: background decode failed for handle {handle} ({raw_path}, err={err:#x})"
                );
                let (pl_owner, was_pending_play, active_fade, pan) =
                    match self.sounds.get_mut(&handle) {
                        Some(SoundSlot::Wave(w)) if w.load_gen == result.load_gen => {
                            w.loading_gen = None;
                            let pp = w.pending_play;
                            w.pending_play = false;
                            (w.playlist_owner(), pp, w.active_fade.take(), w.pan)
                        }
                        Some(SoundSlot::Amb(a)) if a.load_gen == result.load_gen => {
                            a.loading_gen = None;
                            a.pending_play = false;
                            a.pending_anim_frame = None;
                            (None, false, None, 0)
                        }
                        _ => return,
                    };
                self.mark_dirty(handle);
                if let Some(pl) = pl_owner {
                    self.handle_playlist_decode_error(pl, handle, was_pending_play, active_fade, pan);
                }
            }
        }
    }

    fn install_decoded_stream(
        &mut self,
        handle: SoundHandle,
        load_gen: u64,
        mut st: StreamState,
        reported_dur: u32,
    ) {
        let pl_owner = match self.sounds.get_mut(&handle) {
            Some(SoundSlot::Wave(w)) if w.load_gen == load_gen => {
                if reported_dur > 0 {
                    w.probed_duration_ms = reported_dur;
                }
                if let Some(seek_ms) = w.pending_seek_ms.take() {
                    if st.seek_ms(seek_ms) {
                        self.pending_decode_wake = true;
                    }
                }
                st.looping = w.looping;
                st.volume = w.volume;
                st.pan = w.pan;
                st.fade = w.active_fade.take();
                st.chained_next = w.chained_next_pending.take();
                st.playlist_owner = w.playlist_owner_pending.take();
                st.sync_auto_loop();
                let pl = st.playlist_owner;
                let play_now = w.pending_play;
                w.pending_play = false;
                if play_now {
                    st.playing = true;
                    st.paused = false;
                }
                w.wav = None;
                w.stream = Some(st);
                w.loading_gen = None;
                pl
            }
            _ => return,
        };
        self.mark_dirty(handle);
        if let Some(pl) = pl_owner {
            if let Some(SoundSlot::Playlist(p)) = self.sounds.get_mut(&pl) {
                p.consecutive_errors = 0;
            }
            self.mark_dirty(pl);
        }
    }

    /// Recovers from a failed playlist track decode instead of going permanently
    /// silent: if `p.current` failed, promotes `p.queued` or advances autonomously
    /// to the next track in `p.synced_tracks` (bounded by `synced_tracks.len()`).
    fn handle_playlist_decode_error(
        &mut self,
        pl: SoundHandle,
        failed_handle: SoundHandle,
        was_pending_play: bool,
        inherited_fade: Option<FadeState>,
        pan: i32,
    ) {
        let (is_current, is_queued, cur_handle, next_queued, scaled_vol, next_auto) =
            match self.sounds.get_mut(&pl) {
                Some(SoundSlot::Playlist(p)) => {
                    let is_cur = p.current == Some(failed_handle);
                    let is_q = p.queued == Some(failed_handle);
                    if is_q {
                        p.queued = None;
                    }
                    let mut promoted_q = None;
                    let mut auto_track = None;
                    if is_cur {
                        p.current = None;
                        if let Some(q) = p.queued.take() {
                            p.current = Some(q);
                            promoted_q = Some(q);
                        } else if !p.synced_tracks.is_empty()
                            && p.consecutive_errors < p.synced_tracks.len()
                        {
                            p.consecutive_errors += 1;
                            p.current_track_idx = (p.current_track_idx + 1) % p.synced_tracks.len();
                            auto_track = Some((
                                p.current_track_idx,
                                p.synced_tracks[p.current_track_idx].clone(),
                            ));
                        }
                    }
                    (is_cur, is_q, p.current, promoted_q, p.scaled_volume, auto_track)
                }
                _ => return,
            };

        if is_queued {
            // Clear stale `chained_next` pointer on the currently playing track.
            if let Some(cur) = cur_handle {
                if let Some(SoundSlot::Wave(cw)) = self.sounds.get_mut(&cur) {
                    if let Some(cst) = &mut cw.stream {
                        if cst.chained_next == Some(failed_handle) {
                            cst.chained_next = None;
                        }
                    } else if cw.chained_next_pending == Some(failed_handle) {
                        cw.chained_next_pending = None;
                    }
                }
                self.mark_dirty(cur);
            }
            self.sounds.remove(&failed_handle);
            self.mark_dirty(pl);
            return;
        }

        if is_current {
            self.sounds.remove(&failed_handle);
            if let Some(next_h) = next_queued {
                if let Some(SoundSlot::Wave(nw)) = self.sounds.get_mut(&next_h) {
                    nw.volume = scaled_vol;
                    nw.pan = pan;
                    nw.looping = true;
                    let idx = nw.playlist_track_idx;
                    if let Some(nst) = &mut nw.stream {
                        nst.volume = scaled_vol;
                        nst.pan = pan;
                        nst.fade = inherited_fade;
                        nst.looping = true;
                        nst.playing = true;
                        nst.paused = false;
                    } else if nw.loading_gen.is_some() {
                        nw.active_fade = inherited_fade;
                        nw.pending_play = true;
                    }
                    if let Some(i) = idx {
                        if let Some(SoundSlot::Playlist(p)) = self.sounds.get_mut(&pl) {
                            p.current_track_idx = i;
                        }
                    }
                }
                self.mark_dirty(next_h);
            } else if let Some((next_idx, next_path)) = next_auto {
                let _ = was_pending_play;
                self.start_autonomous_playlist_track(
                    pl,
                    next_idx,
                    next_path,
                    scaled_vol,
                    pan,
                    inherited_fade,
                );
            }
            self.mark_dirty(pl);
        }
    }

    /// Starts the next track in `PlaylistObject::synced_tracks` autonomously
    /// (both on EOF during a game-thread stall and on decode error recovery).
    /// Returns the new track handle if it is immediately ready to mix.
    fn start_autonomous_playlist_track(
        &mut self,
        pl: SoundHandle,
        track_idx: usize,
        raw_path: String,
        vol: i32,
        pan: i32,
        inherited_fade: Option<FadeState>,
    ) -> Option<SoundHandle> {
        let next_h = self.alloc_internal_handle();
        let mut w = WaveObject::new(SoundKind::Wave);
        w.flags = 0x102;
        w.looping = true;
        w.volume = vol;
        w.pan = pan;
        w.playlist_owner_pending = Some(pl);
        w.playlist_track_idx = Some(track_idx);

        if self.async_decode_mode {
            let load_gen = self.alloc_internal_load_gen();
            w.load_gen = load_gen;
            w.loading_gen = Some(load_gen);
            w.pending_is_stream = true;
            w.pending_play = true;
            w.active_fade = inherited_fade;
            self.sounds.insert(next_h, SoundSlot::Wave(w));
            if let Some(SoundSlot::Playlist(p)) = self.sounds.get_mut(&pl) {
                p.current = Some(next_h);
                p.current_track_idx = track_idx;
            }
            self.pending_decode_jobs.push(DecodeJob {
                handle: next_h,
                load_gen,
                raw_path,
                base_dir: self.base_dir.clone(),
                kind: DecodeKind::WaveStream { auto_loop: false },
            });
            self.pending_decode_wake = true;
            self.mark_dirty(next_h);
            self.mark_dirty(pl);
            None
        } else {
            self.sounds.insert(next_h, SoundSlot::Wave(w));
            let res = self.cmd_load(next_h, &raw_path, 0x102);
            if res.snderr != SNDERR_OK {
                self.sounds.remove(&next_h);
                if let Some(SoundSlot::Playlist(p)) = self.sounds.get_mut(&pl) {
                    p.current = None;
                }
                self.mark_dirty(pl);
                return None;
            }
            if let Some(SoundSlot::Wave(nw)) = self.sounds.get_mut(&next_h) {
                nw.volume = vol;
                nw.pan = pan;
                nw.looping = true;
                if let Some(nst) = &mut nw.stream {
                    nst.volume = vol;
                    nst.pan = pan;
                    nst.fade = inherited_fade;
                    nst.looping = true;
                    nst.playing = true;
                    nst.paused = false;
                    nst.playlist_owner = Some(pl);
                }
            }
            if let Some(SoundSlot::Playlist(p)) = self.sounds.get_mut(&pl) {
                p.current = Some(next_h);
                p.current_track_idx = track_idx;
                p.consecutive_errors = 0;
            }
            self.mark_dirty(next_h);
            self.mark_dirty(pl);
            Some(next_h)
        }
    }

    /// Returns an iterator of `(handle, is_playing)` for syncing atomic state.
    pub fn playing_snapshot(&self, out: &mut Vec<(SoundHandle, bool)>) {
        out.clear();
        for &h in self.sounds.keys() {
            out.push((h, self.is_playing(h)));
        }
    }

    /// Executes one wire request against the engine and returns its [`Response`].
    pub fn handle_request(&mut self, hdr: RequestHeader, path: &str) -> Response {
        let Some(op) = Op::from_u32(hdr.op) else {
            return Response { snderr: SNDERR_INVALID_PARAM, ..Default::default() };
        };

        match op {
            Op::InitTimer => Response::default(),
            Op::ReleaseAll => {
                self.sw_voices.clear();
                self.sounds.clear();
                self.wave_open = false;
                self.midi_open = false;
                self.wave_paused = false;
                self.midi_paused = false;
                self.stop_recording();
                self.clear_all_dirty = true;
                Response::default()
            }
            Op::WaveOpen => {
                self.wave_open = true;
                self.wave_paused = false;
                self.global_dirty = true;
                Response::default()
            }
            Op::WaveClose => {
                self.sw_voices.clear();
                for slot in self.sounds.values_mut() {
                    if let SoundSlot::Wave(w) = slot {
                        w.pending_play = false;
                        if let Some(s) = &mut w.stream {
                            s.playing = false;
                        }
                    } else if let SoundSlot::Amb(a) = slot {
                        a.pending_play = false;
                    }
                }
                self.wave_open = false;
                self.stop_recording();
                self.global_dirty = true;
                Response::default()
            }
            Op::WavePause => {
                self.wave_paused = true;
                self.global_dirty = true;
                Response::default()
            }
            Op::WaveResume => {
                self.wave_paused = false;
                self.global_dirty = true;
                Response::default()
            }
            Op::WaveSetMasterVolume => {
                self.master_volume = hdr.a.clamp(0, 127);
                Response::default()
            }
            Op::WaveStartRecord => {
                let target = resolve_output_path(path, self.base_dir.as_deref())
                    .unwrap_or_else(|| PathBuf::from(path.replace('\\', "/")));
                match self.start_recording(&target) {
                    Ok(()) => Response::default(),
                    Err(_) => Response { snderr: SNDERR_FILE_OPEN, ..Default::default() },
                }
            }
            Op::WaveStopRecord => {
                self.stop_recording();
                Response::default()
            }
            Op::MidiOpen => {
                self.midi_open = true;
                self.midi_paused = false;
                Response::default()
            }
            Op::MidiClose => {
                for slot in self.sounds.values_mut() {
                    if let SoundSlot::Amb(a) = slot {
                        if let Some(seq) = &mut a.sequencer {
                            seq.stop();
                        }
                    }
                }
                self.midi_open = false;
                Response::default()
            }
            Op::MidiPause => {
                self.midi_paused = true;
                Response::default()
            }
            Op::MidiResume => {
                self.midi_paused = false;
                Response::default()
            }

            Op::CreateSound => {
                let kind = SoundKind::from_u32(hdr.a as u32).unwrap_or(SoundKind::Wave);
                let h = if hdr.handle != 0 { hdr.handle } else { self.alloc_handle() };
                let slot = match kind {
                    SoundKind::Wave | SoundKind::Type3 => SoundSlot::Wave(WaveObject::new(kind)),
                    SoundKind::Amb => SoundSlot::Amb(AmbObject::new()),
                    SoundKind::Playlist => SoundSlot::Playlist(PlaylistObject::new()),
                    other => SoundSlot::Stub(other),
                };
                self.sounds.insert(h, slot);
                self.mark_dirty(h);
                Response { snderr: SNDERR_OK, value: h, ..Default::default() }
            }
            Op::DeleteSound => {
                self.delete_sound(hdr.handle);
                Response::default()
            }
            Op::Load => self.cmd_load(hdr.handle, path, hdr.a as u32),
            Op::Unload => {
                self.cmd_unload(hdr.handle);
                Response::default()
            }
            Op::Play => self.cmd_play(hdr.handle),
            Op::Stop => {
                self.cmd_stop(hdr.handle, hdr.a != 0);
                Response::default()
            }
            Op::FadeOut => self.cmd_fade_out(hdr.handle),
            Op::FadeIn => self.cmd_fade_in(hdr.handle),
            Op::Fade => self.cmd_fade(hdr.handle, hdr.a, hdr.b, hdr.c),
            Op::Pause => {
                let mut pl_owner = None;
                if let Some(SoundSlot::Wave(w)) = self.sounds.get_mut(&hdr.handle) {
                    if let Some(s) = &mut w.stream {
                        s.paused = !s.paused;
                        pl_owner = s.playlist_owner;
                    }
                }
                self.mark_dirty(hdr.handle);
                if let Some(pl) = pl_owner {
                    self.mark_dirty(pl);
                }
                Response::default()
            }
            Op::SetVolume => {
                self.cmd_set_volume(hdr.handle, hdr.a);
                Response::default()
            }
            Op::SetPan => {
                self.cmd_set_pan(hdr.handle, hdr.a);
                Response::default()
            }
            Op::SetLoop => {
                self.cmd_set_loop(hdr.handle, hdr.a != 0);
                Response::default()
            }
            Op::SetPitch => {
                self.cmd_set_pitch(hdr.handle, hdr.a);
                Response::default()
            }
            Op::SetFlags => {
                if let Some(SoundSlot::Wave(w)) = self.sounds.get_mut(&hdr.handle) {
                    let f = hdr.a as u32;
                    w.flags |= f;
                    if (f & 2) != 0 {
                        w.looping = true;
                        if let Some(s) = &mut w.stream {
                            s.looping = true;
                        }
                    }
                    self.mark_dirty(hdr.handle);
                }
                Response::default()
            }
            Op::SetFadeMs => {
                if let Some(SoundSlot::Wave(w)) = self.sounds.get_mut(&hdr.handle) {
                    w.fade_out_ms = (hdr.a.max(0)) as u32;
                    self.mark_dirty(hdr.handle);
                }
                Response::default()
            }
            Op::SetFadeInMs => {
                if let Some(SoundSlot::Wave(w)) = self.sounds.get_mut(&hdr.handle) {
                    w.fade_in_ms = (hdr.a.max(0)) as u32;
                }
                Response::default()
            }
            Op::SetPositionMs => {
                let mut pl_owner = None;
                let mut wake = false;
                if let Some(SoundSlot::Wave(w)) = self.sounds.get_mut(&hdr.handle) {
                    let ms = hdr.a.max(0) as u32;
                    if let Some(s) = &mut w.stream {
                        wake = s.seek_ms(ms);
                        pl_owner = s.playlist_owner;
                    } else if w.loading_gen.is_some() {
                        w.pending_seek_ms = Some(ms);
                        pl_owner = w.playlist_owner_pending;
                    }
                }
                if wake {
                    self.pending_decode_wake = true;
                }
                self.mark_dirty(hdr.handle);
                if let Some(pl) = pl_owner {
                    self.mark_dirty(pl);
                }
                Response::default()
            }
            Op::QueryState => self.cmd_query_state(hdr.handle),
            Op::PlayInstance => {
                let res = self.cmd_play(hdr.handle);
                Response { snderr: res.snderr, value: 0, ..Default::default() }
            }
            Op::StartVoice => self.cmd_play(hdr.handle),

            Op::AmbSyncMeta => {
                if let Some(SoundSlot::Amb(a)) = self.sounds.get_mut(&hdr.handle) {
                    a.flags_58 = hdr.a as u32;
                    a.ms_per_frame = hdr.b as u32;
                    if let Some(seq) = &mut a.sequencer {
                        seq.flags_58 = a.flags_58;
                        seq.ms_per_frame = a.ms_per_frame;
                    }
                }
                Response::default()
            }
            Op::AmbSetAnimFrame => {
                let frame = hdr.a as u32;
                let flags_58 = hdr.b as u32;
                let ms_per_frame = hdr.c as u32;
                self.cmd_amb_set_anim_frame(hdr.handle, frame, flags_58, ms_per_frame);
                Response::default()
            }

            Op::PlaylistQueueTrack => self.cmd_playlist_queue_track(hdr.handle, path),
            Op::PlaylistSetScaledVolume => {
                self.cmd_playlist_set_scaled_volume(hdr.handle, hdr.a);
                Response::default()
            }
            Op::PlaylistFade => self.cmd_playlist_fade(hdr.handle, hdr.a, hdr.c),
            Op::PlaylistSyncTracks => {
                self.cmd_playlist_sync_tracks(hdr.handle, hdr.a, path);
                Response::default()
            }
            Op::Batch | Op::RegisterSharedState => Response::default(),
        }
    }

    fn delete_sound(&mut self, handle: SoundHandle) {
        self.sw_voices.retain(|v| v.owner != handle);
        let removed = self.sounds.remove(&handle);
        self.mark_dirty(handle);
        if let Some(SoundSlot::Playlist(p)) = removed {
            if let Some(cur) = p.current {
                self.delete_sound(cur);
            }
            if let Some(q) = p.queued {
                self.delete_sound(q);
            }
        }
    }

    fn cmd_unload(&mut self, handle: SoundHandle) {
        self.sw_voices.retain(|v| v.owner != handle);
        let mut pl_owner = None;
        match self.sounds.get_mut(&handle) {
            Some(SoundSlot::Wave(w)) => {
                pl_owner = w.playlist_owner();
                w.load_gen = w.load_gen.wrapping_add(1);
                w.loading_gen = None;
                w.pending_play = false;
                w.pending_seek_ms = None;
                w.wav = None;
                w.stream = None;
                w.active_fade = None;
            }
            Some(SoundSlot::Amb(a)) => {
                a.load_gen = a.load_gen.wrapping_add(1);
                a.loading_gen = None;
                a.pending_play = false;
                a.pending_anim_frame = None;
                a.sequencer = None;
                a.child_wavs.clear();
                a.root_notes.clear();
            }
            _ => {}
        }
        self.mark_dirty(handle);
        if let Some(pl) = pl_owner {
            self.mark_dirty(pl);
        }
    }

    fn cmd_load(&mut self, handle: SoundHandle, raw_path: &str, extra_flags: u32) -> Response {
        let Some(host_path) = self.resolve_path(raw_path) else {
            log::debug!("civ3-audio: file not found: {raw_path}");
            return Response { snderr: SNDERR_FILE_OPEN, ..Default::default() };
        };

        let is_amb = matches!(self.sounds.get(&handle), Some(SoundSlot::Amb(_)));
        if is_amb {
            return self.load_amb(handle, &host_path, extra_flags);
        }

        let Some(SoundSlot::Wave(w)) = self.sounds.get(&handle) else {
            return Response { snderr: SNDERR_OK, ..Default::default() };
        };
        let flags = w.flags | extra_flags;
        let is_mp3 = host_path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("mp3"));
        let want_stream = is_mp3 || (flags & 0x100) != 0;

        if want_stream {
            match StreamDecoder::open(&host_path) {
                Ok(dec) => {
                    let dur = dec.duration_ms();
                    if let Some(SoundSlot::Wave(w)) = self.sounds.get_mut(&handle) {
                        let mut st = StreamState::new(dec);
                        st.looping = w.looping;
                        st.volume = w.volume;
                        st.pan = w.pan;
                        w.wav = None;
                        w.stream = Some(st);
                        w.loading_gen = None;
                    }
                    self.mark_dirty(handle);
                    Response { snderr: SNDERR_OK, value: 1, extra1: dur, ..Default::default() }
                }
                Err(e) => {
                    log::warn!("civ3-audio: stream open failed for {}: {e}", host_path.display());
                    Response { snderr: SNDERR_INVALID_FORMAT, ..Default::default() }
                }
            }
        } else {
            match self.load_cached_wav(&host_path) {
                Ok(wav) => {
                    let dur = wav.duration_ms();
                    if let Some(SoundSlot::Wave(w)) = self.sounds.get_mut(&handle) {
                        w.stream = None;
                        w.wav = Some(wav);
                        w.loading_gen = None;
                    }
                    self.mark_dirty(handle);
                    Response { snderr: SNDERR_OK, value: 0, extra1: dur, ..Default::default() }
                }
                Err(err) => Response { snderr: err, ..Default::default() },
            }
        }
    }

    fn load_amb(&mut self, handle: SoundHandle, amb_path: &Path, flags_58: u32) -> Response {
        let Ok(bytes) = std::fs::read(amb_path) else {
            return Response { snderr: SNDERR_FILE_OPEN, ..Default::default() };
        };
        let script = match parse_amb(&bytes) {
            Ok(s) => s,
            Err(e) => {
                log::warn!("civ3-audio: failed parsing .amb {}: {e}", amb_path.display());
                return Response { snderr: SNDERR_INVALID_FORMAT, ..Default::default() };
            }
        };

        let relative = (flags_58 & 1) != 0;
        let mut child_wavs: Vec<Arc<DecodedWav>> = Vec::new();
        let mut root_notes: Vec<u8> = Vec::new();
        let mut wav_index_by_path: HashMap<PathBuf, usize> = HashMap::new();
        let mut resolved_programs: Vec<ResolvedProgram> = Vec::new();

        for prgm in &script.programs {
            let kmap = script
                .keymaps
                .iter()
                .find(|k| k.name == prgm.keymap_name)
                .or_else(|| {
                    script
                        .keymaps
                        .iter()
                        .find(|k| k.name.eq_ignore_ascii_case(&prgm.keymap_name))
                });
            let mut note_map = [None; 128];
            let mut all_wavs = Vec::new();
            let (kmap_flags, release_ms) = if let Some(km) = kmap {
                for entry in &km.entries {
                    if let Some(wp) = resolve_amb_wav(amb_path, &entry.wav_name, relative) {
                        let idx = if let Some(&existing) = wav_index_by_path.get(&wp) {
                            existing
                        } else if let Ok(wav) = self.load_cached_wav(&wp) {
                            let idx = child_wavs.len();
                            root_notes.push(wav.root_note);
                            child_wavs.push(wav);
                            wav_index_by_path.insert(wp, idx);
                            idx
                        } else {
                            continue;
                        };
                        all_wavs.push(idx);
                        let lo = entry.low_note.min(entry.high_note) as usize;
                        let hi = entry.high_note.max(entry.low_note).min(127) as usize;
                        for slot in &mut note_map[lo..=hi] {
                            *slot = Some(idx);
                        }
                    }
                }
                (km.flags, km.release_ms)
            } else {
                (0, 250)
            };

            resolved_programs.push(ResolvedProgram {
                id: prgm.id,
                flags: prgm.flags,
                pitch_min: prgm.pitch_min,
                pitch_max: prgm.pitch_max,
                vol_min: prgm.vol_min,
                vol_max: prgm.vol_max,
                kmap_flags,
                release_ms,
                note_map,
                all_wavs,
            });
        }

        let seed = self.amb_rng_seed;
        self.amb_rng_seed = self.amb_rng_seed.wrapping_add(1);
        let mut seq = AmbSequencer::new(&script, resolved_programs, seed);
        if let Some(SoundSlot::Amb(a)) = self.sounds.get_mut(&handle) {
            a.flags_58 |= flags_58;
            seq.flags_58 = a.flags_58;
            seq.ms_per_frame = a.ms_per_frame;
            seq.volume = a.volume;
            seq.pan = a.pan;
            seq.looping = a.looping;
            a.sequencer = Some(seq);
            a.child_wavs = child_wavs;
            a.root_notes = root_notes;
        }
        Response::default()
    }

    fn cmd_play(&mut self, handle: SoundHandle) -> Response {
        match self.sounds.get_mut(&handle) {
            Some(SoundSlot::Wave(w)) => {
                if let Some(st) = &mut w.stream {
                    st.volume = w.volume;
                    st.pan = w.pan;
                    st.looping = w.looping;
                    st.sync_auto_loop();
                    st.paused = false;
                    let mut wake = false;
                    if !st.playing {
                        st.fade = None;
                        if !st.at_start {
                            wake = st.rewind();
                        }
                        st.playing = true;
                    } else if st.fade.is_some_and(|f| f.is_stop_at_zero()) {
                        // Explicitly re-playing a stream that is mid-fade-out cancels
                        // the fade-out so playback continues cleanly.
                        st.fade = None;
                    }
                    let pl = st.playlist_owner;
                    if wake {
                        self.pending_decode_wake = true;
                    }
                    self.mark_dirty(handle);
                    if let Some(pl) = pl {
                        self.mark_dirty(pl);
                    }
                    return Response::default();
                }
                if w.loading_gen.is_some() {
                    w.pending_play = true;
                    if w.active_fade.is_some_and(|f| f.is_stop_at_zero()) {
                        w.active_fade = None;
                    }
                    let pl = w.playlist_owner_pending;
                    self.mark_dirty(handle);
                    if let Some(pl) = pl {
                        self.mark_dirty(pl);
                    }
                    return Response::default();
                }
                let Some(wav) = w.wav.clone() else {
                    return Response { snderr: SNDERR_UNLOADED, ..Default::default() };
                };
                if self.has_recent_voice_for_wav(&wav) {
                    self.mark_dirty(handle);
                    return Response::default();
                }
                // Enforce 16-voice polyphony cap per WaveSound.
                let active_count = self.sw_voices.iter().filter(|v| v.owner == handle).count();
                if active_count >= MAX_VOICES_PER_SOUND {
                    if let Some(idx) = self.sw_voices.iter().position(|v| v.owner == handle) {
                        self.sw_voices.remove(idx);
                    }
                }
                let (volume, pan, looping, pitch_cents, fade) = match self.sounds.get_mut(&handle) {
                    Some(SoundSlot::Wave(w)) => {
                        (w.volume, w.pan, w.looping, w.pitch_cents, w.active_fade.take())
                    }
                    _ => return Response { snderr: SNDERR_NO_OBJECT, ..Default::default() },
                };
                let ratio = pitch_ratio_from_cents(pitch_cents);
                let step = (f64::from(wav.sample_rate) / f64::from(MIX_SAMPLE_RATE)) * ratio;
                let voice = SwVoice {
                    wav,
                    pos: 0.0,
                    step,
                    volume,
                    pan,
                    looping,
                    fade,
                    amb_gate: None,
                    owner: handle,
                    started_at_frame: self.total_frames_rendered,
                };
                self.sw_voices.push(voice);
                self.mark_dirty(handle);
                Response::default()
            }
            Some(SoundSlot::Amb(a)) => {
                if a.loading_gen.is_some() && a.sequencer.is_none() {
                    a.pending_play = true;
                    self.mark_dirty(handle);
                    return Response::default();
                }
                let Some(seq) = &mut a.sequencer else {
                    return Response { snderr: SNDERR_UNLOADED, ..Default::default() };
                };
                seq.flags_58 = a.flags_58;
                seq.ms_per_frame = a.ms_per_frame;
                seq.volume = a.volume;
                seq.pan = a.pan;
                seq.looping = a.looping;
                if !seq.playing {
                    seq.start();
                }
                self.mark_dirty(handle);
                Response::default()
            }
            Some(SoundSlot::Playlist(_)) => self.cmd_playlist_play(handle),
            Some(SoundSlot::Stub(_)) => Response::default(),
            None => Response { snderr: SNDERR_NO_OBJECT, ..Default::default() },
        }
    }

    fn cmd_stop(&mut self, handle: SoundHandle, force_kill: bool) {
        let mut pl_owner = None;
        match self.sounds.get_mut(&handle) {
            Some(SoundSlot::Wave(w)) => {
                pl_owner = w.playlist_owner();
                w.pending_play = false;
                if let Some(st) = &mut w.stream {
                    st.playing = false;
                    st.fade = None;
                }
                self.sw_voices.retain(|v| v.owner != handle);
            }
            Some(SoundSlot::Amb(a)) => {
                a.pending_play = false;
                a.pending_anim_frame = None;
                let ring_out = (a.flags_58 & 2) != 0 && !force_kill;
                if let Some(seq) = &mut a.sequencer {
                    seq.stop();
                }
                if ring_out {
                    for v in &mut self.sw_voices {
                        if v.owner == handle {
                            v.looping = false;
                            v.amb_gate = None;
                        }
                    }
                } else {
                    self.sw_voices.retain(|v| v.owner != handle);
                }
            }
            Some(SoundSlot::Playlist(p)) => {
                let cur = p.current;
                if let Some(h) = cur {
                    self.cmd_stop(h, true);
                }
            }
            _ => {}
        }
        self.mark_dirty(handle);
        if let Some(pl) = pl_owner {
            self.mark_dirty(pl);
        }
    }

    fn cmd_fade_out(&mut self, handle: SoundHandle) -> Response {
        match self.sounds.get(&handle) {
            Some(SoundSlot::Wave(w)) => {
                let ms = w.fade_out_ms.max(1);
                self.cmd_fade_inner(handle, 0, -1, ms as i32, true, false)
            }
            Some(SoundSlot::Amb(_)) => {
                self.cmd_stop(handle, false);
                Response::default()
            }
            Some(SoundSlot::Playlist(_)) => {
                // Type8::vt[+0x28] (command 0x10) fades out current track over 2000ms,
                // stops playback, and clears `current`.
                self.cmd_playlist_fade_out(handle, 2000)
            }
            _ => Response::default(),
        }
    }

    fn cmd_fade_in(&mut self, handle: SoundHandle) -> Response {
        if let Some(SoundSlot::Wave(w)) = self.sounds.get(&handle) {
            let ms = w.fade_in_ms.max(1);
            let vol = w.volume;
            return self.cmd_fade_inner(handle, vol, 0, ms as i32, false, true);
        }
        Response::default()
    }

    /// `WaveSound::vt[+0x34](target_vol, start_vol, duration_ms)` where `-1`
    /// means "current volume" (`0x1003C2F0`). Unlike `Op::FadeOut` (`vt[+0x28]`),
    /// fading to `0` keeps the stream alive and held muted (`FadeState::Held(0.0)`)
    /// so a subsequent fade-up restores playback cleanly.
    fn cmd_fade(&mut self, handle: SoundHandle, target_arg: i32, start_arg: i32, ms: i32) -> Response {
        let clear_on_done = target_arg < 0;
        self.cmd_fade_inner(handle, target_arg, start_arg, ms, false, clear_on_done)
    }

    fn cmd_fade_inner(
        &mut self,
        handle: SoundHandle,
        target_arg: i32,
        start_arg: i32,
        ms: i32,
        stop_at_zero: bool,
        clear_on_done: bool,
    ) -> Response {
        let duration_ms = ms.max(1) as u32;
        if let Some(SoundSlot::Wave(w)) = self.sounds.get_mut(&handle) {
            let cur_norm = sw_volume_fixed(w.volume) as f64 / 65_536.0;
            let base_norm = if w.is_ds_stream() { w.volume as f64 / 127.0 } else { cur_norm };
            let start = if start_arg < 0 {
                if let Some(s) = &w.stream {
                    s.fade.as_ref().map(FadeState::current_level).unwrap_or(base_norm)
                } else if w.is_ds_stream() {
                    w.active_fade.as_ref().map(FadeState::current_level).unwrap_or(base_norm)
                } else {
                    self.sw_voices
                        .iter()
                        .find(|v| v.owner == handle)
                        .and_then(|v| v.fade.as_ref().map(FadeState::current_level))
                        .unwrap_or(cur_norm)
                }
            } else if w.is_ds_stream() {
                start_arg.clamp(0, 127) as f64 / 127.0
            } else {
                sw_volume_fixed(start_arg) as f64 / 65_536.0
            };
            let target = if target_arg < 0 {
                base_norm
            } else if w.is_ds_stream() {
                target_arg.clamp(0, 127) as f64 / 127.0
            } else {
                sw_volume_fixed(target_arg) as f64 / 65_536.0
            };
            let will_stop = stop_at_zero && target <= 0.0;
            let clear_done = !will_stop && (clear_on_done || (target > 0.0 && target >= base_norm - 1e-6));
            let fade = FadeState::new(start, target, duration_ms, will_stop, clear_done);
            let pl_owner = w.playlist_owner();
            if let Some(st) = &mut w.stream {
                st.fade = Some(fade);
            } else {
                let mut applied = false;
                for v in &mut self.sw_voices {
                    if v.owner == handle {
                        v.fade = Some(fade);
                        applied = true;
                    }
                }
                if !applied {
                    w.active_fade = Some(fade);
                }
            }
            if will_stop {
                self.mark_dirty(handle);
                if let Some(pl) = pl_owner {
                    self.mark_dirty(pl);
                }
            }
        }
        Response::default()
    }

    fn cmd_set_volume(&mut self, handle: SoundHandle, vol: i32) {
        let v = vol.clamp(0, 127);
        match self.sounds.get_mut(&handle) {
            Some(SoundSlot::Wave(w)) => {
                w.volume = v;
                if let Some(st) = &mut w.stream {
                    // Matches original sound.dll (0x1003693f: test [edi+0x58], 0x8):
                    // updating base/channel volume must NOT cancel an active fade
                    // (Civ3 calls Channel 0 set_volume on both title & credits music
                    // immediately after calling fade(2000) when entering/leaving Credits).
                    st.volume = v;
                }
                for voice in &mut self.sw_voices {
                    if voice.owner == handle {
                        voice.volume = v;
                    }
                }
            }
            Some(SoundSlot::Amb(a)) => {
                a.volume = v;
                if let Some(seq) = &mut a.sequencer {
                    seq.volume = v;
                }
            }
            Some(SoundSlot::Playlist(p)) => {
                p.volume = v;
                let cur = p.current;
                if let Some(h) = cur {
                    self.cmd_set_volume(h, v);
                }
            }
            _ => {}
        }
    }

    fn cmd_set_pan(&mut self, handle: SoundHandle, pan: i32) {
        let p = pan.clamp(-64, 63);
        match self.sounds.get_mut(&handle) {
            Some(SoundSlot::Wave(w)) => {
                w.pan = p;
                if let Some(st) = &mut w.stream {
                    st.pan = p;
                }
                for voice in &mut self.sw_voices {
                    if voice.owner == handle {
                        voice.pan = p;
                    }
                }
            }
            Some(SoundSlot::Amb(a)) => {
                a.pan = p;
                if let Some(seq) = &mut a.sequencer {
                    seq.pan = p;
                }
            }
            _ => {}
        }
    }

    fn cmd_set_loop(&mut self, handle: SoundHandle, looping: bool) {
        let mut pl_owner = None;
        match self.sounds.get_mut(&handle) {
            Some(SoundSlot::Wave(w)) => {
                w.looping = looping;
                if looping {
                    w.flags |= 2;
                } else {
                    w.flags &= !2;
                }
                pl_owner = w.playlist_owner();
                if let Some(st) = &mut w.stream {
                    st.looping = looping;
                    st.sync_auto_loop();
                }
                for voice in &mut self.sw_voices {
                    if voice.owner == handle {
                        voice.looping = looping;
                    }
                }
            }
            Some(SoundSlot::Amb(a)) => {
                a.looping = looping;
                if let Some(seq) = &mut a.sequencer {
                    seq.looping = looping;
                }
            }
            _ => {}
        }
        self.mark_dirty(handle);
        if let Some(pl) = pl_owner {
            self.mark_dirty(pl);
        }
    }

    fn cmd_set_pitch(&mut self, handle: SoundHandle, cents: i32) {
        if let Some(SoundSlot::Wave(w)) = self.sounds.get_mut(&handle) {
            w.pitch_cents = cents;
            let ratio = pitch_ratio_from_cents(cents);
            let mut touched = false;
            for voice in &mut self.sw_voices {
                if voice.owner == handle {
                    voice.step =
                        (f64::from(voice.wav.sample_rate) / f64::from(MIX_SAMPLE_RATE)) * ratio;
                    touched = true;
                }
            }
            if touched {
                self.mark_dirty(handle);
            }
        }
    }

    fn cmd_query_state(&self, handle: SoundHandle) -> Response {
        let mut bits = 0u32;
        let mut dur = 0u32;
        let mut pos = 0u32;
        if self.is_playing(handle) {
            bits |= STATE_PLAYING;
        }
        match self.sounds.get(&handle) {
            Some(SoundSlot::Wave(w)) => {
                if w.is_loaded() {
                    bits |= STATE_LOADED;
                }
                if w.looping {
                    bits |= STATE_LOOPING;
                }
                if w.is_ds_stream() {
                    bits |= STATE_DS_BUFFER;
                }
                dur = w.duration_ms();
                pos = w.position_ms();
            }
            Some(SoundSlot::Amb(a)) => {
                if a.sequencer.is_some() {
                    bits |= STATE_LOADED;
                }
                if a.looping {
                    bits |= STATE_LOOPING;
                }
            }
            Some(SoundSlot::Playlist(p)) => {
                if p.current.is_some() || p.queued.is_some() {
                    bits |= STATE_LOADED;
                }
                if p.queued.is_some() {
                    bits |= STATE_PLAYLIST_HAS_QUEUED;
                }
            }
            _ => {}
        }
        Response { snderr: SNDERR_OK, value: bits, extra1: dur, extra2: pos }
    }

    fn cmd_amb_set_anim_frame(
        &mut self,
        handle: SoundHandle,
        frame: u32,
        flags_58: u32,
        ms_per_frame: u32,
    ) {
        self.amb_actions_scratch.clear();
        let mut ended = false;
        if let Some(SoundSlot::Amb(a)) = self.sounds.get_mut(&handle) {
            a.flags_58 = flags_58;
            a.ms_per_frame = ms_per_frame;
            if let Some(seq) = &mut a.sequencer {
                let was_playing = seq.playing;
                seq.flags_58 = flags_58;
                seq.ms_per_frame = ms_per_frame;
                seq.set_anim_frame(frame, &a.root_notes, &mut self.amb_actions_scratch);
                if was_playing && !seq.playing {
                    ended = true;
                }
            } else if a.loading_gen.is_some() {
                a.pending_anim_frame = Some((frame, flags_58, ms_per_frame));
            }
        }
        self.apply_amb_actions(handle);
        if ended {
            self.mark_dirty(handle);
        }
    }

    fn apply_amb_actions(&mut self, handle: SoundHandle) {
        if self.amb_actions_scratch.is_empty() {
            return;
        }
        let actions = std::mem::take(&mut self.amb_actions_scratch);
        for action in &actions {
            match *action {
                AmbAction::NoteOn {
                    wav_index,
                    channel,
                    note,
                    gated,
                    volume,
                    pan,
                    pitch_cents,
                } => {
                    let wav = match self.sounds.get(&handle) {
                        Some(SoundSlot::Amb(a)) => a.child_wavs.get(wav_index).cloned(),
                        _ => None,
                    };
                    if let Some(wav) = wav {
                        if self.has_recent_voice_for_wav(&wav) {
                            continue;
                        }
                        let ratio = pitch_ratio_from_cents(pitch_cents);
                        let step =
                            (f64::from(wav.sample_rate) / f64::from(MIX_SAMPLE_RATE)) * ratio;
                        let has_smpl_loop = wav.loop_range.is_some();
                        self.sw_voices.push(SwVoice {
                            wav,
                            pos: 0.0,
                            step,
                            volume,
                            pan,
                            looping: gated && has_smpl_loop,
                            fade: None,
                            amb_gate: gated.then_some((handle, channel, note)),
                            owner: handle,
                            started_at_frame: self.total_frames_rendered,
                        });
                    }
                }
                AmbAction::NoteOff { channel, note, release_ms } => {
                    for v in &mut self.sw_voices {
                        if v.amb_gate == Some((handle, channel, note)) {
                            v.amb_gate = None;
                            if release_ms == 0 {
                                v.fade = Some(FadeState::new(0.0, 0.0, 1, true, false));
                            } else {
                                let cur = sw_volume_fixed(v.volume) as f64 / 65_536.0;
                                v.fade = Some(FadeState::new(cur, 0.0, release_ms, true, false));
                            }
                        }
                    }
                }
            }
        }
        self.amb_actions_scratch = actions;
        self.amb_actions_scratch.clear();
    }

    fn cmd_playlist_queue_track(&mut self, pl_handle: SoundHandle, raw_path: &str) -> Response {
        let Some(SoundSlot::Playlist(p)) = self.sounds.get(&pl_handle) else {
            return Response { snderr: SNDERR_NO_OBJECT, ..Default::default() };
        };
        if p.queued.is_some() {
            return Response { snderr: SNDERR_ALREADY_LOADED, ..Default::default() };
        }
        let cur_handle = p.current;
        let scaled_vol = p.scaled_volume;
        let track_idx = p.find_track_index(raw_path);

        // Create an internal streaming WaveSound for this track.
        let track_h = self.alloc_internal_handle();
        let mut w = WaveObject::new(SoundKind::Wave);
        w.flags = 0x102;
        w.looping = true;
        w.volume = scaled_vol;
        w.playlist_track_idx = track_idx;
        self.sounds.insert(track_h, SoundSlot::Wave(w));

        let load_res = self.cmd_load(track_h, raw_path, 0x102);
        if load_res.snderr != SNDERR_OK {
            self.sounds.remove(&track_h);
            return load_res;
        }
        if let Some(SoundSlot::Wave(w)) = self.sounds.get_mut(&track_h) {
            if let Some(st) = &mut w.stream {
                st.playlist_owner = Some(pl_handle);
                st.sync_auto_loop();
            }
        }

        // Store into queued slot and chain seamlessly if a current track exists.
        if let Some(SoundSlot::Playlist(p)) = self.sounds.get_mut(&pl_handle) {
            p.queued = Some(track_h);
        }
        if let Some(cur) = cur_handle {
            if let Some(SoundSlot::Wave(cw)) = self.sounds.get_mut(&cur) {
                if let Some(cst) = &mut cw.stream {
                    cst.chained_next = Some(track_h);
                    cst.sync_auto_loop();
                } else {
                    cw.chained_next_pending = Some(track_h);
                }
            }
            self.mark_dirty(cur);
        }
        self.mark_dirty(track_h);
        self.mark_dirty(pl_handle);
        Response { snderr: SNDERR_OK, value: track_h, ..Default::default() }
    }

    fn cmd_playlist_play(&mut self, pl_handle: SoundHandle) -> Response {
        let (cur, queued, scaled_vol) = match self.sounds.get(&pl_handle) {
            Some(SoundSlot::Playlist(p)) => (p.current, p.queued, p.scaled_volume),
            _ => return Response { snderr: SNDERR_NO_OBJECT, ..Default::default() },
        };
        if cur.is_none() && queued.is_none() {
            return Response { snderr: SNDERR_UNLOADED, ..Default::default() };
        }
        if self.is_playing(pl_handle) {
            return Response::default();
        }
        let target = if let Some(c) = cur {
            c
        } else {
            let q = queued.unwrap();
            let track_idx = match self.sounds.get(&q) {
                Some(SoundSlot::Wave(w)) => w.playlist_track_idx,
                _ => None,
            };
            if let Some(SoundSlot::Playlist(p)) = self.sounds.get_mut(&pl_handle) {
                p.current = Some(q);
                p.queued = None;
                if let Some(i) = track_idx {
                    p.current_track_idx = i;
                }
            }
            q
        };
        self.cmd_set_loop(target, true);
        self.cmd_set_volume(target, scaled_vol);
        let res = self.cmd_play(target);
        self.mark_dirty(pl_handle);
        res
    }

    fn cmd_playlist_set_scaled_volume(&mut self, pl_handle: SoundHandle, vol: i32) {
        let v = vol.clamp(0, 127);
        let cur = if let Some(SoundSlot::Playlist(p)) = self.sounds.get_mut(&pl_handle) {
            p.scaled_volume = v;
            p.current
        } else {
            None
        };
        if let Some(h) = cur {
            self.cmd_set_volume(h, v);
        }
    }

    /// `Playlist::vt[+0x28]` (`Op::FadeOut`, command `0x10`): fades out to 0,
    /// stops playback, and clears `p.current`.
    fn cmd_playlist_fade_out(&mut self, pl_handle: SoundHandle, ms: i32) -> Response {
        let cur = match self.sounds.get(&pl_handle) {
            Some(SoundSlot::Playlist(p)) => p.current,
            _ => return Response::default(),
        };
        let Some(h) = cur else { return Response::default() };
        self.cmd_fade_inner(h, 0, -1, ms, true, false)
    }

    /// `Playlist::vt[+0x34]` (`Op::PlaylistFade`, command `0x0e`): ducks/restores
    /// music volume (used by Diplomacy and Wonder/Victory movies) WITHOUT
    /// stopping playback or clearing `p.current`.
    fn cmd_playlist_fade(&mut self, pl_handle: SoundHandle, dir: i32, ms: i32) -> Response {
        let (cur, scaled_vol) = match self.sounds.get(&pl_handle) {
            Some(SoundSlot::Playlist(p)) => (p.current, p.scaled_volume),
            _ => return Response::default(),
        };
        let Some(h) = cur else { return Response::default() };
        if dir == 0 {
            self.cmd_fade_inner(h, 0, -1, ms, false, false)
        } else {
            // If already faded/ducked, ramp smoothly from the current attenuated level
            // (0.0 when held muted, or intermediate level if Diplomacy closed early).
            let has_fade = match self.sounds.get(&h) {
                Some(SoundSlot::Wave(w)) => {
                    w.stream.as_ref().is_some_and(|s| s.fade.is_some()) || w.active_fade.is_some()
                }
                _ => false,
            };
            let start_arg = if has_fade { -1 } else { 0 };
            self.cmd_fade_inner(h, scaled_vol, start_arg, ms, false, true)
        }
    }

    /// Stores the full NUL-separated track list from `PlaylistObj.tracks[0..40]`
    /// so the native engine can advance playlists autonomously during game-thread
    /// stalls or track decode errors.
    fn cmd_playlist_sync_tracks(&mut self, pl_handle: SoundHandle, hint_idx: i32, payload: &str) {
        let tracks: Vec<String> = payload
            .split('\0')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        if let Some(SoundSlot::Playlist(p)) = self.sounds.get_mut(&pl_handle) {
            p.synced_tracks = tracks;
            p.consecutive_errors = 0;
            if hint_idx >= 0 && (hint_idx as usize) < p.synced_tracks.len() {
                p.current_track_idx = hint_idx as usize;
            } else if p.current_track_idx >= p.synced_tracks.len() {
                p.current_track_idx = 0;
            }
        }
    }

    /// Mixes one active streaming `WaveSound` (`sh`) into `block_l[start_frame..chunk]`
    /// and `block_r[start_frame..chunk]` using block-based planar `f32` loops and
    /// `self.ds_gain_lut`.
    #[allow(clippy::too_many_arguments)]
    fn mix_one_stream_into_block(
        &mut self,
        sh: SoundHandle,
        block_l: &mut [f32],
        block_r: &mut [f32],
        start_frame: usize,
        chunk: usize,
        wake_decode: &mut bool,
    ) {
        let master = self.master_volume;
        let mut pos = start_frame;

        while pos < chunk {
            let need = chunk - pos;
            if self.stream_l_scratch.len() < need {
                self.stream_l_scratch.resize(need, 0.0);
                self.stream_r_scratch.resize(need, 0.0);
            }

            let Some(SoundSlot::Wave(w)) = self.sounds.get_mut(&sh) else {
                return;
            };
            let Some(st) = &mut w.stream else {
                return;
            };
            if !st.playing || st.paused {
                return;
            }

            match st.fade {
                None | Some(FadeState::Held(_)) => {
                    let eff_vol = match st.fade {
                        Some(FadeState::Held(lvl)) => (lvl * 127.0).trunc() as i32,
                        _ => st.volume,
                    };
                    let (got, hit_eof) = st.pull_44100_planar_f32(
                        &mut self.stream_l_scratch[..need],
                        &mut self.stream_r_scratch[..need],
                        wake_decode,
                    );
                    if got > 0 && eff_vol > 0 {
                        let gain = self.ds_gain_lut.gain_f32(eff_vol, master);
                        let (pl, pr) = self.ds_gain_lut.pan_f32(st.pan);
                        let gl = gain * pl;
                        let gr = gain * pr;
                        let dst_l = &mut block_l[pos..pos + got];
                        let dst_r = &mut block_r[pos..pos + got];
                        let src_l = &self.stream_l_scratch[..got];
                        let src_r = &self.stream_r_scratch[..got];
                        if gl == 1.0 && gr == 1.0 {
                            for i in 0..got {
                                dst_l[i] += src_l[i];
                                dst_r[i] += src_r[i];
                            }
                        } else {
                            for i in 0..got {
                                dst_l[i] += src_l[i] * gl;
                                dst_r[i] += src_r[i] * gr;
                            }
                        }
                    }
                    pos += got;
                    if hit_eof {
                        if let Some(next_h) = st.chained_next.take() {
                            st.playing = false;
                            self.promoted_scratch.push((sh, next_h, st.playlist_owner, pos));
                        } else if let Some(pl) = st.playlist_owner {
                            st.playing = false;
                            self.autonomous_eof_scratch.push((sh, pl, pos));
                        } else {
                            st.playing = false;
                            self.stopped_scratch.push(sh);
                        }
                        return;
                    }
                    if got == 0 {
                        return;
                    }
                }
                Some(FadeState::Ramping { .. }) => {
                    let (got, hit_eof) = st.pull_44100_planar_f32(
                        &mut self.stream_l_scratch[..need],
                        &mut self.stream_r_scratch[..need],
                        wake_decode,
                    );
                    let (pl, pr) = self.ds_gain_lut.pan_f32(st.pan);
                    let mut consumed = 0usize;
                    let mut stopped_by_fade = false;
                    let mut finished_ramp = false;

                    for i in 0..got {
                        let Some(fade) = &mut st.fade else {
                            break;
                        };
                        let eff_vol = (fade.current_level() * 127.0).trunc() as i32;
                        let done = fade.step_ramping();
                        let mut stop_now = false;
                        if let Some((stop, clear_on_done, target)) = done {
                            if stop {
                                st.fade = None;
                                st.playing = false;
                                stop_now = true;
                            } else if clear_on_done {
                                st.fade = None;
                                finished_ramp = true;
                            } else {
                                st.fade = Some(FadeState::Held(target));
                                finished_ramp = true;
                            }
                        }
                        if stop_now {
                            stopped_by_fade = true;
                            break;
                        }
                        if eff_vol > 0 {
                            let gain = self.ds_gain_lut.gain_f32(eff_vol, master);
                            block_l[pos + i] += self.stream_l_scratch[i] * gain * pl;
                            block_r[pos + i] += self.stream_r_scratch[i] * gain * pr;
                        }
                        consumed = i + 1;
                        if finished_ramp {
                            // Mix any already-pulled frames after ramp completion at the
                            // settled gain before looping for the rest of the block.
                            let settled_vol = match st.fade {
                                Some(FadeState::Held(lvl)) => (lvl * 127.0).trunc() as i32,
                                _ => st.volume,
                            };
                            if settled_vol > 0 && consumed < got {
                                let gain = self.ds_gain_lut.gain_f32(settled_vol, master);
                                let gl = gain * pl;
                                let gr = gain * pr;
                                for j in consumed..got {
                                    block_l[pos + j] += self.stream_l_scratch[j] * gl;
                                    block_r[pos + j] += self.stream_r_scratch[j] * gr;
                                }
                            }
                            consumed = got;
                            break;
                        }
                    }

                    if stopped_by_fade {
                        self.stopped_scratch.push(sh);
                        if let Some(pl) = st.playlist_owner {
                            self.faded_out_scratch.push((sh, pl));
                            self.stopped_scratch.push(pl);
                        }
                        return;
                    }
                    pos += consumed;
                    if hit_eof {
                        if let Some(next_h) = st.chained_next.take() {
                            st.playing = false;
                            self.promoted_scratch.push((sh, next_h, st.playlist_owner, pos));
                        } else if let Some(pl) = st.playlist_owner {
                            st.playing = false;
                            self.autonomous_eof_scratch.push((sh, pl, pos));
                        } else {
                            st.playing = false;
                            self.stopped_scratch.push(sh);
                        }
                        return;
                    }
                    if consumed == 0 {
                        return;
                    }
                }
            }
        }
    }

    /// Renders `out_l.len().min(out_r.len())` planar stereo `f32` frames at
    /// 44,100 Hz in `[-1.0, 1.0]`. Returns `true` if any buffered stream
    /// crossed its low-water mark or requested a decode thread wakeup.
    pub fn render_planar_f32(&mut self, out_l: &mut [f32], out_r: &mut [f32]) -> bool {
        let frames = out_l.len().min(out_r.len());
        if frames == 0 {
            return false;
        }
        if self.wave_paused {
            out_l[..frames].fill(0.0);
            out_r[..frames].fill(0.0);
            return false;
        }

        // Collect handles of active streaming WaveSounds & `.amb` sequencers once
        // per render call into reusable scratch buffers (zero heap allocations).
        self.stream_handles_scratch.clear();
        self.amb_handles_scratch.clear();
        for (&h, slot) in &self.sounds {
            match slot {
                SoundSlot::Wave(w) if w.stream.as_ref().is_some_and(|s| s.playing && !s.paused) => {
                    self.stream_handles_scratch.push(h);
                }
                SoundSlot::Amb(a) if a.sequencer.as_ref().is_some_and(|s| s.playing) => {
                    self.amb_handles_scratch.push(h);
                }
                _ => {}
            }
        }
        // Sort handles for strict determinism across HashMap iteration order.
        self.stream_handles_scratch.sort_unstable();
        self.amb_handles_scratch.sort_unstable();

        // Advance free-running `.amb` sequencers in 1 ms sub-blocks (44 frames);
        // when no `.amb` sequencer is active, render full 512-frame blocks.
        let sub_block = if !self.midi_paused && !self.amb_handles_scratch.is_empty() {
            44usize
        } else {
            512usize
        };
        let sw_bus_scale = self.ds_gain_lut.gain_f64(127, self.master_volume) * (1.0 / 32_768.0);
        let mut wake_decode = false;
        let mut done_frames = 0usize;

        while done_frames < frames {
            let chunk = (frames - done_frames).min(sub_block);
            let block_l = &mut out_l[done_frames..done_frames + chunk];
            let block_r = &mut out_r[done_frames..done_frames + chunk];
            block_l.fill(0.0);
            block_r.fill(0.0);

            // Step `.amb` sequencers (unless MIDI device paused).
            if !self.midi_paused && !self.amb_handles_scratch.is_empty() {
                let dt_ms = (chunk as f64 * 1000.0) / f64::from(MIX_SAMPLE_RATE);
                let amb_count = self.amb_handles_scratch.len();
                for ai in 0..amb_count {
                    let ah = self.amb_handles_scratch[ai];
                    self.amb_actions_scratch.clear();
                    let mut ended = false;
                    if let Some(SoundSlot::Amb(a)) = self.sounds.get_mut(&ah) {
                        if let Some(seq) = &mut a.sequencer {
                            let was_playing = seq.playing;
                            seq.advance(dt_ms, &a.root_notes, &mut self.amb_actions_scratch);
                            if was_playing && !seq.playing {
                                ended = true;
                            }
                        }
                    }
                    self.apply_amb_actions(ah);
                    if ended {
                        self.mark_dirty(ah);
                    }
                }
            }

            self.promoted_scratch.clear();
            self.autonomous_eof_scratch.clear();
            self.faded_out_scratch.clear();
            self.stopped_scratch.clear();

            // 1. Software-mixed WAV / `.amb` voices (skipped cleanly when none active).
            if !self.sw_voices.is_empty() {
                for i in 0..chunk {
                    let mut sw_l = 0.0_f64;
                    let mut sw_r = 0.0_f64;
                    let mut vi = 0;
                    while vi < self.sw_voices.len() {
                        if self.sw_voices[vi].mix_frame(&mut sw_l, &mut sw_r) {
                            vi += 1;
                        } else {
                            let removed = self.sw_voices.swap_remove(vi);
                            self.stopped_scratch.push(removed.owner);
                        }
                    }
                    block_l[i] = (sw_l * sw_bus_scale) as f32;
                    block_r[i] = (sw_r * sw_bus_scale) as f32;
                }
            }

            // 2. DirectSound streaming tracks (MP3 music / playlists), block-based.
            let stream_count = self.stream_handles_scratch.len();
            for si in 0..stream_count {
                let sh = self.stream_handles_scratch[si];
                self.mix_one_stream_into_block(sh, block_l, block_r, 0, chunk, &mut wake_decode);
            }

            // Clear playlist `current` and remove faded-out track on `Op::FadeOut`.
            if !self.faded_out_scratch.is_empty() {
                let mut faded = std::mem::take(&mut self.faded_out_scratch);
                for (old_h, pl) in faded.drain(..) {
                    if let Some(SoundSlot::Playlist(p)) = self.sounds.get_mut(&pl) {
                        if p.current == Some(old_h) {
                            p.current = None;
                        }
                    }
                    self.sounds.remove(&old_h);
                    self.stopped_scratch.push(old_h);
                    self.stopped_scratch.push(pl);
                }
                self.faded_out_scratch = faded;
            }

            // Handle seamless playlist promotions & autonomous advancement mid-block
            // (bounded to 4 hops to avoid infinite loops on empty tracks).
            for _hop in 0..4 {
                if self.promoted_scratch.is_empty() && self.autonomous_eof_scratch.is_empty() {
                    break;
                }
                let mut promoted = std::mem::take(&mut self.promoted_scratch);
                for (old_h, next_h, pl_owner, resume_at) in promoted.drain(..) {
                    let (vol, pan, fade) = match self.sounds.get_mut(&old_h) {
                        Some(SoundSlot::Wave(w)) => {
                            let f = w.stream.as_mut().and_then(|s| s.fade.take());
                            (w.volume, w.pan, f)
                        }
                        _ => (127, 0, None),
                    };
                    let mut ready_now = false;
                    let mut next_idx = None;
                    if let Some(SoundSlot::Wave(nw)) = self.sounds.get_mut(&next_h) {
                        nw.volume = vol;
                        nw.pan = pan;
                        nw.looping = true;
                        next_idx = nw.playlist_track_idx;
                        if let Some(nst) = &mut nw.stream {
                            nst.volume = vol;
                            nst.pan = pan;
                            nst.fade = fade;
                            nst.looping = true;
                            nst.playing = true;
                            nst.paused = false;
                            ready_now = true;
                        } else if nw.loading_gen.is_some() {
                            nw.active_fade = fade;
                            nw.pending_play = true;
                        }
                    }
                    if let Some(pl) = pl_owner {
                        if let Some(SoundSlot::Playlist(p)) = self.sounds.get_mut(&pl) {
                            p.current = Some(next_h);
                            p.queued = None;
                            if let Some(idx) = next_idx {
                                p.current_track_idx = idx;
                            }
                        }
                        self.stopped_scratch.push(pl);
                    }
                    self.sounds.remove(&old_h);
                    self.stopped_scratch.push(old_h);
                    self.stopped_scratch.push(next_h);
                    if ready_now {
                        self.stream_handles_scratch.push(next_h);
                        if resume_at < chunk {
                            self.mix_one_stream_into_block(
                                next_h,
                                block_l,
                                block_r,
                                resume_at,
                                chunk,
                                &mut wake_decode,
                            );
                        }
                    }
                }
                self.promoted_scratch = promoted;

                let mut auto_eofs = std::mem::take(&mut self.autonomous_eof_scratch);
                for (old_h, pl, resume_at) in auto_eofs.drain(..) {
                    let (vol, pan, fade, looping) = match self.sounds.get_mut(&old_h) {
                        Some(SoundSlot::Wave(w)) => {
                            let f = w.stream.as_mut().and_then(|s| s.fade.take());
                            let lp = w.stream.as_ref().is_some_and(|s| s.looping);
                            (w.volume, w.pan, f, lp)
                        }
                        _ => (127, 0, None, false),
                    };
                    let next_track = match self.sounds.get(&pl) {
                        Some(SoundSlot::Playlist(p))
                            if p.current == Some(old_h) && p.synced_tracks.len() > 1 =>
                        {
                            let next_idx = (p.current_track_idx + 1) % p.synced_tracks.len();
                            Some((next_idx, p.synced_tracks[next_idx].clone(), p.scaled_volume))
                        }
                        _ => None,
                    };

                    if let Some((next_idx, next_path, scaled_vol)) = next_track {
                        self.sounds.remove(&old_h);
                        self.stopped_scratch.push(old_h);
                        let next_vol = if vol > 0 { vol } else { scaled_vol };
                        if let Some(next_h) = self.start_autonomous_playlist_track(
                            pl, next_idx, next_path, next_vol, pan, fade,
                        ) {
                            self.stream_handles_scratch.push(next_h);
                            if resume_at < chunk {
                                self.mix_one_stream_into_block(
                                    next_h,
                                    block_l,
                                    block_r,
                                    resume_at,
                                    chunk,
                                    &mut wake_decode,
                                );
                            }
                        } else {
                            wake_decode = true;
                        }
                    } else if looping {
                        // Single-track or unsynced playlist: rewind and keep looping cleanly.
                        let mut rewound = false;
                        if let Some(SoundSlot::Wave(w)) = self.sounds.get_mut(&old_h) {
                            if let Some(st) = &mut w.stream {
                                st.fade = fade;
                                st.playing = true;
                                if st.rewind() {
                                    wake_decode = true;
                                }
                                rewound = true;
                            }
                        }
                        if rewound && resume_at < chunk {
                            self.mix_one_stream_into_block(
                                old_h,
                                block_l,
                                block_r,
                                resume_at,
                                chunk,
                                &mut wake_decode,
                            );
                        }
                    } else {
                        self.stopped_scratch.push(old_h);
                        self.stopped_scratch.push(pl);
                    }
                }
                self.autonomous_eof_scratch = auto_eofs;
            }

            let stopped_count = self.stopped_scratch.len();
            for i in 0..stopped_count {
                let h = self.stopped_scratch[i];
                self.mark_dirty(h);
            }

            done_frames += chunk;
            self.total_frames_rendered = self.total_frames_rendered.saturating_add(chunk as u64);
        }

        if self.recorder.is_some() {
            self.record_i16_scratch.resize(frames * 2, 0);
            for i in 0..frames {
                self.record_i16_scratch[i * 2] = clamp_i16(f64::from(out_l[i]) * 32_768.0);
                self.record_i16_scratch[i * 2 + 1] = clamp_i16(f64::from(out_r[i]) * 32_768.0);
            }
            if let Some(rec) = &mut self.recorder {
                rec.write_samples(&self.record_i16_scratch[..frames * 2]);
            }
        }

        wake_decode
    }

    /// Renders `out.len() / 2` stereo frames at 44100 Hz into interleaved `i16`.
    pub fn render_frames(&mut self, out: &mut [i16]) {
        let frames = out.len() / 2;
        if frames == 0 {
            return;
        }
        let mut l = std::mem::take(&mut self.render_l_scratch);
        let mut r = std::mem::take(&mut self.render_r_scratch);
        l.resize(frames, 0.0);
        r.resize(frames, 0.0);
        self.render_planar_f32(&mut l[..frames], &mut r[..frames]);
        for i in 0..frames {
            out[i * 2] = clamp_i16(f64::from(l[i]) * 32_768.0);
            out[i * 2 + 1] = clamp_i16(f64::from(r[i]) * 32_768.0);
        }
        self.render_l_scratch = l;
        self.render_r_scratch = r;
    }

    /// Renders stereo `f32` samples in `[-1.0, 1.0]` at 44100 Hz directly without
    /// `i16` quantization roundtrips.
    pub fn render_f32(&mut self, out: &mut [f32], _scratch_i16: &mut Vec<i16>) {
        let frames = out.len() / 2;
        if frames == 0 {
            return;
        }
        let mut l = std::mem::take(&mut self.render_l_scratch);
        let mut r = std::mem::take(&mut self.render_r_scratch);
        l.resize(frames, 0.0);
        r.resize(frames, 0.0);
        self.render_planar_f32(&mut l[..frames], &mut r[..frames]);
        for i in 0..frames {
            out[i * 2] = l[i];
            out[i * 2 + 1] = r[i];
        }
        self.render_l_scratch = l;
        self.render_r_scratch = r;
    }
}

impl Default for AudioEngine {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_wav(sample_rate: u32, samples: Vec<i16>) -> Arc<DecodedWav> {
        Arc::new(DecodedWav {
            sample_rate,
            channels: 1,
            samples,
            loop_range: None,
            root_note: 60,
        })
    }

    #[test]
    fn sw_mixer_renders_exact_unity_pan_and_volume() {
        let mut engine = AudioEngine::new();
        let h = engine.alloc_handle();
        let mut w = WaveObject::new(SoundKind::Wave);
        w.wav = Some(synthetic_wav(44_100, vec![10_000, -10_000, 20_000, -20_000]));
        w.volume = 64; // V = 33280 -> gain = 33280/65536 = 0.5078125
        w.pan = -32; // V_L = 49920, V_R = 16640
        engine.sounds.insert(h, SoundSlot::Wave(w));
        assert_eq!(engine.cmd_play(h).snderr, SNDERR_OK);
        assert!(engine.is_playing(h));

        let mut out = [0i16; 12]; // 6 frames
        engine.render_frames(&mut out);
        assert_eq!(out[0], clamp_i16(10_000.0 * (49_920.0 / 65_536.0)));
        assert_eq!(out[1], clamp_i16(10_000.0 * (16_640.0 / 65_536.0)));
        assert_eq!(out[2], clamp_i16(-10_000.0 * (49_920.0 / 65_536.0)));
        assert_eq!(out[3], clamp_i16(-10_000.0 * (16_640.0 / 65_536.0)));
        // Past end of 4-frame WAV -> silent and no longer playing.
        assert_eq!((out[8], out[9]), (0, 0));
        assert!(!engine.is_playing(h));
    }

    #[test]
    fn sw_mixer_22050_linear_upsamples_matching_dsound() {
        let mut engine = AudioEngine::new();
        let h = engine.alloc_handle();
        let mut w = WaveObject::new(SoundKind::Wave);
        w.wav = Some(synthetic_wav(22_050, vec![0, 1000, 2000, 3000]));
        engine.sounds.insert(h, SoundSlot::Wave(w));
        engine.cmd_play(h);

        let mut out = [0i16; 16]; // 8 frames at 44100 Hz
        engine.render_frames(&mut out);
        // Even frames = exact samples; odd frames = linear midpoints.
        assert_eq!(out[0], 0);
        assert_eq!(out[2], 500);
        assert_eq!(out[4], 1000);
        assert_eq!(out[6], 1500);
        assert_eq!(out[8], 2000);
        assert_eq!(out[10], 2500);
        assert_eq!(out[12], 3000);
    }

    #[test]
    fn fade_out_reaches_zero_and_stops_voice() {
        let mut engine = AudioEngine::new();
        let h = engine.alloc_handle();
        let mut w = WaveObject::new(SoundKind::Wave);
        w.wav = Some(synthetic_wav(44_100, vec![10_000; 44_100]));
        w.fade_out_ms = 10;
        engine.sounds.insert(h, SoundSlot::Wave(w));
        engine.cmd_play(h);
        engine.cmd_fade_out(h); // 10ms = 441 frames

        let mut out = vec![0i16; 1000 * 2];
        engine.render_frames(&mut out);
        assert!(out[0] > 9000);
        assert!(out[220 * 2] > 4000 && out[220 * 2] < 6000);
        assert_eq!(out[600 * 2], 0);
        assert!(!engine.is_playing(h));
    }

    #[test]
    fn renders_real_civ3_wav_mp3_amb_and_playlist_if_present() {
        let Ok(install) = std::env::var("CIV3_INSTALL") else {
            return;
        };
        let conquests = Path::new(&install).join("Conquests");
        if !conquests.is_dir() {
            return;
        }
        let conquests = conquests.as_path();
        let mut engine = AudioEngine::new();
        engine.set_base_dir(conquests);
        engine.set_rng_seed(0xC1F3);
        engine.handle_request(RequestHeader::new(Op::WaveOpen, 0), "");
        engine.handle_request(RequestHeader::new(Op::MidiOpen, 0), "");

        // 1. Short WAV SFX
        let r_wav = engine.handle_request(
            RequestHeader::new(Op::CreateSound, 0).with_a(SoundKind::Wave as i32),
            "",
        );
        assert_eq!(r_wav.snderr, SNDERR_OK);
        let h_wav = r_wav.value;
        let load_wav = engine.handle_request(
            RequestHeader::new(Op::Load, h_wav),
            r"..\Sounds\Button1.wav",
        );
        assert_eq!(load_wav.snderr, SNDERR_OK);
        assert_eq!(engine.handle_request(RequestHeader::new(Op::Play, h_wav), "").snderr, SNDERR_OK);
        assert!(engine.is_playing(h_wav));
        let mut buf = vec![0i16; 4096 * 2];
        engine.render_frames(&mut buf);
        assert!(buf.iter().any(|&s| s != 0), "WAV SFX produced silence");

        // 2. Real Civ3 .amb unit animation sound (sync mode with frame advance)
        let r_amb = engine.handle_request(
            RequestHeader::new(Op::CreateSound, 0).with_a(SoundKind::Amb as i32),
            "",
        );
        assert_eq!(r_amb.snderr, SNDERR_OK);
        let h_amb = r_amb.value;
        let load_amb = engine.handle_request(
            RequestHeader::new(Op::Load, h_amb).with_a(1), // relative WAV resolution
            r"..\Art\Units\Cavalry\CavalryAttack.amb",
        );
        if load_amb.snderr == SNDERR_OK {
            engine.handle_request(
                RequestHeader::new(Op::AmbSyncMeta, h_amb).with_a(3).with_b(66),
                "",
            );
            assert_eq!(engine.handle_request(RequestHeader::new(Op::Play, h_amb), "").snderr, SNDERR_OK);
            let mut amb_energy = 0i64;
            for frame in 0..16 {
                engine.handle_request(
                    RequestHeader::new(Op::AmbSetAnimFrame, h_amb)
                        .with_a(frame)
                        .with_b(3)
                        .with_c(66),
                    "",
                );
                let mut fbuf = vec![0i16; 2910 * 2]; // ~66ms
                engine.render_frames(&mut fbuf);
                amb_energy += fbuf.iter().map(|&s| i64::from(s).abs()).sum::<i64>();
            }
            assert!(amb_energy > 0, ".amb sequencer produced zero audio energy");
        }

        // 3. Real Civ3 Type 8 playlist (MP3 music stream)
        let r_pl = engine.handle_request(
            RequestHeader::new(Op::CreateSound, 0).with_a(SoundKind::Playlist as i32),
            "",
        );
        assert_eq!(r_pl.snderr, SNDERR_OK);
        let h_pl = r_pl.value;
        let q1 = engine.handle_request(
            RequestHeader::new(Op::PlaylistQueueTrack, h_pl),
            r"..\Sounds\build\Ancient\AncECfull.mp3",
        );
        assert_eq!(q1.snderr, SNDERR_OK);
        assert_eq!(engine.handle_request(RequestHeader::new(Op::Play, h_pl), "").snderr, SNDERR_OK);
        let mut mp3_buf = vec![0i16; 22_050 * 2];
        engine.render_frames(&mut mp3_buf);
        assert!(mp3_buf.iter().any(|&s| s != 0), "MP3 playlist produced silence");
    }

    #[test]
    fn dedup_coalesces_repeated_starts_within_50ms_and_allows_after_window() {
        assert_eq!(SAME_SOUND_DEDUP_MS, 50);
        assert_eq!(SAME_SOUND_DEDUP_FRAMES, 2_205);

        let mut engine = AudioEngine::new();
        let wav_a = synthetic_wav(44_100, vec![10_000; 22_050]);
        let wav_b = synthetic_wav(44_100, vec![5_000; 22_050]);

        let h1 = engine.alloc_handle();
        let mut w1 = WaveObject::new(SoundKind::Wave);
        w1.wav = Some(wav_a.clone());
        engine.sounds.insert(h1, SoundSlot::Wave(w1));

        let h2 = engine.alloc_handle();
        let mut w2 = WaveObject::new(SoundKind::Wave);
        w2.wav = Some(wav_a.clone());
        engine.sounds.insert(h2, SoundSlot::Wave(w2));

        let h_other = engine.alloc_handle();
        let mut wo = WaveObject::new(SoundKind::Wave);
        wo.wav = Some(wav_b);
        engine.sounds.insert(h_other, SoundSlot::Wave(wo));

        // 1. Blast 10 starts of the same sample within < 50 ms (same handle & second handle).
        assert_eq!(engine.cmd_play(h1).snderr, SNDERR_OK);
        for _ in 0..5 {
            assert_eq!(engine.cmd_play(h1).snderr, SNDERR_OK);
        }
        let mut tmp = vec![0i16; 1_000 * 2]; // ~22.7 ms (< 50 ms)
        engine.render_frames(&mut tmp);
        assert_eq!(tmp[0], 10_000, "single voice amplitude expected, no stacking");
        for _ in 0..4 {
            assert_eq!(engine.cmd_play(h2).snderr, SNDERR_OK);
        }
        assert_eq!(engine.sw_voices.len(), 1, "all starts within 50 ms must share one voice");

        // 2. Starting a different sample within 50 ms is unaffected.
        assert_eq!(engine.cmd_play(h_other).snderr, SNDERR_OK);
        assert_eq!(engine.sw_voices.len(), 2, "different sample must start immediately");
        let mut mix = vec![0i16; 10 * 2];
        engine.render_frames(&mut mix);
        assert_eq!(mix[0], 15_000, "both distinct samples should mix cleanly");

        // 3. Advance past the 50 ms window (total >= 2205 frames since first start).
        let mut advance = vec![0i16; 1_300 * 2]; // total 2310 frames > 2205
        engine.render_frames(&mut advance);
        assert_eq!(engine.cmd_play(h1).snderr, SNDERR_OK);
        assert_eq!(
            engine.sw_voices.len(),
            3,
            "start after 50 ms window must launch a new voice"
        );

        // 4. Explicit stop followed by immediate replay within 50 ms starts a fresh voice.
        engine.cmd_stop(h1, true);
        assert_eq!(engine.sw_voices.len(), 1); // only h_other remains
        assert_eq!(engine.cmd_play(h1).snderr, SNDERR_OK);
        assert_eq!(engine.sw_voices.len(), 2, "replay after explicit stop must start");
    }

    #[test]
    fn set_volume_preserves_active_stream_fade_out_for_credits_and_title_crossfade() {
        // Reproduces Civ3Conquests.exe 0x55047B..0x550554 -> 0x54FC81..0x54FD12:
        // both title music (0xA51FA0) and credits music (0xA51F30) share Channel 0.
        // Entering/leaving Credits calls `old.fade(2000)` then `Channel0::set_volume(vol)`
        // (which calls `set_volume` on BOTH tracks) then `new.play()`.
        // `SetVolume` must NOT cancel the active fade-out on the outgoing stream!
        let make_stream_wav = |amp: i16| -> Vec<u8> {
            let samples = vec![amp; 44_100]; // 1 s mono 44.1 kHz
            let data_bytes = (samples.len() * 2) as u32;
            let mut bytes = make_wav_header(44_100, 1, data_bytes).to_vec();
            bytes.extend_from_slice(bytemuck::cast_slice(&samples));
            bytes
        };

        let mut engine = AudioEngine::new();
        let h_title = engine
            .handle_request(
                RequestHeader::new(Op::CreateSound, 0).with_a(SoundKind::Wave as i32),
                "",
            )
            .value;
        let h_credits = engine
            .handle_request(
                RequestHeader::new(Op::CreateSound, 0).with_a(SoundKind::Wave as i32),
                "",
            )
            .value;

        for (h, amp) in [(h_title, 10_000i16), (h_credits, 6_000i16)] {
            engine.handle_request(RequestHeader::new(Op::SetFlags, h).with_a(0x506), "");
            engine.handle_request(RequestHeader::new(Op::SetLoop, h).with_a(1), "");
            let dec = StreamDecoder::from_bytes(make_stream_wav(amp), Some("wav")).unwrap();
            if let Some(SoundSlot::Wave(w)) = engine.sounds.get_mut(&h) {
                let mut st = StreamState::new(dec);
                st.looping = true;
                w.stream = Some(st);
            }
        }

        // 1. Title screen starts title music.
        assert_eq!(engine.handle_request(RequestHeader::new(Op::Play, h_title), "").snderr, SNDERR_OK);
        assert!(engine.is_playing(h_title));

        // 2. Enter Credits: fade title over 50 ms, refresh Channel 0 volume on BOTH, play credits.
        engine.handle_request(RequestHeader::new(Op::SetFadeMs, h_title).with_a(50), "");
        engine.handle_request(RequestHeader::new(Op::FadeOut, h_title), "");
        engine.handle_request(RequestHeader::new(Op::SetVolume, h_title).with_a(127), "");
        engine.handle_request(RequestHeader::new(Op::SetVolume, h_credits).with_a(127), "");
        assert_eq!(engine.handle_request(RequestHeader::new(Op::Play, h_credits), "").snderr, SNDERR_OK);

        // Advance 100 ms: title music must have faded out and stopped, leaving ONLY credits (6000).
        let mut buf = vec![0i16; 4_410 * 2];
        engine.render_frames(&mut buf);
        assert!(!engine.is_playing(h_title), "title music must stop after fade-out even with SetVolume");
        assert!(engine.is_playing(h_credits), "credits music must still be playing");
        let tail = buf[buf.len() - 2];
        assert!(
            (tail - 6_000).abs() <= 2,
            "after title fade-out completes, only credits (~6000) should sound, got {tail}"
        );

        // 3. Leave Credits: credits.is_playing() != 0 -> credits.fade(50) -> Channel 0 SetVolume on BOTH -> title.play().
        assert_ne!(
            engine.handle_request(RequestHeader::new(Op::QueryState, h_credits), "").value
                & STATE_PLAYING,
            0
        );
        engine.handle_request(RequestHeader::new(Op::SetFadeMs, h_credits).with_a(50), "");
        engine.handle_request(RequestHeader::new(Op::FadeOut, h_credits), "");
        engine.handle_request(RequestHeader::new(Op::SetVolume, h_title).with_a(127), "");
        engine.handle_request(RequestHeader::new(Op::SetVolume, h_credits).with_a(127), "");
        assert_eq!(engine.handle_request(RequestHeader::new(Op::Play, h_title), "").snderr, SNDERR_OK);

        // Advance 100 ms: credits music MUST have faded out and stopped, leaving ONLY title (10000).
        engine.render_frames(&mut buf);
        assert!(!engine.is_playing(h_credits), "credits music must stop after leaving Credits");
        assert!(engine.is_playing(h_title), "title music must be playing back on title screen");
        let tail2 = buf[buf.len() - 2];
        assert!(
            (tail2 - 10_000).abs() <= 2,
            "after credits fade-out completes, only title (~10000) should sound, got {tail2}"
        );

        // 4. Explicitly calling Play while a track is mid-fade-out cancels the fade-out and keeps playing.
        engine.handle_request(RequestHeader::new(Op::SetFadeMs, h_title).with_a(50), "");
        engine.handle_request(RequestHeader::new(Op::FadeOut, h_title), "");
        engine.handle_request(RequestHeader::new(Op::Play, h_title), "");
        engine.render_frames(&mut buf);
        assert!(engine.is_playing(h_title), "re-playing a fading-out stream must cancel fade-out");
    }

    #[test]
    fn stalled_caller_never_repeats_oneshots_or_parked_anim_sync_amb() {
        use crate::amb::{MidiEvent, MidiEventKind, PRGM_FIXED_PITCH, PRGM_GATED};

        let mut engine = AudioEngine::new();

        // 1. One-shot preloaded WaveSound (10 ms pulse).
        let h_wave = engine.alloc_handle();
        let mut w = WaveObject::new(SoundKind::Wave);
        w.wav = Some(synthetic_wav(44_100, vec![8_000i16; 441]));
        engine.sounds.insert(h_wave, SoundSlot::Wave(w));
        assert_eq!(engine.cmd_play(h_wave).snderr, SNDERR_OK);

        // 2. One-shot streaming WaveSound (`flags = 0x100`), plus verifying `SetFlags(0x102)`
        //    followed by `SetLoop(0)` clears bit 1 of `w.flags` so future reloads stay one-shot.
        let h_stream = engine
            .handle_request(
                RequestHeader::new(Op::CreateSound, 0).with_a(SoundKind::Wave as i32),
                "",
            )
            .value;
        engine.handle_request(RequestHeader::new(Op::SetFlags, h_stream).with_a(0x102), "");
        engine.handle_request(RequestHeader::new(Op::SetLoop, h_stream).with_a(0), "");
        if let Some(SoundSlot::Wave(sw)) = engine.sounds.get(&h_stream) {
            assert_eq!(sw.flags & 2, 0, "SetLoop(0) must clear bit 1 of wave flags");
            assert!(!sw.looping);
        }
        let samples = vec![6_000i16; 441];
        let mut wav_bytes = make_wav_header(44_100, 1, (samples.len() * 2) as u32).to_vec();
        wav_bytes.extend_from_slice(bytemuck::cast_slice(&samples));
        let dec = StreamDecoder::from_bytes(wav_bytes, Some("wav")).unwrap();
        if let Some(SoundSlot::Wave(sw)) = engine.sounds.get_mut(&h_stream) {
            let mut st = StreamState::new(dec);
            st.looping = sw.looping;
            sw.stream = Some(st);
        }
        assert_eq!(engine.cmd_play(h_stream).snderr, SNDERR_OK);

        // 3. Looping anim-sync AmbSound (`flags_58 = 2`, `looping = true`) that reaches
        //    EndOfTrack on a unit animation (e.g. SettlerRun / WorkerRoad) and then the game
        //    thread stalls for 3 full seconds with zero calls — including a child WAV with a
        //    `smpl` loop chunk (non-gated) to verify it plays once and never loops forever.
        let child_with_smpl_loop = Arc::new(DecodedWav {
            sample_rate: 44_100,
            channels: 1,
            samples: vec![4_000i16; 441],
            loop_range: Some((0, 441)),
            root_note: 60,
        });
        let script = AmbScript {
            programs: vec![],
            keymaps: vec![],
            ppq: 480,
            tracks: vec![vec![
                MidiEvent {
                    tick: 0,
                    kind: MidiEventKind::ProgramChange { channel: 0, program: 1 },
                },
                MidiEvent {
                    tick: 0,
                    kind: MidiEventKind::NoteOn { channel: 0, note: 60, velocity: 127 },
                },
                MidiEvent { tick: 480, kind: MidiEventKind::EndOfTrack },
            ]],
        };
        let mut note_map = [None; 128];
        note_map[60] = Some(0);
        let prog = ResolvedProgram {
            id: 1,
            flags: PRGM_FIXED_PITCH,
            pitch_min: 0,
            pitch_max: 0,
            vol_min: 0,
            vol_max: 0,
            kmap_flags: 0,
            release_ms: 250,
            note_map,
            all_wavs: vec![0],
        };
        let h_amb = engine.alloc_handle();
        let mut seq = AmbSequencer::new(&script, vec![prog], 1);
        seq.flags_58 = 2;
        seq.ms_per_frame = 100;
        seq.looping = true;
        engine.sounds.insert(
            h_amb,
            SoundSlot::Amb(AmbObject {
                sequencer: Some(seq),
                child_wavs: vec![child_with_smpl_loop.clone()],
                root_notes: vec![60],
                flags_58: 2,
                ms_per_frame: 100,
                volume: 127,
                pan: 0,
                looping: true,
                load_gen: 1,
                loading_gen: None,
                pending_play: false,
                pending_anim_frame: None,
            }),
        );
        assert_eq!(engine.cmd_play(h_amb).snderr, SNDERR_OK);
        // Advance unit animation to frame 5 (500 ms -> hits EndOfTrack), then duplicate Play
        // while already playing must NOT restart the sequencer.
        engine.cmd_amb_set_anim_frame(h_amb, 5, 2, 100);
        assert_eq!(engine.cmd_play(h_amb).snderr, SNDERR_OK);

        // 4. Gated AmbSound child WAV with `smpl` loop stopped with ring-out (`force_kill = false`):
        //    stopping the AmbSound must release `v.looping` so the voice finishes cleanly.
        let h_gated = engine.alloc_handle();
        let mut gated_prog = ResolvedProgram {
            id: 1,
            flags: PRGM_FIXED_PITCH | PRGM_GATED,
            pitch_min: 0,
            pitch_max: 0,
            vol_min: 0,
            vol_max: 0,
            kmap_flags: 0,
            release_ms: 250,
            note_map,
            all_wavs: vec![0],
        };
        gated_prog.note_map[60] = Some(0);
        let mut gated_seq = AmbSequencer::new(&script, vec![gated_prog], 1);
        gated_seq.flags_58 = 2;
        gated_seq.ms_per_frame = 100;
        engine.sounds.insert(
            h_gated,
            SoundSlot::Amb(AmbObject {
                sequencer: Some(gated_seq),
                child_wavs: vec![child_with_smpl_loop],
                root_notes: vec![60],
                flags_58: 2,
                ms_per_frame: 100,
                volume: 127,
                pan: 0,
                looping: false,
                load_gen: 1,
                loading_gen: None,
                pending_play: false,
                pending_anim_frame: None,
            }),
        );
        assert_eq!(engine.cmd_play(h_gated).snderr, SNDERR_OK);
        engine.cmd_amb_set_anim_frame(h_gated, 0, 2, 100);
        engine.cmd_stop(h_gated, false);

        // Render first 30 ms (1323 frames): all four one-shots play their 10 ms pulse and finish.
        let mut initial = vec![0i16; 1_323 * 2];
        engine.render_frames(&mut initial);
        assert!(initial.iter().any(|&s| s != 0), "initial playback must produce audio");

        // Now simulate a 3-second game-thread stall (zero game calls, 3 * 44100 frames)
        // with periodic status queries: output MUST be 100% silent with zero re-triggers!
        let mut stall_chunk = vec![0i16; 4_410 * 2]; // 100 ms chunks x 30 = 3.0 s
        for step in 0..30 {
            engine.render_frames(&mut stall_chunk);
            assert!(
                stall_chunk.iter().all(|&s| s == 0),
                "stalled caller step {step} produced unexpected non-zero audio (sound looped!)"
            );
            assert_eq!(
                engine.handle_request(RequestHeader::new(Op::QueryState, h_wave), "").value
                    & STATE_PLAYING,
                0,
                "one-shot WaveSound must stay stopped during stall"
            );
            assert_eq!(
                engine.handle_request(RequestHeader::new(Op::QueryState, h_stream), "").value
                    & STATE_PLAYING,
                0,
                "one-shot streaming WaveSound must stay stopped during stall"
            );
            assert_eq!(
                engine.handle_request(RequestHeader::new(Op::QueryState, h_gated), "").value
                    & STATE_PLAYING,
                0,
                "stopped gated AmbSound must finish ringing out and stay silent"
            );
        }
        assert!(engine.sw_voices.is_empty(), "no stray sw_voices may linger during stall");
    }

    #[test]
    fn playlist_fade_holds_muted_and_resumes_while_fade_out_stops_and_clears() {
        let dir = std::env::temp_dir().join(format!("civ3-pl-fade-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let write_const_wav = |name: &str, amp: i16, frames: usize| -> PathBuf {
            let p = dir.join(name);
            let samples = vec![amp; frames];
            let mut bytes = make_wav_header(44_100, 1, (samples.len() * 2) as u32).to_vec();
            bytes.extend_from_slice(bytemuck::cast_slice(&samples));
            std::fs::write(&p, bytes).unwrap();
            p
        };
        let track1 = write_const_wav("music1.wav", 10_000, 44_100); // 1 s
        let track2 = write_const_wav("music2.wav", 12_000, 44_100); // 1 s

        let mut engine = AudioEngine::new();
        let pl = engine
            .handle_request(
                RequestHeader::new(Op::CreateSound, 0).with_a(SoundKind::Playlist as i32),
                "",
            )
            .value;

        // Volume clamping: negative clamps to 0, >= 128 clamps to 127 (never wraps to 0).
        engine.handle_request(RequestHeader::new(Op::SetVolume, pl).with_a(-10), "");
        if let Some(SoundSlot::Playlist(p)) = engine.sounds.get(&pl) {
            assert_eq!(p.volume, 0);
        } else {
            panic!("expected playlist slot");
        }
        engine.handle_request(RequestHeader::new(Op::SetVolume, pl).with_a(128), "");
        if let Some(SoundSlot::Playlist(p)) = engine.sounds.get(&pl) {
            assert_eq!(p.volume, 127);
        } else {
            panic!("expected playlist slot");
        }

        // Queue track1, play, then queue track2 so promotion happens during diplomacy ducking.
        assert_eq!(
            engine
                .handle_request(RequestHeader::new(Op::PlaylistQueueTrack, pl), track1.to_str().unwrap())
                .snderr,
            SNDERR_OK
        );
        assert_eq!(engine.handle_request(RequestHeader::new(Op::Play, pl), "").snderr, SNDERR_OK);
        assert_eq!(
            engine
                .handle_request(RequestHeader::new(Op::PlaylistQueueTrack, pl), track2.to_str().unwrap())
                .snderr,
            SNDERR_OK
        );

        // 1. Diplomacy / Wonder movie duck: PlaylistFade(dir=0, ms=20) fades to 0 and HOLDS muted
        //    WITHOUT stopping or clearing p.current — even across 1.2s (spanning track1 -> track2 promotion!).
        engine.handle_request(
            RequestHeader::new(Op::PlaylistFade, pl).with_a(0).with_b(-1).with_c(20),
            "",
        );
        let mut ramp_down = vec![0i16; 2_205 * 2]; // 50 ms
        engine.render_frames(&mut ramp_down);
        assert_eq!(ramp_down[ramp_down.len() - 2], 0, "tail after fade down must be muted");

        let st_ducked = engine.handle_request(RequestHeader::new(Op::QueryState, pl), "").value;
        assert_ne!(st_ducked & STATE_PLAYING, 0, "PlaylistFade(0) must keep stream playing while ducked");
        assert_ne!(st_ducked & STATE_LOADED, 0, "PlaylistFade(0) must preserve p.current");

        // Render another 1.2 seconds while still in Diplomacy -> track1 finishes and promotes track2,
        // which MUST inherit Held(0.0) and stay silent!
        let mut hold_chunk = vec![0i16; 4_410 * 2];
        for step in 0..12 {
            engine.render_frames(&mut hold_chunk);
            assert!(
                hold_chunk.iter().all(|&s| s == 0),
                "ducked playlist must remain silent across track promotion (step {step})"
            );
        }
        let st_after_promo = engine.handle_request(RequestHeader::new(Op::QueryState, pl), "").value;
        assert_ne!(st_after_promo & STATE_PLAYING, 0);
        assert_eq!(
            st_after_promo & STATE_PLAYLIST_HAS_QUEUED,
            0,
            "track2 should have promoted to current while muted"
        );

        // 2. Close Diplomacy: PlaylistFade(dir=-1, b=0, ms=20) restores track2 cleanly to full amplitude!
        engine.handle_request(
            RequestHeader::new(Op::PlaylistFade, pl).with_a(-1).with_b(0).with_c(20),
            "",
        );
        let mut ramp_up = vec![0i16; 2_205 * 2]; // 50 ms
        engine.render_frames(&mut ramp_up);
        let tail = ramp_up[ramp_up.len() - 2];
        assert!(
            (tail - 12_000).abs() <= 4,
            "PlaylistFade(-1) after diplomacy must restore promoted track2 (~12000), got {tail}"
        );

        // 3. Explicit stop via Op::FadeOut (vt[+0x28]): fades out over 2000 ms, STOPS playback,
        //    and CLEARS p.current (`STATE_LOADED == 0`).
        engine.handle_request(RequestHeader::new(Op::FadeOut, pl), "");
        let mut stop_buf = vec![0i16; 4_410 * 2]; // 100 ms chunks x 22 = 2.2 s
        for _ in 0..22 {
            engine.render_frames(&mut stop_buf);
        }
        let st_stopped = engine.handle_request(RequestHeader::new(Op::QueryState, pl), "").value;
        assert_eq!(st_stopped & STATE_PLAYING, 0, "Op::FadeOut must stop playlist");
        assert_eq!(st_stopped & STATE_LOADED, 0, "Op::FadeOut must clear p.current");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn autonomous_playlist_advances_during_game_stall_and_honors_explicit_queue() {
        let dir = std::env::temp_dir().join(format!("civ3-pl-auto-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let write_const = |name: &str, amp: i16| -> PathBuf {
            let p = dir.join(name);
            let samples = vec![amp; 4_410]; // 100 ms at 44.1 kHz
            let mut bytes = make_wav_header(44_100, 1, (samples.len() * 2) as u32).to_vec();
            bytes.extend_from_slice(bytemuck::cast_slice(&samples));
            std::fs::write(&p, bytes).unwrap();
            p
        };
        let ta = write_const("a.wav", 4_000);
        let tb = write_const("b.wav", 8_000);
        let tc = write_const("c.wav", 12_000);

        let mut engine = AudioEngine::new();
        let pl = engine
            .handle_request(
                RequestHeader::new(Op::CreateSound, 0).with_a(SoundKind::Playlist as i32),
                "",
            )
            .value;

        // Sync full track list [A, B, C] from PlaylistObj.tracks.
        let synced = format!("{}\0{}\0{}", ta.display(), tb.display(), tc.display());
        engine.handle_request(RequestHeader::new(Op::PlaylistSyncTracks, pl).with_a(0), &synced);

        // Queue A and start playing; then simulate game thread stalling (zero further calls).
        assert_eq!(
            engine
                .handle_request(RequestHeader::new(Op::PlaylistQueueTrack, pl), ta.to_str().unwrap())
                .snderr,
            SNDERR_OK
        );
        assert_eq!(engine.handle_request(RequestHeader::new(Op::Play, pl), "").snderr, SNDERR_OK);

        // Render 350 ms across 3.5 tracks: must play A (4000) -> B (8000) -> C (12000) -> A (4000)
        // autonomously with ZERO silence gaps!
        let mut buf = vec![0i16; 15_435 * 2]; // 350 ms
        engine.render_frames(&mut buf);
        let sample_at_ms = |ms: usize| -> i16 { buf[(ms * 44_100 / 1000) * 2] };
        assert!((sample_at_ms(50) - 4_000).abs() <= 4, "expected track A at 50 ms, got {}", sample_at_ms(50));
        assert!((sample_at_ms(150) - 8_000).abs() <= 4, "expected track B at 150 ms, got {}", sample_at_ms(150));
        assert!((sample_at_ms(250) - 12_000).abs() <= 4, "expected track C at 250 ms, got {}", sample_at_ms(250));
        assert!((sample_at_ms(320) - 4_000).abs() <= 4, "expected wrap to track A at 320 ms, got {}", sample_at_ms(320));

        // Now game thread wakes up during track A and explicitly queues track C (skipping B):
        // explicit queue MUST be honored over autonomous round-robin!
        assert_eq!(
            engine
                .handle_request(RequestHeader::new(Op::PlaylistQueueTrack, pl), tc.to_str().unwrap())
                .snderr,
            SNDERR_OK
        );
        let mut buf2 = vec![0i16; 6_615 * 2]; // 150 ms -> past end of A into C
        engine.render_frames(&mut buf2);
        let tail = buf2[buf2.len() - 2];
        assert!(
            (tail - 12_000).abs() <= 4,
            "explicit PlaylistQueueTrack(C) must override autonomous B, got {tail}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn playlist_decode_error_promotes_queued_or_advances_synced_tracks() {
        let dir = std::env::temp_dir().join(format!("civ3-pl-err-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let good = dir.join("good.wav");
        let samples = vec![9_000i16; 8_820];
        let mut bytes = make_wav_header(44_100, 1, (samples.len() * 2) as u32).to_vec();
        bytes.extend_from_slice(bytemuck::cast_slice(&samples));
        std::fs::write(&good, bytes).unwrap();
        let bad = dir.join("missing.mp3");

        // Case 1: p.current fails async decode while p.queued is ready -> promotes p.queued!
        let mut engine = AudioEngine::new();
        engine.set_async_decode_mode(true);
        let pl = engine
            .handle_request(
                RequestHeader::new(Op::CreateSound, 0).with_a(SoundKind::Playlist as i32),
                "",
            )
            .value;
        let h_bad = engine.alloc_handle();
        let h_good = engine.alloc_handle();
        let _ = engine.begin_async_playlist_queue(pl, h_bad, 1, bad.to_string_lossy().into_owned(), 0);
        assert_eq!(engine.handle_request(RequestHeader::new(Op::Play, pl), "").snderr, SNDERR_OK);
        let job_good = engine
            .begin_async_playlist_queue(pl, h_good, 2, good.to_string_lossy().into_owned(), 200)
            .expect("queued job");
        let mut cache = HashMap::new();
        let res_good = execute_decode_job(job_good, &mut cache);
        engine.finish_async_decode(res_good);

        // Now deliver Err for h_bad (p.current): h_good MUST be promoted immediately and start playing!
        engine.finish_async_decode(DecodedResult {
            handle: h_bad,
            load_gen: 1,
            raw_path: bad.to_string_lossy().into_owned(),
            duration_ms: 0,
            payload: Err(SNDERR_INVALID_FORMAT),
        });
        assert!(engine.is_playing(pl), "playlist must promote queued track on current decode error");
        let mut out = vec![0i16; 512 * 2];
        engine.render_frames(&mut out);
        assert!((out[0] - 9_000).abs() <= 4, "promoted good track should sound (~9000), got {}", out[0]);

        // Case 2: p.current fails with p.queued == None -> autonomously skips to next synced track!
        let pl2 = engine
            .handle_request(
                RequestHeader::new(Op::CreateSound, 0).with_a(SoundKind::Playlist as i32),
                "",
            )
            .value;
        let synced = format!("{}\0{}", bad.display(), good.display());
        engine.handle_request(RequestHeader::new(Op::PlaylistSyncTracks, pl2).with_a(0), &synced);
        let h_bad2 = engine.alloc_handle();
        let _ = engine.begin_async_playlist_queue(pl2, h_bad2, 10, bad.to_string_lossy().into_owned(), 0);
        assert_eq!(engine.handle_request(RequestHeader::new(Op::Play, pl2), "").snderr, SNDERR_OK);
        engine.finish_async_decode(DecodedResult {
            handle: h_bad2,
            load_gen: 10,
            raw_path: bad.to_string_lossy().into_owned(),
            duration_ms: 0,
            payload: Err(SNDERR_FILE_OPEN),
        });
        let jobs = engine.take_pending_decode_jobs();
        assert_eq!(jobs.len(), 1, "should emit autonomous DecodeJob for good.wav");
        assert!(jobs[0].raw_path.ends_with("good.wav"));
        let res2 = execute_decode_job(jobs.into_iter().next().unwrap(), &mut cache);
        engine.finish_async_decode(res2);
        assert!(engine.is_playing(pl2), "autonomous error-promoted track must play");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
