//! The panel's spectrum analyser: the audio trace's frames ([`crate::meter::SCOPE_FRAMES`]
//! of them, as each publish brings them) through a Hann window and a radix-2 FFT, read into
//! [`BANDS`] bands spaced evenly in log frequency from [`LOW_HZ`] to [`HIGH_HZ`] (about a third of
//! an octave each), in dB against a full-scale sine (a sine of amplitude 1 reads 0 dB in its
//! band), the two channels' power averaged.
//!
//! A band's level is the largest bin whose centre is in the band; a band narrower than a bin
//! (the lowest, at 1024 frames and 48 kHz a bin is 47 Hz) reads the spectrum interpolated at its
//! centre. The window's [`crate::meter::MeterView`] smooths the bands with the meter's
//! ballistics (instant attack, a steady fall, a held peak).

use std::f32::consts::TAU;

/// The bands shown.
pub const BANDS: usize = 24;

/// The lowest band's lower edge and the highest band's upper edge, Hz.
pub const LOW_HZ: f32 = 50.0;
pub const HIGH_HZ: f32 = 20_000.0;

/// The lowest level shown, dB; below reads as this.
pub const FLOOR_DB: f32 = -72.0;

/// Band `i`'s edges, Hz.
pub fn band_edges(i: usize) -> (f32, f32) {
    let r = (HIGH_HZ / LOW_HZ).powf(1.0 / BANDS as f32);
    (LOW_HZ * r.powi(i as i32), LOW_HZ * r.powi(i as i32 + 1))
}

/// An in-place radix-2 FFT of `re`, `im` (their length a power of two).
pub fn fft(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    debug_assert!(n.is_power_of_two() && im.len() == n);
    // bit-reversed order
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let step = -TAU / len as f32;
        for start in (0..n).step_by(len) {
            for k in 0..len / 2 {
                let (s, c) = (step * k as f32).sin_cos();
                let (a, b) = (start + k, start + k + len / 2);
                let tr = re[b] * c - im[b] * s;
                let ti = re[b] * s + im[b] * c;
                re[b] = re[a] - tr;
                im[b] = im[a] - ti;
                re[a] += tr;
                im[a] += ti;
            }
        }
        len <<= 1;
    }
}

/// The bands of `frames` (stereo, oldest first; the largest power of two of them is used) at
/// `rate` Hz, dB ([`FLOOR_DB`] at the least). Silence, too few frames or no rate: all at the floor.
pub fn bands(frames: &[[f32; 2]], rate: u32) -> [f32; BANDS] {
    let mut out = [FLOOR_DB; BANDS];
    if frames.len() < 64 || rate == 0 {
        return out;
    }
    let n = 1usize << (usize::BITS - 1 - frames.len().leading_zeros());
    let frames = &frames[frames.len() - n..];
    // both channels in one complex FFT (left real, right imaginary), split after
    let mut re = vec![0f32; n];
    let mut im = vec![0f32; n];
    for (i, f) in frames.iter().enumerate() {
        let w = 0.5 - 0.5 * (TAU * i as f32 / n as f32).cos();
        re[i] = f[0] * w;
        im[i] = f[1] * w;
    }
    fft(&mut re, &mut im);
    // a sine of amplitude A peaks at A n / 4 through the Hann window
    let scale = 4.0 / n as f32;
    let mag: Vec<f32> = (0..=n / 2)
        .map(|k| {
            let m = (n - k) % n;
            let (lr, li) = ((re[k] + re[m]) / 2.0, (im[k] - im[m]) / 2.0);
            let (rr, ri) = ((im[k] + im[m]) / 2.0, (re[m] - re[k]) / 2.0);
            let pl = lr * lr + li * li;
            let pr = rr * rr + ri * ri;
            ((pl + pr) / 2.0).sqrt() * scale
        })
        .collect();
    let bin = rate as f32 / n as f32;
    for (i, o) in out.iter_mut().enumerate() {
        let (lo, hi) = band_edges(i);
        let k0 = (lo / bin).ceil() as usize;
        let k1 = ((hi / bin).ceil() as usize).min(mag.len());
        let m = if k0 < k1 {
            mag[k0..k1].iter().copied().fold(0.0, f32::max)
        } else {
            // narrower than a bin: interpolated at the band's centre
            let k = (lo * hi).sqrt() / bin;
            let a = (k.floor() as usize).min(mag.len() - 1);
            let b = (a + 1).min(mag.len() - 1);
            let t = k - k.floor();
            mag[a] * (1.0 - t) + mag[b] * t
        };
        *o = if m > 0.0 {
            (20.0 * m.log10()).max(FLOOR_DB)
        } else {
            FLOOR_DB
        };
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(n: usize, amp: f32, hz: f32, rate: f32) -> Vec<[f32; 2]> {
        (0..n)
            .map(|i| {
                let v = amp * (TAU * hz * i as f32 / rate).sin();
                [v, v]
            })
            .collect()
    }

    #[test]
    fn the_fft_of_an_impulse_is_flat() {
        let mut re = vec![0.0; 16];
        let mut im = vec![0.0; 16];
        re[0] = 1.0;
        fft(&mut re, &mut im);
        assert!(re.iter().all(|&v| (v - 1.0).abs() < 1e-6));
        assert!(im.iter().all(|&v| v.abs() < 1e-6));
    }

    #[test]
    fn a_sine_lands_in_its_band() {
        for hz in [100.0, 440.0, 1000.0, 5000.0, 12_000.0] {
            let b = bands(&sine(1024, 0.5, hz, 48_000.0), 48_000);
            let want = (0..BANDS)
                .find(|&i| {
                    let (lo, hi) = band_edges(i);
                    (lo..hi).contains(&hz)
                })
                .unwrap();
            let loudest = (0..BANDS).max_by(|&a, &c| b[a].total_cmp(&b[c])).unwrap();
            assert_eq!(loudest, want, "{hz} Hz: {b:?}");
            // amplitude 0.5 is -6 dB; the window's scalloping costs at most 1.5 dB
            assert!(
                b[want] <= -5.9 && b[want] > -7.6,
                "{hz} Hz reads {} dB",
                b[want]
            );
            // two bands away it is well down
            if want >= 2 && hz >= 1000.0 {
                assert!(b[want - 2] < b[want] - 20.0, "{hz} Hz: {b:?}");
            }
        }
    }

    #[test]
    fn silence_and_too_little_read_the_floor() {
        assert_eq!(bands(&[[0.0; 2]; 1024], 48_000), [FLOOR_DB; BANDS]);
        assert_eq!(bands(&[[0.5; 2]; 10], 48_000), [FLOOR_DB; BANDS]);
        assert_eq!(
            bands(&sine(1024, 0.5, 440.0, 48_000.0), 0),
            [FLOOR_DB; BANDS]
        );
    }

    #[test]
    fn the_channels_power_is_averaged() {
        // the same sine in one channel only reads 3 dB below both
        let both = bands(&sine(1024, 0.5, 1000.0, 48_000.0), 48_000);
        let left: Vec<[f32; 2]> = sine(1024, 0.5, 1000.0, 48_000.0)
            .into_iter()
            .map(|[l, _]| [l, 0.0])
            .collect();
        let one = bands(&left, 48_000);
        let i = (0..BANDS)
            .max_by(|&a, &c| both[a].total_cmp(&both[c]))
            .unwrap();
        assert!(
            (both[i] - one[i] - 3.01).abs() < 0.05,
            "{} {}",
            both[i],
            one[i]
        );
    }
}
