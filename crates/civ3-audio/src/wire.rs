//! Shared binary wire protocol between the 32-bit `sound.dll` shim and the
//! 64-bit native audio engine in `civ3r-native`.
//!
//! All integers are little-endian. Strings are UTF-8 (converted from
//! Windows-1252 on the 32-bit side when needed).

/// Opaque handle identifying a sound object (`WaveSound`, `AmbSound`,
/// `MusicPlaylist`, etc.) on the native engine side. `0` means invalid/none.
pub type SoundHandle = u32;

/// Sound types matching `sound.dll`'s `create_sound(..., type)` parameter.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoundKind {
    Wave = 1,
    Midi = 2,
    Type3 = 3,
    Type4 = 4,
    Amb = 5,
    VoiceRx = 6,
    VoiceTx = 7,
    Playlist = 8,
}

impl SoundKind {
    pub fn from_u32(v: u32) -> Option<Self> {
        match v {
            1 => Some(Self::Wave),
            2 => Some(Self::Midi),
            3 => Some(Self::Type3),
            4 => Some(Self::Type4),
            5 => Some(Self::Amb),
            6 => Some(Self::VoiceRx),
            7 => Some(Self::VoiceTx),
            8 => Some(Self::Playlist),
            _ => None,
        }
    }
}

/// Command opcodes carried inside `civ3r_native::CALL_AUDIO`.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    // Global / device lifecycle
    InitTimer = 1,
    ReleaseAll = 2,
    WaveOpen = 3,
    WaveClose = 4,
    WavePause = 5,
    WaveResume = 6,
    WaveSetMasterVolume = 7,
    WaveStartRecord = 8,
    WaveStopRecord = 9,
    MidiOpen = 10,
    MidiClose = 11,
    MidiPause = 12,
    MidiResume = 13,

    // Sound object lifecycle & controls
    CreateSound = 20,
    DeleteSound = 21,
    Load = 22,
    Unload = 23,
    Play = 24,
    Stop = 25,
    FadeOut = 26,
    FadeIn = 27,
    Fade = 28,
    Pause = 29,
    SetVolume = 30,
    SetPan = 31,
    SetLoop = 32,
    SetPitch = 33,
    SetFlags = 34,
    SetFadeMs = 35,
    SetFadeInMs = 36,
    SetPositionMs = 37,
    QueryState = 38,
    PlayInstance = 39,
    StartVoice = 40,

    // AmbSound (Type 5) animation sync
    AmbSyncMeta = 50,
    AmbSetAnimFrame = 51,

    // MusicPlaylist (Type 8)
    PlaylistQueueTrack = 60,
    PlaylistSetScaledVolume = 61,
    PlaylistFade = 62,
    PlaylistSyncTracks = 63,

    // Transport optimizations (fire-and-forget batching & shared atomic state)
    Batch = 70,
    RegisterSharedState = 71,
}

impl Op {
    pub fn from_u32(v: u32) -> Option<Self> {
        match v {
            1 => Some(Self::InitTimer),
            2 => Some(Self::ReleaseAll),
            3 => Some(Self::WaveOpen),
            4 => Some(Self::WaveClose),
            5 => Some(Self::WavePause),
            6 => Some(Self::WaveResume),
            7 => Some(Self::WaveSetMasterVolume),
            8 => Some(Self::WaveStartRecord),
            9 => Some(Self::WaveStopRecord),
            10 => Some(Self::MidiOpen),
            11 => Some(Self::MidiClose),
            12 => Some(Self::MidiPause),
            13 => Some(Self::MidiResume),
            20 => Some(Self::CreateSound),
            21 => Some(Self::DeleteSound),
            22 => Some(Self::Load),
            23 => Some(Self::Unload),
            24 => Some(Self::Play),
            25 => Some(Self::Stop),
            26 => Some(Self::FadeOut),
            27 => Some(Self::FadeIn),
            28 => Some(Self::Fade),
            29 => Some(Self::Pause),
            30 => Some(Self::SetVolume),
            31 => Some(Self::SetPan),
            32 => Some(Self::SetLoop),
            33 => Some(Self::SetPitch),
            34 => Some(Self::SetFlags),
            35 => Some(Self::SetFadeMs),
            36 => Some(Self::SetFadeInMs),
            37 => Some(Self::SetPositionMs),
            38 => Some(Self::QueryState),
            39 => Some(Self::PlayInstance),
            40 => Some(Self::StartVoice),
            50 => Some(Self::AmbSyncMeta),
            51 => Some(Self::AmbSetAnimFrame),
            60 => Some(Self::PlaylistQueueTrack),
            61 => Some(Self::PlaylistSetScaledVolume),
            62 => Some(Self::PlaylistFade),
            63 => Some(Self::PlaylistSyncTracks),
            70 => Some(Self::Batch),
            71 => Some(Self::RegisterSharedState),
            _ => None,
        }
    }
}

/// Fixed-size header for every audio request sent over `CALL_AUDIO`, optionally
/// followed by a UTF-8 path string of `path_len` bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
pub struct RequestHeader {
    pub op: u32,
    pub handle: SoundHandle,
    pub a: i32,
    pub b: i32,
    pub c: i32,
    pub path_len: u32,
}

impl RequestHeader {
    pub const fn new(op: Op, handle: SoundHandle) -> Self {
        Self { op: op as u32, handle, a: 0, b: 0, c: 0, path_len: 0 }
    }

    pub const fn with_a(mut self, a: i32) -> Self {
        self.a = a;
        self
    }

    pub const fn with_b(mut self, b: i32) -> Self {
        self.b = b;
        self
    }

    pub const fn with_c(mut self, c: i32) -> Self {
        self.c = c;
        self
    }
}

/// Fixed-size response returned from `CALL_AUDIO`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Response {
    /// `SNDERR` code (`0` = success).
    pub snderr: u32,
    /// Primary return value (created handle, `is_playing`, voice id, etc.).
    pub value: u32,
    /// Secondary value (e.g. duration_ms on `Load`/`QueryState`).
    pub extra1: u32,
    /// Tertiary value (e.g. position_ms or flags bitfield on `QueryState`).
    pub extra2: u32,
}

/// Bitflags returned in `Response::value` for `Op::QueryState`.
pub const STATE_LOADED: u32 = 1 << 0;
pub const STATE_PLAYING: u32 = 1 << 1;
pub const STATE_LOOPING: u32 = 1 << 2;
pub const STATE_DS_BUFFER: u32 = 1 << 3;
pub const STATE_PLAYLIST_HAS_QUEUED: u32 = 1 << 4;

/// Additional bitflags stored in [`SharedAudioSlot::flags`] for lock-free
/// guest-side clock projection (`QueryState` without a unixlib round-trip).
pub const SLOT_VALID: u32 = 1 << 16;
pub const SLOT_PAUSED: u32 = 1 << 17;
pub const SLOT_REPORT_POS: u32 = 1 << 18;

pub const SHARED_AUDIO_MAGIC: u32 = 0x4333_4155; // "C3AU"
pub const SHARED_AUDIO_VERSION: u32 = 1;
pub const SHARED_AUDIO_SLOTS: usize = 2048;

/// 64-byte header at byte offset 0 of the guest/native shared audio status
/// table. Written by `civ3r-native-audio` (via guarded `unix::write`) and read
/// lock-free by 32-bit `sound.dll`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
pub struct SharedAudioHeader {
    pub magic: u32,
    pub version: u32,
    pub capacity: u32,
    /// Bumped on `ReleaseAll` to invalidate all slots in O(1).
    pub epoch: u32,
    /// Low 32 bits of the latest command sequence reflected in the table.
    pub applied_seq: u32,
    /// Non-zero while global `WavePause` is active.
    pub global_paused: u32,
    /// Guest monotonic ms when global pause started (`lo`, `hi`).
    pub global_paused_at_ms_lo: u32,
    pub global_paused_at_ms_hi: u32,
    pub _pad: [u32; 8],
}

/// 48-byte per-handle status slot inside the shared audio status table.
/// Uses only `u32` fields so alignment and size are identical across `i686`,
/// `x86_64`, and `aarch64`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
pub struct SharedAudioSlot {
    /// Seqlock counter: odd while writer updates, even when consistent.
    pub seq: u32,
    /// Must match `SharedAudioHeader::epoch` for this slot to be valid.
    pub epoch: u32,
    /// Owning `SoundHandle`.
    pub handle: u32,
    /// Combined `STATE_*` and `SLOT_*` flags.
    pub flags: u32,
    /// Known sample/stream duration in ms.
    pub duration_ms: u32,
    /// Stream position in ms at `anchor_ms`.
    pub base_pos_ms: u32,
    /// Guest monotonic ms when `base_pos_ms` was anchored (`lo`, `hi`).
    pub anchor_ms_lo: u32,
    pub anchor_ms_hi: u32,
    /// Guest monotonic ms when playback naturally stops (`u64::MAX` = open-ended).
    pub stop_at_ms_lo: u32,
    pub stop_at_ms_hi: u32,
    pub _pad: [u32; 2],
}

pub const SHARED_AUDIO_TABLE_BYTES: usize =
    core::mem::size_of::<SharedAudioHeader>() + SHARED_AUDIO_SLOTS * core::mem::size_of::<SharedAudioSlot>();

#[inline]
pub const fn shared_slot_byte_offset(slot_idx: usize) -> usize {
    core::mem::size_of::<SharedAudioHeader>() + slot_idx * core::mem::size_of::<SharedAudioSlot>()
}

#[inline]
pub const fn split_u64(v: u64) -> (u32, u32) {
    (v as u32, (v >> 32) as u32)
}

#[inline]
pub const fn join_u64(lo: u32, hi: u32) -> u64 {
    (lo as u64) | ((hi as u64) << 32)
}

/// Projects a consistent [`SharedAudioSlot`] snapshot at guest monotonic
/// timestamp `now_ms` into a [`Response`] matching `Op::QueryState`.
#[inline]
pub fn project_shared_slot(
    slot: &SharedAudioSlot,
    now_ms: u64,
    global_paused: bool,
    global_paused_at_ms: u64,
) -> Response {
    let eff_now_ms = if global_paused { now_ms.min(global_paused_at_ms) } else { now_ms };
    let playing_flag = (slot.flags & STATE_PLAYING) != 0;
    let paused = (slot.flags & SLOT_PAUSED) != 0;
    let looping = (slot.flags & STATE_LOOPING) != 0;
    let report_pos = (slot.flags & SLOT_REPORT_POS) != 0;
    let stop_at_ms = join_u64(slot.stop_at_ms_lo, slot.stop_at_ms_hi);
    let anchor_ms = join_u64(slot.anchor_ms_lo, slot.anchor_ms_hi);

    let is_playing = playing_flag && (paused || eff_now_ms < stop_at_ms);
    let mut bits = slot.flags & (STATE_LOADED | STATE_LOOPING | STATE_DS_BUFFER | STATE_PLAYLIST_HAS_QUEUED);
    if is_playing {
        bits |= STATE_PLAYING;
    }
    let pos_ms = if !report_pos {
        0
    } else if !playing_flag || paused {
        slot.base_pos_ms
    } else {
        let elapsed_ms = eff_now_ms.saturating_sub(anchor_ms) as u32;
        let raw = slot.base_pos_ms.saturating_add(elapsed_ms);
        if slot.duration_ms > 0 {
            if looping {
                raw % slot.duration_ms
            } else {
                raw.min(slot.duration_ms)
            }
        } else {
            raw
        }
    };
    Response { snderr: 0, value: bits, extra1: slot.duration_ms, extra2: pos_ms }
}

/// Encodes a request header and optional UTF-8 path into `out`.
pub fn encode_request(hdr: RequestHeader, path: Option<&str>, out: &mut Vec<u8>) {
    out.clear();
    append_request(hdr, path.map(str::as_bytes).unwrap_or(&[]), out);
}

/// Appends one encoded request (header + raw payload) to `out` without clearing.
pub fn append_request(hdr: RequestHeader, payload: &[u8], out: &mut Vec<u8>) {
    let mut hdr = hdr;
    hdr.path_len = payload.len() as u32;
    out.extend_from_slice(bytemuck::bytes_of(&hdr));
    out.extend_from_slice(payload);
}

/// Decodes a request buffer into `(RequestHeader, &[u8])` without requiring UTF-8
/// (used for binary payloads such as `Op::Batch` and `Op::RegisterSharedState`).
pub fn decode_request_raw(buf: &[u8]) -> Option<(RequestHeader, &[u8])> {
    let hdr_size = core::mem::size_of::<RequestHeader>();
    if buf.len() < hdr_size {
        return None;
    }
    let hdr: RequestHeader = bytemuck::pod_read_unaligned(&buf[..hdr_size]);
    let payload_len = hdr.path_len as usize;
    let end = hdr_size.checked_add(payload_len)?;
    if buf.len() < end {
        return None;
    }
    Some((hdr, &buf[hdr_size..end]))
}

/// Decodes a request buffer into `(RequestHeader, &str)`.
pub fn decode_request(buf: &[u8]) -> Option<(RequestHeader, &str)> {
    let (hdr, raw) = decode_request_raw(buf)?;
    let path = core::str::from_utf8(raw).ok()?;
    Some((hdr, path))
}

/// Zero-allocation iterator over sub-requests inside an `Op::Batch` payload.
pub struct BatchIter<'a> {
    rest: &'a [u8],
}

impl<'a> BatchIter<'a> {
    pub fn new(payload: &'a [u8]) -> Self {
        Self { rest: payload }
    }
}

impl<'a> Iterator for BatchIter<'a> {
    type Item = Option<(RequestHeader, &'a [u8])>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.rest.is_empty() {
            return None;
        }
        let hdr_size = core::mem::size_of::<RequestHeader>();
        let Some((hdr, payload)) = decode_request_raw(self.rest) else {
            self.rest = &[];
            return Some(None);
        };
        let step = hdr_size + payload.len();
        self.rest = &self.rest[step..];
        Some(Some((hdr, payload)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_roundtrip_with_path() {
        let mut buf = Vec::new();
        let hdr = RequestHeader { op: Op::Load as u32, handle: 42, a: 1, b: -5, c: 2000, path_len: 0 };
        encode_request(hdr, Some("Sounds\\Menu\\Menu1.mp3"), &mut buf);
        let (dec, path) = decode_request(&buf).unwrap();
        assert_eq!(dec.op, Op::Load as u32);
        assert_eq!(dec.handle, 42);
        assert_eq!((dec.a, dec.b, dec.c), (1, -5, 2000));
        assert_eq!(path, "Sounds\\Menu\\Menu1.mp3");
    }

    #[test]
    fn request_rejects_truncated_buffer() {
        assert!(decode_request(&[0u8; 4]).is_none());
        let mut buf = Vec::new();
        encode_request(RequestHeader { op: Op::Play as u32, ..Default::default() }, Some("abc"), &mut buf);
        buf.pop();
        assert!(decode_request(&buf).is_none());
    }

    #[test]
    fn batch_roundtrip_and_shared_slot_layout_and_projection() {
        assert_eq!(core::mem::size_of::<SharedAudioHeader>(), 64);
        assert_eq!(core::mem::size_of::<SharedAudioSlot>(), 48);

        let mut payload = Vec::new();
        append_request(RequestHeader::new(Op::SetVolume, 7).with_a(80), b"", &mut payload);
        append_request(RequestHeader::new(Op::Load, 7), b"Sounds\\Menu1.mp3", &mut payload);
        append_request(RequestHeader::new(Op::Play, 7), b"", &mut payload);

        let mut frame = Vec::new();
        append_request(RequestHeader::new(Op::Batch, 0).with_a(3), &payload, &mut frame);
        let (outer, inner) = decode_request_raw(&frame).unwrap();
        assert_eq!(Op::from_u32(outer.op), Some(Op::Batch));
        let items: Vec<_> = BatchIter::new(inner).map(|i| i.unwrap()).collect();
        assert_eq!(items.len(), 3);
        assert_eq!(Op::from_u32(items[0].0.op), Some(Op::SetVolume));
        assert_eq!(items[0].0.a, 80);
        assert_eq!(Op::from_u32(items[1].0.op), Some(Op::Load));
        assert_eq!(items[1].1, b"Sounds\\Menu1.mp3");
        assert_eq!(Op::from_u32(items[2].0.op), Some(Op::Play));

        // Shared slot projection: advancing position & stopping at deadline.
        let (a_lo, a_hi) = split_u64(1_000);
        let (s_lo, s_hi) = split_u64(1_500);
        let slot = SharedAudioSlot {
            seq: 2,
            epoch: 1,
            handle: 7,
            flags: STATE_LOADED | STATE_PLAYING | STATE_DS_BUFFER | SLOT_VALID | SLOT_REPORT_POS,
            duration_ms: 500,
            base_pos_ms: 0,
            anchor_ms_lo: a_lo,
            anchor_ms_hi: a_hi,
            stop_at_ms_lo: s_lo,
            stop_at_ms_hi: s_hi,
            _pad: [0; 2],
        };
        let r1 = project_shared_slot(&slot, 1_200, false, 0);
        assert_ne!(r1.value & STATE_PLAYING, 0);
        assert_eq!(r1.extra2, 200);
        let r2 = project_shared_slot(&slot, 1_600, false, 0);
        assert_eq!(r2.value & STATE_PLAYING, 0);
        assert_eq!(r2.extra2, 500);
    }
}
