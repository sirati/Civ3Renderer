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
    /// Running under `WineWoW64onWindows` and `CLSID_DirectPlay8Peer`,
    /// `dplayx.dll`, the 32-bit DirectPlay 8 TCP/IP service provider, and
    /// `CoCreateInstance(CLSID_DirectPlay8Peer, IID_IDirectPlay8Peer)` all
    /// succeed.
    Available,
    /// Running under `WineWoW64onWindows`, but DirectPlay 8 is missing,
    /// partially registered, or fails COM instantiation.
    Missing,
}

#[cfg(any(windows, test))]
const REG_SZ: u32 = 1;
#[cfg(any(windows, test))]
const REG_EXPAND_SZ: u32 = 2;
#[cfg(any(windows, test))]
const ERROR_SUCCESS: i32 = 0;

/// Registry string value types accepted for `InprocServer32` default values.
#[cfg(any(windows, test))]
pub(crate) fn is_reg_string_type(value_type: u32) -> bool {
    value_type == REG_SZ || value_type == REG_EXPAND_SZ
}

/// Validates the return code, value type, and byte length from a
/// `RegQueryValueExW` call (used on both the size probe and the data read so
/// a concurrent type change cannot bypass validation).
#[cfg(any(windows, test))]
pub(crate) fn validate_reg_query(rc: i32, value_type: u32, byte_len: u32) -> bool {
    rc == ERROR_SUCCESS && byte_len > 0 && is_reg_string_type(value_type)
}

/// Outcome of the low-level Win32/COM DirectPlay 8 probe checks.
#[cfg(any(windows, test))]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProbeOutcome {
    pub on_wine_wow64: bool,
    pub peer_inproc_reachable: bool,
    pub dplayx_reachable: bool,
    pub service_provider_registered: bool,
    pub com_peer_created: bool,
}

/// Combines low-level probe results into the public [`DirectPlayStatus`].
#[cfg(any(windows, test))]
pub(crate) fn evaluate_probe(outcome: ProbeOutcome) -> DirectPlayStatus {
    if !outcome.on_wine_wow64 {
        return DirectPlayStatus::NotApplicable;
    }
    if outcome.peer_inproc_reachable
        && outcome.dplayx_reachable
        && outcome.service_provider_registered
        && outcome.com_peer_created
    {
        DirectPlayStatus::Available
    } else {
        DirectPlayStatus::Missing
    }
}

/// Decision for balancing `CoInitializeEx` without leaking COM apartment state:
/// returns `Some(true)` when `CoUninitialize` must be called on drop (`S_OK` /
/// `S_FALSE`), `Some(false)` when COM is already initialized in another
/// apartment (`RPC_E_CHANGED_MODE`), and `None` on initialization failure.
#[cfg(any(windows, test))]
pub(crate) fn com_init_decision(hr: i32) -> Option<bool> {
    const S_OK: i32 = 0;
    const S_FALSE: i32 = 1;
    const RPC_E_CHANGED_MODE: i32 = 0x8001_0106u32 as i32;
    match hr {
        S_OK | S_FALSE => Some(true),
        RPC_E_CHANGED_MODE => Some(false),
        _ => None,
    }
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

/// Maps a 32-bit COM registration pointing at `%SystemRoot%\System32\...` to
/// `%SystemRoot%\SysWOW64\...`. Under `WineWoW64onWindows`, `wine-host.exe` is
/// 64-bit and does not get native Windows WOW64 filesystem redirection on
/// `System32`, so 32-bit DirectPlay DLLs live in `SysWOW64`.
#[cfg(any(windows, test))]
pub(crate) fn wow64_system32_fallback(path: &str, system_root: Option<&str>) -> Option<String> {
    let root = system_root
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(r"C:\Windows")
        .trim_end_matches(['\\', '/']);
    let norm_path = path.replace('/', "\\");
    let norm_root = root.replace('/', "\\");
    let prefix = format!(r"{norm_root}\system32\");
    let lower_path = norm_path.to_ascii_lowercase();
    let lower_prefix = prefix.to_ascii_lowercase();
    let rest = lower_path
        .strip_prefix(&lower_prefix)
        .map(|_| &norm_path[prefix.len()..])?;
    (!rest.is_empty()).then(|| format!(r"{norm_root}\SysWOW64\{rest}"))
}

/// Returns candidate filesystem paths for a bare 32-bit DLL name across
/// `%SystemRoot%\SysWOW64` and `WINEDLLPATH` (including `i386-windows` and
/// sibling `runtime\native-wine\i386-windows` directories used by
/// `civ3r-wow64.cmd`).
#[cfg(any(windows, test))]
pub(crate) fn bare_dll_search_candidates(
    dll_name: &str,
    system_root: Option<&str>,
    winedllpath: Option<&str>,
) -> Vec<String> {
    let mut out = Vec::new();
    let root = system_root
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(r"C:\Windows")
        .trim_end_matches(['\\', '/']);
    out.push(format!(r"{root}\SysWOW64\{dll_name}"));
    if let Some(paths) = winedllpath {
        for entry in paths.split(';') {
            let trimmed = entry.trim().trim_end_matches(['\\', '/']);
            if trimmed.is_empty() {
                continue;
            }
            out.push(format!(r"{trimmed}\{dll_name}"));
            out.push(format!(r"{trimmed}\i386-windows\{dll_name}"));
            // `civ3r-wow64.cmd` sets `WINEDLLPATH=%ROOT%\dllpath`, while
            // `install-windows.ps1` stages DirectPlay DLLs in
            // `%ROOT%\runtime\native-wine\i386-windows` (and `%ROOT%\directplay`).
            if let Some(parent) = trimmed.rsplit_once(['\\', '/']).map(|(p, _)| p).filter(|p| !p.is_empty()) {
                out.push(format!(r"{parent}\runtime\native-wine\i386-windows\{dll_name}"));
            }
        }
    }
    out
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

    use super::{
        DirectPlayStatus, ERROR_SUCCESS, ProbeOutcome, REG_EXPAND_SZ, bare_dll_search_candidates,
        com_init_decision, evaluate_probe, is_explicit_path, parse_inproc_server_value,
        validate_reg_query, wow64_system32_fallback,
    };

    const HKEY_CLASSES_ROOT: usize = 0x8000_0000;
    const HKEY_LOCAL_MACHINE: usize = 0x8000_0002;
    const KEY_READ: u32 = 0x0002_0019;
    const KEY_WOW64_32KEY: u32 = 0x0200;
    const KEY_READ_32: u32 = KEY_READ | KEY_WOW64_32KEY;
    const CLSCTX_INPROC_SERVER: u32 = 1;
    const COINIT_MULTITHREADED: u32 = 0;

    // CLSID_DirectPlay8Peer: {286F484D-375E-4458-A272-B138E2F80A6A}
    const DP8_PEER_INPROC_KEY: &str =
        "CLSID\\{286F484D-375E-4458-A272-B138E2F80A6A}\\InprocServer32";
    // CLSID_DP8SP_TCPIP: {EBFE7BA0-628D-11D2-AE0F-006097B01411}
    const DP8_SP_TCPIP_INPROC_KEY: &str =
        "CLSID\\{EBFE7BA0-628D-11D2-AE0F-006097B01411}\\InprocServer32";
    // CLSID_DirectPlay: {D1EB6D20-8923-11D0-9D97-00A0C90A43CB}
    const DPLAY_INPROC_KEY: &str =
        "CLSID\\{D1EB6D20-8923-11D0-9D97-00A0C90A43CB}\\InprocServer32";
    const DP8_SERVICE_PROVIDERS_KEY: &str = "SOFTWARE\\Microsoft\\DirectPlay8\\Service Providers";

    #[repr(C)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    // Verified against MinGW dplay8.h (INITGUID).
    const CLSID_DIRECTPLAY8_PEER: Guid = Guid {
        data1: 0x286F_484D,
        data2: 0x375E,
        data3: 0x4458,
        data4: [0xA2, 0x72, 0xB1, 0x38, 0xE2, 0xF8, 0x0A, 0x6A],
    };

    const IID_IDIRECTPLAY8_PEER: Guid = Guid {
        data1: 0x5102_DACF,
        data2: 0x241B,
        data3: 0x11D3,
        data4: [0xAE, 0xA7, 0x00, 0x60, 0x97, 0xB0, 0x14, 0x11],
    };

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

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(reserved: *mut c_void, coinit: u32) -> i32;
        fn CoUninitialize();
        fn CoCreateInstance(
            rclsid: *const Guid,
            outer: *mut c_void,
            cls_context: u32,
            riid: *const Guid,
            ppv: *mut *mut c_void,
        ) -> i32;
    }

    struct KeyGuard(usize);
    impl Drop for KeyGuard {
        fn drop(&mut self) {
            // SAFETY: handle opened by RegOpenKeyExW.
            unsafe { RegCloseKey(self.0); }
        }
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

    fn key_exists_32(root: usize, sub_key: &str) -> bool {
        let key_w = wide(sub_key);
        let mut hkey: usize = 0;
        // SAFETY: key_w is NUL-terminated UTF-16, hkey is valid writable storage.
        let rc = unsafe { RegOpenKeyExW(root, key_w.as_ptr(), 0, KEY_READ_32, &mut hkey) };
        if rc != ERROR_SUCCESS {
            return false;
        }
        let _guard = KeyGuard(hkey);
        true
    }

    fn read_default_string_32(root: usize, sub_key: &str) -> Option<String> {
        let key_w = wide(sub_key);
        let mut hkey: usize = 0;
        // SAFETY: key_w is NUL-terminated UTF-16, hkey is valid writable storage.
        let rc = unsafe { RegOpenKeyExW(root, key_w.as_ptr(), 0, KEY_READ_32, &mut hkey) };
        if rc != ERROR_SUCCESS {
            return None;
        }
        let _guard = KeyGuard(hkey);

        let mut value_type: u32 = 0;
        let mut byte_len: u32 = 0;
        // SAFETY: querying required buffer size for the default value (NULL name).
        let rc = unsafe {
            RegQueryValueExW(hkey, ptr::null(), ptr::null_mut(), &mut value_type, ptr::null_mut(), &mut byte_len)
        };
        if !validate_reg_query(rc, value_type, byte_len) {
            return None;
        }
        let mut raw = vec![0u16; (byte_len as usize).div_ceil(2) + 1];
        let mut out_len = (raw.len() * 2) as u32;
        // SAFETY: raw buffer has `out_len` bytes of writable storage.
        let rc = unsafe {
            RegQueryValueExW(hkey, ptr::null(), ptr::null_mut(), &mut value_type, raw.as_mut_ptr().cast(), &mut out_len)
        };
        // Re-check value_type and byte length after the second query in case
        // the value changed between the size probe and the read.
        if !validate_reg_query(rc, value_type, out_len) {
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
        let system_root = std::env::var("SystemRoot")
            .ok()
            .or_else(|| std::env::var("WINDIR").ok());
        if is_explicit_path(path) {
            if Path::new(path).is_file() {
                return true;
            }
            if let Some(syswow64) = wow64_system32_fallback(path, system_root.as_deref()) {
                return Path::new(&syswow64).is_file();
            }
            return false;
        }
        let file_w = wide(path);
        // SAFETY: NUL-terminated UTF-16 filename; query length without writing buffer.
        let found = unsafe {
            SearchPathW(ptr::null(), file_w.as_ptr(), ptr::null(), 0, ptr::null_mut(), ptr::null_mut())
        };
        if found != 0 {
            return true;
        }
        let winedllpath = std::env::var("WINEDLLPATH").ok();
        bare_dll_search_candidates(path, system_root.as_deref(), winedllpath.as_deref())
            .into_iter()
            .any(|cand| Path::new(&cand).is_file())
    }

    fn clsid_inproc_reachable(sub_key: &str) -> bool {
        read_default_string_32(HKEY_CLASSES_ROOT, sub_key)
            .as_deref()
            .and_then(parse_inproc_server_value)
            .is_some_and(dll_reachable)
    }

    fn probe_com_peer() -> bool {
        // SAFETY: CoInitializeEx initializes COM on the calling thread; ComGuard
        // balances it only when S_OK or S_FALSE was returned.
        let hr_init = unsafe { CoInitializeEx(ptr::null_mut(), COINIT_MULTITHREADED) };
        let Some(needs_uninit) = com_init_decision(hr_init) else {
            return false;
        };
        struct ComGuard(bool);
        impl Drop for ComGuard {
            fn drop(&mut self) {
                if self.0 {
                    // SAFETY: balances the matching CoInitializeEx(S_OK | S_FALSE).
                    unsafe { CoUninitialize(); }
                }
            }
        }
        let _com = ComGuard(needs_uninit);

        let mut peer: *mut c_void = ptr::null_mut();
        // SAFETY: valid static GUIDs and writable output pointer.
        let hr = unsafe {
            CoCreateInstance(
                &CLSID_DIRECTPLAY8_PEER,
                ptr::null_mut(),
                CLSCTX_INPROC_SERVER,
                &IID_IDIRECTPLAY8_PEER,
                &mut peer,
            )
        };
        if hr < 0 || peer.is_null() {
            return false;
        }
        // SAFETY: `peer` is a live COM object implementing IUnknown; vtable slot 2
        // is `ULONG __stdcall Release(IUnknown *this)`.
        unsafe {
            let vtable = *(peer as *const *const *const c_void);
            let release: unsafe extern "system" fn(*mut c_void) -> u32 =
                std::mem::transmute(*vtable.add(2));
            release(peer);
        }
        true
    }

    pub fn status() -> DirectPlayStatus {
        let on_wine_wow64 = on_wine_wow64_windows();
        if !on_wine_wow64 {
            return DirectPlayStatus::NotApplicable;
        }
        let peer_inproc_reachable = clsid_inproc_reachable(DP8_PEER_INPROC_KEY);
        let dplayx_reachable =
            dll_reachable("dplayx.dll") || clsid_inproc_reachable(DPLAY_INPROC_KEY);
        let service_provider_registered = clsid_inproc_reachable(DP8_SP_TCPIP_INPROC_KEY)
            && key_exists_32(HKEY_LOCAL_MACHINE, DP8_SERVICE_PROVIDERS_KEY);
        let com_peer_created = if peer_inproc_reachable && dplayx_reachable && service_provider_registered {
            probe_com_peer()
        } else {
            false
        };
        evaluate_probe(ProbeOutcome {
            on_wine_wow64,
            peer_inproc_reachable,
            dplayx_reachable,
            service_provider_registered,
            com_peer_created,
        })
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

    #[test]
    fn validates_registry_query_type_and_length_on_both_calls() {
        const REG_DWORD: u32 = 4;
        assert!(validate_reg_query(ERROR_SUCCESS, REG_SZ, 18));
        assert!(validate_reg_query(ERROR_SUCCESS, REG_EXPAND_SZ, 32));
        // Non-string type (including a race where the second RegQueryValueExW
        // sees a changed type) must be rejected.
        assert!(!validate_reg_query(ERROR_SUCCESS, REG_DWORD, 4));
        assert!(!validate_reg_query(ERROR_SUCCESS, REG_SZ, 0));
        assert!(!validate_reg_query(2, REG_SZ, 18));
    }

    #[test]
    fn evaluates_all_directplay_probe_requirements() {
        let ok = ProbeOutcome {
            on_wine_wow64: true,
            peer_inproc_reachable: true,
            dplayx_reachable: true,
            service_provider_registered: true,
            com_peer_created: true,
        };
        assert_eq!(evaluate_probe(ok), DirectPlayStatus::Available);
        assert_eq!(
            evaluate_probe(ProbeOutcome { on_wine_wow64: false, ..ok }),
            DirectPlayStatus::NotApplicable
        );
        // Any single missing layer reports Missing (no false Available on
        // partial or stub InprocServer32 registration).
        assert_eq!(
            evaluate_probe(ProbeOutcome { peer_inproc_reachable: false, ..ok }),
            DirectPlayStatus::Missing
        );
        assert_eq!(
            evaluate_probe(ProbeOutcome { dplayx_reachable: false, ..ok }),
            DirectPlayStatus::Missing
        );
        assert_eq!(
            evaluate_probe(ProbeOutcome { service_provider_registered: false, ..ok }),
            DirectPlayStatus::Missing
        );
        assert_eq!(
            evaluate_probe(ProbeOutcome { com_peer_created: false, ..ok }),
            DirectPlayStatus::Missing
        );
    }

    #[test]
    fn balances_com_initialization_without_leaking_apartment_state() {
        assert_eq!(com_init_decision(0), Some(true)); // S_OK
        assert_eq!(com_init_decision(1), Some(true)); // S_FALSE
        assert_eq!(com_init_decision(0x8001_0106u32 as i32), Some(false)); // RPC_E_CHANGED_MODE
        assert_eq!(com_init_decision(0x8007_0057u32 as i32), None); // E_INVALIDARG
    }

    #[test]
    fn maps_system32_explicit_paths_to_syswow64_and_searches_winedllpath() {
        assert_eq!(
            wow64_system32_fallback(r"C:\WINDOWS\system32\dplayx.dll", Some(r"C:\Windows")),
            Some(r"C:\Windows\SysWOW64\dplayx.dll".to_string())
        );
        assert_eq!(
            wow64_system32_fallback(r"C:\Games\Civ3\dpnet.dll", Some(r"C:\Windows")),
            None
        );

        let cands = bare_dll_search_candidates(
            "dplayx.dll",
            Some(r"C:\Windows"),
            Some(r"C:\Games\Civ3\civ3r-wow64\dllpath"),
        );
        assert!(cands.iter().any(|c| c == r"C:\Windows\SysWOW64\dplayx.dll"));
        assert!(cands.iter().any(|c| c == r"C:\Games\Civ3\civ3r-wow64\dllpath\i386-windows\dplayx.dll"));
        assert!(cands
            .iter()
            .any(|c| c == r"C:\Games\Civ3\civ3r-wow64\runtime\native-wine\i386-windows\dplayx.dll"));
    }
}
