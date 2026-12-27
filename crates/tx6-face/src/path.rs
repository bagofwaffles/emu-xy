//! Outlines: path data, the shapes as paths, curves as short lines, and strokes and dashes as
//! areas to fill.

use crate::geom::{Affine, Bounds, P};

/// One path command, absolute.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Seg {
    Move(P),
    Line(P),
    Cubic(P, P, P),
    Quad(P, P),
    Arc {
        rx: f32,
        ry: f32,
        rot: f32,
        large: bool,
        sweep: bool,
        to: P,
    },
    Close,
}

/// A shape's geometry. An ellipse starts at 3 o'clock and runs clockwise, as SVG's.
#[derive(Clone, Debug, PartialEq)]
pub enum Geom {
    Ellipse { cx: f32, cy: f32, rx: f32, ry: f32 },
    Path(Vec<Seg>),
}

/// Line caps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cap {
    Butt,
    Round,
    Square,
}

/// Line joins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Join {
    Miter,
    Round,
    Bevel,
}

/// The line drawn along an outline.
#[derive(Clone, Debug, PartialEq)]
pub struct Pen {
    pub width: f32,
    pub cap: Cap,
    pub join: Join,
    pub dash: Vec<f32>,
    pub dash_offset: f32,
}

fn dist(a: P, b: P) -> f32 {
    ((a.0 - b.0) * (a.0 - b.0) + (a.1 - b.1) * (a.1 - b.1)).sqrt()
}

// ---------------------------------------------------------------------------------------------
// Path data.

/// Numbers and flags out of an attribute.
pub struct PathLexer<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> PathLexer<'a> {
    pub fn new(s: &'a str) -> PathLexer<'a> {
        PathLexer {
            b: s.as_bytes(),
            i: 0,
        }
    }

    fn skip(&mut self) {
        while self.i < self.b.len()
            && (self.b[self.i].is_ascii_whitespace() || self.b[self.i] == b',')
        {
            self.i += 1;
        }
    }

    pub fn more(&mut self) -> bool {
        self.skip();
        self.i < self.b.len()
    }

    /// Whether a number starts here.
    fn at_number(&mut self) -> bool {
        self.skip();
        self.i < self.b.len() && matches!(self.b[self.i], b'0'..=b'9' | b'.' | b'-' | b'+')
    }

    pub fn num(&mut self) -> Result<f32, String> {
        self.skip();
        let s = self.i;
        let b = self.b;
        let mut i = self.i;
        if i < b.len() && matches!(b[i], b'-' | b'+') {
            i += 1;
        }
        let mut dot = false;
        let mut digits = 0;
        while i < b.len() {
            match b[i] {
                b'0'..=b'9' => digits += 1,
                b'.' if !dot => dot = true,
                _ => break,
            }
            i += 1;
        }
        if digits > 0 && i < b.len() && matches!(b[i], b'e' | b'E') {
            let mut j = i + 1;
            if j < b.len() && matches!(b[j], b'-' | b'+') {
                j += 1;
            }
            if j < b.len() && b[j].is_ascii_digit() {
                while j < b.len() && b[j].is_ascii_digit() {
                    j += 1;
                }
                i = j;
            }
        }
        if digits == 0 {
            return Err(format!(
                "path: expected a number at {:?}",
                String::from_utf8_lossy(&b[s..b.len().min(s + 12)])
            ));
        }
        self.i = i;
        std::str::from_utf8(&b[s..i])
            .ok()
            .and_then(|t| t.parse::<f32>().ok())
            .ok_or_else(|| "path: bad number".to_string())
    }

    fn flag(&mut self) -> Result<bool, String> {
        self.skip();
        match self.b.get(self.i) {
            Some(b'0') => {
                self.i += 1;
                Ok(false)
            }
            Some(b'1') => {
                self.i += 1;
                Ok(true)
            }
            _ => Err("path: expected an arc flag".into()),
        }
    }
}

/// Path data as absolute commands.
pub fn parse_path(d: &str) -> Result<Vec<Seg>, String> {
    let mut lx = PathLexer::new(d);
    let mut out = Vec::new();
    let (mut cur, mut start): (P, P) = ((0.0, 0.0), (0.0, 0.0));
    // The last control point of a C/S (for S) or Q/T (for T), absolute.
    let mut last_c: Option<P> = None;
    let mut last_q: Option<P> = None;
    let mut cmd = 0u8;
    while lx.more() {
        let c = lx.b[lx.i];
        if c.is_ascii_alphabetic() {
            cmd = c;
            lx.i += 1;
        } else if cmd == 0 {
            return Err(format!("path does not start with a command: {d:?}"));
        }
        let rel = cmd.is_ascii_lowercase();
        let abs = |p: P, cur: P| if rel { (p.0 + cur.0, p.1 + cur.1) } else { p };
        let up = cmd.to_ascii_uppercase();
        if up == b'Z' {
            out.push(Seg::Close);
            cur = start;
            last_c = None;
            last_q = None;
            // a command after Z needs its letter again (or numbers continue as the same command,
            // which SVG does not allow after Z)
            if lx.at_number() {
                return Err(format!("numbers after Z in {d:?}"));
            }
            continue;
        }
        // every other command takes numbers, and repeats while numbers follow
        loop {
            let (mut nc, mut nq) = (None, None);
            match up {
                b'M' => {
                    let p = abs((lx.num()?, lx.num()?), cur);
                    out.push(Seg::Move(p));
                    cur = p;
                    start = p;
                    // implicit repeats of M are L
                    cmd = if rel { b'l' } else { b'L' };
                }
                b'L' => {
                    let p = abs((lx.num()?, lx.num()?), cur);
                    out.push(Seg::Line(p));
                    cur = p;
                }
                b'H' => {
                    let x = lx.num()?;
                    let p = (if rel { cur.0 + x } else { x }, cur.1);
                    out.push(Seg::Line(p));
                    cur = p;
                }
                b'V' => {
                    let y = lx.num()?;
                    let p = (cur.0, if rel { cur.1 + y } else { y });
                    out.push(Seg::Line(p));
                    cur = p;
                }
                b'C' => {
                    let c1 = abs((lx.num()?, lx.num()?), cur);
                    let c2 = abs((lx.num()?, lx.num()?), cur);
                    let p = abs((lx.num()?, lx.num()?), cur);
                    out.push(Seg::Cubic(c1, c2, p));
                    nc = Some(c2);
                    cur = p;
                }
                b'S' => {
                    let c1 = match last_c {
                        Some(c) => (2.0 * cur.0 - c.0, 2.0 * cur.1 - c.1),
                        None => cur,
                    };
                    let c2 = abs((lx.num()?, lx.num()?), cur);
                    let p = abs((lx.num()?, lx.num()?), cur);
                    out.push(Seg::Cubic(c1, c2, p));
                    nc = Some(c2);
                    cur = p;
                }
                b'Q' => {
                    let c1 = abs((lx.num()?, lx.num()?), cur);
                    let p = abs((lx.num()?, lx.num()?), cur);
                    out.push(Seg::Quad(c1, p));
                    nq = Some(c1);
                    cur = p;
                }
                b'T' => {
                    let c1 = match last_q {
                        Some(c) => (2.0 * cur.0 - c.0, 2.0 * cur.1 - c.1),
                        None => cur,
                    };
                    let p = abs((lx.num()?, lx.num()?), cur);
                    out.push(Seg::Quad(c1, p));
                    nq = Some(c1);
                    cur = p;
                }
                b'A' => {
                    let (rx, ry, rot) = (lx.num()?, lx.num()?, lx.num()?);
                    let (large, sweep) = (lx.flag()?, lx.flag()?);
                    let p = abs((lx.num()?, lx.num()?), cur);
                    out.push(Seg::Arc {
                        rx,
                        ry,
                        rot,
                        large,
                        sweep,
                        to: p,
                    });
                    cur = p;
                }
                _ => return Err(format!("unknown path command {:?}", cmd as char)),
            }
            last_c = nc;
            last_q = nq;
            if !lx.at_number() {
                break;
            }
        }
    }
    Ok(out)
}

/// A rectangle (with corners of radius `rx`, `ry`) as a path, starting at the top edge and
/// running clockwise, as SVG's.
pub fn rect_path(x: f32, y: f32, w: f32, h: f32, rx: f32, ry: f32) -> Vec<Seg> {
    let (rx, ry) = (rx.min(w / 2.0).max(0.0), ry.min(h / 2.0).max(0.0));
    if rx == 0.0 || ry == 0.0 {
        return vec![
            Seg::Move((x, y)),
            Seg::Line((x + w, y)),
            Seg::Line((x + w, y + h)),
            Seg::Line((x, y + h)),
            Seg::Close,
        ];
    }
    let arc = |to: P| Seg::Arc {
        rx,
        ry,
        rot: 0.0,
        large: false,
        sweep: true,
        to,
    };
    vec![
        Seg::Move((x + rx, y)),
        Seg::Line((x + w - rx, y)),
        arc((x + w, y + ry)),
        Seg::Line((x + w, y + h - ry)),
        arc((x + w - rx, y + h)),
        Seg::Line((x + rx, y + h)),
        arc((x, y + h - ry)),
        Seg::Line((x, y + ry)),
        arc((x + rx, y)),
        Seg::Close,
    ]
}

// ---------------------------------------------------------------------------------------------
// Curves as lines.

/// A subpath as points, and whether it is closed.
pub type Line = (Vec<P>, bool);

/// notes F.6.5 and F.6.6), `p1` excluded, appended to `out`.
#[allow(clippy::too_many_arguments)]
fn arc_points(
    p1: P,
    p2: P,
    rx: f32,
    ry: f32,
    rot: f32,
    large: bool,
    sweep: bool,
    tol: f32,
    out: &mut Vec<P>,
) {
    if p1 == p2 {
        return;
    }
    let (mut rx, mut ry) = (f64::from(rx.abs()), f64::from(ry.abs()));
    if rx == 0.0 || ry == 0.0 {
        out.push(p2);
        return;
    }
    let (sphi, cphi) = f64::from(rot).to_radians().sin_cos();
    let (x1, y1, x2, y2) = (
        f64::from(p1.0),
        f64::from(p1.1),
        f64::from(p2.0),
        f64::from(p2.1),
    );
    let (dx2, dy2) = ((x1 - x2) / 2.0, (y1 - y2) / 2.0);
    let x1p = cphi * dx2 + sphi * dy2;
    let y1p = -sphi * dx2 + cphi * dy2;
    let lambda = x1p * x1p / (rx * rx) + y1p * y1p / (ry * ry);
    if lambda > 1.0 {
        let s = lambda.sqrt();
        rx *= s;
        ry *= s;
    }
    let num = rx * rx * ry * ry - rx * rx * y1p * y1p - ry * ry * x1p * x1p;
    let den = rx * rx * y1p * y1p + ry * ry * x1p * x1p;
    let mut coef = if den > 0.0 {
        (num / den).max(0.0).sqrt()
    } else {
        0.0
    };
    if large == sweep {
        coef = -coef;
    }
    let cxp = coef * rx * y1p / ry;
    let cyp = -coef * ry * x1p / rx;
    let cx = cphi * cxp - sphi * cyp + (x1 + x2) / 2.0;
    let cy = sphi * cxp + cphi * cyp + (y1 + y2) / 2.0;
    let (ux, uy) = ((x1p - cxp) / rx, (y1p - cyp) / ry);
    let (vx, vy) = ((-x1p - cxp) / rx, (-y1p - cyp) / ry);
    let t1 = uy.atan2(ux);
    let mut dt = vy.atan2(vx) - t1;
    use std::f64::consts::TAU;
    if sweep && dt < 0.0 {
        dt += TAU;
    } else if !sweep && dt > 0.0 {
        dt -= TAU;
    }
    ellipse_points(
        (cx, cy),
        (rx, ry),
        (sphi, cphi),
        t1,
        dt,
        tol,
        (false, Some(p2)),
        out,
    );
}

/// Points along an ellipse from angle `t1` over `dt`, the start only when `start`; the last
/// point is `end` when given (exactly the arc's end).
#[allow(clippy::too_many_arguments)]
fn ellipse_points(
    (cx, cy): (f64, f64),
    (rx, ry): (f64, f64),
    (sphi, cphi): (f64, f64),
    t1: f64,
    dt: f64,
    tol: f32,
    (start, end): (bool, Option<P>),
    out: &mut Vec<P>,
) {
    let r = rx.max(ry).max(1e-6);
    let step = (8.0 * f64::from(tol.max(1e-4)) / r).sqrt().min(0.5);
    let n = ((dt.abs() / step).ceil() as usize).max(2);
    let (sd, cd) = (dt / n as f64).sin_cos();
    // Vertices a little outside the curve, so that the polygon's area is the curve's (a chord
    // cuts off as much as the vertices add): n sin(2a)/2 f^2 = n a for a step of 2a.
    let a = (dt / n as f64).abs();
    let (rx, ry) = if a > 1e-9 {
        let f = (a / sd.abs().max(1e-12)).sqrt();
        (rx * f, ry * f)
    } else {
        (rx, ry)
    };
    let (mut s, mut c) = t1.sin_cos();
    if start {
        let (ex, ey) = (rx * c, ry * s);
        out.push((
            (cx + cphi * ex - sphi * ey) as f32,
            (cy + sphi * ex + cphi * ey) as f32,
        ));
    }
    for k in 1..=n {
        let (s2, c2) = (s * cd + c * sd, c * cd - s * sd);
        s = s2;
        c = c2;
        if k == n {
            if let Some(e) = end {
                out.push(e);
                break;
            }
        }
        let (ex, ey) = (rx * c, ry * s);
        out.push((
            (cx + cphi * ex - sphi * ey) as f32,
            (cy + sphi * ex + cphi * ey) as f32,
        ));
    }
}

fn flatten_into(segs: &[Seg], tol: f32, out: &mut Vec<Line>) {
    let mut cur: Vec<P> = Vec::new();
    let mut pos: P = (0.0, 0.0);
    let mut start: P = (0.0, 0.0);
    let flush = |cur: &mut Vec<P>, closed: bool, out: &mut Vec<Line>| {
        if !cur.is_empty() {
            out.push((std::mem::take(cur), closed));
        }
    };
    for &s in segs {
        match s {
            Seg::Move(p) => {
                flush(&mut cur, false, out);
                cur.push(p);
                pos = p;
                start = p;
            }
            Seg::Line(p) => {
                if cur.is_empty() {
                    cur.push(pos);
                }
                cur.push(p);
                pos = p;
            }
            Seg::Cubic(c1, c2, p) => {
                if cur.is_empty() {
                    cur.push(pos);
                }
                let dd = |a: P, b: P, c: P| {
                    let (x, y) = (a.0 - 2.0 * b.0 + c.0, a.1 - 2.0 * b.1 + c.1);
                    (x * x + y * y).sqrt()
                };
                let m = dd(pos, c1, c2).max(dd(c1, c2, p));
                let n = ((0.75 * m / tol).sqrt().ceil() as usize).clamp(1, 500);
                for k in 1..=n {
                    let t = k as f32 / n as f32;
                    let u = 1.0 - t;
                    let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
                    cur.push((
                        a * pos.0 + b * c1.0 + c * c2.0 + d * p.0,
                        a * pos.1 + b * c1.1 + c * c2.1 + d * p.1,
                    ));
                }
                pos = p;
            }
            Seg::Quad(c1, p) => {
                if cur.is_empty() {
                    cur.push(pos);
                }
                let (x, y) = (pos.0 - 2.0 * c1.0 + p.0, pos.1 - 2.0 * c1.1 + p.1);
                let m = (x * x + y * y).sqrt();
                let n = ((0.25 * m / tol).sqrt().ceil() as usize).clamp(1, 500);
                for k in 1..=n {
                    let t = k as f32 / n as f32;
                    let u = 1.0 - t;
                    cur.push((
                        u * u * pos.0 + 2.0 * u * t * c1.0 + t * t * p.0,
                        u * u * pos.1 + 2.0 * u * t * c1.1 + t * t * p.1,
                    ));
                }
                pos = p;
            }
            Seg::Arc {
                rx,
                ry,
                rot,
                large,
                sweep,
                to,
            } => {
                if cur.is_empty() {
                    cur.push(pos);
                }
                arc_points(pos, to, rx, ry, rot, large, sweep, tol, &mut cur);
                pos = to;
            }
            Seg::Close => {
                if !cur.is_empty() {
                    flush(&mut cur, true, out);
                }
                pos = start;
            }
        }
    }
    flush(&mut cur, false, out);
}

/// `g` as lines that keep within `tol` of it (in `g`'s units).
pub fn flatten(g: &Geom, tol: f32) -> Vec<Line> {
    let mut out = Vec::new();
    match *g {
        Geom::Ellipse { cx, cy, rx, ry } => {
            if rx > 0.0 && ry > 0.0 {
                let mut pts = Vec::new();
                ellipse_points(
                    (f64::from(cx), f64::from(cy)),
                    (f64::from(rx), f64::from(ry)),
                    (0.0, 1.0),
                    0.0,
                    std::f64::consts::TAU,
                    tol,
                    (true, None),
                    &mut pts,
                );
                pts.pop(); // the start again
                out.push((pts, true));
            }
        }
        Geom::Path(ref segs) => flatten_into(segs, tol, &mut out),
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Strokes.

/// The areas that `pen` covers along `g`, as closed rings that all run the same way round what
/// they cover (so that where they overlap nothing is taken away).
pub fn stroke(g: &Geom, pen: &Pen, path_length: Option<f32>, tol: f32) -> Vec<Vec<P>> {
    // the outer side of a bend is longer than the line itself
    let fine = match *g {
        Geom::Ellipse { rx, ry, .. } => tol / (1.0 + pen.width / 2.0 / rx.min(ry).max(1e-3)),
        Geom::Path(_) => tol / 2.0,
    };
    // a dash far along shows how much shorter the lines are than the curve
    let fine = if pen.dash.is_empty() {
        fine
    } else {
        fine / 20.0
    };
    let lines = &flatten(g, fine);
    let mut out = Vec::new();
    let mut one = |lines: &[Line]| {
        for (points, closed) in lines {
            stroke_line(points, *closed, pen, tol, &mut out);
        }
    };
    if pen.dash.is_empty() {
        one(lines);
    } else {
        let scale = match path_length {
            Some(l) if l > 0.0 => length(lines) / l,
            _ => 1.0,
        };
        one(&dashes(lines, &pen.dash, pen.dash_offset, scale));
    }
    out
}

fn direction(a: P, b: P) -> P {
    let l = dist(a, b);
    ((b.0 - a.0) / l, (b.1 - a.1) / l)
}

/// The points of an arc round `c`: `from` (an offset from `c`) turned by `angle` radians in steps
/// that keep within `tol`, both ends included.
fn turn(c: P, from: P, angle: f64, tol: f32, out: &mut Vec<P>) {
    let r = f64::from(from.0).hypot(f64::from(from.1)).max(1e-6);
    let step = (8.0 * f64::from(tol.max(1e-4)) / r).sqrt().min(0.5);
    let n = ((angle.abs() / step).ceil() as usize).max(1);
    // the points between lie a little outside, as those of an ellipse do
    let one = (angle / n as f64).abs().max(1e-9);
    let out_by = (one / one.sin()).sqrt();
    for k in 0..=n {
        let (s, co) = (angle * k as f64 / n as f64).sin_cos();
        let far = if k == 0 || k == n { 1.0 } else { out_by };
        let (x, y) = (f64::from(from.0) * far, f64::from(from.1) * far);
        out.push((c.0 + (x * co - y * s) as f32, c.1 + (x * s + y * co) as f32));
    }
}

/// One side of a stroke: the line `half` to the left of `p` (its right side is the left side of
/// `p` backwards).
fn side(p: &[P], closed: bool, half: f32, join: Join, tol: f32, out: &mut Vec<P>) {
    let n = p.len();
    let segments = if closed { n } else { n - 1 };
    let left = |i: usize| {
        let d = direction(p[i % n], p[(i + 1) % n]);
        (d, (-d.1 * half, d.0 * half))
    };
    let at = |v: P, o: P| (v.0 + o.0, v.1 + o.1);
    if !closed {
        out.push(at(p[0], left(0).1));
    }
    for i in 0..segments {
        let end = (i + 1) % n;
        if !closed && end == n - 1 {
            out.push(at(p[end], left(i).1));
            break;
        }
        let v = p[end];
        let ((d0, n0), (d1, n1)) = (left(i), left(end));
        let cross = d0.0 * d1.1 - d0.1 * d1.0;
        let dot = d0.0 * d1.0 + d0.1 * d1.1;
        // where the two offset lines meet
        let meet = || {
            at(
                v,
                ((n0.0 + n1.0) / (1.0 + dot), (n0.1 + n1.1) / (1.0 + dot)),
            )
        };
        if cross > 0.0 {
            // the inner side: the lines meet unless a segment is too short to reach so far
            let room = dist(p[i], v).min(dist(v, p[(end + 1) % n])) / 2.0;
            if dot > -0.99 && half * cross / (1.0 + dot) <= room {
                out.push(meet());
            } else {
                out.extend([at(v, n0), v, at(v, n1)]);
            }
        } else if dot > 0.985 {
            // within ten degrees every join looks the same: these are a curve's own corners
            out.push(meet());
        } else {
            match join {
                Join::Miter if 2.0 / (1.0 + dot).max(1e-9) <= 16.0 => out.push(meet()),
                Join::Miter | Join::Bevel => out.extend([at(v, n0), at(v, n1)]),
                Join::Round => {
                    let mut angle = f64::from(cross).atan2(f64::from(dot));
                    if angle > 0.0 {
                        angle = -angle; // straight back: round the far end
                    }
                    turn(v, n0, angle, tol, out);
                }
            }
        }
    }
}

fn stroke_line(points: &[P], closed: bool, pen: &Pen, tol: f32, out: &mut Vec<Vec<P>>) {
    let half = pen.width / 2.0;
    let mut p: Vec<P> = Vec::with_capacity(points.len());
    for &q in points {
        if p.last().is_none_or(|&l| dist(l, q) > 1e-6) {
            p.push(q);
        }
    }
    if closed && p.len() > 1 && dist(p[0], p[p.len() - 1]) <= 1e-6 {
        p.pop();
    }
    if p.len() < 2 {
        // a line of no length: a round cap draws a dot, a square one a square
        let Some(&c) = p.first() else { return };
        let mut ring = Vec::new();
        match pen.cap {
            Cap::Round => turn(c, (half, 0.0), std::f64::consts::TAU, tol, &mut ring),
            Cap::Square => ring.extend([
                (c.0 - half, c.1 - half),
                (c.0 + half, c.1 - half),
                (c.0 + half, c.1 + half),
                (c.0 - half, c.1 + half),
            ]),
            Cap::Butt => return,
        }
        out.push(ring);
        return;
    }
    let back: Vec<P> = p.iter().rev().copied().collect();
    if closed && p.len() > 2 {
        for way in [&p, &back] {
            let mut ring = Vec::new();
            side(way, true, half, pen.join, tol, &mut ring);
            out.push(ring);
        }
        return;
    }
    let mut ring = Vec::new();
    for way in [&p, &back] {
        side(way, false, half, pen.join, tol, &mut ring);
        let end = way[way.len() - 1];
        let d = direction(way[way.len() - 2], end);
        let left = (-d.1 * half, d.0 * half);
        match pen.cap {
            Cap::Butt => {}
            Cap::Round => turn(end, left, -std::f64::consts::PI, tol, &mut ring),
            Cap::Square => {
                let far = (end.0 + d.0 * half, end.1 + d.1 * half);
                ring.push((far.0 + left.0, far.1 + left.1));
                ring.push((far.0 - left.0, far.1 - left.1));
            }
        }
    }
    out.push(ring);
}

/// Cut `polys` into dashes (open subpaths): `dash` scaled by `scale`, starting at `offset`.
fn dashes(polys: &[Line], dash: &[f32], offset: f32, scale: f32) -> Vec<Line> {
    let mut pat: Vec<f32> = dash.iter().map(|d| d.max(0.0) * scale).collect();
    if pat.len() % 2 == 1 {
        pat.extend(pat.clone());
    }
    let total: f32 = pat.iter().sum();
    if pat.is_empty() || total <= 0.0 {
        return polys.to_vec();
    }
    let mut out = Vec::new();
    for (pts, closed) in polys {
        let mut pts = pts.clone();
        if *closed {
            pts.push(pts[0]);
        }
        // where in the pattern the path starts
        let mut phase = (offset * scale) % total;
        if phase < 0.0 {
            phase += total;
        }
        let mut k = 0;
        while phase >= pat[k] {
            phase -= pat[k];
            k = (k + 1) % pat.len();
        }
        let mut left = pat[k] - phase; // of the current dash or gap
        let mut on = k % 2 == 0;
        let mut cur: Vec<P> = if on { vec![pts[0]] } else { Vec::new() };
        for w in pts.windows(2) {
            let (mut a, b) = (w[0], w[1]);
            let mut seg = dist(a, b);
            while seg > 0.0 {
                if left >= seg {
                    left -= seg;
                    if on {
                        cur.push(b);
                    }
                    seg = 0.0;
                } else {
                    let t = left / seg;
                    let m = (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
                    if on {
                        cur.push(m);
                        out.push((std::mem::take(&mut cur), false));
                    } else {
                        cur = vec![m];
                    }
                    on = !on;
                    seg -= left;
                    a = m;
                    k = (k + 1) % pat.len();
                    left = pat[k];
                }
            }
        }
        if on && cur.len() > 1 {
            out.push((cur, false));
        }
    }
    out
}

/// How long `polys` are together.
fn length(polys: &[Line]) -> f32 {
    polys
        .iter()
        .map(|(p, closed)| {
            let mut l: f32 = p.windows(2).map(|w| dist(w[0], w[1])).sum();
            if *closed && p.len() > 1 {
                l += dist(p[p.len() - 1], p[0]);
            }
            l
        })
        .sum()
}

// ---------------------------------------------------------------------------------------------
// Rings in pixels.

/// Closed rings in pixels, ready to fill.
#[derive(Clone, Debug, Default)]
pub struct Rings {
    points: Vec<P>,
    /// Where each ring ends in `points`, and its top and bottom.
    ends: Vec<(u32, f32, f32)>,
    pub bounds: Option<Bounds>,
}

impl Rings {
    /// Add a ring mapped by `m`.
    pub fn add(&mut self, ring: impl IntoIterator<Item = P>, m: &Affine) {
        let from = self.points.len();
        let mut b = Bounds::NONE;
        for p in ring {
            let p = m.apply(p);
            b.add(p, 0.0);
            self.points.push(p);
        }
        if self.points.len() < from + 3 {
            self.points.truncate(from);
            return;
        }
        self.ends.push((self.points.len() as u32, b.y0, b.y1));
        self.bounds = Some(self.bounds.unwrap_or(Bounds::NONE).union(b));
    }

    /// The rings that reach into the rows `y0..y1`.
    pub fn within(&self, y0: f32, y1: f32) -> impl Iterator<Item = &[P]> {
        let mut from = 0usize;
        self.ends.iter().filter_map(move |&(end, top, bottom)| {
            let ring = &self.points[from..end as usize];
            from = end as usize;
            (bottom > y0 && top < y1).then_some(ring)
        })
    }
}
