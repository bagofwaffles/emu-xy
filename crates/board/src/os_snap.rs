//! OS-board snapshots and record/replay, both headless (`docs/board.md` "Snapshots and
//! record/replay").
//!
//! **Snapshot.** [`OsBoard::snapshot`] writes the board as a versioned blob: a header (magic
//! `OPXYSNAP`, [`VERSION`], the configuration's and the images' hashes, the guest time, the
//! number of inputs sent so far) and the body: the quantum policy's open window, the MMR
//! audit switches, the part of the progress marks the run loop reads (`os_ns`, `last_new_ns`)
//! and the whole [`bus::Machine`] snapshot (timeline, both cores' clocks, states, buses with
//! RAM, MMR backing and every device, and both CPUs with the ROM model). [`OsBoard::restore`]
//! is its inverse into a board built from the same board file and images: the hashes must
//! match. The rest of the marks (names seen, steps, labels, the log) is diagnostics and is
//! not saved; after a restore they start empty, so `End::Stall` and a `steps` predicate see
//! only what happens after the restore point. The marks advance only with the observers that
//! install hooks (`os::Observers`): on a board without the entry hook `os_ns` and
//! `last_new_ns` stay as built or restored and the audit switches stay off, so the CLI takes
//! snapshots, records and replays with the report on (`docs/board.md` §Observers).
//!
//! **Record/replay.** A [`Recorder`] logs every input sent to the board with the guest time it
//! was sent at (a quantum boundary) and the time it was queued for, and writes snapshots at
//! chosen times; a [`Player`] sends the same inputs at the same boundaries. The run loop stops
//! at [`Recorder::due_ns`]/[`Player::due_ns`] (the run's boundaries do not depend on where it
//! stops), so a replay builds the same timeline in the same order. A replay from a snapshot
//! skips the inputs the snapshot already holds (its header's `sent`). The end state is
//! compared as a [`Digest`].

use crate::os::{cores_of, End, OsBoard, QuantumPolicy, MASTER, SLAVE};
use crate::BoardFile;
use bus::{CoreId, DeviceId};
use cpu_api::snap::{SnapRead, SnapWrite};
use cpu_api::Cpu;
use devices::script::{self, Event, Input};
use images::emmc::EmmcImage;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The snapshot magic.
pub const MAGIC: &[u8; 8] = b"OPXYSNAP";
/// The leading bytes of a machine snapshot (`bus::Machine::snapshot`'s tag): what the window's
/// Ctrl+S writes (`docs/frontend.md`, "Recording, replay, snapshots").
pub const MACHINE_MAGIC: &[u8; 8] = b"EMUXYMC1";

/// What a restore started from ([`OsBoard::restore_any`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Restored {
    /// A board snapshot, with its header.
    Board(Header),
    /// A machine snapshot taken at this guest time, ns.
    Machine(u64),
}
/// The snapshot format's version (2: the master bus has USB0, `os_usb`; 3: the slave's SPORT0
/// keeps its frame-sync pin's state).
pub const VERSION: u32 = 3;

/// [`config_hash`] of `file` with every hardware-true key off (`[strict] hardware_true =
/// false`, `StrictSection::reference_compatible`): what a file of the same keys hashed as before
/// those keys became the default (2026-12-20), when a file without the `[strict]` table had
/// them all off.
pub fn reference_config_hash(file: &BoardFile) -> u64 {
    let mut f = file.clone();
    f.strict = f.strict.reference_compatible();
    config_hash(&f)
}

/// What `file` hashed as under each earlier default of the hardware-true keys, with what a
/// restore says of a snapshot that has that hash: how it was taken, and the key that gives the
/// default back.
pub fn former_config_hashes(file: &BoardFile) -> Vec<(u64, &'static str)> {
    let mut low = file.clone();
    low.strict.irq_idle_high = false;
    let mut former = vec![
        (
            reference_config_hash(file),
            "it was taken under the reference boot emulator's readings, the default before the \
             hardware-true behaviours became it; restore it with `[strict] hardware_true = \
             false` in the board file",
        ),
        (
            config_hash(&low),
            "it was taken with the slave's audio interrupt lines idling low, the default before \
             they idled high as on the unit; restore it with `[strict] irq_idle_high = false` in \
             the board file",
        ),
    ];
    if file.strict.irq_idle_high {
        former.push((
            config_hash_before_class_d(file),
            "it was taken with `[strict] irq_idle_high` when the class-D amplifier's interrupt line \
             did not follow the amplifier's registers; no key gives that back, so take it again",
        ));
    }
    former
}

/// FNV-1a, 64-bit.
pub fn fnv64(h: u64, bytes: &[u8]) -> u64 {
    bus::fnv::fnv64(h, bytes)
}

/// FNV-1a's offset basis.
pub const FNV0: u64 = bus::fnv::FNV0;

/// The hash of what in a board file shapes the machine: core clock, quanta, the fine-quantum
/// policy, the ROM model's division option. Names, stall window, logging, `[io]` and
/// `[os] restore` itself are left out (they change no guest state).
pub fn config_hash(file: &BoardFile) -> u64 {
    let h = config_hash_before_class_d(file);
    // since 2026-12-24 `[strict] irq_idle_high` wires the class-D amplifier's enable and interrupt
    // to its registers, which its snapshot follows; without the key a file hashes as before
    if file.strict.irq_idle_high {
        fnv64(h, b"class-d irq by its registers")
    } else {
        h
    }
}

/// [`config_hash`] as it was before `[strict] irq_idle_high` wired the class-D amplifier.
fn config_hash_before_class_d(file: &BoardFile) -> u64 {
    use devices::nordic::Behaviour;
    let os = file.os.clone().unwrap_or_default();
    let words = [
        file.cpu.hz.unwrap_or(0),
        file.run.quantum_ns.unwrap_or(0),
        os.fine_quantum_ns.unwrap_or(u64::MAX),
        os.fine_window_us.unwrap_or(u64::MAX),
        u64::from(file.rom_i64_div_remainder),
        // the codec frame rate: a snapshot holds frame counts, not times, so one taken at
        // another rate (48 kHz in older snapshots) would restore with its frames moved
        u64::from(crate::os::SAMPLE_HZ),
    ];
    let h = words.iter().fold(FNV0, |h, w| fnv64(h, &w.to_le_bytes()));
    // the turn-end cap (`[os] overrun`) changes the schedule; 0 (exact budgets)
    // hashes as before it existed, so a file that sets 0 restores the older snapshots
    let over = os.overrun.unwrap_or(crate::os::DEFAULT_OVERRUN);
    let h = if over == 0 {
        h
    } else {
        fnv64(fnv64(h, b"overrun"), &over.to_le_bytes())
    };
    // the fine-quantum policy: `"window"` hashes as before it existed
    let h = if os.fine_policy.as_deref() == Some("window") {
        h
    } else {
        fnv64(h, b"fine_policy events")
    };
    // the idle close of the `"events"` window (`[os] fine_idle_us`): 0 (off) hashes as before
    // it existed
    let idle = os.fine_idle_us.unwrap_or(crate::os::DEFAULT_FINE_IDLE_US);
    let h = if idle == 0 || os.fine_policy.as_deref() == Some("window") {
        h
    } else {
        fnv64(fnv64(h, b"fine_idle_us"), &idle.to_le_bytes())
    };
    // the peers' CRC table and whitening (`[os] crc_table`/`crc_whiten`) change their
    // replies; a file without them hashes as before
    let h = match (os.crc_table, os.crc_whiten) {
        (None, None) => h,
        (t, w) => {
            let h = fnv64(h, b"crc_table");
            let h = fnv64(h, &u64::from(t.unwrap_or(u32::MAX)).to_le_bytes());
            fnv64(h, &[w.unwrap_or(0)])
        }
    };
    // `[os] crc = "s06"` changes the peers' replies wherever a table lookup would differ;
    // a file without it hashes as before
    let h = if file.peers_compute_crc() {
        fnv64(h, b"crc s06")
    } else {
        h
    };
    // `[os] reset_memory = "lost"` changes what a reset leaves; the default hashes as before
    let h = if os.reset_memory.as_deref() == Some("lost") {
        fnv64(h, b"reset_memory lost")
    } else {
        h
    };
    // `[os] otp`/`otp_slave`: the OTP contents a guest copies into RAM, so a snapshot
    // taken with other contents (or none) is refused; a file without them hashes as before.
    // Only this 64-bit FNV of the contents is kept, never the bytes.
    let h = [(b"otp master", &os.otp), (b"otp slave ", &os.otp_slave)]
        .into_iter()
        .filter_map(|(tag, otp)| otp.as_ref().map(|o| (tag, o)))
        .fold(h, |h, (tag, o)| otp_hash(fnv64(h, tag), o));
    // the card's flush time, failing flushes and volatile cache change its answers and
    // its snapshot (`RSI3`); each only when given, so a file without them hashes as before
    let h = match os.emmc_flush_ns {
        Some(ns) => fnv64(fnv64(h, b"emmc_flush_ns"), &ns.to_le_bytes()),
        None => h,
    };
    let h = if os.emmc_flush_fail.is_empty() {
        h
    } else {
        os.emmc_flush_fail
            .iter()
            .fold(fnv64(h, b"emmc_flush_fail"), |h, n| {
                fnv64(h, &n.to_le_bytes())
            })
    };
    let h = if os.emmc_cache {
        fnv64(h, b"emmc_cache")
    } else {
        h
    };
    // `[os] read_faults = false` lets the master read storage where the silicon faults; the
    // default (the measured faults) hashes as a file from before the key existed
    let h = if os.no_read_faults {
        fnv64(h, b"read_faults off")
    } else {
        h
    };
    // `[os] id_registers = false` lets the master read storage at the measured constants
    let h = if os.no_id_registers {
        fnv64(h, b"id_registers off")
    } else {
        h
    };
    // `[os] reset_values = false` leaves the unmodelled MMRs at 0 from power-on
    let h = if os.no_reset_values {
        fnv64(h, b"reset_values off")
    } else {
        h
    };
    // `[os] write_masks = false` keeps every bit of a write to storage
    let h = if os.no_write_masks {
        fnv64(h, b"write_masks off")
    } else {
        h
    };
    // `[nordic]` changes the Nordic peer's replies and its snapshot; a file without it
    // (or with `silent`) hashes as one from before the key existed
    // (`silent` reads none of the other keys, so it hashes as no table does)
    let h = match file
        .nordic
        .as_ref()
        .filter(|n| n.behaviour != Behaviour::Silent)
    {
        Some(n) => {
            let text = format!(
                "nordic {}\0{}\0{}\0{}\0{}\0{}\0{}",
                n.behaviour.name(),
                n.sw_version,
                n.bl_version,
                n.boot_slot,
                n.enter_ns,
                n.exit_ns,
                n.reply_ns
            );
            fnv64(h, text.as_bytes())
        }
        None => h,
    };
    // `[psoc]` changes the PSoC peer's replies and its snapshot; a file without it (or with
    // `none`) hashes as one from before the key existed (`none` reads none of the other keys, so it
    // hashes as no table does). The application's rows decide verify application checksum's
    // answer, so they are in it too (this 64-bit FNV only, never the bytes).
    let h = match file
        .psoc
        .as_ref()
        .filter(|p| p.behaviour != devices::psoc_boot::Behaviour::None)
    {
        Some(p) => {
            let text = format!(
                "psoc {}\0{:02x?}\0{:#x}\0{:#x}\0{:#x}\0{}\0{}\0{}\0{}\0{:?}\0{:?}\0{}",
                p.behaviour.name(),
                p.key,
                p.silicon_id,
                p.silicon_rev,
                p.bl_version,
                p.arrays_text(),
                p.check.name(),
                p.enter_ns,
                p.return_ns,
                p.app_valid,
                p.version,
                p.before_enter.name()
            );
            let h = fnv64(h, text.as_bytes());
            match &p.application {
                Some(a) => a
                    .rows
                    .iter()
                    .fold(fnv64(h, b"application"), |h, (&(ar, r), d)| {
                        let h = fnv64(h, &[ar]);
                        let h = fnv64(h, &r.to_le_bytes());
                        let h = fnv64(h, &(d.len() as u64).to_le_bytes());
                        fnv64(h, d)
                    }),
                None => h,
            }
        }
        None => h,
    };
    // the unit: the OP-XY hashes as before there was another
    let h = match file.model {
        images::Model::OpXy => h,
        m => fnv64(fnv64(h, b"device"), m.name().as_bytes()),
    };
    // `[strict]`: only the keys that are on, so a file without them hashes as before
    let h = file.strict.hash(h);
    // `[dcache]`: only when on
    let h = file.dcache.hash(h);
    // `[usb]` shapes the master's USB0 (a host peer or none, and the plug time); a file
    // without it hashes as before
    // (`config` only when given, so a file without it hashes as before)
    match &file.usb {
        Some(u) if u.host => [1, u.plug_ms.unwrap_or(crate::os_usb::DEFAULT_PLUG_MS)]
            .into_iter()
            .chain(u.config.map(u64::from))
            // `audio` only when set (0xa0d10, which no `config` value can be)
            .chain(u.audio.then_some(0xa_0d10))
            // `plug = false` only when set (0x91a6, no `config` value either)
            .chain((!u.plug).then_some(0x91a6))
            .fold(h, |h, w: u64| fnv64(h, &w.to_le_bytes())),
        _ => h,
    }
}

/// Fold `otp`'s items into `h`: kind, number, length and bytes of each, in order.
fn otp_hash(h: u64, otp: &rom::Otp) -> u64 {
    [(0u8, &otp.items), (1u8, &otp.adi_items)]
        .into_iter()
        .flat_map(|(kind, m)| m.iter().map(move |(cmd, b)| (kind, cmd, b)))
        .fold(h, |h, (kind, cmd, b)| {
            let h = fnv64(h, &[kind]);
            let h = fnv64(h, &cmd.to_le_bytes());
            let h = fnv64(h, &(b.len() as u64).to_le_bytes());
            fnv64(h, b)
        })
}

/// The hash of the flash bytes and the card image.
pub fn image_hash(flash: &[u8], card: &EmmcImage) -> u64 {
    let h = fnv64(FNV0, &(flash.len() as u64).to_le_bytes());
    let h = fnv64(h, flash);
    fnv64(h, &card.to_bytes())
}

/// The packing block: the machine blob is mostly RAM, and most RAM is zeros.
const BLOCK: usize = 4096;

/// Write `data` as its length and 4 KiB blocks, each a tag (0: all zeros, 1: the bytes
/// follow; the last block may be short).
fn write_packed(w: &mut dyn Write, data: &[u8]) -> std::io::Result<()> {
    w.put_u64(data.len() as u64)?;
    for b in data.chunks(BLOCK) {
        if b.iter().all(|&x| x == 0) {
            w.put_u8(0)?;
        } else {
            w.put_u8(1)?;
            w.write_all(b)?;
        }
    }
    Ok(())
}

fn read_packed(r: &mut dyn Read) -> std::io::Result<Vec<u8>> {
    let n = r.get_u64()?;
    if n > 1 << 40 {
        return Err(bad("snapshot: machine blob too large"));
    }
    let mut v = vec![0u8; n as usize];
    for b in v.chunks_mut(BLOCK) {
        match r.get_u8()? {
            0 => {}
            1 => r.read_exact(b)?,
            _ => return Err(bad("snapshot: bad block tag")),
        }
    }
    Ok(v)
}

/// A snapshot's header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    /// The format version.
    pub version: u32,
    /// [`config_hash`] of the board file it was taken with.
    pub config: u64,
    /// [`image_hash`] of its images.
    pub images: u64,
    /// The guest time, ns (a quantum boundary).
    pub now_ns: u64,
    /// Inputs sent to the board before it.
    pub sent: u64,
}

fn bad(msg: impl Into<String>) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, msg.into())
}

/// Read a snapshot's header.
pub fn read_header(r: &mut dyn Read) -> std::io::Result<Header> {
    let mut m = [0u8; 8];
    r.read_exact(&mut m)?;
    if &m != MAGIC {
        return Err(bad("not an OS-board snapshot (magic)"));
    }
    let version = r.get_u32()?;
    if version != VERSION {
        return Err(bad(format!(
            "snapshot version {version}, this build reads {VERSION}"
        )));
    }
    Ok(Header {
        version,
        config: r.get_u64()?,
        images: r.get_u64()?,
        now_ns: r.get_u64()?,
        sent: r.get_u64()?,
    })
}

impl OsBoard {
    /// Write the board's state (module doc). Call it between [`OsBoard::run`] calls.
    pub fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.write_all(MAGIC)?;
        w.put_u32(VERSION)?;
        let (config, images) = self.snapshot_ident();
        w.put_u64(config)?;
        w.put_u64(images)?;
        w.put_u64(self.m.now_ns())?;
        w.put_u64(self.sent)?;
        self.write_state(w)?;
        for k in 0..2 {
            let mk = self.marks[k].borrow();
            w.put_u8(u8::from(mk.os_ns.is_some()))?;
            w.put_u64(mk.os_ns.unwrap_or(0))?;
            w.put_u64(mk.last_new_ns)?;
        }
        let mut m = Vec::new();
        self.m.snapshot(&mut m)?;
        write_packed(w, &m)
    }

    /// The board state outside the machine: the quantum policy's window and the MMR audit
    /// switches.
    fn write_state(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.put_u64(self.policy.fine_until_ns)?;
        w.put_u8(u8::from(self.audit_on[0]))?;
        w.put_u8(u8::from(self.audit_on[1]))
    }

    /// The snapshot as bytes.
    pub fn snapshot_bytes(&self) -> Vec<u8> {
        let mut v = Vec::new();
        self.snapshot(&mut v).expect("a Vec takes every write");
        v
    }

    /// Everything that decides the board's future, unpacked: the snapshot without the
    /// progress marks (diagnostics, which a restore does not reproduce in full). Two boards
    /// with equal state bytes continue identically.
    pub fn state_bytes(&self) -> Vec<u8> {
        let mut v = Vec::new();
        v.put_u64(self.m.now_ns()).expect("vec");
        v.put_u64(self.sent).expect("vec");
        self.write_state(&mut v).expect("vec");
        self.m.snapshot(&mut v).expect("vec");
        v
    }

    /// `fnv64(FNV0, &self.state_bytes())`, hashed as written (no buffer).
    pub fn state_hash(&self) -> u64 {
        let mut h = bus::fnv::FnvWriter(FNV0);
        h.put_u64(self.m.now_ns()).expect("hash");
        h.put_u64(self.sent).expect("hash");
        self.write_state(&mut h).expect("hash");
        self.m.snapshot(&mut h).expect("hash");
        h.0
    }

    /// Restore a [`OsBoard::snapshot`] into this board, built from the same board file and
    /// images (the header's hashes must match). Returns the header.
    pub fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<Header> {
        let h = read_header(r)?;
        let ident = self.snapshot_ident();
        if h.config != ident.0 {
            let former = self.ident_former.iter().find(|f| f.0 == h.config);
            return Err(bad(format!(
                "snapshot taken with another board configuration ({:016x}, this board {:016x}){}",
                h.config,
                ident.0,
                former.map_or(String::new(), |(_, how)| format!(": {how}"))
            )));
        }
        if h.images != ident.1 {
            return Err(bad(format!(
                "snapshot taken with other images ({:016x}, this board {:016x})",
                h.images, ident.1
            )));
        }
        let fine_until = r.get_u64()?;
        let mut extra = [(false, None, 0u64); 2];
        extra[0].0 = r.get_u8()? != 0;
        extra[1].0 = r.get_u8()? != 0;
        for e in &mut extra {
            let has = r.get_u8()? != 0;
            let os_ns = r.get_u64()?;
            e.1 = has.then_some(os_ns);
            e.2 = r.get_u64()?;
        }
        let m = read_packed(r)?;
        let mut s = m.as_slice();
        self.m.restore(&mut s)?;
        if !s.is_empty() {
            return Err(bad("snapshot: machine left bytes"));
        }
        if self.m.now_ns() != h.now_ns {
            return Err(bad("snapshot: header time differs from the machine's"));
        }
        self.policy.fine_until_ns = fine_until;
        self.policy.seen(self.bridge.changes());
        let off_rest = self.bridge.watch.off_rest() != 0;
        let idle = self.policy.events && self.policy.idle_closed(self.m.now_ns(), off_rest);
        self.bridge.watch.set_idle(idle);
        self.sent = h.sent;
        self.from_machine = None;
        let now = self.m.now_ns();
        self.now.set(now);
        for (k, (audit, os_ns, last_new)) in extra.into_iter().enumerate() {
            {
                let mut mk = self.marks[k].borrow_mut();
                mk.os_ns = os_ns;
                mk.last_new_ns = last_new;
                mk.now = now;
            }
            self.audit_on[k] = audit;
            if audit && self.obs.report {
                self.m.bus_mut([MASTER, SLAVE][k]).set_backing_audit(true);
            }
        }
        // not in a snapshot: a restored core is past whatever arrival it had
        self.gates_reset();
        Ok(h)
    }

    /// Restore from a snapshot file.
    pub fn restore_file(&mut self, p: &Path) -> Result<Header, String> {
        let bytes = std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?;
        self.restore(&mut bytes.as_slice())
            .map_err(|e| format!("{}: {e}", p.display()))
    }

    /// Restore a machine snapshot (`bus::Machine::snapshot`, what the window's Ctrl+S writes)
    /// into this board, built from the board file and images it was taken with. Returns the
    /// guest time it was taken at.
    ///
    /// A machine snapshot has no header: neither the board file's hashed keys nor the card
    /// image can be checked. What the machine's own restore checks is checked (the core count,
    /// each bus's regions and ROM contents, its device list, the flash image's hash in the
    /// flash device's snapshot), and here also each core's clock and that the quantum it held
    /// is one of this board's. Everything a board snapshot carries beyond the machine starts
    /// as on a fresh board: no inputs sent ([`OsBoard::inputs_sent`] 0), no fine-quantum window
    /// open, the MMR audit off, the OS's arrival (`os_ns`) not known; the stall window and the
    /// other marks start at the snapshot's time. On an error the board is left partly
    /// restored and must not be run.
    pub fn restore_machine(&mut self, r: &mut dyn Read) -> std::io::Result<u64> {
        let hz: Vec<u64> = self.cores().iter().map(|&c| self.m.core_hz(c)).collect();
        self.m.restore(r)?;
        for (k, &core) in cores_of(self.model).iter().enumerate() {
            let got = self.m.core_hz(core);
            if got != hz[k] {
                return Err(bad(format!(
                    "machine snapshot taken with another core clock ({got} Hz on core {k}, this \
                     board {} Hz)",
                    hz[k]
                )));
            }
        }
        // the run loop sets the quantum before every turn from the policy: the one a snapshot
        // holds was this board's coarse or fine quantum if it was taken with these quanta
        let (q, p) = (self.m.quantum_ns(), &self.policy);
        if q != p.coarse_ns && (p.fine_ns == 0 || q != p.fine_ns) {
            return Err(bad(format!(
                "machine snapshot taken with other quanta (its quantum {q} ns; this board's are \
                 {} ns and {} ns fine)",
                p.coarse_ns, p.fine_ns
            )));
        }
        let now = self.m.now_ns();
        self.now.set(now);
        for mk in &self.marks {
            let mut mk = mk.borrow_mut();
            mk.last_new_ns = now;
            mk.now = now;
        }
        self.gates_reset();
        self.from_machine = Some(now);
        Ok(now)
    }

    /// Restore a board snapshot ([`OsBoard::restore`]) or a machine snapshot
    /// ([`OsBoard::restore_machine`]), told apart by their leading bytes ([`MAGIC`],
    /// [`MACHINE_MAGIC`]).
    pub fn restore_any(&mut self, bytes: &[u8]) -> std::io::Result<Restored> {
        let mut s = bytes;
        if bytes.starts_with(MAGIC) {
            return self.restore(&mut s).map(Restored::Board);
        }
        if bytes.starts_with(MACHINE_MAGIC) {
            let now = self.restore_machine(&mut s)?;
            // the window's own names the card its changes lie on
            if s.starts_with(CARD_MAGIC) {
                let c = CardBase::read(&mut s)?;
                self.rebase_card(&c, None).map_err(bad)?;
            }
            if !s.is_empty() {
                return Err(bad(format!(
                    "machine snapshot: {} bytes left after the machine",
                    s.len()
                )));
            }
            return Ok(Restored::Machine(now));
        }
        Err(bad(
            "neither a board snapshot (emu-xy run --snapshot-at) nor a machine snapshot (the \
             window's Ctrl+S): its first bytes are neither's",
        ))
    }

    /// [`OsBoard::restore_any`] from a file (`--restore`, `[os] restore`).
    pub fn restore_any_file(&mut self, p: &Path) -> Result<Restored, String> {
        let bytes = std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?;
        self.restore_any(&bytes)
            .map_err(|e| format!("{}: {e}", p.display()))
    }

    /// The guest time of the machine snapshot this board was restored from, if it was
    /// ([`OsBoard::restore_machine`]).
    pub fn restored_from_machine(&self) -> Option<u64> {
        self.from_machine
    }

    /// The report's line for a board restored from a machine snapshot (empty otherwise).
    pub(crate) fn restored_line(&self) -> String {
        self.from_machine.map_or(String::new(), |t| {
            format!(
                "restored from a machine snapshot at {t} ns: the marks below start there (no \
                 inputs sent before it are counted, the OS's arrival is not known)\n"
            )
        })
    }

    /// Write a snapshot file.
    pub fn snapshot_file(&self, p: &Path) -> Result<Header, String> {
        let bytes = self.snapshot_bytes();
        std::fs::write(p, &bytes).map_err(|e| format!("{}: {e}", p.display()))?;
        read_header(&mut bytes.as_slice()).map_err(|e| e.to_string())
    }

    /// Inputs sent to the board so far.
    pub fn inputs_sent(&self) -> u64 {
        self.sent
    }

    /// What [`OsBoard::restore`] checks a snapshot's header against: this board's
    /// [`config_hash`] and [`image_hash`]. The images are hashed at the first call, as they were
    /// loaded: what the guest writes to either is kept beside them.
    pub fn snapshot_ident(&self) -> (u64, u64) {
        let images = self
            .images_ident
            .get_or_init(|| image_hash(&self.resets.flash, self.card.borrow().image()));
        (self.config_ident, *images)
    }
}

/// The magic of a [`CardBase`], which follows the machine in a snapshot the window writes.
pub const CARD_MAGIC: &[u8; 8] = b"OPXYCARD";

/// Which card a machine snapshot's card changes lie on. The machine holds only the sectors
/// written since the card was loaded, and the window's card is loaded from the storage file,
/// which changes as the unit's own writes are saved (`docs/frontend.md`, "Storage"): put on
/// another card the same sectors would make a volume that never was, under an OS whose caches
/// know the right one. So the window's snapshots end with this: the loaded card's user area as
/// its difference to the factory card's (the one the board file describes without a storage
/// file), and the hashes of both. [`OsBoard::rebase_card`] puts it back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CardBase {
    /// The user area's hash of the card loaded, and of the factory card.
    base: u64,
    factory: u64,
    /// The pages that differ, by byte offset, as the loaded card has them (`None`: all zeros).
    pages: Vec<(u64, Option<Box<[u8]>>)>,
}

/// A hash of `card`'s user area: its pages that hold anything, with their places.
fn user_area_hash(card: &EmmcImage) -> u64 {
    let step = |h: u64, w: u64| (h ^ w).wrapping_mul(0x100_0000_01b3).rotate_left(23);
    let user = card.partition(images::emmc::Partition::User);
    user.nonzero_pages().fold(FNV0, |h, (off, page)| {
        let (words, _) = page.as_chunks::<8>();
        words
            .iter()
            .fold(step(h, off), |h, w| step(h, u64::from_le_bytes(*w)))
    })
}

/// The pages in which `to`'s user area differs from `from`'s, as `to` has them.
fn page_diff(from: &EmmcImage, to: &EmmcImage) -> Vec<(u64, Option<Box<[u8]>>)> {
    let user = images::emmc::Partition::User;
    let (a, b) = (from.partition(user), to.partition(user));
    let mut out: std::collections::BTreeMap<u64, Option<Box<[u8]>>> = Default::default();
    let mut there = vec![0u8; images::sparse::PAGE];
    for (off, page) in b.nonzero_pages() {
        a.read(off, &mut there);
        if there != page[..] {
            out.insert(off, Some(page[..].into()));
        }
    }
    for (off, _) in a.nonzero_pages() {
        b.read(off, &mut there);
        if there.iter().all(|&x| x == 0) {
            out.insert(off, None);
        }
    }
    out.into_iter().collect()
}

impl CardBase {
    /// For a machine whose card was loaded as `base`, on a board whose factory card is
    /// `factory` (the same one without a storage file).
    pub fn new(base: &EmmcImage, factory: &EmmcImage) -> CardBase {
        CardBase {
            base: user_area_hash(base),
            factory: user_area_hash(factory),
            pages: page_diff(factory, base),
        }
    }

    /// Write it after a machine snapshot.
    pub fn write(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.write_all(CARD_MAGIC)?;
        w.put_u64(self.base)?;
        w.put_u64(self.factory)?;
        w.put_u64(self.pages.len() as u64)?;
        for (off, p) in &self.pages {
            w.put_u64(*off)?;
            w.put_u8(u8::from(p.is_some()))?;
            if let Some(p) = p {
                w.write_all(p)?;
            }
        }
        Ok(())
    }

    /// Read what [`CardBase::write`] wrote.
    pub fn read(r: &mut dyn Read) -> std::io::Result<CardBase> {
        let mut m = [0u8; 8];
        r.read_exact(&mut m)?;
        if &m != CARD_MAGIC {
            return Err(bad("snapshot: not a card's record"));
        }
        let (base, factory, n) = (r.get_u64()?, r.get_u64()?, r.get_u64()?);
        let end = images::emmc::USER_SECTORS * images::emmc::SECTOR as u64;
        let mut pages = Vec::new();
        for _ in 0..n {
            let off = r.get_u64()?;
            if off >= end || !off.is_multiple_of(images::sparse::PAGE as u64) {
                return Err(bad("snapshot: a card page past the card's end"));
            }
            let page = if r.get_u8()? != 0 {
                let mut p = vec![0u8; images::sparse::PAGE].into_boxed_slice();
                r.read_exact(&mut p)?;
                Some(p)
            } else {
                None
            };
            pages.push((off, page));
        }
        Ok(CardBase {
            base,
            factory,
            pages,
        })
    }

    /// Whether [`OsBoard::rebase_card`] needs no factory card on a board loaded with `card`.
    pub fn is_on(&self, card: &EmmcImage) -> bool {
        [self.base, self.factory].contains(&user_area_hash(card))
    }

    /// What the card it is for has otherwise than `here`, by (partition, LBA): empty when it is
    /// `here`. The rest of that card comes from `here` when that is the factory card, else from
    /// `factory`; an error when neither is the one it was taken on.
    fn changes_on(
        &self,
        here: &EmmcImage,
        factory: Option<&EmmcImage>,
    ) -> Result<devices::rsi::Sectors, String> {
        use images::emmc::{Partition, SECTOR};
        let hash = user_area_hash(here);
        if hash == self.base {
            return Ok(Default::default());
        }
        let from = if hash == self.factory {
            here
        } else {
            factory
                .filter(|f| user_area_hash(f) == self.factory)
                .ok_or("it was taken on another card (other factory content)")?
        };
        let mut area = from.partition(Partition::User).clone();
        for (off, p) in &self.pages {
            match p {
                Some(p) => area.write(*off, p),
                None => area.write(*off, &[0; images::sparse::PAGE]),
            }
        }
        let mut then = EmmcImage::new(here.geometry);
        then.set_partition(Partition::User, area);
        if user_area_hash(&then) != self.base {
            return Err("its card does not come out as it was".into());
        }
        let mut out = std::collections::BTreeMap::new();
        for (off, p) in page_diff(here, &then) {
            let page = p.unwrap_or_else(|| vec![0; images::sparse::PAGE].into());
            for (i, s) in page.chunks(SECTOR).enumerate() {
                let lba = off / SECTOR as u64 + i as u64;
                out.insert((Partition::User as u8, lba), s.into());
            }
        }
        Ok(out)
    }
}

impl OsBoard {
    /// After a restore of a machine whose card changes lie on `c`: the card as it was then,
    /// whatever storage file this board was built with ([`CardBase`]); `factory` is the card
    /// the board file describes without one, for a board that has one. On an error the board
    /// must not be run.
    pub fn rebase_card(&mut self, c: &CardBase, factory: Option<&EmmcImage>) -> Result<(), String> {
        let here = self.card.borrow().base();
        let mut changes = c.changes_on(&here, factory)?;
        if !changes.is_empty() {
            let mut card = self.card.borrow_mut();
            // the snapshot's own changes lie on top
            changes.extend(card.changes());
            card.set_changes(changes);
        }
        Ok(())
    }
}

/// A [`Checkpoint`]'s page of RAM: `None` when all zeros, else its bytes, shared with the
/// checkpoint before it while unchanged.
type Page = Option<Arc<[u8]>>;

/// The checkpoint's page size.
const PAGE: usize = 4096;

/// Threads a checkpoint compares and copies pages on.
const CHECKPOINT_THREADS: usize = 4;

/// The OS board in memory, for the window's rewind ring (`docs/frontend.md`, "Rewind"):
/// what [`OsBoard::snapshot`] holds (the board state, the marks it saves, the machine), with
/// the RAM regions as 4 KiB pages instead of one packed blob: a zero page is none, and a page
/// equal to the same page of the checkpoint it was taken after is shared with it, so a ring of
/// checkpoints costs one copy of the RAM in use and the pages written between them. It also
/// holds a quantum a debugger stop left suspended (`bus::Machine::suspension`), which no
/// snapshot file does, so a checkpoint may be taken at a stop. In memory only: nothing of it
/// is a file format.
pub struct Checkpoint {
    now_ns: u64,
    /// The board state and the machine without its RAM.
    state: Vec<u8>,
    /// Each bus's RAM regions in map order (master's, then slave's), as pages.
    ram: Vec<Vec<Page>>,
    suspension: Option<bus::Suspension>,
    /// Bytes held: the state and every non-zero page.
    bytes: usize,
    /// Bytes not shared with the checkpoint it was taken after.
    new_bytes: usize,
}

impl Checkpoint {
    /// The guest time it was taken at.
    pub fn now_ns(&self) -> u64 {
        self.now_ns
    }

    /// The memory it holds, bytes (pages shared with another checkpoint counted).
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// The memory it holds that the checkpoint it was taken after does not, bytes.
    pub fn new_bytes(&self) -> usize {
        self.new_bytes
    }

    /// Whether `other` holds the same board: the same state, suspended quantum and RAM (pages
    /// shared between the two compare at once). A checkpoint taken after `other`
    /// ([`OsBoard::checkpoint`] with it as `prev`) of a board in the same state shares every
    /// page with it, so this is cheap then.
    pub fn same_as(&self, other: &Checkpoint) -> bool {
        let page = |a: &Page, b: &Page| match (a, b) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a[..] == b[..],
            _ => false,
        };
        self.now_ns == other.now_ns
            && self.suspension == other.suspension
            && self.state == other.state
            && self.ram.len() == other.ram.len()
            && self
                .ram
                .iter()
                .zip(&other.ram)
                .all(|(a, b)| a.len() == b.len() && a.iter().zip(b).all(|(p, q)| page(p, q)))
    }
}

/// `bytes` as pages, each shared with `prev`'s page at the same index when equal; with the
/// count of new non-zero pages. Compared on [`CHECKPOINT_THREADS`] threads.
fn pages_of(bytes: &[u8], prev: Option<&[Page]>) -> (Vec<Page>, usize) {
    static ZERO: [u8; PAGE] = [0; PAGE];
    let n = bytes.len().div_ceil(PAGE);
    let part = n.div_ceil(CHECKPOINT_THREADS).max(256);
    let one = |first: usize, last: usize| -> (Vec<Page>, usize) {
        let mut out = Vec::with_capacity(last - first);
        let mut new = 0;
        for i in first..last {
            let b = &bytes[i * PAGE..((i + 1) * PAGE).min(bytes.len())];
            let before = prev.and_then(|p| p.get(i)).cloned().flatten();
            let page = match before {
                Some(p) if &p[..] == b => Some(p),
                _ if b == &ZERO[..b.len()] => None,
                _ => {
                    new += 1;
                    Some(Arc::from(b))
                }
            };
            out.push(page);
        }
        (out, new)
    };
    if n <= part {
        return one(0, n);
    }
    std::thread::scope(|s| {
        let parts: Vec<_> = (0..n)
            .step_by(part)
            .map(|first| s.spawn(move || one(first, (first + part).min(n))))
            .collect();
        let mut out = Vec::with_capacity(n);
        let mut new = 0;
        for h in parts {
            let (p, k) = h.join().expect("checkpoint thread");
            out.extend(p);
            new += k;
        }
        (out, new)
    })
}

/// Write `pages` back over `bytes` (zeros where a page is none), on [`CHECKPOINT_THREADS`]
/// threads.
fn write_pages(bytes: &mut [u8], pages: &[Page]) {
    let one = |dst: &mut [u8], pages: &[Page]| {
        for (d, p) in dst.chunks_mut(PAGE).zip(pages) {
            match p {
                Some(p) => d.copy_from_slice(p),
                None => d.fill(0),
            }
        }
    };
    let part = pages.len().div_ceil(CHECKPOINT_THREADS).max(256);
    if pages.len() <= part {
        one(bytes, pages);
        return;
    }
    std::thread::scope(|s| {
        for (d, p) in bytes.chunks_mut(part * PAGE).zip(pages.chunks(part)) {
            s.spawn(move || one(d, p));
        }
    });
}

impl OsBoard {
    /// A [`Checkpoint`] of the board as it is (between runs, or at a debugger stop), its pages
    /// shared with `prev`'s where unchanged (`prev`: a checkpoint of this board).
    pub fn checkpoint(&self, prev: Option<&Checkpoint>) -> Checkpoint {
        let mut state = Vec::new();
        state.put_u64(self.sent).expect("vec");
        self.write_state(&mut state).expect("vec");
        for k in 0..2 {
            let mk = self.marks[k].borrow();
            state.put_u8(u8::from(mk.os_ns.is_some())).expect("vec");
            state.put_u64(mk.os_ns.unwrap_or(0)).expect("vec");
            state.put_u64(mk.last_new_ns).expect("vec");
        }
        self.m.snapshot_with(&mut state, false).expect("vec");
        for &core in cores_of(self.model) {
            // nothing without `[dcache]`
            self.m.bus(core).write_dcache(&mut state).expect("vec");
        }
        let mut ram = Vec::new();
        let mut pages = 0usize;
        let mut new = 0usize;
        for &core in cores_of(self.model) {
            for (_, bytes) in self.m.bus(core).ram_regions() {
                let before = prev.and_then(|p| p.ram.get(ram.len())).map(Vec::as_slice);
                let (p, k) = pages_of(bytes, before);
                pages += p.iter().flatten().count();
                new += k;
                ram.push(p);
            }
        }
        Checkpoint {
            now_ns: self.m.now_ns(),
            bytes: state.len() + pages * PAGE,
            new_bytes: state.len() + new * PAGE,
            state,
            ram,
            suspension: self.m.suspension(),
        }
    }

    /// Put the board back to `c`, a [`OsBoard::checkpoint`] of this board: it continues
    /// exactly as the board it was taken from did (its RAM, its state, a suspended quantum).
    /// As after [`OsBoard::restore`], the marks other than those saved start afresh. On an
    /// error the board is left partly restored and must not be run.
    pub fn restore_checkpoint(&mut self, c: &Checkpoint) -> std::io::Result<()> {
        let mut i = 0;
        for &core in cores_of(self.model) {
            // the lines of the state left put their bytes into the RAM: before the checkpoint's
            self.m.bus_mut(core).drop_dcache();
            for (_, bytes) in self.m.bus_mut(core).ram_regions_mut() {
                let pages = c
                    .ram
                    .get(i)
                    .filter(|p| p.len() == bytes.len().div_ceil(PAGE))
                    .ok_or_else(|| bad("checkpoint: RAM regions differ"))?;
                write_pages(bytes, pages);
                i += 1;
            }
        }
        let r = &mut c.state.as_slice();
        let sent = r.get_u64()?;
        let fine_until = r.get_u64()?;
        let audit = [r.get_u8()? != 0, r.get_u8()? != 0];
        let mut extra = [(None, 0u64); 2];
        for e in &mut extra {
            let has = r.get_u8()? != 0;
            let os_ns = r.get_u64()?;
            e.0 = has.then_some(os_ns);
            e.1 = r.get_u64()?;
        }
        self.m.restore_with(r, false)?;
        for &core in cores_of(self.model) {
            self.m.bus_mut(core).read_dcache(r)?;
        }
        if !r.is_empty() {
            return Err(bad("checkpoint: machine left bytes"));
        }
        self.m.set_suspension(c.suspension);
        self.policy.fine_until_ns = fine_until;
        self.policy.seen(self.bridge.changes());
        let off_rest = self.bridge.watch.off_rest() != 0;
        let idle = self.policy.events && self.policy.idle_closed(self.m.now_ns(), off_rest);
        self.bridge.watch.set_idle(idle);
        self.sent = sent;
        self.from_machine = None;
        let now = self.m.now_ns();
        self.now.set(now);
        for (k, (os_ns, last_new)) in extra.into_iter().enumerate() {
            {
                let mut mk = self.marks[k].borrow_mut();
                mk.os_ns = os_ns;
                mk.last_new_ns = last_new;
                mk.now = now;
            }
            self.audit_on[k] = audit[k];
            if audit[k] && self.obs.report {
                self.m.bus_mut([MASTER, SLAVE][k]).set_backing_audit(true);
            }
        }
        self.gates_reset();
        Ok(())
    }
}

/// The cpu-bf core inside the ROM model of `core`, if it is one.
fn bare(b: &OsBoard, core: CoreId) -> &dyn Cpu {
    let c = b.m.cpu(core);
    match c.as_any().downcast_ref::<rom::RomCore>() {
        Some(r) => r.inner(),
        None => c,
    }
}

/// A board's end state, for comparing a run with its replay. On a unit with one core the second of
/// each pair is 0 (`insns`: `None`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Digest {
    /// Guest time, ns.
    pub now_ns: u64,
    /// Each core's PC.
    pub pc: [u32; 2],
    /// Each core's cycles on the machine's clock.
    pub cycles: [u64; 2],
    /// Each core's instruction count (from the caller's counter; `None` if it has none).
    pub insns: [Option<u64>; 2],
    /// Each bus's snapshot hash: RAM, MMR backing store, every device.
    pub bus: [u64; 2],
    /// The hash of [`OsBoard::state_bytes`].
    pub board: u64,
    /// The panel GRAM's hash (0 without a display).
    pub frame: u64,
    /// The audio tap's hash as the caller accumulated it (DAC words in order).
    pub audio: u64,
}

impl Digest {
    /// The digest of `b`. `count` reads a bare core's instruction count; `audio` is the
    /// caller's running hash of the DAC words it drained ([`audio_hash`]).
    pub fn of(b: &OsBoard, count: &dyn Fn(&dyn Cpu) -> Option<u64>, audio: u64) -> Digest {
        // hashed as written: the same value as hashing the snapshot bytes, without them
        let bus = |core: CoreId| {
            let mut h = bus::fnv::FnvWriter(FNV0);
            b.m.bus(core)
                .snapshot(&mut h)
                .expect("the hash takes every write");
            h.0
        };
        let frame = b.io().frame().map_or(0, |f| {
            let px: Vec<u8> = f.pixels.iter().flat_map(|p| p.to_le_bytes()).collect();
            fnv64(FNV0, &px)
        });
        let each = |f: &dyn Fn(CoreId) -> u64| {
            let mut v = [0; 2];
            for (v, &core) in v.iter_mut().zip(b.cores()) {
                *v = f(core);
            }
            v
        };
        let mut insns = [None; 2];
        for (n, &core) in insns.iter_mut().zip(b.cores()) {
            *n = count(bare(b, core));
        }
        Digest {
            now_ns: b.m.now_ns(),
            pc: each(&|c| u64::from(bare(b, c).regs().pc)).map(|pc| pc as u32),
            cycles: each(&|c| b.m.core_cycles(c)),
            insns,
            bus: each(&bus),
            board: b.state_hash(),
            frame,
            audio,
        }
    }

    /// One `key value` line each.
    pub fn to_text(&self) -> String {
        let o = |v: Option<u64>| v.map_or("-".to_string(), |n| n.to_string());
        format!(
            "now_ns {}\npc {:08x} {:08x}\ncycles {} {}\ninsns {} {}\nbus {:016x} {:016x}\n\
             board {:016x}\nframe {:016x}\naudio {:016x}\n",
            self.now_ns,
            self.pc[0],
            self.pc[1],
            self.cycles[0],
            self.cycles[1],
            o(self.insns[0]),
            o(self.insns[1]),
            self.bus[0],
            self.bus[1],
            self.board,
            self.frame,
            self.audio
        )
    }
}

/// Fold DAC words into a running audio hash.
pub fn audio_hash(h: u64, words: &[u32]) -> u64 {
    words.iter().fold(h, |h, w| fnv64(h, &w.to_le_bytes()))
}

/// Where two boards' states differ: the timeline, each core's clock, state and CPU, each
/// device by id and name, and the rest of each bus (RAM, backing store). Empty when equal.
pub fn diff(a: &OsBoard, b: &OsBoard) -> Vec<String> {
    let mut out = Vec::new();
    let blob = |f: &dyn Fn(&mut Vec<u8>) -> std::io::Result<()>| {
        let mut v = Vec::new();
        f(&mut v).expect("a Vec takes every write");
        v
    };
    if a.m.now_ns() != b.m.now_ns() {
        out.push(format!("time {} vs {}", a.m.now_ns(), b.m.now_ns()));
    }
    if blob(&|v| a.m.timeline().write_to(v)) != blob(&|v| b.m.timeline().write_to(v)) {
        out.push("timeline".into());
    }
    // The policy's state; `fine_quanta`/`fine_guest_ns` are run counters, not state.
    let state = |p: &QuantumPolicy| (p.coarse_ns, p.fine_ns, p.window_ns, p.fine_until_ns);
    if state(&a.policy) != state(&b.policy) {
        out.push(format!("policy {:?} vs {:?}", a.policy, b.policy));
    }
    for (k, &core) in a.cores().iter().enumerate() {
        if a.m.core_cycles(core) != b.m.core_cycles(core) {
            out.push(format!("core {k} cycles"));
        }
        if a.m.core_state(core) != b.m.core_state(core) {
            out.push(format!("core {k} state"));
        }
        if blob(&|v| a.m.cpu(core).snapshot(v)) != blob(&|v| b.m.cpu(core).snapshot(v)) {
            out.push(format!("core {k} cpu"));
        }
        let (ba, bb) = (a.m.bus(core), b.m.bus(core));
        let mut devs = false;
        for id in 0..ba.device_count().min(bb.device_count()) {
            let id = DeviceId(id as u16);
            let (da, db) = (ba.device(id), bb.device(id));
            if blob(&|v| da.snapshot(v)) != blob(&|v| db.snapshot(v)) {
                devs = true;
                out.push(format!("core {k} device {} {}", id.0, da.name()));
            }
        }
        if !devs && blob(&|v| ba.snapshot(v)) != blob(&|v| bb.snapshot(v)) {
            out.push(format!("core {k} bus (RAM, backing store or lines)"));
        }
    }
    out
}

/// One input as sent: the guest time it was sent at and the event (the time it was queued for).
#[derive(Clone, Debug, PartialEq)]
pub struct Sent {
    /// The machine's time when it was sent, ns (a quantum boundary).
    pub now_ns: u64,
    /// The time used and the input.
    pub event: Event,
}

/// A session's inputs, in send order. The text form is an input script (`devices::script`)
/// with each line's send time as a `# sent <ns>` comment, so it also replays as a script.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Recording {
    /// The inputs.
    pub sends: Vec<Sent>,
}

impl Recording {
    /// The text form.
    pub fn to_text(&self) -> String {
        let mut s = String::new();
        for x in &self.sends {
            let line = script::format(std::slice::from_ref(&x.event));
            s.push_str(line.trim_end());
            s.push_str(&format!(" # sent {}\n", x.now_ns));
        }
        s
    }

    /// Parse the text form (send order is line order).
    pub fn parse(text: &str) -> Result<Recording, String> {
        let mut sends = Vec::new();
        for (i, raw) in text.lines().enumerate() {
            let (body, comment) = raw.split_once('#').unwrap_or((raw, ""));
            if body.trim().is_empty() {
                continue;
            }
            let ev = script::parse(body).map_err(|e| format!("line {}: {e:?}", i + 1))?;
            let [event] = <[Event; 1]>::try_from(ev).map_err(|_| format!("line {}", i + 1))?;
            let now_ns = comment
                .trim()
                .strip_prefix("sent")
                .and_then(|n| n.trim().parse().ok())
                .ok_or_else(|| format!("line {}: no `# sent <ns>`", i + 1))?;
            sends.push(Sent { now_ns, event });
        }
        Ok(Recording { sends })
    }
}

/// The recording's file in a record directory.
pub const INPUTS_FILE: &str = "inputs.rec";
/// The end state's file in a record directory.
pub const END_FILE: &str = "end.txt";

/// Records a session: every input sent, snapshots at chosen times.
pub struct Recorder {
    /// The inputs so far.
    pub rec: Recording,
    dir: PathBuf,
    /// Snapshot times still to take, ascending.
    pub pending: Vec<u64>,
    /// Snapshots written: (time, file).
    pub written: Vec<(u64, PathBuf)>,
}

impl Recorder {
    /// Record into `dir` (created), with snapshots at the first boundary at or after each of
    /// `snapshots_ns`.
    pub fn new(dir: &Path, mut snapshots_ns: Vec<u64>) -> Result<Recorder, String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        snapshots_ns.sort_unstable();
        snapshots_ns.dedup();
        Ok(Recorder {
            rec: Recording::default(),
            dir: dir.to_path_buf(),
            pending: snapshots_ns,
            written: Vec::new(),
        })
    }

    /// Send `input` to `b` for `at_ns` and log it.
    pub fn send(&mut self, b: &mut OsBoard, at_ns: u64, input: Input) -> u64 {
        let now_ns = b.machine().now_ns();
        let at = b.send(at_ns, input.clone());
        self.rec.sends.push(Sent {
            now_ns,
            event: Event { at_ns: at, input },
        });
        at
    }

    /// The next snapshot time (the run loop stops there).
    pub fn due_ns(&self) -> Option<u64> {
        self.pending.first().copied()
    }

    /// Take the snapshots that are due at `b`'s time.
    pub fn after_run(&mut self, b: &mut OsBoard) -> Result<(), String> {
        let now = b.machine().now_ns();
        while self.pending.first().is_some_and(|&t| t <= now) {
            self.pending.remove(0);
            let p = self.dir.join(format!("snap_{now}.bin"));
            if !self.written.iter().any(|w| w.0 == now) {
                b.snapshot_file(&p)?;
                self.written.push((now, p));
            }
        }
        Ok(())
    }

    /// Write the inputs and the end state.
    pub fn finish(&self, end: &Digest) -> Result<(), String> {
        let w = |name: &str, text: String| {
            let p = self.dir.join(name);
            std::fs::write(&p, text).map_err(|e| format!("{}: {e}", p.display()))
        };
        w(INPUTS_FILE, self.rec.to_text())?;
        w(END_FILE, end.to_text())
    }
}

/// Plays a recording back into a board.
pub struct Player {
    rec: Recording,
    next: usize,
}

impl Player {
    /// Play `rec` into a board that has had `sent` inputs already (0 fresh, a snapshot's
    /// header's `sent` after a restore).
    pub fn new(rec: Recording, sent: u64) -> Player {
        Player {
            rec,
            next: sent as usize,
        }
    }

    /// Load a record directory's inputs.
    pub fn load(dir: &Path, sent: u64) -> Result<Player, String> {
        let p = dir.join(INPUTS_FILE);
        let text = std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
        Ok(Player::new(Recording::parse(&text)?, sent))
    }

    /// The next send's time (the run loop stops there).
    pub fn due_ns(&self) -> Option<u64> {
        self.rec.sends.get(self.next).map(|s| s.now_ns)
    }

    /// Send every input due at `b`'s time. An input whose send time has passed means the
    /// replay's boundaries differ from the recording's: that is an error, not a late send.
    pub fn feed(&mut self, b: &mut OsBoard) -> Result<(), String> {
        let now = b.machine().now_ns();
        while let Some(s) = self.rec.sends.get(self.next) {
            if s.now_ns > now {
                break;
            }
            if s.now_ns < now {
                return Err(format!(
                    "replay: input {} was sent at {} ns, the replay is at {now} ns",
                    self.next, s.now_ns
                ));
            }
            b.send(s.event.at_ns, s.event.input.clone());
            self.next += 1;
        }
        Ok(())
    }

    /// Inputs not sent yet.
    pub fn remaining(&self) -> usize {
        self.rec.sends.len() - self.next
    }
}

/// What one CLI run does besides running: snapshots at given times, recording, or replaying a
/// recording and checking its end state. The `crate::os_io::RunHooks` of `emu-xy run`.
pub struct Session<'a> {
    /// `--snapshot-at`: (time, file), taken at the first boundary at or after the time.
    pub snapshots: Vec<(u64, PathBuf)>,
    /// `--record`.
    pub record: Option<Recorder>,
    /// `--replay`: the record directory.
    pub replay: Option<PathBuf>,
    /// Reads a bare core's instruction count for the end digest.
    pub count: &'a dyn Fn(&dyn Cpu) -> Option<u64>,
    player: Option<Player>,
    audio: u64,
    from_start: bool,
}

impl<'a> Session<'a> {
    /// A session that only runs.
    pub fn new(count: &'a dyn Fn(&dyn Cpu) -> Option<u64>) -> Session<'a> {
        Session {
            snapshots: Vec::new(),
            record: None,
            replay: None,
            count,
            player: None,
            audio: FNV0,
            from_start: true,
        }
    }
}

/// The inputs of `events` a run sends to `b` at its start: all of them on a fresh board, all
/// but the first [`OsBoard::inputs_sent`] on one restored from a board snapshot (the inputs the
/// snapshot holds, when it came from a run of the same scenario). A machine snapshot keeps no
/// such count, so on a board restored from one every input is sent, and an input timed before
/// the snapshot is refused (it would be sent late, at the snapshot's time).
pub fn events_to_send<'e>(b: &OsBoard, events: &'e [Event]) -> Result<&'e [Event], String> {
    if let Some(t) = b.restored_from_machine() {
        if let Some(e) = events.iter().find(|e| e.at_ns < t) {
            return Err(format!(
                "the input script has an input at {} ns, before the machine snapshot's time \
                 ({t} ns); a machine snapshot keeps no count of the inputs sent before it, so a \
                 script run from one starts at or after its time (docs/cli.md)",
                e.at_ns
            ));
        }
    }
    Ok(&events[(b.inputs_sent() as usize).min(events.len())..])
}

/// The digest lines that are compared: all of them from the recording's start, all but the
/// audio (drained only since the restore) from a snapshot.
fn compared(text: &str, from_start: bool) -> Vec<&str> {
    text.lines()
        .filter(|l| from_start || !l.starts_with("audio "))
        .collect()
}

impl crate::os_io::RunHooks for Session<'_> {
    fn start(&mut self, b: &mut OsBoard, events: &[Event]) -> Result<(), String> {
        self.from_start = b.m.now_ns() == 0;
        self.snapshots.sort_by_key(|s| s.0);
        if let (Some(_), Some(t)) = (&self.replay, b.restored_from_machine()) {
            return Err(format!(
                "--replay from a machine snapshot (taken at {t} ns): it keeps no count of the \
                 inputs sent before it, so the recording's inputs cannot be matched to it; \
                 restore one of the recording's own snapshots (docs/cli.md)"
            ));
        }
        if let Some(dir) = &self.replay {
            // the recording's inputs, not the scenario's
            let mut p = Player::load(dir, b.inputs_sent())?;
            p.feed(b)?;
            self.player = Some(p);
            return Ok(());
        }
        match self.record.as_mut() {
            Some(_) if !self.from_start => {
                Err("--record starts from reset (a recording from a snapshot would lack the inputs the snapshot holds)".into())
            }
            Some(r) => {
                for e in events {
                    r.send(b, e.at_ns, e.input.clone());
                }
                r.after_run(b)
            }
            None => {
                for e in events_to_send(b, events)? {
                    b.send(e.at_ns, e.input.clone());
                }
                Ok(())
            }
        }
    }

    fn due_ns(&self) -> Option<u64> {
        [
            self.snapshots.first().map(|s| s.0),
            self.record.as_ref().and_then(Recorder::due_ns),
            self.player.as_ref().and_then(Player::due_ns),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn audio(&mut self, words: &[u32]) {
        self.audio = audio_hash(self.audio, words);
    }

    fn stop(&mut self, b: &mut OsBoard) -> Result<(), String> {
        let now = b.m.now_ns();
        while self.snapshots.first().is_some_and(|s| s.0 <= now) {
            let (_, p) = self.snapshots.remove(0);
            b.snapshot_file(&p)?;
        }
        if let Some(r) = self.record.as_mut() {
            r.after_run(b)?;
        }
        if let Some(p) = self.player.as_mut() {
            p.feed(b)?;
        }
        Ok(())
    }

    fn end(&mut self, b: &mut OsBoard) -> Result<String, String> {
        let d = Digest::of(b, self.count, self.audio);
        let text = d.to_text();
        if let Some(r) = &self.record {
            r.finish(&d)?;
            return Ok(format!(
                "recorded {} inputs, {} snapshots\n{text}",
                r.rec.sends.len(),
                r.written.len()
            ));
        }
        if let Some(dir) = &self.replay {
            let p = dir.join(END_FILE);
            let want = std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
            let left = self.player.as_ref().map_or(0, Player::remaining);
            let (w, g) = (
                compared(&want, self.from_start),
                compared(&text, self.from_start),
            );
            if left != 0 || w != g {
                let bad: Vec<String> = w
                    .iter()
                    .zip(&g)
                    .filter(|(x, y)| x != y)
                    .map(|(x, y)| format!("recorded `{x}`, replayed `{y}`"))
                    .collect();
                return Err(format!(
                    "replay differs from {}: {left} inputs not sent; {}",
                    dir.display(),
                    bad.join("; ")
                ));
            }
            let what = if self.from_start {
                "all"
            } else {
                "all but audio"
            };
            return Ok(format!("replay matches the recording ({what})\n{text}"));
        }
        Ok(text)
    }
}

/// Run `b` to `limit_ns` in steps that stop at `due` times (snapshots, sends), calling
/// `at_stop` after each step; ends on anything but `End::Limit` or at the limit. A helper
/// for tests and tools; the CLI's loop does the same with its own stops.
pub fn run_with_stops(
    b: &mut OsBoard,
    limit_ns: u64,
    stall_ns: u64,
    mut due: impl FnMut() -> Option<u64>,
    mut at_stop: impl FnMut(&mut OsBoard) -> Result<(), String>,
) -> Result<End, String> {
    at_stop(b)?;
    loop {
        let now = b.machine().now_ns();
        if now >= limit_ns {
            return Ok(End::Limit);
        }
        let next = due().map_or(limit_ns, |d| d.clamp(now + 1, limit_ns));
        let end = b.run(next, stall_ns, |_| false);
        at_stop(b)?;
        if end != End::Limit {
            return Ok(end);
        }
    }
}

impl OsBoard {
    /// The end of the fine-quantum window (`QuantumPolicy`), ns; in the past when none is open.
    pub fn fine_window_until(&self) -> u64 {
        self.policy.fine_until_ns
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use devices::script::Input;

    /// A snapshot's card comes back whole on the card it was taken on, on the factory card and
    /// on a later storage file; not on a card of other content.
    #[test]
    fn a_snapshots_card_comes_back_on_another_storage_file() {
        use images::emmc::{Geometry, Partition, SECTOR};
        let card = |w: &[(u64, u8)]| {
            let mut c = EmmcImage::new(Geometry::opxy(1));
            for &(l, b) in w {
                c.write(Partition::User, l, &[b; SECTOR]);
            }
            c
        };
        let factory = card(&[(0, 1), (8, 2), (800, 3)]);
        let then = card(&[(0, 1), (8, 7), (9, 7), (4000, 4)]);
        let later = card(&[(0, 9), (8, 2), (800, 3), (5000, 5)]);
        let c = CardBase::new(&then, &factory);
        let mut bytes = Vec::new();
        c.write(&mut bytes).unwrap();
        assert_eq!(CardBase::read(&mut bytes.as_slice()).unwrap(), c);
        assert!(CardBase::read(&mut &bytes[..bytes.len() - 1]).is_err());

        let on = |here: &EmmcImage, factory: Option<&EmmcImage>| {
            let changes = c.changes_on(here, factory)?;
            let mut got = here.clone();
            for ((p, l), s) in &changes {
                assert_eq!(*p, Partition::User as u8);
                got.write(Partition::User, *l, s);
            }
            assert_eq!(user_area_hash(&got), user_area_hash(&then));
            for l in [0, 8, 9, 800, 4000, 5000] {
                let at = |c: &EmmcImage| c.read_sectors(Partition::User, l, 1);
                assert_eq!(at(&got), at(&then), "{l}");
            }
            Ok::<_, String>(changes.len())
        };
        assert_eq!(on(&then, None), Ok(0), "its own card: nothing to do");
        assert!(on(&factory, None).unwrap() > 0);
        assert!(on(&later, Some(&factory)).unwrap() > 0);
        assert!(on(&later, None).is_err());
        assert!(on(&later, Some(&then)).is_err(), "not that factory card");
        // on a board without a storage file the record is two hashes
        let plain = CardBase::new(&factory, &factory);
        assert_eq!(plain.pages, vec![]);
    }

    #[test]
    fn a_recording_round_trips_through_its_text_in_send_order() {
        let ev = |at_ns, input| Event { at_ns, input };
        let rec = Recording {
            sends: vec![
                Sent {
                    now_ns: 10_000,
                    event: ev(
                        5_000_000,
                        Input::Key {
                            index: 3,
                            down: true,
                        },
                    ),
                },
                Sent {
                    now_ns: 0,
                    event: ev(
                        1_000_000,
                        Input::Key {
                            index: 3,
                            down: false,
                        },
                    ),
                },
            ],
        };
        let text = rec.to_text();
        assert_eq!(Recording::parse(&text).unwrap(), rec, "{text}");
        // it is also an input script
        assert_eq!(script::parse(&text).unwrap().len(), 2);
    }

    /// `InputPort::restore` decodes a pending entry as the PSoC's first, then the Nordic's:
    /// whatever it decodes to must inject the same bytes again, for either target.
    #[test]
    fn every_input_kind_survives_the_input_queues_decoding() {
        use devices::script::Target;
        let all = [
            Input::Key {
                index: 7,
                down: true,
            },
            Input::Ctl {
                index: 2,
                value: 0x1234,
            },
            Input::Power { mode: 3 },
            Input::KeyStatus([1, 2, 3, 4, 5, 6, 7, 8]),
            Input::PsocRaw {
                id: 0x42,
                data: vec![9, 8],
            },
            Input::BleConnect { port: 1 },
            Input::BleDisconnect { port: 1 },
            Input::BleMidi {
                port: 0,
                bytes: vec![0x90, 60, 100],
            },
            Input::BleGreet { flag: 1 },
            Input::NordicRaw {
                id: 0x21,
                data: vec![5],
            },
        ];
        for input in all {
            let (id, data) = input.to_inject();
            let back = Input::from_inject(Target::Psoc, id, &data)
                .or_else(|| Input::from_inject(Target::Nordic, id, &data))
                .unwrap_or_else(|| panic!("{input:?} does not decode"));
            assert_eq!(
                back.to_inject(),
                (id, data),
                "{input:?} came back as {back:?}"
            );
        }
    }

    #[test]
    fn packing_round_trips_zero_and_literal_blocks() {
        let mut data = vec![0u8; BLOCK * 3 + 17];
        data[BLOCK + 5] = 9;
        data[BLOCK * 3 + 16] = 1;
        let mut v = Vec::new();
        write_packed(&mut v, &data).unwrap();
        assert_eq!(v.len(), 8 + 4 + BLOCK + 17, "a zero block is its tag alone");
        assert_eq!(read_packed(&mut v.as_slice()).unwrap(), data);
    }

    #[test]
    fn a_line_without_its_send_time_is_refused() {
        assert!(Recording::parse("1ms key 3 down\n").is_err());
    }

    #[test]
    fn the_header_is_checked() {
        let mut v = Vec::new();
        v.extend_from_slice(b"OPXYSNAQ");
        assert!(read_header(&mut v.as_slice()).is_err());
        let mut v = MAGIC.to_vec();
        v.put_u32(VERSION + 1).unwrap();
        let e = read_header(&mut v.as_slice()).unwrap_err().to_string();
        assert!(e.contains("version"), "{e}");
        let mut v = MAGIC.to_vec();
        v.put_u32(VERSION).unwrap();
        for x in [1u64, 2, 3, 4] {
            v.put_u64(x).unwrap();
        }
        let h = read_header(&mut v.as_slice()).unwrap();
        assert_eq!((h.config, h.images, h.now_ns, h.sent), (1, 2, 3, 4));
    }

    /// `[os] otp`/`otp_slave`: synthetic files in a scratch directory.
    mod otp {
        use super::*;
        use crate::os::Observers;
        use cpu_api::{Budget, Bus, Width};
        use images::emmc::Geometry;

        const BUF: u32 = 0x1180_0100;

        fn dir() -> PathBuf {
            let d = std::env::temp_dir().join(format!("board-otp-{}", std::process::id()));
            std::fs::create_dir_all(&d).unwrap();
            d
        }

        /// A board file in [`dir`] with `files` beside it and `extra` in `[os]`.
        fn file(files: &[(&str, &str)], extra: &str) -> BoardFile {
            let d = dir();
            for (name, text) in files {
                std::fs::write(d.join(name), text).unwrap();
            }
            let p = d.join(format!("board-{}.toml", extra.len() + files.len()));
            std::fs::write(&p, format!("[os]\nstall_ms = 100000\n{extra}")).unwrap();
            BoardFile::load(&p).unwrap()
        }

        fn board(f: &BoardFile) -> OsBoard {
            OsBoard::new(
                f,
                Box::new(cpu_bf::interp::Interp::new()),
                Box::new(cpu_bf::interp::Interp::new()),
                // `JUMP.S 0` at 0x11a00000: the master spins after the ROM's boot
                crate::os_reset::tests::flash(&[0x00, 0x20]),
                EmmcImage::new(Geometry::opxy(1)),
                Observers::NONE,
            )
            .unwrap()
        }

        /// Call `entry` (`adi_rom_otp_get` or `_adi_get`) for `cmd` on `core` through the
        /// core's own ROM model, one service: R0 and the 8 bytes at the buffer after it.
        fn call(b: &mut OsBoard, core: bus::CoreId, entry: u32, cmd: u32) -> (u32, Vec<u8>) {
            let m = b.machine();
            m.bus_mut(core).write(BUF, Width::B4, 0xeeee_eeee).unwrap();
            m.bus_mut(core)
                .write(BUF + 4, Width::B4, 0xeeee_eeee)
                .unwrap();
            let r = m.cpu_mut(core).regs_mut();
            r.pc = entry;
            r.r[0] = cmd;
            r.r[1] = BUF;
            r.rets = 0x11a0_0000;
            let one = Budget {
                cycles: u64::MAX,
                instructions: 1,
                overrun: 0,
            };
            m.run_core(core, one);
            let r = m.cpu(core).regs();
            assert_eq!(r.pc, 0x11a0_0000, "the call returned");
            (r.r[0], m.bus(core).memory(BUF, 8).unwrap().to_vec())
        }

        const GET: u32 = 0x0400_0048;
        const ADI: u32 = 0x0400_004c;
        const UNSET: [u8; 8] = [0xee; 8];

        /// The key reaches its own chip's ROM model only: the item through the ROM call on
        /// the master and not the slave with `otp`, the reverse with `otp_slave`; neither
        /// key keeps the stub on both.
        #[test]
        fn otp_is_the_masters_and_otp_slave_the_slaves() {
            let files = [
                ("m.otp", "# synthetic\nget 1 4d41535445523031\n"),
                ("s.otp", "get 1 534c415645303032\nadi 0x13 0102\n"),
            ];
            let f = file(&files, "otp = \"m.otp\"\n");
            let mut b = board(&f);
            assert_eq!(call(&mut b, MASTER, GET, 1), (1, b"MASTER01".to_vec()));
            assert_eq!(call(&mut b, SLAVE, GET, 1), (0, UNSET.to_vec()));
            assert!(b
                .report()
                .contains("otp: master get 0x1 (8 bytes); slave none\n"));

            let f = file(&files, "otp_slave = \"s.otp\"\n");
            let mut b = board(&f);
            assert_eq!(call(&mut b, MASTER, GET, 1), (0, UNSET.to_vec()));
            assert_eq!(call(&mut b, SLAVE, GET, 1), (1, b"SLAVE002".to_vec()));
            let mut want = vec![1, 2];
            want.extend([0xee; 6]);
            assert_eq!(call(&mut b, SLAVE, ADI, 0x13), (1, want));
            assert_eq!(call(&mut b, MASTER, ADI, 0x13), (0, UNSET.to_vec()));

            let f = file(&files, "otp = \"m.otp\"\notp_slave = \"s.otp\"\n");
            let mut b = board(&f);
            assert_eq!(call(&mut b, MASTER, GET, 1).1, b"MASTER01");
            assert_eq!(call(&mut b, SLAVE, GET, 1).1, b"SLAVE002");
            let r = b.report();
            assert!(
                !r.contains("4d41") && !r.contains("MASTER01"),
                "no bytes in the report: {r}"
            );

            let mut b = board(&file(&[], ""));
            for core in [MASTER, SLAVE] {
                assert_eq!(call(&mut b, core, GET, 1), (0, UNSET.to_vec()));
            }
            assert!(!b.report().contains("otp"));
        }

        /// A bad file fails the board load with `path:line:`; a relative path is the board
        /// file's directory's.
        #[test]
        fn a_bad_otp_file_fails_the_board_load() {
            let d = dir();
            std::fs::write(d.join("bad.otp"), "get 1 00\n\nget 2 0\n").unwrap();
            let p = d.join("bad-board.toml");
            std::fs::write(&p, "[os]\notp_slave = \"bad.otp\"\n").unwrap();
            let e = BoardFile::load(&p).unwrap_err();
            let want = format!("{}:3: ", d.join("bad.otp").display());
            assert!(e.starts_with(&want), "{e}");
            std::fs::write(&p, "[os]\notp = \"missing.otp\"\n").unwrap();
            let e = BoardFile::load(&p).unwrap_err();
            assert!(
                e.starts_with(&d.join("missing.otp").display().to_string()),
                "{e}"
            );
        }

        /// The restore rule: the contents are configuration, in the config hash, so a
        /// snapshot restores only into a board with the same contents on the same chip,
        /// and the restored board answers from them; a board without the keys hashes as
        /// before they existed.
        #[test]
        fn a_snapshot_restores_only_with_the_same_otp() {
            let files = [
                ("a.otp", "get 1 4141414141414141\n"),
                (
                    "a2.otp",
                    "# the same item, another file\nget 0x1 41414141 41414141\n",
                ),
                ("b.otp", "get 1 4242424242424242\n"),
            ];
            let a = file(&files, "otp = \"a.otp\"\n");
            let a2 = file(&files, "otp = \"a2.otp\"\n#\n");
            let b = file(&files, "otp = \"b.otp\"\n");
            let a_slave = file(&files, "otp_slave = \"a.otp\"\n");
            let none = file(&[], "");
            let plain = BoardFile::parse("[os]\nstall_ms = 100000\n", Path::new("/")).unwrap();
            assert_eq!(config_hash(&none), config_hash(&plain), "no key: as before");
            assert_eq!(
                config_hash(&a),
                config_hash(&a2),
                "the contents, not the path"
            );
            for other in [&b, &a_slave, &none] {
                assert_ne!(config_hash(&a), config_hash(other));
            }

            let mut src = board(&a);
            src.run(200_000, u64::MAX, |_| false);
            let snap = src.snapshot_bytes();
            for other in [&b, &a_slave, &none] {
                let e = board(other).restore(&mut snap.as_slice()).unwrap_err();
                assert!(e.to_string().contains("another board configuration"), "{e}");
            }
            let mut dst = board(&a2);
            dst.restore(&mut snap.as_slice()).unwrap();
            assert_eq!(dst.state_bytes(), src.state_bytes());
            assert_eq!(call(&mut dst, MASTER, GET, 1), (1, b"AAAAAAAA".to_vec()));
        }
    }

    #[test]
    fn the_config_hash_ignores_names_and_io_and_sees_the_quanta() {
        let base = BoardFile::parse("[os]\nos = \"a.ldr\"\n", Path::new("/")).unwrap();
        let named = BoardFile::parse(
            "[os]\nos = \"a.ldr\"\nfunctions = \"f.tsv\"\nstall_ms = 5\nrestore = \"s.bin\"\n\
             fast_start_ms = 3600\n",
            Path::new("/"),
        )
        .unwrap();
        assert_eq!(config_hash(&base), config_hash(&named));
        let fine = BoardFile::parse(
            "[os]\nos = \"a.ldr\"\nfine_quantum_ns = 7\n",
            Path::new("/"),
        )
        .unwrap();
        assert_ne!(config_hash(&base), config_hash(&fine));
        assert_eq!(named.os.unwrap().restore, Some(PathBuf::from("/s.bin")));
    }

    /// `[os] crc_table`/`crc_whiten` parse as an address and a byte, change the hash
    /// (the peers' replies change), and are refused out of range.
    #[test]
    fn the_peers_crc_keys_parse_and_enter_the_hash() {
        let base = BoardFile::parse("[os]\nos = \"a.ldr\"\n", Path::new("/")).unwrap();
        let wb = BoardFile::parse(
            "[os]\nos = \"a.ldr\"\ncrc_table = 0x8807ae72\ncrc_whiten = 0xa5\n",
            Path::new("/"),
        )
        .unwrap();
        let os = wb.os.clone().unwrap();
        assert_eq!(
            (os.crc_table, os.crc_whiten),
            (Some(0x8807_ae72), Some(0xa5))
        );
        assert_eq!(base.os.clone().unwrap().crc_table, None);
        assert_ne!(config_hash(&base), config_hash(&wb));
        let w0 = BoardFile::parse(
            "[os]\nos = \"a.ldr\"\ncrc_table = 0x8807ae72\n",
            Path::new("/"),
        )
        .unwrap();
        assert_ne!(config_hash(&w0), config_hash(&wb));
        assert!(BoardFile::parse("[os]\ncrc_whiten = 0x1a5\n", Path::new("/")).is_err());
        assert!(BoardFile::parse("[os]\ncrc_table = 0x1_0000_0000\n", Path::new("/")).is_err());
    }

    /// `[os] crc`: `"s06"` is taken, everything else refused, it is refused beside the
    /// table keys, and it enters the hash while a file without it hashes as before.
    /// `[os] fine_idle_us` enters the hash when not 0 under the `"events"` policy: the default
    /// hashes as the value written out, 0 as before the key existed, and the `"window"` policy
    /// ignores it.
    #[test]
    fn the_fine_idle_key_enters_the_hash() {
        let parse = |s: &str| BoardFile::parse(s, Path::new("/")).unwrap();
        let base = parse("[os]\nos = \"a.ldr\"\n");
        let dflt = parse(&format!(
            "[os]\nos = \"a.ldr\"\nfine_idle_us = {}\n",
            crate::os::DEFAULT_FINE_IDLE_US
        ));
        let off = parse("[os]\nos = \"a.ldr\"\nfine_idle_us = 0\n");
        let other = parse("[os]\nos = \"a.ldr\"\nfine_idle_us = 5\n");
        assert_eq!(config_hash(&base), config_hash(&dflt));
        assert_ne!(config_hash(&base), config_hash(&off));
        assert_ne!(config_hash(&base), config_hash(&other));
        let w = parse("[os]\nos = \"a.ldr\"\nfine_policy = \"window\"\n");
        let w5 = parse("[os]\nos = \"a.ldr\"\nfine_policy = \"window\"\nfine_idle_us = 5\n");
        assert_eq!(config_hash(&w), config_hash(&w5));
    }

    #[test]
    fn the_peers_computed_crc_key() {
        let parse = |s: &str| BoardFile::parse(s, Path::new("/"));
        // a flash image: the boot source whose peers look for the table by default (a built
        // flash has them compute the byte, `BoardFile::peers_compute_crc`)
        const F: &str = "[images]\nflash = \"f.bin\"\n";
        let base = parse(&format!("{F}[os]\nos = \"a.ldr\"\n")).unwrap();
        assert_eq!(base.os.as_ref().unwrap().crc, None);
        let on = parse(&format!("{F}[os]\nos = \"a.ldr\"\ncrc = \"s06\"\n")).unwrap();
        assert_eq!(on.os.as_ref().unwrap().crc.as_deref(), Some("s06"));
        assert_ne!(config_hash(&base), config_hash(&on));
        // a file without the key hashes as before the key existed: this is the config hash in
        // the header of a snapshot written before then for a board with this `fine_quantum_ns` and no other
        // hashed key, so such a snapshot still restores, with the hardware-true keys off as they
        // were by default then (`[strict] hardware_true = false`, `reference_config_hash`), and
        // the idle close of the fine window off as it was then (`fine_idle_us = 0`; its
        // default, on, has its own hash)
        let before = parse(&format!(
            "{F}[os]\nos = \"a.ldr\"\nfine_quantum_ns = 50\nfine_idle_us = 0\n"
        ))
        .unwrap();
        assert_eq!(reference_config_hash(&before), 0xbd7a_6f99_76f3_59e1);
        let opt_out = parse(&format!(
            "{F}[os]\nos = \"a.ldr\"\nfine_quantum_ns = 50\nfine_idle_us = 0\n[strict]\nhardware_true = false\n"
        ))
        .unwrap();
        assert_eq!(config_hash(&opt_out), 0xbd7a_6f99_76f3_59e1);
        assert_ne!(config_hash(&before), 0xbd7a_6f99_76f3_59e1);
        // the built flash's default is the computed byte, hashed as the key is
        let built = parse("[os]\nos = \"a.ldr\"\n").unwrap();
        assert_eq!(config_hash(&built), config_hash(&on));
        for bad in ["\"S06\"", "\"koop\"", "\"\"", "6", "true"] {
            let e = parse(&format!("[os]\ncrc = {bad}\n")).unwrap_err();
            assert!(e.contains("crc"), "{bad}: {e}");
        }
        for other in [
            "crc_table = 0x8807ae72",
            "crc_whiten = 0xa5",
            "crc_whiten = 0",
        ] {
            let e = parse(&format!("[os]\ncrc = \"s06\"\n{other}\n")).unwrap_err();
            assert!(e.contains("neither"), "{other}: {e}");
        }
    }

    /// `[os] emmc_flush_ns`, `emmc_flush_fail`, `emmc_cache`: parsed, refused when
    /// malformed, each in the hash only when given (a file without them hashes as before the
    /// keys existed: the same pinned hash as the `[os] crc` test).
    #[test]
    fn the_emmc_keys_parse_and_enter_the_hash() {
        let parse = |s: &str| BoardFile::parse(s, Path::new("/"));
        let base = parse("[os]\nos = \"a.ldr\"\n").unwrap();
        let os = base.os.clone().unwrap();
        assert_eq!(
            (os.emmc_flush_ns, os.emmc_flush_fail.clone(), os.emmc_cache),
            (None, vec![], false)
        );
        let before =
            parse("[images]\nflash = \"f.bin\"\n[os]\nos = \"a.ldr\"\nfine_quantum_ns = 50\nfine_idle_us = 0\n")
                .unwrap();
        assert_eq!(reference_config_hash(&before), 0xbd7a_6f99_76f3_59e1);
        let one = parse("[os]\nos = \"a.ldr\"\nemmc_flush_fail = 2\n").unwrap();
        assert_eq!(one.os.as_ref().unwrap().emmc_flush_fail, [2]);
        let list = parse("[os]\nos = \"a.ldr\"\nemmc_flush_fail = \"5 2, 2\"\n").unwrap();
        assert_eq!(list.os.as_ref().unwrap().emmc_flush_fail, [2, 5]);
        let ns = parse("[os]\nos = \"a.ldr\"\nemmc_flush_ns = 6000000\n").unwrap();
        assert_eq!(ns.os.as_ref().unwrap().emmc_flush_ns, Some(6_000_000));
        let cache = parse("[os]\nos = \"a.ldr\"\nemmc_cache = true\n").unwrap();
        assert!(cache.os.as_ref().unwrap().emmc_cache);
        let off = parse("[os]\nos = \"a.ldr\"\nemmc_cache = false\n").unwrap();
        assert_eq!(config_hash(&off), config_hash(&base), "false: as no key");
        let hashes: Vec<u64> = [&base, &one, &list, &ns, &cache]
            .iter()
            .map(|f| config_hash(f))
            .collect();
        for i in 0..hashes.len() {
            for j in 0..i {
                assert_ne!(hashes[i], hashes[j], "{i} {j}");
            }
        }
        for bad in [
            "emmc_flush_fail = 0",
            "emmc_flush_fail = -1",
            "emmc_flush_fail = \"2 x\"",
            "emmc_flush_fail = true",
            "emmc_cache = 1",
            "emmc_cache = \"yes\"",
            "emmc_flush_ns = -5",
        ] {
            let e = parse(&format!("[os]\n{bad}\n")).unwrap_err();
            assert!(e.contains("emmc_"), "{bad}: {e}");
        }
    }

    /// `[os] read_faults`, `reset_values`, `id_registers`: on when absent or `true` (hashing as no key, the
    /// pinned hash of the `[os] crc` test), off with `false` (each its own hash), refused when
    /// not a bool.
    #[test]
    fn the_measured_keys_parse_and_enter_the_hash() {
        let parse = |s: &str| BoardFile::parse(s, Path::new("/"));
        let before =
            parse("[images]\nflash = \"f.bin\"\n[os]\nos = \"a.ldr\"\nfine_quantum_ns = 50\nfine_idle_us = 0\n")
                .unwrap();
        assert_eq!(reference_config_hash(&before), 0xbd7a_6f99_76f3_59e1);
        let base = parse("[os]\nos = \"a.ldr\"\n").unwrap();
        let os = base.os.as_ref().unwrap();
        assert!(
            !os.no_read_faults && !os.no_reset_values && !os.no_id_registers && !os.no_write_masks
        );
        let on = parse(
            "[os]\nos = \"a.ldr\"\nread_faults = true\nreset_values = true\nid_registers = true\n\
             write_masks = true\n",
        )
        .unwrap();
        assert_eq!(config_hash(&on), config_hash(&base), "true: as no key");
        let rf = parse("[os]\nos = \"a.ldr\"\nread_faults = false\n").unwrap();
        assert!(rf.os.as_ref().unwrap().no_read_faults);
        let rv = parse("[os]\nos = \"a.ldr\"\nreset_values = false\n").unwrap();
        assert!(rv.os.as_ref().unwrap().no_reset_values);
        let ir = parse("[os]\nos = \"a.ldr\"\nid_registers = false\n").unwrap();
        assert!(ir.os.as_ref().unwrap().no_id_registers);
        let wm = parse("[os]\nos = \"a.ldr\"\nwrite_masks = false\n").unwrap();
        assert!(wm.os.as_ref().unwrap().no_write_masks);
        let h = [
            config_hash(&base),
            config_hash(&rf),
            config_hash(&rv),
            config_hash(&ir),
            config_hash(&wm),
        ];
        for i in 0..h.len() {
            for j in i + 1..h.len() {
                assert_ne!(h[i], h[j], "{i} {j}");
            }
        }
        for bad in [
            "read_faults = 0",
            "reset_values = \"no\"",
            "id_registers = 1",
            "write_masks = \"yes\"",
        ] {
            let e = parse(&format!("[os]\n{bad}\n")).unwrap_err();
            assert!(e.contains("is `true` or `false`"), "{bad}: {e}");
        }
    }

    /// `[nordic]`: the keys, their defaults and errors, the hash rule and the restore
    /// rule. The peer's behaviour itself is `devices::nordic`'s tests.
    /// The hardware-true keys' default (2026-12-20): a snapshot taken with every one off, as a
    /// file without the table had them before, is refused by a board with the new default, the
    /// message naming the opt-out, and restores into a board with `hardware_true = false`, where
    /// it continues as the board it was taken on; one taken with the new default restores into
    /// a board that writes the keys out.
    #[test]
    fn a_snapshot_from_the_reference_compatible_default_names_the_opt_out() {
        use crate::os::Observers;
        use images::emmc::{EmmcImage, Geometry};
        let board = |text: &str| {
            let f = BoardFile::parse(text, Path::new("/")).unwrap();
            OsBoard::new(
                &f,
                Box::new(cpu_bf::interp::Interp::new()),
                Box::new(cpu_bf::interp::Interp::new()),
                crate::os_reset::tests::flash(&[0x00, 0x20]),
                EmmcImage::new(Geometry::opxy(1)),
                Observers::NONE,
            )
            .unwrap()
        };
        const BASE: &str = "[os]\nstall_ms = 100000\n";
        let reference = format!("{BASE}[strict]\nhardware_true = false\n");
        let mut old = board(&reference);
        old.run(200_000, u64::MAX, |_| false);
        let snap = old.snapshot_bytes();
        let e = board(BASE).restore(&mut snap.as_slice()).unwrap_err();
        let e = e.to_string();
        assert!(e.contains("another board configuration"), "{e}");
        assert!(e.contains("hardware_true = false"), "{e}");
        let mut again = board(&reference);
        again.restore(&mut snap.as_slice()).unwrap();
        assert_eq!(again.state_bytes(), old.state_bytes());
        old.run(400_000, u64::MAX, |_| false);
        again.run(400_000, u64::MAX, |_| false);
        assert_eq!(again.state_bytes(), old.state_bytes());
        // the new default, written out or not
        let mut new = board(BASE);
        new.run(200_000, u64::MAX, |_| false);
        let snap = new.snapshot_bytes();
        board(&format!("{BASE}[strict]\nhardware_true = true\n"))
            .restore(&mut snap.as_slice())
            .unwrap();
        let e = board(&reference).restore(&mut snap.as_slice()).unwrap_err();
        let e = e.to_string();
        assert!(e.contains("another board configuration"), "{e}");
        assert!(!e.contains("hardware_true = false"), "{e}");
        // the default from 2026-12-20 to 2026-12-24: every other hardware-true key on
        let low = format!("{BASE}[strict]\nirq_idle_high = false\n");
        let mut old = board(&low);
        old.run(200_000, u64::MAX, |_| false);
        let snap = old.snapshot_bytes();
        let e = board(BASE).restore(&mut snap.as_slice()).unwrap_err();
        let e = e.to_string();
        assert!(e.contains("another board configuration"), "{e}");
        assert!(e.contains("`[strict] irq_idle_high = false`"), "{e}");
        assert!(!e.contains("hardware_true"), "{e}");
        let mut again = board(&low);
        again.restore(&mut snap.as_slice()).unwrap();
        assert_eq!(again.state_bytes(), old.state_bytes());
        // one with the key on from before the class-D amplifier drove its interrupt line
        let mut new = board(BASE);
        new.run(200_000, u64::MAX, |_| false);
        let mut snap = new.snapshot_bytes();
        let f = BoardFile::parse(BASE, Path::new("/")).unwrap();
        snap[12..20].copy_from_slice(&config_hash_before_class_d(&f).to_le_bytes());
        let e = board(BASE).restore(&mut snap.as_slice()).unwrap_err();
        let e = e.to_string();
        assert!(e.contains("another board configuration"), "{e}");
        assert!(e.contains("take it again"), "{e}");
    }

    mod nordic {
        use super::*;
        use crate::os::Observers;
        use devices::nordic::{Behaviour, DfuConfig};
        use images::emmc::Geometry;

        fn parse(extra: &str) -> Result<BoardFile, String> {
            BoardFile::parse(&format!("[os]\nstall_ms = 100000\n{extra}"), Path::new("/"))
        }

        fn board(f: &BoardFile) -> OsBoard {
            OsBoard::new(
                f,
                Box::new(cpu_bf::interp::Interp::new()),
                Box::new(cpu_bf::interp::Interp::new()),
                crate::os_reset::tests::flash(&[0x00, 0x20]),
                EmmcImage::new(Geometry::opxy(1)),
                Observers::NONE,
            )
            .unwrap()
        }

        #[test]
        fn the_keys_parse_with_their_defaults() {
            assert_eq!(parse("").unwrap().nordic, None);
            let n = parse("[nordic]\nbehaviour = \"answer\"\n")
                .unwrap()
                .nordic
                .unwrap();
            assert_eq!(
                n,
                DfuConfig {
                    behaviour: Behaviour::Answer,
                    ..DfuConfig::default()
                }
            );
            assert_eq!((n.enter_ns, n.exit_ns), (400_000_000, 300_000_000));
            let n = parse(
                "[nordic]\nbehaviour = \"fail-transfer 4\"\nsw_version = \"1.0.7\"\n\
                 bl_version = \"2.0.1+3\"\nboot_slot = 1\nenter_ms = 1500\nexit_ms = 20\n\
                 reply_ms = 95\n",
            )
            .unwrap()
            .nordic
            .unwrap();
            assert_eq!(n.behaviour, Behaviour::FailTransfer(4));
            assert_eq!(
                (&n.sw_version[..], &n.bl_version[..], &n.boot_slot[..]),
                ("1.0.7", "2.0.1+3", "1")
            );
            assert_eq!(
                (n.enter_ns, n.exit_ns, n.reply_ns),
                (1_500_000_000, 20_000_000, 95_000_000)
            );
            // a slot that is not one, for a scenario that needs it
            let n = parse("[nordic]\nbehaviour = \"answer\"\nboot_slot = \"x\"\n").unwrap();
            assert_eq!(n.nordic.unwrap().boot_slot, "x");
            for (bad, says) in [
                (
                    "[nordic]\nbehaviour = \"loud\"\n",
                    "unknown Nordic behaviour",
                ),
                (
                    "[nordic]\nbehaviour = \"fail-transfer 0\"\n",
                    "fail-transfer",
                ),
                ("[nordic]\nsw_version = \"1;2\"\n", "without `;`"),
                ("[nordic]\nenter_ms = -1\n", "negative"),
                ("[nordic]\nmode = \"dfu\"\n", "[nordic] has no key `mode`"),
            ] {
                let e = parse(bad).unwrap_err();
                assert!(e.contains(says), "{bad}: {e}");
            }
            let e =
                BoardFile::parse("[nordic]\nbehaviour = \"answer\"\n", Path::new("/")).unwrap_err();
            assert!(e.contains("needs [os]"), "{e}");
        }

        /// No table and `silent` hash as before the table existed; any other behaviour, or another value
        /// under one, is another configuration, and a snapshot restores only into its own.
        #[test]
        fn the_hash_and_the_restore_rule() {
            let none = parse("").unwrap();
            let silent =
                parse("[nordic]\nbehaviour = \"silent\"\nsw_version = \"9.9.9\"\n").unwrap();
            let answer = parse("[nordic]\nbehaviour = \"answer\"\n").unwrap();
            let answer2 =
                parse("[nordic]\nbehaviour = \"answer\"\nsw_version = \"1.0.0\"\n").unwrap();
            let busy = parse("[nordic]\nbehaviour = \"busy\"\n").unwrap();
            assert_eq!(config_hash(&none), config_hash(&silent));
            for f in [&answer2, &busy, &none] {
                assert_ne!(config_hash(&answer), config_hash(f));
            }

            let mut src = board(&answer);
            src.run(200_000, u64::MAX, |_| false);
            let snap = src.snapshot_bytes();
            for other in [&none, &busy, &answer2] {
                let e = board(other).restore(&mut snap.as_slice()).unwrap_err();
                assert!(e.to_string().contains("another board configuration"), "{e}");
            }
            let mut dst = board(&answer);
            dst.restore(&mut snap.as_slice()).unwrap();
            assert_eq!(dst.state_bytes(), src.state_bytes());
            assert!(src.report().contains(
                "nordic: answer (sw_version 0.0.0, bl_version 0.0.0, boot_slot 0, enter 400 ms, \
                 exit 300 ms, reply 0 ms)\n"
            ));
            assert!(!board(&none).report().contains("nordic"));
            // a board without the table restores a snapshot taken without it (the bytes from before the table existed)
            let mut a = board(&none);
            a.run(200_000, u64::MAX, |_| false);
            let snap = a.snapshot_bytes();
            let mut b = board(&silent);
            b.restore(&mut snap.as_slice()).unwrap();
            assert_eq!(b.state_bytes(), a.state_bytes());
        }
    }

    /// `[psoc]`: the keys, their defaults and errors, the application file, the hash
    /// rule, the restore rule and the report line. The bootloader itself is
    /// `devices::psoc`'s tests.
    mod psoc {
        use super::*;
        use crate::os::Observers;
        use devices::psoc_boot::{BeforeEnter, Behaviour, BootConfig, Check, Cyacd};
        use images::emmc::Geometry;

        fn parse(extra: &str) -> Result<BoardFile, String> {
            BoardFile::parse(&format!("[os]\nstall_ms = 100000\n{extra}"), Path::new("/"))
        }

        fn board(f: &BoardFile) -> OsBoard {
            OsBoard::new(
                f,
                Box::new(cpu_bf::interp::Interp::new()),
                Box::new(cpu_bf::interp::Interp::new()),
                crate::os_reset::tests::flash(&[0x00, 0x20]),
                EmmcImage::new(Geometry::opxy(1)),
                Observers::NONE,
            )
            .unwrap()
        }

        /// A made-up application in a temporary directory: (directory, file name).
        fn app_file(tag: &str, rows: &[(u8, u16, &[u8])]) -> (std::path::PathBuf, String) {
            let mut c = Cyacd {
                silicon_id: 0x1234_5678,
                silicon_rev: 1,
                ..Cyacd::default()
            };
            for &(a, r, d) in rows {
                c.rows.insert((a, r), d.to_vec());
            }
            let dir = std::env::temp_dir().join(format!("board-psoc-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let name = format!("{tag}{}.cyacd", rows.len());
            std::fs::write(dir.join(&name), c.to_text()).unwrap();
            (dir, name)
        }

        #[test]
        fn the_keys_parse_with_their_defaults() {
            assert_eq!(parse("").unwrap().psoc, None);
            let p = parse("[psoc]\nbehaviour = \"answer\"\n")
                .unwrap()
                .psoc
                .unwrap();
            assert_eq!(
                p,
                BootConfig {
                    behaviour: Behaviour::Answer,
                    ..BootConfig::default()
                }
            );
            assert_eq!((p.enter_ns, p.return_ns), (200_000_000, 300_000_000));
            assert_eq!(
                (p.key, p.bl_version, p.check),
                ([0; 6], 0x01_0000, Check::Sum)
            );
            let p = parse(
                "[psoc]\nbehaviour = \"fail-verify 3\"\nkey = \"0x01,0x02,0x03,0x04,0x05,0x06\"\n\
                 silicon_id = 0x11223344\nsilicon_rev = 0x55\nbl_version = 0x01001e\n\
                 arrays = \"0:0x10-0xff, 1:0-255\"\ncheck = \"crc\"\nenter_ms = 150\n\
                 return_ms = 500\napp_valid = false\nversion = \"9.8.7\"\n\
                 before_enter = \"none\"\n",
            )
            .unwrap()
            .psoc
            .unwrap();
            assert_eq!(p.behaviour, Behaviour::FailVerify(3));
            assert_eq!(p.key, [1, 2, 3, 4, 5, 6]);
            assert_eq!(
                (p.silicon_id, p.silicon_rev, p.bl_version),
                (0x1122_3344, 0x55, 0x01001e)
            );
            assert_eq!(p.arrays_text(), "0x00:0x0010-0x00ff, 0x01:0x0000-0x00ff");
            assert_eq!(
                (p.check, p.enter_ns, p.return_ns),
                (Check::Crc, 150_000_000, 500_000_000)
            );
            assert_eq!(
                (p.app_valid, p.version.as_deref()),
                (Some(false), Some("9.8.7"))
            );
            assert_eq!(p.before_enter, BeforeEnter::None);
            let (dir, name) = app_file("keys", &[(0, 0x10, &[1, 2, 3])]);
            let f = BoardFile::parse(
                &format!("[os]\nstall_ms = 1\n[psoc]\nbehaviour = \"answer\"\napplication = \"{name}\"\n"),
                &dir,
            )
            .unwrap();
            let a = f.psoc.unwrap().application.unwrap();
            assert_eq!((a.silicon_id, a.rows.len()), (0x1234_5678, 1));
            for (bad, says) in [
                ("[psoc]\nbehaviour = \"loud\"\n", "unknown PSoC behaviour"),
                ("[psoc]\nbehaviour = \"enter-late 0\"\n", "enter-late"),
                ("[psoc]\nkey = \"0102030405\"\n", "6 bytes in hex"),
                ("[psoc]\nkey = 5\n", "a string"),
                ("[psoc]\nsilicon_rev = 0x100\n", "outside"),
                ("[psoc]\nbl_version = 0x1000000\n", "outside"),
                ("[psoc]\narrays = \"0:5\"\n", "ARRAY:FIRST-LAST"),
                ("[psoc]\ncheck = \"crc32\"\n", "`sum` or `crc`"),
                ("[psoc]\nreturn_ms = -1\n", "outside"),
                (
                    "[psoc]\napplication = \"/nonexistent.cyacd\"\n",
                    "application",
                ),
                ("[psoc]\napp_valid = \"yes\"\n", "true or false"),
                ("[psoc]\nversion = \"1;2\"\n", "without `;`"),
                ("[psoc]\nbefore_enter = \"maybe\"\n", "before_enter"),
                ("[psoc]\nmode = \"dfu\"\n", "[psoc] has no key `mode`"),
            ] {
                let e = parse(bad).unwrap_err();
                assert!(e.contains(says), "{bad}: {e}");
            }
            let e =
                BoardFile::parse("[psoc]\nbehaviour = \"answer\"\n", Path::new("/")).unwrap_err();
            assert!(e.contains("needs [os]"), "{e}");
        }

        /// No table and `none` hash as before the table existed; any other behaviour or value under one, and
        /// another application, is another configuration; a snapshot restores only into its
        /// own; the report names the table.
        #[test]
        fn the_hash_and_the_restore_rule() {
            let none = parse("").unwrap();
            let none2 = parse("[psoc]\nbehaviour = \"none\"\nkey = \"010203040506\"\n").unwrap();
            let answer = parse("[psoc]\nbehaviour = \"answer\"\n").unwrap();
            let answer_key =
                parse("[psoc]\nbehaviour = \"answer\"\nkey = \"010203040506\"\n").unwrap();
            let no_greet = parse("[psoc]\nbehaviour = \"no-greet\"\n").unwrap();
            let (dir, n1) = app_file("hash", &[(0, 0x10, &[1, 2, 3])]);
            let (_, n2) = app_file("hash", &[(0, 0x10, &[1, 2, 3]), (0, 0x11, &[4])]);
            let with = |n: &str| {
                BoardFile::parse(
                    &format!("[os]\nstall_ms = 100000\n[psoc]\nbehaviour = \"answer\"\napplication = \"{n}\"\n"),
                    &dir,
                )
                .unwrap()
            };
            let (app1, app2) = (with(&n1), with(&n2));
            assert_eq!(config_hash(&none), config_hash(&none2));
            let all = [&none, &answer, &answer_key, &no_greet, &app1, &app2];
            for (i, a) in all.iter().enumerate() {
                for b in &all[i + 1..] {
                    assert_ne!(config_hash(a), config_hash(b));
                }
            }
            let mut src = board(&answer);
            src.run(200_000, u64::MAX, |_| false);
            let snap = src.snapshot_bytes();
            for other in [&none, &no_greet, &answer_key] {
                let e = board(other).restore(&mut snap.as_slice()).unwrap_err();
                assert!(e.to_string().contains("another board configuration"), "{e}");
            }
            let mut dst = board(&answer);
            dst.restore(&mut snap.as_slice()).unwrap();
            assert_eq!(dst.state_bytes(), src.state_bytes());
            assert!(
                src.report().contains(
                    "psoc: answer (check sum, arrays [], enter 200 ms, return 300 ms, application \
                 none, app_valid from the application, version none, before_enter error)\n"
                ),
                "{}",
                src.report()
            );
            assert!(board(&app1).report().contains("application 1 rows"));
            assert!(!board(&none).report().contains("psoc:"));
            // a board without the table restores a snapshot taken without it (the bytes from before the table existed)
            let mut a = board(&none);
            a.run(200_000, u64::MAX, |_| false);
            let snap = a.snapshot_bytes();
            let mut b = board(&none2);
            b.restore(&mut snap.as_slice()).unwrap();
            assert_eq!(b.state_bytes(), a.state_bytes());
        }
    }
}
