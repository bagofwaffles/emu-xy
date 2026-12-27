//! The window and the emulator in two processes: the messages between them and their byte
//! format (`docs/frontend.md`, "Two processes").
//!
//! The window sends [`Command`]s; the emulator sends [`Published`] snapshots, the same two types
//! the in-process channel and mutex carry ([`crate::runner`]), so the emulation thread is the
//! same code in either arrangement. A message is a little-endian `u32` length and that many
//! bytes; the first byte is the message's tag. Inputs travel in the input-script format
//! (`devices::script::format` and `parse`), which round-trips every [`Input`].
//!
//! Nothing here is a stable format: both ends are the same build (the window starts the
//! emulator from its own executable).

use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::Arc;

use crate::debug::{
    CoreView, DebugCommand, DebugView, MemAt, MemView, StackFrame, Unwound, ViewRequest,
    WatchPoint, WatchStop,
};
use crate::meter::Meter;
use crate::metrics::{
    CoreMetrics, CoreRun, Metrics, Place, RegionUse, Sym, SymKind, TranslatorFigures,
};
use crate::platform::{Battery, Frame, Input, Power, LEDS};
use crate::runner::{Command, Published, Startup, Status};
use crate::storage::{Edit, StorageCommand, StorageListing, VolumeListing};
use crate::tx6;
use crate::ui::AudioReport;
use cpu_api::Regs;
use images::card::{Kind, Listing, Node, Volume};

/// The largest message either end accepts (a frame is 300 KiB; the rest is small).
pub const MAX_MESSAGE: usize = 16 << 20;

/// Bytes being written.
#[derive(Default)]
pub struct Enc(pub Vec<u8>);

impl Enc {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn bool(&mut self, v: bool) {
        self.u8(v as u8);
    }
    fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn f64(&mut self, v: f64) {
        self.u64(v.to_bits());
    }
    fn len(&mut self, n: usize) {
        self.u32(u32::try_from(n).expect("wire: length over u32"));
    }
    fn bytes(&mut self, b: &[u8]) {
        self.len(b.len());
        self.0.extend_from_slice(b);
    }
    fn str(&mut self, s: &str) {
        self.bytes(s.as_bytes());
    }
    fn opt<T>(&mut self, v: &Option<T>, f: impl FnOnce(&mut Self, &T)) {
        match v {
            Some(x) => {
                self.u8(1);
                f(self, x);
            }
            None => self.u8(0),
        }
    }
    fn vec<T>(&mut self, v: &[T], mut f: impl FnMut(&mut Self, &T)) {
        self.len(v.len());
        for x in v {
            f(self, x);
        }
    }
}

/// Bytes being read; every read checks the length left.
pub struct Dec<'a> {
    b: &'a [u8],
}

fn short() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "wire: message too short")
}

fn bad(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("wire: {what}"))
}

impl<'a> Dec<'a> {
    /// Read from `b`.
    pub fn new(b: &'a [u8]) -> Dec<'a> {
        Dec { b }
    }
    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        if self.b.len() < n {
            return Err(short());
        }
        let (h, t) = self.b.split_at(n);
        self.b = t;
        Ok(h)
    }
    fn u8(&mut self) -> io::Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn bool(&mut self) -> io::Result<bool> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(bad("bool not 0 or 1")),
        }
    }
    fn u16(&mut self) -> io::Result<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn f64(&mut self) -> io::Result<f64> {
        Ok(f64::from_bits(self.u64()?))
    }
    fn len(&mut self) -> io::Result<usize> {
        let n = self.u32()? as usize;
        if n > self.b.len() {
            return Err(short());
        }
        Ok(n)
    }
    fn bytes(&mut self) -> io::Result<Vec<u8>> {
        let n = self.len()?;
        Ok(self.take(n)?.to_vec())
    }
    fn str(&mut self) -> io::Result<String> {
        String::from_utf8(self.bytes()?).map_err(|_| bad("string not UTF-8"))
    }
    fn opt<T>(&mut self, f: impl FnOnce(&mut Self) -> io::Result<T>) -> io::Result<Option<T>> {
        match self.u8()? {
            0 => Ok(None),
            1 => Ok(Some(f(self)?)),
            _ => Err(bad("option tag not 0 or 1")),
        }
    }
    fn vec<T>(&mut self, mut f: impl FnMut(&mut Self) -> io::Result<T>) -> io::Result<Vec<T>> {
        // each element is at least one byte, so a count over the bytes left is a bad message
        let n = self.len()?;
        let mut v = Vec::with_capacity(n);
        for _ in 0..n {
            v.push(f(self)?);
        }
        Ok(v)
    }
    fn end(&self) -> io::Result<()> {
        if self.b.is_empty() {
            Ok(())
        } else {
            Err(bad("trailing bytes"))
        }
    }
}

fn path(e: &mut Enc, p: &std::path::Path) {
    e.str(&p.to_string_lossy());
}

fn input(e: &mut Enc, i: &Input) {
    let ev = devices::script::Event {
        at_ns: 0,
        input: i.clone(),
    };
    e.str(&devices::script::format(&[ev]));
}

fn read_input(d: &mut Dec) -> io::Result<Input> {
    let text = d.str()?;
    let mut ev = devices::script::parse(&text).map_err(|e| bad(&format!("input: {e}")))?;
    if ev.len() != 1 {
        return Err(bad("input: not one event"));
    }
    Ok(ev.remove(0).input)
}

/// A command as bytes (without the length).
pub fn encode_command(c: &Command) -> Vec<u8> {
    let mut e = Enc::default();
    match c {
        Command::Input(i) => {
            e.u8(1);
            input(&mut e, i);
        }
        Command::UsbMidi(m) => {
            e.u8(2);
            e.bytes(m);
        }
        Command::SetPaused(b) => {
            e.u8(3);
            e.bool(*b);
        }
        Command::TogglePause => e.u8(4),
        Command::SetThrottled(b) => {
            e.u8(5);
            e.bool(*b);
        }
        Command::SaveSnapshot(p) => {
            e.u8(6);
            path(&mut e, p);
        }
        Command::LoadSnapshot(p) => {
            e.u8(7);
            path(&mut e, p);
        }
        Command::StartRecording(p) => {
            e.u8(8);
            path(&mut e, p);
        }
        Command::StopRecording => e.u8(9),
        Command::StartReplay(p) => {
            e.u8(10);
            path(&mut e, p);
        }
        Command::Quit => e.u8(11),
        Command::Detach => e.u8(12),
        Command::Reload => e.u8(14),
        Command::Restart { bootloader } => {
            e.u8(15);
            e.bool(*bootloader);
        }
        Command::StartVideo(p) => {
            e.u8(16);
            path(&mut e, p);
        }
        Command::StopVideo => e.u8(17),
        Command::PlayAt { track, file } => {
            e.u8(19);
            e.u8(*track);
            path(&mut e, file);
        }
        Command::Debug(d) => {
            e.u8(13);
            debug_command(&mut e, d);
        }
        Command::Storage(s) => {
            e.u8(18);
            storage_command(&mut e, s);
        }
    }
    e.0
}

/// A command from bytes.
pub fn decode_command(b: &[u8]) -> io::Result<Command> {
    let mut d = Dec::new(b);
    let p = |d: &mut Dec| d.str().map(PathBuf::from);
    let c = match d.u8()? {
        1 => Command::Input(read_input(&mut d)?),
        2 => Command::UsbMidi(d.bytes()?),
        3 => Command::SetPaused(d.bool()?),
        4 => Command::TogglePause,
        5 => Command::SetThrottled(d.bool()?),
        6 => Command::SaveSnapshot(p(&mut d)?),
        7 => Command::LoadSnapshot(p(&mut d)?),
        8 => Command::StartRecording(p(&mut d)?),
        9 => Command::StopRecording,
        10 => Command::StartReplay(p(&mut d)?),
        11 => Command::Quit,
        12 => Command::Detach,
        13 => Command::Debug(read_debug_command(&mut d)?),
        14 => Command::Reload,
        15 => Command::Restart {
            bootloader: d.bool()?,
        },
        16 => Command::StartVideo(p(&mut d)?),
        17 => Command::StopVideo,
        18 => Command::Storage(read_storage_command(&mut d)?),
        19 => Command::PlayAt {
            track: d.u8()?,
            file: p(&mut d)?,
        },
        t => return Err(bad(&format!("command tag {t}"))),
    };
    d.end()?;
    Ok(c)
}

fn volume(e: &mut Enc, v: Volume) {
    e.u8(match v {
        Volume::Yaffs => 0,
        Volume::Fat => 1,
    });
}

fn read_volume(d: &mut Dec) -> io::Result<Volume> {
    match d.u8()? {
        0 => Ok(Volume::Yaffs),
        1 => Ok(Volume::Fat),
        t => Err(bad(&format!("volume {t}"))),
    }
}

fn entries(e: &mut Enc, items: &[(Volume, String)]) {
    e.vec(items, |e, (v, p)| {
        volume(e, *v);
        e.str(p);
    });
}

fn read_entries(d: &mut Dec) -> io::Result<Vec<(Volume, String)>> {
    d.vec(|d| Ok((read_volume(d)?, d.str()?)))
}

fn storage_command(e: &mut Enc, s: &StorageCommand) {
    match s {
        StorageCommand::List { force } => {
            e.u8(1);
            e.bool(*force);
        }
        StorageCommand::Export { items, dest } => {
            e.u8(2);
            entries(e, items);
            path(e, dest);
        }
        StorageCommand::Add {
            volume: v,
            dir,
            sources,
        } => {
            e.u8(3);
            volume(e, *v);
            e.str(dir);
            e.vec(sources, |e, p| path(e, p));
        }
        StorageCommand::Delete { items } => {
            e.u8(4);
            entries(e, items);
        }
        StorageCommand::Reset => e.u8(5),
        StorageCommand::Edit(edits) => {
            e.u8(6);
            e.vec(edits, storage_edit);
        }
    }
}

fn read_storage_command(d: &mut Dec) -> io::Result<StorageCommand> {
    let p = |d: &mut Dec| d.str().map(PathBuf::from);
    Ok(match d.u8()? {
        1 => StorageCommand::List { force: d.bool()? },
        2 => StorageCommand::Export {
            items: read_entries(d)?,
            dest: p(d)?,
        },
        3 => StorageCommand::Add {
            volume: read_volume(d)?,
            dir: d.str()?,
            sources: d.vec(p)?,
        },
        4 => StorageCommand::Delete {
            items: read_entries(d)?,
        },
        5 => StorageCommand::Reset,
        6 => StorageCommand::Edit(d.vec(read_storage_edit)?),
        t => return Err(bad(&format!("storage command {t}"))),
    })
}

fn storage_edit(e: &mut Enc, x: &Edit) {
    let entry = |e: &mut Enc, (v, p): &(Volume, String)| {
        volume(e, *v);
        e.str(p);
    };
    match x {
        Edit::NewFolder(at) => {
            e.u8(1);
            entry(e, at);
        }
        Edit::Add { source, to, over } => {
            e.u8(2);
            path(e, source);
            entry(e, to);
            e.bool(*over);
        }
        Edit::Move { from, to, over } | Edit::Copy { from, to, over } => {
            e.u8(if matches!(x, Edit::Move { .. }) { 3 } else { 4 });
            entry(e, from);
            entry(e, to);
            e.bool(*over);
        }
    }
}

fn read_storage_edit(d: &mut Dec) -> io::Result<Edit> {
    let entry = |d: &mut Dec| -> io::Result<_> { Ok((read_volume(d)?, d.str()?)) };
    Ok(match d.u8()? {
        1 => Edit::NewFolder(entry(d)?),
        2 => Edit::Add {
            source: PathBuf::from(d.str()?),
            to: entry(d)?,
            over: d.bool()?,
        },
        3 => Edit::Move {
            from: entry(d)?,
            to: entry(d)?,
            over: d.bool()?,
        },
        4 => Edit::Copy {
            from: entry(d)?,
            to: entry(d)?,
            over: d.bool()?,
        },
        t => return Err(bad(&format!("storage edit {t}"))),
    })
}

fn storage_listing(e: &mut Enc, s: &StorageListing) {
    e.opt(&s.stored, |e, (p, there)| {
        path(e, p);
        e.bool(*there);
    });
    e.bool(s.changed);
    e.vec(&s.volumes, |e, vl| {
        volume(e, vl.volume);
        match &vl.listing {
            Err(m) => {
                e.u8(0);
                e.str(m);
            }
            Ok(l) => {
                e.u8(1);
                e.u64(l.used);
                e.u64(l.free);
                e.opt(&l.label, |e, s| e.str(s));
                e.vec(&l.nodes, |e, n| {
                    e.u32(n.parent);
                    e.str(&n.name);
                    e.u8(match n.kind {
                        Kind::File => 0,
                        Kind::Dir => 1,
                        Kind::Link => 2,
                    });
                    e.u64(n.size);
                    e.u64(n.mtime as u64);
                });
            }
        }
    });
}

fn read_storage_listing(d: &mut Dec) -> io::Result<StorageListing> {
    Ok(StorageListing {
        stored: d.opt(|d| Ok((PathBuf::from(d.str()?), d.bool()?)))?,
        changed: d.bool()?,
        volumes: d.vec(|d| {
            let v = read_volume(d)?;
            let listing = match d.u8()? {
                0 => Err(d.str()?),
                1 => Ok(Listing {
                    used: d.u64()?,
                    free: d.u64()?,
                    label: d.opt(|d| d.str())?,
                    nodes: d.vec(|d| {
                        Ok(Node {
                            parent: d.u32()?,
                            name: d.str()?,
                            kind: match d.u8()? {
                                0 => Kind::File,
                                1 => Kind::Dir,
                                2 => Kind::Link,
                                t => return Err(bad(&format!("node kind {t}"))),
                            },
                            size: d.u64()?,
                            mtime: d.u64()? as i64,
                        })
                    })?,
                }),
                t => return Err(bad(&format!("listing tag {t}"))),
            };
            Ok(VolumeListing { volume: v, listing })
        })?,
    })
}

fn frame(e: &mut Enc, f: &Frame) {
    e.u32(f.width);
    e.u32(f.height);
    e.len(f.pixels.len());
    let at = e.0.len();
    e.0.resize(at + f.pixels.len() * 2, 0);
    for (b, p) in e.0[at..].as_chunks_mut::<2>().0.iter_mut().zip(&f.pixels) {
        *b = p.to_le_bytes();
    }
    e.u8(f.madctl);
    e.bool(f.display_on);
    e.bool(f.sleeping);
    e.bool(f.inverted);
    e.u64(f.te_pulses);
}

fn read_frame(d: &mut Dec) -> io::Result<Frame> {
    let width = d.u32()?;
    let height = d.u32()?;
    let n = d.u32()? as usize;
    let raw = d.take(n.checked_mul(2).ok_or_else(short)?)?;
    let pixels = raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    Ok(Frame {
        width,
        height,
        pixels,
        madctl: d.u8()?,
        display_on: d.bool()?,
        sleeping: d.bool()?,
        inverted: d.bool()?,
        te_pulses: d.u64()?,
    })
}

fn status(e: &mut Enc, s: &Status) {
    e.str(&s.platform);
    e.str(s.model.name());
    e.u64(s.guest_ns);
    e.opt(&s.speed, |e, v| e.f64(*v));
    e.bool(s.paused);
    e.bool(s.throttled);
    e.bool(s.recording);
    e.u8(s.power.mode);
    let b = &s.power.battery;
    e.u8(b.state);
    e.u8(b.charge);
    e.u8(b.temp_c as u8);
    e.u16(b.current_ma as u16);
    e.u16(b.mv);
    e.u32(s.audio_rate);
    e.f64(s.audio_fill_ms);
    e.u64(s.audio_underruns);
    e.bool(s.audio_paced);
    e.u64(s.inputs);
    e.str(&s.message);
    e.opt(&s.stopped, |e, v| e.str(v));
    e.vec(&s.breaks, |e, b| {
        e.u8(b.0);
        e.u32(b.1);
    });
    e.opt(&s.hit, |e, b| {
        e.u8(b.0);
        e.u32(b.1);
    });
    e.vec(&s.watchpoints, watch_point);
    e.opt(&s.watch_hit, |e, w| {
        e.u8(w.core);
        e.u32(w.at);
        e.u32(w.pc);
        e.u32(w.addr);
        e.u8(w.bytes);
        e.bool(w.store);
        e.opt(&w.old, |e, v| e.u64(*v));
        e.u64(w.value);
    });
    e.opt(&s.gdb, |e, v| e.str(v));
    e.opt(&s.rewind, |e, &(n, oldest, bytes)| {
        e.u32(n);
        e.u64(oldest);
        e.u64(bytes);
    });
    e.opt(&s.timeline, |e, t| {
        e.vec(&t.checkpoints, |e, &v| e.u64(v));
        e.vec(&t.hits, |e, &(ns, pos)| {
            e.u64(ns);
            e.u64(pos);
        });
        e.u64(t.now_ns);
    });
    e.opt(&s.video, |e, v| e.u64(*v));
    e.opt(&s.video_saved, |e, v| e.str(v));
    e.opt(&s.startup, |e, u| {
        e.str(&u.phase);
        e.str(&u.detail);
        e.opt(&u.progress, |e, p| e.u32(p.to_bits()));
    });
}

fn watch_point(e: &mut Enc, w: &WatchPoint) {
    e.u8(w.core);
    e.u32(w.addr);
    e.u32(w.len);
    e.bool(w.load);
    e.bool(w.store);
}

fn read_watch_point(d: &mut Dec) -> io::Result<WatchPoint> {
    Ok(WatchPoint {
        core: d.u8()?,
        addr: d.u32()?,
        len: d.u32()?,
        load: d.bool()?,
        store: d.bool()?,
    })
}

fn read_status(d: &mut Dec) -> io::Result<Status> {
    Ok(Status {
        platform: d.str()?,
        model: images::Model::parse(&d.str()?).map_err(|e| bad(&e))?,
        guest_ns: d.u64()?,
        speed: d.opt(|d| d.f64())?,
        paused: d.bool()?,
        throttled: d.bool()?,
        recording: d.bool()?,
        power: Power {
            mode: d.u8()?,
            battery: Battery {
                state: d.u8()?,
                charge: d.u8()?,
                temp_c: d.u8()? as i8,
                current_ma: d.u16()? as i16,
                mv: d.u16()?,
            },
        },
        audio_rate: d.u32()?,
        audio_fill_ms: d.f64()?,
        audio_underruns: d.u64()?,
        audio_paced: d.bool()?,
        inputs: d.u64()?,
        message: d.str()?,
        stopped: d.opt(|d| d.str())?,
        breaks: d.vec(|d| Ok((d.u8()?, d.u32()?)))?,
        hit: d.opt(|d| Ok((d.u8()?, d.u32()?)))?,
        watchpoints: d.vec(read_watch_point)?,
        watch_hit: d.opt(|d| {
            Ok(WatchStop {
                core: d.u8()?,
                at: d.u32()?,
                pc: d.u32()?,
                addr: d.u32()?,
                bytes: d.u8()?,
                store: d.bool()?,
                old: d.opt(|d| d.u64())?,
                value: d.u64()?,
            })
        })?,
        gdb: d.opt(|d| d.str())?,
        rewind: d.opt(|d| Ok((d.u32()?, d.u64()?, d.u64()?)))?,
        timeline: d.opt(|d| {
            Ok(crate::rewind::Timeline {
                checkpoints: d.vec(|d| d.u64())?,
                hits: d.vec(|d| Ok((d.u64()?, d.u64()?)))?,
                now_ns: d.u64()?,
            })
        })?,
        video: d.opt(|d| d.u64())?,
        video_saved: d.opt(|d| d.str())?,
        startup: d.opt(|d| {
            Ok(Startup {
                phase: d.str()?,
                detail: d.str()?,
                progress: d.opt(|d| Ok(f32::from_bits(d.u32()?)))?,
            })
        })?,
    })
}

fn pairs(e: &mut Enc, v: &[(String, String)]) {
    e.vec(v, |e, (a, b)| {
        e.str(a);
        e.str(b);
    });
}

fn read_pairs(d: &mut Dec) -> io::Result<Vec<(String, String)>> {
    d.vec(|d| Ok((d.str()?, d.str()?)))
}

fn metrics(e: &mut Enc, m: &Metrics) {
    e.u64(m.guest_ns);
    e.vec(&m.cores, |e, c| {
        e.str(&c.name);
        e.u64(c.hz);
        e.u64(c.executed);
        e.opt(&c.instructions, |e, v| e.u64(*v));
        e.u32(c.pc);
        e.u32(c.sp);
        e.u32(c.ipend);
        e.u8(match c.run {
            CoreRun::Running => 0,
            CoreRun::Idle => 1,
            CoreRun::Halted => 2,
        });
        e.vec(&c.top, |e, p| {
            e.str(&p.name);
            e.str(&p.at);
            e.u32(p.samples);
        });
        e.u32(c.samples);
        e.vec(&c.regions, |e, r| {
            e.str(&r.name);
            e.u32(r.base);
            e.u32(r.size);
            e.opt(&r.written, |e, v| e.u64(*v));
        });
        e.opt(&c.translator, |e, t| {
            e.u64(t.blocks as u64);
            e.u64(t.compiled);
            e.u64(t.compile_us);
            e.u64(t.cache_hits);
            e.u64(t.cache_misses);
            e.u64(t.code_bytes as u64);
            e.u64(t.invalidations);
        });
    });
    pairs(e, &m.io);
    pairs(e, &m.watches);
}

fn read_metrics(d: &mut Dec) -> io::Result<Metrics> {
    let guest_ns = d.u64()?;
    let cores = d.vec(|d| {
        Ok(CoreMetrics {
            name: d.str()?,
            hz: d.u64()?,
            executed: d.u64()?,
            instructions: d.opt(|d| d.u64())?,
            pc: d.u32()?,
            sp: d.u32()?,
            ipend: d.u32()?,
            run: match d.u8()? {
                0 => CoreRun::Running,
                1 => CoreRun::Idle,
                2 => CoreRun::Halted,
                t => return Err(bad(&format!("core run {t}"))),
            },
            top: d.vec(|d| {
                Ok(Place {
                    name: d.str()?,
                    at: d.str()?,
                    samples: d.u32()?,
                })
            })?,
            samples: d.u32()?,
            regions: d.vec(|d| {
                Ok(RegionUse {
                    name: d.str()?,
                    base: d.u32()?,
                    size: d.u32()?,
                    written: d.opt(|d| d.u64())?,
                })
            })?,
            translator: d.opt(|d| {
                Ok(TranslatorFigures {
                    blocks: d.u64()? as usize,
                    compiled: d.u64()?,
                    compile_us: d.u64()?,
                    cache_hits: d.u64()?,
                    cache_misses: d.u64()?,
                    code_bytes: d.u64()? as usize,
                    invalidations: d.u64()?,
                })
            })?,
        })
    })?;
    Ok(Metrics {
        guest_ns,
        cores,
        io: read_pairs(d)?,
        watches: read_pairs(d)?,
    })
}

/// How the TX-6 is: its parts one after the other, the display's points as bits.
fn tx6_state(e: &mut Enc, s: &tx6::State) {
    let l = &s.look;
    let bytes = |e: &mut Enc, b: &[u8]| b.iter().for_each(|&b| e.u8(b));
    l.knob.iter().for_each(|k| bytes(e, k));
    bytes(e, &l.fader);
    bytes(e, &l.held.map(u8::from));
    e.u32(l.encoder as u32);
    l.row.iter().flatten().for_each(|d| bytes(e, d));
    l.track.iter().for_each(|d| bytes(e, d));
    bytes(e, &l.side);
    for eight in l.pixel.iter().flat_map(|r| r.chunks(8)) {
        e.u8(eight.iter().fold(0, |b, &p| b << 1 | u8::from(p != 0)));
    }
    bytes(e, &[l.display_on, l.adapter, l.power].map(u8::from));
    bytes(e, &[l.contrast, s.battery, s.socket as u8, s.listen as u8]);
    bytes(e, &s.plugs.map(|p| p as u8));
}

fn read_tx6_state(d: &mut Dec) -> io::Result<tx6::State> {
    fn fill(d: &mut Dec, to: &mut [u8]) -> io::Result<()> {
        for b in to {
            *b = d.u8()?;
        }
        Ok(())
    }
    let mut l = tx6::Look::default();
    for k in &mut l.knob {
        fill(d, k)?;
    }
    fill(d, &mut l.fader)?;
    for h in &mut l.held {
        *h = d.bool()?;
    }
    l.encoder = d.u32()? as i32;
    for dot in l.row.iter_mut().flatten() {
        fill(d, dot)?;
    }
    for dot in &mut l.track {
        fill(d, dot)?;
    }
    fill(d, &mut l.side)?;
    for eight in l.pixel.iter_mut().flat_map(|r| r.chunks_mut(8)) {
        let b = d.u8()?;
        for (i, p) in eight.iter_mut().enumerate() {
            *p = b >> (7 - i) & 1;
        }
    }
    (l.display_on, l.adapter, l.power) = (d.bool()?, d.bool()?, d.bool()?);
    l.contrast = d.u8()?;
    let battery = d.u8()?;
    let unknown = || bad("a TX-6 with something unknown plugged in");
    let socket = tx6::Socket::of(d.u8()?.into()).ok_or_else(unknown)?;
    let listen = tx6::Listen::of(d.u8()?.into()).ok_or_else(unknown)?;
    let mut plugs = [tx6::Plug::default(); 6];
    for p in &mut plugs {
        *p = tx6::Plug::of(d.u8()?.into()).ok_or_else(unknown)?;
    }
    Ok(tx6::State {
        look: l,
        socket,
        listen,
        plugs,
        battery,
    })
}

/// A published snapshot as bytes (without the length). The frame and the monitors' numbers are
/// sent as `p` holds them (the sender leaves out what has not changed since the last message);
/// `seq` is each side's own.
pub fn encode_published(p: &Published) -> Vec<u8> {
    let mut e = Enc::default();
    e.u8(0x80);
    e.opt(&p.frame, |e, f| frame(e, f));
    e.u64(p.te_pulses);
    for l in &p.leds {
        e.u16(*l);
    }
    e.opt(&p.unit, |e, u| tx6_state(e, u));
    status(&mut e, &p.status);
    e.vec(&p.midi_out, |e, m| e.bytes(m));
    e.vec(&p.usb_midi_out, |e, m| e.bytes(m));
    e.opt(&p.audio, |e, a| {
        e.u32(a.rate);
        e.f64(a.latency_ms);
        e.u64(a.underruns);
        e.u64(a.overrun_frames);
    });
    e.opt(&p.metrics, |e, m| metrics(e, m));
    meter(&mut e, &p.meter);
    e.opt(&p.debug, debug_view);
    e.opt(&p.names, |e, v| {
        e.vec(v, |e, s| {
            e.u32(s.addr);
            e.u32(s.size);
            e.u8(match s.kind {
                SymKind::Func => 0,
                SymKind::Data => 1,
            });
            e.str(&s.name);
        })
    });
    e.opt(&p.storage, storage_listing);
    e.0
}

fn debug_command(e: &mut Enc, d: &DebugCommand) {
    match d {
        DebugCommand::Break { core, addr } => {
            e.u8(1);
            e.u8(*core);
            e.u32(*addr);
        }
        DebugCommand::Unbreak { core, addr } => {
            e.u8(2);
            e.u8(*core);
            e.u32(*addr);
        }
        DebugCommand::ClearBreaks => e.u8(3),
        DebugCommand::Step { core, count } => {
            e.u8(4);
            e.u8(*core);
            e.u32(*count);
        }
        DebugCommand::Continue => e.u8(5),
        DebugCommand::View(v) => {
            e.u8(6);
            e.opt(v, |e, r| {
                e.u8(r.mem_core);
                match r.mem {
                    MemAt::Addr(a) => {
                        e.u8(0);
                        e.u32(a);
                    }
                    MemAt::Reg(n) => {
                        e.u8(1);
                        e.u8(n);
                    }
                }
                e.u32(r.mem_len);
            });
        }
        DebugCommand::SendNames => e.u8(7),
        DebugCommand::Watch(w) => {
            e.u8(8);
            watch_point(e, w);
        }
        DebugCommand::Unwatch { core, addr } => {
            e.u8(9);
            e.u8(*core);
            e.u32(*addr);
        }
        DebugCommand::ClearWatches => e.u8(10),
        DebugCommand::AddWatch {
            name,
            core,
            addr,
            width,
        } => {
            e.u8(11);
            e.str(name);
            e.u8(*core);
            e.u32(*addr);
            e.u8(*width);
        }
        DebugCommand::RemoveWatch { name } => {
            e.u8(12);
            e.str(name);
        }
        DebugCommand::Rewind { ms } => {
            e.u8(13);
            e.u64(*ms);
        }
        DebugCommand::ReverseContinue => e.u8(14),
        DebugCommand::ReverseStep { core } => {
            e.u8(15);
            e.u8(*core);
        }
        DebugCommand::Goto { ns, pos } => {
            e.u8(16);
            e.u64(*ns);
            e.opt(pos, |e, &p| e.u64(p));
        }
    }
}

fn read_debug_command(d: &mut Dec) -> io::Result<DebugCommand> {
    Ok(match d.u8()? {
        1 => DebugCommand::Break {
            core: d.u8()?,
            addr: d.u32()?,
        },
        2 => DebugCommand::Unbreak {
            core: d.u8()?,
            addr: d.u32()?,
        },
        3 => DebugCommand::ClearBreaks,
        4 => DebugCommand::Step {
            core: d.u8()?,
            count: d.u32()?,
        },
        5 => DebugCommand::Continue,
        6 => DebugCommand::View(d.opt(|d| {
            Ok(ViewRequest {
                mem_core: d.u8()?,
                mem: match d.u8()? {
                    0 => MemAt::Addr(d.u32()?),
                    1 => MemAt::Reg(d.u8()?),
                    t => return Err(bad(&format!("memory view tag {t}"))),
                },
                mem_len: d.u32()?,
            })
        })?),
        7 => DebugCommand::SendNames,
        8 => DebugCommand::Watch(read_watch_point(d)?),
        9 => DebugCommand::Unwatch {
            core: d.u8()?,
            addr: d.u32()?,
        },
        10 => DebugCommand::ClearWatches,
        11 => DebugCommand::AddWatch {
            name: d.str()?,
            core: d.u8()?,
            addr: d.u32()?,
            width: d.u8()?,
        },
        12 => DebugCommand::RemoveWatch { name: d.str()? },
        13 => DebugCommand::Rewind { ms: d.u64()? },
        14 => DebugCommand::ReverseContinue,
        15 => DebugCommand::ReverseStep { core: d.u8()? },
        16 => DebugCommand::Goto {
            ns: d.u64()?,
            pos: d.opt(|d| d.u64())?,
        },
        t => return Err(bad(&format!("debug command tag {t}"))),
    })
}

fn core_run(e: &mut Enc, r: CoreRun) {
    e.u8(match r {
        CoreRun::Running => 0,
        CoreRun::Idle => 1,
        CoreRun::Halted => 2,
    });
}

fn read_core_run(d: &mut Dec) -> io::Result<CoreRun> {
    match d.u8()? {
        0 => Ok(CoreRun::Running),
        1 => Ok(CoreRun::Idle),
        2 => Ok(CoreRun::Halted),
        t => Err(bad(&format!("core run {t}"))),
    }
}

fn debug_view(e: &mut Enc, v: &DebugView) {
    e.vec(&v.cores, |e, c| {
        e.str(&c.name);
        // the registers as the GDB stub's `g` payload (`gdb::regs`)
        e.bytes(&gdb::regs::all(&c.regs));
        core_run(e, c.run);
        e.u32(c.code_at);
        e.bytes(&c.code);
        e.vec(&c.frames, |e, f| {
            e.u32(f.fp);
            e.u32(f.ret);
        });
        e.u8(match c.frames_end {
            Unwound::Outermost => 0,
            Unwound::Misaligned => 1,
            Unwound::NotMemory => 2,
            Unwound::NotUp => 3,
            Unwound::BadReturn => 4,
            Unwound::Limit => 5,
        });
        e.vec(&c.history, |e, &(pc, len)| {
            e.u32(pc);
            e.u8(len);
        });
    });
    e.opt(&v.mem, |e, m| {
        e.u8(m.core);
        e.u32(m.addr);
        e.opt(&m.bytes, |e, b| e.bytes(b));
    });
}

fn read_debug_view(d: &mut Dec) -> io::Result<DebugView> {
    Ok(DebugView {
        cores: d.vec(|d| {
            let name = d.str()?;
            let mut regs = Regs::default();
            if !gdb::regs::set_all(&mut regs, &d.bytes()?) {
                return Err(bad("registers of the wrong length"));
            }
            Ok(CoreView {
                name,
                regs,
                run: read_core_run(d)?,
                code_at: d.u32()?,
                code: d.bytes()?,
                frames: d.vec(|d| {
                    Ok(StackFrame {
                        fp: d.u32()?,
                        ret: d.u32()?,
                    })
                })?,
                frames_end: match d.u8()? {
                    0 => Unwound::Outermost,
                    1 => Unwound::Misaligned,
                    2 => Unwound::NotMemory,
                    3 => Unwound::NotUp,
                    4 => Unwound::BadReturn,
                    5 => Unwound::Limit,
                    t => return Err(bad(&format!("unwind end {t}"))),
                },
                history: d.vec(|d| Ok((d.u32()?, d.u8()?)))?,
            })
        })?,
        mem: d.opt(|d| {
            Ok(MemView {
                core: d.u8()?,
                addr: d.u32()?,
                bytes: d.opt(|d| d.bytes())?,
            })
        })?,
    })
}

fn meter(e: &mut Enc, m: &Meter) {
    e.u64(m.frames);
    for c in 0..2 {
        e.u32(m.peak[c].to_bits());
        e.f64(m.sum_sq[c]);
        e.u64(m.clipped[c]);
    }
    e.u32(m.rate);
    e.vec(&m.scope, |e, s| {
        e.u32(s[0].to_bits());
        e.u32(s[1].to_bits());
    });
}

fn read_meter(d: &mut Dec) -> io::Result<Meter> {
    let mut m = Meter {
        frames: d.u64()?,
        ..Meter::default()
    };
    for c in 0..2 {
        m.peak[c] = f32::from_bits(d.u32()?);
        m.sum_sq[c] = d.f64()?;
        m.clipped[c] = d.u64()?;
    }
    m.rate = d.u32()?;
    m.scope = d.vec(|d| Ok([f32::from_bits(d.u32()?), f32::from_bits(d.u32()?)]))?;
    Ok(m)
}

/// A published snapshot from bytes.
pub fn decode_published(b: &[u8]) -> io::Result<Published> {
    let mut d = Dec::new(b);
    if d.u8()? != 0x80 {
        return Err(bad("not a published snapshot"));
    }
    let frame = d.opt(read_frame)?.map(Arc::new);
    let te_pulses = d.u64()?;
    let mut leds = [0u16; LEDS];
    for l in &mut leds {
        *l = d.u16()?;
    }
    let p = Published {
        seq: 0,
        frame,
        te_pulses,
        leds,
        unit: d.opt(read_tx6_state)?.map(Arc::new),
        status: read_status(&mut d)?,
        midi_out: d.vec(|d| d.bytes())?,
        usb_midi_out: d.vec(|d| d.bytes())?,
        audio: d.opt(|d| {
            Ok(AudioReport {
                rate: d.u32()?,
                latency_ms: d.f64()?,
                underruns: d.u64()?,
                overrun_frames: d.u64()?,
            })
        })?,
        metrics: d.opt(read_metrics)?.map(Arc::new),
        meter: read_meter(&mut d)?,
        debug: d.opt(read_debug_view)?,
        names: d.opt(|d| {
            d.vec(|d| {
                Ok(Sym {
                    addr: d.u32()?,
                    size: d.u32()?,
                    kind: match d.u8()? {
                        0 => SymKind::Func,
                        1 => SymKind::Data,
                        t => return Err(bad(&format!("symbol kind {t}"))),
                    },
                    name: d.str()?,
                })
            })
        })?,
        storage: d.opt(read_storage_listing)?,
    };
    d.end()?;
    Ok(p)
}

/// Write one message: its length, then its bytes.
pub fn write_message(w: &mut impl Write, body: &[u8]) -> io::Result<()> {
    let n = u32::try_from(body.len()).map_err(|_| bad("message over 4 GiB"))?;
    w.write_all(&n.to_le_bytes())?;
    w.write_all(body)?;
    w.flush()
}

/// Read one message into `buf`; `Ok(false)` at a clean end of the stream (the other process
/// closed it between messages).
pub fn read_message(r: &mut impl Read, buf: &mut Vec<u8>) -> io::Result<bool> {
    let mut n = [0u8; 4];
    match r.read_exact(&mut n) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(false),
        Err(e) => return Err(e),
    }
    let n = u32::from_le_bytes(n) as usize;
    if n > MAX_MESSAGE {
        return Err(bad(&format!("message of {n} bytes")));
    }
    buf.resize(n, 0);
    r.read_exact(buf)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Published {
        Published {
            frame: Some(Arc::new(Frame {
                width: 3,
                height: 2,
                pixels: vec![0, 1, 0xf800, 0x07e0, 0x001f, 0xffff],
                madctl: 0x08,
                display_on: true,
                sleeping: false,
                inverted: true,
                te_pulses: 12345,
            })),
            seq: 0,
            te_pulses: 12399,
            unit: None,
            leds: std::array::from_fn(|i| ((i as u16) * 3) | (0x8000 * (i as u16 & 1))),
            status: Status {
                platform: "OS BOARD (translator)".into(),
                model: images::Model::Op1Field,
                guest_ns: 3_600_000_123,
                speed: Some(1.25),
                paused: false,
                throttled: true,
                recording: true,
                power: Power {
                    mode: 0x10,
                    battery: Battery {
                        state: 2,
                        charge: 87,
                        temp_c: -5,
                        current_ma: -420,
                        mv: 4012,
                    },
                },
                audio_rate: 48_000,
                audio_fill_ms: 81.5,
                audio_underruns: 3,
                audio_paced: true,
                inputs: 42,
                message: "snapshot save: ok".into(),
                stopped: None,
                breaks: vec![(0, 0x8d00_1234), (1, 0x0800_0000)],
                hit: Some((1, 0x0800_0000)),
                watchpoints: vec![WatchPoint {
                    core: 0,
                    addr: 0xff80_0000,
                    len: 4,
                    load: false,
                    store: true,
                }],
                watch_hit: Some(WatchStop {
                    core: 0,
                    at: 0x8d00_0010,
                    pc: 0x8d00_000c,
                    addr: 0xff80_0002,
                    bytes: 2,
                    store: true,
                    old: Some(0xbeef),
                    value: 0x1234,
                }),
                gdb: Some("127.0.0.1:50123".into()),
                rewind: Some((12, 3_500_000_000, 120 << 20)),
                timeline: Some(crate::rewind::Timeline {
                    checkpoints: vec![3_500_000_000, 4_000_000_000],
                    hits: vec![(3_700_000_000, 123_456_789)],
                    now_ns: 4_200_000_000,
                }),
                video: Some(12_000_000_000),
                video_saved: Some("video: saved /m/emu-xy-video.mp4".into()),
                startup: Some(
                    Startup::new("Translating the firmware ahead of time", "master core").at(0.4),
                ),
            },
            midi_out: vec![vec![0x90, 60, 100], vec![0xf0, 1, 2, 0xf7]],
            usb_midi_out: vec![vec![0x80, 60, 0]],
            audio: Some(AudioReport {
                rate: 48_000,
                latency_ms: 92.5,
                underruns: 1,
                overrun_frames: 2,
            }),
            metrics: Some(Arc::new(Metrics {
                guest_ns: 3_600_000_000,
                cores: vec![CoreMetrics {
                    name: "master".into(),
                    hz: 400_000_000,
                    executed: 99,
                    instructions: Some(98),
                    pc: 0xffa0_0000,
                    sp: 0xff80_1000,
                    ipend: 0x10,
                    run: CoreRun::Idle,
                    top: vec![Place {
                        name: "0xffa00000..0xffa00040".into(),
                        at: "+0x10".into(),
                        samples: 5,
                    }],
                    samples: 100,
                    regions: vec![RegionUse {
                        name: "l2".into(),
                        base: 0x0800_0000,
                        size: 0x2_0000,
                        written: Some(4096),
                    }],
                    translator: Some(TranslatorFigures {
                        blocks: 10,
                        compiled: 11,
                        compile_us: 12,
                        cache_hits: 13,
                        cache_misses: 14,
                        code_bytes: 15,
                        invalidations: 16,
                    }),
                }],
                io: vec![("spi".into(), "3 words".into())],
                watches: vec![],
            })),
            meter: Meter {
                frames: 4800,
                peak: [0.5, 1.0],
                sum_sq: [600.25, 1e-9],
                clipped: [0, 3],
                rate: 48_000,
                scope: vec![[0.25, -0.125], [-1.0, f32::MIN_POSITIVE]],
            },
            debug: Some(DebugView {
                cores: vec![CoreView {
                    name: "slave".into(),
                    regs: Regs {
                        r: [1, 2, 3, 4, 5, 6, 7, 0xffff_ffff],
                        a0: 0xff_1234_5678,
                        pc: 0x0800_0000,
                        ipend: 0x10,
                        cycles2: 9,
                        ..Regs::default()
                    },
                    run: CoreRun::Halted,
                    code_at: 0x07ff_ffc0,
                    code: vec![0x10, 0x00, 0x00, 0x00],
                    frames: vec![StackFrame {
                        fp: 0x1180_7ff8,
                        ret: 0x8d00_1236,
                    }],
                    frames_end: Unwound::NotUp,
                    history: vec![(0x0800_0000, 2), (0x0800_0010, 4)],
                }],
                mem: Some(MemView {
                    core: 1,
                    addr: 0x1180_7ff0,
                    bytes: None,
                }),
            }),
            names: Some(vec![
                Sym {
                    addr: 0x8000_0000,
                    size: 0x40,
                    kind: SymKind::Func,
                    name: "main".into(),
                },
                Sym {
                    addr: 4,
                    size: 0,
                    kind: SymKind::Data,
                    name: String::new(),
                },
            ]),
            storage: Some(StorageListing {
                stored: Some(("/u/storage/board-1.emmc".into(), true)),
                changed: true,
                volumes: vec![
                    VolumeListing {
                        volume: Volume::Yaffs,
                        listing: Ok(Listing {
                            nodes: vec![
                                Node {
                                    parent: 0,
                                    name: "content".into(),
                                    kind: Kind::Dir,
                                    size: 0,
                                    mtime: 0x5f00_0000,
                                },
                                Node {
                                    parent: 1,
                                    name: "op1.json".into(),
                                    kind: Kind::File,
                                    size: 1234,
                                    mtime: -1,
                                },
                                Node {
                                    parent: 1,
                                    name: "ln".into(),
                                    kind: Kind::Link,
                                    size: 0,
                                    mtime: 0,
                                },
                            ],
                            used: 1 << 20,
                            free: 5 << 30,
                            label: None,
                        }),
                    },
                    VolumeListing {
                        volume: Volume::Fat,
                        listing: Err("not formatted yet".into()),
                    },
                ],
            }),
        }
    }

    #[test]
    fn published_round_trips() {
        let p = sample();
        let q = decode_published(&encode_published(&p)).unwrap();
        assert_eq!(q.frame, p.frame);
        assert_eq!(q.te_pulses, p.te_pulses);
        assert_eq!(q.leds, p.leds);
        assert_eq!(q.status, p.status);
        assert_eq!(q.midi_out, p.midi_out);
        assert_eq!(q.usb_midi_out, p.usb_midi_out);
        assert_eq!(q.audio, p.audio);
        assert_eq!(q.metrics, p.metrics);
        assert_eq!(q.meter, p.meter);
        assert_eq!(q.debug, p.debug);
        assert_eq!(q.names, p.names);
        assert_eq!(q.storage, p.storage);
        let none = Published {
            frame: None,
            metrics: None,
            ..sample()
        };
        let q = decode_published(&encode_published(&none)).unwrap();
        assert_eq!(q.frame, None);
        assert_eq!(q.metrics, None);
    }

    #[test]
    fn a_tx6_round_trips() {
        let mut look = tx6::Look {
            knob: [[1; 6], [2; 6], [3, 4, 5, 6, 7, 8]],
            fader: [9, 10, 11, 12, 13, 14],
            encoder: -70_000,
            display_on: true,
            contrast: 99,
            adapter: false,
            power: true,
            side: [1, 2, 3],
            ..Default::default()
        };
        look.held[11] = true;
        look.row[5][4] = [7, 8];
        look.track[2] = [9, 9, 1];
        (look.pixel[0][0], look.pixel[63][47], look.pixel[20][9]) = (1, 1, 1);
        let state = tx6::State {
            look,
            socket: tx6::Socket::Computer,
            listen: tx6::Listen::Aux,
            plugs: [tx6::Plug::Tone; 6],
            battery: 3,
        };
        let p = Published {
            unit: Some(Arc::new(state)),
            ..sample()
        };
        let q = decode_published(&encode_published(&p)).unwrap();
        assert_eq!(q.unit, p.unit);
        assert_eq!(q.status, p.status);
    }

    #[test]
    fn the_startup_phase_round_trips() {
        for startup in [
            None,
            Some(Startup::new("Saving the fast-start snapshot", "")),
            Some(Startup::new("Booting to the fast-start mark", "1.800 of 3.600 s").at(0.5)),
        ] {
            let p = Published {
                status: Status {
                    startup: startup.clone(),
                    ..Status::default()
                },
                ..Published::default()
            };
            let q = decode_published(&encode_published(&p)).unwrap();
            assert_eq!(q.status.startup, startup);
        }
    }

    #[test]
    fn commands_round_trip() {
        let cs = [
            Command::Input(Input::Key {
                index: 0x33,
                down: true,
            }),
            Command::Input(Input::Ctl {
                index: 1,
                value: 0xfffd,
            }),
            Command::Input(Input::BleMidi {
                port: 1,
                bytes: vec![0x80, 0x80, 0x90, 60, 100],
            }),
            Command::UsbMidi(vec![0x90, 60, 100]),
            Command::SetPaused(true),
            Command::TogglePause,
            Command::SetThrottled(false),
            Command::SaveSnapshot("a/b.snap".into()),
            Command::LoadSnapshot("a/b.snap".into()),
            Command::StartRecording("x.rec".into()),
            Command::StopRecording,
            Command::Reload,
            Command::Restart { bootloader: false },
            Command::Restart { bootloader: true },
            Command::StartVideo("v/emu-xy-video".into()),
            Command::StopVideo,
            Command::PlayAt {
                track: 5,
                file: "a/b c.wav".into(),
            },
            Command::Storage(StorageCommand::List { force: true }),
            Command::Storage(StorageCommand::Export {
                items: vec![
                    (Volume::Fat, "kit/a.wav".into()),
                    (Volume::Yaffs, "content".into()),
                ],
                dest: "/tmp/out".into(),
            }),
            Command::Storage(StorageCommand::Add {
                volume: Volume::Fat,
                dir: "samples/mine".into(),
                sources: vec!["/a/b.wav".into(), "/a/folder".into()],
            }),
            Command::Storage(StorageCommand::Delete {
                items: vec![(Volume::Yaffs, "content/x".into())],
            }),
            Command::Storage(StorageCommand::Reset),
            Command::Storage(StorageCommand::Edit(vec![
                Edit::NewFolder((Volume::Fat, "a/b".into())),
                Edit::Add {
                    source: "/a/b.wav".into(),
                    to: (Volume::Fat, "a/b.wav".into()),
                    over: true,
                },
                Edit::Move {
                    from: (Volume::Yaffs, "x".into()),
                    to: (Volume::Fat, "y".into()),
                    over: false,
                },
                Edit::Copy {
                    from: (Volume::Fat, "y".into()),
                    to: (Volume::Fat, "y 2".into()),
                    over: false,
                },
            ])),
            Command::StartReplay("x.rec".into()),
            Command::Quit,
            Command::Detach,
            Command::Debug(DebugCommand::Break {
                core: 1,
                addr: 0xffa0_0010,
            }),
            Command::Debug(DebugCommand::Unbreak { core: 0, addr: 2 }),
            Command::Debug(DebugCommand::ClearBreaks),
            Command::Debug(DebugCommand::Step { core: 1, count: 7 }),
            Command::Debug(DebugCommand::Continue),
            Command::Debug(DebugCommand::View(None)),
            Command::Debug(DebugCommand::View(Some(ViewRequest {
                mem_core: 1,
                mem: MemAt::Reg(14),
                mem_len: 96,
            }))),
            Command::Debug(DebugCommand::View(Some(ViewRequest {
                mem_core: 0,
                mem: MemAt::Addr(0x1180_0000),
                mem_len: 16,
            }))),
            Command::Debug(DebugCommand::SendNames),
            Command::Debug(DebugCommand::Watch(WatchPoint {
                core: 1,
                addr: 0xff80_0010,
                len: 8,
                load: true,
                store: false,
            })),
            Command::Debug(DebugCommand::Unwatch {
                core: 0,
                addr: 0x1234,
            }),
            Command::Debug(DebugCommand::ClearWatches),
            Command::Debug(DebugCommand::AddWatch {
                name: "tick".into(),
                core: 1,
                addr: 0x8000_1234,
                width: 2,
            }),
            Command::Debug(DebugCommand::Rewind { ms: 1500 }),
            Command::Debug(DebugCommand::ReverseContinue),
            Command::Debug(DebugCommand::ReverseStep { core: 1 }),
            Command::Debug(DebugCommand::Goto {
                ns: 4_250_000_000,
                pos: None,
            }),
            Command::Debug(DebugCommand::Goto {
                ns: 4_250_000_000,
                pos: Some(77),
            }),
            Command::Debug(DebugCommand::RemoveWatch {
                name: "tick".into(),
            }),
        ];
        for c in cs {
            assert_eq!(decode_command(&encode_command(&c)).unwrap(), c, "{c:?}");
        }
    }

    #[test]
    fn bad_messages_are_errors() {
        let b = encode_published(&sample());
        for n in [0, 1, 5, b.len() / 2, b.len() - 1] {
            assert!(decode_published(&b[..n]).is_err(), "cut at {n}");
        }
        let mut long = b.clone();
        long.push(0);
        assert!(decode_published(&long).is_err());
        assert!(decode_command(&[99]).is_err());
        assert!(decode_command(&[]).is_err());
    }

    #[test]
    fn messages_frame_on_a_stream() {
        let mut s = Vec::new();
        write_message(&mut s, b"one").unwrap();
        write_message(&mut s, b"").unwrap();
        write_message(&mut s, b"three").unwrap();
        let mut r = &s[..];
        let mut buf = Vec::new();
        let mut got = Vec::new();
        while read_message(&mut r, &mut buf).unwrap() {
            got.push(buf.clone());
        }
        assert_eq!(got, [b"one".to_vec(), vec![], b"three".to_vec()]);
        let mut cut = &s[..5];
        assert!(read_message(&mut cut, &mut buf).is_err());
    }
}
