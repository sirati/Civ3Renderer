//! The game's text glyphs: Lucida Sans as Windows' GDI draws it for the
//! game's `jgl.dll` (ClearType: each colour channel with its own coverage),
//! measured per channel (`gdi_text::Glyph`).
//!
//! In a Windows process (including `WineWoW64onWindows` when no explicit
//! `$CIV3R_FONT_CACHE` is set) the glyphs are measured on the spot with
//! `gdi-text`. Elsewhere, and wherever `$CIV3R_FONT_CACHE` is set (Linux/macOS
//! Wine, whose GDI draws text its own way), they come from sheets `font-sheet`
//! made on Windows beforehand (`tools/gen-civ3-fonts`), in
//! `$CIV3R_FONT_CACHE` (default `~/.cache/civ3r/fonts`).

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, RwLock};

use tile_render::RgbaImage;

use crate::GameFiles;

/// One glyph: per pixel its opacity in each colour channel (red, green,
/// blue; alpha: their maximum) for the colour it was loaded for, drawn with
/// that colour per channel (`tile_render::Blend::Subpixel`); where it
/// starts relative to the pen, and the pen advance. `extent` is the width the
/// game's text measure gives the character (`gdi_text::Glyph::extent`).
#[derive(Clone, Debug)]
pub struct Glyph {
    pub left: i32,
    pub advance: i32,
    pub extent: i32,
    pub image: RgbaImage,
}

/// A font at one size: glyphs by character, positioned on the baseline.
#[derive(Clone, Debug)]
pub struct GlyphFont {
    /// Cell top to baseline.
    pub ascent: i32,
    /// Underline: top row below the baseline, thickness.
    pub underline: (i32, i32),
    pub glyphs: BTreeMap<char, Glyph>,
}

/// Per-glyph layout metrics without decoded pixel data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GlyphMetrics {
    pub left: i32,
    pub advance: i32,
    pub extent: i32,
    pub width: u32,
    pub height: u32,
    /// Top-left cell origin in the single-frame `font-sheet:` image.
    pub sheet_x: u32,
    pub sheet_y: u32,
}

/// Font layout metrics without decoded pixel data (see [`load_metrics`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FontMetrics {
    pub ascent: i32,
    pub underline: (i32, i32),
    /// Dimensions of the single-frame `font-sheet:` image.
    pub sheet_size: (u32, u32),
    pub glyphs: BTreeMap<char, GlyphMetrics>,
}

/// The game's byte-valued glyph keys. Windows-1252 bytes retain their
/// numeric values in the trace, cache metrics and atlas names, including
/// the punctuation in 0x80..=0x9f. The original 191-frame order stays a
/// prefix so saved descriptions retain their frame indices.
pub fn charset() -> impl Iterator<Item = char> {
    (32u32..=126).chain(160..=255).chain(127..=159).filter_map(char::from_u32)
}

/// The Unicode character an outline font draws for a byte-valued game glyph.
pub use gdi_text::windows_1252_char as outline_char;

/// A `w × h` glyph from its pixels (row-major RGBA).
#[cfg(any(windows, test))]
fn image(pixels: Vec<[u8; 4]>, w: u32, h: u32) -> RgbaImage {
    RgbaImage::from_fn(w.max(1), h.max(1), |x, y| if x < w { pixels[(y * w + x) as usize] } else { [0; 4] })
}

/// A font as the game selects it: face, height in pixels (GDI's negative
/// `lfHeight`), weight (0 or 400 normal, 700 bold), italic.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FontStyle {
    pub face: String,
    pub height: i32,
    pub weight: i32,
    pub italic: bool,
}

/// The width this system's text routine (`GetTextExtentPoint32A`, as the game
/// measures; under Wine, Wine's, as the game gets there) gives `text` in
/// `font`, Windows-1252 encoded (other characters as `?`); `None` where there
/// is no such routine (not Windows) or it fails.
pub fn measure(font: &FontStyle, text: &str) -> Option<i32> {
    let spec = gdi_text::FontSpec { face: font.face.clone(), height: font.height, weight: font.weight, italic: font.italic, quality: 0 };
    let bytes: Vec<u8> = text.chars().map(gdi_text::windows_1252_byte).collect();
    gdi_text::text_extent(&spec, &bytes).ok()
}

/// Of `available` heights, the one nearest `height` (of two as near, the
/// larger); `None` if there is none.
pub fn nearest_height(available: &[i32], height: i32) -> Option<i32> {
    available.iter().copied().min_by_key(|&h| ((h - height).abs(), -h))
}

#[cfg(windows)]
fn on_wine_wow64_windows() -> bool {
    use std::ffi::c_void;
    use std::sync::OnceLock;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleA(module: *const u8) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, proc_name: *const u8) -> *const c_void;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| unsafe {
        let ntdll = GetModuleHandleA(c"ntdll.dll".as_ptr().cast());
        !ntdll.is_null() && !GetProcAddress(ntdll, c"__wine_windows_exit_process".as_ptr().cast()).is_null()
    })
}

/// Pure policy deciding whether glyphs come from pre-rendered sheets or live GDI.
///
/// - On non-Windows hosts (Linux/macOS): always sheets.
/// - When `$CIV3R_FONT_CACHE` is set and non-empty: always sheets.
/// - On native Windows or `WineWoW64onWindows` (bundled WoW64 Wine on Windows
///   where real Windows GDI is active on both 32-bit guest and 64-bit host and
///   no Unix sheet directory is configured): use native GDI, avoiding 40
///   spurious `MissingFont` errors per run.
/// - Under Linux/macOS Wine: use sheets when a cache directory is configured.
fn should_use_sheets(
    is_windows: bool,
    has_font_cache_env: bool,
    under_wine: bool,
    on_wine_wow64_windows: bool,
    has_cache_dir: bool,
) -> bool {
    if !is_windows {
        return true;
    }
    if has_font_cache_env {
        return true;
    }
    if !under_wine || on_wine_wow64_windows {
        return false;
    }
    has_cache_dir
}

/// Whether glyphs come from sheets (see [`load`]) rather than this
/// system's GDI.
pub(crate) fn from_sheets() -> bool {
    #[cfg(windows)]
    {
        let has_env = std::env::var_os("CIV3R_FONT_CACHE").is_some_and(|v| !v.is_empty());
        should_use_sheets(
            true,
            has_env,
            gdi_text::under_wine(),
            on_wine_wow64_windows(),
            cache_dir().is_some(),
        )
    }
    #[cfg(not(windows))]
    {
        should_use_sheets(false, false, false, false, true)
    }
}

/// The heights there are sheets for in the font cache `dir` of `font`'s
/// face and style (any height), ascending. Reuses the cached directory listing
/// without `std::fs::metadata` syscalls on hot lookups within `DIR_RECHECK`.
fn cached_dir_names(dir: &std::path::Path) -> Option<Arc<Vec<String>>> {
    const DIR_RECHECK: std::time::Duration = std::time::Duration::from_secs(5);
    static DIR_CACHE: LazyLock<
        RwLock<HashMap<PathBuf, (std::time::Instant, Option<std::time::SystemTime>, Arc<Vec<String>>)>>,
    > = LazyLock::new(|| RwLock::new(HashMap::new()));
    let now = std::time::Instant::now();
    let cached = DIR_CACHE
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(dir)
        .map(|(checked_at, mtime, names)| (*checked_at, *mtime, Arc::clone(names)));
    if let Some((checked_at, cached_mtime, names)) = cached {
        if now.saturating_duration_since(checked_at) < DIR_RECHECK {
            return Some(names);
        }
        let mtime = std::fs::metadata(dir).ok().and_then(|m| m.modified().ok());
        if cached_mtime == mtime {
            if let Some(entry) = DIR_CACHE.write().unwrap_or_else(|e| e.into_inner()).get_mut(dir) {
                entry.0 = now;
            }
            return Some(names);
        }
    }
    let mtime = std::fs::metadata(dir).ok().and_then(|m| m.modified().ok());
    let names: Vec<String> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .collect();
    let names = Arc::new(names);
    let evicted = DIR_CACHE
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .insert(dir.to_path_buf(), (now, mtime, Arc::clone(&names)));
    drop(evicted);
    Some(names)
}

fn sheet_heights(dir: Option<PathBuf>, font: &FontStyle) -> Vec<i32> {
    let probe = FontStyle { height: 0, ..font.clone() };
    let stem = cache_stem(&probe);
    let (head, tail) = stem.split_once("-0").unwrap_or((&stem, ""));
    let (head, tail) = (format!("{head}-"), format!("{tail}.toml"));
    let mut out: Vec<i32> = dir
        .and_then(|d| cached_dir_names(&d))
        .into_iter()
        .flat_map(|names| {
            names
                .iter()
                .filter_map(|n| n.strip_prefix(&head)?.strip_suffix(&tail)?.parse().ok())
                .collect::<Vec<i32>>()
        })
        .collect();
    out.sort_unstable();
    out
}

/// The height `font` is made at when asked for `font.height`: with
/// sheets, the nearest height there is a sheet for (each size the cache
/// lacks noted once), with GDI the height asked for. Text at other zooms is
/// drawn from the face's outlines, so only the game's own sizes are needed.
pub fn available_height(font: &FontStyle) -> i32 {
    use handoff::Latest;
    use std::collections::HashSet;
    let wanted = font.height.abs().max(1);
    if !from_sheets() {
        return wanted;
    }
    // The sheets per face and style, listed once; the sizes reported. Both
    // grow copy-on-write: a race lists a style twice, the first kept.
    static SHEETS: Latest<HashMap<(Option<PathBuf>, String), Arc<Vec<i32>>>> = Latest::new();
    static NOTED: Latest<HashSet<String>> = Latest::new();
    let dir = cache_dir();
    let style = cache_stem(&FontStyle { height: 0, ..font.clone() });
    let cache_key = (dir.clone(), style);
    let heights = SHEETS.load().and_then(|m| m.get(&cache_key).cloned()).unwrap_or_else(|| {
        let heights = Arc::new(sheet_heights(dir, font));
        SHEETS.update(|old| {
            let mut map = old.cloned().unwrap_or_default();
            map.entry(cache_key.clone()).or_insert_with(|| heights.clone());
            Some(map)
        });
        heights
    });
    let resolved = nearest_height(&heights, wanted);
    let asked = cache_stem(&FontStyle { height: font.height.abs(), ..font.clone() });
    let mut first = false;
    if resolved != Some(font.height.abs()) && !NOTED.load().is_some_and(|n| n.contains(&asked)) {
        // The committed run of `update` decides, so one caller logs.
        NOTED.update(|old| {
            first = !old.is_some_and(|n| n.contains(&asked));
            first.then(|| {
                let mut noted = old.cloned().unwrap_or_default();
                noted.insert(asked.clone());
                noted
            })
            .or_else(|| old.cloned())
        });
    }
    if first {
        match resolved {
            Some(h) => log::info!("font {asked}: no glyph sheet of that size, drawn at the nearest, {h} pixels"),
            None => {
                log::warn!("font {asked}: no glyph sheets of this face and style (run tools/gen-civ3-fonts)");
                render_errors::report(render_errors::Kind::MissingFont, "glyph sheets of a face and style", format_args!("{asked}"));
            }
        }
    }
    resolved.unwrap_or(wanted)
}

/// Loads `font` in `color`.
pub fn load(files: &GameFiles, font: &FontStyle, color: [u8; 3]) -> Result<GlyphFont, String> {
    #[cfg(windows)]
    {
        if from_sheets() {
            return from_cache(font, color);
        }
        // The game installs its font from LSANS.TTF; make sure we have it.
        for f in ["LSANS.TTF", "../LSANS.TTF"] {
            if let Ok(p) = files.resolve(f) {
                let _ = gdi_text::add_font_file(&p);
            }
        }
        let spec = gdi_text::FontSpec { face: font.face.clone(), height: font.height, weight: font.weight, italic: font.italic, quality: 0 };
        let font = gdi_text::render_glyphs(&spec, charset()).map_err(|e| e.to_string())?;
        let glyphs = font
            .glyphs
            .into_iter()
            .map(|g| (g.ch, Glyph { left: g.left, advance: g.advance, extent: g.extent, image: image(g.paint(color), g.width, g.height) }))
            .collect();
        Ok(GlyphFont { ascent: font.ascent, underline: font.underline, glyphs })
    }
    #[cfg(not(windows))]
    {
        let _ = files;
        from_cache(font, color)
    }
}

/// The cache file stem for a font (`font-sheet` output name): face and
/// height, then `-w<weight>` if bold, `-i` if italic.
pub fn cache_stem(font: &FontStyle) -> String {
    // (`sheet_heights` relies on the height following the face as `-<height>`.)
    let mut s = format!("{}-{}", font.face.replace(' ', "_"), font.height);
    if font.weight > 400 {
        s += &format!("-w{}", font.weight);
    }
    if font.italic {
        s += "-i";
    }
    s
}

#[derive(Clone, Copy, Debug)]
struct SheetGlyphEntry {
    code: u32,
    left: i32,
    advance: i32,
    extent: i32,
    raw_width: u32,
}

/// Parsed `<stem>.toml` metadata cached once per font style (zero PNG decode).
struct ParsedSheetMeta {
    stem: PathBuf,
    stem_name: String,
    cell: (u32, u32),
    first: u32,
    ascent: i32,
    underline: (i32, i32),
    glyphs: BTreeMap<char, SheetGlyphEntry>,
}

/// Decoded dark & light sheet PNGs plus parsed TOML metadata, cached once per
/// font style so painting multiple colours decodes PNGs only once.
struct DecodedSheet {
    meta: Arc<ParsedSheetMeta>,
    dark: image::RgbaImage,
    light: image::RgbaImage,
}

const MAX_SHEET_CACHE_STYLES: usize = 64;

static META_CACHE: LazyLock<RwLock<HashMap<PathBuf, Arc<ParsedSheetMeta>>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));
static SHEET_CACHE: LazyLock<RwLock<HashMap<PathBuf, Arc<DecodedSheet>>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));
static SHEET_DECODE_STRIPES: LazyLock<[RwLock<()>; 64]> =
    LazyLock::new(|| std::array::from_fn(|_| RwLock::new(())));

fn stripe_index(path: &std::path::Path) -> usize {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut h);
    (h.finish() as usize) & 63
}

/// Returns the on-disk sheet files (`<stem>.toml`, `<stem>.png`,
/// `<stem>-light.png`) backing `font` when glyph sheets are active, for cache
/// invalidation stamping.
pub fn font_sheet_files(font: &FontStyle) -> Option<Vec<PathBuf>> {
    if !from_sheets() {
        return None;
    }
    let dir = cache_dir()?;
    let resolved = FontStyle { height: available_height(font), ..font.clone() };
    let stem_name = cache_stem(&resolved);
    let stem = dir.join(&stem_name);
    Some(vec![
        stem.with_extension("toml"),
        stem.with_extension("png"),
        stem.with_file_name(format!("{stem_name}-light.png")),
    ])
}

fn int(v: Option<&toml::Value>) -> i64 {
    v.and_then(|v| v.as_integer()).unwrap_or(0)
}

fn parse_pair_i32(s: &str) -> Option<(i32, i32)> {
    let inner = s.trim().strip_prefix('[')?.strip_suffix(']')?;
    let (a, b) = inner.split_once(',')?;
    Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
}

/// Zero-TOML fast parser for canonical `gen-civ3-fonts` `<stem>.toml` files.
/// Returns `None` on any non-canonical syntax so the caller seamlessly falls
/// back to `toml::Table`.
fn parse_sheet_meta_fast(text: &str, stem: PathBuf, stem_name: String) -> Option<ParsedSheetMeta> {
    let mut cell: Option<(u32, u32)> = None;
    let mut first: u32 = 0;
    let mut ascent: i32 = 0;
    let mut underline: (i32, i32) = (1, 1);
    let mut coverage_rgb = false;
    let mut in_glyphs = false;
    let mut glyphs = BTreeMap::new();

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if !in_glyphs {
            if line == "[glyphs]" {
                in_glyphs = true;
                continue;
            }
            if line.starts_with('[') {
                return None;
            }
            let (k, v) = line.split_once('=')?;
            let k = k.trim();
            let v = v.trim();
            match k {
                "cell" => {
                    let (w, h) = parse_pair_i32(v)?;
                    if w < 0 || h < 0 {
                        return None;
                    }
                    cell = Some((w as u32, h as u32));
                }
                "first" => first = v.parse().ok()?,
                "ascent" => ascent = v.parse().ok()?,
                "underline" => underline = parse_pair_i32(v)?,
                "coverage" => {
                    if v != "\"rgb\"" {
                        return None;
                    }
                    coverage_rgb = true;
                }
                _ => return None,
            }
        } else {
            if line.starts_with('[') {
                return None;
            }
            let (code_s, rest) = line.split_once('=')?;
            let code: u32 = code_s.trim().parse().ok()?;
            let inner = rest.trim().strip_prefix('{')?.strip_suffix('}')?;
            let mut left: i32 = 0;
            let mut advance: i32 = 0;
            let mut extent: Option<i32> = None;
            let mut width: i32 = 0;
            for field in inner.split(',') {
                let field = field.trim();
                if field.is_empty() {
                    continue;
                }
                let (fk, fv) = field.split_once('=')?;
                let val: i32 = fv.trim().parse().ok()?;
                match fk.trim() {
                    "left" => left = val,
                    "advance" => advance = val,
                    "extent" => extent = Some(val),
                    "width" => width = val,
                    _ => return None,
                }
            }
            if let Some(c) = char::from_u32(code) {
                glyphs.insert(
                    c,
                    SheetGlyphEntry {
                        code,
                        left,
                        advance,
                        extent: extent.unwrap_or(advance),
                        raw_width: width.max(0) as u32,
                    },
                );
            }
        }
    }

    let cell = cell?;
    if !coverage_rgb || !in_glyphs {
        return None;
    }
    Some(ParsedSheetMeta { stem, stem_name, cell, first, ascent, underline, glyphs })
}

fn parse_sheet_meta(stem: PathBuf, stem_name: String) -> Result<ParsedSheetMeta, String> {
    let missing = |e: &dyn std::fmt::Display| format!("{}: {e} (run tools/gen-civ3-fonts)", stem.display());
    // (`read_file`: no `metadata()` size hint, a volume query under Wine.)
    let meta = crate::files::read_file(stem.with_extension("toml")).map_err(|e| missing(&e))?;
    let text = String::from_utf8(meta).map_err(|e| missing(&e))?;
    if let Some(fast) = parse_sheet_meta_fast(&text, stem.clone(), stem_name.clone()) {
        return Ok(fast);
    }
    let meta: toml::Table = text.parse().map_err(|e| missing(&e))?;
    let cell = meta.get("cell").and_then(|c| c.as_array()).ok_or_else(|| missing(&"no cell"))?;
    let cell = (int(cell.first()) as u32, int(cell.get(1)) as u32);
    if meta.get("coverage").and_then(|c| c.as_str()) != Some("rgb") {
        return Err(missing(&"old sheet format"));
    }
    let first = int(meta.get("first")) as u32;
    let ascent = int(meta.get("ascent")) as i32;
    let underline = match meta.get("underline").and_then(|u| u.as_array()) {
        Some(u) => (int(u.first()) as i32, int(u.get(1)) as i32),
        None => (1, 1),
    };
    let table = meta.get("glyphs").and_then(|g| g.as_table()).ok_or_else(|| missing(&"no glyphs"))?;
    let mut glyphs = BTreeMap::new();
    for (code_str, m) in table {
        let Ok(code) = code_str.parse::<u32>() else { continue };
        let Some(c) = char::from_u32(code) else { continue };
        let advance = int(m.get("advance")) as i32;
        let extent = m.get("extent").and_then(|e| e.as_integer()).map_or(advance, |e| e as i32);
        glyphs.insert(
            c,
            SheetGlyphEntry {
                code,
                left: int(m.get("left")) as i32,
                advance,
                extent,
                raw_width: int(m.get("width")).max(0) as u32,
            },
        );
    }
    Ok(ParsedSheetMeta { stem, stem_name, cell, first, ascent, underline, glyphs })
}

fn cached_sheet_meta(font: &FontStyle) -> Result<Arc<ParsedSheetMeta>, String> {
    let dir = cache_dir().ok_or("no font cache directory")?;
    let stem_name = cache_stem(font);
    let stem = dir.join(&stem_name);
    if let Some(hit) = META_CACHE.read().unwrap_or_else(|e| e.into_inner()).get(&stem) {
        return Ok(Arc::clone(hit));
    }
    let parsed = Arc::new(parse_sheet_meta(stem.clone(), stem_name)?);
    let mut guard = META_CACHE.write().unwrap_or_else(|e| e.into_inner());
    Ok(Arc::clone(guard.entry(stem).or_insert(parsed)))
}

fn cached_decoded_sheet(font: &FontStyle) -> Result<Arc<DecodedSheet>, String> {
    let meta = cached_sheet_meta(font)?;
    if let Some(hit) = SHEET_CACHE.read().unwrap_or_else(|e| e.into_inner()).get(&meta.stem) {
        return Ok(Arc::clone(hit));
    }
    let _stripe = SHEET_DECODE_STRIPES[stripe_index(&meta.stem)]
        .write()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(hit) = SHEET_CACHE.read().unwrap_or_else(|e| e.into_inner()).get(&meta.stem) {
        return Ok(Arc::clone(hit));
    }
    let missing = |e: &dyn std::fmt::Display| format!("{}: {e} (run tools/gen-civ3-fonts)", meta.stem.display());
    let png = |path: PathBuf| -> Result<image::RgbaImage, String> {
        let bytes = crate::files::read_file(&path).map_err(|e| missing(&e))?;
        Ok(image::load_from_memory_with_format(&bytes, image::ImageFormat::Png).map_err(|e| missing(&e))?.to_rgba8())
    };
    let dark = png(meta.stem.with_extension("png"))?;
    let light = png(meta.stem.with_file_name(format!("{}-light.png", meta.stem_name)))?;
    let sheet = Arc::new(DecodedSheet { meta: Arc::clone(&meta), dark, light });
    let (result, evicted) = {
        let mut guard = SHEET_CACHE.write().unwrap_or_else(|e| e.into_inner());
        let evicted = if guard.len() >= MAX_SHEET_CACHE_STYLES && !guard.contains_key(&meta.stem) {
            guard.keys().next().cloned().and_then(|first| guard.remove(&first))
        } else {
            None
        };
        let entry = Arc::clone(guard.entry(meta.stem.clone()).or_insert(sheet));
        (entry, evicted)
    };
    // Drop multi-MB RGBA PNG buffers outside the write lock.
    drop(evicted);
    Ok(result)
}

/// Paints one glyph directly from `dark` and `light` sheet PNGs into a single
/// `RgbaImage` pixel buffer using the exact formula of [`gdi_text::paint`],
/// avoiding per-glyph temporary `Vec` allocations.
fn paint_glyph_direct(
    dark: &image::RgbaImage,
    light: &image::RgbaImage,
    ox: u32,
    oy: u32,
    w: u32,
    ch: u32,
    color: [u8; 3],
) -> RgbaImage {
    let img_w = w.max(1);
    let img_h = ch.max(1);
    let mut pixels = vec![[0u8; 4]; (img_w * img_h) as usize];
    if w == 0 || ch == 0 {
        return RgbaImage { width: img_w, height: img_h, pixels };
    }
    let (cr, cg, cb) = (color[0] as u32, color[1] as u32, color[2] as u32);
    let (ir, ig, ib) = (255 - cr, 255 - cg, 255 - cb);
    let dark_w = dark.width();
    let light_w = light.width();
    if ox.saturating_add(w) <= dark_w
        && oy.saturating_add(ch) <= dark.height()
        && ox.saturating_add(w) <= light_w
        && oy.saturating_add(ch) <= light.height()
    {
        let dark_raw = dark.as_raw();
        let light_raw = light.as_raw();
        let dark_stride = dark_w as usize * 4;
        let light_stride = light_w as usize * 4;
        let ox_bytes = ox as usize * 4;
        let w_usize = w as usize;
        let img_w_usize = img_w as usize;
        for y in 0..ch as usize {
            let d_row = &dark_raw[(oy as usize + y) * dark_stride + ox_bytes..];
            let l_row = &light_raw[(oy as usize + y) * light_stride + ox_bytes..];
            let dst_row = &mut pixels[y * img_w_usize..y * img_w_usize + w_usize];
            for x in 0..w_usize {
                let p = x * 4;
                let r = ((ir * d_row[p] as u32 + cr * l_row[p] as u32 + 127) / 255) as u8;
                let g = ((ig * d_row[p + 1] as u32 + cg * l_row[p + 1] as u32 + 127) / 255) as u8;
                let b = ((ib * d_row[p + 2] as u32 + cb * l_row[p + 2] as u32 + 127) / 255) as u8;
                dst_row[x] = [r, g, b, r.max(g).max(b)];
            }
        }
    } else {
        for y in 0..ch {
            for x in 0..w {
                let d = dark.get_pixel(ox + x, oy + y);
                let l = light.get_pixel(ox + x, oy + y);
                let r = ((ir * d[0] as u32 + cr * l[0] as u32 + 127) / 255) as u8;
                let g = ((ig * d[1] as u32 + cg * l[1] as u32 + 127) / 255) as u8;
                let b = ((ib * d[2] as u32 + cb * l[2] as u32 + 127) / 255) as u8;
                pixels[(y * img_w + x) as usize] = [r, g, b, r.max(g).max(b)];
            }
        }
    }
    RgbaImage { width: img_w, height: img_h, pixels }
}

/// Computes the tight non-transparent pixel bounding box `[l, t, r, b]`
/// (exclusive `r`, `b`) for one glyph directly from `dark` and `light` sheet
/// PNGs without allocating an [`RgbaImage`].
fn glyph_ink_from_sheets(
    sheet: &DecodedSheet,
    entry: &SheetGlyphEntry,
    color: [u8; 3],
) -> Option<[i32; 4]> {
    let (cw, ch) = sheet.meta.cell;
    let w = entry.raw_width;
    if w == 0 || ch == 0 {
        return None;
    }
    let i = entry.code.checked_sub(sheet.meta.first)?;
    let (ox, oy) = ((i % 16) * cw, (i / 16) * ch);
    let (cr, cg, cb) = (color[0] as u32, color[1] as u32, color[2] as u32);
    let (ir, ig, ib) = (255 - cr, 255 - cg, 255 - cb);
    let mut ink: Option<[i32; 4]> = None;
    let dark_w = sheet.dark.width();
    let light_w = sheet.light.width();
    if ox.saturating_add(w) <= dark_w
        && oy.saturating_add(ch) <= sheet.dark.height()
        && ox.saturating_add(w) <= light_w
        && oy.saturating_add(ch) <= sheet.light.height()
    {
        let dark_raw = sheet.dark.as_raw();
        let light_raw = sheet.light.as_raw();
        let dark_stride = dark_w as usize * 4;
        let light_stride = light_w as usize * 4;
        let ox_bytes = ox as usize * 4;
        for y in 0..ch as usize {
            let d_row = &dark_raw[(oy as usize + y) * dark_stride + ox_bytes..];
            let l_row = &light_raw[(oy as usize + y) * light_stride + ox_bytes..];
            for x in 0..w as usize {
                let p = x * 4;
                let r = ((ir * d_row[p] as u32 + cr * l_row[p] as u32 + 127) / 255) as u8;
                let g = ((ig * d_row[p + 1] as u32 + cg * l_row[p + 1] as u32 + 127) / 255) as u8;
                let b = ((ib * d_row[p + 2] as u32 + cb * l_row[p + 2] as u32 + 127) / 255) as u8;
                if (r | g | b) != 0 {
                    let (xi, yi) = (x as i32, y as i32);
                    ink = Some(match ink {
                        Some([l, t, r, b]) => [l.min(xi), t.min(yi), r.max(xi + 1), b.max(yi + 1)],
                        None => [xi, yi, xi + 1, yi + 1],
                    });
                }
            }
        }
    }
    ink
}

/// Loads layout metrics for `font` without decoding PNG pixels when glyphs
/// come from sheets (reads only `<stem>.toml` and caches parsed metadata per
/// style).
pub fn load_metrics(files: &GameFiles, font: &FontStyle) -> Result<FontMetrics, String> {
    if !from_sheets() {
        type NativeMetrics = HashMap<(Vec<PathBuf>, FontStyle), Arc<FontMetrics>>;
        static MADE: handoff::Latest<NativeMetrics> = handoff::Latest::new();
        let key = (files.roots().to_vec(), font.clone());
        if let Some(metrics) = MADE.load().as_ref().and_then(|m| m.get(&key)) {
            return Ok((**metrics).clone());
        }
        let loaded = load(files, font, [0; 3])?;
        let cw = loaded.glyphs.values().map(|g| g.image.width).max().unwrap_or(1).max(1);
        let ch = loaded.glyphs.values().map(|g| g.image.height).max().unwrap_or(1).max(1);
        let mut glyphs = BTreeMap::new();
        let mut max_row = 0u32;
        for (k, c) in charset().enumerate() {
            let Some(g) = loaded.glyphs.get(&c) else { continue };
            let col = (k as u32) % 16;
            let row = (k as u32) / 16;
            max_row = max_row.max(row);
            glyphs.insert(
                c,
                GlyphMetrics {
                    left: g.left,
                    advance: g.advance,
                    extent: g.extent,
                    width: g.image.width.max(1),
                    height: g.image.height.max(1),
                    sheet_x: col * cw,
                    sheet_y: row * ch,
                },
            );
        }
        let metrics = FontMetrics {
            ascent: loaded.ascent,
            underline: loaded.underline,
            sheet_size: (16 * cw, (max_row + 1) * ch),
            glyphs,
        };
        let shared = Arc::new(metrics.clone());
        MADE.update(|old| {
            let mut made = old.cloned().unwrap_or_default();
            made.insert(key.clone(), shared.clone());
            Some(made)
        });
        return Ok(metrics);
    }
    let resolved = FontStyle { height: available_height(font), ..font.clone() };
    let meta = cached_sheet_meta(&resolved)?;
    let cw = meta.cell.0.max(1);
    let ch = meta.cell.1.max(1);
    let mut max_row = 0u32;
    let mut glyphs = BTreeMap::new();
    for (&c, e) in &meta.glyphs {
        let Some(i) = e.code.checked_sub(meta.first) else { continue };
        let col = i % 16;
        let row = i / 16;
        max_row = max_row.max(row);
        glyphs.insert(
            c,
            GlyphMetrics {
                left: e.left,
                advance: e.advance,
                extent: e.extent,
                width: e.raw_width.max(1),
                height: ch,
                sheet_x: col * cw,
                sheet_y: row * ch,
            },
        );
    }
    Ok(FontMetrics {
        ascent: meta.ascent,
        underline: meta.underline,
        sheet_size: (16 * cw, (max_row + 1) * ch),
        glyphs,
    })
}

/// Paints all glyphs of `font` in `color` into one single-frame sheet image
/// matching the coordinates in [`load_metrics`] (`GlyphMetrics::{sheet_x, sheet_y}`).
pub fn load_sheet(files: &GameFiles, font: &FontStyle, color: [u8; 3]) -> Result<RgbaImage, String> {
    if !from_sheets() {
        let loaded = load(files, font, color)?;
        let cw = loaded.glyphs.values().map(|g| g.image.width).max().unwrap_or(1).max(1);
        let ch = loaded.glyphs.values().map(|g| g.image.height).max().unwrap_or(1).max(1);
        let mut max_row = 0u32;
        for (k, c) in charset().enumerate() {
            if loaded.glyphs.contains_key(&c) {
                max_row = max_row.max((k as u32) / 16);
            }
        }
        let sheet_w = 16 * cw;
        let sheet_h = (max_row + 1) * ch;
        let mut out = RgbaImage::new(sheet_w, sheet_h);
        for (k, c) in charset().enumerate() {
            let Some(g) = loaded.glyphs.get(&c) else { continue };
            let ox = ((k as u32) % 16) * cw;
            let oy = ((k as u32) / 16) * ch;
            for y in 0..g.image.height {
                let dst = ((oy + y) * sheet_w + ox) as usize;
                let src = (y * g.image.width) as usize;
                out.pixels[dst..dst + g.image.width as usize]
                    .copy_from_slice(&g.image.pixels[src..src + g.image.width as usize]);
            }
        }
        return Ok(out);
    }
    let resolved = FontStyle { height: available_height(font), ..font.clone() };
    let sheet = cached_decoded_sheet(&resolved)?;
    let cw = sheet.meta.cell.0.max(1);
    let ch = sheet.meta.cell.1.max(1);
    let first = sheet.meta.first;
    let max_row = sheet
        .meta
        .glyphs
        .values()
        .filter_map(|e| e.code.checked_sub(first))
        .map(|i| i / 16)
        .max()
        .unwrap_or(0);
    let sheet_w = 16 * cw;
    let sheet_h = (max_row + 1) * ch;
    let mut pixels = vec![[0u8; 4]; (sheet_w * sheet_h) as usize];
    let (cr, cg, cb) = (color[0] as u32, color[1] as u32, color[2] as u32);
    let (ir, ig, ib) = (255 - cr, 255 - cg, 255 - cb);
    let dark_w = sheet.dark.width();
    let light_w = sheet.light.width();
    let dark_h = sheet.dark.height();
    let light_h = sheet.light.height();
    let dark_raw = sheet.dark.as_raw();
    let light_raw = sheet.light.as_raw();
    let dark_stride = dark_w as usize * 4;
    let light_stride = light_w as usize * 4;
    let dst_stride = sheet_w as usize;
    for e in sheet.meta.glyphs.values() {
        let w = e.raw_width;
        if w == 0 || ch == 0 {
            continue;
        }
        let Some(i) = e.code.checked_sub(first) else { continue };
        let ox = (i % 16) * cw;
        let oy = (i / 16) * ch;
        if ox.saturating_add(w) <= dark_w
            && oy.saturating_add(ch) <= dark_h
            && ox.saturating_add(w) <= light_w
            && oy.saturating_add(ch) <= light_h
            && ox.saturating_add(w) <= sheet_w
            && oy.saturating_add(ch) <= sheet_h
        {
            let ox_bytes = ox as usize * 4;
            let w_usize = w as usize;
            for y in 0..ch as usize {
                let sy = oy as usize + y;
                let d_row = &dark_raw[sy * dark_stride + ox_bytes..];
                let l_row = &light_raw[sy * light_stride + ox_bytes..];
                let dst_row = &mut pixels[sy * dst_stride + ox as usize..sy * dst_stride + ox as usize + w_usize];
                for x in 0..w_usize {
                    let p = x * 4;
                    let (d0, d1, d2) = (d_row[p], d_row[p + 1], d_row[p + 2]);
                    let (l0, l1, l2) = (l_row[p], l_row[p + 1], l_row[p + 2]);
                    if (d0 | d1 | d2 | l0 | l1 | l2) == 0 {
                        continue;
                    }
                    // Exact `(a + 127) / 255` for `a in 0..=65025` without division.
                    let xr = ir * d0 as u32 + cr * l0 as u32 + 128;
                    let xg = ig * d1 as u32 + cg * l1 as u32 + 128;
                    let xb = ib * d2 as u32 + cb * l2 as u32 + 128;
                    let r = ((xr + (xr >> 8)) >> 8) as u8;
                    let g = ((xg + (xg >> 8)) >> 8) as u8;
                    let b = ((xb + (xb >> 8)) >> 8) as u8;
                    dst_row[x] = [r, g, b, r.max(g).max(b)];
                }
            }
        }
    }
    Ok(RgbaImage { width: sheet_w, height: sheet_h, pixels })
}

/// Loads all glyphs of `font` as a single vertically stacked dual-mask RGBA
/// sheet (`width = sheet_w`, `height = 2 * sheet_h`): the top half (`0..sheet_h`)
/// holds the dark-ink ClearType coverage mask and the bottom half
/// (`sheet_h..2 * sheet_h`) holds the light-ink coverage mask, matching
/// [`load_metrics`] glyph coordinates and `tile_render::SAMPLING_SUBPIXEL_DUAL_MASK`.
pub fn load_dual_sheet(files: &GameFiles, font: &FontStyle) -> Result<RgbaImage, String> {
    if !from_sheets() {
        let dark = load(files, font, [0, 0, 0])?;
        let light = load(files, font, [255, 255, 255])?;
        let cw = dark
            .glyphs
            .values()
            .chain(light.glyphs.values())
            .map(|g| g.image.width)
            .max()
            .unwrap_or(1)
            .max(1);
        let ch = dark
            .glyphs
            .values()
            .chain(light.glyphs.values())
            .map(|g| g.image.height)
            .max()
            .unwrap_or(1)
            .max(1);
        let mut max_row = 0u32;
        for (k, c) in charset().enumerate() {
            if dark.glyphs.contains_key(&c) || light.glyphs.contains_key(&c) {
                max_row = max_row.max((k as u32) / 16);
            }
        }
        let sheet_w = 16 * cw;
        let sheet_h = (max_row + 1) * ch;
        let mut out = RgbaImage::new(sheet_w, sheet_h.saturating_mul(2));
        for (k, c) in charset().enumerate() {
            let ox = ((k as u32) % 16) * cw;
            let oy = ((k as u32) / 16) * ch;
            if let Some(g) = dark.glyphs.get(&c) {
                for y in 0..g.image.height {
                    let dst = ((oy + y) * sheet_w + ox) as usize;
                    let src = (y * g.image.width) as usize;
                    out.pixels[dst..dst + g.image.width as usize]
                        .copy_from_slice(&g.image.pixels[src..src + g.image.width as usize]);
                }
            }
            if let Some(g) = light.glyphs.get(&c) {
                for y in 0..g.image.height {
                    let dst = ((sheet_h + oy + y) * sheet_w + ox) as usize;
                    let src = (y * g.image.width) as usize;
                    out.pixels[dst..dst + g.image.width as usize]
                        .copy_from_slice(&g.image.pixels[src..src + g.image.width as usize]);
                }
            }
        }
        return Ok(out);
    }
    let resolved = FontStyle { height: available_height(font), ..font.clone() };
    let sheet = cached_decoded_sheet(&resolved)?;
    let cw = sheet.meta.cell.0.max(1);
    let ch = sheet.meta.cell.1.max(1);
    let first = sheet.meta.first;
    let max_row = sheet
        .meta
        .glyphs
        .values()
        .filter_map(|e| e.code.checked_sub(first))
        .map(|i| i / 16)
        .max()
        .unwrap_or(0);
    let sheet_w = 16 * cw;
    let sheet_h = (max_row + 1) * ch;
    let total_h = sheet_h.saturating_mul(2);
    let mut pixels = vec![[0u8; 4]; (sheet_w * total_h) as usize];
    let dark_w = sheet.dark.width();
    let light_w = sheet.light.width();
    let dark_h = sheet.dark.height();
    let light_h = sheet.light.height();
    let dark_raw = sheet.dark.as_raw();
    let light_raw = sheet.light.as_raw();
    let dark_stride = dark_w as usize * 4;
    let light_stride = light_w as usize * 4;
    let dst_stride = sheet_w as usize;
    let half_offset = (sheet_h as usize) * dst_stride;
    for e in sheet.meta.glyphs.values() {
        let w = e.raw_width;
        if w == 0 || ch == 0 {
            continue;
        }
        let Some(i) = e.code.checked_sub(first) else { continue };
        let ox = (i % 16) * cw;
        let oy = (i / 16) * ch;
        if ox.saturating_add(w) <= dark_w
            && oy.saturating_add(ch) <= dark_h
            && ox.saturating_add(w) <= light_w
            && oy.saturating_add(ch) <= light_h
            && ox.saturating_add(w) <= sheet_w
            && oy.saturating_add(ch) <= sheet_h
        {
            let ox_bytes = ox as usize * 4;
            let w_usize = w as usize;
            for y in 0..ch as usize {
                let sy = oy as usize + y;
                let d_row = &dark_raw[sy * dark_stride + ox_bytes..];
                let l_row = &light_raw[sy * light_stride + ox_bytes..];
                let dark_dst_start = sy * dst_stride + ox as usize;
                let light_dst_start = half_offset + dark_dst_start;
                for x in 0..w_usize {
                    let p = x * 4;
                    let (d0, d1, d2) = (d_row[p], d_row[p + 1], d_row[p + 2]);
                    if (d0 | d1 | d2) != 0 {
                        pixels[dark_dst_start + x] = [d0, d1, d2, d0.max(d1).max(d2)];
                    }
                    let (l0, l1, l2) = (l_row[p], l_row[p + 1], l_row[p + 2]);
                    if (l0 | l1 | l2) != 0 {
                        pixels[light_dst_start + x] = [l0, l1, l2, l0.max(l1).max(l2)];
                    }
                }
            }
        }
    }
    Ok(RgbaImage { width: sheet_w, height: total_h, pixels })
}

/// Lazily computes the tight non-transparent pixel bounding box `[l, t, r, b]`
/// (exclusive `r`, `b`) of one character `ch` in `font` and `color`.
///
/// When glyphs come from sheets, reads directly from the cached [`DecodedSheet`]
/// without constructing an [`RgbaImage`].
pub fn glyph_ink(files: &GameFiles, font: &FontStyle, color: [u8; 3], ch: char) -> Option<[i32; 4]> {
    if from_sheets() {
        let resolved = FontStyle { height: available_height(font), ..font.clone() };
        let sheet = cached_decoded_sheet(&resolved).ok()?;
        let entry = sheet.meta.glyphs.get(&ch)?;
        return glyph_ink_from_sheets(&sheet, entry, color);
    }
    let loaded = load(files, font, color).ok()?;
    let glyph = loaded.glyphs.get(&ch)?;
    let mut ink: Option<[i32; 4]> = None;
    for (k, _) in glyph.image.pixels.iter().enumerate().filter(|(_, p)| p[3] != 0) {
        let x = (k as u32 % glyph.image.width) as i32;
        let y = (k as u32 / glyph.image.width) as i32;
        ink = Some(match ink {
            Some([l, t, r, b]) => [l.min(x), t.min(y), r.max(x + 1), b.max(y + 1)],
            None => [x, y, x + 1, y + 1],
        });
    }
    ink
}

/// The size of each glyph image [`load`] makes of `font` (in any colour),
/// by character; from the sheet's metrics alone where glyphs come from
/// sheets.
pub fn glyph_sizes(files: &GameFiles, font: &FontStyle) -> Result<BTreeMap<char, (u32, u32)>, String> {
    let metrics = load_metrics(files, font)?;
    Ok(metrics.glyphs.into_iter().map(|(c, m)| (c, (m.width, m.height))).collect())
}

fn from_cache(font: &FontStyle, color: [u8; 3]) -> Result<GlyphFont, String> {
    // A size without a sheet: the nearest there is.
    let font = &FontStyle { height: available_height(font), ..font.clone() };
    let sheet = cached_decoded_sheet(font)?;
    let (cw, ch) = sheet.meta.cell;
    let first = sheet.meta.first;
    let mut glyphs = BTreeMap::new();
    for (&c, e) in &sheet.meta.glyphs {
        let Some(i) = e.code.checked_sub(first) else { continue };
        let (ox, oy) = ((i % 16) * cw, (i / 16) * ch);
        let image = paint_glyph_direct(&sheet.dark, &sheet.light, ox, oy, e.raw_width, ch, color);
        glyphs.insert(
            c,
            Glyph { left: e.left, advance: e.advance, extent: e.extent, image },
        );
    }
    Ok(GlyphFont { ascent: sheet.meta.ascent, underline: sheet.meta.underline, glyphs })
}

/// `$CIV3R_FONT_CACHE`, else `~/.cache/civ3r/fonts`. A Windows path to the
/// Unix side's `Z:` drive also works on Linux, and in Wine the home folder
/// is the Unix one (`WINEHOMEDIR`), so both sides of a Wine process find
/// the same sheets.
fn cache_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("CIV3R_FONT_CACHE").filter(|v| !v.is_empty()) {
        let s = dir.to_string_lossy();
        if !cfg!(windows) {
            if let Some(rest) = s.strip_prefix("Z:").or_else(|| s.strip_prefix("z:")) {
                return Some(PathBuf::from(rest.replace('\\', "/")));
            }
        }
        return Some(PathBuf::from(dir));
    }
    if cfg!(windows) {
        if let Some(home) = std::env::var_os("WINEHOMEDIR").filter(|v| !v.is_empty()) {
            let home = home.to_string_lossy().trim_start_matches(r"\??\").to_owned();
            return Some(PathBuf::from(home).join(r".cache\civ3r\fonts"));
        }
    }
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(|h| PathBuf::from(h).join(".cache/civ3r/fonts"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atlas_charset_preserves_all_windows_1252_byte_positions() {
        let chars: Vec<_> = charset().collect();
        assert_eq!(chars.len(), 224);
        let original: Vec<_> = (32u32..=126).chain(160..=255).filter_map(char::from_u32).collect();
        assert_eq!(&chars[..191], original, "saved font descriptions keep every original frame index");
        assert_eq!(chars[191..].iter().map(|&c| c as u32).collect::<Vec<_>>(), (127..=159).collect::<Vec<_>>());
        assert_eq!(chars[191 + 146 - 127], '\u{92}');
        assert_eq!(outline_char(chars[191 + 146 - 127]), '’');
    }

    #[test]
    fn the_nearest_height_is_taken_larger_on_a_tie() {
        let have = [5, 6, 8, 12, 48, 96];
        assert_eq!(nearest_height(&have, 8), Some(8));
        assert_eq!(nearest_height(&have, 7), Some(8));
        assert_eq!(nearest_height(&have, 10), Some(12));
        assert_eq!(nearest_height(&have, 9), Some(8));
        assert_eq!(nearest_height(&have, 2), Some(5));
        assert_eq!(nearest_height(&have, 192), Some(96));
        assert_eq!(nearest_height(&[], 12), None);
    }

    #[test]
    fn sheet_names_parse_back_to_their_height() {
        let dir = std::env::temp_dir().join(format!("civ3r-font-heights-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["Lucida_Sans-8.toml", "Lucida_Sans-12.toml", "Lucida_Sans-12-w700.toml", "Lucida_Sans-14-i.toml", "Lucida_Sans-9.png", "Lucida_Sans-10-light.png"] {
            std::fs::write(dir.join(f), "").unwrap();
        }
        let style = |weight, italic| FontStyle { face: "Lucida Sans".into(), height: 11, weight, italic };
        let heights = |weight, italic| sheet_heights(Some(dir.clone()), &style(weight, italic));
        assert_eq!(heights(0, false), vec![8, 12]);
        assert_eq!(heights(700, false), vec![12]);
        assert_eq!(heights(0, true), vec![14]);
        assert_eq!(heights(700, true), Vec::<i32>::new());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn from_sheets_policy_uses_native_gdi_under_wine_wow64_on_windows() {
        // Non-Windows always uses sheets.
        assert!(should_use_sheets(false, false, false, false, false));
        // Explicit CIV3R_FONT_CACHE always uses sheets even on native Windows or WineWoW64.
        assert!(should_use_sheets(true, true, false, false, true));
        assert!(should_use_sheets(true, true, true, true, true));
        // Native Windows without CIV3R_FONT_CACHE uses GDI.
        assert!(!should_use_sheets(true, false, false, false, false));
        // WineWoW64onWindows without CIV3R_FONT_CACHE uses native GDI (zero MissingFont errors).
        assert!(!should_use_sheets(true, false, true, true, false));
        assert!(!should_use_sheets(true, false, true, true, true));
        // Linux/macOS Wine (not WineWoW64onWindows) with cache dir uses sheets.
        assert!(should_use_sheets(true, false, true, false, true));
        // Wine with no cache dir at all falls back to GDI instead of failing with no font cache directory.
        assert!(!should_use_sheets(true, false, true, false, false));
    }

    #[test]
    fn zero_alloc_paint_matches_gdi_text_paint_bit_for_bit_and_computes_ink() {
        let mut dark = image::RgbaImage::new(32, 16);
        let mut light = image::RgbaImage::new(32, 16);
        for y in 0..16 {
            for x in 0..32 {
                let dr = ((x * 37 + y * 13) % 256) as u8;
                let dg = ((x * 19 + y * 53) % 256) as u8;
                let db = ((x * 7 + y * 97) % 256) as u8;
                let lr = ((x * 61 + y * 29) % 256) as u8;
                let lg = ((x * 43 + y * 11) % 256) as u8;
                let lb = ((x * 89 + y * 3) % 256) as u8;
                dark.put_pixel(x, y, image::Rgba([dr, dg, db, 255]));
                light.put_pixel(x, y, image::Rgba([lr, lg, lb, 255]));
            }
        }
        // Clear a 1-pixel border around cell (16, 0, w=6, ch=8) to verify ink bounds.
        for y in 0..8 {
            for x in 0..6 {
                if x == 0 || x == 5 || y == 0 || y == 7 {
                    dark.put_pixel(16 + x, y, image::Rgba([0, 0, 0, 255]));
                    light.put_pixel(16 + x, y, image::Rgba([0, 0, 0, 255]));
                }
            }
        }

        for color in [[0, 0, 0], [255, 255, 255], [13, 128, 241], [255, 0, 127]] {
            for (ox, oy, w, ch) in [(0, 0, 0, 8), (0, 0, 1, 8), (5, 3, 11, 9), (16, 0, 6, 8)] {
                let cells: Vec<(u32, u32)> = (0..ch).flat_map(|y| (0..w).map(move |x| (x, y))).collect();
                let d_vec: Vec<[u8; 3]> = cells
                    .iter()
                    .map(|&(x, y)| {
                        let p = dark.get_pixel(ox + x, oy + y);
                        [p[0], p[1], p[2]]
                    })
                    .collect();
                let l_vec: Vec<[u8; 3]> = cells
                    .iter()
                    .map(|&(x, y)| {
                        let p = light.get_pixel(ox + x, oy + y);
                        [p[0], p[1], p[2]]
                    })
                    .collect();
                let reference = image(gdi_text::paint(&d_vec, &l_vec, color), w, ch);
                let direct = paint_glyph_direct(&dark, &light, ox, oy, w, ch, color);
                assert_eq!(direct.width, reference.width);
                assert_eq!(direct.height, reference.height);
                assert_eq!(direct.pixels, reference.pixels, "mismatch for color={color:?} rect=({ox},{oy},{w},{ch})");
            }
        }

        // Verify glyph_ink_from_sheets matches pixel scan on the bordered cell (code = 33, first = 32 -> ox = 16, oy = 0).
        let entry = SheetGlyphEntry { code: 33, left: -1, advance: 7, extent: 6, raw_width: 6 };
        let meta = Arc::new(ParsedSheetMeta {
            stem: PathBuf::from("test"),
            stem_name: "test".into(),
            cell: (16, 8),
            first: 32,
            ascent: 7,
            underline: (1, 1),
            glyphs: BTreeMap::from([('!', entry)]),
        });
        let sheet = DecodedSheet { meta, dark: dark.clone(), light: light.clone() };
        let ink = glyph_ink_from_sheets(&sheet, &entry, [100, 150, 200]);
        assert_eq!(ink, Some([1, 1, 5, 7]));
    }

    #[test]
    fn parse_sheet_meta_reads_metrics_without_needing_pngs() {
        let dir = std::env::temp_dir().join(format!("civ3r-font-meta-only-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let stem = dir.join("TestFace-12");
        std::fs::write(
            stem.with_extension("toml"),
            r#"
coverage = "rgb"
cell = [16, 14]
first = 32
ascent = 11
underline = [2, 1]

[glyphs."65"]
left = -1
advance = 9
extent = 8
width = 10

[glyphs."32"]
left = 0
advance = 4
width = 0
"#,
        )
        .unwrap();
        // Deliberately write NO .png files: parse_sheet_meta must still succeed.
        let meta = parse_sheet_meta(stem, "TestFace-12".into()).unwrap();
        assert_eq!(meta.ascent, 11);
        assert_eq!(meta.underline, (2, 1));
        assert_eq!(meta.cell, (16, 14));
        let a = meta.glyphs.get(&'A').unwrap();
        assert_eq!((a.left, a.advance, a.extent, a.raw_width), (-1, 9, 8, 10));
        let space = meta.glyphs.get(&' ').unwrap();
        assert_eq!((space.left, space.advance, space.extent, space.raw_width), (0, 4, 4, 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fast_font_meta_parser_matches_toml_table_parser() {
        let canonical = r#"# Lucida Sans 12px weight 0: cell 12x15, 16 per row, from 32
cell = [12, 15]
first = 32
ascent = 12
underline = [2, 1]
coverage = "rgb"
[glyphs]
32 = { left = 0, advance = 4, width = 0 }
35 = { left = -1, advance = 8, extent = 7, width = 10 }
65 = { left = 0, advance = 8, width = 8 }
"#;
        let fast = parse_sheet_meta_fast(canonical, PathBuf::from("test"), "test".into()).unwrap();
        assert_eq!(fast.cell, (12, 15));
        assert_eq!(fast.first, 32);
        assert_eq!(fast.ascent, 12);
        assert_eq!(fast.underline, (2, 1));
        assert_eq!(fast.glyphs.len(), 3);
        let hash = fast.glyphs[&'#'];
        assert_eq!((hash.left, hash.advance, hash.extent, hash.raw_width), (-1, 8, 7, 10));
        let a = fast.glyphs[&'A'];
        assert_eq!((a.left, a.advance, a.extent, a.raw_width), (0, 8, 8, 8));
    }

    #[test]
    fn load_sheet_matches_individual_glyph_images_bit_for_bit() {
        let install = std::env::var("CIV3_INSTALL").unwrap_or_default();
        let files = GameFiles::complete(&install);
        let style = FontStyle { face: "Lucida Sans".into(), height: 12, weight: 0, italic: false };
        let color = [248, 224, 192];
        let Ok(full) = load(&files, &style, color) else { return };
        let metrics = load_metrics(&files, &style).unwrap();
        let sheet = load_sheet(&files, &style, color).unwrap();
        assert_eq!((sheet.width, sheet.height), metrics.sheet_size);
        assert_eq!(metrics.ascent, full.ascent);
        assert_eq!(metrics.underline, full.underline);
        for (&ch, glyph) in &full.glyphs {
            let gm = &metrics.glyphs[&ch];
            assert_eq!((gm.left, gm.advance, gm.extent, gm.width, gm.height), (glyph.left, glyph.advance, glyph.extent, glyph.image.width, glyph.image.height));
            for y in 0..gm.height {
                for x in 0..gm.width {
                    assert_eq!(sheet.get(gm.sheet_x + x, gm.sheet_y + y), glyph.image.get(x, y), "glyph {ch:?} ({x},{y})");
                }
            }
        }
    }
}
