//! A core that runs ahead of the others (`Cpu::run_ahead`; `docs/translator.md`, "Running ahead").
//!
//! The run is an ordinary one, with the machine's turns where the caller knows them, else with turns
//! of one cycle (`Cpu::run_turns`): each stop point of the
//! turn-end rule ends one of these, so the run knows the last it passed. It ends before the first
//! instruction that may reach anything but the core and its RAM, with nothing of the instruction
//! done or charged. That can be inside a block, and a block has one price as a whole: what is left
//! of it ([`Rest`]) runs first in the next run, one instruction at a time at the block's price,
//! with the exits its translated code has.

use cpu_api::{Ahead, Budget, Bus, Exit, TrapSlot, Turns, AHEAD_CUTS};

use super::ctx::ST_MMR;
use super::{MmrMark, Translator};
use crate::decode::{Insn, Operand, Reg};

/// The rest of a block a run ahead stopped in.
#[derive(Clone, Copy, Debug)]
pub(super) struct Rest {
    pub block: u32,
    /// The instruction it stopped before.
    pub at: usize,
    /// Its translated code ran it, or tier 0.
    pub compiled: bool,
    /// The instruction's accesses pinned code has priced already (`Interp::timed_priced`).
    pub priced: u32,
}

#[derive(Default)]
pub(super) struct State {
    /// The run in progress is one ahead.
    pub on: bool,
    /// Its turns are the machine's, not of one cycle each.
    pub turns: bool,
    /// Where it ended, where a turn could too.
    pub end: Option<u64>,
    /// For the next run.
    pub rest: Option<Rest>,
    /// The places since its last stop point that end some turns only ([`Mark`]): the first `count`.
    /// For runs that do not know their turns.
    marks: [Option<Mark>; AHEAD_CUTS],
    count: usize,
}

/// A place where the run ahead ended one of its turns, and only a turn of the machine at its cap
/// would have ended: a block's end that is no stop point ([`Ahead::cuts`]).
#[derive(Clone, Copy, Debug)]
struct Mark {
    /// Where the run's last turn before it ended.
    from: u64,
    at: u64,
}

impl State {
    /// How many of the marks hold, the run's last turn having ended at `last`: none when that was a
    /// stop point.
    fn marks_to(&self, last: u64) -> usize {
        match self.marks[..self.count].last() {
            Some(Some(m)) if m.at == last => self.count,
            _ => 0,
        }
    }

    /// The run's turn that ends at `at` began at `from`.
    fn mark(&mut self, from: u64, at: u64) {
        self.count = self.marks_to(from);
        self.marks[self.count] = Some(Mark { from, at });
        self.count += 1;
    }
}

impl Translator {
    /// `Cpu::leads`.
    pub(super) fn may_lead(&self) -> bool {
        let traps = |slot| !self.interp.slot_traps(slot).is_empty();
        cpu_api::Cpu::joins_turns(self)
            && !self.steps_only()
            && !traps(TrapSlot::Debug)
            && !traps(TrapSlot::Step)
    }

    pub(super) fn lead(
        &mut self,
        bus: &mut dyn Bus,
        cycles: u64,
        overrun: u64,
        turns: Option<Turns>,
    ) -> Option<Ahead> {
        self.timed_sync();
        // Only where a turn runs in the pinned tier, and where the turns not begun would have
        // changed nothing else: no DMA traffic to decay at each (`Cpu::note_ddr_dma`), no wait
        // loop being looked at from turn to turn.
        let quiet = self
            .interp
            .timing
            .as_deref()
            .is_some_and(|t| t.ddr_dma_quiet());
        if cycles == 0
            || !quiet
            || !self.may_lead()
            || !self.pin_takes(false)
            || self.interp.stopped.is_some()
            || self.interp.idle
            || self.interp.flat
            || self.wl.active()
            || bus.dcache_on()
        {
            return None;
        }
        self.ahead.on = true;
        (self.ahead.end, self.ahead.count) = (None, 0);
        self.ahead.turns = turns.is_some();
        self.ctx.ahead = u64::from(turns.is_none());
        self.ctx.from_stop = self.ctx.ahead;
        self.turns = turns.unwrap_or(Turns {
            step: 1,
            left: cycles - 1,
            end: 1,
            ..Turns::default()
        });
        let first = Budget::cycles(self.turns.end).with_overrun(overrun);
        let (used, exit) = cpu_api::Cpu::run(self, bus, first);
        self.ahead.on = false;
        self.ctx.ahead = 0;
        self.ctx.from_stop = 0;
        let turns = std::mem::take(&mut self.turns);
        let stop = self.ahead.end.take().unwrap_or(turns.end - 1);
        let marks = &self.ahead.marks[..self.ahead.marks_to(stop)];
        let mut cuts = [None; AHEAD_CUTS];
        for (to, m) in cuts.iter_mut().zip(marks.iter().flatten()) {
            *to = Some(m.at);
        }
        Some(Ahead {
            used,
            stop: marks.iter().flatten().next().map_or(stop, |m| m.from),
            cuts,
            exit,
        })
    }

    /// `next_turn` in a run ahead, `n` cycles into it.
    pub(super) fn next_stop(&mut self, n: u64, stop: bool) -> bool {
        let from = self.turns.end - 1;
        if !self.ahead.turns && !stop {
            self.ahead.mark(from, n);
        }
        let full = !self.ahead.turns && self.ahead.marks_to(n) == AHEAD_CUTS;
        if !full && self.turns.next(n) {
            return true;
        }
        // The last turn is over here, and so are those that would end here or before.
        self.ahead.end = Some(n);
        false
    }

    /// Whether an access at `addr` is not one to the core's own RAM.
    fn outside(&self, addr: u32, bytes: u32, write: bool) -> bool {
        !self.interp.ram.holds(addr, bytes, write)
    }

    /// Whether a run ahead ends before an access at `addr`.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn leaves(&self, bus: &mut dyn Bus, (addr, bytes, write): (u32, u32, bool)) -> bool {
        self.outside(addr, bytes, write) && (write || !bus.reads_ahead(addr))
    }

    /// The rest of a block the last run stopped in, for the run that begins now. An event comes
    /// first where a turn ends: none was there when the turn began that comes to that place and
    /// goes on, so this turn begins there.
    pub(super) fn take_rest(&mut self) -> Option<Rest> {
        let rest = self.ahead.rest.take()?;
        if rest.at > 0 {
            return Some(rest);
        }
        self.interp.sync_mode();
        if self.interp.flat || self.interp.pending_event().is_none() {
            return Some(rest);
        }
        if !rest.compiled {
            // The dispatcher counts the block again.
            if let Some(b) = self.blocks[rest.block as usize].as_mut() {
                b.runs = b.runs.saturating_sub(1);
            }
        }
        None
    }

    /// Whether `insn` may reach anything but RAM. Judged from the pointer registers it reads and its
    /// immediates, not from its addressing form: `true` for some that do not (the run ahead ends
    /// too early), never `false` for one that does. A slot that accesses memory has one pointer
    /// well inside RAM, with and without its offset, or an address of its own that is.
    pub(super) fn may_leave(&self, insn: &Insn) -> bool {
        const POINTERS: [Reg; 12] = [
            Reg::P0,
            Reg::P1,
            Reg::P2,
            Reg::P3,
            Reg::P4,
            Reg::P5,
            Reg::Sp,
            Reg::Fp,
            Reg::I0,
            Reg::I1,
            Reg::I2,
            Reg::I3,
        ];
        /// The longest access from a pointer, either way (a push or pop of every register).
        const REACH: u32 = 64;
        /// Past every offset of an addressing form that has a base register and a short immediate.
        const FAR: u32 = 0x2_0000;
        let r = &self.interp.regs;
        let value = |k: usize| match k {
            0..=5 => r.p[k],
            6 => r.sp,
            7 => r.fp,
            _ => r.i[k - 8],
        };
        let ram = |a: u32| {
            !self.outside(a.wrapping_sub(REACH), REACH, true) && !self.outside(a, REACH, true)
        };
        insn.slots().iter().filter(|s| s.mem.is_some()).any(|s| {
            let imms = || {
                s.operands.iter().flatten().filter_map(|o| match o {
                    Operand::Imm(v) => Some(*v as u32),
                    Operand::Abs(v) => Some(*v),
                    _ => None,
                })
            };
            let mut bases = POINTERS
                .iter()
                .enumerate()
                .filter(|(_, &p)| s.reads.contains(p))
                .map(|(k, _)| value(k));
            let far = |v: u32| v.wrapping_add(FAR) > 2 * FAR;
            match (bases.next(), bases.next()) {
                (Some(a), None) => {
                    !ram(a)
                        || imms().any(|v| {
                            far(v) && !ram(v) || !ram(a.wrapping_add(v)) || !ram(a.wrapping_sub(v))
                        })
                }
                // Two (one an index, or the value stored), or none.
                _ => true,
            }
        })
    }

    /// Whether instruction `k` of block `id` may reach anything but RAM.
    pub(super) fn insn_leaves(&self, id: u32, k: usize) -> bool {
        self.blocks[id as usize]
            .as_ref()
            .is_none_or(|b| self.may_leave(&b.insns[k].insn))
    }

    /// The same of the dispatcher's single step (`step_one`), which decodes what no block holds.
    pub(super) fn step_leaves(&self, tail_of: Option<u32>) -> bool {
        tail_of.is_none_or(|b| self.insn_leaves(b, 0))
    }

    /// Block `id` as its translated code runs it, but able to stop before an access.
    pub(super) fn run_block_ahead(
        &mut self,
        bus: &mut dyn Bus,
        id: u32,
        n: &mut u64,
    ) -> Option<(u64, Exit)> {
        self.enter_block(id, n);
        self.run_insns(bus, id, 0, true, n)
    }

    /// What a run ahead left of a block.
    pub(super) fn run_rest(
        &mut self,
        bus: &mut dyn Bus,
        rest: Rest,
        n: &mut u64,
    ) -> Option<(u64, Exit)> {
        let pc = self.interp.regs.pc;
        let there = self
            .blocks
            .get(rest.block as usize)
            .and_then(|b| b.as_ref())
            .and_then(|b| b.insns.get(rest.at))
            .is_some_and(|d| d.pc == pc);
        self.interp.turn_end = false;
        if !there {
            // Dropped since (a debugger's change of the core between two turns): from the pc.
            return None;
        }
        if self.ahead.on && self.insn_leaves(rest.block, rest.at) {
            // Nothing done: what was left is left as it was.
            self.ahead.rest = Some(rest);
            return Some((*n, Exit::Budget));
        }
        self.interp.sync_mode();
        self.interp.timed_priced = rest.priced;
        self.run_insns(bus, rest.block, rest.at, rest.compiled, n)
    }

    /// After instruction `pc` of `run_insns` for a compiled block, begun at `start` for `cost`:
    /// the state its translated code leaves. An exception takes the instruction's cost back
    /// (`exc_exit`; CYCLES keeps one), and an MMR access is no exit where `mmr_status` has it so.
    pub(super) fn as_compiled(
        &mut self,
        bus: &mut dyn Bus,
        (pc, start, cost): (u32, u64, u64),
        (mark, last): (MmrMark, bool),
        failed: bool,
        n: &mut u64,
    ) {
        if failed {
            *n -= cost;
            if self.interp.regs.cycle_counter_enabled() {
                let r = &mut self.interp.regs;
                r.set_cycles64(r.cycles64().wrapping_sub(cost).wrapping_add(1));
            }
            return;
        }
        if !self.interp.probe_mmr {
            return;
        }
        self.interp.progress = start;
        let mark = MmrMark {
            turn_end: false,
            ..mark
        };
        if self.mmr_status(bus, pc, mark) == ST_MMR && (last || self.flags_split()) {
            // It leaves here for another reason: the flags as `STOP_MMR` sets them.
            self.interp.turn_end = true;
            self.interp.mmr_seen = true;
        }
    }

    /// Whether AC0 or V differs from its copy, which translated code leaves on.
    pub(super) fn flags_split(&self) -> bool {
        let a = self.interp.regs.astat;
        ((a >> 12) ^ (a >> 2)) & 1 != 0 || ((a >> 24) ^ (a >> 3)) & 1 != 0
    }
}
