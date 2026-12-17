//! The dispatcher's side of the exact wait-loop fast-forward (`docs/wait-loops.md`;
//! the shared types are in [`crate::waitloop`]).
//!
//! At the first dispatch of a run, at a block start (the *anchor*), the dispatcher may run a
//! *witness*: the next instructions on the interpreter one by one, through the dispatcher's own
//! per-instruction checks (so they are the run's real execution, not a rehearsal), with the
//! interpreter recording every access (`Interp::wit`) and the bus every MMR read
//! (`Bus::steady_begin`). When the pc is back at the anchor the trip is judged; a steady one
//! lets the dispatcher skip the whole trips that fit before the run's soft budget at once. A
//! steady trip that read no MMR through the bus also leaves a [`Proof`] at the anchor's block,
//! which a later dispatch there checks against the core and memory as they are then (the key,
//! every location the trip touched, every instruction it fetched) before skipping again; that
//! makes the fast-forward cheap for loops a run enters over and over. Failed witnesses back off
//! per block.

use cpu_api::{Bus, Exit, MmrEvent, TrapSlot, Width};

use super::{plan, Translator};
use crate::waitloop::{
    trips, Census, Key, Mode, Probe, Proof, Recorder, WlStats, C_CUT, C_CYCLES, C_EVENT, C_FATAL,
    C_KEY, C_LONG, C_MMR_UNSTABLE, C_NOWIN, C_ROM, C_STORE, L_MAX,
};

/// What the dispatcher does after the fast-forward looked at a dispatch.
pub(super) enum Wl {
    /// Go on as without it.
    Normal,
    /// Run the instruction at the pc on the interpreter (`wl_step`): a witness is in progress.
    Step,
    /// Trips were skipped: the dispatcher's loop starts again at the same pc.
    Skipped,
}

/// What the dispatcher does after [`Translator::wl_probe_go`] or [`Translator::wl_dispatch`].
pub(super) enum Go {
    /// Go on with the dispatch.
    On,
    /// Start the dispatcher's loop again at the pc now: trips were skipped, or (`stepped`) one
    /// instruction ran on the interpreter.
    Again { stepped: bool },
    /// The run ends (an instruction stepped ended it).
    Return((u64, Exit)),
}

/// The back-off after a block's `f`th failed witness in a row, in first dispatches of a run at
/// the block: 2^(f + FIRST_WAIT), f at most `MAX_FAILS`.
const FIRST_WAIT: u8 = 6;
/// The wait after a first dispatch with too little room for a witness.
const SHORT_WAIT: u32 = 16;
const MAX_FAILS: u8 = 14;
/// The failed witnesses' instructions are kept under 1/`WASTE` of the instructions the core
/// has run with the fast-forward on (a witness runs on the interpreter, some 30 to 100 times a
/// translated instruction's cost): a few tenths of a percent of host time at most.
const WASTE: u64 = 32768;
const WASTE_FREE: u64 = 4096;
/// The most instructions stepped after a failed witness to reach a known block start (a block is
/// at most 64).
const RESYNC: u32 = 64;
/// The least room (soft budget left) a witness starts with, and in trips of the length last
/// seen at the anchor.
pub(super) const MIN_ROOM: u64 = 64;
/// First dispatches of a run a new block lets pass before its first witness: a wait loop's
/// anchor is a block runs start at over and over, and a witness in code run once (a short
/// program, a boot path) would only take the dispatches, and the tier counting and promotion
/// they drive, away from it.
pub(super) const FIRST_SEEN: u32 = 1;
const ROOM_TRIPS: u64 = 3;

/// The fast-forward's state in a translator (not state of the guest: nothing here is in a
/// snapshot, and a run with it off is the same run).
pub(crate) struct WaitLoops {
    pub(crate) mode: Mode,
    /// This run may fast-forward (`wl_enabled`, set at the run's start).
    pub(crate) on: bool,
    /// Instructions the runs with the fast-forward on have run (or skipped): the base of the
    /// failed witnesses' budget.
    pub(crate) ran: u64,
    /// The negative control ([`crate::waitloop::neg_from_env`]).
    pub(crate) neg: bool,
    /// Bumped whenever the trap set changes: a proof made under other traps is not used.
    pub(crate) epoch: u64,
    /// Bumped whenever a translation is dropped (`remove_block`, `flush`): while it stays the
    /// same, no byte of any live block's code has changed (the store barrier and
    /// `Cpu::invalidate` drop a block before its bytes may differ).
    pub(crate) code_epoch: u64,
    /// The proofs the blocks hold now (the dispatcher looks at a block's proof only while
    /// there are any).
    pub(crate) proofs: u32,
    probe: Option<Box<Probe>>,
    /// A record kept for its capacity between witnesses.
    spare: Option<Box<Recorder>>,
    /// After a failed witness: instructions the dispatcher may still step on the interpreter to
    /// reach a block start, rather than make a new block in the middle of one (`wl_resync`).
    resync: u32,
    /// The pc of the instruction the last witness or resync step ran.
    last: u32,
    pub(crate) census: Option<Box<Census>>,
    pub(crate) stats: WlStats,
    /// With `EMU_XY_STATS`: the first run of bytes that failed a proof's check, by address
    /// (diagnostics).
    pub(crate) miss: Option<std::collections::HashMap<u32, u64>>,
}

impl WaitLoops {
    pub(crate) fn new() -> WaitLoops {
        let mode = Mode::from_env();
        WaitLoops {
            mode,
            on: false,
            ran: 0,
            neg: crate::waitloop::neg_from_env(),
            epoch: 0,
            code_epoch: 0,
            proofs: 0,
            probe: None,
            spare: None,
            resync: 0,
            last: 0,
            census: (mode == Mode::Census).then(Box::default),
            stats: WlStats::default(),
            miss: std::env::var_os("EMU_XY_STATS").map(|_| Default::default()),
        }
    }

    /// Whether a witness is in progress, or the steps after a failed one (the dispatcher's one
    /// test per iteration).
    #[inline]
    pub(super) fn active(&self) -> bool {
        self.probe.is_some() || self.resync > 0 || self.census.is_some()
    }
}

impl Translator {
    /// The fast-forward's mode (`EMU_XY_WAITLOOPS` by default). Not state: no guest-visible
    /// effect, which the tests of `tests/wait_loops.rs` check against the interpreter.
    pub fn set_wait_loops(&mut self, mode: Mode) {
        self.wl.mode = mode;
        self.wl.census = (mode == Mode::Census).then(Box::default);
        self.wl_drop_proofs();
    }

    /// The negative control from code (`EMU_XY_WAITLOOPS_NEG=steady`): a trip whose only fault
    /// is a store that changed memory counts as steady. For the tests that show it is caught.
    pub fn set_wait_loops_neg(&mut self, on: bool) {
        self.wl.neg = on;
        self.wl_drop_proofs();
    }

    /// The fast-forward's counters.
    pub fn wait_loop_stats(&self) -> WlStats {
        self.wl.stats
    }

    /// Forget every proof (a mode change; the trap set changes bump the epoch instead).
    fn wl_drop_proofs(&mut self) {
        self.wl.epoch = self.wl.epoch.wrapping_add(1);
    }

    /// Whether this run may fast-forward: not with a timing model (cycles are not
    /// instructions), a memory hook (every access is reported), the flat test memory, the
    /// machine's stepping slot armed, or the data cache modelled (a skipped trip's accesses and
    /// cache instructions would not reach it).
    #[inline]
    pub(super) fn wl_enabled(&self) -> bool {
        self.wl.mode != Mode::Off
            && !self.interp.dc_on
            && !self.interp.flat
            && self.interp.timing.is_none()
            && self.interp.hooks.mem.is_none()
            && self.interp.slot_traps(TrapSlot::Step).is_empty()
    }

    /// [`Translator::wl_probe`], and the step it asks for.
    #[cold]
    #[inline(never)]
    pub(super) fn wl_probe_go(
        &mut self,
        bus: &mut dyn Bus,
        pc: u32,
        took: bool,
        n: &mut u64,
        soft: u64,
    ) -> Go {
        let r = self.wl_probe(bus, pc, took, n, soft);
        self.wl_go(r, bus, pc, n)
    }

    /// A dispatch of block `id` at `pc` with room for a skip, at a run's first dispatch or
    /// with proofs held: the back-off counted down on a first dispatch, then [`wl_block`].
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn wl_dispatch(
        &mut self,
        bus: &mut dyn Bus,
        id: u32,
        pc: u32,
        sup: bool,
        n: &mut u64,
        soft: u64,
    ) -> Go {
        // A run's first dispatch, or the first after a trap service (`Translator::serve_trap`),
        // where a fresh run would have begun.
        let first = *n == self.seg0;
        let Some(d) = self.blocks[id as usize].as_mut() else {
            return Go::On;
        };
        let mut try_first = false;
        if first {
            if d.wl_wait > 0 {
                d.wl_wait -= 1;
            } else {
                try_first = true;
            }
        }
        if !try_first && d.wl_proof.is_none() {
            return Go::On;
        }
        let r = self.wl_block(bus, id, pc, sup, n, soft, try_first);
        self.wl_go(r, bus, pc, n)
    }

    /// [`Wl`] as the dispatcher's next move, running the step it asks for.
    fn wl_go(&mut self, r: Wl, bus: &mut dyn Bus, pc: u32, n: &mut u64) -> Go {
        match r {
            Wl::Normal => Go::On,
            Wl::Skipped => Go::Again { stepped: false },
            Wl::Step => match self.wl_step(bus, pc, n) {
                Some(exit) => Go::Return(exit),
                None => Go::Again { stepped: true },
            },
        }
    }

    /// A dispatch at `pc` while a witness is in progress (or in the census, every dispatch).
    /// `took`: the dispatcher took an event just now.
    fn wl_probe(&mut self, bus: &mut dyn Bus, pc: u32, took: bool, n: &mut u64, soft: u64) -> Wl {
        if self.wl.resync > 0 {
            return self.wl_resync(bus, pc, took);
        }
        if let Some(p) = self.wl.probe.as_mut() {
            let m = (self.interp.regs.imask, self.interp.regs.ipend);
            if !p.masks.contains(&m) {
                p.masks.push(m);
            }
        }
        if let Some(p) = self.wl.probe.as_ref() {
            let steps = self.interp.insns - p.i0;
            if took {
                self.wl_abandon(bus, C_EVENT);
            } else if pc == p.anchor && steps > 0 {
                let r = self.wl_judge(bus, n, soft);
                if self.wl.census.is_none() {
                    return r;
                }
            } else if steps >= L_MAX {
                self.wl_abandon(bus, C_LONG);
            } else if let Some(f) = self.wl_fatal() {
                self.wl_abandon(bus, f);
            } else {
                return Wl::Step;
            }
            // This very dispatch is where the abandoned witness stopped.
            if self.wl.resync > 0 && self.wl.census.is_none() {
                return self.wl_resync(bus, pc, took);
            }
        }
        if self.wl.census.is_some() {
            let sup = self.interp.supervisor();
            self.wl_start(bus, pc, sup);
            return Wl::Step;
        }
        Wl::Normal
    }

    /// A failed witness stopped wherever its cause arose, `pc`; a block made there would be an
    /// extra entry into the middle of code (one a pre-translation pass never keys, and, through
    /// the dynamic table, one that could push a hot block out of it). Step on the interpreter,
    /// for at most `RESYNC` instructions, to where a run starts a block anyway: an event, a
    /// block the translator has, or the instruction after one that ends a block (by
    /// [`plan::terminates`], a known loop bottom, or a trap at the next one: as
    /// `block::discover` cuts).
    fn wl_resync(&mut self, bus: &mut dyn Bus, pc: u32, took: bool) -> Wl {
        let sup = self.interp.supervisor();
        let last = self.wl.last;
        let at_start = took
            || self.lookup(pc, sup, false).is_some()
            || self.known_bottoms.contains(&last)
            || self.interp.trapped(pc)
            || match self.interp.fetch_decode(bus, last) {
                Ok(i) => {
                    i.slots().iter().any(plan::terminates)
                        || last.wrapping_add(u32::from(i.len)) != pc
                }
                Err(_) => true,
            };
        if at_start {
            self.wl.resync = 0;
            return Wl::Normal;
        }
        self.wl.resync -= 1;
        self.wl.stats.wasted += 1;
        Wl::Step
    }

    /// A dispatch of block `id` at `pc`: skip on a proof that still holds, or start a witness at
    /// the first dispatch of a run (with back-off).
    #[allow(clippy::too_many_arguments)]
    fn wl_block(
        &mut self,
        bus: &mut dyn Bus,
        id: u32,
        pc: u32,
        sup: bool,
        n: &mut u64,
        soft: u64,
        first: bool,
    ) -> Wl {
        let Some(b) = self.blocks[id as usize].as_mut() else {
            return Wl::Normal;
        };
        if let Some(mut p) = b.wl_proof.take() {
            self.wl.proofs -= 1;
            let k = trips(soft, *n, p.len);
            let mut skipped = false;
            // A check costs about as much as executing a few dozen instructions: only for a
            // skip of at least `MIN_ROOM`.
            if k * p.len >= MIN_ROOM {
                self.wl.stats.checks += 1;
                if self.wl_valid(bus, &mut p) {
                    self.wl.stats.reuses += 1;
                    self.wl_write_back(&p);
                    self.wl_skip(bus, &p, k, n, false);
                    skipped = true;
                }
            }
            if let Some(b) = self.blocks[id as usize].as_mut() {
                b.wl_proof = Some(p);
                self.wl.proofs += 1;
            }
            if skipped {
                return Wl::Skipped;
            }
        }
        if !first || self.wl.probe.is_some() {
            return Wl::Normal;
        }
        let Some(b) = self.blocks[id as usize].as_mut() else {
            return Wl::Normal;
        };
        // (The back-off was counted down by the dispatcher.)
        let room = MIN_ROOM.max(ROOM_TRIPS * u64::from(b.wl_hint));
        if soft.saturating_sub(*n) < room {
            // Too short a turn for this loop: look again a few turns later.
            b.wl_wait = SHORT_WAIT;
            return Wl::Normal;
        }
        // The failed witnesses' instructions stay under 1/`WASTE` of the executed ones, past a
        // first allowance; over it, the block waits as after a failure.
        if self.wl.stats.wasted > self.wl.ran / WASTE + WASTE_FREE {
            b.wl_wait = 1 << (b.wl_fails + FIRST_WAIT);
            return Wl::Normal;
        }
        self.wl_start(bus, pc, sup);
        Wl::Step
    }

    /// A cause already noted that makes the witness's trip unprovable (outside the census,
    /// which classifies whole trips): the witness stops at once.
    #[inline]
    fn wl_fatal(&self) -> Option<u32> {
        if self.wl.census.is_some() {
            return None;
        }
        let f = self.interp.wit.as_deref()?.flags & C_FATAL;
        (f != 0).then(|| 1 << f.trailing_zeros())
    }

    /// Begin a witness at `pc`.
    fn wl_start(&mut self, bus: &mut dyn Bus, pc: u32, sup: bool) {
        self.wl.stats.witnesses += 1;
        let mut rec = self.wl.spare.take().unwrap_or_default();
        rec.clear();
        self.interp.wit = Some(rec);
        let mut key = Key::default();
        self.interp.wl_key(&mut key);
        let bus_ok = bus.steady_begin();
        self.wl.probe = Some(Box::new(Probe {
            anchor: pc,
            sup,
            i0: self.interp.insns,
            cyc0: self.interp.regs.cycles64(),
            key,
            bus: bus_ok,
            masks: vec![(self.interp.regs.imask, self.interp.regs.ipend)],
        }));
    }

    /// One instruction of a witness on the interpreter, as the dispatcher's budget-tail step
    /// does, with the stores checked against translated code as the interpreted tier's native
    /// instructions are (`run_tier0`). `Some` ends the run.
    fn wl_step(&mut self, bus: &mut dyn Bus, pc: u32, n: &mut u64) -> Option<(u64, Exit)> {
        self.stats.interp_steps += 1;
        self.wl.stats.witness_insns += 1;
        self.wl.last = pc;
        if let Some(c) = self.wl.census.as_deref_mut() {
            c.insns += 1;
        }
        self.interp.tick();
        self.interp.progress = *n;
        self.interp.probe_store = None;
        self.interp.checked_stores = true;
        let r = self.interp.step(bus, pc);
        self.interp.checked_stores = false;
        let out = self.finish_step(r, n);
        if let Some((lo, hi)) = self.interp.probe_store.take() {
            self.code_written(lo, hi.wrapping_sub(lo));
        }
        out
    }

    /// The witness is back at its anchor after `n - n0` instructions: judge the trip, and skip
    /// what fits when it is steady.
    fn wl_judge(&mut self, bus: &mut dyn Bus, n: &mut u64, soft: u64) -> Wl {
        let Some(p) = self.wl.probe.take() else {
            return Wl::Normal;
        };
        let mut rec = self.interp.wit.take().unwrap_or_default();
        let stable = if p.bus { bus.steady_end() } else { None };
        let len = self.interp.insns - p.i0;
        let mut flags = rec.flags;
        // Every MMR read went through the bus's record and none of them (nor anything else
        // that reached the bus) could act or read differently.
        if stable != Some(rec.bus_reads) && (rec.bus_reads > 0 || p.bus || flags & C_NOWIN != 0) {
            flags |= C_MMR_UNSTABLE;
        }
        // A trip the census followed across a run's end read its MMRs around device events.
        if flags & (C_CUT | C_ROM) != 0 && rec.bus_reads > 0 {
            flags |= C_MMR_UNSTABLE;
        }
        // No lasting effect on what the trip reads: every byte it reads before writing holds,
        // after its last store, the value it read (the bytes it writes first may change: the
        // trip does not depend on them, and a later skip makes its stores there again).
        let bytes = rec.bytes();
        if let Some(changed) = bytes.changed {
            flags |= C_STORE;
            rec.first_store = Some(changed);
        }
        let dc = self.interp.regs.cycles64().wrapping_sub(p.cyc0);
        if dc != 0 && dc != len {
            flags |= C_CYCLES;
        }
        if !self.interp.wl_key_eq(&p.key, 0) {
            flags |= C_KEY;
        }
        if self.wl.neg && flags & !C_NOWIN == C_STORE {
            flags &= C_NOWIN;
        }
        let steady = flags & !C_NOWIN == 0;
        let k = if steady { trips(soft, *n, len) } else { 0 };
        let anchor = p.anchor;
        let mut out = Wl::Normal;
        if self.wl.census.is_some() {
            let key = if flags & C_KEY != 0 {
                key_diff(&p.key, &self.interp)
            } else {
                String::new()
            };
            if let Some(c) = self.wl.census.as_deref_mut() {
                c.trip(
                    anchor,
                    rec.span(),
                    len,
                    flags,
                    &rec.addrs,
                    k,
                    (rec.first_store, key),
                );
            }
        } else {
            let bid = self.lookup(anchor, p.sup, false);
            if steady {
                self.wl.stats.steady += 1;
                let gen = self.interp.ram.gen();
                let proof = Proof::new(&rec, &bytes, gen, p.masks, len, dc, p.key, self.wl.epoch);
                if k > 0 {
                    self.wl_skip(bus, &proof, k, n, true);
                    out = Wl::Skipped;
                }
                let keep = Proof::reusable(&rec) && self.wl_readable(&proof);
                if let Some(b) = bid.and_then(|b| self.blocks[b as usize].as_mut()) {
                    b.wl_fails = 0;
                    b.wl_wait = 0;
                    b.wl_hint = len.min(u64::from(u16::MAX)) as u16;
                    if keep {
                        if b.wl_proof.is_none() {
                            self.wl.proofs += 1;
                        }
                        b.wl_proof = Some(Box::new(proof));
                    }
                }
            } else {
                self.wl_failed(flags & !C_NOWIN, len);
                self.wl_backoff(anchor, p.sup, len);
            }
        }
        self.wl.spare = Some(rec);
        out
    }

    /// The witness ends without returning to its anchor (`cause`).
    fn wl_abandon(&mut self, bus: &mut dyn Bus, cause: u32) {
        let Some(p) = self.wl.probe.take() else {
            return;
        };
        if p.bus {
            bus.steady_end();
        }
        if let Some(rec) = self.interp.wit.take() {
            self.wl.spare = Some(rec);
        }
        if let Some(c) = self.wl.census.as_deref_mut() {
            c.unfinished(self.interp.insns - p.i0, cause);
        } else {
            self.wl_failed(cause, self.interp.insns - p.i0);
            self.wl_backoff(p.anchor, p.sup, 0);
            if cause != C_EVENT {
                self.wl.resync = RESYNC;
            }
        }
    }

    /// The run returned: a witness still open is cut (by a trap: `C_ROM`). The census's probe
    /// goes on in the next run, marked as having crossed.
    #[cold]
    #[inline(never)]
    pub(super) fn wl_end_run(&mut self, bus: &mut dyn Bus, r: &(u64, Exit)) {
        self.wl.resync = 0;
        if self.wl.probe.is_some() {
            let cause = if matches!(r.1, Exit::Breakpoint(_)) {
                C_ROM
            } else {
                C_CUT
            };
            if self.wl.census.is_some() {
                if let Some(w) = self.interp.wit.as_deref_mut() {
                    w.flags |= cause;
                }
            } else {
                self.wl_abandon(bus, cause);
            }
        }
        if let Some(c) = self.wl.census.as_deref_mut() {
            c.end_run();
        }
    }

    /// A failed witness of `len` instructions, by its first cause.
    fn wl_failed(&mut self, flags: u32, len: u64) {
        self.wl.stats.wasted += len;
        let k = (flags.trailing_zeros() as usize).min(9);
        self.wl.stats.fails[k] += 1;
    }

    /// A failed witness at `anchor`: wait twice as many first dispatches as last time.
    fn wl_backoff(&mut self, anchor: u32, sup: bool, len: u64) {
        let Some(b) = self
            .lookup(anchor, sup, false)
            .and_then(|b| self.blocks[b as usize].as_mut())
        else {
            return;
        };
        b.wl_fails = (b.wl_fails + 1).min(MAX_FAILS);
        b.wl_wait = 1 << (b.wl_fails + FIRST_WAIT);
        if len > 0 {
            b.wl_hint = len.min(u64::from(u16::MAX)) as u16;
        }
    }

    /// Skip `k` trips of `proof`: the run's count, the instruction count and `CYCLES` advance
    /// as `k` executions would have advanced them, and the hooks see each trip's events again
    /// (`bus`: the bus's record of the witness is the one to replay, which holds only right
    /// after the witness; a proof checked again has no bus reads).
    fn wl_skip(&mut self, bus: &mut dyn Bus, proof: &Proof, k: u64, n: &mut u64, bus_rec: bool) {
        let adv = k * proof.len;
        *n += adv;
        self.interp.insns += adv;
        // The skipped trips' stores, for the written-page statistic (it may have been turned on
        // since the witness): the same ranges every trip stores to.
        if self.interp.tracks_writes() {
            for &(a, e) in &proof.stored {
                self.interp.note_written(a, e);
            }
        }
        if proof.dc != 0 {
            let c = self
                .interp
                .regs
                .cycles64()
                .wrapping_add(k.wrapping_mul(proof.dc));
            self.interp.regs.set_cycles64(c);
        }
        let batch = proof.entries.as_deref().filter(|e| !e.is_empty());
        if let (Some(pcs), Some(h)) = (batch, self.interp.hooks.func_entry_repeat.as_mut()) {
            h(pcs, k);
        } else if !proof.events.is_empty() {
            for _ in 0..k {
                for ev in &proof.events {
                    match *ev {
                        crate::waitloop::Ev::Bus { first, count } => {
                            if bus_rec {
                                bus.steady_replay(first, count);
                            }
                        }
                        crate::waitloop::Ev::Core { addr, width, value } => {
                            self.interp.mmr_hook(MmrEvent::Read { addr, width, value });
                        }
                        crate::waitloop::Ev::Entry(t) => {
                            if let Some(h) = self.interp.hooks.func_entry.as_mut() {
                                h(t);
                            }
                        }
                    }
                }
            }
        }
        self.wl.stats.skips += 1;
        self.wl.stats.trips += k;
        self.wl.stats.insns += adv;
    }

    /// Whether a proof made in an earlier dispatch still holds now: the same traps, the core in
    /// the key's state, no yield the trip's MMR access would honour, every location the trip
    /// touched holding the value it held then, every instruction it fetched unchanged, and the
    /// core-served registers it read reading the same.
    fn wl_valid(&mut self, bus: &mut dyn Bus, proof: &mut Proof) -> bool {
        let why = if proof.epoch != self.wl.epoch || proof.gen != self.interp.ram.gen() {
            0
        } else if !self.interp.wl_key_eq(&proof.key, proof.free) {
            1
        } else if proof.mmr && bus.yield_requested()
            || proof.masks.iter().any(|&(m, p)| {
                let nest = self.interp.self_nests();
                crate::interp::cec::Cec::pending_nest(self.interp.regs.ilat, m, p, nest).is_some()
            })
        {
            2
        } else if let Some((a, _)) = proof
            .mem
            .iter()
            .find(|(a, run)| !bytes_eq(&mut self.interp.ram, *a, run))
        {
            if let Some(m) = self.wl.miss.as_mut() {
                *m.entry(*a).or_default() += 1;
            }
            3
        } else if proof.code_epoch != Some(self.wl.code_epoch) && !self.wl_code_ok(proof) {
            4
        } else if !proof.events.iter().all(|e| match *e {
            crate::waitloop::Ev::Core { addr, value, .. } => {
                u64::from(self.interp.core_mmr_read(addr)) == value
            }
            crate::waitloop::Ev::Bus { .. } => false,
            crate::waitloop::Ev::Entry(_) => true,
        }) {
            5
        } else {
            return true;
        };
        self.wl.stats.check_fails[why] += 1;
        false
    }

    /// The stores of a trip skipped on a proof checked again: every byte the trip writes before
    /// it reads it gets the value its last store leaves, as executing the trip would leave it;
    /// through the RAM windows the witness's stores went through (the same generation), and
    /// past the store barrier, as a translated store is.
    fn wl_write_back(&mut self, proof: &Proof) {
        for (a, run) in &proof.wmem {
            if bytes_eq(&mut self.interp.ram, *a, run) {
                continue;
            }
            for (i, &b) in run.iter().enumerate() {
                let ok = self
                    .interp
                    .ram
                    .write(a.wrapping_add(i as u32), Width::B1, u64::from(b));
                debug_assert!(ok, "a window of the witness's generation");
            }
            self.code_written(*a, run.len() as u32);
        }
    }

    /// Whether every instruction the proof fetched is in the RAM windows with the same bytes.
    fn wl_readable(&mut self, proof: &Proof) -> bool {
        let ram = &mut self.interp.ram;
        proof.code.iter().all(|(a, run)| bytes_eq(ram, *a, run))
    }

    /// The proof's code checked byte by byte; when it holds and every run of it lies in live
    /// translated blocks, the proof notes the translations' epoch: until a translation is
    /// dropped, those bytes cannot have changed (any change drops the block covering it first),
    /// so later checks skip the comparison.
    fn wl_code_ok(&mut self, proof: &mut Proof) -> bool {
        if !self.wl_readable(proof) {
            return false;
        }
        proof.code_epoch = proof
            .code
            .iter()
            .all(|(a, run)| self.wl_covered(*a, run.len() as u32))
            .then_some(self.wl.code_epoch);
        true
    }

    /// Whether every byte of `[start, start + len)` lies in some live block.
    fn wl_covered(&self, start: u32, len: u32) -> bool {
        let mut at = start;
        let end = start.wrapping_add(len);
        while at < end {
            let Some(pb) = self.pages.get(&Self::page_of(at)) else {
                return false;
            };
            let next = pb
                .ids
                .iter()
                .filter_map(|&id| self.blocks[id as usize].as_ref())
                .filter(|b| b.start <= at && at < b.end)
                .map(|b| b.end)
                .max();
            match next {
                Some(e) => at = e,
                None => return false,
            }
        }
        true
    }
}

/// The registers in which the core now differs from `key` (the census's table).
fn key_diff(key: &Key, interp: &crate::interp::Interp) -> String {
    let mut now = Key::default();
    interp.wl_key(&mut now);
    let (a, b) = (&key.regs, &now.regs);
    let mut out: Vec<String> = Vec::new();
    let mut arr = |name: &str, x: &[u32], y: &[u32]| {
        for (k, (p, q)) in x.iter().zip(y).enumerate() {
            if p != q {
                out.push(format!("{name}{k}"));
            }
        }
    };
    arr("r", &a.r, &b.r);
    arr("p", &a.p, &b.p);
    arr("i", &a.i, &b.i);
    arr("m", &a.m, &b.m);
    arr("l", &a.l, &b.l);
    arr("b", &a.b, &b.b);
    arr("lc", &a.lc, &b.lc);
    arr("lt", &a.lt, &b.lt);
    arr("lb", &a.lb, &b.lb);
    let one = [
        ("sp", a.sp, b.sp),
        ("fp", a.fp, b.fp),
        ("usp", a.usp, b.usp),
        ("astat", a.astat, b.astat),
        ("rets", a.rets, b.rets),
        ("reti", a.reti, b.reti),
        ("retx", a.retx, b.retx),
        ("seqstat", a.seqstat, b.seqstat),
        ("syscfg", a.syscfg, b.syscfg),
        ("ipend", a.ipend, b.ipend),
        ("ilat", a.ilat, b.ilat),
        ("imask", a.imask, b.imask),
    ];
    for (name, x, y) in one {
        if x != y {
            out.push(name.into());
        }
    }
    if a.a0 != b.a0 || a.a1 != b.a1 {
        out.push("acc".into());
    }
    if key.ssp != now.ssp || key.on_usp != now.on_usp {
        out.push("ssp".into());
    }
    if key.idle != now.idle || key.exc_pending != now.exc_pending {
        out.push("cec".into());
    }
    if key.excl != now.excl || key.emudat != now.emudat || key.mmu != now.mmu {
        out.push("other".into());
    }
    out.join(",")
}

/// Whether the RAM windows hold `run` at `addr` (`None` from a window counts as a difference).
fn bytes_eq(ram: &mut crate::interp::ram::RamView, addr: u32, run: &[u8]) -> bool {
    let mut k = 0usize;
    while k < run.len() {
        let a = addr.wrapping_add(k as u32);
        let (w, n) = if run.len() - k >= 8 {
            (Width::B8, 8)
        } else if run.len() - k >= 4 {
            (Width::B4, 4)
        } else {
            (Width::B1, 1)
        };
        let mut want = [0u8; 8];
        want[..n].copy_from_slice(&run[k..k + n]);
        if ram.read(a, w) != Some(u64::from_le_bytes(want)) {
            return false;
        }
        k += n;
    }
    true
}
