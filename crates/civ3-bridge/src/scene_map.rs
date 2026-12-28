//! Civilization III world -> game-agnostic scene.
//!
//! This is where the game's rendering *logic* lives (which sprite a tile
//! shows, see `rules`); *what* the sprites are and how they are drawn is data
//! in `assets/civ3/civ3.toml`. Layers are addressed by name, sprites by the
//! game's own array names, so the two stay in step.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use render_desc::Compiled;
use scene::{Scene, View, WorldShape};

use crate::rules;
use crate::world::{Civ3City, Civ3Improvement, Civ3Tile, Civ3View, Civ3World, IconBuilding, WallBuilding};

/// How far the map's sprites reach beyond their cells (left, top, right,
/// bottom; see `tile_render::Camera::overhang`): tall art (mountains,
/// cities) up, units' 240×240 frames around their tiles' centres up, down
/// and to the sides, an army's banner 40 px further right (§10.11). Views
/// without the game's cull rectangle draw the cells that far outside.
pub const OVERHANG: (u32, u32, u32, u32) = (128, 128, 128, 128);

/// The view showing what the game shows.
pub const GAME_VIEW: u32 = 0;
/// The city screen's view of the city's surroundings (while it is open).
pub const CITY_VIEW: u32 = 1;
/// The binding of [`CITY_VIEW`] (`scene::View::binding`): the city screen's
/// fog of war, in slots of the fog layers ([`CITY_FOG_SLOTS`]), while every
/// other view keeps the player's (docs/per-view-layers.md).
pub const CITY_BINDING: u32 = 1;
/// The slots of the city screen's fog: (layer, slot id).
pub const CITY_FOG_SLOTS: [(&str, u32); 2] = [("fog", 1), ("fog_edge", 2)];
/// The game's frame (its main screen's panels and buttons), over every
/// view (no world of its own).
pub const INTERFACE_VIEW: u32 = 254;
/// The menus over the frame: the game's other screens (the popup has a
/// view of its own, `interface_parts::POPUP_VIEW`, over this one).
pub const MENU_VIEW: u32 = 255;

/// Moves the screen-space sprites among the scene's sprites into overlays:
/// those drawn between render passes (map labels, under the fog of war)
/// into the game view's, the rest into the interface view's.
pub fn overlay_screen_sprites(scene: &mut Scene) {
    let (screen, world): (Vec<_>, Vec<_>) = std::mem::take(&mut scene.sprites).into_iter().partition(|s| s.screen);
    scene.sprites = world;
    let (top, under): (Vec<_>, Vec<_>) = screen.into_iter().partition(|s| s.after_pass == u32::MAX);
    if !under.is_empty() {
        scene.view_mut(GAME_VIEW).overlay.extend(under);
    }
    let interface = scene.view_mut(INTERFACE_VIEW);
    interface.view.interface_only = true;
    interface.overlay.extend(top);
}

/// Puts the menus' screen sprites into the menu view (over the frame;
/// those drawn under the fog of war, if any, into the game view's overlay);
/// no menu view without menus.
pub fn overlay_menus(scene: &mut Scene, sprites: Vec<scene::FreeSprite>) {
    let (top, under): (Vec<_>, Vec<_>) = sprites.into_iter().partition(|s| s.after_pass == u32::MAX);
    if !under.is_empty() {
        scene.view_mut(GAME_VIEW).overlay.extend(under);
    }
    if top.is_empty() {
        return;
    }
    let menus = scene.view_mut(MENU_VIEW);
    menus.view.interface_only = true;
    menus.view.menu = true;
    menus.overlay.extend(top);
}

/// Pre-resolved layer indices and hot sprite value tables for [`Mapper`],
/// eliminating per-tile `format!` string allocations and hash lookups on the
/// map rebuild and incremental dirty-tile update paths.
struct MapLookup {
    terrain: Option<usize>,
    polar_cap: Option<usize>,
    flood_plain: Option<usize>,
    rivers_under: Option<usize>,
    rivers_over: Option<usize>,
    fog: Option<usize>,
    fog_edge: Option<usize>,
    hills: Option<usize>,
    mountain: Option<usize>,
    irrigation: Option<usize>,
    tnt: Option<usize>,
    forest: Option<usize>,
    forest_over_road: Option<usize>,
    forest_over_railroad: Option<usize>,
    road: Option<usize>,
    railroad: Option<usize>,
    city: Option<usize>,
    grid: Option<usize>,
    victory_location: Option<usize>,
    resource_shadow: Option<usize>,
    resource: Option<usize>,
    border_shade: [Option<usize>; 4],
    border: [Option<usize>; 4],
    district_under: Vec<Option<usize>>,
    district_layers: Vec<Option<usize>>,
    district_res: Vec<Option<usize>>,
    /// Every layer written by [`Mapper::update_cell`] (everything except
    /// `unit_*` layers and `fog_edge`), cleared before rewriting a dirty cell.
    map_cell_layers: Vec<usize>,
    std_terrain: Vec<u32>,
    lm_terrain: Vec<u32>,
    border_shade_vals: [[u32; 8]; 4],
    border_vals: [[[u32; 8]; 4]; 32],
}

impl MapLookup {
    fn new(compiled: &Compiled) -> Self {
        let li = |name: &str| compiled.layer_index(name);
        let terrain = li("terrain");
        let border_shade = [
            li("border_nw_shade"),
            li("border_ne_shade"),
            li("border_sw_shade"),
            li("border_se_shade"),
        ];
        let border = [li("border_nw"), li("border_ne"), li("border_sw"), li("border_se")];
        let map_cell_layers = compiled
            .layers
            .iter()
            .enumerate()
            .filter(|(_, l)| !l.name.starts_with("unit_") && l.name != "fog_edge")
            .map(|(i, _)| i)
            .collect();

        // Pre-resolve the 9*81 = 729 standard and landmark terrain sprites.
        let std_terrain = if terrain.is_some() {
            (0..729)
                .map(|i| compiled.value_in("terrain", &format!("Std_Terrain_Images/{i}"), 0).unwrap_or(0))
                .collect()
        } else {
            Vec::new()
        };
        let lm_terrain = if terrain.is_some() {
            (0..729)
                .map(|i| compiled.value_in("terrain", &format!("LM_Terrain_Images/{i}"), 0).unwrap_or(0))
                .collect()
        } else {
            Vec::new()
        };

        let dirs = ["nw", "ne", "sw", "se"];
        let mut border_shade_vals = [[0u32; 8]; 4];
        for (d, dir) in dirs.iter().enumerate() {
            if border_shade[d].is_some() {
                let layer = format!("border_{dir}_shade");
                for i in 0..8 {
                    border_shade_vals[d][i] = compiled.value_in(&layer, &format!("Territory_Shade/{i}"), 0).unwrap_or(0);
                }
            }
        }
        let mut border_vals = [[[0u32; 8]; 4]; 32];
        for colors in 0..32usize {
            let palette = compiled.palette(&format!("ntp@{colors}")).unwrap_or(0);
            for (d, dir) in dirs.iter().enumerate() {
                if border[d].is_some() {
                    let layer = format!("border_{dir}");
                    for i in 0..8 {
                        border_vals[colors][d][i] =
                            compiled.value_in(&layer, &format!("Territory_Images/{i}"), palette).unwrap_or(0);
                    }
                }
            }
        }

        Self {
            terrain,
            polar_cap: li("polar_cap"),
            flood_plain: li("flood_plain"),
            rivers_under: li("rivers_under"),
            rivers_over: li("rivers_over"),
            fog: li("fog"),
            fog_edge: li("fog_edge"),
            hills: li("hills"),
            mountain: li("mountain"),
            irrigation: li("irrigation"),
            tnt: li("tnt"),
            forest: li("forest"),
            forest_over_road: li("forest_over_road"),
            forest_over_railroad: li("forest_over_railroad"),
            road: li("road"),
            railroad: li("railroad"),
            city: li("city"),
            grid: li("grid"),
            victory_location: li("victory_location"),
            resource_shadow: li("resource_shadow"),
            resource: li("resource"),
            border_shade,
            border,
            district_under: crate::district_art::UNDER_RESOURCE_LAYERS.iter().map(|l| li(l)).collect(),
            district_layers: crate::district_art::LAYERS.iter().map(|l| li(l)).collect(),
            district_res: crate::district_art::RESOURCE_LAYERS.iter().map(|l| li(l)).collect(),
            map_cell_layers,
            std_terrain,
            lm_terrain,
            border_shade_vals,
            border_vals,
        }
    }
}

/// Resolves (layer, sprite) names to cell values, caching the lookups.
pub struct Mapper<'a> {
    compiled: &'a Compiled,
    lookup: MapLookup,
    cache: RefCell<HashMap<(usize, String, u32), u32>>,
}

impl<'a> Mapper<'a> {
    pub fn new(compiled: &'a Compiled) -> Self {
        Self { compiled, lookup: MapLookup::new(compiled), cache: RefCell::new(HashMap::new()) }
    }

    /// Creates a `Mapper` reusing an existing lookup cache (valid across
    /// growths that do not touch map layers).
    pub fn with_cache(compiled: &'a Compiled, cache: HashMap<(usize, String, u32), u32>) -> Self {
        Self { compiled, lookup: MapLookup::new(compiled), cache: RefCell::new(cache) }
    }

    /// Consumes the `Mapper` and returns its lookup cache so `compiled` can
    /// be mutated by a growth without discarding map lookups.
    pub fn into_cache(self) -> HashMap<(usize, String, u32), u32> {
        self.cache.into_inner()
    }

    fn put(&self, scene: &mut Scene, layer: &str, col: u32, row: u32, sprite: Option<String>) {
        self.put_in(scene, layer, col, row, sprite, 0);
    }

    fn put_idx(&self, scene: &mut Scene, index: Option<usize>, layer: &str, col: u32, row: u32, sprite: Option<String>) {
        if let (Some(index), Some(sprite)) = (index, sprite) {
            let value = self.value_for_index(index, layer, sprite, 0);
            if value != 0 {
                scene.set(index, col, row, value);
            }
        }
    }

    /// [`Mapper::put`], the layer's indexed sprites through named palette `palette`.
    fn put_in(&self, scene: &mut Scene, layer: &str, col: u32, row: u32, sprite: Option<String>, palette: u32) {
        if let Some((index, value)) = self.value(layer, sprite, palette) {
            scene.set(index, col, row, value);
        }
    }

    fn value_for_index(&self, index: usize, layer: &str, sprite: String, palette: u32) -> u32 {
        let mut cache = self.cache.borrow_mut();
        *cache.entry((index, sprite, palette)).or_insert_with_key(|(_, s, p)| {
            self.compiled.value_in(layer, s, *p).unwrap_or_else(|| {
                log::warn!("layer {layer} has no sprite {s}");
                render_errors::report(render_errors::Kind::MissingSprite, &format!("map layer {layer}; {}", render_errors::class_of(s)), format_args!("{s}"));
                0
            })
        })
    }

    /// The layer's index and the value drawing `sprite` on it (through
    /// named palette `palette`), unless it draws nothing.
    fn value(&self, layer: &str, sprite: Option<String>, palette: u32) -> Option<(usize, u32)> {
        let (Some(index), Some(sprite)) = (self.compiled.layer_index(layer), sprite) else { return None };
        let value = self.value_for_index(index, layer, sprite, palette);
        (value != 0).then_some((index, value))
    }

    fn map_shape(world: &Civ3World) -> WorldShape {
        WorldShape {
            cols: (world.width / 2).max(1) as u32,
            // Vertex layers live in the tile below the vertex: one more row
            // for the vertices along the bottom edge, and one for the fog of
            // war the game draws below them (off the map, measured).
            rows: (world.height + 2 * i32::from(!world.wrap_y)).max(1) as u32,
            wrap_x: world.wrap_x,
            wrap_y: world.wrap_y,
        }
    }

    fn game_view_of(world: &Civ3World, view: &Civ3View, viewport: (u32, u32)) -> View {
        // The game draws lattice cells TileX_Min..=TileX_Max ×
        // TileY_Min..=TileY_Max only (§3), even where a tall sprite from
        // outside that range would reach into the screen.
        let (sx, sy) = if view.zoomed_out { (32, 16) } else { (64, 32) };
        let cull = (view.tile_x.0 * sx, view.tile_y.0 * sy, (view.tile_x.1 + 1) * sx, (view.tile_y.1 + 1) * sy);
        // The game's view (id 0), at the window's top-left; zoomed out the
        // same art at half size (§3), drawn so by the renderer.
        let downscale = if view.zoomed_out { 2 } else { 1 };
        View {
            camera_x: view.camera_x,
            camera_y: view.camera_y,
            zoom: (1, 1),
            viewport,
            cull: Some(cull),
            downscale,
            hidden_categories: world.clean_map,
            ..Default::default()
        }
    }

    /// Recomputes every map cell layer (excluding `unit_*` and `fog_edge`) for
    /// one lattice cell `(col, row)`. When `clear_first` is true, existing map
    /// layer entries at `(col, row)` are cleared to 0 before rewriting.
    pub fn update_cell(&self, scene: &mut Scene, world: &Civ3World, view: &Civ3View, col: u32, row: u32, clear_first: bool) {
        let lk = &self.lookup;
        if clear_first {
            for &li in &lk.map_cell_layers {
                scene.set(li, col, row, 0);
                scene.set_phase(li, col, row, 0);
                scene.set_offset(li, col, row, (0, 0));
            }
        }
        let (x, y) = (2 * col as i32 + (row as i32 & 1), row as i32);
        let tile = world.tile(x, y);
        // Vertex layers: the vertex above this tile, (x, y - 1). Above
        // the top row of a map that does not wrap vertically there is
        // none: the game skips cells outside the map (§5.2; polar
        // caps fill the gap).
        let off_map = y == 0 && !world.wrap_y;
        let terrain = if off_map { None } else { rules::terrain_vertex(world, x, y - 1) };
        if let (Some(t_layer), Some(ti)) = (lk.terrain, terrain) {
            let landmark = rules::landmark_vertex(world, x, y - 1);
            let fast_val = usize::try_from(ti)
                .ok()
                .and_then(|idx| if landmark { lk.lm_terrain.get(idx) } else { lk.std_terrain.get(idx) })
                .copied()
                .unwrap_or(0);
            if fast_val != 0 {
                scene.set(t_layer, col, row, fast_val);
            } else {
                let array = if landmark { "LM_Terrain_Images" } else { "Std_Terrain_Images" };
                self.put_idx(scene, Some(t_layer), "terrain", col, row, Some(format!("{array}/{ti}")));
            }
        }
        self.put_idx(scene, lk.polar_cap, "polar_cap", col, row, rules::polar_cap(world, x, y - 1));
        let river = if off_map { rules::VertexRiver::default() } else { rules::vertex_river(world, x, y - 1) };
        self.put_idx(scene, lk.flood_plain, "flood_plain", col, row, river.flood_plain);
        if river.under_objects {
            self.put_idx(scene, lk.rivers_under, "rivers_under", col, row, river.river);
        } else {
            self.put_idx(scene, lk.rivers_over, "rivers_over", col, row, river.river);
        }
        // (The fog of war is drawn there, measured: the player's;
        // a city screen's in slots of its own, `city_fog`.)
        self.put_idx(scene, lk.fog, "fog", col, row, rules::fog_with(world, None, x, y - 1));
        // Tile layers.
        if tile.is_none() {
            return;
        }
        // C3X's districts (drawn instead of the tile's buildings, and in
        // its resources' place), as slices of their art.
        if !world.districts.is_empty() {
            let stages = crate::districts::stages(world, x, y, view.zoomed_out);
            let slice = |d: Option<&crate::districts::DistrictDraw>| d.map(|d| crate::district_art::Slice::of(d).sprite());
            // A district drawn over a resource must not merge its
            // resource/shadow into the building category. Preserve
            // their original order in separate resource layers.
            let separate = lk.district_under.first().copied().flatten().is_some();
            let before = if separate { stages.building_resources } else { 0 };
            for (i, layer) in crate::district_art::UNDER_RESOURCE_LAYERS.iter().enumerate().filter(|(i, _)| *i < before) {
                self.put_idx(scene, lk.district_under[i], layer, col, row, slice(stages.buildings.get(i)));
            }
            for (i, layer) in crate::district_art::LAYERS.iter().enumerate() {
                self.put_idx(scene, lk.district_layers[i], layer, col, row, slice(stages.buildings.get(before + i)));
            }
            for (i, layer) in crate::district_art::RESOURCE_LAYERS.iter().enumerate() {
                self.put_idx(scene, lk.district_res[i], layer, col, row, slice(stages.resources.get(i)));
            }
        }
        if tile.is_some_and(|t| t.terrain() == rules::terrain::HILLS) && lk.hills.is_some() {
            self.put_idx(scene, lk.hills, "hills", col, row, rules::mountain(world, x, y));
        } else {
            self.put_idx(scene, lk.mountain, "mountain", col, row, rules::mountain(world, x, y));
        }
        self.put_idx(scene, lk.irrigation, "irrigation", col, row, rules::irrigation(world, x, y));
        self.put_idx(scene, lk.tnt, "tnt", col, row, rules::tnt(world, x, y));
        // C3X's draw_forests_over_roads_and_railroads: a forest with a road
        // is drawn after the road instead, and again after the railroad.
        let (road, rail) = rules::roads(world, x, y);
        let forest = rules::forest(world, x, y);
        let over_roads = world.district_configs.flags.forests_over_roads
            && tile.is_some_and(|t| t.terrain() == rules::terrain::FOREST)
            && road.is_some();
        self.put_idx(scene, lk.forest, "forest", col, row, forest.clone().filter(|_| !over_roads));
        // A border's darkening and coloured texels are drawn as two
        // layers (they do not overlap, so the order between them
        // does not matter).
        const DIRS: [&str; 4] = ["nw", "ne", "sw", "se"];
        for (d, border) in rules::borders(world, x, y).into_iter().enumerate() {
            let Some((colors, index)) = border else { continue };
            if let Some(shade_layer) = lk.border_shade[d] {
                let fast = usize::try_from(index)
                    .ok()
                    .and_then(|i| lk.border_shade_vals[d].get(i))
                    .copied()
                    .unwrap_or(0);
                if fast != 0 {
                    scene.set(shade_layer, col, row, fast);
                } else {
                    self.put(scene, &format!("border_{}_shade", DIRS[d]), col, row, Some(format!("Territory_Shade/{index}")));
                }
            }
            if let Some(b_layer) = lk.border[d] {
                let fast = usize::try_from(colors)
                    .ok()
                    .zip(usize::try_from(index).ok())
                    .and_then(|(c, i)| lk.border_vals.get(c)?.get(d)?.get(i))
                    .copied()
                    .unwrap_or(0);
                if fast != 0 {
                    scene.set(b_layer, col, row, fast);
                } else {
                    let palette = self.compiled.palette(&format!("ntp@{colors}")).unwrap_or(0);
                    self.put_in(scene, &format!("border_{}", DIRS[d]), col, row, Some(format!("Territory_Images/{index}")), palette);
                }
            }
        }
        self.put_idx(scene, lk.road, "road", col, row, road);
        self.put_idx(scene, lk.forest_over_road, "forest_over_road", col, row, forest.clone().filter(|_| over_roads));
        self.put_idx(scene, lk.railroad, "railroad", col, row, rail.clone());
        self.put_idx(scene, lk.forest_over_railroad, "forest_over_railroad", col, row, forest.filter(|_| over_roads && rail.is_some()));
        self.put_idx(scene, lk.city, "city", col, row, rules::city(world, x, y));
        // The map grid (Ctrl+G), when it is on.
        self.put_idx(scene, lk.grid, "grid", col, row, crate::targeting::grid_cell(world, (x, y), view.zoomed_out));
        self.put_idx(scene, lk.victory_location, "victory_location", col, row, rules::victory_location(world, x, y));
        for (layer, sprite) in rules::terrain_buildings(world, x, y).into_iter().chain(rules::pollution(world, x, y)) {
            self.put(scene, layer, col, row, Some(sprite));
        }
        if let Some((shadow, icon)) = rules::resource(world, x, y) {
            self.put_idx(scene, lk.resource_shadow, "resource_shadow", col, row, Some(shadow));
            self.put_idx(scene, lk.resource, "resource", col, row, Some(icon));
        }
    }

    /// Builds the scene for `world` with the game's view (`view`, in a
    /// viewport of `viewport` pixels; (0, 0): the whole window) as view
    /// [`GAME_VIEW`].
    pub fn scene(&self, world: &Civ3World, view: &Civ3View, viewport: (u32, u32), tick: u32) -> Scene {
        let shape = Self::map_shape(world);
        let mut scene = Scene::empty_with(shape, self.compiled.layers.iter().map(|l| (l.per_cell_phase, l.per_cell_offset)));
        scene.tick = tick;
        scene.view_mut(GAME_VIEW).view = Self::game_view_of(world, view, viewport);

        for row in 0..shape.rows {
            for col in 0..shape.cols {
                self.update_cell(&mut scene, world, view, col, row, false);
            }
        }
        self.edge_fog(&mut scene, world, None);
        self.city_fog(&mut scene, world);
        scene
    }

    /// Updates one row's `fog_edge` cell and returns its `(col, row)` if
    /// `fog_edge` is active on this non-wrapping map.
    fn update_edge_fog_row(&self, scene: &mut Scene, world: &Civ3World, focus: Option<i32>, row: u32, clear_first: bool) -> Option<(u32, u32)> {
        if scene.shape.cols == 0 || row >= scene.shape.rows {
            return None;
        }
        let layer = self.lookup.fog_edge.filter(|_| !world.wrap_x)?;
        let (col, vx, dx) = if row & 1 != 0 {
            (0, -1, -128)
        } else {
            (scene.shape.cols - 1, world.width, 128)
        };
        if clear_first {
            scene.set(layer, col, row, 0);
        }
        self.put_idx(scene, Some(layer), "fog_edge", col, row, rules::fog_with(world, focus, vx, row as i32 - 1));
        scene.set_offset(layer, col, row, (dx, 0));
        Some((col, row))
    }

    /// The fog sweep visits odd vertices outside the map too, unlike the
    /// terrain sweep. One alternating half-diamond along each non-wrapping
    /// side belongs to a vertex the tile grid cannot represent. Store it in
    /// the adjacent edge cell with an offset, so it also repeats correctly
    /// on maps that wrap vertically without changing the map's dimensions.
    /// As the city screen of city `focus` shows it (`None`: the player's).
    fn edge_fog(&self, scene: &mut Scene, world: &Civ3World, focus: Option<i32>) {
        if scene.shape.cols == 0 || self.lookup.fog_edge.filter(|_| !world.wrap_x).is_none() {
            return;
        }
        for row in 0..scene.shape.rows {
            self.update_edge_fog_row(scene, world, focus, row, false);
        }
    }

    /// Refreshes `scene.slots` and `scene.bindings` for the open city screen's
    /// fog of war (`None` clears them).
    fn refresh_city_fog(&self, scene: &mut Scene, world: &Civ3World) {
        scene.slots.clear();
        scene.bindings.clear();
        self.city_fog(scene, world);
    }

    /// The open city screen's fog of war (its city's own tiles lit, the
    /// rest of its radius dimmed; `rules::fog`) for [`CITY_VIEW`] only:
    /// the fog layers' cells as it shows them, in slots bound to
    /// [`CITY_BINDING`], where they differ from the player's fog, which
    /// every other view keeps. None without a city in focus. (Only the fog
    /// differs: the city screen shows the player's world otherwise.)
    fn city_fog(&self, scene: &mut Scene, world: &Civ3World) {
        let Some(focus) = world.focus_city.filter(|&id| world.city(id).is_some()) else { return };
        let layers: Vec<(usize, u32)> = CITY_FOG_SLOTS.iter().filter_map(|&(name, slot)| self.compiled.layer_index(name).map(|l| (l, slot))).collect();
        // The fog layers alone, as the city screen shows them.
        let mut lit = Scene { shape: scene.shape, layers: vec![scene::LayerCells::default(); scene.layers.len()], ..Default::default() };
        let n = (scene.shape.cols * scene.shape.rows) as usize;
        for &(l, _) in &layers {
            let own = &scene.layers[l];
            lit.layers[l] = scene::LayerCells { values: vec![0; n], phases: own.phases.as_ref().map(|_| vec![0; n]), offsets: own.offsets.as_ref().map(|_| vec![(0, 0); n]) };
        }
        for row in 0..scene.shape.rows {
            for col in 0..scene.shape.cols {
                let (x, y) = (2 * col as i32 + (row as i32 & 1), row as i32);
                self.put(&mut lit, "fog", col, row, rules::fog_with(world, Some(focus), x, y - 1));
            }
        }
        self.edge_fog(&mut lit, world, Some(focus));
        let mut binding = scene::Binding { id: CITY_BINDING, slots: Vec::new() };
        for (l, id) in layers {
            let cells = std::mem::take(&mut lit.layers[l]);
            if cells != scene.layers[l] {
                scene.slots.push(scene::LayerSlot { id, layer: l as u32, cells });
                binding.slots.push((l as u32, id));
            }
        }
        if !binding.slots.is_empty() {
            scene.bindings.push(binding);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct MapGlobalKey {
    width: i32,
    height: i32,
    wrap_x: bool,
    wrap_y: bool,
    seed: u32,
    flags: u32,
    player: i32,
    debug_mode_bits: u32,
    preferences: u32,
    grid: bool,
    zoomed_out: bool,
    map_art_generation: u64,
    layer_count: usize,
    resource_icons: Vec<i32>,
    resource_visible: Vec<bool>,
    eras: Vec<i32>,
    color_tables: Vec<i32>,
    capitals: Vec<i32>,
    races: Vec<i32>,
    culture_groups: Vec<i32>,
    max_town: i32,
    max_city: i32,
    governments: Vec<i32>,
    wall_buildings: Vec<WallBuilding>,
    icon_buildings: Vec<IconBuilding>,
    free_improvements: Vec<Vec<i32>>,
    improvements: Vec<Civ3Improvement>,
    relations: Vec<civ3_sys::world::Relation>,
    outposts: Vec<(i32, i32)>,
    district_configs: Arc<civ3_sys::c3x::DistrictConfigs>,
    districts: Vec<civ3_sys::c3x::District>,
}

impl MapGlobalKey {
    fn of(world: &Civ3World, view: &Civ3View, map_art_generation: u64, layer_count: usize) -> Self {
        Self {
            width: world.width,
            height: world.height,
            wrap_x: world.wrap_x,
            wrap_y: world.wrap_y,
            seed: world.seed,
            flags: world.flags,
            player: world.player,
            debug_mode_bits: world.debug_mode_bits,
            preferences: world.preferences,
            grid: world.targeting.grid,
            zoomed_out: view.zoomed_out,
            map_art_generation,
            layer_count,
            resource_icons: world.resource_icons.clone(),
            resource_visible: world.resource_visible.clone(),
            eras: world.eras.clone(),
            color_tables: world.color_tables.clone(),
            capitals: world.capitals.clone(),
            races: world.races.clone(),
            culture_groups: world.culture_groups.clone(),
            max_town: world.max_town,
            max_city: world.max_city,
            governments: world.governments.clone(),
            wall_buildings: world.wall_buildings.clone(),
            icon_buildings: world.icon_buildings.clone(),
            free_improvements: world.free_improvements.clone(),
            improvements: world.improvements.clone(),
            relations: world.relations.clone(),
            outposts: world.outposts.clone(),
            district_configs: Arc::clone(&world.district_configs),
            districts: world.districts.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CityVisual {
    id: i32,
    x: i32,
    y: i32,
    civ: i32,
    size: i32,
    improvements: [u8; 32],
    wonder_in_production: Option<i32>,
}

impl CityVisual {
    fn of(c: &Civ3City) -> Self {
        Self {
            id: c.id,
            x: c.x,
            y: c.y,
            civ: c.civ,
            size: c.size,
            improvements: c.improvements,
            wonder_in_production: c.wonder_in_production,
        }
    }
}

/// Appends every lattice cell `(col, row)` whose tile-centered or
/// vertex-centered map layers can be affected by a mutation at tile `(tx, ty)`.
pub fn affected_cells_for_tile(
    tx: i32,
    ty: i32,
    width: i32,
    height: i32,
    wrap_x: bool,
    wrap_y: bool,
    shape: WorldShape,
    out: &mut Vec<(u32, u32)>,
) {
    if width <= 0 || height <= 0 || shape.cols == 0 || shape.rows == 0 {
        return;
    }
    const OFFSETS: [(i32, i32); 9] = [
        (0, 0),
        (0, -2),
        (1, -1),
        (2, 0),
        (1, 1),
        (0, 2),
        (-1, 1),
        (-2, 0),
        (-1, -1),
    ];
    for (dx, dy) in OFFSETS {
        let mut x = tx + dx;
        let mut y = ty + dy;
        if wrap_x {
            x = x.rem_euclid(width);
        } else if !(0..width).contains(&x) {
            continue;
        }
        if wrap_y {
            y = y.rem_euclid(height);
        } else if !(0..shape.rows as i32).contains(&y) {
            continue;
        }
        if (x + y) & 1 != 0 {
            continue;
        }
        let col = (x / 2) as u32;
        let row = y as u32;
        if col < shape.cols && row < shape.rows {
            out.push((col, row));
        }
    }
}

/// Persistent map scene maintained incrementally across publish rounds.
///
/// Eliminates per-round 3.2 MiB `still_world` clones, 5–8 MiB `Scene` clones,
/// 32,768-tile rebuilds on single-tile changes, and 1.15M-cell `updates_since`
/// scans by tracking dirty tiles and unit layer cells in place.
#[derive(Default)]
pub struct IncrementalMap {
    global_key: Option<MapGlobalKey>,
    prev_tiles: Vec<Civ3Tile>,
    prev_city_visuals: Vec<CityVisual>,
    prev_cities: Vec<Civ3City>,
    prev_civ_adjectives: Vec<String>,
    prev_focus_city: Option<i32>,
    working_scene: Scene,
    prev_unit_cells: Vec<(u32, u32, u32)>,
    pending_dirty_cells: Vec<(u32, u32)>,
    pending_full_diff: bool,
    map_revision: u64,
    label_revision: u64,
}

impl IncrementalMap {
    pub fn new() -> Self {
        Self::default()
    }

    /// Synchronizes map layers, `fog_edge`, and `city_fog` with `(world, view)`
    /// without cloning `world.tiles` or rebuilding untouched cells. Returns
    /// `(map_revision, label_revision)` for downstream minimap/label memos.
    pub fn sync(
        &mut self,
        world: &Civ3World,
        view: &Civ3View,
        map_art_generation: u64,
        mapper: &Mapper<'_>,
    ) -> (u64, u64) {
        let key = MapGlobalKey::of(world, view, map_art_generation, mapper.compiled.layers.len());
        let needs_full = self.global_key.as_ref() != Some(&key) || self.prev_tiles.len() != world.tiles.len();
        if needs_full {
            self.working_scene = mapper.scene(world, view, (0, 0), 0);
            self.global_key = Some(key);
            self.prev_tiles.clone_from(&world.tiles);
            self.prev_city_visuals = world.cities.iter().map(CityVisual::of).collect();
            self.prev_cities.clone_from(&world.cities);
            self.prev_civ_adjectives.clone_from(&world.civ_adjectives);
            self.prev_focus_city = world.focus_city;
            self.prev_unit_cells.clear();
            self.pending_dirty_cells.clear();
            self.pending_full_diff = true;
            self.map_revision = self.map_revision.wrapping_add(1).max(1);
            self.label_revision = self.label_revision.wrapping_add(1).max(1);
            return (self.map_revision, self.label_revision);
        }

        // Incremental path: compare tiles in one tight linear scan.
        let per_row = (world.width / 2).max(1);
        let mut changed_coords: Vec<(i32, i32)> = Vec::new();
        for (idx, (old, new)) in self.prev_tiles.iter_mut().zip(&world.tiles).enumerate() {
            if *old != *new {
                *old = *new;
                let row = idx as i32 / per_row;
                let col = idx as i32 % per_row;
                changed_coords.push((col * 2 + (row & 1), row));
            }
        }

        // Compare city visual tuples (typically ~10–150 cities).
        let new_visuals: Vec<CityVisual> = world.cities.iter().map(CityVisual::of).collect();
        if new_visuals != self.prev_city_visuals {
            let old_by_id: HashMap<i32, &CityVisual> = self.prev_city_visuals.iter().map(|c| (c.id, c)).collect();
            let new_by_id: HashMap<i32, &CityVisual> = new_visuals.iter().map(|c| (c.id, c)).collect();
            let mut changed_city_areas: Vec<i16> = Vec::new();
            for c in &new_visuals {
                match old_by_id.get(&c.id) {
                    Some(prev) if *prev == c => {}
                    Some(prev) => {
                        changed_coords.push((prev.x, prev.y));
                        changed_coords.push((c.x, c.y));
                        if prev.improvements != c.improvements && let Ok(id) = i16::try_from(c.id) {
                            changed_city_areas.push(id);
                        }
                    }
                    None => {
                        changed_coords.push((c.x, c.y));
                        if let Ok(id) = i16::try_from(c.id) {
                            changed_city_areas.push(id);
                        }
                    }
                }
            }
            for prev in &self.prev_city_visuals {
                if !new_by_id.contains_key(&prev.id) {
                    changed_coords.push((prev.x, prev.y));
                    if let Ok(id) = i16::try_from(prev.id) {
                        changed_city_areas.push(id);
                    }
                }
            }
            if !changed_city_areas.is_empty() && !world.districts.is_empty() {
                for (idx, tile) in world.tiles.iter().enumerate() {
                    if changed_city_areas.contains(&tile.city_area) {
                        let row = idx as i32 / per_row;
                        let col = idx as i32 % per_row;
                        changed_coords.push((col * 2 + (row & 1), row));
                    }
                }
            }
            self.prev_city_visuals = new_visuals;
        }

        let mut label_changed = false;
        if self.prev_cities != world.cities {
            self.prev_cities.clone_from(&world.cities);
            label_changed = true;
        }
        if self.prev_civ_adjectives != world.civ_adjectives {
            self.prev_civ_adjectives.clone_from(&world.civ_adjectives);
            label_changed = true;
        }

        if !changed_coords.is_empty() {
            let shape = self.working_scene.shape;
            let mut dirty_cells: Vec<(u32, u32)> = Vec::with_capacity(changed_coords.len() * 9);
            let mut edge_rows: Vec<u32> = Vec::new();
            for &(tx, ty) in &changed_coords {
                affected_cells_for_tile(tx, ty, world.width, world.height, world.wrap_x, world.wrap_y, shape, &mut dirty_cells);
                if !world.wrap_x && (tx <= 1 || tx >= world.width - 2) {
                    for dr in -1..=2 {
                        let r = if world.wrap_y && world.height > 0 {
                            (ty + dr).rem_euclid(world.height) as u32
                        } else if (0..shape.rows as i32).contains(&(ty + dr)) {
                            (ty + dr) as u32
                        } else {
                            continue;
                        };
                        edge_rows.push(r);
                    }
                }
            }
            dirty_cells.sort_unstable();
            dirty_cells.dedup();
            for &(col, row) in &dirty_cells {
                mapper.update_cell(&mut self.working_scene, world, view, col, row, true);
            }
            if !edge_rows.is_empty() {
                edge_rows.sort_unstable();
                edge_rows.dedup();
                for row in edge_rows {
                    if let Some(cell) = mapper.update_edge_fog_row(&mut self.working_scene, world, None, row, true) {
                        dirty_cells.push(cell);
                    }
                }
            }
            if !self.pending_full_diff {
                self.pending_dirty_cells.extend(dirty_cells);
            }
            self.map_revision = self.map_revision.wrapping_add(1).max(1);
            label_changed = true;
            self.prev_focus_city = world.focus_city;
            if world.focus_city.is_some() || !self.working_scene.slots.is_empty() {
                mapper.refresh_city_fog(&mut self.working_scene, world);
            }
        } else if self.prev_focus_city != world.focus_city {
            self.prev_focus_city = world.focus_city;
            mapper.refresh_city_fog(&mut self.working_scene, world);
            self.map_revision = self.map_revision.wrapping_add(1).max(1);
        }

        if label_changed {
            self.label_revision = self.label_revision.wrapping_add(1).max(1);
        }
        (self.map_revision, self.label_revision)
    }

    /// Clears only the previous frame's unit layer cells and transient
    /// per-frame fields (keeping map layers, slots, and bindings intact),
    /// refreshes `GAME_VIEW`, and returns a mutable reference to the persistent
    /// working [`Scene`].
    pub fn begin_frame(&mut self, world: &Civ3World, view: &Civ3View, viewport: (u32, u32), tick: u32) -> &mut Scene {
        for (layer, col, row) in self.prev_unit_cells.drain(..) {
            let li = layer as usize;
            if li < self.working_scene.layers.len() {
                self.working_scene.set(li, col, row, 0);
                self.working_scene.set_phase(li, col, row, 0);
                self.working_scene.set_offset(li, col, row, (0, 0));
            }
            if !self.pending_full_diff {
                self.pending_dirty_cells.push((col, row));
            }
        }
        self.working_scene.sprites.clear();
        self.working_scene.sprite_lifetimes.clear();
        self.working_scene.motions.clear();
        self.working_scene.views.clear();
        self.working_scene.zooms.clear();
        self.working_scene.focus = None;
        self.working_scene.focus_motion = None;
        self.working_scene.camera_focus = None;
        self.working_scene.camera_arrival = None;
        self.working_scene.map_wheel_step = (0, 0);
        self.working_scene.minimap = None;
        self.working_scene.patches.clear();
        self.working_scene.settings = None;
        self.working_scene.settings_preview = None;
        self.working_scene.interface = Default::default();
        self.working_scene.interactables.clear();
        self.working_scene.cursor = Default::default();
        self.working_scene.cursor_at = None;
        self.working_scene.screen_size = (0, 0);
        self.working_scene.looks.clear();
        self.working_scene.tick = tick;
        self.working_scene.view_mut(GAME_VIEW).view = Mapper::game_view_of(world, view, viewport);
        &mut self.working_scene
    }

    /// Records every unit layer cell written by `units::place_sliding` (read
    /// directly from `working_scene.motions`) so the next frame can clear only
    /// those cells and the incremental publisher diffs only those coordinates.
    pub fn record_unit_cells(&mut self) {
        self.prev_unit_cells.clear();
        for m in &self.working_scene.motions {
            for &(layer, col, row) in &m.cells {
                self.prev_unit_cells.push((layer, col, row));
                if !self.pending_full_diff {
                    self.pending_dirty_cells.push((col, row));
                }
            }
        }
    }

    pub fn scene_mut(&mut self) -> &mut Scene {
        &mut self.working_scene
    }

    pub fn scene(&self) -> &Scene {
        &self.working_scene
    }

    /// Returns `(&mut working_scene, dirty_cells)` for `Presenter::publish_incremental`.
    /// `None` requests a full layout/layer diff (first map frame, global rebuild,
    /// or returning from Title/Preview).
    pub fn publish_parts(&mut self) -> (&mut Scene, Option<&[(u32, u32)]>) {
        if self.pending_full_diff {
            (&mut self.working_scene, None)
        } else {
            self.pending_dirty_cells.sort_unstable();
            self.pending_dirty_cells.dedup();
            (&mut self.working_scene, Some(&self.pending_dirty_cells))
        }
    }

    /// Marks the accumulated dirty cells as accepted by the renderer.
    pub fn mark_published(&mut self) {
        self.pending_dirty_cells.clear();
        self.pending_full_diff = false;
    }

    /// Forces the next map publication to perform a full diff against `sent`
    /// (called after a non-map Title or Preview scene replaces the sent scene).
    pub fn mark_unsent(&mut self) {
        self.pending_full_diff = true;
        self.pending_dirty_cells.clear();
    }
}

/// World-space free sprites placed in the pixels of the zoomed-out view
/// (the city labels, laid out there, §10.8) at full size: the renderer
/// halves world positions again for the view showing the world at half
/// size (`View::downscale`), as the game draws everything zoomed out (§3).
pub fn from_zoomed_out(sprites: &mut [scene::FreeSprite]) {
    for s in sprites.iter_mut().filter(|s| !s.screen) {
        s.x *= 2;
        s.y *= 2;
    }
}

/// The city screen is open: the game view is hidden (the screen covers it)
/// and the city's surroundings show in `rect` (window pixels: x, y, w, h)
/// through a camera at `camera` (the window's top-left, full-size world
/// pixels: `city_screen::camera`), with the map labels. The city screen
/// always shows the world at its normal size (`City_Form_open` forces the
/// normal zoom), whatever the game view was.
pub fn city_view(scene: &mut Scene, camera: (i32, i32), [x, y, w, h]: [i32; 4]) {
    let game = scene.view_mut(GAME_VIEW);
    game.view.interface_only = true;
    let labels = std::mem::take(&mut game.overlay);
    let downscale = 1;
    let city = scene.view_mut(CITY_VIEW);
    city.view = View {
        camera_x: camera.0 + x,
        camera_y: camera.1 + y,
        zoom: (1, 1),
        viewport: (w as u32, h as u32),
        origin: (x, y),
        downscale,
        // Its own fog of war (`Mapper::city_fog`).
        binding: CITY_BINDING,
        ..Default::default()
    };
    city.overlay = labels;
}

/// The tile whose diamond holds world pixel (wx, wy) (tile (x, y), x + y
/// even, has its 128×64 footprint at (64·x, 32·y); half that zoomed out),
/// wrapped where the map wraps; `None` off the map.
pub fn tile_at(world: &Civ3World, (wx, wy): (i32, i32), zoomed_out: bool) -> Option<(i32, i32)> {
    let (wx, wy) = if zoomed_out { (2 * wx, 2 * wy) } else { (wx, wy) };
    let (cx, cy) = ((wx - 64).div_euclid(64), (wy - 32).div_euclid(32));
    let mut best = None;
    for y in cy - 1..=cy + 2 {
        for x in cx - 1..=cx + 2 {
            if (x + y).rem_euclid(2) != 0 {
                continue;
            }
            // Diamond distance from the tile's centre (≤ 1 inside it).
            let d = (wx - (64 * x + 64)).abs() * 32 + (wy - (32 * y + 32)).abs() * 64;
            if best.is_none_or(|(b, _)| d < b) {
                best = Some((d, (x, y)));
            }
        }
    }
    let (_, (x, y)) = best?;
    let x = if world.wrap_x { x.rem_euclid(world.width.max(1)) } else { x };
    let y = if world.wrap_y { y.rem_euclid(world.height.max(1)) } else { y };
    world.tile(x, y).map(|_| (x, y))
}

#[cfg(test)]
mod clean_map_tests {
    use super::*;
    use crate::world::Civ3Tile;
    use viewer_settings::clean_map;

    #[test]
    fn every_game_map_category_is_tagged_and_fog_cannot_be_hidden() {
        let desc = render_desc::Description::parse(crate::assets::BUILTIN_DESC).unwrap();
        let category = |name: &str| desc.layers.iter().find(|l| l.name == name).unwrap().category;
        for (name, expected) in [
            ("flood_plain", clean_map::RIVERS), ("rivers_under", clean_map::RIVERS), ("rivers_over", clean_map::RIVERS),
            ("mountain", clean_map::MOUNTAINS), ("hills", clean_map::HILLS),
            ("forest", clean_map::FORESTS), ("forest_over_road", clean_map::FORESTS), ("forest_over_railroad", clean_map::FORESTS),
            ("mine", clean_map::BUILDINGS), ("district_0", clean_map::BUILDINGS), ("colony", clean_map::BUILDINGS),
            ("road", clean_map::ROADS), ("railroad", clean_map::ROADS), ("irrigation", clean_map::IRRIGATION),
            ("resource", clean_map::RESOURCES), ("resource_shadow", clean_map::RESOURCES), ("district_resource_0", clean_map::RESOURCES), ("district_under_resource_0", clean_map::RESOURCES), ("tnt", clean_map::YIELDS),
            ("pollution", clean_map::POLLUTION), ("craters", clean_map::POLLUTION), ("border_nw", clean_map::BOUNDARIES),
            ("border_nw_shade", clean_map::BOUNDARIES), ("city", clean_map::CITIES), ("victory_location", clean_map::CITIES), ("unit_disc", clean_map::UNITS),
        ] { assert_eq!(category(name), expected, "{name}"); }
        for name in ["terrain", "polar_cap", "fog", "fog_edge"] { assert_eq!(category(name), 0, "{name}"); }
        for layer in desc.layers.iter().filter(|l| l.name.starts_with("unit_")) {
            assert_eq!(layer.category, clean_map::UNITS, "{}", layer.name);
        }
        let mountains = desc.layers.iter().find(|l| l.name == "mountain").unwrap();
        assert!(mountains.sets.iter().all(|s| !s.contains("Hills")));
    }

    #[test]
    fn clean_map_keeps_all_cells_and_hills_are_independent_of_mountains() {
        struct NoFiles;
        impl render_desc::ImageLoader for NoFiles {
            fn load(&self, _: &str, _: &toml::Table) -> Result<Vec<tile_render::RgbaImage>, String> { panic!("fixture is generated"); }
        }
        let compiled = render_desc::Description::parse(r#"
            [grid]
            layout = "staggered"
            step = [64, 32]
            [images.hills]
            source = "solid:100,180,40,255:16x1"
            [images.mountains]
            source = "solid:180,180,180,255:16x1"
            [sheets.hills]
            image = "hills"
            cell = [1, 1]
            grid = [16, 1]
            group = "Hills_Images"
            [sheets.mountains]
            image = "mountains"
            cell = [1, 1]
            grid = [16, 1]
            group = "Mountains_Images"
            [[layers]]
            name = "mountain"
            category = 2
            sets = ["Mountains_Images/*"]
            [[layers]]
            name = "hills"
            category = 4
            sets = ["Hills_Images/*"]
        "#).unwrap().compile(&NoFiles, 256).unwrap();
        let tile = |terrain| Civ3Tile { square_type: (terrain << 12) | (rules::terrain::GRASSLAND << 8), ..Default::default() };
        let mut world = Civ3World { width: 4, height: 2, tiles: vec![tile(rules::terrain::HILLS), tile(rules::terrain::MOUNTAINS), tile(rules::terrain::GRASSLAND), tile(rules::terrain::GRASSLAND)], ..Default::default() };
        let mapper = Mapper::new(&compiled);
        let normal = mapper.scene(&world, &Civ3View::default(), (100, 100), 0);
        world.clean_map = clean_map::ALL;
        let clean = mapper.scene(&world, &Civ3View::default(), (100, 100), 0);
        assert_eq!(normal.layers, clean.layers, "each camera filters its own immutable world");
        assert_eq!(clean.view(GAME_VIEW).unwrap().view.hidden_categories, clean_map::ALL);
        let hills = &clean.layers[compiled.layer_index("hills").unwrap()].values;
        let mountain = &clean.layers[compiled.layer_index("mountain").unwrap()].values;
        assert!(hills[0] > 0 && hills[1] == 0);
        assert!(mountain[0] == 0 && mountain[1] > 0);
    }
}


#[cfg(test)]
mod edge_fog_tests {
    use super::*;
    use crate::world::Civ3Tile;
    use tile_render::{Blend, Camera, PlacedSprite, RgbaImage};

    fn fog_description() -> render_desc::Description {
        let mut desc = render_desc::Description::parse(crate::assets::BUILTIN_DESC).unwrap();
        desc.images.retain(|name, _| name == "fog");
        desc.sheets.retain(|name, _| name == "fog");
        desc.layers.retain(|layer| matches!(layer.name.as_str(), "fog" | "fog_edge"));
        desc.fonts.clear();
        desc.palettes.clear();
        desc.sets.clear();
        desc
    }

    struct FakeFog;
    impl render_desc::ImageLoader for FakeFog {
        fn load(&self, _: &str, _: &toml::Table) -> Result<Vec<RgbaImage>, String> {
            Ok(vec![RgbaImage::from_fn(1152, 576, |_, _| [9, 0, 0, 255])])
        }
    }

    #[test]
    fn a_city_screen_in_one_view_leaves_the_players_fog_in_every_other() {
        use crate::world::Civ3City;
        let compiled = fog_description().compile(&FakeFog, 1024).unwrap();
        let mapper = Mapper::new(&compiled);
        // Everything seen by player 1; the city at (8, 8) owns the tiles
        // west of x = 8.
        let mut world = Civ3World { player: 1, width: 20, height: 20, wrap_x: true, ..Default::default() };
        world.tiles = (0..10 * 20).map(|i| Civ3Tile { explored: 2, visibility: 2, owner: if (i % 10) * 2 < 8 { 1 } else { 0 }, ..Default::default() }).collect();
        world.cities.push(Civ3City { id: 0, x: 8, y: 8, civ: 1, ..Default::default() });
        let plain = mapper.scene(&world, &Civ3View::default(), (640, 320), 0);
        assert!(plain.slots.is_empty() && plain.bindings.is_empty(), "no screen of its own: one fog, shared");
        world.focus_city = Some(0);
        let mut open = mapper.scene(&world, &Civ3View::default(), (640, 320), 0);
        let camera = crate::city_screen::camera((8, 8), (1280, 640));
        city_view(&mut open, camera, [100, 50, 640, 320]);
        // Every view but the city screen's: the player's fog, unchanged.
        assert_eq!(open.layers, plain.layers);
        assert_eq!(open.view(GAME_VIEW).unwrap().view.binding, 0);
        assert_eq!(open.view(CITY_VIEW).unwrap().view.binding, CITY_BINDING);
        // The city screen's: the game's city-screen fog, in a slot.
        let fog = compiled.layer_index("fog").unwrap();
        assert_eq!(open.bindings, [scene::Binding { id: CITY_BINDING, slots: vec![(fog as u32, CITY_FOG_SLOTS[0].1)] }], "the edge fog does not differ on a map that wraps");
        let slot = &open.slots[0];
        for row in 0..open.shape.rows {
            for col in 0..open.shape.cols {
                let (x, y) = (2 * col as i32 + (row as i32 & 1), row as i32);
                let want = rules::fog(&world, x, y - 1).map_or(0, |s| compiled.value("fog", &s).unwrap());
                assert_eq!(slot.cells.values[(row * open.shape.cols + col) as usize], want, "({col}, {row})");
            }
        }
        // Drawn: a view of the city binding shows the city's fog, one of
        // the shared binding (the second pane, B) the player's.
        let map = tile_viewer::scene_world(&compiled, &open);
        let cameras = tile_viewer::scene_cameras(&open, (1280, 640), OVERHANG);
        let city = cameras[open.views.iter().position(|v| v.id == CITY_VIEW).unwrap()];
        let b = Camera { binding: tile_render::SHARED_BINDING, ..city };
        let render = |map: &tile_render::TileWorld, camera: &Camera| tile_render::reference::render(map, &compiled.atlas, camera, 0, [192, 160, 128, 255]);
        let player = render(&tile_viewer::scene_world(&compiled, &plain), &b);
        assert_eq!(render(&map, &b).as_bytes(), player.as_bytes(), "B's fog equals the normal fog");
        let mut old = plain.clone();
        old.layers[fog] = slot.cells.clone();
        let city_fog = render(&tile_viewer::scene_world(&compiled, &old), &b);
        assert_ne!(city_fog.as_bytes(), player.as_bytes());
        assert_eq!(render(&map, &city).as_bytes(), city_fog.as_bytes(), "A shows the city screen's dimming");
        // A map that does not wrap: the edge fog's slot too.
        world.wrap_x = false;
        let open = mapper.scene(&world, &Civ3View::default(), (640, 320), 0);
        assert_eq!(open.slots.iter().map(|s| s.id).collect::<Vec<_>>(), [1, 2]);
        world.focus_city = None;
        assert_eq!(open.layers, mapper.scene(&world, &Civ3View::default(), (640, 320), 0).layers);
    }

    #[test]
    fn nonwrapping_sides_keep_the_missing_fog_vertices_without_resizing_the_map() {
        let compiled = fog_description().compile(&FakeFog, 1024).unwrap();
        let edge = compiled.layer_index("fog_edge").unwrap();
        let mapper = Mapper::new(&compiled);
        let mut world = Civ3World { player: 1, width: 8, height: 8, tiles: vec![Civ3Tile { explored: 2, ..Default::default() }; 32], ..Default::default() };
        for wrap_y in [false, true] {
            world.wrap_y = wrap_y;
            let scene = mapper.scene(&world, &Civ3View::default(), (512, 256), 0);
            assert_eq!((scene.shape.cols, scene.shape.rows), (4, 8 + 2 * u32::from(!wrap_y)));
            for row in 0..scene.shape.rows {
                let col = if row & 1 == 0 { 3 } else { 0 };
                let vy = row as i32 - 1;
                let digit = if wrap_y || (0..8).contains(&vy) { 1 } else { 0 };
                let index = digit * 40;
                let value = compiled.value("fog_edge", &format!("Fog_Of_War_Images/{index}")).unwrap();
                for c in 0..4 {
                    assert_eq!(scene.layers[edge].values[(row * 4 + c) as usize], if c == col { value } else { 0 }, "row {row}, col {c}, wrap y {wrap_y}");
                }
                assert_eq!(scene.layers[edge].offsets.as_ref().unwrap()[(row * 4 + col) as usize], (if row & 1 == 0 { 128 } else { -128 }, 0));
            }
        }
        world.wrap_x = true;
        let wrapped = mapper.scene(&world, &Civ3View::default(), (512, 256), 0);
        assert!(wrapped.layers[edge].values.iter().all(|&value| value == 0), "wrapping grid cells already provide these vertices");
    }

    /// Compare the mapped grid with a complete fog-vertex sweep using
    /// logical edge visibility and the installed FogOfWar.pcx. Expected
    /// colours come from actual tile states, never native border pixels.
    #[test]
    fn edge_brightness_matches_a_complete_logical_fog_sweep_with_real_art() {
        let install = std::env::var("CIV3_INSTALL").unwrap_or_default();
        if !std::path::Path::new(&install).is_dir() {
            return eprintln!("no Civ III install, skipped");
        }
        let loader = civ3_assets::loader::Civ3Loader::new(civ3_assets::GameFiles::complete(&install));
        let compiled = fog_description().compile(&loader, 1024).unwrap();
        let edge = compiled.layer_index("fog_edge").unwrap();
        let mapper = Mapper::new(&compiled);
        let mut world = Civ3World { player: 1, width: 8, height: 10, ..Default::default() };
        world.tiles = (0..40).map(|i| {
            let state = (i / 4 + i % 4) % 3;
            Civ3Tile { explored: if state == 0 { 0 } else { 2 }, visibility: if state == 2 { 2 } else { 0 }, ..Default::default() }
        }).collect();
        for wrap_x in [false, true] {
            for wrap_y in [false, true] {
                world.wrap_x = wrap_x;
                world.wrap_y = wrap_y;
                let scene = mapper.scene(&world, &Civ3View::default(), (576, 352), 0);
                let actual = tile_viewer::scene_world(&compiled, &scene);
                let mut expected = compiled.world(scene.shape.cols, scene.shape.rows, wrap_x, wrap_y);
                // The native pass iterates every odd vertex in its draw
                // rectangle. Bounds checks apply to its four neighbours,
                // not to the vertex itself (0x4C5148..0x4C551A).
                for vy in -1..=world.height {
                    for vx in -1..=world.width {
                        if (vx + vy) & 1 == 0 { continue; }
                        let corners = [(vx, vy - 1), (vx - 1, vy), (vx + 1, vy), (vx, vy + 1)].map(|(x, y)| {
                            world.tile(x, y).map(|tile| if tile.visibility & 2 != 0 { 2 } else { i32::from(tile.explored & 2 != 0) })
                        });
                        let fallback = corners.into_iter().flatten().next().unwrap_or(0);
                        let opposite = [3, 2, 1, 0];
                        let index: i32 = (0..4).zip([1, 3, 9, 27]).map(|(k, weight)| corners[k].or(corners[opposite[k]]).unwrap_or(fallback) * weight).sum();
                        if index == 80 { continue; }
                        let mut sprite = PlacedSprite::new(compiled.set(&format!("Fog_Of_War_Images/{index}")).unwrap().0, vx * 64, (vy + 1) * 32);
                        sprite.blend = Blend::Scale { denominator: 16 };
                        expected.free.push(sprite);
                    }
                }
                let mut unfixed = actual.clone();
                for row in 0..scene.shape.rows {
                    for col in 0..scene.shape.cols {
                        unfixed.set(tile_render::LayerId(edge), col, row, 0);
                    }
                }
                for downscale in [1, 2, 4] {
                    for zoom in [(1, 1), (2, 1)] {
                        let camera = Camera { downscale, zoom, overhang: OVERHANG, ..Camera::new((576 / downscale, 352 / downscale)) };
                        let render = |map: &tile_render::TileWorld| tile_render::reference::render(map, &compiled.atlas, &camera, 0, [192, 160, 128, 255]);
                        let oracle = render(&expected);
                        let fixed = render(&actual);
                        assert_eq!(fixed.as_bytes(), oracle.as_bytes(), "wrap ({wrap_x}, {wrap_y}), downscale {downscale}, zoom {zoom:?}");
                        if !wrap_x {
                            assert_ne!(render(&unfixed).as_bytes(), oracle.as_bytes(), "the previous missing edge fog must reproduce the brightness error");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn real_fog_art_keeps_uniform_brightness_on_all_edge_half_tiles() {
        let install = std::env::var("CIV3_INSTALL").unwrap_or_default();
        if !std::path::Path::new(&install).is_dir() { return eprintln!("no Civ III install, skipped"); }
        let loader = civ3_assets::loader::Civ3Loader::new(civ3_assets::GameFiles::complete(&install));
        let compiled = fog_description().compile(&loader, 1024).unwrap();
        let mapper = Mapper::new(&compiled);
        let mut world = Civ3World { player: 1, width: 8, height: 10, tiles: vec![Civ3Tile::default(); 40], ..Default::default() };
        for (visibility, expected) in [(0, [107, 90, 74, 255]), (2, [198, 165, 132, 255])] {
            world.tiles.fill(Civ3Tile { explored: 2, visibility, ..Default::default() });
            for wrap_x in [false, true] {
                for wrap_y in [false, true] {
                    world.wrap_x = wrap_x;
                    world.wrap_y = wrap_y;
                    let scene = mapper.scene(&world, &Civ3View::default(), (576, 352), 0);
                    let map = tile_viewer::scene_world(&compiled, &scene);
                    for downscale in [1, 2, 4] {
                        let camera = Camera { downscale, overhang: OVERHANG, hidden_categories: viewer_settings::clean_map::ALL, ..Camera::new((576 / downscale, 352 / downscale)) };
                        let image = tile_render::reference::render(&map, &compiled.atlas, &camera, 0, [192, 160, 128, 255]);
                        for y in 0..10 {
                            for col in 0..4 {
                                let x = 2 * col + (y & 1);
                                for (dx, dy) in [(-48, 0), (48, 0), (0, -16), (0, 16)] {
                                    let (px, py) = ((64 * x + 64 + dx) as u32 / downscale, (32 * y + 32 + dy) as u32 / downscale);
                                    assert_eq!(image.get(px, py), expected, "tile ({x}, {y}), sample ({dx}, {dy}), wrap ({wrap_x}, {wrap_y}), downscale {downscale}, visible {visibility}");
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn real_inland_edge_art_has_no_invented_coast_but_actual_water_stays_blue() {
        let install = std::env::var("CIV3_INSTALL").unwrap_or_default();
        if !std::path::Path::new(&install).is_dir() { return eprintln!("no Civ III install, skipped"); }
        let loader = civ3_assets::loader::Civ3Loader::new(civ3_assets::GameFiles::complete(&install));
        let mut desc = render_desc::Description::parse(crate::assets::BUILTIN_DESC).unwrap();
        desc.images.retain(|name, _| name == "xdgc");
        desc.sheets.retain(|name, _| name == "terrain_xdgc");
        desc.layers.retain(|layer| layer.name == "terrain");
        desc.fonts.clear(); desc.palettes.clear(); desc.sets.clear();
        let compiled = desc.compile(&loader, 1024).unwrap();
        let mapper = Mapper::new(&compiled);
        let mut world = Civ3World { width: 8, height: 8, tiles: vec![Civ3Tile { square_type: rules::terrain::DESERT << 8, square_parts: 2 << 8, ..Default::default() }; 32], ..Default::default() };
        let at = world.index(0, 2);
        world.tiles[at].square_parts |= 6; // Only the nonexistent W corner is coast.
        let scene = mapper.scene(&world, &Civ3View::default(), (576, 288), 0);
        let mut map = tile_viewer::scene_world(&compiled, &scene);
        let terrain = compiled.layer_index("terrain").unwrap();
        let desert = compiled.value("terrain", "Std_Terrain_Images/162").unwrap();
        let false_coast = compiled.value("terrain", "Std_Terrain_Images/168").unwrap();
        assert_eq!(map.get(tile_render::LayerId(terrain), 0, 2), desert);
        let camera = Camera { overhang: OVERHANG, ..Camera::new((576, 288)) };
        let render = |map: &tile_render::TileWorld| tile_render::reference::render(map, &compiled.atlas, &camera, 0, [0, 0, 0, 255]);
        let blue_pixels = |image: &RgbaImage| image.as_bytes().chunks_exact(4).filter(|p| u16::from(p[2]) > u16::from(p[0]) + 8).count();
        assert_eq!(blue_pixels(&render(&map)), 0, "inland desert must stay land-coloured to its edge");
        map.set(tile_render::LayerId(terrain), 0, 2, false_coast);
        assert!(blue_pixels(&render(&map)) > 0, "the old stored outside-water corner reproduces the blue shoreline");
        world.wrap_x = true;
        let wrapped = mapper.scene(&world, &Civ3View::default(), (576, 288), 0);
        assert_eq!(wrapped.layers[terrain].values[at], false_coast, "a real neighbour across a seam keeps its coast");
        world.wrap_x = false;
        world.tiles.fill(Civ3Tile { square_type: rules::terrain::COAST << 8, square_parts: (2 << 8) | 80, ..Default::default() });
        let water = mapper.scene(&world, &Civ3View::default(), (576, 288), 0);
        assert!(blue_pixels(&render(&tile_viewer::scene_world(&compiled, &water))) > 0, "genuine water at the boundary stays water");
    }

    #[test]
    fn growth_affects_map_ignores_units_ui_fonts_and_catches_districts() {
        struct SolidOnly;
        impl render_desc::ImageLoader for SolidOnly {
            fn load(&self, _: &str, _: &toml::Table) -> Result<Vec<RgbaImage>, String> {
                Err("solid only".into())
            }
        }
        let base = "grid = { layout = 'orthogonal', step = [8, 8] }\n\
            [images.a]\nsource = 'solid:1,2,3,255:8x8'\n[sheets.a]\nimage = 'a'\ncell = [8, 8]\ngroup = 'A'\n";
        let (compiled, mut growing) = render_desc::Description::parse(base)
            .unwrap()
            .compile_growing(&SolidOnly, 256, false)
            .unwrap();
        let make_growth = |growing: &mut render_desc::Growing, group: &str, name: &str| {
            let add = format!(
                "[images.{name}]\nsource = 'solid:9,9,9,255:4x4'\n\
                 [sheets.{name}]\nimage = '{name}'\ncell = [4, 4]\ngroup = '{group}'\n"
            );
            growing.grow(&compiled, &add, &SolidOnly).unwrap()
        };
        for (i, group) in [
            "Screen@Art/Advisors/bg.pcx#0,0,10,10",
            "ScreenIndexed@Art/Territory.pcx",
            "Text@LucidaSans_12",
            "TextLine@LucidaSans_12",
            "UnitArt@Art/Units/Fighter/FighterDefault.flc",
            "UnitShadow@Art/Units/Fighter/FighterDefault.flc",
            "UnitSmoke@Art/Units/Fighter/FighterDefault.flc",
            "Flc@Art/Flics/leader.flc",
            "EffectArt@Art/Animations/fx.flc",
        ].into_iter().enumerate() {
            let g = make_growth(&mut growing, group, &format!("u{i}"));
            assert!(!growth_affects_map(&g), "{group} must not trigger map rebuild");
        }
        let district_g = make_growth(&mut growing, "District@Art/Districts/wall.pcx#0,0,64,64@0,0", "d0");
        assert!(growth_affects_map(&district_g), "district growth must trigger map rebuild");
        let terrain_g = make_growth(&mut growing, "Std_Terrain_Images", "t0");
        assert!(growth_affects_map(&terrain_g), "terrain growth must trigger map rebuild");
    }

    #[test]
    fn overlay_helpers_skip_game_view_on_worldless_top_level_scenes() {
        let top = |set: u32| scene::FreeSprite { set, screen: true, after_pass: u32::MAX, ..Default::default() };
        let under = |set: u32| scene::FreeSprite { set, screen: true, after_pass: 3, ..Default::default() };

        let mut scene = Scene::empty(WorldShape::default(), 0);
        scene.sprites.push(top(1));
        overlay_screen_sprites(&mut scene);
        assert!(scene.view(GAME_VIEW).is_none(), "overlay_screen_sprites must not create GAME_VIEW without under-pass sprites");
        let interface = scene.view(INTERFACE_VIEW).expect("INTERFACE_VIEW exists");
        assert!(interface.view.interface_only);
        assert_eq!(interface.overlay.len(), 1);

        overlay_menus(&mut scene, vec![top(2)]);
        assert!(scene.view(GAME_VIEW).is_none(), "overlay_menus must not create GAME_VIEW without under-pass sprites");
        let menu = scene.view(MENU_VIEW).expect("MENU_VIEW exists");
        assert!(menu.view.interface_only && menu.view.menu);
        assert_eq!(menu.overlay.len(), 1);

        let mut empty = Scene::empty(WorldShape::default(), 0);
        overlay_screen_sprites(&mut empty);
        overlay_menus(&mut empty, Vec::new());
        assert!(empty.view(GAME_VIEW).is_none());
        assert!(empty.view(MENU_VIEW).is_none());

        let mut with_under = Scene::empty(WorldShape::default(), 0);
        with_under.sprites.push(under(3));
        overlay_screen_sprites(&mut with_under);
        overlay_menus(&mut with_under, vec![under(4)]);
        assert_eq!(with_under.view(GAME_VIEW).expect("GAME_VIEW created for under-pass sprites").overlay.len(), 2);
    }

    #[test]
    fn incremental_map_and_dirty_diff_match_full_rebuild_across_mutations_and_busy_retries() {
        use crate::rules::overlay;
        use crate::world::Civ3City;

        struct SolidOnly;
        impl render_desc::ImageLoader for SolidOnly {
            fn load(&self, _: &str, _: &toml::Table) -> Result<Vec<RgbaImage>, String> {
                panic!("synthetic solid fixture")
            }
            fn palette(&self, _: &str, _: &toml::Table) -> Result<Vec<[u8; 4]>, String> {
                Ok(vec![[200, 40, 40, 255]; 256])
            }
        }
        // Build a compact multi-layer compiled description exercising vertex
        // layers (terrain, fog, fog_edge, rivers), tile layers (hills, mountain,
        // road, railroad, irrigation, borders, city, grid), and unit layers.
        let desc = r#"
            [grid]
            layout = "staggered"
            step = [64, 32]
            [palettes."ntp@0"]
            source = "solid:200,40,40,255:16x16"
            [palettes."ntp@1"]
            source = "solid:40,40,200,255:16x16"
            [images.t]
            source = "solid:80,160,60,255:81x9"
            [sheets.t]
            image = "t"
            cell = [1, 1]
            grid = [81, 9]
            group = "Std_Terrain_Images"
            [images.f]
            source = "solid:10,10,10,255:81x1"
            [sheets.f]
            image = "f"
            cell = [1, 1]
            grid = [81, 1]
            group = "Fog_Of_War_Images"
            [images.r]
            source = "solid:150,120,80,255:256x1"
            [sheets.r]
            image = "r"
            cell = [1, 1]
            grid = [256, 1]
            group = "Roads_Images"
            [images.rr]
            source = "solid:60,60,60,255:272x1"
            [sheets.rr]
            image = "rr"
            cell = [1, 1]
            grid = [272, 1]
            group = "Railroads_Images"
            [images.irr]
            source = "solid:40,180,90,255:16x1"
            [sheets.irr]
            image = "irr"
            cell = [1, 1]
            grid = [16, 1]
            group = "Irrigation_Images"
            [images.m]
            source = "solid:120,120,120,255:16x1"
            [sheets.m]
            image = "m"
            cell = [1, 1]
            grid = [16, 1]
            group = "Mountains_Images"
            [images.h]
            source = "solid:120,160,80,255:16x1"
            [sheets.h]
            image = "h"
            cell = [1, 1]
            grid = [16, 1]
            group = "Hills_Images"
            [images.b]
            source = "solid:255,255,255,255:8x1"
            [sheets.b]
            image = "b"
            cell = [1, 1]
            grid = [8, 1]
            group = "Territory_Images"
            [images.bs]
            source = "solid:20,20,20,255:8x1"
            [sheets.bs]
            image = "bs"
            cell = [1, 1]
            grid = [8, 1]
            group = "Territory_Shade"
            [images.c]
            source = "solid:220,200,140,255:12x1"
            [sheets.c]
            image = "c"
            cell = [1, 1]
            grid = [12, 1]
            group = "Cities@rAMER"
            [images.u]
            source = "solid:255,0,255,255:4x1"
            [sheets.u]
            image = "u"
            cell = [1, 1]
            grid = [4, 1]
            group = "UnitArt@test"
            [[layers]]
            name = "terrain"
            sets = ["Std_Terrain_Images/*"]
            [[layers]]
            name = "hills"
            sets = ["Hills_Images/*"]
            [[layers]]
            name = "mountain"
            sets = ["Mountains_Images/*"]
            [[layers]]
            name = "irrigation"
            sets = ["Irrigation_Images/*"]
            [[layers]]
            name = "border_nw_shade"
            sets = ["Territory_Shade/*"]
            [[layers]]
            name = "border_ne_shade"
            sets = ["Territory_Shade/*"]
            [[layers]]
            name = "border_sw_shade"
            sets = ["Territory_Shade/*"]
            [[layers]]
            name = "border_se_shade"
            sets = ["Territory_Shade/*"]
            [[layers]]
            name = "border_nw"
            sets = ["Territory_Images/*"]
            [[layers]]
            name = "border_ne"
            sets = ["Territory_Images/*"]
            [[layers]]
            name = "border_sw"
            sets = ["Territory_Images/*"]
            [[layers]]
            name = "border_se"
            sets = ["Territory_Images/*"]
            [[layers]]
            name = "road"
            sets = ["Roads_Images/*"]
            [[layers]]
            name = "railroad"
            sets = ["Railroads_Images/*"]
            [[layers]]
            name = "city"
            sets = ["Cities@rAMER/*"]
            [[layers]]
            name = "unit_body"
            per_cell_phase = true
            per_cell_offset = true
            sets = ["UnitArt@test/*"]
            [[layers]]
            name = "fog"
            sets = ["Fog_Of_War_Images/*"]
            [[layers]]
            name = "fog_edge"
            per_cell_offset = true
            sets = ["Fog_Of_War_Images/*"]
        "#;
        let compiled = render_desc::Description::parse(desc).unwrap().compile(&SolidOnly, 512).unwrap();
        let mapper = Mapper::new(&compiled);
        let unit_layer = compiled.layer_index("unit_body").unwrap();
        let unit_val = compiled.value("unit_body", "UnitArt@test/0").unwrap();
        let view = Civ3View::default();

        for (wrap_x, wrap_y) in [(false, false), (true, false), (true, true)] {
            let mut world = Civ3World {
                player: 1,
                width: 8,
                height: 8,
                wrap_x,
                wrap_y,
                eras: vec![0; 4],
                color_tables: vec![0, 1, 0, 1],
                capitals: vec![-1; 4],
                races: vec![0; 4],
                culture_groups: vec![0; 4],
                max_town: 6,
                max_city: 12,
                governments: vec![0; 4],
                tiles: vec![
                    Civ3Tile {
                        square_type: (rules::terrain::GRASSLAND << 12) | (rules::terrain::GRASSLAND << 8),
                        square_parts: (2 << 8) | 40,
                        explored: 2,
                        visibility: 2,
                        owner: -1,
                        city: -1,
                        ..Default::default()
                    };
                    32
                ],
                ..Default::default()
            };

            let mut inc = IncrementalMap::new();
            let mut viewer_scene = Scene::default();
            let mut sent_scene = Scene::default();

            let apply_and_verify = |inc: &mut IncrementalMap,
                                    world: &Civ3World,
                                    unit_pos: Option<(u32, u32)>,
                                    busy: bool,
                                    viewer_scene: &mut Scene,
                                    sent_scene: &mut Scene| {
                inc.sync(world, &view, 1, &mapper);
                let s = inc.begin_frame(world, &view, (0, 0), 0);
                if let Some((uc, ur)) = unit_pos {
                    s.set(unit_layer, uc, ur, unit_val);
                    s.set_phase(unit_layer, uc, ur, 3);
                    s.set_offset(unit_layer, uc, ur, (4, -2));
                    s.motions.push(scene::Motion {
                        key: 1,
                        sprites: (0, 0),
                        cells: vec![(unit_layer as u32, uc, ur)],
                        anchor: (64, 32),
                    });
                }
                inc.record_unit_cells();

                // Reference full rebuild.
                let mut expected = mapper.scene(world, &view, (0, 0), 0);
                if let Some((uc, ur)) = unit_pos {
                    expected.set(unit_layer, uc, ur, unit_val);
                    expected.set_phase(unit_layer, uc, ur, 3);
                    expected.set_offset(unit_layer, uc, ur, (4, -2));
                    expected.motions.push(scene::Motion {
                        key: 1,
                        sprites: (0, 0),
                        cells: vec![(unit_layer as u32, uc, ur)],
                        anchor: (64, 32),
                    });
                }
                assert_eq!(inc.scene().layers, expected.layers, "layers mismatch (wrap {wrap_x},{wrap_y})");
                assert_eq!(inc.scene().slots, expected.slots, "slots mismatch (wrap {wrap_x},{wrap_y})");
                assert_eq!(inc.scene().bindings, expected.bindings, "bindings mismatch (wrap {wrap_x},{wrap_y})");

                if !busy {
                    let (work, dirty) = inc.publish_parts();
                    let updates = match dirty {
                        Some(cells) => crate::presenter::updates_since_dirty(work, sent_scene, cells),
                        None => work.updates_since(sent_scene),
                    };
                    for u in updates {
                        viewer_scene.apply(u);
                    }
                    *sent_scene = work.clone();
                    inc.mark_published();
                    assert_eq!(viewer_scene.layers, expected.layers, "viewer incremental apply mismatch (wrap {wrap_x},{wrap_y})");
                    assert_eq!(viewer_scene.slots, expected.slots);
                    assert_eq!(viewer_scene.bindings, expected.bindings);
                }
            };

            // Round 1: initial publish with a unit at (1, 2).
            apply_and_verify(&mut inc, &world, Some((1, 2)), false, &mut viewer_scene, &mut sent_scene);

            // Round 2: mutate interior tile (2, 2) terrain + road + irrigation + border + move unit to (2, 2).
            let i22 = world.index(2, 2);
            world.tiles[i22].square_type = (rules::terrain::HILLS << 12) | (rules::terrain::GRASSLAND << 8);
            world.tiles[i22].overlays |= overlay::ROAD | overlay::IRRIGATION;
            world.tiles[i22].visible_overlays[1] |= (overlay::ROAD | overlay::IRRIGATION) as u8;
            world.tiles[i22].owner = 1;
            apply_and_verify(&mut inc, &world, Some((2, 2)), false, &mut viewer_scene, &mut sent_scene);

            // Round 3 (BUSY — renderer rejects publish): mutate edge tile (0, 0) fog + bottom edge tile (7, 7) railroad + move unit to (0, 0).
            let i00 = world.index(0, 0);
            world.tiles[i00].visibility = 0;
            let i77 = world.index(7, 7);
            world.tiles[i77].overlays |= overlay::ROAD | overlay::RAILROAD;
            world.tiles[i77].visible_overlays[1] |= (overlay::ROAD | overlay::RAILROAD) as u8;
            apply_and_verify(&mut inc, &world, Some((0, 0)), true, &mut viewer_scene, &mut sent_scene);

            // Round 4 (succeeds after busy): found city at (4, 4), open focus_city, remove unit -> must ship Round 3 + Round 4 deltas cleanly!
            let i44 = world.index(4, 4);
            world.tiles[i44].city = 0;
            world.tiles[i44].owner = 1;
            world.cities.push(Civ3City { id: 0, x: 4, y: 4, civ: 1, size: 3, ..Default::default() });
            world.focus_city = Some(0);
            apply_and_verify(&mut inc, &world, None, false, &mut viewer_scene, &mut sent_scene);

            // Round 5: close focus_city, change tile to unexplored mountain.
            world.focus_city = None;
            world.tiles[i22].square_type = (rules::terrain::MOUNTAINS << 12) | (rules::terrain::GRASSLAND << 8);
            world.tiles[i22].explored = 0;
            world.tiles[i22].visibility = 0;
            apply_and_verify(&mut inc, &world, Some((3, 5)), false, &mut viewer_scene, &mut sent_scene);
        }
    }
}

/// Whether `g` introduces any sprite that `Mapper` / map cell generation can
/// reference (terrain, cities, districts, etc.). Unit, effect, UI, and font
/// growths only populate free sprites and overlays, so they must not rebuild
/// `Mapper` or invalidate `cells_memo`.
pub fn growth_affects_map(g: &render_desc::Growth) -> bool {
    const NON_MAP_PREFIXES: &[&str] = &[
        "Screen",
        "Fill@",
        "Dynamic@",
        "Text@",
        "TextLine@",
        "UnitArt@",
        "UnitShadow@",
        "UnitSmoke@",
        "UnitAnim@",
        "UnitShadowAnim@",
        "UnitSmokeAnim@",
        "UnitRing@",
        "UnitHud_",
        "Flc@",
        "EffectArt@",
        "EffectSmoke@",
        "EffectShadow@",
        "CitySite@",
        "Viewer@",
    ];
    g.sprite_names.iter().any(|name| {
        !name.is_empty() && !NON_MAP_PREFIXES.iter().any(|prefix| name.starts_with(prefix))
    })
}
