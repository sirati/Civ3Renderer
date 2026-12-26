//! `render_desc::ImageLoader` for Civilization III art.
//!
//! Image options understood (all optional):
//!
//! * `transparent = [254, 255]` palette indices drawn transparent
//!   (default: both, Civ III's green and magenta keys).
//! * `alpha = { 1 = 128, 2 = 64 }` palette index → alpha, for translucent
//!   colours such as shadows.
//! * `rgba = { 248 = [0, 0, 0, 64] }` palette index → exact RGBA, bypassing
//!   the palette (translucent shadow ramps).
//! * `quantize = "rgb555"` reduce colours to 15 bits the way Civ III's
//!   renderer does (5 bits per channel, expanded as `(v << 3) | (v >> 2)`).
//! * `palette = "Art/Units/Palettes/ntp00.pcx"` substitute the palette of
//!   this PCX (whole, or `palette_range = [first, count]` of it), e.g. to
//!   recolour units to a civilisation's colours; `palette_map = { 247 = 66 }`
//!   also copies its entry 66 to entry 247; `palette2 = "..."` with
//!   `palette2_map = { 64 = 0 }` copies entries of a second palette.
//! Indexed frames (`render_desc::ImageLoader::indexed`): PCX and FLC sources
//! as their palette indices, each index's colour as `load` draws it (all of
//! the above options but `alpha_image`, whose alpha is per pixel: such
//! images are loaded in colour).
//!
//! Palettes (`render_desc::ImageLoader::palette`): a PCX or FLC file's
//! palette, its colours reduced as `quantize` says.
//!
//! * `alpha_image = "Art/mask.pcx"` alpha per pixel from another PCX (repeated
//!   if smaller), whose palette indices are inverted weights (alpha = 255 −
//!   index), as the game's button masks are; `alpha_offset = [dx, dy]`: image
//!   pixel (x, y) takes the mask's (x + dx, y + dy).
//!
//! * `frames = [3, 25]` (FLC) only these frames are made; the others are
//!   1×1 and transparent, so that the frames keep their numbers (an
//!   animation of which only some frames are drawn).
//!
//! PCX sources yield one image, FLC sources one image per frame.
//!
//! Font files (`render_desc::Description::fonts`, e.g. `LSANS.TTF`) are found in the game's
//! folders or the folder above them.
//!
//! `font:<face>/<height>/<r>,<g>,<b>[/<weight>/<italic>]` sources are the game's text glyphs
//! (see `fonts`), one image per character of `fonts::charset()`, in order.
//!
//! `system-cursor:<IDC>/<size>` sources are a system pointer the game asks
//! the system for, e.g. `system-cursor:32514/32` its wait cursor (`IDC_WAIT`)
//! at 32 pixels, from the system's `user32.dll` (see `syscursor`): one
//! image, `size`×`size` (drawn from its top-left); clear where the system
//! has no such cursor (real Windows keeps its cursors in files instead).
//! With `rotations = <n>`: `n` images instead, the cursor turned clockwise
//! in `n` equal steps (see `rotate`), each a square of its diagonal.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use render_desc::ImageLoader;
use tile_render::RgbaImage;

use crate::{GameFiles, Palette, flc, pcx};

/// Maximum decoded PCX pixel memory kept per [`Civ3Loader`].
const MAX_PCX_CACHE_BYTES: usize = 64 * 1024 * 1024;
/// Maximum number of decoded PCX images kept per [`Civ3Loader`].
const MAX_PCX_CACHE_ENTRIES: usize = 512;
/// Maximum number of 769-byte PCX palettes kept per [`Civ3Loader`].
const MAX_PALETTE_CACHE_ENTRIES: usize = 512;

struct CachedPcxEntry {
    pixels: Arc<tile_render::IndexImage>,
    palette: Palette,
}

struct CachedPcx {
    entry: Arc<CachedPcxEntry>,
    bytes: usize,
    last_used: AtomicU64,
}

#[derive(Default)]
struct PcxCache {
    entries: HashMap<PathBuf, CachedPcx>,
    total_bytes: usize,
}

impl PcxCache {
    fn get(&self, path: &PathBuf, tick: u64) -> Option<Arc<CachedPcxEntry>> {
        let entry = self.entries.get(path)?;
        entry.last_used.store(tick, Ordering::Relaxed);
        Some(Arc::clone(&entry.entry))
    }

    fn insert(&mut self, path: PathBuf, entry: Arc<CachedPcxEntry>, tick: u64) {
        if let Some(old) = self.entries.remove(&path) {
            self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
        }
        let bytes = entry.pixels.pixels.len().saturating_add(768);
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.entries.insert(path.clone(), CachedPcx { entry, bytes, last_used: AtomicU64::new(tick) });
        while self.entries.len() > 1
            && (self.total_bytes > MAX_PCX_CACHE_BYTES || self.entries.len() > MAX_PCX_CACHE_ENTRIES)
        {
            let Some(victim) = self
                .entries
                .iter()
                .filter(|(k, _)| *k != &path)
                .min_by_key(|(_, v)| v.last_used.load(Ordering::Relaxed))
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(old) = self.entries.remove(&victim) {
                self.total_bytes = self.total_bytes.saturating_sub(old.bytes);
            }
        }
    }
}

pub struct Civ3Loader {
    pub files: GameFiles,
    pcx_cache: RwLock<PcxCache>,
    pcx_stripes: Box<[RwLock<()>; 64]>,
    palette_cache: RwLock<HashMap<PathBuf, Arc<Palette>>>,
    lru_tick: AtomicU64,
}

impl Civ3Loader {
    pub fn new(files: GameFiles) -> Self {
        Self {
            files,
            pcx_cache: RwLock::new(PcxCache::default()),
            pcx_stripes: Box::new(std::array::from_fn(|_| RwLock::new(()))),
            palette_cache: RwLock::new(HashMap::new()),
            lru_tick: AtomicU64::new(1),
        }
    }

    fn next_tick(&self) -> u64 {
        self.lru_tick.fetch_add(1, Ordering::Relaxed)
    }

    fn pcx_stripe(&self, path: &std::path::Path) -> usize {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        path.hash(&mut h);
        (h.finish() as usize) & 63
    }

    fn cached_pcx(&self, source: &str) -> Result<Arc<CachedPcxEntry>, String> {
        let path = self.files.resolve(source).map_err(|e| e.to_string())?;
        let tick = self.next_tick();
        if let Some(hit) = self.pcx_cache.read().unwrap_or_else(|e| e.into_inner()).get(&path, tick) {
            return Ok(hit);
        }
        let _stripe = self.pcx_stripes[self.pcx_stripe(&path)]
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = self.pcx_cache.read().unwrap_or_else(|e| e.into_inner()).get(&path, tick) {
            return Ok(hit);
        }
        let bytes = crate::files::read_file(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let decoded = pcx::decode(&bytes).map_err(|e| format!("{source}: {e}"))?;
        let entry = Arc::new(CachedPcxEntry {
            pixels: Arc::new(tile_render::IndexImage {
                width: decoded.width,
                height: decoded.height,
                pixels: decoded.pixels,
            }),
            palette: decoded.palette,
        });
        self.pcx_cache
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(path, Arc::clone(&entry), tick);
        Ok(entry)
    }

    fn cached_pcx_palette(&self, source: &str) -> Result<Arc<Palette>, String> {
        let path = self.files.resolve(source).map_err(|e| e.to_string())?;
        if let Some(hit) = self.palette_cache.read().unwrap_or_else(|e| e.into_inner()).get(&path) {
            return Ok(Arc::clone(hit));
        }
        // If this PCX was already fully decoded, reuse its palette without I/O.
        let tick = self.next_tick();
        let from_pcx = self
            .pcx_cache
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&path, tick)
            .map(|img| Arc::new(img.palette.clone()));
        let palette = match from_pcx {
            Some(pal) => pal,
            None => {
                let mut file = std::fs::File::open(&path).map_err(|e| format!("{source}: {e}"))?;
                Arc::new(pcx::read_palette_reader(&mut file).map_err(|e| format!("{source}: {e}"))?)
            }
        };
        let mut guard = self.palette_cache.write().unwrap_or_else(|e| e.into_inner());
        if guard.len() >= MAX_PALETTE_CACHE_ENTRIES && !guard.contains_key(&path) {
            if let Some(first) = guard.keys().next().cloned() {
                guard.remove(&first);
            }
        }
        guard.insert(path, Arc::clone(&palette));
        Ok(palette)
    }

    fn options_rgba(&self, options: &toml::Table) -> Result<[Option<[u8; 4]>; 256], String> {
        let mut explicit = rgba_table(options)?;
        let Some(value) = options.get("palette_alpha") else { return Ok(explicit) };
        let table = value.as_table().ok_or("palette_alpha must be a table")?;
        let source = table.get("source").and_then(|v| v.as_str()).ok_or("palette_alpha.source is required")?;
        let first = table.get("first").ok_or("palette_alpha.first is required").and_then(|v| int(v).map_err(|_| "invalid palette_alpha.first"))?;
        let count = table.get("count").ok_or("palette_alpha.count is required").and_then(|v| int(v).map_err(|_| "invalid palette_alpha.count"))?;
        if first >= 256 || count == 0 || count > 256 - first { return Err("palette_alpha range is outside palette".into()); }
        let skip = table.get("skip").and_then(|v| v.as_array()).filter(|v| v.len() == 3).ok_or("palette_alpha.skip must be RGB")?;
        let byte = |v| u8::try_from(int(v)?).map_err(|_| "palette_alpha.skip channel is outside byte range".to_string());
        let skip = [byte(&skip[0])?, byte(&skip[1])?, byte(&skip[2])?];
        let palette = self.cached_pcx_palette(source)?;
        for (dst, value) in palette_alpha_colors(&palette, first, count, skip).into_iter().enumerate() {
            if let Some(value) = value {
                if explicit[dst].is_some() { return Err("palette_alpha overlaps an explicit rgba override".into()); }
                explicit[dst] = Some(value);
            }
        }
        Ok(explicit)
    }

    fn options_palette(&self, options: &toml::Table, base: &Palette) -> Result<Palette, String> {
        let Some(path) = options.get("palette").and_then(|v| v.as_str()) else { return Ok(base.clone()) };
        let other = self.cached_pcx_palette(path)?;
        let (first, count) = match options.get("palette_range").and_then(|v| v.as_array()) {
            Some(r) if r.len() == 2 => (int(&r[0])?, int(&r[1])?),
            _ => (0, 256),
        };
        let mut out = base.clone();
        for i in first..(first + count).min(256) {
            out.0[i] = other.0[i];
        }
        map_entries(&mut out, &other, options.get("palette_map"))?;
        if let Some(path) = options.get("palette2").and_then(|v| v.as_str()) {
            let second = self.cached_pcx_palette(path)?;
            map_entries(&mut out, &second, options.get("palette2_map"))?;
        }
        Ok(out)
    }
}

/// Raw palette channels and the original entry number. No RGB555 or alpha
/// quantization is allowed here; the destination-dependent GPU mode does it.
fn palette_alpha_colors(palette: &Palette, first: usize, count: usize, skip: [u8; 3]) -> [Option<[u8; 4]>; 256] {
    let mut out = [None; 256];
    for (j, (index, c)) in palette.0.iter().enumerate().filter(|(_, c)| [c.0, c.1, c.2] != skip).take(count).enumerate() {
        out[first + j] = Some([c.0, c.1, c.2, index as u8]);
    }
    out
}

/// Copies entries of `from` into `out` per a `{ dst = src }` table.
fn map_entries(out: &mut Palette, from: &Palette, map: Option<&toml::Value>) -> Result<(), String> {
    let Some(map) = map.and_then(|v| v.as_table()) else { return Ok(()) };
    for (dst, src) in map {
        let dst: usize = dst.parse().map_err(|_| format!("palette map key {dst:?} is not an index"))?;
        out.0[dst.min(255)] = from.0[int(src)?.min(255)];
    }
    Ok(())
}

fn signed(v: &toml::Value) -> Result<i64, String> {
    v.as_integer().ok_or_else(|| format!("expected an integer, got {v}"))
}

/// Apply the recorded source-image edits before any crop or palette rule.
/// This edits decoded art inputs, never a game drawing or a UI canvas.
fn index_changes(pixels:&mut [u8],width:u32,height:u32,options:&toml::Table)->Result<(),String> {
    let Some(changes)=options.get("index_changes") else {return Ok(())};
    let changes=changes.as_array().ok_or("index_changes must be an array")?;
    for change in changes {
        let c=change.as_table().ok_or("index change must be a table")?;
        let rect=c.get("rect").and_then(|r|r.as_array()).filter(|r|r.len()==4).ok_or("index change rect must have four coordinates")?;
        let rect=rect.iter().map(signed).collect::<Result<Vec<_>,_>>()?;
        let byte=|name:&str|c.get(name).ok_or_else(||format!("missing {name}")).and_then(|v|u8::try_from(int(v)?).map_err(|_|format!("invalid {name}")));
        let (from,to)=(byte("from")?,byte("to")?);
        for y in rect[1].max(0)..rect[3].min(i64::from(height)) {
            for x in rect[0].max(0)..rect[2].min(i64::from(width)) {
                let p=&mut pixels[(y*i64::from(width)+x) as usize];
                if *p==from {*p=to;}
            }
        }
    }
    Ok(())
}

fn int(v: &toml::Value) -> Result<usize, String> {
    v.as_integer().and_then(|i| usize::try_from(i).ok()).ok_or_else(|| format!("expected an index, got {v}"))
}

/// The frames an FLC source makes (`frames`), if not all.
fn only_frames(options: &toml::Table) -> Result<Option<Vec<usize>>, String> {
    let Some(list) = options.get("frames") else { return Ok(None) };
    let list = list.as_array().ok_or("frames: expected a list")?;
    Ok(Some(list.iter().map(int).collect::<Result<_, _>>()?))
}

/// Alpha per palette index from the options.
fn alpha_table(options: &toml::Table) -> Result<[u8; 256], String> {
    let mut alpha = [255u8; 256];
    let transparent = match options.get("transparent").and_then(|v| v.as_array()) {
        Some(list) => list.iter().map(int).collect::<Result<Vec<_>, _>>()?,
        None => vec![254, 255],
    };
    for i in transparent {
        alpha[i.min(255)] = 0;
    }
    if let Some(table) = options.get("alpha").and_then(|v| v.as_table()) {
        for (k, v) in table {
            let i: usize = k.parse().map_err(|_| format!("alpha key {k:?} is not an index"))?;
            alpha[i.min(255)] = int(v)?.min(255) as u8;
        }
    }
    // `opacity = 0..255`: every index that much more transparent (e.g. a
    // ghost of a sprite).
    if let Some(v) = options.get("opacity") {
        let o = int(v)?.min(255) as u32;
        for a in &mut alpha {
            *a = (*a as u32 * o / 255) as u8;
        }
    }
    Ok(alpha)
}

pub fn to_rgba(width: u32, height: u32, pixels: &[u8], palette: &Palette, alpha: &[u8; 256]) -> RgbaImage {
    to_rgba_with(width, height, pixels, palette, alpha, &[None; 256], |v| v)
}

/// 8-bit channel through 5 bits and back, as a 15-bit framebuffer stores it.
pub fn rgb555(v: u8) -> u8 {
    let v5 = v >> 3;
    (v5 << 3) | (v5 >> 2)
}

/// The colour reduction `quantize` asks for.
fn quantizer(options: &toml::Table) -> Result<fn(u8) -> u8, String> {
    match options.get("quantize").and_then(|v| v.as_str()) {
        None => Ok(|v| v),
        Some("rgb555") => Ok(rgb555),
        Some(other) => Err(format!("unknown quantize mode {other:?}")),
    }
}

/// Explicit RGBA per palette index from the options.
fn rgba_table(options: &toml::Table) -> Result<[Option<[u8; 4]>; 256], String> {
    let mut out = [None; 256];
    if let Some(table) = options.get("rgba").and_then(|v| v.as_table()) {
        for (k, v) in table {
            let i: usize = k.parse().map_err(|_| format!("rgba key {k:?} is not an index"))?;
            let c = v.as_array().filter(|a| a.len() == 4).ok_or_else(|| format!("rgba.{k} must be [r, g, b, a]"))?;
            let mut px = [0u8; 4];
            for (slot, val) in px.iter_mut().zip(c) {
                *slot = int(val)?.min(255) as u8;
            }
            out[i.min(255)] = Some(px);
        }
    }
    Ok(out)
}

fn to_rgba_with(
    width: u32,
    height: u32,
    pixels: &[u8],
    palette: &Palette,
    alpha: &[u8; 256],
    explicit: &[Option<[u8; 4]>; 256],
    q: impl Fn(u8) -> u8,
) -> RgbaImage {
    let mut lut = [[0u8; 4]; 256];
    for i in 0..256 {
        lut[i] = if let Some(px) = explicit[i] {
            px
        } else {
            let a = alpha[i];
            if a == 0 {
                [0, 0, 0, 0]
            } else {
                let c = palette.get(i as u8);
                [q(c.0), q(c.1), q(c.2), a]
            }
        };
    }
    let count = (width as usize).saturating_mul(height as usize);
    let mut out = Vec::with_capacity(count);
    for &idx in &pixels[..count] {
        out.push(lut[idx as usize]);
    }
    RgbaImage { width, height, pixels: out }
}

/// The colour `to_rgba_with` draws each palette index in.
fn index_colors(palette: &Palette, alpha: &[u8; 256], explicit: &[Option<[u8; 4]>; 256], q: impl Fn(u8) -> u8) -> Vec<[u8; 4]> {
    (0..256)
        .map(|i| {
            if let Some(px) = explicit[i] {
                return px;
            }
            if alpha[i] == 0 {
                return [0, 0, 0, 0];
            }
            let c = palette.get(i as u8);
            [q(c.0), q(c.1), q(c.2), alpha[i]]
        })
        .collect()
}

/// The font of a `font:` source: `<face>/<height>/<r>,<g>,<b>[/<weight>/<italic 0|1>[/on=<r>,<g>,<b>]]`.
/// With `on=`, the glyphs drawn onto that colour, opaque where the result
/// (in 15 bits) differs from it, transparent where not (see
/// [`on_backdrop`]).
pub fn font_of(files: &GameFiles, spec: &str) -> Result<crate::fonts::GlyphFont, String> {
    let (style, rgb, backdrop) = font_spec(spec)?;
    let mut font = crate::fonts::load(files, &style, rgb)?;
    if let Some(key) = backdrop {
        for g in font.glyphs.values_mut() {
            g.image = on_backdrop(&g.image, rgb, key);
        }
    }
    Ok(font)
}

/// The single-frame sheet image of a `font-sheet:` source.
pub fn font_sheet_of(files: &GameFiles, spec: &str) -> Result<RgbaImage, String> {
    let (style, rgb, backdrop) = font_spec(spec)?;
    let mut sheet = crate::fonts::load_sheet(files, &style, rgb)?;
    if let Some(key) = backdrop {
        sheet = on_backdrop(&sheet, rgb, key);
    }
    Ok(sheet)
}

/// Glyph coverage `image` (per colour channel, see `gdi_text::paint`) of
/// text in `color` blended onto `key` as the game's 15-bit canvases keep it,
/// opaque where that differs from `key`: what a canvas cleared to its colour
/// key shows of text drawn on it, put on the screen keyed.
pub fn on_backdrop(image: &RgbaImage, color: [u8; 3], key: [u8; 3]) -> RgbaImage {
    let five = |v: u32| (v >> 3) as u8;
    let key5 = key.map(|k| five(k as u32));
    let pixels = image
        .pixels
        .iter()
        .map(|&p| {
            if p == [0; 4] {
                return [0; 4];
            }
            let mixed: [u8; 3] = std::array::from_fn(|i| five((key[i] as u32 * (255 - p[i] as u32) + color[i] as u32 * p[i] as u32) / 255));
            if mixed == key5 {
                [0; 4]
            } else {
                let [r, g, b] = mixed.map(|v| (v << 3) | (v >> 2));
                [r, g, b, 255]
            }
        })
        .collect();
    RgbaImage { width: image.width, height: image.height, pixels }
}

/// The style, colour and backdrop a `font:` source names.
/// `<IDC>/<size>` of a `system-cursor:` source.
fn system_cursor_spec(spec: &str) -> Result<(u32, u32), String> {
    let err = || format!("system-cursor:{spec}: want <IDC>/<size>");
    let (id, size) = spec.split_once('/').ok_or_else(err)?;
    let size: u32 = size.parse().map_err(|_| err())?;
    if size == 0 || size > 256 {
        return Err(err());
    }
    Ok((id.parse().map_err(|_| err())?, size))
}

/// An image's `rotations = <n>` (1 to 360), if it has one.
fn rotations(options: &toml::Table) -> Result<Option<u32>, String> {
    let Some(value) = options.get("rotations") else { return Ok(None) };
    match value.as_integer() {
        Some(n @ 1..=360) => Ok(Some(n as u32)),
        _ => Err(format!("rotations: expected 1 to 360, not {value}")),
    }
}

/// A `system-cursor:` source's image: the cursor at the top-left of a
/// `size`×`size` image (cut if larger); clear (logged) where the system has
/// none.
fn system_cursor(files: &GameFiles, spec: &str) -> Result<RgbaImage, String> {
    let (id, size) = system_cursor_spec(spec)?;
    let found = crate::syscursor::find(&crate::syscursor::user32_candidates(files.roots()), id, size);
    let c = found.unwrap_or_else(|e| {
        log::warn!("{e}: left clear");
        render_errors::report(render_errors::Kind::MissingSprite, "a system cursor image, left clear", format_args!("{e}"));
        crate::syscursor::CursorImage { width: 0, height: 0, rgba: Vec::new(), hotspot: (0, 0) }
    });
    Ok(centred(&c, size))
}

/// Cursor `c`'s visible pixels centred in a `size`×`size` image (cut if
/// larger), so that turning the image turns the cursor in place: Wine's
/// hourglass is already centred in its cell, Windows' sits at the top left
/// of its own.
fn centred(c: &crate::syscursor::CursorImage, size: u32) -> RgbaImage {
    let alpha = |x: u32, y: u32| c.rgba[((y * c.width + x) * 4 + 3) as usize];
    let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
    for y in 0..c.height {
        for x in (0..c.width).filter(|&x| alpha(x, y) != 0) {
            (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
        }
    }
    let shift = |lo: u32, hi: u32| if lo >= hi { 0 } else { (size as i64 - (hi - lo) as i64).div_euclid(2) - lo as i64 };
    let (dx, dy) = (shift(x0, x1), shift(y0, y1));
    RgbaImage::from_fn(size, size, |x, y| {
        let (sx, sy) = (x as i64 - dx, y as i64 - dy);
        if (0..c.width as i64).contains(&sx) && (0..c.height as i64).contains(&sy) {
            let i = ((sy as u32 * c.width + sx as u32) * 4) as usize;
            [c.rgba[i], c.rgba[i + 1], c.rgba[i + 2], c.rgba[i + 3]]
        } else {
            [0; 4]
        }
    })
}

fn font_spec(spec: &str) -> Result<(crate::fonts::FontStyle, [u8; 3], Option<[u8; 3]>), String> {
    let err = || format!("font source {spec:?}: expected <face>/<height>/<r>,<g>,<b>[/<weight>/<italic>[/on=<r>,<g>,<b>]]");
    let rgb_of = |s: &str| -> Result<[u8; 3], String> {
        let rgb: Vec<u8> = s.split(',').map(|v| v.trim().parse().map_err(|_| err())).collect::<Result<_, _>>()?;
        <[u8; 3]>::try_from(rgb).map_err(|_| err())
    };
    let mut parts = spec.split('/');
    let (face, height, color) = (parts.next().ok_or_else(err)?, parts.next().ok_or_else(err)?, parts.next().ok_or_else(err)?);
    let height: i32 = height.parse().map_err(|_| err())?;
    let weight: i32 = parts.next().map_or(Ok(0), |w| w.parse().map_err(|_| err()))?;
    let italic = parts.next().is_some_and(|i| i == "1");
    let backdrop = parts.next().map(|p| p.strip_prefix("on=").ok_or_else(err).and_then(rgb_of)).transpose()?;
    Ok((crate::fonts::FontStyle { face: face.to_owned(), height, weight, italic }, rgb_of(color)?, backdrop))
}

impl ImageLoader for Civ3Loader {
    /// From the files' headers (FLC: and their chunks'), and font sheets'
    /// metrics: no pixels are made.
    fn sizes(&self, source: &str, options: &toml::Table) -> Result<Vec<(u32, u32)>, String> {
        if let Some(spec) = source.strip_prefix("system-cursor:") {
            let (_, size) = system_cursor_spec(spec)?;
            return Ok(match rotations(options)? {
                Some(n) => vec![(crate::rotate::frame_side(size), crate::rotate::frame_side(size)); n as usize],
                None => vec![(size, size)],
            });
        }
        if let Some(spec) = source.strip_prefix("font-sheet:") {
            let metrics = crate::fonts::load_metrics(&self.files, &font_spec(spec)?.0)?;
            return Ok(vec![metrics.sheet_size]);
        }
        if let Some(spec) = source.strip_prefix("font:") {
            let sizes = crate::fonts::glyph_sizes(&self.files, &font_spec(spec)?.0)?;
            return Ok(crate::fonts::charset().map(|c| sizes.get(&c).copied().unwrap_or((1, 1))).collect());
        }
        let lower = source.to_lowercase();
        if lower.ends_with(".pcx") {
            let path = self.files.resolve(source).map_err(|e| e.to_string())?;
            let tick = self.next_tick();
            if let Some(hit) = self.pcx_cache.read().unwrap_or_else(|e| e.into_inner()).get(&path, tick) {
                return Ok(vec![(hit.pixels.width, hit.pixels.height)]);
            }
            let mut file = std::fs::File::open(&path).map_err(|e| format!("{source}: {e}"))?;
            let mut header = [0u8; 128];
            std::io::Read::read_exact(&mut file, &mut header).map_err(|e| format!("{source}: {e}"))?;
            Ok(vec![pcx::dimensions(&header).map_err(|e| format!("{source}: {e}"))?])
        } else if lower.ends_with(".flc") || lower.ends_with(".fli") {
            let (w, h, n) = match crate::source_cache::peek_dimensions(&self.files, source) {
                Some(dims) => dims,
                None => {
                    let path = self.files.resolve(source).map_err(|e| e.to_string())?;
                    flc::dimensions_file(&path).map_err(|e| format!("{source}: {e}"))?
                }
            };
            let only = only_frames(options)?;
            Ok((0..n).map(|i| if only.as_ref().is_some_and(|o| !o.contains(&i)) { (1, 1) } else { (w, h) }).collect())
        } else {
            Err(format!("{source}: unknown image format"))
        }
    }

    /// A font file of the game's folders, or of the folder above them (the
    /// game installs its LSANS.TTF from its own folder, next to the
    /// expansions').
    fn font(&self, source: &str) -> Result<Vec<u8>, String> {
        let path = self.files.resolve(source).or_else(|_| self.files.resolve(&format!("../{source}"))).map_err(|e| e.to_string())?;
        crate::files::read_file(&path).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// The files `source` and the files its options name (palettes, masks)
    /// resolve to among the game's folders now (a scenario's own art
    /// instead of the game's).
    fn identity(&self, source: &str, options: &toml::Table) -> String {
        let resolved = |rel: &str| self.files.resolve(rel).map_or_else(|_| rel.to_owned(), |p| p.to_string_lossy().into_owned());
        let mut out = if source.starts_with("font:") || source.starts_with("font-sheet:") { source.to_owned() } else { resolved(source) };
        for key in ["palette", "palette2", "alpha_image"] {
            if let Some(path) = options.get(key).and_then(|v| v.as_str()) {
                out.push('|');
                out.push_str(&resolved(path));
            }
        }
        if let Some(source) = options.get("palette_alpha").and_then(|v| v.as_table()).and_then(|v| v.get("source")).and_then(|v| v.as_str()) {
            out.push('|');
            out.push_str(&resolved(source));
        }
        // (Other frames made, other sheets.)
        if let Some(frames) = options.get("frames") {
            out.push_str(&format!("|frames={frames}"));
        }
        out
    }

    fn indexed(&self, source: &str, options: &toml::Table) -> Result<Option<Vec<render_desc::IndexedFrame>>, String> {
        Ok(self.indexed_shared(source, options)?.map(|frames| {
            frames
                .into_iter()
                .map(|f| render_desc::IndexedFrame {
                    pixels: (*f.pixels).clone(),
                    palette: f.palette,
                })
                .collect()
        }))
    }

    fn indexed_shared(&self, source: &str, options: &toml::Table) -> Result<Option<Vec<render_desc::SharedIndexedFrame>>, String> {
        let lower = source.to_lowercase();
        let is_flc = lower.ends_with(".flc") || lower.ends_with(".fli");
        // (Alpha per pixel from a mask is no palette's. Replaced indices are
        // other indices than the file's, which the sprites of this source
        // share whatever their options: the colour image then, of its own.)
        if source.starts_with("font:") || source.starts_with("font-sheet:") || options.contains_key("alpha_image") || options.contains_key("index_changes") || !(lower.ends_with(".pcx") || is_flc) {
            return Ok(None);
        }
        let alpha = alpha_table(options)?;
        let explicit = self.options_rgba(options)?;
        let q = quantizer(options)?;
        if is_flc {
            let anim = crate::source_cache::animation_indexed_from_file(&self.files, source)?;
            let only = only_frames(options)?;
            let blank_pixels = Arc::new(tile_render::IndexImage { width: 1, height: 1, pixels: vec![0] });
            let blank_pal = vec![[0; 4]; 256];
            let mut out = Vec::with_capacity(anim.frames.len());
            let mut prev_pal: Option<(&Palette, Vec<[u8; 4]>)> = None;
            for (i, (pixels, pal)) in anim.frames.iter().enumerate() {
                if only.as_ref().is_some_and(|o| !o.contains(&i)) {
                    out.push(render_desc::SharedIndexedFrame {
                        pixels: Arc::clone(&blank_pixels),
                        palette: blank_pal.clone(),
                    });
                    continue;
                }
                let colors = if let Some((last_src, last_rgba)) = &prev_pal && **last_src == *pal {
                    last_rgba.clone()
                } else {
                    let computed = index_colors(&self.options_palette(options, pal)?, &alpha, &explicit, q);
                    prev_pal = Some((pal, computed.clone()));
                    computed
                };
                out.push(render_desc::SharedIndexedFrame {
                    pixels: Arc::clone(pixels),
                    palette: colors,
                });
            }
            Ok(Some(out))
        } else {
            let img = self.cached_pcx(source)?;
            let colors = index_colors(&self.options_palette(options, &img.palette)?, &alpha, &explicit, q);
            Ok(Some(vec![render_desc::SharedIndexedFrame {
                pixels: Arc::clone(&img.pixels),
                palette: colors,
            }]))
        }
    }

    fn indexed_palettes(&self, source: &str, options: &toml::Table) -> Result<Option<Vec<Vec<[u8; 4]>>>, String> {
        let lower = source.to_lowercase();
        let is_flc = lower.ends_with(".flc") || lower.ends_with(".fli");
        if source.starts_with("font:") || source.starts_with("font-sheet:") || options.contains_key("alpha_image") || options.contains_key("index_changes") || !(lower.ends_with(".pcx") || is_flc) {
            return Ok(None);
        }
        let alpha = alpha_table(options)?;
        let explicit = self.options_rgba(options)?;
        let q = quantizer(options)?;
        if is_flc {
            let anim = crate::source_cache::animation_indexed_from_file(&self.files, source)?;
            let only = only_frames(options)?;
            let mut out = Vec::with_capacity(anim.frames.len());
            let mut prev_pal: Option<(&Palette, Vec<[u8; 4]>)> = None;
            for (i, (_, pal)) in anim.frames.iter().enumerate() {
                if only.as_ref().is_some_and(|o| !o.contains(&i)) {
                    out.push(vec![[0; 4]; 256]);
                } else if let Some((last_src, last_rgba)) = &prev_pal && **last_src == *pal {
                    out.push(last_rgba.clone());
                } else {
                    let computed = index_colors(&self.options_palette(options, pal)?, &alpha, &explicit, q);
                    prev_pal = Some((pal, computed.clone()));
                    out.push(computed);
                }
            }
            Ok(Some(out))
        } else {
            let base = self.cached_pcx_palette(source)?;
            let pal = index_colors(&self.options_palette(options, &base)?, &alpha, &explicit, q);
            Ok(Some(vec![pal]))
        }
    }

    fn palette(&self, source: &str, options: &toml::Table) -> Result<Vec<[u8; 4]>, String> {
        let q = quantizer(options)?;
        let lower = source.to_lowercase();
        let palette = if lower.ends_with(".pcx") {
            (*self.cached_pcx_palette(source)?).clone()
        } else if lower.ends_with(".flc") || lower.ends_with(".fli") {
            let anim = crate::source_cache::animation_indexed_from_file(&self.files, source)?;
            anim.frames.first().ok_or_else(|| format!("{source}: no frames"))?.1.clone()
        } else {
            return Err(format!("{source}: unknown palette format"));
        };
        crate::source_cache::palette(source, palette.clone());
        Ok(palette.0.iter().map(|c| [q(c.0), q(c.1), q(c.2), 255]).collect())
    }

    fn load(&self, source: &str, options: &toml::Table) -> Result<Vec<RgbaImage>, String> {
        if let Some(spec) = source.strip_prefix("system-cursor:") {
            let cursor = system_cursor(&self.files, spec)?;
            return Ok(match rotations(options)? {
                Some(n) => crate::rotate::turned(&cursor, n),
                None => vec![cursor],
            });
        }
        if let Some(spec) = source.strip_prefix("font-sheet:") {
            return Ok(vec![font_sheet_of(&self.files, spec)?]);
        }
        if let Some(spec) = source.strip_prefix("font:") {
            let font = font_of(&self.files, spec)?;
            return Ok(crate::fonts::charset().map(|c| font.glyphs.get(&c).map_or_else(|| RgbaImage::from_fn(1, 1, |_, _| [0; 4]), |g| g.image.clone())).collect());
        }
        let alpha = alpha_table(options)?;
        let explicit = self.options_rgba(options)?;
        let q = quantizer(options)?;
        let lower = source.to_lowercase();
        if lower.ends_with(".pcx") {
            let img = self.cached_pcx(source)?;
            let edited;
            let pixels: &[u8] = if options.contains_key("index_changes") {
                edited = {
                    let mut p = img.pixels.pixels.clone();
                    index_changes(&mut p, img.pixels.width, img.pixels.height, options)?;
                    p
                };
                &edited
            } else {
                &img.pixels.pixels
            };
            let palette = self.options_palette(options, &img.palette)?;
            let mut out = to_rgba_with(img.pixels.width, img.pixels.height, pixels, &palette, &alpha, &explicit, q);
            if let Some(mask) = options.get("alpha_image").and_then(|v| v.as_str()) {
                let m = self.cached_pcx(mask)?;
                let mw = m.pixels.width as usize;
                let mh = m.pixels.height as usize;
                if mw > 0 && mh > 0 {
                    let (dx, dy) = match options.get("alpha_offset").and_then(|v| v.as_array()) {
                        Some(o) if o.len() == 2 => (signed(&o[0])?, signed(&o[1])?),
                        _ => (0, 0),
                    };
                    let mx0 = dx.rem_euclid(mw as i64) as usize;
                    let w = out.width as usize;
                    for y in 0..out.height as usize {
                        let my = (y as i64 + dy).rem_euclid(mh as i64) as usize;
                        let mask_row = &m.pixels.pixels[my * mw..(my + 1) * mw];
                        let dst_row = &mut out.pixels[y * w..(y + 1) * w];
                        let mut mx = mx0;
                        for px in dst_row.iter_mut() {
                            // Transparent stays transparent.
                            px[3] = px[3].min(255 - mask_row[mx]);
                            mx += 1;
                            if mx == mw {
                                mx = 0;
                            }
                        }
                    }
                }
            }
            Ok(vec![out])
        } else if lower.ends_with(".flc") || lower.ends_with(".fli") {
            let anim = crate::source_cache::animation_indexed_from_file(&self.files, source)?;
            let only = only_frames(options)?;
            anim.frames
                .iter()
                .enumerate()
                .map(|(i, (pixels, pal))| {
                    if only.as_ref().is_some_and(|o| !o.contains(&i)) {
                        return Ok(RgbaImage::from_fn(1, 1, |_, _| [0; 4]));
                    }
                    Ok(to_rgba_with(anim.width, anim.height, &pixels.pixels, &self.options_palette(options, pal)?, &alpha, &explicit, q))
                })
                .collect()
        } else {
            Err(format!("{source}: unknown image format"))
        }
    }
}

fn is_generated_non_font_source(source: &str) -> bool {
    [
        "solid:",
        "rects:",
        "line:",
        "glyphs:",
        "arrow:",
        "gilded_arrow:",
        "hourglass:",
        "crosshair:",
        "system-cursor:",
    ]
    .iter()
    .any(|prefix| source.starts_with(prefix))
}

fn collect_image_files(
    img: &render_desc::ImageDesc,
    files: &GameFiles,
    resolved: &mut std::collections::BTreeSet<PathBuf>,
) -> bool {
    let mut push_rel = |rel: &str| {
        if is_generated_non_font_source(rel) {
            return;
        }
        if let Ok(path) = files.resolve(rel) {
            resolved.insert(path);
        }
    };
    if let Some(spec) = img.source.strip_prefix("font-sheet:").or_else(|| img.source.strip_prefix("font:")) {
        let Ok((style, _, _)) = font_spec(spec) else {
            return false;
        };
        let Some(sheet_files) = crate::fonts::font_sheet_files(&style) else {
            // Native GDI fonts depend on OS rendering rather than sheet files.
            return false;
        };
        resolved.extend(sheet_files);
        return true;
    }
    push_rel(&img.source);
    for key in ["palette", "palette2", "alpha_image"] {
        if let Some(rel) = img.options.get(key).and_then(|v| v.as_str()) {
            push_rel(rel);
        }
    }
    if let Some(rel) = img
        .options
        .get("palette_alpha")
        .and_then(|v| v.get("source"))
        .and_then(|v| v.as_str())
    {
        push_rel(rel);
    }
    true
}

/// Resolves every external asset, palette, mask, font sheet, and outline font
/// file referenced by `desc` for disk-cache invalidation stamping. Returns
/// `None` if the description relies on unstampable dynamic OS GDI fonts.
pub fn collect_description_files(
    desc: &render_desc::Description,
    files: &GameFiles,
) -> Option<Vec<PathBuf>> {
    let mut resolved = std::collections::BTreeSet::new();
    for img in desc.images.values() {
        if !collect_image_files(img, files, &mut resolved) {
            return None;
        }
    }
    for pal in desc.palettes.values() {
        if let Some(rel) = &pal.source {
            if !is_generated_non_font_source(rel) {
                if let Ok(path) = files.resolve(rel) {
                    resolved.insert(path);
                }
            }
        }
    }
    for font in desc.fonts.values() {
        if let Ok(path) = files
            .resolve(&font.source)
            .or_else(|_| files.resolve(&format!("../{}", font.source)))
        {
            resolved.insert(path);
        }
    }
    Some(resolved.into_iter().collect())
}

/// Resolves every external asset, palette, mask, font sheet, and outline font
/// file referenced by `addition` for incremental growth cache stamping.
/// Returns `None` if the addition relies on unstampable dynamic OS GDI fonts.
pub fn collect_addition_files(
    addition: &render_desc::Addition,
    files: &GameFiles,
) -> Option<Vec<PathBuf>> {
    let mut resolved = std::collections::BTreeSet::new();
    for img in addition.images.values() {
        if !collect_image_files(img, files, &mut resolved) {
            return None;
        }
    }
    for pal in addition.palettes.values() {
        if let Some(rel) = &pal.source {
            if !is_generated_non_font_source(rel) {
                if let Ok(path) = files.resolve(rel) {
                    resolved.insert(path);
                }
            }
        }
    }
    for font in addition.fonts.values() {
        if let Ok(path) = files
            .resolve(&font.source)
            .or_else(|_| files.resolve(&format!("../{}", font.source)))
        {
            resolved.insert(path);
        }
    }
    Some(resolved.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn palette_alpha_preserves_non_filler_order_rgb_bytes_and_original_index_weights() {
        let mut palette = Palette([crate::Rgb(0, 0, 255); 256]);
        palette.0[0] = crate::Rgb(3, 7, 11);
        palette.0[51] = crate::Rgb(150, 149, 151);
        palette.0[231] = crate::Rgb(50, 51, 52);
        let colors = palette_alpha_colors(&palette, 224, 16, [0, 0, 255]);
        assert_eq!(colors[224], Some([3, 7, 11, 0]));
        assert_eq!(colors[225], Some([150, 149, 151, 51]));
        assert_eq!(colors[226], Some([50, 51, 52, 231]));
        assert!(colors[227..].iter().all(Option::is_none));
        assert!(colors[..224].iter().all(Option::is_none));
        // Explicit palette channels bypass the generic RGB555 asset option.
        let img = to_rgba_with(1, 1, &[225], &palette, &[0; 256], &colors, |v| (v >> 3) << 3);
        assert_eq!(img.pixels, [[150, 149, 151, 51]]);
    }

    #[test]
    fn missing_palette_alpha_source_is_an_error_instead_of_transparent_fallback() {
        let loader = Civ3Loader::new(GameFiles::with_roots(Vec::new()));
        let options: toml::Table = toml::from_str("palette_alpha = { source = 'missing.pcx', first = 224, count = 16, skip = [0, 0, 255] }").unwrap();
        assert!(loader.options_rgba(&options).is_err());
    }

    #[test]
    fn opacity_scales_every_index_s_alpha() {
        let options: toml::Table = toml::from_str("opacity = 128\nalpha = { 7 = 100 }").unwrap();
        let alpha = alpha_table(&options).unwrap();
        assert_eq!((alpha[0], alpha[7], alpha[254], alpha[255]), (128, 50, 0, 0));
        assert_eq!(alpha_table(&toml::Table::new()).unwrap()[0], 255);
    }

    /// The sizes told without pixels are those of the loaded frames, for the
    /// game's own art (`CIV3_INSTALL`; skipped without an installation) and
    /// the glyph sheets (skipped without them).
    #[test]
    fn sizes_without_pixels_are_the_loaded_ones() {
        let install = std::env::var("CIV3_INSTALL").unwrap_or_default();
        if !std::path::Path::new(&install).is_dir() {
            return eprintln!("no Civ III install, skipped");
        }
        let loader = Civ3Loader::new(GameFiles::complete(&install));
        let none = toml::Table::new();
        let mut sources = vec!["Art/city screen/background.pcx", "Art/Animations/Disorder/CivilDisorder.flc", "Art/Units/Aegis Cruiser/AegisCruiserDefault.flc"];
        let font = "font:Lucida Sans/12/0,0,0/0/0";
        if crate::fonts::glyph_sizes(&loader.files, &crate::fonts::FontStyle { face: "Lucida Sans".into(), height: 12, weight: 0, italic: false }).is_ok() {
            sources.push(font);
        }
        for source in sources {
            let Ok(frames) = loader.load(source, &none) else { continue };
            let loaded: Vec<(u32, u32)> = frames.iter().map(|f| (f.width, f.height)).collect();
            assert_eq!(loader.sizes(source, &none).unwrap(), loaded, "{source}");
        }
        assert!(loader.sizes("Art/none.pcx", &none).is_err());
        // Only some frames of an animation: the others 1×1, in both.
        let source = "Art/Units/Aegis Cruiser/AegisCruiserDefault.flc";
        let only: toml::Table = toml::from_str("frames = [2]").unwrap();
        let frames = loader.load(source, &only).unwrap();
        let sizes: Vec<(u32, u32)> = frames.iter().map(|f| (f.width, f.height)).collect();
        assert_eq!(loader.sizes(source, &only).unwrap(), sizes);
        assert!(sizes[2].0 > 1 && sizes.iter().enumerate().all(|(i, &s)| i == 2 || s == (1, 1)));
    }

    #[test]
    fn civ3_loader_is_send_and_sync_and_indexed_palettes_match_indexed() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Civ3Loader>();

        let tmp = std::env::temp_dir().join(format!("civ3-loader-pal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let mut pal = Palette::default();
        pal.0[0] = crate::Rgb(10, 20, 30);
        pal.0[1] = crate::Rgb(200, 150, 100);
        pal.0[254] = crate::Rgb(0, 255, 0);
        pal.0[255] = crate::Rgb(255, 0, 255);
        let img = pcx::Indexed { width: 4, height: 2, pixels: vec![0, 1, 254, 255, 1, 0, 1, 0], palette: pal };
        std::fs::write(tmp.join("test.pcx"), pcx::encode(&img)).unwrap();

        let loader = Civ3Loader::new(GameFiles::with_roots(vec![tmp.clone()]));
        let opts: toml::Table = toml::from_str("transparent = [255]\nquantize = 'rgb555'").unwrap();
        // Call indexed_palettes BEFORE indexed to exercise the 769-byte palette-only path.
        let fast_pals = loader.indexed_palettes("test.pcx", &opts).unwrap().unwrap();
        let full_frames = loader.indexed("test.pcx", &opts).unwrap().unwrap();
        assert_eq!(fast_pals.len(), full_frames.len());
        assert_eq!(fast_pals[0], full_frames[0].palette);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn glyphs_on_the_key_keep_their_blended_edges_and_lose_the_rest() {
        // Black text on magenta (the colour key): full coverage black, a
        // half-covered edge pixel half magenta (green stays 0), a barely
        // covered one still the key in 15 bits, so transparent.
        let coverage = RgbaImage::from_fn(4, 1, |x, _| match x {
            0 => [255, 255, 255, 255],
            1 => [128, 128, 128, 128],
            2 => [3, 3, 3, 3],
            _ => [0; 4],
        });
        let out = on_backdrop(&coverage, [0, 0, 0], [255, 0, 255]);
        assert_eq!(out.get(0, 0), [0, 0, 0, 255]);
        assert_eq!(out.get(1, 0), [123, 0, 123, 255]);
        assert_eq!(out.get(2, 0), [0; 4]);
        assert_eq!(out.get(3, 0), [0; 4]);
        assert_eq!(font_spec("Lucida Sans/12/0,0,0/0/0/on=255,0,255").unwrap().2, Some([255, 0, 255]));
        assert_eq!(font_spec("Lucida Sans/12/0,0,0/0/0").unwrap().2, None);
    }
}

#[cfg(test)]
mod system_cursor_tests {
    use super::centred;
    use crate::syscursor::CursorImage;

    /// A `w`×`h` cursor opaque in `[x0, y0, x1, y1)`.
    fn block(w: u32, h: u32, [x0, y0, x1, y1]: [u32; 4]) -> CursorImage {
        let rgba = (0..w * h).flat_map(|i| {
            let (x, y) = (i % w, i / w);
            if (x0..x1).contains(&x) && (y0..y1).contains(&y) { [x as u8, y as u8, 0, 255] } else { [0; 4] }
        }).collect();
        CursorImage { width: w, height: h, rgba, hotspot: (0, 0) }
    }

    fn opaque_bounds(image: &tile_render::RgbaImage) -> [u32; 4] {
        let mut b = [u32::MAX, u32::MAX, 0, 0];
        for y in 0..image.height {
            for x in (0..image.width).filter(|&x| image.get(x, y)[3] != 0) {
                b = [b[0].min(x), b[1].min(y), b[2].max(x + 1), b[3].max(y + 1)];
            }
        }
        b
    }

    /// Windows' hourglass (13×22 at the top left of its 32×32 cell) turns
    /// in place like Wine's (13×23, already centred), which stays as it is.
    #[test]
    fn a_system_cursor_is_centred_in_its_image() {
        let windows = centred(&block(32, 32, [4, 0, 17, 22]), 32);
        assert_eq!(opaque_bounds(&windows), [9, 5, 22, 27]);
        assert_eq!(windows.get(9, 5), [4, 0, 0, 255], "pixels move whole");
        let wine = centred(&block(32, 32, [9, 4, 22, 27]), 32);
        assert_eq!(opaque_bounds(&wine), [9, 4, 22, 27]);
        // Larger than the image: cut about its middle; clear: clear.
        assert_eq!(opaque_bounds(&centred(&block(48, 48, [0, 0, 48, 48]), 32)), [0, 0, 32, 32]);
        assert_eq!(centred(&block(48, 48, [0, 0, 48, 48]), 32).get(0, 0), [8, 8, 0, 255]);
        let clear = centred(&block(32, 32, [0, 0, 0, 0]), 32);
        assert!((0..32).all(|y| (0..32).all(|x| clear.get(x, y) == [0; 4])));
        let none = centred(&CursorImage { width: 0, height: 0, rgba: vec![], hotspot: (0, 0) }, 32);
        assert_eq!((none.width, none.height, none.get(16, 16)), (32, 32, [0; 4]));
    }
}
