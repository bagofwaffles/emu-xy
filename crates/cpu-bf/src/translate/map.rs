//! The translator's page-flag map (`docs/translator.md`; it replaced a hashed data TLB): per
//! mode, one byte per 1 KiB guest page saying whether translated code may
//! load from it (`R`) or store to it (`W`) directly at `arena + addr` without calling
//! `h_load`/`h_store`.
//!
//! A bit is a cache of a decision the helper path just made, so it says nothing the helper
//! would not. It is set only by `h_load`/`h_store` (`Translator::map_fill`) after an access in
//! page `p` that
//! - succeeded, outside the MMR space, with no `mem` hook and no timing model to tell;
//! - was granted by `Mmu::check_data` (whose answer is the same for the whole 1 KiB page: the
//!   memo's argument, `interp/cplb.rs`);
//! - lies in a window the bus offered for this run whose host pointer is `arena + base`
//!   (writable, for `W`), and that window holds page `p + 1` too;
//! - for `W`: neither `p` nor `p + 1` is in a 4 KiB code page holding a translated or decoded
//!   block (so a hit is a store the barrier would let through: `code_written` is false).
//!
//! The `p + 1` conditions make a misaligned access exact with no alignment test: an access of
//! at most 4 bytes starting in `p` ends in `p` or `p + 1`, both inside one window at
//! `arena + addr`, where the interpreter (`RamView::read`/`write`, which serve an access only
//! when one window holds all of it) would have made the same host access. The CPLB of `p + 1`
//! is not consulted: the interpreter checks only the start address of an access
//! (`Interp::load`/`store_as`), and an access starting in `p + 1` is probed against `p + 1`'s
//! own bit.
//!
//! A page whose own checks pass but whose `p + 1` does not (the last 1 KiB page of a window, a
//! page before a code page for stores) gets the weaker `R_IN`/`W_IN`: an access lying wholly
//! in `p` may hit. The probe does not test them; the cold block does, before calling the
//! helper: `addr & 0x3ff <= 0x400 - width` (no test for a byte), then the same host access.
//! An access crossing out of such a page always takes the helper, so it is exact as above.
//! On the firmware the stacks sit in such pages (the top of the L1 scratchpad, `bus` memmap).
//!
//! The map is emptied whenever one of those answers may change: the CPLB registers (`Mmu`'s memo
//! epoch), the window set (`RamView::gen`), the hooks or the timing mode (checked at the start of
//! each run), `Translator::flush` (reset, restore, `set_hooks`). A block registered on a 4 KiB code
//! page clears `W` and `W_IN` of that page's four 1 KiB pages and of the page before it (a store
//! starting there may reach in). The mode's map is chosen by the dispatcher and after each
//! slow-path call (`Ctx::map`), so a change of mode inside a block is seen.
//!
//! An empty is not a 8 MiB write: each fill that makes a byte non-zero appends its index to a
//! dirty list, and a clear zeroes the listed bytes.
//!
//! **The line map** ([`Lines`]) is the same map one byte per 32-byte line, for the pinned tier's
//! code under the timed translator's estimate. A line's byte has `R` or `W` only while its
//! page's byte allows that access and, on a priced page ([`E`]), while the model's recent-line
//! table holds the line: so one load answers both questions on the hit path (an access allowed,
//! at the hit price). It is a cache of the two: a zero byte is always right, and the code's cold
//! path (`pin::PinTier::line_stub`) asks the page map and the table and fills it. Whatever takes
//! a grant from the page map ([`Map::flush`], [`Map::drop_stores`]) or a line from the table
//! (`TimingModel::estimate_line`, the cold path itself, Cranelift's code) takes the line's bits
//! too; a table that starts empty is attached again, which empties the map
//! (`Translator::lines_sync`).

use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
use std::sync::Arc;

use super::ctx::Ctx;

/// Guest page: 1 KiB, the smallest CPLB page.
pub const PAGE_SHIFT: u32 = 10;
/// Pages per mode: the 32-bit space.
const PAGES: usize = 1 << (32 - PAGE_SHIFT);
/// Loads of the page may hit.
pub const R: u8 = 1;
/// Stores to the page may hit.
pub const W: u8 = 2;
/// Loads lying wholly in the page may hit (tested in the cold block).
pub const R_IN: u8 = 4;
/// Stores lying wholly in the page may hit (tested in the cold block).
pub const W_IN: u8 = 8;
/// The timed translator prices accesses to the page (`timed.rs`): a write-back (or, loads
/// only, write-through) cacheable page of the data cache in block [`B`]'s; translated code
/// hits only when the cache's tags hold the line (and, for a store, hold it dirty) and no fill
/// of the line is in flight, else it calls the helper.
pub const T: u8 = 16;
/// With [`T`]: the line is in data cache block B (else A).
pub const B: u8 = 32;
/// The timed translator's estimate (without the data model): accesses to the page are priced
/// through the model's recent-line table (`TimingModel::line_table`), which translated code
/// tests and updates on its hit path.
pub const E: u8 = 16;

/// A guest line, as the recent-line table's: 32 bytes.
pub const LINE_SHIFT: u32 = 5;
/// Lines per page, and per mode.
const PAGE_LINES: usize = 1 << (PAGE_SHIFT - LINE_SHIFT);
const LINES: usize = 1 << (32 - LINE_SHIFT);

/// The line map (module comment): supervisor lines, then user lines. Shared by the page map and
/// the timing model, which each clear what they take back; translated code reaches it through
/// `Ctx::lines` and `Ctx::pin_map`.
pub struct Lines(Box<[AtomicU8]>);

impl Lines {
    fn new() -> Lines {
        // Zeroed by the allocator, so only the host pages a fill touched are ever backed.
        let b = vec![0u8; 2 * LINES].into_boxed_slice();
        // SAFETY: `AtomicU8` has the size, alignment and bit validity of `u8`; the box's
        // ownership passes through the pointer once.
        #[allow(unsafe_code)]
        let b = unsafe { Box::from_raw(Box::into_raw(b) as *mut [AtomicU8]) };
        Lines(b)
    }

    fn table(&self, sup: bool) -> usize {
        self.0.as_ptr() as usize + if sup { 0 } else { LINES }
    }

    /// The recent-line table no longer holds `line` (`u32::MAX`: it held none).
    #[inline]
    pub fn forget(&self, line: u32) {
        let i = line as usize;
        if i < LINES {
            self.0[i].store(0, Relaxed);
            self.0[LINES + i].store(0, Relaxed);
        }
    }

    /// Take `bits` from the lines of page `i` (an index into [`Map`]'s bytes).
    fn clear(&self, i: usize, bits: u8) {
        for b in &self.0[i * PAGE_LINES..(i + 1) * PAGE_LINES] {
            let v = b.load(Relaxed);
            if v & bits != 0 {
                b.store(v & !bits, Relaxed);
            }
        }
    }
}

impl std::fmt::Debug for Lines {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Lines")
    }
}

pub struct Map {
    /// The line map, while the pinned tier's code reads it (`Translator::lines_sync`).
    lines: Option<Arc<Lines>>,
    /// Supervisor pages then user pages. Never resized: translated code reaches it through
    /// `Ctx::map`. Zero-initialised by the allocator, so only the host pages a fill touched
    /// are ever backed.
    bytes: Box<[u8]>,
    /// The indices of the non-zero bytes (each once).
    dirty: Vec<u32>,
    /// The `Mmu` memo epoch and `RamView` generation the bits were set under.
    mmu_epoch: u64,
    ram_gen: u64,
    /// Clears of a non-empty map by cause (statistics).
    pub flushes_mmu: u64,
    pub flushes_ram: u64,
}

impl Default for Map {
    fn default() -> Self {
        Map {
            lines: None,
            bytes: vec![0; 2 * PAGES].into_boxed_slice(),
            dirty: Vec::new(),
            mmu_epoch: 0,
            ram_gen: 0,
            flushes_mmu: 0,
            flushes_ram: 0,
        }
    }
}

impl Map {
    fn base(sup: bool) -> usize {
        if sup {
            0
        } else {
            PAGES
        }
    }

    /// The address of the mode's map, for `Ctx::map`.
    pub fn table(&self, sup: bool) -> usize {
        self.bytes.as_ptr() as usize + Self::base(sup)
    }

    /// The address of the map the pinned tier's code reads in the mode, for `Ctx::pin_map`: the
    /// line map when there is one.
    pub fn pin_table(&self, sup: bool) -> usize {
        self.lines
            .as_ref()
            .map_or_else(|| self.table(sup), |l| l.table(sup))
    }

    /// Point `ctx` at the mode's maps.
    pub fn select(&self, ctx: &mut Ctx, sup: bool) {
        ctx.map = self.table(sup);
        ctx.pin_map = self.pin_table(sup);
    }

    /// The line map, made and empty.
    pub fn attach_lines(&mut self) -> Arc<Lines> {
        self.flush();
        Arc::clone(self.lines.get_or_insert_with(|| Arc::new(Lines::new())))
    }

    /// Drop the line map: pinned code reads the page map again.
    pub fn detach_lines(&mut self) {
        self.flush();
        self.lines = None;
    }

    /// Whether `lines` is this map's line map.
    pub fn attached(&self, lines: Option<&Arc<Lines>>) -> bool {
        matches!((&self.lines, lines), (Some(a), Some(b)) if Arc::ptr_eq(a, b))
    }

    /// The line map's address, for `Ctx::lines`.
    pub fn lines_base(&self) -> usize {
        self.lines.as_ref().map_or(0, |l| l.table(true))
    }

    /// Tests: every bit of the line map is one the page map and the recent-line table (`held`)
    /// allow. The number of lines with a bit, or the first that is wrong. Reads the pages
    /// granted since the last clear, with `all` the whole map.
    pub fn check_lines(&self, all: bool, held: &dyn Fn(u32) -> bool) -> Result<usize, String> {
        let Some(l) = self.lines.as_ref() else {
            return Ok(0);
        };
        let mut n = 0;
        let mut pages: Vec<usize> = if all {
            (0..self.bytes.len()).collect()
        } else {
            self.dirty.iter().map(|&i| i as usize).collect()
        };
        pages.sort_unstable();
        pages.dedup();
        for i in pages
            .iter()
            .flat_map(|p| p * PAGE_LINES..(p + 1) * PAGE_LINES)
        {
            let b = l.0[i].load(Relaxed);
            if b == 0 {
                continue;
            }
            n += 1;
            let page = self.bytes[i / PAGE_LINES];
            let last = i % PAGE_LINES == PAGE_LINES - 1;
            let inside = if last { 0 } else { (page >> 2) & (R | W) };
            let line = (i % LINES) as u32;
            let bits = b & (R | W);
            if bits & !(page & (R | W) | inside) != 0
                || (b ^ page) & E != 0
                || (page & E != 0 && !held(line))
            {
                return Err(format!(
                    "line {:#010x} ({}): {b:#x}, its page {page:#x}, in the table {}",
                    line << LINE_SHIFT,
                    if i < LINES { "supervisor" } else { "user" },
                    held(line)
                ));
            }
        }
        Ok(n)
    }

    /// Whether any bit may be set.
    pub fn live(&self) -> bool {
        !self.dirty.is_empty()
    }

    pub fn flush(&mut self) {
        for i in self.dirty.drain(..) {
            self.bytes[i as usize] = 0;
            if let Some(l) = self.lines.as_ref() {
                l.clear(i as usize, !0);
            }
        }
    }

    /// Empty the map if the CPLB registers or the windows changed since the last fill.
    #[inline]
    pub fn sync(&mut self, mmu_epoch: u64, ram_gen: u64) {
        if self.mmu_epoch != mmu_epoch || self.ram_gen != ram_gen {
            if self.live() {
                if self.mmu_epoch != mmu_epoch {
                    self.flushes_mmu += 1;
                } else {
                    self.flushes_ram += 1;
                }
            }
            self.flush();
            self.mmu_epoch = mmu_epoch;
            self.ram_gen = ram_gen;
        }
    }

    /// The flags of `addr`'s page in the mode's map.
    pub fn get(&self, sup: bool, addr: u32) -> u8 {
        self.bytes[Self::base(sup) + (addr >> PAGE_SHIFT) as usize]
    }

    /// Set `bit` (`R`, `W`, `R_IN` or `W_IN`) of `addr`'s page. The caller has checked every
    /// condition of the module comment for it and called `sync`.
    pub fn insert(&mut self, sup: bool, addr: u32, bit: u8) {
        let i = Self::base(sup) + (addr >> PAGE_SHIFT) as usize;
        let b = &mut self.bytes[i];
        if *b == 0 {
            self.dirty.push(i as u32);
        }
        *b |= bit;
    }

    /// A block now lives in the 4 KiB code pages `[first, last]` (`addr >> 12`): stores to
    /// their 1 KiB pages, and to the one before the first, meet the barrier again.
    pub fn drop_stores(&mut self, first: u32, last: u32) {
        if !self.live() {
            return;
        }
        let lo = (first << 2).saturating_sub(1);
        let hi = (last << 2) | 3;
        for p in lo..=hi {
            for sup in [true, false] {
                let i = Self::base(sup) + p as usize;
                if self.bytes[i] & (W | W_IN) != 0 {
                    self.bytes[i] &= !(W | W_IN);
                    if let Some(l) = self.lines.as_ref() {
                        l.clear(i, W);
                    }
                }
            }
        }
    }
}
