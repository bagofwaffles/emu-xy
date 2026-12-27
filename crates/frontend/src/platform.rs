//! What the window needs from a machine: the [`Platform`] trait.
//!
//! The real adapter, [`crate::os::OsPlatform`], wraps `board::os_io` (the I/O handle on the OS
//! board); [`crate::fake::FakePlatform`] is a stand-in for tests and demos. The types the
//! machine already has are reused rather than mirrored: the panel's [`Frame`]
//! (`devices::display`), the PSoC's 72 LED values and [`Battery`] (`devices::psoc`), and the
//! script's [`Input`] (`devices::script`), so an input the window sends is exactly an input a
//! headless script can carry.
//!
//! Threading: a platform is built *on* the emulation thread from a `Send` factory
//! ([`crate::runner::spawn`]), so it need not be `Send` itself. The window never calls it; it
//! sends [`crate::runner::Command`]s and reads a published snapshot.
//!
//! Determinism (`CONTRIBUTING.md`): the platform never sees wall-clock time. Inputs arrive with
//! [`Platform::push_input`] between two [`Platform::step`] calls, i.e. at a guest-time slice
//! boundary; that boundary is the input's timestamp.

use std::fmt;
use std::path::Path;

pub use devices::display::Frame;
pub use devices::psoc::{Battery, LEDS};
pub use devices::script::Input;

/// Power state as the PSoC peer last reported it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Power {
    /// The last `0x31` power mode (0x10 active, 0x12 standby, 0x14 off, 0x16 charge, 0x18 low
    /// battery, 0x20 grace; `devices::psoc`), 0 before the first.
    pub mode: u8,
    /// The last `0x37` battery reading.
    pub battery: Battery,
}

/// A short name for a power mode, for the status line.
pub fn power_mode_name(mode: u8) -> &'static str {
    match mode {
        0 => "NONE",
        0x10 => "ACTIVE",
        0x12 => "STANDBY",
        0x14 => "OFF",
        0x16 => "CHARGE",
        0x18 => "LOWBAT",
        0x20 => "GRACE",
        _ => "?",
    }
}

/// Why a platform call did not do what was asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlatformError {
    /// This platform does not implement the call (the fake's snapshot and record/replay).
    Unsupported(String),
    /// It tried and failed.
    Failed(String),
}

impl fmt::Display for PlatformError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlatformError::Unsupported(s) => write!(f, "unsupported: {s}"),
            PlatformError::Failed(s) => write!(f, "failed: {s}"),
        }
    }
}

impl std::error::Error for PlatformError {}

/// A rewind checkpoint ([`Platform::rewind_save`]): the platform's state, opaque to the
/// engine but for its size and time.
pub struct Saved {
    /// The guest time it was taken at, ns.
    pub guest_ns: u64,
    /// The memory it holds, bytes (counting what it shares with the checkpoint before it).
    pub bytes: usize,
    /// The memory it holds that the checkpoint before it does not, bytes.
    pub new_bytes: usize,
    /// The platform's own.
    pub data: Box<dyn std::any::Any>,
}

impl fmt::Debug for Saved {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Saved")
            .field("guest_ns", &self.guest_ns)
            .field("bytes", &self.bytes)
            .field("new_bytes", &self.new_bytes)
            .finish_non_exhaustive()
    }
}

fn unsupported<P: Platform + ?Sized>(p: &P, what: &str) -> PlatformError {
    PlatformError::Unsupported(format!("{what} on platform {}", p.name()))
}

/// A machine the front end can drive.
pub trait Platform {
    /// A short name for the status line.
    fn name(&self) -> String;
    /// The unit it is: its face, keys and lights. Default: the OP-XY.
    fn model(&self) -> images::Model {
        images::Model::OpXy
    }
    /// Guest time, ns since power-on (the machine's timeline).
    fn guest_ns(&self) -> u64;
    /// Run about `ns` of guest time. The platform may stop early (a halt, a breakpoint); the
    /// caller reads [`Platform::guest_ns`] afterwards.
    fn step(&mut self, ns: u64) -> Result<(), PlatformError>;
    /// What the panel holds now.
    fn frame(&self) -> Frame;
    /// What the panel holds, unless it is the picture of `last` ([`Frame::same_picture`]), and
    /// its TE pulse count.
    fn frame_after(&self, last: Option<&Frame>) -> (Option<Frame>, u64) {
        let f = self.frame();
        let te = f.te_pulses;
        (
            Some(f).filter(|f| !last.is_some_and(|l| l.same_picture(f))),
            te,
        )
    }
    /// The 72 LED values as `led_set` sent them (bit 15: blink; `devices::psoc`); on the OP-1
    /// Field its LED bar and status LED (`devices::psoc::BAR`).
    fn leds(&self) -> [u16; LEDS];
    /// Power mode and battery.
    fn power(&self) -> Power;
    /// Apply an input at the current guest time.
    fn push_input(&mut self, input: Input);
    /// Append the stereo samples produced since the last call; return their rate in Hz (0 when
    /// there is no audio yet).
    fn pull_audio(&mut self, out: &mut Vec<[f32; 2]>) -> u32;
    /// Append the MIDI messages the guest sent since the last call. Default: none.
    fn pull_midi_out(&mut self, _out: &mut Vec<Vec<u8>>) {}
    /// Send one MIDI message to the guest over its USB MIDI function (the host computer as the
    /// USB host). Default: dropped.
    fn push_usb_midi(&mut self, _msg: &[u8]) {}
    /// Append the MIDI messages the guest sent over USB since the last call. Default: none.
    fn pull_usb_midi(&mut self, _out: &mut Vec<Vec<u8>>) {}
    /// How a unit with a face of its own is ([`crate::tx6`]); `None` for the others, whose face
    /// shows [`Platform::leds`] and [`Platform::frame`].
    fn unit_state(&self) -> Option<std::sync::Arc<crate::tx6::State>> {
        None
    }

    /// Play the sound file `file` at the input of track `track`, over and over.
    fn play_at(&mut self, _track: u8, _file: &Path) -> Result<(), PlatformError> {
        Err(unsupported(self, "a sound at an input"))
    }

    /// Start again in place for `start`; `None` when a new platform is to be built.
    fn restart(&mut self, _start: crate::runner::Start) -> Option<Result<(), PlatformError>> {
        None
    }

    /// Save the machine state.
    fn save_snapshot(&mut self, _path: &Path) -> Result<(), PlatformError> {
        Err(unsupported(self, "snapshot save"))
    }
    /// Restore a saved state.
    fn load_snapshot(&mut self, _path: &Path) -> Result<(), PlatformError> {
        Err(unsupported(self, "snapshot load"))
    }
    // Rewind (`crate::rewind`, `docs/frontend.md` "Rewind"). Called only between steps, and
    // only with `--rewind`.

    /// The whole state in memory (a checkpoint of the rewind ring), sharing what it can with
    /// `prev` (the checkpoint before it, of this platform): what [`Platform::rewind_load`] puts
    /// back so that the same steps and inputs from there reach the same states. It may be taken
    /// at a debugger stop.
    fn rewind_save(&mut self, _prev: Option<&Saved>) -> Result<Saved, PlatformError> {
        Err(unsupported(self, "rewind"))
    }
    /// Put back a [`Platform::rewind_save`] of this platform. The breakpoints and watchpoints
    /// set stay as they are (configuration, not state).
    fn rewind_load(&mut self, _s: &Saved) -> Result<(), PlatformError> {
        Err(unsupported(self, "rewind"))
    }
    /// Where the guest is in its run, finer than [`Platform::guest_ns`]: a count that every
    /// executed instruction increases, so two stops of one run are told apart and ordered
    /// (the OS board: the cores' clocks added). Default: the guest time.
    fn rewind_position(&self) -> u64 {
        self.guest_ns()
    }
    /// Whether the last [`Platform::step`] ran as a plain run from where it started would
    /// (true), or did something a replay of it would not repeat (leaving a breakpoint took
    /// more than the stopped quantum). Default: true.
    fn rewind_plain(&self) -> bool {
        true
    }
    /// The guest stands where a rewind left it: at a debugger stop (`at_stop`: the next step
    /// leaves the breakpoint the core sits on) or between slices (the next step runs into one
    /// at once, as the run it replays would have). Default: nothing.
    fn rewind_landed(&mut self, _at_stop: bool) {}
    /// Whether the platform is now in the state `s` holds (a [`Platform::rewind_save`] of this
    /// platform): `None` when it cannot tell. Default: `None`.
    fn rewind_same(&mut self, _s: &Saved) -> Option<bool> {
        None
    }
    // The history on demand (`crate::rewind`, "History" in `docs/frontend.md`): a replay's
    // last instructions, captured with the interpreter's `insn` hook for the replay's tail.

    /// Whether the platform can capture a history ([`Platform::history_start`]): not while
    /// `--history` keeps every instruction as the guest runs. Default: no.
    fn history_capturable(&self) -> bool {
        false
    }
    /// A fresh capture: rings of `n` pcs per core, and the hooks that fill them on.
    fn history_start(&mut self, _n: usize) -> Result<(), PlatformError> {
        Err(unsupported(self, "instruction history"))
    }
    /// The capture's hooks on or off; the rings stay, and [`Platform::debug_view`] shows them.
    fn history_hooks(&mut self, _on: bool) {}
    /// The captured rings go (the guest runs on).
    fn history_drop(&mut self) {}
    /// The pcs each core's ring holds.
    fn history_held(&self) -> Vec<usize> {
        Vec::new()
    }
    /// The storage browser ([`crate::storage`]): list the card's volumes, copy files out, or
    /// edit a copy of the card and ask to stop until the restart on it. Default: unsupported.
    fn storage(
        &mut self,
        _cmd: crate::storage::StorageCommand,
    ) -> Result<crate::storage::StorageOutcome, PlatformError> {
        Err(unsupported(self, "the storage browser"))
    }
    /// The machine is about to go (a quit, a restart, a reload; `running`: it was not paused or
    /// stopped): keep what the guest saved and the host has not. The line to show when that
    /// failed. Default: nothing is kept.
    fn leave(&mut self, _running: bool) -> Option<String> {
        None
    }
    /// Start recording inputs (with their guest times) to `path`.
    fn start_recording(&mut self, _path: &Path) -> Result<(), PlatformError> {
        Err(unsupported(self, "recording"))
    }
    /// Stop recording and close the file.
    fn stop_recording(&mut self) -> Result<(), PlatformError> {
        Err(unsupported(self, "recording"))
    }
    /// Replay a recording from the current state.
    fn start_replay(&mut self, _path: &Path) -> Result<(), PlatformError> {
        Err(unsupported(self, "replay"))
    }
    /// A notice for the status line since the last call (the OS board's fast start). Default:
    /// none.
    fn take_message(&mut self) -> Option<String> {
        None
    }
    /// Start-up work the platform does as it runs (the OS board's boot to the fast-start mark
    /// and the save there), for the window's start-up card; host-side only. Default: none.
    fn startup(&self) -> Option<crate::runner::Startup> {
        None
    }
    /// Fill the monitors' numbers ([`crate::metrics::Metrics`]) at a publish: read-only, no
    /// effect on the guest (`docs/frontend.md`, "The panel"). Default: nothing.
    fn metrics(&mut self, _out: &mut crate::metrics::Metrics) {}

    // The debugger (`crate::debug`, `docs/frontend.md` "The debugger"). Called only between
    // steps, and only when the window's debugger asks; a platform without cores refuses.

    /// Set core `core`'s breakpoints to `addrs` (an empty list removes them).
    fn set_breakpoints(&mut self, _core: usize, _addrs: &[u32]) -> Result<(), PlatformError> {
        Err(unsupported(self, "breakpoints"))
    }
    /// Run one instruction of core `core`. `Ok(Some((core, pc)))` when a core stopped at one of
    /// its breakpoints before it.
    fn step_instruction(&mut self, _core: usize) -> Result<Option<(usize, u32)>, PlatformError> {
        Err(unsupported(self, "stepping"))
    }
    /// The breakpoint the last [`Platform::step`] stopped at (core, pc), once.
    fn take_break(&mut self) -> Option<(usize, u32)> {
        None
    }
    /// Set core `core`'s data watchpoints to `list` (empty: none; `crate::debug::set_watches`).
    fn set_watchpoints(
        &mut self,
        _core: usize,
        _list: &[crate::debug::WatchPoint],
    ) -> Result<(), PlatformError> {
        Err(unsupported(self, "watchpoints"))
    }
    /// Add a watch to the Watches section at runtime (one of the same name is replaced).
    fn add_watch(&mut self, _w: crate::metrics::Watch) -> Result<(), PlatformError> {
        Err(unsupported(self, "watches"))
    }
    /// Remove the watch named `name`.
    fn remove_watch(&mut self, _name: &str) -> Result<(), PlatformError> {
        Err(unsupported(self, "watches"))
    }
    /// The watchpoint the last [`Platform::step`] or [`Platform::step_instruction`] stopped
    /// at, once.
    fn take_watch(&mut self) -> Option<crate::debug::WatchStop> {
        None
    }
    /// Fill the debugger's view of the cores and memory: read-only, like
    /// [`Platform::metrics`]. Default: nothing.
    fn debug_view(&mut self, _req: &crate::debug::ViewRequest, _out: &mut crate::debug::DebugView) {
    }
    /// The symbols the board file gives (its function tables, `[names] elf`), for the
    /// debugger.
    fn names(&self) -> Vec<crate::metrics::Sym> {
        Vec::new()
    }
    /// The machine, for the GDB server in the window (`crate::gdb_server`: the cores' registers
    /// and memory). Default: none (GDB is refused).
    fn machine(&self) -> Option<&bus::Machine> {
        None
    }
    /// The machine, mutably (registers and memory written by GDB).
    fn machine_mut(&mut self) -> Option<&mut bus::Machine> {
        None
    }
}
