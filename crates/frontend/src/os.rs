//! [`OsPlatform`]: the [`Platform`] over the OS board (`board::os`, `board::os_io`; `docs/board.md`).
//!
//! The board is built from a board file exactly as `emu-xy run` builds it (its boot source,
//! `[os]`, `[cpu] tier`; `board::os::board_from_file`), with `cpu-bf` cores. Its I/O handle
//! (`board::os_io::OsIo`) gives the panel, the PSoC's LEDs and power state, the slave's DAC words
//! and the input log; inputs go through `OsBoard::send` at the current guest time, i.e. at the
//! slice boundary the runner calls [`Platform::push_input`] on (`crate::platform`).
//!
//! What the board file's `[run] limit_ns` and `[os] stall_ms` say is ignored: the window runs
//! until it is closed, and an idle OS (no new function entries) is not a reason to stop. So the
//! board is built with no observers (`board::os::Observers::NONE`, `docs/board.md` §Observers):
//! no function-entry or MMR hooks, no report marks.
//!
//! Recording writes the inputs the window applied, with their guest times, in the input-script
//! format (`devices::script`, `docs/devices/input_script.md`), so a session recorded from power-on
//! can be replayed headless with the same inputs at the same times: `emu-xy run <board>
//! --scenario <recording>` (bit-exactness against the window's run is not verified). Snapshots are the machine's
//! own (`bus::Machine::snapshot`); the board's progress marks are not in them.
//!
//! Fast start ([`OsPlatform::start`], [`crate::fast_start`], `docs/frontend.md` "Fast start"):
//! a board snapshot (`board::os_snap`, header and hashes checked) written at the main screen by
//! a run from reset that nothing touched, and restored at the next start instead of booting.

use crate::debug::{self, Breakpoints, DebugView, Stop, ViewRequest, WatchPoint, WatchStop};
use crate::fast_start::{self, FastStart, Mode, Restored, Save};
use crate::metrics::{self, CoreMetrics, CoreRun, Metrics, Names, RegionUse};
use crate::platform::{Frame, Input, Platform, PlatformError, Power, Saved, LEDS};
use crate::runner::Startup;
use crate::sampling::{inner, Runs, Sampler};
use crate::saves::{self, Keeper};
use crate::storage::{self, LiveCard, StorageCommand, StorageListing, StorageOutcome};
use board::os::{board_from_file, End, Observers, OsBoard};
use board::os_io::OsIo;
use board::os_snap::CardBase;
use board::{BoardFile, Tier};
use cpu_api::Cpu;
use devices::display::{GRAM_H, GRAM_W};
use devices::script::{self, Event};
use devices::usb::host::uac::UacHandle;
use std::path::{Path, PathBuf};

/// A `cpu-bf` core of the tier for CPU `role` (as `cli::run::build_core_for`), with the board's
/// code cache (`[cpu] code_cache`, `EMU_XY_CODE_CACHE`) when it is a translator.
fn build_core(cpu: &board::CpuSection, tier: Tier, role: &str) -> Box<dyn Cpu> {
    match tier {
        Tier::Interp => Box::new(cpu_bf::interp::Interp::new()),
        Tier::Model => {
            let cfg = cpu_bf::timing::TimingConfig::load(cpu.timing_overrides.as_deref())
                .unwrap_or_else(|e| {
                    eprintln!("[cpu] timing_overrides: {e}");
                    std::process::exit(2)
                });
            let mut i = cpu_bf::interp::Interp::new();
            i.keep_timing_model(cfg);
            Box::new(i)
        }
        Tier::Translator | Tier::Timed => {
            let mut t = cpu_bf::translate::Translator::new();
            if tier == Tier::Timed {
                let mut cfg = cpu_bf::timing::TimingConfig::load(cpu.timing_overrides.as_deref())
                    .unwrap_or_else(|e| {
                        eprintln!("[cpu] timing_overrides: {e}");
                        std::process::exit(2)
                    });
                cfg.slave = role == "slave";
                t.keep_timing_model(cfg);
            }
            if let Some(dir) = cpu.code_cache_dir() {
                if let Err(e) = t.set_code_cache(&dir, role) {
                    eprintln!("code cache: {e}");
                }
            }
            Box::new(t)
        }
    }
}

/// Keep what the translator compiles (`docs/frontend.md`, B1): the cores write their code cache
/// when they are dropped (the window closed), and with this also every `host::SAVE_EVERY` while
/// new blocks come in and on SIGINT or SIGTERM, from helper threads (`host`, the host-side
/// crate), so a killed window loses at most one period of compiles. Problems are reported on
/// stderr; the window runs either way.
pub fn keep_compiled_blocks() {
    host::keep_compiled_blocks("emu-xy-gui");
}

/// Load and check a board file for [`OsPlatform`]: it must have `[os]` and name `cpu-bf` cores.
/// Cheap (no images are read), so the binary calls it before it opens the window.
pub fn load_board_file(path: &Path) -> Result<BoardFile, String> {
    let file = BoardFile::load(path)?;
    if file.os.is_none() && file.model.on_the_board() {
        return Err(format!(
            "{}: no [os] table; the window runs the OS board only (docs/frontend.md)",
            path.display()
        ));
    }
    if let Some(w) = &file.monitor_watch {
        metrics::parse_watches(w).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(file)
}

/// Give `file` a USB host on the master's cable (`[usb] host = true`, the other `[usb]` keys
/// kept) for `--usb-midi`; false when it already had one.
pub fn with_usb_host(file: &mut BoardFile) -> bool {
    let u = file.usb.get_or_insert_with(Default::default);
    !std::mem::replace(&mut u.host, true)
}

/// Give `file` a USB host with the audio bridge (`[usb] host = true`, `audio = true`, the other
/// `[usb]` keys kept) for `--usb-audio`; false when it already had both.
pub fn with_usb_audio(file: &mut BoardFile) -> bool {
    let u = file.usb.get_or_insert_with(Default::default);
    let added = !u.host || !u.audio;
    u.host = true;
    u.audio = true;
    added
}

/// The OS board as a [`Platform`].
/// The storage edits waiting for the restart (the machine is stopped meanwhile): the edited
/// card (what the storage file now holds), or a reset to factory.
enum Pending {
    Edited(images::emmc::EmmcImage),
    Reset,
}

pub struct OsPlatform {
    b: OsBoard,
    io: OsIo,
    name: String,
    now: u64,
    /// The `(left, right)` DAC slots (`[io] audio_slots`).
    // observed: placeholder; which slots carry the main output is not known yet
    // (`board::os_io::DEFAULT_AUDIO_SLOTS`).
    slots: (usize, usize),
    blank: Frame,
    /// The recording file; each input is appended as it is applied, so quitting while
    /// recording (the runner sends no stop) still leaves a complete script.
    recording: Option<(PathBuf, std::fs::File)>,
    /// USB MIDI from the guest, gathered into messages.
    usb_midi: crate::usb_midi::Assembler,
    /// With `[usb] audio`: the sound is the guest's USB Audio capture stream (iso IN 0x85)
    /// instead of the DAC tap (`--usb-audio`, docs/frontend.md).
    usb_audio: Option<(UacHandle, u32)>,
    /// A run from reset with fast start on: the file to write and the mark, until written or
    /// skipped.
    save: Option<(PathBuf, u64)>,
    /// What reached the guest from outside since reset, if anything (the first: an input, USB
    /// MIDI, a snapshot load, a replay); a touched run does not write the fast-start file.
    touched: Option<&'static str>,
    /// Log lines for the status line, oldest first ([`Platform::take_message`]).
    messages: Vec<String>,
    /// The board file's function tables (`[names] functions`, `[os] functions`), for the
    /// profiles' names.
    names: Names,
    /// Each core's pc, sampled once a slice ([`metrics::Profile`], [`Sampler`]).
    sampler: Sampler,
    /// The debugger's breakpoints ([`crate::debug`]).
    bps: Breakpoints,
    /// A breakpoint the last step stopped at, for [`Platform::take_break`].
    hit: Option<(usize, u32)>,
    /// A watchpoint the last step stopped at, for [`Platform::take_watch`].
    watch: Option<WatchStop>,
    /// After a debugger stop: the next run first steps each core off the breakpoint it sits on.
    leave: bool,
    /// Why the debugger cannot arm breakpoints on this board, if it cannot.
    no_breaks: Option<String>,
    /// `[monitor] watch`.
    watches: Vec<metrics::Watch>,
    /// Whether the last step was a plain run ([`Platform::rewind_plain`]).
    plain: bool,
    /// The instruction history: `--history`'s, or a capture's (the history on demand,
    /// `crate::rewind`).
    history: Option<crate::history::History>,
    /// `--history` is on: the hooks stay, a rewind clears the rings.
    history_live: bool,
    /// The storage browser ([`crate::storage`]): the storage file (`[os] user_area`; `None` for
    /// a board started from a snapshot), the board file it is for, the last listing's
    /// fingerprint, and what the threads saving files to the host report.
    user_area: Option<PathBuf>,
    storage_board: String,
    listed: Option<u64>,
    /// The storage as edited since the machine stopped for it ([`Pending`]).
    pending: Option<Pending>,
    saved: (
        std::sync::mpsc::Sender<String>,
        std::sync::mpsc::Receiver<String>,
    ),
    /// Saves what the OS writes to its card in the storage file ([`crate::saves`]).
    keeper: Option<Keeper>,
    /// The storage file is the window's own (not one the board file names): the edits that
    /// replace it keep the one before.
    copies: bool,
    /// The board file, for the card it describes without a storage file, and whether this
    /// board has one; and what a snapshot says of this board's card (built at the first).
    file: BoardFile,
    stored_card: bool,
    card_base: Option<CardBase>,
}

/// [`OsPlatform`]'s rewind checkpoint: the board's, and whether the next step leaves a
/// breakpoint.
struct OsSaved {
    cp: board::os_snap::Checkpoint,
    leave: bool,
}

/// The cores the monitors show, with their names; the OP-1 Field has the first alone.
const CORES: [(bus::CoreId, &str); 2] =
    [(board::os::MASTER, "master"), (board::os::SLAVE, "slave")];

/// The cores of `file`'s unit.
fn cores_of(file: &BoardFile) -> &'static [(bus::CoreId, &'static str)] {
    match file.model {
        images::Model::OpXy => &CORES,
        images::Model::Op1Field | images::Model::Tx6 => &CORES[..1],
    }
}

/// Samples a profile holds: a second of 1 ms slices.
const PROFILE_SAMPLES: usize = 1000;

/// The board run to `until_ns` as [`Sampler::slice`] asks, keeping how the last run ended.
struct BoardRuns<'a> {
    b: &'a mut OsBoard,
    end: End,
}

impl Runs for BoardRuns<'_> {
    fn run_to(&mut self, until_ns: u64) -> bool {
        self.end = self.b.run(until_ns, u64::MAX, |_| false);
        matches!(self.end, End::Limit)
    }

    fn machine(&mut self) -> &bus::Machine {
        self.b.machine()
    }
}

fn inner_mut(cpu: &mut dyn Cpu) -> &mut dyn Cpu {
    if cpu.as_any().is::<rom::RomCore>() {
        return cpu
            .as_any_mut()
            .downcast_mut::<rom::RomCore>()
            .expect("checked")
            .inner_mut();
    }
    cpu
}

/// Turn on each core's written-page statistic (`cpu_bf::interp::Interp::track_writes`; not
/// state, no effect on the guest).
pub fn track_writes(b: &mut OsBoard) {
    let m = b.machine();
    for (id, _) in CORES {
        if usize::from(id.0) >= m.core_count() {
            continue;
        }
        let cpu = inner_mut(m.cpu_mut(id));
        if cpu.as_any().is::<cpu_bf::translate::Translator>() {
            if let Some(t) = cpu
                .as_any_mut()
                .downcast_mut::<cpu_bf::translate::Translator>()
            {
                t.interp_mut().track_writes(true);
            }
        } else if let Some(i) = cpu.as_any_mut().downcast_mut::<cpu_bf::interp::Interp>() {
            i.track_writes(true);
        }
    }
}

/// The board file's function tables, both merged (`board::names::NameTable`), then the symbols
/// of `[names] elf` (read with the board file), whose names win at a shared address and whose
/// sizes bound their functions; a table that does not load leaves its names out (the window
/// runs all the same).
pub fn load_names(file: &BoardFile) -> Names {
    let mut all = Vec::new();
    let os = file.os.as_ref().and_then(|o| o.functions.clone());
    for path in [file.functions.clone(), os].into_iter().flatten() {
        match board::names::NameTable::load(Some(&path), file.rom.as_deref(), 0) {
            Ok(t) => all.extend(t.names),
            Err(e) => eprintln!("emu-xy-gui: names: {e}"),
        }
    }
    // the tables' entries in their order (the later table wins at a shared address), the ELF's
    // after them
    let tables = all.into_iter().map(|(addr, name)| metrics::Sym {
        addr,
        size: 0,
        kind: metrics::SymKind::Func,
        name,
    });
    Names::from_symbols(tables.chain(file.elf_symbols.iter().cloned()))
}

/// An input script (`devices::script`), its host paths made absolute against its directory.
pub fn read_script(path: &Path) -> Result<Vec<Event>, PlatformError> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| PlatformError::Failed(format!("{}: {e}", path.display())))?;
    let mut events = script::parse(&text)
        .map_err(|e| PlatformError::Failed(format!("{}:{}: {}", path.display(), e.line, e.msg)))?;
    let dir = path.parent().unwrap_or(Path::new("."));
    script::resolve_paths(&mut events, dir).map_err(PlatformError::Failed)?;
    Ok(events)
}

/// Build and reset the board of `file` (or restore its `[os] restore`), not run.
fn build_board(file: &BoardFile) -> Result<OsBoard, PlatformError> {
    let tier = file.cpu.tier;
    board_from_file(
        file,
        build_core(&file.cpu, tier, "master"),
        build_core(&file.cpu, tier, "slave"),
        // the window shows the display, LEDs and audio and never asks for a report
        Observers::NONE,
    )
    .map_err(PlatformError::Failed)
}

impl OsPlatform {
    /// The unit's cores, with their names.
    fn cores(&self) -> &'static [(bus::CoreId, &'static str)] {
        cores_of(&self.file)
    }

    /// Build and reset the board of `file` (not run).
    pub fn new(file: &BoardFile) -> Result<OsPlatform, PlatformError> {
        OsPlatform::start(file, None)
    }

    /// Build the board of `file`, then with `fast` either restore its fast-start file (when
    /// there is one and the mode is [`Mode::On`]) or boot from reset and write the file at the
    /// mark ([`crate::fast_start`]). A file that does not restore is deleted and the board built
    /// again from reset. Each outcome is printed on stderr and queued for the status line.
    pub fn start(file: &BoardFile, fast: Option<&FastStart>) -> Result<OsPlatform, PlatformError> {
        OsPlatform::start_with(file, fast, &mut |_| {})
    }

    /// Queue `line` for the status line (it wins over the start's own notices).
    pub fn note(&mut self, line: String) {
        self.messages.push(line);
    }

    /// [`OsPlatform::start`], naming each phase to `report` as it begins (the window's start-up
    /// card): the board built (or an `[os] restore` snapshot restored), the fast-start file
    /// restored. Host-side only; the board is the same.
    pub fn start_with(
        file: &BoardFile,
        fast: Option<&FastStart>,
        report: &mut dyn FnMut(Startup),
    ) -> Result<OsPlatform, PlatformError> {
        let restore = file.os.as_ref().and_then(|o| o.restore.as_ref());
        report(match restore {
            Some(p) => Startup::new("Restoring a snapshot", p.display().to_string()),
            None => Startup::new("Building the board", "reading the images"),
        });
        let mut b = build_board(file)?;
        let mut messages = Vec::new();
        let mut save = None;
        let mut fast_started = false;
        let from_snapshot = restore.is_some();
        match fast {
            None => {}
            Some(_) if from_snapshot => messages.push(
                "fast start: off ([os] restore starts the board from another snapshot)".into(),
            ),
            Some(fs) => {
                let path = fs.path(b.snapshot_ident(), file);
                if fs.mode == Mode::On && path.is_file() {
                    report(Startup::new(
                        "Restoring the fast-start snapshot",
                        path.display().to_string(),
                    ));
                }
                let restored = match fs.mode {
                    Mode::On => fast_start::try_restore(&path, |p| b.restore_file(p)),
                    Mode::BootFromReset => Restored::Missing,
                };
                let mark_ms = fs.mark_ns / 1_000_000;
                match restored {
                    Restored::Done(line) => {
                        messages.push(line);
                        fast_started = true;
                        saves::has_start();
                    }
                    Restored::Refused(line) => {
                        report(Startup::new("Building the board", line.clone()));
                        messages.push(line);
                        // the refused restore may have written part of the machine
                        b = build_board(file)?;
                    }
                    Restored::Missing if fs.mode == Mode::BootFromReset => messages.push(format!(
                        "fast start: booting from reset (--boot-from-reset, or a reload); {} is written at \
                         {mark_ms} ms",
                        path.display()
                    )),
                    Restored::Missing => messages.push(format!(
                        "fast start: no {} yet, booting from reset; it is written at {mark_ms} ms",
                        path.display()
                    )),
                }
                if !fast_started {
                    save = Some((path, fs.mark_ns));
                }
            }
        }
        for m in &messages {
            eprintln!("emu-xy-gui: {m}");
        }
        let tier = file.cpu.tier;
        let io = b.io();
        let now = b.machine().now_ns();
        track_writes(&mut b);
        let usb_audio = b
            .usb
            .as_ref()
            .and_then(|u| u.audio.clone())
            .map(|h| (h, io.sample_rate()));
        Ok(OsPlatform {
            b,
            io,
            name: if fast_started {
                format!("OS BOARD ({}, FAST START)", tier.name())
            } else {
                format!("OS BOARD ({})", tier.name())
            },
            now,
            slots: file.io.audio_slots,
            blank: Frame {
                width: GRAM_W,
                height: GRAM_H,
                pixels: vec![0; (GRAM_W * GRAM_H) as usize],
                madctl: 0,
                display_on: false,
                sleeping: true,
                inverted: false,
                te_pulses: 0,
            },
            recording: None,
            usb_midi: Default::default(),
            usb_audio,
            save,
            touched: None,
            messages,
            names: load_names(file),
            // the longest quantum is the coarse one (a solo run is no longer, `board::os`)
            sampler: Sampler::new(
                &cores_of(file).iter().map(|c| c.0).collect::<Vec<_>>(),
                PROFILE_SAMPLES,
                2 * file.run.quantum_ns.unwrap_or(board::os::DEFAULT_QUANTUM_NS),
            ),
            bps: Breakpoints::new(cores_of(file).len()),
            hit: None,
            watch: None,
            leave: false,
            no_breaks: file
                .report_only
                .as_ref()
                .map(|_| "[report] only holds the cores' debugger traps (its gate)".to_string()),
            watches: match &file.monitor_watch {
                Some(w) => metrics::parse_watches(w).map_err(PlatformError::Failed)?,
                None => Vec::new(),
            },
            plain: true,
            history: None,
            history_live: false,
            user_area: file.os.as_ref().and_then(|o| o.user_area.clone()),
            storage_board: String::new(),
            listed: None,
            pending: None,
            saved: std::sync::mpsc::channel(),
            keeper: None,
            copies: false,
            file: file.clone(),
            stored_card: file
                .os
                .as_ref()
                .is_some_and(|o| o.user_area.is_some() && o.restore.is_none()),
            card_base: None,
        })
    }

    /// `--scenario` (`docs/frontend.md`): `events` at their own guest times from power-on, as
    /// `emu-xy run --scenario` sends them. Only on a board that has not run yet: one restored
    /// from a snapshot (`[os] restore`, a fast start) is refused. The run counts as touched, so it
    /// writes no fast-start file. Returns how many events were sent.
    pub fn apply_scenario(&mut self, events: Vec<Event>) -> Result<usize, PlatformError> {
        if self.now != 0 {
            return Err(PlatformError::Failed(format!(
                "--scenario starts from power-on, but this board starts at {} ns (a snapshot)",
                self.now
            )));
        }
        self.touch("a scenario");
        let n = events.len();
        for e in events {
            self.b.send(e.at_ns, e.input);
        }
        Ok(n)
    }

    /// [`load_board_file`] then [`OsPlatform::new`].
    pub fn from_path(path: &Path) -> Result<OsPlatform, PlatformError> {
        let file = load_board_file(path).map_err(PlatformError::Failed)?;
        OsPlatform::new(&file)
    }

    /// The storage browser's file (`crate::storage::apply`) and the board file it is for.
    pub fn set_storage(&mut self, file: Option<PathBuf>, board: &Path) {
        self.user_area = file;
        self.storage_board = board.display().to_string();
    }

    /// Save what the OS writes to its card in the storage file of [`OsPlatform::set_storage`]
    /// from now on ([`crate::saves`]; a file only the window writes: edits keep the one
    /// before). With `unit` false only the Storage tab's edits write it.
    pub fn keep_storage(&mut self, unit: bool) {
        let Some(path) = self.user_area.clone().filter(|_| self.keeper.is_none()) else {
            return;
        };
        self.copies = true;
        if !unit {
            return;
        }
        let mark_ns = FastStart::new(&self.file, PathBuf::new(), Mode::On).mark_ns;
        // restored at the mark: the card as it stands is what the next start comes up with
        let mark = (self.now == 0).then_some(mark_ns);
        let out = self.saved.0.clone();
        match Keeper::new(&self.b.card, &path, &self.storage_board, mark, out) {
            Ok(k) => self.keeper = Some(k),
            Err(e) => self.note(format!("storage: the device's saves are not kept: {e}")),
        }
    }

    /// What a snapshot taken now says of the card its changes lie on.
    fn card_base(&mut self) -> Result<&CardBase, String> {
        if self.card_base.is_none() {
            let here = self.b.card.borrow().base();
            self.card_base = Some(if self.stored_card {
                CardBase::new(&here, &board::os::factory_card(&self.file)?)
            } else {
                CardBase::new(&here, &here)
            });
        }
        Ok(self.card_base.as_ref().expect("just made"))
    }

    /// The machine of the window snapshot `buf` (the file at `path`), with its card.
    fn restore_window_snapshot(&mut self, buf: &[u8], path: &Path) -> Result<(), String> {
        let mut s = buf;
        self.b
            .machine()
            .restore(&mut s)
            .map_err(|e| e.to_string())?;
        if s.is_empty() {
            // one of a build that did not name its card: right only on the same storage
            let time = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
            let stored = self.user_area.as_deref().filter(|_| self.stored_card);
            return match stored {
                Some(u) if time(u) > time(path) => Err(
                    "it does not say which storage it was taken on, and the storage has changed \
                     since: it cannot be put on this one"
                        .into(),
                ),
                _ => Ok(()),
            };
        }
        let c = CardBase::read(&mut s).map_err(|e| e.to_string())?;
        if !s.is_empty() {
            return Err(format!("{} bytes left over", s.len()));
        }
        let factory = if self.stored_card && !c.is_on(&self.b.card.borrow().base()) {
            Some(board::os::factory_card(&self.file)?)
        } else {
            None
        };
        self.b.rebase_card(&c, factory.as_ref())
    }

    /// Lines the threads saving files to the host sent, for the status line.
    fn saved_lines(&mut self) -> Option<String> {
        let mut last = None;
        while let Ok(m) = self.saved.1.try_recv() {
            eprintln!("emu-xy-gui: {m}");
            last = Some(m);
        }
        last
    }

    /// Keep each core's last `n` executed pcs for the debugger (`--history`,
    /// [`crate::history`]): the interpreter's `insn` hook on each core, so a translating core
    /// runs in its interpreter from now on (the same guest, slower). Not state.
    pub fn set_history(&mut self, n: usize) {
        let h = crate::history::History::new(self.cores().len(), n);
        self.hooks(Some(&h));
        self.history = Some(h);
        self.history_live = true;
    }

    /// Each core's `insn` hook into `h`'s ring, or none.
    fn hooks(&mut self, h: Option<&crate::history::History>) {
        let m = self.b.machine();
        for (k, (id, _)) in CORES.iter().enumerate() {
            if usize::from(id.0) >= m.core_count() {
                continue;
            }
            let cpu = inner_mut(m.cpu_mut(*id));
            if let Some(t) = cpu
                .as_any_mut()
                .downcast_mut::<cpu_bf::translate::Translator>()
            {
                t.interp_mut().set_insn_hook(h.map(|h| h.hook(k)));
            } else if let Some(i) = cpu.as_any_mut().downcast_mut::<cpu_bf::interp::Interp>() {
                i.set_insn_hook(h.map(|h| h.hook(k)));
            }
        }
    }

    /// The board's I/O handle (input log, raw audio, PSoC state).
    pub fn io(&self) -> &OsIo {
        &self.io
    }

    /// The board.
    pub fn board(&mut self) -> &mut OsBoard {
        &mut self.b
    }

    /// Do `write`, which replaces the storage file, with nothing of this machine written to it
    /// from there on; after an error the machine goes on as before.
    fn write_storage<T>(
        &mut self,
        write: impl FnOnce(&OsPlatform) -> std::io::Result<T>,
    ) -> std::io::Result<T> {
        let on = self.keeper.as_ref().is_some_and(Keeper::is_on);
        if let Some(k) = &mut self.keeper {
            k.off();
        }
        let r = write(self);
        if let (Err(_), true, Some(k)) = (&r, on, &mut self.keeper) {
            k.on_again();
        }
        r
    }

    /// Note that `what` reached the guest from outside (the first one is kept).
    fn touch(&mut self, what: &'static str) {
        self.touched.get_or_insert(what);
    }

    /// How a debugger run or step ended, for the platform's callers: a breakpoint is recorded
    /// (and the cores are stepped off breakpoints at the next run); a halt or nothing left to
    /// run is an error, as a slice's would be.
    /// Whether a core made a watched access since the last look: kept for
    /// [`Platform::take_watch`], and the run counts as touched like a breakpoint's.
    fn watch_stopped(&mut self) -> bool {
        match debug::take_watch_stop(self.b.machine()) {
            Some(w) => {
                self.watch = Some(w);
                self.touch("the debugger");
                true
            }
            None => false,
        }
    }

    fn debug_stop(&mut self, s: Stop) -> Result<Option<(usize, u32)>, PlatformError> {
        // the guest no longer runs as an untouched boot would: no fast-start file from here
        self.touch("the debugger");
        self.leave = true;
        match s {
            Stop::Stepped => Ok(None),
            Stop::Hit { core, pc } => Ok(Some((core, pc))),
            Stop::Halted { core, what } => {
                Err(PlatformError::Failed(format!("core {core}: {what}")))
            }
            Stop::Stuck => Err(PlatformError::Failed(
                "the machine has nothing to run".into(),
            )),
        }
    }

    /// At a step boundary: write the fast-start file once the mark is reached, if this run is
    /// still the untouched boot from reset.
    fn fast_start_save(&mut self) {
        let Some((path, mark_ns)) = &self.save else {
            return;
        };
        let line = match fast_start::save_decision(self.now, *mark_ns, self.touched) {
            Save::NotYet => return,
            Save::Write => match fast_start::write(path, |p| self.b.snapshot_file(p)) {
                Ok(l) => {
                    saves::has_start();
                    match fast_start::prune(path) {
                        0 => l,
                        n => format!("{l}, {n} older of this configuration deleted"),
                    }
                }
                Err(l) => l,
            },
            Save::Skip(l) => l,
        };
        eprintln!("emu-xy-gui: {line}");
        self.messages.push(line);
        self.save = None;
    }
}

/// A DAC word, or a USB Audio sample (left-justified to 32 bits by the bridge), as a float in
/// [-1, 1).
// observed: placeholder scaling; the codec's word format on this port is not modelled yet.
fn sample(v: i32) -> f32 {
    v as f32 / 2_147_483_648.0
}

impl Platform for OsPlatform {
    fn name(&self) -> String {
        self.name.clone()
    }

    fn model(&self) -> images::Model {
        self.file.model
    }

    fn guest_ns(&self) -> u64 {
        self.now
    }

    /// The slice runs in pieces, to its sample point and on to its end, each core sampled at
    /// the point ([`Sampler::slice`]): a run stops only between quanta and the board's loop
    /// carries nothing from one run to the next, so the machine runs the same quanta as in one
    /// piece (`tests/monitor_no_effect.rs`).
    fn step(&mut self, ns: u64) -> Result<(), PlatformError> {
        self.plain = true;
        // resuming from a debugger stop: off the breakpoints the cores sit on first
        if std::mem::take(&mut self.leave) {
            // a leave inside the stopped quantum is the plain run's instruction; one that
            // completes quanta (a ROM call stepped through) skips their end (`debug::step_machine`)
            let quanta = self.b.machine().stats().quanta;
            let left = self.bps.leave(self.b.machine());
            self.plain = self.b.machine().stats().quanta == quanta;
            if self.watch_stopped() {
                self.now = self.b.machine().now_ns();
                return Ok(());
            }
            if let Some(s) = left {
                self.now = self.b.machine().now_ns();
                self.hit = self.debug_stop(s)?;
                return Ok(());
            }
        }
        let mut r = BoardRuns {
            b: &mut self.b,
            end: End::Limit,
        };
        self.sampler.slice(&mut r, ns, &self.names);
        let end = r.end;
        self.now = self.b.machine().now_ns();
        // a watchpoint: the core stopped after the access (the board's run reports the stop as
        // a halt of that core, which has not halted), or, at a ROM entry the model serviced, ran
        // on to the slice's end; either way the guest waits for the window
        if self.watch_stopped() {
            return Ok(());
        }
        match end {
            End::Limit | End::Reached | End::Stall => {
                self.fast_start_save();
                if let Some(k) = &mut self.keeper {
                    k.step(&self.b.card, self.now, self.touched.is_some());
                }
                Ok(())
            }
            // one of the debugger's breakpoints: the board's run reports a trap as a halt of
            // that core, which has not halted (`board::os::OsBoard::run`)
            End::Halt(core, _)
                if self.bps.any()
                    && !matches!(
                        self.b.machine().core_state(bus::CoreId(core)),
                        bus::CoreState::Halted(_)
                    )
                    && self
                        .bps
                        .hit_at(self.b.machine(), usize::from(core))
                        .is_some() =>
            {
                let pc = self.b.machine().cpu(bus::CoreId(core)).regs().pc;
                self.hit = self.debug_stop(Stop::Hit {
                    core: usize::from(core),
                    pc,
                })?;
                Ok(())
            }
            End::Halt(core, what) => Err(PlatformError::Failed(format!("core {core}: {what}"))),
            End::Stuck => Err(PlatformError::Failed(
                "the machine has nothing to run".into(),
            )),
        }
    }

    fn frame(&self) -> Frame {
        self.io.frame().unwrap_or_else(|| self.blank.clone())
    }

    fn frame_after(&self, last: Option<&Frame>) -> (Option<Frame>, u64) {
        let Some(d) = &self.io.display else {
            return (last.is_none().then(|| self.blank.clone()), 0);
        };
        d.with(|p| {
            let same = last.is_some_and(|l| p.same_picture(l));
            ((!same).then(|| p.frame()), p.te_pulses())
        })
    }

    fn leds(&self) -> [u16; LEDS] {
        self.io.leds()
    }

    fn power(&self) -> Power {
        let p = self.io.psoc();
        Power {
            mode: p.power_mode,
            battery: p.battery,
        }
    }

    fn push_input(&mut self, input: Input) {
        self.touch("an input");
        let at = self.b.send(self.now, input.clone());
        if let Some((path, f)) = &mut self.recording {
            use std::io::Write as _;
            let line = script::format(&[Event { at_ns: at, input }]);
            if let Err(e) = f.write_all(line.as_bytes()).and_then(|()| f.flush()) {
                // push_input cannot fail; the next stop reports nothing, so say it here
                eprintln!("emu-xy-gui: recording {}: {e}", path.display());
                self.recording = None;
            }
        }
    }

    /// Through `board::os_usb::midi_send` at the current guest time (needs `[usb] host`; not
    /// recorded: a recording holds the input-script events only).
    fn push_usb_midi(&mut self, msg: &[u8]) {
        self.touch("USB MIDI");
        board::os_usb::midi_send(&mut self.b, msg);
    }

    fn pull_usb_midi(&mut self, out: &mut Vec<Vec<u8>>) {
        let p = board::os_usb::midi_receive(&self.b);
        self.usb_midi.push(&p, out);
    }

    fn pull_audio(&mut self, out: &mut Vec<[f32; 2]>) -> u32 {
        let a = self.io.take_audio();
        if let Some((h, tap_rate)) = &self.usb_audio {
            // the tap is drained all the same, so it does not grow
            let rate = match h.formats().0 {
                Some(f) => f.rate,
                None => *tap_rate, // not started yet: silence at the tap's rate
            };
            out.extend(
                h.take_captured()
                    .into_iter()
                    .map(|[l, r]| [sample(l), sample(r)]),
            );
            return rate;
        }
        out.extend(
            a.stereo(self.slots)
                .into_iter()
                .map(|[l, r]| [sample(l), sample(r)]),
        );
        self.io.sample_rate()
    }

    fn save_snapshot(&mut self, path: &Path) -> Result<(), PlatformError> {
        let mut buf = Vec::new();
        self.b
            .machine()
            .snapshot(&mut buf)
            .map_err(|e| PlatformError::Failed(format!("snapshot: {e}")))?;
        self.card_base()
            .and_then(|c| c.write(&mut buf).map_err(|e| e.to_string()))
            .map_err(|e| PlatformError::Failed(format!("snapshot: {e}")))?;
        std::fs::write(path, buf)
            .map_err(|e| PlatformError::Failed(format!("{}: {e}", path.display())))
    }

    fn load_snapshot(&mut self, path: &Path) -> Result<(), PlatformError> {
        let buf = std::fs::read(path)
            .map_err(|e| PlatformError::Failed(format!("{}: {e}", path.display())))?;
        if let Some(k) = &mut self.keeper {
            k.before_load(&self.b.card, self.touched.is_some());
        }
        // one that does not load leaves the guest as it was
        let before = self.b.checkpoint(None);
        if let Err(e) = self.restore_window_snapshot(&buf, path) {
            self.b
                .restore_checkpoint(&before)
                .map_err(|e| PlatformError::Failed(format!("restore: going back: {e}")))?;
            return Err(PlatformError::Failed(format!("restore: {e}")));
        }
        self.touch("a snapshot load");
        if let Some(k) = &mut self.keeper {
            k.after_load(&self.b.card);
        }
        self.now = self.b.machine().now_ns();
        self.sampler.clear();
        Ok(())
    }

    fn rewind_save(&mut self, prev: Option<&Saved>) -> Result<Saved, PlatformError> {
        let prev = prev.and_then(|s| s.data.downcast_ref::<OsSaved>());
        let cp = self.b.checkpoint(prev.map(|p| &p.cp));
        Ok(Saved {
            guest_ns: self.now,
            bytes: cp.bytes(),
            new_bytes: cp.new_bytes(),
            data: Box::new(OsSaved {
                cp,
                leave: self.leave,
            }),
        })
    }

    fn rewind_load(&mut self, s: &Saved) -> Result<(), PlatformError> {
        let s = s
            .data
            .downcast_ref::<OsSaved>()
            .ok_or_else(|| PlatformError::Failed("rewind: not this platform's".into()))?;
        if let Some(k) = &mut self.keeper {
            k.before_load(&self.b.card, self.touched.is_some());
        }
        self.b
            .restore_checkpoint(&s.cp)
            .map_err(|e| PlatformError::Failed(format!("rewind: {e}")))?;
        if let Some(k) = &mut self.keeper {
            k.after_load(&self.b.card);
        }
        // the guest no longer runs as an untouched boot would
        self.touch("a rewind");
        self.now = self.b.machine().now_ns();
        self.sampler.clear();
        self.usb_midi = Default::default();
        self.hit = None;
        self.watch = None;
        self.leave = s.leave;
        // a hit or access the CPU kept from before is not this state's
        let _ = debug::take_watch_stop(self.b.machine());
        if let (Some(h), true) = (&self.history, self.history_live) {
            h.clear();
        }
        Ok(())
    }

    fn rewind_same(&mut self, s: &Saved) -> Option<bool> {
        let s = s.data.downcast_ref::<OsSaved>()?;
        let now = self.b.checkpoint(Some(&s.cp));
        Some(now.same_as(&s.cp) && self.leave == s.leave)
    }

    fn history_capturable(&self) -> bool {
        !self.history_live
    }

    fn history_start(&mut self, n: usize) -> Result<(), PlatformError> {
        if self.history_live {
            return Err(PlatformError::Failed("--history is on".into()));
        }
        let h = crate::history::History::new(self.cores().len(), n);
        self.hooks(Some(&h));
        self.history = Some(h);
        Ok(())
    }

    fn history_hooks(&mut self, on: bool) {
        if self.history_live {
            return;
        }
        let h = if on { self.history.clone() } else { None };
        self.hooks(h.as_ref());
    }

    fn history_drop(&mut self) {
        if !self.history_live {
            self.hooks(None);
            self.history = None;
        }
    }

    fn history_held(&self) -> Vec<usize> {
        self.history.as_ref().map_or_else(Vec::new, |h| h.held())
    }

    fn rewind_position(&self) -> u64 {
        let m = self.b.machine_ref();
        CORES
            .iter()
            .filter(|(id, _)| usize::from(id.0) < m.core_count())
            .map(|(id, _)| m.core_cycles(*id))
            .sum()
    }

    fn rewind_plain(&self) -> bool {
        self.plain
    }

    fn rewind_landed(&mut self, at_stop: bool) {
        self.leave = at_stop;
    }

    fn metrics(&mut self, out: &mut Metrics) {
        out.guest_ns = self.now;
        // devices first: the machine is borrowed below
        let mut io = Vec::new();
        {
            let card = self.b.card.borrow();
            io.push((
                "eMMC written".to_string(),
                format!("{} sectors", card.changed_sectors()),
            ));
            io.push((
                "eMMC cache".to_string(),
                format!(
                    "{} sectors, {} flushes",
                    card.cached_sectors(),
                    card.flushes()
                ),
            ));
        }
        io.push((
            "flash written".to_string(),
            metrics::bytes(self.b.flash.changed_bytes() as u64),
        ));
        io.push((
            "USB host".to_string(),
            match &self.b.usb {
                Some(u) => format!("{:?}", u.state()),
                None => "none".to_string(),
            },
        ));
        io.push((
            "inputs queued".to_string(),
            self.io.pending_inputs().to_string(),
        ));
        out.io = io;
        let names = &self.names;
        let m = self.b.machine();
        let n = m.core_count().min(CORES.len());
        out.cores.resize_with(n, CoreMetrics::default);
        for (i, (id, name)) in CORES.iter().enumerate().take(n) {
            let c = &mut out.cores[i];
            c.name = name.to_string();
            c.hz = m.core_hz(*id);
            c.executed = m.stats().executed.get(i).copied().unwrap_or(0);
            c.run = match m.core_state(*id) {
                bus::CoreState::Running => CoreRun::Running,
                bus::CoreState::Idle => CoreRun::Idle,
                _ => CoreRun::Halted,
            };
            let cpu = inner(m.cpu(*id));
            let r = cpu.regs();
            (c.pc, c.sp, c.ipend) = (r.pc, r.sp, r.ipend);
            c.instructions = cpu.instructions();
            let tr = cpu.as_any().downcast_ref::<cpu_bf::translate::Translator>();
            let interp = tr
                .map(|t| t.interp())
                .or_else(|| cpu.as_any().downcast_ref::<cpu_bf::interp::Interp>());
            c.translator = tr.map(|t| metrics::TranslatorFigures {
                blocks: t.cached_blocks(),
                // `blocks_compiled` counts every installed block, singles and code-cache hits
                // included; what Cranelift compiled is that less the hits.
                compiled: t.stats.blocks_compiled.saturating_sub(t.stats.cache_hits),
                compile_us: t.stats.compile_us,
                cache_hits: t.stats.cache_hits,
                cache_misses: t.stats.cache_misses,
                code_bytes: t.code_bytes(),
                invalidations: t.stats.invalidations,
            });
            c.regions.clear();
            for reg in m.bus(*id).map().regions() {
                if reg.kind == bus::RegionKind::Ram {
                    c.regions.push(RegionUse {
                        name: reg.name.to_string(),
                        base: reg.base,
                        size: reg.size,
                        written: interp.and_then(|i| i.written_bytes(reg.base, reg.size)),
                    });
                }
            }
            if let Some(p) = self.sampler.profile(i) {
                c.samples = p.len() as u32;
                c.top = metrics::places(names, &p.top(usize::MAX), crate::ui::WHERE_MAX);
            }
        }
        // the watches: RAM or ROM through the bus's copy (no device is read)
        out.watches = self
            .watches
            .iter()
            .map(|w| {
                let bytes = CORES
                    .get(w.core)
                    .filter(|(id, _)| usize::from(id.0) < n)
                    .and_then(|(id, _)| m.bus(*id).memory(w.addr, usize::from(w.width)));
                (w.name.clone(), metrics::watch_value(w, bytes))
            })
            .collect();
    }

    fn set_breakpoints(&mut self, core: usize, addrs: &[u32]) -> Result<(), PlatformError> {
        if let (Some(why), false) = (&self.no_breaks, addrs.is_empty()) {
            return Err(PlatformError::Unsupported(why.clone()));
        }
        self.bps
            .set(self.b.machine(), core, addrs)
            .map_err(PlatformError::Failed)?;
        // a core may sit on a new breakpoint: a resume executes it rather than stopping there
        self.leave = true;
        Ok(())
    }

    fn step_instruction(&mut self, core: usize) -> Result<Option<(usize, u32)>, PlatformError> {
        if core >= self.b.machine().core_count().min(CORES.len()) {
            return Err(PlatformError::Failed(format!("no core {core}")));
        }
        let s = self.bps.step(self.b.machine(), core);
        self.now = self.b.machine().now_ns();
        // a watched access in the step (by either core): the step ends there
        if self.watch_stopped() {
            return Ok(None);
        }
        self.debug_stop(s)
    }

    fn set_watchpoints(&mut self, core: usize, list: &[WatchPoint]) -> Result<(), PlatformError> {
        if core >= self.cores().len() {
            return Err(PlatformError::Failed(format!("no core {core}")));
        }
        debug::set_watches(self.b.machine(), core, list).map_err(PlatformError::Failed)
    }

    fn take_watch(&mut self) -> Option<WatchStop> {
        self.watch.take()
    }

    fn add_watch(&mut self, w: metrics::Watch) -> Result<(), PlatformError> {
        if w.core >= self.cores().len() || ![1, 2, 4].contains(&w.width) {
            return Err(PlatformError::Failed(format!(
                "watch {}: core master or slave, width 1, 2 or 4",
                w.name
            )));
        }
        match self.watches.iter_mut().find(|x| x.name == w.name) {
            Some(x) => *x = w,
            None => self.watches.push(w),
        }
        Ok(())
    }

    fn remove_watch(&mut self, name: &str) -> Result<(), PlatformError> {
        let before = self.watches.len();
        self.watches.retain(|w| w.name != name);
        if self.watches.len() == before {
            return Err(PlatformError::Failed(format!("no watch named {name}")));
        }
        Ok(())
    }

    fn take_break(&mut self) -> Option<(usize, u32)> {
        self.hit.take()
    }

    fn debug_view(&mut self, req: &ViewRequest, out: &mut DebugView) {
        let cores = self.cores();
        debug::fill_view(self.b.machine(), cores, req, out);
        let m = self.b.machine_ref();
        for (k, c) in out.cores.iter_mut().enumerate() {
            c.history.clear();
            let Some(h) = &self.history else { continue };
            let bus = m.bus(CORES[k].0);
            c.history
                .extend(h.last(k, crate::history::SHOWN).into_iter().map(|pc| {
                    let len = bus
                        .memory(pc, 8)
                        .or_else(|| bus.memory(pc, 2))
                        .and_then(|b| cpu_bf::decode::decode(b).ok())
                        .map_or(0, |i| i.len);
                    (pc, len)
                }));
        }
    }

    fn names(&self) -> Vec<crate::metrics::Sym> {
        self.names.symbols()
    }

    fn machine(&self) -> Option<&bus::Machine> {
        Some(self.b.machine_ref())
    }

    fn machine_mut(&mut self) -> Option<&mut bus::Machine> {
        // GDB may write memory or registers: the run is no longer an untouched boot
        self.touch("GDB");
        Some(self.b.machine())
    }

    fn storage(&mut self, cmd: StorageCommand) -> Result<StorageOutcome, PlatformError> {
        let stored = self.user_area.as_ref().map(|p| (p.clone(), p.is_file()));
        let saved = self.saved_lines();
        match cmd {
            StorageCommand::List { force } => {
                let volumes = match &self.pending {
                    None => storage::list_all(&LiveCard(&self.b.card.borrow())),
                    Some(Pending::Edited(img)) => storage::list_all(img),
                    Some(Pending::Reset) => images::card::Volume::ALL
                        .into_iter()
                        .map(|volume| storage::VolumeListing {
                            volume,
                            listing: Err("reset to factory: restart the device to see it".into()),
                        })
                        .collect(),
                };
                let changed = self.pending.is_some();
                let there = stored.as_ref().is_some_and(|s| s.1);
                let fp =
                    storage::fingerprint(&volumes) ^ u64::from(there) ^ (u64::from(changed) << 1);
                if !force && self.listed == Some(fp) {
                    return Ok(StorageOutcome {
                        message: saved,
                        ..StorageOutcome::default()
                    });
                }
                self.listed = Some(fp);
                Ok(StorageOutcome {
                    listing: Some(StorageListing {
                        volumes,
                        stored,
                        changed,
                    }),
                    message: saved,
                    stop: false,
                })
            }
            StorageCommand::Export { items, dest } => {
                let mut all = Vec::new();
                {
                    let card = self.b.card.borrow();
                    for v in images::card::Volume::ALL {
                        let paths: Vec<String> = items
                            .iter()
                            .filter(|(iv, _)| *iv == v)
                            .map(|(_, p)| p.clone())
                            .collect();
                        if !paths.is_empty() {
                            // what is listed: the changed copy, once there is one
                            let r = match &self.pending {
                                Some(Pending::Edited(img)) => {
                                    images::card::read_items(img, v, &paths)
                                }
                                _ => images::card::read_items(&LiveCard(&card), v, &paths),
                            };
                            all.extend(r.map_err(|e| PlatformError::Failed(e.0))?);
                        }
                    }
                }
                let files: usize = all.iter().map(images::card::Item::files).sum();
                let bytes: u64 = all.iter().map(images::card::Item::bytes).sum();
                let what = format!(
                    "{files} file{} ({})",
                    if files == 1 { "" } else { "s" },
                    storage::size_text(bytes)
                );
                let tx = self.saved.0.clone();
                let to = dest.clone();
                let done = what.clone();
                // the host's disk off the emulation thread
                std::thread::Builder::new()
                    .name("storage-save".into())
                    .spawn(move || {
                        let r: Result<Vec<_>, _> = all.iter().map(|it| it.write_to(&to)).collect();
                        let _ = tx.send(match r {
                            Ok(_) => format!("storage: saved {done} to {}", to.display()),
                            Err(e) => format!("storage: saving to {}: {e}", to.display()),
                        });
                    })
                    .map_err(|e| PlatformError::Failed(e.to_string()))?;
                Ok(StorageOutcome {
                    message: Some(format!("storage: saving {what} to {}", dest.display())),
                    ..StorageOutcome::default()
                })
            }
            StorageCommand::Add { .. }
            | StorageCommand::Delete { .. }
            | StorageCommand::Edit(_) => {
                let path = self.user_area.clone().ok_or_else(|| {
                    PlatformError::Failed(
                        "this board keeps no storage file (it starts from a snapshot, [os] restore)"
                            .into(),
                    )
                })?;
                // the copy edited since the machine stopped, else a copy of the card as it
                // stands; the running OS is not written under
                let mut img = match &self.pending {
                    Some(Pending::Edited(img)) => img.clone(),
                    Some(Pending::Reset) => {
                        return Err(PlatformError::Failed(
                            "the reset to factory is waiting: restart the device first".into(),
                        ))
                    }
                    None if self.copies => saves::copy_to_edit(&self.b.card.borrow()),
                    None => self.b.card.borrow().contents(),
                };
                let msg = storage::edit(&mut img, &cmd).map_err(PlatformError::Failed)?;
                self.write_storage(|p| {
                    if p.copies {
                        let first = p.pending.is_none();
                        saves::replace_edited(&path, &img, &p.storage_board, first)
                    } else {
                        storage::save_user_area(&img, &path, &p.storage_board)
                    }
                })
                .map_err(|e| PlatformError::Failed(format!("{}: {e}", path.display())))?;
                eprintln!("emu-xy-gui: {msg}; storage file {}", path.display());
                self.pending = Some(Pending::Edited(img));
                self.listed = None;
                Ok(StorageOutcome {
                    message: Some(format!("{msg}; restart the device to use it")),
                    stop: true,
                    listing: None,
                })
            }
            StorageCommand::Reset => {
                let path = self.user_area.clone().ok_or_else(|| {
                    PlatformError::Failed("this board keeps no storage file".into())
                })?;
                let copies = self.copies;
                // what the unit saved in the last minute belongs in the copy that is kept
                let touched = self.touched.is_some();
                if let Some(k) = &mut self.keeper {
                    k.flush(&self.b.card, touched);
                }
                let had = self
                    .write_storage(|_| {
                        if copies {
                            saves::reset(&path)
                        } else {
                            storage::reset(&path)
                        }
                    })
                    .map_err(|e| PlatformError::Failed(format!("{}: {e}", path.display())))?;
                self.pending = Some(Pending::Reset);
                self.listed = None;
                Ok(StorageOutcome {
                    message: Some(if had && copies {
                        format!(
                            "storage: reset to factory (the storage of before is kept as {}); \
                             restart the device to use it",
                            saves::previous(&path).display()
                        )
                    } else if had {
                        format!(
                            "storage: reset to factory ({} deleted); restart the device to use it",
                            path.display()
                        )
                    } else {
                        "storage: reset to factory (there was no storage file); restart the device \
                         to use it"
                            .into()
                    }),
                    stop: true,
                    listing: None,
                })
            }
        }
    }

    /// The OS writes a burst at a time (its log each second); a moment without one is a better
    /// place to end than the middle of a file, so a running guest goes on for up to 0.3 s of
    /// its time until the card has been quiet for 50 ms.
    fn leave(&mut self, running: bool) -> Option<String> {
        self.keeper.as_ref().filter(|k| k.is_on())?;
        let revision = |p: &OsPlatform| p.b.card.borrow().revision();
        let (mut last, mut quiet) = (revision(self), 0);
        for _ in 0..30 {
            if !running || quiet >= 5 || self.step(10_000_000).is_err() {
                break;
            }
            let r = revision(self);
            quiet = if r == last { quiet + 1 } else { 0 };
            last = r;
        }
        let touched = self.touched.is_some();
        let ok = self.keeper.as_mut()?.flush(&self.b.card, touched);
        let line = self.saved_lines();
        if ok {
            None
        } else {
            Some(line.unwrap_or_else(|| "storage: NOT SAVED: the save has not ended".into()))
        }
    }

    fn take_message(&mut self) -> Option<String> {
        if let Some(m) = self.saved_lines() {
            self.messages.push(m);
        }
        // the last one wins the status line; all were printed
        let m = self.messages.pop();
        self.messages.clear();
        m
    }

    fn startup(&self) -> Option<Startup> {
        let (_, mark_ns) = self.save.as_ref()?;
        fast_start::boot_phase(self.now, *mark_ns, self.touched)
    }

    fn start_recording(&mut self, path: &Path) -> Result<(), PlatformError> {
        let f = std::fs::File::create(path)
            .map_err(|e| PlatformError::Failed(format!("{}: {e}", path.display())))?;
        self.recording = Some((path.to_path_buf(), f));
        Ok(())
    }

    fn stop_recording(&mut self) -> Result<(), PlatformError> {
        match self.recording.take() {
            Some((path, f)) => f
                .sync_all()
                .map_err(|e| PlatformError::Failed(format!("{}: {e}", path.display()))),
            None => Err(PlatformError::Failed("not recording".into())),
        }
    }

    fn start_replay(&mut self, path: &Path) -> Result<(), PlatformError> {
        let events = read_script(path)?;
        // A recording made from power-on keeps its times on a fresh board; one replayed later
        // is shifted so that its first input lands now, keeping the gaps.
        self.touch("a replay");
        // the replayed run is not the user's: what was saved before it stays
        if let Some(k) = self.keeper.as_mut().filter(|k| k.is_on()) {
            k.before_load(&self.b.card, true);
            k.off();
            self.messages.push(
                "storage: what the device writes from this replay on is not kept (until a restart)"
                    .into(),
            );
        }
        let first = events.iter().map(|e| e.at_ns).min().unwrap_or(0);
        let shift = self.now.saturating_sub(first);
        for e in events {
            self.b.send(e.at_ns + shift, e.input);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(name: &str, text: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("emu-xy-frontend-os-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let p = dir.join(name);
        std::fs::write(&p, text).expect("write");
        p
    }

    #[test]
    fn the_where_names_merge_the_tables_and_the_elf() {
        let t = write("fns.tsv", "1000\ttable_fn\n2000\treplaced\n");
        let file = BoardFile {
            functions: Some(t),
            elf_symbols: vec![
                metrics::Sym {
                    addr: 0x2000,
                    size: 0x10,
                    kind: metrics::SymKind::Func,
                    name: "_elf_fn".into(),
                },
                metrics::Sym {
                    addr: 0x9000,
                    size: 4,
                    kind: metrics::SymKind::Data,
                    name: "_var".into(),
                },
            ],
            ..Default::default()
        };
        let n = load_names(&file);
        assert_eq!(
            n.entry_of(0x1fff),
            Some(0x1000),
            "a table entry: up to 64 KiB"
        );
        assert_eq!(n.name(0x2000), Some("_elf_fn"), "the ELF's name wins");
        assert_eq!(n.entry_of(0x200f), Some(0x2000));
        assert_eq!(n.entry_of(0x2010), None, "past the ELF symbol's size");
        assert_eq!(n.find("var"), Some(0x9000));
    }

    #[test]
    fn a_board_file_without_os_is_refused_before_any_image_is_read() {
        let p = write("no_os.toml", "[cpu]\ntier = \"interp\"\n");
        let e = load_board_file(&p).expect_err("refused");
        assert!(e.contains("no [os] table"), "{e}");
    }

    #[test]
    fn an_unknown_core_is_refused() {
        let p = write(
            "other_core.toml",
            "[cpu]\nmaster = \"other\"\n[os]\nos = \"missing.ldr\"\n",
        );
        let e = load_board_file(&p).expect_err("refused");
        assert!(e.contains("unknown core"), "{e}");
    }

    #[test]
    fn a_missing_image_fails_on_the_emulation_thread_not_in_the_check() {
        let p = write(
            "missing.toml",
            "[images]\nflash = \"missing_flash.bin\"\n[os]\nos = \"missing.ldr\"\n",
        );
        let file = load_board_file(&p).expect("the file itself is fine");
        match OsPlatform::new(&file) {
            Err(PlatformError::Failed(e)) => assert!(e.contains("missing_flash.bin"), "{e}"),
            Err(e) => panic!("{e}"),
            Ok(_) => panic!("built a board from missing images"),
        }
    }

    #[test]
    fn usb_midi_gives_the_board_a_host_once() {
        let mut f = BoardFile::default();
        assert!(with_usb_host(&mut f));
        assert!(f
            .usb
            .as_ref()
            .is_some_and(|u| u.host && u.plug_ms.is_none()));
        assert!(!with_usb_host(&mut f), "already there");
    }

    #[test]
    fn usb_audio_gives_the_board_a_host_with_the_audio_bridge() {
        let mut f = BoardFile::default();
        assert!(with_usb_audio(&mut f));
        assert!(f.usb.as_ref().is_some_and(|u| u.host && u.audio));
        assert!(!with_usb_audio(&mut f), "already there");
        let mut g = BoardFile::default();
        with_usb_host(&mut g);
        assert!(with_usb_audio(&mut g), "a host without audio gets it");
    }

    #[test]
    fn dac_words_scale_to_unit_floats() {
        assert_eq!(sample(0), 0.0);
        assert_eq!(sample(i32::MIN), -1.0);
        assert_eq!(sample(1 << 30), 0.5);
    }
}
