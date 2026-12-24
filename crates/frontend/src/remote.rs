//! The window and the emulator in two processes (`docs/frontend.md`, "Two processes").
//!
//! The window process starts the emulator process from its own executable
//! ([`spawn_engine`], [`Spawned`]) and talks to it over a Unix socket in the messages of
//! [`crate::wire`]. Each side keeps the in-process types: the window still sends [`Command`]s on
//! a channel and reads a [`Published`] behind a mutex, and the emulator process runs the same
//! emulation thread ([`crate::runner`]) on its own channel and mutex. The threads here carry one
//! to the other:
//!
//! - in the window process ([`window_side`]): the commands from the channel to the socket, and
//!   the emulator's snapshots from the socket into the window's [`Published`] (the frame and the
//!   monitors replaced, the guest's MIDI appended);
//! - in the emulator process ([`engine_side`]): the commands from the socket to the emulation
//!   thread's channel (a closed socket is a [`Command::Quit`]), and the emulation thread's
//!   snapshot to the socket when it published one, with the frame and the monitors' numbers
//!   only when they are new.
//!
//! A listening emulator (`emu-xy-gui --listen SOCKET`: [`listen`], [`serve_windows`]) runs
//! without a window and serves one window at a time (`emu-xy-gui --attach SOCKET`,
//! [`Attached`]): a window that closes ([`Command::Detach`]) or dies leaves it running for the
//! next. A window whose emulator ended starts it again with the same arguments
//! ([`Spawned::restart`]) or attaches again ([`Attached::restart`]).
//!
//! The audio device and the emulation thread are in the emulator process, so the pacing on the
//! audio ring's fill is unchanged; the window, the keyboard, the mouse and MIDI are in the
//! window process.

use std::io::{self, BufReader, BufWriter};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command as Process};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::metrics::Metrics;
use crate::platform::Frame;
use crate::runner::{self, Command, CommandLink, Published, Shared, Status};
use crate::ui::AudioReport;
use crate::wire;

/// The emulator process's argument naming the socket to connect to.
pub const ENGINE_ARG: &str = "--engine";

/// How long the emulator process waits for a new snapshot to send before it looks whether the
/// emulation thread or the window is gone.
const LOOK_EVERY: Duration = Duration::from_millis(50);

/// How long the window waits for the emulator process to connect.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// The guest MIDI a window holds before it drops the oldest (as the emulation thread does).
const MIDI_CAP: usize = 1024;

/// A socket path for this window: in the temporary directory, named by the process id.
pub fn socket_path() -> PathBuf {
    std::env::temp_dir().join(format!("emu-xy-gui-{}.sock", std::process::id()))
}

/// The socket `--listen` and `--attach` name: a bare file name (no directory) is in the
/// temporary directory, any other path is used as given.
pub fn socket_at(p: &Path) -> PathBuf {
    let bare = p.parent().is_none_or(|d| d.as_os_str().is_empty()) && !p.is_absolute();
    if bare {
        std::env::temp_dir().join(p)
    } else {
        p.to_path_buf()
    }
}

/// Start the emulator process: this executable with `args` and [`ENGINE_ARG`] `socket`, and wait
/// until it connects. The socket file is removed once it has (or on failure).
pub fn spawn_engine(args: &[String], socket: &Path) -> io::Result<(Child, UnixStream)> {
    spawn_engine_from(&std::env::current_exe()?, args, socket)
}

/// [`spawn_engine`] with the executable `exe` (an `emu-xy-gui`).
pub fn spawn_engine_from(
    exe: &Path,
    args: &[String],
    socket: &Path,
) -> io::Result<(Child, UnixStream)> {
    let _ = std::fs::remove_file(socket);
    let listener = UnixListener::bind(socket)?;
    let result = (|| {
        listener.set_nonblocking(true)?;
        let mut child = Process::new(exe)
            .args(args)
            .arg(ENGINE_ARG)
            .arg(socket)
            .spawn()?;
        let t0 = Instant::now();
        loop {
            match listener.accept() {
                Ok((s, _)) => {
                    s.set_nonblocking(false)?;
                    return Ok((child, s));
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => {
                    let _ = child.kill();
                    return Err(e);
                }
            }
            if let Some(st) = child.try_wait()? {
                return Err(io::Error::other(format!(
                    "the emulator process ended before it connected ({st})"
                )));
            }
            if t0.elapsed() > CONNECT_TIMEOUT {
                let _ = child.kill();
                return Err(io::Error::other("the emulator process did not connect"));
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    })();
    let _ = std::fs::remove_file(socket);
    result
}

/// The window's side: commands from `rx` to the socket, snapshots from the socket into
/// `shared`. When the emulator process goes away the window's status says so
/// (`status.stopped`). Returns the two threads; the writer ends after [`Command::Quit`] or
/// [`Command::Detach`] or when the channel closes, the reader when the socket closes.
pub fn window_side(
    stream: UnixStream,
    shared: Arc<Shared>,
    rx: Receiver<Command>,
) -> io::Result<[JoinHandle<()>; 2]> {
    let read = stream.try_clone()?;
    let writer = std::thread::Builder::new()
        .name("emu-xy commands out".into())
        .spawn(move || {
            let mut w = BufWriter::new(&stream);
            for c in rx {
                let last = matches!(c, Command::Quit | Command::Detach);
                if wire::write_message(&mut w, &wire::encode_command(&c)).is_err() || last {
                    break;
                }
            }
            let _ = stream.shutdown(std::net::Shutdown::Write);
        })?;
    let reader = std::thread::Builder::new()
        .name("emu-xy snapshots in".into())
        .spawn(move || {
            let mut r = BufReader::with_capacity(1 << 20, read);
            let mut buf = Vec::new();
            let why = loop {
                match wire::read_message(&mut r, &mut buf) {
                    Ok(true) => match wire::decode_published(&buf) {
                        Ok(m) => shared.update(|p| merge(p, m)),
                        Err(e) => break format!("bad message from the emulator process: {e}"),
                    },
                    Ok(false) => break "the emulator process ended".into(),
                    // A process that dies while it writes a snapshot (killed, crashed) closes
                    // the socket partway through the message: it ended all the same, and the
                    // reader's "failed to fill whole buffer" would not say so. A reset is the
                    // peer gone too.
                    Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                        break "the emulator process ended in the middle of a message".into()
                    }
                    Err(e) if e.kind() == io::ErrorKind::ConnectionReset => {
                        break format!("the emulator process ended ({e})")
                    }
                    Err(e) => break format!("the emulator process's socket: {e}"),
                }
            };
            shared.update(|p| {
                if p.status.stopped.is_none() {
                    p.status.stopped = Some(why);
                }
            });
        })?;
    Ok([writer, reader])
}

/// One snapshot from the emulator into the window's [`Published`].
fn merge(p: &mut Published, m: Published) {
    if m.frame.is_some() {
        p.frame = m.frame;
    }
    p.te_pulses = m.te_pulses;
    p.leds = m.leds;
    p.status = m.status;
    if m.metrics.is_some() {
        p.metrics = m.metrics;
    }
    p.audio = m.audio;
    p.meter.merge(m.meter);
    p.debug = m.debug;
    if m.names.is_some() {
        p.names = m.names;
    }
    if m.storage.is_some() {
        p.storage = m.storage;
    }
    for (to, from) in [
        (&mut p.midi_out, m.midi_out),
        (&mut p.usb_midi_out, m.usb_midi_out),
    ] {
        let room = MIDI_CAP.saturating_sub(to.len());
        to.extend(from.into_iter().take(room));
    }
}

/// What a closed socket (the window gone) means to the emulator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OnClose {
    /// Stop the emulation thread: the emulator the window started ([`engine_side`]).
    Quit,
    /// Keep running for the next window: a listening emulator ([`serve_windows`]).
    Keep,
}

/// Why a session with a window ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SessionEnd {
    /// The emulation thread ended.
    Emulator,
    /// The window detached or went away (only with [`OnClose::Keep`]).
    Window,
}

/// The emulator's side, run on the emulator process's main thread until the emulation thread
/// `emu` ends: commands from the socket to `tx`, `shared` to the socket with `audio`'s figures
/// (the audio device is in this process). A closed socket (the
/// window gone) is a [`Command::Quit`], so the emulation thread stops and saves as on a window
/// close.
pub fn engine_side(
    stream: UnixStream,
    shared: Arc<Shared>,
    tx: Sender<Command>,
    emu: &JoinHandle<()>,
    audio: impl Fn() -> Option<AudioReport>,
) -> io::Result<()> {
    session(stream, &shared, &tx, emu, &audio, OnClose::Quit, None).map(|_| ())
}

/// One window's session: its commands to `tx` (on [`OnClose::Quit`] a closed socket is a
/// [`Command::Quit`]; on [`OnClose::Keep`] a [`Command::Detach`] or a closed socket ends the
/// session and the emulator keeps running), `shared` to it at each change (the frame and the
/// monitors' numbers only when they are new since this session's last message, so a new window
/// gets them at once).
/// `others`: a listener whose further windows are told that this one is attached, and closed.
fn session(
    stream: UnixStream,
    shared: &Arc<Shared>,
    tx: &Sender<Command>,
    emu: &JoinHandle<()>,
    audio: &dyn Fn() -> Option<AudioReport>,
    on_close: OnClose,
    others: Option<(&UnixListener, &Path)>,
) -> io::Result<SessionEnd> {
    let read = stream.try_clone()?;
    let quit = tx.clone();
    let gone = Arc::new(AtomicBool::new(false));
    let reader = {
        let (tx, gone) = (tx.clone(), gone.clone());
        std::thread::Builder::new()
            .name("emu-xy commands in".into())
            .spawn(move || {
                let mut r = BufReader::new(read);
                let mut buf = Vec::new();
                while let Ok(true) = wire::read_message(&mut r, &mut buf) {
                    match wire::decode_command(&buf) {
                        Ok(Command::Detach) => break,
                        Ok(c) => {
                            let q = c == Command::Quit;
                            if tx.send(c).is_err() || q {
                                break;
                            }
                        }
                        Err(e) => {
                            eprintln!("emu-xy-gui: emulator: bad command: {e}");
                            break;
                        }
                    }
                }
                if on_close == OnClose::Quit {
                    let _ = tx.send(Command::Quit);
                }
                gone.store(true, Ordering::Release);
            })?
    };
    let mut w = BufWriter::with_capacity(1 << 20, &stream);
    let mut sent = Sent::nothing();
    let mut open = true;
    let end = loop {
        let done = emu.is_finished();
        if let Some((l, path)) = others {
            refuse_others(l, path);
        }
        let limit = if done { Duration::ZERO } else { LOOK_EVERY };
        let msg = shared.wait(sent.seq, limit).map(|mut p| {
            p.audio = audio();
            take_message(&mut p, &mut sent)
        });
        if let (Some(m), true) = (msg, open) {
            if wire::write_message(&mut w, &wire::encode_published(&m)).is_err() {
                open = false;
                match on_close {
                    OnClose::Quit => {
                        let _ = quit.send(Command::Quit);
                    }
                    OnClose::Keep => break SessionEnd::Window,
                }
            }
        }
        if done {
            break SessionEnd::Emulator;
        }
        if on_close == OnClose::Keep && gone.load(Ordering::Acquire) {
            break SessionEnd::Window;
        }
    };
    drop(w);
    let _ = stream.shutdown(std::net::Shutdown::Both);
    let _ = reader.join();
    Ok(end)
}

/// Bind the listening socket at `path` for [`serve_windows`]. Refused when an emulator already
/// listens there; a stale file (nothing listening: an emulator that was killed) is replaced.
pub fn listen(path: &Path) -> io::Result<UnixListener> {
    if UnixStream::connect(path).is_ok() {
        return Err(io::Error::new(
            io::ErrorKind::AddrInUse,
            format!("an emulator already listens at {}", path.display()),
        ));
    }
    if path.exists() {
        std::fs::remove_file(path)?;
    }
    UnixListener::bind(path)
}

/// A listening emulator's main loop: windows one at a time from `listener` (bound at `path`),
/// each served as by [`engine_side`] but leaving the emulation thread running when it detaches
/// or goes away; a window that connects while another is attached is told so and closed. Ends
/// when the emulation thread does (a window's [`Command::Quit`]).
pub fn serve_windows(
    listener: UnixListener,
    path: &Path,
    shared: Arc<Shared>,
    tx: Sender<Command>,
    emu: &JoinHandle<()>,
    audio: impl Fn() -> Option<AudioReport>,
) -> io::Result<()> {
    listener.set_nonblocking(true)?;
    while !emu.is_finished() {
        match listener.accept() {
            Ok((s, _)) => {
                s.set_nonblocking(false)?;
                eprintln!("emu-xy-gui: a window attached");
                // the meter's figures gathered while no window was there are not this one's
                if let Ok(mut p) = shared.lock() {
                    p.meter = Default::default();
                }
                let end = session(
                    s,
                    &shared,
                    &tx,
                    emu,
                    &audio,
                    OnClose::Keep,
                    Some((&listener, path)),
                )?;
                if end == SessionEnd::Emulator {
                    break;
                }
                eprintln!(
                    "emu-xy-gui: the window detached; listening at {}",
                    path.display()
                );
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(20))
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Tell each window waiting on `l` that another one is attached (its status stopped with that),
/// and close it.
fn refuse_others(l: &UnixListener, path: &Path) {
    while let Ok((s, _)) = l.accept() {
        let _ = s.set_nonblocking(false);
        let p = Published {
            status: Status {
                stopped: Some(format!(
                    "another window is attached to the emulator at {}",
                    path.display()
                )),
                ..Status::default()
            },
            ..Published::default()
        };
        let mut w = BufWriter::new(&s);
        let _ = wire::write_message(&mut w, &wire::encode_published(&p));
        drop(w);
        let _ = s.shutdown(std::net::Shutdown::Both);
    }
}

/// What a session's last message had, to tell what is new.
struct Sent {
    seq: u64,
    frame: Option<Arc<Frame>>,
    metrics: Option<Arc<Metrics>>,
}

impl Sent {
    /// Nothing yet: the first message goes at once and has everything.
    fn nothing() -> Sent {
        Sent {
            seq: u64::MAX,
            frame: None,
            metrics: None,
        }
    }
}

/// `now` if it is not what was `sent`, which it then is.
fn news<T>(now: &Option<Arc<T>>, sent: &mut Option<Arc<T>>) -> Option<Arc<T>> {
    if now.is_none() || runner::same_arc(now, sent) {
        return None;
    }
    sent.clone_from(now);
    now.clone()
}

/// What to send of the emulation thread's snapshot: everything but a frame and monitors'
/// numbers `sent` before; the guest's MIDI is taken (as the window takes it in one process).
fn take_message(p: &mut Published, sent: &mut Sent) -> Published {
    sent.seq = p.seq;
    Published {
        seq: p.seq,
        frame: news(&p.frame, &mut sent.frame),
        te_pulses: p.te_pulses,
        leds: p.leds,
        status: p.status.clone(),
        midi_out: std::mem::take(&mut p.midi_out),
        usb_midi_out: std::mem::take(&mut p.usb_midi_out),
        audio: p.audio,
        metrics: news(&p.metrics, &mut sent.metrics),
        meter: std::mem::take(&mut p.meter),
        debug: p.debug.clone(),
        names: p.names.take(),
        storage: p.storage.take(),
    }
}

/// The window's [`Published`] while an emulator is started or attached again: empty, saying so.
fn restarting(shared: &Shared, what: &str) {
    shared.update(|p| {
        *p = Published {
            status: Status {
                message: what.to_string(),
                ..Status::default()
            },
            ..Published::default()
        };
    });
}

/// `args` running the board file at `board`: `--board` replaced, and `--fake`, `--flash X` and
/// `--bootloader X` taken out.
pub fn with_board(args: &[String], board: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--board" | "--flash" | "--bootloader" => {
                it.next();
            }
            "--fake" => {}
            _ => out.push(a.clone()),
        }
    }
    out.extend(["--board".to_string(), board.display().to_string()]);
    out
}

/// `args` with every `--flash X` and `--bootloader X` taken out and `boot` put at the end.
pub fn with_boot(args: &[String], boot: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--flash" || a == "--bootloader" {
            it.next();
        } else {
            out.push(a.clone());
        }
    }
    out.extend(boot.iter().cloned());
    out
}

/// The emulator process a window started ([`spawn_engine_from`]), with the window's two socket
/// threads ([`window_side`]); [`Spawned::restart`] starts it again with the same arguments.
pub struct Spawned {
    exe: PathBuf,
    args: Vec<String>,
    socket: PathBuf,
    child: Child,
    threads: Option<[JoinHandle<()>; 2]>,
}

impl Spawned {
    /// Start `exe` with `args` as the emulator on `socket`, its snapshots into `shared` and the
    /// window's commands from `rx`.
    pub fn start(
        exe: PathBuf,
        args: Vec<String>,
        socket: PathBuf,
        shared: &Arc<Shared>,
        rx: Receiver<Command>,
    ) -> io::Result<Spawned> {
        let (child, stream) = spawn_engine_from(&exe, &args, &socket)?;
        let threads = window_side(stream, shared.clone(), rx)?;
        Ok(Spawned {
            exe,
            args,
            socket,
            child,
            threads: Some(threads),
        })
    }

    /// Replace the boot source in the arguments the process is started with (`boot`, as
    /// `board::boot::BootSource::to_options` gives it: `--flash PATH` or `--bootloader PATH`); it
    /// applies from the next [`Spawned::restart`].
    pub fn set_boot(&mut self, boot: &[String]) {
        self.args = with_boot(&self.args, boot);
    }

    /// Run the board file at `board` from the next [`Spawned::restart`]: `--board` replaced,
    /// and `--fake`, `--flash` and `--bootloader` taken out (the Settings tab's board names its
    /// boot source itself).
    pub fn set_board(&mut self, board: &Path) {
        self.args = with_board(&self.args, board);
    }

    /// The emulator process's id.
    pub fn id(&self) -> u32 {
        self.child.id()
    }

    /// Whether the emulator process has ended (its socket closed, which its exit does too).
    ///
    /// Only the snapshot reader decides: it publishes why (`status.stopped`) before it finishes,
    /// so a window that sees the end also has the reason to show. The process's own exit status
    /// used to count as well, and a window could see the process gone a moment before the
    /// reader had read the closed socket and said why.
    pub fn ended(&self) -> bool {
        self.threads.as_ref().is_none_or(|t| t[1].is_finished())
    }

    /// Start the emulator again with the same arguments (a fast start applies as at the first
    /// start): an old process still running is told to quit, so that it saves what the unit
    /// wrote ([`crate::saves`]), and killed only when it does not within [`QUIT_WAIT`]; `link` is
    /// pointed at a new channel and `shared` emptied until the new process publishes.
    pub fn restart(&mut self, link: &CommandLink, shared: &Arc<Shared>) -> io::Result<()> {
        link.send(Command::Quit);
        // one whose socket is closed has saved, and is about to end if it has not
        let limit = if self.ended() {
            Duration::from_secs(2)
        } else {
            QUIT_WAIT
        };
        wait_or_kill(&mut self.child, limit);
        let (tx, rx) = channel();
        // the old writer's channel closes with its sender, so it ends
        link.replace(tx);
        for h in self.threads.take().into_iter().flatten() {
            let _ = h.join();
        }
        restarting(shared, "restarting the emulator");
        let (child, stream) = spawn_engine_from(&self.exe, &self.args, &self.socket)?;
        self.child = child;
        self.threads = Some(window_side(stream, shared.clone(), rx)?);
        Ok(())
    }

    /// Wait for the process and the socket threads to end (after [`Command::Quit`]). A process
    /// that has not ended within [`QUIT_WAIT`] is killed: one blocked in the system (opening an
    /// image while macOS waits for the user's answer to a folder-access prompt) never reads the
    /// Quit, and the window would otherwise never close.
    pub fn join(mut self) {
        if !wait_or_kill(&mut self.child, QUIT_WAIT) {
            eprintln!(
                "emu-xy-gui: the emulator process {} did not end within {} s of the quit; \
                 stopped it",
                self.child.id(),
                QUIT_WAIT.as_secs()
            );
        }
        for h in self.threads.take().into_iter().flatten() {
            let _ = h.join();
        }
    }
}

/// How long a quitting window waits for its emulator process before it kills it. A clean quit
/// (the code cache written, the process ended) takes well under a second, one that saves the
/// unit's storage a second or two; the rest is for a slow disk, since a save cut short is lost.
pub const QUIT_WAIT: Duration = Duration::from_secs(30);

/// Wait up to `limit` for `child` to end; past that, kill it and reap it. Whether it ended by
/// itself.
pub fn wait_or_kill(child: &mut Child, limit: Duration) -> bool {
    let t0 = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return true,
            Ok(None) if t0.elapsed() >= limit => break,
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    false
}

/// A window attached to a listening emulator (`--attach SOCKET`): the window's two socket
/// threads; [`Attached::restart`] attaches again.
pub struct Attached {
    path: PathBuf,
    threads: Option<[JoinHandle<()>; 2]>,
}

impl Attached {
    /// Connect to the emulator listening at `path`.
    pub fn connect(
        path: PathBuf,
        shared: &Arc<Shared>,
        rx: Receiver<Command>,
    ) -> io::Result<Attached> {
        let s = UnixStream::connect(&path)
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
        Ok(Attached {
            path,
            threads: Some(window_side(s, shared.clone(), rx)?),
        })
    }

    /// Whether the connection has ended (the emulator gone, or it refused this window).
    pub fn ended(&self) -> bool {
        self.threads.as_ref().is_none_or(|t| t[1].is_finished())
    }

    /// Connect again (an emulator listening at the same path): `link` is pointed at a new
    /// channel and `shared` emptied until the emulator publishes.
    pub fn restart(&mut self, link: &CommandLink, shared: &Arc<Shared>) -> io::Result<()> {
        let (tx, rx) = channel();
        link.replace(tx);
        for h in self.threads.take().into_iter().flatten() {
            let _ = h.join();
        }
        restarting(shared, "attaching again");
        let s = UnixStream::connect(&self.path)
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", self.path.display())))?;
        self.threads = Some(window_side(s, shared.clone(), rx)?);
        Ok(())
    }

    /// Wait for the socket threads (after [`Command::Detach`] or [`Command::Quit`]).
    pub fn join(mut self) {
        for h in self.threads.take().into_iter().flatten() {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// A process that ends is waited for; one that does not is killed at the limit.
    #[test]
    fn a_process_that_does_not_end_is_killed_at_the_limit() {
        let mut done = Process::new("true").spawn().unwrap();
        assert!(wait_or_kill(&mut done, Duration::from_secs(10)));
        let mut stuck = Process::new("sleep").arg("60").spawn().unwrap();
        let t0 = Instant::now();
        assert!(!wait_or_kill(&mut stuck, Duration::from_millis(200)));
        assert!(t0.elapsed() < Duration::from_secs(5));
        assert!(stuck.try_wait().unwrap().is_some(), "killed and reaped");
    }

    #[test]
    fn with_board_runs_the_settings_board() {
        let v = |x: &[&str]| x.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let args = v(&[
            "--fake",
            "--no-audio",
            "--bootloader",
            "x.ldr",
            "--board",
            "a.toml",
        ]);
        assert_eq!(
            with_board(&args, Path::new("/c/board.toml")),
            v(&["--no-audio", "--board", "/c/board.toml"])
        );
    }

    #[test]
    fn with_boot_replaces_the_boot_source_arguments() {
        let v = |x: &[&str]| x.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let args = v(&["--board", "b.toml", "--flash", "f.bin", "--no-audio"]);
        assert_eq!(
            with_boot(&args, &v(&["--bootloader", "x.ldr"])),
            v(&["--board", "b.toml", "--no-audio", "--bootloader", "x.ldr"])
        );
        assert_eq!(
            with_boot(
                &v(&["--bootloader", "a", "--bootloader", "b"]),
                &v(&["--flash", "c"])
            ),
            v(&["--flash", "c"])
        );
    }

    fn frame(v: u16) -> Arc<Frame> {
        Arc::new(Frame {
            width: 1,
            height: 1,
            pixels: vec![v],
            madctl: 0,
            display_on: true,
            sleeping: false,
            inverted: false,
            te_pulses: 0,
        })
    }

    #[test]
    fn what_is_new_goes_once_and_midi_is_taken() {
        let mut p = Published {
            frame: Some(frame(1)),
            metrics: Some(Arc::default()),
            midi_out: vec![vec![0x90, 1, 2]],
            ..Published::default()
        };
        let mut sent = Sent::nothing();
        let a = take_message(&mut p, &mut sent);
        assert_eq!(a.frame, Some(frame(1)));
        assert!(a.metrics.is_some());
        assert_eq!(a.midi_out, vec![vec![0x90, 1, 2]]);
        assert!(p.midi_out.is_empty());
        let b = take_message(&mut p, &mut sent);
        assert_eq!(b.frame, None);
        assert!(b.metrics.is_none());
        assert!(b.midi_out.is_empty());
        p.frame = Some(frame(2));
        assert_eq!(take_message(&mut p, &mut sent).frame, Some(frame(2)));
    }

    #[test]
    fn merging_keeps_the_last_frame_and_caps_midi() {
        let mut p = Published::default();
        merge(
            &mut p,
            Published {
                frame: Some(frame(5)),
                midi_out: vec![vec![1]; MIDI_CAP - 1],
                ..Published::default()
            },
        );
        merge(
            &mut p,
            Published {
                frame: None,
                midi_out: vec![vec![2]; 5],
                ..Published::default()
            },
        );
        assert_eq!(p.frame, Some(frame(5)));
        assert_eq!(p.midi_out.len(), MIDI_CAP);
        assert_eq!(p.midi_out.last(), Some(&vec![2]));
    }

    /// The meter is taken from the emulator's snapshot with each message and accumulated in
    /// the window's until the window takes it, so no peak is lost between two messages.
    #[test]
    fn the_meter_is_taken_and_accumulated() {
        use crate::meter::Meter;
        let loud = Meter {
            frames: 48,
            peak: [0.9, 0.1],
            scope: vec![[0.9, 0.1]],
            ..Meter::default()
        };
        let mut emu = Published {
            meter: loud.clone(),
            ..Published::default()
        };
        let mut sent = Sent::nothing();
        let a = take_message(&mut emu, &mut sent);
        assert_eq!(a.meter, loud);
        assert_eq!(emu.meter, Meter::default(), "taken");
        let mut win = Published::default();
        merge(&mut win, a);
        let quiet = Meter {
            frames: 48,
            peak: [0.1, 0.2],
            ..Meter::default()
        };
        merge(
            &mut win,
            Published {
                meter: quiet,
                ..Published::default()
            },
        );
        let m = &win.meter;
        assert_eq!(m.frames, 96);
        assert_eq!(m.peak, [0.9, 0.2]);
        assert_eq!(m.scope, vec![[0.9, 0.1]], "the last trace kept");
    }

    /// The two sides over a real socket pair: a command reaches the emulator's channel, a
    /// snapshot reaches the window, and the window's channel closing ends both.
    #[test]
    fn the_two_sides_talk_over_a_socket() {
        let (a, b) = UnixStream::pair().unwrap();
        let win_shared = Arc::new(Shared::default());
        let (win_tx, win_rx) = std::sync::mpsc::channel();
        let win = window_side(a, win_shared.clone(), win_rx).unwrap();

        let emu_shared = Arc::new(Shared::new(Published {
            frame: Some(frame(9)),
            ..Published::default()
        }));
        let (emu_tx, emu_rx) = std::sync::mpsc::channel::<Command>();
        // a stand-in emulation thread: ends on Quit, reporting what it got
        let got = Arc::new(Mutex::new(Vec::new()));
        let emu = {
            let got = got.clone();
            std::thread::spawn(move || {
                for c in emu_rx {
                    let q = c == Command::Quit;
                    got.lock().unwrap().push(c);
                    if q {
                        break;
                    }
                }
            })
        };
        let side = {
            let s = emu_shared.clone();
            std::thread::spawn(move || engine_side(b, s, emu_tx, &emu, || None).unwrap())
        };
        win_tx.send(Command::TogglePause).unwrap();
        let t0 = Instant::now();
        while win_shared.lock().unwrap().frame.is_none() {
            assert!(t0.elapsed() < Duration::from_secs(5), "no snapshot arrived");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(win_shared.lock().unwrap().frame, Some(frame(9)));
        win_tx.send(Command::Quit).unwrap();
        side.join().unwrap();
        for h in win {
            h.join().unwrap();
        }
        assert_eq!(*got.lock().unwrap(), [Command::TogglePause, Command::Quit]);
        assert!(win_shared.lock().unwrap().status.stopped.is_some());
    }

    /// An emulator process killed while it writes a snapshot leaves the window half a message:
    /// the window says it ended, as it does for a clean close.
    #[test]
    fn a_socket_closed_inside_a_message_is_the_emulator_ended() {
        use std::io::Write as _;
        let (a, mut b) = UnixStream::pair().unwrap();
        let shared = Arc::new(Shared::default());
        let (_tx, rx) = channel();
        let [_writer, reader] = window_side(a, shared.clone(), rx).unwrap();
        // a 100-byte message, of which only 10 bytes come
        b.write_all(&100u32.to_le_bytes()).unwrap();
        b.write_all(&[0; 10]).unwrap();
        drop(b);
        reader.join().unwrap();
        let why = shared.lock().unwrap().status.stopped.clone();
        assert_eq!(
            why.as_deref(),
            Some("the emulator process ended in the middle of a message")
        );
    }

    fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
        let t0 = Instant::now();
        while !f() {
            assert!(t0.elapsed() < Duration::from_secs(10), "{what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// A listening emulator serves windows one at a time: a window that detaches or goes away
    /// leaves the emulation thread running and the next one gets the frame at once; a window
    /// that comes while one is attached is told so; a Quit ends it all.
    #[test]
    fn a_listening_emulator_outlives_its_windows() {
        let path = std::env::temp_dir().join(format!("emu-xy-listen-{}.sock", std::process::id()));
        let listener = listen(&path).unwrap();
        let emu_shared = Arc::new(Shared::new(Published {
            frame: Some(frame(7)),
            ..Published::default()
        }));
        let (emu_tx, emu_rx) = channel::<Command>();
        let got = Arc::new(Mutex::new(Vec::new()));
        let emu = {
            let got = got.clone();
            std::thread::spawn(move || {
                for c in emu_rx {
                    let q = c == Command::Quit;
                    got.lock().unwrap().push(c);
                    if q {
                        break;
                    }
                }
            })
        };
        let server = {
            let (s, p) = (emu_shared.clone(), path.clone());
            std::thread::spawn(move || {
                serve_windows(listener, &p, s, emu_tx, &emu, || None).unwrap();
                emu.join().unwrap();
            })
        };
        // the first window: a frame, a command, then it detaches
        let shared1 = Arc::new(Shared::default());
        let (tx1, rx1) = channel();
        let a = Attached::connect(path.clone(), &shared1, rx1).unwrap();
        wait_for("the first window's frame", || {
            shared1.lock().unwrap().frame == Some(frame(7))
        });
        // a window that comes meanwhile is refused
        let shared_x = Arc::new(Shared::default());
        let (_tx_x, rx_x) = channel();
        let x = Attached::connect(path.clone(), &shared_x, rx_x).unwrap();
        wait_for("the refusal", || x.ended());
        let why = shared_x.lock().unwrap().status.stopped.clone().unwrap();
        assert!(why.contains("another window is attached"), "{why}");
        tx1.send(Command::TogglePause).unwrap();
        tx1.send(Command::Detach).unwrap();
        wait_for("the first window's end", || a.ended());
        a.join();
        // the emulation thread is still there; the second window gets the frame again at once
        let shared2 = Arc::new(Shared::default());
        let (tx2, rx2) = channel();
        let b = Attached::connect(path.clone(), &shared2, rx2).unwrap();
        wait_for("the second window's frame", || {
            shared2.lock().unwrap().frame == Some(frame(7))
        });
        // a window that dies (its socket closes without a Detach) leaves it running too
        drop(tx2);
        wait_for("the second window's end", || b.ended());
        b.join();
        let shared3 = Arc::new(Shared::default());
        let (tx3, rx3) = channel();
        let c = Attached::connect(path.clone(), &shared3, rx3).unwrap();
        wait_for("the third window's frame", || {
            shared3.lock().unwrap().frame.is_some()
        });
        tx3.send(Command::Quit).unwrap();
        server.join().unwrap();
        c.join();
        assert_eq!(*got.lock().unwrap(), [Command::TogglePause, Command::Quit]);
        let _ = std::fs::remove_file(&path);
    }
}
