//! C3X R28 / post-R28 improvement-row producer in the supported PCGames binary.
//! The hook wraps its Sprite::draw call at 0x421315, resolving the C3X producer
//! dynamically from that call site and verifying the entire 1,031-byte TCC
//! template with relocation-normalized slot checks (supporting R28 Preview 1
//! `d4e71c4e64`, R28 final `117bb16993`, and post-R28 master `52aaac6da2`).
//! Predicate call-site hooks retain the actual answers, including extended/free
//! improvements and chains.

use crate::{Build, c3x::C3xState, c3x_layout as X, controls::Mem, layout as L};
use inproc::{Ptr32, hook::HookError};

pub mod drawing;

pub const SITE: u32 = 0x421315;
/// Legacy R28 Preview 1 (`d4e71c4e64`) call-site bytes; prefer [`Producer::site`].
pub const SITE_BYTES: [u8; 5] = [0xe8, 0xfe, 0xd8, 0x9c, 0x00];
const CITY: u32 = 0x7423ac;
const RESOURCES: u32 = 0x9c7194;
const RESOURCE_COUNT: u32 = 0x9c3d64;
const SPRITE_DRAW_PCG: u32 = 0x5f8210;
const SPRITE_DRAW_PROLOGUE: [u8; 5] = [0x83, 0xec, 0x0c, 0x53, 0x56];
/// Legacy R28 Preview 1 (`d4e71c4e64`) helper call-site addresses/bytes;
/// prefer [`Producer::generate_site`], [`Producer::active_site`], and
/// [`Producer::inputs_site`] so official R28 final (`117bb16993`) and shifted
/// builds work dynamically.
pub const GENERATE_SITE: u32 = 0xdeed65;
pub const GENERATE_BYTES: [u8; 5] = [0xe8, 0x19, 0x0d, 0xfb, 0xff];
pub const ACTIVE_SITE: u32 = 0xdeed87;
pub const ACTIVE_BYTES: [u8; 5] = [0xe8, 0x87, 0x8d, 0xfb, 0xff];
pub const INPUTS_SITE: u32 = 0xdeeda9;
pub const INPUTS_BYTES: [u8; 5] = [0xe8, 0x84, 0xa8, 0xfb, 0xff];

const TEMPLATE: &[u8; 1031] = include_bytes!("mill_icons/pcg_r28_producer.bin");
const SPRITE_TRAMPOLINE_SLOT: usize = 0x02d;
const STATE_PTR_SLOTS: [usize; 8] = [0x048, 0x083, 0x0aa, 0x1d4, 0x1eb, 0x207, 0x229, 0x333];
const STATE_OFFSET_SLOTS: [usize; 8] = [0x04e, 0x089, 0x0b0, 0x1da, 0x1f1, 0x20d, 0x22f, 0x339];
const GENERATE_CALL_OFF: usize = 0x14d;
const ACTIVE_CALL_OFF: usize = 0x16f;
const INPUTS_CALL_OFF: usize = 0x191;
const NOT_BELOW_CALL_OFF: usize = 0x309;
const CALL_DISP_SLOTS: [usize; 4] = [
    GENERATE_CALL_OFF + 1,
    ACTIVE_CALL_OFF + 1,
    INPUTS_CALL_OFF + 1,
    NOT_BELOW_CALL_OFF + 1,
];
const DRAW_BEGIN_OFF: u32 = 0x21c;
const DRAW_RETURN_OFF: u32 = 0x400;

const GENERATE_PROLOGUE: [u8; 9] = [0x55, 0x89, 0xe5, 0x81, 0xec, 4, 0, 0, 0];
const ACTIVE_PROLOGUE: [u8; 9] = [0x55, 0x89, 0xe5, 0x81, 0xec, 8, 0, 0, 0];
const INPUTS_PROLOGUE: [u8; 9] = [0x55, 0x89, 0xe5, 0x81, 0xec, 0, 0, 0, 0];
const NOT_BELOW_PROLOGUE: [u8; 9] = [0x55, 0x89, 0xe5, 0x81, 0xec, 0, 0, 0, 0];

inproc::fastcall_hook! {
    /// C3X patch_Sprite_draw_improv_img_on_city_form, fastcall/thiscall,
    /// four stack arguments, `ret 0x10`. PCG 0x421315 -> resolved producer.
    pub mod draw(sprite, edx; canvas, x, y, color_table) -> i32;
}
inproc::cdecl_hook! { pub mod can_generate(civ, mill) -> u8; }
inproc::cdecl_hook! { pub mod active_building(city, improvement) -> u8; }
inproc::cdecl_hook! { pub mod has_inputs(city, improvement) -> u8; }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Producer {
    state: u32,
    state_shift: u32,
    target: u32,
    sprite_trampoline: u32,
    site_bytes: [u8; 5],
    generate_site: u32,
    generate_bytes: [u8; 5],
    generate_fn: u32,
    active_site: u32,
    active_bytes: [u8; 5],
    active_fn: u32,
    inputs_site: u32,
    inputs_bytes: [u8; 5],
    inputs_fn: u32,
    draw_begin: u32,
    draw_return: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mill {
    pub address: u32,
    pub improvement: i32,
    pub resource: i32,
    pub flags: u16,
    pub icon: i32,
    pub class: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub city: u32,
    pub city_id: i32,
    pub civ: i32,
    pub improvement: i32,
    pub sheet: u32,
    pub mills: Vec<Mill>,
}

/// Raw fields only (R28 offsets, shift = 0). A missing field or invalid
/// configured ID is an error, never an invented resource or a substituted icon.
pub fn read(mem: &dyn Mem, state: u32) -> Option<Row> {
    read_with_shift(mem, state, 0)
}

/// Raw fields only, supporting versioned `struct injected_state` layouts
/// (`state_shift == 0` for R28, `128` for post-R28 master).
pub fn read_with_shift(mem: &dyn Mem, state: u32, state_shift: u32) -> Option<Row> {
    let city = mem.u32(CITY).filter(|&p| p != 0)?;
    let improvement = mem.i32(state + X::STATE_DRAWING_ICONS_FOR_IMPROV_ID + state_shift)?;
    let count = mem.i32(state + X::STATE_CURRENT_CONFIG_COUNT_MILLS + state_shift)?;
    if !(0..=32768).contains(&count) { return None; }
    let mut row = Row { city, city_id: mem.i32(city + 0x1c + L::CITY_BODY_ID)?,
        civ: i32::from(mem.u8(city + 0x1c + L::CITY_BODY_CIVID)? as i8),
        improvement, sheet: mem.u32(state + X::STATE_RESOURCES_SHEET + state_shift)?, mills: Vec::new() };
    // Selection and its query side effects precede the sheet-availability
    // check in C3X. An absent sheet must not hide those query identities.
    if count == 0 || improvement < 0 { return Some(row); }
    let mills = mem.u32(state + X::STATE_CURRENT_CONFIG_MILLS + state_shift).filter(|&p| p != 0)?;
    let packed = mem.read_bytes(mills, count as usize * X::MILL_SIZE as usize)?;
    let resources = mem.u32(RESOURCES).filter(|&p| p != 0)?;
    let resource_count = mem.i32(RESOURCE_COUNT)?;
    for i in 0..count as u32 {
        let address = mills.checked_add(i * X::MILL_SIZE)?;
        let bytes = &packed[i as usize * X::MILL_SIZE as usize..][..X::MILL_SIZE as usize];
        let short = |at: u32| i16::from_le_bytes(bytes[at as usize..at as usize + 2].try_into().unwrap()) as i32;
        let id = short(X::MILL_IMPROV_ID);
        if id != improvement { continue; }
        let resource = short(X::MILL_RESOURCE_ID);
        if resource < 0 || resource >= resource_count { return None; }
        let r = resources.checked_add(resource as u32 * L::RESOURCE_TYPE_SIZE)?;
        row.mills.push(Mill { address, improvement: id, resource, flags: short(X::MILL_FLAGS) as u16,
            icon: mem.i32(r + L::RESOURCE_TYPE_ICONID)?, class: mem.i32(r + L::RESOURCE_TYPE_CLASS)? });
    }
    Some(row)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VerifiedTemplate {
    pub sprite_trampoline: u32,
    pub state_ptr_addr: u32,
    pub generate_site: u32,
    pub generate_bytes: [u8; 5],
    pub generate_fn: u32,
    pub active_site: u32,
    pub active_bytes: [u8; 5],
    pub active_fn: u32,
    pub inputs_site: u32,
    pub inputs_bytes: [u8; 5],
    pub inputs_fn: u32,
    pub not_below_fn: u32,
    pub draw_begin: u32,
    pub draw_return: u32,
}

fn u32_le(slice: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(slice[offset..offset + 4].try_into().unwrap())
}

fn decode_rel_call(site: u32, bytes: &[u8; 5]) -> Option<u32> {
    (bytes[0] == 0xe8).then(|| site.wrapping_add(5).wrapping_add(u32::from_le_bytes(bytes[1..5].try_into().unwrap())))
}

fn is_variable_byte(offset: usize) -> bool {
    let in_slot = |slot: usize| offset >= slot && offset < slot + 4;
    in_slot(SPRITE_TRAMPOLINE_SLOT)
        || STATE_PTR_SLOTS.into_iter().any(in_slot)
        || STATE_OFFSET_SLOTS.into_iter().any(in_slot)
        || CALL_DISP_SLOTS.into_iter().any(in_slot)
}

/// Strictly verifies a 1,031-byte candidate body of
/// `patch_Sprite_draw_improv_img_on_city_form` at `target` against the audited
/// TCC template, normalizing only the known relocation slots (trampoline
/// address, 8 identical `is` pointer slots, 8 layout-shifted `injected_state`
/// field offsets, and 4 internal `call rel32` displacements). Every other byte
/// must match `pcg_r28_producer.bin` verbatim.
pub(crate) fn verify_producer_template(
    target: u32,
    found: &[u8],
    state_shift: u32,
) -> Result<VerifiedTemplate, HookError> {
    if found.len() != TEMPLATE.len() {
        return Err(HookError::UnexpectedCode {
            addr: target,
            found: found.to_vec(),
            expected: TEMPLATE.to_vec(),
        });
    }
    for i in 0..TEMPLATE.len() {
        if is_variable_byte(i) {
            continue;
        }
        if found[i] != TEMPLATE[i] {
            return Err(HookError::UnexpectedCode {
                addr: target.wrapping_add(i as u32),
                found: vec![found[i]],
                expected: vec![TEMPLATE[i]],
            });
        }
    }
    let sprite_trampoline = u32_le(found, SPRITE_TRAMPOLINE_SLOT);
    if sprite_trampoline == 0 {
        return Err(HookError::UnexpectedCode {
            addr: target.wrapping_add(SPRITE_TRAMPOLINE_SLOT as u32),
            found: found[SPRITE_TRAMPOLINE_SLOT..SPRITE_TRAMPOLINE_SLOT + 4].to_vec(),
            expected: TEMPLATE[SPRITE_TRAMPOLINE_SLOT..SPRITE_TRAMPOLINE_SLOT + 4].to_vec(),
        });
    }
    let state_ptr_addr = u32_le(found, STATE_PTR_SLOTS[0]);
    if state_ptr_addr == 0 {
        return Err(HookError::UnexpectedCode {
            addr: target.wrapping_add(STATE_PTR_SLOTS[0] as u32),
            found: found[STATE_PTR_SLOTS[0]..STATE_PTR_SLOTS[0] + 4].to_vec(),
            expected: TEMPLATE[STATE_PTR_SLOTS[0]..STATE_PTR_SLOTS[0] + 4].to_vec(),
        });
    }
    for &slot in &STATE_PTR_SLOTS[1..] {
        let got = u32_le(found, slot);
        if got != state_ptr_addr {
            return Err(HookError::UnexpectedCode {
                addr: target.wrapping_add(slot as u32),
                found: got.to_le_bytes().to_vec(),
                expected: state_ptr_addr.to_le_bytes().to_vec(),
            });
        }
    }
    for &slot in &STATE_OFFSET_SLOTS {
        let expected = u32_le(TEMPLATE, slot).wrapping_add(state_shift);
        let got = u32_le(found, slot);
        if got != expected {
            return Err(HookError::UnexpectedCode {
                addr: target.wrapping_add(slot as u32),
                found: got.to_le_bytes().to_vec(),
                expected: expected.to_le_bytes().to_vec(),
            });
        }
    }
    let call_at = |off: usize| -> (u32, [u8; 5], u32) {
        let site = target.wrapping_add(off as u32);
        let bytes: [u8; 5] = found[off..off + 5].try_into().unwrap();
        let callee = decode_rel_call(site, &bytes).expect("0xe8 verified above");
        (site, bytes, callee)
    };
    let (generate_site, generate_bytes, generate_fn) = call_at(GENERATE_CALL_OFF);
    let (active_site, active_bytes, active_fn) = call_at(ACTIVE_CALL_OFF);
    let (inputs_site, inputs_bytes, inputs_fn) = call_at(INPUTS_CALL_OFF);
    let (_, _, not_below_fn) = call_at(NOT_BELOW_CALL_OFF);
    Ok(VerifiedTemplate {
        sprite_trampoline,
        state_ptr_addr,
        generate_site,
        generate_bytes,
        generate_fn,
        active_site,
        active_bytes,
        active_fn,
        inputs_site,
        inputs_bytes,
        inputs_fn,
        not_below_fn,
        draw_begin: target.wrapping_add(DRAW_BEGIN_OFF),
        draw_return: target.wrapping_add(DRAW_RETURN_OFF),
    })
}

fn check_sprite_trampoline(mem: &dyn Mem, trampoline: u32) -> Result<(), HookError> {
    let bytes = mem
        .read_bytes(trampoline, 10)
        .ok_or(HookError::Mem(inproc::MemError::Unreadable { addr: trampoline as u64, len: 10 }))?;
    if bytes[..5] != SPRITE_DRAW_PROLOGUE {
        return Err(HookError::UnexpectedCode {
            addr: trampoline,
            found: bytes[..5].to_vec(),
            expected: SPRITE_DRAW_PROLOGUE.to_vec(),
        });
    }
    if trampoline == SPRITE_DRAW_PCG {
        return Ok(());
    }
    let expected_jmp = (SPRITE_DRAW_PCG + 5).wrapping_sub(trampoline.wrapping_add(10)).to_le_bytes();
    let expected = [0xe9, expected_jmp[0], expected_jmp[1], expected_jmp[2], expected_jmp[3]];
    if bytes[5..10] != expected {
        return Err(HookError::UnexpectedCode {
            addr: trampoline.wrapping_add(5),
            found: bytes[5..10].to_vec(),
            expected: expected.to_vec(),
        });
    }
    Ok(())
}

impl Producer {
    /// Resolves `patch_Sprite_draw_improv_img_on_city_form` dynamically from
    /// `SITE` (`0x421315`) and verifies its full 1,031-byte TCC body, state
    /// pointer binding, `Sprite::draw` trampoline, draw boundary/epilogue, and
    /// all four helper prologues. Supports R28 Preview 1 (`d4e71c4e64`),
    /// official R28 final (`117bb16993`), and post-R28 master (`52aaac6da2`).
    /// Returns `Err(...)` if the producer code or helpers are unrecognized.
    pub fn find(build: Build) -> Result<Option<Self>, HookError> {
        if build != Build::PcGames {
            return Ok(None);
        }
        let Some(c3x) = C3xState::find(0x400000).map_err(|_| HookError::Unsupported)? else {
            return Ok(None);
        };
        let site_vec = Ptr32::<u8>::new(SITE).read_array(5)?;
        let site_bytes: [u8; 5] = site_vec.as_slice().try_into().unwrap();
        let Some(target) = decode_rel_call(SITE, &site_bytes) else {
            return Err(HookError::UnexpectedCode {
                addr: SITE,
                found: site_vec,
                expected: vec![0xe8],
            });
        };
        if let Some((txt_va, txt_size)) = crate::c3x::section(0x400000, b".c3xtxt\0").map_err(|_| HookError::Unsupported)? {
            let txt_end = u64::from(txt_va) + u64::from(txt_size);
            if u64::from(target) < u64::from(txt_va) || u64::from(target) + TEMPLATE.len() as u64 > txt_end {
                return Err(HookError::UnexpectedCode {
                    addr: SITE,
                    found: site_vec,
                    expected: SITE_BYTES.to_vec(),
                });
            }
        }
        // Verify the entire selector, availability gates and draw/return body
        // before any call-site patch modifies its bytes.
        let body = Ptr32::<u8>::new(target).read_array(TEMPLATE.len())?;
        let state_shift = c3x.layout().shift;
        let verified = verify_producer_template(target, &body, state_shift)?;
        let state = Ptr32::<u32>::new(verified.state_ptr_addr).read()?;
        if state != c3x.base() {
            return Err(HookError::Unsupported);
        }
        check_sprite_trampoline(&crate::controls::Live, verified.sprite_trampoline)?;
        drawing::check_at(verified.draw_begin, verified.draw_return)?;
        let check = |at: u32, expected: &[u8]| -> Result<(), HookError> {
            let found = Ptr32::<u8>::new(at).read_array(expected.len())?;
            if found == expected {
                Ok(())
            } else {
                Err(HookError::UnexpectedCode { addr: at, found, expected: expected.to_vec() })
            }
        };
        check(verified.generate_fn, &GENERATE_PROLOGUE)?;
        check(verified.active_fn, &ACTIVE_PROLOGUE)?;
        check(verified.inputs_fn, &INPUTS_PROLOGUE)?;
        check(verified.not_below_fn, &NOT_BELOW_PROLOGUE)?;
        Ok(Some(Self {
            state,
            state_shift,
            target,
            sprite_trampoline: verified.sprite_trampoline,
            site_bytes,
            generate_site: verified.generate_site,
            generate_bytes: verified.generate_bytes,
            generate_fn: verified.generate_fn,
            active_site: verified.active_site,
            active_bytes: verified.active_bytes,
            active_fn: verified.active_fn,
            inputs_site: verified.inputs_site,
            inputs_bytes: verified.inputs_bytes,
            inputs_fn: verified.inputs_fn,
            draw_begin: verified.draw_begin,
            draw_return: verified.draw_return,
        }))
    }

    pub fn row(self) -> Option<Row> {
        read_with_shift(&crate::controls::Live, self.state, self.state_shift)
    }

    /// Resolved address of `patch_Sprite_draw_improv_img_on_city_form`.
    pub const fn target(self) -> u32 { self.target }
    /// Address of C3X's `struct injected_state` (`.c3xdat`).
    pub const fn state(self) -> u32 { self.state }
    /// Byte shift applied to `STATE_*` offsets (`0` for R28, `128` for post-R28).
    pub const fn state_shift(self) -> u32 { self.state_shift }
    /// Resolved `Sprite::draw` trampoline called at the start of the producer.
    pub const fn sprite_trampoline(self) -> u32 { self.sprite_trampoline }
    /// The PCGames call site (`0x421315`) and its verified 5-byte `call rel32`.
    pub const fn site(self) -> (u32, [u8; 5]) { (SITE, self.site_bytes) }
    /// Verified `can_generate_resource` call site inside the producer.
    pub const fn generate_site(self) -> (u32, [u8; 5]) { (self.generate_site, self.generate_bytes) }
    /// Verified `has_active_building` call site inside the producer.
    pub const fn active_site(self) -> (u32, [u8; 5]) { (self.active_site, self.active_bytes) }
    /// Verified `has_resources_required_by_building` call site inside the producer.
    pub const fn inputs_site(self) -> (u32, [u8; 5]) { (self.inputs_site, self.inputs_bytes) }
    /// Resolved target address of `can_generate_resource`.
    pub const fn generate_target(self) -> u32 { self.generate_fn }
    /// Resolved target address of `has_active_building`.
    pub const fn active_target(self) -> u32 { self.active_fn }
    /// Resolved target address of `has_resources_required_by_building`.
    pub const fn inputs_target(self) -> u32 { self.inputs_fn }
    /// Resolved start of the draw-only block (`target + 0x21c`).
    pub const fn draw_begin(self) -> u32 { self.draw_begin }
    /// Resolved epilogue return address (`target + 0x400`).
    pub const fn draw_return(self) -> u32 { self.draw_return }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct Memory(BTreeMap<u32, u8>);
    impl Memory {
        fn put(&mut self, p: u32, v: u32) { for (i, b) in v.to_le_bytes().into_iter().enumerate() { self.0.insert(p + i as u32, b); } }
        fn bytes(&mut self, p: u32, bytes: &[u8]) { for (i, &b) in bytes.iter().enumerate() { self.0.insert(p + i as u32, b); } }
    }
    impl Mem for Memory {
        fn u32(&self, p: u32) -> Option<u32> { Some(u32::from_le_bytes([self.u8(p)?, self.u8(p + 1)?, self.u8(p + 2)?, self.u8(p + 3)?])) }
        fn u8(&self, p: u32) -> Option<u8> { self.0.get(&p).copied() }
    }

    #[test]
    fn r28_row_fixture_reads_runtime_ids_and_signed_packed_mills() {
        let (state, city, sheet, mills, resources) = (0x10000, 0x20000, 0x30000, 0x40000, 0x50000);
        let mut m = Memory::default();
        m.put(CITY, city); m.put(city + 0x1c + L::CITY_BODY_ID, 23); m.put(city + 0x1c + L::CITY_BODY_CIVID, 5);
        m.put(state + X::STATE_DRAWING_ICONS_FOR_IMPROV_ID, 71);
        m.put(state + X::STATE_CURRENT_CONFIG_MILLS, mills); m.put(state + X::STATE_CURRENT_CONFIG_COUNT_MILLS, 3);
        m.put(state + X::STATE_RESOURCES_SHEET, sheet); m.put(RESOURCES, resources); m.put(RESOURCE_COUNT, 100);
        // Packed struct mill is six bytes, including a final signed short.
        m.bytes(mills, &[71, 0, 82, 0, 8, 0, 99, 0, 1, 0, 0, 0, 71, 0, 2, 0, 1, 0]);
        for (id, icon, class) in [(82, 7, 0), (2, 19, 2)] {
            m.put(resources + id * L::RESOURCE_TYPE_SIZE + L::RESOURCE_TYPE_ICONID, icon);
            m.put(resources + id * L::RESOURCE_TYPE_SIZE + L::RESOURCE_TYPE_CLASS, class);
        }
        let row = read(&m, state).unwrap();
        assert_eq!((row.city, row.city_id, row.civ, row.improvement, row.sheet), (city, 23, 5, 71, sheet));
        assert_eq!(row.mills.iter().map(|m| (m.resource, m.icon, m.class, m.flags)).collect::<Vec<_>>(), [(82, 7, 0, 8), (2, 19, 2, 1)]);
        m.put(state + X::STATE_RESOURCES_SHEET, 0);
        assert_eq!(read(&m, state).unwrap().mills, row.mills, "query sources precede the original sheet gate");
        m.put(state + X::STATE_CURRENT_CONFIG_COUNT_MILLS, 0);
        assert!(read(&m, state).unwrap().mills.is_empty(), "disabled/no-mill configuration");
        m.put(state + X::STATE_CURRENT_CONFIG_COUNT_MILLS, 3);
        m.bytes(mills + 2, &[0xff, 0xff]);
        assert!(read(&m, state).is_none(), "invalid ID is not mapped to an arbitrary resource");
    }

    #[test]
    fn post_r28_row_reads_with_128_byte_state_shift() {
        let (state, city, sheet, mills, resources) = (0x10000, 0x20000, 0x30000, 0x40000, 0x50000);
        let shift = X::POST_R28_STATE_SHIFT;
        let mut m = Memory::default();
        m.put(CITY, city);
        m.put(city + 0x1c + L::CITY_BODY_ID, 7);
        m.put(city + 0x1c + L::CITY_BODY_CIVID, 2);
        m.put(state + X::STATE_DRAWING_ICONS_FOR_IMPROV_ID + shift, 12);
        m.put(state + X::STATE_CURRENT_CONFIG_MILLS + shift, mills);
        m.put(state + X::STATE_CURRENT_CONFIG_COUNT_MILLS + shift, 1);
        m.put(state + X::STATE_RESOURCES_SHEET + shift, sheet);
        m.put(RESOURCES, resources);
        m.put(RESOURCE_COUNT, 16);
        m.bytes(mills, &[12, 0, 3, 0, 8, 0]);
        m.put(resources + 3 * L::RESOURCE_TYPE_SIZE + L::RESOURCE_TYPE_ICONID, 9);
        m.put(resources + 3 * L::RESOURCE_TYPE_SIZE + L::RESOURCE_TYPE_CLASS, 1);
        let row = read_with_shift(&m, state, shift).unwrap();
        assert_eq!((row.city_id, row.civ, row.improvement, row.sheet), (7, 2, 12, sheet));
        assert_eq!(row.mills.len(), 1);
        assert_eq!((row.mills[0].resource, row.mills[0].icon, row.mills[0].class), (3, 9, 1));
    }

    fn synthesize_producer(
        target: u32,
        sprite_trampoline: u32,
        state_ptr_addr: u32,
        state_shift: u32,
        helpers: [u32; 4],
    ) -> Vec<u8> {
        let mut body = TEMPLATE.to_vec();
        let write_u32 = |buf: &mut [u8], off: usize, val: u32| {
            buf[off..off + 4].copy_from_slice(&val.to_le_bytes());
        };
        write_u32(&mut body, SPRITE_TRAMPOLINE_SLOT, sprite_trampoline);
        for slot in STATE_PTR_SLOTS {
            write_u32(&mut body, slot, state_ptr_addr);
        }
        for slot in STATE_OFFSET_SLOTS {
            let shifted = u32_le(TEMPLATE, slot).wrapping_add(state_shift);
            write_u32(&mut body, slot, shifted);
        }
        for (disp_slot, callee) in CALL_DISP_SLOTS.into_iter().zip(helpers) {
            let next_ip = target.wrapping_add(disp_slot as u32 + 4);
            write_u32(&mut body, disp_slot, callee.wrapping_sub(next_ip));
        }
        body
    }

    #[test]
    fn template_verifier_accepts_r28_preview1_r28_final_and_post_r28_master() {
        // R28 Preview 1 (d4e71c4e64): exact audited binary bytes.
        let p1 = verify_producer_template(0xdeec18, TEMPLATE, 0).unwrap();
        assert_eq!(p1.sprite_trampoline, 0xcd4040);
        assert_eq!(p1.state_ptr_addr, 0xe274e0);
        assert_eq!((p1.generate_site, p1.generate_bytes, p1.generate_fn), (GENERATE_SITE, GENERATE_BYTES, 0xd9fa83));
        assert_eq!((p1.active_site, p1.active_bytes, p1.active_fn), (ACTIVE_SITE, ACTIVE_BYTES, 0xda7b13));
        assert_eq!((p1.inputs_site, p1.inputs_bytes, p1.inputs_fn), (INPUTS_SITE, INPUTS_BYTES, 0xda9632));
        assert_eq!(p1.not_below_fn, 0xd65066);
        assert_eq!((p1.draw_begin, p1.draw_return), (0xdeee34, 0xdef018));

        // Official R28 final (117bb16993): PR #64 shifts functions in .c3xtxt
        // while keeping state_shift == 0.
        let r28_final_target = 0xdeec34;
        let r28_final_helpers = [0xd9fa83, 0xda7b2f, 0xda964e, 0xd65066];
        let r28_final_body = synthesize_producer(
            r28_final_target,
            0xcd4040,
            0xe274fc,
            0,
            r28_final_helpers,
        );
        let f = verify_producer_template(r28_final_target, &r28_final_body, 0).unwrap();
        assert_eq!(f.state_ptr_addr, 0xe274fc);
        assert_eq!(f.generate_site, r28_final_target + GENERATE_CALL_OFF as u32);
        assert_eq!(f.active_site, r28_final_target + ACTIVE_CALL_OFF as u32);
        assert_eq!(f.inputs_site, r28_final_target + INPUTS_CALL_OFF as u32);
        assert_eq!([f.generate_fn, f.active_fn, f.inputs_fn, f.not_below_fn], r28_final_helpers);
        assert_eq!((f.draw_begin, f.draw_return), (r28_final_target + DRAW_BEGIN_OFF, r28_final_target + DRAW_RETURN_OFF));

        // Post-R28 master (52aaac6da2): shifted .c3xtxt and +128B injected_state shift.
        let master_target = 0xdf4200;
        let master_helpers = [0xda3000, 0xdab100, 0xdacc00, 0xd65100];
        let master_body = synthesize_producer(
            master_target,
            0xcd4080,
            0xe3b100,
            X::POST_R28_STATE_SHIFT,
            master_helpers,
        );
        let m = verify_producer_template(master_target, &master_body, X::POST_R28_STATE_SHIFT).unwrap();
        assert_eq!(m.sprite_trampoline, 0xcd4080);
        assert_eq!(m.state_ptr_addr, 0xe3b100);
        assert_eq!([m.generate_fn, m.active_fn, m.inputs_fn, m.not_below_fn], master_helpers);
        // Must fail when checked with the wrong state shift.
        assert!(verify_producer_template(master_target, &master_body, 0).is_err());
    }

    #[test]
    fn template_verifier_rejects_mismatched_bytes_and_inconsistent_relocations() {
        // Flip a fixed instruction byte (epilogue start at 0x400).
        let mut bad_epilogue = TEMPLATE.to_vec();
        bad_epilogue[DRAW_RETURN_OFF as usize] = 0x90;
        assert!(matches!(
            verify_producer_template(0xdeec18, &bad_epilogue, 0),
            Err(HookError::UnexpectedCode { addr: 0xdef018, .. })
        ));

        // Flip a fixed opcode byte inside the selector loop.
        let mut bad_selector = TEMPLATE.to_vec();
        bad_selector[0x14d] = 0xe9; // jmp instead of call
        assert!(matches!(
            verify_producer_template(0xdeec18, &bad_selector, 0),
            Err(HookError::UnexpectedCode { addr: 0xdeed65, .. })
        ));

        // Corrupt one of the 8 `is` pointer references so they disagree.
        let mut bad_state_ptr = TEMPLATE.to_vec();
        bad_state_ptr[STATE_PTR_SLOTS[3]..STATE_PTR_SLOTS[3] + 4].copy_from_slice(&0xdeadbeefu32.to_le_bytes());
        assert!(matches!(
            verify_producer_template(0xdeec18, &bad_state_ptr, 0),
            Err(HookError::UnexpectedCode { addr, .. }) if addr == 0xdeec18 + STATE_PTR_SLOTS[3] as u32
        ));

        // Corrupt one of the state field offsets.
        let mut bad_offset = TEMPLATE.to_vec();
        bad_offset[STATE_OFFSET_SLOTS[2]..STATE_OFFSET_SLOTS[2] + 4].copy_from_slice(&0x2590u32.to_le_bytes());
        assert!(matches!(
            verify_producer_template(0xdeec18, &bad_offset, 0),
            Err(HookError::UnexpectedCode { addr, .. }) if addr == 0xdeec18 + STATE_OFFSET_SLOTS[2] as u32
        ));

        // Reject zero sprite trampoline and truncated buffers.
        let mut zero_tramp = TEMPLATE.to_vec();
        zero_tramp[SPRITE_TRAMPOLINE_SLOT..SPRITE_TRAMPOLINE_SLOT + 4].fill(0);
        assert!(verify_producer_template(0xdeec18, &zero_tramp, 0).is_err());
        assert!(verify_producer_template(0xdeec18, &TEMPLATE[..512], 0).is_err());
    }

    #[test]
    fn sprite_trampoline_check_verifies_pcg_inlead_and_rejects_tampering() {
        let mut m = Memory::default();
        // Real C3X inlead at 0xcd4040 jumping to Sprite::draw + 5 (0x5f8215).
        m.bytes(0xcd4040, &[0x83, 0xec, 0x0c, 0x53, 0x56, 0xe9, 0xcb, 0x41, 0x92, 0xff]);
        assert!(check_sprite_trampoline(&m, 0xcd4040).is_ok());

        // Direct Sprite::draw (un-inleaded) is also accepted.
        m.bytes(SPRITE_DRAW_PCG, &[0x83, 0xec, 0x0c, 0x53, 0x56, 0x57, 0x8b, 0xf9, 0x8b, 0x47]);
        assert!(check_sprite_trampoline(&m, SPRITE_DRAW_PCG).is_ok());

        // Wrong jump target fails.
        m.bytes(0xcd4045, &[0xe9, 0x00, 0x00, 0x00, 0x00]);
        assert!(check_sprite_trampoline(&m, 0xcd4040).is_err());
    }
}
