//! Mirroring the game's user interface (docs §16), independent of where the
//! events come from (hooks in the game, or a trace).
//!
//! The game draws its UI into retained canvases, one per form or control,
//! and composes them onto the screen when it paints. We follow that: every
//! drawing event lands in its canvas' display list, and a paint turns the
//! composed canvases into screen draws, each an image region of a game file
//! (or a fill, or text) at a screen position, clipped. Canvases whose
//! content we render ourselves (the map) are left out.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::text::TextRun;

mod display_list;
mod file_state;
pub use file_state::{FileSample, FileState};
pub use menu::screen::PaletteFrom as PaletteInput;
use display_list::DisplayList;

/// Where a sprite's pixels come from.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Source {
    /// A region of an image file (path as the game opened it), blended
    /// through `mask` if it has one.
    /// `palette`: an image file whose palette replaces the image's own (a
    /// colour table the game drew it through).
    File { retained: Option<FileState>, path: String, rect: [i32; 4], mask: Option<Mask>, palette: Option<menu::screen::PaletteFrom>, opacity: u8 },
    /// A region of another surface (a canvas or temporary image).
    Surface { image: u32, rect: [i32; 4] },
    /// A region of an image file whose palette indices the blit that drew
    /// it treats as `indices` says (a shadow darkening what is below it,
    /// the colours of a colour-table blit).
    Indexed { retained: Option<FileState>, path: String, rect: [i32; 4], palette: Option<menu::screen::PaletteFrom>, indices: menu::screen::Indices },
}

/// An alpha mask: a file whose palette indices are inverted weights, and
/// the pixel of it that goes with the image region's top-left.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Mask {
    pub retained: Option<FileState>,
    pub premultiplied: bool,
    pub path: String,
    pub at: (i32, i32),
}

/// One drawing event (game addresses identify images, sprites and forms).
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// `image` now holds the file at `path`, `size` pixels.
    Loaded { image: u32, path: String, size: (i32, i32) },
    /// `image` lost its pixels.
    Cleared { image: u32 },
    /// `image` (e.g. a canvas) is `size` pixels.
    Size { image: u32, size: (i32, i32) },
    /// `sprite` was cut from `image`: its stored pixels are `rect` (x, y,
    /// w, h) of it.
    Sliced { sprite: u32, image: u32, rect: [i32; 4] },
    /// `sprite` is a copy of `source`.
    Copied { sprite: u32, source: u32 },
    /// `sprite` lost its pixels.
    Reset { sprite: u32 },
    /// `sprite` blended onto `canvas` at (x, y) through the alpha sprite
    /// `mask` (button faces, the HUD frame).
    MaskedBlit { sprite: u32, mask: u32, background: u32, canvas: u32, x: i32, y: i32, clip: Option<[i32; 4]> },
    /// `sprite`'s pixels drawn with their top-left at (x, y) of `canvas`,
    /// colour 255 transparent.
    /// `palette`: see [`Source::File`].
    Blit { sprite: u32, canvas: u32, x: i32, y: i32, clip: Option<[i32; 4]>, palette: Option<menu::screen::PaletteFrom> },
    /// A colour-keyed file sprite resized to `size` pixels. The destination
    /// (x, y) and size describe the sprite's cropped pixels, after the
    /// native wrapper applies its scale and anchor. Clipping happens after
    /// resizing, so a partial copy keeps the same sampled source pixels.
    /// `sample_step` is the native 16.16 source increment for each axis;
    /// destination pixel i samples source pixel floor(i * step / 65536).
    ResizedBlit { sprite: u32, canvas: u32, x: i32, y: i32, size: (i32, i32), sample_step: [u32; 2], clip: Option<[i32; 4]>, palette: Option<menu::screen::PaletteFrom>, indices: Option<menu::screen::Indices> },
    /// A file sprite's pixels drawn with their top-left at (x, y) of
    /// `canvas`, its palette indices as `indices` says (see
    /// [`Source::Indexed`]).
    IndexedBlit { sprite: u32, canvas: u32, x: i32, y: i32, clip: Option<[i32; 4]>, palette: Option<menu::screen::PaletteFrom>, indices: menu::screen::Indices },
    /// A colour-keyed file sprite drawn with a uniform opacity (0..255).
    OpacityBlit { sprite: u32, canvas: u32, x: i32, y: i32, clip: Option<[i32; 4]>, palette: Option<menu::screen::PaletteFrom>, opacity: u8 },
    /// Region `src` (x, y, w, h) of image `from` copied to (x, y) of
    /// `canvas`; `keyed`: colour 255 transparent.
    Copy { from: u32, src: [i32; 4], canvas: u32, x: i32, y: i32, keyed: bool },
    /// C3X's selected mill resources, on the improvement row's canvas,
    /// after its building sprite and before subsequent row decorations.
    MillIcons { canvas: u32, path: String, resources: Vec<(i32, i32)>, at: (i32, i32), clip: [i32; 4], transparent: Vec<u8> },
    /// `rect` (x, y, w, h) of `canvas` filled (`rgb`).
    /// `alpha`: 255 opaque, else a translucent shade (50 % = 128).
    Fill { canvas: u32, rect: [i32; 4], rgb: [u8; 3], alpha: u8, clip: Option<[i32; 4]> },
    /// Text on `canvas` (its position canvas-relative).
    Text { canvas: u32, run: TextRun },
    /// Native text with the per-draw canvas clip, including an empty clip.
    TextClipped { canvas: u32, run: TextRun, clip: [i32; 4] },
    /// `flic` (an FLC animation) was loaded from `path`.
    FlcLoaded { flic: u32, path: String },
    /// Native scaled FLC bitmap, with frame identity and full source extent.
    ResizedFlcBlit { flic: u32, chunk: u32, canvas: u32, x: i32, y: i32, source_size: (i32, i32), size: (i32, i32), sample_step: [u32; 2], clip: Option<[i32; 4]>, palette: Option<menu::screen::PaletteFrom>, indices: menu::screen::Indices },
    /// Frame `chunk` of animation `flic` drawn with its frame's top-left at
    /// (x, y) of `canvas` (unit pictures in panels).
    /// `plain`: in the file's own colours, no shadow (leader heads), else
    /// a unit picture. `size`: full frame `(w, h)` when known (`None` in
    /// legacy traces).
    FlcBlit { flic: u32, chunk: u32, canvas: u32, x: i32, y: i32, clip: Option<[i32; 4]>, size: Option<(i32, i32)>, plain: bool },
    /// A paint starts: the forms that follow are composed bottom to top.
    PaintBegin,
    /// A form's canvas put on the screen with its (0, 0) at `origin`, clipped
    /// to `clip` (left, top, right, bottom).
    Composite { canvas: u32, vtable: u32, origin: (i32, i32), size: (i32, i32), clip: [i32; 4], keyed: bool },
    /// The composition of that form is done (what it drew onto the screen
    /// meanwhile is the form itself).
    CompositeEnd,
    /// The paint is complete.
    PaintEnd,
    /// A present starts: what it draws onto the back buffer (the tooltip;
    /// the game's mouse cursor too, which the tracer leaves out) lies over
    /// everything composed and is drawn anew by every present (`present`,
    /// 0x606680; docs §16.5).
    PresentBegin,
    /// The back buffer's `rect` (left, top, right, bottom; all of it if
    /// none) copied to the window: from now on the screen shows it there.
    Present { rect: Option<[i32; 4]> },
}

/// What a canvas shows: drawing operations, oldest first.
#[derive(Clone, Debug, PartialEq)]
enum Op {
    Unknown { rect: [i32; 4] },
    KeyClear { rect: [i32; 4] },
    /// An image region at (x, y); `keyed`: colour 255 transparent.
    Image { source: Source, x: i32, y: i32, keyed: bool },
    /// Keep the whole resized image and restrict its destination clip.
    /// Cropping the source before resizing would change its sample phase.
    ResizedImage { source: Source, x: i32, y: i32, size: (i32, i32), sample_step: [u32; 2], keyed: bool, clip: [i32; 4] },
    Fill { rect: [i32; 4], rgb: [u8; 3], alpha: u8 },
    Text(TextRun, [i32; 4]),
    /// Frame `chunk` of the FLC animation at `path`, its top-left at (x, y).
    Flc { path: String, chunk: u32, x: i32, y: i32, clip: Option<[i32; 4]>, size: Option<(i32, i32)>, plain: bool },
}

/// One thing on the screen.
#[derive(Clone, Debug, PartialEq)]
pub enum ScreenDraw {
    /// Region `rect` (x, y, w, h) of an image file at (x, y).
    Image { retained: Option<FileState>, path: String, rect: [i32; 4], x: i32, y: i32, keyed: bool, clip: [i32; 4], mask: Option<Mask>, palette: Option<menu::screen::PaletteFrom>, opacity: u8 },
    /// Region `rect` (x, y, w, h) of an image file at (x, y), its palette
    /// indices drawn as `indices` says (see [`Source::Indexed`]).
    Indexed { retained: Option<FileState>, path: String, rect: [i32; 4], x: i32, y: i32, clip: [i32; 4], palette: Option<menu::screen::PaletteFrom>, indices: menu::screen::Indices },
    /// Region `rect` of a file resized to `size`, then clipped on screen.
    ResizedImage { retained: Option<FileState>, path: String, rect: [i32; 4], x: i32, y: i32, size: (i32, i32), sample_step: [u32; 2], keyed: bool, clip: [i32; 4], mask: Option<Mask>, palette: Option<menu::screen::PaletteFrom>, opacity: u8 },
    Fill { rect: [i32; 4], rgb: [u8; 3], alpha: u8, clip: [i32; 4] },
    Text { run: TextRun, clip: [i32; 4] },
    /// Frame `chunk` of the FLC animation at `path`, its top-left at (x, y).
    Flc { path: String, chunk: u32, x: i32, y: i32, clip: [i32; 4], size: Option<(i32, i32)>, plain: bool },
    /// Region `rect` (x, y, w, h) of a surface the game generates itself
    /// (e.g. the minimap), at (x, y).
    Surface { image: u32, rect: [i32; 4], x: i32, y: i32, clip: [i32; 4], size: (i32, i32) },
}

/// What a canvas shows at a pixel ([`UiModel::shown_at`]).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Shown {
    /// A colour (the colour key [`KEY_RGB`] where the canvas is see-through).
    Rgb([u8; 3]),
    /// A file whose pixels are not known yet.
    Unknown,
    /// Nothing drawn there: on a colour-keyed canvas, see-through (the
    /// model drops what a fill of the key clears).
    Nothing,
    /// A canvas the model has no list of.
    NotMirrored,
}

/// A composed screen.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Frame {
    pub draws: Vec<ScreenDraw>,
    /// The forms composed, bottom to top: vtable, canvas, origin, size
    /// (mirrored or not; for finding out what is what).
    pub forms: Vec<(u32, u32, (i32, i32), (i32, i32))>,
    /// Per composed form: its canvas and the range of `draws` it made.
    pub form_draws: Vec<(u32, std::ops::Range<usize>)>,
    /// The draws of underlays (the map canvas: drawn under the fog of war).
    pub underlay_draws: Vec<std::ops::Range<usize>>,
    /// The draws a present made over everything ([`Layer::Overlay`]: the
    /// tooltip), the last ones (empty: none).
    pub overlay_draws: std::ops::Range<usize>,
}

/// The game's colour key as 8-bit RGB (0x7C1F).
pub const KEY_RGB: [u8; 3] = [255, 0, 255];

/// Longest display list a canvas keeps (older operations are dropped).
const MAX_OPS: usize = 8192;
/// How deep copies between canvases are followed.
const MAX_DEPTH: u32 = 8;


/// What a form's canvas showed when it was put on the back buffer: each
/// operation with what it resolves to.
type Snapshot = Arc<Vec<(Op, Vec<Op>)>>;

/// The whole screen, as a clip rectangle.
const ALL: [i32; 4] = [i32::MIN, i32::MIN, i32::MAX, i32::MAX];
/// Most pieces a layer of the shown screen is kept in (beyond, it shows
/// what the back buffer has).
const MAX_PIECES: usize = 16;

/// One layer of the composed screen.
#[derive(Clone, Debug, PartialEq)]
enum Layer {
    /// A form's canvas put on the screen with its (0, 0) at `origin`.
    Form { canvas: u32, vtable: u32, origin: (i32, i32), size: (i32, i32), clip: [i32; 4], keyed: bool },
    /// Drawn straight onto the screen during a paint (the frames of
    /// framed forms, e.g. a popup's border).
    Screen(Vec<Op>),
    /// What a present drew onto the screen over everything (the tooltip):
    /// always the top layer.
    Overlay(Vec<Op>),
}

/// Part of a layer as the window shows it: the layer as it was presented,
/// within `region` (left, top, right, bottom) of the screen.
#[derive(Clone, Debug)]
struct Piece {
    layer: Layer,
    /// A form's content (none for a screen layer, or a form never composed).
    ops: Option<Snapshot>,
    region: [i32; 4],
}

impl Piece {
    /// Whether `self` shows the same as `other` (outside the region).
    fn same(&self, other: &Piece) -> bool {
        let ops = match (&self.ops, &other.ops) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (a, b) => a.is_none() && b.is_none(),
        };
        ops && self.layer == other.layer
    }

    /// Where the layer can show (left, top, right, bottom); the whole screen
    /// for one drawn straight onto it.
    fn extent(&self) -> [i32; 4] {
        match self.layer {
            Layer::Form { origin, size, clip, .. } => intersect(clip, [origin.0, origin.1, origin.0 + size.0, origin.1 + size.1]),
            Layer::Screen(_) | Layer::Overlay(_) => ALL,
        }
    }
}
/// Copy-on-write map with an unshared mutable overlay on top of an `Arc`
/// committed snapshot chain.
///
/// The live `UiModel` mutates only its owned `overlay`, so `UiModel::apply`
/// never triggers `Arc::make_mut` full-`HashMap` clones after `snapshot()`.
/// `commit()` (invoked on `Present`) moves `overlay` directly into a shared
/// `Arc` delta layer without copying the base map, squashing small delta chains
/// onto the same base `Arc` and compacting only once deltas reach half the map.
#[derive(Clone)]
struct SnapshotMap<K: Eq + std::hash::Hash + Copy, V: Clone> {
    base: Arc<SnapNode<K, V>>,
    overlay: HashMap<K, Option<V>>,
    len: usize,
}

enum SnapNode<K: Eq + std::hash::Hash + Copy, V: Clone> {
    Empty,
    Base(HashMap<K, V>),
    Delta {
        parent: Arc<SnapNode<K, V>>,
        changes: HashMap<K, Option<V>>,
        depth: usize,
        delta_len: usize,
        base_len: usize,
    },
}

impl<K: Eq + std::hash::Hash + Copy, V: Clone> SnapNode<K, V> {
    fn get(&self, key: &K) -> Option<&V> {
        let mut cur = self;
        loop {
            match cur {
                Self::Empty => return None,
                Self::Base(map) => return map.get(key),
                Self::Delta { parent, changes, .. } => {
                    if let Some(entry) = changes.get(key) {
                        return entry.as_ref();
                    }
                    cur = parent;
                }
            }
        }
    }

    fn contains_key(&self, key: &K) -> bool {
        self.get(key).is_some()
    }

    fn depth(&self) -> usize {
        match self {
            Self::Empty | Self::Base(_) => 0,
            Self::Delta { depth, .. } => *depth,
        }
    }

    fn delta_len(&self) -> usize {
        match self {
            Self::Empty | Self::Base(_) => 0,
            Self::Delta { delta_len, .. } => *delta_len,
        }
    }

    fn base_len(&self) -> usize {
        match self {
            Self::Empty => 0,
            Self::Base(map) => map.len(),
            Self::Delta { base_len, .. } => *base_len,
        }
    }

    #[cfg(test)]
    fn root_base_ptr(&self) -> *const Self {
        let mut cur = self;
        while let Self::Delta { parent, .. } = cur {
            cur = parent;
        }
        cur as *const Self
    }
}

impl<K: Eq + std::hash::Hash + Copy, V: Clone> Default for SnapshotMap<K, V> {
    fn default() -> Self {
        Self { base: Arc::new(SnapNode::Empty), overlay: HashMap::new(), len: 0 }
    }
}

impl<K: Eq + std::hash::Hash + Copy, V: Clone> SnapshotMap<K, V> {
    fn len(&self) -> usize {
        self.len
    }

    fn get(&self, key: &K) -> Option<&V> {
        if let Some(entry) = self.overlay.get(key) {
            return entry.as_ref();
        }
        self.base.get(key)
    }

    fn contains_key(&self, key: &K) -> bool {
        self.get(key).is_some()
    }

    fn insert(&mut self, key: K, value: V)
    where
        V: PartialEq,
    {
        if self.get(&key) == Some(&value) {
            return;
        }
        let existed = self.contains_key(&key);
        self.overlay.insert(key, Some(value));
        if !existed {
            self.len += 1;
        }
    }

    fn remove(&mut self, key: &K) {
        let in_base = self.base.contains_key(key);
        let was_present = match self.overlay.get(key) {
            Some(Some(_)) => true,
            Some(None) => false,
            None => in_base,
        };
        if !was_present {
            return;
        }
        if in_base {
            self.overlay.insert(*key, None);
        } else {
            self.overlay.remove(key);
        }
        self.len -= 1;
    }

    fn commit(&mut self) {
        const MAX_DEPTH: usize = 16;
        if self.overlay.is_empty() {
            return;
        }
        let changes = std::mem::take(&mut self.overlay);
        if matches!(&*self.base, SnapNode::Empty) {
            let mut map = HashMap::with_capacity(changes.len());
            for (k, v) in changes {
                if let Some(v) = v {
                    map.insert(k, v);
                }
            }
            self.base = Arc::new(SnapNode::Base(map));
            return;
        }
        let new_depth = self.base.depth() + 1;
        let new_delta_len = self.base.delta_len() + changes.len();
        let base_len = self.base.base_len();
        if new_depth <= MAX_DEPTH && new_delta_len <= (base_len / 2).max(256) {
            self.base = Arc::new(SnapNode::Delta {
                parent: self.base.clone(),
                changes,
                depth: new_depth,
                delta_len: new_delta_len,
                base_len,
            });
            return;
        }
        let mut chain: Vec<&HashMap<K, Option<V>>> = Vec::with_capacity(new_depth);
        let mut root = &self.base;
        while let SnapNode::Delta { parent, changes: c, .. } = &**root {
            chain.push(c);
            root = parent;
        }
        let mut merged = HashMap::with_capacity(new_delta_len);
        for layer in chain.into_iter().rev() {
            for (&k, v) in layer {
                merged.insert(k, v.clone());
            }
        }
        for (k, v) in changes {
            merged.insert(k, v);
        }
        if merged.len() <= (base_len / 2).max(256) {
            let delta_len = merged.len();
            self.base = Arc::new(SnapNode::Delta {
                parent: root.clone(),
                changes: merged,
                depth: 1,
                delta_len,
                base_len,
            });
        } else {
            let mut flat = match &**root {
                SnapNode::Base(map) => map.clone(),
                _ => HashMap::new(),
            };
            for (k, v) in merged {
                match v {
                    Some(v) => {
                        flat.insert(k, v);
                    }
                    None => {
                        flat.remove(&k);
                    }
                }
            }
            self.base = Arc::new(SnapNode::Base(flat));
        }
    }

    #[cfg(test)]
    fn base_ptr(&self) -> *const SnapNode<K, V> {
        Arc::as_ptr(&self.base)
    }

    #[cfg(test)]
    fn root_base_ptr(&self) -> *const SnapNode<K, V> {
        self.base.root_base_ptr()
    }
}

impl<K: Eq + std::hash::Hash + Copy, V: Clone> std::ops::Index<&K> for SnapshotMap<K, V> {
    type Output = V;

    fn index(&self, key: &K) -> &Self::Output {
        self.get(key).expect("key not found in SnapshotMap")
    }
}

/// The mirrored UI state.
#[derive(Default)]
pub struct UiModel {
    /// Files of loaded images.
    files: HashMap<u32, String>,
    file_states: HashMap<u32, FileState>,
    /// Files of loaded FLC animations.
    flcs: HashMap<u32, String>,
    /// Sizes of images and canvases (unshared overlay over committed `Arc` snapshots).
    sizes: SnapshotMap<u32, (i32, i32)>,
    /// Where sprites come from (unshared overlay over committed `Arc` snapshots).
    sprites: SnapshotMap<u32, Source>,
    /// Display lists of canvases (and every other drawn-into image).
    canvases: HashMap<u32, DisplayList>,
    /// What each form's canvas showed when the game last put it on the
    /// screen (each operation with what it resolves to): the frame is made
    /// of these, never of a canvas the game is still painting.
    presented: HashMap<u32, Snapshot>,
    /// Per snapshot in `presented` of a list copying no other surface: the
    /// revision of the list it was taken of.
    presented_from: HashMap<u32, u64>,
    /// What the screen is composed of, bottom to top, as the last paint
    /// composed it (forms later composed on their own update their place).
    order: Vec<Layer>,
    /// What the window shows, per layer of the back buffer as last
    /// presented (bottom to top): the game puts a form on the back buffer
    /// whole, but copies only a rectangle of it to the window, so a form it
    /// composes while redrawing it (e.g. the cultural advisor around its
    /// graph) shows there only in that rectangle, and the rest of the window
    /// keeps what was presented before. `None` until the first present: the
    /// back buffer is what shows then.
    shown: Option<Vec<Vec<Piece>>>,
    /// The paint in progress.
    pending: Option<Vec<Layer>>,
    /// What the last present drew over everything (see [`Layer::Overlay`]).
    overlay: Vec<Op>,
    /// Inside a present: what it has drawn so far.
    presenting: Option<Vec<Op>>,
    /// Inside a form's composition.
    compositing: bool,
    /// Form classes (vtables) whose canvases we render ourselves.
    skip: Vec<u32>,
    /// Canvases left out of every paint.
    skip_canvases: Vec<u32>,
    /// The back buffer: drawing into it during a paint lands on the screen
    /// directly (frames, the tooltip, the mouse cursor).
    screen: u32,
    /// Whether `skip_canvases` are left out now.
    skipping: bool,
    /// Canvases under the interface whose own content we render (the map):
    /// while skipping, mirrored without full-canvas fills.
    underlays: Vec<u32>,
    /// File images on those canvases owned by our renderer, in every mode
    /// and through copies. Names contain one of these lowercase strings.
    underlay_art: Vec<String>,
    /// Surfaces the game fills itself (pixel by pixel): not followed,
    /// passed on as [`ScreenDraw::Surface`].
    generated: Vec<u32>,
    /// Canvases cleared to the colour key as a whole (nothing opaque has
    /// covered them since): text drawn on them where nothing is drawn yet
    /// has the key as its backdrop ([`TextRun::backdrop`]).
    keyed_clear: Vec<u32>,
    /// Writers with no semantic representation. Their pixels cannot be
    /// answered by pretending the retained display list is complete.
    unanswered: HashSet<u32>,
    unanswered_sprites: HashSet<u32>,
    /// Whether text gets backdrops (Windows blends text edges with what is
    /// under them; Wine's GDI draws the game's text without smoothing).
    text_backdrops: bool,
    /// Whether a region (x, y, w, h) of an image file has no transparent
    /// pixels (`None`: not known yet), for [`Self::compact`]: a colour-keyed
    /// picture of such a region hides what it is drawn over.
    opaque_files: Option<OpaqueFiles>,
    /// Per canvas, how long its display list was after it was last
    /// compacted (see [`Self::compact`]).
    compacted: HashMap<u32, usize>,
    /// See [`Self::shown_revision`].
    shown_revision: u64,
}

/// See [`UiModel::with_opaque_files`].
pub type OpaqueFiles = Arc<dyn Fn(&str, [i32; 4]) -> Option<bool> + Send + Sync>;

/// A display list is compacted when it has grown to twice its length after
/// the last compaction, and to at least this many operations.
const COMPACT_MIN: usize = 64;
/// Most opaque rectangles one compaction tests coverage against (beyond,
/// older operations are kept), and most pieces a covered rectangle is cut
/// into before it counts as shown.
const MAX_COVER: usize = 512;
const MAX_FRAGMENTS: usize = 64;
/// Most rectangles the tile under one image is cut into (see
/// [`UiModel::tile_under`]); past it the copy is refused.
const MAX_TILE_RUNS: usize = 256;

impl UiModel {
    /// `skip_vtables`: forms not mirrored (e.g. the map); `skip_canvases`:
    /// canvases not mirrored.
    pub fn new(skip_vtables: Vec<u32>, skip_canvases: Vec<u32>) -> Self {
        Self { skip: skip_vtables, skip_canvases, skipping: true, ..Default::default() }
    }

    pub fn loaded_pixels(&mut self,image:u32,pixels:Arc<crate::selection::FilePixels>) {
        self.file_states.insert(image,FileState::new(pixels));
    }
    pub fn replace_indices(&mut self,image:u32,rect:[i32;4],from:u8,to:u8)->bool {
        let Some(state)=self.file_states.get_mut(&image) else {return false};
        *state=state.replaced(menu::screen::IndexChange {rect,from,to});
        true
    }

    /// Image +38 onto a 16-bit canvas: the pixels of the window whose colour
    /// is the source table's entry `key` become the source's (the frame
    /// painter's texture under its pieces, 0x5FCD40). Rewritten once, here,
    /// as plain records the viewer draws and the hit query reads: each
    /// opaque record of exactly that colour becomes the tile over its area.
    /// Records whose colours may or may not equal it are refused.
    /// `palette`: the source image's own colour table, which the copy uses.
    pub fn tile_under(&mut self,from:u32,src:[i32;4],canvas:u32,dst:[i32;4],key:u8,palette:Option<&[[u8;3];256]>)->Result<(),&'static str> {
        let (path,state,src)=match (self.files.get(&from),self.file_states.get(&from)) {
            (Some(path),Some(state))=>(path.clone(),state.clone(),src),
            (Some(_),None)=>return Err("file source without retained pixels"),
            (None,_)=>self.surface_file(from,src)?,
        };
        // The copy maps indices through the source image's table; a file
        // region answers only while that table is the file's own.
        if palette.is_some_and(|p|(0..256).any(|i|state.palette_color(i as u8)!=p[i])) {return Err("source table differs from its file");}
        let [x,y,w,h]=dst;
        if w<=0 || h<=0 {return Ok(());}
        let replaced=state.palette_color(key).map(|c|c>>3);
        let window=[x,y,x+w,y+h];
        let inside=self.canvases.get(&canvas).into_iter().flat_map(|ops|ops.iter()).flat_map(|op|self.resolve(op,0)).filter_map(|op|crop_move(op,window,(0,0),false)).collect::<Vec<_>>();
        // The viewer's unwritten canvas is transparent. Native allocation
        // contents are not a source, including a padded fill's unwritten tail.
        if self.unanswered.contains(&canvas) || self.files.contains_key(&canvas) || self.generated.contains(&canvas) {
            return Err("target has an unsupported external source");
        }
        // The tile over `rect` (x, y, w, h), inside the window.
        let tile=|[l,t,rw,rh]:[i32;4]| Op::Image {source:Source::File {retained:Some(state.clone()),path:path.clone(),rect:[src[0]+l-x,src[1]+t-y,rw,rh],mask:None,palette:None,opacity:255},x:l,y:t,keyed:false};
        let mut out=Vec::new();
        if replaced==KEY_RGB.map(|c|c>>3) {
            // The transparent base is implicit, not a record.
            out.push(tile(dst));
        }
        for op in inside {
            out.push(match op {
                Op::KeyClear {rect} | Op::Fill {rect,alpha:255,..} if op_colour(&op).map(|c|c.map(|c|c>>3))==Some(replaced) => tile(rect),
                Op::KeyClear {..} | Op::Fill {alpha:255,..}=>op,
                Op::Image {source:Source::File {retained:Some(ref s),mask:None,opacity:255,palette:None,rect,..},keyed,x:ox,y:oy} => {
                    // Its pixels of the tiled colour show the tile: the
                    // tile over exactly those, right above it.
                    let runs=s.runs(replaced.map(|c|c<<3),keyed,rect,MAX_TILE_RUNS).ok_or("target holds a file image too fragmented in the tiled colour")?;
                    out.push(op.clone());
                    out.extend(runs.into_iter().map(|[sx,sy,rw,rh]|tile([ox+sx-rect[0],oy+sy-rect[1],rw,rh])));
                    continue;
                }
                Op::Image {source:Source::File {retained:None,..},..}=>return Err("target holds a file image without retained pixels"),
                Op::Image {..} | Op::ResizedImage {..}=>return Err("target holds a masked, paletted, translucent or indexed image"),
                Op::Fill {..}=>return Err("target holds a translucent fill"),
                Op::Text(..)=>return Err("target holds text"),
                Op::Flc {..}=>return Err("target holds an animation frame"),
                Op::Unknown {..}=>return Err("target holds unanswered content"),
            });
        }
        self.erase(canvas,dst);
        for op in out {self.push(canvas,op);}
        Ok(())
    }

    /// The file region an image the game composed holds at `src`: its
    /// topmost record over the window is one retained, unmasked file
    /// region covering all of it, with no transparent index there.
    fn surface_file(&self,image:u32,[x,y,w,h]:[i32;4])->Result<(String,FileState,[i32;4]),&'static str> {
        let ops=self.canvases.get(&image).ok_or("source has no records")?;
        let window=[x,y,x+w,y+h];
        let top=ops.iter().flat_map(|op|self.resolve(op,0))
            .filter(|op|{let [l,t,r,b]=intersect(op_bounds(op),window);r>l && b>t})
            .last().ok_or("source has no record over the tile")?;
        let Op::Image {source:Source::File {retained:Some(state),path,rect:[rx,ry,rw,rh],mask:None,palette:None,opacity:255},x:ox,y:oy,keyed}=top
            else {return Err("source's top record is not a plain file region")};
        if x<ox || y<oy || x+w>ox+rw || y+h>oy+rh {return Err("source's top record does not cover the tile");}
        let at=[rx+x-ox,ry+y-oy,w,h];
        if keyed && !(0..h).all(|j|(0..w).all(|i|state.sample(at[0]+i,at[1]+j).is_some_and(|s|s.index<254))) {
            return Err("source's top record is transparent inside the tile");
        }
        Ok((path,state,at))
    }

    pub fn unanswered(&mut self, canvas: u32) {
        let (w,h)=self.sizes.get(&canvas).copied().unwrap_or((i32::MAX,i32::MAX));
        self.unanswered_in(canvas,[0,0,w,h]);
    }

    pub fn unanswered_in(&mut self, canvas:u32, rect:[i32;4]) {
        if self.files.contains_key(&canvas) { self.unanswered.insert(canvas); }
        else { self.push(canvas,Op::Unknown { rect }); }
    }

    /// Whether something is drawn on `canvas` at (x, y), by the rectangles
    /// of its draws: the topmost one there decides, and a clear to the
    /// colour key draws nothing, nor does a writer the model cannot show.
    /// The canvas as last presented (what the viewer shows), else as
    /// recorded; `None` when the model has neither. This decides where a
    /// colour-keyed form takes the mouse (`civ3_sys::controls::form_hit`);
    /// no pixel is read or made.
    pub fn drawn_at(&self, canvas: u32, x: i32, y: i32) -> Option<bool> {
        Some(self.draw_at(canvas, x, y)?.is_some_and(|op| !matches!(op, Op::KeyClear { .. }) && op_colour(&op) != Some(KEY_RGB)))
    }

    /// The draw [`Self::drawn_at`] goes by, for diagnostics.
    pub fn draw_at_text(&self, canvas: u32, x: i32, y: i32) -> String {
        format!("{:?}", self.draw_at(canvas, x, y))
    }

    fn draw_at(&self, canvas: u32, x: i32, y: i32) -> Option<Option<Op>> {
        if self.files.contains_key(&canvas) {
            return Some(Some(Op::Fill { rect: [x, y, 1, 1], rgb: [0, 0, 0], alpha: 255 }));
        }
        let size = self.sizes.get(&canvas).copied();
        let covers = |op: &Op| {
            let [l, t, r, b] = visible_bounds(op, size);
            !matches!(op, Op::Unknown { .. }) && x >= l && y >= t && x < r && y < b
        };
        // (Newest first, stopping at the first draw there: this runs for
        // every pointer move over a keyed form.)
        if let Some(snapshot) = self.presented.get(&canvas) {
            return Some(snapshot.iter().rev().find_map(|(_, resolved)| resolved.iter().rev().find(|op| covers(op)).cloned()));
        }
        let list = match self.canvases.get(&canvas) {
            Some(list) => list,
            None => return self.keyed_clear.contains(&canvas).then_some(None),
        };
        Some(list.iter().rev().find_map(|op| self.resolve(op, 0).into_iter().rev().find(|op| covers(op))))
    }

    /// Leave the skipped canvases out (or not, e.g. between games).
    pub fn set_skipping(&mut self, on: bool) {
        self.skipping = on;
    }

    /// `canvases`: underlays (see the field); `art`: their images left out.
    pub fn with_underlays(mut self, canvases: Vec<u32>, art: Vec<String>) -> Self {
        self.underlays = canvases;
        self.underlay_art = art;
        self
    }


    /// Forgets what `image` shows.
    pub fn reset(&mut self, image: u32) {
        self.canvases.remove(&image);
    }

    /// Forgets what the underlays show: the game redraws the map under them
    /// (painting over what they showed, unseen by the mirror).
    pub fn reset_underlays(&mut self) {
        for c in &self.underlays {
            self.canvases.remove(c);
        }
    }

    /// `generated`: surfaces passed on as they are.
    pub fn with_generated(mut self, generated: Vec<u32>) -> Self {
        self.generated = generated;
        self
    }

    /// `image` is a surface passed on as it is from now on (one found
    /// while the game runs: a form's own, made with the form).
    pub fn add_generated(&mut self, image: u32) {
        if !self.generated.contains(&image) {
            self.generated.push(image);
        }
    }

    /// `image` is no surface passed on as it is any more.
    pub fn remove_generated(&mut self, image: u32) {
        self.generated.retain(|&g| g != image);
    }

    /// Whether text drawn on a canvas cleared to the colour key has the key
    /// as its backdrop (see `keyed_clear`).
    pub fn with_text_backdrops(mut self, on: bool) -> Self {
        self.text_backdrops = on;
        self
    }

    /// `screen`: the back buffer.
    pub fn with_screen(mut self, screen: u32) -> Self {
        self.screen = screen;
        self
    }

    /// `opaque`: whether a region (x, y, w, h) of an image file (its path as
    /// the game opened it) has no transparent pixels, `None` while that is
    /// not known (see [`Self::compact`]).
    pub fn with_opaque_files(mut self, opaque: OpaqueFiles) -> Self {
        self.opaque_files = Some(opaque);
        self
    }

    /// How much the model holds: canvases, their operations, the presented
    /// ones (for diagnostics).
    pub fn stats(&self) -> (usize, usize, usize) {
        let ops = self.canvases.values().map(DisplayList::len).sum();
        let presented = self.presented.values().map(|v| v.iter().map(|(_, r)| r.len()).sum::<usize>()).sum();
        (self.canvases.len(), ops, presented)
    }

    /// What the model holds in detail (for diagnostics): the canvases with
    /// the most operations (canvas: images, fills, texts, animations), the
    /// pieces the window shows each layer in, the sprites, files and sizes
    /// known.
    pub fn detail(&self) -> String {
        let mut heavy: Vec<(u32, [usize; 4])> = self.canvases.iter().map(|(&c, ops)| {
            let mut kinds = [0; 4];
            for op in ops {
                kinds[match op { Op::Image { .. } | Op::ResizedImage { .. } => 0, Op::Fill { .. } => 1, Op::Text(_, _) => 2, Op::Flc { .. } => 3, Op::Unknown { .. } | Op::KeyClear {..} => 1 }] += 1;
            }
            (c, kinds)
        }).collect();
        heavy.sort_by_key(|(_, k)| std::cmp::Reverse(k.iter().sum::<usize>()));
        let heavy: Vec<String> = heavy.iter().take(6).map(|(c, k)| format!("{c:#x}: {}i {}f {}t {}a", k[0], k[1], k[2], k[3])).collect();
        let pieces: Vec<usize> = self.shown.iter().flatten().map(Vec::len).collect();
        format!("canvases {}; pieces {pieces:?}; sprites {}, files {}, sizes {}, layers {}, overlay {}",
            heavy.join(", "), self.sprites.len(), self.files.len(), self.sizes.len(), self.order.len(), self.overlay.len())
    }

    /// Where the pixels of `sprite` (a game `Sprite*`) come from, if known.
    /// The file loaded into `image`, if one was.
    pub fn file_of(&self, image: u32) -> Option<&str> {
        self.files.get(&image).map(String::as_str)
    }

    pub fn sprite_source(&self, sprite: u32) -> Option<&Source> {
        self.sprites.get(&sprite)
    }

    /// The back buffer now: the forms of the last paint with what their
    /// canvases showed when last put on it (the game composes changed forms
    /// on their own, outside a full paint).
    pub fn frame(&self) -> Frame {
        let overlay = Layer::Overlay(self.overlay.clone());
        self.compose_layers(self.order.iter().chain([&overlay]).map(|layer| [self.piece(layer)]))
    }

    /// What another thread needs of the model to compose [`Self::shown_frame`]
    /// and [`Self::frame`] and to look up [`Self::sprite_source`]: cheap, the
    /// big parts are shared (`Arc`), display lists and files are left out.
    pub fn snapshot(&self) -> UiModel {
        UiModel {
            sizes: self.sizes.clone(),
            sprites: self.sprites.clone(),
            presented: self.presented.clone(),
            order: self.order.clone(),
            shown: self.shown.clone(),
            overlay: self.overlay.clone(),
            skip: self.skip.clone(),
            skip_canvases: self.skip_canvases.clone(),
            screen: self.screen,
            skipping: self.skipping,
            underlays: self.underlays.clone(),
            underlay_art: self.underlay_art.clone(),
            generated: self.generated.clone(),
            text_backdrops: self.text_backdrops,
            ..UiModel::default()
        }
    }

    /// The screen now: what the window shows (see `shown`), as of the last
    /// present.
    pub fn shown_frame(&self) -> Frame {
        match &self.shown {
            Some(layers) => self.compose_layers(layers),
            None => self.frame(),
        }
    }

    /// Only commands from a completed game present. Before the first
    /// present there is no committed UI, even if a paint is in progress.
    pub fn committed_frame(&self) -> Frame {
        self.committed_frame_with_skipping(self.skipping)
    }

    /// Like [`Self::committed_frame`], overriding `skipping` without cloning
    /// the model.
    pub fn committed_frame_with_skipping(&self, skipping: bool) -> Frame {
        self.shown.as_ref().map_or_else(Frame::default, |layers| self.compose_layers_with(layers, skipping))
    }

    /// Canvas `canvas` alone as it is drawn now, its (0, 0) at the screen's
    /// (a form's picture whether or not the game shows it: what a popup
    /// showed when it closes, `crate::detached`); none if nothing was drawn
    /// into it or its size is unknown.
    pub fn canvas_frame(&self, canvas: u32, vtable: u32) -> Option<Frame> {
        let ops = self.canvases.get(&canvas)?;
        let size = *self.sizes.get(&canvas)?;
        let clip = [0, 0, size.0, size.1];
        let mut frame = Frame::default();
        frame.forms.push((vtable, canvas, (0, 0), size));
        frame.draws = ops.iter().flat_map(|op| self.resolve(op, 0)).filter_map(|op| screen_draw(op, (0, 0), clip)).map(|mut d| {
            if let ScreenDraw::Surface { image, size, .. } = &mut d {
                if let Some(&s) = self.sizes.get(image) {
                    *size = s;
                }
            }
            d
        }).collect();
        frame.form_draws.push((canvas, 0..frame.draws.len()));
        Some(frame)
    }

    /// What `canvas` shows at (x, y) as this model has it, the way the
    /// viewer draws it: the colour of the topmost draw there with a pixel
    /// (a file's colour-keyed pixels and text are none; copies from another
    /// canvas are followed). `file(path, x, y, keyed)` gives a file's pixel:
    /// `None` not known yet, `Some(None)` transparent.
    pub fn shown_at(&self, canvas: u32, x: i32, y: i32, file: &dyn Fn(&str, i32, i32, bool) -> Option<Option<[u8; 3]>>) -> Shown {
        self.shown_at_depth(canvas, x, y, file, 0)
    }

    fn shown_at_depth(&self, canvas: u32, x: i32, y: i32, file: &dyn Fn(&str, i32, i32, bool) -> Option<Option<[u8; 3]>>, depth: u32) -> Shown {
        if depth == 0 && !self.sizes.contains_key(&canvas) {
            return Shown::NotMirrored;
        }
        let Some(frame) = self.canvas_frame(canvas, 0) else {
            return Shown::Nothing;
        };
        let inside = |[rx, ry, w, h]: [i32; 4]| x >= rx && y >= ry && x < rx + w && y < ry + h;
        let clipped = |[l, t, r, b]: [i32; 4]| x >= l && y >= t && x < r && y < b;
        for d in frame.draws.iter().rev() {
            let pixel = match d {
                ScreenDraw::Fill { rect, rgb, clip, .. } => (inside(*rect) && clipped(*clip)).then_some(Some(Some(*rgb))),
                ScreenDraw::Image { path, rect, x: dx, y: dy, keyed, clip, mask, .. } => {
                    (inside([*dx, *dy, rect[2], rect[3]]) && clipped(*clip)).then(|| file(path, rect[0] + x - dx, rect[1] + y - dy, *keyed || mask.is_some()))
                }
                ScreenDraw::Indexed { path, rect, x: dx, y: dy, clip, indices, .. } if indices.resize.is_none() => {
                    (inside([*dx, *dy, rect[2], rect[3]]) && clipped(*clip)).then(|| file(path, rect[0] + x - dx, rect[1] + y - dy, true))
                }
                ScreenDraw::ResizedImage { path, rect, x: dx, y: dy, size, sample_step, keyed, clip, mask, .. } => (inside([*dx, *dy, size.0, size.1]) && clipped(*clip)).then(|| {
                    let at = |d: i32, step: u32| ((i64::from(d) * i64::from(step)) >> 16) as i32;
                    file(path, rect[0] + at(x - dx, sample_step[0]), rect[1] + at(y - dy, sample_step[1]), *keyed || mask.is_some())
                }),
                ScreenDraw::Surface { image, rect, x: dx, y: dy, clip, .. } if depth < MAX_DEPTH => {
                    if !(inside([*dx, *dy, rect[2], rect[3]]) && clipped(*clip)) {
                        continue;
                    }
                    // A surface the game draws itself (the minimap): its pixels are
                    // the game's, not the model's; drawn there.
                    if self.generated.contains(image) && !self.canvases.contains_key(image) {
                        return Shown::Unknown;
                    }
                    match self.shown_at_depth(*image, rect[0] + x - dx, rect[1] + y - dy, file, depth + 1) {
                        Shown::Nothing => continue,
                        shown => return shown,
                    }
                }
                // Text and the rest: no pixel known here.
                _ => None,
            };
            match pixel {
                Some(Some(Some(rgb))) => return Shown::Rgb(rgb),
                Some(None) => return Shown::Unknown,
                Some(Some(None)) | None => {}
            }
        }
        Shown::Nothing
    }

    /// `layer` as it is on the back buffer now, everywhere.
    fn piece(&self, layer: &Layer) -> Piece {
        let ops = match layer {
            Layer::Form { canvas, .. } => self.presented.get(canvas).cloned(),
            Layer::Screen(_) | Layer::Overlay(_) => None,
        };
        Piece { layer: layer.clone(), ops, region: ALL }
    }

    /// The screen made of `layers` (bottom to top), each in pieces.
    fn compose_layers<L: AsRef<[Piece]>>(&self, layers: impl IntoIterator<Item = L>) -> Frame {
        self.compose_layers_with(layers, self.skipping)
    }

    fn compose_layers_with<L: AsRef<[Piece]>>(&self, layers: impl IntoIterator<Item = L>, skipping: bool) -> Frame {
        let mut frame = Frame::default();
        for pieces in layers {
            let pieces = pieces.as_ref();
            match pieces.last().map(|p| &p.layer) {
                Some(last @ (Layer::Screen(_) | Layer::Overlay(_))) => {
                    let start = frame.draws.len();
                    // In pieces, each has what reaches into it.
                    let split = pieces.len() > 1;
                    for p in pieces {
                        if let Layer::Screen(ops) | Layer::Overlay(ops) = &p.layer {
                            frame.draws.extend(ops.iter().cloned().filter_map(|op| screen_draw(op, (0, 0), p.region)).filter(|d| !split || reaches_clip(d)));
                        }
                    }
                    if matches!(last, Layer::Overlay(_)) {
                        frame.overlay_draws = start..frame.draws.len();
                    }
                }
                Some(&Layer::Form { canvas, vtable, origin, size, .. }) => self.compose(&mut frame, canvas, vtable, origin, size, pieces, skipping),
                None => {}
            }
        }
        crate::interface_parts::clip_tooltip(&mut frame);
        frame
    }

    /// Adds form `canvas` (last composed at `origin`) to `frame`, from what
    /// `pieces` of it show.
    fn compose(&self, frame: &mut Frame, canvas: u32, vtable: u32, origin: (i32, i32), size: (i32, i32), pieces: &[Piece], skipping: bool) {
        frame.forms.push((vtable, canvas, origin, size));
        if self.skip.contains(&vtable) || (skipping && self.skip_canvases.contains(&canvas)) {
            return;
        }
        let parts: Vec<_> = pieces
            .iter()
            .filter_map(|p| {
                let Layer::Form { origin, clip, keyed, .. } = p.layer else { return None };
                // The canvas never extends beyond its size.
                let clip = intersect(p.extent(), intersect(clip, p.region));
                (clip[2] > clip[0] && clip[3] > clip[1]).then_some((p.ops.as_ref()?, origin, clip, keyed))
            })
            .collect();
        if parts.is_empty() {
            return;
        }
        let renderer_owned_canvas = self.underlays.contains(&canvas);
        let underlay = skipping && renderer_owned_canvas;
        let start = frame.draws.len();
        // In pieces, each has what reaches into it.
        let split = parts.len() > 1;
        for (ops, origin, clip, keyed) in parts {
            // A colour-keyed form shows nothing where it is black (measured: the
            // city screen clears to black and the map shows through its art).
            let black = |op: &&Op| keyed && matches!(op, Op::Fill { rgb: [0, 0, 0], alpha: 255, .. });
            let keep = |op: &&Op| (!underlay || self.underlay_keeps(canvas, op)) && !black(op);
            let draws = ops.iter().filter(|(op, _)| keep(&op))
                .flat_map(|(_, resolved)| resolved.iter())
                .filter(|op| !renderer_owned_canvas || !self.renderer_owned_art(op))
                .cloned().filter_map(|op| screen_draw(op, origin, clip));
            frame.draws.extend(draws.filter(|d| !split || reaches_clip(d)).map(|mut d| {
                // Generated surfaces: their whole size, as far as known.
                if let ScreenDraw::Surface { image, size, .. } = &mut d {
                    if let Some(&s) = self.sizes.get(image) {
                        *size = s;
                    }
                }
                d
            }));
        }
        if vtable == CAMPAIGN_RECORD {
            campaign_heading_on_board(&mut frame.draws[start..], origin);
        }
        frame.form_draws.push((canvas, start..frame.draws.len()));
        if underlay {
            frame.underlay_draws.push(start..frame.draws.len());
        }
    }

    /// The back buffer's `rect` (all of it if none) is copied to the window:
    /// the layers being composed (or else those of the last paint) show
    /// there now, with what the present drew over them, and what was shown
    /// before stays elsewhere.
    fn present(&mut self, rect: Option<[i32; 4]>) {
        let overlay = Layer::Overlay(self.overlay.clone());
        let now: Vec<Piece> = self.pending.as_ref().unwrap_or(&self.order).iter().chain([&overlay]).map(|l| self.piece(l)).collect();
        // All of the back buffer: everywhere.
        let whole = |r: [i32; 4]| self.sizes.get(&self.screen).is_some_and(|&(w, h)| r[0] <= 0 && r[1] <= 0 && r[2] >= w && r[3] >= h);
        let region = rect.filter(|&r| !whole(r)).unwrap_or(ALL);
        let before = self.shown.clone();
        let shown: Vec<Vec<Piece>> = match self.shown.take() {
            // The same layers: each in its pieces.
            Some(old) if old.len() == now.len() && old.iter().zip(&now).all(|(o, n)| o.last().is_some_and(|o| same_slot(&o.layer, &n.layer))) => {
                old.into_iter().zip(now).map(|(before, new)| present_layer(before, new, region)).collect()
            }
            // Other layers (a form opened or closed): the back buffer.
            _ => now.into_iter().map(|p| vec![p]).collect(),
        };
        if !before.as_ref().is_some_and(|before| same_shown(before, &shown)) {
            self.shown_revision += 1;
        }
        self.shown = Some(shown);
        // Commit sprite and size deltas into shared Arc layers once at Present
        // so `snapshot()` is an O(1) Arc clone and subsequent `apply()` calls
        // write only into the unshared mutable overlay.
        self.sizes.commit();
        self.sprites.commit();
    }

    /// Bumped whenever a present changes what the window shows.
    pub fn shown_revision(&self) -> u64 {
        self.shown_revision
    }

    pub fn apply(&mut self, e: Event) {
        match e {
            Event::Loaded { image, path, size } => {
                self.unanswered.remove(&image);
                self.file_states.remove(&image);
                self.files.insert(image, path);
                self.sizes.insert(image, size);
                self.canvases.remove(&image);
                self.compacted.remove(&image);
                self.keyed_clear.retain(|&c| c != image);
            }
            Event::Cleared { image } => {
                self.unanswered.remove(&image);
                self.file_states.remove(&image);
                self.files.remove(&image);
                self.sizes.remove(&image);
                self.canvases.remove(&image);
                self.compacted.remove(&image);
                self.keyed_clear.retain(|&c| c != image);
            }
            Event::Size { image, size } => {
                self.sizes.insert(image, size);
            }
            Event::Sliced { sprite, image, rect } => {
                if self.unanswered.contains(&image) { self.unanswered_sprites.insert(sprite); }
                else { self.unanswered_sprites.remove(&sprite); }
                let source = match self.files.get(&image) {
                    Some(path) => Source::File { retained: self.file_states.get(&image).cloned(), path: path.clone(), rect, mask: None, palette: None, opacity: 255 },
                    None => Source::Surface { image, rect },
                };
                self.sprites.insert(sprite, source);
            }
            Event::Copied { sprite, source } => {
                if self.unanswered_sprites.contains(&source) { self.unanswered_sprites.insert(sprite); }
                else { self.unanswered_sprites.remove(&sprite); }
                if let Some(s) = self.sprites.get(&source).cloned() {
                    self.sprites.insert(sprite, s);
                } else {
                    self.sprites.remove(&sprite);
                }
            }
            Event::Reset { sprite } => {
                self.unanswered_sprites.remove(&sprite);
                self.sprites.remove(&sprite);
            }
            Event::Blit { sprite, canvas, x, y, clip, palette } => {
                if self.unanswered_sprites.contains(&sprite) { self.unanswered(canvas); return; }
                if let Some(mut source) = self.sprites.get(&sprite).cloned() {
                    if let (Source::File { palette: p, .. }, Some(table)) = (&mut source, palette) {
                        *p = Some(table);
                    }
                    // Within the canvas's clip rectangle, if it has one.
                    let op = Op::Image { source, x, y, keyed: true };
                    if let Some(op) = clip.map_or(Some(op.clone()), |c| crop_move(op, c, (0, 0), true)) {
                        self.push(canvas, op);
                    }
                }
            }
            Event::ResizedBlit { sprite, canvas, x, y, size, sample_step, clip, palette, indices } => {
                if self.unanswered_sprites.contains(&sprite) { self.unanswered(canvas); return; }
                // Native scaled wrappers currently resize loaded file images.
                // Generated surfaces require their own pixel resize path.
                let Some(Source::File { retained, path, rect, mask, palette: own_palette, opacity }) = self.sprites.get(&sprite).cloned() else { return };
                if size.0 <= 0 || size.1 <= 0 || rect[2] <= 0 || rect[3] <= 0 || opacity == 0 {
                    return;
                }
                let source = match indices {
                    Some(indices) => Source::Indexed { retained, path, rect, palette: palette.or(own_palette), indices },
                    None => Source::File { retained, path, rect, mask, palette: palette.or(own_palette), opacity },
                };
                let op = Op::ResizedImage { source, x, y, size, sample_step, keyed: true, clip: ALL };
                if let Some(op) = crop_move(op, clip.unwrap_or(ALL), (0, 0), true) {
                    self.push(canvas, op);
                }
            }
            Event::OpacityBlit { sprite, canvas, x, y, clip, palette, opacity } => {
                if self.unanswered_sprites.contains(&sprite) { self.unanswered(canvas); return; }
                let Some(Source::File { retained, path, rect, mask, palette: own_palette, opacity: own_opacity }) = self.sprites.get(&sprite).cloned() else { return };
                let opacity = (u32::from(opacity) * u32::from(own_opacity) / 255) as u8;
                if opacity == 0 {
                    return;
                }
                let source = Source::File { retained, path, rect, mask, palette: palette.or(own_palette), opacity };
                let op = Op::Image { source, x, y, keyed: true };
                if let Some(op) = clip.map_or(Some(op.clone()), |c| crop_move(op, c, (0, 0), true)) {
                    self.push(canvas, op);
                }
            }
            Event::IndexedBlit { sprite, canvas, x, y, clip, palette, indices } => {
                if self.unanswered_sprites.contains(&sprite) { self.unanswered(canvas); return; }
                let Some(Source::File { retained, path, rect, palette: own_palette, .. }) = self.sprites.get(&sprite).cloned() else { return };
                let op = Op::Image { source: Source::Indexed { retained, path, rect, palette: palette.or(own_palette), indices }, x, y, keyed: true };
                if let Some(op) = clip.map_or(Some(op.clone()), |c| crop_move(op, c, (0, 0), true)) {
                    self.push(canvas, op);
                }
            }
            Event::MaskedBlit { sprite, mask, background, canvas, x, y, clip } => {
                if self.unanswered_sprites.contains(&sprite) || self.unanswered_sprites.contains(&mask) { self.unanswered(canvas); return; }
                let face = self.sprites.get(&sprite).cloned();
                let alpha = match self.sprites.get(&mask) {
                    Some(Source::File { retained, path, rect, .. }) => Some(Mask { retained:retained.clone(), premultiplied:background!=0, path: path.clone(), at: (rect[0], rect[1]) }),
                    _ => None,
                };
                let source = match face {
                    Some(Source::File { retained,path, rect, palette, opacity, .. }) => Source::File { retained,path, rect, mask: alpha, palette, opacity },
                    Some(other) => other,
                    None => return,
                };
                let op = Op::Image { source, x, y, keyed: true };
                if let Some(op) = clip.map_or(Some(op.clone()), |c| crop_move(op, c, (0, 0), true)) {
                    self.push(canvas, op);
                }
            }
            Event::Copy { from, src, canvas, x, y, keyed } => {
                if self.unanswered.contains(&from) { self.unanswered_in(canvas,[x,y,src[2],src[3]]); return; }
                // The map canvas is ours: its content (terrain, the fog tiles drawn on it)
                // must not reach the screen through the form's own copy onto the back buffer.
                if from != canvas && self.skipping && (self.skip_canvases.contains(&from) || self.underlays.contains(&from)) {
                    return;
                }
                // A copy within a canvas (scrolling): its content moves, over
                // what was there.
                if from == canvas {
                    let window = [src[0], src[1], src[0] + src[2], src[1] + src[3]];
                    let d = (x - src[0], y - src[1]);
                    let ops = self.canvases.get(&canvas).map(DisplayList::to_vec).unwrap_or_default();
                    let moved: Vec<Op> = ops.into_iter().filter_map(|op| crop_move(op, window, d, keyed)).collect();
                    if !keyed {
                        self.occlude(canvas, [x, y, src[2], src[3]]);
                    }
                    for op in moved {
                        self.push(canvas, op);
                    }
                    return;
                }
                let source = match self.files.get(&from) {
                    Some(path) => Source::File { retained: self.file_states.get(&from).cloned(), path: path.clone(), rect: src, mask: None, palette: None, opacity: 255 },
                    None => Source::Surface { image: from, rect: src },
                };
                // An opaque copy hides what it covers.
                if !keyed {
                    self.occlude(canvas, [x, y, src[2], src[3]]);
                }
                let op = Op::Image { source, x, y, keyed };
                // Copies of surfaces take their content as it is now.
                let ops = self.resolve(&op, 0);
                for op in ops {
                    self.push(canvas, op);
                }
            }
            Event::MillIcons { canvas, path, resources, at, clip, transparent } => {
                // The resource sheet's pixels as loaded, for hit queries.
                let retained = self.files.iter().find(|(_, p)| **p == path).and_then(|(image, _)| self.file_states.get(image).cloned());
                for icon in crate::mill_icons::layout(&resources, at) {
                    let op = Op::ResizedImage { source: Source::Indexed {
                        retained: retained.clone(), path: path.clone(), rect: icon.rect, palette: None,
                        indices: crate::mill_icons::indices(transparent.clone()),
                    }, x: icon.at.0, y: icon.at.1, keyed: true, size: (24, 24), sample_step: [90112; 2], clip };
                    if let Some(op) = crop_move(op, clip, (0, 0), true) { self.push(canvas, op); }
                }
            }
            Event::Fill { canvas, rect, rgb, alpha, clip } => {
                let rect = match clip {
                    Some(c) => {
                        let [l, t, r, b] = intersect(c, [rect[0], rect[1], rect[0] + rect[2], rect[1] + rect[3]]);
                        if r <= l || b <= t {
                            return;
                        }
                        [l, t, r - l, b - t]
                    }
                    None => rect,
                };
                if alpha == 255 && self.covers(canvas, rect) { self.unanswered.remove(&canvas); }
                // The colour key (255, 0, 255) clears to transparent: nothing to draw.
                if rgb == KEY_RGB && alpha == 255 {
                    if self.covers(canvas, rect) {
                        self.canvases.remove(&canvas);
                        if !self.keyed_clear.contains(&canvas) {
                            self.keyed_clear.push(canvas);
                        }
                    } else {
                        self.erase(canvas,rect);
                    }
                    self.push(canvas,Op::KeyClear {rect});
                    return;
                }
                if alpha == 255 {
                    self.occlude(canvas, rect);
                }
                self.push(canvas, Op::Fill { rect, rgb, alpha });
            }
            Event::Text { canvas, mut run } => {
                // On the bare key: Windows blends the text's edges with it.
                if self.text_backdrops && self.keyed_clear.contains(&canvas) && !self.drawn_under(canvas, &run) {
                    run.backdrop = Some(KEY_RGB);
                }
                self.push(canvas, Op::Text(run, ALL))
            }
            Event::TextClipped { canvas, mut run, clip } => {
                if clip[0] >= clip[2] || clip[1] >= clip[3] { return; }
                if self.text_backdrops && self.keyed_clear.contains(&canvas) && !self.drawn_under(canvas, &run) {
                    run.backdrop = Some(KEY_RGB);
                }
                self.push(canvas, Op::Text(run, clip));
            }
            Event::ResizedFlcBlit { flic, chunk, canvas, x, y, source_size, size, sample_step, clip, palette, mut indices } => {
                let Some(path) = self.flcs.get(&flic).cloned() else { return };
                if source_size.0 <= 0 || source_size.1 <= 0 || size.0 <= 0 || size.1 <= 0 { return; }
                indices.frame = Some(chunk);
                let source = Source::Indexed { retained:None,path, rect: [0, 0, source_size.0, source_size.1], palette, indices };
                let op = Op::ResizedImage { source, x, y, size, sample_step, keyed: true, clip: ALL };
                if let Some(op) = crop_move(op, clip.unwrap_or(ALL), (0, 0), true) { self.push(canvas, op); }
            }
            Event::FlcLoaded { flic, path } => {
                self.flcs.insert(flic, path);
            }
            Event::FlcBlit { flic, chunk, canvas, x, y, clip, size, plain } => {
                if let Some(path) = self.flcs.get(&flic).cloned() {
                    // The next frame of an animation replaces the one there
                    // (a leader head is redrawn every few frames). Clipped
                    // fragments may sit in later 64-px display-list cells.
                    if let Some(ops) = self.canvases.get_mut(&canvas) {
                        let search = size.map_or(ALL, |(w, h)| [x, y, x + w, y + h]);
                        ops.remove_where(search, |op| matches!(op, Op::Flc { path: p, x: px, y: py, .. } if *p == path && (*px, *py) == (x, y)));
                    }
                    self.push(canvas, Op::Flc { path, chunk, x, y, clip, size, plain });
                }
            }
            Event::PaintBegin => self.pending = Some(Vec::new()),
            Event::Composite { canvas, vtable, origin, size, clip, keyed } => {
                self.sizes.insert(canvas, size);
                // A list unchanged since its snapshot, copying no other
                // surface, shows what the snapshot has (taken anew, every
                // operation resolved and compared, at every paint, it cost
                // the game's thread as much as the canvas holds).
                let list = self.canvases.get(&canvas).map(|ops| (ops.revision(), ops.copies_surfaces()));
                let unchanged = matches!(list, Some((revision, false)) if self.presented_from.get(&canvas) == Some(&revision) && self.presented.contains_key(&canvas));
                if !unchanged {
                    let shown: Vec<_> = self.canvases.get(&canvas).map(|ops| ops.iter().map(|op| (op.clone(), self.resolve(op, 0))).collect()).unwrap_or_default();
                    // The same content keeps its snapshot (what the window shows
                    // of it is then known to be unchanged).
                    if self.presented.get(&canvas).is_none_or(|old| **old != shown) {
                        self.presented.insert(canvas, Arc::new(shown));
                    }
                    match list {
                        Some((revision, false)) => self.presented_from.insert(canvas, revision),
                        _ => self.presented_from.remove(&canvas),
                    };
                }
                self.compositing = true;
                let layer = Layer::Form { canvas, vtable, origin, size, clip, keyed };
                match self.pending.as_mut() {
                    Some(layers) => layers.push(layer),
                    // A form updated on its own: its place may have changed.
                    None => {
                        if let Some(l) = self.order.iter_mut().find(|l| matches!(l, Layer::Form { canvas: c, .. } if *c == canvas)) {
                            *l = layer;
                        }
                    }
                }
            }
            Event::CompositeEnd => self.compositing = false,
            Event::PaintEnd => {
                self.compositing = false;
                if let Some(layers) = self.pending.take() {
                    self.order = layers;
                    // Snapshots belong to the composed back buffer, not to
                    // every form ever opened. Partial presents keep their
                    // old snapshots alive through `shown`'s Arcs.
                    self.presented.retain(|canvas, _| self.order.iter().any(|layer| matches!(layer, Layer::Form { canvas: c, .. } if c == canvas)));
                    let presented = &self.presented;
                    self.presented_from.retain(|canvas, _| presented.contains_key(canvas));
                }
            }
            Event::PresentBegin => self.presenting = Some(Vec::new()),
            Event::Present { rect } => {
                // What this present drew over everything replaces what the
                // last one drew (without a `PresentBegin`, e.g. an older
                // trace, it stays part of the paint).
                if let Some(ops) = self.presenting.take() {
                    self.overlay = ops;
                }
                self.present(rect)
            }
        }
    }

    fn erase(&mut self,canvas:u32,[x,y,w,h]:[i32;4]) {
        let Some(ops)=self.canvases.remove(&canvas) else {return};
        let size=self.sizes.get(&canvas).copied().unwrap_or((i32::MAX,i32::MAX));
        let regions=subtract([0,0,size.0,size.1],[x,y,x+w,y+h]);
        let outside=ops.iter().flat_map(|op|regions.iter().filter_map(|r|crop_move(op.clone(),*r,(0,0),false))).collect::<Vec<_>>();
        self.canvases.insert(canvas,outside.into());
    }

    /// Drops what an opaque `rect` (x, y, w, h) on `canvas` hides: all of it
    /// when it covers the canvas, else the operations entirely inside.
    fn occlude(&mut self, canvas: u32, rect: [i32; 4]) {
        if self.covers(canvas, rect) {
            self.canvases.remove(&canvas);
            self.keyed_clear.retain(|&c| c != canvas);
            return;
        }
        let [x, y, w, h] = rect;
        let inside = |[l, t, r, b]: [i32; 4]| l >= x && t >= y && r <= x + w && b <= y + h;
        if let Some(ops) = self.canvases.get_mut(&canvas) {
            ops.remove_where([x, y, x + w, y + h], |op| inside(op_bounds(op)));
        }
    }

    /// Whether `canvas` has something drawn where `run` goes (by a guess of
    /// its size), under it.
    fn drawn_under(&self, canvas: u32, run: &TextRun) -> bool {
        let h = run.height.abs().max(1);
        let w = h * 2 / 3 * run.text.chars().count() as i32;
        let [l, t, r, b] = [run.x, run.y - h, run.x + w, run.y + h / 3 + 1];
        self.canvases.get(&canvas).is_some_and(|ops| {
            ops.iter().filter(|op| !matches!(op, Op::Text(_, _) | Op::KeyClear {..})).any(|op| {
                let [ol, ot, or, ob] = op_bounds(op);
                ol < r && ot < b && or > l && ob > t
            })
        })
    }

    /// Whether an underlay shows `op` over our own rendering.
    fn underlay_keeps(&self, canvas: u32, op: &Op) -> bool {
        !matches!(op, Op::Fill { rect, .. } if self.covers(canvas, *rect))
    }

    /// Map-only artwork has rendering semantics of its own, for example
    /// fog palette indices are blend weights rather than gray UI pixels.
    /// Its ownership survives a shared canvas changing to title/form UI.
    fn renderer_owned_art(&self, op: &Op) -> bool {
        let (Op::Image { source: Source::File { path, .. }, .. }
            | Op::ResizedImage { source: Source::File { path, .. }, .. }) = op else { return false };
        let path = path.to_ascii_lowercase();
        self.underlay_art.iter().any(|art| path.contains(art.as_str()))
    }

    fn push(&mut self, canvas: u32, op: Op) {
        if self.generated.contains(&canvas) {
            return;
        }
        if canvas == self.screen && canvas != 0 {
            // What a form's composition puts on the screen is that form.
            if self.compositing {
                return;
            }
            let ops = self.resolve(&op, 0);
            // Drawn by a present: over everything, until the next present.
            if let Some(overlay) = self.presenting.as_mut() {
                overlay.extend(ops);
                return;
            }
            // Straight onto the screen: part of the paint in progress.
            if let Some(layers) = self.pending.as_mut() {
                match layers.last_mut() {
                    Some(Layer::Screen(screen)) => screen.extend(ops),
                    _ => layers.push(Layer::Screen(ops)),
                }
            }
            return;
        }
        // An opaque picture of all of the canvas (a form drawing its whole
        // background again): what was drawn before shows nowhere.
        if matches!(op, Op::Image { .. }) && self.opaque(&op) {
            let [l, t, r, b] = op_bounds(&op);
            if self.covers(canvas, [l, t, r - l, b - t]) {
                self.canvases.remove(&canvas);
                self.keyed_clear.retain(|&c| c != canvas);
            }
        }
        let ops = self.canvases.entry(canvas).or_default();
        // The same picture again where it was: the earlier one shows nothing
        // the new one does not cover. Some forms draw themselves again over
        // what they drew without clearing it first (the advisors' common
        // background, every few seconds); their lists, every copy of them,
        // and so the screen would grow without end.
        if overdraws_itself(&op) {
            ops.remove_last_equal(&op);
        }
        // A leader head's frame covers every earlier one at its place: the
        // game draws the head opaquely over its last frame, from the
        // forward or the reverse file (`docs/civ3-map-rendering.md`
        // §16.13), and copies the head's image onto the dialog at every
        // idle pass (15–20 a second). Keeping the older frames would grow
        // the dialog's list until the cap below drops its background.
        if let Op::Flc { x, y, size, plain: true, .. } = &op {
            let at = (*x, *y);
            let search = size.map_or(ALL, |(w, h)| [at.0, at.1, at.0 + w, at.1 + h]);
            ops.remove_where(search, |o| matches!(o, Op::Flc { x, y, plain: true, .. } if (*x, *y) == at));
        }
        if ops.len() >= MAX_OPS {
            // The initial opaque fill still supplies pixels where later
            // redraws never draw. Keep that backdrop within the same cap.
            let backdrop = usize::from(matches!(ops.first(), Some(Op::Fill { alpha: 255, .. })));
            ops.drain(backdrop..MAX_OPS / 2);
        }
        ops.push(op);
        let len = ops.len();
        if len >= COMPACT_MIN.max(2 * self.compacted.get(&canvas).copied().unwrap_or(0)) {
            self.compact(canvas);
        }
    }

    /// Drops what no longer shows on `canvas`: the operations entirely
    /// under opaque ones drawn later (opaque fills and copies, and
    /// colour-keyed pictures of file regions without transparent pixels:
    /// a form redrawing itself over its whole background, a list box
    /// redrawing a row through the tiles of its frame). The game draws such
    /// redraws over what it drew before without clearing it; the list
    /// would grow with every redraw, and every copy of it, and so the
    /// screen. Its length after this sets when it is compacted next
    /// ([`COMPACT_MIN`], twice that length): the work stays proportional to
    /// what is drawn.
    pub fn compact(&mut self, canvas: u32) {
        let size = self.sizes.get(&canvas).copied();
        let Some(ops) = self.canvases.get(&canvas) else { return };
        let held: Vec<&Op> = ops.iter().collect();
        let shown = shown_ops(&held, |op| visible_bounds(op, size), |op| self.opaque(op));
        let ops = self.canvases.get_mut(&canvas).expect("looked up above");
        ops.retain_marked(&shown);
        let len = ops.len();
        if self.compacted.len() > 2 * self.canvases.len() + COMPACT_MIN {
            let canvases = &self.canvases;
            self.compacted.retain(|c, _| canvases.contains_key(c));
        }
        self.compacted.insert(canvas, len);
    }

    /// Whether `op` covers all it draws over (inside its bounds).
    fn opaque(&self, op: &Op) -> bool {
        match op {
            Op::Fill { alpha, .. } => *alpha == 255,
            Op::KeyClear {..} => true,
            Op::Image { source: Source::File { mask: None, opacity: 255, .. }, keyed: false, .. }
            | Op::Image { source: Source::Surface { .. }, keyed: false, .. } => true,
            Op::Image { source: Source::File { path, rect, mask: None, opacity: 255, .. }, keyed: true, .. } => {
                self.opaque_files.as_ref().is_some_and(|f| f(path, *rect) == Some(true))
            }
            Op::Image { .. } | Op::ResizedImage { .. } | Op::Text(_, _) | Op::Flc { .. } | Op::Unknown {..} => false,
        }
    }

    /// Whether `rect` (x, y, w, h) covers all of `canvas` (when its size is
    /// known).
    fn covers(&self, canvas: u32, [x, y, w, h]: [i32; 4]) -> bool {
        self.sizes.get(&canvas).is_some_and(|&(cw, ch)| x <= 0 && y <= 0 && x + w >= cw && y + h >= ch)
    }

    /// `op` with references to other surfaces replaced by their content
    /// (clipped to the copied region, moved to where it was copied to).
    fn resolve(&self, op: &Op, depth: u32) -> Vec<Op> {
        let Op::Image { source: Source::Surface { image, rect: [sx, sy, sw, sh] }, x, y, keyed } = op else {
            return vec![op.clone()];
        };
        if self.generated.contains(image) {
            return vec![op.clone()];
        }
        if depth >= MAX_DEPTH {
            return Vec::new();
        }
        let Some(ops) = self.canvases.get(image) else { return Vec::new() };
        let (dx, dy) = (x - sx, y - sy);
        let window = [*sx, *sy, sx + sw, sy + sh];
        let renderer_owned_canvas = self.underlays.contains(image);
        let mut out = Vec::new();
        for inner in ops {
            for inner in self.resolve(inner, depth + 1) {
                // A copy must not turn a map renderer's mask into a UI
                // image, even after this shared canvas holds title UI.
                if renderer_owned_canvas && self.renderer_owned_art(&inner) {
                    continue;
                }
                if let Some(moved) = crop_move(inner, window, (dx, dy), *keyed) {
                    out.push(moved);
                }
            }
        }
        out
    }
}

/// Whether drawing `op` over itself shows the same as drawing it once: an
/// image (opaque, or colour-keyed: where it is transparent neither copy
/// draws) or an opaque fill. Not what blends with what is under it (masked
/// images, translucent fills, text) nor a surface the game keeps changing.
fn overdraws_itself(op: &Op) -> bool {
    match op {
        Op::Image { source: Source::File { mask, opacity, .. }, .. }
        | Op::ResizedImage { source: Source::File { mask, opacity, .. }, .. } => mask.is_none() && *opacity == 255,
        Op::Fill { alpha, .. } => *alpha == 255,
        // A shade darkens what is below it again; colours cover it.
        Op::Image { source: Source::Indexed { indices, .. }, .. } => indices.shade.is_empty(),
        // Identical text redrawn at the same coordinates and clip on non-opaque
        // or keyed forms replaces the earlier copy instead of accumulating.
        Op::Text(_, _) => true,
        Op::Unknown { .. } | Op::KeyClear {..} | Op::Image { source: Source::Surface { .. }, .. }
        | Op::ResizedImage { source: Source::Surface { .. } | Source::Indexed { .. }, .. } | Op::Flc { .. } => false,
    }
}

/// Whether `d` may draw inside its clip rectangle (text and animations by a
/// generous guess of their size).
pub fn reaches_clip(d: &ScreenDraw) -> bool {
    let overlaps = |[l, t, r, b]: [i32; 4], c: &[i32; 4]| l < c[2] && t < c[3] && r > c[0] && b > c[1];
    match d {
        ScreenDraw::Image { rect, x, y, clip, .. } | ScreenDraw::Surface { rect, x, y, clip, .. } => overlaps([*x, *y, x + rect[2], y + rect[3]], clip),
        ScreenDraw::Indexed { rect, x, y, clip, indices, .. } => { let (w, h) = indices.size(*rect); overlaps([*x, *y, x + w, y + h], clip) },
        ScreenDraw::ResizedImage { x, y, size: (w, h), clip, .. } => overlaps([*x, *y, x + w, y + h], clip),
        ScreenDraw::Fill { rect: [x, y, w, h], clip, .. } => overlaps([*x, *y, x + w, y + h], clip),
        ScreenDraw::Flc { x, y, clip, size: Some((w, h)), .. } => overlaps([*x, *y, x + w, y + h], clip),
        ScreenDraw::Flc { x, y, clip, size: None, .. } => *x < clip[2] && *y < clip[3],
        ScreenDraw::Text { run, clip } => {
            let h = run.height.abs().max(16);
            let w = h * run.text.chars().count() as i32;
            overlaps([run.x - w, run.y - h, run.x + w, run.y + 2 * h], clip)
        }
    }
}

/// Whether the window shows the same with `a` as with `b` (pieces of the
/// same content in the same places).
fn same_shown(a: &[Vec<Piece>], b: &[Vec<Piece>]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a.region == b.region && a.same(b)))
}

/// Whether two layers are the same one of the screen (a form by its
/// canvas, wherever it is).
fn same_slot(a: &Layer, b: &Layer) -> bool {
    match (a, b) {
        (Layer::Form { canvas: x, .. }, Layer::Form { canvas: y, .. }) => x == y,
        (Layer::Screen(_), Layer::Screen(_)) | (Layer::Overlay(_), Layer::Overlay(_)) => true,
        _ => false,
    }
}

/// What the window shows of a layer after `region` of the back buffer, where
/// it is `new`, is presented: `new` there and what it showed (`before`)
/// elsewhere.
fn present_layer(before: Vec<Piece>, new: Piece, region: [i32; 4]) -> Vec<Piece> {
    let e = new.extent();
    let covered = region[0] <= e[0] && region[1] <= e[1] && region[2] >= e[2] && region[3] >= e[3];
    if covered || before.iter().all(|p| p.same(&new)) {
        return vec![new];
    }
    let mut pieces: Vec<Piece> = before
        .into_iter()
        .flat_map(|p| subtract(p.region, region).into_iter().map(move |r| Piece { region: r, ..p.clone() }))
        .collect();
    pieces.push(Piece { region: intersect(new.region, region), ..new.clone() });
    if pieces.len() > MAX_PIECES {
        return vec![new];
    }
    pieces
}

/// The parts of `a` outside `b` (both left, top, right, bottom), as up to
/// four rectangles.
fn subtract(a: [i32; 4], b: [i32; 4]) -> Vec<[i32; 4]> {
    let i = intersect(a, b);
    if i[2] <= i[0] || i[3] <= i[1] {
        return vec![a];
    }
    let parts = [
        [a[0], a[1], a[2], i[1]], // above
        [a[0], i[3], a[2], a[3]], // below
        [a[0], i[1], i[0], i[3]], // left
        [i[2], i[1], a[2], i[3]], // right
    ];
    parts.into_iter().filter(|r| r[2] > r[0] && r[3] > r[1]).collect()
}

/// `op` limited to `window` (left, top, right, bottom, in its canvas) and
/// moved by `d`. Images are cut to the window; text keeps its pen and
/// glyph source coordinates, with the destination clip intersected.
fn crop_move(op: Op, window: [i32; 4], (dx, dy): (i32, i32), keyed: bool) -> Option<Op> {
    if matches!(&op, Op::Text(..)) {
        // Keep crossing glyphs, without copying every offscreen list row.
        // These are the same generous native text bounds used to compact
        // the canvas; clipping does not reset the pen or glyph source.
        let [l, t, r, b] = intersect(visible_bounds(&op, None), window);
        if r <= l || b <= t { return None; }
    }
    match op {
        Op::KeyClear {rect:[x,y,w,h]} if !keyed => {
            let [l,t,r,b]=intersect(window,[x,y,x+w,y+h]);
            (r>l && b>t).then_some(Op::KeyClear {rect:[l+dx,t+dy,r-l,b-t]})
        }
        Op::KeyClear {..} => None,
        Op::Unknown {rect:[x,y,w,h]} => {
            let [l,t,r,b]=intersect(window,[x,y,x+w,y+h]);
            (r>l && b>t).then_some(Op::Unknown {rect:[l+dx,t+dy,r-l,b-t]})
        }
        Op::Image { source, x, y, keyed: k } => {
            let (path_or_image, [rx, ry, rw, rh]) = match &source {
                Source::File { rect, .. } | Source::Surface { rect, .. } | Source::Indexed { rect, .. } => (source.clone(), *rect),
            };
            let [l, t, r, b] = intersect(window, [x, y, x + rw, y + rh]);
            if r <= l || b <= t {
                return None;
            }
            let rect = [rx + (l - x), ry + (t - y), r - l, b - t];
            let source = match path_or_image {
                Source::File { retained,path, mask, palette, opacity, .. } => {
                    // The mask moves along with the cut.
                    let mask = mask.map(|m| Mask { at: (m.at.0 + (l - x), m.at.1 + (t - y)), ..m });
                    Source::File { retained,path, rect, mask, palette, opacity }
                }
                Source::Surface { image, .. } => Source::Surface { image, rect },
                Source::Indexed { retained,path, palette, indices, .. } => Source::Indexed { retained,path, rect, palette, indices },
            };
            // Through a keyed copy, transparent pixels stay transparent.
            Some(Op::Image { source, x: l + dx, y: t + dy, keyed: k || keyed })
        }
        Op::ResizedImage { source, x, y, size: (w, h), sample_step, keyed: k, clip } => {
            let [l, t, r, b] = intersect(intersect(clip, window), [x, y, x + w, y + h]);
            (r > l && b > t).then(|| Op::ResizedImage {
                source, x: x + dx, y: y + dy, size: (w, h), sample_step, keyed: k || keyed,
                clip: [l + dx, t + dy, r + dx, b + dy],
            })
        }
        Op::Fill { rect: [x, y, w, h], rgb, alpha } => {
            let [l, t, r, b] = intersect(window, [x, y, x + w, y + h]);
            (r > l && b > t).then(|| Op::Fill { rect: [l + dx, t + dy, r - l, b - t], rgb, alpha })
        }
        Op::Text(mut run, own) => {
            let clip = intersect(own, window);
            run.x += dx;
            run.y += dy;
            (clip[2] > clip[0] && clip[3] > clip[1]).then_some(Op::Text(run, [clip[0] + dx, clip[1] + dy, clip[2] + dx, clip[3] + dy]))
        }
        Op::Flc { path, chunk, x, y, clip, size, plain } => {
            let clip = intersect(clip.unwrap_or(window), window);
            let clip = match size {
                Some((w, h)) => intersect(clip, [x, y, x + w, y + h]),
                None => clip,
            };
            let inside = clip[2] > clip[0] && clip[3] > clip[1] && x < clip[2] && y < clip[3];
            let clip = Some([clip[0] + dx, clip[1] + dy, clip[2] + dx, clip[3] + dy]);
            inside.then_some(Op::Flc { path, chunk, x: x + dx, y: y + dy, clip, size, plain })
        }
    }
}


/// (Lines and colours of the game's canvases: `civ3_ui::draw`.)
pub use crate::draw::{line_points, line_runs, rgb555, shade_alpha};

/// The pixels of a line of the game's line drawer, as rectangles (x, y, w,
/// h). Measured (§10.9): along the major axis every step from the start up
/// to, not including, the larger end gets `width` pixels from
/// `j·minor/major` (rounded down, `j` counted from the start) on, towards
/// the end.
pub fn line_rects((x1, y1): (i32, i32), (x2, y2): (i32, i32), width: i32) -> Vec<[i32; 4]> {
    let (dx, dy) = (x2 - x1, y2 - y1);
    let w = width.max(1);
    if dy == 0 {
        return if dx == 0 { Vec::new() } else { vec![[x1.min(x2), y1, dx.abs(), w]] };
    }
    if dx == 0 {
        return vec![[x1, y1.min(y2), w, dy.abs()]];
    }
    let mut out = Vec::new();
    let x_major = dx.abs() >= dy.abs();
    let (major, minor) = if x_major { (dx, dy) } else { (dy, dx) };
    for j in 0..major.abs() {
        let along = if major < 0 { -1 - j } else { j };
        let off = j * minor.abs() / major.abs();
        let across = if minor < 0 { -off - (w - 1) } else { off };
        out.push(if x_major { [x1 + along, y1 + across, 1, w] } else { [x1 + across, y1 + along, w, 1] });
    }
    out
}

/// The pixels of a line of the game's line drawer as rectangles (x, y, w,
/// h) with how much of each the line covers (of 256). With `smooth`, as
/// Windows' OpenGL draws it (the renderer turns on `GL_LINE_SMOOTH` with
/// blending, 0x627710): a line along a row or column is a band `width`
/// wide centred on the pixel edge at its coordinate, so a 1-pixel line at y
/// covers half of rows y - 1 and y (measured on the Windows VM: the city
/// label frames, black at full opacity, halve what is under them on two rows
/// and columns each). Otherwise, and for slanted lines, [`line_rects`]
/// (under Wine C3X draws the lines with GDI+, measured to match it).
pub fn line_fills(from: (i32, i32), to: (i32, i32), width: i32, smooth: bool) -> Vec<([i32; 4], u32)> {
    let ((x1, y1), (x2, y2)) = (from, to);
    let straight = (x1 == x2) != (y1 == y2);
    if !smooth || !straight {
        return line_rects(from, to, width).into_iter().map(|r| (r, 256)).collect();
    }
    // The band across the line, in half pixels: [c - w, c + w) around the
    // edge at 2·c.
    let w = width.max(1);
    let band = |c: i32| -> Vec<(i32, i32, u32)> {
        let (lo, hi) = (2 * c - w, 2 * c + w);
        let mut out: Vec<(i32, i32, u32)> = Vec::new();
        for j in lo.div_euclid(2)..(hi + 1).div_euclid(2) {
            let covered = (hi.min(2 * j + 2) - lo.max(2 * j)) as u32 * 128;
            // Rows (or columns) covered alike go into one rectangle.
            match out.last_mut() {
                Some((_, n, c)) if *c == covered => *n += 1,
                _ => out.push((j, 1, covered)),
            }
        }
        out
    };
    if y1 == y2 {
        let (l, len) = (x1.min(x2), (x2 - x1).abs());
        band(y1).into_iter().map(|(y, n, c)| ([l, y, len, n], c)).collect()
    } else {
        let (t, len) = (y1.min(y2), (y2 - y1).abs());
        band(x1).into_iter().map(|(x, n, c)| ([x, t, n, len], c)).collect()
    }
}

/// `alpha` (of 255) of which `coverage` (of 256) is drawn.
pub fn covered_alpha(alpha: u8, coverage: u32) -> u8 {
    (alpha as u32 * coverage.min(256) / 256) as u8
}

/// Where an operation draws (left, top, right, bottom); text by its start
/// point only.
/// The single colour an opaque fill or key clear draws.
fn op_colour(op: &Op) -> Option<[u8; 3]> {
    match op {
        Op::Fill { rgb, .. } => Some(*rgb),
        Op::KeyClear { .. } => Some(KEY_RGB),
        _ => None,
    }
}

fn op_bounds(op: &Op) -> [i32; 4] {
    match op {
        Op::Image { source: Source::File { rect, .. } | Source::Surface { rect, .. } | Source::Indexed { rect, .. }, x, y, .. } => [*x, *y, x + rect[2], y + rect[3]],
        Op::ResizedImage { x, y, size: (w, h), clip, .. } => intersect([*x, *y, x + w, y + h], *clip),
        Op::Fill { rect: [x, y, w, h], .. } | Op::Unknown {rect:[x,y,w,h]} | Op::KeyClear {rect:[x,y,w,h]} => [*x, *y, x + w, y + h],
        Op::Text(run, _) => [run.x, run.y, run.x + 1, run.y + 1],
        Op::Flc { x, y, clip, size: Some((w, h)), .. } => {
            let bounds = [*x, *y, x + w, y + h];
            clip.map_or(bounds, |c| intersect(bounds, c))
        }
        Op::Flc { x, y, size: None, .. } => [*x, *y, x + 1, y + 1],
    }
}
/// Where an operation may draw (left, top, right, bottom), within a canvas
/// of `size` if known: generously for text (its pen is at the baseline;
/// every character as wide as the font is high) and for an animation (all
/// of its clip: its frame's size is not known here).
/// The game's measure of a text run's width (`GetTextExtentPoint32A`, as
/// the game lays its text out), where the process has one: set once by the
/// host ([`set_text_width`]).
static TEXT_WIDTH: std::sync::OnceLock<fn(&TextRun) -> Option<i32>> = std::sync::OnceLock::new();

/// Gives text bounds the game's measure of each run (see [`visible_bounds`]).
pub fn set_text_width(width: fn(&TextRun) -> Option<i32>) {
    let _ = TEXT_WIDTH.set(width);
}

fn visible_bounds(op: &Op, size: Option<(i32, i32)>) -> [i32; 4] {
    let canvas = size.map_or(ALL, |(w, h)| [0, 0, w, h]);
    let bounds = match op {
        Op::Text(run, clip) => {
            let h = run.height.abs().max(1);
            // The game's width and what a glyph may reach past its advance
            // (italics, bold); unmeasured, a full height per character
            // (wider than any face draws). Too wide, a run the game clears
            // all of seems to reach past the clear: a copy of it, clipped
            // to the rest, stays at every redraw (the info box's lines,
            // cleared up to 5 pixels before the screen's edge, piled up
            // with every turn).
            let w = TEXT_WIDTH.get().and_then(|width| width(run)).map_or_else(|| h.saturating_mul(run.text.chars().count() as i32), |w| w.saturating_add(h / 2));
            // (Lucida Sans: ascent about the height, descent a fifth.)
            intersect([run.x, run.y - h, run.x.saturating_add(w), run.y + h / 4 + 1], *clip)
        }
        Op::Flc { x, y, clip, size: Some((w, h)), .. } => {
            let bounds = [*x, *y, x + w, y + h];
            clip.map_or(bounds, |c| intersect(bounds, c))
        }
        Op::Flc { clip, size: None, .. } => clip.unwrap_or(ALL),
        op => op_bounds(op),
    };
    intersect(bounds, canvas)
}

/// Which of `ops` (oldest first) still show: false for one whose `bounds`
/// lie entirely under `opaque` operations drawn after it (their bounds
/// together). Nothing empty counts as covered.
fn shown_ops<O: std::borrow::Borrow<Op>>(ops: &[O], bounds: impl Fn(&Op) -> [i32; 4], opaque: impl Fn(&Op) -> bool) -> Vec<bool> {
    let mut cover = display_list::Cover::default();
    let mut shown = vec![true; ops.len()];
    for (i, op) in ops.iter().enumerate().rev() {
        let op = op.borrow();
        let b = bounds(op);
        if b[2] > b[0] && b[3] > b[1] && cover.covers(b) {
            shown[i] = false;
            continue;
        }
        if cover.len() < MAX_COVER && b[2] > b[0] && b[3] > b[1] && opaque(op) {
            cover.push(b);
        }
    }
    shown
}

/// Whether the rectangles in `cover` together cover `rect` (giving up,
/// false, once what is left of it is in more than [`MAX_FRAGMENTS`]).
fn covered(rect: [i32; 4], cover: impl IntoIterator<Item = [i32; 4]>) -> bool {
    let mut left = vec![rect];
    for c in cover {
        left = left.into_iter().flat_map(|r| subtract(r, c)).collect();
        if left.is_empty() {
            return true;
        }
        if left.len() > MAX_FRAGMENTS {
            return false;
        }
    }
    false
}

fn intersect(a: [i32; 4], b: [i32; 4]) -> [i32; 4] {
    [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])]
}

/// A resolved canvas operation on the screen.
fn screen_draw(op: Op, (ox, oy): (i32, i32), clip: [i32; 4]) -> Option<ScreenDraw> {
    match op {
        Op::Unknown {..} | Op::KeyClear {..} => None,
        Op::Image { source: Source::File { retained,path, rect, mask, palette, opacity }, x, y, keyed } => {
            Some(ScreenDraw::Image { retained,path, rect, x: x + ox, y: y + oy, keyed, clip, mask, palette, opacity })
        }
        Op::Image { source: Source::Surface { image, rect }, x, y, .. } => {
            Some(ScreenDraw::Surface { image, rect, x: x + ox, y: y + oy, clip, size: (rect[0] + rect[2], rect[1] + rect[3]) })
        }
        Op::ResizedImage { source: Source::File { retained,path, rect, mask, palette, opacity }, x, y, size, sample_step, keyed, clip: own } => {
            let clip = intersect(clip, [own[0] + ox, own[1] + oy, own[2] + ox, own[3] + oy]);
            Some(ScreenDraw::ResizedImage { retained,path, rect, x: x + ox, y: y + oy, size, sample_step, keyed, clip, mask, palette, opacity })
        }
        Op::Image { source: Source::Indexed { retained,path, rect, palette, indices }, x, y, .. } => {
            Some(ScreenDraw::Indexed { retained,path, rect, x: x + ox, y: y + oy, clip, palette, indices })
        }
        Op::ResizedImage { source: Source::Indexed { retained,path, rect, palette, mut indices }, x, y, size, sample_step, clip: own, .. } => {
            let clip = intersect(clip, [own[0] + ox, own[1] + oy, own[2] + ox, own[3] + oy]);
            indices.resize = Some(menu::screen::IndexedResize { size: (size.0 as u32, size.1 as u32), sample_step });
            Some(ScreenDraw::Indexed { retained,path, rect, x: x + ox, y: y + oy, clip, palette, indices })
        }
        Op::ResizedImage { source: Source::Surface { .. }, .. } => None,
        Op::Fill { rect: [x, y, w, h], rgb, alpha } => Some(ScreenDraw::Fill { rect: [x + ox, y + oy, w, h], rgb, alpha, clip }),
        Op::Text(mut run, own) => {
            let clip = intersect(clip, [own[0].saturating_add(ox), own[1].saturating_add(oy), own[2].saturating_add(ox), own[3].saturating_add(oy)]);
            if clip[0] >= clip[2] || clip[1] >= clip[3] { return None; }
            run.x += ox;
            run.y += oy;
            Some(ScreenDraw::Text { run, clip })
        }
        Op::Flc { path, chunk, x, y, clip: own, size, plain } => {
            let clip = own.map_or(clip, |c| intersect(clip, [c[0] + ox, c[1] + oy, c[2] + ox, c[3] + oy]));
            Some(ScreenDraw::Flc { path, chunk, x: x + ox, y: y + oy, clip, size, plain })
        }
    }
}

/// A canvas's clip rectangle `clip` for what is drawn onto it, unless it is
/// just `dirty`, the rectangle of the back buffer a paint or present is
/// updating: no clip then (see `ui_trace`). A framed form inside another
/// (e.g. a list box's scroll bar in a popup) is clipped to its parent's
/// rectangle within that one: kept so, in a partial paint a little too
/// much.
pub fn content_clip(clip: Option<[i32; 4]>, dirty: Option<[i32; 4]>) -> Option<[i32; 4]> {
    if clip.is_some() && clip == dirty { None } else { clip }
}

/// Uniform sprite opacity passed as the raw bits of a C `float`.
/// Invalid/nonpositive values draw nothing; values above one are opaque.
pub fn sprite_opacity(bits: u32) -> u8 {
    let opacity = f32::from_bits(bits);
    if opacity.is_nan() { 0 } else { (opacity.clamp(0.0, 1.0) * 255.0).round() as u8 }
}

/// How the game's blits that do not just colour-key a sprite treat its
/// palette indices, as [`Source::Indexed`] rules ([X]: jgl.dll and the exe
/// read with capstone, PCGames).
pub mod indices {
    use menu::screen::Indices;

    /// The levels, in sixteenths, of the game's shadow blend tables
    /// (`[0x73D9F0]`, built by 0x403D40: four tables of 32768 RGB555
    /// entries, each channel `c` to `floor(c·k/16)`). Resource, airfield,
    /// outpost and radar shadows go through them.
    pub const SHADOW_LEVELS: [u8; 4] = [8, 10, 12, 14];

    /// The darkening levels of the shade and smoke tables (`[0x9C7304]`,
    /// 0x6283A0): level `j` of 0..14 is `j + 1` sixteenths.
    pub const SHADE_LEVELS: [u8; 15] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];

    /// The blend blit (`Sprite::draw_blend` 0x5F8620, its scaled wrapper
    /// 0x5F8560; jgl 0x100141E0) through a set of tables of `levels`: an
    /// index `i` below 254 replaces the pixel under it by entry
    /// `(i − 248) << 15 | pixel` of the tables, so 248 picks the first
    /// table, 249 the second, and so on; 254 and 255 are not drawn. (Other
    /// indices reach beyond the tables: not drawn here.)
    pub fn blend(levels: &[u8]) -> Indices {
        Indices { transparent: Vec::new(), shade: (248..254).zip(levels.iter().copied()).collect(), ..Default::default() }
    }

    /// The shade blit (0x5F8760 and its scaled 0x5F86A0; jgl's sprite slot
    /// +0x84, 0x10014DB0 for an 8-bit sprite) through a set of tables of
    /// `levels`: index 0 is black, an index `i` of 1..=15 replaces the
    /// pixel under it by entry `(i − 1) << 15 | pixel` of the tables (level
    /// `i − 1`), and no other index is drawn (254 and 255, and 16..253 too).
    /// (Indices beyond the tables: not drawn here.)
    pub fn shade_blit(levels: &[u8]) -> Indices {
        let mut shade = vec![(0, 0)];
        shade.extend((1..=15).zip(levels.iter().copied()));
        Indices { transparent: Vec::new(), shade, ..Default::default() }
    }

    /// The colours of a colour-table blit (`Sprite_draw_with_color_table`
    /// 0x5F87E0 through the shade tables; jgl 0x10015BF1): indices below
    /// 224 in the table's colours, 224..239 translucent smoke (drawn by
    /// [`colored_smoke`]), 240..254 shades ([`colored_shades`]), 255 not drawn. `blank`:
    /// indices the game turned into 255 before it cut the sprite.
    pub fn colored(blank: &[u8]) -> Indices {
        let mut transparent: Vec<u8> = blank.iter().copied().filter(|&i| i < 224).collect();
        transparent.sort_unstable();
        transparent.dedup();
        transparent.extend(224..=255);
        Indices { transparent, shade: Vec::new(), ..Default::default() }
    }

    /// The native translucent ramp, using the actual asset palette. Its
    /// non-filler colours retain their source palette index as /256 alpha.
    pub fn colored_smoke() -> Indices {
        Indices { transparent: (0..=255).collect(), palette_alpha: Some(menu::screen::PaletteAlpha {
            source: "Art/ExplosionPalette.pcx".into(), first: 224, count: 16, skip: [0, 0, 255],
        }), ..Default::default() }
    }

    /// The shades of a colour-table blit: index `i` of 240..254 darkens to
    /// `(i − 239)/16` (level `i − 240`).
    pub fn colored_shades() -> Indices {
        Indices { transparent: Vec::new(), shade: (240..=254).zip(SHADE_LEVELS).collect(), ..Default::default() }
    }

    /// The indices the game turns into 255 in `path` before it cuts its
    /// sprites: 0 and 1 of `Territory.pcx` (its loader, 0x4C6A9A..0x4C6B0C,
    /// docs §3.1), the filler of the border diamonds.
    pub fn blank(_path: &str) -> &'static [u8] { &[] }
}

/// The campaign record screen (the title's campaigns: its board
/// `Art/Advisors/CampRecBG.pcx`, vtable 0x668DD8). Its draw (0x4AA270)
/// puts the board in the middle of the window ((window − board) / 2,
/// 0x4AA2A9) and its rows there (0x4AA420), but the heading ("C A M P A I
/// G N S") centred in this rectangle of the canvas (0x4AA34E), without the
/// board's offset: in a window larger than the board it lands off it.
pub const CAMPAIGN_RECORD: u32 = 0x66_8DD8;
const CAMPAIGN_HEADING: [i32; 4] = [0xF7, 0x1A, 0x309, 0x34];

/// The campaign record's heading drawn on its board, where a window of
/// the board's size shows it: moved by the board's offset (`draws` are the
/// form's, the form at `origin`).
fn campaign_heading_on_board(draws: &mut [ScreenDraw], origin: (i32, i32)) {
    let board = draws.iter().find_map(|d| match d {
        ScreenDraw::Image { path, x, y, .. } if path.rsplit(['/', '\\']).next().is_some_and(|n| n.eq_ignore_ascii_case("CampRecBG.pcx")) => Some((x - origin.0, y - origin.1)),
        _ => None,
    });
    let Some((bx, by)) = board.filter(|&b| b != (0, 0)) else { return };
    let [l, t, r, b] = CAMPAIGN_HEADING;
    for d in draws.iter_mut() {
        if let ScreenDraw::Text { run, .. } = d {
            let (x, y) = (run.x - origin.0, run.y - origin.1);
            if (l..=r).contains(&x) && (t..=b).contains(&y) {
                run.x += bx;
                run.y += by;
            }
        }
    }
}

#[cfg(test)]
mod occlusion_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn composite(canvas: u32, origin: (i32, i32), size: (i32, i32)) -> Event {
        Event::Composite { canvas, vtable: 1, origin, size, clip: [0, 0, 1024, 768], keyed: false }
    }

    #[test]
    fn a_keyed_canvas_is_drawn_where_its_topmost_draw_is_not_a_key_clear() {
        let mut m = UiModel::new(vec![], vec![]);
        assert_eq!(m.drawn_at(40, 1, 1), None, "nothing known of the canvas");
        m.apply(Event::Size { image: 40, size: (200, 100) });
        m.apply(Event::Fill { canvas: 40, rect: [0, 0, 200, 100], rgb: KEY_RGB, alpha: 255, clip: None });
        assert_eq!(m.drawn_at(40, 50, 50), Some(false), "cleared to the key");
        // A panel along the bottom, and a picture above it.
        m.apply(Event::Fill { canvas: 40, rect: [0, 60, 200, 40], rgb: [10, 20, 30], alpha: 255, clip: None });
        m.apply(Event::Loaded { image: 10, path: "art\\panel.pcx".into(), size: (30, 20) });
        m.apply(Event::Sliced { sprite: 20, image: 10, rect: [0, 0, 30, 20] });
        m.apply(Event::Blit { sprite: 20, canvas: 40, x: 100, y: 30, clip: None, palette: None });
        assert_eq!(m.drawn_at(40, 5, 70), Some(true));
        assert_eq!(m.drawn_at(40, 110, 35), Some(true), "the picture's rectangle");
        assert_eq!(m.drawn_at(40, 5, 30), Some(false));
        // A hole cleared to the key in the panel takes nothing.
        m.apply(Event::Fill { canvas: 40, rect: [20, 70, 10, 10], rgb: KEY_RGB, alpha: 255, clip: None });
        assert_eq!(m.drawn_at(40, 25, 75), Some(false));
        assert_eq!(m.drawn_at(40, 35, 75), Some(true));
        // A writer the model cannot show draws nothing the viewer shows.
        m.unanswered_in(40, [0, 0, 200, 50]);
        assert_eq!(m.drawn_at(40, 5, 30), Some(false));
        assert_eq!(m.drawn_at(40, 110, 35), Some(true), "the picture under it still shows");
        // An animation draws within its clip only (its frame's size is
        // not known): a unit in an info panel takes no point elsewhere.
        m.apply(Event::FlcLoaded { flic: 5, path: "Art\\Units\\Settler\\settDefault.flc".into() });
        m.apply(Event::FlcBlit { flic: 5, chunk: 33, canvas: 40, x: 150, y: 5, clip: Some([140, 0, 200, 20]), size: None, plain: false });
        assert_eq!(m.drawn_at(40, 160, 10), Some(true));
        assert_eq!(m.drawn_at(40, 5, 10), Some(false));
    }

    #[test]
    fn native_loading_label_keeps_complementary_clips_at_zero_partial_and_complete() {
        for boundary in [0, 37, 100] {
            let mut m = UiModel::new(vec![], vec![]);
            m.apply(Event::Size { image: 40, size: (100, 24) });
            let mut white = text(10, 18, "Loading 50%");
            white.color = [255; 3];
            let mut blue = white.clone();
            blue.color = [0, 0, 255];
            for (run, clip) in [(white, [0, 0, boundary, 24]), (blue, [boundary, 0, 100, 24])] {
                m.apply(Event::TextClipped { canvas: 40, run, clip });
            }
            // A native copy followed by a form composition moves both clip
            // edges, even when the pen starts outside its draw's clip.
            m.apply(Event::Copy { from: 40, src: [0, 0, 100, 24], canvas: 300, x: 20, y: 30, keyed: false });
            m.apply(Event::PaintBegin);
            m.apply(composite(300, (100, 200), (200, 100)));
            m.apply(Event::PaintEnd);
            let draws = m.frame().draws;
            let expected = [(boundary > 0, [255; 3], [120, 230, 120 + boundary, 254]),
                (boundary < 100, [0, 0, 255], [120 + boundary, 230, 220, 254])];
            let mut seen = draws.iter();
            for (visible, color, wanted_clip) in expected {
                if !visible { continue; }
                let Some(ScreenDraw::Text { run, clip }) = seen.next() else { panic!("missing native clipped label at {boundary}") };
                assert_eq!(run.color, color);
                assert_eq!((run.x, run.y), (130, 248));
                assert_eq!(*clip, wanted_clip);
            }
            assert!(seen.next().is_none());
        }
    }

    #[test]
    fn native_menu_text_copy_keeps_crossing_glyphs_and_clips_overflow() {
        let mut m = UiModel::new(vec![], vec![]);
        m.apply(Event::TextClipped { canvas: 40, run: text(5, 18, "A long menu label"), clip: [0, 0, 200, 200] });
        m.apply(Event::TextClipped { canvas: 40, run: text(5, 118, "An offscreen list row"), clip: [0, 0, 200, 200] });
        m.apply(Event::Copy { from: 40, src: [12, 0, 28, 24], canvas: 300, x: 100, y: 50, keyed: false });
        m.apply(Event::PaintBegin);
        m.apply(composite(300, (20, 30), (200, 100)));
        m.apply(Event::PaintEnd);
        let frame = m.frame();
        let [ScreenDraw::Text { run, clip }] = frame.draws.as_slice() else { panic!("the glyph crossing the copy's left edge must remain") };
        assert_eq!((run.x, run.y), (113, 98));
        assert_eq!(*clip, [120, 80, 148, 104]);
        assert_eq!(run.text, "A long menu label");
        let snapshot = m.snapshot();
        assert_eq!(snapshot.frame(), frame);
    }

    #[test]
    fn a_canvas_shows_its_topmost_pixel_for_the_keyed_hit_test() {
        let mut m = UiModel::new(vec![], vec![]);
        m.apply(Event::Size { image: 300, size: (40, 40) });
        m.apply(Event::Fill { canvas: 300, rect: [0, 0, 40, 40], rgb: KEY_RGB, alpha: 255, clip: None });
        m.apply(Event::Fill { canvas: 300, rect: [0, 0, 10, 10], rgb: [0, 0, 0], alpha: 255, clip: None });
        m.apply(Event::Loaded { image: 10, path: "Art/a.pcx".into(), size: (100, 50) });
        m.apply(Event::Sliced { sprite: 20, image: 10, rect: [5, 6, 30, 20] });
        m.apply(Event::Blit { sprite: 20, canvas: 300, x: 7, y: 8, clip: None, palette: None });
        // The file: its pixel (x, y) is opaque red where x is even.
        let file = |path: &str, x: i32, _y: i32, keyed: bool| {
            assert_eq!(path, "Art/a.pcx");
            Some((x % 2 == 0 || !keyed).then_some([255, 0, 0]))
        };
        assert_eq!(m.shown_at(300, 30, 30, &file), Shown::Nothing, "cleared to the key: nothing drawn");
        assert_eq!(m.shown_at(300, 2, 2, &file), Shown::Rgb([0, 0, 0]));
        // (7, 8) is the file's (5, 6): see-through, the fill below shows.
        assert_eq!(m.shown_at(300, 7, 8, &file), Shown::Rgb([0, 0, 0]));
        assert_eq!(m.shown_at(300, 8, 8, &file), Shown::Rgb([255, 0, 0]));
        assert_eq!(m.shown_at(300, 20, 20, &|_: &str, _, _, _| None), Shown::Unknown);
        assert_eq!(m.shown_at(301, 0, 0, &file), Shown::NotMirrored);
        // A copy of a surface the game draws itself: drawn.
        m.add_generated(500);
        m.apply(Event::Size { image: 500, size: (20, 20) });
        m.apply(Event::Copy { from: 500, src: [0, 0, 20, 20], canvas: 300, x: 20, y: 20, keyed: false });
        assert_eq!(m.shown_at(300, 25, 25, &file), Shown::Unknown);
    }

    #[test]
    fn blits_reach_the_screen_through_their_form() {
        let mut m = UiModel::new(vec![], vec![]);
        m.apply(Event::Loaded { image: 10, path: "Art/a.pcx".into(), size: (100, 50) });
        m.apply(Event::Sliced { sprite: 20, image: 10, rect: [5, 6, 30, 20] });
        m.apply(Event::Blit { sprite: 20, canvas: 300, x: 7, y: 8, clip: None, palette: None });
        m.apply(Event::Cleared { image: 10 });
        m.apply(Event::PaintBegin);
        m.apply(composite(300, (100, 200), (40, 40)));
        m.apply(Event::PaintEnd);
        assert_eq!(
            m.frame().draws,
            vec![ScreenDraw::Image { retained:None,path: "Art/a.pcx".into(), rect: [5, 6, 30, 20], x: 107, y: 208, keyed: true, clip: [100, 200, 140, 240], mask: None, palette: None, opacity: 255 }]
        );
    }

    #[test]
    fn resized_sprites_keep_source_pixels_and_blending_through_clipped_copies() {
        let mut m = UiModel::new(vec![], vec![]);
        let palette = menu::screen::PaletteFrom { image: "Art/colors.pcx".into(), first: 16, count: 32 };
        let source = Source::File { retained:None,
            path: "Art/resource.pcx".into(), rect: [5, 6, 30, 20],
            mask: Some(Mask { retained:None,premultiplied:false,path: "Art/mask.pcx".into(), at: (8, 10) }),
            palette: Some(menu::screen::PaletteFrom { image: "old.pcx".into(), first: 0, count: 16 }), opacity: 128,
        };
        m.sprites.insert(20, source.clone());
        m.apply(Event::Copied { sprite: 21, source: 20 });
        m.apply(Event::ResizedBlit { sprite: 21, canvas: 40, x: 7, y: 8, size: (13, 7), sample_step: [151236, 187245], clip: Some([12, 11, 21, 14]), palette: Some(palette.clone()), indices: None });
        m.apply(Event::Copy { from: 40, src: [10, 10, 9, 5], canvas: 300, x: 100, y: 50, keyed: false });
        m.apply(Event::Reset { sprite: 21 });
        m.apply(Event::Cleared { image: 40 });
        m.apply(Event::PaintBegin);
        m.apply(composite(300, (200, 100), (200, 100)));
        m.apply(Event::PaintEnd);
        assert_eq!(m.frame().draws, vec![ScreenDraw::ResizedImage { retained:None,
            path: "Art/resource.pcx".into(), rect: [5, 6, 30, 20], x: 297, y: 148, size: (13, 7), sample_step: [151236, 187245],
            keyed: true, clip: [302, 151, 309, 154],
            mask: Some(Mask { retained:None,premultiplied:false,path: "Art/mask.pcx".into(), at: (8, 10) }), palette: Some(palette), opacity: 128,
        }]);
        assert_eq!(m.sprite_source(20), Some(&source), "per-draw palette must not change the retained sprite");
    }

    #[test]
    fn scrolling_resized_icons_preserves_the_original_resize_and_sample_phase() {
        let mut m = UiModel::new(vec![], vec![]);
        m.apply(Event::Loaded { image: 10, path: "Art/icon.pcx".into(), size: (20, 20) });
        m.apply(Event::Sliced { sprite: 20, image: 10, rect: [8, 4, 9, 5] });
        m.apply(Event::ResizedBlit { sprite: 20, canvas: 300, x: 2, y: 3, size: (5, 3), sample_step: [117964, 109226], clip: None, palette: None, indices: None });
        m.apply(Event::Copy { from: 300, src: [4, 3, 2, 3], canvas: 300, x: 20, y: 30, keyed: false });
        m.apply(Event::PaintBegin);
        m.apply(composite(300, (100, 200), (100, 100)));
        m.apply(Event::PaintEnd);
        assert!(matches!(&m.frame().draws[..], [
            ScreenDraw::ResizedImage { rect: [8, 4, 9, 5], x: 102, y: 203, size: (5, 3), sample_step: [117964, 109226], clip: [102, 203, 107, 206], .. },
            ScreenDraw::ResizedImage { rect: [8, 4, 9, 5], x: 118, y: 230, size: (5, 3), sample_step: [117964, 109226], clip: [120, 230, 122, 233], .. },
        ]));
        // An opaque fill of just the copied visible region removes that
        // operation even though its original resized rectangle is larger.
        m.apply(Event::Fill { canvas: 300, rect: [20, 30, 2, 3], rgb: [1, 2, 3], alpha: 255, clip: None });
        assert_eq!(m.canvases[&300].iter().filter(|op| matches!(op, Op::ResizedImage { .. })).count(), 1);
    }

    #[test]
    fn resized_file_blits_reject_empty_or_invisible_draws_and_unsupported_surfaces() {
        let mut m = UiModel::new(vec![], vec![]);
        m.apply(Event::Loaded { image: 10, path: "Art/icon.pcx".into(), size: (20, 20) });
        m.apply(Event::Sliced { sprite: 20, image: 10, rect: [0, 0, 9, 5] });
        m.apply(Event::Sliced { sprite: 21, image: 99, rect: [0, 0, 9, 5] });
        for (sprite, size, clip) in [(20, (0, 3), None), (20, (5, -1), None), (20, (5, 3), Some([10, 10, 20, 20])), (21, (5, 3), None), (22, (5, 3), None)] {
            m.apply(Event::ResizedBlit { sprite, canvas: 300, x: 0, y: 0, size, sample_step: [117964, 109226], clip, palette: None, indices: None });
        }
        assert_eq!(m.stats(), (0, 0, 0));
        for _ in 0..100 {
            m.apply(Event::ResizedBlit { sprite: 20, canvas: 300, x: 0, y: 0, size: (5, 3), sample_step: [117964, 109226], clip: None, palette: None, indices: None });
        }
        assert_eq!(m.stats(), (1, 1, 0), "repeated opaque icon redraws must not grow the display list");
    }

    #[test]
    fn resized_index_rules_survive_copied_clips_without_restarting_sampling() {
        let mut m = UiModel::new(vec![], vec![]);
        m.apply(Event::Loaded { image: 10, path: "Art/shadow.pcx".into(), size: (32, 32) });
        m.apply(Event::Sliced { sprite: 20, image: 10, rect: [8, 4, 9, 5] });
        let rules = indices::blend(&indices::SHADOW_LEVELS);
        m.apply(Event::ResizedBlit { sprite: 20, canvas: 40, x: 2, y: 3, size: (5, 3), sample_step: [117964, 109226], clip: Some([4, 3, 7, 6]), palette: None, indices: Some(rules.clone()) });
        m.apply(Event::Copy { from: 40, src: [4, 3, 3, 3], canvas: 300, x: 100, y: 200, keyed: true });
        m.apply(Event::PaintBegin);
        m.apply(composite(300, (10, 20), (200, 250)));
        m.apply(Event::PaintEnd);
        let expected = menu::screen::Indices { resize: Some(menu::screen::IndexedResize { size: (5, 3), sample_step: [117964, 109226] }), ..rules };
        assert!(matches!(&m.frame().draws[..], [ScreenDraw::Indexed { rect: [8, 4, 9, 5], x: 108, y: 220, clip: [110, 220, 113, 223], indices, .. }] if *indices == expected));
    }

    #[test]
    fn keyed_overlay_smoke_keeps_lower_backing_and_prior_local_draws_in_order() {
        let mut m = UiModel::new(vec![], vec![]);
        m.apply(Event::Loaded { image: 10, path: "Art/smoke.pcx".into(), size: (8, 8) });
        m.apply(Event::Sliced { sprite: 20, image: 10, rect: [0, 0, 8, 8] });
        m.apply(Event::Fill { canvas: 100, rect: [0, 0, 8, 8], rgb: [40, 80, 120], alpha: 255, clip: None });
        m.apply(Event::Fill { canvas: 200, rect: [0, 0, 8, 8], rgb: KEY_RGB, alpha: 255, clip: None });
        m.apply(Event::Fill { canvas: 200, rect: [0, 0, 4, 8], rgb: [160, 120, 80], alpha: 255, clip: None });
        m.apply(Event::IndexedBlit { sprite: 20, canvas: 200, x: 0, y: 0, clip: None, palette: None, indices: indices::colored_smoke() });
        m.apply(Event::PaintBegin);
        m.apply(composite(100, (0, 0), (8, 8)));
        m.apply(Event::Composite { canvas: 200, vtable: 2, origin: (0, 0), size: (8, 8), clip: [0, 0, 8, 8], keyed: true });
        m.apply(Event::PaintEnd);
        assert!(matches!(&m.frame().draws[..], [ScreenDraw::Fill { rgb: [40, 80, 120], .. }, ScreenDraw::Fill { rgb: [160, 120, 80], .. }, ScreenDraw::Indexed { indices, .. }] if indices.palette_alpha.is_some()));
        // The native JGL loop reads destination unless it is0x7c1f;
        // dropping the key clear exposes the backing underneath that half.
        assert!(!m.frame().draws.iter().any(|d| matches!(d, ScreenDraw::Fill { rgb, .. } if *rgb == KEY_RGB)));
    }

    #[test]
    fn shadows_and_colour_table_sprites_keep_their_index_rules_through_clipped_canvas_copies() {
        let mut m = UiModel::new(vec![], vec![]);
        m.apply(Event::Loaded { image: 10, path: "Art/resources_shadows.pcx".into(), size: (300, 300) });
        m.apply(Event::Loaded { image: 11, path: "Art\\Terrain\\Territory.pcx".into(), size: (256, 288) });
        m.apply(Event::Sliced { sprite: 20, image: 10, rect: [51, 151, 48, 49] });
        m.apply(Event::Sliced { sprite: 21, image: 11, rect: [61, 75, 67, 40] });
        let shadow = indices::blend(&indices::SHADOW_LEVELS);
        assert_eq!(shadow.shade, vec![(248, 8), (249, 10), (250, 12), (251, 14)]);
        let colors = indices::colored(indices::blank("Art\\Terrain\\Territory.pcx"));
        assert_eq!(colors.transparent[..3], [224, 225, 226]);
        assert_eq!(colors.transparent.len(), 32);
        assert!(indices::blank("Art/Units/units_32.pcx").is_empty());
        assert!(indices::blank("art/Advisors/foreignTAB.PCX").is_empty());
        assert_eq!(indices::colored_shades().shade[9], (249, 10));
        assert!(indices::blank("Art/Terrain/xtgc.pcx").is_empty());
        let owner = menu::screen::PaletteFrom { image: "Art/Units/Palettes/ntp03.pcx".into(), first: 64, count: 2 };
        m.apply(Event::IndexedBlit { sprite: 20, canvas: 40, x: 104, y: 31, clip: None, palette: None, indices: shadow.clone() });
        m.apply(Event::IndexedBlit { sprite: 21, canvas: 40, x: 125, y: -12, clip: Some([0, 0, 256, 173]), palette: Some(owner.clone()), indices: colors.clone() });
        // The same shadow again darkens again: both stay.
        m.apply(Event::IndexedBlit { sprite: 20, canvas: 40, x: 104, y: 31, clip: None, palette: None, indices: shadow.clone() });
        m.apply(Event::Copy { from: 40, src: [0, 0, 256, 173], canvas: 300, x: 0, y: 0, keyed: false });
        m.apply(Event::PaintBegin);
        m.apply(composite(300, (768, 517), (256, 173)));
        m.apply(Event::PaintEnd);
        let clip = [768, 517, 1024, 690];
        assert_eq!(m.frame().draws, vec![
            ScreenDraw::Indexed { retained:None,path: "Art/resources_shadows.pcx".into(), rect: [51, 151, 48, 49], x: 872, y: 548, clip, palette: None, indices: shadow.clone() },
            ScreenDraw::Indexed { retained:None,path: "Art\\Terrain\\Territory.pcx".into(), rect: [61, 87, 67, 28], x: 893, y: 517, clip, palette: Some(owner), indices: colors },
            ScreenDraw::Indexed { retained:None,path: "Art/resources_shadows.pcx".into(), rect: [51, 151, 48, 49], x: 872, y: 548, clip, palette: None, indices: shadow },
        ]);
    }

    #[test]
    fn indexed_blits_inherit_sprite_palette_unless_the_call_overrides_it() {
        let mut m = UiModel::new(vec![], vec![]);
        let owner = menu::screen::PaletteFrom { image: "ntp03.pcx".into(), first: 64, count: 2 };
        let override_palette = menu::screen::PaletteFrom { image: "ntp04.pcx".into(), first: 64, count: 2 };
        m.sprites.insert(20, Source::File { retained:None, path: "Territory.pcx".into(), rect: [0, 0, 20, 20], mask: None, palette: Some(owner.clone()), opacity: 255 });
        for (x, palette) in [(0, None), (30, Some(override_palette.clone()))] {
            m.apply(Event::IndexedBlit { sprite: 20, canvas: 300, x, y: 0, clip: None, palette, indices: indices::colored(&[0, 1]) });
        }
        m.apply(Event::PaintBegin);
        m.apply(composite(300, (0, 0), (100, 100)));
        m.apply(Event::PaintEnd);
        let palettes = m.frame().draws.iter().filter_map(|draw| match draw {
            ScreenDraw::Indexed { palette, .. } => palette.clone(),
            _ => None,
        }).collect::<Vec<_>>();
        assert_eq!(palettes, [owner, override_palette]);
    }

    #[test]
    fn fading_file_sprites_keep_opacity_through_clipped_canvas_copies() {
        let mut m = UiModel::new(vec![], vec![]);
        m.apply(Event::Loaded { image: 10, path: "Art/bubble.pcx".into(), size: (100, 50) });
        m.apply(Event::Sliced { sprite: 20, image: 10, rect: [0, 0, 100, 50] });
        m.apply(Event::OpacityBlit { sprite: 20, canvas: 40, x: 2, y: 3, clip: None, palette: None, opacity: 128 });
        m.apply(Event::Copy { from: 40, src: [8, 8, 10, 10], canvas: 300, x: 20, y: 30, keyed: false });
        m.apply(Event::PaintBegin);
        m.apply(composite(300, (100, 200), (100, 100)));
        m.apply(Event::PaintEnd);
        assert!(matches!(&m.frame().draws[..], [ScreenDraw::Image { rect: [6, 5, 10, 10], x: 120, y: 230, opacity: 128, .. }]));
        for (value, expected) in [(0.0_f32, 0), (0.5, 128), (1.0, 255), (-1.0, 0), (2.0, 255), (f32::NAN, 0)] {
            assert_eq!(sprite_opacity(value.to_bits()), expected);
        }
    }

    #[test]
    fn closed_forms_release_snapshots_without_changing_presented_pixels() {
        let mut m = UiModel::new(vec![], vec![]).with_screen(999);
        for canvas in 300..400 {
            m.apply(Event::Text { canvas, run: text(1, 10, "Retained") });
            m.apply(Event::PaintBegin);
            m.apply(composite(canvas, (0, 0), (100, 100)));
            m.apply(Event::CompositeEnd);
            m.apply(Event::PaintEnd);
            assert_eq!(m.presented.len(), 1);
            m.apply(Event::Present { rect: None });
            m.apply(Event::Cleared { image: canvas });
        }
        let shown = m.shown_frame();
        m.apply(Event::PaintBegin);
        m.apply(Event::PaintEnd);
        assert!(m.presented.is_empty());
        assert_eq!(m.shown_frame(), shown);
        m.apply(Event::Present { rect: None });
        assert!(m.shown_frame().draws.is_empty());
    }

    #[test]
    fn copying_an_empty_sprite_does_not_keep_the_previous_image() {
        let mut m = UiModel::new(vec![], vec![]);
        m.apply(Event::Loaded { image: 10, path: "Art/a.pcx".into(), size: (10, 10) });
        m.apply(Event::Sliced { sprite: 20, image: 10, rect: [0, 0, 10, 10] });
        m.apply(Event::Copied { sprite: 20, source: 12345 });
        m.apply(Event::Blit { sprite: 20, canvas: 300, x: 0, y: 0, clip: None, palette: None });
        m.apply(Event::PaintBegin);
        m.apply(composite(300, (0, 0), (10, 10)));
        m.apply(Event::PaintEnd);
        assert!(m.frame().draws.is_empty());
    }

    #[test]
    fn a_leader_heads_next_frame_replaces_the_last() {
        // The head is drawn onto its own image, which the form copies.
        let mut m = UiModel::new(vec![], vec![]);
        m.apply(Event::FlcLoaded { flic: 5, path: "Art/Flics/Al_01.FLC".into() });
        for chunk in [3, 4] {
            m.apply(Event::FlcBlit { flic: 5, chunk, canvas: 40, x: 0, y: 0, clip: None, size: None, plain: true });
        }
        m.apply(Event::Copy { from: 40, src: [0, 0, 200, 240], canvas: 300, x: 411, y: 59, keyed: false });
        m.apply(Event::PaintBegin);
        m.apply(composite(300, (0, 0), (1920, 1080)));
        m.apply(Event::PaintEnd);
        assert_eq!(
            m.frame().draws,
            vec![ScreenDraw::Flc { path: "Art/Flics/Al_01.FLC".into(), chunk: 4, x: 411, y: 59, clip: [411, 59, 611, 299], size: None, plain: true }]
        );
    }

    #[test]
    fn a_canvas_being_repainted_shows_what_it_showed() {
        // The game clears a form's canvas and draws it again before it
        // puts it on the screen: until then the screen shows the old one.
        let mut m = UiModel::new(vec![], vec![]);
        m.apply(Event::Size { image: 300, size: (10, 10) });
        m.apply(Event::Fill { canvas: 300, rect: [0, 0, 10, 10], rgb: [1, 1, 1], alpha: 255, clip: None });
        m.apply(Event::Fill { canvas: 300, rect: [2, 2, 3, 3], rgb: [7, 7, 7], alpha: 255, clip: None });
        m.apply(Event::PaintBegin);
        m.apply(composite(300, (0, 0), (10, 10)));
        m.apply(Event::PaintEnd);
        let before = m.frame().draws;
        assert_eq!(before.len(), 2);
        m.apply(Event::Fill { canvas: 300, rect: [0, 0, 10, 10], rgb: [1, 1, 1], alpha: 255, clip: None });
        assert_eq!(m.frame().draws, before);
        m.apply(Event::Fill { canvas: 300, rect: [4, 4, 3, 3], rgb: [8, 8, 8], alpha: 255, clip: None });
        m.apply(composite(300, (0, 0), (10, 10)));
        assert_eq!(m.frame().draws.last(), Some(&ScreenDraw::Fill { rect: [4, 4, 3, 3], rgb: [8, 8, 8], alpha: 255, clip: [0, 0, 10, 10] }));
    }

    #[test]
    fn copies_between_surfaces_carry_their_content() {
        let mut m = UiModel::new(vec![], vec![]);
        m.apply(Event::Loaded { image: 10, path: "Art/bg.pcx".into(), size: (64, 64) });
        // A temporary image composed from the file, then copied (a 10x10
        // region of it) to a form's canvas.
        m.apply(Event::Copy { from: 10, src: [0, 0, 64, 64], canvas: 50, x: 0, y: 0, keyed: false });
        m.apply(Event::Fill { canvas: 50, rect: [20, 20, 4, 4], rgb: [1, 2, 3], alpha: 255, clip: None });
        m.apply(Event::Copy { from: 50, src: [18, 18, 10, 10], canvas: 300, x: 2, y: 3, keyed: false });
        m.apply(Event::PaintBegin);
        m.apply(composite(300, (0, 0), (100, 100)));
        m.apply(Event::PaintEnd);
        let clip = [0, 0, 100, 100];
        assert_eq!(
            m.frame().draws,
            vec![
                ScreenDraw::Image { retained:None,path: "Art/bg.pcx".into(), rect: [18, 18, 10, 10], x: 2, y: 3, keyed: false, clip, mask: None, palette: None, opacity: 255 },
                ScreenDraw::Fill { rect: [4, 5, 4, 4], rgb: [1, 2, 3], alpha: 255, clip },
            ]
        );
    }

    #[test]
    fn a_canvas_keeps_its_opaque_backdrop_when_redraw_history_is_pruned() {
        let mut m = UiModel::new(vec![], vec![]);
        m.apply(Event::Size { image: 300, size: (100, 100) });
        // A new opaque canvas is black even where the form never draws.
        m.apply(Event::Fill { canvas: 300, rect: [0, 0, 100, 100], rgb: [0, 0, 0], alpha: 255, clip: None });
        for _ in 0..MAX_OPS * 3 {
            m.apply(Event::Text { canvas: 300, run: text(20, 30, "Redrawn") });
        }
        assert!(m.stats().1 <= MAX_OPS);
        m.apply(Event::PaintBegin);
        m.apply(composite(300, (0, 0), (100, 100)));
        m.apply(Event::PaintEnd);
        assert_eq!(m.frame().draws.first(), Some(&ScreenDraw::Fill {
            rect: [0, 0, 100, 100], rgb: [0, 0, 0], alpha: 255, clip: [0, 0, 100, 100],
        }));
    }

    #[test]
    fn full_covers_reset_a_canvas_and_skipped_forms_stay_out() {
        let mut m = UiModel::new(vec![9], vec![]);
        m.apply(Event::Size { image: 300, size: (10, 10) });
        m.apply(Event::Fill { canvas: 300, rect: [1, 1, 2, 2], rgb: [0, 0, 0], alpha: 255, clip: None });
        m.apply(Event::Fill { canvas: 300, rect: [0, 0, 10, 10], rgb: [9, 9, 9], alpha: 255, clip: None });
        m.apply(Event::PaintBegin);
        m.apply(composite(300, (0, 0), (10, 10)));
        m.apply(Event::Composite { canvas: 300, vtable: 9, origin: (0, 0), size: (10, 10), clip: [0, 0, 10, 10], keyed: false });
        m.apply(Event::PaintEnd);
        assert_eq!(m.frame().draws, vec![ScreenDraw::Fill { rect: [0, 0, 10, 10], rgb: [9, 9, 9], alpha: 255, clip: [0, 0, 10, 10] }]);
    }

    #[test]
    fn underlays_keep_labels_and_drop_our_art() {
        let mut m = UiModel::new(vec![], vec![77]).with_underlays(vec![300], vec!["fogofwar.pcx".into()]);
        m.apply(Event::Size { image: 300, size: (100, 100) });
        m.apply(Event::Loaded { image: 10, path: "Art\\Terrain\\FogOfWar.pcx".into(), size: (64, 64) });
        m.apply(Event::Loaded { image: 11, path: "Art\\Cities\\barracks.pcx".into(), size: (64, 64) });
        m.apply(Event::Sliced { sprite: 20, image: 10, rect: [0, 0, 8, 8] });
        m.apply(Event::Sliced { sprite: 21, image: 11, rect: [1, 1, 23, 15] });
        m.apply(Event::Fill { canvas: 300, rect: [0, 0, 100, 100], rgb: [0, 0, 0], alpha: 255, clip: None });
        m.apply(Event::Fill { canvas: 300, rect: [5, 5, 20, 10], rgb: [0, 0, 0], alpha: 128, clip: None });
        m.apply(Event::Blit { sprite: 21, canvas: 300, x: 1, y: 2, clip: None, palette: None });
        m.apply(Event::Blit { sprite: 20, canvas: 300, x: 3, y: 4, clip: None, palette: None });
        m.apply(Event::Fill { canvas: 77, rect: [0, 0, 1, 1], rgb: [9, 9, 9], alpha: 255, clip: None });
        m.apply(Event::PaintBegin);
        m.apply(composite(300, (0, 0), (100, 100)));
        m.apply(composite(77, (0, 0), (100, 100)));
        m.apply(Event::PaintEnd);
        let clip = [0, 0, 100, 100];
        assert_eq!(
            m.frame().draws,
            vec![
                ScreenDraw::Fill { rect: [5, 5, 20, 10], rgb: [0, 0, 0], alpha: 128, clip },
                ScreenDraw::Image { retained:None,path: "Art\\Cities\\barracks.pcx".into(), rect: [1, 1, 23, 15], x: 1, y: 2, keyed: true, clip, mask: None, palette: None, opacity: 255 },
            ]
        );
    }

    #[test]
    fn map_owned_masks_stay_out_of_shared_canvas_ui_after_world_handover() {
        let mut m = UiModel::new(vec![], vec![]).with_underlays(vec![300], vec!["fogofwar.pcx".into()]);
        m.apply(Event::Size { image: 300, size: (100, 100) });
        m.apply(Event::Loaded { image: 10, path: "Art/Terrain/FogOfWar.pcx".into(), size: (128, 64) });
        m.apply(Event::Loaded { image: 11, path: "Art/title.pcx".into(), size: (20, 20) });
        m.apply(Event::Sliced { sprite: 20, image: 10, rect: [0, 0, 8, 8] });
        m.apply(Event::Sliced { sprite: 21, image: 11, rect: [0, 0, 20, 20] });
        m.apply(Event::Fill { canvas: 300, rect: [0, 0, 100, 100], rgb: [0, 0, 0], alpha: 255, clip: None });
        m.apply(Event::Blit { sprite: 20, canvas: 300, x: 3, y: 4, clip: None, palette: None });
        m.apply(Event::Blit { sprite: 21, canvas: 300, x: 20, y: 20, clip: None, palette: None });
        m.apply(Event::Text { canvas: 300, run: text(20, 50, "Title") });
        m.apply(Event::PaintBegin);
        m.apply(composite(300, (0, 0), (100, 100)));
        m.apply(Event::PaintEnd);
        // The same canvas remains composed after the world ends. Its
        // title/UI content becomes ordinary UI, but fog masks stay owned
        // by the map renderer, including through an opaque canvas copy.
        m.set_skipping(false);
        m.apply(Event::Copy { from: 300, src: [0, 0, 100, 100], canvas: 400, x: 0, y: 0, keyed: false });
        // An ordinary form can still draw the same image. Ownership is
        // scoped to the declared map canvas.
        m.apply(Event::Blit { sprite: 20, canvas: 500, x: 3, y: 4, clip: None, palette: None });
        m.apply(Event::PaintBegin);
        for (canvas, x) in [(300, 0), (400, 100), (500, 200)] {
            m.apply(composite(canvas, (x, 0), (100, 100)));
        }
        m.apply(Event::PaintEnd);
        let frame = m.frame();
        let images: Vec<_> = frame.draws.iter().filter_map(|d| match d {
            ScreenDraw::Image { path, x, y, .. } => Some((path.as_str(), *x, *y)),
            _ => None,
        }).collect();
        assert_eq!(images, vec![("Art/title.pcx", 20, 20), ("Art/title.pcx", 120, 20), ("Art/Terrain/FogOfWar.pcx", 203, 4)]);
        assert_eq!(frame.draws.iter().filter(|d| matches!(d, ScreenDraw::Fill { rgb: [0, 0, 0], alpha: 255, .. })).count(), 2);
        assert_eq!(frame.draws.iter().filter(|d| matches!(d, ScreenDraw::Text { run, .. } if run.text == "Title")).count(), 2);
        assert!(frame.underlay_draws.is_empty());
    }

    #[test]
    fn lines_follow_the_measured_rule() {
        // A tile edge as the settler preview draws it (width 2): from
        // (64, 0) to (0, 32), rows j/2 and j/2 + 1 from the start, x 0..=63.
        let rects = line_rects((64, 0), (0, 32), 2);
        assert_eq!(rects.len(), 64);
        assert_eq!(rects[0], [63, 0, 1, 2]);
        assert_eq!(rects[63], [0, 31, 1, 2]);
        // Going up: the 2 pixels reach towards the end.
        assert_eq!(line_rects((0, 0), (64, -32), 2)[2], [2, -2, 1, 2]);
        assert_eq!(line_rects((5, 7), (9, 7), 1), vec![[5, 7, 4, 1]]);
        assert_eq!(line_rects((5, 9), (5, 7), 1), vec![[5, 7, 1, 2]]);
    }

    #[test]
    fn smooth_lines_straddle_the_pixel_edge() {
        // A city label's frame on Windows (1 wide): the top edge at y 642
        // from x 367 to 505 halves rows 641 and 642, x 367..505; the left
        // edge columns 366 and 367 (measured).
        assert_eq!(line_fills((367, 642), (505, 642), 1, true), vec![([367, 641, 138, 2], 128)]);
        assert_eq!(line_fills((367, 642), (367, 663), 1, true), vec![([366, 642, 2, 21], 128)]);
        // Two wide: the two rows around the edge, whole; three: half rows on
        // both sides of a whole one.
        assert_eq!(line_fills((0, 5), (4, 5), 2, true), vec![([0, 4, 4, 2], 256)]);
        assert_eq!(line_fills((0, 5), (4, 5), 3, true), vec![([0, 3, 4, 1], 128), ([0, 4, 4, 2], 256), ([0, 6, 4, 1], 128)]);
        // Slanted lines, and every line without smoothing: the measured rule.
        assert_eq!(line_fills((64, 0), (0, 32), 2, true).len(), 64);
        assert_eq!(line_fills((5, 7), (9, 7), 1, false), vec![([5, 7, 4, 1], 256)]);
        assert_eq!(covered_alpha(255, 128), 127);
        assert_eq!(covered_alpha(128, 256), 128);
    }

    #[test]
    fn opaque_copies_hide_what_they_cover() {
        // A label drawn on an image, copied (opaque) to a canvas; then the
        // label moves: the next copy hides the old one.
        let mut m = UiModel::new(vec![], vec![]);
        m.apply(Event::Size { image: 300, size: (100, 100) });
        let label = |m: &mut UiModel, y| {
            m.apply(Event::Fill { canvas: 50, rect: [0, 0, 100, 100], rgb: [0, 0, 0], alpha: 255, clip: None });
            m.apply(Event::Fill { canvas: 50, rect: [10, y, 20, 5], rgb: [1, 1, 1], alpha: 128, clip: None });
            m.apply(Event::Copy { from: 50, src: [0, 0, 100, 60], canvas: 300, x: 0, y: 0, keyed: false });
        };
        label(&mut m, 30);
        label(&mut m, 40);
        m.apply(Event::PaintBegin);
        m.apply(composite(300, (0, 0), (100, 100)));
        m.apply(Event::PaintEnd);
        let frame = m.frame();
        let shades: Vec<_> = frame.draws.iter().filter(|d| matches!(d, ScreenDraw::Fill { alpha: 128, .. })).collect();
        assert_eq!(shades, vec![&ScreenDraw::Fill { rect: [10, 40, 20, 5], rgb: [1, 1, 1], alpha: 128, clip: [0, 0, 100, 100] }]);
    }

    #[test]
    fn scrolling_moves_what_a_canvas_shows() {
        // A label at y 50; the game scrolls the canvas up by 20 (copying it
        // onto itself) and draws the new strip at the bottom.
        let mut m = UiModel::new(vec![], vec![]);
        m.apply(Event::Size { image: 300, size: (100, 100) });
        m.apply(Event::Fill { canvas: 300, rect: [10, 50, 30, 5], rgb: [1, 1, 1], alpha: 128, clip: None });
        m.apply(Event::Copy { from: 300, src: [0, 20, 100, 80], canvas: 300, x: 0, y: 0, keyed: false });
        m.apply(Event::PaintBegin);
        m.apply(composite(300, (0, 0), (100, 100)));
        m.apply(Event::PaintEnd);
        let clip = [0, 0, 100, 100];
        assert_eq!(m.frame().draws, vec![ScreenDraw::Fill { rect: [10, 30, 30, 5], rgb: [1, 1, 1], alpha: 128, clip }]);
    }

    #[test]
    fn the_campaign_records_heading_is_drawn_on_its_board() {
        let window = [0, 0, 3274, 2048];
        let board = |x, y| ScreenDraw::Image { retained: None, path: "art\\Advisors\\CampRecBG.pcx".into(), rect: [0, 0, 1024, 768], x, y,
            keyed: false, clip: window, mask: None, palette: None, opacity: 255 };
        let heading = text(378, 48, "C  A  M  P  A  I  G  N  S");
        let column = text(1321, 779, "Campaign");
        // In a 3274 by 2048 window the board is at (1125, 640); the game
        // drew the heading at (378, 48), off it.
        let mut draws = vec![board(1125, 640), ScreenDraw::Text { run: heading.clone(), clip: window }, ScreenDraw::Text { run: column.clone(), clip: window }];
        campaign_heading_on_board(&mut draws, (0, 0));
        let runs: Vec<(i32, i32)> = draws.iter().filter_map(|d| match d { ScreenDraw::Text { run, .. } => Some((run.x, run.y)), _ => None }).collect();
        assert_eq!(runs, [(378 + 1125, 48 + 640), (1321, 779)], "the heading on the board, the rows as they were");
        // A window of the board's size: as drawn.
        let mut draws = vec![board(0, 0), ScreenDraw::Text { run: heading.clone(), clip: window }];
        campaign_heading_on_board(&mut draws, (0, 0));
        assert!(matches!(&draws[1], ScreenDraw::Text { run, .. } if (run.x, run.y) == (378, 48)));
    }

    fn text(x: i32, y: i32, s: &str) -> TextRun {
        TextRun { x, y, color: [0, 0, 0], face: "Times".into(), height: -12, weight: 400, italic: false, underline: false, text: s.into(), backdrop: None }
    }

    /// The cultural advisor (measured): every few seconds it clears its
    /// canvas and draws it again; once its graph is drawn it composes the
    /// screen and presents only the graph's rectangle, then draws its text,
    /// and a paint presents all of it.
    fn advisor_redraw(m: &mut UiModel, partial_present: Option<[i32; 4]>) -> (Frame, Frame) {
        m.apply(Event::Fill { canvas: 300, rect: [0, 0, 200, 100], rgb: [1, 1, 1], alpha: 255, clip: None });
        m.apply(Event::Fill { canvas: 300, rect: [10, 10, 30, 20], rgb: [5, 5, 5], alpha: 255, clip: None });
        // The graph is composed (outside a paint) and presented.
        m.apply(composite(400, (0, 0), (1000, 800)));
        m.apply(composite(300, (100, 100), (200, 100)));
        m.apply(Event::CompositeEnd);
        m.apply(Event::Present { rect: partial_present });
        let partial = (m.frame(), m.shown_frame());
        m.apply(Event::Text { canvas: 300, run: text(150, 60, "Culture") });
        m.apply(Event::Fill { canvas: 300, rect: [120, 40, 20, 5], rgb: [6, 6, 6], alpha: 255, clip: None });
        partial
    }

    fn advisor() -> UiModel {
        let mut m = UiModel::new(vec![], vec![]).with_screen(999);
        m.apply(Event::Size { image: 999, size: (1000, 800) });
        m.apply(Event::Size { image: 300, size: (200, 100) });
        m.apply(Event::Fill { canvas: 400, rect: [0, 0, 1000, 800], rgb: [2, 2, 2], alpha: 255, clip: None });
        advisor_redraw(&mut m, None);
        m.apply(Event::PaintBegin);
        m.apply(composite(400, (0, 0), (1000, 800)));
        m.apply(composite(300, (100, 100), (200, 100)));
        m.apply(Event::Present { rect: Some([100, 100, 300, 200]) });
        m.apply(Event::PaintEnd);
        m
    }

    fn texts(f: &Frame) -> Vec<String> {
        f.draws.iter().filter_map(|d| if let ScreenDraw::Text { run, .. } = d { Some(run.text.clone()) } else { None }).collect()
    }

    #[test]
    fn a_form_composed_mid_redraw_shows_only_where_it_was_presented() {
        let mut m = advisor();
        let complete = m.shown_frame();
        assert_eq!(texts(&complete), vec!["Culture"]);
        // Its graph's rectangle presented: on the back buffer the advisor has
        // no text yet, but the window still shows it outside that rectangle.
        let (back, shown) = advisor_redraw(&mut m, Some([110, 110, 140, 130]));
        assert!(texts(&back).is_empty());
        assert_eq!(texts(&shown), vec!["Culture"]);
        let clips: Vec<_> = shown.draws.iter().filter_map(|d| if let ScreenDraw::Text { clip, .. } = d { Some(*clip) } else { None }).collect();
        // (Of the pieces above, below, left and right of the presented
        // rectangle, only the one below reaches the text.)
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0], [100, 130, 300, 200]);
        // In the rectangle the window shows the new graph.
        assert!(shown.draws.contains(&ScreenDraw::Fill { rect: [110, 110, 30, 20], rgb: [5, 5, 5], alpha: 255, clip: [110, 110, 140, 130] }));
        // Forms whose content did not change stay whole.
        assert_eq!(shown.forms.len(), 2);
        assert_eq!(shown.form_draws.len(), 2);
        // The paint then presents the whole advisor: complete again, in one piece.
        m.apply(Event::PaintBegin);
        m.apply(composite(400, (0, 0), (1000, 800)));
        m.apply(composite(300, (100, 100), (200, 100)));
        m.apply(Event::Present { rect: Some([100, 100, 300, 200]) });
        m.apply(Event::PaintEnd);
        assert_eq!(m.shown_frame(), complete);
        assert_eq!(m.shown_frame(), m.frame());
    }

    /// The game draws its tooltip in every present (over everything, onto
    /// the back buffer) and copies a rectangle of the back buffer to the
    /// window; presents of rectangles composed on their own come between
    /// the paints.
    #[test]
    fn a_tooltip_is_drawn_by_every_present_and_goes_with_it() {
        let mut m = UiModel::new(vec![], vec![]).with_screen(999);
        m.apply(Event::Size { image: 999, size: (1000, 800) });
        m.apply(Event::Fill { canvas: 400, rect: [0, 0, 1000, 800], rgb: [2, 2, 2], alpha: 255, clip: None });
        let present = |m: &mut UiModel, tip: Option<(i32, &str)>, rect: Option<[i32; 4]>| {
            m.apply(Event::PresentBegin);
            if let Some((x, s)) = tip {
                m.apply(Event::Fill { canvas: 999, rect: [x, 500, 150, 14], rgb: [255, 255, 255], alpha: 255, clip: None });
                m.apply(Event::Text { canvas: 999, run: text(x + 3, 511, s) });
            }
            m.apply(Event::Present { rect });
        };
        let paint = |m: &mut UiModel, tip: Option<(i32, &str)>, rect: [i32; 4]| {
            m.apply(Event::PaintBegin);
            m.apply(composite(400, (0, 0), (1000, 800)));
            m.apply(Event::CompositeEnd);
            present(m, tip, Some(rect));
            m.apply(Event::PaintEnd);
        };
        let at = |x: i32| Some([x - 1, 499, x + 152, 515]);
        // The texts shown: their pen inside their clip.
        let texts = |f: &Frame| -> Vec<String> {
            let shown = |run: &TextRun, c: &[i32; 4]| run.x >= c[0] && run.x < c[2] && run.y - 2 >= c[1] && run.y - 2 < c[3];
            f.draws.iter().filter_map(|d| if let ScreenDraw::Text { run, clip } = d { shown(run, clip).then(|| run.text.clone()) } else { None }).collect()
        };
        let boxes = |f: &Frame| f.draws.iter().filter(|d| matches!(d, ScreenDraw::Fill { rgb: [255, 255, 255], .. })).count();
        paint(&mut m, None, [0, 0, 1000, 800]);
        // The pointer rests on a button: the tooltip appears in a present
        // of its rectangle outside a paint, box and text.
        present(&mut m, Some((100, "Fortify")), at(100));
        assert_eq!((texts(&m.shown_frame()), boxes(&m.shown_frame())), (vec!["Fortify".to_string()], 1));
        // (Its rectangle: what the present drew over everything.)
        assert_eq!(crate::interface_parts::tooltip(&m.shown_frame()), Some([100, 500, 150, 14]));
        // The button is painted (its rectangle): the tooltip stays whole.
        paint(&mut m, Some((100, "Fortify")), [100, 520, 132, 552]);
        assert_eq!((texts(&m.shown_frame()), boxes(&m.shown_frame())), (vec!["Fortify".to_string()], 1));
        // The whole screen presented (an animation): still there.
        present(&mut m, Some((100, "Fortify")), None);
        assert_eq!(texts(&m.shown_frame()), ["Fortify"]);
        // On the next button: the old one's place presented without it,
        // then the new one's; no trace of the old text is left.
        present(&mut m, Some((300, "Bombard")), at(100));
        present(&mut m, Some((300, "Bombard")), at(300));
        assert_eq!(texts(&m.shown_frame()), ["Bombard"]);
        present(&mut m, Some((300, "Bombard")), None);
        assert_eq!((texts(&m.shown_frame()), boxes(&m.shown_frame())), (vec!["Bombard".to_string()], 1));
        // Off the buttons: its place presented with no tooltip.
        present(&mut m, None, at(300));
        assert_eq!(crate::interface_parts::tooltip(&m.shown_frame()), None);
        assert!(texts(&m.shown_frame()).is_empty());
        assert!(texts(&m.frame()).is_empty());
        present(&mut m, None, None);
        assert_eq!(boxes(&m.shown_frame()), 0);
    }

    /// The tooltip of a unit's order (measured at 1920x1080: the box at
    /// 772,1015 to 932,1030, its frame and its white, and its text, drawn
    /// with no clip at its baseline 1027): every draw of it, its text too,
    /// is clipped to its box, so all of it is known by that rectangle.
    #[test]
    fn a_tooltip_text_is_clipped_to_its_box() {
        let mut m = UiModel::new(vec![], vec![]).with_screen(999);
        m.apply(Event::Size { image: 999, size: (1920, 1080) });
        m.apply(Event::PaintBegin);
        m.apply(Event::Fill { canvas: 400, rect: [0, 0, 1920, 1080], rgb: [2, 2, 2], alpha: 255, clip: None });
        m.apply(composite(400, (0, 0), (1920, 1080)));
        m.apply(Event::CompositeEnd);
        m.apply(Event::PaintEnd);
        m.apply(Event::PresentBegin);
        for rect in [[773, 1015, 159, 1], [772, 1029, 159, 1], [772, 1015, 1, 14], [931, 1016, 1, 14]] {
            m.apply(Event::Fill { canvas: 999, rect, rgb: [0, 0, 0], alpha: 255, clip: None });
        }
        m.apply(Event::Fill { canvas: 999, rect: [773, 1016, 158, 13], rgb: [255, 255, 255], alpha: 255, clip: None });
        m.apply(Event::Text { canvas: 999, run: text(776, 1027, "Hold (Spacebar): Skip turn") });
        m.apply(Event::Present { rect: None });
        let f = m.shown_frame();
        let tip = crate::interface_parts::tooltip(&f).unwrap();
        assert_eq!(tip, [772, 1015, 160, 15]);
        let boxed = [tip[0], tip[1], tip[0] + tip[2], tip[1] + tip[3]];
        let draws = &f.draws[f.overlay_draws.clone()];
        assert_eq!(draws.len(), 6);
        for d in draws {
            let clip = match d {
                ScreenDraw::Fill { clip, .. } | ScreenDraw::Text { clip, .. } => *clip,
                d => panic!("{d:?}"),
            };
            assert_eq!(clip, boxed, "{d:?}");
        }
    }

    /// A present updating a rectangle smaller than the tooltip (the
    /// pointer's, a button's) draws the whole tooltip onto the back buffer,
    /// clipped by the game to that rectangle (which the tracer drops, see
    /// [`content_clip`]): the box stays whole on the screen, every pixel of
    /// it, not cut to the rectangle nor left to its text.
    #[test]
    fn a_tooltip_box_stays_whole_through_presents_smaller_than_it() {
        let mut m = UiModel::new(vec![], vec![]).with_screen(999);
        m.apply(Event::Size { image: 999, size: (1000, 800) });
        m.apply(Event::Fill { canvas: 400, rect: [0, 0, 1000, 800], rgb: [2, 2, 2], alpha: 255, clip: None });
        let tip = [100, 500, 150, 14];
        let present = |m: &mut UiModel, rect: [i32; 4]| {
            // The game clips the back buffer to the rectangle it updates.
            let clip = content_clip(Some(rect), Some(rect));
            m.apply(Event::PresentBegin);
            m.apply(Event::Fill { canvas: 999, rect: [tip[0] - 1, tip[1] - 1, tip[2] + 2, tip[3] + 2], rgb: [0, 0, 0], alpha: 255, clip });
            m.apply(Event::Fill { canvas: 999, rect: tip, rgb: [255, 255, 255], alpha: 255, clip });
            m.apply(Event::Text { canvas: 999, run: text(tip[0] + 3, tip[1] + 11, "Fortify") });
            m.apply(Event::Present { rect: Some(rect) });
        };
        // The pixels of the box the white fills of `f` reach, of all of it.
        let box_shown = |f: &Frame| {
            let white: Vec<[i32; 4]> = f
                .draws
                .iter()
                .filter_map(|d| match d {
                    ScreenDraw::Fill { rect: [x, y, w, h], rgb: [255, 255, 255], clip, .. } => Some(intersect([*x, *y, x + w, y + h], *clip)),
                    _ => None,
                })
                .collect();
            let [x, y, w, h] = tip;
            let pixels = (y..y + h).flat_map(|py| (x..x + w).map(move |px| (px, py)));
            let reached = pixels.filter(|&(px, py)| white.iter().any(|r| px >= r[0] && px < r[2] && py >= r[1] && py < r[3])).count();
            (reached, (w * h) as usize)
        };
        let whole = (tip[2] * tip[3]) as usize;
        m.apply(Event::PaintBegin);
        m.apply(composite(400, (0, 0), (1000, 800)));
        m.apply(Event::CompositeEnd);
        m.apply(Event::Present { rect: None });
        m.apply(Event::PaintEnd);
        // It appears in a present of only the pointer's rectangle, inside it.
        present(&mut m, [120, 502, 140, 512]);
        assert_eq!(box_shown(&m.frame()), (whole, whole));
        // Its own rectangle presented: whole on the screen.
        present(&mut m, [tip[0] - 1, tip[1] - 1, tip[0] + tip[2] + 1, tip[1] + tip[3] + 1]);
        assert_eq!(box_shown(&m.shown_frame()), (whole, whole));
        // The pointer moves on the button: only its rectangle, across the
        // box's edge, then inside it.
        for r in [[200, 505, 232, 537], [130, 503, 146, 511]] {
            present(&mut m, r);
            assert_eq!(box_shown(&m.shown_frame()), (whole, whole), "after a present of {r:?}");
        }
        // The button under it painted (a rectangle smaller than the box).
        m.apply(Event::PaintBegin);
        m.apply(composite(400, (0, 0), (1000, 800)));
        m.apply(Event::CompositeEnd);
        present(&mut m, [140, 498, 172, 530]);
        m.apply(Event::PaintEnd);
        assert_eq!(box_shown(&m.shown_frame()), (whole, whole));
        assert_eq!(box_shown(&m.frame()), (whole, whole));
    }

    #[test]
    fn the_rectangle_being_updated_is_no_clip() {
        let (r, parent) = ([100, 520, 132, 552], [90, 500, 140, 540]);
        assert_eq!(content_clip(Some(r), Some(r)), None);
        assert_eq!(content_clip(Some(parent), Some(r)), Some(parent));
        assert_eq!(content_clip(Some(r), None), Some(r));
        assert_eq!(content_clip(None, Some(r)), None);
    }

    /// A popup's frame, drawn onto the screen in every paint, stays when a
    /// paint updates only a rectangle inside the popup.
    #[test]
    fn a_frame_drawn_onto_the_screen_stays_through_partial_paints() {
        let mut m = UiModel::new(vec![], vec![]).with_screen(999);
        m.apply(Event::Size { image: 999, size: (1000, 800) });
        m.apply(Event::Fill { canvas: 400, rect: [0, 0, 1000, 800], rgb: [2, 2, 2], alpha: 255, clip: None });
        m.apply(Event::Fill { canvas: 500, rect: [0, 0, 300, 200], rgb: [3, 3, 3], alpha: 255, clip: None });
        let paint = |m: &mut UiModel, rect: [i32; 4]| {
            m.apply(Event::PaintBegin);
            m.apply(composite(400, (0, 0), (1000, 800)));
            m.apply(Event::CompositeEnd);
            m.apply(Event::Fill { canvas: 999, rect: [97, 97, 306, 3], rgb: [8, 74, 41], alpha: 255, clip: None });
            m.apply(composite(500, (100, 100), (300, 200)));
            m.apply(Event::CompositeEnd);
            m.apply(Event::PresentBegin);
            m.apply(Event::Present { rect: Some(rect) });
            m.apply(Event::PaintEnd);
        };
        let frames = |f: &Frame| f.draws.iter().filter(|d| matches!(d, ScreenDraw::Fill { rgb: [8, 74, 41], .. })).count();
        paint(&mut m, [0, 0, 1000, 800]);
        assert_eq!(frames(&m.shown_frame()), 1);
        paint(&mut m, [150, 150, 200, 170]);
        assert_eq!(frames(&m.shown_frame()), 1);
        assert_eq!(frames(&m.frame()), 1);
    }

    #[test]
    fn a_present_of_all_of_it_shows_the_back_buffer() {
        let mut m = advisor();
        let (back, shown) = advisor_redraw(&mut m, Some([0, 0, 1000, 800]));
        assert_eq!(shown, back);
        let (back, shown) = advisor_redraw(&mut m, None);
        assert_eq!(shown, back);
    }

    #[test]
    fn until_the_first_present_the_back_buffer_shows() {
        let mut m = UiModel::new(vec![], vec![]);
        m.apply(Event::Fill { canvas: 300, rect: [1, 1, 2, 2], rgb: [3, 3, 3], alpha: 255, clip: None });
        m.apply(Event::PaintBegin);
        m.apply(composite(300, (0, 0), (10, 10)));
        m.apply(Event::PaintEnd);
        assert_eq!(m.shown_frame().draws.len(), 1);
        assert_eq!(m.shown_frame(), m.frame());
    }

    #[test]
    fn a_form_opened_by_a_paint_shows_at_its_present() {
        // The present comes before the end of the paint: the forms it
        // composed are what it shows.
        let mut m = advisor();
        m.apply(Event::Fill { canvas: 500, rect: [0, 0, 5, 5], rgb: [9, 9, 9], alpha: 255, clip: None });
        m.apply(Event::PaintBegin);
        m.apply(composite(400, (0, 0), (1000, 800)));
        m.apply(composite(300, (100, 100), (200, 100)));
        m.apply(composite(500, (500, 500), (5, 5)));
        m.apply(Event::Present { rect: Some([500, 500, 505, 505]) });
        let shown = m.shown_frame();
        m.apply(Event::PaintEnd);
        assert_eq!(shown.forms.len(), 3);
        assert!(shown.draws.contains(&ScreenDraw::Fill { rect: [500, 500, 5, 5], rgb: [9, 9, 9], alpha: 255, clip: [500, 500, 505, 505] }));
        assert_eq!(m.shown_frame(), shown);
    }

    #[test]
    fn a_form_composed_only_outside_a_paint_shows_once_composed_as_one() {
        // The end of game's victory screen runs a loop of its own: it
        // composes every form and presents, never painting. Composed alone,
        // a form the last paint did not have stays out of the screen; the
        // bridge reports that whole composition as a paint, and it shows.
        let mut m = advisor();
        m.apply(Event::Fill { canvas: 600, rect: [0, 0, 1000, 800], rgb: [7, 7, 7], alpha: 255, clip: None });
        let victory = ScreenDraw::Fill { rect: [0, 0, 1000, 800], rgb: [7, 7, 7], alpha: 255, clip: ALL };
        let frame = |m: &UiModel| {
            let mut f = m.shown_frame();
            for d in &mut f.draws {
                if let ScreenDraw::Fill { clip, .. } = d {
                    *clip = ALL;
                }
            }
            f
        };
        for _ in 0..2 {
            m.apply(composite(400, (0, 0), (1000, 800)));
            m.apply(composite(300, (100, 100), (200, 100)));
            m.apply(composite(600, (0, 0), (1000, 800)));
            m.apply(Event::Present { rect: None });
        }
        assert!(!frame(&m).draws.contains(&victory));
        m.apply(Event::PaintBegin);
        m.apply(composite(400, (0, 0), (1000, 800)));
        m.apply(composite(300, (100, 100), (200, 100)));
        m.apply(composite(600, (0, 0), (1000, 800)));
        m.apply(Event::PaintEnd);
        m.apply(Event::Present { rect: None });
        assert_eq!(m.shown_frame().forms.len(), 3);
        assert!(frame(&m).draws.contains(&victory));
    }

    #[test]
    fn a_form_drawn_again_over_itself_does_not_grow() {
        // The advisors' common background (measured: F5): every few seconds
        // its art, head and tabs are drawn again without the canvas being
        // cleared; the cultural advisor copies it into its own canvas.
        let mut m = UiModel::new(vec![], vec![]);
        m.apply(Event::Size { image: 300, size: (100, 100) });
        m.apply(Event::Size { image: 400, size: (100, 100) });
        m.apply(Event::Loaded { image: 10, path: "Art/Advisors/culture.pcx".into(), size: (100, 100) });
        m.apply(Event::Loaded { image: 11, path: "Art/SmallHeads/popupCULTURE.pcx".into(), size: (50, 50) });
        m.apply(Event::Sliced { sprite: 20, image: 10, rect: [0, 0, 100, 100] });
        m.apply(Event::Sliced { sprite: 21, image: 11, rect: [0, 0, 20, 20] });
        let redraw = |m: &mut UiModel| {
            m.apply(Event::Blit { sprite: 20, canvas: 300, x: 0, y: 0, clip: None, palette: None });
            m.apply(Event::Blit { sprite: 21, canvas: 300, x: 70, y: 2, clip: None, palette: None });
            m.apply(Event::Fill { canvas: 300, rect: [5, 5, 3, 3], rgb: [1, 2, 3], alpha: 255, clip: None });
            m.apply(Event::Fill { canvas: 300, rect: [30, 30, 5, 5], rgb: [0, 0, 0], alpha: 128, clip: None });
            m.apply(Event::Copy { from: 300, src: [0, 0, 100, 100], canvas: 400, x: 0, y: 0, keyed: false });
            m.apply(Event::Text { canvas: 400, run: text(10, 20, "Culture") });
            m.apply(Event::PaintBegin);
            m.apply(composite(400, (0, 0), (100, 100)));
            m.apply(Event::PaintEnd);
            m.frame().draws
        };
        let once = redraw(&mut m);
        let twice = redraw(&mut m);
        // The translucent fill is drawn as often as the game drew it (the
        // earlier one now under the background, as in the game).
        let shades = |d: &[ScreenDraw]| d.iter().filter(|d| matches!(d, ScreenDraw::Fill { alpha: 128, .. })).count();
        assert_eq!(shades(&once), 1);
        assert_eq!(shades(&twice), 2);
        // The pictures and the opaque fill once each, however often.
        for _ in 0..20 {
            redraw(&mut m);
        }
        let many = redraw(&mut m);
        let images = |d: &[ScreenDraw]| d.iter().filter(|d| matches!(d, ScreenDraw::Image { .. })).count();
        let opaque = |d: &[ScreenDraw]| d.iter().filter(|d| matches!(d, ScreenDraw::Fill { alpha: 255, .. })).count();
        assert_eq!((images(&once), images(&many)), (2, 2));
        assert_eq!((opaque(&once), opaque(&many)), (1, 1));
        // In the order they were last drawn: the background under the head.
        let paths: Vec<_> = many.iter().filter_map(|d| if let ScreenDraw::Image { path, .. } = d { Some(path.as_str()) } else { None }).collect();
        assert_eq!(paths, ["Art/Advisors/culture.pcx", "Art/SmallHeads/popupCULTURE.pcx"]);
        assert_eq!(many.iter().filter(|d| matches!(d, ScreenDraw::Text { .. })).count(), 1);
    }

    #[test]
    fn text_on_a_canvas_cleared_to_the_key_has_the_key_as_its_backdrop() {
        // The domestic advisor (F1): its canvas is cleared to the colour
        // key, its panels lie on the form below; its text goes on the key,
        // the speech bubble's on the bubble's picture.
        let mut m = UiModel::new(vec![], vec![]).with_text_backdrops(true);
        m.apply(Event::Size { image: 300, size: (200, 100) });
        m.apply(Event::Loaded { image: 10, path: "Art/Advisors/dialogbox.pcx".into(), size: (50, 30) });
        m.apply(Event::Sliced { sprite: 20, image: 10, rect: [0, 0, 50, 30] });
        m.apply(Event::Fill { canvas: 300, rect: [0, 0, 200, 100], rgb: KEY_RGB, alpha: 255, clip: None });
        m.apply(Event::Blit { sprite: 20, canvas: 300, x: 140, y: 10, clip: None, palette: None });
        m.apply(Event::Text { canvas: 300, run: text(10, 20, "Expenses: 2") });
        m.apply(Event::Text { canvas: 300, run: text(145, 25, "Build") });
        m.apply(Event::PaintBegin);
        m.apply(composite(300, (0, 0), (200, 100)));
        m.apply(Event::PaintEnd);
        let backdrops: Vec<_> = m.frame().draws.iter().filter_map(|d| if let ScreenDraw::Text { run, .. } = d { Some((run.text.clone(), run.backdrop)) } else { None }).collect();
        assert_eq!(backdrops, [("Expenses: 2".to_string(), Some(KEY_RGB)), ("Build".to_string(), None)]);
        // Once something opaque covers the canvas, text is on that.
        m.apply(Event::Fill { canvas: 300, rect: [0, 0, 200, 100], rgb: [9, 9, 9], alpha: 255, clip: None });
        m.apply(Event::Text { canvas: 300, run: text(10, 60, "Treasury") });
        m.apply(composite(300, (0, 0), (200, 100)));
        assert!(m.frame().draws.iter().all(|d| !matches!(d, ScreenDraw::Text { run, .. } if run.backdrop.is_some())));
        // Without backdrops (Wine): never.
        let mut w = UiModel::new(vec![], vec![]);
        w.apply(Event::Size { image: 300, size: (200, 100) });
        w.apply(Event::Fill { canvas: 300, rect: [0, 0, 200, 100], rgb: KEY_RGB, alpha: 255, clip: None });
        w.apply(Event::Text { canvas: 300, run: text(10, 20, "Expenses: 2") });
        w.apply(composite(300, (0, 0), (200, 100)));
        assert!(w.frame().draws.iter().all(|d| !matches!(d, ScreenDraw::Text { run, .. } if run.backdrop.is_some())));
    }

    #[test]
    fn rectangles_subtract_into_bands() {
        assert_eq!(subtract([0, 0, 10, 10], [20, 20, 30, 30]), vec![[0, 0, 10, 10]]);
        assert_eq!(subtract([0, 0, 10, 10], [-5, -5, 15, 15]), Vec::<[i32; 4]>::new());
        assert_eq!(subtract([0, 0, 10, 10], [2, 3, 4, 5]), vec![[0, 0, 10, 3], [0, 5, 10, 10], [0, 3, 2, 5], [4, 3, 10, 5]]);
        assert_eq!(subtract([0, 0, 10, 10], [0, 0, 10, 4]), vec![[0, 4, 10, 10]]);
    }

    #[test]
    fn keyed_forms_show_through_black_and_their_screen_copies_are_theirs() {
        let mut m = UiModel::new(vec![], vec![]).with_screen(999);
        m.apply(Event::Size { image: 300, size: (100, 100) });
        m.apply(Event::Fill { canvas: 300, rect: [0, 0, 100, 100], rgb: [0, 0, 0], alpha: 255, clip: None });
        m.apply(Event::Fill { canvas: 300, rect: [5, 5, 5, 5], rgb: [7, 7, 7], alpha: 255, clip: Some([0, 0, 8, 8]) });
        m.apply(Event::PaintBegin);
        m.apply(Event::Composite { canvas: 300, vtable: 1, origin: (0, 0), size: (100, 100), clip: [0, 0, 100, 100], keyed: true });
        // What the composition itself puts on the screen.
        m.apply(Event::Fill { canvas: 999, rect: [0, 0, 100, 100], rgb: [0, 0, 0], alpha: 255, clip: None });
        m.apply(Event::CompositeEnd);
        m.apply(Event::PaintEnd);
        assert_eq!(m.frame().draws, vec![ScreenDraw::Fill { rect: [5, 5, 3, 3], rgb: [7, 7, 7], alpha: 255, clip: [0, 0, 100, 100] }]);
    }

    fn opaque_files(opaque: &'static [&'static str]) -> OpaqueFiles {
        Arc::new(move |path, _| Some(opaque.contains(&path)))
    }

    #[test]
    fn compaction_drops_only_what_later_opaque_draws_cover_together() {
        let file = |path: &str, rect: [i32; 4], x: i32, y: i32, keyed: bool| Op::Image {
            source: Source::File { retained:None, path: path.into(), rect, mask: None, palette: None, opacity: 255 }, x, y, keyed,
        };
        let mut m = UiModel::new(vec![], vec![]).with_opaque_files(opaque_files(&["tile.pcx"]));
        m.apply(Event::Size { image: 300, size: (100, 30) });
        m.canvases.insert(300, vec![
            // 0: a row's translucent highlight and 1: its text, under the
            // tiles below together (no single one covers them).
            Op::Fill { rect: [0, 0, 100, 20], rgb: [1, 1, 1], alpha: 128 },
            Op::Text(text(5, 15, "row"), ALL),
            // 2: a fill partly outside them: it stays.
            Op::Fill { rect: [0, 10, 100, 20], rgb: [2, 2, 2], alpha: 255 },
            // 3: an animation (its size unknown) stays unless all is covered.
            Op::Flc { path: "head.flc".into(), chunk: 0, x: 1, y: 1, clip: None, size: None, plain: true },
            // 4, 5: the row's tiles; keyed, of an opaque file region.
            file("tile.pcx", [0, 0, 60, 20], 0, 0, true),
            file("tile.pcx", [0, 0, 40, 20], 60, 0, true),
            // 6: keyed with transparent pixels: covers nothing.
            file("frame.pcx", [0, 0, 100, 30], 0, 0, true),
            // 7: what the redraw draws on top.
            Op::Text(text(5, 15, "row again"), ALL),
        ].into());
        m.compact(300);
        let kept = &m.canvases[&300];
        assert_eq!(kept.len(), 6);
        assert!(!kept.iter().any(|op| matches!(op, Op::Fill { alpha: 128, .. })));
        assert!(!kept.iter().any(|op| matches!(op, Op::Text(r, _) if r.text == "row")));
        assert!(kept.iter().any(|op| matches!(op, Op::Fill { alpha: 255, .. })));
        assert!(kept.iter().any(|op| matches!(op, Op::Flc { .. })));
        assert_eq!(m.compacted[&300], 6);
        // Without knowing the file opaque (or not yet), keyed pictures cover
        // nothing; an opaque copy over all of it covers everything before.
        let mut m = UiModel::new(vec![], vec![]);
        m.apply(Event::Size { image: 300, size: (100, 30) });
        let ops = vec![Op::Text(text(5, 15, "a"), ALL), file("tile.pcx", [0, 0, 100, 30], 0, 0, true), Op::Text(text(5, 15, "b"), ALL), file("bg.pcx", [0, 0, 100, 30], 0, 0, false), Op::Text(text(5, 15, "c"), ALL)];
        m.canvases.insert(300, ops.clone().into());
        m.compact(300);
        assert_eq!(m.canvases[&300].to_vec(), ops[3..]);
        // Text is covered by its generous bounds, clipped to the canvas.
        let shown = shown_ops(&[Op::Text(text(5, 15, "a"), ALL), Op::Fill { rect: [0, 0, 100, 16], rgb: [0; 3], alpha: 255 }], |op| visible_bounds(op, Some((100, 30))), |_| true);
        assert_eq!(shown, [true, true], "its descent reaches below the fill");
        let shown = shown_ops(&[Op::Text(text(5, 15, "a"), ALL), Op::Fill { rect: [0, 0, 100, 19], rgb: [0; 3], alpha: 255 }], |op| visible_bounds(op, Some((100, 30))), |_| true);
        assert_eq!(shown, [false, true]);
    }

    #[test]
    fn display_lists_compact_only_after_they_doubled() {
        let mut m = UiModel::new(vec![], vec![]);
        m.apply(Event::Size { image: 300, size: (100, 100) });
        let fill = |m: &mut UiModel| m.apply(Event::Fill { canvas: 300, rect: [0, 0, 100, 100], rgb: [1, 2, 3], alpha: 200, clip: None });
        for _ in 0..COMPACT_MIN - 1 {
            fill(&mut m);
        }
        assert!(!m.compacted.contains_key(&300));
        fill(&mut m);
        // Translucent fills cover nothing: all stay, next time at twice that.
        assert_eq!(m.compacted[&300], COMPACT_MIN);
        for _ in 0..COMPACT_MIN - 1 {
            fill(&mut m);
        }
        assert_eq!(m.compacted[&300], COMPACT_MIN);
        fill(&mut m);
        assert_eq!(m.compacted[&300], 2 * COMPACT_MIN);
    }

    /// The Load Scenario screen (measured, `CIV3R_UI_WATCH`): at every new
    /// selection its form draws its whole background again (a colour-keyed
    /// picture of an opaque file region) and the scenario's description
    /// over it, without clearing it, twice; the scenario list redraws the
    /// rows of the old and the new selection through the tiles of its frame
    /// (keyed, clipped to the row), opaque copies, a translucent highlight,
    /// an icon and the name.
    fn load_scenario_change(m: &mut UiModel, selection: usize) {
        let (form, list) = (300, 400);
        for _ in 0..2 {
            m.apply(Event::Blit { sprite: 20, canvas: form, x: 0, y: 0, clip: None, palette: None });
            m.apply(Event::Text { canvas: form, run: text(297, 47, "LOAD SCENARIO") });
            for line in 0..8 {
                m.apply(Event::Text { canvas: form, run: text(505, 181 + 17 * line, &format!("scenario {selection} description line {line}")) });
            }
            m.apply(Event::Copy { from: 12, src: [0, 0, 230, 110], canvas: form, x: 623, y: 531, keyed: false });
            m.apply(Event::Text { canvas: form, run: text(648, 664, &format!("Map Size: {selection}")) });
        }
        for (row, selected) in [(selection.wrapping_sub(1) % 16, false), (selection % 16, true)] {
            let top = 30 * row as i32;
            let clip = Some([0, top, 400, top + 24]);
            for x in [0, 60, 120, 180, 240, 300, 340] {
                m.apply(Event::Blit { sprite: 21, canvas: list, x, y: 0.max(top - 10), clip, palette: None });
            }
            m.apply(Event::Copy { from: 13, src: [0, 0, 61, 10], canvas: list, x: 61, y: top + 14, keyed: false });
            if selected {
                m.apply(Event::Fill { canvas: list, rect: [0, top, 400, 24], rgb: [74, 66, 57], alpha: 163, clip });
            }
            m.apply(Event::Blit { sprite: 22, canvas: list, x: 4, y: top + 5, clip, palette: None });
            m.apply(Event::Text { canvas: list, run: text(25, top + 19, &format!("{row} Scenario.biq")) });
        }
        m.apply(Event::PaintBegin);
        m.apply(Event::Composite { canvas: form, vtable: 1, origin: (448, 156), size: (1024, 768), clip: [0, 0, 1920, 1080], keyed: false });
        m.apply(Event::CompositeEnd);
        m.apply(Event::Composite { canvas: list, vtable: 2, origin: (521, 271), size: (400, 540), clip: [448, 156, 1472, 924], keyed: false });
        m.apply(Event::CompositeEnd);
        m.apply(Event::PaintEnd);
        m.apply(Event::PresentBegin);
        m.apply(Event::Present { rect: Some([448, 156, 1472, 924]) });
    }

    #[test]
    fn selection_changes_leave_the_mirror_bounded() {
        let mut m = UiModel::new(vec![], vec![]).with_screen(999).with_opaque_files(opaque_files(&["Art/Load Scenario/background.pcx", "Art/Load Scenario/tiles.pcx"]));
        m.apply(Event::Size { image: 999, size: (1920, 1080) });
        m.apply(Event::Size { image: 300, size: (1024, 768) });
        m.apply(Event::Size { image: 400, size: (400, 540) });
        m.apply(Event::Fill { canvas: 300, rect: [0, 0, 1024, 768], rgb: [0, 0, 0], alpha: 255, clip: None });
        m.apply(Event::Loaded { image: 10, path: "Art/Load Scenario/background.pcx".into(), size: (1024, 768) });
        m.apply(Event::Loaded { image: 11, path: "Art/Load Scenario/tiles.pcx".into(), size: (400, 540) });
        m.apply(Event::Loaded { image: 12, path: "Art/Load Scenario/preview.pcx".into(), size: (230, 110) });
        m.apply(Event::Loaded { image: 13, path: "Art/Load Scenario/band.pcx".into(), size: (61, 10) });
        m.apply(Event::Loaded { image: 14, path: "Art/Load Scenario/icons.pcx".into(), size: (20, 20) });
        m.apply(Event::Sliced { sprite: 20, image: 10, rect: [0, 0, 1024, 768] });
        m.apply(Event::Sliced { sprite: 21, image: 11, rect: [0, 0, 60, 44] });
        m.apply(Event::Sliced { sprite: 22, image: 14, rect: [0, 0, 16, 16] });
        let size = |m: &UiModel| {
            let (_, ops, presented) = m.stats();
            (ops, presented, m.shown_frame().draws.len())
        };
        let mut sizes = Vec::new();
        for selection in 1..=500 {
            load_scenario_change(&mut m, selection);
            sizes.push(size(&m));
        }
        let (ops, presented, draws) = sizes.iter().skip(20).fold((0, 0, 0), |a, s| (a.0.max(s.0), a.1.max(s.1), a.2.max(s.2)));
        // About what one selection draws (the form 23 operations, the list
        // 9 per row of 16): never more than twice that and the rows.
        assert!(ops <= 3 * (24 + 16 * 11) + COMPACT_MIN, "{ops} operations held");
        assert!(presented <= ops && draws <= ops, "{presented} presented, {draws} drawn");
        // No unbounded growth across compaction cycles (deduplicating Op::Text
        // stretches the compaction period to ~161 selections, so compare full
        // multi-cycle peaks rather than a single 20-selection phase slice).
        let peak_early = sizes[..300].iter().map(|s| s.0).max().unwrap();
        let peak_late = sizes[300..].iter().map(|s| s.0).max().unwrap();
        assert!(peak_late <= peak_early, "peak_late={peak_late} > peak_early={peak_early}");
        // What shows is the latest selection, once.
        let frame = m.shown_frame();
        let lines = |s: &str| frame.draws.iter().filter(|d| matches!(d, ScreenDraw::Text { run, .. } if run.text.contains(s))).count();
        assert_eq!(lines("scenario 500 description"), 8);
        assert_eq!(lines("scenario 499 description"), 0);
        assert_eq!(lines("LOAD SCENARIO"), 1);
        // The list keeps the old highlight under the redrawn row's tiles
        // until it is compacted next.
        m.compact(400);
        assert_eq!(m.canvases[&400].iter().filter(|op| matches!(op, Op::Fill { alpha: 163, .. })).count(), 1, "one highlight");
        assert_eq!(m.canvases[&400].iter().filter(|op| matches!(op, Op::Text(r, _) if r.text.starts_with("8 "))).count(), 1, "each row's name once");
        // Without the files' opacity known the lists grow (as before).
        let mut unknown = UiModel::new(vec![], vec![]).with_screen(999);
        unknown.apply(Event::Size { image: 300, size: (1024, 768) });
        unknown.apply(Event::Loaded { image: 10, path: "Art/Load Scenario/background.pcx".into(), size: (1024, 768) });
        unknown.apply(Event::Sliced { sprite: 20, image: 10, rect: [0, 0, 1024, 768] });
        for selection in 1..=40 {
            load_scenario_change(&mut unknown, selection);
        }
        assert!(unknown.stats().1 > 40 * 10);
    }
}

#[cfg(test)]
mod line_tests {
    use super::*;

    fn pixels(rects: &[[i32; 4]]) -> Vec<(i32, i32)> {
        let mut out: Vec<(i32, i32)> = rects.iter().flat_map(|&[x, y, w, h]| (0..w).flat_map(move |i| (0..h).map(move |j| (x + i, y + j)))).collect();
        out.sort_unstable();
        out
    }

    #[test]
    fn a_lines_runs_cover_its_pixels_once() {
        for (from, to) in [((0, 32), (64, 0)), ((64, 0), (128, 32)), ((10, 10), (10, 40)), ((5, 5), (40, 5)), ((40, 40), (3, 1)), ((0, 0), (7, 30)), ((3, 3), (3, 3))] {
            let points = line_points(from, to);
            let runs = line_runs(&points);
            let mut expected = points.clone();
            expected.sort_unstable();
            assert_eq!(pixels(&runs), expected, "{from:?} -> {to:?}");
        }
    }

    #[test]
    fn a_tile_edge_takes_one_rectangle_a_row() {
        // The grid's and range outline's diamond edges: 2 pixels a row.
        let runs = line_runs(&line_points((0, 32), (64, 0)));
        assert_eq!(runs.len(), 33);
        assert_eq!(line_runs(&line_points((10, 10), (10, 40))), [[10, 10, 1, 31]]);
        assert_eq!(line_runs(&line_points((40, 5), (5, 5))), [[5, 5, 36, 1]]);
    }

    /// The map grid's redraw as the mirror took it (a 1×1 fill per pixel)
    /// and as runs (`cargo test --release -- --ignored grid_redraw_cost
    /// --nocapture`); the renderer's image is not mirrored at all now.
    #[test]
    #[ignore]
    fn grid_redraw_cost() {
        let lines: Vec<((i32, i32), (i32, i32))> = (0..1750).flat_map(|i| {
            let (x, y) = (64 * (i % 50) * 2 % 3200, 32 * (i / 50));
            [((x, y + 32), (x + 64, y)), ((x + 64, y), (x + 128, y + 32)), ((x + 64, y + 64), (x + 128, y + 32)), ((x, y + 32), (x + 64, y + 64))]
        }).collect();
        for runs in [false, true] {
            let mut m = UiModel::new(vec![], vec![]);
            m.apply(Event::Size { image: 7, size: (3300, 1200) });
            let t = std::time::Instant::now();
            let mut events = 0;
            for &(a, b) in &lines {
                let points = line_points(a, b);
                let rects = if runs { line_runs(&points) } else { points.iter().map(|&(x, y)| [x, y, 1, 1]).collect() };
                for rect in rects {
                    events += 1;
                    m.apply(Event::Fill { canvas: 7, rect, rgb: [99; 3], alpha: 255, clip: None });
                }
            }
            println!("runs {runs}: {} lines, {events} fills, {:?}", lines.len(), t.elapsed());
        }
    }
}

#[cfg(test)]
mod border_index_changes {
    use super::*;

    #[test]
    fn a_loaders_index_replacement_reaches_a_colour_table_draw_of_a_sprite_cut_after_it() {
        let mut m = UiModel::new(vec![], vec![]);
        m.apply(Event::Loaded { image: 11, path: "Art\\Terrain\\Territory.pcx".into(), size: (256, 288) });
        m.loaded_pixels(11, Arc::new(crate::selection::FilePixels { size: (256, 288), row: 256, indices: vec![0; 256 * 288], palette: [[181; 3]; 256] }));
        // The loader blanks the diamonds' filler before it cuts.
        assert!(m.replace_indices(11, [0, 0, 256, 288], 0, 255));
        assert!(m.replace_indices(11, [0, 0, 256, 288], 1, 255));
        m.apply(Event::Sliced { sprite: 21, image: 11, rect: [61, 75, 67, 40] });
        let owner = menu::screen::PaletteFrom { image: "Art/Units/Palettes/ntp10.pcx".into(), first: 64, count: 2 };
        m.apply(Event::Size { image: 40, size: (256, 173) });
        m.apply(Event::IndexedBlit { sprite: 21, canvas: 40, x: 1, y: -9, clip: None, palette: Some(owner), indices: indices::colored(indices::blank("Art\\Terrain\\Territory.pcx")) });
        m.apply(Event::PaintBegin);
        m.apply(Event::Composite { canvas: 40, vtable: 1, origin: (0, 0), size: (256, 173), clip: [0, 0, 1024, 768], keyed: false });
        m.apply(Event::PaintEnd);
        let draws = m.frame().draws;
        let Some(ScreenDraw::Indexed { retained, .. }) = draws.first() else { panic!("{draws:?}") };
        let changes = retained.as_ref().map(|r| r.changes().to_vec()).unwrap_or_default();
        assert_eq!(changes.iter().map(|c| (c.from, c.to)).collect::<Vec<_>>(), [(0, 255), (1, 255)]);
    }

    #[test]
    fn flc_survives_partial_key_erase_above_and_below_origin() {
        // Exact Fighter regression: 60x67 unit picture at (1864, 1929) on a
        // keyed info box canvas, erased above origin at y=1917..1934 and below
        // at y=1998..2030. The origin y=1929 is inside the upper clear, while
        // the visible strip y=1934..1996 remains un-erased and MUST survive.
        let mut m = UiModel::new(vec![], vec![]);
        m.apply(Event::Size { image: 100, size: (2560, 2048) });
        m.apply(Event::FlcLoaded { flic: 1, path: "Art/Units/Fighter/FighterDefault.flc".into() });
        m.apply(Event::FlcBlit {
            flic: 1,
            canvas: 100,
            chunk: 0,
            x: 1864,
            y: 1929,
            clip: Some([1800, 1900, 2000, 2040]),
            size: Some((60, 67)),
            plain: false,
        });
        m.apply(Event::Fill { canvas: 100, rect: [1800, 1917, 200, 17], rgb: KEY_RGB, alpha: 255, clip: None });
        m.apply(Event::Fill { canvas: 100, rect: [1800, 1998, 200, 32], rgb: KEY_RGB, alpha: 255, clip: None });
        m.apply(Event::PaintBegin);
        m.apply(Event::Composite { canvas: 100, vtable: 1, origin: (0, 0), size: (2560, 2048), clip: [0, 0, 2560, 2048], keyed: true });
        m.apply(Event::PaintEnd);
        let flcs: Vec<_> = m.frame().draws.into_iter().filter(|d| matches!(d, ScreenDraw::Flc { .. })).collect();
        assert_eq!(flcs.len(), 1, "fighter strip below upper clear must survive: {flcs:?}");
        assert!(matches!(
            &flcs[0],
            ScreenDraw::Flc { x: 1864, y: 1929, clip: [1864, 1934, 1924, 1996], size: Some((60, 67)), .. }
        ), "{flcs:?}");

        // Tall unit crossing both clears: middle strip survives.
        let mut tall = UiModel::new(vec![], vec![]);
        tall.apply(Event::Size { image: 100, size: (2560, 2048) });
        tall.apply(Event::FlcLoaded { flic: 1, path: "Art/Units/Tall/Tall.flc".into() });
        tall.apply(Event::FlcBlit {
            flic: 1,
            canvas: 100,
            chunk: 0,
            x: 1864,
            y: 1920,
            clip: None,
            size: Some((60, 90)),
            plain: false,
        });
        tall.apply(Event::Fill { canvas: 100, rect: [1800, 1917, 200, 17], rgb: KEY_RGB, alpha: 255, clip: None });
        tall.apply(Event::Fill { canvas: 100, rect: [1800, 1998, 200, 32], rgb: KEY_RGB, alpha: 255, clip: None });
        tall.apply(Event::PaintBegin);
        tall.apply(Event::Composite { canvas: 100, vtable: 1, origin: (0, 0), size: (2560, 2048), clip: [0, 0, 2560, 2048], keyed: true });
        tall.apply(Event::PaintEnd);
        let tall_flcs: Vec<_> = tall.frame().draws.into_iter().filter(|d| matches!(d, ScreenDraw::Flc { .. })).collect();
        assert!(matches!(
            tall_flcs.as_slice(),
            [ScreenDraw::Flc { x: 1864, y: 1920, clip: [1864, 1934, 1924, 1998], size: Some((60, 90)), .. }]
        ), "{tall_flcs:?}");

        // Unknown-size (`size: None`) FLC preserves legacy fallback clipping.
        let mut unknown = UiModel::new(vec![], vec![]);
        unknown.apply(Event::Size { image: 100, size: (300, 300) });
        unknown.apply(Event::FlcLoaded { flic: 1, path: "Art/Units/Unknown/Unknown.flc".into() });
        unknown.apply(Event::FlcBlit {
            flic: 1,
            canvas: 100,
            chunk: 0,
            x: 50,
            y: 50,
            clip: Some([0, 0, 200, 200]),
            size: None,
            plain: false,
        });
        unknown.apply(Event::Fill { canvas: 100, rect: [0, 0, 200, 60], rgb: KEY_RGB, alpha: 255, clip: None });
        unknown.apply(Event::PaintBegin);
        unknown.apply(Event::Composite { canvas: 100, vtable: 1, origin: (0, 0), size: (300, 300), clip: [0, 0, 300, 300], keyed: true });
        unknown.apply(Event::PaintEnd);
        let unknown_flcs: Vec<_> = unknown.frame().draws.into_iter().filter(|d| matches!(d, ScreenDraw::Flc { .. })).collect();
        assert_eq!(unknown_flcs.len(), 1);
    }

    #[test]
    fn flc_survives_partial_copy_window_not_containing_origin() {
        let mut m = UiModel::new(vec![], vec![]);
        m.apply(Event::Size { image: 10, size: (300, 300) });
        m.apply(Event::Size { image: 20, size: (300, 300) });
        m.apply(Event::FlcLoaded { flic: 1, path: "Art/Units/Fighter/FighterDefault.flc".into() });
        m.apply(Event::FlcBlit {
            flic: 1,
            canvas: 10,
            chunk: 2,
            x: 10,
            y: 0,
            clip: None,
            size: Some((60, 67)),
            plain: false,
        });
        // Copy a window that excludes the origin (10, 0) but covers the lower body.
        m.apply(Event::Copy { from: 10, src: [10, 20, 60, 47], canvas: 20, x: 100, y: 120, keyed: false });
        // Disjoint copy emits nothing.
        m.apply(Event::Copy { from: 10, src: [200, 200, 50, 50], canvas: 20, x: 0, y: 0, keyed: false });
        m.apply(Event::PaintBegin);
        m.apply(Event::Composite { canvas: 20, vtable: 1, origin: (0, 0), size: (300, 300), clip: [0, 0, 300, 300], keyed: false });
        m.apply(Event::PaintEnd);
        let flcs: Vec<_> = m.frame().draws.into_iter().filter(|d| matches!(d, ScreenDraw::Flc { .. })).collect();
        assert_eq!(flcs.len(), 1, "{flcs:?}");
        assert!(matches!(
            &flcs[0],
            ScreenDraw::Flc { x: 100, y: 100, clip: [100, 120, 160, 167], size: Some((60, 67)), .. }
        ), "{flcs:?}");
    }

    #[test]
    fn flc_is_not_occluded_by_fill_covering_only_top_left_pixel() {
        let mut m = UiModel::new(vec![], vec![]);
        m.apply(Event::Size { image: 10, size: (200, 200) });
        m.apply(Event::FlcLoaded { flic: 1, path: "Art/Units/Fighter/FighterDefault.flc".into() });
        m.apply(Event::FlcBlit {
            flic: 1,
            canvas: 10,
            chunk: 0,
            x: 10,
            y: 20,
            clip: None,
            size: Some((60, 67)),
            plain: false,
        });
        // A 1x1 opaque fill at the top-left origin pixel must NOT occlude a 60x67 FLC.
        m.apply(Event::Fill { canvas: 10, rect: [10, 20, 1, 1], rgb: [1, 2, 3], alpha: 255, clip: None });
        m.apply(Event::PaintBegin);
        m.apply(Event::Composite { canvas: 10, vtable: 1, origin: (0, 0), size: (200, 200), clip: [0, 0, 200, 200], keyed: false });
        m.apply(Event::PaintEnd);
        assert!(m.frame().draws.iter().any(|d| matches!(d, ScreenDraw::Flc { .. })));

        // A fill covering the entire 60x67 bounds DOES occlude it.
        m.apply(Event::Fill { canvas: 10, rect: [10, 20, 60, 67], rgb: [4, 5, 6], alpha: 255, clip: None });
        m.apply(Event::PaintBegin);
        m.apply(Event::Composite { canvas: 10, vtable: 1, origin: (0, 0), size: (200, 200), clip: [0, 0, 200, 200], keyed: false });
        m.apply(Event::PaintEnd);
        assert!(!m.frame().draws.iter().any(|d| matches!(d, ScreenDraw::Flc { .. })));
    }

    #[test]
    fn flc_replacement_removes_split_strips_across_grid_cells() {
        // Place a 60x67 FLC straddling the 64-px DisplayList grid cell boundary
        // (y = 50..117), split it into strips in separate cells, then replace it
        // with a new frame of the same path and assert no stale strips remain.
        let mut m = UiModel::new(vec![], vec![]);
        m.apply(Event::Size { image: 10, size: (256, 256) });
        m.apply(Event::FlcLoaded { flic: 1, path: "Art/Units/Fighter/FighterDefault.flc".into() });
        m.apply(Event::FlcBlit {
            flic: 1,
            canvas: 10,
            chunk: 0,
            x: 10,
            y: 50,
            clip: None,
            size: Some((60, 67)),
            plain: false,
        });
        // Split across y = 64 by erasing a horizontal band at y = 60..70.
        m.apply(Event::Fill { canvas: 10, rect: [0, 60, 200, 10], rgb: KEY_RGB, alpha: 255, clip: None });
        // Now blit frame 1 of the same unit FLC: must remove BOTH strips (cells y=0 and y=1).
        m.apply(Event::FlcBlit {
            flic: 1,
            canvas: 10,
            chunk: 1,
            x: 10,
            y: 50,
            clip: None,
            size: Some((60, 67)),
            plain: false,
        });
        m.apply(Event::PaintBegin);
        m.apply(Event::Composite { canvas: 10, vtable: 1, origin: (0, 0), size: (256, 256), clip: [0, 0, 256, 256], keyed: true });
        m.apply(Event::PaintEnd);
        let flcs: Vec<_> = m.frame().draws.into_iter().filter(|d| matches!(d, ScreenDraw::Flc { .. })).collect();
        assert_eq!(flcs.len(), 1, "stale split strip across 64px cell boundary must be removed: {flcs:?}");
        assert!(matches!(&flcs[0], ScreenDraw::Flc { chunk: 1, .. }));
    }

    #[test]
    fn flc_crop_move_drops_disjoint_own_clip() {
        let mut m = UiModel::new(vec![], vec![]);
        m.apply(Event::Size { image: 10, size: (256, 256) });
        m.apply(Event::Size { image: 20, size: (256, 256) });
        m.apply(Event::FlcLoaded { flic: 1, path: "Art/Units/Fighter/FighterDefault.flc".into() });
        m.apply(Event::FlcBlit {
            flic: 1,
            canvas: 10,
            chunk: 0,
            x: 10,
            y: 10,
            clip: Some([10, 10, 40, 40]),
            size: Some((60, 67)),
            plain: false,
        });
        // Copy a window overlapping the FLC bounds [10..70, 10..77] but disjoint from its own clip [10..40, 10..40].
        m.apply(Event::Copy { from: 10, src: [45, 45, 25, 25], canvas: 20, x: 0, y: 0, keyed: false });
        m.apply(Event::PaintBegin);
        m.apply(Event::Composite { canvas: 20, vtable: 1, origin: (0, 0), size: (256, 256), clip: [0, 0, 256, 256], keyed: false });
        m.apply(Event::PaintEnd);
        assert!(m.frame().draws.is_empty(), "disjoint own clip must be dropped");
    }

    #[test]
    fn identical_text_runs_deduplicate_without_accumulating() {
        let mut m = UiModel::new(vec![], vec![]);
        m.apply(Event::Size { image: 77, size: (400, 200) });
        let run = TextRun {
            x: 20,
            y: 40,
            color: [255, 255, 255],
            face: "Lucida Sans".into(),
            height: -14,
            weight: 400,
            italic: false,
            underline: false,
            text: "Repeated popup label".into(),
            backdrop: None,
        };
        for _ in 0..1000 {
            m.apply(Event::TextClipped { canvas: 77, run: run.clone(), clip: [0, 0, 400, 200] });
        }
        m.apply(Event::PaintBegin);
        m.apply(Event::Composite { canvas: 77, vtable: 1, origin: (0, 0), size: (400, 200), clip: [0, 0, 400, 200], keyed: true });
        m.apply(Event::PaintEnd);
        let texts = m.frame().draws.iter().filter(|d| matches!(d, ScreenDraw::Text { .. })).count();
        assert_eq!(texts, 1, "identical Op::Text redraws must deduplicate rather than accumulate");
        assert_eq!(m.canvases[&77].len(), 1, "canvas display list must hold only one copy");
    }

    #[test]
    fn apply_after_snapshot_does_not_clone_shared_sprite_or_size_hashmaps() {
        let mut m = UiModel::new(vec![], vec![]).with_screen(999);
        for i in 0..1024u32 {
            m.apply(Event::Loaded { image: 1000 + i, path: format!("Art/img_{i}.pcx"), size: (32, 32) });
            m.apply(Event::Sliced { sprite: 5000 + i, image: 1000 + i, rect: [0, 0, 32, 32] });
        }
        m.apply(Event::Present { rect: None });
        let snap1 = m.snapshot();
        let sprites_base_ptr = snap1.sprites.base_ptr();
        let sizes_base_ptr = snap1.sizes.base_ptr();
        assert_eq!(m.sprites.base_ptr(), sprites_base_ptr);
        assert_eq!(m.sizes.base_ptr(), sizes_base_ptr);
        assert!(m.sprites.overlay.is_empty());
        assert!(m.sizes.overlay.is_empty());

        // Mutating sprites and sizes while `snap1` is live must NEVER clone the
        // shared base HashMap via `Arc::make_mut`; mutations land in `overlay`.
        m.apply(Event::Loaded { image: 1000, path: "Art/replaced.pcx".into(), size: (64, 64) });
        m.apply(Event::Sliced { sprite: 5000, image: 1000, rect: [1, 2, 64, 64] });
        m.apply(Event::Reset { sprite: 5001 });
        m.apply(Event::Copied { sprite: 5002, source: 5000 });
        m.apply(Event::Cleared { image: 1001 });
        assert_eq!(m.sprites.base_ptr(), sprites_base_ptr, "apply must not clone shared sprites base");
        assert_eq!(m.sizes.base_ptr(), sizes_base_ptr, "apply must not clone shared sizes base");

        // Snapshot isolation stays exact.
        assert!(matches!(snap1.sprite_source(5000), Some(Source::File { path, .. }) if path == "Art/img_0.pcx"));
        assert!(snap1.sprite_source(5001).is_some());
        assert_eq!(snap1.sizes.get(&1000), Some(&(32, 32)));
        assert_eq!(snap1.sizes.get(&1001), Some(&(32, 32)));
        assert!(matches!(m.sprite_source(5000), Some(Source::File { path, .. }) if path == "Art/replaced.pcx"));
        assert!(m.sprite_source(5001).is_none());
        assert!(matches!(m.sprite_source(5002), Some(Source::File { path, .. }) if path == "Art/replaced.pcx"));
        assert_eq!(m.sizes.get(&1000), Some(&(64, 64)));
        assert_eq!(m.sizes.get(&1001), None);

        // Next Present commits only a tiny delta node on top of the SAME root Base Arc!
        m.apply(Event::Present { rect: None });
        let snap2 = m.snapshot();
        assert_eq!(snap2.sprites.root_base_ptr(), sprites_base_ptr, "small delta must reuse root Base Arc");
        assert_eq!(snap2.sizes.root_base_ptr(), sizes_base_ptr, "small delta must reuse root Base Arc");
        assert!(matches!(snap1.sprite_source(5000), Some(Source::File { path, .. }) if path == "Art/img_0.pcx"));
        assert!(matches!(snap2.sprite_source(5000), Some(Source::File { path, .. }) if path == "Art/replaced.pcx"));
        assert!(snap2.sprite_source(5001).is_none());

        // Even 25 consecutive 1-sprite Presents squash deltas onto the SAME root Base Arc.
        for step in 0..25u32 {
            m.apply(Event::Sliced { sprite: 5000, image: 1000, rect: [step as i32, 0, 16, 16] });
            m.apply(Event::Present { rect: None });
        }
        let snap3 = m.snapshot();
        assert_eq!(snap3.sprites.root_base_ptr(), sprites_base_ptr, "delta squash must preserve root Base Arc");
        assert!(matches!(snap3.sprite_source(5000), Some(Source::File { rect: [24, 0, 16, 16], .. })));
        assert_eq!(snap3.sprites.len(), 1023);
    }
}
