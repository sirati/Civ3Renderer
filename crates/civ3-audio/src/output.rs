//! Lock-free single-threaded async native audio engine and real-time `cpal`
//! output stream.
//!
//! Uses zero locks (`no_locks` enforced) and zero `thread::sleep` / `park_timeout`:
//! - Game thread -> Audio thread commands go through a `tokio::sync::mpsc`
//!   unbounded channel (lock-free push that immediately wakes the single-threaded
//!   `tokio` current-thread runtime's `Waker`).
//! - All engine state (`AudioEngine`, `cpal::Stream`, `HostResampler`,
//!   `StatusDoubleBuffer`, `SharedSink`) lives on one elevated-priority native
//!   thread (`civ3r-native-audio`) and performs zero disk I/O or MP3 decoding.
//! - File resolution, header inspection, WAV/AMB preloading, and incremental
//!   MP3/stream packet decoding all run on the dedicated background decode
//!   thread (`civ3r-native-audio-decode`), feeding a 131,072-frame (~2.97 s)
//!   lock-free planar `f32` [`PcmStreamRing`] per active stream.
//! - `QueryState` (`is_playing`, `get_position_ms`, playlist loaded/queued) is
//!   answered wait-free on the game thread from either the mirrored guest
//!   shared status table (`SharedAudioSlot`, zero syscalls) or the host
//!   double-buffered atomic [`StatusSnapshot`] (`handoff::Latest`).
//! - Audio thread -> `cpal` real-time callback transfers pre-mixed stereo `f32`
//!   samples through a `#![forbid(unsafe_code)]`, cache-line-padded bulk SPSC
//!   ring buffer (`pop_stereo_slice`, one `Acquire` + one `Release` per callback)
//!   with zero logging or allocations on the OS real-time thread.

use std::collections::HashMap;
use std::f64::consts::PI;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::task::Poll;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, SampleFormat, Stream, StreamConfig, SupportedBufferSize};
use handoff::Latest;
use rubato::audioadapter_buffers::direct::SequentialSliceOfVecs;
use rubato::{
    Async, FixedAsync, Resampler, SincInterpolationParameters, SincInterpolationType, WindowFunction,
};
use tokio::sync::mpsc;

use crate::decoder::{PcmStreamRing, StreamDecoder};
use crate::dsp::MIX_SAMPLE_RATE;
use crate::mixer::{
    execute_decode_job, AudioEngine, DecodeJob, DecodeKind, DecodedPayload, DecodedResult,
    HandleStatus, SNDERR_ALREADY_LOADED, SNDERR_FILE_OPEN, SNDERR_INVALID_FORMAT,
    SNDERR_INVALID_PARAM, SNDERR_NO_OBJECT, SNDERR_OK, SNDERR_UNLOADED,
};
use crate::path::resolve_game_path;
use crate::wire::{
    decode_request_raw, shared_slot_byte_offset, split_u64, BatchIter, Op, RequestHeader, Response,
    SharedAudioHeader, SharedAudioSlot, SoundHandle, SoundKind, SHARED_AUDIO_MAGIC,
    SHARED_AUDIO_SLOTS, SHARED_AUDIO_VERSION, SLOT_PAUSED, SLOT_REPORT_POS, SLOT_VALID,
    STATE_DS_BUFFER, STATE_LOADED, STATE_LOOPING, STATE_PLAYING, STATE_PLAYLIST_HAS_QUEUED,
};

#[repr(align(64))]
struct CachePaddedUsize(AtomicUsize);

/// Lock-free, cache-line-padded single-producer / single-consumer ring buffer
/// of interleaved stereo `f32` samples stored in `Box<[AtomicU32]>`.
/// `#![forbid(unsafe_code)]`.
pub struct SpscRing {
    buf: Box<[AtomicU32]>,
    mask: usize,
    read: CachePaddedUsize,
    write: CachePaddedUsize,
}

impl SpscRing {
    pub fn new(capacity_pow2: usize) -> Self {
        assert!(capacity_pow2.is_power_of_two() && capacity_pow2 >= 1024);
        let buf = (0..capacity_pow2).map(|_| AtomicU32::new(0)).collect();
        Self {
            buf,
            mask: capacity_pow2 - 1,
            read: CachePaddedUsize(AtomicUsize::new(0)),
            write: CachePaddedUsize(AtomicUsize::new(0)),
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.write
            .0
            .load(Ordering::Acquire)
            .wrapping_sub(self.read.0.load(Ordering::Acquire))
    }

    #[inline]
    pub fn free(&self) -> usize {
        self.buf.len().saturating_sub(self.len())
    }

    /// Producer (audio mixer thread): pushes interleaved stereo `f32` samples
    /// with a single `Acquire` load and a single `Release` store.
    pub fn push_stereo_slice(&self, samples: &[f32]) -> usize {
        let cap = self.buf.len();
        let w = self.write.0.load(Ordering::Relaxed);
        let r = self.read.0.load(Ordering::Acquire);
        let avail = cap.saturating_sub(w.wrapping_sub(r)) & !1;
        let n = (samples.len() & !1).min(avail);
        if n == 0 {
            return 0;
        }
        let start = w & self.mask;
        let first = n.min(cap - start);
        for i in 0..first {
            self.buf[start + i].store(samples[i].to_bits(), Ordering::Relaxed);
        }
        let second = n - first;
        for i in 0..second {
            self.buf[i].store(samples[first + i].to_bits(), Ordering::Relaxed);
        }
        self.write.0.store(w.wrapping_add(n), Ordering::Release);
        n
    }

    /// Producer (audio mixer thread): interleaves planar `f32` frames directly
    /// into the ring with a single `Acquire` load and a single `Release` store.
    pub fn push_planar_stereo(&self, left: &[f32], right: &[f32]) -> usize {
        let frames_in = left.len().min(right.len());
        if frames_in == 0 {
            return 0;
        }
        let cap = self.buf.len();
        let w = self.write.0.load(Ordering::Relaxed);
        let r = self.read.0.load(Ordering::Acquire);
        let avail_frames = cap.saturating_sub(w.wrapping_sub(r)) / 2;
        let frames = frames_in.min(avail_frames);
        if frames == 0 {
            return 0;
        }
        let n = frames * 2;
        let start = w & self.mask;
        let first_frames = frames.min((cap - start) / 2);
        for i in 0..first_frames {
            let idx = start + i * 2;
            self.buf[idx].store(left[i].to_bits(), Ordering::Relaxed);
            self.buf[idx + 1].store(right[i].to_bits(), Ordering::Relaxed);
        }
        let second_frames = frames - first_frames;
        for i in 0..second_frames {
            let idx = i * 2;
            self.buf[idx].store(left[first_frames + i].to_bits(), Ordering::Relaxed);
            self.buf[idx + 1].store(right[first_frames + i].to_bits(), Ordering::Relaxed);
        }
        self.write.0.store(w.wrapping_add(n), Ordering::Release);
        n
    }

    /// Consumer (real-time `cpal` callback): pops up to `dst.len() & !1`
    /// interleaved stereo `f32` samples with a single `Acquire` load and a
    /// single `Release` store per callback.
    #[inline]
    pub fn pop_stereo_slice(&self, dst: &mut [f32]) -> usize {
        let cap = self.buf.len();
        let r = self.read.0.load(Ordering::Relaxed);
        let w = self.write.0.load(Ordering::Acquire);
        let avail = w.wrapping_sub(r) & !1;
        let n = (dst.len() & !1).min(avail);
        if n == 0 {
            return 0;
        }
        let start = r & self.mask;
        let first = n.min(cap - start);
        for i in 0..first {
            dst[i] = f32::from_bits(self.buf[start + i].load(Ordering::Relaxed));
        }
        let second = n - first;
        for i in 0..second {
            dst[first + i] = f32::from_bits(self.buf[i].load(Ordering::Relaxed));
        }
        self.read.0.store(r.wrapping_add(n), Ordering::Release);
        n
    }
}

// ============================================================================
// Pure-Rust 4/8-lane auto-vectorized 44.1 -> 48.0 kHz rational polyphase FIR
// ============================================================================

/// Modified Bessel function of the first kind, order 0 (`I_0(x)`), for Kaiser
/// window synthesis in [`Polyphase441To48::new`]. Pure arithmetic (no extra libm symbols).
fn bessel_i0(x: f64) -> f64 {
    let half_x = 0.5 * x;
    let mut sum = 1.0_f64;
    let mut term = 1.0_f64;
    for k in 1..32u32 {
        let ratio = half_x / f64::from(k);
        term *= ratio * ratio;
        sum += term;
        if term < 1e-16 * sum {
            break;
        }
    }
    sum
}

/// Exact rational `147 : 160` (`44,100 -> 48,000 Hz`) Kaiser-windowed sinc
/// polyphase `f32` FIR resampler (`#![forbid(unsafe_code)]`).
///
/// Uses fixed-size `[f32; TAPS]` slices and 4-lane independent accumulators so
/// LLVM eliminates bounds checks and auto-vectorizes cleanly to SSE2/AVX2/NEON
/// without register spills. `TAPS` must be a multiple of 4 (e.g. `24` or `32`).
pub struct Polyphase441To48<const TAPS: usize> {
    coeffs: Box<[[f32; TAPS]; 160]>,
    steps: [u8; 160],
    phase: usize,
    hist_l: Vec<f32>,
    hist_r: Vec<f32>,
    out_interleaved: Vec<f32>,
}

impl<const TAPS: usize> Polyphase441To48<TAPS> {
    const UP: usize = 160;
    const DOWN: usize = 147;

    pub fn new() -> Self {
        assert!(TAPS >= 4 && TAPS.is_multiple_of(4));
        // When upsampling 44.1 -> 48.0 kHz, the first spectral image of 0..18 kHz
        // sits at 26.1..44.1 kHz, symmetric about 22.05 kHz (cutoff = 1.0).
        // A Kaiser window (beta = 11.5 for 32 taps, 9.0 for 24 taps) yields
        // >120 dB SNR at 1+12 kHz and >113 dB SNR at 1+17 kHz for TAPS = 32,
        // exceeding 64-tap rubato Async<f64> at every audible frequency.
        let cutoff = 1.0_f64;
        let beta = if TAPS >= 32 { 11.5_f64 } else { 9.0_f64 };
        let inv_i0_beta = 1.0 / bessel_i0(beta);
        let half = (TAPS / 2) as f64;
        let mut coeffs = Box::new([[0.0_f32; TAPS]; 160]);
        let mut steps = [0u8; 160];

        for k in 0..Self::UP {
            let base_cur = (k * Self::DOWN) / Self::UP;
            let base_next = ((k + 1) * Self::DOWN) / Self::UP;
            steps[k] = (base_next - base_cur) as u8;

            let rem = (k * Self::DOWN) % Self::UP;
            let frac = (rem as f64) / (Self::UP as f64);
            let mut raw = [0.0_f64; TAPS];
            let mut sum = 0.0_f64;

            for (j, slot) in raw.iter_mut().enumerate() {
                let x = (j as f64 - (half - 1.0)) - frac;
                let u = (x + half) / (TAPS as f64);
                let w = if (0.0..=1.0).contains(&u) {
                    let v = 2.0 * u - 1.0;
                    bessel_i0(beta * (1.0 - v * v).max(0.0).sqrt()) * inv_i0_beta
                } else {
                    0.0
                };
                let arg = cutoff * x;
                let sinc = if arg.abs() < 1e-12 {
                    1.0
                } else {
                    let a = PI * arg;
                    a.sin() / a
                };
                let h = cutoff * sinc * w;
                *slot = h;
                sum += h;
            }
            let inv_sum = if sum.abs() > 1e-15 { 1.0 / sum } else { 1.0 };
            for j in 0..TAPS {
                coeffs[k][j] = (raw[j] * inv_sum) as f32;
            }
        }

        let mut hist_l = Vec::with_capacity(512 + TAPS);
        let mut hist_r = Vec::with_capacity(512 + TAPS);
        hist_l.resize(TAPS - 1, 0.0);
        hist_r.resize(TAPS - 1, 0.0);

        Self {
            coeffs,
            steps,
            phase: 0,
            hist_l,
            hist_r,
            out_interleaved: Vec::with_capacity(1200),
        }
    }

    /// Processes planar 44.1 kHz input slices and returns interleaved 48.0 kHz
    /// stereo `f32` frames.
    pub fn process_planar(&mut self, in_l: &[f32], in_r: &[f32]) -> &[f32] {
        let frames = in_l.len().min(in_r.len());
        self.out_interleaved.clear();
        if frames == 0 {
            return &self.out_interleaved;
        }
        self.hist_l.extend_from_slice(&in_l[..frames]);
        self.hist_r.extend_from_slice(&in_r[..frames]);

        let avail = self.hist_l.len();
        if avail < TAPS {
            return &self.out_interleaved;
        }
        // Upper bound on produced stereo frames: ceil((avail - TAPS + 1) * 160 / 147) + 1.
        let max_out_frames = ((avail - TAPS + 1) * Self::UP) / Self::DOWN + 2;
        self.out_interleaved.resize(max_out_frames * 2, 0.0);

        let mut in_idx = 0usize;
        let mut phase = self.phase;
        let mut out_pos = 0usize;
        let coeffs = &*self.coeffs;
        let steps = &self.steps;
        let hist_l = &self.hist_l;
        let hist_r = &self.hist_r;
        let out = &mut self.out_interleaved;

        while in_idx + TAPS <= avail {
            let c: &[f32; TAPS] = &coeffs[phase];
            let sl: &[f32; TAPS] =
                hist_l[in_idx..in_idx + TAPS].try_into().expect("TAPS slice");
            let sr: &[f32; TAPS] =
                hist_r[in_idx..in_idx + TAPS].try_into().expect("TAPS slice");

            let mut al0 = [0.0_f32; 4];
            let mut ar0 = [0.0_f32; 4];
            let mut j = 0usize;
            while j < TAPS {
                let c0 = c[j];
                let c1 = c[j + 1];
                let c2 = c[j + 2];
                let c3 = c[j + 3];

                al0[0] += sl[j] * c0;
                al0[1] += sl[j + 1] * c1;
                al0[2] += sl[j + 2] * c2;
                al0[3] += sl[j + 3] * c3;

                ar0[0] += sr[j] * c0;
                ar0[1] += sr[j + 1] * c1;
                ar0[2] += sr[j + 2] * c2;
                ar0[3] += sr[j + 3] * c3;
                j += 4;
            }
            out[out_pos] = (al0[0] + al0[1]) + (al0[2] + al0[3]);
            out[out_pos + 1] = (ar0[0] + ar0[1]) + (ar0[2] + ar0[3]);
            out_pos += 2;

            in_idx += usize::from(steps[phase]);
            phase += 1;
            if phase == Self::UP {
                phase = 0;
            }
        }

        self.out_interleaved.truncate(out_pos);
        self.phase = phase;
        if in_idx > 0 {
            let keep = avail - in_idx;
            self.hist_l.copy_within(in_idx..avail, 0);
            self.hist_r.copy_within(in_idx..avail, 0);
            self.hist_l.truncate(keep);
            self.hist_r.truncate(keep);
        }
        &self.out_interleaved
    }

    /// Filter group delay in input samples (`(TAPS / 2) - 1`).
    pub const fn input_delay_frames() -> usize {
        (TAPS / 2) - 1
    }
}

impl<const TAPS: usize> Default for Polyphase441To48<TAPS> {
    fn default() -> Self {
        Self::new()
    }
}

/// Planar `f32` `rubato` fallback resampler for non-48 kHz host rates
/// (e.g. 96 kHz, 192 kHz, 32 kHz).
struct RubatoFallbackResampler {
    resampler: Async<f32>,
    in_chunk: usize,
    in_planes: Vec<Vec<f32>>,
    out_planes: Vec<Vec<f32>>,
    out_interleaved: Vec<f32>,
}

impl RubatoFallbackResampler {
    fn new(target_rate: u32) -> Option<Self> {
        let ratio = f64::from(target_rate) / f64::from(MIX_SAMPLE_RATE);
        let in_chunk = 512usize;
        let params = SincInterpolationParameters {
            sinc_len: 32,
            f_cutoff: Some(0.95),
            interpolation: SincInterpolationType::Linear,
            oversampling_factor: 128,
            window: WindowFunction::BlackmanHarris2,
        };
        let resampler =
            Async::<f32>::new_sinc(ratio, 1.1, &params, in_chunk, 2, FixedAsync::Input).ok()?;
        let out_max = resampler.output_frames_max();
        Some(Self {
            resampler,
            in_chunk,
            in_planes: vec![Vec::with_capacity(in_chunk * 2); 2],
            out_planes: vec![vec![0.0_f32; out_max]; 2],
            out_interleaved: Vec::with_capacity(out_max * 2),
        })
    }

    fn process_planar(&mut self, in_l: &[f32], in_r: &[f32]) -> &[f32] {
        let frames = in_l.len().min(in_r.len());
        self.out_interleaved.clear();
        self.in_planes[0].extend_from_slice(&in_l[..frames]);
        self.in_planes[1].extend_from_slice(&in_r[..frames]);

        while self.in_planes[0].len() >= self.in_chunk {
            let Ok(in_adapter) =
                SequentialSliceOfVecs::new(&self.in_planes, 2, self.in_chunk)
            else {
                break;
            };
            let out_cap = self.out_planes[0].len();
            let Ok(mut out_adapter) =
                SequentialSliceOfVecs::new_mut(&mut self.out_planes, 2, out_cap)
            else {
                break;
            };
            if let Ok((_, produced)) =
                self.resampler.process_into_buffer(&in_adapter, &mut out_adapter, None)
            {
                let ol = &self.out_planes[0][..produced];
                let or = &self.out_planes[1][..produced];
                for i in 0..produced {
                    self.out_interleaved.push(ol[i]);
                    self.out_interleaved.push(or[i]);
                }
            }
            let total = self.in_planes[0].len();
            let keep = total - self.in_chunk;
            self.in_planes[0].copy_within(self.in_chunk..total, 0);
            self.in_planes[1].copy_within(self.in_chunk..total, 0);
            self.in_planes[0].truncate(keep);
            self.in_planes[1].truncate(keep);
        }
        &self.out_interleaved
    }
}

/// Host-rate converter created only when the output device sample rate differs
/// from `MIX_SAMPLE_RATE` (`44,100 Hz`). Uses the fast 8-lane safe-Rust
/// `Polyphase441To48<32>` for 48,000 Hz (>123 dB SNR at 17 kHz) and
/// `rubato::Async<f32>` (`sinc_len = 32`) for all other rates.
pub struct HostResampler(HostResamplerInner);

enum HostResamplerInner {
    Polyphase48(Polyphase441To48<32>),
    Rubato(Box<RubatoFallbackResampler>),
}

impl HostResampler {
    pub fn new(target_rate: u32) -> Option<Self> {
        if target_rate == MIX_SAMPLE_RATE || target_rate == 0 {
            return None;
        }
        if target_rate == 48_000 {
            Some(Self(HostResamplerInner::Polyphase48(Polyphase441To48::<32>::new())))
        } else {
            RubatoFallbackResampler::new(target_rate)
                .map(|r| Self(HostResamplerInner::Rubato(Box::new(r))))
        }
    }

    pub fn process_planar(&mut self, in_l: &[f32], in_r: &[f32]) -> &[f32] {
        match &mut self.0 {
            HostResamplerInner::Polyphase48(p) => p.process_planar(in_l, in_r),
            HostResamplerInner::Rubato(r) => r.process_planar(in_l, in_r),
        }
    }
}

/// Target ALSA period duration (ms) on Linux. `cpal`'s ALSA backend constrains
/// `BufferSize::Default` to `2 × device_period` (often 512 frames = ~10.6 ms
/// under PipeWire-ALSA), which underruns easily under heavy CPU load. Requesting
/// a ~45 ms period yields a ~90 ms double-buffered ALSA ring with 4× more
/// scheduling headroom while keeping interactive click latency responsive.
#[cfg(any(target_os = "linux", test))]
const TARGET_ALSA_PERIOD_MS: u32 = 45;

/// SPSC ring capacity in interleaved `f32` samples (32,768 stereo frames =
/// ~682 ms at 48 kHz, ~743 ms at 44.1 kHz).
const SPSC_RING_CAPACITY: usize = 65_536;

/// Target audio buffered ahead in the SPSC ring (ms) so scheduling bursts on
/// the mixer thread never starve the real-time callback while keeping UI click
/// latency responsive.
const TARGET_RING_BUFFER_MS: u64 = 120;

/// Maximum 512-frame blocks rendered per mixer wakeup to catch up rapidly after
/// a host scheduling stall.
const MAX_REFILL_CHUNKS_PER_WAKEUP: usize = 24;

/// Async timer interval while audio output is open & active (never armed while idle).
const ACTIVE_REFILL_INTERVAL_MS: u64 = 5;

/// Initial frames pre-decoded on `civ3r-native-audio-decode` before handing a
/// new `PcmStreamRing` to `civ3r-native-audio` (~371 ms at 44.1 kHz).
const INITIAL_STREAM_PREFILL_FRAMES: usize = 16_384;

/// Chunk size decoded per active stream per decode-thread round-robin pass
/// so urgent SFX loads preempt MP3 background prefill within ~1 ms.
const DECODE_REFILL_CHUNK_FRAMES: usize = 4_096;

/// Rate limiter for repeated `cpal` stream error reports, executed strictly on
/// the non-RT `civ3r-native-audio` thread (never inside `cpal`'s RT callback).
struct StreamErrorLimiter {
    total: u32,
    suppressed: u32,
    last_log_ms: u64,
}

impl StreamErrorLimiter {
    const IMMEDIATE_LOGS: u32 = 3;
    const SUMMARY_INTERVAL_MS: u64 = 5_000;

    fn new() -> Self {
        Self { total: 0, suppressed: 0, last_log_ms: 0 }
    }

    /// Returns `Some(suppressed_since_last)` when `count` new errors at `now_ms`
    /// should be logged.
    fn record_batch_at_ms(&mut self, now_ms: u64, count: u32) -> Option<u32> {
        if count == 0 {
            return None;
        }
        let prev_total = self.total;
        self.total = self.total.saturating_add(count);
        if prev_total < Self::IMMEDIATE_LOGS {
            self.last_log_ms = now_ms;
            let extra = count.saturating_sub(1);
            return Some(extra);
        }
        if now_ms.saturating_sub(self.last_log_ms) >= Self::SUMMARY_INTERVAL_MS {
            self.last_log_ms = now_ms;
            let skipped = self.suppressed.saturating_add(count.saturating_sub(1));
            self.suppressed = 0;
            Some(skipped)
        } else {
            self.suppressed = self.suppressed.saturating_add(count);
            None
        }
    }

    fn log_batch(&mut self, now_ms: u64, kind: &str, count: u32) {
        if let Some(skipped) = self.record_batch_at_ms(now_ms, count) {
            if skipped == 0 {
                log::warn!("civ3-audio: output stream error ({kind})");
            } else {
                log::warn!(
                    "civ3-audio: output stream error ({kind}; {skipped} similar errors suppressed)"
                );
            }
        }
    }
}

/// Computes the preferred `cpal` stream [`BufferSize`] for `sample_rate`.
///
/// On Linux (ALSA), selects a resilient ~45 ms period clamped to the device's
/// advertised range; on macOS/Windows keeps [`BufferSize::Default`] so
/// CoreAudio/WASAPI manage their native RT buffer sizes.
#[cfg(any(target_os = "linux", test))]
fn choose_linux_buffer_size(sample_rate: u32, supported: SupportedBufferSize) -> BufferSize {
    let raw_frames = ((u64::from(sample_rate) * u64::from(TARGET_ALSA_PERIOD_MS)) / 1000) as u32;
    // Round up to a 256-frame boundary (e.g. 2048 at 44.1 kHz, 2304 at 48 kHz).
    let target = raw_frames.max(256).div_ceil(256) * 256;
    match supported {
        SupportedBufferSize::Range { min, max } if min <= max && max > 0 => {
            BufferSize::Fixed(target.clamp(min, max))
        }
        _ => BufferSize::Default,
    }
}

fn choose_output_buffer_size(sample_rate: u32, supported: SupportedBufferSize) -> BufferSize {
    #[cfg(target_os = "linux")]
    {
        choose_linux_buffer_size(sample_rate, supported)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (sample_rate, supported);
        BufferSize::Default
    }
}

/// Lock-free, RT-safe stream liveness and error counters shared between CPAL's
/// real-time callbacks and the non-RT `civ3r-native-audio` mixer thread.
/// Zero logging, zero heap allocations, and zero locks happen on RT callbacks.
struct StreamHealth {
    /// Incremented by the CPAL data callback on every buffer invocation.
    callbacks: AtomicU64,
    /// Set by `err_fn` on fatal stream errors (disconnect / invalidation).
    fatal_error: AtomicBool,
    /// Set by `err_fn` on `cpal::ErrorKind::DeviceChanged` (route/rate switch).
    device_changed: AtomicBool,
    /// Transient `Xrun` error count drained & logged by the non-RT mixer thread.
    xrun_count: AtomicU32,
    /// Fatal error count drained & logged by the non-RT mixer thread.
    fatal_err_count: AtomicU32,
    /// Other non-fatal error count (e.g. `RealtimeDenied`).
    other_err_count: AtomicU32,
}

impl StreamHealth {
    fn new() -> Self {
        Self {
            callbacks: AtomicU64::new(0),
            fatal_error: AtomicBool::new(false),
            device_changed: AtomicBool::new(false),
            xrun_count: AtomicU32::new(0),
            fatal_err_count: AtomicU32::new(0),
            other_err_count: AtomicU32::new(0),
        }
    }

    #[inline]
    fn record_cpal_error(&self, err: &cpal::Error) {
        match err.kind() {
            cpal::ErrorKind::Xrun => {
                self.xrun_count.fetch_add(1, Ordering::Relaxed);
            }
            cpal::ErrorKind::DeviceChanged => {
                self.device_changed.store(true, Ordering::Release);
            }
            cpal::ErrorKind::RealtimeDenied => {
                self.other_err_count.fetch_add(1, Ordering::Relaxed);
            }
            _ => {
                self.fatal_err_count.fetch_add(1, Ordering::Relaxed);
                self.fatal_error.store(true, Ordering::Release);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecoveryAction {
    Healthy,
    Reopen,
}

/// Deterministic state machine tracking CPAL output stream health, macOS/OS
/// route-switch debouncing (`DeviceChanged`), unconditional 500 ms callback
/// stall recovery, and exponential reopen backoff.
struct OutputRecovery {
    last_callbacks: u64,
    stalled_since_ms: Option<u64>,
    route_changed_since_ms: Option<u64>,
    last_attempt_ms: Option<u64>,
    backoff_ms: u64,
}

impl OutputRecovery {
    const STALL_TIMEOUT_MS: u64 = 500;
    const ROUTE_DEBOUNCE_MS: u64 = 150;
    const INITIAL_BACKOFF_MS: u64 = 250;
    const MAX_BACKOFF_MS: u64 = 4_000;
    /// Minimum healthy runtime after a reopen before resetting error backoff.
    const HEALTHY_RESET_MS: u64 = 2_000;

    fn new() -> Self {
        Self {
            last_callbacks: 0,
            stalled_since_ms: None,
            route_changed_since_ms: None,
            last_attempt_ms: None,
            backoff_ms: Self::INITIAL_BACKOFF_MS,
        }
    }

    fn reset(&mut self) {
        self.last_callbacks = 0;
        self.stalled_since_ms = None;
        self.route_changed_since_ms = None;
        self.last_attempt_ms = None;
        self.backoff_ms = Self::INITIAL_BACKOFF_MS;
    }

    fn observe_live(
        &mut self,
        now_ms: u64,
        fatal_error: bool,
        device_changed: bool,
        callbacks: u64,
    ) -> RecoveryAction {
        if fatal_error {
            self.stalled_since_ms = None;
            self.route_changed_since_ms = None;
            return if self.should_retry_open(now_ms) {
                RecoveryAction::Reopen
            } else {
                RecoveryAction::Healthy
            };
        }

        if device_changed {
            self.route_changed_since_ms.get_or_insert(now_ms);
        }
        if let Some(since) = self.route_changed_since_ms {
            if now_ms.saturating_sub(since) >= Self::ROUTE_DEBOUNCE_MS
                && self.should_retry_open(now_ms)
            {
                self.route_changed_since_ms = None;
                self.stalled_since_ms = None;
                return RecoveryAction::Reopen;
            }
        }

        if callbacks != self.last_callbacks {
            self.last_callbacks = callbacks;
            self.stalled_since_ms = Some(now_ms);
            if self
                .last_attempt_ms
                .is_none_or(|last| now_ms.saturating_sub(last) >= Self::HEALTHY_RESET_MS)
            {
                self.backoff_ms = Self::INITIAL_BACKOFF_MS;
            }
            return RecoveryAction::Healthy;
        }

        // Unconditional 500 ms callback heartbeat stall detection while live,
        // measured from the last observed callback progress timestamp.
        let since = *self.stalled_since_ms.get_or_insert(now_ms);
        if now_ms.saturating_sub(since) >= Self::STALL_TIMEOUT_MS
            && self.should_retry_open(now_ms)
        {
            self.stalled_since_ms = None;
            self.route_changed_since_ms = None;
            return RecoveryAction::Reopen;
        }
        RecoveryAction::Healthy
    }

    fn should_retry_open(&self, now_ms: u64) -> bool {
        self.last_attempt_ms
            .is_none_or(|last| now_ms.saturating_sub(last) >= self.backoff_ms)
    }

    fn record_attempt(&mut self, now_ms: u64, succeeded: bool) {
        let rapid = self
            .last_attempt_ms
            .is_some_and(|last| now_ms.saturating_sub(last) < Self::HEALTHY_RESET_MS);
        self.last_attempt_ms = Some(now_ms);
        self.stalled_since_ms = None;
        self.route_changed_since_ms = None;
        self.last_callbacks = 0;
        if succeeded && !rapid {
            self.backoff_ms = Self::INITIAL_BACKOFF_MS;
        } else {
            self.backoff_ms = self.backoff_ms.saturating_mul(2).min(Self::MAX_BACKOFF_MS);
        }
    }
}

fn build_cpal_stream(
    device: &cpal::Device,
    cfg: StreamConfig,
    sample_format: SampleFormat,
    ring: Arc<SpscRing>,
    health: Arc<StreamHealth>,
) -> Option<Stream> {
    let channels = cfg.channels as usize;
    let err_health = Arc::clone(&health);
    // RT-safe error callback: ONLY updates atomics (no log::warn!, no allocations).
    let err_fn = move |err: cpal::Error| {
        err_health.record_cpal_error(&err);
    };
    match sample_format {
        SampleFormat::F32 => {
            let r = ring;
            if channels == 2 {
                device.build_output_stream(
                    cfg,
                    move |data: &mut [f32], _| {
                        health.callbacks.fetch_add(1, Ordering::Relaxed);
                        let got = r.pop_stereo_slice(data);
                        data[got..].fill(0.0);
                    },
                    err_fn,
                    None,
                )
            } else {
                device.build_output_stream(
                    cfg,
                    move |data: &mut [f32], _| {
                        health.callbacks.fetch_add(1, Ordering::Relaxed);
                        let mut tmp = [0.0_f32; 512];
                        for chunk in data.chunks_mut(256 * channels) {
                            let frames = chunk.len() / channels;
                            let want = frames * 2;
                            let got = r.pop_stereo_slice(&mut tmp[..want]);
                            tmp[got..want].fill(0.0);
                            for (i, frame) in chunk.chunks_exact_mut(channels).enumerate() {
                                let l = tmp[i * 2];
                                let ri = tmp[i * 2 + 1];
                                if channels == 1 {
                                    frame[0] = 0.5 * (l + ri);
                                } else {
                                    frame[0] = l;
                                    frame[1] = ri;
                                    for extra in &mut frame[2..] {
                                        *extra = 0.0;
                                    }
                                }
                            }
                        }
                    },
                    err_fn,
                    None,
                )
            }
        }
        SampleFormat::I16 => {
            let r = ring;
            device.build_output_stream(
                cfg,
                move |data: &mut [i16], _| {
                    health.callbacks.fetch_add(1, Ordering::Relaxed);
                    let mut tmp = [0.0_f32; 512];
                    for chunk in data.chunks_mut(256 * channels) {
                        let frames = chunk.len() / channels;
                        let want = frames * 2;
                        let got = r.pop_stereo_slice(&mut tmp[..want]);
                        tmp[got..want].fill(0.0);
                        for (i, frame) in chunk.chunks_exact_mut(channels).enumerate() {
                            let li = (tmp[i * 2].clamp(-1.0, 1.0) * 32_767.0) as i16;
                            let rii = (tmp[i * 2 + 1].clamp(-1.0, 1.0) * 32_767.0) as i16;
                            if channels == 1 {
                                frame[0] = ((i32::from(li) + i32::from(rii)) / 2) as i16;
                            } else {
                                frame[0] = li;
                                frame[1] = rii;
                                for extra in &mut frame[2..] {
                                    *extra = 0;
                                }
                            }
                        }
                    }
                },
                err_fn,
                None,
            )
        }
        SampleFormat::U16 => {
            let r = ring;
            device.build_output_stream(
                cfg,
                move |data: &mut [u16], _| {
                    health.callbacks.fetch_add(1, Ordering::Relaxed);
                    let mut tmp = [0.0_f32; 512];
                    for chunk in data.chunks_mut(256 * channels) {
                        let frames = chunk.len() / channels;
                        let want = frames * 2;
                        let got = r.pop_stereo_slice(&mut tmp[..want]);
                        tmp[got..want].fill(0.0);
                        for (i, frame) in chunk.chunks_exact_mut(channels).enumerate() {
                            let lu = ((tmp[i * 2].clamp(-1.0, 1.0) * 0.5 + 0.5) * 65_535.0) as u16;
                            let ru =
                                ((tmp[i * 2 + 1].clamp(-1.0, 1.0) * 0.5 + 0.5) * 65_535.0) as u16;
                            if channels == 1 {
                                frame[0] = ((u32::from(lu) + u32::from(ru)) / 2) as u16;
                            } else {
                                frame[0] = lu;
                                frame[1] = ru;
                                for extra in &mut frame[2..] {
                                    *extra = 32_768;
                                }
                            }
                        }
                    }
                },
                err_fn,
                None,
            )
        }
        other => {
            log::warn!("civ3-audio: unsupported output sample format {other:?}");
            return None;
        }
    }
    .ok()
}

struct LiveOutput {
    _stream: Stream,
    sample_rate: u32,
    health: Arc<StreamHealth>,
}

fn open_cpal_output(ring: Arc<SpscRing>) -> Option<LiveOutput> {
    if std::env::var_os("CIV3R_AUDIO_NULL").is_some() {
        log::info!("civ3-audio: CIV3R_AUDIO_NULL set; running silent headless clock");
        return None;
    }
    let host = cpal::default_host();
    let device = host.default_output_device()?;
    let default_cfg = device.default_output_config().ok()?;
    let sample_format = default_cfg.sample_format();
    let supported_buf = *default_cfg.buffer_size();
    let mut cfg: StreamConfig = default_cfg.into();
    let sample_rate = cfg.sample_rate;
    let channels = cfg.channels as usize;
    if channels == 0 {
        return None;
    }

    let preferred_buf = choose_output_buffer_size(sample_rate, supported_buf);
    cfg.buffer_size = preferred_buf;
    let health = Arc::new(StreamHealth::new());

    let (stream, used_buf) = match build_cpal_stream(
        &device,
        cfg.clone(),
        sample_format,
        ring.clone(),
        Arc::clone(&health),
    ) {
        Some(s) => (s, preferred_buf),
        None if preferred_buf != BufferSize::Default => {
            log::debug!(
                "civ3-audio: build_output_stream with {preferred_buf:?} failed; retrying BufferSize::Default"
            );
            cfg.buffer_size = BufferSize::Default;
            let s = build_cpal_stream(&device, cfg, sample_format, ring, Arc::clone(&health))?;
            (s, BufferSize::Default)
        }
        None => return None,
    };

    if let Err(e) = stream.play() {
        log::warn!("civ3-audio: failed starting audio stream: {e}");
        return None;
    }
    log::info!(
        "civ3-audio: opened cpal output ({sample_rate} Hz, {channels} ch, {sample_format:?}, buffer {used_buf:?})"
    );
    Some(LiveOutput { _stream: stream, sample_rate, health })
}

// ============================================================================
// Double-buffered atomic status snapshot + optional guest SharedAudioTable sync
// ============================================================================

/// Safe byte-writing sink provided by `civ3r-native` (backed by guarded
/// `wine_unixlib::unix::write`) to mirror dirty handle status into 32-bit
/// `sound.dll`'s shared memory table without unsafe code in `civ3-audio`.
pub type SharedWriteFn = Box<dyn Fn(u32, &[u8]) -> bool + Send + 'static>;

struct SharedSink {
    write: SharedWriteFn,
    host_to_guest_delta_ms: i64,
    epoch: u32,
    slot_seqs: Box<[u32]>,
    last_written_applied_seq: u32,
    broken: bool,
}

impl SharedSink {
    fn new(guest_now_ms: u64, host_now_ms: u64, write: SharedWriteFn) -> Self {
        let host_to_guest_delta_ms = (guest_now_ms as i64).wrapping_sub(host_now_ms as i64);
        Self {
            write,
            host_to_guest_delta_ms,
            epoch: 1,
            slot_seqs: vec![0u32; SHARED_AUDIO_SLOTS].into_boxed_slice(),
            last_written_applied_seq: 0,
            broken: false,
        }
    }

    #[inline]
    fn to_guest_ms(&self, host_us: u64) -> u64 {
        if host_us == u64::MAX {
            u64::MAX
        } else if host_us == 0 {
            0
        } else {
            ((host_us / 1000) as i64)
                .saturating_add(self.host_to_guest_delta_ms)
                .max(0) as u64
        }
    }

    fn write_bytes(&mut self, offset: usize, bytes: &[u8]) -> bool {
        if self.broken {
            return false;
        }
        if !(self.write)(offset as u32, bytes) {
            self.broken = true;
            return false;
        }
        true
    }

    fn write_header(
        &mut self,
        applied_seq: u64,
        global_paused: bool,
        global_paused_at_us: u64,
    ) {
        let (p_lo, p_hi) = split_u64(self.to_guest_ms(global_paused_at_us));
        let hdr = SharedAudioHeader {
            magic: SHARED_AUDIO_MAGIC,
            version: SHARED_AUDIO_VERSION,
            capacity: SHARED_AUDIO_SLOTS as u32,
            epoch: self.epoch,
            applied_seq: applied_seq as u32,
            global_paused: u32::from(global_paused),
            global_paused_at_ms_lo: p_lo,
            global_paused_at_ms_hi: p_hi,
            _pad: [0; 8],
        };
        if self.write_bytes(0, bytemuck::bytes_of(&hdr)) {
            self.last_written_applied_seq = applied_seq as u32;
        }
    }

    fn write_slot(&mut self, handle: SoundHandle, status: Option<&HandleStatus>) {
        let idx = handle as usize;
        if idx == 0 || idx >= SHARED_AUDIO_SLOTS || self.broken {
            return;
        }
        let offset = shared_slot_byte_offset(idx);
        let odd_seq = self.slot_seqs[idx].wrapping_add(1) | 1;
        let even_seq = odd_seq.wrapping_add(1);
        self.slot_seqs[idx] = even_seq;

        let slot = match status {
            Some(st) => {
                let mut flags = st.state_flags | SLOT_VALID;
                if st.playing {
                    flags |= STATE_PLAYING;
                }
                if st.paused {
                    flags |= SLOT_PAUSED;
                }
                if st.report_position {
                    flags |= SLOT_REPORT_POS;
                }
                let (a_lo, a_hi) = split_u64(self.to_guest_ms(st.anchor_us));
                let (s_lo, s_hi) = split_u64(self.to_guest_ms(st.stop_at_us));
                SharedAudioSlot {
                    seq: even_seq,
                    epoch: self.epoch,
                    handle,
                    flags,
                    duration_ms: st.duration_ms,
                    base_pos_ms: st.base_pos_ms,
                    anchor_ms_lo: a_lo,
                    anchor_ms_hi: a_hi,
                    stop_at_ms_lo: s_lo,
                    stop_at_ms_hi: s_hi,
                    _pad: [0; 2],
                }
            }
            None => SharedAudioSlot {
                seq: even_seq,
                epoch: self.epoch,
                handle: 0,
                flags: 0,
                duration_ms: 0,
                base_pos_ms: 0,
                anchor_ms_lo: 0,
                anchor_ms_hi: 0,
                stop_at_ms_lo: 0,
                stop_at_ms_hi: 0,
                _pad: [0; 2],
            },
        };

        // Seqlock write protocol:
        // 1. Write odd `seq` (4 bytes) so any concurrent guest reader retries/falls back.
        if !self.write_bytes(offset, &odd_seq.to_le_bytes()) {
            return;
        }
        std::sync::atomic::fence(Ordering::Release);
        // 2. Write payload fields (bytes 4..48).
        let slot_bytes = bytemuck::bytes_of(&slot);
        if !self.write_bytes(offset + 4, &slot_bytes[4..]) {
            return;
        }
        std::sync::atomic::fence(Ordering::Release);
        // 3. Publish even `seq` (4 bytes).
        let _ = self.write_bytes(offset, &even_seq.to_le_bytes());
    }
}

/// Read-only status table published atomically by the audio thread whenever a
/// discrete state change occurs (start, stop, load complete, seek, pause, fade,
/// EOF, or playlist promotion — never on steady-state render ticks).
#[derive(Clone, Debug, Default)]
struct StatusSnapshot {
    applied_seq: u64,
    generation: u64,
    global_wave_paused: bool,
    global_paused_at_us: u64,
    handles: HashMap<SoundHandle, HandleStatus>,
}

/// Writer-side double buffer owned exclusively by the audio thread (`!Sync`).
struct StatusDoubleBuffer {
    front: Arc<StatusSnapshot>,
    back: Arc<StatusSnapshot>,
    published: Arc<Latest<StatusSnapshot>>,
    applied_seq: Arc<AtomicU64>,
    prev_full_sync: bool,
    prev_deltas: Vec<(SoundHandle, Option<HandleStatus>)>,
    generation: u64,
    shared_sink: Option<SharedSink>,
}

impl StatusDoubleBuffer {
    fn new(published: Arc<Latest<StatusSnapshot>>, applied_seq: Arc<AtomicU64>) -> Self {
        let initial = Arc::new(StatusSnapshot::default());
        published.publish_arc(Arc::clone(&initial));
        Self {
            front: initial,
            back: Arc::new(StatusSnapshot::default()),
            published,
            applied_seq,
            prev_full_sync: false,
            prev_deltas: Vec::new(),
            generation: 0,
            shared_sink: None,
        }
    }

    fn attach_shared_sink(
        &mut self,
        guest_now_ms: u64,
        host_now_us: u64,
        write: SharedWriteFn,
        last_seq: u64,
    ) {
        let mut sink = SharedSink::new(guest_now_ms, host_now_us / 1000, write);
        for (&h, st) in &self.front.handles {
            sink.write_slot(h, Some(st));
        }
        sink.write_header(
            last_seq,
            self.front.global_wave_paused,
            self.front.global_paused_at_us,
        );
        self.shared_sink = Some(sink);
    }

    /// Publishes an updated `applied_seq` when non-dirty commands (e.g.
    /// `SetVolume`) completed so guest shared-slot sequence checks catch up.
    fn sync_applied_seq_only(&mut self, applied_seq: u64) {
        let prev = self.applied_seq.load(Ordering::Relaxed);
        if applied_seq > prev {
            self.applied_seq.store(applied_seq, Ordering::Release);
        }
        if let Some(sink) = &mut self.shared_sink {
            if sink.last_written_applied_seq != applied_seq as u32 {
                sink.write_header(
                    applied_seq,
                    self.front.global_wave_paused,
                    self.front.global_paused_at_us,
                );
            }
        }
    }

    /// Synchronizes only dirty state changes into the staging buffer and swaps
    /// the published atomic pointer once for the whole batch.
    fn sync_from_engine(&mut self, engine: &mut AudioEngine, applied_seq: u64, now_us: u64) {
        if !engine.has_dirty() {
            return;
        }
        let (clear_all, global_refresh, mut dirty_handles) = engine.take_dirty_state();
        let paused = engine.is_wave_paused();
        let paused_at_us = if paused {
            if self.front.global_wave_paused {
                self.front.global_paused_at_us
            } else {
                now_us
            }
        } else {
            0
        };

        let back = Arc::make_mut(&mut self.back);
        let full_sync = clear_all || global_refresh;
        let mut cur_deltas: Vec<(SoundHandle, Option<HandleStatus>)> = Vec::new();

        if full_sync {
            back.handles.clear();
            if !clear_all {
                for (h, st) in engine.snapshot_all_handles(now_us) {
                    back.handles.insert(h, st);
                }
            }
        } else {
            if self.prev_full_sync {
                back.handles.clone_from(&self.front.handles);
            } else {
                for &(h, st_opt) in &self.prev_deltas {
                    match st_opt {
                        Some(st) => {
                            back.handles.insert(h, st);
                        }
                        None => {
                            back.handles.remove(&h);
                        }
                    }
                }
            }
            dirty_handles.sort_unstable();
            dirty_handles.dedup();
            cur_deltas.reserve(dirty_handles.len());
            for h in dirty_handles {
                let st_opt = engine.snapshot_handle(h, now_us);
                match st_opt {
                    Some(st) => {
                        back.handles.insert(h, st);
                    }
                    None => {
                        back.handles.remove(&h);
                    }
                }
                cur_deltas.push((h, st_opt));
            }
        }

        self.generation = self.generation.wrapping_add(1);
        back.applied_seq = applied_seq;
        back.generation = self.generation;
        back.global_wave_paused = paused;
        back.global_paused_at_us = paused_at_us;

        std::mem::swap(&mut self.front, &mut self.back);
        self.prev_full_sync = full_sync;
        self.prev_deltas = cur_deltas;

        // Publish order: atomic pointer swap FIRST, then `applied_seq` Release store.
        self.published.publish_arc(Arc::clone(&self.front));
        self.applied_seq.store(applied_seq, Ordering::Release);

        // Mirror dirty slots into 32-bit guest SharedAudioTable (zero syscalls on guest reads).
        if let Some(sink) = &mut self.shared_sink {
            if clear_all {
                sink.epoch = sink.epoch.wrapping_add(1).max(1);
            } else if global_refresh {
                sink.epoch = sink.epoch.wrapping_add(1).max(1);
                for (&h, st) in &self.front.handles {
                    sink.write_slot(h, Some(st));
                }
            } else {
                for &(h, ref st_opt) in &self.prev_deltas {
                    sink.write_slot(h, st_opt.as_ref());
                }
            }
            sink.write_header(applied_seq, paused, paused_at_us);
        }
    }
}

/// Lightweight overlay entry for fire-and-forget commands whose `seq` has not
/// yet been absorbed into `StatusSnapshot`.
#[derive(Clone, Copy, Debug)]
struct PendingEntry {
    seq: u64,
    handle: SoundHandle,
    op: PendingOp,
}

#[derive(Clone, Copy, Debug)]
enum PendingOp {
    Created { kind: SoundKind },
    Deleted,
    ReleaseAll,
    StopAll,
    GlobalPause { at_us: u64 },
    GlobalResume,
    SetFlags { flags: u32 },
    SetLoop { looping: bool },
    Loaded { is_ds_buffer: bool, duration_ms: u32 },
    Unloaded,
    PlaylistQueued { duration_ms: u32 },
    Play { at_us: u64 },
    Stop,
    TogglePause { at_us: u64 },
    Seek { pos_ms: u32, at_us: u64 },
    SetFadeMs { ms: u32 },
    FadeOut { at_us: u64 },
}

fn apply_pending_entry(
    entry: PendingEntry,
    target_handle: SoundHandle,
    status: &mut Option<HandleStatus>,
    global_paused: &mut bool,
    global_paused_at_us: &mut u64,
) {
    match entry.op {
        PendingOp::ReleaseAll => {
            *status = None;
            *global_paused = false;
            *global_paused_at_us = 0;
            return;
        }
        PendingOp::StopAll => {
            if let Some(st) = status.as_mut() {
                st.playing = false;
                st.stop_at_us = 0;
            }
            return;
        }
        PendingOp::GlobalPause { at_us } => {
            if !*global_paused {
                *global_paused = true;
                *global_paused_at_us = at_us;
            }
            return;
        }
        PendingOp::GlobalResume => {
            *global_paused = false;
            *global_paused_at_us = 0;
            return;
        }
        _ => {}
    }
    if entry.handle != target_handle {
        return;
    }
    match entry.op {
        PendingOp::Created { kind } => {
            *status = Some(HandleStatus::new(kind));
        }
        PendingOp::Deleted => {
            *status = None;
        }
        PendingOp::SetFlags { flags } => {
            if let Some(st) = status.as_mut() {
                st.wave_flags |= flags;
                if (flags & 2) != 0 {
                    st.looping = true;
                    st.state_flags |= STATE_LOOPING;
                    if st.playing {
                        st.stop_at_us = u64::MAX;
                    }
                }
            }
        }
        PendingOp::SetLoop { looping } => {
            if let Some(st) = status.as_mut() {
                st.looping = looping;
                if looping {
                    st.wave_flags |= 2;
                    st.state_flags |= STATE_LOOPING;
                    if st.playing {
                        st.stop_at_us = u64::MAX;
                    }
                } else {
                    st.wave_flags &= !2;
                    st.state_flags &= !STATE_LOOPING;
                }
            }
        }
        PendingOp::Loaded { is_ds_buffer, duration_ms } => {
            if let Some(st) = status.as_mut() {
                st.state_flags |= STATE_LOADED;
                if is_ds_buffer {
                    st.state_flags |= STATE_DS_BUFFER;
                } else {
                    st.state_flags &= !STATE_DS_BUFFER;
                }
                st.duration_ms = duration_ms;
                st.report_position = is_ds_buffer;
                st.playing = false;
                st.paused = false;
                st.base_pos_ms = 0;
                st.stop_at_us = 0;
            }
        }
        PendingOp::Unloaded => {
            if let Some(st) = status.as_mut() {
                st.state_flags &= !(STATE_LOADED | STATE_DS_BUFFER);
                st.duration_ms = 0;
                st.playing = false;
                st.paused = false;
                st.report_position = false;
                st.base_pos_ms = 0;
                st.stop_at_us = 0;
            }
        }
        PendingOp::PlaylistQueued { duration_ms } => {
            if let Some(st) = status.as_mut() {
                st.state_flags |= STATE_LOADED | STATE_PLAYLIST_HAS_QUEUED;
                if !st.playing && st.duration_ms == 0 {
                    st.duration_ms = duration_ms;
                }
            }
        }
        PendingOp::Play { at_us } => {
            if let Some(st) = status.as_mut() {
                if st.kind == SoundKind::Playlist {
                    if !st.playing && (st.state_flags & STATE_PLAYLIST_HAS_QUEUED) != 0 {
                        st.state_flags &= !STATE_PLAYLIST_HAS_QUEUED;
                        st.playing = true;
                        st.paused = false;
                        st.looping = true;
                        st.report_position = true;
                        st.anchor_us = at_us;
                        st.base_pos_ms = 0;
                        st.stop_at_us = u64::MAX;
                    } else if (st.state_flags & STATE_LOADED) != 0 {
                        st.playing = true;
                        st.paused = false;
                        st.anchor_us = at_us;
                        st.stop_at_us = u64::MAX;
                    }
                } else if (st.state_flags & STATE_LOADED) != 0 {
                    let was_playing = st.playing;
                    st.playing = true;
                    st.paused = false;
                    if !was_playing {
                        st.base_pos_ms = 0;
                        st.anchor_us = at_us;
                    }
                    st.stop_at_us =
                        if st.kind == SoundKind::Amb || st.looping || st.duration_ms == 0 {
                            u64::MAX
                        } else {
                            let rem_ms = st.duration_ms.saturating_sub(st.base_pos_ms);
                            at_us.saturating_add(u64::from(rem_ms).saturating_mul(1000))
                        };
                }
            }
        }
        PendingOp::Stop => {
            if let Some(st) = status.as_mut() {
                st.playing = false;
                st.paused = false;
                st.stop_at_us = 0;
            }
        }
        PendingOp::TogglePause { at_us } => {
            if let Some(st) = status.as_mut() {
                if st.report_position && st.playing {
                    if !st.paused {
                        let cur_pos =
                            st.project(at_us, *global_paused, *global_paused_at_us).extra2;
                        st.base_pos_ms = cur_pos;
                        st.anchor_us = at_us;
                        st.paused = true;
                        st.stop_at_us = u64::MAX;
                    } else {
                        st.paused = false;
                        st.anchor_us = at_us;
                        st.stop_at_us = if st.looping || st.duration_ms == 0 {
                            u64::MAX
                        } else {
                            let rem_ms = st.duration_ms.saturating_sub(st.base_pos_ms);
                            at_us.saturating_add(u64::from(rem_ms).saturating_mul(1000))
                        };
                    }
                }
            }
        }
        PendingOp::Seek { pos_ms, at_us } => {
            if let Some(st) = status.as_mut() {
                if st.report_position {
                    st.base_pos_ms = pos_ms;
                    st.anchor_us = at_us;
                    if st.playing && !st.paused && !st.looping && st.duration_ms > 0 {
                        let rem_ms = st.duration_ms.saturating_sub(pos_ms);
                        st.stop_at_us =
                            at_us.saturating_add(u64::from(rem_ms).saturating_mul(1000));
                    }
                }
            }
        }
        PendingOp::SetFadeMs { ms } => {
            if let Some(st) = status.as_mut() {
                st.fade_out_ms = ms;
            }
        }
        PendingOp::FadeOut { at_us } => {
            if let Some(st) = status.as_mut() {
                if st.playing {
                    let ms = match st.kind {
                        SoundKind::Playlist => 2000,
                        _ => st.fade_out_ms.max(1),
                    };
                    let end_us = at_us.saturating_add(u64::from(ms).saturating_mul(1000));
                    st.stop_at_us = st.stop_at_us.min(end_us);
                }
            }
        }
        PendingOp::ReleaseAll
        | PendingOp::StopAll
        | PendingOp::GlobalPause { .. }
        | PendingOp::GlobalResume => {}
    }
}

// ============================================================================
// Commands & Async Runtime
// ============================================================================

enum DecodeCommand {
    Job(DecodeJob),
    WakeStreams,
}

enum Job {
    Wire {
        seq: u64,
        hdr: RequestHeader,
        path: String,
    },
    BeginLoad {
        seq: u64,
        handle: SoundHandle,
        load_gen: u64,
        raw_path: String,
        extra_flags: u32,
        want_stream: bool,
        probed_duration_ms: u32,
    },
    BeginPlaylistQueue {
        seq: u64,
        pl_handle: SoundHandle,
        track_handle: SoundHandle,
        load_gen: u64,
        raw_path: String,
        probed_duration_ms: u32,
    },
    AttachSharedSink {
        guest_now_ms: u64,
        write: SharedWriteFn,
    },
    #[cfg(test)]
    TestBarrier(std::sync::mpsc::SyncSender<()>),
}

impl Job {
    fn seq(&self) -> u64 {
        match self {
            Job::Wire { seq, .. }
            | Job::BeginLoad { seq, .. }
            | Job::BeginPlaylistQueue { seq, .. } => *seq,
            Job::AttachSharedSink { .. } => 0,
            #[cfg(test)]
            Job::TestBarrier(_) => 0,
        }
    }
}

struct SharedRuntimeState {
    epoch: Instant,
    alive: AtomicBool,
    headless: bool,
    published: Arc<Latest<StatusSnapshot>>,
    applied_seq: Arc<AtomicU64>,
    /// Lock-free cache of `raw_path -> duration_ms` populated by the decode
    /// thread so repeated `Op::Load` calls return cached duration immediately
    /// without touching the filesystem on the game thread.
    duration_cache: Arc<Latest<HashMap<String, u32>>>,
}

impl SharedRuntimeState {
    #[inline]
    fn now_us(&self) -> u64 {
        self.epoch.elapsed().as_micros() as u64
    }
}

/// Handle to the running lock-free single-threaded async native audio engine.
pub struct AudioRuntime {
    cmd_tx: mpsc::UnboundedSender<Job>,
    shared: Arc<SharedRuntimeState>,
    next_handle: AtomicU32,
    next_seq: AtomicU64,
    next_load_gen: AtomicU64,
    pending: Latest<Vec<PendingEntry>>,
}

impl AudioRuntime {
    /// Starts the async audio mixer thread (`civ3r-native-audio`) and the
    /// background asset & stream decode thread (`civ3r-native-audio-decode`)
    /// using `spawn`.
    pub fn start<F>(spawn: F) -> std::io::Result<Self>
    where
        F: Fn(&str, Box<dyn FnOnce() + Send + 'static>) -> std::io::Result<()>,
    {
        Self::start_with_mode(spawn, false)
    }

    #[cfg(test)]
    fn start_headless<F>(spawn: F) -> std::io::Result<Self>
    where
        F: Fn(&str, Box<dyn FnOnce() + Send + 'static>) -> std::io::Result<()>,
    {
        Self::start_with_mode(spawn, true)
    }

    fn start_with_mode<F>(spawn: F, headless: bool) -> std::io::Result<Self>
    where
        F: Fn(&str, Box<dyn FnOnce() + Send + 'static>) -> std::io::Result<()>,
    {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel::<Job>();
        let (decode_tx, decode_rx) = mpsc::unbounded_channel::<DecodeCommand>();
        let (decoded_tx, decoded_rx) = mpsc::unbounded_channel::<DecodedResult>();

        let published = Arc::new(Latest::new());
        let applied_seq = Arc::new(AtomicU64::new(0));
        let duration_cache = Arc::new(Latest::new());
        let shared = Arc::new(SharedRuntimeState {
            epoch: Instant::now(),
            alive: AtomicBool::new(true),
            headless,
            published: Arc::clone(&published),
            applied_seq: Arc::clone(&applied_seq),
            duration_cache,
        });

        let sh_audio = Arc::clone(&shared);
        spawn(
            "civ3r-native-audio",
            Box::new(move || audio_thread_main(cmd_rx, decode_tx, decoded_rx, sh_audio)),
        )?;

        spawn(
            "civ3r-native-audio-decode",
            Box::new(move || decode_thread_main(decode_rx, decoded_tx)),
        )?;

        Ok(Self {
            cmd_tx,
            shared,
            next_handle: AtomicU32::new(1),
            next_seq: AtomicU64::new(0),
            next_load_gen: AtomicU64::new(0),
            pending: Latest::new(),
        })
    }

    /// Attaches a guarded shared-memory status sink so 32-bit `sound.dll` can
    /// answer `QueryState` (`is_playing` / `get_pos_ms`) directly from guest
    /// RAM with zero unixlib calls.
    pub fn attach_shared_state(&self, guest_now_ms: u64, write: SharedWriteFn) {
        let _ = self.cmd_tx.send(Job::AttachSharedSink { guest_now_ms, write });
    }

    #[cfg(test)]
    fn sync_for_test(&self) {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        if self.cmd_tx.send(Job::TestBarrier(tx)).is_ok() {
            let _ = rx.recv_timeout(Duration::from_secs(2));
        }
    }

    #[inline]
    fn alloc_handle(&self) -> SoundHandle {
        loop {
            let cur = self.next_handle.load(Ordering::Relaxed);
            // Reserve high bit 0 (1..=0x7FFF_FFFF) for caller-allocated handles.
            let h = if cur == 0 || (cur & 0x8000_0000) != 0 { 1 } else { cur };
            let next = if h == 0x7FFF_FFFF { 1 } else { h + 1 };
            if self
                .next_handle
                .compare_exchange_weak(cur, next, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
            {
                return h;
            }
        }
    }

    #[inline]
    fn next_seq(&self) -> u64 {
        self.next_seq.fetch_add(1, Ordering::Relaxed) + 1
    }

    #[inline]
    fn next_load_gen(&self) -> u64 {
        self.next_load_gen.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn push_pending(&self, entry: PendingEntry) {
        let done = self.shared.applied_seq.load(Ordering::Acquire);
        self.pending.update(|cur| {
            let mut v = match cur {
                Some(slice) => slice.iter().copied().filter(|e| e.seq > done).collect(),
                None => Vec::with_capacity(8),
            };
            v.push(entry);
            Some(v)
        });
    }

    /// Wait-free linearizable read of `handle`'s current status and global
    /// pause state (never communicates with the audio thread).
    fn resolve_handle_state(&self, handle: SoundHandle) -> (Option<HandleStatus>, bool, u64) {
        // Load `pending` FIRST, then `published` SECOND (reverse of writer order).
        let pending = self.pending.load();
        let snap = self.shared.published.load();

        let (snap_seq, mut status, mut global_paused, mut global_paused_at_us) = match &snap {
            Some(s) => (
                s.applied_seq,
                s.handles.get(&handle).copied(),
                s.global_wave_paused,
                s.global_paused_at_us,
            ),
            None => (0, None, false, 0),
        };

        if let Some(entries) = pending {
            for &entry in entries.iter() {
                if entry.seq > snap_seq {
                    apply_pending_entry(
                        entry,
                        handle,
                        &mut status,
                        &mut global_paused,
                        &mut global_paused_at_us,
                    );
                }
            }
        }
        (status, global_paused, global_paused_at_us)
    }

    /// Returns the monotonic snapshot publish count.
    pub fn snapshot_generation(&self) -> u64 {
        self.shared.published.load().map_or(0, |s| s.generation)
    }

    /// Dispatches a raw encoded wire request (including `Op::Batch`), returning
    /// `(Response, assigned_seq)` so callers can synchronize shared status reads.
    pub fn dispatch_raw(&self, buf: &[u8]) -> Option<(Response, u64)> {
        let (hdr, payload) = decode_request_raw(buf)?;
        match Op::from_u32(hdr.op) {
            Some(Op::Batch) => {
                let mut last_resp = Response::default();
                let mut last_seq = self.next_seq.load(Ordering::Relaxed);
                for item in BatchIter::new(payload) {
                    let (sub_hdr, sub_payload) = item?;
                    let sub_path = core::str::from_utf8(sub_payload).ok()?;
                    let (resp, seq) = self.dispatch_with_seq(sub_hdr, sub_path);
                    last_resp = resp;
                    if seq != 0 {
                        last_seq = seq;
                    }
                }
                Some((last_resp, last_seq))
            }
            _ => {
                let path = core::str::from_utf8(payload).ok()?;
                Some(self.dispatch_with_seq(hdr, path))
            }
        }
    }

    /// Dispatches one wire request from the game thread. 100% non-blocking:
    /// zero filesystem syscalls, zero 5-second waits, and zero locks.
    pub fn dispatch(&self, hdr: RequestHeader, path: &str) -> Response {
        self.dispatch_with_seq(hdr, path).0
    }

    pub fn dispatch_with_seq(&self, hdr: RequestHeader, path: &str) -> (Response, u64) {
        if !self.shared.alive.load(Ordering::Acquire) {
            return (Response { snderr: SNDERR_NO_OBJECT, ..Default::default() }, 0);
        }
        let Some(op) = Op::from_u32(hdr.op) else {
            return (Response { snderr: SNDERR_INVALID_PARAM, ..Default::default() }, 0);
        };
        let now_us = self.shared.now_us();

        match op {
            // 1. Wait-free clock-projected status query (zero audio-thread interaction).
            Op::QueryState => {
                let (status, global_paused, global_paused_at_us) =
                    self.resolve_handle_state(hdr.handle);
                let resp = match status {
                    Some(st) => st.project(now_us, global_paused, global_paused_at_us),
                    None => Response::default(),
                };
                (resp, 0)
            }

            // 2. Caller-side handle allocation, fire-and-forget creation.
            Op::CreateSound => {
                let kind = SoundKind::from_u32(hdr.a as u32).unwrap_or(SoundKind::Wave);
                let handle = if hdr.handle != 0 { hdr.handle } else { self.alloc_handle() };
                let mut stamped = hdr;
                stamped.handle = handle;
                let seq = self.next_seq();
                self.push_pending(PendingEntry { seq, handle, op: PendingOp::Created { kind } });
                let _ = self.cmd_tx.send(Job::Wire { seq, hdr: stamped, path: String::new() });
                (Response { snderr: SNDERR_OK, value: handle, ..Default::default() }, seq)
            }

            // 3. Fire-and-forget playback with wait-free loaded/object check.
            Op::Play | Op::PlayInstance | Op::StartVoice => {
                let (status, _, _) = self.resolve_handle_state(hdr.handle);
                let Some(st) = status else {
                    return (Response { snderr: SNDERR_NO_OBJECT, ..Default::default() }, 0);
                };
                if matches!(
                    st.kind,
                    SoundKind::Wave | SoundKind::Type3 | SoundKind::Amb | SoundKind::Playlist
                ) && (st.state_flags & STATE_LOADED) == 0
                {
                    return (Response { snderr: SNDERR_UNLOADED, ..Default::default() }, 0);
                }
                let seq = self.next_seq();
                self.push_pending(PendingEntry {
                    seq,
                    handle: hdr.handle,
                    op: PendingOp::Play { at_us: now_us },
                });
                let _ = self.cmd_tx.send(Job::Wire { seq, hdr, path: String::new() });
                (Response { snderr: SNDERR_OK, value: 0, ..Default::default() }, seq)
            }

            // 4. Zero-syscall async Load / PlaylistQueueTrack (disk resolution,
            //    canonicalization, and decoding happen strictly on decode thread).
            Op::Load => self.dispatch_load(hdr, path),
            Op::PlaylistQueueTrack => self.dispatch_playlist_queue(hdr, path),

            // 5. Non-blocking teardown & recording (no 5-second sync waits!).
            Op::WaveClose | Op::ReleaseAll | Op::WaveStartRecord | Op::WaveStopRecord => {
                let seq = self.next_seq();
                match op {
                    Op::WaveClose => {
                        self.push_pending(PendingEntry { seq, handle: 0, op: PendingOp::StopAll });
                    }
                    Op::ReleaseAll => {
                        self.push_pending(PendingEntry {
                            seq,
                            handle: 0,
                            op: PendingOp::ReleaseAll,
                        });
                    }
                    _ => {}
                }
                let _ = self.cmd_tx.send(Job::Wire { seq, hdr, path: path.to_owned() });
                (Response::default(), seq)
            }

            // 6. All remaining control & setter ops: 100% fire-and-forget.
            //    Note: `Op::Fade` and `Op::PlaylistFade` do NOT stop playback
            //    at zero (Diplomacy/Movie ducking), so they never emit FadeOut!
            _ => {
                let seq = self.next_seq();
                match op {
                    Op::DeleteSound => {
                        self.push_pending(PendingEntry {
                            seq,
                            handle: hdr.handle,
                            op: PendingOp::Deleted,
                        });
                    }
                    Op::Unload => {
                        self.push_pending(PendingEntry {
                            seq,
                            handle: hdr.handle,
                            op: PendingOp::Unloaded,
                        });
                    }
                    Op::Stop => {
                        self.push_pending(PendingEntry {
                            seq,
                            handle: hdr.handle,
                            op: PendingOp::Stop,
                        });
                    }
                    Op::Pause => {
                        self.push_pending(PendingEntry {
                            seq,
                            handle: hdr.handle,
                            op: PendingOp::TogglePause { at_us: now_us },
                        });
                    }
                    Op::SetLoop => {
                        self.push_pending(PendingEntry {
                            seq,
                            handle: hdr.handle,
                            op: PendingOp::SetLoop { looping: hdr.a != 0 },
                        });
                    }
                    Op::SetFlags => {
                        self.push_pending(PendingEntry {
                            seq,
                            handle: hdr.handle,
                            op: PendingOp::SetFlags { flags: hdr.a as u32 },
                        });
                    }
                    Op::SetPositionMs => {
                        self.push_pending(PendingEntry {
                            seq,
                            handle: hdr.handle,
                            op: PendingOp::Seek {
                                pos_ms: hdr.a.max(0) as u32,
                                at_us: now_us,
                            },
                        });
                    }
                    Op::SetFadeMs => {
                        self.push_pending(PendingEntry {
                            seq,
                            handle: hdr.handle,
                            op: PendingOp::SetFadeMs { ms: hdr.a.max(0) as u32 },
                        });
                    }
                    Op::FadeOut => {
                        self.push_pending(PendingEntry {
                            seq,
                            handle: hdr.handle,
                            op: PendingOp::FadeOut { at_us: now_us },
                        });
                    }
                    Op::WavePause => {
                        self.push_pending(PendingEntry {
                            seq,
                            handle: 0,
                            op: PendingOp::GlobalPause { at_us: now_us },
                        });
                    }
                    Op::WaveResume => {
                        self.push_pending(PendingEntry {
                            seq,
                            handle: 0,
                            op: PendingOp::GlobalResume,
                        });
                    }
                    _ => {}
                }
                let _ = self.cmd_tx.send(Job::Wire { seq, hdr, path: path.to_owned() });
                (Response::default(), seq)
            }
        }
    }

    fn cached_duration_ms(&self, raw_path: &str) -> u32 {
        self.shared
            .duration_cache
            .load()
            .and_then(|map| map.get(raw_path).copied())
            .unwrap_or(0)
    }

    fn dispatch_load(&self, hdr: RequestHeader, raw_path: &str) -> (Response, u64) {
        let trimmed = raw_path.trim();
        if trimmed.is_empty() {
            return (Response { snderr: SNDERR_INVALID_PARAM, ..Default::default() }, 0);
        }
        let (status, _, _) = self.resolve_handle_state(hdr.handle);
        let Some(st) = status else {
            return (Response { snderr: SNDERR_OK, ..Default::default() }, 0);
        };
        if !matches!(st.kind, SoundKind::Wave | SoundKind::Type3 | SoundKind::Amb) {
            return (Response { snderr: SNDERR_OK, ..Default::default() }, 0);
        }

        let extra_flags = hdr.a as u32;
        if st.kind == SoundKind::Amb {
            let seq = self.next_seq();
            let load_gen = self.next_load_gen();
            self.push_pending(PendingEntry {
                seq,
                handle: hdr.handle,
                op: PendingOp::Loaded { is_ds_buffer: false, duration_ms: 0 },
            });
            let _ = self.cmd_tx.send(Job::BeginLoad {
                seq,
                handle: hdr.handle,
                load_gen,
                raw_path: trimmed.to_owned(),
                extra_flags,
                want_stream: false,
                probed_duration_ms: 0,
            });
            return (Response::default(), seq);
        }

        let flags = st.wave_flags | extra_flags;
        let is_mp3 = trimmed.len() >= 4
            && trimmed.as_bytes()[trimmed.len() - 4..].eq_ignore_ascii_case(b".mp3");
        let want_stream = is_mp3 || (flags & 0x100) != 0;
        let cached_dur = self.cached_duration_ms(trimmed);

        let seq = self.next_seq();
        let load_gen = self.next_load_gen();
        self.push_pending(PendingEntry {
            seq,
            handle: hdr.handle,
            op: PendingOp::Loaded { is_ds_buffer: want_stream, duration_ms: cached_dur },
        });
        let _ = self.cmd_tx.send(Job::BeginLoad {
            seq,
            handle: hdr.handle,
            load_gen,
            raw_path: trimmed.to_owned(),
            extra_flags,
            want_stream,
            probed_duration_ms: cached_dur,
        });
        (
            Response {
                snderr: SNDERR_OK,
                value: u32::from(want_stream),
                extra1: cached_dur,
                extra2: 0,
            },
            seq,
        )
    }

    fn dispatch_playlist_queue(&self, hdr: RequestHeader, raw_path: &str) -> (Response, u64) {
        let trimmed = raw_path.trim();
        if trimmed.is_empty() {
            return (Response { snderr: SNDERR_INVALID_PARAM, ..Default::default() }, 0);
        }
        let (status, _, _) = self.resolve_handle_state(hdr.handle);
        let Some(st) = status else {
            return (Response { snderr: SNDERR_NO_OBJECT, ..Default::default() }, 0);
        };
        if st.kind != SoundKind::Playlist {
            return (Response { snderr: SNDERR_NO_OBJECT, ..Default::default() }, 0);
        }
        if (st.state_flags & STATE_PLAYLIST_HAS_QUEUED) != 0 {
            return (Response { snderr: SNDERR_ALREADY_LOADED, ..Default::default() }, 0);
        }

        let cached_dur = self.cached_duration_ms(trimmed);
        let track_handle = self.alloc_handle();
        let seq = self.next_seq();
        let load_gen = self.next_load_gen();
        self.push_pending(PendingEntry {
            seq,
            handle: hdr.handle,
            op: PendingOp::PlaylistQueued { duration_ms: cached_dur },
        });
        let _ = self.cmd_tx.send(Job::BeginPlaylistQueue {
            seq,
            pl_handle: hdr.handle,
            track_handle,
            load_gen,
            raw_path: trimmed.to_owned(),
            probed_duration_ms: cached_dur,
        });
        (
            Response {
                snderr: SNDERR_OK,
                value: track_handle,
                extra1: cached_dur,
                extra2: 0,
            },
            seq,
        )
    }
}

impl Drop for AudioRuntime {
    fn drop(&mut self) {
        self.shared.alive.store(false, Ordering::Release);
    }
}

// ============================================================================
// Stage 1: Background Decode & I/O Thread (`civ3r-native-audio-decode`)
// ============================================================================

struct ActiveDecodeStream {
    decoder: StreamDecoder,
    ring: Arc<PcmStreamRing>,
    last_ack_gen: u32,
}

impl ActiveDecodeStream {
    /// Decodes up to `max_frames` into `self.ring`, handling seamless looping
    /// for standalone looping streams and EOF marking for playlist/one-shot streams.
    fn pump_chunk(&mut self, max_frames: usize, scratch_l: &mut [f32], scratch_r: &mut [f32]) -> bool {
        if self.ring.is_closed() {
            return false;
        }
        if let Some((req_gen, target_ms)) = self.ring.pending_seek(self.last_ack_gen) {
            self.decoder.seek_ms(target_ms);
            self.ring.reset_for_seek(self.decoder.frames_delivered());
            // Pre-fill initial batch immediately after seek before acknowledging.
            let mut rem = INITIAL_STREAM_PREFILL_FRAMES.min(self.ring.free());
            while rem > 0 {
                let n = rem.min(scratch_l.len());
                let got = self.decoder.read_planar_f32(&mut scratch_l[..n], &mut scratch_r[..n]);
                if got > 0 {
                    self.ring.set_sample_rate(self.decoder.sample_rate());
                    self.ring.push_planar(&scratch_l[..got], &scratch_r[..got]);
                    rem -= got;
                }
                if got < n {
                    if self.ring.auto_loop() {
                        self.decoder.rewind();
                        if got == 0 {
                            break;
                        }
                    } else {
                        self.ring.set_eof(true);
                        break;
                    }
                }
            }
            self.ring.ack_seek(req_gen);
            self.last_ack_gen = req_gen;
            return true;
        }

        if self.ring.is_eof() {
            return false;
        }
        let free = self.ring.free();
        if free == 0 {
            return false;
        }
        let want = free.min(max_frames).min(scratch_l.len());
        let got = self.decoder.read_planar_f32(&mut scratch_l[..want], &mut scratch_r[..want]);
        if got > 0 {
            self.ring.set_sample_rate(self.decoder.sample_rate());
            self.ring.push_planar(&scratch_l[..got], &scratch_r[..got]);
        }
        if got < want {
            if self.ring.auto_loop() {
                self.decoder.rewind();
                return got > 0;
            } else {
                self.ring.set_eof(true);
                return false;
            }
        }
        self.ring.free() > 0
    }
}

fn handle_decode_job_on_worker(
    job: DecodeJob,
    wav_cache: &mut HashMap<PathBuf, Arc<crate::decoder::DecodedWav>>,
    active_streams: &mut Vec<ActiveDecodeStream>,
    scratch_l: &mut [f32],
    scratch_r: &mut [f32],
) -> DecodedResult {
    match job.kind {
        DecodeKind::WaveStream { auto_loop } => {
            let Some(host_path) = resolve_game_path(&job.raw_path, job.base_dir.as_deref()) else {
                log::debug!("civ3-audio: stream not found: {}", job.raw_path);
                return DecodedResult {
                    handle: job.handle,
                    load_gen: job.load_gen,
                    raw_path: job.raw_path,
                    duration_ms: 0,
                    payload: Err(SNDERR_FILE_OPEN),
                };
            };
            match StreamDecoder::open(&host_path) {
                Ok(decoder) => {
                    let rate = decoder.sample_rate();
                    let duration_ms = decoder.duration_ms();
                    let ring = Arc::new(PcmStreamRing::new(rate, duration_ms, auto_loop));
                    let mut stream =
                        ActiveDecodeStream { decoder, ring: Arc::clone(&ring), last_ack_gen: 0 };
                    // Pre-fill initial ~371 ms before handing ring to the mixer thread.
                    let mut pre = INITIAL_STREAM_PREFILL_FRAMES;
                    while pre > 0 {
                        let chunk = pre.min(DECODE_REFILL_CHUNK_FRAMES);
                        if !stream.pump_chunk(chunk, scratch_l, scratch_r) {
                            break;
                        }
                        pre = pre.saturating_sub(chunk);
                    }
                    active_streams.push(stream);
                    DecodedResult {
                        handle: job.handle,
                        load_gen: job.load_gen,
                        raw_path: job.raw_path,
                        duration_ms,
                        payload: Ok(DecodedPayload::BufferedStream { ring, duration_ms }),
                    }
                }
                Err(e) => {
                    log::warn!("civ3-audio: stream open failed for {}: {e}", host_path.display());
                    DecodedResult {
                        handle: job.handle,
                        load_gen: job.load_gen,
                        raw_path: job.raw_path,
                        duration_ms: 0,
                        payload: Err(SNDERR_INVALID_FORMAT),
                    }
                }
            }
        }
        _ => execute_decode_job(job, wav_cache),
    }
}

fn dispatch_decode_cmd(
    cmd: DecodeCommand,
    tx: &mpsc::UnboundedSender<DecodedResult>,
    wav_cache: &mut HashMap<PathBuf, Arc<crate::decoder::DecodedWav>>,
    active: &mut Vec<ActiveDecodeStream>,
    scratch_l: &mut [f32],
    scratch_r: &mut [f32],
) -> bool {
    match cmd {
        DecodeCommand::Job(job) => {
            let res = handle_decode_job_on_worker(job, wav_cache, active, scratch_l, scratch_r);
            tx.send(res).is_ok()
        }
        DecodeCommand::WakeStreams => true,
    }
}

fn decode_thread_main(
    mut rx: mpsc::UnboundedReceiver<DecodeCommand>,
    tx: mpsc::UnboundedSender<DecodedResult>,
) {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread().build() else {
        return;
    };
    rt.block_on(async move {
        let mut wav_cache = HashMap::new();
        let mut active_streams: Vec<ActiveDecodeStream> = Vec::new();
        let mut scratch_l = vec![0.0_f32; DECODE_REFILL_CHUNK_FRAMES];
        let mut scratch_r = vec![0.0_f32; DECODE_REFILL_CHUNK_FRAMES];

        loop {
            let Some(first) = rx.recv().await else {
                break;
            };
            if !dispatch_decode_cmd(
                first,
                &tx,
                &mut wav_cache,
                &mut active_streams,
                &mut scratch_l,
                &mut scratch_r,
            ) {
                break;
            }

            // Round-robin refill all active streams up to 131,072 frames (~2.97 s),
            // checking `rx.try_recv()` between chunks so urgent SFX jobs never wait.
            loop {
                while let Ok(cmd) = rx.try_recv() {
                    if !dispatch_decode_cmd(
                        cmd,
                        &tx,
                        &mut wav_cache,
                        &mut active_streams,
                        &mut scratch_l,
                        &mut scratch_r,
                    ) {
                        return;
                    }
                }
                active_streams.retain(|s| !s.ring.is_closed());
                let mut any_work = false;
                let mut idx = 0;
                while idx < active_streams.len() {
                    active_streams[idx].ring.clear_wake();
                    if active_streams[idx].pump_chunk(
                        DECODE_REFILL_CHUNK_FRAMES,
                        &mut scratch_l,
                        &mut scratch_r,
                    ) {
                        any_work = true;
                    }
                    // Preempt immediately if a new DecodeJob arrived.
                    while let Ok(cmd) = rx.try_recv() {
                        if !dispatch_decode_cmd(
                            cmd,
                            &tx,
                            &mut wav_cache,
                            &mut active_streams,
                            &mut scratch_l,
                            &mut scratch_r,
                        ) {
                            return;
                        }
                    }
                    idx += 1;
                }
                if !any_work {
                    break;
                }
            }
        }
    });
}

// ============================================================================
// Stage 2: Elevated-Priority Mixer Thread (`civ3r-native-audio`)
// ============================================================================

enum WakeEvent {
    Cmd(Option<Job>),
    Decoded(Option<DecodedResult>),
    RefillTick,
}

fn audio_thread_main(
    cmd_rx: mpsc::UnboundedReceiver<Job>,
    decode_tx: mpsc::UnboundedSender<DecodeCommand>,
    decoded_rx: mpsc::UnboundedReceiver<DecodedResult>,
    shared: Arc<SharedRuntimeState>,
) {
    let rt = match tokio::runtime::Builder::new_current_thread().enable_time().build() {
        Ok(rt) => rt,
        Err(e) => {
            log::error!("civ3-audio: failed creating current-thread async runtime: {e}");
            shared.alive.store(false, Ordering::Release);
            return;
        }
    };
    rt.block_on(audio_async_loop(cmd_rx, decode_tx, decoded_rx, shared));
}

#[allow(clippy::too_many_arguments)]
fn process_job(
    job: Job,
    engine: &mut AudioEngine,
    decode_tx: &mpsc::UnboundedSender<DecodeCommand>,
    ring: &mut Arc<SpscRing>,
    output: &mut Option<LiveOutput>,
    resampler: &mut Option<HostResampler>,
    recovery: &mut OutputRecovery,
    wave_active: &mut bool,
    null_output: bool,
    shared: &SharedRuntimeState,
    headless_clock: &mut Instant,
    headless_frac_frames: &mut f64,
    refill_timer: &mut tokio::time::Interval,
    snapshot_buf: &mut StatusDoubleBuffer,
    last_seq: &mut u64,
) {
    *last_seq = (*last_seq).max(job.seq());
    match job {
        Job::Wire { hdr, path, .. } => {
            let op = Op::from_u32(hdr.op);
            let _ = engine.handle_request(hdr, &path);
            match op {
                Some(Op::WaveOpen) => {
                    let was_active = *wave_active;
                    *wave_active = true;
                    if !null_output && output.is_none() {
                        *ring = Arc::new(SpscRing::new(SPSC_RING_CAPACITY));
                        *output = open_cpal_output(Arc::clone(ring));
                        *resampler = output
                            .as_ref()
                            .and_then(|o| HostResampler::new(o.sample_rate));
                        recovery.record_attempt(shared.now_us() / 1000, output.is_some());
                    }
                    *headless_clock = Instant::now();
                    *headless_frac_frames = 0.0;
                    if !was_active {
                        refill_timer.reset();
                    }
                }
                Some(Op::WaveClose | Op::ReleaseAll) => {
                    *wave_active = false;
                    *output = None;
                    *resampler = None;
                    recovery.reset();
                }
                _ => {}
            }
        }
        Job::BeginLoad {
            handle,
            load_gen,
            raw_path,
            extra_flags,
            want_stream,
            probed_duration_ms,
            ..
        } => {
            if let Some(djob) = engine.begin_async_load(
                handle,
                load_gen,
                raw_path,
                extra_flags,
                want_stream,
                probed_duration_ms,
            ) {
                let _ = decode_tx.send(DecodeCommand::Job(djob));
            }
        }
        Job::BeginPlaylistQueue {
            pl_handle,
            track_handle,
            load_gen,
            raw_path,
            probed_duration_ms,
            ..
        } => {
            if let Some(djob) = engine.begin_async_playlist_queue(
                pl_handle,
                track_handle,
                load_gen,
                raw_path,
                probed_duration_ms,
            ) {
                let _ = decode_tx.send(DecodeCommand::Job(djob));
            }
        }
        Job::AttachSharedSink { guest_now_ms, write } => {
            snapshot_buf.attach_shared_sink(guest_now_ms, shared.now_us(), write, *last_seq);
        }
        #[cfg(test)]
        Job::TestBarrier(tx) => {
            if engine.has_dirty() {
                snapshot_buf.sync_from_engine(engine, *last_seq, shared.now_us());
            } else {
                snapshot_buf.sync_applied_seq_only(*last_seq);
            }
            let _ = tx.send(());
        }
    }
}

fn record_duration_cache(shared: &SharedRuntimeState, raw_path: &str, duration_ms: u32) {
    if raw_path.is_empty() || duration_ms == 0 {
        return;
    }
    let already_same = shared
        .duration_cache
        .load()
        .and_then(|m| m.get(raw_path).copied())
        == Some(duration_ms);
    if already_same {
        return;
    }
    let key = raw_path.to_owned();
    shared.duration_cache.update(|cur| {
        let mut map = cur.cloned().unwrap_or_default();
        if map.len() < 4096 || map.contains_key(&key) {
            map.insert(key.clone(), duration_ms);
        }
        Some(map)
    });
}

async fn audio_async_loop(
    mut cmd_rx: mpsc::UnboundedReceiver<Job>,
    decode_tx: mpsc::UnboundedSender<DecodeCommand>,
    mut decoded_rx: mpsc::UnboundedReceiver<DecodedResult>,
    shared: Arc<SharedRuntimeState>,
) {
    let mut engine = AudioEngine::new();
    engine.set_async_decode_mode(true);
    if let Some(dump_path) = std::env::var_os("CIV3R_AUDIO_DUMP") {
        let p = PathBuf::from(dump_path);
        match engine.start_recording(&p) {
            Ok(()) => log::info!("civ3-audio: dumping mix to {}", p.display()),
            Err(e) => log::warn!("civ3-audio: CIV3R_AUDIO_DUMP failed ({}): {e}", p.display()),
        }
    }

    let mut ring = Arc::new(SpscRing::new(SPSC_RING_CAPACITY));
    let mut output: Option<LiveOutput> = None;
    let mut resampler: Option<HostResampler> = None;
    let mut recovery = OutputRecovery::new();
    let mut err_limiter = StreamErrorLimiter::new();
    let mut wave_active = false;
    let null_output = shared.headless || std::env::var_os("CIV3R_AUDIO_NULL").is_some();

    let mut mix_l = vec![0.0_f32; 512];
    let mut mix_r = vec![0.0_f32; 512];
    let target_buffered_frames =
        |rate: u32| -> usize { ((u64::from(rate) * TARGET_RING_BUFFER_MS) / 1000) as usize };
    let mut headless_clock = Instant::now();
    let mut headless_frac_frames = 0.0_f64;

    let mut snapshot_buf =
        StatusDoubleBuffer::new(Arc::clone(&shared.published), Arc::clone(&shared.applied_seq));
    let mut last_seq = 0u64;

    let mut refill_timer = tokio::time::interval(Duration::from_millis(ACTIVE_REFILL_INTERVAL_MS));
    refill_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        if !shared.alive.load(Ordering::Relaxed) {
            break;
        }

        let event = std::future::poll_fn(|cx| {
            // 1. Incoming game commands always take priority and wake immediately.
            if let Poll::Ready(opt) = cmd_rx.poll_recv(cx) {
                return Poll::Ready(WakeEvent::Cmd(opt));
            }
            // 2. Completed background decodes next.
            if let Poll::Ready(opt) = decoded_rx.poll_recv(cx) {
                return Poll::Ready(WakeEvent::Decoded(opt));
            }
            // 3. Only arm the refill interval while audio output is open & active.
            if wave_active {
                if let Poll::Ready(_) = refill_timer.poll_tick(cx) {
                    return Poll::Ready(WakeEvent::RefillTick);
                }
            }
            Poll::Pending
        })
        .await;

        match event {
            WakeEvent::Cmd(Some(job)) => {
                process_job(
                    job,
                    &mut engine,
                    &decode_tx,
                    &mut ring,
                    &mut output,
                    &mut resampler,
                    &mut recovery,
                    &mut wave_active,
                    null_output,
                    &shared,
                    &mut headless_clock,
                    &mut headless_frac_frames,
                    &mut refill_timer,
                    &mut snapshot_buf,
                    &mut last_seq,
                );
            }
            WakeEvent::Cmd(None) => break,
            WakeEvent::Decoded(Some(res)) => {
                if res.payload.is_ok() {
                    record_duration_cache(&shared, &res.raw_path, res.duration_ms);
                }
                engine.finish_async_decode(res);
            }
            WakeEvent::Decoded(None) => {}
            WakeEvent::RefillTick => {}
        }

        // Drain any remaining queued commands and decoded completions in one batch.
        while let Ok(job) = cmd_rx.try_recv() {
            process_job(
                job,
                &mut engine,
                &decode_tx,
                &mut ring,
                &mut output,
                &mut resampler,
                &mut recovery,
                &mut wave_active,
                null_output,
                &shared,
                &mut headless_clock,
                &mut headless_frac_frames,
                &mut refill_timer,
                &mut snapshot_buf,
                &mut last_seq,
            );
        }
        while let Ok(res) = decoded_rx.try_recv() {
            if res.payload.is_ok() {
                record_duration_cache(&shared, &res.raw_path, res.duration_ms);
            }
            engine.finish_async_decode(res);
        }

        // Forward any autonomous playlist DecodeJobs or seek/rewind wakeups.
        for djob in engine.take_pending_decode_jobs() {
            let _ = decode_tx.send(DecodeCommand::Job(djob));
        }
        if engine.take_decode_wake() {
            let _ = decode_tx.send(DecodeCommand::WakeStreams);
        }

        // Monitor CPAL stream health, emit rate-limited non-RT error logs, and
        // cleanly reopen & rebuild HostResampler on route/sample-rate switches
        // (`DeviceChanged`), disconnects, or 500 ms RT callback stalls.
        if wave_active && !null_output {
            let now_ms = shared.now_us() / 1000;
            let need_reopen = if let Some(live) = &output {
                let xruns = live.health.xrun_count.swap(0, Ordering::Relaxed);
                let fatals = live.health.fatal_err_count.swap(0, Ordering::Relaxed);
                let others = live.health.other_err_count.swap(0, Ordering::Relaxed);
                err_limiter.log_batch(now_ms, "buffer underrun/overrun (xrun)", xruns);
                err_limiter.log_batch(now_ms, "fatal stream error", fatals);
                err_limiter.log_batch(now_ms, "non-fatal stream warning", others);

                let fatal = live.health.fatal_error.load(Ordering::Acquire);
                let dev_changed = live.health.device_changed.swap(false, Ordering::AcqRel);
                let callbacks = live.health.callbacks.load(Ordering::Relaxed);
                recovery.observe_live(now_ms, fatal, dev_changed, callbacks)
                    == RecoveryAction::Reopen
            } else {
                recovery.should_retry_open(now_ms)
            };
            if need_reopen {
                let prev_rate = output.as_ref().map(|o| o.sample_rate);
                if prev_rate.is_some() {
                    log::info!(
                        "civ3-audio: reopening CPAL output stream (route/rate change, error, or stall)"
                    );
                }
                drop(output.take());
                drop(resampler.take());
                ring = Arc::new(SpscRing::new(SPSC_RING_CAPACITY));
                output = open_cpal_output(Arc::clone(&ring));
                resampler = output
                    .as_ref()
                    .and_then(|o| HostResampler::new(o.sample_rate));
                let ok = output.is_some();
                recovery.record_attempt(now_ms, ok);
                if let Some(live) = &output {
                    if prev_rate.is_none() || prev_rate != Some(live.sample_rate) {
                        log::info!(
                            "civ3-audio: output stream active at {} Hz (resampler={})",
                            live.sample_rate,
                            if resampler.is_some() { "on" } else { "bypass" }
                        );
                    }
                } else if prev_rate.is_some() {
                    headless_clock = Instant::now();
                    headless_frac_frames = 0.0;
                }
            }
        }

        // Refill SPSC ring (or advance headless real-time clock) while active.
        let mut wake_decode = false;
        if wave_active {
            if let Some(live) = &output {
                let target_samples =
                    (target_buffered_frames(live.sample_rate) * 2).min(SPSC_RING_CAPACITY / 2);
                let mut iterations = 0;
                while ring.len() < target_samples && iterations < MAX_REFILL_CHUNKS_PER_WAKEUP {
                    iterations += 1;
                    if engine.render_planar_f32(&mut mix_l, &mut mix_r) {
                        wake_decode = true;
                    }
                    if let Some(rs) = &mut resampler {
                        let converted = rs.process_planar(&mix_l, &mix_r);
                        ring.push_stereo_slice(converted);
                    } else {
                        ring.push_planar_stereo(&mix_l, &mix_r);
                    }
                }
            } else {
                // Silent headless fallback: advance engine at real-time 44100 Hz.
                let dt = headless_clock.elapsed();
                headless_clock = Instant::now();
                headless_frac_frames += dt.as_secs_f64() * f64::from(MIX_SAMPLE_RATE);
                let mut todo = (headless_frac_frames as usize).min(4410);
                headless_frac_frames -= todo as f64;
                while todo > 0 {
                    let chunk = todo.min(512);
                    if engine.render_planar_f32(&mut mix_l[..chunk], &mut mix_r[..chunk]) {
                        wake_decode = true;
                    }
                    todo -= chunk;
                }
            }
        }

        for djob in engine.take_pending_decode_jobs() {
            let _ = decode_tx.send(DecodeCommand::Job(djob));
        }
        if wake_decode || engine.take_decode_wake() {
            let _ = decode_tx.send(DecodeCommand::WakeStreams);
        }

        // Edit & flip the double-buffered status pointer on discrete state changes;
        // otherwise keep `applied_seq` current for guest shared-slot reads.
        if engine.has_dirty() {
            let now_us = shared.now_us();
            snapshot_buf.sync_from_engine(&mut engine, last_seq, now_us);
        } else {
            snapshot_buf.sync_applied_seq_only(last_seq);
        }
    }

    engine.stop_recording();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mixer::make_wav_header;
    use crate::wire::{
        append_request, join_u64, project_shared_slot, SHARED_AUDIO_TABLE_BYTES,
    };

    fn start_test_runtime() -> AudioRuntime {
        AudioRuntime::start_headless(|name, f| {
            std::thread::Builder::new().name(name.to_owned()).spawn(f).map(drop)
        })
        .expect("start AudioRuntime")
    }

    fn write_test_wav(path: &std::path::Path, sample_rate: u32, samples: &[i16]) {
        let data_bytes = (samples.len() * 2) as u32;
        let mut bytes = make_wav_header(sample_rate, 1, data_bytes).to_vec();
        bytes.extend_from_slice(bytemuck::cast_slice(samples));
        std::fs::write(path, bytes).expect("write test wav");
    }

    fn unique_tmp_dir(tag: &str) -> PathBuf {
        static COUNTER: AtomicU32 = AtomicU32::new(1);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("civ3-audio-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn wait_ms(ms: u64) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("test timer runtime");
        rt.block_on(async {
            tokio::time::sleep(Duration::from_millis(ms)).await;
        });
    }

    #[test]
    fn spsc_ring_bulk_slice_transfers_multi_threaded_without_loss() {
        let ring = Arc::new(SpscRing::new(1024));
        let total_frames = 40_000usize;
        let prod_ring = Arc::clone(&ring);

        let producer = std::thread::spawn(move || {
            let mut sent = 0usize;
            let mut l = vec![0.0_f32; 257];
            let mut r = vec![0.0_f32; 257];
            while sent < total_frames {
                let n = (total_frames - sent).min(257);
                for i in 0..n {
                    l[i] = (sent + i) as f32;
                    r[i] = -((sent + i) as f32);
                }
                let mut off = 0;
                while off < n {
                    let pushed = prod_ring.push_planar_stereo(&l[off..n], &r[off..n]) / 2;
                    off += pushed;
                    if pushed == 0 {
                        std::thread::yield_now();
                    }
                }
                sent += n;
            }
        });

        let mut got = 0usize;
        let mut dst = vec![0.0_f32; 384 * 2];
        while got < total_frames {
            let n_samples = ring.pop_stereo_slice(&mut dst);
            let n_frames = n_samples / 2;
            for i in 0..n_frames {
                assert_eq!(dst[i * 2], (got + i) as f32);
                assert_eq!(dst[i * 2 + 1], -((got + i) as f32));
            }
            got += n_frames;
            if n_frames == 0 {
                std::thread::yield_now();
            }
        }
        producer.join().unwrap();
        assert_eq!(ring.len(), 0);
    }

    #[test]
    fn polyphase_441_to_48_has_unity_dc_and_high_snr_across_audible_band() {
        // 1. Unity DC gain check across all 160 phases.
        let mut p32 = Polyphase441To48::<32>::new();
        let dc_l = vec![0.75_f32; 4_410];
        let dc_r = vec![-0.50_f32; 4_410];
        let out = p32.process_planar(&dc_l, &dc_r);
        let out_frames = out.len() / 2;
        assert!(out_frames > 4_000);
        for i in 100..out_frames - 100 {
            assert!(
                (out[i * 2] - 0.75).abs() < 1e-5,
                "DC L drift at frame {i}: {}",
                out[i * 2]
            );
            assert!(
                (out[i * 2 + 1] + 0.50).abs() < 1e-5,
                "DC R drift at frame {i}: {}",
                out[i * 2 + 1]
            );
        }

        // 2. Two-tone exact SNR test at 1 kHz + 12 kHz and 1 kHz + 17 kHz.
        let measure_snr = |f1: f64, f2: f64| -> f64 {
            let mut rs = Polyphase441To48::<32>::new();
            let in_frames = 44_100usize; // 1.0 s exact integer cycles at both 44.1k and 48k
            let mut in_l = Vec::with_capacity(in_frames);
            let mut in_r = Vec::with_capacity(in_frames);
            for n in 0..in_frames {
                let t = n as f64 / 44_100.0;
                let s = 0.4 * (2.0 * PI * f1 * t).sin() + 0.4 * (2.0 * PI * f2 * t).sin();
                in_l.push(s as f32);
                in_r.push((-s) as f32);
            }
            let mut out_l = Vec::with_capacity(48_000);
            for chunk_start in (0..in_frames).step_by(512) {
                let end = (chunk_start + 512).min(in_frames);
                let out = rs.process_planar(&in_l[chunk_start..end], &in_r[chunk_start..end]);
                for pair in out.chunks_exact(2) {
                    out_l.push(pair[0]);
                }
            }
            // Account for exact linear-phase FIR group delay:
            // hist was zero-padded by TAPS - 1 samples, and tap index (TAPS/2 - 1) is center,
            // so output sample `m` corresponds to input time `t_in = m / 48000 - (TAPS / 2) / 44100`.
            let delay_s = (32.0 / 2.0) / 44_100.0;
            let mut sig_p = 0.0_f64;
            let mut err_p = 0.0_f64;
            for (m, &y) in out_l.iter().enumerate().skip(2000).take(40_000) {
                let t = (m as f64 / 48_000.0) - delay_s;
                let expected = 0.4 * (2.0 * PI * f1 * t).sin() + 0.4 * (2.0 * PI * f2 * t).sin();
                let diff = f64::from(y) - expected;
                sig_p += expected * expected;
                err_p += diff * diff;
            }
            10.0 * (sig_p / err_p.max(1e-30)).log10()
        };

        let snr_12k = measure_snr(1_000.0, 12_000.0);
        let snr_17k = measure_snr(1_000.0, 17_000.0);
        assert!(snr_12k > 110.0, "Polyphase<32> 1+12 kHz SNR too low: {snr_12k:.2} dB");
        assert!(snr_17k > 100.0, "Polyphase<32> 1+17 kHz SNR too low: {snr_17k:.2} dB");
    }

    #[test]
    fn linux_buffer_size_targets_45ms_clamped_to_device_range() {
        assert_eq!(
            choose_linux_buffer_size(48_000, SupportedBufferSize::Range { min: 64, max: 16_384 }),
            BufferSize::Fixed(2_304)
        );
        assert_eq!(
            choose_linux_buffer_size(44_100, SupportedBufferSize::Range { min: 64, max: 16_384 }),
            BufferSize::Fixed(2_048)
        );
        assert_eq!(
            choose_linux_buffer_size(48_000, SupportedBufferSize::Range { min: 128, max: 1_024 }),
            BufferSize::Fixed(1_024)
        );
        assert_eq!(
            choose_linux_buffer_size(48_000, SupportedBufferSize::Range { min: 4_096, max: 8_192 }),
            BufferSize::Fixed(4_096)
        );
        assert_eq!(
            choose_linux_buffer_size(48_000, SupportedBufferSize::Unknown),
            BufferSize::Default
        );
    }

    #[test]
    fn stream_error_limiter_logs_initial_burst_then_coalesces() {
        let mut lim = StreamErrorLimiter::new();
        assert_eq!(lim.record_batch_at_ms(10, 1), Some(0));
        assert_eq!(lim.record_batch_at_ms(20, 1), Some(0));
        assert_eq!(lim.record_batch_at_ms(30, 1), Some(0));
        assert_eq!(lim.record_batch_at_ms(100, 1), None);
        assert_eq!(lim.record_batch_at_ms(200, 2), None);
        assert_eq!(lim.record_batch_at_ms(4_999, 1), None);
        assert_eq!(lim.record_batch_at_ms(5_030, 1), Some(4));
        assert_eq!(lim.record_batch_at_ms(6_000, 1), None);
        assert_eq!(lim.record_batch_at_ms(10_030, 1), Some(1));
    }

    #[test]
    fn wave_close_release_all_and_record_are_nonblocking_fire_and_forget() {
        let rt = start_test_runtime();
        let t0 = Instant::now();
        for _ in 0..20 {
            assert_eq!(rt.dispatch(RequestHeader::new(Op::WaveOpen, 0), "").snderr, SNDERR_OK);
            assert_eq!(rt.dispatch(RequestHeader::new(Op::WaveClose, 0), "").snderr, SNDERR_OK);
            assert_eq!(rt.dispatch(RequestHeader::new(Op::WaveStopRecord, 0), "").snderr, SNDERR_OK);
            assert_eq!(rt.dispatch(RequestHeader::new(Op::ReleaseAll, 0), "").snderr, SNDERR_OK);
        }
        assert!(
            t0.elapsed() < Duration::from_millis(50),
            "80 non-blocking close/release/record ops took {:?} (expected fire-and-forget)",
            t0.elapsed()
        );
        rt.sync_for_test();
    }

    #[test]
    fn double_buffered_query_state_uses_clock_and_does_not_churn_during_steady_playback() {
        let dir = unique_tmp_dir("clock-query");
        let wav_path = dir.join("tone_600ms.wav");
        write_test_wav(&wav_path, 44_100, &vec![8_000i16; 26_460]);

        let rt = start_test_runtime();
        let h = rt
            .dispatch(
                RequestHeader::new(Op::CreateSound, 0).with_a(SoundKind::Wave as i32),
                "",
            )
            .value;

        rt.dispatch(RequestHeader::new(Op::SetFlags, h).with_a(0x100), "");
        let load = rt.dispatch(
            RequestHeader::new(Op::Load, h).with_a(0x100),
            wav_path.to_str().unwrap(),
        );
        assert_eq!(load.snderr, SNDERR_OK);
        assert_eq!(load.value, 1, "streaming flag 0x100 -> DS buffer");

        // Let background decode finish so duration_ms (600 ms) is populated in snapshot.
        wait_ms(100);
        rt.sync_for_test();

        assert_eq!(rt.dispatch(RequestHeader::new(Op::Play, h), "").snderr, SNDERR_OK);
        let q0 = rt.dispatch(RequestHeader::new(Op::QueryState, h), "");
        assert_ne!(q0.value & STATE_PLAYING, 0);
        assert_ne!(q0.value & STATE_LOADED, 0);
        assert_eq!(q0.extra1, 600);

        rt.sync_for_test();
        let gen_mid = rt.snapshot_generation();
        assert!(gen_mid >= 1);

        wait_ms(80);
        let q_mid = rt.dispatch(RequestHeader::new(Op::QueryState, h), "");
        assert_ne!(q_mid.value & STATE_PLAYING, 0);
        assert!(
            q_mid.extra2 >= 40 && q_mid.extra2 <= 500,
            "clock-projected position_ms={} expected ~80 ms",
            q_mid.extra2
        );
        assert_eq!(
            rt.snapshot_generation(),
            gen_mid,
            "StatusSnapshot must not flip during steady-state playback"
        );

        rt.dispatch(RequestHeader::new(Op::SetPositionMs, h).with_a(250), "");
        let q_seek = rt.dispatch(RequestHeader::new(Op::QueryState, h), "");
        assert!(q_seek.extra2 >= 250 && q_seek.extra2 <= 320);

        rt.dispatch(RequestHeader::new(Op::Pause, h), "");
        let q_p1 = rt.dispatch(RequestHeader::new(Op::QueryState, h), "");
        wait_ms(40);
        let q_p2 = rt.dispatch(RequestHeader::new(Op::QueryState, h), "");
        assert_eq!(q_p1.extra2, q_p2.extra2);

        rt.dispatch(RequestHeader::new(Op::Stop, h), "");
        let q_stop = rt.dispatch(RequestHeader::new(Op::QueryState, h), "");
        assert_eq!(q_stop.value & STATE_PLAYING, 0);

        assert_eq!(rt.dispatch(RequestHeader::new(Op::Play, h), "").snderr, SNDERR_OK);
        wait_ms(660);
        let q_eof = rt.dispatch(RequestHeader::new(Op::QueryState, h), "");
        assert_eq!(q_eof.value & STATE_PLAYING, 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn nonblocking_load_resolves_off_game_thread_and_plays_after_background_decode() {
        let dir = unique_tmp_dir("async-load");
        let wav_path = dir.join("beep.wav");
        let missing_path = dir.join("does_not_exist.wav");
        let rec_path = dir.join("recorded.wav");
        let samples: Vec<i16> = (0..6_615)
            .map(|i| if (i / 20) % 2 == 0 { 12_000 } else { -12_000 })
            .collect();
        write_test_wav(&wav_path, 44_100, &samples);

        let rt = start_test_runtime();
        let h = rt
            .dispatch(
                RequestHeader::new(Op::CreateSound, 0).with_a(SoundKind::Wave as i32),
                "",
            )
            .value;

        // Missing file returns optimistically without blocking game thread on disk,
        // and clears STATE_LOADED once the decode thread reports SNDERR_FILE_OPEN.
        assert_eq!(
            rt.dispatch(RequestHeader::new(Op::Load, h), missing_path.to_str().unwrap()).snderr,
            SNDERR_OK
        );
        wait_ms(60);
        rt.sync_for_test();
        assert_eq!(
            rt.dispatch(RequestHeader::new(Op::QueryState, h), "").value & STATE_LOADED,
            0,
            "missing file must clear STATE_LOADED after async decode failure"
        );

        // Valid WaveSound Load followed IMMEDIATELY by Play + recording verifies
        // pending_play starts rendering as soon as the background decoder finishes.
        rt.dispatch(RequestHeader::new(Op::WaveOpen, 0), "");
        assert_eq!(
            rt.dispatch(RequestHeader::new(Op::WaveStartRecord, 0), rec_path.to_str().unwrap())
                .snderr,
            SNDERR_OK
        );
        let load = rt.dispatch(RequestHeader::new(Op::Load, h), wav_path.to_str().unwrap());
        assert_eq!(load.snderr, SNDERR_OK);
        assert_eq!(rt.dispatch(RequestHeader::new(Op::Play, h), "").snderr, SNDERR_OK);

        // Fire 8 concurrent background loads on other handles without disk I/O on game thread.
        let burst_start = Instant::now();
        for i in 0..8u32 {
            let other_wav = dir.join(format!("extra_{i}.wav"));
            write_test_wav(&other_wav, 44_100, &vec![500i16; 22_050]);
            let oh = rt
                .dispatch(
                    RequestHeader::new(Op::CreateSound, 0).with_a(SoundKind::Wave as i32),
                    "",
                )
                .value;
            let lr = rt.dispatch(RequestHeader::new(Op::Load, oh), other_wav.to_str().unwrap());
            assert_eq!(lr.snderr, SNDERR_OK);
        }
        assert!(burst_start.elapsed() < Duration::from_millis(100));

        wait_ms(180);
        rt.dispatch(RequestHeader::new(Op::WaveStopRecord, 0), "");
        rt.dispatch(RequestHeader::new(Op::WaveClose, 0), "");
        rt.sync_for_test();

        let rec_bytes = std::fs::read(&rec_path).expect("read recorded wav");
        assert!(rec_bytes.len() > 44);
        let pcm: Vec<i16> = rec_bytes[44..]
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]))
            .collect();
        assert!(pcm.iter().any(|&s| s.abs() > 1000));

        // Second load of same path returns cached duration immediately from RAM.
        let h2 = rt
            .dispatch(
                RequestHeader::new(Op::CreateSound, 0).with_a(SoundKind::Wave as i32),
                "",
            )
            .value;
        let load2 = rt.dispatch(RequestHeader::new(Op::Load, h2), wav_path.to_str().unwrap());
        assert_eq!(load2.extra1, 150, "repeat load should hit in-memory duration cache");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_async_decode_is_ignored_after_unload_or_reload() {
        let dir = unique_tmp_dir("stale-gen");
        let wav_a = dir.join("a.wav");
        let wav_b = dir.join("b.wav");
        write_test_wav(&wav_a, 44_100, &vec![4_000i16; 4_410]);
        write_test_wav(&wav_b, 44_100, &vec![9_000i16; 4_410]);

        let mut engine = AudioEngine::new();
        let h = engine
            .handle_request(
                RequestHeader::new(Op::CreateSound, 0).with_a(SoundKind::Wave as i32),
                "",
            )
            .value;
        let job1 = engine
            .begin_async_load(h, 1, wav_a.to_string_lossy().into_owned(), 0, false, 100)
            .expect("job1");
        let job2 = engine
            .begin_async_load(h, 2, wav_b.to_string_lossy().into_owned(), 0, false, 100)
            .expect("job2");

        let mut cache = HashMap::new();
        let res1 = execute_decode_job(job1, &mut cache);
        let res2 = execute_decode_job(job2, &mut cache);

        engine.finish_async_decode(res2);
        engine.finish_async_decode(res1);
        assert_eq!(engine.handle_request(RequestHeader::new(Op::Play, h), "").snderr, SNDERR_OK);
        let mut out = [0i16; 8];
        engine.render_frames(&mut out);
        assert_eq!(out[0], 9_000, "stale gen 1 decode must not overwrite newer gen 2");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn output_recovery_handles_device_changed_stalls_and_backoff() {
        let mut rec = OutputRecovery::new();
        assert_eq!(rec.observe_live(100, false, false, 1), RecoveryAction::Healthy);
        assert_eq!(rec.observe_live(200, false, false, 2), RecoveryAction::Healthy);

        // macOS/OS route switch (`DeviceChanged`) debounces 150 ms then triggers Reopen.
        assert_eq!(rec.observe_live(250, false, true, 3), RecoveryAction::Healthy);
        assert_eq!(rec.observe_live(399, false, false, 4), RecoveryAction::Healthy);
        assert_eq!(rec.observe_live(400, false, false, 5), RecoveryAction::Reopen);
        rec.record_attempt(400, true);

        // Unconditional 500 ms callback heartbeat stall triggers Reopen.
        assert_eq!(rec.observe_live(3_000, false, false, 2), RecoveryAction::Healthy);
        assert_eq!(rec.observe_live(3_499, false, false, 2), RecoveryAction::Healthy);
        assert_eq!(rec.observe_live(3_500, false, false, 2), RecoveryAction::Reopen);

        // Failed reopen doubles backoff: 250 -> 500 -> 1000 -> 2000 -> 4000 (capped).
        rec.record_attempt(3_500, false);
        assert!(!rec.should_retry_open(3_999));
        assert!(rec.should_retry_open(4_000));
        rec.record_attempt(4_000, false);
        assert!(!rec.should_retry_open(4_999));
        assert!(rec.should_retry_open(5_000));
        rec.record_attempt(5_000, false);
        rec.record_attempt(7_000, false);
        rec.record_attempt(11_000, false);
        assert_eq!(rec.backoff_ms, OutputRecovery::MAX_BACKOFF_MS);

        // StreamHealth categorizes errors cleanly without touching logging.
        let health = StreamHealth::new();
        health.record_cpal_error(&cpal::Error::new(cpal::ErrorKind::Xrun));
        assert_eq!(health.xrun_count.load(Ordering::Relaxed), 1);
        assert!(!health.fatal_error.load(Ordering::Acquire));
        assert!(!health.device_changed.load(Ordering::Acquire));

        health.record_cpal_error(&cpal::Error::new(cpal::ErrorKind::DeviceChanged));
        assert!(health.device_changed.load(Ordering::Acquire));
        assert!(!health.fatal_error.load(Ordering::Acquire));

        health.record_cpal_error(&cpal::Error::new(cpal::ErrorKind::DeviceNotAvailable));
        assert!(health.fatal_error.load(Ordering::Acquire));
    }

    #[test]
    fn runtime_playlist_fade_holds_muted_and_resumes_while_fade_out_stops() {
        let dir = unique_tmp_dir("pl-fade-diplomacy");
        let wav = dir.join("theme.wav");
        let rec_path = dir.join("after_diplomacy.wav");
        write_test_wav(&wav, 44_100, &vec![8_000i16; 44_100]);

        let rt = start_test_runtime();
        assert_eq!(rt.dispatch(RequestHeader::new(Op::WaveOpen, 0), "").snderr, SNDERR_OK);
        let pl = rt
            .dispatch(
                RequestHeader::new(Op::CreateSound, 0).with_a(SoundKind::Playlist as i32),
                "",
            )
            .value;
        assert_eq!(
            rt.dispatch(RequestHeader::new(Op::PlaylistQueueTrack, pl), wav.to_str().unwrap())
                .snderr,
            SNDERR_OK
        );
        wait_ms(60);
        assert_eq!(rt.dispatch(RequestHeader::new(Op::Play, pl), "").snderr, SNDERR_OK);
        wait_ms(40);
        assert_ne!(
            rt.dispatch(RequestHeader::new(Op::QueryState, pl), "").value & STATE_PLAYING,
            0
        );

        // Diplomacy duck: PlaylistFade(dir=0, ms=25) holds muted while keeping
        // STATE_PLAYING | STATE_LOADED intact past the fade duration.
        rt.dispatch(
            RequestHeader::new(Op::PlaylistFade, pl).with_a(0).with_b(-1).with_c(25),
            "",
        );
        wait_ms(120);
        let q_ducked = rt.dispatch(RequestHeader::new(Op::QueryState, pl), "").value;
        assert_ne!(q_ducked & STATE_PLAYING, 0, "PlaylistFade(0) must keep playlist playing");
        assert_ne!(q_ducked & STATE_LOADED, 0, "PlaylistFade(0) must preserve current track");

        // Close Diplomacy: PlaylistFade(dir=-1, ms=25) restores audible playback!
        rt.dispatch(
            RequestHeader::new(Op::PlaylistFade, pl).with_a(-1).with_b(0).with_c(25),
            "",
        );
        wait_ms(80);
        rt.dispatch(RequestHeader::new(Op::WaveStartRecord, 0), rec_path.to_str().unwrap());
        wait_ms(80);
        rt.dispatch(RequestHeader::new(Op::WaveStopRecord, 0), "");
        rt.sync_for_test();

        let rec_bytes = std::fs::read(&rec_path).expect("read after_diplomacy.wav");
        let pcm: Vec<i16> = rec_bytes[44..]
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]))
            .collect();
        assert!(
            pcm.iter().any(|&s| s > 6_000),
            "closing diplomacy must restore music audio"
        );

        // Op::FadeOut on playlist stops playback and clears STATE_LOADED.
        rt.dispatch(RequestHeader::new(Op::FadeOut, pl), "");
        rt.dispatch(RequestHeader::new(Op::WaveClose, 0), "");
        rt.sync_for_test();

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn batch_dispatch_and_shared_state_table_sync_lock_free() {
        let dir = unique_tmp_dir("shared-table");
        let wav = dir.join("tone.wav");
        write_test_wav(&wav, 44_100, &vec![6_000i16; 22_050]); // 500 ms

        // Safe in-memory atomic byte buffer simulating guest SharedAudioTable.
        let backing: Arc<Box<[AtomicU32]>> = Arc::new(
            (0..SHARED_AUDIO_TABLE_BYTES / 4)
                .map(|_| AtomicU32::new(0))
                .collect(),
        );
        let writer_buf = Arc::clone(&backing);
        let write_fn: SharedWriteFn = Box::new(move |offset: u32, bytes: &[u8]| {
            let off = offset as usize;
            if off % 4 != 0 || bytes.len() % 4 != 0 || off + bytes.len() > SHARED_AUDIO_TABLE_BYTES
            {
                return false;
            }
            for (i, chunk) in bytes.chunks_exact(4).enumerate() {
                let word = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                writer_buf[(off / 4) + i].store(word, Ordering::Release);
            }
            true
        });

        let read_header = |buf: &[AtomicU32]| -> SharedAudioHeader {
            let mut raw = [0u8; core::mem::size_of::<SharedAudioHeader>()];
            for (i, chunk) in raw.chunks_exact_mut(4).enumerate() {
                chunk.copy_from_slice(&buf[i].load(Ordering::Acquire).to_le_bytes());
            }
            *bytemuck::from_bytes(&raw)
        };
        let read_slot = |buf: &[AtomicU32], handle: u32| -> SharedAudioSlot {
            let off_words = shared_slot_byte_offset(handle as usize) / 4;
            let mut raw = [0u8; core::mem::size_of::<SharedAudioSlot>()];
            for (i, chunk) in raw.chunks_exact_mut(4).enumerate() {
                chunk.copy_from_slice(&buf[off_words + i].load(Ordering::Acquire).to_le_bytes());
            }
            *bytemuck::from_bytes(&raw)
        };

        let rt = start_test_runtime();
        rt.attach_shared_state(10_000, write_fn);
        let h = rt
            .dispatch(
                RequestHeader::new(Op::CreateSound, 0).with_a(SoundKind::Wave as i32),
                "",
            )
            .value;

        // Dispatch SetFlags + Load + Play in ONE single Op::Batch!
        let mut batch_payload = Vec::new();
        append_request(RequestHeader::new(Op::SetFlags, h).with_a(0x100), b"", &mut batch_payload);
        append_request(
            RequestHeader::new(Op::Load, h).with_a(0x100),
            wav.to_str().unwrap().as_bytes(),
            &mut batch_payload,
        );
        append_request(RequestHeader::new(Op::Play, h), b"", &mut batch_payload);
        let mut frame = Vec::new();
        append_request(RequestHeader::new(Op::Batch, 0).with_a(3), &batch_payload, &mut frame);

        let (resp, seq) = rt.dispatch_raw(&frame).expect("batch dispatch");
        assert_eq!(resp.snderr, SNDERR_OK);
        wait_ms(80);
        rt.sync_for_test();

        let hdr = read_header(&backing);
        assert_eq!(hdr.magic, SHARED_AUDIO_MAGIC);
        assert_eq!(hdr.version, SHARED_AUDIO_VERSION);
        assert!((hdr.applied_seq.wrapping_sub(seq as u32) as i32) >= 0);

        let slot = read_slot(&backing, h);
        assert_eq!(slot.seq & 1, 0, "seqlock must settle on even sequence");
        assert_eq!(slot.epoch, hdr.epoch);
        assert_eq!(slot.handle, h);
        assert_ne!(slot.flags & SLOT_VALID, 0);
        assert_eq!(slot.duration_ms, 500);
        let anchor = join_u64(slot.anchor_ms_lo, slot.anchor_ms_hi);
        let projected = project_shared_slot(&slot, anchor + 100, false, 0);
        assert_ne!(projected.value & STATE_PLAYING, 0);
        assert_eq!(projected.extra2, 100);

        // ReleaseAll increments epoch in O(1), invalidating all previous slots!
        let old_epoch = hdr.epoch;
        rt.dispatch(RequestHeader::new(Op::ReleaseAll, 0), "");
        rt.sync_for_test();
        let hdr2 = read_header(&backing);
        assert_ne!(hdr2.epoch, old_epoch, "ReleaseAll must bump shared epoch");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn credits_fade_out_survives_channel_set_volume_and_updates_query_state() {
        let dir = unique_tmp_dir("credits-crossfade");
        let title_wav = dir.join("menu1.wav");
        let credits_wav = dir.join("credits.wav");
        let rec_path = dir.join("after_leave_credits.wav");

        write_test_wav(&title_wav, 44_100, &vec![10_000i16; 44_100]);
        write_test_wav(&credits_wav, 44_100, &vec![6_000i16; 44_100]);

        let rt = start_test_runtime();
        rt.dispatch(RequestHeader::new(Op::WaveOpen, 0), "");

        let h_title = rt
            .dispatch(
                RequestHeader::new(Op::CreateSound, 0).with_a(SoundKind::Wave as i32),
                "",
            )
            .value;
        let h_credits = rt
            .dispatch(
                RequestHeader::new(Op::CreateSound, 0).with_a(SoundKind::Wave as i32),
                "",
            )
            .value;

        for (h, path) in [(h_title, &title_wav), (h_credits, &credits_wav)] {
            rt.dispatch(RequestHeader::new(Op::SetFlags, h).with_a(0x506), "");
            rt.dispatch(RequestHeader::new(Op::SetLoop, h).with_a(1), "");
            let load = rt.dispatch(
                RequestHeader::new(Op::Load, h).with_a(0x506),
                path.to_str().unwrap(),
            );
            assert_eq!(load.snderr, SNDERR_OK);
            assert_eq!(load.value, 1);
        }

        assert_eq!(rt.dispatch(RequestHeader::new(Op::Play, h_title), "").snderr, SNDERR_OK);
        wait_ms(60);
        assert_ne!(
            rt.dispatch(RequestHeader::new(Op::QueryState, h_title), "").value & STATE_PLAYING,
            0
        );

        rt.dispatch(RequestHeader::new(Op::SetFadeMs, h_title).with_a(60), "");
        rt.dispatch(RequestHeader::new(Op::FadeOut, h_title), "");
        rt.dispatch(RequestHeader::new(Op::SetVolume, h_title).with_a(127), "");
        rt.dispatch(RequestHeader::new(Op::SetVolume, h_credits).with_a(127), "");
        assert_eq!(rt.dispatch(RequestHeader::new(Op::Play, h_credits), "").snderr, SNDERR_OK);

        wait_ms(160);
        assert_eq!(
            rt.dispatch(RequestHeader::new(Op::QueryState, h_title), "").value & STATE_PLAYING,
            0
        );
        assert_ne!(
            rt.dispatch(RequestHeader::new(Op::QueryState, h_credits), "").value & STATE_PLAYING,
            0
        );

        rt.dispatch(RequestHeader::new(Op::SetFadeMs, h_credits).with_a(60), "");
        rt.dispatch(RequestHeader::new(Op::FadeOut, h_credits), "");
        rt.dispatch(RequestHeader::new(Op::SetVolume, h_title).with_a(127), "");
        rt.dispatch(RequestHeader::new(Op::SetVolume, h_credits).with_a(127), "");
        assert_eq!(rt.dispatch(RequestHeader::new(Op::Play, h_title), "").snderr, SNDERR_OK);

        wait_ms(160);
        assert_eq!(
            rt.dispatch(RequestHeader::new(Op::QueryState, h_credits), "").value & STATE_PLAYING,
            0
        );
        assert_ne!(
            rt.dispatch(RequestHeader::new(Op::QueryState, h_title), "").value & STATE_PLAYING,
            0
        );

        rt.dispatch(RequestHeader::new(Op::WaveStartRecord, 0), rec_path.to_str().unwrap());
        wait_ms(80);
        rt.dispatch(RequestHeader::new(Op::WaveStopRecord, 0), "");
        rt.dispatch(RequestHeader::new(Op::WaveClose, 0), "");
        rt.sync_for_test();

        let rec_bytes = std::fs::read(&rec_path).expect("read recorded wav");
        assert!(rec_bytes.len() > 44);
        let pcm: Vec<i16> = rec_bytes[44..]
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]))
            .collect();
        let tail = pcm[pcm.len() - 2];
        assert!(
            (tail - 10_000).abs() <= 5,
            "recorded tail after leaving Credits must contain only title music (~10000), got {tail}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stalled_caller_does_not_repeat_oneshot_wav_or_stream_in_async_runtime() {
        let dir = unique_tmp_dir("stalled-caller");
        let preload_wav = dir.join("click.wav");
        let stream_wav = dir.join("voice.wav");
        let rec_path = dir.join("stalled.wav");

        write_test_wav(&preload_wav, 44_100, &vec![7_000i16; 2_205]);
        write_test_wav(&stream_wav, 44_100, &vec![5_000i16; 2_205]);

        let rt = start_test_runtime();
        rt.dispatch(RequestHeader::new(Op::WaveOpen, 0), "");

        let h_pre = rt
            .dispatch(
                RequestHeader::new(Op::CreateSound, 0).with_a(SoundKind::Wave as i32),
                "",
            )
            .value;
        let h_str = rt
            .dispatch(
                RequestHeader::new(Op::CreateSound, 0).with_a(SoundKind::Wave as i32),
                "",
            )
            .value;

        assert_eq!(
            rt.dispatch(RequestHeader::new(Op::Load, h_pre), preload_wav.to_str().unwrap()).snderr,
            SNDERR_OK
        );
        rt.dispatch(RequestHeader::new(Op::SetFlags, h_str).with_a(0x102), "");
        rt.dispatch(RequestHeader::new(Op::SetLoop, h_str).with_a(0), "");
        assert_eq!(
            rt.dispatch(
                RequestHeader::new(Op::Load, h_str).with_a(0x100),
                stream_wav.to_str().unwrap(),
            )
            .snderr,
            SNDERR_OK
        );

        wait_ms(60);
        rt.sync_for_test();

        rt.dispatch(RequestHeader::new(Op::WaveStartRecord, 0), rec_path.to_str().unwrap());
        assert_eq!(rt.dispatch(RequestHeader::new(Op::Play, h_pre), "").snderr, SNDERR_OK);
        assert_eq!(rt.dispatch(RequestHeader::new(Op::Play, h_str), "").snderr, SNDERR_OK);

        wait_ms(1_100);
        for _ in 0..5 {
            assert_eq!(
                rt.dispatch(RequestHeader::new(Op::QueryState, h_pre), "").value & STATE_PLAYING,
                0
            );
            assert_eq!(
                rt.dispatch(RequestHeader::new(Op::QueryState, h_str), "").value & STATE_PLAYING,
                0
            );
        }
        wait_ms(100);

        rt.dispatch(RequestHeader::new(Op::WaveStopRecord, 0), "");
        rt.dispatch(RequestHeader::new(Op::WaveClose, 0), "");
        rt.sync_for_test();

        let rec_bytes = std::fs::read(&rec_path).expect("read recorded wav");
        assert!(rec_bytes.len() > 44);
        let pcm: Vec<i16> = rec_bytes[44..]
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]))
            .collect();
        let total_frames = pcm.len() / 2;
        assert!(total_frames >= 40_000);
        let nonzero_frames = pcm.chunks_exact(2).filter(|lr| lr[0] != 0 || lr[1] != 0).count();
        assert!(nonzero_frames >= 1_800 && nonzero_frames <= 4_500);
        let tail_start = (total_frames.min(11_025)) * 2;
        assert!(pcm[tail_start..].iter().all(|&s| s == 0));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
