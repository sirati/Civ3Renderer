//! Lock-free `civ3r_native.dll` client for dispatching `civ3_audio::wire` calls
//! from the 32-bit `sound.dll` shim to the 64-bit native audio thread.
//!
//! Includes:
//! - A shared guest/native lock-free status table (`SharedAudioTable`) written
//!   by `civ3r-native-audio` via guarded `unix::write` so hot `is_playing` /
//!   `get_pos_ms` polls resolve in nanoseconds with zero unixlib transitions.
//! - Thread-local lock-free fire-and-forget command batching (`Op::Batch`) so
//!   multi-step setups (`SetFlags` + `Load`, `SetFadeMs` + `FadeOut`,
//!   `AmbSyncMeta` + `Play`, `PlaylistSyncTracks` + `PlaylistQueueTrack`) cross
//!   the unixlib boundary in one single call.

/// Converts a Windows-1252 byte slice (Civ3 ANSI paths) to UTF-8.
pub fn cp1252_to_utf8(bytes: &[u8]) -> String {
    const HIGH_80_9F: [char; 32] = [
        '\u{20AC}', '\u{0081}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}',
        '\u{2021}', '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{008D}',
        '\u{017D}', '\u{008F}', '\u{0090}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}',
        '\u{2022}', '\u{2013}', '\u{2014}', '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}',
        '\u{0153}', '\u{009D}', '\u{017E}', '\u{0178}',
    ];
    let mut out = String::with_capacity(bytes.len());
    for &b in bytes {
        if b < 0x80 {
            out.push(b as char);
        } else if b < 0xA0 {
            out.push(HIGH_80_9F[(b - 0x80) as usize]);
        } else {
            out.push(b as char);
        }
    }
    out
}

/// Computes a fast 64-bit FNV-1a hash over a sequence of `(slot_idx, path)`
/// entries to detect `PlaylistObj.tracks[0..40]` table changes.
pub fn hash_playlist_tracks<'a>(entries: impl Iterator<Item = (usize, &'a str)>) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut count = 0u64;
    for (idx, path) in entries {
        count += 1;
        h ^= idx as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
        for &b in path.as_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        h ^= 0xFF;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h ^ count.wrapping_mul(0x9e37_79b9_7f4a_7c15)
}

/// Qualifies a potentially relative Windows path against `cwd`.
pub fn qualify_with_cwd(path: &str, cwd: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let bytes = trimmed.as_bytes();
    let is_abs = (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
        || bytes.starts_with(b"\\\\")
        || bytes.starts_with(b"/");
    if is_abs || cwd.is_empty() {
        return trimmed.to_owned();
    }
    if cwd.ends_with('\\') || cwd.ends_with('/') {
        format!("{cwd}{trimmed}")
    } else {
        format!("{cwd}\\{trimmed}")
    }
}

/// Reads a NUL-terminated ANSI C string safely (bounded at 4096 bytes).
#[cfg(all(windows, target_arch = "x86"))]
pub unsafe fn read_cstr(ptr: *const u8) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    let mut len = 0usize;
    while len < 4096 {
        let b = unsafe { *ptr.add(len) };
        if b == 0 {
            break;
        }
        len += 1;
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
    Some(cp1252_to_utf8(slice))
}

#[cfg(all(windows, target_arch = "x86"))]
mod pe_client {
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::OnceLock;
    use std::time::Instant;

    use civ3_audio::wire::{
        append_request, encode_request, join_u64, project_shared_slot, shared_slot_byte_offset, Op,
        RequestHeader, Response, SharedAudioHeader, SharedAudioSlot, SHARED_AUDIO_MAGIC,
        SHARED_AUDIO_SLOTS, SHARED_AUDIO_TABLE_BYTES, SHARED_AUDIO_VERSION, SLOT_VALID,
    };
    use wine_unixlib::pe::UnixLib;

    use super::{cp1252_to_utf8, qualify_with_cwd};

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentDirectoryA(buf_len: u32, buf: *mut u8) -> u32;
    }

    pub fn current_win32_dir() -> String {
        let mut cwd_buf = [0u8; 520];
        let n = unsafe { GetCurrentDirectoryA((cwd_buf.len() - 1) as u32, cwd_buf.as_mut_ptr()) }
            as usize;
        if n == 0 || n >= cwd_buf.len() {
            return String::new();
        }
        cp1252_to_utf8(&cwd_buf[..n])
    }

    fn qualify_win32_path(path: &str) -> String {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return String::new();
        }
        let bytes = trimmed.as_bytes();
        let is_abs = (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
            || bytes.starts_with(b"\\\\")
            || bytes.starts_with(b"/");
        if is_abs {
            return trimmed.to_owned();
        }
        let cwd = current_win32_dir();
        qualify_with_cwd(trimmed, &cwd)
    }

    const SHARED_WORDS: usize = SHARED_AUDIO_TABLE_BYTES / 4;

    #[repr(C, align(64))]
    struct SharedAudioMem {
        words: [AtomicU32; SHARED_WORDS],
    }

    impl SharedAudioMem {
        fn new_leaked() -> &'static Self {
            let v: Vec<AtomicU32> = (0..SHARED_WORDS).map(|_| AtomicU32::new(0)).collect();
            let boxed_slice: Box<[AtomicU32]> = v.into_boxed_slice();
            let boxed_arr: Box<[AtomicU32; SHARED_WORDS]> =
                boxed_slice.try_into().ok().expect("exact SHARED_WORDS length");
            Box::leak(Box::new(Self { words: *boxed_arr }))
        }
    }

    static EPOCH: OnceLock<Instant> = OnceLock::new();
    static SHARED_MEM: OnceLock<&'static SharedAudioMem> = OnceLock::new();
    static LAST_GLOBAL_SEQ: AtomicU32 = AtomicU32::new(0);
    static NATIVE: OnceLock<Option<UnixLib>> = OnceLock::new();

    #[inline]
    fn guest_now_ms() -> u64 {
        EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64
    }

    #[inline]
    fn seq_max(a: u32, b: u32) -> u32 {
        if (a.wrapping_sub(b) as i32) >= 0 { a } else { b }
    }

    fn register_shared_table(lib: &UnixLib) {
        let mem = *SHARED_MEM.get_or_init(SharedAudioMem::new_leaked);
        let addr = (mem as *const SharedAudioMem as usize) as u32;
        let len = SHARED_AUDIO_TABLE_BYTES as u32;
        let now_ms = guest_now_ms();
        let hdr = RequestHeader::new(Op::RegisterSharedState, 0)
            .with_a(addr as i32)
            .with_b(len as i32);
        let mut req_bytes = Vec::with_capacity(std::mem::size_of::<RequestHeader>() + 8);
        append_request(hdr, &now_ms.to_le_bytes(), &mut req_bytes);
        let mut resp_bytes = [0u8; std::mem::size_of::<Response>()];
        let mut args = civ3r_native::AudioCall {
            req: wine_unixlib::pe::buffer(&req_bytes),
            resp: wine_unixlib::pe::buffer_mut(&mut resp_bytes),
            resp_len: 0,
            _pad: 0,
        };
        let _ = lib.call(civ3r_native::CALL_AUDIO, &mut args);
    }

    fn unixlib() -> Option<&'static UnixLib> {
        NATIVE
            .get_or_init(|| {
                let lib = UnixLib::load("civ3r_native.dll").ok()?;
                let mut limits = civ3r_native::Limits::default();
                if lib.call(civ3r_native::CALL_LIMITS, &mut limits) != 0 {
                    return None;
                }
                if (limits._pad & civ3r_native::LIMIT_AUDIO) == 0 {
                    return None;
                }
                register_shared_table(&lib);
                Some(lib)
            })
            .as_ref()
    }

    pub fn is_available() -> bool {
        unixlib().is_some()
    }

    fn raw_call(lib: &UnixLib, req_bytes: &[u8]) -> Result<(Response, u32), u32> {
        let mut resp_bytes = [0u8; std::mem::size_of::<Response>()];
        let mut args = civ3r_native::AudioCall {
            req: wine_unixlib::pe::buffer(req_bytes),
            resp: wine_unixlib::pe::buffer_mut(&mut resp_bytes),
            resp_len: 0,
            _pad: 0,
        };
        let status = lib.call(civ3r_native::CALL_AUDIO, &mut args);
        if status != 0 || (args.resp_len as usize) < std::mem::size_of::<Response>() {
            return Err(3);
        }
        Ok((*bytemuck::from_bytes::<Response>(&resp_bytes), args._pad))
    }

    const MAX_BATCH_OPS: usize = 16;
    const MAX_BATCH_BYTES: usize = 4096;

    struct BatchBuf {
        payload: Vec<u8>,
        frame: Vec<u8>,
        count: usize,
        has_global: bool,
        handles: [u32; MAX_BATCH_OPS],
        handle_count: usize,
    }

    impl BatchBuf {
        fn new() -> Self {
            Self {
                payload: Vec::with_capacity(512),
                frame: Vec::with_capacity(560),
                count: 0,
                has_global: false,
                handles: [0; MAX_BATCH_OPS],
                handle_count: 0,
            }
        }

        fn clear(&mut self) {
            self.payload.clear();
            self.count = 0;
            self.has_global = false;
            self.handle_count = 0;
        }

        fn affects_handle(&self, handle: u32) -> bool {
            if self.count == 0 {
                return false;
            }
            if self.has_global {
                return true;
            }
            self.handles[..self.handle_count].contains(&handle)
        }

        fn push(&mut self, hdr: RequestHeader, send_path: &str) {
            append_request(hdr, send_path.as_bytes(), &mut self.payload);
            if hdr.handle == 0 {
                self.has_global = true;
            } else if self.handle_count < MAX_BATCH_OPS {
                self.handles[self.handle_count] = hdr.handle;
                self.handle_count += 1;
            } else {
                self.has_global = true;
            }
            self.count += 1;
        }
    }

    thread_local! {
        static BATCH: RefCell<BatchBuf> = RefCell::new(BatchBuf::new());
    }

    fn normalize_path<'a>(hdr: RequestHeader, path: &'a str, owned: &'a mut String) -> &'a str {
        if !path.is_empty()
            && matches!(
                Op::from_u32(hdr.op),
                Some(Op::Load | Op::PlaylistQueueTrack | Op::WaveStartRecord)
            )
        {
            *owned = qualify_win32_path(path);
            owned.as_str()
        } else {
            path
        }
    }

    /// Queues a fire-and-forget command into the thread-local batch buffer so
    /// consecutive setters ride with the next action in a single `CALL_AUDIO`.
    pub fn queue_fire_and_forget(hdr: RequestHeader, path: &str) {
        let mut owned = String::new();
        let send_path = normalize_path(hdr, path, &mut owned);
        let need_flush = BATCH.with(|cell| {
            let mut b = cell.borrow_mut();
            b.push(hdr, send_path);
            b.count >= MAX_BATCH_OPS || b.payload.len() >= MAX_BATCH_BYTES
        });
        if need_flush {
            let _ = flush_batch();
        }
    }

    /// Flushes any buffered fire-and-forget commands in one `Op::Batch` call.
    pub fn flush_batch() -> Result<u32, u32> {
        let Some(lib) = unixlib() else {
            return Err(3);
        };
        BATCH.with(|cell| {
            let mut guard = cell.borrow_mut();
            let b = &mut *guard;
            if b.count == 0 {
                return Ok(0);
            }
            let was_global = b.has_global;
            b.frame.clear();
            append_request(
                RequestHeader::new(Op::Batch, 0).with_a(b.count as i32),
                &b.payload,
                &mut b.frame,
            );
            let res = raw_call(lib, &b.frame);
            b.clear();
            match res {
                Ok((_, seq)) => {
                    if was_global && seq != 0 {
                        record_global_seq(seq);
                    }
                    Ok(seq)
                }
                Err(e) => Err(e),
            }
        })
    }

    fn record_global_seq(seq: u32) {
        if seq == 0 {
            return;
        }
        let mut cur = LAST_GLOBAL_SEQ.load(Ordering::Relaxed);
        while (seq.wrapping_sub(cur) as i32) > 0 {
            match LAST_GLOBAL_SEQ.compare_exchange_weak(
                cur,
                seq,
                Ordering::Release,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
    }

    /// Appends `hdr` to any queued fire-and-forget commands and sends everything
    /// in a single `CALL_AUDIO` (`Op::Batch` when coalesced), returning
    /// `(Response, assigned_seq)`.
    pub fn call_tracked(hdr: RequestHeader, path: &str) -> Result<(Response, u32), u32> {
        let Some(lib) = unixlib() else {
            return Err(3);
        };
        let mut owned = String::new();
        let send_path = normalize_path(hdr, path, &mut owned);

        BATCH.with(|cell| {
            let mut guard = cell.borrow_mut();
            let b = &mut *guard;
            if b.count == 0 {
                b.frame.clear();
                encode_request(hdr, (!send_path.is_empty()).then_some(send_path), &mut b.frame);
                raw_call(lib, &b.frame)
            } else {
                let was_global = b.has_global || hdr.handle == 0;
                b.push(hdr, send_path);
                b.frame.clear();
                append_request(
                    RequestHeader::new(Op::Batch, 0).with_a(b.count as i32),
                    &b.payload,
                    &mut b.frame,
                );
                let res = raw_call(lib, &b.frame);
                b.clear();
                if let Ok((_, seq)) = &res {
                    if was_global && *seq != 0 {
                        record_global_seq(*seq);
                    }
                }
                res
            }
        })
    }

    pub fn call(hdr: RequestHeader, path: &str) -> Result<Response, u32> {
        call_tracked(hdr, path).map(|(r, _)| r)
    }

    pub fn call_global(hdr: RequestHeader, path: &str) -> Result<Response, u32> {
        let (r, seq) = call_tracked(hdr, path)?;
        record_global_seq(seq);
        Ok(r)
    }

    fn read_shared_header(mem: &SharedAudioMem) -> SharedAudioHeader {
        let mut raw = [0u8; std::mem::size_of::<SharedAudioHeader>()];
        for (i, chunk) in raw.chunks_exact_mut(4).enumerate() {
            chunk.copy_from_slice(&mem.words[i].load(Ordering::Acquire).to_le_bytes());
        }
        *bytemuck::from_bytes(&raw)
    }

    /// Lock-free zero-syscall read of `handle`'s status from the guest/native
    /// `SharedAudioMem` table. Returns `None` if a recent command is still in
    /// flight or the slot is mid-write (caller falls back to `CALL_AUDIO`).
    fn query_state_shared(handle: u32, min_seq: u32) -> Option<Response> {
        if handle == 0 || (handle as usize) >= SHARED_AUDIO_SLOTS {
            return None;
        }
        let mem = *SHARED_MEM.get()?;
        let hdr = read_shared_header(mem);
        if hdr.magic != SHARED_AUDIO_MAGIC || hdr.version != SHARED_AUDIO_VERSION || hdr.epoch == 0 {
            return None;
        }
        let needed = seq_max(min_seq, LAST_GLOBAL_SEQ.load(Ordering::Acquire));
        if needed != 0 && (hdr.applied_seq.wrapping_sub(needed) as i32) < 0 {
            return None;
        }

        let off_words = shared_slot_byte_offset(handle as usize) / 4;
        const SLOT_WORDS: usize = std::mem::size_of::<SharedAudioSlot>() / 4;
        for _ in 0..2 {
            let seq1 = mem.words[off_words].load(Ordering::Acquire);
            if (seq1 & 1) != 0 {
                continue;
            }
            let mut raw = [0u8; std::mem::size_of::<SharedAudioSlot>()];
            raw[0..4].copy_from_slice(&seq1.to_le_bytes());
            for i in 1..SLOT_WORDS {
                raw[i * 4..(i + 1) * 4]
                    .copy_from_slice(&mem.words[off_words + i].load(Ordering::Relaxed).to_le_bytes());
            }
            std::sync::atomic::fence(Ordering::Acquire);
            let seq2 = mem.words[off_words].load(Ordering::Acquire);
            if seq1 != seq2 {
                continue;
            }
            let slot: SharedAudioSlot = *bytemuck::from_bytes(&raw);
            if slot.epoch != hdr.epoch {
                return Some(Response::default());
            }
            if slot.handle != handle || (slot.flags & SLOT_VALID) == 0 {
                return None;
            }
            let global_paused = hdr.global_paused != 0;
            let global_paused_at_ms = join_u64(hdr.global_paused_at_ms_lo, hdr.global_paused_at_ms_hi);
            return Some(project_shared_slot(&slot, guest_now_ms(), global_paused, global_paused_at_ms));
        }
        None
    }

    /// Wait-free `QueryState`: answers directly from shared guest RAM with zero
    /// syscalls whenever no local batch is pending for `handle` and the native
    /// audio thread has absorbed `min_seq`; otherwise falls back to `CALL_AUDIO`.
    pub fn query_state(handle: u32, min_seq: u32) -> Result<Response, u32> {
        let mut effective_min = min_seq;
        let must_flush = BATCH.with(|cell| cell.borrow().affects_handle(handle));
        if must_flush {
            if let Ok(seq) = flush_batch() {
                if seq != 0 {
                    effective_min = seq_max(effective_min, seq);
                }
            }
        }
        if let Some(resp) = query_state_shared(handle, effective_min) {
            return Ok(resp);
        }
        call(RequestHeader::new(Op::QueryState, handle), "")
    }
}

#[cfg(all(windows, target_arch = "x86"))]
pub use pe_client::{
    call, call_global, call_tracked, current_win32_dir, is_available, query_state,
    queue_fire_and_forget,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cp1252_preserves_ascii_and_accents() {
        assert_eq!(cp1252_to_utf8(b"Sounds\\Button.wav"), "Sounds\\Button.wav");
        // Windows-1252: 0xE9 = 'é', 0xFC = 'ü', 0x80 = '€'
        assert_eq!(cp1252_to_utf8(&[0x63, 0x61, 0x66, 0xE9, 0x20, 0xFC, 0x80]), "café ü€");
    }

    #[test]
    fn playlist_track_hash_detects_modifications_and_order() {
        let h1 = hash_playlist_tracks([(0, "a.mp3"), (1, "b.mp3")].into_iter());
        let h2 = hash_playlist_tracks([(0, "a.mp3"), (1, "b.mp3")].into_iter());
        let h3 = hash_playlist_tracks([(0, "b.mp3"), (1, "a.mp3")].into_iter());
        let h4 = hash_playlist_tracks([(0, "a.mp3")].into_iter());
        assert_eq!(h1, h2);
        assert_ne!(h1, h3);
        assert_ne!(h1, h4);
    }

    #[test]
    fn qualify_with_cwd_preserves_abs_and_joins_relative() {
        assert_eq!(qualify_with_cwd(r"C:\Civ3\a.mp3", r"C:\Other"), r"C:\Civ3\a.mp3");
        assert_eq!(
            qualify_with_cwd(r"Sounds\Menu1.mp3", r"C:\Civ3\Conquests"),
            r"C:\Civ3\Conquests\Sounds\Menu1.mp3"
        );
        assert_eq!(
            qualify_with_cwd(r"Sounds\Menu1.mp3", r"C:\Civ3\Conquests\"),
            r"C:\Civ3\Conquests\Sounds\Menu1.mp3"
        );
    }
}
