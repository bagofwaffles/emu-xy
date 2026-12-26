//! A renderer for the subset of SVG the device drawing uses (`assets/op-xy.svg`, our own
//! drawing; `docs/frontend.md`), anti-aliased at any scale, with no dependency.
//!
//! What it reads: `svg` (its `viewBox`), `defs`, `pattern` (`patternUnits="userSpaceOnUse"`),
//! `g`, `rect` (with `rx`), `circle`, `path` (every command: `M L H V C S Q T A Z`, absolute and
//! relative), `text` and `tspan`; `transform` (`translate`, `rotate` with or without a centre,
//! `scale`, `matrix`, `skewX`, `skewY`); fills and strokes as `#rgb`, `#rrggbb`, `none`,
//! `url(#pattern)` and `var(--NAME, #fallback)` (the fallback is drawn; the name is kept so a
//! theme can override it later); `fill-opacity`, `stroke-opacity`, `stroke-width`,
//! `stroke-linecap`, `stroke-linejoin`, `stroke-dasharray`, `stroke-dashoffset`, `pathLength`;
//! `font-size`, `font-weight`, `font-style`, `letter-spacing`, `text-anchor`. An element or an
//! attribute outside that set is an error, never skipped: a drawing that grows a new feature
//! fails to load until the renderer draws it.
//!
//! How it draws. Every shape is flattened to polygons at the scale asked for (a tolerance of a
//! tenth of a pixel), a stroke turned into polygons (a quad per segment, joins and caps), dashes
//! cut along the flattened path; each fill or stroke is then one exact-area coverage
//! accumulation (the signed area of its edges in each pixel, summed along the row), so abutting
//! pieces of one stroke meet without seams. Text is Inter ([`crate::text`]), whatever
//! font is asked for; sizes, `text-anchor`, `letter-spacing` and italic (a 12 degree shear) are
//! kept; weights above 400 are thickened slightly, 300 is drawn as Regular (the only face bundled).
//!
//! Determinism: only IEEE `+ - * /` and `sqrt`, never the platform's maths library, so a golden
//! picture is the same everywhere (as `face.rs`).

use std::collections::HashMap;

/// A point.
pub type P = (f32, f32);

/// A paint.
#[derive(Clone, Debug, PartialEq)]
pub enum Paint {
    /// Nothing.
    None,
    /// A colour (0RGB), with the CSS variable it was written as (`var(--NAME, ...)`), if any.
    Color {
        /// The variable's name without `--`.
        var: Option<String>,
        /// The colour drawn.
        rgb: u32,
    },
    /// A `pattern` by id.
    Pattern(String),
}

impl Paint {
    /// The colour, if a colour.
    pub fn rgb(&self) -> Option<u32> {
        match self {
            Paint::Color { rgb, .. } => Some(*rgb),
            _ => None,
        }
    }

    /// The variable's name, if written as one.
    pub fn var(&self) -> Option<&str> {
        match self {
            Paint::Color { var, .. } => var.as_deref(),
            _ => None,
        }
    }
}

/// An affine map: `x' = a x + c y + e`, `y' = b x + d y + f`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Affine {
    pub a: f32,
    pub b: f32,
    pub c: f32,
    pub d: f32,
    pub e: f32,
    pub f: f32,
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

    /// A translation.
    pub fn translate(x: f32, y: f32) -> Affine {
        Affine {
            e: x,
            f: y,
            ..Affine::ID
        }
    }

    /// A scale.
    pub fn scale(sx: f32, sy: f32) -> Affine {
        Affine {
            a: sx,
            d: sy,
            ..Affine::ID
        }
    }

    /// A rotation by `deg` degrees (clockwise on the screen, as SVG's).
    pub fn rotate(deg: f32) -> Affine {
        let (s, c) = sin_cos(f64::from(deg).to_radians());
        Affine {
            a: c,
            b: s,
            c: -s,
            d: c,
            e: 0.0,
            f: 0.0,
        }
    }

    /// A rotation by `deg` about (`cx`, `cy`).
    pub fn rotate_about(deg: f32, cx: f32, cy: f32) -> Affine {
        Affine::translate(cx, cy)
            .then(Affine::rotate(deg))
            .then(Affine::translate(-cx, -cy))
    }

    /// `self` after `o`: `(self.then(o))(p) = self(o(p))`, as SVG composes a transform list.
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

    /// Map a point.
    pub fn apply(&self, (x, y): P) -> P {
        (
            self.a * x + self.c * y + self.e,
            self.b * x + self.d * y + self.f,
        )
    }

    /// The length scale (square root of the determinant's magnitude).
    pub fn scale_of(&self) -> f32 {
        (self.a * self.d - self.b * self.c).abs().sqrt()
    }

    /// Whether it keeps axes (no rotation or shear).
    fn axis_aligned(&self) -> bool {
        self.b == 0.0 && self.c == 0.0
    }
}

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

/// A shape's geometry.
#[derive(Clone, Debug, PartialEq)]
pub enum Geom {
    /// A circle (its path starts at 3 o'clock and runs clockwise, as SVG's).
    Circle { cx: f32, cy: f32, r: f32 },
    /// A path (`rect` included).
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

/// How a shape is stroked.
#[derive(Clone, Debug, PartialEq)]
pub struct Stroke {
    pub paint: Paint,
    pub opacity: f32,
    pub width: f32,
    pub cap: Cap,
    pub join: Join,
    pub dash: Vec<f32>,
    pub dash_offset: f32,
}

/// Text anchoring.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Anchor {
    Start,
    Middle,
    End,
}

/// A run of text in one style.
#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub text: String,
    pub italic: bool,
    pub weight: u16,
}

/// What an item draws.
#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    /// A filled and/or stroked shape.
    Shape {
        geom: Geom,
        fill: Paint,
        fill_opacity: f32,
        stroke: Option<Stroke>,
        /// `pathLength`: the length the dash pattern is measured against.
        path_length: Option<f32>,
    },
    /// Text at (`x`, `y`), the baseline.
    Text {
        x: f32,
        y: f32,
        runs: Vec<Run>,
        size: f32,
        anchor: Anchor,
        spacing: f32,
        fill: Paint,
        opacity: f32,
    },
}

/// One drawable element, in document order.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    /// Its own `id`.
    pub id: Option<String>,
    /// The nearest `id` among itself and its ancestors (a key's group).
    pub group: Option<String>,
    /// Element to viewBox coordinates.
    pub transform: Affine,
    pub kind: Kind,
}

impl Item {
    /// This item with its fill and stroke paints mapped by `f`.
    pub fn with_paints(&self, f: impl Fn(&Paint) -> Paint) -> Item {
        let mut it = self.clone();
        match &mut it.kind {
            Kind::Shape { fill, stroke, .. } => {
                *fill = f(fill);
                if let Some(s) = stroke {
                    s.paint = f(&s.paint);
                }
            }
            Kind::Text { fill, .. } => *fill = f(fill),
        }
        it
    }

    /// The circle this item is, in viewBox coordinates (centre and radius), if one.
    pub fn circle(&self) -> Option<(f32, f32, f32)> {
        match &self.kind {
            Kind::Shape {
                geom: Geom::Circle { cx, cy, r },
                ..
            } => {
                let (x, y) = self.transform.apply((*cx, *cy));
                Some((x, y, r * self.transform.scale_of()))
            }
            _ => None,
        }
    }

    /// The fill paint (shapes and text).
    pub fn fill(&self) -> &Paint {
        match &self.kind {
            Kind::Shape { fill, .. } | Kind::Text { fill, .. } => fill,
        }
    }

    /// An outer bound in viewBox coordinates (control points, the stroke's half width; text by
    /// its size): for placing the cells the face caches.
    pub fn bounds(&self) -> (f32, f32, f32, f32) {
        let mut pts: Vec<P> = Vec::new();
        let mut pad = 0.0;
        match &self.kind {
            Kind::Shape { geom, stroke, .. } => {
                if let Some(s) = stroke {
                    pad = s.width / 2.0 + if s.join == Join::Miter { s.width } else { 0.0 };
                }
                match geom {
                    Geom::Circle { cx, cy, r } => {
                        pts.extend([(cx - r, cy - r), (cx + r, cy - r), (cx - r, cy + r)]);
                        pts.push((cx + r, cy + r));
                    }
                    Geom::Path(segs) => {
                        for s in segs {
                            match *s {
                                Seg::Move(p) | Seg::Line(p) => pts.push(p),
                                Seg::Cubic(a, b, c) => pts.extend([a, b, c]),
                                Seg::Quad(a, b) => pts.extend([a, b]),
                                Seg::Arc { rx, ry, to, .. } => {
                                    let r = rx.max(ry);
                                    pts.extend([(to.0 - 2.0 * r, to.1 - 2.0 * r)]);
                                    pts.push((to.0 + 2.0 * r, to.1 + 2.0 * r));
                                }
                                Seg::Close => {}
                            }
                        }
                    }
                }
            }
            Kind::Text { x, y, size, .. } => {
                let n = self.text_len() as f32;
                let w = n * size * 0.7 + size;
                pts.extend([(x - w, y - size * 1.2), (x + w, y + size * 0.4)]);
            }
        }
        let mut b = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for p in pts {
            let (x, y) = self.transform.apply(p);
            b = (b.0.min(x), b.1.min(y), b.2.max(x), b.3.max(y));
        }
        let pad = pad * self.transform.scale_of();
        (b.0 - pad, b.1 - pad, b.2 + pad, b.3 + pad)
    }

    /// The bounds of a shape's outline (flattened finely, no stroke), viewBox coordinates.
    pub fn outline_bounds(&self) -> Option<(f32, f32, f32, f32)> {
        let Kind::Shape { geom, .. } = &self.kind else {
            return None;
        };
        let mut b = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for (pts, _) in flatten(geom, 0.01) {
            for p in pts {
                let (x, y) = self.transform.apply(p);
                b = (b.0.min(x), b.1.min(y), b.2.max(x), b.3.max(y));
            }
        }
        (b.0 <= b.2).then_some(b)
    }

    fn text_len(&self) -> usize {
        match &self.kind {
            Kind::Text { runs, .. } => runs.iter().map(|r| r.text.chars().count()).sum(),
            _ => 0,
        }
    }
}

/// A `pattern`: its tile and the items in one tile (tile coordinates).
#[derive(Clone, Debug, PartialEq)]
pub struct Pattern {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub items: Vec<Item>,
}

/// A parsed drawing.
#[derive(Clone, Debug, PartialEq)]
pub struct Doc {
    /// `viewBox`: x, y, width, height.
    pub view_box: (f32, f32, f32, f32),
    /// The drawable elements in document order.
    pub items: Vec<Item>,
    /// Patterns by id.
    pub patterns: HashMap<String, Pattern>,
    /// Element names met, with how many (for the tests: every kind handled).
    pub elements: HashMap<String, usize>,
}

// ---------------------------------------------------------------------------------------------
// Maths (deterministic: IEEE operations only).

/// sin and cos of `a` radians from a Taylor series in f64 after reducing `a` to [-pi, pi]
/// (error under 1e-9).
pub fn sin_cos(a: f64) -> (f32, f32) {
    let (s, c) = sin_cos64(a);
    (s as f32, c as f32)
}

fn sin_cos64(a: f64) -> (f64, f64) {
    use std::f64::consts::TAU;
    let a = a - (a / TAU).round() * TAU;
    let (mut s, mut c) = (0.0f64, 0.0f64);
    let (mut ts, mut tc) = (a, 1.0f64);
    for n in 0..14 {
        s += ts;
        c += tc;
        let m = f64::from(2 * n + 2);
        ts *= -a * a / (m * (m + 1.0));
        tc *= -a * a / ((m - 1.0) * m);
    }
    (s, c)
}

/// atan of `z` (f64): halved twice to |z| < 0.21, then its series.
fn atan64(z: f64) -> f64 {
    let mut z = z;
    let mut k = 1.0;
    for _ in 0..3 {
        z /= 1.0 + (1.0 + z * z).sqrt();
        k *= 2.0;
    }
    let (mut sum, mut t, z2) = (0.0, z, z * z);
    for n in 0..20 {
        sum += t / f64::from(2 * n + 1);
        t *= -z2;
    }
    k * sum
}

/// atan2 (f64), quadrant-correct.
fn atan2_64(y: f64, x: f64) -> f64 {
    use std::f64::consts::PI;
    if x == 0.0 && y == 0.0 {
        return 0.0;
    }
    if x.abs() >= y.abs() {
        let a = atan64(y / x);
        if x > 0.0 {
            a
        } else if y >= 0.0 {
            a + PI
        } else {
            a - PI
        }
    } else {
        let a = atan64(x / y);
        if y > 0.0 {
            PI / 2.0 - a
        } else {
            -PI / 2.0 - a
        }
    }
}

fn dist(a: P, b: P) -> f32 {
    ((a.0 - b.0) * (a.0 - b.0) + (a.1 - b.1) * (a.1 - b.1)).sqrt()
}

// ---------------------------------------------------------------------------------------------
// XML.

#[derive(Debug)]
struct Element {
    name: String,
    attrs: Vec<(String, String)>,
    children: Vec<Node>,
}

#[derive(Debug)]
enum Node {
    El(Element),
    Text(String),
}

struct Xml<'a> {
    s: &'a str,
    i: usize,
}

fn unescape(t: &str) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = t;
    while let Some(k) = rest.find('&') {
        out.push_str(&rest[..k]);
        let end = rest[k..]
            .find(';')
            .ok_or_else(|| format!("unterminated entity in {t:?}"))?;
        let ent = &rest[k + 1..k + end];
        out.push(match ent {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            e if e.starts_with("#x") => u32::from_str_radix(&e[2..], 16)
                .ok()
                .and_then(char::from_u32)
                .ok_or_else(|| format!("bad entity &{e};"))?,
            e if e.starts_with('#') => e[1..]
                .parse::<u32>()
                .ok()
                .and_then(char::from_u32)
                .ok_or_else(|| format!("bad entity &{e};"))?,
            e => return Err(format!("unknown entity &{e};")),
        });
        rest = &rest[k + end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

impl Xml<'_> {
    fn err<T>(&self, what: &str) -> Result<T, String> {
        let line = self.s[..self.i.min(self.s.len())].matches('\n').count() + 1;
        Err(format!("svg line {line}: {what}"))
    }

    fn rest(&self) -> &str {
        &self.s[self.i..]
    }

    fn skip_ws(&mut self) {
        while self.rest().starts_with(|c: char| c.is_ascii_whitespace()) {
            self.i += 1;
        }
    }

    /// Skip the prolog, comments and whitespace before the next tag.
    fn skip_misc(&mut self) -> Result<(), String> {
        loop {
            self.skip_ws();
            if self.rest().starts_with("<?") {
                match self.rest().find("?>") {
                    Some(k) => self.i += k + 2,
                    None => return self.err("unterminated <?"),
                }
            } else if self.rest().starts_with("<!--") {
                match self.rest().find("-->") {
                    Some(k) => self.i += k + 3,
                    None => return self.err("unterminated comment"),
                }
            } else {
                return Ok(());
            }
        }
    }

    fn name(&mut self) -> Result<String, String> {
        let n = self
            .rest()
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.')))
            .unwrap_or(self.rest().len());
        if n == 0 {
            return self.err("expected a name");
        }
        let s = self.rest()[..n].to_string();
        self.i += n;
        Ok(s)
    }

    fn element(&mut self) -> Result<Element, String> {
        if !self.rest().starts_with('<') {
            return self.err("expected <");
        }
        self.i += 1;
        let name = self.name()?;
        let mut attrs = Vec::new();
        loop {
            self.skip_ws();
            if self.rest().starts_with("/>") {
                self.i += 2;
                return Ok(Element {
                    name,
                    attrs,
                    children: Vec::new(),
                });
            }
            if self.rest().starts_with('>') {
                self.i += 1;
                break;
            }
            let k = self.name()?;
            self.skip_ws();
            if !self.rest().starts_with('=') {
                return self.err(&format!("attribute {k} without a value"));
            }
            self.i += 1;
            self.skip_ws();
            let q = match self.rest().chars().next() {
                Some(q @ ('"' | '\'')) => q,
                _ => return self.err("expected a quoted value"),
            };
            self.i += 1;
            let end = match self.rest().find(q) {
                Some(e) => e,
                None => return self.err("unterminated value"),
            };
            let v = unescape(&self.rest()[..end])?;
            self.i += end + 1;
            attrs.push((k, v));
        }
        let mut children = Vec::new();
        loop {
            if self.rest().starts_with("</") {
                self.i += 2;
                let n = self.name()?;
                if n != name {
                    return self.err(&format!("</{n}> closes <{name}>"));
                }
                self.skip_ws();
                if !self.rest().starts_with('>') {
                    return self.err("expected >");
                }
                self.i += 1;
                return Ok(Element {
                    name,
                    attrs,
                    children,
                });
            }
            if self.rest().starts_with("<!--") {
                self.skip_misc()?;
                continue;
            }
            if self.rest().starts_with('<') {
                children.push(Node::El(self.element()?));
                continue;
            }
            let end = match self.rest().find('<') {
                Some(e) => e,
                None => return self.err(&format!("unterminated <{name}>")),
            };
            let t = unescape(&self.rest()[..end])?;
            self.i += end;
            if !t.trim().is_empty() {
                children.push(Node::Text(t));
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Attribute values.

fn number(s: &str) -> Result<f32, String> {
    s.trim()
        .parse::<f32>()
        .map_err(|_| format!("not a number: {s:?}"))
}

/// A list of numbers separated by commas and/or spaces.
fn numbers(s: &str) -> Result<Vec<f32>, String> {
    let mut p = PathLexer::new(s);
    let mut v = Vec::new();
    while p.more() {
        v.push(p.num()?);
    }
    Ok(v)
}

fn hex(s: &str) -> Result<u32, String> {
    let h = s
        .strip_prefix('#')
        .ok_or_else(|| format!("not a colour: {s:?}"))?;
    let v = u32::from_str_radix(h, 16).map_err(|_| format!("not a colour: {s:?}"))?;
    match h.len() {
        6 => Ok(v),
        3 => {
            let (r, g, b) = ((v >> 8) & 15, (v >> 4) & 15, v & 15);
            Ok((r * 17) << 16 | (g * 17) << 8 | (b * 17))
        }
        _ => Err(format!("not a colour: {s:?}")),
    }
}

fn paint(s: &str) -> Result<Paint, String> {
    let s = s.trim();
    if s == "none" {
        return Ok(Paint::None);
    }
    if let Some(r) = s.strip_prefix("url(#").and_then(|r| r.strip_suffix(')')) {
        return Ok(Paint::Pattern(r.to_string()));
    }
    if let Some(r) = s.strip_prefix("var(--").and_then(|r| r.strip_suffix(')')) {
        let (name, fallback) = r
            .split_once(',')
            .ok_or_else(|| format!("var() without a fallback: {s:?}"))?;
        return Ok(Paint::Color {
            var: Some(name.trim().to_string()),
            rgb: hex(fallback.trim())?,
        });
    }
    Ok(Paint::Color {
        var: None,
        rgb: hex(s)?,
    })
}

fn transform(s: &str) -> Result<Affine, String> {
    let mut m = Affine::ID;
    let mut rest = s.trim();
    while !rest.is_empty() {
        let open = rest
            .find('(')
            .ok_or_else(|| format!("bad transform {s:?}"))?;
        let close = rest
            .find(')')
            .ok_or_else(|| format!("bad transform {s:?}"))?;
        let name = rest[..open].trim().trim_start_matches(',').trim();
        let a = numbers(&rest[open + 1..close])?;
        let t = match (name, a.len()) {
            ("translate", 1) => Affine::translate(a[0], 0.0),
            ("translate", 2) => Affine::translate(a[0], a[1]),
            ("scale", 1) => Affine::scale(a[0], a[0]),
            ("scale", 2) => Affine::scale(a[0], a[1]),
            ("rotate", 1) => Affine::rotate(a[0]),
            ("rotate", 3) => Affine::rotate_about(a[0], a[1], a[2]),
            ("matrix", 6) => Affine {
                a: a[0],
                b: a[1],
                c: a[2],
                d: a[3],
                e: a[4],
                f: a[5],
            },
            ("skewX", 1) => Affine {
                c: tan(a[0]),
                ..Affine::ID
            },
            ("skewY", 1) => Affine {
                b: tan(a[0]),
                ..Affine::ID
            },
            _ => return Err(format!("unsupported transform {name}({:?})", a)),
        };
        m = m.then(t);
        rest = rest[close + 1..].trim();
    }
    Ok(m)
}

fn tan(deg: f32) -> f32 {
    let (s, c) = sin_cos64(f64::from(deg).to_radians());
    (s / c) as f32
}

// ---------------------------------------------------------------------------------------------
// Path data.

struct PathLexer<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> PathLexer<'a> {
    fn new(s: &'a str) -> PathLexer<'a> {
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

    fn more(&mut self) -> bool {
        self.skip();
        self.i < self.b.len()
    }

    /// Whether a number starts here.
    fn at_number(&mut self) -> bool {
        self.skip();
        self.i < self.b.len() && matches!(self.b[self.i], b'0'..=b'9' | b'.' | b'-' | b'+')
    }

    fn num(&mut self) -> Result<f32, String> {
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

fn parse_path(d: &str) -> Result<Vec<Seg>, String> {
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
fn rect_path(x: f32, y: f32, w: f32, h: f32, rx: f32, ry: f32) -> Vec<Seg> {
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
// The document.

#[derive(Clone, Debug)]
struct Style {
    fill: Paint,
    fill_opacity: f32,
    stroke: Paint,
    stroke_opacity: f32,
    stroke_width: f32,
    cap: Cap,
    join: Join,
    dash: Vec<f32>,
    dash_offset: f32,
    font_size: f32,
    weight: u16,
    italic: bool,
    spacing: f32,
    anchor: Anchor,
}

impl Default for Style {
    fn default() -> Style {
        Style {
            fill: Paint::Color { var: None, rgb: 0 },
            fill_opacity: 1.0,
            stroke: Paint::None,
            stroke_opacity: 1.0,
            stroke_width: 1.0,
            cap: Cap::Butt,
            join: Join::Miter,
            dash: Vec::new(),
            dash_offset: 0.0,
            font_size: 16.0,
            weight: 400,
            italic: false,
            spacing: 0.0,
            anchor: Anchor::Start,
        }
    }
}

/// Attributes read for their geometry by each element (anything else must be a style
/// attribute or one of [`IGNORED`]).
const GEOMETRY: &[(&str, &[&str])] = &[
    ("svg", &["viewBox"]),
    ("defs", &[]),
    ("pattern", &["x", "y", "width", "height", "patternUnits"]),
    ("g", &[]),
    ("rect", &["x", "y", "width", "height", "rx", "ry"]),
    ("circle", &["cx", "cy", "r", "pathLength"]),
    ("path", &["d", "pathLength"]),
    ("text", &["x", "y"]),
    ("tspan", &[]),
];

/// Attributes that change nothing drawn.
const IGNORED: &[&str] = &["xmlns", "role", "aria-label", "font-family", "id"];

impl Style {
    /// Apply one style attribute; false if `k` is not one.
    fn set(&mut self, k: &str, v: &str) -> Result<bool, String> {
        match k {
            "fill" => self.fill = paint(v)?,
            "fill-opacity" => self.fill_opacity = number(v)?,
            "stroke" => self.stroke = paint(v)?,
            "stroke-opacity" => self.stroke_opacity = number(v)?,
            "stroke-width" => self.stroke_width = number(v)?,
            "stroke-linecap" => {
                self.cap = match v {
                    "butt" => Cap::Butt,
                    "round" => Cap::Round,
                    "square" => Cap::Square,
                    _ => return Err(format!("stroke-linecap {v:?}")),
                }
            }
            "stroke-linejoin" => {
                self.join = match v {
                    "miter" => Join::Miter,
                    "round" => Join::Round,
                    "bevel" => Join::Bevel,
                    _ => return Err(format!("stroke-linejoin {v:?}")),
                }
            }
            "stroke-dasharray" => {
                self.dash = if v.trim() == "none" {
                    Vec::new()
                } else {
                    numbers(v)?
                }
            }
            "stroke-dashoffset" => self.dash_offset = number(v)?,
            "font-size" => self.font_size = number(v)?,
            "font-weight" => {
                self.weight = match v {
                    "normal" => 400,
                    "bold" => 700,
                    w => w.parse().map_err(|_| format!("font-weight {w:?}"))?,
                }
            }
            "font-style" => {
                self.italic = match v {
                    "normal" => false,
                    "italic" | "oblique" => true,
                    _ => return Err(format!("font-style {v:?}")),
                }
            }
            "letter-spacing" => self.spacing = number(v)?,
            "text-anchor" => {
                self.anchor = match v {
                    "start" => Anchor::Start,
                    "middle" => Anchor::Middle,
                    "end" => Anchor::End,
                    _ => return Err(format!("text-anchor {v:?}")),
                }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}

struct Builder {
    items: Vec<Item>,
    patterns: HashMap<String, Pattern>,
    elements: HashMap<String, usize>,
    view_box: Option<(f32, f32, f32, f32)>,
}

fn attr<'a>(e: &'a Element, k: &str) -> Option<&'a str> {
    e.attrs
        .iter()
        .find(|(n, _)| n == k)
        .map(|(_, v)| v.as_str())
}

fn num_attr(e: &Element, k: &str, default: f32) -> Result<f32, String> {
    attr(e, k).map_or(Ok(default), number)
}

impl Builder {
    /// Check `e`'s attributes and apply its style over `inherited`; returns the style, its
    /// transform (after `parent`) and its id.
    fn prepare(
        &mut self,
        e: &Element,
        inherited: &Style,
        parent: Affine,
    ) -> Result<(Style, Affine), String> {
        let geometry = GEOMETRY
            .iter()
            .find(|(n, _)| *n == e.name)
            .map(|(_, g)| *g)
            .ok_or_else(|| format!("svg: unsupported element <{}>", e.name))?;
        *self.elements.entry(e.name.clone()).or_default() += 1;
        let mut st = inherited.clone();
        let mut m = parent;
        for (k, v) in &e.attrs {
            if k == "transform" {
                m = m.then(transform(v)?);
            } else if !(st.set(k, v)?
                || geometry.contains(&k.as_str())
                || IGNORED.contains(&k.as_str()))
            {
                return Err(format!(
                    "svg: unsupported attribute {k}=\"{v}\" on <{}>",
                    e.name
                ));
            }
        }
        Ok((st, m))
    }

    fn walk(
        &mut self,
        e: &Element,
        inherited: &Style,
        parent: Affine,
        group: Option<&str>,
        out: &mut Vec<Item>,
    ) -> Result<(), String> {
        let (st, m) = self.prepare(e, inherited, parent)?;
        let id = attr(e, "id").map(str::to_string);
        let group = id.as_deref().or(group);
        let shape = |geom: Geom, path_length: Option<f32>| Item {
            id: id.clone(),
            group: group.map(str::to_string),
            transform: m,
            kind: Kind::Shape {
                geom,
                fill: st.fill.clone(),
                fill_opacity: st.fill_opacity,
                stroke: match st.stroke {
                    Paint::None => None,
                    _ if st.stroke_width <= 0.0 => None,
                    ref p => Some(Stroke {
                        paint: p.clone(),
                        opacity: st.stroke_opacity,
                        width: st.stroke_width,
                        cap: st.cap,
                        join: st.join,
                        dash: st.dash.clone(),
                        dash_offset: st.dash_offset,
                    }),
                },
                path_length,
            },
        };
        let no_children = |what: &str| -> Result<(), String> {
            if e.children.is_empty() {
                Ok(())
            } else {
                Err(format!("svg: <{what}> with children"))
            }
        };
        match e.name.as_str() {
            "svg" => {
                let vb = numbers(attr(e, "viewBox").ok_or("svg: no viewBox")?)?;
                if vb.len() != 4 {
                    return Err("svg: viewBox needs four numbers".into());
                }
                self.view_box = Some((vb[0], vb[1], vb[2], vb[3]));
                self.children(e, &st, m, group, out)?;
            }
            "g" => self.children(e, &st, m, group, out)?,
            "defs" => {
                for c in &e.children {
                    match c {
                        Node::El(p) if p.name == "pattern" => self.pattern(p, &st)?,
                        Node::El(p) => {
                            return Err(format!("svg: <{}> in <defs> is not supported", p.name))
                        }
                        Node::Text(_) => return Err("svg: text in <defs>".into()),
                    }
                }
            }
            "rect" => {
                no_children("rect")?;
                let (x, y) = (num_attr(e, "x", 0.0)?, num_attr(e, "y", 0.0)?);
                let (w, h) = (num_attr(e, "width", 0.0)?, num_attr(e, "height", 0.0)?);
                let rx = attr(e, "rx").map(number).transpose()?;
                let ry = attr(e, "ry").map(number).transpose()?;
                let (rx, ry) = match (rx, ry) {
                    (Some(a), Some(b)) => (a, b),
                    (Some(a), None) | (None, Some(a)) => (a, a),
                    (None, None) => (0.0, 0.0),
                };
                out.push(shape(Geom::Path(rect_path(x, y, w, h, rx, ry)), None));
            }
            "circle" => {
                no_children("circle")?;
                let g = Geom::Circle {
                    cx: num_attr(e, "cx", 0.0)?,
                    cy: num_attr(e, "cy", 0.0)?,
                    r: num_attr(e, "r", 0.0)?,
                };
                let pl = attr(e, "pathLength").map(number).transpose()?;
                out.push(shape(g, pl));
            }
            "path" => {
                no_children("path")?;
                let d = parse_path(attr(e, "d").unwrap_or(""))?;
                let pl = attr(e, "pathLength").map(number).transpose()?;
                out.push(shape(Geom::Path(d), pl));
            }
            "text" => {
                let mut runs = Vec::new();
                for c in &e.children {
                    match c {
                        Node::Text(t) => runs.push(Run {
                            text: collapse(t),
                            italic: st.italic,
                            weight: st.weight,
                        }),
                        Node::El(span) if span.name == "tspan" => {
                            let (ss, _) = self.prepare(span, &st, m)?;
                            if ss.font_size != st.font_size || ss.fill != st.fill {
                                return Err(
                                    "svg: a <tspan> may change only the weight and style".into()
                                );
                            }
                            for t in &span.children {
                                match t {
                                    Node::Text(t) => runs.push(Run {
                                        text: collapse(t),
                                        italic: ss.italic,
                                        weight: ss.weight,
                                    }),
                                    Node::El(x) => {
                                        return Err(format!("svg: <{}> in <tspan>", x.name))
                                    }
                                }
                            }
                        }
                        Node::El(x) => return Err(format!("svg: <{}> in <text>", x.name)),
                    }
                }
                out.push(Item {
                    id: id.clone(),
                    group: group.map(str::to_string),
                    transform: m,
                    kind: Kind::Text {
                        x: num_attr(e, "x", 0.0)?,
                        y: num_attr(e, "y", 0.0)?,
                        runs,
                        size: st.font_size,
                        anchor: st.anchor,
                        spacing: st.spacing,
                        fill: st.fill.clone(),
                        opacity: st.fill_opacity,
                    },
                });
            }
            other => return Err(format!("svg: <{other}> is not supported here")),
        }
        Ok(())
    }

    fn children(
        &mut self,
        e: &Element,
        st: &Style,
        m: Affine,
        group: Option<&str>,
        out: &mut Vec<Item>,
    ) -> Result<(), String> {
        for c in &e.children {
            match c {
                Node::El(c) => self.walk(c, st, m, group, out)?,
                Node::Text(t) => return Err(format!("svg: text {t:?} in <{}>", e.name)),
            }
        }
        Ok(())
    }

    fn pattern(&mut self, p: &Element, st: &Style) -> Result<(), String> {
        let (pst, m) = self.prepare(p, st, Affine::ID)?;
        if attr(p, "patternUnits") != Some("userSpaceOnUse") {
            return Err("svg: a pattern needs patternUnits=\"userSpaceOnUse\"".into());
        }
        if m != Affine::ID {
            return Err("svg: a transformed pattern is not supported".into());
        }
        let id = attr(p, "id").ok_or("svg: a pattern without an id")?;
        let mut items = Vec::new();
        self.children(p, &pst, Affine::ID, None, &mut items)?;
        self.patterns.insert(
            id.to_string(),
            Pattern {
                x: num_attr(p, "x", 0.0)?,
                y: num_attr(p, "y", 0.0)?,
                w: num_attr(p, "width", 0.0)?,
                h: num_attr(p, "height", 0.0)?,
                items,
            },
        );
        Ok(())
    }
}

/// Text content with SVG's default white space handling: newlines dropped, tabs as spaces,
/// runs of spaces as one.
fn collapse(t: &str) -> String {
    let t: String = t
        .chars()
        .filter(|&c| c != '\n' && c != '\r')
        .map(|c| if c == '\t' { ' ' } else { c })
        .collect();
    let mut out = String::new();
    for w in t.split(' ').filter(|w| !w.is_empty()) {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(w);
    }
    out
}

impl Doc {
    /// Parse a drawing.
    pub fn parse(src: &str) -> Result<Doc, String> {
        let mut x = Xml { s: src, i: 0 };
        x.skip_misc()?;
        let root = x.element()?;
        x.skip_misc()?;
        if x.i < src.len() {
            return x.err("content after the root element");
        }
        if root.name != "svg" {
            return Err(format!("svg: the root is <{}>", root.name));
        }
        let mut b = Builder {
            items: Vec::new(),
            patterns: HashMap::new(),
            elements: HashMap::new(),
            view_box: None,
        };
        let mut items = Vec::new();
        b.walk(&root, &Style::default(), Affine::ID, None, &mut items)?;
        for it in &items {
            let ps = match &it.kind {
                Kind::Shape { fill, stroke, .. } => {
                    vec![Some(fill), stroke.as_ref().map(|s| &s.paint)]
                }
                Kind::Text { fill, .. } => vec![Some(fill)],
            };
            for p in ps.into_iter().flatten() {
                if let Paint::Pattern(id) = p {
                    if !b.patterns.contains_key(id) {
                        return Err(format!("svg: url(#{id}) names no pattern"));
                    }
                }
            }
        }
        b.items = items;
        Ok(Doc {
            view_box: b.view_box.ok_or("svg: no viewBox")?,
            items: b.items,
            patterns: b.patterns,
            elements: b.elements,
        })
    }

    /// The items with own id or group `id`.
    pub fn group<'a>(&'a self, id: &'a str) -> impl Iterator<Item = &'a Item> + 'a {
        self.items
            .iter()
            .filter(move |it| it.group.as_deref() == Some(id))
    }

    /// The index of the item whose own id is `id`.
    pub fn find(&self, id: &str) -> Option<usize> {
        self.items
            .iter()
            .position(|it| it.id.as_deref() == Some(id))
    }
}

// ---------------------------------------------------------------------------------------------
// Flattening.

/// A flattened subpath: its points and whether it is closed.
type Poly = (Vec<P>, bool);

/// The points of an arc from `p1` to `p2` (SVG's endpoint parameterisation, its implementation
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
    let (sphi, cphi) = sin_cos64(f64::from(rot).to_radians());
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
    let t1 = atan2_64(uy, ux);
    let mut dt = atan2_64(vy, vx) - t1;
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
    let (sd, cd) = sin_cos64(dt / n as f64);
    // Vertices a little outside the curve, so that the polygon's area is the curve's (a chord
    // cuts off as much as the vertices add): n sin(2a)/2 f^2 = n a for a step of 2a.
    let a = (dt / n as f64).abs();
    let (rx, ry) = if a > 1e-9 {
        let f = (a / sd.abs().max(1e-12)).sqrt();
        (rx * f, ry * f)
    } else {
        (rx, ry)
    };
    let (mut s, mut c) = sin_cos64(t1);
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

fn flatten_into(segs: &[Seg], tol: f32, out: &mut Vec<Poly>) {
    let mut cur: Vec<P> = Vec::new();
    let mut pos: P = (0.0, 0.0);
    let mut start: P = (0.0, 0.0);
    let flush = |cur: &mut Vec<P>, closed: bool, out: &mut Vec<Poly>| {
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

/// `g` flattened with tolerance `tol` (in `g`'s units).
pub fn flatten(g: &Geom, tol: f32) -> Vec<Poly> {
    let mut out = Vec::new();
    match *g {
        Geom::Circle { cx, cy, r } => {
            if r > 0.0 {
                let mut pts = Vec::new();
                ellipse_points(
                    (f64::from(cx), f64::from(cy)),
                    (f64::from(r), f64::from(r)),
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

fn signed_area(p: &[P]) -> f32 {
    let mut a = 0.0;
    for i in 0..p.len() {
        let (q, r) = (p[i], p[(i + 1) % p.len()]);
        a += q.0 * r.1 - r.0 * q.1;
    }
    a / 2.0
}

/// Push `p` with a positive orientation (so that every piece of a stroke adds coverage).
fn push_pos(out: &mut Vec<Vec<P>>, mut p: Vec<P>) {
    if p.len() < 3 {
        return;
    }
    if signed_area(&p) < 0.0 {
        p.reverse();
    }
    out.push(p);
}

fn disc(c: P, r: f32, tol: f32) -> Vec<P> {
    let mut pts = Vec::new();
    ellipse_points(
        (f64::from(c.0), f64::from(c.1)),
        (f64::from(r), f64::from(r)),
        (0.0, 1.0),
        0.0,
        std::f64::consts::TAU,
        tol,
        (true, None),
        &mut pts,
    );
    pts.pop();
    pts
}

fn unit(a: P, b: P) -> P {
    let l = dist(a, b);
    ((b.0 - a.0) / l, (b.1 - a.1) / l)
}

/// The stroke of one flattened subpath as polygons (all positive).
fn stroke_poly(pts: &[P], closed: bool, s: &Stroke, tol: f32, out: &mut Vec<Vec<P>>) {
    let hw = s.width / 2.0;
    let mut p: Vec<P> = Vec::with_capacity(pts.len());
    for &q in pts {
        if p.last().is_none_or(|&l| dist(l, q) > 1e-6) {
            p.push(q);
        }
    }
    if closed && p.len() > 1 && dist(p[0], p[p.len() - 1]) <= 1e-6 {
        p.pop();
    }
    if p.len() == 1 {
        // a zero-length subpath: a round cap draws a dot, a square cap a square
        let c = p[0];
        match s.cap {
            Cap::Round => push_pos(out, disc(c, hw, tol)),
            Cap::Square => push_pos(
                out,
                vec![
                    (c.0 - hw, c.1 - hw),
                    (c.0 + hw, c.1 - hw),
                    (c.0 + hw, c.1 + hw),
                    (c.0 - hw, c.1 + hw),
                ],
            ),
            Cap::Butt => {}
        }
        return;
    }
    if p.is_empty() {
        return;
    }
    let n = p.len();
    let nseg = if closed { n } else { n - 1 };
    for i in 0..nseg {
        let (a, b) = (p[i], p[(i + 1) % n]);
        let d = unit(a, b);
        let nv = (-d.1 * hw, d.0 * hw);
        push_pos(
            out,
            vec![
                (a.0 + nv.0, a.1 + nv.1),
                (b.0 + nv.0, b.1 + nv.1),
                (b.0 - nv.0, b.1 - nv.1),
                (a.0 - nv.0, a.1 - nv.1),
            ],
        );
    }
    // joins
    let joins: Vec<usize> = if closed {
        (0..n).collect()
    } else {
        (1..n - 1).collect()
    };
    for i in joins {
        let (prev, v, next) = (p[(i + n - 1) % n], p[i], p[(i + 1) % n]);
        let (d0, d1) = (unit(prev, v), unit(v, next));
        let cross = d0.0 * d1.1 - d0.1 * d1.0;
        let dot = d0.0 * d1.0 + d0.1 * d1.1;
        if cross.abs() < 1e-7 && dot > 0.0 {
            continue;
        }
        // the outer side: where the offset edges part
        let sgn = if cross > 0.0 { -1.0 } else { 1.0 };
        let n0 = (-d0.1 * hw * sgn, d0.0 * hw * sgn);
        let n1 = (-d1.1 * hw * sgn, d1.0 * hw * sgn);
        let a = (v.0 + n0.0, v.1 + n0.1);
        let b = (v.0 + n1.0, v.1 + n1.1);
        match s.join {
            Join::Round => push_pos(out, disc(v, hw, tol)),
            Join::Bevel => push_pos(out, vec![v, a, b]),
            Join::Miter => {
                // miter length / stroke width = 1 / sin(theta / 2), theta the inner angle
                let ratio = (2.0 / (1.0 + dot).max(1e-9)).sqrt();
                if ratio <= 4.0 {
                    let (mx, my) = (n0.0 + n1.0, n0.1 + n1.1);
                    let ml = (mx * mx + my * my).sqrt().max(1e-9);
                    let tip = (v.0 + mx / ml * hw * ratio, v.1 + my / ml * hw * ratio);
                    push_pos(out, vec![v, a, tip, b]);
                } else {
                    push_pos(out, vec![v, a, b]);
                }
            }
        }
    }
    if !closed {
        for (end, inner) in [(p[0], p[1]), (p[n - 1], p[n - 2])] {
            let d = unit(inner, end);
            let nv = (-d.1 * hw, d.0 * hw);
            match s.cap {
                Cap::Butt => {}
                Cap::Round => push_pos(out, disc(end, hw, tol)),
                Cap::Square => {
                    let f = (end.0 + d.0 * hw, end.1 + d.1 * hw);
                    push_pos(
                        out,
                        vec![
                            (end.0 + nv.0, end.1 + nv.1),
                            (f.0 + nv.0, f.1 + nv.1),
                            (f.0 - nv.0, f.1 - nv.1),
                            (end.0 - nv.0, end.1 - nv.1),
                        ],
                    );
                }
            }
        }
    }
}

/// Cut `polys` into dashes (open subpaths): `dash` scaled by `scale`, starting at `offset`.
fn dashes(polys: &[Poly], dash: &[f32], offset: f32, scale: f32) -> Vec<Poly> {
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

fn poly_len(polys: &[Poly]) -> f32 {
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
// Coverage.

/// An exact-area coverage accumulator over a box of the target.
struct Acc {
    x0: i32,
    y0: i32,
    w: usize,
    h: usize,
    /// `w + 2` per row.
    a: Vec<f32>,
}

impl Acc {
    fn new(x0: i32, y0: i32, x1: i32, y1: i32) -> Option<Acc> {
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        let (w, h) = ((x1 - x0) as usize, (y1 - y0) as usize);
        Some(Acc {
            x0,
            y0,
            w,
            h,
            a: vec![0.0; (w + 2) * h],
        })
    }

    /// Add a polygon's edges (target pixels).
    fn poly(&mut self, p: &[P]) {
        for i in 0..p.len() {
            let (a, b) = (p[i], p[(i + 1) % p.len()]);
            self.line(
                (a.0 - self.x0 as f32, a.1 - self.y0 as f32),
                (b.0 - self.x0 as f32, b.1 - self.y0 as f32),
            );
        }
    }

    /// One edge, clipped to the box's columns: the parts left of it fold onto its left edge,
    /// those right of it fall off (they cover nothing in the box).
    fn line(&mut self, p0: P, p1: P) {
        if p0.1 == p1.1 {
            return;
        }
        let w = self.w as f32;
        // split where the edge crosses x = 0 and x = w
        let mut pts = [p0, p1, p1, p1];
        let mut n = 2;
        let mut cuts: Vec<f32> = Vec::with_capacity(2);
        for xc in [0.0, w] {
            if (p0.0 - xc) * (p1.0 - xc) < 0.0 {
                cuts.push((xc - p0.0) / (p1.0 - p0.0));
            }
        }
        cuts.sort_by(f32::total_cmp);
        if !cuts.is_empty() {
            n = 0;
            pts[n] = p0;
            n += 1;
            for t in cuts {
                pts[n] = (p0.0 + (p1.0 - p0.0) * t, p0.1 + (p1.1 - p0.1) * t);
                n += 1;
            }
            pts[n] = p1;
            n += 1;
        }
        for k in 0..n - 1 {
            let (a, b) = (pts[k], pts[k + 1]);
            let ca = (a.0.clamp(0.0, w), a.1);
            let cb = (b.0.clamp(0.0, w), b.1);
            self.edge(ca, cb);
        }
    }

    /// An edge with both ends inside the box's columns.
    fn edge(&mut self, p0: P, p1: P) {
        if p0.1 == p1.1 {
            return;
        }
        let (dir, a, b) = if p0.1 < p1.1 {
            (1.0f32, p0, p1)
        } else {
            (-1.0f32, p1, p0)
        };
        let dxdy = (b.0 - a.0) / (b.1 - a.1);
        let h = self.h as f32;
        let y_start = a.1.max(0.0);
        let y_end = b.1.min(h);
        if y_start >= y_end {
            return;
        }
        let stride = self.w + 2;
        let mut x = a.0 + (y_start - a.1) * dxdy;
        let row0 = y_start.floor() as usize;
        let row1 = (y_end.ceil() as usize).min(self.h);
        for row in row0..row1 {
            let ry = row as f32;
            let dy = (ry + 1.0).min(y_end) - ry.max(y_start);
            let xnext = x + dxdy * dy;
            let d = dy * dir;
            let (xl, xr) = if x < xnext { (x, xnext) } else { (xnext, x) };
            let base = row * stride;
            let xlf = xl.floor();
            let xli = xlf as usize;
            let xri = xr.ceil() as usize;
            let acc = &mut self.a[base..base + stride];
            if xri <= xli + 1 {
                let xmf = 0.5 * (x + xnext) - xlf;
                acc[xli] += d - d * xmf;
                acc[xli + 1] += d * xmf;
            } else {
                let s = 1.0 / (xr - xl);
                let x0f = xl - xlf;
                let a0 = 0.5 * s * (1.0 - x0f) * (1.0 - x0f);
                let x1f = xr - xr.ceil() + 1.0;
                let am = 0.5 * s * x1f * x1f;
                acc[xli] += d * a0;
                if xri == xli + 2 {
                    acc[xli + 1] += d * (1.0 - a0 - am);
                } else {
                    let a1 = s * (1.5 - x0f);
                    acc[xli + 1] += d * (a1 - a0);
                    for c in acc.iter_mut().take(xri - 1).skip(xli + 2) {
                        *c += d * s;
                    }
                    let a2 = a1 + (xri - xli - 3) as f32 * s;
                    acc[xri - 1] += d * (1.0 - a2 - am);
                }
                acc[xri] += d * am;
            }
            x = xnext;
        }
    }

    /// The coverage, row by row: `f(x, y, coverage)` for each covered target pixel.
    fn each(&self, mut f: impl FnMut(i32, i32, f32)) {
        let stride = self.w + 2;
        for row in 0..self.h {
            let mut s = 0.0f32;
            let r = &self.a[row * stride..row * stride + stride];
            for (col, v) in r.iter().take(self.w).enumerate() {
                s += v;
                let c = s.abs().min(1.0);
                if c > 1.0 / 512.0 {
                    f(self.x0 + col as i32, self.y0 + row as i32, c);
                }
            }
        }
    }

    /// The coverage at a target pixel (0 outside the box), after [`Acc::integrate`].
    fn at(&self, x: i32, y: i32) -> f32 {
        let (cx, cy) = (x - self.x0, y - self.y0);
        if cx < 0 || cy < 0 || cx as usize >= self.w || cy as usize >= self.h {
            return 0.0;
        }
        self.a[cy as usize * (self.w + 2) + cx as usize]
    }

    /// Turn the accumulation into coverage in place.
    fn integrate(&mut self) {
        let stride = self.w + 2;
        for row in 0..self.h {
            let mut s = 0.0f32;
            for v in &mut self.a[row * stride..row * stride + stride] {
                s += *v;
                *v = s.abs().min(1.0);
            }
        }
    }
}

/// A 0RGB target with clipping.
pub struct Target<'a> {
    pub buf: &'a mut [u32],
    pub w: u32,
    pub h: u32,
}

fn mix(under: u32, over: u32, a: f32) -> u32 {
    crate::text::mix(under, over, (a.clamp(0.0, 1.0) * 255.0).round() as u32)
}

fn bbox(polys: &[Vec<P>]) -> Option<(i32, i32, i32, i32)> {
    let mut b = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for p in polys {
        for &(x, y) in p {
            b = (b.0.min(x), b.1.min(y), b.2.max(x), b.3.max(y));
        }
    }
    (b.0 <= b.2).then(|| {
        (
            b.0.floor() as i32,
            b.1.floor() as i32,
            b.2.ceil() as i32 + 1,
            b.3.ceil() as i32 + 1,
        )
    })
}

impl Target<'_> {
    fn acc(&self, polys: &[Vec<P>]) -> Option<Acc> {
        let (x0, y0, x1, y1) = bbox(polys)?;
        let mut acc = Acc::new(
            x0.max(0),
            y0.max(0),
            x1.min(self.w as i32),
            y1.min(self.h as i32),
        )?;
        for p in polys {
            acc.poly(p);
        }
        Some(acc)
    }

    /// Fill `polys` (target pixels) in `c` at `opacity`.
    pub fn fill_polys(&mut self, polys: &[Vec<P>], c: u32, opacity: f32) {
        if let Some(acc) = self.acc(polys) {
            let w = self.w as usize;
            acc.each(|x, y, cov| {
                let p = &mut self.buf[y as usize * w + x as usize];
                *p = mix(*p, c, cov * opacity);
            });
        }
    }
}

/// How a drawing is placed on a target: viewBox units to target pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    /// Pixels per viewBox unit.
    pub k: f32,
    /// Where viewBox (0, 0) lands.
    pub x: f32,
    pub y: f32,
}

impl Place {
    fn affine(&self) -> Affine {
        Affine {
            a: self.k,
            d: self.k,
            e: self.x,
            f: self.y,
            ..Affine::ID
        }
    }
}

/// The flattening tolerance, target pixels.
const TOL: f32 = 0.1;

impl Doc {
    /// Draw `items` (of this document) on `t` at `place`.
    pub fn draw<'a>(
        &self,
        t: &mut Target,
        place: Place,
        items: impl IntoIterator<Item = &'a Item>,
    ) {
        for it in items {
            self.draw_item(t, place, it, Affine::ID);
        }
    }

    /// Draw one item, with `extra` applied to it in viewBox coordinates first (after its own
    /// transform: `extra ∘ item.transform`).
    pub fn draw_item(&self, t: &mut Target, place: Place, it: &Item, extra: Affine) {
        let m = place.affine().then(extra).then(it.transform);
        match &it.kind {
            Kind::Shape {
                geom,
                fill,
                fill_opacity,
                stroke,
                path_length,
            } => {
                let sc = m.scale_of().max(1e-6);
                let polys = flatten(geom, TOL / sc);
                let dev = |ps: &[Vec<P>]| -> Vec<Vec<P>> {
                    ps.iter()
                        .map(|p| p.iter().map(|&q| m.apply(q)).collect())
                        .collect()
                };
                if *fill != Paint::None && *fill_opacity > 0.0 {
                    let rings: Vec<Vec<P>> = polys.iter().map(|(p, _)| p.clone()).collect();
                    let dpolys = dev(&rings);
                    match fill {
                        Paint::Color { rgb, .. } => t.fill_polys(&dpolys, *rgb, *fill_opacity),
                        Paint::Pattern(id) => {
                            self.fill_pattern(t, place, &dpolys, id, *fill_opacity, extra)
                        }
                        Paint::None => {}
                    }
                }
                if let Some(s) = stroke {
                    let pieces = match s.dash.is_empty() {
                        true => polys.clone(),
                        false => {
                            let scale = match path_length {
                                Some(pl) if *pl > 0.0 => poly_len(&polys) / pl,
                                _ => 1.0,
                            };
                            dashes(&polys, &s.dash, s.dash_offset, scale)
                        }
                    };
                    let mut out = Vec::new();
                    for (p, closed) in &pieces {
                        stroke_poly(p, *closed, s, TOL / sc, &mut out);
                    }
                    let dout = dev(&out);
                    match &s.paint {
                        Paint::Color { rgb, .. } => t.fill_polys(&dout, *rgb, s.opacity),
                        Paint::Pattern(id) => {
                            self.fill_pattern(t, place, &dout, id, s.opacity, extra)
                        }
                        Paint::None => {}
                    }
                }
            }
            Kind::Text {
                x,
                y,
                runs,
                size,
                anchor,
                spacing,
                fill,
                opacity,
            } => {
                if let Paint::Color { rgb, .. } = fill {
                    draw_text(
                        t,
                        m,
                        (*x, *y),
                        runs,
                        *size,
                        *anchor,
                        *spacing,
                        *rgb,
                        *opacity,
                    );
                }
            }
        }
    }

    /// Fill `shape` (target pixels) with pattern `id`: each of the pattern's items, repeated
    /// over the shape's box and clipped to the shape.
    fn fill_pattern(
        &self,
        t: &mut Target,
        place: Place,
        shape: &[Vec<P>],
        id: &str,
        opacity: f32,
        extra: Affine,
    ) {
        let Some(pat) = self.patterns.get(id) else {
            return;
        };
        let Some(mut clip) = t.acc(shape) else {
            return;
        };
        clip.integrate();
        let Some((bx0, by0, bx1, by1)) = bbox(shape) else {
            return;
        };
        if pat.w <= 0.0 || pat.h <= 0.0 {
            return;
        }
        // the shape's box in viewBox units (no rotation: patterns go untransformed)
        let m = place.affine().then(extra);
        if !m.axis_aligned() {
            return;
        }
        let (ux0, uy0) = ((bx0 as f32 - m.e) / m.a, (by0 as f32 - m.f) / m.d);
        let (ux1, uy1) = ((bx1 as f32 - m.e) / m.a, (by1 as f32 - m.f) / m.d);
        let i0 = ((ux0 - pat.x) / pat.w).floor() as i32 - 1;
        let i1 = ((ux1 - pat.x) / pat.w).ceil() as i32 + 1;
        let j0 = ((uy0 - pat.y) / pat.h).floor() as i32 - 1;
        let j1 = ((uy1 - pat.y) / pat.h).ceil() as i32 + 1;
        for it in &pat.items {
            let Kind::Shape {
                geom,
                fill: Paint::Color { rgb, .. },
                fill_opacity,
                stroke: None,
                ..
            } = &it.kind
            else {
                // only plain filled shapes in a tile (what the drawing has)
                continue;
            };
            let mut polys = Vec::new();
            let sc = m.scale_of() * it.transform.scale_of();
            let local = flatten(geom, TOL / sc.max(1e-6));
            for j in j0..=j1 {
                for i in i0..=i1 {
                    let tile = m
                        .then(Affine::translate(
                            pat.x + i as f32 * pat.w,
                            pat.y + j as f32 * pat.h,
                        ))
                        .then(it.transform);
                    for (p, _) in &local {
                        polys.push(p.iter().map(|&q| tile.apply(q)).collect::<Vec<P>>());
                    }
                }
            }
            if let Some(acc) = t.acc(&polys) {
                let w = t.w as usize;
                let buf = &mut *t.buf;
                acc.each(|x, y, cov| {
                    let c = cov * clip.at(x, y) * fill_opacity * opacity;
                    let p = &mut buf[y as usize * w + x as usize];
                    *p = mix(*p, *rgb, c);
                });
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Text.

/// The tangent of the italic shear (12 degrees).
const ITALIC: f32 = 0.2126;

#[allow(clippy::too_many_arguments)]
fn draw_text(
    t: &mut Target,
    m: Affine,
    (x, y): P,
    runs: &[Run],
    size: f32,
    anchor: Anchor,
    spacing: f32,
    rgb: u32,
    opacity: f32,
) {
    let sc = m.scale_of();
    let px = size * sc;
    if px < 1.0 {
        return;
    }
    let sp = spacing * sc;
    // the runs' advance, target pixels
    let mut total = 0.0f32;
    for r in runs {
        for c in r.text.chars() {
            total += crate::text::advance(c, px) + sp;
        }
    }
    let x0 = match anchor {
        Anchor::Start => 0.0,
        Anchor::Middle => -total / 2.0,
        Anchor::End => -total,
    };
    // Draw into a coverage buffer in text space (target pixels, unrotated, the baseline at
    // `asc`), then map it through the rotation part of `m`.
    let asc = (px * 1.2).ceil();
    let desc = (px * 0.4).ceil();
    let pad = (px * 0.5).ceil();
    let (bw, bh) = (
        (total + 2.0 * pad).ceil() as usize + 2,
        (asc + desc) as usize + 2,
    );
    let mut cov = vec![0f32; bw * bh];
    let mut pen = pad;
    for r in runs {
        let bold = if r.weight > 400 {
            f32::from(r.weight - 400) / 100.0 * 0.018 * px
        } else {
            0.0
        };
        for c in r.text.chars() {
            let g = crate::text::glyph(c, px);
            let (gm, gc) = (&g.0, &g.1);
            let gx = pen.round() as i64 + i64::from(gm.xmin);
            let gy = asc as i64 - gm.height as i64 - i64::from(gm.ymin);
            for row in 0..gm.height {
                let yy = gy + row as i64;
                if yy < 0 || yy >= bh as i64 {
                    continue;
                }
                // the shear of an italic run: rows above the baseline move right
                let shift = if r.italic {
                    (asc - yy as f32 - 0.5) * ITALIC
                } else {
                    0.0
                };
                let (si, sf) = (shift.floor(), shift - shift.floor());
                for col in 0..gm.width {
                    let a = f32::from(gc[row * gm.width + col]) / 255.0;
                    if a == 0.0 {
                        continue;
                    }
                    let base = gx + col as i64 + si as i64;
                    for (dx, wgt) in [(0i64, 1.0 - sf), (1, sf)] {
                        let xx = base + dx;
                        if xx >= 0 && (xx as usize) < bw && wgt > 0.0 {
                            let cell = &mut cov[yy as usize * bw + xx as usize];
                            *cell = (*cell + a * wgt).min(1.0);
                        }
                    }
                }
            }
            pen += crate::text::advance(c, px) + sp;
        }
        if bold > 0.0 {
            // thicken: each pixel takes the larger of itself and the pixel `bold` to its left
            let (bi, bf) = (bold.floor() as usize, bold - bold.floor());
            for row in 0..bh {
                let line: Vec<f32> = cov[row * bw..(row + 1) * bw].to_vec();
                for col in 0..bw {
                    let sample = |k: usize| if col >= k { line[col - k] } else { 0.0 };
                    let shifted = sample(bi) * (1.0 - bf) + sample(bi + 1) * bf;
                    cov[row * bw + col] = line[col].max(shifted);
                }
            }
        }
    }
    // text space (u, v) -> target: m((x + (u - pad + x0) / sc, y + (v - asc) / sc))
    let to_user = |u: f32, v: f32| (x + (u - pad + x0) / sc, y + (v - asc) / sc);
    if m.axis_aligned() && m.a > 0.0 && m.d > 0.0 {
        // a straight copy, snapped to whole pixels
        let (tx, ty) = m.apply(to_user(0.0, 0.0));
        let (ox, oy) = (tx.round() as i64, ty.round() as i64);
        for v in 0..bh {
            let yy = oy + v as i64;
            if yy < 0 || yy >= i64::from(t.h) {
                continue;
            }
            for u in 0..bw {
                let a = cov[v * bw + u];
                let xx = ox + u as i64;
                if a > 0.0 && xx >= 0 && xx < i64::from(t.w) {
                    let p = &mut t.buf[yy as usize * t.w as usize + xx as usize];
                    *p = mix(*p, rgb, a * opacity);
                }
            }
        }
        return;
    }
    // rotated: sample the buffer bilinearly at each target pixel's centre
    let corners = [
        m.apply(to_user(0.0, 0.0)),
        m.apply(to_user(bw as f32, 0.0)),
        m.apply(to_user(0.0, bh as f32)),
        m.apply(to_user(bw as f32, bh as f32)),
    ];
    let (mut x0b, mut y0b, mut x1b, mut y1b) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for (cx, cy) in corners {
        x0b = x0b.min(cx);
        y0b = y0b.min(cy);
        x1b = x1b.max(cx);
        y1b = y1b.max(cy);
    }
    // the inverse of `m`
    let det = m.a * m.d - m.b * m.c;
    if det == 0.0 {
        return;
    }
    let inv = |px: f32, py: f32| {
        let (dx, dy) = (px - m.e, py - m.f);
        ((m.d * dx - m.c * dy) / det, (-m.b * dx + m.a * dy) / det)
    };
    let sample = |u: f32, v: f32| {
        let (u, v) = (u - 0.5, v - 0.5);
        let (ui, vi) = (u.floor(), v.floor());
        let (fu, fv) = (u - ui, v - vi);
        let at = |a: f32, b: f32| {
            if a < 0.0 || b < 0.0 || a as usize >= bw || b as usize >= bh {
                0.0
            } else {
                cov[b as usize * bw + a as usize]
            }
        };
        at(ui, vi) * (1.0 - fu) * (1.0 - fv)
            + at(ui + 1.0, vi) * fu * (1.0 - fv)
            + at(ui, vi + 1.0) * (1.0 - fu) * fv
            + at(ui + 1.0, vi + 1.0) * fu * fv
    };
    for yy in (y0b.floor().max(0.0) as u32)..(y1b.ceil().max(0.0) as u32).min(t.h) {
        for xx in (x0b.floor().max(0.0) as u32)..(x1b.ceil().max(0.0) as u32).min(t.w) {
            let (ux, uy) = inv(xx as f32 + 0.5, yy as f32 + 0.5);
            // user -> text space
            let u = (ux - x) * sc + pad - x0;
            let v = (uy - y) * sc + asc;
            let a = sample(u, v);
            if a > 0.0 {
                let p = &mut t.buf[(yy * t.w + xx) as usize];
                *p = mix(*p, rgb, a * opacity);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DRAWING: &str = include_str!("../assets/op-xy.svg");

    #[test]
    fn the_drawing_parses_with_every_element_kind_it_has() {
        let d = Doc::parse(DRAWING).expect("the drawing parses");
        assert_eq!(d.view_box, (0.0, 0.0, 1000.0, 364.0));
        // Every element kind in the file was met (and only those).
        let mut kinds: Vec<&str> = d.elements.keys().map(String::as_str).collect();
        kinds.sort_unstable();
        assert_eq!(
            kinds,
            ["circle", "defs", "g", "path", "pattern", "rect", "svg"]
        );
        // The grille pattern, with its one circle.
        let p = &d.patterns["op-xy-grille"];
        assert_eq!(
            (p.x, p.y, p.w, p.h, p.items.len()),
            (31.99, 31.82, 6.81, 6.81, 1)
        );
        // Colours: the variable's fallback, its name kept.
        let body = d.items.iter().find(|i| i.fill().var() == Some("dw-body"));
        assert_eq!(body.and_then(|i| i.fill().rgb()), Some(0x25272a));
        // Every path command family in the file parsed into segments, arcs among them.
        let arcs = d
            .items
            .iter()
            .filter(|i| match &i.kind {
                Kind::Shape {
                    geom: Geom::Path(s),
                    ..
                } => s.iter().any(|s| matches!(s, Seg::Arc { .. })),
                _ => false,
            })
            .count();
        assert!(arcs >= 3, "{arcs}");
        // The ids.
        for id in [
            "screen",
            "power",
            "usb",
            "volume",
            "knob-1",
            "key-rec",
            "key-note-14",
        ] {
            assert!(d.group(id).next().is_some(), "{id}");
        }
    }

    #[test]
    fn what_it_does_not_draw_fails_loudly() {
        let wrap = |inner: &str| format!("<svg viewBox=\"0 0 10 10\">{inner}</svg>");
        for bad in [
            "<ellipse cx=\"1\" cy=\"1\" rx=\"1\" ry=\"2\"/>",
            "<rect x=\"1\" filter=\"url(#f)\"/>",
            "<path d=\"M0 0 B 1 1\"/>",
            "<rect fill=\"red\"/>",
            "<g transform=\"perspective(2)\"/>",
            "<rect width=\"1px\"/>",
            "<circle r=\"1\" fill=\"url(#nothing)\"/>",
            "<text x=\"1\"><a>x</a></text>",
            "<use href=\"#a\"/>",
        ] {
            assert!(Doc::parse(&wrap(bad)).is_err(), "{bad} was accepted");
        }
        assert!(Doc::parse("<g/>").is_err());
        assert!(Doc::parse(&wrap("<rect x=\"1\" y=\"1\" width=\"2\" height=\"2\"/>")).is_ok());
    }

    #[test]
    fn paths_parse_compactly_written_numbers_and_every_command() {
        let s =
            parse_path("M1.5.5l-4.3-7.5h2v1V3zm1 1c1 1 2 2 3 3s4 4 5 5q1 1 2 2t3 3a5 5 0 1 1 8 3")
                .expect("parses");
        assert_eq!(s[0], Seg::Move((1.5, 0.5)));
        assert!(matches!(s[1], Seg::Line((x, y)) if (x + 2.8).abs() < 1e-5 && y == -7.0));
        let near = |s: Seg, p: P| matches!(s, Seg::Line(q) if dist(p, q) < 1e-5);
        assert!(near(s[2], (-0.8, -7.0)), "{:?}", s[2]);
        assert!(near(s[3], (-0.8, -6.0)), "{:?}", s[3]);
        assert!(near(s[4], (-0.8, 3.0)), "{:?}", s[4]);
        assert_eq!(s[5], Seg::Close);
        // m after z is relative to the subpath's start
        assert_eq!(s[6], Seg::Move((2.5, 1.5)));
        assert!(matches!(s[8], Seg::Cubic((x, _), _, _) if (x - 6.5).abs() < 1e-5));
        assert!(matches!(
            s[11],
            Seg::Arc {
                large: true,
                sweep: true,
                ..
            }
        ));
    }

    #[test]
    fn maths_is_close() {
        for i in -40..=40 {
            let a = f64::from(i) * 0.37;
            let (s, c) = sin_cos64(a);
            assert!(
                (s - a.sin()).abs() < 1e-9 && (c - a.cos()).abs() < 1e-9,
                "{a}"
            );
            let (y, x) = (a.sin() * 3.0, a.cos() * 2.0);
            assert!((atan2_64(y, x) - y.atan2(x)).abs() < 1e-9, "{a}");
        }
    }

    fn canvas(w: u32, h: u32) -> Vec<u32> {
        vec![0; (w * h) as usize]
    }

    #[test]
    fn fills_cover_exactly_and_strokes_have_no_seams() {
        // A 4 x 4 square at a fractional place: 16 pixels' worth of coverage.
        let (w, h) = (12u32, 12u32);
        let mut buf = canvas(w, h);
        let mut t = Target {
            buf: &mut buf,
            w,
            h,
        };
        let sq = vec![(2.5, 2.5), (6.5, 2.5), (6.5, 6.5), (2.5, 6.5)];
        t.fill_polys(&[sq], 0x00ff_ffff, 1.0);
        let sum: f32 = buf.iter().map(|&p| (p & 0xff) as f32 / 255.0).sum();
        assert!((sum - 16.0).abs() < 0.05, "{sum}");
        // A half-covered column on each side.
        assert_eq!(buf[(4 * w + 2) as usize] & 0xff, 0x80);
        assert_eq!(buf[(4 * w + 4) as usize] & 0xff, 0xff);
        // A closed square stroked: each side's quad abuts its joins without a seam.
        let doc = Doc::parse(
            "<svg viewBox=\"0 0 20 20\"><rect x=\"4\" y=\"4\" width=\"10\" height=\"10\" \
             fill=\"none\" stroke=\"#ffffff\" stroke-width=\"2\"/></svg>",
        )
        .unwrap();
        let (w, h) = (20u32, 20u32);
        let mut buf = canvas(w, h);
        doc.draw(
            &mut Target {
                buf: &mut buf,
                w,
                h,
            },
            Place {
                k: 1.0,
                x: 0.0,
                y: 0.0,
            },
            &doc.items,
        );
        for (x, y) in [(3, 3), (4, 8), (14, 14), (8, 13), (13, 4)] {
            assert_eq!(buf[(y * w + x) as usize], 0x00ff_ffff, "({x}, {y})");
        }
        assert_eq!(buf[(8 * w + 8) as usize], 0, "inside");
        assert_eq!(buf[(w + 1) as usize], 0, "outside");
    }

    #[test]
    fn dashes_follow_the_pattern_and_path_length() {
        let line = vec![(vec![(0.0, 0.0), (10.0, 0.0)], false)];
        let d = dashes(&line, &[2.0, 1.0], 0.0, 1.0);
        assert_eq!(d.len(), 4);
        assert_eq!(d[0].0, vec![(0.0, 0.0), (2.0, 0.0)]);
        assert_eq!(d[1].0, vec![(3.0, 0.0), (5.0, 0.0)]);
        assert_eq!(d[3].0, vec![(9.0, 0.0), (10.0, 0.0)]);
        // an offset shifts the pattern; a scale (pathLength) stretches it
        let d = dashes(&line, &[2.0, 1.0], 1.0, 1.0);
        assert_eq!(d[0].0, vec![(0.0, 0.0), (1.0, 0.0)]);
        let d = dashes(&line, &[2.0, 1.0], 0.0, 2.0);
        assert_eq!(d.len(), 2);
        assert_eq!(d[1].0, vec![(6.0, 0.0), (10.0, 0.0)]);
    }

    /// `inner` (in a 60 x 60 viewBox) parsed, and drawn at one pixel a unit: the document and
    /// the pixels where its blue is over half.
    fn drawn(inner: &str) -> (Doc, Vec<(u32, u32)>) {
        let doc = Doc::parse(&format!("<svg viewBox=\"0 0 60 60\">{inner}</svg>")).unwrap();
        let (w, h) = (60u32, 60u32);
        let mut buf = canvas(w, h);
        doc.draw(
            &mut Target {
                buf: &mut buf,
                w,
                h,
            },
            Place {
                k: 1.0,
                x: 0.0,
                y: 0.0,
            },
            &doc.items,
        );
        let on = (0..w * h)
            .filter(|&i| buf[i as usize] & 0xff > 0x80)
            .map(|i| (i % w, i / w))
            .collect();
        (doc, on)
    }

    /// The width and height of the box round `on`.
    fn extent(on: &[(u32, u32)]) -> (u32, u32) {
        let span = |v: Vec<u32>| v.iter().max().unwrap() - v.iter().min().unwrap() + 1;
        (
            span(on.iter().map(|p| p.0).collect()),
            span(on.iter().map(|p| p.1).collect()),
        )
    }

    // The device drawing has no text and no dashes: the renderer's code for them is held by the
    // tests from here on.

    #[test]
    fn an_italic_run_leans_right() {
        let text = |inner: &str| {
            drawn(&format!(
                "<text x=\"10\" y=\"50\" font-size=\"40\" fill=\"#0000ff\">{inner}</text>"
            ))
        };
        let (doc, lean) = text("<tspan font-style=\"italic\">l</tspan>");
        assert!(matches!(&doc.items[0].kind, Kind::Text { runs, .. }
            if runs.iter().any(|r| r.italic && r.text == "l")));
        let (_, up) = text("l");
        // The stroke of an l about 29 high leans by 12 degrees: 6 pixels, its top to the right.
        let ((lw, lh), (uw, uh)) = (extent(&lean), extent(&up));
        assert_eq!(lh, uh);
        assert!((4..=8).contains(&(lw - uw)), "{lw} {uw}");
        let left = |on: &[(u32, u32)], y: u32| on.iter().filter(|p| p.1 == y).map(|p| p.0).min();
        let (top, bottom) = (lean[0].1, lean[lean.len() - 1].1);
        assert!(left(&lean, top) > left(&lean, bottom));
    }

    #[test]
    fn letter_spacing_widens_a_text() {
        let text = |attr: &str| {
            drawn(&format!(
                "<text x=\"5\" y=\"30\" font-size=\"14\" fill=\"#0000ff\"{attr}>HHH</text>"
            ))
        };
        let (doc, wide) = text(" letter-spacing=\"4\"");
        assert!(matches!(&doc.items[0].kind, Kind::Text { spacing, .. } if *spacing == 4.0));
        let (_, tight) = text("");
        // Two gaps of 4 between three letters.
        let ((ww, wh), (tw, th)) = (extent(&wide), extent(&tight));
        assert_eq!(wh, th);
        assert!((7..=9).contains(&(ww - tw)), "{ww} {tw}");
    }

    #[test]
    fn a_rotated_text_stands_on_its_side() {
        let text = |attr: &str| {
            drawn(&format!(
                "<text x=\"30\" y=\"30\" font-size=\"14\" fill=\"#0000ff\"{attr}>HHH</text>"
            ))
        };
        let (doc, side) = text(" transform=\"rotate(-90 30 30)\"");
        assert!(!doc.items[0].transform.axis_aligned());
        let (_, flat) = text("");
        let ((sw, sh), (fw, fh)) = (extent(&side), extent(&flat));
        assert!(fw > 2 * fh, "{fw} {fh}");
        assert!(sw.abs_diff(fh) <= 1 && sh.abs_diff(fw) <= 1, "{sw} {sh}");
        // A quarter turn to the left about (30, 30): up from there, and left of it.
        assert!(side.iter().all(|p| p.0 <= 30 && p.1 <= 30), "{side:?}");
    }

    #[test]
    fn a_dash_is_measured_against_path_length() {
        let line = |attr: &str| {
            drawn(&format!(
                "<path d=\"M10 20h40\" fill=\"none\" stroke=\"#0000ff\" stroke-width=\"2\" \
                 stroke-dasharray=\"1 1\"{attr}/>"
            ))
        };
        // The line is 40 long and called 4: a dash of 1 is 10 pixels.
        let (doc, on) = line(" pathLength=\"4\"");
        assert!(matches!(&doc.items[0].kind, Kind::Shape {
            path_length: Some(l), stroke: Some(s), .. } if *l == 4.0 && s.dash == [1.0, 1.0]));
        let row: Vec<u32> = on.iter().filter(|p| p.1 == 20).map(|p| p.0).collect();
        let want: Vec<u32> = (10..20).chain(30..40).collect();
        assert_eq!(row, want);
        // Without it a dash is one pixel.
        let (_, on) = line("");
        let row: Vec<u32> = on.iter().filter(|p| p.1 == 20).map(|p| p.0).collect();
        assert_eq!(row, (10..50).step_by(2).collect::<Vec<u32>>());
    }

    #[test]
    fn circles_arcs_and_text_draw() {
        let doc = Doc::parse(
            "<svg viewBox=\"0 0 40 40\"><circle cx=\"10\" cy=\"10\" r=\"5\" fill=\"#ff0000\"/>\
             <path d=\"M20 30a5 5 0 1 1 10 0z\" fill=\"#00ff00\"/>\
             <text x=\"30\" y=\"12\" font-size=\"10\" text-anchor=\"middle\" \
             fill=\"#0000ff\">H</text></svg>",
        )
        .unwrap();
        let (w, h) = (80u32, 80u32);
        let mut buf = canvas(w, h);
        doc.draw(
            &mut Target {
                buf: &mut buf,
                w,
                h,
            },
            Place {
                k: 2.0,
                x: 0.0,
                y: 0.0,
            },
            &doc.items,
        );
        let at = |x: u32, y: u32| buf[(y * w + x) as usize];
        assert_eq!(at(20, 20), 0x00ff_0000);
        // the disc's area: pi r^2 at r = 10 pixels
        let red: f32 = buf.iter().map(|&p| ((p >> 16) & 0xff) as f32 / 255.0).sum();
        assert!((red - std::f32::consts::PI * 100.0).abs() < 1.0, "{red}");
        // the half disc above (50, 60)
        assert_eq!(at(50, 55), 0x0000_ff00);
        assert_eq!(at(50, 65), 0);
        // the H centred on x = 60, above the baseline at y = 24
        let blue: Vec<(u32, u32)> = (0..w * h)
            .filter(|&i| buf[i as usize] & 0xff > 0x80)
            .map(|i| (i % w, i / w))
            .collect();
        assert!(!blue.is_empty());
        let mx = blue.iter().map(|p| p.0).sum::<u32>() as f32 / blue.len() as f32;
        assert!((mx - 60.0).abs() < 1.5, "{mx}");
        assert!(blue.iter().all(|p| p.1 < 24 && p.1 > 8), "{blue:?}");
    }
}
