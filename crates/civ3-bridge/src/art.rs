//! Building the render art on a thread of its own, so that the publisher
//! goes on publishing with the art it has meanwhile: the first art is a
//! whole description, compiled to be grown (`render_desc::Growing`); what
//! the game shows later is appended to it as additions (only the new art's
//! sprites are compiled and uploaded, what was there keeps its ids), until
//! the art folders change (a scenario's art): then a whole description
//! again.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use civ3_assets::loader::Civ3Loader;
use civ3_ui::cache_writer::{ArtGrowing, CacheWriter};
use render_desc::{Compiled, Growing, Growth};

/// What a job compiles.
pub enum Work {
    /// A whole description (its text).
    Whole(String),
    /// An addition to the art compiled so far (its text).
    Addition(String),
}

/// One job for the art thread.
pub struct ArtJob {
    /// The description's name, for messages.
    pub name: String,
    pub files: civ3_assets::GameFiles,
    pub work: Work,
    /// With the atlas pixels (for a renderer given them), else the tables.
    pub pixels: bool,
    /// The largest atlas page the renderer takes (`render_desc::page_size`).
    pub max_page: u32,
    /// The generation scenes refer to once it is adopted
    /// (`Presenter::prepare_assets`).
    pub generation: u64,
    /// For `Work::Addition`, the whole-table generation this addition was built
    /// against (`None` accepts whatever table is currently resident). Prevents
    /// an addition queued for a failed replacement whole from mutating an
    /// earlier recovered table, while allowing additions made after rollback.
    pub base_generation: Option<u64>,
    /// See `ArtSchedule::start` (none: art built ahead, `crate::preload`).
    pub token: Option<u64>,
    /// What it is for (for the log).
    pub reason: String,
    /// When what it builds was first wanted.
    pub wanted: Instant,
    /// The screen it was asked for on (e.g. "F7 screen"), the context of its
    /// render errors (`render_errors`).
    pub context: String,
    /// A whole description given up once this says so (art for folders no
    /// longer shown, see [`ArtStop`]).
    pub stop: Option<ArtStop>,
}

/// Which art folders a whole description is for: their change number when
/// it was asked for, and the number now. One for art folders no longer
/// shown (another scenario picked meanwhile) ends at the next sheet it
/// loads; the next job is the whole description of the folders now. Until
/// then additions add nothing (they were made for the description given
/// up).
#[derive(Clone, Debug)]
pub struct ArtStop {
    pub started: u64,
    pub now: Arc<std::sync::atomic::AtomicU64>,
}

impl ArtStop {
    pub fn superseded(&self) -> bool {
        self.now.load(std::sync::atomic::Ordering::Acquire) != self.started
    }
}

/// What a job built.
pub enum Built {
    /// A whole description (with the pixels if asked for).
    Whole(Arc<Compiled>),
    /// A differential overlay on top of an immutable resident GPU base.
    Overlay(Arc<render_desc::CompiledOverlay>),
    /// A growth of the art compiled before (with the new pixels if asked
    /// for).
    Growth(Arc<Growth>),
}

/// A job done.
pub struct ArtDone {
    pub generation: u64,
    pub token: Option<u64>,
    pub built: Result<Built, String>,
    pub took: Duration,
    pub reason: String,
    pub wanted: Instant,
    /// Atlas pages the art uses now (with pixels: colour, index), sprites
    /// it has.
    pub pages: (u32, u32),
    pub sprites: usize,
}

/// The art compiled so far, to be grown: its whole-table generation, tables,
/// cache writer epoch, last known page counts, and how it grows.
type State = Option<(u64, Compiled, u64, (u32, u32), ArtGrowing)>;

/// Immutable base snapshot whose GPU pages stay resident across overlay switches
/// in in-process (`pixels = true`) mode.
pub struct ResidentBase {
    pub generation: u64,
    pub page_size: u32,
    pub tables: Compiled,
    pub growing: Growing,
}

/// Persistent [`Civ3Loader`] kept on the art thread across jobs with matching roots.
type LoaderCache = Option<(Vec<PathBuf>, Civ3Loader)>;

fn loader_for<'a>(cache: &'a mut LoaderCache, files: civ3_assets::GameFiles) -> &'a Civ3Loader {
    if cache.as_ref().is_none_or(|(roots, _)| roots.as_slice() != files.roots()) {
        let roots = files.roots().to_vec();
        *cache = Some((roots, Civ3Loader::new(files)));
    }
    &cache.as_ref().expect("populated above").1
}

impl ArtJob {
    fn run(
        self,
        state: &mut State,
        resident_base: &mut Option<ResidentBase>,
        viewer_assets: Option<&tile_viewer::Assets>,
        loader_cache: &mut LoaderCache,
    ) -> ArtDone {
        let started = Instant::now();
        // (A whole description no longer wanted before it starts: given up at
        // once; what was there is not what additions are made for.)
        if matches!(self.work, Work::Whole(_)) && self.stop.as_ref().is_some_and(ArtStop::superseded) {
            *state = None;
            let built = Err(format!("{}: {}", self.name, crate::assets::STOPPED));
            return ArtDone { generation: self.generation, token: self.token, built, took: started.elapsed(), reason: self.reason, wanted: self.wanted, pages: (0, 0), sprites: 0 };
        }
        let loader = loader_for(loader_cache, self.files);
        let built = match &self.work {
            Work::Whole(text) => {
                let stop = self.stop.clone();
                let mut overlay_result: Option<Result<Built, render_desc::DescError>> = None;
                if self.pixels
                    && let Some(base) = resident_base.as_ref()
                    && viewer_assets.is_some_and(|a| a.uploaded_generation() >= base.generation)
                {
                    let stop_fn = || stop.as_ref().is_some_and(ArtStop::superseded);
                    let stop_loader = render_desc::StopWhen::new(loader.clone(), &stop_fn);
                    match render_desc::Description::parse(text) {
                        Ok(desc) if render_desc::page_size(desc.largest_sprite(), self.max_page) == base.page_size => {
                            let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
                            let compiled_ov = desc.compile_overlay_from_base(
                                &base.tables,
                                &base.growing,
                                &stop_loader,
                                self.max_page,
                                threads,
                            );
                            let compiled_ov = if self.stop.as_ref().is_some_and(ArtStop::superseded) {
                                Err(render_desc::DescError::Image { name: self.name.clone(), message: crate::assets::STOPPED.to_owned() })
                            } else {
                                compiled_ov
                            };
                            match compiled_ov {
                                Ok(mut ov) if ov.overlay.base_pages > 0 || ov.overlay.base_index_pages > 0 => {
                                    ov.base_generation = base.generation;
                                    let tables = ov.compiled.without_pixels();
                                    let growing = std::mem::replace(&mut ov.growing, civ3_ui::cache_writer::empty_growing(loader));
                                    let pages = growing.pages();
                                    let epoch = CacheWriter::global(None).map_or(0, CacheWriter::bump_epoch);
                                    *state = Some((self.generation, tables, epoch, pages, ArtGrowing::Ready(growing)));
                                    overlay_result = Some(Ok(Built::Overlay(Arc::new(ov))));
                                }
                                Ok(_) => {}
                                Err(e) => {
                                    if e.to_string().contains(crate::assets::STOPPED) {
                                        *state = None;
                                    }
                                    overlay_result = Some(Err(e));
                                }
                            }
                        }
                        Ok(_) => {}
                        Err(e) => overlay_result = Some(Err(e)),
                    }
                }
                if let Some(res) = overlay_result {
                    res
                } else {
                    let built = crate::assets::compile_growing_with_loader_async(
                        text,
                        loader,
                        self.pixels,
                        self.max_page,
                        civ3_ui::viewer::atlas_cache_dir(),
                        &|| stop.as_ref().is_some_and(ArtStop::superseded),
                    );
                    // The last load or atlas packing may finish after the art
                    // folders changed, without another loader call to stop it.
                    let built = if self.stop.as_ref().is_some_and(ArtStop::superseded) {
                        Err(render_desc::DescError::Image { name: self.name.clone(), message: crate::assets::STOPPED.to_owned() })
                    } else {
                        built
                    };
                    // Only clear the resident state when superseded (`STOPPED`).
                    // On a non-`STOPPED` compile error, keep the preceding table
                    // intact so the publisher can roll back and continue growing it.
                    if built.as_ref().is_err_and(|e| e.to_string().contains(crate::assets::STOPPED)) {
                        *state = None;
                    }
                    built.map(|(c, growing, _, pending)| {
                        let pages = growing.pages();
                        let page_size = c.atlas.page_size;
                        let tables = c.without_pixels();
                        if self.pixels {
                            if let Some(base_growing) = civ3_ui::cache_writer::clone_base_growing(&tables, &growing, loader) {
                                *resident_base = Some(ResidentBase {
                                    generation: self.generation,
                                    page_size,
                                    tables: tables.without_pixels(),
                                    growing: base_growing,
                                });
                            } else {
                                *resident_base = None;
                            }
                        }
                        let compiled = Arc::new(c);
                        let (epoch, art_growing) = match (pending, CacheWriter::global(None)) {
                            (Some(p), Some(writer)) => {
                                let ag = writer.enqueue_whole(
                                    p.dir,
                                    p.path,
                                    p.key_u64,
                                    p.paths,
                                    Arc::clone(&compiled),
                                    growing,
                                    p.max_files,
                                    "civ3-bridge",
                                );
                                (writer.current_epoch(), ag)
                            }
                            _ => (CacheWriter::global(None).map_or(0, CacheWriter::current_epoch), ArtGrowing::Ready(growing)),
                        };
                        *state = Some((self.generation, tables, epoch, pages, art_growing));
                        Built::Whole(compiled)
                    })
                }
            }
            Work::Addition(text) => match state.as_mut() {
                Some((whole_gen, compiled, epoch, pages, art_growing))
                    if self.base_generation.is_none_or(|b| b == *whole_gen) =>
                {
                    let Some(growing) = art_growing.get_mut() else {
                        return ArtDone {
                            generation: self.generation,
                            token: self.token,
                            built: Ok(Built::Growth(Arc::new(Growth::default()))),
                            took: started.elapsed(),
                            reason: self.reason,
                            wanted: self.wanted,
                            pages: *pages,
                            sprites: compiled.atlas.sprites.len(),
                        };
                    };
                    let stop = self.stop.clone();
                    crate::assets::grow_cached_with_loader_async(
                        growing,
                        compiled,
                        text,
                        loader,
                        self.max_page,
                        civ3_ui::viewer::atlas_cache_dir(),
                        &|| stop.as_ref().is_some_and(ArtStop::superseded),
                    )
                    .map(|(g, _, pending)| {
                        compiled.apply(&g);
                        *pages = growing.pages();
                        let growth = Arc::new(g);
                        if let (Some(p), Some(writer)) = (pending, CacheWriter::global(None)) {
                            writer.enqueue_growth(
                                *epoch,
                                p.dir,
                                p.path,
                                p.key_u64,
                                p.paths,
                                Arc::clone(&growth),
                                p.delta,
                                p.max_files,
                                "civ3-bridge",
                            );
                        }
                        Built::Growth(growth)
                    })
                }
                _ => Ok(Built::Growth(Arc::new(Growth::default()))),
            },
        }
        .map_err(|e| {
            // (Not one given up: no error, `ArtStop`.)
            if !e.to_string().contains(crate::assets::STOPPED) {
                let (kind, class) = e.render_error();
                let context = if self.context.is_empty() { "art" } else { &self.context };
                render_errors::report(kind, &format!("{context}; {class}"), format_args!("{}: {e}", self.name));
            }
            format!("{}: {e}", self.name)
        });
        let (pages, sprites) = state.as_ref().map_or(((0, 0), 0), |(_, c, _, pages, _)| (*pages, c.atlas.sprites.len()));
        ArtDone { generation: self.generation, token: self.token, built, took: started.elapsed(), reason: self.reason, wanted: self.wanted, pages, sprites }
    }
}

/// Runs art jobs on a thread of its own, one at a time, in order.
pub struct ArtThread {
    jobs: std::sync::mpsc::Sender<ArtJob>,
    pub done: std::sync::mpsc::Receiver<ArtDone>,
    /// Jobs sent and not done yet.
    in_flight: usize,
}

impl ArtThread {
    /// `state`: the art compiled so far (its whole-table generation, tables,
    /// and how it grows).
    pub fn start(state: Option<(u64, Compiled, Growing)>) -> std::io::Result<ArtThread> {
        Self::start_with_overlay(state, None, None)
    }

    /// Like [`ArtThread::start`], also supplying an immutable [`ResidentBase`]
    /// and the in-process viewer's [`tile_viewer::Assets`] handle so scenario
    /// switches in in-process mode compile differentially via
    /// `compile_overlay_from_base`.
    pub fn start_with_overlay(
        state: Option<(u64, Compiled, Growing)>,
        mut resident_base: Option<ResidentBase>,
        viewer_assets: Option<tile_viewer::Assets>,
    ) -> std::io::Result<ArtThread> {
        let mut state: State = state.map(|(generation, c, g)| {
            let pages = g.pages();
            let epoch = CacheWriter::global(None).map_or(0, CacheWriter::current_epoch);
            (generation, c, epoch, pages, ArtGrowing::Ready(g))
        });
        let (jobs, job_rx) = std::sync::mpsc::channel::<ArtJob>();
        let (done_tx, done) = std::sync::mpsc::channel();
        std::thread::Builder::new().name("civ3r-art".into()).spawn(move || {
            let mut loader_cache: LoaderCache = None;
            // (A bounded wait: under Wine/FEX on macOS a parked thread's
            // wake-up was seen lost, which left jobs queued forever.)
            loop {
                let job = match job_rx.recv_timeout(crate::BOUNDED_WAIT) {
                    Ok(job) => job,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                };
                let done = job.run(&mut state, &mut resident_base, viewer_assets.as_ref(), &mut loader_cache);
                let sent = done_tx.send(done).is_ok();
                crate::presenter::WAKE.ring();
                if !sent {
                    break;
                }
            }
        })?;
        Ok(ArtThread { jobs, done, in_flight: 0 })
    }

    /// Queues `job`; false if the thread is gone.
    pub fn send(&mut self, job: ArtJob) -> bool {
        let sent = self.jobs.send(job).is_ok();
        self.in_flight += sent as usize;
        sent
    }

    /// A job done, if one is.
    pub fn try_done(&mut self) -> Option<ArtDone> {
        let done = self.done.try_recv().ok()?;
        self.in_flight = self.in_flight.saturating_sub(1);
        Some(done)
    }

    /// Whether no job is queued or running.
    pub fn idle(&self) -> bool {
        self.in_flight == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "grid = { layout = \"orthogonal\", step = [8, 8] }\n\
        [images.a]\nsource = \"solid:1,2,3,255:8x8\"\n[sheets.a]\nimage = \"a\"\ncell = [8, 8]\ngroup = \"A\"\n\
        [[layers]]\nname = \"l\"\nsets = [\"A/*\", \"B@*\"]\n";

    fn job(work: Work, generation: u64) -> ArtJob {
        ArtJob {
            name: "test".into(),
            files: civ3_assets::GameFiles::with_roots(Vec::new()),
            work,
            pixels: true,
            max_page: render_desc::ANY_DEVICE_PAGE,
            generation,
            base_generation: None,
            token: None,
            reason: "test".into(),
            wanted: Instant::now(),
            context: String::new(),
            stop: None,
        }
    }

    #[test]
    fn a_whole_description_for_folders_no_longer_shown_stops_and_its_additions_add_nothing() {
        let mut t = ArtThread::start(None).unwrap();
        t.send(job(Work::Whole(BASE.into()), 1));
        // The folders change (number 0 to 1) before the next whole one runs.
        let now = Arc::new(std::sync::atomic::AtomicU64::new(1));
        t.send(ArtJob { stop: Some(ArtStop { started: 0, now: now.clone() }), ..job(Work::Whole(BASE.into()), 2) });
        t.send(job(Work::Addition("[images.b]\nsource = \"solid:9,9,9,255:4x4\"\n[sheets.b]\nimage = \"b\"\ncell = [4, 4]\ngroup = \"B@x\"\n".into()), 3));
        let mut got = Vec::new();
        while got.len() < 3 {
            if let Some(d) = t.try_done() {
                got.push(d);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(matches!(got[0].built, Ok(Built::Whole(_))));
        assert!(matches!(&got[1].built, Err(e) if e.contains(crate::assets::STOPPED)), "the second stops");
        assert!(matches!(&got[2].built, Ok(Built::Growth(g)) if g.is_empty()), "an addition to it adds nothing");
    }

    #[test]
    fn a_failed_replacement_keeps_previous_table_for_rollback_and_rejects_mismatched_base() {
        let mut state = None;
        let mut base = None;
        let mut loader_cache = None;
        assert!(matches!(job(Work::Whole(BASE.into()), 1).run(&mut state, &mut base, None, &mut loader_cache).built, Ok(Built::Whole(_))));
        assert!(job(Work::Whole("invalid toml [".into()), 2).run(&mut state, &mut base, None, &mut loader_cache).built.is_err());
        assert!(state.is_some(), "non-STOPPED failure preserves previous state for recovery");
        // An addition targeting the failed replacement whole (2) adds nothing.
        let mismatched = ArtJob { base_generation: Some(2), ..job(Work::Addition("[images.b]\nsource = \"solid:9,9,9,255:4x4\"\n[sheets.b]\nimage = \"b\"\ncell = [4, 4]\ngroup = \"B@x\"\n".into()), 3) }.run(&mut state, &mut base, None, &mut loader_cache);
        assert!(matches!(mismatched.built, Ok(Built::Growth(g)) if g.is_empty()));
        // An addition targeting the recovered previous whole (1) grows it cleanly.
        let recovered = ArtJob { base_generation: Some(1), ..job(Work::Addition("[images.b]\nsource = \"solid:9,9,9,255:4x4\"\n[sheets.b]\nimage = \"b\"\ncell = [4, 4]\ngroup = \"B@x\"\n".into()), 4) }.run(&mut state, &mut base, None, &mut loader_cache);
        assert!(matches!(recovered.built, Ok(Built::Growth(g)) if g.atlas.blits.len() == 1));
    }

    #[test]
    fn additions_grow_the_whole_description_in_order() {
        let mut t = ArtThread::start(None).unwrap();
        assert!(t.idle());
        t.send(job(Work::Whole(BASE.into()), 1));
        t.send(job(Work::Addition("[images.b]\nsource = \"solid:9,9,9,255:4x4\"\n[sheets.b]\nimage = \"b\"\ncell = [4, 4]\ngroup = \"B@x\"\n".into()), 2));
        assert!(!t.idle());
        let mut got = Vec::new();
        while got.len() < 2 {
            if let Some(d) = t.try_done() {
                got.push(d);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(t.idle());
        let Ok(Built::Whole(c)) = got.remove(0).built else { panic!("a whole description first") };
        let mut c = c.without_pixels();
        let done = got.remove(0);
        assert_eq!((done.generation, done.sprites), (2, 2));
        let Ok(Built::Growth(g)) = done.built else { panic!("then a growth") };
        assert_eq!(g.atlas.blits.len(), 1);
        c.apply(&g);
        assert_eq!(c.value("l", "B@x/0"), Some(2));
    }
}
