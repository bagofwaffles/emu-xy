//! The notice of a newer release (`docs/frontend.md`, "Updates"), in the message strip under the
//! device: what there is ([`crate::update::Notice`]), and what a click asks for
//! ([`UpdateEvent`]).

use std::path::Path;

use eframe::egui::{Label, RichText, Ui};

use super::controls::{progress, Look, Push};
use super::panel::Metric;
use super::rgb;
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

/// What there is, in a few words.
pub fn title(n: &Notice) -> String {
    match n {
        Notice::None => String::new(),
        Notice::Found(f) => format!("emu-xy {} is available", f.version),
        Notice::Downloading { found, .. } => format!("Downloading emu-xy {}", found.version),
        Notice::Ready { found, .. } => format!("emu-xy {} is downloaded", found.version),
        Notice::Failed { found, .. } => format!("emu-xy {} was not downloaded", found.version),
    }
}

/// The rest of it.
fn more(n: &Notice, home: Option<&Path>) -> Line {
    match n {
        Notice::None => Line::default(),
        Notice::Found(_) => Line::ok(format!("You have {}", host::VERSION)),
        Notice::Downloading { got, total, .. } => Line::ok(amount(*got, *total)),
        Notice::Ready { file, had, .. } => {
            let name = file.file_name().unwrap_or_default().to_string_lossy();
            let dir = file.parent().unwrap_or(file);
            let dir = crate::settings::short_path(dir, home);
            let was = if *had { "is already" } else { "is" };
            let install = if cfg!(windows) {
                "unpack the zip and use its folder in place of the old one"
            } else {
                "open the zip and replace the app"
            };
            Line::ok(format!(
                "To install it, quit emu-xy, {install}. {name} {was} in {dir}"
            ))
        }
        Notice::Failed { why, .. } => Line::bad(why.clone()),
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

/// What the Settings window says of the check.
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

fn press(ui: &mut Ui, text: &str, label: &str, look: Look) -> bool {
    ui.add(Push::new(text).named(label).look(look)).clicked()
}

/// Draw the notice after its [`title`], one part after the other: the button to press first,
/// then what there is to know, then what else can be done.
pub fn show(ui: &mut Ui, v: &NoticeView, out: &mut Vec<UpdateEvent>) {
    let get = |ui: &mut Ui, f: &Found, text: &str, out: &mut Vec<UpdateEvent>| {
        // without a package for this computer the page is all there is
        if f.can_download() {
            let label = format!("{text} emu-xy {}", f.version);
            if press(ui, text, &label, Look::Main) {
                out.push(UpdateEvent::Download);
            }
        } else if press(ui, "Release page", "Release page", Look::Main) {
            out.push(UpdateEvent::WhatsNew);
        }
    };
    let news = |ui: &mut Ui, f: &Found, out: &mut Vec<UpdateEvent>| {
        if f.can_download() && press(ui, "What's new", "What's new", Look::Quiet) {
            out.push(UpdateEvent::WhatsNew);
        }
    };
    let line = more(&v.notice, v.home.as_deref());
    let say = |ui: &mut Ui| {
        let c = if line.bad { pal::RED } else { pal::DIM };
        ui.add(Label::new(RichText::new(&line.text).color(rgb(c))).wrap());
    };
    match &v.notice {
        Notice::None => {}
        Notice::Found(f) => {
            get(ui, f, "Download", out);
            say(ui);
            news(ui, f, out);
            if press(ui, "Skip this version", "Skip this version", Look::Quiet) {
                out.push(UpdateEvent::Skip);
            }
        }
        Notice::Failed { found, .. } => {
            get(ui, found, "Try again", out);
            say(ui);
            news(ui, found, out);
        }
        Notice::Downloading { got, total, .. } => {
            let part = total.map(|t| *got as f32 / t.max(1) as f32);
            let label = part.map_or("Downloading".into(), |p| {
                format!("{} %", (p * 100.0).min(100.0) as u32)
            });
            progress(ui, 170.0 * Metric::of(ui).s, part, &label);
            say(ui);
            if press(ui, "Cancel", "Cancel the download", Look::Quiet) {
                out.push(UpdateEvent::Cancel);
            }
        }
        Notice::Ready { .. } => {
            let t = super::strips::show_file_text();
            if press(ui, t, t, Look::Main) {
                out.push(UpdateEvent::Show);
            }
            say(ui);
        }
    }
}
