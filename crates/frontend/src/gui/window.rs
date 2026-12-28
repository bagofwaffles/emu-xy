//! The window in egui: the toolbar (`crate::gui::toolbar`), the device on its background
//! (`crate::gui::face_view`, `crate::gui::unit_view`), under it a message when there is one and
//! the tabs (`crate::gui::strips`), then the panel with the tab's page (Monitors, Debugger, Keys:
//! the panel model's sections, `crate::gui::panel`; Storage: `crate::gui::storage`), hidden with
//! Ctrl+D, and the foot. The TX-6, taller than wide, has the panel beside it. What a click asks
//! for comes back as [`UiEvent`]s; the window's loop (`src/bin/emu-xy-gui.rs`) does it, through
//! the same code as the hotkeys.

use std::path::PathBuf;

use eframe::egui::{self, pos2, vec2, Color32, Rect, RichText, Stroke, Ui, UiBuilder, Vec2};

use super::panel::{self, Metric, PanelEvent};
use super::size::{Share, Shows};
use super::{rgb, strips, toolbar};
use crate::runner::Status;
use crate::ui::{palette as pal, DisplayZoom, Hotkey, Section};
use crate::view::Orientation;

/// The panel's tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    /// The monitors (Run, Audio, Controls, Display, CPU, Memory, I/O, Translator, Watches).
    Monitors,
    /// The debugger (Ctrl+E).
    Debugger,
    /// The key editor (Ctrl+K).
    Keys,
    /// The storage browser (View > Storage, [`super::storage`]).
    Storage,
}

impl Tab {
    /// Whether the unit has it: the TX-6's machine has no debugger and no storage to look into.
    pub fn of(self, model: images::Model) -> bool {
        model.on_the_board() || !matches!(self, Tab::Debugger | Tab::Storage)
    }

    /// What it is called for `model`: the TX-6's shows what is plugged into it.
    pub fn name(self, model: images::Model) -> &'static str {
        match self {
            Tab::Monitors if !model.on_the_board() => "Connections",
            Tab::Monitors => "Monitors",
            Tab::Debugger => "Debugger",
            Tab::Keys => "Keys",
            Tab::Storage => "Storage",
        }
    }
}

/// What the window's chrome asked for this frame.
#[derive(Clone, Debug, PartialEq)]
pub enum UiEvent {
    /// A menu item: what its hotkey does (`shift`: with Shift, as Ctrl+Shift+G).
    Hotkey(Hotkey, bool),
    /// A click on the panel.
    Panel(PanelEvent),
    /// A tab chosen.
    Tab(Tab),
    /// File > Save snapshot as…, Load snapshot from…, Replay a recording from…: a file
    /// dialog's choice.
    SaveSnapshotAs(PathBuf),
    LoadSnapshotFrom(PathBuf),
    ReplayFrom(PathBuf),
    /// Files dropped on the window.
    Dropped(Vec<PathBuf>),
    /// The command line took the keyboard (a click in it) or gave it back.
    LineFocus(bool),
    /// The Storage tab, or a storage item of the menus.
    Storage(super::storage::StorageEvent),
    /// The set-up page.
    Settings(super::settings::SettingsEvent),
    /// The notice of a newer release.
    Update(super::update::UpdateEvent),
    /// What is plugged into the TX-6.
    Unit(super::unit_panel::UnitEvent),
    /// This device in place of the one shown.
    Device(images::Model),
    /// The answer to whether the other device is to be started now.
    Switch(bool),
    /// The Settings window.
    OpenSettings,
    /// A file, in Finder or Explorer.
    ShowFile(PathBuf),
    /// Ask now whether there is a newer version.
    CheckUpdates,
    /// Show what this program is, or no more.
    About(bool),
    /// The window as large as one that nobody resized.
    DefaultSize,
}

/// The view's switches the menus show checked.
#[derive(Clone, Copy, Debug, Default)]
pub struct Switches {
    pub orientation: Orientation,
    pub zoom: DisplayZoom,
    pub swap_rb: bool,
    pub invert: bool,
    pub help: bool,
    /// The window is attached to a listening emulator (Ctrl+Q detaches).
    pub attached: bool,
}

/// Everything the chrome draws.
pub struct Chrome<'a> {
    pub status: &'a Status,
    pub tab: Tab,
    /// The panel shown (Ctrl+D).
    pub panel: bool,
    /// The panel's width at UI scale 1, points; times `scale`.
    pub scale: u32,
    pub monitors: &'a [Section],
    pub debugger: &'a [Section],
    pub keys: &'a crate::keyedit::KeysView,
    /// The set-up page, in place of the tab's while the device is not [`Chrome::ready`].
    pub setup: Option<&'a super::settings::SettingsView>,
    /// No device was chosen yet, and none has firmware: all three are on the stage.
    pub first: bool,
    /// The device asked for in place of the one that runs, until the user has said yes or no.
    pub switch: Option<images::Model>,
    /// The Storage tab's state (`None`: the tab is not offered).
    pub storage: Option<&'a mut super::storage::StorageView>,
    /// The debugger's last error or output, and its colour.
    pub note: Option<(&'a str, u32)>,
    /// The command line's prompt (`master >`), its text, and whether it has the keyboard.
    pub prompt: &'a str,
    pub line: &'a mut String,
    pub line_focused: bool,
    /// The help (Ctrl+H), when shown.
    pub help: Option<&'a [String]>,
    /// What the foot says, and a hint after it (amber).
    pub said: &'a strips::Note,
    pub hint: Option<&'a str>,
    /// The devices, for the menu under the device's name.
    pub devices: &'a [toolbar::DeviceRow],
    /// The device has all it needs to start.
    pub ready: bool,
    /// Why it cannot be restarted from here.
    pub restart_why: Option<&'a str>,
    /// The TX-6's colour.
    pub finish: crate::tx6::Finish,
    /// What this program is, shown over the window.
    pub about: bool,
    pub switches: Switches,
    /// Scroll the debugger's sections to the top (its `help`).
    pub debugger_to_top: bool,
    /// How long the start-up phase in the status has been shown (`crate::gui::startup`).
    pub startup_elapsed: std::time::Duration,
    /// The meter drawn live and the audio view.
    pub live: panel::Live<'a>,
    /// What the bar under the device shows while the panel is hidden.
    pub bar: strips::Bar<'a>,
    /// The menu bar drawn in the window (not on macOS: the menus are the system's,
    /// `crate::gui::native_menu`).
    pub menu_bar: bool,
    /// The notice of a newer release.
    pub update: &'a super::update::NoticeView,
    /// What is plugged into the TX-6, over the monitors; it is also what says that the panel goes
    /// beside the unit, which is taller than wide.
    pub unit: Option<super::unit_panel::UnitPanel<'a>>,
}

/// What [`draw`] gives back: the events, the column's rectangle (points: the face and the
/// displays go there), and for the monitors and the debugger the room left over in their
/// scrolling area (negative: what did not fit) with a row's height, so the window can make the
/// "where" lists and the Code listing as long as fits.
#[derive(Clone, Debug)]
pub struct Drawn {
    pub events: Vec<UiEvent>,
    pub column: egui::Rect,
    pub spare: Option<(Tab, f32, f32)>,
    /// The height of the message under the device (none: 0).
    pub message: f32,
}

/// The menus' state from what the chrome draws.
pub fn menu_state<'a>(c: &Chrome<'a>) -> super::menu::State<'a> {
    super::menu::State {
        status: c.status,
        tab: c.tab,
        panel: c.panel,
        switches: c.switches,
        audio_view: c.live.audio_view,
    }
}

/// The panel: the tab's page.
fn side(ui: &mut Ui, c: &mut Chrome, d: &mut Drawn) {
    let mut ev = Vec::new();
    let area = |salt: &str| {
        egui::ScrollArea::vertical()
            .id_salt(salt)
            .auto_shrink([false, false])
    };
    if !c.ready {
        if let Some(v) = c.setup {
            let mut ev = Vec::new();
            super::setup::show(ui, v, c.first, &mut ev);
            d.events.extend(ev.into_iter().map(UiEvent::Settings));
        }
        return;
    }
    match c.tab {
        Tab::Storage => {
            if let Some(v) = c.storage.as_deref_mut() {
                let mut ev = Vec::new();
                super::storage::show(ui, v, &mut ev);
                d.events.extend(ev.into_iter().map(UiEvent::Storage));
            }
        }
        Tab::Keys => super::keys::show(ui, c.keys, &mut ev),
        Tab::Debugger => {
            command_line(ui, c, &mut d.events);
            let mut area = area("debugger");
            if c.debugger_to_top {
                area = area.vertical_scroll_offset(0.0);
            }
            area.show(ui, |ui| panel::sections(ui, c.debugger, c.live, &mut ev));
        }
        Tab::Monitors => {
            let mut unit = Vec::new();
            let o = area("monitors").show(ui, |ui| {
                if let Some(u) = &c.unit {
                    super::unit_panel::show(ui, u, &mut unit);
                }
                panel::monitors(ui, c.monitors, c.live, &mut ev);
            });
            let row = panel::table_row(&Metric::of(ui));
            d.spare = Some((c.tab, o.inner_rect.height() - o.content_size.y, row));
            d.events.extend(unit.into_iter().map(UiEvent::Unit));
        }
    }
    d.events.extend(ev.into_iter().map(UiEvent::Panel));
}

/// The debugger's command line and, under it, what the last command said (Enter runs it, Up and
/// Down its history, Tab the other core, Escape gives the keys back to the device).
fn command_line(ui: &mut Ui, c: &mut Chrome, out: &mut Vec<UiEvent>) {
    let s = Metric::of(ui).s;
    ui.horizontal(|ui| {
        ui.label(RichText::new(c.prompt).monospace().color(rgb(pal::TEXT)));
        let id = egui::Id::unique("debugger-command-line");
        let r = ui.add(
            egui::TextEdit::singleline(c.line)
                .id(id)
                .font(egui::TextStyle::Monospace)
                .hint_text("Type a command, or help")
                .desired_width(f32::INFINITY)
                .align(egui::Align2::LEFT_CENTER)
                .char_limit(96),
        );
        super::controls::field_ring(ui, &r);
        // what egui did with the focus this frame (a click in the line gives it, one elsewhere
        // takes it) is asked before the window's own say, which would undo it
        let frame = ui.ctx().cumulative_frame_nr();
        let had = ui
            .data(|d| d.get_temp::<u64>(id))
            .is_some_and(|n| n + 1 == frame);
        match (c.line_focused, r.has_focus()) {
            (true, false) if had => out.push(UiEvent::LineFocus(false)),
            (true, false) => r.request_focus(),
            (false, true) if !had => out.push(UiEvent::LineFocus(true)),
            (false, true) => r.surrender_focus(),
            _ => {}
        }
        if r.has_focus() {
            ui.data_mut(|d| d.insert_temp(id, frame));
        }
    });
    if let Some((n, col)) = c.note {
        ui.add_space(2.0 * s);
        ui.add(egui::Label::new(RichText::new(n).color(rgb(col))).wrap());
    }
    ui.add_space(8.0 * s);
}

/// The help (Ctrl+H) as a window: the hotkeys and what the mouse does, from the map in use.
fn help(ctx: &egui::Context, lines: &[String], out: &mut Vec<UiEvent>) {
    let mut open = true;
    egui::Window::new("Keys and shortcuts")
        .open(&mut open)
        .resizable(true)
        .default_width(520.0)
        .default_height(300.0)
        // over the enlarged display, leaving the face and its legend in view
        .pivot(egui::Align2::LEFT_BOTTOM)
        .default_pos(ctx.content_rect().left_bottom() + egui::vec2(12.0, -40.0))
        .show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                for l in lines {
                    ui.label(RichText::new(l).color(rgb(pal::TEXT)));
                }
            });
        });
    if !open {
        out.push(UiEvent::Hotkey(Hotkey::ToggleHelp, false));
    }
}

/// Help > About emu-xy, where the system has no place of its own for it.
fn about(ctx: &egui::Context, out: &mut Vec<UiEvent>) {
    let mut open = true;
    egui::Window::new("About emu-xy")
        .open(&mut open)
        .resizable(false)
        .collapsible(false)
        .pivot(egui::Align2::CENTER_CENTER)
        .default_pos(ctx.content_rect().center())
        .show(ctx, |ui| {
            ui.set_width(300.0 * Metric::of(ui).s);
            ui.label(format!("Version {}", host::VERSION));
            let t = "An emulator for the OP-XY, the OP-1 Field and the TX-6. It is not made or \
                     endorsed by the maker of these devices.";
            ui.add(egui::Label::new(RichText::new(t).color(rgb(pal::DIM))).wrap());
        });
    if !open {
        out.push(UiEvent::About(false));
    }
}

/// What the window shows, as far as its size goes.
pub fn shows(c: &Chrome) -> Shows {
    Shows {
        beside: c.unit.is_some() && !c.first,
        // what is missing for the start is always shown
        panel: c.panel || !c.ready,
        ui: c.scale,
        zoom: c.switches.zoom,
        orientation: c.switches.orientation,
        message: 0.0,
    }
}

/// Draw the chrome around the column; the column's rectangle is in [`Drawn::column`]. The device
/// and the panel share the window as in one that nobody resized ([`draw_with`]: as told).
pub fn draw(ui: &mut Ui, c: &mut Chrome) -> Drawn {
    let share = Share::plain(&shows(c), 1.0, ui.max_rect().size());
    draw_with(ui, c, &share)
}

/// [`draw`], the device and the panel sharing the window as `share` says.
pub fn draw_with(ui: &mut Ui, c: &mut Chrome, share: &Share) -> Drawn {
    let mut d = Drawn {
        events: Vec::new(),
        column: egui::Rect::NOTHING,
        spare: None,
        message: 0.0,
    };
    let ctx = ui.ctx().clone();
    super::follow(&ctx);
    let message = strips::message_of(c);
    let Shows { beside, panel, .. } = shows(c);
    let s = Metric::of(ui).s;
    let z = zones(
        ui.max_rect(),
        &Asked {
            s: Metric::of(ui).s,
            message: strips::message_height(ui, message),
            tabs: !c.first,
            beside,
        },
        share,
    );
    d.column = z.stage;
    d.message = z.message.height();
    let mut part = |name: &str, r: Rect, fill: u32| {
        let mut u = ui.new_child(UiBuilder::new().max_rect(r).id_salt(name));
        u.shrink_clip_rect(r);
        u.painter()
            .rect_filled(r, egui::CornerRadius::ZERO, rgb(fill));
        u
    };
    let stage = part("stage", z.stage, pal::STAGE);
    if c.first {
        all_three(&stage, z.stage, c);
    }
    let mut tools = part("toolbar", z.tools, pal::BAR);
    let line = Stroke::new(1.0, rgb(pal::LINE));
    tools
        .painter()
        .hline(z.tools.x_range(), z.tools.bottom() - 0.5, line);
    toolbar::show(&mut tools, c, &mut d.events);
    if let Some(m) = message {
        strips::message(
            &mut part("message", z.message, pal::PANEL_BG),
            m,
            c,
            &mut d.events,
        );
    }
    if !c.first {
        strips::tabs(&mut part("tabs", z.tabs, pal::BAR), c, &mut d.events);
    }
    strips::foot(&mut part("foot", z.foot, pal::BAR), c, &mut d.events);
    if z.panel.is_positive() {
        part("panel", z.panel, pal::PANEL_BG);
    }
    // not in what there is of it while the window is getting larger
    if panel && z.panel.width() > 100.0 * s && z.panel.height() > 60.0 * s {
        let mut u = part("panel", z.panel, pal::PANEL_BG);
        let p = u.painter();
        if beside {
            p.vline(z.panel.left() + 0.5, z.panel.y_range(), line);
        } else if c.first {
            p.hline(z.panel.x_range(), z.panel.top() + 0.5, line);
        }
        let inner = z.panel.shrink2(egui::vec2(18.0, 14.0) * s);
        let mut u = u.new_child(UiBuilder::new().max_rect(inner));
        side(&mut u, c, &mut d);
    }
    if let Some(lines) = c.help {
        help(&ctx, lines, &mut d.events);
    }
    if c.about {
        about(&ctx, &mut d.events);
    }
    let dropped: Vec<PathBuf> = ctx.input(|i| {
        i.raw
            .dropped_files
            .iter()
            .map(|f| f.path().to_path_buf())
            .collect()
    });
    if !dropped.is_empty() {
        d.events.push(UiEvent::Dropped(dropped));
    }
    d
}

/// The devices this computer can run, side by side on the stage: the first start's.
fn all_three(ui: &Ui, stage: Rect, c: &Chrome) {
    // each one's part of the width: the TX-6 is a third as wide as the others
    let of = |m: images::Model| if m.on_the_board() { 0.36 } else { 0.105 };
    let shown: Vec<_> = c
        .devices
        .iter()
        .filter(|d| d.here)
        .map(|d| d.model)
        .collect();
    let gap = 0.05;
    let all: f32 = shown.iter().map(|m| of(*m)).sum::<f32>() + gap * (shown.len() as f32 - 1.0);
    let room = stage.shrink(STAGE_LEAST_MARGIN);
    // as wide as leaves the tallest inside
    let tall = |w: f32| {
        let h = shown.iter().map(|m| of(*m) * w / super::thumbs::shape(*m));
        h.fold(0.0, f32::max)
    };
    let w = room
        .width()
        .min(room.width() * room.height() / tall(room.width()).max(1.0));
    let mut x = room.center().x - all * w / 2.0;
    for m in shown {
        let r = Rect::from_min_size(pos2(x, room.top()), vec2(of(m) * w, room.height()));
        super::thumbs::paint(ui, r, m, c.finish, 1.0);
        x = r.right() + gap * w;
    }
}

/// The least the devices of the first start keep from the stage's edges, points.
const STAGE_LEAST_MARGIN: f32 = 20.0;

/// The TX-6's margin on its background, points.
const UNIT_MARGIN: f32 = 20.0;

/// How wide the panel beside the TX-6 is, points at UI scale 1.
pub(super) const BESIDE_W: f32 = 440.0;

/// Its width in a window `w` wide.
pub(super) fn beside_w(w: f32, s: f32) -> f32 {
    (BESIDE_W * s).min(w * 0.55).round()
}

/// What the window's parts are laid out from.
struct Asked {
    s: f32,
    /// The message's height (none: 0).
    message: f32,
    /// There are tabs.
    tabs: bool,
    /// The panel goes beside the device, which is taller than wide.
    beside: bool,
}

/// Where the window's parts are.
#[derive(Clone, Copy, Debug)]
struct Zones {
    tools: Rect,
    /// The device on its background.
    stage: Rect,
    message: Rect,
    tabs: Rect,
    panel: Rect,
    foot: Rect,
}

/// The parts of a window's inside `all`: the toolbar at the top and the foot at the bottom,
/// between them the device, the message and the tabs under it, and the panel under those, or
/// beside all three. `share`: how much of it the device gets.
fn zones(all: Rect, a: &Asked, share: &Share) -> Zones {
    let y = |from: f32, h: f32| Rect::from_min_size(pos2(all.left(), from), vec2(all.width(), h));
    let tools = y(all.top(), toolbar::HEIGHT * a.s);
    let foot_h = strips::FOOT_H * a.s;
    let foot = y(all.bottom() - foot_h, foot_h);
    let mid = Rect::from_min_max(tools.left_bottom(), foot.right_top());
    let (left, side) = if a.beside {
        mid.split_left_right_at_x(mid.left() + share.stage.x.min(mid.width()))
    } else {
        (mid, Rect::NOTHING)
    };
    let tabs_h = if a.tabs { strips::TABS_H * a.s } else { 0.0 };
    let takes = share.message.map_or(a.message, |most| a.message.min(most));
    let room = left.height() - tabs_h - takes;
    let h = share.stage.y.min(room - share.least).max(1.0);
    let (stage, rest) = left.split_top_bottom_at_y(left.top() + h);
    let (_, rest) = rest.split_top_bottom_at_y(rest.top() + takes);
    let message = y(rest.top() - a.message, a.message).with_max_x(left.right());
    let (tabs, under) = rest.split_top_bottom_at_y(rest.top() + tabs_h);
    Zones {
        tools,
        stage,
        message,
        tabs,
        panel: if a.beside { side } else { under },
        foot,
    }
}

/// The height of what is over and under the device and its panel, points at UI scale 1.
pub const CHROME_H: f32 = toolbar::HEIGHT + strips::TABS_H + strips::FOOT_H;

/// The narrowest and the lowest the window gets, points: the toolbar's row with all that never
/// goes from it, the menus included, and the device over a panel.
pub const LEAST: Vec2 = vec2(840.0, 480.0);

/// The window's size, points, for one that would like `size` on a screen of `monitor` points:
/// with room for the system's own bars, and not under [`LEAST`].
pub fn fit_screen(size: Vec2, monitor: Vec2) -> Vec2 {
    // Windows' taskbar is 48 points high and a title bar 32; macOS has 25 to 38 and 28, and the
    // Dock, which windows may stand behind
    let room = monitor - vec2(16.0, 96.0);
    if monitor.x < 100.0 || monitor.y < 100.0 {
        return size;
    }
    size.min(room).max(LEAST.min(room))
}

/// A window frame with the TX-6 in the column, the mouse and the held keys on it, and the panel
/// beside it. Returns what [`draw`] does and what was done on the unit.
pub fn frame_beside(
    ui: &mut Ui,
    c: &mut Chrome,
    view: &mut super::unit_view::UnitView,
    shown: super::unit_view::Shown,
    mapper: &mut crate::keymap::Mapper,
    share: &Share,
) -> (Drawn, super::unit_view::Done) {
    let drawn = draw_with(ui, c, share);
    let room = drawn.column.shrink(UNIT_MARGIN);
    let mut over = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(drawn.column)
            .id_salt("unit"),
    );
    let done = if c.first {
        Default::default()
    } else {
        view.show(&mut over, room, shown, mapper)
    };
    (drawn, done)
}

/// A colour for a message from the panel model's.
pub fn color(c: u32) -> Color32 {
    rgb(c)
}

/// A whole window frame: the chrome ([`draw`]), then the column laid out in what is left
/// (`ui::layout` of `geo` without the panel, at `d` device pixels per point), its textures
/// brought up to date and painted. Returns what [`draw`] does and the column's layout (device
/// pixels from the column's top left: the mouse's hit-testing uses it).
pub fn frame(
    ui: &mut Ui,
    c: &mut Chrome,
    view: &mut super::face_view::FaceView,
    col: &super::face_view::Column,
    geo: crate::ui::Geometry,
    d: f32,
    share: &Share,
) -> (Drawn, crate::ui::Layout) {
    let drawn = draw_with(ui, c, share);
    let column = drawn.column;
    let size = (
        (column.width() * d).round().max(1.0) as u32,
        (column.height() * d).round().max(1.0) as u32,
    );
    let geo = crate::ui::Geometry {
        density: d,
        panel: false,
        ..geo
    };
    let lay = crate::ui::layout(&geo, size);
    if c.first {
        return (drawn, lay);
    }
    let ctx = ui.ctx().clone();
    view.update(&ctx, &lay, col);
    let p = ctx
        .layer_painter(egui::LayerId::background())
        .with_clip_rect(column);
    view.paint(&p, column.min, &lay, d);
    (drawn, lay)
}

/// A list's length fitted to its scrolling area: `n` rows of `row` points, with `spare` points
/// left over (negative: that much did not fit), becomes one row longer for each row's height
/// left over and one shorter for each part of one that did not fit, kept from `lo` to `hi`.
/// The window applies it to the "where" lists and the Code listing each frame, so they settle
/// at as long as fits (the content grows by one row a row).
pub fn fit(n: usize, spare: f32, row: f32, lo: usize, hi: usize) -> usize {
    let row = row.max(1.0);
    let step = if spare >= row {
        (spare / row).floor() as isize
    } else if spare < 0.0 {
        -((-spare / row).ceil() as isize)
    } else {
        0
    };
    (n as isize + step).clamp(lo as isize, hi as isize) as usize
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::Row;
    use egui_kittest::kittest::{NodeT, Queryable};
    use egui_kittest::Harness;

    /// What a test draws the chrome with, and what it asked for.
    struct State {
        status: Status,
        tab: Tab,
        monitors: Vec<Section>,
        debugger: Vec<Section>,
        line: String,
        focused: bool,
        events: Vec<UiEvent>,
        menu_bar: bool,
        update: crate::gui::update::NoticeView,
        storage: super::super::storage::StorageView,
        keys: crate::keyedit::KeysView,
        said: strips::Note,
        first: bool,
        ready: bool,
        switch: Option<images::Model>,
        restart_why: Option<&'static str>,
        panel: bool,
        bar: bool,
        loads: Vec<(String, Option<f32>)>,
        meter: crate::meter::MeterView,
        /// The display column's width and height on the last frame.
        column: f32,
        column_h: f32,
    }

    fn harness(tab: Tab, debugger: Vec<Section>) -> Harness<'static, State> {
        let monitors = vec![Section {
            title: "Audio".into(),
            rows: vec![Row::Text("made up".into(), pal::TEXT)],
            ..Section::default()
        }];
        let state = State {
            status: Status::default(),
            tab,
            monitors,
            debugger,
            line: String::new(),
            focused: tab == Tab::Debugger,
            events: Vec::new(),
            menu_bar: true,
            update: Default::default(),
            storage: Default::default(),
            keys: Default::default(),
            said: Default::default(),
            first: false,
            ready: true,
            switch: None,
            restart_why: None,
            panel: true,
            bar: true,
            loads: vec![("Master".into(), Some(0.5)), ("Slave".into(), None)],
            meter: crate::meter::MeterView::new(),
            column: 0.0,
            column_h: 0.0,
        };
        Harness::builder()
            .with_size(egui::vec2(1200.0, 800.0))
            .with_context_setup(|ctx| {
                ctx.set_fonts(crate::gui::fonts());
                crate::gui::style(ctx, 1);
            })
            .build_ui_state(
                |ui, s: &mut State| {
                    let devices = images::Model::ALL.map(|m| toolbar::DeviceRow {
                        model: m,
                        line: "Firmware 1.2.1".into(),
                        here: m != images::Model::Tx6,
                        current: m == s.status.model && !s.first,
                    });
                    let mut c = Chrome {
                        status: &s.status,
                        tab: s.tab,
                        panel: s.panel,
                        scale: 1,
                        monitors: &s.monitors,
                        debugger: &s.debugger,
                        keys: &s.keys,
                        setup: None,
                        first: s.first,
                        switch: s.switch,
                        storage: Some(&mut s.storage),
                        note: None,
                        prompt: "master >",
                        line: &mut s.line,
                        line_focused: s.focused,
                        help: None,
                        said: &s.said,
                        hint: None,
                        devices: &devices,
                        ready: s.ready,
                        restart_why: s.restart_why,
                        finish: Default::default(),
                        about: false,
                        switches: Switches::default(),
                        debugger_to_top: false,
                        startup_elapsed: std::time::Duration::ZERO,
                        live: panel::Live {
                            meter: Some(&s.meter),
                            ..panel::Live::default()
                        },
                        bar: strips::Bar {
                            loads: &s.loads,
                            speed: s.bar,
                            audio: s.bar,
                        },
                        menu_bar: s.menu_bar,
                        update: &s.update,
                        unit: None,
                    };
                    let d = draw(ui, &mut c);
                    s.column = d.column.width();
                    s.column_h = d.column.height();
                    for e in d.events {
                        if let UiEvent::LineFocus(f) = e {
                            s.focused = f;
                        }
                        s.events.push(e);
                    }
                },
                state,
            )
    }

    fn click(h: &mut Harness<State>, label: &str) {
        h.get_by_label(label).click();
        h.run();
    }

    #[test]
    fn the_chrome_asks_for_what_its_buttons_menus_and_tabs_say() {
        let mut h = harness(Tab::Monitors, Vec::new());
        h.run();
        click(&mut h, "Pause");
        click(&mut h, "Screenshot");
        click(&mut h, "Record video");
        click(&mut h, "Settings");
        click(&mut h, "Debugger");
        click(&mut h, "Hide panel");
        // the open tab hides the panel too
        click(&mut h, "Monitors");
        // a menu item does what its hotkey does
        click(&mut h, "Emulator");
        h.get_by_label_contains("Reload").click();
        h.run();
        // Restart has the ways to start again under it
        click(&mut h, "Restart");
        h.get_by_label_contains("Restart into bootloader").click();
        h.run();
        let ev = &h.state().events;
        assert_eq!(
            ev,
            &vec![
                UiEvent::Hotkey(Hotkey::TogglePause, false),
                UiEvent::Hotkey(Hotkey::Screenshot, false),
                UiEvent::Hotkey(Hotkey::ToggleVideo, false),
                UiEvent::OpenSettings,
                UiEvent::Tab(Tab::Debugger),
                UiEvent::Hotkey(Hotkey::TogglePanel, false),
                UiEvent::Hotkey(Hotkey::TogglePanel, false),
                UiEvent::Hotkey(Hotkey::Reload, false),
                UiEvent::Hotkey(Hotkey::RestartBootloader, false),
            ]
        );
    }

    /// The menu under the device's name has all three; one that cannot run here is there and
    /// does nothing. The device that runs is asked about under it before it is turned off.
    #[test]
    fn another_device_is_chosen_under_the_ones_name() {
        use images::Model::{Op1Field, OpXy};
        let mut h = harness(Tab::Monitors, Vec::new());
        h.run();
        click(&mut h, "OP-XY");
        click(&mut h, "TX-6: Firmware 1.2.1");
        assert!(h.state().events.is_empty());
        click(&mut h, "OP-1 Field: Firmware 1.2.1");
        assert_eq!(h.state().events, [UiEvent::Device(Op1Field)]);
        assert!(h.query_by_label("OP-1 Field: Firmware 1.2.1").is_none());
        h.state_mut().switch = Some(Op1Field);
        h.run();
        h.get_by_label("Switch to the OP-1 Field?");
        h.get_by_label("The OP-XY turns off. Edits from its last second may be lost");
        click(&mut h, "Cancel");
        click(&mut h, "Switch");
        let ev = &h.state().events[1..];
        assert_eq!(ev, [UiEvent::Switch(false), UiEvent::Switch(true)]);
        // the one that runs is not another
        h.state_mut().switch = None;
        h.run();
        click(&mut h, "OP-XY");
        click(&mut h, "OP-XY: Firmware 1.2.1");
        assert_eq!(h.state().events.len(), 3);
        assert_eq!(h.state().status.model, OpXy);
    }

    /// Before the first device there are no tabs and nothing to pause, and the toolbar says so.
    #[test]
    fn the_first_start_has_no_tabs_and_nothing_to_press_but_a_device() {
        let mut h = harness(Tab::Monitors, Vec::new());
        (h.state_mut().first, h.state_mut().ready) = (true, false);
        h.run();
        for l in ["Monitors", "Hide panel", "OP-XY"] {
            assert!(h.query_by_label(l).is_none(), "{l}");
        }
        for l in ["Pause", "Restart"] {
            assert!(h.get_by_label(l).accesskit_node().is_disabled(), "{l}");
        }
        click(&mut h, "No device yet");
        click(&mut h, "OP-1 Field: Firmware 1.2.1");
        let want = UiEvent::Device(images::Model::Op1Field);
        assert_eq!(h.state().events, [want]);
        // chosen, it has its tabs, which wait for it
        h.state_mut().first = false;
        h.run();
        assert!(h.get_by_label("Monitors").accesskit_node().is_disabled());
    }

    /// In the narrowest window there is, the menus included, no part of the toolbar is over
    /// another or past the edge, and what is wrong is still said.
    #[test]
    fn the_toolbar_fits_the_narrowest_window() {
        let row = |h: &Harness<State>| {
            let mut all: Vec<(String, Rect)> = Vec::new();
            for n in h.root().children_recursive() {
                // plain text is its value; what has no place has neither
                let a = n.accesskit_node();
                let l = a.label().or(a.value()).unwrap_or_default();
                if !l.is_empty()
                    && n.rect().bottom() < 8.0 + toolbar::HEIGHT
                    && n.rect().width() > 1.0
                {
                    all.push((l, n.rect()));
                }
            }
            all.sort_by(|a, b| a.1.left().total_cmp(&b.1.left()));
            for w in all.windows(2) {
                assert!(w[0].1.right() <= w[1].1.left() + 4.5, "{w:?}");
            }
            let right = 8.0 + LEAST.x;
            assert!(all.iter().all(|l| l.1.right() <= right), "{all:?}");
            all.into_iter().map(|a| a.0).collect::<Vec<_>>()
        };
        let mut h = harness(Tab::Monitors, Vec::new());
        // the test window keeps 8 points free all round
        h.set_size(LEAST + vec2(16.0, 16.0));
        h.state_mut().status.model = images::Model::Op1Field;
        h.state_mut().status.speed = Some(1.0);
        h.run();
        let is = |v: &[String], l: &str| v.iter().any(|x| x == l);
        let v = row(&h);
        assert!(["File", "Help", "Pause", "Settings"]
            .iter()
            .all(|l| is(&v, l)));
        h.state_mut().status.video = Some(75_000_000_000);
        h.state_mut().status.paused = true;
        h.run();
        let v = row(&h);
        assert!(is(&v, "Stop recording") && is(&v, "Resume"), "{v:?}");
        h.state_mut().status.video = None;
        h.run();
        assert!(is(&row(&h), "Paused"));
        // as with larger text on a small screen: what is in the menus too goes
        h.set_size(vec2(560.0, 480.0));
        h.run();
        let v = row(&h);
        assert!(is(&v, "Resume") && !is(&v, "Restart"), "{v:?}");
        h.set_size(LEAST + vec2(16.0, 16.0));
        h.state_mut().menu_bar = false;
        h.state_mut().status.video = None;
        h.run();
        let v = row(&h);
        assert!(is(&v, "Screenshot") && is(&v, "Record video"), "{v:?}");
    }

    /// With the panel hidden the bar has the monitors in small, beside the tabs and never under
    /// them; in the narrowest window what does not fit goes, the audio first.
    #[test]
    fn the_bar_has_the_monitors_while_the_panel_is_hidden() {
        let parts = [
            "Master load: 50 %",
            "Slave load: –",
            "Speed: 0.98x",
            "Left audio level",
            "Right audio level",
        ];
        let mut h = harness(Tab::Monitors, Vec::new());
        h.state_mut().status.speed = Some(0.98);
        h.state_mut().status.throttled = true;
        h.run();
        assert!(parts.iter().all(|p| h.query_by_label(p).is_none()));
        h.get_by_label("Running, 0.98x");
        h.state_mut().panel = false;
        for w in [1600.0, 1200.0, LEAST.x + 16.0] {
            h.set_size(vec2(w, 700.0));
            h.run();
            let tabs = h.get_by_label("Monitors").rect();
            for p in parts {
                let r = h.get_by_label(p).rect();
                assert!(r.right() + 8.0 < tabs.left(), "{w}, {p}: {r:?} {tabs:?}");
                assert!((r.center().y - tabs.center().y).abs() < 10.0, "{p}");
            }
            let hide = h.get_by_label("Show panel").rect();
            assert!(h.get_by_label("Keys").rect().right() < hide.left(), "{w}");
            // it says the speed, so the toolbar does not
            h.get_by_label("Running");
            // and the tabs stay where they are when the panel is shown
            h.state_mut().panel = true;
            h.run();
            let shown = h.get_by_label("Monitors").rect();
            assert_eq!(shown.x_range(), tabs.x_range(), "{w}");
            h.state_mut().panel = false;
        }
        h.set_size(vec2(656.0, 700.0));
        h.run();
        assert!(h.query_by_label(parts[4]).is_none() && h.query_by_label(parts[0]).is_some());
        // nothing of it wanted: the tabs are in the middle again
        h.state_mut().bar = false;
        h.state_mut().loads.clear();
        h.set_size(vec2(1200.0, 700.0));
        h.run();
        assert!(parts.iter().all(|p| h.query_by_label(p).is_none()));
        h.get_by_label("Running, 0.98x");
    }

    /// Of the messages under the device one is shown, the most pressing.
    #[test]
    fn one_message_at_a_time() {
        use crate::update::{Found, Notice, Version};
        let mut h = harness(Tab::Monitors, Vec::new());
        h.state_mut().update.notice = Notice::Found(Found::sample(Version(9, 8, 7)));
        h.run();
        h.get_by_label("emu-xy 9.8.7 is available");
        h.state_mut().status.stopped = Some("master: double fault".into());
        h.run();
        assert!(h.query_by_label("emu-xy 9.8.7 is available").is_none());
        h.get_by_label("The OP-XY stopped");
        h.get_by_label("master: double fault");
        click(&mut h, "Open debugger");
        click(&mut h, "Restart the device");
        assert_eq!(
            h.state().events,
            [
                UiEvent::Tab(Tab::Debugger),
                UiEvent::Hotkey(Hotkey::Restart, false)
            ]
        );
        h.state_mut().restart_why = Some("why");
        h.run();
        let again = h.get_by_label("Restart the device");
        assert!(again.accesskit_node().is_disabled());
    }

    /// The foot says what was done and where the file is, and where the typing goes.
    #[test]
    fn the_foot_says_where_the_typing_goes_and_shows_the_file() {
        let mut h = harness(Tab::Debugger, Vec::new());
        h.state_mut().said = strips::Note {
            text: "Screenshot saved".into(),
            colour: None,
            file: Some("/x/y.png".into()),
        };
        h.run();
        h.get_by_label("Typing goes to the debugger, not to the device");
        click(&mut h, strips::show_file_text());
        let want = UiEvent::ShowFile("/x/y.png".into());
        assert!(h.state().events.contains(&want));
        h.state_mut().tab = Tab::Keys;
        h.run();
        h.get_by_label("The next key you press is set, not played");
        h.state_mut().tab = Tab::Monitors;
        h.run();
        h.get_by_label("Your keyboard plays the OP-XY");
    }

    #[test]
    fn lists_grow_to_the_room_and_shrink_to_fit() {
        assert_eq!(fit(5, 0.0, 14.0, 5, 24), 5);
        assert_eq!(fit(5, 13.9, 14.0, 5, 24), 5, "less than a row: as it is");
        assert_eq!(fit(5, 42.0, 14.0, 5, 24), 8);
        assert_eq!(
            fit(10, -1.0, 14.0, 5, 24),
            9,
            "a part of a row over: one fewer"
        );
        assert_eq!(fit(10, -29.0, 14.0, 5, 24), 7);
        assert_eq!(fit(6, -100.0, 14.0, 5, 24), 5, "not below the least");
        assert_eq!(fit(20, 1000.0, 14.0, 5, 24), 24, "not above the most");
        // settles: what fits stays
        let (row, room) = (14.0, 300.0);
        let mut n = 5;
        for _ in 0..4 {
            let content = 100.0 + n as f32 * row;
            n = fit(n, room - content, row, 5, 24);
        }
        assert_eq!(n, 14);
        assert_eq!(fit(n, room - (100.0 + n as f32 * row), row, 5, 24), 14);
    }

    #[test]
    fn the_debugger_folds_and_its_command_line_takes_text() {
        let secs = vec![
            Section {
                title: "Registers".into(),
                rows: vec![Row::Cells(vec![("R0".into(), "00000001".into())])],
                fold: Some(false),
                ..Section::default()
            },
            Section {
                title: "Code".into(),
                rows: vec![Row::Asm(" >".into(), "11a00000".into(), "nop;".into(), 0)],
                fold: Some(true),
                ..Section::default()
            },
        ];
        let mut h = harness(Tab::Debugger, secs);
        h.run();
        // the line has the keyboard: typed text goes into it
        h.event(egui::Event::Text("b isr".into()));
        h.run();
        assert_eq!(h.state().line, "b isr");
        h.get_by_label("Registers").click();
        h.run();
        assert!(h
            .state()
            .events
            .contains(&UiEvent::Panel(PanelEvent::Fold("Registers".into()))));
        // the folded section's rows are not drawn
        assert!(h.query_by_label("Code").is_some());
    }

    /// A click elsewhere gives the keyboard back to the unit and one in the line takes it; the
    /// window's own say (Ctrl+E, Escape: `focused` set or cleared) still holds, also right after
    /// either and when the tab was away in between.
    #[test]
    fn a_click_gives_the_command_line_the_keyboard_and_takes_it() {
        let secs = vec![Section {
            title: "Registers".into(),
            rows: Vec::new(),
            fold: Some(false),
            ..Section::default()
        }];
        let mut h = harness(Tab::Debugger, secs);
        h.run();
        let typed = |h: &mut Harness<State>, t: &str| {
            h.state_mut().line.clear();
            h.event(egui::Event::Text(t.into()));
            h.run();
            h.state().line.clone()
        };
        assert_eq!(typed(&mut h, "a"), "a", "the window gave it the keyboard");
        h.get_by_label("Registers").click();
        h.run();
        assert!(!h.state().focused, "a click elsewhere");
        assert_eq!(typed(&mut h, "b"), "");
        h.get_by_role(egui::accesskit::Role::TextInput).click();
        h.run();
        assert!(h.state().focused, "a click in the line");
        assert_eq!(typed(&mut h, "c"), "c");
        // Escape, then Ctrl+E on the next frame
        h.state_mut().focused = false;
        h.step();
        h.state_mut().focused = true;
        h.step();
        h.run();
        assert!(h.state().focused);
        assert_eq!(typed(&mut h, "d"), "d");
        // the tab away and back
        h.state_mut().tab = Tab::Monitors;
        h.run();
        h.state_mut().tab = Tab::Debugger;
        h.run();
        assert!(h.state().focused);
        assert_eq!(typed(&mut h, "e"), "e");
    }

    #[test]
    fn the_storage_tab_is_offered_and_shows_the_volumes() {
        use crate::storage::{StorageListing, VolumeListing};
        use images::card::{Kind, Listing, Node, Volume};
        let mut h = harness(Tab::Monitors, Vec::new());
        h.run();
        h.get_by_label("Storage").click();
        h.run();
        assert_eq!(h.state().events, vec![UiEvent::Tab(Tab::Storage)]);
        h.state_mut().tab = Tab::Storage;
        h.state_mut().storage.set_listing(StorageListing {
            stored: None,
            changed: true,
            volumes: vec![
                VolumeListing {
                    volume: Volume::Yaffs,
                    listing: Ok(Listing {
                        nodes: vec![Node {
                            parent: 0,
                            name: "content".into(),
                            kind: Kind::Dir,
                            size: 0,
                            mtime: 0,
                        }],
                        ..Listing::default()
                    }),
                },
                VolumeListing {
                    volume: Volume::Fat,
                    listing: Err("not formatted yet".into()),
                },
            ],
        });
        h.run();
        // the user's own place first, saying why it is empty; the device's beside it
        assert!(h.query_by_label("Your files is not ready yet").is_some());
        let place = h.get_all_by_label("System files").next();
        place.expect("the other place").click();
        h.run();
        assert!(h.query_by_label("content").is_some());
        // that it waits for a restart is said under the device
        h.get_by_label("Storage changed");
        click(&mut h, "Restart the device");
        let want = UiEvent::Hotkey(Hotkey::Restart, false);
        assert_eq!(h.state().events.last(), Some(&want));
    }

    /// The device's part and the panel's keep their places from frame to frame, the panel under
    /// the tabs.
    #[test]
    fn the_panel_is_under_the_device_and_stays_there() {
        let mut h = harness(Tab::Monitors, Vec::new());
        let mut seen = Vec::new();
        for _ in 0..30 {
            h.step();
            seen.push((h.state().column, h.state().column_h));
        }
        // the test window keeps 8 points free all round
        let w = 1200.0 - 16.0;
        assert_eq!(seen[0].0, w, "all the window's width");
        let (w, face) = (w - 2.0 * crate::ui::STAGE_MARGIN as f32, seen[0].1);
        assert!(
            face > w * 0.3 && face < 600.0,
            "{face}: the device's height"
        );
        assert!(seen.iter().all(|s| *s == seen[0]), "{seen:?}");
        let tab = h.get_by_label("Monitors").rect();
        assert!(tab.top() >= toolbar::HEIGHT + face);
        assert!(h.get_by_label("made up").rect().top() > tab.bottom());
    }

    /// The notice takes its strip from the panel, not from the face, and says what a click
    /// asks for; its buttons fit a narrow window.
    #[test]
    fn the_notice_of_a_release_is_a_strip_under_the_face() {
        use crate::gui::update::UpdateEvent;
        use crate::update::{Found, Notice, Version};
        let mut h = harness(Tab::Monitors, Vec::new());
        // as high as the window opens
        h.set_size(egui::vec2(1200.0, 893.0));
        h.run();
        let before = h.state().column_h;
        assert!(h.query_by_label_contains("is available").is_none());
        let found = Found::new(Version(9, 8, 7));
        h.state_mut().update.notice = Notice::Found(found.clone());
        h.run();
        let text = h.get_by_label("emu-xy 9.8.7 is available").rect();
        assert!((h.state().column_h - before).abs() < 0.5, "the face stays");
        let under = toolbar::HEIGHT + before;
        assert!(text.top() >= under, "{text:?}: over the face");
        assert!(text.bottom() <= h.get_by_label("Monitors").rect().top());
        // no package for this computer: the page
        assert!(h.query_by_label_contains("Download").is_none());
        for (label, e) in [
            ("Release page", UpdateEvent::WhatsNew),
            ("Skip this version", UpdateEvent::Skip),
            ("Close the update notice", UpdateEvent::Close),
        ] {
            h.get_by_label(label).click();
            h.run();
            assert_eq!(h.state().events.last(), Some(&UiEvent::Update(e)));
        }
        h.state_mut().update.notice = Notice::Downloading {
            found: found.clone(),
            got: 3_100_000,
            total: Some(8_700_000),
        };
        h.run();
        h.get_by_label("3.1 of 8.7 MB");
        h.get_by_label("35 %");
        h.get_by_label("Cancel the download").click();
        h.run();
        assert_eq!(
            h.state().events.last(),
            Some(&UiEvent::Update(UpdateEvent::Cancel))
        );
        h.state_mut().update.notice = Notice::Failed {
            found,
            why: "no network, said at some length ".repeat(4),
        };
        for w in [1200.0, 420.0, 320.0] {
            h.set_size(egui::vec2(w, 700.0));
            h.run();
            let last = h.get_by_label("Close the update notice").rect();
            assert!(last.right() <= w, "{w}: {last:?}");
            assert!(
                last.bottom() <= h.get_by_label("Monitors").rect().top(),
                "{w}: {last:?} is over the tabs"
            );
        }
        h.state_mut().update.notice = Notice::None;
        h.run();
        assert!(h.query_by_label("Close the update notice").is_none());
    }

    #[test]
    fn the_storage_tab_does_not_widen_the_panel() {
        use crate::storage::{StorageListing, VolumeListing};
        use images::card::{Kind, Listing, Node, Volume};
        let mut h = harness(Tab::Monitors, Vec::new());
        h.run();
        let before = h.state().column;
        h.state_mut().tab = Tab::Storage;
        let node = |parent, name: &str, kind| Node {
            parent,
            name: name.into(),
            kind,
            size: 123_456,
            mtime: 1_796_120_430,
        };
        h.state_mut().storage.set_listing(StorageListing {
            stored: Some((
                "/Volumes/Disk/Library/Application Support/emu-xy/storage/board-0123456789abcdef.emmc"
                    .into(),
                true,
            )),
            changed: false,
            volumes: vec![VolumeListing {
                volume: Volume::Fat,
                listing: Ok(Listing {
                    nodes: vec![
                        node(0, "kit", Kind::Dir),
                        node(0, "a-long-sample-name-for-the-name-column.wav", Kind::File),
                    ],
                    ..Listing::default()
                }),
            }],
        });
        for _ in 0..30 {
            h.step();
        }
        let after = h.state().column;
        assert!(
            (after - before).abs() < 0.5,
            "the display column went from {before} to {after} points"
        );
    }

    #[test]
    fn the_menu_bar_is_left_out_when_the_system_has_the_menus() {
        let mut h = harness(Tab::Monitors, Vec::new());
        h.run();
        assert!(h.query_by_label("Emulator").is_some());
        h.get_by_label("View").click();
        h.run();
        // the zoom items, checked as the zoom is, and the audio view's
        assert!(h.query_by_label_contains("Large display 2x").is_some());
        assert!(h.query_by_label_contains("Audio spectrum").is_some());
        h.get_by_label("View").click();
        h.run();
        h.state_mut().menu_bar = false;
        h.run();
        for m in ["Emulator", "File", "View", "Tools", "Help"] {
            assert!(h.query_by_label(m).is_none(), "{m}");
        }
        // the rest of the toolbar is still there
        assert!(h.query_by_label("Restart").is_some());
    }

    /// The TX-6's panel is beside it, at the right, and as high as it with its tabs.
    #[test]
    fn the_parts_for_a_device_that_is_taller_than_wide() {
        let all = Rect::from_min_size(egui::Pos2::ZERO, vec2(1000.0, 700.0));
        let mut a = Asked {
            s: 1.0,
            message: 44.0,
            tabs: true,
            beside: true,
        };
        let of = |x, y, least| Share {
            stage: vec2(x, y),
            least,
            message: None,
        };
        let z = zones(all, &a, &of(560.0, f32::INFINITY, 0.0));
        assert_eq!(z.panel.width(), BESIDE_W);
        assert_eq!((z.panel.top(), z.panel.bottom()), (44.0, 700.0 - 26.0));
        assert_eq!((z.stage.right(), z.tabs.right()), (560.0, 560.0));
        assert_eq!(z.stage.bottom(), z.message.top());
        assert_eq!(z.message.bottom(), z.tabs.top());
        assert_eq!(z.tabs.bottom(), z.foot.top());
        let z = zones(all, &a, &Share::ALL);
        assert_eq!(z.stage.right(), 1000.0);
        // under the device it has what the device leaves
        a.beside = false;
        let z = zones(all, &a, &of(f32::INFINITY, 300.0, 160.0));
        assert_eq!(
            (z.stage.height(), z.panel.top()),
            (300.0, 44.0 + 300.0 + 84.0)
        );
        assert_eq!((z.panel.width(), z.panel.bottom()), (1000.0, 674.0));
        // and never less than its least: a message takes its room from the device then
        let z = zones(all, &a, &of(f32::INFINITY, 500.0, 160.0));
        assert_eq!((z.panel.height(), z.stage.height()), (160.0, 386.0));
        let z = zones(all, &a, &Share::ALL);
        assert_eq!((z.panel.height(), z.tabs.bottom()), (0.0, z.foot.top()));
    }
}
