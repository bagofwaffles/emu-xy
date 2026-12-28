//! The window's own controls, drawn alike everywhere: push buttons ([`Push`]), one of a few side
//! by side ([`segmented`]: the tabs, a setting's values), a menu's row ([`MenuRow`]) and a
//! progress bar ([`progress`]). Each has a name for a screen reader and an outline while it has
//! the keyboard.

use eframe::egui::{
    self, pos2, vec2, Color32, CornerRadius, FontId, Painter, Pos2, Rect, Response, Sense, Stroke,
    StrokeKind, Ui, Widget,
};

use super::panel::Metric;
use super::{rgb, semibold, values, BUTTON_H, RADIUS};
use crate::ui::palette as pal;

/// How a push button looks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Look {
    /// Outlined.
    #[default]
    Plain,
    /// Its text alone, until the mouse is over it.
    Quiet,
    /// The one to press.
    Main,
    /// It stops something that runs.
    Stop,
}

/// What a button has beside its text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Mark {
    #[default]
    None,
    /// It opens a menu.
    Chevron,
    /// A cross in place of the text.
    Cross,
}

/// A push button.
#[derive(Clone, Copy, Debug)]
pub struct Push<'a> {
    text: &'a str,
    label: &'a str,
    look: Look,
    mark: Mark,
    enabled: bool,
    open: bool,
    strong: bool,
    least: f32,
}

impl<'a> Push<'a> {
    pub fn new(text: &'a str) -> Push<'a> {
        Push {
            text,
            label: text,
            look: Look::Plain,
            mark: Mark::None,
            enabled: true,
            open: false,
            strong: false,
            least: 0.0,
        }
    }

    /// A cross that closes something; `label` says what.
    pub fn close(label: &'a str) -> Push<'a> {
        Push {
            label,
            look: Look::Quiet,
            mark: Mark::Cross,
            ..Push::new("")
        }
    }

    pub fn look(self, look: Look) -> Push<'a> {
        Push { look, ..self }
    }

    /// Its name for a screen reader, where several say the same.
    pub fn named(self, label: &'a str) -> Push<'a> {
        Push { label, ..self }
    }

    pub fn enabled(self, enabled: bool) -> Push<'a> {
        Push { enabled, ..self }
    }

    /// It opens a menu, which is open or not.
    pub fn menu(self, open: bool) -> Push<'a> {
        Push {
            mark: Mark::Chevron,
            open,
            ..self
        }
    }

    /// Drawn as while the mouse is over it: its menu is open.
    pub fn pressed(self) -> Push<'a> {
        Push { open: true, ..self }
    }

    pub fn strong(self) -> Push<'a> {
        Push {
            strong: true,
            ..self
        }
    }

    /// At least this wide, points at UI scale 1.
    pub fn least(self, least: f32) -> Push<'a> {
        Push { least, ..self }
    }

    fn font(&self, m: &Metric) -> FontId {
        if self.strong {
            semibold(m.px)
        } else {
            FontId::proportional(m.px)
        }
    }

    /// How wide it is, points.
    pub fn width(&self, ui: &Ui) -> f32 {
        let m = Metric::of(ui);
        let text = text_w(ui.painter(), self.text, self.font(&m));
        let w = match self.mark {
            Mark::None => text + 22.0 * m.s,
            Mark::Chevron => text + (22.0 + 17.0) * m.s,
            Mark::Cross => BUTTON_H * m.s,
        };
        w.max(self.least * m.s).ceil()
    }
}

impl Widget for Push<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        let m = Metric::of(ui);
        let size = vec2(self.width(ui), BUTTON_H * m.s);
        let enabled = self.enabled && ui.is_enabled();
        let sense = if enabled {
            Sense::click()
        } else {
            Sense::hover()
        };
        let (r, resp) = ui.allocate_exact_size(size, sense);
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, self.label));
        if !ui.is_rect_visible(r) {
            return resp;
        }
        let over = enabled && (resp.hovered() || self.open);
        let down = enabled && resp.is_pointer_button_down_on();
        let (fill, edge, text) = match self.look {
            Look::Main => (Some(pal::SEL), None, pal::ON_SEL),
            Look::Stop => (Some(pal::RED_FILL), None, pal::ON_SEL),
            Look::Quiet => (None, None, pal::TEXT),
            Look::Plain => (Some(pal::FIELD), Some(pal::EDGE), pal::TEXT),
        };
        let fade = |c: Color32| if enabled { c } else { c.gamma_multiply(0.45) };
        let mut fill = fill.map(|c| fade(rgb(c)));
        if over || down {
            fill = Some(match self.look {
                // a shade darker
                Look::Main | Look::Stop => {
                    let k = if down { 0.8 } else { 0.9 };
                    let c = rgb(if self.look == Look::Main {
                        pal::SEL
                    } else {
                        pal::RED_FILL
                    });
                    let d = |v: u8| (f32::from(v) * k) as u8;
                    Color32::from_rgb(d(c.r()), d(c.g()), d(c.b()))
                }
                _ => rgb(if down { pal::LINE } else { pal::PRESS }),
            });
        }
        let p = ui.painter();
        let cr = CornerRadius::same(RADIUS);
        if let Some(c) = fill {
            p.rect_filled(r, cr, c);
        }
        if let Some(c) = edge {
            let s = Stroke::new(1.0, fade(rgb(c)));
            p.rect_stroke(r, cr, s, StrokeKind::Inside);
        }
        let c = fade(rgb(text));
        let pad = 11.0 * m.s;
        match self.mark {
            Mark::Cross => cross(p, r.center(), 4.5 * m.s, c),
            Mark::Chevron => {
                chevron(p, pos2(r.right() - pad - 4.0 * m.s, r.center().y), m.s, c);
                let g = p.layout_no_wrap(self.text.into(), self.font(&m), c);
                p.galley(pos2(r.left() + pad, r.center().y - g.size().y / 2.0), g, c);
            }
            Mark::None => {
                let g = p.layout_no_wrap(self.text.into(), self.font(&m), c);
                p.galley(r.center() - g.size() / 2.0, g, c);
            }
        }
        ring(ui, &resp);
        resp
    }
}

/// The focus's outline, and the scroll to what gets it.
pub fn ring(ui: &Ui, r: &Response) {
    if r.has_focus() {
        ui.painter().rect_stroke(
            r.rect.expand(1.0),
            CornerRadius::same(RADIUS + 1),
            Stroke::new(2.0, rgb(pal::LINK)),
            StrokeKind::Outside,
        );
    }
    if r.gained_focus() {
        r.scroll_to_me(None);
    }
}

/// The outline of a text field that has the keyboard: egui's own is in the colour of selected
/// text, which on a light field is no line at all.
pub fn field_ring(ui: &Ui, r: &Response) {
    if r.has_focus() {
        let line = Stroke::new(1.5, rgb(pal::LINK));
        let round = CornerRadius::same(RADIUS);
        ui.painter()
            .rect_stroke(r.rect, round, line, StrokeKind::Inside);
    }
}

pub(super) fn text_w(p: &Painter, t: &str, font: FontId) -> f32 {
    p.layout_no_wrap(t.into(), font, Color32::WHITE).size().x
}

/// A chevron that points down, its middle at `at`.
pub fn chevron(p: &Painter, at: Pos2, s: f32, c: Color32) {
    let w = Stroke::new(1.5 * s, c);
    p.line(
        vec![
            at + vec2(-3.0, -1.5) * s,
            at + vec2(0.0, 1.5) * s,
            at + vec2(3.0, -1.5) * s,
        ],
        w,
    );
}

/// The arrow of a list that opens ([`egui::ComboBox::icon`]).
pub fn list_arrow(ui: &Ui, r: Rect, v: &egui::style::WidgetVisuals, _open: bool) {
    chevron(
        ui.painter(),
        r.center(),
        Metric::of(ui).s,
        v.fg_stroke.color,
    );
}

/// One that points to the right.
pub fn chevron_right(p: &Painter, at: Pos2, s: f32, c: Color32) {
    p.line(
        vec![
            at + vec2(-1.5, -3.0) * s,
            at + vec2(1.5, 0.0) * s,
            at + vec2(-1.5, 3.0) * s,
        ],
        Stroke::new(1.5 * s, c),
    );
}

fn cross(p: &Painter, at: Pos2, r: f32, c: Color32) {
    let w = Stroke::new(1.3, c);
    p.line_segment([at + vec2(-r, -r), at + vec2(r, r)], w);
    p.line_segment([at + vec2(-r, r), at + vec2(r, -r)], w);
}

/// A tick, its middle at `at`.
pub fn tick(p: &Painter, at: Pos2, s: f32, c: Color32) {
    p.line(
        vec![
            at + vec2(-3.5, 0.0) * s,
            at + vec2(-1.0, 2.8) * s,
            at + vec2(3.8, -2.8) * s,
        ],
        Stroke::new(1.6 * s, c),
    );
}

/// How wide each of them is: as its text when it is lit, so that nothing moves.
fn segment_widths<T>(ui: &Ui, options: &[(T, &str)]) -> Vec<f32> {
    let m = Metric::of(ui);
    let w = |t: &str, f| text_w(ui.painter(), t, f);
    let of = |t| w(t, semibold(m.px)).max(w(t, FontId::proportional(m.px)));
    let pad = 13.0 * m.s;
    let all = options.iter();
    all.map(|(_, t)| (of(t) + 2.0 * pad).ceil()).collect()
}

/// How wide [`segmented`] is.
pub fn segmented_width<T>(ui: &Ui, options: &[(T, &str)]) -> f32 {
    segment_widths(ui, options).iter().sum::<f32>() + 4.0
}

/// One of a few, side by side in a groove, `now` lit. The one clicked, also when it is `now`.
/// `name` comes before each one's text in its name for a screen reader (empty: the text alone).
pub fn segmented<T: PartialEq + Clone>(
    ui: &mut Ui,
    name: &str,
    options: &[(T, &str)],
    now: Option<&T>,
    enabled: bool,
) -> Option<T> {
    let m = Metric::of(ui);
    let enabled = enabled && ui.is_enabled();
    let (h, edge) = (24.0 * m.s, 2.0);
    let ws = segment_widths(ui, options);
    let size = vec2(ws.iter().sum::<f32>() + 2.0 * edge, h + 2.0 * edge);
    let (all, whole) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter()
        .rect_filled(all, CornerRadius::same(RADIUS + 1), rgb(pal::TRACK));
    let mut picked = None;
    let mut x = all.left() + edge;
    for (i, ((v, t), w)) in options.iter().zip(ws).enumerate() {
        let r = Rect::from_min_size(pos2(x, all.top() + edge), vec2(w, h));
        x += w;
        let sense = if enabled {
            Sense::click()
        } else {
            Sense::hover()
        };
        let resp = ui.interact(r, whole.id.with(i), sense);
        let on = now == Some(v);
        resp.widget_info(|| {
            let l = if name.is_empty() {
                t.to_string()
            } else {
                format!("{name}: {t}")
            };
            egui::WidgetInfo::selected(egui::Role::Button, enabled, on, l)
        });
        let p = ui.painter();
        let cr = CornerRadius::same(RADIUS - 1);
        let (font, c) = if on {
            p.rect_filled(r, cr, rgb(pal::SEL).gamma_multiply(fade(enabled)));
            (semibold(m.px), pal::ON_SEL)
        } else {
            if enabled && resp.hovered() {
                p.rect_filled(r, cr, rgb(pal::PRESS));
            }
            (FontId::proportional(m.px), pal::TEXT)
        };
        let c = rgb(c).gamma_multiply(fade(enabled || on));
        let g = p.layout_no_wrap(t.to_string(), font, c);
        p.galley(r.center() - g.size() / 2.0, g, c);
        ring(ui, &resp);
        if resp.clicked() {
            picked = Some(v.clone());
        }
    }
    picked
}

fn fade(enabled: bool) -> f32 {
    if enabled {
        1.0
    } else {
        0.45
    }
}

/// A menu's row: what it says, its keys at the right, and a tick before it.
#[derive(Clone, Copy, Debug)]
pub struct MenuRow<'a> {
    pub label: &'a str,
    pub keys: &'a str,
    /// `None`: the menu has no ticks.
    pub tick: Option<bool>,
}

impl MenuRow<'_> {
    /// How wide it needs to be.
    fn width(&self, ui: &Ui) -> f32 {
        let m = Metric::of(ui);
        let font = FontId::proportional(m.px);
        let keys = if self.keys.is_empty() {
            0.0
        } else {
            26.0 * m.s + text_w(ui.painter(), self.keys, font.clone())
        };
        (self.lead(m.s) + text_w(ui.painter(), self.label, font) + keys + 10.0 * m.s).ceil()
    }

    fn lead(&self, s: f32) -> f32 {
        if self.tick.is_some() {
            26.0 * s
        } else {
            10.0 * s
        }
    }

    /// Draw it `w` wide.
    fn show(&self, ui: &mut Ui, w: f32) -> Response {
        let m = Metric::of(ui);
        let (r, resp) = ui.allocate_exact_size(vec2(w, 28.0 * m.s), Sense::click());
        resp.widget_info(|| match self.tick {
            Some(on) => egui::WidgetInfo::selected(egui::Role::Button, true, on, self.label),
            None => egui::WidgetInfo::labeled(egui::Role::Button, true, self.label),
        });
        let p = ui.painter();
        if resp.hovered() || resp.has_focus() {
            p.rect_filled(r, CornerRadius::same(RADIUS - 1), rgb(pal::PRESS));
        }
        let c = rgb(pal::TEXT);
        if self.tick == Some(true) {
            tick(p, pos2(r.left() + 14.0 * m.s, r.center().y), m.s, c);
        }
        let font = FontId::proportional(m.px);
        let g = p.layout_no_wrap(self.label.into(), font.clone(), c);
        let y = r.center().y - g.size().y / 2.0;
        p.galley(pos2(r.left() + self.lead(m.s), y), g, c);
        let dim = rgb(pal::DIM);
        let g = p.layout_no_wrap(self.keys.into(), font, dim);
        p.galley(pos2(r.right() - 10.0 * m.s - g.size().x, y), g, dim);
        resp
    }
}

/// A menu's rows, `None` a line between two; the number of the one clicked.
pub fn menu_rows(ui: &mut Ui, rows: &[Option<MenuRow>]) -> Option<usize> {
    let s = Metric::of(ui).s;
    ui.spacing_mut().item_spacing.y = 0.0;
    let w = rows
        .iter()
        .flatten()
        .map(|r| r.width(ui))
        .fold(180.0 * s, f32::max);
    let mut clicked = None;
    for (i, r) in rows.iter().enumerate() {
        match r {
            Some(r) => {
                if r.show(ui, w).clicked() {
                    clicked = Some(i);
                    ui.close();
                }
            }
            None => menu_line(ui, w),
        }
    }
    clicked
}

/// The line between two groups of a menu.
pub fn menu_line(ui: &mut Ui, w: f32) {
    let (r, _) = ui.allocate_exact_size(vec2(w, 11.0), Sense::hover());
    let s = Stroke::new(1.0, rgb(pal::LINE));
    ui.painter().hline(r.x_range().shrink(8.0), r.center().y, s);
}

/// A bar `w` wide, filled as far as `part` says; without a measure a part of it goes across.
/// `label`: its name for a screen reader.
pub fn progress(ui: &mut Ui, w: f32, part: Option<f32>, label: &str) {
    let h = 6.0 * Metric::of(ui).s;
    let (r, resp) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::ProgressIndicator, true, label));
    let cr = CornerRadius::same((h / 2.0) as u8);
    let p = ui.painter();
    p.rect_filled(r, cr, rgb(pal::LINE));
    let (from, to) = match part {
        Some(f) => (0.0, w * f.clamp(0.0, 1.0)),
        None => {
            ui.ctx().request_repaint();
            let seg = w * 0.25;
            let x = (ui.input(|i| i.time) as f32 * 0.6).fract() * (w + seg) - seg;
            (x.max(0.0), (x + seg).min(w))
        }
    };
    if to > from {
        let f = Rect::from_x_y_ranges(r.left() + from..=r.left() + to, r.y_range());
        p.rect_filled(f, cr, rgb(pal::SEL));
    }
}

/// `t` in a slot as wide as `widest` in the values' font at `size`, at its right, so that a
/// figure and what is beside it keep their places as it changes.
pub fn slot(ui: &mut Ui, t: &str, widest: &str, size: f32, c: Color32) -> Response {
    let font = values(size);
    let w = text_w(ui.painter(), widest, font.clone());
    let g = ui.painter().layout_no_wrap(t.to_string(), font, c);
    let (r, resp) = ui.allocate_exact_size(vec2(w.ceil(), g.size().y), Sense::hover());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, t));
    let at = pos2(r.right() - g.size().x, r.center().y - g.size().y / 2.0);
    ui.painter().galley(at, g, c);
    resp
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui_kittest::{kittest::Queryable, Harness};

    fn harness<S: 'static>(state: S, ui: fn(&mut Ui, &mut S)) -> Harness<'static, S> {
        Harness::builder()
            .with_size(vec2(600.0, 200.0))
            .with_context_setup(|ctx| {
                ctx.set_fonts(crate::gui::fonts());
                crate::gui::style(ctx, 1);
            })
            .build_ui_state(ui, state)
    }

    #[test]
    fn a_button_is_pressed_by_its_name_and_a_greyed_one_is_not() {
        let mut h = harness(Vec::new(), |ui, out: &mut Vec<&'static str>| {
            for (b, name) in [
                (Push::new("Open").named("Open the folder"), "open"),
                (Push::new("Grey").enabled(false), "grey"),
                (Push::close("Close this"), "close"),
            ] {
                if ui.add(b).clicked() {
                    out.push(name);
                }
            }
        });
        for l in ["Open the folder", "Grey", "Close this"] {
            h.get_by_label(l).click();
            h.run();
        }
        assert_eq!(h.state(), &["open", "close"]);
        let r = h.get_by_label("Open the folder").rect();
        assert_eq!(r.height(), BUTTON_H);
    }

    #[test]
    fn one_of_a_few_says_which_was_clicked_and_nothing_moves() {
        let mut h = harness((1, Vec::new()), |ui, (now, out): &mut (i32, Vec<i32>)| {
            let o = [(1, "One"), (2, "Two"), (3, "Three")];
            if let Some(n) = segmented(ui, "Count", &o, Some(now), true) {
                *now = n;
                out.push(n);
            }
        });
        h.run();
        let before = h.get_by_label("Count: Three").rect();
        for l in ["Count: Two", "Count: Two", "Count: Three"] {
            h.get_by_label(l).click();
            h.run();
        }
        assert_eq!(h.state().1, [2, 2, 3], "also the one that is lit");
        assert_eq!(h.get_by_label("Count: Three").rect(), before);
    }

    #[test]
    fn a_figure_keeps_its_slot() {
        let ctx = egui::Context::default();
        ctx.set_fonts(crate::gui::fonts());
        crate::gui::style(&ctx, 1);
        let mut widths = Vec::new();
        for t in ["0.000 s", "9.999 s", "12345.678 s", "111.111 s"] {
            let mut got = 0.0;
            ctx.run_ui(Default::default(), |ui| {
                got = slot(ui, t, "88888.888 s", 12.0, Color32::WHITE)
                    .rect
                    .width();
            })
            .textures_delta
            .clear();
            widths.push(got);
        }
        assert!(widths.iter().all(|w| *w == widths[0]), "{widths:?}");
    }
}
