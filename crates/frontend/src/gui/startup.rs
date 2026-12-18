//! The start-up card (`docs/frontend.md` "Start-up status"): while the emulator does long
//! start-up work (the translation ahead of time, a snapshot restored, the boot to the fast-start
//! mark and its save; [`crate::runner::Startup`] in the status), a card over the middle of the
//! column names the phase and what it is doing, with a bar (the phase's fraction where it is
//! measurable, a sliding segment where it is not) and the time the phase has taken. It takes no
//! input: the window stays usable under it, and it goes when the status has no phase.

use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText};

use super::{rgb, values};
use crate::runner::Startup;
use crate::ui::palette as pal;

/// The card's width at UI scale 1, points.
const CARD_W: f32 = 380.0;

/// When the window first saw each phase, for the card's elapsed time (the window's own clock:
/// the emulator sends the phase, not its age).
#[derive(Debug, Default)]
pub struct PhaseClock {
    seen: Option<(String, Instant)>,
}

impl PhaseClock {
    /// How long the phase in `s` has been shown (zero for a new phase); forgets it when `s` is
    /// `None`.
    pub fn elapsed(&mut self, s: Option<&Startup>, now: Instant) -> Duration {
        match s {
            None => {
                self.seen = None;
                Duration::ZERO
            }
            Some(s) => match &self.seen {
                Some((p, t)) if *p == s.phase => now.saturating_duration_since(*t),
                _ => {
                    self.seen = Some((s.phase.clone(), now));
                    Duration::ZERO
                }
            },
        }
    }
}

/// `d` as the card shows it: `0:07`, `1:23`.
pub fn clock(d: Duration) -> String {
    let s = d.as_secs();
    format!("{}:{:02}", s / 60, s % 60)
}

/// The bar's text: the percentage where the phase measures its progress.
pub fn bar_text(s: &Startup) -> String {
    match s.progress {
        Some(p) => format!("{} %", (p * 100.0).floor() as u32),
        None => "working".into(),
    }
}

/// How long reading the images may take before the card says why it could be waiting.
pub const SLOW_READ: Duration = Duration::from_secs(8);

/// The card's note for a phase that reads the images (building the board, restoring a
/// snapshot) and has taken `elapsed`: from [`SLOW_READ`] on, what the emulator may be waiting
/// for. On macOS the usual cause is the system's prompt for access to a folder or volume, which
/// blocks the read until the user answers it.
pub fn slow_note(phase: &str, elapsed: Duration) -> Option<&'static str> {
    let reads = phase == "Building the board" || phase.starts_with("Restoring");
    if !reads || elapsed < SLOW_READ {
        return None;
    }
    Some(if cfg!(target_os = "macos") {
        "Still reading the images. If macOS asked whether emu-xy may access files in a folder \
         or on a volume, answer that prompt (it may be behind this window): the emulator waits \
         for it. Images on an external disk, or in Desktop, Documents or Downloads, ask for it. \
         Quitting stops the emulator after 10 s."
    } else {
        "Still reading the images: a slow or network disk takes longer. Quitting stops the \
         emulator after 10 s."
    })
}

/// A bar without a measure: a segment sliding across, with the accessibility label `text`.
fn sliding(ui: &mut egui::Ui, w: f32, text: &str, fill: Color32) {
    let h = ui.spacing().interact_size.y * 0.6;
    let (r, resp) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::hover());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::ProgressIndicator, true, text));
    let p = ui.painter();
    let cr = egui::CornerRadius::same(super::RADIUS);
    p.rect_filled(r, cr, rgb(pal::GRAPH_BG));
    let t = ui.input(|i| i.time) as f32;
    let seg = w * 0.25;
    let x = (t * 0.6).fract() * (w + seg) - seg;
    let s = egui::Rect::from_min_max(
        egui::pos2(r.min.x + x.max(0.0), r.min.y),
        egui::pos2((r.min.x + x + seg).min(r.max.x), r.max.y),
    );
    if s.width() > 0.0 {
        p.rect_filled(s, cr, fill);
    }
    ui.ctx().request_repaint();
}

/// A card of width `w_pt` points (at UI scale 1) over the middle of `column`, its content drawn
/// by `add`; it takes no input.
fn card_frame(
    ctx: &egui::Context,
    column: egui::Rect,
    id: &str,
    w_pt: f32,
    scale: f32,
    add: impl FnOnce(&mut egui::Ui, f32),
) {
    if !column.is_positive() {
        return;
    }
    let w = (w_pt * scale).min(column.width() - 24.0).max(160.0);
    egui::Area::new(egui::Id::unique(id))
        .order(egui::Order::Foreground)
        .interactable(false)
        .pivot(egui::Align2::CENTER_CENTER)
        .fixed_pos(column.center())
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(rgb(pal::PANEL_BG).gamma_multiply(0.96))
                .stroke(egui::Stroke::new(1.0, rgb(pal::RULE)))
                .corner_radius(egui::CornerRadius::same(super::RADIUS))
                .inner_margin(egui::Margin::same((14.0 * scale) as i8))
                .shadow(egui::Shadow {
                    offset: [0, 4],
                    blur: 16,
                    spread: 0,
                    color: Color32::from_black_alpha(140),
                })
                .show(ui, |ui| {
                    ui.set_width(w);
                    ui.spacing_mut().item_spacing.y = 6.0 * scale;
                    add(ui, w);
                });
        });
}

/// Draw the card for `s` over the middle of `column`, `elapsed` into its phase, at UI scale
/// `scale`.
pub fn card(ctx: &egui::Context, column: egui::Rect, s: &Startup, elapsed: Duration, scale: f32) {
    card_frame(ctx, column, "startup card", CARD_W, scale, |ui, w| {
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(&s.phase)
                    .heading()
                    .strong()
                    .color(rgb(pal::WHITE)),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let size = egui::TextStyle::Body.resolve(ui.style()).size;
                ui.label(
                    RichText::new(clock(elapsed))
                        .font(values(size))
                        .color(rgb(pal::GREY)),
                )
                .on_hover_text("time in this phase");
            });
        });
        if !s.detail.is_empty() {
            ui.add(egui::Label::new(RichText::new(&s.detail).color(rgb(pal::GREY))).wrap());
        }
        if let Some(n) = slow_note(&s.phase, elapsed) {
            ui.add(egui::Label::new(RichText::new(n).color(rgb(pal::AMBER))).wrap());
        }
        let text = bar_text(s);
        match s.progress {
            Some(p) => {
                ui.add(
                    egui::ProgressBar::new(p)
                        .desired_width(w)
                        .corner_radius(super::RADIUS)
                        .fill(rgb(pal::ACCENT))
                        .text(RichText::new(text).color(rgb(pal::WHITE))),
                );
            }
            None => sliding(ui, w, &text, rgb(pal::ACCENT)),
        }
    });
}

/// The welcome card's width at UI scale 1, points.
const WELCOME_W: f32 = 520.0;

/// The first-run card (`crate::bootsrc::SettingsView::welcome`): a title and its lines, each
/// with whether it is done (grey) or still to do (white), over the middle of `column`.
pub fn welcome(
    ctx: &egui::Context,
    column: egui::Rect,
    title: &str,
    lines: &[(String, bool)],
    scale: f32,
) {
    card_frame(ctx, column, "welcome card", WELCOME_W, scale, |ui, _| {
        ui.label(
            RichText::new(title)
                .heading()
                .strong()
                .color(rgb(pal::WHITE)),
        );
        for (l, done) in lines {
            let c = if *done { pal::GREY } else { pal::WHITE };
            ui.add(egui::Label::new(RichText::new(l).color(rgb(c))).wrap());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::Status;
    use egui_kittest::{kittest::Queryable, Harness};

    fn harness(status: Status) -> Harness<'static, Status> {
        Harness::builder()
            .with_size(egui::vec2(900.0, 600.0))
            .with_context_setup(|ctx| {
                ctx.set_fonts(crate::gui::fonts());
                crate::gui::style(ctx, 1);
            })
            .build_ui_state(
                |ui, s: &mut Status| {
                    let column = ui.max_rect();
                    if let Some(u) = &s.startup {
                        card(ui.ctx(), column, u, Duration::from_secs(75), 1.0);
                    }
                },
                status,
            )
    }

    #[test]
    fn the_card_names_the_phase_with_its_bar_and_goes_when_running() {
        let mut h = harness(Status {
            startup: Some(
                Startup::new("Translating the firmware ahead of time", "master core").at(0.42),
            ),
            ..Status::default()
        });
        h.run();
        assert!(h
            .query_by_label("Translating the firmware ahead of time")
            .is_some());
        assert!(h.query_by_label("master core").is_some());
        assert!(
            h.query_by_label("42 %").is_some(),
            "the bar and its fraction"
        );
        assert!(h.query_by_label("1:15").is_some(), "the elapsed time");
        // without a measure: a sliding bar
        h.state_mut().startup = Some(Startup::new("Building the board", ""));
        h.run_steps(3);
        assert!(h.query_by_label("Building the board").is_some());
        assert!(h.query_by_label("working").is_some());
        assert!(h.query_by_label("42 %").is_none());
        // running normally: no card
        h.state_mut().startup = None;
        h.run_steps(3);
        assert!(h.query_by_label("Building the board").is_none());
        assert!(h.query_by_label("working").is_none());
    }

    #[test]
    fn a_long_read_of_the_images_says_what_it_may_wait_for() {
        assert_eq!(
            slow_note("Building the board", Duration::from_secs(2)),
            None
        );
        let n = slow_note("Building the board", SLOW_READ).unwrap();
        assert!(n.contains("Still reading the images"), "{n}");
        assert!(slow_note("Restoring the fast-start snapshot", SLOW_READ).is_some());
        assert_eq!(
            slow_note("Translating the firmware ahead of time", SLOW_READ * 10),
            None,
            "a phase that does not read the images"
        );
        // drawn on the card (the harness's card is 75 s into its phase)
        let mut h = harness(Status {
            startup: Some(Startup::new("Building the board", "reading the images")),
            ..Status::default()
        });
        h.run_steps(3);
        assert!(h
            .query_by_label_contains("Still reading the images")
            .is_some());
    }

    #[test]
    fn the_phase_clock_restarts_with_each_phase() {
        let mut c = PhaseClock::default();
        let t0 = Instant::now();
        let a = Startup::new("A", "");
        assert_eq!(c.elapsed(Some(&a), t0), Duration::ZERO);
        let a2 = Startup::new("A", "more").at(0.5);
        assert_eq!(
            c.elapsed(Some(&a2), t0 + Duration::from_secs(3)),
            Duration::from_secs(3),
            "a new detail or fraction is the same phase"
        );
        let b = Startup::new("B", "");
        assert_eq!(
            c.elapsed(Some(&b), t0 + Duration::from_secs(4)),
            Duration::ZERO
        );
        assert_eq!(c.elapsed(None, t0 + Duration::from_secs(5)), Duration::ZERO);
        assert_eq!(clock(Duration::from_secs(83)), "1:23");
    }
}
