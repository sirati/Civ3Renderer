//! `civ3r_native.dll` client for dispatching `civ3_steam::wire` calls from the
//! 32-bit `steam_api.dll` shim to the 64-bit native host Steam client.

/// Reads a bounded NUL-terminated C string as UTF-8 (lossy).
#[cfg(all(windows, target_arch = "x86"))]
pub unsafe fn read_cstr(ptr: *const u8) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while len < 4096 {
        let b = unsafe { *ptr.add(len) };
        if b == 0 {
            break;
        }
        len += 1;
    }
    String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(ptr, len) }).into_owned()
}

#[cfg(all(windows, target_arch = "x86"))]
mod pe_client {
    use std::sync::{Mutex, OnceLock};

    use civ3_steam::wire::{Request, Response, decode_response, encode_request};
    use wine_unixlib::{STATUS_BUFFER_TOO_SMALL, STATUS_SUCCESS, pe::UnixLib};

    static NATIVE: OnceLock<Option<UnixLib>> = OnceLock::new();
    static RESP_BUF: OnceLock<Mutex<Vec<u8>>> = OnceLock::new();

    fn unixlib() -> Option<&'static UnixLib> {
        NATIVE
            .get_or_init(|| {
                let lib = UnixLib::load("civ3r_native.dll").ok()?;
                let mut limits = civ3r_native::Limits::default();
                if lib.call(civ3r_native::CALL_LIMITS, &mut limits) != 0 {
                    return None;
                }
                if (limits._pad & civ3r_native::LIMIT_STEAM) == 0 {
                    return None;
                }
                Some(lib)
            })
            .as_ref()
    }

    pub fn is_available() -> bool {
        unixlib().is_some()
    }

    pub fn call(req: &Request) -> Option<Response> {
        let lib = unixlib()?;
        let req_bytes = encode_request(req);
        let buf_mutex = RESP_BUF.get_or_init(|| Mutex::new(vec![0u8; 16 * 1024]));
        let mut buf = buf_mutex.lock().unwrap_or_else(|e| e.into_inner());
        if buf.len() < 4096 {
            buf.resize(16 * 1024, 0);
        }
        for _ in 0..3 {
            let mut args = civ3r_native::SteamCall {
                req: wine_unixlib::pe::buffer(&req_bytes),
                resp: wine_unixlib::pe::buffer_mut(&mut buf),
                resp_len: 0,
                _pad: 0,
            };
            let status = lib.call(civ3r_native::CALL_STEAM, &mut args);
            if status == STATUS_SUCCESS {
                let n = (args.resp_len as usize).min(buf.len());
                return decode_response(&buf[..n]);
            }
            if status == STATUS_BUFFER_TOO_SMALL && args.resp_len > 0 {
                let needed = (args.resp_len as usize).min(4 * 1024 * 1024);
                buf.resize(needed, 0);
                continue;
            }
            return None;
        }
        None
    }
}

#[cfg(all(windows, target_arch = "x86"))]
pub use pe_client::{call, is_available};

/// Rotating C-string pool so `*const u8` pointers returned from
/// `GetFriendPersonaName` / `GetLobbyData` / `GetLobbyMemberData` stay valid
/// across consecutive calls within a frame (Civ3 calls `GetLobbyData` several
/// times before copying the results).
pub struct StringPool {
    slots: Vec<Vec<u8>>,
    next: usize,
}

impl StringPool {
    pub fn new(capacity: usize) -> Self {
        Self { slots: vec![vec![0]; capacity.max(1)], next: 0 }
    }

    pub fn store(&mut self, s: &str) -> *const u8 {
        let idx = self.next;
        self.next = (self.next + 1) % self.slots.len();
        let slot = &mut self.slots[idx];
        slot.clear();
        slot.extend_from_slice(s.as_bytes());
        slot.push(0);
        slot.as_ptr()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn string_pool_retains_recent_nul_terminated_strings() {
        let mut pool = StringPool::new(4);
        let p1 = pool.store("alpha");
        let p2 = pool.store("beta");
        assert_ne!(p1, p2);
        assert_eq!(unsafe { std::ffi::CStr::from_ptr(p1.cast()) }.to_str().unwrap(), "alpha");
        assert_eq!(unsafe { std::ffi::CStr::from_ptr(p2.cast()) }.to_str().unwrap(), "beta");
    }
}
