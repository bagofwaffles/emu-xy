//! The accurate interpreter tier (`docs/interpreter.md`): executes the decoder's [`Insn`]s one at a
//! time with the PRM's architectural semantics, implementing [`cpu_api::Cpu`].
//!
//! Structure (see `docs/interpreter.md`):
//! - this module: the core state ([`Interp`]), the run loop (fetch, decode through a cache keyed
//!   on the fetched bytes, execute, hardware loops, event delivery), memory access with the core
//!   MMRs served from the core's own state, exceptions, the `Cpu` trait, snapshots;
//! - [`exec`]: the per-instruction semantics, dispatched on the decoded `Op` and syntax;
//! - [`alu`], [`mac`], [`shift`], [`video`], [`dag`]: the arithmetic the instructions share;
//! - [`cec`]: the event controller; [`cplb`]: memory-control and CPLB registers.
//!
//! Sources: the PRM, revision 1.0. Chapter 4 for the sequencer (branches pp. 4-6 to 4-26,
//! hardware loops pp. 4-27 to 4-31, events and interrupts pp. 4-32 to 4-46, exceptions pp. 4-47
//! to 4-53), chapter 3 for modes and the reset state (Table 3-5), chapter 7 for memory and the
//! MMR rules (p. 7-30), chapter 8 for every instruction. Nothing here is derived from the
//! GNU simulator or QEMU.
//!
//! Timing: selectable ([`TimingMode`]). In the default `OnePerInstruction` mode every
//! instruction costs one cycle, a `Budget`'s cycle field counts instructions, and
//! `CYCLES2:CYCLES` advances one per instruction while `SYSCFG.CCEN` is set, plus whatever
//! `advance_idle` adds. In `Model` mode the timing model ([`crate::timing`]) prices each
//! instruction: its pre-execution cost is added to `CYCLES` before the instruction executes and
//! its post-execution cost after, and `run` counts and returns model cycles
//! (`docs/timing_model.md`, "Integration").

pub mod alu;
pub mod cec;
pub mod cplb;
pub mod dag;
pub(crate) mod exec;
#[cfg(feature = "oracle")]
pub mod fixture;
pub mod mac;
pub(crate) mod ram;
pub mod shift;
pub mod video;
mod written;

use std::any::Any;
use std::io::{Read, Write};

use cpu_api::snap::{invalid, SnapRead, SnapWrite};
use cpu_api::{
    AccessKind, Budget, Bus, Cpu, ExcCause, Exception, Exit, HaltReason, Hooks, Ivg, MemAccess,
    MmrEvent, Regs, StepAction, StepController, StepInfo, StepKind, TrapSlot, Traps, WatchHit,
    Watches, Width,
};

use crate::decode::{decode, parcel_len, DecodeError, Flow, Insn, Reg};
pub use crate::timing::TimingMode;
use crate::timing::{Outcome, TimingModel};
use cec::{Cec, RetReg, DISABLE};
use cplb::Mmu;

/// What an instruction did to the control flow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ctl {
    /// Fall through (subject to the hardware loops).
    Fall,
    /// Branch to this address (a taken jump, call, return, `LSETUPZ` skip).
    Branch(u32),
    /// `IDLE`.
    Idle,
    /// The core halts.
    Halt(HaltReason),
}

/// The strict behaviours (`docs/interpreter.md`, "Strict behaviours"; the board's `[strict]`
/// table): self-nesting follows [`cec::Cec::pending_nest`] and [`cec::rti_nest`].
pub use cpu_api::Strict;

/// A decoded instruction remembered with the bytes it came from.
#[derive(Clone, Copy)]
struct Cached {
    pc: u32,
    raw: u64,
    insn: Insn,
}

const CACHE_SIZE: usize = 4096;

/// The start of the core MMR block and the end of the system MMR block (PRM p. 7-30).
const MMR_START: u32 = 0x1fc0_0000;
const MMR_END: u32 = 0x3000_0000;
/// The branch predictor's configuration register, BP_CFG (PRM p. 4-17), kept by the bus.
#[cfg(feature = "timing-fetch")]
const BP_CFG: u32 = 0x1fc0_a000;

/// The interpreter.
pub struct Interp {
    pub(crate) regs: Regs,
    pub(crate) cec: Cec,
    pub(crate) mmu: Mmu,
    /// The supervisor stack pointer while the core is at task level (SP then aliases USP).
    ssp: u32,
    on_usp: bool,
    pub(crate) idle: bool,
    /// The core's last view of the bus interrupt lines.
    lines: u16,
    pub(crate) stopped: Option<Exit>,
    /// For the translator's interpreted tier (`Translator::run_tier0`), which clears and reads
    /// them around each instruction: a data access went to MMR space, and the RAM range the
    /// instruction's stores covered. Not state.
    pub(crate) probe_mmr: bool,
    pub(crate) probe_store: Option<(u32, u32)>,
    /// An MMR access since the run loop last asked [`Bus::yield_requested`]. Not
    /// state.
    pub(crate) mmr_seen: bool,
    /// The pc and width of the last data access through `load` or `store_as`, for the
    /// translator's TLB-fill attribution under `EMU_XY_STATS` (diagnostics). Not
    /// state.
    pub(crate) last_mem: (u32, u8),
    /// The last instruction `step_insn` ran (or the helpers' accesses since the translator
    /// cleared it) is a stop point of the turn-end rule (`Budget::overrun`): it
    /// terminates a block statically (`plan::terminates`), took a hardware loop-back or made an
    /// MMR access. Not state.
    pub(crate) turn_end: bool,
    /// RAM stores go through `Bus::write_checked`: the caller checks them against translated
    /// code (the interpreted tier's native instructions). Not state.
    pub(crate) checked_stores: bool,
    /// The run's progress for device time (`Bus::elapse`): `progress` is what the run has
    /// completed before the instruction in hand (cycles in `Model` timing, instructions
    /// otherwise), `reported` what the bus has been told so far. Not state.
    pub(crate) progress: u64,
    pub(crate) reported: u64,
    /// The bus's RAM windows, for the run in progress only (`ram.rs`). Not state.
    pub(crate) ram: ram::RamView,
    /// The exception registered but not yet delivered (its RETX is already set).
    exc_pending: bool,
    pub(crate) emudat: u32,
    /// The exclusive monitor: the address of the last exclusive load, if still armed.
    excl: Option<u32>,
    pub(crate) hooks: Hooks,
    /// The execution traps per slot (`TrapSlot::index`) and their cached union envelope,
    /// `[trap_lo, trap_lo + trap_len)` (`trap_len` 0 when nothing traps); `trap_one` when the
    /// union is a single range, which the envelope then is; `trap_free` per slot, whether it
    /// holds nothing (asked at every dispatch of the translator).
    traps: [Traps; 3],
    /// The trapped address that the next instruction there may run at ([`Interp::pass_trap`]).
    pass: Option<u32>,
    trap_free: [bool; 3],
    trap_lo: u32,
    trap_len: u32,
    trap_one: bool,
    cache: Vec<Option<Cached>>,
    /// Instructions executed since reset (not architectural).
    pub(crate) insns: u64,
    /// The last exception registered (diagnostics; not architectural state).
    pub(crate) last_exc: Option<Exception>,
    /// How many were registered (diagnostics).
    raised: u32,
    /// Flat-memory mode for the oracle fixtures (`docs/fixtures.md`, `oracle::cpu`): every
    /// address is plain memory (no core MMR serving, no CPLB or mode checks), no event is
    /// delivered, an exception ends the step as a fault, `IDLE` and `EMUEXCPT` complete as
    /// no-ops.
    pub(crate) flat: bool,
    /// The strict behaviours turned on ([`Strict`]).
    pub(crate) strict: Strict,
    /// The timing model; `None` is `TimingMode::OnePerInstruction`.
    pub(crate) timing: Option<Box<TimingModel>>,
    /// [`Interp::keep_timing_model`]: installed on a restore whose snapshot has no model.
    /// Configuration, not state: not in the snapshot.
    sticky_timing: Option<crate::timing::TimingConfig>,
    /// The timed translator prices instructions from its blocks' static costs
    /// (`translate::Timed`): `step_insn` leaves the model's per-instruction pricing out.
    pub(crate) static_timing: bool,
    /// The bus models the data cache's contents (`Bus::dcache_on`): every data access outside L1
    /// and every cache instruction is reported to it. Read at the start of each run.
    pub(crate) dc_on: bool,
    /// With `static_timing`: the core's cycles before the current run (the model's clock for
    /// [`TimingModel::access`] is this plus `progress`), and the access costs priced since the
    /// translator last took them (`translate::timed`).
    pub(crate) timed_base: u64,
    pub(crate) timed_extra: u64,
    /// The estimates priced since (sixteenths of a cycle; `translate::timed`).
    pub(crate) timed_ticks: u64,
    /// The next accesses the timed translator's pinned code priced before it handed their
    /// instruction to the interpreter (`pin::PI_PRICED`): [`Interp::price_access`] charges
    /// nothing for them.
    pub(crate) timed_priced: u32,
    /// The static cost of the instruction in progress not yet in `progress` (the translator's
    /// helpers run with `progress` before the instruction): the model prices accesses at the
    /// end of the instruction's issue, as `TimingModel::post` does.
    pub(crate) timed_own: u64,
    /// Model cycles charged to the instruction in progress.
    last_cost: u64,
    /// The board's step controller (`Cpu::set_step_controller`, "Step control" in
    /// `docs/interpreter.md`). Configuration, like the hooks: not in snapshots.
    step_ctl: Option<Box<dyn StepController>>,
    /// How the core arrived at the next instruction, for the step controller.
    step_kind: StepKind,
    /// The last instruction wrote `CYCLES2:CYCLES` (reported to the step controller once).
    wrote_cycles: Option<u64>,
    /// The wait-loop witness's record (`crate::waitloop`, `docs/wait-loops.md`): while the
    /// translator runs a witness trip, every data access, fetch, hook event and `CYCLES` use is
    /// noted here. Not state.
    pub(crate) wit: Option<Box<crate::waitloop::Recorder>>,
    /// The written-page statistic (`written.rs`), when turned on. Not state.
    written: Option<Box<written::Written>>,
    /// The data watchpoints (`Cpu::set_watches`), `None` when there are none; the first watched
    /// access not yet taken; and whether the instruction in hand made one (the run stops after
    /// it). Configuration and bookkeeping, not state.
    watch: Option<Box<Watches>>,
    watch_hit: Option<WatchHit>,
    watch_stop: bool,
}

impl Default for Interp {
    fn default() -> Self {
        Interp::new()
    }
}

impl Interp {
    /// Whether an instruction at `pc` traps (`Exit::Breakpoint` before it executes). The one
    /// place every tier asks: the interpreter before each instruction, the translator's
    /// discovery cut, its entry check and its chain refusal (`docs/gdb.md`).
    /// What is behind it (an envelope over the union of the slots' traps) is private.
    #[inline]
    pub(crate) fn trapped(&self, pc: u32) -> bool {
        // One compare rejects everything outside the envelope (the common case, at every
        // dispatch of the translator); inside it a single range is decided already.
        pc.wrapping_sub(self.trap_lo) < self.trap_len && (self.trap_one || self.trapped_in(pc))
    }

    #[inline(never)]
    fn trapped_in(&self, pc: u32) -> bool {
        self.traps.iter().any(|t| t.contains(pc))
    }

    /// Run the instruction at `pc` once although it traps, when the core comes to it.
    pub(crate) fn pass_trap(&mut self, pc: u32) {
        self.pass = Some(pc);
    }

    /// Replace `slot`'s traps and recompute the envelope; the ranges and addresses added.
    pub(crate) fn replace_traps(&mut self, slot: TrapSlot, traps: Traps) -> Vec<(u32, u32)> {
        let added = traps.added_since(&self.traps[slot.index()]);
        self.traps[slot.index()] = traps;
        self.trap_free = self.traps.each_ref().map(Traps::is_empty);
        let envs: Vec<(u32, u32)> = self.traps.iter().filter_map(Traps::envelope).collect();
        let lo = envs.iter().map(|e| e.0).min();
        let hi = envs.iter().map(|e| e.1).max();
        (self.trap_lo, self.trap_len) = match (lo, hi) {
            (Some(lo), Some(hi)) => (lo, hi - lo),
            _ => (0, 0),
        };
        let shapes: usize = self
            .traps
            .iter()
            .map(|t| t.addrs.len() + t.ranges.iter().filter(|r| r.1 > r.0).count())
            .sum();
        self.trap_one = shapes == 1 && self.traps.iter().all(|t| t.addrs.is_empty());
        added
    }

    /// Whether `slot` holds no trap (`slot_traps(slot).is_empty()`, kept with the traps).
    #[inline]
    pub(crate) fn slot_free(&self, slot: TrapSlot) -> bool {
        self.trap_free[slot.index()]
    }

    /// `slot`'s traps.
    pub(crate) fn slot_traps(&self, slot: TrapSlot) -> &Traps {
        &self.traps[slot.index()]
    }

    /// A core in its reset state at address 0.
    pub fn new() -> Interp {
        Interp {
            regs: Regs::reset(0),
            cec: Cec::default(),
            mmu: Mmu::default(),
            ssp: 0,
            on_usp: false,
            idle: false,
            lines: 0,
            stopped: None,
            probe_mmr: false,
            probe_store: None,
            mmr_seen: false,
            last_mem: (0, 0),
            turn_end: false,
            checked_stores: false,
            progress: 0,
            reported: 0,
            ram: ram::RamView::default(),
            exc_pending: false,
            emudat: 0,
            excl: None,
            hooks: Hooks::none(),
            traps: [Traps::EMPTY, Traps::EMPTY, Traps::EMPTY],
            pass: None,
            trap_free: [true; 3],
            trap_lo: 0,
            trap_len: 0,
            trap_one: false,
            cache: vec![None; CACHE_SIZE],
            insns: 0,
            last_exc: None,
            raised: 0,
            flat: false,
            strict: Strict::default(),
            timing: None,
            sticky_timing: None,
            static_timing: false,
            dc_on: false,
            timed_base: 0,
            timed_extra: 0,
            timed_ticks: 0,
            timed_priced: 0,
            timed_own: 0,
            last_cost: 0,
            step_ctl: None,
            step_kind: StepKind::Other,
            wrote_cycles: None,
            wit: None,
            written: None,
            watch: None,
            watch_hit: None,
            watch_stop: false,
        }
    }

    /// Run on after a halt or a fault: the core forgets that it stopped, and an exception that
    /// was registered but not delivered.
    pub fn clear_stop(&mut self) {
        self.stopped = None;
        self.exc_pending = false;
        self.regs.ilat &= !(1 << cec::LEVEL_EVX);
    }

    /// How many exceptions the core has registered.
    pub fn exceptions(&self) -> u32 {
        self.raised
    }

    /// Where [`Self::exceptions`] is, for a bus that ends a run of turns after one.
    pub fn exceptions_word(&self) -> *const u32 {
        &raw const self.raised
    }

    /// Leave IDLE without an event.
    pub fn wake(&mut self) {
        self.idle = false;
    }

    /// The core register at `addr` that this core serves itself (events, masks, CPLBs), read and
    /// written as by an instruction; `None`, `false`: the bus has it.
    pub fn core_register(&self, addr: u32) -> Option<u32> {
        self.served(addr).then(|| self.core_mmr_read(addr))
    }

    pub fn set_core_register(&mut self, addr: u32, value: u32) -> bool {
        let here = self.served(addr);
        if here {
            self.core_mmr_write(addr, value);
        }
        here
    }

    /// Where the pc of the last data access is kept: a bus looks here for who is asking.
    pub fn access_pc(&self) -> *const u32 {
        std::ptr::addr_of!(self.last_mem.0)
    }

    /// Select how cycles are counted. `Model` installs a timing model with the default
    /// configuration (or keeps the one installed); `OnePerInstruction` removes it.
    pub fn set_timing_mode(&mut self, mode: TimingMode) {
        match mode {
            TimingMode::OnePerInstruction => self.timing = None,
            TimingMode::Model => {
                if self.timing.is_none() {
                    self.timing = Some(Box::default());
                }
            }
        }
    }

    /// Install a configured timing model (`TimingMode::Model`).
    pub fn set_timing_model(&mut self, mut model: TimingModel) {
        model.drop_line_map();
        self.timing = Some(Box::new(model));
    }

    /// Install a timing model of `cfg` now and again after every restore of a snapshot taken
    /// without one (`OnePerInstruction`): a run that boots on another tier and measures from its
    /// snapshot. A snapshot that holds a model still restores that model.
    pub fn keep_timing_model(&mut self, cfg: crate::timing::TimingConfig) {
        self.timing = Some(Box::new(TimingModel::new(cfg.clone())));
        self.sticky_timing = Some(cfg);
    }

    pub fn timing_mode(&self) -> TimingMode {
        if self.timing.is_some() {
            TimingMode::Model
        } else {
            TimingMode::OnePerInstruction
        }
    }

    /// The timing model, in `Model` mode.
    pub fn timing(&self) -> Option<&TimingModel> {
        self.timing.as_deref()
    }

    pub fn timing_mut(&mut self) -> Option<&mut TimingModel> {
        self.timing.as_deref_mut()
    }

    /// Charge model cycles to the instruction in progress (and to `CYCLES` while it counts).
    fn charge(&mut self, c: u64) {
        self.last_cost += c;
        if self.regs.cycle_counter_enabled() && !self.flat && self.step_ctl.is_none() {
            let v = self.regs.cycles64().wrapping_add(c);
            self.regs.set_cycles64(v);
        }
    }

    /// Switch the flat-memory mode on or off (see the `flat` field). Not architectural state;
    /// kept across `reset`, not in snapshots.
    pub fn set_flat_memory(&mut self, flat: bool) {
        self.flat = flat;
    }

    /// The strict behaviours turned on (`Cpu::set_strict`).
    pub fn strict(&self) -> Strict {
        self.strict
    }

    /// Whether an interrupt may be taken at the level being serviced now: self-nesting is
    /// modelled and SYSCFG.SNEN is set.
    pub(crate) fn self_nests(&self) -> bool {
        self.strict.self_nest && self.regs.syscfg & 0x4 != 0
    }

    /// The event to take next ([`Cec::pending_nest`]).
    pub(crate) fn pending_event(&self) -> Option<u8> {
        Cec::pending_nest(
            self.regs.ilat,
            self.regs.imask,
            self.regs.ipend,
            self.self_nests(),
        )
    }

    /// The last exception the core registered, for diagnostics.
    pub fn last_exception(&self) -> Option<Exception> {
        self.last_exc
    }

    /// Data watchpoints are set (`Cpu::set_watches`).
    pub(crate) fn watching(&self) -> bool {
        self.watch.is_some()
    }

    /// A step controller is installed.
    pub(crate) fn has_step_controller(&self) -> bool {
        self.step_ctl.is_some()
    }

    /// True while a zero-trip skip is in progress: the LSB of LT0 or LT1 is set (PRM p. 8-132;
    /// only an `LSETUPZ`/`LSETUPLEZ` skip under a step controller sets it here, or a guest
    /// write of an odd value).
    pub(crate) fn zero_skip_pending(&self) -> bool {
        (self.regs.lt[0] | self.regs.lt[1]) & 1 != 0
    }

    /// The end of a zero-trip skip (PRM p. 8-132): at the bottom of a loop unit whose LT has
    /// its LSB set, the bottom instruction (`len` bytes) is not executed, the mark is cleared
    /// and the address after it is returned. `None` elsewhere, or when the bottom cannot be
    /// fetched (it then executes and raises its fault).
    pub(crate) fn zero_skip(&mut self, pc: u32, len: Option<u8>) -> Option<u32> {
        if !self.zero_skip_pending() {
            return None;
        }
        let unit = [1usize, 0]
            .into_iter()
            .find(|&u| self.regs.lt[u] & 1 != 0 && self.regs.lb[u] == pc)?;
        let len = len?;
        self.regs.lt[unit] &= !1;
        Some(pc.wrapping_add(u32::from(len)))
    }

    /// Instructions executed since reset.
    pub fn instructions(&self) -> u64 {
        self.insns
    }

    /// Whether the core is in the Idle state: it executed `IDLE` and has not yet taken the
    /// event that ends it (PRM, Operating Modes and States, "Idle State": the core stays idle
    /// until an interrupt "that requires servicing"; Program Sequencer: the vector is taken,
    /// then flow returns to after the `IDLE`). The core takes that event at the start of its
    /// next `run`, so this stays true after the machine has marked the core running because an
    /// interrupt is pending (`bus::Machine`'s wake at a quantum's end) until the core runs.
    /// Read-only: for the window's profile (`docs/frontend.md`, "The panel").
    pub fn waiting(&self) -> bool {
        self.idle
    }

    /// The event vector table and EVT_OVERRIDE.
    pub fn cec(&self) -> &Cec {
        &self.cec
    }

    /// Mutable access to the event vector table (tests and scenario setup).
    pub fn cec_mut(&mut self) -> &mut Cec {
        &mut self.cec
    }

    /// The memory-control and CPLB registers.
    pub fn mmu(&self) -> &Mmu {
        &self.mmu
    }

    pub fn mmu_mut(&mut self) -> &mut Mmu {
        self.mmu.flush_memo();
        &mut self.mmu
    }

    /// Whether the core is in supervisor mode: an event is active (any IPEND bit but 4), or
    /// `SYSCFG.SACC` grants supervisor access outside events (PRM Table 3-7).
    pub fn supervisor(&self) -> bool {
        self.flat || self.regs.ipend & !DISABLE & 0xffff != 0 || self.regs.syscfg & 0x40 != 0
    }

    /// Whether SP is the user stack pointer: at task level (no event active), in user and in
    /// supervisor mode (`SYSCFG.SACC`) alike (PRM p. 3-5: SP is the supervisor stack pointer
    /// "while an event is being serviced (IPEND is non-zero), and the User Stack Pointer when
    /// executing at task level"). The flat test mode never switches.
    fn task_level_stack(&self) -> bool {
        !self.flat && self.regs.ipend & !DISABLE & 0xffff == 0
    }

    /// Bring the SP/USP aliasing in line with the event level (see
    /// [`Interp::task_level_stack`]); the supervisor stack pointer is kept across task-level
    /// execution. Known gap: the `USP` alias read or written at task level in supervisor mode
    /// reaches the saved copy, not the live SP (the OS never does it).
    pub(crate) fn sync_mode(&mut self) {
        let usp = self.task_level_stack();
        if usp == self.on_usp {
            return;
        }
        if usp {
            self.ssp = self.regs.sp;
            self.regs.sp = self.regs.usp;
        } else {
            self.regs.usp = self.regs.sp;
            self.regs.sp = self.ssp;
        }
        self.on_usp = usp;
    }

    pub(crate) fn poll(&mut self, bus: &mut dyn Bus) {
        if let Some(lines) = bus.poll_irq() {
            self.take_lines(lines);
        }
    }

    fn take_lines(&mut self, lines: cpu_api::IrqLines) {
        let rose = lines.rose | (lines.level & !self.lines);
        let fell = self.lines & !lines.level;
        self.lines = lines.level;
        self.regs.ilat |= u32::from(rose);
        self.regs.ilat &= !u32::from(fell);
    }

    pub(crate) fn tick(&mut self) {
        self.insns += 1;
        if self.timing.is_none()
            && self.regs.cycle_counter_enabled()
            && !self.flat
            && self.step_ctl.is_none()
        {
            let c = self.regs.cycles64().wrapping_add(1);
            self.regs.set_cycles64(c);
        }
    }

    /// Replace the `insn` hook alone (`Hooks::insn`), keeping the others the owner installed
    /// (`Cpu::set_hooks` replaces them all): the window's instruction history. While one
    /// is set, a translating core runs in this interpreter's step loop (the same run).
    pub fn set_insn_hook(&mut self, hook: Option<cpu_api::PcHook>) {
        self.hooks.insn = hook;
    }

    pub(crate) fn block_hook(&mut self, pc: u32) {
        if let Some(h) = self.hooks.block.as_mut() {
            h(pc);
        }
    }

    fn mem_hook(&mut self, pc: u32, addr: u32, width: Width, value: u64, kind: AccessKind) {
        if let Some(h) = self.hooks.mem.as_mut() {
            h(&MemAccess {
                pc,
                addr,
                width,
                value,
                kind,
            });
        }
    }

    pub(crate) fn mmr_hook(&mut self, ev: MmrEvent<'_>) {
        if let Some(w) = self.wit.as_deref_mut() {
            w.core_event(&ev);
        }
        if let Some(h) = self.hooks.mmr.as_mut() {
            h(&ev);
        }
    }

    /// Deliver `level`: clear ILAT, set IPEND (and IPEND[4] for an interrupt), save the return
    /// address, vector (PRM "Servicing Interrupts", p. 4-40).
    pub(crate) fn take_event(&mut self, level: u8) {
        let bit = 1u32 << level;
        self.regs.ilat &= !bit;
        // a same-level entry (self-nesting) marks RETI's bit 0 (`cec`, "Self-nesting")
        let nested = self.strict.self_nest && self.regs.ipend & bit != 0;
        self.regs.ipend |= bit;
        let pc = self.regs.pc;
        if nested && self.hooks.mmr.is_some() {
            // a diagnostic for a hook only: the level entered again and where it interrupted
            let line = format!("nested {level} at {pc:08x}");
            self.mmr_hook(MmrEvent::Line(&line));
        }
        match RetReg::for_level(level) {
            RetReg::Reti => {
                self.regs.reti = pc | u32::from(nested);
                self.regs.ipend |= DISABLE;
            }
            RetReg::Retx => {
                if !self.exc_pending {
                    self.regs.retx = pc;
                }
                self.exc_pending = false;
            }
            RetReg::Retn => self.regs.retn = pc,
            RetReg::Rete => self.regs.rete = pc,
            RetReg::None => {}
        }
        let target = self.cec.vector(level);
        self.regs.pc = target;
        self.cache_flush_excl();
        if level >= cec::LEVEL_IVHW && self.hooks.mmr.is_some() {
            // The reference boot emulator's model line for an accepted interrupt
            // (`interrupt 11 -> 11a01570`), formatted only for a hook.
            let line = format!("interrupt {level} -> {target:08x}");
            self.mmr_hook(MmrEvent::Line(&line));
        }
        self.block_hook(target);
    }

    fn cache_flush_excl(&mut self) {
        self.excl = None;
    }

    /// Register an exception (PRM "Exceptions", pp. 4-48 to 4-51): EXCAUSE into SEQSTAT, RETX
    /// the next instruction for a service exception (the PC has already advanced) or the
    /// excepting one for an error, then latch EVX for delivery. An exception while an
    /// exception, NMI, reset or emulation event is active is a double fault (EXCAUSE 0x25, RETX
    /// the faulting instruction, the core stalls). With no handler programmed in EVT3 the run
    /// ends with `Exit::Fault` and the exception stays registered but undelivered.
    pub(crate) fn raise_exception(&mut self, exc: Exception) -> Option<Exit> {
        self.last_exc = Some(exc);
        self.raised += 1;
        if self.regs.ipend & 0xf != 0 {
            self.regs.seqstat = (self.regs.seqstat & !0x3f) | 0x25;
            self.regs.retx = exc.pc;
            self.regs.pc = exc.pc;
            return Some(Exit::Halt(HaltReason::DoubleFault));
        }
        self.regs.seqstat = (self.regs.seqstat & !0x3f) | u32::from(exc.cause.code());
        self.regs.retx = if exc.cause.is_service() {
            self.regs.pc
        } else {
            exc.pc
        };
        if self.cec.vector(cec::LEVEL_EVX) == 0 {
            return Some(Exit::Fault(exc));
        }
        self.regs.ilat |= 1 << cec::LEVEL_EVX;
        self.exc_pending = true;
        None
    }

    fn fetch_fault(pc: u32, f: cpu_api::BusFault) -> Exception {
        Exception {
            cause: f.excause(true),
            pc,
            addr: Some(f.addr()),
        }
    }

    fn fetch_parcel(
        &mut self,
        bus: &mut dyn Bus,
        pc: u32,
        at: u32,
        width: Width,
    ) -> Result<u64, Exception> {
        let v = bus.fetch(at, width).map_err(|f| Self::fetch_fault(pc, f))?;
        self.mem_hook(pc, at, width, v, AccessKind::Fetch);
        Ok(v)
    }

    /// Fetch and decode the instruction at `pc`, through the cache.
    pub(crate) fn fetch_decode(&mut self, bus: &mut dyn Bus, pc: u32) -> Result<Insn, Exception> {
        if pc & 1 != 0 {
            return Err(Exception {
                cause: ExcCause::FetchMisaligned,
                pc,
                addr: Some(pc),
            });
        }
        let sup = self.supervisor();
        if !self.flat {
            if let Err(cause) = self.mmu.check_fetch(pc, sup) {
                return Err(Exception {
                    cause,
                    pc,
                    addr: Some(pc),
                });
            }
        }
        let hw0 = self.fetch_parcel(bus, pc, pc, Width::B2)?;
        let len = parcel_len(hw0 as u16);
        let mut raw = hw0;
        if len >= 4 {
            let hw1 = self.fetch_parcel(bus, pc, pc.wrapping_add(2), Width::B2)?;
            raw |= hw1 << 16;
        }
        if len == 8 {
            let w = self.fetch_parcel(bus, pc, pc.wrapping_add(4), Width::B4)?;
            raw |= w << 32;
        }
        if let Some(w) = self.wit.as_deref_mut() {
            w.fetch(pc, len, raw);
        }
        let slot = ((pc >> 1) as usize) & (CACHE_SIZE - 1);
        if let Some(c) = &self.cache[slot] {
            if c.pc == pc && c.raw == raw {
                return Ok(c.insn);
            }
        }
        let bytes = raw.to_le_bytes();
        let insn = match decode(&bytes[..usize::from(len)]) {
            Ok(i) => i,
            Err(DecodeError::IllegalCombination(_)) => {
                return Err(Exception {
                    cause: ExcCause::IllegalCombination,
                    pc,
                    addr: None,
                })
            }
            Err(_) => {
                return Err(Exception {
                    cause: ExcCause::UndefinedInstruction,
                    pc,
                    addr: None,
                })
            }
        };
        self.cache[slot] = Some(Cached { pc, raw, insn });
        Ok(insn)
    }

    /// The hardware loop logic for an instruction at `pc` that fell through to `next`
    /// (PRM pp. 4-28, 4-29, 8-132): loop unit 1 first; a loop-back when LC >= 2 (decrementing),
    /// a decrement only at LC == 1; unit 0 is considered only when unit 1 did not loop back.
    pub(crate) fn loop_fallthrough(&mut self, pc: u32, next: u32) -> u32 {
        for unit in [1usize, 0] {
            if pc != self.regs.lb[unit] {
                continue;
            }
            let lc = self.regs.lc[unit];
            if lc >= 2 {
                self.regs.lc[unit] = lc - 1;
                return self.regs.lt[unit];
            }
            if lc == 1 {
                self.regs.lc[unit] = 0;
            }
        }
        next
    }

    pub(crate) fn step(&mut self, bus: &mut dyn Bus, pc: u32) -> Result<Ctl, Exception> {
        let insn = self.fetch_decode(bus, pc)?;
        self.step_insn(bus, pc, &insn)
    }

    /// Execute the already fetched and decoded instruction at `pc` (`step` after its fetch).
    pub(crate) fn step_insn(
        &mut self,
        bus: &mut dyn Bus,
        pc: u32,
        insn: &Insn,
    ) -> Result<Ctl, Exception> {
        // Borrowed, not copied: an `Insn` is several hundred bytes, and the copy was the largest
        // `memmove` source in the OS run (tier-0 blocks and slow steps come here). Timing model,
        // first of two integration points: the cost up to the instruction's issue, before it
        // executes (so a CYCLES read sees it).
        if let Some(t) = self.timing.as_deref_mut().filter(|_| !self.static_timing) {
            let c = t.pre(pc, insn, &self.regs, &self.mmu);
            self.charge(c);
        }
        let next = pc.wrapping_add(u32::from(insn.len));
        self.turn_end = false;
        if let Some(w) = self.wit.as_deref_mut() {
            w.insn(insn);
        }
        let mut ctl = self.exec_insn(bus, pc, next, insn)?;
        // The turn-end rule's static stop points: what ends a translated block after it.
        if insn.slots().iter().any(crate::translate::plan::terminates) {
            self.turn_end = true;
        }
        if self.flat && matches!(ctl, Ctl::Idle | Ctl::Halt(HaltReason::Emulation)) {
            ctl = Ctl::Fall;
        }
        let outcome = match ctl {
            Ctl::Fall => {
                let np = self.loop_fallthrough(pc, next);
                self.regs.pc = np;
                if np != next {
                    self.turn_end = true;
                    self.block_hook(np);
                    let unit = u8::from(self.regs.lb[1] == pc && self.regs.lt[1] == np);
                    Outcome::LoopBack { unit }
                } else {
                    Outcome::Fall
                }
            }
            Ctl::Branch(t) => {
                self.regs.pc = t;
                self.block_hook(t);
                Outcome::Taken(t)
            }
            Ctl::Idle | Ctl::Halt(_) => {
                self.regs.pc = next;
                Outcome::Stop
            }
        };
        // Integration point 2 of 2: the cost the outcome adds, after the instruction.
        if let Some(t) = self.timing.as_deref_mut().filter(|_| !self.static_timing) {
            let c = t.post(pc, insn, outcome, &self.regs, &self.mmu);
            self.charge(c);
        }
        Ok(ctl)
    }

    /// The timed translator's price of a data access (`TimingModel::access`), added to
    /// `timed_extra` for the translator to charge.
    pub(crate) fn price_access(&mut self, pc: u32, addr: u32, width: u8, write: bool) {
        if self.flat {
            return;
        }
        if self.timed_priced != 0 {
            self.timed_priced -= 1;
            return;
        }
        if let Some(t) = self.timing.as_deref_mut() {
            let at = self.timed_base + self.progress + self.timed_own + self.timed_extra;
            let mpwen = self.regs.syscfg & 0x200 != 0;
            if crate::translate::timed::EXACT_DATA || Self::is_mmr(addr) {
                self.timed_extra += t.access(pc, at, addr, width, write, mpwen, &self.mmu);
                if let Some(w) = self.wit.as_deref_mut() {
                    w.flags |= crate::waitloop::C_PRICED;
                }
            } else {
                let (c, ticks, line) = t.estimate_line(addr, &self.mmu);
                self.timed_extra += c;
                self.timed_ticks += ticks;
                if let (Some(w), Some((slot, before))) = (self.wit.as_deref_mut(), line) {
                    w.line(slot, before);
                }
            }
        }
    }

    pub(crate) fn is_mmr(addr: u32) -> bool {
        (MMR_START..MMR_END).contains(&addr)
    }

    fn served(&self, addr: u32) -> bool {
        Cec::owns(addr) || Mmu::owns(addr)
    }

    /// A data load through the bus, with the user-mode MMR rule (PRM Table 4-12, 0x23), the
    /// CPLB check, and the core MMRs served from this core (the MMR hook sees them as the bus's
    /// would).
    pub(crate) fn load(
        &mut self,
        bus: &mut dyn Bus,
        pc: u32,
        addr: u32,
        width: Width,
    ) -> Result<u64, Exception> {
        self.last_mem = (pc, width.bytes());
        if let Some(t) = self.timing.as_deref_mut() {
            t.note_access(addr, width.bytes(), false);
        }
        if self.static_timing {
            self.price_access(pc, addr, width.bytes(), false);
        }
        if Self::is_mmr(addr) && !self.flat {
            self.probe_mmr = true;
            self.mmr_seen = true;
            self.turn_end = true;
            if let Some(w) = self.wit.as_deref_mut() {
                w.mmr = true;
            }
            if !self.supervisor() {
                return Err(Exception {
                    cause: ExcCause::DataProtection,
                    pc,
                    addr: Some(addr),
                });
            }
            let aligned = addr & !3;
            if self.served(aligned) {
                if width != Width::B4 || addr != aligned {
                    return Err(Exception {
                        cause: ExcCause::DataMisaligned,
                        pc,
                        addr: Some(addr),
                    });
                }
                let v = self.core_mmr_read(addr);
                self.mmr_hook(MmrEvent::Read {
                    addr,
                    width,
                    value: u64::from(v),
                });
                self.poll(bus);
                return Ok(u64::from(v));
            }
            self.report_progress(bus);
            let v = match bus.read(addr, width) {
                Ok(v) => v,
                Err(f) => {
                    if let cpu_api::BusFault::ReadRefused { .. } = f {
                        self.mmu.note_refused_read(addr);
                    }
                    return Err(Exception {
                        cause: f.excause(false),
                        pc,
                        addr: Some(addr),
                    });
                }
            };
            if let Some(w) = self.wit.as_deref_mut() {
                w.bus_read(addr);
            }
            self.poll(bus);
            return Ok(v);
        }
        let sup = self.supervisor();
        if !self.flat {
            if let Err(cause) = self.mmu.check_data(addr, false, sup) {
                return Err(Exception {
                    cause,
                    pc,
                    addr: Some(addr),
                });
            }
        }
        let served = if self.dc_on {
            self.dc_access(bus, pc, addr, width, None)
        } else {
            None
        };
        // Plain RAM through the host pointer, the rest through the bus (`ram.rs`).
        let v = match served.or_else(|| self.ram.read(addr, width)) {
            Some(v) => v,
            None => {
                self.report_progress(bus);
                bus.read(addr, width).map_err(|f| Exception {
                    cause: f.excause(false),
                    pc,
                    addr: Some(addr),
                })?
            }
        };
        if self.wit.is_some() {
            self.wl_access(pc, addr, width, v, false);
        }
        if self.watch.is_some() {
            self.watch_access(pc, addr, width, AccessKind::Load, None, v);
        }
        self.mem_hook(pc, addr, width, v, AccessKind::Load);
        Ok(v)
    }

    /// The data cache's mode for a data access to `addr` (`Bus::dcache`).
    pub(crate) fn dc_mode(&self, addr: u32) -> cpu_api::DcacheMode {
        dc_mode_of(&self.mmu, addr)
    }

    /// Reports a data access outside L1 to the bus's data cache model. `Some` when the bus
    /// served it (a load's value; for a store, that it took it).
    #[cold]
    #[inline(never)]
    fn dc_access(
        &mut self,
        bus: &mut dyn Bus,
        pc: u32,
        addr: u32,
        width: Width,
        store: Option<u64>,
    ) -> Option<u64> {
        use crate::timing::mem::{region, Region};
        use cpu_api::{DcacheAnswer, DcacheOp};
        if matches!(region(addr), Region::L1Data | Region::L1Inst) {
            return None;
        }
        let width = width.bytes();
        let (mode, end) = cpu_api::DcacheMode::span(|a| self.dc_mode(a), addr, width);
        let op = match store {
            None => DcacheOp::Load {
                pc,
                addr,
                width,
                mode,
                end,
            },
            Some(value) => DcacheOp::Store {
                pc,
                addr,
                width,
                value,
                mode,
                end,
            },
        };
        self.report_progress(bus);
        match bus.dcache(&op) {
            DcacheAnswer::Normal => None,
            DcacheAnswer::Value(v) => Some(v),
            DcacheAnswer::Done => Some(0),
        }
    }

    /// `FLUSH`, `FLUSHINV` and `PREFETCH` for the bus's data cache model (`IFLUSH` concerns
    /// the instruction cache, which holds no data the model tracks).
    #[cold]
    #[inline(never)]
    pub(crate) fn dc_cache_op(
        &mut self,
        bus: &mut dyn Bus,
        slot: &crate::decode::Slot,
        pc: u32,
        addr: u32,
    ) {
        use cpu_api::DcacheOp;
        let crate::decode::Syntax::Template(t) = slot.syntax else {
            return;
        };
        let op = if t.starts_with("flushinv") {
            DcacheOp::FlushInv { pc, addr }
        } else if t.starts_with("flush") {
            DcacheOp::Flush { pc, addr }
        } else if t.starts_with("prefetch") {
            DcacheOp::Prefetch {
                pc,
                addr,
                mode: self.dc_mode(addr),
            }
        } else {
            return;
        };
        self.report_progress(bus);
        bus.dcache(&op);
    }

    /// A data access touching a watched range (`Cpu::set_watches`): kept if it is the first
    /// since the last `take_watch_hit`, and the run stops after the instruction.
    #[cold]
    #[inline(never)]
    fn watch_access(
        &mut self,
        pc: u32,
        addr: u32,
        width: Width,
        kind: AccessKind,
        old: Option<u64>,
        value: u64,
    ) {
        let store = kind == AccessKind::Store;
        if !self
            .watch
            .as_deref()
            .is_some_and(|w| w.hit(addr, width.bytes(), store))
        {
            return;
        }
        self.watch_stop = true;
        if self.watch_hit.is_none() {
            self.watch_hit = Some(WatchHit {
                pc,
                addr,
                width,
                kind,
                old,
                value,
            });
        }
    }

    /// Before a store: the bytes it replaces, when the store touches a watched range and a RAM
    /// window holds them (read through the window: no bus access, nothing changes).
    #[cold]
    #[inline(never)]
    fn watch_old(&mut self, addr: u32, width: Width) -> Option<u64> {
        let w = self.watch.as_deref()?;
        if !w.hit(addr, width.bytes(), true) {
            return None;
        }
        self.ram.read(addr, width)
    }

    /// The core state a wait-loop trip must leave as it found it (`crate::waitloop::Key`):
    /// every register but `CYCLES2:CYCLES` and `ILAT`, the stack-pointer banking, the idle and
    /// stop flags, a registered but undelivered exception, EMUDAT, the exclusive monitor and
    /// the CPLB registers (by their change epoch). `ILAT` and the core's view of the lines
    /// cannot change inside a steady trip; what the trip needs of them is that no event is
    /// pending at any of its boundaries (`waitloop::Proof::masks`).
    pub(crate) fn wl_key(&self, out: &mut crate::waitloop::Key) {
        out.regs.clone_from(&self.regs);
        out.regs.cycles = 0;
        out.regs.cycles2 = 0;
        out.regs.ilat = 0;
        out.ssp = self.ssp;
        out.on_usp = self.on_usp;
        out.idle = self.idle;
        out.stopped = self.stopped.is_some();
        out.exc_pending = self.exc_pending;
        out.emudat = self.emudat;
        out.excl = self.excl;
        out.mmu = self.mmu.memo_epoch();
    }

    /// A RAM load or store for the wait-loop witness's record, noting whether a RAM
    /// window holds the location (so a later run can read it again, or make the store).
    #[cold]
    #[inline(never)]
    fn wl_access(&mut self, pc: u32, addr: u32, width: Width, value: u64, store: bool) {
        let win = self.ram.read(addr, width).is_some();
        if let Some(w) = self.wit.as_deref_mut() {
            if store {
                w.store(pc, addr, width, value, win);
            } else {
                w.load(addr, width, value, win);
            }
        }
    }

    /// Whether the core state equals `key` ([`Interp::wl_key`]'s fields), without a copy,
    /// leaving out the event return registers `free` names (`waitloop::RET_FREE`: bit 0 RETI,
    /// 1 RETX, 2 RETN, 3 RETE).
    pub(crate) fn wl_key_eq(&self, key: &crate::waitloop::Key, free: u8) -> bool {
        let eq = self.wl_key_eq_fields(key, free);
        debug_assert_eq!(eq, {
            let mut k = crate::waitloop::Key::default();
            self.wl_key(&mut k);
            let r = &key.regs;
            for (bit, (mine, theirs)) in [
                (&mut k.regs.reti, r.reti),
                (&mut k.regs.retx, r.retx),
                (&mut k.regs.retn, r.retn),
                (&mut k.regs.rete, r.rete),
            ]
            .into_iter()
            .enumerate()
            {
                if free & (1 << bit) != 0 {
                    *mine = theirs;
                }
            }
            k == *key
        });
        eq
    }

    fn wl_key_eq_fields(&self, key: &crate::waitloop::Key, free: u8) -> bool {
        let r = &self.regs;
        let k = &key.regs;
        // The registers most likely to differ first.
        r.pc == k.pc
            && r.r == k.r
            && r.p == k.p
            && r.astat == k.astat
            && r.sp == k.sp
            && r.fp == k.fp
            && r.imask == k.imask
            && r.ipend == k.ipend
            && r.lc == k.lc
            && r.i == k.i
            && r.m == k.m
            && r.l == k.l
            && r.b == k.b
            && r.a0 == k.a0
            && r.a1 == k.a1
            && r.usp == k.usp
            && r.lt == k.lt
            && r.lb == k.lb
            && r.rets == k.rets
            && (free & 1 != 0 || r.reti == k.reti)
            && (free & 2 != 0 || r.retx == k.retx)
            && (free & 4 != 0 || r.retn == k.retn)
            && (free & 8 != 0 || r.rete == k.rete)
            && r.seqstat == k.seqstat
            && r.syscfg == k.syscfg
            && self.ssp == key.ssp
            && self.on_usp == key.on_usp
            && self.idle == key.idle
            && self.stopped.is_some() == key.stopped
            && self.exc_pending == key.exc_pending
            && self.emudat == key.emudat
            && self.excl == key.excl
            && self.mmu.memo_epoch() == key.mmu
    }

    /// Tell the bus how far the run has got (`Bus::elapse`) before an access that may reach a
    /// device, so the device sees the quantum's start plus this core's progress.
    #[inline]
    pub(crate) fn report_progress(&mut self, bus: &mut dyn Bus) {
        if self.progress > self.reported {
            bus.elapse(self.progress - self.reported);
            self.reported = self.progress;
        }
    }

    /// The load or store (of `store`) of the word of a system MMR at `addr` by the instruction at
    /// `pc`, as [`Self::load`] and [`Self::store_as`] make it. `None`: something is on that this
    /// leaves to them, or an exception is to be raised before the access; nothing has changed.
    #[inline]
    #[cfg_attr(
        not(all(target_os = "macos", target_arch = "aarch64")),
        allow(dead_code)
    )]
    pub(crate) fn sys_mmr_word(
        &mut self,
        bus: &mut dyn Bus,
        pc: u32,
        addr: u32,
        store: Option<u32>,
    ) -> Option<Result<u32, Exception>> {
        if self.flat
            || addr & 3 != 0
            || self.wit.is_some()
            || !self.static_timing
            || self.timed_priced != 0
            || crate::timing::mem::region(addr) != crate::timing::mem::Region::SysMmr
            || !self.supervisor()
        {
            return None;
        }
        let write = store.is_some();
        let t = self.timing.as_deref_mut()?;
        t.note_access(addr, 4, write);
        let at = self.timed_base + self.progress + self.timed_own + self.timed_extra;
        let mpwen = self.regs.syscfg & 0x200 != 0;
        self.timed_extra += t.access_sys_mmr(pc, at, addr, write, mpwen);
        self.last_mem = (pc, 4);
        self.probe_mmr = true;
        self.mmr_seen = true;
        self.turn_end = true;
        let elapsed = self.progress.saturating_sub(self.reported);
        self.reported += elapsed;
        Some(match bus.mmr_word(elapsed, addr, store) {
            Ok(w) => {
                if let Some(l) = w.lines {
                    self.take_lines(l);
                }
                Ok(w.value)
            }
            Err(f) => {
                if let (false, cpu_api::BusFault::ReadRefused { .. }) = (write, f) {
                    self.mmu.note_refused_read(addr);
                }
                Err(Exception {
                    cause: f.excause(false),
                    pc,
                    addr: Some(addr),
                })
            }
        })
    }

    /// Start a run's progress count at zero.
    pub(crate) fn begin_progress(&mut self) {
        self.progress = 0;
        self.reported = 0;
    }

    /// Report the rest of a run that used `used`.
    pub(crate) fn end_progress(&mut self, bus: &mut dyn Bus, used: u64) {
        self.progress = used;
        self.report_progress(bus);
    }

    /// A data store, the counterpart of [`Interp::load`].
    pub(crate) fn store(
        &mut self,
        bus: &mut dyn Bus,
        pc: u32,
        addr: u32,
        width: Width,
        value: u64,
    ) -> Result<(), Exception> {
        self.store_as(bus, pc, addr, width, value, false)
    }

    /// [`Interp::store`]; `checked`: the caller checks the store against translated code
    /// itself (the translator's `h_store`), so a RAM store goes through `Bus::write_checked`
    /// and stays out of the bus's record of RAM written behind the core's back.
    pub(crate) fn store_as(
        &mut self,
        bus: &mut dyn Bus,
        pc: u32,
        addr: u32,
        width: Width,
        value: u64,
        checked: bool,
    ) -> Result<(), Exception> {
        let value = value & width.mask();
        self.last_mem = (pc, width.bytes());
        if let Some(t) = self.timing.as_deref_mut() {
            t.note_access(addr, width.bytes(), true);
        }
        if self.static_timing {
            self.price_access(pc, addr, width.bytes(), true);
        }
        if Self::is_mmr(addr) && !self.flat {
            self.probe_mmr = true;
            self.mmr_seen = true;
            self.turn_end = true;
            if let Some(w) = self.wit.as_deref_mut() {
                w.mmr_write();
            }
            if !self.supervisor() {
                return Err(Exception {
                    cause: ExcCause::DataProtection,
                    pc,
                    addr: Some(addr),
                });
            }
            let aligned = addr & !3;
            if self.served(aligned) {
                if width != Width::B4 || addr != aligned {
                    return Err(Exception {
                        cause: ExcCause::DataMisaligned,
                        pc,
                        addr: Some(addr),
                    });
                }
                self.mmr_hook(MmrEvent::Write { addr, width, value });
                self.core_mmr_write(addr, value as u32);
                if self.dc_on && addr == cplb::DCTL {
                    self.report_progress(bus);
                    bus.dcache(&cpu_api::DcacheOp::Control {
                        pc,
                        value: self.mmu.dctl,
                    });
                }
                self.poll(bus);
                return Ok(());
            }
            self.report_progress(bus);
            bus.write(addr, width, value).map_err(|f| Exception {
                cause: f.excause(false),
                pc,
                addr: Some(addr),
            })?;
            // BP_CFG.CLRBP (PRM p. 4-17): the branch predictor's table cleared.
            #[cfg(feature = "timing-fetch")]
            if addr == BP_CFG && value & 1 != 0 {
                if let Some(t) = self.timing.as_deref_mut() {
                    t.bp_clear();
                }
            }
            self.poll(bus);
            return Ok(());
        }
        let sup = self.supervisor();
        if !self.flat {
            if let Err(cause) = self.mmu.check_data(addr, true, sup) {
                return Err(Exception {
                    cause,
                    pc,
                    addr: Some(addr),
                });
            }
        }
        if self.wit.is_some() {
            self.wl_access(pc, addr, width, value, true);
        }
        let old = if self.watch.is_some() {
            self.watch_old(addr, width)
        } else {
            None
        };
        let r = if self.dc_on && self.dc_access(bus, pc, addr, width, Some(value)).is_some() {
            // the bus took the store (it bypassed the cache to memory under a line)
            Ok(())
        } else if checked || self.checked_stores {
            if self.ram.write(addr, width, value) {
                Ok(())
            } else {
                self.report_progress(bus);
                bus.write_checked(addr, width, value)
            }
        } else {
            self.report_progress(bus);
            bus.write(addr, width, value)
        };
        r.map_err(|f| Exception {
            cause: f.excause(false),
            pc,
            addr: Some(addr),
        })?;
        let end = addr.wrapping_add(u32::from(width.bytes()));
        self.note_written(addr, end);
        self.probe_store = Some(match self.probe_store {
            Some((lo, hi)) => (lo.min(addr), hi.max(end)),
            None => (addr, end),
        });
        if self.watch.is_some() {
            self.watch_access(pc, addr, width, AccessKind::Store, old, value);
        }
        self.mem_hook(pc, addr, width, value, AccessKind::Store);
        Ok(())
    }

    pub(crate) fn core_mmr_read(&self, addr: u32) -> u32 {
        if (cec::EVT_BASE..cec::EVT_BASE + 0x40).contains(&addr) {
            return self.cec.evt[((addr - cec::EVT_BASE) / 4) as usize];
        }
        match addr {
            cec::EVT_OVERRIDE => self.cec.evt_override,
            // PRM Table 4-30: bits 4:0 read-only and always set (a unit reads them so)
            cec::IMASK_ADDR if self.strict.imask_unmaskable => {
                self.regs.imask | cec::ALWAYS_ENABLED
            }
            cec::IMASK_ADDR => self.regs.imask,
            cec::IPEND_ADDR => self.regs.ipend & 0xffff,
            cec::ILAT_ADDR => self.regs.ilat & 0xffff,
            a => self.mmu.read(a),
        }
    }

    /// A core MMR write: EVT and IMASK are stored, IPEND is read-only, a 1 written to ILAT[n]
    /// clears the latch only while IMASK[n] is 0 (PRM p. 4-34).
    pub(crate) fn core_mmr_write(&mut self, addr: u32, v: u32) {
        if (cec::EVT_BASE..cec::EVT_BASE + 0x40).contains(&addr) {
            self.cec.evt[((addr - cec::EVT_BASE) / 4) as usize] = v;
            return;
        }
        match addr {
            cec::EVT_OVERRIDE => self.cec.evt_override = v,
            cec::IMASK_ADDR => self.regs.imask = v,
            cec::IPEND_ADDR => {}
            cec::ILAT_ADDR => self.regs.ilat &= !(v & !self.regs.imask & 0xffff),
            a => self.mmu.write(a, v),
        }
    }

    fn write_exit(w: &mut dyn Write, e: Option<Exit>) -> std::io::Result<()> {
        match e {
            None => w.put_u8(0),
            Some(Exit::Budget) => w.put_u8(1),
            Some(Exit::Idle) => w.put_u8(2),
            Some(Exit::Halt(HaltReason::ScriptEnd)) => w.put_u8(3),
            Some(Exit::Halt(HaltReason::DoubleFault)) => w.put_u8(4),
            Some(Exit::Halt(HaltReason::Emulation)) => w.put_u8(5),
            Some(Exit::Breakpoint(pc)) => {
                w.put_u8(6)?;
                w.put_u32(pc)
            }
            Some(Exit::Fault(x)) => {
                w.put_u8(7)?;
                w.put_u8(x.cause.code())?;
                w.put_u32(x.pc)?;
                w.put_u8(u8::from(x.addr.is_some()))?;
                w.put_u32(x.addr.unwrap_or(0))
            }
        }
    }

    fn read_exit(r: &mut dyn Read) -> std::io::Result<Option<Exit>> {
        Ok(match r.get_u8()? {
            0 => None,
            1 => Some(Exit::Budget),
            2 => Some(Exit::Idle),
            3 => Some(Exit::Halt(HaltReason::ScriptEnd)),
            4 => Some(Exit::Halt(HaltReason::DoubleFault)),
            5 => Some(Exit::Halt(HaltReason::Emulation)),
            6 => Some(Exit::Breakpoint(r.get_u32()?)),
            7 => {
                let cause = ExcCause::from_code(r.get_u8()?);
                let pc = r.get_u32()?;
                let has = r.get_u8()? != 0;
                let addr = r.get_u32()?;
                Some(Exit::Fault(Exception {
                    cause,
                    pc,
                    addr: has.then_some(addr),
                }))
            }
            t => return Err(invalid(format!("cpu-bf snapshot: bad exit tag {t}"))),
        })
    }
}

const SNAP_TAG: &[u8] = b"CPUBF2";

impl Interp {
    /// [`Cpu::run`] with the RAM windows taken (`ram.rs`).
    fn run_steps(&mut self, bus: &mut dyn Bus, budget: Budget) -> (u64, Exit) {
        if let Some(e) = self.stopped {
            return (0, e);
        }
        self.watch_stop = false;
        self.poll(bus);
        self.mmr_seen = false;
        // `n` counts instructions; in `Model` mode `cyc` counts model cycles and is what the
        // budget's cycle field and the return value use. In `OnePerInstruction` mode `n` is
        // both.
        let model = self.timing.is_some();
        let mut n = 0u64;
        let mut cyc = 0u64;
        let used = |n: u64, cyc: u64| if model { cyc } else { n };
        // The turn-end rule (`Budget::overrun`): past the cycle budget, go on to the first stop
        // point or `over` more instructions. With a timing model cycles are not instructions
        // and the budget stays exact.
        let over = if model || budget.cycles == 0 {
            0
        } else {
            budget.overrun
        };
        let hard = budget.cycles.saturating_add(over).min(budget.instructions);
        let mut stop = false;
        loop {
            let soft_done = used(n, cyc) >= budget.cycles;
            if (soft_done && (stop || over == 0 || n >= hard)) || n >= budget.instructions {
                return (used(n, cyc), Exit::Budget);
            }
            self.progress = used(n, cyc);
            // the machine wants the quantum to end here (`Bus::yield_requested`)
            if n > 0 && std::mem::take(&mut self.mmr_seen) && bus.yield_requested() {
                return (used(n, cyc), Exit::Budget);
            }
            self.sync_mode();
            let pending = if self.flat {
                None
            } else {
                self.pending_event()
            };
            if self.idle {
                if pending.is_none() {
                    return (used(n, cyc), Exit::Idle);
                }
                self.idle = false;
            }
            // With a step controller, an event is taken only after the controller's call for
            // the instruction it interrupts ("Step control" in `docs/interpreter.md`).
            let stepping = self.step_ctl.is_some();
            if !stepping {
                if let Some(level) = pending {
                    // Interrupt entry (EVT-IRQ-ENTRY); an exception's entry is charged where the
                    // excepting instruction ends (`TimingModel::exception`).
                    if level >= cec::LEVEL_IVHW {
                        if let Some(t) = self.timing.as_deref_mut() {
                            let c = t.interrupt_entry();
                            if self.regs.cycle_counter_enabled() && !self.flat {
                                let v = self.regs.cycles64().wrapping_add(c);
                                self.regs.set_cycles64(v);
                            }
                            cyc += c;
                        }
                    }
                    self.take_event(level);
                    self.sync_mode();
                }
            }
            let pc = self.regs.pc;
            let mut decoded = None;
            let (mut is_rti, mut writes_cycles) = (false, false);
            if stepping {
                // The step controller's call: the instruction is fetched and decoded first for
                // its flags; a fetch or decode failure is raised only if it executes (the
                // controller may stop the core first, as it does for the ROM model's entries).
                let d = self.fetch_decode(bus, pc);
                let mut reads_cycles = false;
                if let Ok(i) = &d {
                    reads_cycles = i.reads.contains(Reg::Cycles) || i.reads.contains(Reg::Cycles2);
                    writes_cycles =
                        i.writes.contains(Reg::Cycles) || i.writes.contains(Reg::Cycles2);
                    is_rti = i.flow() == Flow::Return(Reg::Reti);
                }
                let info = StepInfo {
                    pc,
                    kind: self.step_kind,
                    ilat: self.regs.ilat,
                    ipend: self.regs.ipend,
                    imask: self.regs.imask,
                    reads_cycles,
                    is_rti,
                    wrote_cycles: self.wrote_cycles.take(),
                };
                let action = match self.step_ctl.as_mut() {
                    Some(c) => c.before(&info),
                    None => StepAction::default(),
                };
                if let Some(v) = action.cycles {
                    self.regs.set_cycles64(v);
                }
                if action.stop {
                    self.step_kind = StepKind::Resumed;
                    return (used(n, cyc), Exit::Breakpoint(pc));
                }
                if let Some(level) = pending {
                    self.take_event(level);
                    self.sync_mode();
                    self.step_kind = StepKind::Interrupt;
                    continue;
                }
                if let Some(after) = self.zero_skip(pc, d.as_ref().ok().map(|i| i.len)) {
                    self.step_kind = StepKind::Executed;
                    self.regs.pc = after;
                    self.block_hook(after);
                    continue;
                }
                decoded = Some(d);
            } else if self.zero_skip_pending() {
                let len = self.fetch_decode(bus, pc).ok().map(|i| i.len);
                if let Some(after) = self.zero_skip(pc, len) {
                    self.regs.pc = after;
                    self.block_hook(after);
                    continue;
                }
            }
            if self.trapped(pc) && self.pass.take_if(|p| *p == pc).is_none() {
                self.step_kind = StepKind::Other;
                return (used(n, cyc), Exit::Breakpoint(pc));
            }
            if let Some(h) = self.hooks.insn.as_mut() {
                h(pc);
            }
            if let Some(h) = self.hooks.step.as_mut() {
                h(&self.regs, self.progress - self.reported);
            }
            // CYCLES counts the instruction before it executes, so a read sees its own cycle
            // and a write is the value the next instruction sees (the convention
            // `tests/asm/interp/cycles.s` fixes).
            self.last_cost = 0;
            self.tick();
            let r = match decoded {
                Some(d) => d.and_then(|i| self.step_insn(bus, pc, &i)),
                None => self.step(bus, pc),
            };
            if stepping {
                // RTI is performed by the core (the CEC update, the `rti` line, the return):
                // the controller sees the return target as `Other`, as the reference does.
                self.step_kind = if is_rti {
                    StepKind::Other
                } else {
                    StepKind::Executed
                };
                if writes_cycles && r.is_ok() {
                    self.wrote_cycles = Some(self.regs.cycles64());
                }
            }
            if r.is_err() {
                if let Some(t) = self.timing.as_deref_mut() {
                    let c = t.exception(pc);
                    self.charge(c);
                }
            }
            cyc += self.last_cost;
            match r {
                Ok(Ctl::Fall | Ctl::Branch(_)) => {}
                Ok(Ctl::Idle) => {
                    // With a step controller the board's step loop owns the wait (the reference's
                    // time policy fires the next event after an IDLE): the core does not stay
                    // idle, or every later `run` would return at once.
                    self.idle = !stepping;
                    self.mmr_hook(MmrEvent::Line("idle"));
                    return (used(n + 1, cyc), Exit::Idle);
                }
                Ok(Ctl::Halt(r)) => {
                    let e = Exit::Halt(r);
                    self.stopped = Some(e);
                    return (used(n + 1, cyc), e);
                }
                Err(exc) if self.flat => {
                    self.last_exc = Some(exc);
                    let e = Exit::Fault(exc);
                    self.stopped = Some(e);
                    return (used(n, cyc), e);
                }
                Err(exc) => {
                    self.turn_end = true;
                    if let Some(e) = self.raise_exception(exc) {
                        self.stopped = Some(e);
                        return (used(n, cyc), e);
                    }
                    // With a step controller the exception is taken at once: it is the
                    // instruction's own event, not one the step loop interposes.
                    if stepping {
                        if let Some(level) = self.pending_event() {
                            self.take_event(level);
                            self.sync_mode();
                            self.step_kind = StepKind::Interrupt;
                        }
                    }
                }
            }
            stop = self.turn_end;
            n += 1;
            // a watched access (`Cpu::set_watches`): stop before the next instruction
            if self.watch_stop {
                self.watch_stop = false;
                return (used(n, cyc), Exit::Breakpoint(self.regs.pc));
            }
        }
    }
}

/// The data cache's mode for a data access to `addr` under `mmu`: the CPLB's `CPROPS` with
/// `ENCPLB`, and the cache block `L1DM_DCTL` selects (`CBYPASS`: [`cpu_api::DcacheMode::Bypass`]).
pub(crate) fn dc_mode_of(mmu: &Mmu, addr: u32) -> cpu_api::DcacheMode {
    use crate::timing::mem::{data_props, dcache_block, DataProps};
    use cpu_api::DcacheMode;
    let props = data_props(mmu, addr);
    if matches!(props, DataProps::NonCacheable | DataProps::Io) {
        return DcacheMode::Uncached;
    }
    match dcache_block(mmu, addr) {
        Some(b) if props == DataProps::WriteBack => DcacheMode::WriteBack(b as u8),
        Some(b) => DcacheMode::WriteThrough(b as u8),
        None if mmu.dctl & (1 << 8) != 0 => DcacheMode::Bypass,
        None => DcacheMode::Uncached,
    }
}

impl Cpu for Interp {
    fn dcache_modes(&self) -> Option<cpu_api::DcacheModes> {
        let mmu = self.mmu.clone();
        Some(Box::new(move |a| dc_mode_of(&mmu, a)))
    }

    fn set_strict(&mut self, strict: Strict) -> bool {
        self.strict = strict;
        true
    }

    fn reset(&mut self, entry: u32) {
        self.clear_written();
        self.regs = Regs::reset(entry);
        self.cec.reset();
        self.mmu.reset();
        self.ssp = 0;
        self.on_usp = false;
        self.idle = false;
        self.lines = 0;
        self.stopped = None;
        self.exc_pending = false;
        self.emudat = 0;
        self.excl = None;
        for c in self.cache.iter_mut() {
            *c = None;
        }
        if let Some(t) = self.timing.as_deref_mut() {
            t.reset();
        }
        self.step_kind = StepKind::Other;
        self.wrote_cycles = None;
    }

    fn run(&mut self, bus: &mut dyn Bus, budget: Budget) -> (u64, Exit) {
        self.ram.fill(bus);
        self.dc_on = bus.dcache_on();
        self.begin_progress();
        let r = self.run_steps(bus, budget);
        self.end_progress(bus, r.0);
        self.ram.clear();
        r
    }

    fn raise(&mut self, ivg: Ivg) {
        self.regs.ilat |= u32::from(ivg.bit());
    }

    fn lower(&mut self, ivg: Ivg) {
        self.regs.ilat &= !u32::from(ivg.bit());
    }

    fn regs(&self) -> &Regs {
        &self.regs
    }

    fn regs_mut(&mut self) -> &mut Regs {
        &mut self.regs
    }

    fn cycles(&self) -> u64 {
        self.regs.cycles64()
    }

    fn advance_idle(&mut self, cycles: u64) {
        if self.regs.cycle_counter_enabled() {
            let c = self.regs.cycles64().wrapping_add(cycles);
            self.regs.set_cycles64(c);
        }
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.write_all(SNAP_TAG)?;
        self.regs.write_to(w)?;
        self.cec.write_to(w)?;
        self.mmu.write_to(w)?;
        w.put_u32(self.ssp)?;
        w.put_u8(u8::from(self.on_usp))?;
        w.put_u8(u8::from(self.idle))?;
        w.put_u16(self.lines)?;
        Self::write_exit(w, self.stopped)?;
        w.put_u8(u8::from(self.exc_pending))?;
        w.put_u32(self.emudat)?;
        w.put_u8(u8::from(self.excl.is_some()))?;
        w.put_u32(self.excl.unwrap_or(0))?;
        w.put_u64(self.insns)?;
        // The timing mode and, in `Model` mode, the model's state (tag CPUBF2).
        match self.timing.as_deref() {
            None => w.put_u8(0),
            Some(t) => {
                w.put_u8(1)?;
                t.write_to(w)
            }
        }
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        self.clear_written();
        r.expect_tag(SNAP_TAG, "cpu-bf")?;
        self.regs = Regs::read_from(r)?;
        self.cec = Cec::read_from(r)?;
        self.mmu = Mmu::read_from(r)?;
        self.ssp = r.get_u32()?;
        self.on_usp = r.get_u8()? != 0;
        self.idle = r.get_u8()? != 0;
        self.lines = r.get_u16()?;
        self.stopped = Self::read_exit(r)?;
        self.exc_pending = r.get_u8()? != 0;
        self.emudat = r.get_u32()?;
        let has = r.get_u8()? != 0;
        let a = r.get_u32()?;
        self.excl = has.then_some(a);
        self.insns = r.get_u64()?;
        if r.get_u8()? != 0 {
            let mut t = self.timing.take().unwrap_or_default();
            t.read_from(r)?;
            self.timing = Some(t);
        } else {
            self.timing = self
                .sticky_timing
                .clone()
                .map(|c| Box::new(TimingModel::new(c)));
        }
        for c in self.cache.iter_mut() {
            *c = None;
        }
        // The step bookkeeping is not state: a restore puts the PC here ("Other").
        self.step_kind = StepKind::Other;
        self.wrote_cycles = None;
        Ok(())
    }

    fn set_hooks(&mut self, hooks: Hooks) {
        self.hooks = hooks;
    }

    fn set_watches(&mut self, watches: Watches) -> bool {
        self.watch = (!watches.is_empty()).then(|| Box::new(watches));
        self.watch_stop = false;
        true
    }

    fn take_watch_hit(&mut self) -> Option<WatchHit> {
        self.watch_hit.take()
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn set_traps(&mut self, slot: TrapSlot, traps: Traps) -> bool {
        self.replace_traps(slot, traps);
        true
    }

    fn traps(&self, slot: TrapSlot) -> &Traps {
        self.slot_traps(slot)
    }

    fn invalidate(&mut self, start: u32, end: u32) {
        // nothing cached to drop; the written-page statistic notes it
        self.note_written(start, end);
    }

    fn counts_ddr_dma(&self) -> bool {
        crate::timing::DDR_DMA && self.timing.is_some()
    }

    fn note_ddr_dma(&mut self, bytes: u64, now_ns: u64) {
        if let Some(t) = self.timing.as_deref_mut() {
            t.note_ddr_dma(bytes, now_ns);
        }
    }

    fn note_ddr_streams(&mut self, bytes_per_us: u64) {
        if let Some(t) = self.timing.as_deref_mut() {
            t.note_ddr_streams(bytes_per_us);
        }
    }

    fn exact_memory_timing(&self) -> bool {
        cfg!(feature = "timing-data") && self.timing.is_some()
    }

    fn service_cycles(&mut self, pc: u32) -> u64 {
        if self.flat {
            return 0;
        }
        // Exact timing only: the default build's cycles stay as they were.
        if !cfg!(feature = "timing-data") {
            return 0;
        }
        // The timed translator's clock is the core's cycles (`timed_base`, `progress`); the
        // interpreter's model keeps its own.
        let at = if self.static_timing {
            self.timed_base + self.progress
        } else {
            0
        };
        let args = [self.regs.r[0], self.regs.r[1], self.regs.r[2]];
        let mmu = &self.mmu;
        let caller = self.regs.rets;
        self.timing.as_deref_mut().map_or(0, |t| {
            t.rom_caller(caller);
            t.rom_routine(pc, args, at, mmu)
        })
    }

    fn timing_report(&self) -> Option<String> {
        self.timing.as_deref().map(|t| t.report(&|_| None, 0))
    }

    fn instructions(&self) -> Option<u64> {
        Some(self.insns)
    }

    /// "Step control" in `docs/interpreter.md`: the controller is called before every
    /// instruction from `run`; installing or removing one starts its bookkeeping afresh.
    fn set_step_controller(&mut self, controller: Option<Box<dyn StepController>>) -> bool {
        self.step_ctl = controller;
        self.step_kind = StepKind::Other;
        self.wrote_cycles = None;
        true
    }
}
