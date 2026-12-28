//! The device face: our own drawing of the unit (`assets/op-xy.svg`, `assets/op-1-field.svg`;
//! `docs/frontend.md` for their provenance), drawn by [`crate::svg`] at whatever size the window gives it, with the
//! live parts on top: each key's LED and held look, the encoders' LEDs, the volume
//! knob's position, the host-key legend. Drawn and hit-tested here, independent of the window library.
//!
//! The drawing's units are its `viewBox` (1000 × 364); the window places it at `k` pixels per
//! unit ([`size_at`]). Everything that does not change (the body, the tiles, the grille, the
//! glass) is rasterised once per size into a cached layer; each key, knob and the volume knob is
//! a cell of its own, rasterised once per look (LED colour, held, legend, volume) over that layer
//! and cached, so a frame is copies.
//!
//! **Which key is which.** The drawing names its keys (`key-project`, `key-step-1`, ...) and
//! knobs (`knob-1` ...); [`KEY_IDS`] gives each its OP-XY key index. The indices come from
//! where each key sits on the firmware's key-test grid ([`BOXES`], `// observed:`
//! `g_user_test_key_layout` 0x88a21038): the drawing's keys stand on the same 34 × 6 grid, a
//! column 26.5 units wide from x = 21, a row 53 units high from y = 23, and the cell under each
//! key's centre is the key (test `the_ids_are_where_the_firmware_puts_the_keys`). The drawing's
//! names follow the device's printed marks; where they differ from `keymap::KEY_LABELS` (the
//! OS's key-name table: `project` is HELP, `sample` MIC, `instrument` SYNTH, `players` SEQ,
//! `m1` T1, `minus` LEFT, ...) the place decides, and the report lists them.
//!
//! The OP-1 Field's drawing has the same size, screen and key grid; [`OP1F_KEY_IDS`] gives its
//! keys' indices, found by pressing each in its OS and by the notes it plays. Its white keys are
//! long, so a cap is a rounded rectangle with a half width and a half height, equal on every
//! round key.
//!
//! **LEDs.** LED i is key i ([`crate::leds`]). A key with an LED hole in the drawing (the sound,
//! step and piano keys: a small circle near the top of the cap) lights the hole in the LED's
//! colour with a soft glow; the others tint their cap toward it. An encoder's LED lights a ring
//! round its collar. The encoders turn without an end and carry no mark: only the volume knob, a
//! pot, shows where it stands.
//!
//! The OP-1 Field's keys have no LEDs. Its bar at the right of the case (`devices::psoc::BAR`,
//! the drawing's group `level`) lights from the bottom, white and then red. Its RGB status LED is
//! not drawn: it is on the side by the power button, not visible from above.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::OnceLock;

use devices::psoc::{BAR, BAR_WHITE, OP1F_KEYS};
use images::Model;

use crate::keymap::{control_spec, keys};
use crate::leds::{self, LEDS};
use crate::svg::{Affine, Doc, Item, Paint, Place, Target as SvgTarget};
use crate::text;

/// The OP-XY's drawing.
pub const DRAWING: &str = include_str!("../assets/op-xy.svg");
/// The OP-1 Field's.
pub const OP1F_DRAWING: &str = include_str!("../assets/op-1-field.svg");

/// The drawing's size, viewBox units.
pub const VIEW_W: f32 = 1000.0;
/// Its height.
pub const VIEW_H: f32 = 364.0;
/// The case in the drawing: left, top, right and bottom, and its corners' radius.
pub const BODY: ((f32, f32, f32, f32), f32) = ((7.1, 7.1, 980.9, 356.9), 17.3);

/// The drawing's key and knob ids and their OP-XY key indices (the module doc says how they were
/// found).
pub const KEY_IDS: [(&str, u8); LEDS] = [
    ("key-project", 0x00),
    ("key-tempo", 0x01),
    ("key-instrument", 0x02),
    ("key-aux", 0x03),
    ("key-arrange", 0x04),
    ("key-mix", 0x05),
    ("key-m1", 0x06),
    ("key-m2", 0x07),
    ("key-m3", 0x08),
    ("key-m4", 0x09),
    ("knob-1", 0x0a),
    ("knob-2", 0x0b),
    ("knob-3", 0x0c),
    ("knob-4", 0x0d),
    ("key-sound-1", 0x0e),
    ("key-sound-2", 0x0f),
    ("key-sound-3", 0x10),
    ("key-sound-4", 0x11),
    ("key-sound-5", 0x12),
    ("key-sound-6", 0x13),
    ("key-sound-7", 0x14),
    ("key-sound-8", 0x15),
    ("key-players", 0x16),
    ("key-sample", 0x17),
    ("key-com", 0x18),
    ("key-bar", 0x19),
    ("key-note-1", 0x1a),
    ("key-num-1", 0x1b),
    ("key-note-2", 0x1c),
    ("key-num-2", 0x1d),
    ("key-note-3", 0x1e),
    ("key-num-3", 0x1f),
    ("key-note-4", 0x20),
    ("key-note-5", 0x21),
    ("key-num-4", 0x22),
    ("key-note-6", 0x23),
    ("key-num-5", 0x24),
    ("key-note-7", 0x25),
    ("key-note-8", 0x26),
    ("key-num-6", 0x27),
    ("key-note-9", 0x28),
    ("key-num-7", 0x29),
    ("key-note-10", 0x2a),
    ("key-num-8", 0x2b),
    ("key-note-11", 0x2c),
    ("key-note-12", 0x2d),
    ("key-num-9", 0x2e),
    ("key-note-13", 0x2f),
    ("key-num-0", 0x30),
    ("key-note-14", 0x31),
    ("key-rec", 0x32),
    ("key-play", 0x33),
    ("key-stop", 0x34),
    ("key-minus", 0x35),
    ("key-plus", 0x36),
    ("key-shift", 0x37),
    ("key-step-1", 0x38),
    ("key-step-2", 0x39),
    ("key-step-3", 0x3a),
    ("key-step-4", 0x3b),
    ("key-step-5", 0x3c),
    ("key-step-6", 0x3d),
    ("key-step-7", 0x3e),
    ("key-step-8", 0x3f),
    ("key-step-9", 0x40),
    ("key-step-10", 0x41),
    ("key-step-11", 0x42),
    ("key-step-12", 0x43),
    ("key-step-13", 0x44),
    ("key-step-14", 0x45),
    ("key-step-15", 0x46),
    ("key-step-16", 0x47),
];

/// The OP-1 Field drawing's key and knob ids and their key indices.
pub const OP1F_KEY_IDS: [(&str, u8); OP1F_KEYS] = [
    ("key-help", 0x00),
    ("key-tempo", 0x01),
    ("key-mode-1", 0x02),
    ("key-mode-2", 0x03),
    ("key-mode-3", 0x04),
    ("key-mode-4", 0x05),
    ("key-t1", 0x06),
    ("key-t2", 0x07),
    ("key-t3", 0x08),
    ("key-t4", 0x09),
    ("key-lift", 0x0a),
    ("key-drop", 0x0b),
    ("key-split", 0x0c),
    ("key-black-1", 0x0d),
    ("key-black-2", 0x0e),
    ("key-black-3", 0x0f),
    ("key-4", 0x10),
    ("key-5", 0x11),
    ("key-6", 0x12),
    ("key-7", 0x13),
    ("key-8", 0x14),
    ("key-sequencer", 0x15),
    ("key-black-5", 0x16),
    ("key-black-6", 0x17),
    ("key-black-7", 0x18),
    ("key-black-8", 0x19),
    ("key-black-9", 0x1a),
    ("key-black-10", 0x1b),
    ("key-note-5", 0x1c),
    ("key-note-6", 0x1d),
    ("key-note-7", 0x1e),
    ("key-note-8", 0x1f),
    ("key-black-4", 0x20),
    ("key-rec", 0x21),
    ("key-play", 0x22),
    ("key-stop", 0x23),
    ("key-left", 0x24),
    ("key-right", 0x25),
    ("key-shift", 0x26),
    ("key-note-1", 0x27),
    ("key-note-2", 0x28),
    ("key-note-3", 0x29),
    ("key-note-4", 0x2a),
    ("key-mic", 0x2b),
    ("key-com", 0x2c),
    ("key-1", 0x2d),
    ("key-2", 0x2e),
    ("key-3", 0x2f),
    ("key-note-9", 0x30),
    ("key-note-10", 0x31),
    ("key-note-11", 0x32),
    ("key-note-12", 0x33),
    ("key-note-13", 0x34),
    ("key-note-14", 0x35),
    ("knob-1", 0x36),
    ("knob-2", 0x37),
    ("knob-3", 0x38),
    ("knob-4", 0x39),
];

/// Each key's cell `{key, x, y, w, h}` on the firmware's 34 × 6 key-test grid (`// observed:`
/// `g_user_test_key_layout` at 0x88a21038, `user_test_draw_key_box`): the cross-check of
/// [`KEY_IDS`].
pub const BOXES: [[u8; 5]; LEDS] = [
    [0x00, 4, 1, 2, 1],
    [0x01, 6, 1, 2, 1],
    [0x0a, 16, 0, 4, 2],
    [0x0b, 20, 0, 4, 2],
    [0x0c, 24, 0, 4, 2],
    [0x0d, 28, 0, 4, 2],
    [0x17, 32, 0, 2, 1],
    [0x18, 32, 1, 2, 1],
    [0x02, 0, 2, 2, 1],
    [0x03, 2, 2, 2, 1],
    [0x04, 4, 2, 2, 1],
    [0x05, 6, 2, 2, 1],
    [0x06, 8, 2, 2, 1],
    [0x07, 10, 2, 2, 1],
    [0x08, 12, 2, 2, 1],
    [0x09, 14, 2, 2, 1],
    [0x0e, 16, 2, 2, 1],
    [0x0f, 18, 2, 2, 1],
    [0x10, 20, 2, 2, 1],
    [0x11, 22, 2, 2, 1],
    [0x12, 24, 2, 2, 1],
    [0x13, 26, 2, 2, 1],
    [0x14, 28, 2, 2, 1],
    [0x15, 30, 2, 2, 1],
    [0x16, 32, 2, 2, 1],
    [0x38, 0, 3, 2, 1],
    [0x39, 2, 3, 2, 1],
    [0x3a, 4, 3, 2, 1],
    [0x3b, 6, 3, 2, 1],
    [0x3c, 8, 3, 2, 1],
    [0x3d, 10, 3, 2, 1],
    [0x3e, 12, 3, 2, 1],
    [0x3f, 14, 3, 2, 1],
    [0x40, 16, 3, 2, 1],
    [0x41, 18, 3, 2, 1],
    [0x42, 20, 3, 2, 1],
    [0x43, 22, 3, 2, 1],
    [0x44, 24, 3, 2, 1],
    [0x45, 26, 3, 2, 1],
    [0x46, 28, 3, 2, 1],
    [0x47, 30, 3, 2, 1],
    [0x19, 32, 3, 2, 1],
    [0x1b, 6, 4, 3, 1],
    [0x1d, 9, 4, 2, 1],
    [0x1f, 11, 4, 3, 1],
    [0x22, 14, 4, 3, 1],
    [0x24, 17, 4, 3, 1],
    [0x27, 20, 4, 3, 1],
    [0x29, 23, 4, 2, 1],
    [0x2b, 25, 4, 3, 1],
    [0x2e, 28, 4, 3, 1],
    [0x30, 31, 4, 3, 1],
    [0x32, 0, 4, 2, 1],
    [0x33, 2, 4, 2, 1],
    [0x34, 4, 4, 2, 1],
    [0x35, 0, 5, 2, 1],
    [0x36, 2, 5, 2, 1],
    [0x37, 4, 5, 2, 1],
    [0x1a, 6, 5, 2, 1],
    [0x1c, 8, 5, 2, 1],
    [0x1e, 10, 5, 2, 1],
    [0x20, 12, 5, 2, 1],
    [0x21, 14, 5, 2, 1],
    [0x23, 16, 5, 2, 1],
    [0x25, 18, 5, 2, 1],
    [0x26, 20, 5, 2, 1],
    [0x28, 22, 5, 2, 1],
    [0x2a, 24, 5, 2, 1],
    [0x2c, 26, 5, 2, 1],
    [0x2d, 28, 5, 2, 1],
    [0x2f, 30, 5, 2, 1],
    [0x31, 32, 5, 2, 1],
];

/// The volume control's `0x45` index.
pub const VOLUME: u8 = 5;
/// The volume knob's drag for the whole range, viewBox units (times the face's scale in
/// window pixels).
pub const VOLUME_DRAG: f32 = 270.0;
/// Drag before a press on a knob turns it, viewBox units.
pub const DRAG_START: f32 = 5.0;
/// Drag per encoder step, viewBox units.
pub const DRAG_STEP: f32 = 10.0;
/// How far from a key's centre a click still hits it, viewBox units (half the key pitch).
pub const KEY_HIT_R: f32 = 26.0;
/// The same for an encoder (its dish).
pub const KNOB_HIT_R: f32 = 31.0;

/// The ring round a held key on a dark face, and on a light one.
const HELD: u32 = 0x00f0_f0f0;
const HELD_ON_LIGHT: u32 = 0x00e2_562b;
/// The key editor's selection on a light face (on a dark one, [`HOST_LABEL`]).
const SELECTED_ON_LIGHT: u32 = 0x0020_60d0;
/// How far the glow of a lit LED of the bar reaches, viewBox units.
const BAR_GLOW: f32 = 1.5;
/// What the face's layer has round the drawing (the window's background).
pub const BACKDROP: u32 = 0x0072_757a;
const HOST_LABEL: u32 = 0x00ff_d060;

/// What the mouse is over.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Target {
    /// A key (not an encoder click: those are [`Target::Encoder`]).
    Key(u8),
    /// Encoder 1-4 (its knob: a click presses it, a drag or the wheel turns it).
    Encoder(u8),
    /// The volume knob (a drag or the wheel turns it).
    Volume,
}

/// One live part of the face: a key, a knob or the volume knob.
#[derive(Clone, Debug)]
struct Part {
    /// The drawing's items of its group.
    items: Vec<Item>,
    /// Its centre and the cap's radius, viewBox units.
    centre: (f32, f32),
    cap_r: f32,
    /// How much taller than round the cap is, each way from the centre (a long white key).
    tall: f32,
    /// The cap's colour (what a held or tinted cap changes).
    cap_rgb: u32,
    /// The LED hole (centre, radius), if the key has one.
    hole: Option<((f32, f32), f32)>,
    /// The collar's radius (knobs).
    collar_r: f32,
    /// Its bounds, viewBox units.
    bounds: (f32, f32, f32, f32),
    /// The volume knob's marker (its index in `items`).
    marker: Option<usize>,
}

/// The drawing, parsed, with its live parts found.
pub struct Face {
    model: Model,
    doc: Doc,
    /// The items that never change.
    background: Vec<Item>,
    /// The keys and knobs by key index.
    parts: Vec<Part>,
    /// The volume knob: part [`LEDS`].
    volume: Part,
    /// The OP-1 Field's LED bar: part [`BAR_PART`].
    bar: Option<Part>,
    /// The lit area of the screen (x, y, w, h), viewBox units.
    lit: (f32, f32, f32, f32),
}

/// The LED bar's index as a part, after the volume knob's.
const BAR_PART: usize = LEDS + 1;

/// `model`'s face; the TX-6 has its own (`crate::gui::unit_view`), and nothing here is drawn for
/// it. (Parsed once; the drawings are embedded and tested, so this does not fail.)
pub fn face(model: Model) -> &'static Face {
    static FACES: [OnceLock<Face>; 2] = [const { OnceLock::new() }; 2];
    let (at, src) = match model {
        Model::OpXy | Model::Tx6 => (0, DRAWING),
        Model::Op1Field => (1, OP1F_DRAWING),
    };
    FACES[at].get_or_init(|| Face::new(src, model).expect("the embedded drawing loads"))
}

/// The drawing's ids of `model`'s keys and knobs, by key index.
fn key_ids(model: Model) -> &'static [(&'static str, u8)] {
    match model {
        Model::OpXy | Model::Tx6 => &KEY_IDS,
        Model::Op1Field => &OP1F_KEY_IDS,
    }
}

/// A part drawn as rounded rectangles: the largest is its well, the smallest filled one its cap.
fn rect_part(id: &str, items: Vec<Item>) -> Result<Part, String> {
    let mut boxes: Vec<(usize, (f32, f32, f32, f32))> = items
        .iter()
        .enumerate()
        .filter(|(_, it)| it.fill().rgb().is_some())
        .filter_map(|(i, it)| it.outline_bounds().map(|b| (i, b)))
        .collect();
    boxes.sort_by(|a, b| (a.1 .2 - a.1 .0).total_cmp(&(b.1 .2 - b.1 .0)));
    let (Some(&(cap, c)), Some(&(_, w))) = (boxes.first(), boxes.last()) else {
        return Err(format!("{id}: no cap"));
    };
    let cap_r = (c.2 - c.0) / 2.0;
    Ok(Part {
        centre: ((c.0 + c.2) / 2.0, (c.1 + c.3) / 2.0),
        cap_r,
        tall: ((c.3 - c.1) / 2.0 - cap_r).max(0.0),
        cap_rgb: items[cap].fill().rgb().unwrap_or(0),
        hole: None,
        collar_r: cap_r,
        bounds: (w.0 - 6.0, w.1 - 6.0, w.2 + 6.0, w.3 + 6.0),
        marker: None,
        items,
    })
}

/// The LED bar: the drawing's group `level`, a slot and its [`BAR`] LEDs. The part's items are the
/// LEDs, the first at the bottom; the slot stays in the background.
fn bar_part(doc: &Doc) -> Result<Part, String> {
    let mut leds: Vec<(Item, (f32, f32, f32, f32))> = doc
        .group("level")
        .skip(1)
        .filter_map(|it| Some((it.clone(), it.outline_bounds()?)))
        .collect();
    leds.sort_by(|a, b| b.1 .1.total_cmp(&a.1 .1));
    if leds.len() != BAR {
        return Err(format!("the drawing's level has {} LEDs", leds.len()));
    }
    let (first, last) = (leds[0].1, leds[BAR - 1].1);
    let centre = ((first.0 + first.2) / 2.0, (last.1 + first.3) / 2.0);
    let cap_r = (first.2 - first.0) / 2.0;
    Ok(Part {
        cap_rgb: leds[0]
            .0
            .fill()
            .rgb()
            .ok_or("the drawing's LEDs have no color")?,
        items: leds.into_iter().map(|l| l.0).collect(),
        centre,
        cap_r,
        tall: (first.3 - last.1) / 2.0 - cap_r,
        hole: None,
        collar_r: cap_r,
        bounds: (
            first.0 - BAR_GLOW,
            last.1 - BAR_GLOW,
            first.2 + BAR_GLOW,
            first.3 + BAR_GLOW,
        ),
        marker: None,
    })
}

fn group_part(doc: &Doc, id: &str) -> Result<Part, String> {
    let items: Vec<Item> = doc.group(id).cloned().collect();
    if items.is_empty() {
        return Err(format!("the drawing has no {id}"));
    }
    let circles: Vec<(usize, (f32, f32, f32))> = items
        .iter()
        .enumerate()
        .filter_map(|(i, it)| it.circle().map(|c| (i, c)))
        .collect();
    if circles.is_empty() {
        return rect_part(id, items);
    }
    let well = circles
        .iter()
        .map(|c| c.1)
        .fold(None, |b: Option<(f32, f32, f32)>, c| match b {
            Some(b) if b.2 >= c.2 => Some(b),
            _ => Some(c),
        })
        .ok_or_else(|| format!("{id}: no circle"))?;
    let centre = (well.0, well.1);
    let near = |c: &(f32, f32, f32)| (c.0 - centre.0).abs() < 0.01 && (c.1 - centre.1).abs() < 0.01;
    // the cap: the smallest concentric circle drawn filled
    let filled = |i: usize| items[i].fill().rgb().is_some();
    // (not a dot printed at the centre: a cap is at least 0.42 of the well)
    let concentric: Vec<&(usize, (f32, f32, f32))> = circles
        .iter()
        .filter(|c| near(&c.1) && filled(c.0) && c.1 .2 >= 0.42 * well.2)
        .collect();
    let cap = concentric
        .iter()
        .min_by(|a, b| a.1 .2.total_cmp(&b.1 .2))
        .ok_or_else(|| format!("{id}: no cap"))?;
    let collar_r = concentric
        .iter()
        .map(|c| c.1 .2)
        .filter(|&r| r > cap.1 .2)
        .fold(f32::MAX, f32::min);
    let cap_r = cap.1 .2;
    let cap_rgb = items[cap.0].fill().rgb().unwrap_or(0);
    // the LED hole: a small filled circle on the cap above its centre
    let hole = circles
        .iter()
        .find(|c| {
            let (x, y, r) = c.1;
            r <= 2.5 && (x - centre.0).abs() < 0.01 && y < centre.1 - 0.4 * cap_r && filled(c.0)
        })
        .map(|c| ((c.1 .0, c.1 .1), c.1 .2));
    let marker = (id == "volume")
        .then(|| {
            items
                .iter()
                .position(|it| it.fill() == &Paint::None && it.circle().is_some())
        })
        .flatten();
    let mut bounds = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for it in &items {
        let b = it.bounds();
        bounds = (
            bounds.0.min(b.0),
            bounds.1.min(b.1),
            bounds.2.max(b.2),
            bounds.3.max(b.3),
        );
    }
    // the cell keeps inside the key's own well or tile
    let r = well.2;
    bounds = (
        bounds.0.max(centre.0 - r - 6.0),
        bounds.1.max(centre.1 - r - 6.0),
        bounds.2.min(centre.0 + r + 6.0),
        bounds.3.min(centre.1 + r + 6.0),
    );
    Ok(Part {
        items,
        centre,
        cap_r,
        tall: 0.0,
        cap_rgb,
        hole,
        collar_r: if collar_r == f32::MAX {
            cap_r
        } else {
            collar_r
        },
        bounds,
        marker,
    })
}

impl Face {
    /// Parse `model`'s drawing and find its parts.
    pub fn new(src: &str, model: Model) -> Result<Face, String> {
        let doc = Doc::parse(src)?;
        if doc.view_box != (0.0, 0.0, VIEW_W, VIEW_H) {
            return Err(format!("the drawing's viewBox is {:?}", doc.view_box));
        }
        let ids = key_ids(model);
        let mut parts = Vec::with_capacity(ids.len());
        for (i, (id, key)) in ids.iter().enumerate() {
            if usize::from(*key) != i {
                return Err(format!("the key ids are not in key order at {id}"));
            }
            let mut p = group_part(&doc, id)?;
            if model == Model::Op1Field {
                // its groups end at the well: room for the rings round a cap
                let w = p.cap_r.max(p.collar_r) + 5.0;
                let ((x, y), h) = (p.centre, w + p.tall);
                let b = p.bounds;
                p.bounds = (
                    b.0.min(x - w),
                    b.1.min(y - h),
                    b.2.max(x + w),
                    b.3.max(y + h),
                );
            }
            parts.push(p);
        }
        let volume = group_part(&doc, "volume")?;
        let bar = match model {
            Model::OpXy | Model::Tx6 => None,
            Model::Op1Field => Some(bar_part(&doc)?),
        };
        let live: Vec<&str> = ids.iter().map(|(id, _)| *id).chain(["volume"]).collect();
        let background: Vec<Item> = doc
            .items
            .iter()
            .filter(|it| !it.group.as_deref().is_some_and(|g| live.contains(&g)))
            .cloned()
            .collect();
        // The lit area: the rect after the glass (`screen`).
        let s = doc.find("screen").ok_or("the drawing has no screen")?;
        let lit = doc
            .items
            .get(s + 1)
            .and_then(Item::outline_bounds)
            .ok_or("no shape after the screen")?;
        let lit = (lit.0, lit.1, lit.2 - lit.0, lit.3 - lit.1);
        Ok(Face {
            model,
            doc,
            background,
            parts,
            volume,
            bar,
            lit,
        })
    }

    /// Part `i`: a key or knob, the volume ([`LEDS`]) or the LED bar ([`BAR_PART`]).
    fn part(&self, i: usize) -> Option<&Part> {
        match i {
            LEDS => Some(&self.volume),
            BAR_PART => self.bar.as_ref(),
            _ => self.parts.get(i),
        }
    }

    /// Every part with its index, in the order they are drawn.
    fn each(&self) -> impl Iterator<Item = (usize, &Part)> {
        (0..=BAR_PART).filter_map(|i| Some((i, self.part(i)?)))
    }

    /// The lit area of the screen, viewBox units (x, y, w, h).
    pub fn lit(&self) -> (f32, f32, f32, f32) {
        self.lit
    }

    /// Key `i`'s centre and cap radius, viewBox units.
    pub fn key_centre(&self, i: usize) -> ((f32, f32), f32) {
        (self.parts[i].centre, self.parts[i].cap_r)
    }

    /// Where key `i`'s LED shows: its hole, or the cap's centre for a key without one.
    pub fn led_at(&self, i: usize) -> (f32, f32) {
        let p = &self.parts[i];
        p.hole.map_or(p.centre, |h| h.0)
    }

    /// Whether key `i` has an LED hole.
    pub fn has_hole(&self, i: usize) -> bool {
        self.parts[i].hole.is_some()
    }

    /// The volume knob's centre, viewBox units.
    pub fn volume_centre(&self) -> (f32, f32) {
        self.volume.centre
    }

    /// What is at (`x`, `y`) in viewBox units.
    pub fn hit(&self, x: f32, y: f32) -> Option<Target> {
        // from the nearest point of the line a long key's cap is drawn round
        let d = |p: &Part| {
            let (dx, dy) = (x - p.centre.0, (y - p.centre.1).abs());
            let dy = (dy - p.tall).max(0.0);
            (dx * dx + dy * dy).sqrt()
        };
        if d(&self.volume) <= KEY_HIT_R {
            return Some(Target::Volume);
        }
        let keys = keys(self.model);
        (0..keys.count).zip(&self.parts).find_map(|(i, p)| {
            let encoder = keys.encoder_of(i);
            let r = if encoder.is_some() {
                KNOB_HIT_R
            } else {
                KEY_HIT_R
            };
            (d(p) <= r).then(|| encoder.map_or(Target::Key(i), Target::Encoder))
        })
    }
}

/// The face's size in pixels at `k` pixels per viewBox unit.
pub fn size_at(k: f32) -> (u32, u32) {
    (
        ((VIEW_W * k).round() as u32).max(1),
        ((VIEW_H * k).round() as u32).max(1),
    )
}

/// The volume after a drag of (`dx`, `dy`) window pixels from `start` on a face at `k`: up or
/// right turns it up, the whole range over [`VOLUME_DRAG`] units, clamped.
pub fn volume_drag(start: i32, dx: f32, dy: f32, k: f32) -> i32 {
    let max = i32::from(control_spec(VOLUME).map_or(i16::MAX, |c| c.max));
    let d = (dx - dy) / (VOLUME_DRAG * k.max(0.05)) * max as f32;
    (start + d.round() as i32).clamp(0, max)
}

/// Whether a drag of (`dx`, `dy`) window pixels from a knob press is a turn rather than a click.
pub fn drag_started(dx: f32, dy: f32, k: f32) -> bool {
    dx.abs().max(dy.abs()) >= DRAG_START * k.max(0.05)
}

/// Encoder steps for a drag of (`dx`, `dy`) window pixels: up or right turns up (clockwise),
/// one step per [`DRAG_STEP`] units, toward zero.
pub fn drag_steps(dx: f32, dy: f32, k: f32) -> i32 {
    ((dx - dy) / (DRAG_STEP * k.max(0.05))).trunc() as i32
}

/// What the face shows.
#[derive(Clone, Copy, Debug)]
pub struct FaceState<'a> {
    /// The unit.
    pub model: Model,
    /// LED values.
    pub leds: &'a [u16; LEDS],
    /// The front end's blink phase.
    pub blink_on: bool,
    /// Keys held from the keyboard or the mouse.
    pub pressed: &'a [bool; LEDS],
    /// The volume control's position (0..0x7fff), the volume knob's angle.
    pub volume: u16,
    /// Host key labels per key when the legend is on.
    pub legend: Option<&'a [String]>,
    /// The part the key editor has selected (`crate::keyedit`): a key or knob index, or
    /// [`LEDS`] for the volume knob; drawn with a ring in the legend's colour.
    pub selected: Option<usize>,
}

// ---------------------------------------------------------------------------------------------
// A canvas with the few primitives the live parts and the panel use.

/// A 0RGB target with clipping. The shapes are anti-aliased, in fractional pixels.
pub struct Canvas<'a> {
    /// Pixels.
    pub buf: &'a mut [u32],
    /// Width.
    pub w: u32,
    /// Height.
    pub h: u32,
}

fn len(x: f32, y: f32) -> f32 {
    (x * x + y * y).sqrt()
}

/// `c` with `d` added to each channel, clamped.
pub fn shade(c: u32, d: i32) -> u32 {
    let ch = |s: u32| ((((c >> s) & 0xff) as i32 + d).clamp(0, 255) as u32) << s;
    ch(16) | ch(8) | ch(0)
}

fn lerp(a: u32, b: u32, t: f32) -> u32 {
    text::mix(a, b, (t.clamp(0.0, 1.0) * 255.0).round() as u32)
}

fn bright(c: u32) -> bool {
    let (r, g, b) = ((c >> 16) & 0xff, (c >> 8) & 0xff, c & 0xff);
    r * 3 + g * 6 + b > 1300
}

impl Canvas<'_> {
    /// Fill a rectangle, clipped.
    pub fn fill(&mut self, x: u32, y: u32, w: u32, h: u32, c: u32) {
        let (x1, y1) = (
            x.saturating_add(w).min(self.w),
            y.saturating_add(h).min(self.h),
        );
        for yy in y.min(y1)..y1 {
            let row = (yy * self.w) as usize;
            self.buf[row + x.min(x1) as usize..row + x1 as usize].fill(c);
        }
    }

    /// Blend a rectangle over what is there at `a`/255.
    pub fn shade_rect(&mut self, x: u32, y: u32, w: u32, h: u32, c: u32, a: u32) {
        let (x1, y1) = (
            x.saturating_add(w).min(self.w),
            y.saturating_add(h).min(self.h),
        );
        for yy in y.min(y1)..y1 {
            let row = (yy * self.w) as usize;
            for p in &mut self.buf[row + x.min(x1) as usize..row + x1 as usize] {
                *p = text::mix(*p, c, a);
            }
        }
    }

    /// Draw `t` in Inter at `px` with its baseline at `baseline`; returns the pen's end.
    pub fn text(&mut self, x: f32, baseline: f32, px: f32, t: &str, c: u32) -> f32 {
        text::draw(self.buf, self.w, x, baseline, px, t, c)
    }

    /// Draw `t` as the panel's values are drawn (`text::draw_tabular`); returns the pen's end.
    pub fn text_tab(&mut self, x: f32, baseline: f32, px: f32, t: &str, c: u32) -> f32 {
        text::draw_tabular(self.buf, self.w, x, baseline, px, t, c)
    }

    /// Draw `t` as the panel's labels are drawn (`text::draw_label`); returns the pen's end.
    pub fn text_label(&mut self, x: f32, baseline: f32, px: f32, t: &str, c: u32) -> f32 {
        text::draw_label(self.buf, self.w, x, baseline, px, t, c)
    }

    /// Draw `t` centred on (`cx`, `cy`) by its cap height.
    pub fn text_centred(&mut self, cx: f32, cy: f32, px: f32, t: &str, c: u32) {
        let w = text::width(t, px);
        self.text(cx - w / 2.0, cy + text::cap_height(px) / 2.0, px, t, c);
    }

    /// Cover each pixel of the box (`x0`, `y0`)-(`x1`, `y1`) by `cov(px, py)` of colour `c`,
    /// sampled at pixel centres.
    fn cover(
        &mut self,
        (x0, y0, x1, y1): (f32, f32, f32, f32),
        cov: impl Fn(f32, f32) -> f32,
        c: u32,
    ) {
        let xa = x0.floor().max(0.0) as u32;
        let ya = y0.floor().max(0.0) as u32;
        let xb = (x1.ceil().max(0.0) as u32).min(self.w);
        let yb = (y1.ceil().max(0.0) as u32).min(self.h);
        for y in ya..yb {
            let py = y as f32 + 0.5;
            for x in xa..xb {
                let a = cov(x as f32 + 0.5, py);
                if a > 0.0 {
                    let p = &mut self.buf[(y * self.w + x) as usize];
                    *p = text::mix(*p, c, (a.min(1.0) * 255.0).round() as u32);
                }
            }
        }
    }

    /// A rounded rectangle, corner radius `r`.
    pub fn rrect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, c: u32) {
        let (hx, hy) = (w / 2.0, h / 2.0);
        let (cx, cy) = (x + hx, y + hy);
        let r = r.min(hx).min(hy).max(0.0);
        self.cover(
            (x, y, x + w, y + h),
            |px, py| {
                let qx = (px - cx).abs() - (hx - r);
                let qy = (py - cy).abs() - (hy - r);
                let out = len(qx.max(0.0), qy.max(0.0));
                let d = out + qx.max(qy).min(0.0) - r;
                (0.5 - d).clamp(0.0, 1.0)
            },
            c,
        );
    }

    /// A disc of radius `r`.
    pub fn disc(&mut self, cx: f32, cy: f32, r: f32, c: u32) {
        self.cover(
            (cx - r - 1.0, cy - r - 1.0, cx + r + 1.0, cy + r + 1.0),
            |px, py| (r - len(px - cx, py - cy) + 0.5).clamp(0.0, 1.0),
            c,
        );
    }

    /// A ring between radii `r1` < `r2`, its strength `a`.
    pub fn ring(&mut self, cx: f32, cy: f32, r1: f32, r2: f32, c: u32, a: f32) {
        self.cover(
            (cx - r2 - 1.0, cy - r2 - 1.0, cx + r2 + 1.0, cy + r2 + 1.0),
            |px, py| {
                let d = len(px - cx, py - cy);
                a * ((r2 - d + 0.5).clamp(0.0, 1.0) - (r1 - d + 0.5).clamp(0.0, 1.0))
            },
            c,
        );
    }

    /// A band between `w1` and `w2` round the outside of a rounded bar: `cx`, `cy` its centre,
    /// `r` its radius, `tall` how far its ends' centres are from the middle.
    #[allow(clippy::too_many_arguments)]
    fn band(&mut self, cx: f32, cy: f32, r: f32, tall: f32, w1: f32, w2: f32, c: u32) {
        let (rx, ry) = (r + w2 + 1.0, r + tall + w2 + 1.0);
        self.cover(
            (cx - rx, cy - ry, cx + rx, cy + ry),
            |px, py| {
                let d = len(px - cx, ((py - cy).abs() - tall).max(0.0)) - r;
                (w2 - d + 0.5).clamp(0.0, 1.0) - (w1 - d + 0.5).clamp(0.0, 1.0)
            },
            c,
        );
    }

    /// A soft light of radius `r`, strength `a` at its centre, falling off to nothing.
    pub fn glow(&mut self, cx: f32, cy: f32, r: f32, c: u32, a: f32) {
        self.cover(
            (cx - r, cy - r, cx + r, cy + r),
            |px, py| {
                let t = 1.0 - len(px - cx, py - cy) / r;
                if t > 0.0 {
                    a * t * t
                } else {
                    0.0
                }
            },
            c,
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Drawing.

/// One part's look: everything its cell's pixels depend on.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Look {
    part: usize,
    lit: u32,
    held: bool,
    host: Option<String>,
    /// The volume, for its knob; else 0.
    turn: i32,
    /// Selected in the key editor.
    selected: bool,
    /// The LED bar's levels.
    levels: [u8; BAR],
}

fn look(i: usize, f: &FaceState) -> Look {
    if i == BAR_PART {
        return Look {
            part: i,
            lit: 0,
            held: false,
            host: None,
            turn: 0,
            selected: false,
            levels: std::array::from_fn(|n| f.leds[n].min(255) as u8),
        };
    }
    if i == LEDS {
        return Look {
            part: i,
            lit: 0,
            held: false,
            host: None,
            turn: i32::from(f.volume),
            selected: f.selected == Some(i),
            levels: [0; BAR],
        };
    }
    Look {
        part: i,
        lit: match f.model {
            Model::OpXy => leds::color(f.leds[i], f.blink_on),
            Model::Op1Field | Model::Tx6 => 0,
        },
        held: f.pressed[i],
        host: f
            .legend
            .and_then(|l| l.get(i))
            .filter(|h| !h.is_empty())
            .cloned(),
        turn: 0,
        selected: f.selected == Some(i),
        levels: [0; BAR],
    }
}

/// A part's cell at `k`, pixels relative to the face (x, y, w, h).
fn cell_px(p: &Part, k: f32, fw: u32, fh: u32) -> (u32, u32, u32, u32) {
    let (x0, y0, x1, y1) = p.bounds;
    let xa = ((x0 * k).floor().max(0.0) as u32).min(fw);
    let ya = ((y0 * k).floor().max(0.0) as u32).min(fh);
    let xb = ((x1 * k).ceil().max(0.0) as u32).min(fw);
    let yb = ((y1 * k).ceil().max(0.0) as u32).min(fh);
    (xa, ya, xb - xa, yb - ya)
}

#[derive(Default)]
struct Cache {
    /// The unit and the scale they are for.
    model: Model,
    k_bits: u32,
    base: Vec<u32>,
    /// Each part's index and cell.
    cells: Vec<(usize, (u32, u32, u32, u32))>,
    looks: HashMap<Look, Vec<u32>>,
}

thread_local! {
    static CACHE: RefCell<Cache> = RefCell::new(Cache::default());
}

/// Copy the `w` × `h` pixels `src` to (`x`, `y`), clipped.
fn blit(cv: &mut Canvas, x: u32, y: u32, src: &[u32], w: u32, h: u32) {
    let cw = w.min(cv.w.saturating_sub(x));
    if cw == 0 {
        return;
    }
    for row in 0..h.min(cv.h.saturating_sub(y)) {
        let d = ((y + row) * cv.w + x) as usize;
        let s = (row * w) as usize;
        cv.buf[d..d + cw as usize].copy_from_slice(&src[s..s + cw as usize]);
    }
}

impl Face {
    /// The layer that never changes, at `k`.
    fn render_base(&self, k: f32) -> Vec<u32> {
        let (fw, fh) = size_at(k);
        let mut base = vec![BACKDROP; (fw * fh) as usize];
        self.doc.draw(
            &mut SvgTarget {
                buf: &mut base,
                w: fw,
                h: fh,
            },
            Place { k, x: 0.0, y: 0.0 },
            &self.background,
        );
        base
    }

    /// Part `lk.part` in its look over `base` (`fw` wide), its cell's pixels.
    fn render_part(
        &self,
        base: &[u32],
        fw: u32,
        cell: (u32, u32, u32, u32),
        k: f32,
        lk: &Look,
    ) -> Vec<u32> {
        let (cx0, cy0, cw, ch) = cell;
        let mut px: Vec<u32> = (cy0..cy0 + ch)
            .flat_map(|y| {
                base[(y * fw + cx0) as usize..(y * fw + cx0 + cw) as usize]
                    .iter()
                    .copied()
            })
            .collect();
        let p = self.part(lk.part).expect("a part of this face");
        let place = Place {
            k,
            x: -(cx0 as f32),
            y: -(cy0 as f32),
        };
        let knob = keys(self.model)
            .encoder_of(lk.part as u8)
            .filter(|_| lk.part < LEDS);
        let light_face = self.model == Model::Op1Field;
        // The cap: darker when held; tinted by a key's LED where it has no hole.
        let mut cap = p.cap_rgb;
        if lk.held {
            cap = shade(cap, -16);
        }
        if lk.lit != 0 && p.hole.is_none() && knob.is_none() {
            cap = lerp(cap, lk.lit, 0.35);
        }
        let recolour = |q: &Paint| match q {
            Paint::Color { var, rgb } if *rgb == p.cap_rgb => Paint::Color {
                var: var.clone(),
                rgb: cap,
            },
            other => other.clone(),
        };
        let mut t = SvgTarget {
            buf: &mut px,
            w: cw,
            h: ch,
        };
        for (n, it) in p.items.iter().enumerate() {
            let extra = match p.marker {
                Some(m) if m == n => {
                    // the marker is drawn at -45 degrees (up-left); turn it to the volume's angle
                    let max = f32::from(control_spec(VOLUME).map_or(i16::MAX, |c| c.max));
                    let v = (lk.turn as f32).clamp(0.0, max);
                    let a = -135.0 + 270.0 * v / max;
                    Affine::rotate_about(a + 45.0, p.centre.0, p.centre.1)
                }
                _ => Affine::ID,
            };
            // only what lies on the cap (a step key's tile has the cap's colour too)
            let mut b = it.bounds();
            if p.tall > 0.0 {
                // a long cap's corners are arcs, which `bounds` takes too wide
                b = it.outline_bounds().unwrap_or(b);
            }
            let on_cap = b.2 - b.0 <= 2.1 * p.cap_r;
            let it = if cap != p.cap_rgb && on_cap {
                it.with_paints(recolour)
            } else {
                it.clone()
            };
            self.doc.draw_item(&mut t, place, &it, extra);
        }
        let mut cv = Canvas {
            buf: &mut px,
            w: cw,
            h: ch,
        };
        let at = |q: (f32, f32)| (q.0 * k - cx0 as f32, q.1 * k - cy0 as f32);
        let (ccx, ccy) = at(p.centre);
        let r = p.cap_r * k;
        if knob.is_some() {
            // the encoder's LED: a ring round its collar
            if lk.lit != 0 {
                let cr = p.collar_r * k;
                cv.glow(ccx, ccy, cr + 4.0 * k, lk.lit, 0.35);
                cv.ring(ccx, ccy, cr, cr + 1.6 * k, lk.lit, 1.0);
            }
        } else if let Some((hc, hr)) = p.hole {
            if lk.lit != 0 {
                let (hx, hy) = at(hc);
                let hr = hr * k;
                cv.glow(hx, hy, hr * 4.5, lk.lit, 0.6);
                if bright(p.cap_rgb) {
                    // a white LED on a light cap needs its hole's edge to show
                    cv.disc(hx, hy, hr + 0.6 * k, shade(p.cap_rgb, -80));
                }
                cv.disc(hx, hy, hr, lk.lit);
            }
        } else if lk.lit != 0 && lk.part < LEDS {
            cv.glow(ccx, ccy, r, lk.lit, 0.25);
        }
        if lk.part == BAR_PART {
            for (n, (&l, it)) in lk.levels.iter().zip(&p.items).enumerate() {
                let Some(b) = it.outline_bounds().filter(|_| l > 0) else {
                    continue;
                };
                let lit = leds::color(if n < BAR_WHITE { 0x00ff } else { 0x7f00 }, true);
                let a = f32::from(l) / 255.0;
                let (x, y) = at((b.0, b.1));
                let (w, h) = ((b.2 - b.0) * k, (b.3 - b.1) * k);
                cv.glow(
                    x + w / 2.0,
                    y + h / 2.0,
                    h / 2.0 + BAR_GLOW * k,
                    lit,
                    0.35 * a,
                );
                cv.rrect(x, y, w, h, w / 2.0, lerp(p.cap_rgb, lit, a));
            }
        }
        if lk.held {
            if light_face {
                let (w1, w2) = (0.5 * k, 2.2 * k);
                cv.band(ccx, ccy, r, p.tall * k, w1, w2, HELD_ON_LIGHT);
            } else {
                cv.ring(ccx, ccy, r + 0.5 * k, r + 2.2 * k, HELD, 1.0);
            }
        }
        if lk.selected {
            // the key editor's selection: a ring in the legend's colour outside the cap (or
            // the knob's collar)
            let r0 = p.collar_r.max(p.cap_r) * k + 1.5 * k;
            if light_face {
                cv.band(ccx, ccy, r0, p.tall * k, 0.0, 2.5 * k, SELECTED_ON_LIGHT);
            } else {
                cv.ring(ccx, ccy, r0, r0 + 2.5 * k, HOST_LABEL, 1.0);
            }
        }
        if let Some(h) = &lk.host {
            let px = (0.42 * r).max(6.0);
            let w = text::width(h, px) + 0.5 * px;
            let ly = ccy + p.tall * k + 0.52 * r;
            cv.rrect(
                ccx - w / 2.0,
                ly - 0.7 * px,
                w,
                1.4 * px,
                0.35 * px,
                0x0010_1010,
            );
            cv.text_centred(ccx, ly, px, h, HOST_LABEL);
        }
        px
    }
}

/// Draw the face at (`x0`, `y0`) at `k` pixels per viewBox unit ([`size_at`] gives its size).
///
/// The parts that do not change are drawn once per size and each live part once per look, on
/// this thread; a frame copies them. The picture is the same as drawing everything afresh.
pub fn draw(cv: &mut Canvas, x0: u32, y0: u32, k: f32, f: &FaceState) {
    let face = face(f.model);
    let (fw, fh) = size_at(k);
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if c.k_bits != k.to_bits() || c.model != f.model || c.base.is_empty() {
            c.k_bits = k.to_bits();
            c.model = f.model;
            c.base = face.render_base(k);
            c.cells = face
                .each()
                .map(|(i, p)| (i, cell_px(p, k, fw, fh)))
                .collect();
            c.looks.clear();
        }
        if c.looks.len() > 2048 {
            c.looks.clear();
        }
        blit(cv, x0, y0, &c.base, fw, fh);
        for n in 0..c.cells.len() {
            let (i, cell) = c.cells[n];
            let lk = look(i, f);
            if !c.looks.contains_key(&lk) {
                let px = face.render_part(&c.base, fw, cell, k, &lk);
                c.looks.insert(lk.clone(), px);
            }
            blit(cv, x0 + cell.0, y0 + cell.1, &c.looks[&lk], cell.2, cell.3);
        }
    });
}

/// [`draw`] with every part rendered now and none kept: for a picture that is drawn once.
pub fn draw_once(cv: &mut Canvas, x0: u32, y0: u32, k: f32, f: &FaceState) {
    let face = face(f.model);
    let (fw, fh) = size_at(k);
    let base = face.render_base(k);
    blit(cv, x0, y0, &base, fw, fh);
    for (i, p) in face.each() {
        let cell = cell_px(p, k, fw, fh);
        let px = face.render_part(&base, fw, cell, k, &look(i, f));
        blit(cv, x0 + cell.0, y0 + cell.1, &px, cell.2, cell.3);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ids_are_where_the_firmware_puts_the_keys() {
        let f = face(Model::OpXy);
        for (i, (id, key)) in KEY_IDS.iter().enumerate() {
            let ((cx, cy), _) = f.key_centre(i);
            // the grid: columns 26.5 units from x = 21, rows 53 units from y = 23
            let col = ((cx - 21.0) / 26.5).floor() as i32;
            let row = ((cy - 23.0) / 53.0).floor() as i32;
            let cell = BOXES
                .iter()
                .find(|b| {
                    let (x, y, w, h) = (b[1] as i32, b[2] as i32, b[3] as i32, b[4] as i32);
                    col >= x && col < x + w && row >= y && row < y + h
                })
                .unwrap_or_else(|| panic!("{id}: no cell at ({col}, {row})"));
            assert_eq!(cell[0], *key, "{id} stands on key {:#04x}'s cell", cell[0]);
        }
        // Every key index once.
        let mut seen = [false; LEDS];
        for (_, k) in KEY_IDS {
            assert!(!seen[usize::from(k)], "{k:#x} twice");
            seen[usize::from(k)] = true;
        }
        assert!(seen.iter().all(|&s| s));
        // Every key, knob and the volume found in the drawing, distinct groups.
        let groups: Vec<&str> = face(Model::OpXy)
            .doc
            .items
            .iter()
            .filter_map(|it| it.group.as_deref())
            .filter(|g| g.starts_with("key-") || g.starts_with("knob-"))
            .collect();
        for (id, _) in KEY_IDS {
            assert!(groups.contains(&id), "{id}");
        }
        assert_eq!(
            KEY_IDS.len(),
            {
                let mut g = groups.clone();
                g.sort_unstable();
                g.dedup();
                g.len()
            },
            "the drawing has exactly these key and knob ids"
        );
    }

    #[test]
    fn every_cap_centre_hits_its_key_and_every_key_has_one_target_and_led() {
        let f = face(Model::OpXy);
        let mut targets = HashMap::new();
        for i in 0..LEDS {
            let ((cx, cy), r) = f.key_centre(i);
            let want = match keys(Model::OpXy).encoder_of(i as u8) {
                Some(n) => Target::Encoder(n),
                None => Target::Key(i as u8),
            };
            assert_eq!(f.hit(cx, cy), Some(want), "key {i:#x}");
            // a point on the cap's rim too
            assert_eq!(f.hit(cx + 0.9 * r, cy), Some(want), "key {i:#x} rim");
            *targets.entry(want).or_insert(0) += 1;
            // the LED: in the cap
            let (lx, ly) = f.led_at(i);
            assert!(
                ((lx - cx).powi(2) + (ly - cy).powi(2)).sqrt() < r,
                "key {i:#x} LED"
            );
        }
        assert_eq!(targets.len(), LEDS);
        assert!(targets.values().all(|&n| n == 1));
        // The keys with an LED hole: the sound, step and piano keys.
        for i in 0..LEDS {
            let want = matches!(i, 0x0e..=0x15 | 0x1a..=0x31 | 0x38..=0x47);
            assert_eq!(f.has_hole(i), want, "key {i:#x}");
        }
        let (vx, vy) = f.volume_centre();
        assert_eq!(f.hit(vx, vy), Some(Target::Volume));
        // The glass, the grille, the body's edge: nothing.
        let (gx, gy, gw, gh) = f.lit();
        // inside the glass's border, the display's 480:222
        assert_eq!((gw, gh), (200.0, 92.5));
        assert_eq!(f.hit(gx + gw / 2.0, gy + gh / 2.0), None);
        assert_eq!(f.hit(75.0, 75.0), None);
        assert_eq!(f.hit(-5.0, 10.0), None);
        assert_eq!(f.hit(990.0, 200.0), None);
    }

    #[test]
    fn knob_drags() {
        assert!(!drag_started(4.0, -4.0, 1.0));
        assert!(drag_started(0.0, -5.0, 1.0));
        assert!(!drag_started(9.0, 0.0, 2.0));
        assert_eq!(drag_steps(0.0, -9.9, 1.0), 0);
        assert_eq!(drag_steps(0.0, -10.0, 1.0), 1);
        assert_eq!(drag_steps(0.0, 21.0, 1.0), -2);
        assert_eq!(drag_steps(20.0, 0.0, 2.0), 1);
        assert_eq!(volume_drag(0, 0.0, -135.0, 1.0), 16384);
        assert_eq!(volume_drag(0, 270.0, 0.0, 2.0), 16384);
        assert_eq!(volume_drag(0x7fff, 0.0, -10.0, 1.0), 0x7fff);
        assert_eq!(volume_drag(100, 0.0, 400.0, 1.0), 0);
        let k = keys(Model::OpXy);
        assert_eq!(k.encoder_of(0x0a), Some(1));
        assert_eq!(k.encoder_of(0x0d), Some(4));
        assert_eq!(k.encoder_of(0x0e), None);
    }

    fn render(k: f32, f: &FaceState) -> (u32, u32, Vec<u32>) {
        let (w, h) = size_at(k);
        let mut buf = vec![0u32; (w * h) as usize];
        draw(
            &mut Canvas {
                buf: &mut buf,
                w,
                h,
            },
            0,
            0,
            k,
            f,
        );
        (w, h, buf)
    }

    #[test]
    fn draw_lights_keys_and_marks_held_ones() {
        let k = 2.0;
        let mut leds = [0u16; LEDS];
        leds[0x38] = 0x00ff; // step 1, channel B: white
        leds[0x33] = 0x7f00; // PLAY, no hole: the cap tints red
        let mut pressed = [false; LEDS];
        pressed[0x21] = true; // C4
        let f = FaceState {
            model: Model::OpXy,
            leds: &leds,
            blink_on: true,
            pressed: &pressed,
            volume: 0x7fff,
            legend: None,
            selected: None,
        };
        let (w, _, buf) = render(k, &f);
        let at = |p: (f32, f32)| buf[((p.1 * k) as u32 * w + (p.0 * k) as u32) as usize];
        let face = face(Model::OpXy);
        assert_eq!(at(face.led_at(0x38)), 0x00ff_ffff);
        // PLAY's cap is reddish beside its icon
        let ((px, py), r) = face.key_centre(0x33);
        let c = at((px - 0.7 * r, py));
        assert!((c >> 16) & 0xff > (c & 0xff) + 0x10, "{c:06x}");
        // The encoders carry no mark: their caps are one colour all round.
        for i in 0x0a..=0x0d {
            let ((ex, ey), r) = face.key_centre(i);
            for n in 0..24 {
                let (s, c) = (n as f32 * std::f32::consts::TAU / 24.0).sin_cos();
                let q = at((ex + 0.66 * r * s, ey - 0.66 * r * c));
                assert_eq!(q, at((ex, ey)), "encoder {i:#x} at {n}");
            }
        }
        // C4 held: the white ring just outside its cap
        let ((hx, hy), r) = face.key_centre(0x21);
        assert_eq!(at((hx, hy - r - 0.7)), HELD);
        // The glass is the drawing's, empty.
        let (gx, gy, _, _) = face.lit();
        assert_eq!(at((gx + 5.0, gy + 5.0)), 0x0005_0506);
    }

    #[test]
    fn the_caches_change_nothing() {
        let mut leds = [0u16; LEDS];
        let mut pressed = [false; LEDS];
        for i in (0..LEDS).step_by(5) {
            leds[i] = 0x7f00 | (i as u16 * 7);
            pressed[(i + 2) % LEDS] = true;
        }
        let (no_leds, no_keys) = ([0u16; LEDS], [false; LEDS]);
        let legend: Vec<String> = (0..LEDS).map(|i| format!("K{i}")).collect();
        let busy = FaceState {
            model: Model::OpXy,
            leds: &leds,
            blink_on: true,
            pressed: &pressed,
            volume: 0x2000,
            legend: None,
            selected: None,
        };
        let idle = FaceState {
            model: Model::OpXy,
            leds: &no_leds,
            pressed: &no_keys,
            ..busy
        };
        let states = [
            idle,
            busy,
            FaceState {
                legend: Some(&legend),
                ..busy
            },
            FaceState {
                blink_on: false,
                ..busy
            },
            idle,
        ];
        for k in [0.8f32, 1.0, 1.37] {
            for (n, f) in states.iter().enumerate() {
                let (fw, fh) = size_at(k);
                let (w, h) = (fw + 7, fh + 5);
                let mut a = vec![0x0012_3456u32; (w * h) as usize];
                let mut b = a.clone();
                draw(&mut Canvas { buf: &mut a, w, h }, 3, 2, k, f);
                draw_once(&mut Canvas { buf: &mut b, w, h }, 3, 2, k, f);
                let diff = (0..a.len()).filter(|&i| a[i] != b[i]).count();
                assert_eq!(diff, 0, "k {k} state {n}");
            }
        }
    }

    /// The face of the fake platform's first frame (no LEDs, no keys, volume full) at `k`
    /// against the golden `docs/ui/golden/NAME` (our drawing). `EMU_XY_BLESS=1` rewrites the file
    /// instead; the comparison is exact.
    fn golden(model: Model, k: f32, name: &str) {
        let leds = [0u16; LEDS];
        let pressed = [false; LEDS];
        let f = FaceState {
            model,
            leds: &leds,
            blink_on: true,
            pressed: &pressed,
            volume: 0x7fff,
            legend: None,
            selected: None,
        };
        let (w, h, buf) = render(k, &f);
        let png = crate::png::encode_deflated(w, h, &buf);
        // under docs/ui/: the one place the repository keeps pictures of the UI
        let path = format!("{}/../../docs/ui/golden/{name}", env!("CARGO_MANIFEST_DIR"));
        if std::env::var_os("EMU_XY_BLESS").is_some() {
            std::fs::write(&path, &png).expect("write the golden");
        }
        let want = std::fs::read(&path).expect("the golden (EMU_XY_BLESS=1 writes it)");
        assert!(png == want, "the face differs from {path}");
    }

    #[test]
    fn golden_face_at_scale_1() {
        golden(Model::OpXy, 1.0, "face-s1.png");
    }

    #[test]
    fn golden_face_at_scale_2() {
        golden(Model::OpXy, 2.0, "face-s2.png");
    }

    #[test]
    fn golden_op1_field_face_at_scale_1() {
        golden(Model::Op1Field, 1.0, "face-op-1-field-s1.png");
    }

    #[test]
    fn the_op1_fields_keys_are_where_they_are_drawn() {
        let f = face(Model::Op1Field);
        let k = keys(Model::Op1Field);
        assert_eq!(f.lit(), face(Model::OpXy).lit(), "one layout for both");
        // the drawing has these keys and no other
        let mut groups: Vec<&str> = (f.doc.items.iter())
            .filter_map(|it| it.group.as_deref())
            .filter(|g| g.starts_with("key-") || g.starts_with("knob-"))
            .collect();
        groups.sort_unstable();
        groups.dedup();
        let mut ids: Vec<&str> = OP1F_KEY_IDS.iter().map(|i| i.0).collect();
        ids.sort_unstable();
        assert_eq!(groups, ids);
        for i in 0..k.count {
            let p = &f.parts[usize::from(i)];
            let want = k.encoder_of(i).map_or(Target::Key(i), Target::Encoder);
            // the cap's middle, both its ends, its right edge
            for (dx, dy) in [(0.0, 0.0), (0.0, p.tall), (0.0, -p.tall), (0.9, 0.0)] {
                let (x, y) = (p.centre.0 + dx * p.cap_r, p.centre.1 + dy);
                assert_eq!(f.hit(x, y), Some(want), "key {i:#x}");
            }
        }
        // the notes go up from left to right, the black keys above the white ones
        let at = |n: u8| f.key_centre(usize::from(n)).0;
        for w in k.notes.windows(2) {
            assert!(at(w[0]).0 < at(w[1]).0, "{w:x?}");
        }
        for &n in k.notes {
            let white = !k.labels[usize::from(n)].contains('#');
            assert_eq!(f.parts[usize::from(n)].tall > 0.0, white, "{n:#x}");
            assert_eq!(at(n).1 > 240.0, white, "{n:#x}");
        }
        let (x, y) = f.volume_centre();
        assert_eq!(f.hit(x, y), Some(Target::Volume));
        assert_eq!(f.hit(75.0, 75.0), None);
    }

    #[test]
    fn the_op1_fields_bar_fills_from_the_bottom_white_then_red() {
        let k = 4.0;
        let mut pressed = [false; LEDS];
        pressed[0x27] = true;
        let mut leds = [0u16; LEDS];
        leds[..12].fill(255);
        let f = FaceState {
            model: Model::Op1Field,
            leds: &leds,
            blink_on: true,
            pressed: &pressed,
            volume: 0,
            legend: None,
            selected: Some(0x35),
        };
        let (w, h, buf) = render(k, &f);
        let index = |x: f32, y: f32| ((y * k) as u32 * w + (x * k) as u32) as usize;
        let at = |x: f32, y: f32| buf[index(x, y)];
        // the strip at the right of the case, its LEDs' middles from the bottom
        let middle = |n: usize| (951.7, 184.3 - 4.473 * n as f32);
        let dark = render(
            k,
            &FaceState {
                leds: &[0; LEDS],
                ..f
            },
        )
        .2;
        for n in 0..BAR {
            let (x, y) = middle(n);
            let c = at(x, y);
            match n {
                0..=9 => assert_eq!(c, 0x00ff_ffff, "{n}"),
                10 | 11 => assert!(c >> 16 > 0xf0 && c & 0xffff == 0, "{n} is red: {c:06x}"),
                _ => assert_eq!(c, dark[index(x, y)], "{n} is off"),
            }
        }
        // a held long key drops its cap a shade; its neighbor does not
        let cap = face(Model::Op1Field).parts[0x27].cap_rgb;
        let middle_of = |i: usize| face(Model::Op1Field).key_centre(i).0;
        let (held, idle) = (middle_of(0x27), middle_of(0x28));
        assert_eq!(at(held.0, held.1), shade(cap, -16));
        assert_eq!(at(idle.0, idle.1), cap);
        // a held key's ring goes all the way round its long cap
        let ((kx, ky), kr) = face(Model::Op1Field).key_centre(0x27);
        assert_eq!(at(kx - kr - 1.3, ky), HELD_ON_LIGHT);
        assert_eq!(at(kx - kr - 1.3, ky + 20.0), HELD_ON_LIGHT);
        let mut direct = vec![0u32; buf.len()];
        let mut cv = Canvas {
            buf: &mut direct,
            w,
            h,
        };
        draw_once(&mut cv, 0, 0, k, &f);
        assert!(direct == buf, "the caches change nothing");
        // no key's rings are cut off by its cell
        for p in &face(Model::Op1Field).parts {
            let r = p.collar_r.max(p.cap_r) + 4.0;
            let (x, y, b) = (p.centre.0, p.centre.1, p.bounds);
            assert!(b.0 <= x - r && b.2 >= x + r, "{:?}", p.centre);
            assert!(b.1 <= y - r - p.tall && b.3 >= y + r + p.tall);
        }
        // the other face at the same scale is drawn afresh
        let xy = FaceState {
            model: Model::OpXy,
            ..f
        };
        assert!(render(k, &xy).2 != buf);
        assert!(render(k, &f).2 == buf);
    }
}
