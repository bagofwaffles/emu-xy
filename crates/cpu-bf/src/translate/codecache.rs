//! The persistent code cache (`docs/translator.md` "The persistent code cache"): blocks are
//! compiled as *templates* with a placeholder wherever a run-specific address goes, patched with
//! the run's values before they are installed, and kept on disk keyed by everything the
//! emitter reads, so a later run installs a block it would compile from the stored template.
//!
//! The cache file is derived from the user's firmware images: it lives where the user's board
//! file or `EMU_XY_CODE_CACHE` puts it, never in the repository.
//!
//! Placeholders: `0x0000_7A5C_01ss_2B4D` for slot `ss`. Cranelift's AArch64 backend lowers such a
//! constant as `MOVZ x, #0x2B4D; MOVK x, #0x01ss, LSL 16; MOVK x, #0x7A5C, LSL 32`
//! (`Inst::load_constant`: no halfword is 0 or 0xffff and the value is not a logical immediate),
//! emitted together; register allocation may put register moves between the three (a `MOVK` reads
//! and writes one register, so the value may be copied to satisfy that) and spills and reloads;
//! nothing else is accepted between them. A patch is the three instructions' immediates (ARM ARM
//! C6.2.230, C6.2.232: MOVZ and MOVK carry `imm16` in bits 20:5 and the halfword in bits 22:21;
//! C6.2.205 MOV (register) is ORR Xd, XZR, Xm).
//!
//! Its x86-64 backend has one form for a constant that neither a zero- nor a sign-extended 32-bit
//! immediate gives, as no placeholder is: `movabs r64, imm64` (`Inst::imm`; SDM Vol. 2, MOV:
//! REX.W + B8+rd io, REX.B for r8 to r15). A patch is its eight immediate bytes.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use super::emit::BlockInfo;

/// Patch slots: the run-specific values a block's code holds.
pub(crate) const SLOT_CTX: usize = 0;
pub(crate) const SLOT_TABLE: usize = 1;
pub(crate) const SLOT_H_LOAD: usize = 2;
pub(crate) const SLOT_H_STORE: usize = 3;
pub(crate) const SLOT_H_SLOW: usize = 4;
/// `h_sys` (the slot held `h_dag` until the DAG modify was inlined).
pub(crate) const SLOT_H_SYS: usize = 5;
pub(crate) const SLOT_H_ENTRY: usize = 6;
pub(crate) const SLOT_H_MAC: usize = 7;
/// Slots 8 to 23 held `h_mult32` by mode until the multiply became inline IR;
/// unused, kept so that the other slots' numbers do not move.
#[allow(dead_code)]
pub(crate) const SLOT_H_MULT32: usize = 8;
/// `timed::h_fetch` and the block's fetch-check counts (`BlockInfo::fetch`).
pub(crate) const SLOT_H_FETCH: usize = 9;
pub(crate) const SLOT_FETCH: usize = 10;
pub(crate) const SLOT_CELL_NEXT: usize = 24;
pub(crate) const SLOT_CELL_TARGET: usize = 25;
pub(crate) const SLOT_HEAT: usize = 26;
pub(crate) const SLOT_ID: usize = 27;
pub(crate) const NSLOTS: usize = 28;

const HW0: u32 = 0x2B4D;
const HW1: u32 = 0x0100;
/// Halfword 2 of every placeholder.
const MARKER: u32 = 0x7A5C;

/// Whether this host's code can be scanned and patched: elsewhere there is no template path and no
/// code cache.
pub const HOST: bool = cfg!(any(target_arch = "aarch64", target_arch = "x86_64"));

/// The placeholder of `slot`.
pub(crate) const fn placeholder(slot: usize) -> u64 {
    ((MARKER as u64) << 32) | ((HW1 as u64 + slot as u64) << 16) | HW0 as u64
}

/// `x` itself when 0 (the emitter branches on a missing cell or counter), else `slot`'s
/// placeholder.
pub(crate) fn hole(x: usize, slot: usize) -> usize {
    if x == 0 {
        0
    } else {
        placeholder(slot) as usize
    }
}

/// A placeholder's place in the code and its slot: the byte offsets of the `MOVZ` and the two
/// `MOVK`s; on x86-64 the offset of the immediate, and two zeros.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Patch {
    pub at: [u32; 3],
    pub slot: u8,
}

/// A compiled block before patching: its code, the alignment Cranelift asked for and the patch
/// list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Template {
    pub code: Vec<u8>,
    pub align: u32,
    pub patches: Vec<Patch>,
}

// AArch64 move-wide immediate (C4.1.92.3): sf opc 100101 hw imm16 Rd.
const MW_MASK: u32 = 0xffe0_0000;
const MOVZ_X_HW0: u32 = 0xd280_0000;
const MOVK_X_HW1: u32 = 0xf2a0_0000;
const MOVK_X_HW2: u32 = 0xf2c0_0000;
/// `MOV Xd, Xm` (ORR, shifted register, no shift, Rn = XZR): Rm in bits 20:16, Rd in 4:0.
const MOV_X_MASK: u32 = 0xffe0_ffe0;
const MOV_X: u32 = 0xaa00_03e0;

/// What a spill or a reload register allocation puts inside a placeholder does to the general
/// registers: `Some(None)` for a store (`STR`/`STUR` of a W or X register, no writeback: writes
/// no register), `Some(Some(t))` for a load into `t` (`LDR`/`LDUR`, no writeback), `None` for
/// anything else (C6.2.215 STR (immediate) unsigned offset, C6.2.236 STUR, and their loads).
fn spill_reload(w: u32) -> Option<Option<u32>> {
    // size 1x, 111 V=0 01 (unsigned offset) or 00 + bits 11:10 = 00 (unscaled), opc 00 / 01.
    let size64_or_32 = w >> 31 == 1;
    let unsigned = (w >> 24) & 0x3f == 0x39;
    let unscaled = (w >> 24) & 0x3f == 0x38 && (w >> 21) & 1 == 0 && (w >> 10) & 3 == 0;
    if !size64_or_32 || !(unsigned || unscaled) {
        return None;
    }
    match (w >> 22) & 3 {
        0 => Some(None),
        1 => Some(Some(rd(w))),
        _ => None,
    }
}

fn imm16(w: u32) -> u32 {
    (w >> 5) & 0xffff
}

fn rd(w: u32) -> u32 {
    w & 31
}

fn is_move_wide(w: u32) -> bool {
    (w >> 23) & 0x3f == 0x25
}

fn word(code: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(code[at..at + 4].try_into().expect("4 bytes"))
}

/// The placeholder whose `MOVZ` is the word at byte `at`: from there, through register moves,
/// spills and reloads only, a `MOVK` of halfword 1 naming a slot into a register holding the
/// `MOVZ`'s result, then likewise the marker's `MOVK` into halfword 2. A move that overwrites a
/// register holding the partial value removes it.
fn chain_at(code: &[u8], at: usize) -> Option<Patch> {
    let w = word(code, at);
    if w & MW_MASK != MOVZ_X_HW0 || imm16(w) != HW0 {
        return None;
    }
    let mut holds: u32 = 1 << rd(w);
    let mut found = [at as u32, 0, 0];
    let mut slot = 0;
    let mut stage = 1;
    let mut o = at + 4;
    while o + 4 <= code.len() {
        let w = word(code, o);
        if w & MOV_X_MASK == MOV_X {
            let (d, m) = (rd(w), (w >> 16) & 31);
            if holds & (1 << m) != 0 {
                holds |= 1 << d;
            } else {
                holds &= !(1 << d);
            }
        } else if let Some(t) = spill_reload(w) {
            if let Some(t) = t {
                holds &= !(1 << t);
            }
        } else if stage == 1 && w & MW_MASK == MOVK_X_HW1 && holds & (1 << rd(w)) != 0 {
            slot = imm16(w).wrapping_sub(HW1);
            if slot as usize >= NSLOTS {
                return None;
            }
            found[1] = o as u32;
            holds = 1 << rd(w);
            stage = 2;
        } else if stage == 2
            && w & MW_MASK == MOVK_X_HW2
            && imm16(w) == MARKER
            && holds & (1 << rd(w)) != 0
        {
            found[2] = o as u32;
            return Some(Patch {
                at: found,
                slot: slot as u8,
            });
        } else {
            return None;
        }
        o += 4;
    }
    None
}

/// The patch list of a template's code, or `None` if the code cannot be patched safely.
pub(crate) fn scan(code: &[u8]) -> Option<Vec<Patch>> {
    if cfg!(target_arch = "x86_64") {
        x64::scan(code)
    } else {
        scan_a64(code)
    }
}

/// Write each slot's value into its placeholders. `false` (the code is left partly patched and
/// must not be used) if a patch does not point at its slot's placeholder or its value does not fit
/// (AArch64: 48 bits).
pub(crate) fn patch(code: &mut [u8], patches: &[Patch], vals: &[u64; NSLOTS]) -> bool {
    if cfg!(target_arch = "x86_64") {
        x64::patch(code, patches, vals)
    } else {
        patch_a64(code, patches, vals)
    }
}

/// Whether patch `p` names a slot and lies inside `len` bytes of code.
fn inside(p: &Patch, len: usize) -> bool {
    let at = if cfg!(target_arch = "x86_64") {
        x64::inside(p, len)
    } else {
        p.at.iter().all(|&a| a as usize + 4 <= len && a % 4 == 0)
    };
    at && usize::from(p.slot) < NSLOTS
}

/// The x86-64 scanner and patcher (compiled everywhere, so that its tests run everywhere).
#[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
mod x64 {
    use super::{placeholder, Patch, HW0, HW1, MARKER, NSLOTS};

    fn le<const N: usize>(code: &[u8], at: usize) -> Option<[u8; N]> {
        code.get(at..at + N)?.try_into().ok()
    }

    /// The slot of the placeholder that is the immediate at byte `at` of a `movabs`. The two bytes
    /// before the immediate are the rest of the instruction.
    fn slot_at(code: &[u8], at: usize) -> Option<usize> {
        let [rex, op] = le(code, at.checked_sub(2)?)?;
        if !matches!(rex, 0x48 | 0x49) || op & 0xf8 != 0xb8 {
            return None;
        }
        let v = u64::from_le_bytes(le(code, at)?);
        let slot = ((v >> 16) as usize & 0xffff).wrapping_sub(HW1 as usize);
        (slot < NSLOTS && v == placeholder(slot)).then_some(slot)
    }

    /// `None` if either half of a placeholder is anywhere but in such a `movabs`: an address or a
    /// value derived from one, one stored in two halves, a constant pool, an instruction this
    /// scanner does not know. (Bytes that only look like a half refuse the template too: it is then
    /// compiled with its real values, no more.)
    pub(super) fn scan(code: &[u8]) -> Option<Vec<Patch>> {
        if code.len() >= 1 << 24 {
            return None;
        }
        let mut patches: Vec<Patch> = Vec::new();
        for at in 0..code.len().saturating_sub(3) {
            let half = u32::from_le_bytes(le(code, at)?);
            let low = half & 0xffff == HW0 && (half >> 16).wrapping_sub(HW1) < NSLOTS as u32;
            if low {
                let slot = slot_at(code, at)? as u8;
                patches.push(Patch {
                    at: [at as u32, 0, 0],
                    slot,
                });
            } else if half == MARKER && patches.last().is_none_or(|p| p.at[0] as usize + 4 != at) {
                return None;
            }
        }
        Some(patches)
    }

    pub(super) fn patch(code: &mut [u8], patches: &[Patch], vals: &[u64; NSLOTS]) -> bool {
        for p in patches {
            let (at, slot) = (p.at[0] as usize, usize::from(p.slot));
            if !inside(p, code.len()) || slot_at(code, at) != Some(slot) {
                return false;
            }
            code[at..at + 8].copy_from_slice(&vals[slot].to_le_bytes());
        }
        true
    }

    pub(super) fn inside(p: &Patch, len: usize) -> bool {
        p.at[0] as usize + 8 <= len && p.at[1..] == [0, 0]
    }
}

/// [`scan`] of AArch64 code: `None` if a move-wide instruction carries the marker outside a
/// placeholder's chain (a value derived from a placeholder, or a chain with something other than
/// moves inside), or the code is not whole instructions.
fn scan_a64(code: &[u8]) -> Option<Vec<Patch>> {
    if !code.len().is_multiple_of(4) || code.len() >= 1 << 24 {
        return None;
    }
    let mut patches = Vec::new();
    let mut marked = Vec::new();
    for at in (0..code.len()).step_by(4) {
        if let Some(p) = chain_at(code, at) {
            marked.push(p.at[2]);
            patches.push(p);
        }
        let w = word(code, at);
        if is_move_wide(w) && imm16(w) == MARKER && !marked.contains(&(at as u32)) {
            return None;
        }
    }
    Some(patches)
}

/// [`patch`] of AArch64 code.
fn patch_a64(code: &mut [u8], patches: &[Patch], vals: &[u64; NSLOTS]) -> bool {
    for p in patches {
        let slot = usize::from(p.slot);
        if slot >= NSLOTS
            || p.at
                .iter()
                .any(|&a| a as usize + 4 > code.len() || a % 4 != 0)
        {
            return false;
        }
        let ws = p.at.map(|a| word(code, a as usize));
        let ok = ws[0] & MW_MASK == MOVZ_X_HW0
            && imm16(ws[0]) == HW0
            && ws[1] & MW_MASK == MOVK_X_HW1
            && imm16(ws[1]) == HW1 + p.slot as u32
            && ws[2] & MW_MASK == MOVK_X_HW2
            && imm16(ws[2]) == MARKER;
        let v = vals[slot];
        if !ok || v >> 48 != 0 {
            return false;
        }
        for (k, (&a, w)) in p.at.iter().zip(ws).enumerate() {
            let w = (w & !(0xffff << 5)) | ((((v >> (16 * k)) & 0xffff) as u32) << 5);
            code[a as usize..a as usize + 4].copy_from_slice(&w.to_le_bytes());
        }
    }
    true
}

/// Two seeded SipHash passes: a 128-bit digest (not adversarial: a collision would need 2^64
/// distinct blocks).
pub(crate) fn hash128<T: Hash + ?Sized>(x: &T) -> u128 {
    let mut a = std::collections::hash_map::DefaultHasher::new();
    let mut b = std::collections::hash_map::DefaultHasher::new();
    0x5eed_u32.hash(&mut b);
    x.hash(&mut a);
    x.hash(&mut b);
    (u128::from(a.finish()) << 64) | u128::from(b.finish())
}

/// The cache key of a block: the code version and everything `Emitter::emit` reads but the
/// patched values (`docs/translator.md`, "The key"). `flat`, `ev_neg`, `spill_neg` and
/// `self_nest` are the `Env` flags; `self_nest` is keyed only when set, so the keys of a run
/// without it are those of the code before it existed.
pub(crate) fn key(version: u128, info: &BlockInfo<'_>, flags: [bool; 4]) -> u128 {
    let [flat, ev_neg, spill_neg, self_nest] = flags;
    let flags = [flat, ev_neg, spill_neg];
    // Every field, so that a new one fails to compile here until it is keyed or patched.
    let BlockInfo {
        id: _,
        start,
        insns,
        plans,
        cell_next,
        cell_target,
        bottom,
        chain,
        table,
        func_entry,
        heat,
        charge,
        fetch,
        fetch_sets,
    } = *info;
    let k = hash128(&(
        version,
        start,
        insns,
        plans,
        [cell_next != 0, cell_target != 0, heat != 0],
        [bottom, chain, table, func_entry],
        flags,
        charge,
        fetch != 0,
        fetch_sets,
    ));
    if self_nest {
        hash128(&(k, "self_nest"))
    } else {
        k
    }
}

const MAGIC: &[u8; 8] = b"EMUXYCC2";
const HEADER: usize = 32;
/// Length, key, start, align, code length, patch count, flags; then the patches, the code, the
/// checksum.
const ENTRY_FIXED: usize = 4 + 16 + 4 + 4 + 4 + 4 + 4;
/// Where the flags word is in an entry.
const FLAGS_AT: usize = 36;
/// Entry flag: a run promoted the block (its `TIER_AFTER`th dispatch, a single's), so a later
/// run installs it at first sight. An entry without it (made by the pre-translation pass)
/// serves promotion only, and gets the flag when a run promotes its block.
pub const PROMOTED: u32 = 1;
/// A patch: three offsets and the slot.
const PATCH: usize = 16;

fn rd32(d: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(d[at..at + 4].try_into().expect("4 bytes"))
}

fn checksum(d: &[u8]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    h.write(d);
    h.finish()
}

fn encode(key: u128, start: u32, t: &Template, flags: u32, out: &mut Vec<u8>) {
    let len = ENTRY_FIXED + PATCH * t.patches.len() + t.code.len() + 8;
    let at = out.len();
    out.extend_from_slice(&(len as u32).to_le_bytes());
    out.extend_from_slice(&key.to_le_bytes());
    out.extend_from_slice(&start.to_le_bytes());
    out.extend_from_slice(&t.align.to_le_bytes());
    out.extend_from_slice(&(t.code.len() as u32).to_le_bytes());
    out.extend_from_slice(&(t.patches.len() as u32).to_le_bytes());
    out.extend_from_slice(&flags.to_le_bytes());
    for p in &t.patches {
        for a in p.at {
            out.extend_from_slice(&a.to_le_bytes());
        }
        out.extend_from_slice(&u32::from(p.slot).to_le_bytes());
    }
    out.extend_from_slice(&t.code);
    let c = checksum(&out[at..]);
    out.extend_from_slice(&c.to_le_bytes());
}

/// Whether entry `e` is whole and its checksum holds.
fn whole(e: &[u8]) -> bool {
    if e.len() < ENTRY_FIXED + 8 || rd32(e, 0) as usize != e.len() {
        return false;
    }
    let body = e.len() - 8;
    checksum(&e[..body]).to_le_bytes() == e[body..]
}

/// Entry `e` with `flags` set, its checksum recomputed (`e` whole).
fn with_flags(e: &[u8], flags: u32) -> Vec<u8> {
    let mut v = e.to_vec();
    let f = rd32(&v, FLAGS_AT) | flags;
    v[FLAGS_AT..FLAGS_AT + 4].copy_from_slice(&f.to_le_bytes());
    let body = v.len() - 8;
    let c = checksum(&v[..body]);
    v[body..].copy_from_slice(&c.to_le_bytes());
    v
}

/// The template in entry `e` (its bytes), if the entry is whole, its checksum holds and it is
/// the entry of `key` at `start`. Patch offsets are checked against the code here and against
/// the placeholders by [`patch`].
fn decode(e: &[u8], key: u128, start: u32) -> Option<Template> {
    if !whole(e) {
        return None;
    }
    let body = e.len() - 8;
    let k = u128::from_le_bytes(e[4..20].try_into().ok()?);
    let (s, align, clen, np) = (rd32(e, 20), rd32(e, 24), rd32(e, 28), rd32(e, 32));
    let (clen, np) = (clen as usize, np as usize);
    if k != key || s != start || ENTRY_FIXED + PATCH * np + clen != body || !align.is_power_of_two()
    {
        return None;
    }
    let patches: Vec<Patch> = (0..np)
        .map(|i| {
            let o = ENTRY_FIXED + PATCH * i;
            Patch {
                at: [rd32(e, o), rd32(e, o + 4), rd32(e, o + 8)],
                slot: rd32(e, o + 12) as u8,
            }
        })
        .collect();
    if !patches.iter().all(|p| inside(p, clen)) {
        return None;
    }
    let code = e[ENTRY_FIXED + PATCH * np..body].to_vec();
    Some(Template {
        code,
        align,
        patches,
    })
}

/// The part of a store a save needs, shared with the process's registry ([`save_all`]) so that
/// a save can run on another thread (a periodic save, a signal's) while the core goes on
/// compiling: the file as read, immutable, and what changed since, behind a lock that the core
/// holds only to record one change.
struct Shared {
    path: PathBuf,
    version: u128,
    /// The file as read (its header checked); entries indexed by key.
    old: Vec<u8>,
    index: HashMap<u128, (usize, usize)>,
    /// The offsets of the old entries that are whole (computed at the first save).
    old_ok: OnceLock<HashSet<usize>>,
    new: Mutex<Added>,
}

/// What changed since the file was read: entries added, each encoded on its own (an `Arc`, so a
/// save copies the list, not the bytes, under the lock), and old entries promoted.
#[derive(Default)]
struct Added {
    entries: Vec<Arc<[u8]>>,
    index: HashMap<u128, usize>,
    /// Old entries to be written with [`PROMOTED`].
    promoted: HashSet<u128>,
    /// Changes recorded, and how many the file on disk holds (each save rewrites the old
    /// entries and every added one).
    changes: u64,
    saved: u64,
    /// Held ([`Store::hold`]): nothing writes the file while set (a save, [`save_all`], the
    /// core's drop). Behind the same lock as the changes, so a save either copied its entries
    /// before the hold was taken or sees it.
    held: bool,
}

/// One core's cache file: read whole when the core is configured, written back when the core is
/// dropped, by [`Store::save`], and by [`save_all`] from any thread, whenever something changed
/// since the last write.
pub struct Store {
    shared: Arc<Shared>,
    /// The start pcs of all entries (read and added), and of the promoted ones: the first-sight
    /// filter takes the second.
    starts: HashSet<u32>,
    promoted_starts: HashSet<u32>,
    /// The keys of promoted entries (read with the flag, added with it, or promoted since).
    promoted: HashSet<u128>,
    /// Entries skipped as corrupt (bad checksum, key or patch list).
    pub rejected: u64,
}

/// A cache file's name in its directory: one per core and code version.
pub fn file_name(role: &str, version: u128) -> String {
    format!("{role}-{version:032x}.ccache")
}

/// Every store of the process (weakly: a dropped core's store leaves), for [`save_all`].
static REGISTRY: Mutex<Vec<Weak<Shared>>> = Mutex::new(Vec::new());
/// One save at a time in the process: a periodic save, a signal's and a core's own drop write
/// the same files.
static SAVING: Mutex<()> = Mutex::new(());

/// What a [`save_all`] wrote.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Saved {
    /// Files written (stores changed since their last write).
    pub files: usize,
    /// Changes (entries added, entries promoted) since the last write, in those files.
    pub changes: u64,
}

/// The points of a save its caller may time ([`save_all_marked`]): a store's lock of changes is
/// taken, released. The core keeps no clock (CONTRIBUTING, "Determinism"); a host-side caller
/// that wants the lock's hold time reads its own between the two.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveMark {
    Locked,
    Unlocked,
}

/// Write every live store of the process that changed since its last write (each to a temporary
/// file renamed over its file, as [`Store::save`]). Safe from any thread at any time: a core
/// that records a change meanwhile waits only while the list of added entries is copied. Errors
/// are collected; the other stores are still written. The periodic and signal saves of the front
/// ends are built on it in a host-side crate (`crates/host`).
pub fn save_all() -> (Saved, Vec<String>) {
    save_all_marked(&mut |_| {})
}

/// [`save_all`], calling `mark` when each store's lock is taken and released.
pub fn save_all_marked(mark: &mut dyn FnMut(SaveMark)) -> (Saved, Vec<String>) {
    let live: Vec<Arc<Shared>> = {
        let mut r = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        r.retain(|w| w.strong_count() > 0);
        r.iter().filter_map(Weak::upgrade).collect()
    };
    let mut s = Saved::default();
    let mut errs = Vec::new();
    for sh in live {
        match sh.save(mark) {
            Ok(Some(n)) => {
                s.files += 1;
                s.changes += n;
            }
            Ok(None) => {}
            Err(e) => errs.push(e),
        }
    }
    (s, errs)
}

impl Shared {
    /// Write the file if something changed since the last write: the whole old entries not
    /// replaced (with [`PROMOTED`] set where a run promoted them), then every added one, to a
    /// temporary file renamed over the old one; `mark` is told when the lock of changes is taken
    /// and released. `Some(changes written)` when it wrote.
    fn save(&self, mark: &mut dyn FnMut(SaveMark)) -> Result<Option<u64>, String> {
        let _one = SAVING.lock().unwrap_or_else(|e| e.into_inner());
        let copied = {
            let a = self.new.lock().unwrap_or_else(|e| e.into_inner());
            mark(SaveMark::Locked);
            let r = (a.changes != a.saved && !a.held).then(|| {
                let replaced: HashSet<u128> = a
                    .index
                    .keys()
                    .filter(|k| self.index.contains_key(k))
                    .copied()
                    .collect();
                (a.entries.clone(), replaced, a.promoted.clone(), a.changes)
            });
            drop(a);
            mark(SaveMark::Unlocked);
            r
        };
        let Some((entries, replaced, promoted, changes)) = copied else {
            return Ok(None);
        };
        let ok = self.old_ok.get_or_init(|| {
            self.index
                .values()
                .filter(|&&(a, b)| whole(&self.old[a..b]))
                .map(|&(a, _)| a)
                .collect()
        });
        let added: usize = entries.iter().map(|e| e.len()).sum();
        let mut out = Vec::with_capacity(self.old.len() + added + HEADER);
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&self.version.to_le_bytes());
        out.extend_from_slice(&[0; 8]);
        let mut old: Vec<_> = self.index.iter().map(|(k, r)| (*k, *r)).collect();
        old.sort_by_key(|(_, r)| r.0);
        for (k, (a, b)) in old {
            if replaced.contains(&k) || !ok.contains(&a) {
                continue;
            }
            let e = &self.old[a..b];
            if promoted.contains(&k) {
                out.extend_from_slice(&with_flags(e, PROMOTED));
            } else {
                out.extend_from_slice(e);
            }
        }
        for e in &entries {
            out.extend_from_slice(e);
        }
        let name = self
            .path
            .file_name()
            .expect("a file name")
            .to_string_lossy();
        // Unique per process and per save: several cores (or test threads) may share the file.
        static SAVES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = SAVES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = self
            .path
            .with_file_name(format!(".{name}.{}.{n}.tmp", std::process::id()));
        let write = || -> std::io::Result<()> {
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(&out)?;
            f.sync_all()?;
            std::fs::rename(&tmp, &self.path)
        };
        match write() {
            Ok(()) => {
                let mut a = self.new.lock().unwrap_or_else(|e| e.into_inner());
                // Saves are serialised (`SAVING`), so `saved` is the previous write's.
                let n = changes.saturating_sub(a.saved);
                a.saved = a.saved.max(changes);
                Ok(Some(n))
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                Err(format!("code cache {}: {e}", self.path.display()))
            }
        }
    }
}

impl Store {
    /// The store of core `role` (`master`, `slave`) for code `version` in `dir` (created if
    /// missing). A missing, unreadable or foreign file is an empty store.
    pub fn open(dir: &Path, role: &str, version: u128) -> Result<Store, String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("code cache {}: {e}", dir.display()))?;
        let path = dir.join(file_name(role, version));
        let mut old = std::fs::read(&path).unwrap_or_default();
        let ok = old.len() >= HEADER && &old[..8] == MAGIC && old[8..24] == version.to_le_bytes();
        if !ok {
            old.clear();
        }
        let mut index = HashMap::new();
        let mut starts = HashSet::new();
        let mut promoted_starts = HashSet::new();
        let mut promoted = HashSet::new();
        let mut at = HEADER;
        while ok && at + ENTRY_FIXED + 8 <= old.len() {
            let len = rd32(&old, at) as usize;
            if len < ENTRY_FIXED + 8 || at + len > old.len() {
                break;
            }
            let key = u128::from_le_bytes(old[at + 4..at + 20].try_into().expect("16 bytes"));
            let start = rd32(&old, at + 20);
            index.insert(key, (at, at + len));
            starts.insert(start);
            if rd32(&old, at + FLAGS_AT) & PROMOTED != 0 {
                promoted.insert(key);
                promoted_starts.insert(start);
            }
            at += len;
        }
        let shared = Arc::new(Shared {
            path,
            version,
            old,
            index,
            old_ok: OnceLock::new(),
            new: Mutex::new(Added::default()),
        });
        REGISTRY
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Arc::downgrade(&shared));
        Ok(Store {
            shared,
            starts,
            promoted_starts,
            promoted,
            rejected: 0,
        })
    }

    fn added(&self) -> std::sync::MutexGuard<'_, Added> {
        self.shared.new.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Entries stored (read and added).
    pub fn len(&self) -> usize {
        let a = self.added();
        let replaced = a
            .index
            .keys()
            .filter(|k| self.shared.index.contains_key(k))
            .count();
        self.shared.index.len() + a.index.len() - replaced
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Entries added since the file was read.
    pub fn added_len(&self) -> usize {
        self.added().index.len()
    }

    /// Entries a run promoted (read with the flag, added with it, or promoted since).
    pub fn promoted_len(&self) -> usize {
        self.promoted.len()
    }

    /// Whether an entry starts at `start` (read or added; valid or not), with `promoted` one a
    /// run promoted: a block starting elsewhere cannot hit, since the start is in the key.
    pub fn has_start(&self, start: u32, promoted: bool) -> bool {
        if promoted {
            self.promoted_starts.contains(&start)
        } else {
            self.starts.contains(&start)
        }
    }

    /// Whether an entry is stored under `key` (read or added; valid or not, as `get` would find
    /// it).
    pub fn contains(&self, key: u128) -> bool {
        self.shared.index.contains_key(&key) || self.added().index.contains_key(&key)
    }

    /// The template stored for `key` at `start`, if a valid one is; with `promoted`, only an
    /// entry a run promoted (its first sight).
    pub fn get(&mut self, key: u128, start: u32, promoted: bool) -> Option<Template> {
        if promoted && !self.promoted.contains(&key) {
            return None;
        }
        let added = {
            let a = self.added();
            a.index.get(&key).map(|&i| a.entries[i].clone())
        };
        let t = match &added {
            Some(e) => decode(e, key, start),
            None => {
                let &(a, b) = self.shared.index.get(&key)?;
                decode(&self.shared.old[a..b], key, start)
            }
        };
        if t.is_none() {
            self.rejected += 1;
        }
        t
    }

    /// Add a freshly compiled block (replacing an invalid stored one), with `flags`
    /// ([`PROMOTED`] when a run's promotion compiled it).
    pub fn insert(&mut self, key: u128, start: u32, t: &Template, flags: u32) {
        let mut e = Vec::with_capacity(ENTRY_FIXED + PATCH * t.patches.len() + t.code.len() + 8);
        encode(key, start, t, flags, &mut e);
        let e: Arc<[u8]> = e.into();
        {
            let mut a = self.added();
            match a.index.get(&key) {
                Some(&i) => a.entries[i] = e,
                None => {
                    let i = a.entries.len();
                    a.entries.push(e);
                    a.index.insert(key, i);
                }
            }
            a.changes += 1;
        }
        self.starts.insert(start);
        if flags & PROMOTED != 0 {
            self.promoted.insert(key);
            self.promoted_starts.insert(start);
        }
    }

    /// A run promoted the block of entry `key` at `start` from the cache: from now on (and in
    /// the file, at the next write) it is installed at first sight.
    pub fn promote(&mut self, key: u128, start: u32) {
        if !self.promoted.insert(key) {
            return;
        }
        self.promoted_starts.insert(start);
        let mut a = self.added();
        if let Some(&i) = a.index.get(&key) {
            if whole(&a.entries[i]) {
                let e: Arc<[u8]> = with_flags(&a.entries[i], PROMOTED).into();
                a.entries[i] = e;
            }
        } else {
            a.promoted.insert(key);
        }
        a.changes += 1;
    }

    /// Hold the file (`on`) or let it be written again: while held, nothing writes it (neither
    /// [`Store::save`], nor [`save_all`] from another thread, nor the core's drop); the changes
    /// stay in memory. Pre-translation holds the store while it runs, so that a pass cut short
    /// leaves no file a later run would take for a complete one (`docs/translator.md`,
    /// "Pre-translation"). A store still held when it is dropped writes nothing.
    pub fn hold(&mut self, on: bool) {
        self.added().held = on;
    }

    /// Write the file now if something changed since the last write (the whole old entries not
    /// replaced, then every added one), to a temporary file renamed over the old one; nothing
    /// while held ([`Store::hold`]).
    pub fn save(&mut self) -> Result<(), String> {
        self.shared.save(&mut |_| {}).map(|_| ())
    }
}

/// Delete the cache files in `dir` of every code version but `keep`: the files named
/// `<role>-<32 hex digits>.ccache` with other digits (`emu-xy precompile --prune`). Nothing
/// else is touched (fast-start snapshots, temporaries, any other file). The names removed,
/// sorted. A missing directory has none.
pub fn prune(dir: &Path, keep: u128) -> Result<Vec<String>, String> {
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("code cache {}: {e}", dir.display())),
    };
    let keep = format!("{keep:032x}");
    let mut gone = Vec::new();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(stem) = name.strip_suffix(".ccache") else {
            continue;
        };
        let Some((role, v)) = stem.rsplit_once('-') else {
            continue;
        };
        let ours = !role.is_empty()
            && v.len() == 32
            && v.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase());
        if ours && v != keep && e.path().is_file() {
            std::fs::remove_file(e.path())
                .map_err(|err| format!("code cache {}: {err}", e.path().display()))?;
            gone.push(name);
        }
    }
    gone.sort();
    Ok(gone)
}

/// Delete the cache files in `dir` (`*.ccache` and their temporaries; nothing else): the number
/// removed. A missing directory is empty.
pub fn clear(dir: &Path) -> Result<usize, String> {
    let rd = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(format!("code cache {}: {e}", dir.display())),
    };
    let mut n = 0;
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let ours =
            name.ends_with(".ccache") || (name.contains(".ccache.") && name.ends_with(".tmp"));
        if ours && e.path().is_file() {
            std::fs::remove_file(e.path())
                .map_err(|err| format!("code cache {}: {err}", e.path().display()))?;
            n += 1;
        }
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn movz(rd: u32, hw: u32, imm: u32) -> u32 {
        0xd280_0000 | hw << 21 | imm << 5 | rd
    }

    fn movk(rd: u32, hw: u32, imm: u32) -> u32 {
        0xf280_0000 | hw << 21 | imm << 5 | rd
    }

    fn code(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    fn triple(rd: u32, slot: usize) -> [u32; 3] {
        let p = placeholder(slot);
        [
            movz(rd, 0, (p & 0xffff) as u32),
            movk(rd, 1, ((p >> 16) & 0xffff) as u32),
            movk(rd, 2, ((p >> 32) & 0xffff) as u32),
        ]
    }

    #[test]
    fn placeholders_are_three_instruction_constants() {
        for s in 0..NSLOTS {
            let p = placeholder(s);
            assert_eq!(p >> 48, 0);
            for k in 0..3 {
                let h = (p >> (16 * k)) & 0xffff;
                assert!(h != 0 && h != 0xffff, "slot {s} halfword {k}");
            }
        }
    }

    fn mov(d: u32, m: u32) -> u32 {
        MOV_X | m << 16 | d
    }

    fn words(c: &[u8]) -> Vec<u32> {
        c.chunks(4)
            .map(|x| u32::from_le_bytes(x.try_into().unwrap()))
            .collect()
    }

    #[test]
    fn scan_finds_placeholders_and_patch_writes_values() {
        let nop = 0xd503_201f;
        let mut w = vec![nop];
        w.extend(triple(3, SLOT_CTX));
        w.push(nop);
        w.extend(triple(17, SLOT_ID));
        let mut c = code(&w);
        let p = scan_a64(&c).expect("patchable");
        let at = |a: [u32; 3], slot: usize| Patch {
            at: a,
            slot: slot as u8,
        };
        assert_eq!(p, vec![at([4, 8, 12], SLOT_CTX), at([20, 24, 28], SLOT_ID)]);
        let mut vals = [0u64; NSLOTS];
        vals[SLOT_CTX] = 0x0000_6000_0012_3450;
        vals[SLOT_ID] = 7;
        assert!(patch_a64(&mut c, &p, &vals));
        let got = words(&c);
        assert_eq!(
            &got[1..4],
            &[movz(3, 0, 0x3450), movk(3, 1, 0x0012), movk(3, 2, 0x6000)]
        );
        assert_eq!(
            &got[5..8],
            &[movz(17, 0, 7), movk(17, 1, 0), movk(17, 2, 0)]
        );
        // Patched code no longer carries the placeholders: a second patch is refused.
        assert!(!patch_a64(&mut c, &p, &vals));
    }

    #[test]
    fn scan_follows_register_moves_inside_a_placeholder() {
        // As register allocation leaves it (observed in a boot block): copies between the three
        // instructions, an unrelated move overwriting a copy.
        let t = triple(1, SLOT_CTX);
        let w = [
            t[0],
            mov(4, 1),
            movk(4, 1, HW1 + SLOT_CTX as u32),
            mov(8, 4),
            mov(12, 4),
            mov(9, 8),
            movk(9, 2, MARKER),
            mov(11, 9),
        ];
        let mut c = code(&w);
        let p = scan_a64(&c).expect("patchable");
        assert_eq!(
            p,
            vec![Patch {
                at: [0, 8, 24],
                slot: SLOT_CTX as u8
            }]
        );
        let mut vals = [0u64; NSLOTS];
        vals[SLOT_CTX] = 0x0000_1234_5678_9abc;
        assert!(patch_a64(&mut c, &p, &vals));
        let got = words(&c);
        assert_eq!(
            [got[0], got[2], got[6]],
            [movz(1, 0, 0x9abc), movk(4, 1, 0x5678), movk(9, 2, 0x1234)]
        );
        // The second MOVK on a register the first did not write: no chain, and the marker is
        // then outside any chain.
        let mut w2 = w;
        w2[6] = movk(7, 2, MARKER);
        assert_eq!(scan_a64(&code(&w2)), None);
        // A move that overwrites the only copy breaks the chain.
        let mut w3 = w;
        w3[5] = mov(9, 2);
        assert_eq!(scan_a64(&code(&w3)), None);
        // Spills (a store writes no register) are accepted; a reload clobbers its register;
        // anything else (here an add) is refused.
        let mut w4 = w;
        w4[4] = 0xf800_03e4; // stur x4, [sp] (in place of mov x12, x4)
        w4[7] = 0xf900_07e9; // str x9, [sp, #8]
        assert_eq!(scan_a64(&code(&w4)).map(|p| p.len()), Some(1));
        w4[4] = 0xf940_07e8; // ldr x8, [sp, #8]: x9 = x8 then copies the reload
        assert_eq!(scan_a64(&code(&w4)), None);
        let mut w5 = w;
        w5[3] = 0x9100_0484; // add x4, x4, #1
        assert_eq!(scan_a64(&code(&w5)), None);
    }

    #[test]
    fn a_derived_placeholder_is_refused() {
        // The marker in halfword 2 with another low part: placeholder + 8 materialised.
        let p = placeholder(SLOT_TABLE) + 8;
        let w = [
            movz(1, 0, (p & 0xffff) as u32),
            movk(1, 1, ((p >> 16) & 0xffff) as u32),
            movk(1, 2, MARKER),
        ];
        assert_eq!(scan_a64(&code(&w)), None);
    }

    #[test]
    fn a_value_beyond_48_bits_is_refused() {
        let mut c = code(&triple(0, SLOT_HEAT));
        let p = scan_a64(&c).unwrap();
        let mut vals = [0u64; NSLOTS];
        vals[SLOT_HEAT] = 1 << 48;
        assert!(!patch_a64(&mut c, &p, &vals));
    }

    /// `movabs reg, imm`.
    fn movabs(reg: u8, imm: u64) -> Vec<u8> {
        let mut c = vec![0x48 | reg >> 3, 0xb8 | reg & 7];
        c.extend_from_slice(&imm.to_le_bytes());
        c
    }

    /// Random code around every slot's `movabs` in every register: each is found where it was
    /// put, and patching writes the values, whole 64-bit ones too, and nothing else.
    #[test]
    fn x64_placeholders_are_found_and_patched() {
        let mut x = 1u64;
        let mut byte = || {
            x = x
                .wrapping_mul(0x5851_f42d_4c95_7f2d)
                .wrapping_add(0x1405_7b7e_f767_814f);
            (x >> 56) as u8
        };
        let mut vals = [0u64; NSLOTS];
        for round in 0..200 {
            let (mut c, mut want, mut put) = (Vec::new(), Vec::new(), Vec::new());
            for slot in 0..NSLOTS {
                for _ in 0..byte() % 24 {
                    c.push(byte());
                }
                put.push(Patch {
                    at: [c.len() as u32 + 2, 0, 0],
                    slot: slot as u8,
                });
                c.extend(movabs(byte() & 15, placeholder(slot)));
            }
            for v in &mut vals {
                *v = u64::from_le_bytes([(); 8].map(|_| byte())) >> (byte() % 64);
            }
            want.extend_from_slice(&c);
            for (p, v) in put.iter().zip(vals) {
                want[p.at[0] as usize..][..8].copy_from_slice(&v.to_le_bytes());
            }
            assert_eq!(x64::scan(&c).as_ref(), Some(&put), "round {round}");
            assert!(x64::patch(&mut c, &put, &vals));
            assert!(c == want, "round {round}");
            // The placeholders are gone: a second patch is refused.
            assert!(!x64::patch(&mut c, &put, &vals));
        }
    }

    /// Anything of a placeholder outside its own `movabs` refuses the template.
    #[test]
    fn x64_code_not_understood_is_refused() {
        let p = placeholder(SLOT_TABLE);
        let good = movabs(9, p);
        let with = |tail: &[u8]| [&good[..], tail].concat();
        assert_eq!(x64::scan(&with(&[0x90])).map(|p| p.len()), Some(1));
        let (low, high) = ((p as u32).to_le_bytes(), ((p >> 32) as u32).to_le_bytes());
        let whole = p.to_le_bytes();
        for (what, tail) in [
            ("an address derived from it", movabs(1, p + 8)),
            ("one below it", movabs(1, p - 0x4d2c)),
            ("a slot there is not", movabs(1, placeholder(NSLOTS))),
            (
                "its low half, mov [rsp], imm32",
                [&[0xc7, 4, 0x24], &low[..]].concat(),
            ),
            (
                "its high half, mov eax, imm32",
                [&[0xb8], &high[..]].concat(),
            ),
            ("a constant pool", whole.to_vec()),
            ("no REX.W", [&[0x41, 0xb8], &whole[..]].concat()),
            (
                "a REX prefix no such movabs has",
                [&[0x4a, 0xb8], &whole[..]].concat(),
            ),
            ("another opcode", [&[0x48, 0xc7], &whole[..]].concat()),
            ("one cut short", movabs(1, p)[..8].to_vec()),
        ] {
            assert_eq!(x64::scan(&with(&tail)), None, "{what}");
        }
        // A patch list that is not this code's.
        let vals = [0u64; NSLOTS];
        for (at, slot) in [
            ([3, 0, 0], SLOT_TABLE),
            ([2, 0, 0], SLOT_CTX),
            ([2, 6, 0], SLOT_TABLE),
        ] {
            let p = Patch {
                at,
                slot: slot as u8,
            };
            assert!(!x64::patch(&mut good.clone(), &[p], &vals), "{p:?}");
        }
    }

    /// A template of this host.
    fn sample() -> Template {
        let mut w = vec![0xd503_201f];
        w.extend(triple(9, SLOT_CELL_NEXT));
        let c = if cfg!(target_arch = "x86_64") {
            [vec![0x90; 3], movabs(9, placeholder(SLOT_CELL_NEXT))].concat()
        } else {
            code(&w)
        };
        let patches = scan(&c).unwrap();
        Template {
            code: c,
            align: 4,
            patches,
        }
    }

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("cpu-bf-ccache-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn store_round_trip_and_rejections() {
        let d = tmpdir("rt");
        let t = sample();
        let mut s = Store::open(&d, "master", 42).unwrap();
        assert!(s.is_empty());
        assert!(!s.has_start(0x1000, false));
        s.insert(7, 0x1000, &t, PROMOTED);
        assert!(s.has_start(0x1000, false) && s.has_start(0x1000, true));
        assert_eq!(s.get(7, 0x1000, true).as_ref(), Some(&t));
        s.save().unwrap();
        let mut s = Store::open(&d, "master", 42).unwrap();
        assert_eq!(s.len(), 1);
        // The start pcs are read back with the entries (the first-sight filter).
        assert!(s.has_start(0x1000, true) && !s.has_start(0x1002, false));
        assert_eq!(s.get(7, 0x1000, true).as_ref(), Some(&t));
        // Another start pc under the same key, another key: misses.
        assert_eq!(s.get(7, 0x1002, false), None);
        assert_eq!(s.get(8, 0x1000, false), None);
        // Another code version: a different file, empty.
        assert!(Store::open(&d, "master", 43).unwrap().is_empty());
        // Another role: empty.
        assert!(Store::open(&d, "slave", 42).unwrap().is_empty());
        // A flipped bit in the code: the checksum rejects the entry.
        let path = d.join(file_name("master", 42));
        let mut bytes = std::fs::read(&path).unwrap();
        let n = bytes.len();
        bytes[n - 12] ^= 1;
        std::fs::write(&path, &bytes).unwrap();
        let mut s = Store::open(&d, "master", 42).unwrap();
        assert_eq!(s.get(7, 0x1000, false), None);
        assert_eq!(s.rejected, 1);
        // A header of another version under this file's name: ignored.
        bytes[8] ^= 1;
        std::fs::write(&path, &bytes).unwrap();
        assert!(Store::open(&d, "master", 42).unwrap().is_empty());
        // A truncated file keeps the whole entries before the cut.
        let mut s = Store::open(&d, "master", 42).unwrap();
        s.insert(1, 0x10, &t, PROMOTED);
        s.insert(2, 0x20, &t, PROMOTED);
        s.save().unwrap();
        let bytes = std::fs::read(&path).unwrap();
        std::fs::write(&path, &bytes[..bytes.len() - 3]).unwrap();
        let mut s = Store::open(&d, "master", 42).unwrap();
        assert_eq!(s.len(), 1);
        assert!(s.get(1, 0x10, false).is_some());
        assert_eq!(clear(&d).unwrap(), 1);
        assert!(Store::open(&d, "master", 42).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A pre-translated entry (no `PROMOTED`) serves promotion only; once a run promotes it, it
    /// is installed at first sight, in this run and in the file.
    #[test]
    fn an_entry_is_installed_at_first_sight_only_once_promoted() {
        let d = tmpdir("promoted");
        let t = sample();
        let mut s = Store::open(&d, "master", 42).unwrap();
        s.insert(7, 0x1000, &t, 0);
        s.insert(9, 0x2000, &t, 0);
        assert!(s.has_start(0x1000, false) && !s.has_start(0x1000, true));
        assert_eq!(s.get(7, 0x1000, true), None, "not at first sight");
        assert_eq!(s.rejected, 0, "a cold entry is not corrupt");
        assert_eq!(s.get(7, 0x1000, false).as_ref(), Some(&t), "at promotion");
        // An added entry promoted before the first write.
        s.promote(9, 0x2000);
        s.save().unwrap();
        let mut s = Store::open(&d, "master", 42).unwrap();
        assert_eq!((s.len(), s.promoted_len()), (2, 1));
        assert!(!s.has_start(0x1000, true) && s.has_start(0x2000, true));
        assert_eq!(s.get(9, 0x2000, true).as_ref(), Some(&t));
        // An old entry promoted: written with the flag, its checksum recomputed.
        s.promote(7, 0x1000);
        assert_eq!(s.get(7, 0x1000, true).as_ref(), Some(&t));
        s.save().unwrap();
        let mut s = Store::open(&d, "master", 42).unwrap();
        assert_eq!((s.len(), s.promoted_len()), (2, 2));
        assert_eq!(s.get(7, 0x1000, true).as_ref(), Some(&t));
        assert_eq!(s.rejected, 0);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Saves rewrite the old entries and every added one, from any thread, and only when
    /// something changed: a second batch is not lost by the first save.
    #[test]
    fn repeated_saves_keep_every_entry_and_skip_when_unchanged() {
        let d = tmpdir("again");
        let t = sample();
        let mut s = Store::open(&d, "master", 42).unwrap();
        s.insert(1, 0x10, &t, PROMOTED);
        let sh = s.shared.clone();
        let first = std::thread::spawn(move || sh.save(&mut |_| {}).unwrap())
            .join()
            .unwrap();
        assert_eq!(first, Some(1), "written from another thread");
        assert_eq!(stored(&d), 1);
        assert_eq!(s.shared.save(&mut |_| {}).unwrap(), None, "nothing new");
        s.insert(2, 0x20, &t, PROMOTED);
        assert_eq!(s.shared.save(&mut |_| {}).unwrap(), Some(1));
        assert_eq!(stored(&d), 2);
        // `save_all` sees this store (and any other live one of the process).
        s.insert(3, 0x30, &t, 0);
        let (saved, errs) = save_all();
        assert!(errs.is_empty(), "{errs:?}");
        assert!(saved.files >= 1 && saved.changes >= 1, "{saved:?}");
        assert_eq!(stored(&d), 3);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// `prune` removes the files of other code versions only.
    #[test]
    fn prune_keeps_this_version_and_every_other_file() {
        let d = tmpdir("prune");
        std::fs::create_dir_all(&d).unwrap();
        let names = [
            file_name("master", 42),
            file_name("slave", 42),
            file_name("master", 43),
            file_name("slave", 0xabc),
            "fast-start-0000000000000001-0000000000000002-0000000000000003.snap".into(),
            format!(".{}.1.0.tmp", file_name("master", 43)),
            "notes.ccache".into(),
            "master-XYZ.ccache".into(),
        ];
        for n in &names {
            std::fs::write(d.join(n), b"x").unwrap();
        }
        let gone = prune(&d, 42).unwrap();
        let mut want = vec![file_name("master", 43), file_name("slave", 0xabc)];
        want.sort();
        assert_eq!(gone, want);
        for n in &names {
            assert_eq!(d.join(n).exists(), !want.contains(n), "{n}");
        }
        assert!(prune(&d.join("missing"), 42).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    fn stored(dir: &Path) -> usize {
        Store::open(dir, "master", 42).unwrap().len()
    }
}
