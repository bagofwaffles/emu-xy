//! The window's chrome in egui: a menu bar with every window command and its hotkey, a
//! status bar (state, guest time, speed, the message), the side panel with five tabs
//! (Monitors, Debugger, Keys: the panel model's sections, `crate::gui::panel`; Storage:
//! `crate::gui::storage`; Settings: `crate::gui::settings`), hidden with Ctrl+D, the debugger's command line pinned at the panel's foot, the help as a
//! window of its own, and the column in the middle where the face and the displays are painted
//! (`crate::gui::face_view`). What a click asks for comes back as [`UiEvent`]s; the window's
//! loop (`src/bin/emu-xy-gui.rs`) does it, through the same code as the hotkeys.

use std::path::PathBuf;

use eframe::egui::{self, Color32, RichText, Ui};

use super::panel::{self, PanelEvent};
use super::{rgb, values};
use crate::runner::Status;
use crate::ui::{palette as pal, DisplayZoom, Hotkey, Section};
use crate::view::Orientation;

/// The side panel's tabs.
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
    /// The settings ([`super::settings`]).
    Settings,
}

impl Tab {
    /// Whether the unit has it: the TX-6's machine has no debugger and no storage to look into.
    pub fn of(self, model: images::Model) -> bool {
        model.on_the_board() || !matches!(self, Tab::Debugger | Tab::Storage)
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
    /// The Settings tab.
    Settings(super::settings::SettingsEvent),
    /// The notice of a newer release.
    Update(super::update::UpdateEvent),
    /// What is plugged into the TX-6.
    Unit(super::unit_panel::UnitEvent),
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
    /// The side panel shown (Ctrl+D).
    pub panel: bool,
    /// The panel's width at UI scale 1, points; times `scale`.
    pub scale: u32,
    pub monitors: &'a [Section],
    pub debugger: &'a [Section],
    pub keys: &'a [Section],
    /// The Settings tab's page (needed while it is the tab shown).
    pub settings: Option<&'a super::settings::SettingsView>,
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
    /// The status bar's message and its colour; a hint under it (amber).
    pub message: (&'a str, u32),
    pub hint: Option<&'a str>,
    pub switches: Switches,
    /// Scroll the debugger's sections to the top (its `help`).
    pub debugger_to_top: bool,
    /// How long the start-up phase in the status has been shown (`crate::gui::startup`).
    pub startup_elapsed: std::time::Duration,
    /// The meter drawn live and the audio view.
    pub live: panel::Live<'a>,
    /// The menu bar drawn in the window (not on macOS: the menus are the system's,
    /// `crate::gui::native_menu`).
    pub menu_bar: bool,
    /// The notice of a newer release, a strip under the column.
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

/// The menu bar in the window ([`super::menu::tree`]), each item with its hotkey and its check.
fn menus(ui: &mut Ui, c: &Chrome, out: &mut Vec<UiEvent>) {
    use super::menu::{events, tree, Entry, Item};
    let t = tree(&menu_state(c));
    egui::MenuBar::new().ui(ui, |ui| {
        for m in &t {
            ui.menu_button(m.title, |ui| {
                // one line between two groups of which something is shown
                let mut line = false;
                for e in &m.entries {
                    if let (Entry::Item(Item { shown: true, .. }), true) = (e, line) {
                        ui.separator();
                        line = false;
                    }
                    match e {
                        Entry::Separator => line = ui.min_rect().height() > 1.0,
                        Entry::Item(i) if i.shown => {
                            let mut b = egui::Button::new(i.label.as_str()).shortcut_text(i.keys);
                            if let Some(on) = i.checked {
                                b = b.selected(on);
                            }
                            if ui.add(b).clicked() {
                                out.extend(events(i.action, c.switches.zoom));
                            }
                        }
                        Entry::Item(_) => {}
                    }
                }
            });
        }
    });
}

/// The status bar: the state, guest time and speed, the message (and the hint), REC.
fn status_bar(ui: &mut Ui, c: &Chrome) {
    let s = c.status;
    let font = values(egui::TextStyle::Body.resolve(ui.style()).size);
    ui.horizontal(|ui| {
        let (state, sc) = state_text(s);
        ui.label(RichText::new(state).color(rgb(sc)).strong());
        ui.separator();
        slot(
            ui,
            &format!("{:.3} s", s.guest_ns as f64 / 1e9),
            TIME_SLOT,
            &font,
            rgb(pal::WHITE),
        )
        .on_hover_text("guest time");
        let speed = s
            .speed
            .map_or_else(|| "-".to_string(), |v| format!("{v:.2}x"));
        slot(
            ui,
            &speed,
            SPEED_SLOT,
            &font,
            rgb(crate::ui::speed_color(s.speed)),
        )
        .on_hover_text("guest seconds per real second, over the last second");
        ui.separator();
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if let Some(ns) = s.video {
                let t = ns / 1_000_000_000;
                ui.label(
                    RichText::new(format!("video REC {:02}:{:02}", t / 60, t % 60))
                        .color(rgb(pal::RED)),
                );
            }
            if !s.platform.is_empty() {
                ui.label(RichText::new(&s.platform).color(rgb(pal::GREY)));
            }
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                let (m, mc) = c.message;
                let mut t = m.to_string();
                if let Some(h) = c.hint {
                    t = if t.is_empty() {
                        h.to_string()
                    } else {
                        format!("{t}   {h}")
                    };
                }
                let col = if c.hint.is_some() && m.is_empty() {
                    pal::AMBER
                } else {
                    mc
                };
                ui.add(egui::Label::new(RichText::new(&t).color(rgb(col))).truncate())
                    .on_hover_text(t);
            });
        });
    });
}

/// The widest guest time and speed the status bar makes room for (tabular digits: any figure
/// as wide as `8`).
pub const TIME_SLOT: &str = "88888.888 s";
pub const SPEED_SLOT: &str = "888.88x";

/// `t` right-aligned in a slot as wide as `widest` in `font`, so the figure and what follows it
/// keep their places as it changes (a wider one still shows, overflowing to the left).
pub fn slot(ui: &mut Ui, t: &str, widest: &str, font: &egui::FontId, c: Color32) -> egui::Response {
    let w = ui
        .painter()
        .layout_no_wrap(widest.to_string(), font.clone(), c)
        .size()
        .x;
    let g = ui.painter().layout_no_wrap(t.to_string(), font.clone(), c);
    let h = ui.text_style_height(&egui::TextStyle::Body).max(g.size().y);
    let (r, resp) = ui.allocate_exact_size(egui::vec2(w.ceil(), h), egui::Sense::hover());
    let at = egui::pos2(r.right() - g.size().x, r.center().y - g.size().y / 2.0);
    ui.painter().galley(at, g, c);
    resp
}

/// The run state as the status bar shows it: running, PAUSED / UNTHROTTLED / REC, STOPPED.
pub fn state_text(s: &Status) -> (String, u32) {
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
    if s.stopped.is_some() {
        ("STOPPED".into(), pal::RED)
    } else if flags.is_empty() {
        ("running".into(), pal::GREEN)
    } else {
        (
            flags.join(" "),
            if s.recording { pal::RED } else { pal::AMBER },
        )
    }
}

/// The side panel: the tabs, and the chosen one's sections in a scrolling area (the
/// debugger's command line at the foot).
fn side(ui: &mut Ui, c: &mut Chrome, d: &mut Drawn) {
    ui.horizontal(|ui| {
        for (t, name, keys) in [
            (Tab::Monitors, "Monitors", ""),
            (Tab::Debugger, "Debugger", "Ctrl+E"),
            (Tab::Keys, "Keys", "Ctrl+K"),
            (Tab::Storage, "Storage", ""),
            (Tab::Settings, "Settings", ""),
        ] {
            if (t == Tab::Storage && c.storage.is_none()) || !t.of(c.status.model) {
                continue;
            }
            let r = ui.selectable_label(c.tab == t, name);
            let r = if keys.is_empty() {
                r
            } else {
                r.on_hover_text(keys)
            };
            if r.clicked() && c.tab != t {
                d.events.push(UiEvent::Tab(t));
            }
        }
    });
    ui.separator();
    if c.tab == Tab::Storage {
        if let Some(v) = c.storage.as_deref_mut() {
            let mut ev = Vec::new();
            super::storage::show(ui, v, &mut ev);
            d.events.extend(ev.into_iter().map(UiEvent::Storage));
        }
        return;
    }
    if c.tab == Tab::Settings {
        if let Some(v) = c.settings {
            let menus = super::menu::tree(&menu_state(c));
            let mut ev = Vec::new();
            super::settings::show(ui, v, &super::settings::shortcuts(&menus), &mut ev);
            d.events.extend(ev.into_iter().map(UiEvent::Settings));
        }
        return;
    }
    let mut ev = Vec::new();
    if c.tab == Tab::Debugger {
        egui::Panel::bottom("command-line")
            .resizable(false)
            .show_separator_line(true)
            .show(ui, |ui| command_line(ui, c, &mut d.events));
    }
    let (secs, salt) = match c.tab {
        Tab::Monitors => (c.monitors, panel::SHADED),
        Tab::Debugger => (c.debugger, "debugger"),
        Tab::Keys | Tab::Storage | Tab::Settings => (c.keys, "keys"),
    };
    let mut area = egui::ScrollArea::vertical()
        .id_salt(salt)
        .auto_shrink([false, false]);
    if c.tab == Tab::Debugger && c.debugger_to_top {
        area = area.vertical_scroll_offset(0.0);
    }
    // under the face the panel is wide: the monitors and the debugger in columns
    let col_w = crate::ui::panel_w(c.scale) as f32 * 0.9;
    let n = if c.tab == Tab::Keys {
        1
    } else {
        ((ui.available_width() / col_w).floor() as usize).max(1)
    };
    let mut unit = Vec::new();
    let o = area.show(ui, |ui| {
        if let Some(u) = c.unit.as_ref().filter(|_| c.tab == Tab::Monitors) {
            super::unit_panel::show(ui, u, &mut unit);
        }
        panel::sections_in_columns(ui, secs, n, salt, c.live, &mut ev);
    });
    let row = panel::Metric::of(ui).row;
    d.spare = Some((c.tab, o.inner_rect.height() - o.content_size.y, row));
    d.events.extend(unit.into_iter().map(UiEvent::Unit));
    d.events.extend(ev.into_iter().map(UiEvent::Panel));
}

/// The debugger's last output and its command line (Enter runs it, Up and Down its history,
/// Tab the other core, Escape gives the keys back to the device).
fn command_line(ui: &mut Ui, c: &mut Chrome, out: &mut Vec<UiEvent>) {
    if let Some((n, col)) = c.note {
        ui.add(egui::Label::new(RichText::new(n).color(rgb(col))).wrap());
    }
    ui.horizontal(|ui| {
        ui.label(RichText::new(c.prompt).color(rgb(pal::ACCENT)));
        let id = egui::Id::unique("debugger-command-line");
        let r = ui.add(
            egui::TextEdit::singleline(c.line)
                .id(id)
                .font(egui::TextStyle::Monospace)
                .hint_text("Ctrl+E: type a command (help)")
                .desired_width(f32::INFINITY)
                .char_limit(96),
        );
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
}

/// The help (Ctrl+H) as a window: the hotkeys and what the mouse does, from the map in use.
fn help(ctx: &egui::Context, lines: &[String], out: &mut Vec<UiEvent>) {
    let mut open = true;
    egui::Window::new("Keys and hotkeys")
        .open(&mut open)
        .resizable(true)
        .default_width(520.0)
        .default_height(300.0)
        // over the enlarged display, leaving the face and its legend in view
        .pivot(egui::Align2::LEFT_BOTTOM)
        .default_pos(ctx.content_rect().left_bottom() + egui::vec2(12.0, -40.0))
        .show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                for (i, l) in lines.iter().enumerate() {
                    let c = if i == 0 { 0x00ff_d060 } else { pal::WHITE };
                    ui.label(RichText::new(l).color(rgb(c)));
                }
            });
        });
    if !open {
        out.push(UiEvent::Hotkey(Hotkey::ToggleHelp, false));
    }
}

/// Draw the chrome around the column; the column's rectangle is in [`Drawn::column`]. The
/// panel goes under the column, which keeps the height the face (and the display under it)
/// takes in a window of the default geometry ([`draw_with`] takes the window's).
pub fn draw(ui: &mut Ui, c: &mut Chrome) -> Drawn {
    let geo = crate::ui::Geometry::new(c.switches.orientation);
    draw_with(ui, c, &|w, h| column_points(&geo, 1.0, w, h))
}

/// The column's height in points for the room `w` × `h` points (the window less its menu and
/// status bars) at density `d`: what the face and the display under it take with the panel's
/// least height kept under them ([`crate::ui::column_h`]).
pub fn column_points(geo: &crate::ui::Geometry, d: f32, w: f32, h: f32) -> f32 {
    let g = crate::ui::Geometry {
        density: d as u32,
        ..*geo
    };
    let px = |v: f32| (v * d).round().max(1.0) as u32;
    let min = crate::ui::PANEL_MIN_H * g.unit();
    crate::ui::column_h(&g, (px(w), px(h)), min) as f32 / d
}

/// [`draw`], the column's height from `column_h` (points: the room's width and height).
pub fn draw_with(ui: &mut Ui, c: &mut Chrome, column_h: &dyn Fn(f32, f32) -> f32) -> Drawn {
    let mut d = Drawn {
        events: Vec::new(),
        column: egui::Rect::NOTHING,
        spare: None,
    };
    let ctx = ui.ctx().clone();
    if c.menu_bar {
        egui::Panel::top("menu").show(ui, |ui| menus(ui, c, &mut d.events));
    }
    egui::Panel::bottom("status").show(ui, |ui| status_bar(ui, c));
    let notice = super::update::height(ui, c.update);
    if c.panel && c.unit.is_some() {
        // the unit as tall as the window, the panel in the rest
        let w = beside_w(ui.available_rect_before_wrap().size(), c.scale);
        egui::Panel::right("side-beside")
            .resizable(false)
            .exact_size(w)
            .show(ui, |ui| side(ui, c, &mut d));
    } else if c.panel {
        let room = ui.available_rect_before_wrap();
        let h = (room.height() - notice).max(1.0);
        let col = column_h(room.width(), h).min(h);
        egui::Panel::bottom("side")
            .resizable(false)
            .exact_size((h - col).max(1.0))
            .show(ui, |ui| side(ui, c, &mut d));
    }
    if notice > 0.0 {
        egui::Panel::bottom("update")
            .resizable(false)
            .frame(egui::Frame::NONE)
            .exact_size(notice)
            .show(ui, |ui| {
                let mut ev = Vec::new();
                super::update::show(ui, c.update, &mut ev);
                d.events.extend(ev.into_iter().map(UiEvent::Update));
            });
    }
    egui::CentralPanel::no_frame().show(ui, |ui| {
        d.column = ui.max_rect();
        ui.painter().rect_filled(
            d.column,
            egui::CornerRadius::ZERO,
            rgb(crate::face::BACKDROP),
        );
    });
    let scale = c.scale.max(1) as f32;
    if let Some(u) = &c.status.startup {
        super::startup::card(&ctx, d.column, u, c.startup_elapsed, scale);
    }
    if let Some(lines) = c.help {
        help(&ctx, lines, &mut d.events);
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

/// The TX-6's margin in its column, points.
const UNIT_MARGIN: f32 = 10.0;

/// How wide the panel beside the TX-6 is in a room of `size` points: what the unit leaves, and not
/// less than the panel needs.
fn beside_w(size: egui::Vec2, scale: u32) -> f32 {
    let (w, h) = super::unit_view::natural();
    let unit = (size.y - 2.0 * UNIT_MARGIN).max(1.0) * w / h + 2.0 * UNIT_MARGIN;
    let least = crate::ui::PANEL_W as f32 * scale.max(1) as f32;
    (size.x - unit).max(least).min(size.x * 0.7)
}

/// The size the window opens at for the TX-6, points, without the menu and the status bar.
pub fn natural_beside(scale: u32, panel: bool) -> (u32, u32) {
    let (w, h) = super::unit_view::natural();
    let tall = 820.0;
    let unit = (tall - 2.0 * UNIT_MARGIN) * w / h + 2.0 * UNIT_MARGIN;
    let side = if panel {
        crate::ui::PANEL_W * scale.max(1) + 40
    } else {
        0
    };
    (unit.ceil() as u32 + side, tall as u32)
}

/// A window frame with the TX-6 in the column, the mouse and the held keys on it, and the panel
/// beside it. Returns what [`draw`] does and what was done on the unit.
pub fn frame_beside(
    ui: &mut Ui,
    c: &mut Chrome,
    view: &mut super::unit_view::UnitView,
    shown: super::unit_view::Shown,
    mapper: &mut crate::keymap::Mapper,
) -> (Drawn, super::unit_view::Done) {
    let drawn = draw_with(ui, c, &|_, h| h);
    let room = drawn.column.shrink(UNIT_MARGIN);
    let mut over = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(drawn.column)
            .id_salt("unit"),
    );
    let done = view.show(&mut over, room, shown, mapper);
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
) -> (Drawn, crate::ui::Layout) {
    let drawn = draw_with(ui, c, &|w, h| column_points(&geo, d, w, h));
    let column = drawn.column;
    let size = (
        (column.width() * d).round().max(1.0) as u32,
        (column.height() * d).round().max(1.0) as u32,
    );
    let geo = crate::ui::Geometry {
        density: d as u32,
        panel: false,
        ..geo
    };
    let lay = crate::ui::layout(&geo, size);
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
    use crate::ui::{control_rows, PanelButton, Row};
    use egui_kittest::{kittest::Queryable, Harness};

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
        /// The display column's width and height on the last frame.
        column: f32,
        column_h: f32,
    }

    fn harness(tab: Tab, debugger: Vec<Section>) -> Harness<'static, State> {
        let monitors = vec![Section {
            title: "Controls".into(),
            rows: control_rows(images::Model::OpXy, None, None, false, None),
            beside: false,
            fold: None,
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
                    let mut c = Chrome {
                        status: &s.status,
                        tab: s.tab,
                        panel: true,
                        scale: 1,
                        monitors: &s.monitors,
                        debugger: &s.debugger,
                        keys: &[],
                        settings: None,
                        storage: Some(&mut s.storage),
                        note: None,
                        prompt: "master >",
                        line: &mut s.line,
                        line_focused: s.focused,
                        help: None,
                        message: ("", 0),
                        hint: None,
                        switches: Switches::default(),
                        debugger_to_top: false,
                        startup_elapsed: std::time::Duration::ZERO,
                        live: panel::Live::default(),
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

    #[test]
    fn the_chrome_asks_for_what_its_buttons_menus_and_tabs_say() {
        let mut h = harness(Tab::Monitors, Vec::new());
        h.run();
        h.get_by_label("Restart").click();
        h.run();
        h.get_by_label("Edit key map").click();
        h.run();
        h.get_by_label("Debugger").click();
        h.run();
        // a menu item does what its hotkey does
        h.get_by_label("View").click();
        h.run();
        h.get_by_label_contains("Side panel").click();
        h.run();
        h.get_by_label("Emulator").click();
        h.run();
        h.get_by_label_contains("Reload images").click();
        h.run();
        let ev = &h.state().events;
        assert_eq!(
            ev,
            &vec![
                UiEvent::Panel(PanelEvent::Button(PanelButton::Restart)),
                UiEvent::Panel(PanelEvent::Button(PanelButton::EditKeys)),
                UiEvent::Tab(Tab::Debugger),
                UiEvent::Hotkey(Hotkey::TogglePanel, false),
                UiEvent::Hotkey(Hotkey::Reload, false),
            ]
        );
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
                beside: false,
                fold: Some(false),
            },
            Section {
                title: "Code".into(),
                rows: vec![Row::Asm(" >".into(), "11a00000".into(), "nop;".into(), 0)],
                beside: false,
                fold: Some(true),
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
            beside: false,
            fold: Some(false),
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
        // the user's own place first, saying why it is empty; the unit's beside it
        assert!(h.query_by_label("Your files is not ready yet").is_some());
        h.get_by_label("System files").click();
        h.run();
        assert!(h.query_by_label("content").is_some());
        h.get_by_label("Restart unit").click();
        h.run();
        assert_eq!(
            h.state().events.last(),
            Some(&UiEvent::Storage(
                super::super::storage::StorageEvent::Restart
            ))
        );
    }

    /// Showing the Storage tab leaves the side panel, and so the display column, the width they
    /// had: its rows were wider than the panel, which grows to its content, so each frame
    /// widened it until the display was pushed out of the window.
    #[test]
    fn the_panel_is_under_the_face_and_stays_there() {
        // 1200 x 800 points at density 1, narrower than the face at 1:2 (1200): it fits the
        // harness's 1184 points, 1184 x 431
        let mut h = harness(Tab::Monitors, Vec::new());
        let mut seen = Vec::new();
        for _ in 0..30 {
            h.step();
            seen.push((h.state().column, h.state().column_h));
        }
        // the harness's own margin aside, the window's width, the face's height, every frame
        for (w, ch) in &seen {
            assert!(
                *w > 1150.0 && (w - seen[0].0).abs() < 0.5,
                "the column's width: {w}"
            );
            assert!(
                (ch - 431.0).abs() < 0.5,
                "the column is the face's height: {ch}"
            );
        }
        assert!(h.query_by_label("Monitors").is_some(), "the tabs, under it");
    }

    /// The notice takes its strip from the side panel, not from the face, and says what a click
    /// asks for; its buttons fit a narrow window.
    #[test]
    fn the_notice_of_a_release_is_a_strip_under_the_face() {
        use crate::gui::update::UpdateEvent;
        use crate::update::{Found, Notice, Version};
        let mut h = harness(Tab::Monitors, Vec::new());
        h.run();
        let before = h.state().column_h;
        assert!(h.query_by_label_contains("is available").is_none());
        let found = Found::new(Version(9, 8, 7));
        h.state_mut().update.notice = Notice::Found(found.clone());
        h.run();
        let text = h.get_by_label("emu-xy 9.8.7 is available").rect();
        assert!((h.state().column_h - before).abs() < 0.5, "the face stays");
        assert!(text.top() >= before, "{text:?}: over the face");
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
        assert!(h.query_by_label_contains("Display 2x").is_some());
        assert!(h.query_by_label_contains("Audio spectrum").is_some());
        h.get_by_label("View").click();
        h.run();
        h.state_mut().menu_bar = false;
        h.run();
        for m in ["Emulator", "File", "View", "Tools", "Help"] {
            assert!(h.query_by_label(m).is_none(), "{m}");
        }
        // the panel is still there
        assert!(h.query_by_label("Restart").is_some());
    }

    #[test]
    fn the_status_bars_figures_keep_their_slots() {
        let ctx = egui::Context::default();
        ctx.set_fonts(crate::gui::fonts());
        crate::gui::style(&ctx, 1);
        let mut widths = Vec::new();
        for (t, sp) in [
            ("0.000 s", "-"),
            ("9.999 s", "0.95x"),
            ("12345.678 s", "1.00x"),
            ("111.111 s", "12.34x"),
        ] {
            let mut got = (0.0, 0.0, 0.0);
            ctx.run_ui(Default::default(), |ui| {
                let font = values(11.5);
                ui.horizontal(|ui| {
                    let a = slot(ui, t, TIME_SLOT, &font, Color32::WHITE).rect;
                    let b = slot(ui, sp, SPEED_SLOT, &font, Color32::WHITE).rect;
                    let next = ui.label("message").rect;
                    got = (a.width(), b.width(), next.left());
                });
            })
            .textures_delta
            .clear();
            widths.push(got);
        }
        assert!(widths.iter().all(|w| *w == widths[0]), "{widths:?}");
    }
}
