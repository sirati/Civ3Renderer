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
    use std::cell::RefCell;
    use std::sync::OnceLock;

    use civ3_steam::wire::{Request, Response, decode_response, encode_request};
    use wine_unixlib::{STATUS_BUFFER_TOO_SMALL, STATUS_SUCCESS, pe::UnixLib};

    static NATIVE: OnceLock<Option<UnixLib>> = OnceLock::new();

    thread_local! {
        static RESP_BUF: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
    }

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

    fn call_with_buf(lib: &UnixLib, req_bytes: &[u8], buf: &mut Vec<u8>) -> Option<Response> {
        if buf.len() < 4096 {
            buf.resize(16 * 1024, 0);
        }
        for _ in 0..3 {
            let mut args = civ3r_native::SteamCall {
                req: wine_unixlib::pe::buffer(req_bytes),
                resp: wine_unixlib::pe::buffer_mut(buf),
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
                if (args.resp_len as usize) > 4 * 1024 * 1024 {
                    return None;
                }
                buf.resize(needed, 0);
                continue;
            }
            return None;
        }
        None
    }

    pub fn call(req: &Request) -> Option<Response> {
        if matches!(
            req,
            Request::MmRequestLobbyList
                | Request::MmCreateLobby { .. }
                | Request::MmJoinLobby { .. }
                | Request::MmLeaveLobby { .. }
                | Request::MmSendLobbyChatMsg { .. }
                | Request::NetSendP2pPacket { .. }
                | Request::NetIsP2pPacketAvailable { .. }
                | Request::NetReadP2pPacket { .. }
                | Request::NetAcceptP2pSessionWithUser { .. }
                | Request::NetCloseP2pSessionWithUser { .. }
        ) {
            crate::callbacks::mark_steam_activity();
        }
        let lib = unixlib()?;
        let req_bytes = encode_request(req);
        RESP_BUF.with(|cell| match cell.try_borrow_mut() {
            Ok(mut buf) => call_with_buf(lib, &req_bytes, &mut buf),
            Err(_) => {
                // Re-entrant call on the same thread: use a temporary scratch buffer.
                let mut scratch = vec![0u8; 16 * 1024];
                call_with_buf(lib, &req_bytes, &mut scratch)
            }
        })
    }
}

#[cfg(all(windows, target_arch = "x86"))]
pub use pe_client::{call, is_available};

static EMPTY_CSTR: &[u8] = b"\0";

/// Append-only interning C-string pool so `*const u8` pointers returned from
/// `GetPersonaName` / `GetFriendPersonaName` / `GetLobbyData` /
/// `GetLobbyMemberData` stay valid for the lifetime of the pool without ever
/// moving or overwriting previously returned allocations.
pub struct StringPool {
    entries: Vec<std::sync::Arc<[u8]>>,
    index: std::collections::HashMap<String, usize>,
}

impl StringPool {
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            entries: Vec::with_capacity(cap),
            index: std::collections::HashMap::with_capacity(cap),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn store(&mut self, s: &str) -> *const u8 {
        if s.is_empty() {
            return EMPTY_CSTR.as_ptr();
        }
        if let Some(&idx) = self.index.get(s) {
            return self.entries[idx].as_ptr();
        }
        let mut bytes = Vec::with_capacity(s.len() + 1);
        bytes.extend_from_slice(s.as_bytes());
        bytes.push(0);
        let arc: std::sync::Arc<[u8]> = std::sync::Arc::from(bytes);
        let ptr = arc.as_ptr();
        let idx = self.entries.len();
        self.entries.push(arc);
        self.index.insert(s.to_owned(), idx);
        ptr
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

    #[test]
    fn string_pool_pointers_remain_stable_past_capacity_and_deduplicate() {
        let mut pool = StringPool::new(4);
        let empty1 = pool.store("");
        let empty2 = pool.store("");
        assert_eq!(empty1, empty2);
        assert_eq!(unsafe { std::ffi::CStr::from_ptr(empty1.cast()) }.to_str().unwrap(), "");

        let mut ptrs = Vec::new();
        for i in 0..512 {
            let text = format!("lobby-player-{i}-name");
            let p = pool.store(&text);
            ptrs.push((p, text));
        }
        assert_eq!(pool.len(), 512);

        // Deduplicating existing entries returns the exact same pointer and does not grow.
        for (p, text) in &ptrs {
            assert_eq!(pool.store(text), *p);
        }
        assert_eq!(pool.len(), 512);

        // Every previously returned pointer remains valid and unchanged after Vec/HashMap growth.
        for (p, text) in &ptrs {
            let actual = unsafe { std::ffi::CStr::from_ptr(p.cast()) }.to_str().unwrap();
            assert_eq!(actual, text);
        }
    }
}
