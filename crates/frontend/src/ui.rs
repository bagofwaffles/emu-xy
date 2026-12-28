//! The window's layout, the panel's model and the hotkeys, independent of the window library
//! so they can be tested without opening a window (the egui side is `crate::gui`).
//!
//! The window's column (at the top, the panel under it: `crate::gui::window`) holds the device
//! face ([`crate::face`]), centred on its background with a margin ([`STAGE_MARGIN`]), its glass showing the display, and under it,
//! when shown, the display enlarged (landscape, or the raw portrait GRAM after Ctrl+O) at the
//! zoom set ([`DisplayZoom`]: off by default, 1x, 1.5x or 2x). The rule ([`layout`]): the
//! panel's least height and, when shown, the enlarged display's room at 1x with a gap
//! ([`DISPLAY_GAP`]) above and below it are reserved first, and the face is fitted to the
//! window's width and the height left (down to [`MIN_K`]), then brought down to a scale that
//! draws the display in the glass without filtering: 2:1, 1:1 or 1:2 ([`snap_k`]; the starting
//! window draws it 1:1 on a 2x screen, [`default_face_w`]). The enlarged display then takes the
//! zoom set, or the largest lower one that fits (less a gap each side) under the face, or a fit
//! below 1x when not even 1x fits (`view::fit_in`), centred. A click on the enlarged display
//! reaches nothing.
//!
//! The panel's content is a model: sections of rows ([`Panel`], [`Section`], [`Row`]) built from
//! what the emulator published ([`panel_with`]), which `crate::gui::panel` draws.
//!
//! Points and pixels. The window is sized in points; the [`Layout`] and the face's picture are
//! in device pixels, points times the screen's density ([`Geometry::density`]: 1 on an ordinary
//! screen, 2 on a Retina one), so that on a 2x screen one texel of the face is one device pixel.
//! Every length that is "pixels at UI scale 1" below is points: it is multiplied by the UI scale
//! and the density.

use crate::face::{self, Target};
use crate::keymap::{control_spec, KeyMap};
use crate::meter::{Level, MeterView};
use crate::metrics::{self, CoreRun, Monitor};
use crate::platform::power_mode_name;
use crate::runner::Status;
use crate::view::{fit_in, screen_size, Orientation, UI_H, UI_W};

/// The width of one of the panel's columns at UI scale 1, points: the panel under the face
/// lays its sections out in as many columns of about this (nine tenths of it at least) as
/// fit; three under the default face.
pub const PANEL_W: u32 = 420;
/// The panel's starting height under the face at UI scale 1, points.
pub const PANEL_H: u32 = 278;
/// The panel's least height under the face at UI scale 1, points: a short window shrinks the
/// face before the panel goes below it.
pub const PANEL_MIN_H: u32 = 160;
/// The gap above and below the enlarged display (and beside it), points at UI scale 1.
pub const DISPLAY_GAP: u32 = 8;
/// The room round the device on its background, points: what a window opens with, and the most
/// above and below it while the panel is shown. It gives way before the device gets smaller.
pub const STAGE_MARGIN: u32 = 26;
/// What is left of it round a device drawn as large as fits (one below 1:2, [`snap_k`], which
/// has no size that it would lose by a margin).
pub const STAGE_LEAST: u32 = 8;
/// The usable screen height a starting window keeps within, points at UI scale 1 (the window
/// opens before it knows the screen's size): about a laptop's.
pub const SCREEN_H: u32 = 1000;
/// The face's scale is kept at least this (points per drawing unit).
pub const MIN_K: f32 = 0.3;
/// The densities the window draws at (device pixels per point).
pub const MAX_DENSITY: u32 = 3;
/// Each core's "where" list shows at least this many entries, and more as the panel's height
/// allows, up to [`WHERE_MAX`].
pub const WHERE_MIN: usize = 5;
/// The most "where" entries per core (the profile supplies this many: `os.rs`).
pub const WHERE_MAX: usize = 24;

/// At or above this fraction of real time the speed shows green.
pub const SPEED_OK: f64 = 0.97;

pub use crate::theme::palette;
use palette::*;

/// A rectangle, pixels: x, y, w, h.
pub type Rect = (u32, u32, u32, u32);

/// The enlarged display under the face: off (the default: the face's own display is drawn
/// 1:1 when the window allows, [`snap_k`]), or at 1x (480 × 222 points), 1.5x or 2x. On a 2x
/// screen these are 2, 3 and 4 device pixels per display pixel, all drawn by pixel
/// replication; on a 1x screen 1.5x goes through the resize filter (`view::blit_resized`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DisplayZoom {
    #[default]
    Off,
    X1,
    X1_5,
    X2,
}

impl DisplayZoom {
    /// The zoom in halves: 0 (off), 2, 3 or 4.
    pub fn halves(self) -> u32 {
        match self {
            DisplayZoom::Off => 0,
            DisplayZoom::X1 => 2,
            DisplayZoom::X1_5 => 3,
            DisplayZoom::X2 => 4,
        }
    }

    fn of_halves(h: u32) -> Option<DisplayZoom> {
        Some(match h {
            2 => DisplayZoom::X1,
            3 => DisplayZoom::X1_5,
            4 => DisplayZoom::X2,
            _ => return None,
        })
    }

    /// The next of the cycle (Ctrl+Z): off, 1x, 1.5x, 2x, off.
    pub fn next(self) -> DisplayZoom {
        match self {
            DisplayZoom::Off => DisplayZoom::X1,
            DisplayZoom::X1 => DisplayZoom::X1_5,
            DisplayZoom::X1_5 => DisplayZoom::X2,
            DisplayZoom::X2 => DisplayZoom::Off,
        }
    }

    /// The display under the face shown.
    pub fn shown(self) -> bool {
        self != DisplayZoom::Off
    }

    /// `off`, `1`, `1.5` or `2`, the numbers with or without an `x` (`--display-zoom`).
    pub fn parse(s: &str) -> Option<DisplayZoom> {
        Some(match s.trim_end_matches('x') {
            "off" | "0" => DisplayZoom::Off,
            "1" => DisplayZoom::X1,
            "1.5" => DisplayZoom::X1_5,
            "2" => DisplayZoom::X2,
            _ => return None,
        })
    }

    /// As shown: `off`, `1x`, `1.5x`, `2x`.
    pub fn name(self) -> &'static str {
        match self {
            DisplayZoom::Off => "off",
            DisplayZoom::X1 => "1x",
            DisplayZoom::X1_5 => "1.5x",
            DisplayZoom::X2 => "2x",
        }
    }
}

/// What the window's picture is laid out from, besides its size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geometry {
    /// The enlarged display's view (landscape, or the raw portrait panel).
    pub orientation: Orientation,
    /// The UI scale (`--ui-scale`): the panel, its text and the gaps.
    pub ui: u32,
    /// Device pixels per point (1 to [`MAX_DENSITY`]; 1.5 on a Windows screen at 150 %).
    pub density: f32,
    /// The enlarged display's zoom set.
    pub zoom: DisplayZoom,
    /// The panel shown.
    pub panel: bool,
}

impl Geometry {
    /// UI scale 1, density 1, the default zoom, the panel shown.
    pub fn new(orientation: Orientation) -> Geometry {
        Geometry {
            orientation,
            ui: 1,
            density: 1.0,
            zoom: DisplayZoom::default(),
            panel: true,
        }
    }

    /// The density, kept in range.
    pub fn d(&self) -> f32 {
        self.density.clamp(1.0, MAX_DENSITY as f32)
    }

    /// Device pixels per point at UI scale 1: the UI scale times the density.
    pub fn unit(&self) -> f32 {
        self.ui.max(1) as f32 * self.d()
    }

    /// [`STAGE_MARGIN`] in device pixels.
    fn margin(&self) -> u32 {
        (STAGE_MARGIN as f32 * self.d()).round() as u32
    }

    /// `points` at UI scale 1 in device pixels.
    pub fn px(&self, points: u32) -> u32 {
        (points as f32 * self.unit()).round() as u32
    }
}

/// Where everything goes in the window, in device pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    /// Buffer size: the window's size in points times the density.
    pub width: u32,
    pub height: u32,
    /// The panel's scale in device pixels: the UI scale times the density.
    pub ui: f32,
    /// Device pixels per point.
    pub density: f32,
    /// The face: pixels per drawing unit, its origin and size.
    pub k: f32,
    pub face_at: (u32, u32),
    pub face_wh: (u32, u32),
    /// The display in the face's glass.
    pub screen: Rect,
    /// The display enlarged under the face, in `orientation`.
    pub display: Rect,
    /// The zoom set for it (the one shown may be lower in a small window).
    pub zoom: DisplayZoom,
    /// The panel, when shown.
    pub panel: Option<Rect>,
    /// The enlarged display's view (landscape, or the raw portrait panel).
    pub orientation: Orientation,
}

impl Layout {
    /// A position in points (the mouse's) in device pixels (this layout's).
    pub fn from_points(&self, (x, y): (f32, f32)) -> (f32, f32) {
        (x * self.density, y * self.density)
    }
}

/// A panel column's width at UI scale `ui`, points (or pixels at `ui` times the density).
pub fn panel_w(ui: u32) -> u32 {
    PANEL_W * ui.max(1)
}

/// The screen's lit area in the drawing: the same in each unit's (`face`'s tests).
fn lit() -> (f32, f32, f32, f32) {
    face::face(images::Model::default()).lit()
}

/// The face's scale, device pixels per drawing unit, at which the display in its glass is
/// drawn 1:1: one display pixel to one device pixel (480 over the lit area's width, 190
/// units: 2.4).
pub fn k_one() -> f32 {
    UI_W as f32 / lit().2
}

/// The face's scale `k` (device pixels per drawing unit, as fits the window) brought down to
/// one at which the display in the glass is drawn without filtering: 2:1, 1:1 or 1:2 of
/// [`k_one`], the largest that `k` reaches; below 1:2, `k` itself.
pub fn snap_k(k: f32) -> f32 {
    let one = k_one();
    for m in [2.0, 1.0, 0.5] {
        // a scale read back from a whole number of pixels is up to half a pixel of the face's
        // height short (0.5 / 364 units)
        if k >= one * m * (1.0 - 2e-3) {
            return one * m;
        }
    }
    k
}

/// The face's starting width (`--scale` not given), points: the width at which a 2x screen
/// draws the display in the glass 1:1 ([`k_one`] device pixels per unit, half that in points:
/// 1200). A 1x screen draws it 1:2 at this width.
pub fn default_face_w(_ui: u32) -> u32 {
    (face::VIEW_W * k_one() / 2.0).ceil() as u32
}

/// The window size, in points, that shows the face `face_w` points wide, the display under it
/// if shown (at the zoom set, or the largest lower one the face's width allows, 1x at least),
/// and the panel under them if shown ([`PANEL_H`]). The face and the display keep within
/// [`SCREEN_H`] (times the UI scale): the zoom comes down first, to 1x, then the face is made
/// smaller; the panel then takes what is left of it, [`PANEL_MIN_H`] at least. The same
/// whatever the density.
pub fn natural_size(g: &Geometry, face_w: u32) -> (u32, u32) {
    let ui = g.ui.max(1);
    let src = screen_size(g.orientation);
    let gaps = 2 * DISPLAY_GAP * ui;
    let margins = 2 * STAGE_MARGIN;
    let cap = SCREEN_H * ui;
    let shown = g.zoom.shown();
    let room = if shown { src.1 + gaps } else { 0 };
    let mut k = face_w as f32 / face::VIEW_W;
    let max_fh = cap.saturating_sub(room) as f32;
    if face::VIEW_H * k > max_fh {
        k = (max_fh / face::VIEW_H).max(MIN_K);
    }
    let (fw, fh) = face::size_at(k);
    let mut col_h = fh;
    if shown {
        let mut h = g.zoom.halves();
        while h > 2 && (src.0 * h / 2 > fw.saturating_sub(gaps) || fh + gaps + src.1 * h / 2 > cap)
        {
            h -= 1;
        }
        col_h = fh + gaps + src.1 * h / 2;
    }
    if g.panel {
        let ph = (PANEL_H * ui)
            .min(cap.saturating_sub(col_h))
            .max(PANEL_MIN_H * ui);
        (fw + margins, col_h + margins + ph)
    } else {
        (fw + margins, col_h + margins)
    }
}

/// The height the column (the device on its background, and the display under it if shown) takes
/// at the top of `size` device pixels when the panel under it keeps at least `panel_min` device
/// pixels: with the margin a window opens with, or what there is of it.
pub fn column_h(g: &Geometry, size: (u32, u32), panel_min: u32) -> u32 {
    let area = (size.0, size.1.saturating_sub(panel_min));
    let s = Stack::new(g, area);
    s.h + 2 * s.top(area.1, g.margin())
}

/// The enlarged display's size in `avail` device pixels: `src` at the zoom set if it fits,
/// else at the largest lower one of 2x, 1.5x and 1x that does, else a fit below 1x
/// (`view::fit_in`: the largest whole number of device pixels, or below one). Nothing without
/// room.
fn display_size(avail: (u32, u32), src: (u32, u32), d: f32, zoom: DisplayZoom) -> (u32, u32) {
    if avail.0 == 0 || avail.1 == 0 || !zoom.shown() {
        return (0, 0);
    }
    for h in (2..=zoom.halves()).rev() {
        let z = |n: u32| ((n * h / 2) as f32 * d).round() as u32;
        let (w, hh) = (z(src.0), z(src.1));
        if w <= avail.0 && hh <= avail.1 {
            return (w, hh);
        }
    }
    let (_, _, w, h) = fit_in(avail, src);
    (w, h)
}

/// What stands in the column, one over the other, in device pixels.
struct Stack {
    k: f32,
    face: (u32, u32),
    /// The enlarged display (nothing: not shown).
    display: (u32, u32),
    gap: u32,
    /// The height of it all.
    h: u32,
}

impl Stack {
    /// As large as fits `area`: the face over the enlarged display's room at 1x, brought down to
    /// a scale that draws the display in the glass without filtering ([`snap_k`]); then the
    /// enlarged display in what is left.
    fn new(g: &Geometry, area: (u32, u32)) -> Stack {
        let d = g.d();
        let src = screen_size(g.orientation);
        let gap = g.px(DISPLAY_GAP);
        let room = if g.zoom.shown() {
            (src.1 as f32 * d).round() as u32 + 2 * gap
        } else {
            0
        };
        let fit = |m: u32| {
            let (w, h) = (area.0.saturating_sub(m), area.1.saturating_sub(room + m));
            (w as f32 / face::VIEW_W).min(h as f32 / face::VIEW_H)
        };
        let snapped = snap_k(fit(0));
        let k = if snapped >= k_one() * 0.5 {
            snapped
        } else {
            fit(2 * (STAGE_LEAST as f32 * d).round() as u32)
        }
        .max(MIN_K * d);
        let face = face::size_at(k);
        let avail = (
            area.0.saturating_sub(2 * gap),
            area.1.saturating_sub(face.1 + 2 * gap),
        );
        let display = display_size(avail, src, d, g.zoom);
        let h = face.1 + if display.1 > 0 { gap + display.1 } else { 0 };
        Stack {
            k,
            face,
            display,
            gap,
            h,
        }
    }

    /// The margin over it in a column `height` high: as much as under it, `most` at most.
    fn top(&self, height: u32, most: u32) -> u32 {
        (height.saturating_sub(self.h) / 2).min(most)
    }
}

/// The layout of a window `size` device pixels (its size in points times `g.density`).
///
/// The column at the top holds the face, centred, and under it the display enlarged in
/// `g.orientation` when shown; the panel, when shown, takes the rest of the window under the
/// column, [`PANEL_MIN_H`] at least. The face is fitted to the window's width and to the height
/// left after reserving the panel's least height and, when the display under it is shown, its
/// room at 1x and a gap ([`DISPLAY_GAP`]) above and below it, so a smaller window shrinks the
/// face (down to [`MIN_K`]) first; its scale is then brought down to one that draws the display
/// in the glass without filtering ([`snap_k`]). The display under it takes the zoom set, or the
/// largest lower one that fits the window (less a gap each side) and the height under the face
/// (less the gaps), or a fit below 1x ([`display_size`]), centred, a gap under the face. The
/// margin above and below them ([`STAGE_MARGIN`]) comes out of what the panel does not need, so
/// it goes before the face gets smaller; without the panel they are in the middle.
pub fn layout(g: &Geometry, size: (u32, u32)) -> Layout {
    let (width, height) = (size.0.max(1), size.1.max(1));
    let pmin = if g.panel { g.px(PANEL_MIN_H) } else { 0 };
    let area = (width, height.saturating_sub(pmin));
    let s = Stack::new(g, area);
    let top = s.top(area.1, if g.panel { g.margin() } else { u32::MAX });
    let (k, face_wh, (dw, dh)) = (s.k, s.face, s.display);
    let face_at = (area.0.saturating_sub(face_wh.0) / 2, top);
    let dx = area.0.saturating_sub(2 * s.gap).saturating_sub(dw) / 2;
    let display = (s.gap + dx, top + face_wh.1 + s.gap, dw, dh);
    let col_h = (s.h + 2 * top).min(height);
    let (lx, ly, lw, lh) = lit();
    // the lit area in whole pixels, rounded (at a snapped scale, `snap_k`, exactly the
    // display's size or twice or half it)
    let gx = (lx * k).round() as u32;
    let gy = (ly * k).round() as u32;
    let gw = (lw * k).round() as u32;
    let gh = (lh * k).round() as u32;
    let (ox, oy, sw, sh) = fit_in((gw, gh), (UI_W, UI_H));
    Layout {
        width,
        height,
        ui: g.unit(),
        density: g.d(),
        k,
        face_at,
        face_wh,
        screen: (face_at.0 + gx + ox, face_at.1 + gy + oy, sw, sh),
        display,
        zoom: g.zoom,
        panel: g.panel.then_some((0, col_h, width, height - col_h)),
        orientation: g.orientation,
    }
}

/// What is at window position (`x`, `y`), device pixels, on `model`'s face.
pub fn hit(l: &Layout, model: images::Model, x: f32, y: f32) -> Option<Target> {
    let (fx, fy) = (x - l.face_at.0 as f32, y - l.face_at.1 as f32);
    if fx < 0.0 || fy < 0.0 || fx >= l.face_wh.0 as f32 || fy >= l.face_wh.1 as f32 {
        return None;
    }
    face::face(model).hit(fx / l.k, fy / l.k)
}

/// The window's title: the program, the platform and the board file's name. Nothing that
/// changes while it runs (time, speed and audio are in the panel), so it is set only when the
/// platform's name changes.
pub fn title(board: Option<&str>) -> String {
    let mut t = String::from("emu-xy");
    if let Some(b) = board {
        t.push_str("  ");
        t.push_str(b);
    }
    t
}

// ---------------------------------------------------------------------------------------------
// The panel's model: sections of rows, built from what the emulation thread published.

/// One row of a section.
#[derive(Clone, Debug, PartialEq)]
pub enum Row {
    /// A label at the left and a value right-aligned, in the value's colour.
    Kv(String, String, u32),
    /// A line of text in a colour (cut with "…" to the width).
    Text(String, u32),
    /// An audio level bar ([`crate::meter`]): the channel's label and its levels, from
    /// [`LEVEL_FLOOR_DB`] to 0 dBFS.
    Level(String, Level),
    /// An oscilloscope trace of both channels (left, right), oldest first, from -1 to 1.
    Scope(Vec<[f32; 2]>),
    /// A label and a value, one or more to a line, in fixed-width cells (the debugger's
    /// registers).
    Cells(Vec<(String, String)>),
    /// A disassembly line: a mark (pc, breakpoint), the address, the instruction, its colour
    /// (the pc's line is drawn on a highlight).
    Asm(String, String, String, u32),
    /// Text in fixed-width cells (the debugger's memory rows).
    Mono(String, u32),
    /// The rewind ring against guest time (the debugger's Timeline): its checkpoints, the
    /// stops met, now; a click goes there.
    Timeline(crate::rewind::Timeline),
    Table(Table),
}

/// A table: a name for each row, and its values in columns.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Table {
    /// What it is of, and what each column of values is.
    pub head: Vec<String>,
    pub rows: Vec<Line>,
    /// How wide each column of values is, points at UI scale 1; with one column it takes what
    /// it needs.
    pub col: f32,
}

impl Table {
    /// One with a single column of values.
    fn one(name: &str, rows: Vec<Line>) -> Table {
        Table {
            head: vec![name.into(), String::new()],
            rows,
            col: 0.0,
        }
    }
}

/// A row of a [`Table`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Line {
    pub name: String,
    pub cells: Vec<Cell>,
}

/// A value in a [`Table`].
#[derive(Clone, Debug, PartialEq)]
pub enum Cell {
    Text(String, u32),
    /// Values oldest first, the full scale, and when the newest was taken (wall seconds,
    /// [`crate::metrics::Monitor::sampled_s`]): the panel slides the graph by the time since,
    /// every frame ([`crate::gui::panel::Live::now_s`]).
    Graph(Vec<f32>, f32, Option<f64>),
}

/// What a panel button does (the window acts on it).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PanelButton {
    /// Boot the machine again (Ctrl+Shift+R).
    Restart,
    /// Boot from power-on into the bootloader (Ctrl+Shift+U).
    RestartBootloader,
    /// Save the display as a PNG (Ctrl+G).
    ShotDisplay,
    /// Save the whole window as a PNG (Ctrl+Shift+G).
    ShotWindow,
    /// Start or stop the video (Ctrl+V).
    Video,
    /// The key editor on or off (Ctrl+K).
    EditKeys,
    /// The key editor: unbind the selection.
    ClearKey,
    /// The key editor: the built-in map again.
    ResetKeys,
}

/// The level bars' left end, dBFS.
pub const LEVEL_FLOOR_DB: f32 = -60.0;

/// A titled section.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Section {
    pub title: String,
    pub rows: Vec<Row>,
    /// Under the section before it, in its column.
    pub under: bool,
    /// Folded by a click on its header (the debugger's sections): `Some(true)` folded, only
    /// the header drawn; `Some(false)` open; `None` not foldable.
    pub fold: Option<bool>,
    /// How wide its column is where there is little room (0: what most take), and the widest it
    /// gets (0: any), points at UI scale 1.
    pub basis: f32,
    pub most: f32,
    /// Shown only when more is asked for.
    pub more: bool,
}

/// A section that is one table, which has its name.
fn table(t: Table, basis: f32) -> Section {
    Section {
        title: t.head[0].clone(),
        rows: vec![Row::Table(t)],
        basis,
        ..Section::default()
    }
}

fn section(title: &str, rows: Vec<Row>) -> Section {
    Section {
        title: title.to_string(),
        rows,
        ..Section::default()
    }
}

/// The panel's content.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Panel {
    pub sections: Vec<Section>,
}

/// Audio figures.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AudioReport {
    /// Device rate, Hz.
    pub rate: u32,
    /// Ring fill plus device latency, ms.
    pub latency_ms: f64,
    /// Short reads in the callback.
    pub underruns: u64,
    /// Frames dropped on a full ring.
    pub overrun_frames: u64,
}

/// The display's state for the panel.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DisplayInfo {
    /// A frame has been published.
    pub seen: bool,
    pub on: bool,
    pub sleeping: bool,
    /// The panel's TE pulses so far (frames scanned out).
    pub te_pulses: u64,
    pub madctl: u8,
    /// The enlarged display under the face: the view's size (`view::screen_size`), the size it
    /// is drawn at in device pixels (`Layout::display`), the density and the zoom set.
    pub src: (u32, u32),
    pub shown: (u32, u32),
    pub density: f32,
    pub zoom: DisplayZoom,
    /// The display in the face's glass, device pixels (`Layout::screen`'s size).
    pub glass: (u32, u32),
}

impl DisplayInfo {
    /// The enlarged display's part from the layout.
    pub fn of(mut self, l: &Layout) -> DisplayInfo {
        self.src = screen_size(l.orientation);
        self.shown = (l.display.2, l.display.3);
        self.density = l.density;
        self.zoom = l.zoom;
        self.glass = (l.screen.2, l.screen.3);
        self
    }
}

/// The display in the face's glass: `1:1, 480 x 222` when one display pixel is one device
/// pixel (`2:1` two, `1:2` half: [`snap_k`]), else the scale it is filtered to
/// (`0.38, 183 x 85`).
fn glass_text(d: &DisplayInfo) -> String {
    let (w, h) = d.glass;
    if w == 0 || h == 0 {
        return "-".into();
    }
    let r = match (w, h) {
        (w, h) if (w, h) == (UI_W, UI_H) => "1:1".to_string(),
        (w, h) if (w, h) == (2 * UI_W, 2 * UI_H) => "2:1".to_string(),
        (w, h) if (w, h) == (UI_W / 2, UI_H / 2) => "1:2".to_string(),
        (w, _) => format!("{:.2}", f64::from(w) / f64::from(UI_W)),
    };
    format!("{r}, {w} x {h}")
}

/// The enlarged display's zoom and size as shown, in points: `1.5x, 720 x 333`; the zoom set
/// when a small window shows a lower one (`1x (2x set), 480 x 222`, a fit below 1x as
/// `0.59x (1.5x set), …`); `filtered` when the device pixels are not a whole number per display
/// pixel (1.5x on a 1x screen), so the picture goes through the resize filter, not pixel
/// replication.
fn zoom_text(d: &DisplayInfo) -> String {
    let (src, shown) = (d.src, d.shown);
    if !d.zoom.shown() {
        return "off (Ctrl+Z)".into();
    }
    if src.0 == 0 || src.1 == 0 {
        return "-".into();
    }
    let dens = f64::from(d.density.max(1.0));
    let pts = (
        (f64::from(shown.0) / dens).round(),
        (f64::from(shown.1) / dens).round(),
    );
    let one = f64::from(src.0) * dens;
    let halves = (2..=4)
        .find(|&h| (f64::from(src.0 * h) * dens / 2.0).round() == f64::from(shown.0))
        .and_then(DisplayZoom::of_halves);
    let mut z = match halves {
        Some(h) => h.name().to_string(),
        None => format!("{:.2}x", f64::from(shown.0) / one),
    };
    if halves != Some(d.zoom) {
        z.push_str(&format!(" ({} set)", d.zoom.name()));
    }
    let n = shown.0 / src.0;
    let replicated = n >= 1 && shown.0 == src.0 * n && shown.1 == src.1 * n;
    let filtered = if replicated { "" } else { ", filtered" };
    format!("{z}, {} x {}{filtered}", pts.0, pts.1)
}

/// Everything the panel shows that is not the monitors' numbers.
#[derive(Clone, Copy, Debug)]
pub struct Context<'a> {
    pub status: &'a Status,
    pub audio: Option<&'a AudioReport>,
    pub midi_ins: usize,
    pub volume: u16,
    pub display: DisplayInfo,
    /// The audio meter (the level bars and the trace).
    pub meter: Option<&'a MeterView>,
}

/// The volume as shown: the knob's position as a share of its travel (control 5 over 0x7fff),
/// and the level the guest makes of it (it squares the value: `keymap::control_spec`).
pub fn volume_text(v: u16) -> String {
    let max = u32::from(control_spec(face::VOLUME).map_or(i16::MAX, |c| c.max) as u16);
    let v = u32::from(v).min(max);
    let pct = (v * 100 + max / 2) / max;
    let g = (f64::from(v) / 32768.0).powi(2);
    if g <= 0.0 {
        return format!("{pct}% (silent)");
    }
    format!("{pct}% ({:.1} dB)", 20.0 * g.log10())
}

/// The panel's sections from the status, the audio, the monitors and the display's state, with
/// [`WHERE_MIN`] places in the list of where the time goes.
pub fn panel(c: &Context, mon: &Monitor) -> Panel {
    panel_with(c, mon, WHERE_MIN)
}

fn text(v: impl Into<String>) -> Cell {
    Cell::Text(v.into(), TEXT)
}

fn row(name: impl Into<String>, cells: Vec<Cell>) -> Line {
    Line {
        name: name.into(),
        cells,
    }
}

/// A value of the window's, the only one in its row.
fn one(name: &str, v: impl Into<String>, colour: u32) -> Line {
    row(name, vec![Cell::Text(v.into(), colour)])
}

/// `t` with its first letter a capital.
pub fn capital(t: &str) -> String {
    let mut c = t.chars();
    c.next()
        .map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
}

/// What the window's foot shows of a platform's message: not the fast start's, which are for
/// the log.
pub fn foot_text(m: &str) -> String {
    let m = match m.strip_prefix("reloaded: ") {
        Some(l) if l.starts_with(FAST_START) => "reloaded",
        _ => m,
    };
    if m.starts_with(FAST_START) {
        String::new()
    } else {
        capital(m)
    }
}

const FAST_START: &str = "fast start: ";

/// A memory region's name (`bus::MemoryMap`'s) as the panel writes it.
fn region(name: &str) -> &str {
    match name {
        "l2" => "L2",
        "l1da" => "L1 data A",
        "l1db" => "L1 data B",
        "l1i" => "L1 code",
        "l1scr" => "L1 scratch",
        "ddr" => "DDR",
        _ => name,
    }
}

/// The panel's sections with `where_n` places in the list of where the time goes (blank rows for
/// those there are not, so that what is under it stays put).
pub fn panel_with(c: &Context, mon: &Monitor, where_n: usize) -> Panel {
    // the TX-6's machine shows less of itself
    let board = c.status.model.on_the_board();
    let cores = &mon.now.cores;
    let mut sections = Vec::new();
    if !cores.is_empty() {
        let processor = table(processor(mon, board), 300.0);
        if board {
            sections.push(processor);
            sections.push(table(places(mon, where_n), 250.0));
            sections.push(table(memory(mon), 250.0));
        } else {
            sections.push(Section {
                more: true,
                ..processor
            });
        }
    }
    if let Some(m) = c.meter {
        let rows = vec![
            Row::Level("L".into(), m.levels[0]),
            Row::Level("R".into(), m.levels[1]),
            Row::Scope(m.scope.clone()),
        ];
        sections.push(Section {
            basis: 180.0,
            // as wide as the panel beside the TX-6
            most: if board { 320.0 } else { 0.0 },
            ..section("Audio", rows)
        });
    }
    if !mon.now.watches.is_empty() {
        let of = mon.now.watches.iter();
        let rows = of.map(|(n, v)| one(n, v.clone(), TEXT)).collect();
        sections.push(Section {
            // a value not too far from its name
            most: 340.0,
            ..table(Table::one("Watches", rows), 200.0)
        });
    }
    let more = |t: Table| Section {
        more: true,
        ..table(t, 250.0)
    };
    if cores.iter().any(|c| c.translator.is_some()) {
        sections.push(more(translator(mon)));
    }
    sections.push(more(io(c, mon)));
    if board {
        sections.push(more(display(&c.display)));
    }
    Panel { sections }
}

fn processor(mon: &Monitor, board: bool) -> Table {
    let cores = &mon.now.cores;
    let each = |f: &dyn Fn(usize) -> Cell| (0..cores.len()).map(f).collect::<Vec<_>>();
    let dash = || "–".to_string();
    let rate = |v: Option<f64>| text(v.map_or_else(dash, metrics::rate_fixed));
    let mode = |i: usize| {
        let (mode, level) = metrics::mode_of(cores[i].ipend);
        text(match (cores[i].run, level) {
            (CoreRun::Halted, _) => "halted".to_string(),
            (CoreRun::Idle, Some(l)) => format!("idle, {mode} {}", metrics::level_name(l)),
            (CoreRun::Idle, None) => format!("idle, {mode}"),
            (_, Some(l)) => format!("{mode} {}", metrics::level_name(l)),
            (_, None) => mode.to_string(),
        })
    };
    let graph = |i: usize| {
        let load = &mon.cores[i].load_hist;
        Cell::Graph(load.values().collect(), 1.0, mon.sampled_s)
    };
    let load = |i: usize| {
        let l = mon.cores[i].load;
        text(l.map_or_else(dash, |l| format!("{:.0} %", l * 100.0)))
    };
    let mut rows = vec![
        row(format!("Load, last {} s", metrics::HISTORY_S), each(&graph)),
        row("Load", each(&load)),
        row("Guest, per second", each(&|i| rate(mon.cores[i].ips_guest))),
        row("Host, per second", each(&|i| rate(mon.cores[i].ips_host))),
    ];
    if board {
        let pc = |i: usize| text(format!("{:08x}", cores[i].pc));
        rows.push(row("Program counter", each(&pc)));
        rows.push(row("Mode", each(&mode)));
    } else {
        rows.truncate(2);
    }
    Table {
        head: heads("Processor", mon),
        rows,
        col: 84.0,
    }
}

/// A table's heads: its name, and each core's.
fn heads(name: &str, mon: &Monitor) -> Vec<String> {
    let cores = mon.now.cores.iter().map(|c| capital(&c.name));
    std::iter::once(name.to_string()).chain(cores).collect()
}

/// Where the cores spend their time: the places that took most of the last second of either.
fn places(mon: &Monitor, n: usize) -> Table {
    let cores = &mon.now.cores;
    let mut all: Vec<(String, Vec<f64>)> = Vec::new();
    for (i, core) in cores.iter().enumerate() {
        for p in core.top.iter().filter(|p| p.samples > 0) {
            let name = match p.name.as_str() {
                "(idle)" => "Idle".to_string(),
                n => format!("{n}{}", p.at),
            };
            let part = f64::from(p.samples) * 100.0 / f64::from(core.samples.max(p.samples));
            match all.iter_mut().find(|a| a.0 == name) {
                Some(a) => a.1[i] += part,
                None => {
                    let mut parts = vec![0.0; cores.len()];
                    parts[i] = part;
                    all.push((name, parts));
                }
            }
        }
    }
    let most = |a: &(String, Vec<f64>)| a.1.iter().copied().fold(0.0, f64::max);
    all.sort_by(|a, b| most(b).total_cmp(&most(a)));
    let share = |p: &f64| match *p {
        p if p <= 0.0 => Cell::Text("–".into(), DIM),
        // seen, but less than one time in a hundred
        p if p < 1.0 => text("<1 %"),
        p => text(format!("{p:.0} %")),
    };
    let mut rows: Vec<Line> = all
        .into_iter()
        .take(n)
        .map(|(name, parts)| row(name, parts.iter().map(share).collect()))
        .collect();
    rows.resize(n, Line::default());
    Table {
        head: heads("Where the time goes", mon),
        rows,
        col: 44.0,
    }
}

/// What of each memory has been written.
fn memory(mon: &Monitor) -> Table {
    let cores = &mon.now.cores;
    let mut names: Vec<(&str, u32)> = Vec::new();
    for r in cores.iter().flat_map(|c| &c.regions) {
        if !names.iter().any(|n| n.0 == r.name) {
            names.push((&r.name, r.size));
        }
    }
    let written = |core: &metrics::CoreMetrics, name: &str| match core
        .regions
        .iter()
        .find(|r| r.name == name)
    {
        Some(r) => text(r.written.map_or_else(|| "?".to_string(), metrics::bytes)),
        None => Cell::Text("–".into(), DIM),
    };
    let mut rows: Vec<Line> = names
        .into_iter()
        .map(|(name, size)| {
            let cells = cores.iter().map(|c| written(c, name)).collect();
            // `256 K`, not `256.0 K`
            let size = metrics::bytes(size.into())
                .replacen(".00", "", 1)
                .replacen(".0 ", " ", 1);
            row(format!("{}, of {size}", region(name)), cells)
        })
        .collect();
    let sp = cores.iter().map(|c| text(format!("{:08x}", c.sp)));
    rows.push(row("Stack pointer", sp.collect()));
    Table {
        head: heads("Memory written", mon),
        rows,
        col: 66.0,
    }
}

fn translator(mon: &Monitor) -> Table {
    let cores = &mon.now.cores;
    let each = |f: &dyn Fn(usize, &metrics::TranslatorFigures) -> Cell| {
        let of = cores.iter().enumerate().map(|(i, c)| match &c.translator {
            Some(t) => f(i, t),
            None => Cell::Text("–".into(), DIM),
        });
        of.collect::<Vec<_>>()
    };
    let last = |i: usize, t: &metrics::TranslatorFigures| {
        let r = &mon.cores[i];
        let busy = r.compiled_1s > 200 || r.compile_ms_1s > 50.0;
        // the time is measured only under EMU_XY_STATS
        let v = if t.compile_us > 0 {
            format!("{} in {:.1} ms", r.compiled_1s, r.compile_ms_1s)
        } else {
            r.compiled_1s.to_string()
        };
        Cell::Text(v, if busy { AMBER } else { TEXT })
    };
    let all = |_: usize, t: &metrics::TranslatorFigures| {
        text(if t.compile_us > 0 {
            format!("{} in {:.2} s", t.compiled, t.compile_us as f64 / 1e6)
        } else {
            t.compiled.to_string()
        })
    };
    // nothing looked up: no cache, or every block in the pinned tier, whose code is not kept
    // (docs/translator.md)
    let cache = |_: usize, t: &metrics::TranslatorFigures| {
        text(if t.cache_hits + t.cache_misses == 0 {
            "not used".to_string()
        } else {
            format!("{} of {}", t.cache_hits, t.cache_hits + t.cache_misses)
        })
    };
    let rows = vec![
        row("Blocks", each(&|_, t| text(t.blocks.to_string()))),
        row(
            "Host code",
            each(&|_, t| text(metrics::bytes(t.code_bytes as u64))),
        ),
        row("Compiled, last second", each(&last)),
        row("Compiled", each(&all)),
        row("Found in the code cache", each(&cache)),
        row(
            "Invalidated",
            each(&|_, t| text(t.invalidations.to_string())),
        ),
    ];
    Table {
        head: heads("Translator", mon),
        rows,
        col: 84.0,
    }
}

/// What goes in and out: the speed, the sound, the device's own figures, the inputs.
fn io(c: &Context, mon: &Monitor) -> Table {
    let s = c.status;
    let speed: Vec<f32> = mon.speed_hist.values().collect();
    let most = mon.speed_hist.max().max(1.0);
    let mut rows = vec![row(
        format!("Speed, last {} s", metrics::HISTORY_S),
        vec![Cell::Graph(speed, most, mon.sampled_s)],
    )];
    if let Some(g) = &s.gdb {
        rows.push(one("GDB", format!("{g}, it has the cores"), AMBER));
    }
    if let Some((n, oldest, bytes)) = s.rewind {
        let v = format!(
            "{n} checkpoint{} back to {:.3} s, {}",
            if n == 1 { "" } else { "s" },
            oldest as f64 / 1e9,
            metrics::bytes(bytes)
        );
        rows.push(one("Rewind", v, TEXT));
    }
    if s.model.on_the_board() {
        rows.push(one("Power", power_mode_name(s.power.mode), TEXT));
        rows.push(one("Volume", volume_text(c.volume), TEXT));
    } else {
        let b = s.power.battery;
        let v = format!("{} %, {} mA", b.charge, b.current_ma);
        rows.push(one("Battery", v, TEXT));
    }
    match c.audio {
        Some(a) => {
            let of = |n: u64| if n > 0 { AMBER } else { TEXT };
            rows.push(one("Sound", format!("{} Hz", a.rate), TEXT));
            let delay = format!("{:.0} ms", a.latency_ms);
            rows.push(one("Sound delay", delay, TEXT));
            // what is queued ahead of the device (`pacing::Cushion`), and whether the emulator
            // goes by it rather than by the clock
            let by = if s.audio_paced { ", sets the pace" } else { "" };
            let ahead = format!("{:.0} ms{by}", s.audio_fill_ms);
            rows.push(one("Sound ahead", ahead, TEXT));
            rows.push(one(
                "Gaps in the sound",
                a.underruns.to_string(),
                of(a.underruns),
            ));
            let lost = a.overrun_frames;
            rows.push(one("Sound frames lost", lost.to_string(), of(lost)));
        }
        None => rows.push(one("Sound", "off", DIM)),
    }
    let own = mon.now.io.iter();
    rows.extend(own.map(|(l, v)| one(&capital(l), v.clone(), TEXT)));
    rows.push(one("MIDI inputs", c.midi_ins.to_string(), TEXT));
    rows.push(one("Inputs applied", s.inputs.to_string(), TEXT));
    Table::one("I/O", rows)
}

fn display(d: &DisplayInfo) -> Table {
    let state = match (d.seen, d.on, d.sleeping) {
        (false, ..) => "no picture yet",
        (_, _, true) => "asleep",
        (_, false, _) => "off",
        _ => "on",
    };
    Table::one(
        "Display",
        vec![
            one("Panel", state, TEXT),
            one("Pictures scanned out", d.te_pulses.to_string(), TEXT),
            one("MADCTL", format!("{:02x}", d.madctl), TEXT),
            one("On the device", glass_text(d), TEXT),
            one("Large display", zoom_text(d), TEXT),
        ],
    )
}

/// The TX-6's help: its machine does less than the board's.
const TX6_HELP: [&str; 20] = [
    "Help: Ctrl+H hides it.",
    "On a control: the computer key for it.",
    "Click a button to press it; right-click holds it until the next click.",
    "Drag a knob up or down, or a fader along its way.",
    "Double-click a knob: its middle.",
    "Drag or scroll on the encoder to turn it; click to press, a long press holds it.",
    "Shift while dragging: finer.",
    "Click the power switch, or the main plug below the device, to change it.",
    "MIDI CCs 70-75 set the faders, 76-93 the knobs.",
    "Ctrl+D  the panel on/off",
    "Ctrl+Space  pause",
    "Ctrl+T  real-time pacing on/off",
    "Ctrl+G / Ctrl+Shift+G  screenshot of the display / the window",
    "Ctrl+V  record a video",
    "Ctrl+K  the key editor",
    "Ctrl+Shift+R  restart",
    "Ctrl+Shift+U  restart in update mode",
    "Ctrl+Q  quit",
    "What is plugged in, and which output you hear:",
    "the panel beside the device.",
];

/// The help text shown with the legend (Ctrl+H), from the live map.
pub fn help_lines(map: &KeyMap) -> Vec<String> {
    if !map.model.on_the_board() {
        return TX6_HELP.map(Into::into).to_vec();
    }
    let wheel = match map.wheel_encoder {
        0 => "nothing".to_string(),
        n => format!("encoder {n}"),
    };
    let mut v = vec![
        "Help: Ctrl+H hides it.".to_string(),
        "Yellow on a key: the computer key for it.".into(),
        "Click a key to press it, a knob to press it.".into(),
        "Drag or scroll on a knob to turn it.".into(),
        format!("Scrolling elsewhere turns {wheel}."),
        "Drag or scroll on the volume knob (top left).".into(),
    ];
    for n in 1..=4u8 {
        let ks = map.encoder_labels(n);
        if !ks.is_empty() {
            let names: Vec<_> = ks.iter().map(|(k, _)| k.as_str()).collect();
            v.push(format!("Encoder {n} keys: {}", names.join("/")));
        }
    }
    if let Some(b) = map.midi_note_base {
        v.push(format!("MIDI notes {b}-{} play F3-E5.", u32::from(b) + 23));
        v.push("MIDI CCs set controls 5-13 (volume is 5).".into());
    }
    v.extend(
        [
            "Ctrl+D  the panel on/off",
            "Ctrl+Space  pause",
            "Ctrl+T  real-time pacing on/off",
            "Ctrl+S / Ctrl+L  save / load snapshot",
            "Ctrl+R  record inputs",
            "Ctrl+P  replay the recording",
            "Ctrl+G / Ctrl+Shift+G  screenshot of the display / the window",
            "Ctrl+O  the display under the face: landscape / raw",
            "Ctrl+Z  the display under the face: off / 1x / 1.5x / 2x",
            "Ctrl+B / Ctrl+I  swap red-blue / invert",
            "Ctrl+E  the debugger (again: its command line, then close)",
            "Ctrl+N  step the debugger's core one instruction",
            "Ctrl+Q  quit (attached: detach); Escape is a key like any other",
            "Ctrl+Shift+Q  attached: stop the emulator, quit",
            "Ctrl+Shift+R  restart (an emulator that ended: start it again)",
            "Ctrl+Shift+U  restart into the bootloader",
            "Ctrl+Shift+B  reload the images, boot from reset",
            "Ctrl+V  record a video of the display with sound (again: stop)",
            "Ctrl+K  the key editor: click a key, press a computer key",
            "Resize the window to scale the face.",
        ]
        .map(String::from),
    );
    v
}

/// Window commands, on Ctrl + a key (the key is then not passed to the machine).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hotkey {
    /// Ctrl+S.
    SaveSnapshot,
    /// Ctrl+L.
    LoadSnapshot,
    /// Ctrl+R: start or stop recording.
    ToggleRecord,
    /// Ctrl+P.
    Replay,
    /// Ctrl+Space.
    TogglePause,
    /// Ctrl+T: real-time pacing on or off.
    ToggleThrottle,
    /// Ctrl+O: the display under the face, landscape or raw panel.
    CycleOrientation,
    /// Ctrl+Z: the display under the face off, or at 1x, 1.5x or 2x.
    CycleZoom,
    /// Ctrl+D: the debug panel shown or collapsed.
    TogglePanel,
    /// Ctrl+B: swap red and blue.
    SwapRb,
    /// Ctrl+I: invert colours.
    Invert,
    /// Ctrl+H: the key legend and help.
    ToggleHelp,
    /// Ctrl+G: save the display as a PNG.
    Screenshot,
    /// Ctrl+Q; a window attached to a listening emulator detaches. (Escape does not quit: it
    /// is a key like any other.)
    Quit,
    /// Ctrl+Shift+Q: as Ctrl+Q, and a window attached to a listening emulator stops it too.
    QuitEmulator,
    /// Ctrl+Shift+R: restart: boot the machine again (`runner::Command::Restart`), or start
    /// the emulator process again when it has ended (attach again when attached;
    /// `docs/frontend.md`, "Two processes").
    Restart,
    /// Ctrl+Shift+U: restart into the bootloader.
    RestartBootloader,
    /// Ctrl+V: start or stop a video of the display with the sound.
    ToggleVideo,
    /// Ctrl+K: the key editor on or off.
    ToggleKeyEditor,
    /// Ctrl+E: the debugger: open it with the command line focused, focus the command line,
    /// or close it (`docs/frontend.md`, "The debugger").
    Debugger,
    /// Ctrl+N: step the debugger's selected core one instruction.
    Step,
    /// Ctrl+Shift+B: rebuild the board from its board file and images and boot from reset
    /// (`docs/frontend.md`, "Reload and reboot").
    Reload,
    /// Ctrl+Shift+Left: back one second of guest time (`--rewind`; `docs/frontend.md`,
    /// "Rewind").
    Rewind,
}

/// The hotkey for a key name (`crate::hostkeys`) pressed with Ctrl, and Shift if `shift`: Ctrl+Shift+R,
/// Ctrl+Shift+Q, Ctrl+Shift+B and Ctrl+Shift+Left are their own, every other key the same with
/// or without Shift (Ctrl+Shift+G, the window's screenshot, is told apart by the caller).
pub fn hotkey_with(name: &str, shift: bool) -> Option<Hotkey> {
    match (name, shift) {
        ("R", true) => Some(Hotkey::Restart),
        ("U", true) => Some(Hotkey::RestartBootloader),
        ("Q", true) => Some(Hotkey::QuitEmulator),
        ("B", true) => Some(Hotkey::Reload),
        ("Left", true) => Some(Hotkey::Rewind),
        _ => hotkey(name),
    }
}

/// The hotkey for a key name (`crate::hostkeys`) pressed with Ctrl.
pub fn hotkey(name: &str) -> Option<Hotkey> {
    Some(match name {
        "S" => Hotkey::SaveSnapshot,
        "L" => Hotkey::LoadSnapshot,
        "R" => Hotkey::ToggleRecord,
        "P" => Hotkey::Replay,
        "Space" => Hotkey::TogglePause,
        "T" => Hotkey::ToggleThrottle,
        "O" => Hotkey::CycleOrientation,
        "Z" => Hotkey::CycleZoom,
        "D" => Hotkey::TogglePanel,
        "B" => Hotkey::SwapRb,
        "I" => Hotkey::Invert,
        "H" => Hotkey::ToggleHelp,
        "G" => Hotkey::Screenshot,
        "Q" => Hotkey::Quit,
        "E" => Hotkey::Debugger,
        "N" => Hotkey::Step,
        "V" => Hotkey::ToggleVideo,
        "K" => Hotkey::ToggleKeyEditor,
        _ => return None,
    })
}

/// Where a key pressed in the window goes ([`route_key`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyRoute {
    /// A window command (Ctrl held): the key goes nowhere else.
    Hotkey(Option<Hotkey>),
    /// The debugger's command line has the keyboard.
    Debugger,
    /// The key editor has it.
    Editor,
    /// The machine, through the map.
    Device,
}

/// Where a key (`crate::hostkeys` name) pressed with Ctrl (`ctrl`) and Shift (`shift`) goes, with the
/// debugger's command line focused or not and the key editor on or off. Escape is a key like
/// any other (the machine's through the map, the editor's cancel); only Ctrl+Q quits.
pub fn route_key(name: &str, ctrl: bool, shift: bool, debugger: bool, editor: bool) -> KeyRoute {
    if ctrl {
        return KeyRoute::Hotkey(hotkey_with(name, shift));
    }
    if debugger {
        return KeyRoute::Debugger;
    }
    if editor {
        return KeyRoute::Editor;
    }
    KeyRoute::Device
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::metrics::{CoreMetrics, Metrics, RegionUse, TranslatorFigures};
    use crate::view::screen_size;

    fn overlap(a: Rect, b: Rect) -> bool {
        a.0 < b.0 + b.2 && b.0 < a.0 + a.2 && a.1 < b.1 + b.3 && b.1 < a.1 + a.3
    }

    fn geo(o: Orientation, ui: u32, density: u32, zoom: DisplayZoom, panel: bool) -> Geometry {
        Geometry {
            orientation: o,
            ui,
            density: density as f32,
            zoom,
            panel,
        }
    }

    /// Both margins of a window as it opens, points.
    const M: u32 = 2 * STAGE_MARGIN;

    /// The landscape geometry at UI scale `ui`, density `d`, the default zoom.
    fn land(ui: u32, d: u32, panel: bool) -> Geometry {
        geo(Orientation::Landscape, ui, d, DisplayZoom::default(), panel)
    }

    /// A window of `pt` points at density `d`.
    fn px(pt: (u32, u32), d: u32) -> (u32, u32) {
        (pt.0 * d, pt.1 * d)
    }

    const ZOOMS: [DisplayZoom; 3] = [DisplayZoom::X1, DisplayZoom::X1_5, DisplayZoom::X2];

    /// Two cores, each with `places` places (the last two with no samples), regions, the
    /// translator, I/O and watches.
    fn busy_monitor_with(places: usize) -> Monitor {
        let core = |name: &str| CoreMetrics {
            name: name.into(),
            hz: 400_000_000,
            executed: 1,
            instructions: Some(1),
            pc: 0x8c0b_6f74,
            sp: 0x11b0_1f80,
            ipend: 0x8010,
            top: (0..places)
                .map(|i| metrics::Place {
                    name: if i == 0 {
                        "a_long_function_name_that_needs_cutting".into()
                    } else {
                        format!("f{i}")
                    },
                    at: "+0x194".into(),
                    samples: if i + 2 >= places {
                        0
                    } else {
                        500 / (i as u32 + 1)
                    },
                })
                .collect(),
            samples: 1000,
            regions: vec![RegionUse {
                name: "ddr".into(),
                base: 0x8000_0000,
                size: 0x1000_0000,
                written: Some(12 << 20),
            }],
            translator: Some(TranslatorFigures::default()),
            ..CoreMetrics::default()
        };
        let mut m = Monitor::new();
        let mm = Metrics {
            guest_ns: 5,
            cores: vec![core("master"), core("slave")],
            io: vec![("eMMC written".into(), "3 sectors".into())],
            watches: vec![("tick".into(), "00000012".into())],
        };
        m.update(0.0, &mm, Some(1.0));
        m
    }

    fn context(st: &Status) -> Context<'_> {
        Context {
            status: st,
            audio: None,
            midi_ins: 0,
            volume: 0x7fff,
            display: DisplayInfo::default(),
            meter: None,
        }
    }

    #[test]
    fn layouts_keep_face_and_panel_apart_and_the_panel_collapses() {
        for size in [
            (1496, 900),
            (1000, 400),
            (2560, 1440),
            (700, 300),
            (520, 200),
            (3000, 600),
        ] {
            for (ui, d) in [(1, 1), (2, 1), (1, 2), (2, 2), (1, 3)] {
                let l = layout(&land(ui, d, true), px(size, d));
                let size = px(size, d);
                let face: Rect = (l.face_at.0, l.face_at.1, l.face_wh.0, l.face_wh.1);
                let why = format!("{size:?} ui {ui} d {d}: {l:?}");
                // the panel under the face, the window's width, to its foot
                let p = l.panel.expect("panel");
                assert_eq!((p.0, p.2, p.1 + p.3), (0, size.0, size.1), "{why}");
                assert_eq!(p.1, (l.face_wh.1 + 2 * l.face_at.1).min(size.1), "{why}");
                assert!(l.face_at.1 <= STAGE_MARGIN * d, "{why}");
                if l.k > MIN_K * d as f32 {
                    assert!(!overlap(face, p), "{why}");
                    assert!(p.3 >= PANEL_MIN_H * ui * d, "{why}");
                }
                // the display inside the face's lit area (to the pixel it is rounded to)
                let (lx, ly, lw, lh) = lit();
                let s = l.screen;
                assert!(s.0 as f32 >= l.face_at.0 as f32 + lx * l.k - 0.5, "{why}");
                let top = l.face_at.1 as f32;
                assert!(s.1 as f32 >= top + ly * l.k - 0.5, "{why}");
                assert!((s.0 + s.2) as f32 <= l.face_at.0 as f32 + (lx + lw) * l.k + 1.0);
                assert!((s.1 + s.3) as f32 <= top + (ly + lh) * l.k + 1.0, "{why}");
                // collapsed: no panel, the face larger or the same
                let c = layout(&land(ui, d, false), size);
                assert!(c.panel.is_none());
                assert!(c.k >= l.k);
                assert!(c.face_at.0 + c.face_wh.0 <= size.0 || c.k == MIN_K * d as f32);
            }
        }
        // The natural size shows the face at the width asked and the panel under it.
        let (w, h) = natural_size(&land(1, 1, true), 900);
        assert_eq!((w, h), (900 + M, 328 + M + PANEL_H));
        // one drawn at any size takes most of the margin at its sides
        let l = layout(&land(1, 1, true), (w, h));
        assert_eq!((l.face_at.0, l.face_at.1), (STAGE_LEAST, STAGE_MARGIN));
        assert_eq!(l.face_wh.0, w - 2 * STAGE_LEAST);
        let y = l.face_wh.1 + M;
        assert_eq!(l.panel, Some((0, y, w, h - y)));
        assert_eq!(natural_size(&land(1, 1, false), 1000), (1000 + M, 364 + M));
        // with the display under the face: the face and the display at the zoom set, with
        // the gaps
        let g = DISPLAY_GAP;
        for (z, dh) in [
            (DisplayZoom::X1, UI_H),
            (DisplayZoom::X1_5, 333),
            (DisplayZoom::X2, 444),
        ] {
            let o = Orientation::Landscape;
            assert_eq!(
                natural_size(&geo(o, 1, 1, z, false), 1000),
                (1000 + M, 364 + 2 * g + dh + M)
            );
        }
        // a face too narrow for the zoom set: the largest lower zoom that fits it
        let o = Orientation::Landscape;
        assert_eq!(
            natural_size(&geo(o, 1, 1, DisplayZoom::X2, false), 900),
            (900 + M, 328 + 2 * g + 333 + M)
        );
        assert_eq!(
            natural_size(&geo(o, 1, 1, DisplayZoom::X2, false), 600),
            (600 + M, 218 + 2 * g + UI_H + M)
        );
        // the panel takes what the face and the display leave of the screen, its least
        // height at least
        assert_eq!(
            natural_size(&geo(o, 1, 1, DisplayZoom::X2, true), 1000).1,
            SCREEN_H + M
        );
        assert_eq!(
            natural_size(&geo(o, 1, 1, DisplayZoom::X2, true), 1200).1,
            437 + 2 * g + 444 + PANEL_MIN_H + M
        );
    }

    /// The face's scale is snapped so the display in the glass is drawn 2:1, 1:1 or 1:2.
    #[test]
    fn the_glass_is_drawn_at_a_whole_ratio() {
        let one = k_one();
        assert!((one - 480.0 / 200.0).abs() < 1e-6);
        assert_eq!(snap_k(10.0), 2.0 * one);
        assert_eq!(snap_k(2.0 * one - 0.1), one);
        assert_eq!(snap_k(one), one);
        assert_eq!(snap_k(one * 0.999), one, "half a pixel of rounding");
        assert_eq!(snap_k(one - 0.1), one / 2.0);
        assert_eq!(snap_k(0.9), 0.9, "below 1:2, as fits");
        // a window from 2400 to 4799 device pixels across draws it 1:1, centred
        for w in [2400, 2600, 4000, 4790] {
            let l = layout(&land(1, 2, false), (w, 2000));
            assert_eq!((l.screen.2, l.screen.3), (UI_W, UI_H), "{w}");
            assert_eq!(l.face_at.0, (w - l.face_wh.0) / 2);
        }
        let l = layout(&land(1, 2, false), (4800, 2000));
        assert_eq!((l.screen.2, l.screen.3), (2 * UI_W, 2 * UI_H));
        let l = layout(&land(1, 2, false), (2390, 2000));
        assert_eq!((l.screen.2, l.screen.3), (UI_W / 2, UI_H / 2));
        // the starting face draws it 1:1 on a 2x screen and on a 3x one, 1:2 on a 1x one
        for (d, want) in [(1, (240, 111)), (2, (480, 222)), (3, (480, 222))] {
            let g = land(1, d, true);
            let l = layout(&g, px(natural_size(&g, default_face_w(1)), d));
            assert_eq!((l.screen.2, l.screen.3), want, "d {d}");
            let info = DisplayInfo::default().of(&l);
            assert!(glass_text(&info).starts_with(if d == 1 { "1:2" } else { "1:1" }));
        }
    }

    /// The default window is the same size in points at every density: the face 1200 points
    /// wide with the panel under it; its buffer is that times the density.
    #[test]
    fn the_default_window_in_points() {
        assert_eq!(default_face_w(1), 1200);
        for d in 1..=MAX_DENSITY {
            let g = land(1, d, true);
            let size = natural_size(&g, default_face_w(1));
            assert_eq!(size, (1200 + M, 437 + M + PANEL_H), "d {d}");
            let l = layout(&g, px(size, d));
            assert_eq!((l.width, l.height), px(size, d));
            assert_eq!(l.display.2, 0, "no display under the face");
            let p = l.panel.unwrap();
            assert_eq!((p.0, p.1 + p.3, p.2), (0, l.height, l.width));
            assert_eq!(p.1, l.face_wh.1 + M * d);
        }
        assert_eq!(
            natural_size(&land(2, 1, true), default_face_w(2)),
            (1200 + M, 437 + M + 2 * PANEL_H)
        );
    }

    /// The display's rectangle at each zoom and density: the zoom set in points, centred under
    /// the face; whole device pixels per display pixel where the zoom times the density is
    /// whole.
    #[test]
    fn the_display_at_each_zoom_and_density() {
        let src = screen_size(Orientation::Landscape);
        for d in 1..=MAX_DENSITY {
            for z in ZOOMS {
                let g = geo(Orientation::Landscape, 1, d, z, true);
                let l = layout(&g, (1480 * d, 1100 * d));
                let (w, h) = (src.0 * z.halves() / 2, src.1 * z.halves() / 2);
                let gap = DISPLAY_GAP * d;
                let x = gap + (1480 * d - 2 * gap - w * d) / 2;
                let (top, foot) = (l.face_at.1, l.face_at.1 + l.face_wh.1);
                assert!(top <= STAGE_MARGIN * d, "d {d} {z:?}");
                assert_eq!(l.display, (x, foot + gap, w * d, h * d), "d {d} {z:?}");
                assert_eq!(l.panel.unwrap().1, foot + gap + h * d + top);
                let info = DisplayInfo::default().of(&l);
                let filtered = (z.halves() * d) % 2 == 1;
                assert_eq!(
                    zoom_text(&info),
                    format!(
                        "{}, {w} x {h}{}",
                        z.name(),
                        if filtered { ", filtered" } else { "" }
                    )
                );
            }
        }
        // The default: off.
        assert_eq!(DisplayZoom::default(), DisplayZoom::Off);
        let l = layout(&land(1, 2, true), (2286, 1672));
        assert_eq!(l.display.2 * l.display.3, 0);
        // A short window: the zoom set does not fit under the face, a lower one does.
        for d in [1, 2] {
            let g = geo(Orientation::Landscape, 1, d, DisplayZoom::X2, true);
            let l = layout(&g, px((1480, 700), d));
            assert_eq!((l.display.2, l.display.3), (UI_W * d, UI_H * d));
            assert_eq!(
                zoom_text(&DisplayInfo::default().of(&l)),
                "1x (2x set), 480 x 222"
            );
        }
        // Too small for 1x: a fit below it.
        let l = layout(&land(1, 2, true), (1600, 800));
        let l = Layout { ..l };
        let g = geo(Orientation::Landscape, 1, 2, DisplayZoom::X2, true);
        let l2 = layout(&g, (1600, 800));
        assert_eq!(l.display.2, 0);
        assert!(l2.display.2 < 2 * UI_W && l2.display.2 > 0, "{l2:?}");
        assert!(zoom_text(&DisplayInfo::default().of(&l2)).contains("(2x set)"));
    }

    /// The display under the face, the rule of the module doc, on every kind of window.
    #[test]
    fn the_display_goes_under_the_face() {
        let both = [Orientation::Landscape, Orientation::Panel];
        for o in both {
            let src = screen_size(o);
            for (ui, d) in [(1, 1), (2, 1), (1, 2)] {
                let u = ui * d;
                let g = DISPLAY_GAP * u;
                for z in ZOOMS {
                    for size in [
                        natural_size(&geo(o, ui, d, z, true), 900),
                        natural_size(&geo(o, ui, d, z, false), 900),
                        (800 * ui, 500 * ui),
                        (520, 200),
                        (1500 * ui, 1400 * ui),
                        (3000 * ui, 900 * ui),
                        (1000 * ui, 400 * ui),
                        (1, 1),
                    ] {
                        for panel in [true, false] {
                            let l = layout(&geo(o, ui, d, z, panel), px(size, d));
                            let area_h = if panel {
                                l.height.saturating_sub(PANEL_MIN_H * u)
                            } else {
                                l.height
                            };
                            let r = l.display;
                            let why = format!("{o:?} ui {ui} d {d} {z:?} {size:?} {panel}: {l:?}");
                            // under the face, above the panel
                            assert!(r.1 >= l.face_wh.1 + g || l.height < 3 * g, "{why}");
                            if let Some(p) = l.panel.filter(|_| r.2 > 0) {
                                assert!(!overlap(r, p), "{why}");
                            }
                            let avail = (
                                l.width.saturating_sub(2 * g),
                                area_h.saturating_sub(l.face_wh.1 + 2 * g),
                            );
                            assert!(r.2 <= avail.0 && r.3 <= avail.1, "{why}");
                            assert_eq!(r.0, g + (avail.0 - r.2) / 2, "{why}");
                            // never above the zoom set; at a half zoom when 1x fits
                            assert!(r.2 * 2 <= src.0 * z.halves() * d, "{why}");
                            if avail.0 >= src.0 * d && avail.1 >= src.1 * d {
                                let h = r.2 * 2 / (src.0 * d);
                                assert_eq!(
                                    (r.2 * 2, r.3 * 2),
                                    (src.0 * h * d, src.1 * h * d),
                                    "{why}"
                                );
                                // the largest that fits
                                if h < z.halves() {
                                    let up = (src.0 * (h + 1) * d / 2, src.1 * (h + 1) * d / 2);
                                    assert!(up.0 > avail.0 || up.1 > avail.1, "{why}");
                                }
                            }
                            // the face gives way first: it never takes the room the display
                            // needs at 1x, unless it is at its smallest
                            let room = area_h.saturating_sub(src.1 * d + 2 * g);
                            assert!(l.face_wh.1 <= room + 1 || l.k == MIN_K * d as f32, "{why}");
                            // a click on the enlarged picture reaches nothing
                            let (cx, cy) = (r.0 as f32 + r.2 as f32 / 2.0, r.1 as f32 + 1.0);
                            if r.1 >= l.face_wh.1 {
                                assert_eq!(hit(&l, images::Model::OpXy, cx, cy), None, "{why}");
                            }
                        }
                    }
                }
            }
        }
        // Short and wide: the face shrinks to leave the display its 1x.
        let g = geo(Orientation::Landscape, 1, 1, DisplayZoom::X2, true);
        let l = layout(&g, (3000, 600));
        assert_eq!((l.display.2, l.display.3), (UI_W, UI_H));
        assert!(l.face_wh.1 + 2 * DISPLAY_GAP + UI_H + PANEL_MIN_H <= 600);
        // The raw portrait view takes 480 rows: the face is fitted around it.
        let g = geo(Orientation::Panel, 1, 1, DisplayZoom::X1, true);
        let l = layout(&g, natural_size(&g, 900));
        assert_eq!((l.display.2, l.display.3), (UI_H, UI_W));
        // A default window is never taller than the assumed screen: the face shrinks.
        let g = geo(Orientation::Landscape, 1, 1, DisplayZoom::X2, false);
        let (_, h) = natural_size(&g, 3000);
        assert!(h <= SCREEN_H + M, "{h}");
        // laid out, the face snaps down to draw its glass 1:2, which leaves the display 2x
        let l = layout(&g, (3000, h));
        assert_eq!((l.screen.2, l.screen.3), (UI_W / 2, UI_H / 2));
        assert_eq!((l.display.2, l.display.3), (2 * UI_W, 2 * UI_H));
    }

    /// A key's centre, and a point a few pixels off it, hit that key at every density (the
    /// face's scale is snapped in device pixels, so it is not the same in points at each).
    #[test]
    fn hits_through_the_window() {
        for model in [images::Model::OpXy, images::Model::Op1Field] {
            hits_on(model);
        }
    }

    fn hits_on(model: images::Model) {
        let (face, keys) = (face::face(model), crate::keymap::keys(model));
        let hit = |l: &Layout, x: f32, y: f32| hit(l, model, x, y);
        for (size, panel) in [
            ((1496, 900), true),
            ((1000, 364), false),
            ((2400, 1000), true),
            ((1143, 836), true),
            ((1200, 860), true),
        ] {
            for d in 1..=MAX_DENSITY {
                let l = layout(&land(1, d, panel), px(size, d));
                let at =
                    |x: f32, y: f32| (l.face_at.0 as f32 + x * l.k, l.face_at.1 as f32 + y * l.k);
                for i in 0..keys.count {
                    let want = keys.encoder_of(i).map_or(Target::Key(i), Target::Encoder);
                    let ((cx, cy), _) = face.key_centre(usize::from(i));
                    let (x, y) = at(cx, cy);
                    assert_eq!(hit(&l, x, y), Some(want), "key {i} {size:?} d {d}");
                    let off = 3.0 * d as f32;
                    assert_eq!(hit(&l, x + off, y - off), Some(want), "key {i} {size:?}");
                    // from points: the same place
                    let (px_, py_) = l.from_points((x / d as f32, y / d as f32));
                    assert_eq!(hit(&l, px_, py_), Some(want));
                }
                let (vx, vy) = face.volume_centre();
                let v = at(vx, vy);
                assert_eq!(hit(&l, v.0, v.1), Some(Target::Volume));
                if let Some(p) = l.panel {
                    assert_eq!(hit(&l, 10.0, p.1 as f32 + 10.0), None);
                }
                assert_eq!(hit(&l, -1.0, -1.0), None);
            }
        }
    }

    #[test]
    fn the_list_of_places_follows_the_panels_height() {
        let mon = busy_monitor_with(30);
        let st = Status::default();
        let ctx = context(&st);
        // the names of the places shown, and the rows the list takes
        let list = |p: &Panel| -> (Vec<String>, usize) {
            let t = table_of(p, "Where the time goes");
            let of = t.rows.iter().filter(|r| !r.name.is_empty());
            (of.map(|r| r.name.clone()).collect(), t.rows.len())
        };
        // as long as asked (the window fits it to the panel's room: `gui::window`)
        for n in WHERE_MIN..=WHERE_MAX {
            let (names, rows) = list(&panel_with(&ctx, &mon, n));
            assert_eq!((names.len(), rows), (n, n));
        }
        assert_eq!(list(&panel(&ctx, &mon)).1, WHERE_MIN);
        // few places: it keeps its length with blank rows; no entry without samples; one that
        // both cores were in is one row
        let p = panel_with(&ctx, &busy_monitor_with(4), 12);
        let (names, rows) = list(&p);
        assert_eq!((names.len(), rows), (2, 12));
        assert_eq!(names[1], "f1+0x194");
        let t = table_of(&p, "Where the time goes");
        assert_eq!(t.head, ["Where the time goes", "Master", "Slave"]);
        let part = Cell::Text("25 %".into(), TEXT);
        assert_eq!(t.rows[1].cells, [part.clone(), part]);
        // a place with a few samples is "<1 %", not "0 %"
        let mut rare = Monitor::new();
        let core = CoreMetrics {
            name: "master".into(),
            top: vec![metrics::Place {
                name: "rare".into(),
                at: String::new(),
                samples: 3,
            }],
            samples: 1000,
            ..CoreMetrics::default()
        };
        rare.update(
            0.0,
            &Metrics {
                cores: vec![core],
                ..Metrics::default()
            },
            None,
        );
        let p = panel(&ctx, &rare);
        let t = table_of(&p, "Where the time goes");
        assert_eq!(t.rows[0].cells, [Cell::Text("<1 %".into(), TEXT)]);
    }

    /// The section of `p` that is one table, by its name.
    fn table_of(p: &Panel, title: &str) -> Table {
        let s = p.sections.iter().find(|s| s.title == title);
        match &s.unwrap_or_else(|| panic!("no {title}")).rows[..] {
            [Row::Table(t)] => t.clone(),
            r => panic!("{title}: {r:?}"),
        }
    }

    #[test]
    fn the_foot_leaves_the_fast_start_to_the_log() {
        assert_eq!(foot_text("fast start: saved x"), "");
        assert_eq!(foot_text("reloaded: fast start: no x yet"), "Reloaded");
        assert_eq!(foot_text("reloaded"), "Reloaded");
        assert_eq!(foot_text("storage: added 1 file"), "Storage: added 1 file");
        assert_eq!(foot_text(""), "");
    }

    /// What most need is shown first; the rest only when more is asked for. The TX-6's machine
    /// tells less of itself.
    #[test]
    fn the_sections_for_each_device() {
        let mon = busy_monitor_with(4);
        let mut st = Status::default();
        let meter = MeterView::new();
        let titles = |st: &Status, more: bool| -> Vec<String> {
            let c = Context {
                meter: Some(&meter),
                ..context(st)
            };
            let p = panel(&c, &mon);
            let of = p.sections.into_iter().filter(|s| s.more == more);
            of.map(|s| s.title).collect()
        };
        assert_eq!(
            titles(&st, false),
            [
                "Processor",
                "Where the time goes",
                "Memory written",
                "Audio",
                "Watches"
            ]
        );
        assert_eq!(titles(&st, true), ["Translator", "I/O", "Display"]);
        st.model = images::Model::Tx6;
        assert_eq!(titles(&st, false), ["Audio", "Watches"]);
        assert_eq!(titles(&st, true), ["Processor", "Translator", "I/O"]);
    }

    #[test]
    fn tiny_windows_do_not_underflow() {
        for size in [(0, 0), (1, 1), (100, 50), (499, 2000), (2000, 10)] {
            for on in [false, true] {
                for d in [1, 2] {
                    let l = layout(&land(1, d, on), size);
                    assert_eq!((l.width, l.height), (size.0.max(1), size.1.max(1)));
                    let (_, _, dw, dh) = l.display;
                    assert!(dw <= l.width && dh <= l.height, "{size:?}");
                }
            }
        }
    }

    #[test]
    fn the_title_is_the_programs_and_the_board_files() {
        assert_eq!(title(Some("board.toml")), "emu-xy  board.toml");
        assert_eq!(title(None), "emu-xy");
    }

    #[test]
    fn the_audio_meter_is_in_the_panel() {
        use crate::meter::{Meter, MeterTap};
        let s = Status::default();
        let mut tap = MeterTap::new();
        let sine: Vec<[f32; 2]> = (0..2048)
            .map(|i| {
                let v = (i as f32 * 0.1).sin();
                [0.5 * v, 1.0 * v.signum()]
            })
            .collect();
        tap.push(&sine, 48_000);
        let mut m = Meter::default();
        tap.publish(&mut m);
        let mut view = MeterView::new();
        view.add(m);
        view.refresh(0.0);
        let ctx = Context {
            meter: Some(&view),
            ..context(&s)
        };
        let p = panel(&ctx, &Monitor::new());
        let audio = p.sections.iter().find(|s| s.title == "Audio");
        let audio = &audio.expect("the audio").rows;
        let levels: Vec<&Level> = audio
            .iter()
            .filter_map(|r| match r {
                Row::Level(_, l) => Some(l),
                _ => None,
            })
            .collect();
        assert_eq!(levels.len(), 2);
        assert!((levels[0].peak_db + 6.02).abs() < 0.1, "{:?}", levels[0]);
        assert!(!levels[0].clip);
        assert_eq!(levels[1].peak_db, 0.0);
        assert!(levels[1].clip, "a full-scale square clips");
        let scope = audio.iter().find_map(|r| match r {
            Row::Scope(s) => Some(s),
            _ => None,
        });
        assert_eq!(scope.map(Vec::len), Some(crate::meter::SCOPE_FRAMES / 2));
    }

    #[test]
    fn the_panel_shows_the_status() {
        let s = Status {
            guest_ns: 1_234_500_000,
            speed: Some(1.0 / 28.0),
            ..Status::default()
        };
        let a = AudioReport {
            rate: 48_000,
            latency_ms: 85.4,
            underruns: 3,
            overrun_frames: 0,
        };
        let ctx = Context {
            audio: Some(&a),
            midi_ins: 2,
            volume: 0x4000,
            ..context(&s)
        };
        let p = panel(&ctx, &Monitor::new());
        let io = table_of(&p, "I/O");
        let find = |l: &str| {
            let r = io.rows.iter().find(|r| r.name == l);
            match r.map(|r| &r.cells[..]) {
                Some([Cell::Text(v, c)]) => (v.clone(), *c),
                r => panic!("{l}: {r:?}"),
            }
        };
        assert_eq!(find("Gaps in the sound"), ("3".into(), AMBER));
        assert_eq!(find("Sound frames lost"), ("0".into(), TEXT));
        assert_eq!(find("Sound delay"), ("85 ms".into(), TEXT));
        assert_eq!(find("Volume").0, "50% (-12.0 dB)");
        assert_eq!(find("MIDI inputs").0, "2");
        // without a sound device it says so, and no cores, no processor
        let p = panel(&context(&s), &Monitor::new());
        let off = one("Sound", "off", DIM);
        assert!(table_of(&p, "I/O").rows.contains(&off));
        assert!(!p.sections.iter().any(|s| s.title == "Processor"));
        assert_eq!(volume_text(crate::keymap::DEFAULT_VOLUME), "70% (-6.2 dB)");
        assert_eq!(volume_text(0), "0% (silent)");
        let info = |shown, density: u32, zoom| DisplayInfo {
            src: (480, 222),
            shown,
            density: density as f32,
            zoom,
            ..DisplayInfo::default()
        };
        let z = DisplayZoom::X1_5;
        assert_eq!(
            zoom_text(&info((720, 333), 1, z)),
            "1.5x, 720 x 333, filtered"
        );
        assert_eq!(zoom_text(&info((1440, 666), 2, z)), "1.5x, 720 x 333");
        assert_eq!(
            zoom_text(&info((960, 444), 1, DisplayZoom::X2)),
            "2x, 960 x 444"
        );
        assert_eq!(
            zoom_text(&info((480, 222), 1, z)),
            "1x (1.5x set), 480 x 222"
        );
        assert_eq!(
            zoom_text(&info((284, 131), 1, z)),
            "0.59x (1.5x set), 284 x 131, filtered"
        );
        // a whole number of device pixels below 1x on a 2x screen: replicated
        assert_eq!(
            zoom_text(&info((480, 222), 2, z)),
            "0.50x (1.5x set), 240 x 111"
        );
        assert_eq!(zoom_text(&DisplayInfo::default()), "off (Ctrl+Z)");
        let glass = |w, h| DisplayInfo {
            glass: (w, h),
            ..DisplayInfo::default()
        };
        assert_eq!(glass_text(&glass(480, 222)), "1:1, 480 x 222");
        assert_eq!(glass_text(&glass(960, 444)), "2:1, 960 x 444");
        assert_eq!(glass_text(&glass(240, 111)), "1:2, 240 x 111");
        assert_eq!(glass_text(&glass(183, 85)), "0.38, 183 x 85");
        assert_eq!(glass_text(&DisplayInfo::default()), "-");
        assert_eq!(hotkey("D"), Some(Hotkey::TogglePanel));
        assert_eq!(hotkey("H"), Some(Hotkey::ToggleHelp));
        assert_eq!(hotkey("Z"), Some(Hotkey::CycleZoom));
        assert_eq!(hotkey("Key1"), None);
        assert_eq!(DisplayZoom::default(), DisplayZoom::Off);
        assert_eq!(DisplayZoom::X2.next(), DisplayZoom::Off);
        assert_eq!(DisplayZoom::Off.next(), DisplayZoom::X1);
        assert_eq!(DisplayZoom::parse("off"), Some(DisplayZoom::Off));
        assert_eq!(DisplayZoom::parse("1.5x"), Some(DisplayZoom::X1_5));
        assert_eq!(DisplayZoom::parse("2"), Some(DisplayZoom::X2));
        assert_eq!(DisplayZoom::parse("3"), None);
    }

    #[test]
    fn help_follows_the_map() {
        let h = help_lines(&KeyMap::default_map(images::Model::OpXy));
        assert!(h.iter().any(|l| l == "Encoder 1 keys: UP/DOWN"), "{h:?}");
        assert!(h.iter().any(|l| l.contains("notes 53-76")));
        assert!(h.iter().any(|l| l.contains("turns encoder 1")));
        assert!(h.iter().any(|l| l.starts_with("Ctrl+Z")));
        let mut m = KeyMap::default_map(images::Model::OpXy);
        m.wheel_encoder = 0;
        m.midi_note_base = None;
        let h = help_lines(&m);
        assert!(h.iter().any(|l| l.contains("turns nothing")));
        assert!(!h.iter().any(|l| l.contains("notes")));
    }

    /// A debugger view of two cores, the master's code all NOPs (our own bytes).
    fn nop_view() -> crate::debug::DebugView {
        use crate::debug::{CoreView, DebugView, MemView};
        let core = |name: &str| CoreView {
            name: name.into(),
            regs: cpu_api::Regs::reset(0x1000_0040),
            code_at: 0x1000_0000,
            code: vec![0; 160],
            ..CoreView::default()
        };
        DebugView {
            cores: vec![core("master"), core("slave")],
            mem: Some(MemView {
                core: 0,
                addr: 0x1000_0000,
                bytes: Some(vec![0x41; 96]),
            }),
        }
    }

    #[test]
    fn a_section_of_the_debugger_folds_by_its_name_and_by_a_click() {
        let (st, view) = (Status::default(), nop_view());
        let mut dbg = crate::debugger::DebuggerUi::new();
        (dbg.open, dbg.focused) = (true, true);
        // folded: the header only (`gui::panel` draws no rows of a folded section)
        let fold = |dbg: &crate::debugger::DebuggerUi| {
            let all = dbg.sections(Some(&view), &st, &[]);
            let of = all.iter().find(|s| s.title.starts_with("Registers"));
            of.expect("the registers").fold
        };
        assert_eq!(fold(&dbg), Some(false));
        dbg.run("fold reg");
        assert!(dbg.is_folded("Registers"));
        assert_eq!(fold(&dbg), Some(true));
        dbg.set_fold("Registers", None);
        assert!(!dbg.is_folded("Registers"), "toggled open");
    }

    #[test]
    fn the_timeline_places_the_ring_and_its_stops() {
        use crate::rewind::Timeline;
        let t = Timeline {
            checkpoints: vec![1_000_000_000, 1_500_000_000, 2_000_000_000],
            hits: vec![(1_250_000_000, 7), (1_900_000_000, 9)],
            now_ns: 2_200_000_000,
        };
        assert_eq!(t.span(), (1_000_000_000, 2_200_000_000));
        assert_eq!(t.at(0.0), 1_000_000_000);
        assert_eq!(t.at(1.0), 2_200_000_000);
        assert!((t.fraction(1_600_000_000) - 0.5).abs() < 1e-6);
        assert_eq!(
            t.hit_near(t.fraction(1_250_000_000) + 0.001, 0.01),
            Some((1_250_000_000, 7))
        );
        assert_eq!(t.hit_near(0.5, 0.01), None);
    }

    #[test]
    fn escape_is_a_key_and_only_ctrl_q_quits() {
        // Escape goes to the machine (through the map), the editor or the debugger: never a quit
        assert_eq!(
            route_key("Escape", false, false, false, false),
            KeyRoute::Device
        );
        assert_eq!(
            route_key("Escape", false, false, false, true),
            KeyRoute::Editor
        );
        assert_eq!(
            route_key("Escape", false, false, true, false),
            KeyRoute::Debugger
        );
        assert_eq!(
            route_key("Escape", true, false, false, false),
            KeyRoute::Hotkey(None)
        );
        assert_eq!(
            route_key("Q", true, false, false, false),
            KeyRoute::Hotkey(Some(Hotkey::Quit))
        );
        // the new hotkeys, and the old ones they sit beside
        assert_eq!(hotkey_with("R", true), Some(Hotkey::Restart));
        assert_eq!(hotkey_with("U", true), Some(Hotkey::RestartBootloader));
        assert_eq!(hotkey("V"), Some(Hotkey::ToggleVideo));
        assert_eq!(hotkey("K"), Some(Hotkey::ToggleKeyEditor));
        assert_eq!(hotkey("S"), Some(Hotkey::SaveSnapshot));
        assert_eq!(hotkey("R"), Some(Hotkey::ToggleRecord));
        assert_eq!(hotkey("Escape"), None);
        assert!(!help_lines(&KeyMap::default_map(images::Model::OpXy))
            .iter()
            .any(|l| l.contains("Escape  quit") || l.contains("or Escape")));
    }
}
