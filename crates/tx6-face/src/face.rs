//! The unit's face: the drawing with its moving and shining parts as they are.
//!
//! What never changes is drawn once for a size. Each part that changes has a cell: the pixels
//! that it can reach. When a part changes, its cell starts again from what lies under it, and
//! the parts that reach into the cell are drawn on it in the drawing's order, so a frame costs
//! what has changed.

use std::sync::{Mutex, OnceLock};

use crate::document::{Document, Kind, Mark, Node, Paint, Run, Shape};
use crate::geom::{Affine, Area, Bounds, P};
use crate::light::{self, Grid, COLUMNS, ROWS, SHINE};
use crate::path::{flatten, rect_path, Geom, Rings};
use crate::picture::{paint, size, Picture};
use crate::raster::{draw, draw_one, share, Cover, Op, Soft};
use crate::scene::{Change, Extent, Scene};
use crate::surface::{from_bytes, to_bytes, Surface};
use crate::Finish;

pub const TRACKS: usize = 6;
/// Knobs above each fader, the topmost first.
pub const KNOB_ROWS: usize = 3;
/// Dots above each fader, the topmost first.
pub const DOTS: usize = 5;

/// The buttons in the order of the machine's: six of the tracks, then these.
pub const ENCODER: usize = 6;
pub const FX_1: usize = 7;
pub const FX_2: usize = 8;
pub const SHIFT: usize = 9;
pub const AUX: usize = 10;
pub const CUE: usize = 11;
pub const BUTTONS: usize = 12;

/// The encoder's counts in one turn.
pub const COUNTS: i32 = 1024;

/// How the unit is at a moment.
#[derive(Clone, Debug, PartialEq)]
pub struct Look {
    /// `[row][track]`, 0 to 255: from the lower left over straight up to the lower right.
    pub knob: [[u8; TRACKS]; KNOB_ROWS],
    /// 0 is the lowest.
    pub fader: [u8; TRACKS],
    /// Which buttons are held.
    pub held: [bool; BUTTONS],
    /// Where the encoder stands, in counts, clockwise.
    pub encoder: i32,
    /// The dots above the faders, `[track][row]`: red and green as the LED drivers get them.
    pub row: [[[u8; 2]; DOTS]; TRACKS],
    /// The dots above the track buttons: red, green, blue.
    pub track: [[u8; 3]; TRACKS],
    /// The light at the power switch: red, green, blue.
    pub side: [u8; 3],
    /// The display, `[y][x]`; what is not 0 is lit.
    pub pixel: [[u8; COLUMNS]; ROWS],
    pub display_on: bool,
    pub contrast: u8,
    /// Whether the adapter is in the main output.
    pub adapter: bool,
    /// Whether the power switch is up.
    pub power: bool,
}

impl Default for Look {
    /// The unit lying there, switched off: knobs in the middle, faders down.
    fn default() -> Look {
        Look {
            knob: [[128; TRACKS]; KNOB_ROWS],
            fader: [0; TRACKS],
            held: [false; BUTTONS],
            encoder: 0,
            row: [[[0; 2]; DOTS]; TRACKS],
            track: [[0; 3]; TRACKS],
            side: [0; 3],
            pixel: [[0; COLUMNS]; ROWS],
            display_on: false,
            contrast: 136,
            adapter: true,
            power: false,
        }
    }
}

/// What can be worked on the unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Control {
    Knob {
        row: usize,
        track: usize,
    },
    Fader(usize),
    /// One of the buttons but for the encoder: 0 to 5 of the tracks, or [`FX_1`] and so on.
    Button(usize),
    /// It turns, and is a button too.
    Encoder,
    /// The power switch.
    Power,
    /// The adapter in the main output, whether it is there or not.
    Main,
}

/// A part that is drawn as the unit is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Knob { row: usize, track: usize },
    Fader(usize),
    Button(usize),
    Encoder,
    Dot { track: usize, row: usize },
    TrackDot(usize),
    Display,
    Main,
    Power,
}

impl Part {
    /// Whether it looks the same in both.
    fn same(self, a: &Look, b: &Look) -> bool {
        match self {
            Part::Knob { row, track } => a.knob[row][track] == b.knob[row][track],
            Part::Fader(t) => a.fader[t] == b.fader[t],
            Part::Button(i) => a.held[i] == b.held[i],
            Part::Encoder => a.encoder == b.encoder && a.held[ENCODER] == b.held[ENCODER],
            Part::Dot { track, row } => a.row[track][row] == b.row[track][row],
            Part::TrackDot(t) => a.track[t] == b.track[t],
            Part::Display => {
                a.display_on == b.display_on
                    && (!a.display_on || a.contrast == b.contrast && a.pixel == b.pixel)
            }
            Part::Main => a.adapter == b.adapter,
            Part::Power => a.power == b.power && a.side == b.side,
        }
    }
}

/// Every part that the drawing must have, by the id of what is drawn anew.
fn parts() -> Vec<(String, Part)> {
    let mut all = Vec::new();
    for track in 0..TRACKS {
        let t = track + 1;
        for row in 0..KNOB_ROWS {
            all.push((
                format!("knob-{}-{t}-turn", row + 1),
                Part::Knob { row, track },
            ));
        }
        for row in 0..DOTS {
            all.push((format!("dot-{t}-{}", row + 1), Part::Dot { track, row }));
        }
        all.push((format!("fader-{t}-cap"), Part::Fader(track)));
        all.push((format!("track-dot-{t}"), Part::TrackDot(track)));
        all.push((format!("track-{t}"), Part::Button(track)));
    }
    for (id, i) in BUTTON_IDS {
        all.push((id.to_string(), Part::Button(i)));
    }
    all.push(("encoder-turn".into(), Part::Encoder));
    all.push(("display-pixels".into(), Part::Display));
    all.push(("main".into(), Part::Main));
    all.push(("power".into(), Part::Power));
    all
}

const BUTTON_IDS: [(&str, usize); 5] = [
    ("fx-1", FX_1),
    ("fx-2", FX_2),
    ("shift", SHIFT),
    ("aux", AUX),
    ("cue", CUE),
];

/// A part with its place in the drawing.
struct Live {
    part: Part,
    /// The way to its node: which child of which.
    path: Vec<usize>,
    /// From its node's parent's units to the drawing's.
    parent: Affine,
    /// What it turns, shrinks or shines round, in the node's own units.
    centre: P,
    /// The radius of a light, in the node's units.
    radius: f32,
    /// A fader's or a switch's way from where it is drawn, in the node's units.
    travel: f32,
    /// How a button's cap and its shadows are drawn when it is held, or a switch's when it is
    /// the other way.
    cap: Change,
    shadows: Vec<Change>,
    /// The hole of a fader's slot, in its node's parent's units, if a part of the fader is in it.
    hole: Option<Bounds>,
    /// All it can reach, in the drawing's units.
    reach: Bounds,
}

/// Where a control is hit, in the drawing's units.
struct Place {
    control: Control,
    bounds: Bounds,
    round: bool,
}

/// The unit's face in one finish.
pub struct Face {
    doc: Document,
    live: Vec<Live>,
    places: Vec<Place>,
    sized: Option<Sized>,
}

/// What a part's cell is made of, at one size.
struct Cell {
    area: Area,
    /// The first of the drawing's operations that is not under the parts here.
    first: usize,
    /// The operations from there on that reach into the cell.
    rest: Vec<usize>,
    /// What lies under them, if that is not simply the still picture.
    under: Option<OnceLock<Surface<4>>>,
}

/// The face at one size.
struct Sized {
    m: Affine,
    ops: Vec<Op>,
    still: Picture,
    cells: Vec<Cell>,
    grid: Grid,
    /// The parts that have two looks only, each made once.
    flat: Vec<[OnceLock<Op>; 2]>,
    /// The holes of the faders' slots in pixels.
    holes: Vec<Option<Rings>>,
    look: Look,
    picture: Picture,
    changed: Vec<Area>,
}

/// The node at `path` in `n`, and the map from its parent's units to those of `n`'s parent.
fn follow<'a>(mut n: &'a Node, path: &[usize]) -> (&'a Node, Affine) {
    let mut m = Affine::ID;
    for &i in path {
        m = m.then(n.transform);
        n = &n.children()[i];
    }
    (n, m)
}

/// The way to the node with this id. A group round it that is drawn as one is an error: what is
/// in it could not be drawn alone.
fn find(n: &Node, id: &str) -> Option<Result<Vec<usize>, String>> {
    if n.id.as_deref() == Some(id) {
        return Some(Ok(Vec::new()));
    }
    n.children().iter().enumerate().find_map(|(i, c)| {
        let mut path = match find(c, id)? {
            Ok(p) => p,
            e => return Some(e),
        };
        if n.has_effects() {
            let name = n.id.as_deref().unwrap_or("a group");
            return Some(Err(format!(
                "the drawing: {id} moves, but {name} round it has an opacity, a clip or a filter"
            )));
        }
        path.insert(0, i);
        Some(Ok(path))
    })
}

fn node_mut<'a>(mut n: &'a mut Node, path: &[usize]) -> &'a mut Node {
    for &i in path {
        n = &mut n.children_mut()[i];
    }
    n
}

/// Mark the cap of a button and the soft shapes beside it: its shadows, of which there are
/// `shadows` so far.
fn mark_button(doc: &Document, n: &mut Node, cap: &str, shadows: &mut usize) {
    if n.id.as_deref() == Some(cap) {
        n.mark = Mark::Cap;
    } else if soft(doc, n) {
        n.mark = Mark::Shadow(*shadows);
        *shadows += 1;
    } else {
        for c in n.children_mut() {
            mark_button(doc, c, cap, shadows);
        }
    }
}

/// The nodes in `n` that are marked as part of a button, each with the map from its units to
/// those of what is in `n`.
fn marked<'a>(n: &'a Node, m: Affine, out: &mut Vec<(&'a Node, Affine)>) {
    for c in n.children() {
        let m = m.then(c.transform);
        if c.mark == Mark::None {
            marked(c, m, out);
        } else {
            out.push((c, m));
        }
    }
}

/// Whether `n` is a shadow or a shine: something that is blurred, or fades out from its middle.
fn soft(doc: &Document, n: &Node) -> bool {
    let fades = |s: &Shape| match &s.fill {
        Paint::Server(id) if s.stroke.is_none() => doc
            .gradients
            .get(&**id)
            .is_some_and(|g| matches!(g.run, Run::Radial { .. }) && g.ramp.last()[3] < 0.01),
        _ => false,
    };
    n.filter.is_some() || matches!(&n.kind, Kind::Shape(s) if fades(s))
}

/// `n` without what is soft, and without the node with the id `but`, for its outline.
fn hard(doc: &Document, n: &Node, but: &str) -> Option<Node> {
    if soft(doc, n) || n.id.as_deref() == Some(but) {
        return None;
    }
    let mut n = n.clone();
    if let Kind::Group(c) = &mut n.kind {
        *c = c.iter().filter_map(|n| hard(doc, n, but)).collect();
    }
    Some(n)
}

/// The box round what is hard in `n` but for the node with the id `but`, in the units of `n`.
fn outline(doc: &Document, n: &Node, but: &str) -> Bounds {
    hard(doc, n, but).map_or(Bounds::NONE, |n| Extent::new(doc).outline(&n))
}

/// The middle of something round with this box: where its units start, if that is about there.
/// The ridges round a knob do not make its box even.
fn middle(b: Bounds) -> P {
    let c = b.centre();
    if c.0.hypot(c.1) < 0.05 * b.width() {
        (0.0, 0.0)
    } else {
        c
    }
}

/// Every shape in `n` that is hard, with its box in the units that `m` maps those of `n` to.
fn shapes(doc: &Document, n: &Node, m: Affine, to: &mut impl FnMut(Bounds)) {
    if soft(doc, n) {
        return;
    }
    if let Kind::Shape(_) = n.kind {
        to(Extent::new(doc).outline_by(n, &m));
    }
    for c in n.children() {
        shapes(doc, c, m.then(c.transform), to);
    }
}

/// Mark the shapes in `n` whose numbers, in the order that [`shapes`] has them, are in `sunk`.
fn mark_sunk(doc: &Document, n: &mut Node, next: &mut usize, sunk: &[usize]) {
    if soft(doc, n) {
        return;
    }
    if let Kind::Shape(_) = n.kind {
        if sunk.contains(next) {
            n.mark = Mark::Sunk;
        }
        *next += 1;
    }
    for c in n.children_mut() {
        mark_sunk(doc, c, next, sunk);
    }
}

/// Find what of the fader whose cap is at `path` is down in its slot: what would look out of the
/// slot's upper end with the cap there. It is marked, and the slot's hole comes back in the
/// units round the cap: as wide as that, and as long as the slot.
fn sink(doc: &mut Document, path: &[usize], id: &str) -> Option<Bounds> {
    let (group, _) = follow(&doc.root, &path[..path.len() - 1]);
    let slot = outline(doc, group, id);
    if slot.is_none() {
        return None;
    }
    let mut boxes = Vec::new();
    let mut cap = follow(&doc.root, path).0.clone();
    shapes(doc, &cap, cap.transform, &mut |b| boxes.push(b));
    // the cap is drawn in the lower round end, and has the upper one round it at the top
    let end = slot.y1 - slot.width();
    let sunk: Vec<usize> = (0..boxes.len()).filter(|&i| boxes[i].y0 < end).collect();
    let all = sunk.iter().fold(Bounds::NONE, |a, &i| a.union(boxes[i]));
    if all.is_none() {
        return None;
    }
    mark_sunk(doc, &mut cap, &mut 0, &sunk);
    *node_mut(&mut doc.root, path) = cap;
    // the ends of the hole are round the same points as those of the slot
    let edge = (slot.width() - all.width()) / 2.0;
    Some(Bounds {
        y0: slot.y0 + edge,
        y1: slot.y1 - edge,
        ..all
    })
}

/// The glass of the display when nothing in it is lit.
const GLASS: u32 = 0x0009_0a0e;

/// Make the drawing's display one that can show something: the screen that the drawing itself
/// shows goes, and the glass gets dark.
fn clear_display(doc: &mut Document) -> Result<(), String> {
    if let Some(path) = find(&doc.root, "home") {
        node_mut(&mut doc.root, &path?).kind = Kind::Group(Vec::new());
    }
    if let Some(path) = find(&doc.root, "glass") {
        if let Kind::Shape(s) = &mut node_mut(&mut doc.root, &path?).kind {
            s.fill = Paint::Color(GLASS);
        }
    }
    Ok(())
}

/// The outline of the display's glass in the units that `m` maps the drawing's to. As on the
/// unit, its frame covers the outermost pixels.
fn glass(doc: &Document, m: &Affine) -> Rings {
    let mut rings = Rings::default();
    if let Some(Ok(path)) = find(&doc.root, "glass") {
        let (n, to) = follow(&doc.root, &path);
        if let Kind::Shape(s) = &n.kind {
            let m = m.then(to).then(n.transform);
            for (points, _) in flatten(&s.geom, 0.05 / m.scale_of() as f32) {
                rings.add(points, &m);
            }
        }
    }
    rings
}

/// A knob's degrees from straight up: 300 in all.
fn knob_angle(value: u8) -> f64 {
    f64::from(value) / 255.0 * 300.0 - 150.0
}

impl Face {
    /// The unit in a finish.
    ///
    /// # Panics
    /// Never with the drawings that are built in: the tests read both.
    pub fn new(finish: Finish) -> Face {
        match Face::from_svg(finish.svg()) {
            Ok(f) => f,
            Err(e) => panic!("the {} drawing: {e}", finish.name()),
        }
    }

    /// The face that `svg` draws; it needs a node for each part by its id.
    pub fn from_svg(svg: &str) -> Result<Face, String> {
        let mut doc = Document::parse(svg)?;
        clear_display(&mut doc)?;
        let mut live = Vec::new();
        for (id, part) in parts() {
            let path = find(&doc.root, &id).ok_or_else(|| format!("the drawing has no {id}"))??;
            if let Part::Button(_) | Part::Power = part {
                let cap = match part {
                    Part::Power => "power-slide".into(),
                    _ => format!("{id}-cap"),
                };
                let mut button = follow(&doc.root, &path).0.clone();
                if find(&button, &cap).is_none() {
                    return Err(format!("the drawing has no {cap} in {id}"));
                }
                mark_button(&doc, &mut button, &cap, &mut 0);
                *node_mut(&mut doc.root, &path) = button;
            }
            if let Part::Encoder = part {
                // its smooth cap, if it is apart
                let cap = find(node_mut(&mut doc.root, &path), "encoder-cap").transpose()?;
                if let Some(cap) = cap {
                    node_mut(node_mut(&mut doc.root, &path), &cap).mark = Mark::Cap;
                }
            }
            live.push((path, part));
        }
        // in the drawing's order, which is that of the paths
        live.sort_by(|a, b| a.0.cmp(&b.0));
        for pair in live.windows(2) {
            if pair[1].0.starts_with(&pair[0].0) {
                return Err(format!(
                    "the drawing: {:?} lies in {:?}",
                    pair[1].1, pair[0].1
                ));
            }
        }
        for (i, (path, _)) in live.iter().enumerate() {
            node_mut(&mut doc.root, path).mark = Mark::Live(i);
        }
        let live = live
            .into_iter()
            .map(|(path, part)| {
                let hole = match part {
                    Part::Fader(t) => sink(&mut doc, &path, &format!("fader-{}-cap", t + 1)),
                    _ => None,
                };
                measure(&doc, path, part, hole)
            })
            .collect::<Result<Vec<Live>, String>>()?;
        let places = places(&doc, &live)?;
        Ok(Face {
            doc,
            live,
            places,
            sized: None,
        })
    }

    /// The part of the plane that is drawn, in the drawing's units.
    pub fn view(&self) -> Bounds {
        self.doc.view
    }

    /// How high the picture is at a width, in pixels.
    pub fn height(&self, width: u32) -> u32 {
        size(&self.doc, width).1
    }

    /// The point of the drawing at a point of a picture `width` pixels wide.
    pub fn point(&self, width: u32, x: f32, y: f32) -> P {
        let k = self.doc.view.width() / width.max(1) as f32;
        (self.doc.view.x0 + x * k, self.doc.view.y0 + y * k)
    }

    /// The unit as it is in `look`, `width` pixels wide.
    pub fn render(&mut self, width: u32, look: &Look) -> &Picture {
        let width = width.max(1);
        let known = self.sized.take().filter(|s| s.picture.width == width);
        let new = known.is_none();
        let mut s = known.unwrap_or_else(|| self.at_size(width, look));
        let stale: Vec<usize> = (0..self.live.len())
            .filter(|&i| new || !self.live[i].part.same(&s.look, look))
            .filter(|&i| !s.cells[i].area.is_empty())
            .collect();
        s.look.clone_from(look);
        let drawn: Vec<Mutex<Vec<[u8; 4]>>> = stale.iter().map(|_| Mutex::default()).collect();
        let one = |i: usize| {
            let pixels = self.cell(&s, stale[i]);
            if let Ok(mut to) = drawn[i].lock() {
                *to = pixels;
            }
        };
        if stale.len() > 8 {
            share(stale.len(), one);
        } else {
            (0..stale.len()).for_each(one);
        }
        s.changed.clear();
        for (&i, pixels) in stale.iter().zip(drawn) {
            let area = s.cells[i].area;
            s.picture
                .put(area, &pixels.into_inner().unwrap_or_default());
            s.changed.push(area);
        }
        if new {
            s.changed = vec![s.picture.area()];
        }
        &self.sized.insert(s).picture
    }

    /// Where the last picture differs from the one before it: all of it at a new size.
    pub fn changed(&self) -> &[Area] {
        self.sized.as_ref().map_or(&[], |s| &s.changed)
    }

    /// What can be worked at a point, in the drawing's units.
    pub fn hit(&self, x: f32, y: f32) -> Option<Control> {
        self.places
            .iter()
            .find(|p| p.holds(x, y))
            .map(|p| p.control)
    }

    /// Where a control is, in the drawing's units.
    pub fn place(&self, c: Control) -> Option<Bounds> {
        self.places
            .iter()
            .find(|p| p.control == c)
            .map(|p| p.bounds)
    }

    /// The value of a fader whose cap is at `y`, in the drawing's units.
    pub fn fader_at(&self, track: usize, y: f32) -> u8 {
        self.fader_way(track, y).round().clamp(0.0, 255.0) as u8
    }

    /// The same between two values, and beyond the ends of its way.
    pub fn fader_way(&self, track: usize, y: f32) -> f32 {
        let of = |l: &&Live| l.part == Part::Fader(track);
        let Some(l) = self.live.iter().find(of) else {
            return 0.0;
        };
        let (n, _) = follow(&self.doc.root, &l.path);
        let m = l.parent.then(n.transform);
        let low = m.apply(l.centre).1;
        let high = m.apply((l.centre.0, l.centre.1 + l.travel)).1;
        (y - low) / (high - low) * 255.0
    }

    fn at_size(&self, width: u32, look: &Look) -> Sized {
        let (w, h, m) = size(&self.doc, width);
        let mut ops = Vec::new();
        let view = Area::new(0, 0, w as i32, h as i32);
        Scene::new(&self.doc).add(&self.doc.root, &m, view, &mut ops);
        let still = paint(&ops, w, h);
        let areas: Vec<Area> = self
            .live
            .iter()
            .map(|l| l.reach.mapped(&m).area().grow(1, 1).meet(&view))
            .collect();
        let cells = areas
            .iter()
            .map(|area| {
                let here = |op: &Op| match op {
                    Op::Live(i) => areas[*i].touches(area),
                    op => op.area().touches(area),
                };
                let live = |op: &Op| matches!(op, Op::Live(_));
                let first = ops.iter().position(|op| live(op) && here(op));
                let first = first.unwrap_or(ops.len());
                let rest: Vec<usize> = (first..ops.len()).filter(|&i| here(&ops[i])).collect();
                Cell {
                    area: *area,
                    first,
                    under: rest.iter().any(|&i| !live(&ops[i])).then(OnceLock::new),
                    rest,
                }
            })
            .collect();
        let pixels = self.live.iter().find(|l| l.part == Part::Display);
        let pixels = pixels.map_or(Bounds::NONE, |l| {
            let (n, _) = follow(&self.doc.root, &l.path);
            let m = l.parent.then(n.transform);
            Extent::new(&self.doc).outline(n).mapped(&m)
        });
        let holes = self.live.iter().map(|l| {
            let b = l.hole?;
            let m = m.then(l.parent);
            let r = b.width() / 2.0;
            let mut rings = Rings::default();
            let hole = Geom::Path(rect_path(b.x0, b.y0, b.width(), b.height(), r, r));
            for (points, _) in flatten(&hole, 0.06 / m.scale_of() as f32) {
                rings.add(points, &m);
            }
            Some(rings)
        });
        Sized {
            flat: self.live.iter().map(|_| Default::default()).collect(),
            holes: holes.collect(),
            grid: Grid::new(pixels, &glass(&self.doc, &m), &m),
            picture: still.clone(),
            still,
            m,
            ops,
            cells,
            look: look.clone(),
            changed: Vec::new(),
        }
    }

    /// The pixels of the cell of part `i`.
    fn cell(&self, s: &Sized, i: usize) -> Vec<[u8; 4]> {
        let cell = &s.cells[i];
        let mut cover = Cover::default();
        let mut to = match &cell.under {
            None => {
                let mut to = Surface::<4>::new(cell.area);
                from_bytes(&s.still.copy(cell.area), &mut to.px);
                to
            }
            Some(under) => under
                .get_or_init(|| {
                    let mut to = Surface::<4>::new(cell.area);
                    draw(&s.ops[..cell.first], &mut to, &mut Cover::default());
                    to
                })
                .clone(),
        };
        for &op in &cell.rest {
            match &s.ops[op] {
                Op::Live(j) => {
                    let state = match self.live[*j].part {
                        Part::Button(b) => Some(s.look.held[b]),
                        Part::Power => Some(s.look.power),
                        Part::Main => Some(s.look.adapter),
                        _ => None,
                    };
                    if let Some(state) = state {
                        let made = s.flat[*j][usize::from(state)].get_or_init(|| {
                            let area = s.cells[*j].area;
                            let mut apart = Surface::<4>::new(area);
                            draw(
                                &self.live_ops(s, *j, area),
                                &mut apart,
                                &mut Cover::default(),
                            );
                            Op::Stamp {
                                area,
                                soft: Soft::All(apart),
                            }
                        });
                        draw_one(made, &mut to, &mut cover);
                    } else {
                        let ops = self.live_ops(s, *j, cell.area);
                        draw(&ops, &mut to, &mut cover);
                    }
                    if let Some(glow) = self.glow(s, *j, cell.area) {
                        draw_one(&glow, &mut to, &mut cover);
                    }
                }
                op => draw_one(op, &mut to, &mut cover),
            }
        }
        let mut out = vec![[0u8; 4]; to.px.len()];
        let rows = out.chunks_exact_mut(cell.area.width());
        for (y, row) in (cell.area.y0..).zip(rows) {
            to_bytes(to.row(y, cell.area.x0, cell.area.x1), cell.area.x0, y, row);
        }
        out
    }

    /// What part `i` shines now.
    fn glow(&self, s: &Sized, i: usize, view: Area) -> Option<Op> {
        let l = &self.live[i];
        let (glow, seen) = match l.part {
            Part::Dot { track, row } => (light::row_glow(s.look.row[track][row]), true),
            Part::TrackDot(t) => (light::track_glow(s.look.track[t]), true),
            Part::Power => (light::side_glow(s.look.side), false),
            _ => return None,
        };
        let (n, _) = follow(&self.doc.root, &l.path);
        let m = s.m.then(l.parent).then(n.transform);
        let centre = m.apply(l.centre);
        let mut open = view;
        if !seen {
            // it is in the side: from above only what it throws outwards is seen
            open.x1 = open.x1.min(centre.0 as i32);
        }
        light::dot(centre, l.radius * m.scale_of() as f32, glow?, open, seen)
    }

    /// Part `i` as it is now, but for what it shines.
    fn live_ops(&self, s: &Sized, i: usize, view: Area) -> Vec<Op> {
        let l = &self.live[i];
        let look = &s.look;
        let (n, _) = follow(&self.doc.root, &l.path);
        let m = s.m.then(l.parent);
        let mut scene = Scene::new(&self.doc);
        let mut change = Change::NONE;
        let turned =
            |deg: f64| Affine::about(Affine::rotate(deg), l.centre.0.into(), l.centre.1.into());
        let mut out = Vec::new();
        match l.part {
            Part::Knob { row, track } => {
                change = Change::moved(turned(knob_angle(look.knob[row][track])));
            }
            Part::Fader(t) => {
                let up = l.travel * f32::from(look.fader[t]) / 255.0;
                change = Change::moved(Affine::translate(0.0, up.into()));
                scene.slot = s.holes[i].clone().map(|hole| vec![hole]);
            }
            Part::Button(b) => {
                if look.held[b] {
                    scene.cap = l.cap;
                    scene.shadows = &l.shadows;
                }
            }
            Part::Encoder => {
                let counts = look.encoder.rem_euclid(COUNTS);
                let angle = f64::from(counts) * 360.0 / f64::from(COUNTS);
                let turn = turned(angle);
                // the light does not turn with the ridges; the smooth cap looks the same from
                // all sides
                let to = m.then(n.transform);
                let unturn = turned(-angle);
                scene.light = to.inverse().map(|back| to.then(unturn).then(back));
                let mut pieces = Vec::new();
                marked(n, Affine::ID, &mut pieces);
                if let Some((back, m)) = pieces.first().and_then(|(_, m)| Some((m.inverse()?, *m)))
                {
                    scene.cap = Change::moved(back.then(unturn).then(m));
                }
                change = if look.held[ENCODER] {
                    Change {
                        moved: l.cap.moved.then(turn),
                        ..l.cap
                    }
                } else {
                    Change::moved(turn)
                };
            }
            Part::Dot { .. } | Part::TrackDot(_) => {}
            Part::Display => {
                if look.display_on {
                    scene.add_changed(n, &m, view, change, &mut out);
                    s.grid.draw(&look.pixel, look.contrast, &mut out);
                    return out;
                }
            }
            Part::Main => {
                if !look.adapter {
                    return out;
                }
            }
            Part::Power => {
                if !look.power {
                    scene.cap = l.cap;
                    scene.shadows = &l.shadows;
                }
            }
        }
        scene.add_changed(n, &m, view, change, &mut out);
        out
    }
}

/// `n` about `centre` smaller by `size` and darker by `light`: pressed.
fn pressed(centre: P, size: f32, light: f32) -> Change {
    let smaller = Affine::scale(size.into(), size.into());
    Change {
        light,
        ..Change::moved(Affine::about(smaller, centre.0.into(), centre.1.into()))
    }
}

/// The change that moves what is in a node by `v` in the units that `m` maps its own to.
fn moved_by(m: &Affine, v: P, fade: f32) -> Change {
    let by = Affine::translate(v.0.into(), v.1.into());
    let moved = m
        .inverse()
        .map_or(Affine::ID, |back| back.then(by).then(*m));
    Change {
        fade,
        ..Change::moved(moved)
    }
}

/// The light at the power switch: its radius and how far it is above the switch.
const SIDE_LIGHT: (f32, f32) = (13.0, 44.0);

/// Where a part's node is and how far it can go.
fn measure(
    doc: &Document,
    path: Vec<usize>,
    part: Part,
    hole: Option<Bounds>,
) -> Result<Live, String> {
    let (n, parent) = follow(&doc.root, &path);
    let extent = Extent::new(doc);
    let own_box = outline(doc, n, "");
    if own_box.is_none() {
        return Err(format!("the drawing: {part:?} is empty"));
    }
    let centre = match part {
        // of the knob, not of what turns: that may be its mark alone
        Part::Knob { .. } => {
            let (knob, _) = follow(&doc.root, &path[..path.len() - 1]);
            let back = n.transform.inverse().unwrap_or(Affine::ID);
            back.apply(middle(outline(doc, knob, "")))
        }
        Part::Encoder => middle(own_box),
        Part::Fader(t) => {
            // what the lower round end of its slot is round: there the cap is drawn
            let (group, _) = follow(&doc.root, &path[..path.len() - 1]);
            let slot = outline(doc, group, &format!("fader-{}-cap", t + 1));
            let back = n.transform.inverse().unwrap_or(Affine::ID);
            if slot.is_none() {
                own_box.centre()
            } else {
                back.apply((slot.centre().0, slot.y1 - slot.width() / 2.0))
            }
        }
        _ => own_box.centre(),
    };
    let way = |n: &Node, group: &Node| {
        n.data("data-travel")
            .or(group.data("data-travel"))
            .ok_or_else(|| format!("the drawing: {part:?} has no data-travel"))
    };
    let whole = extent.whole(n);
    let shifted = |b: Bounds, dy: f32| Bounds {
        y0: b.y0 + dy,
        y1: b.y1 + dy,
        ..b
    };
    let round = |at: P, r: f32| {
        let mut b = Bounds::NONE;
        b.add(at, r);
        b
    };
    let mut l = Live {
        part,
        centre,
        radius: own_box.width() / 2.0,
        travel: 0.0,
        cap: Change::NONE,
        shadows: Vec::new(),
        hole,
        reach: whole,
        path: Vec::new(),
        parent,
    };
    let mut pieces = Vec::new();
    marked(n, Affine::ID, &mut pieces);
    let cap = pieces.iter().find(|(n, _)| n.mark == Mark::Cap);
    match part {
        Part::Knob { .. } => l.reach = round(centre, extent.radius(n, centre)),
        Part::Encoder => {
            l.reach = round(centre, extent.radius(n, centre));
            l.cap = pressed(centre, 0.975, 0.93);
        }
        Part::Fader(_) => {
            let (group, _) = follow(&doc.root, &path[..path.len() - 1]);
            l.travel = way(n, group)?;
            l.reach = whole.union(shifted(whole, l.travel));
        }
        Part::Button(AUX | CUE) => {
            // they are in the edge, pressed from below: they go in
            let (cap, m) = cap.ok_or_else(|| format!("the drawing: {part:?} has no cap"))?;
            let in_by = -0.3 * outline(doc, cap, "").mapped(m).height();
            l.cap = moved_by(m, (0.0, in_by), 1.0);
            l.shadows = pieces
                .iter()
                .filter(|(n, _)| n.mark != Mark::Cap)
                .map(|(_, m)| moved_by(m, (0.0, in_by), 1.0))
                .collect();
            l.reach = whole.union(shifted(whole, in_by));
        }
        Part::Button(_) => {
            let (cap, m) = cap.ok_or_else(|| format!("the drawing: {part:?} has no cap"))?;
            let own = outline(doc, cap, "");
            // a small button loses about as much as a large one
            let least = own.width().min(own.height());
            l.cap = pressed(own.centre(), (1.0 - 4.0 / least).clamp(0.94, 0.985), 0.9);
            let to = own.mapped(m).centre();
            for (shadow, m) in pieces.iter().filter(|(n, _)| n.mark != Mark::Cap) {
                // half as far from under the cap
                let from = extent.outline(shadow).mapped(m).centre();
                let by = (0.5 * (to.0 - from.0), 0.5 * (to.1 - from.1));
                l.shadows.push(moved_by(m, by, 0.85));
            }
        }
        Part::Dot { .. } | Part::TrackDot(_) => {
            l.reach = whole.union(round(centre, l.radius * SHINE));
        }
        Part::Power => {
            let (cap, m) = cap.ok_or("the drawing: the power switch has no slide")?;
            l.travel = way(cap, n)?;
            l.cap = moved_by(m, (0.0, l.travel), 1.0);
            let shadows = pieces.iter().filter(|(n, _)| n.mark != Mark::Cap);
            l.shadows = shadows
                .map(|(_, m)| moved_by(m, (0.0, l.travel), 1.0))
                .collect();
            l.radius = SIDE_LIGHT.0;
            l.centre = (own_box.x1, own_box.y0 - SIDE_LIGHT.1);
            l.reach = whole
                .union(shifted(whole, l.travel))
                .union(round(l.centre, l.radius * SHINE));
        }
        Part::Display | Part::Main => {}
    }
    l.reach = l.reach.mapped(&parent.then(n.transform));
    l.path = path;
    Ok(l)
}

impl Place {
    fn holds(&self, x: f32, y: f32) -> bool {
        if !self.round {
            return self.bounds.holds(x, y);
        }
        let c = self.bounds.centre();
        let r = (self.bounds.width() / 2.0, self.bounds.height() / 2.0);
        ((x - c.0) / r.0).hypot((y - c.1) / r.1) <= 1.0
    }
}

/// Where each control is hit: a little more than what is seen of it, the smaller ones first.
fn places(doc: &Document, live: &[Live]) -> Result<Vec<Place>, String> {
    let of = |id: &str, but: &str| -> Result<Bounds, String> {
        let path = find(&doc.root, id).ok_or_else(|| format!("the drawing has no {id}"))??;
        let (n, m) = follow(&doc.root, &path);
        Ok(outline(doc, n, but).mapped(&m.then(n.transform)))
    };
    let mut out = Vec::new();
    let mut add = |control, bounds: Bounds, round| {
        out.push(Place {
            control,
            bounds,
            round,
        });
    };
    for l in live {
        let id = |id: String| of(&id, "");
        match l.part {
            Part::Knob { row, track } => {
                let b = id(format!("knob-{}-{}", row + 1, track + 1))?;
                add(Control::Knob { row, track }, b.grow(18.0), true);
            }
            Part::Button(i) => {
                let name = match BUTTON_IDS.iter().find(|(_, b)| *b == i) {
                    Some((name, _)) => (*name).to_string(),
                    None => format!("track-{}", i + 1),
                };
                let b = id(format!("{name}-cap"))?;
                let round = i == FX_1 || i == FX_2;
                add(
                    Control::Button(i),
                    b.grow(if round { 4.0 } else { 10.0 }),
                    round,
                );
            }
            Part::Fader(t) => {
                // the slot stays where it is, with room for the cap at both ends
                let b = of(
                    &format!("fader-{0}", t + 1),
                    &format!("fader-{}-cap", t + 1),
                )?;
                add(Control::Fader(t), b.grow(14.0), false);
            }
            Part::Encoder => add(
                Control::Encoder,
                id("encoder-turn".into())?.grow(14.0),
                true,
            ),
            Part::Power => add(Control::Power, id("power".into())?.grow(16.0), false),
            Part::Main => add(Control::Main, id("main".into())?.grow(6.0), false),
            Part::Dot { .. } | Part::TrackDot(_) | Part::Display => {}
        }
    }
    let size = |p: &Place| p.bounds.width() * p.bounds.height();
    out.sort_by(|a, b| size(a).total_cmp(&size(b)));
    Ok(out)
}
