//! The device face: our own drawing of the OP-XY (`assets/op-xy.svg`, `docs/frontend.md`
//! for its provenance), drawn by [`crate::svg`] at whatever size the window gives it, with the
//! live parts on top: each key's LED and held look, the encoders' pointers and LEDs, the volume
//! knob's position, the host-key legend. Drawn and hit-tested here, independent of the window library.
//!
//! The drawing's units are its `viewBox` (1000 × 364); the window places it at `k` pixels per
//! unit ([`size_at`]). Everything that does not change (the body, the tiles, the grille, the
//! glass) is rasterised once per size into a cached layer; each key, knob and the volume knob is
//! a cell of its own, rasterised once per look (LED colour, held, legend, turn) over that layer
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
//! **LEDs.** LED i is key i ([`crate::leds`]). A key with an LED hole in the drawing (the sound,
//! step and piano keys: a small circle near the top of the cap) lights the hole in the LED's
//! colour with a soft glow; the others tint their cap toward it. An encoder's LED lights a ring
//! round its collar.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::OnceLock;

use crate::keymap::control_spec;
use crate::leds::{self, LEDS};
use crate::svg::{Affine, Doc, Item, Paint, Place, Target as SvgTarget};
use crate::text;

/// The drawing.
pub const DRAWING: &str = include_str!("../assets/op-xy.svg");

/// The drawing's size, viewBox units.
pub const VIEW_W: f32 = 1000.0;
/// Its height.
pub const VIEW_H: f32 = 364.0;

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

/// The first encoder click key (E1); E1-E4 are 0x0a-0x0d.
pub const KEY_E1: u8 = 0x0a;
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

const HELD: u32 = 0x00f0_f0f0;
/// What the face's layer has round the drawing (the window's background).
pub const BACKDROP: u32 = 0x000b_0b0c;
const HOST_LABEL: u32 = 0x00ff_d060;

/// What the mouse is over.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Target {
    /// An OP-XY key (not an encoder click: those are [`Target::Encoder`]).
    Key(u8),
    /// Encoder 1-4 (its knob: a click presses it, a drag or the wheel turns it).
    Encoder(u8),
    /// The volume knob (a drag or the wheel turns it).
    Volume,
}

/// The encoder (1-4) whose click key is `key`.
pub fn encoder_of(key: u8) -> Option<u8> {
    (KEY_E1..KEY_E1 + 4)
        .contains(&key)
        .then(|| key - KEY_E1 + 1)
}

/// One live part of the face: a key, a knob or the volume knob.
#[derive(Clone, Debug)]
struct Part {
    /// The drawing's items of its group.
    items: Vec<Item>,
    /// Its centre and the cap's radius, viewBox units.
    centre: (f32, f32),
    cap_r: f32,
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
    doc: Doc,
    /// The items that never change.
    background: Vec<Item>,
    /// Parts by key index; index [`LEDS`] is the volume knob.
    parts: Vec<Part>,
    /// The lit area of the screen (x, y, w, h), viewBox units.
    lit: (f32, f32, f32, f32),
}

/// The face (parsed once; the drawing is embedded and tested, so this does not fail).
pub fn face() -> &'static Face {
    static FACE: OnceLock<Face> = OnceLock::new();
    FACE.get_or_init(|| Face::new(DRAWING).expect("the embedded drawing loads"))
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
    /// Parse a drawing and find its parts.
    pub fn new(src: &str) -> Result<Face, String> {
        let doc = Doc::parse(src)?;
        if doc.view_box != (0.0, 0.0, VIEW_W, VIEW_H) {
            return Err(format!("the drawing's viewBox is {:?}", doc.view_box));
        }
        let mut parts = Vec::with_capacity(LEDS + 1);
        for (i, (id, key)) in KEY_IDS.iter().enumerate() {
            if usize::from(*key) != i {
                return Err(format!("KEY_IDS is not in key order at {id}"));
            }
            parts.push(group_part(&doc, id)?);
        }
        parts.push(group_part(&doc, "volume")?);
        let live: Vec<&str> = KEY_IDS
            .iter()
            .map(|(id, _)| *id)
            .chain(["volume"])
            .collect();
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
            doc,
            background,
            parts,
            lit,
        })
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
        self.parts[LEDS].centre
    }

    /// What is at (`x`, `y`) in viewBox units.
    pub fn hit(&self, x: f32, y: f32) -> Option<Target> {
        let d = |c: (f32, f32)| ((x - c.0) * (x - c.0) + (y - c.1) * (y - c.1)).sqrt();
        if d(self.volume_centre()) <= KEY_HIT_R {
            return Some(Target::Volume);
        }
        (0..LEDS)
            .find(|&i| {
                let r = if encoder_of(i as u8).is_some() {
                    KNOB_HIT_R
                } else {
                    KEY_HIT_R
                };
                d(self.parts[i].centre) <= r
            })
            .map(|i| match encoder_of(i as u8) {
                Some(n) => Target::Encoder(n),
                None => Target::Key(i as u8),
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
    /// LED values.
    pub leds: &'a [u16; LEDS],
    /// The front end's blink phase.
    pub blink_on: bool,
    /// Keys held from the keyboard or the mouse.
    pub pressed: &'a [bool; LEDS],
    /// The volume control's position (0..0x7fff), the volume knob's angle.
    pub volume: u16,
    /// Encoder turns sent from this window, for the knobs' pointers.
    pub turns: [i32; 4],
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
    /// An encoder's pointer (24 a turn), or the volume.
    turn: i32,
    /// Selected in the key editor.
    selected: bool,
}

fn look(i: usize, f: &FaceState) -> Look {
    if i == LEDS {
        return Look {
            part: i,
            lit: 0,
            held: false,
            host: None,
            turn: i32::from(f.volume),
            selected: f.selected == Some(i),
        };
    }
    Look {
        part: i,
        lit: leds::color(f.leds[i], f.blink_on),
        held: f.pressed[i],
        host: f
            .legend
            .and_then(|l| l.get(i))
            .filter(|h| !h.is_empty())
            .cloned(),
        turn: encoder_of(i as u8).map_or(0, |n| f.turns[usize::from(n - 1)].rem_euclid(24)),
        selected: f.selected == Some(i),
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
    k_bits: u32,
    base: Vec<u32>,
    cells: Vec<(u32, u32, u32, u32)>,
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
        let p = &self.parts[lk.part];
        let place = Place {
            k,
            x: -(cx0 as f32),
            y: -(cy0 as f32),
        };
        let knob = encoder_of(lk.part as u8).filter(|_| lk.part < LEDS);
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
            let b = it.bounds();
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
        if let Some(n) = knob {
            // the encoder's LED: a ring round its collar
            if lk.lit != 0 {
                let cr = p.collar_r * k;
                cv.glow(ccx, ccy, cr + 4.0 * k, lk.lit, 0.35);
                cv.ring(ccx, ccy, cr, cr + 1.6 * k, lk.lit, 1.0);
            }
            // the pointer: 24 positions a turn, on the cap
            let (s, c) = crate::svg::sin_cos(f64::from(lk.turn) * std::f64::consts::TAU / 24.0);
            let dot = if bright(p.cap_rgb) {
                0x0030_3236
            } else {
                0x00d0_d2d4
            };
            let _ = n;
            cv.disc(ccx + 0.66 * r * s, ccy - 0.66 * r * c, 1.6 * k, dot);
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
        if lk.held {
            cv.ring(ccx, ccy, r + 0.5 * k, r + 2.2 * k, HELD, 1.0);
        }
        if lk.selected {
            // the key editor's selection: a ring in the legend's colour outside the cap (or
            // the knob's collar)
            let r0 = p.collar_r.max(p.cap_r) * k + 1.5 * k;
            cv.ring(ccx, ccy, r0, r0 + 2.5 * k, HOST_LABEL, 1.0);
        }
        if let Some(h) = &lk.host {
            let px = (0.42 * r).max(6.0);
            let w = text::width(h, px) + 0.5 * px;
            let ly = ccy + 0.52 * r;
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
    let face = face();
    let (fw, fh) = size_at(k);
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        if c.k_bits != k.to_bits() || c.base.is_empty() {
            c.k_bits = k.to_bits();
            c.base = face.render_base(k);
            c.cells = face.parts.iter().map(|p| cell_px(p, k, fw, fh)).collect();
            c.looks.clear();
        }
        if c.looks.len() > 2048 {
            c.looks.clear();
        }
        blit(cv, x0, y0, &c.base, fw, fh);
        for i in 0..=LEDS {
            let lk = look(i, f);
            let cell = c.cells[i];
            if !c.looks.contains_key(&lk) {
                let px = face.render_part(&c.base, fw, cell, k, &lk);
                c.looks.insert(lk.clone(), px);
            }
            blit(cv, x0 + cell.0, y0 + cell.1, &c.looks[&lk], cell.2, cell.3);
        }
    });
}

/// Draw the face afresh, every part rendered now (for the test that the caches change nothing).
#[cfg(test)]
fn draw_direct(cv: &mut Canvas, x0: u32, y0: u32, k: f32, f: &FaceState) {
    let face = face();
    let (fw, fh) = size_at(k);
    let base = face.render_base(k);
    blit(cv, x0, y0, &base, fw, fh);
    for i in 0..=LEDS {
        let cell = cell_px(&face.parts[i], k, fw, fh);
        let px = face.render_part(&base, fw, cell, k, &look(i, f));
        blit(cv, x0 + cell.0, y0 + cell.1, &px, cell.2, cell.3);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ids_are_where_the_firmware_puts_the_keys() {
        let f = face();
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
        let groups: Vec<&str> = face()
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
        let f = face();
        let mut targets = HashMap::new();
        for i in 0..LEDS {
            let ((cx, cy), r) = f.key_centre(i);
            let want = match encoder_of(i as u8) {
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
        assert_eq!(encoder_of(0x0a), Some(1));
        assert_eq!(encoder_of(0x0d), Some(4));
        assert_eq!(encoder_of(0x0e), None);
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
            leds: &leds,
            blink_on: true,
            pressed: &pressed,
            volume: 0x7fff,
            turns: [0; 4],
            legend: None,
            selected: None,
        };
        let (w, _, buf) = render(k, &f);
        let at = |p: (f32, f32)| buf[((p.1 * k) as u32 * w + (p.0 * k) as u32) as usize];
        let face = face();
        assert_eq!(at(face.led_at(0x38)), 0x00ff_ffff);
        // PLAY's cap is reddish beside its icon
        let ((px, py), r) = face.key_centre(0x33);
        let c = at((px - 0.7 * r, py));
        assert!((c >> 16) & 0xff > (c & 0xff) + 0x10, "{c:06x}");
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
            leds: &leds,
            blink_on: true,
            pressed: &pressed,
            volume: 0x2000,
            turns: [1, -3, 30, 0],
            legend: None,
            selected: None,
        };
        let idle = FaceState {
            leds: &no_leds,
            pressed: &no_keys,
            turns: [0; 4],
            ..busy
        };
        let states = [
            idle,
            busy,
            FaceState {
                turns: [2, -3, 30, 5],
                ..busy
            },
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
                draw_direct(&mut Canvas { buf: &mut b, w, h }, 3, 2, k, f);
                let diff = (0..a.len()).filter(|&i| a[i] != b[i]).count();
                assert_eq!(diff, 0, "k {k} state {n}");
            }
        }
    }

    /// The face of the fake platform's first frame (no LEDs, no keys, volume full) at `k`
    /// against the golden `docs/ui/golden/NAME` (our drawing). `EMU_XY_BLESS=1` rewrites the file
    /// instead; the comparison is exact.
    fn golden(k: f32, name: &str) {
        let leds = [0u16; LEDS];
        let pressed = [false; LEDS];
        let f = FaceState {
            leds: &leds,
            blink_on: true,
            pressed: &pressed,
            volume: 0x7fff,
            turns: [0; 4],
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
        golden(1.0, "face-s1.png");
    }

    #[test]
    fn golden_face_at_scale_2() {
        golden(2.0, "face-s2.png");
    }
}
