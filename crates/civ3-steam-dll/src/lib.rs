//! 32-bit Windows `steam_api.dll` replacement for Civilization III: Conquests.
//!
//! Exports the 13 C functions imported by Steam `Civ3Conquests.exe` and forwards
//! Steamworks calls through `civ3r_native.dll` (`CALL_STEAM`) to the host's
//! native 64-bit Steam client (`steamclient64.dll` on Windows under
//! `WineWoW64onWindows`, `steamclient.so` on Linux, `steamclient.dylib` on
//! macOS).
//!
//! When `civ3r_native.dll` is not loaded (for example, launching Civ3 without
//! Civ3Renderer), falls back transparently to `steam_api_orig.dll` if present.

pub mod client;
#[cfg(all(windows, target_arch = "x86"))]
pub mod vtables;

#[cfg(all(windows, target_arch = "x86"))]
#[global_allocator]
static ALLOCATOR: inproc::alloc::PrivateHeap = inproc::alloc::PrivateHeap::new();

#[cfg(all(windows, target_arch = "x86"))]
mod exports {
    use std::ffi::c_void;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::{LazyLock, Mutex, OnceLock};

    use civ3_steam::CIV3_APP_ID;
    use civ3_steam::wire::{Request, Response};

    use crate::client;
    use crate::vtables;

    const K_ECALLBACK_FLAG_REGISTERED: u8 = 0x01;

    /// 32-bit MSVC `CCallbackBase` layout verified from `Civ3Conquests.exe`
    /// (`0x684754`, `0x4885a0`, `0x49b004`):
    /// - `vtable[0]`: `void Run(void *pvParam, bool bIOFailure, SteamAPICall_t hSteamAPICall)` (`ret 0x10`)
    /// - `vtable[1]`: `void Run(void *pvParam)` (`ret 0x04`)
    /// - `vtable[2]`: `int GetCallbackSizeBytes()`
    #[repr(C)]
    struct CCallbackBase {
        vtable: *const CCallbackBaseVtable,
        callback_flags: u8,
        _pad: [u8; 3],
        callback_id: i32,
    }

    #[repr(C)]
    struct CCallbackBaseVtable {
        run_call_result: unsafe extern "thiscall" fn(*mut CCallbackBase, *mut c_void, u8, u32, u32),
        run_callback: unsafe extern "thiscall" fn(*mut CCallbackBase, *mut c_void),
        get_callback_size_bytes: unsafe extern "thiscall" fn(*mut CCallbackBase) -> i32,
    }

    #[derive(Default)]
    struct CallbackRegistry {
        /// Regular callbacks: `(ptr as usize, callback_id)`
        callbacks: Vec<(usize, i32)>,
        /// Async call results: `(ptr as usize, async_call)`
        call_results: Vec<(usize, u64)>,
    }

    static REGISTRY: LazyLock<Mutex<CallbackRegistry>> =
        LazyLock::new(|| Mutex::new(CallbackRegistry::default()));

    // Optional pass-through to `steam_api_orig.dll` when running without `civ3r_native.dll`.
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryA(name: *const u8) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const u8) -> *const c_void;
    }

    struct OrigDll(*mut c_void);
    unsafe impl Send for OrigDll {}
    unsafe impl Sync for OrigDll {}

    static ORIG: OnceLock<Option<OrigDll>> = OnceLock::new();

    fn orig_sym(name: &std::ffi::CStr) -> Option<*const c_void> {
        let m = ORIG
            .get_or_init(|| {
                let h = unsafe { LoadLibraryA(c"steam_api_orig.dll".as_ptr().cast()) };
                (!h.is_null()).then_some(OrigDll(h))
            })
            .as_ref()?;
        let p = unsafe { GetProcAddress(m.0, name.as_ptr().cast()) };
        (!p.is_null()).then_some(p)
    }

    #[inline]
    fn use_native() -> bool {
        client::is_available()
    }

    #[inline]
    fn guard<T>(fallback: T, f: impl FnOnce() -> T) -> T {
        catch_unwind(AssertUnwindSafe(f)).unwrap_or(fallback)
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn SteamAPI_RestartAppIfNecessary(own_app_id: u32) -> u8 {
        guard(0, || {
            if !use_native() {
                if let Some(p) = orig_sym(c"SteamAPI_RestartAppIfNecessary") {
                    let f: unsafe extern "C" fn(u32) -> u8 = unsafe { std::mem::transmute(p) };
                    return unsafe { f(own_app_id) };
                }
            }
            0
        })
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn SteamAPI_Init() -> u8 {
        guard(0, || {
            if !use_native() {
                if let Some(p) = orig_sym(c"SteamAPI_Init") {
                    let f: unsafe extern "C" fn() -> u8 = unsafe { std::mem::transmute(p) };
                    return unsafe { f() };
                }
                return 0;
            }
            match client::call(&Request::Init { app_id: CIV3_APP_ID }) {
                Some(Response::Bool(ok)) => u8::from(ok),
                _ => 0,
            }
        })
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn SteamAPI_Shutdown() {
        guard((), || {
            if !use_native() {
                if let Some(p) = orig_sym(c"SteamAPI_Shutdown") {
                    let f: unsafe extern "C" fn() = unsafe { std::mem::transmute(p) };
                    unsafe { f() };
                }
                return;
            }
            let _ = client::call(&Request::Shutdown);
            if let Ok(mut reg) = REGISTRY.lock() {
                reg.callbacks.clear();
                reg.call_results.clear();
            }
        });
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn SteamAPI_RegisterCallback(cb: *mut c_void, callback_id: i32) {
        guard((), || {
            if !use_native() {
                if let Some(p) = orig_sym(c"SteamAPI_RegisterCallback") {
                    let f: unsafe extern "C" fn(*mut c_void, i32) = unsafe { std::mem::transmute(p) };
                    unsafe { f(cb, callback_id) };
                }
                return;
            }
            if cb.is_null() {
                return;
            }
            let base = cb as *mut CCallbackBase;
            unsafe {
                (*base).callback_flags |= K_ECALLBACK_FLAG_REGISTERED;
                (*base).callback_id = callback_id;
            }
            let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
            let addr = cb as usize;
            if !reg.callbacks.iter().any(|&(p, _)| p == addr) {
                reg.callbacks.push((addr, callback_id));
            }
        });
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn SteamAPI_UnregisterCallback(cb: *mut c_void) {
        guard((), || {
            if !use_native() {
                if let Some(p) = orig_sym(c"SteamAPI_UnregisterCallback") {
                    let f: unsafe extern "C" fn(*mut c_void) = unsafe { std::mem::transmute(p) };
                    unsafe { f(cb) };
                }
                return;
            }
            if cb.is_null() {
                return;
            }
            let base = cb as *mut CCallbackBase;
            unsafe { (*base).callback_flags &= !K_ECALLBACK_FLAG_REGISTERED };
            let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
            reg.callbacks.retain(|&(p, _)| p != cb as usize);
        });
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn SteamAPI_RegisterCallResult(cb: *mut c_void, call_lo: u32, call_hi: u32) {
        guard((), || {
            let async_call = (call_lo as u64) | ((call_hi as u64) << 32);
            if !use_native() {
                if let Some(p) = orig_sym(c"SteamAPI_RegisterCallResult") {
                    let f: unsafe extern "C" fn(*mut c_void, u64) = unsafe { std::mem::transmute(p) };
                    unsafe { f(cb, async_call) };
                }
                return;
            }
            if cb.is_null() || async_call == 0 {
                return;
            }
            let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
            let addr = cb as usize;
            reg.call_results.retain(|&(p, c)| !(p == addr && c == async_call));
            reg.call_results.push((addr, async_call));
        });
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn SteamAPI_UnregisterCallResult(cb: *mut c_void, call_lo: u32, call_hi: u32) {
        guard((), || {
            let async_call = (call_lo as u64) | ((call_hi as u64) << 32);
            if !use_native() {
                if let Some(p) = orig_sym(c"SteamAPI_UnregisterCallResult") {
                    let f: unsafe extern "C" fn(*mut c_void, u64) = unsafe { std::mem::transmute(p) };
                    unsafe { f(cb, async_call) };
                }
                return;
            }
            if cb.is_null() {
                return;
            }
            let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
            reg.call_results.retain(|&(p, c)| !(p == cb as usize && c == async_call));
        });
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn SteamAPI_RunCallbacks() {
        guard((), || {
            if !use_native() {
                if let Some(p) = orig_sym(c"SteamAPI_RunCallbacks") {
                    let f: unsafe extern "C" fn() = unsafe { std::mem::transmute(p) };
                    unsafe { f() };
                }
                return;
            }
            for _ in 0..128 {
                let Some(Response::Callback(Some(mut msg))) = client::call(&Request::PollCallback) else {
                    break;
                };
                if msg.async_call != 0 {
                    let targets: Vec<usize> = {
                        let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
                        let mut matched = Vec::new();
                        reg.call_results.retain(|&(ptr, c)| {
                            if c == msg.async_call {
                                matched.push(ptr);
                                false
                            } else {
                                true
                            }
                        });
                        matched
                    };
                    let lo = msg.async_call as u32;
                    let hi = (msg.async_call >> 32) as u32;
                    for addr in targets {
                        let base = addr as *mut CCallbackBase;
                        unsafe {
                            let vt = (*base).vtable;
                            if !vt.is_null() {
                                ((*vt).run_call_result)(
                                    base,
                                    msg.payload_win32.as_mut_ptr().cast(),
                                    u8::from(msg.io_failure),
                                    lo,
                                    hi,
                                );
                            }
                        }
                    }
                } else {
                    let targets: Vec<usize> = {
                        let reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
                        reg.callbacks
                            .iter()
                            .filter_map(|&(ptr, id)| (id == msg.callback_id).then_some(ptr))
                            .collect()
                    };
                    for addr in targets {
                        let base = addr as *mut CCallbackBase;
                        unsafe {
                            let vt = (*base).vtable;
                            if !vt.is_null() {
                                ((*vt).run_callback)(base, msg.payload_win32.as_mut_ptr().cast());
                            }
                        }
                    }
                }
            }
        });
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn SteamUser() -> *mut c_void {
        guard(std::ptr::null_mut(), || {
            if !use_native() {
                if let Some(p) = orig_sym(c"SteamUser") {
                    let f: unsafe extern "C" fn() -> *mut c_void = unsafe { std::mem::transmute(p) };
                    return unsafe { f() };
                }
                return std::ptr::null_mut();
            }
            vtables::user_ptr()
        })
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn SteamFriends() -> *mut c_void {
        guard(std::ptr::null_mut(), || {
            if !use_native() {
                if let Some(p) = orig_sym(c"SteamFriends") {
                    let f: unsafe extern "C" fn() -> *mut c_void = unsafe { std::mem::transmute(p) };
                    return unsafe { f() };
                }
                return std::ptr::null_mut();
            }
            vtables::friends_ptr()
        })
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn SteamMatchmaking() -> *mut c_void {
        guard(std::ptr::null_mut(), || {
            if !use_native() {
                if let Some(p) = orig_sym(c"SteamMatchmaking") {
                    let f: unsafe extern "C" fn() -> *mut c_void = unsafe { std::mem::transmute(p) };
                    return unsafe { f() };
                }
                return std::ptr::null_mut();
            }
            vtables::matchmaking_ptr()
        })
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn SteamNetworking() -> *mut c_void {
        guard(std::ptr::null_mut(), || {
            if !use_native() {
                if let Some(p) = orig_sym(c"SteamNetworking") {
                    let f: unsafe extern "C" fn() -> *mut c_void = unsafe { std::mem::transmute(p) };
                    return unsafe { f() };
                }
                return std::ptr::null_mut();
            }
            vtables::networking_ptr()
        })
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn SteamController() -> *mut c_void {
        guard(std::ptr::null_mut(), || {
            if !use_native() {
                if let Some(p) = orig_sym(c"SteamController") {
                    let f: unsafe extern "C" fn() -> *mut c_void = unsafe { std::mem::transmute(p) };
                    return unsafe { f() };
                }
                return std::ptr::null_mut();
            }
            vtables::controller_ptr()
        })
    }
}
