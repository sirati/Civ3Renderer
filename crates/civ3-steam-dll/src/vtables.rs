//! 32-bit MSVC `__thiscall` vtables for the 5 Steamworks interfaces used by
//! Steam `Civ3Conquests.exe` (SDK 1.32).
//!
//! Every slot index and calling convention (including MSVC hidden `sret` for
//! `CSteamID`-returning methods) was verified directly against the Steam
//! `Civ3Conquests.exe` disassembly.

#![cfg(all(windows, target_arch = "x86"))]

use std::ffi::c_void;
use std::sync::{LazyLock, Mutex};

use civ3_steam::wire::{Request, Response};

use crate::client::{StringPool, call, read_cstr};

static STRINGS: LazyLock<Mutex<StringPool>> = LazyLock::new(|| Mutex::new(StringPool::new(64)));

fn store_str(s: &str) -> *const u8 {
    let mut pool = STRINGS.lock().unwrap_or_else(|e| e.into_inner());
    pool.store(s)
}

#[inline]
fn u64_from_parts(lo: u32, hi: u32) -> u64 {
    (lo as u64) | ((hi as u64) << 32)
}

unsafe extern "thiscall" fn stub_zero(_this: *mut c_void) -> u32 {
    0
}

#[repr(transparent)]
#[derive(Copy, Clone)]
struct Vt(*const c_void);
unsafe impl Sync for Vt {}

const STUB: Vt = Vt(stub_zero as *const c_void);

// ---------------------------------------------------------------------------
// ISteamUser018
// ---------------------------------------------------------------------------

unsafe extern "thiscall" fn user_b_logged_on(_this: *mut c_void) -> u8 {
    match call(&Request::UserBLoggedOn) {
        Some(Response::Bool(v)) => u8::from(v),
        _ => 0,
    }
}

unsafe extern "thiscall" fn user_get_steam_id(_this: *mut c_void, sret: *mut u64) -> *mut u64 {
    let id = match call(&Request::UserGetSteamId) {
        Some(Response::U64(v)) => v,
        _ => 0,
    };
    if !sret.is_null() {
        unsafe { *sret = id };
    }
    sret
}

unsafe extern "thiscall" fn user_start_voice(_this: *mut c_void) {
    let _ = call(&Request::UserStartVoiceRecording);
}

unsafe extern "thiscall" fn user_stop_voice(_this: *mut c_void) {
    let _ = call(&Request::UserStopVoiceRecording);
}

unsafe extern "thiscall" fn user_get_available_voice(
    _this: *mut c_void,
    pcb_compressed: *mut u32,
    pcb_uncompressed: *mut u32,
    desired_sample_rate: u32,
) -> u32 {
    match call(&Request::UserGetAvailableVoice { desired_sample_rate }) {
        Some(Response::AvailableVoice { result, compressed_bytes, uncompressed_bytes }) => {
            if !pcb_compressed.is_null() {
                unsafe { *pcb_compressed = compressed_bytes };
            }
            if !pcb_uncompressed.is_null() {
                unsafe { *pcb_uncompressed = uncompressed_bytes };
            }
            result
        }
        _ => 3, // k_EVoiceResultNoData
    }
}

unsafe extern "thiscall" fn user_get_voice(
    _this: *mut c_void,
    want_compressed: u8,
    dest: *mut u8,
    dest_size: u32,
    bytes_written: *mut u32,
    _want_uncompressed: u8,
    _uncomp_dest: *mut u8,
    _uncomp_size: u32,
    uncomp_written: *mut u32,
    _desired_sample_rate: u32,
) -> u32 {
    if !bytes_written.is_null() {
        unsafe { *bytes_written = 0 };
    }
    if !uncomp_written.is_null() {
        unsafe { *uncomp_written = 0 };
    }
    match call(&Request::UserGetVoice { want_compressed: want_compressed != 0, max_dest: dest_size }) {
        Some(Response::VoiceData { result, bytes }) => {
            let n = bytes.len().min(dest_size as usize);
            if !dest.is_null() && n > 0 {
                unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), dest, n) };
            }
            if !bytes_written.is_null() {
                unsafe { *bytes_written = n as u32 };
            }
            result
        }
        _ => 3,
    }
}

unsafe extern "thiscall" fn user_decompress_voice(
    _this: *mut c_void,
    compressed: *const u8,
    compressed_size: u32,
    dest: *mut u8,
    dest_size: u32,
    bytes_written: *mut u32,
    desired_sample_rate: u32,
) -> u32 {
    if !bytes_written.is_null() {
        unsafe { *bytes_written = 0 };
    }
    if compressed.is_null() || compressed_size == 0 {
        return 3;
    }
    let slice = unsafe { std::slice::from_raw_parts(compressed, compressed_size as usize) };
    match call(&Request::UserDecompressVoice {
        compressed: slice.to_vec(),
        max_dest: dest_size,
        desired_sample_rate,
    }) {
        Some(Response::VoiceData { result, bytes }) => {
            let n = bytes.len().min(dest_size as usize);
            if !dest.is_null() && n > 0 {
                unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), dest, n) };
            }
            if !bytes_written.is_null() {
                unsafe { *bytes_written = n as u32 };
            }
            result
        }
        _ => 3,
    }
}

static STEAM_USER_VT: [Vt; 16] = [
    STUB,                                      // 0: GetHSteamUser
    Vt(user_b_logged_on as *const c_void),     // 1: BLoggedOn (+0x04)
    Vt(user_get_steam_id as *const c_void),    // 2: GetSteamID (+0x08)
    STUB,                                      // 3
    STUB,                                      // 4
    STUB,                                      // 5
    STUB,                                      // 6
    Vt(user_start_voice as *const c_void),     // 7: StartVoiceRecording (+0x1c)
    Vt(user_stop_voice as *const c_void),      // 8: StopVoiceRecording (+0x20)
    Vt(user_get_available_voice as *const c_void), // 9: GetAvailableVoice (+0x24)
    Vt(user_get_voice as *const c_void),       // 10: GetVoice (+0x28)
    Vt(user_decompress_voice as *const c_void), // 11: DecompressVoice (+0x2c)
    STUB,                                      // 12
    STUB,                                      // 13
    STUB,                                      // 14
    STUB,                                      // 15
];

// ---------------------------------------------------------------------------
// ISteamFriends015
// ---------------------------------------------------------------------------

unsafe extern "thiscall" fn friends_get_persona_name(_this: *mut c_void) -> *const u8 {
    match call(&Request::FriendsGetPersonaName) {
        Some(Response::Text(s)) => store_str(&s),
        _ => store_str(""),
    }
}

unsafe extern "thiscall" fn friends_get_friend_persona_name(
    _this: *mut c_void,
    id_lo: u32,
    id_hi: u32,
) -> *const u8 {
    let steam_id = u64_from_parts(id_lo, id_hi);
    match call(&Request::FriendsGetFriendPersonaName { steam_id }) {
        Some(Response::Text(s)) => store_str(&s),
        _ => store_str(""),
    }
}

static STEAM_FRIENDS_VT: [Vt; 16] = [
    Vt(friends_get_persona_name as *const c_void),        // 0: GetPersonaName (+0x00)
    STUB,                                                 // 1
    STUB,                                                 // 2
    STUB,                                                 // 3
    STUB,                                                 // 4
    STUB,                                                 // 5
    STUB,                                                 // 6
    Vt(friends_get_friend_persona_name as *const c_void), // 7: GetFriendPersonaName (+0x1c)
    STUB,                                                 // 8
    STUB,                                                 // 9
    STUB,                                                 // 10
    STUB,                                                 // 11
    STUB,                                                 // 12
    STUB,                                                 // 13
    STUB,                                                 // 14
    STUB,                                                 // 15
];

// ---------------------------------------------------------------------------
// ISteamMatchMaking009
// ---------------------------------------------------------------------------

unsafe extern "thiscall" fn mm_request_lobby_list(_this: *mut c_void) -> u64 {
    match call(&Request::MmRequestLobbyList) {
        Some(Response::U64(v)) => v,
        _ => 0,
    }
}

unsafe extern "thiscall" fn mm_get_lobby_by_index(
    _this: *mut c_void,
    sret: *mut u64,
    index: i32,
) -> *mut u64 {
    let id = match call(&Request::MmGetLobbyByIndex { index }) {
        Some(Response::U64(v)) => v,
        _ => 0,
    };
    if !sret.is_null() {
        unsafe { *sret = id };
    }
    sret
}

unsafe extern "thiscall" fn mm_create_lobby(
    _this: *mut c_void,
    lobby_type: i32,
    max_members: i32,
) -> u64 {
    match call(&Request::MmCreateLobby { lobby_type, max_members }) {
        Some(Response::U64(v)) => v,
        _ => 0,
    }
}

unsafe extern "thiscall" fn mm_join_lobby(_this: *mut c_void, lo: u32, hi: u32) -> u64 {
    match call(&Request::MmJoinLobby { lobby_id: u64_from_parts(lo, hi) }) {
        Some(Response::U64(v)) => v,
        _ => 0,
    }
}

unsafe extern "thiscall" fn mm_leave_lobby(_this: *mut c_void, lo: u32, hi: u32) {
    let _ = call(&Request::MmLeaveLobby { lobby_id: u64_from_parts(lo, hi) });
}

unsafe extern "thiscall" fn mm_get_num_lobby_members(_this: *mut c_void, lo: u32, hi: u32) -> i32 {
    match call(&Request::MmGetNumLobbyMembers { lobby_id: u64_from_parts(lo, hi) }) {
        Some(Response::I32(v)) => v,
        _ => 0,
    }
}

unsafe extern "thiscall" fn mm_get_lobby_member_by_index(
    _this: *mut c_void,
    sret: *mut u64,
    lo: u32,
    hi: u32,
    member_index: i32,
) -> *mut u64 {
    let id = match call(&Request::MmGetLobbyMemberByIndex {
        lobby_id: u64_from_parts(lo, hi),
        member_index,
    }) {
        Some(Response::U64(v)) => v,
        _ => 0,
    };
    if !sret.is_null() {
        unsafe { *sret = id };
    }
    sret
}

unsafe extern "thiscall" fn mm_get_lobby_data(
    _this: *mut c_void,
    lo: u32,
    hi: u32,
    key: *const u8,
) -> *const u8 {
    let key = unsafe { read_cstr(key) };
    match call(&Request::MmGetLobbyData { lobby_id: u64_from_parts(lo, hi), key }) {
        Some(Response::Text(s)) => store_str(&s),
        _ => store_str(""),
    }
}

unsafe extern "thiscall" fn mm_set_lobby_data(
    _this: *mut c_void,
    lo: u32,
    hi: u32,
    key: *const u8,
    value: *const u8,
) -> u8 {
    let key = unsafe { read_cstr(key) };
    let value = unsafe { read_cstr(value) };
    match call(&Request::MmSetLobbyData { lobby_id: u64_from_parts(lo, hi), key, value }) {
        Some(Response::Bool(v)) => u8::from(v),
        _ => 0,
    }
}

unsafe extern "thiscall" fn mm_get_lobby_member_data(
    _this: *mut c_void,
    lobby_lo: u32,
    lobby_hi: u32,
    user_lo: u32,
    user_hi: u32,
    key: *const u8,
) -> *const u8 {
    let key = unsafe { read_cstr(key) };
    match call(&Request::MmGetLobbyMemberData {
        lobby_id: u64_from_parts(lobby_lo, lobby_hi),
        user_id: u64_from_parts(user_lo, user_hi),
        key,
    }) {
        Some(Response::Text(s)) => store_str(&s),
        _ => store_str(""),
    }
}

unsafe extern "thiscall" fn mm_set_lobby_member_data(
    _this: *mut c_void,
    lobby_lo: u32,
    lobby_hi: u32,
    key: *const u8,
    value: *const u8,
) {
    let key = unsafe { read_cstr(key) };
    let value = unsafe { read_cstr(value) };
    let _ = call(&Request::MmSetLobbyMemberData {
        lobby_id: u64_from_parts(lobby_lo, lobby_hi),
        key,
        value,
    });
}

unsafe extern "thiscall" fn mm_send_lobby_chat_msg(
    _this: *mut c_void,
    lo: u32,
    hi: u32,
    body: *const u8,
    len: i32,
) -> u8 {
    if body.is_null() || len <= 0 {
        return 0;
    }
    let slice = unsafe { std::slice::from_raw_parts(body, len as usize) };
    match call(&Request::MmSendLobbyChatMsg {
        lobby_id: u64_from_parts(lo, hi),
        body: slice.to_vec(),
    }) {
        Some(Response::Bool(v)) => u8::from(v),
        _ => 0,
    }
}

unsafe extern "thiscall" fn mm_get_lobby_chat_entry(
    _this: *mut c_void,
    lo: u32,
    hi: u32,
    chat_id: i32,
    user_out: *mut u64,
    data: *mut u8,
    max_bytes: i32,
    entry_type_out: *mut i32,
) -> i32 {
    let cap = max_bytes.max(0) as u32;
    match call(&Request::MmGetLobbyChatEntry {
        lobby_id: u64_from_parts(lo, hi),
        chat_id,
        max_bytes: cap,
    }) {
        Some(Response::ChatEntry { len, user_id, entry_type, data: bytes }) => {
            if !user_out.is_null() {
                unsafe { *user_out = user_id };
            }
            if !entry_type_out.is_null() {
                unsafe { *entry_type_out = entry_type };
            }
            let copy = bytes.len().min(cap as usize);
            if !data.is_null() && copy > 0 {
                unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), data, copy) };
            }
            len
        }
        _ => 0,
    }
}

unsafe extern "thiscall" fn mm_get_lobby_member_limit(_this: *mut c_void, lo: u32, hi: u32) -> i32 {
    match call(&Request::MmGetLobbyMemberLimit { lobby_id: u64_from_parts(lo, hi) }) {
        Some(Response::I32(v)) => v,
        _ => 0,
    }
}

unsafe extern "thiscall" fn mm_set_lobby_joinable(
    _this: *mut c_void,
    lo: u32,
    hi: u32,
    joinable: u8,
) -> u8 {
    match call(&Request::MmSetLobbyJoinable {
        lobby_id: u64_from_parts(lo, hi),
        joinable: joinable != 0,
    }) {
        Some(Response::Bool(v)) => u8::from(v),
        _ => 0,
    }
}

unsafe extern "thiscall" fn mm_get_lobby_owner(
    _this: *mut c_void,
    sret: *mut u64,
    lo: u32,
    hi: u32,
) -> *mut u64 {
    let id = match call(&Request::MmGetLobbyOwner { lobby_id: u64_from_parts(lo, hi) }) {
        Some(Response::U64(v)) => v,
        _ => 0,
    };
    if !sret.is_null() {
        unsafe { *sret = id };
    }
    sret
}

static STEAM_MATCHMAKING_VT: [Vt; 40] = [
    STUB,                                              // 0
    STUB,                                              // 1
    STUB,                                              // 2
    STUB,                                              // 3
    Vt(mm_request_lobby_list as *const c_void),        // 4: RequestLobbyList (+0x10)
    STUB,                                              // 5
    STUB,                                              // 6
    STUB,                                              // 7
    STUB,                                              // 8
    STUB,                                              // 9
    STUB,                                              // 10
    STUB,                                              // 11
    Vt(mm_get_lobby_by_index as *const c_void),        // 12: GetLobbyByIndex (+0x30)
    Vt(mm_create_lobby as *const c_void),              // 13: CreateLobby (+0x34)
    Vt(mm_join_lobby as *const c_void),                // 14: JoinLobby (+0x38)
    Vt(mm_leave_lobby as *const c_void),               // 15: LeaveLobby (+0x3c)
    STUB,                                              // 16: InviteUserToLobby
    Vt(mm_get_num_lobby_members as *const c_void),     // 17: GetNumLobbyMembers (+0x44)
    Vt(mm_get_lobby_member_by_index as *const c_void), // 18: GetLobbyMemberByIndex (+0x48)
    Vt(mm_get_lobby_data as *const c_void),            // 19: GetLobbyData (+0x4c)
    Vt(mm_set_lobby_data as *const c_void),            // 20: SetLobbyData (+0x50)
    STUB,                                              // 21
    STUB,                                              // 22
    STUB,                                              // 23
    Vt(mm_get_lobby_member_data as *const c_void),     // 24: GetLobbyMemberData (+0x60)
    Vt(mm_set_lobby_member_data as *const c_void),     // 25: SetLobbyMemberData (+0x64)
    Vt(mm_send_lobby_chat_msg as *const c_void),       // 26: SendLobbyChatMsg (+0x68)
    Vt(mm_get_lobby_chat_entry as *const c_void),      // 27: GetLobbyChatEntry (+0x6c)
    STUB,                                              // 28
    STUB,                                              // 29
    STUB,                                              // 30
    STUB,                                              // 31
    Vt(mm_get_lobby_member_limit as *const c_void),    // 32: GetLobbyMemberLimit (+0x80)
    STUB,                                              // 33: SetLobbyType
    Vt(mm_set_lobby_joinable as *const c_void),        // 34: SetLobbyJoinable (+0x88)
    Vt(mm_get_lobby_owner as *const c_void),           // 35: GetLobbyOwner (+0x8c)
    STUB,                                              // 36
    STUB,                                              // 37
    STUB,                                              // 38
    STUB,                                              // 39
];

// ---------------------------------------------------------------------------
// ISteamNetworking005
// ---------------------------------------------------------------------------

unsafe extern "thiscall" fn net_send_p2p_packet(
    _this: *mut c_void,
    lo: u32,
    hi: u32,
    data: *const u8,
    len: u32,
    send_type: i32,
    channel: i32,
) -> u8 {
    let slice = if !data.is_null() && len > 0 {
        unsafe { std::slice::from_raw_parts(data, len as usize) }
    } else {
        &[]
    };
    match call(&Request::NetSendP2pPacket {
        remote_id: u64_from_parts(lo, hi),
        send_type,
        channel,
        data: slice.to_vec(),
    }) {
        Some(Response::Bool(v)) => u8::from(v),
        _ => 0,
    }
}

unsafe extern "thiscall" fn net_is_p2p_packet_available(
    _this: *mut c_void,
    msg_size: *mut u32,
    channel: i32,
) -> u8 {
    match call(&Request::NetIsP2pPacketAvailable { channel }) {
        Some(Response::P2pAvailable { available, msg_size: sz }) => {
            if !msg_size.is_null() {
                unsafe { *msg_size = sz };
            }
            u8::from(available)
        }
        _ => {
            if !msg_size.is_null() {
                unsafe { *msg_size = 0 };
            }
            0
        }
    }
}

unsafe extern "thiscall" fn net_read_p2p_packet(
    _this: *mut c_void,
    dest: *mut u8,
    dest_len: u32,
    msg_size: *mut u32,
    remote_out: *mut u64,
    channel: i32,
) -> u8 {
    match call(&Request::NetReadP2pPacket { max_bytes: dest_len, channel }) {
        Some(Response::P2pPacket { ok, remote_id, data }) => {
            if ok {
                let copy = data.len().min(dest_len as usize);
                if !dest.is_null() && copy > 0 {
                    unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), dest, copy) };
                }
                if !msg_size.is_null() {
                    unsafe { *msg_size = copy as u32 };
                }
                if !remote_out.is_null() {
                    unsafe { *remote_out = remote_id };
                }
                1
            } else {
                if !msg_size.is_null() {
                    unsafe { *msg_size = 0 };
                }
                0
            }
        }
        _ => 0,
    }
}

unsafe extern "thiscall" fn net_accept_p2p_session(_this: *mut c_void, lo: u32, hi: u32) -> u8 {
    match call(&Request::NetAcceptP2pSessionWithUser { remote_id: u64_from_parts(lo, hi) }) {
        Some(Response::Bool(v)) => u8::from(v),
        _ => 0,
    }
}

unsafe extern "thiscall" fn net_close_p2p_session(_this: *mut c_void, lo: u32, hi: u32) -> u8 {
    match call(&Request::NetCloseP2pSessionWithUser { remote_id: u64_from_parts(lo, hi) }) {
        Some(Response::Bool(v)) => u8::from(v),
        _ => 0,
    }
}

static STEAM_NETWORKING_VT: [Vt; 8] = [
    Vt(net_send_p2p_packet as *const c_void),         // 0: SendP2PPacket (+0x00)
    Vt(net_is_p2p_packet_available as *const c_void), // 1: IsP2PPacketAvailable (+0x04)
    Vt(net_read_p2p_packet as *const c_void),         // 2: ReadP2PPacket (+0x08)
    Vt(net_accept_p2p_session as *const c_void),      // 3: AcceptP2PSessionWithUser (+0x0c)
    Vt(net_close_p2p_session as *const c_void),       // 4: CloseP2PSessionWithUser (+0x10)
    STUB,                                             // 5
    STUB,                                             // 6
    STUB,                                             // 7
];

// ---------------------------------------------------------------------------
// ISteamController (Civ3 only calls Shutdown at exit)
// ---------------------------------------------------------------------------

unsafe extern "thiscall" fn controller_ok(_this: *mut c_void) -> u8 {
    1
}

static STEAM_CONTROLLER_VT: [Vt; 4] = [
    Vt(controller_ok as *const c_void), // 0: Init
    Vt(controller_ok as *const c_void), // 1: Shutdown (+0x04)
    STUB,                               // 2
    STUB,                               // 3
];

// ---------------------------------------------------------------------------
// Singleton C++ interface objects (vtable pointer at offset +0)
// ---------------------------------------------------------------------------

#[repr(C)]
struct IfaceObj(*const Vt);
unsafe impl Sync for IfaceObj {}

static USER_OBJ: IfaceObj = IfaceObj(STEAM_USER_VT.as_ptr());
static FRIENDS_OBJ: IfaceObj = IfaceObj(STEAM_FRIENDS_VT.as_ptr());
static MATCHMAKING_OBJ: IfaceObj = IfaceObj(STEAM_MATCHMAKING_VT.as_ptr());
static NETWORKING_OBJ: IfaceObj = IfaceObj(STEAM_NETWORKING_VT.as_ptr());
static CONTROLLER_OBJ: IfaceObj = IfaceObj(STEAM_CONTROLLER_VT.as_ptr());

pub fn user_ptr() -> *mut c_void {
    (&USER_OBJ as *const IfaceObj).cast_mut().cast()
}

pub fn friends_ptr() -> *mut c_void {
    (&FRIENDS_OBJ as *const IfaceObj).cast_mut().cast()
}

pub fn matchmaking_ptr() -> *mut c_void {
    (&MATCHMAKING_OBJ as *const IfaceObj).cast_mut().cast()
}

pub fn networking_ptr() -> *mut c_void {
    (&NETWORKING_OBJ as *const IfaceObj).cast_mut().cast()
}

pub fn controller_ptr() -> *mut c_void {
    (&CONTROLLER_OBJ as *const IfaceObj).cast_mut().cast()
}
