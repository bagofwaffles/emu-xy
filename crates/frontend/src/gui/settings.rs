//! The Settings tab (`docs/frontend.md`, "Settings"): categories at the left (in a narrow panel,
//! across the top), one row per setting with its name, a line on what it is or means and its
//! control at the right (in a narrow panel, under it), and a bar at the foot that says what runs
//! or what waits for a restart. The state is [`crate::bootsrc::Desk`]'s; the page draws it
//! ([`SettingsView`]) and says what a click asks for ([`SettingsEvent`]).
//!
//! The keyboard is the unit's until Tab moves it to the page: then Tab, the arrows, Space and
//! Enter work the page's controls (the focused one outlined), text goes into the field being
//! edited, and Escape or a click elsewhere gives the keys back ([`has_keyboard`]).

use std::path::{Path, PathBuf};

use eframe::egui::{self, Align, Color32, Layout, RichText, Sense, Stroke, Ui, UiBuilder};

use super::panel::Metric;
use super::{rgb, values};
use crate::bootsrc::{Bar, Desk, Download, Line, Mode, Source, Step};
use crate::settings::{
    AudioView, Category, Change, Key, MidiIn, MAX_AUDIO_DELAY_MS, MAX_TEXT_SIZE,
};
use crate::setup::Import;
use crate::tx6::Finish;
use crate::ui::{palette as pal, DisplayZoom};
use crate::update::Report;
use crate::view::Orientation;

/// A folder the Folders category shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Folder {
    Screenshots,
    Videos,
    Saves,
    /// The per-user folder.
    Own,
}

/// What the page shows.
#[derive(Clone, Debug)]
pub struct SettingsView {
    pub desk: Desk,
    pub download: Download,
    pub import: Import,
    /// Why the emulator is not running, if it is not.
    pub stopped: Option<String>,
    /// The emulator's own pacing (the menu's and Ctrl+T's).
    pub real_time: bool,
    /// The key legend on the unit (Ctrl+H).
    pub legend: bool,
    /// The key map's file (`None`: the built-in map), and whether `--config` named it.
    pub key_map: Option<PathBuf>,
    pub key_map_given: bool,
    /// The computer's MIDI inputs (`None`: not looked at yet), and those open (`None`: being
    /// opened).
    pub midi_ports: Option<Vec<String>>,
    pub midi_open: Option<Vec<String>>,
    /// This system has virtual MIDI ports.
    pub virtual_midi: bool,
    /// The unit the window shows.
    pub model: images::Model,
    pub screenshots: PathBuf,
    pub videos: PathBuf,
    pub saves: PathBuf,
    /// The home folder, written `~`.
    pub home: Option<PathBuf>,
    /// The command-line runner beside the window's program.
    pub cli: Option<PathBuf>,
    /// The program's version, and the check for a newer one.
    pub version: String,
    pub update: Report,
}

impl SettingsView {
    /// A view of `desk` with nothing else known (tests, the `ui_shot` example).
    pub fn new(desk: Desk) -> SettingsView {
        SettingsView {
            desk,
            download: Download::Idle,
            import: Import::Idle,
            stopped: None,
            real_time: true,
            legend: false,
            key_map: None,
            key_map_given: false,
            midi_ports: None,
            midi_open: None,
            virtual_midi: cfg!(unix),
            model: images::Model::default(),
            screenshots: crate::capture::pictures_dir(None),
            videos: crate::capture::movies_dir(None),
            saves: PathBuf::from("saves"),
            home: None,
            cli: None,
            version: host::version_line("emu-xy"),
            update: Report::None,
        }
    }
}

/// What a click on the page asks for.
#[derive(Clone, Debug, PartialEq)]
pub enum SettingsEvent {
    /// A setting's new value.
    Set(Change),
    /// Start the unit with this.
    Pick(Source),
    /// Its file dialog (the bootloader file, the flash dump).
    ChooseFile(Source),
    /// waffle-boot's download, or a look for a newer one.
    Download,
    /// The first run's "Download and start".
    DownloadAndStart,
    /// The firmware folder's dialog.
    ImportFirmware,
    Undo,
    /// Start the emulator (again) on what the page says.
    Restart,
    OpenFolder(Folder),
    /// A folder's dialog.
    ChooseFolder(Folder),
    /// The Keys tab.
    EditKeys,
    /// The key legend on the unit, on or off.
    Legend,
    /// Ask for the latest release now.
    CheckForUpdate,
}

/// A menu's shortcuts: its title, and each command with its keys.
pub type Shortcuts = Vec<(&'static str, Vec<(String, &'static str)>)>;

/// The menus' commands that have a hotkey, so that the page's list is the menus'.
pub fn shortcuts(menus: &[super::menu::Menu]) -> Shortcuts {
    menus
        .iter()
        .map(|m| {
            let items = m.items().filter(|i| i.shown && !i.keys.is_empty());
            (m.title, items.map(|i| (i.label.clone(), i.keys)).collect())
        })
        .collect()
}

/// Whether the page has the keyboard, the Settings tab being the one shown: one of its
/// controls has the focus.
pub fn has_keyboard(ctx: &egui::Context) -> bool {
    ctx.memory(|m| m.focused()).is_some()
}

/// Whether a key goes to the page rather than to the unit, the Settings tab being the one
/// shown: any without Ctrl (the hotkeys are the window's) while the page has the keyboard, and
/// Tab, which gives it.
pub fn takes_key(has_keyboard: bool, tab: bool, ctrl: bool) -> bool {
    !ctrl && (has_keyboard || tab)
}

/// The page's width below which the categories go across the top, and the least width beside a
/// control its text may have before the control goes under it; the rows' greatest width
/// (points at UI scale 1).
const NARROW_W: f32 = 520.0;
const TEXT_MIN_W: f32 = 190.0;
const ROW_MAX_W: f32 = 760.0;

/// Draw the page in what is left of `ui`.
pub fn show(ui: &mut Ui, v: &SettingsView, keys: &Shortcuts, out: &mut Vec<SettingsEvent>) {
    let s = Metric::of(ui).s;
    let all = ui.available_rect_before_wrap();
    let category = v.desk.prefs.now().category;
    // the bar is drawn last, so that Tab goes through the page from its top; its height is the
    // last pass's
    // Tab from the unit starts at the category shown, not at the window's first control
    let had = egui::Id::unique("settings had the keyboard");
    let enter = !ui.data(|d| d.get_temp::<bool>(had)).unwrap_or(false)
        && ui.input(|i| i.key_pressed(egui::Key::Tab));
    let bar_id = egui::Id::unique("settings bar height");
    let bar_h = ui
        .data(|d| d.get_temp::<f32>(bar_id))
        .unwrap_or(30.0 * s)
        .min(all.height() * 0.6);
    let (page, foot) = all.split_top_bottom_at_y(all.bottom() - bar_h);
    let mut child = |r: egui::Rect, salt: &str| {
        let mut u = ui.new_child(UiBuilder::new().max_rect(r).id_salt(salt));
        u.set_clip_rect(r.intersect(ui.clip_rect()));
        u
    };
    let content = if page.width() >= NARROW_W * s {
        let (nav, content) = page.split_left_right_at_x(page.left() + 132.0 * s);
        let mut u = child(nav, "categories");
        u.spacing_mut().item_spacing.y = 2.0 * s;
        for c in Category::ALL {
            category_button(&mut u, c, category, (true, enter), out);
        }
        u.painter()
            .vline(nav.right() - 4.0 * s, nav.y_range(), hair());
        content.with_min_x(content.left() + 8.0 * s)
    } else {
        let mut u = child(page, "categories");
        u.horizontal_wrapped(|ui| {
            for c in Category::ALL {
                category_button(ui, c, category, (false, enter), out);
            }
        });
        let y = u.min_rect().bottom() + 3.0 * s;
        u.painter().hline(page.x_range(), y, hair());
        page.with_min_y((y + 3.0 * s).min(page.bottom()))
    };
    let mut u = child(content, "page");
    egui::ScrollArea::vertical()
        .id_salt(("settings page", category))
        .auto_shrink([false, false])
        .show(&mut u, |ui| match category {
            Category::Setup => setup(ui, v, out),
            Category::Display => display(ui, v, out),
            Category::Audio => audio(ui, v, out),
            Category::Keys => key_page(ui, v, keys, out),
            Category::Folders => folders(ui, v, out),
            Category::Advanced => advanced(ui, v, out),
        });
    let mut u = child(foot, "bar");
    bar(&mut u, &v.desk.bar(v.stopped.as_deref()), out);
    let used = u.min_rect().height();
    if (used - bar_h).abs() > 0.5 && used < all.height() * 0.6 {
        ui.data_mut(|d| d.insert_temp(bar_id, used));
        ui.ctx().request_discard("the settings bar's height");
        ui.ctx().request_repaint();
    }
    let has = has_keyboard(ui.ctx());
    ui.data_mut(|d| d.insert_temp(had, has));
    ui.advance_cursor_after_rect(all);
}

/// A hairline between rows and columns.
fn hair() -> Stroke {
    Stroke::new(1.0, rgb(pal::RULE))
}

/// The tabs' blue, for what is selected and the bar's main button.
pub(super) fn selected(ui: &Ui) -> Color32 {
    ui.visuals().selection.bg_fill
}

/// A control as it is drawn everywhere on the page: outlined while it has the keyboard's
/// focus, scrolled to when it gets it, and named `label` for a screen reader.
pub(super) fn focusable(ui: &Ui, r: &egui::Response, label: &str, on: Option<bool>) {
    let enabled = r.enabled();
    r.widget_info(|| match on {
        Some(on) => egui::WidgetInfo::selected(egui::Role::Button, enabled, on, label),
        None => egui::WidgetInfo::labeled(egui::Role::Button, enabled, label),
    });
    ring(ui, r);
}

/// The focus's outline, and the scroll to it.
fn ring(ui: &Ui, r: &egui::Response) {
    if r.has_focus() {
        ui.painter().rect_stroke(
            r.rect.expand(1.0),
            egui::CornerRadius::same(super::RADIUS),
            Stroke::new(1.5, ui.visuals().selection.stroke.color),
            egui::StrokeKind::Outside,
        );
    }
    if r.gained_focus() {
        r.scroll_to_me(None);
    }
}

fn category_button(
    ui: &mut Ui,
    c: Category,
    now: Category,
    (wide, enter): (bool, bool),
    out: &mut Vec<SettingsEvent>,
) {
    let s = Metric::of(ui).s;
    let mut b = egui::Button::selectable(c == now, c.title());
    if wide {
        b = b
            .min_size(egui::vec2(ui.available_width() - 10.0 * s, 20.0 * s))
            .right_text("");
    }
    let r = ui.add(b);
    if enter && c == now {
        r.request_focus();
    }
    focusable(ui, &r, &format!("Settings: {}", c.title()), Some(c == now));
    if r.clicked() && c != now {
        out.push(SettingsEvent::Set(Change::Category(c)));
    }
}

/// A push button; `label`: its name for a screen reader (several say "Open").
pub(super) fn button(ui: &mut Ui, text: &str, label: &str, on: bool) -> bool {
    let r = ui.add_enabled(on, egui::Button::new(text));
    focusable(ui, &r, label, None);
    r.clicked()
}

/// One value of a few, side by side, the one in use lit. The one clicked, if it is another.
fn choice<T: PartialEq + Clone>(
    ui: &mut Ui,
    name: &str,
    options: &[(T, &str)],
    now: &T,
    on: bool,
) -> Option<T> {
    let mut picked = None;
    egui::Frame::new()
        .fill(rgb(pal::GRAPH_BG))
        .stroke(hair())
        .corner_radius(egui::CornerRadius::same(super::RADIUS))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 1.0;
            ui.horizontal(|ui| {
                for (v, t) in options {
                    let is = v == now;
                    let r = ui.add_enabled(on, egui::Button::selectable(is, *t));
                    focusable(ui, &r, &format!("{name}: {t}"), Some(is));
                    if r.clicked() && !is {
                        picked = Some(v.clone());
                    }
                }
            });
        });
    picked
}

fn on_off(ui: &mut Ui, name: &str, now: bool, on: bool) -> Option<bool> {
    choice(ui, name, &[(false, "Off"), (true, "On")], &now, on)
}

/// A bar's row (the one at the foot, the notice of a newer release): no line over it, and as
/// wide as there is room.
pub(super) const BAR: &str = "bar";

/// A radio button in front of a row.
pub(super) struct Radio {
    on: bool,
    enabled: bool,
    /// A tooltip (a shortened path in full).
    tip: Option<String>,
}

/// A row: `text` at the left and `control` at the right, or under the text where the row is
/// narrow; with `radio`, the text is its button. Whether that was clicked.
pub(super) fn row(
    ui: &mut Ui,
    id: &str,
    radio: Option<Radio>,
    text: impl FnOnce(&mut Ui),
    control: impl FnOnce(&mut Ui),
) -> bool {
    let s = Metric::of(ui).s;
    let (pad, gap) = (4.0 * s, 12.0 * s);
    let room = ui.available_rect_before_wrap();
    let most = if id == BAR {
        f32::INFINITY
    } else {
        ROW_MAX_W * s
    };
    let w = room.width().min(most);
    let left = room.left();
    if id != BAR {
        ui.painter().hline(left..=left + w, room.top(), hair());
    }
    let top = room.top() + pad;
    // the control's width is its own, as the last pass measured it
    let key = ui.scope_id().with(("control", id));
    let known = ui.data(|d| d.get_temp::<f32>(key));
    let cw = known.unwrap_or(80.0 * s);
    let beside = cw < 1.0 || w - cw - gap >= TEXT_MIN_W * s;
    let indent = if radio.is_some() { 20.0 * s } else { 0.0 };
    let tw = if beside && cw >= 1.0 { w - cw - gap } else { w };
    let at = |x: f32, y: f32, w: f32, h: f32| {
        egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(w.max(1.0), h))
    };
    let mut t = ui.new_child(
        UiBuilder::new()
            .id_salt((id, "text"))
            .max_rect(at(left + indent, top, tw - indent, f32::INFINITY))
            .layout(Layout::top_down(Align::Min)),
    );
    t.spacing_mut().item_spacing.y = 1.0 * s;
    text(&mut t);
    let th = t.min_rect().height();
    let mut clicked = false;
    if let Some(r) = radio {
        clicked = radio_button(ui, id, &r, at(left, top, tw, th));
    }
    let least = ui.spacing().interact_size.y;
    let rect = if beside {
        at(left + w - cw, top, cw, th.max(least))
    } else {
        at(left + indent, top + th + 3.0 * s, w - indent, least)
    };
    let layout = if beside {
        Layout::left_to_right(Align::Center)
    } else {
        Layout::left_to_right(Align::Center).with_main_wrap(true)
    };
    let mut c = ui.new_child(
        UiBuilder::new()
            .id_salt((id, "control"))
            .max_rect(rect)
            .layout(layout),
    );
    if beside {
        c.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
    }
    control(&mut c);
    let used = c.min_rect();
    if (beside || known.is_none()) && known.is_none_or(|k| (k - used.width()).abs() > 0.5) {
        ui.data_mut(|d| d.insert_temp(key, used.width()));
        ui.ctx().request_discard("a settings row's control");
        ui.ctx().request_repaint();
    }
    let bottom = if beside {
        top + th.max(least)
    } else if used.width() < 1.0 {
        top + th
    } else {
        used.bottom()
    };
    ui.advance_cursor_after_rect(egui::Rect::from_min_max(
        room.left_top(),
        egui::pos2(left + w, bottom + pad),
    ));
    clicked
}

/// The radio button of a row whose text is in `rect` (the circle at its left, by the first
/// line); the whole text is its button.
fn radio_button(ui: &Ui, name: &str, r: &Radio, rect: egui::Rect) -> bool {
    let s = Metric::of(ui).s;
    let sense = if r.enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let mut resp = ui.interact(rect, ui.scope_id().with(("radio", name)), sense);
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, r.enabled, r.on, name));
    let line = ui.text_style_height(&egui::TextStyle::Body);
    let c = rect.left_top() + egui::vec2(7.0 * s, line / 2.0);
    let p = ui.painter();
    let edge = if !r.enabled {
        rgb(pal::RULE)
    } else if r.on || resp.hovered() {
        ui.visuals().selection.stroke.color
    } else {
        rgb(pal::GREY)
    };
    p.circle(c, 5.5 * s, rgb(pal::GRAPH_BG), Stroke::new(1.0 * s, edge));
    if r.on {
        p.circle_filled(c, 5.0 * s, selected(ui));
        p.circle_filled(c, 2.0 * s, ui.visuals().selection.stroke.color);
    }
    ring(ui, &resp);
    if let Some(t) = &r.tip {
        resp = resp.on_hover_text(t);
    }
    resp.clicked()
}

/// A row's name and the line under it.
pub(super) fn words(ui: &mut Ui, name: &str, line: &Line) {
    ui.add(
        egui::Label::new(RichText::new(name).color(rgb(pal::WHITE)))
            .wrap()
            .selectable(false),
    );
    small(ui, line);
}

/// The line under a row's name (amber for a problem).
fn small(ui: &mut Ui, line: &Line) {
    if line.text.is_empty() {
        return;
    }
    let c = if line.bad { pal::AMBER } else { pal::GREY };
    ui.add(
        egui::Label::new(RichText::new(&line.text).small().color(rgb(c)))
            .wrap()
            .selectable(false),
    );
}

/// `p` cut at its start to fit `w` points of `font`: whole folder names are left out, then
/// (one long name) characters, so the end, which tells paths apart, stays.
pub fn short_start(ui: &Ui, p: &str, font: &egui::FontId, w: f32) -> String {
    let fits = |t: &str| {
        ui.painter()
            .layout_no_wrap(t.to_string(), font.clone(), Color32::WHITE)
            .size()
            .x
            <= w
    };
    if fits(p) {
        return p.to_string();
    }
    let cuts = p.char_indices().filter(|(_, c)| matches!(c, '/' | '\\'));
    for (i, _) in cuts.skip(1) {
        let t = format!("…{}", &p[i..]);
        if t.chars().count() > 2 && fits(&t) {
            return t;
        }
    }
    for (i, c) in p.char_indices() {
        let t = format!("…{}", &p[i + c.len_utf8()..]);
        if fits(&t) {
            return t;
        }
    }
    "…".into()
}

/// A path on a line of its own, its start left out where it is too long, whole on hover.
fn path_line(ui: &mut Ui, p: &Path, home: Option<&Path>, hover: bool) {
    let font = values(egui::TextStyle::Small.resolve(ui.style()).size);
    let shown = crate::settings::short_path(p, home);
    let t = short_start(ui, &shown, &font, ui.available_width());
    let r = ui.add(
        egui::Label::new(RichText::new(t).font(font).color(rgb(pal::GREY)))
            .extend()
            .selectable(false),
    );
    if hover {
        r.on_hover_text(p.display().to_string());
    }
}

/// A heading over rows.
fn heading(ui: &mut Ui, t: &str) {
    let s = Metric::of(ui).s;
    ui.add_space(2.0 * s);
    ui.label(RichText::new(t).strong().color(rgb(pal::WHITE)));
    ui.add_space(2.0 * s);
}

/// "Set on the command line for this run", after `line`, where the command line set one of
/// `keys`.
fn given(v: &SettingsView, keys: &[Key], line: &str) -> Line {
    if keys.iter().any(|k| v.desk.prefs.given(*k)) {
        Line::ok(format!("{line}. Set on the command line for this run"))
    } else {
        Line::ok(line)
    }
}

/// A setting with a few values that acts at once.
struct Few<'a, T> {
    name: &'a str,
    key: Key,
    line: &'a str,
    options: &'a [(T, &'a str)],
    now: T,
    set: fn(T) -> Change,
}

fn few<T: PartialEq + Clone>(
    ui: &mut Ui,
    v: &SettingsView,
    f: Few<T>,
    out: &mut Vec<SettingsEvent>,
) {
    row(
        ui,
        f.name,
        None,
        |ui| words(ui, f.name, &given(v, &[f.key], f.line)),
        |ui| {
            if let Some(x) = choice(ui, f.name, f.options, &f.now, true) {
                out.push(SettingsEvent::Set((f.set)(x)));
            }
        },
    );
}

fn setup(ui: &mut Ui, v: &SettingsView, out: &mut Vec<SettingsEvent>) {
    let d = &v.desk;
    if d.first_run() {
        heading(ui, "Set up emu-xy");
        let [one, two] = d.steps(&v.download, &v.import);
        if step(ui, 1, &one) {
            out.push(SettingsEvent::ImportFirmware);
        }
        if step(ui, 2, &two) {
            out.push(if two.button.0 == "Start" {
                SettingsEvent::Restart
            } else {
                SettingsEvent::DownloadAndStart
            });
        }
    } else {
        heading(ui, "Firmware");
        firmware(ui, v, out);
    }
    ui.add_space(8.0 * Metric::of(ui).s);
    let sources = d.sources(&v.download);
    if !sources.is_empty() {
        heading(ui, "Start the unit with");
    }
    for r in sources {
        let tip = r.file.as_ref().map(|p| p.display().to_string());
        let clicked = row(
            ui,
            r.source.title(),
            Some(Radio {
                on: r.chosen,
                enabled: r.enabled,
                tip,
            }),
            |ui| {
                let c = if r.enabled { pal::WHITE } else { pal::GREY };
                // as tall as its text, which the radio's circle is level with
                ui.spacing_mut().interact_size.y = 0.0;
                ui.horizontal(|ui| {
                    ui.add(
                        egui::Label::new(RichText::new(r.source.title()).color(rgb(c)))
                            .selectable(false),
                    );
                    if r.running {
                        ui.add(
                            egui::Label::new(
                                RichText::new("running").small().color(rgb(pal::GREEN)),
                            )
                            .selectable(false),
                        );
                    }
                });
                if let Some(p) = &r.file {
                    path_line(ui, p, v.home.as_deref(), false);
                }
                small(ui, &r.line);
            },
            |ui| {
                if let Some((t, on)) = r.button {
                    let label = match r.source {
                        Source::BootloaderFile => "Choose a bootloader file…",
                        Source::FlashDump => "Choose a flash dump…",
                        _ => t,
                    };
                    if button(ui, t, label, on) {
                        out.push(match r.source {
                            Source::BootloaderFile | Source::FlashDump => {
                                SettingsEvent::ChooseFile(r.source)
                            }
                            _ => SettingsEvent::Download,
                        });
                    }
                }
            },
        );
        if clicked && !r.chosen {
            out.push(SettingsEvent::Pick(r.source));
        }
    }
}

/// A step of the first run: its number (ticked when done), and its button, lit when it is the
/// one to press.
fn step(ui: &mut Ui, n: u8, s: &Step) -> bool {
    let mut clicked = false;
    row(
        ui,
        s.title,
        None,
        |ui| {
            let k = Metric::of(ui).s;
            let r = ui.available_rect_before_wrap();
            let line = ui.text_style_height(&egui::TextStyle::Body);
            let c = r.left_top() + egui::vec2(8.0 * k, line / 2.0 + 1.0 * k);
            let p = ui.painter();
            if s.done {
                p.circle_filled(c, 7.5 * k, rgb(pal::GREEN).gamma_multiply(0.35));
                let w = Stroke::new(1.5 * k, rgb(pal::GREEN));
                let at = |x: f32, y: f32| c + egui::vec2(x * k, y * k);
                p.line_segment([at(-3.0, 0.0), at(-1.0, 2.5)], w);
                p.line_segment([at(-1.0, 2.5), at(3.5, -2.5)], w);
            } else {
                let fill = if s.button.1 {
                    selected(ui)
                } else {
                    rgb(pal::RULE)
                };
                p.circle_filled(c, 7.5 * k, fill);
                p.text(
                    c,
                    egui::Align2::CENTER_CENTER,
                    n.to_string(),
                    values(10.0 * k),
                    rgb(pal::WHITE),
                );
            }
            let mut t = ui.new_child(UiBuilder::new().max_rect(r.with_min_x(r.left() + 22.0 * k)));
            words(&mut t, s.title, &s.line);
            let used = t.min_rect();
            ui.advance_cursor_after_rect(used.with_min_x(r.left()));
        },
        |ui| {
            let (text, on) = s.button;
            let mut b = egui::Button::new(text);
            if on && !s.done {
                b = b.fill(selected(ui));
            }
            let r = ui.add_enabled(on, b);
            focusable(ui, &r, text, None);
            clicked = r.clicked();
        },
    );
    clicked
}

fn firmware(ui: &mut Ui, v: &SettingsView, out: &mut Vec<SettingsEvent>) {
    let d = &v.desk;
    let busy = matches!(v.import, Import::Busy(..));
    let (name, line, text) = match (&d.mode, d.firmware()) {
        (Mode::Board(b), _) => (
            "From the board file".to_string(),
            Line::ok(format!(
                "Set on the command line for this run: --board {}",
                b.display()
            )),
            None,
        ),
        (_, Some((ver, _))) => (
            format!("{} firmware {ver}", d.model().title()),
            d.firmware_line(&v.import),
            Some("Replace…"),
        ),
        (_, None) => (
            "Firmware".into(),
            d.firmware_line(&v.import),
            Some("Import…"),
        ),
    };
    row(
        ui,
        "firmware",
        None,
        |ui| words(ui, &name, &line),
        |ui| {
            if let Some(t) = text {
                if button(
                    ui,
                    t,
                    &format!("{} the firmware…", t.trim_end_matches('…')),
                    !busy,
                ) {
                    out.push(SettingsEvent::ImportFirmware);
                }
            }
        },
    );
}

fn display(ui: &mut Ui, v: &SettingsView, out: &mut Vec<SettingsEvent>) {
    let p = v.desk.prefs.now();
    heading(ui, "Display");
    if v.model.on_the_board() {
        large_display(ui, v, out);
    } else {
        few(
            ui,
            v,
            Few {
                name: "The TX-6's finish",
                key: Key::Finish,
                line: "The unit is sold in both",
                options: &[(Finish::Silver, "Silver"), (Finish::Black, "Black")],
                now: p.tx6_finish,
                set: Change::Finish,
            },
            out,
        );
    }
    few(
        ui,
        v,
        Few {
            name: "Audio view",
            key: Key::AudioView,
            line: "What the Monitors tab draws under the level bars",
            options: &[
                (AudioView::Waveform, "Waveform"),
                (AudioView::Spectrum, "Spectrum"),
            ],
            now: p.audio_view,
            set: Change::AudioView,
        },
        out,
    );
    few(
        ui,
        v,
        Few {
            name: "Text size of this panel",
            key: Key::TextSize,
            line: "The tabs, the panel and the status bar",
            options: &[(1, "1x"), (2, "2x"), (3, "3x"), (MAX_TEXT_SIZE, "4x")],
            now: p.text_size,
            set: Change::TextSize,
        },
        out,
    );
    if !v.model.on_the_board() {
        // its display has one colour and is part of its drawing
        return;
    }
    few(
        ui,
        v,
        Few {
            name: "Swap red and blue",
            key: Key::SwapRb,
            line: "For checking panel code (Ctrl+B)",
            options: &[(false, "Off"), (true, "On")],
            now: p.swap_rb,
            set: Change::SwapRb,
        },
        out,
    );
    few(
        ui,
        v,
        Few {
            name: "Invert colours",
            key: Key::Invert,
            line: "For checking panel code (Ctrl+I)",
            options: &[(false, "Off"), (true, "On")],
            now: p.invert,
            set: Change::Invert,
        },
        out,
    );
}

/// The display drawn again under the face.
fn large_display(ui: &mut Ui, v: &SettingsView, out: &mut Vec<SettingsEvent>) {
    let p = v.desk.prefs.now();
    few(
        ui,
        v,
        Few {
            name: "Large display under the unit",
            key: Key::DisplayUnder,
            line: "The unit's screen again, enlarged (Ctrl+Z)",
            options: &[
                (DisplayZoom::Off, "Off"),
                (DisplayZoom::X1, "1x"),
                (DisplayZoom::X1_5, "1.5x"),
                (DisplayZoom::X2, "2x"),
            ],
            now: p.zoom(),
            set: Change::DisplayUnder,
        },
        out,
    );
    few(
        ui,
        v,
        Few {
            name: "Its direction",
            key: Key::Direction,
            line: if p.zoom().shown() {
                "As the unit shows it, or the raw portrait panel (Ctrl+O)"
            } else {
                "As the unit shows it, or the raw portrait panel (Ctrl+O). Seen when the large \
                 display is on"
            },
            options: &[
                (Orientation::Landscape, "As drawn"),
                (Orientation::Panel, "Raw panel"),
            ],
            now: p.orientation,
            set: Change::Direction,
        },
        out,
    );
}

/// The MIDI input row's line: what is open.
fn midi_line(v: &SettingsView) -> String {
    let want = &v.desk.prefs.now().midi_in;
    match (want, &v.midi_open) {
        (MidiIn::Off, _) => "No MIDI input is opened".into(),
        (_, None) => "Opening the ports".into(),
        (MidiIn::Named(n), Some(o)) if o.is_empty() => format!("{n} is not connected"),
        (_, Some(o)) if o.is_empty() => "No MIDI input is connected".into(),
        (_, Some(o)) => format!("Plays the unit: {}", o.join(", ")),
    }
}

fn audio(ui: &mut Ui, v: &SettingsView, out: &mut Vec<SettingsEvent>) {
    let p = v.desk.prefs.now();
    let prefs = &v.desk.prefs;
    heading(ui, "Audio");
    let computer = match (p.sound, cfg!(target_os = "macos")) {
        (false, _) => "Nothing is played",
        (_, true) => "Plays through the Mac's output",
        _ => "Plays through this computer's output",
    };
    row(
        ui,
        "Sound",
        None,
        |ui| words(ui, "Sound", &given(v, &[Key::Sound], computer)),
        |ui| {
            if let Some(b) = on_off(ui, "Sound", p.sound, !prefs.given(Key::Sound)) {
                out.push(SettingsEvent::Set(Change::Sound(b)));
            }
        },
    );
    row(
        ui,
        "Audio delay",
        None,
        |ui| {
            let l = "More delay, fewer dropouts. The usual is 80 ms";
            words(ui, "Audio delay", &given(v, &[Key::AudioDelay], l))
        },
        |ui| delay(ui, p.audio_delay_ms, !prefs.given(Key::AudioDelay), out),
    );
    ui.add_space(8.0 * Metric::of(ui).s);
    heading(ui, "MIDI");
    row(
        ui,
        "MIDI input",
        None,
        |ui| words(ui, "MIDI input", &given(v, &[Key::MidiIn], &midi_line(v))),
        |ui| midi_in(ui, v, out),
    );
    let port = format!(
        "A port named {} that music programs can use",
        crate::midi_io::usb_port(v.model)
    );
    let (line, can) = if !v.virtual_midi {
        ("Not on this system: it has no virtual MIDI ports", false)
    } else if v.desk.mode == Mode::Fake {
        ("Not with the test pattern, which has no USB", false)
    } else {
        (port.as_str(), true)
    };
    row(
        ui,
        "USB MIDI port",
        None,
        |ui| {
            words(
                ui,
                "USB MIDI port for a DAW",
                &given(v, &[Key::UsbMidi], line),
            )
        },
        |ui| {
            let on = can && !prefs.given(Key::UsbMidi);
            if let Some(b) = on_off(ui, "USB MIDI port", p.usb_midi && can, on) {
                out.push(SettingsEvent::Set(Change::UsbMidi(b)));
            }
        },
    );
}

/// The audio delay's field: dragged or typed; it counts when the drag or the typing ends.
fn delay(ui: &mut Ui, now: u64, on: bool, out: &mut Vec<SettingsEvent>) {
    let key = ui.scope_id().with("audio delay draft");
    let mut ms = ui.data(|d| d.get_temp::<u64>(key)).unwrap_or(now);
    let r = ui.add_enabled(
        on,
        egui::DragValue::new(&mut ms)
            .range(0..=MAX_AUDIO_DELAY_MS)
            .speed(1.0)
            .suffix(" ms"),
    );
    ring(ui, &r);
    let r = r.on_hover_text("Drag, or click and type");
    if r.changed() {
        ui.data_mut(|d| d.insert_temp(key, ms));
    }
    if !r.dragged() && !r.has_focus() && ui.data(|d| d.get_temp::<u64>(key)).is_some() {
        ui.data_mut(|d| d.remove_temp::<u64>(key));
        if ms != now {
            out.push(SettingsEvent::Set(Change::AudioDelay(ms)));
        }
    }
}

fn midi_in(ui: &mut Ui, v: &SettingsView, out: &mut Vec<SettingsEvent>) {
    let now = &v.desk.prefs.now().midi_in;
    let name = |m: &MidiIn| match m {
        MidiIn::All => "All inputs".to_string(),
        MidiIn::Off => "Off".into(),
        MidiIn::Named(n) => n.clone(),
    };
    let mut options = vec![MidiIn::All, MidiIn::Off];
    let ports = v.midi_ports.iter().flatten();
    options.extend(ports.map(|p| MidiIn::Named(p.clone())));
    if !options.contains(now) {
        options.push(now.clone());
    }
    let r = egui::ComboBox::from_id_salt("midi in")
        .selected_text(name(now))
        .width(150.0 * Metric::of(ui).s)
        .truncate()
        .show_ui(ui, |ui| {
            for m in &options {
                let r = ui.selectable_label(m == now, name(m));
                ring(ui, &r);
                if r.clicked() && m != now {
                    out.push(SettingsEvent::Set(Change::MidiIn(m.clone())));
                }
            }
        })
        .response;
    r.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::ComboBox,
            true,
            format!("MIDI input: {}", name(now)),
        )
    });
    ring(ui, &r);
}

fn key_page(ui: &mut Ui, v: &SettingsView, keys: &Shortcuts, out: &mut Vec<SettingsEvent>) {
    heading(ui, "Keys");
    row(
        ui,
        "Key map",
        None,
        |ui| {
            let line = match (&v.key_map, v.key_map_given) {
                (None, _) => "The built-in map",
                (Some(_), false) => "Your own",
                (Some(_), true) => "Your own. Set on the command line for this run",
            };
            words(ui, "Key map", &Line::ok(line));
            if let Some(p) = &v.key_map {
                path_line(ui, p, v.home.as_deref(), true);
            }
        },
        |ui| {
            if button(ui, "Edit…", "Edit the key map…", true) {
                out.push(SettingsEvent::EditKeys);
            }
        },
    );
    row(
        ui,
        "Key legend",
        None,
        |ui| {
            let l = "Which computer key plays which key, on the unit above (Ctrl+H)";
            words(ui, "Key legend", &Line::ok(l));
        },
        |ui| {
            if on_off(ui, "Key legend", v.legend, true).is_some() {
                out.push(SettingsEvent::Legend);
            }
        },
    );
    let s = Metric::of(ui).s;
    ui.add_space(8.0 * s);
    heading(ui, "Shortcuts");
    ui.set_max_width(ui.available_width().min(ROW_MAX_W * s));
    ui.spacing_mut().item_spacing.x = 24.0 * s;
    let n = ((ui.available_width() / (230.0 * s)).floor() as usize).clamp(1, 3);
    // each menu's list into the shortest column so far
    let mut columns: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut lens = vec![0; n];
    for (i, (_, items)) in keys.iter().enumerate() {
        let c = (0..n).min_by_key(|c| lens[*c]).unwrap_or(0);
        columns[c].push(i);
        lens[c] += items.len() + 2;
    }
    ui.columns(n, |uis| {
        for (ui, groups) in uis.iter_mut().zip(&columns) {
            for (title, items) in groups.iter().map(|g| &keys[*g]) {
                ui.label(RichText::new(*title).small().color(rgb(pal::GREY)));
                for (what, key) in items {
                    ui.horizontal(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.label(
                                RichText::new(*key)
                                    .font(values(11.5 * s))
                                    .color(rgb(pal::GREY)),
                            );
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                ui.add(
                                    egui::Label::new(RichText::new(what).color(rgb(pal::WHITE)))
                                        .truncate(),
                                );
                            });
                        });
                    });
                }
                ui.add_space(6.0 * s);
            }
        }
    });
}

fn folders(ui: &mut Ui, v: &SettingsView, out: &mut Vec<SettingsEvent>) {
    heading(ui, "Folders");
    let p = v.desk.prefs.now();
    let own = v.desk.dir();
    for (f, name, line, path, set) in [
        (
            Folder::Screenshots,
            "Screenshots",
            given(v, &[Key::Screenshots], "Ctrl+G, Ctrl+Shift+G"),
            Some(v.screenshots.as_path()),
            Some((Change::Screenshots(None), p.screenshots_dir.is_some())),
        ),
        (
            Folder::Videos,
            "Videos",
            given(v, &[Key::Videos], "Ctrl+V"),
            Some(v.videos.as_path()),
            Some((Change::Videos(None), p.videos_dir.is_some())),
        ),
        (
            Folder::Saves,
            "Saves",
            Line::ok("Snapshots (Ctrl+S) and input recordings (Ctrl+R)"),
            Some(v.saves.as_path()),
            None,
        ),
        (
            Folder::Own,
            "emu-xy's own folder",
            match own {
                Some(_) => Line::ok("Settings, the firmware, waffle-boot, caches and saves"),
                None => Line::bad(board::boot::NO_CONFIG_DIR),
            },
            own,
            None,
        ),
    ] {
        row(
            ui,
            name,
            None,
            |ui| {
                words(ui, name, &line);
                if let Some(p) = path {
                    path_line(ui, p, v.home.as_deref(), true);
                }
            },
            |ui| {
                let Some(p) = path else { return };
                if let Some((default, changed)) = set {
                    if changed && button(ui, "Default", &format!("{name}: the default"), true) {
                        out.push(SettingsEvent::Set(default));
                    }
                    if button(ui, "Change…", &format!("{name}: change…"), true) {
                        out.push(SettingsEvent::ChooseFolder(f));
                    }
                }
                copy_button(ui, name, p);
                if button(ui, "Open", &format!("{name}: open"), true) {
                    out.push(SettingsEvent::OpenFolder(f));
                }
            },
        );
    }
}

/// "Copy path": `p` whole, to the clipboard.
fn copy_button(ui: &mut Ui, name: &str, p: &Path) {
    if button(ui, "Copy path", &format!("{name}: copy path"), true) {
        ui.ctx().copy_text(p.display().to_string());
    }
}

fn advanced(ui: &mut Ui, v: &SettingsView, out: &mut Vec<SettingsEvent>) {
    let prefs = &v.desk.prefs;
    heading(ui, "Advanced");
    let attached = v.desk.mode == Mode::Attached;
    few(
        ui,
        v,
        Few {
            name: "Run at real-time speed",
            key: Key::RealTime,
            line: if attached {
                "The attached emulator's. Off runs as fast as it can (Ctrl+T)"
            } else {
                "Off runs as fast as it can (Ctrl+T)"
            },
            options: &[(false, "Off"), (true, "On")],
            now: v.real_time,
            set: Change::RealTime,
        },
        out,
    );
    row(
        ui,
        "Fast start",
        None,
        |ui| {
            let l = "Opens at the main screen; off boots from power-on each time";
            words(ui, "Fast start", &given(v, &[Key::FastStart], l))
        },
        |ui| {
            let on = !prefs.given(Key::FastStart);
            if let Some(b) = on_off(ui, "Fast start", prefs.now().fast_start, on) {
                out.push(SettingsEvent::Set(Change::FastStart(b)));
            }
        },
    );
    row(
        ui,
        "Command-line tool",
        None,
        |ui| {
            let l = match &v.cli {
                Some(_) => "emu-xy, the runner without a window. Run it by this path",
                None => "emu-xy, the runner without a window, is not beside this program",
            };
            words(ui, "Command-line tool", &Line::ok(l));
            if let Some(p) = &v.cli {
                path_line(ui, p, v.home.as_deref(), true);
            }
        },
        |ui| {
            if let Some(p) = &v.cli {
                copy_button(ui, "Command-line tool", p);
            }
        },
    );
    ui.add_space(8.0 * Metric::of(ui).s);
    heading(ui, "Updates");
    few(
        ui,
        v,
        Few {
            name: "Check for updates",
            key: Key::UpdateCheck,
            line: "Asks GitHub once a day for the latest release. Nothing about you or your \
                   files is sent",
            options: &[(false, "Off"), (true, "On")],
            now: prefs.now().update_check,
            set: Change::UpdateCheck,
        },
        out,
    );
    row(
        ui,
        "version",
        None,
        |ui| words(ui, &v.version, &super::update::report_line(&v.update)),
        |ui| {
            let on = v.update != Report::Asking;
            if button(ui, "Check now", "Check for updates now", on) {
                out.push(SettingsEvent::CheckForUpdate);
            }
        },
    );
}

/// The bar at the foot: what runs, or what waits with Undo and Restart now.
fn bar(ui: &mut Ui, b: &Bar, out: &mut Vec<SettingsEvent>) {
    let s = Metric::of(ui).s;
    let all = ui.max_rect();
    let fill = if b.waiting {
        pal::TITLE_BG
    } else {
        pal::GROUP_BG
    };
    ui.painter()
        .rect_filled(all, egui::CornerRadius::same(super::RADIUS), rgb(fill));
    let inner = all.shrink2(egui::vec2(8.0 * s, 0.0));
    let mut u = ui.new_child(UiBuilder::new().max_rect(inner));
    let keyboard = has_keyboard(ui.ctx());
    row(
        &mut u,
        BAR,
        None,
        |ui| {
            let c = match (b.line.bad, b.waiting) {
                (true, _) => pal::AMBER,
                (_, true) => pal::WHITE,
                _ => pal::GREY,
            };
            ui.add(egui::Label::new(RichText::new(&b.line.text).color(rgb(c))).wrap());
            if keyboard {
                small(
                    ui,
                    &Line::ok("The keyboard is on this page: Esc gives it back to the unit"),
                );
            }
        },
        |ui| {
            if b.undo && button(ui, "Undo", "Undo", true) {
                out.push(SettingsEvent::Undo);
            }
            if b.restart {
                let r = ui.add(egui::Button::new("Restart now").fill(selected(ui)));
                focusable(ui, &r, "Restart now", None);
                if r.on_hover_text("The unit starts again with this").clicked() {
                    out.push(SettingsEvent::Restart);
                }
            }
        },
    );
    ui.advance_cursor_after_rect(u.min_rect().with_min_y(all.top()));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bootsrc::Pick;
    use crate::gui::menu;
    use crate::settings::{Prefs, Settings};
    use crate::setup::{self, Setup};
    use crate::ui::Hotkey;
    use eframe::egui::Role;
    use egui_kittest::kittest::{NodeT, Queryable};
    use egui_kittest::Harness;

    struct State {
        v: SettingsView,
        width: f32,
        events: Vec<SettingsEvent>,
        /// The page had the keyboard after the last pass.
        keyboard: bool,
        used: f32,
    }

    /// The page as the window has it: a change is made at once, and the next frame shows it.
    fn harness(v: SettingsView, width: f32, height: f32) -> Harness<'static, State> {
        Harness::builder()
            .with_size(egui::vec2(width + 40.0, height + 40.0))
            .with_context_setup(|ctx| {
                ctx.set_fonts(crate::gui::fonts());
                crate::gui::style(ctx, 1);
            })
            .build_ui_state(
                move |ui, s: &mut State| {
                    let keys: Shortcuts = vec![(
                        "View",
                        vec![("Next display under the face".into(), "Ctrl+Z")],
                    )];
                    let mut ev = Vec::new();
                    let r = ui.available_rect_before_wrap();
                    let r = egui::Rect::from_min_size(r.min, egui::vec2(s.width, height));
                    let mut u = ui.new_child(UiBuilder::new().max_rect(r));
                    show(&mut u, &s.v, &keys, &mut ev);
                    s.used = u.min_rect().width();
                    s.keyboard = has_keyboard(ui.ctx());
                    for e in ev {
                        match &e {
                            SettingsEvent::Set(c) => {
                                s.v.desk.prefs.set(c).unwrap();
                                s.v.real_time = s.v.desk.prefs.now().real_time;
                            }
                            SettingsEvent::Pick(x) => {
                                let _ = s.v.desk.pick(*x);
                            }
                            SettingsEvent::Undo => s.v.desk.undo().unwrap(),
                            SettingsEvent::Restart => s.v.desk.started(),
                            SettingsEvent::Legend => s.v.legend = !s.v.legend,
                            _ => {}
                        }
                        s.events.push(e);
                    }
                },
                State {
                    v,
                    width,
                    events: Vec::new(),
                    keyboard: false,
                    used: 0.0,
                },
            )
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("emu-xy-page-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A page over a firmware with its own bootloader and a downloaded waffle-boot; `runs`:
    /// the unit runs with waffle-boot, else nothing was started.
    fn view(name: &str, runs: bool, given: Vec<Change>) -> SettingsView {
        let dir = tmp(name);
        let fw = dir.join("firmware/1.2.1");
        std::fs::create_dir_all(fw.join("blackfin/bin")).unwrap();
        std::fs::create_dir_all(fw.join("blackfin/content")).unwrap();
        std::fs::write(fw.join("firmware.version"), "1.2.1").unwrap();
        std::fs::write(setup::os_ldr(&fw), "").unwrap();
        std::fs::write(setup::firmware_bootloader(&fw), "").unwrap();
        let setup = Setup {
            firmware: Some(fw),
            ..Setup::default()
        };
        let path = dir.join("settings.txt");
        let prefs = Prefs::new(Settings::default(), given, Some(path));
        let source = board::boot::BootSource::WaffleBoot;
        let desk = Desk::new(
            Mode::Setup,
            Some(dir),
            setup,
            prefs,
            runs.then_some(&source),
            Some("0.9.59".into()),
        );
        SettingsView {
            virtual_midi: true,
            model: images::Model::default(),
            midi_ports: Some(vec!["Keystation 49".into()]),
            midi_open: Some(vec!["Keystation 49".into()]),
            cli: Some("/a/long/way/down/to/the/folder/of/the/program/emu-xy".into()),
            ..SettingsView::new(desk)
        }
    }

    fn go(h: &mut Harness<State>, c: Category) {
        h.get_by_label(&format!("Settings: {}", c.title())).click();
        h.run();
        assert_eq!(h.state().v.desk.prefs.now().category, c);
    }

    /// Whether the button (or the radio button) named `label` is the one lit.
    fn selected_of(h: &Harness<State>, label: &str) -> bool {
        let role = |n: &egui_kittest::Node| {
            matches!(n.accesskit_node().role(), Role::Button | Role::RadioButton)
        };
        let n = h.get_all_by_label(label).find(role).expect(label);
        let t = n.accesskit_node().toggled();
        t == Some(egui::accesskit::Toggled::True)
    }

    fn click_source(h: &mut Harness<State>, s: Source) {
        h.get_by_role_and_label(Role::RadioButton, s.title())
            .click();
        h.run();
    }

    /// Every category, waiting and first run, from a very narrow panel to a wide one: nothing
    /// is drawn past the width, and no control over another.
    #[test]
    fn every_category_fits_every_width() {
        for runs in [true, false] {
            for width in [300.0f32, 380.0, 520.0, 700.0, 1184.0] {
                let mut v = view(&format!("fit-{runs}-{width}"), runs, Vec::new());
                let far = v.desk.dir().unwrap().join("a/long/way/down/opxy_flash.bin");
                v.desk.chose_file(Source::FlashDump, far).unwrap();
                v.desk.prefs.set(&Change::AudioDelay(120)).unwrap();
                let mut h = harness(v, width, 420.0);
                h.run();
                for c in Category::ALL {
                    go(&mut h, c);
                    let used = h.state().used;
                    assert!(used <= width + 0.5, "{c:?} at {width}: {used} points");
                    let mut seen: Vec<(String, egui::Rect)> = Vec::new();
                    let nodes: Vec<_> = h.root().children_recursive().collect();
                    for n in nodes {
                        let role = n.accesskit_node().role();
                        if !matches!(role, Role::Button | Role::RadioButton | Role::ComboBox) {
                            continue;
                        }
                        let l = n.accesskit_node().label().unwrap_or_default();
                        let r = n.rect();
                        assert!(
                            r.left() >= 0.0 && r.right() <= 8.0 + width + 1.0,
                            "{c:?} at {width}: {l} at {r:?}"
                        );
                        for (other, o) in &seen {
                            let i = r.intersect(*o);
                            assert!(
                                i.width() < 1.0 || i.height() < 1.0,
                                "{c:?} at {width}: {l} is over {other}"
                            );
                        }
                        seen.push((l, r));
                    }
                    assert!(seen.len() > 6, "{c:?}: {seen:?}");
                }
            }
        }
    }

    #[test]
    fn the_update_check_is_turned_off_and_asked_for_and_says_what_it_found() {
        use crate::update::Version;
        let mut h = harness(view("updates", true, Vec::new()), 800.0, 420.0);
        h.run();
        go(&mut h, Category::Advanced);
        assert!(selected_of(&h, "Check for updates: On"), "the default");
        h.get_by_label_contains("Asks GitHub once a day");
        h.get_by_label(&host::version_line("emu-xy"));
        h.get_by_label("Not checked since this window opened");
        h.get_by_label("Check for updates now").click();
        h.run();
        assert_eq!(
            h.state().events.last(),
            Some(&SettingsEvent::CheckForUpdate)
        );
        for (r, says) in [
            (Report::Asking, "Asking GitHub for the latest release"),
            (
                Report::UpToDate(Version(0, 3, 5)),
                "Up to date. The latest release is 0.3.5",
            ),
            (Report::Newer(Version(9, 0, 1)), "emu-xy 9.0.1 is available"),
            (Report::Failed("why".into()), "The check failed: why"),
        ] {
            h.state_mut().v.update = r;
            h.run();
            h.get_by_label(says);
        }
        h.get_by_label("Check for updates: Off").click();
        h.run();
        assert!(!h.state().v.desk.prefs.now().update_check);
    }

    #[test]
    fn a_source_is_picked_undone_and_started() {
        let mut h = harness(view("pick", true, Vec::new()), 800.0, 420.0);
        h.run();
        h.get_by_label("Running firmware 1.2.1 with waffle-boot 0.9.59");
        assert!(h.query_by_label("Restart now").is_none());
        assert!(h.query_by_label("Undo").is_none());
        click_source(&mut h, Source::Firmware);
        assert!(selected_of(&h, "Firmware's own bootloader"));
        h.get_by_label("Change waiting: start with the firmware's own bootloader");
        h.get_by_label("Undo").click();
        h.run();
        assert!(selected_of(&h, "waffle-boot"));
        assert!(h.query_by_label("Restart now").is_none());
        // one without a file asks for it, and nothing changes
        click_source(&mut h, Source::BootloaderFile);
        assert!(selected_of(&h, "waffle-boot"));
        assert_eq!(
            h.state_mut().v.desk.pick(Source::BootloaderFile).0,
            Pick::AskFile
        );
        h.get_by_label("Choose a flash dump…").click();
        h.run();
        click_source(&mut h, Source::Firmware);
        h.get_by_label("Restart now").click();
        h.run();
        h.get_by_label("Running firmware 1.2.1 with the firmware's own bootloader");
        assert_eq!(
            h.state().events,
            vec![
                SettingsEvent::Pick(Source::Firmware),
                SettingsEvent::Undo,
                SettingsEvent::Pick(Source::BootloaderFile),
                SettingsEvent::ChooseFile(Source::FlashDump),
                SettingsEvent::Pick(Source::Firmware),
                SettingsEvent::Restart,
            ]
        );
    }

    #[test]
    fn the_first_run_has_two_steps() {
        let mut v = view("first", false, Vec::new());
        v.desk.refresh(None);
        let mut h = harness(v, 800.0, 420.0);
        h.run();
        h.get_by_label("Get the firmware");
        h.get_by_label("Start the unit");
        h.get_by_label("Nothing runs yet: the unit above shows a test pattern");
        h.get_by_label("Download and start").click();
        h.run();
        // with waffle-boot there, it is only to be started
        h.state_mut().v.desk.refresh(Some("0.9.59".into()));
        h.run();
        h.get_by_label("Start").click();
        h.run();
        assert_eq!(
            h.state().events,
            vec![SettingsEvent::DownloadAndStart, SettingsEvent::Restart]
        );
        // started: the steps are gone
        assert!(h.query_by_label("Get the firmware").is_none());
        h.get_by_label("Running firmware 1.2.1 with waffle-boot 0.9.59");
    }

    /// Each value of each setting, clicked: it is the one lit, and it is in the file.
    #[test]
    fn every_value_can_be_clicked_and_is_saved() {
        let v = view("values", true, Vec::new());
        let file = v.desk.dir().unwrap().join("settings.txt");
        let mut h = harness(v, 800.0, 420.0);
        h.run();
        for (c, name, values) in [
            (
                Category::Display,
                "Large display under the unit",
                vec!["1x", "1.5x", "2x", "Off"],
            ),
            (
                Category::Display,
                "Its direction",
                vec!["Raw panel", "As drawn"],
            ),
            (
                Category::Display,
                "Audio view",
                vec!["Spectrum", "Waveform"],
            ),
            (
                Category::Display,
                "Text size of this panel",
                vec!["2x", "3x", "4x", "1x"],
            ),
            (Category::Display, "Swap red and blue", vec!["On", "Off"]),
            (Category::Display, "Invert colours", vec!["On", "Off"]),
            (Category::Audio, "Sound", vec!["Off", "On"]),
            (Category::Audio, "USB MIDI port", vec!["On", "Off"]),
            (
                Category::Advanced,
                "Run at real-time speed",
                vec!["Off", "On"],
            ),
            (Category::Advanced, "Fast start", vec!["Off", "On"]),
        ] {
            if h.state().v.desk.prefs.now().category != c {
                go(&mut h, c);
            }
            for x in values {
                let label = format!("{name}: {x}");
                h.get_by_label(&label).click();
                h.run();
                assert!(selected_of(&h, &label), "{label}");
                let (saved, bad) = Settings::load(Some(&file));
                assert_eq!((&saved, bad.len()), (h.state().v.desk.prefs.now(), 0));
            }
        }
    }

    #[test]
    fn the_midi_input_is_chosen_from_the_ports() {
        let mut h = harness(view("midi", true, Vec::new()), 800.0, 420.0);
        h.run();
        go(&mut h, Category::Audio);
        h.get_by_label("Plays the unit: Keystation 49");
        h.get_by_label("MIDI input: All inputs").click();
        h.run();
        h.get_by_label("Keystation 49").click();
        h.run();
        let want = MidiIn::Named("Keystation 49".into());
        assert_eq!(h.state().v.desk.prefs.now().midi_in, want);
        // it acts at once: nothing waits
        assert!(h.query_by_label("Restart now").is_none());
        h.get_by_label("MIDI input: Keystation 49");
    }

    /// Tab gives the page the keyboard at the category shown; text goes into the field and
    /// counts when it is left; Escape gives the keys back.
    #[test]
    fn the_page_is_worked_from_the_keyboard() {
        let mut h = harness(view("keys", true, Vec::new()), 800.0, 420.0);
        h.run();
        assert!(!h.state().keyboard);
        go(&mut h, Category::Audio);
        assert!(!h.state().keyboard, "a click leaves the keys with the unit");
        h.key_press(egui::Key::Tab);
        h.run();
        assert!(h.state().keyboard);
        assert!(h.get_by_label("Settings: Audio and MIDI").is_focused());
        // down the page to the field
        let mut n = 0;
        while !h.get_by_role(Role::SpinButton).is_focused() {
            h.key_press(egui::Key::Tab);
            h.run();
            n += 1;
            assert!(n < 12, "the delay's field is not reached");
        }
        assert_eq!(n, 6, "three categories, Sound's two values, the field");
        h.event(egui::Event::Text("120".into()));
        h.run();
        assert_eq!(h.state().v.desk.prefs.now().audio_delay_ms, 80, "typing");
        h.key_press(egui::Key::Enter);
        h.run();
        assert_eq!(h.state().v.desk.prefs.now().audio_delay_ms, 120);
        h.get_by_label("Change waiting: audio delay 120 ms");
        h.key_press(egui::Key::Tab);
        h.run();
        assert!(h.state().keyboard);
        h.key_press(egui::Key::Escape);
        h.run();
        assert!(!h.state().keyboard);
        // Space and Enter press what has the focus
        h.key_press(egui::Key::Tab);
        h.run();
        h.key_press(egui::Key::Tab);
        h.run();
        h.key_press(egui::Key::Space);
        h.run();
        assert_eq!(h.state().v.desk.prefs.now().category, Category::Keys);
    }

    #[test]
    fn which_keys_the_page_takes() {
        // (the page has the keyboard, Tab, with Ctrl)
        assert!(!takes_key(false, false, false), "the unit's");
        assert!(takes_key(false, true, false), "Tab gives the page the keys");
        assert!(takes_key(true, false, false));
        assert!(!takes_key(true, false, true), "hotkeys work anywhere");
        assert!(!takes_key(true, true, true));
    }

    #[test]
    fn what_the_command_line_set_is_said_and_not_saved() {
        let given = vec![
            Change::Sound(false),
            Change::FastStart(false),
            Change::SwapRb(true),
        ];
        let v = view("given", true, given);
        let file = v.desk.dir().unwrap().join("settings.txt");
        let mut h = harness(v, 800.0, 420.0);
        h.run();
        go(&mut h, Category::Audio);
        h.get_by_label("Nothing is played. Set on the command line for this run");
        assert!(selected_of(&h, "Sound: Off"));
        let on = h.get_by_label("Sound: On");
        assert!(on.accesskit_node().is_disabled());
        go(&mut h, Category::Advanced);
        assert!(h
            .get_by_label("Fast start: On")
            .accesskit_node()
            .is_disabled());
        // what acts at once can still be changed, and is then the user's
        go(&mut h, Category::Display);
        h.get_by_label("Swap red and blue: Off").click();
        h.run();
        assert!(selected_of(&h, "Swap red and blue: Off"));
        assert!(h.query_by_label_contains("command line").is_none());
        let (saved, _) = Settings::load(Some(&file));
        assert!(saved.sound && saved.fast_start);
    }

    /// A hotkey, its menu item and the page say and change the same thing.
    #[test]
    fn the_menus_the_hotkeys_and_the_page_agree() {
        use crate::gui::window::{Switches, Tab};
        let mut h = harness(view("agree", true, Vec::new()), 800.0, 420.0);
        h.run();
        let checked = |v: &SettingsView, id: &str| {
            let p = v.desk.prefs.now();
            let status = crate::runner::Status {
                throttled: v.real_time,
                ..Default::default()
            };
            let t = menu::tree(&menu::State {
                status: &status,
                tab: Tab::Settings,
                panel: true,
                switches: Switches {
                    zoom: p.zoom(),
                    orientation: p.orientation,
                    swap_rb: p.swap_rb,
                    invert: p.invert,
                    ..Switches::default()
                },
                audio_view: p.audio_view,
            });
            let i = t.iter().flat_map(|m| m.items()).find(|i| i.id == id);
            let i = i.unwrap_or_else(|| panic!("no item {id}"));
            (i.action, i.checked)
        };
        for (c, hk, id, on, off) in [
            (
                Category::Display,
                Hotkey::SwapRb,
                "view.swap",
                "Swap red and blue: On",
                "Swap red and blue: Off",
            ),
            (
                Category::Display,
                Hotkey::Invert,
                "view.invert",
                "Invert colours: On",
                "Invert colours: Off",
            ),
            (
                Category::Display,
                Hotkey::CycleOrientation,
                "view.raw",
                "Its direction: Raw panel",
                "Its direction: As drawn",
            ),
            (
                Category::Advanced,
                Hotkey::ToggleThrottle,
                "emu.pacing",
                "Run at real-time speed: On",
                "Run at real-time speed: Off",
            ),
        ] {
            if h.state().v.desk.prefs.now().category != c {
                go(&mut h, c);
            }
            let (action, was) = checked(&h.state().v, id);
            assert_eq!(action, menu::Action::Hotkey(hk, false), "{id}");
            assert_eq!(Some(selected_of(&h, on)), was, "{id}");
            // the hotkey (and the menu item, which is the same action)
            let s = h.state_mut();
            let c = hk.change(s.v.desk.prefs.now(), s.v.real_time).unwrap();
            s.v.desk.prefs.set(&c).unwrap();
            s.v.real_time = s.v.desk.prefs.now().real_time;
            h.run();
            let now = checked(&h.state().v, id).1;
            assert_ne!(now, was, "{id}");
            assert_eq!(Some(selected_of(&h, on)), now, "{id}");
            // and back from the page
            let back = if now == Some(true) { off } else { on };
            h.get_by_label(back).click();
            h.run();
            assert_eq!(checked(&h.state().v, id).1, was, "{id}");
        }
        // the display's size, a cycle in the hotkey and four items in the menu
        go(&mut h, Category::Display);
        let sizes = [
            ("view.zoom0", "Off"),
            ("view.zoom1", "1x"),
            ("view.zoom15", "1.5x"),
            ("view.zoom2", "2x"),
        ];
        for _ in 0..sizes.len() {
            let s = h.state_mut();
            let c = Hotkey::CycleZoom.change(s.v.desk.prefs.now(), true);
            s.v.desk.prefs.set(&c.unwrap()).unwrap();
            h.run();
            let mut lit = 0;
            for (id, x) in sizes {
                let page = selected_of(&h, &format!("Large display under the unit: {x}"));
                assert_eq!(checked(&h.state().v, id).1, Some(page), "{id}");
                lit += usize::from(page);
            }
            assert_eq!(lit, 1);
        }
        assert_eq!(h.state().v.desk.prefs.now().zoom(), DisplayZoom::Off);
    }

    #[test]
    fn a_long_path_keeps_its_end() {
        let mut h = Harness::builder()
            .with_context_setup(|ctx| {
                ctx.set_fonts(crate::gui::fonts());
                crate::gui::style(ctx, 1);
            })
            .build_ui(|ui| {
                let font = values(11.0);
                let p = "/one/two folders/three/four/five/opxy_flash.bin";
                assert_eq!(short_start(ui, p, &font, 1000.0), p);
                let t = short_start(ui, p, &font, 170.0);
                assert!(
                    t.starts_with("…/") && t.ends_with("/opxy_flash.bin") && t.len() < p.len(),
                    "{t}"
                );
                let t = short_start(ui, p, &font, 50.0);
                assert!(t.starts_with('…') && t.ends_with(".bin"), "{t}");
                assert_eq!(short_start(ui, p, &font, 1.0), "…");
            });
        h.run();
    }
}
