//! The panel model (`crate::ui::Section`, `crate::ui::Row`) drawn with egui: the sections in
//! columns side by side, as many as fit, and each row as its kind asks. The model is what the
//! tests of the panel's content check (`ui::tests`); this is only how it looks, and what a click
//! on it asks for ([`PanelEvent`]).
//!
//! Rows of text are drawn one line each, the label at the left and the value at the right in
//! the values font (tabular figures: `crate::gui::VALUES`), cut with "…" when they do not fit,
//! the whole text in a tooltip then. Tables, graphs, level bars, the audio trace and the Timeline
//! are painted.

use eframe::egui::{
    self, text::LayoutJob, Align2, Color32, CornerRadius, FontId, Rect, Sense, Stroke, TextFormat,
    Ui,
};

use super::{rgb, values};
use crate::meter::{Level, MeterView};
use crate::settings::AudioView;
use crate::ui::{palette as pal, Cell, PanelButton, Row, Section, Table, LEVEL_FLOOR_DB};

/// The panel's live parts, drawn every frame from the window's state rather than from the
/// model (which is built ten times a second): the level bars' needles and the trace or the
/// spectrum under them, and where the history graphs have scrolled to. Without a meter the
/// rows' own figures are drawn; without the time the graphs stand still, the newest sample at
/// the right.
#[derive(Clone, Copy, Debug, Default)]
pub struct Live<'a> {
    pub meter: Option<&'a MeterView>,
    pub audio_view: AudioView,
    /// The wall time now, on the clock of [`crate::metrics::Monitor::update`].
    pub now_s: Option<f64>,
    /// The Monitors tab's further sections are shown.
    pub more: bool,
}

/// What a click on the panel asks for.
#[derive(Clone, Debug, PartialEq)]
pub enum PanelEvent {
    /// A button.
    Button(PanelButton),
    /// The header of a foldable section (the debugger's): fold or open it.
    Fold(String),
    /// The Timeline at `fx` of its width; `room`: 5 points as a fraction of its width (a stop
    /// within it is the one clicked).
    Timeline { fx: f32, room: f32 },
    /// The Keys tab's entry of this number (`crate::keyedit::KeysView::entries`): set it.
    Bind(usize),
    /// A click on the audio trace or spectrum: show this view instead.
    AudioView(AudioView),
    /// Show the Monitors tab's further sections, or not.
    More(bool),
}

/// The panel's sizes at the UI scale: text, code, row height.
#[derive(Clone, Copy, Debug)]
pub struct Metric {
    pub s: f32,
    pub px: f32,
    pub mono: f32,
    pub row: f32,
}

impl Metric {
    /// The metric of `ui`'s style ([`crate::gui::style`]: text [`super::TEXT`] points times the UI scale).
    pub fn of(ui: &Ui) -> Metric {
        let px = egui::TextStyle::Body.resolve(ui.style()).size;
        let mono = egui::TextStyle::Monospace.resolve(ui.style()).size;
        let s = px / super::TEXT;
        let h = ui
            .text_style_height(&egui::TextStyle::Body)
            .max(ui.text_style_height(&egui::TextStyle::Monospace));
        Metric {
            s,
            px,
            mono,
            row: h.round(),
        }
    }
}

/// The room between two columns of sections, and between two lines of them, points at UI scale 1.
const APART: egui::Vec2 = egui::vec2(36.0, 20.0);
/// The room over a section that is under another.
const UNDER: f32 = 12.0;
/// A column's basis where its section has none.
const BASIS: f32 = 250.0;

/// How sections with these bases and largest widths (0: any) stand in `room` points: for each
/// line of them, how many and how wide each is. As many as fit side by side, the rest of the
/// line shared out alike.
pub fn lines_of(sizes: &[(f32, f32)], room: f32, gap: f32) -> Vec<Vec<f32>> {
    let mut lines: Vec<Vec<(f32, f32)>> = Vec::new();
    for &(basis, most) in sizes {
        let basis = basis.min(room);
        let fits =
            |l: &Vec<(f32, f32)>| l.iter().map(|s| s.0 + gap).sum::<f32>() + basis <= room + 0.5;
        match lines.last_mut().filter(|l| fits(l)) {
            Some(l) => l.push((basis, most)),
            None => lines.push(vec![(basis, most)]),
        }
    }
    let share = |l: Vec<(f32, f32)>| {
        let over = room - l.iter().map(|s| s.0 + gap).sum::<f32>() + gap;
        let mut ws: Vec<f32> = l.iter().map(|s| s.0).collect();
        let mut left = over.max(0.0);
        // what one cannot take goes to the others
        for _ in 0..l.len() {
            let open: Vec<usize> = (0..l.len())
                .filter(|&i| l[i].1 <= 0.0 || ws[i] < l[i].1 - 0.01)
                .collect();
            if open.is_empty() || left < 0.01 {
                break;
            }
            let each = left / open.len() as f32;
            left = 0.0;
            for i in open {
                let w = ws[i] + each;
                let most = if l[i].1 > 0.0 { l[i].1 } else { w };
                left += (w - most).max(0.0);
                ws[i] = w.min(most);
            }
        }
        ws
    };
    lines.into_iter().map(share).collect()
}

/// `sections` in columns, as many side by side as fit.
pub fn sections(ui: &mut Ui, sections: &[Section], live: Live, out: &mut Vec<PanelEvent>) {
    let all: Vec<&Section> = sections.iter().collect();
    flow(ui, &all, live, out);
}

/// The Monitors tab: its sections side by side as far as they fit, those that are only shown when
/// more is asked for under them, and the button that asks.
pub fn monitors(ui: &mut Ui, sections: &[Section], live: Live, out: &mut Vec<PanelEvent>) {
    let s = Metric::of(ui).s;
    let (main, more): (Vec<&Section>, Vec<&Section>) = sections.iter().partition(|s| !s.more);
    flow(ui, &main, live, out);
    if more.is_empty() {
        return;
    }
    if live.more {
        ui.add_space(APART.y * s);
        flow(ui, &more, live, out);
    }
    ui.add_space(8.0 * s);
    let names: Vec<String> = more
        .iter()
        .enumerate()
        // `translator`, but `I/O`
        .map(|(i, s)| match (i, s.title.as_str()) {
            (_, "I/O") => "I/O".to_string(),
            (_, t) => t.to_lowercase(),
        })
        .collect();
    let of = match names.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => names.concat(),
    };
    let t = format!("{} {of}", if live.more { "Hide" } else { "Show" });
    // its text in line with the tables
    let at = ui.cursor().min - egui::vec2(11.0 * s, 0.0);
    let b = super::controls::Push::new(&t).look(super::controls::Look::Quiet);
    let r = Rect::from_min_size(at, egui::vec2(b.width(ui), super::BUTTON_H * s));
    if ui.put(r, b).clicked() {
        out.push(PanelEvent::More(!live.more));
    }
}

fn flow(ui: &mut Ui, sections: &[&Section], live: Live, out: &mut Vec<PanelEvent>) {
    let s = Metric::of(ui).s;
    // a column: a section, and those under it
    let mut columns: Vec<&[&Section]> = Vec::new();
    let mut i = 0;
    while i < sections.len() {
        let n = 1 + sections[i + 1..].iter().take_while(|s| s.under).count();
        columns.push(&sections[i..i + n]);
        i += n;
    }
    let basis = |b: f32| if b > 0.0 { b } else { BASIS };
    let sizes: Vec<(f32, f32)> = columns
        .iter()
        .map(|c| (basis(c[0].basis) * s, c[0].most * s))
        .collect();
    let gap = APART.x * s;
    let mut next = columns.iter();
    let lines = lines_of(&sizes, ui.available_width(), gap);
    for (n, line) in lines.into_iter().enumerate() {
        if n > 0 {
            ui.add_space(APART.y * s);
        }
        let from = ui.cursor().min;
        let (mut x, mut bottom) = (from.x, from.y);
        for w in line {
            let Some(column) = next.next() else { break };
            let r = Rect::from_min_size(egui::pos2(x, from.y), egui::vec2(w, f32::INFINITY));
            let mut u = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(r)
                    .id_salt(&column[0].title)
                    .layout(egui::Layout::top_down(egui::Align::Min)),
            );
            u.set_width(w);
            for (k, s_) in column.iter().enumerate() {
                if k > 0 {
                    u.add_space(UNDER * s);
                }
                section(&mut u, s_, live, out);
            }
            bottom = bottom.max(u.min_rect().bottom());
            x += w + gap;
        }
        ui.advance_cursor_after_rect(Rect::from_min_max(from, egui::pos2(x - gap, bottom)));
    }
}

/// A section's title.
pub(super) fn title(ui: &mut Ui, t: &str) {
    let m = Metric::of(ui);
    let (r, resp) = row_rect(ui, m.row + 6.0 * m.s, Sense::hover());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Heading, true, t));
    let c = rgb(pal::TEXT);
    let g = line(ui, t, super::semibold(m.px), c, r.width());
    ui.painter().galley(r.min, g, c);
}

/// One section: its title (a click folds a foldable one) and its rows.
fn section(ui: &mut Ui, s: &Section, live: Live, out: &mut Vec<PanelEvent>) {
    let m = Metric::of(ui);
    match s.fold {
        // a table has its name in its first row
        None if matches!(s.rows[..], [Row::Table(_)]) => {}
        None => title(ui, &s.title),
        Some(folded) => {
            let (r, resp) = row_rect(ui, m.row + 6.0 * m.s, Sense::click());
            let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
            resp.widget_info(|| {
                egui::WidgetInfo::selected(egui::Role::Button, true, !folded, &s.title)
            });
            let c = rgb(pal::TEXT);
            let room = r.width() - 16.0 * m.s;
            let g = line(ui, &s.title, super::semibold(m.px), c, room);
            let at = r.min + egui::vec2(g.size().x + 9.0 * m.s, g.size().y / 2.0);
            let p = ui.painter();
            p.galley(r.min, g, c);
            let c = rgb(pal::DIM);
            if folded {
                super::controls::chevron_right(p, at, m.s, c);
            } else {
                super::controls::chevron(p, at, m.s, c);
            }
            super::controls::ring(ui, &resp);
            if resp.clicked() {
                out.push(PanelEvent::Fold(s.title.clone()));
            }
        }
    }
    if s.fold != Some(true) {
        ui.push_id(&s.title, |ui| rows(ui, &s.rows, live, out));
    }
}

/// `rows` in the width there is.
pub fn rows(ui: &mut Ui, rows: &[Row], live: Live, out: &mut Vec<PanelEvent>) {
    let mt = Metric::of(ui);
    for r in rows {
        match r {
            Row::Kv(l, v, c) => kv(ui, &mt, l, v, rgb(*c)),
            Row::Text(t, c) => text(ui, &mt, t, rgb(*c)),
            Row::Level(label, l) => {
                // the needles live (the right channel's row is labelled R), the figures as
                // the model has them
                let c = usize::from(label == "R");
                level(ui, &mt, label, l, live.meter.map_or(l, |m| &m.levels[c]));
            }
            Row::Scope(frames) => {
                let r = match live.audio_view {
                    AudioView::Waveform => {
                        scope(ui, &mt, live.meter.map_or(frames, |m| m.scope.as_slice()))
                    }
                    AudioView::Spectrum => spectrum(ui, &mt, live.meter),
                };
                let other = live.audio_view.other();
                if r.on_hover_text(format!("Click for the {}", other.name()))
                    .clicked()
                {
                    out.push(PanelEvent::AudioView(other));
                }
            }
            Row::Cells(cells) => cells_row(ui, &mt, cells),
            Row::Asm(mark, addr, insn, c) => asm(ui, &mt, mark, addr, insn, rgb(*c)),
            Row::Mono(t, c) => mono(ui, &mt, t, rgb(*c)),
            Row::Timeline(t) => {
                let r = timeline(ui, &mt, t);
                if let Some(p) = r.interact_pointer_pos().filter(|_| r.clicked()) {
                    let w = r.rect.width().max(1.0);
                    out.push(PanelEvent::Timeline {
                        fx: ((p.x - r.rect.left()) / w).clamp(0.0, 1.0),
                        room: 5.0 * mt.s / w,
                    });
                }
            }
            Row::Table(t) => table(ui, &mt, t, live),
        }
    }
}

/// A table: its name and its columns' at the top, then a row each.
fn table(ui: &mut Ui, mt: &Metric, t: &Table, live: Live) {
    let pad = 14.0 * mt.s;
    let n = t.head.len().saturating_sub(1).max(1);
    let (w, single) = (ui.available_width(), n == 1);
    let col = (t.col * mt.s)
        .min((w * 0.7 - pad * n as f32) / n as f32)
        .max(1.0);
    let names = if single {
        w
    } else {
        (w - n as f32 * (col + pad)).max(1.0)
    };
    // where the values of a column end
    let end = |r: Rect, i: usize| r.right() - (n - 1 - i) as f32 * (col + pad);
    let put = |ui: &Ui, g: std::sync::Arc<egui::Galley>, x: f32, r: Rect, c: Color32| {
        ui.painter().galley(egui::pos2(x, text_y(r, &g)), g, c);
    };
    let (r, resp) = row_rect(ui, mt.row + 4.0 * mt.s, Sense::hover());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Heading, true, &t.head[0]));
    let r = r.with_max_y(r.top() + mt.row);
    let c = rgb(pal::TEXT);
    put(
        ui,
        line(ui, &t.head[0], super::semibold(mt.px), c, names),
        r.left(),
        r,
        c,
    );
    let c = rgb(pal::DIM);
    for (i, h) in t.head.iter().skip(1).enumerate() {
        let g = line(ui, h, FontId::proportional(mt.px), c, col);
        put(ui, g.clone(), end(r, i) - g.size().x, r, c);
    }
    let tall = 30.0 * mt.s;
    for l in &t.rows {
        let graph = l.cells.iter().any(|c| matches!(c, Cell::Graph(..)));
        let h = if graph { tall } else { mt.row };
        let (r, resp) = row_rect(ui, h + 4.0 * mt.s, Sense::hover());
        let all = || {
            let texts = l.cells.iter().filter_map(|c| match c {
                Cell::Text(t, _) => Some(t.as_str()),
                Cell::Graph(..) => None,
            });
            let texts: Vec<&str> = texts.collect();
            format!("{}: {}", l.name, texts.join(", "))
        };
        named(&resp, all);
        let r = r.shrink2(egui::vec2(0.0, 2.0 * mt.s));
        let mut cut = false;
        let mut taken = 0.0;
        for (i, cell) in l.cells.iter().enumerate() {
            match cell {
                Cell::Text(v, c) => {
                    let most = if single { w * 0.75 } else { col + pad * 0.6 };
                    let g = line(ui, v, values(mt.px), rgb(*c), most);
                    cut |= g.elided;
                    taken = g.size().x + pad;
                    put(ui, g.clone(), end(r, i) - g.size().x, r, rgb(*c));
                }
                Cell::Graph(v, most, at) => {
                    let gw = (76.0 * mt.s).min(if single { w } else { col });
                    let x = end(r, i);
                    let place = Rect::from_x_y_ranges(x - gw..=x, r.y_range());
                    let shift = graph_shift(*at, live.now_s);
                    graph_in(ui, place, v, *most, rgb(pal::GRAPH_LINE), shift);
                    taken = gw + pad;
                }
            }
        }
        let room = if single { w - taken } else { names };
        let g = line(ui, &l.name, values(mt.px), rgb(pal::DIM), room);
        cut |= g.elided;
        put(ui, g, r.left(), r, rgb(pal::DIM));
        if cut {
            resp.on_hover_text(all());
        }
    }
}

/// A one-line galley of `t` no wider than `w` (cut with "…").
fn line(ui: &Ui, t: &str, font: FontId, c: Color32, w: f32) -> std::sync::Arc<egui::Galley> {
    let mut job = LayoutJob::single_section(t.to_string(), TextFormat::simple(font, c));
    job.wrap = egui::text::TextWrapping {
        max_width: w.max(0.0),
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    ui.painter().layout_job(job)
}

/// A row's rect, `h` tall, the whole width; hovering it shows `tip` when its text was cut.
fn row_rect(ui: &mut Ui, h: f32, sense: Sense) -> (Rect, egui::Response) {
    let w = ui.available_width();
    ui.allocate_exact_size(egui::vec2(w, h), sense)
}

/// What a screen reader says of a row that is painted.
fn named(r: &egui::Response, t: impl Fn() -> String) {
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, t()));
}

/// The vertical position text of `size` sits at in `r`, centred.
fn text_y(r: Rect, g: &egui::Galley) -> f32 {
    r.center().y - g.size().y / 2.0
}

fn kv(ui: &mut Ui, mt: &Metric, l: &str, v: &str, c: Color32) {
    let (r, resp) = row_rect(ui, mt.row, Sense::hover());
    named(&resp, || format!("{l}: {v}"));
    let vg = line(ui, v, values(mt.px), c, r.width() * 0.75);
    let lw = (r.width() - vg.size().x - mt.px * 0.6).max(0.0);
    let lg = line(ui, l, FontId::proportional(mt.px), rgb(pal::DIM), lw);
    let p = ui.painter();
    p.galley(
        egui::pos2(r.left(), text_y(r, &lg)),
        lg.clone(),
        rgb(pal::DIM),
    );
    p.galley(
        egui::pos2(r.right() - vg.size().x, text_y(r, &vg)),
        vg.clone(),
        c,
    );
    if vg.elided || lg.elided {
        resp.on_hover_text(format!("{l}: {v}"));
    }
}

fn text(ui: &mut Ui, mt: &Metric, t: &str, c: Color32) {
    let (r, resp) = row_rect(ui, mt.row, Sense::hover());
    named(&resp, || t.to_string());
    let g = line(ui, t, FontId::proportional(mt.px), c, r.width());
    ui.painter()
        .galley(egui::pos2(r.left(), text_y(r, &g)), g.clone(), c);
    if g.elided {
        resp.on_hover_text(t);
    }
}

/// How far a graph has scrolled since its newest sample, in samples: the time since it was
/// taken at the history's rate, so the graph moves every frame as the level bars do rather
/// than a step at each sample. Held at two samples (a run that stopped sampling stands
/// still); 0 without either time.
pub fn graph_shift(at: Option<f64>, now: Option<f64>) -> f32 {
    match (at, now) {
        (Some(at), Some(now)) => ((now - at) * crate::metrics::HISTORY_HZ).clamp(0.0, 2.0) as f32,
        _ => 0.0,
    }
}

/// A history graph in `r`: one column per sample from the right (30 s at four a second), filled
/// under the line, slid left by `shift` samples with the newest value carried to the right
/// edge; the full scale's line when it is not 1 (speed above real time).
fn graph_in(ui: &Ui, r: Rect, v: &[f32], max: f32, c: Color32, shift: f32) {
    let p = ui.painter().with_clip_rect(r.intersect(ui.clip_rect()));
    p.rect_filled(
        r,
        CornerRadius::same(super::GRAPH_RADIUS),
        rgb(pal::GRAPH_BG),
    );
    let n = (crate::metrics::HISTORY_S * crate::metrics::HISTORY_HZ) as f32;
    let col = r.width() / n;
    let max = max.max(1e-6);
    let fill = c.gamma_multiply(0.27);
    let height = |val: f32| (val / max).clamp(0.0, 1.0) * (r.height() - 1.0);
    let right = r.right() - shift * col;
    let mut pts = Vec::new();
    if let Some(&newest) = v.last() {
        // the newest value from its column to the edge, until the next sample comes
        let h = height(newest);
        if shift > 0.0 && h > 0.0 {
            p.rect_filled(
                Rect::from_min_max(
                    egui::pos2(right, r.bottom() - h),
                    egui::pos2(r.right(), r.bottom()),
                ),
                CornerRadius::ZERO,
                fill,
            );
        }
        pts.push(egui::pos2(r.right(), r.bottom() - h - 0.5));
    }
    for (i, val) in v.iter().rev().enumerate() {
        let x1 = right - i as f32 * col;
        let x0 = x1 - col;
        if x1 <= r.left() {
            break;
        }
        let h = height(*val);
        if h > 0.0 {
            p.rect_filled(
                Rect::from_min_max(
                    egui::pos2(x0.max(r.left()), r.bottom() - h),
                    egui::pos2(x1, r.bottom()),
                ),
                CornerRadius::ZERO,
                fill,
            );
        }
        pts.push(egui::pos2(x1 - col / 2.0, r.bottom() - h - 0.5));
    }
    if pts.len() > 1 {
        p.add(egui::Shape::line(pts, Stroke::new(1.0, c)));
    }
    if (max - 1.0).abs() > 1e-3 {
        let y = r.bottom() - (r.height() - 1.0) / max;
        p.hline(
            r.x_range(),
            y,
            Stroke::new(1.0, rgb(pal::TEXT).gamma_multiply(0.25)),
        );
    }
}

/// A level's text: `−12.3` dBFS, `−∞` at the meter's floor.
fn db_text(v: f32) -> String {
    if v <= crate::meter::FLOOR_DB {
        "−∞".into()
    } else {
        format!("{v:.1}").replace('-', "−")
    }
}

/// An audio level: the label, a bar from [`LEVEL_FLOOR_DB`] to 0 dBFS with the average filled
/// (green, amber once the peak is above -6, red above -1), the peak a line and the held peak an
/// amber one, a red box at the end while the clip indicator is lit, and the peak's figure.
fn level(ui: &mut Ui, mt: &Metric, label: &str, l: &Level, needles: &Level) {
    let (r, resp) = row_rect(ui, mt.row + 6.0 * mt.s, Sense::hover());
    let font = values(mt.px);
    let p = ui.painter();
    let dim = rgb(pal::DIM);
    let lg = line(ui, label, FontId::proportional(mt.px), dim, r.width());
    p.galley(egui::pos2(r.left(), text_y(r, &lg)), lg, dim);
    let v = format!("{} dB", db_text(l.peak_db));
    let tip = level_text(l);
    let l = needles;
    let vg = line(ui, &v, font.clone(), rgb(pal::TEXT), r.width());
    p.galley(
        egui::pos2(r.right() - vg.size().x, text_y(r, &vg)),
        vg,
        rgb(pal::TEXT),
    );
    // room for the widest figure, so the bar does not move as it changes
    let room = line(ui, "−88.8 dB", font, Color32::WHITE, f32::INFINITY)
        .size()
        .x;
    let bx = r.left() + 22.0 * mt.s;
    let bw = (r.right() - room - 8.0 * mt.s - bx).max(1.0);
    let bh = (8.0 * mt.s).round();
    let bar = Rect::from_min_size(egui::pos2(bx, r.center().y - bh / 2.0), egui::vec2(bw, bh));
    level_bar(ui, bar, mt.s, l, pal::GRAPH_BG);
    resp.on_hover_text(tip);
}

/// What the figures of a level say.
pub(super) fn level_text(l: &Level) -> String {
    let (peak, avg) = (db_text(l.peak_db), db_text(l.rms_db));
    format!("Peak {peak} dB, average {avg} dB")
}

/// A level's bar in all of `bar`, on `ground`.
pub(super) fn level_bar(ui: &Ui, bar: Rect, s: f32, l: &Level, ground: u32) {
    let p = ui.painter();
    let (bw, bh) = (bar.width(), bar.height());
    p.rect_filled(bar, CornerRadius::same(2), rgb(ground));
    let at = |db: f32| ((db - LEVEL_FLOOR_DB) / -LEVEL_FLOOR_DB).clamp(0.0, 1.0) * bw;
    let color = if l.peak_db > -1.0 {
        pal::RED
    } else if l.peak_db > -6.0 {
        pal::AMBER
    } else {
        pal::GREEN
    };
    let rms = at(l.rms_db);
    if rms > 0.0 {
        p.rect_filled(
            Rect::from_min_size(bar.min, egui::vec2(rms, bh)),
            CornerRadius::ZERO,
            rgb(color).gamma_multiply(0.8),
        );
    }
    let lw = s.max(1.0);
    for (x, c) in [(at(l.peak_db), pal::TEXT), (at(l.hold_db), pal::AMBER)] {
        if x > 0.0 {
            p.rect_filled(
                Rect::from_min_size(
                    egui::pos2(bar.left() + x.min(bw) - lw.min(x), bar.top()),
                    egui::vec2(lw, bh),
                ),
                CornerRadius::ZERO,
                rgb(c),
            );
        }
    }
    if l.clip {
        let cw = bh.min(bw);
        p.rect_filled(
            Rect::from_min_size(egui::pos2(bar.right() - cw, bar.top()), egui::vec2(cw, bh)),
            CornerRadius::ZERO,
            rgb(pal::RED_FILL),
        );
    }
}

/// The audio trace: per column the span of each channel's samples in it (left blue, right
/// amber) and the zero line.
fn scope(ui: &mut Ui, mt: &Metric, frames: &[[f32; 2]]) -> egui::Response {
    let h = (44.0 * mt.s).round();
    let (r, resp) = row_rect(ui, h + 8.0 * mt.s, Sense::click());
    let r = r.with_min_y(r.bottom() - h);
    let p = ui.painter();
    p.rect_filled(
        r,
        CornerRadius::same(super::GRAPH_RADIUS),
        rgb(pal::GRAPH_BG),
    );
    p.hline(
        r.x_range(),
        r.center().y,
        Stroke::new(1.0, rgb(pal::DIM).gamma_multiply(0.3)),
    );
    if frames.is_empty() {
        return resp;
    }
    let cols = (r.width() / mt.s.max(0.5)).floor().max(1.0) as usize;
    let y = |v: f32| r.top() + (1.0 - v.clamp(-1.0, 1.0)) / 2.0 * (h - 1.0);
    for (ch, c) in [(1, pal::GRAPH_LINE_2), (0, pal::GRAPH_LINE)] {
        for col in 0..cols {
            let a = col * frames.len() / cols;
            let b = ((col + 1) * frames.len() / cols).max(a + 1);
            let span = &frames[a.min(frames.len() - 1)..b.min(frames.len())];
            let (lo, hi) = span.iter().fold((f32::MAX, f32::MIN), |(lo, hi), s| {
                (lo.min(s[ch]), hi.max(s[ch]))
            });
            let x = r.left() + col as f32 * r.width() / cols as f32;
            p.rect_filled(
                Rect::from_min_max(egui::pos2(x, y(hi)), egui::pos2(x + mt.s, y(lo) + 1.0)),
                CornerRadius::ZERO,
                rgb(c),
            );
        }
    }
    resp
}

/// The spectrum analyser in the trace's place: one bar a band (`crate::spectrum`, low to high
/// frequency), from the spectrum's floor to 0 dB, coloured as the level bars are (green, amber
/// above -6 dB, red above -1), the held peak an amber line; faint lines at -24 and -48 dB.
fn spectrum(ui: &mut Ui, mt: &Metric, m: Option<&MeterView>) -> egui::Response {
    use crate::spectrum::{BANDS, FLOOR_DB as SF};
    let h = (44.0 * mt.s).round();
    let (r, resp) = row_rect(ui, h + 8.0 * mt.s, Sense::click());
    let r = r.with_min_y(r.bottom() - h);
    let p = ui.painter();
    p.rect_filled(
        r,
        CornerRadius::same(super::GRAPH_RADIUS),
        rgb(pal::GRAPH_BG),
    );
    let frac = |db: f32| ((db - SF) / -SF).clamp(0.0, 1.0);
    let y = |db: f32| r.bottom() - frac(db) * h;
    for g in [-24.0, -48.0] {
        p.hline(
            r.x_range(),
            y(g).round() + 0.5,
            Stroke::new(1.0, rgb(pal::DIM).gamma_multiply(0.18)),
        );
    }
    let Some(m) = m else { return resp };
    let gap = mt.s.max(1.0);
    let bw = ((r.width() - gap * (BANDS as f32 - 1.0)) / BANDS as f32).max(1.0);
    for i in 0..BANDS {
        let x = r.left() + i as f32 * (bw + gap);
        let v = m.bands[i];
        let mut lo = SF;
        for (top, c) in [(-6.0, pal::GREEN), (-1.0, pal::AMBER), (0.0, pal::RED)] {
            let hi = v.min(top);
            if hi > lo {
                p.rect_filled(
                    Rect::from_x_y_ranges(x..=x + bw, y(hi)..=y(lo)),
                    CornerRadius::ZERO,
                    rgb(c).gamma_multiply(0.8),
                );
            }
            lo = lo.max(top);
        }
        let hold = m.band_holds[i];
        if hold > SF {
            let hy = y(hold).min(r.bottom() - gap);
            p.rect_filled(
                Rect::from_min_size(egui::pos2(x, hy), egui::vec2(bw, gap)),
                CornerRadius::ZERO,
                rgb(pal::AMBER),
            );
        }
    }
    resp
}

/// Names and values in fixed-width cells: `R0 00000000  R1 00000001`.
fn cells_row(ui: &mut Ui, mt: &Metric, cells: &[(String, String)]) {
    let (r, _) = row_rect(ui, mt.row, Sense::hover());
    let font = FontId::monospace(mt.mono);
    let mut job = LayoutJob::default();
    for (i, (l, v)) in cells.iter().enumerate() {
        let gap = if i > 0 { "  " } else { "" };
        let mut put = |t: String, c: u32| {
            job.append(&t, 0.0, TextFormat::simple(font.clone(), rgb(c)));
        };
        put(format!("{gap}{l} "), pal::DIM);
        put(v.clone(), pal::TEXT);
    }
    job.wrap = egui::text::TextWrapping::truncate_at_width(r.width());
    let g = ui.painter().layout_job(job);
    let at = egui::pos2(r.left(), text_y(r, &g));
    ui.painter().galley(at, g, rgb(pal::TEXT));
}

/// A disassembly line: the marks (`*` a breakpoint, red; `>` the pc, its line highlighted),
/// the address, the instruction, in the code font.
fn asm(ui: &mut Ui, mt: &Metric, mark: &str, addr: &str, insn: &str, c: Color32) {
    let (r, resp) = row_rect(ui, mt.row, Sense::hover());
    if mark.contains('>') {
        ui.painter()
            .rect_filled(r, CornerRadius::same(3), rgb(pal::PRESS));
    }
    let font = FontId::monospace(mt.mono);
    let mut job = LayoutJob::default();
    for ch in mark.chars() {
        let col = if ch == '*' { pal::RED } else { pal::LINK };
        job.append(
            &ch.to_string(),
            0.0,
            TextFormat::simple(font.clone(), rgb(col)),
        );
    }
    job.append(" ", 0.0, TextFormat::simple(font.clone(), c));
    job.append(addr, 0.0, TextFormat::simple(font.clone(), rgb(pal::DIM)));
    job.append("  ", 0.0, TextFormat::simple(font.clone(), c));
    job.append(insn, 0.0, TextFormat::simple(font, c));
    job.wrap = egui::text::TextWrapping {
        max_width: r.width(),
        max_rows: 1,
        break_anywhere: true,
        overflow_character: Some('…'),
    };
    let g = ui.painter().layout_job(job);
    let elided = g.elided;
    ui.painter()
        .galley(egui::pos2(r.left(), text_y(r, &g)), g, c);
    if elided {
        resp.on_hover_text(format!("{addr}  {insn}"));
    }
}

fn mono(ui: &mut Ui, mt: &Metric, t: &str, c: Color32) {
    let (r, _) = row_rect(ui, mt.row, Sense::hover());
    let g = line(ui, t, FontId::monospace(mt.mono), c, r.width());
    ui.painter()
        .galley(egui::pos2(r.left(), text_y(r, &g)), g, c);
}

/// The Timeline: a strip from the oldest checkpoint to now, each checkpoint a grey tick, each
/// stop a red one, now a white line; the oldest time, the counts and now under it. Clickable.
fn timeline(ui: &mut Ui, mt: &Metric, t: &crate::rewind::Timeline) -> egui::Response {
    let h = (10.0 * mt.s).round();
    let (r, resp) = row_rect(ui, h + 3.0 * mt.s + mt.row, Sense::click());
    let strip = Rect::from_min_size(r.min + egui::vec2(0.0, mt.s), egui::vec2(r.width(), h));
    let p = ui.painter();
    p.rect_filled(strip, CornerRadius::ZERO, rgb(pal::GRAPH_BG));
    let u = mt.s.max(1.0);
    let x = |ns: u64| strip.left() + t.fraction(ns) * (strip.width() - u);
    for &c in &t.checkpoints {
        p.rect_filled(
            Rect::from_min_size(egui::pos2(x(c), strip.top()), egui::vec2(u, h)),
            CornerRadius::ZERO,
            rgb(pal::DIM),
        );
    }
    for &(ns, _) in &t.hits {
        p.rect_filled(
            Rect::from_min_size(
                egui::pos2(x(ns) - u / 2.0, strip.top() + h / 4.0),
                egui::vec2(2.0 * u, h / 2.0),
            ),
            CornerRadius::ZERO,
            rgb(pal::RED),
        );
    }
    let now = x(t.now_ns).min(strip.right() - 2.0 * u);
    p.rect_filled(
        Rect::from_min_size(
            egui::pos2(now, strip.top() - u),
            egui::vec2(2.0 * u, h + 2.0 * u),
        ),
        CornerRadius::ZERO,
        rgb(pal::TEXT),
    );
    let y = strip.bottom() + 2.0 * mt.s + mt.row / 2.0;
    let (a, _) = t.span();
    let font = values(mt.px);
    p.text(
        egui::pos2(r.left(), y),
        Align2::LEFT_CENTER,
        format!("{:.3} s", a as f64 / 1e9),
        font.clone(),
        rgb(pal::DIM),
    );
    let stops = match t.hits.len() {
        0 => String::new(),
        1 => "1 stop   ".into(),
        n => format!("{n} stops   "),
    };
    p.text(
        egui::pos2(r.right(), y),
        Align2::RIGHT_CENTER,
        format!(
            "{stops}{} checkpoint{}   now {:.3} s",
            t.checkpoints.len(),
            if t.checkpoints.len() == 1 { "" } else { "s" },
            t.now_ns as f64 / 1e9
        ),
        font,
        rgb(pal::TEXT),
    );
    resp.on_hover_text("Click to go back to that time (or to a stop)")
}

/// How tall a table's row of text is, with the room to the next (for fitting a list to the
/// panel).
pub fn table_row(mt: &Metric) -> f32 {
    mt.row + 6.0 * mt.s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui::soft;
    use crate::theme::shade;

    /// `rows` drawn alone in a 400 x 200 point panel at density 1: the picture and where
    /// each row went.
    fn draw(rows: &[Row]) -> (Vec<u32>, Vec<Rect>) {
        draw_live(rows, Live::default())
    }

    /// [`draw`] with the panel's live parts.
    fn draw_live(rows: &[Row], live: Live) -> (Vec<u32>, Vec<Rect>) {
        let ctx = egui::Context::default();
        ctx.set_fonts(crate::gui::fonts());
        crate::gui::style(&ctx, 1);
        let mut p = soft::Painter::new();
        let mut rects = Vec::new();
        let (_, _, px) = soft::render(&ctx, &mut p, (400.0, 200.0), 1.0, Vec::new(), |ui| {
            rects.clear();
            egui::CentralPanel::no_frame().show(ui, |ui| {
                for r in rows {
                    let top = ui.cursor().top();
                    self::rows(ui, std::slice::from_ref(r), live, &mut Vec::new());
                    rects.push(Rect::from_x_y_ranges(
                        ui.max_rect().x_range(),
                        top..=ui.cursor().top(),
                    ));
                }
            });
        });
        (px, rects)
    }

    fn at(px: &[u32], x: f32, y: f32) -> u32 {
        px[y as usize * 400 + x as usize]
    }

    #[test]
    fn the_graphs_slide_with_the_time_since_their_newest_sample() {
        // the history's rate: four samples a second; held at two; still without the times
        assert_eq!(graph_shift(Some(10.0), Some(10.125)), 0.5);
        assert_eq!(graph_shift(Some(10.0), Some(10.0)), 0.0);
        assert_eq!(graph_shift(Some(10.0), Some(9.0)), 0.0, "a clock behind");
        assert_eq!(graph_shift(Some(10.0), Some(20.0)), 2.0);
        assert_eq!(graph_shift(None, Some(10.0)), 0.0);
        assert_eq!(graph_shift(Some(10.0), None), 0.0);
        // a full sample then an empty one, the newest: 400 points over 120 samples, so the
        // full one's column is 393..397 standing still, 388..392 a sample and a half on
        let probe = |now: Option<f64>, x: f32| {
            let ctx = egui::Context::default();
            let mut p = soft::Painter::new();
            let (_, _, px) = soft::render(&ctx, &mut p, (400.0, 30.0), 1.0, Vec::new(), |ui| {
                let all = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 30.0));
                let shift = graph_shift(Some(10.0), now);
                graph_in(ui, all, &[1.0, 0.0], 1.0, rgb(0x00ff00), shift);
            });
            at(&px, x, 15.0)
        };
        let bg = probe(None, 200.0);
        assert_ne!(probe(None, 395.0), bg, "the full sample, still");
        assert_eq!(probe(None, 390.0), bg);
        assert_ne!(probe(Some(10.375), 390.0), bg, "slid a sample and a half");
        assert_eq!(
            probe(Some(10.375), 395.0),
            bg,
            "the empty newest, carried to the edge"
        );
    }

    /// As many sections side by side as fit, and what is left shared out up to each one's most.
    #[test]
    fn the_sections_stand_side_by_side_as_far_as_they_fit() {
        // the OP-XY's: Processor, Where the time goes, Memory written, Audio
        let four = [(300.0, 0.0), (250.0, 0.0), (250.0, 0.0), (180.0, 320.0)];
        let of = |room: f32| -> Vec<usize> {
            let lines = lines_of(&four, room, 36.0);
            for l in &lines {
                let w = l.iter().sum::<f32>() + 36.0 * (l.len() - 1) as f32;
                assert!(w <= room + 0.5, "{room}: {l:?}");
            }
            lines.iter().map(Vec::len).collect()
        };
        assert_eq!(of(1216.0), [4]);
        assert_eq!(of(1088.0), [4], "to the point");
        assert_eq!(of(1080.0), [3, 1]);
        assert_eq!(of(800.0), [2, 2]);
        assert_eq!(of(400.0), [1, 1, 1, 1]);
        assert_eq!(of(120.0), [1, 1, 1, 1], "narrower than any");
        // the room left over goes to all alike, but for the one with a most
        assert_eq!(
            lines_of(&four, 1128.0, 36.0),
            [[310.0, 260.0, 260.0, 190.0]]
        );
        let wide = &lines_of(&four, 2088.0, 36.0)[0];
        assert_eq!(wide[3], 320.0);
        let sum = wide.iter().sum::<f32>() + 3.0 * 36.0;
        assert!((sum - 2088.0).abs() < 0.5, "{wide:?}");
        assert!((wide[1] - wide[2]).abs() < 0.01 && (wide[0] - wide[1] - 50.0).abs() < 0.01);
    }

    #[test]
    fn the_level_bar_shows_the_clip_box_red() {
        let l = Level {
            peak_db: 0.0,
            rms_db: -3.0,
            hold_db: 0.0,
            clip: true,
        };
        let quiet = Level {
            clip: false,
            peak_db: -30.0,
            rms_db: -33.0,
            hold_db: -30.0,
        };
        let (px, r) = draw(&[Row::Level("L".into(), l), Row::Level("R".into(), quiet)]);
        let red = |r: Rect| {
            let mut n = 0;
            for y in r.top() as usize..r.bottom() as usize {
                for x in 0..400 {
                    if px[y * 400 + x] == shade(pal::RED_FILL) {
                        n += 1;
                    }
                }
            }
            n
        };
        assert!(red(r[0]) > 20, "the clip box: {}", red(r[0]));
        assert_eq!(red(r[1]), 0, "no clip, no red");
    }

    #[test]
    fn the_timeline_draws_its_stops_and_now() {
        use crate::rewind::Timeline;
        let t = Timeline {
            checkpoints: vec![1_000_000_000, 1_500_000_000, 2_000_000_000],
            hits: vec![(1_250_000_000, 7), (1_900_000_000, 9)],
            now_ns: 2_200_000_000,
        };
        let (px, r) = draw(&[Row::Timeline(t.clone())]);
        let strip = r[0];
        let w = strip.width();
        let y = strip.top() + 6.0;
        let x = |ns: u64| strip.left() + t.fraction(ns) * (w - 1.0) + 0.5;
        assert_eq!(at(&px, x(1_250_000_000), y), shade(pal::RED));
        assert_eq!(at(&px, x(1_500_000_000), y), shade(pal::DIM));
        assert_eq!(at(&px, x(2_200_000_000) - 1.0, y), shade(pal::TEXT));
        assert_eq!(at(&px, x(1_700_000_000), y), shade(pal::GRAPH_BG));
    }

    #[test]
    fn long_text_is_cut_to_the_room() {
        let ctx = egui::Context::default();
        ctx.set_fonts(crate::gui::fonts());
        crate::gui::style(&ctx, 1);
        ctx.run_ui(Default::default(), |ui| {
            let g = line(
                ui,
                "abcdefghijklmnopqrstuvwxyz",
                values(11.5),
                Color32::WHITE,
                60.0,
            );
            assert!(g.elided && g.size().x <= 60.5, "{}", g.size().x);
            let g = line(ui, "fn", values(11.5), Color32::WHITE, 60.0);
            assert!(!g.elided);
        })
        .textures_delta
        .clear();
    }

    /// A meter that heard a 1 kHz sine at -6 dBFS in both channels.
    fn heard_a_tone() -> MeterView {
        let tone: Vec<[f32; 2]> = (0..crate::meter::SCOPE_FRAMES)
            .map(|i| {
                let v = 0.5 * (std::f32::consts::TAU * 1000.0 * i as f32 / 48_000.0).sin();
                [v, v]
            })
            .collect();
        let mut m = MeterView::new();
        m.add(crate::meter::Meter {
            frames: tone.len() as u64,
            peak: [0.5; 2],
            sum_sq: [0.125 * tone.len() as f64; 2],
            rate: 48_000,
            scope: tone,
            ..Default::default()
        });
        m.refresh(0.0);
        m
    }

    #[test]
    fn the_spectrum_shows_a_tone_in_its_band_with_the_hold() {
        use crate::spectrum::{band_edges, BANDS};
        let m = heard_a_tone();
        let ctx = egui::Context::default();
        ctx.set_fonts(crate::gui::fonts());
        crate::gui::style(&ctx, 1);
        let mut p = soft::Painter::new();
        let mut rect = Rect::NOTHING;
        let (_, _, px) = soft::render(&ctx, &mut p, (400.0, 200.0), 1.0, Vec::new(), |ui| {
            egui::CentralPanel::no_frame().show(ui, |ui| {
                let top = ui.cursor().min;
                let live = Live {
                    meter: Some(&m),
                    audio_view: AudioView::Spectrum,
                    now_s: None,
                    more: false,
                };
                rows(ui, &[Row::Scope(Vec::new())], live, &mut Vec::new());
                rect = Rect::from_min_size(top, egui::vec2(ui.max_rect().width(), 52.0));
            });
        });
        let band = (0..BANDS)
            .find(|&i| (band_edges(i).0..band_edges(i).1).contains(&1000.0))
            .unwrap();
        let bw = (rect.width() - (BANDS as f32 - 1.0)) / BANDS as f32;
        let x = |i: usize| (rect.left() + i as f32 * (bw + 1.0) + bw / 2.0) as usize;
        let column = |i: usize| -> Vec<u32> {
            (rect.top() as usize..rect.bottom() as usize)
                .map(|y| px[y * 400 + x(i)])
                .collect()
        };
        let tone = column(band);
        let green =
            |c: u32| (c >> 8 & 0xff) > (c >> 16 & 0xff) + 40 && (c >> 8 & 0xff) > (c & 0xff) + 40;
        let lit = tone.iter().filter(|&&c| green(c)).count();
        // -6 dB of a 72 dB scale: nine tenths of the 44-point height, less the hold's line
        assert!(lit >= 36, "{lit} green pixels in the tone's band");
        assert!(tone.contains(&shade(pal::AMBER)), "the hold's line");
        assert!(!tone.contains(&shade(pal::RED)), "below -1 dB: no red");
        // far from the tone, nothing
        let quiet = column(0);
        assert_eq!(quiet.iter().filter(|&&c| green(c)).count(), 0);
    }

    #[test]
    fn a_click_on_the_trace_asks_for_the_other_view() {
        use egui_kittest::Harness;
        struct S {
            view: AudioView,
            rect: Rect,
            out: Vec<PanelEvent>,
        }
        let mut h = Harness::builder()
            .with_size(egui::vec2(400.0, 200.0))
            .with_context_setup(|ctx| {
                ctx.set_fonts(crate::gui::fonts());
                crate::gui::style(ctx, 1);
            })
            .build_ui_state(
                |ui, s: &mut S| {
                    egui::CentralPanel::no_frame().show(ui, |ui| {
                        let top = ui.cursor().min;
                        let live = Live {
                            meter: None,
                            audio_view: s.view,
                            now_s: None,
                            more: false,
                        };
                        rows(ui, &[Row::Scope(Vec::new())], live, &mut s.out);
                        s.rect = Rect::from_min_size(top, egui::vec2(100.0, 30.0));
                    });
                },
                S {
                    view: AudioView::Waveform,
                    rect: Rect::NOTHING,
                    out: Vec::new(),
                },
            );
        h.run();
        for view in [AudioView::Waveform, AudioView::Spectrum] {
            h.state_mut().view = view;
            h.run();
            let at = h.state().rect.center();
            h.hover_at(at);
            h.run();
            h.drag_at(at);
            h.run();
            h.drop_at(at);
            h.run();
            assert_eq!(
                std::mem::take(&mut h.state_mut().out),
                vec![PanelEvent::AudioView(view.other())]
            );
        }
    }

    #[test]
    fn the_level_bar_draws_the_live_needles_and_the_models_figures() {
        // the model's figures say -30, the live needles 0 with the clip lit: the bar is the
        // live one (red clip box), the text the model's
        let m = {
            let mut m = MeterView::new();
            m.add(crate::meter::Meter {
                frames: 10,
                peak: [1.0, 1.0],
                sum_sq: [10.0, 10.0],
                clipped: [1, 1],
                rate: 48_000,
                scope: Vec::new(),
            });
            m.refresh(0.0);
            m
        };
        let quiet = Level {
            clip: false,
            peak_db: -30.0,
            rms_db: -33.0,
            hold_db: -30.0,
        };
        let ctx = egui::Context::default();
        ctx.set_fonts(crate::gui::fonts());
        crate::gui::style(&ctx, 1);
        let mut p = soft::Painter::new();
        let (_, _, px) = soft::render(&ctx, &mut p, (400.0, 40.0), 1.0, Vec::new(), |ui| {
            egui::CentralPanel::no_frame().show(ui, |ui| {
                let live = Live {
                    meter: Some(&m),
                    audio_view: AudioView::Waveform,
                    now_s: None,
                    more: false,
                };
                rows(ui, &[Row::Level("L".into(), quiet)], live, &mut Vec::new());
            });
        });
        let red = shade(pal::RED_FILL);
        assert!(px.iter().filter(|&&c| c == red).count() > 20);
    }
}
