//! What the window starts its emulator with (`docs/frontend.md`, "Settings"): waffle-boot's
//! download on a helper thread (`cli::fetch`, only when the user clicks), and the [`Desk`], the
//! one state behind the Settings tab: the firmware and the boot source ([`crate::setup`]), the
//! settings ([`crate::settings::Prefs`]), what the running emulator was started with, and so
//! what waits for a restart. The page is `crate::gui::settings`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::settings::{Change, Prefs};
use crate::setup::{self, BootChoice, Import, Setup};
use board::boot::BootSource;
use cli::fetch::{Fetched, Progress};
use images::Model::Tx6;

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

/// How the window got its emulator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mode {
    /// From the Settings tab's own setup.
    Setup,
    /// From `--board FILE`, which names the firmware; the boot source is chosen for this run.
    Board(PathBuf),
    /// The test pattern (`--fake`).
    Fake,
    /// It is a listening emulator's window (`--attach`): nothing here restarts it.
    Attached,
}

/// The four things a unit can start with, as the page lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Source {
    WaffleBoot,
    Firmware,
    BootloaderFile,
    FlashDump,
}

impl Source {
    pub const ALL: [Source; 4] = [
        Source::WaffleBoot,
        Source::Firmware,
        Source::BootloaderFile,
        Source::FlashDump,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Source::WaffleBoot => "waffle-boot",
            Source::Firmware => "Firmware's own bootloader",
            Source::BootloaderFile => "Bootloader file",
            Source::FlashDump => "Flash dump from a unit",
        }
    }

    /// The source `c` is of.
    pub fn of(c: &BootChoice) -> Source {
        match c {
            BootChoice::WaffleBoot => Source::WaffleBoot,
            BootChoice::Firmware => Source::Firmware,
            BootChoice::Bootloader(_) => Source::BootloaderFile,
            BootChoice::Flash(_) => Source::FlashDump,
        }
    }
}

/// A line under a setting: what it says, and whether it is a problem.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Line {
    pub text: String,
    pub bad: bool,
}

impl Line {
    pub fn ok(t: impl Into<String>) -> Line {
        Line {
            text: t.into(),
            bad: false,
        }
    }

    pub fn bad(t: impl Into<String>) -> Line {
        Line {
            text: t.into(),
            bad: true,
        }
    }
}

/// One row of "Start the unit with".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceRow {
    pub source: Source,
    /// Whether there is something to start.
    pub ready: bool,
    pub chosen: bool,
    /// The running unit was started with it.
    pub running: bool,
    pub line: Line,
    /// The chosen file, shown shortened (`line` says the rest).
    pub file: Option<PathBuf>,
    /// It can be picked (when not, `line` says why).
    pub enabled: bool,
    /// Its button and whether that works now.
    pub button: Option<(&'static str, bool)>,
}

/// What a click on a source did ([`Desk::pick`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pick {
    /// It is the one chosen now.
    Chosen,
    /// It has no file yet: open its file dialog, then [`Desk::chose_file`].
    AskFile,
}

/// The bar at the page's foot.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Bar {
    pub line: Line,
    /// Something waits for a restart.
    pub waiting: bool,
    pub undo: bool,
    pub restart: bool,
}

/// A step of the first run ([`Desk::steps`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub title: &'static str,
    pub done: bool,
    pub line: Line,
    /// Its button and whether that works now.
    pub button: (&'static str, bool),
}

/// Everything a restart of the emulator would take up: the running one's against the page's is
/// what waits ([`Desk::waiting`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartWith {
    firmware: Option<PathBuf>,
    /// The running firmware's folder was imported again since (its files are other ones).
    again: bool,
    boot: BootChoice,
    /// waffle-boot's version, when it is what boots.
    waffle_boot: Option<String>,
    sound: bool,
    audio_delay_ms: u64,
    usb_midi: bool,
    fast_start: bool,
}

/// What the disk says about the choices ([`Desk::refresh`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Facts {
    /// The unit the firmware is for.
    model: images::Model,
    version: Option<String>,
    os: bool,
    /// What the firmware lacks that the unit can start without.
    warning: Option<String>,
    own_bootloader: bool,
    waffle_boot: Option<String>,
    bootloader_file: bool,
    flash_file: bool,
}

/// The state behind the Settings tab.
#[derive(Clone, Debug)]
pub struct Desk {
    pub mode: Mode,
    pub prefs: Prefs,
    /// The per-user folder, where `setup.txt` is.
    dir: Option<PathBuf>,
    /// As `setup.txt` has it.
    saved: Setup,
    /// The source chosen on the page. Saved once there is something to start (a click on a
    /// source that has nothing yet does not break the next launch), and with `--board` not at
    /// all: it is for that run.
    boot: BootChoice,
    /// The bootloader file and the flash dump the rows show.
    bootloader_file: Option<PathBuf>,
    flash_file: Option<PathBuf>,
    /// `None`: nothing was started yet (the first run's test pattern).
    running: Option<StartWith>,
    /// The firmware that runs was imported again.
    again: bool,
    facts: Facts,
    /// The unit of the `--board` file.
    unit: Option<images::Model>,
    /// "Download and start": the finished download starts the unit.
    start_after_download: bool,
}

/// A file's name, or all of it when it has none.
fn name(p: &Path) -> String {
    p.file_name()
        .map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into())
}

impl Desk {
    /// The state for a window in `mode` with `setup.txt`'s `saved` (in `dir`) and `prefs`.
    /// `runs`: what the board file's boot source is (`None`: it was not started on one).
    /// `waffle_boot`: as for [`Desk::refresh`].
    pub fn new(
        mode: Mode,
        dir: Option<PathBuf>,
        saved: Setup,
        prefs: Prefs,
        runs: Option<&BootSource>,
        waffle_boot: Option<String>,
    ) -> Desk {
        let mut d = Desk {
            boot: saved.boot.clone(),
            bootloader_file: saved.bootloader_file.clone(),
            flash_file: saved.flash_file.clone(),
            mode,
            prefs,
            dir,
            saved,
            running: None,
            again: false,
            facts: Facts::default(),
            unit: None,
            start_after_download: false,
        };
        // --board: the page starts at what that board boots
        if let (Mode::Board(_), Some(s)) = (&d.mode, runs) {
            d.boot = match s {
                BootSource::WaffleBoot => BootChoice::WaffleBoot,
                BootSource::Bootloader(p) => BootChoice::Bootloader(p.clone()),
                BootSource::Flash(p) => BootChoice::Flash(p.clone()),
            };
        }
        match &d.boot {
            BootChoice::Bootloader(p) => d.bootloader_file = Some(p.clone()),
            BootChoice::Flash(p) => d.flash_file = Some(p.clone()),
            _ => {}
        }
        d.refresh(waffle_boot);
        if runs.is_some() || d.mode != Mode::Setup {
            d.running = Some(d.wanted());
        }
        d
    }

    /// Look at the disk again: the imported firmware, the chosen files; `waffle_boot`: the
    /// downloaded waffle-boot's version (`board::boot::installed`).
    pub fn refresh(&mut self, waffle_boot: Option<String>) {
        let fw = self.saved.firmware.as_deref();
        let there = |p: &Option<PathBuf>| p.as_ref().is_some_and(|p| p.is_file());
        self.facts = Facts {
            model: fw.map(setup::firmware_model).unwrap_or_default(),
            warning: self
                .saved
                .firmware
                .as_deref()
                .and_then(setup::firmware_warning),
            version: fw.and_then(setup::firmware_version),
            os: fw.is_some_and(|f| setup::os_ldr(f).is_file()),
            own_bootloader: fw.is_some_and(|f| setup::firmware_bootloader(f).is_file()),
            waffle_boot,
            bootloader_file: there(&self.bootloader_file),
            flash_file: there(&self.flash_file),
        };
    }

    /// The unit the `--board` file is of.
    pub fn board_is_of(&mut self, model: images::Model) {
        self.unit = self.board_mode().then_some(model);
        self.running = self.running.is_some().then(|| self.wanted());
    }

    /// The source chosen, as the unit takes it ([`BootChoice::on`]).
    fn boot(&self) -> BootChoice {
        self.boot.on(self.model())
    }

    /// The per-user folder.
    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    /// The source chosen on the page.
    pub fn chosen(&self) -> Source {
        Source::of(&self.boot())
    }

    /// The setup the page asks for, to write the board file from.
    pub fn setup(&self) -> Setup {
        Setup {
            boot: self.boot.clone(),
            ..self.saved.clone()
        }
    }

    /// The board file names the firmware.
    fn board_mode(&self) -> bool {
        matches!(self.mode, Mode::Board(_))
    }

    /// The window shows the test pattern because it has nothing to start: the first-run steps
    /// are shown.
    pub fn first_run(&self) -> bool {
        self.mode == Mode::Setup && self.running.is_none()
    }

    fn wanted(&self) -> StartWith {
        let p = self.prefs.now();
        StartWith {
            firmware: self.saved.firmware.clone().filter(|_| !self.board_mode()),
            again: self.again,
            boot: self.boot(),
            waffle_boot: self
                .facts
                .waffle_boot
                .clone()
                .filter(|_| self.boot() == BootChoice::WaffleBoot),
            sound: p.sound,
            audio_delay_ms: p.audio_delay_ms,
            usb_midi: p.usb_midi,
            fast_start: p.fast_start,
        }
    }

    /// The emulator was started on what the page says.
    pub fn started(&mut self) {
        if self.on_setup() {
            self.mode = Mode::Setup;
        }
        self.start_after_download = false;
        self.again = false;
        self.running = Some(self.wanted());
    }

    /// The emulator process was started again with its own arguments: it read the settings, but
    /// runs the boot source and the firmware it had.
    pub fn settings_taken(&mut self) {
        let w = self.wanted();
        if let Some(r) = &mut self.running {
            *r = StartWith {
                firmware: r.firmware.clone(),
                again: r.again,
                boot: r.boot.clone(),
                waffle_boot: r.waffle_boot.clone(),
                ..w
            };
        }
    }

    /// Whether a restart runs the board file written from [`Desk::setup`] (else what the
    /// command line gave: the `--board` file with the chosen boot source, or `--fake` with only
    /// the settings changed).
    pub fn on_setup(&self) -> bool {
        match &self.mode {
            Mode::Setup => true,
            Mode::Fake => self.running.as_ref().is_some_and(|r| {
                let w = self.wanted();
                (&r.firmware, r.again, &r.boot) != (&w.firmware, w.again, &w.boot)
            }),
            Mode::Board(_) | Mode::Attached => false,
        }
    }

    /// The firmware's version and whether it is there to run.
    pub fn firmware(&self) -> Option<(String, bool)> {
        self.saved.firmware.as_ref()?;
        let v = self.facts.version.clone();
        Some((v.unwrap_or_else(|| "imported".into()), self.facts.os))
    }

    /// The unit the imported firmware is for (the OP-XY without one), or the `--board` file.
    pub fn model(&self) -> images::Model {
        self.unit.unwrap_or(self.facts.model)
    }

    /// The firmware's version as part of a sentence.
    fn firmware_name(&self) -> String {
        match &self.facts.version {
            Some(v) => format!("firmware {v}"),
            None => "the imported firmware".into(),
        }
    }

    /// `boot` as part of a sentence.
    fn boot_name(boot: &BootChoice, waffle_boot: Option<&str>) -> String {
        match boot {
            BootChoice::WaffleBoot => match waffle_boot {
                Some(v) => format!("waffle-boot {v}"),
                None => "waffle-boot".into(),
            },
            BootChoice::Firmware => "the firmware's own bootloader".into(),
            BootChoice::Bootloader(p) => format!("the bootloader file {}", name(p)),
            BootChoice::Flash(p) => format!("the flash dump {}", name(p)),
        }
    }

    /// What `source` lacks (`None`: it can be started).
    fn lacks(&self, source: Source) -> Option<String> {
        let f = &self.facts;
        let file = |p: &Option<PathBuf>, there: bool, what: &str| match p {
            None => Some(format!("choose the {what}")),
            Some(p) if !there => Some(format!("choose the {what} again: {} is not there", name(p))),
            Some(_) => None,
        };
        match source {
            Source::WaffleBoot if f.waffle_boot.is_none() => Some("download waffle-boot".into()),
            Source::WaffleBoot => None,
            Source::Firmware if self.board_mode() => {
                Some("not with --board, whose board file names the firmware".into())
            }
            Source::Firmware if self.saved.firmware.is_none() => {
                Some("choose the firmware folder".into())
            }
            Source::Firmware if !f.own_bootloader => {
                Some("choose another source: this firmware has no bootloader.ldr".into())
            }
            Source::Firmware => None,
            Source::BootloaderFile => {
                file(&self.bootloader_file, f.bootloader_file, "bootloader file")
            }
            Source::FlashDump if self.model() == Tx6 => match &self.flash_file {
                Some(p) if setup::is_tx6_flash(p) => None,
                _ => Some("choose a TX-6's flash dump".into()),
            },
            Source::FlashDump => file(&self.flash_file, f.flash_file, "flash dump"),
        }
    }

    /// What must be done before the page's choices can start (`None`: nothing).
    pub fn needs(&self) -> Option<String> {
        if !self.board_mode() {
            match self.firmware() {
                None => return Some("choose the firmware folder".into()),
                Some((_, false)) => {
                    return Some("import the firmware again: its os.ldr is gone".into())
                }
                Some(_) => {}
            }
        } else if self.model() == Tx6 {
            // the file says all of it
            return None;
        }
        self.lacks(self.chosen())
    }

    /// The sources the unit can start with, `dl` being where waffle-boot's download is: all four
    /// of them; for the TX-6 its firmware and a flash dump, or none when a board file says it.
    pub fn sources(&self, dl: &Download) -> Vec<SourceRow> {
        let f = &self.facts;
        let tx6 = self.model() == Tx6;
        let of = |s: &Source| match s {
            Source::Firmware | Source::FlashDump => !(tx6 && self.board_mode()),
            Source::WaffleBoot | Source::BootloaderFile => !tx6,
        };
        let row = |source| {
            let lacks = self.lacks(source);
            let ready = lacks.is_none();
            let mut row = SourceRow {
                source,
                ready,
                chosen: self.chosen() == source,
                running: self
                    .running
                    .as_ref()
                    .filter(|_| matches!(self.mode, Mode::Setup | Mode::Board(_)))
                    .is_some_and(|r| {
                        // the file the row names, not another one chosen since
                        Source::of(&r.boot) == source
                            && match &r.boot {
                                BootChoice::Bootloader(p) => {
                                    self.bootloader_file.as_ref() == Some(p)
                                }
                                BootChoice::Flash(p) => self.flash_file.as_ref() == Some(p),
                                BootChoice::WaffleBoot | BootChoice::Firmware => true,
                            }
                    }),
                line: Line::default(),
                file: None,
                enabled: true,
                button: None,
            };
            match source {
                Source::WaffleBoot => {
                    row.line = Line::ok(match &f.waffle_boot {
                        Some(v) => format!("{v}, downloaded"),
                        None => "Not downloaded. An open-source bootloader; Download fetches it \
                                 from GitHub"
                            .into(),
                    });
                    match dl {
                        Download::Busy(s) => row.line = Line::ok(sentence(s)),
                        Download::Done(Err(e)) | Download::Shown(Err(e)) => {
                            row.line = Line::bad(format!("The download failed: {e}"))
                        }
                        Download::Done(Ok(d)) if !d.updated => {
                            row.line.text.push_str(", the latest release")
                        }
                        Download::Shown(Ok(_)) => row.line.text.push_str(", the latest release"),
                        _ => {}
                    }
                    let label = match (&f.waffle_boot, dl) {
                        (_, Download::Busy(_)) => "Downloading…",
                        (None, _) => "Download",
                        (Some(_), _) => "Check for update",
                    };
                    row.button = Some((label, !matches!(dl, Download::Busy(_))));
                }
                Source::Firmware => {
                    row.enabled = !self.board_mode();
                    row.line = match &lacks {
                        None if tx6 => Line::ok("As a new unit, its settings at their defaults"),
                        None => Line::ok(format!("Included with {}", self.firmware_name())),
                        Some(_) if self.board_mode() => {
                            Line::ok("Not with --board: the board file names the firmware")
                        }
                        Some(_) if self.saved.firmware.is_none() => {
                            Line::ok("Comes with the firmware: choose the firmware folder first")
                        }
                        Some(_) => Line::bad(format!(
                            "{} has no bootloader.ldr",
                            sentence(&self.firmware_name())
                        )),
                    };
                }
                Source::BootloaderFile | Source::FlashDump => {
                    let (p, none) = if source == Source::FlashDump && tx6 {
                        // one chosen for another unit is not shown here
                        (
                            if ready { &self.flash_file } else { &None },
                            "None chosen. A unit's 2 MiB SPI flash, with its settings",
                        )
                    } else if source == Source::FlashDump {
                        (&self.flash_file, "None chosen. A unit's 1 MiB SPI flash")
                    } else {
                        (&self.bootloader_file, "None chosen. An LDR file")
                    };
                    row.file.clone_from(p);
                    row.line = match (p, ready) {
                        (None, _) => Line::ok(none),
                        (Some(_), true) => Line::default(),
                        (Some(_), false) => Line::bad("This file is not there: choose it again"),
                    };
                    row.button = Some(("Choose…", true));
                }
            }
            row
        };
        Source::ALL.into_iter().filter(of).map(row).collect()
    }

    /// The first run's two steps.
    pub fn steps(&self, dl: &Download, im: &Import) -> [Step; 2] {
        let have = self.firmware().is_some_and(|f| f.1);
        let busy = matches!(im, Import::Busy(..));
        let first = Step {
            title: "Get the firmware",
            done: have && !busy,
            line: match (im, self.firmware()) {
                (Import::Busy(..), _) | (Import::Done(Err(_)) | Import::Shown(Err(_)), _) => {
                    self.firmware_line(im)
                }
                (_, Some((_, true))) => {
                    let mut l = self.firmware_line(im);
                    l.text = format!("{}. {}", sentence(&self.firmware_name()), l.text);
                    l
                }
                (_, Some((_, false))) => self.firmware_line(im),
                (_, None) => Line::ok(format!(
                    "emu-xy runs your own OP-XY, OP-1 Field or TX-6 firmware; none comes with it. \
                     Choose the folder a firmware package unpacks to (it holds {}): it is copied into emu-xy's \
                     folder",
                    setup::FIRMWARE_LAYOUT
                )),
            },
            button: (
                if have {
                    "Replace…"
                } else {
                    "Choose folder…"
                },
                !busy,
            ),
        };
        let with = Desk::boot_name(&self.boot(), self.facts.waffle_boot.as_deref());
        let fetch = self.boot() == BootChoice::WaffleBoot && self.facts.waffle_boot.is_none();
        let label = if fetch { "Download and start" } else { "Start" };
        let (line, on) = match (dl, self.lacks(self.chosen())) {
            (Download::Busy(s), _) if fetch && self.start_after_download => (
                Line::ok(format!(
                    "{}. The unit starts by itself when it is done",
                    sentence(s)
                )),
                false,
            ),
            (Download::Busy(s), _) if fetch => (
                Line::ok(format!("{}. Then press Start", sentence(s))),
                false,
            ),
            (Download::Done(Err(e)) | Download::Shown(Err(e)), _) if fetch => (
                Line::bad(format!("waffle-boot did not download: {e}")),
                have,
            ),
            _ if !have => (Line::ok(format!("After step 1, with {with}")), false),
            (_, None) => (
                Line::ok(format!("With {with}. It starts when you press Start")),
                true,
            ),
            _ if fetch => (
                Line::ok(
                    "With waffle-boot, an open-source bootloader: it is downloaded from GitHub, \
                     then the unit starts by itself. Or choose another below",
                ),
                true,
            ),
            (_, Some(l)) => (Line::bad(format!("First {l}")), false),
        };
        [
            first,
            Step {
                title: "Start the unit",
                done: false,
                line,
                button: (label, on && !busy),
            },
        ]
    }

    /// The firmware row's line, `im` being where an import is.
    pub fn firmware_line(&self, im: &Import) -> Line {
        match im {
            Import::Busy(_, 0) => Line::ok("Looking at the folder"),
            Import::Busy(k, n) => Line::ok(format!("Copying: {k} of {n} files")),
            Import::Done(Err(e)) | Import::Shown(Err(e)) => Line::bad(e.clone()),
            _ => match (&self.saved.firmware, self.facts.os) {
                (None, _) => Line::ok(format!(
                    "None yet: choose the folder a firmware package unpacks to (it holds {})",
                    setup::FIRMWARE_LAYOUT
                )),
                (Some(_), false) => Line::bad("Its os.ldr is gone: import it again"),
                (Some(_), true) => match &self.facts.warning {
                    Some(w) => Line::bad(format!("Copied into emu-xy's folder; {w}")),
                    None => Line::ok("Copied into emu-xy's folder"),
                },
            },
        }
    }

    /// What a restart would change, each with whether [`Desk::undo`] takes it back.
    pub fn waiting(&self) -> Vec<(String, bool)> {
        let Some(r) = &self.running else {
            return Vec::new();
        };
        let w = self.wanted();
        let mut v = Vec::new();
        if r.firmware != w.firmware {
            v.push((format!("run {}", self.firmware_name()), true));
        } else if w.again && w.firmware.is_some() {
            v.push((
                format!("run {}, imported again", self.firmware_name()),
                false,
            ));
        }
        let boot = || Desk::boot_name(&w.boot, w.waffle_boot.as_deref());
        if r.boot != w.boot {
            v.push((format!("start with {}", boot()), true));
        } else if r.waffle_boot != w.waffle_boot && w.waffle_boot.is_some() {
            v.push((format!("start with {}", boot()), false));
        }
        let on = |b: bool| if b { "on" } else { "off" };
        if r.sound != w.sound {
            v.push((format!("sound {}", on(w.sound)), true));
        }
        if r.audio_delay_ms != w.audio_delay_ms {
            v.push((format!("audio delay {} ms", w.audio_delay_ms), true));
        }
        if r.usb_midi != w.usb_midi {
            v.push((format!("USB MIDI {}", on(w.usb_midi)), true));
        }
        if r.fast_start != w.fast_start {
            v.push((format!("fast start {}", on(w.fast_start)), true));
        }
        v
    }

    /// The bar: what runs, or what waits. `stopped`: why the emulator is not running.
    pub fn bar(&self, stopped: Option<&str>) -> Bar {
        let Some(r) = &self.running else {
            return Bar {
                line: Line::ok("Nothing runs yet: the unit above shows a test pattern"),
                ..Bar::default()
            };
        };
        let waiting = self.waiting();
        if waiting.is_empty() {
            let with = Desk::boot_name(&r.boot, r.waffle_boot.as_deref());
            let what = match &self.mode {
                Mode::Setup => format!("{} with {with}", self.firmware_name()),
                Mode::Board(b) => format!("{} (--board) with {with}", name(b)),
                Mode::Fake => "the test pattern (--fake)".into(),
                Mode::Attached => "in another window's emulator (--attach)".into(),
            };
            let no_waffle_boot = stopped.is_some_and(|s| s.contains(board::boot::NOT_DOWNLOADED));
            return match stopped {
                None => Bar {
                    line: Line::ok(format!("Running {what}")),
                    ..Bar::default()
                },
                Some(_) if no_waffle_boot => Bar {
                    line: Line::bad(
                        "Stopped: waffle-boot is not downloaded. The unit starts by itself when \
                         the download is done",
                    ),
                    ..Bar::default()
                },
                Some(_) => Bar {
                    line: Line::bad(format!("Stopped. It was running {what}")),
                    restart: self.mode != Mode::Attached && self.needs().is_none(),
                    ..Bar::default()
                },
            };
        }
        let undo = waiting.iter().any(|w| w.1);
        let list: Vec<String> = waiting.into_iter().map(|w| w.0).collect();
        let list = list.join(", ");
        if self.mode == Mode::Attached {
            return Bar {
                line: Line::ok(format!(
                    "Saved for the next window with an emulator of its own: {list}"
                )),
                waiting: true,
                undo,
                restart: false,
            };
        }
        // --fake with only the settings changed needs no firmware
        let needs = if self.mode == Mode::Fake && !self.on_setup() {
            None
        } else {
            self.needs()
        };
        Bar {
            line: match &needs {
                Some(n) => Line::bad(format!("Change waiting: {list}. First {n}")),
                None => Line::ok(format!("Change waiting: {list}")),
            },
            waiting: true,
            undo,
            restart: needs.is_none(),
        }
    }

    /// The user picked `source`.
    pub fn pick(&mut self, source: Source) -> (Pick, Result<(), String>) {
        let boot = match source {
            Source::WaffleBoot => BootChoice::WaffleBoot,
            Source::Firmware if self.board_mode() => return (Pick::Chosen, Ok(())),
            Source::Firmware => BootChoice::Firmware,
            Source::BootloaderFile | Source::FlashDump if self.lacks(source).is_some() => {
                return (Pick::AskFile, Ok(()))
            }
            Source::BootloaderFile => {
                BootChoice::Bootloader(self.bootloader_file.clone().unwrap_or_default())
            }
            Source::FlashDump => BootChoice::Flash(self.flash_file.clone().unwrap_or_default()),
        };
        self.boot = boot;
        self.start_after_download = false;
        (Pick::Chosen, self.save())
    }

    /// The file dialog's `path` for `source`, which is then the one chosen.
    pub fn chose_file(&mut self, source: Source, path: PathBuf) -> Result<(), String> {
        let there = path.is_file();
        if source == Source::FlashDump && self.model() == Tx6 && !setup::is_tx6_flash(&path) {
            return Err(format!(
                "{}: a TX-6's flash dump is 2 MiB long",
                name(&path)
            ));
        }
        if source == Source::FlashDump {
            self.flash_file = Some(path.clone());
            self.saved.flash_file = Some(path.clone());
            self.facts.flash_file = there;
            self.boot = BootChoice::Flash(path);
        } else {
            self.bootloader_file = Some(path.clone());
            self.saved.bootloader_file = Some(path.clone());
            self.facts.bootloader_file = there;
            self.boot = BootChoice::Bootloader(path);
        }
        self.start_after_download = false;
        self.save()
    }

    /// A firmware was imported to `path`.
    pub fn imported(&mut self, path: PathBuf) -> Result<(), String> {
        self.again |= self
            .running
            .as_ref()
            .is_some_and(|r| r.firmware.as_ref() == Some(&path));
        self.saved.firmware = Some(path);
        self.refresh(self.facts.waffle_boot.clone());
        self.save()
    }

    /// waffle-boot was downloaded (its version is `waffle_boot`). Whether "Download and start"
    /// was what asked for it, and the unit can start.
    pub fn downloaded(&mut self, waffle_boot: Option<String>) -> bool {
        self.refresh(waffle_boot);
        let _ = self.save();
        std::mem::take(&mut self.start_after_download) && self.needs().is_none()
    }

    /// "Download and start" (`on`), or that download failed.
    pub fn start_after_download(&mut self, on: bool) {
        self.start_after_download = on;
    }

    /// Take back what waits for a restart, as far as it can be. Why it was not saved, if so.
    pub fn undo(&mut self) -> Result<(), String> {
        let Some(r) = self.running.clone() else {
            return Ok(());
        };
        self.start_after_download = false;
        self.boot = r.boot;
        match &self.boot {
            BootChoice::Bootloader(p) => self.bootloader_file = Some(p.clone()),
            BootChoice::Flash(p) => self.flash_file = Some(p.clone()),
            _ => {}
        }
        if !self.board_mode() {
            self.saved.firmware = r.firmware;
        }
        self.refresh(self.facts.waffle_boot.clone());
        let mut done = self.save();
        let now = self.prefs.now().clone();
        for (differs, c) in [
            (now.sound != r.sound, Change::Sound(r.sound)),
            (
                now.audio_delay_ms != r.audio_delay_ms,
                Change::AudioDelay(r.audio_delay_ms),
            ),
            (now.usb_midi != r.usb_midi, Change::UsbMidi(r.usb_midi)),
            (
                now.fast_start != r.fast_start,
                Change::FastStart(r.fast_start),
            ),
        ] {
            if differs {
                done = done.and(self.prefs.set(&c));
            }
        }
        done
    }

    /// Write `setup.txt`: the firmware, the files, and the chosen source once it can start.
    fn save(&mut self) -> Result<(), String> {
        if !self.board_mode() && self.lacks(self.chosen()).is_none() {
            self.saved.boot = self.boot.clone();
        }
        let dir = self
            .dir
            .as_deref()
            .ok_or_else(|| format!("settings: {}", board::boot::NO_CONFIG_DIR))?;
        self.saved
            .save(dir)
            .map_err(|e| format!("settings: not saved: {e}"))
    }
}

/// `s` with its first letter a capital.
fn sentence(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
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
    use crate::settings::Settings;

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

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("emu-xy-desk-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A firmware folder of version `v`, with a bootloader if `own`.
    fn firmware(at: &Path, v: &str, own: bool) -> PathBuf {
        std::fs::create_dir_all(at.join("blackfin/bin")).unwrap();
        std::fs::create_dir_all(at.join("blackfin/content")).unwrap();
        std::fs::write(setup::os_ldr(at), b"os").unwrap();
        std::fs::write(at.join("firmware.version"), v).unwrap();
        if own {
            std::fs::write(setup::firmware_bootloader(at), b"bl").unwrap();
        }
        at.to_path_buf()
    }

    /// A window in `mode` with its per-user folder `dir`, `setup.txt` as it is there, started
    /// if the setup can.
    fn desk(mode: Mode, dir: &Path, waffle_boot: Option<&str>) -> Desk {
        let saved = Setup::load(dir);
        let runs = saved
            .boot_source()
            .filter(|_| saved.missing_with(waffle_boot.is_some()).is_none());
        let (file, _) = Settings::load(Some(&dir.join("settings.txt")));
        Desk::new(
            mode,
            Some(dir.to_path_buf()),
            saved,
            Prefs::new(file, Vec::new(), Some(dir.join("settings.txt"))),
            runs.as_ref(),
            waffle_boot.map(Into::into),
        )
    }

    fn row(d: &Desk, s: Source) -> SourceRow {
        d.sources(&Download::Idle)
            .into_iter()
            .find(|r| r.source == s)
            .unwrap()
    }

    /// Every source missing, then ready, then chosen, then running, and what `setup.txt` holds
    /// at each.
    #[test]
    fn each_source_goes_from_missing_to_running() {
        for s in Source::ALL {
            let dir = tmp(&format!("states-{s:?}"));
            // a unit running on another source than `s`
            let fw = firmware(&dir.join("fw"), "1.2.1", s != Source::Firmware);
            let other = if s == Source::WaffleBoot {
                BootChoice::Firmware
            } else {
                BootChoice::WaffleBoot
            };
            let first = Setup {
                firmware: Some(fw.clone()),
                boot: other.clone(),
                ..Setup::default()
            };
            first.save(&dir).unwrap();
            let wb = (s != Source::WaffleBoot).then_some("0.9.59");
            let mut d = desk(Mode::Setup, &dir, wb);
            assert!(!d.first_run() && d.waiting().is_empty(), "{s:?}");
            let running = Source::of(&other);
            assert!(row(&d, running).running && row(&d, running).chosen);

            // missing
            let r = row(&d, s);
            assert!(!r.ready && !r.chosen && !r.running && r.enabled, "{r:?}");
            assert!(!r.line.text.is_empty(), "says what it lacks: {r:?}");
            let (pick, saved) = d.pick(s);
            saved.unwrap();
            match s {
                // its file dialog opens; cancelled, nothing changed
                Source::BootloaderFile | Source::FlashDump => {
                    assert_eq!(pick, Pick::AskFile);
                    assert_eq!(d.chosen(), running);
                    assert!(d.waiting().is_empty());
                }
                // chosen, with what it needs said and no restart offered
                _ => {
                    assert_eq!(pick, Pick::Chosen);
                    assert_eq!(d.chosen(), s);
                    let b = d.bar(None);
                    assert!(b.waiting && b.undo && !b.restart && b.line.bad, "{b:?}");
                    assert!(b.line.text.contains("First "), "{b:?}");
                }
            }
            assert_eq!(
                Setup::load(&dir).boot,
                other,
                "the next launch still starts"
            );

            // ready
            match s {
                Source::WaffleBoot => assert!(!d.downloaded(Some("0.9.59".into()))),
                Source::Firmware => {
                    std::fs::write(setup::firmware_bootloader(&fw), b"bl").unwrap();
                    d.refresh(wb.map(Into::into));
                    d.pick(s).1.unwrap();
                }
                _ => {
                    let f = dir.join("a file.bin");
                    std::fs::write(&f, b"x").unwrap();
                    d.chose_file(s, f).unwrap();
                }
            }
            let r = row(&d, s);
            assert!(r.ready && r.chosen && !r.running && !r.line.bad, "{r:?}");
            let b = d.bar(None);
            assert!(b.waiting && b.undo && b.restart && !b.line.bad, "{b:?}");
            assert!(b.line.text.starts_with("Change waiting: start with "));
            assert_eq!(Source::of(&Setup::load(&dir).boot), s, "saved");

            // another one and back
            d.pick(running).1.unwrap();
            assert_eq!(
                d.bar(None).line.text,
                desk(Mode::Setup, &dir, wb.or(Some("0.9.59")))
                    .bar(None)
                    .line
                    .text
            );
            assert_eq!(d.pick(s).0, Pick::Chosen, "its file is remembered");

            // running
            d.started();
            let r = row(&d, s);
            assert!(r.running && r.chosen, "{r:?}");
            assert!(!row(&d, running).running);
            let b = d.bar(None);
            assert!(!b.waiting && !b.undo && !b.restart, "{b:?}");
            assert!(b.line.text.starts_with("Running firmware 1.2.1 with "));

            // another file is chosen: the row names one that does not run
            if matches!(s, Source::BootloaderFile | Source::FlashDump) {
                let f = dir.join("another.bin");
                std::fs::write(&f, b"y").unwrap();
                d.chose_file(s, f).unwrap();
                let r = row(&d, s);
                assert!(r.chosen && !r.running, "{r:?}");
                d.undo().unwrap();
                assert!(row(&d, s).running);
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn a_chosen_file_that_is_gone_is_asked_for_again() {
        let dir = tmp("gone");
        let gone = dir.join("dump.bin");
        Setup {
            firmware: Some(firmware(&dir.join("fw"), "1.2.1", true)),
            boot: BootChoice::Firmware,
            flash_file: Some(gone.clone()),
            ..Setup::default()
        }
        .save(&dir)
        .unwrap();
        let mut d = desk(Mode::Setup, &dir, None);
        let r = row(&d, Source::FlashDump);
        assert!(!r.ready && r.line.bad, "{r:?}");
        assert_eq!(r.file, Some(gone));
        assert_eq!(d.pick(Source::FlashDump).0, Pick::AskFile);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn undo_takes_back_the_source_the_firmware_and_the_settings() {
        let dir = tmp("undo");
        Setup {
            firmware: Some(firmware(&dir.join("fw"), "1.2.1", true)),
            ..Setup::default()
        }
        .save(&dir)
        .unwrap();
        let mut d = desk(Mode::Setup, &dir, Some("0.9.59"));
        let (before, prefs) = (Setup::load(&dir), d.prefs.now().clone());
        assert_eq!(
            d.bar(None).line.text,
            "Running firmware 1.2.1 with waffle-boot 0.9.59"
        );
        d.pick(Source::Firmware).1.unwrap();
        d.imported(firmware(&dir.join("fw2"), "1.3.0", true))
            .unwrap();
        for c in [
            Change::Sound(false),
            Change::AudioDelay(120),
            Change::UsbMidi(true),
            Change::FastStart(false),
        ] {
            d.prefs.set(&c).unwrap();
        }
        assert_eq!(
            d.bar(None).line.text,
            "Change waiting: run firmware 1.3.0, start with the firmware's own bootloader, \
             sound off, audio delay 120 ms, USB MIDI on, fast start off"
        );
        assert_ne!(Setup::load(&dir), before);
        // a setting that acts at once is not waited for, nor undone
        d.prefs.set(&Change::Invert(true)).unwrap();
        d.undo().unwrap();
        assert!(!d.bar(None).waiting);
        assert_eq!(Setup::load(&dir), before, "setup.txt as it was");
        let mut want = prefs;
        want.invert = true;
        assert_eq!(d.prefs.now(), &want);
        assert_eq!(Settings::load(Some(&dir.join("settings.txt"))).0, want);
        // the same version imported again, or a newer waffle-boot, waits but cannot be undone
        d.imported(dir.join("fw")).unwrap();
        d.downloaded(Some("0.9.60".into()));
        let b = d.bar(None);
        assert!(b.restart && !b.undo, "{b:?}");
        assert!(b
            .line
            .text
            .contains("imported again, start with waffle-boot 0.9.60"));
        d.started();
        assert!(!d.bar(None).waiting);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_first_run_is_two_steps_and_says_truly_when_the_unit_starts() {
        let dir = tmp("first");
        let mut d = desk(Mode::Setup, &dir, None);
        assert!(d.first_run());
        let idle = (Download::Idle, Import::Idle);
        let b = d.bar(None);
        assert!(!b.waiting && !b.restart && b.line.text.contains("test pattern"));
        // 1 to do; 2 waits for it
        let [one, two] = d.steps(&idle.0, &idle.1);
        assert_eq!((one.done, one.button), (false, ("Choose folder…", true)));
        assert!(one.line.text.contains(setup::FIRMWARE_LAYOUT));
        assert_eq!(two.button, ("Download and start", false));
        assert!(two.line.text.contains("After step 1"), "{two:?}");
        // a wrong folder is said on the step
        let e = Import::Shown(Err("/x: not a firmware folder".into()));
        assert!(d.steps(&idle.0, &e)[0].line.bad);
        assert!(d.steps(&idle.0, &Import::Busy(3, 9))[0]
            .line
            .text
            .contains("3 of 9"));
        // imported: 2 downloads waffle-boot and starts
        d.imported(firmware(&dir.join("fw"), "1.2.1", true))
            .unwrap();
        assert!(d.first_run(), "nothing starts by itself");
        let [one, two] = d.steps(&idle.0, &idle.1);
        assert!(one.done && one.line.text.contains("1.2.1"), "{one:?}");
        assert_eq!(two.button, ("Download and start", true));
        assert!(two.line.text.contains("starts by itself"), "{two:?}");
        // the row's own Download does not start it
        let busy = Download::Busy("downloading: 1 KB".into());
        let two = &d.steps(&busy, &idle.1)[1];
        assert!(two.line.text.contains("Then press Start") && !two.button.1);
        // the step's does
        d.start_after_download(true);
        assert!(d.steps(&busy, &idle.1)[1]
            .line
            .text
            .contains("starts by itself"));
        let mut e = d.clone();
        assert!(e.downloaded(Some("0.9.59".into())), "start now");
        assert!(!e.downloaded(Some("0.9.59".into())), "once");
        // another source chosen meanwhile: the download no longer starts anything
        d.pick(Source::Firmware).1.unwrap();
        assert!(!d.downloaded(Some("0.9.59".into())));
        let two = &d.steps(&idle.0, &idle.1)[1];
        assert_eq!(two.button, ("Start", true));
        assert!(two.line.text.contains("the firmware's own bootloader"));
        d.started();
        assert!(!d.first_run());
        // the next window starts on it
        let d = desk(Mode::Setup, &dir, None);
        assert!(!d.first_run());
        assert_eq!(d.chosen(), Source::Firmware);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_tx6_starts_from_its_firmware_or_its_own_flash() {
        let d = tmp("tx6");
        let fw = firmware(&d.join("fw"), "1.2.0", true);
        std::fs::write(setup::os_ldr(&fw), b"\0TX-6\0").unwrap();
        std::fs::create_dir_all(fw.join("ble/bin")).unwrap();
        std::fs::write(fw.join("ble/bin/ble.bin"), b"ble").unwrap();
        let mut k = desk(Mode::Setup, &d, None);
        assert_eq!(k.needs().as_deref(), Some("choose the firmware folder"));
        k.imported(fw).unwrap();
        // waffle-boot stays chosen for the other units
        assert_eq!((k.model(), k.chosen()), (Tx6, Source::Firmware));
        assert_eq!(k.needs(), None);
        let of = |k: &Desk| -> Vec<Source> {
            let rows = k.sources(&Download::Idle);
            rows.iter().map(|r| r.source).collect()
        };
        assert_eq!(of(&k), [Source::Firmware, Source::FlashDump]);
        k.started();
        assert!(k.waiting().is_empty());
        let dump = d.join("dump.bin");
        std::fs::write(&dump, vec![0; 1 << 20]).unwrap();
        assert_eq!(k.pick(Source::FlashDump).0, Pick::AskFile);
        assert!(k.chose_file(Source::FlashDump, dump.clone()).is_err());
        assert_eq!(k.chosen(), Source::Firmware);
        std::fs::write(&dump, vec![0; 2 << 20]).unwrap();
        k.chose_file(Source::FlashDump, dump).unwrap();
        assert_eq!(k.chosen(), Source::FlashDump);
        assert_eq!(k.waiting().len(), 1);
        // a board file of one says all of it
        let mut b = desk(Mode::Board(d.join("b.toml")), &d, None);
        b.board_is_of(Tx6);
        assert_eq!((b.needs(), of(&b)), (None, Vec::new()));
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn a_board_file_is_what_runs_and_setup_txt_keeps_its_source() {
        let dir = tmp("board");
        let dump = dir.join("unit.bin");
        std::fs::write(&dump, b"x").unwrap();
        let saved = Setup {
            firmware: Some(firmware(&dir.join("fw"), "1.2.1", true)),
            boot: BootChoice::Firmware,
            ..Setup::default()
        };
        saved.save(&dir).unwrap();
        let mut d = Desk::new(
            Mode::Board("/b/my.toml".into()),
            Some(dir.clone()),
            saved.clone(),
            Prefs::default(),
            Some(&BootSource::Flash(dump.clone())),
            Some("0.9.59".into()),
        );
        assert_eq!(
            d.bar(None).line.text,
            "Running my.toml (--board) with the flash dump unit.bin"
        );
        let r = row(&d, Source::Firmware);
        assert!(!r.enabled && r.line.text.contains("--board"), "{r:?}");
        d.pick(Source::Firmware).1.unwrap();
        assert_eq!(d.chosen(), Source::FlashDump, "not offered");
        d.pick(Source::WaffleBoot).1.unwrap();
        assert!(d.bar(None).restart && !d.on_setup());
        assert_eq!(Setup::load(&dir), saved, "for this run only");
        assert_eq!(d.pick(Source::FlashDump).0, Pick::Chosen, "and back");
        assert!(!d.bar(None).waiting);
        // stopped for want of waffle-boot, and otherwise
        let b = d.bar(Some(board::boot::NOT_DOWNLOADED));
        assert!(b.line.text.contains("starts by itself") && !b.restart);
        let b = d.bar(Some("core 0: halt"));
        assert!(b.line.bad && b.restart && b.line.text.starts_with("Stopped"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_test_pattern_and_an_attached_window() {
        let dir = tmp("fake");
        let mut d = desk(Mode::Fake, &dir, None);
        assert!(!d.first_run());
        assert!(d.bar(None).line.text.contains("--fake"));
        // a setting alone starts the pattern again, without a firmware
        d.prefs.set(&Change::Sound(false)).unwrap();
        assert!(d.bar(None).restart && !d.on_setup());
        // a source needs the firmware
        d.pick(Source::Firmware).1.unwrap();
        assert!(d.on_setup() && !d.bar(None).restart);
        d.imported(firmware(&dir.join("fw"), "1.2.1", true))
            .unwrap();
        assert!(d.bar(None).restart);
        d.started();
        assert_eq!(d.mode, Mode::Setup);
        // attached: saved for later, never restarted
        let mut d = desk(Mode::Attached, &dir, Some("0.9.59"));
        assert!(!d.bar(None).waiting);
        d.pick(Source::WaffleBoot).1.unwrap();
        let b = d.bar(None);
        assert!(b.line.text.contains("next window") && !b.restart && b.undo);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_download_shows_on_waffle_boots_row() {
        let dir = tmp("row");
        let d = desk(Mode::Setup, &dir, None);
        let row = |dl: Download| d.sources(&dl)[0].clone();
        assert_eq!(row(Download::Idle).button, Some(("Download", true)));
        let r = row(Download::Busy("downloading: 1 KB".into()));
        assert_eq!(r.button, Some(("Downloading…", false)));
        assert_eq!(r.line, Line::ok("Downloading: 1 KB"));
        let r = row(Download::Shown(Err("no network".into())));
        assert!(r.line.bad && r.line.text.contains("no network"));
        assert_eq!(r.button, Some(("Download", true)), "again");
        let d = desk(Mode::Setup, &dir, Some("0.9.59"));
        let r = &d.sources(&Download::Idle)[0];
        assert_eq!(r.button, Some(("Check for update", true)));
        assert_eq!(r.line, Line::ok("0.9.59, downloaded"));
        let _ = std::fs::remove_dir_all(&dir);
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
        assert!(matches!(d.state(), Download::Shown(Err(_))));
    }
}
