//! Runtime detection of Microsoft DirectPlay 8 on WineWoW64onWindows.
//!
//! Civilization III: Conquests initializes DirectPlay 8 via
//! `CoCreateInstance(CLSID_DirectPlay8Peer)` (`0x499d90`) for every multiplayer
//! mode (Internet, LAN, Hotseat, and Play by E-mail) and does not check whether
//! creation succeeded before dereferencing `g_pDP8Peer` (`0x49aa1a`).
//!
//! Linux and macOS launchers bundle and register DirectPlay inside their
//! private Wine prefix automatically. On Windows under `WineWoW64onWindows`,
//! `install-windows.ps1` registers the bundled DLLs when run as Administrator,
//! but a non-admin install (`-NoRegister`) on a machine without Windows'
//! DirectPlay feature leaves `CLSID_DirectPlay8Peer` unregistered.

/// Availability of Microsoft DirectPlay 8 (`CLSID_DirectPlay8Peer`) under
/// `WineWoW64onWindows`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum DirectPlayStatus {
    /// Not running under `WineWoW64onWindows` (Linux/macOS launchers handle
    /// DirectPlay in their private prefix; native Windows handles its own).
    NotApplicable,
    /// Running under `WineWoW64onWindows` and `CLSID_DirectPlay8Peer` is
    /// registered with a reachable `InprocServer32` DLL.
    Available,
    /// Running under `WineWoW64onWindows`, but `CLSID_DirectPlay8Peer` is not
    /// registered in the 32-bit registry view or its DLL is missing.
    Missing,
}

/// Normalizes a registry `InprocServer32` default value (stripping whitespace,
/// trailing NULs, and surrounding quotes). Returns `None` if empty.
pub fn parse_inproc_server_value(raw: &str) -> Option<&str> {
    let trimmed = raw.trim_matches(|c: char| c == '\0' || c.is_whitespace());
    let unquoted = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(trimmed)
        .trim();
    (!unquoted.is_empty()).then_some(unquoted)
}

/// Whether `path` looks like an explicit filesystem path rather than a bare DLL
/// name to resolve via `SearchPathW`.
pub fn is_explicit_path(path: &str) -> bool {
    path.contains('\\') || path.contains('/') || path.contains(':')
}

/// Whether this process is running inside `WineWoW64onWindows`.
#[cfg(windows)]
pub fn on_wine_wow64_windows() -> bool {
    win::on_wine_wow64_windows()
}

/// Whether this process is running inside `WineWoW64onWindows`.
#[cfg(not(windows))]
pub fn on_wine_wow64_windows() -> bool {
    false
}

/// Checks whether DirectPlay 8 is available for Civilization III on
/// `WineWoW64onWindows`.
#[cfg(windows)]
pub fn status() -> DirectPlayStatus {
    win::status()
}

/// Checks whether DirectPlay 8 is available for Civilization III on
/// `WineWoW64onWindows`.
#[cfg(not(windows))]
pub fn status() -> DirectPlayStatus {
    DirectPlayStatus::NotApplicable
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod win {
    use std::ffi::c_void;
    use std::path::Path;
    use std::ptr;

    use super::{DirectPlayStatus, is_explicit_path, parse_inproc_server_value};

    const HKEY_CLASSES_ROOT: usize = 0x8000_0000;
    const KEY_READ: u32 = 0x0002_0019;
    const REG_SZ: u32 = 1;
    const REG_EXPAND_SZ: u32 = 2;
    const ERROR_SUCCESS: i32 = 0;

    // CLSID_DirectPlay8Peer: {286F484D-375E-4458-A272-B138E2F80A6A}
    const DP8_PEER_INPROC_KEY: &str =
        "CLSID\\{286F484D-375E-4458-A272-B138E2F80A6A}\\InprocServer32";

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleA(name: *const u8) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const u8) -> *const c_void;
        fn ExpandEnvironmentStringsW(src: *const u16, dst: *mut u16, size: u32) -> u32;
        fn SearchPathW(
            path: *const u16,
            file_name: *const u16,
            extension: *const u16,
            buffer_len: u32,
            buffer: *mut u16,
            file_part: *mut *mut u16,
        ) -> u32;
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegOpenKeyExW(
            hkey: usize,
            sub_key: *const u16,
            options: u32,
            sam_desired: u32,
            result: *mut usize,
        ) -> i32;
        fn RegQueryValueExW(
            hkey: usize,
            value_name: *const u16,
            reserved: *mut u32,
            value_type: *mut u32,
            data: *mut u8,
            data_len: *mut u32,
        ) -> i32;
        fn RegCloseKey(hkey: usize) -> i32;
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn on_wine_wow64_windows() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| {
            // SAFETY: NUL-terminated ASCII strings; ntdll is always loaded.
            unsafe {
                let ntdll = GetModuleHandleA(c"ntdll.dll".as_ptr().cast());
                !ntdll.is_null()
                    && !GetProcAddress(ntdll, c"__wine_windows_exit_process".as_ptr().cast())
                        .is_null()
            }
        })
    }

    fn expand_env(input: &[u16]) -> Option<String> {
        // SAFETY: input is NUL-terminated UTF-16; first call queries required length.
        let needed = unsafe { ExpandEnvironmentStringsW(input.as_ptr(), ptr::null_mut(), 0) };
        if needed == 0 {
            return None;
        }
        let mut buf = vec![0u16; needed as usize];
        // SAFETY: buf has `needed` u16 elements.
        let written = unsafe { ExpandEnvironmentStringsW(input.as_ptr(), buf.as_mut_ptr(), needed) };
        if written == 0 || written > needed {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..end]))
    }

    fn read_inproc_server() -> Option<String> {
        let key_w = wide(DP8_PEER_INPROC_KEY);
        let mut hkey: usize = 0;
        // SAFETY: key_w is NUL-terminated UTF-16, hkey is valid writable storage.
        let rc = unsafe { RegOpenKeyExW(HKEY_CLASSES_ROOT, key_w.as_ptr(), 0, KEY_READ, &mut hkey) };
        if rc != ERROR_SUCCESS {
            return None;
        }
        struct KeyGuard(usize);
        impl Drop for KeyGuard {
            fn drop(&mut self) {
                // SAFETY: handle opened by RegOpenKeyExW above.
                unsafe { RegCloseKey(self.0); }
            }
        }
        let _guard = KeyGuard(hkey);

        let mut value_type: u32 = 0;
        let mut byte_len: u32 = 0;
        // SAFETY: querying required buffer size for the default value (NULL name).
        let rc = unsafe {
            RegQueryValueExW(hkey, ptr::null(), ptr::null_mut(), &mut value_type, ptr::null_mut(), &mut byte_len)
        };
        if rc != ERROR_SUCCESS || byte_len == 0 || (value_type != REG_SZ && value_type != REG_EXPAND_SZ) {
            return None;
        }
        let mut raw = vec![0u16; (byte_len as usize).div_ceil(2) + 1];
        let mut out_len = (raw.len() * 2) as u32;
        // SAFETY: raw buffer has `out_len` bytes of writable storage.
        let rc = unsafe {
            RegQueryValueExW(hkey, ptr::null(), ptr::null_mut(), &mut value_type, raw.as_mut_ptr().cast(), &mut out_len)
        };
        if rc != ERROR_SUCCESS {
            return None;
        }
        let units = ((out_len as usize) / 2).min(raw.len());
        raw.truncate(units);
        if raw.last() != Some(&0) {
            raw.push(0);
        }
        if value_type == REG_EXPAND_SZ {
            expand_env(&raw)
        } else {
            let end = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
            Some(String::from_utf16_lossy(&raw[..end]))
        }
    }

    fn dll_reachable(path: &str) -> bool {
        if is_explicit_path(path) {
            return Path::new(path).is_file();
        }
        let file_w = wide(path);
        // SAFETY: NUL-terminated UTF-16 filename; query length without writing buffer.
        let found = unsafe {
            SearchPathW(ptr::null(), file_w.as_ptr(), ptr::null(), 0, ptr::null_mut(), ptr::null_mut())
        };
        found != 0
    }

    pub fn status() -> DirectPlayStatus {
        if !on_wine_wow64_windows() {
            return DirectPlayStatus::NotApplicable;
        }
        let Some(raw) = read_inproc_server() else {
            return DirectPlayStatus::Missing;
        };
        let Some(dll) = parse_inproc_server_value(&raw) else {
            return DirectPlayStatus::Missing;
        };
        if dll_reachable(dll) {
            DirectPlayStatus::Available
        } else {
            DirectPlayStatus::Missing
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_inproc_server_values() {
        assert_eq!(parse_inproc_server_value(""), None);
        assert_eq!(parse_inproc_server_value("  \0 "), None);
        assert_eq!(parse_inproc_server_value("\"\""), None);
        assert_eq!(
            parse_inproc_server_value(r"C:\Windows\SysWOW64\dpnet.dll"),
            Some(r"C:\Windows\SysWOW64\dpnet.dll")
        );
        assert_eq!(
            parse_inproc_server_value("\"C:\\Games\\civ3r-wow64\\runtime\\native-wine\\i386-windows\\dpnet.dll\"\0"),
            Some(r"C:\Games\civ3r-wow64\runtime\native-wine\i386-windows\dpnet.dll")
        );
        assert_eq!(parse_inproc_server_value("dpnet.dll"), Some("dpnet.dll"));
    }

    #[test]
    fn classifies_explicit_paths_vs_bare_dll_names() {
        assert!(is_explicit_path(r"C:\Windows\SysWOW64\dpnet.dll"));
        assert!(is_explicit_path("runtime/native-wine/i386-windows/dpnet.dll"));
        assert!(!is_explicit_path("dpnet.dll"));
    }
}
