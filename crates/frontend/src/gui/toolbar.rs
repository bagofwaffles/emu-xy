//! The toolbar over the device: which device it is (a menu of the three), Pause, how it runs,
//! the screenshot and the video, Restart, Settings; where the system has no menu bar of its own
//! (all but macOS), the window's menus before them, on the same row. In a narrow window what the
//! File menu has too goes first ([`fits`]); what says that something is wrong never does.

use eframe::egui::{
    self, pos2, vec2, Align, Color32, CornerRadius, FontId, Layout, Popup, PopupCloseBehavior,
    Rect, Sense, Stroke, Ui, UiBuilder,
};

use super::controls::{menu_line, menu_rows, Look, MenuRow, Push};
use super::menu::{self, Entry, Item};
use super::panel::Metric;
use super::window::{Chrome, UiEvent};
use super::{rgb, semibold, RADIUS};
use crate::runner::Status;
use crate::ui::{palette as pal, Hotkey};

/// The toolbar's height, points at UI scale 1.
pub const HEIGHT: f32 = 44.0;
/// What the speed is.
pub(super) const SPEED_TIP: &str = "Device seconds per real second, over the last second";
const PAD: f32 = 12.0;
const GAP: f32 = 6.0;
/// A line between two groups, with the room at its sides.
const RULE_W: f32 = 13.0;

/// A device of the picker's menu.
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceRow {
    pub model: images::Model,
    /// Its firmware, or why it cannot be chosen.
    pub line: String,
    /// It can be chosen.
    pub here: bool,
    /// It is the one the window shows.
    pub current: bool,
}

/// How the device runs, in a word or two, and its colour; its speed too, unless `speed` is said
/// elsewhere.
pub fn state_text(s: &Status, ready: bool, speed: bool) -> (String, u32) {
    if !ready {
        return ("Not set up".into(), pal::DIM);
    }
    if s.stopped.is_some() {
        return ("Stopped".into(), pal::RED);
    }
    if s.startup.is_some() {
        return ("Starting".into(), pal::DIM);
    }
    if s.paused {
        return ("Paused".into(), pal::AMBER);
    }
    if s.recording {
        return ("Recording inputs".into(), pal::RED);
    }
    let speed = s.speed.filter(|_| speed).map(|v| format!("{v:.2}x"));
    match speed {
        Some(v) if !s.throttled => (format!("Unpaced, {v}"), pal::AMBER),
        None if !s.throttled => ("Unpaced".into(), pal::AMBER),
        Some(v) => {
            let slow = s.speed.is_some_and(|v| v < crate::ui::SPEED_OK);
            let c = if slow { pal::AMBER } else { pal::DIM };
            (format!("Running, {v}"), c)
        }
        None => ("Running".into(), pal::DIM),
    }
}

/// Which of `parts` (each a width, and how soon it goes: 1 first; 0: never) are shown so that
/// they fit `room` with `gap` between them.
pub fn fits(parts: &[(f32, u8)], gap: f32, room: f32) -> Vec<bool> {
    let mut shown = vec![true; parts.len()];
    let need = |shown: &[bool]| -> f32 {
        let ws = parts.iter().zip(shown).filter(|(_, on)| **on);
        ws.map(|((w, _), _)| w + gap).sum::<f32>() - gap
    };
    while need(&shown) > room {
        let next = (0..parts.len())
            .filter(|&i| shown[i] && parts[i].1 > 0)
            .min_by_key(|&i| parts[i].1);
        let Some(i) = next else { break };
        shown[i] = false;
    }
    shown
}

fn rule(ui: &mut Ui) {
    let s = Metric::of(ui).s;
    let (r, _) = ui.allocate_exact_size(vec2(RULE_W * s, 20.0 * s), Sense::hover());
    let line = Stroke::new(1.0, rgb(pal::LINE));
    ui.painter().vline(r.center().x, r.y_range(), line);
}

/// Draw it in all of `ui`.
pub fn show(ui: &mut Ui, c: &Chrome, out: &mut Vec<UiEvent>) {
    let s = Metric::of(ui).s;
    let all = ui.max_rect();
    let st = c.status;
    let tree = menu::tree(&super::window::menu_state(c));
    let ready = c.ready;
    let runs = ready && st.stopped.is_none() && st.startup.is_none();

    let name = if c.devices.iter().any(|d| d.current) {
        st.model.title()
    } else {
        "No device yet"
    };
    let device = Push::new(name).strong().menu(false).least(128.0);
    let pause = Push::new(if st.paused { "Resume" } else { "Pause" }).enabled(runs);
    let (state, colour) = state_text(st, ready, c.panel || !c.bar.speed);
    let shot = Push::new("Screenshot").look(Look::Quiet).enabled(runs);
    let length = st.video.map(|ns| {
        let t = ns / 1_000_000_000;
        format!("Stop recording {}:{:02}", t / 60, t % 60)
    });
    let video = match &length {
        Some(t) => Push::new(t).look(Look::Stop).named("Stop recording"),
        None => Push::new("Record video").look(Look::Quiet).enabled(runs),
    };
    let restart = Push::new("Restart")
        .look(Look::Quiet)
        .menu(false)
        .enabled(ready && c.restart_why.is_none());
    let settings = Push::new("Settings").look(Look::Quiet);

    let font = FontId::proportional(Metric::of(ui).px);
    let state_g = ui
        .painter()
        .layout_no_wrap(state.clone(), font, rgb(colour));
    let titles: Vec<Push> = if c.menu_bar {
        let title = |m: &menu::Menu| Push::new(m.title).look(Look::Quiet);
        tree.iter().map(title).collect()
    } else {
        Vec::new()
    };
    let menus_w: f32 = titles.iter().map(|t| t.width(ui) - 4.0 * s).sum();
    let parts = [
        (menus_w + if c.menu_bar { RULE_W * s } else { 0.0 }, 0),
        (device.width(ui), 0),
        (pause.width(ui), 0),
        // the last to go: what is wrong is said under the device too, and a paused one has Resume
        (state_g.size().x + 2.0 * s, 3),
        (shot.width(ui), 1),
        (video.width(ui), if st.video.is_some() { 0 } else { 2 }),
        (RULE_W * s, 0),
        // in the menus too: only for a text size too large for the window
        (restart.width(ui), 4),
        (settings.width(ui), 5),
    ];
    let shown = fits(&parts, GAP * s, all.width() - 2.0 * PAD * s);

    let inner = all.shrink2(vec2(PAD * s, 0.0));
    let mut l = ui.new_child(
        UiBuilder::new()
            .id_salt("toolbar left")
            .max_rect(inner)
            .layout(Layout::left_to_right(Align::Center)),
    );
    l.spacing_mut().item_spacing.x = GAP * s;
    if c.menu_bar {
        l.spacing_mut().item_spacing.x = -4.0 * s;
        menus(&mut l, &tree, &titles, c, out);
        l.spacing_mut().item_spacing.x = GAP * s;
        rule(&mut l);
    }
    picker(&mut l, device, c, ready, out);
    let r = l.add(pause).on_hover_text("Ctrl+Space");
    if r.clicked() {
        out.push(UiEvent::Hotkey(Hotkey::TogglePause, false));
    }
    if shown[3] {
        l.add_space(2.0 * s);
        let (r, resp) = l.allocate_exact_size(state_g.size(), Sense::hover());
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, &state));
        l.painter().galley(r.min, state_g, rgb(colour));
        resp.on_hover_text(SPEED_TIP);
    }

    let mut r = ui.new_child(
        UiBuilder::new()
            .id_salt("toolbar right")
            .max_rect(inner)
            .layout(Layout::right_to_left(Align::Center)),
    );
    r.spacing_mut().item_spacing.x = GAP * s;
    if shown[8] && r.add(settings).clicked() {
        out.push(UiEvent::OpenSettings);
    }
    if shown[7] {
        restarts(&mut r, restart, &tree, c, out);
        rule(&mut r);
    }
    if shown[5] {
        let b = r.add(video).on_hover_text("Ctrl+V");
        if b.clicked() {
            out.push(UiEvent::Hotkey(Hotkey::ToggleVideo, false));
        }
    }
    if shown[4] {
        let b = r
            .add(shot)
            .on_hover_text("Of the device's screen (Ctrl+G); Ctrl+Shift+G: of the window");
        if b.clicked() {
            out.push(UiEvent::Hotkey(Hotkey::Screenshot, false));
        }
    }
    ui.advance_cursor_after_rect(all);
}

fn as_row(i: &Item, ticks: bool) -> MenuRow<'_> {
    MenuRow {
        label: &i.label,
        keys: i.keys,
        tick: ticks.then_some(i.checked == Some(true)),
    }
}

/// The items of `entries` that apply, with a line between two groups of which something is
/// shown, as a menu; what the one clicked asks for.
fn items(ui: &mut Ui, entries: &[&Entry], ticks: bool, c: &Chrome, out: &mut Vec<UiEvent>) {
    let mut rows: Vec<Option<&Item>> = Vec::new();
    let mut line = false;
    for e in entries {
        match e {
            Entry::Separator => line = !rows.is_empty(),
            Entry::Item(i) if i.shown => {
                if std::mem::take(&mut line) {
                    rows.push(None);
                }
                rows.push(Some(i));
            }
            Entry::Item(_) => {}
        }
    }
    let drawn: Vec<Option<MenuRow>> = rows.iter().map(|r| r.map(|i| as_row(i, ticks))).collect();
    if let Some(i) = menu_rows(ui, &drawn).and_then(|n| rows[n]) {
        out.extend(menu::events(i.action, c.switches.zoom));
    }
}

/// The window's menus; while one is open, the mouse over another opens that.
fn menus(ui: &mut Ui, tree: &[menu::Menu], titles: &[Push], c: &Chrome, out: &mut Vec<UiEvent>) {
    let open = |ui: &Ui, id: egui::Id| Popup::is_id_open(ui.ctx(), id);
    let ids: Vec<egui::Id> = tree
        .iter()
        .map(|m| ui.scope_id().with(("menu", m.title)))
        .collect();
    let any = ids.iter().any(|&id| open(ui, id));
    for ((m, t), id) in tree.iter().zip(titles).zip(ids) {
        let mut t = *t;
        if open(ui, id) {
            t = t.pressed();
        }
        let r = ui.add(t);
        if any && r.hovered() && !open(ui, id) {
            Popup::open_id(ui.ctx(), id);
        }
        Popup::menu(&r).id(id).gap(4.0).show(|ui| {
            let ticks = m.items().any(|i| i.checked.is_some());
            let all: Vec<&Entry> = m.entries.iter().collect();
            items(ui, &all, ticks, c, out);
        });
    }
}

/// Restart and what else starts the device again, or goes back in it.
fn restarts(ui: &mut Ui, b: Push, tree: &[menu::Menu], c: &Chrome, out: &mut Vec<UiEvent>) {
    let id = ui.scope_id().with("restart menu");
    let r = ui.add(b.menu(Popup::is_id_open(ui.ctx(), id)));
    let r = match c.restart_why {
        Some(w) => r.on_hover_text(w),
        None => r,
    };
    Popup::menu(&r).id(id).gap(4.0).show(|ui| {
        let line = Entry::Separator;
        let of = |id: &str| {
            let all = tree.iter().flat_map(|m| &m.entries);
            all.into_iter()
                .find(|e| matches!(e, Entry::Item(i) if i.id == id))
        };
        let rows: Vec<&Entry> = [
            of("emu.restart"),
            of("emu.bootloader"),
            of("emu.reload"),
            Some(&line),
            of("emu.rewind"),
        ]
        .into_iter()
        .flatten()
        .collect();
        items(ui, &rows, false, c, out);
    });
}

/// The device's name, and the menu of the devices under it.
fn picker(ui: &mut Ui, b: Push, c: &Chrome, ready: bool, out: &mut Vec<UiEvent>) {
    let id = ui.scope_id().with("device menu");
    let r = ui.add(b.menu(Popup::is_id_open(ui.ctx(), id)));
    let s = Metric::of(ui).s;
    // a click on one that cannot run, or on the note, leaves it open
    let menu = Popup::menu(&r).close_behavior(PopupCloseBehavior::CloseOnClickOutside);
    menu.id(id).gap(4.0).show(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        let w = 328.0 * s;
        for d in c.devices {
            let now = d.current.then(|| {
                let (t, _) = state_text(c.status, ready, true);
                t.split(',').next().unwrap_or_default().to_string()
            });
            if device_row(ui, d, now.as_deref(), c.finish, w) {
                ui.close();
                if !d.current {
                    out.push(UiEvent::Device(d.model));
                }
            }
        }
        menu_line(ui, w);
        let t = "Switching turns this device off and starts the other. Each one keeps its own \
                 memory.";
        let font = FontId::proportional(Metric::of(ui).px);
        let g = ui
            .painter()
            .layout(t.into(), font, rgb(pal::DIM), w - 20.0 * s);
        let (r, resp) = ui.allocate_exact_size(vec2(w, g.size().y + 10.0 * s), Sense::hover());
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, t));
        ui.painter()
            .galley(r.min + vec2(10.0, 3.0) * s, g, rgb(pal::DIM));
    });
}

/// A device of the menu: its picture, its name, its firmware, and how it runs when it is the one
/// shown. Whether it was clicked.
fn device_row(
    ui: &mut Ui,
    d: &DeviceRow,
    now: Option<&str>,
    finish: crate::tx6::Finish,
    w: f32,
) -> bool {
    let m = Metric::of(ui);
    let s = m.s;
    let sense = if d.here {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (r, resp) = ui.allocate_exact_size(vec2(w, 56.0 * s), sense);
    let name = d.model.title();
    resp.widget_info(|| {
        let l = format!("{name}: {}", d.line);
        egui::WidgetInfo::selected(egui::Role::Button, d.here, d.current, l)
    });
    let p = ui.painter();
    if d.here && (resp.hovered() || resp.has_focus()) {
        p.rect_filled(r, CornerRadius::same(RADIUS - 1), rgb(pal::PRESS));
    }
    let pic = Rect::from_min_size(r.min + vec2(10.0, 6.0) * s, vec2(78.0, 44.0) * s);
    p.rect_filled(pic, CornerRadius::same(4), rgb(pal::STAGE));
    let fade = if d.here { 1.0 } else { 0.45 };
    super::thumbs::paint(ui, pic.shrink2(vec2(5.0, 3.0) * s), d.model, finish, fade);
    let x = pic.right() + 12.0 * s;
    let p = ui.painter();
    let c = if d.here { pal::TEXT } else { pal::DIM };
    let text = |t: &str, f: FontId, c: Color32| p.layout_no_wrap(t.into(), f, c);
    let (a, b) = (
        text(name, semibold(m.px), rgb(c)),
        text(
            &d.line,
            FontId::proportional(super::SMALL * s),
            rgb(pal::DIM),
        ),
    );
    let y = r.center().y - (a.size().y + b.size().y) / 2.0;
    let under = y + a.size().y;
    p.galley(pos2(x, y), a, rgb(c));
    p.galley(pos2(x, under), b, rgb(pal::DIM));
    if let Some(t) = now {
        let g = text(t, FontId::proportional(m.px), rgb(pal::LINK));
        let at = pos2(
            r.right() - 10.0 * s - g.size().x,
            r.center().y - g.size().y / 2.0,
        );
        p.galley(at, g, rgb(pal::LINK));
    }
    resp.clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_file_menu_has_goes_first_and_the_state_last() {
        let parts = [(100.0, 0), (50.0, 3), (80.0, 1), (90.0, 2), (60.0, 0)];
        let shown = |room| fits(&parts, 10.0, room);
        assert_eq!(shown(420.0), [true; 5], "it just fits");
        assert_eq!(shown(419.0), [true, true, false, true, true]);
        assert_eq!(shown(320.0), [true, true, false, false, true]);
        assert_eq!(shown(200.0), [true, false, false, false, true]);
        assert_eq!(shown(10.0), [true, false, false, false, true]);
    }

    #[test]
    fn the_state_in_a_word_or_two() {
        let run = Status {
            speed: Some(1.0),
            throttled: true,
            ..Status::default()
        };
        let say = |s: &Status, ready| state_text(s, ready, true);
        assert_eq!(say(&run, true), ("Running, 1.00x".into(), pal::DIM));
        assert_eq!(say(&run, false).0, "Not set up");
        let slow = Status {
            speed: Some(0.62),
            ..run.clone()
        };
        assert_eq!(say(&slow, true).1, pal::AMBER);
        let paused = Status {
            paused: true,
            ..run.clone()
        };
        assert_eq!(say(&paused, true), ("Paused".into(), pal::AMBER));
        let stopped = Status {
            stopped: Some("x".into()),
            paused: true,
            ..run.clone()
        };
        assert_eq!(say(&stopped, true), ("Stopped".into(), pal::RED));
        let free = Status {
            throttled: false,
            speed: Some(3.4),
            ..run
        };
        assert_eq!(say(&free, true).0, "Unpaced, 3.40x");
    }
}
