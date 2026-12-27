//! Bounded, lock-free asynchronous disk cache writer (`civ3r-cache-writer`) for
//! `.rdcache` (whole atlas) and `.rdgrow` (incremental growth) files.
//!
//! Moves input-file `stat` stamping, LZ4 compression, atomic file writes, and
//! directory pruning completely off the art compilation thread so `Arc<Compiled>`
//! and `Arc<Growth>` reach the viewer with 0 ms disk-I/O blocking.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::Duration;

use render_desc::cache::GrowingDelta;
use render_desc::{Compiled, Growing, Growth};

/// Default maximum pending cache write jobs kept in the bounded queue.
pub const DEFAULT_MAX_PENDING: usize = 8;

/// Background cache compression thread cap so async `.rdcache` / `.rdgrow`
/// writes never contend with interactive rendering or art compilation.
pub const CACHE_WRITER_THREADS: usize = 2;

/// Creates an empty placeholder [`Growing`] (0 pages, 0 sprites) so a caller
/// can extract `CompiledOverlay::growing` before wrapping the overlay in `Arc`
/// for `tile_viewer::Assets`.
pub fn empty_growing(loader: &dyn render_desc::ImageLoader) -> Growing {
    render_desc::Description::parse("grid = { layout = \"orthogonal\", step = [1, 1] }")
        .expect("empty placeholder description parses")
        .compile_growing(loader, 64, false)
        .expect("empty placeholder compiles")
        .1
}

/// Snapshots a `pixels = true` base [`Growing`] (preserving exact `shelves`,
/// `base_sheets`, `base_font_sheets`, `texels`, and `rows`) without copying
/// any atlas pixel pages, so an immutable resident base survives later
/// growths on the live `Growing`.
pub fn clone_base_growing(
    tables: &Compiled,
    growing: &Growing,
    loader: &dyn render_desc::ImageLoader,
) -> Option<Growing> {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "civ3r-base-grow-{}-{seq}.rdcache",
        std::process::id()
    ));
    let key = 0xB45E_0000_0000_0000u64 ^ seq;
    let cloned = (|| {
        render_desc::cache::write_cache_stamped_with_threads(&path, key, &[], tables, growing, 1).ok()?;
        let (_, g) = render_desc::cache::read_cache_stamped_with_threads(&path, key, loader, 1, |_| true)?;
        Some(g)
    })();
    let _ = std::fs::remove_file(&path);
    cloned
}

/// Holds a [`Growing`] either directly on the art thread or temporarily lent to
/// [`CacheWriter`] while a `.rdcache` file is being serialized off-thread.
pub enum ArtGrowing {
    Ready(Growing),
    Writing(mpsc::Receiver<Growing>),
}

impl ArtGrowing {
    /// Returns a mutable reference to the underlying [`Growing`], waiting only
    /// if a background `.rdcache` write has not yet returned it.
    pub fn get_mut(&mut self) -> Option<&mut Growing> {
        if let Self::Writing(rx) = self {
            match rx.recv() {
                Ok(growing) => *self = Self::Ready(growing),
                Err(_) => return None,
            }
        }
        match self {
            Self::Ready(g) => Some(g),
            Self::Writing(_) => unreachable!(),
        }
    }

    /// Consumes this wrapper and returns the owned [`Growing`].
    pub fn into_inner(self) -> Option<Growing> {
        match self {
            Self::Ready(g) => Some(g),
            Self::Writing(rx) => rx.recv().ok(),
        }
    }
}

/// Ensures a lent [`Growing`] is always returned to the art thread on drop,
/// even if the write is skipped, dropped on overflow, or aborted.
struct ReturnGrowing {
    growing: Option<Growing>,
    tx: mpsc::SyncSender<Growing>,
}

impl ReturnGrowing {
    fn as_ref(&self) -> Option<&Growing> {
        self.growing.as_ref()
    }

    fn take_back(mut self) -> Growing {
        self.growing.take().expect("ReturnGrowing still owns Growing")
    }
}

impl Drop for ReturnGrowing {
    fn drop(&mut self) {
        if let Some(g) = self.growing.take() {
            let _ = self.tx.try_send(g);
        }
    }
}

enum Task {
    Whole {
        epoch: u64,
        dir: PathBuf,
        path: PathBuf,
        key_u64: u64,
        paths: Vec<PathBuf>,
        compiled: Arc<Compiled>,
        growing: ReturnGrowing,
        max_files: usize,
        label: &'static str,
    },
    Growth {
        epoch: u64,
        dir: PathBuf,
        path: PathBuf,
        key_u64: u64,
        paths: Vec<PathBuf>,
        growth: Arc<Growth>,
        delta: GrowingDelta,
        max_files: usize,
        label: &'static str,
    },
    Flush(mpsc::SyncSender<()>),
}

impl Task {
    fn epoch(&self) -> Option<u64> {
        match self {
            Self::Whole { epoch, .. } | Self::Growth { epoch, .. } => Some(*epoch),
            Self::Flush(_) => None,
        }
    }
}

/// Asynchronous bounded background writer for `.rdcache` and `.rdgrow` files.
pub struct CacheWriter {
    tx: mpsc::SyncSender<Task>,
    whole_epoch: Arc<AtomicU64>,
    aborted: Arc<AtomicBool>,
}

impl CacheWriter {
    /// Spawns a dedicated `civ3r-cache-writer` thread with a bounded queue of
    /// `max_pending` write jobs. `on_start` runs once on the worker thread
    /// before handling tasks (e.g. lowering OS thread priority / blocking
    /// signals).
    pub fn spawn(max_pending: usize, on_start: Option<fn()>) -> std::io::Result<Self> {
        let cap = max_pending.max(1);
        // Channel capacity leaves headroom for a flush token and rapid bursts;
        // the worker drains bursts and drops oldest entries past `cap`.
        let (tx, rx) = mpsc::sync_channel::<Task>(cap.saturating_mul(2).max(4));
        let whole_epoch = Arc::new(AtomicU64::new(0));
        let aborted = Arc::new(AtomicBool::new(false));
        let epoch_ref = Arc::clone(&whole_epoch);
        let abort_ref = Arc::clone(&aborted);
        std::thread::Builder::new()
            .name("civ3r-cache-writer".into())
            .spawn(move || {
                if let Some(init) = on_start {
                    init();
                }
                worker_loop(rx, cap, epoch_ref, abort_ref);
            })?;
        Ok(Self { tx, whole_epoch, aborted })
    }

    /// Process-wide cache writer singleton, lazily started on first use.
    pub fn global(on_start: Option<fn()>) -> Option<&'static Self> {
        static WRITER: OnceLock<Option<CacheWriter>> = OnceLock::new();
        WRITER
            .get_or_init(|| match Self::spawn(DEFAULT_MAX_PENDING, on_start) {
                Ok(w) => Some(w),
                Err(e) => {
                    log::warn!("civ3r-cache-writer: failed to start background thread: {e}");
                    None
                }
            })
            .as_ref()
    }

    /// Current whole-compile epoch (bumped whenever a newer whole compile starts
    /// or is enqueued, causing superseded writes in the queue to be skipped).
    pub fn current_epoch(&self) -> u64 {
        self.whole_epoch.load(Ordering::Acquire)
    }

    /// Marks any queued writes from older epochs as superseded without blocking.
    pub fn bump_epoch(&self) -> u64 {
        self.whole_epoch.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Enqueues a whole-atlas `.rdcache` write asynchronously (0 ms blocking).
    /// Returns [`ArtGrowing::Writing`] on enqueue, or [`ArtGrowing::Ready`]
    /// immediately if the bounded queue is full or the writer stopped.
    #[allow(clippy::too_many_arguments)]
    pub fn enqueue_whole(
        &self,
        dir: PathBuf,
        path: PathBuf,
        key_u64: u64,
        paths: Vec<PathBuf>,
        compiled: Arc<Compiled>,
        growing: Growing,
        max_files: usize,
        label: &'static str,
    ) -> ArtGrowing {
        if self.aborted.load(Ordering::Acquire) {
            return ArtGrowing::Ready(growing);
        }
        let epoch = self.bump_epoch();
        let (ret_tx, ret_rx) = mpsc::sync_channel(1);
        let task = Task::Whole {
            epoch,
            dir,
            path,
            key_u64,
            paths,
            compiled,
            growing: ReturnGrowing { growing: Some(growing), tx: ret_tx },
            max_files,
            label,
        };
        match self.tx.try_send(task) {
            Ok(()) => ArtGrowing::Writing(ret_rx),
            Err(mpsc::TrySendError::Full(Task::Whole { growing, .. }))
            | Err(mpsc::TrySendError::Disconnected(Task::Whole { growing, .. })) => {
                log::debug!("{label}: atlas cache writer queue full; skipping disk cache write");
                ArtGrowing::Ready(growing.take_back())
            }
            Err(_) => unreachable!(),
        }
    }

    /// Enqueues an incremental `.rdgrow` write asynchronously (0 ms blocking).
    /// Drops the write silently if the bounded queue is full or superseded.
    #[allow(clippy::too_many_arguments)]
    pub fn enqueue_growth(
        &self,
        epoch: u64,
        dir: PathBuf,
        path: PathBuf,
        key_u64: u64,
        paths: Vec<PathBuf>,
        growth: Arc<Growth>,
        delta: GrowingDelta,
        max_files: usize,
        label: &'static str,
    ) -> bool {
        if self.aborted.load(Ordering::Acquire) || epoch < self.current_epoch() {
            return false;
        }
        let task = Task::Growth {
            epoch,
            dir,
            path,
            key_u64,
            paths,
            growth,
            delta,
            max_files,
            label,
        };
        match self.tx.try_send(task) {
            Ok(()) => true,
            Err(mpsc::TrySendError::Full(_)) => {
                log::debug!("{label}: growth cache writer queue full; skipping disk cache write");
                false
            }
            Err(mpsc::TrySendError::Disconnected(_)) => false,
        }
    }

    /// Waits up to `timeout` for all currently queued cache writes to finish.
    pub fn flush(&self, timeout: Duration) -> bool {
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if self.tx.send(Task::Flush(ack_tx)).is_err() {
            return false;
        }
        ack_rx.recv_timeout(timeout).is_ok()
    }

    /// Aborts any queued cache writes so the background thread exits promptly.
    pub fn abort(&self) {
        self.aborted.store(true, Ordering::Release);
    }
}

fn worker_loop(
    rx: mpsc::Receiver<Task>,
    max_pending: usize,
    whole_epoch: Arc<AtomicU64>,
    aborted: Arc<AtomicBool>,
) {
    let mut queue: VecDeque<Task> = VecDeque::new();
    let mut disconnected = false;
    loop {
        if aborted.load(Ordering::Acquire) {
            queue.clear();
            break;
        }
        while let Ok(task) = rx.try_recv() {
            queue.push_back(task);
        }
        if queue.is_empty() {
            if disconnected {
                break;
            }
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(task) => queue.push_back(task),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            while let Ok(task) = rx.try_recv() {
                queue.push_back(task);
            }
        }
        // Drop superseded writes first, then drop oldest writes if over cap,
        // preserving flush barriers in order.
        let latest = whole_epoch.load(Ordering::Acquire);
        queue.retain(|t| t.epoch().is_none_or(|e| e >= latest));
        let mut write_count = queue.iter().filter(|t| t.epoch().is_some()).count();
        if write_count > max_pending {
            let mut drop_n = write_count - max_pending;
            queue.retain(|t| {
                if drop_n > 0 && t.epoch().is_some() {
                    drop_n -= 1;
                    write_count -= 1;
                    false
                } else {
                    true
                }
            });
            let _ = write_count;
        }
        let Some(task) = queue.pop_front() else {
            continue;
        };
        if aborted.load(Ordering::Acquire) {
            queue.clear();
            break;
        }
        match task {
            Task::Flush(ack) => {
                let _ = ack.try_send(());
            }
            Task::Whole { epoch, dir, path, key_u64, paths, compiled, growing, max_files, label } => {
                if epoch < whole_epoch.load(Ordering::Acquire) {
                    drop(growing);
                    continue;
                }
                let stamps = crate::viewer::collect_file_stamps(&paths);
                if aborted.load(Ordering::Acquire) || epoch < whole_epoch.load(Ordering::Acquire) {
                    drop(growing);
                    continue;
                }
                if let Some(g) = growing.as_ref() {
                    if let Err(e) = render_desc::cache::write_cache_stamped_with_threads(
                        &path,
                        key_u64,
                        &stamps,
                        &compiled,
                        g,
                        CACHE_WRITER_THREADS,
                    ) {
                        log::warn!("{label}: writing atlas cache {}: {e}", path.display());
                    } else {
                        crate::viewer::prune_atlas_cache(&dir, max_files);
                    }
                }
                // Explicitly return `Growing` via Drop before continuing.
                drop(growing);
            }
            Task::Growth { epoch, dir, path, key_u64, paths, growth, delta, max_files, label } => {
                if epoch < whole_epoch.load(Ordering::Acquire) {
                    continue;
                }
                let stamps = crate::viewer::collect_file_stamps(&paths);
                if aborted.load(Ordering::Acquire) || epoch < whole_epoch.load(Ordering::Acquire) {
                    continue;
                }
                if let Err(e) = render_desc::cache::write_growth_cache_with_threads(
                    &path,
                    key_u64,
                    &stamps,
                    &growth,
                    &delta,
                    CACHE_WRITER_THREADS,
                ) {
                    log::warn!("{label}: writing growth cache {}: {e}", path.display());
                } else {
                    crate::viewer::prune_growth_cache(&dir, max_files);
                }
            }
        }
        match rx.try_recv() {
            Ok(next) => queue.push_back(next),
            Err(mpsc::TryRecvError::Disconnected) => disconnected = true,
            Err(mpsc::TryRecvError::Empty) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct SolidOnly;
    impl render_desc::ImageLoader for SolidOnly {
        fn load(&self, source: &str, _: &toml::Table) -> Result<Vec<tile_render::RgbaImage>, String> {
            Err(format!("unexpected file load: {source}"))
        }
    }

    #[test]
    fn async_cache_writer_persists_whole_and_growth_and_returns_growing() {
        let dir = std::env::temp_dir().join(format!("civ3-ui-cache-writer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let writer = CacheWriter::spawn(4, None).unwrap();

        let desc_text = "grid = { layout = \"orthogonal\", step = [8, 8] }\n\
            [images.a]\nsource = \"solid:10,20,30,255:8x8\"\n\
            [sheets.a]\nimage = \"a\"\ncell = [8, 8]\ngroup = \"A\"\n\
            [[layers]]\nname = \"l\"\nsets = [\"A/*\", \"B@*\"]\n";
        let desc = render_desc::Description::parse(desc_text).unwrap();
        let (compiled, growing) = desc.compile_growing_parallel(&SolidOnly, 2048, true).unwrap();
        let compiled = Arc::new(compiled);
        let whole_path = dir.join("whole.rdcache");
        let mut art_growing = writer.enqueue_whole(
            dir.clone(),
            whole_path.clone(),
            0x1234_5678,
            Vec::new(),
            Arc::clone(&compiled),
            growing,
            4,
            "test",
        );
        // Taking `Growing` back succeeds once the background writer finishes.
        let growing = art_growing.get_mut().expect("Growing returned after write");
        assert!(writer.flush(Duration::from_secs(5)));
        assert!(whole_path.is_file(), "whole .rdcache written asynchronously");

        let add = render_desc::Addition::parse(
            "[images.b]\nsource = \"solid:40,50,60,255:8x8\"\n\
             [sheets.b]\nimage = \"b\"\ncell = [8, 8]\ngroup = \"B@x\"\n",
        )
        .unwrap();
        let (growth, delta) = growing.grow_addition_with_delta_parallel(&compiled, add, &SolidOnly).unwrap();
        let growth_path = dir.join("step1.rdgrow");
        assert!(writer.enqueue_growth(
            writer.current_epoch(),
            dir.clone(),
            growth_path.clone(),
            0xdead_beef,
            Vec::new(),
            Arc::new(growth),
            delta,
            4,
            "test",
        ));
        assert!(writer.flush(Duration::from_secs(5)));
        assert!(growth_path.is_file(), "growth .rdgrow written asynchronously");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn superseded_epoch_skips_stale_growth_write() {
        let dir = std::env::temp_dir().join(format!("civ3-ui-cache-writer-sup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let writer = CacheWriter::spawn(4, None).unwrap();
        let old_epoch = writer.current_epoch();
        let _new_epoch = writer.bump_epoch();
        let desc = render_desc::Description::parse(
            "grid = { layout = \"orthogonal\", step = [8, 8] }\n\
             [images.a]\nsource = \"solid:10,20,30,255:8x8\"\n\
             [sheets.a]\nimage = \"a\"\ncell = [8, 8]\ngroup = \"A\"\n",
        )
        .unwrap();
        let (compiled, mut growing) = desc.compile_growing_parallel(&SolidOnly, 2048, true).unwrap();
        let add = render_desc::Addition::parse(
            "[images.b]\nsource = \"solid:40,50,60,255:8x8\"\n\
             [sheets.b]\nimage = \"b\"\ncell = [8, 8]\ngroup = \"B@x\"\n",
        )
        .unwrap();
        let (growth, delta) = growing.grow_addition_with_delta_parallel(&compiled, add, &SolidOnly).unwrap();
        let stale_path = dir.join("stale.rdgrow");
        assert!(!writer.enqueue_growth(
            old_epoch,
            dir.clone(),
            stale_path.clone(),
            1,
            Vec::new(),
            Arc::new(growth),
            delta,
            4,
            "test",
        ));
        assert!(writer.flush(Duration::from_secs(5)));
        assert!(!stale_path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
