//! Reading the game's world state: map, tiles, view.

use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use inproc::Ptr32;
use inproc::mem::{BulkReader, MemReader, MemSlice};

use crate::build::{Addresses, Build, IMAGE_BASE};
use crate::city_label::{self, CityFacts, ImprovementRules, LeaderRules, Rules};
use crate::{Civ3Error, layout as L};

/// Handle to the running game.
#[derive(Copy, Clone, Debug)]
pub struct Civ3 {
    pub build: Build,
    pub addrs: Addresses,
}

/// The main map view.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ViewState {
    /// `Main_Screen_Form.camera_x/y`.
    pub camera_x: i32,
    pub camera_y: i32,
    pub mouse_x: i32,
    pub mouse_y: i32,
    /// Visible tile range as the game computed it.
    pub tile_x: (i32, i32),
    pub tile_y: (i32, i32),
    /// Address of the selected unit (0 if none).
    pub current_unit: u32,
    pub player_civ: i32,
}

/// The main screen's targeting state (docs §10.15): `Mode_Action` (a
/// `Unit_Mode_Actions` value, or 0 / `IDC_ARROW` 0x7F00 for none) is the
/// command waiting for a target tile and the index of its pointer in
/// `Art/Cursor.pcx`; `Mode_Action_Range` its range in tiles (-1: any).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Targeting {
    pub mode: i32,
    /// The pointer shows "not here" (`field_4ED0`).
    pub refused: bool,
    pub range: i32,
    /// The tile under the mouse is a target the command takes, within
    /// range (`field_2E1AC`, set by 0x4DC360 as the mouse moves).
    pub target_ok: bool,
    /// The command was given (by key or button: `field_4E80[0]`, set by
    /// `Main_Screen_Form::issue_command`; dragging a unit with the right
    /// button leaves it off) and waits for its tile: the map shows the
    /// overlays only then (0x4EF187).
    pub armed: bool,
    /// Where a go-to path starts (`field_4E80[1..2]`, the unit's tile when
    /// the command was given).
    pub start: (i32, i32),
    /// The tile under the pointer (0x4E3D20), which the tile frame marks
    /// (the go-to modes keep theirs in `field_4E80[3..4]`).
    pub pointer_tile: Option<(i32, i32)>,
    /// The tiles the command reaches, which the map outlines (see
    /// [`RangeGrid`]), while it shows them.
    pub range_grid: Option<RangeGrid>,
    /// The map grid is on (`Map_Renderer.MapGrid_Flag`, toggled by
    /// `m68_Toggle_Grid` 0x5F43B0; C3X sets it from `GridOn` of
    /// conquests.ini when a game loads): the grid pass (`m35`, 0x4C5590)
    /// draws every tile's diamond in grey (`field_2C0`, 0x5F440A).
    pub grid: bool,
}

/// The range of a targeting command the map's grid pass outlines tile by
/// tile (`Map_Renderer::m36`, 0x4C57C0): every tile at most `range` from
/// `centre` (`Map::get_distance`, 0x44A950) gets its diamond's four edges
/// in red (`Map_Renderer.field_2C8`, set to pure red at 0x5F4437). Set
/// with the command (0x4D8822: `b_Action_Mode`, `Action_Mode_*`).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct RangeGrid {
    pub centre: (i32, i32),
    pub range: i32,
}

/// 0x4E3D20: the tile at pixel `p` of the main view (its camera plus the
/// pointer), tiles `w × h` = 128 × 64 (zoomed out 64 × 32), the map `size`
/// tiles big (in tile units) wrapping as `wrap` says; `None` off the map.
pub fn tile_under((px, py): (i32, i32), zoomed_out: bool, size: (i32, i32), wrap: (bool, bool)) -> Option<(i32, i32)> {
    let (w, h) = if zoomed_out { (64, 32) } else { (128, 64) };
    let cell = w * h / 2;
    let (a, b) = (px * (h / 2), py * (w / 2));
    let half = cell / 2;
    // (C division, rounding towards zero after the game's shift down.)
    let down = |v: i32| if v < 0 { v - cell } else { v } / cell;
    let p = down(half - b + a);
    let q = down(half + a + b);
    let axis = |v: i32, n: i32, wraps: bool| if wraps && v < 0 { v + n } else if wraps && v >= n { v - n } else { v };
    let (x, y) = (axis(q + p - 1, size.0, wrap.0), axis(q - p - 1, size.1, wrap.1));
    ((0..size.0).contains(&x) && (0..size.1).contains(&y)).then_some((x, y))
}

/// A city, as far as the map shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CityInfo {
    pub id: i32,
    pub x: i32,
    pub y: i32,
    pub civ: i32,
    /// Population.
    pub size: i32,
    /// Bit i: has improvement i (the first 256).
    pub improvements: [u8; 32],
    /// What the city is building: `Order_Type` (`COT_IMPROVEMENT`: 1) and
    /// `Order_ID`.
    pub order: (i32, i32),
    /// What its map label shows (docs §10.8): the name, what it builds by
    /// name (an improvement or a unit type), the `Common_Policy` bits that
    /// outline its label, the food surplus, the turns until it grows and
    /// until it completes its order ([`crate::city_label::NEVER`]: never),
    /// and the icons of its HUD box.
    pub name: String,
    pub order_name: Option<String>,
    pub policy: i32,
    pub food_income: i32,
    pub grow_turns: i32,
    pub build_turns: i32,
    pub hud_icons: Vec<u8>,
    /// The harbour, airport and barracks icons it shows (`city_label::VETERAN_*`).
    pub veteran_icons: u8,
}

impl CityInfo {
    /// The improvement the city is building, if it is building one.
    pub fn improvement_in_production(&self) -> Option<i32> {
        (i64::from(self.order.0) == L::COT_IMPROVEMENT).then_some(self.order.1)
    }
}

/// What an improvement's rules say about whether a city counts as having
/// it (C3X's `has_active_building`, docs §18).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImprovementInfo {
    pub name: String,
    /// The government it needs (-1: any).
    pub government: i32,
    /// Bit per player that knows the tech obsoleting it.
    pub obsolete_for: u32,
    /// A wonder or a small wonder.
    pub wonder: bool,
}

/// A unit as the animator draws it (docs §10).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct DrawnUnit {
    /// Opaque native object identity, compared only across copied snapshots.
    /// Raw memory reads never invoke the game to populate calculated stats.
    pub native_address: u32,
    /// Calculated only in the bridge's game-thread capture. Raw reads are None.
    pub max_move_points: Option<i32>,
    pub id: i32,
    /// Tile.
    pub x: i32,
    pub y: i32,
    pub civ: i32,
    pub unit_type: i32,
    pub leader_kind: i32,
    pub experience: i32,
    pub damage: i32,
    /// Move points used.
    pub moves: i32,
    pub container: i32,
    pub state: i32,
    pub always_on_top: bool,
    /// World pixel of the unit's anchor (the tile centre when idle).
    pub pixel: (i32, i32),
    /// Displayed facing (`enum direction`, 1 NE .. 8 N).
    pub direction: i32,
    /// `AnimationType` (1 DEFAULT ...).
    pub animation: i32,
    /// Frame within the direction's block.
    pub frame: i32,
    pub visible: bool,
    /// Armies (docs §10.11): the member shown (-1: none) and how many
    /// members there are.
    pub army_member: i32,
    pub army_size: i32,
    /// On its way between tiles.
    pub moving: bool,
}

const UNIT_RECORD_SIZE: usize = (L::UNIT_BODY_ANIMATION + L::FLC_ANIMATION_LAST + 4) as usize;
/// Byte offsets within `Unit_Body` (`Unit + 0x1C`) for the animator's display
/// and membership flags (`Unit+0x24D`, `+0x24F`, `+0x259`, `+0x38D`).
const UNIT_BODY_ANIM_MEMBER: usize = (0x24D - L::UNIT_BODY) as usize;
const UNIT_BODY_BYPASS_FOG: usize = (0x24F - L::UNIT_BODY) as usize;
const UNIT_BODY_SUPPRESSED: usize = (0x259 - L::UNIT_BODY) as usize;
const UNIT_BODY_ANIM_LOADED: usize = (0x38D - L::UNIT_BODY) as usize;
const _: () = assert!(UNIT_BODY_ANIM_LOADED < UNIT_RECORD_SIZE);

/// Animator display and membership flags extracted from the same `Unit_Body`
/// bulk read as [`DrawnUnit`] (avoiding extra per-unit `ReadProcessMemory`
/// calls).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct DisplayFlags {
    /// `Unit+0x24D`: native animation-list membership byte.
    pub anim_member: bool,
    /// `Unit+0x24F`: bypass fog while animation crosses a tile boundary.
    pub bypass_fog: bool,
    /// `Unit+0x259`: animator display suppression byte.
    pub suppressed: bool,
    /// `Unit+0x38D`: loaded-animation byte checked on membership reset.
    pub anim_loaded: bool,
}

/// Decodes both [`DrawnUnit`] and [`DisplayFlags`] from a single `Unit_Body`
/// byte slice (`UNIT_RECORD_SIZE` bytes).
pub fn unit_record_and_flags(unit_addr: u32, bytes: &[u8; UNIT_RECORD_SIZE]) -> (DrawnUnit, DisplayFlags) {
    let mut record = unit_record(bytes);
    record.native_address = unit_addr;
    let flags = DisplayFlags {
        anim_member: bytes[UNIT_BODY_ANIM_MEMBER] != 0,
        bypass_fog: bytes[UNIT_BODY_BYPASS_FOG] != 0,
        suppressed: bytes[UNIT_BODY_SUPPRESSED] != 0,
        anim_loaded: bytes[UNIT_BODY_ANIM_LOADED] != 0,
    };
    (record, flags)
}

/// Snapshot of Civ3's global `Units` pointer table, read in 2 syscalls and
/// providing O(1), zero-syscall `id -> Unit*` lookups and bulk unit-tile reads.
#[derive(Clone, Debug, Default)]
pub struct UnitTable {
    items: Vec<[u32; 2]>,
}

impl UnitTable {
    /// Builds a `UnitTable` from already-read `[index, body_ptr]` slots (also
    /// useful in unit tests).
    pub fn from_items(items: Vec<[u32; 2]>) -> Self {
        Self { items }
    }

    /// `Unit_Body *` for `id`, or `None` if out of range / vacant.
    #[inline]
    pub fn body_ptr(&self, id: i32) -> Option<u32> {
        let idx = usize::try_from(id).ok()?;
        let body = self.items.get(idx)?[1];
        (body != 0).then_some(body)
    }

    /// `Unit *` for `id`, or `None` if out of range / vacant.
    #[inline]
    pub fn unit_ptr(&self, id: i32) -> Option<u32> {
        self.body_ptr(id)?.checked_sub(L::UNIT_BODY)
    }

    /// Iterates every non-null `Unit_Body *` in table order.
    pub fn live_bodies(&self) -> impl Iterator<Item = u32> + '_ {
        self.items.iter().filter_map(|&[_, body]| (body != 0).then_some(body))
    }

    /// Compact `(live_count, hash)` signature of the live unit table slots for
    /// detecting unit spawns, deaths, or slot reallocations with zero syscalls.
    pub fn signature(&self) -> (usize, u64) {
        let mut count = 0usize;
        let mut h = 0xcbf2_9ce4_8422_2325u64;
        for (i, &[_, body]) in self.items.iter().enumerate() {
            if body != 0 {
                count += 1;
                h ^= ((i as u64) << 32) | u64::from(body);
                h = h.wrapping_mul(0x100_0000_01b3);
            }
        }
        (count, h)
    }

    /// Tile `(x, y, container)` of every live unit using a single coalesced
    /// [`BulkReader`] pass.
    pub fn unit_tiles(&self) -> Result<Vec<(i32, i32, i32)>, Civ3Error> {
        const PREFIX: usize = (L::UNIT_BODY_CONTAINER_UNIT + 4) as usize;
        let bodies: Vec<u32> = self.live_bodies().collect();
        if bodies.is_empty() {
            return Ok(Vec::new());
        }
        let mut out = Vec::with_capacity(bodies.len());
        BULK_SCRATCH.with_borrow_mut(|bulk| -> Result<(), Civ3Error> {
            bulk.read_uniform(&bodies, PREFIX);
            for i in 0..bodies.len() {
                let slice = bulk.get(i)?;
                let x = slice.read_i32(L::UNIT_BODY_X as usize)?;
                let y = slice.read_i32(L::UNIT_BODY_Y as usize)?;
                let container = slice.read_i32(L::UNIT_BODY_CONTAINER_UNIT as usize)?;
                out.push((x, y, container));
            }
            Ok(())
        })?;
        Ok(out)
    }
}

/// Scenario-static BIC tables cached per map/BIC identity (immutable while a
/// scenario/map stays loaded; dynamic tech knowledge and leader fields are
/// always read live).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct BicKey {
    bic_data: u32,
    improvements_ptr: u32,
    improvements_count: i32,
    unit_types_ptr: u32,
    unit_types_count: i32,
    eras_ptr: u32,
    eras_count: i32,
    resources_ptr: u32,
    resources_count: i32,
    races_ptr: u32,
    races_count: i32,
    exp_ptr: u32,
    exp_count: i32,
    citizens_ptr: u32,
    citizens_count: i32,
    advances_ptr: u32,
    advances_count: i32,
    difficulties_ptr: u32,
    difficulties_count: i32,
    world_sizes_ptr: u32,
    world_size: i32,
    max_town: i32,
    max_city: i32,
    anarchy: i32,
    map_tiles_ptr: u32,
    map_seed: u32,
    map_width: i32,
    map_height: i32,
}

#[derive(Clone, Debug)]
struct StaticImprovement {
    name: String,
    cost: i32,
    flags: u32,
    characteristics: u32,
    small_wonder_flags: u32,
    government: i32,
    obsolete: i32,
    combat_bombard: i32,
}

#[derive(Clone, Debug)]
struct BicStaticTables {
    key: BicKey,
    resource_icons: Vec<i32>,
    resource_requires: Vec<i32>,
    unit_type_keys: Vec<String>,
    unit_type_stats: Vec<[i32; 7]>,
    unit_names: Vec<String>,
    unit_costs: Vec<i32>,
    era_keys: Vec<String>,
    experience_hit_points: Vec<i32>,
    culture_groups: Vec<i32>,
    race_adjectives: Vec<String>,
    race_bonuses: Vec<u32>,
    citizen_construction: Vec<i32>,
    tech_flags: Vec<u32>,
    improvements: Vec<StaticImprovement>,
    difficulty_cost_factors: Vec<i32>,
    optimal_cities: i32,
}

thread_local! {
    /// Reusable coalesced reader for bulk tile snapshots (large 256 KiB chunks
    /// cut 32,768 per-tile syscalls down to ~30 bulk reads).
    static TILE_BULK: RefCell<BulkReader> = RefCell::new(BulkReader::with_limits(512, 256 * 1024));
    /// Reusable coalesced reader for units, cities, citizens, and outposts.
    static BULK_SCRATCH: RefCell<BulkReader> = RefCell::new(BulkReader::with_limits(512, 128 * 1024));
    /// Reusable scratch buffer for single-span struct reads (map, view, BIC
    /// headers, leaders, effects).
    static MEM_READER: RefCell<MemReader> = RefCell::new(MemReader::with_capacity(4096));
    /// Reusable scratch buffer for the contiguous 32-element `Leaders` array.
    static LEADERS_READER: RefCell<MemReader> = RefCell::new(MemReader::with_capacity(32 * L::LEADER_SIZE as usize));
    /// Per-thread cache of scenario-static BIC tables keyed by [`BicKey`].
    static BIC_CACHE: RefCell<Option<Arc<BicStaticTables>>> = const { RefCell::new(None) };
}

fn cstr_latin1(bytes: &[u8]) -> String {
    bytes.iter().take_while(|&&b| b != 0).map(|&b| b as char).collect()
}

fn cstr_utf8(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

fn unit_record(bytes: &[u8; UNIT_RECORD_SIZE]) -> DrawnUnit {
    let field = |at: u32| i32::from_le_bytes(bytes[at as usize..at as usize + 4].try_into().unwrap());
    let anim = |at| field(L::UNIT_BODY_ANIMATION + at);
    DrawnUnit {
        native_address: 0,
        max_move_points: None,
        id: field(L::UNIT_BODY_ID),
        x: field(L::UNIT_BODY_X),
        y: field(L::UNIT_BODY_Y),
        civ: field(L::UNIT_BODY_CIVID),
        unit_type: field(L::UNIT_BODY_UNITTYPEID),
        leader_kind: field(L::UNIT_BODY_LEADER_KIND),
        experience: field(L::UNIT_BODY_COMBAT_EXPERIENCE),
        damage: field(L::UNIT_BODY_DAMAGE),
        moves: field(L::UNIT_BODY_MOVES),
        container: field(L::UNIT_BODY_CONTAINER_UNIT),
        state: field(L::UNIT_BODY_UNITSTATE),
        always_on_top: bytes[L::UNIT_BODY_ALWAYS_ON_TOP as usize] != 0,
        pixel: (anim(L::FLC_ANIMATION_SUMMARY_PIXEL_LOC_X), anim(L::FLC_ANIMATION_SUMMARY_PIXEL_LOC_Y)),
        direction: anim(L::FLC_ANIMATION_SUMMARY_DIRECTION_2),
        animation: anim(L::FLC_ANIMATION_SUMMARY_CURRENT_ANIM_TYPE),
        frame: anim(L::FLC_ANIMATION_FIELD_FC),
        visible: anim(L::FLC_ANIMATION_LAST) & 0xFF != 0,
        army_member: field(L::UNIT_BODY_FIELD_1B0 + 4),
        army_size: field(L::UNIT_BODY_FIELD_1B0 + 8),
        moving: bytes[(L::UNIT_BODY_ACTIVE + 1) as usize] != 0,
    }
}

/// Where an animation the animator draws besides units comes from (docs
/// §10.14).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum EffectSource {
    /// A city's own (disorder, celebration): its `AnimatedEffect`.
    City { effect: i32 },
    /// The game's list of tile effects (hits and misses of bombardment and
    /// combat, smoke over a volcano, ...): its `AnimatedEffect`.
    Tile { effect: i32 },
    /// The animator's extra animations (a bomber's bombs, SAM and SDI shots).
    Extra,
}

/// An animation the animator draws besides units (docs §10.14): an
/// `FLC_Animation` of the art `ini` names, as it stands now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DrawnEffect {
    pub source: EffectSource,
    /// The tile it belongs to.
    pub tile: (i32, i32),
    /// World pixel of its anchor (full size).
    pub pixel: (i32, i32),
    /// Displayed facing, `AnimationType` and frame within the block, as a
    /// unit's (docs §10.4).
    pub direction: i32,
    pub animation: i32,
    pub frame: i32,
    /// Its art is loaded and it is not hidden (`field_111`, `Last`).
    pub shown: bool,
    /// The art's INI file (`Animation_Info.Data`), as the game resolved it
    /// (an absolute path); empty without art.
    pub ini: String,
}

/// An improvement that makes a town look walled (`Combat_Bombard > 0`,
/// docs §8): its id, the government it needs (-1: any), and which players
/// know the tech that obsoletes it (bit per player).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct WallBuilding {
    pub id: i32,
    pub government: i32,
    pub obsolete_for: u32,
}

/// An improvement that gives its city an icon on the map (docs §10.8):
/// its id, its `ITF_Veteran_*` flags, and which players know the tech that
/// obsoletes it (bit per player).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct IconBuilding {
    pub id: i32,
    pub flags: u32,
    pub obsolete_for: u32,
}

impl IconBuilding {
    /// Barracks (`ITF_Veteran_Ground_Units`).
    pub const GROUND: u32 = 0x2;
    /// Harbour (`ITF_Veteran_Sea_Units`).
    pub const SEA: u32 = 0x2_0000;
    /// Airport (`ITF_Veteran_Air_Units`).
    pub const AIR: u32 = 0x4_0000;
    pub const FLAGS: u32 = Self::GROUND | Self::SEA | Self::AIR;
}

/// Per player, the data city and unit art depends on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Players {
    pub eras: Vec<i32>,
    pub color_tables: Vec<i32>,
    pub capitals: Vec<i32>,
    pub races: Vec<i32>,
    /// Per race (not player): `Race.CultureGroupID`.
    pub culture_groups: Vec<i32>,
    /// `General.MaximumSize_Town` / `MaximumSize_City`.
    pub max_town: i32,
    pub max_city: i32,
    pub governments: Vec<i32>,
    pub wall_buildings: Vec<WallBuilding>,
    pub icon_buildings: Vec<IconBuilding>,
    /// Every player's adjective (`Leader_get_civ_adjective`).
    pub adjectives: Vec<String>,
}

/// Shape of the map.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct MapInfo {
    /// In Civ III's x units: tiles exist where x + y is even, so a row holds
    /// `width / 2` tiles.
    pub width: i32,
    pub height: i32,
    pub tile_count: i32,
    pub wrap_x: bool,
    pub wrap_y: bool,
    /// `Map.Flags` (bit 0 wrap x, bit 1 wrap y, bit 2 polar ice caps).
    pub flags: u32,
    /// Seed of the per-tile art randomness (docs §9).
    pub seed: u32,
    tiles: Ptr32<Ptr32<TileRecord>>,
}

impl MapInfo {
    /// The map's tile-pointer array, used to distinguish loaded worlds
    /// with the same dimensions and art seed.
    pub fn tiles_address(&self) -> u32 { self.tiles.raw() }
}

/// A copy of one `Tile` struct, with typed accessors for the members listed
/// in `layout.fields`.
#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
pub struct TileRecord(pub [u8; L::TILE_SIZE as usize]);

impl std::fmt::Debug for TileRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TileRecord")
            .field("square_type", &self.square_type())
            .field("square_parts", &self.square_parts())
            .field("overlays", &format_args!("{:#x}", self.overlays()))
            .field("river_code", &self.river_code())
            .finish_non_exhaustive()
    }
}

impl TileRecord {
    fn u8(&self, at: u32) -> u8 {
        self.0[at as usize]
    }
    fn i16(&self, at: u32) -> i16 {
        i16::from_le_bytes(self.0[at as usize..at as usize + 2].try_into().unwrap())
    }
    fn u32(&self, at: u32) -> u32 {
        u32::from_le_bytes(self.0[at as usize..at as usize + 4].try_into().unwrap())
    }

    pub fn river_code(&self) -> u8 {
        self.u8(L::TILE_RIVER_CODE)
    }
    pub fn territory_owner(&self) -> i8 {
        self.u8(L::TILE_TERRITORY_OWNERID) as i8
    }
    pub fn resource_type(&self) -> i32 {
        self.u32(L::TILE_RESOURCETYPE) as i32
    }
    pub fn tile_unit_id(&self) -> i32 {
        self.u32(L::TILE_TILEUNITID) as i32
    }
    pub fn square_parts(&self) -> i16 {
        self.i16(L::TILE_SQUAREPARTS)
    }
    /// The header's `VictoryPoint`; stays 0 in scenarios with victory
    /// locations (measured), see `victory_location`.
    pub fn victory_point(&self) -> i16 {
        self.i16(L::TILE_VICTORYPOINT)
    }
    /// The upper half of the header's `field_20`: -1, or the victory
    /// location on this tile (measured: set exactly on the tiles the game
    /// draws `Victory_Image` on).
    pub fn victory_location(&self) -> i16 {
        self.i16(L::TILE_FIELD_20 + 2)
    }
    pub fn city_id(&self) -> i16 {
        self.i16(L::TILE_CITYID)
    }
    /// The city whose area the tile belongs to (-1: none; C3X's tile
    /// improvements count only that city's buildings).
    pub fn city_area(&self) -> i16 {
        self.i16(L::TILE_BODY + L::TILE_BODY_CITYAREAID)
    }
    pub fn continent(&self) -> i16 {
        self.i16(L::TILE_CONTINENTID)
    }
    /// -1, or the tile building (colony, airfield, radar tower, outpost)
    /// on this tile.
    pub fn building_id(&self) -> i16 {
        self.i16(L::TILE_TILE_BUILDINGID)
    }
    pub fn ruins(&self) -> bool {
        self.u32(L::TILE_RUINS) != 0
    }
    pub fn overlays(&self) -> u32 {
        self.u32(L::TILE_OVERLAYS)
    }
    pub fn square_type(&self) -> u32 {
        self.u32(L::TILE_SQUARETYPE)
    }
    pub fn terrain_overlays(&self) -> u32 {
        self.u32(L::TILE_TERRAIN_OVERLAYS)
    }
    pub fn fog_of_war(&self) -> u32 {
        self.u32(L::TILE_BODY + L::TILE_BODY_FOG_OF_WAR)
    }
    pub fn fow_status(&self) -> u32 {
        self.u32(L::TILE_BODY + L::TILE_BODY_FOWSTATUS)
    }
    pub fn visibility(&self) -> u32 {
        self.u32(L::TILE_BODY + L::TILE_BODY_VISIBILITY)
    }
    /// Bit c: explored by civ c.
    pub fn explored(&self) -> u32 {
        self.u32(L::TILE_BODY + L::TILE_BODY_FOG_OF_WAR)
    }
    pub fn v3(&self) -> u32 {
        self.u32(L::TILE_BODY + L::TILE_BODY_V3)
    }
    pub fn visibility_d0(&self) -> u32 {
        self.u32(L::TILE_BODY + L::TILE_BODY_FIELD_D0_VISIBILITY)
    }
    /// Per civ: the overlays (improvements) that civ remembers here.
    pub fn visible_overlays(&self) -> [u8; 32] {
        let at = (L::TILE_BODY + L::TILE_BODY_VISIBILE_OVERLAYS) as usize;
        self.0[at..at + 32].try_into().unwrap()
    }
    /// Raw bytes at `offset`, for fields not (yet) given a name.
    pub fn bytes(&self) -> &[u8] {
        &self.0
    }
}

impl Civ3 {
    /// Identifies the running build. Call from inside the game process.
    pub fn attach() -> Result<Civ3, Civ3Error> {
        let build = Build::detect(IMAGE_BASE)?;
        Ok(Civ3 { build, addrs: build.addresses() })
    }

    fn screen<T: Pod>(&self, offset: u32) -> Result<T, Civ3Error> {
        Ok(Ptr32::<u8>::new(self.addrs.main_screen_form).offset::<T>(offset)?.read()?)
    }

    pub fn view(&self) -> Result<ViewState, Civ3Error> {
        const BLOCK1_START: u32 = L::MAIN_SCREEN_FORM_CURRENT_UNIT;
        const BLOCK1_LEN: usize = (L::MAIN_SCREEN_FORM_CAMERA_Y + 4 - BLOCK1_START) as usize;
        MEM_READER.with_borrow_mut(|r| {
            let b1 = r.read_exact(self.addrs.main_screen_form + BLOCK1_START, BLOCK1_LEN)?;
            let current_unit = b1.read_u32(0)?;
            let player_civ = b1.read_i32((L::MAIN_SCREEN_FORM_PLAYER_CIVID - BLOCK1_START) as usize)?;
            let tile_x = (
                b1.read_i32((L::MAIN_SCREEN_FORM_TILEX_MIN - BLOCK1_START) as usize)?,
                b1.read_i32((L::MAIN_SCREEN_FORM_TILEX_MAX - BLOCK1_START) as usize)?,
            );
            let tile_y = (
                b1.read_i32((L::MAIN_SCREEN_FORM_TILEY_MIN - BLOCK1_START) as usize)?,
                b1.read_i32((L::MAIN_SCREEN_FORM_TILEY_MAX - BLOCK1_START) as usize)?,
            );
            let camera_x = b1.read_i32((L::MAIN_SCREEN_FORM_CAMERA_X - BLOCK1_START) as usize)?;
            let camera_y = b1.read_i32((L::MAIN_SCREEN_FORM_CAMERA_Y - BLOCK1_START) as usize)?;
            let b2 = r.read_exact(self.addrs.main_screen_form + L::MAIN_SCREEN_FORM_MOUSE_X, 8)?;
            let mouse_x = b2.read_i32(0)?;
            let mouse_y = b2.read_i32(4)?;
            Ok(ViewState { camera_x, camera_y, mouse_x, mouse_y, tile_x, tile_y, current_unit, player_civ })
        })
    }

    fn map_field<T: Pod>(&self, offset: u32) -> Result<T, Civ3Error> {
        Ok(Ptr32::<u8>::new(self.addrs.bic_data).offset::<T>(L::BIC_MAP + offset)?.read()?)
    }

    pub fn map(&self) -> Result<MapInfo, Civ3Error> {
        const MAP_HEADER_LEN: usize = (L::MAP_FLAGS + 4) as usize;
        let info = MEM_READER.with_borrow_mut(|r| -> Result<MapInfo, Civ3Error> {
            let s = r.read_exact(self.addrs.bic_data + L::BIC_MAP, MAP_HEADER_LEN)?;
            let flags = s.read_u32(L::MAP_FLAGS as usize)?;
            Ok(MapInfo {
                width: s.read_i32(L::MAP_WIDTH as usize)?,
                height: s.read_i32(L::MAP_HEIGHT as usize)?,
                tile_count: s.read_i32(L::MAP_TILECOUNT as usize)?,
                wrap_x: flags & 1 != 0,
                wrap_y: flags & 2 != 0,
                flags,
                seed: s.read_u32(L::MAP_SEED as usize)?,
                tiles: s.read_ptr(L::MAP_TILES as usize)?,
            })
        })?;
        if info.tiles.is_null() || info.width <= 0 || info.height <= 0 {
            return Err(Civ3Error::NoGame);
        }
        Ok(info)
    }

    /// The `Tile` pointers, indexed like [`Civ3::tiles`] (to tell which tile
    /// a pointer kept elsewhere means).
    pub fn tile_pointers(&self, map: &MapInfo) -> Result<Vec<u32>, Civ3Error> {
        Ok(map.tiles.read_array(map.tile_count.max(0) as usize)?.into_iter().map(|p| p.raw()).collect())
    }

    /// All tiles, indexed like the game: tile (x, y) is at `(y·width + x) / 2`.
    /// Uses coalesced bulk reads via [`BulkReader`] instead of per-tile syscalls.
    pub fn tiles(&self, map: &MapInfo) -> Result<Vec<TileRecord>, Civ3Error> {
        let mut out = Vec::with_capacity(map.tile_count.max(0) as usize);
        self.tiles_into(map, &mut out)?;
        Ok(out)
    }

    /// Reads all tiles into `out`, reusing its allocation and coalescing nearby
    /// tile addresses into large bulk `ReadProcessMemory` chunks.
    pub fn tiles_into(&self, map: &MapInfo, out: &mut Vec<TileRecord>) -> Result<(), Civ3Error> {
        let pointers = map.tiles.read_array(map.tile_count.max(0) as usize)?;
        TILE_BULK.with_borrow_mut(|bulk| bulk.read_pods(&pointers, out))?;
        Ok(())
    }
}

impl Civ3 {
    fn bic<T: Pod>(&self, offset: u32) -> Result<T, Civ3Error> {
        Ok(Ptr32::<u8>::new(self.addrs.bic_data).offset::<T>(offset)?.read()?)
    }

    /// Reads the compact BIC header signature (3 small contiguous reads) and
    /// returns the cached scenario-static BIC tables, rebuilding in bulk only
    /// when a new map/scenario loads.
    fn bic_static_tables(&self) -> Result<Arc<BicStaticTables>, Civ3Error> {
        const COUNTS_START: u32 = L::BIC_IMPROVEMENTSCOUNT;
        const COUNTS_LEN: usize = (L::BIC_TRANSITION_GOVERNMENT + 4 - COUNTS_START) as usize;
        const PTRS_START: u32 = L::BIC_IMPROVEMENTS;
        const PTRS_LEN: usize = (L::BIC_COMBATEXPERIENCE + 4 - PTRS_START) as usize;
        const TAIL_START: u32 = L::BIC_RACES;
        const TAIL_LEN: usize = (L::BIC_MAP + L::MAP_FLAGS + 4 - TAIL_START) as usize;

        let key = MEM_READER.with_borrow_mut(|r| -> Result<BicKey, Civ3Error> {
            let counts = r.read_exact(self.addrs.bic_data + COUNTS_START, COUNTS_LEN)?;
            let improvements_count = counts.read_i32((L::BIC_IMPROVEMENTSCOUNT - COUNTS_START) as usize)?;
            let citizens_count = counts.read_i32((L::BIC_CITIZENTYPECOUNT - COUNTS_START) as usize)?;
            let difficulties_count = counts.read_i32((L::BIC_DIFFICULTYLEVELCOUNT - COUNTS_START) as usize)?;
            let eras_count = counts.read_i32((L::BIC_ERASCOUNT - COUNTS_START) as usize)?;
            let exp_count = counts.read_i32((L::BIC_COMBATEXPERIENCECOUNT - COUNTS_START) as usize)?;
            let resources_count = counts.read_i32((L::BIC_RESOURCETYPECOUNT - COUNTS_START) as usize)?;
            let unit_types_count = counts.read_i32((L::BIC_UNITTYPECOUNT - COUNTS_START) as usize)?;
            let races_count = counts.read_i32((L::BIC_RACESCOUNT - COUNTS_START) as usize)?;
            let advances_count = counts.read_i32((L::BIC_ADVANCECOUNT - COUNTS_START) as usize)?;
            let anarchy = counts.read_i32((L::BIC_TRANSITION_GOVERNMENT - COUNTS_START) as usize)?;

            let ptrs = r.read_exact(self.addrs.bic_data + PTRS_START, PTRS_LEN)?;
            let improvements_ptr = ptrs.read_u32((L::BIC_IMPROVEMENTS - PTRS_START) as usize)?;
            let citizens_ptr = ptrs.read_u32((L::BIC_CITIZENTYPES - PTRS_START) as usize)?;
            let difficulties_ptr = ptrs.read_u32((L::BIC_DIFFICULTYLEVELS - PTRS_START) as usize)?;
            let eras_ptr = ptrs.read_u32((L::BIC_ERAS - PTRS_START) as usize)?;
            let exp_ptr = ptrs.read_u32((L::BIC_COMBATEXPERIENCE - PTRS_START) as usize)?;

            let tail = r.read_exact(self.addrs.bic_data + TAIL_START, TAIL_LEN)?;
            let races_ptr = tail.read_u32((L::BIC_RACES - TAIL_START) as usize)?;
            let resources_ptr = tail.read_u32((L::BIC_RESOURCETYPES - TAIL_START) as usize)?;
            let unit_types_ptr = tail.read_u32((L::BIC_UNITTYPES - TAIL_START) as usize)?;
            let max_town = tail.read_i32((L::BIC_GENERAL + L::GENERAL_MAXIMUMSIZE_TOWN - TAIL_START) as usize)?;
            let max_city = tail.read_i32((L::BIC_GENERAL + L::GENERAL_MAXIMUMSIZE_CITY - TAIL_START) as usize)?;
            let advances_ptr = tail.read_u32((L::BIC_ADVANCES - TAIL_START) as usize)?;
            let world_sizes_ptr = tail.read_u32((L::BIC_WORLDSIZES - TAIL_START) as usize)?;
            let world_size = tail.read_i32((L::BIC_MAP + L::MAP_WORLD_WORLD_SIZE - TAIL_START) as usize)?;
            let map_tiles_ptr = tail.read_u32((L::BIC_MAP + L::MAP_TILES - TAIL_START) as usize)?;
            let map_height = tail.read_i32((L::BIC_MAP + L::MAP_HEIGHT - TAIL_START) as usize)?;
            let map_width = tail.read_i32((L::BIC_MAP + L::MAP_WIDTH - TAIL_START) as usize)?;
            let map_seed = tail.read_u32((L::BIC_MAP + L::MAP_SEED - TAIL_START) as usize)?;

            Ok(BicKey {
                bic_data: self.addrs.bic_data,
                improvements_ptr,
                improvements_count,
                unit_types_ptr,
                unit_types_count,
                eras_ptr,
                eras_count,
                resources_ptr,
                resources_count,
                races_ptr,
                races_count,
                exp_ptr,
                exp_count,
                citizens_ptr,
                citizens_count,
                advances_ptr,
                advances_count,
                difficulties_ptr,
                difficulties_count,
                world_sizes_ptr,
                world_size,
                max_town,
                max_city,
                anarchy,
                map_tiles_ptr,
                map_seed,
                map_width,
                map_height,
            })
        })?;

        if let Some(cached) = BIC_CACHE.with_borrow(|c| c.as_ref().filter(|t| t.key == key).cloned()) {
            return Ok(cached);
        }

        let read_table = |ptr: u32, count: i32, cap: i32, stride: u32| -> Result<Vec<u8>, Civ3Error> {
            let n = count.clamp(0, cap) as usize;
            if ptr == 0 || n == 0 {
                return Ok(Vec::new());
            }
            Ok(Ptr32::<u8>::new(ptr).read_array(n * stride as usize)?)
        };

        // Resources
        let res_bytes = read_table(key.resources_ptr, key.resources_count, 1024, L::RESOURCE_TYPE_SIZE)?;
        let mut resource_icons = Vec::with_capacity(res_bytes.len() / L::RESOURCE_TYPE_SIZE as usize);
        let mut resource_requires = Vec::with_capacity(resource_icons.capacity());
        for chunk in res_bytes.chunks_exact(L::RESOURCE_TYPE_SIZE as usize) {
            let s = MemSlice::new(0, chunk);
            resource_icons.push(s.read_i32(L::RESOURCE_TYPE_ICONID as usize)?);
            resource_requires.push(s.read_i32(L::RESOURCE_TYPE_REQUIREID as usize)?);
        }

        // Unit types
        let ut_bytes = read_table(key.unit_types_ptr, key.unit_types_count, 4096, L::UNITTYPE_SIZE)?;
        let ut_n = ut_bytes.len() / L::UNITTYPE_SIZE as usize;
        let mut unit_type_keys = Vec::with_capacity(ut_n);
        let mut unit_type_stats = Vec::with_capacity(ut_n);
        let mut unit_names = Vec::with_capacity(ut_n);
        let mut unit_costs = Vec::with_capacity(ut_n);
        for chunk in ut_bytes.chunks_exact(L::UNITTYPE_SIZE as usize) {
            let s = MemSlice::new(0, chunk);
            unit_type_keys.push(cstr_utf8(&chunk[L::UNITTYPE_CIVILIPEDIA_ENTRY as usize..][..32]));
            unit_names.push(cstr_latin1(&chunk[L::UNITTYPE_NAME as usize..][..32]));
            unit_costs.push(s.read_i32(L::UNITTYPE_COST as usize)?);
            unit_type_stats.push([
                s.read_i32(L::UNITTYPE_ATTACK as usize)?,
                s.read_i32(L::UNITTYPE_DEFENCE as usize)?,
                s.read_i32(L::UNITTYPE_MOVEMENT as usize)?,
                s.read_i32(L::UNITTYPE_HIT_POINT_BONUS as usize)?,
                s.read_i32(L::UNITTYPE_UNIT_CLASS as usize)?,
                s.read_i32(L::UNITTYPE_WORKER_ACTIONS as usize)?,
                s.read_i32(L::UNITTYPE_UNITABILITIES as usize)?,
            ]);
        }

        // Eras
        let era_bytes = read_table(key.eras_ptr, key.eras_count, 4096, L::ERA_TYPE_SIZE)?;
        let era_keys = era_bytes
            .chunks_exact(L::ERA_TYPE_SIZE as usize)
            .map(|chunk| cstr_utf8(&chunk[L::ERA_TYPE_CIV_ENTRY as usize..][..32]))
            .collect();

        // Combat experience
        let exp_bytes = read_table(key.exp_ptr, key.exp_count, 64, L::COMBAT_EXPERIENCE_SIZE)?;
        let experience_hit_points = exp_bytes
            .chunks_exact(L::COMBAT_EXPERIENCE_SIZE as usize)
            .map(|chunk| MemSlice::new(0, chunk).read_i32(L::COMBAT_EXPERIENCE_BASE_HIT_POINTS as usize))
            .collect::<Result<Vec<_>, _>>()?;

        // Races
        let race_bytes = read_table(key.races_ptr, key.races_count, 256, L::RACE_SIZE)?;
        let race_n = race_bytes.len() / L::RACE_SIZE as usize;
        let mut culture_groups = Vec::with_capacity(race_n);
        let mut race_adjectives = Vec::with_capacity(race_n);
        let mut race_bonuses = Vec::with_capacity(race_n);
        for chunk in race_bytes.chunks_exact(L::RACE_SIZE as usize) {
            let s = MemSlice::new(0, chunk);
            culture_groups.push(s.read_i32(L::RACE_CULTUREGROUPID as usize)?);
            race_adjectives.push(cstr_latin1(&chunk[L::RACE_ADJECTIVENAME as usize..][..40]));
            race_bonuses.push(s.read_u32(L::RACE_BONUSES as usize)?);
        }

        // Citizen types
        let cit_bytes = read_table(key.citizens_ptr, key.citizens_count, 4096, L::CITIZEN_TYPE_SIZE)?;
        let citizen_construction = cit_bytes
            .chunks_exact(L::CITIZEN_TYPE_SIZE as usize)
            .map(|chunk| MemSlice::new(0, chunk).read_i32(L::CITIZEN_TYPE_CONSTRUCTION as usize))
            .collect::<Result<Vec<_>, _>>()?;

        // Advances
        let adv_bytes = read_table(key.advances_ptr, key.advances_count, 4096, L::ADVANCE_SIZE)?;
        let tech_flags = adv_bytes
            .chunks_exact(L::ADVANCE_SIZE as usize)
            .map(|chunk| MemSlice::new(0, chunk).read_u32(L::ADVANCE_FLAGS as usize))
            .collect::<Result<Vec<_>, _>>()?;

        // Improvements
        let imp_bytes = read_table(key.improvements_ptr, key.improvements_count, 1024, L::IMPROVEMENT_SIZE)?;
        let improvements = imp_bytes
            .chunks_exact(L::IMPROVEMENT_SIZE as usize)
            .map(|chunk| -> Result<StaticImprovement, Civ3Error> {
                let s = MemSlice::new(0, chunk);
                Ok(StaticImprovement {
                    name: cstr_latin1(&chunk[L::IMPROVEMENT_NAME as usize..][..32]),
                    cost: s.read_i32(L::IMPROVEMENT_COST as usize)?,
                    flags: s.read_u32(L::IMPROVEMENT_IMPROVEMENTFLAGS as usize)?,
                    characteristics: s.read_u32(L::IMPROVEMENT_CHARACTERISTICS as usize)?,
                    small_wonder_flags: s.read_u32(L::IMPROVEMENT_SMALLWONDERFLAGS as usize)?,
                    government: s.read_i32(L::IMPROVEMENT_GOVERNMENTID as usize)?,
                    obsolete: s.read_i32(L::IMPROVEMENT_OBSOLETEID as usize)?,
                    combat_bombard: s.read_i32(L::IMPROVEMENT_COMBAT_BOMBARD as usize)?,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;

        // Difficulty levels
        let diff_bytes = read_table(key.difficulties_ptr, key.difficulties_count, 64, L::DIFFICULTY_LEVEL_SIZE)?;
        let difficulty_cost_factors = diff_bytes
            .chunks_exact(L::DIFFICULTY_LEVEL_SIZE as usize)
            .map(|chunk| MemSlice::new(0, chunk).read_i32(L::DIFFICULTY_LEVEL_COST_FACTOR as usize))
            .collect::<Result<Vec<_>, _>>()?;

        // Optimal cities for the active world size
        let optimal_cities = if key.world_sizes_ptr != 0 {
            Ptr32::<u8>::new(key.world_sizes_ptr)
                .offset::<i32>(key.world_size.clamp(0, 16) as u32 * L::WORLD_SIZE_SIZE + L::WORLD_SIZE_OPTIMALCITYCOUNT)?
                .read()
                .unwrap_or(16)
        } else {
            16
        };

        let tables = Arc::new(BicStaticTables {
            key,
            resource_icons,
            resource_requires,
            unit_type_keys,
            unit_type_stats,
            unit_names,
            unit_costs,
            era_keys,
            experience_hit_points,
            culture_groups,
            race_adjectives,
            race_bonuses,
            citizen_construction,
            tech_flags,
            improvements,
            difficulty_cost_factors,
            optimal_cities,
        });
        BIC_CACHE.set(Some(Arc::clone(&tables)));
        Ok(tables)
    }

    /// Reads the entire dynamic `tech_known_by` bitmask array in one syscall
    /// (empty if this build's tech table address is unknown).
    fn all_tech_known_by(&self, count: usize) -> Option<(Vec<u32>, i32)> {
        let (table, never) = crate::hooks::tech_table(self.build)?;
        let never_tech = never.read().ok()?;
        let base = table.read().ok()?;
        let known = if count == 0 || base.is_null() { Vec::new() } else { base.read_array(count).ok()? };
        Some((known, never_tech))
    }

    fn tech_mask_in(table: Option<&(Vec<u32>, i32)>, tech: i32) -> Option<u32> {
        if tech < 0 {
            return Some(u32::MAX);
        }
        let (known, never) = table?;
        if *never == tech {
            return Some(0);
        }
        known.get(tech as usize).copied()
    }

    /// The folder the running scenario's art overrides live in (searched
    /// before the install's), if any: a C string at BIC+0x128 (docs §11,
    /// `BIC_get_asset_path`; inside the header's unnamed `field_1C`).
    pub fn scenario_folder(&self) -> Result<Option<String>, Civ3Error> {
        let bytes: [u8; 260] = self.bic(0x128)?;
        let len = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        let path = String::from_utf8_lossy(&bytes[..len]).trim().to_owned();
        Ok((!path.is_empty()).then_some(path))
    }

    /// The `;`-separated art search roots tried after the scenario folder
    /// (docs §11: a string at BIC+0xC7C, filled at runtime; holds the
    /// scenario's search folders, e.g. `Conquests\WWII in the Pacific`).
    pub fn search_roots(&self) -> Result<Vec<String>, Civ3Error> {
        let bytes: [u8; 1024] = self.bic(0xC7C)?;
        let len = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        Ok(String::from_utf8_lossy(&bytes[..len]).split(';').map(|r| r.trim().to_owned()).filter(|r| !r.is_empty()).collect())
    }

    /// Icon index (into resources.pcx) of every resource type.
    pub fn resource_icons(&self) -> Result<Vec<i32>, Civ3Error> {
        Ok(self.bic_static_tables()?.resource_icons.clone())
    }

    /// The players that know `tech`, a bit each (`Leader_has_tech` reads
    /// one of these); `None` if the tech table of this build is not known.
    pub fn tech_known_by(&self, tech: i32) -> Option<u32> {
        if tech < 0 {
            return Some(u32::MAX);
        }
        let (table, never) = crate::hooks::tech_table(self.build)?;
        if never.read().ok()? == tech {
            return Some(0);
        }
        table.read().ok()?.index(tech as u32).ok()?.read().ok()
    }

    /// Whether `civ` knows `tech` (`Leader_has_tech`); `None` if the tech
    /// table of this build is not known.
    pub fn has_tech(&self, civ: i32, tech: i32) -> Option<bool> {
        Some(self.tech_known_by(tech)? & (1u32 << (civ & 31)) != 0)
    }

    /// Per resource type: is its icon shown to `civ` (the prerequisite tech
    /// is known), as `Tile_get_resource_visible_to` decides.
    pub fn resources_visible_to(&self, civ: i32) -> Result<Vec<bool>, Civ3Error> {
        let tables = self.bic_static_tables()?;
        let tech_table = self.all_tech_known_by(tables.tech_flags.len());
        let bit = 1u32 << (civ & 31);
        Ok(tables
            .resource_requires
            .iter()
            .map(|&req| Self::tech_mask_in(tech_table.as_ref(), req).map_or(true, |m| m & bit != 0))
            .collect())
    }

    fn leader_field(&self, offset: u32) -> Result<Vec<i32>, Civ3Error> {
        LEADERS_READER.with_borrow_mut(|r| {
            let all = r.read_exact(self.addrs.leaders, 32 * L::LEADER_SIZE as usize)?;
            (0..32usize)
                .map(|civ| Ok(all.read_i32(civ * L::LEADER_SIZE as usize + offset as usize)?))
                .collect()
        })
    }

    /// How `civ` stands with every other civ (indexed by civ).
    pub fn diplomacy(&self, civ: i32) -> Result<Diplomacy, Civ3Error> {
        const DIP_START: u32 = L::LEADER_AT_WAR;
        const DIP_LEN: usize = (L::LEADER_MILITARY_ALLIES + 32 * 4 - DIP_START) as usize;
        let base = self.addrs.leaders + (civ.clamp(0, 31) as u32) * L::LEADER_SIZE;
        MEM_READER.with_borrow_mut(|r| {
            let s = r.read_exact(base + DIP_START, DIP_LEN)?;
            let at_war = std::array::from_fn(|i| s.read_u8(i).unwrap_or(0) != 0);
            let words = |offset: u32| -> Result<[i32; 32], Civ3Error> {
                let rel = (offset - DIP_START) as usize;
                let mut arr = [0i32; 32];
                for (i, slot) in arr.iter_mut().enumerate() {
                    *slot = s.read_i32(rel + i * 4)?;
                }
                Ok(arr)
            };
            Ok(Diplomacy {
                at_war,
                contacts: words(L::LEADER_CONTACTS)?,
                treaties: words(L::LEADER_RELATION_TREATIES)?,
                military_allies: words(L::LEADER_MILITARY_ALLIES)?,
            })
        })
    }

    /// Every player's era (0 ancient .. 3 modern).
    pub fn eras(&self) -> Result<Vec<i32>, Civ3Error> {
        self.leader_field(L::LEADER_ERA)
    }

    /// Every player's colour table (`Art/Units/Palettes/ntpNN.pcx`).
    pub fn color_tables(&self) -> Result<Vec<i32>, Civ3Error> {
        self.leader_field(L::LEADER_COLOR_TABLE_ID)
    }

    pub fn players(&self) -> Result<Players, Civ3Error> {
        let tables = self.bic_static_tables()?;
        let (wall_buildings, icon_buildings) = self.marked_buildings_from(&tables);
        LEADERS_READER.with_borrow_mut(|r| {
            let all = r.read_exact(self.addrs.leaders, 32 * L::LEADER_SIZE as usize)?;
            let mut eras = Vec::with_capacity(32);
            let mut color_tables = Vec::with_capacity(32);
            let mut capitals = Vec::with_capacity(32);
            let mut races = Vec::with_capacity(32);
            let mut governments = Vec::with_capacity(32);
            let mut adjectives = Vec::with_capacity(32);
            for civ in 0..32usize {
                let off = civ * L::LEADER_SIZE as usize;
                let race = all.read_i32(off + L::LEADER_RACEID as usize)?;
                eras.push(all.read_i32(off + L::LEADER_ERA as usize)?);
                color_tables.push(all.read_i32(off + L::LEADER_COLOR_TABLE_ID as usize)?);
                capitals.push(all.read_i32(off + L::LEADER_CAPITALID as usize)?);
                races.push(race);
                governments.push(all.read_i32(off + L::LEADER_GOVERNMENTTYPE as usize)?);
                let custom = all.bytes_at(off + L::LEADER_TRIBE_CUSTOMIZATION_CIV_ADJECTIVE as usize, 16)?;
                if custom.first().is_some_and(|&b| b != 0) {
                    adjectives.push(cstr_latin1(custom));
                } else {
                    adjectives.push(
                        usize::try_from(race)
                            .ok()
                            .and_then(|r| tables.race_adjectives.get(r))
                            .cloned()
                            .unwrap_or_default(),
                    );
                }
            }
            Ok(Players {
                eras,
                color_tables,
                capitals,
                races,
                culture_groups: tables.culture_groups.clone(),
                max_town: tables.key.max_town,
                max_city: tables.key.max_city,
                governments,
                wall_buildings,
                icon_buildings,
                adjectives,
            })
        })
    }

    /// Every player's adjective (`Leader_get_civ_adjective`, 0x55A1C0): the
    /// one the player gave their tribe, else their race's.
    pub fn civ_adjectives(&self) -> Result<Vec<String>, Civ3Error> {
        let tables = self.bic_static_tables()?;
        LEADERS_READER.with_borrow_mut(|r| {
            let all = r.read_exact(self.addrs.leaders, 32 * L::LEADER_SIZE as usize)?;
            let mut out = Vec::with_capacity(32);
            for civ in 0..32usize {
                let off = civ * L::LEADER_SIZE as usize;
                let custom = all.bytes_at(off + L::LEADER_TRIBE_CUSTOMIZATION_CIV_ADJECTIVE as usize, 16)?;
                if custom.first().is_some_and(|&b| b != 0) {
                    out.push(cstr_latin1(custom));
                } else {
                    let race = all.read_i32(off + L::LEADER_RACEID as usize)?;
                    out.push(
                        usize::try_from(race)
                            .ok()
                            .and_then(|r| tables.race_adjectives.get(r))
                            .cloned()
                            .unwrap_or_default(),
                    );
                }
            }
            Ok(out)
        })
    }

    /// The improvements that change how a city looks: walls (docs §8) and
    /// those with a city icon (§10.8).
    fn marked_buildings_from(&self, tables: &BicStaticTables) -> (Vec<WallBuilding>, Vec<IconBuilding>) {
        let tech_table = self.all_tech_known_by(tables.tech_flags.len());
        let (mut walls, mut icons) = (Vec::new(), Vec::new());
        for (id, imp) in tables.improvements.iter().take(256).enumerate() {
            let wall = imp.combat_bombard > 0;
            let flags = imp.flags & IconBuilding::FLAGS;
            if !wall && flags == 0 {
                continue;
            }
            let obsolete_for = if imp.obsolete >= 0 {
                Self::tech_mask_in(tech_table.as_ref(), imp.obsolete).unwrap_or(0)
            } else {
                0
            };
            if wall {
                walls.push(WallBuilding { id: id as i32, government: imp.government, obsolete_for });
            }
            if flags != 0 {
                icons.push(IconBuilding { id: id as i32, flags, obsolete_for });
            }
        }
        (walls, icons)
    }

    /// The keys of the free buildings wonders give `civ`
    /// (`Leader.Auto_Improvements`): an improvement id for a building in all
    /// its cities, `(continent + 1) · ImprovementsCount + id` for one in its
    /// cities on that continent (docs §8, §18). The table is open addressed
    /// items of (key, value); an unused one has the key -1.
    pub fn free_improvements(&self, civ: i32) -> Result<Vec<i32>, Civ3Error> {
        let table = Ptr32::<u8>::new(self.addrs.leaders + civ.clamp(0, 31) as u32 * L::LEADER_SIZE + L::LEADER_AUTO_IMPROVEMENTS);
        let items: Ptr32<[i32; 2]> = table.offset::<Ptr32<[i32; 2]>>(L::HASH_TABLE_ITEMS)?.read()?;
        let capacity: i32 = table.offset::<i32>(L::HASH_TABLE_CAPACITY)?.read()?;
        if items.is_null() || capacity <= 0 {
            return Ok(Vec::new());
        }
        let items = items.read_array(capacity.min(1 << 16) as usize)?;
        Ok(items.into_iter().map(|[key, _]| key).filter(|&key| key >= 0).collect())
    }

    /// Every improvement's rules for being counted as present (see
    /// [`ImprovementInfo`]), by improvement id. Uses cached static BIC data
    /// plus a single dynamic tech-table read.
    pub fn improvements(&self) -> Result<Vec<ImprovementInfo>, Civ3Error> {
        let tables = self.bic_static_tables()?;
        let tech_table = self.all_tech_known_by(tables.tech_flags.len());
        Ok(tables
            .improvements
            .iter()
            .map(|imp| ImprovementInfo {
                name: imp.name.clone(),
                government: imp.government,
                obsolete_for: if imp.obsolete >= 0 {
                    Self::tech_mask_in(tech_table.as_ref(), imp.obsolete).unwrap_or(0)
                } else {
                    0
                },
                wonder: i64::from(imp.characteristics) & (L::ITC_WONDER | L::ITC_SMALL_WONDER) != 0,
            })
            .collect())
    }

    /// The units the animator draws this frame, in drawing order.
    pub fn drawn_units(&self) -> Result<Vec<DrawnUnit>, Civ3Error> {
        let animator = Ptr32::<u8>::new(self.addrs.main_screen_form + L::MAIN_SCREEN_FORM_ANIMATOR);
        let count: i32 = animator.offset::<i32>(L::ANIMATOR_UNITS_COUNT)?.read()?;
        let n = count.clamp(0, 1024) as usize;
        if n == 0 {
            return Ok(Vec::new());
        }
        let ptrs = animator.offset::<u32>(L::ANIMATOR_UNITS)?.read_array(n)?;
        let mut units = Vec::with_capacity(n);
        self.read_units_bulk(&ptrs, &mut units);
        Ok(units.into_iter().flatten().map(|(u, _)| u).collect())
    }

    /// Snapshots Civ3's `Units` pointer table in 2 syscalls.
    pub fn unit_table(&self) -> Result<UnitTable, Civ3Error> {
        let (items_ptr, last) = MEM_READER.with_borrow_mut(|r| -> Result<(Ptr32<[u32; 2]>, i32), Civ3Error> {
            let hdr = r.read_exact(self.addrs.units, (L::CITIES_LASTINDEX + 4) as usize)?;
            Ok((hdr.read_ptr(L::CITIES_CITIES as usize)?, hdr.read_i32(L::CITIES_LASTINDEX as usize)?))
        })?;
        if items_ptr.is_null() || last < 0 {
            return Ok(UnitTable::default());
        }
        let count = last.clamp(-1, 0xFFFF).saturating_add(1) as usize;
        Ok(UnitTable { items: items_ptr.read_array(count)? })
    }

    /// Reads many `Unit *` objects in one coalesced [`BulkReader`] pass,
    /// returning `(DrawnUnit, DisplayFlags)` in original slice order (`None`
    /// for null/unreadable entries).
    pub fn read_units_bulk(&self, unit_ptrs: &[u32], out: &mut Vec<Option<(DrawnUnit, DisplayFlags)>>) {
        out.clear();
        out.resize(unit_ptrs.len(), None);
        if unit_ptrs.is_empty() {
            return;
        }
        BULK_SCRATCH.with_borrow_mut(|bulk| {
            bulk.clear();
            for &unit in unit_ptrs {
                let body = if unit == 0 { 0 } else { unit.wrapping_add(L::UNIT_BODY) };
                bulk.push(body, UNIT_RECORD_SIZE);
            }
            bulk.execute_each(|idx, res| {
                if let Ok(slice) = res
                    && let Ok(arr) = <&[u8; UNIT_RECORD_SIZE]>::try_from(slice.as_bytes())
                {
                    out[idx] = Some(unit_record_and_flags(unit_ptrs[idx], arr));
                }
            });
        });
    }

    /// Reads one `Unit *` into a reusable scratch buffer, returning both its
    /// [`DrawnUnit`] and [`DisplayFlags`] in 1 syscall and 0 heap allocations.
    pub fn read_unit_with_flags(&self, unit: u32) -> Result<(DrawnUnit, DisplayFlags), Civ3Error> {
        let body = unit.checked_add(L::UNIT_BODY).ok_or(Civ3Error::NoGame)?;
        MEM_READER.with_borrow_mut(|r| {
            let slice = r.read_exact(body, UNIT_RECORD_SIZE)?;
            let arr: &[u8; UNIT_RECORD_SIZE] = slice.as_bytes().try_into().expect("exact length");
            Ok(unit_record_and_flags(unit, arr))
        })
    }

    /// `Unit *` for an id, for engine functions that take an excluded unit.
    /// Unit list items contain `Unit_Body *`, so undo its header offset.
    pub fn unit_ptr(&self, id: i32) -> Result<Option<u32>, Civ3Error> {
        let list = Ptr32::<u8>::new(self.addrs.units);
        let items: Ptr32<u8> = list.offset::<Ptr32<u8>>(L::CITIES_CITIES)?.read()?;
        let last: i32 = list.offset::<i32>(L::CITIES_LASTINDEX)?.read()?;
        if items.is_null() || id < 0 || id > last { return Ok(None); }
        let body: Ptr32<u8> = items.offset::<Ptr32<u8>>(id as u32 * L::CITYITEM_SIZE + L::CITYITEM_CITY)?.read()?;
        Ok(body.raw().checked_sub(L::UNIT_BODY).filter(|_| !body.is_null()))
    }

    /// The unit with `id` (e.g. the member an army shows, docs §10.11).
    pub fn unit(&self, id: i32) -> Result<Option<DrawnUnit>, Civ3Error> {
        let list = Ptr32::<u8>::new(self.addrs.units);
        let items: Ptr32<u8> = list.offset::<Ptr32<u8>>(L::CITIES_CITIES)?.read()?;
        let last: i32 = list.offset::<i32>(L::CITIES_LASTINDEX)?.read()?;
        if items.is_null() || id < 0 || id > last {
            return Ok(None);
        }
        let body: Ptr32<u8> = items.offset::<Ptr32<u8>>(id as u32 * L::CITYITEM_SIZE + L::CITYITEM_CITY)?.read()?;
        if body.is_null() {
            return Ok(None);
        }
        Ok(Some(Self::read_unit(body)?))
    }

    /// A unit's current animation and map data from `Unit *`, as returned
    /// by `Main_Screen_Form::find_visible_unit` on the game's thread.
    pub fn drawn_unit_at(&self, unit: u32) -> Result<DrawnUnit, Civ3Error> {
        Ok(self.read_unit_with_flags(unit)?.0)
    }

    fn read_unit(body: Ptr32<u8>) -> Result<DrawnUnit, Civ3Error> {
        MEM_READER.with_borrow_mut(|r| {
            let slice = r.read_exact(body.raw(), UNIT_RECORD_SIZE)?;
            let arr: &[u8; UNIT_RECORD_SIZE] = slice.as_bytes().try_into().expect("exact length");
            let mut record = unit_record(arr);
            record.native_address = body.raw().checked_sub(L::UNIT_BODY).unwrap_or(0);
            Ok(record)
        })
    }

    /// Every unit type's numbers the map shows: attack, defence, movement
    /// (whole tiles), hit point bonus, class, worker actions, abilities (bit
    /// `n`: ability `n`, `UnitTypeAbilities`).
    pub fn unit_type_stats(&self) -> Result<Vec<[i32; 7]>, Civ3Error> {
        Ok(self.bic_static_tables()?.unit_type_stats.clone())
    }

    /// Base hit points of each experience level.
    pub fn experience_hit_points(&self) -> Result<Vec<i32>, Civ3Error> {
        Ok(self.bic_static_tables()?.experience_hit_points.clone())
    }

    /// Tile and container of every unit (for counting stacks).
    pub fn unit_tiles(&self) -> Result<Vec<(i32, i32, i32)>, Civ3Error> {
        self.unit_table()?.unit_tiles()
    }

    /// The units inside the units `containers` (an army's members, docs
    /// §10.11: their `Container_Unit` is the army).
    pub fn units_in(&self, containers: &[i32]) -> Result<Vec<DrawnUnit>, Civ3Error> {
        if containers.is_empty() {
            return Ok(Vec::new());
        }
        let table = self.unit_table()?;
        let bodies: Vec<u32> = table.live_bodies().collect();
        if bodies.is_empty() {
            return Ok(Vec::new());
        }
        let mut matched_ptrs = Vec::new();
        BULK_SCRATCH.with_borrow_mut(|bulk| -> Result<(), Civ3Error> {
            bulk.clear();
            for &body in &bodies {
                bulk.push(body.wrapping_add(L::UNIT_BODY_CONTAINER_UNIT), 4);
            }
            bulk.execute_each(|idx, res| {
                if let Ok(slice) = res
                    && let Ok(container) = slice.read_i32(0)
                    && container >= 0
                    && containers.contains(&container)
                    && let Some(unit_ptr) = bodies[idx].checked_sub(L::UNIT_BODY)
                {
                    matched_ptrs.push(unit_ptr);
                }
            });
            Ok(())
        })?;
        let mut units = Vec::with_capacity(matched_ptrs.len());
        self.read_units_bulk(&matched_ptrs, &mut units);
        Ok(units.into_iter().flatten().map(|(u, _)| u).collect())
    }

    /// The selected unit (`Current_Unit`), its cursor hidden or not.
    pub fn current_unit(&self) -> Result<Option<i32>, Civ3Error> {
        let current: Ptr32<u8> = self.screen(L::MAIN_SCREEN_FORM_CURRENT_UNIT)?;
        if current.is_null() {
            return Ok(None);
        }
        Ok(Some(current.offset::<i32>(L::UNIT_BODY + L::UNIT_BODY_ID)?.read()?))
    }

    /// The selected unit's id and the selection cursor's frame, unless the
    /// game hides the cursor (while a unit moves or fights, the city screen
    /// opens: docs §10.6).
    pub fn selection(&self) -> Result<Option<(i32, i32)>, Civ3Error> {
        let current: Ptr32<u8> = self.screen(L::MAIN_SCREEN_FORM_CURRENT_UNIT)?;
        if current.is_null() {
            return Ok(None);
        }
        let animator = Ptr32::<u8>::new(self.addrs.main_screen_form + L::MAIN_SCREEN_FORM_ANIMATOR);
        // The header's `field_18E4[12]`: bit 0 = cursor hidden.
        let blink: u32 = animator.offset::<u32>(L::ANIMATOR_FIELD_18E4_12)?.read()?;
        if blink & 1 != 0 {
            return Ok(None);
        }
        let id: i32 = current.offset::<i32>(L::UNIT_BODY + L::UNIT_BODY_ID)?.read()?;
        let frame: i32 = animator.offset::<i32>(L::ANIMATOR_UNIT_CURSOR_ANIMATION + L::FLC_ANIMATION_FIELD_FC)?.read()?;
        Ok(Some((id, frame)))
    }

    /// The animations the animator draws besides units (docs §10.14), in
    /// the order its frame collects them (`0x4EFC30`): the cities' own, the
    /// tile effects in list order, the extra animations. Which of them the
    /// game shows (where the player sees their tile, not while the
    /// animation is DEFAULT) is for the caller to decide.
    pub fn effects(&self) -> Result<Vec<DrawnEffect>, Civ3Error> {
        let mut out = Vec::new();
        // The cities' own: bulk-read CITY_BODY_FIELD_A4 across all live cities.
        let (items, last) = MEM_READER.with_borrow_mut(|r| -> Result<(Ptr32<[u32; 2]>, i32), Civ3Error> {
            let hdr = r.read_exact(self.addrs.cities, (L::CITIES_LASTINDEX + 4) as usize)?;
            Ok((hdr.read_ptr(L::CITIES_CITIES as usize)?, hdr.read_i32(L::CITIES_LASTINDEX as usize)?))
        })?;
        if !items.is_null() && last >= 0 {
            let bodies: Vec<u32> = items
                .read_array(last.clamp(-1, 0xFFFF).saturating_add(1) as usize)?
                .into_iter()
                .filter_map(|[_, body]| (body != 0).then_some(body))
                .collect();
            if !bodies.is_empty() {
                let mut active: Vec<(u32, i32)> = Vec::new();
                BULK_SCRATCH.with_borrow_mut(|bulk| -> Result<(), Civ3Error> {
                    bulk.clear();
                    for &body in &bodies {
                        bulk.push(body.wrapping_add(L::CITY_BODY_FIELD_A4), 4);
                    }
                    bulk.execute_each(|idx, res| {
                        if let Ok(slice) = res
                            && let Ok(effect) = slice.read_i32(0)
                            && effect > 0
                        {
                            active.push((bodies[idx], effect));
                        }
                    });
                    Ok(())
                })?;
                for (body, effect) in active {
                    out.push(Self::read_effect(Ptr32::<u8>::new(body).offset::<u8>(L::CITY_BODY_STRUCT_198)?, EffectSource::City { effect })?);
                }
            }
        }
        // The tile effects: a linked list (`next` is `field_194[1]`), reading
        // each 420-byte node in one guarded read.
        let mut fx: Ptr32<u8> = Ptr32::<Ptr32<u8>>::new(self.addrs.tile_effects).read()?;
        for _ in 0..4096 {
            if fx.is_null() {
                break;
            }
            let (effect, anim_ptr, next) = MEM_READER.with_borrow_mut(|r| -> Result<(i32, Ptr32<u8>, Ptr32<u8>), Civ3Error> {
                let node = r.read_exact(fx.raw(), L::TILE_ANIMATED_EFFECT_SIZE as usize)?;
                let effect = node.read_i32((L::TILE_ANIMATED_EFFECT_V + 8) as usize)?;
                let next = node.read_ptr((L::TILE_ANIMATED_EFFECT_FIELD_194 + 4) as usize)?;
                Ok((effect, fx.offset::<u8>(L::TILE_ANIMATED_EFFECT_FLC_ANIMATION)?, next))
            })?;
            out.push(Self::read_effect(anim_ptr, EffectSource::Tile { effect })?);
            fx = next;
        }
        // The extra animations: a vector of `FLC_Animation *` (begin, end).
        let animator = self.addrs.main_screen_form + L::MAIN_SCREEN_FORM_ANIMATOR;
        let (begin, end) = MEM_READER.with_borrow_mut(|r| -> Result<(u32, u32), Civ3Error> {
            let s = r.read_exact(animator + L::ANIMATOR_FIELD_18E4_3, 8)?;
            Ok((s.read_u32(0)?, s.read_u32(4)?))
        })?;
        if begin != 0 && end > begin {
            let n = ((end - begin) / 4).min(256) as usize;
            let ptrs = Ptr32::<u32>::new(begin).read_array(n)?;
            for anim in ptrs {
                if anim != 0 {
                    out.push(Self::read_effect(Ptr32::new(anim), EffectSource::Extra)?);
                }
            }
        }
        Ok(out)
    }

    fn read_effect(anim: Ptr32<u8>, source: EffectSource) -> Result<DrawnEffect, Civ3Error> {
        const ANIM_SIZE: usize = (L::FLC_ANIMATION_LAST + 4) as usize;
        let (tile, pixel, direction, animation, frame, shown, info) = MEM_READER.with_borrow_mut(|r| -> Result<_, Civ3Error> {
            let s = r.read_exact(anim.raw(), ANIM_SIZE)?;
            let loaded = s.read_u8(L::FLC_ANIMATION_FIELD_111 as usize)? != 0;
            let last = s.read_i32(L::FLC_ANIMATION_LAST as usize)?;
            Ok((
                (s.read_i32(L::FLC_ANIMATION_SUMMARY_TILE_X as usize)?, s.read_i32(L::FLC_ANIMATION_SUMMARY_TILE_Y as usize)?),
                (s.read_i32(L::FLC_ANIMATION_SUMMARY_PIXEL_LOC_X as usize)?, s.read_i32(L::FLC_ANIMATION_SUMMARY_PIXEL_LOC_Y as usize)?),
                s.read_i32(L::FLC_ANIMATION_SUMMARY_DIRECTION_2 as usize)?,
                s.read_i32(L::FLC_ANIMATION_SUMMARY_CURRENT_ANIM_TYPE as usize)?,
                s.read_i32(L::FLC_ANIMATION_FIELD_FC as usize)?,
                loaded && last & 0xFF != 0,
                s.read_u32(L::FLC_ANIMATION_ANIMATION_INFO as usize)?,
            ))
        })?;
        let ini = if info == 0 { String::new() } else { crate::c3x::c_string(Ptr32::<u32>::new(info + L::ANIMATION_INFO_DATA).read()?) };
        Ok(DrawnEffect { source, tile, pixel, direction, animation, frame, shown, ini })
    }

    /// The `P_*` preference flags.
    pub fn preferences(&self) -> Result<u32, Civ3Error> {
        Ok(Ptr32::<u32>::new(self.addrs.preferences).read()?)
    }

    /// `p_debug_mode_bits`.
    pub fn debug_mode_bits(&self) -> Result<u32, Civ3Error> {
        Ok(Ptr32::<u32>::new(self.addrs.debug_mode_bits).read()?)
    }

    /// Every unit type's Civilopedia key (`PRTO_...`), by type id.
    pub fn unit_type_keys(&self) -> Result<Vec<String>, Civ3Error> {
        Ok(self.bic_static_tables()?.unit_type_keys.clone())
    }

    /// Every era's Civilopedia key (`ERAS_...`).
    pub fn era_keys(&self) -> Result<Vec<String>, Civ3Error> {
        Ok(self.bic_static_tables()?.era_keys.clone())
    }

    /// All cities, with what their labels show (docs §10.8). The numbers
    /// come from the game's own rules ([`crate::city_label`]), read from its
    /// tables; if those cannot be read (no game yet) the labels' numbers are
    /// the game's "never".
    pub fn cities(&self) -> Result<Vec<CityInfo>, Civ3Error> {
        self.cities_inner(None)
    }

    /// Like [`Civ3::cities`], reusing already-read `map` and `tiles` so
    /// per-city river and continent lookups perform zero extra syscalls.
    pub fn cities_with_tiles(&self, map: &MapInfo, tiles: &[TileRecord]) -> Result<Vec<CityInfo>, Civ3Error> {
        self.cities_inner(Some((map, tiles)))
    }

    fn cities_inner(&self, map_tiles: Option<(&MapInfo, &[TileRecord])>) -> Result<Vec<CityInfo>, Civ3Error> {
        const CITY_BODY_LEN: usize = (L::CITY_BODY_STORED_PRODUCTION_FROM_SPECIALISTS + 4) as usize;
        const CITIZEN_BODY_LEN: usize = (L::CITIZEN_BODY_WORKERTYPE + 4) as usize;

        let (items, last) = MEM_READER.with_borrow_mut(|r| -> Result<(Ptr32<[u32; 2]>, i32), Civ3Error> {
            let hdr = r.read_exact(self.addrs.cities, (L::CITIES_LASTINDEX + 4) as usize)?;
            Ok((hdr.read_ptr(L::CITIES_CITIES as usize)?, hdr.read_i32(L::CITIES_LASTINDEX as usize)?))
        })?;
        if items.is_null() || last < 0 {
            return Ok(Vec::new());
        }
        let bodies: Vec<u32> = items
            .read_array(last.clamp(-1, 0xFFFF).saturating_add(1) as usize)?
            .into_iter()
            .filter_map(|[_, body]| (body != 0).then_some(body))
            .collect();
        if bodies.is_empty() {
            return Ok(Vec::new());
        }

        let rules = self.label_rules().inspect_err(|e| log::debug!("label rules: {e}")).ok();
        let tile_at = |x: i32, y: i32| -> Option<TileRecord> {
            if let Some((map, tiles)) = map_tiles {
                if x < 0 || y < 0 || x >= map.width || y >= map.height || (x + y) % 2 != 0 {
                    return None;
                }
                tiles.get(map.tile_index(x, y)).copied()
            } else {
                self.tile_record(x, y).ok()
            }
        };

        // Bulk-read all city bodies in one coalesced pass.
        struct RawCity {
            fact: CityFacts,
            info: CityInfo,
            citizens_items: u32,
            citizens_last: i32,
        }
        let mut raw_cities: Vec<RawCity> = Vec::with_capacity(bodies.len());
        BULK_SCRATCH.with_borrow_mut(|bulk| -> Result<(), Civ3Error> {
            bulk.read_uniform(&bodies, CITY_BODY_LEN);
            for i in 0..bodies.len() {
                let s = bulk.get(i)?;
                let x = i32::from(s.read_i16(L::CITY_BODY_X as usize)?);
                let y = i32::from(s.read_i16(L::CITY_BODY_Y as usize)?);
                let name_bytes = s.bytes_at(L::CITY_BODY_CITYNAME as usize, 20)?;
                let imp_bytes: [u8; 32] = s
                    .bytes_at((L::CITY_BODY_IMPROVEMENTS_1 + L::CITY_IMPROVEMENTS_IMPROVEMENTS) as usize, 32)?
                    .try_into()
                    .expect("32 bytes");
                let fact = CityFacts {
                    id: s.read_i32(L::CITY_BODY_ID as usize)?,
                    civ: i32::from(s.read_i8(L::CITY_BODY_CIVID as usize)?),
                    size: s.read_i32((L::CITY_BODY_POPULATION + L::POPULATION_SIZE) as usize)?,
                    improvements: imp_bytes,
                    order: (s.read_i32(L::CITY_BODY_ORDER_TYPE as usize)?, s.read_i32(L::CITY_BODY_ORDER_ID as usize)?),
                    stored_food: s.read_i32(L::CITY_BODY_STOREDFOOD as usize)?,
                    food_income: s.read_i32(L::CITY_BODY_FOODINCOME as usize)?,
                    stored_production: s.read_i32(L::CITY_BODY_STOREDPRODUCTION as usize)?,
                    production_income: s.read_i32(L::CITY_BODY_PRODUCTIONINCOME as usize)?,
                    specialist_stock: s.read_i32(L::CITY_BODY_STORED_PRODUCTION_FROM_SPECIALISTS as usize)?,
                    specialist_shields: 0,
                    on_river: tile_at(x, y).is_some_and(|t| t.river_code() != 0),
                };
                let info = CityInfo {
                    id: fact.id,
                    x,
                    y,
                    civ: fact.civ,
                    size: fact.size,
                    improvements: fact.improvements,
                    order: fact.order,
                    name: cstr_latin1(name_bytes),
                    order_name: None,
                    policy: s.read_i32(L::CITY_BODY_COMMON_POLICY as usize)?,
                    food_income: fact.food_income,
                    grow_turns: city_label::NEVER,
                    build_turns: city_label::NEVER,
                    hud_icons: Vec::new(),
                    veteran_icons: 0,
                };
                let citizens_items = s.read_u32((L::CITY_BODY_CITIZENS + L::CITIZENS_ITEMS) as usize)?;
                let citizens_last = s.read_i32((L::CITY_BODY_CITIZENS + L::CITIZENS_LASTINDEX) as usize)?;
                raw_cities.push(RawCity { fact, info, citizens_items, citizens_last });
            }
            Ok(())
        })?;

        // Bulk-read all citizen pointer arrays and citizen bodies across all
        // cities in 2 coalesced passes (instead of per-citizen syscalls).
        if let Some(rules) = &rules {
            let mut citizen_refs: Vec<(usize, u32)> = Vec::new();
            BULK_SCRATCH.with_borrow_mut(|bulk| {
                bulk.clear();
                let mut city_req: Vec<(usize, usize)> = Vec::new();
                for (ci, rc) in raw_cities.iter().enumerate() {
                    if rc.citizens_items == 0 || rc.citizens_last < 0 {
                        continue;
                    }
                    let count = rc.citizens_last.clamp(-1, 0xFFFF).saturating_add(1) as usize;
                    let req_idx = bulk.push(rc.citizens_items, count * L::CITIZEN_INFO_SIZE as usize);
                    city_req.push((ci, req_idx));
                }
                bulk.execute();
                for (ci, req_idx) in city_req {
                    if let Ok(slice) = bulk.get(req_idx) {
                        for chunk in slice.as_bytes().chunks_exact(L::CITIZEN_INFO_SIZE as usize) {
                            let body = u32::from_le_bytes(
                                chunk[L::CITIZEN_INFO_BODY as usize..][..4].try_into().unwrap(),
                            );
                            if body != 0 {
                                citizen_refs.push((ci, body));
                            }
                        }
                    }
                }
            });
            if !citizen_refs.is_empty() {
                BULK_SCRATCH.with_borrow_mut(|bulk| {
                    bulk.clear();
                    for &(_, body) in &citizen_refs {
                        bulk.push(body, CITIZEN_BODY_LEN);
                    }
                    bulk.execute_each(|idx, res| {
                        if let Ok(slice) = res
                            && slice.read_u8(L::CITIZEN_BODY_FIELD_20 as usize) == Ok(0)
                            && let Ok(kind) = slice.read_i32(L::CITIZEN_BODY_WORKERTYPE as usize)
                            && let Some(&shields) = usize::try_from(kind).ok().and_then(|k| rules.citizen_construction.get(k))
                        {
                            raw_cities[citizen_refs[idx].0].fact.specialist_shields += shields;
                        }
                    });
                });
            }
        }

        let mut out: Vec<CityInfo> = Vec::with_capacity(raw_cities.len());
        let mut facts: Vec<CityFacts> = Vec::with_capacity(raw_cities.len());
        for rc in raw_cities {
            out.push(rc.info);
            facts.push(rc.fact);
        }

        if let Some(rules) = &rules {
            let owner: std::collections::HashMap<i32, i32> = facts.iter().map(|f| (f.id, f.civ)).collect();
            let owner = |city: i32| owner.get(&city).copied();
            // The free buildings of each player, looked up when the game asks for them.
            let free_keys = std::cell::RefCell::new(std::collections::HashMap::<i32, std::rc::Rc<HashSet<i32>>>::new());
            let free_of = |civ: i32| {
                free_keys
                    .borrow_mut()
                    .entry(civ)
                    .or_insert_with(|| std::rc::Rc::new(self.free_improvements(civ).unwrap_or_default().into_iter().collect()))
                    .clone()
            };
            for (city, fact) in out.iter_mut().zip(&facts) {
                let (x, y) = (city.x, city.y);
                let continent = std::cell::OnceCell::new();
                let has = |id: i32| {
                    let continent = *continent.get_or_init(|| tile_at(x, y).map_or(-1, |t| t.continent().into()));
                    rules.has_improvement(fact, &free_of(fact.civ), continent, id)
                };
                city.grow_turns = rules.turns_to_grow(fact, &has);
                city.build_turns = rules.turns_to_build(fact);
                city.order_name = rules.order_name(fact.order);
                city.hud_icons = rules.hud_icons(fact, &owner);
                city.veteran_icons = rules.veteran_icons(fact, &has);
            }
        }
        Ok(out)
    }

    /// One tile's record, by its coordinates.
    pub fn tile_record(&self, x: i32, y: i32) -> Result<TileRecord, Civ3Error> {
        let map = self.map()?;
        self.tile_record_in(&map, x, y)
    }

    /// One tile's record using an already-read [`MapInfo`] (avoiding re-reading
    /// the map header).
    pub fn tile_record_in(&self, map: &MapInfo, x: i32, y: i32) -> Result<TileRecord, Civ3Error> {
        if x < 0 || y < 0 || x >= map.width || y >= map.height || (x + y) % 2 != 0 {
            return Err(Civ3Error::NoGame);
        }
        let tile: Ptr32<TileRecord> = map.tiles.index(map.tile_index(x, y) as u32)?.read()?;
        Ok(tile.read()?)
    }

    /// Reads tile records for an arbitrary list of `(x, y)` coordinates in 2
    /// coalesced bulk passes (tile pointers, then tile structs). Invalid or
    /// unreadable coordinates produce `None` in the corresponding slot.
    pub fn tile_records_bulk(&self, map: &MapInfo, coords: &[(i32, i32)]) -> Result<Vec<Option<TileRecord>>, Civ3Error> {
        let mut out = vec![None; coords.len()];
        if coords.is_empty() {
            return Ok(out);
        }
        let mut ptr_reqs: Vec<(usize, u32)> = Vec::with_capacity(coords.len());
        for (i, &(x, y)) in coords.iter().enumerate() {
            if (0..map.width).contains(&x) && (0..map.height).contains(&y) && (x ^ y) & 1 == 0 {
                let ptr_addr = map.tiles.raw().wrapping_add((map.tile_index(x, y) as u32).wrapping_mul(4));
                ptr_reqs.push((i, ptr_addr));
            }
        }
        if ptr_reqs.is_empty() {
            return Ok(out);
        }
        let mut tile_ptrs: Vec<(usize, u32)> = Vec::with_capacity(ptr_reqs.len());
        BULK_SCRATCH.with_borrow_mut(|bulk| {
            bulk.clear();
            for &(_, ptr_addr) in &ptr_reqs {
                bulk.push(ptr_addr, 4);
            }
            bulk.execute_each(|idx, res| {
                if let Ok(slice) = res
                    && let Ok(tile_ptr) = slice.read_u32(0)
                    && tile_ptr != 0
                {
                    tile_ptrs.push((ptr_reqs[idx].0, tile_ptr));
                }
            });
            if !tile_ptrs.is_empty() {
                bulk.clear();
                for &(_, tile_ptr) in &tile_ptrs {
                    bulk.push(tile_ptr, L::TILE_SIZE as usize);
                }
                bulk.execute_each(|idx, res| {
                    if let Ok(slice) = res
                        && let Ok(bytes) = <[u8; L::TILE_SIZE as usize]>::try_from(slice.as_bytes())
                    {
                        out[tile_ptrs[idx].0] = Some(TileRecord(bytes));
                    }
                });
            }
        });
        Ok(out)
    }

    /// What the labels' numbers need from the game's tables and players,
    /// read once for all cities (docs §10.8). Uses cached static BIC tables
    /// plus a single bulk read of all 32 leaders and the dynamic tech table.
    fn label_rules(&self) -> Result<Rules, Civ3Error> {
        let a = &self.addrs;
        let viewer: i32 = self.screen(L::MAIN_SCREEN_FORM_PLAYER_CIVID)?;
        let tables = self.bic_static_tables()?;
        let improvements: Vec<ImprovementRules> = tables
            .improvements
            .iter()
            .map(|imp| ImprovementRules {
                name: imp.name.clone(),
                cost: imp.cost,
                flags: imp.flags,
                characteristics: imp.characteristics,
                small_wonder_flags: imp.small_wonder_flags,
                government: imp.government,
                obsolete: imp.obsolete,
            })
            .collect();
        let imp_len = improvements.len();
        let tech_known_by = match self.all_tech_known_by(tables.tech_flags.len()) {
            Some((mut known, never)) => {
                if let Ok(i) = usize::try_from(never)
                    && let Some(slot) = known.get_mut(i)
                {
                    *slot = 0;
                }
                known
            }
            None => vec![0; tables.tech_flags.len()],
        };
        let level = Ptr32::<i32>::new(a.game_difficulty).read()?;
        let difficulty_cost_factor = usize::try_from(level)
            .ok()
            .and_then(|l| tables.difficulty_cost_factors.get(l))
            .copied()
            .unwrap_or(10);

        let (leaders, viewer_war, viewer_d50, viewer_d70) = LEADERS_READER.with_borrow_mut(|r| -> Result<_, Civ3Error> {
            let all = r.read_exact(a.leaders, 32 * L::LEADER_SIZE as usize)?;
            let mut small_wonder_ptrs = [0u32; 32];
            let mut leader_meta = Vec::with_capacity(32);
            for civ in 0..32usize {
                let off = civ * L::LEADER_SIZE as usize;
                let race = all.read_i32(off + L::LEADER_RACEID as usize)?;
                let race_bonuses = usize::try_from(race)
                    .ok()
                    .and_then(|r| tables.race_bonuses.get(r))
                    .copied()
                    .unwrap_or(0);
                small_wonder_ptrs[civ] = all.read_u32(off + L::LEADER_SMALL_WONDERS as usize)?;
                leader_meta.push((
                    all.read_i32(off + L::LEADER_GOVERNMENTTYPE as usize)?,
                    all.read_i32(off + L::LEADER_CAPITALID as usize)?,
                    all.read_i32(off + L::LEADER_CITIES_COUNT as usize)?,
                    race_bonuses,
                ));
            }
            let v_off = viewer.clamp(0, 31) as usize * L::LEADER_SIZE as usize;
            let v_flags = |at: u32| -> Result<[bool; 32], Civ3Error> {
                let b = all.bytes_at(v_off + at as usize, 32)?;
                Ok(std::array::from_fn(|i| b[i] != 0))
            };
            let viewer_war = v_flags(L::LEADER_AT_WAR)?;
            let viewer_d50 = v_flags(L::LEADER_FIELD_D50)?;
            let viewer_d70 = v_flags(L::LEADER_FIELD_D70)?;

            // Bulk-read all 32 leaders' small_wonders arrays in one coalesced pass.
            let mut small_wonders: Vec<Vec<i32>> = vec![Vec::new(); 32];
            if imp_len > 0 {
                let arr_bytes = imp_len * 4;
                BULK_SCRATCH.with_borrow_mut(|bulk| -> Result<(), Civ3Error> {
                    bulk.clear();
                    for &ptr in &small_wonder_ptrs {
                        bulk.push(ptr, if ptr == 0 { 0 } else { arr_bytes });
                    }
                    bulk.execute_each(|civ, res| {
                        if small_wonder_ptrs[civ] != 0
                            && let Ok(slice) = res
                        {
                            small_wonders[civ] = slice
                                .as_bytes()
                                .chunks_exact(4)
                                .map(|c| i32::from_le_bytes(c.try_into().unwrap()))
                                .collect();
                        }
                    });
                    Ok(())
                })?;
            }
            let leaders = leader_meta
                .into_iter()
                .zip(small_wonders)
                .map(|((government, capital, cities, race_bonuses), small_wonders)| LeaderRules {
                    government,
                    capital,
                    cities,
                    race_bonuses,
                    small_wonders,
                })
                .collect();
            Ok((leaders, viewer_war, viewer_d50, viewer_d70))
        })?;

        let wonder_cities: Ptr32<i32> = Ptr32::<Ptr32<i32>>::new(a.game + 0x4F8).read()?;
        Ok(Rules {
            viewer,
            human_players: Ptr32::<u32>::new(a.human_player_bits).read()?,
            difficulty_cost_factor,
            accelerated_production: Ptr32::<u32>::new(a.toggleable_rules).read()? & L::TR_ACCELERATED_PRODUCTION as u32 != 0,
            max_town: tables.key.max_town,
            max_city: tables.key.max_city,
            wonder_cities: if wonder_cities.is_null() { Vec::new() } else { wonder_cities.read_array(imp_len)? },
            improvements,
            unit_names: tables.unit_names.clone(),
            unit_costs: tables.unit_costs.clone(),
            citizen_construction: tables.citizen_construction.clone(),
            tech_flags: tables.tech_flags.clone(),
            tech_known_by,
            optimal_cities: tables.optimal_cities,
            anarchy: tables.key.anarchy,
            leaders,
            viewer_war,
            viewer_d50,
            viewer_d70,
        })
    }

    /// Every outpost: (tile building id = list index, owner).
    pub fn outposts(&self) -> Result<Vec<(i32, i32)>, Civ3Error> {
        let (items, last) = MEM_READER.with_borrow_mut(|r| -> Result<(Ptr32<[u32; 2]>, i32), Civ3Error> {
            let hdr = r.read_exact(self.addrs.outposts, (L::CITIES_LASTINDEX + 4) as usize)?;
            Ok((hdr.read_ptr(L::CITIES_CITIES as usize)?, hdr.read_i32(L::CITIES_LASTINDEX as usize)?))
        })?;
        if items.is_null() || last < 0 {
            return Ok(Vec::new());
        }
        let entries: Vec<(i32, u32)> = items
            .read_array(last.clamp(-1, 0xFFFF).saturating_add(1) as usize)?
            .into_iter()
            .enumerate()
            .filter_map(|(i, [_, body])| (body != 0).then_some((i as i32, body)))
            .collect();
        if entries.is_empty() {
            return Ok(Vec::new());
        }
        let mut out = Vec::with_capacity(entries.len());
        BULK_SCRATCH.with_borrow_mut(|bulk| -> Result<(), Civ3Error> {
            bulk.clear();
            for &(_, body) in &entries {
                bulk.push(body.wrapping_add(L::TILE_BUILDING_BODY_OWNERID), 1);
            }
            bulk.execute();
            for (idx, &(id, _)) in entries.iter().enumerate() {
                let owner = bulk.get(idx)?.read_i8(0)?;
                out.push((id, i32::from(owner)));
            }
            Ok(())
        })?;
        Ok(out)
    }

    /// The city the city screen shows (its id), while it is open: the map
    /// is then drawn around it with its own fog rule (docs §16.8).
    pub fn focus_city(&self) -> Result<Option<i32>, Civ3Error> {
        let Some(slot) = crate::ui_hooks::focus_city_slot(self.build) else { return Ok(None) };
        let city: Ptr32<u8> = Ptr32::<Ptr32<u8>>::new(slot).read()?;
        if city.is_null() {
            return Ok(None);
        }
        Ok(Some(city.offset::<i32>(L::CITY_BODY + L::CITY_BODY_ID)?.read()?))
    }

    /// The tile under the mouse (`field_4E80[3..4]`, docs §10.9), unless the
    /// mouse is off the map.
    pub fn mouse_tile(&self) -> Result<Option<(i32, i32)>, Civ3Error> {
        let x: i32 = self.screen(L::MAIN_SCREEN_FORM_FIELD_4E80 + 12)?;
        let y: i32 = self.screen(L::MAIN_SCREEN_FORM_FIELD_4E80 + 16)?;
        Ok((x >= 0 && y >= 0).then_some((x, y)))
    }

    /// The unit command waiting for a target tile, and what the game made
    /// of the tile under the mouse (docs §10.15).
    pub fn targeting(&self) -> Result<Targeting, Civ3Error> {
        const BLOCK_START: u32 = L::MAIN_SCREEN_FORM_FIELD_4E80;
        const BLOCK_LEN: usize = (L::MAIN_SCREEN_FORM_MODE_ACTION_RANGE + 4 - BLOCK_START) as usize;
        const RENDER_START: u32 = L::BIC_MAP + L::MAP_RENDERER + L::MAP_RENDERER_MAPGRID_FLAG;
        const RENDER_LEN: usize = (L::MAP_RENDERER_ACTION_MODE_CENTERY + 4 - L::MAP_RENDERER_MAPGRID_FLAG) as usize;
        let (mode, refused, range, armed, start, target_ok, grid, range_grid) = MEM_READER.with_borrow_mut(|r| -> Result<_, Civ3Error> {
            let b = r.read_exact(self.addrs.main_screen_form + BLOCK_START, BLOCK_LEN)?;
            let armed = b.read_u8(0)? != 0;
            let start = (b.read_i32(4)?, b.read_i32(8)?);
            let mode = b.read_i32((L::MAIN_SCREEN_FORM_MODE_ACTION - BLOCK_START) as usize)?;
            let refused = b.read_u8((L::MAIN_SCREEN_FORM_FIELD_4ED0 - BLOCK_START) as usize)? != 0;
            let range = b.read_i32((L::MAIN_SCREEN_FORM_MODE_ACTION_RANGE - BLOCK_START) as usize)?;
            let target_ok = r.read_exact(self.addrs.main_screen_form + L::MAIN_SCREEN_FORM_FIELD_2E1AC, 1)?.read_u8(0)? != 0;
            let mr = r.read_exact(self.addrs.bic_data + RENDER_START, RENDER_LEN)?;
            let grid = mr.read_i32(0)? != 0;
            let action_on = mr.read_i32((L::MAP_RENDERER_B_ACTION_MODE - L::MAP_RENDERER_MAPGRID_FLAG) as usize)? != 0;
            let range_grid = action_on.then(|| -> Result<RangeGrid, Civ3Error> {
                Ok(RangeGrid {
                    centre: (
                        mr.read_i32((L::MAP_RENDERER_ACTION_MODE_CENTERX - L::MAP_RENDERER_MAPGRID_FLAG) as usize)?,
                        mr.read_i32((L::MAP_RENDERER_ACTION_MODE_CENTERY - L::MAP_RENDERER_MAPGRID_FLAG) as usize)?,
                    ),
                    range: mr.read_i32((L::MAP_RENDERER_ACTION_MODE_RANGE - L::MAP_RENDERER_MAPGRID_FLAG) as usize)?,
                })
            }).transpose()?;
            Ok((mode, refused, range, armed, start, target_ok, grid, range_grid))
        })?;
        Ok(Targeting {
            mode,
            refused,
            range,
            target_ok,
            armed,
            start,
            pointer_tile: self.tile_under_mouse()?,
            range_grid,
            grid,
        })
    }

    /// The range the map outlines now, if any (see [`RangeGrid`]).
    pub fn range_grid(&self) -> Result<Option<RangeGrid>, Civ3Error> {
        let r = |f: u32| self.map_field::<i32>(L::MAP_RENDERER + f);
        if r(L::MAP_RENDERER_B_ACTION_MODE)? == 0 {
            return Ok(None);
        }
        Ok(Some(RangeGrid {
            centre: (r(L::MAP_RENDERER_ACTION_MODE_CENTERX)?, r(L::MAP_RENDERER_ACTION_MODE_CENTERY)?),
            range: r(L::MAP_RENDERER_ACTION_MODE_RANGE)?,
        }))
    }

    /// The tile under the game's pointer (`mouse_x/y`), as
    /// `Main_Screen_Form::get_tile_coords_under_mouse` (0x4E3D20) finds it;
    /// `None` off the map.
    pub fn tile_under_mouse(&self) -> Result<Option<(i32, i32)>, Civ3Error> {
        if let Some(tile) = crate::world_input::virtual_pointer_for(self.addrs.main_screen_form) {
            return Ok(tile);
        }
        let view = self.view()?;
        let map = self.map()?;
        Ok(tile_under(
            (view.camera_x + view.mouse_x, view.camera_y + view.mouse_y),
            self.zoomed_out()?,
            (map.width, map.height),
            (map.wrap_x, map.wrap_y),
        ))
    }

    pub fn zoomed_out(&self) -> Result<bool, Civ3Error> {
        Ok(self.bic::<u8>(L::BIC_IS_ZOOMED_OUT)? != 0)
    }
}

impl MapInfo {
    pub fn tile_index(&self, x: i32, y: i32) -> usize {
        ((y * self.width + x) / 2) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pointer_finds_the_diamond_it_is_in() {
        // Tile (x, y)'s centre is at (64x + 64, 32y + 32); zoomed out half.
        for (x, y) in [(81, 51), (79, 51), (80, 50), (0, 0), (1, 1)] {
            let c = (64 * x + 64, 32 * y + 32);
            assert_eq!(tile_under(c, false, (200, 200), (false, false)), Some((x, y)));
            assert_eq!(tile_under((c.0 / 2, c.1 / 2), true, (200, 200), (false, false)), Some((x, y)));
            // Just inside the diamond's corners.
            for (dx, dy) in [(-62, 0), (62, 0), (0, -30), (0, 30)] {
                assert_eq!(tile_under((c.0 + dx, c.1 + dy), false, (200, 200), (false, false)), Some((x, y)), "{:?}", (x, y, dx, dy));
            }
        }
        // Off the map's edge, unless it wraps.
        assert_eq!(tile_under((2, 60), false, (200, 200), (false, false)), None);
        assert_eq!(tile_under((2, 60), false, (200, 200), (true, false)), Some((199, 1)));
        assert_eq!(tile_under((2, 2), false, (200, 200), (true, false)), None);
    }

    #[test]
    fn unit_record_keeps_animation_flags_positions_and_army_members() {
        let mut bytes = [0u8; UNIT_RECORD_SIZE];
        let mut set = |at: u32, value: i32| bytes[at as usize..at as usize + 4].copy_from_slice(&value.to_le_bytes());
        for (at, value) in [
            (L::UNIT_BODY_ID, 71), (L::UNIT_BODY_X, 80), (L::UNIT_BODY_Y, 40),
            (L::UNIT_BODY_LEADER_KIND, 2), (L::UNIT_BODY_CIVID, 2), (L::UNIT_BODY_UNITTYPEID, 9), (L::UNIT_BODY_COMBAT_EXPERIENCE, 3),
            (L::UNIT_BODY_DAMAGE, 1), (L::UNIT_BODY_MOVES, 6), (L::UNIT_BODY_CONTAINER_UNIT, -1),
            (L::UNIT_BODY_UNITSTATE, 1), (L::UNIT_BODY_FIELD_1B0 + 4, 72), (L::UNIT_BODY_FIELD_1B0 + 8, 3),
            (L::UNIT_BODY_ANIMATION + L::FLC_ANIMATION_SUMMARY_PIXEL_LOC_X, 5177),
            (L::UNIT_BODY_ANIMATION + L::FLC_ANIMATION_SUMMARY_PIXEL_LOC_Y, -24),
            (L::UNIT_BODY_ANIMATION + L::FLC_ANIMATION_SUMMARY_DIRECTION_2, 8),
            (L::UNIT_BODY_ANIMATION + L::FLC_ANIMATION_SUMMARY_CURRENT_ANIM_TYPE, 2),
            (L::UNIT_BODY_ANIMATION + L::FLC_ANIMATION_FIELD_FC, 17),
            (L::UNIT_BODY_ANIMATION + L::FLC_ANIMATION_LAST, 0x10001),
        ] { set(at, value); }
        bytes[L::UNIT_BODY_ALWAYS_ON_TOP as usize] = 1;
        bytes[(L::UNIT_BODY_ACTIVE + 1) as usize] = 1;
        assert_eq!(unit_record(&bytes), DrawnUnit {
            native_address: 0, max_move_points: None, id: 71, x: 80, y: 40, civ: 2, unit_type: 9, leader_kind: 2, experience: 3, damage: 1, moves: 6,
            container: -1, state: 1, always_on_top: true, pixel: (5177,-24), direction: 8,
            animation: 2, frame: 17, visible: true, army_member: 72, army_size: 3, moving: true,
        });
        bytes[(L::UNIT_BODY_ANIMATION + L::FLC_ANIMATION_LAST) as usize] = 0;
        bytes[(L::UNIT_BODY_ACTIVE + 1) as usize] = 0;
        bytes[L::UNIT_BODY_ACTIVE as usize] = 1;
        let hidden = unit_record(&bytes);
        assert!(!hidden.visible, "Last's low byte alone controls visibility");
        assert!(!hidden.moving, "Active's high byte alone controls movement");
        assert_eq!(size_of::<[u32; 2]>(), L::CITYITEM_SIZE as usize);
    }

    #[test]
    fn tile_record_mirrors_the_game_struct_size() {
        assert_eq!(size_of::<TileRecord>(), 220);
    }

    #[test]
    fn unit_table_resolves_ptrs_and_detects_live_slot_changes() {
        let table = UnitTable::from_items(vec![
            [0, 0x10_0000 + L::UNIT_BODY],
            [1, 0],
            [2, 0x20_0000 + L::UNIT_BODY],
        ]);
        assert_eq!(table.body_ptr(0), Some(0x10_0000 + L::UNIT_BODY));
        assert_eq!(table.unit_ptr(0), Some(0x10_0000));
        assert_eq!(table.unit_ptr(1), None);
        assert_eq!(table.unit_ptr(2), Some(0x20_0000));
        assert_eq!(table.unit_ptr(-1), None);
        assert_eq!(table.unit_ptr(3), None);
        let bodies: Vec<u32> = table.live_bodies().collect();
        assert_eq!(bodies, vec![0x10_0000 + L::UNIT_BODY, 0x20_0000 + L::UNIT_BODY]);
        let sig1 = table.signature();
        assert_eq!(sig1.0, 2);

        let spawned = UnitTable::from_items(vec![
            [0, 0x10_0000 + L::UNIT_BODY],
            [1, 0x30_0000 + L::UNIT_BODY],
            [2, 0x20_0000 + L::UNIT_BODY],
        ]);
        assert_ne!(spawned.signature(), sig1);
    }

    #[test]
    fn unit_record_and_flags_extracts_display_and_membership_bytes_from_one_buffer() {
        let mut bytes = [0u8; UNIT_RECORD_SIZE];
        bytes[L::UNIT_BODY_ID as usize..L::UNIT_BODY_ID as usize + 4].copy_from_slice(&42i32.to_le_bytes());
        bytes[UNIT_BODY_ANIM_MEMBER] = 1;
        bytes[UNIT_BODY_BYPASS_FOG] = 1;
        bytes[UNIT_BODY_SUPPRESSED] = 0;
        bytes[UNIT_BODY_ANIM_LOADED] = 1;
        let (rec, flags) = unit_record_and_flags(0x50_0000, &bytes);
        assert_eq!(rec.native_address, 0x50_0000);
        assert_eq!(rec.id, 42);
        assert_eq!(
            flags,
            DisplayFlags { anim_member: true, bypass_fog: true, suppressed: false, anim_loaded: true }
        );
        bytes[UNIT_BODY_ANIM_MEMBER] = 0;
        bytes[UNIT_BODY_SUPPRESSED] = 1;
        let (_, flags2) = unit_record_and_flags(0x50_0000, &bytes);
        assert_eq!(
            flags2,
            DisplayFlags { anim_member: false, bypass_fog: true, suppressed: true, anim_loaded: true }
        );
    }
}

/// One civ's relations to every other civ (`Leader` fields, indexed by civ).
/// Of `treaties` only bit 1 (right of passage) is known from C3X; the other
/// bits are read as [`Diplomacy::relation`] says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diplomacy {
    pub at_war: [bool; 32],
    pub contacts: [i32; 32],
    pub treaties: [i32; 32],
    pub military_allies: [i32; 32],
}

/// How two civs stand, for drawing.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Relation {
    War,
    /// A mutual protection pact (or a military alliance).
    Defense,
    Peace,
    /// Not met.
    None,
}

/// `treaties` bits, measured against the foreign advisor: 2 right of
/// passage (also tested by C3X), 4 mutual protection pact (the allies of a
/// scenario have it). `contacts` bit 1: in contact.
pub const CONTACT: i32 = 1;
pub const TREATY_RIGHT_OF_PASSAGE: i32 = 2;
pub const TREATY_MUTUAL_PROTECTION: i32 = 4;

impl Diplomacy {
    pub fn relation(&self, other: i32) -> Relation {
        let i = other.clamp(0, 31) as usize;
        if self.at_war[i] {
            Relation::War
        } else if self.treaties[i] & TREATY_MUTUAL_PROTECTION != 0 || self.military_allies[i] != 0 {
            Relation::Defense
        } else if self.contacts[i] & CONTACT != 0 {
            // The game calls every civ it is not at war with and knows "at
            // peace" (foreign and military advisors).
            Relation::Peace
        } else {
            Relation::None
        }
    }
}
