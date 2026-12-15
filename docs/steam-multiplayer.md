# Steam edition and Steam multiplayer bridge

Civ3Renderer supports the Steam edition of Civilization III: Complete (App ID `3910`) on Windows (`WineWoW64onWindows`), Linux, and macOS by bridging `steam_api.dll` through `civ3r_native` to the host's native 64-bit Steam client.

## What the Steam `Civ3Conquests.exe` uses

Disassembly of the Steam `Civ3Conquests.exe` (VC6, March 2015, `.rdata` `0x682000..0x69D000`) and its bundled `steam_api.dll` (Steamworks SDK 1.32) shows:

- **13 imports from `steam_api.dll`**:
  `SteamAPI_RestartAppIfNecessary`, `SteamAPI_Init`, `SteamAPI_Shutdown`, `SteamAPI_RunCallbacks`, `SteamAPI_RegisterCallback`, `SteamAPI_UnregisterCallback`, `SteamAPI_RegisterCallResult`, `SteamAPI_UnregisterCallResult`, `SteamUser`, `SteamFriends`, `SteamMatchmaking`, `SteamNetworking`, `SteamController`.
- **Steamworks interfaces and methods**:
  - `SteamClient017`, `SteamUtils007` (internal to initialization and callback dispatch)
  - `SteamUser018`: `BLoggedOn`, `GetSteamID`, and voice methods (`StartVoiceRecording`, `StopVoiceRecording`, `GetAvailableVoice`, `GetVoice`, `DecompressVoice`)
  - `SteamFriends015`: `GetFriendPersonaName`
  - `SteamMatchMaking009`: `RequestLobbyList`, `GetLobbyByIndex`, `CreateLobby`, `JoinLobby`, `LeaveLobby`, `GetNumLobbyMembers`, `GetLobbyMemberByIndex`, `GetLobbyData`, `SetLobbyData`, `GetLobbyMemberData`, `SendLobbyChatMsg`, `GetLobbyChatEntry`, `GetLobbyMemberLimit`, `SetLobbyJoinable`, `GetLobbyOwner`
  - `SteamNetworking005`: `SendP2PPacket`, `IsP2PPacketAvailable`, `ReadP2PPacket`, `AcceptP2PSessionWithUser` (actual game packets travel over Steam P2P, not only lobby matchmaking)
  - `ISteamController`: `Shutdown` (called once at exit)
- **Callbacks**: `101` (`SteamServersConnected_t`), `103` (`SteamServersDisconnected_t`), `333` (`GameLobbyJoinRequested_t`), `506` (`LobbyChatUpdate_t`), `507` (`LobbyChatMsg_t`), `1202` (`P2PSessionRequest_t`).
- **Async call results**: `504` (`LobbyEnter_t`), `510` (`LobbyMatchList_t`), `513` (`LobbyCreated_t`).

Note that Steam's `MP_CHOOSE_GAMETYPE` handler (`0x55AF95`) still initializes DirectPlay 8 before entering Multiplayer. On Linux and macOS Wine provides `dpnet.dll`; on Windows `WineWoW64onWindows`, DirectPlay 8 must still be registered (handled automatically by admin installs, or caught by Civ3Renderer's missing-DirectPlay notice).

## Architecture

Instead of shipping a separate `lsteamclient` unixlib or modifying Wine's registry, Steam bridging mirrors the native audio shim (`sound.dll` -> `civ3r_native`):

1. **`crates/civ3-steam-dll`** (`i686-pc-windows-gnu` -> `steam_api.dll`):
   Exports the exact 13 `steam_api.dll` symbols and exposes 32-bit MSVC `__thiscall` vtables (`ISteamUser018`, `ISteamFriends015`, `ISteamMatchMaking009`, `ISteamNetworking005`, `ISteamController`) plus `CCallbackBase` registration and dispatch. Every call is encoded into a flat wire buffer and dispatched to `civ3r_native.dll` via `CALL_STEAM = 10`. If `civ3r_native.dll` is absent, the DLL falls back transparently to `steam_api_orig.dll`.
2. **`crates/civ3r-native`** (`CALL_STEAM = 10`):
   Routes `SteamCall` requests from 32-bit Wine PE into the 64-bit host `civ3-steam` runtime, retrying oversized responses cleanly with `STATUS_BUFFER_TOO_SMALL`.
3. **`crates/civ3-steam`** (host 64-bit):
   - `wire.rs` (`#![forbid(unsafe_code)]`): binary wire codec and host -> 32-bit Windows `pack(8)` callback struct translation (`LobbyEnter_t`, `LobbyChatUpdate_t`, `LobbyCreated_t` all differ between Unix `pack(4)` and Windows `pack(8)`).
   - `backend.rs` (`#![forbid(unsafe_code)]`): `SteamBackend` trait, `SteamRuntime<B>`, and an in-memory multi-peer `MockSteamNetwork` used for end-to-end tests.
   - `native.rs`: loads the host's native 64-bit Steam client at runtime (no Valve SDK headers or binaries are shipped):
     - **Windows (`WineWoW64onWindows`)**: reads `HKCU\Software\Valve\Steam\ActiveProcess\SteamClientDll64` (falling back to `%ProgramFiles(x86)%\Steam\steamclient64.dll`) and loads it with `LOAD_WITH_ALTERED_SEARCH_PATH`.
     - **Linux**: checks `CIV3R_STEAMCLIENT_PATH`, `STEAM_COMPAT_CLIENT_INSTALL_PATH`, `~/.steam/sdk64/steamclient.so`, `~/.local/share/Steam/linux64/steamclient.so`, and `~/.steam/root/linux64/steamclient.so`.
     - **macOS**: checks `CIV3R_STEAMCLIENT_PATH`, `STEAM_COMPAT_CLIENT_INSTALL_PATH`, `~/Library/Application Support/Steam/Steam.AppBundle/Steam/Contents/MacOS/steamclient.dylib`, and `steamclient.dylib` on the dyld search path.

## Platform setup notes

- **Have the host Steam client running and logged in** before starting the game.
- **Windows (`WineWoW64onWindows`)**: `install-windows.ps1` and `install-windows-wsl` automatically back up `steam_api.dll` to `steam_api_orig.dll` and install the shim when a Steam install is detected; `uninstall-windows.ps1` restores it. `civ3r-wow64.cmd` sets `SteamAppId=3910` and `SteamGameId=3910`.
- **Linux**: `tools/play` stages `steam_api.dll` and `steam_api_orig.dll` into the private runtime directory and sets `SteamAppId=3910` / `SteamGameId=3910`.
- **macOS**: `civ3-play-macos` stages `steam_api.dll` and sets `SteamAppId=3910` / `SteamGameId=3910`. On Apple Silicon, native ARM64 Wine loads the ARM64 slice of macOS Steam's universal `steamclient.dylib` directly. If macOS Steam refuses IPC from a process it did not launch, add Civ3Renderer as a non-Steam shortcut in Steam or set `CIV3R_STEAMCLIENT_PATH` if Steam is installed in a non-default location.
