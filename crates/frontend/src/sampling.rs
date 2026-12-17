//! The panel's "where" samples (`docs/frontend.md`, "The panel"): one per core per slice, taken
//! between quanta, read-only.
//!
//! Each slice's sample is for one guest time, a point spread uniformly over the slice
//! ([`SamplePoints`]). The machine stops only between quanta, so the slice runs to a little
//! before the point and then quantum by quantum across it ([`Sampler::slice`]): the quantum that
//! holds the point is seen from both ends, and from the cycles the core executed in it the
//! sample knows whether the core was executing at the point or idle ([`sample_across`]). The
//! machine runs the same quanta as in one run: a run stops only between quanta and the board's
//! loop carries nothing from one run to the next (`tests/monitor_no_effect.rs` checks it on the
//! OS board).

use crate::metrics::{self, Names, Profile, WOKEN_KEY};
use bus::{CoreId, CoreState, Machine};
use cpu_api::Cpu;

/// A core's `cpu-bf` implementation under the ROM model the board wraps it in.
pub(crate) fn inner(cpu: &dyn Cpu) -> &dyn Cpu {
    match cpu.as_any().downcast_ref::<rom::RomCore>() {
        Some(r) => r.inner(),
        None => cpu,
    }
}

/// Whether a `cpu-bf` core is in the Idle state (`cpu_bf::interp::Interp::waiting`, the
/// translator's through its interpreter); false for any other core.
fn waiting(cpu: &dyn Cpu) -> bool {
    let cpu = inner(cpu).as_any();
    if let Some(t) = cpu.downcast_ref::<cpu_bf::translate::Translator>() {
        return t.interp().waiting();
    }
    cpu.downcast_ref::<cpu_bf::interp::Interp>()
        .is_some_and(|i| i.waiting())
}

/// Whether core `id` is idle: it executed `IDLE` and has not taken the event that ends it.
/// The machine marks a core running as soon as an interrupt line changes at a quantum's end
/// (`bus::Machine`), but the core leaves the Idle state only when it takes the event, at the
/// start of its next run (PRM, Operating Modes and States, "Idle State": the core stays idle
/// until an interrupt that requires servicing; Program Sequencer: the vector is taken, then flow
/// resumes after the `IDLE`). Until then it has executed nothing since the `IDLE`, its pc still
/// just past it.
pub fn idle(m: &Machine, id: CoreId) -> bool {
    match m.core_state(id) {
        CoreState::Idle => true,
        CoreState::Running => waiting(m.cpu(id)),
        CoreState::Halted(_) => false,
    }
}

/// A core as a sample needs it, read between quanta.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seen {
    /// Not halted and not idle ([`idle`]): it executes from its clock on in the next quantum.
    pub running: bool,
    pub halted: bool,
    pub pc: u32,
    /// Cycles executed since reset (`bus::MachineStats::executed`).
    pub executed: u64,
    /// Its clock, cycles since reset (`Machine::core_cycles`), and Hz.
    pub cycles: u64,
    pub hz: u64,
}

/// Core `id` now.
pub fn seen(m: &Machine, id: CoreId) -> Seen {
    let i = usize::from(id.0);
    Seen {
        running: !idle(m, id) && m.core_state(id) == CoreState::Running,
        halted: matches!(m.core_state(id), CoreState::Halted(_)),
        pc: inner(m.cpu(id)).regs().pc,
        executed: m.stats().executed.get(i).copied().unwrap_or(0),
        cycles: m.core_cycles(id),
        hz: m.core_hz(id),
    }
}

/// The key of a pc: the function entry `names` puts it in, or the pc itself.
fn key_of(names: &Names, pc: u32) -> u32 {
    names.entry_of(pc).unwrap_or(pc)
}

/// A sample of a core as it is between quanta: its key ([`metrics::IDLE_KEY`] when [`idle`])
/// and pc.
pub fn sample_now(s: &Seen, names: &Names) -> (u32, u32) {
    if s.running || s.halted {
        (key_of(names, s.pc), s.pc)
    } else {
        (metrics::IDLE_KEY, s.pc)
    }
}

/// A sample of a core at `t_ns`, inside the quantum it was seen at the start (`before`) and
/// the end (`after`) of. In a quantum a core runs once, from its clock, until its budget or an
/// `IDLE` (`bus::Machine`), so it executed at `t_ns` exactly when its clock at the start plus
/// the cycles it executed in the quantum pass `t_ns`. Its pc is then the one at the end if it
/// was still executing there, or the one at the start if it was executing then, both in the
/// same stretch of execution as `t_ns`; else the stretch began with the wake at the quantum's
/// start and ended inside it, and the sample is [`WOKEN_KEY`].
pub fn sample_across(before: &Seen, after: &Seen, t_ns: u64, names: &Names) -> (u32, u32) {
    if after.halted {
        return (key_of(names, after.pc), after.pc);
    }
    let t = (u128::from(t_ns) * u128::from(after.hz) / 1_000_000_000) as u64;
    let ran = after.executed.saturating_sub(before.executed);
    let busy = before.cycles.saturating_add(ran) > t && (before.running || ran > 0);
    match busy {
        false => (metrics::IDLE_KEY, after.pc),
        true if after.running => (key_of(names, after.pc), after.pc),
        true if before.running => (key_of(names, before.pc), before.pc),
        true => (WOKEN_KEY, after.pc),
    }
}

/// What [`Sampler::slice`] runs.
pub trait Runs {
    /// Run to the first quantum end at or after `until_ns`; false if the run stopped short (a
    /// halt, nothing left to run).
    fn run_to(&mut self, until_ns: u64) -> bool;
    /// The machine, between runs.
    fn machine(&mut self) -> &Machine;
}

/// Where in each slice the sample is taken, ns from the slice's start: uniformly spread over
/// the slice, from a fixed pseudo-random sequence (SplitMix64; no wall clock, the same points
/// in every run).
///
/// A sample at the same place in every slice is aliased with any guest activity periodic in
/// the slice: a tick at the slice boundaries is always seen at the instant it fires, and the
/// work it starts never. Spread uniformly, a sample lands in each state for its share of the
/// time, so the `(idle)` share estimates one less the load (within about 1.4 points at a
/// quarter's load over 1000 samples).
#[derive(Clone, Debug)]
pub struct SamplePoints {
    state: u64,
}

impl Default for SamplePoints {
    fn default() -> Self {
        SamplePoints::new()
    }
}

impl SamplePoints {
    pub fn new() -> SamplePoints {
        SamplePoints {
            state: 0x0123_4567_89ab_cdef,
        }
    }

    /// The next slice's sample point, ns from its start, in `0..ns` (0 for an empty slice).
    pub fn next(&mut self, ns: u64) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        // `z * ns / 2^64`: uniform in 0..ns without the modulo's bias
        ((u128::from(z) * u128::from(ns)) >> 64) as u64
    }
}

/// The cores' profiles and the slices' sample points.
#[derive(Clone, Debug)]
pub struct Sampler {
    cores: Vec<CoreId>,
    profiles: Vec<Profile>,
    points: SamplePoints,
    approach_ns: u64,
}

impl Sampler {
    /// Profiles of `cap` samples for `cores`. `approach_ns` is how far short of a sample point
    /// the slice runs in one piece before going quantum by quantum: at least the longest
    /// quantum (a run that crosses the point in one piece falls back to [`sample_now`] at its
    /// end).
    pub fn new(cores: &[CoreId], cap: usize, approach_ns: u64) -> Sampler {
        Sampler {
            cores: cores.to_vec(),
            profiles: cores.iter().map(|_| Profile::new(cap)).collect(),
            points: SamplePoints::new(),
            approach_ns,
        }
    }

    /// Core `i`'s profile (in the order of `new`'s cores).
    pub fn profile(&self, i: usize) -> Option<&Profile> {
        self.profiles.get(i)
    }

    /// Forget every sample (a snapshot load).
    pub fn clear(&mut self) {
        for p in &mut self.profiles {
            p.clear();
        }
    }

    /// One slice of `ns` from the machine's time: to its sample point and on to its end,
    /// sampling every core on the way. False if a run stopped short (the sample is then taken
    /// where it stopped and the slice goes no further).
    pub fn slice(&mut self, r: &mut impl Runs, ns: u64, names: &Names) -> bool {
        let now = r.machine().now_ns();
        let end = now.saturating_add(ns);
        let at = now.saturating_add(self.points.next(ns));
        let mut ok = r.run_to(at.saturating_sub(self.approach_ns));
        let mut before: Option<Vec<Seen>> = None;
        while ok && r.machine().now_ns() < at {
            let m = r.machine();
            let cores = self
                .cores
                .iter()
                .filter(|c| usize::from(c.0) < m.core_count());
            before = Some(cores.map(|&c| seen(m, c)).collect());
            let next = m.now_ns().saturating_add(1);
            ok = r.run_to(next);
        }
        let m = r.machine();
        for (i, &c) in self.cores.iter().enumerate() {
            if usize::from(c.0) >= m.core_count() {
                break;
            }
            let after = seen(m, c);
            let (key, pc) = match before.as_ref().and_then(|b| b.get(i)) {
                Some(b) if ok => sample_across(b, &after, at, names),
                _ => sample_now(&after, names),
            };
            self.profiles[i].push(key, pc);
        }
        if ok && r.machine().now_ns() < end {
            ok = r.run_to(end);
        }
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_points_spread_over_the_slice_the_same_in_every_run() {
        let (mut a, mut b) = (SamplePoints::new(), SamplePoints::new());
        let mut tenths = [0u32; 10];
        for _ in 0..10_000 {
            let p = a.next(1_000_000);
            assert_eq!(p, b.next(1_000_000), "deterministic");
            assert!(p < 1_000_000);
            tenths[(p / 100_000) as usize] += 1;
        }
        // each tenth of the slice gets its tenth of the points (1000, give or take 10 %)
        assert!(
            tenths.iter().all(|&n| (900..1100).contains(&n)),
            "{tenths:?}"
        );
        assert_eq!(a.next(0), 0);
    }

    /// At 1 GHz (a cycle a ns), a quantum from 1000 to 2000 ns, the point at 1500.
    #[test]
    fn a_sample_across_a_quantum_is_where_the_core_was_at_the_point() {
        let names = Names::new([(0x100, "f".to_string()), (0x200, "g".to_string())]);
        let s = |running, pc, executed, cycles| Seen {
            running,
            halted: false,
            pc,
            executed,
            cycles,
            hz: 1_000_000_000,
        };
        let at = |b: Seen, a: Seen| sample_across(&b, &a, 1500, &names);
        // executing throughout: the pc at the end
        assert_eq!(
            at(s(true, 0x104, 0, 1000), s(true, 0x208, 1000, 2000)),
            (0x200, 0x208)
        );
        // executing until 1700, then idle: the pc at the start
        assert_eq!(
            at(s(true, 0x104, 0, 1000), s(false, 0x300, 700, 2000)),
            (0x100, 0x104)
        );
        // until 1300: idle at the point
        let (k, _) = at(s(true, 0x104, 0, 1000), s(false, 0x300, 300, 2000));
        assert_eq!(k, metrics::IDLE_KEY);
        // woken at the start, executing until 1600: no pc from it
        let (k, _) = at(s(false, 0x300, 0, 1000), s(false, 0x300, 600, 2000));
        assert_eq!(k, WOKEN_KEY);
        // woken at the start and still executing at the end
        assert_eq!(
            at(s(false, 0x300, 0, 1000), s(true, 0x20c, 1000, 2000)),
            (0x200, 0x20c)
        );
        // idle throughout
        let (k, _) = at(s(false, 0x300, 0, 1000), s(false, 0x300, 0, 2000));
        assert_eq!(k, metrics::IDLE_KEY);
        // ran past the quantum's end last time (its clock at 1800): executing at the point
        assert_eq!(
            at(s(true, 0x104, 0, 1800), s(true, 0x108, 200, 2000)),
            (0x100, 0x108)
        );
    }
}
