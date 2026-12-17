//! The panel's audio meter (`docs/frontend.md`, "The panel", Audio): per channel the peak and
//! the RMS of what is played, in dBFS, a peak hold, a clip indicator, and a short oscilloscope
//! trace.
//!
//! What is measured is the platform's stereo output as the emulation thread pulls it each slice
//! (`Platform::pull_audio`: the DAC tap's two slots, or the USB Audio stream with
//! `--usb-audio`), at the platform's rate, before the resampler: the same samples the audio
//! device plays, with or without a device. Full scale is 1.0 (`os.rs` scales a 32-bit word by
//! 2^31).
//!
//! Three steps, so the emulation thread's share is a pass over each slice's samples (about 48
//! frames at 48 kHz) and a copy of the trace at a publish:
//!
//! - [`MeterTap`] on the emulation thread: sums since the last publish (frames, peak, sum of
//!   squares, clipped samples) and a ring of the last [`SCOPE_FRAMES`] frames;
//! - [`Meter`] in `runner::Published`: what a publish adds, accumulated ([`Meter::merge`]) until
//!   the window takes it, so a window that reads less often than the thread publishes (or a
//!   socket in between, `crate::remote`) loses no peak;
//! - [`MeterView`] on the window's thread, stepped every frame the window paints: the needles'
//!   ballistics (the peak up at once and down [`FALL_DB_S`], the RMS with
//!   [`RMS_ATTACK_S`] / [`RMS_RELEASE_S`], the hold, the clip latch) from the wall clock, the
//!   trace, and the spectrum's bands (`crate::spectrum`) with the same kind of ballistics.
//!
//! dBFS here is `20 log10` of the level against full scale for both the peak and the RMS (a
//! full-scale sine reads 0 dBFS peak and -3.0 dBFS RMS; no +3 dB sine correction).

/// Frames in the oscilloscope trace published (21 ms at 48 kHz); the panel shows half of it
/// from a rising zero crossing in the first half ([`trigger`]).
pub const SCOPE_FRAMES: usize = 1024;

/// A sample at or above this magnitude is clipped: within one 16-bit step of full scale.
pub const CLIP: f32 = 1.0 - 1.0 / 32768.0;

/// The lowest level shown, dBFS; silence and anything below read as this.
pub const FLOOR_DB: f32 = -90.0;

/// How long the peak hold stays before it falls to the peak, seconds.
pub const HOLD_S: f64 = 1.5;

/// How long the clip indicator stays lit after the last clipped sample, seconds.
pub const CLIP_S: f64 = 3.0;

/// The meter's figures since the window last took them (`runner::Published::meter`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Meter {
    /// Frames measured.
    pub frames: u64,
    /// The largest magnitude per channel (left, right).
    pub peak: [f32; 2],
    /// The sum of squares per channel.
    pub sum_sq: [f64; 2],
    /// Samples at or above [`CLIP`] per channel.
    pub clipped: [u64; 2],
    /// The platform's rate at the last slice measured, Hz (0: no audio yet).
    pub rate: u32,
    /// The last [`SCOPE_FRAMES`] frames as of the latest publish, oldest first; empty when no
    /// audio has come since the window last took it.
    pub scope: Vec<[f32; 2]>,
}

impl Meter {
    /// Add `newer` (the figures of a later publish) to these.
    pub fn merge(&mut self, newer: Meter) {
        self.frames += newer.frames;
        for c in 0..2 {
            self.peak[c] = self.peak[c].max(newer.peak[c]);
            self.sum_sq[c] += newer.sum_sq[c];
            self.clipped[c] += newer.clipped[c];
        }
        if newer.rate != 0 {
            self.rate = newer.rate;
        }
        if !newer.scope.is_empty() {
            self.scope = newer.scope;
        }
    }

    /// The RMS level of channel `c` (0 with no frames).
    pub fn rms(&self, c: usize) -> f32 {
        if self.frames == 0 {
            0.0
        } else {
            (self.sum_sq[c] / self.frames as f64).sqrt() as f32
        }
    }
}

/// A level as dBFS, [`FLOOR_DB`] at or below it.
pub fn db(level: f32) -> f32 {
    if level <= 0.0 {
        FLOOR_DB
    } else {
        (20.0 * level.log10()).max(FLOOR_DB)
    }
}

/// The emulation thread's part ([`crate::runner::Engine`]): fed each slice's samples, read at
/// each publish.
#[derive(Clone, Debug)]
pub struct MeterTap {
    acc: Meter,
    ring: Vec<[f32; 2]>,
    at: usize,
    fresh: bool,
}

impl Default for MeterTap {
    fn default() -> Self {
        MeterTap {
            acc: Meter::default(),
            ring: vec![[0.0; 2]; SCOPE_FRAMES],
            at: 0,
            fresh: false,
        }
    }
}

impl MeterTap {
    pub fn new() -> MeterTap {
        MeterTap::default()
    }

    /// A slice's samples at `rate` Hz.
    pub fn push(&mut self, samples: &[[f32; 2]], rate: u32) {
        if samples.is_empty() {
            return;
        }
        let a = &mut self.acc;
        a.frames += samples.len() as u64;
        a.rate = rate;
        for s in samples {
            for (c, &x) in s.iter().enumerate() {
                let v = x.abs();
                a.peak[c] = a.peak[c].max(v);
                a.sum_sq[c] += f64::from(x) * f64::from(x);
                a.clipped[c] += u64::from(v >= CLIP);
            }
        }
        // the ring keeps the newest SCOPE_FRAMES
        let tail = &samples[samples.len().saturating_sub(SCOPE_FRAMES)..];
        for s in tail {
            self.ring[self.at] = *s;
            self.at = (self.at + 1) % SCOPE_FRAMES;
        }
        self.fresh = true;
    }

    /// Add the figures since the last publish to `out` (which keeps them until the window takes
    /// it) and, if audio came since, the trace.
    pub fn publish(&mut self, out: &mut Meter) {
        let mut m = std::mem::take(&mut self.acc);
        if std::mem::take(&mut self.fresh) {
            m.scope = self.ring[self.at..]
                .iter()
                .chain(&self.ring[..self.at])
                .copied()
                .collect();
        }
        out.merge(m);
    }
}

/// Where the trace's shown half starts: the first rising zero crossing of the left channel (or
/// the right, if the left has none) in the first half of `scope`, else at the half.
pub fn trigger(scope: &[[f32; 2]]) -> usize {
    let half = scope.len() / 2;
    for c in [0, 1] {
        if let Some(i) = (1..half).find(|&i| scope[i - 1][c] < 0.0 && scope[i][c] >= 0.0) {
            return i;
        }
    }
    half
}

/// One channel as the panel shows it: the meter's needles after their ballistics.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Level {
    /// The peak, dBFS: rises at once, falls [`FALL_DB_S`].
    pub peak_db: f32,
    /// The RMS, dBFS: rises with [`RMS_ATTACK_S`], falls with [`RMS_RELEASE_S`].
    pub rms_db: f32,
    /// The held peak, dBFS: stays [`HOLD_S`], then falls [`FALL_DB_S`].
    pub hold_db: f32,
    /// A sample clipped within the last [`CLIP_S`].
    pub clip: bool,
}

impl Default for Level {
    fn default() -> Self {
        Level {
            peak_db: FLOOR_DB,
            rms_db: FLOOR_DB,
            hold_db: FLOOR_DB,
            clip: false,
        }
    }
}

/// How fast the peak and a held peak (and a spectrum band's hold) fall, dB a second.
pub const FALL_DB_S: f32 = 24.0;

/// How fast a spectrum band falls, dB a second.
pub const BAND_FALL_DB_S: f32 = 48.0;

/// The RMS needle's time constants rising and falling, seconds.
pub const RMS_ATTACK_S: f32 = 0.03;
pub const RMS_RELEASE_S: f32 = 0.3;

/// No audio for this long (a paused or stopped guest) reads as silence, seconds.
pub const STALE_S: f64 = 0.1;

/// A frame's wall-time step is taken as at most this, seconds (a window that was hidden does
/// not jump).
const MAX_DT: f64 = 0.25;

/// A needle at `at` dB toward `to`: up at once, down `fall` dB a second over `dt`, never below
/// `to`.
fn fall_toward(at: f32, to: f32, fall: f32, dt: f32) -> f32 {
    if to >= at {
        to
    } else {
        (at - fall * dt).max(to)
    }
}

/// A held peak at `hold` (held since `since`) after the needle reached `v` at `now`: it rises
/// with the needle, stays [`HOLD_S`], then falls [`FALL_DB_S`] (not below the needle).
fn hold_after(hold: &mut (f32, f64), v: f32, now: f64, dt: f32) {
    if v >= hold.0 {
        *hold = (v, now);
    } else if now - hold.1 >= HOLD_S {
        hold.0 = (hold.0 - FALL_DB_S * dt).max(v);
    }
}

/// The window's part: what came since the last frame, the needles' ballistics, the holds, the
/// clip latches, the trace and the spectrum (`crate::spectrum`). [`MeterView::refresh`] runs
/// every frame the window paints, so the needles move at the display's rate whatever the rate
/// the figures come at.
#[derive(Clone, Debug)]
pub struct MeterView {
    pending: Meter,
    /// The latest figures per channel (peak, RMS, dBFS), and when audio last came.
    input: [(f32, f32); 2],
    audio_at: Option<f64>,
    /// The last refresh's wall time.
    at: Option<f64>,
    hold: [(f32, f64); 2],
    clip_at: [Option<f64>; 2],
    /// The levels as of the last [`MeterView::refresh`].
    pub levels: [Level; 2],
    /// The trace's shown half (from [`trigger`]), as of the last refresh.
    pub scope: Vec<[f32; 2]>,
    /// The spectrum's bands as of the last refresh, dB (`crate::spectrum::FLOOR_DB` at least),
    /// and each one's held peak.
    pub bands: [f32; crate::spectrum::BANDS],
    pub band_holds: [f32; crate::spectrum::BANDS],
    band_input: [f32; crate::spectrum::BANDS],
    band_hold_at: [f64; crate::spectrum::BANDS],
    /// The platform's rate, Hz (0: not known yet).
    rate: u32,
    /// Whether any audio has been measured.
    pub seen: bool,
}

impl Default for MeterView {
    fn default() -> Self {
        MeterView::new()
    }
}

impl MeterView {
    pub fn new() -> MeterView {
        use crate::spectrum::{BANDS, FLOOR_DB as SF};
        MeterView {
            pending: Meter::default(),
            input: [(FLOOR_DB, FLOOR_DB); 2],
            audio_at: None,
            at: None,
            hold: [(FLOOR_DB, 0.0); 2],
            clip_at: [None; 2],
            levels: [Level::default(); 2],
            scope: Vec::new(),
            bands: [SF; BANDS],
            band_holds: [SF; BANDS],
            band_input: [SF; BANDS],
            band_hold_at: [0.0; BANDS],
            rate: 0,
            seen: false,
        }
    }

    /// Figures taken from the published snapshot.
    pub fn add(&mut self, m: Meter) {
        self.pending.merge(m);
    }

    /// One step of the needles at wall time `now_s` (each frame the window paints): what came
    /// since the last step sets what the needles go toward (no audio for [`STALE_S`]: silence);
    /// the peak and the spectrum's bands rise at once and fall steadily, the RMS follows with
    /// its time constants, the holds stay [`HOLD_S`] and fall, the clip indicator stays lit
    /// [`CLIP_S`]. The first step after [`MeterView::new`] takes what came as it is.
    pub fn refresh(&mut self, now_s: f64) {
        use crate::spectrum::{bands, BANDS, FLOOR_DB as SF};
        let m = std::mem::take(&mut self.pending);
        let first = self.at.is_none();
        let dt = self.at.map_or(0.0, |t| (now_s - t).clamp(0.0, MAX_DT)) as f32;
        self.at = Some(now_s);
        if m.rate != 0 {
            self.rate = m.rate;
        }
        if !m.scope.is_empty() {
            self.band_input = bands(&m.scope, self.rate);
            let t = trigger(&m.scope);
            let n = m.scope.len() / 2;
            self.scope = m.scope[t..(t + n).min(m.scope.len())].to_vec();
        }
        if m.frames > 0 {
            self.seen = true;
            self.audio_at = Some(now_s);
            for c in 0..2 {
                self.input[c] = (db(m.peak[c]), db(m.rms(c)));
            }
        } else if self.audio_at.is_some_and(|t| now_s - t >= STALE_S) {
            self.input = [(FLOOR_DB, FLOOR_DB); 2];
            self.band_input = [SF; BANDS];
        }
        for c in 0..2 {
            if m.clipped[c] > 0 {
                self.clip_at[c] = Some(now_s);
            }
            let (peak, rms) = self.input[c];
            let l = &mut self.levels[c];
            l.clip = self.clip_at[c].is_some_and(|t| now_s - t < CLIP_S);
            if first {
                (l.peak_db, l.rms_db) = (peak, rms);
            } else {
                l.peak_db = fall_toward(l.peak_db, peak, FALL_DB_S, dt);
                let tau = if rms > l.rms_db {
                    RMS_ATTACK_S
                } else {
                    RMS_RELEASE_S
                };
                l.rms_db += (rms - l.rms_db) * (1.0 - (-dt / tau).exp());
                if (l.rms_db - rms).abs() < 0.01 {
                    l.rms_db = rms;
                }
            }
            hold_after(&mut self.hold[c], l.peak_db, now_s, dt);
            l.hold_db = self.hold[c].0;
        }
        for i in 0..BANDS {
            let to = self.band_input[i];
            self.bands[i] = if first {
                to
            } else {
                fall_toward(self.bands[i], to, BAND_FALL_DB_S, dt)
            };
            let mut h = (self.band_holds[i], self.band_hold_at[i]);
            hold_after(&mut h, self.bands[i], now_s, dt);
            (self.band_holds[i], self.band_hold_at[i]) = h;
        }
    }

    /// Whether the meter shows anything moving above `floor_db` (the bars' floor): signal, a
    /// needle or a hold still falling, a band above the spectrum's floor, a clip indicator lit.
    /// The window paints every frame while this holds, and not for the meter otherwise.
    pub fn active(&self, floor_db: f32) -> bool {
        let lit = |v: f32| v > floor_db;
        self.levels
            .iter()
            .any(|l| lit(l.peak_db) || lit(l.rms_db) || lit(l.hold_db) || l.clip)
            || self.input.iter().any(|&(p, _)| lit(p))
            || self
                .band_holds
                .iter()
                .any(|&b| b > crate::spectrum::FLOOR_DB)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(n: usize, amp: f32, period: usize) -> Vec<[f32; 2]> {
        (0..n)
            .map(|i| {
                let v = amp * (i as f32 * std::f32::consts::TAU / period as f32).sin();
                [v, -v / 2.0]
            })
            .collect()
    }

    #[test]
    fn peak_rms_and_clip_of_a_sine() {
        let mut tap = MeterTap::new();
        let s = sine(4800, 0.5, 48);
        for chunk in s.chunks(48) {
            tap.push(chunk, 48_000);
        }
        let mut m = Meter::default();
        tap.publish(&mut m);
        assert_eq!(m.frames, 4800);
        assert_eq!(m.rate, 48_000);
        assert!((db(m.peak[0]) - (-6.02)).abs() < 0.05, "{}", db(m.peak[0]));
        assert!((db(m.rms(0)) - (-9.03)).abs() < 0.05, "{}", db(m.rms(0)));
        assert!((db(m.peak[1]) - (-12.04)).abs() < 0.05);
        assert_eq!(m.clipped, [0, 0]);
        assert_eq!(m.scope.len(), SCOPE_FRAMES);
        assert_eq!(m.scope.last(), s.last(), "the newest frame last");
        // a clipped sample on the right only
        tap.push(&[[0.1, -1.0]], 48_000);
        let mut m2 = Meter::default();
        tap.publish(&mut m2);
        assert_eq!(m2.clipped, [0, 1]);
        assert_eq!(m2.frames, 1);
        // nothing new: no trace, no frames
        let mut m3 = Meter::default();
        tap.publish(&mut m3);
        assert_eq!(m3, Meter::default());
    }

    #[test]
    fn publishes_accumulate_until_taken() {
        let mut tap = MeterTap::new();
        let mut out = Meter::default();
        tap.push(&[[0.9, 0.0]], 48_000);
        tap.publish(&mut out);
        tap.push(&[[0.1, 0.2]], 48_000);
        tap.publish(&mut out);
        // the loud first publish is not lost to the quiet second
        assert_eq!(out.frames, 2);
        assert_eq!(out.peak, [0.9, 0.2]);
        assert_eq!(out.scope.len(), SCOPE_FRAMES);
        assert_eq!(out.scope[SCOPE_FRAMES - 2..], [[0.9, 0.0], [0.1, 0.2]]);
    }

    fn block(peak: f32, clipped: u64) -> Meter {
        Meter {
            frames: 768,
            peak: [peak, 0.0],
            sum_sq: [f64::from(peak * peak) * 768.0, 0.0],
            clipped: [clipped, 0],
            rate: 48_000,
            scope: Vec::new(),
        }
    }

    /// Steps of the needles at 60 frames a second from `from` to `to` seconds, a block of
    /// `peak` every 16 ms (the emulator's publish) while `peak` is `Some`.
    fn run(v: &mut MeterView, from: f64, to: f64, peak: Option<f32>) {
        let mut t = from;
        let mut next_block = from;
        while t < to - 1e-9 {
            if let Some(p) = peak {
                if t >= next_block {
                    v.add(block(p, 0));
                    next_block += 0.016;
                }
            }
            v.refresh(t);
            t += 1.0 / 60.0;
        }
    }

    #[test]
    fn the_peak_rises_at_once_and_falls_steadily() {
        let mut v = MeterView::new();
        v.refresh(0.0);
        v.add(block(0.5, 0));
        v.refresh(1.0 / 60.0);
        assert!(
            (v.levels[0].peak_db + 6.02).abs() < 0.01,
            "attack in one frame"
        );
        // quiet: the needle falls FALL_DB_S, frame by frame, not in steps of a block
        let mut last = v.levels[0].peak_db;
        let mut t = 2.0 / 60.0;
        while t < 0.5 {
            v.add(block(0.001, 0));
            v.refresh(t);
            let fell = last - v.levels[0].peak_db;
            assert!(
                (fell - FALL_DB_S / 60.0).abs() < 0.05,
                "{fell} dB at {t}: a steady fall"
            );
            last = v.levels[0].peak_db;
            t += 1.0 / 60.0;
        }
        // settles at the input (-60 dBFS), not below
        run(&mut v, 0.5, 4.0, Some(0.001));
        assert!((v.levels[0].peak_db + 60.0).abs() < 0.01);
    }

    #[test]
    fn the_rms_follows_with_its_time_constants() {
        let mut v = MeterView::new();
        v.refresh(0.0);
        // a steady tone at -6 dBFS RMS (a block's peak equals its RMS here)
        run(&mut v, 0.0, RMS_ATTACK_S as f64 + 0.004, Some(0.5));
        let a = v.levels[0].rms_db;
        // after one attack time constant: about 63 % of the way from the floor (-90 to -6)
        assert!(a > -90.0 + 0.5 * 84.0 && a < -6.0 - 0.2 * 84.0, "{a}");
        run(&mut v, RMS_ATTACK_S as f64 + 0.004, 0.5, Some(0.5));
        assert!((v.levels[0].rms_db + 6.02).abs() < 0.05, "settled");
        // the tone stops: falls with the release, slower than the rise
        run(&mut v, 0.5, 0.5 + RMS_RELEASE_S as f64, Some(0.0));
        let r = v.levels[0].rms_db;
        assert!(r < -6.0 - 0.5 * 84.0 && r > -90.0 + 0.2 * 84.0, "{r}");
    }

    #[test]
    fn the_hold_stays_then_falls_and_the_clip_latches() {
        let mut v = MeterView::new();
        v.refresh(0.0);
        v.add(block(1.0, 1));
        v.refresh(0.01);
        assert_eq!(v.levels[0].peak_db, 0.0);
        assert!(v.levels[0].clip);
        assert_eq!(v.levels[1].peak_db, FLOOR_DB, "silence reads as the floor");
        run(&mut v, 0.02, 1.4, Some(0.1));
        assert!((v.levels[0].peak_db + 20.0).abs() < 1e-3, "the needle fell");
        assert_eq!(v.levels[0].hold_db, 0.0, "held");
        assert!(v.levels[0].clip, "latched");
        // after HOLD_S the hold falls at FALL_DB_S down to the needle
        run(&mut v, 1.4, 1.51 + 0.5, Some(0.1));
        let h = v.levels[0].hold_db;
        assert!(h < -8.0 && h > -16.0, "{h}: falling, not dropped");
        run(&mut v, 2.01, 3.5, Some(0.1));
        assert!(
            (v.levels[0].hold_db + 20.0).abs() < 1e-3,
            "down to the needle"
        );
        assert!(!v.levels[0].clip, "the latch goes out");
    }

    #[test]
    fn no_audio_reads_as_silence_and_the_meter_goes_quiet() {
        let mut v = MeterView::new();
        v.refresh(0.0);
        run(&mut v, 0.0, 0.5, Some(0.5));
        assert!(v.active(-60.0));
        // a gap shorter than STALE_S between blocks keeps the input
        v.refresh(0.5 + STALE_S / 2.0);
        assert!((v.levels[0].peak_db + 6.02).abs() < 0.01);
        // the guest paused: everything falls to the floor, then nothing moves
        run(&mut v, 0.6, 6.0, None);
        assert_eq!(v.levels[0].peak_db, FLOOR_DB);
        assert_eq!(v.levels[0].hold_db, FLOOR_DB);
        assert!(v.levels[0].rms_db < -60.0);
        assert!(!v.active(-60.0), "{:?}", v.levels);
        // silence played (zeros) is quiet too
        run(&mut v, 6.0, 7.0, Some(0.0));
        assert!(!v.active(-60.0));
    }

    #[test]
    fn the_spectrum_rises_falls_and_holds() {
        use crate::spectrum::{band_edges, BANDS, FLOOR_DB as SF};
        let tone: Vec<[f32; 2]> = (0..SCOPE_FRAMES)
            .map(|i| {
                let v = 0.5 * (std::f32::consts::TAU * 1000.0 * i as f32 / 48_000.0).sin();
                [v, v]
            })
            .collect();
        let band = (0..BANDS)
            .find(|&i| (band_edges(i).0..band_edges(i).1).contains(&1000.0))
            .unwrap();
        let mut v = MeterView::new();
        v.refresh(0.0);
        v.add(Meter {
            frames: 768,
            peak: [0.5; 2],
            rate: 48_000,
            scope: tone,
            ..Meter::default()
        });
        v.refresh(0.016);
        assert!(v.bands[band] > -8.0, "{:?}", v.bands);
        assert_eq!(v.band_holds[band], v.bands[band]);
        let top = v.bands[band];
        // nothing more comes: after STALE_S the band falls BAND_FALL_DB_S, the hold stays
        run(&mut v, 0.032, 0.6, None);
        let fell = top - v.bands[band];
        let want = BAND_FALL_DB_S * (0.6 - 0.016 - STALE_S as f32);
        assert!((fell - want).abs() < 2.0, "{fell} against {want}");
        assert_eq!(v.band_holds[band], top);
        run(&mut v, 0.6, 6.0, None);
        assert_eq!(v.bands[band], SF);
        assert_eq!(v.band_holds[band], SF);
        assert!(!v.active(-60.0));
    }

    #[test]
    fn the_trace_starts_at_a_rising_zero_crossing() {
        let mut s = sine(SCOPE_FRAMES, 0.5, 64);
        // start a quarter period in, past the crossing at 0
        s.rotate_left(16);
        let t = trigger(&s);
        assert_eq!(t, 48);
        assert!(s[t - 1][0] < 0.0 && s[t][0] >= 0.0);
        assert_eq!(trigger(&[[0.0, 0.0]; 8]), 4, "no crossing: the half");
    }
}
