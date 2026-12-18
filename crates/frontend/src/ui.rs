//! The window's layout, the panel's model and the hotkeys, independent of the window library
//! so they can be tested without opening a window (the egui side is `crate::gui`).
//!
//! The window's column (at the top, the panel under it: `crate::gui::window`) holds the device
//! face ([`crate::face`]), top-aligned and centred, its glass showing the display, and under it,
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
pub const PANEL_H: u32 = 420;
/// The panel's least height under the face at UI scale 1, points: a short window shrinks the
/// face before the panel goes below it.
pub const PANEL_MIN_H: u32 = 160;
/// The gap above and below the enlarged display (and beside it), points at UI scale 1.
pub const DISPLAY_GAP: u32 = 8;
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

/// The panel's colours, `0x00RRGGBB`.
pub mod palette {
    pub const PANEL_BG: u32 = 0x0014_1517;
    pub const HEAD: u32 = 0x0020_2225;
    /// The shading behind each of the panel's sections (between the panel and the headers).
    pub const GROUP_BG: u32 = 0x001a_1b1e;
    /// The strip behind each shaded section's title.
    pub const TITLE_BG: u32 = 0x002a_2c31;
    pub const RULE: u32 = 0x002c_2e32;
    pub const GREY: u32 = 0x0090_9398;
    pub const WHITE: u32 = 0x00e4_e4e2;
    pub const ACCENT: u32 = 0x00e2_412b;
    pub const GRAPH_BG: u32 = 0x000d_0e10;
    pub const GRAPH_LINE: u32 = 0x0060_b0f0;
    pub const GLASS_BG: u32 = 0x0005_0506;
    pub const GREEN: u32 = 0x0050_d070;
    pub const AMBER: u32 = 0x00e0_b040;
    pub const RED: u32 = 0x00e0_5050;
}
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
    /// Device pixels per point (1 to [`MAX_DENSITY`]).
    pub density: u32,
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
            density: 1,
            zoom: DisplayZoom::default(),
            panel: true,
        }
    }

    /// The density, kept in range.
    pub fn d(&self) -> u32 {
        self.density.clamp(1, MAX_DENSITY)
    }

    /// Device pixels per point at UI scale 1: the UI scale times the density.
    pub fn unit(&self) -> u32 {
        self.ui.max(1) * self.d()
    }
}

/// Where everything goes in the window, in device pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    /// Buffer size: the window's size in points times the density.
    pub width: u32,
    pub height: u32,
    /// The panel's scale in device pixels: the UI scale times the density.
    pub ui: u32,
    /// Device pixels per point.
    pub density: u32,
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
        let d = self.density as f32;
        (x * d, y * d)
    }
}

/// A panel column's width at UI scale `ui`, points (or pixels at `ui` times the density).
pub fn panel_w(ui: u32) -> u32 {
    PANEL_W * ui.max(1)
}

/// The face's scale, device pixels per drawing unit, at which the display in its glass is
/// drawn 1:1: one display pixel to one device pixel (480 over the lit area's width, 190
/// units: 2.4).
pub fn k_one() -> f32 {
    UI_W as f32 / face::face().lit().2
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
        (fw, col_h + ph)
    } else {
        (fw, col_h)
    }
}

/// The height the column (the face, and the display under it if shown) takes at the top of
/// `size` device pixels when the panel under it keeps at least `panel_min` device pixels.
pub fn column_h(g: &Geometry, size: (u32, u32), panel_min: u32) -> u32 {
    let g = Geometry { panel: false, ..*g };
    let l = layout(&g, (size.0, size.1.saturating_sub(panel_min)));
    if g.zoom.shown() && l.display.3 > 0 {
        l.display.1 + l.display.3 + DISPLAY_GAP * g.unit()
    } else {
        l.face_wh.1
    }
}

/// The enlarged display's size in `avail` device pixels: `src` at the zoom set if it fits,
/// else at the largest lower one of 2x, 1.5x and 1x that does, else a fit below 1x
/// (`view::fit_in`: the largest whole number of device pixels, or below one). Nothing without
/// room.
fn display_size(avail: (u32, u32), src: (u32, u32), d: u32, zoom: DisplayZoom) -> (u32, u32) {
    if avail.0 == 0 || avail.1 == 0 || !zoom.shown() {
        return (0, 0);
    }
    for h in (2..=zoom.halves()).rev() {
        // 480 and 222 are even, so every half zoom is a whole number of pixels
        let (w, hh) = (src.0 * h * d / 2, src.1 * h * d / 2);
        if w <= avail.0 && hh <= avail.1 {
            return (w, hh);
        }
    }
    let (_, _, w, h) = fit_in(avail, src);
    (w, h)
}

/// The layout of a window `size` device pixels (its size in points times `g.density`).
///
/// The column at the top holds the face, top-aligned and centred, and under it the display
/// enlarged in `g.orientation` when shown; the panel, when shown, takes the rest of the window
/// under the column, [`PANEL_MIN_H`] at least. The face is fitted to the window's width and to
/// the height left after reserving the panel's least height and, when the display under it is
/// shown, its room at 1x and a gap ([`DISPLAY_GAP`]) above and below it, so a smaller window
/// shrinks the face (down to [`MIN_K`]) first; its scale is then brought down to one that
/// draws the display in the glass without filtering ([`snap_k`]). The display under it takes
/// the zoom set, or the largest lower one that fits the window (less a gap each side) and the
/// height under the face (less the gaps), or a fit below 1x ([`display_size`]), centred, a
/// gap under the face.
pub fn layout(g: &Geometry, size: (u32, u32)) -> Layout {
    let (width, height) = (size.0.max(1), size.1.max(1));
    let d = g.d();
    let u = g.unit();
    let pmin = if g.panel { PANEL_MIN_H * u } else { 0 };
    let area = (width, height.saturating_sub(pmin));
    let src = screen_size(g.orientation);
    let gap = DISPLAY_GAP * u;
    let room = if g.zoom.shown() {
        src.1 * d + 2 * gap
    } else {
        0
    };
    let k = snap_k(
        (area.0 as f32 / face::VIEW_W).min(area.1.saturating_sub(room) as f32 / face::VIEW_H),
    )
    .max(MIN_K * d as f32);
    let face_wh = face::size_at(k);
    let face_at = (area.0.saturating_sub(face_wh.0) / 2, 0);
    let avail = (
        area.0.saturating_sub(2 * gap),
        area.1.saturating_sub(face_wh.1 + 2 * gap),
    );
    let (dw, dh) = display_size(avail, src, d, g.zoom);
    let dx = avail.0.saturating_sub(dw) / 2;
    let display = (gap + dx, face_wh.1 + gap, dw, dh);
    let col_h = if dh > 0 {
        face_wh.1 + 2 * gap + dh
    } else {
        face_wh.1
    }
    .min(height);
    let (lx, ly, lw, lh) = face::face().lit();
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
        ui: u,
        density: d,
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

/// What is at window position (`x`, `y`), device pixels, on the face.
pub fn hit(l: &Layout, x: f32, y: f32) -> Option<Target> {
    let (fx, fy) = (x - l.face_at.0 as f32, y - l.face_at.1 as f32);
    if fx < 0.0 || fy < 0.0 || fx >= l.face_wh.0 as f32 || fy >= l.face_wh.1 as f32 {
        return None;
    }
    face::face().hit(fx / l.k, fy / l.k)
}

/// The window's title: the program, the platform and the board file's name. Nothing that
/// changes while it runs (time, speed and audio are in the panel), so it is set only when the
/// platform's name changes.
pub fn title(s: &Status, board: Option<&str>) -> String {
    let mut t = String::from("emu-xy");
    if !s.platform.is_empty() {
        t.push_str("  ");
        t.push_str(&s.platform);
    }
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
    /// A "where" entry: a name and the place inside it (kept whole: the name is cut to fit),
    /// and a value right-aligned.
    Where(String, String, String),
    /// A line of text in a colour (cut with "…" to the width).
    Text(String, u32),
    /// A heading in the accent colour, with a value right-aligned.
    Head(String, String),
    /// A history graph: values oldest first, the full scale, its colour, and when the newest
    /// was taken (wall seconds, [`crate::metrics::Monitor::sampled_s`]): the panel slides the
    /// graph by the time since, every frame ([`crate::gui::panel::Live::now_s`]).
    Graph(Vec<f32>, f32, u32, Option<f64>),
    /// Columns side by side (one per core), each a list of rows.
    Columns(Vec<Vec<Row>>),
    /// An audio level bar ([`crate::meter`]): the channel's label and its levels, from
    /// [`LEVEL_FLOOR_DB`] to 0 dBFS.
    Level(String, Level),
    /// An oscilloscope trace of both channels (left, right), oldest first, from -1 to 1.
    Scope(Vec<[f32; 2]>),
    /// Equal cells side by side, each a label and a value (the debugger's registers).
    Cells(Vec<(String, String)>),
    /// A disassembly line: a mark (pc, breakpoint), the address, the instruction, its colour
    /// (the pc's line is drawn on a highlight).
    Asm(String, String, String, u32),
    /// Text in fixed-width cells (the debugger's memory rows).
    Mono(String, u32),
    /// A command line: the prompt, the text, whether it has the keyboard.
    Input(String, String, bool),
    /// The rewind ring against guest time (the debugger's Timeline): its checkpoints, the
    /// stops met, now; a click goes there.
    Timeline(crate::rewind::Timeline),
    /// Buttons side by side, equal widths; a click on one is [`button_at`]'s.
    Buttons(Vec<Button>),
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
    /// Settings: download the latest waffle-boot release (`crate::bootsrc`), or update to it.
    FetchWaffleBoot,
    /// Settings: choose a bootloader file (a file dialog; the choice becomes that file).
    PickBootloader,
    /// Settings: choose a unit's SPI flash image (likewise).
    PickFlash,
    /// Settings: import a firmware folder (a folder dialog, then the copy on a helper thread).
    ImportFirmware,
    /// Settings: the bootloader choices (`crate::setup::BootChoice`).
    BootWaffleBoot,
    BootFirmware,
    BootFile,
    BootFlash,
    /// Settings: write the board from the choices and start the emulator again on it.
    ApplySettings,
    /// Settings: open emu-xy's per-user folder in the file manager.
    OpenFolder,
}

/// A panel button.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Button {
    /// What it does.
    pub what: PanelButton,
    /// Its text.
    pub label: String,
    /// Clickable (a greyed button does nothing).
    pub enabled: bool,
    /// Drawn lit (a toggle that is on).
    pub lit: bool,
}

impl Button {
    /// A button, not lit.
    pub fn new(what: PanelButton, label: &str, enabled: bool) -> Button {
        Button {
            what,
            label: label.to_string(),
            enabled,
            lit: false,
        }
    }

    /// Lit or not.
    pub fn lit(mut self, on: bool) -> Button {
        self.lit = on;
        self
    }
}

/// The window's Controls section ([`More::controls`]): the restart buttons, the screenshots
/// and the video, the key editor, the last file saved and the hotkeys. `restart_why`: why the
/// restarts are greyed (`None`: they work); `video`: the length of the video being recorded,
/// guest ns.
pub fn control_rows(
    restart_why: Option<&str>,
    video: Option<u64>,
    keys_on: bool,
    last_saved: Option<&str>,
) -> Vec<Row> {
    let r = restart_why.is_none();
    let rec = match video {
        Some(ns) => {
            let s = ns / 1_000_000_000;
            format!("Stop  REC {:02}:{:02}", s / 60, s % 60)
        }
        None => "Record video".into(),
    };
    let mut rows = vec![
        Row::Buttons(vec![
            Button::new(PanelButton::Restart, "Restart", r),
            Button::new(PanelButton::RestartBootloader, "Restart into bootloader", r),
        ]),
        Row::Buttons(vec![
            Button::new(PanelButton::ShotDisplay, "Screenshot", true),
            Button::new(PanelButton::ShotWindow, "Window shot", true),
            Button::new(PanelButton::Video, &rec, true).lit(video.is_some()),
            Button::new(PanelButton::EditKeys, "Edit key map", true).lit(keys_on),
        ]),
    ];
    if let Some(w) = restart_why {
        rows.push(Row::Text(w.to_string(), AMBER));
    }
    if let Some(l) = last_saved {
        rows.push(kv("last saved", l));
    }
    rows.push(Row::Text(
        "Ctrl+Shift+R restart, Ctrl+Shift+U into the bootloader".into(),
        GREY,
    ));
    rows.push(Row::Text(
        "Ctrl+G screenshot (Shift: the window), Ctrl+V video, Ctrl+K keys".into(),
        GREY,
    ));
    rows
}

/// The level bars' left end, dBFS.
pub const LEVEL_FLOOR_DB: f32 = -60.0;

/// A titled section.
#[derive(Clone, Debug, PartialEq)]
pub struct Section {
    pub title: String,
    pub rows: Vec<Row>,
    /// Drawn beside the section before it, sharing its band of the panel.
    pub beside: bool,
    /// Folded by a click on its header (the debugger's sections): `Some(true)` folded, only
    /// the header drawn; `Some(false)` open; `None` not foldable.
    pub fold: Option<bool>,
}

fn section(title: &str, rows: Vec<Row>) -> Section {
    Section {
        title: title.to_string(),
        rows,
        beside: false,
        fold: None,
    }
}

/// The panel's content.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Panel {
    pub sections: Vec<Section>,
    /// Rows kept at the panel's bottom, outside the scrolling sections (the debugger's
    /// command line).
    pub footer: Vec<Row>,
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

/// The speed's colour: green at real time, amber above half, red below.
pub fn speed_color(speed: Option<f64>) -> u32 {
    match speed {
        Some(v) if v >= SPEED_OK => GREEN,
        Some(v) if v >= 0.5 => AMBER,
        Some(_) => RED,
        None => GREY,
    }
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
    pub density: u32,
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
    let dens = d.density.max(1);
    let pts = (
        (f64::from(shown.0) / f64::from(dens)).round(),
        (f64::from(shown.1) / f64::from(dens)).round(),
    );
    let one = src.0 * dens;
    let halves = (shown.0 * 2)
        .is_multiple_of(one)
        .then(|| shown.0 * 2 / one)
        .filter(|&h| src.1 * h * dens == shown.1 * 2)
        .and_then(DisplayZoom::of_halves);
    let mut z = match halves {
        Some(h) => h.name().to_string(),
        None => format!("{:.2}x", f64::from(shown.0) / f64::from(one)),
    };
    if halves != Some(d.zoom) {
        z.push_str(&format!(" ({} set)", d.zoom.name()));
    }
    let n = shown.0 / src.0;
    let replicated = n >= 1 && shown.0 == src.0 * n && shown.1 == src.1 * n;
    let filtered = if replicated { "" } else { ", filtered" };
    format!("{z}, {} x {}{filtered}", pts.0, pts.1)
}

/// The Settings tab's sections (`docs/frontend.md`, "Settings"): the firmware the window runs,
/// the bootloader it boots, and Apply.
pub fn settings_sections(v: &crate::bootsrc::SettingsView) -> Vec<Section> {
    use crate::setup::BootChoice;
    let note = |rows: &mut Vec<Row>, line: &Option<(String, bool)>| {
        if let Some((l, err)) = line {
            rows.push(Row::Text(l.clone(), if *err { AMBER } else { GREY }));
        }
    };
    let mut fw = Vec::new();
    if let Some(b) = &v.board {
        fw.push(Row::Text(
            format!("This window runs {b}; its board file names the firmware."),
            AMBER,
        ));
    }
    fw.push(kv(
        "firmware",
        v.firmware.clone().unwrap_or_else(|| "none imported".into()),
    ));
    fw.push(Row::Buttons(vec![Button::new(
        PanelButton::ImportFirmware,
        "Import firmware folder…",
        !v.import_busy,
    )]));
    note(&mut fw, &v.import);
    for l in [
        "a folder with blackfin/bin/os.ldr and blackfin/content,",
        "copied into emu-xy's own folder",
    ] {
        fw.push(Row::Text(l.into(), GREY));
    }

    let board_mode = v.board.is_some();
    let choice =
        |b: PanelButton, label: &str, on: bool, ok: bool| Button::new(b, label, ok).lit(on);
    let mut bl = vec![
        kv("booting now", v.running.clone()),
        Row::Buttons(vec![
            choice(
                PanelButton::BootWaffleBoot,
                "waffle-boot",
                v.choice == BootChoice::WaffleBoot,
                true,
            ),
            choice(
                PanelButton::BootFirmware,
                "Firmware's",
                v.choice == BootChoice::Firmware,
                v.firmware_bootloader && !board_mode,
            ),
            choice(
                PanelButton::BootFile,
                "Bootloader file",
                matches!(v.choice, BootChoice::Bootloader(_)),
                v.bootloader_file.is_some(),
            ),
            choice(
                PanelButton::BootFlash,
                "Flash image",
                matches!(v.choice, BootChoice::Flash(_)),
                v.flash_file.is_some(),
            ),
        ]),
        kv(
            "waffle-boot",
            match &v.waffle_boot {
                Some(ver) => format!("{ver}, downloaded"),
                None => "not downloaded".into(),
            },
        ),
        Row::Buttons(vec![Button::new(
            PanelButton::FetchWaffleBoot,
            match &v.waffle_boot {
                Some(_) => "Update waffle-boot",
                None => "Download waffle-boot",
            },
            !v.download_busy,
        )]),
    ];
    note(&mut bl, &v.download);
    bl.push(kv(
        "bootloader file",
        v.bootloader_file.clone().unwrap_or_else(|| "none".into()),
    ));
    bl.push(kv(
        "flash image",
        v.flash_file.clone().unwrap_or_else(|| "none".into()),
    ));
    bl.push(Row::Buttons(vec![
        Button::new(PanelButton::PickBootloader, "Choose bootloader…", true),
        Button::new(PanelButton::PickFlash, "Choose flash image…", true),
    ]));
    for l in [
        "waffle-boot: an open-source OP-XY bootloader (GPL-2.0-or-later),",
        "downloaded from its GitHub releases, not shipped with emu-xy",
        "flash image: a unit's 1 MiB SPI flash dump",
    ] {
        bl.push(Row::Text(l.into(), GREY));
    }

    let mut apply = vec![match &v.missing {
        Some(m) => Row::Text(m.clone(), AMBER),
        None => Row::Text("ready".into(), GREY),
    }];
    apply.push(Row::Buttons(vec![Button::new(
        PanelButton::ApplySettings,
        "Apply and restart",
        v.missing.is_none() && v.can_apply,
    )]));
    if !v.can_apply {
        apply.push(Row::Text(
            "not this window's own emulator: start the window again to apply".into(),
            GREY,
        ));
    }
    let mut files = vec![
        kv(
            "emu-xy's folder",
            v.folder
                .clone()
                .unwrap_or_else(|| board::boot::NO_CONFIG_DIR.into()),
        ),
        Row::Buttons(vec![Button::new(
            PanelButton::OpenFolder,
            "Open folder",
            v.folder.is_some(),
        )]),
        Row::Text(
            "settings, the imported firmware, waffle-boot, the code cache and the".into(),
            GREY,
        ),
        Row::Text(
            "fast-start snapshot, and saves/ (Ctrl+S snapshots, Ctrl+R recordings)".into(),
            GREY,
        ),
        kv("screenshots", v.pictures.clone()),
        kv("videos", v.movies.clone()),
    ];
    if let Some(c) = &v.cli {
        files.push(kv("command line", c.clone()));
        files.push(Row::Text(
            "emu-xy, the command-line runner, is not on PATH: run it by this path".into(),
            GREY,
        ));
    }
    vec![
        section("Firmware", fw),
        section("Bootloader", bl),
        section("Apply", apply),
        section("Files", files),
    ]
}

/// Everything the panel shows that is not the monitors' numbers.
#[derive(Clone, Copy, Debug)]
pub struct Context<'a> {
    pub status: &'a Status,
    pub audio: Option<&'a AudioReport>,
    pub midi_ins: usize,
    /// A window-side message, which wins over the platform's.
    pub note: Option<&'a str>,
    pub volume: u16,
    pub display: DisplayInfo,
    /// The rest, each with a default of nothing to show.
    pub more: More<'a>,
}

/// The panel's optional parts ([`Context::more`]).
#[derive(Clone, Copy, Debug, Default)]
pub struct More<'a> {
    /// A hint under the Run section's message (amber): what a key does now, such as restarting
    /// an emulator that ended.
    pub hint: Option<&'a str>,
    /// The audio meter (the Audio section's level bars and trace).
    pub meter: Option<&'a MeterView>,
    /// The debugger's sections (`crate::debugger`), shown under Run in place of the monitors
    /// while the debugger is open.
    pub debug: Option<&'a [Section]>,
    /// Rows at the panel's bottom that do not scroll with the sections (the debugger's
    /// command line), with [`More::debug`].
    pub footer: Option<&'a [Row]>,
    /// The Controls section's rows ([`control_rows`]), after Run and Audio.
    pub controls: Option<&'a [Row]>,
    /// The key editor's sections (`crate::keyedit`), in the monitors' place while it is on
    /// (the debugger's win when both are open).
    pub keys: Option<&'a [Section]>,
}

fn kv(l: &str, v: impl Into<String>) -> Row {
    Row::Kv(l.to_string(), v.into(), WHITE)
}

fn kvc(l: &str, v: impl Into<String>, c: u32) -> Row {
    Row::Kv(l.to_string(), v.into(), c)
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
/// [`WHERE_MIN`] entries in each core's "where" list.
pub fn panel(c: &Context, mon: &Monitor) -> Panel {
    panel_with(c, mon, WHERE_MIN)
}

/// The panel with `where_n` entries in each core's "where" list (fewer places than that leave
/// blank rows, so both cores' lists keep the same length and the sections under them stay put).
pub fn panel_with(c: &Context, mon: &Monitor, where_n: usize) -> Panel {
    let s = c.status;
    let m = &mon.now;
    let mut sections = Vec::new();

    // Run
    let speed = s
        .speed
        .map_or_else(|| "-".to_string(), |v| format!("{v:.2}x"));
    let mut flags = Vec::new();
    if s.paused {
        flags.push("PAUSED");
    }
    if !s.throttled {
        flags.push("UNTHROTTLED");
    }
    if s.recording {
        flags.push("REC");
    }
    let state = if s.stopped.is_some() {
        "STOPPED".to_string()
    } else if flags.is_empty() {
        "running".to_string()
    } else {
        flags.join(" ")
    };
    let state_c = if s.stopped.is_some() || s.recording {
        RED
    } else if flags.is_empty() {
        WHITE
    } else {
        AMBER
    };
    let smax = mon.speed_hist.max().max(1.0);
    let message = match (&s.stopped, c.note) {
        (Some(e), _) => Row::Text(format!("STOPPED: {e}"), RED),
        (None, Some(n)) => Row::Text(n.to_string(), WHITE),
        (None, None) => Row::Text(s.message.clone(), GREY),
    };
    let mut run = vec![
        kv("platform", s.platform.clone()),
        kv("guest time", format!("{:.3} s", s.guest_ns as f64 / 1e9)),
        kvc("speed", speed, speed_color(s.speed)),
        Row::Graph(
            mon.speed_hist.values().collect(),
            smax,
            speed_color(s.speed),
            mon.sampled_s,
        ),
        kvc("state", state, state_c),
        kv("power", power_mode_name(s.power.mode)),
        message,
    ];
    if let Some(g) = &s.gdb {
        run.insert(
            run.len() - 1,
            kvc("gdb", format!("{g} (it has the cores)"), AMBER),
        );
    }
    if let Some((n, oldest, bytes)) = s.rewind {
        run.insert(
            run.len() - 1,
            kv(
                "rewind",
                format!(
                    "{n} checkpoint{} back to {:.3} s, {}",
                    if n == 1 { "" } else { "s" },
                    oldest as f64 / 1e9,
                    crate::metrics::bytes(bytes)
                ),
            ),
        );
    }
    if let Some(ns) = s.video {
        let t = ns / 1_000_000_000;
        run.insert(
            run.len() - 1,
            kvc("video", format!("REC {:02}:{:02}", t / 60, t % 60), RED),
        );
    }
    if let Some(h) = c.more.hint {
        run.push(Row::Text(h.to_string(), AMBER));
    }
    sections.push(section("Run", run));
    let controls = c.more.controls.map(|r| section("Controls", r.to_vec()));
    // the debugger open (Ctrl+E), or the key editor (Ctrl+K): its sections in the monitors'
    // place
    if let Some(d) = c.more.debug.or(c.more.keys) {
        sections.extend(controls);
        sections.extend(d.iter().cloned());
        return Panel {
            sections,
            footer: c.more.footer.map(<[Row]>::to_vec).unwrap_or_default(),
        };
    }

    // Audio
    let mut rows = match c.audio {
        Some(a) => {
            let warn = if a.underruns + a.overrun_frames > 0 {
                AMBER
            } else {
                WHITE
            };
            vec![
                kv("rate", format!("{} Hz", a.rate)),
                kv("latency", format!("{:.0} ms", a.latency_ms)),
                kvc("underruns", a.underruns.to_string(), warn),
                kvc("overrun frames", a.overrun_frames.to_string(), warn),
                // the audio queued ahead of the device (`pacing::Cushion`), and whether the
                // emulation thread is pacing on it rather than on the wall clock
                kvc(
                    "cushion",
                    format!(
                        "{:.0} ms{}",
                        s.audio_fill_ms,
                        if s.audio_paced { ", paced" } else { "" }
                    ),
                    if s.audio_paced { WHITE } else { GREY },
                ),
                kv("volume", volume_text(c.volume)),
            ]
        }
        None => vec![
            kvc("device", "off", GREY),
            kv("volume", volume_text(c.volume)),
        ],
    };
    // what is played, per channel: peak and RMS in dBFS with the held peak, the clip
    // indicator, the trace (`crate::meter`)
    if let Some(m) = c.more.meter {
        rows.push(Row::Head(
            "level".into(),
            if m.seen {
                "peak, rms dBFS".into()
            } else {
                "no audio yet".into()
            },
        ));
        rows.push(Row::Level("L".into(), m.levels[0]));
        rows.push(Row::Level("R".into(), m.levels[1]));
        rows.push(Row::Scope(m.scope.clone()));
    }
    sections.push(Section {
        beside: true,
        ..section("Audio", rows)
    });
    sections.extend(controls);

    // Display
    let d = c.display;
    let panel_state = match (d.seen, d.on, d.sleeping) {
        (false, ..) => "no frame yet".to_string(),
        (_, _, true) => "sleeping".to_string(),
        (_, false, _) => "off".to_string(),
        _ => "on".to_string(),
    };
    sections.push(section(
        "Display",
        vec![
            kv(
                "panel",
                format!("{panel_state}, TE {}, MADCTL {:02x}", d.te_pulses, d.madctl),
            ),
            kv("in the face", glass_text(&d)),
            kv("under the face", zoom_text(&d)),
        ],
    ));

    // CPU, memory, translator: a column per core
    let cores = &m.cores;
    if !cores.is_empty() {
        let cpu: Vec<Vec<Row>> = cores
            .iter()
            .zip(&mon.cores)
            .map(|(cm, r)| {
                let (mode, level) = metrics::mode_of(cm.ipend);
                let mode = match (cm.run, level) {
                    (CoreRun::Halted, _) => "halted".to_string(),
                    (CoreRun::Idle, Some(l)) => format!("idle, {mode} {}", metrics::level_name(l)),
                    (CoreRun::Idle, None) => format!("idle, {mode}"),
                    (_, Some(l)) => format!("{mode} {}", metrics::level_name(l)),
                    (_, None) => mode.to_string(),
                };
                let load = r
                    .load
                    .map_or_else(|| "-".to_string(), |l| format!("{:.0} %", l * 100.0));
                let ips = |v: Option<f64>| v.map_or_else(|| "-".to_string(), metrics::rate_fixed);
                let mut rows = vec![
                    Row::Head(cm.name.to_uppercase(), format!("load {load}")),
                    Row::Graph(
                        r.load_hist.values().collect(),
                        1.0,
                        GRAPH_LINE,
                        mon.sampled_s,
                    ),
                    // instructions a second, guest and host, each in a cell of its own
                    // (label left, figure right, tabular digits): neither moves the other
                    Row::Cells(vec![
                        ("guest /s".into(), ips(r.ips_guest)),
                        ("host /s".into(), ips(r.ips_host)),
                    ]),
                    kv("pc", format!("{:08x}", cm.pc)),
                    kv("mode", mode),
                    Row::Text(format!("where, of {} samples (1 s)", cm.samples), GREY),
                ];
                let places = cm.top.iter().filter(|p| p.samples > 0).take(where_n);
                let mut shown = 0;
                for p in places {
                    let pct = if cm.samples > 0 {
                        f64::from(p.samples) * 100.0 / f64::from(cm.samples)
                    } else {
                        0.0
                    };
                    // a place seen, but in fewer than one sample in a hundred
                    let pct = if pct < 1.0 {
                        "<1 %".to_string()
                    } else {
                        format!("{pct:.0} %")
                    };
                    rows.push(Row::Where(p.name.clone(), p.at.clone(), pct));
                    shown += 1;
                }
                rows.extend((shown..where_n).map(|_| Row::Text(String::new(), GREY)));
                rows
            })
            .collect();
        let mem: Vec<Vec<Row>> = cores
            .iter()
            .map(|cm| {
                let mut rows = vec![Row::Head(
                    cm.name.to_uppercase(),
                    "written / size".to_string(),
                )];
                for r in &cm.regions {
                    let w = r.written.map_or_else(|| "?".to_string(), metrics::bytes);
                    rows.push(kv(
                        &r.name,
                        format!("{w} / {}", metrics::bytes(u64::from(r.size))),
                    ));
                }
                rows.push(kv("sp", format!("{:08x}", cm.sp)));
                rows
            })
            .collect();
        // CPU, then Memory: under the face Memory heads the column with I/O
        sections.push(section("CPU", vec![Row::Columns(cpu)]));
        sections.push(section("Memory", vec![Row::Columns(mem)]));
    }

    // I/O
    let mut io: Vec<Row> = m.io.iter().map(|(l, v)| kv(l, v.clone())).collect();
    io.push(kv("MIDI inputs", c.midi_ins.to_string()));
    io.push(kv("inputs applied", s.inputs.to_string()));
    sections.push(section("I/O", io));

    // Translator
    if cores.iter().any(|c| c.translator.is_some()) {
        let tr: Vec<Vec<Row>> = cores
            .iter()
            .zip(&mon.cores)
            .map(|(cm, r)| match &cm.translator {
                Some(t) => vec![
                    Row::Head(cm.name.to_uppercase(), String::new()),
                    kv(
                        "blocks, host code",
                        format!("{}, {}", t.blocks, metrics::bytes(t.code_bytes as u64)),
                    ),
                    // compile time is measured by the translator only under EMU_XY_STATS
                    kvc(
                        "compiled, last s",
                        if t.compile_us > 0 {
                            format!("{} in {:.1} ms", r.compiled_1s, r.compile_ms_1s)
                        } else {
                            r.compiled_1s.to_string()
                        },
                        if r.compiled_1s > 200 || r.compile_ms_1s > 50.0 {
                            AMBER
                        } else {
                            WHITE
                        },
                    ),
                    kv(
                        "compiled",
                        if t.compile_us > 0 {
                            format!("{} in {:.2} s", t.compiled, t.compile_us as f64 / 1e6)
                        } else {
                            t.compiled.to_string()
                        },
                    ),
                    // nothing looked up: no cache, or every block in the pinned tier, whose
                    // code is not cached (docs/translator.md)
                    kv(
                        "code cache",
                        if t.cache_hits + t.cache_misses == 0 {
                            "not used".to_string()
                        } else {
                            format!("{} hit, {} missed", t.cache_hits, t.cache_misses)
                        },
                    ),
                    kv("invalidated", t.invalidations.to_string()),
                ],
                None => vec![Row::Text(format!("{}: interpreter", cm.name), GREY)],
            })
            .collect();
        sections.push(section("Translator", vec![Row::Columns(tr)]));
    }

    // Watches
    if !m.watches.is_empty() {
        sections.push(section(
            "Watches",
            m.watches.iter().map(|(n, v)| kv(n, v.clone())).collect(),
        ));
    }
    Panel {
        sections,
        ..Panel::default()
    }
}

/// The help text shown with the legend (Ctrl+H), from the live map.
pub fn help_lines(map: &KeyMap) -> Vec<String> {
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
            "Ctrl+D  the debug panel on/off",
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

    fn button<'a>(secs: &'a [Section], label: &str) -> &'a Button {
        secs.iter()
            .flat_map(|s| s.rows.iter())
            .find_map(|r| match r {
                Row::Buttons(b) => b.iter().find(|b| b.label == label),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no button {label}"))
    }

    #[test]
    fn the_settings_tab_offers_what_is_possible() {
        use crate::bootsrc::SettingsView;
        use crate::setup::BootChoice;
        // a new install: nothing imported, nothing downloaded
        let v = SettingsView {
            missing: Some("import a firmware folder".into()),
            can_apply: true,
            running: "nothing yet".into(),
            ..Default::default()
        };
        let secs = settings_sections(&v);
        let titles: Vec<&str> = secs.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["Firmware", "Bootloader", "Apply", "Files"]);
        assert!(
            !button(&secs, "Open folder").enabled,
            "no per-user folder in this view"
        );
        assert!(button(&secs, "Import firmware folder…").enabled);
        assert!(button(&secs, "Download waffle-boot").enabled);
        assert!(button(&secs, "waffle-boot").lit, "the default choice");
        assert!(
            !button(&secs, "Firmware's").enabled,
            "no firmware bootloader yet"
        );
        assert!(
            !button(&secs, "Bootloader file").enabled,
            "no file chosen yet"
        );
        assert!(
            !button(&secs, "Apply and restart").enabled,
            "something is missing"
        );
        // set up: firmware with its bootloader chosen, waffle-boot downloaded
        let v = SettingsView {
            folder: Some("/c/emu-xy".into()),
            firmware: Some("1.2.0, /fw".into()),
            firmware_bootloader: true,
            choice: BootChoice::Firmware,
            waffle_boot: Some("0.9.57".into()),
            can_apply: true,
            ..Default::default()
        };
        let secs = settings_sections(&v);
        assert!(button(&secs, "Firmware's").lit);
        assert!(!button(&secs, "waffle-boot").lit);
        assert!(button(&secs, "Update waffle-boot").enabled);
        assert!(button(&secs, "Apply and restart").enabled);
        assert!(button(&secs, "Open folder").enabled);
        // a --board window: the firmware's bootloader is not offered
        let v = SettingsView {
            board: Some("b.toml".into()),
            firmware_bootloader: true,
            ..v
        };
        assert!(!button(&settings_sections(&v), "Firmware's").enabled);
    }
    use crate::metrics::{CoreMetrics, Metrics, RegionUse, TranslatorFigures};
    use crate::platform::LEDS;
    use crate::view::screen_size;

    fn overlap(a: Rect, b: Rect) -> bool {
        a.0 < b.0 + b.2 && b.0 < a.0 + a.2 && a.1 < b.1 + b.3 && b.1 < a.1 + a.3
    }

    fn geo(o: Orientation, ui: u32, density: u32, zoom: DisplayZoom, panel: bool) -> Geometry {
        Geometry {
            orientation: o,
            ui,
            density,
            zoom,
            panel,
        }
    }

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
            note: None,
            volume: 0x7fff,
            display: DisplayInfo::default(),
            more: More::default(),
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
                assert_eq!(p.1, l.face_wh.1.min(size.1), "{why}");
                if l.k > MIN_K * d as f32 {
                    assert!(!overlap(face, p), "{why}");
                    assert!(p.3 >= PANEL_MIN_H * ui * d, "{why}");
                }
                // the display inside the face's lit area (to the pixel it is rounded to)
                let (lx, ly, lw, lh) = face::face().lit();
                let s = l.screen;
                assert!(s.0 as f32 >= l.face_at.0 as f32 + lx * l.k - 0.5, "{why}");
                assert!(s.1 as f32 >= ly * l.k - 0.5, "{why}");
                assert!((s.0 + s.2) as f32 <= l.face_at.0 as f32 + (lx + lw) * l.k + 1.0);
                assert!((s.1 + s.3) as f32 <= (ly + lh) * l.k + 1.0, "{why}");
                // collapsed: no panel, the face larger or the same
                let c = layout(&land(ui, d, false), size);
                assert!(c.panel.is_none());
                assert!(c.k >= l.k);
                assert!(c.face_at.0 + c.face_wh.0 <= size.0 || c.k == MIN_K * d as f32);
            }
        }
        // The natural size shows the face at the width asked and the panel under it.
        let (w, h) = natural_size(&land(1, 1, true), 900);
        assert_eq!((w, h), (900, 328 + PANEL_H));
        let l = layout(&land(1, 1, true), (w, h));
        assert_eq!((l.k, l.face_wh), (0.9, (900, 328)));
        assert_eq!(l.panel, Some((0, 328, 900, PANEL_H)));
        assert_eq!(natural_size(&land(1, 1, false), 1000), (1000, 364));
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
                (1000, 364 + 2 * g + dh)
            );
        }
        // a face too narrow for the zoom set: the largest lower zoom that fits it
        let o = Orientation::Landscape;
        assert_eq!(
            natural_size(&geo(o, 1, 1, DisplayZoom::X2, false), 900),
            (900, 328 + 2 * g + 333)
        );
        assert_eq!(
            natural_size(&geo(o, 1, 1, DisplayZoom::X2, false), 600),
            (600, 218 + 2 * g + UI_H)
        );
        // the panel takes what the face and the display leave of the screen, its least
        // height at least
        assert_eq!(
            natural_size(&geo(o, 1, 1, DisplayZoom::X2, true), 1000).1,
            SCREEN_H
        );
        assert_eq!(
            natural_size(&geo(o, 1, 1, DisplayZoom::X2, true), 1200).1,
            437 + 2 * g + 444 + PANEL_MIN_H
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
            assert_eq!(size, (1200, 437 + PANEL_H), "d {d}");
            let l = layout(&g, px(size, d));
            assert_eq!((l.width, l.height), (1200 * d, (437 + PANEL_H) * d));
            assert_eq!(l.display.2, 0, "no display under the face");
            let p = l.panel.unwrap();
            assert_eq!((p.0, p.1 + p.3, p.2), (0, l.height, l.width));
            assert_eq!(p.1, l.face_wh.1);
        }
        assert_eq!(
            natural_size(&land(2, 1, true), default_face_w(2)),
            (1200, 437 + 2 * PANEL_H)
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
                assert_eq!(
                    l.display,
                    (x, l.face_wh.1 + gap, w * d, h * d),
                    "d {d} {z:?}"
                );
                assert_eq!(l.panel.unwrap().1, l.face_wh.1 + 2 * gap + h * d);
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
                                assert_eq!(hit(&l, cx, cy), None, "{why}");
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
        assert!(h <= SCREEN_H, "{h}");
        // laid out, the face snaps down to draw its glass 1:2, which leaves the display 2x
        let l = layout(&g, (3000, h));
        assert_eq!((l.screen.2, l.screen.3), (UI_W / 2, UI_H / 2));
        assert_eq!((l.display.2, l.display.3), (2 * UI_W, 2 * UI_H));
    }

    /// A key's centre, and a point a few pixels off it, hit that key at every density (the
    /// face's scale is snapped in device pixels, so it is not the same in points at each).
    #[test]
    fn hits_through_the_window() {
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
                for i in 0..LEDS {
                    let want = match face::encoder_of(i as u8) {
                        Some(n) => Target::Encoder(n),
                        None => Target::Key(i as u8),
                    };
                    let ((cx, cy), _) = face::face().key_centre(i);
                    let (x, y) = at(cx, cy);
                    assert_eq!(hit(&l, x, y), Some(want), "key {i} {size:?} d {d}");
                    let off = 3.0 * d as f32;
                    assert_eq!(hit(&l, x + off, y - off), Some(want), "key {i} {size:?}");
                    // from points: the same place
                    let (px_, py_) = l.from_points((x / d as f32, y / d as f32));
                    assert_eq!(hit(&l, px_, py_), Some(want));
                }
                let (vx, vy) = face::face().volume_centre();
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
    fn where_lists_follow_the_panel_height() {
        let mon = busy_monitor_with(30);
        let st = Status::default();
        let ctx = context(&st);
        // CPU, Memory, I/O: Memory heads the column with I/O under the face
        let p = panel_with(&ctx, &mon, WHERE_MIN);
        let at = |t: &str| p.sections.iter().position(|s| s.title == t).unwrap();
        assert_eq!((at("CPU") + 1, at("Memory") + 1), (at("Memory"), at("I/O")));
        // the entries shown in each core's list, and the rows each list takes
        let lists = |p: &Panel| -> Vec<(usize, usize)> {
            let cpu = p.sections.iter().find(|s| s.title == "CPU").unwrap();
            let Row::Columns(cols) = &cpu.rows[0] else {
                panic!("columns")
            };
            cols.iter()
                .map(|c| {
                    let at = c
                        .iter()
                        .position(|r| matches!(r, Row::Text(t, _) if t.starts_with("where")))
                        .unwrap();
                    let n = c[at + 1..]
                        .iter()
                        .filter(|r| matches!(r, Row::Where(..)))
                        .count();
                    (n, c.len() - at - 1)
                })
                .collect()
        };
        // each list as long as asked (the window fits it to the panel's room: `gui::window`)
        for n in WHERE_MIN..=WHERE_MAX {
            assert_eq!(lists(&panel_with(&ctx, &mon, n)), [(n, n), (n, n)]);
        }
        assert_eq!(lists(&panel(&ctx, &mon)), [(5, 5), (5, 5)]);
        // few places: the lists keep their length with blank rows; no entry without samples
        let few = busy_monitor_with(4);
        let p = panel_with(&ctx, &few, 12);
        let ls = lists(&p);
        assert_eq!(ls[0], ls[1]);
        assert_eq!(ls[0], (2, 12));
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
        let pcts: Vec<&str> = p
            .sections
            .iter()
            .flat_map(|s| &s.rows)
            .filter_map(|r| match r {
                Row::Columns(c) => Some(c),
                _ => None,
            })
            .flatten()
            .flatten()
            .filter_map(|r| match r {
                Row::Where(_, _, v) => Some(v.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(pcts, ["<1 %"]);
        assert!(ls[0].1 > WHERE_MIN);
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

    /// The title names the program, the platform and the board, and nothing that changes as
    /// the machine runs.
    #[test]
    fn the_title_is_quiet() {
        let a = Status {
            platform: "OS BOARD (translator)".into(),
            ..Status::default()
        };
        let b = Status {
            guest_ns: 12_345_000_000,
            speed: Some(0.97),
            paused: true,
            throttled: false,
            recording: true,
            audio_fill_ms: 85.0,
            audio_paced: true,
            audio_underruns: 7,
            inputs: 40,
            ..a.clone()
        };
        let t = title(&a, Some("board.toml"));
        assert_eq!(t, "emu-xy  OS BOARD (translator)  board.toml");
        assert_eq!(title(&b, Some("board.toml")), t);
        assert_eq!(title(&Status::default(), None), "emu-xy");
    }

    #[test]
    fn the_audio_meter_and_the_hint_are_in_the_panel() {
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
            more: More {
                hint: Some("Ctrl+Shift+R starts the emulator again"),
                meter: Some(&view),
                ..More::default()
            },
            ..context(&s)
        };
        let p = panel(&ctx, &Monitor::new());
        let run = &p.sections[0].rows;
        assert_eq!(
            run.last(),
            Some(&Row::Text(
                "Ctrl+Shift+R starts the emulator again".into(),
                AMBER
            ))
        );
        let audio = &p.sections[1].rows;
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
            platform: "fake".into(),
            guest_ns: 1_234_500_000,
            speed: Some(1.0 / 28.0),
            paused: true,
            stopped: Some("x".into()),
            ..Status::default()
        };
        let a = AudioReport {
            rate: 48_000,
            latency_ms: 85.4,
            underruns: 3,
            overrun_frames: 0,
        };
        let ctx = Context {
            status: &s,
            audio: Some(&a),
            midi_ins: 2,
            note: Some("saved shot.png"),
            volume: 0x4000,
            display: DisplayInfo::default(),
            more: More::default(),
        };
        let p = panel(&ctx, &Monitor::new());
        let all: Vec<&Row> = p.sections.iter().flat_map(|s| &s.rows).collect();
        let find = |l: &str| {
            all.iter().find_map(|r| match r {
                Row::Kv(k, v, c) if k == l => Some((v.clone(), *c)),
                _ => None,
            })
        };
        assert_eq!(find("guest time"), Some(("1.234 s".into(), WHITE)));
        assert_eq!(find("speed"), Some(("0.04x".into(), RED)));
        assert_eq!(find("state").map(|v| v.1), Some(RED));
        assert_eq!(find("underruns"), Some(("3".into(), AMBER)));
        assert_eq!(find("overrun frames"), Some(("0".into(), AMBER)));
        assert_eq!(find("volume").map(|v| v.0), Some("50% (-12.0 dB)".into()));
        assert_eq!(find("MIDI inputs").map(|v| v.0), Some("2".into()));
        assert!(all
            .iter()
            .any(|r| matches!(r, Row::Text(t, c) if t == "STOPPED: x" && *c == RED)));
        // no cores, no CPU section
        assert!(!p.sections.iter().any(|s| s.title == "CPU"));
        let info = |shown, density, zoom| DisplayInfo {
            src: (480, 222),
            shown,
            density,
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
        assert_eq!(speed_color(Some(0.99)), GREEN);
        assert_eq!(speed_color(Some(0.8)), AMBER);
        assert_eq!(speed_color(None), GREY);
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
        let h = help_lines(&KeyMap::default_map());
        assert!(h.iter().any(|l| l == "Encoder 1 keys: UP/DOWN"), "{h:?}");
        assert!(h.iter().any(|l| l.contains("notes 53-76")));
        assert!(h.iter().any(|l| l.contains("turns encoder 1")));
        assert!(h.iter().any(|l| l.starts_with("Ctrl+Z")));
        let mut m = KeyMap::default_map();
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
    fn the_debugger_folds_and_keeps_the_command_line() {
        let st = Status::default();
        let view = nop_view();
        let mut dbg = crate::debugger::DebuggerUi::new();
        (dbg.open, dbg.focused) = (true, true);
        let mon = Monitor::new();
        // the command line is the footer (the window's text field at the panel's foot)
        assert!(matches!(dbg.footer().last(), Some(Row::Input(..))));
        // folded: the header only (`gui::panel` draws no rows of a folded section)
        let c = context(&st);
        let open = dbg.sections_sized(Some(&view), &st, &[], (2, 4));
        dbg.run("fold reg");
        assert!(dbg.is_folded("Registers"));
        let folded = dbg.sections_sized(Some(&view), &st, &[], (2, 4));
        let regs = |v: &[Section]| v.iter().find(|s| s.title == "Registers").cloned();
        assert_eq!(regs(&open).map(|s| s.fold), Some(Some(false)));
        assert_eq!(regs(&folded).map(|s| s.fold), Some(Some(true)));
        let more = More {
            debug: Some(&folded),
            ..c.more
        };
        let p = panel_with(&Context { more, ..c }, &mon, WHERE_MIN);
        assert!(p
            .sections
            .iter()
            .any(|s| s.title == "Registers" && s.fold == Some(true)));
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
        assert!(!help_lines(&KeyMap::default_map())
            .iter()
            .any(|l| l.contains("Escape  quit") || l.contains("or Escape")));
    }

    #[test]
    fn the_controls_are_buttons_in_the_panel() {
        let rows = control_rows(None, Some(75_000_000_000), true, Some("/p/x.png"));
        let Row::Buttons(b) = &rows[0] else {
            panic!("{:?}", rows[0])
        };
        let what = |b: &[Button]| b.iter().map(|b| b.what).collect::<Vec<_>>();
        assert_eq!(
            what(b),
            [PanelButton::Restart, PanelButton::RestartBootloader]
        );
        assert!(b.iter().all(|b| b.enabled));
        let Row::Buttons(b) = &rows[1] else {
            panic!("{:?}", rows[1])
        };
        assert_eq!(b[2].label, "Stop  REC 01:15");
        assert!(b[2].lit && b[3].lit);
        assert_eq!(
            what(b),
            [
                PanelButton::ShotDisplay,
                PanelButton::ShotWindow,
                PanelButton::Video,
                PanelButton::EditKeys
            ]
        );
        assert!(rows.contains(&kv("last saved", "/p/x.png")));
        // greyed with the reason
        let rows = control_rows(Some("no"), None, false, None);
        let Row::Buttons(b) = &rows[0] else {
            panic!("{:?}", rows[0])
        };
        assert!(b.iter().all(|b| !b.enabled));
        assert!(rows.contains(&Row::Text("no".into(), AMBER)));
        // in the panel after Run and Audio, the video in Run (drawn and clicked: `gui::window`)
        let mut s = Status {
            platform: "FAKE".into(),
            ..Status::default()
        };
        s.video = Some(3_000_000_000);
        let rows = control_rows(None, s.video, false, None);
        let ctx = Context {
            more: More {
                controls: Some(&rows),
                ..More::default()
            },
            ..context(&s)
        };
        let p = panel(&ctx, &Monitor::new());
        let titles: Vec<&str> = p.sections.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(&titles[..4], ["Run", "Audio", "Controls", "Display"]);
        assert!(p.sections[0].rows.contains(&kvc("video", "REC 00:03", RED)));
    }

    #[test]
    fn the_key_editor_takes_the_monitors_place() {
        let s = Status {
            platform: "FAKE".into(),
            ..Status::default()
        };
        let mut e = crate::keyedit::KeyEditor::default();
        e.set_on(true);
        let keys = e.sections(&KeyMap::default_map(), "/c/keymap.txt");
        let rows = control_rows(None, None, true, None);
        let ctx = Context {
            more: More {
                controls: Some(&rows),
                keys: Some(&keys),
                ..More::default()
            },
            ..context(&s)
        };
        let p = panel(&ctx, &Monitor::new());
        let titles: Vec<&str> = p.sections.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["Run", "Controls", "Keys", "Key map"]);
        assert_eq!(volume_text(crate::keymap::DEFAULT_VOLUME), "70% (-6.2 dB)");
        assert_eq!(volume_text(0), "0% (silent)");
    }
}
