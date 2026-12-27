//! A drawing read from SVG: a tree of groups and shapes, and the gradients, patterns, clips and
//! blurs they use by name.
//!
//! What it reads: `svg` (its `viewBox`), `defs`, `g`, `use`, `rect`, `circle`, `ellipse`, `path`,
//! `linearGradient` and `radialGradient` (both units, `gradientTransform`, `href`, `fx`, `fy`)
//! with `stop`, `pattern` (tiles in user space, `patternTransform`), `clipPath`, and `filter`
//! with one `feGaussianBlur`; fill and stroke with their opacities, width, caps, joins and dashes;
//! `opacity`, `clip-path`, `filter` and `transform`. An element or an attribute outside that set
//! is an error that names it, never skipped, so that a drawing cannot look different here than
//! in a browser. Attributes that begin with `data-` are kept for the program.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::geom::{Affine, Bounds, P};
use crate::path::{self, Cap, Geom, Join, PathLexer, Pen};
use crate::xml::{self, Element};

/// What a shape is filled or stroked with.
#[derive(Clone, Debug, PartialEq)]
pub enum Paint {
    None,
    /// 0xRRGGBB
    Color(u32),
    /// A gradient or a pattern by its id.
    Server(Arc<str>),
}

/// The line round a shape.
#[derive(Clone, Debug, PartialEq)]
pub struct Stroke {
    pub paint: Paint,
    pub opacity: f32,
    pub pen: Pen,
}

/// A filled and stroked outline.
#[derive(Clone, Debug, PartialEq)]
pub struct Shape {
    pub geom: Geom,
    pub fill: Paint,
    pub fill_opacity: f32,
    pub stroke: Option<Stroke>,
    /// The length that the dashes are measured against.
    pub path_length: Option<f32>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Group(Vec<Node>),
    Shape(Shape),
}

/// What the program does with a node. A drawing just read has no marks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mark {
    #[default]
    None,
    /// Drawn as the unit is now: its number.
    Live(usize),
    /// In a button or a switch: what is worked, and its shadows by their numbers.
    Cap,
    Shadow(usize),
    /// What of a fader is down in its slot.
    Sunk,
}

/// An element that draws.
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub mark: Mark,
    pub id: Option<String>,
    /// To the parent's units.
    pub transform: Affine,
    pub opacity: f32,
    pub clip: Option<Arc<str>>,
    pub filter: Option<Arc<str>>,
    /// The `data-` attributes.
    pub data: Vec<(String, String)>,
    pub kind: Kind,
}

impl Node {
    /// Whether it is drawn apart and put on the picture as one.
    pub fn has_effects(&self) -> bool {
        self.opacity < 1.0 || self.clip.is_some() || self.filter.is_some()
    }

    /// The number in the attribute `name`, if it has one.
    pub fn data(&self, name: &str) -> Option<f32> {
        self.data
            .iter()
            .find(|(n, _)| n == name)
            .and_then(|(_, v)| v.trim().parse().ok())
    }

    pub fn children(&self) -> &[Node] {
        match &self.kind {
            Kind::Group(c) => c,
            Kind::Shape(_) => &[],
        }
    }

    pub fn children_mut(&mut self) -> &mut [Node] {
        match &mut self.kind {
            Kind::Group(c) => c,
            Kind::Shape(_) => &mut [],
        }
    }
}

/// How many colours a gradient is kept as.
const RAMP: usize = 2048;

/// A gradient's colours, from its start to its end.
#[derive(Clone, Debug, PartialEq)]
pub struct Ramp {
    /// Red, green, blue (each times alpha) and alpha.
    colors: Vec<[f32; 4]>,
}

impl Ramp {
    /// SVG blends the colours before they are multiplied with alpha.
    fn new(stops: &[(f32, u32, f32)]) -> Ramp {
        let of = |(_, rgb, a): (f32, u32, f32)| {
            let c = unpack(rgb);
            [c[0], c[1], c[2], a]
        };
        let mut next = 0;
        let colors = (0..RAMP)
            .map(|i| {
                let t = (i as f32 + 0.5) / RAMP as f32;
                while next < stops.len() && stops[next].0 <= t {
                    next += 1;
                }
                let c = if next == 0 {
                    of(stops[0])
                } else if next == stops.len() {
                    of(stops[next - 1])
                } else {
                    let (a, b) = (stops[next - 1], stops[next]);
                    let k = (t - a.0) / (b.0 - a.0);
                    let (a, b) = (of(a), of(b));
                    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * k)
                };
                [c[0] * c[3], c[1] * c[3], c[2] * c[3], c[3]]
            })
            .collect();
        Ramp { colors }
    }

    /// The colour at `t`, the ends going on beyond 0 and 1.
    #[inline]
    pub fn at(&self, t: f32) -> [f32; 4] {
        let i = (t * RAMP as f32).clamp(0.0, (RAMP - 1) as f32) as usize;
        self.colors[i.min(RAMP - 1)]
    }

    pub fn last(&self) -> [f32; 4] {
        self.colors[RAMP - 1]
    }
}

/// Where a gradient's colours run.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Run {
    Linear {
        from: P,
        to: P,
    },
    /// From the point `focus` to the circle.
    Radial {
        centre: P,
        r: f32,
        focus: P,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Gradient {
    pub run: Run,
    /// The run is in fractions of the shape's box.
    pub of_box: bool,
    pub transform: Affine,
    pub ramp: Arc<Ramp>,
}

/// A tile that repeats; what is in it is measured from the tile's corner.
#[derive(Clone, Debug, PartialEq)]
pub struct Pattern {
    pub tile: Bounds,
    pub transform: Affine,
    pub nodes: Vec<Node>,
}

/// One gaussian blur.
#[derive(Clone, Debug, PartialEq)]
pub struct Blur {
    pub deviation: (f32, f32),
    /// Where it draws; outside it there is nothing.
    pub region: Bounds,
    /// The region is in fractions of the shape's box.
    pub of_box: bool,
    /// Colours are mixed as light, not as sRGB numbers: SVG's default.
    pub linear: bool,
}

/// A drawing.
#[derive(Clone, Debug, PartialEq)]
pub struct Document {
    /// The part of the plane that is the picture.
    pub view: Bounds,
    pub root: Node,
    pub gradients: HashMap<String, Gradient>,
    pub patterns: HashMap<String, Pattern>,
    pub clips: HashMap<String, Vec<Node>>,
    pub blurs: HashMap<String, Blur>,
}

/// 0xRRGGBB as three numbers up to 1.
pub fn unpack(rgb: u32) -> [f32; 3] {
    [16, 8, 0].map(|s| ((rgb >> s) & 0xff) as f32 / 255.0)
}

// ---------------------------------------------------------------------------------------------
// Attribute values.

fn number(s: &str) -> Result<f32, String> {
    let v = s.trim().parse::<f32>().ok().filter(|v| v.is_finite());
    v.ok_or_else(|| format!("not a number: {s:?}"))
}

fn numbers(s: &str) -> Result<Vec<f32>, String> {
    let mut p = PathLexer::new(s);
    let mut v = Vec::new();
    while p.more() {
        v.push(p.num()?);
    }
    Ok(v)
}

/// A number, or a percentage of `whole`.
fn number_of(s: &str, whole: f32) -> Result<f32, String> {
    match s.trim().strip_suffix('%') {
        Some(p) => Ok(number(p)? / 100.0 * whole),
        None => number(s),
    }
}

fn color(s: &str) -> Result<u32, String> {
    let bad = || format!("not a colour: {s:?} (only #rgb and #rrggbb)");
    let h = s.trim().strip_prefix('#').ok_or_else(bad)?;
    let v = u32::from_str_radix(h, 16).map_err(|_| bad())?;
    match h.len() {
        6 => Ok(v),
        3 => Ok([8, 4, 0]
            .iter()
            .fold(0, |c, s| (c << 8) | (((v >> s) & 15) * 17))),
        _ => Err(bad()),
    }
}

fn reference(s: &str) -> Result<Arc<str>, String> {
    s.trim()
        .strip_prefix("url(#")
        .and_then(|r| r.strip_suffix(')'))
        .map(Arc::from)
        .ok_or_else(|| format!("not a reference: {s:?}"))
}

fn paint(s: &str) -> Result<Paint, String> {
    match s.trim() {
        "none" => Ok(Paint::None),
        s if s.starts_with("url(") => Ok(Paint::Server(reference(s)?)),
        s => Ok(Paint::Color(color(s)?)),
    }
}

fn transform(s: &str) -> Result<Affine, String> {
    let bad = || format!("not a transform: {s:?}");
    let mut m = Affine::ID;
    let mut rest = s.trim();
    while !rest.is_empty() {
        let open = rest.find('(').ok_or_else(bad)?;
        let close = rest.find(')').filter(|&c| c > open).ok_or_else(bad)?;
        let name = rest[..open].trim().trim_start_matches(',').trim();
        let a: Vec<f64> = numbers(&rest[open + 1..close])?
            .into_iter()
            .map(f64::from)
            .collect();
        let tan = |deg: f64| deg.to_radians().tan();
        m = m.then(match (name, a.as_slice()) {
            ("translate", &[x]) => Affine::translate(x, 0.0),
            ("translate", &[x, y]) => Affine::translate(x, y),
            ("scale", &[k]) => Affine::scale(k, k),
            ("scale", &[x, y]) => Affine::scale(x, y),
            ("rotate", &[deg]) => Affine::rotate(deg),
            ("rotate", &[deg, x, y]) => Affine::about(Affine::rotate(deg), x, y),
            ("skewX", &[deg]) => Affine {
                c: tan(deg),
                ..Affine::ID
            },
            ("skewY", &[deg]) => Affine {
                b: tan(deg),
                ..Affine::ID
            },
            ("matrix", &[a, b, c, d, e, f]) => Affine { a, b, c, d, e, f },
            _ => return Err(bad()),
        });
        rest = rest[close + 1..].trim();
    }
    Ok(m)
}

/// The word `v` out of `words`.
fn choice<T: Copy>(v: &str, words: &[(&str, T)]) -> Result<T, String> {
    words
        .iter()
        .find(|(w, _)| *w == v.trim())
        .map(|&(_, t)| t)
        .ok_or_else(|| format!("{v:?} is not supported"))
}

/// userSpaceOnUse or objectBoundingBox.
const UNITS: &[(&str, bool)] = &[("userSpaceOnUse", false), ("objectBoundingBox", true)];
const MIXING: &[(&str, bool)] = &[("sRGB", false), ("linearRGB", true), ("auto", false)];

// ---------------------------------------------------------------------------------------------
// The tree.

/// What an element passes on to those in it.
#[derive(Clone, Debug)]
struct Style {
    fill: Paint,
    fill_opacity: f32,
    stroke: Paint,
    stroke_opacity: f32,
    pen: Pen,
}

impl Style {
    fn initial() -> Style {
        Style {
            fill: Paint::Color(0),
            fill_opacity: 1.0,
            stroke: Paint::None,
            stroke_opacity: 1.0,
            pen: Pen {
                width: 1.0,
                cap: Cap::Butt,
                join: Join::Miter,
                dash: Vec::new(),
                dash_offset: 0.0,
            },
        }
    }

    /// Take one attribute; false if it is none of these.
    fn set(&mut self, name: &str, v: &str) -> Result<bool, String> {
        let part = |v: &str| Ok::<f32, String>(number_of(v, 1.0)?.clamp(0.0, 1.0));
        match name {
            "fill" => self.fill = paint(v)?,
            "fill-opacity" => self.fill_opacity = part(v)?,
            "stroke" => self.stroke = paint(v)?,
            "stroke-opacity" => self.stroke_opacity = part(v)?,
            "stroke-width" => self.pen.width = number(v)?,
            "stroke-linecap" => {
                self.pen.cap = choice(
                    v,
                    &[
                        ("butt", Cap::Butt),
                        ("round", Cap::Round),
                        ("square", Cap::Square),
                    ],
                )?;
            }
            "stroke-linejoin" => {
                self.pen.join = choice(
                    v,
                    &[
                        ("miter", Join::Miter),
                        ("round", Join::Round),
                        ("bevel", Join::Bevel),
                    ],
                )?;
            }
            "stroke-dasharray" => {
                self.pen.dash = if v.trim() == "none" {
                    Vec::new()
                } else {
                    numbers(v)?
                };
            }
            "stroke-dashoffset" => self.pen.dash_offset = number(v)?,
            _ => return Ok(false),
        }
        Ok(true)
    }
}

/// The attributes of the elements that draw, besides style and effects.
const DRAWN: &[(&str, &[&str])] = &[
    ("svg", &["viewBox", "width", "height"]),
    ("defs", &[]),
    ("g", &[]),
    ("use", &["href", "x", "y"]),
    ("rect", &["x", "y", "width", "height", "rx", "ry"]),
    ("circle", &["cx", "cy", "r", "pathLength"]),
    ("ellipse", &["cx", "cy", "rx", "ry", "pathLength"]),
    ("path", &["d", "pathLength"]),
];

const LINEAR: &[&str] = &["x1", "y1", "x2", "y2"];
const RADIAL: &[&str] = &["cx", "cy", "r", "fx", "fy"];
const GRADIENT: &[&str] = &["gradientUnits", "gradientTransform", "href"];

/// The elements that others use by name, and what is in them, with their attributes.
fn served(name: &str) -> Option<Vec<&'static str>> {
    Some(match name {
        "linearGradient" => [LINEAR, GRADIENT].concat(),
        "radialGradient" => [RADIAL, GRADIENT].concat(),
        "stop" => vec!["offset", "stop-color", "stop-opacity"],
        "pattern" => vec![
            "x",
            "y",
            "width",
            "height",
            "patternUnits",
            "patternContentUnits",
            "patternTransform",
        ],
        "clipPath" => vec!["clipPathUnits"],
        "filter" => vec![
            "x",
            "y",
            "width",
            "height",
            "filterUnits",
            "color-interpolation-filters",
        ],
        "feGaussianBlur" => vec!["in", "stdDeviation", "color-interpolation-filters"],
        "title" | "desc" => vec![],
        _ => return None,
    })
}

struct Reader<'a> {
    src: &'a str,
    ids: HashMap<&'a str, &'a Element>,
    view: Bounds,
    /// The elements now being repeated by `use`, to find one that repeats itself.
    using: Vec<&'a str>,
}

impl<'a> Reader<'a> {
    /// `r` with the element it is about.
    fn in_element<T>(&self, e: &Element, r: Result<T, String>) -> Result<T, String> {
        r.map_err(|why| {
            if why.starts_with("svg line ") {
                return why;
            }
            let id = e
                .attr("id")
                .map_or(String::new(), |i| format!(" id=\"{i}\""));
            let line = xml::line_of(self.src, e.at);
            format!("svg line {line}: <{}{id}>: {why}", e.name)
        })
    }

    fn collect_ids(&mut self, e: &'a Element) -> Result<(), String> {
        let mut seen = HashSet::new();
        for (k, v) in &e.attrs {
            if !seen.insert(k) {
                return self.in_element(e, Err(format!("two attributes {k}")));
            }
            if k == "id" && self.ids.insert(v, e).is_some() {
                return self.in_element(e, Err("the id is taken".into()));
            }
        }
        for c in &e.children {
            self.collect_ids(c)?;
        }
        Ok(())
    }

    /// Whether `e`'s attributes are all known; for elements that do not draw.
    fn check_served(&self, e: &Element) -> Result<(), String> {
        let known = served(&e.name).ok_or("the element is not supported here")?;
        for (k, v) in &e.attrs {
            if k != "id" && !known.contains(&k.as_str()) {
                return Err(format!("the attribute {k}={v:?} is not supported"));
            }
        }
        Ok(())
    }

    /// The nodes of `e`'s children.
    fn children(&mut self, e: &'a Element, st: &Style) -> Result<Vec<Node>, String> {
        let mut out = Vec::new();
        for c in &e.children {
            if let Some(n) = self.node(c, st)? {
                out.push(n);
            }
        }
        Ok(out)
    }

    /// `e` as a node, if it draws.
    fn node(&mut self, e: &'a Element, inherited: &Style) -> Result<Option<Node>, String> {
        let r = self.node_inside(e, inherited);
        self.in_element(e, r)
    }

    fn node_inside(&mut self, e: &'a Element, inherited: &Style) -> Result<Option<Node>, String> {
        let Some((_, own)) = DRAWN.iter().find(|(n, _)| *n == e.name) else {
            self.check_served(e)?;
            let inside: &[&str] = match e.name.as_str() {
                "linearGradient" | "radialGradient" => &["stop"],
                "filter" => &["feGaussianBlur"],
                "pattern" | "clipPath" => {
                    self.children(e, &Style::initial())?;
                    return Ok(None);
                }
                _ => &[],
            };
            for c in &e.children {
                if !inside.contains(&c.name.as_str()) && !matches!(&*c.name, "title" | "desc") {
                    return self.in_element(c, Err("the element is not supported here".into()));
                }
                self.node(c, inherited)?;
            }
            return Ok(None);
        };
        let mut st = inherited.clone();
        let mut n = Node {
            mark: Mark::None,
            id: e.attr("id").map(str::to_string),
            transform: Affine::ID,
            opacity: 1.0,
            clip: None,
            filter: None,
            data: Vec::new(),
            kind: Kind::Group(Vec::new()),
        };
        for (k, v) in &e.attrs {
            match k.as_str() {
                "transform" => n.transform = transform(v)?,
                "opacity" => n.opacity = number_of(v, 1.0)?.clamp(0.0, 1.0),
                "clip-path" if v.trim() == "none" => {}
                "filter" if v.trim() == "none" => {}
                "clip-path" => n.clip = Some(reference(v)?),
                "filter" => n.filter = Some(reference(v)?),
                "id" | "xmlns" => {}
                k if own.contains(&k) || st.set(k, v)? => {}
                k if k.starts_with("data-") => n.data.push((k.to_string(), v.clone())),
                k => return Err(format!("the attribute {k}={v:?} is not supported")),
            }
        }
        let num = |k: &str| e.attr(k).map_or(Ok(0.0), number);
        let geom = match e.name.as_str() {
            "defs" => {
                self.children(e, &st)?;
                return Ok(None);
            }
            "svg" | "g" => {
                n.kind = Kind::Group(self.children(e, &st)?);
                return Ok(Some(n));
            }
            "use" => {
                n.transform = n
                    .transform
                    .then(Affine::translate(num("x")?.into(), num("y")?.into()));
                n.kind = Kind::Group(self.repeat(e, &st)?);
                return Ok(Some(n));
            }
            "rect" => {
                let (x, y, w, h) = (num("x")?, num("y")?, num("width")?, num("height")?);
                let r = |k: &str| e.attr(k).map(number).transpose();
                let (rx, ry) = match (r("rx")?, r("ry")?) {
                    (Some(a), Some(b)) => (a, b),
                    (Some(a), None) | (None, Some(a)) => (a, a),
                    (None, None) => (0.0, 0.0),
                };
                if w <= 0.0 || h <= 0.0 {
                    return Ok(None);
                }
                Geom::Path(path::rect_path(x, y, w, h, rx, ry))
            }
            "circle" => Geom::Ellipse {
                cx: num("cx")?,
                cy: num("cy")?,
                rx: num("r")?,
                ry: num("r")?,
            },
            "ellipse" => Geom::Ellipse {
                cx: num("cx")?,
                cy: num("cy")?,
                rx: num("rx")?,
                ry: num("ry")?,
            },
            _ => Geom::Path(path::parse_path(e.attr("d").unwrap_or(""))?),
        };
        if let Some(c) = e.children.iter().find(|c| served(&c.name) != Some(vec![])) {
            return Err(format!("<{}> in a shape", c.name));
        }
        n.kind = Kind::Shape(Shape {
            geom,
            fill: st.fill,
            fill_opacity: st.fill_opacity,
            stroke: match st.stroke {
                Paint::None => None,
                _ if st.pen.width <= 0.0 => None,
                paint => Some(Stroke {
                    paint,
                    opacity: st.stroke_opacity,
                    pen: st.pen,
                }),
            },
            path_length: e.attr("pathLength").map(number).transpose()?,
        });
        Ok(Some(n))
    }

    /// What the `use` element `e` repeats, in `e`'s style.
    fn repeat(&mut self, e: &'a Element, st: &Style) -> Result<Vec<Node>, String> {
        let href = e.attr("href").ok_or("no href")?;
        let id = href
            .strip_prefix('#')
            .ok_or_else(|| format!("href={href:?} is not in the drawing"))?;
        let what = *self
            .ids
            .get(id)
            .ok_or_else(|| format!("#{id} is not there"))?;
        if !DRAWN.iter().any(|(n, _)| *n == what.name) || matches!(&*what.name, "svg" | "defs") {
            return Err(format!("#{id} is a <{}>", what.name));
        }
        if self.using.contains(&id) || self.using.len() > 20 {
            return Err(format!("#{id} repeats itself"));
        }
        self.using.push(id);
        let r = self.node(what, st);
        self.using.pop();
        let mut n = r?;
        if let Some(n) = &mut n {
            forget_ids(n);
        }
        Ok(n.into_iter().collect())
    }

    // -----------------------------------------------------------------------------------------
    // What is used by name.

    /// The attribute `k` of the gradient `e` or of the ones it goes back to, and `e`'s own
    /// chain of references.
    fn gradient_chain(&self, e: &'a Element) -> Result<Vec<&'a Element>, String> {
        let mut chain = vec![e];
        while let Some(href) = chain[chain.len() - 1].attr("href") {
            let id = href.strip_prefix('#').unwrap_or(href);
            let next = *self
                .ids
                .get(id)
                .ok_or_else(|| format!("#{id} is not there"))?;
            if !next.name.ends_with("Gradient") {
                return Err(format!("#{id} is a <{}>", next.name));
            }
            if chain.len() > 20 {
                return Err(format!("#{id} goes back to itself"));
            }
            chain.push(next);
        }
        Ok(chain)
    }

    fn gradient(&self, e: &'a Element) -> Result<Gradient, String> {
        let chain = self.gradient_chain(e)?;
        let get = |k: &str| {
            let of_this_kind = LINEAR.contains(&k) || RADIAL.contains(&k);
            chain
                .iter()
                .filter(|g| !of_this_kind || g.name == e.name)
                .find_map(|g| g.attr(k))
        };
        let of_box = get("gradientUnits").map_or(Ok(true), |v| choice(v, UNITS))?;
        let (w, h) = if of_box {
            (1.0, 1.0)
        } else {
            (self.view.width(), self.view.height())
        };
        let r = ((w * w + h * h) / 2.0).sqrt();
        let at = |k: &str, default: &str, whole: f32| number_of(get(k).unwrap_or(default), whole);
        let run = if e.name == "linearGradient" {
            Run::Linear {
                from: (at("x1", "0", w)?, at("y1", "0", h)?),
                to: (at("x2", "100%", w)?, at("y2", "0", h)?),
            }
        } else {
            let centre = (at("cx", "50%", w)?, at("cy", "50%", h)?);
            let focus = (
                get("fx").map_or(Ok(centre.0), |v| number_of(v, w))?,
                get("fy").map_or(Ok(centre.1), |v| number_of(v, h))?,
            );
            let r = at("r", "50%", r)?;
            if (focus.0 - centre.0).hypot(focus.1 - centre.1) > r.max(0.0) {
                return Err("the focus is outside the circle".into());
            }
            Run::Radial { centre, r, focus }
        };
        let stops: Vec<&Element> = chain
            .iter()
            .map(|g| g.children.iter().filter(|c| c.name == "stop").collect())
            .find(|s: &Vec<&Element>| !s.is_empty())
            .ok_or("no stops")?;
        let mut list: Vec<(f32, u32, f32)> = Vec::new();
        for s in stops {
            let one = || -> Result<_, String> {
                let least = list.last().map_or(0.0, |l| l.0);
                Ok((
                    number_of(s.attr("offset").unwrap_or("0"), 1.0)?.clamp(least, 1.0),
                    s.attr("stop-color").map_or(Ok(0), color)?,
                    number_of(s.attr("stop-opacity").unwrap_or("1"), 1.0)?.clamp(0.0, 1.0),
                ))
            };
            let one = self.in_element(s, one())?;
            list.push(one);
        }
        Ok(Gradient {
            run,
            of_box,
            transform: get("gradientTransform").map_or(Ok(Affine::ID), transform)?,
            ramp: Arc::new(Ramp::new(&list)),
        })
    }

    fn pattern(&mut self, e: &'a Element) -> Result<Pattern, String> {
        let user = |k: &str| e.attr(k).map(|v| choice(v, UNITS)).transpose();
        if user("patternUnits")? != Some(false) || user("patternContentUnits")? == Some(true) {
            return Err("only patternUnits=\"userSpaceOnUse\" is supported".into());
        }
        let num = |k: &str| e.attr(k).map_or(Ok(0.0), number);
        let (x, y, w, h) = (num("x")?, num("y")?, num("width")?, num("height")?);
        if w <= 0.0 || h <= 0.0 {
            return Err("the tile has no size".into());
        }
        let nodes = self.children(e, &Style::initial())?;
        fn plain(n: &Node) -> bool {
            n.clip.is_none()
                && n.filter.is_none()
                && (n.opacity == 1.0 || matches!(n.kind, Kind::Shape(_)))
                && n.children().iter().all(plain)
        }
        if !nodes.iter().all(plain) {
            return Err(
                "a tile holds only shapes, without clip-path, filter or a group's opacity".into(),
            );
        }
        Ok(Pattern {
            tile: Bounds {
                x0: x,
                y0: y,
                x1: x + w,
                y1: y + h,
            },
            transform: e
                .attr("patternTransform")
                .map_or(Ok(Affine::ID), transform)?,
            nodes,
        })
    }

    fn clip(&mut self, e: &'a Element) -> Result<Vec<Node>, String> {
        if e.attr("clipPathUnits")
            .map_or(Ok(false), |v| choice(v, UNITS))?
        {
            return Err("clipPathUnits=\"objectBoundingBox\" is not supported".into());
        }
        let nodes = self.children(e, &Style::initial())?;
        if nodes.iter().any(|n| n.clip.is_some()) {
            return Err("a clip-path in a clipPath is not supported".into());
        }
        Ok(nodes)
    }

    fn blur(&self, e: &'a Element) -> Result<Blur, String> {
        let [g] = e.children.as_slice() else {
            return Err("it must hold one feGaussianBlur".into());
        };
        if g.name != "feGaussianBlur" {
            return Err(format!("<{}> is not supported", g.name));
        }
        if g.attr("in").is_some_and(|v| v != "SourceGraphic") {
            return Err("only in=\"SourceGraphic\" is supported".into());
        }
        let d = numbers(g.attr("stdDeviation").unwrap_or("0"))?;
        let deviation = match d.as_slice() {
            [s] => (*s, *s),
            [x, y] => (*x, *y),
            _ => return Err("stdDeviation takes one or two numbers".into()),
        };
        if deviation.0 < 0.0 || deviation.1 < 0.0 {
            return Err("stdDeviation is negative".into());
        }
        let of_box = e
            .attr("filterUnits")
            .map_or(Ok(true), |v| choice(v, UNITS))?;
        let (w, h) = if of_box {
            (1.0, 1.0)
        } else {
            (self.view.width(), self.view.height())
        };
        let at = |k: &str, default: &str, whole| number_of(e.attr(k).unwrap_or(default), whole);
        let (x, y) = (at("x", "-10%", w)?, at("y", "-10%", h)?);
        let mixing = "color-interpolation-filters";
        Ok(Blur {
            deviation,
            region: Bounds {
                x0: x,
                y0: y,
                x1: x + at("width", "120%", w)?,
                y1: y + at("height", "120%", h)?,
            },
            of_box,
            linear: g
                .attr(mixing)
                .or(e.attr(mixing))
                .map_or(Ok(true), |v| choice(v, MIXING))?,
        })
    }
}

/// A copy's ids are not the drawing's.
fn forget_ids(n: &mut Node) {
    n.id = None;
    if let Kind::Group(c) = &mut n.kind {
        c.iter_mut().for_each(forget_ids);
    }
}

impl Document {
    pub fn parse(src: &str) -> Result<Document, String> {
        let xml = xml::parse(src).map_err(|e| format!("svg {e}"))?;
        if xml.name != "svg" {
            return Err(format!("svg: the root is <{}>", xml.name));
        }
        let view = match numbers(xml.attr("viewBox").ok_or("svg: no viewBox")?)?.as_slice() {
            &[x, y, w, h] if w > 0.0 && h > 0.0 => Bounds {
                x0: x,
                y0: y,
                x1: x + w,
                y1: y + h,
            },
            _ => return Err("svg: viewBox takes four numbers".into()),
        };
        let mut r = Reader {
            src,
            ids: HashMap::new(),
            view,
            using: Vec::new(),
        };
        r.collect_ids(&xml)?;
        let mut d = Document {
            view,
            root: r.node(&xml, &Style::initial())?.ok_or("svg: empty")?,
            gradients: HashMap::new(),
            patterns: HashMap::new(),
            clips: HashMap::new(),
            blurs: HashMap::new(),
        };
        let mut ids: Vec<(&str, &Element)> = r.ids.iter().map(|(&i, &e)| (i, e)).collect();
        ids.sort_unstable_by_key(|(_, e)| e.at);
        for (id, e) in ids {
            let id = id.to_string();
            match e.name.as_str() {
                "linearGradient" | "radialGradient" => {
                    let g = r.gradient(e);
                    d.gradients.insert(id, r.in_element(e, g)?);
                }
                "pattern" => {
                    let p = r.pattern(e);
                    d.patterns.insert(id, r.in_element(e, p)?);
                }
                "clipPath" => {
                    let c = r.clip(e);
                    d.clips.insert(id, r.in_element(e, c)?);
                }
                "filter" => {
                    let b = r.blur(e);
                    d.blurs.insert(id, r.in_element(e, b)?);
                }
                _ => {}
            }
        }
        d.check(&d.root, Affine::ID)?;
        for (id, p) in &d.patterns {
            for n in &p.nodes {
                d.check(n, Affine::ID)?;
                if d.uses_pattern(n) {
                    return Err(format!(
                        "svg: #{id}: a pattern in a pattern is not supported"
                    ));
                }
            }
        }
        Ok(d)
    }

    fn uses_pattern(&self, n: &Node) -> bool {
        let is = |p: &Paint| matches!(p, Paint::Server(id) if self.patterns.contains_key(&**id));
        match &n.kind {
            Kind::Group(c) => c.iter().any(|c| self.uses_pattern(c)),
            Kind::Shape(s) => is(&s.fill) || s.stroke.as_ref().is_some_and(|s| is(&s.paint)),
        }
    }

    /// Whether everything that `n` uses by name is there.
    fn check(&self, n: &Node, m: Affine) -> Result<(), String> {
        let m = m.then(n.transform);
        let missing = |what: &str, id: &str| Err(format!("svg: url(#{id}) names no {what}"));
        if let Some(id) = n.clip.as_deref().filter(|&i| !self.clips.contains_key(i)) {
            return missing("clipPath", id);
        }
        if let Some(id) = n.filter.as_deref() {
            match self.blurs.get(id) {
                None => return missing("filter", id),
                Some(b) if b.deviation.0 != b.deviation.1 && !m.keeps_axes() => {
                    return Err(format!("svg: #{id}: two deviations on something turned"));
                }
                Some(_) => {}
            }
        }
        match &n.kind {
            Kind::Group(c) => c.iter().try_for_each(|c| self.check(c, m)),
            Kind::Shape(s) => {
                let stroke = s.stroke.as_ref().map(|s| &s.paint);
                for p in [Some(&s.fill), stroke].into_iter().flatten() {
                    if let Paint::Server(id) = p {
                        if !self.gradients.contains_key(&**id) && !self.patterns.contains_key(&**id)
                        {
                            return missing("gradient or pattern", id);
                        }
                    }
                }
                Ok(())
            }
        }
    }
}
