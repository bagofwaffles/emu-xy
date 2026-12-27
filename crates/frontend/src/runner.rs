//! The emulation thread: steps a [`Platform`] in guest-time slices, applies commands from the
//! window between slices (an input's timestamp is the slice boundary it is applied at), paces
//! to real time where the machine is fast enough, feeds the audio ring, and publishes a
//! snapshot (frame, LEDs, status) for the window at about 60 Hz ([`Shared`]).
//!
//! Pacing ([`crate::pacing::Cushion`]): while audio flows the thread keeps `audio_lead` of audio
//! queued in the ring and sleeps only when the fill is at or above it; otherwise (no device, no
//! guest audio yet, `audio_lead` 0) it keeps guest time from leading wall time, as before.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::debug::{DebugCommand, DebugView, ViewRequest, WatchPoint, WatchStop, STEP_MAX};
use crate::gdb_server::GdbListener;
use crate::pacing::{lead_frames, CatchUp, Cushion, RingView, SpeedMeter};
use crate::platform::{Frame, Input, Platform, PlatformError, Power, LEDS};
use crate::resample::Resampler;
use crate::ring::Ring;

/// What the window asks of the emulation thread.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// Apply an input at the next slice boundary.
    Input(Input),
    /// Send a MIDI message to the guest over USB at the next slice boundary.
    UsbMidi(Vec<u8>),
    /// Pause or resume.
    SetPaused(bool),
    /// Flip pause.
    TogglePause,
    /// Pace to real time (true) or run as fast as possible.
    SetThrottled(bool),
    /// Save a snapshot.
    SaveSnapshot(PathBuf),
    /// Load a snapshot.
    LoadSnapshot(PathBuf),
    /// Start recording inputs.
    StartRecording(PathBuf),
    /// Stop recording.
    StopRecording,
    /// Replay a recording.
    StartReplay(PathBuf),
    /// Stop the thread.
    Quit,
    /// A window attached to a listening emulator (`emu-xy-gui --listen`) goes away and leaves the
    /// emulator running ([`crate::remote`]); the emulation thread ignores it.
    Detach,
    /// A debugger command ([`crate::debug`]), applied between slices.
    Debug(DebugCommand),
    /// Build the platform again (the board from its board file, the images read from disk) and
    /// boot it from reset, keeping the breakpoints, watchpoints and GDB server
    /// ([`Driver`]; Ctrl+Shift+B, the debugger's `reload`, `--watch-images`).
    Reload,
    /// Boot the machine again, as [`Command::Reload`] does but with the platform's normal
    /// start ([`Start::Restart`]: a fast start may restore its snapshot), or from power-on with
    /// the bootloader's hold condition and no fast start ([`Start::Bootloader`]): the panel's
    /// Restart buttons (`docs/frontend.md`, "Restart and the bootloader").
    Restart {
        /// Into the bootloader.
        bootloader: bool,
    },
    /// Start recording a video of the display with the platform's audio into `PATH` (no
    /// extension; [`crate::capture::VideoRecorder`]).
    StartVideo(PathBuf),
    /// Play a sound file at the input of a track of the TX-6, over and over.
    PlayAt {
        /// The track, 0-5.
        track: u8,
        file: PathBuf,
    },
    /// Stop the video; it is finished (encoded) off the emulation thread.
    StopVideo,
    /// The storage browser ([`crate::storage`]); an add, a delete or a reset restarts the
    /// machine ([`Start::Restart`]) on the changed storage.
    Storage(crate::storage::StorageCommand),
}

/// Why the platform is being built ([`spawn`]'s factory).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    /// The emulator starts.
    First,
    /// [`Command::Reload`]: boot from reset on the files as they are now.
    Reload,
    /// [`Command::Restart`] without the bootloader: the files as they are now, started as at
    /// [`Start::First`] (a fast start restores its snapshot when it has one for them).
    Restart,
    /// [`Command::Restart`] into the bootloader: the files as they are now, from power-on with
    /// [`BOOTLOADER_KEY_STATUS`] and no fast start.
    Bootloader,
}

/// The key status a restart into the bootloader starts with (`Input::KeyStatus`, the 8 bytes
/// the PSoC reports until a key changes it): the hold bit set, as the input script
/// `0ms keystatus 0000000100000000` gives (`docs/frontend.md`, "Restart and the bootloader").
pub const BOOTLOADER_KEY_STATUS: [u8; 8] = [0, 0, 0, 1, 0, 0, 0, 0];

/// The window's end of the command channel, re-pointable: a restarted or re-attached emulator
/// gets a new channel ([`CommandLink::replace`]), and every holder of the link (the window's
/// loop, the MIDI thread's USB ports) sends to it from then on.
#[derive(Clone, Debug)]
pub struct CommandLink(Arc<Mutex<Sender<Command>>>);

impl CommandLink {
    /// A link to `tx`.
    pub fn new(tx: Sender<Command>) -> CommandLink {
        CommandLink(Arc::new(Mutex::new(tx)))
    }

    /// Send `c`; false when the receiving end is gone.
    pub fn send(&self, c: Command) -> bool {
        self.0.lock().is_ok_and(|tx| tx.send(c).is_ok())
    }

    /// Point the link at `tx`; the old sender is dropped (its receiver sees the channel close).
    pub fn replace(&self, tx: Sender<Command>) {
        if let Ok(mut t) = self.0.lock() {
            *t = tx;
        }
    }
}

/// The emulation thread's state, for the status line.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    /// The platform's name.
    pub platform: String,
    /// The unit it is ([`Platform::model`]).
    pub model: images::Model,
    /// Guest time, ns.
    pub guest_ns: u64,
    /// Guest seconds per real second.
    pub speed: Option<f64>,
    /// Paused.
    pub paused: bool,
    /// Pacing to real time.
    pub throttled: bool,
    /// Recording.
    pub recording: bool,
    /// Power and battery.
    pub power: Power,
    /// The platform's audio rate (0: none yet).
    pub audio_rate: u32,
    /// Audio queued in the ring, ms (0 without an audio device).
    pub audio_fill_ms: f64,
    /// The audio callback's underruns so far (gaps in the sound).
    pub audio_underruns: u64,
    /// Pacing on the ring's fill (audio flowing) rather than on the wall clock.
    pub audio_paced: bool,
    /// Inputs applied.
    pub inputs: u64,
    /// The last command's outcome.
    pub message: String,
    /// Set when the platform failed to build or to step; the thread then only takes commands.
    pub stopped: Option<String>,
    /// The debugger's breakpoints (core, address), sorted.
    pub breaks: Vec<(u8, u32)>,
    /// The breakpoint the guest stopped at (core, pc), until it is resumed or stepped.
    pub hit: Option<(u8, u32)>,
    /// The debugger's watchpoints, sorted.
    pub watchpoints: Vec<WatchPoint>,
    /// The watchpoint the guest stopped at, until it is resumed or stepped.
    pub watch_hit: Option<WatchStop>,
    /// The GDB client attached to the window's GDB server (`--gdb`; its address), which has
    /// the cores while it is attached ([`crate::gdb_server`]).
    pub gdb: Option<String>,
    /// The rewind ring (`--rewind`): checkpoints held, the oldest one's guest time (ns) and
    /// the memory they hold (bytes).
    pub rewind: Option<(u32, u64, u64)>,
    /// The rewind ring against guest time, for the debugger's Timeline (`--rewind`).
    pub timeline: Option<crate::rewind::Timeline>,
    /// A video being recorded ([`Command::StartVideo`]): its length so far, guest ns.
    pub video: Option<u64>,
    /// The last video file written (or why it failed), once it is finished.
    pub video_saved: Option<String>,
    /// Long start-up work in progress (host side only: the translation ahead of time, a
    /// snapshot restored, the boot to the fast-start mark and its save), for the window's
    /// start-up card (`crate::gui::startup`); `None` once the emulator runs normally.
    pub startup: Option<Startup>,
}

impl Status {
    /// Whether `o` differs in nothing but the figures that move as the guest runs (its time and
    /// speed, the audio's fill, the inputs and the checkpoints counted, a video's length): when
    /// it does, the window has something to show at once.
    pub fn same_state(&self, o: &Status) -> bool {
        self.stopped == o.stopped
            && self.paused == o.paused
            && self.message == o.message
            && self.startup == o.startup
            && self.throttled == o.throttled
            && self.recording == o.recording
            && self.hit == o.hit
            && self.watch_hit == o.watch_hit
            && self.breaks == o.breaks
            && self.watchpoints == o.watchpoints
            && self.gdb == o.gdb
            && self.video.is_some() == o.video.is_some()
            && self.video_saved == o.video_saved
            && self.power == o.power
            && self.platform == o.platform
            && self.model == o.model
            && self.audio_rate == o.audio_rate
            && self.audio_underruns == o.audio_underruns
    }
}

/// A phase of the start-up the window shows over the display (`docs/frontend.md`, "Start-up
/// status"). Host-side only: nothing of it reaches the guest.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Startup {
    /// The phase, as the card names it ("Translating the firmware ahead of time").
    pub phase: String,
    /// What it is doing within the phase (may be empty).
    pub detail: String,
    /// How far the phase is, 0 to 1, where that is measurable; `None`: an indeterminate bar.
    pub progress: Option<f32>,
}

impl Startup {
    /// A phase without a measure.
    pub fn new(phase: impl Into<String>, detail: impl Into<String>) -> Startup {
        Startup {
            phase: phase.into(),
            detail: detail.into(),
            progress: None,
        }
    }

    /// With progress `p` (kept to 0..=1).
    pub fn at(mut self, p: f64) -> Startup {
        self.progress = Some(p.clamp(0.0, 1.0) as f32);
        self
    }
}

/// What the window reads.
#[derive(Clone, Debug)]
pub struct Published {
    /// Bumped with every change ([`Shared::update`]).
    pub seq: u64,
    /// The last frame: a new one (another `Arc`) only when the picture changed
    /// ([`Platform::frame_after`]). In a message between processes `None`: as before.
    pub frame: Option<Arc<Frame>>,
    /// The panel's TE pulses so far, which go on under a still picture.
    pub te_pulses: u64,
    /// LED values.
    pub leds: [u16; LEDS],
    /// How a unit with a face of its own is ([`Platform::unit_state`]).
    pub unit: Option<Arc<crate::tx6::State>>,
    /// Status.
    pub status: Status,
    /// MIDI the guest sent, waiting for the window to forward (capped at 1024 messages).
    pub midi_out: Vec<Vec<u8>>,
    /// MIDI the guest sent over USB, likewise.
    pub usb_midi_out: Vec<Vec<u8>>,
    /// The audio device's figures where the device is in another process than the window
    /// ([`crate::remote`]); `None` in one process (the window reads its own device).
    pub audio: Option<crate::ui::AudioReport>,
    /// The audio meter's figures since the window last took them ([`crate::meter`]).
    pub meter: crate::meter::Meter,
    /// The monitors' numbers ([`Platform::metrics`]), new (another `Arc`) every
    /// [`METRICS_EVERY`]. In a message between processes `None`: as before.
    pub metrics: Option<Arc<crate::metrics::Metrics>>,
    /// The debugger's view of the cores ([`Platform::debug_view`]), while the window's debugger
    /// asks for it ([`DebugCommand::View`]); `None` otherwise.
    pub debug: Option<DebugView>,
    /// The function names, once after [`DebugCommand::SendNames`] (taken by the window).
    pub names: Option<Vec<crate::metrics::Sym>>,
    /// The storage browser's listing, once after a [`Command::Storage`] that has one (taken by
    /// the window).
    pub storage: Option<crate::storage::StorageListing>,
}

impl Default for Published {
    fn default() -> Self {
        Published {
            seq: 0,
            frame: None,
            te_pulses: 0,
            leds: [0; LEDS],
            unit: None,
            status: Status::default(),
            midi_out: Vec::new(),
            usb_midi_out: Vec::new(),
            audio: None,
            metrics: Default::default(),
            meter: Default::default(),
            debug: None,
            names: None,
            storage: None,
        }
    }
}

/// How often the monitors' numbers are read, with the publish that is due then: the panel shows
/// them ten times a second and its histories take four samples a second.
pub const METRICS_EVERY: Duration = Duration::from_millis(60);

/// How often the emulation thread publishes while the guest stands still and no command comes
/// (the audio queue draining, a video being finished; the histories' samples).
pub const STANDING_EVERY: Duration = Duration::from_millis(125);

/// The [`Published`] both sides share, and the wake-up for whoever waits for it to change. An
/// emulation thread that panicked in the middle of a change leaves it as it was then: the window
/// goes on showing it, and a restart puts a fresh one in its place.
#[derive(Debug, Default)]
pub struct Shared {
    published: Mutex<Published>,
    changed: Condvar,
}

impl Shared {
    /// Holding `p`.
    pub fn new(p: Published) -> Shared {
        Shared {
            published: Mutex::new(p),
            changed: Condvar::new(),
        }
    }

    /// Read it, or take what is for the taking (the MIDI, the meter). What others wait for is
    /// changed with [`Shared::update`].
    pub fn lock(&self) -> MutexGuard<'_, Published> {
        self.published
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Change it (or replace it) and wake those in [`Shared::wait`].
    pub fn update(&self, f: impl FnOnce(&mut Published)) {
        let mut p = self.lock();
        let seq = p.seq + 1;
        f(&mut p);
        p.seq = seq;
        self.changed.notify_all();
    }

    /// Wait until its `seq` is not `seen`, at most `limit`; `None` when it still is.
    pub fn wait(&self, seen: u64, limit: Duration) -> Option<MutexGuard<'_, Published>> {
        let (p, _) = self
            .changed
            .wait_timeout_while(self.lock(), limit, |p| p.seq == seen)
            .unwrap_or_else(PoisonError::into_inner);
        (p.seq != seen).then_some(p)
    }
}

/// Whether `a` and `b` are one and the same (or both nothing): what [`Published`] holds is
/// replaced when it is new.
pub fn same_arc<T>(a: &Option<Arc<T>>, b: &Option<Arc<T>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (a, b) => a.is_none() && b.is_none(),
    }
}

/// Where audio goes: the ring and the device's rate.
#[derive(Clone, Debug)]
pub struct AudioSink {
    /// The ring the audio callback drains.
    pub ring: Arc<Ring>,
    /// The device's rate, Hz.
    pub rate: u32,
}

/// Run settings.
#[derive(Clone, Debug)]
pub struct RunConfig {
    /// Guest time per slice, ns (default 1 ms).
    pub slice_ns: u64,
    /// How often to publish, wall time (default 16 ms).
    pub publish_every: Duration,
    /// Pace to real time.
    pub throttled: bool,
    /// The pacer's rebase threshold (default 100 ms).
    pub max_lag: Duration,
    /// The larger one while the guest boots (default [`CatchUp::BOOT`]).
    pub catch_up: CatchUp,
    /// The audio cushion: how much audio to keep queued while it flows (default 80 ms; 0 paces
    /// on the wall clock only and plays whatever the ring holds, as before the cushion). The
    /// audio callback waits for this much before it starts and half of it after an underrun.
    pub audio_lead: Duration,
    /// The rewind ring (`--rewind`, [`crate::rewind`]); `None` (the default): off.
    pub rewind: Option<crate::rewind::RewindConfig>,
    /// Set by [`spawn`]'s thread as soon as a [`Command::Quit`] is sent to it or its channel
    /// closes, even while the platform is still being built: long start-up work in the factory
    /// (the window's `--precompile`) reads it to stop early, so that closing the window then
    /// ends the process at once. Host-side only; nothing of it reaches the guest.
    pub quit: Arc<AtomicBool>,
}

impl Default for RunConfig {
    fn default() -> Self {
        RunConfig {
            slice_ns: 1_000_000,
            publish_every: Duration::from_millis(16),
            throttled: true,
            max_lag: Duration::from_millis(100),
            catch_up: CatchUp::BOOT,
            audio_lead: Duration::from_millis(80),
            rewind: None,
            quit: Arc::new(AtomicBool::new(false)),
        }
    }
}

/// A platform plus the thread's state, driven one slice or command at a time.
pub struct Engine<P: Platform> {
    pub(crate) p: P,
    cfg: RunConfig,
    audio: Option<AudioSink>,
    pub(crate) resampler: Option<Resampler>,
    pulled: Vec<[f32; 2]>,
    resampled: Vec<[f32; 2]>,
    pushed: bool,
    midi_out: Vec<Vec<u8>>,
    usb_midi_out: Vec<Vec<u8>>,
    pub(crate) status: Status,
    meter: crate::meter::MeterTap,
    /// What the debugger reads at each publish (`None`: nothing).
    view: Option<ViewRequest>,
    /// Publish the names at the next publish.
    send_names: bool,
    /// While a GDB client is attached ([`crate::gdb_server`]).
    gdb: Option<GdbHold>,
    /// The window asked for the names: a reloaded platform sends its own.
    names_asked: bool,
    /// The watches added from the debugger (`DebugCommand::AddWatch`), added again to a
    /// reloaded platform.
    added_watches: Vec<crate::metrics::Watch>,
    /// The rewind ring (`--rewind`, [`crate::rewind`]); `None`: off.
    pub(crate) rewind: Option<crate::rewind::Rewind>,
    /// The position the history captured on demand is for (`Engine::history_due`).
    pub(crate) demand: Option<u64>,
    /// The position a capture was last tried at.
    pub(crate) demand_tried: Option<u64>,
    /// The breakpoint and watchpoint stops met with `--rewind` on (guest ns, position), for
    /// the Timeline.
    pub(crate) hits: Vec<(u64, u64)>,
    /// The video being recorded ([`Command::StartVideo`]).
    video: Option<crate::capture::VideoRecorder>,
    /// Videos stopped and being finished by their writers.
    video_done: Vec<crate::capture::Finishing>,
    /// The storage listing to publish next ([`Command::Storage`]).
    storage_out: Option<crate::storage::StorageListing>,
    /// When the monitors' numbers were last read.
    metrics_at: Option<Instant>,
}

/// What the engine keeps while a GDB client has the cores: the window debugger's own
/// breakpoints and watchpoints, put aside until it detaches, and whether the window asked for a
/// pause (GDB gets it as an interrupt).
#[derive(Clone, Debug, Default)]
struct GdbHold {
    breaks: Vec<(u8, u32)>,
    watchpoints: Vec<WatchPoint>,
    pause: bool,
}

fn plural(n: u32) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

/// The status line for a watchpoint stop.
pub fn watch_text(w: &WatchStop) -> String {
    let old = match (w.store, w.old) {
        (true, Some(o)) => format!("{o:#x} -> "),
        (true, None) => "? -> ".to_string(),
        (false, _) => String::new(),
    };
    format!(
        "watchpoint: core {} {} {:08x} by {:08x}: {old}{:#x}",
        w.core,
        if w.store { "write" } else { "read" },
        w.addr,
        w.pc,
        w.value
    )
}

/// Create the folder a file is about to be written in (the default saves folder,
/// `settings::default_save`, does not exist on a new install); a failure shows as the write's.
fn make_parent(path: &Path) {
    if let Some(d) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        let _ = std::fs::create_dir_all(d);
    }
}

fn outcome(what: &str, r: Result<(), PlatformError>) -> String {
    match r {
        Ok(()) => format!("{what}: ok"),
        Err(e) => format!("{what}: {e}"),
    }
}

impl<P: Platform> Engine<P> {
    /// Wrap a platform.
    pub fn new(mut p: P, cfg: RunConfig, audio: Option<AudioSink>) -> Engine<P> {
        let status = Status {
            platform: p.name(),
            model: p.model(),
            guest_ns: p.guest_ns(),
            throttled: cfg.throttled,
            power: p.power(),
            message: p.take_message().unwrap_or_default(),
            ..Status::default()
        };
        Engine {
            p,
            audio,
            resampler: None,
            pulled: Vec::new(),
            resampled: Vec::new(),
            pushed: false,
            midi_out: Vec::new(),
            usb_midi_out: Vec::new(),
            status,
            meter: crate::meter::MeterTap::new(),
            view: None,
            send_names: false,
            gdb: None,
            names_asked: false,
            added_watches: Vec::new(),
            rewind: cfg.rewind.map(crate::rewind::Rewind::new),
            demand: None,
            demand_tried: None,
            hits: Vec::new(),
            video: None,
            video_done: Vec::new(),
            storage_out: None,
            metrics_at: None,
            cfg,
        }
    }

    /// With the rewind ring on ([`crate::rewind`]): a checkpoint before the first slice and
    /// then every `cfg.every_ns` of guest time.
    pub fn with_rewind(mut self, cfg: crate::rewind::RewindConfig) -> Engine<P> {
        self.rewind = Some(crate::rewind::Rewind::new(cfg));
        self
    }

    /// Put `p` in place of the platform (a reload, [`Command::Reload`]): the old one is dropped
    /// (its cores save their code cache); the breakpoints and watchpoints in the status (the
    /// debugger's, or GDB's while it is attached) are armed on the new one; the names go to the
    /// window again if it had them. Without GDB the guest runs from the new platform's start.
    pub fn replace_platform(&mut self, p: P) {
        // a video ends with the guest it was of
        self.stop_video();
        self.p = p;
        self.metrics_at = None;
        if let Some(r) = self.rewind.as_mut() {
            r.clear();
        }
        (self.demand, self.demand_tried) = (None, None);
        self.hits.clear();
        self.resampler = None;
        self.status.platform = self.p.name();
        self.status.model = self.p.model();
        self.status.guest_ns = self.p.guest_ns();
        self.status.power = self.p.power();
        self.status.hit = None;
        self.status.watch_hit = None;
        // a platform that had stopped (a fault) is replaced by one that runs
        self.status.stopped = None;
        if self.gdb.is_none() {
            self.status.paused = false;
        }
        let mut cores: Vec<u8> = self
            .status
            .breaks
            .iter()
            .map(|b| b.0)
            .chain(self.status.watchpoints.iter().map(|w| w.core))
            .collect();
        cores.sort_unstable();
        cores.dedup();
        let mut errs = Vec::new();
        for c in cores {
            errs.extend(self.arm(c).err());
            errs.extend(self.arm_watches(c).err());
        }
        for w in &self.added_watches {
            errs.extend(self.p.add_watch(w.clone()).err());
        }
        self.send_names |= self.names_asked;
        let started = self.p.take_message();
        self.status.message = match (errs.first(), started) {
            (Some(e), _) => format!("reloaded; re-arming the debugger: {e}"),
            (None, Some(m)) => format!("reloaded: {m}"),
            (None, None) => "reloaded".into(),
        };
    }

    /// The platform, mutably (the GDB server's target, [`crate::gdb_server`]; tests). What is
    /// done through it is not in the rewind log ([`crate::rewind`]).
    pub fn platform_mut(&mut self) -> &mut P {
        &mut self.p
    }

    /// The cores the platform's machine has (0 without one).
    fn cores(&self) -> usize {
        self.p.machine().map_or(0, bus::Machine::core_count)
    }

    /// A GDB client at `peer` takes the cores: the guest stops, the window debugger's
    /// breakpoints and watchpoints are put aside (disarmed) until [`Engine::gdb_detach`], and
    /// the window's run control (pause, continue, step, breakpoints) is GDB's while it is
    /// attached. Refused on a platform without a machine.
    pub(crate) fn gdb_attach(&mut self, peer: &str) -> Result<(), String> {
        if self.p.machine().is_none() {
            return Err(format!(
                "platform {} has no cores to debug",
                self.status.platform
            ));
        }
        let hold = GdbHold {
            breaks: std::mem::take(&mut self.status.breaks),
            watchpoints: std::mem::take(&mut self.status.watchpoints),
            pause: false,
        };
        for c in 0..self.cores() as u8 {
            let _ = self.arm(c);
            let _ = self.arm_watches(c);
        }
        self.gdb = Some(hold);
        self.status.paused = true;
        self.status.hit = None;
        self.status.watch_hit = None;
        self.status.gdb = Some(peer.to_string());
        self.status.message = format!(
            "GDB attached from {peer}: it has the cores (the window's breakpoints wait until it \
             detaches)"
        );
        Ok(())
    }

    /// The GDB client went (`how`): the window debugger's breakpoints and watchpoints are armed
    /// again (GDB's were removed), and the guest runs on, as GDB's `detach` leaves a target.
    pub(crate) fn gdb_detach(&mut self, how: &str) {
        let Some(hold) = self.gdb.take() else {
            return;
        };
        let peer = self.status.gdb.take().unwrap_or_default();
        self.status.breaks = hold.breaks;
        self.status.watchpoints = hold.watchpoints;
        let mut errs = Vec::new();
        for c in 0..self.cores() as u8 {
            errs.extend(self.arm(c).err());
            errs.extend(self.arm_watches(c).err());
        }
        self.status.paused = false;
        self.status.hit = None;
        self.status.watch_hit = None;
        self.status.message = match errs.first() {
            None => format!("GDB {peer}: {how}; running"),
            Some(e) => format!("GDB {peer}: {how}; the window's breakpoints: {e}"),
        };
    }

    /// Whether a GDB client is attached.
    pub fn gdb_attached(&self) -> bool {
        self.gdb.is_some()
    }

    /// Whether the window asked for a pause since the last call (while GDB is attached).
    pub(crate) fn take_gdb_pause(&mut self) -> bool {
        self.gdb
            .as_mut()
            .is_some_and(|h| std::mem::take(&mut h.pause))
    }

    /// GDB's breakpoints (every core's): armed on each core, shown as the debugger's.
    pub(crate) fn gdb_set_breakpoints(&mut self, addrs: &[u32]) -> bool {
        let mut ok = true;
        self.status.breaks.clear();
        for c in 0..self.cores() {
            ok &= self.p.set_breakpoints(c, addrs).is_ok();
            self.status
                .breaks
                .extend(addrs.iter().map(|&a| (c as u8, a)));
        }
        self.status.breaks.sort_unstable();
        ok
    }

    /// GDB's watchpoints (every core's).
    pub(crate) fn gdb_set_watches(&mut self, list: &[(u32, u32, bool, bool)]) -> bool {
        let mut ok = true;
        self.status.watchpoints.clear();
        for c in 0..self.cores() {
            let l: Vec<WatchPoint> = list
                .iter()
                .map(|&(addr, len, load, store)| WatchPoint {
                    core: c as u8,
                    addr,
                    len,
                    load,
                    store,
                })
                .collect();
            ok &= self.p.set_watchpoints(c, &l).is_ok();
            self.status.watchpoints.extend(l);
        }
        self.status.watchpoints.sort_unstable();
        ok
    }

    /// While GDB is attached, the window's own run control is GDB's: the message saying why a
    /// command is not applied, `None` for one that is. A pause is passed on to GDB.
    fn gdb_refuses(&mut self, cmd: &Command) -> Option<String> {
        let hold = self.gdb.as_mut()?;
        let peer = self.status.gdb.clone().unwrap_or_default();
        let wanted = match cmd {
            Command::SetPaused(true) => true,
            Command::TogglePause => !self.status.paused,
            Command::SetPaused(false) => false,
            Command::LoadSnapshot(_) => {
                return Some(format!(
                    "GDB {peer} has the cores: detach it before loading a snapshot"
                ))
            }
            Command::Debug(
                DebugCommand::Break { .. }
                | DebugCommand::Unbreak { .. }
                | DebugCommand::ClearBreaks
                | DebugCommand::Watch(_)
                | DebugCommand::Unwatch { .. }
                | DebugCommand::ClearWatches
                | DebugCommand::Step { .. }
                | DebugCommand::Continue
                | DebugCommand::Rewind { .. }
                | DebugCommand::ReverseContinue
                | DebugCommand::ReverseStep { .. },
            ) => {
                return Some(format!(
                    "GDB {peer} has the cores: break, watch, step, continue and reverse from GDB"
                ))
            }
            _ => return None,
        };
        Some(if wanted {
            hold.pause = true;
            format!("pause: GDB {peer} gets an interrupt")
        } else {
            format!("GDB {peer} has the cores: continue from GDB")
        })
    }

    /// Start the platform again in place, if it is one that does so ([`Platform::restart`]).
    fn restart(&mut self, start: Start) -> Option<Result<(), PlatformError>> {
        let r = self.p.restart(start)?;
        if r.is_ok() {
            self.stop_video();
            self.status.stopped = None;
            self.status.paused = false;
        }
        Some(r)
    }

    /// The platform.
    pub fn platform(&self) -> &P {
        &self.p
    }

    /// The status as of the last slice or command.
    pub fn status(&self) -> &Status {
        &self.status
    }

    /// Apply one command; false on [`Command::Quit`].
    pub fn handle(&mut self, cmd: Command) -> bool {
        if let Some(why) = self.gdb_refuses(&cmd) {
            self.status.message = why;
            return true;
        }
        match cmd {
            Command::Input(i) => {
                if let Some(r) = self.rewind.as_mut() {
                    r.input(&i);
                }
                self.p.push_input(i);
                self.status.inputs += 1;
            }
            Command::UsbMidi(m) => {
                if let Some(r) = self.rewind.as_mut() {
                    r.usb_midi(&m);
                }
                self.p.push_usb_midi(&m)
            }
            Command::SetPaused(b) => {
                self.status.paused = b;
                self.status.hit = self.status.hit.filter(|_| b);
                self.status.watch_hit = self.status.watch_hit.filter(|_| b);
            }
            Command::TogglePause => {
                self.status.paused = !self.status.paused;
                self.status.hit = self.status.hit.filter(|_| self.status.paused);
                self.status.watch_hit = self.status.watch_hit.filter(|_| self.status.paused);
            }
            Command::SetThrottled(b) => self.status.throttled = b,
            Command::SaveSnapshot(path) => {
                make_parent(&path);
                let r = self.p.save_snapshot(&path);
                self.status.message = outcome(&format!("save {}", path.display()), r);
            }
            Command::LoadSnapshot(path) => {
                self.rewind_close();
                let r = self.p.load_snapshot(&path);
                self.status.message = outcome(&format!("load {}", path.display()), r);
            }
            Command::StartRecording(path) => {
                make_parent(&path);
                let r = self.p.start_recording(&path);
                self.status.recording = r.is_ok();
                self.status.message = outcome(&format!("record {}", path.display()), r);
            }
            Command::StopRecording => {
                let r = self.p.stop_recording();
                self.status.recording = false;
                self.status.message = outcome("stop recording", r);
            }
            Command::StartReplay(path) => {
                self.rewind_close();
                let r = self.p.start_replay(&path);
                self.status.message = outcome(&format!("replay {}", path.display()), r);
            }
            Command::Quit => return false,
            Command::Detach => {}
            // the loop's ([`Driver`]); an engine alone has nothing to build from
            Command::Reload | Command::Restart { .. } => {
                self.status.message = "reload: unsupported here".into()
            }
            Command::StartVideo(base) => {
                self.stop_video();
                let ff = crate::capture::find_ffmpeg();
                let now = self.p.guest_ns();
                match crate::capture::VideoRecorder::start(&base, now, ff.clone()) {
                    Ok(v) => {
                        self.video = Some(v);
                        self.status.video = Some(0);
                        self.status.message = format!(
                            "video: recording to {}.{}",
                            base.display(),
                            if ff.is_some() {
                                "mp4"
                            } else {
                                "rgb (no ffmpeg)"
                            }
                        );
                    }
                    Err(e) => self.status.message = format!("video {}: {e}", base.display()),
                }
            }
            Command::StopVideo => {
                if self.video.is_some() {
                    self.stop_video();
                    self.status.message = "video: stopped, finishing the file".into();
                }
            }
            Command::PlayAt { track, file } => {
                let what = format!("track {}: {}", track + 1, file.display());
                self.status.message = outcome(&what, self.p.play_at(track, &file));
            }
            Command::Debug(d) => self.debug(d),
            Command::Storage(s) => {
                self.storage(s);
            }
        }
        self.status.guest_ns = self.p.guest_ns();
        self.status.power = self.p.power();
        true
    }

    /// A storage command ([`crate::storage`]): the listing to publish, the message; an edit
    /// stops the machine until it is restarted on the changed storage (the window's Refresh);
    /// true when it did.
    pub fn storage(&mut self, cmd: crate::storage::StorageCommand) -> bool {
        match self.p.storage(cmd) {
            Ok(o) => {
                if o.listing.is_some() {
                    self.storage_out = o.listing;
                }
                if let Some(m) = o.message {
                    self.status.message = m;
                }
                if o.stop {
                    self.status.stopped = Some(crate::storage::STOPPED.into());
                }
                o.stop
            }
            Err(e) => {
                self.status.message = format!("storage: {e}");
                false
            }
        }
    }

    /// Core `core`'s breakpoints in the status, to the platform.
    fn arm(&mut self, core: u8) -> Result<(), PlatformError> {
        let addrs: Vec<u32> = self
            .status
            .breaks
            .iter()
            .filter(|b| b.0 == core)
            .map(|b| b.1)
            .collect();
        self.p.set_breakpoints(usize::from(core), &addrs)
    }

    /// Core `core`'s watchpoints in the status, to the platform.
    fn arm_watches(&mut self, core: u8) -> Result<(), PlatformError> {
        let list: Vec<WatchPoint> = self
            .status
            .watchpoints
            .iter()
            .filter(|w| w.core == core)
            .copied()
            .collect();
        self.p.set_watchpoints(usize::from(core), &list)
    }

    /// A debugger command ([`crate::debug`]).
    fn debug(&mut self, d: DebugCommand) {
        match d {
            DebugCommand::Break { core, addr } => {
                let b = (core, addr);
                if let Err(i) = self.status.breaks.binary_search(&b) {
                    self.status.breaks.insert(i, b);
                    let r = self.arm(core);
                    if r.is_err() {
                        self.status.breaks.retain(|x| *x != b);
                    }
                    self.status.message = outcome(&format!("break core {core} at {addr:08x}"), r);
                }
            }
            DebugCommand::Unbreak { core, addr } => {
                let before = self.status.breaks.len();
                self.status.breaks.retain(|x| *x != (core, addr));
                self.status.message = if self.status.breaks.len() == before {
                    format!("no breakpoint on core {core} at {addr:08x}")
                } else {
                    outcome(&format!("delete core {core} {addr:08x}"), self.arm(core))
                };
            }
            DebugCommand::ClearBreaks => {
                let mut cores: Vec<u8> = self.status.breaks.iter().map(|b| b.0).collect();
                cores.dedup();
                self.status.breaks.clear();
                let r = cores.into_iter().try_for_each(|c| self.arm(c));
                self.status.message = outcome("delete all breakpoints", r);
            }
            DebugCommand::Watch(w) => {
                let key = |x: &WatchPoint| (x.core, x.addr);
                // one watchpoint per core and address: a new one replaces its length and kind
                self.status.watchpoints.retain(|x| key(x) != key(&w));
                let i = self.status.watchpoints.partition_point(|x| x < &w);
                self.status.watchpoints.insert(i, w);
                let r = self.arm_watches(w.core);
                if r.is_err() {
                    self.status.watchpoints.retain(|x| *x != w);
                    let _ = self.arm_watches(w.core);
                }
                self.status.message = outcome(
                    &format!(
                        "watch core {} {:08x} ({} byte{}, {})",
                        w.core,
                        w.addr,
                        w.len,
                        plural(w.len),
                        w.kind()
                    ),
                    r,
                );
            }
            DebugCommand::Unwatch { core, addr } => {
                let before = self.status.watchpoints.len();
                self.status
                    .watchpoints
                    .retain(|x| (x.core, x.addr) != (core, addr));
                self.status.message = if self.status.watchpoints.len() == before {
                    format!("no watchpoint on core {core} at {addr:08x}")
                } else {
                    outcome(
                        &format!("delete watch core {core} {addr:08x}"),
                        self.arm_watches(core),
                    )
                };
            }
            DebugCommand::ClearWatches => {
                let mut cores: Vec<u8> = self.status.watchpoints.iter().map(|w| w.core).collect();
                cores.dedup();
                self.status.watchpoints.clear();
                let r = cores.into_iter().try_for_each(|c| self.arm_watches(c));
                self.status.message = outcome("delete all watchpoints", r);
            }
            DebugCommand::Step { core, count } => {
                // a history captured here goes on through the steps
                let keep = self.demand.is_some() && self.demand == Some(self.p.rewind_position());
                if keep {
                    self.p.history_hooks(true);
                }
                self.status.paused = true;
                self.status.hit = None;
                self.status.watch_hit = None;
                let n = count.clamp(1, STEP_MAX);
                let mut done = 0;
                let mut why = None;
                while done < n {
                    match self.step_instruction(usize::from(core), true) {
                        Ok(None) => {
                            done += 1;
                            if let Some(w) = self.p.take_watch() {
                                why = Some(watch_text(&w));
                                self.status.watch_hit = Some(w);
                                break;
                            }
                        }
                        Ok(Some((c, pc))) => {
                            self.status.hit = Some((c as u8, pc));
                            why = Some(format!("breakpoint: core {c} at {pc:08x}"));
                            break;
                        }
                        Err(e) => {
                            why = Some(format!("step: {e}"));
                            break;
                        }
                    }
                }
                self.status.message = why.unwrap_or_else(|| {
                    format!("stepped core {core}: {done} instruction{}", plural(done))
                });
                if keep {
                    self.p.history_hooks(false);
                    self.demand = Some(self.p.rewind_position());
                }
            }
            DebugCommand::Continue => {
                self.status.paused = false;
                self.status.hit = None;
                self.status.watch_hit = None;
            }
            DebugCommand::AddWatch {
                name,
                core,
                addr,
                width,
            } => {
                let what = format!("watch {name}: core {core} {addr:08x}, {width} byte{}", {
                    plural(u32::from(width))
                });
                let w = crate::metrics::Watch {
                    name,
                    core: usize::from(core),
                    addr,
                    width,
                };
                let r = self.p.add_watch(w.clone());
                if r.is_ok() {
                    self.added_watches.retain(|x| x.name != w.name);
                    self.added_watches.push(w);
                }
                self.status.message = outcome(&what, r);
            }
            DebugCommand::RemoveWatch { name } => {
                let r = self.p.remove_watch(&name);
                self.added_watches.retain(|x| x.name != name);
                self.status.message = outcome(&format!("unwatch {name}"), r);
            }
            DebugCommand::Rewind { ms } => self.rewind_by(ms as f64 / 1e3),
            DebugCommand::ReverseContinue => {
                self.reverse_continue(false);
            }
            DebugCommand::ReverseStep { core } => {
                self.reverse_step(usize::from(core));
            }
            DebugCommand::Goto { ns, pos } => self.goto(ns, pos),
            DebugCommand::View(v) => self.view = v,
            DebugCommand::SendNames => {
                self.send_names = true;
                self.names_asked = true;
            }
        }
    }

    /// The audio ring as it is now (`None` without an audio device).
    pub fn ring_view(&self) -> Option<RingView> {
        self.audio.as_ref().map(|a| RingView::of(&a.ring))
    }

    /// Whether a slice pushed audio since the last call.
    pub fn take_pushed(&mut self) -> bool {
        std::mem::take(&mut self.pushed)
    }

    /// Whether slices should run (not paused, not stopped).
    pub fn running(&self) -> bool {
        !self.status.paused && self.status.stopped.is_none()
    }

    /// [`Platform::leave`].
    fn leave(&mut self) -> Option<String> {
        let running = self.running();
        self.p.leave(running)
    }

    /// Step one slice and move its audio and MIDI out.
    pub fn run_slice(&mut self) -> Result<(), PlatformError> {
        if self.rewind.is_some() {
            self.history_running();
        }
        self.rewind_before_slice();
        let limit = self.p.guest_ns().saturating_add(self.cfg.slice_ns);
        if let Err(e) = self.p.step(self.cfg.slice_ns) {
            self.rewind_close();
            self.status.stopped = Some(e.to_string());
            return Err(e);
        }
        let mut stopped = false;
        self.status.guest_ns = self.p.guest_ns();
        if let Some(m) = self.p.take_message() {
            self.status.message = m;
        }
        // a breakpoint: the slice ended there, and the guest waits for the window
        if let Some((c, pc)) = self.p.take_break() {
            self.status.paused = true;
            self.status.hit = Some((c as u8, pc));
            self.status.message = format!("breakpoint: core {c} at {pc:08x}");
            stopped = true;
        }
        // a watchpoint: likewise
        if let Some(w) = self.p.take_watch() {
            self.status.paused = true;
            self.status.message = watch_text(&w);
            self.status.watch_hit = Some(w);
            stopped = true;
        }
        self.rewind_after_slice(limit, stopped);
        if stopped {
            self.rewind_hit();
        }
        self.pulled.clear();
        let rate = self.p.pull_audio(&mut self.pulled);
        self.status.audio_rate = rate;
        self.meter.push(&self.pulled, rate);
        if let Some(v) = self.video.as_mut() {
            let p = &self.p;
            if v.slice(self.status.guest_ns, &self.pulled, rate, || p.frame()) {
                self.status.video = Some(v.length_ns());
            } else {
                self.stop_video();
            }
        }
        if let (Some(sink), true) = (&self.audio, rate > 0 && !self.pulled.is_empty()) {
            let r = self
                .resampler
                .get_or_insert_with(|| Resampler::new(rate, sink.rate));
            if r.in_rate() != rate {
                r.set_rates(rate, sink.rate);
            }
            self.resampled.clear();
            r.process(&self.pulled, &mut self.resampled);
            sink.ring.push(&self.resampled);
            self.pushed |= !self.resampled.is_empty();
        }
        self.p.pull_midi_out(&mut self.midi_out);
        self.p.pull_usb_midi(&mut self.usb_midi_out);
        Ok(())
    }

    /// Stop the video being recorded, if one is: its writer finishes it.
    fn stop_video(&mut self) {
        if let Some(v) = self.video.take() {
            self.video_done.push(v.stop());
        }
        self.status.video = None;
    }

    /// Videos whose writers are done: the status says what was written.
    fn poll_videos(&mut self) {
        let mut i = 0;
        while i < self.video_done.len() {
            match self.video_done[i].poll() {
                Some(r) => {
                    self.video_done.swap_remove(i);
                    let m = match r {
                        Ok(p) => format!("video: saved {}", p.display()),
                        Err(e) => format!("video: {e}"),
                    };
                    self.status.message.clone_from(&m);
                    self.status.video_saved = Some(m);
                }
                None => i += 1,
            }
        }
    }

    /// Copy the frame, LEDs and status into `out`.
    pub fn publish(&mut self, out: &mut Published, speed: Option<f64>) {
        self.poll_videos();
        self.status.speed = speed;
        self.status.power = self.p.power();
        if let Some(a) = &self.audio {
            self.status.audio_fill_ms = a.ring.len() as f64 * 1e3 / f64::from(a.rate.max(1));
            self.status.audio_underruns = a.ring.underruns();
        }
        let (frame, te_pulses) = self.p.frame_after(out.frame.as_deref());
        if let Some(f) = frame {
            out.frame = Some(Arc::new(f));
        }
        out.te_pulses = te_pulses;
        out.leds = self.p.leds();
        out.unit = self.p.unit_state();
        self.status.rewind = self
            .rewind
            .as_ref()
            .map(|r| (r.len() as u32, r.oldest_ns().unwrap_or(0), r.bytes() as u64));
        self.status.timeline = self.timeline();
        self.status.startup = self.p.startup();
        out.status = self.status.clone();
        let now = Instant::now();
        let due = |t| now.saturating_duration_since(t) >= METRICS_EVERY;
        // a guest standing still is published seldom, and after each command
        if out.metrics.is_none() || !self.running() || self.metrics_at.is_none_or(due) {
            let mut m = crate::metrics::Metrics::default();
            self.p.metrics(&mut m);
            out.metrics = Some(Arc::new(m));
            self.metrics_at = Some(now);
        }
        self.meter.publish(&mut out.meter);
        if self.view.is_some() && self.rewind.is_some() {
            // the history on demand, at a stop (`crate::rewind`)
            self.history_due();
            out.status.message.clone_from(&self.status.message);
        }
        match &self.view {
            Some(req) => {
                let v = out.debug.get_or_insert_with(DebugView::default);
                self.p.debug_view(req, v);
            }
            None => out.debug = None,
        }
        if std::mem::take(&mut self.send_names) {
            out.names = Some(self.p.names());
        }
        if let Some(l) = self.storage_out.take() {
            out.storage = Some(l);
        }
        let room = 1024usize.saturating_sub(out.midi_out.len());
        let n = self.midi_out.len().min(room);
        out.midi_out.extend(self.midi_out.drain(..n));
        self.midi_out.clear();
        let room = 1024usize.saturating_sub(out.usb_midi_out.len());
        let n = self.usb_midi_out.len().min(room);
        out.usb_midi_out.extend(self.usb_midi_out.drain(..n));
        self.usb_midi_out.clear();
    }
}

/// Start the emulation thread. The platform is built on that thread by `factory`, so it need
/// not be `Send`. The thread ends on [`Command::Quit`] or when the command channel closes; either
/// also sets [`RunConfig::quit`] at once, for a factory still building the platform.
pub fn spawn<P, F>(
    factory: F,
    cfg: RunConfig,
    audio: Option<AudioSink>,
    shared: Arc<Shared>,
    rx: Receiver<Command>,
) -> std::io::Result<JoinHandle<()>>
where
    P: Platform + 'static,
    F: FnMut(Start) -> Result<P, PlatformError> + Send + 'static,
{
    spawn_with(factory, cfg, audio, shared, rx, None)
}

/// [`spawn`], with the window's GDB server listening on `gdb` (`--gdb`,
/// [`crate::gdb_server`]): a client that connects is served on the emulation thread between
/// slices.
pub fn spawn_with<P, F>(
    factory: F,
    cfg: RunConfig,
    audio: Option<AudioSink>,
    shared: Arc<Shared>,
    rx: Receiver<Command>,
    gdb: Option<GdbListener>,
) -> std::io::Result<JoinHandle<()>>
where
    P: Platform + 'static,
    F: FnMut(Start) -> Result<P, PlatformError> + Send + 'static,
{
    // The cushion's gate is set before the thread starts, so the callback (running already)
    // plays the prefill as silence instead of counting underruns while the board boots.
    if let Some(a) = &audio {
        let lead = lead_frames(cfg.audio_lead, a.rate);
        a.ring.set_cushion(lead, lead / 2);
    }
    let rx = watch_quit(rx, cfg.quit.clone())?;
    std::thread::Builder::new()
        .name("emu-xy emulation".into())
        .spawn(move || run(factory, cfg, audio, shared, rx, gdb))
}

/// The commands of `rx`, in order, on a new channel, through a thread that sets `quit` when it
/// passes on a [`Command::Quit`] or `rx` closes (and then ends, closing the new channel). The
/// emulation thread reads its commands only between slices, and not at all while its factory
/// builds the platform; this is how a quit reaches it meanwhile ([`RunConfig::quit`]).
pub(crate) fn watch_quit(
    rx: Receiver<Command>,
    quit: Arc<AtomicBool>,
) -> std::io::Result<Receiver<Command>> {
    let (tx, out) = channel();
    std::thread::Builder::new()
        .name("emu-xy commands".into())
        .spawn(move || {
            for c in rx {
                let last = c == Command::Quit;
                if last {
                    quit.store(true, Ordering::Relaxed);
                }
                if tx.send(c).is_err() || last {
                    break;
                }
            }
            quit.store(true, Ordering::Relaxed);
        })?;
    Ok(out)
}

fn publish_to<P: Platform>(eng: &mut Engine<P>, shared: &Shared, speed: Option<f64>) {
    shared.update(|out| eng.publish(out, speed));
}

fn run<P, F>(
    factory: F,
    cfg: RunConfig,
    audio: Option<AudioSink>,
    shared: Arc<Shared>,
    rx: Receiver<Command>,
    gdb: Option<GdbListener>,
) where
    P: Platform,
    F: FnMut(Start) -> Result<P, PlatformError> + 'static,
{
    // Building a board reads its images and can take seconds; say so meanwhile.
    shared.update(|out| {
        out.status.message = "starting the platform".into();
        // the factory may name its phases itself (the window's: `src/bin/emu-xy-gui.rs`)
        out.status.startup = Some(Startup::new("Starting the emulator", ""));
    });
    let mut factory = factory;
    let p = match factory(Start::First) {
        Ok(p) => p,
        Err(e) => {
            shared.update(|out| {
                out.status.stopped = Some(format!("platform did not start: {e}"));
                out.status.startup = None;
            });
            return;
        }
    };
    let mut d =
        Driver::new(Engine::new(p, cfg, audio), rx, shared, gdb).with_builder(Box::new(factory));
    while d.tick() {}
    if let Some(m) = d.eng.leave() {
        eprintln!("emu-xy-gui: {m}");
    }
}

/// The emulation thread's loop around an [`Engine`]: the command channel, the pacing, the
/// publishing, and the GDB server's sessions ([`crate::gdb_server`]). [`spawn`] runs it on its
/// own thread; a test can drive it a pass at a time ([`Driver::tick`]).
pub struct Driver<P: Platform> {
    pub(crate) eng: Engine<P>,
    rx: Receiver<Command>,
    shared: Arc<Shared>,
    pacer: Cushion,
    meter: SpeedMeter,
    last_pub: Option<Instant>,
    pub(crate) publish_every: Duration,
    gdb: Option<GdbListener>,
    /// Quit was asked (or the channel closed) inside a GDB session.
    pub(crate) quit: bool,
    /// Builds the platform again for [`Command::Reload`].
    build: Option<Builder<P>>,
}

/// What builds a platform for [`Command::Reload`].
pub type Builder<P> = Box<dyn FnMut(Start) -> Result<P, PlatformError>>;

impl<P: Platform> Driver<P> {
    /// The loop of `eng`, taking commands from `rx`, publishing to `shared`, serving GDB
    /// clients that connect to `gdb`.
    pub fn new(
        eng: Engine<P>,
        rx: Receiver<Command>,
        shared: Arc<Shared>,
        gdb: Option<GdbListener>,
    ) -> Driver<P> {
        let poll = Duration::from_nanos(eng.cfg.slice_ns.max(1));
        let pacer = Cushion::new(Instant::now(), eng.status.guest_ns, eng.cfg.max_lag, poll)
            .with_catch_up(eng.cfg.catch_up);
        Driver {
            publish_every: eng.cfg.publish_every,
            eng,
            rx,
            shared,
            pacer,
            meter: SpeedMeter::new(Duration::from_secs(1)),
            last_pub: None,
            gdb,
            quit: false,
            build: None,
        }
    }

    /// With `b` to build the platform again at a [`Command::Reload`].
    pub fn with_builder(mut self, b: Builder<P>) -> Driver<P> {
        self.build = Some(b);
        self
    }

    /// Apply one command (a reload is the loop's, the rest the engine's); false on
    /// [`Command::Quit`].
    pub(crate) fn handle(&mut self, c: Command) -> bool {
        match c {
            Command::Reload => self.rebuild(Start::Reload),
            Command::Restart { bootloader: false } => self.rebuild(Start::Restart),
            Command::Restart { bootloader: true } => self.rebuild(Start::Bootloader),
            c => return self.eng.handle(c),
        }
        true
    }

    /// [`Command::Reload`]: build the platform again ([`Start::Reload`]) and put it in place
    /// ([`Engine::replace_platform`]); one that fails to build leaves the old one running.
    pub fn reload(&mut self) {
        self.rebuild(Start::Reload);
    }

    /// Build the platform again for `start` and put it in place; one that fails to build
    /// leaves the old one running.
    pub fn rebuild(&mut self, start: Start) {
        let what = match start {
            Start::Restart => "restart",
            Start::Bootloader => "restart into the bootloader",
            _ => "reload",
        };
        if let Some(r) = self.eng.restart(start) {
            self.eng.status.message = match r {
                Ok(()) => what.into(),
                Err(e) => format!("{what}: {e}"),
            };
            self.standing();
            self.publish(None);
            return;
        }
        if self.build.is_none() {
            self.eng.status.message =
                format!("{what}: this emulator cannot build its platform again");
            return;
        }
        self.eng.status.message = format!("{what}: building the platform");
        self.publish(None);
        let t0 = Instant::now();
        let unsaved = self.eng.leave();
        let built = self.build.as_mut().map(|b| b(start));
        match built.expect("checked") {
            Ok(p) => {
                self.eng.replace_platform(p);
                let ms = t0.elapsed().as_millis();
                self.eng.status.message = format!("{} ({ms} ms)", self.eng.status.message);
                if let Some(m) = unsaved {
                    self.eng.status.message += &format!("; {m}");
                }
                eprintln!("emu-xy-gui: {}", self.eng.status.message);
            }
            Err(e) => {
                self.eng.status.message = format!("{what}: {e}; the platform before it runs on");
                eprintln!("emu-xy-gui: {}", self.eng.status.message);
            }
        }
        self.standing();
        self.publish(None);
    }

    /// The engine.
    pub fn engine(&self) -> &Engine<P> {
        &self.eng
    }

    /// Apply every command waiting, without waiting; false on [`Command::Quit`] or a closed
    /// channel.
    pub(crate) fn take_commands(&mut self) -> bool {
        loop {
            match self.rx.try_recv() {
                Ok(c) => {
                    if !self.handle(c) {
                        return false;
                    }
                }
                Err(TryRecvError::Empty) => return true,
                Err(TryRecvError::Disconnected) => return false,
            }
        }
    }

    /// Publish now.
    pub(crate) fn publish(&mut self, speed: Option<f64>) {
        publish_to(&mut self.eng, &self.shared, speed);
        self.last_pub = Some(Instant::now());
    }

    fn publish_due(&mut self, now: Instant) {
        if self
            .last_pub
            .is_none_or(|t| now.saturating_duration_since(t) >= self.publish_every)
        {
            publish_to(&mut self.eng, &self.shared, self.meter.speed());
            self.last_pub = Some(now);
        }
    }

    /// While the guest stands still: no speed to measure, and the pacer starts again from now.
    pub(crate) fn standing(&mut self) {
        self.meter.reset();
        self.pacer.rebase(Instant::now(), self.eng.status.guest_ns);
    }

    /// One pass of the loop: a GDB client that connected is served first (its session runs the
    /// guest itself, [`crate::gdb_server::session`]); then the commands; then, paused, a publish
    /// and a wait for the next command, else one paced slice. False when the thread is to end.
    pub fn tick(&mut self) -> bool {
        if let Some((io, peer)) = self.gdb.as_mut().and_then(GdbListener::accept) {
            crate::gdb_server::session(self, io, peer);
            if self.quit {
                return false;
            }
        }
        if !self.take_commands() {
            return false;
        }
        if !self.eng.running() {
            self.meter.reset();
            self.publish(None);
            // a GDB client is looked for at each pass
            let wait = match self.gdb {
                Some(_) => self.publish_every,
                None => self.publish_every.max(STANDING_EVERY),
            };
            match self.rx.recv_timeout(wait) {
                Ok(c) => {
                    if !self.handle(c) {
                        return false;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return false,
            }
            self.pacer.rebase(Instant::now(), self.eng.status.guest_ns);
            return true;
        }
        self.run_paced();
        true
    }

    /// Pace, then run one slice if the pacer lets it (it may sleep instead, at most 50 ms);
    /// whether a slice ran. Publishes when one is due.
    pub(crate) fn run_paced(&mut self) -> bool {
        if self.eng.status.throttled {
            let now = Instant::now();
            let pushed = self.eng.take_pushed();
            let d = self
                .pacer
                .pace(now, self.eng.status.guest_ns, self.eng.ring_view(), pushed);
            self.eng.status.audio_paced = self.pacer.on_fill();
            if !d.is_zero() {
                std::thread::sleep(d.min(Duration::from_millis(50)));
                self.publish_due(Instant::now());
                return false;
            }
        } else {
            self.eng.status.audio_paced = false;
        }
        let _ = self.eng.run_slice();
        let now = Instant::now();
        self.meter.sample(now, self.eng.status.guest_ns);
        if !self.eng.status.throttled {
            self.pacer.rebase(now, self.eng.status.guest_ns);
        }
        self.publish_due(now);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakePlatform;
    use std::sync::mpsc::channel;

    /// Whoever waits is woken by a change, sees each once, and is never left behind by a
    /// restart that puts a fresh `Published` in place.
    #[test]
    fn a_change_wakes_who_waits_for_it() {
        let s = Arc::new(Shared::default());
        assert!(s.wait(0, Duration::from_millis(1)).is_none(), "no change");
        let waiter = {
            let s = s.clone();
            std::thread::spawn(move || {
                let p = s.wait(0, Duration::from_secs(20)).expect("woken");
                (p.seq, p.status.message.clone())
            })
        };
        s.update(|p| p.status.message = "one".into());
        assert_eq!(waiter.join().unwrap(), (1, "one".to_string()));
        s.update(|p| *p = Published::default());
        let p = s.wait(1, Duration::ZERO).expect("the restart is a change");
        assert_eq!((p.seq, p.status.message.as_str()), (2, ""));
    }

    /// An emulation thread that panics in the middle of a change does not make the waiters spin,
    /// and what a restart puts in its place is seen.
    #[test]
    fn a_panic_in_a_change_leaves_the_others_waiting_and_seeing() {
        let s = Arc::new(Shared::default());
        s.update(|p| p.status.message = "before".into());
        let t = {
            let s = s.clone();
            std::thread::spawn(move || s.update(|_| panic!("a panic the test makes")))
        };
        assert!(t.join().is_err());
        let limit = Duration::from_millis(50);
        for _ in 0..2 {
            let t0 = Instant::now();
            assert!(s.wait(1, limit).is_none(), "nothing new");
            // it waited; not to the last microsecond, as Windows ends a wait a little early
            assert!(t0.elapsed() >= limit / 2, "{:?}", t0.elapsed());
        }
        assert_eq!(s.lock().status.message, "before");
        s.update(|p| *p = Published::default());
        let p = s.wait(1, Duration::ZERO).expect("the restart is a change");
        assert_eq!((p.seq, p.status.message.as_str()), (2, ""));
    }

    /// A still picture is published as the frame it already is, a new one as another; the
    /// monitors' numbers are read again only when due, or while the guest stands still.
    #[test]
    fn a_still_picture_is_not_copied_again() {
        let mut e = Engine::new(FakePlatform::new(), RunConfig::default(), None);
        let mut out = Published::default();
        e.publish(&mut out, None);
        let (f, m) = (out.frame.clone().unwrap(), out.metrics.clone().unwrap());
        let mut still = Frame::clone(&f);
        still.te_pulses += 1;
        assert!(still.same_picture(&f), "a TE pulse is not a picture");
        still.pixels[7] ^= 1;
        assert!(!still.same_picture(&f));
        e.publish(&mut out, None);
        assert!(Arc::ptr_eq(&f, out.frame.as_ref().unwrap()));
        assert!(Arc::ptr_eq(&m, out.metrics.as_ref().unwrap()));
        e.handle(Command::TogglePause);
        e.publish(&mut out, None);
        assert!(!Arc::ptr_eq(&m, out.metrics.as_ref().unwrap()));
        // what the window shows is another platform's now
        out.frame = Some(Arc::new(still));
        e.publish(&mut out, None);
        assert_eq!(out.frame.as_deref(), Some(&*f));
    }

    #[test]
    fn a_state_is_the_same_while_only_its_figures_move() {
        let a = Status::default();
        let moved = Status {
            guest_ns: 5,
            speed: Some(1.0),
            inputs: 3,
            audio_fill_ms: 80.0,
            ..a.clone()
        };
        assert!(a.same_state(&moved));
        let paused = Status {
            paused: true,
            ..a.clone()
        };
        assert!(!a.same_state(&paused));
    }

    /// A storage edit stops the machine (no restart): it stays stopped, through a pause
    /// toggle, until the platform is replaced (the Refresh's restart).
    #[test]
    fn a_storage_edit_stops_the_machine_until_it_is_restarted() {
        struct Mock(u64);
        impl Platform for Mock {
            fn name(&self) -> String {
                "mock".into()
            }
            fn guest_ns(&self) -> u64 {
                self.0
            }
            fn step(&mut self, ns: u64) -> Result<(), PlatformError> {
                self.0 += ns;
                Ok(())
            }
            fn frame(&self) -> Frame {
                FakePlatform::new().frame()
            }
            fn leds(&self) -> [u16; LEDS] {
                [0; LEDS]
            }
            fn power(&self) -> Power {
                Power::default()
            }
            fn push_input(&mut self, _input: Input) {}
            fn pull_audio(&mut self, _out: &mut Vec<[f32; 2]>) -> u32 {
                0
            }
            fn storage(
                &mut self,
                cmd: crate::storage::StorageCommand,
            ) -> Result<crate::storage::StorageOutcome, PlatformError> {
                Ok(crate::storage::StorageOutcome {
                    stop: !matches!(cmd, crate::storage::StorageCommand::List { .. }),
                    message: Some("storage: added 1 file".into()),
                    listing: None,
                })
            }
        }
        let mut e = Engine::new(Mock(0), RunConfig::default(), None);
        assert!(e.running());
        e.handle(Command::Storage(crate::storage::StorageCommand::List {
            force: true,
        }));
        assert!(e.running(), "a listing changes nothing");
        e.handle(Command::Storage(crate::storage::StorageCommand::Reset));
        assert!(!e.running());
        assert_eq!(e.status().stopped.as_deref(), Some(crate::storage::STOPPED));
        e.handle(Command::TogglePause);
        e.handle(Command::TogglePause);
        assert!(!e.running(), "still stopped after a pause toggle");
        e.replace_platform(Mock(0));
        assert!(e.running(), "the restart runs it again");
    }

    #[test]
    fn a_video_records_the_guest_by_guest_time() {
        let dir = std::env::temp_dir().join(format!("emu-xy-engine-video-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut e = Engine::new(FakePlatform::new(), RunConfig::default(), None);
        let mut out = Published::default();
        e.handle(Command::StartVideo(dir.join("v")));
        assert_eq!(e.status().video, Some(0));
        // 1 s of guest time in 1 ms slices, however fast the host runs them
        for _ in 0..1000 {
            e.run_slice().unwrap();
        }
        // frames at 0, 1/30, ..., 1 s: 31, 1.033 s
        assert_eq!(e.status().video, Some(1_033_333_333));
        e.handle(Command::StopVideo);
        assert_eq!(e.status().video, None);
        let t0 = Instant::now();
        while e.status().video_saved.is_none() && t0.elapsed() < Duration::from_secs(60) {
            e.publish(&mut out, None);
            std::thread::sleep(Duration::from_millis(20));
        }
        let saved = e.status().video_saved.clone().expect("finished");
        assert!(saved.starts_with("video: saved "), "{saved}");
        assert_eq!(out.status.video_saved, Some(saved.clone()));
        let path = std::path::PathBuf::from(saved.trim_start_matches("video: saved "));
        assert!(path.is_file(), "{}", path.display());
        if path.extension().is_some_and(|x| x == "rgb") {
            // no ffmpeg: the raw frames and audio of one length
            let n = u64::from(crate::view::UI_W * crate::view::UI_H) * 3;
            assert_eq!(std::fs::metadata(&path).unwrap().len(), 31 * n);
            let wav = std::fs::metadata(dir.join("v.wav")).unwrap().len();
            let rate = u64::from(e.status().audio_rate);
            assert_eq!(
                wav,
                44 + crate::capture::samples_for(31, 30, rate as u32) * 4
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn engine_applies_inputs_and_feeds_the_ring() {
        let ring = Arc::new(Ring::new(48_000));
        let sink = AudioSink {
            ring: ring.clone(),
            rate: 44_100,
        };
        let mut e = Engine::new(FakePlatform::new(), RunConfig::default(), Some(sink));
        assert!(e.handle(Command::Input(Input::Key {
            index: 3,
            down: true
        })));
        assert!(e.platform().key_down(3));
        for _ in 0..10 {
            e.run_slice().unwrap();
        }
        assert_eq!(e.status().guest_ns, 10_000_000);
        assert_eq!(e.status().audio_rate, 48_000);
        // 10 ms at 44.1 kHz, within the resampler's held sample.
        assert!((440..=442).contains(&ring.len()), "{}", ring.len());
        let mut out = vec![[0.0; 2]; 441];
        ring.pop(&mut out);
        assert!(out.iter().any(|s| s[0] != 0.0));
        let mut p = Published::default();
        e.publish(&mut p, Some(0.5));
        assert!(p.frame.is_some());
        assert_eq!(p.leds[3] & 0x80ff, 0x80ff);
        assert_eq!(p.status.inputs, 1);
        assert_eq!(p.status.speed, Some(0.5));
        // the meter measured the 10 ms at the platform's rate, before the resampler
        assert_eq!(p.meter.frames, 480);
        assert_eq!(p.meter.rate, 48_000);
        assert!(p.meter.peak[0] > 0.0);
        assert_eq!(p.meter.scope.len(), crate::meter::SCOPE_FRAMES);
    }

    #[test]
    fn unsupported_commands_report_and_pause_stops_slices() {
        let mut e = Engine::new(FakePlatform::new(), RunConfig::default(), None);
        e.handle(Command::SaveSnapshot("a.snap".into()));
        assert!(
            e.status().message.contains("unsupported"),
            "{}",
            e.status().message
        );
        e.handle(Command::StartRecording("a.rec".into()));
        assert!(!e.status().recording);
        e.handle(Command::TogglePause);
        assert!(!e.running());
        e.handle(Command::SetPaused(false));
        assert!(e.running());
        assert!(!e.handle(Command::Quit));
    }

    #[test]
    fn thread_runs_unthrottled_and_quits() {
        let shared = Arc::new(Shared::default());
        let (tx, rx) = channel();
        let cfg = RunConfig {
            throttled: false,
            publish_every: Duration::from_millis(1),
            ..RunConfig::default()
        };
        let h = spawn(|_| Ok(FakePlatform::new()), cfg, None, shared.clone(), rx).unwrap();
        tx.send(Command::Input(Input::Key {
            index: 1,
            down: true,
        }))
        .unwrap();
        let t0 = Instant::now();
        loop {
            let g = shared.lock().status.guest_ns;
            if g >= 50_000_000 || t0.elapsed() > Duration::from_secs(20) {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        tx.send(Command::Quit).unwrap();
        h.join().unwrap();
        let p = shared.lock();
        assert!(p.status.guest_ns >= 50_000_000);
        assert_eq!(p.status.inputs, 1);
        assert!(p.seq > 0);
    }

    /// A factory still building the platform (the window's `--precompile`) sees a Quit, or the
    /// channel closing (the window gone), through `RunConfig::quit` at once, and the thread then
    /// ends without building anything.
    #[test]
    fn a_quit_reaches_a_factory_still_building_the_platform() {
        for close in [false, true] {
            let shared = Arc::new(Shared::default());
            let (tx, rx) = channel();
            let cfg = RunConfig::default();
            let quit = cfg.quit.clone();
            let (seen_tx, seen_rx) = channel();
            let h = spawn(
                move |_| -> Result<FakePlatform, PlatformError> {
                    let t0 = Instant::now();
                    while !quit.load(Ordering::Relaxed) && t0.elapsed() < Duration::from_secs(20) {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    let _ = seen_tx.send((quit.load(Ordering::Relaxed), Instant::now()));
                    Err(PlatformError::Failed("quit while starting".into()))
                },
                cfg,
                None,
                shared.clone(),
                rx,
            )
            .unwrap();
            std::thread::sleep(Duration::from_millis(50));
            let sent = Instant::now();
            if close {
                drop(tx);
            } else {
                tx.send(Command::Quit).unwrap();
            }
            h.join().unwrap();
            let (seen, at) = seen_rx.recv().unwrap();
            assert!(seen, "close {close}: the factory did not see the quit");
            let took = at.duration_since(sent);
            assert!(took < Duration::from_secs(1), "close {close}: {took:?}");
            let st = shared.lock().status.clone();
            assert!(st.stopped.is_some(), "{st:?}");
        }
    }

    #[test]
    fn the_thread_keeps_the_cushion_queued_for_a_consumer() {
        // The fake makes audio from the first slice; a consumer reads 512 frames every
        // 10.67 ms of real time through the gate, as the audio callback does.
        let ring = Arc::new(Ring::new(12_000));
        let sink = AudioSink {
            ring: ring.clone(),
            rate: 48_000,
        };
        let shared = Arc::new(Shared::default());
        let (tx, rx) = channel();
        let cfg = RunConfig {
            publish_every: Duration::from_millis(5),
            ..RunConfig::default()
        };
        let h = spawn(
            |_| Ok(FakePlatform::new()),
            cfg,
            Some(sink),
            shared.clone(),
            rx,
        )
        .unwrap();
        assert_eq!(ring.prefill(), 3_840);
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let consumer = {
            let (ring, stop) = (ring.clone(), stop.clone());
            std::thread::spawn(move || {
                let mut buf = vec![[0.0; 2]; 512];
                let t0 = Instant::now();
                let mut k = 0u32;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    let due = t0 + Duration::from_micros(10_667) * k;
                    if let Some(d) = due.checked_duration_since(Instant::now()) {
                        std::thread::sleep(d);
                    }
                    ring.play(&mut buf);
                    k += 1;
                }
            })
        };
        let t0 = Instant::now();
        let mut seen = false;
        while t0.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(5));
            let s = shared.lock().status.clone();
            if s.audio_paced && s.audio_fill_ms >= 60.0 && ring.playing() {
                seen = true;
                break;
            }
        }
        tx.send(Command::Quit).unwrap();
        h.join().unwrap();
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        consumer.join().unwrap();
        assert!(seen, "{:?}", shared.lock().status);
        // Paced on the fill, the ring never comes near full.
        assert_eq!(ring.overrun_frames(), 0);
    }

    #[test]
    fn debugger_commands_reach_the_platform_between_slices() {
        use crate::debug::{MemAt, ViewRequest};
        /// A platform with one core whose pc counts slices; a breakpoint at slice N stops it.
        #[derive(Default)]
        struct Mock {
            t: u64,
            breaks: Vec<u32>,
            hit: Option<(usize, u32)>,
            steps: u32,
        }
        impl Platform for Mock {
            fn name(&self) -> String {
                "mock".into()
            }
            fn guest_ns(&self) -> u64 {
                self.t
            }
            fn step(&mut self, ns: u64) -> Result<(), PlatformError> {
                self.t += ns;
                let pc = (self.t / ns) as u32;
                if self.breaks.contains(&pc) {
                    self.hit = Some((0, pc));
                }
                Ok(())
            }
            fn frame(&self) -> Frame {
                FakePlatform::new().frame()
            }
            fn leds(&self) -> [u16; LEDS] {
                [0; LEDS]
            }
            fn power(&self) -> Power {
                Power::default()
            }
            fn push_input(&mut self, _input: Input) {}
            fn pull_audio(&mut self, _out: &mut Vec<[f32; 2]>) -> u32 {
                0
            }
            fn set_breakpoints(&mut self, core: usize, a: &[u32]) -> Result<(), PlatformError> {
                if core != 0 {
                    return Err(PlatformError::Failed(format!("no core {core}")));
                }
                self.breaks = a.to_vec();
                Ok(())
            }
            fn step_instruction(
                &mut self,
                _c: usize,
            ) -> Result<Option<(usize, u32)>, PlatformError> {
                self.steps += 1;
                Ok(None)
            }
            fn take_break(&mut self) -> Option<(usize, u32)> {
                self.hit.take()
            }
            fn debug_view(&mut self, req: &ViewRequest, out: &mut DebugView) {
                out.cores = vec![crate::debug::CoreView {
                    name: "core".into(),
                    code_at: req.mem_len,
                    ..Default::default()
                }];
            }
            fn names(&self) -> Vec<crate::metrics::Sym> {
                crate::metrics::Names::new([(1, "one".into())]).symbols()
            }
        }
        let mut e = Engine::new(Mock::default(), RunConfig::default(), None);
        let dbg = |d| Command::Debug(d);
        e.handle(dbg(DebugCommand::Break { core: 0, addr: 5 }));
        e.handle(dbg(DebugCommand::Break { core: 0, addr: 3 }));
        assert_eq!(e.status().breaks, [(0, 3), (0, 5)]);
        assert_eq!(e.platform().breaks, [3, 5]);
        // refused by the platform: not kept
        e.handle(dbg(DebugCommand::Break { core: 1, addr: 9 }));
        assert_eq!(e.status().breaks.len(), 2);
        assert!(
            e.status().message.contains("no core 1"),
            "{}",
            e.status().message
        );
        // runs to the breakpoint at the third slice, and pauses there
        while e.running() {
            e.run_slice().unwrap();
        }
        assert_eq!(e.status().hit, Some((0, 3)));
        assert_eq!(e.status().guest_ns, 3_000_000);
        // steps, while paused
        e.handle(dbg(DebugCommand::Step { core: 0, count: 4 }));
        assert_eq!(e.platform().steps, 4);
        assert!(e.status().paused);
        assert_eq!(e.status().hit, None, "a step leaves the breakpoint");
        // continue: to the next one
        e.handle(dbg(DebugCommand::Continue));
        assert!(e.running());
        while e.running() {
            e.run_slice().unwrap();
        }
        assert_eq!(e.status().hit, Some((0, 5)));
        e.handle(Command::TogglePause);
        assert_eq!(e.status().hit, None, "resumed");
        e.handle(dbg(DebugCommand::Unbreak { core: 0, addr: 3 }));
        assert_eq!(e.platform().breaks, [5]);
        e.handle(dbg(DebugCommand::ClearBreaks));
        assert!(e.platform().breaks.is_empty() && e.status().breaks.is_empty());
        // the view: nothing until asked, then at every publish; the names once
        let mut p = Published::default();
        e.publish(&mut p, None);
        assert!(p.debug.is_none() && p.names.is_none());
        let req = ViewRequest {
            mem_core: 0,
            mem: MemAt::Addr(0),
            mem_len: 48,
        };
        e.handle(dbg(DebugCommand::View(Some(req))));
        e.handle(dbg(DebugCommand::SendNames));
        e.publish(&mut p, None);
        assert_eq!(p.debug.as_ref().map(|v| v.cores[0].code_at), Some(48));
        assert_eq!(
            p.names
                .take()
                .map(|v| v.into_iter().map(|s| (s.addr, s.name)).collect::<Vec<_>>()),
            Some(vec![(1, "one".to_string())])
        );
        e.publish(&mut p, None);
        assert!(p.names.is_none(), "once");
        e.handle(dbg(DebugCommand::View(None)));
        e.publish(&mut p, None);
        assert!(p.debug.is_none(), "closed: nothing read");
        // a platform without a debugger says so
        let mut f = Engine::new(FakePlatform::new(), RunConfig::default(), None);
        f.handle(dbg(DebugCommand::Step { core: 0, count: 1 }));
        assert!(
            f.status().message.contains("unsupported"),
            "{}",
            f.status().message
        );
    }

    #[test]
    fn a_platform_that_fails_to_start_is_reported() {
        let shared = Arc::new(Shared::default());
        let (_tx, rx) = channel::<Command>();
        let h = spawn(
            |_| -> Result<FakePlatform, _> { Err(PlatformError::Failed("no images".into())) },
            RunConfig::default(),
            None,
            shared.clone(),
            rx,
        )
        .unwrap();
        h.join().unwrap();
        let s = shared.lock().status.stopped.clone().unwrap();
        assert!(s.contains("no images"), "{s}");
    }

    #[test]
    fn watchpoint_commands_arm_the_platform_and_a_hit_pauses() {
        use crate::debug::{WatchPoint, WatchStop};
        /// One core; with a watchpoint armed the third slice (or a step) touches it.
        #[derive(Default)]
        struct Mock {
            t: u64,
            armed: Vec<WatchPoint>,
            stop: Option<WatchStop>,
        }
        impl Platform for Mock {
            fn name(&self) -> String {
                "mock".into()
            }
            fn guest_ns(&self) -> u64 {
                self.t
            }
            fn step(&mut self, ns: u64) -> Result<(), PlatformError> {
                self.t += ns;
                if self.t / ns == 3 {
                    self.touch();
                }
                Ok(())
            }
            fn frame(&self) -> Frame {
                FakePlatform::new().frame()
            }
            fn leds(&self) -> [u16; LEDS] {
                [0; LEDS]
            }
            fn power(&self) -> Power {
                Power::default()
            }
            fn push_input(&mut self, _input: Input) {}
            fn pull_audio(&mut self, _out: &mut Vec<[f32; 2]>) -> u32 {
                0
            }
            fn set_watchpoints(
                &mut self,
                core: usize,
                l: &[WatchPoint],
            ) -> Result<(), PlatformError> {
                if core != 0 || l.len() > 2 {
                    return Err(PlatformError::Failed("refused".into()));
                }
                self.armed = l.to_vec();
                Ok(())
            }
            fn step_instruction(
                &mut self,
                _c: usize,
            ) -> Result<Option<(usize, u32)>, PlatformError> {
                self.touch();
                Ok(None)
            }
            fn take_watch(&mut self) -> Option<WatchStop> {
                self.stop.take()
            }
        }
        impl Mock {
            fn touch(&mut self) {
                if let Some(w) = self.armed.first() {
                    self.stop = Some(WatchStop {
                        core: 0,
                        at: 0x102,
                        pc: 0x100,
                        addr: w.addr,
                        bytes: 4,
                        store: true,
                        old: Some(1),
                        value: 2,
                    });
                }
            }
        }
        let mut e = Engine::new(Mock::default(), RunConfig::default(), None);
        let w = |addr, len| WatchPoint {
            core: 0,
            addr,
            len,
            load: false,
            store: true,
        };
        let dbg = |d| Command::Debug(d);
        e.handle(dbg(DebugCommand::Watch(w(0x20, 4))));
        e.handle(dbg(DebugCommand::Watch(w(0x10, 4))));
        // the same address again: its length replaced, not a second one
        e.handle(dbg(DebugCommand::Watch(w(0x20, 8))));
        assert_eq!(e.status().watchpoints, [w(0x10, 4), w(0x20, 8)]);
        assert_eq!(e.platform().armed, [w(0x10, 4), w(0x20, 8)]);
        // refused (a third): not kept, the platform keeps the two
        e.handle(dbg(DebugCommand::Watch(w(0x30, 4))));
        assert_eq!(e.status().watchpoints.len(), 2);
        assert!(
            e.status().message.contains("refused"),
            "{}",
            e.status().message
        );
        // slices run to the third, which stops at the watchpoint: paused, the hit in the status
        for _ in 0..3 {
            e.run_slice().unwrap();
        }
        assert!(e.status().paused);
        let hit = e.status().watch_hit.expect("the hit");
        assert_eq!((hit.pc, hit.addr), (0x100, 0x10));
        assert!(
            e.status().message.contains("watchpoint"),
            "{}",
            e.status().message
        );
        e.handle(dbg(DebugCommand::Continue));
        assert!(!e.status().paused && e.status().watch_hit.is_none());
        // a step that touches it ends there
        e.handle(dbg(DebugCommand::Step { core: 0, count: 10 }));
        assert!(e.status().watch_hit.is_some());
        assert!(e.status().message.contains("watchpoint"));
        e.handle(dbg(DebugCommand::Unwatch {
            core: 0,
            addr: 0x10,
        }));
        assert_eq!(e.platform().armed, [w(0x20, 8)]);
        e.handle(dbg(DebugCommand::ClearWatches));
        assert!(e.platform().armed.is_empty() && e.status().watchpoints.is_empty());
    }
}
