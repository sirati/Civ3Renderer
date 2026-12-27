use crate::paths::PathMapper;
use civ3_assets::{GameFiles, loader::Civ3Loader};
use civ3_ui::cache_writer::{ArtGrowing, CacheWriter};
use scene::wire::Assets;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, mpsc};

const MAX_JOBS: usize = 8;
const MAX_BYTES: usize = viewer_transport::MAX_FRAME;
const ATLAS_CACHE_MAX_FILES: usize = 8;
const GROWTH_CACHE_MAX_FILES: usize = 64;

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

struct ResidentBase {
    generation: u64,
    page_size: u32,
    tables: render_desc::Compiled,
    growing: render_desc::Growing,
}

fn overlay_threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

fn compile_whole_with_loader_async(
    description: &str,
    loader: &Civ3Loader,
    max_page: u32,
    cache_dir: Option<PathBuf>,
    stop: &(dyn Fn() -> bool + Sync),
) -> Result<(render_desc::Compiled, render_desc::Growing, bool, Option<PendingWholeWrite>), render_desc::DescError> {
    let stop_loader = render_desc::StopWhen::new(loader.clone(), stop);
    let cache_target = cache_dir.map(|dir| {
        let key_hex = civ3_ui::viewer::atlas_base_cache_key(description, loader.files.roots(), max_page);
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
            return Ok((compiled, growing, true, None));
        }
    }

    let desc = render_desc::Description::parse(description)?;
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
fn compile_whole_with_cache(
    description: &str,
    roots: &[PathBuf],
    max_page: u32,
    cache_dir: Option<PathBuf>,
    stop: &(dyn Fn() -> bool + Sync),
) -> Result<(render_desc::Compiled, render_desc::Growing, bool), render_desc::DescError> {
    let loader = Civ3Loader::new(GameFiles::with_roots(roots.to_vec()));
    let (compiled, growing, hit, pending) =
        compile_whole_with_loader_async(description, &loader, max_page, cache_dir, stop)?;
    if let Some(p) = pending {
        let stamps = civ3_ui::viewer::collect_file_stamps(&p.paths);
        if let Err(e) = render_desc::cache::write_cache_stamped(
            &p.path,
            p.key_u64,
            &stamps,
            &compiled,
            &growing,
        ) {
            log::warn!(
                "civ3r-viewer: writing atlas cache {}: {e}",
                p.path.display()
            );
        } else {
            civ3_ui::viewer::prune_atlas_cache(&p.dir, ATLAS_CACHE_MAX_FILES);
        }
    }
    Ok((compiled, growing, hit))
}

fn grow_with_loader_async(
    growing: &mut render_desc::Growing,
    compiled: &render_desc::Compiled,
    addition: &str,
    loader: &Civ3Loader,
    max_page: u32,
    cache_dir: Option<PathBuf>,
    stop: &(dyn Fn() -> bool + Sync),
) -> Result<(render_desc::Growth, bool, Option<PendingGrowthWrite>), render_desc::DescError> {
    let stop_loader = render_desc::StopWhen::new(loader.clone(), stop);
    let cache_target = cache_dir.map(|dir| {
        let key_hex = civ3_ui::viewer::growth_cache_key(
            growing.state_hash(),
            addition,
            loader.files.roots(),
            max_page,
        );
        let key_u64 = civ3_ui::viewer::atlas_cache_u64(&key_hex);
        let path = dir.join(format!("{key_hex}.rdgrow"));
        (dir, path, key_u64)
    });

    if let Some((_, ref cache_path, key_u64)) = cache_target {
        if let Some((growth, delta)) = render_desc::cache::read_growth_cache(
            cache_path,
            key_u64,
            &stop_loader,
            civ3_ui::viewer::validate_file_stamps,
        ) {
            growing.apply_cached_delta(delta);
            return Ok((growth, true, None));
        }
    }

    let parsed = render_desc::Addition::parse(addition)?;
    if let Some((dir, path, key_u64)) = cache_target {
        if let Some(paths) = civ3_assets::loader::collect_addition_files(&parsed, &loader.files) {
            let (growth, delta) = growing.grow_addition_with_delta_parallel(compiled, parsed, &stop_loader)?;
            let pending = (!stop()).then_some(PendingGrowthWrite { dir, path, key_u64, paths, delta });
            return Ok((growth, false, pending));
        }
    }
    let growth = growing.grow_addition_parallel(compiled, parsed, &stop_loader)?;
    Ok((growth, false, None))
}

/// What is queued since the last whole description (its additions), so
/// that a whole description frees the backlog of the one it replaces.
#[derive(Default)]
struct Backlog {
    jobs: AtomicUsize,
    bytes: AtomicUsize,
}

struct Job {
    assets: Assets,
    backlog: Arc<Backlog>,
}

/// Art jobs from the session thread to the art worker. Pushing never
/// waits; the worker owns the queue itself ([`JobQueue`]).
pub struct ArtJobs {
    /// `None` wakes the worker to stop.
    tx: crossbeam_channel::Sender<Option<Job>>,
    rx: crossbeam_channel::Receiver<Option<Job>>,
    backlog: handoff::Latest<Backlog>,
    newest: AtomicU64,
    stopped: AtomicBool,
}

impl Default for ArtJobs {
    fn default() -> Self {
        let (tx, rx) = crossbeam_channel::unbounded();
        let backlog = handoff::Latest::new();
        backlog.publish(Backlog::default());
        Self { tx, rx, backlog, newest: AtomicU64::new(0), stopped: AtomicBool::new(false) }
    }
}

fn size(a: &Assets) -> usize {
    a.description
        .len()
        .saturating_add(a.roots.iter().map(String::len).sum::<usize>())
}

impl ArtJobs {
    /// From one thread (the session's): the backlog check and the reset
    /// by a whole description are not atomic with other pushers.
    pub fn push(&self, a: Assets) -> Result<(), String> {
        if a.generation == 0 {
            return Err("art generation is zero".into());
        }
        if self.superseded(a.generation) {
            return Ok(());
        }
        if !a.append {
            // The worker drops what was queued before it.
            self.backlog.publish(Backlog::default());
            self.newest.store(a.generation, Ordering::Release);
        }
        let backlog = self.backlog.load().expect("published on creation");
        let bytes = size(&a);
        if backlog.jobs.load(Ordering::Acquire) >= MAX_JOBS
            || backlog.bytes.load(Ordering::Acquire).saturating_add(bytes) > MAX_BYTES
        {
            return Err("native art backlog exhausted".into());
        }
        backlog.jobs.fetch_add(1, Ordering::AcqRel);
        backlog.bytes.fetch_add(bytes, Ordering::AcqRel);
        let _ = self.tx.send(Some(Job { assets: a, backlog }));
        Ok(())
    }
    fn superseded(&self, generation: u64) -> bool {
        self.stopped.load(Ordering::Acquire) || self.newest.load(Ordering::Acquire) > generation
    }
    /// Publishes art of `generation` unless superseded. Only the worker
    /// publishes, in job order, so art superseded right after the check
    /// is replaced by the newer whole when that is done.
    fn with_current(&self, generation: u64, publish: impl FnOnce()) -> bool {
        if self.superseded(generation) {
            false
        } else {
            publish();
            true
        }
    }
    pub fn close(&self) {
        self.stopped.store(true, Ordering::Release);
        let _ = self.tx.send(None);
    }
    /// The worker's end. There is one: jobs taken by one are not seen by
    /// another.
    fn queue(&self) -> JobQueue {
        JobQueue { rx: self.rx.clone(), jobs: VecDeque::new(), stopped: false }
    }
}

/// The jobs received by the worker and not started, owned by its thread.
struct JobQueue {
    rx: crossbeam_channel::Receiver<Option<Job>>,
    jobs: VecDeque<Job>,
    stopped: bool,
}

impl JobQueue {
    fn take(&mut self, job: Option<Job>) {
        match job {
            None => self.stopped = true,
            Some(job) => {
                if !job.assets.append {
                    self.jobs.clear();
                }
                self.jobs.push_back(job);
            }
        }
    }
    /// The next job, waiting for one; none once closed.
    fn pop(&mut self) -> Option<Assets> {
        loop {
            while let Ok(job) = self.rx.try_recv() {
                self.take(job);
            }
            if self.stopped {
                return None;
            }
            if let Some(job) = self.jobs.pop_front() {
                job.backlog.jobs.fetch_sub(1, Ordering::AcqRel);
                job.backlog.bytes.fetch_sub(size(&job.assets), Ordering::AcqRel);
                return Some(job.assets);
            }
            // Blocks only this worker thread; senders never wait.
            match self.rx.recv() {
                Ok(job) => self.take(job),
                Err(_) => return None,
            }
        }
    }
}

/// Shared between the art worker and the session thread.
#[derive(Default)]
pub struct State {
    /// Set once by the worker with the first whole description; later
    /// art is published through it.
    pub assets: OnceLock<tile_viewer::Assets>,
    pub processed: AtomicU64,
}

pub fn worker(
    jobs: Arc<ArtJobs>,
    state: Arc<State>,
    mapper: PathMapper,
    max_page: u32,
    initial: Option<mpsc::SyncSender<Result<tile_viewer::Assets, String>>>,
    errors: mpsc::SyncSender<viewer_transport::Message>,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("viewer-art".into())
        .spawn(move || {
            let mut art: Option<(render_desc::Compiled, u64, ArtGrowing)> = None;
            let mut resident_base: Option<ResidentBase> = None;
            let mut loader_cache: LoaderCache = None;
            let mut announced = false;
            let mut queue = jobs.queue();
            while let Some(a) = queue.pop() {
                let stop = || jobs.superseded(a.generation);
                // The render error a failed compile is (`render_errors`).
                let mut failed: Option<(render_errors::Kind, String)> = None;
                let result = (|| -> Result<(), String> {
                    let roots = a
                        .roots
                        .iter()
                        .map(|p| mapper.resolve(p))
                        .collect::<Result<Vec<_>, _>>()?;
                    let loader = loader_for(&mut loader_cache, &roots);
                    let started = std::time::Instant::now();
                    if a.append {
                        let (compiled, epoch, art_growing) = art
                            .as_mut()
                            .ok_or("an art addition arrived before a whole description")?;
                        let growing = art_growing
                            .get_mut()
                            .ok_or("an art addition arrived before a whole description")?;
                        let epoch = *epoch;
                        let (growth, from_cache, pending) = grow_with_loader_async(
                            growing,
                            compiled,
                            &a.description,
                            loader,
                            max_page,
                            civ3_ui::viewer::atlas_cache_dir(),
                            &stop,
                        )
                        .map_err(|e| { failed = Some(e.render_error()); e.to_string() })?;
                        compiled.apply(&growth);
                        let growth = Arc::new(growth);
                        let accepted = jobs.with_current(a.generation, || {
                            if let Some(assets) = state.assets.get() {
                                assets.grow_with_reserve(
                                    Arc::clone(&growth),
                                    a.generation,
                                    0,
                                    a.reserve,
                                );
                            }
                        });
                        if accepted {
                            if let (Some(p), Some(writer)) = (pending, CacheWriter::global(None)) {
                                writer.enqueue_growth(
                                    epoch,
                                    p.dir,
                                    p.path,
                                    p.key_u64,
                                    p.paths,
                                    growth,
                                    p.delta,
                                    GROWTH_CACHE_MAX_FILES,
                                    "civ3r-viewer",
                                );
                            }
                        }
                        log::info!(
                            "native art {} grown {} in {} ms",
                            a.generation,
                            if from_cache { "(cache)" } else { "(compiled)" },
                            started.elapsed().as_millis()
                        );
                    } else {
                        let gpu_uploaded = state.assets.get().map_or(0, tile_viewer::Assets::uploaded_generation);
                        let mut overlay_done = false;
                        if let Some(base) = resident_base.as_ref()
                            && gpu_uploaded >= base.generation
                        {
                            let desc = render_desc::Description::parse(&a.description).map_err(|e| {
                                failed = Some(e.render_error());
                                e.to_string()
                            })?;
                            if render_desc::page_size(desc.largest_sprite(), max_page) == base.page_size {
                                let stop_loader = render_desc::StopWhen::new(loader.clone(), &stop);
                                let mut overlay = desc
                                    .compile_overlay_from_base(
                                        &base.tables,
                                        &base.growing,
                                        &stop_loader,
                                        max_page,
                                        overlay_threads(),
                                    )
                                    .map_err(|e| {
                                        failed = Some(e.render_error());
                                        e.to_string()
                                    })?;
                                if overlay.overlay.base_pages > 0 || overlay.overlay.base_index_pages > 0 {
                                    overlay.base_generation = base.generation;
                                    let tables = overlay.compiled.without_pixels();
                                    let growing = std::mem::replace(
                                        &mut overlay.growing,
                                        civ3_ui::cache_writer::empty_growing(loader),
                                    );
                                    let overlay_arc = Arc::new(overlay);
                                    let accepted = jobs.with_current(a.generation, || {
                                        if let Some(assets) = state.assets.get() {
                                            assets.set_overlay_with_fallback(
                                                Arc::clone(&overlay_arc),
                                                None,
                                                a.generation,
                                                0,
                                                a.reserve,
                                            );
                                        }
                                    });
                                    if accepted {
                                        let epoch = CacheWriter::global(None)
                                            .map_or(0, CacheWriter::bump_epoch);
                                        art = Some((tables, epoch, ArtGrowing::Ready(growing)));
                                    }
                                    log::info!(
                                        "native art {} overlay-prepared in {} ms (base {})",
                                        a.generation,
                                        started.elapsed().as_millis(),
                                        base.generation,
                                    );
                                    overlay_done = true;
                                }
                            }
                        }
                        if !overlay_done {
                            let (compiled, growing, from_cache, pending) = compile_whole_with_loader_async(
                                &a.description,
                                loader,
                                max_page,
                                civ3_ui::viewer::atlas_cache_dir(),
                                &stop,
                            )
                            .map_err(|e| {
                                failed = Some(e.render_error());
                                e.to_string()
                            })?;
                            let tables = compiled.without_pixels();
                            let page_size = compiled.atlas.page_size;
                            let compiled = Arc::new(compiled);
                            let accepted = jobs.with_current(a.generation, || {
                                // Only this thread sets it when uninitialized.
                                if let Some(assets) = state.assets.get() {
                                    assets.set_with_reserve(
                                        Arc::clone(&compiled),
                                        a.generation,
                                        0,
                                        a.reserve,
                                    );
                                } else {
                                    let assets = tile_viewer::Assets::new(Arc::clone(&compiled));
                                    assets.set_with_reserve(Arc::clone(&compiled), a.generation, 0, a.reserve);
                                    let _ = state.assets.set(assets);
                                }
                            });
                            if accepted {
                                if let Some(base_growing) =
                                    civ3_ui::cache_writer::clone_base_growing(&tables, &growing, loader)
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
                                let writer = CacheWriter::global(None);
                                let (epoch, art_growing) = match (pending, writer) {
                                    (Some(p), Some(w)) => {
                                        let ag = w.enqueue_whole(
                                            p.dir,
                                            p.path,
                                            p.key_u64,
                                            p.paths,
                                            compiled,
                                            growing,
                                            ATLAS_CACHE_MAX_FILES,
                                            "civ3r-viewer",
                                        );
                                        (w.current_epoch(), ag)
                                    }
                                    (_, w) => (
                                        w.map_or(0, CacheWriter::bump_epoch),
                                        ArtGrowing::Ready(growing),
                                    ),
                                };
                                art = Some((tables, epoch, art_growing));
                                if !announced {
                                    announced = true;
                                    if let Some(tx) = &initial {
                                        let assets = state.assets.get().unwrap().clone();
                                        if tx.send(Ok(assets)).is_err() {
                                            return Err("viewer stopped before startup".into());
                                        }
                                    }
                                }
                            }
                            log::info!(
                                "native art {} {} in {} ms",
                                a.generation,
                                if from_cache { "loaded from cache" } else { "prepared" },
                                started.elapsed().as_millis()
                            );
                        }
                    }
                    Ok(())
                })();
                if let Err(error) = result {
                    if !stop() {
                        log::error!("native art {}: {error}", a.generation);
                        let (kind, class) = failed.take().unwrap_or((render_errors::Kind::ArtHandOver, "its folders or order".into()));
                        render_errors::report(kind, &format!("{}; {class}", if a.context.is_empty() { "art" } else { &a.context }), format_args!("art {}: {error}", a.generation));
                        let _ = errors.try_send(viewer_transport::Message::Error(format!(
                            "art {}: {error}",
                            a.generation
                        )));
                        if !announced {
                            if let Some(tx) = &initial {
                                let _ = tx.send(Err(error));
                            }
                        }
                        let _ = errors.try_send(viewer_transport::Message::Quit);
                        jobs.close();
                        break;
                    }
                }
                state.processed.fetch_max(a.generation, Ordering::Release);
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn job(generation: u64, append: bool) -> Assets {
        Assets {
            generation,
            append,
            ..Default::default()
        }
    }
    #[test]
    fn whole_replaces_old_jobs_but_preserves_subsequent_growth() {
        let queue = ArtJobs::default();
        let mut worker = queue.queue();
        queue.push(job(1, false)).unwrap();
        let running = worker.pop().unwrap();
        queue.push(job(2, true)).unwrap();
        queue.push(job(3, false)).unwrap();
        queue.push(job(4, true)).unwrap();
        assert!(queue.superseded(running.generation));
        assert!(!queue.with_current(1, || panic!("published retired art")));
        assert_eq!(worker.pop().unwrap().generation, 3);
        assert_eq!(worker.pop().unwrap().generation, 4);
    }
    #[test]
    fn growth_queue_has_a_fixed_bound_and_close_wakes_worker() {
        let queue = Arc::new(ArtJobs::default());
        let mut worker = queue.queue();
        queue.push(job(1, false)).unwrap();
        for generation in 2..=8 {
            queue.push(job(generation, true)).unwrap();
        }
        assert!(queue.push(job(9, true)).is_err());
        queue.push(job(10, false)).unwrap();
        assert_eq!(worker.pop().unwrap().generation, 10);
        let q = queue.clone();
        let worker = std::thread::spawn(move || assert!(q.queue().pop().is_none()));
        queue.close();
        worker.join().unwrap();
    }
    #[test]
    fn started_jobs_leave_the_backlog_and_a_waiting_worker_gets_the_next() {
        let queue = Arc::new(ArtJobs::default());
        let (taken_tx, taken) = mpsc::channel();
        let q = queue.clone();
        let worker = std::thread::spawn(move || {
            let mut jobs = q.queue();
            while let Some(a) = jobs.pop() {
                taken_tx.send(a.generation).unwrap();
            }
        });
        queue.push(job(1, false)).unwrap();
        assert_eq!(taken.recv_timeout(std::time::Duration::from_secs(10)), Ok(1));
        for round in 0..3u64 {
            for i in 0..MAX_JOBS as u64 {
                queue.push(job(2 + round * 100 + i, true)).unwrap();
            }
            for i in 0..MAX_JOBS as u64 {
                assert_eq!(taken.recv_timeout(std::time::Duration::from_secs(10)), Ok(2 + round * 100 + i));
            }
            // Taken jobs no longer count against the bound; wait until
            // the worker has counted the last one out.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while queue.backlog.load().unwrap().jobs.load(Ordering::Acquire) != 0 {
                assert!(std::time::Instant::now() < deadline);
                std::thread::yield_now();
            }
        }
        queue.close();
        worker.join().unwrap();
    }

    #[test]
    fn viewer_atlas_cache_roundtrips_and_invalidates_on_change() {
        let dir = std::env::temp_dir().join(format!("civ3r-viewer-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let desc = r#"
[grid]
layout = "orthogonal"
step = [8, 8]
[images.dot]
source = "solid:12,34,56,255:8x8"
[sheets.dot]
image = "dot"
cell = [8, 8]
"#;
        let (c1, _, hit1) =
            compile_whole_with_cache(desc, &[], 256, Some(dir.clone()), &|| false).unwrap();
        assert!(!hit1);
        let (c2, _, hit2) =
            compile_whole_with_cache(desc, &[], 256, Some(dir.clone()), &|| false).unwrap();
        assert!(hit2);
        assert_eq!(c1.sprite_names, c2.sprite_names);
        assert_eq!(c1.atlas.sprites, c2.atlas.sprites);

        let desc2 = desc.replace("12,34,56,255", "99,88,77,255");
        let (_, _, hit3) =
            compile_whole_with_cache(&desc2, &[], 256, Some(dir.clone()), &|| false).unwrap();
        assert!(!hit3);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
