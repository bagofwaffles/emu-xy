//! Pixels while a picture is made: numbers up to 1, each colour already times its alpha, and
//! what is done to all of them at once: laying one on another and the gaussian blur.
//!
//! A surface has four channels, or one when all it holds is a single colour: then only the
//! alpha is kept.

use crate::geom::Area;

#[derive(Clone, Debug)]
pub struct Surface<const N: usize> {
    pub area: Area,
    pub px: Vec<[f32; N]>,
}

/// The channels a surface keeps of a colour: the last ones.
#[inline(always)]
pub fn keep<const N: usize>(c: [f32; 4]) -> [f32; N] {
    std::array::from_fn(|i| c[4 - N + i])
}

/// Lay `s`, as much as `k` of it, on `d`.
#[inline(always)]
pub fn lay<const N: usize>(d: &mut [f32; N], s: &[f32; N], k: f32) {
    let left = 1.0 - s[N - 1] * k;
    for i in 0..N {
        d[i] = s[i] * k + d[i] * left;
    }
}

impl<const N: usize> Surface<N> {
    pub fn new(area: Area) -> Surface<N> {
        Surface {
            area,
            px: vec![[0.0; N]; area.width() * area.height()],
        }
    }

    /// The pixels of row `y` from `x0` to `x1`.
    pub fn row(&self, y: i32, x0: i32, x1: i32) -> &[[f32; N]] {
        let at = (y - self.area.y0) as usize * self.area.width();
        &self.px[at + (x0 - self.area.x0) as usize..at + (x1 - self.area.x0) as usize]
    }

    pub fn row_mut(&mut self, y: i32, x0: i32, x1: i32) -> &mut [[f32; N]] {
        let at = (y - self.area.y0) as usize * self.area.width();
        &mut self.px[at + (x0 - self.area.x0) as usize..at + (x1 - self.area.x0) as usize]
    }

    /// A gaussian blur by so many pixels across and down; what is outside counts as empty.
    pub fn blur(&mut self, across: f32, down: f32) {
        let (w, h) = (self.area.width(), self.area.height());
        if w == 0 || h == 0 {
            return;
        }
        for step in steps(across) {
            let reach = step.reach();
            let mut padded = vec![[0.0f32; N]; w + 2 * reach];
            for row in self.px.chunks_exact_mut(w) {
                padded[reach..reach + w].copy_from_slice(row);
                step.across(&padded, row);
            }
        }
        for step in steps(down) {
            step.down(&mut self.px, w);
        }
    }
}

/// One pass of a blur along a line.
enum Step {
    /// The weight of the middle, then of the pixels further out on both sides.
    Weights(Vec<f32>),
    /// A box of `reach` pixels each way at `whole` weight, and one more at each end at `end`.
    Box { reach: usize, whole: f32, end: f32 },
}

/// The passes for a deviation of `s` pixels. Up to twelve pixels the gaussian's own weights;
/// above that five boxes with soft ends, which together have exactly its variance.
fn steps(s: f32) -> Vec<Step> {
    let s = f64::from(s);
    if s < 0.02 {
        return vec![];
    }
    if s < 0.7 {
        // too narrow for samples of the curve: three weights with its variance
        let end = s * s / 2.0;
        return vec![Step::Weights(vec![1.0 - 2.0 * end as f32, end as f32])];
    }
    if s <= 12.0 {
        let n = (3.6 * s).ceil() as usize;
        let mut w: Vec<f64> = (0..=n)
            .map(|i| (-(i as f64 * i as f64) / (2.0 * s * s)).exp())
            .collect();
        let sum = w[0] + 2.0 * w[1..].iter().sum::<f64>();
        w.iter_mut().for_each(|w| *w /= sum);
        return vec![Step::Weights(w.into_iter().map(|w| w as f32).collect())];
    }
    const PASSES: usize = 5;
    let v = s * s / PASSES as f64;
    let r = (((12.0 * v + 1.0).sqrt() - 1.0) / 2.0).floor();
    let part = (2.0 * r + 1.0) * (r * (r + 1.0) - 3.0 * v) / (6.0 * (v - (r + 1.0) * (r + 1.0)));
    let whole = 1.0 / (2.0 * r + 1.0 + 2.0 * part);
    (0..PASSES)
        .map(|_| Step::Box {
            reach: r as usize,
            whole: whole as f32,
            end: (part * whole) as f32,
        })
        .collect()
}

#[inline(always)]
fn add<const N: usize>(d: &mut [[f32; N]], s: &[[f32; N]], k: f32) {
    for (d, s) in d.iter_mut().zip(s) {
        for i in 0..N {
            d[i] += s[i] * k;
        }
    }
}

impl Step {
    /// How many pixels on each side it reads.
    fn reach(&self) -> usize {
        match self {
            Step::Weights(w) => w.len() - 1,
            Step::Box { reach, .. } => reach + 1,
        }
    }

    /// `from` has `reach` more pixels than `to` on each side.
    fn across<const N: usize>(&self, from: &[[f32; N]], to: &mut [[f32; N]]) {
        let n = to.len();
        match self {
            Step::Weights(w) => {
                let mid = w.len() - 1;
                for (d, s) in to.iter_mut().zip(&from[mid..]) {
                    *d = s.map(|v| v * w[0]);
                }
                for (i, &k) in w.iter().enumerate().skip(1) {
                    add(to, &from[mid - i..mid - i + n], k);
                    add(to, &from[mid + i..mid + i + n], k);
                }
            }
            Step::Box { reach, whole, end } => {
                let span = 2 * reach + 1;
                let mut sum = [0.0f32; N];
                for s in &from[1..span] {
                    for i in 0..N {
                        sum[i] += s[i];
                    }
                }
                for (x, d) in to.iter_mut().enumerate() {
                    let (left, first) = (&from[x], &from[x + 1]);
                    let (last, right) = (&from[x + span], &from[x + span + 1]);
                    for i in 0..N {
                        sum[i] += last[i];
                        d[i] = sum[i] * whole + (left[i] + right[i]) * end;
                        sum[i] -= first[i];
                    }
                }
            }
        }
    }

    /// All columns of rows `w` long at once.
    fn down<const N: usize>(&self, px: &mut Vec<[f32; N]>, w: usize) {
        let h = px.len() / w;
        let mut out = vec![[0.0f32; N]; px.len()];
        let row = |y: isize| -> Option<&[[f32; N]]> {
            (y >= 0 && y < h as isize).then(|| &px[y as usize * w..(y as usize + 1) * w])
        };
        match self {
            Step::Weights(k) => {
                for (y, to) in out.chunks_exact_mut(w).enumerate() {
                    for (i, &k) in k.iter().enumerate() {
                        let (y, i) = (y as isize, i as isize);
                        if let Some(s) = row(y - i) {
                            add(to, s, k);
                        }
                        if let Some(s) = row(y + i).filter(|_| i > 0) {
                            add(to, s, k);
                        }
                    }
                }
            }
            Step::Box { reach, whole, end } => {
                let r = *reach as isize;
                let mut sum = vec![[0.0f32; N]; w];
                for y in 0..r {
                    if let Some(s) = row(y) {
                        add(&mut sum, s, 1.0);
                    }
                }
                for (y, to) in out.chunks_exact_mut(w).enumerate() {
                    let y = y as isize;
                    if let Some(s) = row(y + r) {
                        add(&mut sum, s, 1.0);
                    }
                    add(to, &sum, *whole);
                    for s in [row(y - r - 1), row(y + r + 1)].into_iter().flatten() {
                        add(to, s, *end);
                    }
                    if let Some(s) = row(y - r) {
                        add(&mut sum, s, -1.0);
                    }
                }
            }
        }
        *px = out;
    }
}

// ---------------------------------------------------------------------------------------------
// Light.

/// An sRGB number as light.
pub fn to_light(v: f32) -> f32 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

/// Light as an sRGB number.
pub fn from_light(v: f32) -> f32 {
    if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    }
}

impl Surface<4> {
    /// `f` on every colour, without its alpha.
    pub fn recolor(&mut self, f: impl Fn(f32) -> f32) {
        for p in &mut self.px {
            let a = p[3];
            if a > 0.0 {
                for c in &mut p[..3] {
                    *c = f((*c / a).clamp(0.0, 1.0)) * a;
                }
            }
        }
    }
}

/// The steps of 1/255 are broken up by this much at the pixel (`x`, `y`), from 0 to 1 and never
/// either: a flat colour that is a whole step stays as it is, a soft shadow shows no bands.
/// (Interleaved gradient noise, J. Jimenez.)
#[inline(always)]
fn grain(x: i32, y: i32) -> f32 {
    let v = 0.067_110_56 * x as f32 + 0.005_837_15 * y as f32;
    let v = 52.982_918 * (v - v.floor());
    (v - v.floor()) * 0.996 + 0.002
}

/// A row of pixels as bytes; the pixel at `x`, `y` is the first.
pub fn to_bytes(from: &[[f32; 4]], x: i32, y: i32, to: &mut [[u8; 4]]) {
    for (i, (s, d)) in from.iter().zip(to).enumerate() {
        let g = grain(x + i as i32, y);
        *d = s.map(|v| (v * 255.0 + g) as u8);
    }
}

/// Bytes as numbers again.
pub fn from_bytes(from: &[[u8; 4]], to: &mut [[f32; 4]]) {
    for (s, d) in from.iter().zip(to) {
        *d = s.map(|v| f32::from(v) * (1.0 / 255.0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The part of a gaussian below `x`, in deviations (Abramowitz and Stegun 7.1.26).
    fn below(x: f64) -> f64 {
        let z = x.abs() / std::f64::consts::SQRT_2;
        let t = 1.0 / (1.0 + 0.327_591_1 * z);
        let p = [
            0.254_829_592,
            -0.284_496_736,
            1.421_413_741,
            -1.453_152_027,
            1.061_405_429,
        ];
        let erf = 1.0 - p.iter().rev().fold(0.0, |a, c| (a + c) * t) * (-z * z).exp();
        0.5 + 0.5 * erf * x.signum()
    }

    #[test]
    fn a_blurred_edge_is_the_error_function_at_every_width() {
        for (s, near) in [
            (0.75, 0.02),
            (1.0, 0.012),
            (2.5, 0.004),
            (12.0, 0.002),
            (12.1, 0.006),
            (17.3, 0.006),
            (40.0, 0.006),
        ] {
            let half = (5.0 * s) as i32 + 2;
            for upright in [false, true] {
                let area = if upright {
                    Area::new(0, -half, 1, half)
                } else {
                    Area::new(-half, 0, half, 1)
                };
                // full from 0 on, so that the edge lies between pixels -1 and 0; the far end is
                // cut off, so only what is nearer to the edge is looked at
                let mut p = Surface::<1>::new(area);
                for (i, v) in p.px.iter_mut().enumerate() {
                    v[0] = f32::from(i as i32 >= half);
                }
                let (x, y) = if upright { (0.0, s) } else { (s, 0.0) };
                p.blur(x, y);
                for i in 0..(half + half / 5) {
                    let at = f64::from(i - half) + 0.5;
                    let want = below(at / f64::from(s));
                    let got = f64::from(p.px[i as usize][0]);
                    assert!((got - want).abs() < near, "{s} at {at}: {got} not {want}");
                }
            }
        }
    }

    #[test]
    fn a_blur_keeps_the_sum_and_has_the_variance_asked_for() {
        for s in [0.1f32, 0.4, 0.69, 0.7, 1.3, 5.9, 11.9, 12.1, 23.0] {
            let n = (6.0 * s) as i32 + 8;
            let mut p = Surface::<1>::new(Area::new(-n, 0, n + 1, 1));
            p.px[n as usize][0] = 1.0;
            p.blur(s, 0.0);
            let sum: f64 = p.px.iter().map(|p| f64::from(p[0])).sum();
            assert!((sum - 1.0).abs() < 1e-4, "{s}: {sum}");
            let v: f64 =
                p.px.iter()
                    .enumerate()
                    .map(|(i, p)| f64::from(p[0]) * f64::from((i as i32 - n).pow(2)))
                    .sum();
            let want = f64::from(s * s);
            assert!((v / want - 1.0).abs() < 0.02, "{s}: {v} not {want}");
        }
    }

    #[test]
    fn whole_steps_stay_and_halves_are_spread_evenly() {
        let mut out = [[0u8; 4]; 64];
        for v in 0..=255u8 {
            let from = [[f32::from(v) / 255.0; 4]; 64];
            for y in 0..8 {
                to_bytes(&from, 0, y, &mut out);
                assert!(out.iter().all(|p| *p == [v; 4]), "{v}");
            }
        }
        let mut sum = 0u32;
        for y in 0..64 {
            to_bytes(&[[100.5 / 255.0; 4]; 64], 0, y, &mut out);
            sum += out.iter().map(|p| u32::from(p[0])).sum::<u32>();
        }
        assert!((f64::from(sum) / 4096.0 - 100.5).abs() < 0.02, "{sum}");
    }

    #[test]
    fn light_goes_there_and_back() {
        for v in 0..=255u8 {
            let v = f32::from(v) / 255.0;
            assert!((from_light(to_light(v)) - v).abs() < 1e-4);
        }
        assert!((to_light(0.5) - 0.214_04).abs() < 1e-4);
    }
}
