//! Locating game files.
//!
//! Civilization III resolves an art path such as `Art\Terrain\xtgc.pcx` by
//! searching the scenario folder, then `Conquests`, then `civ3PTW`, then the
//! base install. Paths in its data use any letter case and backslashes, so on
//! a case-sensitive file system every component is matched case-insensitively.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use handoff::Latest;

/// A directory's entries indexed by lowercased name for O(1) lookup, plus an
/// exact-name table populated only when two entries in the same directory
/// collide case-insensitively.
#[derive(Default)]
struct DirListing {
    by_lower: HashMap<String, PathBuf>,
    exact_collisions: HashMap<OsString, PathBuf>,
}

impl DirListing {
    fn from_entries(entries: impl IntoIterator<Item = PathBuf>) -> Self {
        let mut by_lower: HashMap<String, PathBuf> = HashMap::new();
        let mut exact_collisions: HashMap<OsString, PathBuf> = HashMap::new();
        for path in entries {
            let Some(name) = path.file_name() else { continue };
            let lower = name.to_string_lossy().to_lowercase();
            if let Some(prev) = by_lower.get(&lower) {
                if let Some(prev_name) = prev.file_name() {
                    exact_collisions.entry(prev_name.to_os_string()).or_insert_with(|| prev.clone());
                }
                exact_collisions.entry(name.to_os_string()).or_insert_with(|| path.clone());
            } else {
                by_lower.insert(lower, path);
            }
        }
        Self { by_lower, exact_collisions }
    }

    fn get(&self, name: &str) -> Option<PathBuf> {
        if !self.exact_collisions.is_empty() {
            if let Some(path) = self.exact_collisions.get(OsStr::new(name)) {
                return Some(path.clone());
            }
        }
        let lower = name.to_lowercase();
        self.by_lower.get(&lower).cloned()
    }
}

/// A directory's cached entries.
type Listing = Arc<DirListing>;

#[derive(Debug, thiserror::Error)]
pub enum FileError {
    #[error("{0} not found in any search root")]
    NotFound(String),
    #[error("reading {path}: {source}")]
    Io { path: PathBuf, source: std::io::Error },
}

/// The search roots of an installation, highest priority first.
#[derive(Clone)]
pub struct GameFiles {
    roots: Vec<PathBuf>,
    /// Listings read so far; grown copy-on-write, so readers never wait.
    dir_cache: Arc<Latest<HashMap<PathBuf, Listing>>>,
}

impl GameFiles {
    /// Search roots for a "Civilization III Complete" folder: Conquests,
    /// then Play the World, then the original game.
    pub fn complete(install: impl AsRef<Path>) -> Self {
        let install = install.as_ref();
        let mut roots = Vec::new();
        for sub in ["Conquests", "civ3PTW", ""] {
            if let Some(dir) = find_ci(install, sub) {
                roots.push(dir);
            }
        }
        Self::with_roots(roots)
    }

    pub fn with_roots(roots: Vec<PathBuf>) -> Self {
        Self { roots, dir_cache: Arc::new(Latest::new()) }
    }

    /// Puts `dir` (e.g. a scenario's search folder) before all other roots.
    pub fn push_front(&mut self, dir: PathBuf) {
        self.roots.insert(0, dir);
    }

    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// Resolves a game-relative path (`/` or `\` separated, any case).
    pub fn resolve(&self, rel: &str) -> Result<PathBuf, FileError> {
        let parts: Vec<&str> = rel.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            return Err(FileError::NotFound(rel.to_owned()));
        }
        'roots: for root in &self.roots {
            let mut dir = root.clone();
            for part in &parts {
                match self.child(&dir, part) {
                    Some(next) => dir = next,
                    None => continue 'roots,
                }
            }
            return Ok(dir);
        }
        Err(FileError::NotFound(rel.to_owned()))
    }

    pub fn read(&self, rel: &str) -> Result<Vec<u8>, FileError> {
        let path = self.resolve(rel)?;
        read_file(&path).map_err(|source| FileError::Io { path, source })
    }

    /// `name` in `dir`, found in the directory's (cached) listing: the
    /// exact name first, else any case. No `exists()`/`metadata()` per
    /// component: under Wine those open the file and query its volume
    /// through mountmgr (an asynchronous ioctl completed by signal), once
    /// per path component of every art file.
    fn child(&self, dir: &Path, name: &str) -> Option<PathBuf> {
        if name == "." || name == ".." {
            return Some(dir.join(name));
        }
        self.listing(dir).get(name)
    }

    fn listing(&self, dir: &Path) -> Listing {
        let cached = self.dir_cache.load().and_then(|m| m.get(dir).cloned());
        cached.unwrap_or_else(|| {
            // Two threads missing at once both list the directory; the
            // first listing stored is kept.
            let listing: Listing = Arc::new(DirListing::from_entries(
                std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()),
            ));
            self.dir_cache.update(|old| {
                let mut map = old.cloned().unwrap_or_default();
                map.entry(dir.to_owned()).or_insert_with(|| listing.clone());
                Some(map)
            });
            listing
        })
    }
}

/// The whole file at `path`. Uses `std::fs::read` on native Unix; under
/// Windows/Wine avoids the `metadata()` size hint (a volume query through
/// mountmgr).
pub fn read_file(path: impl AsRef<Path>) -> std::io::Result<Vec<u8>> {
    #[cfg(not(windows))]
    {
        std::fs::read(path)
    }
    #[cfg(windows)]
    {
        use std::io::Read;
        let mut bytes = Vec::new();
        std::fs::File::open(path)?.take(u64::MAX).read_to_end(&mut bytes)?;
        Ok(bytes)
    }
}

fn find_ci(dir: &Path, name: &str) -> Option<PathBuf> {
    if name.is_empty() {
        // (Listable rather than `is_dir()`: no volume query under Wine.)
        return std::fs::read_dir(dir).is_ok().then(|| dir.to_owned());
    }
    let lower = name.to_lowercase();
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .find(|e| e.file_name().to_string_lossy().to_lowercase() == lower)
        .map(|e| e.path())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clones_share_listings_but_keep_search_roots_independent() {
        let files = GameFiles::with_roots(vec![PathBuf::from("base")]);
        let mut scenario = files.clone();
        scenario.push_front(PathBuf::from("scenario"));
        assert_eq!(files.roots(), &[PathBuf::from("base")]);
        assert_eq!(scenario.roots(), &[PathBuf::from("scenario"), PathBuf::from("base")]);
        assert!(Arc::ptr_eq(&files.dir_cache, &scenario.dir_cache));
        files.dir_cache.publish(HashMap::from([(
            PathBuf::from("base"),
            Arc::new(DirListing::from_entries([PathBuf::from("base/Art")])),
        )]));
        assert_eq!(scenario.child(Path::new("base"), "ART"), Some(PathBuf::from("base/Art")));
    }

    #[test]
    fn resolves_case_insensitively_with_priority() {
        let tmp = std::env::temp_dir().join(format!("civ3-assets-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("Conquests/Art/Terrain")).unwrap();
        std::fs::create_dir_all(tmp.join("Art/Terrain")).unwrap();
        std::fs::write(tmp.join("Conquests/Art/Terrain/XTGC.pcx"), b"conquests").unwrap();
        std::fs::write(tmp.join("Art/Terrain/xtgc.pcx"), b"base").unwrap();
        std::fs::write(tmp.join("Art/Terrain/only_base.pcx"), b"only").unwrap();
        let files = GameFiles::complete(&tmp);
        assert_eq!(files.read(r"art\terrain\xtgc.PCX").unwrap(), b"conquests");
        assert_eq!(files.read("Art/Terrain/Only_Base.pcx").unwrap(), b"only");
        assert!(files.read("Art/nope.pcx").is_err());
        assert!(matches!(files.resolve(""), Err(FileError::NotFound(_))));
        assert!(matches!(files.resolve("/"), Err(FileError::NotFound(_))));
        assert!(matches!(files.resolve(r"\\"), Err(FileError::NotFound(_))));
        std::fs::remove_dir_all(&tmp).unwrap();
    }
}
