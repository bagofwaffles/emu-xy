//! The reference boot emulator's time policy: what the guest's `CYCLES` reads and when device
//! events fire, as a function of the event stream rather than of instruction counts, so that two
//! images that differ in instruction count see the same timed waits. A board-level type: the board
//! applies it through the core's and bus's hooks (the MMR hook for reads, the instruction hook for
//! `CYCLES` reads and the spin detector, the `IDLE` exit); nothing in the bus knows it exists.
//! Ported from the reference's source, lines 93–95 (the parameters), 1216–1217 (`IDLE`), 1230–1275
//! (the access filter), 1337–1356 (events), 1462–1473 (`CYCLES` reads, the quiet fallback),
//! 1481–1499 (`CYCLES` writes, the spin detector).
//!
//! The rules:
//!
//! - **Time** is a cycle count. It advances by `mmr_read_cycles` (40) per MMR read, by
//!   `idle_cycles` (400,000, 1 ms) per `IDLE`, and by `cycles_read_cycles` (20; the splice
//!   scenarios use 4,000) per instruction that reads `CYCLES`/`CYCLES2`, which then sees the
//!   time. An instruction that writes the counter sets the time.
//! - A **spin** moves time to the next device event (or, with none pending, by
//!   `forced_tick`, logged `time-forced`): `spin_iters` (64) consecutive backward branches to
//!   the same target with no memory write in between and, with `spin_reads`, the same read
//!   addresses each iteration (a poll re-reads the same locations; a CRC walks memory).
//! - The **quiet fallback**: after `quiet_steps` (5 M) steps with none of the above, a forced
//!   tick (`time-forced`), so a spin the detector missed still moves.
//! - **Events** fire when time reaches their due time, or at an `IDLE` (one event; time
//!   jumps to it), or after `event_quiet` event-free steps when that is set. With
//!   `ordered_events` (the reference's `secRedeliver`, on with its responder models and so in the
//!   emulator) no event fires while IVG11 is latched and not yet taken, unless the code
//!   idled, spun, or has been blocked for `event_block_max` steps (`event after blocked
//!   wait`).
//!
//! Core-level lines (`idle`, `raise <n>`, `rti`, `interrupt <lv> -> <evt>`, `time-forced`)
//! are the board's; their wording is here so one place owns it.

use crate::util::cycles_ns;

/// The reference's `cycles_per_step` default is unused: time never counts instructions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimePolicy {
    /// Cycles per `IDLE`.
    pub idle_cycles: u64,
    /// Cycles per MMR read.
    pub mmr_read_cycles: u64,
    /// Cycles per instruction reading `CYCLES`/`CYCLES2`.
    pub cycles_read_cycles: u64,
    /// Steps without any time source before a forced tick.
    pub quiet_steps: u64,
    /// The forced tick.
    pub forced_tick: u64,
    /// Backward branches to one target that make a spin.
    pub spin_iters: u64,
    /// A spin must re-read the same addresses each iteration.
    pub spin_reads: bool,
    /// Event-free steps after which an event fires anyway (0: off).
    pub event_quiet: u64,
    /// Events wait for a latched IVG11 to be taken (see the module doc).
    pub ordered_events: bool,
    /// Steps a blocked event waits at most.
    pub event_block_max: u64,
    time: u64,
    last_event: u64,
    writes: u64,
    read_sig: u64,
    last_read_sig: u64,
    spin_target: Option<u32>,
    spin_writes: u64,
    spin_n: u64,
    spin_tripped: bool,
    idled_last: bool,
    blocked_since: u64,
}

impl Default for TimePolicy {
    fn default() -> Self {
        TimePolicy::new()
    }
}

/// What to do with the next pending event at the start of a step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventDecision {
    /// Leave it.
    Wait,
    /// Fire it now; `after_blocked_wait` says the block-timeout escape fired it (log
    /// `event after blocked wait` first).
    Fire { after_blocked_wait: bool },
}

impl TimePolicy {
    /// The reference's defaults, with ordered events and `spin_reads` on (the responder models are
    /// always present in the emulator).
    pub fn new() -> TimePolicy {
        TimePolicy {
            idle_cycles: 400_000,
            mmr_read_cycles: 40,
            cycles_read_cycles: 20,
            quiet_steps: 5_000_000,
            forced_tick: 400_000,
            spin_iters: 64,
            spin_reads: true,
            event_quiet: 0,
            ordered_events: true,
            event_block_max: 200_000,
            time: 0,
            last_event: 0,
            writes: 0,
            read_sig: 17,
            last_read_sig: 0,
            spin_target: None,
            spin_writes: 0,
            spin_n: 0,
            spin_tripped: false,
            idled_last: false,
            blocked_since: 0,
        }
    }

    /// The time, in core cycles: what `CYCLES2:CYCLES` reads.
    pub fn time(&self) -> u64 {
        self.time
    }

    /// The time as a timeline position at `cclk_hz`.
    pub fn now_ns(&self, cclk_hz: u64) -> u64 {
        cycles_ns(self.time, cclk_hz)
    }

    /// Set the time (a run starting at a known point).
    pub fn set_time(&mut self, time: u64) {
        self.time = time;
    }

    /// A memory or MMR read by the core at `step` (the access filter: every read feeds the
    /// spin signature; an MMR read also costs time and is an event).
    pub fn on_read(&mut self, step: u64, addr: u32, is_mmr: bool) {
        if self.spin_reads {
            self.read_sig = self.read_sig.wrapping_mul(31).wrapping_add(u64::from(addr));
        }
        if is_mmr {
            self.time += self.mmr_read_cycles;
            self.last_event = step;
        }
    }

    /// A memory or MMR write by the core at `step`.
    pub fn on_write(&mut self, step: u64, is_mmr: bool) {
        self.writes += 1;
        if is_mmr {
            self.last_event = step;
        }
    }

    /// The core executed `IDLE` at `step`: time moves by `idle_cycles`; the next event fires
    /// at the next step with time jumped to it. Returns the line to log.
    pub fn on_idle(&mut self, step: u64) -> &'static str {
        self.time += self.idle_cycles;
        self.last_event = step;
        self.idled_last = true;
        "idle"
    }

    /// An instruction at `step` reads `CYCLES`/`CYCLES2`: the value it must see.
    pub fn on_cycles_read(&mut self, step: u64) -> u64 {
        self.time += self.cycles_read_cycles;
        self.last_event = step;
        self.time
    }

    /// An instruction wrote the counter.
    pub fn on_cycles_written(&mut self, value: u64) {
        self.time = value;
    }

    /// Before executing `step`: the quiet fallback. `Some("time-forced")` when it forced.
    pub fn before_step(&mut self, step: u64) -> Option<&'static str> {
        if step.wrapping_sub(self.last_event) > self.quiet_steps {
            self.time += self.forced_tick;
            self.last_event = step;
            Some("time-forced")
        } else {
            None
        }
    }

    /// At the start of `step`, with the next event's due time (cycles) if any and whether
    /// IVG11 is latched and not yet taken: fire it or wait. Clears the idle flag for the step.
    pub fn event_decision(
        &mut self,
        step: u64,
        ivg11_latched: bool,
        next_due: Option<u64>,
    ) -> EventDecision {
        let blocked = self.ordered_events
            && ivg11_latched
            && !self.idled_last
            && !self.spin_tripped
            && step.wrapping_sub(self.blocked_since) < self.event_block_max;
        if self.ordered_events && !ivg11_latched {
            self.blocked_since = step;
        }
        let idled = self.idled_last;
        self.idled_last = false;
        let Some(due) = next_due else {
            return EventDecision::Wait;
        };
        let quiet = self.event_quiet > 0 && step.wrapping_sub(self.last_event) > self.event_quiet;
        if !blocked && (self.time >= due || quiet || idled) {
            let after_blocked_wait =
                self.ordered_events && ivg11_latched && !idled && !self.spin_tripped;
            self.spin_tripped = false;
            if idled && self.time < due {
                self.time = due;
            }
            self.last_event = step;
            EventDecision::Fire { after_blocked_wait }
        } else {
            EventDecision::Wait
        }
    }

    /// After executing `step` at `pc`, with the next pc and the next event's due time: the
    /// spin detector. `Some("time-forced")` when a spin was found and no event was pending
    /// (time moved by `forced_tick`); a spin with an event pending moves time to it silently.
    pub fn after_step(
        &mut self,
        step: u64,
        pc: u32,
        npc: u32,
        next_due: Option<u64>,
    ) -> Option<&'static str> {
        if npc > pc {
            return None;
        }
        let same_reads = !self.spin_reads || self.read_sig == self.last_read_sig;
        self.last_read_sig = self.read_sig;
        self.read_sig = 17;
        if self.spin_target == Some(npc) && self.writes == self.spin_writes && same_reads {
            self.spin_n += 1;
            if self.spin_n >= self.spin_iters {
                self.spin_tripped = true;
                self.spin_n = 0;
                self.last_event = step;
                match next_due {
                    Some(due) => {
                        if self.time < due {
                            self.time = due;
                        }
                        return None;
                    }
                    None => {
                        self.time += self.forced_tick;
                        return Some("time-forced");
                    }
                }
            }
        } else {
            self.spin_target = Some(npc);
            self.spin_writes = self.writes;
            self.spin_n = 0;
        }
        None
    }

    /// Whether the last detector hit is still unconsumed (an event not yet fired).
    pub fn spin_tripped(&self) -> bool {
        self.spin_tripped
    }

    /// Whether the core idled since the last event decision.
    pub fn idled_last(&self) -> bool {
        self.idled_last
    }

    /// The spin detector's state, for a board's debugging trace: (target, count, writes now,
    /// writes at the target's first branch, read signature now, the previous iteration's).
    pub fn spin_state(&self) -> (Option<u32>, u64, u64, u64, u64, u64) {
        (
            self.spin_target,
            self.spin_n,
            self.writes,
            self.spin_writes,
            self.read_sig,
            self.last_read_sig,
        )
    }
}

/// The line for an interrupt taken at `level` vectoring to `evt`.
pub fn interrupt_line(level: u8, evt: u32) -> String {
    format!("interrupt {level} -> {evt:08x}")
}

/// The line for a `RAISE n`.
pub fn raise_line(level: u8) -> String {
    format!("raise {level}")
}

/// The line for an `RTI`.
pub const RTI_LINE: &str = "rti";
/// The line for the block-timeout escape.
pub const EVENT_AFTER_BLOCKED_WAIT: &str = "event after blocked wait";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_idle_and_cycles_move_time() {
        let mut p = TimePolicy::new();
        p.on_read(1, 0x2000_0004, true);
        assert_eq!(p.time(), 40);
        p.on_read(2, 0x1180_0000, false);
        assert_eq!(p.time(), 40);
        assert_eq!(p.on_idle(3), "idle");
        assert_eq!(p.time(), 400_040);
        p.cycles_read_cycles = 4000;
        assert_eq!(p.on_cycles_read(4), 404_040);
        p.on_cycles_written(7);
        assert_eq!(p.time(), 7);
        assert_eq!(p.now_ns(400_000_000), 17);
    }

    #[test]
    fn quiet_fallback_and_spin_detector() {
        let mut p = TimePolicy::new();
        p.quiet_steps = 100;
        p.on_read(0, 0x2000_0004, true);
        assert_eq!(p.before_step(100), None);
        assert_eq!(p.before_step(101), Some("time-forced"));
        assert_eq!(p.time(), 40 + 400_000);
        assert_eq!(p.before_step(102), None);
        // a poll: 64 backward branches to one target, re-reading one address, no writes
        // the first branch sets the target, the second's signature still holds the read
        // before the loop; the 64th matching one trips
        let t0 = p.time();
        for i in 0..65 {
            p.on_read(200 + i, 0x2007_c030, true);
            assert_eq!(
                p.after_step(200 + i, 0x100, 0xf0, Some(t0 + 1_000_000)),
                None
            );
            assert!(!p.spin_tripped());
        }
        let t = p.time();
        p.on_read(265, 0x2007_c030, true);
        assert_eq!(p.after_step(265, 0x100, 0xf0, Some(t0 + 1_000_000)), None);
        assert!(p.spin_tripped());
        assert_eq!(p.time(), t0 + 1_000_000, "jumped to the event, from {t}");
        // the same with nothing pending: a forced tick
        let t1 = p.time();
        for i in 0..64 {
            p.on_read(300 + i, 0x2007_c030, true);
            let r = p.after_step(300 + i, 0x100, 0xf0, None);
            assert_eq!(r, if i == 63 { Some("time-forced") } else { None });
        }
        assert_eq!(p.time(), t1 + 64 * 40 + 400_000);
        // a loop that walks memory (different reads each iteration) is not a spin
        let t2 = p.time();
        for i in 0..200u64 {
            p.on_read(400 + i, 0x1180_0000 + 4 * i as u32, false);
            assert_eq!(p.after_step(400 + i, 0x100, 0xf0, None), None);
        }
        assert_eq!(p.time(), t2);
        // nor one that writes
        for i in 0..200u64 {
            p.on_read(700 + i, 0x1180_0000, false);
            p.on_write(700 + i, false);
            assert_eq!(p.after_step(700 + i, 0x100, 0xf0, None), None);
        }
        assert_eq!(p.time(), t2);
        // without spin_reads the walking loop is a spin
        let mut q = TimePolicy::new();
        q.spin_reads = false;
        for i in 0..65u64 {
            q.on_read(i, 0x1180_0000 + 4 * i as u32, false);
            let r = q.after_step(i, 0x100, 0xf0, None);
            assert_eq!(r.is_some(), i == 64);
        }
    }

    #[test]
    fn events_fire_by_time_idle_and_blocking() {
        let mut p = TimePolicy::new();
        assert_eq!(p.event_decision(0, false, None), EventDecision::Wait);
        assert_eq!(p.event_decision(1, false, Some(1000)), EventDecision::Wait);
        p.set_time(1000);
        assert_eq!(
            p.event_decision(2, false, Some(1000)),
            EventDecision::Fire {
                after_blocked_wait: false
            }
        );
        // an IDLE: the event fires at the next step with time jumped to it
        p.on_idle(3);
        let t = p.time();
        assert_eq!(
            p.event_decision(4, false, Some(t + 5000)),
            EventDecision::Fire {
                after_blocked_wait: false
            }
        );
        assert_eq!(p.time(), t + 5000);
        assert_eq!(
            p.event_decision(5, false, Some(t + 6000)),
            EventDecision::Wait
        );
        // ordered: a latched IVG11 holds a due event until taken, spun, idled or timed out
        p.set_time(1_000_000);
        p.event_block_max = 10;
        assert_eq!(
            p.event_decision(6, false, Some(10)),
            EventDecision::Fire {
                after_blocked_wait: false
            }
        );
        assert_eq!(p.event_decision(7, true, Some(10)), EventDecision::Wait);
        assert_eq!(p.event_decision(15, true, Some(10)), EventDecision::Wait);
        assert_eq!(
            p.event_decision(16, true, Some(10)),
            EventDecision::Fire {
                after_blocked_wait: true
            }
        );
        p.on_idle(18);
        assert_eq!(
            p.event_decision(19, true, Some(10)),
            EventDecision::Fire {
                after_blocked_wait: false
            }
        );
        let mut q = TimePolicy::new();
        q.ordered_events = false;
        q.set_time(100);
        assert_eq!(
            q.event_decision(0, true, Some(10)),
            EventDecision::Fire {
                after_blocked_wait: false
            }
        );
        assert_eq!(interrupt_line(11, 0x11a0_1570), "interrupt 11 -> 11a01570");
        assert_eq!(raise_line(15), "raise 15");
    }
}
