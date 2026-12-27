//! Points, affine maps, and boxes in drawing units and in pixels.

/// A point.
pub type P = (f32, f32);

/// An affine map: `x' = a x + c y + e`, `y' = b x + d y + f`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Affine {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
    pub e: f64,
    pub f: f64,
}

impl Affine {
    /// The identity.
    pub const ID: Affine = Affine {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        e: 0.0,
        f: 0.0,
    };

    pub fn translate(x: f64, y: f64) -> Affine {
        Affine {
            e: x,
            f: y,
            ..Affine::ID
        }
    }

    pub fn scale(sx: f64, sy: f64) -> Affine {
        Affine {
            a: sx,
            d: sy,
            ..Affine::ID
        }
    }

    /// A rotation by `deg` degrees, clockwise on the screen as SVG's.
    pub fn rotate(deg: f64) -> Affine {
        let (s, c) = deg.to_radians().sin_cos();
        Affine {
            a: c,
            b: s,
            c: -s,
            d: c,
            ..Affine::ID
        }
    }

    /// `m` done about the point (`x`, `y`) in place of the origin.
    pub fn about(m: Affine, x: f64, y: f64) -> Affine {
        Affine::translate(x, y)
            .then(m)
            .then(Affine::translate(-x, -y))
    }

    /// `self` after `o`: `self.then(o)` maps `p` to `self(o(p))`, as SVG composes a list.
    pub fn then(self, o: Affine) -> Affine {
        Affine {
            a: self.a * o.a + self.c * o.b,
            b: self.b * o.a + self.d * o.b,
            c: self.a * o.c + self.c * o.d,
            d: self.b * o.c + self.d * o.d,
            e: self.a * o.e + self.c * o.f + self.e,
            f: self.b * o.e + self.d * o.f + self.f,
        }
    }

    pub fn apply(&self, (x, y): P) -> P {
        let (x, y) = self.apply64(f64::from(x), f64::from(y));
        (x as f32, y as f32)
    }

    pub fn apply64(&self, x: f64, y: f64) -> (f64, f64) {
        (
            self.a * x + self.c * y + self.e,
            self.b * x + self.d * y + self.f,
        )
    }

    /// The map back, if there is one.
    pub fn inverse(&self) -> Option<Affine> {
        let det = self.a * self.d - self.b * self.c;
        if !det.is_finite() || det.abs() < 1e-18 {
            return None;
        }
        let (a, b, c, d) = (self.d / det, -self.b / det, -self.c / det, self.a / det);
        Some(Affine {
            a,
            b,
            c,
            d,
            e: -(a * self.e + c * self.f),
            f: -(b * self.e + d * self.f),
        })
    }

    /// How much longer lengths become (the square root of the change of areas).
    pub fn scale_of(&self) -> f64 {
        (self.a * self.d - self.b * self.c).abs().sqrt()
    }

    /// Whether it turns nothing (a rotation by right angles counts as a turn).
    pub fn keeps_axes(&self) -> bool {
        self.b == 0.0 && self.c == 0.0
    }
}

/// A box in drawing units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bounds {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl Bounds {
    /// The box of no points.
    pub const NONE: Bounds = Bounds {
        x0: f32::MAX,
        y0: f32::MAX,
        x1: f32::MIN,
        y1: f32::MIN,
    };

    pub fn is_none(&self) -> bool {
        self.x0 > self.x1 || self.y0 > self.y1
    }

    /// Take in `p` with `pad` round it.
    pub fn add(&mut self, p: P, pad: f32) {
        self.x0 = self.x0.min(p.0 - pad);
        self.y0 = self.y0.min(p.1 - pad);
        self.x1 = self.x1.max(p.0 + pad);
        self.y1 = self.y1.max(p.1 + pad);
    }

    pub fn union(mut self, o: Bounds) -> Bounds {
        if !o.is_none() {
            self.add((o.x0, o.y0), 0.0);
            self.add((o.x1, o.y1), 0.0);
        }
        self
    }

    pub fn width(&self) -> f32 {
        self.x1 - self.x0
    }

    pub fn height(&self) -> f32 {
        self.y1 - self.y0
    }

    pub fn centre(&self) -> P {
        ((self.x0 + self.x1) / 2.0, (self.y0 + self.y1) / 2.0)
    }

    /// Larger by `by` on every side.
    pub fn grow(&self, by: f32) -> Bounds {
        Bounds {
            x0: self.x0 - by,
            y0: self.y0 - by,
            x1: self.x1 + by,
            y1: self.y1 + by,
        }
    }

    pub fn holds(&self, x: f32, y: f32) -> bool {
        x >= self.x0 && x <= self.x1 && y >= self.y0 && y <= self.y1
    }

    /// The box round this one after `m`.
    pub fn mapped(&self, m: &Affine) -> Bounds {
        let mut b = Bounds::NONE;
        if !self.is_none() {
            for p in self.corners() {
                b.add(m.apply(p), 0.0);
            }
        }
        b
    }

    pub fn corners(&self) -> [P; 4] {
        [
            (self.x0, self.y0),
            (self.x1, self.y0),
            (self.x1, self.y1),
            (self.x0, self.y1),
        ]
    }

    /// The pixels it touches (a box within a thousandth of a pixel's edge does not touch the next).
    pub fn area(&self) -> Area {
        if self.is_none() {
            return Area::default();
        }
        Area {
            x0: (self.x0 + 1e-3).floor() as i32,
            y0: (self.y0 + 1e-3).floor() as i32,
            x1: (self.x1 - 1e-3).ceil() as i32,
            y1: (self.y1 - 1e-3).ceil() as i32,
        }
    }
}

/// A box of pixels, the right and lower edge not in it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Area {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

impl Area {
    pub fn new(x0: i32, y0: i32, x1: i32, y1: i32) -> Area {
        Area { x0, y0, x1, y1 }
    }

    pub fn is_empty(&self) -> bool {
        self.x0 >= self.x1 || self.y0 >= self.y1
    }

    pub fn width(&self) -> usize {
        (self.x1 - self.x0).max(0) as usize
    }

    pub fn height(&self) -> usize {
        (self.y1 - self.y0).max(0) as usize
    }

    pub fn meet(&self, o: &Area) -> Area {
        Area {
            x0: self.x0.max(o.x0),
            y0: self.y0.max(o.y0),
            x1: self.x1.min(o.x1),
            y1: self.y1.min(o.y1),
        }
    }

    pub fn touches(&self, o: &Area) -> bool {
        !self.meet(o).is_empty()
    }

    pub fn union(&self, o: &Area) -> Area {
        if self.is_empty() {
            return *o;
        }
        if o.is_empty() {
            return *self;
        }
        Area {
            x0: self.x0.min(o.x0),
            y0: self.y0.min(o.y0),
            x1: self.x1.max(o.x1),
            y1: self.y1.max(o.y1),
        }
    }

    pub fn grow(&self, x: i32, y: i32) -> Area {
        Area {
            x0: self.x0 - x,
            y0: self.y0 - y,
            x1: self.x1 + x,
            y1: self.y1 + y,
        }
    }
}
