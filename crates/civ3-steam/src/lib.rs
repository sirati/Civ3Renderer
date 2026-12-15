//! Cross-platform native Steamworks bridge for Civilization III: Conquests
//! (Steam AppID 3910, SDK 1.32).
//!
//! Architecture (mirrors `civ3-audio` + `civ3-sound-dll`):
//! - The 32-bit guest `steam_api.dll` (`crates/civ3-steam-dll`) exports the 13
//!   functions imported by Steam `Civ3Conquests.exe` and forwards calls over
//!   `civ3r_native.dll` (`CALL_STEAM`) using [`wire`].
//! - On the 64-bit native host (`x86_64` Linux, `aarch64`/`x86_64` macOS, or
//!   `x86_64` Windows under `WineWoW64onWindows`), [`native`] loads the host's
//!   installed 64-bit Steam client (`steamclient.so`, `steamclient.dylib`, or
//!   `steamclient64.dll`), drives `ISteamClient017` and the 5 interfaces Civ3
//!   calls, and converts callback structs into the exact 32-bit Windows
//!   `#pragma pack(push, 8)` layout expected by `Civ3Conquests.exe`.

pub mod backend;
#[cfg(not(target_arch = "x86"))]
pub mod native;
pub mod wire;

pub const CIV3_APP_ID: u32 = 3910;
