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

/// Platform-independent FFI panic guard and re-entrancy-safe callback registry
/// shared by `exports` and host unit tests.
#[cfg_attr(not(all(windows, target_arch = "x86")), allow(dead_code))]
pub(crate) mod callbacks {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::LazyLock;
    use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
    use std::time::Instant;

    use civ3_steam::wire::DispatchedCallback;

    /// Idle callback polling interval when Steam is initialized but no async
    /// `CCallResult` is pending and no lobby/P2P activity occurred recently.
    pub const IDLE_POLL_INTERVAL_MS: u64 = 250;
    /// Window after any matchmaking/P2P call or delivered callback during
    /// which `SteamAPI_RunCallbacks` polls on every tick without throttling.
    pub const ACTIVE_POLL_WINDOW_MS: u64 = 2000;
    /// Maximum callbacks drained in a single `PollCallbacksBatch` unixlib call.
    pub const POLL_BATCH_SIZE: u32 = 32;

    /// Lock-free gate that suppresses empty `CALL_STEAM` round-trips when
    /// Steam is uninitialized or idle while keeping multiplayer lobbies, P2P
    /// sessions, and pending `CCallResult`s at full immediate poll rate.
    pub struct CallbackPollGate {
        initialized: AtomicBool,
        pending_call_results: AtomicU32,
        active_until_ms: AtomicU64,
        last_poll_ms: AtomicU64,
    }

    impl CallbackPollGate {
        pub const fn new() -> Self {
            Self {
                initialized: AtomicBool::new(false),
                pending_call_results: AtomicU32::new(0),
                active_until_ms: AtomicU64::new(0),
                last_poll_ms: AtomicU64::new(0),
            }
        }

        pub fn set_initialized(&self, on: bool, now_ms: u64) {
            self.initialized.store(on, Ordering::Release);
            if on {
                self.mark_active(now_ms);
            } else {
                self.pending_call_results.store(0, Ordering::Release);
                self.active_until_ms.store(0, Ordering::Release);
                self.last_poll_ms.store(0, Ordering::Release);
            }
        }

        pub fn mark_active(&self, now_ms: u64) {
            let until = now_ms.saturating_add(ACTIVE_POLL_WINDOW_MS);
            self.active_until_ms.fetch_max(until, Ordering::AcqRel);
        }

        pub fn set_pending_call_results(&self, count: u32, now_ms: u64) {
            self.pending_call_results.store(count, Ordering::Release);
            if count > 0 {
                self.mark_active(now_ms);
            }
        }

        /// Returns `true` when `SteamAPI_RunCallbacks` should perform a
        /// batched `CALL_STEAM` poll at `now_ms`, updating `last_poll_ms`.
        pub fn should_poll(&self, now_ms: u64) -> bool {
            if !self.initialized.load(Ordering::Acquire) {
                return false;
            }
            if self.pending_call_results.load(Ordering::Acquire) > 0
                || now_ms <= self.active_until_ms.load(Ordering::Acquire)
            {
                self.last_poll_ms.store(now_ms, Ordering::Release);
                return true;
            }
            let last = self.last_poll_ms.load(Ordering::Acquire);
            if last != 0 && now_ms.saturating_sub(last) < IDLE_POLL_INTERVAL_MS {
                return false;
            }
            self.last_poll_ms.store(now_ms, Ordering::Release);
            true
        }
    }

    static POLL_EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);
    pub static POLL_GATE: CallbackPollGate = CallbackPollGate::new();

    #[inline]
    pub fn now_ms() -> u64 {
        (POLL_EPOCH.elapsed().as_millis() as u64).max(1)
    }

    #[inline]
    pub fn mark_steam_activity() {
        POLL_GATE.mark_active(now_ms());
    }

    #[inline]
    pub fn guard<T>(fallback: T, f: impl FnOnce() -> T) -> T {
        catch_unwind(AssertUnwindSafe(f)).unwrap_or(fallback)
    }

    /// Returns `true` iff `expected_bytes` (from `CCallbackBase::GetCallbackSizeBytes`)
    /// is non-negative and does not exceed `payload_len`.
    #[inline]
    pub fn payload_fits(expected_bytes: i32, payload_len: usize) -> bool {
        expected_bytes >= 0 && (expected_bytes as usize) <= payload_len
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct CallbackEntry {
        addr: usize,
        callback_id: i32,
        token: u64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct CallResultEntry {
        addr: usize,
        async_call: u64,
        token: u64,
    }

    #[derive(Default)]
    pub struct CallbackRegistry {
        next_token: u64,
        callbacks: Vec<CallbackEntry>,
        call_results: Vec<CallResultEntry>,
    }

    impl CallbackRegistry {
        fn alloc_token(&mut self) -> u64 {
            self.next_token = self.next_token.wrapping_add(1);
            if self.next_token == 0 {
                self.next_token = 1;
            }
            self.next_token
        }

        pub fn register_callback(&mut self, addr: usize, callback_id: i32) {
            self.callbacks.retain(|e| e.addr != addr);
            let token = self.alloc_token();
            self.callbacks.push(CallbackEntry { addr, callback_id, token });
        }

        pub fn unregister_callback(&mut self, addr: usize) {
            self.callbacks.retain(|e| e.addr != addr);
        }

        pub fn register_call_result(&mut self, addr: usize, async_call: u64) {
            self.call_results.retain(|e| !(e.addr == addr && e.async_call == async_call));
            let token = self.alloc_token();
            self.call_results.push(CallResultEntry { addr, async_call, token });
        }

        pub fn unregister_call_result(&mut self, addr: usize, async_call: u64) {
            self.call_results.retain(|e| !(e.addr == addr && e.async_call == async_call));
        }

        pub fn clear(&mut self) {
            self.callbacks.clear();
            self.call_results.clear();
        }

        pub fn pending_call_results_count(&self) -> u32 {
            self.call_results.len() as u32
        }

        pub fn snapshot_callbacks(&self, callback_id: i32) -> Vec<(usize, u64)> {
            self.callbacks
                .iter()
                .filter_map(|e| (e.callback_id == callback_id).then_some((e.addr, e.token)))
                .collect()
        }

        pub fn is_callback_registered(&self, addr: usize, token: u64, callback_id: i32) -> bool {
            self.callbacks
                .iter()
                .any(|e| e.addr == addr && e.token == token && e.callback_id == callback_id)
        }

        pub fn snapshot_call_results(&self, async_call: u64) -> Vec<(usize, u64)> {
            self.call_results
                .iter()
                .filter_map(|e| (e.async_call == async_call).then_some((e.addr, e.token)))
                .collect()
        }

        /// Verifies `(addr, token, async_call)` is still registered and removes
        /// it right before invocation so an earlier callback unregistering a
        /// later target never causes a use-after-free.
        pub fn take_call_result(&mut self, addr: usize, token: u64, async_call: u64) -> bool {
            if let Some(pos) = self
                .call_results
                .iter()
                .position(|e| e.addr == addr && e.token == token && e.async_call == async_call)
            {
                self.call_results.remove(pos);
                true
            } else {
                false
            }
        }
    }

    /// Dispatches one polled Steam callback message with re-validation of each
    /// registration token before invocation and payload size checking.
    ///
    /// `with_registry` temporarily borrows the registry (e.g. locking a static
    /// guard or borrowing a test `RefCell`) and MUST release it before
    /// returning so re-entrant register/unregister calls inside callbacks never
    /// deadlock.
    pub fn dispatch_message(
        mut with_registry: impl FnMut(&mut dyn FnMut(&mut CallbackRegistry)),
        msg: &mut DispatchedCallback,
        mut expected_size: impl FnMut(usize) -> Option<i32>,
        mut invoke_call_result: impl FnMut(usize, &mut [u8], bool, u64),
        mut invoke_callback: impl FnMut(usize, &mut [u8]),
    ) {
        if msg.async_call != 0 {
            let mut targets = Vec::new();
            with_registry(&mut |reg| {
                targets = reg.snapshot_call_results(msg.async_call);
            });
            for (addr, token) in targets {
                let mut still_live = false;
                with_registry(&mut |reg| {
                    still_live = reg.take_call_result(addr, token, msg.async_call);
                });
                if !still_live {
                    continue;
                }
                let Some(expected) = expected_size(addr) else {
                    continue;
                };
                if !payload_fits(expected, msg.payload_win32.len()) {
                    log::warn!(
                        "civ3-steam-dll: skipping call result callback_id={} async_call={}: expected {} bytes, got {}",
                        msg.callback_id,
                        msg.async_call,
                        expected,
                        msg.payload_win32.len()
                    );
                    continue;
                }
                invoke_call_result(addr, &mut msg.payload_win32, msg.io_failure, msg.async_call);
            }
        } else {
            let mut targets = Vec::new();
            with_registry(&mut |reg| {
                targets = reg.snapshot_callbacks(msg.callback_id);
            });
            for (addr, token) in targets {
                let mut still_live = false;
                with_registry(&mut |reg| {
                    still_live = reg.is_callback_registered(addr, token, msg.callback_id);
                });
                if !still_live {
                    continue;
                }
                let Some(expected) = expected_size(addr) else {
                    continue;
                };
                if !payload_fits(expected, msg.payload_win32.len()) {
                    log::warn!(
                        "civ3-steam-dll: skipping callback_id={}: expected {} bytes, got {}",
                        msg.callback_id,
                        expected,
                        msg.payload_win32.len()
                    );
                    continue;
                }
                invoke_callback(addr, &mut msg.payload_win32);
            }
        }
    }
}

#[cfg(all(windows, target_arch = "x86"))]
mod exports {
    use std::ffi::c_void;
    use std::sync::{LazyLock, Mutex, OnceLock};

    use civ3_steam::CIV3_APP_ID;
    use civ3_steam::wire::{Request, Response};

    use crate::callbacks::{
        CallbackRegistry, POLL_BATCH_SIZE, POLL_GATE, dispatch_message, guard, now_ms,
    };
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
                Some(Response::Bool(ok)) => {
                    POLL_GATE.set_initialized(ok, now_ms());
                    u8::from(ok)
                }
                _ => {
                    POLL_GATE.set_initialized(false, now_ms());
                    0
                }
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
            POLL_GATE.set_initialized(false, now_ms());
            let _ = client::call(&Request::Shutdown);
            if let Ok(mut reg) = REGISTRY.lock() {
                reg.clear();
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
            reg.register_callback(cb as usize, callback_id);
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
            reg.unregister_callback(cb as usize);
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
            reg.register_call_result(cb as usize, async_call);
            POLL_GATE.set_pending_call_results(reg.pending_call_results_count(), now_ms());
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
            reg.unregister_call_result(cb as usize, async_call);
            POLL_GATE.set_pending_call_results(reg.pending_call_results_count(), now_ms());
        });
    }

    fn dispatch_one(msg: &mut civ3_steam::wire::DispatchedCallback) {
        dispatch_message(
            |f| {
                let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
                f(&mut reg);
            },
            msg,
            |addr| {
                let base = addr as *mut CCallbackBase;
                unsafe {
                    let vt = (*base).vtable;
                    if vt.is_null() {
                        return None;
                    }
                    Some(((*vt).get_callback_size_bytes)(base))
                }
            },
            |addr, payload, io_failure, async_call| {
                let base = addr as *mut CCallbackBase;
                let mut dummy = [0u8; 8];
                let ptr = if payload.is_empty() {
                    dummy.as_mut_ptr()
                } else {
                    payload.as_mut_ptr()
                };
                let lo = async_call as u32;
                let hi = (async_call >> 32) as u32;
                unsafe {
                    let vt = (*base).vtable;
                    if !vt.is_null() {
                        ((*vt).run_call_result)(base, ptr.cast(), u8::from(io_failure), lo, hi);
                    }
                }
            },
            |addr, payload| {
                let base = addr as *mut CCallbackBase;
                let mut dummy = [0u8; 8];
                let ptr = if payload.is_empty() {
                    dummy.as_mut_ptr()
                } else {
                    payload.as_mut_ptr()
                };
                unsafe {
                    let vt = (*base).vtable;
                    if !vt.is_null() {
                        ((*vt).run_callback)(base, ptr.cast());
                    }
                }
            },
        );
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
            let now = now_ms();
            if !POLL_GATE.should_poll(now) {
                return;
            }
            let mut dispatched_any = false;
            // Drain up to 4 batches of 32 callbacks (128 total), stopping as
            // soon as a batch returns fewer than `POLL_BATCH_SIZE` items so
            // normal frames issue at most 1 `CALL_STEAM` unixlib round-trip.
            for _ in 0..4 {
                match client::call(&Request::PollCallbacksBatch { max_count: POLL_BATCH_SIZE }) {
                    Some(Response::Callbacks(mut batch)) => {
                        let full = batch.len() >= POLL_BATCH_SIZE as usize;
                        for msg in &mut batch {
                            dispatched_any = true;
                            dispatch_one(msg);
                        }
                        if !full {
                            break;
                        }
                    }
                    // Compatibility fallback if running against an older
                    // `civ3r-native` that predates `Op::PollCallbacksBatch`.
                    None => {
                        for _ in 0..128 {
                            let Some(Response::Callback(Some(mut msg))) = client::call(&Request::PollCallback) else {
                                break;
                            };
                            dispatched_any = true;
                            dispatch_one(&mut msg);
                        }
                        break;
                    }
                    Some(_) => break,
                }
            }
            if dispatched_any {
                let pending = REGISTRY
                    .lock()
                    .map(|r| r.pending_call_results_count())
                    .unwrap_or(0);
                let ts = now_ms();
                POLL_GATE.set_pending_call_results(pending, ts);
                POLL_GATE.mark_active(ts);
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

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use civ3_steam::wire::DispatchedCallback;

    use crate::callbacks::{CallbackRegistry, dispatch_message, guard, payload_fits};

    #[test]
    fn ffi_guard_catches_panics_and_returns_fallback() {
        let ok: u32 = guard(7, || 42);
        assert_eq!(ok, 42);
        let caught: u32 = guard(7, || panic!("simulated vtable panic"));
        assert_eq!(caught, 7);
    }

    #[test]
    fn regular_callback_reentrant_unregister_skips_later_target() {
        let reg = RefCell::new(CallbackRegistry::default());
        {
            let mut r = reg.borrow_mut();
            r.register_callback(0x1000, 506);
            r.register_callback(0x2000, 506);
        }
        let mut msg = DispatchedCallback {
            callback_id: 506,
            async_call: 0,
            io_failure: false,
            payload_win32: vec![0u8; 32],
        };
        let mut invoked = Vec::new();
        dispatch_message(
            |f| f(&mut reg.borrow_mut()),
            &mut msg,
            |_| Some(32),
            |_, _, _, _| panic!("unexpected call result"),
            |addr, _| {
                invoked.push(addr);
                if addr == 0x1000 {
                    // Callback A unregisters (and frees) Callback B before B runs.
                    reg.borrow_mut().unregister_callback(0x2000);
                }
            },
        );
        assert_eq!(invoked, vec![0x1000]);
    }

    #[test]
    fn regular_callback_aba_reregister_at_same_address_is_not_invoked_by_stale_snapshot() {
        let reg = RefCell::new(CallbackRegistry::default());
        {
            let mut r = reg.borrow_mut();
            r.register_callback(0x1000, 507);
            r.register_callback(0x2000, 507);
        }
        let mut msg = DispatchedCallback {
            callback_id: 507,
            async_call: 0,
            io_failure: false,
            payload_win32: vec![0u8; 24],
        };
        let mut invoked = Vec::new();
        dispatch_message(
            |f| f(&mut reg.borrow_mut()),
            &mut msg,
            |_| Some(24),
            |_, _, _, _| panic!("unexpected call result"),
            |addr, _| {
                invoked.push(addr);
                if addr == 0x1000 {
                    let mut r = reg.borrow_mut();
                    r.unregister_callback(0x2000);
                    // New object allocated at the same address gets a fresh token.
                    r.register_callback(0x2000, 507);
                }
            },
        );
        assert_eq!(invoked, vec![0x1000]);
    }

    #[test]
    fn call_result_reentrant_unregister_skips_later_target() {
        let reg = RefCell::new(CallbackRegistry::default());
        {
            let mut r = reg.borrow_mut();
            r.register_call_result(0x3000, 99);
            r.register_call_result(0x4000, 99);
        }
        let mut msg = DispatchedCallback {
            callback_id: 513,
            async_call: 99,
            io_failure: false,
            payload_win32: vec![0u8; 16],
        };
        let mut invoked = Vec::new();
        dispatch_message(
            |f| f(&mut reg.borrow_mut()),
            &mut msg,
            |_| Some(16),
            |addr, _, _, _| {
                invoked.push(addr);
                if addr == 0x3000 {
                    reg.borrow_mut().unregister_call_result(0x4000, 99);
                }
            },
            |_, _| panic!("unexpected regular callback"),
        );
        assert_eq!(invoked, vec![0x3000]);
        assert!(reg.borrow().snapshot_call_results(99).is_empty());

        // Shutdown (`clear`) mid-dispatch suppresses all remaining callbacks.
        {
            let mut r = reg.borrow_mut();
            r.register_callback(0x8000, 510);
            r.register_callback(0x9000, 510);
        }
        let mut msg2 = DispatchedCallback {
            callback_id: 510,
            async_call: 0,
            io_failure: false,
            payload_win32: vec![0u8; 4],
        };
        let mut invoked2 = Vec::new();
        dispatch_message(
            |f| f(&mut reg.borrow_mut()),
            &mut msg2,
            |_| Some(4),
            |_, _, _, _| panic!("unexpected call result"),
            |addr, _| {
                invoked2.push(addr);
                reg.borrow_mut().clear();
            },
        );
        assert_eq!(invoked2, vec![0x8000]);
    }

    #[test]
    fn dispatch_rejects_payload_shorter_than_callback_size_or_negative() {
        assert!(payload_fits(0, 0));
        assert!(payload_fits(16, 16));
        assert!(payload_fits(12, 16));
        assert!(!payload_fits(17, 16));
        assert!(!payload_fits(-1, 16));

        let reg = RefCell::new(CallbackRegistry::default());
        {
            let mut r = reg.borrow_mut();
            r.register_callback(0x5000, 504);
            r.register_callback(0x6000, 504);
            r.register_callback(0x7000, 504);
        }
        let mut msg = DispatchedCallback {
            callback_id: 504,
            async_call: 0,
            io_failure: false,
            payload_win32: vec![0u8; 20],
        };
        let mut invoked = Vec::new();
        dispatch_message(
            |f| f(&mut reg.borrow_mut()),
            &mut msg,
            |addr| match addr {
                0x5000 => Some(24), // too large -> skipped
                0x6000 => Some(-4), // negative -> skipped
                0x7000 => Some(20), // exact fit -> invoked
                _ => None,
            },
            |_, _, _, _| panic!("unexpected call result"),
            |addr, _| invoked.push(addr),
        );
        assert_eq!(invoked, vec![0x7000]);
    }

    #[test]
    fn callback_poll_gate_skips_uninitialized_and_throttles_idle_polls() {
        use crate::callbacks::{ACTIVE_POLL_WINDOW_MS, CallbackPollGate, IDLE_POLL_INTERVAL_MS};

        let gate = CallbackPollGate::new();
        // Before SteamAPI_Init: never polls (0 unixlib calls).
        assert!(!gate.should_poll(1));
        assert!(!gate.should_poll(1000));

        // After init: active for ACTIVE_POLL_WINDOW_MS (polls immediately).
        gate.set_initialized(true, 100);
        assert!(gate.should_poll(100));
        assert!(gate.should_poll(105));
        assert!(gate.should_poll(100 + ACTIVE_POLL_WINDOW_MS));

        // Past active window with 0 pending call results: throttled to IDLE_POLL_INTERVAL_MS.
        let idle_start = 100 + ACTIVE_POLL_WINDOW_MS + 10;
        assert!(!gate.should_poll(idle_start));
        assert!(gate.should_poll(100 + ACTIVE_POLL_WINDOW_MS + IDLE_POLL_INTERVAL_MS));
        assert!(!gate.should_poll(100 + ACTIVE_POLL_WINDOW_MS + IDLE_POLL_INTERVAL_MS + 16));

        // Registering an async call result wakes immediate polling on every tick.
        let t_call = 5000;
        gate.set_pending_call_results(1, t_call);
        assert!(gate.should_poll(t_call + 1));
        assert!(gate.should_poll(t_call + 2));

        // After shutdown: completely suppressed again.
        gate.set_initialized(false, 6000);
        assert!(!gate.should_poll(6000));
        assert!(!gate.should_poll(9000));
    }
}
