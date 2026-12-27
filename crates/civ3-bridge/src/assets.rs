//! Where the game's art comes from, and compiling the render description
//! against it.

use std::path::{Path, PathBuf};

use civ3_assets::GameFiles;
use civ3_assets::loader::Civ3Loader;
use render_desc::{Compiled, DescError, Description};

const ATLAS_CACHE_MAX_FILES: usize = 8;
const GROWTH_CACHE_MAX_FILES: usize = 64;

/// The render description built into the bridge.
pub const BUILTIN_DESC: &str = include_str!("../../../assets/civ3/civ3.toml");

/// The art search roots of `install` ("Civilization III Complete") while
/// a scenario or C3X mod subfolder is loaded: the scenario's art folder
/// and search folders (relative to `Conquests` or `Conquests/Conquests`,
/// with backslashes) first, then C3X's `Conquests/<mod_dir>` (if set and
/// not `.`), then Conquests, Play the World and the base game.
pub fn game_files(install: &Path, scenario_folder: Option<&str>, search_roots: &[String]) -> GameFiles {
    game_files_with_mod(install, scenario_folder, search_roots, None)
}

/// [`game_files`], also including C3X's `mod_dir` (`Conquests/<mod_dir>`)
/// between scenario folders and base `Conquests`.
pub fn game_files_with_mod(install: &Path, scenario_folder: Option<&str>, search_roots: &[String], mod_dir: Option<&str>) -> GameFiles {
    let mut files = GameFiles::complete(install);
    let base = GameFiles::with_roots(vec![install.to_path_buf()]);
    let mod_root = mod_dir
        .map(|d| d.replace('\\', "/"))
        .map(|d| d.trim().trim_matches('/').to_owned())
        .filter(|d| !d.is_empty() && d != ".")
        .and_then(|rel| ["Conquests", ""].iter().find_map(|b| base.resolve(&format!("{b}/{rel}")).ok()));
    let scenario: Vec<PathBuf> = scenario_folder
        .into_iter()
        .chain(search_roots.iter().map(String::as_str))
        .filter_map(|folder| {
            let rel = folder.replace('\\', "/");
            let rel = rel.trim_matches('/');
            ["Conquests/Conquests", "Conquests", ""].iter().find_map(|b| base.resolve(&format!("{b}/{rel}")).ok())
        })
        .collect();
    if let Some(dir) = mod_root {
        files.push_front(dir);
    }
    for dir in scenario.into_iter().rev() {
        files.push_front(dir);
    }
    files
}

/// Compiles a description (TOML text) against the game's art, for any
/// device (pages of `render_desc::page_size`, at most
/// `render_desc::ANY_DEVICE_PAGE`).
pub fn compile(text: &str, files: GameFiles) -> Result<Compiled, DescError> {
    compile_as(text, files, Pixels::Made(None), render_desc::ANY_DEVICE_PAGE)
}

/// What a compile makes of the art (see [`compile_as`]).
pub enum Pixels<'a> {
    /// The atlas, reusing the sheets of the cache's last compile, if any
    /// (`render_desc::SheetCache`).
    Made(Option<&'a mut render_desc::SheetCache>),
    /// Only the tables (sprite names, sizes, sets, layers:
    /// `Compiled::without_pixels`), from the art files' headers: what a
    /// driver needs whose renderer makes its own atlas.
    TablesOnly,
}

/// [`compile`], with or without the pixels, for a renderer whose atlas
/// pages may be at most `max_page` wide and high (its device's limit): the
/// pages are as large as the largest sprite needs, else 2048² (small enough
/// for 32-bit processes and software renderers; see
/// `render_desc::page_size`). A renderer making its own atlas from the same
/// text must use the same limit.
pub fn compile_as(text: &str, files: GameFiles, pixels: Pixels, max_page: u32) -> Result<Compiled, DescError> {
    let desc = Description::parse(text)?;
    let loader = Civ3Loader::new(files);
    match pixels {
        Pixels::Made(Some(cache)) => desc.compile_cached(&loader, max_page, cache),
        Pixels::Made(None) => desc.compile_parallel(&loader, max_page),
        Pixels::TablesOnly => desc.compile_layout(&loader, max_page),
    }
}

/// [`compile_as`], to be grown (`render_desc::Growing`): with the pixels
/// (`pixels`), else the tables only; given up (an error, [`STOPPED`]) as
/// soon as `stop` says so (e.g. the art of a scenario no longer shown).
pub fn compile_growing(text: &str, files: GameFiles, pixels: bool, max_page: u32, stop: &(dyn Fn() -> bool + Sync)) -> Result<(Compiled, render_desc::Growing), DescError> {
    Description::parse(text)?.compile_growing_parallel(&render_desc::StopWhen::new(Civ3Loader::new(files), stop), max_page, pixels)
}

/// [`compile_growing`] backed by the shared binary compiled atlas cache
/// (`render_desc::cache`). When `pixels` is `false`, a cache hit restores the
/// tables-only metadata via [`render_desc::cache::read_cache_metadata`] without
/// loading any atlas pages. When `pixels` is `true`, a cache miss compiles in
/// parallel and atomically persists the result for subsequent runs.
pub fn compile_growing_cached(
    text: &str,
    files: GameFiles,
    pixels: bool,
    max_page: u32,
    stop: &(dyn Fn() -> bool + Sync),
) -> Result<(Compiled, render_desc::Growing), DescError> {
    compile_growing_with_cache(text, files, pixels, max_page, civ3_ui::viewer::atlas_cache_dir(), stop)
        .map(|(compiled, growing, _)| (compiled, growing))
}

/// Deferred `.rdcache` disk write payload returned by
/// [`compile_growing_with_loader_async`] so the caller can hand `Arc<Compiled>`
/// to the viewer first and offload stamping, compression, and disk I/O to
/// `civ3r-cache-writer`.
pub struct PendingWholeCache {
    pub dir: PathBuf,
    pub path: PathBuf,
    pub key_u64: u64,
    pub paths: Vec<PathBuf>,
    pub max_files: usize,
}

/// Deferred `.rdgrow` disk write payload returned by
/// [`grow_cached_with_loader_async`].
pub struct PendingGrowthCache {
    pub dir: PathBuf,
    pub path: PathBuf,
    pub key_u64: u64,
    pub paths: Vec<PathBuf>,
    pub delta: render_desc::cache::GrowingDelta,
    pub max_files: usize,
}

/// [`compile_growing_with_cache`] using a caller-owned persistent [`Civ3Loader`]
/// and returning any deferred `.rdcache` write payload instead of blocking on
/// disk I/O before the caller delivers `Compiled` to the viewer.
pub fn compile_growing_with_loader_async(
    text: &str,
    loader: &Civ3Loader,
    pixels: bool,
    max_page: u32,
    cache_dir: Option<PathBuf>,
    stop: &(dyn Fn() -> bool + Sync),
) -> Result<(Compiled, render_desc::Growing, bool, Option<PendingWholeCache>), DescError> {
    let stop_loader = render_desc::StopWhen::new(loader.clone(), stop);
    let cache_target = cache_dir.map(|dir| {
        let key_hex = civ3_ui::viewer::atlas_base_cache_key(text, loader.files.roots(), max_page);
        let key_u64 = civ3_ui::viewer::atlas_cache_u64(&key_hex);
        let path = dir.join(format!("{key_hex}.rdcache"));
        (dir, path, key_u64)
    });

    if let Some((_, ref cache_path, key_u64)) = cache_target {
        let hit = if pixels {
            render_desc::cache::read_cache_stamped(
                cache_path,
                key_u64,
                &stop_loader,
                civ3_ui::viewer::validate_file_stamps,
            )
        } else {
            // Single-threaded guest metadata fallback avoids spawning 16 worker
            // threads that contend on 32-bit Wine's `PrivateHeap` spinlock.
            render_desc::cache::read_cache_metadata_stamped_with_threads(
                cache_path,
                key_u64,
                &stop_loader,
                1,
                civ3_ui::viewer::validate_file_stamps,
            )
        };
        if let Some((compiled, growing)) = hit {
            if stop() {
                return Err(DescError::Image { name: String::new(), message: STOPPED.to_owned() });
            }
            return Ok((compiled, growing, true, None));
        }
    }

    let desc = Description::parse(text)?;
    let (compiled, growing) = if pixels {
        desc.compile_growing_parallel(&stop_loader, max_page, true)?
    } else {
        desc.compile_growing_with_threads(&stop_loader, max_page, false, 1)?
    };
    let pending = if pixels && !stop() {
        cache_target.and_then(|(dir, path, key_u64)| {
            civ3_assets::loader::collect_description_files(&desc, &loader.files).map(|paths| {
                PendingWholeCache { dir, path, key_u64, paths, max_files: ATLAS_CACHE_MAX_FILES }
            })
        })
    } else {
        None
    };
    Ok((compiled, growing, false, pending))
}

/// [`compile_growing_cached`] with an explicit cache directory, also reporting
/// whether the result came from cache. Checks embedded file stamps inside
/// `.rdcache` before parsing TOML or resolving files so warm startup hits
/// avoid description parsing completely.
pub fn compile_growing_with_cache(
    text: &str,
    files: GameFiles,
    pixels: bool,
    max_page: u32,
    cache_dir: Option<PathBuf>,
    stop: &(dyn Fn() -> bool + Sync),
) -> Result<(Compiled, render_desc::Growing, bool), DescError> {
    let loader = Civ3Loader::new(files);
    let (compiled, growing, hit, pending) =
        compile_growing_with_loader_async(text, &loader, pixels, max_page, cache_dir, stop)?;
    if let Some(pending) = pending {
        let stamps = civ3_ui::viewer::collect_file_stamps(&pending.paths);
        if let Err(e) = render_desc::cache::write_cache_stamped_with_threads(
            &pending.path,
            pending.key_u64,
            &stamps,
            &compiled,
            &growing,
            civ3_ui::cache_writer::CACHE_WRITER_THREADS,
        ) {
            log::warn!("writing atlas cache {}: {e}", pending.path.display());
        } else {
            civ3_ui::viewer::prune_atlas_cache(&pending.dir, pending.max_files);
        }
    }
    Ok((compiled, growing, hit))
}

/// What a compile given up says (see [`compile_growing`]).
pub const STOPPED: &str = render_desc::CANCELLED;

/// The growth of `compiled` (grown by `growing`) by `addition`.
pub fn grow(growing: &mut render_desc::Growing, compiled: &Compiled, addition: &str, files: GameFiles) -> Result<render_desc::Growth, DescError> {
    growing.grow_parallel(compiled, addition, &Civ3Loader::new(files))
}

/// [`grow`] backed by the shared binary incremental growth cache (`RDGROW01`).
pub fn grow_cached(
    growing: &mut render_desc::Growing,
    compiled: &Compiled,
    addition: &str,
    files: GameFiles,
    max_page: u32,
    stop: &(dyn Fn() -> bool + Sync),
) -> Result<render_desc::Growth, DescError> {
    grow_cached_with_dir(
        growing,
        compiled,
        addition,
        files,
        max_page,
        civ3_ui::viewer::atlas_cache_dir(),
        stop,
    )
    .map(|(g, _)| g)
}

/// [`grow_cached_with_dir`] using a caller-owned persistent [`Civ3Loader`] and
/// returning any deferred `.rdgrow` write payload instead of blocking on disk
/// I/O before handing `Growth` to the viewer.
pub fn grow_cached_with_loader_async(
    growing: &mut render_desc::Growing,
    compiled: &Compiled,
    addition: &str,
    loader: &Civ3Loader,
    max_page: u32,
    cache_dir: Option<PathBuf>,
    stop: &(dyn Fn() -> bool + Sync),
) -> Result<(render_desc::Growth, bool, Option<PendingGrowthCache>), DescError> {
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
        let hit = if growing.pixels() {
            render_desc::cache::read_growth_cache(
                cache_path,
                key_u64,
                &stop_loader,
                civ3_ui::viewer::validate_file_stamps,
            )
        } else {
            render_desc::cache::read_growth_cache_metadata_with_threads(
                cache_path,
                key_u64,
                &stop_loader,
                1,
                civ3_ui::viewer::validate_file_stamps,
            )
        };
        if let Some((growth, delta)) = hit {
            if stop() {
                return Err(DescError::Image { name: String::new(), message: STOPPED.to_owned() });
            }
            growing.apply_cached_delta(delta);
            return Ok((growth, true, None));
        }
    }

    let parsed = render_desc::Addition::parse(addition)?;
    if growing.pixels() {
        if let Some((dir, path, key_u64)) = cache_target {
            if let Some(paths) = civ3_assets::loader::collect_addition_files(&parsed, &loader.files) {
                let (growth, delta) = growing.grow_addition_with_delta_parallel(compiled, parsed, &stop_loader)?;
                let pending = (!stop()).then_some(PendingGrowthCache {
                    dir,
                    path,
                    key_u64,
                    paths,
                    delta,
                    max_files: GROWTH_CACHE_MAX_FILES,
                });
                return Ok((growth, false, pending));
            }
        }
        let growth = growing.grow_addition_parallel(compiled, parsed, &stop_loader)?;
        return Ok((growth, false, None));
    }
    let growth = growing.grow_addition_with_threads(compiled, parsed, &stop_loader, 1)?;
    Ok((growth, false, None))
}

/// [`grow_cached`] with an explicit cache directory, also reporting whether
/// the growth came from disk cache.
pub fn grow_cached_with_dir(
    growing: &mut render_desc::Growing,
    compiled: &Compiled,
    addition: &str,
    files: GameFiles,
    max_page: u32,
    cache_dir: Option<PathBuf>,
    stop: &(dyn Fn() -> bool + Sync),
) -> Result<(render_desc::Growth, bool), DescError> {
    let loader = Civ3Loader::new(files);
    let (growth, hit, pending) = grow_cached_with_loader_async(
        growing,
        compiled,
        addition,
        &loader,
        max_page,
        cache_dir,
        stop,
    )?;
    if let Some(pending) = pending {
        let stamps = civ3_ui::viewer::collect_file_stamps(&pending.paths);
        if let Err(e) = render_desc::cache::write_growth_cache_with_threads(
            &pending.path,
            pending.key_u64,
            &stamps,
            &growth,
            &pending.delta,
            civ3_ui::cache_writer::CACHE_WRITER_THREADS,
        ) {
            log::warn!("writing growth cache {}: {e}", pending.path.display());
        } else {
            civ3_ui::viewer::prune_growth_cache(&pending.dir, pending.max_files);
        }
    }
    Ok((growth, hit))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The built-in description compiled against the game's art
    /// (`CIV3_INSTALL`; skipped without an installation) and drawn by a view
    /// showing the world at half size (the zoomed-out view): terrain sprites
    /// are cropped to the box of their non-255 pixels (columns 1..126 of the
    /// cell), and sampled from there (§3.1).
    #[test]
    fn zoomed_out_terrain_is_sampled_from_its_box() {
        let install = std::env::var("CIV3_INSTALL").unwrap_or_default();
        if !Path::new(&install).is_dir() {
            return eprintln!("no Civ III install, skipped");
        }
        // (With the loading cursor, as the bridge compiles it, `live`.)
        let desc = format!("{BUILTIN_DESC}{}", crate::loading_cursor::description());
        let compiled = compile(&desc, GameFiles::complete(&install)).unwrap();
        let name = "Std_Terrain_Images/0";
        let s = compiled.atlas.sprites[compiled.sprite_names.iter().position(|n| n == name).unwrap()];
        // One copy of the art: full size, with the box to sample.
        assert_eq!((s.width, s.height), (128, 64));
        assert_eq!((s.box_x, s.box_y, s.box_w, s.box_h), (1, 0, 126, 64));
        // The tables alone agree with the full compile.
        let layout = compile_as(&desc, GameFiles::complete(&install), Pixels::TablesOnly, render_desc::ANY_DEVICE_PAGE).unwrap();
        assert_eq!(layout.sprite_names, compiled.sprite_names);
        let sizes = |c: &Compiled| c.atlas.sprites.iter().map(|s| (s.width, s.height, s.anchor_x, s.anchor_y, s.downscaled)).collect::<Vec<_>>();
        assert_eq!(sizes(&layout), sizes(&compiled));
        // The sprite drawn at half size into a picture of half the cell.
        let mut world = compiled.world(1, 1, false, false);
        // (Composed as it is, so that clear stays clear.)
        world.color = tile_render::ColorModel::Direct;
        // (At the world position that puts its corner, its anchor halved, at 0.)
        let p = tile_render::placed(&s, 2);
        world.free.push(tile_render::PlacedSprite::new(compiled.set(name).unwrap().0, -2 * p.corner_x, -2 * p.corner_y));
        let camera = tile_render::Camera { downscale: 2, ..tile_render::Camera::new((64, 32)) };
        let small = tile_render::reference::render(&world, &compiled.atlas, &camera, 0, [0; 4]);
        // Cell column 1 (the left tip of the diamond) is sample 0; the 126
        // columns of the box make 63 samples, so the last column stays clear
        // (taking every second pixel from the cell's corner it would not).
        assert_eq!(small.get(0, 16)[3], 255);
        assert_eq!(small.get(63, 16)[3], 0);
        // The top row has two opaque pixels, cell columns 63 and 64: the odd
        // one is sampled (sample 31), the even one is not (sample 32).
        assert_eq!(small.get(31, 0)[3], 255);
        assert_eq!(small.get(32, 0)[3], 0);
        // (The terrain is indexed art: a palette index a texel, through its row.)
        assert_ne!(s.palette, 0);
        let index = compiled.atlas.index_pages[s.page as usize].get(s.atlas_x + 63, s.atlas_y) as u32;
        let color = compiled.atlas.palettes[(s.palette * tile_render::PALETTE_SIZE + index) as usize].to_le_bytes();
        assert_eq!(small.get(31, 0), color);
        // The mouse cursors (§16.11), their hot spots from the marks beside
        // their cells (the tables alone have them too, see above).
        let anchor = |name: &str| {
            let s = compiled.atlas.sprites[compiled.sets.frame(compiled.set(name).unwrap().0, 0).unwrap().0 as usize];
            (s.width, s.height, s.anchor_x, s.anchor_y)
        };
        assert_eq!(anchor("Viewer@cursors/0"), (32, 32, -1, -1));
        assert_eq!(anchor("Viewer@cursors/9"), (32, 32, -16, -16));
        assert_eq!(anchor("Viewer@cursors/14"), (32, 32, -15, -16));
        // The Civilopedia book (`crate::cursor::CIVILOPEDIA`): the arrow's tip.
        assert_eq!(anchor(&crate::cursor::set_name(crate::cursor::CIVILOPEDIA)), (32, 32, -1, -1));
        assert_eq!(compiled.sets_with_prefix("Viewer@capture/").map(|(n, _)| n).collect::<Vec<_>>(), ["Viewer@capture/9"]);
        // The busy indicator's art (tile-viewer `host_status`): the wait
        // cursor's turning hourglass centred on its anchor, the parchment
        // from its corner.
        use tile_viewer::host_status as hs;
        assert_eq!(hs::ICON_SPRITE, scene::loading_cursor::SET);
        assert_eq!(anchor(hs::ICON_SPRITE), (46, 46, -23, -23));
        assert_eq!(anchor(hs::PANEL_SPRITE), (320, 36, 0, 0));
        // Drawn: framed parchment, the accent line in the text's colour, at
        // the anchor's scale.
        let mut previous_height = 0;
        for (n, state, accent) in [(1, hs::Responsiveness::Busy, hs::BUSY_COLOR), (2, hs::Responsiveness::Stuck, hs::STUCK_COLOR)] {
            let (window, at) = ((800, 600), [0, 0, 149 * n, 54 * n]);
            let a = hs::Anchor::Beside(at, (n as u32, 1));
            let (camera, sprites) = hs::compose(&compiled, state, a, window, 0.0, 0).unwrap();
            let mut world = compiled.world(1, 1, false, false);
            world.color = tile_render::ColorModel::Direct;
            world.free = sprites;
            let picture = tile_render::reference::render_views(&world, &compiled.atlas, &[camera], window, 0, [0; 4]);
            // Camera origin is not the panel's origin: the overlay may
            // use a window camera and absolute screen commands. Check the
            // rendered geometry, including any optional cursor ornament.
            let mut bounds = (window.0, window.1, 0, 0);
            for y in 0..window.1 {
                for x in 0..window.0 {
                    if picture.get(x, y)[3] != 0 {
                        bounds = (bounds.0.min(x), bounds.1.min(y), bounds.2.max(x + 1), bounds.3.max(y + 1));
                    }
                }
            }
            let (x, y, right, bottom) = bounds;
            assert!(right > x && bottom > y, "the warning is visible");
            assert_eq!(x, (at[0] + at[2] + hs::GAP * n) as u32, "right of the actual controls at their UI scale");
            assert!(y < (at[1] + at[3]) as u32 && bottom > at[1] as u32, "beside the controls when space allows");
            assert!(right <= window.0 && bottom <= window.1, "kept in the window");
            assert!((0..at[3] as u32).all(|cy| (0..at[2] as u32).all(|cx| picture.get(cx, cy)[3] == 0)), "the controls remain unobscured");
            assert_eq!(picture.get(x, y + 5), [72, 52, 24, 255], "the frame");
            assert_eq!(picture.get(x + 2, bottom - 3)[..3], accent, "the accent along the bottom");
            let inside = picture.get(x + 2, y + 2);
            assert!(inside[3] == 255 && inside[0] > 180 && inside[1] > 170, "parchment: {inside:?}");
            assert_eq!(picture.get(x - 1, y + 5)[3], 0, "nothing left of it");
            assert!(bottom - y > previous_height, "the larger UI scale makes a taller warning");
            previous_height = bottom - y;
            let mut without_text = world.clone();
            without_text.free.retain(|s| s.text.is_none());
            let background = tile_render::reference::render_views(&without_text, &compiled.atlas, &[camera], window, 0, [0; 4]);
            let text_pixels = picture.pixels.iter().zip(&background.pixels).filter(|(a, b)| a != b).count();
            assert!(text_pixels > 20 * n as usize, "the warning has readable text, not just a frame and cursor");
        }
    }

    /// A compile no longer wanted ends at the next sheet it loads.
    #[test]
    fn a_compile_no_longer_wanted_stops() {
        let install = std::env::var("CIV3_INSTALL").unwrap_or_default();
        if !Path::new(&install).is_dir() {
            return eprintln!("no Civ III install, skipped");
        }
        let loads = std::sync::atomic::AtomicUsize::new(0);
        let stop = || loads.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1 > 3;
        let started = std::time::Instant::now();
        let Err(e) = compile_growing(BUILTIN_DESC, GameFiles::complete(&install), true, render_desc::ANY_DEVICE_PAGE, &stop) else { panic!("not stopped") };
        assert!(e.to_string().contains(STOPPED), "{e}");
        assert!(loads.load(std::sync::atomic::Ordering::Relaxed) >= 4);
        // (A whole compile takes far longer.)
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }

    /// The colours a sprite of `c` is drawn in, texel by texel.
    fn drawn(c: &Compiled, name: &str) -> Option<Vec<[u8; 4]>> {
        let s = c.atlas.sprites[c.sprite(name)?.0 as usize];
        let mut out = Vec::new();
        for y in s.atlas_y..s.atlas_y + s.height {
            for x in s.atlas_x..s.atlas_x + s.width {
                out.push(if s.palette == 0 {
                    c.atlas.pages[s.page as usize].get(x, y)
                } else {
                    let i = c.atlas.index_pages[s.page as usize].get(x, y) as u32;
                    c.atlas.palettes[(s.palette * tile_render::PALETTE_SIZE + i) as usize].to_le_bytes()
                });
            }
        }
        Some(out)
    }

    /// A compile that reuses the sheets of the last one draws what a fresh
    /// one does when the art folders changed in between (a scenario's own
    /// The map grid's layer draws the generated grid art (`crate::targeting`,
    /// appended to the description as the renderer's start does), one value
    /// for each of its four sprites, in a pass of its own before the fog's.
    #[test]
    fn the_grid_layer_resolves_its_generated_sprites() {
        let install = std::env::var("CIV3_INSTALL").unwrap_or_default();
        if !Path::new(&install).is_dir() {
            return eprintln!("no Civ III install, skipped");
        }
        let text = format!("{BUILTIN_DESC}{}", crate::targeting::description());
        let (compiled, _) = compile_growing(&text, GameFiles::complete(&install), false, render_desc::ANY_DEVICE_PAGE, &|| false).unwrap();
        let values: Vec<Option<u32>> = ["GridUpper@1/0", "GridTile@1/0", "GridUpper@2/0", "GridTile@2/0"].iter().map(|s| compiled.value("grid", s)).collect();
        assert!(values.iter().all(|v| v.is_some_and(|v| v != 0)), "{values:?}");
        let pass = |name: &str| compiled.layers.iter().find(|l| l.name == name).map(|l| l.pass);
        assert!(pass("grid") < pass("fog") && pass("grid") > pass("rivers_over"), "grid {:?}, fog {:?}", pass("grid"), pass("fog"));
        assert_eq!(compiled.layers.iter().filter(|l| Some(l.pass) == pass("grid")).count(), 1, "alone in its pass");
    }

    /// city art in place of the game's: same file names, other files).
    #[test]
    fn cached_compiles_follow_the_art_folders() {
        let install = std::env::var("CIV3_INSTALL").unwrap_or_default();
        let install = Path::new(&install);
        if !install.join("Conquests/Conquests/WWII in the Pacific").is_dir() {
            return eprintln!("no Civ III install with the WWII scenario, skipped");
        }
        let desc = Description::parse(BUILTIN_DESC).unwrap();
        let scenario = || game_files(install, Some("Conquests\\9 WWII in the Pacific\\"), &["WWII in the Pacific".to_owned()]);
        let mut cache = render_desc::SheetCache::new();
        desc.compile_cached(&Civ3Loader::new(game_files(install, None, &[])), 2048, &mut cache).unwrap();
        let cached = desc.compile_cached(&Civ3Loader::new(scenario()), 2048, &mut cache).unwrap();
        let fresh = desc.compile(&Civ3Loader::new(scenario()), 2048).unwrap();
        let stale: Vec<&String> = fresh.sprite_names.iter().filter(|n| drawn(&cached, n) != drawn(&fresh, n)).collect();
        assert!(stale.is_empty(), "{} sprites kept the art of the folders before: {:?}", stale.len(), &stale[..stale.len().min(10)]);
        // (The scenario has city art of its own.)
        let default = desc.compile(&Civ3Loader::new(game_files(install, None, &[])), 2048).unwrap();
        assert_ne!(drawn(&default, "City_Images/15"), drawn(&fresh, "City_Images/15"));
    }

    #[test]
    fn c3x_mod_dir_resolves_after_scenario_and_before_conquests() {
        let dir = std::env::temp_dir().join(format!("civ3r-c3x-mod-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Conquests/Art")).unwrap();
        std::fs::create_dir_all(dir.join("Conquests/C3X_R28/Art/Districts/Summer/1200")).unwrap();
        std::fs::create_dir_all(dir.join("Conquests/Conquests/MyScen/Art/Districts/Summer/1200")).unwrap();
        std::fs::write(dir.join("Conquests/Art/base.pcx"), b"base").unwrap();
        std::fs::write(dir.join("Conquests/C3X_R28/Art/base.pcx"), b"c3x").unwrap();
        std::fs::write(dir.join("Conquests/C3X_R28/Art/Districts/Summer/1200/Campus.pcx"), b"c3x-campus").unwrap();
        std::fs::write(dir.join("Conquests/Conquests/MyScen/Art/Districts/Summer/1200/Campus.pcx"), b"scen-campus").unwrap();

        let with_mod = game_files_with_mod(&dir, None, &[], Some("C3X_R28"));
        assert_eq!(with_mod.read("Art/Districts/Summer/1200/Campus.pcx").unwrap(), b"c3x-campus");
        assert_eq!(with_mod.read("Art/base.pcx").unwrap(), b"c3x");

        // Scenario overrides C3X mod subfolder; dot mod_dir adds no duplicate root.
        let with_scen = game_files_with_mod(&dir, Some("Conquests\\MyScen\\"), &[], Some("C3X_R28\\"));
        assert_eq!(with_scen.read("Art/Districts/Summer/1200/Campus.pcx").unwrap(), b"scen-campus");
        assert_eq!(with_scen.read("Art/base.pcx").unwrap(), b"c3x");

        let dot = game_files_with_mod(&dir, None, &[], Some("."));
        assert_eq!(dot.roots(), game_files(&dir, None, &[]).roots());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn binary_atlas_cache_roundtrips_full_and_metadata_only_and_invalidates() {
        let dir = std::env::temp_dir().join(format!("civ3r-bridge-atlas-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cache = dir.join("cache");
        let art = dir.join("art");
        std::fs::create_dir_all(&art).unwrap();
        let pcx_path = art.join("tile.pcx");
        let mut pal = civ3_assets::Palette::default();
        pal.0[1] = civ3_assets::Rgb(10, 20, 30);
        let bytes = civ3_assets::pcx::encode(&civ3_assets::pcx::Indexed { width: 4, height: 4, pixels: vec![1u8; 16], palette: pal.clone() });
        std::fs::write(&pcx_path, &bytes).unwrap();

        let desc = "[grid]\nlayout = \"orthogonal\"\nstep = [4, 4]\n[images.tile]\nsource = \"tile.pcx\"\n[sheets.tile]\nimage = \"tile\"\ncell = [4, 4]\n";
        let files = GameFiles::with_roots(vec![art.clone()]);
        let (full1, _, hit1) = compile_growing_with_cache(desc, files.clone(), true, 256, Some(cache.clone()), &|| false).unwrap();
        assert!(!hit1);
        let (full2, _, hit2) = compile_growing_with_cache(desc, files.clone(), true, 256, Some(cache.clone()), &|| false).unwrap();
        assert!(hit2);
        assert_eq!(full1.sprite_names, full2.sprite_names);
        assert_eq!(full1.atlas.sprites, full2.atlas.sprites);
        assert_eq!(full1.atlas.index_pages, full2.atlas.index_pages);

        // Bridge `pixels = false` restores tables via read_cache_metadata without reading pixels.
        let (meta, g_meta, hit_meta) = compile_growing_with_cache(desc, files.clone(), false, 256, Some(cache.clone()), &|| false).unwrap();
        assert!(hit_meta);
        assert!(!g_meta.pixels());
        assert!(meta.atlas.pages.is_empty() && meta.atlas.index_pages.is_empty());
        assert_eq!(full1.sprite_names, meta.sprite_names);
        assert_eq!(full1.atlas.sprites, meta.atlas.sprites);

        // Changing the referenced PCX invalidates the cache key cleanly.
        pal.0[1] = civ3_assets::Rgb(90, 80, 70);
        let mut bytes2 = civ3_assets::pcx::encode(&civ3_assets::pcx::Indexed { width: 4, height: 4, pixels: vec![1u8; 16], palette: pal });
        bytes2.push(0); // Change file length too so even coarse mtime filesystems invalidate.
        std::fs::write(&pcx_path, &bytes2).unwrap();
        let (_, _, hit_after) = compile_growing_with_cache(desc, GameFiles::with_roots(vec![art]), true, 256, Some(cache), &|| false).unwrap();
        assert!(!hit_after);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
