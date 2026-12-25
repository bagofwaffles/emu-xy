//! Pacing guest time to real time, and measuring the speed. The only place wall-clock time is
//! read; instants are passed in so the logic is testable.
//!
//! Two pacers: [`Pacer`] keeps guest time from leading wall time, and [`Cushion`] wraps it to
//! pace on the audio ring's fill while audio flows, so a lead of audio queued (the cushion)
//! absorbs the slices that take longer than real time.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::ring::Ring;

/// Keeps guest time from running ahead of real time. When the guest falls behind (or jumps,
/// as after a snapshot load) by more than `max_lag`, the reference is rebased instead of
/// accumulating a debt it would later sprint to repay. In the guest's first seconds the debt may
/// be larger ([`Pacer::with_catch_up`]).
#[derive(Clone, Debug)]
pub struct Pacer {
    wall0: Instant,
    guest0: u64,
    max_lag: Duration,
    catch_up: CatchUp,
}

/// How far the guest may fall behind while it boots and still catch up. A boot has short stretches
/// that cost more than real time and is quicker than real time around them, and nothing is heard
/// yet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CatchUp {
    /// The guest time up to which it holds, ns (0: never).
    pub until_ns: u64,
    /// The lag kept as a debt up to there.
    pub lag: Duration,
}

impl CatchUp {
    /// The window's: a second, up to 10 s of guest time (the main screen comes before 6 s).
    pub const BOOT: CatchUp = CatchUp {
        until_ns: 10_000_000_000,
        lag: Duration::from_secs(1),
    };
}

impl Pacer {
    /// Start at (`now`, `guest_ns`).
    pub fn new(now: Instant, guest_ns: u64, max_lag: Duration) -> Pacer {
        Pacer {
            wall0: now,
            guest0: guest_ns,
            max_lag,
            catch_up: CatchUp::default(),
        }
    }

    /// With the larger lag of `c` while the guest boots.
    pub fn with_catch_up(mut self, c: CatchUp) -> Pacer {
        self.catch_up = c;
        self
    }

    /// Restart the reference (after a pause, or when running unthrottled).
    pub fn rebase(&mut self, now: Instant, guest_ns: u64) {
        self.wall0 = now;
        self.guest0 = guest_ns;
    }

    /// How long to sleep now so guest time does not lead real time.
    pub fn pace(&mut self, now: Instant, guest_ns: u64) -> Duration {
        if guest_ns < self.guest0 {
            self.rebase(now, guest_ns);
            return Duration::ZERO;
        }
        let guest = Duration::from_nanos(guest_ns - self.guest0);
        let wall = now.saturating_duration_since(self.wall0);
        if guest > wall {
            let ahead = guest - wall;
            if ahead > self.max_lag {
                self.rebase(now, guest_ns);
                return Duration::ZERO;
            }
            ahead
        } else {
            let lag = if guest_ns < self.catch_up.until_ns {
                self.max_lag.max(self.catch_up.lag)
            } else {
                self.max_lag
            };
            if wall - guest > lag {
                self.rebase(now, guest_ns);
            }
            Duration::ZERO
        }
    }
}

/// How many frames at `rate` Hz `lead` is.
pub fn lead_frames(lead: Duration, rate: u32) -> usize {
    (lead.as_nanos() * u128::from(rate) / 1_000_000_000) as usize
}

/// The audio ring as the producer sees it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RingView {
    /// Frames waiting.
    pub fill: usize,
    /// The cushion's prefill, frames (0: no cushion; [`Ring::set_cushion`]).
    pub prefill: usize,
    /// Frames the consumer has taken (a wrapping counter; only its changes count).
    pub consumed: usize,
    /// Frames the consumer last asked for (0 before its first call).
    pub request: usize,
}

impl RingView {
    /// Read `ring` now.
    pub fn of(ring: &Ring) -> RingView {
        RingView {
            fill: ring.len(),
            prefill: ring.prefill(),
            consumed: ring.consumed(),
            request: ring.last_request(),
        }
    }
}

/// Guest time with no audio produced after which audio is taken to have stopped and the wall
/// clock paces again.
pub const QUIET_NS: u64 = 20_000_000;
/// A full cushion with nothing consumed for this long means the consumer has stopped (a device
/// gone or asleep); the wall clock paces until it consumes again. Longer than any device period.
pub const STALE: Duration = Duration::from_millis(250);

/// Paces on the audio ring's fill while audio flows, on the wall clock ([`Pacer`]) otherwise.
///
/// Audio flows when the ring has a cushion ([`RingView::prefill`] > 0), the guest produced audio
/// within [`QUIET_NS`] of guest time, and the consumer is taking frames (not stopped for
/// [`STALE`] with the cushion full). Then the target is the prefill plus one request of the
/// consumer: the producer runs while the fill is below it and polls (sleeps `poll`) at or above
/// it. The fill is the measure, not the wall clock, because the device's clock and the host's
/// drift apart. Falling behind leaves no debt: fill pacing keeps no time reference, and the fill
/// it builds is capped by the target, so the ring cannot overfill.
///
/// The wall pacer is rebased at every check made right after audio was produced, so handing
/// over to it (audio stopped, the consumer stopped) continues from the last audio without a jump
/// or a sprint, and a slice that produced no audio in the middle of the flow is paced on the wall
/// clock from the last one that did.
#[derive(Clone, Debug)]
pub struct Cushion {
    wall: Pacer,
    poll: Duration,
    filling: bool,
    last_audio_ns: Option<u64>,
    consumed: Option<usize>,
    full_since: Option<Instant>,
}

impl Cushion {
    /// Start at (`now`, `guest_ns`); the wall pacer rebases beyond `max_lag`; `poll` is the sleep
    /// while the cushion is full.
    pub fn new(now: Instant, guest_ns: u64, max_lag: Duration, poll: Duration) -> Cushion {
        Cushion {
            wall: Pacer::new(now, guest_ns, max_lag),
            poll,
            filling: false,
            last_audio_ns: None,
            consumed: None,
            full_since: None,
        }
    }

    /// With the wall pacer's larger lag of `c` while the guest boots.
    pub fn with_catch_up(mut self, c: CatchUp) -> Cushion {
        self.wall = self.wall.with_catch_up(c);
        self
    }

    /// Restart the wall reference (after a pause, or when running unthrottled).
    pub fn rebase(&mut self, now: Instant, guest_ns: u64) {
        self.wall.rebase(now, guest_ns);
        self.full_since = None;
    }

    /// Whether the last [`Cushion::pace`] paced on the fill.
    pub fn on_fill(&self) -> bool {
        self.filling
    }

    /// How long to sleep before the next slice. Call it before each slice, with `pushed` true
    /// when the slice before produced audio (false on a repeat call after a sleep), and the ring
    /// as it is now (`None` without an audio device).
    pub fn pace(
        &mut self,
        now: Instant,
        guest_ns: u64,
        ring: Option<RingView>,
        pushed: bool,
    ) -> Duration {
        if pushed {
            self.last_audio_ns = Some(guest_ns);
        }
        if self.last_audio_ns.is_some_and(|g| g > guest_ns) {
            // guest time went back (a snapshot load): nothing produced since
            self.last_audio_ns = None;
        }
        let quiet = self.last_audio_ns.map(|g| guest_ns - g);
        let full = match ring {
            Some(r) if r.prefill > 0 && quiet.is_some_and(|q| q <= QUIET_NS) => {
                if self.consumed != Some(r.consumed) {
                    self.consumed = Some(r.consumed);
                    self.full_since = None;
                }
                if r.fill >= r.prefill + r.request {
                    let since = *self.full_since.get_or_insert(now);
                    (now.saturating_duration_since(since) <= STALE).then_some(true)
                } else {
                    self.full_since = None;
                    Some(false)
                }
            }
            _ => None,
        };
        self.filling = full.is_some();
        match full {
            Some(full) => {
                if quiet == Some(0) {
                    self.wall.rebase(now, guest_ns);
                }
                if full {
                    self.poll
                } else if quiet == Some(0) {
                    Duration::ZERO
                } else {
                    self.wall.pace(now, guest_ns)
                }
            }
            None => self.wall.pace(now, guest_ns),
        }
    }
}

/// Guest seconds per real second over a sliding window.
#[derive(Clone, Debug)]
pub struct SpeedMeter {
    window: Duration,
    samples: VecDeque<(Instant, u64)>,
}

impl SpeedMeter {
    /// A meter averaging over `window`.
    pub fn new(window: Duration) -> SpeedMeter {
        SpeedMeter {
            window,
            samples: VecDeque::new(),
        }
    }

    /// Record guest time `guest_ns` at `now`.
    pub fn sample(&mut self, now: Instant, guest_ns: u64) {
        if let Some(&(_, g)) = self.samples.back() {
            if guest_ns < g {
                self.samples.clear();
            }
        }
        self.samples.push_back((now, guest_ns));
        while self.samples.len() > 2 {
            let (t, _) = self.samples[1];
            if now.saturating_duration_since(t) >= self.window {
                self.samples.pop_front();
            } else {
                break;
            }
        }
    }

    /// Forget the history (on pause).
    pub fn reset(&mut self) {
        self.samples.clear();
    }

    /// The ratio, once two samples a measurable time apart exist.
    pub fn speed(&self) -> Option<f64> {
        let (t0, g0) = *self.samples.front()?;
        let (t1, g1) = *self.samples.back()?;
        let dt = t1.saturating_duration_since(t0).as_secs_f64();
        (dt > 0.0).then(|| (g1 - g0) as f64 / 1e9 / dt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;

    /// While the guest boots it catches up what a slow stretch cost, up to the larger lag; the
    /// same stretch later is dropped.
    #[test]
    fn a_boot_catches_up_and_a_later_stall_does_not() {
        let ms = Duration::from_millis;
        let c = CatchUp {
            until_ns: 2000 * MS,
            lag: ms(1000),
        };
        // Behind by 350 ms, then a slice that costs nothing: is there time left to sleep?
        let after = |guest0: u64, late: u64| {
            let t0 = Instant::now();
            let mut p = Cushion::new(t0, guest0, ms(100), ms(1)).with_catch_up(c);
            assert_eq!(p.pace(t0 + ms(late), guest0 + MS, None, false), ms(0));
            p.pace(t0 + ms(late), guest0 + 11 * MS, None, false)
        };
        assert_eq!(after(500 * MS, 350), ms(0), "still a debt");
        assert_eq!(after(500 * MS, 1200), ms(10), "too far behind");
        assert_eq!(after(2000 * MS, 350), ms(10), "the boot is over");
        assert_eq!(after(2000 * MS, 90), ms(0), "the ordinary lag");
        // A debt left when the boot is over goes at the first check after it.
        let t0 = Instant::now();
        let mut p = Pacer::new(t0, 1900 * MS, ms(100)).with_catch_up(c);
        assert_eq!(p.pace(t0 + ms(400), 1999 * MS), ms(0));
        assert_eq!(p.pace(t0 + ms(400), 2000 * MS), ms(0));
        assert_eq!(p.pace(t0 + ms(400), 2005 * MS), ms(5));
        // Ahead of real time it waits as ever.
        let mut p = Pacer::new(t0, 0, ms(100)).with_catch_up(c);
        assert_eq!(p.pace(t0, 20 * MS), ms(20));
    }

    #[test]
    fn pacer_sleeps_when_ahead_and_rebases_when_far_behind() {
        let t0 = Instant::now();
        let mut p = Pacer::new(t0, 0, Duration::from_millis(100));
        // 10 ms of guest after 4 ms of wall: sleep 6 ms.
        assert_eq!(
            p.pace(t0 + Duration::from_millis(4), 10 * MS),
            Duration::from_millis(6)
        );
        // Behind by 50 ms: no sleep, no rebase.
        assert_eq!(
            p.pace(t0 + Duration::from_millis(60), 10 * MS),
            Duration::ZERO
        );
        assert_eq!(
            p.pace(t0 + Duration::from_millis(60), 20 * MS),
            Duration::ZERO
        );
        // Behind by 1 s: rebased, so getting faster later does not sprint.
        let t1 = t0 + Duration::from_secs(1);
        assert_eq!(p.pace(t1, 30 * MS), Duration::ZERO);
        assert_eq!(
            p.pace(t1 + Duration::from_millis(1), 32 * MS),
            Duration::from_millis(1)
        );
        // A guest jump backwards (snapshot load) or far forwards rebases.
        assert_eq!(p.pace(t1, MS), Duration::ZERO);
        assert_eq!(p.pace(t1, 10_000 * MS), Duration::ZERO);
        assert_eq!(
            p.pace(t1 + Duration::from_millis(2), 10_005 * MS),
            Duration::from_millis(3)
        );
    }

    #[test]
    fn speed_over_a_window() {
        let t0 = Instant::now();
        let mut m = SpeedMeter::new(Duration::from_secs(1));
        assert_eq!(m.speed(), None);
        m.sample(t0, 0);
        assert_eq!(m.speed(), None);
        // 1/28 of real time.
        for i in 1..=40u64 {
            m.sample(t0 + Duration::from_millis(100 * i), i * 100 * MS / 28);
        }
        let s = m.speed().unwrap();
        assert!((s - 1.0 / 28.0).abs() < 1e-3, "{s}");
        assert!(m.samples.len() <= 12);
        m.sample(t0 + Duration::from_secs(5), 0);
        assert_eq!(m.speed(), None);
        m.reset();
        assert_eq!(m.speed(), None);
    }

    // The emulation thread's loop (`runner::run`: pace before each slice, sleep, ask again)
    // against an audio callback, on a simulated clock. Each slice takes its scripted wall time
    // and then pushes 1 ms of audio; a sleep takes what the pacer asked for (at most 50 ms, as
    // the runner caps it) plus an oversleep; the callback asks for PERIOD frames every
    // PERIOD / RATE seconds through the ring's gate.

    const RATE: u32 = 48_000;
    const PERIOD: usize = 512;
    const OVERSLEEP_NS: u64 = 100_000;
    const FRAMES_PER_SLICE: usize = 48;

    struct Sim {
        ring: Ring,
        c: Cushion,
        t0: Instant,
        wall_ns: u64,
        guest_ns: u64,
        callbacks: u64,
        /// An audio device (the pacer sees the ring and the callback runs).
        device: bool,
        /// The guest produces audio (false: rate 0, as in the boot).
        audio: bool,
        pushed: bool,
        buf: Vec<[f32; 2]>,
        max_fill: usize,
        /// The start of each slice, wall ns.
        starts: Vec<u64>,
    }

    impl Sim {
        fn new(lead_ms: u64, device: bool) -> Sim {
            let ring = Ring::new(lead_frames(Duration::from_millis(250), RATE));
            let lead = lead_frames(Duration::from_millis(lead_ms), RATE);
            ring.set_cushion(lead, lead / 2);
            let t0 = Instant::now();
            Sim {
                ring,
                c: Cushion::new(t0, 0, Duration::from_millis(100), Duration::from_millis(1)),
                t0,
                wall_ns: 0,
                guest_ns: 0,
                callbacks: 0,
                device,
                audio: true,
                pushed: false,
                buf: vec![[0.0; 2]; PERIOD],
                max_fill: 0,
                starts: Vec::new(),
            }
        }

        fn target(&self) -> usize {
            self.ring.prefill() + PERIOD
        }

        fn callbacks_until(&mut self, t: u64) {
            if !self.device {
                return;
            }
            loop {
                let at = self.callbacks * PERIOD as u64 * 1_000_000_000 / u64::from(RATE);
                if at > t {
                    break;
                }
                self.ring.play(&mut self.buf);
                self.callbacks += 1;
            }
        }

        fn slice(&mut self, d_ns: u64) {
            loop {
                self.callbacks_until(self.wall_ns);
                let view = self.device.then(|| RingView::of(&self.ring));
                let pushed = std::mem::take(&mut self.pushed);
                let now = self.t0 + Duration::from_nanos(self.wall_ns);
                let s = self.c.pace(now, self.guest_ns, view, pushed);
                if s.is_zero() {
                    break;
                }
                let s = s.min(Duration::from_millis(50));
                self.wall_ns += s.as_nanos() as u64 + OVERSLEEP_NS;
            }
            self.starts.push(self.wall_ns);
            self.wall_ns += d_ns;
            self.callbacks_until(self.wall_ns);
            self.guest_ns += MS;
            if self.audio && self.device {
                self.ring.push(&[[0.1; 2]; FRAMES_PER_SLICE]);
                self.pushed = true;
            }
            self.max_fill = self.max_fill.max(self.ring.len());
        }

        fn run(&mut self, trace: &[u64]) {
            for &d in trace {
                self.slice(d);
            }
        }

        /// Guest time ahead of wall time, ms.
        fn ahead_ms(&self) -> f64 {
            (self.guest_ns as f64 - self.wall_ns as f64) / 1e6
        }
    }

    /// Today's loop (`Pacer`, sleep after each slice), for comparison: each slice's start.
    fn wall_paced_starts(trace: &[u64]) -> Vec<u64> {
        let t0 = Instant::now();
        let mut p = Pacer::new(t0, 0, Duration::from_millis(100));
        let (mut wall, mut guest) = (0u64, 0u64);
        let mut starts = Vec::new();
        for &d in trace {
            starts.push(wall);
            wall += d;
            guest += MS;
            let s = p.pace(t0 + Duration::from_nanos(wall), guest);
            if !s.is_zero() {
                wall += s.min(Duration::from_millis(50)).as_nanos() as u64 + OVERSLEEP_NS;
            }
        }
        starts
    }

    /// A trace shaped like the warm measurement on the factory OS board (main 98aad29): about
    /// 1.3x on average, 15 to 20 % of slices over 1 ms, and a burst every 3 s that leaves the
    /// guest 74 ms behind real time.
    fn warm_trace(n: usize) -> Vec<u64> {
        let mut x: u64 = 0x2545_f491_4f6c_dd1d;
        (0..n)
            .map(|i| {
                x = x
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                let r = (x >> 33) % 1000;
                if (1500..1557).contains(&(i % 3000)) {
                    2_250_000
                } else if r < 150 {
                    1_100_000 + r * 9_000
                } else {
                    550_000
                }
            })
            .collect()
    }

    /// The stall probe's measure of a trace: speed, the fraction of slices over 1 ms, and the
    /// worst backlog (wall time behind guest time, with catch-up), ms.
    fn shape(trace: &[u64]) -> (f64, f64, f64) {
        let wall: u64 = trace.iter().sum();
        let over = trace.iter().filter(|&&d| d > MS).count();
        let (mut lag, mut worst) = (0i64, 0i64);
        for &d in trace {
            lag = (lag + d as i64 - MS as i64).max(0);
            worst = worst.max(lag);
        }
        (
            trace.len() as f64 * MS as f64 / wall as f64,
            over as f64 / trace.len() as f64,
            worst as f64 / 1e6,
        )
    }

    #[test]
    fn the_warm_trace_has_the_measured_shape() {
        let (speed, over, backlog) = shape(&warm_trace(30_000));
        assert!((1.25..=1.35).contains(&speed), "{speed}");
        assert!((0.15..=0.20).contains(&over), "{over}");
        assert!((72.0..=76.0).contains(&backlog), "{backlog}");
    }

    #[test]
    fn an_80_ms_cushion_rides_out_the_warm_trace() {
        let trace = warm_trace(30_000);
        let mut s = Sim::new(80, true);
        s.run(&trace);
        assert_eq!(s.ring.underruns(), 0);
        assert_eq!(s.ring.overrun_frames(), 0);
        assert!(s.ring.playing());
        assert!(s.c.on_fill());
        // The fill stays at the target (one slice over it at most), never near the capacity.
        assert!(
            s.max_fill <= s.target() + FRAMES_PER_SLICE,
            "{} vs {}",
            s.max_fill,
            s.target()
        );
        // Real time on average: the consumer took what the clock asked for, less the prefill.
        let played = s.ring.consumed() as f64 / f64::from(RATE);
        let wall = s.wall_ns as f64 / 1e9;
        assert!((wall - played) < 0.2, "{wall} {played}");
        // The negative control: today's behaviour (no cushion) skips.
        let mut s0 = Sim::new(0, true);
        s0.run(&trace);
        assert!(s0.ring.underruns() >= 10, "{}", s0.ring.underruns());
    }

    #[test]
    fn a_300_ms_stall_is_one_gap_and_recovers() {
        let mut trace = warm_trace(20_000);
        trace[10_000] = 300_000_000;
        let mut s = Sim::new(80, true);
        s.run(&trace[..10_000]);
        assert_eq!(s.ring.underruns(), 0);
        let before = s.ring.consumed();
        s.run(&trace[10_000..]);
        assert_eq!(s.ring.underruns(), 1);
        assert!(s.ring.playing());
        assert_eq!(s.ring.overrun_frames(), 0);
        // Everything after the gap played: the 10 s less the gap (300 ms less the cushion,
        // plus the re-buffer to the low-water mark).
        let played = (s.ring.consumed() - before) as f64 / f64::from(RATE);
        let wall = (s.wall_ns - s.starts[10_000]) as f64 / 1e9;
        let gap = wall - played;
        assert!((0.2..0.4).contains(&gap), "gap {gap} s");
    }

    #[test]
    fn running_slow_builds_no_debt() {
        // 0.8x for 20 s of guest time, then 3x for 5 s.
        let mut trace = vec![1_250_000u64; 20_000];
        trace.extend(vec![333_000u64; 5_000]);
        let mut s = Sim::new(80, true);
        s.run(&trace[..20_000]);
        assert!(s.ring.underruns() > 0);
        let (g0, w0) = (s.guest_ns, s.wall_ns);
        s.run(&trace[20_000..20_500]);
        // The first 0.5 s of guest at 3x: no faster than real time plus the cushion's refill.
        let refill_ms = (s.target() as f64 / f64::from(RATE)) * 1e3;
        let dw = (s.wall_ns - w0) as f64 / 1e6;
        let dg = (s.guest_ns - g0) as f64 / 1e6;
        assert!(
            dg - dw <= refill_ms + 2.0,
            "guest {dg} ms in {dw} ms of wall"
        );
        let (g1, w1) = (s.guest_ns, s.wall_ns);
        s.run(&trace[20_500..]);
        // Then real time.
        let speed = (s.guest_ns - g1) as f64 / (s.wall_ns - w1) as f64;
        assert!((0.99..1.01).contains(&speed), "{speed}");
        assert_eq!(s.ring.overrun_frames(), 0);
        assert!(s.max_fill <= s.target() + FRAMES_PER_SLICE);
    }

    #[test]
    fn no_device_rate_0_and_lead_0_pace_as_today() {
        let trace = warm_trace(6_000);
        let today = wall_paced_starts(&trace);
        // No device.
        let mut s = Sim::new(80, false);
        s.run(&trace);
        assert_eq!(s.starts, today);
        assert!(!s.c.on_fill());
        // A device, but the guest makes no audio yet: the callback plays silence, uncounted.
        let mut s = Sim::new(80, true);
        s.audio = false;
        s.run(&trace);
        assert_eq!(s.starts, today);
        assert_eq!(s.ring.underruns(), 0);
        // Lead 0: today's pacing, and today's ring (every short callback counts).
        let mut s = Sim::new(0, true);
        s.run(&trace);
        assert_eq!(s.starts, today);
        assert!(!s.c.on_fill());
        assert!(s.ring.underruns() > 0);
    }

    #[test]
    fn handing_over_between_the_clock_and_the_fill_neither_jumps_nor_sprints() {
        // 1.5x throughout; no audio for 2 s (the boot), audio for 5 s, none for 3 s, audio again.
        let trace = vec![666_667u64; 2_000];
        let mut s = Sim::new(80, true);
        s.audio = false;
        s.run(&trace);
        assert!(s.ahead_ms().abs() < 2.0, "{}", s.ahead_ms());
        let a0 = s.ahead_ms();
        // Audio starts: the cushion is built once, then the fill holds real time.
        s.audio = true;
        let mut most = f64::MIN;
        for _ in 0..5_000 {
            s.slice(666_667);
            most = most.max(s.ahead_ms());
        }
        let cushion_ms = s.target() as f64 / f64::from(RATE) * 1e3;
        assert!(most - a0 <= cushion_ms + 2.0, "{most} {a0} {cushion_ms}");
        assert!(s.c.on_fill());
        assert_eq!(s.ring.underruns(), 0);
        // Audio stops: the wall clock takes over from the last audio, at real time.
        s.audio = false;
        let a1 = s.ahead_ms();
        for _ in 0..3_000 {
            s.slice(666_667);
            assert!((s.ahead_ms() - a1).abs() < 2.0, "{} {a1}", s.ahead_ms());
        }
        assert!(!s.c.on_fill());
        // The ring played out what it held: the end of the stream is one underrun.
        assert_eq!(s.ring.underruns(), 1);
        // And back: the cushion is built again, then real time.
        s.audio = true;
        let a2 = s.ahead_ms();
        for _ in 0..3_000 {
            s.slice(666_667);
            assert!(s.ahead_ms() - a2 <= cushion_ms + 2.0);
        }
        assert!(s.c.on_fill());
        assert_eq!(s.ring.underruns(), 1);
    }

    #[test]
    fn a_consumer_that_stops_hands_back_to_the_clock() {
        let trace = vec![500_000u64; 3_000];
        let mut s = Sim::new(80, true);
        s.run(&trace);
        assert!(s.c.on_fill());
        // The device stops calling back: within STALE the wall clock paces (the guest keeps
        // going at real time; the ring fills up and drops).
        s.device = false;
        let (g0, w0) = (s.guest_ns, s.wall_ns);
        let saw = s.ring.len();
        // the pacer still sees the ring, but nothing drains it
        for _ in 0..2_000 {
            s.callbacks_until(0);
            let view = Some(RingView::of(&s.ring));
            let pushed = std::mem::take(&mut s.pushed);
            let now = s.t0 + Duration::from_nanos(s.wall_ns);
            let d = s.c.pace(now, s.guest_ns, view, pushed);
            if d.is_zero() {
                s.wall_ns += 500_000;
                s.guest_ns += MS;
                s.ring.push(&[[0.1; 2]; FRAMES_PER_SLICE]);
                s.pushed = true;
            } else {
                s.wall_ns += d.min(Duration::from_millis(50)).as_nanos() as u64 + OVERSLEEP_NS;
            }
        }
        assert!(!s.c.on_fill());
        assert!(s.ring.len() > saw);
        let speed = (s.guest_ns - g0) as f64 / (s.wall_ns - w0) as f64;
        // 250 ms of the first second waiting, then real time
        assert!((0.6..1.01).contains(&speed), "{speed}");
    }
}
