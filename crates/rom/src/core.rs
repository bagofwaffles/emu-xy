//! [`RomCore`]: a `Cpu` that runs the functional ROM model in place of the code at the ROM
//! window, around any real core.
//!
//! Why an adaptor and not a hook: hooks observe and may not change core or bus state
//! (`docs/interfaces.md`, determinism rule 3), and a hook has neither the register file nor the
//! bus mutably. The adaptor arms the inner core's execution trap over the ROM window
//! (`Cpu::set_traps`, the `Rom` slot), so the core stops with `Exit::Breakpoint(pc)` before executing a
//! ROM address; the adaptor runs the model against the core's registers and the bus it was
//! given, and runs the core on from the PC the model set, inside the same `run` call, so the
//! machine's quanta and event order are unaffected. A core without trap support is stepped one
//! instruction at a time with the PC checked between instructions: correct for any core that
//! honours writes to `regs_mut().pc`, only slower.
//!
//! Costs: a model call takes the cycles the inner core's timing model gives it
//! (`Cpu::service_cycles`; none without a timing model, `docs/timing_model.md`) and counts as
//! one instruction against an instruction budget. While the
//! model waits for the slave's boot stream the core spins: the rest of the cycle budget passes
//! as idle time (`advance_idle`), as the real ROM would poll.
//!
//! A model stop is reported as `Exit::Breakpoint(pc)` at the ROM address (the instruction
//! there "not executed"), with the reason in [`RomCore::stop`]; calling `run` again repeats
//! the stop. No new exit or halt kind was needed in `cpu-api`.
//!
//! Other trap slots are forwarded to the inner core (`docs/gdb.md`): the `Rom`
//! slot is the adaptor's own and refused. A `Debug` trap at a ROM address is reported once, as
//! `Exit::Breakpoint` at that address before the service, and serviced by the next `run`; a
//! step over a `CALL` into the ROM therefore ends at the caller's next instruction, the service
//! being atomic inside that run. A `Breakpoint` at a ROM address that no `Debug` trap names is
//! the adaptor's own and never leaves `run` (unless the model stops). [`Cpu::instructions`]
//! counts a service as one instruction.
//!
//! Services without an exit (`docs/rom.md`): the adaptor also gives the
//! inner core a [`cpu_api::TrapService`] for the ROM's routines (the arithmetic, float and
//! memory helpers of `routines.rs`, which touch nothing of the model but its service count),
//! so a core that supports it (the translator) runs them at the breakpoint and goes on
//! inside its run, where this loop would have served them and run it again. The service is
//! this loop's own for those routines (the observer, the counts, the stop); the model's kernel
//! entries, the OTP calls and unmodelled routines are not served there and come back here.

use crate::model::RomModel;
use crate::routines::{self, Next, Op};
use crate::{in_rom, Outcome, RomStop, ENTRY_BOOT, ENTRY_RESET, RESUME, ROM_BASE, ROM_END};
use cpu_api::snap::{SnapRead, SnapWrite};
use cpu_api::{
    Ahead, Budget, Bus, Cpu, Exit, Hooks, Ivg, OwnRam, Regs, ServiceOutcome, StepController,
    TrapService, TrapSlot, Traps, Turns, WatchHit, Watches,
};
use std::cell::RefCell;
use std::io::{Read, Write};
use std::rc::Rc;

/// An observer of the ROM calls the model serves: the ROM address and the registers on entry
/// (arguments in R0-R2, the caller's return address in RETS). It observes only; it is not part
/// of the core's state.
pub type RomCallObserver = Box<dyn FnMut(u32, &Regs)>;

/// A core with the functional ROM.
pub struct RomCore {
    inner: Box<dyn Cpu>,
    model: RomModel,
    trap: bool,
    /// The ROM address a `Debug` trap was last reported at; serviced on the next `run`.
    reported: Option<u32>,
    /// Model services (each counts as one instruction).
    services: u64,
    stop: Option<RomStop>,
    /// The last run ended in the kernel waiting for the link's bytes ([`Outcome::Wait`]) and
    /// nothing has touched the core since: with the link still empty the next one would do the
    /// same ([`Cpu::parked`]).
    waiting: bool,
    /// What this loop and the inner core's trap service share.
    shared: Rc<RefCell<Shared>>,
}

/// The state of [`RomCore`] its trap service also uses.
struct Shared {
    observer: Option<RomCallObserver>,
    /// Model calls by ROM address, and inner-core runs, when `EMU_XY_STATS` is set
    /// (diagnostics, printed on drop; not state).
    by_pc: Option<(std::collections::HashMap<u32, u64>, u64)>,
    /// With `EMU_XY_RUNPROF` (diagnostics, not state): host ns per ROM address of
    /// the model call (calls, ns), and of the whole step from the inner core's return at the
    /// ROM address to its next `run` (or this `run`'s return); and when that step began.
    prof: Option<RomProf>,
    /// Routines the trap service ran (each a model service) and those that continued (each an
    /// instruction), not yet in the model's and the adaptor's counts: added before `run`
    /// returns, so they are always zero between runs.
    calls: u64,
    continues: u64,
    /// The trap service's stop, for `run` to report as its own.
    stop: Option<RomStop>,
}

/// The inner core's [`TrapService`]: [`RomModel::service`] for the routines `routines.rs`
/// serves (`dispatch`'s last arm), with this loop's observer and counts around it.
fn trap_service(shared: Rc<RefCell<Shared>>, i64_div_remainder: bool) -> TrapService {
    Box::new(move |regs: &mut Regs, bus: &mut dyn Bus| {
        let pc = regs.pc;
        if pc == RESUME || pc == ENTRY_RESET || pc == ENTRY_BOOT {
            return ServiceOutcome::NotServed;
        }
        let Some(rt) = routines::find(pc) else {
            return ServiceOutcome::NotServed;
        };
        if matches!(
            rt.op,
            Op::BootKernel | Op::OtpGet | Op::OtpAdiGet | Op::OtpCfg | Op::Unmodelled
        ) {
            return ServiceOutcome::NotServed;
        }
        let mut sh = shared.borrow_mut();
        if let Some(o) = sh.observer.as_mut() {
            o(pc, regs);
        }
        if let Some((m, _)) = sh.by_pc.as_mut() {
            *m.entry(pc).or_default() += 1;
        }
        let t = sh.prof.as_ref().map(|_| std::time::Instant::now());
        sh.calls += 1;
        let r = routines::call_with(rt, regs, bus, i64_div_remainder);
        if let (Some((m, _)), Some(t)) = (sh.prof.as_mut(), t) {
            let e = m.entry(pc).or_default();
            e.0 += 1;
            e.1 += t.elapsed().as_nanos() as u64;
        }
        match r {
            Ok(next) => {
                regs.pc = match next {
                    Next::Return => regs.rets,
                    Next::Jump(a) => a,
                };
                sh.continues += 1;
                ServiceOutcome::Continue
            }
            Err(reason) => {
                sh.stop = Some(RomStop { pc, reason });
                ServiceOutcome::Stopped
            }
        }
    })
}

/// `RomCore::prof`: per ROM address (calls, model ns, step ns), and the open step.
type RomProf = (
    std::collections::HashMap<u32, (u64, u64, u64)>,
    Option<(std::time::Instant, u32)>,
);

/// With `EMU_XY_STATS` set, the model calls by routine go to stderr when the core is dropped.
impl Drop for RomCore {
    fn drop(&mut self) {
        let mut sh = self.shared.borrow_mut();
        if let Some((m, runs)) = sh.by_pc.take() {
            let total: u64 = m.values().sum();
            let mut v: Vec<_> = m.into_iter().collect();
            v.sort_by_key(|e| std::cmp::Reverse(e.1));
            let top: Vec<String> = v
                .iter()
                .take(20)
                .map(|(pc, n)| {
                    let name = crate::routines::find(*pc).map_or("?", |r| r.name);
                    format!("{name}@{pc:#x}={n}")
                })
                .collect();
            eprintln!(
                "romcalls: {total} calls, {} services, {runs} inner runs; {}",
                self.services,
                top.join(", ")
            );
        }
        if let Some((m, _)) = sh.prof.take() {
            let mut v: Vec<_> = m.into_iter().collect();
            v.sort_by_key(|e| std::cmp::Reverse(e.1 .2));
            let top: Vec<String> = v
                .iter()
                .take(12)
                .map(|(pc, (n, ns, step))| {
                    let name = crate::routines::find(*pc).map_or("?", |r| r.name);
                    format!("{name}@{pc:#x} n {n} service_ns {ns} step_ns {step}")
                })
                .collect();
            eprintln!("romprof: {}", top.join("; "));
        }
    }
}

impl RomCore {
    /// Wrap `inner`; arms its trap over the ROM window if it supports one.
    pub fn new(mut inner: Box<dyn Cpu>, model: RomModel) -> RomCore {
        let trap = inner.set_traps(TrapSlot::Rom, Traps::range(ROM_BASE, ROM_END));
        let shared = Rc::new(RefCell::new(Shared {
            observer: None,
            by_pc: std::env::var_os("EMU_XY_STATS").map(|_| Default::default()),
            prof: std::env::var_os("EMU_XY_RUNPROF").map(|_| Default::default()),
            calls: 0,
            continues: 0,
            stop: None,
        }));
        // `EMU_XY_ROM_INLINE=off`: every service through this loop, as before (comparisons).
        if trap && std::env::var_os("EMU_XY_ROM_INLINE").is_none_or(|v| v != "off") {
            inner.set_trap_service(Some(trap_service(
                shared.clone(),
                model.i64_div_remainder(),
            )));
            let sh = shared.borrow();
            if sh.by_pc.is_none() && sh.prof.is_none() {
                inner.set_pure_services(routines::pure_table(model.i64_div_remainder()));
            }
        }
        RomCore {
            inner,
            model,
            trap,
            reported: None,
            services: 0,
            stop: None,
            waiting: false,
            shared,
        }
    }

    /// Install (or remove) the [`RomCallObserver`], called before each model service. The core
    /// calls no routine by itself from then on ([`Cpu::set_pure_services`]): it would not be seen.
    pub fn set_call_observer(&mut self, observer: Option<RomCallObserver>) {
        self.inner.set_pure_services(Vec::new());
        self.shared.borrow_mut().observer = observer;
    }

    /// The trap service's counts, and the core's of the routines it called itself, into the model's
    /// and this adaptor's (before `run` returns).
    fn fold(&mut self) {
        let pure = self.inner.take_pure_calls();
        let mut sh = self.shared.borrow_mut();
        let (calls, continues) = (sh.calls, sh.continues);
        (sh.calls, sh.continues) = (0, 0);
        drop(sh);
        self.model.add_services(calls + pure);
        self.services += continues + pure;
    }

    /// The wrapped core.
    pub fn inner(&self) -> &dyn Cpu {
        &*self.inner
    }

    /// The wrapped core, mutably.
    pub fn inner_mut(&mut self) -> &mut dyn Cpu {
        self.waiting = false;
        &mut *self.inner
    }

    /// The model.
    pub fn model(&self) -> &RomModel {
        &self.model
    }

    /// The model, mutably.
    pub fn model_mut(&mut self) -> &mut RomModel {
        self.waiting = false;
        &mut self.model
    }

    /// Whether the inner core traps (else it is single-stepped).
    pub fn has_traps(&self) -> bool {
        self.trap
    }

    /// Why the last `run` ended at a ROM address, if the model stopped.
    pub fn stop(&self) -> Option<&RomStop> {
        self.stop.as_ref()
    }
}

fn sub_budget(total: u64, used: u64) -> u64 {
    if total == u64::MAX {
        u64::MAX
    } else {
        total.saturating_sub(used)
    }
}

impl RomCore {
    /// `run`'s loop (the trap service's counts are added after it); `MORE`: with turns to go on
    /// with (`Cpu::run_turns`, `turns`), compiled apart so that a single turn does not pay for
    /// them.
    fn run_loop<const MORE: bool>(
        &mut self,
        bus: &mut dyn Bus,
        budget: Budget,
        mut turns: Option<&mut Turns>,
    ) -> (u64, Exit) {
        let mut cycles = 0u64;
        let mut insns = 0u64;
        // The running turn's cycle budget (`turns.end`, or the only one's).
        let mut end = budget.cycles;
        self.stop = None;
        self.waiting = false;
        if let Some((_, open)) = self.shared.borrow_mut().prof.as_mut() {
            *open = None;
        }
        // What a run ahead left begun is the inner core's to end, with no cycle left too.
        let mut begun = self.trap && end == 0 && !in_rom(self.inner.regs().pc);
        loop {
            if !std::mem::take(&mut begun) && cycles >= end || insns >= budget.instructions {
                // (a turn that ends in a service is the run's last: only with exact timing does
                // one take cycles)
                return (cycles, Exit::Budget);
            }
            let pc = self.inner.regs().pc;
            if in_rom(pc) {
                if self.reported != Some(pc) && self.inner.traps(TrapSlot::Debug).contains(pc) {
                    self.reported = Some(pc);
                    return (cycles, Exit::Breakpoint(pc));
                }
                self.reported = None;
                let mut sh = self.shared.borrow_mut();
                if let Some(o) = sh.observer.as_mut() {
                    o(pc, self.inner.regs());
                }
                if let Some((m, _)) = sh.by_pc.as_mut() {
                    *m.entry(pc).or_default() += 1;
                }
                let t_service = sh.prof.as_ref().map(|_| std::time::Instant::now());
                // What the routine takes on the core's timing model, if it has one: priced
                // before the service, while the registers hold the routine's arguments.
                let c = self.inner.service_cycles(pc);
                // with the data cache modelled, the routine's accesses are the core's
                let modes = if bus.dcache_on() {
                    self.inner.dcache_modes()
                } else {
                    None
                };
                let outcome = match &modes {
                    Some(m) => self.model.service(
                        &mut *self.inner,
                        &mut cpu_api::CachedBus {
                            bus: &mut *bus,
                            modes: &**m,
                            pc,
                        },
                    ),
                    None => self.model.service(&mut *self.inner, bus),
                };
                if let (Some((m, _)), Some(t)) = (sh.prof.as_mut(), t_service) {
                    let e = m.entry(pc).or_default();
                    e.0 += 1;
                    e.1 += t.elapsed().as_nanos() as u64;
                }
                drop(sh);
                // The kernel's own writes of code (FILL blocks, payloads) are not the core's
                // stores: tell a translating core (`docs/rom.md`, "Invalidation").
                for (addr, len) in self.model.take_written() {
                    self.inner.invalidate(addr, addr.saturating_add(len));
                }
                match outcome {
                    Outcome::Continue => {
                        insns += 1;
                        self.services += 1;
                        if c > 0 {
                            self.inner.advance_idle(c);
                            cycles += c;
                        }
                        // The model's own MMR accesses may have scheduled an event inside a
                        // solo run (`Machine::set_solo_ns`): stop here as the inner core would
                        // after its access.
                        if bus.yield_requested() {
                            return (cycles, Exit::Budget);
                        }
                        continue;
                    }
                    Outcome::Wait => {
                        let spin = if end == u64::MAX { 1 } else { end - cycles };
                        self.inner.advance_idle(spin);
                        self.waiting = true;
                        return (cycles + spin, Exit::Budget);
                    }
                    Outcome::Stop(s) => {
                        self.stop = Some(s);
                        return (cycles, Exit::Breakpoint(pc));
                    }
                }
            }
            let rest = Budget {
                cycles: sub_budget(end, cycles),
                instructions: if self.trap {
                    sub_budget(budget.instructions, insns)
                } else {
                    1
                },
                // The rule's stop points need the inner core's own loop: single steps stay
                // exact. A model service ends in a return, so it is a stop point itself.
                overrun: if self.trap { budget.overrun } else { 0 },
            };
            {
                let mut sh = self.shared.borrow_mut();
                if let Some((_, runs)) = sh.by_pc.as_mut() {
                    *runs += 1;
                }
                if let Some((m, open)) = sh.prof.as_mut() {
                    if let Some((t, pc)) = open.take() {
                        m.entry(pc).or_default().2 += t.elapsed().as_nanos() as u64;
                    }
                }
            }
            let (used, exit) = match turns.as_deref_mut().filter(|t| MORE && t.left > 0) {
                Some(t) => {
                    // The inner run counts from here.
                    t.end = rest.cycles;
                    let r = self.inner.run_turns(bus, rest, t);
                    t.end += cycles;
                    end = t.end;
                    r
                }
                None => self.inner.run(bus, rest),
            };
            cycles += used;
            match exit {
                Exit::Breakpoint(bp) if in_rom(bp) => {
                    let mut sh = self.shared.borrow_mut();
                    // The trap service stopped: the model's stop, reported as this loop
                    // reports its own (a later `run` serves the address here and stops again).
                    if let Some(s) = sh.stop.take() {
                        self.stop = Some(s);
                        return (cycles, Exit::Breakpoint(bp));
                    }
                    if let Some((_, open)) = sh.prof.as_mut() {
                        *open = Some((std::time::Instant::now(), bp));
                    }
                    continue;
                }
                Exit::Budget if !self.trap => {
                    insns += 1;
                    if bus.yield_requested() {
                        return (cycles, Exit::Budget);
                    }
                }
                // The inner core stopped at a turn's end with none left to begin, or it yielded.
                Exit::Budget => return (cycles, Exit::Budget),
                other => return (cycles, other),
            }
        }
    }
}

impl Cpu for RomCore {
    fn dcache_modes(&self) -> Option<cpu_api::DcacheModes> {
        self.inner.dcache_modes()
    }

    fn reset(&mut self, entry: u32) {
        self.inner.reset(entry);
        self.model.reset();
        self.stop = None;
        self.reported = None;
        self.waiting = false;
    }

    fn run(&mut self, bus: &mut dyn Bus, budget: Budget) -> (u64, Exit) {
        let r = self.run_loop::<false>(bus, budget, None);
        self.fold();
        r
    }

    /// The turns end in this loop (a service) or in the inner core's, whichever holds the core
    /// then. Without traps the inner core is single-stepped: one turn at a time.
    fn run_turns(&mut self, bus: &mut dyn Bus, budget: Budget, turns: &mut Turns) -> (u64, Exit) {
        if !self.trap || budget.instructions != u64::MAX {
            return self.run(bus, budget);
        }
        let r = self.run_loop::<true>(bus, budget, Some(turns));
        self.fold();
        r
    }

    /// Outside the ROM only: a service is not the core's own.
    fn run_ahead(
        &mut self,
        bus: &mut dyn Bus,
        cycles: u64,
        overrun: u64,
        turns: Option<Turns>,
    ) -> Option<Ahead> {
        if !self.trap || in_rom(self.inner.regs().pc) {
            return None;
        }
        self.stop = None;
        self.waiting = false;
        let a = self.inner.run_ahead(bus, cycles, overrun, turns);
        self.fold();
        a.map(|a| match a.exit {
            Exit::Breakpoint(pc) if in_rom(pc) => Ahead {
                exit: Exit::Budget,
                ..a
            },
            _ => a,
        })
    }

    fn leads(&self) -> bool {
        self.trap && self.inner.leads()
    }

    fn joins_turns(&self) -> bool {
        self.trap && self.inner.joins_turns()
    }

    fn parked(&self) -> bool {
        self.waiting && self.model.link_empty()
    }

    /// A waiting turn is one model service that moves nothing, and the budget spun
    /// (`run_loop`'s [`Outcome::Wait`]).
    fn skip_parked(&mut self, turns: u64, cycles: u64, start_ns: u64, step_ns: u64) {
        debug_assert!(self.waiting);
        self.model.add_services(turns);
        if self.inner.counts_ddr_dma() {
            for k in 0..turns {
                self.inner.note_ddr_dma(0, start_ns + k * step_ns);
            }
        }
        self.inner.advance_idle(cycles);
    }

    fn raise(&mut self, ivg: Ivg) {
        self.inner.raise(ivg);
    }

    fn lower(&mut self, ivg: Ivg) {
        self.inner.lower(ivg);
    }

    fn regs(&self) -> &Regs {
        self.inner.regs()
    }

    fn regs_mut(&mut self) -> &mut Regs {
        self.waiting = false;
        self.inner.regs_mut()
    }

    fn cycles(&self) -> u64 {
        self.inner.cycles()
    }

    fn advance_idle(&mut self, cycles: u64) {
        self.inner.advance_idle(cycles);
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        let mut inner = Vec::new();
        self.inner.snapshot(&mut inner)?;
        w.put_bytes(&inner)?;
        self.model.snapshot(w)
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        let inner = r.get_bytes(1 << 30)?;
        self.inner.restore(&mut inner.as_slice())?;
        self.model.restore(r)?;
        self.stop = None;
        self.waiting = false;
        Ok(())
    }

    /// Forwards every slot but `Rom`, which is the adaptor's (refused).
    fn set_traps(&mut self, slot: TrapSlot, traps: Traps) -> bool {
        slot != TrapSlot::Rom && self.trap && self.inner.set_traps(slot, traps)
    }

    /// The inner core's: the `Rom` slot holds the ROM window.
    fn traps(&self, slot: TrapSlot) -> &Traps {
        self.inner.traps(slot)
    }

    fn instructions(&self) -> Option<u64> {
        Some(self.inner.instructions()? + self.services)
    }

    /// The inner core's. The model's own accesses (a service's loads and stores through the bus)
    /// are not the core's and are not watched; a core stopped by a watch at a ROM address goes
    /// into the service (the stop is the adaptor's own), its hit kept for `take_watch_hit`.
    fn set_watches(&mut self, watches: Watches) -> bool {
        self.inner.set_watches(watches)
    }

    fn set_strict(&mut self, strict: cpu_api::Strict) -> bool {
        self.inner.set_strict(strict)
    }

    fn take_watch_hit(&mut self) -> Option<WatchHit> {
        self.inner.take_watch_hit()
    }

    fn set_hooks(&mut self, hooks: Hooks) {
        self.inner.set_hooks(hooks);
    }

    fn invalidate(&mut self, start: u32, end: u32) {
        self.inner.invalidate(start, end);
    }

    fn counts_ddr_dma(&self) -> bool {
        self.inner.counts_ddr_dma()
    }

    fn note_ddr_dma(&mut self, bytes: u64, now_ns: u64) {
        self.inner.note_ddr_dma(bytes, now_ns);
    }

    fn service_cycles(&mut self, pc: u32) -> u64 {
        self.inner.service_cycles(pc)
    }

    fn note_ddr_streams(&mut self, bytes_per_us: u64) {
        self.inner.note_ddr_streams(bytes_per_us);
    }

    fn exact_memory_timing(&self) -> bool {
        self.inner.exact_memory_timing()
    }

    fn timing_report(&self) -> Option<String> {
        self.inner.timing_report()
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn set_step_controller(&mut self, controller: Option<Box<dyn StepController>>) -> bool {
        self.inner.set_step_controller(controller)
    }

    fn own_ram(&mut self) -> Option<&mut dyn OwnRam> {
        self.inner.own_ram()
    }
}
