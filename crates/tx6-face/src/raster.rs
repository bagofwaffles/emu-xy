//! Areas to pixels: how much of each pixel a shape covers, what colour it has there, and the
//! list of drawing operations that a drawing becomes at one size.
//!
//! Coverage is exact: the signed area of a shape's edges in each pixel, summed along the row,
//! so that pieces that abut meet without a seam. Colours are mixed as browsers do it, on the
//! sRGB numbers, but not rounded before the end.

use std::sync::{Arc, OnceLock};

use crate::document::Ramp;
use crate::geom::{Affine, Area, Bounds, P};
use crate::path::Rings;
use crate::surface::{from_light, keep, lay, to_light, Surface};

/// Less than this of a pixel does not show.
const LEAST: f32 = 1.0 / 2048.0;

/// How much of each pixel of an area is covered.
#[derive(Default)]
pub struct Cover {
    area: Area,
    /// Before a row is read: how the coverage changes from pixel to pixel, two more than the
    /// area is wide. After: the coverage.
    v: Vec<f32>,
    /// The first and the last pixel of each row where it changes.
    ends: Vec<(u32, u32)>,
}

impl Cover {
    fn stride(&self) -> usize {
        self.area.width() + 2
    }

    /// The coverage of `rings` in `area`.
    pub fn fill(&mut self, rings: &Rings, area: Area) {
        self.area = area;
        self.v.clear();
        self.v.resize(self.stride() * area.height(), 0.0);
        self.ends.clear();
        self.ends.resize(area.height(), (u32::MAX, 0));
        let (x, y) = (area.x0 as f32, area.y0 as f32);
        for ring in rings.within(y, area.y1 as f32) {
            let mut a = ring[ring.len() - 1];
            a = (a.0 - x, a.1 - y);
            for &b in ring {
                let b = (b.0 - x, b.1 - y);
                self.line(a, b);
                a = b;
            }
        }
    }

    /// One edge, cut at the area's left and right: what is left of it counts at the left edge,
    /// what is right of it covers nothing here.
    fn line(&mut self, a: P, b: P) {
        let w = self.area.width() as f32;
        if a.1 == b.1 || a.0.min(b.0) >= w {
            return;
        }
        if a.0.min(b.0) >= 0.0 && a.0.max(b.0) <= w {
            return self.edge(a, b);
        }
        let across = |x: f32| {
            let t = (x - a.0) / (b.0 - a.0);
            (t > 0.0 && t < 1.0).then_some((t, (x, a.1 + (b.1 - a.1) * t)))
        };
        let mut cuts = [across(0.0), across(w)];
        if let [Some(l), Some(r)] = cuts {
            if l.0 > r.0 {
                cuts.swap(0, 1);
            }
        }
        let mut from = a;
        for to in cuts.into_iter().flatten().map(|c| c.1).chain([b]) {
            self.edge((from.0.clamp(0.0, w), from.1), (to.0.clamp(0.0, w), to.1));
            from = to;
        }
    }

    /// An edge within the area's left and right.
    fn edge(&mut self, a: P, b: P) {
        let (way, a, b) = if a.1 < b.1 {
            (1.0f32, a, b)
        } else {
            (-1.0f32, b, a)
        };
        let (top, bottom) = (a.1.max(0.0), b.1.min(self.area.height() as f32));
        if top >= bottom {
            return;
        }
        let slope = (b.0 - a.0) / (b.1 - a.1);
        let stride = self.stride();
        let most = self.area.width() as f32;
        let mut x = (a.0 + (top - a.1) * slope).clamp(0.0, most);
        for row in top as usize..(bottom.ceil() as usize).min(self.area.height()) {
            let y = row as f32;
            let dy = (y + 1.0).min(bottom) - y.max(top);
            let next = (x + slope * dy).clamp(0.0, most);
            let d = dy * way;
            let (l, r) = if x < next { (x, next) } else { (next, x) };
            let first = l as usize;
            let end = r.ceil() as usize;
            let v = &mut self.v[row * stride..(row + 1) * stride];
            let last = if end <= first + 1 {
                // within one pixel
                let mid = 0.5 * (x + next) - first as f32;
                v[first] += d - d * mid;
                v[first + 1] += d * mid;
                first + 1
            } else {
                let s = 1.0 / (r - l);
                let from = l - first as f32;
                let to = r - (end - 1) as f32;
                let begin = 0.5 * s * (1.0 - from) * (1.0 - from);
                let rest = 0.5 * s * to * to;
                v[first] += d * begin;
                if end == first + 2 {
                    v[first + 1] += d * (1.0 - begin - rest);
                } else {
                    let second = s * (1.5 - from);
                    v[first + 1] += d * (second - begin);
                    for c in &mut v[first + 2..end - 1] {
                        *c += d * s;
                    }
                    let before = second + (end - first - 3) as f32 * s;
                    v[end - 1] += d * (1.0 - before - rest);
                }
                v[end] += d * rest;
                end
            };
            let ends = &mut self.ends[row];
            *ends = (ends.0.min(first as u32), ends.1.max(last as u32));
            x = next;
        }
    }

    /// Turn the rows into coverage: `f` gets each row that has some, with the pixel it starts at.
    pub fn rows(&mut self, mut f: impl FnMut(i32, i32, &[f32])) {
        let (stride, w) = (self.stride(), self.area.width());
        for (i, &(first, last)) in self.ends.iter().enumerate() {
            if first == u32::MAX {
                continue;
            }
            let (first, last) = (first as usize, (last as usize + 1).min(w));
            if first >= last {
                continue;
            }
            let row = &mut self.v[i * stride..i * stride + w];
            let mut sum = 0.0f32;
            for v in &mut row[first..last] {
                sum += *v;
                *v = sum.abs().min(1.0);
            }
            let mut end = last;
            if sum.abs() > 1e-3 {
                // the shape goes on beyond the right edge
                row[last..].fill(sum.abs().min(1.0));
                end = w;
            }
            f(
                self.area.y0 + i as i32,
                self.area.x0 + first as i32,
                &row[first..end],
            );
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Colour.

/// The colour of a shape at each pixel.
#[derive(Clone, Debug)]
pub enum Shade {
    /// Red, green, blue (each times alpha) and alpha.
    Flat([f32; 4]),
    Gradient {
        /// Pixels to the gradient's own units: a linear one runs from x = 0 to 1, a radial one
        /// from the focus to the circle of radius 1 round (0, 0).
        map: Affine,
        ramp: Arc<Ramp>,
        /// The focus of a radial one.
        focus: Option<P>,
        /// Of a shape in a pattern: pixels to the pattern's units, and its tile.
        tile: Option<(Affine, Bounds)>,
    },
}

/// `v` brought into `from..from + size` by whole steps of `size`.
fn wrap(v: f64, from: f32, size: f32) -> f64 {
    let (from, size) = (f64::from(from), f64::from(size));
    from + (v - from) - ((v - from) / size).floor() * size
}

impl Shade {
    /// Lay this colour on `to`, a row that starts at pixel (`x`, `y`), as much as `cover` times
    /// `alpha`.
    fn row<const N: usize>(&self, x: i32, y: i32, cover: &[f32], alpha: f32, to: &mut [[f32; N]]) {
        let (map, ramp, focus, tile) = match self {
            Shade::Flat(c) => {
                let c = keep::<N>(*c);
                for (d, &k) in to.iter_mut().zip(cover) {
                    if k > LEAST {
                        lay(d, &c, k * alpha);
                    }
                }
                return;
            }
            Shade::Gradient {
                map,
                ramp,
                focus,
                tile,
            } => (map, ramp, *focus, tile),
        };
        let mid = (f64::from(x) + 0.5, f64::from(y) + 0.5);
        let across = to.iter_mut().zip(cover).enumerate();
        if let Some((back, tile)) = tile {
            for (i, (d, &k)) in across {
                if k > LEAST {
                    let p = back.apply64(mid.0 + i as f64, mid.1);
                    let p = map.apply64(
                        wrap(p.0, tile.x0, tile.width()),
                        wrap(p.1, tile.y0, tile.height()),
                    );
                    let t = along(p.0 as f32, p.1 as f32, focus);
                    lay(d, &keep(ramp.at(t)), k * alpha);
                }
            }
            return;
        }
        let from = map.apply64(mid.0, mid.1);
        let (from, step) = ((from.0 as f32, from.1 as f32), (map.a as f32, map.b as f32));
        for (i, (d, &k)) in across {
            if k > LEAST {
                let i = i as f32;
                let t = along(from.0 + step.0 * i, from.1 + step.1 * i, focus);
                lay(d, &keep(ramp.at(t)), k * alpha);
            }
        }
    }
}

/// Where the point (`x`, `y`) lies in a gradient.
#[inline(always)]
fn along(x: f32, y: f32, focus: Option<P>) -> f32 {
    match focus {
        None => x,
        Some((0.0, 0.0)) => (x * x + y * y).sqrt(),
        Some(f) => {
            // the circles go from the focus f to the unit circle round 0: |p - f + t f| = t
            let (dx, dy) = (x - f.0, y - f.1);
            let a = 1.0 - f.0 * f.0 - f.1 * f.1;
            let b = dx * f.0 + dy * f.1;
            (b + (b * b + a * (dx * dx + dy * dy)).sqrt()) / a
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Operations.

/// Shapes one of which must cover a pixel for it to be seen.
pub type Clip = Vec<Rings>;

/// Something soft, made once.
pub enum Soft {
    /// Of one colour.
    One([f32; 3], Surface<1>),
    All(Surface<4>),
}

/// One thing to draw. `area` is where it can draw anything at all.
pub enum Op {
    Fill {
        area: Area,
        rings: Rings,
        shade: Shade,
        alpha: f32,
    },
    /// Drawn apart, cut, and laid on as one.
    Layer {
        area: Area,
        ops: Vec<Op>,
        clip: Vec<Clip>,
        alpha: f32,
        /// Colours times this much.
        light: f32,
    },
    Blur {
        area: Area,
        /// Where what is blurred can lie.
        from: Area,
        ops: Vec<Op>,
        deviation: (f32, f32),
        linear: bool,
        made: OnceLock<Soft>,
    },
    /// Something soft that is made already.
    Stamp { area: Area, soft: Soft },
    /// A part of the unit that is drawn as the unit is now: its number.
    Live(usize),
}

impl Op {
    pub fn area(&self) -> Area {
        match self {
            Op::Fill { area, .. }
            | Op::Layer { area, .. }
            | Op::Blur { area, .. }
            | Op::Stamp { area, .. } => *area,
            Op::Live(_) => Area::default(),
        }
    }

    /// Make what is blurred in it, if that has not been done.
    pub fn prepare(&self) {
        match self {
            Op::Layer { ops, .. } => ops.iter().for_each(Op::prepare),
            Op::Blur { .. } => {
                self.soft();
            }
            Op::Fill { .. } | Op::Stamp { .. } | Op::Live(_) => {}
        }
    }

    fn soft(&self) -> Option<&Soft> {
        let (from, ops, deviation, linear, made) = match self {
            Op::Blur {
                from,
                ops,
                deviation,
                linear,
                made,
                ..
            } => (from, ops, deviation, linear, made),
            Op::Stamp { soft, .. } => return Some(soft),
            _ => return None,
        };
        fn blurred<const N: usize>(
            from: Area,
            ops: &[Op],
            d: (f32, f32),
            change: impl Fn(&mut Surface<N>, bool),
        ) -> Surface<N> {
            let mut s = Surface::<N>::new(from);
            draw(ops, &mut s, &mut Cover::default());
            change(&mut s, false);
            s.blur(d.0, d.1);
            change(&mut s, true);
            s
        }
        Some(made.get_or_init(|| match one_color(ops) {
            Some(c) => Soft::One(c, blurred(*from, ops, *deviation, |_, _| {})),
            None => Soft::All(blurred(
                *from,
                ops,
                *deviation,
                |s: &mut Surface<4>, after| {
                    if *linear {
                        s.recolor(if after { from_light } else { to_light });
                    }
                },
            )),
        }))
    }
}

/// The colour of everything in `ops`, if it is one.
fn one_color(ops: &[Op]) -> Option<[f32; 3]> {
    let mut all = None;
    for op in ops {
        let c = match op {
            Op::Fill {
                shade: Shade::Flat([r, g, b, a]),
                ..
            } if *a > 0.0 => [r / a, g / a, b / a],
            Op::Layer { ops, light, .. } if *light == 1.0 => one_color(ops)?,
            Op::Blur { ops, .. } => one_color(ops)?,
            _ => return None,
        };
        if *all.get_or_insert(c) != c {
            return None;
        }
    }
    all
}

/// Draw `ops` on `to`. Parts that are drawn as the unit is now are left out.
pub fn draw<const N: usize>(ops: &[Op], to: &mut Surface<N>, cover: &mut Cover) {
    for op in ops {
        draw_one(op, to, cover);
    }
}

pub fn draw_one<const N: usize>(op: &Op, to: &mut Surface<N>, cover: &mut Cover) {
    let area = op.area().meet(&to.area);
    if area.is_empty() {
        return;
    }
    match op {
        Op::Fill {
            rings,
            shade,
            alpha,
            ..
        } => {
            cover.fill(rings, area);
            cover.rows(|y, x, c| {
                shade.row(x, y, c, *alpha, to.row_mut(y, x, x + c.len() as i32));
            });
        }
        Op::Layer {
            ops,
            clip,
            alpha,
            light,
            ..
        } => {
            let mut apart = Surface::<N>::new(area);
            draw(ops, &mut apart, cover);
            for clip in clip {
                cut(&mut apart, clip, cover);
            }
            if *light != 1.0 {
                for p in &mut apart.px {
                    for c in &mut p[..N - 1] {
                        *c *= light;
                    }
                }
            }
            put(&apart, *alpha, area, to);
        }
        Op::Blur { .. } | Op::Stamp { .. } => match op.soft() {
            Some(Soft::One(c, s)) => {
                let c = keep::<N>([c[0], c[1], c[2], 1.0]);
                for y in area.y0..area.y1 {
                    let from = s.row(y, area.x0, area.x1);
                    for (d, k) in to.row_mut(y, area.x0, area.x1).iter_mut().zip(from) {
                        lay(d, &c, k[0]);
                    }
                }
            }
            Some(Soft::All(s)) => {
                for y in area.y0..area.y1 {
                    let from = s.row(y, area.x0, area.x1);
                    for (d, p) in to.row_mut(y, area.x0, area.x1).iter_mut().zip(from) {
                        lay(d, &keep(*p), 1.0);
                    }
                }
            }
            None => {}
        },
        Op::Live(_) => {}
    }
}

fn put<const N: usize>(from: &Surface<N>, alpha: f32, area: Area, to: &mut Surface<N>) {
    for y in area.y0..area.y1 {
        let s = from.row(y, area.x0, area.x1);
        for (d, s) in to.row_mut(y, area.x0, area.x1).iter_mut().zip(s) {
            lay(d, s, alpha);
        }
    }
}

/// Keep of `s` only what one of `clip` covers.
fn cut<const N: usize>(s: &mut Surface<N>, clip: &Clip, cover: &mut Cover) {
    let area = s.area;
    let w = area.width();
    let mut open = vec![0.0f32; w * area.height()];
    for rings in clip {
        cover.fill(rings, area);
        cover.rows(|y, x, c| {
            let at = (y - area.y0) as usize * w + (x - area.x0) as usize;
            for (o, c) in open[at..].iter_mut().zip(c) {
                *o += c * (1.0 - *o);
            }
        });
    }
    for (p, k) in s.px.iter_mut().zip(open) {
        *p = p.map(|v| v * k);
    }
}

/// Run `job` for the numbers below `n` on a few threads.
pub fn share(n: usize, job: impl Fn(usize) + Sync) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(8)
        .min(n);
    if threads <= 1 {
        return (0..n).for_each(job);
    }
    let next = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= n {
                    return;
                }
                job(i);
            });
        }
    });
}
