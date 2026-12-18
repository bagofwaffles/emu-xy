//! The window's boot source (`docs/frontend.md`, "Settings"): waffle-boot's download on a helper
//! thread (`cli::fetch`, only when the user clicks) and what the Settings tab shows
//! ([`SettingsView`], [`crate::ui::settings_sections`]; the choices are [`crate::setup`]'s).

use std::sync::{Arc, Mutex};

use board::boot::BootSource;
use cli::fetch::{Fetched, Progress};

/// Where a download is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Download {
    /// None asked for since the window opened.
    #[default]
    Idle,
    /// Running: what it is doing.
    Busy(String),
    /// Finished, not yet taken by [`Downloader::take`].
    Done(Result<Fetched, String>),
    /// Taken: the line to keep showing.
    Shown(Result<String, String>),
}

/// waffle-boot's download, run on a helper thread so the window never waits on the network.
#[derive(Clone, Debug, Default)]
pub struct Downloader {
    state: Arc<Mutex<Download>>,
}

/// The progress line for `p`.
pub fn progress_text(p: Progress) -> String {
    match p {
        Progress::Asking => "asking GitHub for the latest release".into(),
        Progress::Downloading { got, total } => match total {
            Some(t) if t > 0 => format!(
                "downloading: {} of {} KB ({} %)",
                got / 1024,
                t / 1024,
                got * 100 / t
            ),
            _ => format!("downloading: {} KB", got / 1024),
        },
        Progress::Checking => "checking the SHA-256 and the image".into(),
    }
}

impl Downloader {
    /// Start a download of the latest release into the per-user folder, unless one is running.
    /// `url` is the GitHub API's latest-release URL (`cli::fetch::LATEST_URL`).
    pub fn start(&self, url: &str) {
        let Ok(mut s) = self.state.lock() else { return };
        if matches!(*s, Download::Busy(_)) {
            return;
        }
        let Some(dir) = board::boot::waffle_boot_dir() else {
            *s = Download::Done(Err(board::boot::NO_CONFIG_DIR.into()));
            return;
        };
        *s = Download::Busy(progress_text(Progress::Asking));
        drop(s);
        let state = self.state.clone();
        let url = url.to_string();
        let spawned = std::thread::Builder::new()
            .name("emu-xy fetch".into())
            .spawn(move || {
                let r = cli::fetch::fetch_latest(&url, &dir, &mut |p| {
                    if let Ok(mut s) = state.lock() {
                        *s = Download::Busy(progress_text(p));
                    }
                });
                if let Ok(mut s) = state.lock() {
                    *s = Download::Done(r);
                }
            });
        if let Err(e) = spawned {
            if let Ok(mut s) = self.state.lock() {
                *s = Download::Done(Err(format!("download thread: {e}")));
            }
        }
    }

    /// A finished download's outcome, once; it stays shown as [`Download::Shown`].
    pub fn take(&self) -> Option<Result<Fetched, String>> {
        let mut s = self.state.lock().ok()?;
        let Download::Done(r) = &*s else { return None };
        let r = r.clone();
        *s = Download::Shown(r.as_ref().map(Fetched::describe).map_err(Clone::clone));
        Some(r)
    }

    /// The state now.
    pub fn state(&self) -> Download {
        self.state
            .lock()
            .map(|s| s.clone())
            .unwrap_or(Download::Idle)
    }

    /// Whether a download is running.
    pub fn busy(&self) -> bool {
        matches!(self.state(), Download::Busy(_))
    }
}

/// What the Settings tab shows ([`crate::ui::settings_sections`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SettingsView {
    /// The board file the window runs when it was given `--board` (the firmware is its).
    pub board: Option<String>,
    /// The imported firmware: its version and folder.
    pub firmware: Option<String>,
    /// The import's line and whether it is an error; whether one is running.
    pub import: Option<(String, bool)>,
    pub import_busy: bool,
    /// The bootloader chosen.
    pub choice: crate::setup::BootChoice,
    /// The imported firmware has its own bootloader.
    pub firmware_bootloader: bool,
    /// The bootloader file and flash image last chosen.
    pub bootloader_file: Option<String>,
    pub flash_file: Option<String>,
    /// The downloaded waffle-boot's version, if any; the download's line, whether it is an
    /// error; whether one is running.
    pub waffle_boot: Option<String>,
    pub download: Option<(String, bool)>,
    pub download_busy: bool,
    /// What the master boots now.
    pub running: String,
    /// What is missing before Apply works (`None`: nothing).
    pub missing: Option<String>,
    /// Apply can restart the emulator (it is this window's own process).
    pub can_apply: bool,
    /// The per-user folder (`board::boot::config_dir`), if there is one.
    pub folder: Option<String>,
    /// Where screenshots and videos go.
    pub pictures: String,
    pub movies: String,
    /// The command-line runner beside the window's program, when it is there
    /// ([`crate::settings::cli_beside`]).
    pub cli: Option<String>,
}

impl SettingsView {
    /// The download's part of the view from `dl`.
    pub fn with_download(mut self, dl: &Downloader) -> SettingsView {
        (self.download, self.download_busy) = match dl.state() {
            Download::Idle => (None, false),
            Download::Busy(s) => (Some((s, false)), true),
            Download::Done(Ok(f)) => (Some((f.describe(), false)), false),
            Download::Done(Err(e)) | Download::Shown(Err(e)) => (Some((e, true)), false),
            Download::Shown(Ok(s)) => (Some((s, false)), false),
        };
        self.waffle_boot = board::boot::installed().map(|i| i.version().to_string());
        self
    }

    /// The import's part of the view from `im`.
    pub fn with_import(mut self, im: &crate::setup::Importer) -> SettingsView {
        use crate::setup::Import;
        (self.import, self.import_busy) = match im.state() {
            Import::Idle => (None, false),
            Import::Busy(k, n) => (Some((format!("importing: {k} of {n} files"), false)), true),
            Import::Done(Ok(p)) => (Some((format!("imported to {}", p.display()), false)), false),
            Import::Done(Err(e)) | Import::Shown(Err(e)) => (Some((e, true)), false),
            Import::Shown(Ok(s)) => (Some((s, false)), false),
        };
        self
    }
}

/// The first-run card's title ([`SettingsView::welcome`]).
pub const WELCOME_TITLE: &str = "Set up emu-xy";

impl SettingsView {
    /// Whether the chosen bootloader is there to boot.
    pub fn bootloader_ready(&self) -> bool {
        use crate::setup::BootChoice;
        match &self.choice {
            BootChoice::WaffleBoot => self.waffle_boot.is_some(),
            BootChoice::Firmware => self.firmware.is_some() && self.firmware_bootloader,
            BootChoice::Bootloader(_) => self.bootloader_file.is_some(),
            BootChoice::Flash(_) => self.flash_file.is_some(),
        }
    }

    /// The first-run card's lines, each with whether it is done: what emu-xy needs, the two
    /// steps in the Settings tab, and what happens then. Shown over the test pattern while the
    /// Settings tab's setup is not complete.
    pub fn welcome(&self) -> Vec<(String, bool)> {
        use crate::setup::BootChoice;
        let mut v = vec![(
            "emu-xy runs your own OP-XY firmware; none comes with it. Until it is set up, the \
             face shows a test pattern."
                .to_string(),
            true,
        )];
        v.push(match &self.firmware {
            Some(f) => (format!("1. Firmware: {f}"), true),
            None => (
                format!(
                    "1. Firmware: in the Settings tab below, Import firmware folder… and pick the \
                     folder an OP-XY firmware package unpacks to (it holds {}). It is copied into \
                     emu-xy's own folder.",
                    crate::setup::FIRMWARE_LAYOUT
                ),
                false,
            ),
        });
        v.push(if self.bootloader_ready() {
            let what = match &self.choice {
                BootChoice::WaffleBoot => format!(
                    "waffle-boot {}",
                    self.waffle_boot.as_deref().unwrap_or_default()
                ),
                BootChoice::Firmware => "the firmware's own".into(),
                BootChoice::Bootloader(p) => p.display().to_string(),
                BootChoice::Flash(p) => format!("the flash image {}", p.display()),
            };
            (format!("2. Bootloader: {what}"), true)
        } else {
            (
                "2. Bootloader: Download waffle-boot (an open-source bootloader, fetched from \
                 GitHub when you click), or use the firmware's own, or a unit's flash dump."
                    .into(),
                false,
            )
        });
        v.push((
            "3. The emulator starts by itself once both are done.".into(),
            false,
        ));
        if let Some((line, true)) = self.import.as_ref().or(self.download.as_ref()) {
            v.push((line.clone(), false));
        }
        v
    }
}

/// Whether the emulator stopped because the boot source is waffle-boot and none is downloaded:
/// the window then shows the Settings tab.
pub fn missing(source: &BootSource, stopped: Option<&str>) -> bool {
    *source == BootSource::WaffleBoot
        && stopped.is_some_and(|s| s.contains(board::boot::NOT_DOWNLOADED))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_progress_lines() {
        assert_eq!(
            progress_text(Progress::Downloading {
                got: 2048,
                total: Some(4096)
            }),
            "downloading: 2 of 4 KB (50 %)"
        );
        assert_eq!(
            progress_text(Progress::Downloading {
                got: 1024,
                total: None
            }),
            "downloading: 1 KB"
        );
    }

    #[test]
    fn the_card_is_for_a_missing_waffle_boot_only() {
        let stop = format!("platform did not start: {}", board::boot::NOT_DOWNLOADED);
        assert!(missing(&BootSource::WaffleBoot, Some(&stop)));
        assert!(!missing(&BootSource::WaffleBoot, None));
        assert!(!missing(&BootSource::WaffleBoot, Some("core 0: halt")));
        assert!(!missing(&BootSource::Flash("f".into()), Some(&stop)));
    }

    #[test]
    fn the_welcome_says_what_is_left_to_do() {
        use crate::setup::BootChoice;
        let mut v = SettingsView::default();
        let w = v.welcome();
        assert!(
            w[1].0.contains("Import firmware folder") && !w[1].1,
            "{w:?}"
        );
        assert!(w[1].0.contains(crate::setup::FIRMWARE_LAYOUT));
        assert!(w[2].0.contains("Download waffle-boot") && !w[2].1, "{w:?}");
        v.firmware = Some("1.2.0, /fw".into());
        v.firmware_bootloader = true;
        v.choice = BootChoice::Firmware;
        let w = v.welcome();
        assert_eq!(w[1], ("1. Firmware: 1.2.0, /fw".to_string(), true));
        assert_eq!(
            w[2],
            ("2. Bootloader: the firmware's own".to_string(), true)
        );
        // waffle-boot chosen but not downloaded; a failed import is said
        v.choice = BootChoice::WaffleBoot;
        v.import = Some(("/x: not a firmware folder".into(), true));
        let w = v.welcome();
        assert!(!w[2].1);
        assert_eq!(w.last().unwrap().0, "/x: not a firmware folder");
        v.waffle_boot = Some("v1.0".into());
        assert_eq!(
            v.welcome()[2],
            ("2. Bootloader: waffle-boot v1.0".into(), true)
        );
    }

    #[test]
    fn a_failed_download_is_shown_until_the_next() {
        let d = Downloader::default();
        d.start("http://127.0.0.1:1/latest");
        let t0 = std::time::Instant::now();
        while d.busy() && t0.elapsed().as_secs() < 30 {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let r = d.take().expect("finished");
        assert!(r.is_err());
        assert!(d.take().is_none(), "taken once");
        let v = SettingsView::default().with_download(&d);
        assert!(v.download.is_some_and(|(_, err)| err));
    }
}
