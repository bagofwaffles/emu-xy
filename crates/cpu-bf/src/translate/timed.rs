//! The timed translator: translated code charged with the timing model's static block costs
//! (`docs/translator.md`, "Timed translation").
//!
//! With a timing model installed in the translator's interpreter, every block is priced once,
//! when it is discovered, by [`crate::timing::timeline`] (block mode: the scoreboard starts
//! empty at the block's start), and every tier charges that price: compiled code (Cranelift and
//! the pinned tier), the interpreted tier-0 blocks, budget-tail singles and the dispatcher's
//! single steps. So the cycles a run takes do not depend on which tier ran a block.
//!
//! **One budget for cycles, ticks and instructions.** The chain's budget counts all three: a
//! dispatch enters with [`encode`]`(c, carry)` = `UNIT * c + TICK * (15 - carry) + (TICK - 1)`
//! for `c` cycles left and the run's tick carry, each instruction takes `UNIT * cost + 1` and
//! each sixteenth of a cycle of an estimate `TICK`. The cycles done are what the budget lost in
//! whole [`UNIT`]s: the whole cycles of the carry and the ticks, as the dispatcher's count `n`
//! takes them, so a dispatch's tests do not depend on where it began. The instructions run are
//! `TICK - 1 - budget.rem_euclid(TICK)`, exact while a dispatch runs fewer than [`TICK`]
//! instructions, which [`CAP`] guarantees (every instruction costs at least one cycle). A
//! block's entry test is then "the cycles fit", and translated code charges its blocks by
//! constants as before, at no cost per block.

use crate::decode::Insn;
use crate::timing::{Timeline, TimingConfig};

use super::ctx::Decoded;

/// The budget's unit for one cycle (module docs).
pub(crate) const UNIT: i64 = 1 << 20;
/// A sixteenth of a cycle (the estimates' resolution, item 7 of the rules): the budget below
/// [`UNIT`] holds ticks above this and the instructions run below it.
pub(crate) const TICK: i64 = 1 << 16;
/// The most cycles one dispatch is given (fewer instructions than `TICK`, with room for the
/// exit costs past the budget).
pub(crate) const CAP: u64 = 1 << 15;
/// Exact data-side pricing (the model's tags; `timing-data` built), else the estimate.
pub(crate) const EXACT_DATA: bool = cfg!(feature = "timing-data");
/// Exact instruction-fetch pricing (`timing-fetch` built), else the estimate.
pub(crate) const EXACT_FETCH: bool = cfg!(feature = "timing-fetch");

/// The timed translator's configuration: the timing model's rule values, which the blocks'
/// costs were computed under. SYSCFG.BPEN, which the firmware changes often, selects between a
/// block's two sets of exit costs at run time (`Ctx::bp`).
pub(crate) struct Timed {
    pub cfg: TimingConfig,
}

impl Timed {
    /// EST-DATA-HIT and EST-DATA-MISS for this core, sixteenths of a cycle (`Timeline::data_ticks`).
    pub fn data_ticks(&self) -> [u64; 2] {
        use crate::timing::RuleId;
        let (hit, miss) = if self.cfg.slave {
            (RuleId::EstHitSlave, RuleId::EstMissSlave)
        } else {
            (RuleId::EstHit, RuleId::EstMiss)
        };
        [self.cfg.value(hit), self.cfg.value(miss)]
    }

    /// The costs of a block of `insns`: its timeline (`wrap`: the block is a loop of its own,
    /// `timing::timeline_loop`; `complete`: it ends at a terminator or a loop bottom), and
    /// without the fetch model, the fetch estimate (EST-FETCH) of code outside L1 instruction
    /// memory, at its entry.
    pub fn charge(&self, insns: &[Decoded], wrap: bool, complete: bool) -> Timeline {
        use crate::timing::mem::{region, Region};
        use crate::timing::RuleId;
        let refs: Vec<&Insn> = insns.iter().map(|d| &d.insn).collect();
        let mut t = crate::timing::timeline_loop(&self.cfg, &refs, wrap, complete);
        if !EXACT_FETCH
            && insns
                .first()
                .is_some_and(|d| region(d.pc) != Region::L1Inst)
        {
            let per = self.cfg.value(if self.cfg.slave {
                RuleId::EstFetchSlave
            } else {
                RuleId::EstFetch
            });
            // 256ths of a cycle an instruction, in sixteenths, rounded.
            t.entry_ticks = (insns.len() as u64 * per + 8) / 16;
        }
        if !EXACT_DATA {
            t.data_ticks = self.data_ticks();
        }
        t
    }
}

/// The timed translator's instruction-fetch check of a block in code the instruction cache may
/// hold (outside L1 instruction memory; `timing-fetch` built): for each 32-byte line the block
/// spans, the instruction-cache slot that held it when the block last fetched and that slot's
/// count (`TimingModel::fetch_gens`), in `seen` as (slot, count) pairs. The cache replaces
/// round-robin, so a hit changes nothing: while no slot's count has moved every line hits
/// again, at no cost, and translated code goes on; otherwise `h_fetch` prices the fetch with
/// the model (`TimingModel::fetch_range`). `sets` has an entry per line (its cache set).
///
/// A block that ends in a branch of a form the BP predicts (`timing::block::bp_form`) has one
/// more pair, last, for its branch's row of the BP table ([`BP_SET`] in `sets`), and after the
/// pairs a word that is 1 while the table does not hold the branch: its taken exit then costs
/// what it does with BPEN clear (`emit`'s exit costs). A miss leaves the pair's count one the
/// model never has, so the next entry looks again (and learns, BR-BP-REPLACE).
pub struct FetchCheck {
    pub sets: Vec<u16>,
    pub seen: Box<[std::sync::atomic::AtomicU64]>,
    /// The branch the block ends in, if the BP predicts its form.
    pub bp: Option<u32>,
}

/// The `sets` entry of a fetch check's BP pair ([`FetchCheck`]).
pub(crate) const BP_SET: u16 = u16::MAX;

/// The byte offset in a fetch check's `seen` of the word that says the BP table does not hold
/// the block's branch, for a check of `sets` (`None`: the block has no BP pair).
pub(crate) fn bp_miss_offset(sets: &[u16]) -> Option<i32> {
    (sets.last() == Some(&BP_SET)).then(|| 16 * sets.len() as i32)
}

/// The instruction cache's sets (`timing::mem::new_icache`).
const ICACHE_SETS: u32 = 128;

/// The fetch check for a block spanning `[start, end)` and ending in the branch at `bp` (one
/// of a form the BP predicts), if it needs one.
pub(crate) fn fetch_check(start: u32, end: u32, bp: Option<u32>) -> Option<Box<FetchCheck>> {
    use crate::timing::mem::{region, Region};
    if !cfg!(feature = "timing-fetch") {
        return None;
    }
    let mut sets: Vec<u16> = if region(start) == Region::L1Inst {
        Vec::new()
    } else {
        ((start >> 5)..=(end.wrapping_sub(1) >> 5))
            .map(|l| (l % ICACHE_SETS) as u16)
            .collect()
    };
    if bp.is_some() {
        sets.push(BP_SET);
    }
    if sets.is_empty() {
        return None;
    }
    // Slot 0 with a count no model has: the first entry prices the fetch. Then the BP word.
    let seen = sets
        .iter()
        .flat_map(|_| [0, u64::MAX])
        .chain(bp.map(|_| 1))
        .map(std::sync::atomic::AtomicU64::new)
        .collect();
    Some(Box::new(FetchCheck { sets, seen, bp }))
}

/// The branch a block of `insns` ends in, if the BP predicts its form (`fetch_check`).
pub(crate) fn bp_branch(insns: &[Decoded]) -> Option<u32> {
    insns
        .last()
        .filter(|d| crate::timing::block::bp_form(&d.insn))
        .map(|d| d.pc)
}

/// Translated code's fetch check missed (`emit::Emitter::fetch_check`, the pinned tier's at a
/// block's entry): price block `block`'s fetch now, `ctx.budget` the budget before it.
///
/// # Safety
/// As `helpers::h_load`: `ctx` the live context of the current entry into translated code.
#[allow(unsafe_code)]
pub unsafe extern "C" fn h_fetch(ctx: *mut super::ctx::Ctx, block: u64, _: u32) -> i64 {
    // SAFETY: as `helpers::h_load`.
    let tr = unsafe { (*ctx).tr.as_mut().unwrap() };
    // SAFETY: plain fields of the live context.
    tr.interp.progress = unsafe { (*ctx).progress() };
    tr.price_fetch(block as u32);
    // SAFETY: as above.
    unsafe { tr.drain_timed(ctx) };
    0
}

/// A priced page's access that failed translated code's inline hit test (the pinned tier's
/// `tag_test`): the model's price of it (`TimingModel::access`), off the budget in `ctx`
/// (`ctx.budget` the budget before the instruction); translated code then makes the access
/// itself, the page being certified. `kind`: the width in bytes, plus 8 for a store, the
/// instruction's static cost in bits 8 to 31 (`Interp::timed_own`) and its pc in the high
/// word.
/// Called only from the pinned tier's code (unused on a host without it).
///
/// # Safety
/// As `helpers::h_load`.
#[allow(unsafe_code)]
#[cfg_attr(
    not(all(target_os = "macos", target_arch = "aarch64")),
    allow(dead_code)
)]
pub unsafe extern "C" fn h_price(ctx: *mut super::ctx::Ctx, addr: u64, kind: u64) -> u64 {
    // SAFETY: as `helpers::h_load`.
    let tr = unsafe { (*ctx).tr.as_mut().unwrap() };
    // SAFETY: plain fields of the live context.
    tr.interp.progress = unsafe { (*ctx).progress() };
    tr.interp.timed_own = (kind >> 8) & 0xff_ffff;
    tr.interp.price_access(
        (kind >> 32) as u32,
        addr as u32,
        (kind & 7) as u8,
        kind & 8 != 0,
    );
    // SAFETY: as above.
    unsafe { tr.drain_timed(ctx) };
    0
}

impl super::Translator {
    /// Price block `id`'s instruction fetch (its fetch check, if any) into
    /// `Interp::timed_extra`, and note the counts the check compares with.
    pub(crate) fn price_fetch(&mut self, id: u32) {
        #[cfg(feature = "timing-fetch")]
        {
            use std::sync::atomic::Ordering;
            let Some(b) = self.blocks.get(id as usize).and_then(|b| b.as_ref()) else {
                return;
            };
            let (Some(f), Some(t)) = (b.fetch.as_deref(), self.interp.timing.as_deref_mut()) else {
                return;
            };
            let lines = f.sets.len() - usize::from(f.bp.is_some());
            let mut c = 0;
            if lines > 0 {
                let mut slots = vec![0u32; lines];
                for (k, s) in slots.iter_mut().enumerate() {
                    *s = f.seen[2 * k].load(Ordering::Relaxed) as u32;
                }
                c = t.fetch_range(b.start, b.end, &self.interp.mmu, &mut slots);
                let gens = t.fetch_gens();
                for (k, &slot) in slots.iter().enumerate() {
                    f.seen[2 * k].store(u64::from(slot), Ordering::Relaxed);
                    f.seen[2 * k + 1].store(gens[slot as usize], Ordering::Relaxed);
                }
            }
            if let Some(pc) = f.bp {
                // The lookup the branch makes as it is fetched (BR-BP-TABLE): a branch the
                // table does not hold looks again at its next fetch (it may be learned then),
                // a held one only once its row changed. With BPEN clear the BP neither looks
                // nor learns, until BPEN changes (`fetch_sync`).
                let (held, g, look) = if self.interp.regs.syscfg & 0x100 != 0 {
                    let (h, g) = t.bp_lookup(pc);
                    (h, g, !h)
                } else {
                    (false, t.bp_row(pc), false)
                };
                let count = if look { u64::MAX } else { t.fetch_gens()[g] };
                f.seen[2 * lines].store(g as u64, Ordering::Relaxed);
                f.seen[2 * lines + 1].store(count, Ordering::Relaxed);
                f.seen[2 * lines + 2].store(u64::from(!held), Ordering::Relaxed);
            }
            self.interp.timed_extra += c;
        }
        #[cfg(not(feature = "timing-fetch"))]
        let _ = id;
    }

    /// The model's instruction-cache counts for translated code's fetch checks (`Ctx::icgen`),
    /// moved first when the memory protection changed since the last call (cacheability).
    pub(crate) fn fetch_sync(&mut self) {
        #[cfg(feature = "timing-fetch")]
        if let Some(t) = self.interp.timing.as_deref_mut() {
            let epoch = self.interp.mmu.inst_epoch();
            if epoch != self.fetch_epoch {
                self.fetch_epoch = epoch;
                t.fetch_changed();
            }
            let bpen = self.interp.regs.syscfg & 0x100 != 0;
            if bpen != self.fetch_bpen {
                self.fetch_bpen = bpen;
                t.bp_moved();
            }
            self.ctx.icgen = t.fetch_gens().as_ptr() as usize;
        }
        if let Some(t) = self.interp.timing.as_deref_mut() {
            self.ctx.ltab = t.line_table() as usize;
        }
        #[cfg(feature = "timing-data")]
        if let Some(t) = self.interp.timing.as_deref() {
            let v = t.data_view();
            self.ctx.dtags = v.tags.map(|p| p as usize);
            self.ctx.ddirty = v.dirty.map(|p| p as usize);
            self.ctx.dfill = v.fill as usize;
        }
    }

    /// Charge the data-access costs the interpreter priced since the last call
    /// (`Interp::timed_extra`) to translated code: off the budget in `ctx`, which translated
    /// code reloads after a helper, and onto CYCLES when the code keeps it in `Regs`
    /// (`Ctx::cyc_live`).
    ///
    /// # Safety
    /// `ctx` is the live context of the current entry into translated code (a helper's).
    #[allow(unsafe_code)]
    pub(crate) unsafe fn drain_timed(&mut self, ctx: *mut super::ctx::Ctx) {
        // SAFETY: plain fields of the live context, and the bus it lends the helpers, which none
        // of them is using now.
        unsafe {
            if (*ctx).turns != 0 && (*(*ctx).bus).turns_over() {
                (*ctx).turns = 0;
            }
        }
        let c = std::mem::take(&mut self.interp.timed_extra);
        let t = std::mem::take(&mut self.interp.timed_ticks);
        if c == 0 && t == 0 {
            return;
        }
        // SAFETY: plain fields of the live context; `self` does not reach the `Ctx` here.
        let (live, ccen) = unsafe {
            (*ctx).budget -= UNIT * c as i64 + TICK * t as i64;
            ((*ctx).cyc_live, (*ctx).ccen)
        };
        if live != 0 && ccen != 0 && !self.interp.flat {
            let r = &mut self.interp.regs;
            r.set_cycles64(r.cycles64().wrapping_add(c));
        }
    }
}

/// Whether translated code may access `addr` directly (its page in the map) under the timed
/// translator, at no cost: L1 data memory (which the data-side model charges only for line
/// crossings and sub-bank collisions). Other pages are priced (`priced_page`).
pub(crate) fn direct(addr: u32) -> bool {
    crate::timing::mem::region(addr) == crate::timing::mem::Region::L1Data
}

/// The map bits of a priced page translated code may access directly (`map::T`, with `map::B`
/// for data cache block B), or `None` when every access must take the helper: a write-back
/// page of the data cache, or for loads a write-through one. A hit there costs nothing (the
/// model's D-DCACHE-HIT is 0) and changes nothing but a clean line's dirty bit, which the test
/// leaves to the helper.
pub(crate) fn priced_page(i: &crate::interp::Interp, addr: u32, write: bool) -> Option<u8> {
    #[cfg(feature = "timing-data")]
    {
        use crate::timing::mem::{data_props, dcache_block, DataProps};
        use crate::timing::RuleId;
        let hit_free = i
            .timing
            .as_deref()
            .is_some_and(|t| t.config().value(RuleId::DataCacheHit) == 0);
        let b = dcache_block(&i.mmu, addr)?;
        let bits = super::map::T | if b == 1 { super::map::B } else { 0 };
        match data_props(&i.mmu, addr) {
            DataProps::WriteBack if hit_free => Some(bits),
            DataProps::WriteThrough if hit_free && !write => Some(bits),
            _ => None,
        }
    }
    #[cfg(not(feature = "timing-data"))]
    {
        // The estimate: a cacheable page's accesses are priced through the recent-line table,
        // which translated code tests and updates on its hit path (`map::E`).
        use crate::timing::mem::{data_props, DataProps};
        let _ = write;
        i.timing.as_deref()?;
        match data_props(&i.mmu, addr) {
            DataProps::WriteBack | DataProps::WriteThrough => Some(super::map::E),
            _ => None,
        }
    }
}

/// The encoded budget a dispatch enters with for `cycles` cycles left, the run's tick carry
/// being `carry` (under 16): the carry is in the budget, so the cycles the dispatch has run
/// (`cycles_done`, the budget's tests) are the whole cycles of the carry and its ticks, as the
/// run's count `n` takes them (`Translator::charge_ticks`), wherever dispatches begin and end.
pub(crate) fn encode(cycles: u64, carry: u64) -> i64 {
    UNIT * cycles.min(CAP) as i64 + TICK * (15 - carry.min(15) as i64) + (TICK - 1)
}

/// The cycles left in an encoded budget (negative after an exit cost past it).
#[cfg(test)]
pub(crate) fn cycles_left(budget: i64) -> i64 {
    budget.div_euclid(UNIT)
}

/// The cycles (or, untimed, the instructions) run since the dispatch entered, as translated
/// code left `ctx.budget` (before a call-out: before the calling instruction). Pinned tier only
/// (unused on a host without it).
#[cfg_attr(
    not(all(target_os = "macos", target_arch = "aarch64")),
    allow(dead_code)
)]
pub(crate) fn cycles_done(ctx: &super::ctx::Ctx) -> u64 {
    (ctx.run_budget.div_euclid(ctx.unit) - ctx.budget.div_euclid(ctx.unit)).max(0) as u64
}

/// The instructions run since the dispatch whose budget `entry` was.
pub(crate) fn instructions_run(budget: i64) -> u64 {
    (TICK - 1 - budget.rem_euclid(TICK)) as u64
}

/// The ticks (sixteenths of a cycle) run since the dispatch whose budget `entry` was.
pub(crate) fn ticks_run(entry: i64, budget: i64) -> u64 {
    (entry.div_euclid(TICK) - budget.div_euclid(TICK)).max(0) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_budget_carries_cycles_ticks_and_instructions_apart() {
        let b0 = encode(1000, 0);
        // three instructions costing 1, 4 and 2 cycles, an exit cost of 4, and an estimate of
        // 11 eighths of a cycle (22 ticks)
        let b = b0 - (UNIT + 1) - (4 * UNIT + 1) - (2 * UNIT + 1) - 4 * UNIT - 22 * TICK;
        assert_eq!(ticks_run(b0, b), 11 * 16 + 22);
        assert_eq!(instructions_run(b), 3);
        // past the budget: the cycles left go negative, the count stays exact
        let b = encode(2, 15) - 3 * (UNIT + 1) - 8 * UNIT;
        assert_eq!(cycles_left(b), -9);
        assert_eq!(instructions_run(b), 3);
    }

    /// With the carry in the budget, a dispatch's tests see the run's own count: the cycles
    /// done are the whole cycles of the carry and the ticks, and where a dispatch began does not
    /// change the budget it reaches (up to the instructions in the low part).
    #[test]
    fn the_budget_holds_the_tick_carry() {
        let hard = 1000u64;
        for carry in 0..16u64 {
            for ticks in [0u64, 1, 5, 15, 16, 17, 31, 160, 1237] {
                let b0 = encode(hard, carry);
                let b = b0 - TICK * ticks as i64;
                assert_eq!(
                    (b0.div_euclid(UNIT) - b.div_euclid(UNIT)) as u64,
                    (carry + ticks) / 16
                );
                // the same ticks from a dispatch that began `ticks / 2` later, as the run's
                // count and carry then were
                let (t1, t2) = (ticks / 2, ticks - ticks / 2);
                let (n1, c1) = ((carry + t1) / 16, (carry + t1) % 16);
                let split = encode(hard - n1, c1) - TICK * t2 as i64;
                assert_eq!(split.div_euclid(TICK), b.div_euclid(TICK));
            }
        }
    }

    #[test]
    fn a_dispatch_is_capped_below_the_tick() {
        assert_eq!(cycles_left(encode(u64::MAX, 0)), CAP as i64);
        assert!(CAP < TICK as u64);
    }
}
