//! The reference boot emulator's step loop, reproduced around a `Cpu` (its `run()`, the
//! `for (n ...)` loop, and its memory access filter). This is what makes the master's `mmr.log` and
//! `trace.log` compare line for line: every rule about *when* something happens between two
//! instructions is the reference's, in the reference's order.
//!
//! One iteration of the reference's loop, for the instruction at `pc` (step `n`):
//!
//! 1. stops: `max_mmr`, a `stop` address (not at step 0), `stop_after` (the nth entry of a
//!    function, its spliced body counting as the same function, the trampoline not twice);
//! 2. at most one device event: fired when the time policy says so
//!    ([`TimePolicy::event_decision`]: due by event time, after an `IDLE`, or after a quiet
//!    stretch; held while a SEC interrupt is latched and not yet taken);
//! 3. the interrupt check: a latched, unmasked level above the active one is taken now, and
//!    the iteration ends (the next one starts at the handler);
//! 4. `inject`: unsolicited UART frames at a function's nth entry;
//! 5. `trace.log`: the entry's name;
//! 6. `stub`: a stubbed function returns at once;
//! 7. the boot ROM: a model call (`crates/rom`) instead of code;
//! 8. `RTI`: performed outside the instruction stream;
//! 9. an instruction reading `CYCLES` gets the event time (+`cycles_read_cycles`);
//! 10. the quiet fallback (`time-forced`);
//! 11. the instruction executes; every memory read feeds the spin signature, every write the
//!     write count, every MMR read costs `mmr_read_cycles`;
//! 12. after it: the spin detector on a backward branch (`time-forced`, or a jump to the next
//!     event).
//!
//! Steps 1–10 and 12 run in [`Controller::before`], the core's step hook, which stops the core
//! (`StepAction::stop`) wherever the board has to act (2, 4, 6, 7) and resumes it with the
//! iteration's remaining steps; 3 is the core's own delivery, which the hook leaves to it by
//! returning without acting further when it sees the same pending event the core sees; 11 is
//! the bus wrapper ([`BoardBus`]) and the core's `mem` hook. Where the loop counts steps
//! (`quiet_steps`, `event_block_max`), the count is the reference's: one per iteration,
//! including the iterations that end in an interrupt, a stub, a ROM call or an `RTI`.
//!
//! Two deliberate approximations of the reference emulator, both only able to matter inside a
//! 64-iteration spin loop, and documented in `docs/board.md`:
//! - The reference emulator's instruction parse reads the instruction's bytes through the same
//!   filter as data loads, except that an instruction executed twice in a row is served from its
//!   one-entry cache. The signature here gets one pseudo-read per instruction (its address) under
//!   the same cache rule; equality between two iterations is preserved, which is all the detector
//!   compares.
//! - The reference's loop repairs (`hwloopFix`) run after its spin check, so a loop-back the
//!   spec could not express counts as a fall-through there; here the core performs the loop-back
//!   itself, so such a loop-back is a backward branch.
//!
//! Time: the reference's time is a cycle count; the board configures every device at 1 GHz so
//! the timeline's nanosecond is a cycle and no conversion rounds (`docs/board.md`).

use crate::names::{AddrMap, NameTable};
use crate::scenario::{Inject, Scenario};
use bus::{DeviceId, SystemBus};
use cpu_api::{Bus, BusFault, IrqLines, StepAction, StepController, StepInfo, StepKind, Width};
use devices::time::{EventDecision, TimePolicy};
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

/// The reference's `BK_MAGIC`: where its BootKernel model has the load hook return. The ROM
/// crate's kernel uses [`rom::RESUME`] in the ROM window instead; for the spin detector (a backward
/// branch is `npc <= pc`) the return to the kernel is compared as the reference saw it.
pub const REF_BK_MAGIC: u32 = 0x8fff_ffe0;

/// What the board must do while the core is stopped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// Fire the next timeline event (the reference's `evFire`), after the given line if any.
    FireEvent { after_blocked_wait: bool },
    /// Fire injection `index` on the DMA device (the reference's `uartSend` at a function entry).
    Inject(u32),
    /// Replace the function at `pc` by "return `value`" (the reference's `stub`).
    Stub { name: String, value: u32 },
    /// Run the ROM model for the ROM address `pc`.
    Rom,
    /// The run ends with this `end` string.
    End(String),
}

/// Where the iteration continues after a stop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Stops,
    Events,
    Irq,
    InjectsCount,
    InjectsFire,
    Names,
    Stubs,
    Rom,
    Rti,
    Cycles,
    Quiet,
}

const PHASES: [Phase; 11] = [
    Phase::Stops,
    Phase::Events,
    Phase::Irq,
    Phase::InjectsCount,
    Phase::InjectsFire,
    Phase::Names,
    Phase::Stubs,
    Phase::Rom,
    Phase::Rti,
    Phase::Cycles,
    Phase::Quiet,
];

struct StopAfter {
    target: u64,
    count: u64,
    orig: u32,
}

/// The loop's state, shared by the step hook, the bus wrapper and the `mem` hook.
pub struct Sim {
    pub policy: TimePolicy,
    /// The reference's `n`: the current iteration.
    pub step: u64,
    started: bool,
    /// The last instruction that executed (for the spin check at the next iteration).
    prev_pc: Option<u32>,
    /// The last instruction parsed (the reference emulator's one-entry instruction cache).
    last_parsed: Option<u32>,
    resume: Option<(u32, Phase)>,
    request: Option<Request>,
    pending_injects: Vec<u32>,
    pub names: NameTable,
    stops: HashSet<u32>,
    stop_after: AddrMap<Rc<RefCell<StopAfter>>>,
    stubs: AddrMap<u32>,
    inj_at: AddrMap<u32>,
    inject_hits: AddrMap<u32>,
    injects: Vec<Inject>,
    last_tramp_for: Option<u32>,
    max_mmr: u64,
    max_steps: u64,
    rom: Option<(u32, u32)>,
    pub trace:
        trace::TraceWriter<std::io::BufWriter<std::fs::File>, std::io::BufWriter<std::fs::File>>,
    sys: Rc<RefCell<SystemBus>>,
    /// The core wrote `CYCLES`; the reference reads it back after the step.
    pub ended: Option<String>,
    /// Statistics: stops by kind, delivered interrupts, spins.
    pub stat_stops: u64,
    pub stat_events: u64,
    pub stat_injects: u64,
    pub stat_stubs: u64,
    pub stat_rom: u64,
    /// `M1_PROGRESS=n`: a line on stderr every n steps (the reference's `progress.log`), a
    /// debugging aid that changes no output.
    progress_every: u64,
    /// `M1_DEBUG_EVENTS=<mmr line>`: trace every event decision from that line on (stderr).
    debug_events_from: Option<u64>,
    /// `M1_HOT=1`: the reference's `hot` sampling (the function at every 4096th step), printed at
    /// the end.
    pub hot: Option<std::collections::BTreeMap<String, u64>>,
}

impl Sim {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        policy: TimePolicy,
        names: NameTable,
        scenario: &Scenario,
        trace: trace::TraceWriter<
            std::io::BufWriter<std::fs::File>,
            std::io::BufWriter<std::fs::File>,
        >,
        sys: Rc<RefCell<SystemBus>>,
        rom: Option<(u32, u32)>,
    ) -> Sim {
        let mut stops: HashSet<u32> = scenario.stops.iter().copied().collect();
        for st in &scenario.stops {
            if let Some(&t) = names.tramp.get(st) {
                stops.insert(t);
            }
        }
        let mut stop_after: AddrMap<Rc<RefCell<StopAfter>>> = AddrMap::default();
        for &(a, n) in &scenario.stop_after {
            let e = Rc::new(RefCell::new(StopAfter {
                target: n,
                count: 0,
                orig: a,
            }));
            stop_after.insert(a, e.clone());
            if let Some(&t) = names.tramp.get(&a) {
                stop_after.insert(t, e);
            }
        }
        let mut stubs: AddrMap<u32> = AddrMap::default();
        for (&a, s) in &scenario.stubs {
            stubs.insert(a, s.value);
            if let Some(&t) = names.tramp.get(&a) {
                stubs.insert(t, s.value);
            }
        }
        let mut inj_at: AddrMap<u32> = AddrMap::default();
        for ij in &scenario.injects {
            inj_at.insert(ij.at, ij.at);
            if let Some(&t) = names.tramp.get(&ij.at) {
                inj_at.insert(t, ij.at);
            }
        }
        Sim {
            policy,
            step: 0,
            started: false,
            prev_pc: None,
            last_parsed: None,
            resume: None,
            request: None,
            pending_injects: Vec::new(),
            names,
            stops,
            stop_after,
            stubs,
            inj_at,
            inject_hits: AddrMap::default(),
            injects: scenario.injects.clone(),
            last_tramp_for: None,
            max_mmr: scenario.max_mmr,
            max_steps: scenario.max_steps,
            rom,
            trace,
            sys,
            ended: None,
            stat_stops: 0,
            stat_events: 0,
            stat_injects: 0,
            stat_stubs: 0,
            stat_rom: 0,
            progress_every: std::env::var("M1_PROGRESS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
            debug_events_from: std::env::var("M1_DEBUG_EVENTS")
                .ok()
                .and_then(|v| v.parse().ok()),
            hot: std::env::var_os("M1_HOT").map(|_| std::collections::BTreeMap::new()),
        }
    }

    /// The board takes the request the last stop was for.
    pub fn take_request(&mut self) -> Option<Request> {
        self.request.take()
    }

    fn stop(&mut self, pc: u32, phase_after: Option<Phase>, req: Request) -> StepAction {
        self.stat_stops += 1;
        self.resume = phase_after.map(|p| (pc, p));
        self.request = Some(req);
        StepAction {
            stop: true,
            cycles: None,
        }
    }

    fn end(&mut self, pc: u32, why: String) -> StepAction {
        self.ended = Some(why.clone());
        self.stop(pc, None, Request::End(why))
    }

    /// The reference's interrupt check: a latched level enabled
    /// by `IMASK` (levels 0–4 always), above the active one, and not an interrupt while
    /// `IPEND[4]` is set.
    fn will_deliver(st: &StepInfo) -> bool {
        let enabled = st.ilat & (st.imask | 0x1f);
        if enabled == 0 {
            return false;
        }
        let level = enabled.trailing_zeros();
        let active = st.ipend & !0x10;
        let active_level = if active == 0 {
            16
        } else {
            active.trailing_zeros()
        };
        if level >= active_level {
            return false;
        }
        !(level >= 5 && st.ipend & 0x10 != 0)
    }

    /// The `mem` hook: a load feeds the spin signature, a store the write count.
    pub fn on_load(&mut self, addr: u32) {
        self.policy.on_read(self.step, addr, false);
    }

    pub fn on_store(&mut self) {
        self.policy.on_write(self.step, false);
    }

    /// The core executed `IDLE` (the core logged the line).
    pub fn on_idle(&mut self) {
        self.policy.on_idle(self.step);
    }

    fn after_step(&mut self, pc: u32, npc: u32) {
        let npc_cmp = if npc == rom::RESUME {
            REF_BK_MAGIC
        } else {
            npc
        };
        let next_due = self.sys.borrow().timeline().peek_due();
        if npc_cmp <= pc {
            if let Some(w) = self.debug_events_from {
                if self.trace.mmr_count() >= w {
                    let (t, n, wr, swr, sig, lsig) = self.policy.spin_state();
                    eprintln!(
                        "[spin] step {} pc {pc:08x} -> {npc:08x} target {:?} n {n} writes {wr}/{swr} reads {}",
                        self.step,
                        t,
                        if sig == lsig { "same" } else { "differ" }
                    );
                }
            }
        }
        if let Some(line) = self.policy.after_step(self.step, pc, npc_cmp, next_due) {
            self.trace.line(line);
        }
    }
}

/// The step hook.
pub struct Controller {
    pub sim: Rc<RefCell<Sim>>,
}

thread_local! {
    static STARTED: std::time::Instant = std::time::Instant::now();
}

impl StepController for Controller {
    fn before(&mut self, st: &StepInfo) -> StepAction {
        let mut s = self.sim.borrow_mut();
        let s = &mut *s;
        let pc = st.pc;
        let mut action = StepAction::default();
        let start = match (st.kind, s.resume.take()) {
            (StepKind::Resumed, Some((rpc, phase))) if rpc == pc => phase,
            (kind, _) => {
                if kind == StepKind::Executed {
                    if let Some(v) = st.wrote_cycles {
                        s.policy.on_cycles_written(v);
                    }
                    if let Some(prev) = s.prev_pc {
                        s.after_step(prev, pc);
                    }
                }
                if s.started {
                    s.step += 1;
                } else {
                    s.started = true;
                }
                Phase::Stops
            }
        };
        let step = s.step;
        let from = PHASES.iter().position(|p| *p == start).unwrap_or(0);
        for &phase in &PHASES[from..] {
            match phase {
                Phase::Stops => {
                    if let Some(hot) = s.hot.as_mut() {
                        if step & 0xfff == 0 {
                            let w = s.names.where_is(pc);
                            let w = w.rsplit_once('+').map_or(w.clone(), |(f, _)| f.to_string());
                            *hot.entry(w).or_insert(0) += 1;
                        }
                    }
                    if s.progress_every > 0 && step.is_multiple_of(s.progress_every) {
                        eprintln!(
                            "[{:.1}s] step {step} pc {pc:08x} {} time {} mmr {} ilat {:x} ipend {:x} stops {} (ev {} inj {} stub {} rom {}) kind {:?}",
                            STARTED.with(|t| t.elapsed().as_secs_f64()),
                            s.names.where_is(pc),
                            s.policy.time(),
                            s.trace.mmr_count(),
                            st.ilat,
                            st.ipend,
                            s.stat_stops,
                            s.stat_events,
                            s.stat_injects,
                            s.stat_stubs,
                            s.stat_rom,
                            st.kind,
                        );
                    }
                    if s.trace.mmr_count() >= s.max_mmr {
                        return s.end(pc, "max_mmr".into());
                    }
                    if step > 0 && s.stops.contains(&pc) {
                        let orig = s.names.untramp.get(&pc).copied().unwrap_or(pc);
                        return s.end(pc, format!("stop at {orig:x}"));
                    }
                    if let Some(e) = s.stop_after.get(&pc).cloned() {
                        if Some(pc) != s.last_tramp_for {
                            let mut e = e.borrow_mut();
                            e.count += 1;
                            if e.count >= e.target {
                                let why = format!("stop at {:x} entry {}", e.orig, e.count);
                                return s.end(pc, why);
                            }
                        }
                    }
                    if step >= s.max_steps {
                        return s.end(pc, "max_steps".into());
                    }
                }
                Phase::Events => {
                    let next_due = s.sys.borrow().timeline().peek_due();
                    let latched = st.ilat & (1 << 11) != 0;
                    if let Some(w) = s.debug_events_from {
                        if s.trace.mmr_count() >= w {
                            eprintln!(
                                "[ev] step {step} pc {pc:08x} mmr {} time {} next_due {:?} latched {latched} idled {} tripped {}",
                                s.trace.mmr_count(),
                                s.policy.time(),
                                next_due,
                                s.policy.idled_last(),
                                s.policy.spin_tripped()
                            );
                        }
                    }
                    if let EventDecision::Fire { after_blocked_wait } =
                        s.policy.event_decision(step, latched, next_due)
                    {
                        s.stat_events += 1;
                        return s.stop(
                            pc,
                            Some(Phase::Irq),
                            Request::FireEvent { after_blocked_wait },
                        );
                    }
                }
                Phase::Irq => {
                    if Sim::will_deliver(st) {
                        return action;
                    }
                }
                Phase::InjectsCount => {
                    if !s.injects.is_empty() && Some(pc) != s.last_tramp_for {
                        if let Some(&ent) = s.inj_at.get(&pc) {
                            let hits = s.inject_hits.entry(ent).or_insert(0);
                            *hits += 1;
                            let hits = *hits;
                            let mut due = Vec::new();
                            for (i, ij) in s.injects.iter().enumerate() {
                                if ij.at == ent && ij.nth == hits {
                                    due.push(i as u32);
                                }
                            }
                            due.reverse();
                            s.pending_injects = due;
                        }
                    }
                }
                Phase::InjectsFire => {
                    if let Some(i) = s.pending_injects.pop() {
                        s.stat_injects += 1;
                        return s.stop(pc, Some(Phase::InjectsFire), Request::Inject(i));
                    }
                }
                Phase::Names => {
                    if let Some(name) = s.names.names.get(&pc).cloned() {
                        if let Some(&t) = s.names.tramp.get(&pc) {
                            s.last_tramp_for = Some(t);
                        }
                        s.trace.entry(&name);
                    } else if let Some(name) = s.names.new_names.get(&pc).cloned() {
                        if Some(pc) != s.last_tramp_for {
                            s.trace.entry(&name);
                        }
                        s.last_tramp_for = None;
                    }
                }
                Phase::Stubs => {
                    if let Some(&value) = s.stubs.get(&pc) {
                        s.stat_stubs += 1;
                        let name = s.names.stub_name(pc);
                        return s.stop(pc, None, Request::Stub { name, value });
                    }
                }
                Phase::Rom => {
                    if let Some((lo, hi)) = s.rom {
                        if pc >= lo && pc < hi {
                            s.stat_rom += 1;
                            return s.stop(pc, None, Request::Rom);
                        }
                    }
                }
                Phase::Rti => {
                    if st.is_rti {
                        return action;
                    }
                }
                Phase::Cycles => {
                    if st.reads_cycles {
                        action.cycles = Some(s.policy.on_cycles_read(step));
                        if let Some(w) = s.debug_events_from {
                            if s.trace.mmr_count() >= w {
                                eprintln!(
                                    "[cyc] step {step} pc {pc:08x} {} mmr {} value {}",
                                    s.names.where_is(pc),
                                    s.trace.mmr_count(),
                                    s.policy.time()
                                );
                            }
                        }
                    }
                }
                Phase::Quiet => {
                    if let Some(line) = s.policy.before_step(step) {
                        s.trace.line(line);
                    }
                }
            }
        }
        // The instruction will execute: the reference parses it now (one-entry cache), then runs
        // it.
        if s.last_parsed != Some(pc) {
            s.policy.on_read(step, pc, false);
        }
        s.last_parsed = Some(pc);
        s.prev_pc = Some(pc);
        action
    }
}

/// The bus the core runs on: the system bus plus the reference's access filter (time per MMR read,
/// the spin signature, the write count) and the clock the devices see (the policy's time).
/// RAM reads and writes through here are a functional model's (the ROM's): they go to the
/// bus's RAM buffers, which mirror the core's own RAM; nothing of theirs feeds the filter
/// (the reference's `inModel`).
pub struct BoardBus {
    pub sys: Rc<RefCell<SystemBus>>,
    pub sim: Rc<RefCell<Sim>>,
    /// Two cores: the slave's bus. Events the master's devices schedule for the slave are
    /// moved onto it after every MMR access (`docs/board.md`, "Two cores").
    pub slave: Option<Rc<RefCell<SystemBus>>>,
}

impl BoardBus {
    /// Move the events addressed to the slave off the master's timeline.
    pub fn route(&self) {
        if let Some(slave) = &self.slave {
            crate::slave::move_events(&mut self.sys.borrow_mut(), &mut slave.borrow_mut());
        }
    }
}

fn is_mmr(addr: u32) -> bool {
    (0x1fc0_0000..0x3000_0000).contains(&addr)
}

impl Bus for BoardBus {
    fn dcache_on(&self) -> bool {
        self.sys.borrow().dcache_on()
    }
    fn dcache(&mut self, op: &cpu_api::DcacheOp) -> cpu_api::DcacheAnswer {
        self.sys.borrow_mut().dcache(op)
    }
    fn read(&mut self, addr: u32, width: Width) -> Result<u64, BusFault> {
        if is_mmr(addr) {
            let now = self.sim.borrow().policy.time();
            let r = {
                let mut sys = self.sys.borrow_mut();
                sys.timeline_mut().set_now(now);
                sys.read(addr, width)
            };
            self.route();
            let mut sim = self.sim.borrow_mut();
            let step = sim.step;
            sim.policy.on_read(step, addr, true);
            r
        } else {
            let r = self.sys.borrow_mut().read(addr, width);
            if (0x4000_0000..0x4400_0000).contains(&addr) {
                let mut sim = self.sim.borrow_mut();
                let step = sim.step;
                sim.policy.on_read(step, addr, false);
            }
            r
        }
    }

    fn write(&mut self, addr: u32, width: Width, value: u64) -> Result<(), BusFault> {
        if is_mmr(addr) {
            let now = self.sim.borrow().policy.time();
            let r = {
                let mut sys = self.sys.borrow_mut();
                sys.timeline_mut().set_now(now);
                sys.write(addr, width, value)
            };
            self.route();
            let mut sim = self.sim.borrow_mut();
            let step = sim.step;
            sim.policy.on_write(step, true);
            r
        } else {
            self.sys.borrow_mut().write(addr, width, value)
        }
    }

    fn fetch(&mut self, addr: u32, width: Width) -> Result<u64, BusFault> {
        self.sys.borrow_mut().fetch(addr, width)
    }

    fn poll_irq(&mut self) -> Option<IrqLines> {
        self.sys.borrow_mut().poll_irq()
    }

    fn read_untraced(&mut self, addr: u32, width: Width) -> Result<u64, BusFault> {
        let now = self.sim.borrow().policy.time();
        let r = {
            let mut sys = self.sys.borrow_mut();
            sys.timeline_mut().set_now(now);
            sys.read_untraced(addr, width)
        };
        self.route();
        r
    }

    fn write_untraced(&mut self, addr: u32, width: Width, value: u64) -> Result<(), BusFault> {
        let now = self.sim.borrow().policy.time();
        let r = {
            let mut sys = self.sys.borrow_mut();
            sys.timeline_mut().set_now(now);
            sys.write_untraced(addr, width, value)
        };
        self.route();
        r
    }

    fn model_line(&mut self, line: &str) {
        self.sys.borrow_mut().model_line(line);
    }

    fn drain_ram_writes(&mut self, sink: &mut dyn FnMut(u32, &[u8])) {
        self.sys.borrow_mut().drain_ram_writes(sink);
    }

    /// The system bus's windows, less any that meet `0x4000_0000..0x4400_0000`: a read there
    /// tells the quantum policy (`read` above), which a host pointer would not. Stores into a
    /// window go unrecorded, as `SystemBus::write_checked` leaves them: the core that asked
    /// for the barrier checks them itself (`cpu_api::Bus::ram_windows`).
    fn ram_windows(&mut self, sink: &mut dyn FnMut(cpu_api::RamWindow)) {
        self.sys.borrow_mut().ram_windows(&mut |w| {
            let end = u64::from(w.base()) + u64::from(w.len());
            if end <= 0x4000_0000 || u64::from(w.base()) >= 0x4400_0000 {
                sink(w);
            }
        });
    }

    /// The system bus's epoch, with the top bit set: the windows are fewer than that bus's
    /// own, so a core that asks both must not take one set for the other (`cpu_api::Bus::ram_epoch`;
    /// the system bus's epochs stay below `1 << 63`).
    fn ram_epoch(&self) -> Option<u64> {
        self.sys.borrow().ram_epoch().map(|e| e | 1 << 63)
    }
}

/// The DMA device id and the bridge's gpio id are what the board needs to fire injections.
pub struct Ids {
    pub dma: DeviceId,
}
