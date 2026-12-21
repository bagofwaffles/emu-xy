//! GDB in the window (`emu-xy-gui --gdb PORT`, `docs/frontend.md` "GDB in the window"): the
//! GDB stub (`crates/gdb`, `docs/gdb.md`) served from the emulation thread, over TCP on
//! 127.0.0.1 only, while the window keeps drawing.
//!
//! One client at a time, and while it is attached it has the cores: the guest stops when it
//! connects, the window debugger's breakpoints and watchpoints are put aside (disarmed) and come
//! back when it detaches, and the window's run control (pause, continue, step, breakpoints) is
//! GDB's: the panel's pause becomes an interrupt GDB sees (`T02`), its other run commands are
//! refused with a message. That is the simpler of the two correct arrangements (one owner of the
//! cores at a time, nothing to reconcile); the panel still shows everything (registers, code,
//! memory, the call stack, GDB's breakpoints and watchpoints, where a core stopped), and the
//! device's keys, knobs and MIDI still reach the guest.
//!
//! The stub runs the guest through [`WindowTarget`]: a continue is the emulation thread's own
//! loop, one paced slice at a time with the audio, the inputs, the publishing and the commands
//! as without GDB ([`crate::runner::Driver::run_paced`]); a breakpoint or watchpoint is the
//! platform's (`Platform::set_breakpoints`, `Platform::set_watchpoints`), so a stop is the
//! platform's own and the panel shows it. A step is `Platform::step_instruction` (the other core
//! takes the turns the uninterrupted schedule gives it, `docs/gdb.md`). While GDB holds the guest
//! stopped the stub waits for its next packet a publish interval at a time and, between waits,
//! publishes and takes the window's commands (`gdb::Target::idle`).
//!
//! Nothing here runs without `--gdb`: no listener, nothing polled.

use std::io;
use std::net::{SocketAddr, TcpListener};

use bus::{CoreId, CoreState, Machine};
use cpu_api::{AccessKind, Bus, BusFault, Cpu, Exit, TrapSlot, Traps, WatchHit, Watches, Width};
use gdb::transport::TcpTransport;
use gdb::{Resumed, Reversed, Session, Stub, Target, Transport};

use crate::platform::Platform;
use crate::runner::Driver;

/// The GDB server's listening socket: 127.0.0.1 only (anyone who can reach it can read and
/// write the guest's memory).
#[derive(Debug)]
pub struct GdbListener {
    l: TcpListener,
}

impl GdbListener {
    /// Listen on 127.0.0.1:`port` (0: a free port, see [`GdbListener::local_addr`]).
    pub fn bind(port: u16) -> io::Result<GdbListener> {
        let l = TcpListener::bind(("127.0.0.1", port))?;
        l.set_nonblocking(true)?;
        Ok(GdbListener { l })
    }

    /// Where it listens.
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.l.local_addr()
    }

    /// A client that connected since the last call, with its address; never waits.
    pub fn accept(&mut self) -> Option<(TcpTransport, String)> {
        let (s, peer) = match self.l.accept() {
            Ok(c) => c,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return None,
            Err(e) => {
                eprintln!("emu-xy-gui: GDB server: {e}");
                return None;
            }
        };
        // the accepted socket may inherit the listener's non-blocking mode
        let io = s
            .set_nonblocking(false)
            .and_then(|()| TcpTransport::from_stream(s));
        match io {
            Ok(io) => Some((io, peer.to_string())),
            Err(e) => {
                eprintln!("emu-xy-gui: GDB server: {peer}: {e}");
                None
            }
        }
    }
}

/// Serve one connected client to its end (detach, kill, a closed connection, or the window
/// quitting): attach, the stub's session, detach.
pub(crate) fn session<P: Platform>(d: &mut Driver<P>, mut io: TcpTransport, peer: String) {
    if let Err(e) = attach(d, &peer) {
        eprintln!("emu-xy-gui: GDB {peer} refused: {e}");
        return;
    }
    eprintln!("emu-xy-gui: GDB attached from {peer}");
    let mut stub = Stub::new();
    let how = match serve(d, &mut stub, &mut io) {
        Ok(Session::Detached) => "detached".to_string(),
        Ok(Session::Killed) => "killed (the emulator runs on)".to_string(),
        Ok(Session::Closed) => "the emulator is closing".to_string(),
        Ok(Session::InputEnd) => "connection closed".to_string(),
        Err(e) => format!("connection lost ({e})"),
    };
    eprintln!("emu-xy-gui: GDB {peer}: {how}");
    end(d, &mut stub, &how);
}

/// A client at `peer` takes the cores (`runner::Engine::gdb_attach`); refused on a platform
/// without a machine.
pub fn attach<P: Platform>(d: &mut Driver<P>, peer: &str) -> Result<(), String> {
    d.eng.gdb_attach(peer)?;
    d.standing();
    d.publish(None);
    Ok(())
}

/// Run `stub` against the window's guest until its input ends or the session does
/// ([`gdb::Stub::serve`]).
pub fn serve<P: Platform>(
    d: &mut Driver<P>,
    stub: &mut Stub,
    io: &mut dyn Transport,
) -> io::Result<Session> {
    let mut t = WindowTarget { d, watch: None };
    stub.serve(&mut t, io)
}

/// The client is gone (`how`): the stub's breakpoints and watchpoints removed, the window's
/// back, the guest running on.
pub fn end<P: Platform>(d: &mut Driver<P>, stub: &mut Stub, how: &str) {
    {
        let mut t = WindowTarget { d, watch: None };
        stub.release(&mut t);
    }
    d.eng.gdb_detach(how);
    d.standing();
    d.publish(None);
}

/// The window's guest as the stub's target.
pub struct WindowTarget<'a, P: Platform> {
    d: &'a mut Driver<P>,
    /// A watchpoint stop the platform reported, for the stub's `take_watch_hit`.
    watch: Option<(usize, WatchHit)>,
}

fn id(t: usize) -> CoreId {
    CoreId(t as u8)
}

impl<P: Platform> WindowTarget<'_, P> {
    fn m(&self) -> &Machine {
        self.d
            .eng
            .platform()
            .machine()
            .expect("GDB attaches only to a platform with a machine")
    }

    fn m_mut(&mut self) -> &mut Machine {
        self.d
            .eng
            .platform_mut()
            .machine_mut()
            .expect("GDB attaches only to a platform with a machine")
    }

    /// A core that halted (the platform stopped on it), else nothing left to run.
    fn halted(&self) -> Resumed {
        let m = self.m();
        (0..m.core_count())
            .find_map(|c| match m.core_state(id(c)) {
                CoreState::Halted(exit) => Some(Resumed::Stopped { thread: c, exit }),
                _ => None,
            })
            .unwrap_or(Resumed::Stuck)
    }

    /// A watchpoint stop of the platform's, kept for `take_watch_hit`.
    fn watch_stop(&mut self, w: crate::debug::WatchStop) -> Resumed {
        let width = match w.bytes {
            1 => Width::B1,
            2 => Width::B2,
            8 => Width::B8,
            _ => Width::B4,
        };
        let hit = WatchHit {
            pc: w.pc,
            addr: w.addr,
            width,
            kind: if w.store {
                AccessKind::Store
            } else {
                AccessKind::Load
            },
            old: w.old,
            value: w.value,
        };
        self.watch = Some((usize::from(w.core), hit));
        Resumed::Stopped {
            thread: usize::from(w.core),
            exit: Exit::Breakpoint(w.at),
        }
    }

    /// Where a reverse execution left the guest, for the stub: the stop the engine landed on
    /// (`step`: the core stepped back), the platform's stop, or the history's beginning.
    fn reversed(&mut self, moved: bool, step: Option<usize>) -> Reversed {
        let s = &self.d.eng.status;
        if s.stopped.is_some() {
            return match self.halted() {
                Resumed::Stopped { thread, exit } => Reversed::Stopped { thread, exit },
                _ => Reversed::Begin,
            };
        }
        if !moved {
            // GDB says only that its history ends here
            eprintln!("emu-xy-gui: GDB: {}", s.message);
            return Reversed::Begin;
        }
        if let Some(t) = step {
            return Reversed::Stopped {
                thread: t,
                exit: Exit::Budget,
            };
        }
        if let Some((c, pc)) = s.hit {
            return Reversed::Stopped {
                thread: usize::from(c),
                exit: Exit::Breakpoint(pc),
            };
        }
        match s.watch_hit {
            Some(w) => match self.watch_stop(w) {
                Resumed::Stopped { thread, exit } => Reversed::Stopped { thread, exit },
                _ => Reversed::Begin,
            },
            None => Reversed::Begin,
        }
    }

    /// One instruction of core `t` (`Platform::step_instruction`) and how it ended.
    fn step_once(&mut self, t: usize) -> Resumed {
        let eng = &mut self.d.eng;
        eng.status.paused = true;
        eng.status.hit = None;
        eng.status.watch_hit = None;
        let r = eng.step_instruction(t, false);
        eng.status.guest_ns = eng.platform().guest_ns();
        match r {
            Ok(None) => match eng.platform_mut().take_watch() {
                Some(w) => {
                    eng.status.watch_hit = Some(w);
                    eng.status.message = crate::runner::watch_text(&w);
                    self.watch_stop(w)
                }
                None => {
                    eng.status.message = format!("GDB: stepped core {t}");
                    Resumed::Stopped {
                        thread: t,
                        exit: Exit::Budget,
                    }
                }
            },
            Ok(Some((c, pc))) => {
                eng.status.hit = Some((c as u8, pc));
                Resumed::Stopped {
                    thread: c,
                    exit: Exit::Breakpoint(pc),
                }
            }
            Err(e) => {
                eng.status.message = format!("GDB step: {e}");
                self.halted()
            }
        }
    }

    /// One pass of a continue: the window's commands, then one paced slice and how it ended.
    fn run_once(&mut self) -> Resumed {
        let d = &mut *self.d;
        if !d.take_commands() {
            d.quit = true;
            return Resumed::Interrupted;
        }
        if d.eng.take_gdb_pause() {
            return Resumed::Interrupted;
        }
        if d.eng.status.stopped.is_some() {
            return self.halted();
        }
        let s = &mut d.eng.status;
        s.paused = false;
        s.hit = None;
        s.watch_hit = None;
        if !d.run_paced() {
            return Resumed::Running;
        }
        let s = &d.eng.status;
        if s.stopped.is_some() {
            return self.halted();
        }
        if let Some((c, pc)) = s.hit {
            return Resumed::Stopped {
                thread: usize::from(c),
                exit: Exit::Breakpoint(pc),
            };
        }
        if let Some(w) = s.watch_hit {
            return self.watch_stop(w);
        }
        Resumed::Running
    }
}

impl<P: Platform> Target for WindowTarget<'_, P> {
    fn threads(&self) -> usize {
        self.m().core_count()
    }
    fn cpu(&self, t: usize) -> &dyn Cpu {
        self.m().cpu(id(t))
    }
    fn cpu_mut(&mut self, t: usize) -> &mut dyn Cpu {
        // GDB may write registers: the rewind log cannot replay that (`crate::rewind`)
        self.d.eng.rewind_close();
        self.m_mut().cpu_mut(id(t))
    }
    fn read(&mut self, t: usize, addr: u32, width: Width) -> Result<u64, BusFault> {
        self.m_mut()
            .with_bus(id(t), |b| b.read_untraced(addr, width))
    }
    fn write(&mut self, t: usize, addr: u32, width: Width, value: u64) -> Result<(), BusFault> {
        self.d.eng.rewind_close();
        self.m_mut()
            .with_bus(id(t), |b| b.write_untraced(addr, width, value))
    }

    fn step(&mut self, t: usize) -> Resumed {
        let r = self.step_once(t);
        self.d.publish(None);
        r
    }

    fn resume(&mut self) -> Resumed {
        let r = self.run_once();
        if r != Resumed::Running {
            // the window shows the stop before GDB hears of it
            self.d.eng.status.paused = true;
            self.d.standing();
            self.d.publish(None);
        }
        r
    }

    /// Not [`WindowTarget::cpu_mut`]: a breakpoint lifted for a step changes nothing the guest
    /// does, so the rewind log goes on.
    fn lift_breakpoints(&mut self, t: usize, traps: Traps) {
        self.m_mut()
            .cpu_mut(id(t))
            .set_traps(TrapSlot::Debug, traps);
    }

    fn set_breakpoints(&mut self, addrs: &[u32]) -> bool {
        self.d.eng.gdb_set_breakpoints(addrs)
    }

    fn set_watches(&mut self, w: &Watches) -> bool {
        let list: Vec<(u32, u32, bool, bool)> = w
            .ranges()
            .iter()
            .map(|r| (r.start, r.len, r.load, r.store))
            .collect();
        self.watch = None;
        self.d.eng.gdb_set_watches(&list)
    }

    fn take_watch_hit(&mut self, t: usize) -> Option<WatchHit> {
        match self.watch {
            Some((c, h)) if c == t => {
                self.watch = None;
                Some(h)
            }
            _ => None,
        }
    }

    fn reverses(&self) -> bool {
        self.d.eng.rewind().is_some()
    }

    fn reverse_continue(&mut self) -> Option<Reversed> {
        self.d.eng.rewind()?;
        self.watch = None;
        let moved = self.d.eng.reverse_continue(true);
        let r = self.reversed(moved, None);
        self.d.publish(None);
        Some(r)
    }

    fn reverse_step(&mut self, t: usize) -> Option<Reversed> {
        self.d.eng.rewind()?;
        self.watch = None;
        let moved = self.d.eng.reverse_step(t);
        let r = self.reversed(moved, Some(t));
        self.d.publish(None);
        Some(r)
    }

    fn idle_every(&self) -> Option<std::time::Duration> {
        Some(self.d.publish_every)
    }

    fn idle(&mut self) -> bool {
        let d = &mut *self.d;
        if d.quit || !d.take_commands() {
            d.quit = true;
            return false;
        }
        // the window's pause while stopped: nothing to stop
        d.eng.take_gdb_pause();
        d.eng.status.paused = true;
        d.standing();
        d.publish(None);
        true
    }
}
