//! What stands under the device: the one message the window has for you ([`message`]), the tabs of
//! the panel ([`tabs`]) and the window's foot ([`foot`]). There is one message at a time, the most
//! pressing: the device stopped, it is starting, its storage waits for a restart, a newer emu-xy.

use std::path::{Path, PathBuf};
use std::time::Duration;

use eframe::egui::{
    self, pos2, vec2, Align, Color32, CornerRadius, FontId, Label, Layout, Rect, RichText, Sense,
    Stroke, Ui, UiBuilder,
};
use images::Model;

use super::controls::{segmented, segmented_width, slot, text_w, Look, Push};
use super::panel::{level_bar, level_text, Metric};
use super::update::NoticeView;
use super::window::{Chrome, Tab, UiEvent};
use super::{rgb, semibold, startup, values, SMALL};
use crate::runner::{Startup, Status};
use crate::ui::{palette as pal, Hotkey};
use crate::update::Notice;

/// The tabs' strip, the foot and the least a message takes, points at UI scale 1.
pub const TABS_H: f32 = 40.0;
pub const FOOT_H: f32 = 26.0;
const MESSAGE_H: f32 = 44.0;

/// The widest guest time the foot makes room for (any figure is as wide as `8`).
const TIME_SLOT: &str = "88888.888 s guest time";

/// The one message shown.
#[derive(Clone, Copy, Debug)]
pub enum Message<'a> {
    /// Another device was asked for while this one runs.
    Switch(Model),
    Stopped(&'a str),
    Starting(&'a Startup, Duration),
    /// Its storage was changed, or `true`: reset to how it came.
    Storage(bool),
    Update(&'a NoticeView),
}

/// The message of what `c` shows, if there is one.
pub fn message_of<'a>(c: &Chrome<'a>) -> Option<Message<'a>> {
    if let Some(m) = c.switch {
        return Some(Message::Switch(m));
    }
    if let (Some(why), true) = (&c.status.stopped, c.ready) {
        // after a change of its storage it waits, which is not a fault
        if why != crate::storage::STOPPED {
            return Some(Message::Stopped(why));
        }
    }
    if let Some(s) = &c.status.startup {
        return Some(Message::Starting(s, c.startup_elapsed));
    }
    if let Some(v) = c.storage.as_ref().filter(|v| v.changed()) {
        return Some(Message::Storage(v.reset_waits()));
    }
    (c.update.notice != Notice::None).then_some(Message::Update(c.update))
}

fn height_id() -> egui::Id {
    egui::Id::unique("message height")
}

/// The height the message takes, as last drawn: what the window keeps free for it.
pub fn message_height(ui: &Ui, m: Option<Message>) -> f32 {
    if m.is_none() {
        return 0.0;
    }
    let had = ui.data(|d| d.get_temp::<f32>(height_id()));
    had.unwrap_or(MESSAGE_H * Metric::of(ui).s)
}

/// A line of a message.
fn say(ui: &mut Ui, t: &str) {
    let c = rgb(pal::DIM);
    ui.add(Label::new(RichText::new(t).color(c)).wrap());
}

/// Draw the message in all of `ui`, [`message_height`] high.
pub fn message(ui: &mut Ui, m: Message, c: &Chrome, out: &mut Vec<UiEvent>) {
    let s = Metric::of(ui).s;
    let all = ui.max_rect();
    let bad = matches!(m, Message::Stopped(_));
    let fill = if bad { pal::RED_BG } else { pal::PANEL_BG };
    let p = ui.painter();
    p.rect_filled(all, CornerRadius::ZERO, rgb(fill));
    p.hline(
        all.x_range(),
        all.top() + 0.5,
        Stroke::new(1.0, rgb(pal::LINE)),
    );
    // a row high, whatever room there is: how many it takes then does not depend on that room
    let side = super::BUTTON_H * s;
    let edge = (MESSAGE_H * s - side) / 2.0;
    let mut inner = all.shrink2(vec2(14.0 * s, edge));
    inner.set_height(side);
    if matches!(m, Message::Update(_)) {
        let r = Rect::from_min_size(pos2(inner.right() - side, inner.top()), vec2(side, side));
        let mut u = ui.new_child(UiBuilder::new().max_rect(r).id_salt("close"));
        if u.add(Push::close("Close the update notice")).clicked() {
            out.push(UiEvent::Update(super::update::UpdateEvent::Close));
        }
        inner.max.x -= side + 12.0 * s;
    }
    let mut u = ui.new_child(
        UiBuilder::new()
            .id_salt("message")
            .max_rect(inner)
            .layout(Layout::left_to_right(Align::Center).with_main_wrap(true)),
    );
    u.spacing_mut().item_spacing = vec2(12.0, 4.0) * s;
    let title = |ui: &mut Ui, t: String| {
        let px = Metric::of(ui).px;
        let t = RichText::new(t).font(semibold(px)).color(rgb(pal::TEXT));
        ui.add(Label::new(t).wrap());
    };
    let name = c.status.model.title();
    match m {
        Message::Switch(to) => {
            title(&mut u, format!("Switch to the {}?", to.title()));
            let video = if c.status.video.is_some() {
                ", and the video recording ends"
            } else {
                ""
            };
            let t = if c.status.model == Model::Tx6 {
                format!("The {name} saves its settings and turns off{video}")
            } else {
                format!("The {name} turns off{video}. Edits from its last second may be lost")
            };
            say(&mut u, &t);
            if u.add(Push::new("Switch").look(Look::Main)).clicked() {
                out.push(UiEvent::Switch(true));
            }
            if u.add(Push::new("Cancel")).clicked() {
                out.push(UiEvent::Switch(false));
            }
        }
        Message::Stopped(why) => {
            title(&mut u, format!("The {name} stopped"));
            let t = RichText::new(why).color(rgb(pal::TEXT));
            u.add(Label::new(t).wrap());
            restart(&mut u, c, out);
            if c.status.rewind.is_some() && u.add(Push::new("Back one second")).clicked() {
                out.push(UiEvent::Hotkey(Hotkey::Rewind, false));
            }
            if Tab::Debugger.of(c.status.model) && u.add(Push::new("Open debugger")).clicked() {
                out.push(UiEvent::Tab(Tab::Debugger));
            }
        }
        Message::Starting(st, elapsed) => {
            title(&mut u, format!("Starting the {name}"));
            startup::show(&mut u, st, elapsed);
        }
        Message::Storage(reset) => {
            let what = if reset {
                "Storage reset to factory"
            } else {
                "Storage changed"
            };
            title(&mut u, what.into());
            say(&mut u, &format!("Restart the {name} to use the new files"));
            restart(&mut u, c, out);
        }
        Message::Update(v) => {
            title(&mut u, super::update::title(&v.notice));
            let mut ev = Vec::new();
            super::update::show(&mut u, v, &mut ev);
            out.extend(ev.into_iter().map(UiEvent::Update));
        }
    }
    let wanted = (u.min_rect().height() + 2.0 * edge).max(MESSAGE_H * s);
    if (wanted - all.height()).abs() > 0.5 {
        ui.data_mut(|d| d.insert_temp(height_id(), wanted));
        ui.ctx().request_discard("the message's height");
        ui.ctx().request_repaint();
    }
    ui.advance_cursor_after_rect(all);
}

fn restart(ui: &mut Ui, c: &Chrome, out: &mut Vec<UiEvent>) {
    let b = Push::new("Restart")
        .named("Restart the device")
        .look(Look::Main)
        .enabled(c.restart_why.is_none());
    let r = ui.add(b);
    let r = match c.restart_why {
        Some(w) => r.on_hover_text(w),
        None => r,
    };
    if r.clicked() {
        out.push(UiEvent::Hotkey(Hotkey::Restart, false));
    }
}

/// The tabs `model` has, with their names.
pub fn tabs_of(model: Model) -> Vec<(Tab, &'static str)> {
    [Tab::Monitors, Tab::Storage, Tab::Debugger, Tab::Keys]
        .into_iter()
        .filter(|t| t.of(model))
        .map(|t| (t, t.name(model)))
        .collect()
}

/// What the tabs' strip shows of the monitors while the panel is hidden (Settings > Display).
#[derive(Clone, Copy, Debug, Default)]
pub struct Bar<'a> {
    /// Each processor's name and load, 0 to 1 (none: not wanted, or not to be had).
    pub loads: &'a [(String, Option<f32>)],
    pub speed: bool,
    pub audio: bool,
}

/// A part of it.
#[derive(Clone, Copy)]
enum Meter {
    Load,
    Speed,
    Audio,
}

/// The monitors in small, from the left end of `room`, as many as fit it: where they end. With
/// the panel shown nothing is drawn, only their room is said.
fn meters(ui: &mut Ui, c: &Chrome, room: Rect) -> f32 {
    let s = Metric::of(ui).s;
    let size = SMALL * s;
    let (font, figures) = (FontId::proportional(size), values(size));
    let wide = |t: &str, f: &FontId| text_w(ui.painter(), t, f.clone()).ceil();
    let (gap, between) = (7.0 * s, 24.0 * s);
    let (load_w, level_w) = (56.0 * s, 72.0 * s);
    let names = c.bar.loads.iter().map(|(n, _)| wide(n, &font));
    let name_w = names.fold(0.0, f32::max);
    let (per_cent, times) = (wide("100 %", &figures), wide("88.88x", &figures));
    let (speed, side) = (wide("Speed", &font), wide("R", &font));
    let levels = c.live.meter.filter(|_| c.bar.audio).map(|m| m.levels);
    // how soon each goes where there is no room for all
    let all = [
        (Meter::Load, name_w + load_w + per_cent + 2.0 * gap, 3),
        (Meter::Speed, speed + gap + times, 2),
        (Meter::Audio, side + gap + level_w, 1),
    ];
    let wanted: Vec<_> = all
        .into_iter()
        .filter(|(m, ..)| match m {
            Meter::Load => !c.bar.loads.is_empty(),
            Meter::Speed => c.bar.speed,
            Meter::Audio => levels.is_some(),
        })
        .collect();
    let parts: Vec<(f32, u8)> = wanted.iter().map(|&(_, w, goes)| (w, goes)).collect();
    let fits = super::toolbar::fits(&parts, between, room.width());
    let (text, dim) = (rgb(pal::TEXT), rgb(pal::DIM));
    let put = |ui: &Ui, t: &str, f: &FontId, x: f32, y: f32, right: bool, c: Color32| {
        let g = ui.painter().layout_no_wrap(t.into(), f.clone(), c);
        let x = if right { x - g.size().x } else { x };
        ui.painter().galley(pos2(x, y - g.size().y / 2.0), g, c);
    };
    let mut x = room.left();
    let mut end = x;
    for ((meter, w, _), _) in wanted.into_iter().zip(fits).filter(|(_, on)| *on) {
        if c.panel {
            end = x + w;
            x = end + between;
            continue;
        }
        // a row to each processor and each side, one over the other
        let rows = match meter {
            Meter::Load => c.bar.loads.len(),
            Meter::Speed => 1,
            Meter::Audio => 2,
        };
        let high = 14.0 * s;
        let top = room.center().y - rows as f32 * high / 2.0;
        for i in 0..rows {
            let r = Rect::from_min_size(pos2(x, top + i as f32 * high), vec2(w, high));
            let y = r.center().y;
            let id = ui.scope_id().with(("meter", meter as u8, i));
            let resp = ui.interact(r, id, Sense::hover());
            let (name, tip) = match meter {
                Meter::Load => {
                    let (n, v) = &c.bar.loads[i];
                    put(ui, n, &font, x, y, false, dim);
                    let v = v.map(|v| v.clamp(0.0, 1.0));
                    let t = v.map_or("–".into(), |v| format!("{:.0} %", v * 100.0));
                    put(ui, &t, &figures, r.right(), y, true, text);
                    let at = pos2(x + name_w + gap, (y - 3.0 * s).round());
                    let bar = Rect::from_min_size(at, vec2(load_w, 6.0 * s));
                    let p = ui.painter();
                    p.rect_filled(bar, CornerRadius::same(2), rgb(pal::TRACK));
                    let full = bar.with_max_x(bar.left() + load_w * v.unwrap_or(0.0));
                    if full.is_positive() {
                        p.rect_filled(full, CornerRadius::same(2), rgb(pal::GRAPH_LINE));
                    }
                    let tip = "How much of its time the processor is busy";
                    (format!("{n} load: {t}"), tip.to_string())
                }
                Meter::Speed => {
                    let v = c.status.speed;
                    let t = v.map_or("–".into(), |v| format!("{v:.2}x"));
                    let slow = v.is_some_and(|v| v < crate::ui::SPEED_OK);
                    let colour = if slow || !c.status.throttled {
                        rgb(pal::AMBER)
                    } else {
                        text
                    };
                    put(ui, "Speed", &font, x, y, false, dim);
                    put(ui, &t, &figures, r.right(), y, true, colour);
                    (format!("Speed: {t}"), super::toolbar::SPEED_TIP.into())
                }
                Meter::Audio => {
                    let l = levels.map_or(Default::default(), |l| l[i]);
                    let (short, long) = [("L", "Left"), ("R", "Right")][i];
                    put(ui, short, &font, x, y, false, dim);
                    let at = pos2(x + side + gap, (y - 3.0 * s).round());
                    let bar = Rect::from_min_size(at, vec2(level_w, 6.0 * s));
                    level_bar(ui, bar, s, &l, pal::TRACK);
                    (format!("{long} audio level"), level_text(&l))
                }
            };
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, &name));
            resp.on_hover_text(tip);
        }
        end = x + w;
        x = end + between;
    }
    end
}

/// The panel's tabs in the middle of the strip under the device, and the button that hides the
/// panel; the open tab hides it too. At the left, while the panel is hidden, the monitors in
/// small ([`Bar`]); the tabs make room for them.
pub fn tabs(ui: &mut Ui, c: &Chrome, out: &mut Vec<UiEvent>) {
    let s = Metric::of(ui).s;
    let all = ui.max_rect();
    let p = ui.painter();
    p.rect_filled(all, CornerRadius::ZERO, rgb(pal::BAR));
    let line = Stroke::new(1.0, rgb(pal::LINE));
    p.hline(all.x_range(), all.top() + 0.5, line);
    // with no panel under it the foot has the line
    if c.panel && c.unit.is_none() {
        p.hline(all.x_range(), all.bottom() - 0.5, line);
    }
    let of = tabs_of(c.status.model);
    let (w, h) = (segmented_width(ui, &of), 28.0 * s);
    let hide = Push::new(if c.panel { "Hide panel" } else { "Show panel" }).look(Look::Quiet);
    let (bw, pad) = (hide.width(ui), 12.0 * s);
    let right = all.right() - pad - bw;
    // in the middle, or as far to the left as the button asks
    let both = all.left() + pad + w + pad <= right;
    let end = if both { right - pad } else { all.right() - pad };
    // the tabs are at one place whether the panel is shown or not: the same click opens and hides it
    let mut least = all.left() + pad;
    if c.ready {
        let room = all.with_min_x(all.left() + 14.0 * s);
        let used = meters(ui, c, room.with_max_x(end - w - 2.0 * pad));
        if used > room.left() {
            least = used + 2.0 * pad;
        }
    }
    let x = (all.center().x - w / 2.0).max(least).min(end - w);
    let x = x.max(all.left() + pad);
    let y = all.center().y - h / 2.0;
    let place = Rect::from_min_size(pos2(x.round(), y), vec2(w, h));
    let mut u = ui.new_child(UiBuilder::new().max_rect(place).id_salt("tabs"));
    let now = (c.panel && c.ready).then_some(&c.tab);
    if let Some(t) = segmented(&mut u, "", &of, now, c.ready) {
        out.push(if now == Some(&t) {
            UiEvent::Hotkey(Hotkey::TogglePanel, false)
        } else {
            UiEvent::Tab(t)
        });
    }
    if both && c.ready {
        let r = Rect::from_min_size(pos2(right, y), vec2(bw, h));
        let mut u = ui.new_child(UiBuilder::new().max_rect(r).id_salt("hide"));
        if u.add(hide).on_hover_text("Ctrl+D").clicked() {
            out.push(UiEvent::Hotkey(Hotkey::TogglePanel, false));
        }
    }
    ui.advance_cursor_after_rect(all);
}

/// What the foot says at its left.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Note {
    pub text: String,
    pub colour: Option<u32>,
    /// A file it is about, which the computer's file manager can show.
    pub file: Option<PathBuf>,
}

/// Where a key goes that is typed now, and whether that is not the device.
pub fn typing(c: &Chrome) -> (String, bool) {
    let name = c.status.model.title();
    let not = |to: &str| format!("Typing goes to the {to}, not to the device");
    match c.tab {
        _ if !c.panel => {}
        Tab::Storage if c.storage.as_ref().is_some_and(|v| v.has_keys()) => {
            return (not("file list"), true)
        }
        Tab::Debugger if c.line_focused => return (not("debugger"), true),
        Tab::Keys => return ("The next key you press is set, not played".into(), true),
        _ => {}
    }
    (format!("Your keyboard plays the {name}"), false)
}

/// "Show in Finder", or as Windows calls it.
pub fn show_file_text() -> &'static str {
    if cfg!(windows) {
        "Show in Explorer"
    } else {
        "Show in Finder"
    }
}

/// The window's foot: what was just done, where the typing goes, and the device's time.
pub fn foot(ui: &mut Ui, c: &Chrome, out: &mut Vec<UiEvent>) {
    let s = Metric::of(ui).s;
    let all = ui.max_rect();
    let p = ui.painter();
    p.rect_filled(all, CornerRadius::ZERO, rgb(pal::BAR));
    let line = Stroke::new(1.0, rgb(pal::LINE));
    p.hline(all.x_range(), all.top() + 0.5, line);
    let inner = all.shrink2(vec2(14.0 * s, 0.0));
    let size = SMALL * s;
    let text = |t: &str, c: Color32| RichText::new(t).font(FontId::proportional(size)).color(c);
    let mut r = ui.new_child(
        UiBuilder::new()
            .id_salt("foot right")
            .max_rect(inner)
            .layout(Layout::right_to_left(Align::Center)),
    );
    r.spacing_mut().item_spacing.x = 14.0 * s;
    if c.ready {
        slot(
            &mut r,
            &guest_time(c.status),
            TIME_SLOT,
            size,
            rgb(pal::DIM),
        );
        let (t, other) = typing(c);
        let colour = if other { pal::LINK } else { pal::DIM };
        // the first to go where there is no room for it
        let g = r
            .painter()
            .layout_no_wrap(t.clone(), FontId::proportional(size), rgb(colour));
        if g.size().x + 14.0 * s < r.available_width() {
            let l = r.label(text(&t, rgb(colour)));
            if other {
                l.on_hover_text(
                    "Press Escape, or click the device, and your keyboard plays it again",
                );
            }
        }
    }
    let left = inner.with_max_x(r.min_rect().left() - 14.0 * s);
    if left.width() > 40.0 * s {
        let mut l = ui.new_child(
            UiBuilder::new()
                .id_salt("foot left")
                .max_rect(left)
                .layout(Layout::left_to_right(Align::Center)),
        );
        l.spacing_mut().item_spacing.x = 8.0 * s;
        note(&mut l, c, size, out);
    }
    ui.advance_cursor_after_rect(all);
}

fn note(ui: &mut Ui, c: &Chrome, size: f32, out: &mut Vec<UiEvent>) {
    let (mut t, mut colour) = (c.said.text.clone(), c.said.colour);
    if let Some(h) = c.hint {
        if t.is_empty() {
            (t, colour) = (h.to_string(), Some(pal::AMBER));
        } else {
            t = format!("{t}   {h}");
        }
    }
    if t.is_empty() {
        return;
    }
    let font = FontId::proportional(size);
    let link = c.said.file.as_deref().map(|f| (f, show_file_text()));
    let room = link.map_or(0.0, |(_, l)| {
        let g = ui
            .painter()
            .layout_no_wrap(l.into(), font.clone(), Color32::WHITE);
        g.size().x + ui.spacing().item_spacing.x
    });
    let w = (ui.available_width() - room).max(0.0);
    let line = RichText::new(&t)
        .font(font.clone())
        .color(rgb(colour.unwrap_or(pal::DIM)));
    ui.scope(|ui| {
        ui.set_max_width(w);
        ui.add(Label::new(line).truncate()).on_hover_text(&t);
    });
    if let Some((f, l)) = link {
        show_link(ui, f, l, font, out);
    }
}

fn show_link(ui: &mut Ui, f: &Path, text: &str, font: FontId, out: &mut Vec<UiEvent>) {
    let c = rgb(pal::LINK);
    let g = ui.painter().layout_no_wrap(text.into(), font, c);
    let (r, resp) = ui.allocate_exact_size(g.size(), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Link, true, text));
    ui.painter().galley(r.min, g, c);
    if resp.hovered() {
        let line = Stroke::new(1.0, c);
        ui.painter().hline(r.x_range(), r.bottom() - 1.0, line);
    }
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.clicked() {
        out.push(UiEvent::ShowFile(f.to_path_buf()));
    }
}

fn guest_time(s: &Status) -> String {
    format!("{:.3} s guest time", s.guest_ns as f64 / 1e9)
}
