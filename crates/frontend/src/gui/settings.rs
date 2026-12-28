//! The Settings window's pages (`docs/frontend.md`, "Settings"): their names at the left (in a
//! narrow window, across the top), one row per setting with its name, a line on what it is or
//! means and its control at the right (in a narrow window, under it), and at the foot what waits
//! for a restart, when something does. The state is [`crate::bootsrc::Desk`]'s; the pages draw it
//! ([`SettingsView`]) and say what a click asks for ([`SettingsEvent`]). A change counts at once.
//! The window itself is [`super::settings_window`]'s; the rows are the set-up pages' too
//! ([`super::setup`]).

use std::path::{Path, PathBuf};

use eframe::egui::{
    self, pos2, vec2, Align, Color32, CornerRadius, FontId, Layout, Rect, RichText, Sense, Stroke,
    Ui, UiBuilder, Vec2,
};
use images::Model;

use super::controls::{ring, segmented, Look, Push};
use super::panel::Metric;
use super::update::NoticeView;
use super::{rgb, semibold, values, RADIUS};
use crate::bootsrc::{Bar, Desk, Device, Download, Line, Mode, Source, Start};
use crate::settings::{
    AudioView, Category, Change, Key, MidiIn, MAX_AUDIO_DELAY_MS, MAX_TEXT_SIZE,
};
use crate::setup::Import;
use crate::theme::Theme;
use crate::ui::{palette as pal, DisplayZoom};
use crate::update::{Notice, Report};
use crate::view::Orientation;

/// A folder the Folders page shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Folder {
    Screenshots,
    Videos,
    Saves,
    /// The per-user folder.
    Own,
}

/// What the pages show.
#[derive(Clone, Debug)]
pub struct SettingsView {
    pub desk: Desk,
    pub download: Download,
    pub import: Import,
    /// The emulator's own pacing (the menu's and Ctrl+T's).
    pub real_time: bool,
    /// The key legend on the device (Ctrl+H).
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
    /// The device the window shows.
    pub model: Model,
    pub screenshots: PathBuf,
    pub videos: PathBuf,
    pub saves: PathBuf,
    /// The home folder, written `~`.
    pub home: Option<PathBuf>,
    /// The command-line runner beside the window's program.
    pub cli: Option<PathBuf>,
    /// The program's version, the check for a newer one, and the one it found.
    pub version: String,
    pub update: Report,
    pub notice: Notice,
}

impl SettingsView {
    /// A view of `desk` with nothing else known (tests, the `ui_shot` example).
    pub fn new(desk: Desk) -> SettingsView {
        SettingsView {
            model: desk.model(),
            desk,
            download: Download::Idle,
            import: Import::Idle,
            real_time: true,
            legend: false,
            key_map: None,
            key_map_given: false,
            midi_ports: None,
            midi_open: None,
            virtual_midi: cfg!(unix),
            screenshots: crate::capture::pictures_dir(None),
            videos: crate::capture::movies_dir(None),
            saves: PathBuf::from("saves"),
            home: None,
            cli: None,
            version: host::version_line("emu-xy"),
            update: Report::None,
            notice: Notice::None,
        }
    }
}

/// What a click on a page asks for.
#[derive(Clone, Debug, PartialEq)]
pub enum SettingsEvent {
    /// A setting's new value.
    Set(Change),
    /// Start this device with that.
    Pick(Model, Source),
    /// Its file dialog (the bootloader file, the flash dump).
    ChooseFile(Model, Source),
    /// waffle-boot's download, or a look for a newer one.
    Download,
    /// The same, and then start the device.
    DownloadAndStart,
    /// The firmware folder's dialog.
    ImportFirmware,
    Undo,
    /// Start the emulator (again) on what the pages say.
    Restart,
    OpenFolder(Folder),
    /// A folder's dialog.
    ChooseFolder(Folder),
    /// The Keys tab.
    EditKeys,
    /// The key legend on the device, on or off.
    Legend,
    /// Ask for the latest release now.
    CheckForUpdate,
    /// What the newer release found asks for.
    Update(super::update::UpdateEvent),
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

/// The width below which the pages' names go across the top, and theirs beside a page; the
/// least width beside a control its text may have before the control goes under it (points at UI
/// scale 1).
const NARROW_W: f32 = 560.0;
const NAV_W: f32 = 176.0;
const TEXT_MIN_W: f32 = 170.0;

/// Draw them in all of `ui`.
pub fn show(ui: &mut Ui, v: &SettingsView, keys: &Shortcuts, out: &mut Vec<SettingsEvent>) {
    let s = Metric::of(ui).s;
    let all = ui.available_rect_before_wrap();
    let category = v.desk.prefs.now().category;
    let line = Stroke::new(1.0, rgb(pal::LINE));
    ui.painter()
        .rect_filled(all, CornerRadius::ZERO, rgb(pal::PANEL_BG));
    let mut child = |r: Rect, salt: &str| {
        let mut u = ui.new_child(UiBuilder::new().max_rect(r).id_salt(salt));
        u.set_clip_rect(r.intersect(ui.clip_rect()));
        u
    };
    let page = if all.width() >= NARROW_W * s {
        let (nav, page) = all.split_left_right_at_x(all.left() + NAV_W * s);
        let mut u = child(nav, "pages");
        u.painter()
            .rect_filled(nav, CornerRadius::ZERO, rgb(pal::BAR));
        u.painter().vline(nav.right() - 0.5, nav.y_range(), line);
        let inner = nav.shrink2(vec2(10.0, 12.0) * s);
        let mut u = u.new_child(UiBuilder::new().max_rect(inner));
        for c in Category::ALL {
            page_button(&mut u, c, category, Some(inner.width()), out);
        }
        page
    } else {
        let inner = all.shrink2(vec2(10.0, 8.0) * s);
        let mut u = child(inner, "pages");
        u.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(2.0, 2.0) * s;
            for c in Category::ALL {
                page_button(ui, c, category, None, out);
            }
        });
        let y = (u.min_rect().bottom() + 8.0 * s).min(all.bottom());
        u.set_clip_rect(all);
        u.painter().hline(all.x_range(), y, line);
        all.with_min_y(y)
    };
    let bar = v.desk.bar(None);
    // its height is the last pass's
    let id = egui::Id::unique("settings bar height");
    let bar_h = if bar.waiting {
        let had = child(page, "had").data(|d| d.get_temp::<f32>(id));
        had.unwrap_or(44.0 * s).min(page.height() * 0.6)
    } else {
        0.0
    };
    let (page, foot) = page.split_top_bottom_at_y(page.bottom() - bar_h);
    let mut u = child(page, "page");
    egui::ScrollArea::vertical()
        .id_salt(("settings page", category))
        .auto_shrink([false, false])
        .show(&mut u, |ui| {
            let r = ui.available_rect_before_wrap();
            let inner = Rect::from_min_max(
                r.min + vec2(22.0, 16.0) * s,
                pos2(r.right() - 22.0 * s, f32::INFINITY),
            );
            let mut u = ui.new_child(UiBuilder::new().max_rect(inner));
            start_rows(&u);
            match category {
                Category::Setup => devices(&mut u, v, out),
                Category::Display => display(&mut u, v, out),
                Category::Audio => audio(&mut u, v, out),
                Category::Keys => key_page(&mut u, v, keys, out),
                Category::Folders => folders(&mut u, v, out),
                Category::Advanced => advanced(&mut u, v, out),
            }
            let bottom = u.min_rect().bottom() + 16.0 * s;
            ui.advance_cursor_after_rect(Rect::from_min_max(r.min, pos2(r.right(), bottom)));
        });
    if bar.waiting {
        let mut u = child(foot, "bar");
        let used = waiting(&mut u, &bar, out);
        if (used - bar_h).abs() > 0.5 && used < page.height() * 0.6 {
            ui.data_mut(|d| d.insert_temp(id, used));
            ui.ctx().request_discard("the settings bar's height");
            ui.ctx().request_repaint();
        }
    }
    ui.advance_cursor_after_rect(all);
}

/// A page's name: `w` wide in the column at the left, else as wide as it is.
fn page_button(
    ui: &mut Ui,
    c: Category,
    now: Category,
    w: Option<f32>,
    out: &mut Vec<SettingsEvent>,
) {
    let m = Metric::of(ui);
    let on = c == now;
    let font = if on {
        semibold(m.px)
    } else {
        FontId::proportional(m.px)
    };
    let g = ui
        .painter()
        .layout_no_wrap(c.title().into(), font, rgb(pal::TEXT));
    let pad = 10.0 * m.s;
    let size = vec2(w.unwrap_or(g.size().x + 2.0 * pad), 30.0 * m.s);
    let (r, resp) = ui.allocate_exact_size(size, Sense::click());
    resp.widget_info(|| {
        let l = format!("Settings: {}", c.title());
        egui::WidgetInfo::selected(egui::Role::Button, true, on, l)
    });
    let p = ui.painter();
    if on || resp.hovered() {
        p.rect_filled(r, CornerRadius::same(RADIUS), rgb(pal::PRESS));
    }
    let at = pos2(r.left() + pad, r.center().y - g.size().y / 2.0);
    p.galley(at, g, rgb(pal::TEXT));
    ring(ui, &resp);
    if resp.clicked() && !on {
        out.push(SettingsEvent::Set(Change::Category(c)));
    }
}

/// A push button; `label`: its name for a screen reader (several say "Open").
pub(super) fn button(ui: &mut Ui, text: &str, label: &str, on: bool) -> bool {
    ui.add(Push::new(text).named(label).enabled(on)).clicked()
}

/// One value of a few, side by side, the one in use lit. The one clicked, if it is another.
fn choice<T: PartialEq + Clone>(
    ui: &mut Ui,
    name: &str,
    options: &[(T, &str)],
    now: &T,
    on: bool,
) -> Option<T> {
    segmented(ui, name, options, Some(now), on).filter(|v| v != now)
}

fn on_off(ui: &mut Ui, name: &str, now: bool, on: bool) -> Option<bool> {
    choice(ui, name, &[(false, "Off"), (true, "On")], &now, on)
}

/// Whether a row has another one over it: then there is a line between them.
fn over_id() -> egui::Id {
    egui::Id::unique("a settings row over this one")
}

/// The next row is the first of its group.
pub(super) fn start_rows(ui: &Ui) {
    ui.data_mut(|d| d.insert_temp(over_id(), false));
}

/// What a row has before its text: how large it is, and what draws it.
pub(super) type Lead<'a> = (Vec2, &'a dyn Fn(&Ui, Rect));

/// A row: `text` at the left (after `lead`) and `control` at the right, or under the text where
/// the row is narrow.
pub(super) fn row(
    ui: &mut Ui,
    id: &str,
    lead: Option<Lead>,
    text: impl FnOnce(&mut Ui),
    control: impl FnOnce(&mut Ui),
) {
    let s = Metric::of(ui).s;
    let (pad, gap) = (8.0 * s, 16.0 * s);
    let room = ui.available_rect_before_wrap();
    let (left, w) = (room.left(), room.width());
    if ui.data_mut(|d| std::mem::replace(d.get_temp_mut_or(over_id(), false), true)) {
        let line = Stroke::new(1.0, rgb(pal::LINE));
        ui.painter().hline(room.x_range(), room.top(), line);
    }
    let top = room.top() + pad;
    let least = ui.spacing().interact_size.y;
    let indent = lead.as_ref().map_or(0.0, |(l, _)| l.x + 12.0 * s);
    let lead_h = lead.as_ref().map_or(0.0, |(l, _)| l.y);
    // the control's width is its own, and the text's height, as the last pass measured them
    let key = ui.scope_id().with(("row", id));
    let known = ui.data(|d| d.get_temp::<Vec2>(key));
    let (cw, had) = known.map_or((80.0 * s, 0.0), |k| (k.x, k.y));
    let beside = cw < 1.0 || w - indent - cw - gap >= TEXT_MIN_W * s;
    let tw = w - indent - if beside && cw >= 1.0 { cw + gap } else { 0.0 };
    let at = |x: f32, y: f32, w: f32, h: f32| Rect::from_min_size(pos2(x, y), vec2(w.max(1.0), h));
    let h = had.max(lead_h).max(if beside { least } else { 0.0 });
    let mut t = ui.new_child(
        UiBuilder::new()
            .id_salt((id, "text"))
            .max_rect(at(
                left + indent,
                top + ((h - had) / 2.0).max(0.0),
                tw,
                f32::INFINITY,
            ))
            .layout(Layout::top_down(Align::Min)),
    );
    t.spacing_mut().item_spacing.y = 1.0 * s;
    text(&mut t);
    let th = t.min_rect().height();
    if let Some((size, draw)) = lead {
        draw(
            ui,
            Rect::from_min_size(pos2(left, top + (h - size.y).max(0.0) / 2.0), size),
        );
    }
    let rect = if beside {
        at(left + w - cw, top, cw, h)
    } else {
        at(left + indent, top + h + 4.0 * s, w - indent, least)
    };
    let mut c = ui.new_child(
        UiBuilder::new()
            .id_salt((id, "control"))
            .max_rect(rect)
            .layout(Layout::left_to_right(Align::Center).with_main_wrap(!beside)),
    );
    if beside {
        c.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
    }
    control(&mut c);
    let used = c.min_rect();
    // under the text it may have wrapped: how wide it is on one line is what was known
    let now = vec2(
        if beside || known.is_none() {
            used.width()
        } else {
            cw
        },
        th,
    );
    if known.is_none_or(|k| (k - now).abs().max_elem() > 0.5) {
        ui.data_mut(|d| d.insert_temp(key, now));
        ui.ctx().request_discard("a settings row's parts");
        ui.ctx().request_repaint();
    }
    let bottom = if beside || used.width() < 1.0 {
        top + h
    } else {
        used.bottom()
    };
    ui.advance_cursor_after_rect(Rect::from_min_max(
        room.left_top(),
        pos2(room.right(), bottom + pad),
    ));
}

/// A row's name and the line under it.
pub(super) fn words(ui: &mut Ui, name: &str, line: &Line) {
    ui.add(
        egui::Label::new(RichText::new(name).color(rgb(pal::TEXT)))
            .wrap()
            .selectable(false),
    );
    small(ui, line);
}

/// The line under a row's name (red for a problem).
fn small(ui: &mut Ui, line: &Line) {
    if line.text.is_empty() {
        return;
    }
    let c = if line.bad { pal::RED } else { pal::DIM };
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
pub(super) fn path_line(ui: &mut Ui, p: &Path, home: Option<&Path>) {
    let font = egui::TextStyle::Small.resolve(ui.style());
    let shown = crate::settings::short_path(p, home);
    let t = short_start(ui, &shown, &font, ui.available_width());
    ui.add(
        egui::Label::new(RichText::new(t).font(font).color(rgb(pal::DIM)))
            .extend()
            .selectable(false),
    )
    .on_hover_text(p.display().to_string());
}

/// A heading over rows, not the page's first.
fn heading(ui: &mut Ui, t: &str) {
    let m = Metric::of(ui);
    if ui.min_rect().height() > 1.0 {
        ui.add_space(20.0 * m.s);
    }
    ui.label(RichText::new(t).font(semibold(m.px)).color(rgb(pal::TEXT)));
    start_rows(ui);
}

/// "Set on the command line for this run", after `line`, where the command line set one of
/// `keys`.
fn given(v: &SettingsView, keys: &[Key], line: &str) -> Line {
    if !keys.iter().any(|k| v.desk.prefs.given(*k)) {
        return Line::ok(line);
    }
    let here = "Set on the command line for this run";
    Line::ok(match line {
        "" => here.into(),
        _ => format!("{line}. {here}"),
    })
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

/// The devices, each with its firmware and what it starts with.
fn devices(ui: &mut Ui, v: &SettingsView, out: &mut Vec<SettingsEvent>) {
    let s = Metric::of(ui).s;
    for d in v.desk.devices() {
        device(ui, v, &d, out);
    }
    ui.add_space(8.0 * s);
    let (t, bad) = match (&v.import, &v.desk.mode) {
        (Import::Idle | Import::Done(Ok(_)) | Import::Shown(Ok(_)), Mode::Board(b)) => (
            format!(
                "This window runs the board file {}, set on the command line",
                b.display()
            ),
            false,
        ),
        (Import::Idle | Import::Done(Ok(_)) | Import::Shown(Ok(_)), _) => (
            "Choose any firmware folder: emu-xy works out which device it is for.".into(),
            false,
        ),
        (i, _) => {
            let l = v.desk.firmware_line(i);
            (l.text, l.bad)
        }
    };
    let c = if bad { pal::RED } else { pal::DIM };
    ui.add(egui::Label::new(RichText::new(t).color(rgb(c))).wrap());
}

fn device(ui: &mut Ui, v: &SettingsView, d: &Device, out: &mut Vec<SettingsEvent>) {
    let m = Metric::of(ui);
    let s = m.s;
    let name = d.model.title();
    let finish = v.desk.prefs.now().tx6_finish;
    let picture = |ui: &Ui, r: Rect| {
        ui.painter()
            .rect_filled(r, CornerRadius::same(5), rgb(pal::STAGE));
        let fade = if d.runs_here { 1.0 } else { 0.45 };
        super::thumbs::paint(ui, r.shrink2(vec2(5.0, 3.0) * s), d.model, finish, fade);
    };
    let busy = matches!(v.import, Import::Busy(..));
    // what is wrong with the current one's is said, the others' when they are chosen
    let line = match &d.firmware {
        _ if !d.runs_here => Line::ok("Not in this build of emu-xy"),
        Some(f) => Line::ok(format!("Firmware {f}")),
        None if d.current && v.desk.firmware().is_some() => v.desk.firmware_line(&Import::Idle),
        None => Line::ok("No firmware yet"),
    };
    row(
        ui,
        name,
        Some((vec2(92.0, 50.0) * s, &picture)),
        |ui| {
            let t = RichText::new(name)
                .font(semibold(m.px))
                .color(rgb(pal::TEXT));
            ui.add(egui::Label::new(t).selectable(false));
            small(ui, &line);
        },
        |ui| {
            if !d.runs_here {
                return;
            }
            let board = matches!(v.desk.mode, Mode::Board(_)) && d.current;
            if d.firmware.is_none() && !board {
                let b = Push::new("Choose folder…").look(Look::Main).enabled(!busy);
                let label = format!("Choose the {name}'s firmware folder…");
                if ui.add(b.named(&label)).clicked() {
                    out.push(SettingsEvent::ImportFirmware);
                }
                return;
            }
            starts_with(ui, d.model, &v.desk.starts(d.model), out);
            if !board
                && button(
                    ui,
                    "Replace…",
                    &format!("Replace the {name}'s firmware…"),
                    !busy,
                )
            {
                out.push(SettingsEvent::ImportFirmware);
            }
        },
    );
}

/// The list of what a device can start with.
fn starts_with(ui: &mut Ui, model: Model, starts: &[Start], out: &mut Vec<SettingsEvent>) {
    let Some(now) = starts.iter().find(|x| x.now) else {
        return;
    };
    let s = Metric::of(ui).s;
    ui.label(RichText::new("Starts with").color(rgb(pal::DIM)));
    let r = egui::ComboBox::from_id_salt(("starts with", model.title()))
        .selected_text(&now.text)
        .icon(super::controls::list_arrow)
        .width(166.0 * s)
        .truncate()
        .show_ui(ui, |ui| {
            for x in starts {
                let r = ui.add_enabled(x.enabled, egui::Button::selectable(x.now, &x.text));
                ring(ui, &r);
                let r = if x.enabled {
                    r
                } else {
                    r.on_disabled_hover_text("This firmware has no bootloader.ldr")
                };
                if r.clicked() && !x.now {
                    out.push(if x.ask {
                        SettingsEvent::ChooseFile(model, x.source)
                    } else {
                        SettingsEvent::Pick(model, x.source)
                    });
                }
            }
        })
        .response;
    let t = format!("The {} starts with {}", model.title(), now.text);
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::ComboBox, true, &t));
    ring(ui, &r);
}

fn display(ui: &mut Ui, v: &SettingsView, out: &mut Vec<SettingsEvent>) {
    let p = v.desk.prefs.now();
    few(
        ui,
        v,
        Few {
            name: "Theme",
            key: Key::Theme,
            line: "System follows the computer's setting",
            options: &[
                (Theme::System, "System"),
                (Theme::Light, "Light"),
                (Theme::Dark, "Dark"),
            ],
            now: p.theme,
            set: Change::Theme,
        },
        out,
    );
    few(
        ui,
        v,
        Few {
            name: "Large display under the device",
            key: Key::DisplayUnder,
            line: "The device's screen again, enlarged (Ctrl+Z)",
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
            line: "Seen when the large display is on (Ctrl+O)",
            options: &[
                (Orientation::Landscape, "As drawn"),
                (Orientation::Panel, "Raw panel"),
            ],
            now: p.orientation,
            set: Change::Direction,
        },
        out,
    );
    few(
        ui,
        v,
        Few {
            name: "Audio view",
            key: Key::AudioView,
            line: "What Monitors draws under the level bars",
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
            name: "Text size",
            key: Key::TextSize,
            line: "",
            options: &[(1, "1x"), (2, "2x"), (3, "3x"), (MAX_TEXT_SIZE, "4x")],
            now: p.text_size,
            set: Change::TextSize,
        },
        out,
    );
    switches(
        ui,
        v,
        &[
            (
                "Swap red and blue",
                Key::SwapRb,
                "For checking panel code (Ctrl+B)",
                p.swap_rb,
                Change::SwapRb,
            ),
            (
                "Invert colors",
                Key::Invert,
                "For checking panel code (Ctrl+I)",
                p.invert,
                Change::Invert,
            ),
        ],
        out,
    );
    heading(ui, "In the bar while the panel is hidden");
    switches(
        ui,
        v,
        &[
            (
                "Processor load",
                Key::BarLoad,
                "Not for a TX-6",
                p.bar_load,
                Change::BarLoad,
            ),
            (
                "Speed",
                Key::BarSpeed,
                "When off, it is beside Pause",
                p.bar_speed,
                Change::BarSpeed,
            ),
            (
                "Audio level",
                Key::BarAudio,
                "Left and right",
                p.bar_audio,
                Change::BarAudio,
            ),
        ],
        out,
    );
}

/// A setting that is on or off: its name, its line, its value and what sets it.
type Switch = (&'static str, Key, &'static str, bool, fn(bool) -> Change);

fn switches(ui: &mut Ui, v: &SettingsView, all: &[Switch], out: &mut Vec<SettingsEvent>) {
    for &(name, key, line, now, set) in all {
        let options = &[(false, "Off"), (true, "On")];
        few(
            ui,
            v,
            Few {
                name,
                key,
                line,
                options,
                now,
                set,
            },
            out,
        );
    }
}

/// The MIDI input row's line: what is open.
fn midi_line(v: &SettingsView) -> String {
    let want = &v.desk.prefs.now().midi_in;
    match (want, &v.midi_open) {
        (MidiIn::Off, _) => "No MIDI input is opened".into(),
        (_, None) => "Opening the ports".into(),
        (MidiIn::Named(n), Some(o)) if o.is_empty() => format!("{n} is not connected"),
        (_, Some(o)) if o.is_empty() => "No MIDI input is connected".into(),
        (_, Some(o)) => format!("Plays the device: {}", o.join(", ")),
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
    let name = "USB MIDI port for a DAW";
    row(
        ui,
        name,
        None,
        |ui| words(ui, name, &given(v, &[Key::UsbMidi], line)),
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
        .icon(super::controls::list_arrow)
        .width(170.0 * Metric::of(ui).s)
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
                path_line(ui, p, v.home.as_deref());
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
            let l = "Which computer key plays which key, on the device (Ctrl+H)";
            words(ui, "Key legend", &Line::ok(l));
        },
        |ui| {
            if on_off(ui, "Key legend", v.legend, true).is_some() {
                out.push(SettingsEvent::Legend);
            }
        },
    );
    heading(ui, "Shortcuts");
    let m = Metric::of(ui);
    let s = m.s;
    ui.add_space(2.0 * s);
    let (w, gap) = (ui.available_width(), 36.0 * s);
    let n = (((w + gap) / (230.0 * s + gap)).floor() as usize).clamp(1, 3);
    // each menu's list into the shortest column so far
    let mut columns: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut lens = vec![0; n];
    for (i, (_, items)) in keys.iter().enumerate().filter(|k| !k.1 .1.is_empty()) {
        let c = (0..n).min_by_key(|c| lens[*c]).unwrap_or(0);
        columns[c].push(i);
        lens[c] += items.len() + 2;
    }
    let from = ui.available_rect_before_wrap().min;
    let cw = (w - gap * (n - 1) as f32) / n as f32;
    let h = m.row + 6.0 * s;
    let mut bottom = from.y;
    for (c, groups) in columns.iter().enumerate() {
        let r = Rect::from_min_size(
            from + vec2(c as f32 * (cw + gap), 0.0),
            vec2(cw, f32::INFINITY),
        );
        let mut u = ui.new_child(UiBuilder::new().max_rect(r).id_salt(("shortcuts", c)));
        u.spacing_mut().item_spacing.y = 0.0;
        for (title, items) in groups.iter().map(|g| &keys[*g]) {
            let line = |ui: &mut Ui, t: &str, k: &str, c: u32| {
                let (r, resp) = ui.allocate_exact_size(vec2(cw, h), Sense::hover());
                let l = [t, k].join(" ");
                resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, l.trim()));
                let p = ui.painter();
                let g = p.layout_no_wrap(k.into(), values(m.px), rgb(pal::DIM));
                let y = r.center().y - g.size().y / 2.0;
                let room = r.width() - g.size().x - 10.0 * s;
                p.galley(pos2(r.right() - g.size().x, y), g, rgb(pal::DIM));
                let mut job = egui::text::LayoutJob::simple_singleline(
                    t.into(),
                    FontId::proportional(m.px),
                    rgb(c),
                );
                job.wrap = egui::text::TextWrapping::truncate_at_width(room);
                let g = p.layout_job(job);
                p.galley(pos2(r.left(), y), g, rgb(c));
            };
            line(&mut u, title, "", pal::DIM);
            for (what, key) in items {
                line(&mut u, what, key, pal::TEXT);
            }
            u.add_space(8.0 * s);
        }
        bottom = bottom.max(u.min_rect().bottom());
    }
    ui.advance_cursor_after_rect(Rect::from_min_max(from, pos2(from.x + w, bottom)));
}

fn folders(ui: &mut Ui, v: &SettingsView, out: &mut Vec<SettingsEvent>) {
    let p = v.desk.prefs.now();
    let own = v.desk.dir();
    for (f, name, line, path, set) in [
        (
            Folder::Screenshots,
            "Screenshots",
            given(v, &[Key::Screenshots], ""),
            Some(v.screenshots.as_path()),
            Some((Change::Screenshots(None), p.screenshots_dir.is_some())),
        ),
        (
            Folder::Videos,
            "Videos",
            given(v, &[Key::Videos], ""),
            Some(v.videos.as_path()),
            Some((Change::Videos(None), p.videos_dir.is_some())),
        ),
        (
            Folder::Saves,
            "Saves",
            Line::ok("Snapshots and input recordings"),
            Some(v.saves.as_path()),
            None,
        ),
        (
            Folder::Own,
            "emu-xy's own folder",
            match own {
                Some(_) => Line::ok("Settings, firmware, caches and saves"),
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
                    path_line(ui, p, v.home.as_deref());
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
                Some(_) => "emu-xy, the runner without a window",
                None => "emu-xy, the runner without a window, is not beside this program",
            };
            words(ui, "Command-line tool", &Line::ok(l));
            if let Some(p) = &v.cli {
                path_line(ui, p, v.home.as_deref());
            }
        },
        |ui| {
            if let Some(p) = &v.cli {
                copy_button(ui, "Command-line tool", p);
            }
        },
    );
    heading(ui, "Updates");
    few(
        ui,
        v,
        Few {
            name: "Check for updates",
            key: Key::UpdateCheck,
            line: "Asks GitHub once a day. Nothing about you or your files is sent",
            options: &[(false, "Off"), (true, "On")],
            now: prefs.now().update_check,
            set: Change::UpdateCheck,
        },
        out,
    );
    if v.notice == Notice::None {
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
    } else {
        found(ui, v, out);
    }
    let sources = v.desk.sources(&v.download);
    if let Some(r) = sources.iter().find(|r| r.source == Source::WaffleBoot) {
        row(
            ui,
            "waffle-boot",
            None,
            |ui| {
                words(ui, "waffle-boot", &r.line);
            },
            |ui| {
                let Some((t, on)) = r.button else { return };
                let label = format!("waffle-boot: {t}");
                if button(ui, t, &label, on) {
                    out.push(SettingsEvent::Download);
                }
            },
        );
    }
}

/// The newer release that was found, and what can be done with it, one after the other.
fn found(ui: &mut Ui, v: &SettingsView, out: &mut Vec<SettingsEvent>) {
    let m = Metric::of(ui);
    let view = NoticeView {
        notice: v.notice.clone(),
        home: v.home.clone(),
    };
    row(
        ui,
        "newer version",
        None,
        |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(12.0, 6.0) * m.s;
                let t = RichText::new(super::update::title(&view.notice))
                    .font(semibold(m.px))
                    .color(rgb(pal::TEXT));
                ui.label(t);
                let mut ev = Vec::new();
                super::update::show(ui, &view, &mut ev);
                out.extend(ev.into_iter().map(SettingsEvent::Update));
            });
        },
        |_| {},
    );
}

/// What waits for a restart, with the buttons for it; how high it is.
fn waiting(ui: &mut Ui, b: &Bar, out: &mut Vec<SettingsEvent>) -> f32 {
    let s = Metric::of(ui).s;
    let all = ui.max_rect();
    let p = ui.painter();
    p.rect_filled(all, CornerRadius::ZERO, rgb(pal::BAR));
    let line = Stroke::new(1.0, rgb(pal::LINE));
    p.hline(all.x_range(), all.top() + 0.5, line);
    let inner = all.shrink2(vec2(22.0 * s, 0.0));
    let mut u = ui.new_child(UiBuilder::new().max_rect(inner));
    start_rows(&u);
    row(
        &mut u,
        "waiting",
        None,
        |ui| {
            let c = if b.line.bad && !b.fetch {
                pal::RED
            } else {
                pal::TEXT
            };
            ui.add(egui::Label::new(RichText::new(&b.line.text).color(rgb(c))).wrap());
        },
        |ui| {
            if b.undo && button(ui, "Undo", "Undo", true) {
                out.push(SettingsEvent::Undo);
            }
            if b.restart && ui.add(Push::new("Restart now").look(Look::Main)).clicked() {
                out.push(SettingsEvent::Restart);
            }
            if b.fetch {
                let t = "Download and restart";
                if ui.add(Push::new(t).look(Look::Main)).clicked() {
                    out.push(SettingsEvent::DownloadAndStart);
                }
            }
        },
    );
    u.min_rect().height()
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::gui::menu;
    use crate::settings::{Prefs, Settings};
    use crate::setup::{self, Setup};
    use crate::ui::Hotkey;
    use eframe::egui::Role;
    use egui_kittest::kittest::{NodeT, Queryable};
    use egui_kittest::Harness;

    pub struct State {
        pub v: SettingsView,
        /// The set-up page and not the settings; no device was chosen.
        pub setup: Option<bool>,
        pub events: Vec<SettingsEvent>,
        used: f32,
    }

    /// The pages as the window has them: a change is made at once, and the next frame shows it.
    pub fn harness(v: SettingsView, width: f32, height: f32) -> Harness<'static, State> {
        Harness::builder()
            .with_size(egui::vec2(width, height))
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
                    let r = egui::Rect::from_min_size(egui::Pos2::ZERO, vec2(width, height));
                    let mut u = ui.new_child(UiBuilder::new().max_rect(r));
                    match s.setup {
                        Some(first) => crate::gui::setup::show(&mut u, &s.v, first, &mut ev),
                        None => show(&mut u, &s.v, &keys, &mut ev),
                    }
                    s.used = u.min_rect().width();
                    for e in ev {
                        let d = &mut s.v.desk;
                        match &e {
                            SettingsEvent::Set(c) => {
                                d.prefs.set(c).unwrap();
                                s.v.real_time = d.prefs.now().real_time;
                            }
                            SettingsEvent::Pick(m, x) => {
                                d.pick_for(*m, *x).1.unwrap();
                            }
                            SettingsEvent::Undo => d.undo().unwrap(),
                            SettingsEvent::Restart => d.started(),
                            SettingsEvent::Legend => s.v.legend = !s.v.legend,
                            _ => {}
                        }
                        s.events.push(e);
                    }
                },
                State {
                    v,
                    setup: None,
                    events: Vec::new(),
                    used: 0.0,
                },
            )
    }

    pub fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("emu-xy-page-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Pages over an OP-XY firmware with its own bootloader and a downloaded waffle-boot;
    /// `runs`: the device runs with waffle-boot, else nothing was started.
    pub fn view(name: &str, runs: bool, given: Vec<Change>) -> SettingsView {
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
            midi_ports: Some(vec!["Keystation 49".into()]),
            midi_open: Some(vec!["Keystation 49".into()]),
            cli: Some("/a/long/way/down/to/the/folder/of/the/program/emu-xy".into()),
            ..SettingsView::new(desk)
        }
    }

    fn go(h: &mut Harness<State>, c: Category) {
        if h.state().v.desk.prefs.now().category != c {
            h.get_by_label(&format!("Settings: {}", c.title())).click();
            h.run();
        }
        assert_eq!(h.state().v.desk.prefs.now().category, c);
    }

    /// Whether the button named `label` is the one lit.
    fn selected_of(h: &Harness<State>, label: &str) -> bool {
        let n = h.get_by_role_and_label(Role::Button, label);
        let t = n.accesskit_node().toggled();
        t == Some(egui::accesskit::Toggled::True)
    }

    /// Choose `item` in the list of what `device` starts with, which now shows `now`.
    fn start_with(h: &mut Harness<State>, device: &str, now: &str, item: &str) {
        h.get_by_label(&format!("The {device} starts with {now}"))
            .click();
        h.run();
        h.get_by_role_and_label(Role::Button, item).click();
        h.run();
    }

    /// Nothing is past the width, and no control is over another. How many controls there are.
    pub fn check_places(h: &Harness<State>, width: f32, what: &str) -> usize {
        let used = h.state().used;
        assert!(used <= width + 0.5, "{what} at {width}: {used} points");
        let mut seen: Vec<(String, egui::Rect)> = Vec::new();
        for n in h.root().children_recursive() {
            let role = n.accesskit_node().role();
            if !matches!(role, Role::Button | Role::ComboBox | Role::SpinButton) {
                continue;
            }
            let l = n.accesskit_node().label().unwrap_or_default();
            let r = n.rect();
            assert!(
                r.left() >= 0.0 && r.right() <= width + 1.0,
                "{what} at {width}: {l} at {r:?}"
            );
            for (other, o) in &seen {
                let i = r.intersect(*o);
                assert!(
                    i.width() < 1.0 || i.height() < 1.0,
                    "{what} at {width}: {l} is over {other}"
                );
            }
            seen.push((l, r));
        }
        seen.len()
    }

    /// Every page, with something waiting and before anything runs, from a very narrow window to
    /// a wide one. It is as high as its pages: what is scrolled out of sight is under the bar.
    #[test]
    fn every_page_fits_every_width() {
        for runs in [true, false] {
            for width in [300.0f32, 380.0, 520.0, 800.0, 1184.0] {
                let mut v = view(&format!("fit-{runs}-{width}"), runs, Vec::new());
                let far = v.desk.dir().unwrap().join("a/long/way/down/opxy_flash.bin");
                v.desk.chose_file(Source::FlashDump, far).unwrap();
                v.desk.prefs.set(&Change::AudioDelay(120)).unwrap();
                let mut h = harness(v, width, 1400.0);
                h.run();
                for c in Category::ALL {
                    go(&mut h, c);
                    let n = check_places(&h, width, c.title());
                    assert!(n > 6, "{c:?}: {n} controls");
                }
            }
        }
    }

    #[test]
    fn the_update_check_is_turned_off_and_asked_for_and_says_what_it_found() {
        use crate::update::{Found, Version};
        let mut h = harness(view("updates", true, Vec::new()), 800.0, 900.0);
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
            (Report::Failed("why".into()), "The check failed: why"),
        ] {
            h.state_mut().v.update = r;
            h.run();
            h.get_by_label(says);
        }
        // one that was found is downloaded here, its button beside what it is
        h.state_mut().v.notice = Notice::Found(Found::sample(Version(9, 0, 1)));
        h.run();
        let title = h.get_by_label("emu-xy 9.0.1 is available").rect();
        let get = h.get_by_label("Download emu-xy 9.0.1");
        assert!(get.rect().left() - title.right() < 20.0);
        assert!((get.rect().center().y - title.center().y).abs() < 4.0);
        get.click();
        h.run();
        let want = SettingsEvent::Update(crate::gui::update::UpdateEvent::Download);
        assert_eq!(h.state().events.last(), Some(&want));
        h.get_by_label("Check for updates: Off").click();
        h.run();
        assert!(!h.state().v.desk.prefs.now().update_check);
    }

    #[test]
    fn what_a_device_starts_with_is_picked_undone_and_started() {
        use Model::OpXy;
        let mut h = harness(view("pick", true, Vec::new()), 800.0, 570.0);
        h.run();
        h.get_by_label("Firmware 1.2.1");
        assert!(h.query_by_label("Restart now").is_none());
        assert!(h.query_by_label("Undo").is_none());
        let (wb, own) = ("waffle-boot 0.9.59", "Its own bootloader");
        start_with(&mut h, "OP-XY", wb, own);
        h.get_by_label("From the next restart: start with the firmware's own bootloader");
        h.get_by_label("Undo").click();
        h.run();
        assert!(h.query_by_label("Restart now").is_none());
        // one with a file asks for it, and nothing changes
        start_with(&mut h, "OP-XY", wb, "Bootloader file…");
        start_with(&mut h, "OP-XY", wb, "Flash dump…");
        start_with(&mut h, "OP-XY", wb, own);
        h.get_by_label("Restart now").click();
        h.run();
        assert!(h.query_by_label("Restart now").is_none());
        h.get_by_label("The OP-XY starts with Its own bootloader");
        assert_eq!(
            h.state().events,
            vec![
                SettingsEvent::Pick(OpXy, Source::Firmware),
                SettingsEvent::Undo,
                SettingsEvent::ChooseFile(OpXy, Source::BootloaderFile),
                SettingsEvent::ChooseFile(OpXy, Source::FlashDump),
                SettingsEvent::Pick(OpXy, Source::Firmware),
                SettingsEvent::Restart,
            ]
        );
    }

    /// All three are listed, whichever runs, and one that cannot run here says so.
    #[test]
    fn every_device_has_its_row() {
        let mut h = harness(view("devices", true, Vec::new()), 800.0, 570.0);
        h.run();
        for m in Model::ALL {
            h.get_by_label(m.title());
        }
        h.get_by_label("Replace the OP-XY's firmware…");
        h.get_by_label("Choose the OP-1 Field's firmware folder…")
            .click();
        h.run();
        assert_eq!(h.state().events, [SettingsEvent::ImportFirmware]);
        let tx6 = h.query_by_label("Choose the TX-6's firmware folder…");
        assert_eq!(tx6.is_some(), ::tx6::runs_here());
        let not = h.query_by_label("Not in this build of emu-xy");
        assert_eq!(not.is_none(), ::tx6::runs_here());
    }

    /// Each value of each setting, clicked: it is the one lit, and it is in the file.
    #[test]
    fn every_value_can_be_clicked_and_is_saved() {
        let v = view("values", true, Vec::new());
        let file = v.desk.dir().unwrap().join("settings.txt");
        let mut h = harness(v, 800.0, 570.0);
        h.run();
        use Category::{Advanced, Audio, Display};
        for (c, name, values) in [
            (Display, "Theme", vec!["Light", "Dark", "System"]),
            (
                Display,
                "Large display under the device",
                vec!["1x", "1.5x", "2x", "Off"],
            ),
            (Display, "Its direction", vec!["Raw panel", "As drawn"]),
            (Display, "Audio view", vec!["Spectrum", "Waveform"]),
            (Display, "Text size", vec!["2x", "3x", "4x", "1x"]),
            (Display, "Swap red and blue", vec!["On", "Off"]),
            (Display, "Invert colors", vec!["On", "Off"]),
            (Audio, "Sound", vec!["Off", "On"]),
            (Audio, "USB MIDI port", vec!["On", "Off"]),
            (Advanced, "Run at real-time speed", vec!["Off", "On"]),
            (Advanced, "Fast start", vec!["Off", "On"]),
        ] {
            go(&mut h, c);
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
        let mut h = harness(view("midi", true, Vec::new()), 800.0, 570.0);
        h.run();
        go(&mut h, Category::Audio);
        h.get_by_label("Plays the device: Keystation 49");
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

    /// Tab goes from one control to the next, Space presses it, and a number counts when its
    /// field is left.
    #[test]
    fn the_pages_are_worked_from_the_keyboard() {
        let mut h = harness(view("keys", true, Vec::new()), 800.0, 570.0);
        h.run();
        go(&mut h, Category::Audio);
        let mut n = 0;
        while !h.get_by_role(Role::SpinButton).is_focused() {
            h.key_press(egui::Key::Tab);
            h.run();
            n += 1;
            assert!(n < 20, "the delay's field is not reached");
        }
        h.event(egui::Event::Text("120".into()));
        h.run();
        assert_eq!(h.state().v.desk.prefs.now().audio_delay_ms, 80, "typing");
        h.key_press(egui::Key::Enter);
        h.run();
        assert_eq!(h.state().v.desk.prefs.now().audio_delay_ms, 120);
        h.get_by_label("From the next restart: audio delay 120 ms");
        let keys = "Settings: Keys";
        let mut n = 0;
        while !h.get_by_label(keys).is_focused() {
            h.key_press(egui::Key::Tab);
            h.run();
            n += 1;
            assert!(n < 30, "the pages' names are not reached");
        }
        h.key_press(egui::Key::Space);
        h.run();
        assert_eq!(h.state().v.desk.prefs.now().category, Category::Keys);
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
        let mut h = harness(v, 800.0, 570.0);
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
    fn the_menus_the_hotkeys_and_the_pages_agree() {
        use crate::gui::window::{Switches, Tab};
        let mut h = harness(view("agree", true, Vec::new()), 800.0, 570.0);
        h.run();
        let checked = |v: &SettingsView, id: &str| {
            let p = v.desk.prefs.now();
            let status = crate::runner::Status {
                throttled: v.real_time,
                ..Default::default()
            };
            let t = menu::tree(&menu::State {
                status: &status,
                tab: Tab::Monitors,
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
                "Invert colors: On",
                "Invert colors: Off",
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
            go(&mut h, c);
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
                let page = selected_of(&h, &format!("Large display under the device: {x}"));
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
