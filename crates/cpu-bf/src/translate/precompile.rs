//! Pre-translation (`docs/translator.md` "Pre-translation"): fill the persistent code cache
//! before a run, so that the run installs a block at its first sight instead of interpreting it
//! 128 times and then compiling it on the emulation thread.
//!
//! The pass runs on a translator whose guest has run to a mark (the code of both cores is then in
//! memory: the booted memory image is the loaded `.ldr`), and translates without executing:
//! - every block the translator discovered and still holds, as it is (a block in the
//!   interpreted tier is compiled from its decode; a compiled one is in the cache already);
//! - the static successors of every block, transitively: the fall-through after a block cut by a
//!   loop bottom, the length cap or a trap, after an event-sensitive instruction and after a
//!   call, both arms of a conditional branch, direct jump and call targets, loop tops;
//! - the caller's seeds (a board's function tables).
//!
//! A cached block is used only when its key ([`codecache::key`]) matches what the running
//! translator computes when it meets the block, so the pass reaches every block through the
//! translator's own discovery ([`block::discover`]) and planning, in the mode of the moment, with
//! the loop bottoms the run would know (an `LSETUP` registers its bottom before its body is
//! discovered, and a block is never built across a known bottom, as `get_block` does), and builds
//! the `BlockInfo` as `promote` would ([`Translator::shape`]). Bottoms the pass finds in code the
//! run has not executed can split blocks the run would still build whole; each block start is
//! therefore discovered again once no new bottom turns up, and both forms are kept (the key tells
//! them apart).
//!
//! Compiling is parallel on request: each thread has its own Cranelift module ([`Jit`]), and a
//! template is a function of the block alone (the run-specific values are placeholders), so the
//! bytes stored are a single-threaded compile's; they are inserted in the order the pass found
//! them, so the file is too (`tests/precompile.rs`).
//!
//! Not state: the pass adds cache entries and nothing else the guest could see; the translator it
//! ran on is meant to be dropped (its discovery fetched through the bus, as a run's does).
//!
//! Cancel: the caller may pass a flag ([`Translator::precompile_with`]) that the pass reads
//! between blocks (discovered, keyed or compiled) and between batches of the pointer scan; once
//! it is set the pass stops, reports [`PrecompileReport::cancelled`] and writes nothing: the
//! store is held ([`super::codecache::Store::hold`]) from the start of the pass until it
//! completes, so neither the pass, nor a periodic or signal save meanwhile, nor the translator's
//! drop writes a file of a pass cut short. The flag is host-side only: it decides when the pass
//! stops, never what it translates.

use std::collections::{HashSet, VecDeque};
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};

use cpu_api::{Bus, TrapSlot};

use super::block::{self, Discovered};
use super::codecache::Template;
use super::ctx::Decoded;
use super::emit::BlockInfo;
use super::jit::Jit;
use super::plan::Plan;
use super::{plan_static_target, AddrSet, Translator};
use crate::decode::{Flow, Target};

/// What a block's `BlockInfo` takes from the translator's state rather than from the block
/// itself; `promote` and the pass take it from here, so that their keys agree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Shape {
    /// Chains through its cells (supervisor mode).
    pub chain: bool,
    /// Chains through the table at a dynamic target: not a single, and the `Step` trap slot is
    /// not armed (`promote`).
    pub table: bool,
    /// The `func_entry` hook is installed.
    pub func_entry: bool,
    /// Carries an execution counter (`EMU_XY_STATS`, not a single).
    pub count: bool,
}

impl Translator {
    /// The code version of this translator's output: the persistent cache's file names carry it
    /// (`codecache::file_name`).
    pub fn code_version(&self) -> u128 {
        self.jit.version()
    }

    /// The [`Shape`] of a block of mode `sup` (`single`: a budget-tail block) now.
    pub(crate) fn shape(&self, sup: bool, single: bool) -> Shape {
        let chain = sup;
        Shape {
            chain,
            table: chain && !single && self.interp.slot_free(TrapSlot::Step),
            func_entry: self.interp.hooks.func_entry.is_some(),
            count: !single && self.slow_ops.is_some(),
        }
    }
}

/// What a pass did (its summary line).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PrecompileReport {
    /// Distinct blocks (keys) found.
    pub blocks: u64,
    /// Of them, in the cache already (compiled by the run to the mark or an earlier pass).
    pub cached: u64,
    /// Compiled and added now, and their bytes (templates).
    pub added: u64,
    pub bytes: u64,
    /// Templates that cannot be patched: not stored (a run compiles them with its own values).
    pub unpatchable: u64,
    /// Block starts found by the pass (successors, seeds) that the translator had not
    /// discovered, and starts that do not fetch or decode or are trapped.
    pub found: u64,
    pub refused: u64,
    /// Rounds of discovery (a round after the first follows new loop bottoms).
    pub rounds: u32,
    /// Budget-tail singles considered (the instructions of the blocks the run compiled).
    pub singles: u64,
    /// Seeds found by the pointer scan of guest RAM, and those dropped for not starting with a
    /// function prologue.
    pub pointers: u64,
    pub pointers_refused: u64,
    pub threads: usize,
    /// `EMU_XY_PRECOMPILE_PIN=1` (measuring; 0 otherwise): the full blocks found also
    /// emitted into a scratch pinned tier (fast forms), refused there, the host time and the code
    /// bytes. Nothing of it is kept.
    pub pin_blocks: u64,
    pub pin_refused: u64,
    pub pin_ns: u64,
    pub pin_bytes: u64,
    /// The pass was cancelled ([`Translator::precompile_with`]'s flag): it stopped early and
    /// wrote nothing; the counts are what it had done.
    pub cancelled: bool,
}

/// Whether the caller's cancel flag is set.
fn cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|c| c.load(Ordering::Relaxed))
}

/// A block to compile: what `promote` would hand the emitter, owned.
struct Job {
    start: u32,
    sup: bool,
    /// Where it came from; a single is a budget-tail block (one instruction, never in the table).
    origin: Origin,
    bottom: bool,
    insns: Vec<Decoded>,
    plans: Vec<Plan>,
    key: u128,
    /// The timed translator's costs (`timed.rs`), set when the job is keyed, and its fetch
    /// check's sets (`timed::FetchCheck`).
    charge: Option<crate::timing::Timeline>,
    fetch_sets: Option<Vec<u16>>,
}

/// Where a job came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Origin {
    /// A block the translator discovered in the run and still held in tier 0.
    Run,
    /// Discovered by the pass (a start of the run's, a successor, a seed).
    Static,
    /// The same, with only the run's own loop bottoms (the form a run builds before it meets the
    /// bottoms the pass found in code it had not executed).
    Unsplit,
    /// A budget-tail single.
    Single,
}

impl Origin {
    /// Its `EMU_XY_CACHE_LOG` kind.
    fn kind(self, cached: bool) -> &'static str {
        match (self, cached) {
            (Origin::Run, false) => "pre-run",
            (Origin::Run, true) => "pre-run-cached",
            (Origin::Static, false) => "pre",
            (Origin::Static, true) => "pre-cached",
            (Origin::Unsplit, false) => "pre-unsplit",
            (Origin::Unsplit, true) => "pre-unsplit-cached",
            (Origin::Single, false) => "pre-single",
            (Origin::Single, true) => "pre-single-cached",
        }
    }
}

/// Jobs compiled at a time: each holds its decode (about 1 KiB per instruction).
const BATCH: usize = 2048;

/// The block starts a block's last instruction leads to without a dynamic value, and the loop
/// tops its `LSETUP`s name (`docs/translator.md`, "Pre-translation").
pub(crate) fn successors(insns: &[Decoded], out: &mut Vec<u32>) {
    for d in insns {
        for s in d.insn.slots() {
            if let Flow::LoopSetup { top, .. } = s.flow {
                out.push(d.pc.wrapping_add(top as u32));
            }
        }
    }
    let Some(last) = insns.last() else {
        return;
    };
    let flow = last
        .insn
        .slots()
        .iter()
        .map(|s| s.flow)
        .find(|f| !matches!(f, Flow::Seq))
        .unwrap_or(Flow::Seq);
    let stat = |t: Target| match t {
        Target::PcRel(o) => Some(last.pc.wrapping_add(o as u32)),
        Target::Abs(a) => Some(a),
        Target::Reg(_) | Target::PcPlusReg(_) => None,
    };
    match flow {
        // Cut by a bottom, the cap or a trap; an event-sensitive instruction; `LSETUP`; an event
        // (`RAISE`, `EXCPT`, `IDLE`: the handler returns to the next one).
        Flow::Seq | Flow::Event | Flow::LoopSetup { .. } => out.push(last.next),
        Flow::Jump(t) => out.extend(stat(t)),
        Flow::CondJump { target, .. } => {
            out.extend(stat(target));
            out.push(last.next);
        }
        Flow::Call(t) => {
            out.extend(stat(t));
            out.push(last.next);
        }
        Flow::Return(_) => {}
    }
}

impl Translator {
    /// Translate ahead of time (module docs): the translator's blocks, their static successors
    /// transitively, and `seeds` (function entries), in the current mode; compile what the code
    /// cache does not hold on `threads` threads, add it and write the cache. The translator is
    /// left with its blocks as they were, but its loop bottoms may be ahead of its guest's: drop
    /// it after the pass.
    pub fn precompile(
        &mut self,
        bus: &mut dyn Bus,
        seeds: &[u32],
        threads: usize,
    ) -> Result<PrecompileReport, String> {
        self.precompile_with(bus, seeds, threads, &mut |_| {}, None)
    }

    /// [`Translator::precompile`], calling `progress` with the report so far after each batch
    /// of blocks compiled (the window's start-up card: `blocks` found, `added` compiled). The
    /// callback only reads; the pass and the cache it writes are the same.
    ///
    /// `cancel`: once set (from any thread), the pass stops at the next block or batch of the
    /// pointer scan, well under a second, and returns its report with `cancelled` set, having
    /// written nothing; the store stays held ([`Translator::hold_code_cache`]), so the
    /// translator's drop writes nothing either. Unset, the pass is the same as without one.
    pub fn precompile_with(
        &mut self,
        bus: &mut dyn Bus,
        seeds: &[u32],
        threads: usize,
        progress: &mut dyn FnMut(&PrecompileReport),
        cancel: Option<&AtomicBool>,
    ) -> Result<PrecompileReport, String> {
        if self.code_cache.is_none() {
            return Err("precompile: no code cache is set".into());
        }
        // Nothing writes the file until the pass completes (a periodic or signal save meanwhile
        // included); released before the pass's own save below.
        self.hold_code_cache(true);
        // Nothing runs during the pass: no translated code references these.
        self.graveyard.clear();
        let mode = self.interp.supervisor();
        let mut rep = PrecompileReport {
            threads: threads.max(1),
            ..PrecompileReport::default()
        };
        let mut keys: HashSet<u128> = HashSet::new();
        let mut pending: Vec<Job> = Vec::new();
        // Block starts of this mode, in the order found (each discovered again in later rounds).
        let mut order: Vec<u32> = Vec::new();
        let mut seen: AddrSet = AddrSet::default();
        let mut queue: VecDeque<u32> = VecDeque::new();
        let mut succ = Vec::new();
        // The translator's own blocks: those in tier 0 as they are; the starts of this mode are
        // discovered again below (a compiled one is then found in the cache, a check that the
        // pass keys blocks as `promote` does) and lead to their successors.
        for id in 0..self.blocks.len() {
            let Some(b) = self.blocks[id].as_ref() else {
                continue;
            };
            if b.single {
                continue;
            }
            if b.sup == mode && seen.insert(b.start) {
                order.push(b.start);
            }
            if b.func == 0 && !b.plans.is_empty() {
                let job = Job {
                    start: b.start,
                    sup: b.sup,
                    origin: Origin::Run,
                    bottom: b.bottom,
                    insns: b.insns.clone(),
                    plans: b.plans.clone(),
                    key: 0,
                    charge: None,
                    fetch_sets: None,
                };
                self.add_job(job, &mut keys, &mut pending, &mut rep);
            }
        }
        queue.extend(seeds.iter().copied());
        let mut k = self.known_bottoms.clone();
        let mut again = true;
        let mut scanned = false;
        // Block starts that discovered, by 4 KiB page: where code is (the pointer scan's filter).
        let mut code_pages: HashSet<u32> = HashSet::new();
        let mut ptr_seeds: AddrSet = AddrSet::default();
        let mut not_fn: AddrSet = AddrSet::default();
        loop {
            rep.rounds += 1;
            let bottoms = k.len();
            // Every start found so far (when bottoms were found since they were discovered, or in
            // the first round), then what they lead to.
            if again {
                let mut q: VecDeque<u32> = order.iter().copied().collect();
                q.append(&mut queue);
                queue = q;
            }
            let mut done: AddrSet = AddrSet::default();
            while let Some(pc) = queue.pop_front() {
                if cancelled(cancel) {
                    return Ok(PrecompileReport {
                        cancelled: true,
                        ..rep
                    });
                }
                if !done.insert(pc) {
                    continue;
                }
                if seen.insert(pc) {
                    order.push(pc);
                    rep.found += 1;
                }
                if pc & 1 != 0 || self.interp.trapped(pc) {
                    rep.refused += u64::from(rep.rounds == 1);
                    continue;
                }
                let Some(d) = self.discover_as_run(bus, pc, mode, &mut k) else {
                    rep.refused += u64::from(rep.rounds == 1);
                    continue;
                };
                // A pointer seed is taken only where a function begins: most words that point
                // into code pages are data addresses or return addresses, and following their
                // successors floods the cache with blocks no run meets (measured: 4 K such seeds
                // led to 450 K starts and four times the cache for 0.7 % more hits).
                if ptr_seeds.contains(&pc) && !prologue(&d.insns) {
                    rep.pointers_refused += u64::from(not_fn.insert(pc));
                    continue;
                }
                code_pages.insert(pc >> 12);
                succ.clear();
                successors(&d.insns, &mut succ);
                for s in &succ {
                    // A static successor needs no prologue.
                    ptr_seeds.remove(s);
                }
                queue.extend(succ.iter().copied());
                let job = Job {
                    start: pc,
                    sup: mode,
                    origin: Origin::Static,
                    bottom: d.bottom,
                    insns: d.insns,
                    plans: d.plans,
                    key: 0,
                    charge: None,
                    fetch_sets: None,
                };
                self.add_job(job, &mut keys, &mut pending, &mut rep);
                if pending.len() >= BATCH {
                    self.compile_jobs(&mut pending, &mut rep, cancel);
                    progress(&rep);
                }
            }
            again = k.len() != bottoms;
            // Once: the words in guest RAM that point into code (function pointers in tables and
            // structures, return addresses saved on stacks), as further seeds.
            if !scanned {
                scanned = true;
                let more = pointer_seeds(bus, &code_pages, &seen, cancel);
                rep.pointers = more.len() as u64;
                ptr_seeds.extend(more.iter().copied());
                queue.extend(more);
            }
            if cancelled(cancel) {
                return Ok(PrecompileReport {
                    cancelled: true,
                    ..rep
                });
            }
            if !again && queue.is_empty() {
                break;
            }
        }
        // The forms a run builds before it meets the bottoms the pass found in code the run had
        // not executed: every start again with the run's own bottoms (and its block's own
        // `LSETUP`s'), kept where they differ (the key tells).
        let k0 = &self.known_bottoms;
        if k.len() > k0.len() {
            let k0 = k0.clone();
            for &pc in &order {
                if cancelled(cancel) {
                    return Ok(PrecompileReport {
                        cancelled: true,
                        ..rep
                    });
                }
                if pc & 1 != 0 || self.interp.trapped(pc) {
                    continue;
                }
                let Some(d) =
                    block::discover(&mut self.interp, bus, pc, block::MAX_BLOCK, &k0, mode)
                else {
                    continue;
                };
                let inside = d.new_bottoms.iter().any(|b| {
                    let body = &d.insns[..d.insns.len().saturating_sub(1)];
                    body.iter().any(|i| i.pc == *b)
                });
                let d = if inside {
                    // Rare (a loop set up inside its own block): a copy with its bottoms.
                    let mut k1 = k0.clone();
                    k1.extend(d.new_bottoms.iter().copied());
                    match block::discover(&mut self.interp, bus, pc, block::MAX_BLOCK, &k1, mode) {
                        Some(d) => d,
                        None => continue,
                    }
                } else {
                    d
                };
                let job = Job {
                    start: pc,
                    sup: mode,
                    origin: Origin::Unsplit,
                    bottom: d.bottom,
                    insns: d.insns,
                    plans: d.plans,
                    key: 0,
                    charge: None,
                    fetch_sets: None,
                };
                self.add_job(job, &mut keys, &mut pending, &mut rep);
                if pending.len() >= BATCH {
                    self.compile_jobs(&mut pending, &mut rep, cancel);
                    progress(&rep);
                }
            }
        }
        // Budget-tail singles (`SINGLE_AFTER`): a turn ends anywhere in a hot block, so every
        // instruction of the blocks the run compiled (dispatched `TIER_AFTER` times) gets one.
        let hot: Vec<u32> = self
            .blocks
            .iter()
            .flatten()
            .filter(|b| !b.single && b.func != 0 && b.sup == mode)
            .flat_map(|b| b.insns.iter().map(|d| d.pc))
            .collect();
        let mut done: AddrSet = AddrSet::default();
        for pc in hot {
            if cancelled(cancel) {
                return Ok(PrecompileReport {
                    cancelled: true,
                    ..rep
                });
            }
            if !done.insert(pc) || self.interp.trapped(pc) {
                continue;
            }
            let Some(d) = block::discover(&mut self.interp, bus, pc, 1, &k, mode) else {
                continue;
            };
            rep.singles += 1;
            let job = Job {
                start: pc,
                sup: mode,
                origin: Origin::Single,
                bottom: d.bottom,
                insns: d.insns,
                plans: d.plans,
                key: 0,
                charge: None,
                fetch_sets: None,
            };
            self.add_job(job, &mut keys, &mut pending, &mut rep);
            if pending.len() >= BATCH {
                self.compile_jobs(&mut pending, &mut rep, cancel);
                progress(&rep);
            }
        }
        self.compile_jobs(&mut pending, &mut rep, cancel);
        progress(&rep);
        if let Some(l) = self.cache_log.as_mut() {
            let _ = l.flush();
        }
        // The last look: a pass cancelled by now (during its last batch, or by the callback)
        // stays held and writes nothing.
        if cancelled(cancel) {
            return Ok(PrecompileReport {
                cancelled: true,
                ..rep
            });
        }
        self.hold_code_cache(false);
        self.save_code_cache()?;
        Ok(rep)
    }

    /// Hold the persistent code cache's file (`on`: nothing writes it, not even the drop) or
    /// let it be written again ([`super::codecache::Store::hold`]). The pass holds it while it
    /// runs; a caller that runs the guest to a mark before the pass (`emu-xy precompile`) holds
    /// it from the start, so that what that run compiled is not written by a pass cut short
    /// either.
    pub fn hold_code_cache(&mut self, on: bool) {
        if let Some(c) = self.code_cache.as_mut() {
            c.hold(on);
        }
    }

    /// Discover the block at `pc` in mode `sup` as `get_block` would with loop bottoms `k`: the
    /// bottoms its `LSETUP`s name join `k`, and the block is discovered again when one of them
    /// lies inside it.
    fn discover_as_run(
        &mut self,
        bus: &mut dyn Bus,
        pc: u32,
        sup: bool,
        k: &mut AddrSet,
    ) -> Option<Discovered> {
        let d = block::discover(&mut self.interp, bus, pc, block::MAX_BLOCK, k, sup)?;
        for b in &d.new_bottoms {
            k.insert(*b);
        }
        for &(b, t) in &d.loops {
            self.note_loop(b, t);
        }
        let inside = d.new_bottoms.iter().any(|b| {
            d.insns
                .iter()
                .take(d.insns.len().saturating_sub(1))
                .any(|i| i.pc == *b)
        });
        if inside {
            block::discover(&mut self.interp, bus, pc, block::MAX_BLOCK, k, sup)
        } else {
            Some(d)
        }
    }

    /// The `BlockInfo` `promote` would build for `job` now, with nonzero stand-ins for the cell
    /// and counter addresses (a template holds placeholders there, and the key only whether
    /// they exist).
    fn job_info<'a>(&self, job: &'a Job) -> BlockInfo<'a> {
        let s = self.shape(job.sup, job.origin == Origin::Single);
        let target = s.chain && job.plans.last().and_then(plan_static_target).is_some();
        BlockInfo {
            id: 0,
            start: job.start,
            insns: &job.insns,
            plans: &job.plans,
            cell_next: usize::from(s.chain),
            cell_target: usize::from(target),
            bottom: job.bottom,
            chain: s.chain,
            table: s.table,
            func_entry: s.func_entry,
            heat: usize::from(s.count),
            charge: job.charge.as_ref(),
            fetch: usize::from(job.fetch_sets.is_some()),
            fetch_sets: job.fetch_sets.as_deref().unwrap_or(&[]),
        }
    }

    /// Key `job`; queue it when it is a block not met before and not in the cache.
    fn add_job(
        &mut self,
        mut job: Job,
        keys: &mut HashSet<u128>,
        pending: &mut Vec<Job>,
        rep: &mut PrecompileReport,
    ) {
        job.charge = self.timed_charge(&job.insns, job.bottom);
        job.fetch_sets = self.timed.as_ref().and_then(|_| {
            let end = job.insns.last().map_or(job.start, |d| d.next);
            super::timed::fetch_check(job.start, end, super::timed::bp_branch(&job.insns))
                .map(|f| f.sets)
        });
        job.key = self.jit.key(&self.job_info(&job), self.interp.flat);
        if !keys.insert(job.key) {
            return;
        }
        rep.blocks += 1;
        let cached = self
            .code_cache
            .as_ref()
            .is_some_and(|c| c.contains(job.key));
        let kind = job.origin.kind(cached);
        self.log_block(kind, &job.insns, (job.sup, job.bottom), job.key, None);
        if cached {
            rep.cached += 1;
        } else {
            pending.push(job);
        }
    }

    /// `EMU_XY_PRECOMPILE_PIN`: emit the full blocks of `pending` into a scratch pinned tier, as
    /// the tier would compile them at a dispatch (`Translator::promote_pin`), timing it.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn pin_jobs(&mut self, pending: &[Job], rep: &mut PrecompileReport) {
        thread_local! {
            static SCRATCH: std::cell::RefCell<Option<super::pin::PinTier>> =
                const { std::cell::RefCell::new(None) };
        }
        SCRATCH.with(|t| {
            let mut t = t.borrow_mut();
            // A fresh tier for each pass (a core): its ids start again at 0.
            if rep.pin_blocks + rep.pin_refused == 0 {
                *t = None;
            }
            let tier = t.get_or_insert_with(|| super::pin::PinTier::new().expect("a pinned tier"));
            for job in pending.iter().filter(|j| j.origin != Origin::Single) {
                let s = self.shape(job.sup, false);
                let b = super::pin::BlockIn {
                    id: rep.pin_blocks as u32 + rep.pin_refused as u32,
                    start: job.start,
                    insns: &job.insns,
                    plans: &job.plans,
                    bottom: job.bottom,
                    chain: s.chain,
                    table: s.table,
                    func_entry: s.func_entry,
                    flat: self.interp.flat,
                    self_nest: self.interp.strict.self_nest,
                    rom: None,
                    pure: None,
                    charge: job.charge.as_ref(),
                    fetch: None,
                };
                let before = tier.code_bytes();
                let t0 = std::time::Instant::now();
                let ok = tier.compile(b.id, &b);
                rep.pin_ns += t0.elapsed().as_nanos() as u64;
                rep.pin_bytes += (tier.code_bytes() - before) as u64;
                if ok {
                    rep.pin_blocks += 1;
                } else {
                    rep.pin_refused += 1;
                }
            }
        });
    }

    /// Compile the pending jobs on `rep.threads` threads and add their templates to the cache in
    /// the order queued. Cancelled (`cancel` set) meanwhile: the threads stop at their next job
    /// and nothing of the batch is added (the pass then stops).
    fn compile_jobs(
        &mut self,
        pending: &mut Vec<Job>,
        rep: &mut PrecompileReport,
        cancel: Option<&AtomicBool>,
    ) {
        if pending.is_empty() {
            return;
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if std::env::var_os("EMU_XY_PRECOMPILE_PIN").is_some() {
            self.pin_jobs(pending, rep);
        }
        let flat = self.interp.flat;
        let threads = rep.threads.min(pending.len());
        let out: Vec<Option<Template>> = if threads <= 1 {
            let infos: Vec<BlockInfo<'_>> = pending.iter().map(|j| self.job_info(j)).collect();
            let jit = &mut self.jit;
            infos
                .iter()
                .map_while(|i| (!cancelled(cancel)).then(|| jit.template(i, flat, false)))
                .collect()
        } else {
            let infos: Vec<BlockInfo<'_>> = pending.iter().map(|j| self.job_info(j)).collect();
            compile_parallel(&infos, flat, threads, self.jit.version(), cancel)
        };
        if cancelled(cancel) {
            pending.clear();
            return;
        }
        let cc = self.code_cache.as_mut().expect("checked by precompile");
        for (job, t) in pending.iter().zip(&out) {
            match t {
                Some(t) => {
                    // Not promoted: installed at a run's promotion, not at first sight.
                    cc.insert(job.key, job.start, t, 0);
                    rep.added += 1;
                    rep.bytes += t.code.len() as u64;
                }
                None => rep.unpatchable += 1,
            }
        }
        pending.clear();
    }

    /// `EMU_XY_CACHE_LOG` (diagnostics, not state; it does not change any key): one line per
    /// block the cache is consulted for, or the pass finds. `since`: when the work the line
    /// reports began, read only with `EMU_XY_STATS` (the diagnostics clock of `promote`); its host
    /// time is logged, 0 without.
    pub(crate) fn log_block(
        &mut self,
        kind: &str,
        insns: &[Decoded],
        (sup, bottom): (bool, bool),
        key: u128,
        since: Option<std::time::Instant>,
    ) {
        let Some(l) = self.cache_log.as_mut() else {
            return;
        };
        let (Some(first), Some(last)) = (insns.first(), insns.last()) else {
            return;
        };
        let text: Vec<String> = insns
            .iter()
            .map(|i| crate::decode::format_insn(&i.insn, i.pc))
            .collect();
        let _ = writeln!(
            l,
            "{kind} {:08x} {:08x} n {} sup {} bottom {} key {key:032x} us {} | {}",
            first.pc,
            last.next,
            insns.len(),
            u8::from(sup),
            u8::from(bottom),
            since.map_or(0, |s| s.elapsed().as_micros()),
            text.join(" ; ")
        );
    }
}

/// Whether a block begins as a compiled function does: `LINK`, or a push of one register or a
/// range (PRM pp. 8-146 to 8-151).
pub(crate) fn prologue(insns: &[Decoded]) -> bool {
    use crate::decode::Op;
    let Some(first) = insns.first() else {
        return false;
    };
    let s = &first.insn.slots[0];
    match s.op {
        Op::Push => true,
        Op::Linkage | Op::PushPopMul16 => {
            let t = crate::decode::format_insn(&first.insn, first.pc);
            t.starts_with("link") || t.starts_with("[--sp]")
        }
        _ => false,
    }
}

/// The aligned words of the RAM `bus` offers as windows (`Bus::ram_windows`) whose values are
/// even addresses in `code_pages` (4 KiB pages holding a discovered block) and not in `seen`:
/// candidate block starts the static successors miss, reached through a pointer. A value that
/// is not code costs a discovery and at worst a useless entry, never a wrong one (a block hits
/// only when a run discovers the same block). `cancel` set: it stops within [`SCAN_STEP`] words
/// (what it found so far is returned; the pass then stops).
pub(crate) fn pointer_seeds(
    bus: &mut dyn Bus,
    code_pages: &HashSet<u32>,
    seen: &AddrSet,
    cancel: Option<&AtomicBool>,
) -> Vec<u32> {
    let mut windows = Vec::new();
    bus.ram_windows(&mut |w| windows.push((w.base(), w.len())));
    windows.sort_unstable();
    let mut out = Vec::new();
    let mut picked: AddrSet = AddrSet::default();
    for (base, len) in windows {
        let end = u64::from(base) + u64::from(len);
        let mut a = u64::from(base.next_multiple_of(4));
        while a + 4 <= end {
            if (a / 4) % SCAN_STEP == 0 && cancelled(cancel) {
                return out;
            }
            if let Ok(v) = bus.read(a as u32, cpu_api::Width::B4) {
                let v = v as u32;
                if v & 1 == 0
                    && code_pages.contains(&(v >> 12))
                    && !seen.contains(&v)
                    && picked.insert(v)
                {
                    out.push(v);
                }
            }
            a += 4;
        }
    }
    out
}

/// Words of the pointer scan between looks at the cancel flag.
const SCAN_STEP: u64 = 1 << 16;

/// Compile `infos` on `threads` threads, each with its own module (whose code version must be
/// `version`); the templates in `infos`' order. `cancel` set: each thread stops at its next job
/// (the caller then drops the batch).
fn compile_parallel(
    infos: &[BlockInfo<'_>],
    flat: bool,
    threads: usize,
    version: u128,
    cancel: Option<&AtomicBool>,
) -> Vec<Option<Template>> {
    let mut out: Vec<Option<Template>> = (0..infos.len()).map(|_| None).collect();
    let parts: Vec<Vec<(usize, Option<Template>)>> = std::thread::scope(|s| {
        let hs: Vec<_> = (0..threads)
            .map(|t| {
                s.spawn(move || {
                    let mut jit = Jit::new();
                    assert_eq!(jit.version(), version, "one code version in the process");
                    (t..infos.len())
                        .step_by(threads)
                        .map_while(|i| {
                            (!cancelled(cancel)).then(|| (i, jit.template(&infos[i], flat, false)))
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        hs.into_iter()
            .map(|h| h.join().expect("a compile thread"))
            .collect()
    });
    for (i, t) in parts.into_iter().flatten() {
        out[i] = t;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::decode;

    /// A block of the instructions encoded by `words` (16-bit parcels) from `pc`.
    fn block(pc: u32, words: &[u16]) -> Vec<Decoded> {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let mut at = 0usize;
        let mut out = Vec::new();
        while at < bytes.len() {
            let insn = decode(&bytes[at..]).expect("decodes");
            let a = pc + at as u32;
            out.push(Decoded {
                pc: a,
                next: a + u32::from(insn.len),
                insn,
                slow: false,
                par: None,
                event: false,
                term: false,
            });
            at += usize::from(insn.len);
        }
        out
    }

    fn succ(pc: u32, words: &[u16]) -> (Vec<String>, Vec<u32>) {
        let b = block(pc, words);
        let text = b
            .iter()
            .map(|d| crate::decode::format_insn(&d.insn, d.pc))
            .collect();
        let mut out = Vec::new();
        successors(&b, &mut out);
        (text, out)
    }

    // Encodings (PRM ch. 20 "Instruction Set Reference"): NOP 0x0000, RTS 0x0010, JUMP.S
    // 0x2000 | pcrel12/2, IF CC JUMP 0x1800 | pcrel10/2 (IF !CC 0x1000), CALL pcrel24/2 as
    // 0xE3 high byte and 16 bits, LSETUP 0xE080 | lc << 4 | soffset4, eoffset10.

    #[test]
    fn a_block_cut_by_the_cap_or_a_bottom_falls_through() {
        let (t, s) = succ(0x1000, &[0x0000, 0x0000]);
        assert_eq!(t, ["nop;", "nop;"], "{t:?}");
        assert_eq!(s, [0x1004]);
    }

    #[test]
    fn a_return_has_no_static_successor() {
        let (t, s) = succ(0x1000, &[0x0000, 0x0010]);
        assert!(t[1].starts_with("rts"), "{t:?}");
        assert!(s.is_empty(), "{s:?}");
    }

    #[test]
    fn a_jump_goes_to_its_target_only() {
        // JUMP.S +0x10
        let (t, s) = succ(0x1000, &[0x2008]);
        assert!(t[0].starts_with("jump.s"), "{t:?}");
        assert_eq!(s, [0x1010]);
    }

    #[test]
    fn a_conditional_branch_has_both_arms() {
        // IF CC JUMP -4 (to the instruction before), and IF !CC JUMP +8
        let (t, s) = succ(0x1002, &[0x1bfe]);
        assert!(t[0].starts_with("if cc jump"), "{t:?}");
        assert_eq!(s, [0x0ffe, 0x1004]);
        let (t, s) = succ(0x1000, &[0x1004]);
        assert!(t[0].starts_with("if !cc jump"), "{t:?}");
        assert_eq!(s, [0x1008, 0x1002]);
    }

    #[test]
    fn a_call_has_its_target_and_its_return_address() {
        // CALL +0x100 (pcrel24 = 0x80)
        let (t, s) = succ(0x2000, &[0xe300, 0x0080]);
        assert!(t[0].starts_with("call"), "{t:?}");
        assert_eq!(s, [0x2100, 0x2004]);
    }

    #[test]
    fn an_lsetup_names_its_top_and_falls_through() {
        // LSETUP (+4, +8) LC0: soffset 2 (x2), eoffset 4 (x2)
        let (t, s) = succ(0x3000, &[0xe082, 0x0004]);
        assert!(t[0].starts_with("lsetup"), "{t:?}");
        assert_eq!(s, [0x3004, 0x3004]);
    }
}
