//! The notice of a newer release (`docs/frontend.md`, "Updates"): a strip under the unit, over
//! the side panel's tabs, so that it covers nothing. It says what there is
//! ([`crate::update::Notice`]) and what a click asks for ([`UpdateEvent`]).

use std::path::Path;

use eframe::egui::{self, RichText, Ui, UiBuilder};

use super::panel::Metric;
use super::settings::{button, focusable, row, selected, words, BAR};
use super::{rgb, values};
use crate::bootsrc::Line;
use crate::ui::palette as pal;
use crate::update::{Found, Notice, Report};

/// What a click on the notice asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateEvent {
    Download,
    Cancel,
    /// The release's page, in the browser.
    WhatsNew,
    /// Nothing more of this version.
    Skip,
    /// The downloaded file, in Finder or Explorer.
    Show,
    Close,
}

/// The notice as the window has it.
#[derive(Clone, Debug, Default)]
pub struct NoticeView {
    pub notice: Notice,
    /// The home folder, written `~`.
    pub home: Option<std::path::PathBuf>,
}

/// What the notice says: its first line and the one under it.
fn says(n: &Notice, home: Option<&Path>) -> (String, Line) {
    match n {
        Notice::None => (String::new(), Line::default()),
        Notice::Found(f) => (
            format!("emu-xy {} is available", f.version),
            Line::ok(format!("You have {}", host::VERSION)),
        ),
        Notice::Downloading { found, got, total } => (
            format!("Downloading emu-xy {}", found.version),
            Line::ok(amount(*got, *total)),
        ),
        Notice::Ready { found, file, had } => {
            let name = file.file_name().unwrap_or_default().to_string_lossy();
            let dir = file.parent().unwrap_or(file);
            let dir = crate::settings::short_path(dir, home);
            let was = if *had { "is already" } else { "is" };
            let install = if cfg!(windows) {
                "unpack the zip and use its folder in place of the old one"
            } else {
                "open the zip and replace the app"
            };
            (
                format!("emu-xy {} is downloaded", found.version),
                Line::ok(format!(
                    "To install it, quit emu-xy, {install}. {name} {was} in {dir}"
                )),
            )
        }
        Notice::Failed { found, why } => (
            format!("emu-xy {} was not downloaded", found.version),
            Line::bad(why.clone()),
        ),
    }
}

/// `3.1 of 8.7 MB`.
fn amount(got: u64, total: Option<u64>) -> String {
    let mb = |n: u64| n as f64 / 1e6;
    match total {
        Some(t) => format!("{:.1} of {:.1} MB", mb(got), mb(t)),
        None => format!("{:.1} MB", mb(got)),
    }
}

/// What the Settings tab says of the check.
pub fn report_line(r: &Report) -> Line {
    match r {
        Report::None => Line::ok("Not checked since this window opened"),
        Report::Asking => Line::ok("Asking GitHub for the latest release"),
        Report::UpToDate(v) => Line::ok(format!("Up to date. The latest release is {v}")),
        Report::Newer(v) => Line::ok(format!("emu-xy {v} is available")),
        Report::Unknown(v) => Line::ok(format!(
            "The latest release is {v}. This build does not know its own version"
        )),
        Report::Failed(e) => Line::bad(format!("The check failed: {e}")),
    }
}

/// The button that is the one to press, lit.
fn main_button(ui: &mut Ui, text: &str, label: &str) -> bool {
    let r = ui.add(egui::Button::new(text).fill(selected(ui)));
    focusable(ui, &r, label, None);
    r.clicked()
}

fn buttons(ui: &mut Ui, n: &Notice, out: &mut Vec<UpdateEvent>) {
    let get = |ui: &mut Ui, f: &Found, text: &str, out: &mut Vec<UpdateEvent>| {
        // without a package for this computer the page is all there is
        if f.can_download() {
            if main_button(ui, text, &format!("{text} emu-xy {}", f.version)) {
                out.push(UpdateEvent::Download);
            }
            if button(ui, "What's new", "What's new", true) {
                out.push(UpdateEvent::WhatsNew);
            }
        } else if main_button(ui, "Release page", "Release page") {
            out.push(UpdateEvent::WhatsNew);
        }
    };
    match n {
        Notice::None => return,
        Notice::Found(f) => {
            get(ui, f, "Download", out);
            if button(ui, "Skip this version", "Skip this version", true) {
                out.push(UpdateEvent::Skip);
            }
        }
        Notice::Failed { found, .. } => get(ui, found, "Try again", out),
        Notice::Downloading { got, total, .. } => {
            let part = total.map_or(0.0, |t| *got as f32 / t.max(1) as f32);
            let bar = egui::ProgressBar::new(part)
                .desired_width(160.0 * Metric::of(ui).s)
                .corner_radius(super::RADIUS)
                .fill(rgb(pal::ACCENT));
            let bar = match total {
                Some(_) => {
                    let t = format!("{} %", (part * 100.0).min(100.0) as u32);
                    let size = egui::TextStyle::Small.resolve(ui.style()).size;
                    bar.text(RichText::new(t).font(values(size)).color(rgb(pal::WHITE)))
                }
                None => bar,
            };
            ui.add(bar);
            if button(ui, "Cancel", "Cancel the download", true) {
                out.push(UpdateEvent::Cancel);
            }
            return;
        }
        Notice::Ready { .. } => {
            let t = if cfg!(windows) {
                "Show in Explorer"
            } else {
                "Show in Finder"
            };
            if main_button(ui, t, t) {
                out.push(UpdateEvent::Show);
            }
        }
    }
    if button(ui, "Close", "Close the update notice", true) {
        out.push(UpdateEvent::Close);
    }
}

/// The strip's height, as last drawn: what the window keeps free for it.
pub fn height(ui: &Ui, v: &NoticeView) -> f32 {
    if v.notice == Notice::None {
        return 0.0;
    }
    let s = Metric::of(ui).s;
    ui.data(|d| d.get_temp::<f32>(height_id()))
        .unwrap_or(38.0 * s)
}

fn height_id() -> egui::Id {
    egui::Id::unique("update notice height")
}

/// Draw the strip in all of `ui`, a panel [`height`] high.
pub fn show(ui: &mut Ui, v: &NoticeView, out: &mut Vec<UpdateEvent>) {
    let s = Metric::of(ui).s;
    let all = ui.max_rect();
    ui.painter()
        .rect_filled(all, egui::CornerRadius::ZERO, rgb(pal::TITLE_BG));
    let inner = all.shrink2(egui::vec2(8.0 * s, 0.0));
    let mut u = ui.new_child(UiBuilder::new().max_rect(inner));
    let (name, line) = says(&v.notice, v.home.as_deref());
    row(
        &mut u,
        BAR,
        None,
        |ui| words(ui, &name, &line),
        |ui| buttons(ui, &v.notice, out),
    );
    // the panel's own line takes some of the height it is given
    let given = height(ui, v);
    let wanted = u.min_rect().height() + given - all.height();
    if (wanted - given).abs() > 0.5 {
        ui.data_mut(|d| d.insert_temp(height_id(), wanted));
        ui.ctx().request_discard("the update notice's height");
        ui.ctx().request_repaint();
    }
    ui.advance_cursor_after_rect(all);
}
