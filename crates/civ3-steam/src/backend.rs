//! Steamworks backend trait, wire dispatcher, and multi-peer in-memory mock
//! backend for unit/E2E testing.

#![forbid(unsafe_code)]

use crate::wire::{DispatchedCallback, Request, Response};

/// Abstract Steamworks backend implemented by both [`crate::native`] (real
/// host `steamclient64.dll` / `steamclient.so` / `steamclient.dylib`) and
/// [`mock::MockPeer`] (in-memory multi-peer simulator for tests).
pub trait SteamBackend: Send {
    fn init(&mut self, app_id: u32) -> bool;
    fn shutdown(&mut self);
    fn poll_callback(&mut self) -> Option<DispatchedCallback>;
    /// Drains up to `max_count` ready callbacks in a single RPC round-trip.
    fn poll_callbacks_batch(&mut self, max_count: u32) -> Vec<DispatchedCallback> {
        let cap = (max_count as usize).min(128);
        let mut out = Vec::new();
        for _ in 0..cap {
            let Some(cb) = self.poll_callback() else { break };
            out.push(cb);
        }
        out
    }

    fn b_logged_on(&mut self) -> bool;
    fn get_steam_id(&mut self) -> u64;
    fn start_voice_recording(&mut self);
    fn stop_voice_recording(&mut self);
    fn get_available_voice(&mut self, desired_sample_rate: u32) -> (u32, u32, u32);
    fn get_voice(&mut self, want_compressed: bool, max_dest: u32) -> (u32, Vec<u8>);
    fn decompress_voice(&mut self, compressed: &[u8], max_dest: u32, desired_sample_rate: u32) -> (u32, Vec<u8>);

    fn get_persona_name(&mut self) -> String;
    fn get_friend_persona_name(&mut self, steam_id: u64) -> String;

    fn request_lobby_list(&mut self) -> u64;
    fn get_lobby_by_index(&mut self, index: i32) -> u64;
    fn create_lobby(&mut self, lobby_type: i32, max_members: i32) -> u64;
    fn join_lobby(&mut self, lobby_id: u64) -> u64;
    fn leave_lobby(&mut self, lobby_id: u64);
    fn get_num_lobby_members(&mut self, lobby_id: u64) -> i32;
    fn get_lobby_member_by_index(&mut self, lobby_id: u64, member_index: i32) -> u64;
    fn get_lobby_data(&mut self, lobby_id: u64, key: &str) -> String;
    fn set_lobby_data(&mut self, lobby_id: u64, key: &str, value: &str) -> bool;
    fn get_lobby_member_data(&mut self, lobby_id: u64, user_id: u64, key: &str) -> String;
    fn set_lobby_member_data(&mut self, lobby_id: u64, key: &str, value: &str);
    fn send_lobby_chat_msg(&mut self, lobby_id: u64, body: &[u8]) -> bool;
    fn get_lobby_chat_entry(&mut self, lobby_id: u64, chat_id: i32, max_bytes: u32) -> (i32, u64, i32, Vec<u8>);
    fn get_lobby_member_limit(&mut self, lobby_id: u64) -> i32;
    fn set_lobby_joinable(&mut self, lobby_id: u64, joinable: bool) -> bool;
    fn get_lobby_owner(&mut self, lobby_id: u64) -> u64;

    fn send_p2p_packet(&mut self, remote_id: u64, send_type: i32, channel: i32, data: &[u8]) -> bool;
    fn is_p2p_packet_available(&mut self, channel: i32) -> (bool, u32);
    fn read_p2p_packet(&mut self, max_bytes: u32, channel: i32) -> (bool, u64, Vec<u8>);
    fn accept_p2p_session_with_user(&mut self, remote_id: u64) -> bool;
    fn close_p2p_session_with_user(&mut self, remote_id: u64) -> bool;
}

/// Dispatches decoded [`Request`]s against a [`SteamBackend`].
pub struct SteamRuntime<B: SteamBackend> {
    backend: B,
}

impl<B: SteamBackend> SteamRuntime<B> {
    pub fn new(backend: B) -> Self {
        Self { backend }
    }

    pub fn dispatch(&mut self, req: Request) -> Response {
        match req {
            Request::Init { app_id } => Response::Bool(self.backend.init(app_id)),
            Request::Shutdown => {
                self.backend.shutdown();
                Response::Unit
            }
            Request::PollCallback => Response::Callback(self.backend.poll_callback()),
            Request::PollCallbacksBatch { max_count } => {
                Response::Callbacks(self.backend.poll_callbacks_batch(max_count))
            }

            Request::UserBLoggedOn => Response::Bool(self.backend.b_logged_on()),
            Request::UserGetSteamId => Response::U64(self.backend.get_steam_id()),
            Request::UserStartVoiceRecording => {
                self.backend.start_voice_recording();
                Response::Unit
            }
            Request::UserStopVoiceRecording => {
                self.backend.stop_voice_recording();
                Response::Unit
            }
            Request::UserGetAvailableVoice { desired_sample_rate } => {
                let (result, compressed_bytes, uncompressed_bytes) =
                    self.backend.get_available_voice(desired_sample_rate);
                Response::AvailableVoice { result, compressed_bytes, uncompressed_bytes }
            }
            Request::UserGetVoice { want_compressed, max_dest } => {
                let (result, bytes) = self.backend.get_voice(want_compressed, max_dest);
                Response::VoiceData { result, bytes }
            }
            Request::UserDecompressVoice { compressed, max_dest, desired_sample_rate } => {
                let (result, bytes) =
                    self.backend.decompress_voice(&compressed, max_dest, desired_sample_rate);
                Response::VoiceData { result, bytes }
            }

            Request::FriendsGetPersonaName => Response::Text(self.backend.get_persona_name()),
            Request::FriendsGetFriendPersonaName { steam_id } => {
                Response::Text(self.backend.get_friend_persona_name(steam_id))
            }

            Request::MmRequestLobbyList => Response::U64(self.backend.request_lobby_list()),
            Request::MmGetLobbyByIndex { index } => Response::U64(self.backend.get_lobby_by_index(index)),
            Request::MmCreateLobby { lobby_type, max_members } => {
                Response::U64(self.backend.create_lobby(lobby_type, max_members))
            }
            Request::MmJoinLobby { lobby_id } => Response::U64(self.backend.join_lobby(lobby_id)),
            Request::MmLeaveLobby { lobby_id } => {
                self.backend.leave_lobby(lobby_id);
                Response::Unit
            }
            Request::MmGetNumLobbyMembers { lobby_id } => {
                Response::I32(self.backend.get_num_lobby_members(lobby_id))
            }
            Request::MmGetLobbyMemberByIndex { lobby_id, member_index } => {
                Response::U64(self.backend.get_lobby_member_by_index(lobby_id, member_index))
            }
            Request::MmGetLobbyData { lobby_id, key } => {
                Response::Text(self.backend.get_lobby_data(lobby_id, &key))
            }
            Request::MmSetLobbyData { lobby_id, key, value } => {
                Response::Bool(self.backend.set_lobby_data(lobby_id, &key, &value))
            }
            Request::MmGetLobbyMemberData { lobby_id, user_id, key } => {
                Response::Text(self.backend.get_lobby_member_data(lobby_id, user_id, &key))
            }
            Request::MmSetLobbyMemberData { lobby_id, key, value } => {
                self.backend.set_lobby_member_data(lobby_id, &key, &value);
                Response::Unit
            }
            Request::MmSendLobbyChatMsg { lobby_id, body } => {
                Response::Bool(self.backend.send_lobby_chat_msg(lobby_id, &body))
            }
            Request::MmGetLobbyChatEntry { lobby_id, chat_id, max_bytes } => {
                let (len, user_id, entry_type, data) =
                    self.backend.get_lobby_chat_entry(lobby_id, chat_id, max_bytes);
                Response::ChatEntry { len, user_id, entry_type, data }
            }
            Request::MmGetLobbyMemberLimit { lobby_id } => {
                Response::I32(self.backend.get_lobby_member_limit(lobby_id))
            }
            Request::MmSetLobbyJoinable { lobby_id, joinable } => {
                Response::Bool(self.backend.set_lobby_joinable(lobby_id, joinable))
            }
            Request::MmGetLobbyOwner { lobby_id } => Response::U64(self.backend.get_lobby_owner(lobby_id)),

            Request::NetSendP2pPacket { remote_id, send_type, channel, data } => {
                Response::Bool(self.backend.send_p2p_packet(remote_id, send_type, channel, &data))
            }
            Request::NetIsP2pPacketAvailable { channel } => {
                let (available, msg_size) = self.backend.is_p2p_packet_available(channel);
                Response::P2pAvailable { available, msg_size }
            }
            Request::NetReadP2pPacket { max_bytes, channel } => {
                let (ok, remote_id, data) = self.backend.read_p2p_packet(max_bytes, channel);
                Response::P2pPacket { ok, remote_id, data }
            }
            Request::NetAcceptP2pSessionWithUser { remote_id } => {
                Response::Bool(self.backend.accept_p2p_session_with_user(remote_id))
            }
            Request::NetCloseP2pSessionWithUser { remote_id } => {
                Response::Bool(self.backend.close_p2p_session_with_user(remote_id))
            }
        }
    }
}

/// Multi-peer in-memory Steamworks simulator for tests.
pub mod mock {
    use std::collections::{BTreeMap, BTreeSet, VecDeque};
    use std::sync::{Arc, Mutex};

    use super::SteamBackend;
    use crate::wire::{callback_id, win32_payload, DispatchedCallback};

    #[derive(Default)]
    struct Lobby {
        id: u64,
        owner: u64,
        max_members: i32,
        joinable: bool,
        members: Vec<u64>,
        data: BTreeMap<String, String>,
        member_data: BTreeMap<(u64, String), String>,
        chat: Vec<(u64, Vec<u8>)>,
    }

    #[derive(Default)]
    struct PeerInbox {
        name: String,
        callbacks: VecDeque<DispatchedCallback>,
        accepted_p2p: BTreeSet<u64>,
        pending_p2p_reqs: BTreeSet<u64>,
        p2p_queues: BTreeMap<i32, VecDeque<(u64, Vec<u8>)>>,
    }

    #[derive(Default)]
    struct NetworkState {
        next_call: u64,
        next_lobby: u64,
        peers: BTreeMap<u64, PeerInbox>,
        lobbies: BTreeMap<u64, Lobby>,
    }

    #[derive(Clone, Default)]
    pub struct MockSteamNetwork {
        state: Arc<Mutex<NetworkState>>,
    }

    impl MockSteamNetwork {
        pub fn new() -> Self {
            Self::default()
        }

        pub fn add_peer(&self, steam_id: u64, name: &str) -> MockPeer {
            let mut s = self.state.lock().unwrap();
            s.peers.insert(steam_id, PeerInbox { name: name.to_owned(), ..Default::default() });
            MockPeer { net: self.clone(), steam_id, initialized: false, last_lobby_list: Vec::new() }
        }
    }

    pub struct MockPeer {
        net: MockSteamNetwork,
        steam_id: u64,
        initialized: bool,
        last_lobby_list: Vec<u64>,
    }

    impl SteamBackend for MockPeer {
        fn init(&mut self, _app_id: u32) -> bool {
            self.initialized = true;
            true
        }

        fn shutdown(&mut self) {
            self.initialized = false;
        }

        fn poll_callback(&mut self) -> Option<DispatchedCallback> {
            let mut s = self.net.state.lock().unwrap();
            s.peers.get_mut(&self.steam_id)?.callbacks.pop_front()
        }

        fn b_logged_on(&mut self) -> bool {
            self.initialized
        }

        fn get_steam_id(&mut self) -> u64 {
            self.steam_id
        }

        fn start_voice_recording(&mut self) {}
        fn stop_voice_recording(&mut self) {}
        fn get_available_voice(&mut self, _desired_sample_rate: u32) -> (u32, u32, u32) {
            (3, 0, 0) // k_EVoiceResultNoData
        }
        fn get_voice(&mut self, _want_compressed: bool, _max_dest: u32) -> (u32, Vec<u8>) {
            (3, Vec::new())
        }
        fn decompress_voice(&mut self, _compressed: &[u8], _max_dest: u32, _rate: u32) -> (u32, Vec<u8>) {
            (3, Vec::new())
        }

        fn get_persona_name(&mut self) -> String {
            let s = self.net.state.lock().unwrap();
            s.peers.get(&self.steam_id).map(|p| p.name.clone()).unwrap_or_default()
        }

        fn get_friend_persona_name(&mut self, steam_id: u64) -> String {
            let s = self.net.state.lock().unwrap();
            s.peers.get(&steam_id).map(|p| p.name.clone()).unwrap_or_default()
        }

        fn request_lobby_list(&mut self) -> u64 {
            let mut s = self.net.state.lock().unwrap();
            s.next_call += 1;
            let call = s.next_call;
            let ids: Vec<u64> = s.lobbies.values().filter(|l| l.joinable).map(|l| l.id).collect();
            let count = ids.len() as u32;
            self.last_lobby_list = ids;
            if let Some(p) = s.peers.get_mut(&self.steam_id) {
                p.callbacks.push_back(DispatchedCallback {
                    callback_id: callback_id::LOBBY_MATCH_LIST,
                    async_call: call,
                    io_failure: false,
                    payload_win32: win32_payload::lobby_match_list(count),
                });
            }
            call
        }

        fn get_lobby_by_index(&mut self, index: i32) -> u64 {
            self.last_lobby_list.get(index as usize).copied().unwrap_or(0)
        }

        fn create_lobby(&mut self, _lobby_type: i32, max_members: i32) -> u64 {
            let mut s = self.net.state.lock().unwrap();
            s.next_call += 1;
            let call = s.next_call;
            s.next_lobby += 1;
            let lobby_id = 0x0186_0000_0000_0000 | s.next_lobby;
            s.lobbies.insert(
                lobby_id,
                Lobby {
                    id: lobby_id,
                    owner: self.steam_id,
                    max_members,
                    joinable: true,
                    members: vec![self.steam_id],
                    ..Default::default()
                },
            );
            if let Some(p) = s.peers.get_mut(&self.steam_id) {
                p.callbacks.push_back(DispatchedCallback {
                    callback_id: callback_id::LOBBY_CREATED,
                    async_call: call,
                    io_failure: false,
                    payload_win32: win32_payload::lobby_created(1, lobby_id),
                });
            }
            call
        }

        fn join_lobby(&mut self, lobby_id: u64) -> u64 {
            let mut s = self.net.state.lock().unwrap();
            s.next_call += 1;
            let call = s.next_call;
            let mut joined = false;
            let mut existing_members = Vec::new();
            if let Some(lobby) = s.lobbies.get_mut(&lobby_id) {
                if lobby.joinable && (lobby.members.len() as i32) < lobby.max_members {
                    existing_members = lobby.members.clone();
                    if !lobby.members.contains(&self.steam_id) {
                        lobby.members.push(self.steam_id);
                    }
                    joined = true;
                }
            }
            let response = if joined { 1 } else { 2 };
            if let Some(p) = s.peers.get_mut(&self.steam_id) {
                p.callbacks.push_back(DispatchedCallback {
                    callback_id: callback_id::LOBBY_ENTER,
                    async_call: call,
                    io_failure: false,
                    payload_win32: win32_payload::lobby_enter(lobby_id, 0, false, response),
                });
            }
            if joined {
                for member in existing_members {
                    if let Some(p) = s.peers.get_mut(&member) {
                        p.callbacks.push_back(DispatchedCallback {
                            callback_id: callback_id::LOBBY_CHAT_UPDATE,
                            async_call: 0,
                            io_failure: false,
                            payload_win32: win32_payload::lobby_chat_update(lobby_id, self.steam_id, self.steam_id, 1),
                        });
                    }
                }
            }
            call
        }

        fn leave_lobby(&mut self, lobby_id: u64) {
            let mut s = self.net.state.lock().unwrap();
            let mut remaining = Vec::new();
            if let Some(lobby) = s.lobbies.get_mut(&lobby_id) {
                lobby.members.retain(|&m| m != self.steam_id);
                remaining = lobby.members.clone();
                if lobby.owner == self.steam_id {
                    if let Some(&new_owner) = lobby.members.first() {
                        lobby.owner = new_owner;
                    }
                }
            }
            if remaining.is_empty() {
                s.lobbies.remove(&lobby_id);
            } else {
                for member in remaining {
                    if let Some(p) = s.peers.get_mut(&member) {
                        p.callbacks.push_back(DispatchedCallback {
                            callback_id: callback_id::LOBBY_CHAT_UPDATE,
                            async_call: 0,
                            io_failure: false,
                            payload_win32: win32_payload::lobby_chat_update(lobby_id, self.steam_id, self.steam_id, 2),
                        });
                    }
                }
            }
        }

        fn get_num_lobby_members(&mut self, lobby_id: u64) -> i32 {
            let s = self.net.state.lock().unwrap();
            s.lobbies.get(&lobby_id).map(|l| l.members.len() as i32).unwrap_or(0)
        }

        fn get_lobby_member_by_index(&mut self, lobby_id: u64, member_index: i32) -> u64 {
            let s = self.net.state.lock().unwrap();
            s.lobbies
                .get(&lobby_id)
                .and_then(|l| l.members.get(member_index as usize).copied())
                .unwrap_or(0)
        }

        fn get_lobby_data(&mut self, lobby_id: u64, key: &str) -> String {
            let s = self.net.state.lock().unwrap();
            s.lobbies
                .get(&lobby_id)
                .and_then(|l| l.data.get(key).cloned())
                .unwrap_or_default()
        }

        fn set_lobby_data(&mut self, lobby_id: u64, key: &str, value: &str) -> bool {
            let mut s = self.net.state.lock().unwrap();
            let Some(lobby) = s.lobbies.get_mut(&lobby_id) else { return false };
            lobby.data.insert(key.to_owned(), value.to_owned());
            true
        }

        fn get_lobby_member_data(&mut self, lobby_id: u64, user_id: u64, key: &str) -> String {
            let s = self.net.state.lock().unwrap();
            s.lobbies
                .get(&lobby_id)
                .and_then(|l| l.member_data.get(&(user_id, key.to_owned())).cloned())
                .unwrap_or_default()
        }

        fn set_lobby_member_data(&mut self, lobby_id: u64, key: &str, value: &str) {
            let mut s = self.net.state.lock().unwrap();
            if let Some(lobby) = s.lobbies.get_mut(&lobby_id) {
                lobby.member_data.insert((self.steam_id, key.to_owned()), value.to_owned());
            }
        }

        fn send_lobby_chat_msg(&mut self, lobby_id: u64, body: &[u8]) -> bool {
            let mut s = self.net.state.lock().unwrap();
            let (chat_id, members) = {
                let Some(lobby) = s.lobbies.get_mut(&lobby_id) else { return false };
                let id = lobby.chat.len() as u32;
                lobby.chat.push((self.steam_id, body.to_vec()));
                (id, lobby.members.clone())
            };
            for m in members {
                if let Some(p) = s.peers.get_mut(&m) {
                    p.callbacks.push_back(DispatchedCallback {
                        callback_id: callback_id::LOBBY_CHAT_MSG,
                        async_call: 0,
                        io_failure: false,
                        payload_win32: win32_payload::lobby_chat_msg(lobby_id, self.steam_id, 1, chat_id),
                    });
                }
            }
            true
        }

        fn get_lobby_chat_entry(&mut self, lobby_id: u64, chat_id: i32, max_bytes: u32) -> (i32, u64, i32, Vec<u8>) {
            let s = self.net.state.lock().unwrap();
            let Some((user_id, msg)) = s.lobbies.get(&lobby_id).and_then(|l| l.chat.get(chat_id as usize)) else {
                return (0, 0, 0, Vec::new());
            };
            let take = msg.len().min(max_bytes as usize);
            (take as i32, *user_id, 1, msg[..take].to_vec())
        }

        fn get_lobby_member_limit(&mut self, lobby_id: u64) -> i32 {
            let s = self.net.state.lock().unwrap();
            s.lobbies.get(&lobby_id).map(|l| l.max_members).unwrap_or(0)
        }

        fn set_lobby_joinable(&mut self, lobby_id: u64, joinable: bool) -> bool {
            let mut s = self.net.state.lock().unwrap();
            let Some(lobby) = s.lobbies.get_mut(&lobby_id) else { return false };
            lobby.joinable = joinable;
            true
        }

        fn get_lobby_owner(&mut self, lobby_id: u64) -> u64 {
            let s = self.net.state.lock().unwrap();
            s.lobbies.get(&lobby_id).map(|l| l.owner).unwrap_or(0)
        }

        fn send_p2p_packet(&mut self, remote_id: u64, _send_type: i32, channel: i32, data: &[u8]) -> bool {
            let mut s = self.net.state.lock().unwrap();
            let Some(peer) = s.peers.get_mut(&remote_id) else { return false };
            if !peer.accepted_p2p.contains(&self.steam_id) && peer.pending_p2p_reqs.insert(self.steam_id) {
                peer.callbacks.push_back(DispatchedCallback {
                    callback_id: callback_id::P2P_SESSION_REQUEST,
                    async_call: 0,
                    io_failure: false,
                    payload_win32: win32_payload::p2p_session_request(self.steam_id),
                });
            }
            peer.p2p_queues.entry(channel).or_default().push_back((self.steam_id, data.to_vec()));
            true
        }

        fn is_p2p_packet_available(&mut self, channel: i32) -> (bool, u32) {
            let s = self.net.state.lock().unwrap();
            let Some(peer) = s.peers.get(&self.steam_id) else { return (false, 0) };
            match peer.p2p_queues.get(&channel).and_then(|q| q.front()) {
                Some((sender, data)) if peer.accepted_p2p.contains(sender) => (true, data.len() as u32),
                _ => (false, 0),
            }
        }

        fn read_p2p_packet(&mut self, max_bytes: u32, channel: i32) -> (bool, u64, Vec<u8>) {
            let mut s = self.net.state.lock().unwrap();
            let Some(peer) = s.peers.get_mut(&self.steam_id) else {
                return (false, 0, Vec::new());
            };
            let accepted = peer.accepted_p2p.clone();
            let Some(q) = peer.p2p_queues.get_mut(&channel) else {
                return (false, 0, Vec::new());
            };
            if q.front().is_none_or(|(sender, _)| !accepted.contains(sender)) {
                return (false, 0, Vec::new());
            }
            let (sender, mut data) = q.pop_front().unwrap();
            data.truncate(max_bytes as usize);
            (true, sender, data)
        }

        fn accept_p2p_session_with_user(&mut self, remote_id: u64) -> bool {
            let mut s = self.net.state.lock().unwrap();
            let Some(peer) = s.peers.get_mut(&self.steam_id) else { return false };
            peer.pending_p2p_reqs.remove(&remote_id);
            peer.accepted_p2p.insert(remote_id);
            true
        }

        fn close_p2p_session_with_user(&mut self, remote_id: u64) -> bool {
            let mut s = self.net.state.lock().unwrap();
            let Some(peer) = s.peers.get_mut(&self.steam_id) else { return false };
            peer.accepted_p2p.remove(&remote_id);
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::mock::MockSteamNetwork;
    use super::*;
    use crate::wire::{callback_id, decode_response, encode_request, encode_response};

    #[test]
    fn two_player_lobby_chat_and_p2p_session_end_to_end() {
        let net = MockSteamNetwork::new();
        let host_id = 76561198000000001;
        let guest_id = 76561198000000002;
        let mut host = SteamRuntime::new(net.add_peer(host_id, "HostPlayer"));
        let mut guest = SteamRuntime::new(net.add_peer(guest_id, "GuestPlayer"));

        let rpc = |rt: &mut SteamRuntime<_>, req: Request| {
            let req_bytes = encode_request(&req);
            let resp = rt.dispatch(crate::wire::decode_request(&req_bytes).unwrap());
            decode_response(&encode_response(&resp)).unwrap()
        };

        assert_eq!(rpc(&mut host, Request::Init { app_id: 3910 }), Response::Bool(true));
        assert_eq!(rpc(&mut guest, Request::Init { app_id: 3910 }), Response::Bool(true));
        assert_eq!(rpc(&mut host, Request::UserGetSteamId), Response::U64(host_id));
        assert_eq!(
            rpc(&mut guest, Request::FriendsGetFriendPersonaName { steam_id: host_id }),
            Response::Text("HostPlayer".into())
        );

        // Host creates a lobby and gets LobbyCreated_t in Win32 pack(8) layout.
        let Response::U64(create_call) = rpc(&mut host, Request::MmCreateLobby { lobby_type: 2, max_members: 8 }) else {
            panic!("expected call handle");
        };
        let Response::Callback(Some(cb)) = rpc(&mut host, Request::PollCallback) else {
            panic!("expected LobbyCreated_t");
        };
        assert_eq!(cb.callback_id, callback_id::LOBBY_CREATED);
        assert_eq!(cb.async_call, create_call);
        assert_eq!(cb.payload_win32.len(), 16);
        assert_eq!(u32::from_le_bytes(cb.payload_win32[0..4].try_into().unwrap()), 1);
        let lobby_id = u64::from_le_bytes(cb.payload_win32[8..16].try_into().unwrap());
        assert_ne!(lobby_id, 0);

        assert_eq!(
            rpc(&mut host, Request::MmSetLobbyData { lobby_id, key: "name".into(), value: "Civ3 Match".into() }),
            Response::Bool(true)
        );

        // Guest lists lobbies, sees the host's lobby, and joins it.
        let Response::U64(list_call) = rpc(&mut guest, Request::MmRequestLobbyList) else { panic!() };
        let Response::Callback(Some(list_cb)) = rpc(&mut guest, Request::PollCallback) else { panic!() };
        assert_eq!(list_cb.callback_id, callback_id::LOBBY_MATCH_LIST);
        assert_eq!(list_cb.async_call, list_call);
        assert_eq!(u32::from_le_bytes(list_cb.payload_win32[0..4].try_into().unwrap()), 1);
        assert_eq!(rpc(&mut guest, Request::MmGetLobbyByIndex { index: 0 }), Response::U64(lobby_id));
        assert_eq!(
            rpc(&mut guest, Request::MmGetLobbyData { lobby_id, key: "name".into() }),
            Response::Text("Civ3 Match".into())
        );

        let Response::U64(join_call) = rpc(&mut guest, Request::MmJoinLobby { lobby_id }) else { panic!() };
        let Response::Callback(Some(enter_cb)) = rpc(&mut guest, Request::PollCallback) else { panic!() };
        assert_eq!(enter_cb.callback_id, callback_id::LOBBY_ENTER);
        assert_eq!(enter_cb.async_call, join_call);
        assert_eq!(enter_cb.payload_win32.len(), 24);
        assert_eq!(u32::from_le_bytes(enter_cb.payload_win32[16..20].try_into().unwrap()), 1);
        assert_eq!(rpc(&mut host, Request::MmGetNumLobbyMembers { lobby_id }), Response::I32(2));
        assert_eq!(rpc(&mut guest, Request::MmGetLobbyOwner { lobby_id }), Response::U64(host_id));

        // Host receives LobbyChatUpdate_t when guest joins.
        let Response::Callback(Some(upd_cb)) = rpc(&mut host, Request::PollCallback) else { panic!() };
        assert_eq!(upd_cb.callback_id, callback_id::LOBBY_CHAT_UPDATE);
        assert_eq!(upd_cb.payload_win32.len(), 32);

        // Guest sends lobby chat message; host reads it.
        assert_eq!(
            rpc(&mut guest, Request::MmSendLobbyChatMsg { lobby_id, body: b"ready!".to_vec() }),
            Response::Bool(true)
        );
        let Response::Callback(Some(chat_cb)) = rpc(&mut host, Request::PollCallback) else { panic!() };
        assert_eq!(chat_cb.callback_id, callback_id::LOBBY_CHAT_MSG);
        let chat_id = u32::from_le_bytes(chat_cb.payload_win32[20..24].try_into().unwrap()) as i32;
        assert_eq!(
            rpc(&mut host, Request::MmGetLobbyChatEntry { lobby_id, chat_id, max_bytes: 256 }),
            Response::ChatEntry { len: 6, user_id: guest_id, entry_type: 1, data: b"ready!".to_vec() }
        );

        // Guest sends a P2P packet -> host gets P2PSessionRequest_t -> host accepts -> host reads packet.
        assert_eq!(
            rpc(&mut guest, Request::NetSendP2pPacket { remote_id: host_id, send_type: 2, channel: 0, data: vec![0x76, 0x38, 1, 2] }),
            Response::Bool(true)
        );
        assert_eq!(rpc(&mut host, Request::NetIsP2pPacketAvailable { channel: 0 }), Response::P2pAvailable { available: false, msg_size: 0 });
        let Response::Callback(Some(p2p_req)) = rpc(&mut host, Request::PollCallback) else { panic!() };
        assert_eq!(p2p_req.callback_id, callback_id::P2P_SESSION_REQUEST);
        assert_eq!(u64::from_le_bytes(p2p_req.payload_win32[0..8].try_into().unwrap()), guest_id);
        assert_eq!(rpc(&mut host, Request::NetAcceptP2pSessionWithUser { remote_id: guest_id }), Response::Bool(true));
        assert_eq!(rpc(&mut host, Request::NetIsP2pPacketAvailable { channel: 0 }), Response::P2pAvailable { available: true, msg_size: 4 });
        assert_eq!(
            rpc(&mut host, Request::NetReadP2pPacket { max_bytes: 64, channel: 0 }),
            Response::P2pPacket { ok: true, remote_id: guest_id, data: vec![0x76, 0x38, 1, 2] }
        );

        // Batch callback drain: enqueue 3 lobby chat messages and drain all 3 in ONE RPC.
        for msg in [b"m1".as_slice(), b"m2".as_slice(), b"m3".as_slice()] {
            assert_eq!(
                rpc(&mut guest, Request::MmSendLobbyChatMsg { lobby_id, body: msg.to_vec() }),
                Response::Bool(true)
            );
        }
        let Response::Callbacks(batch) = rpc(&mut host, Request::PollCallbacksBatch { max_count: 32 }) else {
            panic!("expected Callbacks batch");
        };
        assert_eq!(batch.len(), 3);
        assert!(batch.iter().all(|c| c.callback_id == callback_id::LOBBY_CHAT_MSG));
        assert_eq!(rpc(&mut host, Request::PollCallbacksBatch { max_count: 32 }), Response::Callbacks(Vec::new()));
    }
}
