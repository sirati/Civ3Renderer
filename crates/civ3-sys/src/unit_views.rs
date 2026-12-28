//! The animator's viewport-limited unit list and the functions it uses to
//! choose a tile's units. The original elapsed-time update can consume a
//! separate full-map unit/effect argument array without moving the camera
//! or overwriting the animator's drawing lists. All calls and live pointers
//! remain on the game's thread.

use std::cell::RefCell;

use inproc::Ptr32;
use inproc::mem::{BulkReader, MemReader};

use crate::modal::FunctionSite;
use crate::{Build, Civ3, Civ3Error, MapInfo, TileRecord, layout as L};

thread_local! {
    static ANIM_MEM: RefCell<MemReader> = RefCell::new(MemReader::with_capacity(2064));
    static ANIM_BULK: RefCell<BulkReader> = RefCell::new(BulkReader::with_limits(512, 64 * 1024));
}

inproc::fastcall_hook! {
    /// `void Animator::build_unit_list(this)`.
    pub mod build_unit_list(animator, edx;) -> ();
}

inproc::fastcall_hook! {
    /// `void Units_Image_Data::update(this, float seconds, Unit **units,
    /// int count, vector<FLC_Animation *> *effects)` (PCGames 0x405FF0).
    /// `seconds` is the unchanged IEEE-754 stack word, not an integer time.
    pub mod advance_animations(images, edx; seconds, units, count, effects) -> ();
}

inproc::thiscall_fn! {
    /// `bool Unit::is_visible_to_civ(this, civ, check_detectors)`.
    pub fn visible_to(unit; civ, check_detectors) -> u32;
}

inproc::thiscall_fn! {
    /// `bool Unit::tile_visible_now(this, civ, x, y)` (0x4F0DE0),
    /// including debug and shared vision.
    pub fn tile_visible(unit; civ, x, y) -> u32;
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Sites {
    pub build_unit_list: FunctionSite,
    pub advance_animations: FunctionSite,
    pub visible_to: FunctionSite,
    pub tile_visible: FunctionSite,
}

pub fn sites(build: Build) -> Option<Sites> {
    match build {
        Build::PcGames => Some(Sites {
            // sub esp,14h / push ebx / mov ebx,ecx
            build_unit_list: (0x4E_F4D0, &[0x83, 0xEC, 0x14, 0x53, 0x8B, 0xD9]),
            // fld [esp+4] / fcomp [6653B4h]. Both instructions use
            // unchanged stack/absolute addressing in the trampoline.
            advance_animations: (0x40_5FF0, &[0xD9, 0x44, 0x24, 0x04, 0xD8, 0x1D, 0xB4, 0x53, 0x66, 0x00]),
            // sub esp,14h / push ebx / mov ebx,[esp+1Ch]
            visible_to: (0x5B_B360, &[0x83, 0xEC, 0x14, 0x53, 0x8B, 0x5C, 0x24, 0x1C]),
            // push ecx / push ebx / mov ebx,ecx / push esi
            tile_visible: (0x4F_0DE0, &[0x51, 0x53, 0x8B, 0xD9, 0x56]),
        }),
        Build::Steam => Some(Sites {
            build_unit_list: (0x4F_8400, &[0x83, 0xEC, 0x10, 0x53, 0x8B, 0xD9]),
            advance_animations: (0x40_65D0, &[0xD9, 0x44, 0x24, 0x04, 0xD8, 0x1D, 0x14, 0x24, 0x68, 0x00]),
            visible_to: (0x5C_A190, &[0x83, 0xEC, 0x10, 0x53, 0x8B, 0x5C, 0x24, 0x18]),
            tile_visible: (0x4F_9E70, &[0x51, 0x53, 0x8B, 0xD9, 0x56]),
        }),
        Build::Gog => None,
    }
}

/// The animator's extra per-unit display gates (docs §10.2), relative to
/// `Unit *`. `bypass_fog` is used for effects that remain visible while
/// their animation crosses a tile boundary.
pub fn display_flags(unit: u32) -> Result<(bool, bool), Civ3Error> {
    let p = Ptr32::<u8>::new(unit);
    let suppressed = p.offset::<u8>(0x259)?.read()? != 0;
    let bypass_fog = p.offset::<u8>(0x24F)?.read()? != 0;
    Ok((suppressed, bypass_fog))
}


/// Native animation-list membership, independent of its drawing array.
/// This is Unit+0x24D, *not* the selectable-unit flag at +0x24C. The worker
/// animation queue (0x406963) and pending-animation loop (0x4EEC97) use it
/// to decide whether to play an animation or finish/seek it immediately.
/// `reset` mirrors the original list builder's loaded-animation reset.
pub fn set_animation_member(unit: u32, member: bool, reset: bool) -> Result<(), Civ3Error> {
    set_animation_member_with_loaded(unit, member, reset, None)
}

/// Like [`set_animation_member`], skipping the `Unit+0x38D` read when the
/// caller already knows `anim_loaded` from a bulk [`crate::DisplayFlags`] read.
pub fn set_animation_member_with_loaded(
    unit: u32,
    member: bool,
    reset: bool,
    anim_loaded: Option<bool>,
) -> Result<(), Civ3Error> {
    let p = Ptr32::<u8>::new(unit);
    p.offset::<u8>(0x24D)?.write(&u8::from(member))?;
    if reset {
        let loaded = match anim_loaded {
            Some(v) => v,
            None => p.offset::<u8>(0x38D)?.read()? != 0,
        };
        if loaded {
            p.offset::<u32>(0x3A8)?.write(&0)?;
        }
    }
    Ok(())
}

/// Snapshot of Civ3's pending one-shot unit animation queue
/// (`Animator+0x100C..0x1810`), read in 1 syscall when idle and 2 syscalls
/// when units are queued.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PendingQueue {
    /// Tiles `(x, y)` of all queued pending-animation units.
    pub tiles: Vec<(i32, i32)>,
    /// Whether any of the first 16 queued units has its moving byte (`+0x5D`)
    /// set (for frame-time instrumentation).
    pub any_moving: bool,
}

/// Reads both pending unit tiles and the `any_moving` flag from
/// `Animator+0x100C..0x1810` in at most 2 syscalls.
pub fn pending_unit_queue(game: Civ3) -> Result<PendingQueue, Civ3Error> {
    const QUEUE_OFFSET: u32 = 0x100C;
    const COUNT_OFFSET: u32 = 0x180C;
    const QUEUE_SPAN: usize = (COUNT_OFFSET + 4 - QUEUE_OFFSET) as usize;
    const UNIT_SPAN_START: u32 = 0x24;
    const UNIT_MOVING_REL: usize = (0x5D - UNIT_SPAN_START) as usize;
    const UNIT_SPAN_LEN: usize = UNIT_MOVING_REL + 1;

    let animator = game.addrs.main_screen_form + L::MAIN_SCREEN_FORM_ANIMATOR;
    let mut ptrs: Vec<u32> = Vec::new();
    ANIM_MEM.with_borrow_mut(|r| -> Result<(), Civ3Error> {
        let slice = r.read_exact(animator + QUEUE_OFFSET, QUEUE_SPAN)?;
        let count = slice.read_i32((COUNT_OFFSET - QUEUE_OFFSET) as usize)?.clamp(0, 512) as usize;
        if count == 0 {
            return Ok(());
        }
        ptrs.reserve(count);
        for i in 0..count {
            let ptr = slice.read_u32(i * 4)?;
            if ptr != 0 {
                ptrs.push(ptr);
            }
        }
        Ok(())
    })?;
    if ptrs.is_empty() {
        return Ok(PendingQueue::default());
    }
    let mut tiles = Vec::with_capacity(ptrs.len());
    let mut any_moving = false;
    ANIM_BULK.with_borrow_mut(|bulk| -> Result<(), Civ3Error> {
        bulk.clear();
        for &ptr in &ptrs {
            bulk.push(ptr.wrapping_add(UNIT_SPAN_START), UNIT_SPAN_LEN);
        }
        bulk.execute();
        for i in 0..ptrs.len() {
            let s = bulk.get(i)?;
            let x = s.read_i32(0)?;
            let y = s.read_i32(4)?;
            tiles.push((x, y));
            if i < 16 && s.read_u8(UNIT_MOVING_REL)? != 0 {
                any_moving = true;
            }
        }
        Ok(())
    })?;
    Ok(PendingQueue { tiles, any_moving })
}

/// Tiles of the explicitly pending native unit animations. Refreshing
/// their defender choices avoids waiting for the full-map selector
/// cache when movement or combat starts on a newly selected stack.
pub fn pending_unit_tiles(game: Civ3) -> Result<Vec<(i32, i32)>, Civ3Error> {
    Ok(pending_unit_queue(game)?.tiles)
}

/// A live city or tile effect. These addresses are consumed synchronously
/// on the game thread and never saved between frames. Global extras stay
/// in the original animator vector, so its lifetime rules still apply.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct EffectAnimation {
    pub animation: u32,
    pub tile: (i32, i32),
}

/// All city/tile effect objects, without the native camera range test.
/// The original effect builder must have run first: it owns expired tile
/// effects and removes them from the linked list.
pub fn effect_animations(game: Civ3) -> Result<Vec<EffectAnimation>, Civ3Error> {
    const CITY_SPAN_START: u32 = L::CITY_BODY_X;
    const CITY_SPAN_LEN: usize = (L::CITY_BODY_FIELD_A4 + 4 - CITY_SPAN_START) as usize;
    let mut out = Vec::new();
    let (items, last) = ANIM_MEM.with_borrow_mut(|r| -> Result<(Ptr32<[u32; 2]>, i32), Civ3Error> {
        let hdr = r.read_exact(game.addrs.cities, (L::CITIES_LASTINDEX + 4) as usize)?;
        Ok((hdr.read_ptr(L::CITIES_CITIES as usize)?, hdr.read_i32(L::CITIES_LASTINDEX as usize)?))
    })?;
    if !items.is_null() && last >= 0 {
        let bodies: Vec<u32> = items
            .read_array(last.clamp(-1, 0xFFFF).saturating_add(1) as usize)?
            .into_iter()
            .filter_map(|[_, body]| (body != 0).then_some(body))
            .collect();
        if !bodies.is_empty() {
            ANIM_BULK.with_borrow_mut(|bulk| -> Result<(), Civ3Error> {
                bulk.clear();
                for &body in &bodies {
                    bulk.push(body.wrapping_add(CITY_SPAN_START), CITY_SPAN_LEN);
                }
                bulk.execute();
                for (i, &body) in bodies.iter().enumerate() {
                    let s = bulk.get(i)?;
                    if s.read_i32((L::CITY_BODY_FIELD_A4 - CITY_SPAN_START) as usize)? > 0 {
                        let x = i32::from(s.read_i16(0)?);
                        let y = i32::from(s.read_i16((L::CITY_BODY_Y - CITY_SPAN_START) as usize)?);
                        out.push(EffectAnimation {
                            animation: body.wrapping_add(L::CITY_BODY_STRUCT_198),
                            tile: (x, y),
                        });
                    }
                }
                Ok(())
            })?;
        }
    }
    let mut seen = std::collections::HashSet::new();
    let mut effect: Ptr32<u8> = Ptr32::<Ptr32<u8>>::new(game.addrs.tile_effects).read()?;
    for _ in 0..4096 {
        if effect.is_null() || !seen.insert(effect.raw()) { break; }
        let (x, y, next) = ANIM_MEM.with_borrow_mut(|r| -> Result<(i32, i32, Ptr32<u8>), Civ3Error> {
            let node = r.read_exact(effect.raw(), L::TILE_ANIMATED_EFFECT_SIZE as usize)?;
            Ok((
                node.read_i32(L::TILE_ANIMATED_EFFECT_V as usize)?,
                node.read_i32((L::TILE_ANIMATED_EFFECT_V + 4) as usize)?,
                node.read_ptr((L::TILE_ANIMATED_EFFECT_FIELD_194 + 4) as usize)?,
            ))
        })?;
        out.push(EffectAnimation {
            animation: effect.raw().wrapping_add(L::TILE_ANIMATED_EFFECT_FLC_ANIMATION),
            tile: (x, y),
        });
        effect = next;
    }
    Ok(out)
}

/// Filters `effects` to those on valid tiles currently visible to `viewer`,
/// using a single coalesced bulk tile lookup instead of per-effect syscalls.
pub fn filter_visible_effects(
    game: Civ3,
    map: &MapInfo,
    viewer: i32,
    effects: &[EffectAnimation],
) -> Result<Vec<u32>, Civ3Error> {
    if effects.is_empty() {
        return Ok(Vec::new());
    }
    let coords: Vec<(i32, i32)> = effects.iter().map(|e| e.tile).collect();
    let tiles = game.tile_records_bulk(map, &coords)?;
    Ok(effects
        .iter()
        .zip(tiles)
        .filter_map(|(e, tile)| {
            tile.filter(|t| effect_tile_visible(t, viewer)).map(|_| e.animation)
        })
        .collect())
}

/// The four visibility words used by 0x4EFC30, including shared vision.
/// The city/tile effect path has no debug-mode or owner override.
pub fn effect_tile_visible(tile: &TileRecord, viewer: i32) -> bool {
    (0..32).contains(&viewer)
        && (tile.fow_status() | tile.v3() | tile.visibility() | tile.visibility_d0()) & (1u32 << viewer) != 0
}

/// Identity of the viewer used for effect masks. This is Leader.ID at
/// +0x1C, loaded by both city and tile branches of 0x4EFC30.
pub fn effect_viewer(game: Civ3, player: i32) -> Result<i32, Civ3Error> {
    if !(0..32).contains(&player) { return Err(Civ3Error::NoGame); }
    Ok(Ptr32::<i32>::new(game.addrs.leaders + player as u32 * L::LEADER_SIZE + 0x1C).read()?)
}

inproc::fastcall_hook! {
    /// `bool Main_Screen_Form::tile_in_view(this, x, y, margin_x,
    /// margin_y)` (PCGames 0x4E6AB0): strictly inside the native map's
    /// tile bounds (`Main_Screen_Form+0x4E70..0x4E7C`), which stay parked.
    pub mod fortify_tile_in_view(screen, edx; x, y, margin_x, margin_y) -> u32;
}

/// The Fortify order (`Main_Screen_Form` 0x4D8930, reached only from
/// `issue_command`'s `UCV_Fortify` case) asks this before animating. In
/// view, it plays the blocking FORTIFY one-shot (0x4F01B0). The animator
/// ticks run while the FLC changes type (0x4026A0), and that change
/// starts the action's WAV. Out of view, it only requests FORTIFY and
/// `Unit::set_state` (0x5B2D50) immediately replaces the request. Then
/// neither the animation nor its sound plays.
pub const FORTIFY_IN_VIEW_SITE: (u32, [u8; 5]) = (0x4D_8949, [0xE8, 0x62, 0xE1, 0x00, 0x00]);

/// The answer for the Fortify order while the native camera is parked.
/// The parked bounds only cover tiles 0..4, so they no longer say what the
/// player sees. The renderer shows every tile the player currently sees.
/// Fogged or unexplored tiles keep the original instant fortify.
pub fn action_tile_in_view(original: bool, parked: bool, on_map: bool, player_sees: bool) -> bool {
    original || (parked && on_map && player_sees)
}

/// Lets the Fortify order play its animation and sound wherever the
/// renderer shows the unit. Without parking, the native answer is kept.
pub fn install_action_view(game: Civ3) -> Result<fortify_tile_in_view::Installed, inproc::hook::HookError> {
    if game.build != Build::PcGames { return Err(inproc::hook::HookError::Unsupported); }
    let (site, bytes) = FORTIFY_IN_VIEW_SITE;
    fortify_tile_in_view::install_call_site(site, &bytes, move |call| {
        let original = call.original();
        if original & 0xFF != 0 || call.screen != game.addrs.main_screen_form || !crate::native_camera::active() {
            return original;
        }
        let (x, y) = (call.x as i32, call.y as i32);
        let seen = || -> Result<(bool, bool), Civ3Error> {
            let map = game.map()?;
            let on_map = (0..map.width).contains(&x) && (0..map.height).contains(&y) && (x ^ y) & 1 == 0;
            if !on_map { return Ok((false, false)); }
            let viewer = effect_viewer(game, game.view()?.player_civ)?;
            Ok((true, effect_tile_visible(&game.tile_record_in(&map, x, y)?, viewer)))
        };
        let (on_map, player_sees) = seen().unwrap_or((false, false));
        let shown = action_tile_in_view(false, true, on_map, player_sees);
        log::debug!("fortify at ({x}, {y}): parked native view says out of view; renderer shows it: {shown}");
        if shown { 1 } else { original }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fortify_animates_where_the_player_sees_the_unit_while_parked() {
        // The native answer always wins when it says "in view".
        assert!(action_tile_in_view(true, false, false, false));
        assert!(action_tile_in_view(true, true, true, false));
        // Parked: the renderer's world view decides, not tiles 0..4.
        assert!(action_tile_in_view(false, true, true, true));
        assert!(!action_tile_in_view(false, true, true, false), "a fogged tile keeps the instant fortify");
        assert!(!action_tile_in_view(false, true, false, true), "off-map or wrong-parity coordinates");
        // Not parked (comparison, viewer gone): the native camera is real.
        assert!(!action_tile_in_view(false, false, true, true));
    }

    #[test]
    fn fortify_site_calls_the_view_test() {
        let (site, bytes) = FORTIFY_IN_VIEW_SITE;
        assert_eq!(bytes[0], 0xE8);
        let target = site.wrapping_add(5).wrapping_add(i32::from_le_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]) as u32);
        assert_eq!(target, 0x4E_6AB0);
    }

    #[test]
    #[cfg(target_pointer_width = "32")]
    fn animation_membership_preserves_selection_and_matches_the_native_reset() {
        let mut bytes = [0x55u8; 0x404];
        bytes[0x38D] = 1;
        let ptr = bytes.as_ptr() as usize as u32;
        set_animation_member(ptr, true, false).unwrap();
        assert_eq!(bytes[0x24D], 1);
        assert_eq!(bytes[0x24C], 0x55, "selectable-unit membership is a different byte");
        assert_eq!(&bytes[0x3A8..0x3AC], &[0x55; 4]);
        set_animation_member(ptr, false, true).unwrap();
        assert_eq!(bytes[0x24D], 0);
        assert_eq!(&bytes[0x3A8..0x3AC], &[0; 4]);
        for (i, byte) in bytes.iter().enumerate() {
            if i != 0x24D && i != 0x38D && !(0x3A8..0x3AC).contains(&i) {
                assert_eq!(*byte, 0x55, "unexpected write at {i:#x}");
            }
        }
        bytes[0x38D] = 0;
        bytes[0x3A8..0x3AC].fill(0x77);
        set_animation_member(ptr, false, true).unwrap();
        assert_eq!(&bytes[0x3A8..0x3AC], &[0x77; 4], "unloaded animations retain their native state");
    }

    #[test]
    fn effects_use_current_visibility_and_reject_exploration_alone() {
        let mut tile = TileRecord([0; L::TILE_SIZE as usize]);
        for word in [L::TILE_BODY_FOWSTATUS, L::TILE_BODY_V3, L::TILE_BODY_VISIBILITY, L::TILE_BODY_FIELD_D0_VISIBILITY] {
            let at = (L::TILE_BODY + word) as usize;
            tile.0[at..at + 4].copy_from_slice(&(1u32 << 9).to_le_bytes());
            assert!(effect_tile_visible(&tile, 9));
            assert!(!effect_tile_visible(&tile, 8));
            assert!(!effect_tile_visible(&tile, -1));
            assert!(!effect_tile_visible(&tile, 32));
            tile.0[at..at + 4].fill(0);
        }
        let at = (L::TILE_BODY + L::TILE_BODY_FOG_OF_WAR) as usize;
        tile.0[at..at + 4].copy_from_slice(&(1u32 << 9).to_le_bytes());
        assert!(!effect_tile_visible(&tile, 9), "previously explored fog does not advance a hidden effect");
    }
}
