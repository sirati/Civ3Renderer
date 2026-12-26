//! Windows-to-host path resolution with case-insensitive component matching on
//! Unix (Linux/macOS) and pass-through on Windows.

use std::path::{Path, PathBuf};

#[cfg(unix)]
mod unix_cache {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, LazyLock, RwLock};

    const MAX_CACHED_DIRS: usize = 2048;

    static DIR_CACHE: LazyLock<RwLock<HashMap<PathBuf, Arc<HashMap<String, PathBuf>>>>> =
        LazyLock::new(|| RwLock::new(HashMap::new()));

    fn read_listing(dir: &Path) -> Arc<HashMap<String, PathBuf>> {
        let mut map = HashMap::new();
        if let Ok(rd) = std::fs::read_dir(dir) {
            for entry in rd.flatten() {
                let lower = entry.file_name().to_string_lossy().to_ascii_lowercase();
                map.entry(lower).or_insert_with(|| entry.path());
            }
        }
        Arc::new(map)
    }

    pub(super) fn lookup_ci(dir: &Path, lower: &str) -> Option<PathBuf> {
        let cached = DIR_CACHE
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(dir)
            .cloned();
        if let Some(listing) = cached {
            if let Some(found) = listing.get(lower) {
                if found.exists() {
                    return Some(found.clone());
                }
            } else {
                return None;
            }
        }
        let listing = read_listing(dir);
        let found = listing.get(lower).cloned();
        let mut guard = DIR_CACHE.write().unwrap_or_else(|e| e.into_inner());
        if guard.len() >= MAX_CACHED_DIRS && !guard.contains_key(dir) {
            if let Some(first) = guard.keys().next().cloned() {
                guard.remove(&first);
            }
        }
        guard.insert(dir.to_path_buf(), listing);
        found
    }

    pub(super) fn wine_prefix_from_env(
        wineprefix: Option<std::ffi::OsString>,
        home: Option<std::ffi::OsString>,
    ) -> PathBuf {
        wineprefix
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home.filter(|v| !v.is_empty()).map(|h| Path::new(&h).join(".wine")))
            .unwrap_or_default()
    }

    pub(super) fn wine_prefix() -> PathBuf {
        wine_prefix_from_env(std::env::var_os("WINEPREFIX"), std::env::var_os("HOME"))
    }
}

/// Resolves a game-supplied path (possibly Windows-formatted with `\`, drive
/// letter `C:\...`, or mixed case) to a real host [`PathBuf`].
pub fn resolve_game_path(raw: &str, base_dir: Option<&Path>) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    #[cfg(windows)]
    {
        let p = PathBuf::from(trimmed);
        if p.is_absolute() {
            return Some(p);
        }
        return Some(match base_dir {
            Some(dir) => dir.join(p),
            None => p,
        });
    }

    #[cfg(unix)]
    {
        let normalized = trimmed.replace('\\', "/");

        // Handle Windows drive letter paths (`C:/Games/...`).
        let (root, rest) = if let Some((drive, tail)) = normalized.split_once(':') {
            if drive.len() == 1 && drive.as_bytes()[0].is_ascii_alphabetic() {
                let prefix = unix_cache::wine_prefix();
                let drive_root = prefix
                    .join("dosdevices")
                    .join(format!("{}:", drive.to_ascii_lowercase()));
                (drive_root, tail.trim_start_matches('/'))
            } else {
                let start = base_dir
                    .map(Path::to_path_buf)
                    .or_else(|| std::env::current_dir().ok())
                    .unwrap_or_else(|| PathBuf::from("."));
                (start, normalized.as_str())
            }
        } else if normalized.starts_with('/') {
            (PathBuf::from("/"), normalized.trim_start_matches('/'))
        } else {
            let start = base_dir
                .map(Path::to_path_buf)
                .or_else(|| std::env::current_dir().ok())
                .unwrap_or_else(|| PathBuf::from("."));
            (start, normalized.as_str())
        };

        // Fast path: exact match exists as-is.
        let direct = root.join(rest);
        if direct.is_file() {
            return Some(direct);
        }

        // Case-insensitive walk component by component using cached dir listings.
        let mut cur = root;
        for part in rest.split('/').filter(|s| !s.is_empty()) {
            if part == "." {
                continue;
            }
            if part == ".." {
                cur = cur.join("..");
                continue;
            }
            let exact = cur.join(part);
            if exact.exists() {
                cur = exact;
                continue;
            }
            let lower = part.to_ascii_lowercase();
            cur = unix_cache::lookup_ci(&cur, &lower)?;
        }
        cur.is_file().then_some(cur)
    }
}

/// Resolves a Windows-formatted output path (for a file about to be created,
/// such as `WaveDevice::start_recording`) to a host [`PathBuf`].
pub fn resolve_output_path(raw: &str, base_dir: Option<&Path>) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    #[cfg(windows)]
    {
        let p = PathBuf::from(trimmed);
        return Some(if p.is_absolute() {
            p
        } else {
            match base_dir {
                Some(dir) => dir.join(p),
                None => p,
            }
        });
    }

    #[cfg(unix)]
    {
        let normalized = trimmed.replace('\\', "/");
        if let Some((drive, tail)) = normalized.split_once(':') {
            if drive.len() == 1 && drive.as_bytes()[0].is_ascii_alphabetic() {
                let prefix = unix_cache::wine_prefix();
                let drive_root = prefix
                    .join("dosdevices")
                    .join(format!("{}:", drive.to_ascii_lowercase()));
                return Some(drive_root.join(tail.trim_start_matches('/')));
            }
        }
        let p = PathBuf::from(&normalized);
        if p.is_absolute() {
            Some(p)
        } else {
            let start = base_dir
                .map(Path::to_path_buf)
                .or_else(|| std::env::current_dir().ok())
                .unwrap_or_else(|| PathBuf::from("."));
            Some(start.join(p))
        }
    }
}

/// Resolves a child `.wav` referenced inside an `.amb` file. When
/// `relative_to_amb` is true (matching `AmbSound+0x58 & 1`), searches the
/// `.amb`'s parent directory first, then falls back to the game CWD.
pub fn resolve_amb_wav(amb_path: &Path, wav_name: &str, relative_to_amb: bool) -> Option<PathBuf> {
    if relative_to_amb {
        if let Some(parent) = amb_path.parent() {
            if let Some(found) = resolve_game_path(wav_name, Some(parent)) {
                return Some(found);
            }
        }
    }
    resolve_game_path(wav_name, None).or_else(|| {
        amb_path
            .parent()
            .and_then(|parent| resolve_game_path(wav_name, Some(parent)))
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn empty_wineprefix_falls_back_to_home_wine() {
        let p = unix_cache::wine_prefix_from_env(
            Some(OsString::from("")),
            Some(OsString::from("/tmp/fakehome")),
        );
        assert_eq!(p, PathBuf::from("/tmp/fakehome/.wine"));

        let explicit = unix_cache::wine_prefix_from_env(
            Some(OsString::from("/custom/prefix")),
            Some(OsString::from("/tmp/fakehome")),
        );
        assert_eq!(explicit, PathBuf::from("/custom/prefix"));
    }

    #[test]
    fn resolves_case_insensitively_using_cached_dir_listings() {
        let dir = std::env::temp_dir().join(format!("civ3-audio-path-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Sounds/Build")).unwrap();
        let wav = dir.join("Sounds/Build/Button.WAV");
        std::fs::write(&wav, b"RIFF").unwrap();
        let resolved1 = resolve_game_path(r"sounds\build\button.wav", Some(&dir)).unwrap();
        let resolved2 = resolve_game_path(r"SOUNDS/BUILD/BUTTON.wav", Some(&dir)).unwrap();
        assert_eq!(resolved1, wav);
        assert_eq!(resolved2, wav);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
