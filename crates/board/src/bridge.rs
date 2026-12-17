//! The slave CPU's half of the SPI bridge, as the master sees it: the `[bridge]` responder of
//! the reference boot emulator ("the slave Blackfin's half of the SPI bridge", `brRequest`,
//! `brSpiDma`, `brDmaDone`, `brMaybeLow`, `evFire` kinds 4 and 6), ported as a stand-in on the
//! master bus for runs without the second core (with it, `bridge_link` lets the slave's real
//! firmware answer).
//! Modelled at the protocol level of the firmware's `spi_bridge_bfm.c`, `spi_bridge_requests.c`
//! and `spi_bridge_exec.c` as observed on the firmware; nothing of the
//! firmware is embedded (the request codes and reply shapes are the protocol, described, not
//! copied). HRM: nothing here is a hardware register.
//!
//! What it is on the bus:
//! - a [`Device`] with no registers ([`BridgeDevice`]): it is told by the DMA model when DMA4
//!   (master → slave) or DMA5 (slave → master) completes, by the GPIO when the master releases
//!   its chip select (PC11 `DATA_SET`) and by the PINT when the master arms PA6's falling edge
//!   (`PINT0_INV_SET` bit 22); it schedules PA6's edges and the finishing of io requests as
//!   events on the timeline and drives PA6 and PC5 through the GPIO's input tokens;
//! - two [`DmaEndpoint`]s: [`BridgeTx`] on DMA4 collects the request bytes, [`BridgeRx`] on
//!   DMA5 supplies the queued reply bytes (zeros when exhausted, `bridge reply short ...`).
//!
//! The lines: PA6 (slave ready, low = ready) rises `rise` cycles after every SPI0 DMA
//! completes and falls `fall` cycles after the master has seen it high (chip select released
//! or the falling edge armed), causally, so a time jump cannot fire both edges before the
//! master reacted; PC5 (attention, low = finished requests waiting) is low while the finished
//! list is not empty. Requests 0x01/0x03/0x05/0x07/0x0a/0x20 are answered at once, 0x1e/0x1f
//! taken, io requests executed at once against the model and finished `exec` cycles later;
//! GetAsyncStatus (0x06) pops one finished request (reply after the 4-byte status) or answers
//! 0xff; a file read (0x2a) finishes chunk by chunk. The eMMC is partition images with a write
//! overlay; the file system an in-memory tree loaded from a host directory, a relative path
//! taken under `/yaffs2/`.
//!
//! Delays are core cycles converted with the device clock the board configures (the reference
//! scenario runner counts the timeline in cycles, `docs/board.md`).

use bus::{Device, DeviceCtx, DeviceId, Range};
use cpu_api::snap::{SnapRead, SnapWrite};
use devices::dma::{DmaEndpoint, Reply};
use devices::gpio::{Gpio, PORT_A, PORT_C};
use devices::util::cycles_ns;
use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Write};
use std::path::Path;
use std::rc::Rc;

/// Notification tokens the board wires to this device.
pub const TOKEN_DMA4_DONE: u64 = 0x4b52_0001;
pub const TOKEN_DMA5_DONE: u64 = 0x4b52_0002;
/// The master released its chip select (PC11 set).
pub const TOKEN_CS_RELEASED: u64 = 0x4b52_0003;
/// The master armed PA6's falling edge (`PINT0_INV_SET` bit 22).
pub const TOKEN_INV_SET: u64 = 0x4b52_0004;

/// PA6 on port A, PC5 on port C, PC11 on port C, PINT0 bit 22 = PA6.
pub const PA6: u32 = 1 << 6;
pub const PC5: u32 = 1 << 5;
pub const PC11: u32 = 1 << 11;
pub const PINT0_PA6: u32 = 1 << 22;

const EV_PA6_HIGH: u64 = 1;
const EV_PA6_LOW: u64 = 2;
const EV_FINISHED: u64 = 3 << 56;

const ENOENT: u32 = 2;
const EBADF: u32 = 9;
const EEXIST: u32 = 17;
const ENOTDIR: u32 = 20;
const EISDIR: u32 = 21;
const ENOTEMPTY: u32 = 39;

/// A node of the slave's file system.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Node {
    pub dir: bool,
    pub data: Vec<u8>,
    pub kids: BTreeMap<String, Node>,
    pub mtime: u32,
}

impl Node {
    fn new(dir: bool) -> Node {
        Node {
            dir,
            data: Vec::new(),
            kids: BTreeMap::new(),
            mtime: 0x5f5e_1000,
        }
    }

    /// Load a host directory (entries in name order).
    pub fn load_dir(path: &Path) -> std::io::Result<Node> {
        let mut n = Node::new(true);
        let mut entries: Vec<_> = std::fs::read_dir(path)?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .map(|e| e.path())
            .collect();
        entries.sort();
        for p in entries {
            let name = p
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or_default()
                .to_string();
            let kid = if p.is_dir() {
                Node::load_dir(&p)?
            } else {
                Node {
                    data: std::fs::read(&p)?,
                    ..Node::new(false)
                }
            };
            n.kids.insert(name, kid);
        }
        Ok(n)
    }

    fn write_to(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.put_u8(u8::from(self.dir))?;
        w.put_bytes(&self.data)?;
        w.put_u32(self.mtime)?;
        w.put_u32(self.kids.len() as u32)?;
        for (k, v) in &self.kids {
            w.put_str(k)?;
            v.write_to(w)?;
        }
        Ok(())
    }

    fn read_from(r: &mut dyn Read) -> std::io::Result<Node> {
        let dir = r.get_u8()? != 0;
        let data = r.get_bytes(1 << 30)?;
        let mtime = r.get_u32()?;
        let n = r.get_u32()?;
        let mut kids = BTreeMap::new();
        for _ in 0..n {
            let k = r.get_str(1 << 16)?;
            kids.insert(k, Node::read_from(r)?);
        }
        Ok(Node {
            dir,
            data,
            kids,
            mtime,
        })
    }
}

/// An open file: the path (re-resolved on use), the position and the open flags.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Fd {
    path: Vec<String>,
    pos: i64,
    flags: u32,
}

/// An open directory: the path and the next entry index.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Dir {
    path: Vec<String>,
    index: u32,
}

/// Configuration (not state): the eMMC images, the timings, the initial tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub rise: u64,
    pub fall: u64,
    pub exec: u64,
    pub boot_part_size: u64,
    pub erase_group: u64,
    /// `boot1`, `boot2`, `user` partition images.
    pub emmc: BTreeMap<String, Vec<u8>>,
    /// The slave's `/`.
    pub fs: Node,
    /// The core clock the delays are expressed at.
    pub cclk_hz: u64,
}

/// The responder's state, shared by the device and its endpoints.
pub struct State {
    cfg: Config,
    /// Request bytes received on DMA4 since the last completion.
    inbox: Vec<u8>,
    /// Reply bytes queued for DMA5.
    outbox: VecDeque<u8>,
    /// Finished io requests, in order.
    finished: VecDeque<u64>,
    fin_reply: BTreeMap<u64, Vec<u8>>,
    /// File-read continuation: {result, slot, fd, total, chunk, received}.
    fin_chunk: BTreeMap<u64, [i64; 6]>,
    fin_seq: u64,
    emmc_ov: BTreeMap<(u8, u64), Vec<u8>>,
    emmc_part: u8,
    fs: Node,
    fds: BTreeMap<i32, Fd>,
    dirs: BTreeMap<u64, Dir>,
    next_fd: i32,
    next_dir: u64,
    pa6_high: bool,
    low_pending: bool,
}

/// A shared handle.
pub type Shared = Rc<RefCell<State>>;

/// Latin-1: one char per byte (Java's `ISO_8859_1`).
fn latin1(b: &[u8]) -> String {
    b.iter().map(|&c| c as char).collect()
}

/// Java's `String.hashCode()` of a Latin-1 string.
fn java_hash(s: &str) -> i32 {
    s.chars()
        .fold(0i32, |h, c| h.wrapping_mul(31).wrapping_add(c as i32))
}

fn put32(o: &mut Vec<u8>, v: u32) {
    o.extend_from_slice(&v.to_le_bytes());
}

fn abs_path(path: &str) -> String {
    if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/yaffs2/{path}")
    }
}

fn parts(path: &str) -> Vec<String> {
    abs_path(path)
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .map(str::to_string)
        .collect()
}

impl State {
    pub fn new(cfg: Config) -> State {
        let fs = cfg.fs.clone();
        State {
            cfg,
            inbox: Vec::new(),
            outbox: VecDeque::new(),
            finished: VecDeque::new(),
            fin_reply: BTreeMap::new(),
            fin_chunk: BTreeMap::new(),
            fin_seq: 0,
            emmc_ov: BTreeMap::new(),
            emmc_part: 0,
            fs,
            fds: BTreeMap::new(),
            dirs: BTreeMap::new(),
            next_fd: 3,
            next_dir: 0x88b0_0000,
            pa6_high: false,
            low_pending: false,
        }
    }

    /// Reply bytes still queued.
    pub fn queued(&self) -> usize {
        self.outbox.len()
    }

    fn lookup(&self, p: &[String]) -> Option<&Node> {
        let mut n = &self.fs;
        for s in p {
            if !n.dir {
                return None;
            }
            n = n.kids.get(s)?;
        }
        Some(n)
    }

    fn lookup_mut(&mut self, p: &[String]) -> Option<&mut Node> {
        let mut n = &mut self.fs;
        for s in p {
            if !n.dir {
                return None;
            }
            n = n.kids.get_mut(s)?;
        }
        Some(n)
    }

    fn parent_mut(&mut self, p: &[String]) -> Option<&mut Node> {
        if p.is_empty() {
            return None;
        }
        let n = self.lookup_mut(&p[..p.len() - 1])?;
        n.dir.then_some(n)
    }

    fn emmc_sector(&self, sec: u64) -> Vec<u8> {
        if let Some(o) = self.emmc_ov.get(&(self.emmc_part, sec)) {
            return o.clone();
        }
        let key = if self.emmc_part == 0 {
            "user".to_string()
        } else {
            format!("boot{}", self.emmc_part)
        };
        let mut s = vec![0u8; 512];
        if let Some(f) = self.cfg.emmc.get(&key) {
            let off = sec as usize * 512;
            if off < f.len() {
                let n = 512.min(f.len() - off);
                s[..n].copy_from_slice(&f[off..off + n]);
            }
        }
        s
    }

    fn queue(&mut self, b: &[u8]) {
        self.outbox.extend(b.iter().copied());
    }

    /// `[hdr][result][errno][data]`, as the master reads it.
    fn io_reply(cmd: u32, slot: u32, result: i64, err: u32, data: Option<&[u8]>) -> Vec<u8> {
        let mut o = Vec::new();
        put32(&mut o, cmd | slot << 8);
        put32(&mut o, result as u32);
        if data.is_none() || cmd == 0x2a {
            if cmd != 0x2a || result < 0 {
                put32(&mut o, err);
            }
        } else {
            put32(&mut o, err);
        }
        if let Some(d) = data {
            o.extend_from_slice(d);
            while o.len() % 4 != 0 {
                o.push(0);
            }
        }
        o
    }

    fn finish_later(&mut self, ctx: &mut DeviceCtx<'_>, reply: Vec<u8>, chunk: Option<[i64; 6]>) {
        let id = self.fin_seq;
        self.fin_seq += 1;
        self.fin_reply.insert(id, reply);
        if let Some(c) = chunk {
            self.fin_chunk.insert(id, c);
        }
        ctx.schedule(cycles_ns(self.cfg.exec, self.cfg.cclk_hz), EV_FINISHED | id);
    }

    /// The next piece of a 0x2a read; `c` = {result, slot, fd, total, chunk, received}.
    fn file_chunk(&mut self, c: &mut [i64; 6]) -> Vec<u8> {
        let slot = c[1] as u32;
        let want = (c[3] - c[5]).min(c[4]);
        let Some(fd) = self.fds.get(&(c[2] as i32)).cloned() else {
            return State::io_reply(0x2a, slot, -1, EBADF, None);
        };
        let Some(n) = self.lookup(&fd.path) else {
            return State::io_reply(0x2a, slot, -1, EBADF, None);
        };
        let len = n.data.len() as i64;
        let got = want.min(len - fd.pos).max(0) as usize;
        let start = fd.pos.clamp(0, len) as usize;
        let d = n.data[start..start + got].to_vec();
        if let Some(f) = self.fds.get_mut(&(c[2] as i32)) {
            f.pos += got as i64;
        }
        c[5] += got as i64;
        c[0] = got as i64;
        if got == 0 {
            State::io_reply(0x2a, slot, 0, 0, None)
        } else {
            State::io_reply(0x2a, slot, got as i64, 0, Some(&d))
        }
    }

    /// A whole request (DMA4's bytes since the last completion); `gpio`/`attention_label`
    /// drive PC5 when a GetAsyncStatus empties the finished list.
    fn request(
        &mut self,
        ctx: &mut DeviceCtx<'_>,
        input: &[u8],
        gpio: DeviceId,
        attention_label: usize,
    ) {
        if input.len() < 12 {
            return;
        }
        let w0 = u32::from_le_bytes(input[0..4].try_into().expect("4 bytes"));
        let a0 = u32::from_le_bytes(input[4..8].try_into().expect("4 bytes"));
        let a1 = u32::from_le_bytes(input[8..12].try_into().expect("4 bytes"));
        let cmd = w0 & 0xff;
        let slot = (w0 >> 8) & 0xff;
        let len = w0 >> 16;
        let pay = &input[12..];
        let path = if cmd >= 0x21
            && !matches!(cmd, 0x2a | 0x2b | 0x2c | 0x2d | 0x2f | 0x30 | 0x34 | 0x36)
        {
            let e = pay.iter().position(|&b| b == 0).unwrap_or(pay.len());
            Some(latin1(&pay[..e]))
        } else {
            None
        };
        ctx.log_fmt(format_args!(
            "bridge req {cmd:02x} slot {slot} len {len:x} args {a0:x} {a1:x}{}",
            path.as_ref().map_or(String::new(), |p| format!(" {p}"))
        ));
        let hdr = cmd | slot << 8;
        let mut o = Vec::new();
        match cmd {
            0x01 => {
                put32(&mut o, hdr);
                put32(&mut o, 0xfede_beda);
                self.queue(&o);
                return;
            }
            0x03 => {
                put32(&mut o, hdr);
                put32(&mut o, self.cfg.erase_group as u32);
                self.queue(&o);
                return;
            }
            0x05 => {
                put32(&mut o, hdr);
                put32(&mut o, self.cfg.boot_part_size as u32);
                self.queue(&o);
                return;
            }
            0x07 => {
                put32(&mut o, hdr);
                put32(&mut o, 0);
                self.queue(&o);
                ctx.log("bridge slave released");
                return;
            }
            0x0a => {
                put32(&mut o, hdr);
                put32(&mut o, !a0);
                self.queue(&o);
                return;
            }
            0x20 => {
                put32(&mut o, hdr);
                put32(&mut o, 0);
                self.queue(&o);
                return;
            }
            0x1e | 0x1f => return,
            0x06 => {
                let Some(f) = self.finished.pop_front() else {
                    put32(&mut o, 6 | 0xff << 8);
                    self.queue(&o);
                    return;
                };
                let r = self.fin_reply.remove(&f).unwrap_or_default();
                self.queue(&r);
                if let Some(mut ch) = self.fin_chunk.remove(&f) {
                    if ch[0] == ch[4] && ch[5] < ch[3] {
                        let nx = self.file_chunk(&mut ch);
                        self.finish_later(ctx, nx, Some(ch));
                    }
                }
                if self.finished.is_empty() {
                    // The reference's `setInput(2, 0x20, true, "bridge attention")`: synchronous
                    // there; here a notification the bus delivers right after this handler
                    // (depth first), before anything else this completion posts.
                    ctx.notify(gpio, Gpio::input_token(PORT_C, PC5, true, attention_label));
                }
                return;
            }
            _ => {}
        }
        let mut res: i64 = 0;
        let mut err: u32 = 0;
        let mut data: Option<Vec<u8>> = None;
        let p = path.as_deref().map(parts);
        match cmd {
            0x04 | 0x08 | 0x14 => {}
            0x09 => res = 1,
            0x18 => self.emmc_part = a0 as u8,
            0x11 => data = Some(self.emmc_sector(u64::from(a0))),
            0x12 => {
                let mut d = Vec::new();
                for s in 0..u64::from(a1) {
                    d.extend_from_slice(&self.emmc_sector(u64::from(a0) + s));
                }
                data = Some(d);
            }
            0x13 | 0x15 | 0x16 => {
                let n = if cmd == 0x15 { 1 } else { u64::from(a1) };
                let mut s = 0u64;
                while s < n && ((s + 1) * 512) as usize <= pay.len() {
                    let off = (s * 512) as usize;
                    self.emmc_ov.insert(
                        (self.emmc_part, u64::from(a0) + s),
                        pay[off..off + 512].to_vec(),
                    );
                    s += 1;
                }
            }
            0x21 => {
                if self.lookup(p.as_deref().unwrap_or(&[])).is_none() {
                    res = -1;
                    err = ENOENT;
                }
            }
            0x22 => {
                let p = p.as_deref().unwrap_or(&[]);
                let mut d = Vec::new();
                match self.lookup(p) {
                    None => {
                        res = -1;
                        err = ENOENT;
                        d.resize(0x34, 0);
                    }
                    Some(n) => {
                        let ap = abs_path(path.as_deref().unwrap_or(""));
                        put32(&mut d, 1);
                        put32(&mut d, (java_hash(&ap).wrapping_abs() & 0xffff) as u32);
                        put32(&mut d, if n.dir { 0x4000 } else { 0x8000 } | 0x1ff);
                        put32(&mut d, 1);
                        put32(&mut d, 0);
                        put32(&mut d, 0);
                        put32(&mut d, 0);
                        put32(&mut d, n.data.len() as u32);
                        put32(&mut d, 0x200);
                        put32(&mut d, n.data.len().div_ceil(512) as u32);
                        put32(&mut d, n.mtime);
                        put32(&mut d, n.mtime);
                        put32(&mut d, n.mtime);
                    }
                }
                data = Some(d);
            }
            0x23 => {
                let mut d = Vec::new();
                put32(&mut d, 0x200);
                put32(&mut d, 0x80_0000);
                put32(&mut d, 0x70_0000);
                data = Some(d);
            }
            0x31 | 0x32 => {
                let v: u64 = if cmd == 0x31 {
                    0xe000_0000
                } else {
                    0x1_0000_0000
                };
                let mut d = Vec::new();
                put32(&mut d, v as u32);
                put32(&mut d, (v >> 32) as u32);
                data = Some(d);
            }
            0x24 => {
                let ol = a1 as usize;
                let op = latin1(&pay[..ol.saturating_sub(1).min(pay.len())]);
                let mut e = ol.min(pay.len());
                while e < pay.len() && pay[e] != 0 {
                    e += 1;
                }
                let np = latin1(&pay[ol.min(pay.len())..e]);
                let (op_parts, np_parts) = (parts(&op), parts(&np));
                let exists = self.lookup(&op_parts).is_some()
                    && self.parent_mut(&np_parts).is_some()
                    && self.parent_mut(&op_parts).is_some();
                if !exists {
                    res = -1;
                    err = ENOENT;
                } else {
                    let leaf_o = op_parts.last().cloned().unwrap_or_default();
                    let leaf_n = np_parts.last().cloned().unwrap_or_default();
                    let node = self
                        .parent_mut(&op_parts)
                        .and_then(|po| po.kids.remove(&leaf_o));
                    if let (Some(n), Some(pp)) = (node, self.parent_mut(&np_parts)) {
                        pp.kids.insert(leaf_n, n);
                    }
                }
            }
            0x25 | 0x27 => {
                let p = p.as_deref().unwrap_or(&[]);
                let leaf = p.last().cloned().unwrap_or_default();
                match (self.lookup(p).cloned(), p.len()) {
                    (None, _) | (_, 0) => {
                        res = -1;
                        err = ENOENT;
                    }
                    (Some(n), _) if cmd == 0x25 && n.dir => {
                        res = -1;
                        err = EISDIR;
                    }
                    (Some(n), _) if cmd == 0x27 && !n.dir => {
                        res = -1;
                        err = ENOTDIR;
                    }
                    (Some(n), _) if cmd == 0x27 && !n.kids.is_empty() => {
                        res = -1;
                        err = ENOTEMPTY;
                    }
                    _ => match self.parent_mut(p) {
                        Some(pp) => {
                            pp.kids.remove(&leaf);
                        }
                        None => {
                            res = -1;
                            err = ENOENT;
                        }
                    },
                }
            }
            0x26 => {
                let p = p.as_deref().unwrap_or(&[]);
                let leaf = p.last().cloned().unwrap_or_default();
                match self.parent_mut(p) {
                    None => {
                        res = -1;
                        err = ENOENT;
                    }
                    Some(pp) if pp.kids.contains_key(&leaf) => {
                        res = -1;
                        err = EEXIST;
                    }
                    Some(pp) => {
                        pp.kids.insert(leaf, Node::new(true));
                    }
                }
            }
            0x28 | 0x34 | 0x35 | 0x36 => {}
            0x29 => {
                let p = p.as_deref().unwrap_or(&[]).to_vec();
                let fl = a0;
                let leaf = p.last().cloned().unwrap_or_default();
                let mut exists = self.lookup(&p).is_some();
                let mut excl = false;
                if !exists && fl & 0x40 != 0 {
                    if let Some(pp) = self.parent_mut(&p) {
                        pp.kids.insert(leaf, Node::new(false));
                        exists = true;
                    }
                } else if exists && fl & 0xc0 == 0xc0 {
                    excl = true;
                }
                if excl {
                    res = -1;
                    err = EEXIST;
                } else if !exists {
                    res = -1;
                    err = ENOENT;
                } else {
                    let n = self.lookup_mut(&p).expect("exists");
                    if n.dir && fl & 3 != 0 {
                        res = -1;
                        err = EISDIR;
                    } else {
                        if fl & 0x200 != 0 && fl & 3 != 0 {
                            n.data.clear();
                        }
                        let len = n.data.len() as i64;
                        let fd = self.next_fd;
                        self.next_fd += 1;
                        self.fds.insert(
                            fd,
                            Fd {
                                path: p.clone(),
                                pos: if fl & 0x400 != 0 { len } else { 0 },
                                flags: fl,
                            },
                        );
                        res = i64::from(fd);
                    }
                }
            }
            0x2a => {
                let mut c = [
                    0i64,
                    i64::from(slot),
                    i64::from(a0),
                    i64::from(a1),
                    i64::from(len),
                    0,
                ];
                let r = self.file_chunk(&mut c);
                self.finish_later(ctx, r, Some(c));
                return;
            }
            0x2b => match self.fds.get(&(a0 as i32)).cloned() {
                None => {
                    res = -1;
                    err = EBADF;
                }
                Some(fd) => {
                    let cnt = (a1 as usize).min(pay.len());
                    let pos = fd.pos.max(0) as usize;
                    match self.lookup_mut(&fd.path) {
                        None => {
                            res = -1;
                            err = EBADF;
                        }
                        Some(n) => {
                            if n.data.len() < pos + cnt {
                                n.data.resize(pos + cnt, 0);
                            }
                            n.data[pos..pos + cnt].copy_from_slice(&pay[..cnt]);
                            if let Some(f) = self.fds.get_mut(&(a0 as i32)) {
                                f.pos += cnt as i64;
                            }
                            res = cnt as i64;
                        }
                    }
                }
            },
            0x2c => match self.fds.get(&(a0 as i32)).cloned() {
                None => {
                    res = -1;
                    err = EBADF;
                }
                Some(fd) => {
                    let whence = len as u16 as i16;
                    let size = self.lookup(&fd.path).map_or(0, |n| n.data.len() as i64);
                    let base = match whence {
                        0 => 0,
                        1 => fd.pos,
                        _ => size,
                    };
                    let np = base + i64::from(a1 as i32);
                    if let Some(f) = self.fds.get_mut(&(a0 as i32)) {
                        f.pos = np;
                    }
                    res = np;
                }
            },
            0x2d => {
                if self.fds.remove(&(a0 as i32)).is_none() {
                    res = -1;
                    err = EBADF;
                }
            }
            0x2e => {
                let p = p.as_deref().unwrap_or(&[]).to_vec();
                match self.lookup(&p) {
                    Some(n) if n.dir => {
                        let h = self.next_dir;
                        self.next_dir += 0x200;
                        self.dirs.insert(h, Dir { path: p, index: 0 });
                        res = h as i64;
                    }
                    other => {
                        res = 0;
                        err = if other.is_none() { ENOENT } else { ENOTDIR };
                    }
                }
            }
            0x2f => {
                let mut d = vec![0u8; 0x10c];
                match self.dirs.get(&u64::from(a0)).cloned() {
                    None => {
                        res = 0;
                        err = EBADF;
                    }
                    Some(dir) => {
                        let entry = self
                            .lookup(&dir.path)
                            .and_then(|n| n.kids.iter().nth(dir.index as usize))
                            .map(|(k, v)| (k.clone(), v.dir));
                        match entry {
                            None => {
                                res = 0;
                                err = 0;
                            }
                            Some((name, is_dir)) => {
                                let ix = dir.index + 1;
                                if let Some(dd) = self.dirs.get_mut(&u64::from(a0)) {
                                    dd.index = ix;
                                }
                                d[0..4].copy_from_slice(&(ix + 0x100).to_le_bytes());
                                d[4..8].copy_from_slice(&ix.to_le_bytes());
                                d[8..10].copy_from_slice(&0x10cu16.to_le_bytes());
                                d[0xa] = if is_dir { 4 } else { 8 };
                                let nm = name.as_bytes();
                                let n = nm.len().min(256);
                                d[0xb..0xb + n].copy_from_slice(&nm[..n]);
                                res = ((self.next_dir + 0x1000) & 0xffff_ffff) as i64;
                            }
                        }
                    }
                }
                data = Some(d);
            }
            0x30 => {
                if self.dirs.remove(&u64::from(a0)).is_none() {
                    res = -1;
                }
            }
            _ => {
                ctx.log_fmt(format_args!("bridge: unmodelled request {cmd:02x}"));
                res = -1;
                err = 88;
            }
        }
        let r = State::io_reply(cmd, slot, res, err, data.as_deref());
        self.finish_later(ctx, r, None);
    }
}

/// The device: events and notifications; no registers.
pub struct BridgeDevice {
    st: Shared,
    gpio: DeviceId,
    pa6_label: usize,
    attention_label: usize,
}

impl BridgeDevice {
    /// Driving PA6 and PC5 through `gpio`, logged under the given label indices
    /// ([`Gpio::add_label`]: `bridge pa6`, `bridge attention`).
    pub fn new(
        st: Shared,
        gpio: DeviceId,
        pa6_label: usize,
        attention_label: usize,
    ) -> BridgeDevice {
        BridgeDevice {
            st,
            gpio,
            pa6_label,
            attention_label,
        }
    }

    fn maybe_low(&self, ctx: &mut DeviceCtx<'_>) {
        let mut s = self.st.borrow_mut();
        if s.low_pending || !s.pa6_high {
            return;
        }
        s.low_pending = true;
        ctx.schedule(cycles_ns(s.cfg.fall, s.cfg.cclk_hz), EV_PA6_LOW);
    }

    fn dma_done(&self, ctx: &mut DeviceCtx<'_>, ch: u8) {
        let mut s = self.st.borrow_mut();
        if ch == 4 && !s.inbox.is_empty() {
            let input = std::mem::take(&mut s.inbox);
            s.request(ctx, &input, self.gpio, self.attention_label);
        }
        ctx.schedule(cycles_ns(s.cfg.rise, s.cfg.cclk_hz), EV_PA6_HIGH);
    }
}

impl Device for BridgeDevice {
    fn name(&self) -> &str {
        "bridge"
    }

    fn claims(&self) -> Vec<Range> {
        Vec::new()
    }

    fn event(&mut self, ctx: &mut DeviceCtx<'_>, token: u64) {
        match token {
            EV_PA6_HIGH => {
                self.st.borrow_mut().pa6_high = true;
                ctx.notify(
                    self.gpio,
                    Gpio::input_token(PORT_A, PA6, true, self.pa6_label),
                );
            }
            EV_PA6_LOW => {
                {
                    let mut s = self.st.borrow_mut();
                    s.low_pending = false;
                    s.pa6_high = false;
                }
                ctx.notify(
                    self.gpio,
                    Gpio::input_token(PORT_A, PA6, false, self.pa6_label),
                );
            }
            t if t & EV_FINISHED == EV_FINISHED => {
                let id = t & !EV_FINISHED;
                self.st.borrow_mut().finished.push_back(id);
                ctx.notify(
                    self.gpio,
                    Gpio::input_token(PORT_C, PC5, false, self.attention_label),
                );
            }
            _ => {}
        }
    }

    fn notify(&mut self, ctx: &mut DeviceCtx<'_>, _from: DeviceId, token: u64) {
        match token {
            TOKEN_DMA4_DONE => self.dma_done(ctx, 4),
            TOKEN_DMA5_DONE => self.dma_done(ctx, 5),
            TOKEN_CS_RELEASED | TOKEN_INV_SET => self.maybe_low(ctx),
            _ => {}
        }
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        let s = self.st.borrow();
        w.write_all(b"BRDG")?;
        w.put_bytes(&s.inbox)?;
        let out: Vec<u8> = s.outbox.iter().copied().collect();
        w.put_bytes(&out)?;
        w.put_u32(s.finished.len() as u32)?;
        for &f in &s.finished {
            w.put_u64(f)?;
        }
        w.put_u32(s.fin_reply.len() as u32)?;
        for (k, v) in &s.fin_reply {
            w.put_u64(*k)?;
            w.put_bytes(v)?;
        }
        w.put_u32(s.fin_chunk.len() as u32)?;
        for (k, v) in &s.fin_chunk {
            w.put_u64(*k)?;
            for x in v {
                w.put_u64(*x as u64)?;
            }
        }
        w.put_u64(s.fin_seq)?;
        w.put_u32(s.emmc_ov.len() as u32)?;
        for ((p, sec), d) in &s.emmc_ov {
            w.put_u8(*p)?;
            w.put_u64(*sec)?;
            w.put_bytes(d)?;
        }
        w.put_u8(s.emmc_part)?;
        s.fs.write_to(w)?;
        w.put_u32(s.fds.len() as u32)?;
        for (k, f) in &s.fds {
            w.put_u32(*k as u32)?;
            w.put_u32(f.path.len() as u32)?;
            for p in &f.path {
                w.put_str(p)?;
            }
            w.put_u64(f.pos as u64)?;
            w.put_u32(f.flags)?;
        }
        w.put_u32(s.dirs.len() as u32)?;
        for (k, d) in &s.dirs {
            w.put_u64(*k)?;
            w.put_u32(d.path.len() as u32)?;
            for p in &d.path {
                w.put_str(p)?;
            }
            w.put_u32(d.index)?;
        }
        w.put_u32(s.next_fd as u32)?;
        w.put_u64(s.next_dir)?;
        w.put_u8(u8::from(s.pa6_high))?;
        w.put_u8(u8::from(s.low_pending))?;
        Ok(())
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        r.expect_tag(b"BRDG", "bridge")?;
        let mut s = self.st.borrow_mut();
        s.inbox = r.get_bytes(1 << 24)?;
        s.outbox = r.get_bytes(1 << 24)?.into();
        let n = r.get_u32()?;
        s.finished.clear();
        for _ in 0..n {
            s.finished.push_back(r.get_u64()?);
        }
        let n = r.get_u32()?;
        s.fin_reply.clear();
        for _ in 0..n {
            let k = r.get_u64()?;
            s.fin_reply.insert(k, r.get_bytes(1 << 24)?);
        }
        let n = r.get_u32()?;
        s.fin_chunk.clear();
        for _ in 0..n {
            let k = r.get_u64()?;
            let mut v = [0i64; 6];
            for x in &mut v {
                *x = r.get_u64()? as i64;
            }
            s.fin_chunk.insert(k, v);
        }
        s.fin_seq = r.get_u64()?;
        let n = r.get_u32()?;
        s.emmc_ov.clear();
        for _ in 0..n {
            let p = r.get_u8()?;
            let sec = r.get_u64()?;
            s.emmc_ov.insert((p, sec), r.get_bytes(512)?);
        }
        s.emmc_part = r.get_u8()?;
        s.fs = Node::read_from(r)?;
        let n = r.get_u32()?;
        s.fds.clear();
        for _ in 0..n {
            let k = r.get_u32()? as i32;
            let np = r.get_u32()?;
            let mut path = Vec::new();
            for _ in 0..np {
                path.push(r.get_str(1 << 16)?);
            }
            let pos = r.get_u64()? as i64;
            let flags = r.get_u32()?;
            s.fds.insert(k, Fd { path, pos, flags });
        }
        let n = r.get_u32()?;
        s.dirs.clear();
        for _ in 0..n {
            let k = r.get_u64()?;
            let np = r.get_u32()?;
            let mut path = Vec::new();
            for _ in 0..np {
                path.push(r.get_str(1 << 16)?);
            }
            let index = r.get_u32()?;
            s.dirs.insert(k, Dir { path, index });
        }
        s.next_fd = r.get_u32()? as i32;
        s.next_dir = r.get_u64()?;
        s.pa6_high = r.get_u8()? != 0;
        s.low_pending = r.get_u8()? != 0;
        Ok(())
    }
}

/// DMA4's peripheral side: the request bytes.
pub struct BridgeTx(pub Shared);

impl DmaEndpoint for BridgeTx {
    fn tx(&mut self, _ctx: &mut DeviceCtx<'_>, data: &[u8]) -> Vec<Reply> {
        self.0.borrow_mut().inbox.extend_from_slice(data);
        Vec::new()
    }
    fn snapshot(&self, _w: &mut dyn Write) -> std::io::Result<()> {
        Ok(())
    }
    fn restore(&mut self, _r: &mut dyn Read) -> std::io::Result<()> {
        Ok(())
    }
}

/// DMA5's peripheral side: the queued reply bytes, zeros when they run out.
pub struct BridgeRx(pub Shared);

impl DmaEndpoint for BridgeRx {
    fn tx(&mut self, _ctx: &mut DeviceCtx<'_>, _data: &[u8]) -> Vec<Reply> {
        Vec::new()
    }
    fn rx(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, bytes: u32) {
        let mut s = self.0.borrow_mut();
        let mut d = vec![0u8; bytes as usize];
        let mut empty = 0u32;
        for b in d.iter_mut() {
            match s.outbox.pop_front() {
                Some(x) => *b = x,
                None => empty += 1,
            }
        }
        let _ = ctx.ram_write(addr, &d);
        if empty > 0 && empty != bytes {
            ctx.log_fmt(format_args!("bridge reply short by {empty} of {bytes}"));
        }
    }
    fn snapshot(&self, _w: &mut dyn Write) -> std::io::Result<()> {
        Ok(())
    }
    fn restore(&mut self, _r: &mut dyn Read) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bus::{CoreId, MemoryMap, SystemBus};
    use cpu_api::{Bus, MmrEvent, Width};
    use devices::dma::{self, Dma};
    use devices::sec::Sec;

    fn w32(b: &mut SystemBus, addr: u32, v: u32) {
        b.write(addr, Width::B4, u64::from(v)).unwrap();
    }

    fn run_events(b: &mut SystemBus, until_ns: u64) {
        while let Some(ev) = b.timeline_mut().pop_due(until_ns) {
            b.timeline_mut().set_now(ev.due);
            b.fire(ev.device, ev.token);
        }
        b.timeline_mut().set_now(until_ns);
    }

    /// The protocol over the real plumbing: a 12-byte request sent by DMA4 is parsed when the
    /// DMA completes (`bridge req ...`), the reply is queued and read back by a DMA5
    /// memory-write transfer through `BridgeRx::rx`; PA6 rises `rise` cycles after each DMA
    /// (the reference's `brDmaDone`), and a request the model does not know is logged.
    #[test]
    fn request_reply_and_ready_line_over_dma() {
        let mut b = SystemBus::new(CoreId(0), MemoryMap::bf703_with_ddr(0x10_0000));
        let log = Rc::new(RefCell::new(Vec::<String>::new()));
        let l = log.clone();
        b.set_mmr_hook(Some(Box::new(move |e: &MmrEvent<'_>| {
            if let MmrEvent::Line(s) = e {
                l.borrow_mut().push(s.to_string());
            }
        })));
        let sec = b.add_device(Box::new(Sec::new())).unwrap();
        let mut g = Gpio::new([0, 0, 0]);
        let pa6 = g.add_label("bridge pa6");
        let att = g.add_label("bridge attention");
        let gpio = b.add_device(Box::new(g)).unwrap();
        let cfg = Config {
            rise: 1000,
            fall: 1000,
            exec: 1000,
            boot_part_size: 0x40000,
            erase_group: 0x80000,
            emmc: BTreeMap::new(),
            fs: Node::default(),
            cclk_hz: 1_000_000_000,
        };
        let st: Shared = Rc::new(RefCell::new(State::new(cfg)));
        let bridge = b
            .add_device(Box::new(BridgeDevice::new(st.clone(), gpio, pa6, att)))
            .unwrap();
        let mut d = Dma::with_default_clock(sec);
        d.set_endpoint(4, Box::new(BridgeTx(st.clone())));
        d.set_endpoint(5, Box::new(BridgeRx(st.clone())));
        d.add_done_listener(4, bridge, TOKEN_DMA4_DONE);
        d.add_done_listener(5, bridge, TOKEN_DMA5_DONE);
        b.add_device(Box::new(d)).unwrap();
        // the request: cmd 0x0a (echo test) slot 0 len 0, arg0 0x12345678, arg1 0
        let req = [0x0a, 0, 0, 0, 0x78, 0x56, 0x34, 0x12, 0, 0, 0, 0];
        b.load(0x1180_0400, &req).unwrap();
        w32(&mut b, dma::reg(4, dma::ADDRSTART), 0x1180_0400);
        w32(&mut b, dma::reg(4, dma::XMOD), 1);
        w32(&mut b, dma::reg(4, dma::XCNT), 12);
        w32(&mut b, dma::reg(4, dma::CFG), 0x5);
        run_events(&mut b, 100_000);
        assert_eq!(
            log.borrow_mut().drain(..).collect::<Vec<_>>(),
            [
                "dma4 r11800400+c",
                "dma4 done",
                "bridge req 0a slot 0 len 0 args 12345678 0",
                "bridge pa6 high"
            ]
        );
        assert_eq!(st.borrow().queued(), 8);
        // the reply read back: header, then ~arg0
        w32(&mut b, dma::reg(5, dma::ADDRSTART), 0x1180_0500);
        w32(&mut b, dma::reg(5, dma::XMOD), 1);
        w32(&mut b, dma::reg(5, dma::XCNT), 8);
        w32(&mut b, dma::reg(5, dma::CFG), 0x3);
        run_events(&mut b, 200_000);
        assert_eq!(
            log.borrow_mut().drain(..).collect::<Vec<_>>(),
            ["dma5 w11800500+8", "dma5 done"]
        );
        assert_eq!(
            b.memory(0x1180_0500, 8).unwrap(),
            &[0x0a, 0, 0, 0, 0x87, 0xa9, 0xcb, 0xed]
        );
        assert_eq!(st.borrow().queued(), 0);
        // reading past the queue: zeros and a short-reply line
        w32(&mut b, dma::reg(5, dma::XCNT), 4);
        w32(&mut b, dma::reg(5, dma::CFG), 0x3);
        run_events(&mut b, 300_000);
        assert_eq!(
            log.borrow_mut().drain(..).collect::<Vec<_>>(),
            ["dma5 w11800500+4", "dma5 done"]
        );
        assert_eq!(b.memory(0x1180_0500, 4).unwrap(), &[0, 0, 0, 0]);
    }
}
