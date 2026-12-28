//! 64-bit native host Steam client bridge (`steamclient64.dll` on Windows
//! under `WineWoW64onWindows`, `steamclient.so` on Linux, `steamclient.dylib`
//! on macOS).

use std::ffi::{CStr, CString, c_char, c_void};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};

use crate::backend::{SteamBackend, SteamRuntime};
use crate::wire::{
    self, DispatchedCallback, callback_id, decode_request, encode_response, host_callback_to_win32,
};

// ---------------------------------------------------------------------------
// Platform dynamic loader (Windows LoadLibraryExW / Unix dlopen)
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod loader {
    use std::ffi::{CStr, c_void};
    use std::path::{Path, PathBuf};
    use std::ptr;

    const HKEY_CURRENT_USER: usize = 0x8000_0001;
    const KEY_READ: u32 = 0x0002_0019;
    const REG_SZ: u32 = 1;
    const REG_EXPAND_SZ: u32 = 2;
    const ERROR_SUCCESS: i32 = 0;
    const LOAD_WITH_ALTERED_SEARCH_PATH: u32 = 0x0000_0008;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const u8) -> *const c_void;
        fn FreeLibrary(module: *mut c_void) -> i32;
        fn ExpandEnvironmentStringsW(src: *const u16, dst: *mut u16, size: u32) -> u32;
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegOpenKeyExW(
            hkey: usize,
            sub_key: *const u16,
            options: u32,
            sam: u32,
            out: *mut usize,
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

    fn expand_reg_expand_sz(nul_terminated: &[u16]) -> Option<String> {
        let needed = unsafe { ExpandEnvironmentStringsW(nul_terminated.as_ptr(), ptr::null_mut(), 0) };
        if needed == 0 || needed > 32_768 {
            return None;
        }
        let mut expanded = vec![0u16; needed as usize];
        let written = unsafe {
            ExpandEnvironmentStringsW(nul_terminated.as_ptr(), expanded.as_mut_ptr(), needed)
        };
        if written == 0 || written > needed {
            return None;
        }
        let end = expanded
            .iter()
            .position(|&c| c == 0)
            .unwrap_or((written as usize).min(expanded.len()));
        Some(String::from_utf16_lossy(&expanded[..end]))
    }

    fn read_reg_string(sub_key: &str, value_name: &str) -> Option<String> {
        let key_w = wide(sub_key);
        let val_w = wide(value_name);
        let mut hkey: usize = 0;
        if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, key_w.as_ptr(), 0, KEY_READ, &mut hkey) }
            != ERROR_SUCCESS
        {
            return None;
        }
        struct Guard(usize);
        impl Drop for Guard {
            fn drop(&mut self) {
                unsafe { RegCloseKey(self.0); }
            }
        }
        let _g = Guard(hkey);
        let mut ty = 0u32;
        let mut len = 0u32;
        if unsafe {
            RegQueryValueExW(hkey, val_w.as_ptr(), ptr::null_mut(), &mut ty, ptr::null_mut(), &mut len)
        } != ERROR_SUCCESS
            || len == 0
            || (ty != REG_SZ && ty != REG_EXPAND_SZ)
        {
            return None;
        }
        let mut buf = vec![0u16; (len as usize).div_ceil(2) + 1];
        let mut out_len = (buf.len() * 2) as u32;
        if unsafe {
            RegQueryValueExW(hkey, val_w.as_ptr(), ptr::null_mut(), &mut ty, buf.as_mut_ptr().cast(), &mut out_len)
        } != ERROR_SUCCESS
            || (ty != REG_SZ && ty != REG_EXPAND_SZ)
        {
            return None;
        }
        let max_units = ((out_len as usize) / 2).min(buf.len());
        let end = buf[..max_units].iter().position(|&c| c == 0).unwrap_or(max_units);
        let raw = if ty == REG_EXPAND_SZ {
            let mut nul_buf = Vec::with_capacity(end + 1);
            nul_buf.extend_from_slice(&buf[..end]);
            nul_buf.push(0);
            expand_reg_expand_sz(&nul_buf)
                .unwrap_or_else(|| String::from_utf16_lossy(&buf[..end]))
        } else {
            String::from_utf16_lossy(&buf[..end])
        };
        let s = raw.trim().to_owned();
        (!s.is_empty()).then_some(s)
    }

    pub fn candidate_paths() -> Vec<PathBuf> {
        let mut out = Vec::new();
        if let Ok(p) = std::env::var("CIV3R_STEAMCLIENT_PATH") {
            if !p.is_empty() {
                out.push(PathBuf::from(p));
            }
        }
        if let Some(reg) = read_reg_string(r"Software\Valve\Steam\ActiveProcess", "SteamClientDll64") {
            out.push(PathBuf::from(reg));
        }
        if let Some(reg) = read_reg_string(r"Software\Valve\Steam", "SteamPath") {
            out.push(PathBuf::from(reg).join("steamclient64.dll"));
        }
        out.push(PathBuf::from(r"C:\Program Files (x86)\Steam\steamclient64.dll"));
        out.push(PathBuf::from(r"C:\Program Files\Steam\steamclient64.dll"));
        out
    }

    pub struct Library(*mut c_void);
    unsafe impl Send for Library {}

    impl Library {
        pub fn open(path: &Path) -> Option<Self> {
            let s = path.to_str()?;
            let w = wide(s);
            let h = unsafe { LoadLibraryExW(w.as_ptr(), ptr::null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
            (!h.is_null()).then_some(Self(h))
        }

        pub fn symbol(&self, name: &CStr) -> Option<*const c_void> {
            let p = unsafe { GetProcAddress(self.0, name.as_ptr().cast()) };
            (!p.is_null()).then_some(p)
        }
    }

    impl Drop for Library {
        fn drop(&mut self) {
            unsafe { FreeLibrary(self.0); }
        }
    }
}

#[cfg(unix)]
mod loader {
    use std::ffi::{CStr, CString, c_char, c_int, c_void};
    use std::path::{Path, PathBuf};

    const RTLD_NOW: c_int = 2;
    #[cfg(target_os = "macos")]
    const RTLD_LOCAL: c_int = 0x4;
    #[cfg(not(target_os = "macos"))]
    const RTLD_LOCAL: c_int = 0x0;

    unsafe extern "C" {
        fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn dlclose(handle: *mut c_void) -> c_int;
    }

    pub fn candidate_paths() -> Vec<PathBuf> {
        let mut out = Vec::new();
        if let Ok(p) = std::env::var("CIV3R_STEAMCLIENT_PATH") {
            if !p.is_empty() {
                out.push(PathBuf::from(p));
            }
        }
        #[cfg(target_os = "macos")]
        {
            if let Ok(p) = std::env::var("STEAM_COMPAT_CLIENT_INSTALL_PATH") {
                out.push(PathBuf::from(&p).join("steamclient.dylib"));
                out.push(PathBuf::from(&p).join("Steam.AppBundle/Steam/Contents/MacOS/steamclient.dylib"));
            }
            if let Ok(home) = std::env::var("HOME") {
                out.push(
                    PathBuf::from(&home)
                        .join("Library/Application Support/Steam/Steam.AppBundle/Steam/Contents/MacOS/steamclient.dylib"),
                );
            }
            out.push(PathBuf::from("/Applications/Steam.app/Contents/MacOS/steamclient.dylib"));
        }
        #[cfg(not(target_os = "macos"))]
        {
            if let Ok(p) = std::env::var("STEAM_COMPAT_CLIENT_INSTALL_PATH") {
                out.push(PathBuf::from(&p).join("linux64/steamclient.so"));
            }
            if let Ok(home) = std::env::var("HOME") {
                let h = PathBuf::from(home);
                out.push(h.join(".steam/sdk64/steamclient.so"));
                out.push(h.join(".local/share/Steam/linux64/steamclient.so"));
                out.push(h.join(".steam/root/linux64/steamclient.so"));
            }
        }
        out
    }

    pub struct Library(*mut c_void);
    unsafe impl Send for Library {}

    impl Library {
        pub fn open(path: &Path) -> Option<Self> {
            let s = CString::new(path.to_str()?).ok()?;
            let h = unsafe { dlopen(s.as_ptr(), RTLD_NOW | RTLD_LOCAL) };
            (!h.is_null()).then_some(Self(h))
        }

        pub fn symbol(&self, name: &CStr) -> Option<*const c_void> {
            let p = unsafe { dlsym(self.0, name.as_ptr()) };
            (!p.is_null()).then_some(p as *const c_void)
        }
    }

    impl Drop for Library {
        fn drop(&mut self) {
            unsafe { dlclose(self.0); }
        }
    }
}

// ---------------------------------------------------------------------------
// Native Steam client C/C++ ABI bindings (64-bit host)
// ---------------------------------------------------------------------------

type CreateInterfaceFn = unsafe extern "C" fn(*const c_char, *mut i32) -> *mut c_void;
type SteamBGetCallbackFn = unsafe extern "C" fn(i32, *mut CallbackMsg) -> bool;
type SteamFreeLastCallbackFn = unsafe extern "C" fn(i32);
type SteamGetApiCallResultFn =
    unsafe extern "C" fn(i32, u64, *mut c_void, i32, i32, *mut bool) -> bool;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CallbackMsg {
    steam_user: i32,
    callback_id: i32,
    pub_param: *mut u8,
    cub_param: i32,
}

#[inline]
unsafe fn vtable_slot(obj: *mut c_void, slot: usize) -> *const c_void {
    let vt = unsafe { *(obj as *const *const *const c_void) };
    unsafe { *vt.add(slot) }
}

/// Calls a 0-arg `CSteamID`-returning method with the platform's exact C++ ABI:
/// MSVC Win64 uses hidden `sret` (`RDX`), Unix System V / AAPCS64 returns `u64` directly.
#[inline]
unsafe fn call_steam_id_0(obj: *mut c_void, slot: usize) -> u64 {
    let f = unsafe { vtable_slot(obj, slot) };
    #[cfg(windows)]
    {
        type FnTy = unsafe extern "system" fn(*mut c_void, *mut u64) -> *mut u64;
        let func: FnTy = unsafe { std::mem::transmute(f) };
        let mut out = 0u64;
        unsafe { func(obj, &mut out) };
        out
    }
    #[cfg(unix)]
    {
        type FnTy = unsafe extern "C" fn(*mut c_void) -> u64;
        let func: FnTy = unsafe { std::mem::transmute(f) };
        unsafe { func(obj) }
    }
}

#[inline]
unsafe fn call_steam_id_i32(obj: *mut c_void, slot: usize, a: i32) -> u64 {
    let f = unsafe { vtable_slot(obj, slot) };
    #[cfg(windows)]
    {
        type FnTy = unsafe extern "system" fn(*mut c_void, *mut u64, i32) -> *mut u64;
        let func: FnTy = unsafe { std::mem::transmute(f) };
        let mut out = 0u64;
        unsafe { func(obj, &mut out, a) };
        out
    }
    #[cfg(unix)]
    {
        type FnTy = unsafe extern "C" fn(*mut c_void, i32) -> u64;
        let func: FnTy = unsafe { std::mem::transmute(f) };
        unsafe { func(obj, a) }
    }
}

#[inline]
unsafe fn call_steam_id_u64(obj: *mut c_void, slot: usize, a: u64) -> u64 {
    let f = unsafe { vtable_slot(obj, slot) };
    #[cfg(windows)]
    {
        type FnTy = unsafe extern "system" fn(*mut c_void, *mut u64, u64) -> *mut u64;
        let func: FnTy = unsafe { std::mem::transmute(f) };
        let mut out = 0u64;
        unsafe { func(obj, &mut out, a) };
        out
    }
    #[cfg(unix)]
    {
        type FnTy = unsafe extern "C" fn(*mut c_void, u64) -> u64;
        let func: FnTy = unsafe { std::mem::transmute(f) };
        unsafe { func(obj, a) }
    }
}

#[inline]
unsafe fn call_steam_id_u64_i32(obj: *mut c_void, slot: usize, a: u64, b: i32) -> u64 {
    let f = unsafe { vtable_slot(obj, slot) };
    #[cfg(windows)]
    {
        type FnTy = unsafe extern "system" fn(*mut c_void, *mut u64, u64, i32) -> *mut u64;
        let func: FnTy = unsafe { std::mem::transmute(f) };
        let mut out = 0u64;
        unsafe { func(obj, &mut out, a, b) };
        out
    }
    #[cfg(unix)]
    {
        type FnTy = unsafe extern "C" fn(*mut c_void, u64, i32) -> u64;
        let func: FnTy = unsafe { std::mem::transmute(f) };
        unsafe { func(obj, a, b) }
    }
}

unsafe fn cstr_to_string(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned()
}

struct ConnectedClient {
    _lib: loader::Library,
    b_get_callback: SteamBGetCallbackFn,
    free_last_callback: SteamFreeLastCallbackFn,
    get_api_call_result: SteamGetApiCallResultFn,
    client: *mut c_void,
    pipe: i32,
    user_handle: i32,
    user: *mut c_void,
    friends: *mut c_void,
    matchmaking: *mut c_void,
    networking: *mut c_void,
    utils: *mut c_void,
}

unsafe impl Send for ConnectedClient {}

const MAX_CALLBACK_BYTES: usize = 1024 * 1024;

/// Expands `%VAR%` environment placeholders (matching `REG_EXPAND_SZ` semantics)
/// using `lookup`; unknown variables are preserved verbatim.
#[cfg_attr(not(test), allow(dead_code))]
fn expand_percent_vars_with(input: &str, mut lookup: impl FnMut(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after_start = &rest[start + 1..];
        let Some(end) = after_start.find('%') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let name = &after_start[..end];
        if name.is_empty() {
            out.push('%');
        } else if let Some(val) = lookup(name) {
            out.push_str(&val);
        } else {
            out.push('%');
            out.push_str(name);
            out.push('%');
        }
        rest = &after_start[end + 1..];
    }
    out.push_str(rest);
    out
}

/// Fetches an async `Steam_GetAPICallResult` payload using the exact byte count
/// `cub` from `SteamAPICallCompleted_t` (falling back to `host_callback_size`
/// only when `cub == 0`), never inflating small structs like 4-byte
/// `LobbyMatchList_t` or 12-byte Unix `LobbyCreated_t`.
fn fetch_api_call_result(
    inner_id: i32,
    async_call: u64,
    cub: usize,
    unix_pack4: bool,
    get_result: impl FnOnce(&mut [u8], i32, &mut bool) -> bool,
) -> Option<DispatchedCallback> {
    let req_size = if cub > 0 {
        cub
    } else {
        wire::host_callback_size(inner_id, unix_pack4).unwrap_or(0)
    };
    if req_size > MAX_CALLBACK_BYTES {
        log::warn!(
            "civ3-steam: ignoring oversize async callback_id={inner_id} ({req_size} bytes)"
        );
        return None;
    }
    let mut buf = vec![0u8; req_size];
    let mut failed = false;
    let ok = get_result(&mut buf, inner_id, &mut failed);
    if !ok {
        failed = true;
    }
    let payload_win32 = host_callback_to_win32(inner_id, &buf, unix_pack4).unwrap_or_else(|| {
        if failed {
            vec![0u8; wire::host_callback_size(inner_id, false).unwrap_or(req_size)]
        } else {
            buf
        }
    });
    Some(DispatchedCallback {
        callback_id: inner_id,
        async_call,
        io_failure: failed,
        payload_win32,
    })
}

/// RAII guard that releases `user_handle` and `pipe` before `loader::Library`
/// drops if `ConnectedClient::connect` fails mid-way.
struct ConnectionGuard {
    client: *mut c_void,
    pipe: i32,
    user_handle: i32,
}

impl ConnectionGuard {
    fn disarm(&mut self) {
        self.pipe = 0;
        self.user_handle = 0;
    }
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        if self.client.is_null() || self.pipe == 0 {
            return;
        }
        unsafe {
            if self.user_handle != 0 {
                let rel_user: unsafe extern "C" fn(*mut c_void, i32, i32) =
                    std::mem::transmute(vtable_slot(self.client, 4));
                rel_user(self.client, self.pipe, self.user_handle);
            }
            let rel_pipe: unsafe extern "C" fn(*mut c_void, i32) -> bool =
                std::mem::transmute(vtable_slot(self.client, 1));
            let _ = rel_pipe(self.client, self.pipe);
        }
    }
}

impl ConnectedClient {
    fn connect(app_id: u32) -> Option<Self> {
        let app_id = if app_id == 0 { crate::CIV3_APP_ID } else { app_id };
        // Never call `std::env::set_var` here: by the time `SteamAPI_Init`
        // runs, Wine and `civ3r-native` have already spawned worker threads,
        // so mutating the process environment is UB on Unix. All launchers
        // export `SteamAppId` / `SteamGameId` before exec; warn if absent.
        if std::env::var_os("SteamAppId").is_none()
            && !std::path::Path::new("steam_appid.txt").is_file()
        {
            log::warn!(
                "civ3-steam: SteamAppId is not set in environment and steam_appid.txt is absent; set SteamAppId={app_id} SteamGameId={app_id} before launching"
            );
        }

        let mut loaded: Option<(PathBuf, loader::Library)> = None;
        for path in loader::candidate_paths() {
            if !path.is_file() {
                continue;
            }
            if let Some(lib) = loader::Library::open(&path) {
                log::info!("civ3-steam: loaded host Steam client library {}", path.display());
                loaded = Some((path, lib));
                break;
            }
        }
        let Some((path, lib)) = loaded else {
            log::warn!(
                "civ3-steam: no host Steam client library found (checked {:?})",
                loader::candidate_paths()
            );
            return None;
        };

        let create_iface: CreateInterfaceFn = unsafe { std::mem::transmute(lib.symbol(c"CreateInterface")?) };
        let b_get_callback: SteamBGetCallbackFn =
            unsafe { std::mem::transmute(lib.symbol(c"Steam_BGetCallback")?) };
        let free_last_callback: SteamFreeLastCallbackFn =
            unsafe { std::mem::transmute(lib.symbol(c"Steam_FreeLastCallback")?) };
        let get_api_call_result: SteamGetApiCallResultFn =
            unsafe { std::mem::transmute(lib.symbol(c"Steam_GetAPICallResult")?) };

        let mut rc = 0i32;
        let client = unsafe { create_iface(c"SteamClient017".as_ptr(), &mut rc) };
        if client.is_null() {
            log::warn!("civ3-steam: CreateInterface(SteamClient017) failed on {} (rc={rc})", path.display());
            return None;
        }

        // ISteamClient017 slots verified from steam_api.dll:
        //   0: CreateSteamPipe() -> HSteamPipe
        //   1: ReleaseSteamPipe(HSteamPipe) -> bool
        //   2: ConnectToGlobalUser(HSteamPipe) -> HSteamUser
        //   4: ReleaseUser(HSteamPipe, HSteamUser)
        //   5: GetISteamUser(HSteamUser, HSteamPipe, "SteamUser018")
        //   8: GetISteamFriends(HSteamUser, HSteamPipe, "SteamFriends015")
        //   9: GetISteamUtils(HSteamPipe, "SteamUtils007")
        //  10: GetISteamMatchmaking(HSteamUser, HSteamPipe, "SteamMatchMaking009")
        //  16: GetISteamNetworking(HSteamUser, HSteamPipe, "SteamNetworking005")
        let pipe: i32 = unsafe {
            let f: unsafe extern "C" fn(*mut c_void) -> i32 = std::mem::transmute(vtable_slot(client, 0));
            f(client)
        };
        if pipe == 0 {
            log::warn!("civ3-steam: CreateSteamPipe returned 0 (is the host Steam client running?)");
            return None;
        }
        // Declared after `lib` so `guard` releases handles before `lib` unloads.
        let mut guard = ConnectionGuard { client, pipe, user_handle: 0 };

        let user_handle: i32 = unsafe {
            let f: unsafe extern "C" fn(*mut c_void, i32) -> i32 = std::mem::transmute(vtable_slot(client, 2));
            f(client, pipe)
        };
        if user_handle == 0 {
            log::warn!("civ3-steam: ConnectToGlobalUser returned 0 (is Steam logged in?)");
            return None;
        }
        guard.user_handle = user_handle;

        let get_iface = |slot: usize, ver: &CStr| -> *mut c_void {
            unsafe {
                let f: unsafe extern "C" fn(*mut c_void, i32, i32, *const c_char) -> *mut c_void =
                    std::mem::transmute(vtable_slot(client, slot));
                f(client, user_handle, pipe, ver.as_ptr())
            }
        };
        let user = get_iface(5, c"SteamUser018");
        let friends = get_iface(8, c"SteamFriends015");
        let matchmaking = get_iface(10, c"SteamMatchMaking009");
        let networking = get_iface(16, c"SteamNetworking005");
        let utils: *mut c_void = unsafe {
            let f: unsafe extern "C" fn(*mut c_void, i32, *const c_char) -> *mut c_void =
                std::mem::transmute(vtable_slot(client, 9));
            f(client, pipe, c"SteamUtils007".as_ptr())
        };
        if user.is_null() || friends.is_null() || matchmaking.is_null() || networking.is_null() {
            log::warn!("civ3-steam: one or more required Steam interfaces returned null");
            return None;
        }

        guard.disarm();
        log::info!("civ3-steam: connected to native Steam client (pipe={pipe}, user={user_handle})");
        Some(Self {
            _lib: lib,
            b_get_callback,
            free_last_callback,
            get_api_call_result,
            client,
            pipe,
            user_handle,
            user,
            friends,
            matchmaking,
            networking,
            utils,
        })
    }

    fn disconnect(&mut self) {
        if self.client.is_null() || self.pipe == 0 {
            return;
        }
        unsafe {
            if self.user_handle != 0 {
                let rel_user: unsafe extern "C" fn(*mut c_void, i32, i32) =
                    std::mem::transmute(vtable_slot(self.client, 4));
                rel_user(self.client, self.pipe, self.user_handle);
                self.user_handle = 0;
            }
            let rel_pipe: unsafe extern "C" fn(*mut c_void, i32) -> bool =
                std::mem::transmute(vtable_slot(self.client, 1));
            let _ = rel_pipe(self.client, self.pipe);
            self.pipe = 0;
        }
    }
}

impl Drop for ConnectedClient {
    fn drop(&mut self) {
        self.disconnect();
    }
}

/// Real native-host Steamworks backend.
#[derive(Default)]
pub struct NativeSteamBackend {
    conn: Option<ConnectedClient>,
}

impl NativeSteamBackend {
    pub fn new() -> Self {
        Self::default()
    }

    fn poll_one_after_run_frame(conn: &mut ConnectedClient) -> Option<DispatchedCallback> {
        let unix_pack4 = cfg!(unix);
        // Drain unknown/internal Steam callbacks until we hit one Civ3 handles
        // or the queue is empty.
        for _ in 0..256 {
            let mut msg = CallbackMsg {
                steam_user: 0,
                callback_id: 0,
                pub_param: std::ptr::null_mut(),
                cub_param: 0,
            };
            if !unsafe { (conn.b_get_callback)(conn.pipe, &mut msg) } {
                return None;
            }
            let raw_bytes: Vec<u8> = if !msg.pub_param.is_null() && msg.cub_param > 0 {
                unsafe { std::slice::from_raw_parts(msg.pub_param, msg.cub_param as usize) }.to_vec()
            } else {
                Vec::new()
            };
            let cb_id = msg.callback_id;
            unsafe { (conn.free_last_callback)(conn.pipe) };

            if cb_id == callback_id::STEAM_API_CALL_COMPLETED {
                if raw_bytes.len() < 16 {
                    continue;
                }
                let async_call = u64::from_le_bytes(raw_bytes[0..8].try_into().unwrap());
                let inner_id = i32::from_le_bytes(raw_bytes[8..12].try_into().unwrap());
                let cub = u32::from_le_bytes(raw_bytes[12..16].try_into().unwrap()) as usize;
                let pipe = conn.pipe;
                let get_api_call_result = conn.get_api_call_result;
                if let Some(cb) = fetch_api_call_result(
                    inner_id,
                    async_call,
                    cub,
                    unix_pack4,
                    |buf, cb_id, failed| {
                        let mut dummy = [0u8; 1];
                        let ptr = if buf.is_empty() {
                            dummy.as_mut_ptr()
                        } else {
                            buf.as_mut_ptr()
                        };
                        unsafe {
                            (get_api_call_result)(
                                pipe,
                                async_call,
                                ptr.cast(),
                                buf.len() as i32,
                                cb_id,
                                failed,
                            )
                        }
                    },
                ) {
                    return Some(cb);
                }
                continue;
            }

            if let Some(payload_win32) = host_callback_to_win32(cb_id, &raw_bytes, unix_pack4) {
                return Some(DispatchedCallback {
                    callback_id: cb_id,
                    async_call: 0,
                    io_failure: false,
                    payload_win32,
                });
            }
        }
        None
    }
}

impl SteamBackend for NativeSteamBackend {
    fn init(&mut self, app_id: u32) -> bool {
        if self.conn.is_some() {
            return true;
        }
        self.conn = ConnectedClient::connect(app_id);
        self.conn.is_some()
    }

    fn shutdown(&mut self) {
        self.conn = None;
    }

    fn poll_callback(&mut self) -> Option<DispatchedCallback> {
        let conn = self.conn.as_mut()?;
        if !conn.utils.is_null() {
            // ISteamUtils007 slot 14 (+0x38 on 32-bit): RunFrame().
            unsafe {
                let f: unsafe extern "C" fn(*mut c_void) = std::mem::transmute(vtable_slot(conn.utils, 14));
                f(conn.utils);
            }
        }
        Self::poll_one_after_run_frame(conn)
    }

    fn poll_callbacks_batch(&mut self, max_count: u32) -> Vec<DispatchedCallback> {
        let Some(conn) = self.conn.as_mut() else {
            return Vec::new();
        };
        let cap = (max_count as usize).min(128);
        if cap == 0 {
            return Vec::new();
        }
        if !conn.utils.is_null() {
            // RunFrame() once per batch instead of once per callback.
            unsafe {
                let f: unsafe extern "C" fn(*mut c_void) = std::mem::transmute(vtable_slot(conn.utils, 14));
                f(conn.utils);
            }
        }
        let mut out = Vec::new();
        for _ in 0..cap {
            let Some(cb) = Self::poll_one_after_run_frame(conn) else {
                break;
            };
            out.push(cb);
        }
        out
    }

    fn b_logged_on(&mut self) -> bool {
        let Some(c) = &self.conn else { return false };
        unsafe {
            let f: unsafe extern "C" fn(*mut c_void) -> bool = std::mem::transmute(vtable_slot(c.user, 1));
            f(c.user)
        }
    }

    fn get_steam_id(&mut self) -> u64 {
        let Some(c) = &self.conn else { return 0 };
        unsafe { call_steam_id_0(c.user, 2) }
    }

    fn start_voice_recording(&mut self) {
        let Some(c) = &self.conn else { return };
        unsafe {
            let f: unsafe extern "C" fn(*mut c_void) = std::mem::transmute(vtable_slot(c.user, 7));
            f(c.user);
        }
    }

    fn stop_voice_recording(&mut self) {
        let Some(c) = &self.conn else { return };
        unsafe {
            let f: unsafe extern "C" fn(*mut c_void) = std::mem::transmute(vtable_slot(c.user, 8));
            f(c.user);
        }
    }

    fn get_available_voice(&mut self, desired_sample_rate: u32) -> (u32, u32, u32) {
        let Some(c) = &self.conn else { return (1, 0, 0) };
        let mut comp = 0u32;
        let mut uncomp = 0u32;
        let res = unsafe {
            let f: unsafe extern "C" fn(*mut c_void, *mut u32, *mut u32, u32) -> u32 =
                std::mem::transmute(vtable_slot(c.user, 9));
            f(c.user, &mut comp, &mut uncomp, desired_sample_rate)
        };
        (res, comp, uncomp)
    }

    fn get_voice(&mut self, want_compressed: bool, max_dest: u32) -> (u32, Vec<u8>) {
        let Some(c) = &self.conn else { return (1, Vec::new()) };
        let cap = (max_dest as usize).min(65536);
        let mut buf = vec![0u8; cap];
        let mut written = 0u32;
        let res = unsafe {
            let f: unsafe extern "C" fn(
                *mut c_void,
                bool,
                *mut c_void,
                u32,
                *mut u32,
                bool,
                *mut c_void,
                u32,
                *mut u32,
                u32,
            ) -> u32 = std::mem::transmute(vtable_slot(c.user, 10));
            f(
                c.user,
                want_compressed,
                buf.as_mut_ptr().cast(),
                cap as u32,
                &mut written,
                false,
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                0,
            )
        };
        buf.truncate((written as usize).min(cap));
        (res, buf)
    }

    fn decompress_voice(&mut self, compressed: &[u8], max_dest: u32, desired_sample_rate: u32) -> (u32, Vec<u8>) {
        let Some(c) = &self.conn else { return (1, Vec::new()) };
        let cap = (max_dest as usize).min(262144);
        let mut buf = vec![0u8; cap];
        let mut written = 0u32;
        let res = unsafe {
            let f: unsafe extern "C" fn(*mut c_void, *const c_void, u32, *mut c_void, u32, *mut u32, u32) -> u32 =
                std::mem::transmute(vtable_slot(c.user, 11));
            f(
                c.user,
                compressed.as_ptr().cast(),
                compressed.len() as u32,
                buf.as_mut_ptr().cast(),
                cap as u32,
                &mut written,
                desired_sample_rate,
            )
        };
        buf.truncate((written as usize).min(cap));
        (res, buf)
    }

    fn get_persona_name(&mut self) -> String {
        let Some(c) = &self.conn else { return String::new() };
        unsafe {
            let f: unsafe extern "C" fn(*mut c_void) -> *const c_char =
                std::mem::transmute(vtable_slot(c.friends, 0));
            cstr_to_string(f(c.friends))
        }
    }

    fn get_friend_persona_name(&mut self, steam_id: u64) -> String {
        let Some(c) = &self.conn else { return String::new() };
        unsafe {
            let f: unsafe extern "C" fn(*mut c_void, u64) -> *const c_char =
                std::mem::transmute(vtable_slot(c.friends, 7));
            cstr_to_string(f(c.friends, steam_id))
        }
    }

    fn request_lobby_list(&mut self) -> u64 {
        let Some(c) = &self.conn else { return 0 };
        unsafe {
            let f: unsafe extern "C" fn(*mut c_void) -> u64 =
                std::mem::transmute(vtable_slot(c.matchmaking, 4));
            f(c.matchmaking)
        }
    }

    fn get_lobby_by_index(&mut self, index: i32) -> u64 {
        let Some(c) = &self.conn else { return 0 };
        unsafe { call_steam_id_i32(c.matchmaking, 12, index) }
    }

    fn create_lobby(&mut self, lobby_type: i32, max_members: i32) -> u64 {
        let Some(c) = &self.conn else { return 0 };
        unsafe {
            let f: unsafe extern "C" fn(*mut c_void, i32, i32) -> u64 =
                std::mem::transmute(vtable_slot(c.matchmaking, 13));
            f(c.matchmaking, lobby_type, max_members)
        }
    }

    fn join_lobby(&mut self, lobby_id: u64) -> u64 {
        let Some(c) = &self.conn else { return 0 };
        unsafe {
            let f: unsafe extern "C" fn(*mut c_void, u64) -> u64 =
                std::mem::transmute(vtable_slot(c.matchmaking, 14));
            f(c.matchmaking, lobby_id)
        }
    }

    fn leave_lobby(&mut self, lobby_id: u64) {
        let Some(c) = &self.conn else { return };
        unsafe {
            let f: unsafe extern "C" fn(*mut c_void, u64) =
                std::mem::transmute(vtable_slot(c.matchmaking, 15));
            f(c.matchmaking, lobby_id);
        }
    }

    fn get_num_lobby_members(&mut self, lobby_id: u64) -> i32 {
        let Some(c) = &self.conn else { return 0 };
        unsafe {
            let f: unsafe extern "C" fn(*mut c_void, u64) -> i32 =
                std::mem::transmute(vtable_slot(c.matchmaking, 17));
            f(c.matchmaking, lobby_id)
        }
    }

    fn get_lobby_member_by_index(&mut self, lobby_id: u64, member_index: i32) -> u64 {
        let Some(c) = &self.conn else { return 0 };
        unsafe { call_steam_id_u64_i32(c.matchmaking, 18, lobby_id, member_index) }
    }

    fn get_lobby_data(&mut self, lobby_id: u64, key: &str) -> String {
        let Some(c) = &self.conn else { return String::new() };
        let Ok(k) = CString::new(key) else { return String::new() };
        unsafe {
            let f: unsafe extern "C" fn(*mut c_void, u64, *const c_char) -> *const c_char =
                std::mem::transmute(vtable_slot(c.matchmaking, 19));
            cstr_to_string(f(c.matchmaking, lobby_id, k.as_ptr()))
        }
    }

    fn set_lobby_data(&mut self, lobby_id: u64, key: &str, value: &str) -> bool {
        let Some(c) = &self.conn else { return false };
        let (Ok(k), Ok(v)) = (CString::new(key), CString::new(value)) else { return false };
        unsafe {
            let f: unsafe extern "C" fn(*mut c_void, u64, *const c_char, *const c_char) -> bool =
                std::mem::transmute(vtable_slot(c.matchmaking, 20));
            f(c.matchmaking, lobby_id, k.as_ptr(), v.as_ptr())
        }
    }

    fn get_lobby_member_data(&mut self, lobby_id: u64, user_id: u64, key: &str) -> String {
        let Some(c) = &self.conn else { return String::new() };
        let Ok(k) = CString::new(key) else { return String::new() };
        unsafe {
            let f: unsafe extern "C" fn(*mut c_void, u64, u64, *const c_char) -> *const c_char =
                std::mem::transmute(vtable_slot(c.matchmaking, 24));
            cstr_to_string(f(c.matchmaking, lobby_id, user_id, k.as_ptr()))
        }
    }

    fn set_lobby_member_data(&mut self, lobby_id: u64, key: &str, value: &str) {
        let Some(c) = &self.conn else { return };
        let (Ok(k), Ok(v)) = (CString::new(key), CString::new(value)) else { return };
        unsafe {
            let f: unsafe extern "C" fn(*mut c_void, u64, *const c_char, *const c_char) =
                std::mem::transmute(vtable_slot(c.matchmaking, 25));
            f(c.matchmaking, lobby_id, k.as_ptr(), v.as_ptr());
        }
    }

    fn send_lobby_chat_msg(&mut self, lobby_id: u64, body: &[u8]) -> bool {
        let Some(c) = &self.conn else { return false };
        unsafe {
            let f: unsafe extern "C" fn(*mut c_void, u64, *const c_void, i32) -> bool =
                std::mem::transmute(vtable_slot(c.matchmaking, 26));
            f(c.matchmaking, lobby_id, body.as_ptr().cast(), body.len() as i32)
        }
    }

    fn get_lobby_chat_entry(&mut self, lobby_id: u64, chat_id: i32, max_bytes: u32) -> (i32, u64, i32, Vec<u8>) {
        let Some(c) = &self.conn else { return (0, 0, 0, Vec::new()) };
        let cap = (max_bytes as usize).min(65536);
        let mut buf = vec![0u8; cap];
        let mut user_id = 0u64;
        let mut entry_type = 0i32;
        let n = unsafe {
            let f: unsafe extern "C" fn(*mut c_void, u64, i32, *mut u64, *mut c_void, i32, *mut i32) -> i32 =
                std::mem::transmute(vtable_slot(c.matchmaking, 27));
            f(c.matchmaking, lobby_id, chat_id, &mut user_id, buf.as_mut_ptr().cast(), cap as i32, &mut entry_type)
        };
        let take = n.max(0) as usize;
        buf.truncate(take.min(cap));
        (n, user_id, entry_type, buf)
    }

    fn get_lobby_member_limit(&mut self, lobby_id: u64) -> i32 {
        let Some(c) = &self.conn else { return 0 };
        unsafe {
            let f: unsafe extern "C" fn(*mut c_void, u64) -> i32 =
                std::mem::transmute(vtable_slot(c.matchmaking, 32));
            f(c.matchmaking, lobby_id)
        }
    }

    fn set_lobby_joinable(&mut self, lobby_id: u64, joinable: bool) -> bool {
        let Some(c) = &self.conn else { return false };
        unsafe {
            let f: unsafe extern "C" fn(*mut c_void, u64, bool) -> bool =
                std::mem::transmute(vtable_slot(c.matchmaking, 34));
            f(c.matchmaking, lobby_id, joinable)
        }
    }

    fn get_lobby_owner(&mut self, lobby_id: u64) -> u64 {
        let Some(c) = &self.conn else { return 0 };
        unsafe { call_steam_id_u64(c.matchmaking, 35, lobby_id) }
    }

    fn send_p2p_packet(&mut self, remote_id: u64, send_type: i32, channel: i32, data: &[u8]) -> bool {
        let Some(c) = &self.conn else { return false };
        unsafe {
            let f: unsafe extern "C" fn(*mut c_void, u64, *const c_void, u32, i32, i32) -> bool =
                std::mem::transmute(vtable_slot(c.networking, 0));
            f(c.networking, remote_id, data.as_ptr().cast(), data.len() as u32, send_type, channel)
        }
    }

    fn is_p2p_packet_available(&mut self, channel: i32) -> (bool, u32) {
        let Some(c) = &self.conn else { return (false, 0) };
        let mut msg_size = 0u32;
        let ok = unsafe {
            let f: unsafe extern "C" fn(*mut c_void, *mut u32, i32) -> bool =
                std::mem::transmute(vtable_slot(c.networking, 1));
            f(c.networking, &mut msg_size, channel)
        };
        (ok, msg_size)
    }

    fn read_p2p_packet(&mut self, max_bytes: u32, channel: i32) -> (bool, u64, Vec<u8>) {
        let Some(c) = &self.conn else { return (false, 0, Vec::new()) };
        let cap = (max_bytes as usize).min(1024 * 1024);
        let mut buf = vec![0u8; cap];
        let mut msg_size = 0u32;
        let mut remote_id = 0u64;
        let ok = unsafe {
            let f: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, *mut u32, *mut u64, i32) -> bool =
                std::mem::transmute(vtable_slot(c.networking, 2));
            f(c.networking, buf.as_mut_ptr().cast(), cap as u32, &mut msg_size, &mut remote_id, channel)
        };
        if ok {
            buf.truncate((msg_size as usize).min(cap));
        } else {
            buf.clear();
        }
        (ok, remote_id, buf)
    }

    fn accept_p2p_session_with_user(&mut self, remote_id: u64) -> bool {
        let Some(c) = &self.conn else { return false };
        unsafe {
            let f: unsafe extern "C" fn(*mut c_void, u64) -> bool =
                std::mem::transmute(vtable_slot(c.networking, 3));
            f(c.networking, remote_id)
        }
    }

    fn close_p2p_session_with_user(&mut self, remote_id: u64) -> bool {
        let Some(c) = &self.conn else { return false };
        unsafe {
            let f: unsafe extern "C" fn(*mut c_void, u64) -> bool =
                std::mem::transmute(vtable_slot(c.networking, 4));
            f(c.networking, remote_id)
        }
    }
}

static RUNTIME: LazyLock<Mutex<SteamRuntime<NativeSteamBackend>>> =
    LazyLock::new(|| Mutex::new(SteamRuntime::new(NativeSteamBackend::new())));

/// Entry point called by `civ3r-native` on `CALL_STEAM`.
pub fn dispatch_wire(req_bytes: &[u8]) -> Option<Vec<u8>> {
    let req = decode_request(req_bytes)?;
    let mut rt = RUNTIME.lock().ok()?;
    let resp = rt.dispatch(req);
    Some(encode_response(&resp))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn poll_callback_uses_exact_cub_without_inflating_small_structs() {
        // LobbyMatchList_t is 4 bytes: must pass 4, never 16.
        let mut requested_len = 0usize;
        let cb = fetch_api_call_result(
            callback_id::LOBBY_MATCH_LIST,
            77,
            4,
            true,
            |buf, id, failed| {
                assert_eq!(id, callback_id::LOBBY_MATCH_LIST);
                requested_len = buf.len();
                buf.copy_from_slice(&5u32.to_le_bytes());
                *failed = false;
                true
            },
        )
        .expect("dispatched");
        assert_eq!(requested_len, 4);
        assert_eq!(cb.async_call, 77);
        assert!(!cb.io_failure);
        assert_eq!(cb.payload_win32, 5u32.to_le_bytes());

        // Unix pack(4) LobbyCreated_t is 12 bytes: must pass 12 and repack to 16-byte Win32 pack(8).
        let mut unix_len = 0usize;
        let created = fetch_api_call_result(
            callback_id::LOBBY_CREATED,
            88,
            12,
            true,
            |buf, id, failed| {
                assert_eq!(id, callback_id::LOBBY_CREATED);
                unix_len = buf.len();
                buf[0..4].copy_from_slice(&1u32.to_le_bytes());
                buf[4..12].copy_from_slice(&0x0186_0000_0000_0042u64.to_le_bytes());
                *failed = false;
                true
            },
        )
        .expect("dispatched");
        assert_eq!(unix_len, 12);
        assert_eq!(created.payload_win32.len(), 16);
        assert_eq!(
            u64::from_le_bytes(created.payload_win32[8..16].try_into().unwrap()),
            0x0186_0000_0000_0042
        );
    }

    #[test]
    fn poll_callback_rejects_oversize_cub_and_handles_io_failure() {
        assert!(
            fetch_api_call_result(
                callback_id::LOBBY_CREATED,
                99,
                MAX_CALLBACK_BYTES + 1,
                true,
                |_, _, _| panic!("must not invoke FFI on oversize cub"),
            )
            .is_none()
        );

        let failed = fetch_api_call_result(
            callback_id::LOBBY_ENTER,
            100,
            20,
            true,
            |_, _, io_fail| {
                *io_fail = true;
                false
            },
        )
        .expect("failed call result still delivered");
        assert!(failed.io_failure);
        assert_eq!(failed.payload_win32.len(), 24);
    }

    #[test]
    fn reg_expand_sz_percent_expansion_resolves_variables_and_preserves_unknown() {
        let expanded = expand_percent_vars_with(
            r"%ProgramFiles(x86)%\Steam\steamclient64.dll",
            |name| match name {
                "ProgramFiles(x86)" => Some(r"C:\Program Files (x86)".to_owned()),
                _ => None,
            },
        );
        assert_eq!(expanded, r"C:\Program Files (x86)\Steam\steamclient64.dll");

        assert_eq!(
            expand_percent_vars_with(r"%MISSING%\100%%", |_| None),
            r"%MISSING%\100%"
        );
    }
}
