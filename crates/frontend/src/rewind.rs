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
//!   log is replayed to the last slice boundary before the core had executed one instruction
//!   fewer than now (each checkpoint holds the cores' instruction counts), and from there that
//!   core is stepped to the count.
//!
//! A log holds only what replays exactly. A debugger step, a snapshot load, a replayed
//! recording, GDB writing registers or memory, an input while a core stands at a stop, or a
//! leave from a breakpoint that went beyond the stopped quantum close the log; the next slice
//! starts a new checkpoint (one may be taken at a stop: the suspended quantum is part of it).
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
}

/// A checkpoint and the log after it.
struct Segment {
    saved: Saved,
    /// [`Platform::rewind_position`] at the checkpoint.
    pos: u64,
    ops: Vec<Op>,
    /// Where its log ends, when it has been closed or a newer checkpoint follows it.
    end_pos: Option<u64>,
    /// Each core's instruction count at the checkpoint (`Cpu::instructions`), where known.
    insns: Vec<Option<u64>>,
}

/// The ring and its log (`Engine`'s, with `--rewind`).
pub struct Rewind {
    cfg: RewindConfig,
    segs: VecDeque<Segment>,
    /// The newest segment's log is being appended to.
    open: bool,
    /// The last op was a slice that ended at a stop.
    at_stop: bool,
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
}

/// How far a replay goes.
#[derive(Clone, Copy)]
enum Goal {
    /// The first `n` ops, no stop armed.
    Ops(usize),
    /// Every stop before `bound` (a position), noted.
    Search { bound: u64 },
    /// To the stop of rank `nth`.
    Stop { nth: usize },
    /// Up to the first op after which core `core` has executed more than `n` instructions.
    Before { core: usize, n: u64 },
    /// To the stop at position `pos` ([`Platform::rewind_position`]).
    At { pos: u64 },
}

/// What a replay met.
#[derive(Default)]
struct Replayed {
    met: Vec<Met>,
    /// The stop it ended at ([`Goal::Stop`]).
    landed: Option<Met>,
    /// A step that did not replay exactly ([`Platform::rewind_plain`]) ended it.
    inexact: bool,
    /// [`Goal::Before`]: the ops replayed before the one that went past the count.
    ops: usize,
}

impl Rewind {
    /// An empty ring.
    pub fn new(cfg: RewindConfig) -> Rewind {
        Rewind {
            cfg,
            segs: VecDeque::new(),
            open: false,
            at_stop: false,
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
    /// checkpoint is taken at the next slice.
    pub fn close(&mut self) {
        self.open = false;
        self.at_stop = false;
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
        let insns = insns_of(p);
        self.segs.push_back(Segment {
            saved,
            pos,
            ops: Vec::new(),
            end_pos: None,
            insns,
        });
        while self.segs.len() > self.cfg.keep.max(1)
            || (self.segs.len() > 1 && self.bytes() > self.cfg.budget)
        {
            self.segs.pop_front();
        }
        self.open = true;
        self.at_stop = false;
        Ok(())
    }
}

/// Each core's instruction count (`Cpu::instructions`), where the platform has a machine.
fn insns_of<P: Platform>(p: &P) -> Vec<Option<u64>> {
    p.machine().map_or_else(Vec::new, |m| {
        (0..m.core_count())
            .map(|c| m.cpu(bus::CoreId(c as u8)).instructions())
            .collect()
    })
}

/// The most instructions a reverse step steps forward from a slice boundary.
const REVERSE_STEPS_MAX: u64 = 4_000_000;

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

    /// Something the log cannot replay happened (a step, a snapshot load, GDB's writes).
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
        let count = |p: &P, core: usize| insns_of(p).get(core).copied().flatten();
        let mut junk = Vec::new();
        let mut midi = Vec::new();
        for (j, op) in ops.iter().take(n).enumerate() {
            if j == arm_from {
                self.rewind_arm(true);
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
                    junk.clear();
                    self.p.pull_audio(&mut junk);
                    self.p.pull_midi_out(&mut midi);
                    self.p.pull_usb_midi(&mut midi);
                    midi.clear();
                    let _ = self.p.take_message();
                    if !self.p.rewind_plain() {
                        out.inexact = true;
                        return Ok(out);
                    }
                    let hit = self.p.take_break();
                    let watch = self.p.take_watch();
                    if hit.is_none() && watch.is_none() {
                        break;
                    }
                    let met = Met {
                        op: j,
                        nth: out.met.len(),
                        hit,
                        watch,
                    };
                    match goal {
                        Goal::Search { bound } if self.p.rewind_position() >= bound => {
                            return Ok(out);
                        }
                        Goal::Stop { nth } if met.nth == nth => {
                            out.landed = Some(met);
                            return Ok(out);
                        }
                        Goal::At { pos } if self.p.rewind_position() == pos => {
                            out.landed = Some(met);
                            return Ok(out);
                        }
                        _ => out.met.push(met),
                    }
                },
            }
            if let Goal::Search { bound } = goal {
                if self.p.rewind_position() >= bound {
                    break;
                }
            }
            if let Goal::Before { core, n } = goal {
                if count(&self.p, core).is_none_or(|c| c > n) {
                    return Ok(out);
                }
            }
            out.ops = j + 1;
        }
        Ok(out)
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
                self.rewind_keep(i, m.op + 1, true);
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

    /// GDB's `bs`: core `core` back one instruction, to where it stood before it executed the
    /// last one (the other core where the schedule has it then, as after a step). Paused
    /// there; the log closes (a step is not in it). Returns whether it moved: not when the
    /// ring goes back no further or the platform counts no instructions.
    pub(crate) fn reverse_step(&mut self, core: usize) -> bool {
        if let Some(why) = self.rewind_refused() {
            self.status.message = why;
            return false;
        }
        let t0 = Instant::now();
        let Some(now_n) = insns_of(&self.p).get(core).copied().flatten() else {
            self.status.message = format!("reverse-step: core {core} counts no instructions");
            return false;
        };
        let target = now_n.saturating_sub(1);
        let r = self.rewind.as_ref().expect("rewind on");
        let Some(i) = r.segs.iter().rposition(|s| {
            s.insns
                .get(core)
                .copied()
                .flatten()
                .is_some_and(|n| n <= target)
                && now_n > 0
        }) else {
            self.status.message = "reverse-step: the oldest checkpoint is the furthest back".into();
            return false;
        };
        let here = match self.p.rewind_save(r.segs.back().map(|s| &s.saved)) {
            Ok(s) => s,
            Err(e) => {
                self.status.message = format!("reverse-step: {e}");
                return false;
            }
        };
        self.rewind_arm(false);
        let res = (|| -> Result<Option<usize>, PlatformError> {
            // the last boundary at or before the count, then the core stepped to it
            let k = self
                .replay(i, Goal::Before { core, n: target }, usize::MAX, usize::MAX)?
                .ops;
            self.replay(i, Goal::Ops(k), usize::MAX, usize::MAX)?;
            let mut steps = 0;
            loop {
                let n = insns_of(&self.p)
                    .get(core)
                    .copied()
                    .flatten()
                    .unwrap_or(u64::MAX);
                if n == target {
                    return Ok(Some(k));
                }
                if n > target || steps == REVERSE_STEPS_MAX {
                    return Ok(None);
                }
                self.p.step_instruction(core)?;
                let _ = self.p.take_watch();
                steps += 1;
            }
        })();
        self.rewind_arm(true);
        match res {
            Ok(Some(k)) => {
                self.p.rewind_landed(true);
                self.rewind_keep(i, k, false);
                self.rewind_close();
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
                self.status.message =
                    format!("reverse-step: core {core} did not reach the count again");
                false
            }
            Err(e) => {
                self.rewind_failed(e);
                false
            }
        }
    }

    /// `reverse-continue`: back to the last stop at one of the debugger's breakpoints or
    /// watchpoints before now, paused there. With none in the ring the guest stays where it
    /// is. Returns whether it moved.
    pub(crate) fn reverse_continue(&mut self) -> bool {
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
                match self.replay(i, Goal::Search { bound }, from, usize::MAX) {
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
            self.rewind_arm(true);
            self.p.rewind_landed(true);
            self.rewind_keep(i, m.op + 1, true);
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
        if !r.open || r.segs.is_empty() {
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
