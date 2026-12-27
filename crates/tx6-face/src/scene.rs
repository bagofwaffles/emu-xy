//! A drawing at one size as a list of operations.

use std::sync::OnceLock;

use crate::document::{Document, Gradient, Kind, Mark, Node, Paint, Pattern, Run, Shape};
use crate::geom::{Affine, Area, Bounds, P};
use crate::path::{self, Geom, Line, Rings};
use crate::raster::{Clip, Op, Shade};

/// How far lines may lie from the curve they stand for, in pixels.
const NEAR: f64 = 0.06;

/// How many deviations a blur reaches.
const REACH: f32 = 3.6;

/// Builds operations out of nodes.
pub struct Scene<'a> {
    pub doc: &'a Document,
    /// What becomes of the nodes marked [`Mark::Cap`] and [`Mark::Shadow`].
    pub cap: Change,
    pub shadows: &'a [Change],
    /// Cuts the nodes marked [`Mark::Sunk`]: where they are seen, in pixels.
    pub slot: Option<Clip>,
    /// Moves the gradients on the picture, but for those of the cap: what turns is lit from
    /// where it was before.
    pub light: Option<Affine>,
}

/// How a node is drawn otherwise than the drawing says.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Change {
    /// In the units of what is in the node.
    pub moved: Affine,
    /// Its colours times this.
    pub light: f32,
    /// Its opacity times this.
    pub fade: f32,
}

impl Change {
    pub const NONE: Change = Change {
        moved: Affine::ID,
        light: 1.0,
        fade: 1.0,
    };

    pub fn moved(moved: Affine) -> Change {
        Change {
            moved,
            ..Change::NONE
        }
    }
}

fn area_of(ops: &[Op]) -> Area {
    ops.iter()
        .fold(Area::default(), |a, op| a.union(&op.area()))
}

/// The tolerance in the units that `m` maps to pixels.
fn tolerance(m: &Affine) -> f32 {
    (NEAR / m.scale_of().max(1e-9)) as f32
}

impl<'a> Scene<'a> {
    pub fn new(doc: &'a Document) -> Scene<'a> {
        Scene {
            doc,
            cap: Change::NONE,
            shadows: &[],
            slot: None,
            light: None,
        }
    }

    /// Add `n` to `out`: `m` maps its parent's units to pixels, `view` is what is wanted. A part
    /// that is drawn as the unit is now becomes a [`Op::Live`].
    pub fn add(&self, n: &Node, m: &Affine, view: Area, out: &mut Vec<Op>) {
        match n.mark {
            Mark::Live(i) => out.push(Op::Live(i)),
            Mark::Cap => {
                let still = Scene {
                    light: None,
                    slot: None,
                    ..*self
                };
                still.add_changed(n, m, view, self.cap, out);
            }
            Mark::Shadow(i) => {
                let change = self.shadows.get(i).copied().unwrap_or(Change::NONE);
                self.add_changed(n, m, view, change, out);
            }
            Mark::Sunk => {
                let Some(slot) = &self.slot else {
                    return self.add_changed(n, m, view, Change::NONE, out);
                };
                let mut ops = Vec::new();
                self.add_changed(n, m, view, Change::NONE, &mut ops);
                let area = area_of(&ops);
                if !area.is_empty() {
                    out.push(Op::Layer {
                        area,
                        ops,
                        clip: vec![slot.clone()],
                        alpha: 1.0,
                        light: 1.0,
                    });
                }
            }
            Mark::None => self.add_changed(n, m, view, Change::NONE, out),
        }
    }

    /// The same with `change`, and whatever the mark of `n` itself.
    pub fn add_changed(&self, n: &Node, m: &Affine, view: Area, change: Change, out: &mut Vec<Op>) {
        let opacity = n.opacity * change.fade;
        if opacity == 0.0 {
            return;
        }
        let m = m.then(n.transform).then(change.moved);
        let blur = n.filter.as_ref().map(|id| &self.doc.blurs[&**id]);
        let (dx, dy) = blur.map_or((0.0, 0.0), |b| {
            (
                b.deviation.0 * m.a.hypot(m.b) as f32,
                b.deviation.1 * m.c.hypot(m.d) as f32,
            )
        });
        let reach = |d: f32| (REACH * d).ceil() as i32 + i32::from(blur.is_some());
        let view_in = view.grow(reach(dx), reach(dy));
        let mut ops = Vec::new();
        // the opacity goes into a shape with one paint, and round everything else
        let mut alpha = opacity;
        match &n.kind {
            Kind::Group(children) => {
                for c in children {
                    self.add(c, &m, view_in, &mut ops);
                }
            }
            Kind::Shape(s) => {
                let own = if s.fill == Paint::None || s.stroke.is_none() {
                    std::mem::replace(&mut alpha, 1.0)
                } else {
                    1.0
                };
                self.shape(s, &m, view_in, own, &mut ops);
            }
        }
        if ops.is_empty() {
            return;
        }
        if let Some(b) = blur {
            let region = if b.of_box {
                let of = Extent::new(self.doc).outline(n);
                Bounds {
                    x0: of.x0 + b.region.x0 * of.width(),
                    y0: of.y0 + b.region.y0 * of.height(),
                    x1: of.x0 + b.region.x1 * of.width(),
                    y1: of.y0 + b.region.y1 * of.height(),
                }
            } else {
                b.region
            };
            let from = area_of(&ops)
                .grow(reach(dx), reach(dy))
                .meet(&region.mapped(&m).area())
                .meet(&view_in);
            let area = from.meet(&view);
            if area.is_empty() {
                return;
            }
            ops = vec![Op::Blur {
                area,
                from,
                ops,
                deviation: (dx, dy),
                linear: b.linear,
                made: OnceLock::new(),
            }];
        }
        let clip: Vec<Clip> = n
            .clip
            .iter()
            .map(|id| {
                let mut clip = Vec::new();
                for c in &self.doc.clips[&**id] {
                    self.clip_shapes(c, &m, &mut clip);
                }
                clip
            })
            .collect();
        if clip.is_empty() && alpha == 1.0 && change.light == 1.0 {
            out.append(&mut ops);
            return;
        }
        let mut area = area_of(&ops).meet(&view);
        for c in &clip {
            let of_clip = c
                .iter()
                .filter_map(|r| r.bounds)
                .fold(Area::default(), |a, b| a.union(&b.area()));
            area = area.meet(&of_clip);
        }
        if !area.is_empty() {
            out.push(Op::Layer {
                area,
                ops,
                clip,
                alpha,
                light: change.light,
            });
        }
    }

    fn clip_shapes(&self, n: &Node, m: &Affine, out: &mut Clip) {
        let m = m.then(n.transform);
        match &n.kind {
            Kind::Group(c) => c.iter().for_each(|c| self.clip_shapes(c, &m, out)),
            Kind::Shape(s) => {
                let mut rings = Rings::default();
                for (points, _) in path::flatten(&s.geom, tolerance(&m)) {
                    rings.add(points, &m);
                }
                if rings.bounds.is_some() {
                    out.push(rings);
                }
            }
        }
    }

    fn shape(&self, s: &Shape, m: &Affine, view: Area, alpha: f32, out: &mut Vec<Op>) {
        let tol = tolerance(m);
        let lines = path::flatten(&s.geom, tol);
        if s.fill != Paint::None {
            let mut rings = Rings::default();
            for (points, _) in &lines {
                rings.add(points.iter().copied(), m);
            }
            self.fill(
                s,
                &lines,
                rings,
                &s.fill,
                alpha * s.fill_opacity,
                m,
                view,
                out,
            );
        }
        if let Some(st) = &s.stroke {
            let mut rings = Rings::default();
            for ring in path::stroke(&s.geom, &st.pen, s.path_length, tol) {
                rings.add(ring, m);
            }
            self.fill(
                s,
                &lines,
                rings,
                &st.paint,
                alpha * st.opacity,
                m,
                view,
                out,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn fill(
        &self,
        s: &Shape,
        lines: &[Line],
        rings: Rings,
        paint: &Paint,
        alpha: f32,
        m: &Affine,
        view: Area,
        out: &mut Vec<Op>,
    ) {
        let Some(area) = rings.bounds.map(|b| b.area().meet(&view)) else {
            return;
        };
        if area.is_empty() || alpha <= 0.0 {
            return;
        }
        if let Paint::Server(id) = paint {
            if let Some(p) = self.doc.patterns.get(&**id) {
                let ops = self.tiles(p, m, area);
                if !ops.is_empty() {
                    out.push(Op::Layer {
                        area,
                        ops,
                        clip: vec![vec![rings]],
                        alpha,
                        light: 1.0,
                    });
                }
                return;
            }
        }
        let lit = self.light.map_or(*m, |l| l.then(*m));
        let Some(shade) = self.shade(paint, || outline_of(&s.geom, lines), &lit, None) else {
            return;
        };
        out.push(Op::Fill {
            area,
            rings,
            shade,
            alpha,
        });
    }

    fn shade(
        &self,
        paint: &Paint,
        of: impl FnOnce() -> Bounds,
        m: &Affine,
        tile: Option<(Affine, Bounds)>,
    ) -> Option<Shade> {
        match paint {
            Paint::None => None,
            Paint::Color(c) => {
                let [r, g, b] = crate::document::unpack(*c);
                Some(Shade::Flat([r, g, b, 1.0]))
            }
            Paint::Server(id) => gradient(self.doc.gradients.get(&**id)?, of, m, tile),
        }
    }

    /// The tiles of `p` that `area` needs. Each shape of the tile becomes one operation that
    /// draws all its copies: the copies of one shape never lie on another tile's.
    fn tiles(&self, p: &Pattern, m: &Affine, area: Area) -> Vec<Op> {
        let m = m
            .then(p.transform)
            .then(Affine::translate(p.tile.x0.into(), p.tile.y0.into()));
        let Some(back) = m.inverse() else {
            return Vec::new();
        };
        let (w, h) = (p.tile.width(), p.tile.height());
        let want = Bounds {
            x0: area.x0 as f32,
            y0: area.y0 as f32,
            x1: area.x1 as f32,
            y1: area.y1 as f32,
        };
        let there = want.mapped(&back);
        let span =
            |a: f32, b: f32, size: f32| (a / size).floor() as i32..=(b / size).floor() as i32;
        let tiles: Vec<Affine> = span(there.y0, there.y1, h)
            .flat_map(|j| span(there.x0, there.x1, w).map(move |i| (i as f32 * w, j as f32 * h)))
            .filter(|&(x, y)| {
                let tile = Bounds {
                    x0: x,
                    y0: y,
                    x1: x + w,
                    y1: y + h,
                };
                tile.mapped(&m).area().touches(&area)
            })
            .map(|(x, y)| m.then(Affine::translate(x.into(), y.into())))
            .collect();
        let tile = Bounds {
            x0: 0.0,
            y0: 0.0,
            x1: w,
            y1: h,
        };
        let mut out = Vec::new();
        for n in &p.nodes {
            self.tile_node(n, &Affine::ID, 1.0, &tiles, tile, &back, area, &mut out);
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn tile_node(
        &self,
        n: &Node,
        m: &Affine,
        alpha: f32,
        tiles: &[Affine],
        tile: Bounds,
        back: &Affine,
        area: Area,
        out: &mut Vec<Op>,
    ) {
        let m = m.then(n.transform);
        let alpha = alpha * n.opacity;
        let s = match &n.kind {
            Kind::Group(c) => {
                for c in c {
                    self.tile_node(c, &m, alpha, tiles, tile, back, area, out);
                }
                return;
            }
            Kind::Shape(s) => s,
        };
        let Some(one) = tiles.first() else { return };
        let tol = tolerance(&one.then(m));
        let lines = path::flatten(&s.geom, tol);
        let filled: Vec<Vec<P>> = match s.fill {
            Paint::None => Vec::new(),
            _ => lines.iter().map(|l| l.0.clone()).collect(),
        };
        let stroked = s.stroke.as_ref().map(|st| {
            let rings = path::stroke(&s.geom, &st.pen, s.path_length, tol);
            (rings, &st.paint, st.opacity)
        });
        for (rings, paint, opacity) in
            std::iter::once((filled, &s.fill, s.fill_opacity)).chain(stroked)
        {
            let mut all = Rings::default();
            let rings: Vec<Vec<P>> = rings
                .into_iter()
                .map(|r| cut_to(r.into_iter().map(|p| m.apply(p)).collect(), &tile))
                .filter(|r| r.len() > 2)
                .collect();
            for t in tiles {
                for r in &rings {
                    all.add(r.iter().copied(), t);
                }
            }
            let of = || outline_of(&s.geom, &lines);
            let shade = self.shade(paint, of, &m, Some((*back, tile)));
            if let (Some(shade), Some(b)) = (shade, all.bounds) {
                out.push(Op::Fill {
                    area: b.area().meet(&area),
                    rings: all,
                    shade,
                    alpha: alpha * opacity,
                });
            }
        }
    }
}

/// The colours of `g` on a shape in the box `of`; `m` maps the shape's units to pixels, or in a
/// `tile` to the pattern's units.
fn gradient(
    g: &Gradient,
    of: impl FnOnce() -> Bounds,
    m: &Affine,
    tile: Option<(Affine, Bounds)>,
) -> Option<Shade> {
    let mut m = *m;
    if g.of_box {
        let b = of();
        if b.is_none() || b.width() <= 0.0 || b.height() <= 0.0 {
            return None;
        }
        m = m
            .then(Affine::translate(b.x0.into(), b.y0.into()))
            .then(Affine::scale(b.width().into(), b.height().into()));
    }
    m = m.then(g.transform);
    let (to_run, focus) = match g.run {
        Run::Linear { from, to } => {
            let (dx, dy) = (f64::from(to.0 - from.0), f64::from(to.1 - from.1));
            let run = Affine {
                a: dx,
                b: dy,
                c: -dy,
                d: dx,
                e: from.0.into(),
                f: from.1.into(),
            };
            (run, None)
        }
        Run::Radial { centre, r, focus } => {
            let run = Affine::translate(centre.0.into(), centre.1.into())
                .then(Affine::scale(r.into(), r.into()));
            let mut f = ((focus.0 - centre.0) / r, (focus.1 - centre.1) / r);
            let far = f.0.hypot(f.1);
            if far > 0.999 {
                f = (f.0 / far * 0.999, f.1 / far * 0.999);
            }
            (run, Some(f))
        }
    };
    Some(match m.then(to_run).inverse() {
        Some(map) => Shade::Gradient {
            map,
            ramp: g.ramp.clone(),
            focus,
            tile,
        },
        // no way to go: the last colour everywhere
        None => Shade::Flat(g.ramp.last()),
    })
}

/// A closed ring cut to a box (Sutherland and Hodgman).
fn cut_to(mut ring: Vec<P>, b: &Bounds) -> Vec<P> {
    for side in 0..4 {
        let inside = |p: P| match side {
            0 => p.0 - b.x0,
            1 => b.x1 - p.0,
            2 => p.1 - b.y0,
            _ => b.y1 - p.1,
        };
        if ring.iter().all(|&p| inside(p) >= 0.0) {
            continue;
        }
        let mut out = Vec::with_capacity(ring.len() + 4);
        for i in 0..ring.len() {
            let (a, c) = (ring[i], ring[(i + 1) % ring.len()]);
            let (da, dc) = (inside(a), inside(c));
            if da >= 0.0 {
                out.push(a);
            }
            if (da >= 0.0) != (dc >= 0.0) {
                let t = da / (da - dc);
                out.push((a.0 + (c.0 - a.0) * t, a.1 + (c.1 - a.1) * t));
            }
        }
        ring = out;
    }
    ring
}

/// The box round a shape's outline, without its stroke.
fn outline_of(g: &Geom, lines: &[Line]) -> Bounds {
    let mut b = Bounds::NONE;
    match *g {
        Geom::Ellipse { cx, cy, rx, ry } => {
            b.add((cx - rx, cy - ry), 0.0);
            b.add((cx + rx, cy + ry), 0.0);
        }
        Geom::Path(_) => {
            for (points, _) in lines {
                points.iter().for_each(|&p| b.add(p, 0.0));
            }
        }
    }
    b
}

// ---------------------------------------------------------------------------------------------
// Extents, in the drawing's units.

/// How far nodes reach.
pub struct Extent<'a> {
    doc: &'a Document,
}

impl<'a> Extent<'a> {
    pub fn new(doc: &'a Document) -> Extent<'a> {
        Extent { doc }
    }

    /// Every point of the outlines in `n`, mapped by `m` (which takes the units of what is in
    /// `n`), with what a stroke and a blur add round it.
    fn each(&self, n: &Node, m: &Affine, soft: bool, pad: f32, f: &mut dyn FnMut(P, f32)) {
        let blur = n.filter.as_ref().map(|id| &self.doc.blurs[&**id]);
        let pad = match blur {
            Some(b) if soft => pad + REACH * b.deviation.0.max(b.deviation.1) * m.scale_of() as f32,
            _ => pad,
        };
        match &n.kind {
            Kind::Group(c) => {
                for c in c {
                    self.each(c, &m.then(c.transform), soft, pad, f);
                }
            }
            Kind::Shape(s) => {
                let k = m.scale_of() as f32;
                // a miter reaches up to four half widths, but these drawings' corners are right
                let pad = match &s.stroke {
                    Some(st) if soft => pad + st.pen.width * 0.71 * k,
                    _ => pad,
                };
                for (points, _) in path::flatten(&s.geom, 0.02 / k.max(1e-6)) {
                    points.iter().for_each(|&p| f(m.apply(p), pad));
                }
            }
        }
    }

    /// The box round the outlines in `n`, in the units of what is in it.
    pub fn outline(&self, n: &Node) -> Bounds {
        self.outline_by(n, &Affine::ID)
    }

    /// The same in the units that `m` maps those to.
    pub fn outline_by(&self, n: &Node, m: &Affine) -> Bounds {
        let mut b = Bounds::NONE;
        self.each(n, m, false, 0.0, &mut |p, _| b.add(p, 0.0));
        b
    }

    /// The box round all that `n` can draw, in the units of what is in it.
    pub fn whole(&self, n: &Node) -> Bounds {
        let mut b = Bounds::NONE;
        self.each(n, &Affine::ID, true, 0.0, &mut |p, pad| b.add(p, pad));
        b
    }

    /// How far from `centre` `n` can draw, in the units of what is in it.
    pub fn radius(&self, n: &Node, centre: P) -> f32 {
        let mut r = 0.0f32;
        self.each(n, &Affine::ID, true, 0.0, &mut |p, pad| {
            r = r.max((p.0 - centre.0).hypot(p.1 - centre.1) + pad);
        });
        r
    }
}
