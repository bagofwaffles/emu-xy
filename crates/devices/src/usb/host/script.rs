//! The input script's USB events on the host side of the cable (`docs/devices/input_script.md`,
//! "USB").
//!
//! [`ScriptHost`] is the controller's [`HostPeer`]: it wraps the [`Host`] and, at every poll,
//! applies the script's USB events that are due, then lets the host run, then collects what
//! the bridges finished. The front end (the board) queues events through the
//! [`ScriptHandle`] and puts [`token`]`(event)` on the controller's timeline at the event's
//! time, so the poll that applies it comes at that time (one kick later, `PEER_KICK_NS`).
//!
//! - **Plug and unplug** are the controller's own cable input ([`crate::usb::input_cable`]); the
//!   handle only logs them. A re-plug enumerates again, and the bridges bind afresh.
//! - **Mass storage** (MSC BOT 1.0, SBC-3): `write`, `read` and `dump` become READ(10)/WRITE(10)
//!   commands on LUN 0 through the [`super::msc`] bridge, at most [`CHUNK_BLOCKS`] blocks each,
//!   one at a time, in script order. They wait until the bridge has brought the unit up (its
//!   READ CAPACITY gives the block length and, for a dump, the block count). An event whose
//!   command fails (CSW status 1 with its sense, a phase error, a transport error, a residue)
//!   ends there; the events after it still run. A command in flight when the device goes away
//!   fails with `detached` ([`super::msc::DETACHED`]).
//! - **CDC ACM** (CDC 1.2, PSTN 1.2): each `send` goes to the [`super::cdc`] bridge's pipe once
//!   the port is open (DTR/RTS set) and the previous send has been taken, so each is its own
//!   bulk OUT transfer (up to [`super::cdc::OUT_CHUNK`] bytes; a longer one is split). Every
//!   bulk transfer both ways is kept for `cdc.log`.
//! - **USB-MIDI** (USB-MIDI 1.0): each `usb midi` event's bytes go to the MIDI bridge's queue
//!   ([`ScriptHost::with_midi`]) when it is due, cable 0; the bridge sends them once it is bound.
//!
//! - **Releases with the cable in**: `usb msc eject` is START STOP UNIT with LoEj 1 and Start 0
//!   through the MSC bridge, in order with the other mass-storage events; `usb reset` is
//!   [`Host::reset_bus`] at once (re-enumeration); `usb config <v>` is [`Host::set_configuration`]
//!   once EP0 is free, the bridges bound afresh when it ends.
//!
//! What happened goes into [`ScriptHandle::usb_log`] (`usb.log`): each event as applied, the
//! host's state changes, the unit's bring-up (READ CAPACITY as the device answered it), each
//! command's outcome, each event's end, and at the end of the run what was left undone.
//!
//! Everything is in the controller's snapshot (`UST1`, after the host's own), the outputs
//! included, so a restored run writes the same files as the run it continues.

use super::cdc::{CdcHandle, MemPipe, Transfer};
use super::midi::MidiHandle;
use super::msc::{MscHandle, Outcome};
use super::{Host, HostHandle, HostState};
use crate::script::{Event, Input, Target};
use crate::usb::peer::{HostPeer, HostPort};
use cpu_api::snap::{invalid, SnapRead, SnapWrite};
use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::fmt::Write as _;
use std::io::{Read, Write};
use std::rc::Rc;

/// Blocks per READ(10)/WRITE(10) a script event is split into (64 KiB at 512 bytes a block).
pub const CHUNK_BLOCKS: u32 = 128;
/// A snapshot's bound on one output or file (a sanity check on restore).
const BIG: usize = 1 << 31;

/// The controller token that applies `input` at its time: the cable input for plug and unplug,
/// a host wake for the rest.
pub fn token(input: &Input) -> u64 {
    match input {
        Input::UsbCable { plugged } => crate::usb::input_cable(*plugged),
        _ => crate::usb::input_host_wake(),
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn line(input: &Input) -> String {
    let s = crate::script::format(&[Event {
        at_ns: 0,
        input: input.clone(),
    }]);
    s.trim_end()
        .split_once(' ')
        .map_or(String::new(), |(_, r)| r.to_string())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Write,
    Read,
    Dump,
    /// START STOP UNIT, LoEj 1, Start 0 (`usb msc eject`).
    Eject,
    /// SET_CONFIGURATION, the value in `lba` (`usb config`).
    Config,
}

/// One mass-storage event, waiting or running.
#[derive(Clone, Debug)]
struct Job {
    kind: Kind,
    lba: u32,
    /// The blocks asked for (write: `None` is the whole file; dump: set when it starts).
    blocks: Option<u32>,
    /// The source path (write) or the output name (read, dump).
    name: String,
    /// The write's bytes (`None`: the file could not be read); a read's data so far.
    data: Option<Vec<u8>>,
    started: bool,
    block_len: u32,
    done: u32,
    /// The command in flight: (tag, lba, blocks).
    cmd: Option<(u32, u32, u32)>,
}

impl Job {
    fn what(&self) -> String {
        let n = self.blocks.map_or("?".to_string(), |b| b.to_string());
        match self.kind {
            Kind::Write => format!("msc write lba {} blocks {n} from {}", self.lba, self.name),
            Kind::Read => format!("msc read lba {} blocks {n} to {}", self.lba, self.name),
            Kind::Dump => format!("msc dump lba {} blocks {n} to {}", self.lba, self.name),
            Kind::Eject => "msc eject (start stop unit, loej 1, start 0)".to_string(),
            Kind::Config => format!("usb config {} (set configuration)", self.lba),
        }
    }

    /// A read or dump, which leaves an output file.
    fn reads(&self) -> bool {
        matches!(self.kind, Kind::Read | Kind::Dump)
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Stats {
    passed: u64,
    failed: u64,
    tx: (u64, u64),
    rx: (u64, u64),
}

/// A queued event and the bytes of its host file.
type Queued = (Input, Option<Vec<u8>>);

#[derive(Default)]
struct Shared {
    seq: u64,
    /// Events waiting for their time: (at, seq) to the event and its file's bytes.
    queue: BTreeMap<(u64, u64), Queued>,
    /// Events applied, at the time they were.
    log: Vec<Event>,
    lines: Vec<String>,
    transfers: Vec<Transfer>,
    outputs: BTreeMap<String, Vec<u8>>,
    jobs: VecDeque<Job>,
    sends: VecDeque<Vec<u8>>,
    host_state: u8,
    msc_ready: bool,
    cdc_open: bool,
    /// The line coding of this opening was logged.
    cdc_line: bool,
    msc_errors: usize,
    cdc_errors: usize,
    /// The last READ CAPACITY(10) answer: (last LBA, block length).
    capacity: Option<(u32, u32)>,
    stats: Stats,
}

impl Shared {
    fn note(&mut self, now: u64, s: String) {
        self.lines.push(format!("{now} {s}"));
    }
}

/// The front end's handle (cheap to clone; `Rc`, so it stays on the board's thread).
#[derive(Clone, Default)]
pub struct ScriptHandle(Rc<RefCell<Shared>>);

fn state_code(s: HostState) -> u8 {
    match s {
        HostState::Detached => 0,
        HostState::Enumerating => 1,
        HostState::Configured => 2,
        HostState::Failed => 3,
    }
}

impl ScriptHandle {
    /// Queue a USB `input` for `at_ns`, with the bytes of its host file (`usb msc write`,
    /// `usb cdc sendfile`; `None` when it could not be read). Put [`token`]`(&input)` on the
    /// controller's timeline at `at_ns`.
    pub fn push(&self, at_ns: u64, input: Input, data: Option<Vec<u8>>) {
        let mut s = self.0.borrow_mut();
        let seq = s.seq;
        s.seq += 1;
        s.queue.insert((at_ns, seq), (input, data));
    }

    /// The USB events applied so far, at the time they were.
    pub fn input_log(&self) -> Vec<Event> {
        self.0.borrow().log.clone()
    }

    /// Events not applied yet.
    pub fn pending(&self) -> usize {
        self.0.borrow().queue.len()
    }

    /// The last READ CAPACITY(10) answer: (last LBA, block length), as the device gave it.
    pub fn capacity(&self) -> Option<(u32, u32)> {
        self.0.borrow().capacity
    }

    /// `usb.log`: what happened, one line each (`<ns> <text>`), then a line for everything
    /// left undone at `now_ns`.
    pub fn usb_log(&self, now_ns: u64) -> String {
        let s = self.0.borrow();
        let mut t = String::new();
        for l in &s.lines {
            t.push_str(l);
            t.push('\n');
        }
        for j in &s.jobs {
            let _ = if j.kind == Kind::Config {
                writeln!(
                    t,
                    "{now_ns} {}: not done by the end of the run (no configured device, or EP0 \
                     busy)",
                    j.what()
                )
            } else if j.started {
                writeln!(
                    t,
                    "{now_ns} {}: not done by the end of the run ({} of {} blocks)",
                    j.what(),
                    j.done,
                    j.blocks.unwrap_or(0)
                )
            } else {
                writeln!(
                    t,
                    "{now_ns} {}: not run by the end of the run (the unit was not ready)",
                    j.what()
                )
            };
        }
        for d in &s.sends {
            let _ = writeln!(
                t,
                "{now_ns} cdc send {} bytes: not sent by the end of the run (the port was not open)",
                d.len()
            );
        }
        for ((at, _), (input, _)) in &s.queue {
            let _ = writeln!(t, "{now_ns} {}: not applied (due at {at})", line(input));
        }
        t
    }

    /// `cdc.log`: every CDC bulk transfer with data, `<ns> tx|rx cdc <hex>`, by time (at equal
    /// times `tx` first, then in the order they ended).
    pub fn cdc_log(&self) -> String {
        let s = self.0.borrow();
        let mut v: Vec<(u64, bool, usize, &Transfer)> = s
            .transfers
            .iter()
            .enumerate()
            .filter(|(_, x)| !x.data.is_empty())
            .map(|(i, x)| (x.at_ns, !x.to_device, i, x))
            .collect();
        v.sort_by_key(|&(at, rx, i, _)| (at, rx, i));
        let mut t = String::new();
        for (at, rx, _, x) in v {
            let dir = if rx { "rx" } else { "tx" };
            let _ = writeln!(t, "{at} {dir} cdc {}", hex(&x.data));
        }
        t
    }

    /// The files the events read (name and bytes): every finished read and dump, and what a
    /// read still running at the end has so far.
    pub fn outputs(&self) -> Vec<(String, Vec<u8>)> {
        let s = self.0.borrow();
        let mut v: Vec<(String, Vec<u8>)> = s
            .outputs
            .iter()
            .map(|(k, d)| (k.clone(), d.clone()))
            .collect();
        for j in &s.jobs {
            if j.started && j.reads() {
                v.push((j.name.clone(), j.data.clone().unwrap_or_default()));
            }
        }
        v
    }

    /// One report line: the events, commands and CDC bytes.
    pub fn summary(&self) -> String {
        let s = self.0.borrow();
        let st = s.stats;
        let cap = match s.capacity {
            Some((last, len)) => format!(
                "last lba 0x{last:08x}, block length {len} ({} blocks)",
                u64::from(last) + 1
            ),
            None => "none".to_string(),
        };
        format!(
            "  script: {} events applied, {} pending; msc: {} commands passed, {} failed, \
             read capacity {cap}; cdc: tx {} bytes in {} transfers, rx {} bytes in {} transfers\n",
            s.log.len(),
            s.queue.len(),
            st.passed,
            st.failed,
            st.tx.0,
            st.tx.1,
            st.rx.0,
            st.rx.1
        )
    }
}

/// The host with the script's events in front of it (see the module doc).
pub struct ScriptHost {
    host: Host,
    hh: HostHandle,
    msc: MscHandle,
    cdc: CdcHandle,
    pipe: MemPipe,
    midi: Option<MidiHandle>,
    shared: ScriptHandle,
}

impl ScriptHost {
    /// `host` with its handle and the handles of its MSC and CDC bridges (`pipe` is the CDC
    /// bridge's pipe).
    pub fn new(
        host: Host,
        hh: HostHandle,
        msc: MscHandle,
        cdc: CdcHandle,
        pipe: MemPipe,
    ) -> (ScriptHost, ScriptHandle) {
        let shared = ScriptHandle::default();
        (
            ScriptHost {
                host,
                hh,
                msc,
                cdc,
                pipe,
                midi: None,
                shared: shared.clone(),
            },
            shared,
        )
    }

    /// The MIDI bridge's handle, for the `usb midi` events: their bytes are queued there (cable
    /// 0) when they are due, and the bridge sends them once it is bound.
    pub fn with_midi(mut self, midi: MidiHandle) -> ScriptHost {
        self.midi = Some(midi);
        self
    }

    /// Apply the events due at `now`.
    fn apply(&mut self, now: u64) {
        let mut s = self.shared.0.borrow_mut();
        while let Some(e) = s.queue.first_entry() {
            if e.key().0 > now {
                break;
            }
            let (input, data) = e.remove();
            s.log.push(Event {
                at_ns: now,
                input: input.clone(),
            });
            s.note(now, line(&input));
            debug_assert_eq!(input.target(), Target::Usb);
            let job = |kind, lba, blocks, name: &str, data| Job {
                kind,
                lba,
                blocks,
                name: name.to_string(),
                data,
                started: false,
                block_len: 0,
                done: 0,
                cmd: None,
            };
            match input {
                Input::MscWrite { lba, path, blocks } => {
                    s.jobs.push_back(job(Kind::Write, lba, blocks, &path, data))
                }
                Input::MscRead { lba, blocks, name } => {
                    s.jobs
                        .push_back(job(Kind::Read, lba, Some(blocks), &name, Some(Vec::new())))
                }
                Input::MscDump { name } => {
                    s.jobs
                        .push_back(job(Kind::Dump, 0, None, &name, Some(Vec::new())))
                }
                Input::MscEject => s.jobs.push_back(job(Kind::Eject, 0, Some(1), "", None)),
                Input::UsbConfig { value } => {
                    s.jobs
                        .push_back(job(Kind::Config, u32::from(value), Some(1), "", None))
                }
                Input::UsbReset => {
                    if !self.host.reset_bus() {
                        s.note(
                            now,
                            "usb reset: no device attached, nothing done".to_string(),
                        );
                    }
                }
                Input::CdcSend { bytes } => s.sends.push_back(bytes),
                Input::UsbMidi { bytes } => match &self.midi {
                    Some(m) => m.send_bytes(0, &bytes),
                    None => s.note(now, "usb midi: the host has no MIDI bridge".to_string()),
                },
                Input::CdcSendFile { path } => match data {
                    Some(d) => s.sends.push_back(d),
                    None => s.note(now, format!("cdc sendfile {path}: cannot read the file")),
                },
                _ => {}
            }
        }
    }

    /// Start the next command of the first job, and the next CDC send, if the device is ready
    /// for them. True when something new was handed to a bridge.
    fn feed(&mut self, now: u64) -> bool {
        let mut fed = false;
        let mut s = self.shared.0.borrow_mut();
        if s.cdc_open && self.pipe.pending() == 0 {
            if let Some(d) = s.sends.pop_front() {
                self.pipe.write(&d);
                fed = true;
            }
        }
        while let Some(kind) = s.jobs.front().filter(|j| j.cmd.is_none()).map(|j| j.kind) {
            if kind == Kind::Config {
                // EP0's, not the unit's: it waits for a configured device and a free EP0
                if !self.host.ep0_free() {
                    break;
                }
                let mut j = s.jobs.pop_front().expect("job");
                self.host.set_configuration(j.lba as u8, now);
                j.started = true;
                j.cmd = Some((0, j.lba, 1));
                s.jobs.push_front(j);
                fed = true;
                break;
            }
            if !s.msc_ready {
                break;
            }
            if kind == Kind::Eject {
                let mut j = s.jobs.pop_front().expect("job");
                if j.done >= 1 {
                    s.note(now, format!("{}: done", j.what()));
                    continue;
                }
                j.started = true;
                let tag = self.msc.start_stop_unit(true, false);
                j.cmd = Some((tag, 0, 1));
                s.jobs.push_front(j);
                fed = true;
                continue;
            }
            let cap = self.msc.status().capacity;
            let mut j = s.jobs.pop_front().expect("job");
            if !j.started {
                j.started = true;
                let Some(c) = cap else {
                    s.note(
                        now,
                        format!("{}: failed: no READ CAPACITY answer", j.what()),
                    );
                    continue;
                };
                j.block_len = c.block_len.max(1);
                let bl = j.block_len as usize;
                match j.kind {
                    Kind::Dump => j.blocks = Some(c.last_lba.saturating_add(1)),
                    Kind::Read | Kind::Eject | Kind::Config => {}
                    Kind::Write => {
                        let what = j.what();
                        let Some(d) = j.data.as_mut() else {
                            s.note(now, format!("{what}: failed: cannot read the file"));
                            continue;
                        };
                        let n = match j.blocks {
                            Some(n) if d.len() >= n as usize * bl => n as usize,
                            Some(n) => {
                                let m = format!(
                                    "{what}: failed: the file is {} bytes, {n} blocks are {}",
                                    d.len(),
                                    n as usize * bl
                                );
                                s.note(now, m);
                                continue;
                            }
                            None if !d.is_empty() && d.len().is_multiple_of(bl) => d.len() / bl,
                            None => {
                                let m = format!(
                                    "{what}: failed: the file is {} bytes, not a whole number \
                                     of {bl}-byte blocks",
                                    d.len()
                                );
                                s.note(now, m);
                                continue;
                            }
                        };
                        d.truncate(n * bl);
                        j.blocks = Some(n as u32);
                    }
                }
            }
            let total = j.blocks.unwrap_or(0);
            if j.done >= total {
                let what = j.what();
                if j.reads() {
                    let d = j.data.take().unwrap_or_default();
                    s.outputs.insert(j.name.clone(), d);
                }
                s.note(now, format!("{what}: done"));
                continue;
            }
            let n = (total - j.done).min(CHUNK_BLOCKS);
            let Some(lba) = j.lba.checked_add(j.done) else {
                s.note(now, format!("{}: failed: past lba 0xffffffff", j.what()));
                continue;
            };
            let tag = match j.kind {
                Kind::Write => {
                    let bl = j.block_len as usize;
                    let d = j.data.as_deref().unwrap_or_default();
                    let from = j.done as usize * bl;
                    self.msc.write10(lba, &d[from..from + n as usize * bl])
                }
                _ => self.msc.read10(lba, n as u16),
            };
            j.cmd = Some((tag, lba, n));
            s.jobs.push_front(j);
            fed = true;
        }
        fed
    }

    /// After the host ran: the host's and the bridges' state changes, the command that ended,
    /// the CDC transfers.
    fn collect(&mut self, now: u64) {
        let info = self.hh.state();
        let code = state_code(info);
        let mut s = self.shared.0.borrow_mut();
        if code != s.host_state {
            s.host_state = code;
            let m = match info {
                HostState::Detached => "host: detached".to_string(),
                HostState::Enumerating => "host: enumerating".to_string(),
                HostState::Configured => {
                    let i = self.hh.info();
                    let bound: Vec<String> = i
                        .bound
                        .iter()
                        .map(|(n, ifs)| format!("{n} {ifs:?}"))
                        .collect();
                    format!(
                        "host: configured, address {}, bound: {}",
                        i.address,
                        bound.join(", ")
                    )
                }
                HostState::Failed => format!(
                    "host: {}",
                    self.hh.events().last().cloned().unwrap_or_default()
                ),
            };
            s.note(now, m);
        }
        let ms = self.msc.status();
        if ms.errors.len() < s.msc_errors {
            s.msc_errors = 0;
        }
        for e in &ms.errors[s.msc_errors..] {
            s.note(now, format!("msc error: {e}"));
        }
        s.msc_errors = ms.errors.len();
        let ready = ms.ready && ms.interface.is_some();
        if ready != s.msc_ready {
            s.msc_ready = ready;
            if ready {
                s.capacity = ms.capacity.map(|c| (c.last_lba, c.block_len));
                let inq = ms.inquiry.as_ref().map_or("none".to_string(), |i| {
                    format!(
                        "type {:02x}, removable {}, vendor {:?}, product {:?}, revision {:?}",
                        i.peripheral_type, i.removable, i.vendor, i.product, i.revision
                    )
                });
                let cap = ms.capacity.map_or("none".to_string(), |c| {
                    format!(
                        "last lba 0x{:08x}, block length {} ({} blocks)",
                        c.last_lba,
                        c.block_len,
                        c.blocks()
                    )
                });
                let wp = ms
                    .write_protected
                    .map_or("?", |w| if w { "yes" } else { "no" });
                let m = format!(
                    "msc ready: interface {}, max lun {}, inquiry {inq}; read capacity {cap}; \
                     write protected {wp}",
                    ms.interface.unwrap_or(0),
                    ms.max_lun
                );
                s.note(now, m);
            } else {
                s.note(now, "msc: gone".to_string());
            }
        }
        let cs = self.cdc.status();
        if cs.errors.len() < s.cdc_errors {
            s.cdc_errors = 0;
        }
        for e in &cs.errors[s.cdc_errors..] {
            s.note(now, format!("cdc error: {e}"));
        }
        s.cdc_errors = cs.errors.len();
        let open = cs.interfaces.is_some() && cs.control_lines != 0;
        if open != s.cdc_open {
            s.cdc_open = open;
            s.cdc_line = false;
            let m = match (open, cs.interfaces) {
                (true, Some((c, d))) => format!(
                    "cdc open: interfaces {c}/{d}, control lines {:#x}",
                    cs.control_lines
                ),
                _ => "cdc: closed".to_string(),
            };
            s.note(now, m);
        }
        if let Some(l) = cs.line_coding.filter(|_| open && !s.cdc_line) {
            s.cdc_line = true;
            // PSTN 1.2 Table 17, as GET_LINE_CODING returned it
            let m = format!(
                "cdc line coding: {} bit/s, stop bits code {}, parity code {}, {} data bits",
                l.rate, l.stop_bits, l.parity, l.data_bits
            );
            s.note(now, m);
        }
        for t in self.cdc.take_transfers() {
            let n = t.data.len() as u64;
            let k = if t.to_device {
                &mut s.stats.tx
            } else {
                &mut s.stats.rx
            };
            k.0 += n;
            k.1 += 1;
            s.transfers.push(t);
        }
        // the command in flight
        let Some((tag, lba, n)) = s.jobs.front().and_then(|j| j.cmd) else {
            return;
        };
        if let Some(what) = s
            .jobs
            .front()
            .filter(|j| j.kind == Kind::Config)
            .map(Job::what)
        {
            let Some((value, r)) = self.host.take_set_configuration() else {
                return;
            };
            s.jobs.pop_front();
            let m = match r {
                Ok(()) => format!("{what}: done, set configuration {value} passed"),
                Err(e) => format!("{what}: failed, set configuration {value}: {e}"),
            };
            s.note(now, m);
            return;
        }
        let Some(c) = self.msc.take_completion(tag) else {
            return;
        };
        let mut j = s.jobs.pop_front().expect("job");
        j.cmd = None;
        let op = match j.kind {
            Kind::Write => "write10",
            Kind::Eject => "start stop unit",
            _ => "read10",
        };
        let want = if j.kind == Kind::Eject {
            0
        } else {
            n as usize * j.block_len as usize
        };
        let status = match &c.outcome {
            Outcome::Passed => "passed, csw status 0".to_string(),
            Outcome::Failed => "failed, csw status 1".to_string(),
            Outcome::PhaseError => {
                "phase error (csw status 2 or a stalled CBW; reset recovery done)".to_string()
            }
            Outcome::Transport(e) => format!("transport error: {e}"),
        };
        let mut m = if j.kind == Kind::Eject {
            format!("msc {op} loej 1 start 0: {status}, residue {}", c.residue)
        } else {
            format!(
                "msc {op} lba {lba} blocks {n}: {status}, residue {}",
                c.residue
            )
        };
        if let Some(k) = c.sense {
            let _ = write!(
                m,
                ", sense key {:02x} asc {:02x} ascq {:02x}",
                k.key, k.asc, k.ascq
            );
        }
        let short = j.reads() && c.data.len() != want;
        if short {
            let _ = write!(m, ", {} of {want} bytes", c.data.len());
        }
        s.note(now, m);
        if c.outcome == Outcome::Passed && c.residue == 0 && !short {
            s.stats.passed += 1;
            let reads = j.reads();
            if let Some(d) = j.data.as_mut().filter(|_| reads) {
                d.extend_from_slice(&c.data);
            }
            j.done += n;
            s.jobs.push_front(j);
        } else {
            s.stats.failed += 1;
            let what = j.what();
            let done = j.done;
            let m = if j.kind == Kind::Eject {
                format!("{what}: failed")
            } else {
                format!(
                    "{what}: failed at lba {lba} ({done} of {} blocks done)",
                    j.blocks.unwrap_or(0)
                )
            };
            s.note(now, m);
            if j.reads() {
                // what was read before the failure
                s.outputs
                    .insert(j.name.clone(), j.data.take().unwrap_or_default());
            }
        }
    }
}

impl HostPeer for ScriptHost {
    fn name(&self) -> &str {
        self.host.name()
    }

    fn poll(&mut self, port: &mut dyn HostPort) -> Option<u64> {
        let now = port.now_ns();
        self.apply(now);
        self.feed(now);
        let next = self.host.poll(port);
        self.collect(now);
        // a finished command's successor goes out now, not at the bridge's next idle poll
        if self.feed(now) {
            return Some(next.map_or(1_000, |n| n.min(1_000)));
        }
        next
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        self.host.snapshot(w)?;
        w.write_all(b"UST1")?;
        let s = self.shared.0.borrow();
        w.put_u64(s.seq)?;
        w.put_u64(s.queue.len() as u64)?;
        for (&(at, seq), (input, data)) in &s.queue {
            w.put_u64(at)?;
            w.put_u64(seq)?;
            put_input(w, input)?;
            put_opt(w, data.as_deref())?;
        }
        w.put_u64(s.log.len() as u64)?;
        for e in &s.log {
            w.put_u64(e.at_ns)?;
            put_input(w, &e.input)?;
        }
        w.put_u64(s.lines.len() as u64)?;
        for l in &s.lines {
            w.put_str(l)?;
        }
        w.put_u64(s.transfers.len() as u64)?;
        for t in &s.transfers {
            w.put_u64(t.at_ns)?;
            w.put_u8(u8::from(t.to_device))?;
            w.put_bytes(&t.data)?;
        }
        w.put_u64(s.outputs.len() as u64)?;
        for (k, d) in &s.outputs {
            w.put_str(k)?;
            w.put_bytes(d)?;
        }
        w.put_u64(s.jobs.len() as u64)?;
        for j in &s.jobs {
            w.put_u8(j.kind as u8)?;
            w.put_u32(j.lba)?;
            w.put_u32(j.blocks.unwrap_or(u32::MAX))?;
            w.put_u8(u8::from(j.blocks.is_some()))?;
            w.put_str(&j.name)?;
            put_opt(w, j.data.as_deref())?;
            w.put_u8(u8::from(j.started))?;
            w.put_u32(j.block_len)?;
            w.put_u32(j.done)?;
            match j.cmd {
                Some((tag, lba, n)) => {
                    w.put_u8(1)?;
                    w.put_u32(tag)?;
                    w.put_u32(lba)?;
                    w.put_u32(n)?;
                }
                None => w.put_u8(0)?,
            }
        }
        w.put_u64(s.sends.len() as u64)?;
        for d in &s.sends {
            w.put_bytes(d)?;
        }
        w.put_u8(s.host_state)?;
        w.put_u8(u8::from(s.msc_ready) | u8::from(s.cdc_open) << 1 | u8::from(s.cdc_line) << 2)?;
        w.put_u64(s.msc_errors as u64)?;
        w.put_u64(s.cdc_errors as u64)?;
        match s.capacity {
            Some((last, len)) => {
                w.put_u8(1)?;
                w.put_u32(last)?;
                w.put_u32(len)?;
            }
            None => w.put_u8(0)?,
        }
        let st = s.stats;
        for v in [st.passed, st.failed, st.tx.0, st.tx.1, st.rx.0, st.rx.1] {
            w.put_u64(v)?;
        }
        Ok(())
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        self.host.restore(r)?;
        r.expect_tag(b"UST1", "usb script")?;
        let count = |r: &mut dyn Read| -> std::io::Result<usize> {
            let n = r.get_u64()?;
            if n > 1 << 24 {
                return Err(invalid("usb script: count"));
            }
            Ok(n as usize)
        };
        let mut s = Shared {
            seq: r.get_u64()?,
            ..Shared::default()
        };
        for _ in 0..count(r)? {
            let key = (r.get_u64()?, r.get_u64()?);
            let input = get_input(r)?;
            let data = get_opt(r)?;
            s.queue.insert(key, (input, data));
        }
        for _ in 0..count(r)? {
            let at_ns = r.get_u64()?;
            let input = get_input(r)?;
            s.log.push(Event { at_ns, input });
        }
        for _ in 0..count(r)? {
            s.lines.push(r.get_str(1 << 16)?);
        }
        for _ in 0..count(r)? {
            s.transfers.push(Transfer {
                at_ns: r.get_u64()?,
                to_device: r.get_u8()? != 0,
                data: r.get_bytes(1 << 16)?,
            });
        }
        for _ in 0..count(r)? {
            let k = r.get_str(1 << 12)?;
            s.outputs.insert(k, r.get_bytes(BIG)?);
        }
        for _ in 0..count(r)? {
            let kind = match r.get_u8()? {
                0 => Kind::Write,
                1 => Kind::Read,
                2 => Kind::Dump,
                3 => Kind::Eject,
                4 => Kind::Config,
                _ => return Err(invalid("usb script: job")),
            };
            let lba = r.get_u32()?;
            let blocks = r.get_u32()?;
            let blocks = (r.get_u8()? != 0).then_some(blocks);
            let name = r.get_str(1 << 12)?;
            let data = get_opt(r)?;
            let started = r.get_u8()? != 0;
            let block_len = r.get_u32()?;
            let done = r.get_u32()?;
            let cmd = if r.get_u8()? != 0 {
                Some((r.get_u32()?, r.get_u32()?, r.get_u32()?))
            } else {
                None
            };
            s.jobs.push_back(Job {
                kind,
                lba,
                blocks,
                name,
                data,
                started,
                block_len,
                done,
                cmd,
            });
        }
        for _ in 0..count(r)? {
            s.sends.push_back(r.get_bytes(BIG)?);
        }
        s.host_state = r.get_u8()?;
        let f = r.get_u8()?;
        s.msc_ready = f & 1 != 0;
        s.cdc_open = f & 2 != 0;
        s.cdc_line = f & 4 != 0;
        s.msc_errors = r.get_u64()? as usize;
        s.cdc_errors = r.get_u64()? as usize;
        s.capacity = if r.get_u8()? != 0 {
            Some((r.get_u32()?, r.get_u32()?))
        } else {
            None
        };
        let mut v = [0u64; 6];
        for x in &mut v {
            *x = r.get_u64()?;
        }
        s.stats = Stats {
            passed: v[0],
            failed: v[1],
            tx: (v[2], v[3]),
            rx: (v[4], v[5]),
        };
        *self.shared.0.borrow_mut() = s;
        Ok(())
    }
}

fn put_input(w: &mut dyn Write, input: &Input) -> std::io::Result<()> {
    let (id, d) = input.to_inject();
    w.put_u8(id)?;
    w.put_bytes(&d)
}

fn get_input(r: &mut dyn Read) -> std::io::Result<Input> {
    let id = r.get_u8()?;
    let d = r.get_bytes(BIG)?;
    Input::from_inject(Target::Usb, id, &d).ok_or_else(|| invalid("usb script: event"))
}

fn put_opt(w: &mut dyn Write, d: Option<&[u8]>) -> std::io::Result<()> {
    match d {
        Some(d) => {
            w.put_u8(1)?;
            w.put_bytes(d)
        }
        None => w.put_u8(0),
    }
}

fn get_opt(r: &mut dyn Read) -> std::io::Result<Option<Vec<u8>>> {
    Ok(if r.get_u8()? != 0 {
        Some(r.get_bytes(BIG)?)
    } else {
        None
    })
}
