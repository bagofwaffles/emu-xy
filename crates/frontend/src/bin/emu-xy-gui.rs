#![forbid(unsafe_code)]
//! `emu-xy-gui`: the emulator's window. With `--board <toml>` it drives the OS board
//! ([`frontend::os::OsPlatform`]); without (or with `--fake`) the test pattern
//! ([`frontend::fake::FakePlatform`]). `docs/frontend.md`.
//!
//! The UI runs on the main thread (winit and, on macOS, the cpal stream need it): an eframe
//! (egui) window. The platform
//! runs on the emulation thread (`frontend::runner`) of a second process, which this one starts
//! from its own executable with `--engine SOCKET` and talks to over that socket
//! (`frontend::remote`; the audio device is that process's), or with `--single-process` on a
//! thread of this one. See `--help` and `docs/frontend.md`, "Two processes".

use std::cell::RefCell;
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use board::boot::BootSource;
use board::{BoardFile, Tier};
use devices::script::{Event, Input};
use eframe::egui;
use frontend::audio::AudioOut;
use frontend::bootsrc::{Desk, Mode, Pick, Source};
use frontend::capture;
use frontend::debug::DebugCommand;
use frontend::debugger::{self, DebuggerUi, Edit};
use frontend::face::{self, FaceState, Target};
use frontend::fake::FakePlatform;
use frontend::fast_start::{self, FastStart};
use frontend::gui::dialog;
use frontend::gui::face_view::{self, FaceView};
use frontend::gui::menu;
use frontend::gui::panel::{self, PanelEvent};
use frontend::gui::script::Script;
use frontend::gui::settings::{self as page, Folder, SettingsEvent, SettingsView};
use frontend::gui::storage::{keys as storage_keys, StorageEvent, StorageView};
use frontend::gui::unit_panel::{UnitEvent, UnitPanel};
use frontend::gui::unit_view::{self, UnitView};
use frontend::gui::update::{NoticeView, UpdateEvent};
use frontend::gui::window::{self, Tab, UiEvent};
use frontend::hostkeys::RawKey;
use frontend::keyedit::{KeyEditor, KeyOutcome, VolumeSync};
use frontend::keymap::{self, KeyMap, Mapper};
use frontend::leds::BLINK;
use frontend::meter::MeterView;
use frontend::metrics::Monitor;
use frontend::midi_io;
use frontend::os::{load_board_file, OsPlatform};
use frontend::platform::PlatformError;
use frontend::platform::LEDS;
use frontend::runner::{
    self, AudioSink, Command, CommandLink, Published, RunConfig, Shared, Start, Startup,
};
use frontend::settings::{self, Category, Change, Key, MidiIn, Prefs, Settings};
use frontend::storage::StorageCommand;
use frontend::tx6::platform::Tx6Platform;
use frontend::ui::{self, Hotkey, PanelButton};
use frontend::update::{self, Notice, Updater};
use frontend::view::{self, Orientation, ViewOpts};
use images::Model;

const HELP: &str = "\
emu-xy-gui: the OP-XY, OP-1 Field and TX-6 emulator window (docs/frontend.md)

usage: emu-xy-gui [--board BOARD.toml | --fake] [options]

Most of the window's options are also in its Settings tab, which remembers them; an option given
here wins for this run and is not remembered.

  --board PATH           run the OS board of this board file (`[os]`, as `emu-xy run`)
  --flash PATH           boot from this SPI flash image (1 MiB, a unit's dump) instead of the board
                         file's boot source (docs/board.md, \"Boot source\"; needs --board)
  --bootloader PATH      boot this bootloader LDR from a flash the emulator builds around it; the
                         value waffle-boot names the downloaded waffle-boot, the default when the
                         board file gives neither `[images] flash` nor `bootloader` (needs --board)
  --fake                 run the fake test pattern
  --fake-device NAME     run the fake of this unit: op-xy (as --fake) or tx-6
  (neither)              run what the Settings tab set up: the imported firmware and the chosen
                         bootloader (the board file it writes, board.toml in the per-user
                         folder); until that is complete, the test pattern with Settings open

  --scale S              initial face size: 500 x S points wide (default: 1200 points, at
                         which a 2x screen draws the display in the face's glass 1:1;
                         resizing the window rescales the face, keeping the glass at 2:1,
                         1:1 or 1:2 where it can)
  --ui-scale N           the debug panel's scale, a whole number (default 1)
  --display-zoom Z       the display under the face: off, or 1, 1.5 or 2 x its 480 x 222
                         points (default off, or as last set; also Ctrl+Z)
  --density N            device pixels per point the face is drawn at, 1 to 3 (default: the
                         screen's scale factor, followed as the window moves)
  --no-panel             start with the debug panel collapsed (Ctrl+D shows it)
  --tab T                the side panel's first tab: monitors (default), storage or settings
  --orientation O        the display under the face: landscape (the UI as drawn, default) or panel
                         (the raw portrait GRAM); also Ctrl+O
  --swap-rb, --invert    colour toggles (also Ctrl+B, Ctrl+I)
  --config PATH          key/MIDI map file (`name = value` lines over the built-in table); without
                         it the key editor's own file is read (Ctrl+K; docs/frontend.md, \"The key editor\")
  --dump-config          print the map in use in that format and exit
  --capture-dir DIR      where screenshots and videos go (default ~/Pictures/emu-xy and
                         ~/Movies/emu-xy)
  --no-audio             do not open an audio device
  --audio-lead-ms N      audio kept queued while it plays, the cushion against slow slices
                         (default 80; it adds that much key-to-sound delay; 0: no cushion)
  --no-midi              do not open MIDI ports
  --midi-in NAME         open only MIDI inputs whose name contains NAME (default: all)
  --midi-out NAME        forward the platform's MIDI out to the first port matching NAME
  --list-ports           list MIDI ports and exit
  --usb-midi             the guest's USB MIDI as virtual MIDI ports OP-XY (emu), or OP-1 Field (emu) (CoreMIDI, ALSA,
                         JACK; needs --board, which then gets `[usb] host = true` if it lacks it)
  --usb-audio            play the guest's USB Audio capture stream (iso IN 0x85) instead of the
                         DAC tap; needs --board, which then gets `[usb] host` and `audio = true`
  --fake-speed R         make the fake platform run at R x real time at most (e.g. 0.036)
  --unthrottled          do not pace to real time (also Ctrl+T)
  --quit-after S         close the window after S seconds, as Ctrl+Q does (scripted runs); the
                         log's last line says the guest time reached
  --window-shot-after S  save a screenshot of the window (as Ctrl+Shift+G) S seconds after it
                         opens (scripted checks; --capture-dir says where)
  --ui-script FILE       drive the window from a script: clicks, keys, text, file dialogs, window
                         shots, checks (docs/frontend.md, \"Scripted runs\"); the window closes at
                         its end, with a non-zero exit code if a line failed
  --single-process       run the emulator on a thread of the window's process (default: in a
                         process of its own, which the window starts and talks to over a socket;
                         the audio device is then the emulator's)
  --break CORE:ADDR      a debugger breakpoint from the start (core master or slave, the address
                         in hex; repeatable): the guest pauses there (Ctrl+E shows the debugger)
  --gdb PORT             serve the GDB stub on 127.0.0.1:PORT from the emulator while the window
                         runs (`target remote :PORT`); an attached GDB has the cores (break,
                         watch, step, continue); the window shows where they stopped
  --rewind               keep a ring of checkpoints of the guest (every 500 ms of guest time) for the
                         debugger's `rewind SECONDS` (Ctrl+Shift+Left: 1 s) and `rc`
                         (reverse-continue); costs about 14 ms of host time a checkpoint on the
                         OS board (docs/frontend.md, \"Rewind\")
  --rewind-every-ms N    guest time between checkpoints (default 500)
  --rewind-keep N        checkpoints kept at most (default 20)
  --rewind-mb N          memory the ring may hold, MB (default 1024)
  --history N            keep the last N instructions each core executed for the debugger's History
                         section (how did I get here); the cores then run in the interpreter, about
                         12 times the host time (docs/frontend.md, \"History\"; needs --board)
  --watch-images         reload (as Ctrl+Shift+B) when a file the board file names changes on disk:
                         the board file, the flash or bootloader, [os] os and emmc, [names] elf (polled
                         twice a second; needs --board)
  --listen SOCKET        run the emulator without a window, waiting for windows on the Unix socket
                         SOCKET (a path; a bare name goes in the temporary directory); it keeps
                         running when a window closes; the emulator options go here
  --attach SOCKET        open a window onto the emulator listening at SOCKET (one at a time);
                         Ctrl+Q detaches and leaves it running, Ctrl+Shift+Q stops it too
  --snapshot PATH        snapshot file for Ctrl+S / Ctrl+L (default emu-xy.snap in the saves
                         folder of the per-user folder)
  --record PATH          recording file for Ctrl+R / Ctrl+P (default emu-xy.rec beside the
                         snapshot); recording starts at once if given
  --boot-from-reset      boot from reset even if there is a fast-start snapshot, and write it again
                         at the main screen (`[os] fast_start_ms`, default 10000)
  --no-save-storage      do not keep what the unit itself saves (projects, presets, settings) in the
                         storage file: gone when the window quits (docs/frontend.md, \"Storage\")
  --no-fast-start        neither restore nor write the fast-start snapshot (docs/frontend.md)
  --precompile           when the code cache holds no file of this build (a new build, an empty
                         cache), translate the firmware ahead of time before the board starts,
                         as `emu-xy precompile BOARD --if-missing --prune` does, with the window
                         up and its progress on the start-up card (tools/run-gui.sh passes it)
  --scenario FILE        apply an input script's events at their guest times from power-on, as
                         `emu-xy run --scenario` does (e.g. `0ms keystatus 0000000100000000`);
                         needs --board; boots from reset with fast start off
  --no-update-check      do not ask GitHub for a newer release in this run (EMU_XY_NO_UPDATE_CHECK=1
                         does the same); a run with --ui-script, --quit-after or
                         --window-shot-after never does, nor does --listen
  --version              print the version and exit

Keys: Ctrl+H shows which computer key is which key, and the other hotkeys; Ctrl+K the key
editor; Ctrl+D the debug panel; Ctrl+Z the display's zoom; Ctrl+Space pause, Ctrl+G screenshot of
the display (Ctrl+Shift+G of the window), Ctrl+V record a video, Ctrl+Q quit (Escape does not
quit), Ctrl+Shift+R restart (an emulator process that ended: start it again), Ctrl+Shift+U restart
into the bootloader, Ctrl+Shift+B rebuild the board from its files and boot from reset; other keys
go to the machine through the map. The mouse clicks the keys and knobs of the face and the panel's
buttons; the wheel over a knob turns it, elsewhere it turns encoder 1 by default. The window
resizes (the green button: full screen).";

struct Args {
    /// `--scale`; `None`: `ui::default_face_w`.
    scale: Option<f32>,
    ui_scale: u32,
    /// `--density`; `None`: the screen's.
    density: Option<u32>,
    no_panel: bool,
    /// `--tab storage`: the side panel starts on the Storage tab.
    start_storage: bool,
    /// `--tab settings`.
    start_settings: bool,
    config: Option<PathBuf>,
    dump_config: bool,
    no_audio: bool,
    audio_lead_ms: u64,
    no_midi: bool,
    midi_out: Option<String>,
    usb_midi: bool,
    usb_audio: bool,
    list_ports: bool,
    board: Option<PathBuf>,
    /// `--flash` / `--bootloader`: the boot source in place of the board file's.
    boot: Option<board::boot::BootSource>,
    fake: bool,
    /// `--fake-device NAME`: the unit the fake is of.
    fake_model: Model,
    fake_speed: Option<f64>,
    unthrottled: bool,
    snapshot: PathBuf,
    record: Option<PathBuf>,
    boot_from_reset: bool,
    no_fast_start: bool,
    /// `--no-save-storage`: the unit's own writes last only as long as the emulator.
    no_save_storage: bool,
    /// `--prepare-start` (internal): write the fast-start snapshot of the storage as it is and
    /// end ([`prepare_start`]).
    prepare_start: bool,
    /// `--precompile`: the translation ahead of time on the emulation thread, if missing.
    precompile: bool,
    scenario: Option<PathBuf>,
    /// `--quit-after S`: close the window after S seconds (scripted runs).
    quit_after: Option<Duration>,
    /// `--window-shot-after S`: a window shot (as Ctrl+Shift+G) S seconds after it opens.
    window_shot_after: Option<Duration>,
    /// `--ui-script FILE`: what drives the window (`frontend::gui::script`).
    ui_script: Option<PathBuf>,
    /// `--single-process`: the emulator on a thread of the window's process.
    single_process: bool,
    /// `--break CORE:ADDR`: breakpoints set before the first slice.
    breaks: Vec<(u8, u32)>,
    /// `--listen SOCKET`: a headless emulator that waits for windows (`--attach`).
    listen: Option<PathBuf>,
    /// `--attach SOCKET`: a window onto the emulator listening there.
    attach: Option<PathBuf>,
    /// `--engine SOCKET` (internal): this process is the emulator the window started.
    engine: Option<PathBuf>,
    /// `--gdb PORT`: the GDB server, in the emulator's process.
    gdb: Option<u16>,
    /// `--watch-images`: reload when a file the board names changes.
    watch_images: bool,
    /// `--rewind` (with `--rewind-every-ms`, `--rewind-keep`, `--rewind-mb`).
    rewind: Option<frontend::rewind::RewindConfig>,
    /// `--history N`: each core's last N executed pcs.
    history: Option<usize>,
    /// The options that are also settings, for `frontend::settings::Prefs`; what they say is
    /// put in the fields above by [`Args::use_settings`].
    given: Vec<Change>,
    /// `--window-settings` (internal): the emulator process of a window, which takes the
    /// window's settings file under its options.
    window_settings: bool,
}

impl Args {
    /// Take the settings the emulator is started with (the command line's own are in them).
    fn use_settings(&mut self, s: &Settings) {
        self.no_audio = !s.sound;
        self.audio_lead_ms = s.audio_delay_ms;
        self.usb_midi = s.usb_midi;
        self.unthrottled = !s.real_time;
        self.no_fast_start = !s.fast_start;
    }
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args {
        scale: None,
        ui_scale: 1,
        density: None,
        no_panel: false,
        start_storage: false,
        start_settings: false,
        config: None,
        dump_config: false,
        no_audio: false,
        audio_lead_ms: 80,
        no_midi: false,
        midi_out: None,
        usb_midi: false,
        usb_audio: false,
        list_ports: false,
        board: None,
        boot: None,
        fake: false,
        fake_model: Model::OpXy,
        fake_speed: None,
        unthrottled: false,
        snapshot: settings::default_save("emu-xy.snap"),
        record: None,
        boot_from_reset: false,
        no_fast_start: false,
        no_save_storage: false,
        prepare_start: false,
        precompile: false,
        scenario: None,
        quit_after: None,
        window_shot_after: None,
        ui_script: None,
        single_process: false,
        breaks: Vec::new(),
        listen: None,
        attach: None,
        engine: None,
        gdb: None,
        watch_images: false,
        rewind: None,
        history: None,
        given: Vec::new(),
        window_settings: false,
    };
    let mut rewind = frontend::rewind::RewindConfig::default();
    let mut rewind_on = false;
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut val = |name: &str| it.next().ok_or(format!("{name} needs a value"));
        match arg.as_str() {
            "--scale" => {
                let s: f32 = val("--scale")?
                    .parse()
                    .map_err(|e| format!("--scale: {e}"))?;
                a.scale = Some(s);
                if !(0.3..=8.0).contains(&s) {
                    return Err("--scale: from 0.3 to 8".into());
                }
            }
            "--ui-scale" => {
                a.ui_scale = val("--ui-scale")?
                    .parse()
                    .map_err(|e| format!("--ui-scale: {e}"))?;
                if !(1..=settings::MAX_TEXT_SIZE).contains(&a.ui_scale) {
                    return Err("--ui-scale: 1 to 4".into());
                }
                a.given.push(Change::TextSize(a.ui_scale));
            }
            "--density" => {
                let d: u32 = val("--density")?
                    .parse()
                    .map_err(|e| format!("--density: {e}"))?;
                if !(1..=ui::MAX_DENSITY).contains(&d) {
                    return Err(format!("--density: 1 to {}", ui::MAX_DENSITY));
                }
                a.density = Some(d);
            }
            "--display-zoom" => {
                let v = val("--display-zoom")?;
                a.given
                    .push(Change::DisplayUnder(ui::DisplayZoom::parse(&v).ok_or(
                        format!("--display-zoom: off, 1, 1.5 or 2, not {v}"),
                    )?));
            }
            "--no-panel" => a.no_panel = true,
            "--tab" => match val("--tab")?.as_str() {
                "monitors" => (a.start_storage, a.start_settings) = (false, false),
                "storage" => (a.start_storage, a.start_settings) = (true, false),
                "settings" => (a.start_storage, a.start_settings) = (false, true),
                t => return Err(format!("--tab: monitors, storage or settings, not {t}")),
            },
            "--orientation" => {
                a.given
                    .push(Change::Direction(match val("--orientation")?.as_str() {
                        "landscape" => Orientation::Landscape,
                        "panel" => Orientation::Panel,
                        o => return Err(format!("--orientation: unknown {o}")),
                    }))
            }
            "--swap-rb" => a.given.push(Change::SwapRb(true)),
            "--invert" => a.given.push(Change::Invert(true)),
            "--config" => a.config = Some(val("--config")?.into()),
            "--dump-config" => a.dump_config = true,
            "--capture-dir" => {
                let d = PathBuf::from(val("--capture-dir")?);
                a.given.push(Change::Screenshots(Some(d.clone())));
                a.given.push(Change::Videos(Some(d)));
            }
            "--no-audio" => a.given.push(Change::Sound(false)),
            "--audio-lead-ms" => a.given.push(Change::AudioDelay(
                val("--audio-lead-ms")?
                    .parse()
                    .map_err(|e| format!("--audio-lead-ms: {e}"))?,
            )),
            "--no-midi" => a.no_midi = true,
            "--midi-in" => {
                let n = val("--midi-in")?;
                a.given.push(Change::MidiIn(MidiIn::Named(n)));
            }
            "--midi-out" => a.midi_out = Some(val("--midi-out")?),
            "--list-ports" => a.list_ports = true,
            "--usb-midi" => {
                a.usb_midi = true;
                a.given.push(Change::UsbMidi(true));
            }
            "--usb-audio" => a.usb_audio = true,
            "--board" => a.board = Some(val("--board")?.into()),
            o @ ("--flash" | "--bootloader") => {
                if a.boot.is_some() {
                    return Err("--flash and --bootloader: give one boot source".into());
                }
                a.boot = Some(board::boot::BootSource::from_option(o, &val(o)?)?);
            }
            "--fake" => a.fake = true,
            "--fake-device" => {
                a.fake = true;
                a.fake_model = Model::parse(&val("--fake-device")?)?;
                if a.fake_model == Model::Op1Field {
                    return Err("--fake-device: op-xy or tx-6".into());
                }
            }
            "--fake-speed" => {
                let r: f64 = val("--fake-speed")?
                    .parse()
                    .map_err(|e| format!("--fake-speed: {e}"))?;
                a.fake_speed = Some(r);
            }
            "--unthrottled" => a.given.push(Change::RealTime(false)),
            "--snapshot" => a.snapshot = val("--snapshot")?.into(),
            "--record" => a.record = Some(val("--record")?.into()),
            "--boot-from-reset" => {
                a.boot_from_reset = true;
                a.given.push(Change::FastStart(true));
            }
            "--no-fast-start" => {
                a.no_fast_start = true;
                a.given.push(Change::FastStart(false));
            }
            "--no-update-check" => a.given.push(Change::UpdateCheck(false)),
            "--no-save-storage" => a.no_save_storage = true,
            "--prepare-start" => a.prepare_start = true,
            "--precompile" => a.precompile = true,
            "--scenario" => a.scenario = Some(val("--scenario")?.into()),
            "--single-process" => a.single_process = true,
            "--quit-after" => {
                let v: f64 = val("--quit-after")?
                    .parse()
                    .map_err(|e| format!("--quit-after: {e}"))?;
                if !(v > 0.0 && v < 1e6) {
                    return Err("--quit-after: seconds above 0".into());
                }
                a.quit_after = Some(Duration::from_secs_f64(v));
            }
            "--ui-script" => a.ui_script = Some(PathBuf::from(val("--ui-script")?)),
            "--window-shot-after" => {
                let v: f64 = val("--window-shot-after")?
                    .parse()
                    .map_err(|e| format!("--window-shot-after: {e}"))?;
                if !(0.0..1e6).contains(&v) {
                    return Err("--window-shot-after: seconds, 0 or more".into());
                }
                a.window_shot_after = Some(Duration::from_secs_f64(v));
            }
            "--break" => a.breaks.push(debugger::parse_break(&val("--break")?)?),
            "--listen" => a.listen = Some(val("--listen")?.into()),
            "--attach" => a.attach = Some(val("--attach")?.into()),
            "--engine" => a.engine = Some(val("--engine")?.into()),
            "--window-settings" => a.window_settings = true,
            "--watch-images" => a.watch_images = true,
            "--rewind" => rewind_on = true,
            "--history" => {
                a.history = Some(
                    val("--history")?
                        .parse()
                        .ok()
                        .filter(|&n| (1..=1 << 24).contains(&n))
                        .ok_or("--history: a count of instructions, 1 to 16777216")?,
                )
            }
            "--rewind-every-ms" | "--rewind-keep" | "--rewind-mb" => {
                let name = arg.clone();
                let n: u64 = val(&name)?
                    .parse()
                    .ok()
                    .filter(|&n| n >= 1)
                    .ok_or(format!("{name}: a whole number, 1 or more"))?;
                match name.as_str() {
                    "--rewind-every-ms" => rewind.every_ns = n * 1_000_000,
                    "--rewind-keep" => rewind.keep = n as usize,
                    _ => rewind.budget = (n as usize).saturating_mul(1 << 20),
                }
            }
            "--gdb" => {
                a.gdb = Some(
                    val("--gdb")?
                        .parse()
                        .map_err(|e| format!("--gdb: a TCP port: {e}"))?,
                )
            }
            "-h" | "--help" => {
                println!("{HELP}");
                std::process::exit(0);
            }
            "-V" | "--version" => {
                println!("{}", host::version_line("emu-xy-gui"));
                std::process::exit(0);
            }
            o => return Err(format!("unknown argument {o} (see --help)")),
        }
    }
    if rewind_on {
        a.rewind = Some(rewind);
    }
    // --no-midi opens nothing, whatever --midi-in names
    if a.no_midi {
        a.given.push(Change::MidiIn(MidiIn::Off));
    }
    if update::off_in_env(&|k| std::env::var_os(k)) {
        a.given.push(Change::UpdateCheck(false));
    }
    Ok(a)
}

fn main() -> ExitCode {
    // what the fast start's timing lines count from (docs/frontend.md "Fast start")
    let t0 = Instant::now();
    frontend::os::keep_compiled_blocks();
    host::at_signal(frontend::saves::flush_all);
    match run(t0) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("emu-xy-gui: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `--scenario`'s events, checked against the board as `emu-xy run` checks them. A USB read or
/// dump writes into an output directory, which the window does not have.
fn scenario_events(path: &Path, board: &BoardFile) -> Result<Vec<Event>, String> {
    let events = frontend::os::read_script(path).map_err(|e| format!("--scenario: {e}"))?;
    board::os_usb::check_events(board.usb.as_ref(), &events)
        .map_err(|e| format!("--scenario: {e}"))?;
    if let Some(e) = events
        .iter()
        .find(|e| matches!(e.input, Input::MscRead { .. } | Input::MscDump { .. }))
    {
        return Err(format!(
            "--scenario: a usb msc read or dump ({} ns) needs an output directory: use \
             `emu-xy run --scenario ... --out DIR`",
            e.at_ns
        ));
    }
    Ok(events)
}

fn run(t0: Instant) -> Result<(), String> {
    let mut args = parse_args()?;
    let start_storage = args.start_storage;
    if args.boot_from_reset && args.no_fast_start {
        return Err("--boot-from-reset and --no-fast-start exclude each other".into());
    }
    if args.fake && args.board.is_some() {
        return Err("--fake and --board exclude each other".into());
    }
    if args.boot.is_some() && args.board.is_none() {
        return Err(
            "--flash and --bootloader need --board (the fake platform boots nothing)".into(),
        );
    }
    if args.usb_midi && args.board.is_none() {
        return Err("--usb-midi needs --board (the fake platform has no USB)".into());
    }
    if args.usb_audio && args.board.is_none() {
        return Err("--usb-audio needs --board (the fake platform has no USB)".into());
    }
    if args.watch_images && args.board.is_none() {
        return Err(
            "--watch-images needs --board (it watches the files the board file names)".into(),
        );
    }
    if args.scenario.is_some() && args.board.is_none() {
        return Err("--scenario needs --board".into());
    }
    if args.history.is_some() && args.board.is_none() && args.attach.is_none() {
        return Err("--history needs --board (the fake platform has no cores)".into());
    }
    if args.scenario.is_some() && args.boot_from_reset {
        return Err(
            "--scenario and --boot-from-reset exclude each other (--scenario boots from \
                    reset and writes no fast-start snapshot)"
                .into(),
        );
    }
    if args.attach.is_some() {
        if args.board.is_some() || args.fake || args.scenario.is_some() {
            return Err(
                "--attach opens a window onto a running emulator: its options (--board, --fake, \
                 --scenario, ...) go to the `--listen` that started it"
                    .into(),
            );
        }
        if args.single_process || args.listen.is_some() {
            return Err("--attach excludes --single-process and --listen".into());
        }
        if args.gdb.is_some()
            || args.watch_images
            || args.rewind.is_some()
            || args.history.is_some()
        {
            return Err(
                "--gdb, --watch-images, --rewind and --history are the emulator's: give them to \
                 the `--listen` the window attaches to"
                    .into(),
            );
        }
    }
    if args.listen.is_some() && args.single_process {
        return Err("--listen excludes --single-process (it is the emulator's process)".into());
    }
    #[cfg(not(unix))]
    if args.listen.is_some() || args.attach.is_some() || args.engine.is_some() {
        return Err("--listen, --attach and --engine need Unix sockets (macOS, Linux)".into());
    }
    // The settings: the file's under the command line's. An emulator process takes them when a
    // window started it, so that a restart takes up what changed; a --listen one is its command
    // line's alone, and so is a --prepare-start, which is given what its emulator ran with.
    let settings_path = settings::settings_path();
    let (file, bad_settings) = if args.listen.is_none()
        && !args.prepare_start
        && (args.engine.is_none() || args.window_settings)
    {
        Settings::load(settings_path.as_deref())
    } else {
        Default::default()
    };
    let prefs = Prefs::new(file, std::mem::take(&mut args.given), settings_path);
    args.use_settings(prefs.now());
    // Without --board (and not --fake, an emulator process or an attached window) the window
    // runs what its Settings tab set up (`frontend::setup`): the board file it writes from it,
    // or, while something is missing, the fake pattern with the Settings tab open.
    let mode = match &args.board {
        _ if args.attach.is_some() => Mode::Attached,
        Some(b) => Mode::Board(b.clone()),
        None if args.fake => Mode::Fake,
        None => Mode::Setup,
    };
    let setup_dir = board::boot::config_dir();
    let setup = setup_dir
        .as_deref()
        .map(frontend::setup::Setup::load)
        .unwrap_or_default();
    let setup_mode = args.board.is_none()
        && !args.fake
        && args.engine.is_none()
        && args.attach.is_none()
        && args.listen.is_none();
    // forwarded to the emulator process (Unix only: elsewhere there is none)
    let mut setup_extra: Vec<String> = Vec::new();
    let mut open_settings = args.start_settings;
    if setup_mode {
        match setup_dir.as_deref().map(|d| setup.write_board(d)) {
            Some(Ok(p)) => {
                eprintln!(
                    "emu-xy-gui: running the Settings tab's board {}",
                    p.display()
                );
                setup_extra = vec!["--board".into(), p.display().to_string()];
                args.board = Some(p);
            }
            Some(Err(why)) => {
                eprintln!("emu-xy-gui: nothing to run yet: {why}; see the Settings tab");
                open_settings = true;
            }
            None => open_settings = true,
        }
    }
    #[cfg(not(unix))]
    drop(setup_extra);
    // A bad board file fails here, before the window opens; the images are read on the
    // emulation thread.
    let board = match &args.board {
        Some(p) => {
            let mut f = load_board_file(p)?;
            if let Some(b) = &args.boot {
                boot_from(&mut f, b);
            }
            if f.model.on_the_board() {
                eprintln!("emu-xy-gui: boot source: {}", f.boot().describe());
            }
            if args.rewind.is_some() && f.cpu.tier == Tier::Timed {
                eprintln!(
                    "emu-xy-gui: --rewind: the timed tier does not repeat a run exactly after a \
                     restore, so rewinds and reverse steps land near the place, not at it; \
                     [cpu] tier = \"translator\" replays exactly (docs/frontend.md, \"Rewind\")"
                );
            }
            if args.usb_midi && frontend::os::with_usb_host(&mut f) {
                eprintln!(
                    "emu-xy-gui: --usb-midi: [usb] host = true added to {}",
                    p.display()
                );
            }
            if args.usb_audio && frontend::os::with_usb_audio(&mut f) {
                eprintln!(
                    "emu-xy-gui: --usb-audio: [usb] host = true, audio = true added to {}",
                    p.display()
                );
            }
            Some(f)
        }
        None => None,
    };
    // --scenario: read and checked here, so that a bad script fails before the window opens.
    let scenario = match (&args.scenario, &board) {
        (Some(p), Some(f)) => Some(scenario_events(p, f)?),
        _ => None,
    };
    if let (true, Some(f), Some(p)) = (args.prepare_start, &board, &args.board) {
        return prepare_start(f, p);
    }
    #[cfg(unix)]
    if let Some(socket) = &args.engine {
        return run_engine(&args, board.as_ref(), scenario, t0, socket);
    }
    #[cfg(unix)]
    if let Some(socket) = &args.listen {
        let socket = frontend::remote::socket_at(socket);
        return run_listen(&args, board.as_ref(), scenario, t0, &socket);
    }
    if args.list_ports {
        let (ins, outs) = midi_io::port_names()?;
        println!("MIDI in:");
        ins.iter().for_each(|n| println!("  {n}"));
        println!("MIDI out:");
        outs.iter().for_each(|n| println!("  {n}"));
        return Ok(());
    }
    // The map: --config, else the key editor's file (if it reads), else the built-in table.
    let model = board.as_ref().map_or(args.fake_model, |f| f.model);
    let user_map = keymap::map_path_of(model);
    let map = key_map(&args, user_map.as_deref(), model)?;
    if args.dump_config {
        print!("{}", map.to_text());
        return Ok(());
    }
    let mapper = Arc::new(Mutex::new(Mapper::new(map)));
    // read here, so that a bad script fails before the window opens
    let script = args.ui_script.as_deref().map(Script::load).transpose()?;
    let note = (!bad_settings.is_empty()).then(|| {
        let m = format!("settings.txt: {}", bad_settings.join("; "));
        eprintln!("emu-xy-gui: {m}");
        (m, Instant::now())
    });

    let shared = Arc::new(Shared::default());
    let (tx, rx) = channel::<Command>();
    // every sender of commands goes through the link, which a restart points at the new emulator
    let link = CommandLink::new(tx);
    // The emulator in its own process (the default on Unix), or on a thread of this one
    // (--single-process), or a listening one (--attach). In two processes the audio device is
    // the emulator's.
    #[cfg(unix)]
    let two = !args.single_process;
    #[cfg(not(unix))]
    let two = false;
    let audio = if two { None } else { open_audio(&args) };
    let emu = if two {
        #[cfg(unix)]
        {
            if let Some(path) = &args.attach {
                let path = frontend::remote::socket_at(path);
                let a = frontend::remote::Attached::connect(path.clone(), &shared, rx)
                    .map_err(|e| format!("--attach: {e}"))?;
                eprintln!("emu-xy-gui: attached to {}", path.display());
                Emu::Attached(a)
            } else {
                let mut fwd: Vec<String> = std::env::args().skip(1).collect();
                fwd.extend(setup_extra.iter().cloned());
                fwd.push("--window-settings".into());
                let exe = std::env::current_exe().map_err(|e| format!("emulator process: {e}"))?;
                let p = frontend::remote::Spawned::start(
                    exe,
                    fwd,
                    frontend::remote::socket_path(),
                    &shared,
                    rx,
                )
                .map_err(|e| format!("emulator process: {e}"))?;
                eprintln!(
                    "emu-xy-gui: emulator process {} at {} ms",
                    p.id(),
                    t0.elapsed().as_millis()
                );
                Emu::Process(p)
            }
        }
        #[cfg(not(unix))]
        unreachable!()
    } else {
        let sink = audio_sink(audio.as_ref());
        Emu::Thread(spawn_emulation(
            &args,
            board.as_ref(),
            scenario,
            t0,
            sink,
            shared.clone(),
            rx,
        )?)
    };
    // --watch-images: the emulator's; in one process it is here
    if !two {
        start_watcher(&args, {
            let l = link.clone();
            move |c| l.send(c)
        });
    }
    // --break: an emulator process this window starts sets them itself (it has the arguments,
    // before its first slice); one in this process or one attached to gets them from here
    if !emu.spawned() {
        for c in break_commands(&args) {
            link.send(c);
        }
    }
    let record_path = args
        .record
        .clone()
        .unwrap_or_else(|| settings::default_save("emu-xy.rec"));
    if let Some(p) = &args.record {
        link.send(Command::StartRecording(p.clone()));
    }
    // MIDI on its own thread: CoreMIDI's set-up takes about 0.6 s, at times several seconds,
    // and the window (and a fast start's first frame) does not wait for it; the ports join
    // the loop when they are open.
    let (shown, midi_shown) = channel::<Input>();
    let midi_in = MidiKeys {
        mapper: mapper.clone(),
        link: link.clone(),
        shown,
        window: Default::default(),
    };
    let midi_open = Some(spawn_midi(
        MidiWant::new(&args, prefs.now(), model),
        Midi::default(),
        midi_in.clone(),
        link.clone(),
    )?);

    let opts = view_opts(prefs.now());
    // The window is sized in points; the picture and the layout are in device pixels (points
    // times the density), so that a 2x screen shows one picture pixel per device pixel.
    let geo = ui::Geometry {
        orientation: opts.orientation,
        ui: prefs.now().text_size,
        density: args.density.unwrap_or(1),
        zoom: prefs.now().zoom(),
        panel: !args.no_panel,
    };
    let (w0, h0) = if model == Model::Tx6 {
        window::natural_beside(geo.ui, geo.panel)
    } else {
        let w = args.scale.map(|s| (500.0 * s) as u32);
        ui::natural_size(&geo, w.unwrap_or(ui::default_face_w(geo.ui)))
    };
    let board_name = args
        .board
        .as_ref()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned());
    let saved_at = saved_at(user_map.as_deref());
    // the volume goes to each boot when it reaches the fast start's mark (the fake: at once;
    // an attached window: the default mark)
    let mark_ns = match (&board, args.attach.is_some()) {
        (Some(f), _) => FastStart::new(f, PathBuf::new(), fast_start::Mode::On).mark_ns,
        (None, true) => fast_start::DEFAULT_MARK_MS * 1_000_000,
        (None, false) => 0,
    };
    let keys = Arc::new(Mutex::new(VecDeque::new()));
    let stop_waker = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let meter_shown = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let boot_source = board.as_ref().map(BoardFile::boot);
    let mut desk = Desk::new(
        mode,
        setup_dir,
        setup,
        prefs,
        boot_source.as_ref(),
        waffle_boot_version(),
    );
    if args.board.is_some() {
        desk.board_is_of(model);
    }
    if desk.first_run() && desk.prefs.now().category != Category::Setup {
        let _ = desk.prefs.set(&Change::Category(Category::Setup));
    }
    let outcome = script.as_ref().map(Script::outcome);
    let scripted =
        script.is_some() || args.quit_after.is_some() || args.window_shot_after.is_some();
    let updates = update::Config::from_env(&|k| std::env::var_os(k), scripted);
    if updates.api.is_none() && !scripted {
        eprintln!("emu-xy-gui: EMU_XY_UPDATE_URL: https, or http on this computer; not used");
    }
    let gui = Gui {
        ctx: None,
        args,
        t0,
        link,
        shared: shared.clone(),
        emu: Some(emu),
        boot_source,
        downloader: Default::default(),
        updater: Updater::new(updates),
        desk,
        desk_at: Instant::now(),
        page_keys: false,
        importer: Default::default(),
        settings_on: open_settings,
        stop_shown: false,
        audio,
        mapper,
        user_map,
        saved_at,
        record_path,
        midi_in,
        midi_shown,
        midi_open,
        midi_again: false,
        midi_ports: Default::default(),
        ports_asked: false,
        midi: Arc::new(Mutex::new(Some(Midi::default()))),
        opts,
        geo,
        board_name,
        title: String::new(),
        start: Instant::now(),
        screen: vec![0u32; (view::UI_W * view::UI_H) as usize],
        enlarged: None,
        mon: Monitor::new(),
        meter: MeterView::new(),
        meter_shown: meter_shown.clone(),
        native_menu: None,
        dbg: DebuggerUi::new(),
        last_hit: None,
        phase_clock: Default::default(),
        last_frame: None,
        picture: 0,
        te_pulses: 0,
        seen_seq: u64::MAX,
        metrics: None,
        held: HashSet::new(),
        snap: Published {
            status: runner::Status {
                model,
                ..Default::default()
            },
            ..Published::default()
        },
        unit: UnitView::default(),
        unit_files: Default::default(),
        usb_midi_on: false,
        redraw: true,
        face_in: FaceInput::default(),
        mouse_was_down: false,
        captured: None,
        grab: None,
        vol_grab: None,
        click_up: None,
        help_on: false,
        storage: StorageView::default(),
        storage_keys: storage_keys::Watch::default(),
        storage_on: start_storage,
        storage_asked: None,
        editor: KeyEditor {
            model,
            ..KeyEditor::default()
        },
        volume_sync: VolumeSync::new(mark_ns),
        last_saved: None,
        seen_video_saved: None,
        note,
        monitors: Vec::new(),
        debugger: Vec::new(),
        keys_sections: Vec::new(),
        lines_at: Instant::now() - Duration::from_secs(1),
        lines_of: None,
        where_n: ui::WHERE_MIN,
        asm_lines: debugger::ASM_BEFORE + debugger::ASM_AFTER,
        column: FaceView::new(),
        display_lay: None,
        first_shown: false,
        drawn_once: false,
        phase_logged: String::new(),
        stop_emulator: false,
        keys: keys.clone(),
        quitting: false,
        shots: channel(),
        shot_taken: false,
        script,
        press_in_column: false,
        stop_waker: stop_waker.clone(),
    };
    // the menu bar and the status bar take some of the window's height
    let (w0, h0) = (w0, h0 + CHROME_H * geo.ui);
    eprintln!("emu-xy-gui: window {w0} x {h0} points");
    run_window(gui, keys, (w0, h0), shared, [stop_waker, meter_shown])?;
    match outcome.map(|o| o.lock().ok().and_then(|mut o| o.take())) {
        None => Ok(()),
        Some(Some(r)) => r,
        Some(None) => Err("--ui-script: the window closed before the script's end".into()),
    }
}

/// The menu bar's and the status bar's height, points at UI scale 1.
const CHROME_H: u32 = 48;

/// The window's event loop (eframe on winit, the glow renderer). Ends when the window has
/// closed and [`Gui::finish`] has stopped (or detached from) the emulator.
fn run_window(
    gui: Gui,
    keys: Keys,
    size: (u32, u32),
    shared: Arc<Shared>,
    [stop_waker, meter_shown]: [Arc<std::sync::atomic::AtomicBool>; 2],
) -> Result<(), String> {
    let mut builder = winit::event_loop::EventLoop::<eframe::UserEvent>::with_user_event();
    // macOS: the menu bar is ours (`frontend::gui::native_menu`), not winit's default one
    #[cfg(target_os = "macos")]
    winit::platform::macos::EventLoopBuilderExtMacOS::with_default_menu(&mut builder, false);
    let scripted = gui.script.is_some();
    // a scripted window leaves the keyboard with the program that has it
    #[cfg(target_os = "macos")]
    winit::platform::macos::EventLoopBuilderExtMacOS::with_activate_ignoring_other_apps(
        &mut builder,
        !scripted,
    );
    let event_loop = builder.build().map_err(|e| format!("window: {e}"))?;
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("emu-xy")
            .with_inner_size([size.0 as f32, size.1 as f32])
            .with_min_inner_size([320.0, 240.0])
            .with_active(!scripted)
            .with_drag_and_drop(true),
        renderer: eframe::Renderer::Glow,
        ..eframe::NativeOptions::default()
    };
    let (scale, midi) = (gui.geo.ui, gui.midi.clone());
    let gui = Rc::new(RefCell::new(gui));
    let view = Window(gui.clone());
    let app = eframe::create_native(
        "emu-xy",
        options,
        Box::new(move |cc| {
            {
                let mut gui = view.0.borrow_mut();
                gui.ctx = Some(cc.egui_ctx.clone());
                let _ = gui.midi_in.window.set(cc.egui_ctx.clone());
                let ctx = cc.egui_ctx.clone();
                gui.updater
                    .wake_with(Arc::new(move || ctx.request_repaint()));
            }
            frontend::gui::install_fonts(&cc.egui_ctx);
            frontend::gui::style(&cc.egui_ctx, scale);
            spawn_waker(cc.egui_ctx.clone(), shared, midi, stop_waker, meter_shown);
            // a script finds its menus in the window
            #[cfg(target_os = "macos")]
            if !scripted {
                let mut gui = view.0.borrow_mut();
                let tree = gui.menu_tree();
                match frontend::gui::native_menu::NativeMenu::new(&tree, cc.egui_ctx.clone()) {
                    Ok(m) => gui.native_menu = Some(m),
                    Err(e) => eprintln!("emu-xy-gui: {e}; the menus are in the window"),
                }
            }
            Ok(Box::new(view))
        }),
        &event_loop,
    );
    let mut host = RawKeys {
        app,
        gui,
        keys,
        scripted,
        mods: winit::keyboard::ModifiersState::empty(),
    };
    event_loop
        .run_app(&mut host)
        .map_err(|e| format!("window: {e}"))
}

/// A window shot's file, or why there is none.
type Shot = std::io::Result<PathBuf>;

/// The raw key events, as the window takes them from winit before eframe sees them.
type Keys = Arc<Mutex<VecDeque<KeyIn>>>;

/// What the window takes from winit itself.
enum KeyIn {
    Key(RawKey),
    /// The window lost the keyboard: what is held is let go.
    Unfocused,
}

/// eframe's winit application with the raw key events taken off first (`frontend::hostkeys`:
/// egui merges the keypad's digits into the digit row's and has no Shift key alone).
struct RawKeys<'a> {
    app: eframe::EframeWinitApplication<'a>,
    gui: Rc<RefCell<Gui>>,
    keys: Keys,
    /// The keys come from a script: the computer's are left out.
    scripted: bool,
    mods: winit::keyboard::ModifiersState,
}

impl RawKeys<'_> {
    /// A key that plays the unit goes to it now; the others wait for the window's next frame,
    /// and so does all that comes after one that waits.
    fn key(&mut self, k: KeyIn) {
        let Ok(mut q) = self.keys.lock() else { return };
        let now = q.is_empty() && self.gui.try_borrow_mut().is_ok_and(|mut g| g.key_now(&k));
        if !now {
            q.push_back(k);
        }
    }
}

impl winit::application::ApplicationHandler<eframe::UserEvent> for RawKeys<'_> {
    fn resumed(&mut self, el: &winit::event_loop::ActiveEventLoop) {
        self.app.resumed(el);
    }

    fn window_event(
        &mut self,
        el: &winit::event_loop::ActiveEventLoop,
        id: winit::window::WindowId,
        event: winit::event::WindowEvent,
    ) {
        use winit::event::{ElementState, WindowEvent};
        match &event {
            _ if self.scripted => {}
            WindowEvent::ModifiersChanged(m) => self.mods = m.state(),
            WindowEvent::KeyboardInput { event: k, .. } => {
                if let Some(name) = frontend::hostkeys::name_of(k.physical_key) {
                    self.key(KeyIn::Key(RawKey {
                        name,
                        down: k.state == ElementState::Pressed,
                        repeat: k.repeat,
                        ctrl: self.mods.control_key(),
                        shift: self.mods.shift_key(),
                    }));
                }
            }
            WindowEvent::Focused(false) => self.key(KeyIn::Unfocused),
            _ => {}
        }
        self.app.window_event(el, id, event);
    }

    fn new_events(
        &mut self,
        el: &winit::event_loop::ActiveEventLoop,
        cause: winit::event::StartCause,
    ) {
        self.app.new_events(el, cause);
    }

    fn user_event(&mut self, el: &winit::event_loop::ActiveEventLoop, e: eframe::UserEvent) {
        self.app.user_event(el, e);
    }

    fn device_event(
        &mut self,
        el: &winit::event_loop::ActiveEventLoop,
        id: winit::event::DeviceId,
        e: winit::event::DeviceEvent,
    ) {
        self.app.device_event(el, id, e);
    }

    fn about_to_wait(&mut self, el: &winit::event_loop::ActiveEventLoop) {
        self.app.about_to_wait(el);
    }

    fn suspended(&mut self, el: &winit::event_loop::ActiveEventLoop) {
        self.app.suspended(el);
    }

    fn exiting(&mut self, el: &winit::event_loop::ActiveEventLoop) {
        self.app.exiting(el);
    }

    fn memory_warning(&mut self, el: &winit::event_loop::ActiveEventLoop) {
        self.app.memory_warning(el);
    }
}

/// The window as eframe has it; the raw keys ([`RawKeys`]) have it too.
struct Window(Rc<RefCell<Gui>>);

impl eframe::App for Window {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.0.borrow_mut().ui(ui);
    }

    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        self.0.borrow_mut().raw_input(ctx, raw);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.0.borrow_mut().finish();
    }
}

/// The window's state between frames.
struct Gui {
    /// The TX-6 in the column, while it is the unit.
    unit: UnitView,
    /// The sound files last chosen for its inputs.
    unit_files: [Option<PathBuf>; 6],
    /// Its MIDI ports were opened ([`Gui::unit_midi`]).
    usb_midi_on: bool,
    /// The window's egui, once it is open.
    ctx: Option<egui::Context>,
    args: Args,
    t0: Instant,
    link: CommandLink,
    shared: Arc<Shared>,
    /// `None` once [`Gui::finish`] has run.
    emu: Option<Emu>,
    /// What the master boots (`None`: no board, the fake platform), and waffle-boot's download
    /// (`frontend::bootsrc`).
    boot_source: Option<board::boot::BootSource>,
    downloader: frontend::bootsrc::Downloader,
    /// The check for a newer emu-xy, and its download (`frontend::update`).
    updater: Updater,
    /// The Settings tab (`frontend::gui::settings`): the settings and the setup, which the
    /// menus and the hotkeys change too ([`Gui::change`]), when it last looked at the disk, the
    /// firmware import, whether the tab is shown.
    desk: Desk,
    desk_at: Instant,
    /// The Settings page had the keyboard when this pass's keys came (Escape has given it up by
    /// the time the window looks at its own).
    page_keys: bool,
    importer: frontend::setup::Importer,
    settings_on: bool,
    /// The emulator's stop for want of waffle-boot has opened the Settings tab once.
    stop_shown: bool,
    audio: Option<AudioOut>,
    mapper: Arc<Mutex<Mapper>>,
    user_map: Option<PathBuf>,
    saved_at: String,
    record_path: PathBuf,
    midi_in: MidiKeys,
    /// The inputs MIDI made, sent already: for the face.
    midi_shown: Receiver<Input>,
    midi_open: Option<JoinHandle<Midi>>,
    /// The MIDI settings changed while the ports were being opened: open them again.
    midi_again: bool,
    midi: Arc<Mutex<Option<Midi>>>,
    /// The computer's MIDI inputs, for the Settings tab (looked at on a thread when its page
    /// is opened).
    midi_ports: Arc<Mutex<Option<Vec<String>>>>,
    ports_asked: bool,
    opts: ViewOpts,
    geo: ui::Geometry,
    board_name: Option<String>,
    title: String,
    start: Instant,
    screen: Vec<u32>,
    enlarged: Option<(u32, u32, Vec<u32>)>,
    mon: Monitor,
    meter: MeterView,
    /// The Audio section is on screen (the waker wakes the window for the meter only then).
    meter_shown: Arc<std::sync::atomic::AtomicBool>,
    /// The macOS menu bar (`None` elsewhere, or when it could not be built: the menus are then
    /// drawn in the window).
    #[cfg(target_os = "macos")]
    native_menu: Option<frontend::gui::native_menu::NativeMenu>,
    #[cfg(not(target_os = "macos"))]
    native_menu: Option<()>,
    dbg: DebuggerUi,
    /// The breakpoint the guest last stopped at: a new one selects its core.
    last_hit: Option<(u8, u32)>,
    /// When the start-up card's phase began (`frontend::gui::startup`).
    phase_clock: frontend::gui::startup::PhaseClock,
    last_frame: Option<Arc<devices::display::Frame>>,
    /// Counts the pictures `last_frame` had.
    picture: u64,
    te_pulses: u64,
    /// The snapshot looked at last ([`Published::seq`]), and its monitors' numbers.
    seen_seq: u64,
    metrics: Option<Arc<frontend::metrics::Metrics>>,
    held: HashSet<String>,
    snap: Published,
    redraw: bool,
    /// The face: keys held (from any source), knob pointers.
    face_in: FaceInput,
    mouse_was_down: bool,
    captured: Option<Target>,
    grab: Option<KnobGrab>,
    /// The volume knob's drag: the value and the pointer where it started.
    vol_grab: Option<(i32, f32, f32)>,
    click_up: Option<(u8, Instant)>,
    /// Ctrl+H: the legend on the keys and the help window.
    help_on: bool,
    editor: KeyEditor,
    /// The Storage tab (`frontend::gui::storage`): its state, whether it is the tab shown, and
    /// when the listing was last asked for (it is asked again every 2 s while shown; the
    /// emulator answers only when something changed).
    storage: StorageView,
    storage_keys: storage_keys::Watch,
    storage_on: bool,
    storage_asked: Option<Instant>,
    volume_sync: VolumeSync,
    last_saved: Option<String>,
    seen_video_saved: Option<String>,
    note: Option<(String, Instant)>,
    /// The side panel's sections, rebuilt at most ten times a second.
    monitors: Vec<ui::Section>,
    debugger: Vec<ui::Section>,
    keys_sections: Vec<ui::Section>,
    lines_at: Instant,
    /// The tab they are of (`None`: the panel is closed).
    lines_of: Option<Tab>,
    /// Each core's "where" list's length and the Code listing's, fitted to the panel.
    where_n: usize,
    asm_lines: usize,
    /// The face and the displays as textures.
    column: FaceView,
    /// The column's last layout (the panel's Display row).
    display_lay: Option<ui::Layout>,
    /// The first lit frame shown is logged with its time since start (the fast start's measure).
    first_shown: bool,
    /// The first frame was drawn (its time logged).
    drawn_once: bool,
    /// The last start-up phase logged.
    phase_logged: String,
    /// Ctrl+Shift+Q: a window attached to a listening emulator stops it too.
    stop_emulator: bool,
    keys: Keys,
    quitting: bool,
    /// A window shot's outcome, from the renderer's callback.
    shots: (Sender<Shot>, Receiver<Shot>),
    /// `--window-shot-after`: taken once.
    shot_taken: bool,
    /// `--ui-script`: the window's input, in place of the computer's.
    script: Option<Script>,
    /// The press of the left button began over the column (not the panel, a menu, a window).
    press_in_column: bool,
    /// The waker thread (a repaint when the emulator publishes) stops when this is set.
    stop_waker: Arc<std::sync::atomic::AtomicBool>,
}

impl Gui {
    /// A frame.
    fn ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        if self.quitting {
            return;
        }
        let mut actions = Vec::new();
        let mut quit = self.before(&ctx, &mut actions);
        self.poll_download();
        let tab = self.tab();
        let note = self.dbg.note.clone();
        let prompt = format!(
            "{} >",
            debugger::CORE_NAMES
                .get(usize::from(self.dbg.core))
                .copied()
                .unwrap_or("core")
        );
        let help = self
            .help_on
            .then(|| ui::help_lines(&lock(&self.mapper).map));
        let (message, mcolor) = self.message();
        let hint = self.emu.as_mut().and_then(Emu::hint);
        let attached = self.emu.as_ref().is_some_and(Emu::attached);
        let d = self.density(&ctx);
        let (legend, selected, blink_on) = self.face_look(&ctx);
        let volume = lock(&self.mapper).knob(face::VOLUME).unwrap_or(0);
        let fs = FaceState {
            model: self.model(),
            leds: &self.snap.leds,
            blink_on,
            pressed: &self.face_in.pressed,
            volume,
            legend: legend.as_deref(),
            selected,
        };
        // a new picture when a frame arrives or the view's switches change
        let seq = self.picture
            ^ (u64::from(self.opts.swap_rb) << 62)
            ^ (u64::from(self.opts.invert) << 61)
            ^ (u64::from(self.opts.orientation == Orientation::Panel) << 60);
        let col = face_view::Column {
            face: &fs,
            screen: &self.screen,
            enlarged: match &self.enlarged {
                Some((w, h, px)) => (*w, *h, px),
                None => (view::UI_W, view::UI_H, &self.screen),
            },
            seq,
        };
        let startup_elapsed = self
            .phase_clock
            .elapsed(self.snap.status.startup.as_ref(), Instant::now());
        let settings_page = self.on_settings().then(|| self.settings_view());
        if self.downloader.busy()
            || matches!(self.importer.state(), frontend::setup::Import::Busy(..))
        {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        if let Some(t) = self.updater.tick(self.desk.prefs.now().update_check) {
            ctx.request_repaint_after(t);
        }
        let update = NoticeView {
            notice: self.updater.notice(),
            home: std::env::var_os("HOME").map(PathBuf::from),
        };
        if matches!(update.notice, Notice::Downloading { .. }) {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        let no_unit = frontend::tx6::State::default();
        let is_tx6 = self.model() == Model::Tx6;
        let mut chrome = window::Chrome {
            status: &self.snap.status,
            tab,
            panel: self.geo.panel,
            scale: self.geo.ui,
            monitors: &self.monitors,
            debugger: &self.debugger,
            keys: &self.keys_sections,
            settings: settings_page.as_ref(),
            storage: Some(&mut self.storage),
            note: note.as_ref().map(|(n, c)| (n.as_str(), *c)),
            prompt: &prompt,
            line: &mut self.dbg.line,
            line_focused: self.dbg.focused,
            help: help.as_deref(),
            message: (&message, mcolor),
            hint,
            switches: window::Switches {
                orientation: self.opts.orientation,
                zoom: self.geo.zoom,
                swap_rb: self.opts.swap_rb,
                invert: self.opts.invert,
                help: self.help_on,
                attached,
            },
            debugger_to_top: std::mem::take(&mut self.dbg.to_top),
            startup_elapsed,
            live: panel::Live {
                meter: Some(&self.meter),
                audio_view: self.desk.prefs.now().audio_view,
                now_s: Some(self.start.elapsed().as_secs_f64()),
            },
            menu_bar: self.native_menu.is_none(),
            update: &update,
            unit: is_tx6.then(|| UnitPanel {
                state: self.snap.unit.as_deref().unwrap_or(&no_unit),
                files: &self.unit_files,
                finish: self.desk.prefs.now().tx6_finish,
            }),
        };
        let tree = menu::tree(&window::menu_state(&chrome));
        let mut worked = unit_view::Done::default();
        #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
        let (mut drawn, lay) = if chrome.unit.is_some() {
            let mut mapper = lock(&self.mapper);
            let map = (self.help_on || self.editor.on).then(|| mapper.map.clone());
            let shown = unit_view::Shown {
                finish: self.desk.prefs.now().tx6_finish,
                keys: map.as_ref(),
                editing: self.editor.on,
                selected: self.editor.selected.filter(|_| self.editor.on),
            };
            let (drawn, done) =
                window::frame_beside(ui, &mut chrome, &mut self.unit, shown, &mut mapper);
            worked = done;
            (drawn, None)
        } else {
            let (drawn, lay) = window::frame(ui, &mut chrome, &mut self.column, &col, self.geo, d);
            (drawn, Some(lay))
        };
        #[cfg(target_os = "macos")]
        if let Some(n) = self.native_menu.as_mut() {
            n.sync(&tree);
            for id in n.take() {
                let action = if id == menu::APP_QUIT {
                    Some(menu::Action::Hotkey(Hotkey::Quit, false))
                } else {
                    menu::find(&tree, &id).filter(|i| i.shown).map(|i| i.action)
                };
                if let Some(a) = action {
                    drawn.events.extend(menu::events(a, self.geo.zoom));
                }
            }
        }
        let _ = &tree;
        // the window's first frame, and each start-up phase as the card first shows it
        let phase = self.snap.status.startup.as_ref().map(|s| s.phase.as_str());
        if !self.drawn_once || phase.is_some_and(|p| p != self.phase_logged) {
            let at = self.t0.elapsed().as_millis();
            if !self.drawn_once {
                self.drawn_once = true;
                eprintln!("emu-xy-gui: window drawn at {at} ms");
            }
            if let Some(p) = phase.filter(|p| *p != self.phase_logged) {
                eprintln!("emu-xy-gui: start-up card: {p} at {at} ms");
                self.phase_logged = p.to_string();
            }
        }
        if !self.first_shown && self.last_frame.as_ref().is_some_and(|f| f.display_on) {
            self.first_shown = true;
            eprintln!(
                "emu-xy-gui: first frame shown at {} ms (guest {:.3} s, {})",
                self.t0.elapsed().as_millis(),
                self.snap.status.guest_ns as f64 / 1e9,
                self.snap.status.platform
            );
        }
        for e in drawn.events {
            self.event(&ctx, e, &mut actions, &mut quit);
        }
        self.storage_poll();
        self.fit(drawn.spare);
        self.display_lay = lay;
        let mut inputs = worked.inputs;
        if let Some(lay) = &lay {
            self.mouse(&ctx, drawn.column, lay, &mut inputs);
        }
        if let Some(b) = worked.selected {
            self.editor.select(b);
            self.refresh();
        }
        for i in inputs {
            self.input(i);
        }
        if self.script.as_ref().is_some_and(Script::wants_shot) {
            actions.push(PanelButton::ShotWindow);
        }
        for a in actions {
            self.action(&ctx, a);
        }
        if quit {
            self.quitting = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        // The title names the program, the platform and the board, and is set only when that
        // changes (time, speed and audio are in the panel).
        let mut t = ui::title(&self.snap.status, self.board_name.as_deref());
        if self.snap.status.video.is_some() {
            t.push_str("  REC");
        }
        if t != self.title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(t.clone()));
            self.title = t;
        }
        // the panel's values at ten a second while the guest runs (the waker thread wakes the
        // window for a new picture or state); no slower than the graphs' samples can stand
        // when they are not on screen; a note goes after 5 s
        let shown = self.geo.panel && tab == Tab::Monitors;
        let status = &self.snap.status;
        if status.stopped.is_none() || self.note.is_some() {
            let values = shown || (self.geo.panel && tab == Tab::Debugger);
            ctx.request_repaint_after(Duration::from_millis(match values {
                true => 100,
                false if status.paused => 250,
                false => 125,
            }));
        }
        // the meter at the display's rate while it shows something moving (signal, a fall, a
        // hold, a lit clip box) and is on screen; still when silent. The delay holds it to a
        // rate when the display is asleep and does not.
        self.meter_shown
            .store(shown, std::sync::atomic::Ordering::Relaxed);
        if shown && self.meter.active(ui::LEVEL_FLOOR_DB) {
            ctx.request_repaint_after(Duration::from_millis(4));
        } else if shown && self.graphs_moving() {
            // the graphs slide less than a pixel in a 30th of a second
            ctx.request_repaint_after(GRAPH_STEP);
        }
    }

    /// The input of the next frame, before egui has it.
    fn raw_input(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        if let Some(s) = &mut self.script {
            let keys = s.feed(ctx, raw);
            if let Ok(mut q) = self.keys.lock() {
                q.extend(keys.into_iter().map(KeyIn::Key));
            }
        }
        // The keys are the window's own (from winit, `RawKeys`). egui gets them only while the
        // debugger's command line has the keyboard, for its text, and then not those the
        // window handles itself (Enter, Escape, Tab, Up, Down) nor any with Ctrl (the
        // hotkeys), and while the Settings page has it (`page::takes_key`: Tab moves it
        // there); otherwise none, so that Tab, Space and Enter never move egui's focus or
        // press its widgets.
        let line = self.dbg.focused;
        let settings = self.on_settings();
        let on_page = settings && page::has_keyboard(ctx);
        self.page_keys = on_page;
        // the file browser's: every key it takes (`gui::storage::keys`)
        if self.browser_keys() {
            raw.events
                .retain(|e| storage_keys::passes(e, cfg!(target_os = "macos")));
            return;
        }
        raw.events.retain(|e| match e {
            egui::Event::Key { key, modifiers, .. } if settings => {
                page::takes_key(on_page, *key == egui::Key::Tab, modifiers.ctrl)
            }
            egui::Event::Key { key, modifiers, .. } => {
                use egui::Key as K;
                line && !modifiers.ctrl
                    && !matches!(
                        key,
                        K::Enter | K::Escape | K::Tab | K::ArrowUp | K::ArrowDown
                    )
            }
            egui::Event::Text(_) | egui::Event::Ime(_) | egui::Event::Paste(_) => line || on_page,
            _ => true,
        });
    }

    fn refresh(&mut self) {
        self.lines_at = Instant::now() - Duration::from_secs(1);
    }

    /// Change a setting: the one way for the Settings tab, the menus and the hotkeys. It is
    /// saved, and what can act at once does; the rest waits for a restart
    /// (`frontend::bootsrc::Desk::waiting`).
    fn change(&mut self, ctx: &egui::Context, c: &Change) {
        if let Change::RealTime(on) = c {
            self.send(Command::SetThrottled(*on));
            // an attached window's emulator is not this window's to remember
            if self.desk.mode == Mode::Attached {
                return;
            }
        }
        if let Err(e) = self.desk.prefs.set(c) {
            eprintln!("emu-xy-gui: {e}");
            self.note = Some((e, Instant::now()));
        }
        let p = self.desk.prefs.now();
        self.opts = view_opts(p);
        (self.geo.orientation, self.geo.zoom) = (p.orientation, p.zoom());
        if self.geo.ui != p.text_size {
            self.geo.ui = p.text_size;
            frontend::gui::style(ctx, p.text_size);
        }
        if c.key() == Key::MidiIn {
            self.open_midi();
        }
        self.redraw = true;
        self.refresh();
        ctx.request_repaint();
    }

    /// Open the MIDI ports the settings name, on a thread, in place of those open (the USB
    /// ports stay as they are if they are still wanted).
    /// Whether the TX-6 is a MIDI device of this computer: while a computer is in its socket.
    fn unit_midi(&self) -> bool {
        let unit = self.snap.unit.as_ref();
        unit.is_some_and(|u| u.socket == frontend::tx6::Socket::Computer)
            && self.desk.prefs.now().midi_in != MidiIn::Off
    }

    fn open_midi(&mut self) {
        if self.midi_open.is_some() {
            self.midi_again = true;
            return;
        }
        let have = lock(&self.midi).take().unwrap_or_default();
        let mut want = MidiWant::new(&self.args, self.desk.prefs.now(), self.model());
        self.usb_midi_on = self.unit_midi();
        want.usb_midi |= self.usb_midi_on;
        match spawn_midi(want, have, self.midi_in.clone(), self.link.clone()) {
            Ok(h) => self.midi_open = Some(h),
            Err(e) => self.note = Some((e, Instant::now())),
        }
    }

    /// Whether the Settings page is on screen.
    fn on_settings(&self) -> bool {
        self.geo.panel && self.tab() == Tab::Settings
    }

    /// The menus as they are now (the macOS menu bar is built from this at the start).
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn menu_tree(&self) -> Vec<menu::Menu> {
        menu::tree(&self.menu_state())
    }

    /// What the menus show.
    fn menu_state(&self) -> menu::State<'_> {
        menu::State {
            status: &self.snap.status,
            tab: self.tab(),
            panel: self.geo.panel,
            switches: window::Switches {
                orientation: self.opts.orientation,
                zoom: self.geo.zoom,
                swap_rb: self.opts.swap_rb,
                invert: self.opts.invert,
                help: self.help_on,
                attached: self.emu.as_ref().is_some_and(Emu::attached),
            },
            audio_view: self.desk.prefs.now().audio_view,
        }
    }

    fn send(&self, c: Command) {
        self.link.send(c);
    }

    /// An input for the unit, shown on the face.
    fn input(&mut self, i: Input) {
        self.face_in.note(&i);
        self.unit.note(&i);
        if let (Some(s), Input::Key { down: true, .. }) = (&mut self.script, &i) {
            s.note_press();
        }
        self.send(Command::Input(i));
    }

    /// A key as it comes from the system, between frames: when it plays the unit (as
    /// [`Gui::keyboard`] would have it at the next frame) it is sent, or let go, now. False when
    /// it is the frame's: a hotkey, or a key the panel has the use of.
    fn key_now(&mut self, k: &KeyIn) -> bool {
        let k = match k {
            KeyIn::Key(k) => k,
            KeyIn::Unfocused => {
                self.let_go();
                return true;
            }
        };
        if k.down {
            // the system's repeats are the command line's alone
            if k.repeat && !self.dbg.focused {
                return true;
            }
            let on_page = self.on_settings() && self.ctx.as_ref().is_some_and(page::has_keyboard);
            if !self.plays(k, on_page) {
                return false;
            }
        }
        self.key_to_unit(k);
        true
    }

    /// Whether the key `k` pressed now is the unit's, with the Settings page's controls having
    /// the keyboard or not (`on_page`).
    fn plays(&self, k: &RawKey, on_page: bool) -> bool {
        let page = self.on_settings() && page::takes_key(on_page, k.name == "Tab", k.ctrl);
        let mac = cfg!(target_os = "macos");
        !page
            && !storage_keys::takes(self.browser_keys(), k.name, k.ctrl, k.shift, mac)
            && ui::route_key(k.name, k.ctrl, k.shift, self.dbg.focused, self.editor.on)
                == ui::KeyRoute::Device
    }

    /// The unit's key `k`: down, or up when it was down.
    fn key_to_unit(&mut self, k: &RawKey) {
        if !k.down && !self.held.remove(k.name) {
            return;
        }
        let (i, action) = {
            let mut m = lock(&self.mapper);
            (m.host_key(k.name, k.down), m.map.host.get(k.name).cloned())
        };
        if self.model() == Model::Tx6 {
            self.unit.key(k.name, action.filter(|_| k.down));
        }
        if let Some(i) = i {
            if k.down {
                self.held.insert(k.name.to_string());
            }
            self.input(i);
        }
    }

    /// The unit's held keys are let go: the keyboard is another's now.
    fn let_go(&mut self) {
        for name in std::mem::take(&mut self.held) {
            let i = lock(&self.mapper).host_key(&name, false);
            if let Some(i) = i {
                self.input(i);
            }
        }
        for i in self.unit.let_go() {
            self.input(i);
        }
    }

    /// Whether the computer's keys are the file browser's now, not the unit's.
    fn browser_keys(&self) -> bool {
        self.geo.panel && self.tab() == Tab::Storage && self.storage.has_keys()
    }

    /// The tab the side panel shows: the debugger's or the key editor's while open.
    fn tab(&self) -> Tab {
        if self.dbg.open {
            Tab::Debugger
        } else if self.editor.on {
            Tab::Keys
        } else if self.storage_on {
            Tab::Storage
        } else if self.settings_on {
            Tab::Settings
        } else {
            Tab::Monitors
        }
    }

    /// Device pixels per point: `--density`, else the screen's (winit's scale factor).
    fn density(&self, ctx: &egui::Context) -> f32 {
        match self.args.density {
            Some(d) => d as f32,
            None => ctx
                .pixels_per_point()
                .round()
                .clamp(1.0, ui::MAX_DENSITY as f32),
        }
    }

    /// The status bar's message: the window's note (5 s), the stop, or the platform's.
    fn message(&self) -> (String, u32) {
        let s = &self.snap.status;
        match (&s.stopped, &self.note) {
            (Some(e), _) => (format!("STOPPED: {e}"), ui::palette::RED),
            (None, Some((n, _))) => (n.clone(), ui::palette::WHITE),
            (None, None) => (s.message.clone(), ui::palette::GREY),
        }
    }

    /// Before the chrome is drawn: the keys, MIDI, the emulator's snapshot, the panel's
    /// sections (ten times a second), a window shot. Returns whether to quit.
    fn before(&mut self, ctx: &egui::Context, actions: &mut Vec<PanelButton>) -> bool {
        let mut quit = self
            .args
            .quit_after
            .is_some_and(|d| self.start.elapsed() >= d);
        if let Some(after) = self.args.window_shot_after {
            if !self.shot_taken && self.start.elapsed() >= after {
                self.shot_taken = true;
                actions.push(PanelButton::ShotWindow);
            }
        }
        while let Ok(r) = self.shots.1.try_recv() {
            let r = r.map_err(|e| format!("screenshot: {e}"));
            // a script's shots do not change what the window shows
            match &mut self.script {
                Some(s) => s.shot_done(r.map(|_| ())),
                None => {
                    let m = r.map_or_else(|e| e, |p| format!("saved {}", p.display()));
                    self.note = Some((m, Instant::now()));
                }
            }
        }
        self.keyboard(ctx, actions, &mut quit);
        while let Ok(i) = self.midi_shown.try_recv() {
            self.face_in.note(&i);
        }
        self.take_published();
        // the meter's needles step every frame; the panel's figures at ten a second
        self.meter.refresh(self.start.elapsed().as_secs_f64());
        let tab = self.geo.panel.then(|| self.tab());
        if tab != self.lines_of || self.lines_at.elapsed() >= Duration::from_millis(100) {
            self.lines_of = tab;
            self.sections(tab);
            self.lines_at = Instant::now();
        }
        quit
    }

    /// The keys from winit: hotkeys, the command line's keys, the key editor's, the device's.
    fn keyboard(&mut self, ctx: &egui::Context, actions: &mut Vec<PanelButton>, quit: &mut bool) {
        let was_focused = self.dbg.focused;
        let was_editing = self.editor.on;
        let settings = self.on_settings();
        let on_page = settings && self.page_keys;
        let mut to_page = false;
        let browsing = self.browser_keys();
        let raw: Vec<KeyIn> = self
            .keys
            .lock()
            .map(|mut q| q.drain(..).collect())
            .unwrap_or_default();
        for k in raw {
            let k = match k {
                KeyIn::Key(k) => k,
                KeyIn::Unfocused => {
                    // a key let go while another window had the keyboard is never seen
                    self.let_go();
                    continue;
                }
            };
            if !k.down {
                self.key_to_unit(&k);
                continue;
            }
            // the command line, with the focus, takes repeats (its text: egui's)
            if k.repeat && !self.dbg.focused {
                continue;
            }
            let (name, ctrl, shift) = (k.name, k.ctrl, k.shift);
            // the Settings page has the keyboard, or Tab gives it: egui works its controls
            if settings && page::takes_key(on_page, name == "Tab", ctrl) {
                to_page = true;
                continue;
            }
            // the file browser has the keyboard: egui gives it the key, the unit never sees it
            if storage_keys::takes(browsing, name, ctrl, shift, cfg!(target_os = "macos")) {
                continue;
            }
            // where the key goes (`ui::route_key`): a hotkey, the debugger's command line, the
            // key editor or the machine; Escape is a key like any other
            let route = ui::route_key(name, ctrl, shift, self.dbg.focused, self.editor.on);
            match route {
                ui::KeyRoute::Hotkey(hk) => self.hotkey(ctx, hk, shift, actions, quit),
                // the command line has the keyboard: nothing reaches the device; egui edits
                // the text, the window runs it, goes through its history, changes the core
                // and gives the keys back
                ui::KeyRoute::Debugger => {
                    if !matches!(
                        name,
                        "Enter" | "NumPadEnter" | "Escape" | "Tab" | "Up" | "Down"
                    ) {
                        continue;
                    }
                    if let Edit::Run(cmds) = self.dbg.key(name, shift) {
                        for c in cmds {
                            self.send(c);
                        }
                        for c in debugger::requests(&mut self.dbg) {
                            self.send(c);
                        }
                    }
                    self.refresh();
                }
                // the key editor has the keyboard: the key is bound, nothing reaches the device
                ui::KeyRoute::Editor => {
                    if self.editor.key(&mut lock(&self.mapper).map, name) == KeyOutcome::Changed {
                        self.note = Some((
                            save_user_map(self.user_map.as_deref(), &lock(&self.mapper).map),
                            Instant::now(),
                        ));
                    }
                    self.refresh();
                }
                // Escape is a key like any other (it does not quit): the map's
                ui::KeyRoute::Device => self.key_to_unit(&k),
            }
        }
        // the command line, the key editor, the Settings page or the file browser took the
        // keyboard: the device's held keys are released
        let to_browser = self.storage_keys.just_taken(browsing);
        if (self.dbg.focused && !was_focused)
            || (self.editor.on && !was_editing)
            || to_page
            || to_browser
        {
            self.let_go();
        }
    }

    /// A hotkey (Ctrl held), or the menu item that does what it does.
    fn hotkey(
        &mut self,
        ctx: &egui::Context,
        hk: Option<Hotkey>,
        shift: bool,
        actions: &mut Vec<PanelButton>,
        quit: &mut bool,
    ) {
        let status = self.snap.status.clone();
        if hk.is_some_and(|h| !menu::applies(h, &self.menu_state())) {
            let m = format!("the {} does not have this", self.model().title());
            self.note = Some((m, Instant::now()));
            ctx.request_repaint();
            return;
        }
        // the settings' hotkeys and menu items
        if let Some(c) = hk.and_then(|h| h.change(self.desk.prefs.now(), status.throttled)) {
            self.change(ctx, &c);
            return;
        }
        match hk {
            Some(Hotkey::SaveSnapshot) => {
                self.send(Command::SaveSnapshot(self.args.snapshot.clone()))
            }
            Some(Hotkey::LoadSnapshot) => {
                self.send(Command::LoadSnapshot(self.args.snapshot.clone()))
            }
            Some(Hotkey::ToggleRecord) if status.recording => self.send(Command::StopRecording),
            Some(Hotkey::ToggleRecord) => {
                self.send(Command::StartRecording(self.record_path.clone()))
            }
            Some(Hotkey::Replay) => self.send(Command::StartReplay(self.record_path.clone())),
            Some(Hotkey::TogglePause) => self.send(Command::TogglePause),
            Some(Hotkey::TogglePanel) => {
                // the window keeps its size: the face takes the panel's room, or gives it back
                self.geo.panel = !self.geo.panel;
                self.refresh();
            }
            Some(Hotkey::ToggleHelp) => self.help_on = !self.help_on,
            Some(Hotkey::Screenshot) if shift => actions.push(PanelButton::ShotWindow),
            Some(Hotkey::Screenshot) => actions.push(PanelButton::ShotDisplay),
            Some(Hotkey::RestartBootloader) => actions.push(PanelButton::RestartBootloader),
            Some(Hotkey::ToggleVideo) => actions.push(PanelButton::Video),
            Some(Hotkey::ToggleKeyEditor) => actions.push(PanelButton::EditKeys),
            Some(Hotkey::Quit) => *quit = true,
            Some(Hotkey::QuitEmulator) => {
                *quit = true;
                self.stop_emulator = true;
            }
            Some(Hotkey::Restart) => actions.push(PanelButton::Restart),
            Some(Hotkey::Debugger) => {
                // the debugger's sections take the key editor's place
                self.editor.set_on(false);
                // closed: open with the command line focused; open and focused: close; open:
                // focus the command line
                match (self.dbg.open, self.dbg.focused) {
                    (false, _) => (self.dbg.open, self.dbg.focused) = (true, true),
                    (true, true) => (self.dbg.open, self.dbg.focused) = (false, false),
                    (true, false) => self.dbg.focused = true,
                }
                if self.dbg.open {
                    // the panel shows the debugger
                    self.geo.panel = true;
                }
                for c in debugger::requests(&mut self.dbg) {
                    self.send(c);
                }
                self.refresh();
            }
            Some(Hotkey::Rewind) => {
                self.send(Command::Debug(DebugCommand::Rewind { ms: 1000 }));
                self.refresh();
            }
            Some(Hotkey::Reload) => {
                self.send(Command::Reload);
                self.note = Some(("reload: rebuilding the board".into(), Instant::now()));
                self.refresh();
            }
            Some(Hotkey::Step) => self.send(Command::Debug(DebugCommand::Step {
                core: self.dbg.core,
                count: 1,
            })),
            // settings: changed above
            Some(
                Hotkey::ToggleThrottle
                | Hotkey::CycleOrientation
                | Hotkey::CycleZoom
                | Hotkey::SwapRb
                | Hotkey::Invert,
            )
            | None => {}
        }
        ctx.request_repaint();
    }

    /// What the chrome asked for.
    fn event(
        &mut self,
        ctx: &egui::Context,
        e: UiEvent,
        actions: &mut Vec<PanelButton>,
        quit: &mut bool,
    ) {
        match e {
            UiEvent::Hotkey(h, shift) => self.hotkey(ctx, Some(h), shift, actions, quit),
            UiEvent::Update(e) => self.update_event(e),
            UiEvent::Unit(UnitEvent::Input(i)) => self.input(i),
            UiEvent::Unit(UnitEvent::Finish(f)) => self.change(ctx, &Change::Finish(f)),
            UiEvent::Unit(UnitEvent::PickFile(track)) => {
                let d = rfd::FileDialog::new()
                    .set_title("A sound for this input")
                    .add_filter("WAV files", &["wav", "WAV"]);
                if let Some(file) = dialog::pick_file(d) {
                    self.unit_files[track] = Some(file.clone());
                    self.send(Command::PlayAt {
                        track: track as u8,
                        file,
                    });
                }
            }
            UiEvent::Panel(PanelEvent::Button(b)) => actions.push(b),
            UiEvent::Panel(PanelEvent::AudioView(v)) => self.change(ctx, &Change::AudioView(v)),
            UiEvent::Panel(PanelEvent::Fold(t)) => {
                self.dbg.set_fold(&t, None);
                self.refresh();
            }
            UiEvent::Panel(PanelEvent::Timeline { fx, room }) => {
                if let Some(t) = &self.snap.status.timeline {
                    if let Some(c) = debugger::timeline_click(t, fx, room) {
                        self.send(c);
                    }
                }
            }
            UiEvent::Panel(PanelEvent::ListEntry { row, fx }) => {
                if let (true, Some(b)) = (self.editor.on, self.editor.list_entry(row, fx)) {
                    self.editor.select(b);
                    self.refresh();
                }
            }
            UiEvent::Tab(t) => {
                self.storage_on = t == Tab::Storage;
                self.settings_on = t == Tab::Settings;
                match t {
                    Tab::Settings => {
                        self.editor.set_on(false);
                        (self.dbg.open, self.dbg.focused) = (false, false);
                        self.geo.panel = true;
                    }
                    Tab::Storage => {
                        self.editor.set_on(false);
                        (self.dbg.open, self.dbg.focused) = (false, false);
                        self.geo.panel = true;
                        self.storage_asked = None;
                    }
                    Tab::Monitors => {
                        self.editor.set_on(false);
                        (self.dbg.open, self.dbg.focused) = (false, false);
                    }
                    Tab::Debugger if !self.dbg.open => {
                        self.hotkey(ctx, Some(Hotkey::Debugger), false, actions, quit)
                    }
                    Tab::Keys if !self.editor.on => actions.push(PanelButton::EditKeys),
                    _ => {}
                }
                for c in debugger::requests(&mut self.dbg) {
                    self.send(c);
                }
                self.refresh();
            }
            UiEvent::LineFocus(f) => {
                self.dbg.focused = f;
                self.refresh();
            }
            UiEvent::SaveSnapshotAs(p) => self.send(Command::SaveSnapshot(p)),
            UiEvent::LoadSnapshotFrom(p) => self.send(Command::LoadSnapshot(p)),
            UiEvent::ReplayFrom(p) => self.send(Command::StartReplay(p)),
            UiEvent::Storage(ev) => self.storage_event(ev),
            UiEvent::Settings(ev) => self.settings_event(ctx, ev, actions, quit),
            UiEvent::Dropped(files) => {
                // a snapshot loads; an input script replays; anything else goes to the
                // storage while its tab is shown
                let mut msg = Vec::new();
                let mut add = Vec::new();
                for f in files {
                    match f.extension().and_then(|e| e.to_str()) {
                        Some("snap") => {
                            msg.push(format!("loading {}", f.display()));
                            self.send(Command::LoadSnapshot(f));
                        }
                        Some("rec") => {
                            msg.push(format!("replaying {}", f.display()));
                            self.send(Command::StartReplay(f));
                        }
                        _ if self.tab() == Tab::Storage => add.push(f),
                        _ => msg.push(format!(
                            "{}: not a snapshot (.snap) or a recording (.rec) (View > Storage \
                             takes other files)",
                            f.display()
                        )),
                    }
                }
                if !add.is_empty() {
                    msg.push(format!(
                        "{} to add to {}",
                        add.len(),
                        self.storage.here_name()
                    ));
                    self.storage.ask_add(add);
                }
                self.note = Some((format!("dropped: {}", msg.join("; ")), Instant::now()));
            }
        }
    }

    /// The "where" lists and the Code listing as long as the panel has room for: one more row
    /// for each row's height left over, one fewer for each that did not fit.
    fn fit(&mut self, spare: Option<(Tab, f32, f32)>) {
        let Some((tab, spare, row)) = spare else {
            return;
        };
        let (n, lo, hi) = match tab {
            Tab::Monitors => (&mut self.where_n, ui::WHERE_MIN, ui::WHERE_MAX),
            Tab::Debugger => (
                &mut self.asm_lines,
                debugger::ASM_MIN,
                debugger::ASM_BEFORE + debugger::ASM_AFTER,
            ),
            Tab::Keys | Tab::Storage | Tab::Settings => return,
        };
        let m = window::fit(*n, spare, row, lo, hi);
        if m != *n {
            *n = m;
            self.refresh();
        }
    }

    /// The mouse on the column: press and release edges of the left button, a drag on a knob
    /// or the volume knob, the wheel over either (elsewhere it turns the map's wheel encoder).
    /// Only what happens over the column, not over the panel, a menu or the help.
    fn mouse(
        &mut self,
        ctx: &egui::Context,
        column: egui::Rect,
        lay: &ui::Layout,
        inputs: &mut Vec<Input>,
    ) {
        let (pos, down, pressed, wheel) = ctx.input(|i| {
            let wheel: f32 = i
                .events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::MouseWheel { unit, delta, .. } => {
                        Some(wheel_units(*unit, delta.y))
                    }
                    _ => None,
                })
                .sum();
            (
                i.pointer.latest_pos(),
                i.pointer.primary_down(),
                i.pointer.primary_pressed(),
                (wheel != 0.0).then_some(wheel),
            )
        });
        let over = pos.filter(|p| {
            column.contains(*p)
                && ctx
                    .layer_id_at(*p)
                    .is_none_or(|l| l.order == egui::Order::Background)
        });
        if pressed {
            self.press_in_column = over.is_some();
        }
        let mouse_down = down && self.press_in_column;
        let d = lay.density as f32 / 1.0;
        let to_px = |p: egui::Pos2| ((p.x - column.left()) * d, (p.y - column.top()) * d);
        let pos = pos.map(to_px);
        let target = over
            .map(to_px)
            .and_then(|(x, y)| ui::hit(lay, self.model(), x, y));
        // the key editor: a click on the face selects what the next computer key is bound to
        let editing_click = self.editor.on && target.is_some();
        if mouse_down && !self.mouse_was_down && editing_click {
            if let Some(t) = target {
                self.editor.select(self.editor.target_bind(t));
                self.refresh();
            }
        } else if mouse_down && !self.mouse_was_down {
            self.captured = target;
            match target {
                Some(Target::Key(k)) => inputs.push(Input::Key {
                    index: k,
                    down: true,
                }),
                Some(Target::Encoder(n)) => {
                    let (x0, y0) = pos.unwrap_or((0.0, 0.0));
                    self.grab = Some(KnobGrab {
                        n,
                        key: keymap::keys(self.model()).encoder_key(n),
                        x0,
                        y0,
                        t0: Instant::now(),
                        sent: 0,
                        mode: GrabMode::Pending,
                    });
                }
                Some(Target::Volume) => {
                    let (x0, y0) = pos.unwrap_or((0.0, 0.0));
                    let v = i32::from(lock(&self.mapper).knob(face::VOLUME).unwrap_or(0) as i16);
                    self.vol_grab = Some((v, x0, y0));
                }
                None => {}
            }
        } else if mouse_down {
            if let (Some((v0, x0, y0)), Some((x, y))) = (self.vol_grab, pos) {
                let v = face::volume_drag(v0, x - x0, y - y0, lay.k);
                inputs.extend(lock(&self.mapper).set_control(face::VOLUME, v));
            }
            if let (Some(g), Some((x, y))) = (self.grab.as_mut(), pos) {
                let (dx, dy) = (x - g.x0, y - g.y0);
                if g.mode == GrabMode::Pending {
                    if face::drag_started(dx, dy, lay.k) {
                        g.mode = GrabMode::Turning;
                    } else if g.t0.elapsed() >= Duration::from_millis(300) {
                        inputs.push(Input::Key {
                            index: g.key,
                            down: true,
                        });
                        g.mode = GrabMode::Holding;
                    }
                }
                if g.mode == GrabMode::Turning {
                    let steps = face::drag_steps(dx, dy, lay.k);
                    if steps != g.sent {
                        inputs.push(Input::Ctl {
                            index: g.n,
                            value: (steps - g.sent) as i16 as u16,
                        });
                        g.sent = steps;
                    }
                }
            }
        } else if self.mouse_was_down {
            self.vol_grab = None;
            if let Some(Target::Key(k)) = self.captured.take() {
                inputs.push(Input::Key {
                    index: k,
                    down: false,
                });
            }
            match self.grab.take() {
                Some(g) if g.mode == GrabMode::Pending => {
                    // Released before 0.3 s without a drag: a short press, released 80 ms later
                    // so the press is not lost in the same input slice.
                    inputs.push(Input::Key {
                        index: g.key,
                        down: true,
                    });
                    self.click_up = Some((g.key, Instant::now()));
                }
                Some(g) if g.mode == GrabMode::Holding => inputs.push(Input::Key {
                    index: g.key,
                    down: false,
                }),
                _ => {}
            }
        }
        if let Some((k, at)) = self.click_up {
            if at.elapsed() >= Duration::from_millis(80) {
                inputs.push(Input::Key {
                    index: k,
                    down: false,
                });
                self.click_up = None;
            }
        }
        // a hold on a knob, or the short click's release, is timed: look again soon
        if self.grab.is_some() || self.click_up.is_some() {
            ctx.request_repaint_after(Duration::from_millis(20));
        }
        self.mouse_was_down = mouse_down;
        // the wheel over the column; the panel's scroll areas take it over the panel
        let Some(dy) = wheel.filter(|_| over.is_some()) else {
            return;
        };
        if self.editor.on && target.is_some() {
            // the wheel over the face does nothing while the editor is on
            return;
        }
        let i = match target {
            Some(Target::Encoder(n)) => lock(&self.mapper).turn(n, dy),
            Some(Target::Volume) => {
                let v = i32::from(lock(&self.mapper).knob(face::VOLUME).unwrap_or(0) as i16);
                lock(&self.mapper).set_control(face::VOLUME, v + (dy * 512.0) as i32)
            }
            _ => lock(&self.mapper).wheel(dy),
        };
        inputs.extend(i);
    }

    /// What a panel button, a menu item or a hotkey asks for.
    fn action(&mut self, ctx: &egui::Context, a: PanelButton) {
        let msg = match a {
            PanelButton::Restart | PanelButton::RestartBootloader => {
                let bootloader = a == PanelButton::RestartBootloader;
                let mut msg = String::new();
                let mut again = false;
                let Some(emu) = self.emu.as_mut() else { return };
                if emu.ended() {
                    // the emulator process ended: start it again (attach again), then the
                    // bootloader's restart on the new one
                    msg = emu.restart(&self.link, &self.shared);
                    if emu.spawned() && !emu.ended() {
                        // the new process read the settings
                        self.desk.settings_taken();
                        again = true;
                    }
                    // the new emulator knows nothing of the debugger's view
                    self.dbg.names_asked = false;
                    if self.dbg.open {
                        for c in debugger::requests(&mut self.dbg) {
                            self.link.send(c);
                        }
                    }
                }
                if !emu.ended() && (bootloader || msg.is_empty()) {
                    self.link.send(Command::Restart { bootloader });
                    let m = if bootloader {
                        "restart into the bootloader: booting from power-on"
                    } else {
                        "restart: booting again"
                    };
                    msg = if msg.is_empty() {
                        m.into()
                    } else {
                        format!("{msg}; {m}")
                    };
                }
                if again {
                    self.emulator_started();
                }
                eprintln!("emu-xy-gui: {msg}");
                msg
            }
            PanelButton::ShotDisplay => {
                let dir = self.folder(Folder::Screenshots);
                match &self.last_frame {
                    Some(f) => saved(
                        &mut self.last_saved,
                        capture::save_display(&dir, f, &self.opts),
                    ),
                    None => "screenshot: no frame yet".into(),
                }
            }
            PanelButton::ShotWindow => {
                // the renderer reads the window's pixels after this frame; the callback saves
                // them (device pixels) and says so
                let dir = self.folder(Folder::Screenshots);
                let name = self.script.as_mut().and_then(Script::take_shot);
                let tx = self.shots.0.clone();
                let c = ctx.clone();
                ctx.request_screenshot(move |img| {
                    let px: Vec<u32> = img
                        .pixels
                        .iter()
                        .map(|p| {
                            let [r, g, b, _] = p.to_array();
                            (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b)
                        })
                        .collect();
                    let (w, h) = (img.size[0] as u32, img.size[1] as u32);
                    let r = match name {
                        Some(n) => capture::save_png_as(&dir.join(n + ".png"), w, h, &px),
                        None => capture::save_png(&dir, "emu-xy-window", w, h, &px),
                    };
                    if let Ok(p) = &r {
                        eprintln!("emu-xy-gui: window shot {}", p.display());
                    }
                    let _ = tx.send(r);
                    c.request_repaint();
                });
                ctx.request_repaint();
                String::new()
            }
            PanelButton::Video if self.snap.status.video.is_some() => {
                self.send(Command::StopVideo);
                "video: stopping".into()
            }
            PanelButton::Video => {
                let dir = self.folder(Folder::Videos);
                let stamp = capture::stamp(std::time::SystemTime::now());
                let base =
                    capture::free_path(&dir, "emu-xy-video", &stamp, "mp4").with_extension("");
                self.send(Command::StartVideo(base.clone()));
                format!("video: starting {}", base.display())
            }
            PanelButton::EditKeys => {
                self.editor.set_on(!self.editor.on);
                if self.editor.on {
                    (self.dbg.open, self.dbg.focused) = (false, false);
                    self.geo.panel = true;
                    for c in debugger::requests(&mut self.dbg) {
                        self.send(c);
                    }
                }
                String::new()
            }
            PanelButton::ClearKey => {
                if self.editor.clear(&mut lock(&self.mapper).map) == KeyOutcome::Changed {
                    save_user_map(self.user_map.as_deref(), &lock(&self.mapper).map)
                } else {
                    String::new()
                }
            }
            PanelButton::ResetKeys => {
                self.editor.reset(&mut lock(&self.mapper).map);
                // the file goes, so a later built-in map applies
                match self.user_map.as_deref().map(std::fs::remove_file) {
                    Some(Err(e)) if e.kind() != std::io::ErrorKind::NotFound => {
                        format!("keys: {e}")
                    }
                    _ => "keys: the built-in map (the key map file is removed)".into(),
                }
            }
        };
        if !msg.is_empty() {
            self.note = Some((msg, Instant::now()));
        }
        self.refresh();
    }

    /// A finished download or import: say so. The unit starts by itself only when "Download and
    /// start" asked for the download, or when it had stopped for want of waffle-boot (its first
    /// such stop opens the Settings tab). While the Settings page is on screen, the disk is
    /// looked at twice a second.
    fn poll_download(&mut self) {
        let missing = self
            .boot_source
            .as_ref()
            .is_some_and(|s| frontend::bootsrc::missing(s, self.snap.status.stopped.as_deref()));
        if missing && !self.stop_shown {
            self.stop_shown = true;
            (self.settings_on, self.storage_on, self.geo.panel) = (true, false, true);
            self.editor.set_on(false);
            (self.dbg.open, self.dbg.focused) = (false, false);
            let _ = self.desk.prefs.set(&Change::Category(Category::Setup));
        }
        let mut msg = None;
        if let Some(r) = self.importer.take() {
            msg = Some(match r {
                Err(e) => format!("firmware: {e}"),
                Ok(p) => {
                    let mut ok = format!("firmware: imported to {}", p.display());
                    if let Some(w) = frontend::setup::firmware_warning(&p) {
                        ok = format!("{ok}; {w}");
                    }
                    said(self.desk.imported(p), &ok)
                }
            });
        }
        if let Some(r) = self.downloader.take() {
            msg = Some(match r {
                Err(e) => {
                    self.desk.start_after_download(false);
                    format!("waffle-boot: {e}")
                }
                Ok(f) => {
                    let start = self.desk.downloaded(waffle_boot_version())
                        || (missing && self.desk.chosen() == Source::WaffleBoot);
                    if start {
                        format!("{}; {}", f.describe(), self.apply_settings())
                    } else {
                        f.describe()
                    }
                }
            });
        }
        if self.on_settings() {
            if self.desk_at.elapsed() >= Duration::from_millis(500) {
                self.desk_at = Instant::now();
                self.desk.refresh(waffle_boot_version());
            }
            self.look_at_midi_ports();
        }
        if let Some(m) = msg {
            eprintln!("emu-xy-gui: {m}");
            self.note = Some((m, Instant::now()));
        }
    }

    /// The computer's MIDI inputs, looked at each time the Audio and MIDI page is opened (on a
    /// thread: CoreMIDI may take its time), unless the command line said to leave MIDI alone.
    fn look_at_midi_ports(&mut self) {
        let shown = self.desk.prefs.now().category == Category::Audio;
        let no_midi = self.args.no_midi && self.desk.prefs.given(Key::MidiIn);
        if !shown || no_midi {
            self.ports_asked = false;
            return;
        }
        if std::mem::replace(&mut self.ports_asked, true) {
            return;
        }
        let ports = self.midi_ports.clone();
        let _ = std::thread::Builder::new()
            .name("emu-xy midi ports".into())
            .spawn(move || {
                let mut ins = midi_io::port_names().map(|p| p.0).unwrap_or_default();
                ins.retain(|n| !midi_io::own(n));
                if let Ok(mut p) = ports.lock() {
                    *p = Some(ins);
                }
            });
    }

    /// Where a folder of the Settings tab is.
    fn folder(&self, f: Folder) -> PathBuf {
        let p = self.desk.prefs.now();
        match f {
            Folder::Screenshots => capture::pictures_dir(p.screenshots_dir.as_deref()),
            Folder::Videos => capture::movies_dir(p.videos_dir.as_deref()),
            Folder::Saves => self
                .args
                .snapshot
                .parent()
                .filter(|d| !d.as_os_str().is_empty())
                .map_or_else(|| PathBuf::from("."), Path::to_path_buf),
            Folder::Own => self.desk.dir().map(Path::to_path_buf).unwrap_or_default(),
        }
    }

    /// What the Settings page shows.
    fn settings_view(&self) -> SettingsView {
        let st = &self.snap.status;
        let own = self.args.config.as_deref().or(self.user_map.as_deref());
        SettingsView {
            model: self.model(),
            download: self.downloader.state(),
            import: self.importer.state(),
            stopped: st.stopped.clone(),
            real_time: match st.stopped {
                Some(_) => self.desk.prefs.now().real_time,
                None => st.throttled,
            },
            legend: self.help_on,
            key_map: own
                .filter(|_| lock(&self.mapper).map != KeyMap::default_map(self.model()))
                .map(Path::to_path_buf),
            key_map_given: self.args.config.is_some(),
            midi_ports: self.midi_ports.lock().map(|p| p.clone()).unwrap_or(None),
            midi_open: match (&self.midi_open, &*lock(&self.midi)) {
                (None, Some(m)) => Some(m.ins.iter().map(|(n, _)| n.clone()).collect()),
                _ => None,
            },
            screenshots: self.folder(Folder::Screenshots),
            videos: self.folder(Folder::Videos),
            saves: self.folder(Folder::Saves),
            home: std::env::var_os("HOME").map(PathBuf::from),
            cli: std::env::current_exe()
                .ok()
                .and_then(|e| settings::cli_beside(&e)),
            update: self.updater.report(),
            ..SettingsView::new(self.desk.clone())
        }
    }

    /// What the Settings page asked for (the file dialogs run here).
    fn settings_event(
        &mut self,
        ctx: &egui::Context,
        ev: SettingsEvent,
        actions: &mut Vec<PanelButton>,
        quit: &mut bool,
    ) {
        let msg = match ev {
            SettingsEvent::Set(c) => {
                self.change(ctx, &c);
                String::new()
            }
            SettingsEvent::Pick(s) => match self.desk.pick(s) {
                (Pick::Chosen, r) => said(r, ""),
                (Pick::AskFile, _) => self.choose_file(s),
            },
            SettingsEvent::ChooseFile(s) => self.choose_file(s),
            SettingsEvent::Download | SettingsEvent::DownloadAndStart => {
                self.desk
                    .start_after_download(ev == SettingsEvent::DownloadAndStart);
                self.downloader.start(cli::fetch::LATEST_URL);
                "waffle-boot: asking for the latest release".into()
            }
            SettingsEvent::ImportFirmware => {
                let picked = dialog::pick_folder(
                    rfd::FileDialog::new()
                        .set_title("The firmware folder (it holds blackfin/bin/os.ldr)"),
                );
                match (picked, self.desk.dir()) {
                    (Some(p), Some(dir)) => {
                        self.importer.start(p, dir.to_path_buf());
                        "firmware: importing".into()
                    }
                    (Some(_), None) => format!("firmware: {}", board::boot::NO_CONFIG_DIR),
                    (None, _) => String::new(),
                }
            }
            SettingsEvent::Undo => said(self.desk.undo(), "settings: as they were"),
            SettingsEvent::Restart => self.apply_settings(),
            SettingsEvent::OpenFolder(f) => {
                let d = self.folder(f);
                match settings::open_folder(&d) {
                    Ok(()) => format!("opened {}", d.display()),
                    Err(e) => format!("open folder: {e}"),
                }
            }
            SettingsEvent::ChooseFolder(f) => {
                let picked = dialog::pick_folder(
                    rfd::FileDialog::new()
                        .set_title(if f == Folder::Videos {
                            "Where videos go"
                        } else {
                            "Where screenshots go"
                        })
                        .set_directory(self.folder(f)),
                );
                match (picked, f) {
                    (Some(p), Folder::Screenshots) => {
                        self.change(ctx, &Change::Screenshots(Some(p)))
                    }
                    (Some(p), Folder::Videos) => self.change(ctx, &Change::Videos(Some(p))),
                    _ => {}
                }
                String::new()
            }
            SettingsEvent::EditKeys => {
                if !self.editor.on {
                    actions.push(PanelButton::EditKeys);
                }
                String::new()
            }
            SettingsEvent::CheckForUpdate => {
                self.updater.check_now();
                String::new()
            }
            SettingsEvent::Legend => {
                self.hotkey(ctx, Some(Hotkey::ToggleHelp), false, actions, quit);
                String::new()
            }
        };
        if !msg.is_empty() {
            eprintln!("emu-xy-gui: {msg}");
            self.note = Some((msg, Instant::now()));
        }
        ctx.request_repaint();
    }

    /// What the notice of a newer release asked for. A script's run opens nothing outside the
    /// window: it prints what it would open.
    fn update_event(&mut self, e: UpdateEvent) {
        let scripted = self.script.is_some();
        let r = match (e, self.updater.notice()) {
            (UpdateEvent::Download, _) => {
                self.updater.download();
                Ok(())
            }
            (UpdateEvent::Cancel, _) => {
                self.updater.cancel();
                Ok(())
            }
            (UpdateEvent::Skip, _) => self.updater.skip(),
            (UpdateEvent::Close, _) => {
                self.updater.close();
                Ok(())
            }
            (UpdateEvent::WhatsNew, Notice::Found(f) | Notice::Failed { found: f, .. }) => {
                let url = f.version.page();
                if scripted {
                    eprintln!("emu-xy-gui: would open {url}");
                    return;
                }
                settings::open_url(&url)
            }
            (UpdateEvent::Show, Notice::Ready { file, .. }) => {
                if scripted {
                    eprintln!("emu-xy-gui: would show {}", file.display());
                    return;
                }
                settings::show_file(&file)
            }
            _ => Ok(()),
        };
        if let Err(e) = r {
            eprintln!("emu-xy-gui: {e}");
            self.note = Some((e, Instant::now()));
        }
        self.redraw = true;
    }

    /// The file dialog for a bootloader file or a flash dump; the file is then what the unit
    /// starts with.
    fn choose_file(&mut self, s: Source) -> String {
        let d = rfd::FileDialog::new();
        let d = match s {
            Source::FlashDump => d
                .set_title("A unit's SPI flash image (1 MiB)")
                .add_filter("flash image", &["bin"]),
            _ => d
                .set_title("A bootloader (LDR stream)")
                .add_filter("LDR stream", &["ldr"]),
        };
        match dialog::pick_file(d) {
            Some(p) => said(self.desk.chose_file(s, p), ""),
            None => String::new(),
        }
    }

    /// Start the emulator (again) on what the Settings page says: on the board file written
    /// from the setup, or with `--board` on that file with the chosen boot source in place of
    /// its own.
    fn apply_settings(&mut self) -> String {
        let on_setup = self.desk.on_setup();
        let given = match &self.desk.mode {
            Mode::Board(b) => Some(b.clone()),
            _ => None,
        };
        if on_setup || given.is_some() {
            if let Some(n) = self.desk.needs() {
                return format!("settings: first {n}");
            }
        }
        // the test pattern again has no boot source
        let src = self
            .desk
            .setup()
            .boot_source()
            .filter(|_| on_setup || given.is_some())
            // its board file says it
            .filter(|_| self.desk.model().on_the_board());
        // without --board, the board file written from the choices
        let board = if on_setup {
            let Some(dir) = self.desk.dir() else {
                return format!("settings: {}", board::boot::NO_CONFIG_DIR);
            };
            match self.desk.setup().write_board(dir) {
                Ok(board) => {
                    // the volume waits for this board's fast-start mark, not the test
                    // pattern's (0), so the boot that writes the fast-start file is untouched
                    if let Ok(f) = load_board_file(&board) {
                        let mark = FastStart::new(&f, PathBuf::new(), fast_start::Mode::On).mark_ns;
                        self.volume_sync = VolumeSync::new(mark);
                    }
                    self.board_name = board.file_name().map(|n| n.to_string_lossy().into_owned());
                    Some(board)
                }
                Err(e) => return format!("settings: {e}"),
            }
        } else {
            None
        };
        let before = (self.args.no_audio, self.args.audio_lead_ms);
        self.args.use_settings(self.desk.prefs.now());
        let (msg, started) = match self.emu.as_mut() {
            Some(Emu::Thread(_)) => {
                let audio = before != (self.args.no_audio, self.args.audio_lead_ms);
                match self.restart_thread(src.as_ref(), board.clone().or(given), audio) {
                    Ok(m) => (m, true),
                    Err(e) => (format!("settings: {e}"), false),
                }
            }
            // a process this window started, or a listening one (unix only)
            #[cfg(unix)]
            Some(emu) => {
                let src = src.as_ref().filter(|_| given.is_some());
                match emu.respawn(&self.link, &self.shared, src, board.as_deref()) {
                    Ok(m) => (m, true),
                    Err(e) => (e, false),
                }
            }
            None => return String::new(),
        };
        self.dbg.names_asked = false;
        if started {
            if let Some(s) = &src {
                eprintln!("emu-xy-gui: boot source: {}", s.describe());
            }
            self.boot_source = src;
            self.desk.started();
            // its face from now on, also if it does not get far enough to say what it is
            if board.is_some() && self.desk.model() != self.model() {
                self.set_model(self.desk.model());
            }
            if board.is_some() {
                self.args.board = board;
            }
            self.emulator_started();
        }
        msg
    }

    /// A new emulator runs: it takes the window's pacing, whatever its own arguments say, and
    /// the MIDI ports are opened as the settings are now.
    fn emulator_started(&mut self) {
        self.args.use_settings(self.desk.prefs.now());
        self.send(Command::SetThrottled(self.desk.prefs.now().real_time));
        self.open_midi();
    }

    /// Apply for an emulator on a thread of this process (`--single-process`, and always on
    /// Windows): stop the thread, then start a new one on `path` (the Settings tab's board file,
    /// or the `--board` file with `src` as its boot source; `None`: the test pattern), as a
    /// started-again emulator process would. The window keeps its audio device unless `audio`
    /// (the sound or its delay changed); the commands go to the new thread's channel.
    fn restart_thread(
        &mut self,
        src: Option<&BootSource>,
        path: Option<PathBuf>,
        audio: bool,
    ) -> Result<String, String> {
        let boot = src
            .filter(|_| matches!(self.desk.mode, Mode::Board(_)))
            .cloned();
        let file = match &path {
            Some(p) => Some(reload_board_file(
                p,
                boot.as_ref(),
                self.args.usb_midi,
                self.args.usb_audio,
            )?),
            None => None,
        };
        if file.as_ref().is_some_and(|f| f.tx6.is_some()) && frontend::tx6::machine::spent() {
            return Err(
                "with --single-process the TX-6 starts once; start the window again".into(),
            );
        }
        let Some(Emu::Thread(h)) = self.emu.take() else {
            return Err("the emulator is not a thread of this window".into());
        };
        self.send(Command::Quit);
        let t0 = Instant::now();
        while !h.is_finished() && t0.elapsed() < QUIT_WAIT {
            std::thread::sleep(Duration::from_millis(10));
        }
        if !h.is_finished() {
            self.emu = Some(Emu::Thread(h));
            return Err(format!(
                "the emulator did not stop within {} s; start the window again",
                QUIT_WAIT.as_secs()
            ));
        }
        let _ = h.join();
        let (tx, rx) = channel::<Command>();
        self.link.replace(tx);
        self.shared.update(|p| {
            *p = Published::default();
            p.status.message = "restarting the emulator".into();
        });
        self.args.board = path;
        self.args.boot = boot;
        if audio {
            // the old device first: one stream at a time
            self.audio = None;
            self.audio = open_audio(&self.args);
        }
        let sink = audio_sink(self.audio.as_ref());
        let h = spawn_emulation(
            &self.args,
            file.as_ref(),
            None,
            self.t0,
            sink,
            self.shared.clone(),
            rx,
        )?;
        self.emu = Some(Emu::Thread(h));
        for c in break_commands(&self.args) {
            self.send(c);
        }
        Ok("the emulator started again on the new settings".into())
    }

    /// What the Storage tab or a storage menu item asked for (the file dialogs run here).
    fn storage_event(&mut self, ev: StorageEvent) {
        match ev {
            // the unit on the changed storage; the listing again once it runs
            StorageEvent::Restart => {
                self.send(Command::Restart { bootloader: false });
                self.storage.restarted();
            }
            StorageEvent::Look => {}
            StorageEvent::PickFiles => {
                if let Some(v) = dialog::pick_files(
                    rfd::FileDialog::new()
                        .set_title(format!("Add files to {}", self.storage.here_name())),
                ) {
                    self.storage.ask_add(v);
                }
            }
            StorageEvent::PickFolder => {
                if let Some(p) = dialog::pick_folder(
                    rfd::FileDialog::new()
                        .set_title(format!("Add a folder to {}", self.storage.here_name())),
                ) {
                    self.storage.ask_add(vec![p]);
                }
            }
            StorageEvent::PickDestination(items) => {
                if let Some(dest) = dialog::pick_folder(
                    rfd::FileDialog::new().set_title("Save the selected files to this folder"),
                ) {
                    self.send(Command::Storage(StorageCommand::Export { items, dest }));
                }
            }
            StorageEvent::AskReset => self.storage.ask_reset(),
            StorageEvent::Run(c) => self.send(Command::Storage(c)),
        }
        self.storage_asked = None;
    }

    /// While the Storage tab is shown: the listing asked for every 2 s (forced the first time).
    fn storage_poll(&mut self) {
        if !(self.geo.panel && self.tab() == Tab::Storage) {
            self.storage.leave();
            return;
        }
        let due = self
            .storage_asked
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(2));
        if due {
            let force = self.storage_asked.is_none() && !self.storage.listed();
            self.send(Command::Storage(StorageCommand::List { force }));
            self.storage_asked = Some(Instant::now());
        }
    }

    /// Whether the panel's graphs are sliding: the guest runs (not paused, not stopped) and
    /// the newest sample is less than two samples old (`gui::panel::graph_shift` holds there).
    fn graphs_moving(&self) -> bool {
        let st = &self.snap.status;
        !st.paused
            && st.stopped.is_none()
            && self.mon.sampled_s.is_some_and(|t| {
                self.start.elapsed().as_secs_f64() - t < 2.0 / frontend::metrics::HISTORY_HZ
            })
    }

    /// The emulator's latest snapshot: the frame, the status, the meter, the debugger's view and
    /// names (the guest's MIDI out is the waker's, [`spawn_waker`]).
    /// The unit the window shows: its face and its keys.
    fn model(&self) -> Model {
        self.editor.model
    }

    /// The emulator runs another unit than the window showed (a firmware for it was imported, or
    /// the emulator the window attached to runs it): its face, and its key map from its own file.
    /// The volume and the other controls stay where they are.
    fn set_model(&mut self, model: Model) {
        self.editor.set_on(false);
        self.editor.model = model;
        self.dbg.core = 0;
        // not on a tab that this unit does not have
        self.dbg.open &= Tab::Debugger.of(model);
        self.storage_on &= Tab::Storage.of(model);
        self.user_map = keymap::map_path_of(model);
        self.saved_at = saved_at(self.user_map.as_deref());
        let map = key_map(&self.args, self.user_map.as_deref(), model).unwrap_or_else(|e| {
            eprintln!("emu-xy-gui: key map: {e}; using the built-in map");
            KeyMap::default_map(model)
        });
        lock(&self.mapper).map = map;
        if self.args.usb_midi {
            // its virtual ports have its name
            self.open_midi();
        }
        self.refresh();
    }

    fn take_published(&mut self) {
        let shared = self.shared.clone();
        let mut unit = None;
        if let Some(mut p) = Some(shared.lock()).filter(|p| p.seq != self.seen_seq) {
            self.seen_seq = p.seq;
            if !runner::same_arc(&self.last_frame, &p.frame) {
                self.last_frame.clone_from(&p.frame);
                self.picture += 1;
                self.redraw = true;
            }
            self.te_pulses = p.te_pulses;
            if !runner::same_arc(&self.metrics, &p.metrics) {
                self.metrics.clone_from(&p.metrics);
                let now = self.start.elapsed().as_secs_f64();
                let m = p.metrics.clone().unwrap_or_default();
                self.mon.update(now, &m, p.status.speed);
            }
            self.snap.leds = p.leds;
            self.snap.status = p.status.clone();
            self.snap.unit.clone_from(&p.unit);
            if p.status.platform.is_empty() {
                // nothing runs yet: the window's own unit
                self.snap.status.model = self.editor.model;
            }
            if let Some(u) = &p.unit {
                self.unit.take(u, &mut lock(&self.mapper));
            }
            unit = (!p.status.platform.is_empty()).then_some(p.status.model);
            self.snap.audio = p.audio;
            self.meter.add(std::mem::take(&mut p.meter));
            self.snap.debug.clone_from(&p.debug);
            if let Some(v) = &self.snap.debug {
                self.dbg.cores = v.cores.len() as u8;
            }
            if let Some(n) = p.names.take() {
                self.dbg.set_names(n);
            }
            if let Some(l) = p.storage.take() {
                self.storage.set_listing(l);
            }
            self.storage.hear(&p.status.message);
        }
        if let Some(m) = unit.filter(|m| *m != self.model()) {
            self.set_model(m);
        }
        // the TX-6 is a MIDI device of the computer in its socket, and only then
        if self.midi_open.is_none() && self.unit_midi() != self.usb_midi_on {
            self.open_midi();
        }
        // the window's volume to each boot, at the fast start's mark
        if self.volume_sync.update(&self.snap.status) && self.model().on_the_board() {
            self.send(Command::Input(lock(&self.mapper).volume_input()));
        }
        if self.snap.status.video_saved != self.seen_video_saved {
            self.seen_video_saved
                .clone_from(&self.snap.status.video_saved);
            if let Some(m) = &self.seen_video_saved {
                self.last_saved = Some(m.strip_prefix("video: saved ").unwrap_or(m).to_string());
            }
        }
        // a breakpoint or watchpoint the guest stopped at: the debugger shows that core
        let stop = self
            .snap
            .status
            .hit
            .or(self.snap.status.watch_hit.map(|w| (w.core, w.at)));
        if stop != self.last_hit {
            self.last_hit = stop;
            if let Some((c, _)) = self.last_hit {
                self.dbg.core = c;
                self.refresh();
            }
        }
        if self.midi_open.as_ref().is_some_and(|h| h.is_finished()) {
            if let Some(Ok(m)) = self.midi_open.take().map(|h| h.join()) {
                *lock(&self.midi) = Some(m);
            }
            if std::mem::take(&mut self.midi_again) {
                self.open_midi();
            }
        }
        if self.redraw {
            // the face's glass shows the landscape view; the picture under the face the chosen
            // orientation's
            let land = ViewOpts {
                orientation: Orientation::Landscape,
                ..self.opts
            };
            self.screen = match &self.last_frame {
                Some(f) => view::render(f, &land).2,
                None => vec![0; (view::UI_W * view::UI_H) as usize],
            };
            // drawn only when the window shows it, and the glass's when it is the same
            let o = self.opts.orientation;
            let other = o != Orientation::Landscape && self.geo.zoom != ui::DisplayZoom::Off;
            self.enlarged = other.then(|| match &self.last_frame {
                Some(f) => view::render(f, &self.opts),
                None => {
                    let (w, h) = view::screen_size(o);
                    (w, h, vec![0; (w * h) as usize])
                }
            });
            self.redraw = false;
        }
    }

    /// The side panel's sections of the tab it shows (`None`: it is closed).
    fn sections(&mut self, tab: Option<Tab>) {
        if self
            .note
            .as_ref()
            .is_some_and(|(_, at)| at.elapsed() > Duration::from_secs(5))
        {
            self.note = None;
        }
        match tab {
            Some(Tab::Monitors) => self.monitor_sections(),
            Some(Tab::Debugger) => {
                let before = (self.asm_lines / 3).min(debugger::ASM_BEFORE);
                self.debugger = self.dbg.sections_sized(
                    self.snap.debug.as_ref(),
                    &self.snap.status,
                    &self.mon.now.watches,
                    (before, self.asm_lines - before),
                );
            }
            Some(Tab::Keys) => {
                self.keys_sections = self
                    .editor
                    .sections(&lock(&self.mapper).map, &self.saved_at);
            }
            Some(Tab::Storage | Tab::Settings) | None => {}
        }
    }

    /// The Monitors tab's.
    fn monitor_sections(&mut self) {
        let audio_report = self
            .audio
            .as_ref()
            .map(AudioOut::report)
            .or(self.snap.audio);
        let (hint, restart_why) = match self.emu.as_mut() {
            Some(e) => (e.hint(), e.restart_refused()),
            None => (None, None),
        };
        let controls = ui::control_rows(
            self.model(),
            restart_why,
            self.snap.status.video,
            self.editor.on,
            self.last_saved.as_deref(),
        );
        let mut display = match &self.last_frame {
            Some(f) => ui::DisplayInfo {
                seen: true,
                on: f.display_on,
                sleeping: f.sleeping,
                te_pulses: self.te_pulses,
                madctl: f.madctl,
                ..ui::DisplayInfo::default()
            },
            None => ui::DisplayInfo::default(),
        };
        if let Some(l) = &self.display_lay {
            display = display.of(l);
        }
        let midi_ins = lock(&self.midi).as_ref().map_or(0, |m| m.ins.len());
        let ctx = ui::Context {
            status: &self.snap.status,
            audio: audio_report.as_ref(),
            midi_ins,
            note: self.note.as_ref().map(|(n, _)| n.as_str()),
            volume: lock(&self.mapper).knob(face::VOLUME).unwrap_or(0),
            display,
            more: ui::More {
                hint,
                meter: Some(&self.meter),
                controls: Some(&controls),
                ..ui::More::default()
            },
        };
        self.monitors = ui::panel_with(&ctx, &self.mon, self.where_n).sections;
    }

    /// The face's look besides the LEDs and the keys held: the legend while the help or the key
    /// editor is shown (from the live map), the key editor's selection, and the blink's phase
    /// (LEDs that blink are lit half of each 500 ms).
    fn face_look(&self, ctx: &egui::Context) -> (Option<Vec<String>>, Option<usize>, bool) {
        let blinking = self.snap.leds.iter().any(|v| v & BLINK != 0);
        let blink_on = (self.start.elapsed().as_millis() / 250).is_multiple_of(2);
        if blinking {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
        let legend: Option<Vec<String>> = (self.help_on || self.editor.on).then(|| {
            let map = lock(&self.mapper);
            (0..map.map.keys().count)
                .map(|k| map.map.key_labels(k).into_iter().next().unwrap_or_default())
                .collect()
        });
        let selected = self.editor.on.then(|| self.editor.highlight()).flatten();
        (legend, selected, blink_on || !blinking)
    }

    /// Release whatever is held so a recording ends clean, then stop the emulator (or detach).
    fn finish(&mut self) {
        let Some(emu) = self.emu.take() else { return };
        self.updater.cancel();
        self.stop_waker
            .store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(Target::Key(k)) = self.captured {
            self.send(Command::Input(Input::Key {
                index: k,
                down: false,
            }));
        }
        let knob_held = self
            .grab
            .filter(|g| g.mode == GrabMode::Holding)
            .map(|g| g.key)
            .or(self.click_up.map(|(k, _)| k));
        if let Some(k) = knob_held {
            self.send(Command::Input(Input::Key {
                index: k,
                down: false,
            }));
        }
        for name in std::mem::take(&mut self.held) {
            if let Some(i) = lock(&self.mapper).host_key(&name, false) {
                self.send(Command::Input(i));
            }
        }
        eprintln!(
            "emu-xy-gui: quit at guest {:.3} s, {:.1} s after the window opened",
            self.snap.status.guest_ns as f64 / 1e9,
            self.start.elapsed().as_secs_f64()
        );
        // a window attached to a listening emulator leaves it running unless told otherwise
        self.send(if emu.attached() && !self.stop_emulator {
            Command::Detach
        } else {
            Command::Quit
        });
        emu.join(&self.args);
        *lock(&self.midi) = None;
    }
}

/// The waker: a thread that waits for what the emulator publishes. The guest's MIDI goes from
/// here to the computer's ports, whatever the window is doing; and it asks for a repaint when
/// there is a new picture, LED or state to show, so that the window paints then and not
/// otherwise (the panel's values come at ten a second, `Gui::ui`). Ends when `stop` is set.
fn spawn_waker(
    ctx: egui::Context,
    shared: Arc<Shared>,
    midi: Arc<Mutex<Option<Midi>>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    meter_shown: Arc<std::sync::atomic::AtomicBool>,
) {
    // a level the meter's bars show (`ui::LEVEL_FLOOR_DB`)
    let audible = 10f32.powf(ui::LEVEL_FLOOR_DB / 20.0);
    let _ = std::thread::Builder::new()
        .name("emu-xy waker".into())
        .spawn(move || {
            let mut seq = u64::MAX;
            let (mut frame, mut leds, mut status) = (None, [0u16; LEDS], runner::Status::default());
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let Some(mut p) = shared.wait(seq, Duration::from_millis(100)) else {
                    continue;
                };
                seq = p.seq;
                let mut wake = !runner::same_arc(&frame, &p.frame) || leds != p.leds;
                if wake {
                    frame.clone_from(&p.frame);
                    leds = p.leds;
                }
                if !status.same_state(&p.status) {
                    status = p.status.clone();
                    wake = true;
                }
                // nothing else wakes the window of an emulator that stopped
                wake |= p.status.stopped.is_some();
                // sound for a meter on screen (the window then paints every frame while the
                // meter moves, `Gui::ui`)
                wake |= meter_shown.load(std::sync::atomic::Ordering::Relaxed)
                    && p.meter.peak[0].max(p.meter.peak[1]) > audible;
                let usb = std::mem::take(&mut p.usb_midi_out);
                let din = std::mem::take(&mut p.midi_out);
                drop(p);
                if !(usb.is_empty() && din.is_empty()) {
                    if let Some(m) = lock(&midi).as_mut() {
                        m.play(usb, din);
                    }
                }
                if wake {
                    // (a request for no delay at all is two repaints to egui)
                    ctx.request_repaint_after(Duration::from_millis(1));
                }
            }
        });
}

/// How often the Monitors tab's graphs move.
const GRAPH_STEP: Duration = Duration::from_millis(33);

/// A wheel event's movement in the map's wheel units (one encoder step a unit): a line is one
/// (a mouse wheel's notch), a trackpad's 20 points one, a page ten.
fn wheel_units(unit: egui::MouseWheelUnit, dy: f32) -> f32 {
    match unit {
        egui::MouseWheelUnit::Line => dy,
        egui::MouseWheelUnit::Point => dy / 20.0,
        egui::MouseWheelUnit::Page => dy * 10.0,
    }
}

/// `--break`'s breakpoints as debugger commands.
fn break_commands(args: &Args) -> Vec<Command> {
    args.breaks
        .iter()
        .map(|&(core, addr)| Command::Debug(DebugCommand::Break { core, addr }))
        .collect()
}

/// What the panel and the emulation thread are run with.
fn run_config(args: &Args) -> RunConfig {
    RunConfig {
        throttled: !args.unthrottled,
        audio_lead: Duration::from_millis(args.audio_lead_ms),
        rewind: args.rewind,
        ..RunConfig::default()
    }
}

/// The audio device, unless --no-audio (a device that does not open is reported and skipped).
fn open_audio(args: &Args) -> Option<AudioOut> {
    if args.no_audio {
        return None;
    }
    // room for twice the cushion, so it never fills the ring
    let ring_ms = 250.max(2 * args.audio_lead_ms + 100);
    match AudioOut::open(u32::try_from(ring_ms).unwrap_or(u32::MAX)) {
        Ok(a) => {
            eprintln!(
                "emu-xy-gui: audio {} {} Hz {} ch {}",
                a.device, a.rate, a.channels, a.format
            );
            Some(a)
        }
        Err(e) => {
            eprintln!("emu-xy-gui: no audio: {e}");
            None
        }
    }
}

/// What the emulation thread feeds the audio device through.
fn audio_sink(audio: Option<&AudioOut>) -> Option<AudioSink> {
    audio.map(|a| AudioSink {
        ring: a.ring.clone(),
        rate: a.rate,
    })
}

/// The emulator in this process: the board (or the fake) built and stepped on the emulation
/// thread (`frontend::runner`), fed by `rx` and publishing to `shared`.
fn spawn_emulation(
    args: &Args,
    board: Option<&BoardFile>,
    scenario: Option<Vec<Event>>,
    t0: Instant,
    sink: Option<AudioSink>,
    shared: Arc<Shared>,
    rx: Receiver<Command>,
) -> Result<JoinHandle<()>, String> {
    // Fast start: the snapshot goes beside the code cache (derived from the images, so never in
    // the repository); without a cache directory there is nowhere to put it.
    let fast = match &board {
        Some(f) if !f.model.on_the_board() => None,
        Some(_) if args.no_fast_start => None,
        Some(_) if scenario.is_some() => {
            eprintln!("emu-xy-gui: fast start: off (--scenario boots from power-on)");
            None
        }
        Some(f) => match f.cpu.code_cache_dir() {
            Some(dir) => {
                let mode = if args.boot_from_reset {
                    fast_start::Mode::BootFromReset
                } else {
                    fast_start::Mode::On
                };
                Some(FastStart::new(f, dir, mode))
            }
            None => {
                eprintln!(
                    "emu-xy-gui: fast start: off (no code cache directory: [cpu] code_cache or \
                     EMU_XY_CODE_CACHE; tools/run-gui.sh sets one)"
                );
                None
            }
        },
        None => None,
    };
    let cfg = run_config(args);
    // --gdb: bound here, so a port in use fails before the emulation thread starts
    let gdb = match args.gdb {
        Some(port) => {
            let l = frontend::gdb_server::GdbListener::bind(port)
                .map_err(|e| format!("--gdb 127.0.0.1:{port}: {e}"))?;
            let at = l
                .local_addr()
                .map_or_else(|_| format!("127.0.0.1:{port}"), |a| a.to_string());
            eprintln!("emu-xy-gui: GDB server at {at} (in GDB: `target remote {at}`)");
            Some(l)
        }
        None => None,
    };
    match board {
        Some(file) if file.model == Model::Tx6 => {
            let folder = frontend::storage::storage_dir()
                .zip(args.board.as_ref())
                .map(|(d, b)| frontend::tx6::kept::folder(&d, b));
            let (file, keep) = (file.clone(), !args.no_save_storage);
            runner::spawn_with(
                move |_| {
                    let u = frontend::tx6::machine::open(&file, folder.as_deref())
                        .map_err(PlatformError::Failed)?;
                    let folder = folder.as_deref().filter(|_| keep);
                    Ok(Tx6Platform::new(u, "TX-6", folder))
                },
                cfg,
                sink,
                shared,
                rx,
                gdb,
            )
        }
        None if args.fake_model == Model::Tx6 => runner::spawn_with(
            move |_| {
                let u = Box::new(frontend::tx6::unit::FakeUnit::new());
                Ok(Tx6Platform::new(u, "fake TX-6", None))
            },
            cfg,
            sink,
            shared,
            rx,
            gdb,
        ),
        // Only the path crosses to the emulation thread; the board is built there (it is !Send).
        Some(file) => {
            let first = file.clone();
            let path = args.board.clone().unwrap_or_default();
            let (usb_midi, usb_audio) = (args.usb_midi, args.usb_audio);
            let boot = args.boot.clone();
            let history = args.history;
            let precompile = args.precompile;
            // a scripted run (a scenario, a recording from the start) leaves the storage as
            // it is; a recording started in the window does not change what is kept
            let keep = !args.no_save_storage && args.scenario.is_none() && args.record.is_none();
            // set at once by a Quit (the window closed) or a closed channel, even while the
            // pass below runs (`RunConfig::quit`)
            let quit = cfg.quit.clone();
            let status = shared.clone();
            runner::spawn_with(
                move |start| {
                    let (file, fast, events) = match start {
                        Start::First => (first.clone(), fast.clone(), scenario.clone()),
                        // the board file and its images as they are now: a reload boots from
                        // reset and fast start (when on) writes its file anew at the mark,
                        // keyed on the new images' hashes; a restart starts as the first
                        // start does (restoring that file when there is one for these
                        // images); a restart into the bootloader boots from power-on with the
                        // hold condition and no fast start
                        Start::Reload | Start::Restart | Start::Bootloader => {
                            // what the old cores compiled is on disk for the new ones
                            let _ = cpu_bf::translate::codecache::save_all();
                            let f = reload_board_file(&path, boot.as_ref(), usb_midi, usb_audio)
                                .map_err(PlatformError::Failed)?;
                            let mode = match start {
                                Start::Restart => fast_start::Mode::On,
                                _ => fast_start::Mode::BootFromReset,
                            };
                            let fs = fast.as_ref().filter(|_| start != Start::Bootloader);
                            let fs = fs.and_then(|_| {
                                let dir = f.cpu.code_cache_dir()?;
                                Some(FastStart::new(&f, dir, mode))
                            });
                            let ev = match start {
                                Start::Bootloader => Some(vec![Event {
                                    at_ns: 0,
                                    input: Input::KeyStatus(runner::BOOTLOADER_KEY_STATUS),
                                }]),
                                _ => scenario.clone(),
                            };
                            (f, fs, ev)
                        }
                    };
                    // the storage browser's file: the unit's storage as files were added to it
                    // (`frontend::storage`); none until something is added
                    let mut file = file;
                    let store_dir = frontend::storage::storage_dir();
                    // a board that names its storage keeps it: only the Storage tab writes it
                    let own = file.os.as_ref().is_some_and(|o| o.user_area.is_some());
                    let stored = frontend::storage::apply(&mut file, &path, store_dir.as_deref());
                    if let Some(p) = &stored {
                        // this start boots the board itself: a process at it stops
                        let _ = std::fs::remove_file(frontend::saves::preparing(p));
                    }
                    if let Some(p) = stored.as_ref().filter(|p| p.is_file()) {
                        eprintln!(
                            "emu-xy-gui: storage: the unit's storage from {}",
                            p.display()
                        );
                    }
                    // --precompile: before the first board is built, so its cores find the cache
                    let failed = (precompile
                        && start == Start::First
                        && matches!(file.cpu.tier, Tier::Translator | Tier::Timed))
                    .then(|| precompile_if_missing(&path, boot.clone(), &status, &quit))
                    .flatten();
                    // the window closed during the pass: no board to build, the thread ends
                    if start == Start::First && quit.load(std::sync::atomic::Ordering::Relaxed) {
                        return Err(PlatformError::Failed("quit while starting".into()));
                    }
                    let mut p = OsPlatform::start_with(&file, fast.as_ref(), &mut |s| {
                        show_phase(&status, Some(s));
                    });
                    if let (Ok(pl), Some(line)) = (&mut p, failed) {
                        pl.note(line);
                    }
                    if let (Ok(pl), Some(n)) = (&mut p, history) {
                        pl.set_history(n);
                    }
                    if let Ok(pl) = &mut p {
                        pl.set_storage(stored.clone(), &path);
                        if !own {
                            pl.keep_storage(keep);
                        }
                    }
                    if let (Ok(pl), Some(events)) = (&mut p, events) {
                        let n = pl.apply_scenario(events)?;
                        if start == Start::Bootloader {
                            eprintln!("emu-xy-gui: restart into the bootloader: key status held");
                        } else {
                            eprintln!("emu-xy-gui: --scenario: {n} events from power-on");
                        }
                    }
                    if p.is_ok() && start == Start::First {
                        eprintln!(
                            "emu-xy-gui: platform ready at {} ms",
                            t0.elapsed().as_millis()
                        );
                    }
                    p
                },
                cfg,
                sink,
                shared,
                rx,
                gdb,
            )
        }
        None => {
            let fake_speed = args.fake_speed;
            runner::spawn_with(
                move |_| {
                    let p = FakePlatform::new();
                    Ok(match fake_speed {
                        Some(r) => p.with_speed(r),
                        None => p,
                    })
                },
                cfg,
                sink,
                shared,
                rx,
                gdb,
            )
        }
    }
    .map_err(|e| format!("emulation thread: {e}"))
}

/// The board file at `path` read again for a reload, with the boot source of `--flash` or
/// `--bootloader` and what `--usb-midi` and `--usb-audio` add to it.
fn reload_board_file(
    path: &Path,
    boot: Option<&board::boot::BootSource>,
    usb_midi: bool,
    usb_audio: bool,
) -> Result<BoardFile, String> {
    let mut f = load_board_file(path)?;
    if let Some(b) = boot {
        boot_from(&mut f, b);
    }
    if usb_midi {
        frontend::os::with_usb_host(&mut f);
    }
    if usb_audio {
        frontend::os::with_usb_audio(&mut f);
    }
    Ok(f)
}

/// `b` in place of the board file's own boot source. The TX-6 takes a flash dump; it has no other
/// bootloader than its firmware's.
fn boot_from(f: &mut BoardFile, b: &BootSource) {
    match (&mut f.tx6, b) {
        (Some(t), BootSource::Flash(p)) => t.flash = Some(p.clone()),
        (Some(_), _) => {}
        (None, b) => f.set_boot(b.clone()),
    }
}

/// The start-up phase in the published status, for the window's start-up card (host-side only).
fn show_phase(shared: &Shared, s: Option<Startup>) {
    shared.update(|p| p.status.startup = s);
}

/// `--precompile` (`docs/frontend.md`, "Start-up status"): `emu-xy precompile BOARD
/// --if-missing --prune` on the emulation thread, its progress on the start-up card. Returns
/// the line for the status bar when it failed (the window then compiles as it runs, as before).
/// `quit` set (the window closed) stops the pass within a fraction of a second, writing no cache
/// file for a core it had not finished (`cli::precompile::PrecompileArgs::cancel`).
fn precompile_if_missing(
    board: &Path,
    boot: Option<board::boot::BootSource>,
    shared: &Shared,
    quit: &Arc<std::sync::atomic::AtomicBool>,
) -> Option<String> {
    use cli::precompile::{execute_with, PrecompileArgs, Progress};
    const PHASE: &str = "Translating the firmware ahead of time";
    let a = PrecompileArgs {
        board: board.to_path_buf(),
        boot,
        if_missing: true,
        prune: true,
        cancel: Some(quit.clone()),
        ..PrecompileArgs::default()
    };
    let mut tell = |p: Progress| {
        let s = match p {
            Progress::Run { guest_ns, mark_ns } => Startup::new(
                PHASE,
                format!(
                    "step 1 of 3: running the firmware from reset to {:.1} s guest time, where \
                     both cores' code is loaded ({:.1} s)",
                    mark_ns as f64 / 1e9,
                    guest_ns as f64 / 1e9
                ),
            )
            .at(guest_ns as f64 / mark_ns.max(1) as f64),
            Progress::Translate { core, role, report } => Startup::new(
                PHASE,
                format!(
                    "step {} of 3: the {role} core's code, {} blocks found, {} compiled; a new \
                     build does this once",
                    core + 2,
                    report.blocks,
                    report.cached + report.added
                ),
            ),
        };
        show_phase(shared, Some(s));
    };
    match execute_with(&a, Some(&mut tell)) {
        Ok(Some(line)) => {
            eprint!("emu-xy-gui: {line}");
            None
        }
        Ok(None) => None,
        Err(e) if e == cli::precompile::CANCELLED => {
            eprintln!("emu-xy-gui: {e} (quit during pre-translation)");
            None
        }
        Err(e) => {
            let line = format!("precompile failed: {e}; the window compiles as it runs");
            eprintln!("emu-xy-gui: {line}");
            Some(line)
        }
    }
}

/// After the emulator ended: when it saved something, the storage it leaves has no fast-start
/// snapshot, and the next start would boot from reset. A process of its own, which nobody waits
/// for, boots the board on it now and writes that snapshot ([`prepare_start`]).
fn prepare_next_start(args: &Args) {
    let on_board = |b: &&PathBuf| load_board_file(b).is_ok_and(|f| f.model.on_the_board());
    let Some(board) = args
        .board
        .as_ref()
        .filter(|_| !args.no_fast_start)
        .filter(on_board)
    else {
        return;
    };
    let dir = frontend::storage::storage_dir();
    let mark = dir.map(|d| frontend::saves::preparing(&frontend::storage::storage_file(&d, board)));
    let (Some(mark), true) = (mark, frontend::saves::next_start_is_slow()) else {
        return;
    };
    let run = || -> std::io::Result<()> {
        let mut c = std::process::Command::new(std::env::current_exe()?);
        c.arg("--prepare-start").arg("--board").arg(board);
        c.args(args.boot.iter().flat_map(|b| b.to_options()));
        c.args(args.usb_midi.then_some("--usb-midi"));
        c.args(args.usb_audio.then_some("--usb-audio"));
        let null = std::process::Stdio::null;
        c.stdin(null()).stdout(null()).stderr(null());
        #[cfg(unix)]
        {
            // not the terminal's to interrupt with this one
            use std::os::unix::process::CommandExt;
            c.process_group(0);
        }
        std::fs::write(&mark, "")?;
        c.spawn().map(|_| ())
    };
    if let Err(e) = run() {
        let _ = std::fs::remove_file(&mark);
        eprintln!("emu-xy-gui: fast start: not prepared for the next start: {e}");
    }
}

/// `--prepare-start` (`docs/frontend.md` "Fast start"): boot the board from reset on its
/// storage as it is, write its fast-start snapshot at the mark as a window's first start does,
/// and end. It ends early when a window starts on the board (which takes the note
/// `frontend::saves::preparing` away) or after two minutes.
fn prepare_start(file: &BoardFile, path: &Path) -> Result<(), String> {
    use frontend::platform::Platform as _;
    let mut file = file.clone();
    let dir = frontend::storage::storage_dir();
    let stored = frontend::storage::apply(&mut file, path, dir.as_deref())
        .ok_or("--prepare-start: the board keeps no storage file")?;
    let note = frontend::saves::preparing(&stored);
    let cache = file.cpu.code_cache_dir().ok_or("no code cache directory")?;
    let fast = FastStart::new(&file, cache, fast_start::Mode::On);
    let t0 = Instant::now();
    let mut p = OsPlatform::start(&file, Some(&fast)).map_err(|e| e.to_string())?;
    let mut sound = Vec::new();
    while p.guest_ns() < fast.mark_ns && note.exists() && t0.elapsed().as_secs() < 120 {
        p.step(1_000_000).map_err(|e| e.to_string())?;
        sound.clear();
        p.pull_audio(&mut sound);
    }
    let _ = std::fs::remove_file(note);
    Ok(())
}

/// `--watch-images`: the watcher thread (`frontend::reload`), sending to the emulation thread.
fn start_watcher(args: &Args, send: impl Fn(Command) -> bool + Send + 'static) {
    if let (true, Some(board)) = (args.watch_images, &args.board) {
        if let Err(e) = frontend::reload::spawn_watcher(board.clone(), args.boot.clone(), send) {
            eprintln!("emu-xy-gui: --watch-images: {e}");
        }
    }
}

/// The emulator process (`--engine SOCKET`, started by the window): the emulation thread and
/// the audio device here, the window's commands and this side's snapshots over the socket
/// (`frontend::remote`). Ends when the emulation thread does (the window quit or went away).
#[cfg(unix)]
fn run_engine(
    args: &Args,
    board: Option<&BoardFile>,
    scenario: Option<Vec<Event>>,
    t0: Instant,
    socket: &Path,
) -> Result<(), String> {
    let stream = std::os::unix::net::UnixStream::connect(socket)
        .map_err(|e| format!("{}: {e}", socket.display()))?;
    let Headless {
        audio,
        shared,
        tx,
        emu,
    } = headless_emulator(args, board, scenario, t0)?;
    let report = || audio.as_ref().map(AudioOut::report);
    frontend::remote::engine_side(stream, shared, tx, &emu, report)
        .map_err(|e| format!("emulator process: {e}"))?;
    let _ = emu.join();
    prepare_next_start(args);
    Ok(())
}

/// The emulator side of a window in another process ([`run_engine`], [`run_listen`]): the audio
/// device, the published state, the command channel (`--break`'s breakpoints queued first, so
/// they are armed before the first slice), the emulation thread and `--watch-images`' watcher.
#[cfg(unix)]
fn headless_emulator(
    args: &Args,
    board: Option<&BoardFile>,
    scenario: Option<Vec<Event>>,
    t0: Instant,
) -> Result<Headless, String> {
    let audio = open_audio(args);
    let sink = audio_sink(audio.as_ref());
    let shared = Arc::new(Shared::default());
    let (tx, rx) = channel::<Command>();
    for c in break_commands(args) {
        let _ = tx.send(c);
    }
    let emu = spawn_emulation(args, board, scenario, t0, sink, shared.clone(), rx)?;
    start_watcher(args, {
        let t = tx.clone();
        move |c| t.send(c).is_ok()
    });
    Ok(Headless {
        audio,
        shared,
        tx,
        emu,
    })
}

/// What [`headless_emulator`] started.
#[cfg(unix)]
struct Headless {
    audio: Option<AudioOut>,
    shared: Arc<Shared>,
    tx: Sender<Command>,
    emu: JoinHandle<()>,
}

/// A listening emulator (`--listen SOCKET`): the emulation thread and the audio device here,
/// windows (`--attach SOCKET`) one at a time over the socket (`frontend::remote::serve_windows`).
/// It runs from the start, a window or not, and ends when a window stops it (Ctrl+Shift+Q) or
/// the process is ended (Ctrl+C, which saves the code cache).
#[cfg(unix)]
fn run_listen(
    args: &Args,
    board: Option<&BoardFile>,
    scenario: Option<Vec<Event>>,
    t0: Instant,
    socket: &Path,
) -> Result<(), String> {
    let listener = frontend::remote::listen(socket)
        .map_err(|e| format!("--listen {}: {e}", socket.display()))?;
    eprintln!(
        "emu-xy-gui: listening at {} (`emu-xy-gui --attach {}` opens a window)",
        socket.display(),
        socket.display()
    );
    let Headless {
        audio,
        shared,
        tx,
        emu,
    } = headless_emulator(args, board, scenario, t0)?;
    let report = || audio.as_ref().map(AudioOut::report);
    let r = frontend::remote::serve_windows(listener, socket, shared, tx, &emu, report);
    let _ = emu.join();
    prepare_next_start(args);
    let _ = std::fs::remove_file(socket);
    r.map_err(|e| format!("--listen: {e}"))
}

/// How long a quitting window waits for its emulator (`frontend::remote::QUIT_WAIT` for a
/// process).
const QUIT_WAIT: Duration = Duration::from_secs(30);

/// Where the emulator runs.
enum Emu {
    /// The emulation thread of this process.
    Thread(JoinHandle<()>),
    /// The emulator process this window started.
    #[cfg(unix)]
    Process(frontend::remote::Spawned),
    /// A listening emulator (`--attach`).
    #[cfg(unix)]
    Attached(frontend::remote::Attached),
}

impl Emu {
    /// Whether the emulator has ended (for an attached window: its connection).
    fn ended(&mut self) -> bool {
        match self {
            Emu::Thread(h) => h.is_finished(),
            #[cfg(unix)]
            Emu::Process(p) => p.ended(),
            #[cfg(unix)]
            Emu::Attached(a) => a.ended(),
        }
    }

    /// Start the emulator process again, now, with `src` in place of its boot source and
    /// `board` in place of its board file if given (the Settings tab's Restart now); the outcome
    /// for the panel's message. (An emulator thread of this process is started again by
    /// `Gui::restart_thread`.)
    #[cfg(unix)]
    fn respawn(
        &mut self,
        link: &CommandLink,
        shared: &Arc<Shared>,
        src: Option<&BootSource>,
        board: Option<&Path>,
    ) -> Result<String, String> {
        match self {
            Emu::Process(p) => {
                if let Some(s) = src {
                    p.set_boot(&s.to_options());
                }
                if let Some(b) = board {
                    p.set_board(b);
                }
                // it ends as at the window's quit, so that it saves what it saves then; one
                // that does not is killed by the restart
                link.send(Command::Quit);
                let t0 = Instant::now();
                while !p.ended() && t0.elapsed() < QUIT_WAIT {
                    std::thread::sleep(Duration::from_millis(5));
                }
                p.restart(link, shared)
                    .map(|()| format!("emulator process {} started", p.id()))
                    .map_err(|e| format!("restart: {e}"))
            }
            Emu::Thread(_) => Err("the emulator runs in this process".into()),
            Emu::Attached(_) => {
                Err("the emulator is the --listen one's: start it again there".into())
            }
        }
    }

    /// Whether the emulator is a process this window started (with the window's arguments).
    fn spawned(&self) -> bool {
        #[cfg(unix)]
        if let Emu::Process(_) = self {
            return true;
        }
        false
    }

    /// Whether the window is attached to a listening emulator.
    fn attached(&self) -> bool {
        #[cfg(unix)]
        if let Emu::Attached(_) = self {
            return true;
        }
        false
    }

    /// Why the panel's Restart buttons are greyed: an emulator thread of this process that
    /// ended cannot be started again (the window must be). `None`: they work (a running
    /// emulator boots again; a process that ended is started again, or attached again).
    fn restart_refused(&mut self) -> Option<&'static str> {
        match self {
            Emu::Thread(h) if h.is_finished() => Some(if cfg!(unix) {
                "restart: the emulator thread ended (--single-process); start the window again"
            } else {
                "restart: the emulator thread ended; start the window again"
            }),
            _ => None,
        }
    }

    /// The panel's hint once the emulator has ended: what Ctrl+Shift+R does.
    fn hint(&mut self) -> Option<&'static str> {
        if !self.ended() {
            return None;
        }
        match self {
            Emu::Thread(_) => None,
            #[cfg(unix)]
            Emu::Process(_) => Some("Ctrl+Shift+R starts the emulator again"),
            #[cfg(unix)]
            Emu::Attached(_) => Some("Ctrl+Shift+R attaches again"),
        }
    }

    /// Ctrl+Shift+R once the emulator has ended: start the emulator process again, or attach
    /// again; the outcome for the panel's message.
    fn restart(&mut self, link: &CommandLink, shared: &Arc<Shared>) -> String {
        #[cfg(not(unix))]
        let _ = (link, shared);
        if !self.ended() {
            return "restart: the emulator is running".into();
        }
        match self {
            Emu::Thread(_) => "restart: only with the emulator in its own process".into(),
            #[cfg(unix)]
            Emu::Process(p) => match p.restart(link, shared) {
                Ok(()) => format!("emulator process {} started again", p.id()),
                Err(e) => format!("restart: {e}"),
            },
            #[cfg(unix)]
            Emu::Attached(a) => match a.restart(link, shared) {
                Ok(()) => "attached again".into(),
                Err(e) => format!("attach: {e}"),
            },
        }
    }

    /// Wait for it to end (after `Command::Quit`, or `Command::Detach` when attached).
    fn join(self, args: &Args) {
        #[cfg(not(unix))]
        let _ = args;
        match self {
            // a thread blocked in the system (an image's open waiting on an access prompt)
            // never reads the Quit: past the wait it is left, and ends with the process
            Emu::Thread(h) => {
                let t0 = Instant::now();
                while !h.is_finished() && t0.elapsed() < QUIT_WAIT {
                    std::thread::sleep(Duration::from_millis(20));
                }
                if h.is_finished() {
                    let _ = h.join();
                    prepare_next_start(args);
                } else {
                    eprintln!(
                        "emu-xy-gui: the emulation thread did not end within {} s of the quit; \
                         leaving it",
                        QUIT_WAIT.as_secs()
                    );
                }
            }
            #[cfg(unix)]
            Emu::Process(p) => p.join(),
            #[cfg(unix)]
            Emu::Attached(a) => a.join(),
        }
    }
}

/// The MIDI the settings and the command line ask for.
struct MidiWant {
    /// The unit, whose name the virtual ports have.
    model: Model,
    midi_in: MidiIn,
    midi_out: Option<String>,
    usb_midi: bool,
}

impl MidiWant {
    fn new(args: &Args, s: &Settings, model: Model) -> MidiWant {
        MidiWant {
            model,
            midi_in: s.midi_in.clone(),
            midi_out: args.midi_out.clone(),
            // the test pattern has no USB
            usb_midi: args.usb_midi && args.board.is_some(),
        }
    }
}

/// The open MIDI connections (dropping them closes them).
#[derive(Default)]
struct Midi {
    ins: Vec<(String, midir::MidiInputConnection<()>)>,
    out: Option<midir::MidiOutputConnection>,
    usb: Option<midi_io::UsbPorts>,
}

impl Midi {
    /// What the guest played, to the computer's ports.
    fn play(&mut self, usb: Vec<Vec<u8>>, din: Vec<Vec<u8>>) {
        if let Some(u) = self.usb.as_mut() {
            for m in usb {
                let _ = u.output.send(&m);
            }
        }
        if let Some(c) = self.out.as_mut() {
            for m in din {
                let _ = c.send(&m);
            }
        }
    }
}

/// What the computer's MIDI inputs play: each message goes to the emulator from the thread it
/// arrives on, whatever the window is doing (it draws nothing while it is covered).
#[derive(Clone)]
struct MidiKeys {
    mapper: Arc<Mutex<Mapper>>,
    link: CommandLink,
    shown: Sender<Input>,
    /// The window once there is one, to show the key on the face.
    window: Arc<OnceLock<egui::Context>>,
}

impl MidiKeys {
    fn message(&self, m: &[u8]) {
        // the map is held until it is sent: two ports' turns of one knob go in their order
        let mut map = lock(&self.mapper);
        let Some(i) = map.midi(m) else {
            return;
        };
        self.link.send(Command::Input(i.clone()));
        drop(map);
        let _ = self.shown.send(i);
        if let Some(c) = self.window.get() {
            c.request_repaint();
        }
    }
}

/// What the window shares with the MIDI threads (the map with its knobs' places, the open
/// ports), held for one call at a time.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// [`open_midi`] on a thread of its own.
fn spawn_midi(
    want: MidiWant,
    have: Midi,
    keys: MidiKeys,
    tx: CommandLink,
) -> Result<JoinHandle<Midi>, String> {
    std::thread::Builder::new()
        .name("emu-xy midi".into())
        .spawn(move || open_midi(&want, have, &keys, tx))
        .map_err(|e| format!("MIDI thread: {e}"))
}

/// Open the MIDI inputs (each message to `keys`), the output and, with `usb_midi`, the
/// guest's USB MIDI function as virtual ports: what apps send to the destination goes to the
/// guest's bulk OUT endpoint (through `tx`); what the guest sends comes out of the source.
/// `have`: what is open now; its inputs are closed, its output and USB ports kept if wanted.
fn open_midi(want: &MidiWant, have: Midi, keys: &MidiKeys, tx: CommandLink) -> Midi {
    let Midi { ins, out, usb } = have;
    drop(ins);
    let filter = match &want.midi_in {
        MidiIn::Named(n) => Some(n.as_str()),
        _ => None,
    };
    let off = want.midi_in == MidiIn::Off;
    let ins = if off {
        Vec::new()
    } else {
        let keys = keys.clone();
        midi_io::open_inputs(filter, move |m| keys.message(m)).unwrap_or_else(|e| {
            eprintln!("emu-xy-gui: MIDI in: {e}");
            Vec::new()
        })
    };
    for (n, _) in &ins {
        eprintln!("emu-xy-gui: MIDI in {n}");
    }
    let out = match (&want.midi_out, out) {
        (Some(_), Some(c)) if !off => Some(c),
        (Some(f), _) if !off => match midi_io::open_output(f) {
            Ok(Some((n, c))) => {
                eprintln!("emu-xy-gui: MIDI out {n}");
                Some(c)
            }
            Ok(None) => {
                eprintln!("emu-xy-gui: no MIDI out port matches {f}");
                None
            }
            Err(e) => {
                eprintln!("emu-xy-gui: {e}");
                None
            }
        },
        _ => None,
    };
    let port = midi_io::usb_port(want.model);
    let usb = match usb.filter(|u| want.usb_midi && u.port == port) {
        None if want.usb_midi => match midi_io::open_usb_ports(&port, move |m| {
            tx.send(Command::UsbMidi(m.to_vec()));
        }) {
            Ok(p) => {
                eprintln!("emu-xy-gui: USB MIDI as {port}");
                Some(p)
            }
            Err(e) => {
                eprintln!("emu-xy-gui: {e}");
                None
            }
        },
        kept => kept,
    };
    Midi { ins, out, usb }
}

/// What the window has sent that the face shows: keys held.
#[derive(Clone, Copy)]
struct FaceInput {
    pressed: [bool; LEDS],
}

impl Default for FaceInput {
    fn default() -> Self {
        FaceInput {
            pressed: [false; LEDS],
        }
    }
}

impl FaceInput {
    fn note(&mut self, i: &Input) {
        if let Input::Key { index, down } = *i {
            if let Some(p) = self.pressed.get_mut(usize::from(index)) {
                *p = down;
            }
        }
    }
}

/// A saved file's message for the panel (and the last saved path).
fn saved(last: &mut Option<String>, r: std::io::Result<PathBuf>) -> String {
    match r {
        Ok(p) => {
            let p = p.display().to_string();
            *last = Some(p.clone());
            format!("saved {p}")
        }
        Err(e) => format!("screenshot: {e}"),
    }
}

/// The view's switches of the settings `s`.
fn view_opts(s: &Settings) -> ViewOpts {
    ViewOpts {
        orientation: s.orientation,
        swap_rb: s.swap_rb,
        invert: s.invert,
    }
}

/// The downloaded waffle-boot's version, if there is one.
fn waffle_boot_version() -> Option<String> {
    board::boot::installed().map(|i| i.version().to_string())
}

/// `ok`, or why the Settings tab could not save.
fn said(r: Result<(), String>, ok: &str) -> String {
    r.map_or_else(|e| e, |()| ok.to_string())
}

/// `model`'s key map: `--config`'s, else the key editor's file `user_map` (if it reads), else the
/// built-in table.
fn key_map(args: &Args, user_map: Option<&Path>, model: Model) -> Result<KeyMap, String> {
    if let Some(p) = &args.config {
        let text = std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))?;
        return KeyMap::parse(&text, model).map_err(|e| format!("{}: {e}", p.display()));
    }
    Ok(match user_map.map(|p| keymap::load_map(p, model)) {
        Some(Ok(Some(m))) => {
            if let (false, Some(p)) = (args.dump_config, user_map) {
                eprintln!("emu-xy-gui: key map {}", p.display());
            }
            m
        }
        Some(Err(e)) => {
            eprintln!("emu-xy-gui: key map: {e}; using the built-in map");
            KeyMap::default_map(model)
        }
        _ => KeyMap::default_map(model),
    })
}

/// Where the key editor saves, for its panel.
fn saved_at(user_map: Option<&Path>) -> String {
    user_map.map_or_else(
        || "nowhere (no home directory)".to_string(),
        |p| p.display().to_string(),
    )
}

/// Save the key map to the key editor's file (`keymap::map_path_of`); the panel's message.
fn save_user_map(path: Option<&Path>, map: &KeyMap) -> String {
    match path {
        Some(p) => match keymap::save_map(p, map) {
            Ok(()) => format!("keys: saved {}", p.display()),
            Err(e) => format!("keys: not saved: {}: {e}", p.display()),
        },
        None => "keys: not saved (no home directory)".into(),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GrabMode {
    /// Pressed on a knob, not yet a drag or a hold.
    Pending,
    /// Dragging: turns only.
    Turning,
    /// Held still: the encoder's key is down.
    Holding,
}

/// The mouse holding a knob.
#[derive(Clone, Copy)]
struct KnobGrab {
    n: u8,
    /// Its click's key.
    key: u8,
    x0: f32,
    y0: f32,
    t0: Instant,
    sent: i32,
    mode: GrabMode,
}
