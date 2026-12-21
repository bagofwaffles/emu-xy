//! Rewind ("time travel", `docs/frontend.md` "Rewind"): with `--rewind` the emulation
//! thread keeps a ring of checkpoints of the platform (`Platform::rewind_save`, every
//! [`RewindConfig::every_ns`] of guest time) and, after each, the log of what it did to the
//! platform since: the slices it ran (each to its guest-time limit), the inputs and the USB MIDI
//! it applied between them. The guest is deterministic (`CONTRIBUTING.md`, "Determinism"), so a
//! checkpoint restored and its log replayed reaches the same states at the same points:
//!
//! - `rewind SECONDS` (Ctrl+Shift+Left: one second) restores the latest checkpoint at or before
//!   the target time and replays its log, with the debugger's breakpoints and watchpoints
//!   lifted, to the last slice boundary at or before it, and pauses there;
//! - `reverse-continue` (`rc`) runs back to the last time a breakpoint or watchpoint was hit
//!   before now: the newest checkpoint's log is replayed with them armed, every stop before now
//!   noted (a stop changes nothing the guest does, `board::os`), and the replay done again to
//!   the last one; with none there, the checkpoint before, and so on. With none in the ring the
//!   guest is put back where it was;
//! - GDB's reverse step (`bs`, [`Engine::reverse_step`]) puts a core back one instruction: the
//!   log is replayed to the last quantum in which the core executed something before now (by
//!   the core's clock, which a replay repeats; its instruction count depends on how the
//!   translator got there), and from there the core is stepped to before that instruction.
//!
//! A log holds only what replays exactly. Steps (the debugger's and GDB's) are in it: from a
//! slice's end or a checkpoint they replay as the same steps; from a stop inside a slice, a
//! step that stays in the stopped quantum is the slice's own instruction and needs no entry. A
//! snapshot load, a replayed recording, GDB writing registers or memory, an input while a core
//! stands at a stop, or a step or a leave from a stop that went beyond the stopped quantum
//! close the log; the next slice or step starts a new checkpoint (one may be taken at a stop: the
//! suspended quantum is part of it).
//! Landing after a rewind drops the checkpoints after it and goes on recording from there.
//!
//! With `--rewind` off nothing here exists: no checkpoint, no log, the slices as before.

use std::collections::VecDeque;
use std::time::Instant;

use crate::debug::WatchStop;
use crate::platform::{Input, Platform, PlatformError, Saved};
use crate::runner::Engine;

/// The rewind ring's settings (`--rewind`, `--rewind-every-ms`, `--rewind-keep`, `--rewind-mb`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RewindConfig {
    /// Guest time between checkpoints, ns (default 500 ms).
    pub every_ns: u64,
    /// Checkpoints kept at most (default 20: ten seconds at the default spacing).
    pub keep: usize,
    /// Memory the ring may hold, bytes (default 1 GiB): the oldest checkpoints go first.
    pub budget: usize,
}

impl Default for RewindConfig {
    fn default() -> Self {
        RewindConfig {
            every_ns: 500_000_000,
            keep: 20,
            budget: 1 << 30,
        }
    }
}

/// The rewind ring against guest time, for the debugger's Timeline (`Status::timeline`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Timeline {
    /// The checkpoints' guest times, ns, oldest first.
    pub checkpoints: Vec<u64>,
    /// The breakpoint and watchpoint stops met since the oldest checkpoint, oldest first:
    /// (guest ns, position, [`Platform::rewind_position`]).
    pub hits: Vec<(u64, u64)>,
    /// Where the guest is, ns.
    pub now_ns: u64,
}

impl Timeline {
    /// The guest times it spans, ns: the oldest checkpoint to now (or the last stop, if
    /// later), at least 1 ns.
    pub fn span(&self) -> (u64, u64) {
        let start = self.checkpoints.first().copied().unwrap_or(self.now_ns);
        let end = self
            .hits
            .last()
            .map_or(self.now_ns, |h| h.0.max(self.now_ns))
            .max(start + 1);
        (start, end)
    }

    /// Where guest time `ns` is across it, 0 to 1.
    pub fn fraction(&self, ns: u64) -> f32 {
        let (a, b) = self.span();
        (ns.saturating_sub(a) as f64 / (b - a) as f64).clamp(0.0, 1.0) as f32
    }

    /// The guest time at `fx` across it (0 to 1).
    pub fn at(&self, fx: f32) -> u64 {
        let (a, b) = self.span();
        a + (f64::from(fx.clamp(0.0, 1.0)) * (b - a) as f64).round() as u64
    }

    /// The stop drawn nearest `fx`, within `room` of it (fractions of the width): what a
    /// click there goes to.
    pub fn hit_near(&self, fx: f32, room: f32) -> Option<(u64, u64)> {
        self.hits
            .iter()
            .map(|&h| ((self.fraction(h.0) - fx).abs(), h))
            .filter(|(d, _)| *d <= room)
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, h)| h)
    }
}

/// Stops the Timeline keeps at most (the newest).
const HITS_MAX: usize = 1024;

/// What the engine did to the platform after a checkpoint, in order.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Op {
    /// A slice: `Platform::step` to the guest-time `limit` (the platform's time plus the
    /// slice when it began). `end_ns` is where it ended; `stopped` when a breakpoint or a
    /// watchpoint ended it early (the next slice leaves the stop).
    Slice {
        limit: u64,
        end_ns: u64,
        stopped: bool,
    },
    /// An input applied.
    Input(Input),
    /// USB MIDI sent.
    UsbMidi(Vec<u8>),
    /// `core` stepped (`Platform::step_instruction`) until the platform's position was
    /// `to_pos`.
    Steps { core: usize, to_pos: u64 },
}

/// A checkpoint and the log after it.
struct Segment {
    saved: Saved,
    /// [`Platform::rewind_position`] at the checkpoint.
    pos: u64,
    ops: Vec<Op>,
    /// Where its log ends, when it has been closed or a newer checkpoint follows it.
    end_pos: Option<u64>,
    /// Each core's clock at the checkpoint (`Machine::core_cycles`), where there are cores.
    clocks: Vec<u64>,
}

/// The ring and its log (`Engine`'s, with `--rewind`).
pub struct Rewind {
    cfg: RewindConfig,
    segs: VecDeque<Segment>,
    /// The newest segment's log is being appended to.
    open: bool,
    /// The last op was a slice that ended at a stop, and the guest is still inside the quantum
    /// stopped: a replay with nothing armed runs through here. Otherwise, while the log is
    /// open, its replay ends exactly where the guest is.
    at_stop: bool,
    /// The next slice starts a new checkpoint, the log open or not, and there is no history on
    /// demand here (after the window's steps, forward or back).
    sealed: bool,
    /// Checkpoints taken, and their host time, for the report.
    pub taken: u64,
    pub save_secs: f64,
}

/// A debugger stop met in a replay.
#[derive(Clone, Copy, Debug)]
struct Met {
    /// The op it happened in.
    op: usize,
    /// Its rank among the replay's stops (0: the first).
    nth: usize,
    hit: Option<(usize, u32)>,
    watch: Option<WatchStop>,
    /// Met inside a step of another core, which had not moved yet: where that step began.
    within: Option<StepStart>,
}

/// Where a step begins.
#[derive(Clone, Copy, Debug)]
struct StepStart {
    pos: u64,
    /// The quantum it runs in, by count: the one under way, else the next.
    quantum: u64,
}

impl StepStart {
    fn of<P: Platform>(p: &P) -> StepStart {
        let mid = p.machine().is_some_and(|m| m.mid_quantum());
        StepStart {
            pos: p.rewind_position(),
            quantum: quanta_of(p) + u64::from(!mid),
        }
    }
}

/// How far a replay goes.
#[derive(Clone, Copy)]
enum Goal {
    /// The first `n` ops, no stop armed.
    Ops(usize),
    /// Every stop before `bound` (a position), noted; with `watch_at` a watched access just
    /// before `bound` too (the core stands there after the access).
    Search { bound: u64, watch_at: bool },
    /// To the stop of rank `nth`.
    Stop { nth: usize },
    /// Through the first op that brings core `core`'s clock to `clock`.
    Before { core: usize, clock: u64 },
    /// To the stop at position `pos` ([`Platform::rewind_position`]).
    At { pos: u64 },
    /// Every time core `core` is about to execute the instruction at `pc` before its clock is
    /// at `clock`, noted, or to the one of rank `nth`; that breakpoint alone is armed.
    Arrive {
        core: usize,
        pc: u32,
        clock: u64,
        nth: Option<usize>,
    },
}

/// What a replay met.
#[derive(Default)]
struct Replayed {
    met: Vec<Met>,
    /// The stop it ended at ([`Goal::Stop`]).
    landed: Option<Met>,
    /// A step that did not replay exactly ([`Platform::rewind_plain`]) ended it.
    inexact: bool,
    /// [`Goal::Before`]: the ops replayed before the one that brought the clock there.
    ops: usize,
    /// [`Goal::Before`]: the last of those in which the core executed something.
    active: Option<usize>,
}

/// What [`Engine::replay_to_before`] found in a segment.
enum Back {
    /// The core stands there: the segment's ops replayed whole, and the ops that lead on.
    There(usize, Vec<Op>),
    /// The core executed nothing in the segment before that time.
    Nothing,
    /// The segment's log does not lead to where it should.
    Gap,
}

impl Rewind {
    /// An empty ring.
    pub fn new(cfg: RewindConfig) -> Rewind {
        Rewind {
            cfg,
            segs: VecDeque::new(),
            open: false,
            at_stop: false,
            sealed: false,
            taken: 0,
            save_secs: 0.0,
        }
    }

    /// The checkpoints held.
    pub fn len(&self) -> usize {
        self.segs.len()
    }

    /// Whether it holds none.
    pub fn is_empty(&self) -> bool {
        self.segs.is_empty()
    }

    /// The memory the ring holds, bytes: the oldest checkpoint whole, the others what they do
    /// not share with the one before.
    pub fn bytes(&self) -> usize {
        let mut it = self.segs.iter();
        it.next().map_or(0, |s| s.saved.bytes) + it.map(|s| s.saved.new_bytes).sum::<usize>()
    }

    /// The checkpoints' guest times, oldest first.
    pub fn checkpoint_ns(&self) -> Vec<u64> {
        self.segs.iter().map(|s| s.saved.guest_ns).collect()
    }

    /// The guest time of the oldest checkpoint.
    pub fn oldest_ns(&self) -> Option<u64> {
        self.segs.front().map(|s| s.saved.guest_ns)
    }

    /// The log after the newest checkpoint ends here: what comes next is not recorded until a
    /// checkpoint is taken at the next slice or step.
    pub fn close(&mut self) {
        self.open = false;
        self.at_stop = false;
        self.sealed = false;
    }

    /// Everything goes (a reload: another platform).
    pub fn clear(&mut self) {
        self.segs.clear();
        self.close();
    }

    fn record(&mut self, op: Op) {
        if let (true, Some(s)) = (self.open, self.segs.back_mut()) {
            s.ops.push(op);
        }
    }

    /// An input applied: in the log, unless a core stands at a stop (inside a quantum, where a
    /// replay, running through the stop, would apply it later).
    pub fn input(&mut self, i: &Input) {
        if self.at_stop {
            self.close();
        }
        self.record(Op::Input(i.clone()));
    }

    /// USB MIDI sent: as an input.
    pub fn usb_midi(&mut self, m: &[u8]) {
        if self.at_stop {
            self.close();
        }
        self.record(Op::UsbMidi(m.to_vec()));
    }

    /// Whether a checkpoint is to be taken before a slice from `now`.
    fn due(&self, now: u64) -> bool {
        !self.open
            || self.sealed
            || self
                .segs
                .back()
                .is_none_or(|s| now >= s.saved.guest_ns + self.cfg.every_ns)
    }

    /// Take a checkpoint of `p` now; the oldest go while there are too many or they hold too
    /// much (the newest stays).
    fn checkpoint<P: Platform>(&mut self, p: &mut P) -> Result<(), PlatformError> {
        let t = Instant::now();
        let saved = p.rewind_save(self.segs.back().map(|s| &s.saved))?;
        self.save_secs += t.elapsed().as_secs_f64();
        self.taken += 1;
        let pos = p.rewind_position();
        if let Some(prev) = self.segs.back_mut() {
            prev.end_pos.get_or_insert(pos);
        }
        let clocks = (0..cores_of(p)).filter_map(|c| clock_of(p, c)).collect();
        self.segs.push_back(Segment {
            saved,
            pos,
            ops: Vec::new(),
            end_pos: None,
            clocks,
        });
        while self.segs.len() > self.cfg.keep.max(1)
            || (self.segs.len() > 1 && self.bytes() > self.cfg.budget)
        {
            self.segs.pop_front();
        }
        self.open = true;
        self.at_stop = false;
        self.sealed = false;
        Ok(())
    }

    /// A step of `core` came to position `to_pos`.
    fn stepped(&mut self, core: usize, to_pos: u64) {
        let Some(seg) = self.segs.back_mut().filter(|_| self.open) else {
            return;
        };
        match seg.ops.last_mut() {
            Some(Op::Steps { core: c, to_pos: p }) if *c == core => *p = to_pos,
            _ => seg.ops.push(Op::Steps { core, to_pos }),
        }
    }
}

/// The cores of the platform's machine (none without one).
fn cores_of<P: Platform>(p: &P) -> usize {
    p.machine().map_or(0, |m| m.core_count())
}

/// Core `core`'s clock (`Machine::core_cycles`): the same at the same point of every replay.
fn clock_of<P: Platform>(p: &P, core: usize) -> Option<u64> {
    let m = p.machine()?;
    (core < m.core_count()).then(|| m.core_cycles(bus::CoreId(core as u8)))
}

/// Core `core`'s instruction count (`Cpu::instructions`), to tell whether it executed anything
/// between two points of one replay. Not where it is: the translator's count of the same run
/// differs from replay to replay.
fn count_of<P: Platform>(p: &P, core: usize) -> u64 {
    p.machine()
        .and_then(|m| m.cpu(bus::CoreId(core as u8)).instructions())
        .unwrap_or(0)
}

/// Core `core`'s registers but its cycle counters (which count on while it sleeps).
fn regs_of<P: Platform>(p: &P, core: usize) -> Option<cpu_api::Regs> {
    let mut r = p.machine()?.cpu(bus::CoreId(core as u8)).regs().clone();
    (r.cycles, r.cycles2) = (0, 0);
    Some(r)
}

/// Whether core `core` waits in `IDLE`.
fn idle<P: Platform>(p: &P, core: usize) -> bool {
    p.machine()
        .is_some_and(|m| m.core_state(bus::CoreId(core as u8)) == bus::CoreState::Idle)
}

/// The most quanta, and then instructions, a reverse step goes forward from a slice boundary.
const REVERSE_STEPS_MAX: u64 = 4_000_000;

/// Quanta the platform's machine has started: a step that leaves the count alone stayed inside
/// the quantum it began in.
fn quanta_of<P: Platform>(p: &P) -> u64 {
    p.machine().map_or(0, |m| m.stats().quanta)
}

/// What a replay's slice or step put out, dropped.
fn drop_output<P: Platform>(p: &mut P) {
    p.pull_audio(&mut Vec::new());
    p.pull_midi_out(&mut Vec::new());
    p.pull_usb_midi(&mut Vec::new());
    let _ = p.take_message();
}

/// `secs` seconds as a guest-time span, ns.
pub fn secs_ns(secs: f64) -> u64 {
    (secs.max(0.0) * 1e9) as u64
}

impl<P: Platform> Engine<P> {
    /// Before a slice: a checkpoint when one is due (`--rewind`). A platform that cannot take
    /// one turns rewinding off, saying why.
    pub(crate) fn rewind_before_slice(&mut self) {
        let Some(r) = self.rewind.as_mut() else {
            return;
        };
        if !r.due(self.p.guest_ns()) {
            return;
        }
        if let Err(e) = r.checkpoint(&mut self.p) {
            self.status.message = format!("rewind off: {e}");
            self.rewind = None;
        }
    }

    /// After a slice to `limit`: in the log, or the log closed when it did not run as its
    /// replay would.
    pub(crate) fn rewind_after_slice(&mut self, limit: u64, stopped: bool) {
        let plain = self.p.rewind_plain();
        let end_ns = self.p.guest_ns();
        let Some(r) = self.rewind.as_mut() else {
            return;
        };
        if !plain {
            r.close();
            return;
        }
        r.record(Op::Slice {
            limit,
            end_ns,
            stopped,
        });
        r.at_stop = stopped;
    }

    /// One instruction of `core` (`Platform::step_instruction`), in the log: from a slice's end,
    /// a checkpoint or another step it replays as the same step; from a stop it is the stopped
    /// slice's own instruction, or, when it went beyond the stopped quantum (whose end a step
    /// does not see as a run does), the log closes after it. With the log closed a checkpoint is
    /// taken first. `seal`: the next slice starts a new checkpoint all the same.
    pub(crate) fn step_instruction(
        &mut self,
        core: usize,
        seal: bool,
    ) -> Result<Option<(usize, u32)>, PlatformError> {
        if self.rewind.as_ref().is_some_and(|r| !r.open) {
            if let Err(e) = self.rewind.as_mut().expect("on").checkpoint(&mut self.p) {
                self.status.message = format!("rewind off: {e}");
                self.rewind = None;
            }
        }
        let quanta = quanta_of(&self.p);
        let res = self.p.step_instruction(core);
        let pos = self.p.rewind_position();
        let same = quanta_of(&self.p) == quanta;
        if let Some(r) = self.rewind.as_mut() {
            match &res {
                // the slice's own instruction
                Ok(_) if r.at_stop && same => {}
                Ok(None) if !r.at_stop => r.stepped(core, pos),
                // beyond the stopped quantum, or cut short by another core's breakpoint
                _ => r.close(),
            }
            r.sealed = seal && r.open;
        }
        res
    }

    /// Something the log cannot replay happened (a snapshot load, GDB's writes).
    pub(crate) fn rewind_close(&mut self) {
        if let Some(r) = self.rewind.as_mut() {
            r.close();
        }
    }

    /// The ring, if rewinding is on.
    pub fn rewind(&self) -> Option<&Rewind> {
        self.rewind.as_ref()
    }

    /// Why a rewind cannot start now, if it cannot.
    fn rewind_refused(&self) -> Option<String> {
        match &self.rewind {
            None => Some("rewind: off (start the emulator with --rewind)".into()),
            Some(r) if r.is_empty() => Some("rewind: no checkpoint yet".into()),
            Some(_) if self.status.recording => {
                Some("rewind: stop the recording first (Ctrl+R)".into())
            }
            Some(_) => self
                .status
                .stopped
                .as_ref()
                .map(|s| format!("rewind: the platform stopped ({s})")),
        }
    }

    /// Arm (or with `on` false lift) the debugger's breakpoints and watchpoints on the
    /// platform, every core that has any.
    fn rewind_arm(&mut self, on: bool) {
        let mut cores: Vec<u8> = self
            .status
            .breaks
            .iter()
            .map(|b| b.0)
            .chain(self.status.watchpoints.iter().map(|w| w.core))
            .collect();
        cores.sort_unstable();
        cores.dedup();
        for c in cores {
            let (bps, wps): (Vec<u32>, Vec<_>) = if on {
                (
                    self.status
                        .breaks
                        .iter()
                        .filter(|b| b.0 == c)
                        .map(|b| b.1)
                        .collect(),
                    self.status
                        .watchpoints
                        .iter()
                        .filter(|w| w.core == c)
                        .copied()
                        .collect(),
                )
            } else {
                (Vec::new(), Vec::new())
            };
            let _ = self.p.set_breakpoints(usize::from(c), &bps);
            let _ = self.p.set_watchpoints(usize::from(c), &wps);
        }
    }

    /// Restore segment `i`'s checkpoint and replay its log toward `goal`, the debugger's
    /// breakpoints and watchpoints lifted (the caller lifts them) until op `arm_from`, armed
    /// from there (a core standing on a breakpoint there stops at once, as in a run that had
    /// it armed).
    ///
    /// From op `hook_from` the history capture's hooks are on ([`Platform::history_hooks`];
    /// `usize::MAX`: never).
    fn replay(
        &mut self,
        i: usize,
        goal: Goal,
        arm_from: usize,
        hook_from: usize,
    ) -> Result<Replayed, PlatformError> {
        let r = self.rewind.as_ref().expect("rewind on");
        let seg = &r.segs[i];
        self.p.rewind_load(&seg.saved)?;
        let ops = seg.ops.clone();
        let mut out = Replayed::default();
        let n = match goal {
            Goal::Ops(n) => n,
            _ => ops.len(),
        };
        let mut count = match goal {
            Goal::Before { core, .. } => count_of(&self.p, core),
            _ => 0,
        };
        for (j, op) in ops.iter().take(n).enumerate() {
            if j == arm_from {
                if let Goal::Arrive { core, pc, .. } = goal {
                    self.p.set_breakpoints(core, &[pc])?;
                } else {
                    self.rewind_arm(true);
                }
                self.p.rewind_landed(false);
            }
            if j == hook_from {
                self.p.history_hooks(true);
            }
            match op {
                Op::Input(i) => self.p.push_input(i.clone()),
                Op::UsbMidi(m) => self.p.push_usb_midi(m),
                Op::Slice { limit, .. } => loop {
                    let now = self.p.guest_ns();
                    if now >= *limit {
                        break;
                    }
                    self.p.step(limit - now)?;
                    drop_output(&mut self.p);
                    if !self.p.rewind_plain() {
                        out.inexact = true;
                        return Ok(out);
                    }
                    let hit = self.p.take_break();
                    let watch = self.p.take_watch();
                    if hit.is_none() && watch.is_none() {
                        break;
                    }
                    if self.replay_met(goal, &mut out, j, hit, watch, None) {
                        return Ok(out);
                    }
                },
                Op::Steps { core, to_pos } => {
                    // a run from here with the breakpoints armed would stop at once
                    if j == arm_from {
                        for c in 0..cores_of(&self.p) {
                            let hit = self.replay_on_break(goal, c);
                            if hit.is_some() && self.replay_met(goal, &mut out, j, hit, None, None)
                            {
                                return Ok(out);
                            }
                        }
                    }
                    // where the step under way began, and the other core to leave the
                    // breakpoint it just met first: one instruction, so that it meets the
                    // breakpoint again (a step lifts it for as long as the step lasts)
                    let (mut began, mut off) = (None, None);
                    while self.p.rewind_position() < *to_pos {
                        let began_at = *began.get_or_insert_with(|| StepStart::of(&self.p));
                        let who = off.take().unwrap_or(*core);
                        let other = self.p.step_instruction(who)?;
                        drop_output(&mut self.p);
                        let watch = self.p.take_watch();
                        let whole = who == *core
                            && other.is_none()
                            && watch.is_none_or(|w| usize::from(w.core) == *core);
                        let within = (!whole).then_some(began_at);
                        if watch.is_some()
                            && self.replay_met(goal, &mut out, j, None, watch, within)
                        {
                            return Ok(out);
                        }
                        // a step ends on a breakpoint without stopping at it
                        let on = if j >= arm_from && other.is_none() {
                            self.replay_on_break(goal, who)
                        } else {
                            None
                        };
                        let hit = other.or(on);
                        if hit.is_some() && self.replay_met(goal, &mut out, j, hit, None, within) {
                            return Ok(out);
                        }
                        if whole {
                            began = None;
                        } else {
                            off = hit.map(|h| h.0).filter(|c| c != core);
                        }
                    }
                }
            }
            if let Goal::Search { bound, .. } = goal {
                if self.p.rewind_position() >= bound {
                    break;
                }
            }
            if let Goal::Before { core, clock } | Goal::Arrive { core, clock, .. } = goal {
                if clock_of(&self.p, core).is_none_or(|c| c >= clock) {
                    return Ok(out);
                }
            }
            if let Goal::Before { core, .. } = goal {
                let n = count_of(&self.p, core);
                if n != count {
                    (count, out.active) = (n, Some(j));
                }
            }
            out.ops = j + 1;
        }
        Ok(out)
    }

    /// The breakpoint core `c` stands at, of those a replay toward `goal` has armed.
    fn replay_on_break(&self, goal: Goal, c: usize) -> Option<(usize, u32)> {
        let pc = self.p.machine()?.cpu(bus::CoreId(c as u8)).regs().pc;
        let on = match goal {
            Goal::Arrive { core, pc: at, .. } => (core, at) == (c, pc),
            _ => self.status.breaks.contains(&(c as u8, pc)),
        };
        on.then_some((c, pc))
    }

    /// A stop in a replay's op `op`: noted, or the one it goes to; whether the replay ends here.
    fn replay_met(
        &self,
        goal: Goal,
        out: &mut Replayed,
        op: usize,
        hit: Option<(usize, u32)>,
        watch: Option<WatchStop>,
        within: Option<StepStart>,
    ) -> bool {
        let met = Met {
            op,
            nth: out.met.len(),
            hit,
            watch,
            within,
        };
        let pos = self.p.rewind_position();
        let there = match goal {
            Goal::Search { bound, watch_at } => {
                if pos > bound || (pos == bound && !(watch_at && watch.is_some())) {
                    return true;
                }
                false
            }
            Goal::Stop { nth } => met.nth == nth,
            Goal::At { pos: at } => pos == at,
            Goal::Arrive {
                core, clock, nth, ..
            } => {
                if clock_of(&self.p, core).is_none_or(|c| c >= clock) {
                    return true;
                }
                nth == Some(met.nth)
            }
            _ => false,
        };
        if there {
            out.landed = Some(met);
        } else {
            out.met.push(met);
        }
        there
    }

    /// The guest is at stop `m` of segment `i`, met in a replay: recording goes on from there.
    fn rewind_keep_stop(&mut self, i: usize, m: &Met) {
        let r = self.rewind.as_ref().expect("rewind on");
        let steps = match r.segs[i].ops.get(m.op) {
            Some(Op::Steps { core, .. }) => Some(*core),
            _ => None,
        };
        let Some(core) = steps else {
            return self.rewind_keep(i, m.op + 1, true);
        };
        self.rewind_keep(i, m.op, false);
        let (pos, now, quantum) = (
            self.p.rewind_position(),
            self.p.guest_ns(),
            quanta_of(&self.p),
        );
        let r = self.rewind.as_mut().expect("rewind on");
        match m.within {
            None => r.stepped(core, pos),
            // the steps before it, then a slice's stop in the quantum they had come to
            Some(w) if w.quantum == quantum => {
                r.stepped(core, w.pos);
                r.record(Op::Slice {
                    limit: now + 1,
                    end_ns: now,
                    stopped: true,
                });
                r.at_stop = true;
            }
            Some(_) => r.close(),
        }
    }

    /// The guest is at segment `i` with `ops` of its log replayed: the rest of the log and the
    /// newer checkpoints go, recording goes on from here.
    fn rewind_keep(&mut self, i: usize, ops: usize, at_stop: bool) {
        let r = self.rewind.as_mut().expect("rewind on");
        r.segs.truncate(i + 1);
        let s = &mut r.segs[i];
        s.ops.truncate(ops);
        s.end_pos = None;
        r.open = true;
        r.at_stop = at_stop;
        r.sealed = false;
        // the stops after here are another history's
        let pos = self.p.rewind_position();
        self.hits.retain(|h| h.1 <= pos);
    }

    /// A stop at a breakpoint or watchpoint, for the Timeline.
    pub(crate) fn rewind_hit(&mut self) {
        if self.rewind.is_none() {
            return;
        }
        let h = (self.p.guest_ns(), self.p.rewind_position());
        if self.hits.last() != Some(&h) {
            self.hits.push(h);
        }
        if self.hits.len() > HITS_MAX {
            self.hits.remove(0);
        }
    }

    /// The Timeline as of now (`--rewind`): the checkpoints, the stops since the oldest, now.
    pub(crate) fn timeline(&mut self) -> Option<Timeline> {
        let r = self.rewind.as_ref()?;
        let oldest = r.oldest_ns().unwrap_or(0);
        self.hits.retain(|h| h.0 >= oldest);
        Some(Timeline {
            checkpoints: r.checkpoint_ns(),
            hits: self.hits.clone(),
            now_ns: self.p.guest_ns(),
        })
    }

    /// Show where the guest landed.
    fn rewind_landed_status(&mut self, at: Option<&Met>) {
        self.status.paused = true;
        self.status.hit = at.and_then(|m| m.hit).map(|(c, pc)| (c as u8, pc));
        self.status.watch_hit = at.and_then(|m| m.watch);
        self.status.guest_ns = self.p.guest_ns();
        self.status.power = self.p.power();
        self.resampler = None;
    }

    /// `rewind SECONDS`: back to the last slice boundary at or before `secs` of guest time
    /// ago (no further than the oldest checkpoint), paused there.
    pub(crate) fn rewind_by(&mut self, secs: f64) {
        let now = self.p.guest_ns();
        // further back than the run: as far as the ring goes
        let short = secs_ns(secs) > now;
        self.rewind_to(now.saturating_sub(secs_ns(secs)), short);
    }

    /// The Timeline's click and `goto TIME`: back to guest time `ns` as `rewind` goes (the last
    /// slice boundary at or before it), or with `pos` to the stop recorded there, paused at
    /// it as at a breakpoint (as `rc` lands; the time's landing when the replay does not meet
    /// it, its breakpoint or watchpoint deleted since).
    pub(crate) fn goto(&mut self, ns: u64, pos: Option<u64>) {
        if let Some(why) = self.rewind_refused() {
            self.status.message = why;
            return;
        }
        let now = self.p.guest_ns();
        if ns >= now && pos.is_none_or(|p| p >= self.p.rewind_position()) {
            self.status.message = format!(
                "goto: {:.6} s is not before now ({:.6} s): the ring holds the past only",
                ns as f64 / 1e9,
                now as f64 / 1e9
            );
            return;
        }
        if let Some(pos) = pos {
            if self.goto_stop(ns, pos) {
                return;
            }
        }
        self.rewind_to(ns, false);
    }

    /// To the stop at position `pos`, met at guest time `ns`; whether it got there.
    fn goto_stop(&mut self, ns: u64, pos: u64) -> bool {
        let t0 = Instant::now();
        let r = self.rewind.as_ref().expect("rewind on");
        let Some(i) = r.segs.iter().rposition(|s| s.pos <= pos) else {
            return false;
        };
        let ops = &r.segs[i].ops;
        // the slice that ended at the stop, and the stopped slices before it (a replay with
        // nothing armed would run through those), armed from the first of them
        let stopped = |op: &Op| matches!(op, Op::Slice { stopped: true, .. });
        let Some(j) = ops
            .iter()
            .position(|op| matches!(op, Op::Slice { end_ns, .. } if *end_ns >= ns))
        else {
            return false;
        };
        let from = ops[..j]
            .iter()
            .rposition(|op| !stopped(op))
            .map_or(0, |k| k + 1);
        let here = match self.p.rewind_save(r.segs.back().map(|s| &s.saved)) {
            Ok(s) => s,
            Err(_) => return false,
        };
        self.rewind_arm(false);
        let res = self.replay(i, Goal::At { pos }, from, usize::MAX);
        match res {
            Ok(Replayed {
                landed: Some(m), ..
            }) => {
                self.rewind_arm(true);
                self.p.rewind_landed(true);
                self.rewind_keep_stop(i, &m);
                self.rewind_landed_status(Some(&m));
                self.status.message = format!(
                    "goto: the stop at {:.6} s ({} ms)",
                    self.p.guest_ns() as f64 / 1e9,
                    t0.elapsed().as_millis()
                );
                true
            }
            Ok(_) => {
                self.rewind_arm(true);
                // not met again: back to where it was, then the time's landing
                if let Err(e) = self.p.rewind_load(&here) {
                    self.rewind_failed(e);
                    return true;
                }
                false
            }
            Err(e) => {
                self.rewind_arm(true);
                self.rewind_failed(e);
                true
            }
        }
    }

    /// Back to the last slice boundary at or before guest time `target` (no further than the
    /// oldest checkpoint), paused there. `short`: the target was clamped at the run's start
    /// (the message says the oldest point was kept).
    fn rewind_to(&mut self, target: u64, short: bool) {
        if let Some(why) = self.rewind_refused() {
            self.status.message = why;
            return;
        }
        let t0 = Instant::now();
        let now = self.p.guest_ns();
        let r = self.rewind.as_ref().expect("rewind on");
        let i = r
            .segs
            .iter()
            .rposition(|s| s.saved.guest_ns <= target)
            .unwrap_or(0);
        let seg = &r.segs[i];
        // land after the last slice that ended at or before the target and not at a stop
        let n = seg
            .ops
            .iter()
            .rposition(
                |op| matches!(op, Op::Slice { end_ns, stopped: false, .. } if *end_ns <= target),
            )
            .map_or(0, |k| k + 1);
        self.rewind_arm(false);
        let res = self.replay(i, Goal::Ops(n), usize::MAX, usize::MAX);
        self.rewind_arm(true);
        self.p.rewind_landed(false);
        match res {
            Ok(_) => {
                self.rewind_keep(i, n, false);
                self.rewind_landed_status(None);
                let to = self.p.guest_ns();
                self.status.message = format!(
                    "rewound {:.3} s to {:.3} s ({} ms replayed in {} ms){}",
                    (now - to) as f64 / 1e9,
                    to as f64 / 1e9,
                    (to - self.rewind.as_ref().expect("on").segs[i].saved.guest_ns) / 1_000_000,
                    t0.elapsed().as_millis(),
                    if target < to || short {
                        " (the oldest point kept)"
                    } else {
                        ""
                    }
                );
            }
            Err(e) => self.rewind_failed(e),
        }
    }

    /// A replay failed: the platform's state is not one the log knows.
    fn rewind_failed(&mut self, e: PlatformError) {
        self.status.stopped = Some(format!("rewind: {e}"));
        self.status.message = format!("rewind: {e}");
        if let Some(r) = self.rewind.as_mut() {
            r.clear();
        }
    }

    /// GDB's `bs`: core `core` back one instruction, to where it was about to execute the last
    /// one, as a breakpoint on it stops (the other core where the schedule has it then). Paused
    /// there. That is found in the newest segment in which the core executed something before
    /// now ([`Engine::replay_to_before`]). Returns whether it moved: not when the ring goes back
    /// no further or the platform has no such core.
    pub(crate) fn reverse_step(&mut self, core: usize) -> bool {
        if let Some(why) = self.rewind_refused() {
            self.status.message = why;
            return false;
        }
        let t0 = Instant::now();
        let Some(clock) = clock_of(&self.p, core) else {
            self.status.message = format!("reverse-step: no core {core}");
            return false;
        };
        let now = regs_of(&self.p, core);
        let mut until = self.p.rewind_position();
        let r = self.rewind.as_ref().expect("rewind on");
        let here = match self.p.rewind_save(r.segs.back().map(|s| &s.saved)) {
            Ok(s) => s,
            Err(e) => {
                self.status.message = format!("reverse-step: {e}");
                return false;
            }
        };
        let starts: Vec<(u64, bool)> = r
            .segs
            .iter()
            .map(|s| (s.pos, s.clocks.get(core).is_some_and(|&c| c < clock)))
            .collect();
        self.rewind_arm(false);
        let mut res = Ok(None);
        let mut why = "the oldest checkpoint is the furthest back";
        for (i, &(pos, before)) in starts.iter().enumerate().rev() {
            if before {
                match self.replay_to_before(i, core, clock, until) {
                    Ok(Back::Nothing) => {}
                    Ok(Back::There(k, more)) => {
                        res = Ok(Some((i, k, more)));
                        break;
                    }
                    Ok(Back::Gap) => {
                        why = "what was done before here is not in the log";
                        break;
                    }
                    Err(e) => {
                        res = Err(e);
                        break;
                    }
                }
            }
            until = pos;
        }
        let last = self.rewind.as_ref().map_or(0, |r| r.segs.len() - 1);
        if let Ok(Some((i, ..))) = res.as_ref().map(|r| r.as_ref().filter(|r| r.0 == last)) {
            // one step from there comes back to now: the replay repeated the run (in the newest
            // segment; GDB's writes start a new one, and going back over one does not come back)
            match self.one_step_to(*i, core, clock, now.as_ref()) {
                Ok(true) => {}
                Ok(false) => {
                    res = Ok(None);
                    why = "the replay did not come back to where the core is (the run did not \
                           repeat)";
                }
                Err(e) => res = Err(e),
            }
        }
        self.rewind_arm(true);
        match res {
            Ok(Some((i, k, more))) => {
                self.p.rewind_landed(true);
                self.rewind_keep(i, k, false);
                let window = !self.gdb_attached();
                let r = self.rewind.as_mut().expect("on");
                r.at_stop = matches!(more.last(), Some(Op::Slice { stopped: true, .. }));
                for op in more {
                    r.record(op);
                }
                // as after the window's step
                r.sealed = window;
                self.rewind_landed_status(None);
                let pc = self
                    .p
                    .machine()
                    .map_or(0, |m| m.cpu(bus::CoreId(core as u8)).regs().pc);
                self.status.message = format!(
                    "reverse-step: core {core} back one instruction, at {pc:08x} ({} ms)",
                    t0.elapsed().as_millis()
                );
                true
            }
            Ok(None) => {
                if let Err(e) = self.p.rewind_load(&here) {
                    self.rewind_failed(e);
                    return false;
                }
                self.status.message = format!("reverse-step: {why}");
                false
            }
            Err(e) => {
                self.rewind_failed(e);
                false
            }
        }
    }

    /// The guest stands at stop `m` of segment `i`, after the watched access `w`: back to where
    /// that core was about to make it. `None`: not met again.
    fn replay_before_access(
        &mut self,
        i: usize,
        m: &Met,
        w: &WatchStop,
    ) -> Result<Option<Met>, PlatformError> {
        let core = usize::from(w.core);
        let Some(clock) = clock_of(&self.p, core) else {
            return Ok(None);
        };
        // the last time it came to that instruction before now
        let now = regs_of(&self.p, core);
        let mut nth = None;
        for _ in 0..2 {
            self.rewind_arm(false);
            let goal = Goal::Arrive {
                core,
                pc: w.pc,
                clock,
                nth,
            };
            let r = self.replay(i, goal, m.op, usize::MAX);
            // that breakpoint, whether the debugger has any or not
            self.p.set_breakpoints(core, &[])?;
            let r = r?;
            if let Some(b) = r.landed {
                // that instruction, and no later one, brought the core to where it was
                let made = self.one_step_to(i, core, clock, now.as_ref())?;
                return Ok(made.then_some(b));
            }
            nth = r.met.last().map(|b| b.nth);
            if nth.is_none() {
                break;
            }
        }
        Ok(None)
    }

    /// Whether one instruction of core `core` from here brings it to `regs` (its cycle counters
    /// aside) at its clock `clock` or before (asleep after an `IDLE` its clock runs on): the
    /// check that a replay repeated the run, which it does not where a restore is not exact
    /// (the timed tier, [`Engine::reverse_step`]'s message says so). Segment
    /// `i`'s checkpoint the base of the copy it comes back from.
    fn one_step_to(
        &mut self,
        i: usize,
        core: usize,
        clock: u64,
        regs: Option<&cpu_api::Regs>,
    ) -> Result<bool, PlatformError> {
        let seg = &self.rewind.as_ref().expect("rewind on").segs[i];
        let there = self.p.rewind_save(Some(&seg.saved))?;
        let ran = self.p.step_instruction(core);
        let _ = self.p.take_watch();
        drop_output(&mut self.p);
        // or asleep after an `IDLE`, woken since by an interrupt (the step that left the sleep
        // went on into its handler)
        let made = ran.is_ok()
            && clock_of(&self.p, core).is_some_and(|c| c <= clock)
            && (regs_of(&self.p, core).as_ref() == regs || idle(&self.p, core));
        self.p.rewind_load(&there)?;
        Ok(made)
    }

    /// Replay segment `i`, nothing armed, to where core `core` is about to execute the last
    /// instruction it ended at or before its clock was `clock`. `until`: the position its whole
    /// log leads to.
    fn replay_to_before(
        &mut self,
        i: usize,
        core: usize,
        clock: u64,
        until: u64,
    ) -> Result<Back, PlatformError> {
        let goal = Goal::Before { core, clock };
        let r = self.replay(i, goal, usize::MAX, usize::MAX)?;
        let all = r.ops == self.rewind.as_ref().expect("rewind on").segs[i].ops.len();
        if r.inexact || (all && self.p.rewind_position() != until) {
            return Ok(Back::Gap);
        }
        // in the op that comes to that time, or else the last before it that has any
        for j in (!all).then_some(r.ops).into_iter().chain(r.active) {
            if let Some(more) = self.replay_within(i, j, core, clock)? {
                return Ok(Back::There(j, more));
            }
        }
        Ok(Back::Nothing)
    }

    /// [`Engine::replay_to_before`] in op `j` of segment `i`: the ops that lead there from the
    /// op's start, or `None` when the core executed nothing in it before that time. The op is
    /// run as it was, quantum by quantum (or step by step), and the core stepped only inside
    /// the last quantum it executed something in.
    fn replay_within(
        &mut self,
        i: usize,
        j: usize,
        core: usize,
        clock: u64,
    ) -> Result<Option<Vec<Op>>, PlatformError> {
        self.replay(i, Goal::Ops(j), usize::MAX, usize::MAX)?;
        let seg = &self.rewind.as_ref().expect("rewind on").segs[i];
        let (by, end) = match seg.ops.get(j) {
            Some(Op::Steps { core, to_pos }) => (Some(*core), *to_pos),
            Some(Op::Slice { limit, .. }) => (None, *limit),
            _ => return Ok(None),
        };
        let mark = self.p.rewind_save(Some(&seg.saved))?;
        // the last two quanta (or steps) the core executed something in: how many come before,
        // where they end, the core's clock after it and how much it counted. The last of all
        // may have begun before that time and the core only run after it.
        let mut found: [Option<(u64, u64, u64, u64)>; 2] = [None, None];
        let mut units = 0;
        let mut count = count_of(&self.p, core);
        while units < REVERSE_STEPS_MAX {
            let start_ns = self.p.guest_ns();
            let ran = match by {
                Some(_) if self.p.rewind_position() >= end => break,
                None if start_ns >= end => break,
                Some(c) => self.p.step_instruction(c).map(|_| ()),
                // to the end of one quantum
                None => self.p.step(1),
            };
            let _ = self.p.take_watch();
            drop_output(&mut self.p);
            let at = clock_of(&self.p, core).unwrap_or(u64::MAX);
            let n = count_of(&self.p, core);
            // (a run that failed went beyond now)
            if n != count || ran.is_err() {
                let ran = n.wrapping_sub(count);
                found = [Some((units, start_ns, at.min(clock), ran)), found[0]];
            }
            if ran.is_err() || at >= clock {
                break;
            }
            count = n;
            units += 1;
        }
        for (units, start_ns, bound, ran) in found.into_iter().flatten() {
            self.p.rewind_load(&mark)?;
            let mut more = Vec::new();
            match by {
                Some(c) if units > 0 => {
                    for _ in 0..units {
                        self.p.step_instruction(c)?;
                        let _ = self.p.take_watch();
                    }
                    let to_pos = self.p.rewind_position();
                    more.push(Op::Steps { core: c, to_pos });
                }
                None if units > 0 => {
                    let now = self.p.guest_ns();
                    if start_ns > now {
                        self.p.step(start_ns - now)?;
                    }
                    more.push(Op::Slice {
                        limit: start_ns,
                        end_ns: start_ns,
                        stopped: false,
                    });
                }
                _ => {}
            }
            drop_output(&mut self.p);
            // the instructions from here that ended at or before that time
            let start = self.p.rewind_save(Some(&mark))?;
            let count = count_of(&self.p, core);
            let mut steps = 0;
            while steps < REVERSE_STEPS_MAX {
                let ok = self.p.step_instruction(core).is_ok();
                let _ = self.p.take_watch();
                let at = clock_of(&self.p, core).unwrap_or(u64::MAX);
                if !ok || at > bound {
                    break;
                }
                steps += 1;
                // asleep it has no more of this quantum, and a step would wait for its wake
                let done = by.is_none() || count_of(&self.p, core).wrapping_sub(count) >= ran;
                if at == bound || (done && idle(&self.p, core)) {
                    break;
                }
            }
            if steps == 0 {
                continue;
            }
            self.p.rewind_load(&start)?;
            for _ in 1..steps {
                self.p.step_instruction(core)?;
                let _ = self.p.take_watch();
            }
            drop_output(&mut self.p);
            if steps > 1 {
                let to_pos = self.p.rewind_position();
                match more.last_mut() {
                    Some(Op::Steps { core: c, to_pos: p }) if *c == core => *p = to_pos,
                    _ => more.push(Op::Steps { core, to_pos }),
                }
            }
            self.replay_to_stop(core, &mark, &mut more)?;
            return Ok(Some(more));
        }
        Ok(None)
    }

    /// On to where core `core` is about to execute the next instruction, as a breakpoint there
    /// stops: its last one may have ended its turn, and what the other core did before its next
    /// turn is not undone with that instruction (its breakpoints there would be missed going
    /// back). A slice's stop, added to `more` as one.
    fn replay_to_stop(
        &mut self,
        core: usize,
        mark: &Saved,
        more: &mut Vec<Op>,
    ) -> Result<(), PlatformError> {
        let count = count_of(&self.p, core);
        let after = self.p.rewind_save(Some(mark))?;
        let (pos, now) = (self.p.rewind_position(), self.p.guest_ns());
        let pc = self
            .p
            .machine()
            .map_or(0, |m| m.cpu(bus::CoreId(core as u8)).regs().pc);
        self.p.set_breakpoints(core, &[pc])?;
        self.p.rewind_landed(false);
        let ran = self.p.step(1);
        self.p.set_breakpoints(core, &[])?;
        ran?;
        drop_output(&mut self.p);
        let hit = self.p.take_break().is_some();
        let _ = self.p.take_watch();
        if !hit || count_of(&self.p, core) != count {
            // an interrupt came first: after its last instruction it is
            self.p.rewind_load(&after)?;
        } else if self.p.rewind_position() != pos {
            more.push(Op::Slice {
                limit: now + 1,
                end_ns: self.p.guest_ns(),
                stopped: true,
            });
        }
        Ok(())
    }

    /// `reverse-continue`: back to the last stop at one of the debugger's breakpoints or
    /// watchpoints before now, paused there. With none in the ring the guest stays where it
    /// is. Returns whether it moved.
    ///
    /// `before` (GDB's `bc`): a watched access is met going back over it, so the guest stands
    /// before the instruction that made it, its memory as it was; the access the core has just
    /// made counts. Otherwise (the window's `rc`) it stands where the run stopped, after it.
    pub(crate) fn reverse_continue(&mut self, before: bool) -> bool {
        if let Some(why) = self.rewind_refused() {
            self.status.message = why;
            return false;
        }
        if self.status.breaks.is_empty() && self.status.watchpoints.is_empty() {
            self.status.message = "reverse-continue: no breakpoint or watchpoint set".into();
            return false;
        }
        let t0 = Instant::now();
        let now_pos = self.p.rewind_position();
        let now_ns = self.p.guest_ns();
        // where the guest is, to come back to when nothing is found
        let here = {
            let r = self.rewind.as_ref().expect("rewind on");
            match self.p.rewind_save(r.segs.back().map(|s| &s.saved)) {
                Ok(s) => s,
                Err(e) => {
                    self.status.message = format!("reverse-continue: {e}");
                    return false;
                }
            }
        };
        let last = self.rewind.as_ref().expect("on").segs.len() - 1;
        // newest first; in a segment the stops are looked for over the last few slices first
        // (the replay to there runs with none armed, as fast as a plain run), then further
        // back, then over the whole of it
        self.rewind_arm(false);
        for i in (0..=last).rev() {
            let seg = &self.rewind.as_ref().expect("on").segs[i];
            let bound = seg.end_pos.unwrap_or(now_pos).min(now_pos);
            if seg.pos >= bound && i != last {
                continue;
            }
            let n = seg.ops.len();
            let mut froms = vec![n.saturating_sub(8), n.saturating_sub(128), 0];
            froms.dedup();
            let mut found = None;
            for (k, &from) in froms.iter().enumerate() {
                if k > 0 && froms[k - 1] == 0 {
                    break;
                }
                let goal = Goal::Search {
                    bound,
                    watch_at: before || i != last,
                };
                match self.replay(i, goal, from, usize::MAX) {
                    Ok(r) => {
                        if let Some(m) = r.met.last() {
                            found = Some((from, *m));
                            break;
                        }
                    }
                    Err(e) => {
                        self.rewind_failed(e);
                        return false;
                    }
                }
                self.rewind_arm(false);
            }
            let Some((from, m)) = found else { continue };
            self.rewind_arm(false);
            let landed = match self.replay(i, Goal::Stop { nth: m.nth }, from, usize::MAX) {
                Ok(r) => r.landed,
                Err(e) => {
                    self.rewind_failed(e);
                    return false;
                }
            };
            let Some(m) = landed else {
                // the second replay did not meet it again: not deterministic
                self.rewind_failed(PlatformError::Failed(
                    "the replay did not meet the stop again".into(),
                ));
                return false;
            };
            let mut at = m;
            if let (true, Some(w)) = (before, m.watch) {
                match self.replay_before_access(i, &m, &w) {
                    Ok(Some(b)) => at = b,
                    // made by something other than one instruction of the core's (the ROM
                    // model): back over it as a reverse step goes
                    Ok(None) => {
                        let goal = Goal::Stop { nth: m.nth };
                        if let Err(e) = self.replay(i, goal, from, usize::MAX) {
                            self.rewind_failed(e);
                            return false;
                        }
                        self.rewind_arm(true);
                        self.rewind_keep_stop(i, &m);
                        let moved = self.reverse_step(usize::from(w.core));
                        self.status.watch_hit = m.watch.filter(|_| moved);
                        return moved;
                    }
                    Err(e) => {
                        self.rewind_failed(e);
                        return false;
                    }
                }
            }
            self.rewind_arm(true);
            self.p.rewind_landed(true);
            self.rewind_keep_stop(i, &at);
            self.rewind_landed_status(Some(&m));
            let what = match (m.hit, m.watch) {
                (Some((c, pc)), _) => format!("breakpoint: core {c} at {pc:08x}"),
                (None, Some(w)) => crate::runner::watch_text(&w),
                _ => "a stop".into(),
            };
            self.status.message = format!(
                "reverse-continue: {what}, at {:.6} s ({:.6} s back, found in {} ms)",
                self.p.guest_ns() as f64 / 1e9,
                now_ns.saturating_sub(self.p.guest_ns()) as f64 / 1e9,
                t0.elapsed().as_millis()
            );
            return true;
        }
        self.rewind_arm(true);
        // nothing: back to where it was
        if let Err(e) = self.p.rewind_load(&here) {
            self.rewind_failed(e);
            return false;
        }
        let oldest = self
            .rewind
            .as_ref()
            .and_then(Rewind::oldest_ns)
            .unwrap_or(0);
        self.status.message = format!(
            "reverse-continue: no breakpoint or watchpoint hit back to {:.3} s (the oldest \
             checkpoint); the guest stays at {:.3} s",
            oldest as f64 / 1e9,
            now_ns as f64 / 1e9
        );
        false
    }
}

/// The ops replayed with the history's hooks on, first, then wider while a core's ring is not
/// full ([`Engine::history_here`]): each is the interpreter's speed.
const HISTORY_TAILS: [usize; 3] = [2, 16, 128];

/// What [`Engine::history_here`] found.
struct Captured {
    /// The pcs each core's ring holds.
    held: Vec<usize>,
    /// The ops replayed with the hooks on.
    ops: usize,
    /// Where they start, guest ns.
    from_ns: u64,
}

impl<P: Platform> Engine<P> {
    /// The history on demand (`docs/frontend.md` "History"): with `--rewind` and without
    /// `--history`, "how did I get here" at a stop or a pause. The newest checkpoint's log is
    /// replayed to the guest's position now, its last ops with the interpreter's `insn` hook
    /// on each core ([`Platform::history_start`]); the replay must reach the identical state
    /// ([`Platform::rewind_same`] against a checkpoint taken first), then that checkpoint is
    /// put back. Returns what to say: how many instructions, or why there are none.
    pub(crate) fn history_here(&mut self) -> Result<String, String> {
        let t0 = Instant::now();
        let Some(r) = self.rewind.as_ref() else {
            return Err("history: needs --rewind".into());
        };
        if !r.open || r.sealed || r.segs.is_empty() {
            return Err(
                "history: none here (the log was cut since the last checkpoint: a step, a \
                 snapshot load or a leave that ran on; it comes back at the next stop)"
                    .into(),
            );
        }
        let i = r.segs.len() - 1;
        let ops = &r.segs[i].ops;
        let n = ops.len();
        let stopped = |op: &Op| matches!(op, Op::Slice { stopped: true, .. });
        let at_stop = ops.last().is_some_and(stopped);
        // the stopped slices at the log's end: a replay with nothing armed would run through
        // the stop now, so the stops are armed from the first of them
        let chain = if at_stop {
            ops.iter().rposition(|op| !stopped(op)).map_or(0, |k| k + 1)
        } else {
            n
        };
        let since_ns = r.segs[i].saved.guest_ns;
        let pos = self.p.rewind_position();
        let here = match self.p.rewind_save(Some(&r.segs[i].saved)) {
            Ok(s) => s,
            Err(e) => return Err(format!("history: {e}")),
        };
        let mut result = Err("history: the replay did not reach this state".to_string());
        for (t, &tail) in HISTORY_TAILS.iter().enumerate() {
            let from = n.saturating_sub(tail).min(chain);
            if let Err(e) = self.p.history_start(crate::history::SHOWN) {
                result = Err(format!("history: {e}"));
                break;
            }
            self.p.history_hooks(false);
            self.rewind_arm(false);
            let (goal, arm_from) = if at_stop {
                (Goal::At { pos }, from)
            } else {
                (Goal::Ops(n), usize::MAX)
            };
            let res = self.replay(i, goal, arm_from, from);
            self.p.history_hooks(false);
            let reached = match &res {
                Ok(r) => !r.inexact && (!at_stop || r.landed.is_some()),
                Err(_) => false,
            };
            if !reached
                || self.p.rewind_position() != pos
                || self.p.rewind_same(&here) != Some(true)
            {
                result = Err("history: the replay did not reach this state".into());
                break;
            }
            let held = self.p.history_held();
            let full = held.iter().all(|&k| k >= crate::history::SHOWN);
            let seg_ops = &self.rewind.as_ref().expect("on").segs[i].ops;
            result = Ok(Captured {
                held,
                ops: n - from,
                from_ns: ops_ns(seg_ops, from).unwrap_or(since_ns),
            });
            if full || from == 0 || t + 1 == HISTORY_TAILS.len() {
                break;
            }
        }
        self.rewind_arm(true);
        // the state the guest had, exactly (the replay reached it, or the message says not)
        if let Err(e) = self.p.rewind_load(&here) {
            self.rewind_failed(e);
            return Err("history: the guest could not be put back".into());
        }
        match result {
            Ok(c) => {
                let held: Vec<String> = c.held.iter().map(usize::to_string).collect();
                Ok(format!(
                    "history: {} instructions, replayed from the checkpoint at {:.3} s (the \
                     hook from {:.3} s) in {} ms",
                    held.join(" + "),
                    since_ns as f64 / 1e9,
                    c.from_ns as f64 / 1e9,
                    t0.elapsed().as_millis()
                ) + if c.ops == 0 { " (none since)" } else { "" })
            }
            Err(e) => {
                self.p.history_drop();
                Err(e)
            }
        }
    }
}

impl<P: Platform> Engine<P> {
    /// At a publish while the debugger's view is asked for: the history on demand for where
    /// the guest stands, once per position, when it is paused, `--rewind` is on, `--history`
    /// off and GDB not attached; the captured one dropped once the guest is elsewhere.
    pub(crate) fn history_due(&mut self) {
        let pos = self.p.rewind_position();
        if self.demand.is_some_and(|d| d != pos) {
            self.p.history_drop();
            self.demand = None;
        }
        if self.rewind.is_none()
            || self.gdb_attached()
            || !self.status.paused
            || self.status.stopped.is_some()
            || !self.p.history_capturable()
            || self.demand_tried == Some(pos)
        {
            return;
        }
        self.demand_tried = Some(pos);
        let (ok, msg) = match self.history_here() {
            Ok(m) => (true, m),
            Err(m) => (false, m),
        };
        if ok {
            self.demand = Some(self.p.rewind_position());
        }
        // after what the stop said, in place of an earlier capture's words
        let m = &self.status.message;
        let base = match m.find("history: ") {
            Some(i) => m[..i].trim_end_matches("; "),
            None => m,
        };
        self.status.message = if base.is_empty() {
            msg
        } else {
            format!("{base}; {msg}")
        };
    }

    /// The guest runs on: a captured history is no longer where it is.
    pub(crate) fn history_running(&mut self) {
        if self.demand.take().is_some() {
            self.p.history_drop();
        }
        self.demand_tried = None;
    }
}

/// Where op `from` of `ops` starts: the end of the slice before it, if one is.
fn ops_ns(ops: &[Op], from: usize) -> Option<u64> {
    ops[..from.min(ops.len())]
        .iter()
        .rev()
        .find_map(|op| match op {
            Op::Slice { end_ns, .. } => Some(*end_ns),
            _ => None,
        })
}
