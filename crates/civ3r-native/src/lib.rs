//! The native side of the renderer inside a Wine program: the unixlib of
//! the builtin DLL `civ3r_native.dll` (on Windows under the WoW64 port an
//! x64 Windows DLL, see docs/wow64-windows.md). The game-side driver (a 32-bit
//! Windows DLL in the same process) sends render assets and scenes and
//! collects input through `__wine_unix_call`; this side runs the tile
//! viewer natively: on Linux (Wayland, Vulkan) on a thread of its own, on
//! macOS (AppKit, Metal) on the process's main thread, in the
//! `NSApplication` Wine's Mac driver runs there (the game's threads are
//! Wine's, never the main one), on Windows on a thread of its own with its
//! own window. Everything else is the same on all.
//!
//! Calls (argument structs are plain data, see [`Assets`], [`Publish`],
//! [`TakeInput`]):
//! 0. assets: compile a render description; starts the viewer on first use
//! 1. publish: a batch of scene updates (`scene::wire`)
//! 2. input: take the viewer's queued input (`scene::wire`), waiting for
//!    some if asked to ([`LIMIT_INPUT_WAIT`])
//! 3. log: take this side's log lines (`log_lines`), for the driver's log
//! 4. status: the latest art generation the viewer has been given
//! 5. limits: the renderer's limits ([`Limits`]), e.g. for the driver's
//!    compile of the same description
//! 6. uploaded: the latest generation committed to the drawable GPU atlas

use wine_unixlib::Buffer32;

pub mod log_lines;

#[cfg(not(target_arch = "x86"))]
mod art_queue;

#[cfg(not(target_arch = "x86"))]
mod art_priority;

/// Call 0. `data`: `scene::wire::encode_assets`; `flags` bit 0: fullscreen.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Assets {
    pub data: Buffer32,
    pub flags: u32,
    pub _pad: u32,
}

/// Call 1. `scene`: a batch of updates, `scene::wire::encode_updates`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Publish {
    pub scene: Buffer32,
}

/// Call 2. Writes `scene::wire::encode_input` into `out`; `len` is the
/// size written (or needed, with `STATUS_BUFFER_TOO_SMALL`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
pub struct TakeInput {
    pub out: Buffer32,
    pub len: u32,
    /// Input: with none queued, how many milliseconds to wait for some
    /// (at most a second; [`LIMIT_INPUT_WAIT`]). 0 for the log.
    pub _pad: u32,
}

/// Call 3. Writes `log_lines::encode` of the lines logged since the last
/// call into `out`, like [`TakeInput`].
pub type TakeLog = TakeInput;

/// Call 4. `generation`: the latest art generation compiled and given to
/// the viewer (whole or grown, `scene::wire::Assets::generation`), or
/// superseded; never one that failed to compile. This is CPU completion only; [`CALL_UPLOADED`]
/// separately reports generations committed to the drawable GPU atlas.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
pub struct ArtStatus {
    pub generation_lo: u32,
    pub generation_hi: u32,
}

/// Call 5. Fills in the limits of the GPU the viewer draws with.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Limits {
    /// The largest texture side: the atlas pages' limit
    /// (`render_desc::page_size`).
    pub max_texture: u32,
    /// Optional protocol capabilities. Older libraries leave this zero.
    pub _pad: u32,
}

/// Call numbers.
pub const CALL_ASSETS: u32 = 0;
pub const CALL_PUBLISH: u32 = 1;
pub const CALL_INPUT: u32 = 2;
pub const CALL_LOG: u32 = 3;
pub const CALL_STATUS: u32 = 4;
pub const CALL_LIMITS: u32 = 5;
/// Call 6. Returns [`ArtStatus`] for drawable GPU art, rather than CPU
/// compilation. Optional preloading waits for this acknowledgment.
pub const CALL_UPLOADED: u32 = 6;
/// [`Limits::_pad`] advertises that [`CALL_UPLOADED`] exists. Check this
/// before dispatching the extra call against an older native library.
pub const LIMIT_UPLOADED: u32 = 1;
/// [`Limits::_pad`] advertises that [`CALL_INPUT`] waits for input as long
/// as [`TakeInput::_pad`] asks (older libraries return at once).
pub const LIMIT_INPUT_WAIT: u32 = 2;
/// Call 7. A batch of updates ([`Publish`]) handed to the viewer at once,
/// whether or not it took the last published batch: what must not wait for
/// the publisher (a unit's walk, `scene::Update::Walk`), from any thread.
pub const CALL_PUSH: u32 = 7;
/// [`Limits::_pad`] advertises that [`CALL_PUSH`] exists.
pub const LIMIT_PUSH: u32 = 4;

/// Lookup in the immutable source data the native asset loader decoded.
pub const CALL_SOURCE_SAMPLE:u32=8;
pub const LIMIT_SOURCE_SAMPLE:u32=8;
#[repr(C)]
#[derive(Copy,Clone,Debug,Default,bytemuck::Pod,bytemuck::Zeroable)]
pub struct SourceSample {
    pub path:Buffer32,
    pub recolor:Buffer32,
    pub frame:u32,
    pub x:i32,
    pub y:i32,
    /// 0 unavailable, 1 sample, 2 outside the decoded source.
    pub available:u32,
    /// Index in the high byte, RGB in the low three bytes.
    pub sample:u32,
}

/// Call 9. Native audio engine RPC (`civ3_audio::wire`).
pub const CALL_AUDIO: u32 = 9;
/// [`Limits::_pad`] advertises that [`CALL_AUDIO`] exists.
pub const LIMIT_AUDIO: u32 = 16;

/// Call 10. Native Steamworks RPC (`civ3_steam::wire`).
pub const CALL_STEAM: u32 = 10;
/// [`Limits::_pad`] advertises that [`CALL_STEAM`] exists.
pub const LIMIT_STEAM: u32 = 32;

/// Call 11. Takes the next compact zero-pixel compiled/growth table blob
/// (`render_desc::cache::{encode_compiled_tables, encode_growth_tables}`)
/// produced by the native art thread so the 32-bit guest skips duplicate
/// compilation.
pub const CALL_TAKE_TABLES: u32 = 11;
/// [`Limits::_pad`] advertises that [`CALL_TAKE_TABLES`] exists.
pub const LIMIT_TAKE_TABLES: u32 = 64;

/// Call 12. Publishes a scene batch (or probes busy/status when
/// `scene.len == 0`) and piggybacks viewer queue depth, art status,
/// uploaded generation, and ready-tables/log flags on the return path.
pub const CALL_PUBLISH_STATUS: u32 = 12;
/// [`Limits::_pad`] advertises [`CALL_PUBLISH_STATUS`] and piggybacked
/// status flags in [`TakeInput::_pad`] on [`CALL_INPUT`] return.
pub const LIMIT_PUBLISH_STATUS: u32 = 128;

/// Piggyback status bits returned in [`PublishStatus::flags`] and in
/// [`TakeInput::_pad`] on [`CALL_INPUT`] return when [`LIMIT_PUBLISH_STATUS`]
/// is supported.
pub const PIGGYBACK_TABLES_READY: u32 = 1;
pub const PIGGYBACK_BUSY: u32 = 2;
pub const PIGGYBACK_HAS_LOG: u32 = 4;

/// Call 12. Publishes `scene` (when `scene.len > 0`) or runs a lightweight
/// status/busy probe (when `scene.len == 0`), always filling the piggybacked
/// status fields on return.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
pub struct PublishStatus {
    pub scene: Buffer32,
    pub in_flight: u32,
    pub flags: u32,
    pub art_status_lo: u32,
    pub art_status_hi: u32,
    pub uploaded_lo: u32,
    pub uploaded_hi: u32,
}

/// [`TakeTables::kind`] values.
pub const TAKE_TABLES_NONE: u32 = 0;
pub const TAKE_TABLES_WHOLE: u32 = 1;
pub const TAKE_TABLES_GROWTH: u32 = 2;
pub const TAKE_TABLES_FAILED: u32 = 3;

/// Call 11. Reads the next ready encoded table blob into `out`.
/// `STATUS_BUFFER_TOO_SMALL` sets `len` to the required byte count without
/// consuming the entry. `kind == TAKE_TABLES_NONE` (`0`) when none is ready;
/// `kind == TAKE_TABLES_FAILED` (`3`) reports a failed or superseded
/// generation with `len == 0`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
pub struct TakeTables {
    pub generation_lo: u32,
    pub generation_hi: u32,
    pub kind: u32,
    pub len: u32,
    pub out: Buffer32,
}

/// Call 9 / Call 10. Sends one encoded request buffer and receives one encoded
/// response buffer (`STATUS_BUFFER_TOO_SMALL` sets `resp_len` to required size).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
pub struct AudioCall {
    pub req: Buffer32,
    pub resp: Buffer32,
    pub resp_len: u32,
    pub _pad: u32,
}

pub type SteamCall = AudioCall;


#[cfg(not(target_arch = "x86"))]
mod unix_side {
    #[cfg(unix)]
    use std::ffi::OsStr;
    #[cfg(unix)]
    use std::path::Path;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};
    use std::sync::{Arc, LazyLock, OnceLock};

    use civ3_assets::GameFiles;
    use handoff::{Latest, Mailbox};
    use civ3_assets::loader::Civ3Loader;
    use scene::Driver;
    use wine_unixlib::{STATUS_BUFFER_TOO_SMALL, STATUS_DEVICE_BUSY, STATUS_INVALID_PARAMETER, STATUS_SUCCESS, STATUS_UNSUCCESSFUL, Status};

    use super::art_queue::ArtQueue;
    use super::*;

    const ATLAS_CACHE_MAX_FILES: usize = 8;
    const MAX_STEAM_RESP_BYTES: usize = 4 * 1024 * 1024;
    const MAX_TABLE_QUEUE_ENTRIES: usize = 32;
    /// Maximum retained capacity for thread-local `SCENE_WIRE_BUF` after an
    /// unusually large scene transfer so transient spikes do not pin excess
    /// memory while steady-state publishes stay allocation-free.
    const SCENE_WIRE_BUF_MAX_RETAINED_CAP: usize = 16 * 1024 * 1024;
    /// Minimum interval between repeated scene-transfer read warnings.
    const SCENE_TRANSFER_WARN_INTERVAL_MS: u64 = 5_000;

    /// Lock-free millisecond rate limiter for warning logs on hot transfer paths.
    struct RateLimiter {
        epoch: OnceLock<std::time::Instant>,
        last_ms: AtomicU64,
        suppressed: AtomicU64,
    }

    impl RateLimiter {
        const fn new() -> Self {
            Self {
                epoch: OnceLock::new(),
                last_ms: AtomicU64::new(0),
                suppressed: AtomicU64::new(0),
            }
        }

        /// Returns `Some(suppressed)` when at least `interval_ms` has elapsed
        /// since the previous allowed event (or on the first call); otherwise
        /// counts the suppressed occurrence and returns `None`.
        fn check(&self, interval_ms: u64) -> Option<u64> {
            let now_ms = self
                .epoch
                .get_or_init(std::time::Instant::now)
                .elapsed()
                .as_millis()
                .min(u64::MAX as u128 - 1) as u64
                + 1;
            loop {
                let prev = self.last_ms.load(Ordering::Relaxed);
                if prev != 0 && now_ms.saturating_sub(prev) < interval_ms {
                    self.suppressed.fetch_add(1, Ordering::Relaxed);
                    return None;
                }
                if self
                    .last_ms
                    .compare_exchange_weak(prev, now_ms, Ordering::Relaxed, Ordering::Relaxed)
                    .is_ok()
                {
                    return Some(self.suppressed.swap(0, Ordering::Relaxed));
                }
            }
        }
    }

    static PUBLISH_READ_WARN: RateLimiter = RateLimiter::new();
    static PUSH_READ_WARN: RateLimiter = RateLimiter::new();

    #[derive(Clone)]
    struct TableEntry {
        generation: u64,
        kind: u32,
        bytes: Arc<Vec<u8>>,
    }

    /// Bounded lock-free queue of compact encoded table blobs handed from the
    /// native art thread to the 32-bit guest via [`CALL_TAKE_TABLES`].
    /// A newer whole generation prunes all older entries so superseded tables
    /// are dropped cleanly. Tracks ready count and monotonic epoch atomically
    /// so [`CALL_PUBLISH_STATUS`] and [`CALL_INPUT`] can piggyback wakeup
    /// notifications without polling [`CALL_TAKE_TABLES`] every 2 ms.
    struct TableQueue {
        queue: Latest<std::collections::VecDeque<TableEntry>>,
        ready: AtomicU32,
        epoch: AtomicU64,
    }

    impl TableQueue {
        const fn new() -> Self {
            Self {
                queue: Latest::new(),
                ready: AtomicU32::new(0),
                epoch: AtomicU64::new(0),
            }
        }

        fn has_ready(&self) -> bool {
            self.ready.load(Ordering::Acquire) > 0
        }

        fn epoch(&self) -> u64 {
            self.epoch.load(Ordering::Acquire)
        }

        fn push(&self, generation: u64, kind: u32, bytes: Vec<u8>) {
            let entry = TableEntry { generation, kind, bytes: Arc::new(bytes) };
            let mut new_len = 0usize;
            self.queue.update(|old| {
                let mut q = old.cloned().unwrap_or_default();
                if kind == TAKE_TABLES_WHOLE {
                    q.retain(|e| e.generation > generation);
                } else if q.iter().any(|e| e.kind == TAKE_TABLES_WHOLE && e.generation > generation) {
                    new_len = q.len();
                    return Some(q);
                }
                q.retain(|e| e.generation != generation);
                q.push_back(entry.clone());
                while q.len() > MAX_TABLE_QUEUE_ENTRIES {
                    // Preserve the latest whole entry if present while bounding growths.
                    if q.front().is_some_and(|e| e.kind == TAKE_TABLES_WHOLE) && q.len() > 1 {
                        q.remove(1);
                    } else {
                        q.pop_front();
                    }
                }
                new_len = q.len();
                Some(q)
            });
            self.ready.store(new_len as u32, Ordering::Release);
            self.epoch.fetch_add(1, Ordering::Release);
        }

        fn take(
            &self,
            out_cap: usize,
            write_out: impl FnOnce(&[u8]) -> Result<(), ()>,
        ) -> (Status, u64, u32, u32) {
            let front = match self.queue.load() {
                Some(q) => q.front().cloned(),
                None => None,
            };
            let Some(entry) = front else {
                self.ready.store(0, Ordering::Release);
                return (STATUS_SUCCESS, 0, TAKE_TABLES_NONE, 0);
            };
            let len = entry.bytes.len() as u32;
            if entry.bytes.len() > out_cap {
                return (STATUS_BUFFER_TOO_SMALL, entry.generation, entry.kind, len);
            }
            if !entry.bytes.is_empty() && write_out(&entry.bytes).is_err() {
                return (STATUS_INVALID_PARAMETER, 0, TAKE_TABLES_NONE, 0);
            }
            let consumed = entry.generation;
            let mut remaining = 0usize;
            self.queue.update(|old| {
                let mut q = old.cloned().unwrap_or_default();
                if let Some(pos) = q.iter().position(|e| e.generation == consumed) {
                    q.remove(pos);
                }
                remaining = q.len();
                Some(q)
            });
            self.ready.store(remaining as u32, Ordering::Release);
            (STATUS_SUCCESS, entry.generation, entry.kind, len)
        }
    }

    static TABLES_QUEUE: TableQueue = TableQueue::new();
    /// Number of art compile/growth jobs currently queued or executing on the
    /// native art thread (used by `input()` to wake promptly when tables land).
    static ART_IN_FLIGHT: AtomicU32 = AtomicU32::new(0);
    /// Last `TABLES_QUEUE.epoch()` already notified via an immediate `CALL_INPUT`
    /// return so `civ3r-input` wakes once per newly pushed table without spinning.
    static LAST_NOTIFIED_TABLES_EPOCH: AtomicU64 = AtomicU64::new(0);

    pub fn take_tables(args: &mut TakeTables) -> Status {
        let out_buf = args.out;
        let out_cap = out_buf.len as usize;
        let (status, generation, kind, len) = TABLES_QUEUE.take(out_cap, |bytes| {
            wine_unixlib::unix::write(out_buf, bytes).map_err(|_| ())
        });
        args.generation_lo = generation as u32;
        args.generation_hi = (generation >> 32) as u32;
        args.kind = kind;
        args.len = len;
        status
    }

    /// Lock-free retryable one-time initializer (unlike `std::sync::Once`,
    /// a transient `Err` resets to unstarted so a later call can retry, and
    /// concurrent callers serialize on the state byte instead of racing).
    struct InitLatch(AtomicU8);

    impl InitLatch {
        const UNSTARTED: u8 = 0;
        const STARTING: u8 = 1;
        const READY: u8 = 2;

        const fn new() -> Self {
            Self(AtomicU8::new(Self::UNSTARTED))
        }

        fn ensure<E>(&self, init: impl FnOnce() -> Result<(), E>) -> Result<(), E> {
            let mut init = Some(init);
            loop {
                match self.0.load(Ordering::Acquire) {
                    Self::READY => return Ok(()),
                    Self::UNSTARTED => {
                        if self
                            .0
                            .compare_exchange(
                                Self::UNSTARTED,
                                Self::STARTING,
                                Ordering::AcqRel,
                                Ordering::Acquire,
                            )
                            .is_ok()
                        {
                            let f = init.take().expect("init runs at most once per call");
                            match f() {
                                Ok(()) => {
                                    self.0.store(Self::READY, Ordering::Release);
                                    return Ok(());
                                }
                                Err(e) => {
                                    self.0.store(Self::UNSTARTED, Ordering::Release);
                                    return Err(e);
                                }
                            }
                        }
                    }
                    _ => std::thread::yield_now(),
                }
            }
        }
    }

    struct Viewer {
        driver: Driver,
        assets: tile_viewer::Assets,
    }

    /// Set once the viewer runs. Everything in it is shared without locks
    /// (the driver's channels and counters, the art's hand-off).
    static VIEWER: OnceLock<Viewer> = OnceLock::new();
    static VIEWER_INIT: InitLatch = InitLatch::new();

    /// Input taken but not yet delivered (the caller's buffer was too
    /// small); each call takes it whole (see [`take_all`]).
    static INPUT_PENDING: Latest<Vec<scene::Input>> = Latest::new();

    thread_local! {
        /// The publish calls' profile, if kept (made at the first call).
        /// lock-free: per calling thread, which is the game's publisher.
        static PROFILE: std::cell::RefCell<Option<Option<tile_viewer::profile::Profile>>> = const { std::cell::RefCell::new(None) };
    }

    /// Lines for the driver's log (`CALL_LOG`), sent from any thread and
    /// folded by `take_log` (`log_lines::LogQueue`, at most `LOG_CAP`
    /// lines). Beyond `LOG_RAW_CAP` unread lines the oldest are dropped
    /// and counted in `LOG_DROPPED`.
    static FOR_DRIVER: LazyLock<Mailbox<crate::log_lines::LogLine>> = LazyLock::new(Mailbox::new);
    static LOG_DROPPED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    const LOG_CAP: usize = 1000;
    const LOG_RAW_CAP: usize = 10 * LOG_CAP;

    /// Everything in `slot`, which is then empty: a concurrent caller
    /// finds nothing there rather than waiting.
    fn take_all<T: Clone>(slot: &Latest<Vec<T>>) -> Vec<T> {
        slot.take().map(Arc::unwrap_or_clone).unwrap_or_default()
    }

    /// Puts what `take_all` gave back, before anything put back meanwhile.
    fn put_back<T: Clone>(slot: &Latest<Vec<T>>, mine: Vec<T>) {
        if !mine.is_empty() {
            slot.update(|now| Some(mine.iter().chain(now.into_iter().flatten()).cloned().collect()));
        }
    }

    #[cfg(test)]
    #[test]
    fn undelivered_items_are_put_back_in_order_and_never_lost() {
        let slot = Latest::new();
        put_back(&slot, vec![1, 2]);
        let mine = take_all(&slot);
        // Another caller took and returned newer items meanwhile.
        assert!(take_all(&slot).is_empty());
        put_back(&slot, vec![3]);
        put_back(&slot, mine);
        assert_eq!(take_all(&slot), [1, 2, 3]);
        assert!(take_all(&slot).is_empty());
    }

    /// Logs to standard error (`RUST_LOG`, default `info`) and, from `info`
    /// up, for the driver's log.
    struct Logger(env_logger::Logger);

    /// Maximum byte length of a single log message forwarded to the driver
    /// (`FOR_DRIVER`), preventing unbounded copies of huge formatted lines.
    const MAX_LOG_MESSAGE_BYTES: usize = 4096;

    fn truncate_log_message(message: String) -> String {
        if message.len() <= MAX_LOG_MESSAGE_BYTES {
            return message;
        }
        let mut cut = MAX_LOG_MESSAGE_BYTES;
        while cut > 0 && !message.is_char_boundary(cut) {
            cut -= 1;
        }
        let mut out = String::with_capacity(cut + 14);
        out.push_str(&message[..cut]);
        out.push_str("...[truncated]");
        out
    }

    impl log::Log for Logger {
        fn enabled(&self, metadata: &log::Metadata) -> bool {
            self.0.enabled(metadata) || metadata.level() <= log::Level::Info
        }

        fn log(&self, record: &log::Record) {
            if self.0.matches(record) {
                self.0.log(record);
            }
            if record.level() <= log::Level::Info {
                let line = crate::log_lines::LogLine {
                    level: record.level(),
                    target: record.target().to_owned(),
                    message: truncate_log_message(record.args().to_string()),
                };
                while FOR_DRIVER.len() >= LOG_RAW_CAP && FOR_DRIVER.try_recv().is_some() {
                    LOG_DROPPED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                FOR_DRIVER.send(line);
            }
        }

        fn flush(&self) {
            self.0.flush();
        }
    }

    fn log_init() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            let inner = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).build();
            let max = inner.filter().max(log::LevelFilter::Info);
            if log::set_boxed_logger(Box::new(Logger(inner))).is_ok() {
                log::set_max_level(max);
            }
        });
    }

    /// Resolves `tail` (slash-separated components) under `base`, matching
    /// each component case-insensitively on case-sensitive Unix filesystems
    /// when the exact component name does not exist.
    #[cfg(unix)]
    fn resolve_ci_path(base: &Path, tail: &str) -> PathBuf {
        let mut cur = std::fs::canonicalize(base).unwrap_or_else(|_| base.to_path_buf());
        for part in tail.split('/').filter(|p| !p.is_empty()) {
            if part == "." {
                continue;
            }
            if part == ".." {
                cur.push("..");
                continue;
            }
            let exact = cur.join(part);
            if exact.exists() {
                cur = exact;
                continue;
            }
            let mut matched = None;
            if let Ok(entries) = std::fs::read_dir(&cur) {
                let lower = part.to_lowercase();
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    if let Some(s) = name.to_str() {
                        if s.eq_ignore_ascii_case(part) || s.to_lowercase() == lower {
                            matched = Some(entry.path());
                            break;
                        }
                    }
                }
            }
            cur = matched.unwrap_or(exact);
        }
        std::fs::canonicalize(&cur).unwrap_or(cur)
    }

    /// A Windows path of the Wine prefix as a Unix path (`C:\x` →
    /// `$WINEPREFIX/dosdevices/c:/x`), ignoring empty `WINEPREFIX=""` and
    /// matching components case-insensitively on Linux.
    #[cfg(unix)]
    fn unix_path_with(windows: &str, wineprefix: Option<&OsStr>, home: Option<&OsStr>) -> PathBuf {
        let prefix = wineprefix
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.filter(|v| !v.is_empty()).map(|h| Path::new(h).join(".wine")))
            .unwrap_or_default();
        let w = windows.replace('\\', "/");
        match w.split_once(':') {
            Some((drive, rest)) if drive.len() == 1 && drive.bytes().all(|b| b.is_ascii_alphabetic()) => {
                let drive_root = prefix.join("dosdevices").join(format!("{}:", drive.to_ascii_lowercase()));
                resolve_ci_path(&drive_root, rest.trim_start_matches('/'))
            }
            _ if w.starts_with('/') => resolve_ci_path(Path::new("/"), w.trim_start_matches('/')),
            _ => PathBuf::from(w),
        }
    }

    #[cfg(unix)]
    fn unix_path(windows: &str) -> PathBuf {
        unix_path_with(
            windows,
            std::env::var_os("WINEPREFIX").as_deref(),
            std::env::var_os("HOME").as_deref(),
        )
    }

    /// On a Windows host the game's paths are the host's.
    #[cfg(windows)]
    fn unix_path(windows: &str) -> PathBuf {
        PathBuf::from(windows)
    }

    /// The art compiled so far, to be grown (`render_desc::Growing`): its
    /// tables (the pixels go to the viewer), its cache-writer epoch, and how
    /// it grows. Owned by the art thread.
    type Art = (render_desc::Compiled, u64, civ3_ui::cache_writer::ArtGrowing);

    /// Immutable base snapshot whose pages (`0..base_pages` / `0..base_index_pages`)
    /// stay resident on the GPU across differential overlay scenario switches.
    struct ResidentBase {
        generation: u64,
        page_size: u32,
        tables: render_desc::Compiled,
        growing: render_desc::Growing,
    }

    enum WholeOutcome {
        Whole {
            compiled: render_desc::Compiled,
            growing: render_desc::Growing,
            pending: Option<PendingWholeWrite>,
        },
        Overlay {
            overlay: render_desc::CompiledOverlay,
            growing: render_desc::Growing,
        },
    }

    fn capped_overlay_threads(available: usize) -> usize {
        available.saturating_sub(2).max(1)
    }

    fn overlay_threads() -> usize {
        std::thread::available_parallelism().map_or(1, |n| capped_overlay_threads(n.get()))
    }

    /// Persistent [`Civ3Loader`] kept on the art thread across jobs with matching roots.
    type LoaderCache = Option<(Vec<PathBuf>, Civ3Loader)>;

    fn loader_for<'a>(cache: &'a mut LoaderCache, roots: &[PathBuf]) -> &'a Civ3Loader {
        if cache.as_ref().is_none_or(|(cached, _)| cached.as_slice() != roots) {
            *cache = Some((roots.to_vec(), Civ3Loader::new(GameFiles::with_roots(roots.to_vec()))));
        }
        &cache.as_ref().expect("populated above").1
    }

    struct PendingWholeWrite {
        dir: PathBuf,
        path: PathBuf,
        key_u64: u64,
        paths: Vec<PathBuf>,
    }

    struct PendingGrowthWrite {
        dir: PathBuf,
        path: PathBuf,
        key_u64: u64,
        paths: Vec<PathBuf>,
        delta: render_desc::cache::GrowingDelta,
    }

    fn cache_writer_init() {
        wine_unixlib::unix::block_native_signals();
        crate::art_priority::set_background(true);
    }

    /// An art compile that failed: its message, and the render error it is
    /// (`render_desc::DescError::render_error`: kind, class of what failed).
    struct Failed(String, render_errors::Kind, String);

    impl From<render_desc::DescError> for Failed {
        fn from(e: render_desc::DescError) -> Self {
            let (kind, class) = e.render_error();
            Failed(e.to_string(), kind, class)
        }
    }

    impl std::fmt::Display for Failed {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(&self.0)
        }
    }

    /// The context of art `a`'s errors: what it is for (the screen it was
    /// asked for on), and the class of what failed.
    fn art_context(a: &scene::wire::Assets, class: &str) -> String {
        format!("{}; {class}", if a.context.is_empty() { "art" } else { &a.context })
    }

    const GROWTH_CACHE_MAX_FILES: usize = 64;

    fn compile_with_loader_async(
        a: &scene::wire::Assets,
        loader: &Civ3Loader,
        max_page: u32,
        cache_dir: Option<PathBuf>,
        stop: &(dyn Fn() -> bool + Sync),
    ) -> Result<(render_desc::Compiled, render_desc::Growing, bool, Option<PendingWholeWrite>), Failed> {
        let stop_loader = render_desc::StopWhen::new(loader.clone(), stop);
        let cache_target = cache_dir.map(|dir| {
            let key_hex = civ3_ui::viewer::atlas_base_cache_key(&a.description, loader.files.roots(), max_page);
            let key_u64 = civ3_ui::viewer::atlas_cache_u64(&key_hex);
            let path = dir.join(format!("{key_hex}.rdcache"));
            (dir, path, key_u64)
        });

        if let Some((_, ref cache_path, key_u64)) = cache_target {
            if let Some((compiled, growing)) = render_desc::cache::read_cache_stamped(
                cache_path,
                key_u64,
                &stop_loader,
                civ3_ui::viewer::validate_file_stamps,
            ) {
                if stop() {
                    return Err(Failed(
                        render_desc::CANCELLED.to_owned(),
                        render_errors::Kind::ArtHandOver,
                        "cancelled".into(),
                    ));
                }
                return Ok((compiled, growing, true, None));
            }
        }

        let desc = render_desc::Description::parse(&a.description)?;
        let (compiled, growing) = desc.compile_growing_parallel(&stop_loader, max_page, true)?;
        let pending = (!stop())
            .then(|| {
                cache_target.and_then(|(dir, path, key_u64)| {
                    civ3_assets::loader::collect_description_files(&desc, &loader.files)
                        .map(|paths| PendingWholeWrite { dir, path, key_u64, paths })
                })
            })
            .flatten();
        Ok((compiled, growing, false, pending))
    }

    #[cfg_attr(not(test), allow(dead_code))]
    fn compile_with_cache_dir(
        a: &scene::wire::Assets,
        roots: Vec<PathBuf>,
        max_page: u32,
        cache_dir: Option<PathBuf>,
        stop: &(dyn Fn() -> bool + Sync),
    ) -> Result<(render_desc::Compiled, render_desc::Growing, bool), Failed> {
        let loader = Civ3Loader::new(GameFiles::with_roots(roots));
        let (compiled, growing, from_cache, pending) =
            compile_with_loader_async(a, &loader, max_page, cache_dir, stop)?;
        if let Some(p) = pending {
            let stamps = civ3_ui::viewer::collect_file_stamps(&p.paths);
            if let Err(e) = render_desc::cache::write_cache_stamped(
                &p.path,
                p.key_u64,
                &stamps,
                &compiled,
                &growing,
            ) {
                log::warn!("civ3r-native: writing atlas cache {}: {e}", p.path.display());
            } else {
                civ3_ui::viewer::prune_atlas_cache(&p.dir, ATLAS_CACHE_MAX_FILES);
            }
        }
        Ok((compiled, growing, from_cache))
    }

    /// The art of `a` (a whole description) compiled or differentially compiled
    /// against `resident_base` when the GPU already holds that immutable base.
    fn compile_whole_or_overlay(
        a: &scene::wire::Assets,
        stop: &(dyn Fn() -> bool + Sync),
        loader_cache: &mut LoaderCache,
        resident_base: Option<&ResidentBase>,
        gpu_uploaded: u64,
    ) -> Result<WholeOutcome, Failed> {
        let roots: Vec<PathBuf> = a.roots.iter().map(|r| unix_path(r)).collect();
        let loader = loader_for(loader_cache, &roots);
        let max_page = max_page();
        let started = std::time::Instant::now();

        if let Some(base) = resident_base
            && gpu_uploaded >= base.generation
        {
            let desc = render_desc::Description::parse(&a.description)?;
            let target_page = render_desc::page_size(desc.largest_sprite(), max_page);
            if target_page == base.page_size {
                let stop_loader = render_desc::StopWhen::new(loader.clone(), stop);
                let mut overlay = desc.compile_overlay_from_base(
                    &base.tables,
                    &base.growing,
                    &stop_loader,
                    max_page,
                    overlay_threads(),
                )?;
                if overlay.overlay.base_pages > 0 || overlay.overlay.base_index_pages > 0 {
                    overlay.base_generation = base.generation;
                    let growing = std::mem::replace(
                        &mut overlay.growing,
                        civ3_ui::cache_writer::empty_growing(loader),
                    );
                    let ov_bytes: usize = overlay
                        .overlay
                        .blits
                        .iter()
                        .map(|b| match &b.pixels {
                            tile_render::BlitPixels::Rgba(img) => img.pixels.len() * 4,
                            tile_render::BlitPixels::Index(img) => img.pixels.len(),
                        })
                        .sum();
                    log::info!(
                        "civ3r-native: art {}: {} sprites overlay-compiled in {} ms (reusing base {} pages {}/{}; overlay {} KiB to {}/{})",
                        a.generation,
                        overlay.compiled.sprite_names.len(),
                        started.elapsed().as_millis(),
                        base.generation,
                        overlay.overlay.base_pages,
                        overlay.overlay.base_index_pages,
                        ov_bytes >> 10,
                        overlay.overlay.pages,
                        overlay.overlay.index_pages,
                    );
                    return Ok(WholeOutcome::Overlay { overlay, growing });
                }
            }
        }

        let (compiled, growing, from_cache, pending) = compile_with_loader_async(
            a,
            loader,
            max_page,
            civ3_ui::viewer::atlas_cache_dir(),
            stop,
        )?;
        let (rgba, index) = compiled.atlas.page_bytes();
        log::info!(
            "civ3r-native: art {}: {} sprites {} in {} ms; atlas {} colour pages ({} MiB), {} index pages ({} MiB)",
            a.generation,
            compiled.sprite_names.len(),
            if from_cache { "loaded from cache" } else { "compiled" },
            started.elapsed().as_millis(),
            compiled.atlas.pages.len(),
            rgba >> 20,
            compiled.atlas.index_pages.len(),
            index >> 20
        );
        Ok(WholeOutcome::Whole { compiled, growing, pending })
    }

    /// The growth of the art by `a` (an addition), applied to the tables
    /// kept. Always returns a [`render_desc::cache::GrowingDelta`] so
    /// [`CALL_TAKE_TABLES`] can hand the compact growth table to the bridge.
    fn grow(
        a: &scene::wire::Assets,
        stop: &(dyn Fn() -> bool + Sync),
        art: &mut Option<Art>,
        loader_cache: &mut LoaderCache,
    ) -> Result<(render_desc::Growth, render_desc::cache::GrowingDelta, u64, Option<PendingGrowthWrite>), Failed> {
        let roots: Vec<PathBuf> = a.roots.iter().map(|r| unix_path(r)).collect();
        let loader = loader_for(loader_cache, &roots);
        let Some((compiled, epoch, art_growing)) = art.as_mut() else {
            return Err(Failed("no art to grow".into(), render_errors::Kind::ArtHandOver, "a growth without its art".into()));
        };
        let Some(growing) = art_growing.get_mut() else {
            return Err(Failed("no art to grow".into(), render_errors::Kind::ArtHandOver, "a growth without its art".into()));
        };
        let epoch = *epoch;
        let max_page = max_page();
        let started = std::time::Instant::now();
        let stop_loader = render_desc::StopWhen::new(loader.clone(), stop);
        let cache_target = civ3_ui::viewer::atlas_cache_dir().map(|dir| {
            let key_hex = civ3_ui::viewer::growth_cache_key(growing.state_hash(), &a.description, &roots, max_page);
            let key_u64 = civ3_ui::viewer::atlas_cache_u64(&key_hex);
            let path = dir.join(format!("{key_hex}.rdgrow"));
            (dir, path, key_u64)
        });
        let (growth, delta, from_cache, pending) = if let Some((_, ref cache_path, key_u64)) = cache_target
            && let Some((growth, delta)) = render_desc::cache::read_growth_cache(
                cache_path,
                key_u64,
                &stop_loader,
                civ3_ui::viewer::validate_file_stamps,
            )
        {
            if stop() {
                return Err(Failed(
                    render_desc::CANCELLED.to_owned(),
                    render_errors::Kind::ArtHandOver,
                    "cancelled".into(),
                ));
            }
            growing.apply_cached_delta(delta.clone());
            (growth, delta, true, None)
        } else {
            let parsed = render_desc::Addition::parse(&a.description)?;
            let pending_target = cache_target.and_then(|(dir, path, key_u64)| {
                civ3_assets::loader::collect_addition_files(&parsed, &loader.files)
                    .map(|paths| (dir, path, key_u64, paths))
            });
            let (growth, delta) = growing.grow_addition_with_delta_parallel(compiled, parsed, &stop_loader)?;
            let pending = (!stop())
                .then(|| {
                    pending_target.map(|(dir, path, key_u64, paths)| PendingGrowthWrite {
                        dir,
                        path,
                        key_u64,
                        paths,
                        delta: delta.clone(),
                    })
                })
                .flatten();
            (growth, delta, false, pending)
        };
        compiled.apply(&growth);
        let (rgba, index) = growing.pages();
        log::info!(
            "civ3r-native: art {}: grown by {} sprites ({} KiB of pixels) {} in {} ms; atlas {rgba} colour pages, {index} index pages",
            a.generation,
            growth.atlas.sprites.len(),
            growth.atlas.bytes() >> 10,
            if from_cache { "(cache)" } else { "(compiled)" },
            started.elapsed().as_millis(),
        );
        Ok((growth, delta, epoch, pending))
    }

    /// The largest atlas page the viewer's GPU takes. Uses the running
    /// viewer's adapter limit via [`tile_viewer::Assets::wait_max_texture_dimension`]
    /// when the viewer has already started, avoiding a duplicate `wgpu::Instance`
    /// probe; falls back to a one-time native probe only if queried before the
    /// viewer starts.
    fn max_page() -> u32 {
        static MAX: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
        *MAX.get_or_init(|| {
            let from_viewer = VIEWER
                .get()
                .and_then(|v| v.assets.wait_max_texture_dimension(std::time::Duration::from_secs(10)));
            let max = from_viewer.or_else(|| {
                let (tx, rx) = std::sync::mpsc::channel();
                let probed = wine_unixlib::unix::spawn_native("civ3r-native-limits", move || {
                    let _ = tx.send(tile_render::gpu::max_texture_dimension());
                });
                probed.ok().and_then(|_| rx.recv().ok()).flatten()
            });
            max.unwrap_or_else(|| {
                log::warn!("civ3r-native: the GPU's texture limit is unknown, atlas pages of at most {}", render_desc::ANY_DEVICE_PAGE);
                render_errors::report(render_errors::Kind::Gpu, "texture limit unknown", format_args!("atlas pages of at most {}", render_desc::ANY_DEVICE_PAGE));
                render_desc::ANY_DEVICE_PAGE
            })
        })
    }

    pub fn limits(args: &mut Limits) -> Status {
        log_init();
        *args = Limits {
            max_texture: max_page(),
            _pad: LIMIT_UPLOADED
                | LIMIT_INPUT_WAIT
                | LIMIT_PUSH
                | LIMIT_SOURCE_SAMPLE
                | LIMIT_AUDIO
                | LIMIT_STEAM
                | LIMIT_TAKE_TABLES
                | LIMIT_PUBLISH_STATUS,
        };
        STATUS_SUCCESS
    }

    /// Art waiting for the art thread, in order (a whole description makes
    /// what waits before it obsolete).
    static NEXT: ArtQueue = ArtQueue::new();
    static ART_THREAD_INIT: InitLatch = InitLatch::new();

    /// Compiles new art off the caller's thread (the game's publisher goes
    /// on meanwhile; the viewer draws the last scene of its old art until a
    /// new whole description is there and a scene refers to it, growths
    /// at once).
    fn compile_later(a: scene::wire::Assets) -> Result<(), std::io::Error> {
        ART_THREAD_INIT.ensure(|| {
            wine_unixlib::unix::spawn_native("civ3r-native-art", || {
                let mut art: Option<Art> = None;
                let mut resident_base: Option<ResidentBase> = None;
                let mut loader_cache: LoaderCache = None;
                loop {
                let a = NEXT.pop();
                let stop = || NEXT.superseded(a.generation);
                let viewer = || VIEWER.get().map(|v| v.assets.clone());
                // (Art made ahead in the background, `art_priority`.)
                crate::art_priority::set_background(crate::art_priority::ahead(&a.context));
                let started = std::time::Instant::now();
                let result = if a.append {
                    grow(&a, &stop, &mut art, &mut loader_cache).map(|(g, delta, epoch, pending)| {
                        let growth = Arc::new(g);
                        let accepted = NEXT.with_current(a.generation, || {
                            if let Some(assets) = viewer() {
                                assets.grow_with_reserve(Arc::clone(&growth), a.generation, 0, a.reserve);
                            }
                        });
                        if accepted {
                            let encoded = render_desc::cache::encode_growth_tables(&growth, &delta);
                            TABLES_QUEUE.push(a.generation, TAKE_TABLES_GROWTH, encoded);
                            if let (Some(p), Some(writer)) = (pending, civ3_ui::cache_writer::CacheWriter::global(Some(cache_writer_init))) {
                                writer.enqueue_growth(
                                    epoch,
                                    p.dir,
                                    p.path,
                                    p.key_u64,
                                    p.paths,
                                    growth,
                                    p.delta,
                                    GROWTH_CACHE_MAX_FILES,
                                    "civ3r-native",
                                );
                            }
                        }
                        accepted
                    })
                } else {
                    let gpu_uploaded = viewer().map_or(0, |v| v.uploaded_generation());
                    compile_whole_or_overlay(
                        &a,
                        &stop,
                        &mut loader_cache,
                        resident_base.as_ref(),
                        gpu_uploaded,
                    )
                    .map(|outcome| match outcome {
                        WholeOutcome::Overlay { overlay, growing } => {
                            let tables = overlay.compiled.without_pixels();
                            let overlay_arc = Arc::new(overlay);
                            let mut retired = None;
                            let accepted = NEXT.with_current(a.generation, || {
                                if let Some(assets) = viewer() {
                                    assets.set_overlay_with_fallback(
                                        Arc::clone(&overlay_arc),
                                        None,
                                        a.generation,
                                        0,
                                        a.reserve,
                                    );
                                }
                                let encoded = render_desc::cache::encode_compiled_tables(&tables, &growing);
                                TABLES_QUEUE.push(a.generation, TAKE_TABLES_WHOLE, encoded);
                                let writer = civ3_ui::cache_writer::CacheWriter::global(Some(cache_writer_init));
                                let epoch = writer.map_or(0, civ3_ui::cache_writer::CacheWriter::bump_epoch);
                                retired = art.replace((tables, epoch, civ3_ui::cache_writer::ArtGrowing::Ready(growing)));
                            });
                            drop(retired);
                            accepted
                        }
                        WholeOutcome::Whole { compiled: c, growing, pending } => {
                            let tables = c.without_pixels();
                            let page_size = c.atlas.page_size;
                            let compiled = Arc::new(c);
                            let mut retired = None;
                            let accepted = NEXT.with_current(a.generation, || {
                                if let Some(assets) = viewer() {
                                    assets.set_with_reserve(Arc::clone(&compiled), a.generation, 0, a.reserve);
                                }
                                // Hand compact pixel-free tables to the 32-bit guest immediately
                                // after GPU handoff, before offloading `.rdcache` writing.
                                let encoded = render_desc::cache::encode_compiled_tables(&tables, &growing);
                                TABLES_QUEUE.push(a.generation, TAKE_TABLES_WHOLE, encoded);
                                // Snapshot immutable base `Growing` (0 pixels, ~1 ms) so subsequent
                                // scenario switches compile differentially via `compile_overlay_from_base`.
                                if let Some((_, ref loader)) = loader_cache
                                    && let Some(base_growing) = civ3_ui::cache_writer::clone_base_growing(&tables, &growing, loader)
                                {
                                    resident_base = Some(ResidentBase {
                                        generation: a.generation,
                                        page_size,
                                        tables: tables.without_pixels(),
                                        growing: base_growing,
                                    });
                                } else {
                                    resident_base = None;
                                }
                                let writer = civ3_ui::cache_writer::CacheWriter::global(Some(cache_writer_init));
                                let (epoch, art_growing) = match (pending, writer) {
                                    (Some(p), Some(w)) => {
                                        let ag = w.enqueue_whole(
                                            p.dir,
                                            p.path,
                                            p.key_u64,
                                            p.paths,
                                            Arc::clone(&compiled),
                                            growing,
                                            ATLAS_CACHE_MAX_FILES,
                                            "civ3r-native",
                                        );
                                        (w.current_epoch(), ag)
                                    }
                                    (_, w) => (
                                        w.map_or(0, civ3_ui::cache_writer::CacheWriter::bump_epoch),
                                        civ3_ui::cache_writer::ArtGrowing::Ready(growing),
                                    ),
                                };
                                retired = art.replace((tables, epoch, art_growing));
                            });
                            // Dropping the previous compile's shelves and shared
                            // pixels must not hold up the next art request.
                            drop(retired);
                            accepted
                        }
                    })
                };
                match result {
                    Ok(true) => {}
                    Ok(false) => {
                        TABLES_QUEUE.push(a.generation, TAKE_TABLES_FAILED, Vec::new());
                        log::info!("civ3r-native: art {} superseded while finishing after {} ms", a.generation, started.elapsed().as_millis());
                    }
                    Err(e) if stop() => {
                        TABLES_QUEUE.push(a.generation, TAKE_TABLES_FAILED, Vec::new());
                        log::info!("civ3r-native: art {} superseded after {} ms: {e}", a.generation, started.elapsed().as_millis());
                    }
                    Err(e) => {
                        TABLES_QUEUE.push(a.generation, TAKE_TABLES_FAILED, Vec::new());
                        // `Growing::grow_*` and `compile` are transactional on
                        // error: keep the previous `art` intact and still
                        // advance `PROCESSED` so the bridge's `pending_growths`
                        // never deadlocks waiting on a failed generation.
                        log::error!("civ3r-native: art {}: {e}", a.generation);
                        render_errors::report(e.1, &art_context(&a, &e.2), format_args!("art {}: {e}", a.generation));
                    }
                }
                // (Done with it, compiled, failed or superseded: the bridge
                // waits for no more.)
                PROCESSED.fetch_max(a.generation, std::sync::atomic::Ordering::Release);
                ART_IN_FLIGHT.fetch_sub(1, Ordering::AcqRel);
            }})
            .map(drop)
        })?;
        ART_IN_FLIGHT.fetch_add(1, Ordering::AcqRel);
        NEXT.push(a);
        Ok(())
    }

    /// The latest art generation the art thread is done with (see `status`).
    static PROCESSED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    pub fn status(args: &mut ArtStatus) -> Status {
        let given = VIEWER.get().map_or(0, |v| v.assets.latest());
        let generation = given.max(PROCESSED.load(std::sync::atomic::Ordering::Acquire));
        (args.generation_lo, args.generation_hi) = (generation as u32, (generation >> 32) as u32);
        STATUS_SUCCESS
    }

    pub fn uploaded(args: &mut ArtStatus) -> Status {
        let generation = VIEWER.get().map_or(0, |v| v.assets.uploaded_generation());
        (args.generation_lo, args.generation_hi) = (generation as u32, (generation >> 32) as u32);
        STATUS_SUCCESS
    }

    pub fn assets(args: &mut Assets) -> Status {
        log_init();
        let Ok(bytes) = wine_unixlib::unix::read(args.data) else { return STATUS_INVALID_PARAMETER };
        let a = match scene::wire::decode_assets(&bytes) {
            Ok(a) => a,
            Err(e) => {
                log::error!("civ3r-native: assets: {e}");
                render_errors::report(render_errors::Kind::ArtHandOver, "the art's bytes", format_args!("{e}"));
                return STATUS_INVALID_PARAMETER;
            }
        };
        let fullscreen = args.flags & 1 != 0;
        let is_append = a.append;
        let generation = a.generation;
        if let Err(status) = VIEWER_INIT.ensure(|| -> Result<(), Status> {
            if is_append {
                log::error!("civ3r-native: art {generation}: an addition before any art");
                render_errors::report(
                    render_errors::Kind::ArtHandOver,
                    "an addition before any art",
                    format_args!("art {generation}"),
                );
                return Err(STATUS_INVALID_PARAMETER);
            }
            let (driver, display) = scene::connect();
            let quit = display.input_sender();
            // Start the viewer immediately with pending (gen-0) assets so GPU
            // instance/device/shader init overlaps with first atlas load/compile.
            let assets = tile_viewer::Assets::pending();
            let config = tile_viewer::ViewerConfig {
                shaders: civ3_ui::viewer::SHADERS,
                extensions: civ3_ui::viewer::extensions(),
                settings_path: civ3_ui::viewer::settings_path(),
                default_settings: Some(civ3_ui::viewer::default_settings()),
                pipeline_cache_path: civ3_ui::viewer::pipeline_cache_path(),
                initial_atlas_reserve: civ3_ui::viewer::INITIAL_ATLAS_RESERVE,
                startup_transfer_budget: civ3_ui::viewer::STARTUP_TRANSFER_BUDGET,
                growth_transfer_budget: civ3_ui::viewer::GROWTH_TRANSFER_BUDGET,
                startup_ready_file: civ3_ui::viewer::startup_ready_file(),
                launcher_scale: civ3_ui::viewer::launcher_scale(),
                title: "Civ III (native renderer)".into(),
                native_thread_init: Some(wine_unixlib::unix::block_native_signals),
                size: (1024, 768),
                fullscreen,
                // (As `civ3_bridge::scene_map::OVERHANG`: tall art above and
                // below, units' frames and an army's banner to the sides.)
                overhang: (128, 128, 128, 128),
                // (The game's folder, where civ3-bridge.log is: the launcher
                // starts the game there.)
                recording_dir: civ3_ui::viewer::recording_dir(std::env::current_dir().ok()),
                ..Default::default()
            };
            if let Err(e) = start_viewer(config, assets.clone(), display, QuitWhenStopped(quit)) {
                log::error!("civ3r-native: starting the viewer: {e}");
                render_errors::report(render_errors::Kind::Viewer, "starting it", format_args!("{e}"));
                return Err(STATUS_UNSUCCESSFUL);
            }
            let _ = VIEWER.set(Viewer { driver, assets });
            log::info!("civ3r-native: viewer started (overlapped startup)");
            Ok(())
        }) {
            return status;
        }
        match compile_later(a) {
            Ok(()) => STATUS_SUCCESS,
            Err(e) => {
                log::error!("civ3r-native: starting the art thread: {e}");
                render_errors::report(render_errors::Kind::ArtHandOver, "the art thread", format_args!("starting it: {e}"));
                STATUS_UNSUCCESSFUL
            }
        }
    }

    /// Tells the driver the viewer is gone when dropped, however it ends,
    /// and tells the launcher (`viewer_closed_marker`).
    struct QuitWhenStopped(scene::InputSender);
    impl Drop for QuitWhenStopped {
        fn drop(&mut self) {
            let _ = self.0.send(scene::Input::Quit);
            viewer_closed_marker(std::env::var_os("CIV3R_VIEWER_CLOSED_FILE").map(PathBuf::from));
        }
    }

    /// Writes the launcher's file for a closed viewer (`CIV3R_VIEWER_CLOSED_FILE`).
    /// The launcher sees only the game's process, not this window. If that
    /// process is still running a few seconds after the file appears, the
    /// launcher stops it, even if the game's side is stuck.
    fn viewer_closed_marker(path: Option<PathBuf>) {
        let Some(path) = path else { return };
        let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
        if let Err(e) = std::fs::write(&temporary, b"viewer-closed\n").and_then(|()| std::fs::rename(&temporary, &path)) {
            let _ = std::fs::remove_file(&temporary);
            log::warn!("civ3r-native: telling the launcher the viewer closed ({}): {e}", path.display());
        }
    }

    #[cfg(test)]
    #[test]
    fn a_closed_viewer_leaves_the_launchers_file_and_nothing_else() {
        let dir = std::env::temp_dir().join(format!("civ3r-native-closed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("viewer-closed");
        viewer_closed_marker(None);
        assert!(!path.exists());
        viewer_closed_marker(Some(path.clone()));
        assert_eq!(std::fs::read(&path).unwrap(), b"viewer-closed\n");
        let names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, ["viewer-closed"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The viewer on a native thread of its own (Wayland and Vulkan take
    /// any thread; on Windows its window and message loop are that
    /// thread's).
    #[cfg(any(target_os = "linux", windows))]
    fn start_viewer(config: tile_viewer::ViewerConfig, assets: tile_viewer::Assets, display: scene::Display, quit: QuitWhenStopped) -> std::io::Result<()> {
        wine_unixlib::unix::spawn_native("civ3r-native-viewer", move || {
            let _quit = quit;
            if let Err(e) = tile_viewer::run(config, assets, display) {
                log::error!("civ3r-native: viewer: {e}");
                render_errors::report(render_errors::Kind::Viewer, "running", format_args!("{e}"));
            }
        })
        .map(drop)
    }

    /// The viewer in Wine's `NSApplication` on the main thread (AppKit's
    /// windows live there only); its frames and events run there, between
    /// the Mac driver's. Wine starts its application when the game makes
    /// its first window, normally long before the first art.
    #[cfg(target_os = "macos")]
    fn start_viewer(config: tile_viewer::ViewerConfig, assets: tile_viewer::Assets, display: scene::Display, quit: QuitWhenStopped) -> std::io::Result<()> {
        let config = tile_viewer::ViewerConfig { application_icon: application_icon(), ..config };
        tile_viewer::start_in_host_application(config, assets, display, std::time::Duration::from_secs(120), Box::new(move |end| {
            let _quit = quit;
            match end {
                Ok(()) => log::info!("civ3r-native: viewer closed"),
                Err(e) => {
                    log::error!("civ3r-native: viewer: {e}");
                    render_errors::report(render_errors::Kind::Viewer, "running", format_args!("{e}"));
                }
            }
        }));
        Ok(())
    }

    /// The original game's icon for the Dock (the game's own window, which
    /// would give Wine's application its icon, stays hidden).
    #[cfg(target_os = "macos")]
    fn application_icon() -> Option<application_icon::ApplicationIcon> {
        application_icon::ApplicationIcon::from_png(include_bytes!("../../civ3r-viewer/assets/civ3-conquests-icon.png"))
            .map_err(|e| log::warn!("civ3r-native: application icon: {e}"))
            .ok()
    }

    fn has_pending_log() -> bool {
        FOR_DRIVER.len() > 0
            || LOG_DROPPED.load(Ordering::Relaxed) > 0
            || LOG_PENDING.load().is_some_and(|v| !v.is_empty())
    }

    fn piggyback_flags(busy: bool) -> u32 {
        let mut flags = 0u32;
        if TABLES_QUEUE.has_ready() {
            flags |= PIGGYBACK_TABLES_READY;
        }
        if busy {
            flags |= PIGGYBACK_BUSY;
        }
        if has_pending_log() {
            flags |= PIGGYBACK_HAS_LOG;
        }
        flags
    }

    fn fill_piggyback_status(args: &mut PublishStatus) {
        let (in_flight, busy, given, uploaded) = match VIEWER.get() {
            Some(v) => (
                v.driver.in_flight() as u32,
                v.driver.busy(),
                v.assets.latest(),
                v.assets.uploaded_generation(),
            ),
            None => (0, false, 0, 0),
        };
        let art = given.max(PROCESSED.load(Ordering::Acquire));
        args.in_flight = in_flight;
        args.flags = piggyback_flags(busy);
        args.art_status_lo = art as u32;
        args.art_status_hi = (art >> 32) as u32;
        args.uploaded_lo = uploaded as u32;
        args.uploaded_hi = (uploaded >> 32) as u32;
    }

    thread_local! {
        static SCENE_WIRE_BUF: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    fn invalid_wire_access(src: Buffer32) -> wine_unixlib::unix::AccessError {
        wine_unixlib::unix::AccessError {
            addr: src.addr,
            len: src.len,
            source: std::io::Error::from(std::io::ErrorKind::InvalidInput),
        }
    }

    /// Copies a guest `Buffer32` scene payload into reusable scratch buffer
    /// `buf`, resizing `buf` to fit before invoking `wine_unixlib::unix::read_into`
    /// and returning the exact populated slice.
    fn read_wire_into<'a>(
        buf: &'a mut Vec<u8>,
        src: Buffer32,
    ) -> Result<&'a [u8], wine_unixlib::unix::AccessError> {
        if src.len == 0 {
            buf.clear();
            if buf.capacity() > SCENE_WIRE_BUF_MAX_RETAINED_CAP {
                buf.shrink_to(0);
            }
            return Ok(&[]);
        }
        if src.addr == 0
            || src.len > wine_unixlib::unix::MAX_BUFFER_LEN
            || src.addr.checked_add(src.len).is_none()
        {
            return Err(invalid_wire_access(src));
        }
        let len = src.len as usize;
        buf.clear();
        if buf.capacity() > SCENE_WIRE_BUF_MAX_RETAINED_CAP
            && len <= SCENE_WIRE_BUF_MAX_RETAINED_CAP
        {
            buf.shrink_to(len);
        }
        if buf.capacity() < len {
            buf.try_reserve(len).map_err(|_| wine_unixlib::unix::AccessError {
                addr: src.addr,
                len: src.len,
                source: std::io::Error::from(std::io::ErrorKind::OutOfMemory),
            })?;
        }
        buf.resize(len, 0);
        let slice = wine_unixlib::unix::read_into(src, &mut buf[..len])?;
        Ok(&*slice)
    }

    enum SceneTransferError {
        Read(wine_unixlib::unix::AccessError),
        Decode(scene::wire::WireError),
    }

    fn report_scene_read_error(
        limiter: &RateLimiter,
        label: &str,
        context: &str,
        err: &wine_unixlib::unix::AccessError,
    ) {
        if let Some(suppressed) = limiter.check(SCENE_TRANSFER_WARN_INTERVAL_MS) {
            if suppressed > 0 {
                log::warn!("civ3r-native: {label} read failed ({suppressed} suppressed): {err}");
            } else {
                log::warn!("civ3r-native: {label} read failed: {err}");
            }
        }
        render_errors::report(render_errors::Kind::SceneTransfer, context, format_args!("{err}"));
    }

    fn publish_scene_buffer_to(scene_buf: Buffer32, driver: Option<&Driver>) -> Status {
        if driver.is_some_and(|d| d.busy()) {
            return STATUS_DEVICE_BUSY;
        }
        let started = std::time::Instant::now();
        let (read_elapsed, decode_elapsed, byte_len, decoded) = SCENE_WIRE_BUF.with_borrow_mut(|buf| {
            let slice = match read_wire_into(buf, scene_buf) {
                Ok(slice) => slice,
                Err(err) => {
                    return (
                        std::time::Duration::ZERO,
                        std::time::Duration::ZERO,
                        0usize,
                        Err(SceneTransferError::Read(err)),
                    );
                }
            };
            let read_elapsed = started.elapsed();
            let decoding = std::time::Instant::now();
            let decoded = scene::wire::decode_updates(slice).map_err(SceneTransferError::Decode);
            (read_elapsed, decoding.elapsed(), slice.len(), decoded)
        });
        let updates = match decoded {
            Ok(u) => u,
            Err(SceneTransferError::Read(e)) => {
                report_scene_read_error(
                    &PUBLISH_READ_WARN,
                    "updates",
                    "reading updates from the bridge",
                    &e,
                );
                return STATUS_INVALID_PARAMETER;
            }
            Err(SceneTransferError::Decode(e)) => {
                log::warn!("civ3r-native: updates: {e}");
                render_errors::report(
                    render_errors::Kind::SceneTransfer,
                    "updates from the bridge",
                    format_args!("{e}"),
                );
                return STATUS_INVALID_PARAMETER;
            }
        };
        // Where the time goes (`TILE_VIEWER_PROFILE=1`).
        PROFILE.with_borrow_mut(|profile| {
            if let Some(p) = profile.get_or_insert_with(|| tile_viewer::profile::env_on("TILE_VIEWER_PROFILE").then(|| tile_viewer::profile::Profile::new("native publish", std::time::Duration::from_secs(5)))) {
                p.round_start();
                p.add("read", read_elapsed);
                p.add("decode", decode_elapsed);
                p.count("bytes", byte_len);
                p.round_end();
                if let Some(report) = p.report() {
                    log::info!("{report}");
                }
            }
        });
        match driver {
            Some(d) => {
                d.send(updates);
                STATUS_SUCCESS
            }
            None => STATUS_UNSUCCESSFUL,
        }
    }

    fn publish_scene_buffer(scene_buf: Buffer32) -> Status {
        publish_scene_buffer_to(scene_buf, VIEWER.get().map(|v| &v.driver))
    }

    /// `STATUS_DEVICE_BUSY` while the viewer has not taken the last batch:
    /// the bridge folds this one into its next.
    pub fn publish(args: &mut Publish) -> Status {
        publish_scene_buffer(args.scene)
    }

    /// [`CALL_PUBLISH_STATUS`]: probes busy/status when `args.scene.len == 0`,
    /// otherwise publishes `args.scene`, and always piggybacks viewer queue
    /// depth, art/upload generations, and ready-tables/log flags on return.
    pub fn publish_status(args: &mut PublishStatus) -> Status {
        let status = if args.scene.len == 0 {
            STATUS_SUCCESS
        } else {
            publish_scene_buffer(args.scene)
        };
        fill_piggyback_status(args);
        status
    }

    fn push_scene_buffer_to(scene_buf: Buffer32, driver: Option<&Driver>) -> Status {
        let decoded = SCENE_WIRE_BUF.with_borrow_mut(|buf| {
            let slice = read_wire_into(buf, scene_buf).map_err(SceneTransferError::Read)?;
            scene::wire::decode_updates(slice).map_err(SceneTransferError::Decode)
        });
        let updates = match decoded {
            Ok(u) => u,
            Err(SceneTransferError::Read(e)) => {
                report_scene_read_error(
                    &PUSH_READ_WARN,
                    "pushed updates",
                    "reading pushed updates from the bridge",
                    &e,
                );
                return STATUS_INVALID_PARAMETER;
            }
            Err(SceneTransferError::Decode(e)) => {
                log::warn!("civ3r-native: pushed updates: {e}");
                render_errors::report(
                    render_errors::Kind::SceneTransfer,
                    "pushed updates from the bridge",
                    format_args!("{e}"),
                );
                return STATUS_INVALID_PARAMETER;
            }
        };
        match driver {
            Some(d) => {
                d.send(updates);
                STATUS_SUCCESS
            }
            None => STATUS_UNSUCCESSFUL,
        }
    }

    /// [`CALL_PUSH`]: never busy.
    pub fn push(args: &mut Publish) -> Status {
        push_scene_buffer_to(args.scene, VIEWER.get().map(|v| &v.driver))
    }

    pub fn input(args: &mut TakeInput) -> Status {
        let wait_ms = args._pad.min(1000);
        let Some(v) = VIEWER.get() else {
            args.len = 0;
            args._pad = piggyback_flags(false);
            return STATUS_SUCCESS;
        };
        let mut pending = take_all(&INPUT_PENDING);
        pending.extend(v.driver.take_input());
        if pending.is_empty() && wait_ms > 0 {
            let start_epoch = TABLES_QUEUE.epoch();
            let unnotified_table =
                TABLES_QUEUE.has_ready() && start_epoch != LAST_NOTIFIED_TABLES_EPOCH.load(Ordering::Acquire);
            if unnotified_table {
                LAST_NOTIFIED_TABLES_EPOCH.store(start_epoch, Ordering::Release);
            } else if ART_IN_FLIGHT.load(Ordering::Acquire) > 0 {
                // While the native art thread is actively compiling, slice the
                // input wait to <= 5 ms so `civ3r-input` wakes the bridge
                // immediately when a compiled table lands instead of waiting
                // for the full 200 ms input timeout.
                let deadline = std::time::Instant::now() + std::time::Duration::from_millis(wait_ms.into());
                loop {
                    let now_epoch = TABLES_QUEUE.epoch();
                    if TABLES_QUEUE.has_ready() && now_epoch != LAST_NOTIFIED_TABLES_EPOCH.load(Ordering::Acquire) {
                        LAST_NOTIFIED_TABLES_EPOCH.store(now_epoch, Ordering::Release);
                        break;
                    }
                    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                    if remaining.is_zero() {
                        break;
                    }
                    let slice = remaining.min(std::time::Duration::from_millis(5));
                    pending = v.driver.wait_input(slice);
                    if !pending.is_empty() {
                        break;
                    }
                }
            } else {
                pending = v.driver.wait_input(std::time::Duration::from_millis(wait_ms.into()));
            }
        }
        let bytes = scene::wire::encode_input(&pending);
        args.len = bytes.len() as u32;
        if bytes.len() > args.out.len as usize {
            put_back(&INPUT_PENDING, pending);
            args._pad = 0;
            return STATUS_BUFFER_TOO_SMALL;
        }
        if wine_unixlib::unix::write(args.out, &bytes).is_err() {
            put_back(&INPUT_PENDING, pending);
            args._pad = 0;
            return STATUS_INVALID_PARAMETER;
        }
        let epoch_now = TABLES_QUEUE.epoch();
        if TABLES_QUEUE.has_ready() {
            LAST_NOTIFIED_TABLES_EPOCH.store(epoch_now, Ordering::Release);
        }
        args._pad = piggyback_flags(v.driver.busy());
        STATUS_SUCCESS
    }

    /// Lines kept for the driver's log until it has room for them all.
    static LOG_PENDING: Latest<Vec<crate::log_lines::LogLine>> = Latest::new();

    /// What the loggers sent since the last call, folded as `LogQueue`
    /// folds them, with a note of the lines dropped unread.
    fn new_log_lines() -> Vec<crate::log_lines::LogLine> {
        let mut queue = crate::log_lines::LogQueue::new(LOG_CAP);
        let dropped = LOG_DROPPED.swap(0, std::sync::atomic::Ordering::Relaxed);
        if dropped > 0 {
            queue.push(crate::log_lines::LogLine { level: log::Level::Warn, target: "civ3r_native".into(), message: format!("({dropped} log lines dropped)") });
        }
        for line in FOR_DRIVER.drain() {
            queue.push(line);
        }
        let mut lines = queue.take();
        // This side's render errors, for the bridge's render error log and
        // counts (after the queue: never folded or dropped as repeats).
        lines.extend(render_errors::take_forward().into_iter().map(|message| crate::log_lines::LogLine { level: log::Level::Error, target: render_errors::TARGET.into(), message }));
        lines
    }

    pub fn take_log(args: &mut TakeLog) -> Status {
        let mut pending = take_all(&LOG_PENDING);
        pending.extend(new_log_lines());
        let bytes = crate::log_lines::encode(&pending);
        args.len = bytes.len() as u32;
        if bytes.len() > args.out.len as usize {
            put_back(&LOG_PENDING, pending);
            return STATUS_BUFFER_TOO_SMALL;
        }
        if wine_unixlib::unix::write(args.out, &bytes).is_err() {
            put_back(&LOG_PENDING, pending);
            return STATUS_INVALID_PARAMETER;
        }
        STATUS_SUCCESS
    }

    pub fn source_sample(args:&mut SourceSample)->Status {
        args.available=0;
        let Ok(path)=wine_unixlib::unix::read(args.path) else {return STATUS_INVALID_PARAMETER};
        let Ok(path)=std::str::from_utf8(&path) else {return STATUS_INVALID_PARAMETER};
        let Ok(recolor)=wine_unixlib::unix::read(args.recolor) else {return STATUS_INVALID_PARAMETER};
        let Ok(recolor)=std::str::from_utf8(&recolor) else {return STATUS_INVALID_PARAMETER};
        match civ3_assets::source_cache::sample(path,args.frame,args.x,args.y,(!recolor.is_empty()).then_some(recolor)) {
            None=>{},
            Some(None)=>args.available=2,
            Some(Some((index,[r,g,b])))=>{args.available=1;args.sample=u32::from(index)<<24|u32::from(r)|u32::from(g)<<8|u32::from(b)<<16;},
        }
        STATUS_SUCCESS
    }

    static AUDIO: OnceLock<civ3_audio::output::AudioRuntime> = OnceLock::new();
    static AUDIO_INIT: InitLatch = InitLatch::new();

    fn audio_runtime() -> Option<&'static civ3_audio::output::AudioRuntime> {
        AUDIO_INIT
            .ensure(|| -> Result<(), ()> {
                let rt = civ3_audio::output::AudioRuntime::start(|name, f| {
                    let is_mixer = name == "civ3r-native-audio";
                    let is_decode = name == "civ3r-native-audio-decode";
                    wine_unixlib::unix::spawn_native(name, move || {
                        if is_mixer {
                            crate::art_priority::set_realtime_audio();
                        } else if is_decode {
                            crate::art_priority::set_background(false);
                        }
                        f();
                    })
                    .map(drop)
                })
                .map_err(|e| {
                    log::error!("civ3r-native: starting native audio thread: {e}");
                })?;
                let _ = AUDIO.set(rt);
                Ok(())
            })
            .ok()?;
        AUDIO.get()
    }

    pub fn audio(args: &mut AudioCall) -> Status {
        log_init();
        let Ok(bytes) = wine_unixlib::unix::read(args.req) else {
            return STATUS_INVALID_PARAMETER;
        };
        let Some((hdr, payload)) = civ3_audio::wire::decode_request_raw(&bytes) else {
            return STATUS_INVALID_PARAMETER;
        };
        let Some(rt) = audio_runtime() else {
            return STATUS_UNSUCCESSFUL;
        };

        let (resp, seq) = if civ3_audio::wire::Op::from_u32(hdr.op)
            == Some(civ3_audio::wire::Op::RegisterSharedState)
        {
            let table_addr = hdr.a as u32;
            let table_len = hdr.b as u32;
            if table_addr == 0
                || (table_len as usize) < civ3_audio::wire::SHARED_AUDIO_TABLE_BYTES
                || table_addr.checked_add(table_len).is_none()
                || payload.len() < 8
            {
                return STATUS_INVALID_PARAMETER;
            }
            let guest_now_ms = u64::from_le_bytes(
                payload[..8].try_into().expect("8-byte guest_now_ms"),
            );
            rt.attach_shared_state(
                guest_now_ms,
                Box::new(move |offset, data| {
                    let Some(addr) = table_addr.checked_add(offset) else {
                        return false;
                    };
                    let Ok(len) = u32::try_from(data.len()) else {
                        return false;
                    };
                    if offset.checked_add(len).is_none_or(|end| end > table_len) {
                        return false;
                    }
                    wine_unixlib::unix::write(Buffer32 { addr, len }, data).is_ok()
                }),
            );
            (civ3_audio::wire::Response::default(), 0u64)
        } else {
            let Some(res) = rt.dispatch_raw(&bytes) else {
                return STATUS_INVALID_PARAMETER;
            };
            res
        };

        let resp_bytes = bytemuck::bytes_of(&resp);
        args.resp_len = resp_bytes.len() as u32;
        args._pad = seq as u32;
        if resp_bytes.len() > args.resp.len as usize {
            return STATUS_BUFFER_TOO_SMALL;
        }
        if wine_unixlib::unix::write(args.resp, resp_bytes).is_err() {
            return STATUS_INVALID_PARAMETER;
        }
        STATUS_SUCCESS
    }

    #[derive(Clone)]
    struct SteamPending {
        req: Vec<u8>,
        resp: Vec<u8>,
    }

    static STEAM_PENDING: Latest<SteamPending> = Latest::new();

    fn handle_steam_call(
        pending_slot: &Latest<SteamPending>,
        req_bytes: Vec<u8>,
        resp_cap: usize,
        resp_len_out: &mut u32,
        dispatch: impl FnOnce(&[u8]) -> Option<Vec<u8>>,
        write_resp: impl FnOnce(&[u8]) -> Result<(), ()>,
    ) -> Status {
        let resp_bytes = match pending_slot.take() {
            Some(pending) if pending.req == req_bytes => Arc::unwrap_or_clone(pending).resp,
            _ => match dispatch(&req_bytes) {
                Some(resp) => resp,
                None => return STATUS_INVALID_PARAMETER,
            },
        };
        *resp_len_out = resp_bytes.len() as u32;
        if resp_bytes.len() > MAX_STEAM_RESP_BYTES {
            log::warn!(
                "civ3r-native: dropping oversize Steam response ({} bytes > {} limit)",
                resp_bytes.len(),
                MAX_STEAM_RESP_BYTES
            );
            return STATUS_UNSUCCESSFUL;
        }
        if resp_bytes.len() > resp_cap {
            pending_slot.publish(SteamPending { req: req_bytes, resp: resp_bytes });
            return STATUS_BUFFER_TOO_SMALL;
        }
        if write_resp(&resp_bytes).is_err() {
            // Never retain failed writes in `STEAM_PENDING`: the caller aborts
            // immediately on `STATUS_INVALID_PARAMETER`, so keeping bytes would
            // poison subsequent Steam calls.
            return STATUS_INVALID_PARAMETER;
        }
        STATUS_SUCCESS
    }

    pub fn steam(args: &mut SteamCall) -> Status {
        log_init();
        let Ok(req_bytes) = wine_unixlib::unix::read(args.req) else {
            return STATUS_INVALID_PARAMETER;
        };
        let resp_cap = args.resp.len as usize;
        let resp_buf = args.resp;
        handle_steam_call(
            &STEAM_PENDING,
            req_bytes,
            resp_cap,
            &mut args.resp_len,
            civ3_steam::native::dispatch_wire,
            |bytes| wine_unixlib::unix::write(resp_buf, bytes).map_err(|_| ()),
        )
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn steam_pending_clears_on_write_failure_oversize_and_request_mismatch() {
            let slot = Latest::new();
            let mut resp_len = 0u32;
            let mut calls = 0u32;

            // 1. Buffer too small caches response; matching retry avoids re-dispatch.
            let st = handle_steam_call(
                &slot,
                b"req-a".to_vec(),
                2,
                &mut resp_len,
                |_| {
                    calls += 1;
                    Some(b"hello".to_vec())
                },
                |_| Ok(()),
            );
            assert_eq!(st, STATUS_BUFFER_TOO_SMALL);
            assert_eq!(resp_len, 5);
            assert_eq!(calls, 1);

            let mut received = Vec::new();
            let st = handle_steam_call(
                &slot,
                b"req-a".to_vec(),
                16,
                &mut resp_len,
                |_| {
                    calls += 1;
                    Some(b"should-not-run".to_vec())
                },
                |b| {
                    received = b.to_vec();
                    Ok(())
                },
            );
            assert_eq!(st, STATUS_SUCCESS);
            assert_eq!(calls, 1);
            assert_eq!(received, b"hello");

            // 2. Write failure must NOT retain stale bytes in `slot`.
            let st = handle_steam_call(
                &slot,
                b"req-b".to_vec(),
                16,
                &mut resp_len,
                |_| {
                    calls += 1;
                    Some(b"stale".to_vec())
                },
                |_| Err(()),
            );
            assert_eq!(st, STATUS_INVALID_PARAMETER);
            assert!(slot.load().is_none());

            let st = handle_steam_call(
                &slot,
                b"req-c".to_vec(),
                16,
                &mut resp_len,
                |_| {
                    calls += 1;
                    Some(b"fresh".to_vec())
                },
                |b| {
                    received = b.to_vec();
                    Ok(())
                },
            );
            assert_eq!(st, STATUS_SUCCESS);
            assert_eq!(received, b"fresh");

            // 3. Response > 4 MiB must NOT poison `slot`.
            let st = handle_steam_call(
                &slot,
                b"req-big".to_vec(),
                16,
                &mut resp_len,
                |_| Some(vec![0u8; MAX_STEAM_RESP_BYTES + 1]),
                |_| Ok(()),
            );
            assert_eq!(st, STATUS_UNSUCCESSFUL);
            assert!(slot.load().is_none());

            // 4. Abandoned retry followed by a different request discards stale entry.
            let st = handle_steam_call(
                &slot,
                b"req-old".to_vec(),
                2,
                &mut resp_len,
                |_| Some(b"old-resp".to_vec()),
                |_| Ok(()),
            );
            assert_eq!(st, STATUS_BUFFER_TOO_SMALL);
            let st = handle_steam_call(
                &slot,
                b"req-new".to_vec(),
                16,
                &mut resp_len,
                |_| Some(b"new-resp".to_vec()),
                |b| {
                    received = b.to_vec();
                    Ok(())
                },
            );
            assert_eq!(st, STATUS_SUCCESS);
            assert_eq!(received, b"new-resp");
        }

        #[test]
        fn overlay_threads_leaves_two_cores_for_audio_and_coreaudio() {
            assert_eq!(capped_overlay_threads(0), 1);
            assert_eq!(capped_overlay_threads(1), 1);
            assert_eq!(capped_overlay_threads(2), 1);
            assert_eq!(capped_overlay_threads(3), 1);
            assert_eq!(capped_overlay_threads(6), 4);
            assert_eq!(capped_overlay_threads(16), 14);
        }

        #[test]
        fn init_latch_retries_after_failure_and_runs_once_after_success() {
            let latch = InitLatch::new();
            let mut attempts = 0;
            assert!(latch
                .ensure(|| {
                    attempts += 1;
                    Err::<(), &str>("transient")
                })
                .is_err());
            assert_eq!(attempts, 1);
            assert!(latch
                .ensure(|| {
                    attempts += 1;
                    Ok::<(), &str>(())
                })
                .is_ok());
            assert_eq!(attempts, 2);
            assert!(latch
                .ensure(|| {
                    attempts += 1;
                    Ok::<(), &str>(())
                })
                .is_ok());
            assert_eq!(attempts, 2);
        }

        #[cfg(unix)]
        #[test]
        fn unix_path_ignores_empty_wineprefix_and_resolves_case_insensitively() {
            let dir = std::env::temp_dir().join(format!("civ3r-native-paths-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let real_conquests = dir.join("MyGame").join("Conquests");
            std::fs::create_dir_all(&real_conquests).unwrap();

            // Empty WINEPREFIX="" falls back to HOME/.wine instead of relative dosdevices/.
            let p = unix_path_with(
                r"C:\Games\Civ3",
                Some(OsStr::new("")),
                Some(OsStr::new("/home/tester")),
            );
            assert_eq!(p, PathBuf::from("/home/tester/.wine/dosdevices/c:/Games/Civ3"));

            // Case-insensitive Wine Z: drive resolution on Linux.
            let prefix = dir.join("prefix");
            std::fs::create_dir_all(prefix.join("dosdevices")).unwrap();
            std::os::unix::fs::symlink("/", prefix.join("dosdevices/z:")).unwrap();
            let upper_target = format!(
                "Z:{}\\MYGAME\\conquests",
                dir.to_string_lossy().replace('/', "\\")
            );
            let resolved = unix_path_with(&upper_target, Some(prefix.as_os_str()), None);
            assert_eq!(resolved, std::fs::canonicalize(&real_conquests).unwrap());

            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn atlas_cache_roundtrips_and_invalidates_on_description_change() {
            let dir = std::env::temp_dir().join(format!("civ3r-native-cache-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();

            let desc1 = r#"
[grid]
layout = "orthogonal"
step = [8, 8]
[images.dot]
source = "solid:255,0,0,255:8x8"
[sheets.dot]
image = "dot"
cell = [8, 8]
"#;
            let a1 = scene::wire::Assets {
                generation: 1,
                description: desc1.into(),
                ..Default::default()
            };
            let (c1, _, hit1) = compile_with_cache_dir(&a1, vec![], 256, Some(dir.clone()), &|| false)
                .unwrap_or_else(|e| panic!("{e}"));
            assert!(!hit1);
            let (c2, _, hit2) = compile_with_cache_dir(&a1, vec![], 256, Some(dir.clone()), &|| false)
                .unwrap_or_else(|e| panic!("{e}"));
            assert!(hit2);
            assert_eq!(c1.sprite_names, c2.sprite_names);
            assert_eq!(c1.atlas.sprites, c2.atlas.sprites);

            // Changed description produces a cache miss and compiles the new pixels.
            let desc2 = desc1.replace("255,0,0,255", "0,255,0,255");
            let a2 = scene::wire::Assets {
                generation: 2,
                description: desc2,
                ..Default::default()
            };
            let (_, _, hit3) = compile_with_cache_dir(&a2, vec![], 256, Some(dir.clone()), &|| false)
                .unwrap_or_else(|e| panic!("{e}"));
            assert!(!hit3);

            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn truncate_log_message_caps_at_4kib_utf8_safely() {
            let short = "short line".to_owned();
            assert_eq!(truncate_log_message(short.clone()), short);

            let exact = "a".repeat(MAX_LOG_MESSAGE_BYTES);
            assert_eq!(truncate_log_message(exact.clone()), exact);

            // Multi-byte UTF-8 character straddling the 4096-byte boundary must not panic.
            let mut long = "a".repeat(MAX_LOG_MESSAGE_BYTES - 1);
            long.push('€'); // 3-byte UTF-8 char crossing byte 4096
            long.push_str("tail");
            let truncated = truncate_log_message(long);
            assert!(truncated.ends_with("...[truncated]"));
            assert!(truncated.len() <= MAX_LOG_MESSAGE_BYTES + "...[truncated]".len());
            assert_eq!(&truncated[..MAX_LOG_MESSAGE_BYTES - 1], "a".repeat(MAX_LOG_MESSAGE_BYTES - 1));
        }

        #[test]
        fn grow_failure_preserves_existing_art_for_subsequent_growths() {
            let desc = r#"
[grid]
layout = "orthogonal"
step = [8, 8]
[images.a]
source = "solid:1,2,3,255:8x8"
[sheets.a]
image = "a"
cell = [8, 8]
group = "A"
[[layers]]
name = "l"
sets = ["A/*", "B@*"]
"#;
            let a1 = scene::wire::Assets { generation: 1, description: desc.into(), ..Default::default() };
            let (compiled, growing, _) = compile_with_cache_dir(&a1, vec![], 256, None, &|| false)
                .unwrap_or_else(|e| panic!("{e}"));
            let mut art: Option<Art> = Some((
                compiled.without_pixels(),
                1,
                civ3_ui::cache_writer::ArtGrowing::Ready(growing),
            ));
            let mut loader_cache: LoaderCache = None;

            // A missing image degrades gracefully into an unavailable placeholder
            // (preserving `art` and subsequent growths), and a failing growth
            // (invalid TOML) returns `Err` without poisoning `art`.
            let missing = scene::wire::Assets {
                generation: 2,
                append: true,
                description: "[images.missing]\nsource = \"no_such_file.pcx\"\n[sheets.missing]\nimage = \"missing\"\ncell = [8, 8]\ngroup = \"B@bad\"\n".into(),
                ..Default::default()
            };
            assert!(grow(&missing, &|| false, &mut art, &mut loader_cache).is_ok());
            assert!(art.is_some(), "missing image growth must preserve existing art");

            let bad = scene::wire::Assets {
                generation: 3,
                append: true,
                description: "[sheets.bad]\nimage = \"undefined_image\"\ncell = [8, 8]\ngroup = \"B@err\"\n".into(),
                ..Default::default()
            };
            assert!(grow(&bad, &|| false, &mut art, &mut loader_cache).is_err());
            assert!(art.is_some(), "transactional grow error must preserve existing art");

            // A valid subsequent growth succeeds against the intact art state.
            let good = scene::wire::Assets {
                generation: 4,
                append: true,
                description: "[images.b]\nsource = \"solid:9,9,9,255:4x4\"\n[sheets.b]\nimage = \"b\"\ncell = [4, 4]\ngroup = \"B@ok\"\n".into(),
                ..Default::default()
            };
            let (growth, _, _, _) = grow(&good, &|| false, &mut art, &mut loader_cache)
                .unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(growth.atlas.blits.len(), 1);
            assert!(art.is_some());
        }

        #[test]
        fn take_tables_queue_handles_buffer_sizing_roundtrip_parity_and_pruning() {
            let q = TableQueue::new();
            // Empty queue returns TAKE_TABLES_NONE cleanly.
            let (st, generation, kind, len) = q.take(64, |_| Ok(()));
            assert_eq!((st, generation, kind, len), (STATUS_SUCCESS, 0, TAKE_TABLES_NONE, 0));

            let desc = r#"
[grid]
layout = "orthogonal"
step = [8, 8]
[images.a]
source = "solid:10,20,30,255:8x8"
[sheets.a]
image = "a"
cell = [8, 8]
group = "A"
[[layers]]
name = "l"
sets = ["A/*", "B@*"]
"#;
            let a1 = scene::wire::Assets { generation: 1, description: desc.into(), ..Default::default() };
            let (compiled, growing, _) = compile_with_cache_dir(&a1, vec![], 256, None, &|| false)
                .unwrap_or_else(|e| panic!("{e}"));
            let encoded_whole = render_desc::cache::encode_compiled_tables(&compiled.without_pixels(), &growing);
            let mut art: Option<Art> = Some((
                compiled.without_pixels(),
                1,
                civ3_ui::cache_writer::ArtGrowing::Ready(growing),
            ));
            let mut loader_cache: LoaderCache = None;
            let a2 = scene::wire::Assets {
                generation: 2,
                append: true,
                description: "[images.b]\nsource = \"solid:40,50,60,255:4x4\"\n[sheets.b]\nimage = \"b\"\ncell = [4, 4]\ngroup = \"B@x\"\n".into(),
                ..Default::default()
            };
            let (growth, delta, _, _) = grow(&a2, &|| false, &mut art, &mut loader_cache)
                .unwrap_or_else(|e| panic!("{e}"));
            let encoded_growth = render_desc::cache::encode_growth_tables(&growth, &delta);

            q.push(1, TAKE_TABLES_WHOLE, encoded_whole.clone());
            q.push(2, TAKE_TABLES_GROWTH, encoded_growth.clone());

            // 1. STATUS_BUFFER_TOO_SMALL reports exact length without consuming the entry.
            let (st, generation, kind, len) = q.take(4, |_| panic!("must not write on short buffer"));
            assert_eq!(st, STATUS_BUFFER_TOO_SMALL);
            assert_eq!((generation, kind, len as usize), (1, TAKE_TABLES_WHOLE, encoded_whole.len()));

            // 2. Retry with sufficient capacity consumes gen 1 and roundtrips bit-identically.
            let mut got_whole = Vec::new();
            let (st, generation, kind, len) = q.take(len as usize, |b| {
                got_whole = b.to_vec();
                Ok(())
            });
            assert_eq!((st, generation, kind, len as usize), (STATUS_SUCCESS, 1, TAKE_TABLES_WHOLE, encoded_whole.len()));
            let loader = Civ3Loader::new(GameFiles::with_roots(Vec::new()));
            let (mut dec_c, mut dec_g) = render_desc::cache::decode_compiled_tables(&got_whole, &loader).unwrap();
            assert!(!dec_g.pixels());
            assert_eq!(dec_c.sprite_names, compiled.sprite_names);
            assert_eq!(dec_c.atlas.sprites, compiled.atlas.sprites);

            // 3. Gen 2 growth roundtrips bit-identically and applies cleanly.
            let mut got_growth = Vec::new();
            let (st, generation, kind, _) = q.take(encoded_growth.len(), |b| {
                got_growth = b.to_vec();
                Ok(())
            });
            assert_eq!((st, generation, kind), (STATUS_SUCCESS, 2, TAKE_TABLES_GROWTH));
            let (dec_growth, dec_delta) = render_desc::cache::decode_growth_tables(&got_growth, &loader).unwrap();
            dec_g.apply_cached_delta(dec_delta);
            dec_c.apply(&dec_growth);
            assert_eq!(dec_c.value("l", "B@x/0"), Some(2));
            assert_eq!(dec_c.sprite_names.len(), 2);

            // 4. Superseded-generation pruning: pushing a newer Whole prunes older Whole/Growth/Failed.
            q.push(3, TAKE_TABLES_WHOLE, vec![1, 2, 3]);
            q.push(4, TAKE_TABLES_GROWTH, vec![4, 5]);
            q.push(5, TAKE_TABLES_FAILED, Vec::new());
            q.push(6, TAKE_TABLES_WHOLE, vec![6, 7, 8, 9]);
            let mut got = Vec::new();
            let (st, generation, kind, len) = q.take(16, |b| {
                got = b.to_vec();
                Ok(())
            });
            assert_eq!((st, generation, kind, len), (STATUS_SUCCESS, 6, TAKE_TABLES_WHOLE, 4));
            assert_eq!(got, vec![6, 7, 8, 9]);
            let (st, _, kind, _) = q.take(16, |_| Ok(()));
            assert_eq!((st, kind), (STATUS_SUCCESS, TAKE_TABLES_NONE));
        }

        #[test]
        fn overlay_compile_reuses_immutable_base_across_back_to_back_scenario_switches() {
            let tmp = std::env::temp_dir().join(format!("civ3r-native-overlay-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&tmp);
            let base_dir = tmp.join("base");
            let scen_a = tmp.join("scen_a");
            let scen_b = tmp.join("scen_b");
            std::fs::create_dir_all(&base_dir).unwrap();
            std::fs::create_dir_all(&scen_a).unwrap();
            std::fs::create_dir_all(&scen_b).unwrap();

            let write_pcx = |path: &std::path::Path, rgb: [u8; 3]| {
                let mut pal = civ3_assets::Palette::default();
                pal.0[1] = civ3_assets::Rgb(rgb[0], rgb[1], rgb[2]);
                let img = civ3_assets::pcx::Indexed { width: 8, height: 8, pixels: vec![1u8; 64], palette: pal };
                std::fs::write(path, civ3_assets::pcx::encode(&img)).unwrap();
            };
            write_pcx(&base_dir.join("unchanged.pcx"), [10, 20, 30]);
            write_pcx(&base_dir.join("override.pcx"), [40, 50, 60]);
            write_pcx(&scen_a.join("override.pcx"), [200, 10, 10]);
            write_pcx(&scen_b.join("override.pcx"), [10, 200, 10]);

            let desc_text = r#"
[grid]
layout = "orthogonal"
step = [8, 8]
[images.u]
source = "unchanged.pcx"
[images.o]
source = "override.pcx"
[sheets.u]
image = "u"
cell = [8, 8]
[sheets.o]
image = "o"
cell = [8, 8]
"#;
            let a1 = scene::wire::Assets {
                generation: 1,
                roots: vec![base_dir.to_string_lossy().into_owned()],
                description: desc_text.into(),
                ..Default::default()
            };
            let mut loader_cache: LoaderCache = None;
            let WholeOutcome::Whole { compiled: base_c, growing: base_g, .. } =
                compile_whole_or_overlay(&a1, &|| false, &mut loader_cache, None, 0).unwrap_or_else(|e| panic!("{e}"))
            else {
                panic!("initial compile must be Whole");
            };
            let base_tables = base_c.without_pixels();
            let cloned_g = civ3_ui::cache_writer::clone_base_growing(
                &base_tables,
                &base_g,
                &loader_cache.as_ref().unwrap().1,
            )
            .expect("base growing snapshot");
            let base = ResidentBase {
                generation: 1,
                page_size: base_c.atlas.page_size,
                tables: base_tables,
                growing: cloned_g,
            };

            // Scenario A overlays on top of base generation 1.
            let a2 = scene::wire::Assets {
                generation: 2,
                roots: vec![scen_a.to_string_lossy().into_owned(), base_dir.to_string_lossy().into_owned()],
                description: desc_text.into(),
                ..Default::default()
            };
            let WholeOutcome::Overlay { overlay: ov_a, .. } =
                compile_whole_or_overlay(&a2, &|| false, &mut loader_cache, Some(&base), 1).unwrap_or_else(|e| panic!("{e}"))
            else {
                panic!("scenario A must compile as Overlay");
            };
            assert_eq!(ov_a.base_generation, 1);
            assert!(ov_a.overlay.base_index_pages >= 1);
            // Unchanged sheet points to immutable base page 0; overridden sheet packs onto overlay page >= base_index_pages.
            let u_a = ov_a.compiled.atlas.sprites[ov_a.compiled.sprite("u/0").unwrap().0 as usize];
            let o_a = ov_a.compiled.atlas.sprites[ov_a.compiled.sprite("o/0").unwrap().0 as usize];
            assert!(u_a.page < ov_a.overlay.base_index_pages);
            assert!(o_a.page >= ov_a.overlay.base_index_pages);

            // Scenario B ALSO overlays cleanly on the SAME immutable base generation 1 (no page leak).
            let a3 = scene::wire::Assets {
                generation: 3,
                roots: vec![scen_b.to_string_lossy().into_owned(), base_dir.to_string_lossy().into_owned()],
                description: desc_text.into(),
                ..Default::default()
            };
            let WholeOutcome::Overlay { overlay: ov_b, .. } =
                compile_whole_or_overlay(&a3, &|| false, &mut loader_cache, Some(&base), 2).unwrap_or_else(|e| panic!("{e}"))
            else {
                panic!("scenario B must compile as Overlay");
            };
            assert_eq!(ov_b.base_generation, 1);
            assert_eq!(ov_b.overlay.base_index_pages, ov_a.overlay.base_index_pages);
            assert_eq!(ov_b.overlay.index_pages, ov_a.overlay.index_pages);

            let _ = std::fs::remove_dir_all(&tmp);
        }

        #[test]
        fn table_queue_tracks_ready_flag_epoch_and_publish_status_zero_byte_probe() {
            let q = TableQueue::new();
            assert!(!q.has_ready());
            assert_eq!(q.epoch(), 0);

            q.push(1, TAKE_TABLES_WHOLE, vec![1, 2, 3, 4]);
            assert!(q.has_ready());
            assert_eq!(q.epoch(), 1);

            // Buffer too small does NOT consume entry or clear ready flag.
            let (st, generation, kind, len) = q.take(2, |_| Ok(()));
            assert_eq!((st, generation, kind, len), (STATUS_BUFFER_TOO_SMALL, 1, TAKE_TABLES_WHOLE, 4));
            assert!(q.has_ready());

            let mut out = Vec::new();
            let (st, generation, kind, len) = q.take(16, |b| {
                out = b.to_vec();
                Ok(())
            });
            assert_eq!((st, generation, kind, len), (STATUS_SUCCESS, 1, TAKE_TABLES_WHOLE, 4));
            assert_eq!(out, vec![1, 2, 3, 4]);
            assert!(!q.has_ready());

            // Zero-byte `publish_status` probe succeeds without a viewer or scene buffer.
            let mut probe = PublishStatus::default();
            assert_eq!(publish_status(&mut probe), STATUS_SUCCESS);
            assert_eq!(probe.in_flight, 0);
            assert_eq!(probe.flags & PIGGYBACK_BUSY, 0);
        }

        #[test]
        fn read_wire_into_validates_empty_null_overflow_and_oversize() {
            let mut buf = Vec::new();
            assert_eq!(read_wire_into(&mut buf, Buffer32 { addr: 0, len: 0 }).unwrap(), &[]);
            assert_eq!(buf.capacity(), 0);

            // Null address with non-zero length rejected before resizing.
            let err = read_wire_into(&mut buf, Buffer32 { addr: 0, len: 16 }).unwrap_err();
            assert_eq!(err.source.kind(), std::io::ErrorKind::InvalidInput);
            assert_eq!(buf.capacity(), 0);

            // 32-bit address wraparound rejected before resizing.
            let err = read_wire_into(&mut buf, Buffer32 { addr: u32::MAX - 4, len: 16 }).unwrap_err();
            assert_eq!(err.source.kind(), std::io::ErrorKind::InvalidInput);
            assert_eq!(buf.capacity(), 0);

            // Oversize (> MAX_BUFFER_LEN) rejected before resizing.
            let err = read_wire_into(
                &mut buf,
                Buffer32 { addr: 0x1000, len: wine_unixlib::unix::MAX_BUFFER_LEN + 1 },
            )
            .unwrap_err();
            assert_eq!(err.source.kind(), std::io::ErrorKind::InvalidInput);
            assert_eq!(buf.capacity(), 0);
        }

        #[test]
        fn rate_limiter_emits_first_then_counts_suppressed() {
            let limiter = RateLimiter::new();
            assert_eq!(limiter.check(60_000), Some(0));
            assert_eq!(limiter.check(60_000), None);
            assert_eq!(limiter.check(60_000), None);
            assert_eq!(limiter.check(0), Some(2));
            assert_eq!(limiter.check(0), Some(0));
        }

        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        struct LowGuestMem {
            ptr: *mut u8,
            len: usize,
            used: usize,
        }

        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        impl LowGuestMem {
            fn new(len: usize) -> Self {
                const PROT_READ: i32 = 1;
                const PROT_WRITE: i32 = 2;
                const MAP_PRIVATE: i32 = 0x02;
                const MAP_ANONYMOUS: i32 = 0x20;
                const MAP_32BIT: i32 = 0x40;
                unsafe extern "C" {
                    fn mmap(
                        addr: *mut core::ffi::c_void,
                        len: usize,
                        prot: i32,
                        flags: i32,
                        fd: i32,
                        offset: isize,
                    ) -> *mut core::ffi::c_void;
                }
                // SAFETY: anonymous private mapping below 4 GiB for testing `Buffer32` reads.
                let raw = unsafe {
                    mmap(
                        core::ptr::null_mut(),
                        len,
                        PROT_READ | PROT_WRITE,
                        MAP_PRIVATE | MAP_ANONYMOUS | MAP_32BIT,
                        -1,
                        0,
                    )
                };
                assert_ne!(raw, usize::MAX as *mut core::ffi::c_void, "MAP_32BIT mmap failed");
                assert!(u32::try_from(raw as usize).is_ok(), "mapping must fit in 32-bit address");
                Self { ptr: raw.cast::<u8>(), len, used: 0 }
            }

            fn write(&mut self, data: &[u8]) -> Buffer32 {
                assert!(
                    self.used.checked_add(data.len()).is_some_and(|end| end <= self.len),
                    "LowGuestMem exhausted"
                );
                let dst = unsafe { self.ptr.add(self.used) };
                // SAFETY: `dst..dst+data.len()` lies within the mapped writable range.
                unsafe {
                    core::ptr::copy_nonoverlapping(data.as_ptr(), dst, data.len());
                }
                self.used += data.len();
                Buffer32 { addr: dst as usize as u32, len: data.len() as u32 }
            }
        }

        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        impl Drop for LowGuestMem {
            fn drop(&mut self) {
                unsafe extern "C" {
                    fn munmap(addr: *mut core::ffi::c_void, len: usize) -> i32;
                }
                // SAFETY: unmaps the mapping created in `LowGuestMem::new`.
                let _ = unsafe { munmap(self.ptr.cast(), self.len) };
            }
        }

        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        #[test]
        fn read_wire_into_grows_shrinks_and_caps_capacity_from_empty_vec() {
            let mut guest = LowGuestMem::new(16 * 1024);
            let mut buf = Vec::new();
            assert_eq!(buf.len(), 0);
            assert_eq!(buf.capacity(), 0);

            // Empty payload with non-null low address.
            let empty_src = guest.write(&[]);
            assert_eq!(read_wire_into(&mut buf, empty_src).unwrap(), &[]);

            // Growth 0 -> N.
            let payload_n: Vec<u8> = (0..128u8).map(|i| i.wrapping_mul(3).wrapping_add(1)).collect();
            let src_n = guest.write(&payload_n);
            assert_eq!(read_wire_into(&mut buf, src_n).unwrap(), payload_n.as_slice());
            assert_eq!(buf.len(), payload_n.len());

            // Subsequent smaller M < N returns exact M bytes with no stale tail.
            let payload_m: Vec<u8> = (0..29u8).map(|i| 0xA0u8.wrapping_add(i)).collect();
            let src_m = guest.write(&payload_m);
            assert_eq!(read_wire_into(&mut buf, src_m).unwrap(), payload_m.as_slice());
            assert_eq!(buf.len(), payload_m.len());

            // Subsequent larger K > N grows cleanly and matches byte-for-byte.
            let payload_k: Vec<u8> = (0..4096usize).map(|i| (i * 7 + 13) as u8).collect();
            let src_k = guest.write(&payload_k);
            assert_eq!(read_wire_into(&mut buf, src_k).unwrap(), payload_k.as_slice());
            assert_eq!(buf.len(), payload_k.len());

            // Oversize (> MAX_BUFFER_LEN) rejected cleanly without disturbing subsequent reads.
            let err = read_wire_into(
                &mut buf,
                Buffer32 { addr: src_k.addr, len: wine_unixlib::unix::MAX_BUFFER_LEN + 1 },
            )
            .unwrap_err();
            assert_eq!(err.source.kind(), std::io::ErrorKind::InvalidInput);

            // Retained capacity above 16 MiB shrinks when a smaller payload arrives.
            let mut spike_buf = Vec::with_capacity(SCENE_WIRE_BUF_MAX_RETAINED_CAP + 4096);
            assert!(spike_buf.capacity() > SCENE_WIRE_BUF_MAX_RETAINED_CAP);
            assert_eq!(read_wire_into(&mut spike_buf, src_m).unwrap(), payload_m.as_slice());
            assert!(spike_buf.capacity() <= SCENE_WIRE_BUF_MAX_RETAINED_CAP);
        }

        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        #[test]
        fn publish_and_push_succeed_from_fresh_empty_scene_wire_buf_and_report_read_errors() {
            // Run on fresh threads so thread-local `SCENE_WIRE_BUF` starts as `Vec::new()` (len 0).
            std::thread::spawn(|| {
                let mut guest = LowGuestMem::new(16 * 1024);
                let (driver, mut display) = scene::connect();

                // 0 -> N: initial non-empty scene update batch.
                let first_updates = vec![
                    scene::Update::Assets(3),
                    scene::Update::Tick(42),
                    scene::Update::World {
                        shape: scene::WorldShape { cols: 2, rows: 2, wrap_x: false, wrap_y: false },
                        layers: vec![scene::LayerCells {
                            values: vec![1, 2, 3, 4],
                            phases: None,
                            offsets: None,
                        }],
                    },
                ];
                let bytes_n = scene::wire::encode_updates(&first_updates);
                let buf_n = guest.write(&bytes_n);
                assert_eq!(publish_scene_buffer_to(buf_n, Some(&driver)), STATUS_SUCCESS);
                assert!(display.receive(std::time::Duration::ZERO));
                assert_eq!(display.scene().assets, 3);
                assert_eq!(display.scene().tick, 42);
                assert_eq!(display.scene().layers[0].values, vec![1, 2, 3, 4]);

                // M < N: smaller subsequent update batch.
                let bytes_m = scene::wire::encode_updates(&[scene::Update::Tick(43)]);
                assert!(bytes_m.len() < bytes_n.len());
                let buf_m = guest.write(&bytes_m);
                assert_eq!(publish_scene_buffer_to(buf_m, Some(&driver)), STATUS_SUCCESS);
                assert!(display.receive(std::time::Duration::ZERO));
                assert_eq!(display.scene().tick, 43);

                // K > N: larger subsequent update batch.
                let large_cells: Vec<(u32, u32, u32)> =
                    (0..200u32).map(|i| (0, i % 4, i + 10)).collect();
                let bytes_k = scene::wire::encode_updates(&[
                    scene::Update::Cells(large_cells),
                    scene::Update::Tick(44),
                ]);
                assert!(bytes_k.len() > bytes_n.len());
                let buf_k = guest.write(&bytes_k);
                assert_eq!(publish_scene_buffer_to(buf_k, Some(&driver)), STATUS_SUCCESS);
                assert!(display.receive(std::time::Duration::ZERO));
                assert_eq!(display.scene().tick, 44);

                // Public `publish_scene_buffer` without a started viewer decodes cleanly and
                // returns `STATUS_UNSUCCESSFUL` rather than failing read with `STATUS_INVALID_PARAMETER`.
                assert_eq!(publish_scene_buffer(buf_m), STATUS_UNSUCCESSFUL);

                // Oversize buffer returns `STATUS_INVALID_PARAMETER` and records `SceneTransfer`.
                let key = render_errors::key_hash(
                    render_errors::Kind::SceneTransfer,
                    "reading updates from the bridge",
                );
                let before = render_errors::ERRORS.count_of(key);
                assert_eq!(
                    publish_scene_buffer_to(
                        Buffer32 { addr: buf_m.addr, len: wine_unixlib::unix::MAX_BUFFER_LEN + 1 },
                        Some(&driver),
                    ),
                    STATUS_INVALID_PARAMETER,
                );
                assert!(render_errors::ERRORS.count_of(key) > before);
            })
            .join()
            .unwrap();

            // Fresh thread for `push` starting from empty `SCENE_WIRE_BUF`.
            std::thread::spawn(|| {
                let mut guest = LowGuestMem::new(16 * 1024);
                let (driver, mut display) = scene::connect();

                let walk_n = scene::Walk {
                    key: 7,
                    serial: 1,
                    origin: (64, 32),
                    tiles: vec![
                        scene::WalkTile { start_ms: 10, way: (64, 32), ms: 100 },
                        scene::WalkTile { start_ms: 110, way: (128, 64), ms: 100 },
                    ],
                    planned: 0,
                };
                let bytes_n = scene::wire::encode_updates(&[scene::Update::Walk(walk_n)]);
                let buf_n = guest.write(&bytes_n);
                assert_eq!(push_scene_buffer_to(buf_n, Some(&driver)), STATUS_SUCCESS);
                assert!(display.receive(std::time::Duration::ZERO));
                let (walk, _) = display.walk(7).expect("walk 7 delivered");
                assert_eq!(walk.key, 7);
                assert_eq!(walk.tiles.len(), 2);

                // Smaller M < N pushed update.
                let bytes_m = scene::wire::encode_updates(&[scene::Update::Tick(99)]);
                assert!(bytes_m.len() < bytes_n.len());
                let buf_m = guest.write(&bytes_m);
                assert_eq!(push_scene_buffer_to(buf_m, Some(&driver)), STATUS_SUCCESS);
                assert!(display.receive(std::time::Duration::ZERO));
                assert_eq!(display.scene().tick, 99);

                // Larger K > N pushed update.
                let long_walk = scene::Walk {
                    key: 8,
                    serial: 2,
                    origin: (0, 0),
                    tiles: (0..32)
                        .map(|i| scene::WalkTile { start_ms: i * 10, way: (i as i32, i as i32), ms: 10 })
                        .collect(),
                    planned: 0,
                };
                let bytes_k = scene::wire::encode_updates(&[scene::Update::Walk(long_walk)]);
                assert!(bytes_k.len() > bytes_n.len());
                let buf_k = guest.write(&bytes_k);
                assert_eq!(push_scene_buffer_to(buf_k, Some(&driver)), STATUS_SUCCESS);
                assert!(display.receive(std::time::Duration::ZERO));
                let (walk8, _) = display.walk(8).expect("walk 8 delivered");
                assert_eq!(walk8.tiles.len(), 32);

                // Public `push` without a started viewer decodes cleanly (`STATUS_UNSUCCESSFUL`).
                let mut args = Publish { scene: buf_m };
                assert_eq!(push(&mut args), STATUS_UNSUCCESSFUL);

                // Invalid/oversize push fails with `STATUS_INVALID_PARAMETER` and records `SceneTransfer`.
                let key = render_errors::key_hash(
                    render_errors::Kind::SceneTransfer,
                    "reading pushed updates from the bridge",
                );
                let before = render_errors::ERRORS.count_of(key);
                assert_eq!(
                    push_scene_buffer_to(
                        Buffer32 { addr: 0, len: 32 },
                        Some(&driver),
                    ),
                    STATUS_INVALID_PARAMETER,
                );
                assert!(render_errors::ERRORS.count_of(key) > before);
            })
            .join()
            .unwrap();
        }
    }
}

#[cfg(not(target_arch = "x86"))]
use unix_side::{assets, audio, input, limits, publish, publish_status, push, source_sample, status, steam, take_log, take_tables, uploaded};

#[cfg(not(target_arch = "x86"))]
wine_unixlib::unix_call_table![assets, publish, input, take_log, status, limits, uploaded, push, source_sample, audio, steam, take_tables, publish_status];
