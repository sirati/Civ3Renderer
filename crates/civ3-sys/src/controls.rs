//! The game's controls on screen that take the mouse: buttons, list
//! entries, lists, check boxes, context menu entries, the advisors' tabs,
//! text links (docs §16.11). Found the way the mouse hit test (0x609030)
//! finds them: the form tree from the roots (only the modal form's tree and
//! its companion while a modal form is open), forms hidden along their
//! parent chain left out.
//!
//! Reads go through [`Mem`] so the walk can be tested without the game.
//! Only the PCGames build is decoded.

use std::cell::RefCell;
use std::collections::HashMap;

use inproc::Ptr32;
use inproc::mem::{BulkReader, MemSlice};

use crate::Build;

pub mod setup;
pub use setup::{TitleLayout, title_layout};
pub mod advisors;
pub mod end_screens;
pub mod form_hit;
pub mod multiplayer;
pub mod screens;
pub mod wheel;

/// Reads the game's memory (`None` where it cannot be read).
pub trait Mem {
    fn u32(&self, addr: u32) -> Option<u32>;
    fn u8(&self, addr: u32) -> Option<u8>;
    /// Semantic regions from the interface's file geometry, when the native
    /// pixel map is intentionally absent. None uses the game's bytes.
    fn index_regions(&self, _pcx: u32) -> Option<Vec<(u8, [i32; 4])>> { None }
    /// One guarded block read, used for the native setup screens' indexed
    /// hit maps. The live implementation avoids one protection check per pixel.
    fn read_bytes(&self, addr: u32, len: usize) -> Option<Vec<u8>> {
        (0..len).map(|i| self.u8(addr.checked_add(u32::try_from(i).ok()?)?)).collect()
    }
    /// Copies up to `buf.len()` bytes starting at `addr` into `buf` (splitting
    /// cleanly at 4 KiB page boundaries on trailing unmapped pages). Returns
    /// `None` when bulk struct reads are unavailable so callers fall back to
    /// `u32`/`u8`.
    fn read_struct(&self, _addr: u32, _buf: &mut [u8]) -> Option<usize> {
        None
    }
    /// Whether `.text`/vtable bytes read through this `Mem` are immutable for
    /// the lifetime of the process (true for [`Live`], false for test fakes
    /// and replay recorders).
    fn cache_immutable_code(&self) -> bool {
        false
    }
    fn i32(&self, addr: u32) -> Option<i32> {
        self.u32(addr).map(|v| v as i32)
    }
}

/// This process's memory, read guarded.
pub struct Live;

impl Mem for Live {
    fn u32(&self, addr: u32) -> Option<u32> {
        Ptr32::<u32>::new(addr).read().ok()
    }
    fn u8(&self, addr: u32) -> Option<u8> {
        Ptr32::<u8>::new(addr).read().ok()
    }
    fn read_bytes(&self, addr: u32, len: usize) -> Option<Vec<u8>> {
        Ptr32::<u8>::new(addr).read_array(len).ok()
    }
    fn read_struct(&self, addr: u32, buf: &mut [u8]) -> Option<usize> {
        inproc::mem::read_bytes_into(addr, buf).ok()
    }
    fn cache_immutable_code(&self) -> bool {
        true
    }
}

impl form_hit::HitMem for Live {
    fn write_u32(&self, addr: u32, value: u32) -> Option<()> {
        Ptr32::<u32>::new(addr).write(&value).ok()
    }
}

/// What a control is.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ControlKind {
    /// Clicked: buttons, check box items, context menu entries, tabs, links.
    Button,
    /// An entry of a list box.
    ListItem,
    /// A native slider, with normalized knob position and screen travel.
    Slider { track: [i32; 4], value: i32 },
    /// A list box whose entries scroll with the wheel: they scroll in
    /// `scroll` (screen x, y, w, h), `step` pixels a wheel message.
    List { scroll: [i32; 4], step: i32 },
}

/// A control in screen (game client) pixels: x, y, w, h.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Control {
    pub rect: [i32; 4],
    pub kind: ControlKind,
    /// The same while the control is there: its object's address, with the
    /// entry's index above it for parts of one.
    pub id: u64,
}

/// Where the game keeps its forms, and the classes it clicks (PCGames).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Sites {
    /// `Base_Form*` roots (index 0 topmost) and their count.
    pub roots: u32,
    pub root_count: u32,
    /// The modal form and its companion (both 0 when none).
    pub modal: u32,
    pub companion: u32,
    /// The interface panel (`Main_GUI`, Main_Screen_Form+0x5450): its
    /// buttons are known by their places in it.
    pub main_gui: u32,
    /// The advisors' form (its six tabs are tested in its code, 0x49D6D0).
    pub advisor: u32,
}

pub fn sites(build: Build) -> Option<Sites> {
    match build {
        Build::PcGames => Some(Sites {
            roots: 0xCA_CB10,
            root_count: 0xCA_D3C4,
            modal: 0xCA_D384,
            companion: 0xCA_D380,
            main_gui: 0x9F_DB10,
            advisor: 0x9A_FD58,
        }),
        Build::Steam => Some(Sites {
            roots: 0xCC_F420,
            root_count: 0xCC_FCDC,
            modal: 0xCC_FC9C,
            companion: 0xCC_FC98,
            main_gui: 0xA2_0350,
            advisor: 0x9D_2540,
        }),
        Build::Gog => None,
    }
}

// `Base_Form` (docs §16.5; offsets from the object's start).
const STATUS1: u32 = 0x9C;
const STATUS2: u32 = 0xA0;
const PARENT: u32 = 0x130;
const LEFT: u32 = 0x1AC;
const CLIENT: u32 = 0x1BC;
const CLIP: u32 = 0x1DC;
const CHILDREN: u32 = 0x224;
const CHILD_COUNT: u32 = 0x22C;
/// Text links (e.g. the Civilopedia's): 32-byte entries, a RECT at +4, in
/// the form's own pixels; their count.
const LINKS: u32 = 0x378;
const LINK_COUNT: u32 = 0x380;

/// Status1: coordinates relative to the parent; relative to the parent's
/// frame; the form itself never takes the mouse; the wheel scrolls it (a
/// list); composited colour-keyed.
const RELATIVE: u32 = 0x20;
const FRAME_RELATIVE: u32 = 0x8000;
const NO_MOUSE: u32 = 0x2;
const WHEEL: u32 = 0x8;
const KEYED: u32 = 0x100_0000;

/// Controls activated by a click: `Button`, its city screen subclass,
/// their base, and the editable `TextBox` (focus/caret via native input).
const BUTTON_VTABLES: [u32; 8] = [
    0x66_56C0, 0x66_5F20, 0x67_1550, 0x66_7188,
    0x68_2728, 0x68_2F78, 0x68_E700, 0x68_4234,
];
/// `Context_Menu` and its subclass.
pub const CONTEXT_MENU_VTABLES: [u32; 4] = [0x67_1AC0, 0x66_B240, 0x68_EDCC, 0x68_8340];
/// The list a combo box opens (measured: the Science Advisor's "need
/// direction" tech box): a modal form of its own, composed over the dialog
/// holding the box (its frame; the entries are a list form, 0x666908,
/// inside it). The box itself is a form of vtable 0x672328.
pub const COMBO_LIST_VTABLES: [u32; 2] = [0x67_2160, 0x68_F620];
/// A check box group's form part (`CheckBox` + 0x20).
const CHECKBOX_VTABLES: [u32; 2] = [0x67_1C70, 0x68_EFB0];
/// Where every list box's draw thunk (vtable +0x58) ends.
const LIST_DRAWS: [u32; 2] = [0x61_81E0, 0x63_8280];

/// Deepest form tree walked, most children of a form, entries of a list.
const MAX_DEPTH: u32 = 16;
const MAX_CHILDREN: u32 = 256;
const MAX_ITEMS: u32 = 512;

/// Ids of parts of a control: the control's address above, the part
/// below, tagged by kind.
fn part_id(object: u32, tag: u32, index: u32) -> u64 {
    (object as u64) << 32 | (tag | index) as u64
}
const TAG_ITEM: u32 = 0;
const TAG_LINK: u32 = 0x1000_0000;
pub(crate) const TAG_MENU: u32 = 0x2000_0000;
/// Regions clicked by Main_GUI's own mouse handler, with no Button form.
pub(crate) const TAG_STATUS: u32 = 0x3000_0000;
pub(crate) const STATUS_ORB: u32 = 0;
pub(crate) const STATUS_UNIT_PICTURE: u32 = 1;
pub(crate) const TAG_CHECK: u32 = 0x4000_0000;
pub(crate) const TAG_TAB: u32 = 0x8000_0000;
pub(crate) const TAG_CHOICE: u32 = 0x0800_0000;

fn rect_at(mem: &dyn Mem, at: u32) -> Option<[i32; 4]> {
    Some([mem.i32(at)?, mem.i32(at + 4)?, mem.i32(at + 8)?, mem.i32(at + 12)?])
}

/// x, y, w, h of the intersection (empty: w or h 0).
fn intersect([ax, ay, aw, ah]: [i32; 4], [bx, by, bw, bh]: [i32; 4]) -> [i32; 4] {
    let (x0, y0) = (ax.max(bx), ay.max(by));
    let (x1, y1) = ((ax + aw).min(bx + bw), (ay + ah).min(by + bh));
    [x0, y0, (x1 - x0).max(0), (y1 - y0).max(0)]
}

fn empty(r: [i32; 4]) -> bool {
    r[2] <= 0 || r[3] <= 0
}

fn contains([x, y, w, h]: [i32; 4], (px, py): (i32, i32)) -> bool {
    px >= x && py >= y && px < x + w && py < y + h
}

/// `Base_Form::local_to_screen(0, 0)` (0x604A00).
fn origin(mem: &dyn Mem, form: u32, depth: u32) -> Option<(i32, i32)> {
    let mut x = mem.i32(form + LEFT)? + mem.i32(form + CLIENT)?;
    let mut y = mem.i32(form + LEFT + 4)? + mem.i32(form + CLIENT + 4)?;
    let status = mem.u32(form + STATUS1)?;
    let parent = mem.u32(form + PARENT)?;
    if status & RELATIVE != 0 && parent != 0 && depth < MAX_DEPTH {
        let (px, py) = origin(mem, parent, depth + 1)?;
        x += px;
        y += py;
        if status & FRAME_RELATIVE != 0 {
            x -= mem.i32(parent + LEFT)?;
            y -= mem.i32(parent + LEFT + 4)?;
        }
    }
    Some((x, y))
}

/// A form as the mouse sees it.
#[derive(Copy, Clone, Debug)]
struct Form {
    addr: u32,
    vtable: u32,
    status1: u32,
    /// Screen position of its pixel (0, 0), its size.
    origin: (i32, i32),
    size: (i32, i32),
    /// Where it shows on the screen (its rectangle within its clip).
    shown: [i32; 4],
}

/// Raw `Base_Form` fields decoded from one bulk struct read (or fallback
/// `Mem` reads), avoiding 16+ individual `ReadProcessMemory` syscalls per form.
#[derive(Copy, Clone, Debug)]
struct RawForm {
    addr: u32,
    vtable: u32,
    status1: u32,
    status2: u32,
    parent: u32,
    left: [i32; 4],
    client: (i32, i32),
    clip: [i32; 4],
    children: u32,
    child_count: u32,
    click_callback: Option<u32>,
    links: Option<u32>,
    link_count: Option<u32>,
}

const FORM_MIN_LEN: usize = (CHILD_COUNT + 4) as usize;
const FORM_CLICK_LEN: usize = (CLICK_CALLBACK + 4) as usize;
const FORM_FULL_LEN: usize = (LINK_COUNT + 4) as usize;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum VtableDraw {
    None,
    DirectList { subtract: u32 },
    DirectChoice { subtract: u32, target: u32 },
    TypedDispatcher { subtract: u32, types: u32, idx_table: u32, jump_table: u32 },
}

thread_local! {
    static FORM_BUF: RefCell<[u8; FORM_FULL_LEN]> = const { RefCell::new([0u8; FORM_FULL_LEN]) };
    static FORM_BULK: RefCell<BulkReader> = RefCell::new(BulkReader::with_limits(512, 128 * 1024));
    /// Immutable `.text`/vtable draw-thunk classification cache (only consulted
    /// when `mem.cache_immutable_code()` is true).
    static VTABLE_DRAW_CACHE: RefCell<HashMap<u32, VtableDraw>> = RefCell::new(HashMap::new());
    /// Immutable `.text` jump-table target cache `(idx_table, jump_table, t) -> Option<(add, target)>`.
    static DISPATCH_ENTRY_CACHE: RefCell<HashMap<(u32, u32, u32), Option<(u32, u32)>>> = RefCell::new(HashMap::new());
    /// Immutable vtable mouse-handler override cache (`acts_on_clicks`).
    static MOUSE_VTABLE_CACHE: RefCell<HashMap<u32, bool>> = RefCell::new(HashMap::new());
}

fn decode_raw_form(addr: u32, bytes: &[u8]) -> Option<RawForm> {
    if bytes.len() < FORM_MIN_LEN {
        return None;
    }
    let s = MemSlice::new(addr, bytes);
    let rect = |at: u32| -> Option<[i32; 4]> {
        let a = at as usize;
        Some([s.read_i32(a).ok()?, s.read_i32(a + 4).ok()?, s.read_i32(a + 8).ok()?, s.read_i32(a + 12).ok()?])
    };
    Some(RawForm {
        addr,
        vtable: s.read_u32(0).ok()?,
        status1: s.read_u32(STATUS1 as usize).ok()?,
        status2: s.read_u32(STATUS2 as usize).ok()?,
        parent: s.read_u32(PARENT as usize).ok()?,
        left: rect(LEFT)?,
        client: (s.read_i32(CLIENT as usize).ok()?, s.read_i32((CLIENT + 4) as usize).ok()?),
        clip: rect(CLIP)?,
        children: s.read_u32(CHILDREN as usize).ok()?,
        child_count: s.read_u32(CHILD_COUNT as usize).ok()?,
        click_callback: (bytes.len() >= FORM_CLICK_LEN).then(|| s.read_u32(CLICK_CALLBACK as usize).ok()).flatten(),
        links: (bytes.len() >= FORM_FULL_LEN).then(|| s.read_u32(LINKS as usize).ok()).flatten(),
        link_count: (bytes.len() >= FORM_FULL_LEN).then(|| s.read_u32(LINK_COUNT as usize).ok()).flatten(),
    })
}

fn read_raw_form(mem: &dyn Mem, addr: u32, require_visible: bool) -> Option<RawForm> {
    let bulk = FORM_BUF.with_borrow_mut(|buf| {
        let n = mem.read_struct(addr, buf)?;
        decode_raw_form(addr, &buf[..n])
    });
    if let Some(raw) = bulk {
        return (!require_visible || raw.status2 & 1 != 0).then_some(raw);
    }
    let status2 = if require_visible {
        let s = mem.u32(addr + STATUS2)?;
        if s & 1 == 0 {
            return None;
        }
        s
    } else {
        mem.u32(addr + STATUS2).unwrap_or(0)
    };
    let left = rect_at(mem, addr + LEFT)?;
    let client = (mem.i32(addr + CLIENT)?, mem.i32(addr + CLIENT + 4)?);
    let status1 = mem.u32(addr + STATUS1)?;
    let parent = mem.u32(addr + PARENT)?;
    let clip = rect_at(mem, addr + CLIP)?;
    let vtable = mem.u32(addr)?;
    Some(RawForm {
        addr,
        vtable,
        status1,
        status2,
        parent,
        left,
        client,
        clip,
        children: mem.u32(addr + CHILDREN).unwrap_or(0),
        child_count: mem.u32(addr + CHILD_COUNT).unwrap_or(0),
        click_callback: None,
        links: None,
        link_count: None,
    })
}

fn prefetch_raw_forms(addrs: &[u32]) -> Vec<Option<RawForm>> {
    let mut out = vec![None; addrs.len()];
    FORM_BULK.with_borrow_mut(|bulk| {
        bulk.clear();
        for &addr in addrs {
            bulk.push(addr, if addr == 0 { 0 } else { FORM_FULL_LEN });
        }
        bulk.execute_each(|idx, res| {
            if let Ok(slice) = res {
                out[idx] = decode_raw_form(addrs[idx], slice.as_bytes());
            }
        });
    });
    out
}

impl RawForm {
    fn visible(&self) -> bool {
        self.status2 & 1 != 0
    }

    fn resolve_origin(&self, mem: &dyn Mem, parent_info: Option<(u32, (i32, i32), (i32, i32))>, depth: u32) -> Option<(i32, i32)> {
        let mut x = self.left[0] + self.client.0;
        let mut y = self.left[1] + self.client.1;
        if self.status1 & RELATIVE != 0 && self.parent != 0 && depth < MAX_DEPTH {
            if let Some((_, p_origin, p_left)) = parent_info.filter(|p| p.0 == self.parent) {
                x += p_origin.0;
                y += p_origin.1;
                if self.status1 & FRAME_RELATIVE != 0 {
                    x -= p_left.0;
                    y -= p_left.1;
                }
            } else {
                let (px, py) = origin(mem, self.parent, depth + 1)?;
                x += px;
                y += py;
                if self.status1 & FRAME_RELATIVE != 0 {
                    x -= mem.i32(self.parent + LEFT)?;
                    y -= mem.i32(self.parent + LEFT + 4)?;
                }
            }
        }
        Some((x, y))
    }

    fn to_form(&self, mem: &dyn Mem, parent_info: Option<(u32, (i32, i32), (i32, i32))>) -> Option<Form> {
        let origin = self.resolve_origin(mem, parent_info, 0)?;
        let size = (self.left[2] - self.left[0], self.left[3] - self.left[1]);
        let [cl, ct, cr, cb] = self.clip;
        let shown = intersect([origin.0, origin.1, size.0, size.1], [cl, ct, cr - cl, cb - ct]);
        Some(Form { addr: self.addr, vtable: self.vtable, status1: self.status1, origin, size, shown })
    }
}

impl Form {
    fn read(mem: &dyn Mem, addr: u32) -> Option<Form> {
        let raw = read_raw_form(mem, addr, false)?;
        raw.to_form(mem, None)
    }

    /// A rectangle in its own pixels on the screen, cut to where it shows.
    fn on_screen(&self, [x, y, w, h]: [i32; 4]) -> [i32; 4] {
        intersect([self.origin.0 + x, self.origin.1 + y, w, h], self.shown)
    }
}

fn read_u32_array(mem: &dyn Mem, base: u32, count: usize) -> Vec<u32> {
    if base == 0 || count == 0 {
        return Vec::new();
    }
    if mem.cache_immutable_code()
        && let Some(bytes) = mem.read_bytes(base, count * 4)
        && bytes.len() == count * 4
    {
        return bytes
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
            .collect();
    }
    (0..count).filter_map(|i| mem.u32(base + 4 * i as u32)).collect()
}

/// Where form `addr` (a `Base_Form*`) shows on the screen (x, y, w, h).
pub fn form_rect(mem: &dyn Mem, addr: u32) -> Option<[i32; 4]> {
    Form::read(mem, addr).map(|f| [f.origin.0, f.origin.1, f.size.0, f.size.1])
}

fn visible(mem: &dyn Mem, form: u32) -> bool {
    mem.u32(form + STATUS2).is_some_and(|s| s & 1 != 0)
}

/// The game's clickable controls now, topmost first. Controls covered by
/// an opaque form above them (another root) are left out.
pub fn controls(mem: &dyn Mem, sites: &Sites) -> Vec<Control> {
    let modal = mem.u32(sites.modal).unwrap_or(0);
    let roots: Vec<u32> = if modal != 0 {
        // Only the modal form's tree and its companion take the mouse.
        [modal, mem.u32(sites.companion).unwrap_or(0)].into_iter().filter(|&f| f != 0).collect()
    } else {
        let n = mem.u32(sites.root_count).unwrap_or(0).min(MAX_CHILDREN) as usize;
        read_u32_array(mem, sites.roots, n).into_iter().filter(|&f| f != 0).collect()
    };
    let prefetched = (mem.cache_immutable_code() && roots.len() > 1).then(|| prefetch_raw_forms(&roots));
    let known = known_buttons(sites);
    let mut out = Vec::new();
    // Opaque roots above: what they cover does not take the mouse.
    let mut covers: Vec<[i32; 4]> = Vec::new();
    for (idx, root) in roots.into_iter().enumerate() {
        let mut found = Vec::new();
        let pre = prefetched.as_ref().and_then(|v| v[idx]);
        let form = walk(mem, sites, &known, root, pre, None, 0, &mut found);
        out.extend(found.into_iter().filter(|c: &Control| {
            let [x, y, w, h] = c.rect;
            !covers.iter().any(|&r| contains(r, (x + w / 2, y + h / 2)))
        }));
        if let Some(f) = form.filter(|f| f.status1 & KEYED == 0) {
            covers.push(f.shown);
        }
    }
    out
}

/// One form of the tree the mouse sees, for tracing ([`form_tree`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormLine {
    pub depth: u32,
    pub addr: u32,
    pub vtable: u32,
    pub status1: u32,
    pub visible: bool,
    /// x, y, w, h on the screen (within its clip).
    pub shown: [i32; 4],
    pub children: u32,
    /// As a list box: its parts, entry count, first shown, shown, and
    /// whether its layout reads sanely.
    pub list: Option<(ListParts, i32, i32, i32, bool)>,
    /// As a control of a kind by a type field: where its draw goes.
    pub typed: Option<u32>,
}

/// Every form the walk of [`controls`] visits (hidden ones too, not their
/// children), depth first: what a trace shows to find controls it misses.
pub fn form_tree(mem: &dyn Mem, sites: &Sites) -> Vec<FormLine> {
    let modal = mem.u32(sites.modal).unwrap_or(0);
    let roots: Vec<u32> = if modal != 0 {
        [modal, mem.u32(sites.companion).unwrap_or(0)].into_iter().filter(|&f| f != 0).collect()
    } else {
        let n = mem.u32(sites.root_count).unwrap_or(0).min(MAX_CHILDREN);
        (0..n).filter_map(|i| mem.u32(sites.roots + 4 * i)).filter(|&f| f != 0).collect()
    };
    fn visit(mem: &dyn Mem, addr: u32, depth: u32, out: &mut Vec<FormLine>) {
        if depth > MAX_DEPTH || out.len() > 4096 {
            return;
        }
        let Some(form) = Form::read(mem, addr) else { return };
        let visible = visible(mem, addr);
        let n = mem.u32(addr + CHILD_COUNT).unwrap_or(0).min(MAX_CHILDREN);
        let list = list_parts(mem, &form).map(|p| {
            let count = mem.i32(p.items + L_COUNT).unwrap_or(-1);
            let first = mem.i32(p.list + G_FIRST).unwrap_or(-1);
            let shown = mem.i32(p.list + G_SHOWN).unwrap_or(-1);
            let sane = ItemLayout::read(mem, p.items).is_some_and(|l| l.sane());
            (p, count, first, shown, sane)
        });
        let typed = typed_draw(mem, &form).map(|(_, target)| target);
        out.push(FormLine { depth, addr, vtable: form.vtable, status1: form.status1, visible, shown: form.shown, children: n, list, typed });
        if !visible {
            return;
        }
        let children = mem.u32(addr + CHILDREN).unwrap_or(0);
        if children != 0 {
            for i in 0..n {
                if let Some(c) = mem.u32(children + 4 * i).filter(|&c| c != 0 && c != addr) {
                    visit(mem, c, depth + 1, out);
                }
            }
        }
    }
    let mut out = Vec::new();
    for root in roots {
        visit(mem, root, 0, &mut out);
    }
    out
}

/// The interface panel's buttons by place: Advisors, Menu, Geography,
/// Civilopedia, the 8 map navigator buttons, the 7 right panel buttons, the
/// 42 unit command buttons (`Button` 0x6D4 bytes, `Command_Button` 0x6DC).
fn known_buttons(sites: &Sites) -> Vec<u32> {
    let g = sites.main_gui;
    let mut out = vec![g + 0x845C, g + 0x8B30, g + 0x9204, g + 0x98D8];
    out.extend((0..8).map(|i| g + 0x9FAC + i * 0x6D4));
    out.extend((0..7).map(|i| g + 0xD64C + i * 0x6D4));
    out.extend((0..42).map(|i| g + 0x1_6CE4 + i * 0x6DC));
    out
}

fn walk(
    mem: &dyn Mem,
    sites: &Sites,
    known: &[u32],
    addr: u32,
    prefetched: Option<RawForm>,
    parent_info: Option<(u32, (i32, i32), (i32, i32))>,
    depth: u32,
    out: &mut Vec<Control>,
) -> Option<Form> {
    if depth > MAX_DEPTH {
        return None;
    }
    let raw = match prefetched {
        Some(raw) => {
            if !raw.visible() {
                return None;
            }
            raw
        }
        None => read_raw_form(mem, addr, true)?,
    };
    let form = raw.to_form(mem, parent_info)?;
    // (What this form and its children give: if nothing, it may be a
    // control of a class not decoded here.)
    let start = out.len();
    // Children first: the hit test tries them before their parent, from
    // the first, the first hit winning. What an opaque child (one taking
    // the mouse on all of its rectangle) covers of a later one does not
    // take the mouse: e.g. `Main_GUI`'s buttons under the victory screen
    // or the ranking, earlier children of the main screen form.
    let n = raw.child_count.min(MAX_CHILDREN) as usize;
    if raw.children != 0 && n > 0 {
        let child_ptrs: Vec<u32> = read_u32_array(mem, raw.children, n)
            .into_iter()
            .filter(|&c| c != 0 && c != addr)
            .collect();
        let child_raws = (mem.cache_immutable_code() && child_ptrs.len() > 1)
            .then(|| prefetch_raw_forms(&child_ptrs));
        let my_parent_info = Some((addr, form.origin, (raw.left[0], raw.left[1])));
        let mut covers: Vec<[i32; 4]> = Vec::new();
        for (idx, c) in child_ptrs.into_iter().enumerate() {
            let mut found = Vec::new();
            let c_pre = child_raws.as_ref().and_then(|v| v[idx]);
            let child_form = walk(mem, sites, known, c, c_pre, my_parent_info, depth + 1, &mut found);
            out.extend(found.into_iter().filter(|c| {
                let [x, y, w, h] = c.rect;
                !covers.iter().any(|&r| contains(r, (x + w / 2, y + h / 2)))
            }));
            if let Some(f) = child_form.filter(|f| f.status1 & (KEYED | NO_MOUSE) == 0) {
                covers.push(f.shown);
            }
        }
    }
    if empty(form.shown) {
        return Some(form);
    }
    if form.status1 & NO_MOUSE != 0 {
        return Some(form);
    }
    links_with_raw(mem, &form, &raw, out);
    if addr == sites.advisor {
        tabs(&form, out);
    }
    if addr == sites.main_gui {
        status_panel(mem, &form, out);
    }
    setup::controls(mem, &form, out);
    advisors::controls(mem, &form, out);
    screens::controls(mem, &form, out);
    end_screens::controls(mem, &form, out);
    multiplayer::controls(mem, &form, out);
    if let Some(slider) = crate::sliders::Slider::read(mem, addr) {
        let [x, y, w, h] = slider.track;
        out.push(Control {
            rect: form.shown,
            kind: ControlKind::Slider { track: [form.origin.0 + x, form.origin.1 + y, w, h], value: slider.normalized() },
            id: addr as u64,
        });
    } else if BUTTON_VTABLES.contains(&form.vtable) || known.contains(&addr) {
        out.push(Control { rect: form.shown, kind: ControlKind::Button, id: addr as u64 });
    } else if CONTEXT_MENU_VTABLES.contains(&form.vtable) {
        context_menu(mem, &form, out);
    } else if CHECKBOX_VTABLES.contains(&form.vtable) {
        check_boxes(mem, &form, out);
    } else {
        let draw = classify_vtable_draw(mem, form.vtable);
        let typed = resolve_typed_draw(mem, &form, draw);
        if let Some(list) = list_parts_from(mem, &form, draw, typed) {
            list_box(mem, &form, list, out);
        } else {
            choice_group_from(mem, &form, typed, out);
        }
    }
    // Every control is reachable, whatever its class: a form that takes
    // clicks, the size of a control, holding none of its own (a combo
    // box's box, a dialog's own buttons of another class) is one. (Larger
    // forms are screens and panels: their contents are their controls.)
    if out.len() == start && control_sized(form.shown) && acts_on_clicks_with_raw(mem, &form, &raw) {
        out.push(Control { rect: form.shown, kind: ControlKind::Button, id: addr as u64 });
    }
    Some(form)
}

/// The most a control of an undecoded class spans (driver pixels): a
/// dialog's button or a combo box, never a screen or a panel of them.
const MAX_CONTROL: (i32, i32) = (400, 160);

fn control_sized([_, _, w, h]: [i32; 4]) -> bool {
    w > 0 && h > 0 && w <= MAX_CONTROL.0 && h <= MAX_CONTROL.1
}

/// A form's click callback, `cdecl (x, y)`, which `Base_Form`'s click
/// (0x605920) calls when it is set.
const CLICK_CALLBACK: u32 = 0x244;
/// `Base_Form`'s left button down and up (vtable +0x150, +0x154): a class
/// with its own reacts to clicks itself (a `Button`, a combo box).
const BASE_MOUSE: [(u32, [u32; 2]); 2] = [(0x150, [0x60_8960, 0x62_17E0]), (0x154, [0x60_8A40, 0x62_19A0])];

fn vtable_acts_on_clicks(mem: &dyn Mem, vtable: u32) -> bool {
    if mem.cache_immutable_code()
        && let Some(cached) = MOUSE_VTABLE_CACHE.with_borrow(|c| c.get(&vtable).copied())
    {
        return cached;
    }
    let result = BASE_MOUSE
        .iter()
        .any(|&(slot, bases)| mem.u32(vtable + slot).is_some_and(|f| f != 0 && !bases.contains(&f)));
    if mem.cache_immutable_code() {
        MOUSE_VTABLE_CACHE.with_borrow_mut(|c| {
            c.insert(vtable, result);
        });
    }
    result
}

/// Whether a click on `form` does something: it has a click callback, or
/// its class handles the left button itself.
fn acts_on_clicks_with_raw(mem: &dyn Mem, form: &Form, raw: &RawForm) -> bool {
    let cb = raw.click_callback.or_else(|| mem.u32(form.addr + CLICK_CALLBACK));
    cb.is_some_and(|c| c != 0) || vtable_acts_on_clicks(mem, form.vtable)
}

// Main_GUI::handle_click_in_status_panel (PCGames 0x555F30) tests these
// regions itself; neither is a Button in the form tree. Its status orb
// skips the active unit, or ends a ready turn. The unit picture centres
// the map on the active unit. Keep their native coordinates and let the
// normal mouse dispatch run that handler, including C3X's wrapper.
const MAIN_GUI_IN_SCREEN: u32 = 0x5450;
const TURN_END_FLAG: u32 = 0x2E198;
const GUI_ENABLED: u32 = 0x585;
const UNIT_STATUS_RECT: u32 = 0x13FE8;

fn status_panel(mem: &dyn Mem, form: &Form, out: &mut Vec<Control>) {
    if !mem.u8(form.addr + GUI_ENABLED).is_some_and(|v| v != 0) {
        return;
    }
    let Some(main) = form.addr.checked_sub(MAIN_GUI_IN_SCREEN) else { return };
    let unit = mem.u32(main + crate::layout::MAIN_SCREEN_FORM_CURRENT_UNIT).unwrap_or(0);
    let end_turn = mem.u8(main + TURN_END_FLAG).is_some_and(|v| v != 0);
    if unit == 0 && !end_turn {
        return;
    }
    let Some([l, t, r, b]) = rect_at(mem, form.addr + UNIT_STATUS_RECT) else { return };
    if r <= l || b <= t {
        return;
    }
    let middle = t + (b - t) / 2;
    // The native tests include x=L..L+47, y=middle..middle+28, but
    // exactly y=middle goes to the upper status row in its outer branch.
    let orb = form.on_screen([l, middle + 1, 48, 28]);
    if !empty(orb) {
        out.push(Control { rect: orb, kind: ControlKind::Button, id: part_id(form.addr, TAG_STATUS, STATUS_ORB) });
    }
    if unit != 0 {
        // Beyond the orb, the lower half's native action centres the
        // current unit. The upper half contains individual stack icons
        // and is deliberately not one large, misleading target.
        let picture = form.on_screen([l + 48, middle + 1, r - l - 47, b - middle]);
        if !empty(picture) {
            out.push(Control { rect: picture, kind: ControlKind::Button, id: part_id(form.addr, TAG_STATUS, STATUS_UNIT_PICTURE) });
        }
    }
}

/// Native hit strip of the unit/cargo icons in Main_GUI's upper status
/// panel (0x556220). The individual icons are identified in the captured
/// canvas, because their artwork may use scenario-specific icon indices.
/// Only the main HUD's own published actions permit this region.
pub fn status_unit_row(mem: &dyn Mem, sites: &Sites, controls: &[Control]) -> Option<(u32, [i32; 4])> {
    if !controls.iter().any(|c| c.id == part_id(sites.main_gui, TAG_STATUS, STATUS_UNIT_PICTURE)) {
        return None;
    }
    let form = Form::read(mem, sites.main_gui)?;
    let [l, t, r, b] = rect_at(mem, sites.main_gui + UNIT_STATUS_RECT)?;
    // All units_32 images are sliced to the same cell dimensions. Refuse
    // another format instead of guessing native icon geometry.
    let icons_at = if sites.main_gui == 0xA2_0350 { 0xB6_49E4 } else { 0xB4_2184 };
    let icons = mem.u32(icons_at).filter(|&p| p != 0)?;
    let (w, h) = (mem.i32(icons + crate::layout::SPRITE_WIDTH)?, mem.i32(icons + crate::layout::SPRITE_HEIGHT)?);
    if w != 32 || h != 32 { return None; }
    let y = t + (b - t) / 4 - h / 2 - 20;
    let row = form.on_screen([l + 27, y, r - l - 53, h - 10]);
    (!empty(row)).then_some((sites.main_gui + crate::layout::BASE_FORM_DATA_CANVAS + 4, row))
}

/// The text links of a form (32-byte entries, a RECT at +4). The game
/// tests these last first (0x60F170), including links crossing its clip.
fn links_with_raw(mem: &dyn Mem, form: &Form, raw: &RawForm, out: &mut Vec<Control>) {
    let n = raw.link_count.or_else(|| mem.u32(form.addr + LINK_COUNT)).unwrap_or(0);
    if n == 0 || n > MAX_ITEMS {
        return;
    }
    let Some(base) = raw.links.or_else(|| mem.u32(form.addr + LINKS)).filter(|&b| b != 0) else { return };
    let bulk = mem
        .cache_immutable_code()
        .then(|| mem.read_bytes(base, n as usize * 32))
        .flatten()
        .filter(|b| b.len() == n as usize * 32);
    for i in (0..n).rev() {
        let [l, t, r, b] = if let Some(ref bytes) = bulk {
            let off = i as usize * 32 + 4;
            [
                i32::from_le_bytes(bytes[off..off + 4].try_into().unwrap()),
                i32::from_le_bytes(bytes[off + 4..off + 8].try_into().unwrap()),
                i32::from_le_bytes(bytes[off + 8..off + 12].try_into().unwrap()),
                i32::from_le_bytes(bytes[off + 12..off + 16].try_into().unwrap()),
            ]
        } else {
            let Some(at) = base.checked_add(32 * i).and_then(|a| a.checked_add(4)).filter(|a| *a <= u32::MAX - 12) else { continue };
            let Some(rect) = rect_at(mem, at) else { continue };
            rect
        };
        let (Some(w), Some(h)) = (r.checked_sub(l), b.checked_sub(t)) else { continue };
        // Long or partially scrolled links can exceed the form's size.
        // Their visible intersection, rather than their uncut width,
        // decides whether they can be selected.
        if w <= 0 || h <= 0 || l.checked_add(form.origin.0).is_none() || t.checked_add(form.origin.1).is_none() || r.checked_add(form.origin.0).is_none() || b.checked_add(form.origin.1).is_none() {
            continue;
        }
        let rect = form.on_screen([l, t, w, h]);
        if !empty(rect) {
            out.push(Control { rect, kind: ControlKind::Button, id: part_id(form.addr, TAG_LINK, i) });
        }
    }
}

impl Control {
    /// A semantic row or text link whose hit rectangle may include blank
    /// space after its visible icon or text. Decorations are not controls.
    pub fn content_row(&self) -> bool {
        matches!(self.kind, ControlKind::ListItem) ||
            (self.id >> 32 != 0 && matches!(self.id as u32 & 0xF800_0000, TAG_LINK | TAG_MENU | TAG_CHOICE)) ||
            advisors::cell_kind(self.id).is_some_and(|k| k != advisors::CELL_LIST)
    }

    /// Its only action is on the right button, so a button-snapping left
    /// click is sent as a right click: the domestic advisor's production
    /// cells (the quick build chooser has no left click equivalent).
    pub fn alt_right_click(&self) -> bool {
        advisors::cell_kind(self.id) == Some(advisors::CELL_PRODUCTION)
    }

    /// A box of a check box group: its hit cell is the box alone, its
    /// label is drawn beside it.
    pub fn check_box(&self) -> bool {
        self.id >> 32 != 0 && self.id as u32 & 0xF800_0000 == TAG_CHECK
    }

    /// A link from the form's rich-text hit table.
    pub fn text_link(&self) -> bool {
        self.id >> 32 != 0 && self.id as u32 & 0xF800_0000 == TAG_LINK
    }
}

/// The advisors' six tabs down their left edge (x 4..=0x44, y 242 + 62k
/// ..= 304 + 62k in the form's pixels, 0x49D6D0).
pub fn tab_rects() -> [[i32; 4]; 6] {
    std::array::from_fn(|k| [4, 242 + 62 * k as i32, 0x44 - 4 + 1, 62])
}

fn tabs(form: &Form, out: &mut Vec<Control>) {
    for (k, r) in tab_rects().into_iter().enumerate() {
        let rect = form.on_screen(r);
        if !empty(rect) {
            out.push(Control { rect, kind: ControlKind::Button, id: part_id(form.addr, TAG_TAB, k as u32) });
        }
    }
}

// `Context_Menu` (docs §16.11): items, their count and height.
const MENU_ITEMS: u32 = 0x578;
const MENU_ITEM_BYTES: u32 = 28;
const MENU_ITEM_STATUS: u32 = 0xC;
const MENU_COUNT: u32 = 0x2184;
const MENU_ITEM_HEIGHT: u32 = 0x218C;
/// The frame border width used by both drawing and mouse hit testing.
const MENU_BORDER: u32 = 0x73_0318;
const DEFAULT_FONT: u32 = 0xCC_38B8;

/// A context menu's rows: per shown item (status bit 0), its row
/// rectangle in the menu's pixels, except separators (bit 2). Disabled
/// items (bit 1) still take hover. `item_height` includes the font's line
/// height, and `border` is the game's current frame width.
pub fn menu_rows(statuses: &[u32], item_height: i32, size: (i32, i32), border: i32) -> Vec<(usize, [i32; 4])> {
    let shown: Vec<usize> = statuses.iter().enumerate().filter(|(_, s)| *s & 1 != 0).map(|(i, _)| i).collect();
    if shown.is_empty() {
        return vec![];
    }
    let h = if item_height > 0 { item_height } else { (size.1 - 2 * border) / shown.len() as i32 };
    if h <= 0 {
        return vec![];
    }
    shown
        .iter()
        .enumerate()
        .filter(|(_, i)| statuses[**i] & 4 == 0)
        .map(|(row, &i)| (i, [0, border + row as i32 * h, size.0, h]))
        .collect()
}

/// Canvas::line_height (0x5FE780), used by Context_Menu's drawing and
/// hit testing (0x61B250, 0x61A9C0). A larger font expands every row.
fn canvas_line_height(mem: &dyn Mem, canvas: u32) -> Option<i32> {
    let font = mem.u32(canvas + 0x5C).filter(|&f| f != 0).or_else(|| mem.u32(DEFAULT_FONT).filter(|&f| f != 0))?;
    let height = mem.i32(font + 8)?;
    if height < 0 { mem.i32(font + 0xC) } else { height.checked_add(mem.i32(font + 0x10)?) }
}

fn context_menu(mem: &dyn Mem, form: &Form, out: &mut Vec<Control>) {
    let n = mem.u32(form.addr + MENU_COUNT).unwrap_or(0).min(MAX_ITEMS);
    let statuses: Vec<u32> = if mem.cache_immutable_code()
        && n > 0
        && let Some(bytes) = mem.read_bytes(form.addr + MENU_ITEMS, (n * MENU_ITEM_BYTES) as usize)
        && bytes.len() == (n * MENU_ITEM_BYTES) as usize
    {
        bytes
            .chunks_exact(MENU_ITEM_BYTES as usize)
            .map(|c| u32::from_le_bytes(c[MENU_ITEM_STATUS as usize..MENU_ITEM_STATUS as usize + 4].try_into().unwrap()))
            .collect()
    } else {
        (0..n).map(|i| mem.u32(form.addr + MENU_ITEMS + i * MENU_ITEM_BYTES + MENU_ITEM_STATUS).unwrap_or(0)).collect()
    };
    let canvas = form.addr + crate::layout::BASE_FORM_DATA_CANVAS + 4;
    let height = mem.i32(form.addr + MENU_ITEM_HEIGHT).unwrap_or(0).max(canvas_line_height(mem, canvas).unwrap_or(0));
    let border = mem.i32(MENU_BORDER).filter(|b| (0..128).contains(b)).unwrap_or(2);
    for (i, r) in menu_rows(&statuses, height, form.size, border) {
        let rect = form.on_screen(r);
        if !empty(rect) {
            out.push(Control { rect, kind: ControlKind::Button, id: part_id(form.addr, TAG_MENU, i as u32) });
        }
    }
}

/// How a list (or check box group) lays its items out (its item-list
/// part, docs §16.11).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ItemLayout {
    pub x0: i32,
    pub y0: i32,
    pub gap: i32,
    /// 1: one column of items of different heights (lines).
    pub variable: bool,
    pub rows: i32,
    pub width: i32,
    pub height: i32,
}

// The item-list part's fields.
const L_Y0: u32 = 0x3C;
const L_X0: u32 = 0x44;
const L_GAP: u32 = 0x48;
const L_LAYOUT: u32 = 0x50;
const L_ROWS: u32 = 0x5C;
const L_WIDTH: u32 = 0x68;
const L_HEIGHT: u32 = 0x6C;
const L_FIRST_NODE: u32 = 0xC8;
const L_COUNT: u32 = 0xD0;
// The list object's: the first item shown, how many are shown.
const G_FIRST: u32 = 0x2C;
const G_SHOWN: u32 = 0x30;

impl ItemLayout {
    fn read(mem: &dyn Mem, l: u32) -> Option<ItemLayout> {
        const SPAN_LEN: usize = (L_HEIGHT + 4 - L_Y0) as usize;
        let mut buf = [0u8; SPAN_LEN];
        if mem.read_struct(l.wrapping_add(L_Y0), &mut buf).is_some_and(|n| n >= SPAN_LEN) {
            let s = MemSlice::new(l.wrapping_add(L_Y0), &buf);
            return Some(ItemLayout {
                x0: s.read_i32((L_X0 - L_Y0) as usize).ok()?,
                y0: s.read_i32(0).ok()?,
                gap: s.read_i32((L_GAP - L_Y0) as usize).ok()?,
                variable: s.read_i32((L_LAYOUT - L_Y0) as usize).ok()? == 1,
                rows: s.read_i32((L_ROWS - L_Y0) as usize).ok()?,
                width: s.read_i32((L_WIDTH - L_Y0) as usize).ok()?,
                height: s.read_i32((L_HEIGHT - L_Y0) as usize).ok()?,
            });
        }
        Some(ItemLayout {
            x0: mem.i32(l + L_X0)?,
            y0: mem.i32(l + L_Y0)?,
            gap: mem.i32(l + L_GAP)?,
            variable: mem.i32(l + L_LAYOUT)? == 1,
            rows: mem.i32(l + L_ROWS)?,
            width: mem.i32(l + L_WIDTH)?,
            height: mem.i32(l + L_HEIGHT)?,
        })
    }

    fn sane(&self) -> bool {
        (1..=4096).contains(&self.width) && (1..=1024).contains(&self.height) && (0..=256).contains(&self.gap)
    }

    /// The rectangle of the `k`-th item shown (0x617470), in the list's
    /// pixels; `lines_before` / `lines`: lines of the items shown before it
    /// and its own (variable layout only).
    pub fn item(&self, k: i32, lines_before: i32, lines: i32) -> [i32; 4] {
        let step = self.height + self.gap;
        if self.variable {
            let top = self.y0 + step * lines_before;
            return [self.x0, top, self.width - 2 * self.x0, step * lines.max(1) - self.gap];
        }
        let rows = self.rows.max(1);
        let (col, row) = (k / rows, k % rows);
        [self.x0 + col * (self.width + self.gap), self.y0 + row * step, self.width - 2 * self.x0, self.height]
    }
}

/// A list box's parts: the list object G and its item-list part L (MSVC
/// virtual bases), when `form` is a list box's form part.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ListParts {
    pub list: u32,
    pub items: u32,
}

fn read_code_slice(mem: &dyn Mem, addr: u32, buf: &mut [u8]) -> Option<usize> {
    if let Some(n) = mem.read_struct(addr, buf) {
        return Some(n);
    }
    for (i, slot) in buf.iter_mut().enumerate() {
        *slot = mem.u8(addr.checked_add(i as u32)?)?;
    }
    Some(buf.len())
}

/// Classifies a vtable's `+0x58` draw thunk once, caching immutable `.text`
/// bytes by vtable address when `mem.cache_immutable_code()` is true.
fn classify_vtable_draw(mem: &dyn Mem, vtable: u32) -> VtableDraw {
    if mem.cache_immutable_code()
        && let Some(cached) = VTABLE_DRAW_CACHE.with_borrow(|c| c.get(&vtable).copied())
    {
        return cached;
    }
    let decoded = decode_vtable_draw(mem, vtable);
    if mem.cache_immutable_code() {
        VTABLE_DRAW_CACHE.with_borrow_mut(|c| {
            c.insert(vtable, decoded);
        });
    }
    decoded
}

fn decode_vtable_draw(mem: &dyn Mem, vtable: u32) -> VtableDraw {
    let Some(thunk) = mem.u32(vtable + 0x58) else { return VtableDraw::None };
    let mut code = [0u8; 14];
    let n = if let Some(n) = mem.read_struct(thunk, &mut code) {
        n
    } else {
        // Fallback byte-by-byte only for the minimum needed bytes so short
        // synthetic buffers in unit tests keep working identically.
        for i in 0..3 {
            let Some(b) = mem.u8(thunk + i as u32) else { return VtableDraw::None };
            code[i] = b;
        }
        if code[..3] != [0x2B, 0x49, 0xFC] {
            return VtableDraw::None;
        }
        let Some(b3) = mem.u8(thunk + 3) else { return VtableDraw::None };
        let Some(b4) = mem.u8(thunk + 4) else { return VtableDraw::None };
        code[3] = b3;
        code[4] = b4;
        let need = match (b3, b4) {
            (0x83, 0xE9) => 11,
            (0x81, 0xE9) => 14,
            _ => 8,
        };
        for i in 5..need {
            let Some(b) = mem.u8(thunk + i as u32) else { return VtableDraw::None };
            code[i] = b;
        }
        need
    };
    if n < 8 || code[..3] != [0x2B, 0x49, 0xFC] {
        return VtableDraw::None;
    }
    let (subtract_signed, subtract_unsigned, is_imm32, jmp) = match (code[3], code[4]) {
        (0x83, 0xE9) if n >= 11 => (code[5] as i8 as i32 as u32, code[5] as u32, false, 6usize),
        (0x81, 0xE9) if n >= 14 => {
            let imm = u32::from_le_bytes(code[5..9].try_into().unwrap());
            (imm, imm, true, 9usize)
        }
        _ => (0, 0, false, 3usize),
    };
    if code[jmp] != 0xE9 {
        return VtableDraw::None;
    }
    let rel = u32::from_le_bytes(code[jmp + 1..jmp + 5].try_into().unwrap());
    let d = thunk.wrapping_add(jmp as u32 + 5).wrapping_add(rel);
    if !is_imm32 && LIST_DRAWS.contains(&d) {
        return VtableDraw::DirectList { subtract: subtract_unsigned };
    }
    if matches!(d, CHOICE_DRAW | LINES_DRAW) {
        return VtableDraw::DirectChoice { subtract: subtract_signed, target: d };
    }
    // mov eax,[ecx-8]; dec eax; cmp eax,n; ja; xor edx,edx; mov dl,[eax+idx]; jmp [edx*4+table]
    let mut head = [0u8; 24];
    if read_code_slice(mem, d, &mut head).is_none_or(|got| got < 24) {
        return VtableDraw::None;
    }
    if head[..5] != [0x8B, 0x41, 0xF8, 0x48, 0x83]
        || head[5] != 0xF8
        || head[7] != 0x77
        || head[9..13] != [0x33, 0xD2, 0x8A, 0x90]
        || head[17..20] != [0xFF, 0x24, 0x95]
    {
        return VtableDraw::None;
    }
    let types = head[6] as u32 + 1;
    let idx_table = u32::from_le_bytes(head[13..17].try_into().unwrap());
    let jump_table = u32::from_le_bytes(head[20..24].try_into().unwrap());
    VtableDraw::TypedDispatcher { subtract: subtract_signed, types, idx_table, jump_table }
}

fn resolve_dispatch_entry(mem: &dyn Mem, idx_table: u32, jump_table: u32, t: u32) -> Option<(u32, u32)> {
    let key = (idx_table, jump_table, t);
    if mem.cache_immutable_code()
        && let Some(cached) = DISPATCH_ENTRY_CACHE.with_borrow(|c| c.get(&key).copied())
    {
        return cached;
    }
    let computed = (|| {
        let entry = mem.u32(jump_table + 4 * mem.u8(idx_table + t - 1)? as u32)?;
        let mut at = [0u8; 11];
        if read_code_slice(mem, entry, &mut at)? < 11 {
            return None;
        }
        let (add, jmp) = match at[..2] {
            [0x81, 0xC1] => (u32::from_le_bytes(at[2..6].try_into().ok()?), 6),
            [0x83, 0xC1] => (at[2] as i8 as i32 as u32, 3),
            _ => return None,
        };
        if at[jmp] != 0xE9 {
            return None;
        }
        let target = entry
            .wrapping_add(jmp as u32 + 5)
            .wrapping_add(u32::from_le_bytes(at[jmp + 1..jmp + 5].try_into().ok()?));
        Some((add, target))
    })();
    if mem.cache_immutable_code() {
        DISPATCH_ENTRY_CACHE.with_borrow_mut(|c| {
            c.insert(key, computed);
        });
    }
    computed
}

fn resolve_typed_draw(mem: &dyn Mem, form: &Form, draw: VtableDraw) -> Option<(u32, u32)> {
    match draw {
        VtableDraw::DirectChoice { subtract, target } => {
            let ecx = form.addr.wrapping_sub(mem.u32(form.addr.wrapping_sub(4))?).wrapping_sub(subtract);
            Some((ecx, target))
        }
        VtableDraw::TypedDispatcher { subtract, types, idx_table, jump_table } => {
            let ecx = form.addr.wrapping_sub(mem.u32(form.addr.wrapping_sub(4))?).wrapping_sub(subtract);
            let t = mem.u32(ecx.wrapping_sub(8))?;
            if t == 0 || t > types {
                return None;
            }
            let (add, target) = resolve_dispatch_entry(mem, idx_table, jump_table, t)?;
            Some((ecx.wrapping_add(add), target))
        }
        VtableDraw::None | VtableDraw::DirectList { .. } => None,
    }
}

fn list_parts_from(mem: &dyn Mem, form: &Form, draw: VtableDraw, typed: Option<(u32, u32)>) -> Option<ListParts> {
    if let Some((ecx, target)) = typed
        && LIST_DRAWS.contains(&target)
    {
        return list_at(mem, form, ecx.wrapping_sub(0x64));
    }
    if let VtableDraw::DirectList { subtract } = draw {
        let f = form.addr;
        return list_at(mem, form, f.wrapping_sub(mem.u32(f.wrapping_sub(4))?).wrapping_sub(subtract).wrapping_sub(0x64));
    }
    None
}

/// Recognised by its draw thunk (vtable +0x58): `sub ecx,[ecx-4]`,
/// maybe `sub ecx,k`, `jmp 0x6181E0`; then G = F − [F−4] − k − 0x64,
/// checked against G's virtual base table (F = G + 4 + vb[1]).
fn list_parts(mem: &dyn Mem, form: &Form) -> Option<ListParts> {
    let draw = classify_vtable_draw(mem, form.vtable);
    let typed = resolve_typed_draw(mem, form, draw);
    list_parts_from(mem, form, draw, typed)
}

/// The list object G of a list box's form part, if G's virtual base table
/// points back at it (F = G + 4 + vb[1]); its item list at G + 4 + vb[2].
fn list_at(mem: &dyn Mem, form: &Form, g: u32) -> Option<ListParts> {
    let vb = mem.u32(g.wrapping_add(4))?;
    let (to_form, to_items) = (mem.u32(vb + 4)?, mem.u32(vb + 8)?);
    (g.wrapping_add(4).wrapping_add(to_form) == form.addr).then(|| ListParts { list: g, items: g.wrapping_add(4).wrapping_add(to_items) })
}

/// A list box as its entries are drawn: what a renderer needs to show all
/// of its entries itself (docs/smooth-lists.md, "Bridge design").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListBox {
    /// The list object G, its form part F (a `Base_Form`), its item list L.
    pub list: u32,
    pub form: u32,
    pub items: u32,
    pub layout: ItemLayout,
    /// The first entry shown (G+0x2C), how many are shown (G+0x30), how
    /// many there are (L+0xD0).
    pub first: i32,
    pub shown: i32,
    pub count: i32,
    /// The form on the screen (x, y, w, h), and the part of it that shows
    /// (within its clip).
    pub rect: [i32; 4],
    pub visible_rect: [i32; 4],
    /// Whether the form is shown (Status2 bit 0).
    pub visible: bool,
    /// Each entry's data, in order: `[[node+8]+4]`, what the entry draw
    /// (0x617470) gives the list's callbacks (an improvement's index in
    /// the city screen's improvements). -1 where it cannot be read.
    pub data: Vec<i32>,
}

/// The most entries a list box is read with.
pub const MAX_LIST_ENTRIES: i32 = 4096;

/// The list box whose list object is `g` (e.g. `City_Form.Improvement_List`).
pub fn read_list_box(mem: &dyn Mem, g: u32) -> Option<ListBox> {
    let vb = mem.u32(g.wrapping_add(4)).filter(|&v| v != 0)?;
    let form = g.wrapping_add(4).wrapping_add(mem.u32(vb + 4)?);
    let items = g.wrapping_add(4).wrapping_add(mem.u32(vb + 8)?);
    let f = Form::read(mem, form)?;
    let layout = ItemLayout::read(mem, items).filter(ItemLayout::sane)?;
    let count = mem.i32(items + L_COUNT).filter(|c| (0..=MAX_LIST_ENTRIES).contains(c))?;
    let mut data = Vec::with_capacity(count as usize);
    let mut node = mem.u32(items + L_FIRST_NODE).unwrap_or(0);
    while node != 0 && data.len() < count as usize {
        data.push(mem.u32(node + 8).filter(|&i| i != 0).and_then(|item| mem.i32(item + 4)).unwrap_or(-1));
        node = mem.u32(node + 0xC).unwrap_or(0);
    }
    data.resize(count as usize, -1);
    Some(ListBox {
        list: g,
        form,
        items,
        layout,
        first: mem.i32(g + G_FIRST)?,
        shown: mem.i32(g + G_SHOWN)?,
        count,
        rect: [f.origin.0, f.origin.1, f.size.0, f.size.1],
        visible_rect: f.shown,
        visible: visible(mem, form),
        data,
    })
}

/// The draws of a choice group: a grid of items (0x615080 each), or rows
/// of text (0x61CC20 each; a popup's choices).
const CHOICE_DRAW: u32 = 0x61_56F0;
const LINES_DRAW: u32 = 0x61_D7C0;

/// A control of one of several kinds by a type field (class 0x666908, e.g.
/// a popup's choices): its draw thunk `sub ecx,[ecx-4]`, `jmp D`, where D
/// dispatches on the type at `[ecx-8]` through a jump table to
/// `add ecx,imm`, `jmp T` (0x619570: type 2 a list box, 8 a choice group).
/// Where `ecx` ends up and the draw it jumps to.
fn typed_draw(mem: &dyn Mem, form: &Form) -> Option<(u32, u32)> {
    let draw = classify_vtable_draw(mem, form.vtable);
    resolve_typed_draw(mem, form, draw)
}

/// A choice group (a typed control): a grid of items drawn with 0x615080
/// (type 8: object B = `ecx` − 0xE0; item `k` at column `k / rows`: x
/// `col·(W+gap)`, y `row·H + gap/2`, W×H), or rows of text drawn with
/// 0x61CC20 (type 16, a popup's choices: B = `ecx` − 0x28; each row as high
/// as its lines, at least H: the form's height shared among the rows by
/// their lines). Its form part at B + vb[1], its item list at B + vb[2]
/// (vb = [B]).
fn choice_group_from(mem: &dyn Mem, form: &Form, typed: Option<(u32, u32)>, out: &mut Vec<Control>) -> bool {
    let (b, rows_of_text) = match typed {
        Some((ecx, CHOICE_DRAW)) => (ecx.wrapping_sub(0xE0), false),
        Some((ecx, LINES_DRAW)) => (ecx.wrapping_sub(0x28), true),
        _ => return false,
    };
    let Some(vb) = mem.u32(b) else { return false };
    let (Some(to_form), Some(to_items)) = (mem.u32(vb + 4), mem.u32(vb + 8)) else { return false };
    if b.wrapping_add(to_form) != form.addr {
        return false;
    }
    let items = b.wrapping_add(to_items);
    let Some(l) = ItemLayout::read(mem, items).filter(ItemLayout::sane) else { return false };
    let count = mem.i32(items + L_COUNT).unwrap_or(0).clamp(0, 64);
    let rects: Vec<[i32; 4]> = if rows_of_text {
        // Lines per row: the item nodes (+8 data, whose +8 is its lines; +0xC
        // the next node).
        let mut node = mem.u32(items + L_FIRST_NODE).unwrap_or(0);
        let mut lines = Vec::new();
        for _ in 0..count {
            let n = if node == 0 { 1 } else { mem.u32(node + 8).and_then(|d| mem.i32(d + 8)).unwrap_or(1) };
            lines.push(n.clamp(1, 16));
            node = if node == 0 { 0 } else { mem.u32(node + 0xC).unwrap_or(0) };
        }
        let total: i32 = lines.iter().sum::<i32>().max(1);
        let mut before = 0;
        lines
            .iter()
            .map(|n| {
                let (top, bottom) = (form.size.1 * before / total, form.size.1 * (before + n) / total);
                before += n;
                [0, top, form.size.0, bottom - top]
            })
            .collect()
    } else {
        let rows = l.rows.max(1);
        (0..count)
            .map(|k| {
                let (col, row) = (k / rows, k % rows);
                [col * (l.width + l.gap), row * l.height + l.gap / 2, l.width, l.height]
            })
            .filter(|r| r[0] + r[2] <= form.size.0 + 1 && r[1] + r[3] <= form.size.1 + 1)
            .collect()
    };
    for (k, r) in rects.into_iter().enumerate() {
        let rect = form.on_screen(r);
        if !empty(rect) {
            out.push(Control { rect, kind: ControlKind::Button, id: part_id(form.addr, TAG_CHOICE, k as u32) });
        }
    }
    true
}

fn list_box(mem: &dyn Mem, form: &Form, parts: ListParts, out: &mut Vec<Control>) {
    let Some(layout) = ItemLayout::read(mem, parts.items).filter(ItemLayout::sane) else { return };
    let count = mem.i32(parts.items + L_COUNT).unwrap_or(0).clamp(0, MAX_ITEMS as i32);
    let first = mem.i32(parts.list + G_FIRST).unwrap_or(0).clamp(0, count);
    let shown = mem.i32(parts.list + G_SHOWN).unwrap_or(0).clamp(0, count - first);
    // Lines per item shown (variable layout): from the item nodes.
    let lines: Vec<i32> = if layout.variable { item_lines(mem, parts.items, first, shown) } else { vec![1; shown as usize] };
    let mut before = 0;
    let mut content: Option<[i32; 4]> = None;
    for k in 0..shown {
        let own = lines.get(k as usize).copied().unwrap_or(1);
        let r = layout.item(k, before, own);
        before += own;
        let rect = form.on_screen(r);
        if !empty(rect) {
            content = Some(match content {
                None => rect,
                Some([x, y, w, h]) => {
                    let (left, top) = (x.min(rect[0]), y.min(rect[1]));
                    [left, top, (x + w).max(rect[0] + rect[2]) - left, (y + h).max(rect[1] + rect[3]) - top]
                }
            });
            out.push(Control { rect, kind: ControlKind::ListItem, id: part_id(form.addr, TAG_ITEM, (first + k) as u32) });
        }
    }
    // Scrolled with the wheel (one item a message), if it has more items
    // than it shows.
    if form.status1 & WHEEL != 0 && count > shown {
        let step = layout.height + layout.gap;
        // Child scrollbar arrows and frames are outside the item layout.
        // Keep the form's full wheel hit area, but animate only its content.
        let scroll = content.map(|[x, _, w, _]| [x, form.shown[1], w, form.shown[3]]).unwrap_or(form.shown);
        out.push(Control { rect: form.shown, kind: ControlKind::List { scroll, step }, id: form.addr as u64 });
    }
}

/// Lines of the items `first..first + shown` (item nodes: +8 data, whose
/// +0xC is its line count; +0xC the next node).
fn item_lines(mem: &dyn Mem, items: u32, first: i32, shown: i32) -> Vec<i32> {
    let mut node = mem.u32(items + L_FIRST_NODE).unwrap_or(0);
    for _ in 0..first {
        if node == 0 {
            break;
        }
        node = mem.u32(node + 0xC).unwrap_or(0);
    }
    let mut out = Vec::new();
    for _ in 0..shown {
        if node == 0 {
            break;
        }
        let lines = mem.u32(node + 8).and_then(|d| mem.i32(d + 0xC)).unwrap_or(1);
        out.push(lines.clamp(1, 64));
        node = mem.u32(node + 0xC).unwrap_or(0);
    }
    out
}

/// A check box group (the form part of a `CheckBox`, its item list 0x578
/// further on): an item per box, laid out in columns of `rows`; the whole
/// group if its layout does not read sanely.
fn check_boxes(mem: &dyn Mem, form: &Form, out: &mut Vec<Control>) {
    let items = form.addr + 0x578;
    let layout = ItemLayout::read(mem, items).filter(ItemLayout::sane);
    let count = mem.i32(items + L_COUNT).unwrap_or(0);
    let boxes: Vec<[i32; 4]> = match layout {
        Some(l) if (1..=64).contains(&count) => {
            let rows = l.rows.max(1);
            (0..count).map(|i| [(i / rows) * (l.width + l.gap), (i % rows) * (l.height + l.gap), l.width, l.height]).collect()
        }
        _ => vec![],
    };
    let fits = !boxes.is_empty() && boxes.iter().all(|r| r[0] + r[2] <= form.size.0 + 1 && r[1] + r[3] <= form.size.1 + 1);
    if !fits {
        out.push(Control { rect: form.shown, kind: ControlKind::Button, id: form.addr as u64 });
        return;
    }
    for (i, r) in boxes.into_iter().enumerate() {
        let rect = form.on_screen(r);
        if !empty(rect) {
            out.push(Control { rect, kind: ControlKind::Button, id: part_id(form.addr, TAG_CHECK, i as u32) });
        }
    }
}

#[cfg(test)]
mod tests;

/// A popup's choice rows (a choice group of rows of text, type 16): `c`,
/// its own part B (the bullet sprites, the hover and selected text
/// colours), `items` its item list.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct BulletList {
    pub c: u32,
    pub items: u32,
}

/// The rows of text of the choice group whose form part is at `f`, if it
/// is one (see [`choice_group`]).
pub fn bullet_list(mem: &dyn Mem, f: u32) -> Option<BulletList> {
    let form = Form::read(mem, f)?;
    let (ecx, draw) = typed_draw(mem, &form)?;
    if draw != LINES_DRAW {
        return None;
    }
    let b = ecx.wrapping_sub(0x28);
    let vb = mem.u32(b)?;
    (b.wrapping_add(mem.u32(vb + 4)?) == f).then(|| BulletList { c: b, items: b.wrapping_add(mem.u32(vb + 8).unwrap_or(0)) })
}
