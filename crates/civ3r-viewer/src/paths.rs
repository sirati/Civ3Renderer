#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;

#[cfg(unix)]
fn resolve_ci_path(base: &Path, tail: &str) -> PathBuf {
    let mut cur = std::fs::canonicalize(base).unwrap_or_else(|_| base.to_path_buf());
    for part in tail.split('/').filter(|p| !p.is_empty()) {
        if part == "." {
            continue;
        }
        if part == ".." {
            cur.push("..");
            continue;
        }
        let exact = cur.join(part);
        if exact.exists() {
            cur = exact;
            continue;
        }
        let mut matched = None;
        if let Ok(entries) = std::fs::read_dir(&cur) {
            let lower = part.to_lowercase();
            for entry in entries.flatten() {
                let name = entry.file_name();
                if let Some(s) = name.to_str() {
                    if s.eq_ignore_ascii_case(part) || s.to_lowercase() == lower {
                        matched = Some(entry.path());
                        break;
                    }
                }
            }
        }
        cur = matched.unwrap_or(exact);
    }
    std::fs::canonicalize(&cur).unwrap_or(cur)
}

#[derive(Clone, Default)]
pub struct PathMapper {
    pub prefix: Option<PathBuf>,
    pub mounts: Vec<(String, PathBuf)>,
}

impl PathMapper {
    pub fn add(&mut self, mapping: &str) -> Result<(), String> {
        let (windows, local) = mapping
            .split_once('=')
            .ok_or("--map-root expects WINDOWS=LOCAL")?;
        if windows.is_empty() || local.is_empty() {
            return Err("--map-root expects nonempty paths".into());
        }
        self.mounts.push((
            windows.replace('\\', "/").trim_end_matches('/').to_owned(),
            PathBuf::from(local),
        ));
        self.mounts
            .sort_by_key(|(root, _)| std::cmp::Reverse(root.len()));
        Ok(())
    }

    pub fn resolve(&self, windows: &str) -> Result<PathBuf, String> {
        let windows = windows.replace('\\', "/");
        let lower = windows.to_ascii_lowercase();
        for (root, local) in &self.mounts {
            let root_lower = root.to_ascii_lowercase();
            if lower == root_lower
                || lower
                    .strip_prefix(&root_lower)
                    .is_some_and(|tail| tail.starts_with('/'))
            {
                let tail = windows[root.len()..].trim_start_matches('/');
                #[cfg(unix)]
                {
                    return Ok(resolve_ci_path(local, tail));
                }
                #[cfg(not(unix))]
                {
                    return Ok(local.join(tail));
                }
            }
        }
        if let Some((drive, tail)) = windows.split_once(':') {
            if drive.len() == 1 && drive.bytes().all(|b| b.is_ascii_alphabetic()) {
                let prefix = self
                    .prefix
                    .as_ref()
                    .filter(|p| !p.as_os_str().is_empty())
                    .ok_or_else(|| format!("no --wine-prefix or --map-root for {windows}"))?;
                let drive_root = prefix
                    .join("dosdevices")
                    .join(format!("{}:", drive.to_ascii_lowercase()));
                let rest = tail.trim_start_matches('/');
                #[cfg(unix)]
                {
                    return Ok(resolve_ci_path(&drive_root, rest));
                }
                #[cfg(not(unix))]
                {
                    return Ok(drive_root.join(rest));
                }
            }
        }
        #[cfg(unix)]
        if windows.starts_with('/') {
            return Ok(resolve_ci_path(Path::new("/"), windows.trim_start_matches('/')));
        }
        Ok(PathBuf::from(windows))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn maps_nested_windows_roots_by_longest_prefix_without_false_matches() {
        let mut paths = PathMapper::default();
        paths.add("D:\\Games=/Volumes/Game").unwrap();
        paths.add("d:\\Games\\Civ3\\Mods=/Volumes/Mods").unwrap();
        assert_eq!(
            paths.resolve("D:\\GAMES\\Civ3\\Mods\\Scenario").unwrap(),
            PathBuf::from("/Volumes/Mods/Scenario")
        );
        assert_eq!(
            paths.resolve("d:/Games/Civ3/Conquests").unwrap(),
            PathBuf::from("/Volumes/Game/Civ3/Conquests")
        );
        assert!(paths.resolve("D:/GamesExtra").is_err());
        assert_eq!(
            paths.resolve("/Volumes/Game/Conquests").unwrap(),
            PathBuf::from("/Volumes/Game/Conquests")
        );
    }
    #[test]
    fn maps_wine_drives_without_linux_install_paths() {
        let paths = PathMapper {
            prefix: Some("/Users/player/Wine".into()),
            ..Default::default()
        };
        assert_eq!(
            paths.resolve("C:\\Games\\Civ3").unwrap(),
            PathBuf::from("/Users/player/Wine/dosdevices/c:/Games/Civ3")
        );
    }

    #[test]
    fn empty_wine_prefix_is_rejected_instead_of_yielding_relative_dosdevices() {
        let paths = PathMapper {
            prefix: Some(PathBuf::new()),
            ..Default::default()
        };
        assert!(paths.resolve("C:\\Games\\Civ3").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn resolves_mixed_case_linux_paths_for_wine_z_drive_and_map_root() {
        let dir = std::env::temp_dir().join(format!("civ3r-viewer-paths-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let real = dir.join("CivIII").join("Conquests");
        std::fs::create_dir_all(&real).unwrap();

        let prefix = dir.join("prefix");
        std::fs::create_dir_all(prefix.join("dosdevices")).unwrap();
        std::os::unix::fs::symlink("/", prefix.join("dosdevices/z:")).unwrap();

        let mut paths = PathMapper {
            prefix: Some(prefix),
            ..Default::default()
        };
        let z_path = format!(
            "Z:{}\\civiii\\CONQUESTS",
            dir.to_string_lossy().replace('/', "\\")
        );
        assert_eq!(
            paths.resolve(&z_path).unwrap(),
            std::fs::canonicalize(&real).unwrap()
        );

        paths
            .add(&format!("D:\\Game={}", dir.to_string_lossy()))
            .unwrap();
        assert_eq!(
            paths.resolve("D:\\Game\\CIVIII\\conquests").unwrap(),
            std::fs::canonicalize(&real).unwrap()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
