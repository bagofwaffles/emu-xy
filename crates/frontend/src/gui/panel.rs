//! The panel model (`crate::ui::Section`, `crate::ui::Row`) drawn with egui: each section a
//! collapsing header, sections marked `beside` in columns with the one before, and each row as
//! its kind asks. The model is what the tests of the panel's content check (`ui::tests`); this
//! is only how it looks, and what a click on it asks for ([`PanelEvent`]).
//!
//! Rows of text are drawn one line each, the label at the left and the value at the right in
//! the values font (tabular figures: `crate::gui::VALUES`), cut with "…" when they do not fit,
//! the whole text in a tooltip then. Graphs, level bars, the audio trace and the Timeline are
//! painted; buttons are egui buttons.

use eframe::egui::{
    self, text::LayoutJob, Align2, Color32, CornerRadius, FontId, Rect, Sense, Stroke, TextFormat,
    Ui,
};

use super::{rgb, values};
use crate::meter::{Level, MeterView};
use crate::settings::AudioView;
use crate::ui::{palette as pal, PanelButton, Row, Section, LEVEL_FLOOR_DB};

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
    /// Row `row` of the key editor's list, at `fx` of its width.
    ListEntry { row: usize, fx: f32 },
    /// A click on the audio trace or spectrum: show this view instead.
    AudioView(AudioView),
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
    /// The metric of `ui`'s style ([`crate::gui::style`]: text 11.5 points times the UI scale).
    pub fn of(ui: &Ui) -> Metric {
        let px = egui::TextStyle::Body.resolve(ui.style()).size;
        let mono = egui::TextStyle::Monospace.resolve(ui.style()).size;
        let s = px / 11.5;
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

/// Draw `sections`; clicks go to `out`. `salt` keeps the headers' state apart between tabs.
pub fn sections(
    ui: &mut Ui,
    sections: &[Section],
    salt: &str,
    live: Live,
    out: &mut Vec<PanelEvent>,
) {
    let mut i = 0;
    while i < sections.len() {
        let n = 1 + sections[i + 1..].iter().take_while(|s| s.beside).count();
        let band = &sections[i..i + n];
        if n == 1 {
            section(ui, &band[0], salt, live, out);
        } else {
            ui.columns(n, |cols| {
                for (c, s) in cols.iter_mut().zip(band) {
                    section(c, s, salt, live, out);
                }
            });
        }
        i += n;
    }
}

/// `sections` in `n` columns side by side (the panel under the face is wide): the bands of
/// [`sections`] (a section and those drawn beside it) kept whole and in order, cut into `n`
/// runs of about the same number of rows.
pub fn sections_in_columns(
    ui: &mut Ui,
    sections: &[Section],
    n: usize,
    salt: &str,
    live: Live,
    out: &mut Vec<PanelEvent>,
) {
    let runs = split_runs(sections, n);
    if runs.len() <= 1 {
        self::sections(ui, sections, salt, live, out);
        return;
    }
    ui.columns(runs.len(), |cols| {
        for (c, r) in cols.iter_mut().zip(&runs) {
            self::sections(c, &sections[r.clone()], salt, live, out);
        }
    });
}

/// The rows a section takes: its header, and its rows (a row of columns, its longest column;
/// a folded section, the header only). A CPU's "where" list counts as its least,
/// [`crate::ui::WHERE_MIN`] rows: it grows to fill the room the columns leave, so counting all
/// of it would put the sections after it into another column, and the list grow again.
fn weight(s: &Section) -> usize {
    fn rows(r: &[Row]) -> usize {
        let list = r
            .iter()
            .filter(|r| match r {
                Row::Where(..) => true,
                Row::Text(t, _) => t.is_empty(),
                _ => false,
            })
            .count();
        let others: usize = r
            .iter()
            .map(|r| match r {
                Row::Columns(c) => c.iter().map(|c| rows(c)).max().unwrap_or(0),
                Row::Where(..) => 0,
                Row::Text(t, _) if t.is_empty() => 0,
                _ => 1,
            })
            .sum();
        others + list.min(crate::ui::WHERE_MIN)
    }
    1 + if s.fold == Some(true) {
        0
    } else {
        rows(&s.rows)
    }
}

/// `sections` cut into at most `n` runs of whole bands, in order, each about as many rows as
/// the others: a band starts a new run when it would take the run so far more than half of
/// itself past its share (`total / n`), so the runs come out near their share either side,
/// or when the band before it holds a list that grows (a CPU's "where" list), which then fills
/// its column to the bottom.
pub fn split_runs(sections: &[Section], n: usize) -> Vec<std::ops::Range<usize>> {
    let mut bands = Vec::new();
    let mut i = 0;
    while i < sections.len() {
        let k = 1 + sections[i + 1..].iter().take_while(|s| s.beside).count();
        let w = sections[i..i + k].iter().map(weight).max().unwrap_or(0);
        let grows = sections[i..i + k].iter().any(|s| grows(&s.rows));
        bands.push((i..i + k, w, grows));
        i += k;
    }
    let total: usize = bands.iter().map(|b| b.1).sum();
    let n = n.max(1).min(bands.len().max(1));
    let share = total.div_ceil(n);
    let mut runs: Vec<std::ops::Range<usize>> = Vec::new();
    let mut acc = 0;
    // the run ends after a band whose list grows: the list fills the rest of that column
    let mut closed = false;
    for (r, w, g) in bands {
        let full = runs.len() == n;
        match runs.last_mut() {
            Some(last) if (!closed && 2 * acc + w <= 2 * share) || full => {
                last.end = r.end;
                acc += w;
            }
            _ => {
                runs.push(r);
                acc = w;
            }
        }
        closed = g;
    }
    runs
}

/// Whether `rows` hold a list that grows to fill its column: a CPU's "where" list, in the
/// cores' columns, its entries and the blank rows that pad it to its length (a blank row
/// elsewhere, such as Run's empty message, is not one).
fn grows(rows: &[Row]) -> bool {
    rows.iter().any(|r| match r {
        Row::Columns(c) => c.iter().flatten().any(|r| match r {
            Row::Where(..) => true,
            Row::Text(t, _) => t.is_empty(),
            _ => false,
        }),
        _ => false,
    })
}

/// The tab (its salt) whose sections are drawn on shading: the Monitors tab's groups (Run,
/// Audio, CPU, ...).
pub const SHADED: &str = "monitors";

/// One section: its header (a click folds a foldable one) and rows; on the Monitors tab
/// ([`SHADED`]) on its shading (`GROUP_BG`, the project's small corner radius).
pub fn section(ui: &mut Ui, s: &Section, salt: &str, live: Live, out: &mut Vec<PanelEvent>) {
    let title = egui::RichText::new(&s.title)
        .strong()
        .color(rgb(pal::WHITE));
    let mut h = egui::CollapsingHeader::new(title)
        .id_salt((salt, &s.title))
        .default_open(true);
    if let Some(folded) = s.fold {
        h = h.open(Some(!folded));
    }
    // on the Monitors tab each section on its own shading, the panel's background showing
    // between them; the other tabs' sections plain
    if salt != SHADED {
        let r = h.show_unindented(ui, |ui| rows(ui, &s.rows, &s.title, live, out));
        if s.fold.is_some() && r.header_response.clicked() {
            out.push(PanelEvent::Fold(s.title.clone()));
        }
        return;
    }
    let m = Metric::of(ui).s;
    let r = egui::Frame::new()
        .fill(rgb(pal::GROUP_BG))
        .corner_radius(CornerRadius::same(super::RADIUS))
        .inner_margin(egui::Margin::symmetric((5.0 * m) as i8, (3.0 * m) as i8))
        .outer_margin(egui::Margin {
            bottom: (4.0 * m) as i8,
            ..egui::Margin::ZERO
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            // the title on a strip of its own across the top of the shading, painted under it
            let strip = ui.painter().add(egui::Shape::Noop);
            let (mx, my) = ((5.0 * m).trunc(), (3.0 * m).trunc());
            // a little room between the title's strip and the first row
            let r = h.show_unindented(ui, |ui| {
                ui.add_space(4.0 * m);
                rows(ui, &s.rows, &s.title, live, out)
            });
            let hr = r.header_response.rect;
            let area = ui.min_rect();
            let rect = Rect::from_min_max(
                egui::pos2(area.left() - mx, hr.top() - my),
                egui::pos2(area.right() + mx, hr.bottom() + my / 2.0),
            );
            let cr = if r.body_returned.is_some() {
                CornerRadius {
                    nw: super::RADIUS,
                    ne: super::RADIUS,
                    ..CornerRadius::ZERO
                }
            } else {
                CornerRadius::same(super::RADIUS)
            };
            ui.painter().set(
                strip,
                egui::Shape::rect_filled(rect, cr, rgb(pal::TITLE_BG)),
            );
            r
        })
        .inner;
    if s.fold.is_some() && r.header_response.clicked() {
        out.push(PanelEvent::Fold(s.title.clone()));
    }
}

/// `rows` in the width there is.
pub fn rows(ui: &mut Ui, rows: &[Row], title: &str, live: Live, out: &mut Vec<PanelEvent>) {
    let mt = Metric::of(ui);
    let in_list = title == crate::keyedit::LIST_TITLE;
    for (i, r) in rows.iter().enumerate() {
        match r {
            Row::Kv(l, v, c) => kv(ui, &mt, l, v, rgb(*c)),
            Row::Where(name, at, v) => where_row(ui, &mt, name, at, v),
            Row::Text(t, c) => text(ui, &mt, t, rgb(*c)),
            Row::Head(t, v) => head(ui, &mt, t, v),
            Row::Graph(v, max, c, at) => {
                graph(ui, &mt, v, *max, rgb(*c), graph_shift(*at, live.now_s))
            }
            Row::Columns(cols) => {
                ui.columns(cols.len().max(1), |uis| {
                    for (u, c) in uis.iter_mut().zip(cols) {
                        self::rows(u, c, title, live, out);
                    }
                });
            }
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
                if r.on_hover_text(format!("click: the {}", other.name()))
                    .clicked()
                {
                    out.push(PanelEvent::AudioView(other));
                }
            }
            Row::Cells(cells) => {
                let r = cells_row(ui, &mt, cells, in_list);
                if in_list {
                    if let Some(p) = r.interact_pointer_pos().filter(|_| r.clicked()) {
                        let fx = ((p.x - r.rect.left()) / r.rect.width()).clamp(0.0, 1.0);
                        out.push(PanelEvent::ListEntry { row: i, fx });
                    }
                }
            }
            Row::Asm(mark, addr, insn, c) => asm(ui, &mt, mark, addr, insn, rgb(*c)),
            Row::Mono(t, c) => mono(ui, &mt, t, rgb(*c)),
            // the command line is the window's own text field (`crate::gui::window`)
            Row::Input(..) => {}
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
            Row::Buttons(bs) => {
                ui.add_space(2.0 * mt.s);
                ui.columns(bs.len().max(1), |uis| {
                    for (u, b) in uis.iter_mut().zip(bs) {
                        let w = u.available_width();
                        let mut btn = egui::Button::new(&b.label)
                            .min_size(egui::vec2(w, mt.row + 4.0 * mt.s))
                            .truncate();
                        if b.lit {
                            btn = btn.fill(rgb(pal::ACCENT));
                        }
                        let r = u.add_enabled(b.enabled, btn);
                        if r.clicked() {
                            out.push(PanelEvent::Button(b.what));
                        }
                    }
                });
                ui.add_space(2.0 * mt.s);
            }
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

/// The vertical position text of `size` sits at in `r`, centred.
fn text_y(r: Rect, g: &egui::Galley) -> f32 {
    r.center().y - g.size().y / 2.0
}

fn kv(ui: &mut Ui, mt: &Metric, l: &str, v: &str, c: Color32) {
    let (r, resp) = row_rect(ui, mt.row, Sense::hover());
    let vg = line(ui, v, values(mt.px), c, r.width() * 0.75);
    let lw = (r.width() - vg.size().x - mt.px * 0.6).max(0.0);
    let lg = line(ui, l, FontId::proportional(mt.px), rgb(pal::GREY), lw);
    let p = ui.painter();
    p.galley(
        egui::pos2(r.left(), text_y(r, &lg)),
        lg.clone(),
        rgb(pal::GREY),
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

fn where_row(ui: &mut Ui, mt: &Metric, name: &str, at: &str, v: &str) {
    let (r, resp) = row_rect(ui, mt.row, Sense::hover());
    let font = values(mt.px);
    let vg = line(ui, v, font.clone(), rgb(pal::WHITE), r.width());
    let room = (r.width() - vg.size().x - mt.px * 0.6).max(0.0);
    // the offset is kept whole and the name cut, unless not even the offset fits
    let tg = line(ui, at, font.clone(), rgb(pal::GREY), room);
    let ng = line(
        ui,
        name,
        font,
        rgb(pal::GREY),
        (room - tg.size().x).max(0.0),
    );
    let p = ui.painter();
    p.galley(
        egui::pos2(r.left(), text_y(r, &ng)),
        ng.clone(),
        rgb(pal::GREY),
    );
    p.galley(
        egui::pos2(r.left() + ng.size().x, text_y(r, &tg)),
        tg.clone(),
        rgb(pal::GREY),
    );
    p.galley(
        egui::pos2(r.right() - vg.size().x, text_y(r, &vg)),
        vg,
        rgb(pal::WHITE),
    );
    if ng.elided || tg.elided {
        resp.on_hover_text(format!("{name}{at}"));
    }
}

fn text(ui: &mut Ui, mt: &Metric, t: &str, c: Color32) {
    let (r, resp) = row_rect(ui, mt.row, Sense::hover());
    let g = line(ui, t, FontId::proportional(mt.px), c, r.width());
    ui.painter()
        .galley(egui::pos2(r.left(), text_y(r, &g)), g.clone(), c);
    if g.elided {
        resp.on_hover_text(t);
    }
}

fn head(ui: &mut Ui, mt: &Metric, t: &str, v: &str) {
    let (r, _) = row_rect(ui, mt.row, Sense::hover());
    let vg = line(ui, v, values(mt.px), rgb(pal::WHITE), r.width() * 0.7);
    let tg = line(
        ui,
        t,
        FontId::proportional(mt.px),
        rgb(pal::ACCENT),
        r.width() - vg.size().x - mt.px,
    );
    let p = ui.painter();
    p.galley(egui::pos2(r.left(), text_y(r, &tg)), tg, rgb(pal::ACCENT));
    p.galley(
        egui::pos2(r.right() - vg.size().x, text_y(r, &vg)),
        vg,
        rgb(pal::WHITE),
    );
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

/// A history graph: one column per sample from the right (30 s at four a second), filled
/// under the line, slid left by `shift` samples with the newest value carried to the right
/// edge; the full scale's line when it is not 1 (speed above real time).
fn graph(ui: &mut Ui, mt: &Metric, v: &[f32], max: f32, c: Color32, shift: f32) {
    let (r, _) = row_rect(ui, (22.0 * mt.s).round() + 3.0 * mt.s, Sense::hover());
    let r = Rect::from_min_size(r.min, egui::vec2(r.width(), (22.0 * mt.s).round()));
    let p = ui.painter().with_clip_rect(r.intersect(ui.clip_rect()));
    p.rect_filled(r, CornerRadius::ZERO, rgb(pal::GRAPH_BG));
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
            Stroke::new(1.0, rgb(pal::WHITE).gamma_multiply(0.25)),
        );
    }
}

/// A level's text: `-12.3` dBFS, `-inf` at the meter's floor.
fn db_text(v: f32) -> String {
    if v <= crate::meter::FLOOR_DB {
        "-inf".into()
    } else {
        format!("{v:.1}")
    }
}

/// An audio level: the label, a bar from [`LEVEL_FLOOR_DB`] to 0 dBFS with the RMS filled
/// (green, amber once the peak is above -6, red above -1), the peak a white line and the held
/// peak an amber one, a red box at the end while the clip indicator is lit, and the numbers.
fn level(ui: &mut Ui, mt: &Metric, label: &str, l: &Level, needles: &Level) {
    let (r, _) = row_rect(ui, mt.row, Sense::hover());
    let font = values(mt.px);
    let p = ui.painter();
    let lg = line(
        ui,
        label,
        FontId::proportional(mt.px),
        rgb(pal::GREY),
        r.width(),
    );
    p.galley(egui::pos2(r.left(), text_y(r, &lg)), lg, rgb(pal::GREY));
    let v = format!("{} {}", db_text(l.peak_db), db_text(l.rms_db));
    let l = needles;
    let vg = line(ui, &v, font.clone(), rgb(pal::WHITE), r.width());
    p.galley(
        egui::pos2(r.right() - vg.size().x, text_y(r, &vg)),
        vg,
        rgb(pal::WHITE),
    );
    // room for the widest numbers, so the bar does not move as they change
    let room = line(ui, "-88.8 -88.8", font, Color32::WHITE, f32::INFINITY)
        .size()
        .x;
    let bx = r.left() + mt.px * 1.4;
    let bw = (r.right() - room - mt.px * 0.8 - bx).max(1.0);
    let bh = (mt.row * 0.55).round();
    let bar = Rect::from_min_size(egui::pos2(bx, r.center().y - bh / 2.0), egui::vec2(bw, bh));
    p.rect_filled(bar, CornerRadius::ZERO, rgb(pal::GRAPH_BG));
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
    let lw = mt.s.max(1.0);
    for (x, c) in [(at(l.peak_db), pal::WHITE), (at(l.hold_db), pal::AMBER)] {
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
            rgb(pal::RED),
        );
    }
}

/// The audio trace: per column the span of each channel's samples in it (left blue, right
/// amber) and the zero line.
fn scope(ui: &mut Ui, mt: &Metric, frames: &[[f32; 2]]) -> egui::Response {
    let h = (30.0 * mt.s).round();
    let (r, resp) = row_rect(ui, h + 3.0 * mt.s, Sense::click());
    let r = Rect::from_min_size(r.min, egui::vec2(r.width(), h));
    let p = ui.painter();
    p.rect_filled(r, CornerRadius::ZERO, rgb(pal::GRAPH_BG));
    p.hline(
        r.x_range(),
        r.center().y,
        Stroke::new(1.0, Color32::WHITE.gamma_multiply(0.15)),
    );
    if frames.is_empty() {
        return resp;
    }
    let cols = (r.width() / mt.s.max(0.5)).floor().max(1.0) as usize;
    let y = |v: f32| r.top() + (1.0 - v.clamp(-1.0, 1.0)) / 2.0 * (h - 1.0);
    for (ch, c) in [(1, pal::AMBER), (0, pal::GRAPH_LINE)] {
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
    let h = (30.0 * mt.s).round();
    let (r, resp) = row_rect(ui, h + 3.0 * mt.s, Sense::click());
    let r = Rect::from_min_size(r.min, egui::vec2(r.width(), h));
    let p = ui.painter();
    p.rect_filled(r, CornerRadius::ZERO, rgb(pal::GRAPH_BG));
    let frac = |db: f32| ((db - SF) / -SF).clamp(0.0, 1.0);
    let y = |db: f32| r.bottom() - frac(db) * h;
    for g in [-24.0, -48.0] {
        p.hline(
            r.x_range(),
            y(g).round() + 0.5,
            Stroke::new(1.0, Color32::WHITE.gamma_multiply(0.08)),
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

/// Equal cells, each a label and a value at its right (the registers; the key editor's list,
/// clickable).
fn cells_row(ui: &mut Ui, mt: &Metric, cells: &[(String, String)], click: bool) -> egui::Response {
    let sense = if click {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (r, resp) = row_rect(ui, mt.row, sense);
    let n = cells.len().max(1) as f32;
    let gap = mt.px * 0.8;
    let cw = (r.width() - gap * (n - 1.0)) / n;
    if click && resp.hovered() {
        if let Some(p) = resp.hover_pos() {
            let i = (((p.x - r.left()) / r.width() * n) as usize).min(cells.len().max(1) - 1);
            let x = r.left() + i as f32 * (cw + gap);
            ui.painter().rect_filled(
                Rect::from_min_size(egui::pos2(x, r.top()), egui::vec2(cw, r.height())),
                CornerRadius::same(super::RADIUS),
                rgb(pal::HEAD),
            );
        }
    }
    let p = ui.painter();
    for (i, (l, v)) in cells.iter().enumerate() {
        let x = r.left() + i as f32 * (cw + gap);
        let vg = line(ui, v, values(mt.px), rgb(pal::WHITE), cw * 0.8);
        let lg = line(
            ui,
            l,
            FontId::proportional(mt.px),
            rgb(pal::GREY),
            cw - vg.size().x - mt.px * 0.3,
        );
        p.galley(egui::pos2(x, text_y(r, &lg)), lg, rgb(pal::GREY));
        p.galley(
            egui::pos2(x + cw - vg.size().x, text_y(r, &vg)),
            vg,
            rgb(pal::WHITE),
        );
    }
    resp
}

/// A disassembly line: the marks (`*` a breakpoint, red; `>` the pc, its line highlighted),
/// the address, the instruction, in the code font.
fn asm(ui: &mut Ui, mt: &Metric, mark: &str, addr: &str, insn: &str, c: Color32) {
    let (r, resp) = row_rect(ui, mt.row, Sense::hover());
    if mark.contains('>') {
        ui.painter()
            .rect_filled(r, CornerRadius::ZERO, rgb(pal::HEAD));
    }
    let font = FontId::monospace(mt.mono);
    let mut job = LayoutJob::default();
    for ch in mark.chars() {
        let col = if ch == '*' { pal::RED } else { pal::ACCENT };
        job.append(
            &ch.to_string(),
            0.0,
            TextFormat::simple(font.clone(), rgb(col)),
        );
    }
    job.append(" ", 0.0, TextFormat::simple(font.clone(), c));
    job.append(addr, 0.0, TextFormat::simple(font.clone(), rgb(pal::GREY)));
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
            rgb(pal::GREY),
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
        rgb(pal::WHITE),
    );
    let y = strip.bottom() + 2.0 * mt.s + mt.row / 2.0;
    let (a, _) = t.span();
    let font = values(mt.px);
    p.text(
        egui::pos2(r.left(), y),
        Align2::LEFT_CENTER,
        format!("{:.3} s", a as f64 / 1e9),
        font.clone(),
        rgb(pal::GREY),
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
        rgb(pal::WHITE),
    );
    resp.on_hover_text("click: back to that time (a stop: to the stop)")
}

/// The size a row of text takes at `mt` (for fitting lists to the panel).
pub fn row_height(mt: &Metric) -> f32 {
    mt.row
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui::soft;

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
        let (_, _, px) = soft::render(&ctx, &mut p, (400.0, 200.0), 1.0, |ui| {
            rects.clear();
            egui::CentralPanel::no_frame().show(ui, |ui| {
                for r in rows {
                    let top = ui.cursor().top();
                    self::rows(ui, std::slice::from_ref(r), "test", live, &mut Vec::new());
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
        let g = Row::Graph(vec![1.0, 0.0], 1.0, 0x00ff00, Some(10.0));
        let probe = |now: Option<f64>, x: f32| {
            let live = Live {
                now_s: now,
                ..Live::default()
            };
            let (px, rects) = draw_live(std::slice::from_ref(&g), live);
            at(&px, x, rects[0].top() + 15.0)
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

    #[test]
    fn the_columns_split_near_their_share_and_leave_the_where_list_out() {
        let sec = |t: &str, n: usize, beside: bool| Section {
            title: t.into(),
            rows: (0..n).map(|_| Row::Text("x".into(), 0)).collect(),
            beside,
            fold: None,
        };
        // the monitors' sizes: Run beside Audio, then Controls, Display, CPU, Memory, I/O,
        // Translator
        let mut core = sec("CPU", 6, false).rows;
        core.extend((0..20).map(|_| Row::Where("f".into(), "+0".into(), "1 %".into())));
        core.push(Row::Text(String::new(), 0));
        let mut cpu = sec("CPU", 1, false);
        cpu.rows.push(Row::Columns(vec![core.clone(), core]));
        // a blank row outside the cores' columns (Run's empty message) does not grow
        let mut run = sec("Run", 7, false);
        run.rows.push(Row::Text(String::new(), 0));
        assert!(!grows(&run.rows) && grows(&cpu.rows));
        assert_eq!(
            weight(&cpu),
            13,
            "the where list and its blanks count as 5 rows"
        );
        let s = vec![
            run,
            sec("Audio", 11, true),
            sec("Controls", 6, false),
            sec("Display", 3, false),
            cpu,
            sec("Memory", 8, false),
            sec("I/O", 7, false),
            sec("Translator", 6, false),
        ];
        // 60 rows, 20 a column: Run with Audio, and Controls; Display and CPU; Memory, I/O and
        // Translator
        assert_eq!(split_runs(&s, 3), [0..3, 3..5, 5..8]);
        assert_eq!(split_runs(&s, 2), [0..5, 5..8]);
        assert_eq!(split_runs(&s, 1), vec![0..8]);
        // never more runs than bands, and the last takes what is left
        assert_eq!(split_runs(&s[..2], 3), vec![0..2]);
        assert_eq!(split_runs(&s, 20).len(), 6);
        // the CPU's list ends its column: Memory, which would fit under it by rows, heads the
        // next one, above I/O
        let mut no_display = s.clone();
        no_display.remove(3);
        assert_eq!(split_runs(&no_display, 3), [0..3, 3..4, 4..7]);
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
                    if px[y * 400 + x] == pal::RED {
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
        assert_eq!(at(&px, x(1_250_000_000), y), pal::RED);
        assert_eq!(at(&px, x(1_500_000_000), y), pal::GREY);
        assert_eq!(at(&px, x(2_200_000_000) - 1.0, y), pal::WHITE);
        assert_eq!(at(&px, x(1_700_000_000), y), pal::GRAPH_BG);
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
        let (_, _, px) = soft::render(&ctx, &mut p, (400.0, 200.0), 1.0, |ui| {
            egui::CentralPanel::no_frame().show(ui, |ui| {
                let top = ui.cursor().min;
                let live = Live {
                    meter: Some(&m),
                    audio_view: AudioView::Spectrum,
                    now_s: None,
                };
                rows(
                    ui,
                    &[Row::Scope(Vec::new())],
                    "Audio",
                    live,
                    &mut Vec::new(),
                );
                rect = Rect::from_min_size(top, egui::vec2(ui.max_rect().width(), 30.0));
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
        // -6 dB of a 72 dB scale: nine tenths of the 30-point height, less the hold's line
        assert!(lit >= 24, "{lit} green pixels in the tone's band");
        assert!(tone.contains(&pal::AMBER), "the hold's line");
        assert!(!tone.contains(&pal::RED), "below -1 dB: no red");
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
                        };
                        rows(ui, &[Row::Scope(Vec::new())], "Audio", live, &mut s.out);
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
        let (_, _, px) = soft::render(&ctx, &mut p, (400.0, 40.0), 1.0, |ui| {
            egui::CentralPanel::no_frame().show(ui, |ui| {
                let live = Live {
                    meter: Some(&m),
                    audio_view: AudioView::Waveform,
                    now_s: None,
                };
                rows(
                    ui,
                    &[Row::Level("L".into(), quiet)],
                    "Audio",
                    live,
                    &mut Vec::new(),
                );
            });
        });
        assert!(px.iter().filter(|&&c| c == pal::RED).count() > 20);
    }
}
