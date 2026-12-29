//! What the window starts its emulator with (`docs/frontend.md`, "Settings"): waffle-boot's
//! download on a helper thread (`cli::fetch`, only when the user clicks), and the [`Desk`], the
//! one state behind the Settings window and the choice of a device: each device's firmware and boot
//! source and which device is the current one ([`crate::setup`]), the settings
//! ([`crate::settings::Prefs`]), what the running emulator was started with, and so what waits for
//! a restart. The page is `crate::gui::settings`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::settings::{Change, Prefs};
use crate::setup::{self, BootChoice, Import, Setup, Setups};
use board::boot::BootSource;
use cli::fetch::{Fetched, Progress};
use images::Model::{self, Tx6};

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
    /// From the Settings window's own setup.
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
            Source::FlashDump => "Flash dump from a device",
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
    /// It can restart once waffle-boot is downloaded.
    pub fetch: bool,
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

/// A device the window can run ([`Desk::devices`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub model: Model,
    /// Its firmware's version; `None`: it has no firmware yet.
    pub firmware: Option<String>,
    /// What it starts with, as part of a sentence: `waffle-boot 0.9.59`.
    pub starts_with: String,
    /// It is the one the page shows and a restart runs.
    pub current: bool,
    /// This computer can run it.
    pub runs_here: bool,
}

/// A thing a device can start with, for the list in its row ([`Desk::starts`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Start {
    pub source: Source,
    pub text: String,
    /// It is the one chosen.
    pub now: bool,
    /// It asks for a file first.
    pub ask: bool,
    pub enabled: bool,
}

/// Whether this computer can run `model`.
fn runs_here(model: Model) -> bool {
    model != Tx6 || tx6::runs_here()
}

/// Everything a restart of the emulator would take up: the running one's against the page's is
/// what waits ([`Desk::waiting`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartWith {
    model: Model,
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
    /// Each device's firmware that is there to run, by its version (as [`Model::ALL`]).
    firmware: [Option<String>; Model::ALL.len()],
    /// Whether each device's firmware has a bootloader of its own.
    own_bootloaders: [bool; Model::ALL.len()],
    /// The current device's.
    version: Option<String>,
    os: bool,
    /// What the firmware lacks that the unit can start without.
    warning: Option<String>,
    own_bootloader: bool,
    waffle_boot: Option<String>,
    bootloader_file: bool,
    flash_file: bool,
}

/// The state behind the Settings window.
#[derive(Clone, Debug)]
pub struct Desk {
    pub mode: Mode,
    pub prefs: Prefs,
    /// The per-user folder, where the setup files are.
    dir: Option<PathBuf>,
    /// As the setup files have it. What follows here is of the current device.
    saved: Setups,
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
    unit: Option<Model>,
    /// "Download and start": the finished download starts the unit.
    start_after_download: bool,
    /// The current device was chosen with something missing and was not started since: its set-up
    /// steps are shown, whatever else runs.
    setting_up: bool,
}

/// The firmware's version for a person, when no file of it says one.
const NO_VERSION: &str = "imported";

/// A file's name, or all of it when it has none.
fn name(p: &Path) -> String {
    p.file_name()
        .map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into())
}

impl Desk {
    /// The state for a window in `mode` with the `saved` of the setup files (in `dir`) and `prefs`.
    /// `runs`: what the board file's boot source is (`None`: it was not started on one).
    /// `waffle_boot`: as for [`Desk::refresh`].
    pub fn new(
        mode: Mode,
        dir: Option<PathBuf>,
        saved: impl Into<Setups>,
        prefs: Prefs,
        runs: Option<&BootSource>,
        waffle_boot: Option<String>,
    ) -> Desk {
        let mut d = Desk {
            boot: BootChoice::default(),
            bootloader_file: None,
            flash_file: None,
            mode,
            prefs,
            dir,
            saved: saved.into(),
            running: None,
            again: false,
            facts: Facts::default(),
            unit: None,
            start_after_download: false,
            setting_up: false,
        };
        d.show_saved();
        // --board: the page starts at what that board boots
        if let (Mode::Board(_), Some(s)) = (&d.mode, runs) {
            d.choose(match s {
                BootSource::WaffleBoot => BootChoice::WaffleBoot,
                BootSource::Bootloader(p) => BootChoice::Bootloader(p.clone()),
                BootSource::Flash(p) => BootChoice::Flash(p.clone()),
            });
        }
        d.refresh(waffle_boot);
        if runs.is_some() || d.mode != Mode::Setup {
            d.running = Some(d.wanted());
        }
        d
    }

    /// The page as the current device's setup is saved.
    fn show_saved(&mut self) {
        let s = self.saved.now().clone();
        (self.bootloader_file, self.flash_file) = (s.bootloader_file, s.flash_file);
        self.choose(s.boot);
    }

    /// `boot` is the source chosen, its file the one its row shows.
    fn choose(&mut self, boot: BootChoice) {
        match &boot {
            BootChoice::Bootloader(p) => self.bootloader_file = Some(p.clone()),
            BootChoice::Flash(p) => self.flash_file = Some(p.clone()),
            _ => {}
        }
        self.boot = boot;
    }

    /// Look at the disk again: the imported firmware, the chosen files; `waffle_boot`: the
    /// downloaded waffle-boot's version (`board::boot::installed`).
    pub fn refresh(&mut self, waffle_boot: Option<String>) {
        let fw = self.saved.now().firmware.as_deref();
        let there = |p: &Option<PathBuf>| p.as_ref().is_some_and(|p| p.is_file());
        self.facts = Facts {
            firmware: Model::ALL.map(|m| {
                let f = self.saved.of(m).firmware.as_deref()?;
                let v = || setup::firmware_version(f).unwrap_or_else(|| NO_VERSION.into());
                setup::os_ldr(f).is_file().then(v)
            }),
            own_bootloaders: Model::ALL.map(|m| {
                let f = self.saved.of(m).firmware.as_deref();
                f.is_some_and(|f| setup::firmware_bootloader(f).is_file())
            }),
            warning: fw.and_then(setup::firmware_warning),
            version: fw.and_then(setup::firmware_version),
            os: fw.is_some_and(|f| setup::os_ldr(f).is_file()),
            own_bootloader: fw.is_some_and(|f| setup::firmware_bootloader(f).is_file()),
            waffle_boot,
            bootloader_file: there(&self.bootloader_file),
            flash_file: there(&self.flash_file),
        };
    }

    /// The unit the `--board` file is of.
    pub fn board_is_of(&mut self, model: Model) {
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

    /// The current device's setup as the page asks for it, to write the board file from.
    pub fn setup(&self) -> Setup {
        Setup {
            boot: self.boot.clone(),
            ..self.saved.now().clone()
        }
    }

    /// The devices, always in the order of [`Model::ALL`], as the last [`Desk::refresh`] found
    /// their firmware.
    pub fn devices(&self) -> Vec<Device> {
        let one = |model: Model| {
            let boot = if model == self.model() {
                self.boot()
            } else {
                self.saved.of(model).boot.on(model)
            };
            Device {
                model,
                firmware: self.facts.firmware[model as usize].clone(),
                starts_with: Desk::boot_name(&boot, self.facts.waffle_boot.as_deref()),
                current: model == self.model(),
                runs_here: runs_here(model),
            }
        };
        Model::ALL.into_iter().map(one).collect()
    }

    /// No device has firmware yet, and nothing runs: the window's first start.
    pub fn nothing_yet(&self) -> bool {
        self.first_run() && self.facts.firmware.iter().all(Option::is_none)
    }

    /// waffle-boot's version, once it is downloaded.
    pub fn waffle_boot(&self) -> Option<&str> {
        self.facts.waffle_boot.as_deref()
    }

    /// What `model` can start with; nothing for one whose board file says it.
    pub fn starts(&self, model: Model) -> Vec<Start> {
        let current = model == self.model();
        let tx6 = model == Tx6;
        if current && tx6 && self.board_mode() {
            return Vec::new();
        }
        let saved = self.saved.of(model);
        let (boot, bootloader, flash) = if current {
            (self.boot(), &self.bootloader_file, &self.flash_file)
        } else {
            (
                saved.boot.on(model),
                &saved.bootloader_file,
                &saved.flash_file,
            )
        };
        let now = Source::of(&boot);
        let one = |source: Source, text: String, ask: bool, enabled: bool| Start {
            source,
            text,
            now: now == source && !ask,
            ask,
            enabled,
        };
        let mut v = Vec::new();
        if !tx6 {
            let name = Desk::boot_name(&BootChoice::WaffleBoot, self.waffle_boot());
            v.push(one(Source::WaffleBoot, name, false, true));
        }
        let own = self.facts.own_bootloaders[model as usize] && !(current && self.board_mode());
        let own = own || (tx6 && !self.board_mode());
        v.push(one(
            Source::Firmware,
            "Its own bootloader".into(),
            false,
            own || now == Source::Firmware,
        ));
        if !tx6 {
            if let Some(p) = bootloader {
                let t = format!("Bootloader file {}", name(p));
                v.push(one(Source::BootloaderFile, t, false, true));
            }
            v.push(one(
                Source::BootloaderFile,
                "Bootloader file…".into(),
                true,
                true,
            ));
        }
        if let Some(p) = flash.as_ref().filter(|p| !tx6 || setup::is_tx6_flash(p)) {
            let t = format!("Flash dump {}", name(p));
            v.push(one(Source::FlashDump, t, false, true));
        }
        v.push(one(Source::FlashDump, "Flash dump…".into(), true, true));
        v
    }

    /// [`Desk::pick`] for `model`, the current device or another.
    pub fn pick_for(&mut self, model: Model, source: Source) -> (Pick, Result<(), String>) {
        if model == self.model() {
            return self.pick(source);
        }
        let s = self.saved.of_mut(model);
        let file = |p: &Option<PathBuf>| p.clone().filter(|p| p.is_file());
        let boot = match source {
            Source::WaffleBoot => Some(BootChoice::WaffleBoot),
            Source::Firmware => Some(BootChoice::Firmware),
            Source::BootloaderFile => file(&s.bootloader_file).map(BootChoice::Bootloader),
            Source::FlashDump => file(&s.flash_file).map(BootChoice::Flash),
        };
        let Some(boot) = boot else {
            return (Pick::AskFile, Ok(()));
        };
        s.boot = boot;
        (Pick::Chosen, self.save())
    }

    /// [`Desk::chose_file`] for `model`, the current device or another.
    pub fn chose_file_for(
        &mut self,
        model: Model,
        source: Source,
        path: PathBuf,
    ) -> Result<(), String> {
        if model == self.model() {
            return self.chose_file(source, path);
        }
        if source == Source::FlashDump {
            Desk::check_flash(model, &path)?;
        }
        let s = self.saved.of_mut(model);
        if source == Source::FlashDump {
            s.flash_file = Some(path.clone());
            s.boot = BootChoice::Flash(path);
        } else {
            s.bootloader_file = Some(path.clone());
            s.boot = BootChoice::Bootloader(path);
        }
        self.save()
    }

    /// Whether `path` can be a flash dump of `model`.
    fn check_flash(model: Model, path: &Path) -> Result<(), String> {
        if model == Tx6 && !setup::is_tx6_flash(path) {
            return Err(format!("{}: a TX-6's flash dump is 2 MiB long", name(path)));
        }
        Ok(())
    }

    /// Why the window cannot go to `model`, `runs` being whether this computer can run it.
    fn refuses(&self, model: Model, runs: bool) -> Option<String> {
        if let Mode::Board(b) = &self.mode {
            return Some(format!(
                "this window runs the board file {}; start emu-xy without --board to choose a \
                 device",
                name(b)
            ));
        }
        (!runs).then(|| format!("the {} does not run on this computer yet", model.title()))
    }

    /// Make `model` the current device, and save that. Nothing is started or stopped: a restart
    /// runs it, or, while something is missing, its set-up steps are shown
    /// ([`Desk::first_run`]). On an error nothing has changed.
    pub fn switch(&mut self, model: Model) -> Result<(), String> {
        if let Some(why) = self.refuses(model, runs_here(model)) {
            return Err(why);
        }
        let before = self.clone();
        if self.mode == Mode::Fake {
            // a device is asked for, and not the test pattern again
            (self.mode, self.running) = (Mode::Setup, None);
        }
        if self.saved.current != model {
            self.saved.current = model;
            self.show_saved();
        }
        self.start_after_download = false;
        self.refresh(self.facts.waffle_boot.clone());
        self.setting_up =
            self.mode == Mode::Setup && !self.is_running(model) && self.needs().is_some();
        let saved = self.save();
        if saved.is_err() {
            *self = before;
        }
        saved
    }

    /// The window has turned the running device off and started none, as it does for a current
    /// device that cannot start yet.
    pub fn turned_off(&mut self) {
        self.running = None;
        self.again = false;
    }

    /// The emulator was started on `model`.
    fn is_running(&self, model: Model) -> bool {
        self.running.as_ref().is_some_and(|r| r.model == model)
    }

    /// The board file names the firmware.
    fn board_mode(&self) -> bool {
        matches!(self.mode, Mode::Board(_))
    }

    /// The window shows the test pattern because it has nothing to start, or the current device
    /// was chosen and is not set up: the set-up steps are shown.
    pub fn first_run(&self) -> bool {
        self.mode == Mode::Setup && (self.running.is_none() || self.setting_up)
    }

    fn wanted(&self) -> StartWith {
        let p = self.prefs.now();
        StartWith {
            model: self.model(),
            firmware: (self.saved.now().firmware.clone()).filter(|_| !self.board_mode()),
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
        self.setting_up = false;
        self.again = false;
        self.running = Some(self.wanted());
    }

    /// The emulator process was started again with its own arguments: it read the settings, but
    /// runs the boot source and the firmware it had.
    pub fn settings_taken(&mut self) {
        let w = self.wanted();
        if let Some(r) = &mut self.running {
            *r = StartWith {
                model: r.model,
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
        self.saved.now().firmware.as_ref()?;
        let v = self.facts.version.clone();
        Some((v.unwrap_or_else(|| NO_VERSION.into()), self.facts.os))
    }

    /// The current device: the `--board` file's, else the one chosen last or whose firmware was
    /// imported last (the OP-XY before that).
    pub fn model(&self) -> Model {
        self.unit.unwrap_or(self.saved.current)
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
            Source::Firmware if self.saved.now().firmware.is_none() => {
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
                        r.model == self.model()
                            && Source::of(&r.boot) == source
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
                        None if tx6 => Line::ok("As a new device, its settings at their defaults"),
                        None => Line::ok(format!("Included with {}", self.firmware_name())),
                        Some(_) if self.board_mode() => {
                            Line::ok("Not with --board: the board file names the firmware")
                        }
                        Some(_) if self.saved.now().firmware.is_none() => {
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
                            "None chosen. A device's 2 MiB SPI flash, with its settings",
                        )
                    } else if source == Source::FlashDump {
                        (&self.flash_file, "None chosen. A device's 1 MiB SPI flash")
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

    /// How a device gets its firmware: any at the first start, else the current one's.
    fn get_firmware(&self) -> String {
        if self.nothing_yet() && self.saved.current == Model::default() {
            let which = if runs_here(Tx6) {
                "OP-XY, OP-1 Field or TX-6"
            } else {
                "OP-XY or OP-1 Field"
            };
            return format!(
                "emu-xy runs your own {which} firmware; none comes with it. Choose the folder it \
                 unpacks to, and emu-xy works out which device it is for"
            );
        }
        let more = if self.model() == Tx6 {
            " and ble/bin/ble.bin"
        } else {
            ""
        };
        format!(
            "Choose the folder your {} firmware unpacks to. It holds {}{more}",
            self.model().title(),
            setup::FIRMWARE_LAYOUT
        )
    }

    /// The set-up's two steps.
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
                (_, None) => Line::ok(self.get_firmware()),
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
                    "{}. The device starts by itself when it is done",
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
            _ if fetch => (
                Line::ok(
                    "With waffle-boot, an open-source bootloader. emu-xy downloads it from GitHub",
                ),
                have,
            ),
            (_, None) => (Line::ok(format!("With {with}")), have),
            _ if !have => (Line::ok(format!("With {with}")), false),
            (_, Some(l)) => (Line::bad(format!("First {l}")), false),
        };
        [
            first,
            Step {
                title: "Start the device",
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
            _ => match (&self.saved.now().firmware, self.facts.os) {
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
        if r.model != w.model {
            let mut run = format!("run the {}", w.model.title());
            if w.firmware.is_some() {
                run.push_str(&format!(" with {}", self.firmware_name()));
            }
            v.push((run, true));
        } else if r.firmware != w.firmware {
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
                line: Line::ok("Nothing runs yet"),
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
                        "Stopped: waffle-boot is not downloaded. The device starts by itself when \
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
                ..Bar::default()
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
                Some(n) => Line::bad(format!("From the next restart: {list}. First {n}")),
                None => Line::ok(format!("From the next restart: {list}")),
            },
            waiting: true,
            undo,
            restart: needs.is_none(),
            // a download is all it wants
            fetch: self.chosen() == Source::WaffleBoot
                && self.facts.waffle_boot.is_none()
                && self.firmware().is_some_and(|f| f.1),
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
        if source == Source::FlashDump {
            Desk::check_flash(self.model(), &path)?;
        }
        if source == Source::FlashDump {
            self.flash_file = Some(path.clone());
            self.saved.now_mut().flash_file = Some(path.clone());
            self.facts.flash_file = there;
            self.boot = BootChoice::Flash(path);
        } else {
            self.bootloader_file = Some(path.clone());
            self.saved.now_mut().bootloader_file = Some(path.clone());
            self.facts.bootloader_file = there;
            self.boot = BootChoice::Bootloader(path);
        }
        self.start_after_download = false;
        self.save()
    }

    /// A firmware was imported to `path`: it is that of the device it is for, which is the
    /// current one from now on. The other devices keep theirs.
    pub fn imported(&mut self, path: PathBuf) -> Result<(), String> {
        let model = setup::firmware_model(&path);
        self.again |= self
            .running
            .as_ref()
            .is_some_and(|r| r.firmware.as_ref() == Some(&path));
        if !runs_here(model) && !self.board_mode() {
            // it is kept for a computer that can
            self.saved.of_mut(model).firmware = Some(path);
            self.refresh(self.facts.waffle_boot.clone());
            return self.save();
        }
        if model != self.saved.current {
            let first = Model::ALL
                .iter()
                .all(|m| self.saved.of(*m).firmware.is_none());
            if first && *self.saved.of(model) == Setup::default() {
                // what was chosen before there was any firmware was chosen for this one
                *self.saved.of_mut(model) = std::mem::take(self.saved.now_mut());
                self.saved.current = model;
            } else {
                self.saved.current = model;
                if !self.board_mode() {
                    self.show_saved();
                }
            }
            self.setting_up &= !self.is_running(model);
        }
        self.saved.now_mut().firmware = Some(path);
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
        self.setting_up = false;
        if !self.board_mode() {
            if self.saved.current != r.model {
                self.saved.current = r.model;
                self.show_saved();
            }
            self.saved.now_mut().firmware = r.firmware;
        }
        self.choose(r.boot);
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

    /// Write the setup files: the firmware, the files, and the chosen source once it can start.
    fn save(&mut self) -> Result<(), String> {
        if !self.board_mode() && self.lacks(self.chosen()).is_none() {
            self.saved.now_mut().boot = self.boot.clone();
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
/// the window then shows the Settings window.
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

    /// The same for `model`, which its OS names.
    fn firmware_of(model: Model, at: &Path, v: &str) -> PathBuf {
        firmware(at, v, true);
        std::fs::write(setup::os_ldr(at), model.title()).unwrap();
        std::fs::create_dir_all(at.join("ble/bin")).unwrap();
        std::fs::write(at.join("ble/bin/ble.bin"), b"ble").unwrap();
        at.to_path_buf()
    }

    /// `s` in the `setup.txt` of `dir`, as the only setup.
    fn save(s: &Setup, dir: &Path) {
        Setups::from(s.clone()).save(dir).unwrap();
    }

    /// The current device's setup there.
    fn load(dir: &Path) -> Setup {
        Setups::load(dir).now().clone()
    }

    /// A window in `mode` with its per-user folder `dir`, `setup.txt` as it is there, started
    /// if the setup can.
    fn desk(mode: Mode, dir: &Path, waffle_boot: Option<&str>) -> Desk {
        let all = Setups::load(dir);
        let saved = all.now();
        let runs = saved
            .boot_source()
            .filter(|_| saved.missing_with(waffle_boot.is_some()).is_none());
        let (file, _) = Settings::load(Some(&dir.join("settings.txt")));
        Desk::new(
            mode,
            Some(dir.to_path_buf()),
            all,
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
            save(&first, &dir);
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
            assert_eq!(load(&dir).boot, other, "the next launch still starts");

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
            assert!(b
                .line
                .text
                .starts_with("From the next restart: start with "));
            assert_eq!(Source::of(&load(&dir).boot), s, "saved");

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
        let saved = Setup {
            firmware: Some(firmware(&dir.join("fw"), "1.2.1", true)),
            boot: BootChoice::Firmware,
            flash_file: Some(gone.clone()),
            ..Setup::default()
        };
        save(&saved, &dir);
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
        let saved = Setup {
            firmware: Some(firmware(&dir.join("fw"), "1.2.1", true)),
            ..Setup::default()
        };
        save(&saved, &dir);
        let mut d = desk(Mode::Setup, &dir, Some("0.9.59"));
        let (before, prefs) = (load(&dir), d.prefs.now().clone());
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
            "From the next restart: run firmware 1.3.0, start with the firmware's own bootloader, \
             sound off, audio delay 120 ms, USB MIDI on, fast start off"
        );
        assert_ne!(load(&dir), before);
        // a setting that acts at once is not waited for, nor undone
        d.prefs.set(&Change::Invert(true)).unwrap();
        d.undo().unwrap();
        assert!(!d.bar(None).waiting);
        assert_eq!(load(&dir), before, "setup.txt as it was");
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
        assert!(!b.waiting && !b.restart && b.line.text.contains("Nothing runs"));
        // 1 to do; 2 waits for it
        let [one, two] = d.steps(&idle.0, &idle.1);
        assert_eq!((one.done, one.button), (false, ("Choose folder…", true)));
        assert!(one.line.text.contains("works out which device"), "{one:?}");
        assert_eq!(two.button, ("Download and start", false));
        assert!(two.line.text.contains("With waffle-boot"), "{two:?}");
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
        assert!(two.line.text.contains("downloads it"), "{two:?}");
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
        k.imported(fw.clone()).unwrap();
        if !tx6::runs_here() {
            // it is kept for a build that has the TX-6, and the window stays as it was
            assert_eq!(Setups::load(&d).of(Tx6).firmware, Some(fw));
            assert_eq!((k.model(), k.chosen()), (Model::OpXy, Source::WaffleBoot));
            assert_eq!(k.needs().as_deref(), Some("choose the firmware folder"));
            std::fs::remove_dir_all(&d).ok();
            return;
        }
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

    /// Two devices set up: the OP-XY, which runs and is the current one, and the OP-1 Field.
    fn two(dir: &Path) -> (Desk, Setups) {
        let mut all = Setups::default();
        *all.of_mut(Model::OpXy) = Setup {
            firmware: Some(firmware_of(Model::OpXy, &dir.join("xy"), "1.2.1")),
            ..Setup::default()
        };
        *all.of_mut(Model::Op1Field) = Setup {
            firmware: Some(firmware_of(Model::Op1Field, &dir.join("field"), "1.6.0")),
            boot: BootChoice::Firmware,
            bootloader_file: Some("/b.ldr".into()),
            flash_file: Some("/f.bin".into()),
        };
        all.save(dir).unwrap();
        (desk(Mode::Setup, dir, Some("0.9.59")), all)
    }

    /// The current device and each one's firmware, as the window lists them.
    fn listed(d: &Desk) -> (Vec<Model>, Vec<Option<String>>) {
        let all = d.devices();
        assert_eq!(all.iter().map(|x| x.model).collect::<Vec<_>>(), Model::ALL);
        let current = all.iter().filter(|x| x.current).map(|x| x.model).collect();
        (current, all.into_iter().map(|x| x.firmware).collect())
    }

    #[test]
    fn a_firmware_is_its_devices_and_the_others_keep_theirs() {
        let dir = tmp("file");
        // an existing setup.txt, with one setup
        let xy = firmware_of(Model::OpXy, &dir.join("xy"), "1.2.1");
        let text = format!("boot = \"firmware\"\nfirmware = \"{}\"\n", xy.display());
        std::fs::write(dir.join(setup::SETUP_FILE), text).unwrap();
        let mut d = desk(Mode::Setup, &dir, Some("0.9.59"));
        assert!(!d.first_run() && d.waiting().is_empty(), "it runs on");
        assert_eq!(
            listed(&d),
            (vec![Model::OpXy], vec![Some("1.2.1".into()), None, None])
        );
        let before = load(&dir);
        // another device's: the current one, with a setup of its own
        let field = firmware_of(Model::Op1Field, &dir.join("field"), "1.2.1");
        d.imported(field.clone()).unwrap();
        assert_eq!(
            (d.model(), d.chosen()),
            (Model::Op1Field, Source::WaffleBoot)
        );
        assert!(
            !d.first_run(),
            "it waits for a restart, as a new firmware does"
        );
        assert_eq!(
            d.bar(None).line.text,
            "From the next restart: run the OP-1 Field with firmware 1.2.1, start with waffle-boot 0.9.59"
        );
        assert!(!row(&d, Source::Firmware).running, "that is the OP-XY's");
        let all = Setups::load(&dir);
        assert_eq!(
            (all.current, all.of(Model::OpXy)),
            (Model::Op1Field, &before)
        );
        assert_eq!(all.now().firmware, Some(field.clone()));
        d.started();
        assert!(row(&d, Source::WaffleBoot).running && d.waiting().is_empty());
        // and the first one's again: a newer version, with the choices it had
        let newer = firmware_of(Model::OpXy, &dir.join("xy2"), "1.3.0");
        d.imported(newer.clone()).unwrap();
        assert_eq!((d.model(), d.chosen()), (Model::OpXy, Source::Firmware));
        let all = Setups::load(&dir);
        assert_eq!(all.now().firmware, Some(newer));
        assert_eq!(all.of(Model::Op1Field).firmware, Some(field));
        let some = |v: &str| Some(v.to_string());
        assert_eq!(listed(&d).1, [some("1.3.0"), some("1.2.1"), None]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_was_chosen_before_any_firmware_is_for_the_first_ones_device() {
        let dir = tmp("before");
        let mut d = desk(Mode::Setup, &dir, None);
        let dump = dir.join("unit.bin");
        std::fs::write(&dump, b"x").unwrap();
        d.chose_file(Source::FlashDump, dump.clone()).unwrap();
        d.imported(firmware_of(Model::Op1Field, &dir.join("fw"), "1.6.0"))
            .unwrap();
        assert_eq!(
            (d.model(), d.chosen()),
            (Model::Op1Field, Source::FlashDump)
        );
        assert_eq!(d.needs(), None);
        let all = Setups::load(&dir);
        assert_eq!(all.now().boot, BootChoice::Flash(dump));
        assert_eq!(all.of(Model::OpXy), &Setup::default());
        // the next device's firmware brings nothing of it
        d.imported(firmware_of(Model::OpXy, &dir.join("xy"), "1.2.1"))
            .unwrap();
        assert_eq!(d.chosen(), Source::WaffleBoot);
        assert_eq!(row(&d, Source::FlashDump).file, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The list on the Settings window's page of devices: what each can start with, chosen for
    /// one that does not run as for one that does.
    #[test]
    fn what_each_device_can_start_with() {
        let dir = tmp("starts");
        let xy = firmware_of(Model::OpXy, &dir.join("xy"), "1.2.1");
        let field = firmware(&dir.join("field"), "1.6.0", false);
        let mut all = Setups::default();
        all.of_mut(Model::OpXy).firmware = Some(xy);
        all.of_mut(Model::Op1Field).firmware = Some(field);
        all.save(&dir).unwrap();
        let mut d = desk(Mode::Setup, &dir, Some("0.9.59"));
        // the names, the one chosen, and those that cannot be
        let list = |d: &Desk, m: Model| -> (Vec<String>, String, usize) {
            let v = d.starts(m);
            let now: Vec<_> = v.iter().filter(|s| s.now).collect();
            assert_eq!(now.len(), 1, "{v:?}");
            let off = v.iter().filter(|s| !s.enabled).count();
            let now = now[0].text.clone();
            (v.into_iter().map(|s| s.text).collect(), now, off)
        };
        let (own, file, dump) = ("Its own bootloader", "Bootloader file…", "Flash dump…");
        let wb = "waffle-boot 0.9.59";
        let xys = list(&d, Model::OpXy);
        assert_eq!(xys.0, [wb, own, file, dump]);
        assert_eq!((xys.1.as_str(), xys.2), (wb, 0));
        let fields = list(&d, Model::Op1Field);
        assert_eq!(fields.0, xys.0);
        assert_eq!(fields.2, 1, "its firmware has no bootloader");
        let tx6 = list(&d, Model::Tx6);
        assert_eq!(tx6.0, [own, dump], "waffle-boot is not for it");

        // for the one that does not run nothing waits, and the other's is as it was
        let ldr = dir.join("mine.ldr");
        std::fs::write(&ldr, b"x").unwrap();
        let asks = d.pick_for(Model::Op1Field, Source::BootloaderFile);
        assert_eq!(asks, (Pick::AskFile, Ok(())), "it has no such file");
        d.chose_file_for(Model::Op1Field, Source::BootloaderFile, ldr.clone())
            .unwrap();
        let fields = list(&d, Model::Op1Field);
        assert_eq!(fields.0, [wb, own, "Bootloader file mine.ldr", file, dump]);
        assert_eq!(fields.1, "Bootloader file mine.ldr");
        assert!(d.waiting().is_empty());
        assert_eq!(list(&d, Model::OpXy), xys);
        let saved = |m: Model| Setups::load(&dir).of(m).boot.clone();
        assert_eq!(saved(Model::Op1Field), BootChoice::Bootloader(ldr));
        d.pick_for(Model::Op1Field, Source::WaffleBoot).1.unwrap();
        assert_eq!(saved(Model::Op1Field), BootChoice::WaffleBoot);
        assert_eq!(list(&d, Model::Op1Field).1, wb);
        // for the one that runs it waits for a restart
        d.pick_for(Model::OpXy, Source::Firmware).1.unwrap();
        assert_eq!(d.waiting().len(), 1);
        assert_eq!(list(&d, Model::OpXy).1, own);

        // a TX-6's flash is told by its length
        let flash = dir.join("tx6.bin");
        std::fs::write(&flash, b"x").unwrap();
        let bad = d.chose_file_for(Model::Tx6, Source::FlashDump, flash.clone());
        assert!(bad.is_err_and(|e| e.contains("2 MiB")));
        std::fs::write(&flash, vec![0; 2 << 20]).unwrap();
        d.chose_file_for(Model::Tx6, Source::FlashDump, flash)
            .unwrap();
        assert_eq!(list(&d, Model::Tx6).1, "Flash dump tx6.bin");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_window_goes_from_one_device_to_the_other_and_back() {
        let dir = tmp("switch");
        let (mut d, mut all) = two(&dir);
        let devices = d.devices();
        assert_eq!(
            devices[1],
            Device {
                model: Model::Op1Field,
                firmware: Some("1.6.0".into()),
                starts_with: "the firmware's own bootloader".into(),
                current: false,
                runs_here: true,
            }
        );
        assert_eq!(devices[0].starts_with, "waffle-boot 0.9.59");
        assert_eq!(devices[2].runs_here, tx6::runs_here());
        assert_eq!(devices[2].firmware, None);

        d.switch(Model::Op1Field).unwrap();
        all.current = Model::Op1Field;
        assert_eq!(Setups::load(&dir), all, "saved, and nothing else changed");
        // the page is of that device
        assert_eq!(listed(&d).0, [Model::Op1Field]);
        assert_eq!(d.firmware(), Some(("1.6.0".into(), true)));
        assert_eq!(d.setup(), *all.now());
        assert_eq!((d.chosen(), d.needs()), (Source::Firmware, None));
        assert_eq!(row(&d, Source::FlashDump).file, Some("/f.bin".into()));
        assert!(!d.first_run() && d.on_setup());
        assert_eq!(
            d.bar(None).line.text,
            "From the next restart: run the OP-1 Field with firmware 1.6.0, start with the firmware's own \
             bootloader"
        );
        // back before it was started: nothing waits
        d.switch(Model::OpXy).unwrap();
        assert!(d.waiting().is_empty() && row(&d, Source::WaffleBoot).running);
        // there again, taken back
        d.switch(Model::Op1Field).unwrap();
        d.undo().unwrap();
        all.current = Model::OpXy;
        assert_eq!((d.model(), Setups::load(&dir)), (Model::OpXy, all.clone()));
        assert!(!d.bar(None).waiting);
        // and started
        d.switch(Model::Op1Field).unwrap();
        d.started();
        assert!(d.waiting().is_empty() && row(&d, Source::Firmware).running);
        // the next window starts on it
        let next = desk(Mode::Setup, &dir, Some("0.9.59"));
        assert_eq!(listed(&next).0, [Model::Op1Field]);
        assert!(!next.first_run() && next.waiting().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_change_that_is_taken_back_leaves_what_was_imported_for_another_device() {
        let dir = tmp("back");
        let (mut d, before) = two(&dir);
        let newer = firmware_of(Model::Op1Field, &dir.join("field2"), "1.7.0");
        d.imported(newer.clone()).unwrap();
        d.pick(Source::WaffleBoot).1.unwrap();
        d.undo().unwrap();
        let all = Setups::load(&dir);
        assert_eq!((all.current, all.now()), (Model::OpXy, before.now()));
        let field = all.of(Model::Op1Field);
        assert_eq!(
            (&field.firmware, &field.boot),
            (&Some(newer), &BootChoice::WaffleBoot)
        );
        assert!(d.waiting().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_device_without_firmware_shows_its_steps_whatever_else_is_set_up() {
        let dir = tmp("steps");
        let xy = firmware_of(Model::OpXy, &dir.join("xy"), "1.2.1");
        let saved = Setup {
            firmware: Some(xy.clone()),
            boot: BootChoice::Firmware,
            ..Setup::default()
        };
        save(&saved, &dir);
        let mut d = desk(Mode::Setup, &dir, None);
        assert!(!d.first_run());
        d.switch(Model::Op1Field).unwrap();
        assert!(d.first_run());
        assert_eq!(d.firmware(), None);
        assert_eq!(d.needs().as_deref(), Some("choose the firmware folder"));
        let idle = (Download::Idle, Import::Idle);
        let [one, two] = d.steps(&idle.0, &idle.1);
        assert!(!one.done && one.button.1 && !two.button.1);
        // the OP-XY still runs: said, with the way back, and no restart onto nothing
        let b = d.bar(None);
        assert!(b.undo && !b.restart, "{b:?}");
        assert!(
            b.line
                .text
                .contains("run the OP-1 Field, start with waffle-boot. First choose"),
            "{b:?}"
        );
        let mut back = d.clone();
        back.undo().unwrap();
        assert!(!back.first_run() && back.model() == Model::OpXy);
        // a firmware of the one that runs instead: no steps for it
        let mut other = d.clone();
        other.imported(xy.clone()).unwrap();
        assert!(!other.first_run() && other.model() == Model::OpXy);
        // turned off, with nothing started
        d.switch(Model::Op1Field).unwrap();
        d.turned_off();
        assert!(d.first_run() && d.waiting().is_empty());
        assert!(!d.bar(None).waiting);
        // the steps stay until it is started
        d.imported(firmware_of(Model::Op1Field, &dir.join("field"), "1.6.0"))
            .unwrap();
        let [one, two] = d.steps(&idle.0, &idle.1);
        assert!(d.first_run() && one.done && one.line.text.contains("1.6.0"));
        assert_eq!(two.button, ("Download and start", true));
        d.pick(Source::Firmware).1.unwrap();
        assert!(d.first_run() && d.needs().is_none());
        d.started();
        assert!(!d.first_run());
        // the next window begins with the steps when the current one has no firmware
        assert_eq!(Setups::load(&dir).of(Model::OpXy).firmware, Some(xy));
        let mut all = Setups::load(&dir);
        all.current = Model::Tx6;
        all.save(&dir).unwrap();
        assert!(desk(Mode::Setup, &dir, None).first_run());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_device_that_cannot_be_had_is_refused_and_nothing_changes() {
        let dir = tmp("refused");
        let (mut d, all) = two(&dir);
        assert_eq!(d.refuses(Model::Op1Field, true), None);
        assert_eq!(
            d.refuses(Tx6, false).as_deref(),
            Some("the TX-6 does not run on this computer yet")
        );
        assert_eq!(d.switch(Tx6).is_ok(), tx6::runs_here());
        // the board file says the device
        let mode = Mode::Board("/b/my.toml".into());
        let mut b = desk(mode, &dir, Some("0.9.59"));
        b.board_is_of(Model::Op1Field);
        assert_eq!(listed(&b).0, [Model::Op1Field]);
        all.save(&dir).unwrap();
        assert!(b.switch(Model::OpXy).unwrap_err().contains("my.toml"));
        assert!(b.waiting().is_empty() && !b.first_run());
        assert_eq!(Setups::load(&dir), all);
        // not saved: the device stays
        let mut n = desk(Mode::Setup, &dir, Some("0.9.59"));
        n.dir = None;
        assert!(n.switch(Model::Op1Field).is_err());
        assert!(n.model() == Model::OpXy && n.waiting().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_device_chosen_over_the_test_pattern_or_in_an_attached_window() {
        let dir = tmp("over");
        let (_, all) = two(&dir);
        // the pattern makes way, also for the device that was the current one
        for model in [Model::OpXy, Model::Op1Field] {
            let mut d = desk(Mode::Fake, &dir, Some("0.9.59"));
            assert!(!d.on_setup());
            d.switch(model).unwrap();
            assert!(d.on_setup() && d.needs().is_none());
            d.started();
            assert_eq!((d.mode.clone(), d.model()), (Mode::Setup, model));
            all.save(&dir).unwrap();
        }
        // the emulator is another window's: for the next one
        let mut d = desk(Mode::Attached, &dir, Some("0.9.59"));
        d.switch(Model::Op1Field).unwrap();
        let b = d.bar(None);
        assert!(!b.restart && b.undo && !d.first_run(), "{b:?}");
        assert!(b.line.text.contains("next window"), "{b:?}");
        assert_eq!(Setups::load(&dir).current, Model::Op1Field);
        let _ = std::fs::remove_dir_all(&dir);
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
        save(&saved, &dir);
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
        assert_eq!(load(&dir), saved, "for this run only");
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
