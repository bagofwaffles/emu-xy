//! What the message strip says while the device starts (`docs/frontend.md` "Start-up status"): a
//! bar for the phase the emulator is in ([`crate::runner::Startup`] in the status: the translation
//! ahead of time, a snapshot restored, the boot to the fast-start mark and its save), filled as
//! far as the phase is where that is known, and what it does in plain words. It goes when the
//! status has no phase.

use std::time::{Duration, Instant};

use eframe::egui::{Label, RichText, Ui};

use super::controls::progress;
use super::panel::Metric;
use super::rgb;
use crate::runner::Startup;
use crate::ui::palette as pal;

/// The bar's width at UI scale 1, points.
const BAR_W: f32 = 170.0;

/// When the window first saw each phase, for how long it has taken (the window's own clock: the
/// emulator sends the phase, not its age).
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

/// What a phase does, for someone who wants to play.
pub fn words(phase: &str) -> &str {
    match phase {
        "Building the board" => "Reading the firmware",
        "Restoring a snapshot" => "Opening the snapshot",
        "Restoring the fast-start snapshot" => "Opening the saved start",
        "Translating the firmware ahead of time" => {
            "Preparing the firmware. The next start will be faster"
        }
        "Booting to the fast-start mark" => "Booting the firmware. The next start will be faster",
        "Saving the fast-start snapshot" => "Saving this start for the next time",
        p => p,
    }
}

/// How far the phase is, for a screen reader.
fn part_text(s: &Startup) -> String {
    match s.progress {
        Some(p) => format!("{} %", (p * 100.0).floor() as u32),
        None => "Working".into(),
    }
}

/// How long reading the images may take before the window says why it could be waiting.
pub const SLOW_READ: Duration = Duration::from_secs(8);

/// The note for a phase that reads the images (building the board, restoring a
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

/// Draw the bar and the words for `s`, `elapsed` into its phase, one after the other.
pub fn show(ui: &mut Ui, s: &Startup, elapsed: Duration) {
    progress(ui, BAR_W * Metric::of(ui).s, s.progress, &part_text(s));
    let mut say = |t: &str, c: u32| ui.add(Label::new(RichText::new(t).color(rgb(c))).wrap());
    let r = say(words(&s.phase), pal::DIM);
    let more = if s.detail.is_empty() {
        s.phase.clone()
    } else {
        format!("{}: {}", s.phase, s.detail)
    };
    r.on_hover_text(more);
    if let Some(n) = slow_note(&s.phase, elapsed) {
        say(n, pal::AMBER);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::Status;
    use eframe::egui;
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
                    ui.horizontal_wrapped(|ui| {
                        if let Some(u) = &s.startup {
                            show(ui, u, Duration::from_secs(75));
                        }
                    });
                },
                status,
            )
    }

    #[test]
    fn the_phase_is_said_in_plain_words_with_its_bar() {
        let mut h = harness(Status {
            startup: Some(
                Startup::new("Translating the firmware ahead of time", "master core").at(0.42),
            ),
            ..Status::default()
        });
        h.run();
        h.get_by_label("Preparing the firmware. The next start will be faster");
        h.get_by_label("42 %");
        // without a measure: a sliding bar
        h.state_mut().startup = Some(Startup::new("Building the board", ""));
        h.run_steps(3);
        h.get_by_label("Reading the firmware");
        h.get_by_label("Working");
        assert!(h.query_by_label("42 %").is_none());
        // running: nothing
        h.state_mut().startup = None;
        h.run_steps(3);
        assert!(h.query_by_label("Reading the firmware").is_none());
        assert!(h.query_by_label("Working").is_none());
        // a phase this window does not know is said as it is
        assert_eq!(words("Something new"), "Something new");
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
        // it is said (the harness is 75 s into its phase)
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
    }
}
