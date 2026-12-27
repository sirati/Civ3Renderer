//! Units (docs §10): which animation file each drawn unit shows, the render
//! description entries for those files in the owners' colours, and where
//! they go: the unit layers of the tiles they stand on (moved by per-cell
//! offsets where they are not at their tile's centre), or free sprites
//! where those cannot keep the game's order.
//!
//! The description entries are generated for the (animation file, colour)
//! pairs wanted: those the world shows (a new pair is an addition to the art,
//! `crate::art`), and those made ahead (`crate::preload`).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;

use civ3_assets::ini::Ini;
use civ3_assets::{GameFiles, flc};
use render_desc::Compiled;
use scene::Scene;

use crate::rules::terrain::COAST;
use crate::world::{Civ3Unit, Civ3View, Civ3World};

/// `UnitState` of a fortified unit.
const STATE_FORTIFIED: i32 = 1;

/// `UTA_Army` (`Unit_has_ability(u, 0x12)`, docs §10.11).
const UTA_ARMY: i32 = 0x12;

/// Move points a tile costs (`General.RoadsMovementRate`, normally 3; a
/// unit type's movement is in tiles).
const MOVE_POINTS_PER_TILE: i32 = 3;

/// `AnimationType` names, by value (docs §10.4).
const ANIMATION_NAMES: [&str; 19] = [
    "BLANK", "DEFAULT", "RUN", "ATTACK1", "ATTACK2", "ATTACK3", "DEATH", "FORTIFY", "FIDGET", "VICTORY", "CAPTURE",
    "FORTRESS", "BUILD", "ROAD", "MINE", "IRRIGATE", "JUNGLE", "FOREST", "PLANT",
];

/// FLC block of each `enum direction` value (table 0x73DD7C): the blocks
/// in a file are SW, S, SE, E, NE, N, NW, W.
const DIRECTION_BLOCK: [u32; 9] = [0, 4, 3, 2, 1, 0, 7, 6, 5];

/// The blit's shade levels 0..14 (jgl.dll, docs §10.5, §10.14): indices
/// 240..254 darken to `c·(i − 239)/16`, in unit and effect art alike.
const SHADES: std::ops::RangeInclusive<u32> = 240..=254;

/// Palette indices the blit draws as translucent smoke (docs §10.14): index
/// `224 + j` mixes entry `j` of `Art/ExplosionPalette.pcx` over what is
/// there.
pub const SMOKE: std::ops::Range<u32> = 224..240;

/// The art file whose palette says how the smoke indices are drawn.
const EXPLOSION_PALETTE: &str = "Art/ExplosionPalette.pcx";

/// The layout of one animation file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnimFile {
    /// Game-relative path.
    pub path: String,
    pub frames_per_direction: u32,
    /// Frame chunks in the file (8 × (frames + 1)).
    pub chunks: u32,
    /// Frame size, and where a frame lies relative to the unit's anchor.
    pub size: (u32, u32),
    pub anchor: (i32, i32),
}

impl AnimFile {
    /// From the file's headers alone (its frames are not decoded: the art
    /// thread does that when it builds the art).
    fn read(files: &GameFiles, path: &str) -> Option<AnimFile> {
        let resolved = files.resolve(path).ok()?;
        let anim = flc::layout_file(&resolved).ok()?;
        let h = &anim.header;
        let u16_at = |o: usize| u16::from_le_bytes([h[o], h[o + 1]]) as i32;
        let (left, top, w, hgt) = (u16_at(0x64), u16_at(0x66), u16_at(0x68), u16_at(0x6A));
        Some(AnimFile {
            path: path.to_owned(),
            frames_per_direction: u16_at(0x62).max(1) as u32,
            chunks: anim.frames as u32,
            size: (anim.width, anim.height),
            anchor: (left - (w >> 1), top - (hgt >> 1)),
        })
    }
}

/// The selection cursor's animation (`Art/Animations/Cursor/Cursor.INI`).
const CURSOR_FLC: &str = "Art/Animations/Cursor/Cursor.flc";
/// The cursor shows the block of direction 5.
const CURSOR_DIRECTION: i32 = 5;
/// How long the game shows each frame of the selection cursor, in ms: an
/// animation's frame time is its FLC header's milliseconds (+0x6C) over its
/// frames per direction (+0x62), in seconds (0x4053F7: the INI's `Timing`
/// is read and ignored); `Cursor.flc` has 2500 over 30. The game's cursor
/// runs free, by real elapsed time (QueryPerformanceCounter, 0x4EED0F),
/// never restarted on a new selection, so the viewer runs it on its own
/// clock (`unit_cursor` in civ3.toml) at this rate.
pub const CURSOR_FRAME_MS: u32 = 83;
/// `AnimationType` ATTACK1 and `enum direction` east (armies, §10.11).
const ANIMATION_ATTACK1: i32 = 3;
const DIRECTION_EAST: i32 = 2;

/// Resolves unit types to animation files.
pub struct UnitArt {
    files: GameFiles,
    /// `#ANIMNAME_...` keys of `Text/PediaIcons.txt` to folder names.
    anim_names: HashMap<String, String>,
    /// (unit type key, era key, animation) → file, cached.
    resolved: HashMap<(String, String, i32), Option<AnimFile>>,
    cursor: Option<Option<AnimFile>>,
    /// Files asked for by path, cached.
    by_path: HashMap<String, Option<AnimFile>>,
    /// Units' INI files, cached.
    inis: HashMap<String, Option<Ini>>,
    /// (INI file, animation) → file, cached (effects, §10.14).
    by_ini: HashMap<(String, i32), Option<AnimFile>>,
    smoke: Option<Vec<[u8; 4]>>,
    /// The movement LED's pixels (green, yellow, red), read once.
    led: Option<[[[u8; 4]; 36]; 3]>,
    /// Whether it reads what it has not resolved yet (else: as if it were
    /// not there, for now; see [`UnitArt::set_reading`]).
    reading: bool,
}

impl UnitArt {
    pub fn new(files: GameFiles) -> Self {
        let text = files.read("Text/PediaIcons.txt").map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
        let mut anim_names = HashMap::new();
        let mut lines = text.lines().map(str::trim);
        while let Some(line) = lines.next() {
            if let Some(key) = line.strip_prefix("#ANIMNAME_") {
                if let Some(value) = lines.next() {
                    anim_names.insert(key.to_owned(), value.to_owned());
                }
            }
        }
        Self { files, anim_names, resolved: HashMap::new(), cursor: None, by_path: HashMap::new(), inis: HashMap::new(), by_ini: HashMap::new(), smoke: None, led: None, reading: true }
    }

    /// The movement LED's 6×6 pixels in state `state` (0 green, 1 yellow,
    /// 2 red), as `Art/interface/MovementLED.pcx` has them (the description's
    /// `movement_led`: cells from (1, 1), 8 pixels apart, index 255
    /// transparent); without the file, a square of its colour.
    pub fn led(&mut self, state: usize) -> [[u8; 4]; 36] {
        const PLAIN: [[u8; 4]; 3] = [[0, 200, 0, 255], [200, 200, 0, 255], [200, 0, 0, 255]];
        let state = state.min(2);
        if self.led.is_none() && self.reading {
            let read = self.files.read("Art/interface/MovementLED.pcx").ok().and_then(|b| civ3_assets::pcx::decode(&b).ok());
            self.led = Some(std::array::from_fn(|k| std::array::from_fn(|p| match &read {
                Some(img) if img.width >= 1 + 14 * k as u32 + 6 && img.height >= 7 => {
                    let i = img.get(1 + 14 * k as u32 + (p % 6) as u32, 1 + (p / 6) as u32);
                    let c = img.palette.0[i as usize];
                    if i == 255 { [0; 4] } else { [c.0, c.1, c.2, 255] }
                }
                _ => PLAIN[k],
            })));
        }
        self.led.map_or([PLAIN[state]; 36], |l| l[state])
    }

    /// How the blit draws the smoke indices ([`SMOKE`], docs §10.14), as
    /// RGBA: the up to 16 entries of `Art/ExplosionPalette.pcx` that are not
    /// its blue filler (0, 0, 255), in palette order, each a grey `v` mixed
    /// over the background with alpha = its own index / 256 (jgl.dll builds
    /// a blend table per entry: `c' = (v·a + c·(256 − a)) / 256`). Empty
    /// without the file.
    pub fn smoke(&mut self) -> &[[u8; 4]] {
        if self.smoke.is_none() && self.reading {
            let entries = self
                .files
                .resolve(EXPLOSION_PALETTE)
                .ok()
                .and_then(|p| std::fs::File::open(p).ok())
                .and_then(|mut f| civ3_assets::pcx::read_palette_reader(&mut f).ok())
                .map(|pal| smoke_entries(&pal))
                .unwrap_or_default();
            self.smoke = Some(entries);
        }
        self.smoke.as_deref().unwrap_or_default()
    }

    /// The animation file the FLC animation of art `ini` (a game-relative
    /// INI file, e.g. `Art/Animations/Trajectory/Hit.ini` or a unit's)
    /// shows for `animation`, falling back to DEFAULT as the game does
    /// (docs §10.4, §10.14). The file names in the INI are relative to its
    /// folder.
    pub fn effect_file(&mut self, ini: &str, animation: i32) -> Option<&AnimFile> {
        let key = (ini.to_owned(), animation);
        if !self.by_ini.contains_key(&key) {
            if !self.reading {
                return None;
            }
            let found = self.ini_lookup(ini, animation).or_else(|| self.ini_lookup(ini, 1));
            self.by_ini.insert(key.clone(), found);
        }
        self.by_ini[&key].as_ref()
    }

    fn ini_lookup(&self, ini: &str, animation: i32) -> Option<AnimFile> {
        let text = Ini::parse_bytes(&self.files.read(ini).ok()?);
        let name = text.get("Animations", ANIMATION_NAMES.get(animation as usize)?)?.trim().replace('\\', "/");
        if name.is_empty() {
            return None;
        }
        let dir = ini.rfind('/').map_or("", |i| &ini[..=i]);
        // (Some name a file relative to the game's folders: `.\Art\...`.)
        let bare = name.trim_start_matches("./");
        AnimFile::read(&self.files, &format!("{dir}{name}")).or_else(|| AnimFile::read(&self.files, bare))
    }

    /// Whether it may read files: off, it answers from what it has
    /// resolved only (what it has not is missing for now, not for good):
    /// the publisher's thread reads no art while another thread resolves
    /// the art a new world needs (`crate::preview::Previews`).
    pub fn set_reading(&mut self, on: bool) {
        self.reading = on;
    }

    /// Entry `index` of colour table `table` (`ntpNN.pcx`).
    pub fn table_color(&self, table: i32, index: usize) -> Option<[u8; 3]> {
        let path = self.files.resolve(&format!("Art/Units/Palettes/ntp{table:02}.pcx")).ok()?;
        let mut file = std::fs::File::open(path).ok()?;
        let c = civ3_assets::pcx::read_palette_reader(&mut file).ok()?.0[index.min(255)];
        Some([c.0, c.1, c.2])
    }

    /// The selection cursor's animation file.
    pub fn cursor(&mut self) -> Option<&AnimFile> {
        if self.cursor.is_none() && self.reading {
            self.cursor = Some(AnimFile::read(&self.files, CURSOR_FLC));
        }
        self.cursor.as_ref().and_then(Option::as_ref)
    }

    /// The animation file a unit of type `type_key` (`PRTO_...`) shows for
    /// `animation` in `era_key`, falling back to DEFAULT.
    /// The animation file at `path` (e.g. one the game draws in a panel).
    pub fn file_at(&mut self, path: &str) -> Option<&AnimFile> {
        if !self.reading && !self.by_path.contains_key(path) {
            return None;
        }
        let files = &self.files;
        self.by_path.entry(path.to_owned()).or_insert_with(|| AnimFile::read(files, path)).as_ref()
    }

    pub fn file(&mut self, type_key: &str, era_key: &str, animation: i32) -> Option<&AnimFile> {
        let key = (type_key.to_owned(), era_key.to_owned(), animation);
        if !self.reading && !self.resolved.contains_key(&key) {
            return None;
        }
        if !self.resolved.contains_key(&key) {
            let found = self.lookup(type_key, era_key, animation).or_else(|| self.lookup(type_key, era_key, 1));
            self.resolved.insert(key.clone(), found);
        }
        self.resolved[&key].as_ref()
    }

    /// The INI file of unit type `type_key`'s art in `era_key` (§10.4).
    pub fn unit_ini(&self, type_key: &str, era_key: &str) -> Option<String> {
        let name = self.anim_names.get(&format!("{type_key}_{era_key}")).or_else(|| self.anim_names.get(type_key))?;
        Some(format!("Art/Units/{name}/{name}.INI"))
    }

    fn lookup(&mut self, type_key: &str, era_key: &str, animation: i32) -> Option<AnimFile> {
        let ini_path = self.unit_ini(type_key, era_key)?;
        let name = ini_path.split('/').nth(2)?.to_owned();
        let files = &self.files;
        let ini = self.inis.entry(ini_path).or_insert_with_key(|p| files.read(p).ok().map(|b| Ini::parse_bytes(&b))).as_ref()?;
        let file = ini.get("Animations", ANIMATION_NAMES.get(animation as usize)?)?.trim();
        if file.is_empty() {
            return None;
        }
        let path = format!("Art/Units/{name}/{file}");
        let files = &self.files;
        self.by_path.entry(path).or_insert_with_key(|p| AnimFile::read(files, p)).clone()
    }
}

/// The smoke colours (see [`UnitArt::smoke`]) of an explosion palette.
pub fn smoke_entries(palette: &civ3_assets::Palette) -> Vec<[u8; 4]> {
    (0..256u32)
        .filter_map(|i| {
            let c = palette.0[i as usize];
            ((c.0, c.1, c.2) != (0, 0, 255)).then_some([c.0, c.1, c.2, i as u8])
        })
        .take(SMOKE.len())
        .collect()
}

/// The colours unit art is drawn in: a colour table (`ntpNN.pcx`, palette
/// entries 0..63), and for an army's own art also entries 64..127 (§10.11):
/// the first 16 colours of its table, repeated, the first `members`·16 of
/// them overwritten from table `first_civ_table` (the game reads civ 0's).
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Recolor {
    pub table: i32,
    /// First civ table, filled slots, and real owner table for the flags.
    pub army: Option<(i32, u8, i32)>,
}

impl Recolor {
    pub fn civ(table: i32) -> Recolor {
        Recolor { table, army: None }
    }

    /// Base row shared by the tables-only and pixel compilers.
    pub fn palette(&self) -> String {
        format!("ntp@{}", self.table)
    }

    /// Army flag colours are baked into a separate image's own palette.
    pub fn art_kind(&self) -> String {
        match self.army {
            Some((first, members, owner)) => format!("#army{owner}a{first}x{members}"),
            None => String::new(),
        }
    }
}

/// The unit art a world needs: animation files and, per file, the colours
/// it is drawn in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Needed {
    pub files: BTreeMap<String, (AnimFile, BTreeSet<Recolor>)>,
    /// Colour tables of city-site previews, with their entry 66 (§10.9).
    pub site_colors: BTreeMap<i32, [u8; 3]>,
    /// Animations drawn in their own colours, without shadow (leader
    /// heads): sprites `Flc@<file>/<chunk>`. Only those shown (they are
    /// big).
    pub plain: BTreeMap<String, AnimFile>,
    /// Files of which only some frames are drawn (units standing still,
    /// [`Needed::still`]): those chunks, the only ones made. A file not
    /// listed is made whole.
    pub stills: BTreeMap<String, BTreeSet<u32>>,
    /// Animations drawn besides units (explosions, smoke, bombs: §10.14),
    /// in their own colours: sprites `EffectArt@<file>/<chunk>` and their
    /// shadows `EffectShadow@<file>/<chunk>`.
    pub effects: BTreeMap<String, AnimFile>,
    /// Palette metadata retained for request identity. Actual smoke pixels
    /// are loaded separately from the source palette, never guessed from red placeholders.
    pub smoke: Vec<[u8; 4]>,
}

fn era_key(world: &Civ3World, civ: i32) -> &str {
    let era = world.eras.get(civ.max(0) as usize).copied().unwrap_or(0);
    world.era_keys.get(era.max(0) as usize).map_or("", String::as_str)
}

fn colors(world: &Civ3World, civ: i32) -> i32 {
    world.color_tables.get(civ.max(0) as usize).copied().unwrap_or(0)
}

/// The civ whose colours unit `u` (an army: also its member) is drawn in
/// (§10.2 step 2): its owner's, or the barbarians' (civ 0) for a unit of
/// hidden nationality (`UTA_Hidden_Nationality`) another real civ looks
/// at, unless the debug mode shows everything.
fn color_civ(world: &Civ3World, u: &Civ3Unit) -> i32 {
    let abilities = world.unit_type_stats.get(u.unit_type.max(0) as usize).map_or(0, |s| s[6]);
    let hidden = abilities >> civ3_sys::layout::UTA_HIDDEN_NATIONALITY & 1 != 0;
    if hidden && world.player > 0 && world.player != u.civ && world.debug_mode_bits & 8 == 0 { 0 } else { u.civ }
}

/// The member an army shows (§10.11), if `u` is an army with members.
fn army_member<'w>(world: &'w Civ3World, u: &Civ3Unit) -> Option<&'w Civ3Unit> {
    let id = u.army_member?;
    world.army_members.iter().find(|m| m.id == id)
}

/// Whether unit `u` is an army (`UTA_Army`, §10.11).
fn is_army(world: &Civ3World, u: &Civ3Unit) -> bool {
    world.unit_type_stats.get(u.unit_type.max(0) as usize).is_some_and(|s| s[6] >> UTA_ARMY & 1 != 0)
}

/// The colours of an army's own art (§10.11): `Unit_draw` recolours
/// entries 64..127 of every army's art (0x5CBD25, empty ones too), and an
/// army with members has the first `members`·16 of them overwritten from
/// civ 0's table (0x5CC2C1).
fn army_recolor(world: &Civ3World, u: &Civ3Unit) -> Recolor {
    let members = if u.army_member.is_some() { u.army_size.clamp(0, 4) } else { 0 };
    Recolor { table: colors(world, color_civ(world, u)), army: Some((colors(world, 0), members as u8, colors(world, u.civ))) }
}

/// The colours unit `u`'s own art is drawn in: an army's (§10.11), or its
/// colour civ's table.
fn own_recolor(world: &Civ3World, u: &Civ3Unit) -> Recolor {
    if is_army(world, u) { army_recolor(world, u) } else { Recolor::civ(colors(world, color_civ(world, u))) }
}

/// Scientific leaders use the type's SCI variant instead of its era art.
fn unit_art_key<'w>(world: &'w Civ3World, unit: &Civ3Unit) -> Option<std::borrow::Cow<'w, str>> {
    let key = world.unit_type_keys.get(unit.unit_type.max(0) as usize)?;
    let leader = world.unit_type_stats.get(unit.unit_type.max(0) as usize).is_some_and(|s| s[6] & (1 << 0x13) != 0);
    Some(if leader && unit.leader_kind == 2 { format!("{key}_SCI").into() } else { key.as_str().into() })
}

/// The era key of civ `civ`'s era (`ERAS_...`).
pub fn era_of(world: &Civ3World, civ: i32) -> &str {
    era_key(world, civ)
}

/// Civ `civ`'s colour table.
pub fn colors_of(world: &Civ3World, civ: i32) -> i32 {
    colors(world, civ)
}

/// The colours unit `u`'s own art is drawn in (an army's, §10.11).
pub fn recolor_of(world: &Civ3World, u: &Civ3Unit) -> Recolor {
    own_recolor(world, u)
}

/// The member an army shows, if `u` is an army with members.
pub fn member_of<'w>(world: &'w Civ3World, u: &Civ3Unit) -> Option<&'w Civ3Unit> {
    army_member(world, u)
}

impl Needed {
    /// The animations the world's units show now, plus each type's DEFAULT
    /// (what idle units return to), in the colours of the civs showing
    /// them. Other animations are made ahead (`crate::preload`), or added
    /// when a unit starts them.
    pub fn of(world: &Civ3World, art: &mut UnitArt) -> Needed {
        let mut out = Needed { smoke: art.smoke().to_vec(), ..Needed::default() };
        if let Some(cursor) = art.cursor() {
            out.files.insert(cursor.path.clone(), (cursor.clone(), [Recolor::civ(colors(world, world.player))].into()));
        }
        let mut add = |u: &Civ3Unit, civ: i32, recolor: Recolor, art: &mut UnitArt| {
            let Some(type_key) = unit_art_key(world, u) else { return };
            for animation in [1, u.animation] {
                if let Some(file) = art.file(&type_key, era_key(world, civ), animation) {
                    out.files.entry(file.path.clone()).or_insert_with(|| (file.clone(), BTreeSet::new())).1.insert(recolor);
                }
            }
        };
        for u in &world.units {
            match army_member(world, u) {
                Some(member) => {
                    add(u, u.civ, army_recolor(world, u), art);
                    add(member, u.civ, Recolor::civ(colors(world, color_civ(world, u))), art);
                }
                None => add(u, u.civ, own_recolor(world, u), art),
            }
        }
        for e in crate::effects::drawn(world) {
            out.add_effect(art, &e.ini, e.animation);
        }
        for table in crate::city_site::needed(world) {
            if let Some(rgb) = art.table_color(table, 66) {
                out.site_colors.insert(table, rgb);
            }
        }
        out
    }

    /// What [`Needed::of`] says, for units that stand still: of their
    /// animations only the frame each unit shows (the many units of a whole
    /// scenario would otherwise bring all of theirs: eight directions of
    /// every animation, in every owner's colours).
    pub fn still(world: &Civ3World, art: &mut UnitArt) -> Needed {
        let mut out = Needed::of(world, art);
        // (An army's member too, in its army's era, as `pieces` draws it.)
        let shown = world.units.iter().flat_map(|u| std::iter::once((u, u.civ)).chain(army_member(world, u).map(|m| (m, u.civ))));
        for (u, civ) in shown {
            let Some(key) = unit_art_key(world, u) else { continue };
            let Some(file) = art.file(&key, era_key(world, civ), u.animation) else { continue };
            let block = DIRECTION_BLOCK.get(u.direction.max(0) as usize).copied().unwrap_or(2);
            let chunk = (block * (file.frames_per_direction + 1) + u.frame.max(0) as u32).min(file.chunks.saturating_sub(1));
            out.stills.entry(file.path.clone()).or_default().insert(chunk);
        }
        out
    }

    /// Whether everything `other` needs is already here.
    pub fn covers(&self, other: &Needed) -> bool {
        // (A file made whole has every frame; one made in part the frames
        // listed.)
        let frames = |p: &String| match (self.stills.get(p), other.stills.get(p)) {
            (None, _) => true,
            (Some(mine), Some(theirs)) => theirs.is_subset(mine),
            (Some(_), None) => false,
        };
        other.files.iter().all(|(p, (_, c))| self.files.get(p).is_some_and(|(_, mine)| c.is_subset(mine)) && frames(p))
            && other.site_colors.keys().all(|c| self.site_colors.contains_key(c))
            && other.plain.keys().all(|p| self.plain.contains_key(p))
            && other.effects.keys().all(|p| self.effects.contains_key(p))
            && (other.smoke.is_empty() || other.smoke == self.smoke)
    }

    /// Adds the file the animation of art `ini` shows for `animation`, as
    /// effect art (§10.14).
    pub fn add_effect(&mut self, art: &mut UnitArt, ini: &str, animation: i32) {
        if let Some(file) = art.effect_file(ini, animation) {
            self.effects.entry(file.path.clone()).or_insert_with(|| file.clone());
        }
    }

    /// Animation file `path` in its own colours (replacing those before:
    /// only the ones shown are kept).
    pub fn set_plain(&mut self, art: &mut UnitArt, paths: &[String]) {
        self.plain = paths.iter().filter_map(|p| art.file_at(p).map(|f| (f.path.clone(), f.clone()))).collect();
    }

    /// Adds animation file `path` in colour table `table`.
    pub fn add_file(&mut self, art: &mut UnitArt, path: &str, table: i32) {
        if let Some(file) = art.file_at(path) {
            self.stills.remove(&file.path);
            self.files.entry(file.path.clone()).or_insert_with(|| (file.clone(), BTreeSet::new())).1.insert(Recolor::civ(table));
        }
    }

    pub fn merge(&mut self, other: &Needed) {
        for p in other.files.keys() {
            let mine_whole = self.files.contains_key(p) && !self.stills.contains_key(p);
            match other.stills.get(p) {
                _ if mine_whole => {}
                None => drop(self.stills.remove(p)),
                Some(theirs) => self.stills.entry(p.clone()).or_default().extend(theirs),
            }
        }
        for (p, (f, c)) in &other.files {
            self.files.entry(p.clone()).or_insert_with(|| (f.clone(), BTreeSet::new())).1.extend(c);
        }
        self.site_colors.extend(other.site_colors.iter().map(|(k, v)| (*k, *v)));
        self.plain.extend(other.plain.iter().map(|(k, v)| (k.clone(), v.clone())));
        self.effects.extend(other.effects.iter().map(|(k, v)| (k.clone(), v.clone())));
        if !other.smoke.is_empty() {
            self.smoke.clone_from(&other.smoke);
        }
    }

    /// What this needs that `other` does not have.
    pub fn minus(&self, other: &Needed) -> Needed {
        let mut out = Needed { smoke: self.smoke.clone(), ..Needed::default() };
        for (p, (f, c)) in &self.files {
            // (Frames `other` lacks: a file it has in part, wanted whole or
            // with other frames, goes again, in all its colours.)
            let frames_lacking = other.files.contains_key(p)
                && match (self.stills.get(p), other.stills.get(p)) {
                    (_, None) => false,
                    (None, Some(_)) => true,
                    (Some(mine), Some(theirs)) => !mine.is_subset(theirs),
                };
            let new: BTreeSet<Recolor> = match other.files.get(p) {
                _ if frames_lacking => c.clone(),
                Some((_, theirs)) => c.difference(theirs).copied().collect(),
                None => c.clone(),
            };
            if !new.is_empty() {
                out.files.insert(p.clone(), (f.clone(), new));
                if let Some(s) = self.stills.get(p) {
                    out.stills.insert(p.clone(), s.clone());
                }
            }
        }
        out.site_colors = self.site_colors.iter().filter(|(k, _)| !other.site_colors.contains_key(k)).map(|(k, v)| (*k, *v)).collect();
        out.plain = self.plain.iter().filter(|(k, _)| !other.plain.contains_key(*k)).map(|(k, v)| (k.clone(), v.clone())).collect();
        out.effects = self.effects.iter().filter(|(k, _)| !other.effects.contains_key(*k)).map(|(k, v)| (k.clone(), v.clone())).collect();
        out
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.site_colors.is_empty() && self.plain.is_empty() && self.effects.is_empty()
    }

    /// Pixels of art this describes (RGBA bytes: every frame of every file
    /// in every colouring and its shadow), for budgeting.
    pub fn bytes(&self) -> u64 {
        let frames = |f: &AnimFile| f.chunks as u64 * f.size.0 as u64 * f.size.1 as u64 * 4;
        self.files.values().map(|(f, c)| frames(f) * (c.len() as u64 + 2)).sum::<u64>() + self.plain.values().map(frames).sum::<u64>() + 3 * self.effects.values().map(frames).sum::<u64>()
    }

    /// The description entries of this art as an addition to art that
    /// has the unit HUD's already (see [`Needed::description`]).
    pub fn addition(&self) -> String {
        self.entries(false)
    }

    /// Render description entries for this art: sprites
    /// `UnitArt@<file>/<chunk>` (indexed, its indices 0..63 remapped: drawn
    /// in the colours a draw picks, [`Recolor::palette`]; an army's own art
    /// `UnitArt@<file>#army<table>a<first>x<members>/<chunk>`) and
    /// `UnitShadow@<file>/<chunk>`, per direction block the animations
    /// `UnitAnim@<file>[#army]/<block>` and `UnitShadowAnim@<file>/<block>`,
    /// the HUD's art ([`hud`]). One copy of
    /// each file's art serves every nation.
    pub fn description(&self) -> String {
        self.entries(true)
    }

    /// [`Needed::description`], with the HUD's art or without.
    fn entries(&self, with_hud: bool) -> String {
        let mut out = String::from("\n# Unit art (generated, docs §10).\n");
        let all: Vec<String> = (0..256).map(|i| i.to_string()).collect();
        let body_transparent = format!("[{}, 255]", (224..=254).map(|i: u32| i.to_string()).collect::<Vec<_>>().join(", "));
        // A shadow image: the indices in `shades` darkening by `i − 239`
        // sixteenths, everything else transparent.
        let shadow_options = |shades: std::ops::RangeInclusive<u32>| {
            let transparent: Vec<&str> = all.iter().enumerate().filter(|(i, _)| !shades.contains(&(*i as u32))).map(|(_, s)| s.as_str()).collect();
            let rgba: Vec<String> = shades.map(|i| format!("{i} = [{}, 0, 0, 255]", i - 239)).collect();
            format!("transparent = [{}]\nrgba = {{ {} }}", transparent.join(", "), rgba.join(", "))
        };
        let shade_options = shadow_options(SHADES);
        // The smoke indices: translucent (§10.14).
        let smoke = format!("transparent = [{}]\npalette_alpha = {{ source = {}, first = 224, count = 16, skip = [0, 0, 255] }}\n", all.join(", "), toml_str(EXPLOSION_PALETTE));
        for (n, (path, (file, colors))) in self.files.iter().enumerate() {
            let source = toml_str(path);
            // Every frame (chunk) of the file, one sprite each (of a file drawn
            // still, the frames shown).
            let made = |k: &u32| self.stills.get(path).is_none_or(|s| s.contains(k));
            let sheets = |out: &mut String, image: &str, group: &str| match self.stills.get(path) {
                None => {
                    let _ = writeln!(
                        out,
                        "[sheets.\"{image}\"]\nimage = \"{image}\"\nall_frames = true\ncell = [{}, {}]\nanchor = [{}, {}]\ngroup = {}\n",
                        file.size.0,
                        file.size.1,
                        file.anchor.0,
                        file.anchor.1,
                        toml_str(group)
                    );
                }
                Some(frames) => {
                    for k in frames {
                        let _ = writeln!(
                            out,
                            "[sheets.\"{image}_{k}\"]\nimage = \"{image}\"\nframe = {k}\ncell = [{}, {}]\nanchor = [{}, {}]\ngroup = {}\nfirst_index = {k}\n",
                            file.size.0,
                            file.size.1,
                            file.anchor.0,
                            file.anchor.1,
                            toml_str(group)
                        );
                    }
                }
            };
            // Per direction block, its frames (the ring frame last, §10.4) as
            // one animation, for the unit layers (a cell's phase is the frame).
            // The selection cursor's leaves its ring frame out: it runs on the
            // renderer's clock through the frames the game cycles (0x4058E0:
            // its frame count; the ring frame never shows).
            let shown = if path == CURSOR_FLC { file.frames_per_direction } else { file.frames_per_direction + 1 };
            let blocks = |out: &mut String, set: &str, sprite: &str| {
                let per = file.frames_per_direction + 1;
                for b in 0..file.chunks.div_ceil(per) {
                    let frames: Vec<String> = (b * per..(b * per + shown).min(file.chunks)).filter(made).map(|k| toml_str(&format!("{sprite}/{k}"))).collect();
                    if frames.is_empty() {
                        continue;
                    }
                    let _ = writeln!(out, "[sets.{}]\nframes = [{}]\n", toml_str(&format!("{set}/{b}")), frames.join(", "));
                }
            };
            let shadow = format!("unitshadow{n}");
            // (Of a file drawn still, only its frames shown are made.)
            let only = self.stills.get(path).map_or(String::new(), |s| format!("frames = [{}]\n", s.iter().map(u32::to_string).collect::<Vec<_>>().join(", ")));
            let _ = writeln!(out, "[images.{shadow}]\nsource = {source}\n{only}{shade_options}\n");
            sheets(&mut out, &shadow, &format!("UnitShadow@{path}"));
            blocks(&mut out, &format!("UnitShadowAnim@{path}"), &format!("UnitShadow@{path}"));
            let smoke_image = format!("unitsmoke{n}");
            let _ = writeln!(out, "[images.{smoke_image}]\nsource = {source}\n{only}{smoke}");
            sheets(&mut out, &smoke_image, &format!("UnitSmoke@{path}"));
            blocks(&mut out, &format!("UnitSmokeAnim@{path}"), &format!("UnitSmoke@{path}"));
            let kinds: BTreeSet<Recolor> = colors.iter().map(|c| Recolor { table: 0, ..*c }).collect();
            for color in kinds {
                let kind = color.art_kind();
                let image = format!("unit{n}{kind}");
                let _ = writeln!(out, "[images.{}]\nsource = {source}\n{only}remap = [0, 64]\ntransparent = {body_transparent}\n", toml_str(&image));
                if let Some((first, members, owner)) = color.army {
                    // Growth-added named rows differ in tables-only builds.
                    let entries = |filled: bool| (64..128u32)
                        .filter(|i| ((*i - 64) / 16 < u32::from(members)) == filled)
                        .map(|i| format!("{i} = {}", i % 16)).collect::<Vec<_>>().join(", ");
                    let _ = writeln!(out, "palette = \"Art/Units/Palettes/ntp{first:02}.pcx\"\npalette_range = [0, 0]\npalette_map = {{ {} }}\npalette2 = \"Art/Units/Palettes/ntp{:02}.pcx\"\npalette2_map = {{ {} }}\n", entries(true), owner, entries(false));
                }
                sheets(&mut out, &image, &format!("UnitArt@{path}{kind}"));
                blocks(&mut out, &format!("UnitAnim@{path}{kind}"), &format!("UnitArt@{path}{kind}"));
            }
        }
        // In the file's own colours, frames at their top-left.
        for (n, (path, file)) in self.plain.iter().enumerate() {
            let image = format!("flc{n}");
            let _ = writeln!(out, "[images.{image}]\nsource = {}\n", toml_str(path));
            let _ = writeln!(
                out,
                "[sheets.\"{image}\"]\nimage = \"{image}\"\nall_frames = true\ncell = [{}, {}]\ngroup = {}\n",
                file.size.0,
                file.size.1,
                toml_str(&format!("Flc@{path}"))
            );
        }
        // Effects (§10.14): in the file's own colours, smoke translucent,
        // their shadows apart (as a unit's); the frame's sprite is drawn.
        for (n, (path, file)) in self.effects.iter().enumerate() {
            let source = toml_str(path);
            let sheet = |out: &mut String, image: &str, group: &str| {
                let _ = writeln!(
                    out,
                    "[sheets.\"{image}\"]\nimage = \"{image}\"\nall_frames = true\ncell = [{}, {}]\nanchor = [{}, {}]\ngroup = {}\n",
                    file.size.0,
                    file.size.1,
                    file.anchor.0,
                    file.anchor.1,
                    toml_str(group)
                );
            };
            let image = format!("effect{n}");
            let _ = writeln!(out, "[images.{image}]\nsource = {source}\ntransparent = {body_transparent}\n");
            sheet(&mut out, &image, &format!("EffectArt@{path}"));
            let smoke_image = format!("effectsmoke{n}");
            let _ = writeln!(out, "[images.{smoke_image}]\nsource = {source}\n{smoke}");
            sheet(&mut out, &smoke_image, &format!("EffectSmoke@{path}"));
            let shadow = format!("effectshadow{n}");
            let _ = writeln!(out, "[images.{shadow}]\nsource = {source}\n{shade_options}\n");
            sheet(&mut out, &shadow, &format!("EffectShadow@{path}"));
        }
        let sites: Vec<(i32, [u8; 3])> = self.site_colors.iter().map(|(k, v)| (*k, *v)).collect();
        if with_hud || !sites.is_empty() {
            out.push_str(&crate::city_site::description(&sites));
        }
        if with_hud {
            out.push_str(&hud::description());
        }
        out
    }

    /// Populates `out` directly with the same unit, plain, effect, and
    /// city-site entries as [`Needed::addition`], avoiding TOML formatting
    /// and parsing overhead.
    pub fn addition_into(&self, out: &mut render_desc::Addition) {
        let all_256: Vec<toml::Value> = (0..256i64).map(toml::Value::Integer).collect();
        let body_transparent = toml::Value::Array(
            (224..=254i64)
                .chain(std::iter::once(255i64))
                .map(toml::Value::Integer)
                .collect(),
        );
        let mut shade_options = toml::Table::new();
        shade_options.insert(
            "transparent".into(),
            toml::Value::Array(
                (0..256u32)
                    .filter(|i| !SHADES.contains(i))
                    .map(|i| toml::Value::Integer(i64::from(i)))
                    .collect(),
            ),
        );
        let mut shade_rgba = toml::Table::new();
        for i in SHADES {
            shade_rgba.insert(
                i.to_string(),
                toml::Value::Array(vec![
                    toml::Value::Integer(i64::from(i - 239)),
                    toml::Value::Integer(0),
                    toml::Value::Integer(0),
                    toml::Value::Integer(255),
                ]),
            );
        }
        shade_options.insert("rgba".into(), toml::Value::Table(shade_rgba));

        let mut smoke_options = toml::Table::new();
        smoke_options.insert("transparent".into(), toml::Value::Array(all_256));
        let mut smoke_pa = toml::Table::new();
        smoke_pa.insert("source".into(), toml::Value::String(EXPLOSION_PALETTE.to_owned()));
        smoke_pa.insert("first".into(), toml::Value::Integer(224));
        smoke_pa.insert("count".into(), toml::Value::Integer(16));
        smoke_pa.insert(
            "skip".into(),
            toml::Value::Array(vec![
                toml::Value::Integer(0),
                toml::Value::Integer(0),
                toml::Value::Integer(255),
            ]),
        );
        smoke_options.insert("palette_alpha".into(), toml::Value::Table(smoke_pa));

        let remap_val = toml::Value::Array(vec![toml::Value::Integer(0), toml::Value::Integer(64)]);

        for (n, (path, (file, colors))) in self.files.iter().enumerate() {
            let stills = self.stills.get(path);
            let only_frames_val: Option<toml::Value> = stills.map(|s| {
                toml::Value::Array(s.iter().map(|&k| toml::Value::Integer(i64::from(k))).collect())
            });
            let push_sheets = |out: &mut render_desc::Addition, image: &str, group: &str| match stills {
                None => {
                    out.sheets.insert(
                        image.to_owned(),
                        render_desc::SheetDesc {
                            image: image.to_owned(),
                            all_frames: true,
                            cell: [file.size.0, file.size.1],
                            anchor: [file.anchor.0, file.anchor.1],
                            group: Some(group.to_owned()),
                            ..Default::default()
                        },
                    );
                }
                Some(frames) => {
                    for &k in frames {
                        out.sheets.insert(
                            format!("{image}_{k}"),
                            render_desc::SheetDesc {
                                image: image.to_owned(),
                                frame: k as usize,
                                cell: [file.size.0, file.size.1],
                                anchor: [file.anchor.0, file.anchor.1],
                                group: Some(group.to_owned()),
                                first_index: k,
                                ..Default::default()
                            },
                        );
                    }
                }
            };
            let shown = if path == CURSOR_FLC { file.frames_per_direction } else { file.frames_per_direction + 1 };
            let push_blocks = |out: &mut render_desc::Addition, set: &str, sprite: &str| {
                let per = file.frames_per_direction + 1;
                for b in 0..file.chunks.div_ceil(per) {
                    let frames: Vec<String> = (b * per..(b * per + shown).min(file.chunks))
                        .filter(|k| stills.is_none_or(|s| s.contains(k)))
                        .map(|k| format!("{sprite}/{k}"))
                        .collect();
                    if frames.is_empty() {
                        continue;
                    }
                    out.sets.insert(
                        format!("{set}/{b}"),
                        render_desc::SetDesc {
                            frames,
                            blend: render_desc::BlendDesc::Alpha,
                        },
                    );
                }
            };

            let shadow = format!("unitshadow{n}");
            let mut sh_opts = shade_options.clone();
            if let Some(ref f) = only_frames_val {
                sh_opts.insert("frames".into(), f.clone());
            }
            out.images.insert(
                shadow.clone(),
                render_desc::ImageDesc { source: path.clone(), options: sh_opts },
            );
            push_sheets(out, &shadow, &format!("UnitShadow@{path}"));
            push_blocks(out, &format!("UnitShadowAnim@{path}"), &format!("UnitShadow@{path}"));

            let smoke_image = format!("unitsmoke{n}");
            let mut sm_opts = smoke_options.clone();
            if let Some(ref f) = only_frames_val {
                sm_opts.insert("frames".into(), f.clone());
            }
            out.images.insert(
                smoke_image.clone(),
                render_desc::ImageDesc { source: path.clone(), options: sm_opts },
            );
            push_sheets(out, &smoke_image, &format!("UnitSmoke@{path}"));
            push_blocks(out, &format!("UnitSmokeAnim@{path}"), &format!("UnitSmoke@{path}"));

            let kinds: BTreeSet<Recolor> = colors.iter().map(|c| Recolor { table: 0, ..*c }).collect();
            for color in kinds {
                let kind = color.art_kind();
                let image = format!("unit{n}{kind}");
                let mut opts = toml::Table::new();
                if let Some(ref f) = only_frames_val {
                    opts.insert("frames".into(), f.clone());
                }
                opts.insert("remap".into(), remap_val.clone());
                opts.insert("transparent".into(), body_transparent.clone());
                if let Some((first, members, owner)) = color.army {
                    opts.insert(
                        "palette".into(),
                        toml::Value::String(format!("Art/Units/Palettes/ntp{first:02}.pcx")),
                    );
                    opts.insert(
                        "palette_range".into(),
                        toml::Value::Array(vec![toml::Value::Integer(0), toml::Value::Integer(0)]),
                    );
                    let mut map1 = toml::Table::new();
                    let mut map2 = toml::Table::new();
                    for i in 64..128u32 {
                        let v = toml::Value::Integer(i64::from(i % 16));
                        if (i - 64) / 16 < u32::from(members) {
                            map1.insert(i.to_string(), v);
                        } else {
                            map2.insert(i.to_string(), v);
                        }
                    }
                    opts.insert("palette_map".into(), toml::Value::Table(map1));
                    opts.insert(
                        "palette2".into(),
                        toml::Value::String(format!("Art/Units/Palettes/ntp{owner:02}.pcx")),
                    );
                    opts.insert("palette2_map".into(), toml::Value::Table(map2));
                }
                out.images.insert(
                    image.clone(),
                    render_desc::ImageDesc { source: path.clone(), options: opts },
                );
                push_sheets(out, &image, &format!("UnitArt@{path}{kind}"));
                push_blocks(out, &format!("UnitAnim@{path}{kind}"), &format!("UnitArt@{path}{kind}"));
            }
        }
        for (n, (path, file)) in self.plain.iter().enumerate() {
            let image = format!("flc{n}");
            out.images.insert(
                image.clone(),
                render_desc::ImageDesc { source: path.clone(), options: toml::Table::new() },
            );
            out.sheets.insert(
                image.clone(),
                render_desc::SheetDesc {
                    image,
                    all_frames: true,
                    cell: [file.size.0, file.size.1],
                    group: Some(format!("Flc@{path}")),
                    ..Default::default()
                },
            );
        }
        for (n, (path, file)) in self.effects.iter().enumerate() {
            let push_sheet = |out: &mut render_desc::Addition, image: &str, group: &str| {
                out.sheets.insert(
                    image.to_owned(),
                    render_desc::SheetDesc {
                        image: image.to_owned(),
                        all_frames: true,
                        cell: [file.size.0, file.size.1],
                        anchor: [file.anchor.0, file.anchor.1],
                        group: Some(group.to_owned()),
                        ..Default::default()
                    },
                );
            };
            let image = format!("effect{n}");
            let mut opts = toml::Table::new();
            opts.insert("transparent".into(), body_transparent.clone());
            out.images.insert(
                image.clone(),
                render_desc::ImageDesc { source: path.clone(), options: opts },
            );
            push_sheet(out, &image, &format!("EffectArt@{path}"));

            let smoke_image = format!("effectsmoke{n}");
            out.images.insert(
                smoke_image.clone(),
                render_desc::ImageDesc { source: path.clone(), options: smoke_options.clone() },
            );
            push_sheet(out, &smoke_image, &format!("EffectSmoke@{path}"));

            let shadow = format!("effectshadow{n}");
            out.images.insert(
                shadow.clone(),
                render_desc::ImageDesc { source: path.clone(), options: shade_options.clone() },
            );
            push_sheet(out, &shadow, &format!("EffectShadow@{path}"));
        }
        let sites: Vec<(i32, [u8; 3])> = self.site_colors.iter().map(|(k, v)| (*k, *v)).collect();
        if !sites.is_empty() {
            crate::city_site::addition_into(&sites, out);
        }
    }
}

fn toml_str(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// `P_SHOW_TEAM_COLOR_DISC`.
const SHOW_TEAM_COLOR_DISC: u32 = 0x800;

/// Where the selected unit stands (its tile centre, or where it is on its
/// way), if one is selected and shown.
pub fn focus(world: &Civ3World) -> Option<(i32, i32)> {
    // Cursor blinking changes its artwork, not the selected point of interest.
    // Older trace files carry only selection, so retain that fallback.
    let id = world.current_unit.or_else(|| world.selection.map(|(id, _)| id))?;
    world.units.iter().find(|u| u.id == id && u.visible).map(|u| u.pixel)
}

/// Where the publisher draws unit `u` given the slides (`place_sliding`):
/// a sliding unit on the tile the game has it on, one held at the end of
/// its way there, any other where the game has it.
fn drawn_at(u: &Civ3Unit, sliding: &HashMap<i32, crate::unit_slides::Shown>) -> (i32, i32) {
    match sliding.get(&u.id) {
        Some(crate::unit_slides::Shown::Sliding { .. }) => (64 * u.x + 64, 32 * u.y + 32),
        Some(&crate::unit_slides::Shown::Held(at)) => at,
        None => u.pixel,
    }
}

/// The selected unit, drawn to be moved on its walks (`place_sliding`).
pub fn selected(world: &Civ3World) -> Option<i32> {
    world.current_unit.or_else(|| world.selection.map(|(id, _)| id))
}

/// Where the marker over the selected unit is: where the publisher draws
/// it, moved as the renderer moves the unit along its walk (`key`). The
/// marker follows that rather than [`focus`] (the game's own steps).
pub fn focus_motion(world: &Civ3World, sliding: &HashMap<i32, crate::unit_slides::Shown>) -> Option<scene::FocusMotion> {
    let id = selected(world)?;
    let u = world.units.iter().find(|u| u.id == id && u.visible)?;
    Some(scene::FocusMotion { key: id as u32, from: drawn_at(u, sliding) })
}

/// The layers a tile's units are drawn on (civ3.toml), one set per unit
/// the tile shows, in drawing order: the animator draws a tile's units one
/// after the other, at most two (a moving unit over the one under it,
/// §10.2).
pub const SLOTS: [&str; 2] = ["unit", "unit_over"];

/// What `Unit_draw` puts on the map for one unit, in its order (§10.2):
/// each is a layer of a slot (`<slot>_<part>`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Part {
    Disc,
    /// Our ring around a foreign unit's disc (`crate::rings`).
    Ring,
    Cursor,
    /// An army's own (banner) art, beside the member it shows (§10.11).
    Banner,
    Shadow,
    Body,
    Bar,
    Frame,
    Led,
    Stack,
}

impl Part {
    fn layer(self) -> &'static str {
        match self {
            Part::Disc => "disc",
            Part::Ring => "ring",
            Part::Cursor => "cursor",
            Part::Banner => "banner",
            Part::Shadow => "shadow",
            Part::Body => "body",
            Part::Bar => "hud_bar",
            Part::Frame => "hud_frame",
            Part::Led => "hud_led",
            Part::Stack => "hud_stack",
        }
    }

    /// The layer's offset from its cell's origin (the tile box's top-left,
    /// civ3.toml): where [`Piece::at`] is for a unit at its tile's centre.
    /// The disc's box is the tile's, the HUD's origin 32 px left of and
    /// above the unit's anchor (zoomed out 16: the layer offset is halved,
    /// the HUD's sprites keep their size and anchors, §10.2).
    fn origin(self) -> (i32, i32) {
        match self {
            Part::Disc | Part::Ring => (0, 0),
            Part::Cursor | Part::Banner | Part::Shadow | Part::Body => (64, 32),
            Part::Bar | Part::Frame | Part::Led | Part::Stack => (32, 0),
        }
    }
}

/// One thing drawn for a unit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Piece {
    pub part: Part,
    /// The set its layer draws, and the frame of it shown (the phase).
    pub set: String,
    pub phase: u8,
    /// The single sprite of that frame, for drawing it as a free sprite
    /// (`None`: the set has one frame).
    pub sprite: Option<String>,
    /// Separate native palette-alpha sprite, if this is animated colour art.
    pub smoke: Option<String>,
    /// Non-zero: the set animates on the renderer's own clock, a frame every
    /// this many ms from `phase` on (the selection cursor), not by the
    /// game's frames.
    pub viewer_ms: u32,
    /// The world pixel (full size) its sprites' anchors are relative to.
    pub at: (i32, i32),
    /// 0 alpha, else as `scene::FreeSprite::scale_den`.
    pub scale_den: u32,
    pub tint: u32,
    /// The named palette its indexed art is drawn with (a palette of the
    /// description; empty: none).
    pub palette: String,
    /// What a HUD piece shows (`hud`), drawn as rectangles at the
    /// resolution of the views showing it when enlarged (`hud_scale`).
    pub hud: Option<Hud>,
    /// The HUD's enlargement in sixteenths (0: its 1:1 sprite instead; see
    /// [`hud_rects`]).
    pub hud_scale: u16,
}

impl Piece {
    fn new(part: Part, set: String, at: (i32, i32)) -> Piece {
        Piece { part, set, phase: 0, sprite: None, smoke: None, viewer_ms: 0, at, scale_den: 0, tint: 0, palette: String::new(), hud: None, hud_scale: 0 }
    }
}

/// What the animator draws for unit `u`, in its order (§10.2 `Unit_draw`,
/// §10.11 for armies): team disc (our ring), selection cursor, body with
/// shadow (an army: its banner art, then its member), HUD.
pub fn pieces(world: &Civ3World, art: &mut UnitArt, u: &Civ3Unit, rings: Option<&crate::rings::Rings>) -> Vec<Piece> {
    let mut out = Vec::new();
    let (x, y) = u.pixel;
    let in_city = world.tile(u.x, u.y).is_some_and(|t| t.city >= 0);
    // An army shows its strongest member at the tile, its own (banner)
    // art 40 px to the right behind it, and its HUD at the member
    // (§10.11).
    let member = army_member(world, u);
    let (mx, my) = match member {
        Some(m) if !u.moving => m.pixel,
        _ => (x, y),
    };
    if world.preferences & SHOW_TEAM_COLOR_DISC != 0 && !in_city {
        let palette = format!("disc@{}", colors(world, color_civ(world, u)));
        out.push(Piece { palette, ..Piece::new(Part::Disc, "TeamDisc/0".into(), (mx - 64, my - 32)) });
    }
    // Around it, how the viewer stands with a foreign owner.
    if let (Some(rings), false, false) = (rings, in_city, u.civ == world.player) {
        let relation = world.relations.get(u.civ.max(0) as usize).copied().unwrap_or(civ3_sys::world::Relation::None);
        if let Some((name, scale_den)) = rings.sprite(relation) {
            out.push(Piece { scale_den, tint: rings.tint(relation), ..Piece::new(Part::Ring, name, (mx - 64, my - 32)) });
        }
    }
    // The selection cursor pulses on the renderer's clock from the frame
    // read (0 live, see `crate::live`: the game's frame would make it jump
    // at every publication; a trace's own frame for pictures of it).
    if let (Some((_, frame)), Some(cursor)) = (world.selection.filter(|s| s.0 == u.id), art.cursor()) {
        let block = DIRECTION_BLOCK[CURSOR_DIRECTION as usize];
        let p = animation(Part::Cursor, cursor, Some(Recolor::civ(colors(world, world.player))), block, frame, (mx, my));
        out.push(Piece { viewer_ms: CURSOR_FRAME_MS, ..p });
    }
    let mut body = |unit: &Civ3Unit, recolor: Recolor, at: (i32, i32), part: Part, shadow: bool, out: &mut Vec<Piece>| {
        let type_key = unit_art_key(world, unit);
        if let Some(file) = type_key.and_then(|k| art.file(&k, era_key(world, u.civ), unit.animation)) {
            let block = DIRECTION_BLOCK.get(unit.direction.max(0) as usize).copied().unwrap_or(2);
            if shadow {
                let mut p = animation(Part::Shadow, file, None, block, unit.frame, at);
                p.scale_den = 16;
                out.push(p);
            }
            out.push(animation(part, file, Some(recolor), block, unit.frame, at));
        }
    };
    match member {
        Some(m) => {
            let attacking_east = u.animation == ANIMATION_ATTACK1 && u.direction == DIRECTION_EAST;
            body(u, army_recolor(world, u), (x + 40, y - if attacking_east { 20 } else { 0 }), Part::Banner, false, &mut out);
            body(m, Recolor::civ(colors(world, color_civ(world, u))), (mx, my), Part::Body, false, &mut out);
        }
        None => body(u, own_recolor(world, u), (x, y), Part::Body, true, &mut out),
    }
    out.extend(hud(world, u, (mx, my)));
    out
}

/// Frame `frame` of the selection cursor's animation (its block of
/// direction 5, in the viewing player's colours) as a single sprite drawn
/// centred on its anchor, as `Animator::draw_cursor` does and the go-to
/// marker (docs §10.15): the sprite's name and the palette row it is drawn
/// with (0: none).
pub fn cursor_sprite(world: &Civ3World, art: &mut UnitArt, compiled: &Compiled, frame: i32) -> Option<(String, u32)> {
    let cursor = art.cursor()?;
    let block = DIRECTION_BLOCK[CURSOR_DIRECTION as usize];
    let p = animation(Part::Cursor, cursor, Some(Recolor::civ(colors(world, world.player))), block, frame, (0, 0));
    let palette = piece_palette(compiled, &p);
    Some((p.sprite?, palette))
}

pub fn cursor_smoke_sprite(world: &Civ3World, art: &mut UnitArt, compiled: &Compiled, frame: i32) -> Option<String> {
    let cursor = art.cursor()?;
    let block = DIRECTION_BLOCK[CURSOR_DIRECTION as usize];
    let p = animation(Part::Cursor, cursor, Some(Recolor::civ(colors(world, world.player))), block, frame, (0, 0));
    smoke_set(compiled, &p)?;
    p.smoke
}

/// Frame `frame` of `file`'s block `block` (in `colors`; `None`: its
/// shadow) at `at`: the set of the block's frames (its last one the ring
/// frame, §10.4) and the single frame's sprite.
fn animation(part: Part, file: &AnimFile, colors: Option<Recolor>, block: u32, frame: i32, at: (i32, i32)) -> Piece {
    let n = file.frames_per_direction;
    // (The chunk as the game seeks it, clamped to the file.)
    let chunk = (block * (n + 1) + frame.max(0) as u32).min(file.chunks.saturating_sub(1));
    let (set, sprite, palette) = match colors {
        None => (format!("UnitShadowAnim@{}/{block}", file.path), format!("UnitShadow@{}/{chunk}", file.path), String::new()),
        Some(c) => {
            let kind = c.art_kind();
            (format!("UnitAnim@{}{kind}/{block}", file.path), format!("UnitArt@{}{kind}/{chunk}", file.path), c.palette())
        }
    };
    Piece { phase: chunk.saturating_sub(block * (n + 1)).min(n).min(255) as u8, sprite: Some(sprite), smoke: colors.map(|_| format!("UnitSmoke@{}/{chunk}", file.path)), palette, ..Piece::new(part, set, at) }
}

/// The chunk of `file` the game shows for facing `direction` (`enum
/// direction`) and `frame` within the block (§10.4), clamped to the file.
pub fn frame_chunk(file: &AnimFile, direction: i32, frame: i32) -> u32 {
    let block = DIRECTION_BLOCK.get(direction.max(0) as usize).copied().unwrap_or(2);
    (block * (file.frames_per_direction + 1) + frame.max(0) as u32).min(file.chunks.saturating_sub(1))
}

/// The palette row `p` is drawn with (0: none, or not in the description).
fn piece_palette(compiled: &Compiled, p: &Piece) -> u32 {
    if p.palette.is_empty() { 0 } else { compiled.palette(&p.palette).unwrap_or(0) }
}

/// The index of the render pass that `layer` is in (among the passes that
/// have layers, as `tile_render::TileWorld::passes` counts them).
pub fn pass_of(compiled: &Compiled, layer: &str) -> Option<u32> {
    let pass = compiled.layers.iter().find(|l| l.name == layer)?.pass;
    let mut passes: Vec<u32> = compiled.layers.iter().map(|l| l.pass).collect();
    passes.dedup();
    passes.iter().position(|&p| p == pass).map(|i| i as u32)
}

/// The pass the units are drawn in (§10.2: after the terrain and the fog
/// of war), and the one before it: what goes over the fog but under the
/// units follows that one (the city-site preview, §10.9).
pub fn unit_passes(compiled: &Compiled) -> (u32, u32) {
    let units = pass_of(compiled, "unit_body").unwrap_or(u32::MAX);
    (units, if units == u32::MAX { u32::MAX } else { units.saturating_sub(1) })
}

/// Puts the world's units into `scene` (built by `scene_map::Mapper` for
/// `world` seen by `view`): each unit the animator draws on the layers of
/// its tile's next slot (`SLOTS`), with the offset of where it is from where
/// it would stand (a unit on its way, an army's banner), in the animator's
/// order: the units pass sweeps the rows top to bottom, each from its right
/// end (§10.2: x descending), a tile's slots in order. What does not fit
/// that order (always-on-top units, appended at the end of the game's
/// list; a third unit on a tile) is drawn, with all units after it, as free
/// sprites after the units pass, in the list's order; inverting rings
/// (which a layer cannot draw) as free sprites under the units.
pub fn place(
    world: &Civ3World,
    view: &Civ3View,
    art: &mut UnitArt,
    compiled: &Compiled,
    rings: Option<&crate::rings::Rings>,
    memory: &mut UnitMemory,
    scene: &mut Scene,
) {
    place_accessible(world, view, art, compiled, rings, memory, scene, &Default::default());
}

#[allow(clippy::too_many_arguments)]
pub fn place_accessible(
    world: &Civ3World, view: &Civ3View, art: &mut UnitArt, compiled: &Compiled,
    rings: Option<&crate::rings::Rings>, memory: &mut UnitMemory, scene: &mut Scene,
    accessibility: &viewer_settings::accessibility::Accessibility,
) {
    place_sliding(world, view, art, compiled, rings, memory, scene, accessibility, &HashMap::new(), None);
}

/// [`place_accessible`] with the units the game slides to the next tile
/// (`crate::unit_slides`) where their slides show them: one on its way
/// at the start of it, as free sprites drawn after the units (over the
/// unit under it, as the game draws a moving unit), with a
/// [`scene::Motion`] the renderer moves them along; one held at its next
/// tile on its layers there.
#[allow(clippy::too_many_arguments)]
pub fn place_sliding(
    world: &Civ3World, view: &Civ3View, art: &mut UnitArt, compiled: &Compiled,
    rings: Option<&crate::rings::Rings>, memory: &mut UnitMemory, scene: &mut Scene,
    accessibility: &viewer_settings::accessibility::Accessibility,
    sliding: &HashMap<i32, crate::unit_slides::Shown>,
    _selected: Option<i32>,
) {
    let (units_pass, under_units) = unit_passes(compiled);
    // (A description without unit layers: all free.)
    let layered = compiled.layer_index("unit_body").is_some();
    let shape = scene.shape;
    let slid: Vec<Civ3Unit>;
    let units: Vec<&Civ3Unit> = if sliding.is_empty() {
        memory.slide_tiles.clear();
        world.units.iter().filter(|u| u.visible).collect()
    } else {
        slid = slid_units(&world.units, sliding, &mut memory.slide_tiles);
        slid.iter().collect()
    };
    let slots = if layered { slots(world, view, &units, (shape.cols, shape.rows)) } else { vec![None; units.len()] };
    log::trace!("units: {} on layers, {} as free sprites", slots.iter().filter(|s| s.is_some()).count(), slots.iter().filter(|s| s.is_none()).count());
    memory.begin();
    let mut free_tail = false;
    for (u, slot) in units.into_iter().zip(slots) {
        let (col, row) = ((u.x >> 1) as u32, u.y as u32);
        let pieces = accessible_pieces(pieces(world, art, u, rings), accessibility);
        let pieces = memory.drawable(world, art, compiled, u, pieces);
        // (Its free sprites follow each other: the range of a unit to be moved.)
        let first = scene.sprites.len() as u32;
        let mut cells = Vec::new();
        // Selection cursor smoke is a ground glow emitted under Pass 7
        // (`under_units`), so hiding/showing the cursor on move start never
        // toggles `free_tail` and migrates every following unit off the layers.
        free_tail |= accessibility.hud_scale() != 1.0
            || slot.is_none()
            || pieces.iter().any(|p| p.part != Part::Cursor && smoke_set(compiled, p).is_some());
        for p in pieces {
            // Inverting rings under the units (a layer cannot invert).
            let Some(slot) = slot.filter(|_| !free_tail && p.part != Part::Ring) else {
                let after = if p.part == Part::Ring { under_units } else { units_pass };
                scene.sprites.extend(piece_sprites(compiled, art, &p, after));
                continue;
            };
            let layer = format!("{}_{}", SLOTS[slot], p.part.layer());
            let palette = piece_palette(compiled, &p);
            let (Some(index), Some(value)) = (compiled.layer_index(&layer), compiled.value_in(&layer, &p.set, palette)) else { continue };
            scene.set(index, col, row, value);
            scene.set_phase(index, col, row, p.phase);
            let (ox, oy) = p.part.origin();
            let dx = wrapped_offset(p.at.0 - (64 * u.x + ox), world.wrap_x, 64 * world.width);
            let dy = wrapped_offset(p.at.1 - (32 * u.y + oy), world.wrap_y, 32 * world.height);
            scene.set_offset(index, col, row, (dx, dy));
            cells.push((index as u32, col, row));
            if p.part == Part::Cursor
                && let Some(smoke) = smoke_free_sprite(compiled, &p, under_units)
            {
                scene.sprites.push(smoke);
            }
        }
        // Emit a `scene::Motion` for every visible unit so non-selected AI
        // units begin GPU interpolation immediately when `Update::Walk`
        // arrives, without waiting up to 33 ms for a bridge publish cycle.
        if !cells.is_empty() || scene.sprites.len() as u32 > first {
            scene.motions.push(scene::Motion { key: u.id as u32, sprites: (first, scene.sprites.len() as u32), cells, anchor: u.pixel });
        }
    }
}

/// The visible units as sliding shows them (`place_sliding`): a sliding
/// unit on the tile the game has it on, a held one at the end of its way. The other units on
/// a sliding unit's first tile stay as first published with its slide
/// (`tiles`, by slide serial), until the slide's telling ends: the game
/// lists the unit under a moving one only while it moves, and between the
/// slide's end and its next animator frame it lists neither on the old
/// tile (`crate::unit_views` reads the units beyond its camera at those
/// frames), so the unit under would vanish for a moment.
fn slid_units(units: &[Civ3Unit], sliding: &HashMap<i32, crate::unit_slides::Shown>, tiles: &mut HashMap<u64, Vec<Civ3Unit>>) -> Vec<Civ3Unit> {
    use crate::unit_slides::Shown;
    tiles.retain(|serial, _| sliding.values().any(|s| matches!(s, Shown::Sliding { serial: n, .. } if n == serial)));
    let mut out = Vec::with_capacity(units.len() + 2);
    for u in units.iter().filter(|u| u.visible) {
        match sliding.get(&u.id) {
            Some(&Shown::Sliding { serial, from, .. }) => {
                let tile = ((from.0 - 64).div_euclid(64), (from.1 - 32).div_euclid(32));
                let here = |v: &&Civ3Unit| v.visible && v.id != u.id && (v.x, v.y) == tile;
                let kept = tiles.entry(serial).or_insert_with(|| units.iter().filter(here).cloned().collect());
                // Those the game no longer lists at all, just before it (the
                // animator draws the unit under before the moving one).
                for k in kept.iter() {
                    if !units.iter().any(|v| v.id == k.id && v.visible) && !out.iter().any(|o: &Civ3Unit| o.id == k.id) {
                        out.push(k.clone());
                    }
                }
                out.push(Civ3Unit { pixel: drawn_at(u, sliding), ..u.clone() });
            }
            Some(&Shown::Held(at)) => out.push(Civ3Unit { pixel: at, ..u.clone() }),
            None => out.push(u.clone()),
        }
    }
    out
}

/// What units drew last, so that a unit whose new animation has no art
/// yet (it is being built) goes on showing its last frame rather than
/// vanish (see [`UnitMemory::drawable`]).
#[derive(Default)]
pub struct UnitMemory {
    /// Per unit and part, the piece drawn last.
    last: HashMap<(i32, PartKey), Piece>,
    /// Units seen in this scene.
    seen: std::collections::HashSet<i32>,
    /// Per unit whose body art is missing: its animation and since when.
    missing: HashMap<i32, (i32, std::time::Instant)>,
    /// Per slide (`crate::unit_slides::Shown::Sliding` serial), the other
    /// units on the tile it began on, as first published with it.
    slide_tiles: HashMap<u64, Vec<Civ3Unit>>,
}

/// [`Part`] as a map key.
type PartKey = u8;

impl UnitMemory {
    /// A new scene: units not in the last one are forgotten.
    fn begin(&mut self) {
        let seen = std::mem::take(&mut self.seen);
        self.last.retain(|(id, _), _| seen.contains(id));
        self.missing.retain(|id, _| seen.contains(id));
    }

    /// `pieces` of unit `u` with those whose art is not compiled replaced:
    /// by what the unit drew last for that part, else by the first frame of
    /// its DEFAULT animation in the same direction, else left out.
    fn drawable(&mut self, world: &Civ3World, art: &mut UnitArt, compiled: &Compiled, u: &Civ3Unit, pieces: Vec<Piece>) -> Vec<Piece> {
        self.seen.insert(u.id);
        let has = |p: &Piece| compiled.set(p.sprite.as_deref().unwrap_or(&p.set)).is_some() && compiled.set(&p.set).is_some();
        let mut out = Vec::with_capacity(pieces.len());
        let mut body_missing = false;
        for p in pieces {
            let key = (u.id, p.part as PartKey);
            if has(&p) {
                self.last.insert(key, p.clone());
                out.push(p);
                continue;
            }
            body_missing |= p.part == Part::Body;
            let previous = self.last.get(&key).filter(|q| has(q)).map(|q| Piece { at: p.at, ..q.clone() });
            match previous.or_else(|| still(world, art, u, &p).filter(has)) {
                Some(q) => out.push(q),
                None => log::debug!("units: unit {} has no art for {} yet, nothing to show instead", u.id, p.set),
            }
        }
        // (How long a new animation waits for its art, for the log.)
        match (body_missing, self.missing.get(&u.id).copied()) {
            (true, None) => drop(self.missing.insert(u.id, (u.animation, std::time::Instant::now()))),
            (false, Some((animation, since))) => {
                self.missing.remove(&u.id);
                log::info!("units: unit {} shows animation {animation} {} ms after it started (its last frame drawn meanwhile)", u.id, since.elapsed().as_millis());
            }
            _ => {}
        }
        out
    }
}

/// The first frame of the DEFAULT animation (in the same direction and
/// colours) of what piece `p` of unit `u` shows: its body or shadow (an
/// army's member), its banner.
fn still(world: &Civ3World, art: &mut UnitArt, u: &Civ3Unit, p: &Piece) -> Option<Piece> {
    if !matches!(p.part, Part::Body | Part::Shadow | Part::Banner) {
        return None;
    }
    let unit = match (p.part, army_member(world, u)) {
        (Part::Banner, _) | (_, None) => u,
        (_, Some(m)) => m,
    };
    let type_key = unit_art_key(world, unit)?;
    let file = art.file(&type_key, era_key(world, u.civ), 1)?.clone();
    let block: u32 = p.set.rsplit_once('/')?.1.parse().ok()?;
    let colors = match (p.part, army_member(world, u)) {
        (Part::Shadow, _) => None,
        (Part::Banner, _) | (_, None) => Some(own_recolor(world, u)),
        _ => Some(Recolor::civ(colors(world, color_civ(world, u)))),
    };
    Some(Piece { scale_den: p.scale_den, ..animation(p.part, &file, colors, block, 0, p.at) })
}

/// The slot (of [`SLOTS`]) each of `units` (in the animator's order) is
/// drawn in on its tile's cell (`cells`: the grid's columns and rows), if
/// the layers can draw it in that order: rows top to bottom (as the game's
/// view sweeps them, unwrapped from its first tile), each from its right
/// end, a tile's slots in order. From the first that does not fit on, none.
pub fn slots(world: &Civ3World, view: &Civ3View, units: &[&Civ3Unit], (cols, rows): (u32, u32)) -> Vec<Option<usize>> {
    let unwrapped = |v: i32, wraps: bool, from: i32, size: i32| if wraps && size > 0 { from + (v - from).rem_euclid(size) } else { v };
    let mut used: HashMap<(i32, i32), usize> = HashMap::new();
    let mut last: Option<(i32, i32, usize)> = None;
    let mut fits = true;
    units
        .iter()
        .map(|u| {
            let on_grid = u.x >= 0 && u.y >= 0 && ((u.x >> 1) as u32) < cols && (u.y as u32) < rows;
            let order = (unwrapped(u.y, world.wrap_y, view.tile_y.0, world.height), -unwrapped(u.x, world.wrap_x, view.tile_x.0, world.width));
            let first = used.get(&(u.x, u.y)).copied().unwrap_or(0);
            let slot = (first..SLOTS.len()).find(|&s| last < Some((order.0, order.1, s))).filter(|_| on_grid && fits);
            match slot {
                Some(s) => {
                    used.insert((u.x, u.y), s + 1);
                    last = Some((order.0, order.1, s));
                }
                None => fits = false,
            }
            slot
        })
        .collect()
}

/// An offset from a unit's tile on a map repeating every `period` pixels
/// (when it `wraps`): the shortest way, as a cell's offset.
fn wrapped_offset(d: i32, wraps: bool, period: i32) -> i16 {
    let d = if wraps && period > 0 && d.abs() > period / 2 { d - period * (d as f64 / period as f64).round() as i32 } else { d };
    d.clamp(i16::MIN.into(), i16::MAX.into()) as i16
}

/// `p` as free sprites after pass `after`: its frame's own sprite and its
/// smoke, or an enlarged HUD piece's rectangles ([`hud_rects`]).
fn piece_sprites(compiled: &Compiled, art: &mut UnitArt, p: &Piece, after: u32) -> Vec<scene::FreeSprite> {
    if p.hud.is_some() && p.hud_scale != 0 {
        return hud_rects(art, p, after);
    }
    free_sprite(compiled, p, after).into_iter().chain(smoke_free_sprite(compiled, p, after)).collect()
}

/// `p` as a free sprite after pass `after_pass` (its frame's own sprite).
fn free_sprite(compiled: &Compiled, p: &Piece, after_pass: u32) -> Option<scene::FreeSprite> {
    // (On the renderer's clock: the whole animation, from the piece's frame.)
    let (name, phase, ticks_per_frame) = match p.viewer_ms {
        0 => (p.sprite.as_deref().unwrap_or(&p.set), 0, 1),
        ms => (p.set.as_str(), u32::from(p.phase), tile_render::HOST_CLOCK | ms),
    };
    let (set, _) = compiled.set(name)?;
    Some(scene::FreeSprite {
        set: set.raw(),
        x: p.at.0,
        y: p.at.1,
        screen: false,
        after_pass,
        phase,
        ticks_per_frame,
        scale_den: p.scale_den,
        blend: scene::SpriteBlend::Alpha,
        tint: p.tint,
        zoom_art: 0,
        zoom: (0, 0),
        zoom_offset: (0, 0),
        clip: None,
        not_in_view: None,
        glyph: None, solid: None, output_rect: None,
        palette: piece_palette(compiled, p),
        category: viewer_settings::clean_map::UNITS,
    })
}

/// Empty smoke frames keep the ordinary layered path and allocate no snapshots.
/// A piece on the renderer's clock has its block's smoke animation
/// (`UnitSmokeAnim@<file>/<block>`), kept if any of its frames has smoke.
fn smoke_set(compiled: &Compiled, p: &Piece) -> Option<tile_render::SpriteSetId> {
    let smoke = p.smoke.as_deref()?;
    let name = match p.viewer_ms {
        0 => smoke.to_owned(),
        _ => {
            let (file, _) = smoke.strip_prefix("UnitSmoke@")?.rsplit_once('/')?;
            format!("UnitSmokeAnim@{file}/{}", p.set.rsplit_once('/')?.1)
        }
    };
    let (set, _) = compiled.set(&name)?;
    let frames = if p.viewer_ms == 0 { 1 } else { u32::MAX };
    let smoky = |id: tile_render::SpriteId| compiled.atlas.sprites.get(id.0 as usize).is_some_and(|s| s.blank & tile_render::BLANK_EMPTY == 0);
    (0..frames).map_while(|i| compiled.sets.frame(set, i)).any(smoky).then_some(set)
}

fn smoke_free_sprite(compiled: &Compiled, p: &Piece, after: u32) -> Option<scene::FreeSprite> {
    let set = smoke_set(compiled, p)?;
    Some(scene::FreeSprite { set: set.raw(), blend: scene::SpriteBlend::PaletteAlpha256,
        scale_den: 0, palette: 0, ..free_sprite(compiled, p, after)? })
}

/// The free sprites drawing the world's units as `place` would put them
/// on layers, in the animator's order, after the units pass (and inverting
/// rings under it): for comparing the two, and for a description without
/// unit layers.
pub fn free_sprites(world: &Civ3World, art: &mut UnitArt, compiled: &Compiled, rings: Option<&crate::rings::Rings>) -> Vec<scene::FreeSprite> {
    free_sprites_accessible(world, art, compiled, rings, &Default::default())
}

pub fn free_sprites_accessible(world: &Civ3World, art: &mut UnitArt, compiled: &Compiled, rings: Option<&crate::rings::Rings>, accessibility: &viewer_settings::accessibility::Accessibility) -> Vec<scene::FreeSprite> {
    let (units_pass, under_units) = unit_passes(compiled);
    let mut out = Vec::new();
    let mut memory = UnitMemory::default();
    for u in world.units.iter().filter(|u| u.visible) {
        let pieces = accessible_pieces(pieces(world, art, u, rings), accessibility);
        for p in memory.drawable(world, art, compiled, u, pieces) {
            let after = if p.part == Part::Ring { under_units } else { units_pass };
            out.extend(piece_sprites(compiled, art, &p, after));
        }
    }
    out
}

/// The members inside army `u` (`Container_Unit` = the army), as the
/// game's army functions find them (§10.6).
fn army_contents<'w>(world: &'w Civ3World, u: &'w Civ3Unit) -> impl Iterator<Item = &'w Civ3Unit> + 'w {
    world.army_members.iter().filter(move |m| m.container == u.id && u.id >= 0 && is_army(world, u))
}

/// `Unit_get_max_hp` (0x5BE2C0): an army's is the sum of its members'
/// plus its own type's bonus, any other unit's (and an empty army's) its
/// experience level's base plus that bonus; at least 1.
fn max_hp(world: &Civ3World, u: &Civ3Unit) -> i32 {
    let bonus = world.unit_type_stats.get(u.unit_type.max(0) as usize).map_or(0, |s| s[3]);
    let members: Vec<i32> = army_contents(world, u).map(|m| max_hp(world, m)).collect();
    let base = if members.is_empty() { world.experience_hit_points.get(u.experience.max(0) as usize).copied().unwrap_or(1) } else { members.iter().sum() };
    (base + bonus).max(1)
}

/// `Unit_get_attack_strength` (0x5BE3F0, `stat` 0) or the defence
/// (0x5BE530, `stat` 1): an army's is its members' average, rounded (its
/// type's when empty). (Only whether it is above 0 matters here: the
/// defence a unit's state halves stays so.)
fn strength(world: &Civ3World, u: &Civ3Unit, stat: usize) -> i32 {
    let own = world.unit_type_stats.get(u.unit_type.max(0) as usize).map_or(0, |s| s[stat]);
    let members: Vec<i32> = army_contents(world, u).map(|m| strength(world, m, stat)).collect();
    let n = members.len() as i32;
    if n == 0 { own } else { (members.iter().sum::<i32>() + n / 2) / n }
}

/// `Unit_get_max_moves` (0x5BE180), in move points: an army's is its
/// slowest member's plus a tile (`General.RoadsMovementRate`), any other
/// unit's its type's movement. Live snapshots use the game-thread getter;
/// reconstruction is retained only for cold previews and legacy traces.
fn max_moves(world: &Civ3World, u: &Civ3Unit) -> i32 {
    // Zero is a valid native result, e.g. an immobile unit. Never replace
    // it with an estimated type movement. The fallback is for old traces
    // and cold scenario previews, which contain no game-thread sample.
    if let Some(points) = u.max_move_points { return points; }
    let own = world.unit_type_stats.get(u.unit_type.max(0) as usize).map_or(0, |s| s[2]) * MOVE_POINTS_PER_TILE;
    army_contents(world, u).map(|m| max_moves(world, m)).min().map_or(own, |slowest| slowest + MOVE_POINTS_PER_TILE)
}

/// §10.6: health bar, fortified frame, movement LED and stack lines of a
/// unit, drawn at `anchor` (an army's HUD sits at its member), as pieces at
/// the HUD's origin (32 px left of and above the anchor): sprites of the
/// generated HUD art (`hud::description`), which keeps its size zoomed out.
fn hud(world: &Civ3World, u: &Civ3Unit, anchor: (i32, i32)) -> Vec<Piece> {
    let mut out = Vec::new();
    let Some(&[_, _, _, _, class, _, _]) = world.unit_type_stats.get(u.unit_type.max(0) as usize) else {
        return out;
    };
    let at = (anchor.0 - 32, anchor.1 - 32);
    // (An army's from its members', §10.6.)
    let has_bar = strength(world, u, 0) > 0 || strength(world, u, 1) > 0;
    let max = max_hp(world, u);
    let hp = (max - u.damage).clamp(0, 9999);
    let bar = hud::bar_height(max);
    let color = if hp <= 1 {
        hud::RED
    } else if 3 * u.damage < max || u.damage == 0 {
        hud::GREEN
    } else if 3 * u.damage < 2 * max {
        hud::YELLOW
    } else {
        hud::RED
    };
    if has_bar {
        out.push(Piece { hud: Some(Hud::Bar { max, segments: hp.clamp(0, 20).min(max.clamp(1, 21)), color }), ..Piece::new(Part::Bar, format!("UnitHud_bar/{}", hud::bar_index(max, hp, color)), at) });
    }
    // §10.10: fortified land units on land with moves left get a white
    // outline around the bar (the LED drawn next covers most of its top).
    let total_moves = max_moves(world, u);
    let left_moves = (total_moves - u.moves).clamp(0, 9999);
    let on_water = world.tile(u.x, u.y).is_some_and(|t| t.terrain() >= COAST);
    if has_bar && class == 0 && !on_water && u.state == STATE_FORTIFIED && left_moves > 0 {
        out.push(Piece { hud: Some(Hud::Frame { max }), ..Piece::new(Part::Frame, format!("UnitHud_frame/{bar}"), at) });
    }
    // Own units: whether the native move-point allowance has been spent.
    if u.civ == world.player {
        let led = if left_moves == 0 && !u.moving {
            2
        } else if left_moves != total_moves {
            1
        } else {
            0
        };
        out.push(Piece { hud: Some(Hud::Led { max, state: led }), ..Piece::new(Part::Led, format!("UnitHud_led@{bar}/{led}"), at) });
    }
    // Stack lines: one per unit on the tile (up to 8), when there are
    // several and the unit is not moving.
    if let Some(n) = stack_count(world, u) {
        out.push(Piece { hud: Some(Hud::Stack { lines: n.min(8) }), ..Piece::new(Part::Stack, format!("UnitHud_stack/{}", n.min(8)), at) });
    }
    out
}

/// The exact native stack-line eligibility and count, without the art's
/// eight-line cap. unit_tiles is the game's per-tile list, including units
/// covered by its displayed representative, excluding contained units.
pub fn stack_count(world: &Civ3World, u: &Civ3Unit) -> Option<usize> {
    if u.always_on_top || world.unit_type_stats.get(u.unit_type.max(0) as usize).is_none() { return None; }
    let n = world.unit_tiles.iter().filter(|&&(x, y, c)| x == u.x && y == u.y && c < 0).count();
    (n > 1).then_some(n)
}

fn accessible_pieces(mut pieces: Vec<Piece>, a: &viewer_settings::accessibility::Accessibility) -> Vec<Piece> {
    if a.stack_count { pieces.retain(|p| p.part != Part::Stack); }
    let scale = a.hud_scale();
    if scale != 1.0 {
        // Enlarged, the HUD is drawn as rectangles at the resolution of
        // the views showing it ([`hud_rects`]), not as its sprites scaled.
        for p in pieces.iter_mut().filter(|p| p.hud.is_some()) {
            p.hud_scale = (scale * scene::OUTPUT_SCALE_ONE as f32).round() as u16;
        }
    }
    pieces
}

/// What a HUD piece shows (§10.6), for drawing it at any size.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Hud {
    /// A health bar of `max` hit points (at most 21: more look the same),
    /// `segments` of them filled, in colour `color` (`hud::GREEN`, ...).
    Bar { max: i32, segments: i32, color: usize },
    /// The fortified unit's white outline around the bar of `max`.
    Frame { max: i32 },
    /// The movement LED (0 green, 1 yellow, 2 red) above the bar of `max`.
    Led { max: i32, state: usize },
    /// The stack lines (2..=8) below the bar.
    Stack { lines: usize },
}

/// The world sprites drawing HUD piece `p` (enlarged, `Piece::hud_scale`)
/// as rectangles laid out at the resolution of whatever view shows them
/// (`scene::OutputRect`), all from the bar's bottom centre (7, 24 from the
/// HUD's origin), which moves with the unit; their size kept where the
/// world is shown smaller, as the HUD's sprites keep theirs.
///
/// The layout is the 1:1 HUD's, with every length that repeats rounded to
/// whole pixels once at the scale it is drawn at: one pixel `x1`/`y1`,
/// the bar's width `x2`, a segment's height `y2` (its slot is `y2 + y1`).
/// Each segment, gap and border thus has the same width as the others:
/// at a whole number of window pixels per world pixel and scale 1 exactly
/// the 1:1 sprites scaled; else close to the scale, never uneven.
pub fn hud_rects(art: &mut UnitArt, p: &Piece, after_pass: u32) -> Vec<scene::FreeSprite> {
    let Some(hud) = p.hud.filter(|_| p.hud_scale != 0) else { return Vec::new() };
    let s = p.hud_scale;
    let (x, y) = (p.at.0 + 7, p.at.1 + 24);
    let rect = |rgba: [u8; 4], lengths: [u8; 4], ex: [[i8; 2]; 2], ey: [[i8; 2]; 2], scale: (u16, u16)| scene::FreeSprite {
        x, y, after_pass, ticks_per_frame: 1, category: viewer_settings::clean_map::UNITS,
        output_rect: Some(scene::OutputRect { rgba, lengths, x: ex, y: ey, scale }),
        ..Default::default()
    };
    // The bar's top, as coefficients of (y1, y2) (negative: up), and the
    // y lengths of a bar of `max` hit points.
    let bar = |max: i32| {
        let max = max.clamp(1, 21);
        let (pitch, height) = hud::pitch_and_height(max);
        let slots = if pitch * max - 1 > height { 20 } else { max };
        let top = if pitch * max - 1 > height { [-20, -20] } else { [-(max as i8 - 1), -(max as i8)] };
        (top, [1, 2, 1, (pitch - 1) as u8], slots)
    };
    const BLACK: [u8; 4] = [0, 0, 0, 255];
    const WHITE: [u8; 4] = [255, 255, 255, 255];
    // x: the bar from -x1 to -x1 + x2, its outline a pixel around it.
    let (bar_x, outer_x) = ([[-1, 0], [-1, 1]], [[-2, 0], [0, 1]]);
    match hud {
        Hud::Bar { max, segments, color } => {
            let (top, lengths, _) = bar(max);
            let rgba = [[0, 255, 0, 255], [255, 255, 0, 255], [255, 0, 0, 255]][color.min(2)];
            let mut out = vec![rect(BLACK, lengths, bar_x, [[top[0], top[1]], [0, 0]], (s, s))];
            // From the bottom up, a pixel apart.
            out.extend((0..segments.clamp(0, 20) as i8).map(|k| rect(rgba, lengths, bar_x, [[-k, -k - 1], [-k, -k]], (s, s))));
            out
        }
        Hud::Frame { max } => {
            let (top, lengths, _) = bar(max);
            let (left, right) = ([outer_x[0], bar_x[0]], [bar_x[1], outer_x[1]]);
            vec![
                rect(WHITE, lengths, outer_x, [[top[0] - 1, top[1]], [top[0], top[1]]], (s, s)),
                rect(WHITE, lengths, outer_x, [[0, 0], [1, 0]], (s, s)),
                rect(WHITE, lengths, left, [[top[0], top[1]], [0, 0]], (s, s)),
                rect(WHITE, lengths, right, [[top[0], top[1]], [0, 0]], (s, s)),
            ]
        }
        Hud::Led { max, state } => {
            // Its 6×6 pixels, each x1 by y1, centred over the bar, its
            // bottom on the bar's top; a row's runs of a colour together.
            let (top, lengths, _) = bar(max);
            let pixels = art.led(state);
            let mut out = Vec::new();
            for j in 0..6 {
                let mut i = 0;
                while i < 6 {
                    let c = pixels[j * 6 + i];
                    let start = i;
                    while i < 6 && pixels[j * 6 + i] == c { i += 1; }
                    if c[3] == 0 { continue; }
                    let (l, r) = (start as i8 - 3, i as i8 - 3);
                    let row = top[0] - 6 + j as i8;
                    out.push(rect(c, lengths, [[l, 0], [r, 0]], [[row, top[1]], [row + 1, top[1]]], (s, s)));
                }
            }
            out
        }
        Hud::Stack { lines } => {
            // Lines across the outline's width, at the 1:1 pitch below the
            // bar (enlarged, they would hang below the unit's feet).
            (0..lines.clamp(2, 8) as i8).map(|k| rect(WHITE, [1, 2, 1, 2], outer_x, [[0, k + 1], [1, k + 1]], (s, scene::OUTPUT_SCALE_ONE))).collect()
        }
    }
}

/// World text and plates use the same font and translucent brown/black
/// backing as city labels (no plates with `stack_backdrop` off). Each native reduced view gets its own layout.
pub fn stack_items(world: &Civ3World, reduced: bool, a: &viewer_settings::accessibility::Accessibility, env: &mut dyn crate::city_labels::Env) -> Vec<crate::ui_screen::Item> {
    use crate::{city_labels::LabelOp, text::TextRun, ui_screen::Item};
    if !a.stack_count { return Vec::new(); }
    let height = (11.0 * a.hud_scale()).round() as i32;
    let pad = (2.0 * a.hud_scale()).round() as i32;
    let mut font = civ3_assets::fonts::FontStyle { face: crate::city_labels::FACE.into(), height, weight: 700, italic: false };
    // Match the outline renderer's scaled cached advances on Linux/Wine.
    font.height = civ3_assets::fonts::available_height(&font);
    let clip = [-(1 << 24), -(1 << 24), 1 << 24, 1 << 24];
    let mut out = Vec::new();
    let mut shown = BTreeSet::new();
    for u in world.units.iter().filter(|u| u.visible) {
        let Some(n) = stack_count(world, u) else { continue };
        if !shown.insert((u.x, u.y)) { continue; }
        let text = format!("x{n}");
        let width = (env.text_width(&font, &text)*height+font.height/2)/font.height.max(1);
        let member = army_member(world, u).filter(|_| !u.moving).unwrap_or(u);
        let div = if reduced { 2 } else { 1 };
        // Sit beside the lower-right of the stack, with the plate's bottom
        // just above the ring. Leave the head, left-hand HUD and arrow clear,
        // including when native reduced views retain the large text size.
        let (x, y) = (member.pixel.0 / div + 19 + pad, member.pixel.1 / div - 3 - pad);
        let plates = [([x-pad-1, y-height-pad-1, width+2*pad+2, height+2*pad+2], [0, 0, 0], 176),
            ([x-pad, y-height-pad, width+2*pad, height+2*pad], [74, 41, 41], 176)];
        for (rect, rgb, alpha) in plates.into_iter().filter(|_| a.stack_backdrop) {
            out.extend(LabelOp::Fill { rect, rgb, alpha }.draws((0, 0), clip).into_iter().filter_map(|d| match d {
                crate::ui::ScreenDraw::Fill { rect, rgb, alpha, clip } => Some(Item::Element(menu::screen::Element::Fill { rect, rgb, alpha, clip }, true)), _ => None,
            }));
        }
        let run = TextRun { x, y, face: font.face.clone(), height: -height, weight: 700, italic: false, underline: false, color: [248; 3], text, backdrop: None };
        // On the plate, a dark shadow down and right. Bare, a full dark
        // outline (a copy in each of the 8 directions, as far as the HUD is
        // enlarged): legible on light terrain and apart from the ring under
        // the unit. World pixels; the text and its outline are drawn from
        // outlines at the view's resolution.
        let offsets: &[(i32, i32)] = if a.stack_backdrop { &[(1, 1)] } else { &OUTLINE };
        let reach = if a.stack_backdrop { 1 } else { (a.hud_scale().round() as i32).max(1) };
        for &(dx, dy) in offsets {
            out.push(Item::Text(TextRun { x: x+dx*reach, y: y+dy*reach, color: [0; 3], ..run.clone() }, clip, true));
        }
        out.push(Item::Text(run, clip, true));
    }
    out
}

/// The 8 directions of the bare stack count's outline.
const OUTLINE: [(i32, i32); 8] = [(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)];

/// The unit HUD's art (§10.6), made once for every state it can show:
/// health bars, fortified frames, LEDs at every bar height, stack lines.
/// Sprites are anchored at the HUD's origin and keep their size zoomed out.
pub mod hud {
    use std::fmt::Write as _;

    pub const GREEN: usize = 0;
    pub const YELLOW: usize = 1;
    pub const RED: usize = 2;
    const COLORS: [&str; 3] = ["0,255,0,255", "255,255,0,255", "255,0,0,255"];
    const BLACK: &str = "0,0,0,255";
    const WHITE: &str = "255,255,255,255";
    /// From this many hit points on, bars look the same (2 px a point, 40 px
    /// high, at most 20 segments).
    const MAX_DISTINCT: i32 = 21;
    /// Bars are at most this high.
    const TALLEST: i32 = 40;

    /// Pixels per hit point and the bar's height for `max` hit points.
    pub fn pitch_and_height(max: i32) -> (i32, i32) {
        let max = max.max(1);
        let pitch = if 5 * max - 1 > TALLEST { (41 / max).max(2) } else { 5 };
        (pitch, (pitch * max - 1).min(TALLEST))
    }

    pub fn bar_height(max: i32) -> i32 {
        pitch_and_height(max).1
    }

    /// Bar sprite of a unit with `max` hit points, `hp` of them left, in
    /// `color`: bars are numbered by (max up to `MAX_DISTINCT`, segments,
    /// colour).
    pub fn bar_index(max: i32, hp: i32, color: usize) -> u32 {
        let m = max.clamp(1, MAX_DISTINCT);
        let segments = hp.clamp(0, 20).min(m);
        // Bars of fewer hit points before: m' + 1 of them for each m' < m.
        let before = (m - 1) * (m + 2) / 2;
        (3 * (before + segments) + color as i32) as u32
    }

    fn bar_heights() -> Vec<i32> {
        let mut h: Vec<i32> = (1..=MAX_DISTINCT).map(bar_height).collect();
        h.sort();
        h.dedup();
        h
    }

    /// Render description entries: images and sheets `UnitHud_bar/<i>`,
    /// `UnitHud_frame/<height>`, `UnitHud_led@<height>/<0 green, 1
    /// yellow, 2 red>`, `UnitHud_stack/<lines>`.
    pub fn description() -> String {
        let mut out = String::from("\n# Unit HUD (generated, docs §10.6): sprites at the HUD's origin.\n");
        // Bars: 2 px wide cells, 40 high, their bottom row 23 px below the
        // origin; black, then the segments from the bottom up.
        let mut bars = Vec::new();
        for m in 1..=MAX_DISTINCT {
            let (pitch, height) = pitch_and_height(m);
            for segments in 0..=m.min(20) {
                for color in COLORS {
                    let x = 2 * bars.len();
                    let mut cell = format!("{BLACK}:{x},{},2,{height}", TALLEST - height);
                    if segments > 0 {
                        let _ = write!(cell, ";{color}:{x},{},2,{}*{segments},0,{}", TALLEST + 1 - pitch, pitch - 1, -pitch);
                    }
                    bars.push(cell);
                }
            }
        }
        debug_assert_eq!(bars.len() as u32, bar_index(MAX_DISTINCT, 20, RED) + 1);
        // One sheet cutting image `name` into `cells` cells in a row, named
        // `group/<first>`, `group/<first + 1>`, ...
        let sheet = |out: &mut String, (name, group): (&str, &str), cell: (usize, i32), cells: usize, anchor: (i32, i32), first: i32| {
            let _ = writeln!(
                out,
                "[sheets.{name}]\nimage = \"{name}\"\ncell = [{}, {}]\ngrid = [{cells}, 1]\nanchor = [{}, {}]\ngroup = \"{group}\"\nfirst_index = {first}\nscaling = \"keep\"\n",
                cell.0,
                cell.1,
                anchor.0,
                anchor.1,
            );
        };
        let _ = writeln!(out, "[images.unit_hud_bar]\nsource = \"rects:{}x{TALLEST};{}\"\n", 2 * bars.len(), bars.join(";"));
        sheet(&mut out, ("unit_hud_bar", "UnitHud_bar"), (2, TALLEST), bars.len(), (6, 24 - TALLEST), 0);
        // Fortified frames: the outline of [5, 8] × [23 − height, 24], by
        // height (cell k for height k + 1), bottom row 24 below the origin.
        let tall = TALLEST + 2;
        let frames: Vec<String> = (1..=TALLEST)
            .map(|h| {
                let x = 4 * (h - 1);
                let top = tall - 2 - h;
                format!("{WHITE}:{x},{top},4,1;{WHITE}:{x},{},4,1;{WHITE}:{x},{},1,{h};{WHITE}:{},{},1,{h}", tall - 1, top + 1, x + 3, top + 1)
            })
            .collect();
        let _ = writeln!(out, "[images.unit_hud_frame]\nsource = \"rects:{}x{tall};{}\"\n", 4 * TALLEST, frames.join(";"));
        sheet(&mut out, ("unit_hud_frame", "UnitHud_frame"), (4, tall), TALLEST as usize, (5, 25 - tall), 1);
        // The LED above the bar, at every height a bar has.
        for h in bar_heights() {
            let _ = writeln!(
                out,
                "[sheets.unit_hud_led_{h}]\nimage = \"movement_led\"\norigin = [1, 1]\ncell = [6, 6]\nspacing = [8, 0]\ngrid = [3, 1]\nanchor = [4, {}]\ngroup = \"UnitHud_led@{h}\"\nscaling = \"keep\"\n",
                18 - h
            );
        }
        // Stack lines: 2 to 8 white lines 4 px long, 2 px apart, from (5, 26).
        let stacks: Vec<String> = (2..=8).map(|n| format!("{WHITE}:{},0,4,1*{n},0,2", 4 * (n - 2))).collect();
        let _ = writeln!(out, "[images.unit_hud_stack]\nsource = \"rects:28x15;{}\"\n", stacks.join(";"));
        sheet(&mut out, ("unit_hud_stack", "UnitHud_stack"), (4, 15), 7, (5, 26), 2);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accessibility_hud_geometry_and_stack_counts() {
        use viewer_settings::accessibility::Accessibility;
        let mut world = world();
        let u = Civ3Unit { x: 4, y: 6, visible: true, state: STATE_FORTIFIED, ..Default::default() };
        world.unit_tiles = vec![(4, 6, -1), (4, 6, -1), (4, 6, 9), (8, 8, -1)];
        assert_eq!(stack_count(&world, &u), Some(2));
        assert_eq!(stack_count(&world, &Civ3Unit { always_on_top: true, ..u.clone() }), None);
        let original = hud(&world, &u, (100, 100));
        assert!(original.iter().any(|p| p.part == Part::Stack && p.set.ends_with("/2")));
        assert_eq!(accessible_pieces(original.clone(), &Accessibility::default()), original);
        let mut art = UnitArt::new(GameFiles::complete("/nonexistent"));
        for (index, scale) in viewer_settings::accessibility::HUD_SCALES.into_iter().enumerate().skip(1) {
            let a = Accessibility { hud_size: index, stack_count: true, ..Default::default() };
            let changed = accessible_pieces(original.clone(), &a);
            assert!(!changed.iter().any(|p| p.part == Part::Stack));
            for p in &changed {
                let old = original.iter().find(|q| q.part == p.part).unwrap();
                assert_eq!((p.at, &p.set, p.hud_scale), (old.at, &old.set, (scale * 16.0) as u16), "the 1:1 piece, enlarged");
                // Drawn from the bar's bottom centre, which moves with the
                // unit (halved in native reduced views), at the views'
                // resolution.
                let rects = hud_rects(&mut art, p, 7);
                assert!(!rects.is_empty() && rects.iter().all(|s| (s.x, s.y, s.after_pass) == (old.at.0 + 7, old.at.1 + 24, 7) && s.output_rect.is_some()));
            }
        }
        struct Env;
        impl crate::city_labels::Env for Env {
            fn text_width(&mut self, f: &civ3_assets::fonts::FontStyle, t: &str) -> i32 { f.height*t.len() as i32/2 }
            fn table_color(&mut self, _: i32) -> [u8; 3] { [0; 3] }
            fn sprite_width(&mut self, _: &str, _: [i32; 4]) -> i32 { 0 }
        }
        world.units = vec![u.clone(), u.clone()];
        for count in [2, 3, 12] {
            world.unit_tiles = vec![(4, 6, -1); count];
            for reduced in [false, true] {
                let a = Accessibility { stack_count: true, hud_size: 2, ..Default::default() };
                let items = stack_items(&world, reduced, &a, &mut Env);
                let texts: Vec<_> = items.iter().filter_map(|i| if let crate::ui_screen::Item::Text(t, _, _) = i { Some(t) } else { None }).collect();
                assert_eq!(texts.len(), 2, "one count per tile, plus its shadow");
                assert!(texts.iter().all(|t| t.text == format!("x{count}") && t.height == -22));
                let fills = |items: &[crate::ui_screen::Item]| items.iter().filter(|i| matches!(i, crate::ui_screen::Item::Element(menu::screen::Element::Fill { .. }, _))).count();
                assert_eq!(fills(&items), 2, "the plate: its dark border and brown fill");
                // Without the backdrop: the same count and place, no plate,
                // a dark outline in all 8 directions as wide as the HUD is
                // enlarged (2 at 2×), the white text over it.
                let bare = stack_items(&world, reduced, &Accessibility { stack_backdrop: false, ..a.clone() }, &mut Env);
                assert_eq!(fills(&bare), 0);
                let bare_texts: Vec<_> = bare.iter().filter_map(|i| if let crate::ui_screen::Item::Text(t, _, _) = i { Some(t) } else { None }).collect();
                assert_eq!(bare_texts.len(), 9, "the outline's 8 copies, then the text");
                let text = bare_texts[8];
                assert_eq!((text.x, text.y, text.color), (texts[1].x, texts[1].y, [248; 3]));
                let mut around: Vec<_> = bare_texts[..8].iter().map(|t| { assert_eq!(t.color, [0; 3]); (t.x - text.x, t.y - text.y) }).collect();
                around.sort();
                assert_eq!(around, [(-2, -2), (-2, 0), (-2, 2), (0, -2), (0, 2), (2, -2), (2, 0), (2, 2)]);
                assert!(accessible_pieces(hud(&world, &u, (0, 0)), &a).iter().all(|p| p.part != Part::Stack));
                assert!(hud(&world, &u, (0, 0)).iter().any(|p| p.part == Part::Stack && p.set.ends_with(&format!("/{}", count.min(8)))));
            }
        }
    }

    #[test]
    #[ignore = "requires read-only CIV3_INSTALL assets"]
    fn seek_layout_preserves_native_unit_block_frame_anchor_and_timing_header() {
        let files = GameFiles::complete(std::env::var("CIV3_INSTALL").expect("CIV3_INSTALL"));
        for path in ["Art/Units/Artillery/ArtilleryAttackA.flc", CURSOR_FLC, "Art/Flics/Al_c01.flc"] {
            let old = flc::layout(&files.read(path).unwrap()).unwrap();
            let current = AnimFile::read(&files, path).unwrap();
            let word = |at: usize| i32::from(u16::from_le_bytes([old.header[at], old.header[at + 1]]));
            assert_eq!(current.path, path);
            assert_eq!(current.size, (old.width, old.height));
            assert_eq!(current.chunks as usize, old.frames);
            assert_eq!(current.frames_per_direction, word(0x62).max(1) as u32);
            assert_eq!(current.anchor, (word(0x64) - (word(0x68) >> 1), word(0x66) - (word(0x6a) >> 1)));
            // Every block/direction frame, including each ring frame, keeps
            // the same source chunk selection after changing only file I/O.
            for direction in 0..8 { for frame in 0..=current.frames_per_direction {
                let expected = (direction * (current.frames_per_direction + 1) + frame).min(current.chunks - 1);
                let old_file = AnimFile { path: path.into(), frames_per_direction: word(0x62).max(1) as u32, chunks: old.frames as u32, size: (old.width, old.height), anchor: current.anchor };
                assert_eq!(frame_chunk(&current, direction as i32, frame as i32), frame_chunk(&old_file, direction as i32, frame as i32), "{path} block={direction} frame={frame} expectedraw={expected}");
            }}
        }
    }

    #[test]
    fn still_frames_cover_only_themselves_and_a_whole_file_wins() {
        let file = AnimFile { path: "a.flc".into(), frames_per_direction: 2, chunks: 24, size: (8, 8), anchor: (0, 0) };
        let colors = BTreeSet::from([Recolor::civ(3)]);
        let with = |stills: Option<&[u32]>| Needed {
            files: BTreeMap::from([("a.flc".to_owned(), (file.clone(), colors.clone()))]),
            stills: stills.map(|s| BTreeMap::from([("a.flc".to_owned(), s.iter().copied().collect())])).unwrap_or_default(),
            ..Default::default()
        };
        let (whole, one, two) = (with(None), with(Some(&[9])), with(Some(&[9, 12])));
        assert!(whole.covers(&one) && two.covers(&one));
        assert!(!one.covers(&two) && !one.covers(&whole));
        // Only the frames listed are made: chunk 9 and its block (block 3 of
        // three frames each).
        let d = one.description();
        assert!(d.contains("frame = 9\n") && !d.contains("frame = 10\n"));
        assert!(d.contains("frames = [9]\n"), "only frame 9 is decoded");
        assert!(d.contains("UnitAnim@a.flc/3") && !d.contains("UnitAnim@a.flc/2\""));
        let mut merged = one.clone();
        merged.merge(&two);
        assert_eq!(merged.stills["a.flc"], BTreeSet::from([9, 12]));
        merged.merge(&whole);
        assert!(merged.stills.is_empty() && merged.covers(&whole));
        let mut kept = whole.clone();
        kept.merge(&one);
        assert!(kept.stills.is_empty());
        // What the art lacks of a file it has in part: the file again, whole
        // or with the frames wanted; of a file it has whole, nothing.
        assert!(whole.minus(&one).stills.is_empty() && whole.minus(&one).files.contains_key("a.flc"));
        assert_eq!(two.minus(&one).stills["a.flc"], BTreeSet::from([9, 12]));
        assert!(one.minus(&two).is_empty() && one.minus(&whole).is_empty() && whole.minus(&whole).is_empty());
    }

    /// One unit type (attack 1, defence 1, one move) and one experience level
    /// (3 hit points).
    fn world() -> Civ3World {
        Civ3World { unit_type_stats: vec![[1, 1, 1, 0, 0, 0, 0]], experience_hit_points: vec![3], ..Default::default() }
    }

    /// What `Unit_draw_hud` puts where (§10.6, §10.10), pixel by pixel, from
    /// the HUD's origin: `led` the LED cells' colours.
    fn game_hud(world: &Civ3World, u: &Civ3Unit, led: [[u8; 4]; 3]) -> BTreeMap<(i32, i32), [u8; 4]> {
        let mut out = BTreeMap::new();
        let [attack, defence, movement, hp_bonus, class, _, _] = world.unit_type_stats[u.unit_type as usize];
        let mut rect = |c: [u8; 4], (x0, y0, x1, y1): (i32, i32, i32, i32)| {
            for y in y0..y1 {
                for x in x0..x1 {
                    out.insert((x, y), c);
                }
            }
        };
        let max = (world.experience_hit_points[u.experience as usize] + hp_bonus).max(1);
        let hp = (max - u.damage).clamp(0, 9999);
        let pitch = if 5 * max - 1 > 40 { (41 / max).max(2) } else { 5 };
        let bar = (pitch * max - 1).min(40);
        let (left, bottom) = (6, 24);
        let has_bar = attack > 0 || defence > 0;
        if has_bar {
            rect([0, 0, 0, 255], (left, bottom - bar, left + 2, bottom));
        }
        let color = if hp <= 1 {
            [255, 0, 0, 255]
        } else if 3 * u.damage < max || u.damage == 0 {
            [0, 255, 0, 255]
        } else if 3 * u.damage < 2 * max {
            [255, 255, 0, 255]
        } else {
            [255, 0, 0, 255]
        };
        let mut seg_bottom = bottom;
        for _ in 0..if has_bar { hp.min(20) } else { 0 } {
            rect(color, (left, seg_bottom - pitch + 1, left + 2, seg_bottom));
            seg_bottom -= pitch;
        }
        let left_moves = movement * 3 - u.moves;
        let white = [255; 4];
        if has_bar && class == 0 && u.state == STATE_FORTIFIED && left_moves > 0 {
            let (x0, y0, x1, y1) = (left - 1, bottom - bar - 1, left + 2, bottom);
            rect(white, (x0, y0, x1 + 1, y0 + 1));
            rect(white, (x0, y1, x1 + 1, y1 + 1));
            rect(white, (x0, y0 + 1, x0 + 1, y1));
            rect(white, (x1, y0 + 1, x1 + 1, y1));
        }
        if u.civ == world.player {
            let k = if left_moves <= 0 { 2 } else if u.moves != 0 { 1 } else { 0 };
            rect(led[k], (4, 18 - bar, 10, 24 - bar));
        }
        let n = world.unit_tiles.iter().filter(|&&(x, y, c)| x == u.x && y == u.y && c < 0).count().clamp(1, 8) as i32;
        if !u.always_on_top && n > 1 {
            for i in 0..n {
                rect(white, (5, 26 + 2 * i, 9, 27 + 2 * i));
            }
        }
        out
    }

    /// The HUD's own description with the LED sheet's image as civ3.toml
    /// cuts it (each LED one colour, as `UnitArt::led` without the file).
    fn hud_compiled() -> Compiled {
        let desc = format!(
            "grid = {{ layout = \"staggered\", step = [64, 32] }}\n[images.movement_led]\nsource = \"rects:44x8;0,200,0,255:1,1,6,6;200,200,0,255:15,1,6,6;200,0,0,255:29,1,6,6\"\n{}",
            hud::description()
        );
        struct NoFiles;
        impl render_desc::ImageLoader for NoFiles {
            fn load(&self, source: &str, _: &toml::Table) -> Result<Vec<tile_render::RgbaImage>, String> {
                Err(format!("no file {source}"))
            }
        }
        render_desc::Description::parse(&desc).unwrap().compile(&NoFiles, 4096).unwrap()
    }

    /// `sprites` drawn by the reference renderer in a view at `zoom`
    /// (showing zoomed art: drawn at its zoom from the first shape on).
    fn drawn(compiled: &Compiled, sprites: Vec<scene::FreeSprite>, size: (u32, u32), zoom: (u32, u32)) -> tile_render::RgbaImage {
        let mut scene = scene::Scene::empty(scene::WorldShape { cols: 1, rows: 1, wrap_x: false, wrap_y: false }, compiled.layers.len());
        scene.sprites = sprites;
        let world = tile_viewer::scene_world(compiled, &scene);
        let camera = tile_render::Camera { zoom, zoomed_art: true, ..tile_render::Camera::new((size.0 * zoom.0 / zoom.1, size.1 * zoom.0 / zoom.1)) };
        tile_render::reference::render(&world, &compiled.atlas, &camera, 0, [105, 119, 73, 255])
    }

    /// Units showing every part of the HUD: bars of several heights and
    /// fills, fortified frames, the LEDs, stack lines.
    fn hud_states() -> Vec<(Civ3World, Civ3Unit)> {
        let mut out = Vec::new();
        let mut w = world();
        w.unit_type_stats.push([0, 0, 1, 0, 0, 0, 0]);
        for bonus in [0, 4, 9, 17, 30] {
            w.unit_type_stats[0][3] = bonus;
            for damage in [0, 2, 5, 12] {
                for (state, moves, civ, stack) in [(STATE_FORTIFIED, 1, 0, 3), (STATE_FORTIFIED, 3, 1, 9), (0, 2, 0, 2), (0, 0, 0, 1)] {
                    w.unit_tiles = vec![(4, 6, -1); stack];
                    out.push((w.clone(), Civ3Unit { x: 4, y: 6, damage, state, moves, civ, ..Default::default() }));
                }
            }
        }
        out
    }

    #[test]
    fn the_hud_at_one_drawn_at_the_views_resolution_is_its_sprites_at_whole_zooms() {
        // At 1:1 (scale 16) and k window pixels per world pixel, the
        // rectangles laid out at the window's resolution are exactly the
        // sprites scaled k times: the rounding rule changes nothing there.
        let compiled = hud_compiled();
        let mut art = UnitArt::new(GameFiles::complete("/nonexistent"));
        for (w, u) in hud_states() {
            let pieces = hud(&w, &u, (64, 80));
            let sprites: Vec<_> = pieces.iter().flat_map(|p| free_sprite(&compiled, p, 0)).collect();
            let rects: Vec<_> = pieces.iter().flat_map(|p| hud_rects(&mut art, &Piece { hud_scale: 16, ..p.clone() }, 0)).collect();
            assert!(rects.len() > pieces.len());
            for k in 1..=4 {
                assert!(drawn(&compiled, sprites.clone(), (64, 100), (k, 1)) == drawn(&compiled, rects.clone(), (64, 100), (k, 1)),
                    "{u:?} (bonus {}, tiles {}) at {k}x", w.unit_type_stats[0][3], w.unit_tiles.len());
            }
        }
    }

    /// The runs of colours (colour, length) along `pixels`, the background
    /// left out.
    fn runs(pixels: impl Iterator<Item = [u8; 4]>) -> Vec<([u8; 4], u32)> {
        let mut out: Vec<([u8; 4], u32)> = Vec::new();
        for c in pixels {
            match out.last_mut() {
                Some((last, n)) if *last == c => *n += 1,
                _ => out.push((c, 1)),
            }
        }
        out.retain(|(c, _)| *c != [105, 119, 73, 255]);
        out
    }

    #[test]
    fn enlarged_huds_keep_every_segment_gap_and_border_one_width_in_window_pixels() {
        use viewer_settings::accessibility::Accessibility;
        let compiled = hud_compiled();
        let mut art = UnitArt::new(GameFiles::complete("/nonexistent"));
        let (green, black, white) = ([0, 255, 0, 255], [0, 0, 0, 255], [255, 255, 255, 255]);
        let mut w = world();
        w.unit_type_stats[0][3] = 2;
        // (Another player's: no LED over the frame's top.)
        let u = Civ3Unit { x: 4, y: 6, damage: 0, state: STATE_FORTIFIED, moves: 1, civ: w.player + 1, ..Default::default() };
        let max = max_hp(&w, &u);
        for index in 1..=3 {
            let scale = viewer_settings::accessibility::HUD_SCALES[index];
            for zoom in [(2, 1), (3, 1), (3, 2), (1, 1)] {
                let a = Accessibility { hud_size: index, ..Default::default() };
                let pieces = accessible_pieces(hud(&w, &u, (96, 140)), &a);
                let rects: Vec<_> = pieces.iter().flat_map(|p| hud_rects(&mut art, p, 0)).collect();
                let image = drawn(&compiled, rects, (128, 160), zoom);
                let e = f64::from(scale) * f64::from(zoom.0) / f64::from(zoom.1);
                let px = |len: f64| (len * e + 0.5).floor() as u32;
                // Down the bar's middle: the frame's top, then segments a
                // gap apart (no gap above the top one), the frame's bottom.
                let column = (0..image.width).find(|&x| (0..image.height).any(|y| image.get(x, y) == green)).unwrap() + px(1.0) / 2;
                let down = runs((0..image.height).map(|y| image.get(column, y)));
                let colours: Vec<_> = down.iter().map(|r| r.0).collect();
                let mut want = vec![white];
                for k in 0..max { if k > 0 { want.push(black); } want.push(green); }
                want.push(white);
                assert_eq!(colours, want, "{scale}x at {zoom:?}");
                let lengths: Vec<_> = down.iter().map(|r| r.1).collect();
                let (pitch, _) = hud::pitch_and_height(max);
                for (i, &(c, n)) in down.iter().enumerate() {
                    let want = if c == green { px(f64::from(pitch - 1)) } else { px(1.0) };
                    assert_eq!(n, want, "{scale}x at {zoom:?}: run {i} of {lengths:?}");
                }
                // Across a segment: the frame's sides as wide as its top.
                let row = (0..image.height).find(|&y| image.get(column, y) == green).unwrap();
                let across = runs((0..image.width).map(|x| image.get(x, row)));
                assert_eq!(across.iter().map(|r| r.0).collect::<Vec<_>>(), [white, green, white], "{scale}x at {zoom:?}");
                assert_eq!(across.iter().map(|r| r.1).collect::<Vec<_>>(), [px(1.0), px(2.0), px(1.0)], "{scale}x at {zoom:?}");
            }
        }
    }

    #[test]
    fn enlarged_huds_draw_over_their_unit_and_under_what_comes_later() {
        use viewer_settings::accessibility::Accessibility;
        let compiled = hud_compiled();
        let mut art = UnitArt::new(GameFiles::complete("/nonexistent"));
        let mut w = world();
        w.unit_type_stats[0][3] = 2;
        let u = Civ3Unit { x: 4, y: 6, civ: 0, ..Default::default() };
        let pieces = accessible_pieces(hud(&w, &u, (96, 140)), &Accessibility { hud_size: 2, ..Default::default() });
        // A body under it, a solid over half of it (as an effect drawn
        // after the units would be), all in the pass after the units.
        let under = scene::FreeSprite { x: 40, y: 60, solid: Some(scene::SolidRect { width: 80, height: 100, rgba: [9, 9, 200, 255] }), ..Default::default() };
        let over = scene::FreeSprite { x: 40, y: 60, solid: Some(scene::SolidRect { width: 32, height: 100, rgba: [200, 9, 9, 255] }), ..Default::default() };
        let mut sprites = vec![under];
        sprites.extend(pieces.iter().flat_map(|p| hud_rects(&mut art, p, 0)));
        sprites.push(over);
        let image = drawn(&compiled, sprites, (128, 160), (2, 1));
        let row = (0..image.height).find(|&y| (0..image.width).any(|x| image.get(x, y) == [0, 255, 0, 255])).unwrap();
        let reds = (0..image.width).filter(|&x| image.get(x, row) == [200, 9, 9, 255]).count();
        assert_eq!(reds, 64, "the later solid covers the bar's row where it lies");
        assert!((0..image.width).any(|x| image.get(x, row) == [0, 255, 0, 255]), "the bar over the body");
        // Clipped by its view (as a split's divider clips each pane).
        let mut scene = scene::Scene::empty(scene::WorldShape { cols: 1, rows: 1, wrap_x: false, wrap_y: false }, compiled.layers.len());
        scene.sprites = pieces.iter().flat_map(|p| hud_rects(&mut art, p, 0)).collect();
        let world = tile_viewer::scene_world(&compiled, &scene);
        let x0 = (0..image.width).find(|&x| image.get(x, row) == [0, 255, 0, 255]).unwrap() as i32;
        let camera = tile_render::Camera { zoom: (2, 1), zoomed_art: true, target_clip: Some([0, 0, x0 + 1, 1000]), ..tile_render::Camera::new((256, 320)) };
        let clipped = tile_render::reference::render(&world, &compiled.atlas, &camera, 0, [105, 119, 73, 255]);
        assert!((0..clipped.height).all(|y| (x0 + 1..256).all(|x| clipped.get(x as u32, y) == [105, 119, 73, 255])), "nothing drawn past the view's clip");
        assert_eq!(clipped.get(x0 as u32, row), [0, 255, 0, 255]);
    }

    #[test]
    fn an_enlarged_hud_slides_with_its_unit() {
        use viewer_settings::accessibility::Accessibility;
        let install = std::env::var("CIV3_INSTALL").unwrap_or_default();
        if !std::path::Path::new(&install).join("Art").is_dir() {
            return eprintln!("no Civ III installation, skipped");
        }
        let (width, height) = (16, 16);
        let mut world = Civ3World {
            width, height, player: 1, color_tables: vec![0, 3],
            unit_type_keys: vec!["PRTO_Warrior".into()], unit_type_stats: vec![[1, 1, 1, 0, 0, 0, 0]], experience_hit_points: vec![3],
            tiles: vec![crate::world::Civ3Tile { city: -1, ..Default::default() }; (width * height / 2) as usize],
            ..Default::default()
        };
        let from = (64 * 6 + 64, 32 * 4 + 32);
        world.units = vec![Civ3Unit { id: 1, x: 6, y: 4, civ: 1, pixel: (from.0 + 20, from.1 + 10), moving: true, animation: 1, direction: 3, visible: true, ..Default::default() }];
        world.current_unit = Some(1);
        let mut art = UnitArt::new(civ3_assets::GameFiles::complete(&install));
        let text = format!("{}{}", crate::assets::BUILTIN_DESC, Needed::of(&world, &mut art).description());
        let compiled = crate::assets::compile(&text, civ3_assets::GameFiles::complete(&install)).unwrap();
        let view = Civ3View { tile_x: (0, width - 1), tile_y: (0, height - 1), ..Default::default() };
        let mapper = crate::scene_map::Mapper::new(&compiled);
        let sliding = HashMap::from([(1, crate::unit_slides::Shown::Sliding { serial: 77, from })]);
        let mut scene = mapper.scene(&world, &view, (1100, 600), 0);
        let a = Accessibility { hud_size: 3, ..Default::default() };
        place_sliding(&world, &view, &mut art, &compiled, None, &mut UnitMemory::default(), &mut scene, &a, &sliding, selected(&world));
        let m = &scene.motions[0];
        let moving = &scene.sprites[m.sprites.0 as usize..m.sprites.1 as usize];
        let rects: Vec<_> = moving.iter().filter(|s| s.output_rect.is_some()).collect();
        assert!(!rects.is_empty(), "the HUD's rectangles move with the unit");
        assert!(scene.sprites.iter().filter(|s| s.output_rect.is_some()).count() == rects.len(), "all of them");
        // From the bar's bottom centre on the tile the game has it on.
        assert!(rects.iter().all(|s| (s.x, s.y) == (from.0 - 32 + 7, from.1 - 32 + 24)));
        // And the arrow over it.
        assert_eq!(focus_motion(&world, &sliding), Some(scene::FocusMotion { key: 1, from }));
        let held = HashMap::from([(1, crate::unit_slides::Shown::Held((from.0 + 64, from.1 + 32)))]);
        assert_eq!(focus_motion(&world, &held), Some(scene::FocusMotion { key: 1, from: (from.0 + 64, from.1 + 32) }));
        assert_eq!(focus_motion(&world, &HashMap::new()), Some(scene::FocusMotion { key: 1, from: world.units[0].pixel }), "selected: moved along a walk it starts");
        world.current_unit = None;
        assert_eq!(focus_motion(&world, &HashMap::new()), None);
    }

    #[test]
    fn the_hud_art_draws_what_the_game_does() {
        // The LED sheet's image as civ3.toml cuts it, each LED one colour.
        let led = [[0, 200, 0, 255], [200, 200, 0, 255], [200, 0, 0, 255]];
        let desc = format!(
            "grid = {{ layout = \"staggered\", step = [64, 32] }}\n[images.movement_led]\nsource = \"rects:44x8;0,200,0,255:1,1,6,6;200,200,0,255:15,1,6,6;200,0,0,255:29,1,6,6\"\n{}",
            hud::description()
        );
        struct NoFiles;
        impl render_desc::ImageLoader for NoFiles {
            fn load(&self, source: &str, _: &toml::Table) -> Result<Vec<tile_render::RgbaImage>, String> {
                Err(format!("no file {source}"))
            }
        }
        let compiled = render_desc::Description::parse(&desc).unwrap().compile(&NoFiles, 4096).unwrap();
        // Our pieces' sprites drawn in order, from the HUD's origin.
        let ours = |world: &Civ3World, u: &Civ3Unit| {
            let mut out = BTreeMap::new();
            for p in hud(world, u, (32, 32)) {
                assert_eq!(p.at, (0, 0));
                let (set, _) = compiled.set(&p.set).unwrap_or_else(|| panic!("no sprite {}", p.set));
                let s = compiled.atlas.sprites[compiled.sets.frame(set, 0).unwrap().0 as usize];
                assert_eq!(s.scaling, tile_render::KEEP_SIZE, "{}: the HUD keeps its size zoomed out", p.set);
                let page = &compiled.atlas.pages[s.page as usize];
                for y in 0..s.height {
                    for x in 0..s.width {
                        let c = page.get(s.atlas_x + x, s.atlas_y + y);
                        if c[3] != 0 {
                            out.insert((s.anchor_x + x as i32, s.anchor_y + y as i32), c);
                        }
                    }
                }
            }
            out
        };
        let mut w = world();
        w.unit_type_stats.push([0, 0, 1, 0, 0, 0, 0]);
        let mut checked = 0;
        for bonus in [0, 1, 4, 6, 9, 13, 17, 30] {
            w.unit_type_stats[0][3] = bonus;
            for damage in [0, 1, 2, 3, 5, 8, 12, 40] {
                for (state, moves, civ, stack) in [(0, 0, 0, 1), (STATE_FORTIFIED, 1, 0, 3), (STATE_FORTIFIED, 3, 1, 9), (0, 2, 0, 2)] {
                    for unit_type in [0, 1] {
                        w.unit_tiles = vec![(4, 6, -1); stack];
                        let u = Civ3Unit { x: 4, y: 6, unit_type, damage, state, moves, civ, ..Default::default() };
                        assert_eq!(ours(&w, &u), game_hud(&w, &u, led), "bonus {bonus}, damage {damage}, state {state}, moves {moves}, civ {civ}, stack {stack}");
                        checked += 1;
                    }
                }
            }
        }
        assert_eq!(checked, 512);
    }

    /// The game's frame advance of an `FLC_Animation` (0x402B18..0x402C4C)
    /// for a frame time of `ms` (seconds as a float, `ms * 0.001`): each
    /// animator tick adds its elapsed seconds (0x405FF0: the tick's own if
    /// at most 0.5 s), and every frame time used up shows the next of
    /// `frames` frames. The frame shown after each of `ticks` (seconds).
    fn game_cursor_frames(ms: u32, frames: i32, ticks: &[f32]) -> Vec<i32> {
        let duration = ms as f32 * 0.001_f32;
        let (mut used, mut frame) = (0.0_f32, 0);
        ticks.iter().map(|&elapsed| {
            let mut pending = elapsed;
            while used + pending > duration {
                pending -= duration - used;
                used = 0.0;
                frame = (frame + 1) % frames;
            }
            used += pending;
            frame
        }).collect()
    }

    #[test]
    fn the_viewer_clock_shows_the_games_cursor_frames_at_the_games_rate() {
        // Animator ticks as uneven as emulation makes them (16..140 ms).
        let ticks: Vec<f32> = (0..2000u32).map(|i| (16 + (i * 37) % 125) as f32 / 1000.0).collect();
        let game = game_cursor_frames(CURSOR_FRAME_MS, 30, &ticks);
        let mut at_ms = 0.0_f64;
        let mut checked = 0;
        for (elapsed, frame) in ticks.iter().zip(game) {
            at_ms += f64::from(*elapsed) * 1000.0;
            // (Single-precision sums: a boundary may land a hair either side.)
            let off = at_ms % f64::from(CURSOR_FRAME_MS);
            if off < 0.5 || off > f64::from(CURSOR_FRAME_MS) - 0.5 { continue; }
            let shown = tile_render::layer_frame_of(0, at_ms as u32, tile_render::HOST_CLOCK | CURSOR_FRAME_MS, 0, 30);
            assert_eq!(shown as i32, frame, "at {at_ms:.1} ms");
            checked += 1;
        }
        assert!(checked > 1900, "{checked}");
        assert_eq!(30 * CURSOR_FRAME_MS, 2490, "a pulse every 2.49 s");
    }

    #[test]
    fn the_selection_cursor_animates_on_the_viewer_clock_with_the_game_frozen() {
        let install = std::env::var("CIV3_INSTALL").unwrap_or_default();
        if !std::path::Path::new(&install).join("Art").is_dir() {
            return eprintln!("no Civ III installation, skipped");
        }
        // The game's frame time, read from the file as 0x4053F7 reads it.
        let flc = std::fs::read(std::path::Path::new(&install).join("Art/Animations/Cursor/Cursor.flc")).unwrap();
        let (frames, total_ms) = (u16::from_le_bytes([flc[0x62], flc[0x63]]) as u32, u32::from_le_bytes(flc[0x6C..0x70].try_into().unwrap()));
        assert_eq!((frames, total_ms / frames), (30, CURSOR_FRAME_MS));
        let files = || civ3_assets::GameFiles::complete(&install);
        let mut art = UnitArt::new(files());
        let mut world = Civ3World { player: 1, color_tables: vec![0, 3], width: 16, height: 16, ..Default::default() };
        world.tiles = vec![crate::world::Civ3Tile { city: -1, ..Default::default() }; (world.width * world.height / 2) as usize];
        let unit = Civ3Unit { id: 1, x: 4, y: 4, civ: 1, container: -1, visible: true, pixel: (64 * 4 + 64, 32 * 4 + 32), ..Default::default() };
        world.units = vec![unit];
        (world.current_unit, world.selection) = (Some(1), Some((1, 0)));
        let desc = format!("{}{}", crate::assets::BUILTIN_DESC, Needed::of(&world, &mut art).description());
        let compiled = crate::assets::compile(&desc, files()).unwrap();
        for layer in ["unit_cursor", "unit_over_cursor"] {
            let spec = compiled.layers.iter().find(|l| l.name == layer).unwrap();
            assert_eq!(spec.ticks_per_frame, tile_render::HOST_CLOCK | CURSOR_FRAME_MS, "{layer} runs on the viewer's clock");
        }
        let cursor = pieces(&world, &mut art, &world.units[0], None).into_iter().find(|p| p.part == Part::Cursor).unwrap();
        assert_eq!((cursor.viewer_ms, cursor.phase), (CURSOR_FRAME_MS, 0));
        let (set, _) = compiled.set(&cursor.set).unwrap();
        assert_eq!((0..).map_while(|i| compiled.sets.frame(set, i)).count(), 30, "the set is the cursor's 30 frames");
        // Its glow is translucent smoke (indices 224..239), its own
        // animation of the same 30 frames, which takes the unit's pieces
        // off the layers (`place`): as free sprites, both whole animations
        // on the viewer's clock.
        let smoke = smoke_set(&compiled, &cursor).expect("the cursor's smoke animation");
        assert_eq!(compiled.sets.frame(smoke, 30), None);
        let free = free_sprites(&world, &mut art, &compiled, None);
        let on_clock = |set: tile_render::SpriteSetId| free.iter().any(|s| s.set == set.raw() && s.ticks_per_frame == tile_render::HOST_CLOCK | CURSOR_FRAME_MS && s.phase == 0);
        assert!(on_clock(set) && on_clock(smoke));
        // On the GPU: one scene (the game frozen), the viewer's clock k
        // frames on, shows what the game shows at its frame k.
        let gpu = tile_render::Headless::new().expect("GPU");
        let native = Civ3View { tile_x: (0, 16), tile_y: (0, 16), ..Default::default() };
        let camera = tile_render::Camera { x: 192, y: 96, ..tile_render::Camera::new((256, 128)) };
        let render = |world: &Civ3World, art: &mut UnitArt, host_ms: u32| {
            let mut scene = crate::scene_map::Mapper::new(&compiled).scene(world, &native, (256, 128), 7);
            place(world, &native, art, &compiled, None, &mut UnitMemory::default(), &mut scene);
            let mut renderer = tile_render::TileRenderer::new(&gpu.device, wgpu::TextureFormat::Rgba8Unorm, civ3_ui::viewer::SHADERS);
            renderer.set_atlas(&gpu.device, &gpu.queue, &compiled.atlas);
            renderer.set_world(&gpu.device, &tile_viewer::scene_world(&compiled, &scene));
            renderer.set_host_tick_ms(host_ms);
            gpu.render_views(&mut renderer, &[camera], (256, 128), scene.tick, [0, 0, 0, 255])
        };
        let mut seen = std::collections::HashSet::new();
        for k in [0, 1, 7, 15, 22, 29, 30] {
            let live = render(&world, &mut art, k * CURSOR_FRAME_MS + 41);
            let mut traced = world.clone();
            traced.selection = Some((1, (k % 30) as i32));
            assert_eq!(live.pixels, render(&traced, &mut art, 0).pixels, "viewer frame {k} is the game's frame {}", k % 30);
            seen.insert(live.pixels);
        }
        assert!(seen.len() >= 5, "the cursor's frames differ: it pulses");
        // Hidden by the game (no selection shown): nothing on the clock.
        world.selection = None;
        assert_eq!(render(&world, &mut art, 0).pixels, render(&world, &mut art, 15 * CURSOR_FRAME_MS).pixels);
    }

    #[test]
    fn selected_unit_focus_does_not_blink_or_reveal_an_unshown_unit() {
        let mut world = Civ3World { current_unit: Some(17), units: vec![Civ3Unit { id: 17, visible: true, pixel: (3207, 2003), ..Default::default() }], ..Default::default() };
        for cursor in [Some((17, 0)), None, Some((17, 3)), None] {
            world.selection = cursor;
            assert_eq!(focus(&world), Some((3207, 2003)));
        }
        world.units[0].pixel = (3213, 2009);
        assert_eq!(focus(&world), Some((3213, 2009)), "movement remains a real focus change");
        world.units[0].visible = false;
        assert_eq!(focus(&world), None);
        world.units[0].visible = true;
        world.current_unit = None;
        world.selection = Some((17, 2));
        assert_eq!(focus(&world), Some((3213, 2009)), "historical traces retain selection focus");
    }

    #[test]
    fn units_pick_their_colours_hidden_nationality_and_armies_included() {
        // Player 1 looks at civ 2's units (colour tables 5, 7, 9): one of
        // hidden nationality (barbarian colours, ntp 5), one not.
        let hidden = 1 << civ3_sys::layout::UTA_HIDDEN_NATIONALITY;
        let mut w = Civ3World { player: 1, color_tables: vec![5, 7, 9], unit_type_stats: vec![[1, 1, 1, 0, 0, 0, hidden], [1, 1, 1, 0, 0, 0, 0]], ..Default::default() };
        let u = |unit_type| Civ3Unit { civ: 2, unit_type, army_size: 2, army_member: Some(5), ..Default::default() };
        let palette = |w: &Civ3World, unit: &Civ3Unit| Recolor::civ(colors(w, color_civ(w, unit))).palette();
        assert_eq!((palette(&w, &u(0)), palette(&w, &u(1))), ("ntp@5".to_owned(), "ntp@9".to_owned()));
        // Its owner, and the debug mode showing everything, see its colours.
        w.player = 2;
        assert_eq!(palette(&w, &u(0)), "ntp@9");
        (w.player, w.debug_mode_bits) = (1, 8);
        assert_eq!(palette(&w, &u(0)), "ntp@9");
        // An army: entries 64..127 from civ 0's table for its two members,
        // its own after; one image of the file for every colour.
        w.debug_mode_bits = 0;
        let army = army_recolor(&w, &u(1));
        assert_eq!(army.palette(), "ntp@9");
        assert_eq!(army.art_kind(), "#army9a5x2");
        let hidden_army = army_recolor(&w, &u(0));
        assert_eq!(hidden_army.palette(), "ntp@5");
        assert_eq!(hidden_army.art_kind(), "#army9a5x2", "flags retain the real owner colour even with hidden nationality");
        let file = AnimFile { path: "Art/Units/A/A.flc".into(), frames_per_direction: 1, chunks: 16, size: (8, 8), anchor: (0, 0) };
        let mut needed = Needed::default();
        needed.files.insert(file.path.clone(), (file, [army, Recolor::civ(9), Recolor::civ(7)].into()));
        let d = needed.description();
        assert!(d.contains("palette_range = [0, 0]") && d.contains("palette2_map = { 96 = 0"), "{d}");
        assert_eq!(d.matches("source = \"Art/Units/A/A.flc\"").count(), 4, "shadow, smoke, body, army body: {d}");
        assert!(d.contains("remap = [0, 64]") && !d.contains("remap = [0, 128]"));
    }

    #[test]
    fn bars_are_numbered_without_gaps() {
        let mut seen = BTreeSet::new();
        for max in 1..=40 {
            for hp in 0..=max {
                for color in [hud::GREEN, hud::YELLOW, hud::RED] {
                    seen.insert(hud::bar_index(max, hp, color));
                }
            }
        }
        assert_eq!(seen.into_iter().collect::<Vec<_>>(), (0..753).collect::<Vec<_>>());
    }

    #[test]
    fn units_take_their_tiles_slots_in_the_animators_order() {
        let world = Civ3World { width: 20, height: 20, wrap_x: true, ..Default::default() };
        let view = Civ3View { tile_x: (16, 30), tile_y: (2, 12), ..Default::default() };
        let at = |x, y| Civ3Unit { x, y, ..Default::default() };
        // Rows top to bottom, right to left (across the wrap: 1 is 21, right
        // of 19); a moving unit over the one under it; then an always-on-top
        // unit back on an earlier tile, and all after it, free.
        let units = [at(19, 3), at(1, 5), at(17, 5), at(17, 5), at(4, 6), at(2, 6), at(5, 3), at(8, 8)];
        let refs: Vec<&Civ3Unit> = units.iter().collect();
        let got = slots(&world, &view, &refs, (10, 20));
        assert_eq!(got, vec![Some(0), Some(0), Some(0), Some(1), Some(0), Some(0), None, None]);
        // A third unit on a tile does not fit either.
        let three = [at(4, 6), at(4, 6), at(4, 6), at(2, 6)];
        let refs: Vec<&Civ3Unit> = three.iter().collect();
        assert_eq!(slots(&world, &view, &refs, (10, 20)), vec![Some(0), Some(1), None, None]);
    }

    /// The selected unit's depth among its neighbours, as drawn (`--ignored
    /// --nocapture`, `CIV3_INSTALL`): idle beside units on the tiles in
    /// front of and behind it, idle in a city, and half way to the tile in
    /// front and almost there, written to
    /// `/tmp/c3r-ws-layer/<stage>-<case>.ppm`
    /// (`C3R_DEPTH_STAGE`).
    #[test]
    #[ignore]
    fn the_selected_unit_s_depth_rendered() {
        let install = std::env::var("CIV3_INSTALL").unwrap_or_default();
        let stage = std::env::var("C3R_DEPTH_STAGE").unwrap_or_else(|_| "now".into());
        let (width, height) = (16, 12);
        let tile = crate::world::Civ3Tile { city: -1, explored: !0, visibility: !0, fow_status: !0, v3: !0, visibility_d0: !0, ..Default::default() };
        let base = Civ3World {
            width, height, player: 1, color_tables: vec![0, 3, 5],
            unit_type_keys: vec!["PRTO_Spearman".into(), "PRTO_Horseman".into()], unit_type_stats: vec![[1, 2, 1, 0, 0, 0, 0], [2, 1, 2, 0, 0, 0, 0]], experience_hit_points: vec![3],
            tiles: vec![tile; (width * height / 2) as usize],
            ..Default::default()
        };
        let at = |id, x: i32, y: i32, unit_type| Civ3Unit { id, x, y, civ: 1, unit_type, pixel: (64 * x + 64, 32 * y + 32), animation: 1, direction: 3, visible: true, ..Default::default() };
        // (In the animator's order: rows top to bottom, each from its right end.)
        let neighbours = vec![at(3, 6, 2, 1), at(2, 5, 3, 1), at(1, 6, 4, 0), at(4, 7, 5, 1), at(5, 6, 6, 1)];
        let mut cases: Vec<(&str, Civ3World, HashMap<i32, crate::unit_slides::Shown>, (i32, i32))> = Vec::new();
        cases.push(("idle", Civ3World { units: neighbours.clone(), current_unit: Some(1), ..base.clone() }, HashMap::new(), (0, 0)));
        let mut city = Civ3World { units: neighbours.clone(), current_unit: Some(1), cities: vec![crate::world::Civ3City { id: 9, x: 6, y: 4, civ: 1, size: 8, ..Default::default() }], ..base.clone() };
        city.tiles[(4 * width / 2 + 6 / 2) as usize].city = 9;
        cases.push(("city", city, HashMap::new(), (0, 0)));
        let walking = HashMap::from([(1, crate::unit_slides::Shown::Sliding { serial: 1, from: (64 * 6 + 64, 32 * 4 + 32) })]);
        cases.push(("walk", Civ3World { units: neighbours.clone(), current_unit: Some(1), ..base.clone() }, walking.clone(), (32, 16)));
        cases.push(("walk-late", Civ3World { units: neighbours.clone(), current_unit: Some(1), ..base.clone() }, walking, (52, 26)));
        let mut art = UnitArt::new(civ3_assets::GameFiles::complete(&install));
        let text = format!("{}{}", crate::assets::BUILTIN_DESC, Needed::of(&cases[0].1, &mut art).description());
        let compiled = crate::assets::compile(&text, civ3_assets::GameFiles::complete(&install)).unwrap();
        std::fs::create_dir_all("/tmp/c3r-ws-layer").unwrap();
        for (name, world, sliding, walk) in &cases {
            let view = Civ3View { tile_x: (0, width - 1), tile_y: (0, height - 1), camera_x: 64 * 3, camera_y: 32 * 1, ..Default::default() };
            let viewport = (384, 256);
            let mapper = crate::scene_map::Mapper::new(&compiled);
            let mut scene = mapper.scene(world, &view, viewport, 0);
            place_sliding(world, &view, &mut art, &compiled, None, &mut UnitMemory::default(), &mut scene, &Default::default(), sliding, selected(world));
            // The renderer's move along the walk (`tile_viewer::piece_motions`).
            for m in scene.motions.clone() {
                if m.key == 1 {
                    tile_viewer::move_motion(&mut scene, &m, *walk);
                }
            }
            let camera = tile_viewer::scene_cameras(&scene, viewport, crate::scene_map::OVERHANG)[0];
            let mut drawn = tile_viewer::scene_world(&compiled, &scene);
            drawn.free.retain(|s| s.blend != tile_render::Blend::NativePaletteAlpha);
            let image = tile_render::reference::render(&drawn, &compiled.atlas, &camera, 0, [40, 40, 40, 255]);
            let mut ppm = format!("P6 {} {} 255\n", image.width, image.height).into_bytes();
            for p in &image.pixels { ppm.extend_from_slice(&p[..3]); }
            std::fs::write(format!("/tmp/c3r-ws-layer/{stage}-{name}.ppm"), ppm).unwrap();
        }
    }

    /// Units moving, attacking, selected, always on top and third on a
    /// tile, on the unit layers and as free sprites (both of `place`'s
    /// ways, and `free_sprites`), zoomed in and out, against the game's art
    /// (`CIV3_INSTALL`; skipped without it): every piece is drawn through
    /// the palette row of its colours (the disc `disc@NN`, body and banner
    /// the owner's `ntp@NN`, the cursor the viewer's), and the units look
    /// the same whichever way they go.
    #[test]
    fn units_keep_their_colours_on_every_path() {
        let install = std::env::var("CIV3_INSTALL").unwrap_or_default();
        if !std::path::Path::new(&install).join("Art").is_dir() {
            return eprintln!("no Civ III installation, skipped");
        }
        let (width, height) = (16, 16);
        let mut world = Civ3World {
            width,
            height,
            player: 1,
            color_tables: vec![0, 3, 1, 12],
            preferences: SHOW_TEAM_COLOR_DISC,
            unit_type_keys: vec!["PRTO_Bomber".into()],
            unit_type_stats: vec![[12, 1, 1, 0, 2, 0, 0]],
            experience_hit_points: vec![3],
            tiles: vec![crate::world::Civ3Tile { city: -1, ..Default::default() }; (width * height / 2) as usize],
            ..Default::default()
        };
        let at = |id, x: i32, y: i32, civ| Civ3Unit { id, x, y, civ, pixel: (64 * x + 64, 32 * y + 32), animation: 1, direction: 3, visible: true, ..Default::default() };
        world.units = vec![
            // On its way (offset), running.
            Civ3Unit { pixel: (64 * 8 + 64 + 21, 32 * 4 + 32 - 11), animation: 2, frame: 3, moving: true, ..at(1, 8, 4, 2) },
            at(2, 4, 4, 3),
            // Attacking (bombing).
            Civ3Unit { animation: 3, frame: 5, ..at(3, 6, 6, 2) },
            // Three on a tile: the third, and all after it, free.
            at(4, 10, 10, 3),
            Civ3Unit { pixel: (64 * 10 + 64 - 9, 32 * 10 + 32 + 5), moving: true, animation: 2, ..at(5, 10, 10, 2) },
            at(6, 10, 10, 3),
            // Always on top, flying over a tile earlier in the order.
            Civ3Unit { pixel: (64 * 2 + 64 + 30, 32 * 2 + 32 - 17), always_on_top: true, moving: true, animation: 2, frame: 1, ..at(7, 2, 2, 2) },
        ];
        let mut art = UnitArt::new(civ3_assets::GameFiles::complete(&install));
        let text = format!("{}{}", crate::assets::BUILTIN_DESC, Needed::of(&world, &mut art).description());
        let compiled = crate::assets::compile(&text, civ3_assets::GameFiles::complete(&install)).unwrap();
        let row = |name: String| {
            let r = compiled.palette(&name).unwrap_or_else(|| panic!("no palette {name}"));
            assert_ne!(r, 0);
            r
        };
        // The row each piece must be drawn with (0: none).
        let table = |civ: i32| world.color_tables[civ as usize];
        let expected = |p: &Piece, u: &Civ3Unit| match p.part {
            Part::Disc => row(format!("disc@{}", table(u.civ))),
            Part::Cursor => row(format!("ntp@{}", table(world.player))),
            Part::Body | Part::Banner => row(format!("ntp@{}", table(u.civ))),
            _ => 0,
        };
        let units_pass = unit_passes(&compiled).0;
        for selected in [None, Some(1), Some(3), Some(5), Some(7)] {
            world.selection = selected.map(|id| (id, 2));
            for zoomed_out in [false, true] {
                let view = Civ3View { tile_x: (0, width - 1), tile_y: (0, height - 1), zoomed_out, ..Default::default() };
                let viewport = (1100, 600);
                let mapper = crate::scene_map::Mapper::new(&compiled);
                let mut layered = mapper.scene(&world, &view, viewport, 0);
                place(&world, &view, &mut art, &compiled, None, &mut UnitMemory::default(), &mut layered);
                let tiles = tile_viewer::scene_world(&compiled, &layered);
                let refs: Vec<&Civ3Unit> = world.units.iter().collect();
                let mut slots = slots(&world, &view, &refs, (layered.shape.cols, layered.shape.rows));
                assert_eq!(slots.iter().filter(|s| s.is_some()).count(), 5, "five units fit the ordinary layer prefix");
                if let Some(first_smoke) = world.units.iter().position(|u| pieces(&world, &mut art, u, None).iter().any(|p| p.part != Part::Cursor && smoke_set(&compiled, p).is_some())) {
                    slots[first_smoke..].fill(None);
                }
                let mut free = layered.sprites.iter().filter(|s| s.blend == scene::SpriteBlend::Alpha);
                for (u, slot) in world.units.iter().zip(&slots) {
                    for p in pieces(&world, &mut art, u, None) {
                        let want = expected(&p, u);
                        let got = match slot {
                            Some(slot) => {
                                let layer = compiled.layer_index(&format!("{}_{}", SLOTS[*slot], p.part.layer())).unwrap();
                                let value = tiles.get(tile_render::LayerId(layer), (u.x >> 1) as u32, u.y as u32);
                                let shift = tiles.layers()[layer].palette_shift();
                                if shift == 0 { 0 } else { value >> shift }
                            }
                            None => {
                                let s = free.next().unwrap_or_else(|| panic!("unit {} {:?}: no free sprite", u.id, p.part));
                                assert_eq!(s.after_pass, units_pass);
                                s.palette
                            }
                        };
                        assert_eq!(got, want, "unit {}, {:?}, slot {slot:?}, selected {selected:?}, zoomed out {zoomed_out}", u.id, p.part);
                    }
                }
                assert!(free.next().is_none());
                // All as free sprites: the same picture, and the same rows.
                let mut all_free = mapper.scene(&world, &view, viewport, 0);
                all_free.sprites = free_sprites(&world, &mut art, &compiled, None);
                let mut sprites = all_free.sprites.iter().filter(|s| s.blend == scene::SpriteBlend::Alpha);
                for u in &world.units {
                    for p in pieces(&world, &mut art, u, None) {
                        assert_eq!(sprites.next().unwrap().palette, expected(&p, u), "unit {}, {:?} (free_sprites)", u.id, p.part);
                    }
                }
                let picture = |scene: &Scene| {
                    let camera = tile_viewer::scene_cameras(scene, viewport, crate::scene_map::OVERHANG)[0];
                    let mut ordinary = tile_viewer::scene_world(&compiled, scene);
                    ordinary.free.retain(|s| s.blend != tile_render::Blend::NativePaletteAlpha);
                    tile_render::reference::render(&ordinary, &compiled.atlas, &camera, 0, [0; 4])
                };
                let drawn = picture(&layered);
                assert!(drawn != picture(&mapper.scene(&world, &view, viewport, 0)), "the units are in the picture");
                assert!(drawn == picture(&all_free), "selected {selected:?}, zoomed out {zoomed_out}: layers and free sprites differ");
            }
        }
    }

    /// A sliding unit goes on the tile the game has it on; the units on its first
    /// tile stay as its slide first saw them, though the game stops listing
    /// the one under it before its slide is told to the end; a held unit
    /// goes to the end of its way.
    #[test]
    fn sliding_units_keep_the_unit_under_them_until_the_telling_ends() {
        use crate::unit_slides::Shown;
        let at = |id, x: i32, y: i32| Civ3Unit { id, x, y, pixel: (64 * x + 64, 32 * y + 32), visible: true, ..Default::default() };
        let sliding = HashMap::from([(1, Shown::Sliding { serial: 9, from: (64 * 6 + 64, 32 * 4 + 32) })]);
        let mut tiles = HashMap::new();
        // First seen: the unit under (2) is listed before the moving one.
        let first = slid_units(&[at(2, 6, 4), Civ3Unit { moving: true, ..at(1, 6, 4) }, at(3, 0, 0)], &sliding, &mut tiles);
        assert_eq!(first.iter().map(|u| u.id).collect::<Vec<_>>(), [2, 1, 3]);
        // The slide ended, the game no longer lists unit 2 (nor 1 there).
        let later = slid_units(&[at(3, 0, 0), Civ3Unit { pixel: (64 * 7 + 64, 32 * 5 + 32), ..at(1, 7, 5) }], &sliding, &mut tiles);
        assert_eq!(later.iter().map(|u| (u.id, u.pixel)).collect::<Vec<_>>(), [(3, (64, 32)), (2, (448, 160)), (1, (512, 192))],
            "kept just before the slider, which is drawn on the tile the game has it on");
        // A unit the game lists elsewhere moved on: not kept.
        let moved = slid_units(&[at(2, 2, 2), at(1, 6, 4)], &sliding, &mut tiles);
        assert_eq!(moved.iter().map(|u| (u.id, (u.x, u.y))).collect::<Vec<_>>(), [(2, (2, 2)), (1, (6, 4))]);
        // Held: at the end of the way; the slide's tile memory is let go.
        let held = HashMap::from([(1, Shown::Held((512, 192)))]);
        let shown = slid_units(&[at(1, 6, 4)], &held, &mut tiles);
        assert_eq!(shown[0].pixel, (512, 192));
        assert!(tiles.is_empty());
    }

    /// The sliding unit's pieces go out as free sprites on the tile the game
    /// has it on with one `scene::Motion` over exactly them; the unit under it
    /// stays on the layers (`CIV3_INSTALL`; skipped without it).
    #[test]
    fn a_sliding_unit_is_told_as_one_motion_over_its_cells_at_the_game_s_depth() {
        let install = std::env::var("CIV3_INSTALL").unwrap_or_default();
        if !std::path::Path::new(&install).join("Art").is_dir() {
            return eprintln!("no Civ III installation, skipped");
        }
        let (width, height) = (16, 16);
        let mut world = Civ3World {
            width, height, player: 1, color_tables: vec![0, 3],
            unit_type_keys: vec!["PRTO_Bomber".into()], unit_type_stats: vec![[12, 1, 1, 0, 2, 0, 0]], experience_hit_points: vec![3],
            tiles: vec![crate::world::Civ3Tile { city: -1, ..Default::default() }; (width * height / 2) as usize],
            ..Default::default()
        };
        let at = |id, x: i32, y: i32| Civ3Unit { id, x, y, civ: 1, pixel: (64 * x + 64, 32 * y + 32), animation: 1, direction: 3, visible: true, ..Default::default() };
        world.units = vec![at(2, 6, 4), Civ3Unit { moving: true, pixel: (64 * 6 + 64 + 20, 32 * 4 + 32 + 10), ..at(1, 6, 4) }];
        let mut art = UnitArt::new(civ3_assets::GameFiles::complete(&install));
        let text = format!("{}{}", crate::assets::BUILTIN_DESC, Needed::of(&world, &mut art).description());
        let compiled = crate::assets::compile(&text, civ3_assets::GameFiles::complete(&install)).unwrap();
        let view = Civ3View { tile_x: (0, width - 1), tile_y: (0, height - 1), ..Default::default() };
        let mapper = crate::scene_map::Mapper::new(&compiled);
        let from = (64 * 6 + 64, 32 * 4 + 32);
        let sliding = HashMap::from([(1, crate::unit_slides::Shown::Sliding { serial: 77, from })]);
        let mut scene = mapper.scene(&world, &view, (1100, 600), 0);
        scene.sprites.push(scene::FreeSprite::default());
        place_sliding(&world, &view, &mut art, &compiled, None, &mut UnitMemory::default(), &mut scene, &Default::default(), &sliding, None);
        assert_eq!(scene.motions.len(), 2, "every visible unit receives a motion for immediate GPU walk start");
        let m = scene.motions.iter().find(|m| m.key == 1).expect("moving unit motion");
        assert_eq!((m.key, m.anchor), (1, from));
        assert_eq!(m.sprites, (1, 1), "nothing free: both on their layers, at the game's depth");
        let body = pieces(&world, &mut art, &Civ3Unit { pixel: from, ..world.units[1].clone() }, None);
        assert_eq!(m.cells.len(), body.len(), "a cell for each of its pieces");
        let over = compiled.layer_index("unit_over_body").unwrap() as u32;
        assert!(m.cells.contains(&(over, 3, 4)), "a moving unit over the one under it, on its tile: {:?}", m.cells);
        assert!(m.cells.iter().all(|&(layer, col, row)| (col, row) == (3, 4) && compiled.layers[layer as usize].name.starts_with("unit_over_")));
        let body_layer = compiled.layer_index("unit_body").unwrap();
        let tiles = tile_viewer::scene_world(&compiled, &scene);
        assert_ne!(tiles.get(tile_render::LayerId(body_layer), 3, 4), 0, "the unit under on its tile's layer");
    }

    /// Army type 0 (no attack or defence of its own, one move, `UTA_Army`),
    /// warriors (type 1, 1/1/1) and spearmen (type 2, 1/2/1); experience
    /// levels of 3, 4 and 5 hit points; player 1.
    fn army_world() -> Civ3World {
        Civ3World {
            player: 1,
            color_tables: vec![0, 3, 1, 12],
            unit_type_keys: vec!["PRTO_Army".into(), "PRTO_Warrior".into(), "PRTO_Spearman".into()],
            era_keys: vec!["ERAS_Ancient_Times".into(), "ERAS_Middle_Ages".into(), "ERAS_Industrial_Age".into(), "ERAS_Modern_Era".into()],
            eras: vec![0; 4],
            unit_type_stats: vec![[0, 0, 1, 0, 0, 0, 1 << UTA_ARMY], [1, 1, 1, 0, 0, 0, 0], [1, 2, 1, 0, 0, 0, 0]],
            experience_hit_points: vec![3, 4, 5],
            ..Default::default()
        }
    }

    /// An army of `civ` at (4, 4), id 10, with members of `levels`
    /// (experience) inside: warriors, the first of them shown, ids 11...
    fn army(world: &mut Civ3World, civ: i32, levels: &[i32]) -> Civ3Unit {
        let at = |id, unit_type, experience, container| Civ3Unit {
            id, x: 4, y: 4, civ, unit_type, experience, container, pixel: (64 * 4 + 64, 32 * 4 + 32), animation: 1, direction: 3, visible: true, ..Default::default()
        };
        world.army_members = levels.iter().enumerate().map(|(i, &e)| at(11 + i as i32, 1 + i as i32 % 2, e, 10)).collect();
        Civ3Unit { army_member: (!levels.is_empty()).then_some(11), army_size: levels.len() as i32, ..at(10, 0, 0, -1) }
    }

    /// §10.6 for armies (0x5BE2C0, 0x5BE3F0, 0x5BE530, 0x5BE180): the
    /// health bar has its members' hit points summed (less the army's
    /// damage), is drawn when its members' average attack or defence is
    /// above 0, and the LED counts its slowest member's moves plus a tile.
    #[test]
    fn an_armys_hud_counts_its_members() {
        let mut w = army_world();
        let bar = |pieces: &[Piece]| pieces.iter().find(|p| p.part == Part::Bar).map(|p| p.set.clone());
        let led = |pieces: &[Piece]| pieces.iter().find(|p| p.part == Part::Led).map(|p| p.set.clone());
        // Two members, 4 + 5 hit points, 2 lost.
        let mut a = army(&mut w, 1, &[1, 2]);
        a.damage = 2;
        let pieces = hud(&w, &a, (0, 0));
        assert_eq!(bar(&pieces), Some(format!("UnitHud_bar/{}", hud::bar_index(9, 7, hud::GREEN))));
        // 6 move points: 3 used is yellow, 6 red.
        assert_eq!(led(&pieces), Some(format!("UnitHud_led@{}/0", hud::bar_height(9))));
        a.moves = 3;
        assert_eq!(led(&hud(&w, &a, (0, 0))), Some(format!("UnitHud_led@{}/1", hud::bar_height(9))));
        a.moves = 6;
        assert_eq!(led(&hud(&w, &a, (0, 0))), Some(format!("UnitHud_led@{}/2", hud::bar_height(9))));
        // Fortified with moves left: the frame, at the bar's height.
        (a.moves, a.state) = (3, STATE_FORTIFIED);
        w.tiles = vec![crate::world::Civ3Tile { city: -1, ..Default::default() }; 50];
        (w.width, w.height) = (10, 10);
        assert!(hud(&w, &a, (0, 0)).iter().any(|p| p.part == Part::Frame && p.set == format!("UnitHud_frame/{}", hud::bar_height(9))));
        // Four members (3 + 4 + 5 + 5), badly hurt: yellow, then red.
        let mut a = army(&mut w, 1, &[0, 1, 2, 2]);
        a.damage = 9;
        assert_eq!(bar(&hud(&w, &a, (0, 0))), Some(format!("UnitHud_bar/{}", hud::bar_index(17, 8, hud::YELLOW))));
        a.damage = 12;
        assert_eq!(bar(&hud(&w, &a, (0, 0))), Some(format!("UnitHud_bar/{}", hud::bar_index(17, 5, hud::RED))));
        // A foreign army: the bar, no LED.
        let a = army(&mut w, 2, &[1]);
        let pieces = hud(&w, &a, (0, 0));
        assert_eq!(bar(&pieces), Some(format!("UnitHud_bar/{}", hud::bar_index(4, 4, hud::GREEN))));
        assert_eq!(led(&pieces), None);
        // An empty army: no attack or defence, no bar; one tile of moves.
        let mut a = army(&mut w, 1, &[]);
        assert_eq!(bar(&hud(&w, &a, (0, 0))), None);
        a.moves = 3;
        assert_eq!(led(&hud(&w, &a, (0, 0))), Some(format!("UnitHud_led@{}/2", hud::bar_height(3))));
        // Members are not counted for a unit that is no army.
        w.army_members = vec![Civ3Unit { container: 10, unit_type: 1, experience: 2, ..Default::default() }];
        let not_army = Civ3Unit { id: 10, unit_type: 1, civ: 1, ..Default::default() };
        assert_eq!(bar(&hud(&w, &not_army, (0, 0))), Some(format!("UnitHud_bar/{}", hud::bar_index(3, 3, hud::GREEN))));
    }

    #[test]
    fn native_movement_controls_leds_for_modified_rules_and_armies() {
        let mut world = army_world();
        world.unit_type_stats.push([1, 2, 6, 0, 1, 0, 0]);
        let led = |world: &Civ3World, unit: &Civ3Unit| hud(world, unit, (0, 0)).into_iter().find(|p| p.part == Part::Led).unwrap().set;
        // RoadsMovementRate=4: a one-tile unit still has one point after 3.
        let road_rules = Civ3Unit { id: 30, unit_type: 1, civ: 1, moves: 3, max_move_points: Some(4), ..Default::default() };
        assert_eq!(max_moves(&world, &road_rules), 4);
        assert!(led(&world, &road_rules).ends_with("/1"));
        // Naval wonders/traits: type movement alone would show red at 18.
        let naval = Civ3Unit { unit_type: 3, moves: 18, max_move_points: Some(30), ..road_rules };
        assert!(led(&world, &naval).ends_with("/1"));
        // Army total comes from the game, including its current members,
        // road rate and C3X patches, rather than reconstructed type stats.
        let mut army = army(&mut world, 1, &[1, 2]);
        (army.moves, army.max_move_points) = (6, Some(10));
        world.army_members[0].max_move_points = Some(99);
        assert_eq!(max_moves(&world, &army), 10);
        assert!(led(&world, &army).ends_with("/1"));
        let mut empty_army = army.clone();
        (empty_army.army_member, empty_army.army_size) = (None, 0);
        (empty_army.moves, empty_army.max_move_points) = (3, Some(8));
        assert!(led(&world, &empty_army).ends_with("/1"));
        let immobile = Civ3Unit { moves: 0, max_move_points: Some(0), ..road_rules };
        assert_eq!(max_moves(&world, &immobile), 0);
        assert!(led(&world, &immobile).ends_with("/2"));
        let moving = Civ3Unit { moves: 4, moving: true, ..road_rules };
        assert!(led(&world, &moving).ends_with("/1"), "the native LED stays yellow during the last step animation");
        let stopped = Civ3Unit { moving: false, ..moving };
        assert!(led(&world, &stopped).ends_with("/2"));
        let zero_but_animating = Civ3Unit { moving: true, ..immobile };
        assert!(led(&world, &zero_but_animating).ends_with("/0"), "zero remains a valid native total even at the moving gate");
        // Cold data has no native sample and explicitly keeps old fallback.
        let legacy = Civ3Unit { max_move_points: None, ..road_rules };
        assert_eq!(max_moves(&world, &legacy), 3);
        assert!(led(&world, &legacy).ends_with("/2"));
    }

    #[test]
    fn traces_keep_native_movement_and_accept_legacy_records() {
        let legacy = "unit 30 4 4 1 1 0 3 -1 0 0 320 160 3 1 0 1 0 -1 0 0 0";
        let read = |text: &str| crate::world::Trace::parse(text).unwrap().world.units[0].max_move_points;
        assert_eq!(read(legacy), None);
        assert_eq!(read(&format!("{legacy} 12")), Some(12));
        assert_eq!(read(&format!("{legacy} 0")), Some(0));
        assert_eq!(read(&format!("{legacy} -1")), None);
    }

    #[test]
    fn special_units_resolve_real_era_and_scientific_art() {
        let install = std::env::var("CIV3_INSTALL").unwrap_or_default();
        if !std::path::Path::new(&install).join("Art").is_dir() {
            return eprintln!("no Civ III installation, skipped");
        }
        let mut art = UnitArt::new(civ3_assets::GameFiles::complete(&install));
        let mut world = army_world();
        world.unit_type_keys = vec!["PRTO_Leader".into(), "PRTO_Transport".into()];
        world.unit_type_stats = vec![[0, 0, 3, 0, 0, 0, 1 << 0x13], [1, 2, 6, 0, 1, 0, 0]];
        let mut leader = Civ3Unit { id: 90, civ: 1, animation: 1, direction: 3, visible: true, container: -1, leader_kind: 1, ..Default::default() };
        let mut era_paths = BTreeSet::new();
        let mut army_paths = BTreeSet::new();
        for era in 0..4 {
            world.eras[1] = era;
            army_paths.insert(art.file("PRTO_Army", era_key(&world, 1), 1).unwrap().path.clone());
            world.units = vec![leader.clone()];
            let needed = Needed::still(&world, &mut art);
            let body = pieces(&world, &mut art, &leader, None).into_iter().find(|p| p.part == Part::Body).unwrap();
            let path = art.file("PRTO_Leader", era_key(&world, 1), 1).unwrap().path.clone();
            assert!(needed.files.contains_key(&path));
            assert!(body.set.starts_with(&format!("UnitAnim@{path}/")));
            era_paths.insert(path);
        }
        assert_eq!(era_paths.len(), 4, "each era has separate military leader art");
        assert_eq!(army_paths.len(), 4, "each era has separate army art");
        leader.leader_kind = 2;
        world.units = vec![leader.clone()];
        let needed = Needed::still(&world, &mut art);
        let path = art.file("PRTO_Leader_SCI", "", 1).unwrap().path.clone();
        assert!(path.contains("SciLeader"));
        assert!(needed.files.contains_key(&path));
        assert!(pieces(&world, &mut art, &leader, None).iter().any(|p| p.part == Part::Body && p.set.starts_with(&format!("UnitAnim@{path}/"))));
        // Cargo must not turn a transport into an army or alter its HUD.
        let transport = Civ3Unit { unit_type: 1, leader_kind: 0, ..leader };
        world.army_members = vec![Civ3Unit { container: transport.id, unit_type: 1, experience: 2, ..Default::default() }];
        world.units = vec![transport.clone()];
        let needed = Needed::still(&world, &mut art);
        assert!(needed.files.keys().any(|p| p.to_ascii_lowercase().contains("transport")));
        assert_eq!(own_recolor(&world, &transport).army, None);
        assert_eq!(max_hp(&world, &transport), 3);
        assert_eq!(max_moves(&world, &transport), 18);
        assert!(!pieces(&world, &mut art, &transport, None).iter().any(|p| p.part == Part::Banner));
    }

    #[test]
    fn empty_smoke_frames_larger_than_saturated_margins_emit_no_native_commands() {
        let text = r#"[grid]
layout = "orthogonal"
step = [1, 1]
[images.body]
source = "solid:200,100,20,255:8x8"
[images.clear]
source = "solid:0,0,0,0:400x300"
[sheets.body]
image = "body"
cell = [8, 8]
group = "body"
[sheets.clear]
image = "clear"
cell = [400, 300]
group = "smoke"
"#;
        let compiled = crate::assets::compile(text, GameFiles::with_roots(Vec::new())).unwrap();
        let mut p = Piece::new(Part::Body, "body/0".into(), (21, -7)); p.smoke = Some("smoke/0".into());
        let sprite = compiled.atlas.sprites[compiled.sprite("smoke/0").unwrap().0 as usize];
        assert_eq!((sprite.width, sprite.height, sprite.box_w, sprite.box_h), (400, 300, 400, 300));
        assert_ne!(sprite.blank & tile_render::BLANK_EMPTY, 0);
        assert!(free_sprite(&compiled, &p, 0).is_some());
        assert!(smoke_set(&compiled.without_pixels(), &p).is_none());
        assert!(smoke_free_sprite(&compiled.without_pixels(), &p, 0).is_none());
    }

    #[test]
    #[ignore = "requires actual Civ3 units and an exclusive AMD RADV GPU slot"]
    fn overlapping_smoke_preserves_layer_prefix_body_cursor_banner_and_independent_view_order() {
        let install = std::env::var("CIV3_INSTALL").expect("CIV3_INSTALL required");
        let files = || GameFiles::complete(&install);
        let mut world = army_world();
        (world.width, world.height) = (16, 16);
        world.tiles = vec![crate::world::Civ3Tile { city: -1, visibility: 2, ..Default::default() }; 128];
        world.unit_type_keys.push("PRTO_Artillery".into()); world.unit_type_stats.push([0, 2, 1, 0, 0, 0, 0]);
        let banner = army(&mut world, 1, &[1, 2]);
        let at = |id, x, y, unit_type| Civ3Unit { id, x, y, unit_type, civ: 1, container: -1, visible: true, animation: 1, direction: 3, pixel: (64 * x + 64, 32 * y + 32), ..Default::default() };
        world.units = vec![at(1, 8, 4, 1), Civ3Unit { animation: 3, moving: true, ..at(2, 6, 4, 3) }, banner, at(3, 5, 5, 1)];
        let mut art = UnitArt::new(files());
        let needed = Needed::of(&world, &mut art);
        let compiled = crate::assets::compile(&format!("{}{}", crate::assets::BUILTIN_DESC, needed.description()), files()).unwrap();
        let n = art.file("PRTO_Artillery", "ERAS_Ancient_Times", 3).unwrap().frames_per_direction;
        let frame = (0..n).find(|&frame| { world.units[1].frame = frame as i32; pieces(&world, &mut art, &world.units[1], None).iter().any(|p| p.part == Part::Body && smoke_set(&compiled, p).is_some()) }).expect("actual artillery attack has smoke");
        world.units[1].frame = frame as i32;
        // Force real smoke/body texels to overlap while their logical cells
        // remain in neighboring columns/rows of the native painter order.
        let point = |name: &str, reverse: bool| {
            let id = compiled.sprite(name).unwrap(); let s = compiled.atlas.sprites[id.0 as usize];
            let row = &compiled.atlas.palettes[s.palette as usize * tile_render::PALETTE_SIZE as usize..][..256];
            for j in 0..s.height { let y = if reverse { s.height - 1 - j } else { j }; for x in 0..s.width {
                let index = compiled.atlas.index_pages[s.page as usize].get(s.atlas_x + x, s.atlas_y + y) as usize;
                if row[index] >> 24 != 0 { return (s.anchor_x + x as i32, s.anchor_y + y as i32); }
            }} panic!("visible actual sprite {name}")
        };
        let smoke = pieces(&world, &mut art, &world.units[1], None).into_iter().find(|p| p.part == Part::Body).unwrap();
        let late = pieces(&world, &mut art, &world.units[3], None).into_iter().find(|p| p.part == Part::Body).unwrap();
        let sp = point(smoke.smoke.as_ref().unwrap(), false); let bp = point(late.sprite.as_ref().unwrap(), true);
        world.units[3].pixel = (world.units[1].pixel.0 + sp.0 - bp.0, world.units[1].pixel.1 + sp.1 - bp.1);
        let gpu = tile_render::Headless::new().expect("RADV"); let adapter = gpu.adapter.get_info();
        assert_eq!(adapter.vendor, 0x1002); assert_eq!(adapter.backend, wgpu::Backend::Vulkan); assert!(adapter.name.to_ascii_lowercase().contains("radv"));
        let mapper = crate::scene_map::Mapper::new(&compiled);
        let mut different_if_misordered = false;
        for selected in [None, Some((2, 2)), Some((10, 2))] { world.selection = selected;
        for delta in [(0, 0), (11, -7)] { let mut moving = world.clone(); for u in moving.units.iter_mut().skip(1) { u.pixel.0 += delta.0; u.pixel.1 += delta.1; } for u in &mut moving.army_members { u.pixel.0 += delta.0; u.pixel.1 += delta.1; }
        for view in [Civ3View { tile_x: (0, 15), tile_y: (0, 15), ..Default::default() }, Civ3View { camera_x: 256, camera_y: 64, tile_x: (4, 19), tile_y: (2, 17), ..Default::default() }] {
            let mut layered = mapper.scene(&moving, &view, (320, 160), 0);
            place(&moving, &view, &mut art, &compiled, None, &mut UnitMemory::default(), &mut layered);
            let mut independent = mapper.scene(&moving, &view, (320, 160), 0); independent.sprites = free_sprites(&moving, &mut art, &compiled, None);
            let prefix = compiled.layer_index("unit_body").unwrap();
            let placed_world = tile_viewer::scene_world(&compiled, &layered);
            assert_ne!(placed_world.get(tile_render::LayerId(prefix), 4, 4), 0, "first ordinary unit remains on its layer");
            assert_eq!(placed_world.get(tile_render::LayerId(prefix), 3, 4), 0, "first smoke unit starts ordered free suffix");
            assert!(layered.sprites.iter().any(|s| s.blend == scene::SpriteBlend::PaletteAlpha256));
            for downscale in [1, 2] {
                let cameras = [tile_render::Camera { x: 360 / downscale as i32, y: 32 / downscale as i32, downscale, ..tile_render::Camera::new((160, 160)) }, tile_render::Camera { x: 380 / downscale as i32, y: 48 / downscale as i32, origin: (160, 0), zoom: (3, 2), downscale, ..tile_render::Camera::new((160, 160)) }];
                let render = |scene: &Scene| { let mut renderer = tile_render::TileRenderer::new(&gpu.device, wgpu::TextureFormat::Rgba8Unorm, civ3_ui::viewer::SHADERS); renderer.set_atlas(&gpu.device, &gpu.queue, &compiled.atlas); renderer.set_world(&gpu.device, &tile_viewer::scene_world(&compiled, scene)); gpu.render_views(&mut renderer, &cameras, (320, 160), 0, [40, 80, 120, 255]) };
                let actual = render(&layered); let expected = render(&independent);
                assert!(actual == expected, "native painter order, selected{selected:?} move{delta:?} downscale{downscale} view{view:?}");
                let mut wrong = independent.clone();
                if let Some(i) = wrong.sprites.iter().position(|s| s.blend == scene::SpriteBlend::PaletteAlpha256) { let smoke = wrong.sprites.remove(i); wrong.sprites.push(smoke); different_if_misordered |= render(&wrong) != expected; }
            }
        }}}
        assert!(different_if_misordered, "overlapping scene must detect smoke drawn after later bodies");
    }

    #[test]
    fn four_k_independent_views_keep_far_army_hud_and_selection_current() {
        let install = std::env::var("CIV3_INSTALL").unwrap_or_default();
        if !std::path::Path::new(&install).join("Art").is_dir() {
            return eprintln!("no Civ III installation, skipped");
        }
        let gpu = tile_render::Headless::new().expect("GPU");
        eprintln!("independent army 4K adapter: {:?}", gpu.adapter.get_info());
        let mut world = army_world();
        (world.width, world.height) = (128, 64);
        world.preferences = SHOW_TEAM_COLOR_DISC;
        world.tiles = vec![crate::world::Civ3Tile { city: -1, ..Default::default() }; (world.width * world.height / 2) as usize];
        let mut far = army(&mut world, 1, &[1, 2]);
        (far.x, far.y, far.pixel, far.damage, far.moves, far.max_move_points) = (80, 40, (64 * 80 + 64, 32 * 40 + 32), 2, 6, Some(10));
        for member in &mut world.army_members { (member.x, member.y, member.pixel) = (far.x, far.y, far.pixel); }
        let near = Civ3Unit { id: 1, x: 4, y: 4, unit_type: 1, civ: 1, container: -1, visible: true,
            animation: 1, direction: 3, pixel: (320, 160), ..Default::default() };
        world.units = vec![near, far];
        let hud_pieces = hud(&world, &world.units[1], (0, 0));
        assert!(hud_pieces.iter().any(|p| p.part == Part::Bar && p.set == format!("UnitHud_bar/{}", hud::bar_index(9, 7, hud::GREEN))));
        assert!(hud_pieces.iter().any(|p| p.part == Part::Led && p.set.ends_with("/1")), "native ten-point army has moves left after six");
        let files = || civ3_assets::GameFiles::complete(&install);
        let mut art = UnitArt::new(files());
        let desc = format!("{}{}", crate::assets::BUILTIN_DESC, Needed::of(&world, &mut art).description());
        let compiled = crate::assets::compile(&desc, files()).unwrap();
        let mut renderer = tile_render::TileRenderer::new(&gpu.device, wgpu::TextureFormat::Rgba8Unorm, civ3_ui::viewer::SHADERS);
        renderer.set_atlas(&gpu.device, &gpu.queue, &compiled.atlas);
        let native_a = Civ3View { tile_x: (0, 30), tile_y: (0, 40), ..Default::default() };
        let native_b = Civ3View { camera_x: 4096, camera_y: 256, tile_x: (64, 96), tile_y: (8, 60), ..Default::default() };
        let cameras = [tile_render::Camera::new((1920, 2160)), tile_render::Camera {
            x: 4096, y: 256, origin: (1920, 0), ..tile_render::Camera::new((1920, 2160))
        }];
        world.selection = Some((10, 2));
        let mut army_bounds = [i32::MAX, i32::MAX, i32::MIN, i32::MIN];
        for piece in pieces(&world, &mut art, &world.units[1], None) {
            let id = piece.sprite.as_deref().and_then(|name| compiled.sprite(name)).or_else(|| {
                compiled.set(&piece.set).and_then(|(set, _)| compiled.sets.frame(set, u32::from(piece.phase)))
            }).expect("army art, cursor and HUD are compiled");
            let sprite = compiled.atlas.sprites[id.0 as usize];
            let (x, y) = (piece.at.0 + sprite.anchor_x + 1920 - 4096, piece.at.1 + sprite.anchor_y - 256);
            army_bounds = [army_bounds[0].min(x), army_bounds[1].min(y), army_bounds[2].max(x + sprite.width as i32), army_bounds[3].max(y + sprite.height as i32)];
        }
        world.selection = None;
        let unchanged_outside_army = |a: &tile_render::RgbaImage, b: &tile_render::RgbaImage| {
            (0..2160).all(|y| (0..3840).all(|x| {
                let in_army = x as i32 >= army_bounds[0] && y as i32 >= army_bounds[1] && (x as i32) < army_bounds[2] && (y as i32) < army_bounds[3];
                in_army || a.get(x, y) == b.get(x, y)
            }))
        };
        let mut render = |world: &Civ3World, native: &Civ3View| {
            let mut scene = crate::scene_map::Mapper::new(&compiled).scene(world, native, (3840, 2160), 0);
            place(world, native, &mut art, &compiled, None, &mut UnitMemory::default(), &mut scene);
            renderer.set_world(&gpu.device, &tile_viewer::scene_world(&compiled, &scene));
            gpu.render_views(&mut renderer, &cameras, (3840, 2160), 0, [0, 0, 0, 255])
        };
        let same_half = |a: &tile_render::RgbaImage, b: &tile_render::RgbaImage, half: u32| {
            (0..2160).all(|y| (half * 1920..(half + 1) * 1920).all(|x| a.get(x, y) == b.get(x, y)))
        };
        let baseline = render(&world, &native_a);
        let mut empty = world.clone();
        empty.units.clear();
        let empty = render(&empty, &native_a);
        assert!(!same_half(&baseline, &empty, 0) && !same_half(&baseline, &empty, 1), "both independent views contain their units");
        drop(empty);
        assert_eq!(baseline, render(&world, &native_b), "moving the parked native camera cannot change either independent view");
        world.selection = Some((10, 2));
        let selected = render(&world, &native_a);
        assert!(same_half(&baseline, &selected, 0) && !same_half(&baseline, &selected, 1), "selection outside native A updates only B");
        assert!(unchanged_outside_army(&baseline, &selected), "selection cannot recolour or repeat adjacent terrain");
        world.selection = None;
        world.units[1].damage = 8;
        world.units[1].moves = 10;
        let damaged = render(&world, &native_a);
        assert!(same_half(&baseline, &damaged, 0) && !same_half(&baseline, &damaged, 1), "far army health and movement update independently of A");
        assert!(unchanged_outside_army(&baseline, &damaged), "HUD changes cannot corrupt adjacent tile colours or terrain");
    }

    /// An army's art (§10.11) against the game's art (`CIV3_INSTALL`;
    /// skipped without it), compiled whole and grown onto art made before
    /// it was there (as the live view does): its indices 0..63 drawn in its
    /// owner's colour table, 64..127 in the first 16 colours of civ 0's
    /// table for each member and of its owner's for the rest (empty
    /// armies: all its owner's), for several owners; its member in its
    /// owner's colours; and the picture has them.
    #[test]
    fn armies_draw_in_their_owners_colours() {
        let install = std::env::var("CIV3_INSTALL").unwrap_or_default();
        if !std::path::Path::new(&install).join("Art").is_dir() {
            return eprintln!("no Civ III installation, skipped");
        }
        let files = || civ3_assets::GameFiles::complete(&install);
        let (width, height) = (16, 16);
        let mut base = army_world();
        (base.width, base.height) = (width, height);
        base.tiles = vec![crate::world::Civ3Tile { city: -1, ..Default::default() }; (width * height / 2) as usize];
        // Before the armies: a warrior.
        base.units = vec![Civ3Unit { id: 1, x: 10, y: 10, civ: 1, unit_type: 1, pixel: (64 * 10 + 64, 32 * 10 + 32), animation: 1, direction: 3, visible: true, ..Default::default() }];
        let mut art = UnitArt::new(files());
        let before = Needed::of(&base, &mut art);
        let text = format!("{}{}", crate::assets::BUILTIN_DESC, before.description());
        let gpu = tile_render::Headless::new().map_err(|e| eprintln!("no GPU ({e}), the GPU check skipped")).ok();
        for (civ, members) in [(1, 2), (2, 1), (3, 4), (2, 0), (1, 0)] {
            let mut world = base.clone();
            let a = army(&mut world, civ, &vec![1; members]);
            world.units.insert(0, a.clone());
            let needed = Needed::of(&world, &mut art);
            let whole = crate::assets::compile(&format!("{}{}", crate::assets::BUILTIN_DESC, needed.description()), files()).unwrap();
            let (mut grown, mut growing) = crate::assets::compile_growing(&text, files(), true, 4096, &|| false).unwrap();
            let growth = crate::assets::grow(&mut growing, &grown, &needed.minus(&before).addition(), files()).unwrap();
            // The driver of a renderer in another process compiles the
            // tables only (`live`: no pixels), the renderer the pixels:
            // they agree on palette rows, sprite/set IDs and cell values.
            let (mut tables, mut growing_tables) = crate::assets::compile_growing(&text, files(), false, 4096, &|| false).unwrap();
            let growth_tables = crate::assets::grow(&mut growing_tables, &tables, &needed.minus(&before).addition(), files()).unwrap();
            tables.apply(&growth_tables);
            let mut grown_too = grown.without_pixels();
            grown_too.apply(&growth);
            let name = army_recolor(&world, &a).palette();
            assert_eq!(tables.palette(&name), grown_too.palette(&name), "tables and pixels: the row of {name}");
            assert_eq!(tables.palette("ntp@3"), grown_too.palette("ntp@3"));
            for p in pieces(&world, &mut art, &a, None) {
                assert_eq!(tables.sprite(p.sprite.as_deref().unwrap_or(&p.set)), grown_too.sprite(p.sprite.as_deref().unwrap_or(&p.set)), "sprite {}", p.set);
                assert_eq!(tables.set(&p.set), grown_too.set(&p.set), "set {}", p.set);
                let layer = format!("unit_{}", p.part.layer());
                assert_eq!(tables.value_in(&layer, &p.set, piece_palette(&tables, &p)), grown_too.value_in(&layer, &p.set, piece_palette(&grown_too, &p)), "cell {}", p.set);
            }
            let base_atlas = grown.atlas.clone();
            grown.apply(&growth);
            for (how, compiled) in [("whole", &whole), ("grown", &grown)] {
                let row = |name: &str| compiled.palette(name).unwrap_or_else(|| panic!("{how}: no palette {name}"));
                let entry = |row: u32, i: u32| compiled.atlas.palettes[((compiled.atlas.named_palettes + row - 1) * tile_render::PALETTE_SIZE + i) as usize];
                let owner = row(&format!("ntp@{}", world.color_tables[civ as usize]));
                let civ0 = row(&format!("ntp@{}", world.color_tables[0]));
                let expected = |i: u32| match i {
                    0..64 => entry(owner, i),
                    64..128 if (i - 64) / 16 < members as u32 => entry(civ0, i % 16),
                    64..128 => entry(owner, i % 16),
                    _ => unreachable!(),
                };
                let view = Civ3View { tile_x: (0, width - 1), tile_y: (0, height - 1), ..Default::default() };
                let viewport = (1100, 600);
                let mapper = crate::scene_map::Mapper::new(compiled);
                let mut scene = mapper.scene(&world, &view, viewport, 0);
                place(&world, &view, &mut art, compiled, None, &mut UnitMemory::default(), &mut scene);
                let tiles = tile_viewer::scene_world(compiled, &scene);
                let mut checked = 0;
                for p in pieces(&world, &mut art, &a, None) {
                    if !matches!(p.part, Part::Banner | Part::Body) {
                        continue;
                    }
                    // The row the cell picks.
                    let layer = compiled.layer_index(&format!("unit_{}", p.part.layer())).unwrap();
                    let value = tiles.get(tile_render::LayerId(layer), (a.x >> 1) as u32, a.y as u32);
                    let shift = tiles.layers()[layer].palette_shift();
                    let named = value >> shift;
                    assert_eq!(named, piece_palette(compiled, &p), "{how}: civ {civ}, {:?}", p.part);
                    let s = compiled.atlas.sprites[compiled.sprite(p.sprite.as_deref().unwrap()).unwrap().0 as usize];
                    let army_art = p.part == Part::Banner || members == 0;
                    assert_eq!(s.remap, tile_render::remap_range(0, 64), "{how}: {:?}", p.part);
                    let mut used = BTreeSet::new();
                    for y in 0..s.height {
                        for x in 0..s.width {
                            let i = compiled.atlas.index_pages[s.page as usize].get(s.atlas_x + x, s.atlas_y + y) as u32;
                            let remapped = i >= (s.remap & 0xFFFF) && i < (s.remap >> 16);
                            let got = compiled.atlas.palettes[((if remapped { compiled.atlas.named_palettes + named - 1 } else { s.palette }) * tile_render::PALETTE_SIZE + i) as usize];
                            if i < if army_art { 128 } else { 64 } {
                                let want = expected(i);
                                assert_eq!(got, want, "{how}: civ {civ}, {members} members, {:?}, index {i}", p.part);
                                used.insert(i);
                            }
                        }
                    }
                    assert!(used.iter().any(|&i| i < 16), "{how}: the art has civ colours");
                    if army_art {
                        assert!(used.iter().any(|&i| (64..128).contains(&i)), "{how}: the army's flags");
                    }
                    checked += 1;
                }
                assert_eq!(checked, if members == 0 { 1 } else { 2 }, "{how}: banner and member, or the empty army");
                // The picture has the owner's colours where the army stands.
                let camera = tile_viewer::scene_cameras(&scene, viewport, crate::scene_map::OVERHANG)[0];
                let picture = tile_render::reference::render(&tiles, &compiled.atlas, &camera, 0, [0; 4]);
                let mut without = world.clone();
                without.units.remove(0);
                let mut empty = mapper.scene(&without, &view, viewport, 0);
                place(&without, &view, &mut art, compiled, None, &mut UnitMemory::default(), &mut empty);
                let plain = tile_render::reference::render(&tile_viewer::scene_world(compiled, &empty), &compiled.atlas, &camera, 0, [0; 4]);
                let civ_colors: BTreeSet<[u8; 3]> = (0..16).map(|i| { let c = entry(owner, i).to_le_bytes(); [c[0], c[1], c[2]] }).collect();
                let count = |img: &tile_render::RgbaImage| img.pixels.iter().filter(|c| civ_colors.contains(&[c[0], c[1], c[2]])).count();
                assert!(count(&picture) > count(&plain) + 50, "{how}: civ {civ}: the army is drawn in its owner's colours ({} vs {})", count(&picture), count(&plain));
                // The GPU draws the same (the grown art as the live view has
                // it: the art before, then the growth).
                if let Some(gpu) = &gpu {
                    let mut renderer = tile_render::TileRenderer::new(&gpu.device, wgpu::TextureFormat::Rgba8Unorm, civ3_ui::viewer::SHADERS);
                    if how == "grown" {
                        renderer.set_atlas(&gpu.device, &gpu.queue, &base_atlas);
                        renderer.grow_atlas(&gpu.device, &gpu.queue, &growth.atlas);
                    } else {
                        renderer.set_atlas(&gpu.device, &gpu.queue, &compiled.atlas);
                    }
                    renderer.set_world(&gpu.device, &tiles);
                    let drawn = gpu.render(&mut renderer, &camera, 0, [0; 4]);
                    renderer.set_world(&gpu.device, &tile_viewer::scene_world(compiled, &empty));
                    let gpu_plain = gpu.render(&mut renderer, &camera, 0, [0; 4]);
                    // Where the army is (in either picture), the same colours.
                    let mut army_pixels = 0;
                    for y in 0..drawn.height {
                        for x in 0..drawn.width {
                            if drawn.get(x, y)[..3] != gpu_plain.get(x, y)[..3] || picture.get(x, y)[..3] != plain.get(x, y)[..3] {
                                assert_eq!(drawn.get(x, y)[..3], picture.get(x, y)[..3], "{how}: civ {civ}, {members} members: GPU and reference differ at ({x}, {y})");
                                army_pixels += 1;
                            }
                        }
                    }
                    assert!(army_pixels > 300, "{how}: the GPU draws the army ({army_pixels} pixels)");
                }
            }
        }
    }

    #[test]
    fn offsets_take_the_short_way_round_the_map() {
        assert_eq!(wrapped_offset(-40, true, 1280), -40);
        assert_eq!(wrapped_offset(1280 - 40, true, 1280), -40);
        assert_eq!(wrapped_offset(-1280 + 64, true, 1280), 64);
        assert_eq!(wrapped_offset(1240, false, 1280), 1240);
        assert_eq!(wrapped_offset(100_000, false, 0), i16::MAX);
    }

    #[test]
    fn add_file_promotes_still_entry_to_whole() {
        let tmp = std::env::temp_dir().join(format!("civ3-units-add-file-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        // Minimal valid 1-frame 8-bit FLC header (128 bytes + 16-byte empty frame chunk).
        let mut flc = vec![0u8; 128 + 16];
        flc[4..6].copy_from_slice(&0xAF12u16.to_le_bytes());
        flc[6..8].copy_from_slice(&1u16.to_le_bytes());
        flc[8..10].copy_from_slice(&4u16.to_le_bytes());
        flc[10..12].copy_from_slice(&4u16.to_le_bytes());
        flc[12..14].copy_from_slice(&8u16.to_le_bytes());
        flc[80..84].copy_from_slice(&128u32.to_le_bytes());
        flc[128..132].copy_from_slice(&16u32.to_le_bytes());
        flc[132..134].copy_from_slice(&0xF1FAu16.to_le_bytes());
        let rel = "Art/Units/Fighter/FighterDefault.flc";
        let full = tmp.join(rel);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(&full, &flc).unwrap();

        let mut art = UnitArt::new(civ3_assets::GameFiles::with_roots(vec![tmp.clone()]));
        let mut needed = Needed::default();
        let file = art.file_at(rel).unwrap().clone();
        needed.stills.insert(file.path.clone(), BTreeSet::from([0]));
        assert!(needed.stills.contains_key(&file.path));

        needed.add_file(&mut art, rel, 0);
        assert!(!needed.stills.contains_key(&file.path), "add_file must remove stale stills entry");
        assert!(needed.files.contains_key(&file.path), "add_file must promote file to whole files map");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn place_sliding_emits_motions_for_non_selected_units_and_keeps_layers_under_smoky_cursor() {
        let tmp = std::env::temp_dir().join(format!("civ3-units-motion-cursor-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        // Minimal 8-direction FLC files (9 chunks: 8 directions * 1 frame + 1,
        // enough for block 0..7) for a warrior body and a cursor.
        let make_flc = || {
            let frames = 16u16;
            let mut flc = vec![0u8; 128 + frames as usize * 16];
            flc[4..6].copy_from_slice(&0xAF12u16.to_le_bytes());
            flc[6..8].copy_from_slice(&frames.to_le_bytes());
            flc[8..10].copy_from_slice(&4u16.to_le_bytes());
            flc[10..12].copy_from_slice(&4u16.to_le_bytes());
            flc[12..14].copy_from_slice(&8u16.to_le_bytes());
            flc[80..84].copy_from_slice(&128u32.to_le_bytes());
            for i in 0..frames as usize {
                let off = 128 + i * 16;
                flc[off..off + 4].copy_from_slice(&16u32.to_le_bytes());
                flc[off + 4..off + 6].copy_from_slice(&0xF1FAu16.to_le_bytes());
            }
            flc
        };
        let write = |rel: &str, data: &[u8]| {
            let full = tmp.join(rel);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, data).unwrap();
        };
        write("Text/PediaIcons.txt", b"#ANIMNAME_PRTO_Warrior\nWarrior\n");
        write("Art/Units/Warrior/Warrior.ini", b"[Animations]\nDEFAULT=WarriorDefault.flc\n");
        write("Art/Units/Warrior/WarriorDefault.flc", &make_flc());
        write(CURSOR_FLC, &make_flc());

        let desc = r#"
grid = { layout = "staggered", step = [64, 32] }
[images.body]
source = "solid:200,100,50,255:8x8"
[images.cursor]
source = "solid:255,255,255,255:8x8"
[images.smoke]
source = "solid:128,128,128,255:8x8"
[sheets.body]
image = "body"
cell = [8, 8]
group = "UnitAnim@Art/Units/Warrior/WarriorDefault.flc"
[sheets.cursor]
image = "cursor"
cell = [8, 8]
group = "UnitAnim@Art/Animations/Cursor/Cursor.flc"
[sheets.cursor_smoke]
image = "smoke"
cell = [8, 8]
group = "UnitSmokeAnim@Art/Animations/Cursor/Cursor.flc"
[sheets.body_s]
image = "body"
cell = [8, 8]
group = "UnitArt@Art/Units/Warrior/WarriorDefault.flc"
[sheets.cursor_s]
image = "cursor"
cell = [8, 8]
group = "UnitArt@Art/Animations/Cursor/Cursor.flc"
[sheets.cursor_smoke_s]
image = "smoke"
cell = [8, 8]
group = "UnitSmoke@Art/Animations/Cursor/Cursor.flc"
[[layers]]
name = "unit_cursor"
pass = 7
per_cell_offset = true
sets = ["UnitAnim@Art/Animations/Cursor/Cursor.flc/*"]
palettes = true
[[layers]]
name = "unit_body"
pass = 7
per_cell_offset = true
sets = ["UnitAnim@Art/Units/Warrior/WarriorDefault.flc/*"]
palettes = true
"#;
        let compiled = crate::assets::compile(desc, GameFiles::with_roots(vec![tmp.clone()])).unwrap();
        let (width, height) = (16, 16);
        let at = |id, x: i32, y: i32| Civ3Unit {
            id,
            x,
            y,
            civ: 1,
            unit_type: 0,
            pixel: (64 * x + 64, 32 * y + 32),
            animation: 1,
            direction: 0,
            frame: 0,
            visible: true,
            ..Default::default()
        };
        let mut world = Civ3World {
            width,
            height,
            player: 1,
            color_tables: vec![0, 0],
            unit_type_keys: vec!["PRTO_Warrior".into()],
            unit_type_stats: vec![[1, 1, 1, 0, 0, 0, 0]],
            experience_hit_points: vec![3],
            tiles: vec![crate::world::Civ3Tile { city: -1, ..Default::default() }; (width * height / 2) as usize],
            units: vec![at(10, 4, 2), at(20, 4, 4)],
            selection: Some((10, 0)),
            ..Default::default()
        };
        let view = Civ3View { tile_x: (0, width - 1), tile_y: (0, height - 1), ..Default::default() };
        let mut art = UnitArt::new(GameFiles::with_roots(vec![tmp.clone()]));
        let body_layer = compiled.layer_index("unit_body").unwrap();
        let cursor_piece = pieces(&world, &mut art, &world.units[0], None)
            .into_iter()
            .find(|p| p.part == Part::Cursor)
            .expect("selected unit has cursor piece");
        assert!(smoke_set(&compiled, &cursor_piece).is_some(), "fixture cursor must have non-empty smoke");

        // With smoky selection cursor visible on unit 10, unit 20 (non-selected AI)
        // must STILL stay on Pass 7 `unit_body` AND receive a `scene::Motion`.
        let mut scene_selected = Scene::empty(scene::WorldShape { cols: 8, rows: 16, wrap_x: false, wrap_y: false }, compiled.layers.len());
        place_sliding(&world, &view, &mut art, &compiled, None, &mut UnitMemory::default(), &mut scene_selected, &Default::default(), &HashMap::new(), Some(10));
        assert!(scene_selected.motions.iter().any(|m| m.key == 20), "non-selected unit must already be in scene.motions");
        let unit10_motion = scene_selected.motions.iter().find(|m| m.key == 10).unwrap();
        assert_eq!(unit10_motion.sprites.1 - unit10_motion.sprites.0, 1, "cursor smoke emitted as single under-units free sprite");
        assert_eq!(scene_selected.sprites[unit10_motion.sprites.0 as usize].blend, scene::SpriteBlend::PaletteAlpha256);
        let unit20_motion_selected = scene_selected.motions.iter().find(|m| m.key == 20).unwrap();
        assert!(unit20_motion_selected.cells.contains(&(body_layer as u32, 2, 4)), "subsequent unit stays on Pass 7 layer despite smoky cursor");
        assert_eq!(unit20_motion_selected.sprites.0, unit20_motion_selected.sprites.1, "subsequent unit must not migrate to free_tail");

        // Hiding the selection cursor (as happens on move start) must keep unit 20
        // on the exact same Pass 7 layer without toggling `free_tail`.
        world.selection = None;
        let mut scene_hidden = Scene::empty(scene::WorldShape { cols: 8, rows: 16, wrap_x: false, wrap_y: false }, compiled.layers.len());
        place_sliding(&world, &view, &mut art, &compiled, None, &mut UnitMemory::default(), &mut scene_hidden, &Default::default(), &HashMap::new(), None);
        let unit20_motion_hidden = scene_hidden.motions.iter().find(|m| m.key == 20).unwrap();
        assert_eq!(unit20_motion_hidden.cells, unit20_motion_selected.cells, "hiding smoky cursor must not migrate subsequent units");
        assert_eq!(unit20_motion_hidden.sprites.0, unit20_motion_hidden.sprites.1);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
