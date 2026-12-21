//! The protocol engine: packets in, replies out, the target driven in between. All-stop mode
//! only: when one core stops, every core is stopped (a [`Target::resume`] slice never leaves a
//! core running behind the stub's back).
//!
//! Breakpoints (`Z0`, `Z1`) never patch memory, so `m` always shows the program's own bytes.
//! They are enforced through the core's trap slots (`Cpu::set_traps`): at every `Z`/`z` the
//! stub puts the exact set of breakpoint addresses in `TrapSlot::Debug` on every core, and
//! leaves it there across stops; a slot owned by someone else (the ROM model's
//! `TrapSlot::Rom`) is never touched. To leave a breakpoint a core is sitting on, that one
//! address is lifted from the core's slot for one step and put back. `D` and `k` empty the
//! slot. A core whose `set_traps` answers `false` is continued by single steps with the PC
//! compared before each one. `Z1` is limited to six addresses, the number of instruction
//! watchpoints the Blackfin+ watchpoint unit has (PRM ch. 9, Debug, "Watchpoint Unit":
//! WPIA[5:0], p. 9-1); `Z0` is unlimited.
//!
//! Watchpoints (`Z2` write, `Z3` read, `Z4` access; GDB manual, "Remote Protocol", "Packets":
//! `z type,addr,kind`, where for a watchpoint `kind` is the length in bytes) are every core's
//! `Cpu::set_watches` (`cpu_api::watch`): after an instruction whose data load or store touched
//! a watched range the core stops before the next instruction, which it has not executed, and
//! the stub reports the access as `watch:ADDR;`, `rwatch:ADDR;` or `awatch:ADDR;` in the `T05`
//! stop reply (GDB manual, "Stop Reply Packets"), ADDR the first watched byte the access
//! touched. At most [`WATCHPOINTS`]; a target whose cores take none gets the empty reply, which
//! makes GDB fall back to its own (single-stepping) watchpoints.

use std::collections::{BTreeSet, VecDeque};
use std::io;

use cpu_api::{AccessKind, ExcCause, Exit, HaltReason, Traps, WatchRange, Watches, Width};

use crate::packet::{frame, from_hex, parse_num, to_hex, Decoder, Event, INTERRUPT};
use crate::regs::Layout;
use crate::target::{Resumed, Reversed, Target};
use crate::transport::{Transport, Waited};

/// Instruction watchpoints of the Blackfin+ watchpoint unit (PRM p. 9-1).
pub const HW_BREAKPOINTS: usize = 6;

/// Data watchpoints the stub holds at most (`Z2`-`Z4`). Not the hardware's two WPDA registers
/// (PRM p. 9-1): the emulator's watches are the core's own (`Cpu::set_watches`), as many as the
/// window's debugger gives a core.
pub const WATCHPOINTS: usize = 16;

/// A watchpoint's type as `Z` numbers it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum WatchKind {
    /// `Z2`: stores.
    Write,
    /// `Z3`: loads.
    Read,
    /// `Z4`: either.
    Access,
}

impl WatchKind {
    /// The stop reply's field name (GDB manual, "Stop Reply Packets").
    pub fn reason(self) -> &'static str {
        match self {
            WatchKind::Write => "watch",
            WatchKind::Read => "rwatch",
            WatchKind::Access => "awatch",
        }
    }

    /// Whether a store (`true`) or a load trips it.
    pub fn takes(self, store: bool) -> bool {
        match self {
            WatchKind::Write => store,
            WatchKind::Read => !store,
            WatchKind::Access => true,
        }
    }
}

/// One `Z2`/`Z3`/`Z4`: `[addr, addr + len)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Watchpoint {
    pub kind: WatchKind,
    pub addr: u32,
    pub len: u32,
}

/// Largest `m` read served in one reply, bytes (half the advertised packet size, less room).
const MAX_READ: u64 = 0x7f0;

/// Signal numbers on the wire (GDB's own numbering, `include/gdb/signals.def`).
const SIGINT: u8 = 2;
const SIGILL: u8 = 4;
const SIGTRAP: u8 = 5;
const SIGABRT: u8 = 6;
const SIGBUS: u8 = 10;
const SIGSEGV: u8 = 11;

/// Why [`Stub::serve`] returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Session {
    /// The transport has no more input (an in-memory script is used up, or the peer closed).
    InputEnd,
    /// `D`: the client detached; breakpoints are removed and the target is untouched.
    Detached,
    /// `k` or `vKill`: the client asked for the session to end.
    Killed,
    /// The target ended the session ([`Target::idle`] returned false, its owner is closing);
    /// breakpoints and watchpoints are removed as at `D`.
    Closed,
}

/// The next byte for [`Stub::serve`], or why there is none.
enum Next {
    Byte(u8),
    End(Session),
}

enum Act {
    Reply(Vec<u8>),
    End(Session),
}

fn reply(s: impl Into<String>) -> Act {
    Act::Reply(s.into().into_bytes())
}

/// A thread selector from `H`, `T`, `vCont`: `-1` all, `0` any, else a 1-based thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tid {
    All,
    Any,
    One(usize),
}

fn parse_tid(s: &[u8]) -> Option<Tid> {
    match s {
        b"-1" => Some(Tid::All),
        b"0" => Some(Tid::Any),
        _ => match parse_num(s)? {
            0 => None,
            n => Some(Tid::One(n as usize - 1)),
        },
    }
}

/// The stub's state across packets.
#[derive(Debug, Default)]
pub struct Stub {
    dec: Decoder,
    no_ack: bool,
    /// The client's register numbering, by its `qSupported`.
    layout: Layout,
    last: Vec<u8>,
    g_thread: usize,
    c_thread: Option<usize>,
    sw: BTreeSet<u32>,
    hw: BTreeSet<u32>,
    watches: BTreeSet<Watchpoint>,
    last_stop: Option<String>,
    pending: VecDeque<u8>,
}

impl Stub {
    /// A stub with no breakpoints, thread 1 selected, acknowledgements on.
    pub fn new() -> Stub {
        Stub::default()
    }

    /// Software breakpoints set (`Z0`).
    pub fn sw_breakpoints(&self) -> &BTreeSet<u32> {
        &self.sw
    }

    /// Every breakpoint set (`Z0` and `Z1`), sorted.
    pub fn breakpoints(&self) -> Vec<u32> {
        self.sw.union(&self.hw).copied().collect()
    }

    /// Watchpoints set (`Z2`-`Z4`).
    pub fn watchpoints(&self) -> &BTreeSet<Watchpoint> {
        &self.watches
    }

    /// Remove every breakpoint and watchpoint from the target, as `D` does, without a reply:
    /// for an owner whose client went away without detaching.
    pub fn release(&mut self, t: &mut dyn Target) {
        self.detach(t);
    }

    /// Process input until the transport runs dry or the client ends the session. Running the
    /// target (`c`, `s`, `vCont`) happens inside this call; the interrupt byte stops it.
    pub fn serve(&mut self, t: &mut dyn Target, io: &mut dyn Transport) -> io::Result<Session> {
        loop {
            let b = match self.pending.pop_front() {
                Some(b) => b,
                None => match self.next_byte(t, io)? {
                    Next::Byte(b) => b,
                    Next::End(s) => return Ok(s),
                },
            };
            let Some(ev) = self.dec.feed(b) else {
                continue;
            };
            match ev {
                // An interrupt while stopped has nothing to stop.
                Event::Ack | Event::Interrupt => {}
                Event::Nack => {
                    if !self.last.is_empty() {
                        io.write(&self.last)?;
                    }
                }
                Event::BadChecksum => {
                    if !self.no_ack {
                        io.write(b"-")?;
                    }
                }
                Event::Packet(p) => {
                    if !self.no_ack {
                        io.write(b"+")?;
                    }
                    match self.handle(t, io, &p)? {
                        Act::Reply(r) => self.send(io, &r)?,
                        Act::End(s) => return Ok(s),
                    }
                    if p == b"QStartNoAckMode" {
                        self.no_ack = true;
                    }
                }
            }
        }
    }

    /// Wait for the client's next byte; a target with something to do meanwhile
    /// ([`Target::idle_every`]) is called between waits.
    fn next_byte(&mut self, t: &mut dyn Target, io: &mut dyn Transport) -> io::Result<Next> {
        let Some(every) = t.idle_every() else {
            return Ok(match io.read()? {
                Some(b) => Next::Byte(b),
                None => Next::End(Session::InputEnd),
            });
        };
        loop {
            match io.wait(every)? {
                Waited::Byte(b) => return Ok(Next::Byte(b)),
                Waited::Closed => return Ok(Next::End(Session::InputEnd)),
                Waited::Nothing => {
                    if !t.idle() {
                        self.detach(t);
                        return Ok(Next::End(Session::Closed));
                    }
                }
            }
        }
    }

    fn send(&mut self, io: &mut dyn Transport, payload: &[u8]) -> io::Result<()> {
        self.last = frame(payload);
        io.write(&self.last)
    }

    fn handle(&mut self, t: &mut dyn Target, io: &mut dyn Transport, p: &[u8]) -> io::Result<Act> {
        let Some((&cmd, rest)) = p.split_first() else {
            return Ok(reply(""));
        };
        let n = t.threads();
        Ok(match cmd {
            b'?' => reply(
                self.last_stop
                    .clone()
                    .unwrap_or_else(|| format!("T{SIGTRAP:02x}thread:{:x};", self.g_thread + 1)),
            ),
            b'g' => reply(to_hex(&self.layout.all(t.cpu(self.g_thread).regs()))),
            b'G' => match from_hex(rest) {
                Some(b) if self.layout.set_all(t.cpu_mut(self.g_thread).regs_mut(), &b) => {
                    reply("OK")
                }
                _ => reply("E01"),
            },
            b'p' => match parse_num(rest)
                .and_then(|r| self.layout.get(t.cpu(self.g_thread).regs(), r as usize))
            {
                Some(b) => reply(to_hex(&b)),
                None => reply("E01"),
            },
            b'P' => {
                let ok = split2(rest, b'=').and_then(|(r, v)| {
                    let v = from_hex(v)?;
                    let r = parse_num(r)? as usize;
                    self.layout
                        .set(t.cpu_mut(self.g_thread).regs_mut(), r, &v)
                        .then_some(())
                });
                reply(if ok.is_some() { "OK" } else { "E01" })
            }
            b'm' => {
                match split2(rest, b',').and_then(|(a, l)| Some((parse_num(a)?, parse_num(l)?))) {
                    Some((a, l)) => {
                        let data = read_mem(t, self.g_thread, a as u32, l.min(MAX_READ));
                        if data.is_empty() && l > 0 {
                            reply("E14")
                        } else {
                            reply(to_hex(&data))
                        }
                    }
                    None => reply("E01"),
                }
            }
            b'M' => {
                let parsed = split2(rest, b':').and_then(|(al, d)| {
                    let (a, l) = split2(al, b',')?;
                    let d = from_hex(d)?;
                    (parse_num(l)? == d.len() as u64).then_some((parse_num(a)? as u32, d))
                });
                match parsed {
                    Some((a, d)) => {
                        let ok = write_mem(t, self.g_thread, a, &d);
                        for th in 0..n {
                            t.cpu_mut(th).invalidate(a, a.wrapping_add(d.len() as u32));
                        }
                        reply(if ok { "OK" } else { "E14" })
                    }
                    None => reply("E01"),
                }
            }
            b'Z' | b'z' => self.breakpoint(t, cmd == b'Z', rest),
            // reverse execution (GDB manual, "Packets": `bc`, `bs`)
            b'b' => match rest {
                b"c" => reply(self.reverse(t, None)),
                b"s" => {
                    let th = self.c_thread.unwrap_or(self.g_thread);
                    reply(self.reverse(t, Some(th)))
                }
                _ => reply(""),
            },
            b'c' | b'C' => {
                if let Some(a) = resume_addr(cmd, rest) {
                    let th = self.c_thread.unwrap_or(self.g_thread);
                    t.cpu_mut(th).regs_mut().pc = a;
                }
                reply(self.cont(t, io)?)
            }
            b's' | b'S' => {
                let th = self.c_thread.unwrap_or(self.g_thread);
                if let Some(a) = resume_addr(cmd, rest) {
                    t.cpu_mut(th).regs_mut().pc = a;
                }
                reply(self.step(t, th))
            }
            b'H' => match rest.split_first().map(|(&op, id)| (op, parse_tid(id))) {
                Some((op, Some(id))) if valid(id, n) => {
                    let th = match id {
                        Tid::One(th) => Some(th),
                        _ => None,
                    };
                    if op == b'g' {
                        self.g_thread = th.unwrap_or(self.g_thread);
                    } else {
                        self.c_thread = th;
                    }
                    reply("OK")
                }
                _ => reply("E01"),
            },
            b'T' => match parse_tid(rest) {
                Some(Tid::One(th)) if th < n => reply("OK"),
                _ => reply("E01"),
            },
            b'D' => {
                self.detach(t);
                self.send(io, b"OK")?;
                Act::End(Session::Detached)
            }
            b'k' => {
                self.detach(t);
                Act::End(Session::Killed)
            }
            b'q' | b'Q' | b'v' => self.query(t, io, p)?,
            _ => reply(""),
        })
    }

    fn query(&mut self, t: &mut dyn Target, io: &mut dyn Transport, p: &[u8]) -> io::Result<Act> {
        let n = t.threads();
        let s = String::from_utf8_lossy(p);
        Ok(if s.starts_with("qSupported") {
            self.layout = Layout::of_client(&s);
            let reverse = if t.reverses() {
                ";ReverseContinue+;ReverseStep+"
            } else {
                ""
            };
            reply(format!(
                "PacketSize=1000;qXfer:features:read+;QStartNoAckMode+;swbreak+;hwbreak+;\
                 vContSupported+{reverse}"
            ))
        } else if s == "QStartNoAckMode" {
            reply("OK")
        } else if let Some(args) = s.strip_prefix("qXfer:features:read:") {
            match args.split_once(':') {
                Some(("target.xml", range)) => match xfer_range(range) {
                    Some((off, len)) => {
                        Act::Reply(xfer(self.layout.target_xml().as_bytes(), off, len))
                    }
                    None => reply("E01"),
                },
                _ => reply("E00"),
            }
        } else if s == "qfThreadInfo" {
            let ids: Vec<String> = (1..=n).map(|i| format!("{i:x}")).collect();
            reply(format!("m{}", ids.join(",")))
        } else if s == "qsThreadInfo" {
            reply("l")
        } else if s == "qC" {
            reply(format!("QC{:x}", self.g_thread + 1))
        } else if s.starts_with("qAttached") {
            reply("1")
        } else if let Some(id) = s.strip_prefix("qThreadExtraInfo,") {
            match parse_tid(id.as_bytes()) {
                Some(Tid::One(th)) if th < n => reply(to_hex(format!("core {th}").as_bytes())),
                _ => reply("E01"),
            }
        } else if s.starts_with("qSymbol") {
            reply("OK")
        } else if s == "vCont?" {
            reply("vCont;c;C;s;S")
        } else if let Some(acts) = s.strip_prefix("vCont;") {
            match self.vcont(acts, n) {
                Some(Some(th)) => reply(self.step(t, th)),
                Some(None) => reply(self.cont(t, io)?),
                None => reply("E01"),
            }
        } else if s.starts_with("vKill") {
            self.detach(t);
            self.send(io, b"OK")?;
            Act::End(Session::Killed)
        } else {
            reply("")
        })
    }

    /// `vCont` actions: `Some(Some(th))` to step `th` alone, `Some(None)` to continue all.
    /// A step action for one thread wins (the others stay stopped, which keeps a step
    /// deterministic); otherwise any continue resumes every core.
    fn vcont(&self, acts: &str, n: usize) -> Option<Option<usize>> {
        let mut step = None;
        let mut cont = false;
        for a in acts.split(';') {
            let (act, id) = match a.split_once(':') {
                Some((act, id)) => (act, Some(parse_tid(id.as_bytes())?)),
                None => (a, None),
            };
            let th = match id {
                Some(Tid::One(th)) if th < n => th,
                Some(Tid::One(_)) => return None,
                _ => self.c_thread.unwrap_or(self.g_thread),
            };
            match act.as_bytes().first()? {
                b's' | b'S' => step = step.or(Some(th)),
                b'c' | b'C' => cont = true,
                _ => return None,
            }
        }
        match (step, cont) {
            (Some(th), _) => Some(Some(th)),
            (None, true) => Some(None),
            (None, false) => None,
        }
    }

    fn breakpoint(&mut self, t: &mut dyn Target, insert: bool, rest: &[u8]) -> Act {
        let mut f = rest.split(|&b| b == b',');
        let (Some(ty), Some(addr)) = (f.next(), f.next().and_then(parse_num)) else {
            return reply("E01");
        };
        let addr = addr as u32;
        let wkind = match ty {
            b"2" => Some(WatchKind::Write),
            b"3" => Some(WatchKind::Read),
            b"4" => Some(WatchKind::Access),
            _ => None,
        };
        if let Some(kind) = wkind {
            // a watchpoint's `kind` is its length in bytes
            let len = f.next().and_then(parse_num).unwrap_or(1);
            let w = Watchpoint {
                kind,
                addr,
                len: len.clamp(1, u64::from(u32::MAX)) as u32,
            };
            return self.watchpoint(t, insert, w);
        }
        let set = match ty {
            b"0" => &mut self.sw,
            b"1" => &mut self.hw,
            _ => return reply(""),
        };
        if !insert {
            set.remove(&addr);
        } else if ty == b"1" && set.len() >= HW_BREAKPOINTS && !set.contains(&addr) {
            return reply("E28"); // ENOSPC: every WPIA register is in use
        } else {
            set.insert(addr);
        }
        self.arm(t);
        reply("OK")
    }

    fn watchpoint(&mut self, t: &mut dyn Target, insert: bool, w: Watchpoint) -> Act {
        if !insert {
            if self.watches.remove(&w) {
                self.arm_watches(t);
            }
            return reply("OK");
        }
        if self.watches.contains(&w) {
            return reply("OK");
        }
        if self.watches.len() >= WATCHPOINTS {
            return reply("E28"); // ENOSPC
        }
        self.watches.insert(w);
        if !self.arm_watches(t) {
            // the cores take none: GDB uses its own watchpoints instead
            self.watches.remove(&w);
            self.arm_watches(t);
            return reply("");
        }
        reply("OK")
    }

    /// Every watchpoint on every core; whether every core took them.
    fn arm_watches(&self, t: &mut dyn Target) -> bool {
        let w = Watches::new(self.watches.iter().map(|w| WatchRange {
            start: w.addr,
            len: w.len,
            load: w.kind != WatchKind::Write,
            store: w.kind != WatchKind::Read,
        }));
        t.set_watches(&w)
    }

    /// A watched access any core made (thread `first` asked first): its stop reply. The access
    /// is matched to the watchpoint it touched (a store to a `Z2` before a `Z4`, a load to a
    /// `Z3` before a `Z4`); the address reported is the first watched byte it touched.
    fn watch_stop(&mut self, t: &mut dyn Target, first: usize) -> Option<String> {
        if self.watches.is_empty() {
            return None;
        }
        let n = t.threads();
        let (th, h) = std::iter::once(first)
            .chain((0..n).filter(|&c| c != first))
            .find_map(|c| t.take_watch_hit(c).map(|h| (c, h)))?;
        let store = h.kind == AccessKind::Store;
        let (a0, a1) = (
            u64::from(h.addr),
            u64::from(h.addr) + u64::from(h.width.bytes()),
        );
        let w = self
            .watches
            .iter()
            .filter(|w| w.kind.takes(store))
            .filter(|w| {
                let (w0, w1) = (u64::from(w.addr), u64::from(w.addr) + u64::from(w.len));
                a0 < w1 && w0 < a1
            })
            .min_by_key(|w| w.kind == WatchKind::Access)
            .copied()?;
        let addr = h.addr.max(w.addr);
        let mut s = self.stop(th, SIGTRAP, None);
        s.push_str(&format!("{}:{addr:x};", w.kind.reason()));
        self.last_stop = Some(s.clone());
        Some(s)
    }

    fn kind(&self, pc: u32) -> Option<&'static str> {
        if self.sw.contains(&pc) {
            Some("swbreak")
        } else if self.hw.contains(&pc) {
            Some("hwbreak")
        } else {
            None
        }
    }

    /// Every breakpoint address, except `skip`, as one exact trap set.
    fn traps(&self, skip: Option<u32>) -> Traps {
        Traps::addrs(
            self.sw
                .union(&self.hw)
                .copied()
                .filter(|&a| Some(a) != skip),
        )
    }

    /// Arm every breakpoint in every core's `TrapSlot::Debug` ([`Target::set_breakpoints`]);
    /// whether every core took them.
    fn arm(&self, t: &mut dyn Target) -> bool {
        t.set_breakpoints(&self.breakpoints())
    }

    fn detach(&mut self, t: &mut dyn Target) {
        self.sw.clear();
        self.hw.clear();
        self.arm(t);
        if !self.watches.is_empty() {
            self.watches.clear();
            self.arm_watches(t);
        }
    }

    /// Whether the client sent the interrupt byte; other bytes wait for the next packet.
    fn interrupted(&mut self, io: &mut dyn Transport) -> io::Result<bool> {
        while let Some(b) = io.try_read()? {
            if b == INTERRUPT && self.dec.idle() {
                return Ok(true);
            }
            self.pending.push_back(b);
        }
        Ok(false)
    }

    fn stop(&mut self, th: usize, sig: u8, kind: Option<&str>) -> String {
        let mut s = format!("T{sig:02x}thread:{:x};", th + 1);
        if let Some(k) = kind {
            s.push_str(k);
            s.push_str(":;");
        }
        self.g_thread = th;
        self.last_stop = Some(s.clone());
        s
    }

    fn exit_stop(&mut self, th: usize, exit: Exit) -> String {
        let sig = match exit {
            Exit::Fault(e) => match e.cause {
                ExcCause::UndefinedInstruction
                | ExcCause::IllegalCombination
                | ExcCause::IllegalSupervisorResource => SIGILL,
                ExcCause::DataMisaligned | ExcCause::FetchMisaligned => SIGBUS,
                _ => SIGSEGV,
            },
            Exit::Halt(HaltReason::DoubleFault) => SIGABRT,
            _ => SIGTRAP,
        };
        self.stop(th, sig, None)
    }

    /// The stop reply for `thread` stopping with `exit`: a watched access (by any core) names
    /// its watchpoint; a trap at one of our breakpoints names its kind; any other trap (a
    /// board's step controller), a spent budget or an idle core is a plain `T05`.
    fn report(&mut self, t: &mut dyn Target, thread: usize, exit: Exit) -> String {
        if matches!(exit, Exit::Breakpoint(_) | Exit::Budget | Exit::Idle) {
            if let Some(s) = self.watch_stop(t, thread) {
                return s;
            }
        }
        match exit {
            Exit::Breakpoint(pc) => {
                let k = self.kind(pc);
                self.stop(thread, SIGTRAP, k)
            }
            Exit::Budget | Exit::Idle => self.stop(thread, SIGTRAP, None),
            exit => self.exit_stop(thread, exit),
        }
    }

    /// Step `th` once. A core sitting on a breakpoint has not executed it yet, and on a
    /// target whose other cores run during a step (`MachineTarget`) every such core would
    /// stop again before `th` moves: so for the step each of them has its own address lifted
    /// from its `Debug` slot, put back after.
    fn step_over(&mut self, t: &mut dyn Target, th: usize) -> Resumed {
        let sitting: Vec<(usize, u32)> = (0..t.threads())
            .map(|c| (c, t.cpu(c).regs().pc))
            .filter(|&(_, pc)| self.kind(pc).is_some())
            .collect();
        for &(c, pc) in &sitting {
            t.lift_breakpoints(c, self.traps(Some(pc)));
        }
        let r = t.step(th);
        for &(c, _) in &sitting {
            t.lift_breakpoints(c, self.traps(None));
        }
        r
    }

    /// `bc` (`step` `None`) or `bs` of thread `step`: the stop reply where the target went back
    /// to, `replaylog:begin` when its history goes back no further (GDB manual, "Stop Reply
    /// Packets"), empty when it does not run backward.
    fn reverse(&mut self, t: &mut dyn Target, step: Option<usize>) -> String {
        let r = match step {
            None => {
                self.arm(t);
                t.reverse_continue()
            }
            Some(th) => t.reverse_step(th),
        };
        match r {
            None => String::new(),
            Some(Reversed::Stopped { thread, exit }) => self.report(t, thread, exit),
            Some(Reversed::Begin) => {
                let th = step.unwrap_or(self.g_thread);
                let s = format!("T{SIGTRAP:02x}thread:{:x};replaylog:begin;", th + 1);
                self.last_stop = Some(s.clone());
                s
            }
        }
    }

    fn step(&mut self, t: &mut dyn Target, th: usize) -> String {
        match self.step_over(t, th) {
            Resumed::Stopped { thread, exit } => self.report(t, thread, exit),
            Resumed::Running | Resumed::Stuck => self.stop(th, SIGTRAP, None),
            Resumed::Interrupted => self.stop(th, SIGINT, None),
        }
    }

    fn cont(&mut self, t: &mut dyn Target, io: &mut dyn Transport) -> io::Result<String> {
        let n = t.threads();
        // Step every core sitting on a breakpoint over it first.
        for th in 0..n {
            if self.kind(t.cpu(th).regs().pc).is_some() {
                match self.step_over(t, th) {
                    Resumed::Stopped {
                        thread,
                        exit: Exit::Budget | Exit::Idle,
                    } if thread == th => {
                        // the instruction stepped over may have made a watched access
                        if let Some(s) = self.watch_stop(t, th) {
                            return Ok(s);
                        }
                    }
                    Resumed::Stopped { thread, exit } => return Ok(self.report(t, thread, exit)),
                    Resumed::Running => {}
                    Resumed::Stuck => return Ok(self.stop(th, SIGTRAP, None)),
                    Resumed::Interrupted => return Ok(self.stop(th, SIGINT, None)),
                }
            }
        }
        // Re-arming is idempotent (an unchanged set invalidates nothing); it tells us whether
        // every core enforces the breakpoints itself.
        if !self.arm(t) && !(self.sw.is_empty() && self.hw.is_empty()) {
            return self.cont_by_steps(t, io);
        }
        loop {
            if self.interrupted(io)? {
                let th = self.g_thread;
                return Ok(self.stop(th, SIGINT, None));
            }
            match t.resume() {
                Resumed::Running => {}
                Resumed::Stuck => {
                    let th = self.g_thread;
                    return Ok(self.stop(th, SIGTRAP, None));
                }
                Resumed::Interrupted => {
                    let th = self.g_thread;
                    return Ok(self.stop(th, SIGINT, None));
                }
                Resumed::Stopped { thread, exit } => return Ok(self.report(t, thread, exit)),
            }
        }
    }

    /// Continue for cores that do not take a `Debug` trap set: every core one instruction at
    /// a time, round robin, the PC checked against the breakpoints before each. On a
    /// `MachineTarget` each step goes through the quantum loop, so time and events advance
    /// as in a plain run, only slowly; see `docs/gdb.md`.
    fn cont_by_steps(&mut self, t: &mut dyn Target, io: &mut dyn Transport) -> io::Result<String> {
        let n = t.threads();
        let mut round = 0u64;
        loop {
            if round.is_multiple_of(1024) && self.interrupted(io)? {
                let th = self.g_thread;
                return Ok(self.stop(th, SIGINT, None));
            }
            round += 1;
            for th in 0..n {
                if let Some(k) = self.kind(t.cpu(th).regs().pc) {
                    return Ok(self.stop(th, SIGTRAP, Some(k)));
                }
                match t.step(th) {
                    Resumed::Stopped {
                        thread,
                        exit: Exit::Budget | Exit::Idle,
                    } if thread == th => {
                        if let Some(s) = self.watch_stop(t, th) {
                            return Ok(s);
                        }
                    }
                    Resumed::Stopped { thread, exit } => return Ok(self.report(t, thread, exit)),
                    Resumed::Running => {}
                    Resumed::Stuck => return Ok(self.stop(th, SIGTRAP, None)),
                    Resumed::Interrupted => return Ok(self.stop(th, SIGINT, None)),
                }
            }
        }
    }
}

fn valid(id: Tid, n: usize) -> bool {
    match id {
        Tid::One(th) => th < n,
        _ => true,
    }
}

fn split2(s: &[u8], sep: u8) -> Option<(&[u8], &[u8])> {
    let i = s.iter().position(|&b| b == sep)?;
    Some((&s[..i], &s[i + 1..]))
}

/// The optional resume address of `c addr`, `s addr`, `C sig;addr`, `S sig;addr`.
fn resume_addr(cmd: u8, rest: &[u8]) -> Option<u32> {
    let a = if cmd.is_ascii_uppercase() {
        split2(rest, b';')?.1
    } else {
        rest
    };
    parse_num(a).map(|a| a as u32)
}

fn xfer_range(s: &str) -> Option<(usize, usize)> {
    let (o, l) = s.split_once(',')?;
    Some((
        parse_num(o.as_bytes())? as usize,
        parse_num(l.as_bytes())? as usize,
    ))
}

/// A `qXfer` reply: `m` and a chunk when more follows, `l` and the last chunk otherwise.
fn xfer(data: &[u8], off: usize, len: usize) -> Vec<u8> {
    let start = off.min(data.len());
    let end = off.saturating_add(len).min(data.len());
    let mut out = vec![if end < data.len() { b'm' } else { b'l' }];
    out.extend_from_slice(&data[start..end]);
    out
}

/// The widest naturally aligned access at `addr` with `rem` bytes left.
fn width_at(addr: u32, rem: u64) -> Width {
    if addr.is_multiple_of(4) && rem >= 4 {
        Width::B4
    } else if addr.is_multiple_of(2) && rem >= 2 {
        Width::B2
    } else {
        Width::B1
    }
}

/// Read up to `len` bytes; stops at the first fault (a short read is a valid `m` reply).
fn read_mem(t: &mut dyn Target, th: usize, addr: u32, len: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(len as usize);
    let mut a = addr;
    while (out.len() as u64) < len {
        let w = width_at(a, len - out.len() as u64);
        match t.read(th, a, w) {
            Ok(v) => out.extend_from_slice(&v.to_le_bytes()[..w.bytes() as usize]),
            Err(_) => break,
        }
        a = a.wrapping_add(u32::from(w.bytes()));
    }
    out
}

fn write_mem(t: &mut dyn Target, th: usize, addr: u32, data: &[u8]) -> bool {
    let mut off = 0usize;
    while off < data.len() {
        let a = addr.wrapping_add(off as u32);
        let w = width_at(a, (data.len() - off) as u64);
        let k = w.bytes() as usize;
        let mut b = [0u8; 8];
        b[..k].copy_from_slice(&data[off..off + k]);
        if t.write(th, a, w, u64::from_le_bytes(b)).is_err() {
            return false;
        }
        off += k;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xfer_chunks() {
        assert_eq!(xfer(b"abcdef", 0, 4), b"mabcd");
        assert_eq!(xfer(b"abcdef", 4, 4), b"lef");
        assert_eq!(xfer(b"abcdef", 6, 4), b"l");
        assert_eq!(xfer(b"abcdef", 9, 4), b"l");
    }

    #[test]
    fn thread_ids_and_resume_addresses() {
        assert_eq!(parse_tid(b"-1"), Some(Tid::All));
        assert_eq!(parse_tid(b"0"), Some(Tid::Any));
        assert_eq!(parse_tid(b"2"), Some(Tid::One(1)));
        assert_eq!(resume_addr(b'c', b""), None);
        assert_eq!(resume_addr(b'c', b"11a00004"), Some(0x11a0_0004));
        assert_eq!(resume_addr(b'S', b"05;10"), Some(0x10));
        assert_eq!(resume_addr(b'S', b"05"), None);
    }
}
