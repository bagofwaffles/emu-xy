//! Exact wait-loop fast-forward (`docs/wait-loops.md`): the types the interpreter's
//! witness record and the translator's dispatcher share.
//!
//! A *trip* is the execution from an instruction boundary (the *anchor*, a block start the
//! dispatcher is at) back to the same pc. A trip is *steady* when it leaves the core as it
//! found it ([`Key`]: every register but the cycle counter, and the core's internal state),
//! took no event, wrote no MMR, wrote only values the locations already held, read the cycle
//! counter not at all, and every MMR read it made through the bus was stable (the bus's
//! record, `bus::steady`). The next trip then starts from the same state, reads the same
//! memory and the same device values and does the same, and so on until something outside the
//! core changes, which inside one `Cpu::run` cannot happen: the translator skips whole trips
//! there, accounting what they would have done.
//!
//! This module holds the record of one trip ([`Recorder`]), the state key ([`Key`]), what a
//! steady trip proves ([`Proof`]), the mode switches and the census (`EMU_XY_WAITLOOPS=census`)
//! that measures how much of a run lies in such trips and why the rest is not provable.

use std::collections::HashMap;

use cpu_api::{MmrEvent, Regs, Width};

use crate::decode::{Insn, Reg};

/// The longest trip the witness follows, instructions (from the census, `docs/wait-loops.md`).
pub(crate) const L_MAX: u64 = 512;

/// A trip's failure causes (bits of [`Recorder::flags`] and the judge's verdict), in the order
/// the census reports the first one.
pub(crate) const C_EVENT: u32 = 1 << 0;
/// The run ended at a trap (a ROM-model service call, a breakpoint) inside the trip.
pub(crate) const C_ROM: u32 = 1 << 1;
pub(crate) const C_MMR_WRITE: u32 = 1 << 2;
/// The trip changed a byte it reads (its last store there left another value than the trip
/// read first): the next trip would read something else.
pub(crate) const C_STORE: u32 = 1 << 3;
/// `CYCLES` or `CYCLES2` read or written, or the counter did not advance by the trip's length.
pub(crate) const C_CYCLES: u32 = 1 << 4;
/// An MMR read the bus could not show stable (or a bus that keeps no record).
pub(crate) const C_MMR_UNSTABLE: u32 = 1 << 5;
/// A model line on the core's MMR hook (`rti`, `raise n`).
pub(crate) const C_LINE: u32 = 1 << 6;
/// The state key differs after the trip.
pub(crate) const C_KEY: u32 = 1 << 7;
/// The causes a witness can stop at as soon as they happen: the trip is already unprovable.
pub(crate) const C_FATAL: u32 = C_MMR_WRITE | C_CYCLES | C_LINE | C_PRICED;

/// No return to the anchor within [`L_MAX`] instructions.
pub(crate) const C_LONG: u32 = 1 << 8;
/// The run ended inside the trip (its budget, a yield, `IDLE`).
pub(crate) const C_CUT: u32 = 1 << 9;
/// A RAM access outside the RAM windows: the trip is steady but cannot be re-checked (or its
/// stores re-made) in a later run (not a failure).
pub(crate) const C_NOWIN: u32 = 1 << 10;
/// Under timing (`docs/wait-loops.md`, "Under timing"): an access the timing model priced by
/// its own state (an MMR, the exact pricing) or an exception's entry, whose cost a later trip
/// need not repeat.
pub(crate) const C_PRICED: u32 = 1 << 11;
/// Under timing: the trip left a slot of the recent-line table holding another line than it
/// found there (the next trip would find other hits and misses, so another price).
pub(crate) const C_MISS: u32 = 1 << 12;
/// Under timing: a block of the trip that would not run in a tier charging CYCLES as the run's
/// count (not compiled in the pinned tier, its estimates not the table's, an entry the pinned
/// tier would decline).
pub(crate) const C_TIER: u32 = 1 << 13;

/// The census's names for the causes, by bit (bit 10, `C_NOWIN`, is no failure).
pub(crate) const CAUSES: [&str; 14] = [
    "event",
    "rom",
    "mmr-write",
    "store",
    "cycles",
    "mmr-unstable",
    "line",
    "key",
    "long",
    "cut",
    "nowin",
    "priced",
    "line-table",
    "tier",
];

/// What the fast-forward does (`EMU_XY_WAITLOOPS`: unset or `on` = [`Mode::Skip`], `off`,
/// `census`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Nothing: every instruction executes.
    Off,
    /// Witness and skip.
    Skip,
    /// Diagnostics: every instruction runs on the interpreter, every trip is witnessed and
    /// classified, nothing is skipped; the table goes to stderr when the core is dropped.
    Census,
}

impl Mode {
    pub(crate) fn from_env() -> Mode {
        match std::env::var("EMU_XY_WAITLOOPS").as_deref() {
            Ok("off") | Ok("0") => Mode::Off,
            Ok("census") => Mode::Census,
            _ => Mode::Skip,
        }
    }
}

/// The negative control (`EMU_XY_WAITLOOPS_NEG=steady`): a trip whose only fault is a store that
/// changed memory (`C_STORE`) is declared steady. Never set in a real run; a test shows it changes
/// a result.
pub(crate) fn neg_from_env() -> bool {
    std::env::var("EMU_XY_WAITLOOPS_NEG").is_ok_and(|v| v == "steady")
}

/// The core state a steady trip leaves as it found it (`Interp::wl_key`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Key {
    /// Every register, `CYCLES`, `CYCLES2` and `ILAT` zeroed.
    pub(crate) regs: Regs,
    pub(crate) ssp: u32,
    pub(crate) on_usp: bool,
    pub(crate) idle: bool,
    pub(crate) stopped: bool,
    pub(crate) exc_pending: bool,
    pub(crate) emudat: u32,
    pub(crate) excl: Option<u32>,
    /// The CPLB registers' change epoch (`Mmu::memo_epoch`).
    pub(crate) mmu: u64,
}

/// An observable event of a trip, replayed once per skipped trip in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ev {
    /// Reads `first..first + count` of the bus's record (`Bus::steady_replay`).
    Bus { first: u32, count: u32 },
    /// A core-served MMR read (CEC, CPLB registers), for the core's MMR hook.
    Core { addr: u32, width: Width, value: u64 },
    /// A `CALL` reported to the `func_entry` hook.
    Entry(u32),
}

/// The witness's record of one trip (in `Interp::wit` while the trip runs).
#[derive(Debug, Default)]
pub(crate) struct Recorder {
    /// Data loads and stores in order: (pc, address, width, the value loaded or stored, a
    /// store).
    pub(crate) mem: Vec<(u32, u32, Width, u64, bool)>,
    /// Fetched instructions: (pc, length, the parcels as `fetch_decode` assembles them).
    pub(crate) code: Vec<(u32, u8, u64)>,
    pub(crate) events: Vec<Ev>,
    /// Bus MMR reads so far (the index of the next in the bus's record).
    pub(crate) bus_reads: u32,
    /// Their addresses, first few distinct (the census's table).
    pub(crate) addrs: Vec<u32>,
    /// Failure causes noted so far (`C_*`).
    pub(crate) flags: u32,
    /// An MMR access of any kind (after which the dispatcher asks `Bus::yield_requested`).
    pub(crate) mmr: bool,
    /// The registers the trip's instructions name as read or written (`Insn::reads`,
    /// `writes`, which hold the implicit ones too).
    pub(crate) regs: crate::decode::ResSet,
    /// A store that left its location changed: (pc, address, byte before the trip, byte
    /// after) (the census's table).
    pub(crate) first_store: Option<(u32, u32, u64, u64)>,
    /// Under timing: the slots of the recent-line table the trip's estimates looked up, each
    /// with the line it held at the trip's first look.
    pub(crate) lines: Vec<(u32, u32)>,
}

impl Recorder {
    pub(crate) fn clear(&mut self) {
        self.mem.clear();
        self.code.clear();
        self.events.clear();
        self.bus_reads = 0;
        self.addrs.clear();
        self.flags = 0;
        self.mmr = false;
        self.first_store = None;
        self.regs = crate::decode::ResSet::EMPTY;
        self.lines.clear();
    }

    /// Under timing: an access the recent-line table priced, through `slot`, which held
    /// `before`.
    #[cold]
    #[inline(never)]
    pub(crate) fn line(&mut self, slot: u32, before: u32) {
        if !self.lines.iter().any(|&(s, _)| s == slot) {
            self.lines.push((slot, before));
        }
    }

    /// The instruction about to execute: `CYCLES` is the one register the key leaves out, so a
    /// trip that reads or writes it is not provable here (`docs/wait-loops.md`).
    #[cold]
    #[inline(never)]
    pub(crate) fn insn(&mut self, insn: &Insn) {
        let c = |s: &crate::decode::ResSet| s.contains(Reg::Cycles) || s.contains(Reg::Cycles2);
        if c(&insn.reads) || c(&insn.writes) {
            self.flags |= C_CYCLES;
        }
        self.regs = self.regs.union(insn.reads).union(insn.writes);
    }

    /// A RAM load (`win`: served by a RAM window, so it can be re-read later).
    #[cold]
    #[inline(never)]
    pub(crate) fn load(&mut self, addr: u32, width: Width, value: u64, win: bool) {
        if !win {
            self.flags |= C_NOWIN;
        }
        self.mem.push((0, addr, width, value, false));
    }

    /// A RAM store (`win`: into a RAM window, so a later run can make it again).
    #[cold]
    #[inline(never)]
    pub(crate) fn store(&mut self, pc: u32, addr: u32, width: Width, value: u64, win: bool) {
        if !win {
            self.flags |= C_NOWIN;
        }
        self.mem.push((pc, addr, width, value, true));
    }

    /// The trip's memory, byte by byte: the bytes it reads before it writes them, with the value
    /// it read (`read`), and the bytes it writes before it reads them, with the value its last
    /// store left (`written`), each by address; and a byte it reads that its last store there
    /// changed, if any: (the store's pc, the address, the byte read, the byte stored).
    pub(crate) fn bytes(&self) -> Bytes {
        // (address, sequence, byte, store, pc) for every byte of every access.
        let mut v: Vec<(u32, usize, u8, bool, u32)> = Vec::with_capacity(self.mem.len() * 4);
        for (k, &(pc, addr, width, value, store)) in self.mem.iter().enumerate() {
            for i in 0..u32::from(width.bytes()) {
                v.push((addr.wrapping_add(i), k, (value >> (8 * i)) as u8, store, pc));
            }
        }
        v.sort_unstable_by_key(|e| (e.0, e.1));
        let mut out = Bytes::default();
        let mut i = 0;
        while i < v.len() {
            let a = v[i].0;
            let mut j = i;
            while j < v.len() && v[j].0 == a {
                j += 1;
            }
            let first = v[i];
            let last_store = v[i..j].iter().rev().find(|e| e.3);
            if first.3 {
                out.written.push((a, last_store.map_or(first.2, |e| e.2)));
            } else {
                out.read.push((a, first.2));
                if let Some(st) = last_store {
                    if st.2 != first.2 && out.changed.is_none() {
                        out.changed = Some((st.4, a, u64::from(first.2), u64::from(st.2)));
                    }
                }
            }
            i = j;
        }
        out
    }

    /// An MMR read through the bus (the bus records it).
    #[cold]
    #[inline(never)]
    pub(crate) fn bus_read(&mut self, addr: u32) {
        if self.addrs.len() < 4 && !self.addrs.contains(&addr) {
            self.addrs.push(addr);
        }
        let i = self.bus_reads;
        self.bus_reads += 1;
        if let Some(Ev::Bus { first, count }) = self.events.last_mut() {
            if *first + *count == i {
                *count += 1;
                return;
            }
        }
        self.events.push(Ev::Bus { first: i, count: 1 });
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn mmr_write(&mut self) {
        self.mmr = true;
        self.flags |= C_MMR_WRITE;
    }

    /// An event on the core's MMR hook: a core-served read is replayed, a write or a model
    /// line makes the trip unprovable.
    #[cold]
    #[inline(never)]
    pub(crate) fn core_event(&mut self, ev: &MmrEvent<'_>) {
        match *ev {
            MmrEvent::Read { addr, width, value } => {
                self.mmr = true;
                self.events.push(Ev::Core { addr, width, value });
            }
            MmrEvent::Write { .. } => self.flags |= C_MMR_WRITE,
            MmrEvent::Line(_) => self.flags |= C_LINE,
        }
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn entry(&mut self, target: u32) {
        self.events.push(Ev::Entry(target));
    }

    /// A fetched instruction.
    #[cold]
    #[inline(never)]
    pub(crate) fn fetch(&mut self, pc: u32, len: u8, raw: u64) {
        self.code.push((pc, len, raw));
    }

    /// The lowest and highest pc fetched (the census's name for the loop).
    pub(crate) fn span(&self) -> (u32, u32) {
        let lo = self.code.iter().map(|c| c.0).min().unwrap_or(0);
        let hi = self.code.iter().map(|c| c.0).max().unwrap_or(0);
        (lo, hi)
    }
}

/// A trip's memory ([`Recorder::bytes`]).
#[derive(Debug, Default)]
pub(crate) struct Bytes {
    pub(crate) read: Vec<(u32, u8)>,
    pub(crate) written: Vec<(u32, u8)>,
    pub(crate) changed: Option<(u32, u32, u64, u64)>,
}

/// Consecutive bytes as runs: (first address, bytes).
fn runs(bytes: &[(u32, u8)]) -> Vec<(u32, Vec<u8>)> {
    let mut out: Vec<(u32, Vec<u8>)> = Vec::new();
    for &(a, b) in bytes {
        match out.last_mut() {
            Some((s, run)) if s.wrapping_add(run.len() as u32) == a => run.push(b),
            _ => out.push((a, vec![b])),
        }
    }
    out
}

/// What a steady trip proves, kept at its anchor's block for later runs when it can be checked
/// again ([`Proof::reusable`]).
#[derive(Debug)]
pub(crate) struct Proof {
    /// Instructions per trip.
    pub(crate) len: u64,
    /// `CYCLES` advance per trip (the length, or 0 with the counter off).
    pub(crate) dc: u64,
    pub(crate) key: Key,
    /// The bytes the trip reads before it writes them, with the value they held when it began
    /// (and hold again at its end), in runs of consecutive addresses: checked again before a
    /// later skip.
    pub(crate) mem: Vec<(u32, Vec<u8>)>,
    /// The bytes it writes before it reads them, with the value its last store leaves: what a
    /// later skip writes (whatever they held, the trip does not read it).
    pub(crate) wmem: Vec<(u32, Vec<u8>)>,
    /// Every byte range the trip stored to, whether or not the byte changed: what a skipped trip
    /// reports to the written-page statistic (`Interp::note_written`), as its stores would.
    pub(crate) stored: Vec<(u32, u32)>,
    /// The RAM windows' generation at the witness (`RamView::gen`): the same windows serve
    /// the checks and the writes later.
    pub(crate) gen: u64,
    /// The bytes of every instruction the trip fetched, in runs of consecutive addresses.
    pub(crate) code: Vec<(u32, Vec<u8>)>,
    /// The translator's code epoch at the last byte check that found the code unchanged and
    /// covered by live blocks (`translate/wait.rs`, `wl_code_ok`); `None`: check the bytes.
    pub(crate) code_epoch: Option<u64>,
    pub(crate) events: Vec<Ev>,
    /// When every event is a function entry: their targets, for `Hooks::func_entry_repeat`.
    pub(crate) entries: Option<Vec<u32>>,
    /// The (IMASK, IPEND) pairs at the trip's instruction boundaries, where the core looks for
    /// a pending event: with `ILAT` as it is when the proof is checked again, none may find one.
    pub(crate) masks: Vec<(u32, u32)>,
    /// The trip made an MMR access (a run that must yield after one would end inside it).
    pub(crate) mmr: bool,
    /// The translator's trap epoch at the witness.
    pub(crate) epoch: u64,
    /// Under timing: sixteenths of a cycle per trip (the run's count and its tick carry
    /// advance by `ticks` a trip), the slots of the recent-line table the trip looks up with
    /// the lines they hold at its start and again at its end (so every trip finds the same
    /// hits and misses), and the translator's code epoch at the witness (while it holds, every
    /// block of the trip is still the pinned one the witness checked). `ticks` 0: untimed.
    pub(crate) ticks: u64,
    pub(crate) lines: Vec<(u32, u32)>,
    pub(crate) tier_epoch: u64,
    /// The event return registers no instruction of the trip reads or writes ([`ret_free`]):
    /// left out of the key when the proof is checked again, since an interrupt taken between
    /// two runs rewrites RETI without touching anything the trip depends on.
    pub(crate) free: u8,
}

/// The event return registers (RETI, RETX, RETN, RETE as bits 0 to 3) that no instruction of
/// a trip names in its read or write set. They change only when an event is taken or an
/// instruction names them (a return from an event, a move, a push or pop), so a trip that
/// names none of them neither depends on them nor changes them.
pub(crate) fn ret_free(regs: crate::decode::ResSet) -> u8 {
    [Reg::Reti, Reg::Retx, Reg::Retn, Reg::Rete]
        .iter()
        .enumerate()
        .filter(|(_, r)| !regs.contains(**r))
        .fold(0, |m, (k, _)| m | 1 << k)
}

impl Proof {
    /// From a steady trip's record.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        rec: &Recorder,
        bytes: &Bytes,
        gen: u64,
        masks: Vec<(u32, u32)>,
        len: u64,
        dc: u64,
        key: Key,
        epoch: u64,
    ) -> Proof {
        let mut parcels = rec.code.clone();
        parcels.sort_by_key(|e| e.0);
        parcels.dedup();
        let mut code: Vec<(u32, Vec<u8>)> = Vec::new();
        for &(pc, len, raw) in &parcels {
            let bytes = &raw.to_le_bytes()[..usize::from(len)];
            match code.last_mut() {
                Some((s, run)) if s.wrapping_add(run.len() as u32) == pc => {
                    run.extend_from_slice(bytes)
                }
                // An instruction overlapping the previous one (code reached at two offsets):
                // kept as its own run.
                _ => code.push((pc, bytes.to_vec())),
            }
        }
        Proof {
            len,
            dc,
            key,
            code_epoch: None,
            mem: runs(&bytes.read),
            wmem: runs(&bytes.written),
            stored: {
                let mut v: Vec<(u32, u32)> = rec
                    .mem
                    .iter()
                    .filter(|e| e.4)
                    .map(|e| (e.1, e.1.wrapping_add(u32::from(e.2.bytes()))))
                    .collect();
                v.sort_unstable();
                v.dedup();
                v
            },
            gen,
            code,
            events: rec.events.clone(),
            entries: rec
                .events
                .iter()
                .map(|e| match *e {
                    Ev::Entry(pc) => Some(pc),
                    _ => None,
                })
                .collect(),
            masks,
            free: ret_free(rec.regs),
            mmr: rec.mmr,
            epoch,
            ticks: 0,
            lines: rec.lines.clone(),
            tier_epoch: 0,
        }
    }

    /// Whether the proof can be checked again in a later run: no bus MMR read (whose stability
    /// the bus showed for the witness's run only) and every access inside a RAM window.
    pub(crate) fn reusable(rec: &Recorder) -> bool {
        rec.bus_reads == 0 && rec.flags & C_NOWIN == 0
    }
}

/// Counters (diagnostics; with `EMU_XY_STATS` on the `waitloops:` line).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WlStats {
    /// Witness trips started, and those that ended steady.
    pub witnesses: u64,
    pub steady: u64,
    /// Proofs checked again at a later dispatch, and those that held.
    pub checks: u64,
    pub reuses: u64,
    /// Skips, trips and instructions skipped.
    pub skips: u64,
    pub trips: u64,
    pub insns: u64,
    /// Instructions run in witnesses, and in witnesses that failed.
    pub witness_insns: u64,
    pub wasted: u64,
    /// Failed witnesses by first cause (`CAUSES`).
    pub fails: [u64; 14],
    /// Proof checks that failed: the trap epoch, the key, a yield, memory, code, a
    /// core-served register, under timing the tier or a line the table no longer holds.
    pub check_fails: [u64; 7],
}

/// The witness in progress (one per core).
#[derive(Debug)]
pub(crate) struct Probe {
    pub(crate) anchor: u32,
    pub(crate) sup: bool,
    /// The core's instruction count (`Interp::insns`) at the anchor, and `CYCLES` there.
    pub(crate) i0: u64,
    pub(crate) cyc0: u64,
    /// Under timing: the run's count and the translator's tick carry at the anchor.
    pub(crate) n0: u64,
    pub(crate) carry0: u64,
    pub(crate) key: Key,
    /// The bus keeps a steady record (`Bus::steady_begin`).
    pub(crate) bus: bool,
    /// The (IMASK, IPEND) pairs at the trip's instruction boundaries so far.
    pub(crate) masks: Vec<(u32, u32)>,
}

/// One loop of the census: trips by outcome.
#[derive(Clone, Debug, Default)]
pub(crate) struct LoopStat {
    pub(crate) hi: u32,
    pub(crate) trips: u64,
    pub(crate) insns: u64,
    /// Instructions in steady trips inside one run, and those the in-turn skip would skip.
    pub(crate) steady: u64,
    pub(crate) skippable: u64,
    /// Instructions in trips steady but for crossing a run's end (`cut`) or a ROM service.
    pub(crate) cross: u64,
    /// Instructions by first cause (`CAUSES`), over the trips that were neither.
    pub(crate) cause: [u64; 10],
    pub(crate) flags: u32,
    /// Instructions in steady trips that read MMRs through the bus (provable only in the
    /// witness's run).
    pub(crate) bus: u64,
    /// MMR addresses the trips read through the bus (first few).
    pub(crate) addrs: Vec<u32>,
    /// The last trip's first changing store, and the registers its key changed.
    pub(crate) store: Option<(u32, u32, u64, u64)>,
    pub(crate) key: String,
}

/// The census (`EMU_XY_WAITLOOPS=census`), per core. Every instruction runs on the
/// interpreter inside some probe: a probe starts at the pc where the last one ended, follows the
/// instructions across run ends (noting that it crossed one, or a ROM service) and is judged when
/// the pc is back at its anchor; one that takes an event or runs [`L_MAX`] instructions without
/// returning is abandoned and its instructions counted under that cause.
#[derive(Debug, Default)]
pub(crate) struct Census {
    /// Instructions stepped.
    pub(crate) insns: u64,
    /// Instructions in trips steady inside one run, and the trips.
    pub(crate) steady: u64,
    pub(crate) steady_trips: u64,
    /// Of those, the instructions whose proof could be checked again in a later run (no bus MMR
    /// read, every access in a RAM window).
    pub(crate) reusable: u64,
    /// Instructions an in-turn skip would have skipped: the trips after each steady trip that
    /// the skip's count allows, each confirmed steady when it ran.
    pub(crate) skippable: u64,
    /// Trips the skip would have skipped that did not come out steady (must stay 0).
    pub(crate) violations: u64,
    /// Instructions in trips steady but for crossing a run's end, and but for a ROM service.
    pub(crate) cross_cut: u64,
    pub(crate) cross_rom: u64,
    /// Instructions by first cause, over the trips that were none of the above, and over the
    /// probes abandoned (`long`, `event`).
    pub(crate) cause: [u64; 10],
    /// Instructions in trips whose only fault was `CYCLES` (and the key it changed), crossing
    /// allowed: the pot of a closed form for counter delay loops.
    pub(crate) cycles_only: u64,
    /// Instructions in trips that read or wrote `CYCLES`, whatever else they did.
    pub(crate) cycles_any: u64,
    /// Steady trips by length: <= 16, 32, 64, 128, 256, 512.
    pub(crate) lens: [u64; 6],
    pub(crate) loops: HashMap<(u32, u64), LoopStat>,
    /// The anchor of the last steady trip and the trips the skip would still skip after it.
    pub(crate) expect: Option<(u32, u64)>,
    /// Runs.
    pub(crate) runs: u64,
}

impl Census {
    /// A judged trip: `flags` 0 is steady inside one run; `k` the trips the skip would skip
    /// after it; `why` its first changing store and the registers its key changed.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn trip(
        &mut self,
        anchor: u32,
        span: (u32, u32),
        len: u64,
        flags: u32,
        addrs: &[u32],
        k: u64,
        why: (Option<(u32, u32, u64, u64)>, String),
    ) {
        let bus = !addrs.is_empty();
        let l = self.loops.entry((span.0, len)).or_default();
        for a in addrs {
            if l.addrs.len() < 4 && !l.addrs.contains(a) {
                l.addrs.push(*a);
            }
        }
        l.hi = span.1;
        if why.0.is_some() {
            l.store = why.0;
        }
        if !why.1.is_empty() {
            l.key = why.1;
        }
        l.trips += 1;
        l.insns += len;
        l.flags |= flags & !C_NOWIN;
        let faults = flags & !(C_NOWIN | C_CUT | C_ROM);
        let steady = flags & !C_NOWIN == 0;
        if steady {
            l.steady += len;
            if bus {
                l.bus += len;
            }
            self.steady += len;
            self.steady_trips += 1;
            if !bus && flags & C_NOWIN == 0 {
                self.reusable += len;
            }
            let b = (len.max(16).next_power_of_two().trailing_zeros() - 4).min(5) as usize;
            self.lens[b] += 1;
        } else if faults == 0 {
            l.cross += len;
            if flags & C_ROM != 0 {
                self.cross_rom += len;
            } else {
                self.cross_cut += len;
            }
        } else {
            let first = (faults.trailing_zeros() as usize).min(9);
            l.cause[first] += len;
            self.cause[first] += len;
        }
        if faults & !(C_CYCLES | C_KEY) == 0 && faults & C_CYCLES != 0 {
            self.cycles_only += len;
        }
        if faults & C_CYCLES != 0 {
            self.cycles_any += len;
        }
        // The skip's claim: after a steady trip, the next `k` trips are steady too.
        match self.expect {
            Some((a, left)) if a == anchor && steady => {
                self.skippable += len;
                l.skippable += len;
                self.expect = (left > 1).then_some((a, left - 1));
            }
            Some(_) => {
                self.violations += 1;
                self.expect = None;
            }
            None => {
                if steady && k > 0 {
                    self.expect = Some((anchor, k));
                }
            }
        }
    }

    /// A probe abandoned (`C_LONG`, `C_EVENT`) after `insns` instructions.
    pub(crate) fn unfinished(&mut self, insns: u64, cause: u32) {
        if self.expect.take().is_some() {
            self.violations += 1;
        }
        self.cause[(cause.trailing_zeros() as usize).min(9)] += insns;
    }

    /// The end of a run: the trips the skip would have skipped all ran in it.
    pub(crate) fn end_run(&mut self) {
        self.runs += 1;
        if self.expect.take().is_some() {
            self.violations += 1;
        }
    }

    /// The table, to stderr (addresses appear: diagnostics only, never for committed files).
    pub(crate) fn print(&self, total: u64) {
        let pct = |x: u64| 100.0 * x as f64 / self.insns.max(1) as f64;
        let causes: Vec<String> = CAUSES
            .iter()
            .zip(self.cause.iter())
            .filter(|e| *e.1 > 0)
            .map(|(c, n)| format!("{c} {n} ({:.1}%)", pct(*n)))
            .collect();
        eprintln!(
            "waitloops census: {} instructions stepped of {total}, {} runs; steady in-run {} \
             ({:.1}%) in {} trips, reusable across runs {} ({:.1}%); in-turn skippable {} \
             ({:.1}%); violations {}; steady but for a run end {} ({:.1}%), for a ROM call {} \
             ({:.1}%); cycles-only {} ({:.1}%), any cycles {} ({:.1}%); steady trip lengths \
             <=16/32/64/128/256/512 \
             {:?}; other by cause: {}",
            self.insns,
            self.runs,
            self.steady,
            pct(self.steady),
            self.steady_trips,
            self.reusable,
            pct(self.reusable),
            self.skippable,
            pct(self.skippable),
            self.violations,
            self.cross_cut,
            pct(self.cross_cut),
            self.cross_rom,
            pct(self.cross_rom),
            self.cycles_only,
            pct(self.cycles_only),
            self.cycles_any,
            pct(self.cycles_any),
            self.lens,
            causes.join(", ")
        );
        let mut v: Vec<_> = self.loops.iter().collect();
        v.sort_by_key(|e| std::cmp::Reverse(e.1.insns));
        for ((lo, len), l) in v.iter().take(25) {
            let fl: Vec<&str> = CAUSES
                .iter()
                .enumerate()
                .filter(|(k, _)| l.flags & (1 << k) != 0)
                .map(|(_, c)| *c)
                .collect();
            let by: Vec<String> = CAUSES
                .iter()
                .zip(l.cause.iter())
                .filter(|e| *e.1 > 0)
                .map(|(c, n)| format!("{c}={n}"))
                .collect();
            eprintln!(
                "waitloop {lo:#010x}..{:#010x} len {len} trips {} insns {} ({:.2}%) steady {} \
                 (bus {}) skippable {} ({:.2}%) cross {} ({:.2}%) flags [{}] by cause [{}] mmr \
                 {:x?} store {:x?} key [{}]",
                l.hi,
                l.trips,
                l.insns,
                pct(l.insns),
                l.steady,
                l.bus,
                l.skippable,
                pct(l.skippable),
                l.cross,
                pct(l.cross),
                fl.join(","),
                by.join(","),
                l.addrs,
                l.store,
                l.key
            );
        }
    }
}

/// Trips that fit before the soft budget with at least one instruction to spare, so that a run
/// that skips them still reaches every point where it could end by executing (the turn-end
/// rule needs `n >= soft`; `docs/wait-loops.md`).
#[inline]
pub(crate) fn trips(soft: u64, n: u64, len: u64) -> u64 {
    if len == 0 || soft <= n {
        return 0;
    }
    (soft - n - 1) / len
}

/// Under timing: trips of `ticks` sixteenths of a cycle each that fit before the soft budget,
/// the run's count at `n` and the tick carry at `carry`, with at least one cycle to spare: after
/// them the count is `n + (carry + k * ticks) / 16 < soft`.
#[inline]
pub(crate) fn trips_timed(soft: u64, n: u64, carry: u64, ticks: u64) -> u64 {
    if ticks == 0 || soft <= n {
        return 0;
    }
    (16 * (soft - n - 1) + 15 - carry) / ticks
}
