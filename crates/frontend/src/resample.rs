//! A streaming linear-interpolation resampler for stereo frames, from the platform's rate to
//! the audio device's. The fractional read position carries across calls, so chunk boundaries
//! neither drop nor duplicate samples and the output count does not drift. Linear interpolation
//! is enough for monitoring the emulator; it is not a mastering-grade converter.

/// The resampler.
#[derive(Clone, Debug)]
pub struct Resampler {
    in_rate: u32,
    out_rate: u32,
    step: f64,
    /// The next output's position, in input samples, with the held sample at 0 and the next
    /// chunk's samples at 1, 2, ….
    t: f64,
    prev: [f32; 2],
    primed: bool,
}

impl Resampler {
    /// From `in_rate` to `out_rate` Hz.
    pub fn new(in_rate: u32, out_rate: u32) -> Resampler {
        let mut r = Resampler {
            in_rate: 0,
            out_rate: 0,
            step: 1.0,
            t: 0.0,
            prev: [0.0; 2],
            primed: false,
        };
        r.set_rates(in_rate, out_rate);
        r
    }

    /// Change the rates mid-stream (the position is kept).
    pub fn set_rates(&mut self, in_rate: u32, out_rate: u32) {
        // The next output's distance from the held sample is a time; keep it as one when the
        // input rate changes (in input samples it scales with the rate).
        if self.primed && self.in_rate > 0 {
            self.t *= f64::from(in_rate.max(1)) / f64::from(self.in_rate);
        }
        self.in_rate = in_rate.max(1);
        self.out_rate = out_rate.max(1);
        self.step = f64::from(self.in_rate) / f64::from(self.out_rate);
    }

    /// The input rate.
    pub fn in_rate(&self) -> u32 {
        self.in_rate
    }

    /// The output rate.
    pub fn out_rate(&self) -> u32 {
        self.out_rate
    }

    /// Resample `input`, appending to `out`.
    pub fn process(&mut self, input: &[[f32; 2]], out: &mut Vec<[f32; 2]>) {
        if input.is_empty() {
            return;
        }
        if !self.primed {
            // The first sample is held and the first output lands on it.
            self.prev = input[0];
            self.primed = true;
            self.t = 0.0;
            return self.process(&input[1..], out);
        }
        let n = input.len();
        let at = |i: usize| if i == 0 { self.prev } else { input[i - 1] };
        // An output exactly on the chunk's last sample is emitted now (f = 0); one between it
        // and the next chunk's first waits for that chunk.
        while self.t <= n as f64 {
            let i = self.t.floor() as usize;
            let f = (self.t - i as f64) as f32;
            let (a, b) = (at(i), at((i + 1).min(n)));
            out.push([a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f]);
            self.t += self.step;
        }
        self.t -= n as f64;
        self.prev = input[n - 1];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(r: &mut Resampler, input: &[[f32; 2]], chunk: usize) -> Vec<[f32; 2]> {
        let mut out = Vec::new();
        for c in input.chunks(chunk) {
            r.process(c, &mut out);
        }
        out
    }

    #[test]
    fn identity_is_exact_across_chunks() {
        let input: Vec<[f32; 2]> = (0..1000).map(|i| [i as f32, -(i as f32)]).collect();
        let out = run(&mut Resampler::new(48_000, 48_000), &input, 37);
        assert_eq!(out.len(), 1000);
        assert_eq!(out, input);
    }

    #[test]
    fn dc_passes_unchanged() {
        let input = vec![[0.25f32, -0.5]; 10_000];
        for (a, b) in [(48_000, 44_100), (44_100, 48_000), (32_000, 96_000)] {
            let out = run(&mut Resampler::new(a, b), &input, 101);
            assert!(out.iter().all(|s| *s == [0.25, -0.5]), "{a}->{b}");
        }
    }

    #[test]
    fn upsampling_interpolates_a_ramp() {
        let input: Vec<[f32; 2]> = (0..100).map(|i| [i as f32, 0.0]).collect();
        let out = run(&mut Resampler::new(24_000, 48_000), &input, 7);
        // Outputs at input positions 0, 0.5, 1, 1.5, ...
        for (k, s) in out.iter().enumerate() {
            assert!((s[0] - k as f32 * 0.5).abs() < 1e-4, "{k}: {}", s[0]);
        }
        assert_eq!(out.len(), 199);
    }

    #[test]
    fn long_run_count_does_not_drift() {
        let mut r = Resampler::new(48_000, 44_100);
        let chunk = vec![[0.0f32; 2]; 480];
        let mut out = Vec::new();
        let mut total_in = 0u64;
        for i in 0..1000 {
            // Odd chunk sizes, too.
            let n = if i % 3 == 0 { 479 } else { 480 };
            r.process(&chunk[..n], &mut out);
            total_in += n as u64;
        }
        let expected = total_in as f64 * 44_100.0 / 48_000.0;
        assert!(
            (out.len() as f64 - expected).abs() <= 1.0,
            "{} vs {expected}",
            out.len()
        );
    }

    #[test]
    fn rate_change_mid_stream() {
        let mut r = Resampler::new(48_000, 44_100);
        let mut out = Vec::new();
        r.process(&[[1.0, 1.0]; 300], &mut out);
        r.set_rates(96_000, 44_100);
        r.process(&[[1.0, 1.0]; 300], &mut out);
        r.set_rates(8_000, 44_100);
        r.process(&[[1.0, 1.0]; 3], &mut out);
        r.process(&[], &mut out);
        assert!(out.iter().all(|s| *s == [1.0, 1.0]));
        assert_eq!((r.in_rate(), r.out_rate()), (8_000, 44_100));
        let approx = 300.0 * 44.1 / 48.0 + 300.0 * 44.1 / 96.0 + 3.0 * 44.1 / 8.0;
        assert!((out.len() as f64 - approx).abs() < 3.0, "{}", out.len());
    }
}
