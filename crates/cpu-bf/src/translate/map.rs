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

pub struct Map {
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

    /// Point `ctx` at the mode's map.
    pub fn select(&self, ctx: &mut Ctx, sup: bool) {
        ctx.map = self.table(sup);
    }

    /// Whether any bit may be set.
    pub fn live(&self) -> bool {
        !self.dirty.is_empty()
    }

    pub fn flush(&mut self) {
        for i in self.dirty.drain(..) {
            self.bytes[i as usize] = 0;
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
                self.bytes[Self::base(sup) + p as usize] &= !(W | W_IN);
            }
        }
    }
}
