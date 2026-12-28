//! Where scenes go: a viewer in this Windows process, the native Linux
//! viewer reached through `civ3r_native.dll`, or an authenticated native
//! viewer in a separate process. Each keeps its world and receives changes.

use std::sync::Arc;

use render_desc::Compiled;
use scene::{Driver, Input, Scene, Update};

/// Area in pixels of one atlas page of `compiled` (used to translate pixel
/// budgets into index-page reserves without hardcoding 2048).
pub fn atlas_page_area(compiled: &Compiled) -> u64 {
    let side = if compiled.atlas.page_size > 0 { u64::from(compiled.atlas.page_size) } else { 2048 };
    side * side
}

/// Bounded index-page reserve requested ahead of current atlas usage.
pub fn reserve_index_pages(used: u64, ahead: u64, budget: u64, page: u64) -> u32 {
    let page = page.max(1);
    let room = used.saturating_add(ahead.saturating_mul(5) / 4).min(budget.max(used));
    let used_pages = u32::try_from(used / page).unwrap_or(u32::MAX);
    let wanted_pages = u32::try_from(room / page).unwrap_or(u32::MAX).saturating_add(1);
    wanted_pages.min(used_pages.saturating_add(8))
}

/// Compact zero-pixel sprite table blob returned by `civ3r-native`'s
/// `CALL_TAKE_TABLES`, eliminating duplicate 32-bit guest compilation.
pub struct NativeTables {
    pub generation: u64,
    pub kind: u32,
    pub bytes: Vec<u8>,
}

/// The publisher's bell: rung when there is something new to show (the
/// game presented a changed frame, input arrived, a preview stage is
/// ready); the publisher waits for it between its rounds, at most its poll
/// interval (for what nobody rings for, e.g. units moving on the map).
pub static WAKE: handoff::Wake = handoff::Wake::new();

pub struct Presenter {
    sink: Sink,
    /// The scene as the renderer has it (what was sent so far).
    sent: Scene,
    /// The generation of the assets scenes refer to (`Scene::assets`), and
    /// of the latest prepared (see [`Presenter::prepare_assets`]).
    generation: u64,
    prepared: u64,
    /// Last generation actually announced to a remote renderer.
    announced: u64,
    /// Which sprite table every prepared generation belongs to: scenes
    /// only ever name a generation of the table this side compiled
    /// ([`Tables`]).
    tables: Tables,
    /// The pixels last sent per run-time sprite (unchanged ones are not
    /// sent again: the renderer keeps them, also across new art).
    sent_patches: std::collections::HashMap<String, Vec<u8>>,
    /// Index pages to ask a renderer compiling its own art to make room
    /// for, with the next art sent (see [`Presenter::reserve`]).
    reserve: u32,
    /// What the last [`Presenter::publish`] took (for profiling).
    pub stats: PublishStats,
}

/// The cost of one [`Presenter::publish`].
#[derive(Copy, Clone, Debug, Default)]
pub struct PublishStats {
    /// Finding what changed.
    pub diff: std::time::Duration,
    /// Encoding and handing it over.
    pub send: std::time::Duration,
    /// Keeping the scene as sent.
    pub keep: std::time::Duration,
    pub updates: usize,
    /// Cell changes (values, phases, offsets) among them.
    pub cells: usize,
    /// Encoded size (the native viewer's wire), else 0.
    pub bytes: usize,
}

enum Sink {
    InProcess { assets: tile_viewer::Assets, driver: Driver },
    Native(Native),
    External(Arc<viewer_transport::Client>),
}

/// What hands updates to the viewer at once, from any thread ([`push`]).
enum Push {
    InProcess(scene::Pusher),
    #[cfg(all(windows, target_arch = "x86"))]
    Native(wine_unixlib::pe::UnixLib),
    External(std::sync::Weak<viewer_transport::Client>),
}

static PUSH: std::sync::OnceLock<Push> = std::sync::OnceLock::new();
/// Lock-free outbound mailbox for fire-and-forget updates (such as
/// `scene::Update::Walk`) enqueued from the game thread without encoding or
/// executing unixlib syscalls on that thread; drained by `civ3r-heartbeat`.
static PUSH_QUEUE: std::sync::LazyLock<handoff::Mailbox<Update>> = std::sync::LazyLock::new(handoff::Mailbox::new);
static PUSH_WAKE: handoff::Wake = handoff::Wake::new();
static HEARTBEAT_STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static HEARTBEAT_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether an immediate out-of-band push channel is configured for this
/// presenter (in-process, native with `LIMIT_PUSH`, or external viewer).
pub fn push_available() -> bool {
    match PUSH.get() {
        Some(Push::External(client)) => client.upgrade().is_some(),
        Some(_) => true,
        None => false,
    }
}

/// Hands `updates` to the viewer now, from any thread, not with the
/// publisher's next round (what must not wait for it: a unit's walk,
/// `scene::Update::Walk`). False without a viewer that takes them so (an
/// older native library, or a disconnected external viewer).
pub fn push(updates: Vec<Update>) -> bool {
    match PUSH.get() {
        Some(Push::InProcess(pusher)) => pusher.send(updates),
        #[cfg(all(windows, target_arch = "x86"))]
        Some(Push::Native(lib)) => {
            let bytes = scene::wire::encode_updates(&updates);
            let mut args = civ3r_native::Publish { scene: wine_unixlib::pe::buffer(&bytes) };
            let status = lib.call(civ3r_native::CALL_PUSH, &mut args);
            if status != 0 {
                report_native_transfer_failure(
                    &NATIVE_PUSH_WARN,
                    "push",
                    "pushing updates to the native viewer",
                    status,
                    bytes.len(),
                );
            }
            status == 0
        }
        Some(Push::External(client)) => client.upgrade().is_some_and(|c| c.push(&updates)),
        None => false,
    }
}

#[cfg(any(test, all(windows, target_arch = "x86")))]
const NATIVE_TRANSFER_WARN_INTERVAL_MS: u64 = 5_000;

/// Lock-free millisecond rate limiter for warning logs on native transfer
/// failures so errors are never silent without flooding the log.
#[cfg(any(test, all(windows, target_arch = "x86")))]
struct WarnThrottle {
    epoch: std::sync::OnceLock<std::time::Instant>,
    last_ms: std::sync::atomic::AtomicU64,
    suppressed: std::sync::atomic::AtomicU64,
}

#[cfg(any(test, all(windows, target_arch = "x86")))]
impl WarnThrottle {
    const fn new() -> Self {
        Self {
            epoch: std::sync::OnceLock::new(),
            last_ms: std::sync::atomic::AtomicU64::new(0),
            suppressed: std::sync::atomic::AtomicU64::new(0),
        }
    }

    fn check(&self, interval_ms: u64) -> Option<u64> {
        use std::sync::atomic::Ordering::Relaxed;
        let now_ms = self
            .epoch
            .get_or_init(std::time::Instant::now)
            .elapsed()
            .as_millis()
            .min(u64::MAX as u128 - 1) as u64
            + 1;
        loop {
            let prev = self.last_ms.load(Relaxed);
            if prev != 0 && now_ms.saturating_sub(prev) < interval_ms {
                self.suppressed.fetch_add(1, Relaxed);
                return None;
            }
            if self
                .last_ms
                .compare_exchange_weak(prev, now_ms, Relaxed, Relaxed)
                .is_ok()
            {
                return Some(self.suppressed.swap(0, Relaxed));
            }
        }
    }
}

#[cfg(all(windows, target_arch = "x86"))]
static NATIVE_PUBLISH_WARN: WarnThrottle = WarnThrottle::new();
#[cfg(all(windows, target_arch = "x86"))]
static NATIVE_PUSH_WARN: WarnThrottle = WarnThrottle::new();

#[cfg(any(test, all(windows, target_arch = "x86")))]
fn report_native_transfer_failure(
    throttle: &WarnThrottle,
    op: &str,
    context: &str,
    status: wine_unixlib::Status,
    bytes: usize,
) {
    if let Some(suppressed) = throttle.check(NATIVE_TRANSFER_WARN_INTERVAL_MS) {
        if suppressed > 0 {
            log::warn!(
                "native viewer: {op}: status {status:#x} ({bytes} bytes, {suppressed} suppressed)"
            );
        } else {
            log::warn!("native viewer: {op}: status {status:#x} ({bytes} bytes)");
        }
    }
    render_errors::report(
        render_errors::Kind::SceneTransfer,
        context,
        format_args!("status {status:#x} ({bytes} bytes)"),
    );
}

/// Queues `update` onto the lock-free push mailbox and wakes the background
/// pusher thread (`civ3r-heartbeat`) so game-thread hooks never encode wire
/// bytes or invoke `CALL_PUSH` synchronously.
pub fn enqueue_push(update: Update) {
    PUSH_QUEUE.send(update);
    PUSH_WAKE.ring();
}

/// Queues a related group of updates onto the lock-free push mailbox before
/// ringing `PUSH_WAKE` once so coupled updates (such as `CameraFocus` +
/// `CameraArrival`) ship together in one batch.
pub fn enqueue_push_batch(updates: impl IntoIterator<Item = Update>) {
    let mut any = false;
    for update in updates {
        PUSH_QUEUE.send(update);
        any = true;
    }
    if any {
        PUSH_WAKE.ring();
    }
}

/// Dispatches latency-critical viewer receipts (`CameraArrived` and
/// `CameraUnavailable`) directly on the calling thread (the `civ3r-input`
/// reader thread for native viewers) instead of queuing them behind the
/// publisher loop, and returns all remaining input events unchanged.
pub(crate) fn intercept_immediate_input(input: Vec<Input>) -> Vec<Input> {
    let mut remaining = Vec::with_capacity(input.len());
    for event in input {
        match event {
            Input::CameraArrived { serial } => civ3_sys::camera_arrival::receipt(serial, true),
            Input::CameraUnavailable { serial } => civ3_sys::camera_arrival::receipt(serial, false),
            other => remaining.push(other),
        }
    }
    remaining
}

/// Computes the exact delta `Vec<Update>` turning `old` into `new` by scanning
/// ONLY `dirty_cells` across all layers instead of scanning all ~1.15M cells
/// in `Scene::updates_since`. Falls back to full `new.updates_since(old)` when
/// shape or layer layout differs.
pub(crate) fn updates_since_dirty(new: &Scene, old: &Scene, dirty_cells: &[(u32, u32)]) -> Vec<Update> {
    let same_layout = new.shape == old.shape
        && new.layers.len() == old.layers.len()
        && new.layers.iter().zip(&old.layers).all(|(a, b)| {
            let len = |v: &Option<Vec<_>>| v.as_ref().map(Vec::len);
            a.values.len() == b.values.len()
                && len(&a.phases) == len(&b.phases)
                && a.offsets.as_ref().map(Vec::len) == b.offsets.as_ref().map(Vec::len)
        });
    if !same_layout {
        return new.updates_since(old);
    }

    let mut out = Vec::new();
    if !dirty_cells.is_empty() {
        let cols = new.shape.cols;
        let rows = new.shape.rows;
        let (mut cells, mut phases, mut offsets) = (Vec::new(), Vec::new(), Vec::new());
        for (l, (nl, ol)) in new.layers.iter().zip(&old.layers).enumerate() {
            for &(col, row) in dirty_cells {
                if col >= cols || row >= rows {
                    continue;
                }
                let i = (row * cols + col) as usize;
                let a = nl.values[i];
                if a != ol.values[i] {
                    cells.push((l as u32, i as u32, a));
                }
                if let (Some(np), Some(op)) = (&nl.phases, &ol.phases) {
                    let pa = np[i];
                    if pa != op[i] {
                        phases.push((l as u32, i as u32, pa));
                    }
                }
                if let (Some(no), Some(oo)) = (&nl.offsets, &ol.offsets) {
                    let oa = no[i];
                    if oa != oo[i] {
                        offsets.push((l as u32, i as u32, oa));
                    }
                }
            }
        }
        if !cells.is_empty() {
            out.push(Update::Cells(cells));
        }
        if !phases.is_empty() {
            out.push(Update::Phases(phases));
        }
        if !offsets.is_empty() {
            out.push(Update::Offsets(offsets));
        }
    }

    // Slots, bindings, and non-layer scene fields (exact match with Scene::updates_since).
    let mut slot_cells = Vec::new();
    for s in &old.slots {
        if new.slots.binary_search_by_key(&s.id, |n| n.id).is_err() {
            out.push(Update::Slot { id: s.id, slot: None });
        }
    }
    for s in &new.slots {
        let before = old.slots.binary_search_by_key(&s.id, |o| o.id).ok().map(|i| &old.slots[i]);
        match before {
            Some(b) if b == s => {}
            Some(b)
                if b.layer == s.layer
                    && b.cells.values.len() == s.cells.values.len()
                    && b.cells.phases == s.cells.phases
                    && b.cells.offsets == s.cells.offsets =>
            {
                slot_cells.extend(
                    s.cells
                        .values
                        .iter()
                        .zip(&b.cells.values)
                        .enumerate()
                        .filter(|(_, (a, b))| a != b)
                        .map(|(i, (a, _))| (s.id, i as u32, *a)),
                );
            }
            _ => out.push(Update::Slot { id: s.id, slot: Some((s.layer, s.cells.clone())) }),
        }
    }
    if !slot_cells.is_empty() {
        out.push(Update::SlotCells(slot_cells));
    }
    if new.bindings != old.bindings {
        out.push(Update::Bindings(new.bindings.clone()));
    }
    if new.sprites != old.sprites {
        out.push(Update::Sprites(new.sprites.clone()));
    }
    if new.sprite_lifetimes != old.sprite_lifetimes {
        out.push(Update::SpriteLifetimes(new.sprite_lifetimes.clone()));
    }
    if new.motions != old.motions {
        out.push(Update::Motions(new.motions.clone()));
    }
    for v in &old.views {
        if new.view(v.id).is_none() {
            out.push(Update::View { id: v.id, view: None });
        }
    }
    for v in &new.views {
        let before = old.view(v.id);
        if before.map(|b| b.view) != Some(v.view) {
            out.push(Update::View { id: v.id, view: Some(v.view) });
        }
        let overlay_before = before.map_or(&[][..], |b| &b.overlay[..]);
        if overlay_before != &v.overlay[..] {
            out.push(Update::Overlay { view: v.id, sprites: v.overlay.clone() });
        }
    }
    if !new.patches.is_empty() {
        out.push(Update::Patches(new.patches.clone()));
    }
    if new.tick != old.tick {
        out.push(Update::Tick(new.tick));
    }
    if new.camera_focus != old.camera_focus {
        out.push(Update::CameraFocus(new.camera_focus));
    }
    if new.camera_arrival != old.camera_arrival {
        out.push(Update::CameraArrival(new.camera_arrival));
    }
    if new.map_wheel_step != old.map_wheel_step {
        out.push(Update::MapWheelStep(new.map_wheel_step));
    }
    if new.minimap != old.minimap {
        out.push(Update::Minimap(new.minimap));
    }
    if new.focus_motion != old.focus_motion {
        out.push(Update::FocusMotion(new.focus_motion));
    }
    if new.focus != old.focus {
        out.push(Update::Focus(new.focus));
    }
    if new.assets != old.assets {
        out.push(Update::Assets(new.assets));
    }
    if new.zooms != old.zooms {
        out.push(Update::Zooms(new.zooms.clone()));
    }
    if let Some(s) = new.settings.as_ref().filter(|s| old.settings.as_ref() != Some(s)) {
        out.push(Update::Settings(s.clone()));
    }
    if new.settings_preview != old.settings_preview {
        out.push(Update::SettingsPreview(new.settings_preview));
    }
    if new.interface != old.interface {
        out.push(Update::Interface(new.interface.clone()));
    }
    if new.interactables != old.interactables {
        out.push(Update::Interactables(new.interactables.clone()));
    }
    if new.cursor != old.cursor {
        out.push(Update::Cursor(new.cursor));
    }
    if new.cursor_at != old.cursor_at {
        out.push(Update::CursorAt(new.cursor_at));
    }
    if new.screen_size != old.screen_size {
        out.push(Update::ScreenSize(new.screen_size));
    }
    if new.looks != old.looks {
        out.push(Update::Looks(new.looks.clone()));
    }
    out
}

/// Applies the accepted incremental `scene` state into `sent` in place without
/// cloning `sent.layers` (updating only `dirty_cells` on layers).
fn sync_sent_incremental(sent: &mut Scene, scene: &Scene, dirty_cells: &[(u32, u32)]) {
    let same_layout = scene.shape == sent.shape
        && scene.layers.len() == sent.layers.len()
        && scene.layers.iter().zip(&sent.layers).all(|(a, b)| {
            let len = |v: &Option<Vec<_>>| v.as_ref().map(Vec::len);
            a.values.len() == b.values.len()
                && len(&a.phases) == len(&b.phases)
                && a.offsets.as_ref().map(Vec::len) == b.offsets.as_ref().map(Vec::len)
        });
    if !same_layout {
        *sent = scene.clone();
        return;
    }
    let cols = scene.shape.cols;
    let rows = scene.shape.rows;
    for (nl, ol) in scene.layers.iter().zip(&mut sent.layers) {
        for &(col, row) in dirty_cells {
            if col >= cols || row >= rows {
                continue;
            }
            let i = (row * cols + col) as usize;
            ol.values[i] = nl.values[i];
            if let (Some(np), Some(op)) = (&nl.phases, &mut ol.phases) {
                op[i] = np[i];
            }
            if let (Some(no), Some(oo)) = (&nl.offsets, &mut ol.offsets) {
                oo[i] = no[i];
            }
        }
    }
    if sent.slots != scene.slots {
        sent.slots.clone_from(&scene.slots);
    }
    if sent.bindings != scene.bindings {
        sent.bindings.clone_from(&scene.bindings);
    }
    sent.sprites.clone_from(&scene.sprites);
    sent.sprite_lifetimes.clone_from(&scene.sprite_lifetimes);
    sent.motions.clone_from(&scene.motions);
    sent.views.clone_from(&scene.views);
    sent.zooms.clone_from(&scene.zooms);
    sent.assets = scene.assets;
    sent.focus = scene.focus;
    sent.focus_motion = scene.focus_motion;
    sent.camera_focus = scene.camera_focus;
    sent.camera_arrival = scene.camera_arrival;
    sent.map_wheel_step = scene.map_wheel_step;
    sent.minimap = scene.minimap;
    sent.patches.clear();
    sent.settings.clone_from(&scene.settings);
    sent.settings_preview = scene.settings_preview;
    sent.interface.clone_from(&scene.interface);
    sent.interactables.clone_from(&scene.interactables);
    sent.cursor = scene.cursor;
    sent.cursor_at = scene.cursor_at;
    sent.screen_size = scene.screen_size;
    sent.looks.clone_from(&scene.looks);
    sent.tick = scene.tick;
    sent.seq = scene.seq;
}

/// Drains every queued push update, keeping only the newest `Update::Walk` per
/// unit key while preserving order across distinct keys and other updates.
pub(crate) fn coalesce_pushed(updates: impl IntoIterator<Item = Update>) -> Vec<Update> {
    let mut out: Vec<Update> = Vec::new();
    for update in updates {
        if let Update::Walk(ref walk) = update
            && let Some(slot) = out.iter_mut().find(|existing| matches!(existing, Update::Walk(w) if w.key == walk.key))
        {
            *slot = update;
            continue;
        }
        out.push(update);
    }
    out
}

/// Drains the global lock-free push mailbox (`PUSH_QUEUE`).
pub(crate) fn drain_pending_pushes() -> Vec<Update> {
    coalesce_pushed(PUSH_QUEUE.drain())
}

/// Whether the decoupled heartbeat thread is delivering `Update::Host` via
/// [`push`] (so the publisher thread does not need to send redundant heartbeats
/// unless push is unavailable, e.g. older native library).
pub fn heartbeat_active() -> bool {
    HEARTBEAT_ACTIVE.load(std::sync::atomic::Ordering::Acquire)
}

/// Starts a lightweight background thread (`civ3r-heartbeat`) that drains
/// queued out-of-band pushes (such as `Update::Walk`) immediately via
/// `PUSH_WAKE` and periodically pushes `Update::Host` via [`push`] so slow
/// scene-building rounds on the publisher thread never cause false "host
/// appears busy" warnings. Stops cleanly when `SESSION.ending()` becomes true.
pub fn start_heartbeat(interval: std::time::Duration, in_process: bool) {
    if HEARTBEAT_STARTED.swap(true, std::sync::atomic::Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new().name("civ3r-heartbeat".into()).spawn(move || {
        let mut next_host = std::time::Instant::now() + interval;
        while !crate::session_end::SESSION.ending() {
            let pending = drain_pending_pushes();
            if !pending.is_empty() {
                push(pending);
            }
            let now = std::time::Instant::now();
            if now >= next_host {
                next_host = now + interval;
                if push_available() {
                    let render_errors = if in_process { 0 } else { render_errors::total() as u32 };
                    let status = scene::HostStatus { render_errors, ..crate::heartbeat::status() };
                    if push(vec![Update::Host(status)]) {
                        HEARTBEAT_ACTIVE.store(true, std::sync::atomic::Ordering::Release);
                    }
                }
            }
            let wait = next_host.saturating_duration_since(std::time::Instant::now()).min(crate::BOUNDED_WAIT);
            PUSH_WAKE.wait(wait);
        }
        HEARTBEAT_ACTIVE.store(false, std::sync::atomic::Ordering::Release);
    });
    if let Err(e) = spawned {
        HEARTBEAT_STARTED.store(false, std::sync::atomic::Ordering::Release);
        log::warn!("heartbeat thread unavailable ({e}): publisher will send host status");
    }
}

impl Presenter {
    /// A viewer window on a thread of this process, starting immediately with
    /// an empty placeholder atlas so GPU device and shader init overlap with
    /// initial asset compilation.
    pub fn in_process_pending(config: tile_viewer::ViewerConfig) -> std::io::Result<Presenter> {
        let assets = tile_viewer::Assets::pending();
        Self::spawn_in_process(config, assets, 0, Tables::default())
    }

    /// A viewer window on a thread of this process.
    pub fn in_process(config: tile_viewer::ViewerConfig, compiled: Arc<Compiled>) -> std::io::Result<Presenter> {
        let assets = tile_viewer::Assets::new(compiled);
        Self::spawn_in_process(config, assets, 1, Tables::adopted(1))
    }

    fn spawn_in_process(
        config: tile_viewer::ViewerConfig,
        assets: tile_viewer::Assets,
        generation: u64,
        tables: Tables,
    ) -> std::io::Result<Presenter> {
        let (driver, display) = scene::connect();
        let _ = PUSH.set(Push::InProcess(driver.pusher()));
        let a = assets.clone();
        // The game's own windows stay as DPI aware as the game is (made
        // aware, a DPI-unaware window reports its client area in the
        // screen's pixels, and the game scales its mouse by it): only the
        // viewer's thread has the screen's pixels.
        let config = tile_viewer::ViewerConfig { process_dpi_aware: false, ..config };
        let quit = display.input_sender();
        std::thread::Builder::new().name("civ3r-viewer".into()).spawn(move || {
            struct QuitWhenStopped(scene::InputSender);
            impl Drop for QuitWhenStopped { fn drop(&mut self) { let _ = self.0.send(Input::Quit); } }
            let _quit = QuitWhenStopped(quit);
            #[cfg(windows)]
            if !inproc::dpi::thread_per_monitor_aware() {
                log::warn!("viewer: its thread could not be made DPI aware (its window in logical pixels)");
            }
            if let Err(e) = tile_viewer::run(config, a, display) {
                log::error!("viewer: {e}");
                render_errors::report(render_errors::Kind::Viewer, "in-process viewer", format_args!("{e}"));
            }
            // The drop guard also covers initialization errors and unwinding
            // before the viewer's normal close handler exists.
        })?;
        Ok(Presenter { sink: Sink::InProcess { assets, driver }, sent: Scene::default(), generation, prepared: generation, announced: generation, tables, sent_patches: Default::default(), reserve: 0, stats: PublishStats::default() })
    }

    /// Waits up to `timeout` for the in-process viewer's GPU adapter to report
    /// `max_texture_dimension_2d`, avoiding a duplicate `wgpu::Instance` probe.
    pub fn wait_max_texture(&self, timeout: std::time::Duration) -> Option<u32> {
        match &self.sink {
            Sink::InProcess { assets, .. } => assets.wait_max_texture_dimension(timeout),
            Sink::Native(n) => n.max_texture(),
            Sink::External(client) => client.max_texture(),
        }
    }

    /// The native Linux viewer (only in a Wine process with
    /// `civ3r_native.dll`).
    pub fn native(native: Native) -> Presenter {
        Self::remote(Sink::Native(native))
    }

    /// Connects to the native viewer started by the launcher. Numeric
    /// loopback addresses keep the transport on this machine; the
    /// per-launch token authenticates the session before any scenes or art.
    /// Connecting also waits for the viewer's GPU limits.
    pub fn external(fullscreen: bool) -> std::io::Result<Presenter> {
        let address = std::env::var("CIV3R_VIEWER_ADDR")
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "CIV3R_VIEWER_ADDR is required for the external viewer"))?;
        let address = external_address(&address)?;
        let token = std::env::var("CIV3R_VIEWER_TOKEN")
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "CIV3R_VIEWER_TOKEN is required for the external viewer"))?;
        if token.is_empty() {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "CIV3R_VIEWER_TOKEN must not be empty"));
        }
        let client = Arc::new(viewer_transport::Client::connect(address, &token, fullscreen)?);
        client.wake_on_input(&WAKE);
        let _ = PUSH.set(Push::External(Arc::downgrade(&client)));
        Ok(Self::remote(Sink::External(client)))
    }

    fn remote(sink: Sink) -> Presenter {
        Presenter { sink, sent: Scene::default(), generation: 0, prepared: 0, announced: 0, tables: Tables::default(), sent_patches: Default::default(), reserve: 0, stats: PublishStats::default() }
    }

    /// The remote GPU's texture limit, before compiling matching atlas
    /// tables. The in-process viewer probes its own GPU separately.
    pub fn max_texture(&self) -> Option<u32> {
        match &self.sink {
            Sink::InProcess { .. } => None,
            Sink::Native(n) => n.max_texture(),
            Sink::External(client) => client.max_texture(),
        }
    }

    /// New render assets: `compiled` for this side, `wire` for a renderer
    /// that compiles its own copy.
    pub fn set_assets(&mut self, compiled: &Arc<Compiled>, wire: &scene::wire::Assets) {
        let generation = self.prepare_assets(wire);
        self.adopt_assets(compiled, generation);
    }

    /// Announces new render assets, before this side has compiled them: a
    /// renderer compiling its own copy (the native viewer) starts now, so
    /// that both compile at once. Scenes still refer to the assets before
    /// until [`Presenter::adopt_assets`]. Returns their generation.
    pub fn prepare_assets(&mut self, wire: &scene::wire::Assets) -> u64 {
        self.prepared = self.prepared.max(self.generation) + 1;
        // (An addition to a whole description given up is not sent: the
        // renderer would only grow art no scene will name.)
        if self.tables.prepare(self.prepared, wire.append) && !matches!(self.sink, Sink::InProcess { .. }) {
            self.announced = self.prepared;
            let wire = scene::wire::Assets { generation: self.prepared, reserve: std::mem::take(&mut self.reserve), ..wire.clone() };
            match &mut self.sink {
                Sink::Native(n) => n.set_assets(&wire),
                Sink::External(client) => {
                    if let Err(error) = client.set_assets(&wire) {
                        log::error!("external viewer: assets: {error}");
                        render_errors::report(render_errors::Kind::ArtHandOver, "external viewer", format_args!("art {}: {error}", wire.generation));
                    }
                }
                Sink::InProcess { .. } => unreachable!(),
            }
        }
        self.prepared
    }

    /// Whether this presenter's remote native side hands back encoded
    /// pixel-free sprite tables via `CALL_TAKE_TABLES`, eliminating duplicate
    /// 32-bit guest compilation.
    pub fn provides_tables(&mut self) -> bool {
        match &mut self.sink {
            Sink::Native(n) => n.provides_tables(),
            Sink::InProcess { .. } | Sink::External(_) => false,
        }
    }

    /// Takes the next ready encoded table blob from `civ3r-native`
    /// (`CALL_TAKE_TABLES`), or `None` when none is ready or unsupported.
    pub fn take_tables(&mut self) -> Option<NativeTables> {
        match &mut self.sink {
            Sink::Native(n) => n.take_tables(),
            Sink::InProcess { .. } | Sink::External(_) => None,
        }
    }

    /// Returns a cloned handle to the in-process viewer's [`tile_viewer::Assets`]
    /// so the in-process art thread can verify GPU base upload before compiling
    /// differential overlays.
    pub fn in_process_assets(&self) -> Option<tile_viewer::Assets> {
        match &self.sink {
            Sink::InProcess { assets, .. } => Some(assets.clone()),
            Sink::Native(_) | Sink::External(_) => None,
        }
    }

    /// Scenes from now on refer to the assets of `generation` (prepared,
    /// `compiled` on this side); the renderer draws them with these assets
    /// only. An in-process renderer gets them (pixels and all) now.
    /// Refused (false, nothing changes) for a generation that is not of
    /// the renderer's latest sprite table ([`Tables::adoptable`]).
    pub fn adopt_assets(&mut self, compiled: &Arc<Compiled>, generation: u64) -> bool {
        if let Err(why) = self.tables.adopt(generation) {
            log::info!("art: generation {generation} not adopted: {why}");
            if Tables::refusal_is_error(why) {
                render_errors::report(render_errors::Kind::ArtNotAdopted, why, format_args!("whole art {generation}"));
            }
            return false;
        }
        self.generation = generation;
        if let Sink::InProcess { assets, .. } = &mut self.sink {
            assets.set(compiled.clone(), generation);
        }
        true
    }

    /// Like [`Presenter::adopt_assets`], publishing a differential
    /// [`render_desc::CompiledOverlay`] directly to an in-process viewer so
    /// immutable GPU base pages are reused with zero re-upload.
    pub fn adopt_overlay(&mut self, overlay: &Arc<render_desc::CompiledOverlay>, generation: u64) -> bool {
        if let Err(why) = self.tables.adopt(generation) {
            log::info!("art: overlay generation {generation} not adopted: {why}");
            if Tables::refusal_is_error(why) {
                render_errors::report(render_errors::Kind::ArtNotAdopted, why, format_args!("overlay art {generation}"));
            }
            return false;
        }
        self.generation = generation;
        if let Sink::InProcess { assets, .. } = &mut self.sink {
            assets.set_overlay_with_fallback(overlay.clone(), None, generation, 0, 0);
        }
        true
    }

    /// The whole description of `generation` was given up (its art
    /// folders are no longer shown): neither it nor an addition to it is
    /// ever named by a scene, nor is such an addition sent.
    pub fn abandon_assets(&mut self, generation: u64) {
        self.tables.abandon(generation);
        if self.announced >= generation {
            self.announced = self.generation;
        }
    }

    /// Recovers from a failed (non-superseded) replacement whole `generation`
    /// by rolling `Tables` back to the previously adopted table when possible,
    /// and resetting `announced` so `preload_pipeline_ready` does not stall.
    pub fn recover_failed_whole(&mut self, generation: u64) -> bool {
        let recovered = self.tables.rollback_whole(generation);
        if self.announced >= generation {
            self.announced = self.generation;
        }
        recovered
    }

    /// Drops a single failed addition `generation` from the pending table
    /// queue so later additions to the same table are not blocked.
    pub fn fail_growth(&mut self, generation: u64) {
        self.tables.drop_growth(generation);
        if self.announced == generation {
            self.announced = self.generation;
        }
    }

    /// The whole-description generation currently targeted by additions.
    pub fn latest_whole(&self) -> u64 {
        self.tables.latest()
    }

    /// Whether a prepared result belongs to a table replaced or abandoned.
    pub fn assets_superseded(&self, generation: u64) -> bool {
        self.tables.superseded(generation)
    }

    /// Scenes from now on refer to growth `generation` (prepared) of the
    /// assets; an in-process renderer gets `growth` (its pixels) now, a
    /// native one compiled it itself (see [`Presenter::art_status`]).
    /// Refused (false, nothing changes; this side must not apply it
    /// either) for a growth of a sprite table scenes do not name now.
    pub fn adopt_growth(&mut self, growth: &Arc<render_desc::Growth>, generation: u64) -> bool {
        if let Err(why) = self.tables.adopt(generation) {
            log::info!("art: growth {generation} not adopted: {why}");
            if Tables::refusal_is_error(why) {
                render_errors::report(render_errors::Kind::ArtNotAdopted, why, format_args!("growth {generation}"));
            }
            return false;
        }
        self.generation = generation;
        if let Sink::InProcess { assets, .. } = &mut self.sink {
            assets.grow(growth.clone(), generation);
        }
        true
    }

    /// Asks the renderer to make room in its atlas for this many colour and
    /// index pages (art expected soon): one given the art now, one
    /// compiling its own with the next art sent (index pages only).
    pub fn reserve(&mut self, pages: u32, index_pages: u32) {
        match &self.sink {
            Sink::InProcess { assets, .. } => assets.reserve(pages, index_pages),
            Sink::Native(_) | Sink::External(_) => self.reserve = index_pages,
        }
    }

    /// The latest art generation a renderer that compiles its own art has
    /// (scenes referring to it are drawn at once); `None` for one given
    /// the art.
    pub fn art_status(&mut self) -> Option<u64> {
        match &mut self.sink {
            Sink::InProcess { .. } => None,
            Sink::Native(n) => Some(n.status()),
            Sink::External(client) => Some(client.status()),
        }
    }

    /// Whether the atlas used by current scenes is uploaded. Optional preview
    /// replacement must not wait for an abandoned, newer announcement.
    pub fn current_assets_ready(&mut self) -> bool {
        let uploaded = match &mut self.sink {
            Sink::InProcess { assets, .. } => assets.uploaded_generation(),
            Sink::Native(n) => n.uploaded_generation(),
            Sink::External(client) => client.uploaded_generation(),
        };
        uploaded >= self.generation
    }

    /// Whether every art request sent so far has reached the drawable GPU
    /// atlas.
    pub fn preload_ready(&mut self) -> bool {
        self.preload_pipeline_ready(0)
    }

    /// Whether at most `max_in_flight` art generations are still ahead of the
    /// GPU upload watermark (allowing 1-chunk CPU/GPU pipelining during
    /// background preload once the initial atlas has uploaded).
    pub fn preload_pipeline_ready(&mut self, max_in_flight: u64) -> bool {
        let uploaded = match &mut self.sink {
            Sink::InProcess { assets, .. } => assets.uploaded_generation(),
            Sink::Native(n) => n.uploaded_generation(),
            Sink::External(client) => client.uploaded_generation(),
        };
        if uploaded == 0 && max_in_flight > 0 {
            return false;
        }
        // Suppressed additions to abandoned tables never reach the renderer.
        // An in-process renderer receives art only when it is adopted.
        self.announced.max(self.generation).saturating_sub(uploaded) <= max_in_flight
    }

    /// Whether the renderer is currently at its in-flight batch cap
    /// (`Driver::MAX_IN_FLIGHT = 4`) and would reject a publish. Checked
    /// BEFORE diffing or wire-encoding so no CPU work is wasted on busy rounds.
    fn is_busy(&mut self) -> bool {
        match &mut self.sink {
            Sink::InProcess { driver, .. } => driver.busy(),
            Sink::External(client) => client.busy(),
            Sink::Native(n) => n.is_busy(),
        }
    }

    /// Whether the native viewer wakes `presenter::WAKE` directly when
    /// compiled tables arrive (eliminating 2 ms `CALL_TAKE_TABLES` polling).
    pub fn has_table_wakeup(&self) -> bool {
        match &self.sink {
            Sink::Native(n) => n.has_table_wakeup(),
            Sink::InProcess { .. } | Sink::External(_) => false,
        }
    }

    /// Makes the renderer's scene `scene`, sending only what changed.
    /// While the renderer has not taken the last batch, nothing is sent: what
    /// changed goes with a later one (a slow renderer does not queue up
    /// batches). Whether the renderer has everything (else publish again).
    pub fn publish(&mut self, mut scene: Scene) -> bool {
        self.stats = PublishStats::default();
        if self.is_busy() { return false; }
        let t = std::time::Instant::now();
        scene.assets = self.generation;
        scene.patches.retain(|p| self.sent_patches.get(&p.sprite) != Some(&p.rgba));
        let mut updates = scene.updates_since(&self.sent);
        self.stats.diff = t.elapsed();
        if updates.is_empty() {
            return true;
        }
        // (Every message says whether the game answers, `send_host`.)
        updates.push(Update::Host(self.host_status()));
        self.stats.updates = updates.len();
        self.stats.cells = updates
            .iter()
            .map(|u| match u {
                Update::Cells(c) => c.len(),
                Update::Phases(c) => c.len(),
                Update::Offsets(c) => c.len(),
                _ => 0,
            })
            .sum();
        let t = std::time::Instant::now();
        let taken = match &mut self.sink {
            Sink::InProcess { driver, .. } => driver.send(updates),
            Sink::Native(n) => {
                let (taken, bytes) = n.publish(&updates);
                self.stats.bytes = bytes;
                taken
            }
            Sink::External(client) => {
                let (taken, bytes) = client.publish(&updates);
                self.stats.bytes = bytes;
                taken
            }
        };
        self.stats.send = t.elapsed();
        let t = std::time::Instant::now();
        if taken {
            for p in scene.patches.drain(..) {
                self.sent_patches.insert(p.sprite, p.rgba);
            }
            self.sent = scene;
        }
        self.stats.keep = t.elapsed();
        taken
    }

    /// Publishes an incrementally maintained `scene` without cloning its
    /// multi-MiB layer buffers. When `dirty_cells` is `Some(cells)`, only
    /// those `(col, row)` coordinates are diffed and copied into `self.sent`;
    /// when `None`, performs a full diff once (e.g. map load or Title -> Map).
    pub fn publish_incremental(&mut self, scene: &mut Scene, dirty_cells: Option<&[(u32, u32)]>) -> bool {
        self.stats = PublishStats::default();
        if self.is_busy() { return false; }
        let t = std::time::Instant::now();
        scene.assets = self.generation;
        scene.patches.retain(|p| self.sent_patches.get(&p.sprite) != Some(&p.rgba));
        let mut updates = match dirty_cells {
            Some(cells) => updates_since_dirty(scene, &self.sent, cells),
            None => scene.updates_since(&self.sent),
        };
        self.stats.diff = t.elapsed();
        if updates.is_empty() {
            return true;
        }
        updates.push(Update::Host(self.host_status()));
        self.stats.updates = updates.len();
        self.stats.cells = updates
            .iter()
            .map(|u| match u {
                Update::Cells(c) => c.len(),
                Update::Phases(c) => c.len(),
                Update::Offsets(c) => c.len(),
                _ => 0,
            })
            .sum();
        let t = std::time::Instant::now();
        let taken = match &mut self.sink {
            Sink::InProcess { driver, .. } => driver.send(updates),
            Sink::Native(n) => {
                let (taken, bytes) = n.publish(&updates);
                self.stats.bytes = bytes;
                taken
            }
            Sink::External(client) => {
                let (taken, bytes) = client.publish(&updates);
                self.stats.bytes = bytes;
                taken
            }
        };
        self.stats.send = t.elapsed();
        let t = std::time::Instant::now();
        if taken {
            for p in scene.patches.drain(..) {
                self.sent_patches.insert(p.sprite, p.rgba);
            }
            match dirty_cells {
                Some(cells) => sync_sent_incremental(&mut self.sent, scene, cells),
                None => self.sent = scene.clone(),
            }
        }
        self.stats.keep = t.elapsed();
        taken
    }

    /// Sends the host's status (`crate::heartbeat`) on its own, whatever
    /// changed: the viewer takes no status for a while as the publisher or
    /// the connection gone silent. Not part of the scene sent.
    pub fn send_host(&mut self) {
        let updates = vec![Update::Host(self.host_status())];
        match &mut self.sink {
            Sink::InProcess { driver, .. } => {
                driver.send(updates);
            }
            Sink::Native(n) => {
                n.publish(&updates);
            }
            Sink::External(client) => {
                client.publish(&updates);
            }
        }
    }

    /// Tells the renderer that the game quits (`Update::Close`,
    /// `crate::session_end`): it shows nothing newer and closes. False if
    /// it did not take it (busy: ask again).
    pub fn close(&mut self) -> bool {
        let close = vec![Update::Close];
        match &mut self.sink {
            Sink::InProcess { driver, .. } => driver.send(close),
            // (Pushed when the library takes pushes: never busy.)
            Sink::Native(n) => n.publish(&close).0 || push(close),
            Sink::External(client) => client.publish(&close).0 || client.push(&close),
        }
    }

    /// The host's status for the renderer, with this side's render errors
    /// for its on-screen count: not for an in-process renderer, which counts
    /// them itself (the same `render_errors::ERRORS`).
    fn host_status(&self) -> scene::HostStatus {
        let render_errors = match self.sink {
            Sink::InProcess { .. } => 0,
            Sink::Native(_) | Sink::External(_) => render_errors::total() as u32,
        };
        scene::HostStatus { render_errors, ..crate::heartbeat::status() }
    }

    pub fn take_input(&mut self) -> Vec<Input> {
        let input = match &mut self.sink {
            Sink::InProcess { driver, .. } => driver.take_input(),
            Sink::Native(n) => n.take_input(),
            Sink::External(client) => client.take_input(),
        };
        intercept_immediate_input(input)
    }

    /// Writes what the renderer logged into this log (the native viewer's
    /// lines from `info` up; an in-process viewer logs here itself).
    pub fn forward_log(&mut self) {
        match &mut self.sink {
            Sink::Native(n) => {
                for line in n.take_log() {
                    // (Its render errors go to the render error log.)
                    if line.target == render_errors::TARGET && render_errors::absorb(&line.message, render_errors::Origin::Native) {
                        continue;
                    }
                    log::log!(target: "civ3r_native", line.level, "{}: {}", line.target, line.message);
                }
            }
            Sink::External(client) => {
                for line in client.take_log() {
                    if render_errors::absorb(&line, render_errors::Origin::Viewer) {
                        continue;
                    }
                    log::info!(target: "civ3r_external", "{line}");
                }
            }
            Sink::InProcess { .. } => {}
        }
    }

    /// Which renderer this is, for the log.
    pub fn describe(&self) -> &'static str {
        match self.sink {
            Sink::InProcess { .. } => "in-process: the viewer is a window of the game's own (32-bit Windows) process",
            Sink::Native(_) => "native: the viewer is native Linux code in the game's process (civ3r_native.dll's unixlib, Wine's new WoW64)",
            Sink::External(_) => "external: the viewer is a native process connected over an authenticated loopback socket",
        }
    }
}

/// The sprite tables (whole descriptions) behind the art generations, so
/// that a scene never names a generation whose sprite ids mean other art
/// in the renderer than on this side. Each prepared generation is of one
/// whole description (its own, or the one an addition grows). A renderer
/// compiling its own copy grows the latest whole it was sent and drops
/// what it had for an older one, whether this side finished that whole or
/// gave it up: so only generations of the latest whole are adopted, a
/// growth only while its whole is the adopted one, and nothing of a whole
/// given up ([`Tables::abandon`]).
#[derive(Debug, Default)]
pub struct Tables {
    /// Prepared and not adopted yet: generation, its whole description.
    of: std::collections::BTreeMap<u64, u64>,
    /// The latest whole prepared, and whether it was given up.
    latest: u64,
    abandoned: bool,
    /// The whole description scenes name now.
    adopted: u64,
}

impl Tables {
    /// Whole description `generation` in use from the start.
    pub fn adopted(generation: u64) -> Tables {
        Tables { latest: generation, adopted: generation, ..Tables::default() }
    }

    /// Records prepared `generation` (an addition: to the latest whole);
    /// false for an addition to a whole given up (not to be sent).
    pub fn prepare(&mut self, generation: u64, append: bool) -> bool {
        if !append {
            self.latest = generation;
            self.abandoned = false;
        }
        self.of.insert(generation, self.latest);
        !(append && self.abandoned)
    }

    /// Whole description `generation` given up.
    pub fn abandon(&mut self, generation: u64) {
        if generation == self.latest {
            self.abandoned = true;
        }
        self.of.retain(|_, whole| *whole != generation);
    }

    /// Rolls back a failed non-superseded whole description `generation` to
    /// the previously adopted table if one exists; otherwise abandons it.
    pub fn rollback_whole(&mut self, generation: u64) -> bool {
        self.of.retain(|_, whole| *whole != generation);
        if generation == self.latest && self.adopted != 0 && self.adopted != generation {
            self.latest = self.adopted;
            self.abandoned = false;
            true
        } else {
            if generation == self.latest {
                self.abandoned = true;
            }
            false
        }
    }

    /// Drops a single failed addition `generation` from `self.of` so later
    /// additions to the same table are not blocked by `EARLIER_GROWTH`.
    pub fn drop_growth(&mut self, generation: u64) {
        if self.of.get(&generation).is_some_and(|&whole| whole != generation) {
            self.of.remove(&generation);
        }
    }

    /// The latest whole-description generation.
    pub fn latest(&self) -> u64 {
        self.latest
    }

    /// Whether a result can be discarded without waiting for its upload.
    pub fn superseded(&self, generation: u64) -> bool {
        self.abandoned || self.of.get(&generation).is_none_or(|whole| *whole != self.latest)
    }

    /// Whether scenes may name `generation` from now on.
    pub fn adoptable(&self, generation: u64) -> Result<(), &'static str> {
        let Some(&whole) = self.of.get(&generation) else { return Err("not prepared, or of a whole description given up") };
        if whole != self.latest {
            return Err("of a sprite table superseded by a newer whole description");
        }
        if self.abandoned {
            return Err("of a whole description given up");
        }
        if whole != generation {
            if whole != self.adopted {
                return Err(Self::NOT_ADOPTED_TABLE);
            }
            if self.of.range(..generation).any(|(_, prior)| *prior == whole) {
                return Err(Self::EARLIER_GROWTH);
            }
        }
        Ok(())
    }

    /// Whether refusal `why` ([`Tables::adoptable`]) is a render error:
    /// art adopted out of order. The rest are routine: art of a table that
    /// a newer whole description replaced, or one given up (the art
    /// folders changed), is dropped as intended.
    pub fn refusal_is_error(why: &str) -> bool {
        matches!(why, Self::NOT_ADOPTED_TABLE | Self::EARLIER_GROWTH)
    }

    const NOT_ADOPTED_TABLE: &'static str = "grows a sprite table that is not the adopted one";
    const EARLIER_GROWTH: &'static str = "an earlier growth of this sprite table is not adopted yet";

    /// Adopts `generation` if [`Tables::adoptable`].
    pub fn adopt(&mut self, generation: u64) -> Result<(), &'static str> {
        self.adoptable(generation)?;
        self.adopted = self.of[&generation];
        self.of.retain(|g, _| *g > generation);
        Ok(())
    }
}

fn external_address(value: &str) -> std::io::Result<std::net::SocketAddr> {
    let address: std::net::SocketAddr = value.parse()
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "CIV3R_VIEWER_ADDR must be a numeric loopback socket address"))?;
    if !address.ip().is_loopback() || address.port() == 0 {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "CIV3R_VIEWER_ADDR must use a loopback address and a nonzero port"));
    }
    Ok(address)
}

/// The native viewer (only in a Wine process with `civ3r_native.dll`).
pub struct Native {
    #[cfg(all(windows, target_arch = "x86"))]
    lib: wine_unixlib::pe::UnixLib,
    #[cfg(all(windows, target_arch = "x86"))]
    upload_status: Option<bool>,
    #[cfg(all(windows, target_arch = "x86"))]
    take_tables_supported: Option<bool>,
    #[cfg(all(windows, target_arch = "x86"))]
    publish_status_supported: bool,
    #[cfg(all(windows, target_arch = "x86"))]
    last_in_flight: u32,
    #[cfg(all(windows, target_arch = "x86"))]
    tables_ready: Arc<std::sync::atomic::AtomicBool>,
    #[cfg(all(windows, target_arch = "x86"))]
    input_thread_active: Arc<std::sync::atomic::AtomicBool>,
    #[cfg(all(windows, target_arch = "x86"))]
    tables_buf: Vec<u8>,
    fullscreen: bool,
    input: Vec<u8>,
    log: Vec<u8>,
    #[cfg(all(windows, target_arch = "x86"))]
    quit_reported: bool,
    /// Input taken by a thread of its own (`civ3r-input`) as it arrives,
    /// which rings [`WAKE`]: the publisher goes on at once. `None` until the
    /// first take, and with an older library that cannot wait for input.
    #[cfg(all(windows, target_arch = "x86"))]
    arriving: Option<Option<Arc<handoff::Mailbox<Input>>>>,
}

/// How long one wait of the input thread for input lasts (it waits again).
#[cfg(all(windows, target_arch = "x86"))]
const INPUT_WAIT_MS: u32 = 200;

impl Native {
    #[cfg(all(windows, target_arch = "x86"))]
    pub fn load(fullscreen: bool) -> Result<Native, String> {
        let lib = wine_unixlib::pe::UnixLib::load("civ3r_native.dll").map_err(|s| format!("civ3r_native.dll: status {s:#x}"))?;
        let mut limits = civ3r_native::Limits::default();
        let limits_ok = lib.call(civ3r_native::CALL_LIMITS, &mut limits) == 0;
        if limits_ok && limits._pad & civ3r_native::LIMIT_PUSH != 0 {
            let _ = PUSH.set(Push::Native(lib));
        }
        let take_tables_supported = limits_ok.then_some(limits._pad & civ3r_native::LIMIT_TAKE_TABLES != 0);
        let publish_status_supported = limits_ok && limits._pad & civ3r_native::LIMIT_PUBLISH_STATUS != 0;
        Ok(Native {
            lib,
            upload_status: None,
            take_tables_supported,
            publish_status_supported,
            last_in_flight: 0,
            tables_ready: Arc::new(std::sync::atomic::AtomicBool::new(true)),
            input_thread_active: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            tables_buf: vec![0; 256 * 1024],
            fullscreen,
            input: vec![0; 64 * 1024],
            log: vec![0; 16 * 1024],
            quit_reported: false,
            arriving: None,
        })
    }

    fn has_table_wakeup(&self) -> bool {
        #[cfg(all(windows, target_arch = "x86"))]
        {
            self.publish_status_supported && self.input_thread_active.load(std::sync::atomic::Ordering::Acquire)
        }
        #[cfg(not(all(windows, target_arch = "x86")))]
        false
    }

    /// Checks whether the native viewer's in-flight scene queue is full
    /// (`Driver::MAX_IN_FLIGHT = 4`) before the publisher diffs and encodes.
    /// Zero syscalls when the last publish reported queue headroom; runs a
    /// zero-byte `CALL_PUBLISH_STATUS` probe only when at capacity.
    fn is_busy(&mut self) -> bool {
        #[cfg(all(windows, target_arch = "x86"))]
        {
            if !self.publish_status_supported {
                return false;
            }
            if self.last_in_flight < scene::Driver::MAX_IN_FLIGHT as u32 {
                return false;
            }
            let mut args = civ3r_native::PublishStatus::default();
            if self.lib.call(civ3r_native::CALL_PUBLISH_STATUS, &mut args) == 0 {
                self.absorb_status(&args);
                args.flags & civ3r_native::PIGGYBACK_BUSY != 0
            } else {
                false
            }
        }
        #[cfg(not(all(windows, target_arch = "x86")))]
        false
    }

    #[cfg(all(windows, target_arch = "x86"))]
    fn absorb_status(&mut self, args: &civ3r_native::PublishStatus) {
        self.last_in_flight = args.in_flight;
        if args.flags & civ3r_native::PIGGYBACK_TABLES_READY != 0 {
            self.tables_ready.store(true, std::sync::atomic::Ordering::Release);
            WAKE.ring();
        }
    }

    /// Whether the loaded native library advertises `LIMIT_TAKE_TABLES`.
    pub fn provides_tables(&mut self) -> bool {
        #[cfg(all(windows, target_arch = "x86"))]
        {
            *self.take_tables_supported.get_or_insert_with(|| {
                let mut limits = civ3r_native::Limits::default();
                self.lib.call(civ3r_native::CALL_LIMITS, &mut limits) == 0
                    && limits._pad & civ3r_native::LIMIT_TAKE_TABLES != 0
            })
        }
        #[cfg(not(all(windows, target_arch = "x86")))]
        false
    }

    /// Takes the next ready encoded table blob via `CALL_TAKE_TABLES`.
    pub fn take_tables(&mut self) -> Option<NativeTables> {
        #[cfg(all(windows, target_arch = "x86"))]
        {
            if !self.provides_tables() {
                return None;
            }
            // Once `civ3r-input` is active and piggybacking `PIGGYBACK_TABLES_READY`,
            // avoid polling `CALL_TAKE_TABLES` when no table is queued. Before
            // `civ3r-input` starts (during initial startup), poll directly.
            if self.has_table_wakeup()
                && !self.tables_ready.load(std::sync::atomic::Ordering::Acquire)
            {
                return None;
            }
            loop {
                let mut args = civ3r_native::TakeTables {
                    out: wine_unixlib::pe::buffer_mut(&mut self.tables_buf),
                    ..Default::default()
                };
                match self.lib.call(civ3r_native::CALL_TAKE_TABLES, &mut args) {
                    0 => {
                        if args.kind == civ3r_native::TAKE_TABLES_NONE {
                            self.tables_ready.store(false, std::sync::atomic::Ordering::Release);
                            return None;
                        }
                        let generation = args.generation_lo as u64 | (args.generation_hi as u64) << 32;
                        let len = (args.len as usize).min(self.tables_buf.len());
                        return Some(NativeTables {
                            generation,
                            kind: args.kind,
                            bytes: self.tables_buf[..len].to_vec(),
                        });
                    }
                    wine_unixlib::STATUS_BUFFER_TOO_SMALL => {
                        self.tables_buf.resize(args.len as usize, 0);
                    }
                    status => {
                        log::warn!("native viewer: take_tables: status {status:#x}");
                        return None;
                    }
                }
            }
        }
        #[cfg(not(all(windows, target_arch = "x86")))]
        None
    }

    /// The input thread's mailbox, started at the first call if the library
    /// waits for input.
    #[cfg(all(windows, target_arch = "x86"))]
    fn arriving(&mut self) -> Option<Arc<handoff::Mailbox<Input>>> {
        let lib = self.lib;
        let publish_status_supported = self.publish_status_supported;
        let tables_ready = Arc::clone(&self.tables_ready);
        let input_thread_active = Arc::clone(&self.input_thread_active);
        self.arriving.get_or_insert_with(|| {
            let mut limits = civ3r_native::Limits::default();
            let known = lib.call(civ3r_native::CALL_LIMITS, &mut limits) == 0;
            if known && limits._pad & civ3r_native::LIMIT_PUSH != 0 {
                let _ = PUSH.set(Push::Native(lib));
            }
            if !known || limits._pad & civ3r_native::LIMIT_INPUT_WAIT == 0 {
                log::info!("native viewer: input is polled (the library cannot wait for it)");
                return None;
            }
            let mailbox = Arc::new(handoff::Mailbox::new());
            let to = mailbox.clone();
            let spawned = std::thread::Builder::new().name("civ3r-input".into()).spawn(move || {
                input_thread_active.store(true, std::sync::atomic::Ordering::Release);
                let mut buffer = vec![0u8; 64 * 1024];
                let quit = |to: &handoff::Mailbox<Input>| {
                    input_thread_active.store(false, std::sync::atomic::Ordering::Release);
                    to.send(Input::Quit);
                    WAKE.ring();
                };
                loop {
                    let mut args = civ3r_native::TakeInput { out: wine_unixlib::pe::buffer_mut(&mut buffer), len: 0, _pad: INPUT_WAIT_MS };
                    match lib.call(civ3r_native::CALL_INPUT, &mut args) {
                        0 => {
                            let piggyback_tables = publish_status_supported
                                && args._pad & civ3r_native::PIGGYBACK_TABLES_READY != 0;
                            if piggyback_tables {
                                tables_ready.store(true, std::sync::atomic::Ordering::Release);
                            }
                            match scene::wire::decode_input(&buffer[..args.len as usize]) {
                                Ok(input) => {
                                    // Dispatch camera arrival receipts immediately on `civ3r-input`
                                    // so the game thread wakes without waiting for a publisher round.
                                    let remaining = intercept_immediate_input(input);
                                    if !remaining.is_empty() {
                                        remaining.into_iter().for_each(|i| to.send(i));
                                        WAKE.ring();
                                    } else if piggyback_tables {
                                        WAKE.ring();
                                    }
                                }
                                Err(error) => {
                                    log::error!("native viewer input: {error}");
                                    render_errors::report(render_errors::Kind::SceneTransfer, "input from the native viewer", format_args!("{error}"));
                                    return quit(&to);
                                }
                            }
                        }
                        wine_unixlib::STATUS_BUFFER_TOO_SMALL => buffer.resize(args.len as usize, 0),
                        status => {
                            log::error!("native viewer input: status {status:#x}");
                            render_errors::report(render_errors::Kind::SceneTransfer, "input from the native viewer", format_args!("status {status:#x}"));
                            return quit(&to);
                        }
                    }
                }
            });
            match spawned {
                Ok(_) => Some(mailbox),
                Err(e) => {
                    log::warn!("native viewer: no input thread ({e}): input is polled");
                    None
                }
            }
        }).clone()
    }

    #[cfg(not(all(windows, target_arch = "x86")))]
    pub fn load(_fullscreen: bool) -> Result<Native, String> {
        Err("the native viewer needs a 32-bit Wine process".into())
    }

    /// The largest texture side of the native viewer's GPU (`None` if it
    /// cannot tell, e.g. an older `civ3r_native.so`).
    pub fn max_texture(&self) -> Option<u32> {
        #[cfg(all(windows, target_arch = "x86"))]
        {
            let mut args = civ3r_native::Limits::default();
            match self.lib.call(civ3r_native::CALL_LIMITS, &mut args) {
                0 if args.max_texture > 0 => Some(args.max_texture),
                status => {
                    log::warn!("native viewer: limits: status {status:#x}");
                    None
                }
            }
        }
        #[cfg(not(all(windows, target_arch = "x86")))]
        None
    }

    fn set_assets(&mut self, wire: &scene::wire::Assets) {
        #[cfg(all(windows, target_arch = "x86"))]
        {
            let bytes = scene::wire::encode_assets(wire);
            let mut args = civ3r_native::Assets { data: wine_unixlib::pe::buffer(&bytes), flags: self.fullscreen as u32, _pad: 0 };
            let status = self.lib.call(civ3r_native::CALL_ASSETS, &mut args);
            if status != 0 {
                log::error!("native viewer: assets: status {status:#x}");
                render_errors::report(render_errors::Kind::ArtHandOver, "native viewer", format_args!("art {}: status {status:#x}", wire.generation));
            }
        }
        #[cfg(not(all(windows, target_arch = "x86")))]
        let _ = (wire, self.fullscreen);
    }

    /// The latest art generation it has compiled (see `civ3r_native::ArtStatus`).
    fn status(&mut self) -> u64 {
        #[cfg(all(windows, target_arch = "x86"))]
        {
            let mut args = civ3r_native::ArtStatus::default();
            if self.lib.call(civ3r_native::CALL_STATUS, &mut args) != 0 {
                return 0;
            }
            args.generation_lo as u64 | (args.generation_hi as u64) << 32
        }
        #[cfg(not(all(windows, target_arch = "x86")))]
        0
    }

    /// The latest art committed to the drawable atlas. An older native
    /// library without this call safely disables optional preloading.
    fn uploaded_generation(&mut self) -> u64 {
        #[cfg(all(windows, target_arch = "x86"))]
        {
            let supported = *self.upload_status.get_or_insert_with(|| {
                let mut limits = civ3r_native::Limits::default();
                self.lib.call(civ3r_native::CALL_LIMITS, &mut limits) == 0 && limits._pad & civ3r_native::LIMIT_UPLOADED != 0
            });
            if !supported { return 0; }
            let mut args = civ3r_native::ArtStatus::default();
            if self.lib.call(civ3r_native::CALL_UPLOADED, &mut args) != 0 {
                return 0;
            }
            args.generation_lo as u64 | (args.generation_hi as u64) << 32
        }
        #[cfg(not(all(windows, target_arch = "x86")))]
        0
    }

    /// Whether the native viewer took `updates` (not when busy), and their
    /// size on the wire.
    fn publish(&mut self, updates: &[Update]) -> (bool, usize) {
        #[cfg(all(windows, target_arch = "x86"))]
        {
            let bytes = scene::wire::encode_updates(updates);
            let status = if self.publish_status_supported {
                let mut args = civ3r_native::PublishStatus {
                    scene: wine_unixlib::pe::buffer(&bytes),
                    ..Default::default()
                };
                let status = self.lib.call(civ3r_native::CALL_PUBLISH_STATUS, &mut args);
                if status == 0 || status == wine_unixlib::STATUS_DEVICE_BUSY {
                    self.absorb_status(&args);
                }
                status
            } else {
                let mut args = civ3r_native::Publish { scene: wine_unixlib::pe::buffer(&bytes) };
                self.lib.call(civ3r_native::CALL_PUBLISH, &mut args)
            };
            if status != 0 && status != wine_unixlib::STATUS_DEVICE_BUSY {
                report_native_transfer_failure(
                    &NATIVE_PUBLISH_WARN,
                    "publish",
                    "publishing updates to the native viewer",
                    status,
                    bytes.len(),
                );
            }
            (status == 0, bytes.len())
        }
        #[cfg(not(all(windows, target_arch = "x86")))]
        {
            let _ = updates;
            (false, 0)
        }
    }

    fn take_log(&mut self) -> Vec<civ3r_native::log_lines::LogLine> {
        #[cfg(all(windows, target_arch = "x86"))]
        {
            loop {
                let mut args = civ3r_native::TakeLog { out: wine_unixlib::pe::buffer_mut(&mut self.log), len: 0, _pad: 0 };
                match self.lib.call(civ3r_native::CALL_LOG, &mut args) {
                    0 => return civ3r_native::log_lines::decode(&self.log[..args.len as usize]).unwrap_or_default(),
                    wine_unixlib::STATUS_BUFFER_TOO_SMALL => self.log.resize(args.len as usize, 0),
                    _ => return Vec::new(),
                }
            }
        }
        #[cfg(not(all(windows, target_arch = "x86")))]
        {
            let _ = &self.log;
            Vec::new()
        }
    }

    fn take_input(&mut self) -> Vec<Input> {
        #[cfg(all(windows, target_arch = "x86"))]
        {
            if self.quit_reported { return Vec::new(); }
            if let Some(arriving) = self.arriving() {
                return arriving.drain().collect();
            }
            loop {
                let mut args = civ3r_native::TakeInput { out: wine_unixlib::pe::buffer_mut(&mut self.input), len: 0, _pad: 0 };
                match self.lib.call(civ3r_native::CALL_INPUT, &mut args) {
                    0 => match scene::wire::decode_input(&self.input[..args.len as usize]) {
                        Ok(input) => return input,
                        Err(error) => {
                            log::error!("native viewer input: {error}");
                            render_errors::report(render_errors::Kind::SceneTransfer, "input from the native viewer", format_args!("{error}"));
                            self.quit_reported = true;
                            return vec![Input::Quit];
                        }
                    },
                    wine_unixlib::STATUS_BUFFER_TOO_SMALL => self.input.resize(args.len as usize, 0),
                    status => {
                        log::error!("native viewer input: status {status:#x}");
                        render_errors::report(render_errors::Kind::SceneTransfer, "input from the native viewer", format_args!("status {status:#x}"));
                        self.quit_reported = true;
                        return vec![Input::Quit];
                    },
                }
            }
        }
        #[cfg(not(all(windows, target_arch = "x86")))]
        {
            let _ = &self.input;
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{external_address, Presenter, Sink};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};
    use scene::{Input, Scene};
    use viewer_transport::{Client, Message, accept, read_message, write_message};

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    fn input_marker(presenter: &mut Presenter, width: u32) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let inputs = presenter.take_input();
            if inputs.iter().any(|i| matches!(i, Input::Resized { width: w, .. } if *w == width)) { return; }
            assert!(!inputs.iter().any(|i| matches!(i, Input::Quit)), "viewer disconnected before marker");
            assert!(Instant::now() < deadline, "viewer marker timed out");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn preview_replacement_waits_only_for_adopted_assets_not_abandoned_uploads() {
        let (driver, _display) = scene::connect();
        let compiled = crate::assets::compile("grid = { layout = 'orthogonal', step = [1, 1] }", civ3_assets::GameFiles::with_roots(Vec::new())).unwrap();
        let assets = tile_viewer::Assets::new(std::sync::Arc::new(compiled));
        let mut presenter = Presenter::remote(Sink::InProcess { driver, assets });
        assert!(presenter.current_assets_ready());
        // Mirror a remote-only optional whole announcement that was canceled
        // before an upload. The active title/menu atlas remains generation0.
        presenter.announced = 9;
        presenter.tables.prepare(9, false);
        presenter.abandon_assets(9);
        assert!(presenter.preload_ready(), "abandoned art must not stall preload_pipeline_ready");
        assert!(presenter.current_assets_ready(), "latest preview replacement must recover without waiting for canceled optional art");
    }

    #[test]
    fn external_viewer_accepts_only_numeric_loopback_sessions() {
        for address in ["127.0.0.1:41877", "[::1]:41877"] {
            assert!(external_address(address).is_ok(), "{address}");
        }
        for address in ["localhost:41877", "192.168.0.1:41877", "[::]:41877", "0.0.0.0:41877", "127.0.0.1:0", "127.0.0.1", ""] {
            assert_eq!(external_address(address).unwrap_err().kind(), std::io::ErrorKind::InvalidInput, "{address}");
        }
    }

    #[test]
    fn external_art_readiness_scene_backpressure_and_disconnect() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (step, advance) = mpsc::channel();
        let (observed, received) = mpsc::channel();
        let host = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let (mut stream, fullscreen) = accept(stream, TOKEN, 8192).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            stream.set_write_timeout(Some(Duration::from_secs(5))).unwrap();
            assert!(fullscreen);
            let Message::Assets(bytes) = read_message(&mut stream).unwrap() else { panic!("expected assets") };
            let assets = scene::wire::decode_assets(&bytes).unwrap();
            assert_eq!(assets.generation, 1);
            assert_eq!(assets.reserve, 7);
            assert!(!assets.append);
            observed.send(()).unwrap();
            advance.recv_timeout(Duration::from_secs(5)).unwrap();
            write_message(&mut stream, &Message::Status { processed: 1, uploaded: 0 }).unwrap();
            write_message(&mut stream, &Message::Input(scene::wire::encode_input(&[Input::Resized { width: 1, height: 1 }]))).unwrap();
            let Message::Scene { serial, bytes } = read_message(&mut stream).unwrap() else { panic!("expected scene") };
            let mut scene = Scene::default();
            for update in scene::wire::decode_updates(&bytes).unwrap() { scene.apply(update); }
            assert_eq!(scene.assets, 1);
            assert_eq!(scene.tick, 17);
            observed.send(()).unwrap();
            advance.recv_timeout(Duration::from_secs(5)).unwrap();
            write_message(&mut stream, &Message::SceneTaken(serial)).unwrap();
            write_message(&mut stream, &Message::Status { processed: 1, uploaded: 1 }).unwrap();
            write_message(&mut stream, &Message::Input(scene::wire::encode_input(&[Input::Resized { width: 2, height: 1 }]))).unwrap();
            advance.recv_timeout(Duration::from_secs(5)).unwrap();
        });
        let client = std::sync::Arc::new(Client::connect(address, TOKEN, true).unwrap());
        let mut presenter = Presenter::remote(Sink::External(client));
        assert_eq!(presenter.max_texture(), Some(8192));
        presenter.reserve(19, 7);
        let generation = presenter.prepare_assets(&scene::wire::Assets {
            description: "[grid]".into(), roots: vec!["C:\\Game".into()], generation: 0, append: false, reserve: 0, context: String::new(),
        });
        assert_eq!(generation, 1);
        presenter.generation = generation;
        received.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(presenter.art_status(), Some(0));
        assert!(!presenter.preload_ready());
        step.send(()).unwrap();
        input_marker(&mut presenter, 1);
        assert_eq!(presenter.art_status(), Some(1));
        assert!(!presenter.preload_ready(), "CPU art completion must not admit preload");
        assert!(presenter.publish(Scene { tick: 17, ..Default::default() }));
        received.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(!presenter.publish(Scene { tick: 18, ..Default::default() }));
        assert_eq!(presenter.sent.tick, 17, "a busy renderer must not advance the sent scene");
        step.send(()).unwrap();
        input_marker(&mut presenter, 2);
        assert!(presenter.preload_ready());
        presenter.abandon_assets(generation);
        let suppressed = presenter.prepare_assets(&scene::wire::Assets {
            description: "unused".into(), roots: Vec::new(), generation: 0, append: true, reserve: 0, context: String::new(),
        });
        assert!(suppressed > generation);
        assert!(presenter.preload_ready(), "an unsent abandoned addition cannot wait for an upload");
        assert!(matches!(&presenter.sink, Sink::External(client) if !client.busy()));
        step.send(()).unwrap();
        host.join().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if presenter.take_input().iter().any(|i| matches!(i, Input::Quit)) { break; }
            assert!(Instant::now() < deadline, "a lost host must restore the game window through Quit");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(presenter.take_input().is_empty(), "disconnect must emit Quit once");
        assert!(!presenter.publish(Scene { tick: 18, ..Default::default() }));
    }

    #[test]
    fn external_push_delivers_walk_while_scene_is_busy_and_clears_after_drop() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (done_tx, done_rx) = mpsc::channel();
        let host = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let (mut stream, _) = accept(stream, TOKEN, 8192).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let Message::Scene { serial, .. } = read_message(&mut stream).unwrap() else { panic!("expected scene") };
            let Message::Push(bytes) = read_message(&mut stream).unwrap() else { panic!("expected push") };
            let updates = scene::wire::decode_updates(&bytes).unwrap();
            assert!(matches!(updates.as_slice(), [scene::Update::Walk(w)] if w.key == 9));
            write_message(&mut stream, &Message::SceneTaken(serial)).unwrap();
            done_tx.send(()).unwrap();
        });
        let client = std::sync::Arc::new(Client::connect(address, TOKEN, false).unwrap());
        let weak = std::sync::Arc::downgrade(&client);
        let mut presenter = Presenter::remote(Sink::External(client));
        assert!(presenter.publish(Scene { tick: 5, ..Default::default() }));
        let walk = scene::Walk { key: 9, serial: 1, origin: (64, 32), tiles: vec![scene::WalkTile { start_ms: 10, way: (64, 32), ms: 100 }], planned: 0 };
        assert!(weak.upgrade().is_some_and(|c| c.push(&[scene::Update::Walk(walk)])));
        done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        drop(presenter);
        assert!(weak.upgrade().is_none(), "dropping Presenter must release Client immediately");
        host.join().unwrap();
    }
}

#[cfg(test)]
mod table_tests {
    use super::Tables;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    /// The crash of 2026-10-19: the whole description for a scenario's art
    /// (generation 2) was given up on this side after it was sent; the
    /// renderer built it anyway and grew it with the next addition (3).
    /// Adopting 3 had scenes name the scenario's table with the base
    /// table's sprite ids: garbage text, no backgrounds.
    #[test]
    fn nothing_of_a_whole_description_given_up_is_adopted_or_sent() {
        let mut t = Tables::adopted(1);
        assert!(t.prepare(2, false));
        assert!(t.prepare(3, true), "sent before the stop is known");
        t.abandon(2);
        assert!(!t.prepare(4, true), "an addition to a whole given up is not sent");
        for g in [2, 3, 4] {
            assert!(t.superseded(g), "generation {g} must not await an upload");
            assert!(t.adopt(g).is_err(), "generation {g}");
        }
        // The next whole description, and what grows it, are adopted.
        assert!(t.prepare(5, false));
        assert!(t.prepare(6, true));
        assert!(!t.superseded(5) && !t.superseded(6));
        assert_eq!(t.adopt(5), Ok(()));
        assert_eq!(t.adopt(6), Ok(()));
    }

    /// A renderer drops what it has for a whole description once a newer
    /// one arrives: neither the older whole nor its growths are adopted
    /// after that, even if they finish first on this side.
    #[test]
    fn a_newer_whole_description_supersedes_the_older_and_its_growths() {
        let mut t = Tables::adopted(1);
        assert!(t.prepare(2, true));
        assert!(t.prepare(3, false));
        assert!(t.adopt(2).is_err(), "a growth of table 1 after whole 3 was sent");
        assert!(t.prepare(4, false));
        assert!(t.adopt(3).is_err(), "whole 3 replaced by whole 4");
        assert!(t.prepare(5, true));
        assert!(t.adopt(5).is_err(), "grows whole 4, not adopted yet");
        assert_eq!(t.adopt(4), Ok(()));
        assert_eq!(t.adopt(5), Ok(()));
        // Growths in order of the adopted whole.
        assert!(t.prepare(6, true));
        assert!(t.prepare(7, true));
        assert!(t.adopt(7).is_err(), "a no-op completion must not skip an earlier growth awaiting upload");
        assert_eq!(t.adopt(6), Ok(()));
        assert_eq!(t.adopt(7), Ok(()));
        assert!(t.adopt(7).is_err(), "adopted once");
    }

    /// The art thread and the tables together, as the publisher drives
    /// them: a whole description for art folders no longer shown is
    /// stopped (the cancelled rebuild); the addition after it builds
    /// nothing and is refused, so the table this side has stays the one
    /// scenes name.
    #[test]
    fn a_cancelled_rebuild_leaves_scenes_on_the_table_they_had() {
        use crate::art::{ArtJob, ArtStop, ArtThread, Built, Work};
        const BASE: &str = "grid = { layout = \"orthogonal\", step = [8, 8] }\n\
            [images.a]\nsource = \"solid:1,2,3,255:8x8\"\n[sheets.a]\nimage = \"a\"\ncell = [8, 8]\ngroup = \"A\"\n\
            [[layers]]\nname = \"l\"\nsets = [\"A/*\", \"B@*\"]\n";
        let job = |work, generation| ArtJob {
            name: "test".into(),
            files: civ3_assets::GameFiles::with_roots(Vec::new()),
            work,
            pixels: false,
            max_page: render_desc::ANY_DEVICE_PAGE,
            generation,
            base_generation: None,
            token: None,
            reason: "test".into(),
            wanted: Instant::now(),
            context: String::new(),
            stop: None,
        };
        let mut tables = Tables::default();
        let mut art = ArtThread::start(None).unwrap();
        tables.prepare(1, false);
        art.send(job(Work::Whole(BASE.into()), 1));
        let changed = Arc::new(std::sync::atomic::AtomicU64::new(1));
        tables.prepare(2, false);
        art.send(ArtJob { stop: Some(ArtStop { started: 0, now: changed.clone() }), ..job(Work::Whole(BASE.into()), 2) });
        tables.prepare(3, true);
        art.send(job(Work::Addition("[images.b]\nsource = \"solid:9,9,9,255:4x4\"\n[sheets.b]\nimage = \"b\"\ncell = [4, 4]\ngroup = \"B@x\"\n".into()), 3));
        let mut adopted = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut done = 0;
        while done < 3 {
            assert!(Instant::now() < deadline);
            let Some(d) = art.try_done() else {
                std::thread::sleep(Duration::from_millis(2));
                continue;
            };
            done += 1;
            match d.built {
                Ok(Built::Whole(_)) | Ok(Built::Overlay(_)) | Ok(Built::Growth(_)) => {
                    if tables.adopt(d.generation).is_ok() {
                        adopted.push(d.generation);
                    }
                }
                Err(e) => {
                    assert!(e.contains(crate::assets::STOPPED), "{e}");
                    tables.abandon(d.generation);
                }
            }
        }
        // Whole 1 finished first, while whole 2 was already sent: the
        // renderer replaced 1 by 2, which this side then gave up.
        assert!(adopted.is_empty(), "{adopted:?}");
        assert!(!tables.prepare(4, true), "nothing more grows the table given up");
    }

    #[test]
    fn failed_whole_rollback_and_failed_growth_keep_tables_and_preload_pipeline_unblocked() {
        let mut t = Tables::adopted(1);
        assert_eq!(t.latest(), 1);
        // Replacement whole (2) fails with a non-STOPPED error: rollback restores table 1.
        assert!(t.prepare(2, false));
        assert_eq!(t.latest(), 2);
        assert!(t.rollback_whole(2));
        assert_eq!(t.latest(), 1);
        assert!(t.prepare(3, true), "additions after rollback still target table 1");
        assert_eq!(t.adopt(3), Ok(()));

        // A single failed growth (4) is dropped without blocking later growth (5).
        assert!(t.prepare(4, true));
        assert!(t.prepare(5, true));
        t.drop_growth(4);
        assert_eq!(t.adopt(5), Ok(()));

        // Abandoning or recovering resets `announced` so `preload_pipeline_ready` never stalls.
        let (driver, _display) = scene::connect();
        let mut presenter = super::Presenter {
            sink: super::Sink::InProcess { assets: tile_viewer::Assets::pending(), driver },
            sent: scene::Scene::default(),
            generation: 1,
            prepared: 1,
            announced: 1,
            tables: Tables::adopted(1),
            sent_patches: Default::default(),
            reserve: 0,
            stats: super::PublishStats::default(),
        };
        presenter.tables.prepare(2, false);
        presenter.announced = 2;
        assert!(presenter.recover_failed_whole(2));
        assert_eq!(presenter.announced, 1);
        presenter.tables.prepare(3, false);
        presenter.announced = 3;
        presenter.abandon_assets(3);
        assert_eq!(presenter.announced, 1);
    }

    #[test]
    fn reserve_index_pages_uses_actual_page_size_and_caps_ahead() {
        let page_2048 = 2048u64 * 2048;
        let page_3328 = 3328u64 * 3328;
        // Massive preload budget must never reserve 775 MB up front; capped at used_pages + 8.
        assert_eq!(super::reserve_index_pages(0, 512 << 20, 1536 << 20, page_2048), 8);
        assert_eq!(super::reserve_index_pages(4 * page_2048, 512 << 20, 1536 << 20, page_2048), 12);
        // Smaller ahead request stays below the cap.
        assert_eq!(super::reserve_index_pages(0, 8 << 20, 1536 << 20, page_2048), 3);
        // Larger actual page_size produces proportionally fewer pages for the same byte room.
        assert!(super::reserve_index_pages(0, 20 << 20, 1536 << 20, page_3328) < super::reserve_index_pages(0, 20 << 20, 1536 << 20, page_2048));
    }

    #[test]
    fn intercept_immediate_input_filters_camera_receipts_and_preserves_other_events() {
        let input = vec![
            scene::Input::Quit,
            scene::Input::CameraArrived { serial: 42 },
            scene::Input::CameraUnavailable { serial: 43 },
            scene::Input::DismissPopup,
        ];
        let remaining = super::intercept_immediate_input(input);
        assert_eq!(remaining.len(), 2);
        assert!(matches!(remaining[0], scene::Input::Quit));
        assert!(matches!(remaining[1], scene::Input::DismissPopup));
    }

    #[test]
    fn publish_incremental_matches_full_publish_across_dirty_updates() {
        let (driver, mut display) = scene::connect();
        let mut presenter = super::Presenter {
            sink: super::Sink::InProcess { assets: tile_viewer::Assets::pending(), driver },
            sent: scene::Scene::default(),
            generation: 1,
            prepared: 1,
            announced: 1,
            tables: Tables::adopted(1),
            sent_patches: Default::default(),
            reserve: 0,
            stats: super::PublishStats::default(),
        };
        let shape = scene::WorldShape { cols: 4, rows: 4, wrap_x: false, wrap_y: false };
        let mut s = scene::Scene::empty_with(shape, [(true, true), (false, false)]);
        s.set(0, 1, 2, 10);
        s.set_phase(0, 1, 2, 5);
        s.set_offset(0, 1, 2, (-3, 7));
        s.set(1, 3, 1, 22);

        // Initial publish with None sends full world.
        assert!(presenter.publish_incremental(&mut s, None));
        assert!(display.receive(std::time::Duration::ZERO));
        assert_eq!(display.scene().layers, s.layers);

        // Incremental publish updates only dirty cells (1, 2) and (0, 0).
        s.set(0, 1, 2, 0);
        s.set_phase(0, 1, 2, 0);
        s.set_offset(0, 1, 2, (0, 0));
        s.set(0, 0, 0, 99);
        assert!(presenter.publish_incremental(&mut s, Some(&[(0, 0), (1, 2)])));
        assert!(display.receive(std::time::Duration::ZERO));
        assert_eq!(display.scene().layers, s.layers);
        assert_eq!(presenter.sent.layers, s.layers);
    }

    #[test]
    fn native_transfer_failure_reports_scene_transfer_and_throttles_warnings() {
        let throttle = super::WarnThrottle::new();
        assert_eq!(throttle.check(60_000), Some(0));
        assert_eq!(throttle.check(60_000), None);
        assert_eq!(throttle.check(0), Some(1));

        let ctx = "publishing updates to the native viewer (test)";
        let key = render_errors::key_hash(render_errors::Kind::SceneTransfer, ctx);
        let before = render_errors::ERRORS.count_of(key);
        let t2 = super::WarnThrottle::new();
        super::report_native_transfer_failure(
            &t2,
            "publish",
            ctx,
            wine_unixlib::STATUS_INVALID_PARAMETER,
            128,
        );
        super::report_native_transfer_failure(
            &t2,
            "publish",
            ctx,
            wine_unixlib::STATUS_INVALID_PARAMETER,
            128,
        );
        assert_eq!(render_errors::ERRORS.count_of(key), before + 2);
    }
}
