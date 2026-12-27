//! What the Civilization III viewer plugs into the generic viewer
//! (`tile_viewer::extension`): every host of the viewer (in the game's
//! process, natively under Wine, standalone) runs with these.

/// Application module: generic viewer shaders plus the selected glass effect.
pub const SHADERS: tile_render::Shaders = tile_render::Shaders::new(civ3_spirv::SPIRV, civ3_spirv::SPIRV_FALLBACK)
    .with_effect(glass::effect)
    .with_painter(civ3_spirv::PAINTER);

/// CPU oracle for the same application-selected renderer parts.
pub const ORACLE: tile_render::reference::Oracle<'static> = tile_render::reference::Oracle {
    effect: Some(&glass::ORACLE), painter: Some(&marker::PAINTER),
};

/// Initial `(rgba_pages, index_pages)` reserved on startup (`2 * 16 MiB + 12 * 4 MiB = 80 MiB`)
/// so early atlas growths do not trigger repeated `PageArray` resizes without
/// over-allocating hundreds of MiB of VRAM at launch.
pub const INITIAL_ATLAS_RESERVE: (u32, u32) = (2, 12);

/// Startup GPU transfer batch budget in bytes (48 MiB) so initial art uploads
/// complete in a single submission on hardware GPUs.
pub const STARTUP_TRANSFER_BUDGET: u64 = 48 << 20;

/// Incremental growth GPU transfer batch budget in bytes (4 MiB) so interactive
/// background preload and runtime growths upload smoothly without frame hitches.
pub const GROWTH_TRANSFER_BUDGET: u64 = 4 << 20;

/// Defaults for a viewer hosted by this application, including its effect.
pub fn config() -> tile_viewer::ViewerConfig {
    tile_viewer::ViewerConfig {
        shaders: SHADERS,
        default_settings: Some(default_settings()),
        pipeline_cache_path: pipeline_cache_path(),
        initial_atlas_reserve: INITIAL_ATLAS_RESERVE,
        startup_transfer_budget: STARTUP_TRANSFER_BUDGET,
        growth_transfer_budget: GROWTH_TRANSFER_BUDGET,
        ..Default::default()
    }
}

/// The extensions the viewer runs with.
pub fn extensions() -> tile_viewer::extension::Extensions {
    tile_viewer::extension::Extensions::default().with(crate::production_queue::viewer_extension)
}

/// Where the renderer's settings are kept: `$CIV3R_SETTINGS`, else
/// `civ3r/settings.toml` in the user's configuration folder
/// (`viewer_settings::Settings::default_path_for`).
pub fn settings_path() -> std::path::PathBuf {
    viewer_settings::Settings::default_path_for("civ3r", "CIV3R_SETTINGS")
}

/// Default settings for a fresh Civ3Renderer installation.
pub fn default_settings() -> viewer_settings::Settings {
    use viewer_settings::{
        accessibility::{Accessibility, RingColor},
        clean_map::{CleanMap, Mode as CleanMapMode, View as CleanMapView},
        Animation, BackgroundSampling, Display, FirstRun, Input, Layout, MapMovement, Place,
        Present, Resolution, Roles, ScreenPlace, Settings, Split, UnitButtons, Zoom, ZoomContent,
    };
    Settings {
        resolution: Resolution {
            pixel_scale: 1,
            base_ui_scale: 1.0,
            scale_menus: true,
            menu_scale_percent: 100.0,
            frame_scale: 1.0,
            world_scale: 1.0,
            background_sampling: BackgroundSampling::Interpolate,
            menu_base_ui_scale: None,
        },
        layout: Layout {
            split: Split::Standard,
            separator_width: 16,
            zoom_rounded: true,
            zoom_glass: true,
            glass_dividers: true,
            zoom_place: Place::Floating,
            zoom: Zoom::Off,
            zoom_content: ZoomContent::World,
            zoom_strip: 0.3,
            zoom_box_top: 0.01,
            zoom_box_drop: 0.1,
            zoom_mouse_above: 0.1,
            zoom_mouse_below: 0.2,
            zoom_magnification: 2.0,
            zoom_box_height: 0.0,
            zoom_box_block_pointer: false,
            menu_follows_pointer: true,
            screen_place: ScreenPlace {
                vertical: Place::LeftOrBottom,
                horizontal: Place::Floating,
            },
            smooth_world_movement: true,
            roles: Roles::Free,
            unit_buttons: UnitButtons::ActiveView,
        },
        input: Input {
            snap_updates_per_second: 5.0,
            snap_ghost_fps: 30.0,
            capture_sensitivity: 3.0,
            map_movement: MapMovement::EdgeScroll,
            smooth_menu_scrolling: true,
            snap_lists_to_items: true,
            alt_in_menus: false,
            record_alt_mode: false,
            capture_function_keys: true,
            media_keys_as_function_keys: true,
        },
        animation: Animation { combat_speed: 1.0 },
        display: Display {
            show_fps: true,
            fps_detailed: true,
            present: Present::Vsync,
            max_fps: 0,
            fps_limit: 60,
            cursor_size: 192,
            windowed: true,
        },
        clean_map: CleanMap {
            a: CleanMapView { mode: CleanMapMode::Inherit, hidden: 0 },
            b: CleanMapView { mode: CleanMapMode::Inherit, hidden: 0 },
            zoom: CleanMapView { mode: CleanMapMode::Custom, hidden: 0 },
        },
        accessibility: Accessibility {
            active_unit_arrow: false,
            arrow_bobbing: true,
            arrow_size: 1,
            unit_rings: false,
            war: RingColor { color: [255, 0, 0], invert: false },
            allied: RingColor { color: [0, 64, 255], invert: false },
            peace: RingColor { color: [64, 240, 96], invert: false },
            ring_width: 6,
            hud_size: 0,
            stack_count: false,
            stack_backdrop: true,
        },
        first_run: FirstRun::default(),
    }
}

/// Loads saved settings from `path`, or [`default_settings`] when the file
/// does not exist yet.
pub fn load_settings(path: &std::path::Path) -> Result<viewer_settings::Settings, viewer_settings::SettingsError> {
    viewer_settings::Settings::load_or(path, default_settings)
}

fn non_empty_os(val: Option<std::ffi::OsString>) -> Option<std::path::PathBuf> {
    val.filter(|v| !v.is_empty()).map(std::path::PathBuf::from)
}

/// Converts a Wine `Z:\...` or `\??\Z:\...` path into a Unix `/...` path when
/// running on non-Windows hosts, and strips `\??\` on Windows (Wine guest).
fn host_path_from_wine(raw: std::ffi::OsString, is_windows: bool) -> Option<std::path::PathBuf> {
    if raw.is_empty() {
        return None;
    }
    let s = raw.to_string_lossy();
    let trimmed = s.strip_prefix(r"\??\").or_else(|| s.strip_prefix(r"\\?\")).unwrap_or(&s);
    if trimmed.is_empty() {
        return None;
    }
    if !is_windows {
        if let Some(rest) = trimmed.strip_prefix("Z:").or_else(|| trimmed.strip_prefix("z:")) {
            let unix = rest.replace('\\', "/");
            if unix.starts_with('/') {
                return Some(std::path::PathBuf::from(unix));
            }
        }
    }
    Some(std::path::PathBuf::from(trimmed))
}

fn cache_root_with_wine(
    civ3r_cache_dir: Option<std::ffi::OsString>,
    xdg_cache_home: Option<std::ffi::OsString>,
    wine_home: Option<std::ffi::OsString>,
    local_appdata: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
    is_windows: bool,
) -> Option<std::path::PathBuf> {
    if let Some(dir) = civ3r_cache_dir.and_then(|v| host_path_from_wine(v, is_windows)) {
        return Some(dir);
    }
    if let Some(xdg) = xdg_cache_home.and_then(|v| host_path_from_wine(v, is_windows)) {
        return Some(xdg.join("civ3r"));
    }
    // Under Wine, `WINEHOMEDIR` points to the Unix host home (`\??\Z:\Users\...`),
    // allowing the 32-bit Wine bridge and native viewer to share one atlas-cache.
    if let Some(wh) = wine_home.and_then(|v| host_path_from_wine(v, is_windows)) {
        return Some(wh.join(".cache").join("civ3r"));
    }
    if let Some(local) = non_empty_os(local_appdata) {
        return Some(local.join("civ3r"));
    }
    non_empty_os(home).map(|h| h.join(".cache").join("civ3r"))
}

#[cfg_attr(not(test), allow(dead_code))]
fn cache_root_from(
    civ3r_cache_dir: Option<std::ffi::OsString>,
    xdg_cache_home: Option<std::ffi::OsString>,
    local_appdata: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
) -> Option<std::path::PathBuf> {
    cache_root_with_wine(civ3r_cache_dir, xdg_cache_home, None, local_appdata, home, cfg!(windows))
}

fn cache_root() -> Option<std::path::PathBuf> {
    cache_root_with_wine(
        std::env::var_os("CIV3R_CACHE_DIR"),
        std::env::var_os("XDG_CACHE_HOME"),
        std::env::var_os("WINEHOMEDIR"),
        std::env::var_os("LOCALAPPDATA"),
        std::env::var_os("HOME"),
        cfg!(windows),
    )
}

fn atlas_cache_enabled_from(val: Option<&std::ffi::OsStr>) -> bool {
    let Some(s) = val.and_then(|v| v.to_str()) else {
        return true;
    };
    let trimmed = s.trim();
    !trimmed.eq_ignore_ascii_case("off")
        && !trimmed.eq_ignore_ascii_case("0")
        && !trimmed.eq_ignore_ascii_case("false")
        && !trimmed.eq_ignore_ascii_case("no")
}

/// Persistent GPU pipeline cache path (`<cache_dir>/civ3r/pipeline-cache.bin`,
/// or `<CIV3R_CACHE_DIR>/pipeline-cache.bin`).
pub fn pipeline_cache_path() -> Option<std::path::PathBuf> {
    cache_root().map(|dir| dir.join("pipeline-cache.bin"))
}

/// Directory for compiled binary atlas caches (`<cache_dir>/civ3r/atlas-cache`,
/// or `<CIV3R_CACHE_DIR>/atlas-cache`). Returns `None` when
/// `CIV3R_ATLAS_CACHE=off` (or `0`/`false`/`no`).
pub fn atlas_cache_dir() -> Option<std::path::PathBuf> {
    if !atlas_cache_enabled_from(std::env::var_os("CIV3R_ATLAS_CACHE").as_deref()) {
        return None;
    }
    cache_root().map(|dir| dir.join("atlas-cache"))
}

/// Minimal FIPS 180-4 SHA-256 hasher for deterministic, collision-free cache keys.
struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_bits: u64,
}

impl Sha256 {
    const INIT: [u32; 8] = [
        0x6a09_e667, 0xbb67_ae85, 0x3c6e_f372, 0xa54f_f53a,
        0x510e_527f, 0x9b05_688c, 0x1f83_d9ab, 0x5be0_cd19,
    ];
    const K: [u32; 64] = [
        0x428a_2f98, 0x7137_4491, 0xb5c0_fbcf, 0xe9b5_dba5, 0x3956_c25b, 0x59f1_11f1, 0x923f_82a4, 0xab1c_5ed5,
        0xd807_aa98, 0x1283_5b01, 0x2431_85be, 0x550c_7dc3, 0x72be_5d74, 0x80de_b1fe, 0x9bdc_06a7, 0xc19b_f174,
        0xe49b_69c1, 0xefbe_4786, 0x0fc1_9dc6, 0x240c_a1cc, 0x2de9_2c6f, 0x4a74_84aa, 0x5cb0_a9dc, 0x76f9_88da,
        0x983e_5152, 0xa831_c66d, 0xb003_27c8, 0xbf59_7fc7, 0xc6e0_0bf3, 0xd5a7_9147, 0x06ca_6351, 0x1429_2967,
        0x27b7_0a85, 0x2e1b_2138, 0x4d2c_6dfc, 0x5338_0d13, 0x650a_7354, 0x766a_0abb, 0x81c2_c92e, 0x9272_2c85,
        0xa2bf_e8a1, 0xa81a_664b, 0xc24b_8b70, 0xc76c_51a3, 0xd192_e819, 0xd699_0624, 0xf40e_3585, 0x106a_a070,
        0x19a4_c116, 0x1e37_6c08, 0x2748_774c, 0x34b0_bcb5, 0x391c_0cb3, 0x4ed8_aa4a, 0x5b9c_ca4f, 0x682e_6ff3,
        0x748f_82ee, 0x78a5_636f, 0x84c8_7814, 0x8cc7_0208, 0x90be_fffa, 0xa450_6ceb, 0xbef9_a3f7, 0xc671_78f2,
    ];

    fn new() -> Self {
        Self { state: Self::INIT, buf: [0; 64], buf_len: 0, total_bits: 0 }
    }

    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(block[i * 4..i * 4 + 4].try_into().unwrap());
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(Self::K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (dst, add) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *dst = dst.wrapping_add(add);
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_bits = self.total_bits.wrapping_add((data.len() as u64).wrapping_mul(8));
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                Self::compress(&mut self.state, &block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let block: &[u8; 64] = data[..64].try_into().unwrap();
            Self::compress(&mut self.state, block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn update_len_prefixed(&mut self, data: &[u8]) {
        self.update(&(data.len() as u64).to_le_bytes());
        self.update(data);
    }

    fn finish_hex(mut self) -> String {
        let total_bits = self.total_bits;
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let block = self.buf;
            Self::compress(&mut self.state, &block);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&total_bits.to_be_bytes());
        let block = self.buf;
        Self::compress(&mut self.state, &block);
        let mut out = String::with_capacity(64);
        for word in self.state {
            use std::fmt::Write;
            let _ = write!(&mut out, "{word:08x}");
        }
        out
    }
}

/// Normalizes Wine (`Z:\...`, `\\?\Z:\...`, `\??\Z:\...`, `$WINEPREFIX/dosdevices/c:/...`)
/// and Unix (`/...`) root paths into one canonical lowercase slash-separated key so
/// the 32-bit Wine bridge and native viewer produce identical `.rdcache` / `.rdgrow` keys.
pub fn normalize_cache_root(root: &std::path::Path) -> String {
    let raw = root.to_string_lossy();
    let mut s = raw.replace('\\', "/");
    for prefix in ["//?/", "/??/"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.to_owned();
            break;
        }
    }
    // Collapse Wine `.../dosdevices/<drive>:/...` to `<drive>:/...`.
    let lower_probe = s.to_ascii_lowercase();
    if let Some(idx) = lower_probe.find("/dosdevices/") {
        let after = &s[idx + "/dosdevices/".len()..];
        let bytes = after.as_bytes();
        if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'/' {
            s = after.to_owned();
        }
    }
    // Strip Wine's Z: root mapping (`Z:/Users/...` -> `/Users/...`).
    let bytes = s.as_bytes();
    if bytes.len() >= 3 && (bytes[0] == b'Z' || bytes[0] == b'z') && bytes[1] == b':' && bytes[2] == b'/' {
        s = s[2..].to_owned();
    }
    // Collapse repeated slashes and trim trailing slash (keeping root `/`).
    let mut out = String::with_capacity(s.len());
    let mut prev_slash = false;
    for ch in s.chars() {
        let c = ch.to_ascii_lowercase();
        if c == '/' {
            if !prev_slash {
                out.push('/');
            }
            prev_slash = true;
        } else {
            out.push(c);
            prev_slash = false;
        }
    }
    while out.len() > 1 && out.ends_with('/') {
        out.pop();
    }
    out
}

/// Computes a deterministic SHA-256 hex cache key over the `render_desc::cache`
/// format tag, `max_page`, full description text, search `roots`, and
/// `(path, len, mtime)` metadata of every resolved file in `extra_files`.
pub fn atlas_cache_key(
    description: &str,
    roots: &[std::path::PathBuf],
    max_page: u32,
    extra_files: &[std::path::PathBuf],
) -> String {
    let mut h = Sha256::new();
    h.update(b"civ3r-rdcache-v1\0");
    h.update(&max_page.to_le_bytes());
    h.update_len_prefixed(description.as_bytes());
    h.update(&(roots.len() as u64).to_le_bytes());
    for root in roots {
        h.update_len_prefixed(normalize_cache_root(root).as_bytes());
    }
    h.update(&(extra_files.len() as u64).to_le_bytes());
    for file in extra_files {
        h.update_len_prefixed(file.to_string_lossy().as_bytes());
        match std::fs::metadata(file) {
            Ok(meta) => {
                h.update(&[1]);
                h.update(&meta.len().to_le_bytes());
                let (secs, nanos) = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or((0u64, 0u32), |d| (d.as_secs(), d.subsec_nanos()));
                h.update(&secs.to_le_bytes());
                h.update(&nanos.to_le_bytes());
            }
            Err(_) => {
                h.update(&[0]);
            }
        }
    }
    h.finish_hex()
}

/// Converts the leading 16 hex digits of [`atlas_cache_key`] into the `u64`
/// header tag expected by `render_desc::cache::{read_cache, write_cache}`.
pub fn atlas_cache_u64(key_hex: &str) -> u64 {
    key_hex
        .get(..16)
        .and_then(|s| u64::from_str_radix(s, 16).ok())
        .unwrap_or(0)
}

/// Deterministic SHA-256 cache key for a whole description using embedded
/// `FileStamp` validation inside `.rdcache` (allowing warm hits without
/// parsing TOML or resolving files first).
pub fn atlas_base_cache_key(
    description: &str,
    roots: &[std::path::PathBuf],
    max_page: u32,
) -> String {
    let mut h = Sha256::new();
    h.update(b"civ3r-rdcache-v2\0");
    h.update(&max_page.to_le_bytes());
    h.update_len_prefixed(description.as_bytes());
    h.update(&(roots.len() as u64).to_le_bytes());
    for root in roots {
        h.update_len_prefixed(normalize_cache_root(root).as_bytes());
    }
    h.finish_hex()
}

/// Deterministic SHA-256 cache key for an incremental `.rdgrow` entry keyed by
/// the preceding `Growing::state_hash`, addition payload, search `roots`, and
/// `max_page`.
pub fn growth_cache_key(
    state_hash: u64,
    addition: &str,
    roots: &[std::path::PathBuf],
    max_page: u32,
) -> String {
    let mut h = Sha256::new();
    h.update(b"civ3r-rdgrow-v1\0");
    h.update(&state_hash.to_le_bytes());
    h.update(&max_page.to_le_bytes());
    h.update_len_prefixed(addition.as_bytes());
    h.update(&(roots.len() as u64).to_le_bytes());
    for root in roots {
        h.update_len_prefixed(normalize_cache_root(root).as_bytes());
    }
    h.finish_hex()
}

fn stamp_path(path: &std::path::Path) -> render_desc::cache::FileStamp {
    let path_str = path.to_string_lossy().into_owned();
    match std::fs::metadata(path) {
        Ok(meta) => {
            let (mtime_secs, mtime_nanos) = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or((0u64, 0u32), |d| (d.as_secs(), d.subsec_nanos()));
            render_desc::cache::FileStamp {
                path: path_str,
                len: meta.len(),
                mtime_secs,
                mtime_nanos,
                exists: true,
            }
        }
        Err(_) => render_desc::cache::FileStamp {
            path: path_str,
            len: 0,
            mtime_secs: 0,
            mtime_nanos: 0,
            exists: false,
        },
    }
}

/// Collects file metadata stamps for embedding into `.rdcache` / `.rdgrow`.
pub fn collect_file_stamps(paths: &[std::path::PathBuf]) -> Vec<render_desc::cache::FileStamp> {
    if paths.len() < 32 {
        return paths.iter().map(|p| stamp_path(p)).collect();
    }
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(8)
        .min(paths.len() / 16)
        .max(1);
    if threads <= 1 {
        return paths.iter().map(|p| stamp_path(p)).collect();
    }
    let chunk = paths.len().div_ceil(threads);
    let mut out = Vec::with_capacity(paths.len());
    let parts: Vec<Vec<render_desc::cache::FileStamp>> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(threads);
        for slice in paths.chunks(chunk) {
            handles.push(scope.spawn(move || slice.iter().map(|p| stamp_path(p)).collect()));
        }
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    for part in parts {
        out.extend(part);
    }
    out
}

fn stamp_path_for_host(raw: &str, is_windows: bool) -> std::borrow::Cow<'_, str> {
    if is_windows {
        if raw.starts_with('/') {
            return std::borrow::Cow::Owned(format!("Z:{}", raw.replace('/', "\\")));
        }
        return std::borrow::Cow::Borrowed(raw);
    }
    let trimmed = raw
        .strip_prefix(r"\??\")
        .or_else(|| raw.strip_prefix(r"\\?\"))
        .unwrap_or(raw);
    if let Some(rest) = trimmed.strip_prefix("Z:").or_else(|| trimmed.strip_prefix("z:")) {
        let unix = rest.replace('\\', "/");
        if unix.starts_with('/') {
            return std::borrow::Cow::Owned(unix);
        }
    }
    std::borrow::Cow::Borrowed(raw)
}

fn stamp_matches(s: &render_desc::cache::FileStamp) -> bool {
    let path = stamp_path_for_host(&s.path, cfg!(windows));
    match std::fs::metadata(path.as_ref()) {
        Ok(meta) => {
            if !s.exists || meta.len() != s.len {
                return false;
            }
            let (secs, nanos) = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or((0u64, 0u32), |d| (d.as_secs(), d.subsec_nanos()));
            secs == s.mtime_secs && nanos == s.mtime_nanos
        }
        Err(_) => !s.exists,
    }
}

/// Validates embedded `FileStamp` records against the live filesystem, using
/// parallel stat calls for larger stamp sets.
pub fn validate_file_stamps(stamps: &[render_desc::cache::FileStamp]) -> bool {
    if stamps.len() < 32 {
        return stamps.iter().all(stamp_matches);
    }
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(8)
        .min(stamps.len() / 16)
        .max(1);
    if threads <= 1 {
        return stamps.iter().all(stamp_matches);
    }
    let ok = std::sync::atomic::AtomicBool::new(true);
    let chunk = stamps.len().div_ceil(threads);
    std::thread::scope(|scope| {
        for slice in stamps.chunks(chunk) {
            let ok_ref = &ok;
            scope.spawn(move || {
                for s in slice {
                    if !ok_ref.load(std::sync::atomic::Ordering::Relaxed) {
                        return;
                    }
                    if !stamp_matches(s) {
                        ok_ref.store(false, std::sync::atomic::Ordering::Relaxed);
                        return;
                    }
                }
            });
        }
    });
    ok.load(std::sync::atomic::Ordering::Acquire)
}

fn prune_cache_ext(dir: &std::path::Path, ext: &str, keep: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(std::time::SystemTime, std::path::PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            if path.extension().and_then(|x| x.to_str()) != Some(ext) {
                return None;
            }
            let mtime = e
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .unwrap_or(std::time::UNIX_EPOCH);
            Some((mtime, path))
        })
        .collect();
    if files.len() <= keep {
        return;
    }
    files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    for (_, path) in files.into_iter().skip(keep) {
        let _ = std::fs::remove_file(path);
    }
}

/// Keeps at most `keep` newest `.rdcache` files in `dir`, deleting older cache
/// entries so the atlas cache directory stays bounded.
pub fn prune_atlas_cache(dir: &std::path::Path, keep: usize) {
    prune_cache_ext(dir, "rdcache", keep);
}

/// Keeps at most `keep` newest `.rdgrow` files in `dir`, deleting older growth
/// cache entries so the atlas cache directory stays bounded.
pub fn prune_growth_cache(dir: &std::path::Path, keep: usize) {
    prune_cache_ext(dir, "rdgrow", keep);
}

/// Where a host records the Alt mode: `CIV3R_ALTREC_DIR` if set, else
/// `default` (the folder of the game's log).
pub fn recording_dir(default: Option<std::path::PathBuf>) -> Option<std::path::PathBuf> {
    std::env::var_os("CIV3R_ALTREC_DIR").filter(|d| !d.is_empty()).map(Into::into).or(default)
}

/// The file the launcher waits for (`CIV3R_STARTUP_READY_FILE`), if any.
pub fn startup_ready_file() -> Option<std::path::PathBuf> {
    std::env::var_os("CIV3R_STARTUP_READY_FILE").map(Into::into)
}

/// The desktop scale a native viewer's launcher gave the game
/// (`CIV3R_SCALE`), if any.
pub fn launcher_scale() -> Option<f64> {
    std::env::var("CIV3R_SCALE").ok().and_then(|s| s.trim().parse::<f64>().ok())
}

#[cfg(test)]
mod tests {
    #[test]
    fn default_settings_match_expected_profile() {
        let s = super::default_settings();
        assert_eq!(s.resolution.pixel_scale, 1);
        assert_eq!(s.resolution.base_ui_scale, 1.0);
        assert!(s.resolution.scale_menus);
        assert_eq!(s.resolution.menu_scale_percent, 100.0);
        assert_eq!(s.resolution.background_sampling, viewer_settings::BackgroundSampling::Interpolate);
        assert_eq!(s.layout.separator_width, 16);
        assert!(s.layout.glass_dividers);
        assert_eq!(s.layout.zoom_strip, 0.3);
        assert_eq!(s.layout.zoom_box_top, 0.01);
        assert_eq!(s.layout.zoom_box_drop, 0.1);
        assert!(s.layout.smooth_world_movement);
        assert_eq!(s.layout.unit_buttons, viewer_settings::UnitButtons::ActiveView);
        assert_eq!(s.layout.screen_place.vertical, viewer_settings::Place::LeftOrBottom);
        assert_eq!(s.input.snap_updates_per_second, 5.0);
        assert!(s.input.smooth_menu_scrolling);
        assert!(!s.input.alt_in_menus);
        assert!(!s.input.record_alt_mode);
        assert!(s.input.capture_function_keys);
        assert!(s.input.media_keys_as_function_keys);
        assert!(s.display.show_fps && s.display.fps_detailed && s.display.windowed);
        assert_eq!(s.display.fps_limit, 60);
        assert_eq!(s.display.cursor_size, 192);
        assert_eq!(s.clean_map.zoom.mode, viewer_settings::clean_map::Mode::Custom);
        assert_eq!(s.accessibility.arrow_size, 1);
        assert_eq!(s.accessibility.ring_width, 6);
        assert!(!s.first_run.preferences_shown);
    }

    #[test]
    fn sha256_matches_fips_180_4_test_vectors() {
        let h_empty = super::Sha256::new().finish_hex();
        assert_eq!(
            h_empty,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        let mut h_abc = super::Sha256::new();
        h_abc.update(b"abc");
        assert_eq!(
            h_abc.finish_hex(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn cache_paths_respect_env_precedence_and_disable_flag() {
        use std::ffi::{OsStr, OsString};
        use std::path::PathBuf;

        let os = |s: &str| Some(OsString::from(s));
        assert_eq!(
            super::cache_root_from(os("/custom"), os("/xdg"), os("/local"), os("/home")),
            Some(PathBuf::from("/custom"))
        );
        assert_eq!(
            super::cache_root_from(os(""), os("/xdg"), os("/local"), os("/home")),
            Some(PathBuf::from("/xdg/civ3r"))
        );
        assert_eq!(
            super::cache_root_from(None, os(""), os("/local"), os("/home")),
            Some(PathBuf::from("/local/civ3r"))
        );
        assert_eq!(
            super::cache_root_from(None, None, None, os("/home")),
            Some(PathBuf::from("/home/.cache/civ3r"))
        );
        assert_eq!(super::cache_root_from(None, None, None, None), None);

        assert!(super::atlas_cache_enabled_from(None));
        assert!(super::atlas_cache_enabled_from(Some(OsStr::new("1"))));
        assert!(super::atlas_cache_enabled_from(Some(OsStr::new("on"))));
        assert!(!super::atlas_cache_enabled_from(Some(OsStr::new("off"))));
        assert!(!super::atlas_cache_enabled_from(Some(OsStr::new("OFF"))));
        assert!(!super::atlas_cache_enabled_from(Some(OsStr::new("0"))));
        assert!(!super::atlas_cache_enabled_from(Some(OsStr::new("false"))));
    }

    #[test]
    fn atlas_cache_key_invalidates_on_description_page_roots_or_file_changes() {
        let dir = std::env::temp_dir().join(format!(
            "civ3-ui-atlas-key-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("art.pcx");
        std::fs::write(&file, b"v1-data").unwrap();

        let roots = vec![dir.clone()];
        let extra = vec![file.clone()];
        let k1 = super::atlas_cache_key("desc-a", &roots, 2048, &extra);
        let k1_again = super::atlas_cache_key("desc-a", &roots, 2048, &extra);
        assert_eq!(k1, k1_again);
        assert_eq!(k1.len(), 64);
        assert_ne!(super::atlas_cache_u64(&k1), 0);

        let k_desc = super::atlas_cache_key("desc-b", &roots, 2048, &extra);
        let k_page = super::atlas_cache_key("desc-a", &roots, 4096, &extra);
        let k_root = super::atlas_cache_key("desc-a", &[dir.join("other")], 2048, &extra);
        assert_ne!(k1, k_desc);
        assert_ne!(k1, k_page);
        assert_ne!(k1, k_root);

        // Changing file size invalidates the key immediately.
        std::fs::write(&file, b"v2-longer-data").unwrap();
        let k_modified = super::atlas_cache_key("desc-a", &roots, 2048, &extra);
        assert_ne!(k1, k_modified);

        // Pruning keeps only the newest N `.rdcache` files and leaves unrelated files.
        std::fs::write(dir.join("keep-me.txt"), b"note").unwrap();
        for i in 0..5 {
            std::fs::write(dir.join(format!("entry-{i:02}.rdcache")), b"x").unwrap();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        super::prune_atlas_cache(&dir, 2);
        let remaining: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.ends_with(".rdcache"))
            .collect();
        assert_eq!(remaining.len(), 2);
        assert!(dir.join("keep-me.txt").is_file());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn config_includes_default_settings_reserve_and_startup_budget() {
        let cfg = super::config();
        assert_eq!(cfg.default_settings, Some(super::default_settings()));
        assert_eq!(cfg.initial_atlas_reserve, super::INITIAL_ATLAS_RESERVE);
        assert_eq!(cfg.startup_transfer_budget, super::STARTUP_TRANSFER_BUDGET);
        assert_eq!(cfg.growth_transfer_budget, super::GROWTH_TRANSFER_BUDGET);
        assert_eq!(super::INITIAL_ATLAS_RESERVE, (2, 12));
        assert_eq!(super::STARTUP_TRANSFER_BUDGET, 48 * 1024 * 1024);
        assert_eq!(super::GROWTH_TRANSFER_BUDGET, 4 * 1024 * 1024);
    }

    #[test]
    fn normalize_cache_root_and_wine_home_align_wine_and_unix_cache_keys() {
        use std::ffi::OsString;
        use std::path::PathBuf;
        let unix_roots = vec![
            PathBuf::from("/Users/alice/Games/Civ3/Conquests"),
            PathBuf::from("/Users/alice/Games/Civ3"),
        ];
        let wine_roots = vec![
            PathBuf::from(r"Z:\Users\alice\Games\Civ3\Conquests"),
            PathBuf::from(r"\??\Z:\Users\alice\Games\Civ3"),
        ];
        let dosdev_roots = vec![
            PathBuf::from("/Users/alice/.wine/dosdevices/z:/Users/alice/Games/Civ3/Conquests/"),
            PathBuf::from("/Users/alice/.wine/dosdevices/z:/Users/alice/Games/Civ3"),
        ];
        assert_eq!(
            super::atlas_base_cache_key("desc", &unix_roots, 2048),
            super::atlas_base_cache_key("desc", &wine_roots, 2048),
        );
        assert_eq!(
            super::atlas_base_cache_key("desc", &unix_roots, 2048),
            super::atlas_base_cache_key("desc", &dosdev_roots, 2048),
        );
        assert_eq!(
            super::growth_cache_key(42, "add", &unix_roots, 2048),
            super::growth_cache_key(42, "add", &wine_roots, 2048),
        );
        // WINEHOMEDIR takes precedence over Wine's LOCALAPPDATA so bridge and native share one cache directory.
        let wine_cache_win = super::cache_root_with_wine(
            None,
            None,
            Some(OsString::from(r"\??\Z:\home\alice")),
            Some(OsString::from(r"C:\users\alice\AppData\Local")),
            None,
            true,
        );
        assert_eq!(wine_cache_win, Some(PathBuf::from(r"Z:\home\alice").join(".cache").join("civ3r")));
        let wine_cache_unix = super::cache_root_with_wine(
            None,
            None,
            Some(OsString::from(r"\??\Z:\home\alice")),
            Some(OsString::from(r"C:\users\alice\AppData\Local")),
            None,
            false,
        );
        assert_eq!(wine_cache_unix, Some(PathBuf::from("/home/alice/.cache/civ3r")));
    }

    #[test]
    fn file_stamps_and_growth_keys_invalidate_on_mutation() {
        let dir = std::env::temp_dir().join(format!("civ3-ui-stamps-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f1 = dir.join("a.pcx");
        let f2 = dir.join("missing.pcx");
        std::fs::write(&f1, b"abc").unwrap();

        let stamps = super::collect_file_stamps(&[f1.clone(), f2.clone()]);
        assert_eq!(stamps.len(), 2);
        assert!(super::validate_file_stamps(&stamps));

        // Mutating file size invalidates stamps.
        std::fs::write(&f1, b"abcdef").unwrap();
        assert!(!super::validate_file_stamps(&stamps));

        // Restoring original content length & re-stamping succeeds, creating missing file invalidates.
        let stamps2 = super::collect_file_stamps(&[f1.clone(), f2.clone()]);
        assert!(super::validate_file_stamps(&stamps2));
        std::fs::write(&f2, b"now-present").unwrap();
        assert!(!super::validate_file_stamps(&stamps2));

        let g1 = super::growth_cache_key(123, "add-a", std::slice::from_ref(&dir), 8192);
        let g2 = super::growth_cache_key(124, "add-a", std::slice::from_ref(&dir), 8192);
        let g3 = super::growth_cache_key(123, "add-b", std::slice::from_ref(&dir), 8192);
        assert_ne!(g1, g2);
        assert_ne!(g1, g3);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "requires an AMD GPU; validates application-selected glass through the generic headless viewer"]
    fn application_effect_is_used_by_headless_viewer_and_changes_pixels() {
        struct NoFiles;
        impl render_desc::ImageLoader for NoFiles {
            fn load(&self, _: &str, _: &toml::Table) -> Result<Vec<tile_render::RgbaImage>, String> {
                Err("the fixture has no external art".into())
            }
        }
        let compiled = render_desc::Description::parse("grid = { layout = 'orthogonal', step = [8, 8] }")
            .unwrap().compile(&NoFiles, 16).unwrap();
        let gpu = tile_render::Headless::new().unwrap();
        let scene = scene::Scene {
            screen_size: (128, 96),
            shape: scene::WorldShape { cols: 16, rows: 12, wrap_x: false, wrap_y: false },
            views: vec![scene::ViewState {
                id: 0, view: scene::View { viewport: (128, 96), ..Default::default() }, overlay: vec![],
            }],
            ..Default::default()
        };
        let settings = viewer_settings::Layout {
            zoom: viewer_settings::Zoom::Floating131,
            zoom_content: viewer_settings::ZoomContent::World,
            ..Default::default()
        };
        let plain = tile_viewer::ViewerConfig { clear: [48, 80, 112, 255], ..Default::default() };
        let application = tile_viewer::ViewerConfig { shaders: super::SHADERS, ..plain.clone() };
        let draw = |config| tile_viewer::render_planned(&gpu, &compiled, &scene, (128, 96), &Default::default(), &settings, config);
        let baseline = draw(&plain);
        let decorated = draw(&application);
        assert_ne!(baseline, decorated, "the application-supplied effect must reach the renderer");
        assert!(plain.shaders.effect.is_none());
        assert!(application.shaders.effect.is_some());
    }
}
