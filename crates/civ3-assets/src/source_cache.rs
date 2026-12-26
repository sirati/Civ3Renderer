//! Bounded LRU cache of immutable animation inputs shared by asset loading and
//! logical readers.
//!
//! [`animation_from_file`] checks the cache using `(resolved_path, len, mtime)`
//! *before* reading file bytes from disk, avoiding redundant multi-megabyte
//! disk reads when a unit FLC is loaded for body, shadow, and smoke sheets.
//! Queries via [`sample`] only look up already-decoded sources; they never read
//! or decode files.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, RwLock};
use std::time::UNIX_EPOCH;

use crate::{GameFiles, Palette, flc};

/// Maximum decoded animation pixel/palette memory kept in the global cache.
const MAX_ANIM_BYTES: usize = 128 * 1024 * 1024;
/// Maximum number of decoded animations kept in the global cache.
const MAX_ANIM_ENTRIES: usize = 256;
/// Maximum number of named palettes kept for [`sample`].
const MAX_PALETTE_ENTRIES: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    mtime_nanos: i128,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BytesFingerprint {
    len: usize,
    h1: u64,
    h2: u64,
}

struct CachedAnim {
    file_stamp: Option<FileStamp>,
    bytes_fp: Option<BytesFingerprint>,
    anim: Arc<flc::Flc>,
    approx_bytes: usize,
    last_used: AtomicU64,
    aliases: Vec<String>,
}

struct AnimCache {
    entries: HashMap<String, CachedAnim>,
    by_alias: HashMap<String, String>,
    total_bytes: usize,
    max_bytes: usize,
    max_entries: usize,
}

impl AnimCache {
    fn new(max_bytes: usize, max_entries: usize) -> Self {
        Self {
            entries: HashMap::new(),
            by_alias: HashMap::new(),
            total_bytes: 0,
            max_bytes,
            max_entries,
        }
    }

    fn get_by_file_stamp(&self, id_key: &str, stamp: FileStamp, tick: u64) -> Option<Arc<flc::Flc>> {
        let entry = self.entries.get(id_key)?;
        if entry.file_stamp == Some(stamp) {
            entry.last_used.store(tick, Ordering::Relaxed);
            return Some(Arc::clone(&entry.anim));
        }
        None
    }

    fn get_by_bytes_fp(&self, id_key: &str, fp: BytesFingerprint, tick: u64) -> Option<Arc<flc::Flc>> {
        let entry = self.entries.get(id_key)?;
        if entry.bytes_fp == Some(fp) {
            entry.last_used.store(tick, Ordering::Relaxed);
            return Some(Arc::clone(&entry.anim));
        }
        None
    }

    fn get_by_source(&self, source_key: &str, tick: u64) -> Option<Arc<flc::Flc>> {
        let entry = self
            .entries
            .get(source_key)
            .or_else(|| self.by_alias.get(source_key).and_then(|id| self.entries.get(id)))?;
        entry.last_used.store(tick, Ordering::Relaxed);
        Some(Arc::clone(&entry.anim))
    }

    fn has_alias(&self, source_key: &str, id_key: &str) -> bool {
        source_key == id_key || self.by_alias.get(source_key).is_some_and(|id| id == id_key)
    }

    fn register_alias(&mut self, source_key: String, id_key: &str) {
        if source_key == id_key {
            return;
        }
        if let Some(entry) = self.entries.get_mut(id_key) {
            if !entry.aliases.iter().any(|a| a == &source_key) {
                entry.aliases.push(source_key.clone());
            }
            self.by_alias.insert(source_key, id_key.to_owned());
        }
    }

    fn insert(
        &mut self,
        id_key: String,
        source_key: String,
        file_stamp: Option<FileStamp>,
        bytes_fp: Option<BytesFingerprint>,
        anim: Arc<flc::Flc>,
        tick: u64,
    ) {
        if let Some(old) = self.entries.remove(&id_key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.approx_bytes);
            for alias in old.aliases {
                if self.by_alias.get(&alias).is_some_and(|id| id == &id_key) {
                    self.by_alias.remove(&alias);
                }
            }
        }
        let approx_bytes = approx_flc_bytes(&anim);
        let mut aliases = Vec::new();
        if source_key != id_key {
            aliases.push(source_key.clone());
            self.by_alias.insert(source_key, id_key.clone());
        }
        self.total_bytes = self.total_bytes.saturating_add(approx_bytes);
        self.entries.insert(
            id_key.clone(),
            CachedAnim {
                file_stamp,
                bytes_fp,
                anim,
                approx_bytes,
                last_used: AtomicU64::new(tick),
                aliases,
            },
        );
        self.evict_excluding(&id_key);
    }

    fn evict_excluding(&mut self, keep_key: &str) {
        while self.entries.len() > 1
            && (self.total_bytes > self.max_bytes || self.entries.len() > self.max_entries)
        {
            let Some(victim) = self
                .entries
                .iter()
                .filter(|(k, _)| k.as_str() != keep_key)
                .min_by_key(|(_, v)| v.last_used.load(Ordering::Relaxed))
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(old) = self.entries.remove(&victim) {
                self.total_bytes = self.total_bytes.saturating_sub(old.approx_bytes);
                for alias in old.aliases {
                    if self.by_alias.get(&alias).is_some_and(|id| id == &victim) {
                        self.by_alias.remove(&alias);
                    }
                }
            }
        }
    }
}

static ANIM_CACHE: LazyLock<RwLock<AnimCache>> =
    LazyLock::new(|| RwLock::new(AnimCache::new(MAX_ANIM_BYTES, MAX_ANIM_ENTRIES)));
static PALETTES: LazyLock<RwLock<HashMap<String, Palette>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));
static LRU_TICK: AtomicU64 = AtomicU64::new(1);

fn next_tick() -> u64 {
    LRU_TICK.fetch_add(1, Ordering::Relaxed)
}

fn key(path: &str) -> String {
    path.replace('\\', "/").to_ascii_lowercase()
}

fn approx_flc_bytes(anim: &flc::Flc) -> usize {
    anim.frames
        .iter()
        .map(|f| f.pixels.len().saturating_add(768))
        .fold(128usize, usize::saturating_add)
}

/// Fast 128-bit content fingerprint (dual seeded FNV-1a + Murmur3 finalizer)
/// so cached animations do not retain raw compressed input buffers forever.
fn fingerprint(bytes: &[u8]) -> BytesFingerprint {
    let mut h1: u64 = 0xcbf2_9ce4_8422_2325;
    let mut h2: u64 = 0x8422_2325_cbf2_9ce4;
    for chunks in bytes.chunks(8) {
        let mut w = [0u8; 8];
        w[..chunks.len()].copy_from_slice(chunks);
        let v = u64::from_le_bytes(w);
        h1 = (h1 ^ v).wrapping_mul(0x0000_0100_0000_01b3);
        h2 = (h2 ^ v.rotate_left(31)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
    h1 ^= h1 >> 33;
    h1 = h1.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h1 ^= h1 >> 33;
    h2 ^= h2 >> 30;
    h2 = h2.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h2 ^= h2 >> 27;
    BytesFingerprint { len: bytes.len(), h1, h2 }
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    let mtime_nanos = match modified.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as i128,
        Err(e) => -(e.duration().as_nanos() as i128),
    };
    Some(FileStamp { len: meta.len(), mtime_nanos })
}

/// Loads (or retrieves from the bounded LRU cache) an FLC animation from
/// `files` keyed by `(resolved_path, len, mtime)` *before* reading file bytes.
pub fn animation_from_file(files: &GameFiles, source: &str) -> Result<Arc<flc::Flc>, String> {
    let resolved = files.resolve(source).map_err(|e| e.to_string())?;
    let id_key = key(&resolved.to_string_lossy());
    let source_key = key(source);
    let stamp = file_stamp(&resolved);

    if let Some(st) = stamp {
        let tick = next_tick();
        let hit = {
            let guard = ANIM_CACHE.read().unwrap_or_else(|e| e.into_inner());
            guard
                .get_by_file_stamp(&id_key, st, tick)
                .map(|anim| (anim, guard.has_alias(&source_key, &id_key)))
        };
        if let Some((anim, has_alias)) = hit {
            if !has_alias {
                let mut guard = ANIM_CACHE.write().unwrap_or_else(|e| e.into_inner());
                guard.register_alias(source_key, &id_key);
            }
            return Ok(anim);
        }
    }

    let bytes = crate::files::read_file(&resolved)
        .map_err(|e| format!("{}: {e}", resolved.display()))?;
    let fp = fingerprint(&bytes);
    let tick = next_tick();
    // Re-check after reading in case another thread populated the cache.
    let anim = {
        let guard = ANIM_CACHE.read().unwrap_or_else(|e| e.into_inner());
        stamp
            .and_then(|st| guard.get_by_file_stamp(&id_key, st, tick))
            .or_else(|| guard.get_by_bytes_fp(&id_key, fp, tick))
    };
    let anim = match anim {
        Some(a) => a,
        None => Arc::new(flc::decode(&bytes).map_err(|e| format!("{source}: {e}"))?),
    };
    let mut guard = ANIM_CACHE.write().unwrap_or_else(|e| e.into_inner());
    guard.insert(id_key, source_key, stamp, Some(fp), Arc::clone(&anim), tick);
    Ok(anim)
}

/// Returns `(width, height, frame_count)` if `source` is already cached and its
/// file stamp matches, avoiding any file read.
pub fn peek_dimensions(files: &GameFiles, source: &str) -> Option<(u32, u32, usize)> {
    let resolved = files.resolve(source).ok()?;
    let stamp = file_stamp(&resolved)?;
    let id_key = key(&resolved.to_string_lossy());
    let guard = ANIM_CACHE.read().unwrap_or_else(|e| e.into_inner());
    let anim = guard.get_by_file_stamp(&id_key, stamp, next_tick())?;
    Some((anim.width, anim.height, anim.frames.len()))
}

pub fn animation(source: &str, identity: &str, bytes: &[u8]) -> Result<Arc<flc::Flc>, flc::FlcError> {
    let id_key = key(identity);
    let source_key = key(source);
    let fp = fingerprint(bytes);
    let tick = next_tick();

    let hit = {
        let guard = ANIM_CACHE.read().unwrap_or_else(|e| e.into_inner());
        guard
            .get_by_bytes_fp(&id_key, fp, tick)
            .map(|anim| (anim, guard.has_alias(&source_key, &id_key)))
    };
    if let Some((anim, has_alias)) = hit {
        if !has_alias {
            let mut guard = ANIM_CACHE.write().unwrap_or_else(|e| e.into_inner());
            guard.register_alias(source_key, &id_key);
        }
        return Ok(anim);
    }

    let anim = Arc::new(flc::decode(bytes)?);
    let mut guard = ANIM_CACHE.write().unwrap_or_else(|e| e.into_inner());
    guard.insert(id_key, source_key, None, Some(fp), Arc::clone(&anim), tick);
    Ok(anim)
}

pub fn palette(source: &str, palette: Palette) {
    let k = key(source);
    let mut guard = PALETTES.write().unwrap_or_else(|e| e.into_inner());
    if guard.len() >= MAX_PALETTE_ENTRIES && !guard.contains_key(&k) {
        // Bounded cap: drop one arbitrary old entry when full.
        if let Some(first) = guard.keys().next().cloned() {
            guard.remove(&first);
        }
    }
    guard.insert(k, palette);
}

/// Outer None means unavailable, inner None lies outside the source.
pub fn sample(
    source: &str,
    frame: u32,
    x: i32,
    y: i32,
    recolor: Option<&str>,
) -> Option<Option<(u8, [u8; 3])>> {
    let a = {
        let guard = ANIM_CACHE.read().unwrap_or_else(|e| e.into_inner());
        guard.get_by_source(&key(source), next_tick())?
    };
    let f = a.frames.get(frame as usize)?;
    if x < 0 || y < 0 || x as u32 >= a.width || y as u32 >= a.height {
        return Some(None);
    }
    let index = f.pixels[y as usize * a.width as usize + x as usize];
    // As the viewer's unit art (`remap = [0, 64]`): the civ's first 64 colours.
    let crate::Rgb(r, g, b) = if let Some(recolor) = recolor.filter(|_| index < 64) {
        let guard = PALETTES.read().unwrap_or_else(|e| e.into_inner());
        guard.get(&key(recolor))?.get(index)
    } else {
        f.palette.get(index)
    };
    Some(Some((index, [r, g, b])))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_flc(width: u16, height: u16, fill: u8) -> Vec<u8> {
        let mut body = Vec::new();
        // FLI_COPY chunk (type 16)
        let pixels = vec![fill; width as usize * height as usize];
        let csize = (6 + pixels.len()) as u32;
        body.extend_from_slice(&csize.to_le_bytes());
        body.extend_from_slice(&16u16.to_le_bytes());
        body.extend_from_slice(&pixels);

        let frame_size = (16 + body.len()) as u32;
        let mut frame = Vec::with_capacity(frame_size as usize);
        frame.extend_from_slice(&frame_size.to_le_bytes());
        frame.extend_from_slice(&0xF1FAu16.to_le_bytes());
        frame.extend_from_slice(&1u16.to_le_bytes()); // 1 subchunk
        frame.extend_from_slice(&50u16.to_le_bytes()); // delay
        frame.extend_from_slice(&[0u8; 6]);
        frame.extend_from_slice(&body);

        let mut out = vec![0u8; 128];
        out[4..6].copy_from_slice(&0xAF12u16.to_le_bytes());
        out[6..8].copy_from_slice(&1u16.to_le_bytes());
        out[8..10].copy_from_slice(&width.to_le_bytes());
        out[10..12].copy_from_slice(&height.to_le_bytes());
        out[12..14].copy_from_slice(&8u16.to_le_bytes());
        out[80..84].copy_from_slice(&128u32.to_le_bytes());
        out.extend_from_slice(&frame);
        out
    }

    #[test]
    fn bounded_lru_cache_hits_and_evicts_oldest() {
        let a1 = Arc::new(flc::decode(&synthetic_flc(8, 8, 1)).unwrap());
        let a2 = Arc::new(flc::decode(&synthetic_flc(8, 8, 2)).unwrap());
        let a3 = Arc::new(flc::decode(&synthetic_flc(8, 8, 3)).unwrap());
        let sz = approx_flc_bytes(&a1);
        let mut cache = AnimCache::new(sz * 2, 2);

        let st1 = FileStamp { len: 100, mtime_nanos: 1 };
        let st2 = FileStamp { len: 200, mtime_nanos: 2 };
        let st3 = FileStamp { len: 300, mtime_nanos: 3 };
        cache.insert("id1".into(), "src1".into(), Some(st1), None, Arc::clone(&a1), 1);
        cache.insert("id2".into(), "src2".into(), Some(st2), None, Arc::clone(&a2), 2);
        // Touch id1 so id2 becomes least recently used.
        assert!(Arc::ptr_eq(&cache.get_by_file_stamp("id1", st1, 3).unwrap(), &a1));
        // Inserting id3 must evict id2 (and its alias src2), keeping id1 and id3.
        cache.insert("id3".into(), "src3".into(), Some(st3), None, Arc::clone(&a3), 4);
        assert_eq!(cache.entries.len(), 2);
        assert!(cache.get_by_file_stamp("id2", st2, 5).is_none());
        assert!(cache.get_by_source("src2", 5).is_none());
        assert!(Arc::ptr_eq(&cache.get_by_source("src1", 5).unwrap(), &a1));
        assert!(Arc::ptr_eq(&cache.get_by_source("src3", 5).unwrap(), &a3));
    }

    #[test]
    fn animation_from_file_caches_hit_and_invalidates_on_file_change() {
        let dir = std::env::temp_dir().join(format!("civ3-sc-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let flc_path = dir.join("unit.flc");
        std::fs::write(&flc_path, synthetic_flc(4, 4, 7)).unwrap();

        let files = GameFiles::with_roots(vec![dir.clone()]);
        let first = animation_from_file(&files, "unit.flc").unwrap();
        let second = animation_from_file(&files, "unit.flc").unwrap();
        assert!(Arc::ptr_eq(&first, &second), "second call should reuse cached Arc without re-decoding");
        assert_eq!(peek_dimensions(&files, "unit.flc"), Some((4, 4, 1)));
        assert_eq!(sample("unit.flc", 0, 1, 1, None).unwrap().unwrap().0, 7);

        // Overwrite with a different size (different FileStamp) -> cache invalidates.
        std::fs::write(&flc_path, synthetic_flc(6, 4, 9)).unwrap();
        let third = animation_from_file(&files, "unit.flc").unwrap();
        assert!(!Arc::ptr_eq(&first, &third));
        assert_eq!(third.width, 6);
        assert_eq!(sample("unit.flc", 0, 1, 1, None).unwrap().unwrap().0, 9);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
