//! A GDB session on the OS board does not change the
//! schedule. The board is built twice from the same file and run to `T0`; run A then runs to `T`
//! with no stub, run B serves a scripted RSP session (breakpoints in L1, L2 and DDR code hit by
//! continues, memory and register reads at every stop, a step over a `CALL` into the ROM, steps,
//! `D`) and then runs to `T`. The audio tap and the board's state bytes must be identical.
//!
//! Needs `$OPXY_IMAGES` (the images directory); reports SKIPPED without it. The breakpoint
//! addresses are function entries, given as `l1=<hex> l2=<hex> ddr=<hex> rom=<hex>` in
//! `$GDB_OS_BP` or `$OPXY_IMAGES/fixtures/gdb_bp.txt`; they are never committed (nothing from
//! the TE images enters the repository).

use board::os::{board_from_file, End, OsBoard};
use board::os_snap::{audio_hash, FNV0};
use board::BoardFile;
use bus::{CoreId, Machine};
use cpu_bf::translate::Translator;
use gdb::packet::{frame, from_hex, Decoder, Event, INTERRUPT};
use gdb::{pipe, MachineTarget, MemClient, MemTransport, Session, Stub, Transport};
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

const ROM: std::ops::Range<u32> = 0x0400_0000..0x0408_0000;
/// The machine-level quantum and solo limit of both runs after `T0` (the board's coarse quantum).
const QUANTUM_NS: u64 = 10_000;
/// Consecutive empty polls of a running stub before the watchdog sends the interrupt byte: a
/// continue that never reaches a breakpoint ends as a `T02` stop instead of hanging.
const WATCHDOG: u32 = 20_000;

fn inputs() -> Option<(PathBuf, PathBuf, BTreeMap<String, u32>)> {
    let images = PathBuf::from(std::env::var_os("OPXY_IMAGES")?);
    let tools = images.parent()?.join("tools");
    let ok = images.join("opxy_flash.bin").is_file()
        && images.join("blackfin/bin/os.ldr").is_file()
        && tools.join("bootloader/functions.tsv").is_file()
        && tools.join("names/functions.tsv").is_file();
    if !ok {
        return None;
    }
    let text = std::env::var("GDB_OS_BP")
        .ok()
        .or_else(|| std::fs::read_to_string(images.join("fixtures/gdb_bp.txt")).ok())?;
    let bps: BTreeMap<String, u32> = text
        .split_whitespace()
        .filter_map(|kv| {
            let (k, v) = kv.split_once('=')?;
            Some((
                k.to_string(),
                u32::from_str_radix(v.trim_start_matches("0x"), 16).ok()?,
            ))
        })
        .collect();
    ["l1", "l2", "ddr", "rom"]
        .iter()
        .all(|k| bps.contains_key(*k))
        .then_some((images, tools, bps))
}

fn board(images: &Path, tools: &Path) -> OsBoard {
    let text = format!(
        "[images]\nflash = {:?}\n[names]\nfunctions = {:?}\n[cpu]\ntier = \"translator\"\n\
         [os]\nos = {:?}\nfunctions = {:?}\n",
        images.join("opxy_flash.bin"),
        tools.join("bootloader/functions.tsv"),
        images.join("blackfin/bin/os.ldr"),
        tools.join("names/functions.tsv"),
    );
    let file = BoardFile::parse(&text, images).expect("board file");
    board_from_file(
        &file,
        Box::new(Translator::new()),
        Box::new(Translator::new()),
        board::os::Observers::REPORT,
    )
    .expect("board")
}

fn ns(var: &str, default_ms: u64) -> u64 {
    std::env::var(var)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default_ms)
        * 1_000_000
}

/// The memory transport with a watchdog on `try_read` (the stub's poll while running).
struct Watchdog {
    io: MemTransport,
    empty: u32,
}

impl Transport for Watchdog {
    fn read(&mut self) -> io::Result<Option<u8>> {
        self.empty = 0;
        self.io.read()
    }
    fn try_read(&mut self) -> io::Result<Option<u8>> {
        match self.io.try_read()? {
            Some(b) => {
                self.empty = 0;
                Ok(Some(b))
            }
            None => {
                self.empty += 1;
                if self.empty >= WATCHDOG {
                    self.empty = 0;
                    Ok(Some(INTERRUPT))
                } else {
                    Ok(None)
                }
            }
        }
    }
    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        self.io.write(data)
    }
}

/// A scripted client (acknowledged mode), as in `crates/gdb/tests/common`.
struct Client {
    stub: Stub,
    io: Watchdog,
    peer: MemClient,
}

impl Client {
    fn req(&mut self, t: &mut MachineTarget, payload: &str) -> String {
        self.peer.send(&frame(payload.as_bytes()));
        let s = self.stub.serve(t, &mut self.io).expect("serve");
        let end = if payload == "D" {
            Session::Detached
        } else {
            Session::InputEnd
        };
        assert_eq!(s, end, "{payload}");
        let mut d = Decoder::new();
        let events: Vec<Event> = self.peer.take().iter().filter_map(|&b| d.feed(b)).collect();
        let mut it = events.into_iter();
        assert_eq!(it.next(), Some(Event::Ack), "stub acknowledges {payload}");
        let r = match it.next() {
            Some(Event::Packet(p)) => String::from_utf8(p).expect("utf-8 reply"),
            other => panic!("{payload}: expected a reply packet, got {other:?}"),
        };
        assert_eq!(it.next(), None, "{payload}: one reply only");
        self.peer.send(b"+");
        r
    }

    /// A register of the selected thread, by GDB number.
    fn reg(&mut self, t: &mut MachineTarget, n: usize) -> u32 {
        let h = self.req(t, &format!("p{n:x}"));
        let b = from_hex(h.as_bytes()).expect("hex");
        u32::from_le_bytes(b[..4].try_into().unwrap())
    }

    /// A stop reply's thread (0-based); the reply must be a `T05` stop.
    fn stopped(&self, what: &str, r: &str) -> usize {
        assert!(r.starts_with("T05"), "{what}: a breakpoint stop, got {r}");
        let th = r.split("thread:").nth(1).and_then(|s| s.split(';').next());
        usize::from_str_radix(th.expect("thread"), 16).expect("thread id") - 1
    }

    /// The reads at every stop: all registers, the ROM window, its entries and L1.
    fn look(&mut self, t: &mut MachineTarget, rom: u32) {
        let g = self.req(t, "g");
        assert_eq!(
            g.len(),
            2 * gdb::regs::all(t.machine.cpu(CoreId(0)).regs()).len()
        );
        for (addr, len) in [(ROM.start, 0x40), (rom & !0x3f, 0x40), (0x11a0_0000, 0x40)] {
            let m = self.req(t, &format!("m{addr:x},{len:x}"));
            assert_eq!(m.len(), 2 * len as usize, "m{addr:x}: {m}");
        }
    }
}

fn compiled(m: &Machine, core: usize) -> u64 {
    let cpu = m.cpu(CoreId(core as u8));
    let any = cpu
        .as_any()
        .downcast_ref::<rom::RomCore>()
        .map_or(cpu.as_any(), |r| r.inner().as_any());
    any.downcast_ref::<Translator>()
        .expect("translator core")
        .stats
        .blocks_compiled
}

const PC: usize = 54;
const RETS: usize = 42;

#[test]
fn a_gdb_session_on_the_os_board_does_not_change_the_schedule() {
    let Some((images, tools, bp)) = inputs() else {
        eprintln!(
            "SKIPPED: needs $OPXY_IMAGES and breakpoints ($GDB_OS_BP or fixtures/gdb_bp.txt)"
        );
        return;
    };
    let (t0, t) = (ns("GDB_OS_T0_MS", 100), ns("GDB_OS_T_MS", 200));
    let start = |b: &mut OsBoard| {
        assert_eq!(b.run(t0, u64::MAX, |_| false), End::Limit);
        let m = b.machine();
        m.set_quantum_ns(QUANTUM_NS);
        m.set_solo_ns(QUANTUM_NS);
        audio_hash(FNV0, &b.io().take_audio().words)
    };

    // Run A: no stub.
    let mut a = board(&images, &tools);
    let mut audio_a = start(&mut a);
    a.machine().run_until(t);
    audio_a = audio_hash(audio_a, &a.io().take_audio().words);

    // Run B: the session, then the same run.
    let mut b = board(&images, &tools);
    let mut audio_b = start(&mut b);
    let mut target = MachineTarget::new(std::mem::replace(b.machine(), Machine::new(1)));
    let (io, peer) = pipe();
    let mut c = Client {
        stub: Stub::new(),
        io: Watchdog { io, empty: 0 },
        peer,
    };
    let tm = &mut target;
    let (l1, l2, ddr, rom) = (bp["l1"], bp["l2"], bp["ddr"], bp["rom"]);
    for a in [l1, l2, ddr] {
        assert_eq!(c.req(tm, &format!("Z0,{a:x},2")), "OK");
    }
    let mut hit = BTreeMap::new();
    let mut stops = 0;
    while hit.len() < 3 {
        stops += 1;
        assert!(stops < 1000, "the breakpoints hit: {hit:x?}");
        let before = [0, 1].map(|k| compiled(&tm.machine, k));
        let r = c.req(tm, "vCont;c");
        let th = c.stopped("continue", &r);
        let pc = c.reg(tm, PC);
        assert!(
            [l1, l2, ddr].contains(&pc),
            "stopped at a breakpoint: {pc:x}"
        );
        assert!(tm.machine.now_ns() < t, "the session stays before T");
        *hit.entry(pc).or_insert(0) += 1;
        if pc == ddr {
            let after = compiled(&tm.machine, th);
            assert!(
                after > 0,
                "the DDR breakpoint hit with translated code ({before:?})"
            );
        }
        c.look(tm, rom);
    }
    for a in [l1, l2, ddr] {
        assert_eq!(c.req(tm, &format!("z0,{a:x},2")), "OK");
    }

    // A breakpoint on a ROM entry stops there once; the step returns to the caller.
    assert_eq!(c.req(tm, &format!("Z0,{rom:x},2")), "OK");
    let r = c.req(tm, "vCont;c");
    let th = c.stopped("continue to the ROM entry", &r);
    assert_eq!(c.reg(tm, PC), rom, "stopped at the ROM entry");
    c.look(tm, rom);
    let rets = c.reg(tm, RETS);
    let r = c.req(tm, &format!("vCont;s:{:x}", th + 1));
    assert_eq!(c.stopped("step from the ROM entry", &r), th);
    assert_eq!(c.reg(tm, PC), rets, "the step returns to the caller");
    assert_eq!(c.req(tm, &format!("z0,{rom:x},2")), "OK");

    // A step at the `CALL` into the ROM ends at the instruction after the call, never inside
    // the window. The call is `CALL.A`/`CALL.XL imm32` (64 bits, first parcel 0xDE00/0xDE01,
    // PRM p. 8-310, Figure 8-95), `CALL pcrel24` (32 bits, 0xE3xx high half) or `CALL (Preg)`
    // / `CALL (PC + Preg)` (16 bits, 0x006p / 0x007p) (PRM "Program Flow Control", CALL).
    let w = from_hex(c.req(tm, &format!("m{:x},8", rets - 8)).as_bytes()).expect("hex");
    let call = if w[1] == 0xde && w[0] <= 1 {
        rets - 8
    } else if w[5] == 0xe3 {
        rets - 4
    } else {
        assert!(
            w[7] == 0 && matches!(w[6], 0x60..=0x67 | 0x70..=0x77),
            "a CALL precedes {rets:x}: {w:02x?}"
        );
        rets - 2
    };
    assert_eq!(c.req(tm, &format!("Z0,{call:x},2")), "OK");
    let r = c.req(tm, "vCont;c");
    let th = c.stopped("continue to the CALL", &r);
    assert_eq!(c.reg(tm, PC), call);
    assert_eq!(c.req(tm, &format!("z0,{call:x},2")), "OK");
    let mut th = th;
    for k in 0..10 {
        let before = c.reg(tm, PC);
        let r = c.req(tm, &format!("vCont;s:{:x}", th + 1));
        th = c.stopped("step", &r);
        let pc = c.reg(tm, PC);
        assert!(
            !ROM.contains(&pc),
            "step {k} from {before:x} ended in the ROM at {pc:x}"
        );
        if k == 0 {
            assert_eq!(pc, rets, "the step over the CALL ends after it");
        }
        c.look(tm, rom);
    }
    assert_eq!(c.req(tm, "D"), "OK");
    assert!(tm.machine.now_ns() < t, "the session stays before T");
    eprintln!("hits {hit:x?}, now {} ns", tm.machine.now_ns());

    *b.machine() = target.machine;
    b.machine().run_until(t);
    audio_b = audio_hash(audio_b, &b.io().take_audio().words);
    assert_eq!(audio_a, audio_b, "audio");
    assert!(a.state_bytes() == b.state_bytes(), "state at T");
}
