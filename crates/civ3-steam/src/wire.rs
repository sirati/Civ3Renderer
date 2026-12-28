//! Binary wire protocol between the 32-bit guest `steam_api.dll` shim and the
//! 64-bit native host `civ3-steam` runtime inside `civ3r-native`, plus
//! platform-independent callback struct layout conversion.
//!
//! Zero unsafe code: all encoding/decoding uses explicit little-endian byte
//! helpers.

#![forbid(unsafe_code)]

/// Steam callback IDs registered by Steam `Civ3Conquests.exe` (SDK 1.32).
pub mod callback_id {
    pub const STEAM_SERVERS_CONNECTED: i32 = 101;
    pub const STEAM_SERVERS_DISCONNECTED: i32 = 103;
    pub const GAME_LOBBY_JOIN_REQUESTED: i32 = 333;
    pub const LOBBY_ENTER: i32 = 504;
    pub const LOBBY_CHAT_UPDATE: i32 = 506;
    pub const LOBBY_CHAT_MSG: i32 = 507;
    pub const LOBBY_MATCH_LIST: i32 = 510;
    pub const LOBBY_CREATED: i32 = 513;
    pub const STEAM_API_CALL_COMPLETED: i32 = 703;
    pub const P2P_SESSION_REQUEST: i32 = 1202;
}

/// RPC operation codes carried inside `civ3r_native::CALL_STEAM`.
#[repr(u32)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Op {
    // Lifecycle
    Init = 1,
    Shutdown = 2,
    PollCallback = 3,
    PollCallbacksBatch = 4,

    // ISteamUser018
    UserBLoggedOn = 10,
    UserGetSteamId = 11,
    UserStartVoiceRecording = 12,
    UserStopVoiceRecording = 13,
    UserGetAvailableVoice = 14,
    UserGetVoice = 15,
    UserDecompressVoice = 16,

    // ISteamFriends015
    FriendsGetPersonaName = 20,
    FriendsGetFriendPersonaName = 21,

    // ISteamMatchMaking009
    MmRequestLobbyList = 30,
    MmGetLobbyByIndex = 31,
    MmCreateLobby = 32,
    MmJoinLobby = 33,
    MmLeaveLobby = 34,
    MmGetNumLobbyMembers = 35,
    MmGetLobbyMemberByIndex = 36,
    MmGetLobbyData = 37,
    MmSetLobbyData = 38,
    MmGetLobbyMemberData = 39,
    MmSetLobbyMemberData = 40,
    MmSendLobbyChatMsg = 41,
    MmGetLobbyChatEntry = 42,
    MmGetLobbyMemberLimit = 43,
    MmSetLobbyJoinable = 44,
    MmGetLobbyOwner = 45,

    // ISteamNetworking005
    NetSendP2pPacket = 50,
    NetIsP2pPacketAvailable = 51,
    NetReadP2pPacket = 52,
    NetAcceptP2pSessionWithUser = 53,
    NetCloseP2pSessionWithUser = 54,
}

impl Op {
    pub fn from_u32(v: u32) -> Option<Self> {
        Some(match v {
            1 => Self::Init,
            2 => Self::Shutdown,
            3 => Self::PollCallback,
            4 => Self::PollCallbacksBatch,
            10 => Self::UserBLoggedOn,
            11 => Self::UserGetSteamId,
            12 => Self::UserStartVoiceRecording,
            13 => Self::UserStopVoiceRecording,
            14 => Self::UserGetAvailableVoice,
            15 => Self::UserGetVoice,
            16 => Self::UserDecompressVoice,
            20 => Self::FriendsGetPersonaName,
            21 => Self::FriendsGetFriendPersonaName,
            30 => Self::MmRequestLobbyList,
            31 => Self::MmGetLobbyByIndex,
            32 => Self::MmCreateLobby,
            33 => Self::MmJoinLobby,
            34 => Self::MmLeaveLobby,
            35 => Self::MmGetNumLobbyMembers,
            36 => Self::MmGetLobbyMemberByIndex,
            37 => Self::MmGetLobbyData,
            38 => Self::MmSetLobbyData,
            39 => Self::MmGetLobbyMemberData,
            40 => Self::MmSetLobbyMemberData,
            41 => Self::MmSendLobbyChatMsg,
            42 => Self::MmGetLobbyChatEntry,
            43 => Self::MmGetLobbyMemberLimit,
            44 => Self::MmSetLobbyJoinable,
            45 => Self::MmGetLobbyOwner,
            50 => Self::NetSendP2pPacket,
            51 => Self::NetIsP2pPacketAvailable,
            52 => Self::NetReadP2pPacket,
            53 => Self::NetAcceptP2pSessionWithUser,
            54 => Self::NetCloseP2pSessionWithUser,
            _ => return None,
        })
    }
}

/// Decoded wire request from guest -> native host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    Init { app_id: u32 },
    Shutdown,
    PollCallback,
    PollCallbacksBatch { max_count: u32 },

    UserBLoggedOn,
    UserGetSteamId,
    UserStartVoiceRecording,
    UserStopVoiceRecording,
    UserGetAvailableVoice { desired_sample_rate: u32 },
    UserGetVoice { want_compressed: bool, max_dest: u32 },
    UserDecompressVoice { compressed: Vec<u8>, max_dest: u32, desired_sample_rate: u32 },

    FriendsGetPersonaName,
    FriendsGetFriendPersonaName { steam_id: u64 },

    MmRequestLobbyList,
    MmGetLobbyByIndex { index: i32 },
    MmCreateLobby { lobby_type: i32, max_members: i32 },
    MmJoinLobby { lobby_id: u64 },
    MmLeaveLobby { lobby_id: u64 },
    MmGetNumLobbyMembers { lobby_id: u64 },
    MmGetLobbyMemberByIndex { lobby_id: u64, member_index: i32 },
    MmGetLobbyData { lobby_id: u64, key: String },
    MmSetLobbyData { lobby_id: u64, key: String, value: String },
    MmGetLobbyMemberData { lobby_id: u64, user_id: u64, key: String },
    MmSetLobbyMemberData { lobby_id: u64, key: String, value: String },
    MmSendLobbyChatMsg { lobby_id: u64, body: Vec<u8> },
    MmGetLobbyChatEntry { lobby_id: u64, chat_id: i32, max_bytes: u32 },
    MmGetLobbyMemberLimit { lobby_id: u64 },
    MmSetLobbyJoinable { lobby_id: u64, joinable: bool },
    MmGetLobbyOwner { lobby_id: u64 },

    NetSendP2pPacket { remote_id: u64, send_type: i32, channel: i32, data: Vec<u8> },
    NetIsP2pPacketAvailable { channel: i32 },
    NetReadP2pPacket { max_bytes: u32, channel: i32 },
    NetAcceptP2pSessionWithUser { remote_id: u64 },
    NetCloseP2pSessionWithUser { remote_id: u64 },
}

/// One Steam callback or async call result ready to dispatch on the 32-bit
/// Windows guest. `payload_win32` is already encoded in 32-bit Windows
/// `#pragma pack(push, 8)` layout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DispatchedCallback {
    pub callback_id: i32,
    /// Nonzero when this is an async `CCallResult` completion (`SteamAPICall_t`).
    pub async_call: u64,
    pub io_failure: bool,
    pub payload_win32: Vec<u8>,
}

/// Wire response from native host -> guest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Response {
    Unit,
    Bool(bool),
    I32(i32),
    U32(u32),
    U64(u64),
    Text(String),
    Callback(Option<DispatchedCallback>),
    Callbacks(Vec<DispatchedCallback>),
    AvailableVoice { result: u32, compressed_bytes: u32, uncompressed_bytes: u32 },
    VoiceData { result: u32, bytes: Vec<u8> },
    ChatEntry { len: i32, user_id: u64, entry_type: i32, data: Vec<u8> },
    P2pAvailable { available: bool, msg_size: u32 },
    P2pPacket { ok: bool, remote_id: u64, data: Vec<u8> },
}

// ---------------------------------------------------------------------------
// Minimal little-endian reader / writer
// ---------------------------------------------------------------------------

struct Writer(Vec<u8>);

impl Writer {
    fn new() -> Self {
        Self(Vec::with_capacity(64))
    }
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn bool(&mut self, v: bool) {
        self.u8(u8::from(v));
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn i32(&mut self, v: i32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn bytes(&mut self, b: &[u8]) {
        self.u32(b.len() as u32);
        self.0.extend_from_slice(b);
    }
    fn str(&mut self, s: &str) {
        self.bytes(s.as_bytes());
    }
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(n)?;
        let slice = self.buf.get(self.pos..end)?;
        self.pos = end;
        Some(slice)
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    fn bool(&mut self) -> Option<bool> {
        Some(self.u8()? != 0)
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn i32(&mut self) -> Option<i32> {
        Some(i32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    fn bytes(&mut self) -> Option<Vec<u8>> {
        let len = self.u32()? as usize;
        Some(self.take(len)?.to_vec())
    }
    fn string(&mut self) -> Option<String> {
        let b = self.bytes()?;
        Some(String::from_utf8_lossy(&b).into_owned())
    }
}

pub fn encode_request(req: &Request) -> Vec<u8> {
    let mut w = Writer::new();
    match req {
        Request::Init { app_id } => {
            w.u32(Op::Init as u32);
            w.u32(*app_id);
        }
        Request::Shutdown => w.u32(Op::Shutdown as u32),
        Request::PollCallback => w.u32(Op::PollCallback as u32),
        Request::PollCallbacksBatch { max_count } => {
            w.u32(Op::PollCallbacksBatch as u32);
            w.u32(*max_count);
        }

        Request::UserBLoggedOn => w.u32(Op::UserBLoggedOn as u32),
        Request::UserGetSteamId => w.u32(Op::UserGetSteamId as u32),
        Request::UserStartVoiceRecording => w.u32(Op::UserStartVoiceRecording as u32),
        Request::UserStopVoiceRecording => w.u32(Op::UserStopVoiceRecording as u32),
        Request::UserGetAvailableVoice { desired_sample_rate } => {
            w.u32(Op::UserGetAvailableVoice as u32);
            w.u32(*desired_sample_rate);
        }
        Request::UserGetVoice { want_compressed, max_dest } => {
            w.u32(Op::UserGetVoice as u32);
            w.bool(*want_compressed);
            w.u32(*max_dest);
        }
        Request::UserDecompressVoice { compressed, max_dest, desired_sample_rate } => {
            w.u32(Op::UserDecompressVoice as u32);
            w.bytes(compressed);
            w.u32(*max_dest);
            w.u32(*desired_sample_rate);
        }

        Request::FriendsGetPersonaName => w.u32(Op::FriendsGetPersonaName as u32),
        Request::FriendsGetFriendPersonaName { steam_id } => {
            w.u32(Op::FriendsGetFriendPersonaName as u32);
            w.u64(*steam_id);
        }

        Request::MmRequestLobbyList => w.u32(Op::MmRequestLobbyList as u32),
        Request::MmGetLobbyByIndex { index } => {
            w.u32(Op::MmGetLobbyByIndex as u32);
            w.i32(*index);
        }
        Request::MmCreateLobby { lobby_type, max_members } => {
            w.u32(Op::MmCreateLobby as u32);
            w.i32(*lobby_type);
            w.i32(*max_members);
        }
        Request::MmJoinLobby { lobby_id } => {
            w.u32(Op::MmJoinLobby as u32);
            w.u64(*lobby_id);
        }
        Request::MmLeaveLobby { lobby_id } => {
            w.u32(Op::MmLeaveLobby as u32);
            w.u64(*lobby_id);
        }
        Request::MmGetNumLobbyMembers { lobby_id } => {
            w.u32(Op::MmGetNumLobbyMembers as u32);
            w.u64(*lobby_id);
        }
        Request::MmGetLobbyMemberByIndex { lobby_id, member_index } => {
            w.u32(Op::MmGetLobbyMemberByIndex as u32);
            w.u64(*lobby_id);
            w.i32(*member_index);
        }
        Request::MmGetLobbyData { lobby_id, key } => {
            w.u32(Op::MmGetLobbyData as u32);
            w.u64(*lobby_id);
            w.str(key);
        }
        Request::MmSetLobbyData { lobby_id, key, value } => {
            w.u32(Op::MmSetLobbyData as u32);
            w.u64(*lobby_id);
            w.str(key);
            w.str(value);
        }
        Request::MmGetLobbyMemberData { lobby_id, user_id, key } => {
            w.u32(Op::MmGetLobbyMemberData as u32);
            w.u64(*lobby_id);
            w.u64(*user_id);
            w.str(key);
        }
        Request::MmSetLobbyMemberData { lobby_id, key, value } => {
            w.u32(Op::MmSetLobbyMemberData as u32);
            w.u64(*lobby_id);
            w.str(key);
            w.str(value);
        }
        Request::MmSendLobbyChatMsg { lobby_id, body } => {
            w.u32(Op::MmSendLobbyChatMsg as u32);
            w.u64(*lobby_id);
            w.bytes(body);
        }
        Request::MmGetLobbyChatEntry { lobby_id, chat_id, max_bytes } => {
            w.u32(Op::MmGetLobbyChatEntry as u32);
            w.u64(*lobby_id);
            w.i32(*chat_id);
            w.u32(*max_bytes);
        }
        Request::MmGetLobbyMemberLimit { lobby_id } => {
            w.u32(Op::MmGetLobbyMemberLimit as u32);
            w.u64(*lobby_id);
        }
        Request::MmSetLobbyJoinable { lobby_id, joinable } => {
            w.u32(Op::MmSetLobbyJoinable as u32);
            w.u64(*lobby_id);
            w.bool(*joinable);
        }
        Request::MmGetLobbyOwner { lobby_id } => {
            w.u32(Op::MmGetLobbyOwner as u32);
            w.u64(*lobby_id);
        }

        Request::NetSendP2pPacket { remote_id, send_type, channel, data } => {
            w.u32(Op::NetSendP2pPacket as u32);
            w.u64(*remote_id);
            w.i32(*send_type);
            w.i32(*channel);
            w.bytes(data);
        }
        Request::NetIsP2pPacketAvailable { channel } => {
            w.u32(Op::NetIsP2pPacketAvailable as u32);
            w.i32(*channel);
        }
        Request::NetReadP2pPacket { max_bytes, channel } => {
            w.u32(Op::NetReadP2pPacket as u32);
            w.u32(*max_bytes);
            w.i32(*channel);
        }
        Request::NetAcceptP2pSessionWithUser { remote_id } => {
            w.u32(Op::NetAcceptP2pSessionWithUser as u32);
            w.u64(*remote_id);
        }
        Request::NetCloseP2pSessionWithUser { remote_id } => {
            w.u32(Op::NetCloseP2pSessionWithUser as u32);
            w.u64(*remote_id);
        }
    }
    w.0
}

pub fn decode_request(buf: &[u8]) -> Option<Request> {
    let mut r = Reader::new(buf);
    let op = Op::from_u32(r.u32()?)?;
    Some(match op {
        Op::Init => Request::Init { app_id: r.u32()? },
        Op::Shutdown => Request::Shutdown,
        Op::PollCallback => Request::PollCallback,
        Op::PollCallbacksBatch => Request::PollCallbacksBatch { max_count: r.u32()? },

        Op::UserBLoggedOn => Request::UserBLoggedOn,
        Op::UserGetSteamId => Request::UserGetSteamId,
        Op::UserStartVoiceRecording => Request::UserStartVoiceRecording,
        Op::UserStopVoiceRecording => Request::UserStopVoiceRecording,
        Op::UserGetAvailableVoice => Request::UserGetAvailableVoice { desired_sample_rate: r.u32()? },
        Op::UserGetVoice => Request::UserGetVoice { want_compressed: r.bool()?, max_dest: r.u32()? },
        Op::UserDecompressVoice => Request::UserDecompressVoice {
            compressed: r.bytes()?,
            max_dest: r.u32()?,
            desired_sample_rate: r.u32()?,
        },

        Op::FriendsGetPersonaName => Request::FriendsGetPersonaName,
        Op::FriendsGetFriendPersonaName => Request::FriendsGetFriendPersonaName { steam_id: r.u64()? },

        Op::MmRequestLobbyList => Request::MmRequestLobbyList,
        Op::MmGetLobbyByIndex => Request::MmGetLobbyByIndex { index: r.i32()? },
        Op::MmCreateLobby => Request::MmCreateLobby { lobby_type: r.i32()?, max_members: r.i32()? },
        Op::MmJoinLobby => Request::MmJoinLobby { lobby_id: r.u64()? },
        Op::MmLeaveLobby => Request::MmLeaveLobby { lobby_id: r.u64()? },
        Op::MmGetNumLobbyMembers => Request::MmGetNumLobbyMembers { lobby_id: r.u64()? },
        Op::MmGetLobbyMemberByIndex => Request::MmGetLobbyMemberByIndex { lobby_id: r.u64()?, member_index: r.i32()? },
        Op::MmGetLobbyData => Request::MmGetLobbyData { lobby_id: r.u64()?, key: r.string()? },
        Op::MmSetLobbyData => Request::MmSetLobbyData { lobby_id: r.u64()?, key: r.string()?, value: r.string()? },
        Op::MmGetLobbyMemberData => Request::MmGetLobbyMemberData { lobby_id: r.u64()?, user_id: r.u64()?, key: r.string()? },
        Op::MmSetLobbyMemberData => Request::MmSetLobbyMemberData { lobby_id: r.u64()?, key: r.string()?, value: r.string()? },
        Op::MmSendLobbyChatMsg => Request::MmSendLobbyChatMsg { lobby_id: r.u64()?, body: r.bytes()? },
        Op::MmGetLobbyChatEntry => Request::MmGetLobbyChatEntry { lobby_id: r.u64()?, chat_id: r.i32()?, max_bytes: r.u32()? },
        Op::MmGetLobbyMemberLimit => Request::MmGetLobbyMemberLimit { lobby_id: r.u64()? },
        Op::MmSetLobbyJoinable => Request::MmSetLobbyJoinable { lobby_id: r.u64()?, joinable: r.bool()? },
        Op::MmGetLobbyOwner => Request::MmGetLobbyOwner { lobby_id: r.u64()? },

        Op::NetSendP2pPacket => Request::NetSendP2pPacket {
            remote_id: r.u64()?,
            send_type: r.i32()?,
            channel: r.i32()?,
            data: r.bytes()?,
        },
        Op::NetIsP2pPacketAvailable => Request::NetIsP2pPacketAvailable { channel: r.i32()? },
        Op::NetReadP2pPacket => Request::NetReadP2pPacket { max_bytes: r.u32()?, channel: r.i32()? },
        Op::NetAcceptP2pSessionWithUser => Request::NetAcceptP2pSessionWithUser { remote_id: r.u64()? },
        Op::NetCloseP2pSessionWithUser => Request::NetCloseP2pSessionWithUser { remote_id: r.u64()? },
    })
}

pub fn encode_response(resp: &Response) -> Vec<u8> {
    let mut w = Writer::new();
    match resp {
        Response::Unit => w.u8(0),
        Response::Bool(v) => {
            w.u8(1);
            w.bool(*v);
        }
        Response::I32(v) => {
            w.u8(2);
            w.i32(*v);
        }
        Response::U32(v) => {
            w.u8(3);
            w.u32(*v);
        }
        Response::U64(v) => {
            w.u8(4);
            w.u64(*v);
        }
        Response::Text(s) => {
            w.u8(5);
            w.str(s);
        }
        Response::Callback(None) => {
            w.u8(6);
            w.bool(false);
        }
        Response::Callback(Some(cb)) => {
            w.u8(6);
            w.bool(true);
            w.i32(cb.callback_id);
            w.u64(cb.async_call);
            w.bool(cb.io_failure);
            w.bytes(&cb.payload_win32);
        }
        Response::Callbacks(cbs) => {
            w.u8(12);
            w.u32(cbs.len() as u32);
            for cb in cbs {
                w.i32(cb.callback_id);
                w.u64(cb.async_call);
                w.bool(cb.io_failure);
                w.bytes(&cb.payload_win32);
            }
        }
        Response::AvailableVoice { result, compressed_bytes, uncompressed_bytes } => {
            w.u8(7);
            w.u32(*result);
            w.u32(*compressed_bytes);
            w.u32(*uncompressed_bytes);
        }
        Response::VoiceData { result, bytes } => {
            w.u8(8);
            w.u32(*result);
            w.bytes(bytes);
        }
        Response::ChatEntry { len, user_id, entry_type, data } => {
            w.u8(9);
            w.i32(*len);
            w.u64(*user_id);
            w.i32(*entry_type);
            w.bytes(data);
        }
        Response::P2pAvailable { available, msg_size } => {
            w.u8(10);
            w.bool(*available);
            w.u32(*msg_size);
        }
        Response::P2pPacket { ok, remote_id, data } => {
            w.u8(11);
            w.bool(*ok);
            w.u64(*remote_id);
            w.bytes(data);
        }
    }
    w.0
}

pub fn decode_response(buf: &[u8]) -> Option<Response> {
    let mut r = Reader::new(buf);
    Some(match r.u8()? {
        0 => Response::Unit,
        1 => Response::Bool(r.bool()?),
        2 => Response::I32(r.i32()?),
        3 => Response::U32(r.u32()?),
        4 => Response::U64(r.u64()?),
        5 => Response::Text(r.string()?),
        6 => {
            if !r.bool()? {
                Response::Callback(None)
            } else {
                Response::Callback(Some(DispatchedCallback {
                    callback_id: r.i32()?,
                    async_call: r.u64()?,
                    io_failure: r.bool()?,
                    payload_win32: r.bytes()?,
                }))
            }
        }
        7 => Response::AvailableVoice {
            result: r.u32()?,
            compressed_bytes: r.u32()?,
            uncompressed_bytes: r.u32()?,
        },
        8 => Response::VoiceData { result: r.u32()?, bytes: r.bytes()? },
        9 => Response::ChatEntry {
            len: r.i32()?,
            user_id: r.u64()?,
            entry_type: r.i32()?,
            data: r.bytes()?,
        },
        10 => Response::P2pAvailable { available: r.bool()?, msg_size: r.u32()? },
        11 => Response::P2pPacket { ok: r.bool()?, remote_id: r.u64()?, data: r.bytes()? },
        12 => {
            let count = (r.u32()? as usize).min(256);
            let mut out = Vec::with_capacity(count);
            for _ in 0..count {
                out.push(DispatchedCallback {
                    callback_id: r.i32()?,
                    async_call: r.u64()?,
                    io_failure: r.bool()?,
                    payload_win32: r.bytes()?,
                });
            }
            Response::Callbacks(out)
        }
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Host -> 32-bit Windows `#pragma pack(push, 8)` callback struct translation
// ---------------------------------------------------------------------------

/// Expected size in bytes of a callback struct as delivered by the host Steam
/// client (`unix_pack4 == true` on Linux/macOS `#pragma pack(push, 4)`,
/// `unix_pack4 == false` on Windows `#pragma pack(push, 8)`).
pub fn host_callback_size(callback_id: i32, unix_pack4: bool) -> Option<usize> {
    use callback_id::*;
    Some(match callback_id {
        STEAM_SERVERS_CONNECTED => 1,
        STEAM_SERVERS_DISCONNECTED => 4,
        GAME_LOBBY_JOIN_REQUESTED => 16,
        LOBBY_ENTER => if unix_pack4 { 20 } else { 24 },
        LOBBY_CHAT_UPDATE => if unix_pack4 { 28 } else { 32 },
        LOBBY_CHAT_MSG => 24,
        LOBBY_MATCH_LIST => 4,
        LOBBY_CREATED => if unix_pack4 { 12 } else { 16 },
        P2P_SESSION_REQUEST => 8,
        _ => return None,
    })
}

/// Converts a raw host callback payload into the exact 32-bit Windows
/// `#pragma pack(push, 8)` struct layout verified from Steam `Civ3Conquests.exe`.
///
/// On Windows hosts (`unix_pack4 == false`), both host and guest use `pack(8)`
/// and all Civ3 callbacks contain only fixed-width integers (no pointers), so
/// the layout is already identical; we still validate minimum length and pad if
/// needed. On Linux/macOS hosts (`unix_pack4 == true`), `LobbyCreated_t`,
/// `LobbyEnter_t`, and `LobbyChatUpdate_t` differ in padding/size and are
/// explicitly repackaged here.
pub fn host_callback_to_win32(callback_id: i32, raw: &[u8], unix_pack4: bool) -> Option<Vec<u8>> {
    use callback_id::*;
    let rd_u32 = |off: usize| -> Option<u32> {
        Some(u32::from_le_bytes(raw.get(off..off + 4)?.try_into().ok()?))
    };
    let rd_u64 = |off: usize| -> Option<u64> {
        Some(u64::from_le_bytes(raw.get(off..off + 8)?.try_into().ok()?))
    };
    Some(match callback_id {
        STEAM_SERVERS_CONNECTED => vec![0u8; 1],
        STEAM_SERVERS_DISCONNECTED => rd_u32(0)?.to_le_bytes().to_vec(),
        GAME_LOBBY_JOIN_REQUESTED => {
            let mut out = Vec::with_capacity(16);
            out.extend_from_slice(&rd_u64(0)?.to_le_bytes());
            out.extend_from_slice(&rd_u64(8)?.to_le_bytes());
            out
        }
        // LobbyCreated_t (513):
        //   pack(4) [12 bytes]: +0x00 u32 m_eResult, +0x04 u64 m_ulSteamIDLobby
        //   pack(8) [16 bytes]: +0x00 u32 m_eResult, +0x04 pad(4), +0x08 u64 m_ulSteamIDLobby
        //   Verified in Civ3Conquests.exe @ 0x485d0f (cmp [esi], 1) and 0x485d29 (mov eax, [esi+8]).
        LOBBY_CREATED => {
            let result = rd_u32(0)?;
            let lobby = rd_u64(if unix_pack4 { 4 } else { 8 })?;
            let mut out = Vec::with_capacity(16);
            out.extend_from_slice(&result.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&lobby.to_le_bytes());
            out
        }
        // LobbyEnter_t (504):
        //   pack(4) [20 bytes]: +0x00 u64 lobby, +0x08 u32 perms, +0x0c u8 locked (+3 pad), +0x10 u32 resp
        //   pack(8) [24 bytes]: same field offsets + 4 trailing pad bytes
        //   Verified in Civ3Conquests.exe @ 0x48659d (cmp [eax+0x10], 1).
        LOBBY_ENTER => {
            let lobby = rd_u64(0)?;
            let perms = rd_u32(8)?;
            let locked = *raw.get(12)?;
            let resp = rd_u32(16)?;
            let mut out = Vec::with_capacity(24);
            out.extend_from_slice(&lobby.to_le_bytes());
            out.extend_from_slice(&perms.to_le_bytes());
            out.push(locked);
            out.extend_from_slice(&[0u8; 3]);
            out.extend_from_slice(&resp.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out
        }
        // LobbyChatUpdate_t (506):
        //   pack(4) [28 bytes]: +0x00 u64 lobby, +0x08 u64 changed, +0x10 u64 maker, +0x18 u32 flags
        //   pack(8) [32 bytes]: same field offsets + 4 trailing pad bytes (verified: 0x49b1a0 returns 0x20).
        LOBBY_CHAT_UPDATE => {
            let lobby = rd_u64(0)?;
            let changed = rd_u64(8)?;
            let maker = rd_u64(16)?;
            let flags = rd_u32(24)?;
            let mut out = Vec::with_capacity(32);
            out.extend_from_slice(&lobby.to_le_bytes());
            out.extend_from_slice(&changed.to_le_bytes());
            out.extend_from_slice(&maker.to_le_bytes());
            out.extend_from_slice(&flags.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out
        }
        // LobbyChatMsg_t (507):
        //   pack(4) & pack(8) [24 bytes]: +0x00 u64 lobby, +0x08 u64 user, +0x10 u8 type (+3 pad), +0x14 u32 chat_id
        //   Verified in Civ3Conquests.exe @ 0x4884d0 (returns 0x18) & 0x488138 ([esi+0x14]).
        LOBBY_CHAT_MSG => {
            let lobby = rd_u64(0)?;
            let user = rd_u64(8)?;
            let entry_type = *raw.get(16)?;
            let chat_id = rd_u32(20)?;
            let mut out = Vec::with_capacity(24);
            out.extend_from_slice(&lobby.to_le_bytes());
            out.extend_from_slice(&user.to_le_bytes());
            out.push(entry_type);
            out.extend_from_slice(&[0u8; 3]);
            out.extend_from_slice(&chat_id.to_le_bytes());
            out
        }
        LOBBY_MATCH_LIST => rd_u32(0)?.to_le_bytes().to_vec(),
        P2P_SESSION_REQUEST => rd_u64(0)?.to_le_bytes().to_vec(),
        _ => return None,
    })
}

/// Helper constructors for Win32 `pack(8)` callback payloads (used by tests and mock backend).
pub mod win32_payload {
    pub fn lobby_created(result: u32, lobby_id: u64) -> Vec<u8> {
        let mut out = Vec::with_capacity(16);
        out.extend_from_slice(&result.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&lobby_id.to_le_bytes());
        out
    }

    pub fn lobby_match_list(count: u32) -> Vec<u8> {
        count.to_le_bytes().to_vec()
    }

    pub fn lobby_enter(lobby_id: u64, perms: u32, locked: bool, response: u32) -> Vec<u8> {
        let mut out = Vec::with_capacity(24);
        out.extend_from_slice(&lobby_id.to_le_bytes());
        out.extend_from_slice(&perms.to_le_bytes());
        out.push(u8::from(locked));
        out.extend_from_slice(&[0u8; 3]);
        out.extend_from_slice(&response.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out
    }

    pub fn lobby_chat_update(lobby_id: u64, changed: u64, maker: u64, state_change: u32) -> Vec<u8> {
        let mut out = Vec::with_capacity(32);
        out.extend_from_slice(&lobby_id.to_le_bytes());
        out.extend_from_slice(&changed.to_le_bytes());
        out.extend_from_slice(&maker.to_le_bytes());
        out.extend_from_slice(&state_change.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out
    }

    pub fn lobby_chat_msg(lobby_id: u64, user_id: u64, entry_type: u8, chat_id: u32) -> Vec<u8> {
        let mut out = Vec::with_capacity(24);
        out.extend_from_slice(&lobby_id.to_le_bytes());
        out.extend_from_slice(&user_id.to_le_bytes());
        out.push(entry_type);
        out.extend_from_slice(&[0u8; 3]);
        out.extend_from_slice(&chat_id.to_le_bytes());
        out
    }

    pub fn p2p_session_request(remote_id: u64) -> Vec<u8> {
        remote_id.to_le_bytes().to_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_requests_and_responses() {
        let reqs = [
            Request::Init { app_id: 3910 },
            Request::Shutdown,
            Request::PollCallback,
            Request::PollCallbacksBatch { max_count: 32 },
            Request::UserGetSteamId,
            Request::FriendsGetFriendPersonaName { steam_id: 76561198000000001 },
            Request::MmCreateLobby { lobby_type: 2, max_members: 8 },
            Request::MmSetLobbyData { lobby_id: 109775240917157000, key: "name".into(), value: "Civ3".into() },
            Request::NetSendP2pPacket { remote_id: 76561198000000002, send_type: 2, channel: 0, data: vec![1, 2, 3, 4] },
        ];
        for r in reqs {
            let enc = encode_request(&r);
            assert_eq!(decode_request(&enc), Some(r));
        }

        let resps = [
            Response::Unit,
            Response::Bool(true),
            Response::I32(-4),
            Response::U64(76561198000000001),
            Response::Text("Player 1".into()),
            Response::Callback(Some(DispatchedCallback {
                callback_id: callback_id::LOBBY_CREATED,
                async_call: 42,
                io_failure: false,
                payload_win32: win32_payload::lobby_created(1, 0x186000000000001),
            })),
            Response::Callbacks(Vec::new()),
            Response::Callbacks(vec![
                DispatchedCallback {
                    callback_id: callback_id::LOBBY_CREATED,
                    async_call: 42,
                    io_failure: false,
                    payload_win32: win32_payload::lobby_created(1, 0x186000000000001),
                },
                DispatchedCallback {
                    callback_id: callback_id::P2P_SESSION_REQUEST,
                    async_call: 0,
                    io_failure: true,
                    payload_win32: win32_payload::p2p_session_request(99),
                },
            ]),
            Response::P2pPacket { ok: true, remote_id: 99, data: vec![0xDE, 0xAD] },
        ];
        for r in resps {
            let enc = encode_response(&r);
            assert_eq!(decode_response(&enc), Some(r));
        }
    }

    #[test]
    fn converts_unix_pack4_lobby_created_to_win32_pack8() {
        // Unix pack(4): 12 bytes (result at +0, lobby_id at +4).
        let mut unix_raw = Vec::new();
        unix_raw.extend_from_slice(&1u32.to_le_bytes());
        unix_raw.extend_from_slice(&0x0186_0000_0000_1234u64.to_le_bytes());
        assert_eq!(unix_raw.len(), 12);

        let win = host_callback_to_win32(callback_id::LOBBY_CREATED, &unix_raw, true).unwrap();
        assert_eq!(win.len(), 16);
        assert_eq!(u32::from_le_bytes(win[0..4].try_into().unwrap()), 1);
        assert_eq!(u32::from_le_bytes(win[4..8].try_into().unwrap()), 0);
        assert_eq!(u64::from_le_bytes(win[8..16].try_into().unwrap()), 0x0186_0000_0000_1234);

        // Windows pack(8) input produces the identical 16-byte output.
        assert_eq!(host_callback_to_win32(callback_id::LOBBY_CREATED, &win, false).unwrap(), win);
    }

    #[test]
    fn converts_unix_pack4_lobby_enter_and_chat_update_to_win32_pack8() {
        let mut enter_unix = Vec::new();
        enter_unix.extend_from_slice(&0x1122334455667788u64.to_le_bytes());
        enter_unix.extend_from_slice(&0u32.to_le_bytes());
        enter_unix.extend_from_slice(&[1, 0, 0, 0]);
        enter_unix.extend_from_slice(&1u32.to_le_bytes());
        assert_eq!(enter_unix.len(), 20);
        let enter_win = host_callback_to_win32(callback_id::LOBBY_ENTER, &enter_unix, true).unwrap();
        assert_eq!(enter_win.len(), 24);
        assert_eq!(u32::from_le_bytes(enter_win[16..20].try_into().unwrap()), 1);

        let mut upd_unix = Vec::new();
        upd_unix.extend_from_slice(&1u64.to_le_bytes());
        upd_unix.extend_from_slice(&2u64.to_le_bytes());
        upd_unix.extend_from_slice(&3u64.to_le_bytes());
        upd_unix.extend_from_slice(&4u32.to_le_bytes());
        assert_eq!(upd_unix.len(), 28);
        let upd_win = host_callback_to_win32(callback_id::LOBBY_CHAT_UPDATE, &upd_unix, true).unwrap();
        assert_eq!(upd_win.len(), 32);
        assert_eq!(u32::from_le_bytes(upd_win[24..28].try_into().unwrap()), 4);
    }
}
