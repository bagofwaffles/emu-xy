//! The debugger's machine side (`frontend::debug`, `docs/frontend.md` "The debugger") on a
//! synthetic machine, nothing from any firmware: the master (a `cpu-bf` core at 20 MHz) runs
//! an idle loop `LINK 0; IDLE; UNLINK; JUMP` woken by a device's IVG11 every 25 µs, whose
//! handler spins a while; a never-called `RTS` sits a few hundred bytes below the loop. The
//! slave is a scripted core that never idles.
//!
//! - Breakpoints set but never hit (on the never-called `RTS`), and the debugger's view read
//!   after every slice, leave the run exactly as a plain one: the same machine snapshot, the
//!   same scheduling counters (both the interpreter and the translator).
//! - A breakpoint stops the core before the instruction (the quantum suspended), a step from
//!   it executes that one instruction, a resume leaves it and stops at the next time round, a
//!   step of the slave holds the master where it is; deleting the breakpoint lets the run go on.
//! - Watchpoints set but never touched leave the run as a plain one too (the translator
//!   then runs in its interpreter, with the same result); one on the stack slot the loop's
//!   `LINK` writes stops the core after the `LINK` with the old and new values, one reading the
//!   slot `UNLINK` loads stops after the `UNLINK`.

mod synth;

use bus::{CoreId, Device, DeviceCtx, Machine, MemoryMap, MmrRead, MmrWrite, Progress, Range};
use bus::{CoreState, SystemBus};
use cpu_api::null::{NullCpu, Op};
use cpu_api::{Cpu, Ivg, Width};
use frontend::debug::{
    fill_view, set_watches, take_watch_stop, Breakpoints, DebugView, MemAt, Stop, ViewRequest,
    WatchPoint,
};
use frontend::metrics::Names;
use frontend::sampling::{Runs, Sampler};
use std::io::{Read, Write};
use synth::{guest_machine_with, snapshot, Synth, COUNTER, TEXT};

const CODE: u32 = 0x11a0_0000;
const STACK: u32 = 0x1180_7ff0;
const TICKER: u32 = 0x2004_3000;
const HZ: u64 = 20_000_000;
const SLICE_NS: u64 = 1_000_000;
const QUANTUM_NS: u64 = 10_000;
const BELOW: u32 = CODE + 0x100;
const IDLE_LOOP: u32 = CODE + 0x300;
/// The `IDLE` in the loop (after the 4-byte `LINK`).
const AT_IDLE: u32 = IDLE_LOOP + 4;

/// The master's program, (offset from `CODE`, 16-bit words), assembled with the Blackfin+ GNU
/// assembler from the source in the comments (our own code; as `tests/where_idle.rs`).
fn program() -> [(u32, Vec<u16>); 4] {
    [
        (
            0x000,
            vec![
                0xe108, 0x2000, // P0.L = 0x2000;
                0xe148, 0x1fc0, // P0.H = 0x1fc0;      the EVT base
                0xe109, 0x0400, // P1.L = isr;
                0xe149, 0x11a0, // P1.H = isr;
                0xbec1, //         [P0 + 0x2c] = P1;   EVT11
                0xe180, 0x0800, // R0 = 0x800 (Z);
                0xe600, 0x0041, // [P0 + 0x104] = R0;  IMASK: IVG11
                0xe109, 0x0300, // P1.L = idle_loop;
                0xe149, 0x11a0, // P1.H = idle_loop;
                0x3e59, //         RETI = P1;
                0x0011, //         RTI;                leave the reset event
            ],
        ),
        (0x100, vec![0x0010]), // below: RTS;     never called
        (
            0x300,
            vec![
                0xe800, 0x0000, // idle_loop: LINK 0;
                0x0020, //         IDLE;
                0xe801, 0x0000, // UNLINK;
                0x2ffb, //         JUMP.S idle_loop;
            ],
        ),
        (
            0x400,
            vec![
                0xe10a, 0x3000, // isr: P2.L = 0x3000;
                0xe14a, 0x2004, // P2.H = 0x2004;      the ticker
                0x6009, //         R1 = 1;
                0x9311, //         [P2] = R1;          acknowledge
                0xe181, 100,    //    R1 = 100 (Z);
                0x67f9, //         spin: R1 += -1;
                0x0c01, //         CC = R1 == 0;
                0x17fe, //         IF !CC JUMP spin (BP);
                0x0011, //         RTI;
            ],
        ),
    ]
}

/// Raises IVG11 every 25 µs; a write to its register lowers it.
struct Ticker;

impl Device for Ticker {
    fn name(&self) -> &str {
        "ticker"
    }
    fn claims(&self) -> Vec<Range> {
        vec![Range::new(TICKER, 0x100)]
    }
    fn reset(&mut self, ctx: &mut DeviceCtx<'_>) {
        ctx.schedule(25_000, 1);
    }
    fn read(&mut self, _ctx: &mut DeviceCtx<'_>, _addr: u32, _width: Width) -> MmrRead {
        MmrRead::Backing
    }
    fn write(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, _w: Width, _v: u64) -> MmrWrite {
        if addr == TICKER {
            ctx.set_irq(Ivg::SEC, false);
            return MmrWrite::Handled;
        }
        MmrWrite::Backing
    }
    fn event(&mut self, ctx: &mut DeviceCtx<'_>, _token: u64) {
        ctx.set_irq(Ivg::SEC, true);
        ctx.schedule(25_000, 1);
    }
    fn snapshot(&self, _w: &mut dyn Write) -> std::io::Result<()> {
        Ok(())
    }
    fn restore(&mut self, _r: &mut dyn Read) -> std::io::Result<()> {
        Ok(())
    }
}

fn machine(translator: bool) -> Machine {
    let mut bus = SystemBus::new(CoreId(0), MemoryMap::bf703_with_ddr(0x1000));
    for (off, words) in program() {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        bus.load(CODE + off, &bytes).expect("load");
    }
    bus.add_device(Box::new(Ticker)).expect("device");
    let mut cpu: Box<dyn Cpu> = if translator {
        Box::new(cpu_bf::translate::Translator::new())
    } else {
        Box::new(cpu_bf::interp::Interp::new())
    };
    cpu.reset(CODE);
    let r = cpu.regs_mut();
    (r.sp, r.usp, r.fp) = (STACK, STACK, STACK);
    let slave = NullCpu::new(vec![Op::Delay(100), Op::Jump(0)]);
    let mut m = Machine::new(QUANTUM_NS);
    m.add_core(cpu, bus, HZ);
    let sbus = SystemBus::new(CoreId(1), MemoryMap::bf703_with_ddr(0x1000));
    m.add_core(Box::new(slave), sbus, HZ);
    m.reset_devices();
    m
}

struct Run<'a>(&'a mut Machine);

impl Runs for Run<'_> {
    fn run_to(&mut self, until_ns: u64) -> bool {
        !matches!(
            self.0.run_until(until_ns),
            Progress::Stuck | Progress::Breakpoint { .. }
        )
    }
    fn machine(&mut self) -> &Machine {
        self.0
    }
}

const CORES: [(CoreId, &str); 2] = [(CoreId(0), "master"), (CoreId(1), "slave")];

fn request() -> ViewRequest {
    ViewRequest {
        mem_core: 0,
        mem: MemAt::Reg(14),
        mem_len: 96,
    }
}

/// Breakpoints armed and never hit, the view read every slice: the same run.
fn unused_breakpoints_change_nothing(translator: bool) {
    let names = Names::new([(BELOW, "below".to_string())]);
    let mut plain = machine(translator);
    let mut watched = machine(translator);
    let mut bps = Breakpoints::new(2);
    bps.set(&mut watched, 0, &[BELOW, BELOW + 2])
        .expect("armed");
    // watchpoints on stack the program never reaches, and on code (fetches are not watched)
    let wp = |addr, len| WatchPoint {
        core: 0,
        addr,
        len,
        load: true,
        store: true,
    };
    set_watches(&mut watched, 0, &[wp(STACK - 0x200, 16), wp(BELOW, 2)]).expect("watching");
    assert!(
        set_watches(&mut watched, 1, &[wp(0x100, 4)]).is_err(),
        "the scripted slave takes none"
    );
    // the slave is a scripted core without traps: refused, nothing armed
    assert!(bps.set(&mut watched, 1, &[0x100]).is_err());
    let mut sp = Sampler::new(&[CoreId(0)], 1000, 2 * QUANTUM_NS);
    let mut sw = Sampler::new(&[CoreId(0)], 1000, 2 * QUANTUM_NS);
    let mut view = DebugView::default();
    for _ in 0..100 {
        assert!(sp.slice(&mut Run(&mut plain), SLICE_NS, &names));
        assert!(
            sw.slice(&mut Run(&mut watched), SLICE_NS, &names),
            "no stop"
        );
        fill_view(&watched, &CORES, &request(), &mut view);
        assert_eq!(bps.hit_at(&watched, 0), None);
        assert_eq!(take_watch_stop(&mut watched), None);
    }
    assert_eq!(view.cores.len(), 2);
    assert!(!view.cores[0].code.is_empty(), "code read around the pc");
    let mem = view.mem.as_ref().expect("memory");
    assert_eq!(mem.addr, view.cores[0].regs.sp, "following sp");
    // the stack is 16 bytes below the end of its RAM: the view stops there
    assert_eq!(mem.bytes.as_ref().map(Vec::len), Some(16));
    assert_eq!(plain.stats(), watched.stats(), "scheduling counters");
    assert!(
        snapshot(&plain) == snapshot(&watched),
        "the machines differ after 100 ms"
    );
    assert!(plain.stats().executed[0] > 0);
}

#[test]
fn unused_breakpoints_change_nothing_interpreted() {
    unused_breakpoints_change_nothing(false);
}

#[test]
fn unused_breakpoints_change_nothing_translated() {
    unused_breakpoints_change_nothing(true);
}

/// Run quanta until a breakpoint stops a core (or `n` quanta pass).
fn run_to_break(m: &mut Machine, n: usize) -> Option<(usize, u32)> {
    for _ in 0..n {
        if let Progress::Breakpoint { core, pc } = m.run_quantum() {
            return Some((usize::from(core.0), pc));
        }
    }
    None
}

#[test]
fn a_breakpoint_stops_and_steps_and_resumes() {
    for translator in [false, true] {
        let mut m = machine(translator);
        let mut bps = Breakpoints::new(2);
        bps.set(&mut m, 0, &[AT_IDLE]).expect("armed");
        // the boot runs to the loop: it stops before the IDLE, which has not run
        let hit = run_to_break(&mut m, 10_000).expect("stopped");
        assert_eq!(hit, (0, AT_IDLE));
        assert!(
            m.mid_quantum(),
            "the quantum is suspended at the master's turn"
        );
        assert_eq!(bps.hit_at(&m, 0), Some(AT_IDLE));
        assert_eq!(m.core_state(CoreId(0)), CoreState::Running, "not idle yet");
        let t_hit = m.now_ns();
        // a step executes the IDLE (lifted for it): the core is idle, its pc after it
        assert_eq!(bps.step(&mut m, 0), Stop::Stepped);
        assert_eq!(m.cpu(CoreId(0)).regs().pc, AT_IDLE + 2);
        assert!(
            m.cpu(CoreId(0))
                .traps(cpu_api::TrapSlot::Debug)
                .contains(AT_IDLE),
            "armed again after the step"
        );
        // a step of the slave: the master is held (its pc and cycles do not move while the
        // slave's turn lasts)
        let master_pc = m.cpu(CoreId(0)).regs().pc;
        let master_cycles = m.core_cycles(CoreId(0));
        assert_eq!(bps.step(&mut m, 1), Stop::Stepped);
        assert_eq!(m.cpu(CoreId(0)).regs().pc, master_pc);
        assert_eq!(m.core_cycles(CoreId(0)), master_cycles);
        // resume: the next time round the loop stops there again, later
        assert_eq!(bps.leave(&mut m), None, "nothing sits on a breakpoint");
        let again = run_to_break(&mut m, 100_000).expect("again");
        assert_eq!(again, (0, AT_IDLE));
        assert!(m.now_ns() > t_hit);
        // leaving it from there: the IDLE runs, and the run goes on to the next round
        assert_eq!(bps.leave(&mut m), None);
        assert_eq!(m.cpu(CoreId(0)).regs().pc, AT_IDLE + 2);
        let t2 = m.now_ns();
        assert_eq!(run_to_break(&mut m, 100_000), Some((0, AT_IDLE)));
        assert!(m.now_ns() > t2);
        // deleted: nothing stops it
        bps.set(&mut m, 0, &[]).expect("deleted");
        assert!(m.cpu(CoreId(0)).traps(cpu_api::TrapSlot::Debug).is_empty());
        assert_eq!(run_to_break(&mut m, 1000), None);
    }
}

#[test]
fn steps_walk_the_program() {
    let mut m = machine(false);
    let bps = Breakpoints::new(2);
    // from reset, instruction by instruction: 4, 4, 4, 4 bytes, then the 2-byte store
    let mut pcs = vec![m.cpu(CoreId(0)).regs().pc];
    for _ in 0..5 {
        assert_eq!(bps.step(&mut m, 0), Stop::Stepped);
        pcs.push(m.cpu(CoreId(0)).regs().pc);
    }
    let offs: Vec<u32> = pcs.iter().map(|p| p - CODE).collect();
    assert_eq!(offs, [0, 4, 8, 12, 16, 18]);
    assert_eq!(m.cpu(CoreId(0)).regs().p[1], 0x11a0_0400, "P1 = isr");
}

/// At the breakpoint after the idle loop's `LINK 0`, the view's call stack is that frame: FP
/// at the saved FP (the stack top the test set), the return address the `LINK` saved (RETS,
/// set here to `below`) above it; the chain ends at the next "frame", which holds no return
/// address.
#[test]
fn the_call_stack_follows_the_link_frame() {
    use frontend::debug::{StackFrame, Unwound};
    let mut m = machine(false);
    m.cpu_mut(CoreId(0)).regs_mut().rets = BELOW;
    let mut bps = Breakpoints::new(2);
    bps.set(&mut m, 0, &[AT_IDLE]).expect("armed");
    assert_eq!(run_to_break(&mut m, 10_000), Some((0, AT_IDLE)));
    let mut view = DebugView::default();
    fill_view(&m, &CORES, &request(), &mut view);
    let c = &view.cores[0];
    assert_eq!(c.regs.fp, STACK - 8);
    assert_eq!(
        c.frames,
        [StackFrame {
            fp: STACK - 8,
            ret: BELOW
        }]
    );
    assert_eq!(c.frames_end, Unwound::BadReturn);
    // the panel's rows name the return address's function
    let names = Names::new([
        (BELOW, "below".to_string()),
        (IDLE_LOOP, "idle_loop".into()),
    ]);
    let rows = frontend::debugger::stack_rows(c, &names);
    let text = format!("{rows:?}");
    assert!(text.contains("idle_loop+0x4"), "{text}");
    assert!(text.contains("below"), "{text}");
    assert!(text.contains("best effort"), "{text}");
}

/// A watchpoint on the stack slot the idle loop's `LINK 0` saves RETS in: the master stops after
/// the `LINK` (before the `IDLE`), the hit naming the `LINK`, the slot, the value it held and
/// the one written; a resume runs to the next round; deleted, nothing stops it. A read
/// watchpoint on the saved FP stops after the `UNLINK` that loads it.
#[test]
fn a_watchpoint_stops_after_the_access() {
    for translator in [false, true] {
        let mut m = machine(translator);
        m.cpu_mut(CoreId(0)).regs_mut().rets = BELOW;
        let slot = STACK - 4;
        let w = WatchPoint {
            core: 0,
            addr: slot,
            len: 4,
            load: false,
            store: true,
        };
        set_watches(&mut m, 0, &[w]).expect("armed");
        assert_eq!(
            run_to_break(&mut m, 10_000),
            Some((0, AT_IDLE)),
            "{translator}"
        );
        assert!(m.mid_quantum(), "suspended at the master's turn");
        let s = take_watch_stop(&mut m).expect("the hit");
        assert_eq!((s.core, s.pc, s.at), (0, IDLE_LOOP, AT_IDLE));
        assert_eq!((s.addr, s.bytes, s.store), (slot, 4, true));
        assert_eq!((s.old, s.value), (Some(0), u64::from(BELOW)));
        assert_eq!(take_watch_stop(&mut m), None, "taken once");
        // the IDLE has not run: a resume goes on from it, and the next round stops again with
        // the slot's old value the one the first LINK wrote
        let t = m.now_ns();
        assert_eq!(run_to_break(&mut m, 100_000), Some((0, AT_IDLE)));
        assert!(m.now_ns() > t);
        let s = take_watch_stop(&mut m).expect("again");
        assert_eq!(s.old, Some(u64::from(BELOW)));
        // deleted: the run goes on
        set_watches(&mut m, 0, &[]).expect("deleted");
        assert_eq!(run_to_break(&mut m, 1000), None);
        assert_eq!(take_watch_stop(&mut m), None);
        // a read: UNLINK loads the saved FP from STACK - 8
        let r = WatchPoint {
            addr: STACK - 8,
            load: true,
            store: false,
            ..w
        };
        set_watches(&mut m, 0, &[r]).expect("armed");
        assert!(run_to_break(&mut m, 100_000).is_some());
        let s = take_watch_stop(&mut m).expect("the read");
        assert_eq!((s.pc, s.store, s.old), (AT_IDLE + 2, false, None));
        assert_eq!(s.value, u64::from(STACK), "the FP the LINK saved");
        assert_eq!(s.at, AT_IDLE + 6, "after the 4-byte UNLINK");
    }
}

/// A step that makes a watched access ends there, the hit kept; the step itself completes.
#[test]
fn a_step_over_a_watched_store_reports_it() {
    let mut m = machine(false);
    let bps = Breakpoints::new(2);
    let mut b2 = Breakpoints::new(2);
    b2.set(&mut m, 0, &[IDLE_LOOP]).expect("armed");
    assert_eq!(run_to_break(&mut m, 10_000), Some((0, IDLE_LOOP)));
    b2.set(&mut m, 0, &[]).expect("deleted");
    let w = WatchPoint {
        core: 0,
        addr: STACK - 8,
        len: 8,
        load: false,
        store: true,
    };
    set_watches(&mut m, 0, &[w]).expect("armed");
    assert_eq!(bps.step(&mut m, 0), Stop::Stepped);
    assert_eq!(m.cpu(CoreId(0)).regs().pc, AT_IDLE);
    let s = take_watch_stop(&mut m).expect("the LINK's store");
    assert_eq!(s.pc, IDLE_LOOP);
    assert!(s.addr == STACK - 4 || s.addr == STACK - 8, "{:x}", s.addr);
}

// ---- GDB in the window (`frontend::gdb_server`) ----

use frontend::platform::{Platform, PlatformError};
use frontend::runner::{Command, Driver, Engine, Published, RunConfig};
use gdb::packet::{frame, Decoder, Event};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};

/// The machine above as a platform; its slave is scripted.
fn synth() -> Synth {
    Synth::new(machine(false), true)
}

fn unthrottled() -> RunConfig {
    RunConfig {
        throttled: false,
        publish_every: std::time::Duration::from_millis(2),
        ..RunConfig::default()
    }
}

/// The emulation thread's loop over the synthetic platform, driven from the test.
fn driver() -> (Driver<Synth>, Sender<Command>, Arc<Mutex<Published>>) {
    let (tx, rx) = channel();
    let shared = Arc::new(Mutex::new(Published::default()));
    let eng = Engine::new(synth(), unthrottled(), None);
    (Driver::new(eng, rx, shared.clone(), None), tx, shared)
}

/// The stub's in-memory pipe, waited on as a socket is: a client byte when there is one, else
/// `idles` times nothing (the stub then idles: the window loop publishes and takes its
/// commands), then the end of the script.
struct Idling {
    io: gdb::MemTransport,
    idles: u32,
}

impl gdb::Transport for Idling {
    fn try_read(&mut self) -> std::io::Result<Option<u8>> {
        self.io.try_read()
    }
    fn read(&mut self) -> std::io::Result<Option<u8>> {
        self.io.read()
    }
    fn write(&mut self, b: &[u8]) -> std::io::Result<()> {
        self.io.write(b)
    }
    fn wait(&mut self, _: std::time::Duration) -> std::io::Result<gdb::Waited> {
        Ok(match self.io.try_read()? {
            Some(b) => gdb::Waited::Byte(b),
            None if self.idles > 0 => {
                self.idles -= 1;
                gdb::Waited::Nothing
            }
            None => gdb::Waited::Closed,
        })
    }
}

/// A scripted GDB over the stub's in-memory pipe, served through the window's loop
/// (`frontend::gdb_server::serve`); after each reply the stub idles once.
struct Gdb {
    stub: gdb::Stub,
    io: Idling,
    peer: gdb::MemClient,
}

impl Gdb {
    fn new() -> Gdb {
        let (io, peer) = gdb::pipe();
        Gdb {
            stub: gdb::Stub::new(),
            io: Idling { io, idles: 0 },
            peer,
        }
    }

    fn req(&mut self, d: &mut Driver<Synth>, p: &str) -> String {
        self.peer.send(&frame(p.as_bytes()));
        self.io.idles = 1;
        let s = frontend::gdb_server::serve(d, &mut self.stub, &mut self.io).expect("serve");
        assert_eq!(s, gdb::Session::InputEnd, "{p}");
        let mut dec = Decoder::new();
        let mut it = self.peer.take().into_iter().filter_map(|b| dec.feed(b));
        assert_eq!(it.next(), Some(Event::Ack), "{p}");
        let r = match it.next() {
            Some(Event::Packet(r)) => String::from_utf8(r).unwrap(),
            other => panic!("{p}: {other:?}"),
        };
        self.peer.send(b"+");
        r
    }

    fn pc(&mut self, d: &mut Driver<Synth>, thread: usize) -> u32 {
        assert_eq!(self.req(d, &format!("Hg{thread}")), "OK");
        let h = self.req(d, &format!("p{:x}", gdb::regs::PC));
        let b = gdb::packet::from_hex(h.as_bytes()).unwrap();
        u32::from_le_bytes(b[..4].try_into().unwrap())
    }
}

/// GDB through the window's loop: attaching stops the guest and puts the window's breakpoints
/// aside; a breakpoint, a step, a watchpoint, the window's commands while GDB has the cores (a
/// pause is GDB's interrupt, a continue or breakpoint from the panel is refused), and at the end
/// the window's breakpoints back and the guest running.
#[test]
fn gdb_in_the_window_runs_the_guest_through_the_loop() {
    let (mut d, tx, shared) = driver();
    // the panel's own breakpoint, never hit
    tx.send(Command::Debug(frontend::debug::DebugCommand::Break {
        core: 0,
        addr: BELOW,
    }))
    .unwrap();
    assert!(d.tick());
    assert_eq!(d.engine().status().breaks, [(0, BELOW)]);
    frontend::gdb_server::attach(&mut d, "test").expect("attach");
    let st = d.engine().status();
    assert!(st.paused && st.gdb.as_deref() == Some("test"));
    assert!(st.breaks.is_empty(), "the window's are put aside");
    assert!(d.engine().platform().bps.of(0).is_empty(), "and disarmed");
    assert_eq!(shared.lock().unwrap().status.gdb.as_deref(), Some("test"));
    let mut g = Gdb::new();
    assert_eq!(g.req(&mut d, "qfThreadInfo"), "m1,2");
    // a breakpoint at the idle loop's IDLE: the boot runs to it through the loop's slices
    assert_eq!(g.req(&mut d, &format!("Z0,{AT_IDLE:x},2")), "OK");
    assert_eq!(d.engine().status().breaks, [(0, AT_IDLE), (1, AT_IDLE)]);
    assert_eq!(g.req(&mut d, "c"), "T05thread:1;swbreak:;");
    assert_eq!(g.pc(&mut d, 1), AT_IDLE);
    let st = d.engine().status();
    assert!(st.paused);
    assert_eq!(st.hit, Some((0, AT_IDLE)), "the panel shows the stop");
    assert_eq!(shared.lock().unwrap().status.hit, Some((0, AT_IDLE)));
    // a step executes the IDLE; the next continue stops there the next time round
    assert_eq!(g.req(&mut d, "s"), "T05thread:1;");
    assert_eq!(g.pc(&mut d, 1), AT_IDLE + 2);
    let t = d.engine().status().guest_ns;
    assert_eq!(g.req(&mut d, "c"), "T05thread:1;swbreak:;");
    assert!(d.engine().status().guest_ns > t);
    // the window's run commands are GDB's now
    tx.send(Command::Debug(frontend::debug::DebugCommand::Break {
        core: 0,
        addr: BELOW,
    }))
    .unwrap();
    tx.send(Command::Debug(frontend::debug::DebugCommand::Continue))
        .unwrap();
    assert_eq!(g.req(&mut d, "qC"), "QC1");
    let st = d.engine().status();
    assert!(st.paused, "the panel's continue is refused");
    assert!(st.message.contains("from GDB"), "{}", st.message);
    assert_eq!(
        st.breaks,
        [(0, AT_IDLE), (1, AT_IDLE)],
        "and its breakpoint"
    );
    // a write watchpoint on the slot the LINK saves RETS in: the next LINK stops after it
    assert_eq!(g.req(&mut d, &format!("z0,{AT_IDLE:x},2")), "OK");
    let slot = STACK - 4;
    assert_eq!(g.req(&mut d, &format!("Z2,{slot:x},4")), "OK");
    assert_eq!(g.req(&mut d, "c"), format!("T05thread:1;watch:{slot:x};"));
    assert_eq!(g.pc(&mut d, 1), AT_IDLE, "after the LINK");
    assert!(
        d.engine().status().watch_hit.is_some(),
        "the panel shows it"
    );
    assert_eq!(g.req(&mut d, &format!("z2,{slot:x},4")), "OK");
    // a pause from the window while GDB holds the guest stopped has nothing to stop (and is
    // not kept for the next continue); one while GDB continues is an interrupt
    tx.send(Command::SetPaused(true)).unwrap();
    assert_eq!(g.req(&mut d, "qC"), "QC1");
    let pause = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(30));
        tx.send(Command::TogglePause).unwrap();
        tx
    });
    let t = d.engine().status().guest_ns;
    assert_eq!(g.req(&mut d, "c"), "T02thread:1;");
    assert!(d.engine().status().guest_ns > t, "it ran until the pause");
    let _tx = pause.join().unwrap();
    // GDB goes: the window's breakpoint is back, the guest runs on
    frontend::gdb_server::end(&mut d, &mut g.stub, "detached");
    let st = d.engine().status();
    assert_eq!(st.gdb, None);
    assert!(!st.paused);
    assert_eq!(st.breaks, [(0, BELOW)]);
    assert_eq!(st.watchpoints, []);
    assert_eq!(d.engine().platform().bps.of(0), [BELOW]);
    assert!(d.tick(), "runs");
}

/// The window quitting while GDB holds the guest stopped ends the session.
#[test]
fn quitting_the_window_ends_a_gdb_session() {
    let (mut d, tx, _shared) = driver();
    frontend::gdb_server::attach(&mut d, "test").expect("attach");
    let mut g = Gdb::new();
    assert_eq!(g.req(&mut d, "?"), "T05thread:1;");
    tx.send(Command::Quit).unwrap();
    g.io.idles = u32::MAX;
    let s = frontend::gdb_server::serve(&mut d, &mut g.stub, &mut g.io).expect("serve");
    assert_eq!(s, gdb::Session::Closed);
}
/// GDB attached with a breakpoint never hit, continuing until the window pauses it: the
/// machine is the plain run's at the same guest time (snapshot and scheduling counters).
#[test]
fn a_gdb_continue_runs_the_guest_as_a_plain_run() {
    let (mut d, tx, _shared) = driver();
    frontend::gdb_server::attach(&mut d, "test").expect("attach");
    let mut g = Gdb::new();
    assert_eq!(g.req(&mut d, &format!("Z0,{BELOW:x},2")), "OK");
    let pause = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(60));
        tx.send(Command::TogglePause).unwrap();
        tx
    });
    assert_eq!(g.req(&mut d, "c"), "T02thread:1;");
    let _tx = pause.join().unwrap();
    let t = d.engine().status().guest_ns;
    assert!(t >= 1_000_000, "slices ran: {t}");
    assert_eq!(t % SLICE_NS, 0, "stopped at a slice boundary");
    let mut plain = machine(false);
    for k in 1..=t / SLICE_NS {
        plain.run_until(k * SLICE_NS);
    }
    let m = &d.engine().platform().m;
    assert_eq!(plain.now_ns(), m.now_ns());
    assert_eq!(plain.stats(), m.stats(), "scheduling counters");
    assert!(snapshot(&plain) == snapshot(m), "the machines differ");
}

/// `--gdb`'s listener on the real emulation thread: a client connects over TCP, the guest
/// stops, a breakpoint is hit, memory is read, and on detach the guest runs on.
#[test]
fn a_gdb_client_connects_over_tcp() {
    use std::io::{ErrorKind, Read as _, Write as _};
    let l = match frontend::gdb_server::GdbListener::bind(0) {
        Ok(l) => l,
        Err(e) if e.kind() == ErrorKind::PermissionDenied || e.raw_os_error() == Some(1) => {
            eprintln!("SKIPPED: binding a local port is not permitted here: {e}");
            return;
        }
        Err(e) => panic!("bind: {e}"),
    };
    let addr = l.local_addr().unwrap();
    let shared = Arc::new(Mutex::new(Published::default()));
    let (tx, rx) = channel();
    let h = frontend::runner::spawn_with(
        |_| Ok(synth()),
        unthrottled(),
        None,
        shared.clone(),
        rx,
        Some(l),
    )
    .unwrap();
    let mut s = std::net::TcpStream::connect(addr).expect("connect");
    let mut dec = Decoder::new();
    let mut req = |s: &mut std::net::TcpStream, p: &str| -> String {
        s.write_all(&frame(p.as_bytes())).unwrap();
        let mut b = [0u8; 1];
        loop {
            assert_eq!(s.read(&mut b).unwrap(), 1, "closed");
            match dec.feed(b[0]) {
                Some(Event::Packet(r)) => {
                    s.write_all(b"+").unwrap();
                    return String::from_utf8(r).unwrap();
                }
                Some(Event::Ack) | None => {}
                Some(e) => panic!("{e:?}"),
            }
        }
    };
    assert!(req(&mut s, "qSupported:swbreak+").contains("swbreak+"));
    assert_eq!(req(&mut s, "?"), "T05thread:1;");
    assert_eq!(req(&mut s, &format!("Z0,{AT_IDLE:x},2")), "OK");
    assert_eq!(req(&mut s, "c"), "T05thread:1;swbreak:;");
    let pc = req(&mut s, &format!("p{:x}", gdb::regs::PC));
    assert_eq!(pc, gdb::packet::to_hex(&AT_IDLE.to_le_bytes()));
    // the program's own bytes at the IDLE (no patching): 0x0020
    assert_eq!(req(&mut s, &format!("m{AT_IDLE:x},2")), "2000");
    {
        let p = shared.lock().unwrap();
        assert_eq!(p.status.gdb, Some(s.local_addr().unwrap().to_string()));
        assert_eq!(p.status.hit, Some((0, AT_IDLE)));
    }
    assert_eq!(req(&mut s, "D"), "OK");
    // detached: running again
    let t0 = std::time::Instant::now();
    loop {
        let st = shared.lock().unwrap().status.clone();
        if st.gdb.is_none() && !st.paused && st.guest_ns > 50_000_000 {
            break;
        }
        assert!(t0.elapsed() < std::time::Duration::from_secs(20), "{st:?}");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    tx.send(Command::Quit).unwrap();
    h.join().unwrap();
}

// ---- Reload and reboot (`runner::Command::Reload`) ----

/// The loop with a builder that counts its builds and fails when told to.
fn reloading_driver(
    fail: Arc<std::sync::atomic::AtomicBool>,
) -> (Driver<Synth>, Sender<Command>, Arc<Mutex<u32>>) {
    let (tx, rx) = channel();
    let shared = Arc::new(Mutex::new(Published::default()));
    let builds = Arc::new(Mutex::new(0u32));
    let b = builds.clone();
    let build = move |start: frontend::runner::Start| {
        if start == frontend::runner::Start::Reload
            && fail.load(std::sync::atomic::Ordering::Relaxed)
        {
            return Err(PlatformError::Failed("no such image".into()));
        }
        *b.lock().unwrap() += 1;
        Ok(synth())
    };
    let first = build(frontend::runner::Start::First).unwrap();
    let eng = Engine::new(first, unthrottled(), None);
    let d = Driver::new(eng, rx, shared, None).with_builder(Box::new(build));
    (d, tx, builds)
}

/// Run slices until the guest pauses (a breakpoint), at most `n`.
fn run_to_pause(d: &mut Driver<Synth>, n: usize) -> bool {
    for _ in 0..n {
        assert!(d.tick());
        if d.engine().status().paused {
            return true;
        }
    }
    false
}

/// A reload builds the platform again and boots it from reset with the breakpoints and
/// watchpoints armed again: the breakpoint is hit at the same guest time as the first time; a
/// build that fails leaves the old platform running.
#[test]
fn a_reload_boots_from_reset_with_the_breakpoints() {
    let fail = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (mut d, tx, builds) = reloading_driver(fail.clone());
    let dbg = |c| Command::Debug(c);
    use frontend::debug::DebugCommand as D;
    tx.send(dbg(D::Break {
        core: 0,
        addr: AT_IDLE,
    }))
    .unwrap();
    let w = WatchPoint {
        core: 0,
        addr: STACK - 0x200,
        len: 16,
        load: true,
        store: true,
    };
    tx.send(dbg(D::Watch(w))).unwrap();
    assert!(run_to_pause(&mut d, 1000), "the breakpoint");
    let first = d.engine().status().guest_ns;
    assert_eq!(d.engine().status().hit, Some((0, AT_IDLE)));
    // on to a later round
    tx.send(dbg(D::Continue)).unwrap();
    for _ in 0..20 {
        assert!(d.tick());
        if d.engine().status().paused {
            tx.send(dbg(D::Continue)).unwrap();
        }
    }
    assert!(d.engine().status().guest_ns > first);
    // reload (what Command::Reload does between slices): a new platform from reset, the
    // breakpoint and watchpoint armed on it, running
    d.reload();
    assert_eq!(*builds.lock().unwrap(), 2);
    assert_eq!(d.engine().status().guest_ns, 0);
    let st = d.engine().status();
    assert!(st.message.starts_with("reloaded"), "{}", st.message);
    assert!(!st.paused);
    assert_eq!(st.breaks, [(0, AT_IDLE)]);
    assert_eq!(st.watchpoints, [w]);
    assert_eq!(d.engine().platform().bps.of(0), [AT_IDLE], "armed again");
    assert!(run_to_pause(&mut d, 1000), "the breakpoint again");
    assert_eq!(
        d.engine().status().guest_ns,
        first,
        "from reset: the same time"
    );
    // a build that fails: the platform before it runs on, where it was
    fail.store(true, std::sync::atomic::Ordering::Relaxed);
    let t = d.engine().status().guest_ns;
    tx.send(Command::Reload).unwrap();
    assert!(d.tick());
    let st = d.engine().status();
    assert!(st.message.contains("no such image"), "{}", st.message);
    assert_eq!(st.guest_ns, t);
    assert_eq!(*builds.lock().unwrap(), 2);
    // the window's ways to ask for it
    assert_eq!(
        frontend::ui::hotkey_with("B", true),
        Some(frontend::ui::Hotkey::Reload)
    );
    assert_eq!(
        frontend::ui::hotkey_with("B", false),
        Some(frontend::ui::Hotkey::SwapRb)
    );
    let ui = frontend::debugger::DebuggerUi::new();
    assert!(matches!(
        ui.parse("reload"),
        Ok(frontend::debugger::Action::Send(c)) if c == [Command::Reload]
    ));
    // an engine without the loop has nothing to build from
    let mut e = Engine::new(synth(), unthrottled(), None);
    e.handle(Command::Reload);
    assert!(e.status().message.contains("unsupported"));
}

/// A reload while GDB is attached keeps the session and GDB's breakpoints: GDB's next continue
/// runs the new boot to the breakpoint at the first time again.
#[test]
fn a_reload_keeps_the_gdb_session() {
    let fail = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (mut d, tx, builds) = reloading_driver(fail);
    frontend::gdb_server::attach(&mut d, "test").expect("attach");
    let mut g = Gdb::new();
    assert_eq!(g.req(&mut d, &format!("Z0,{AT_IDLE:x},2")), "OK");
    assert_eq!(g.req(&mut d, "c"), "T05thread:1;swbreak:;");
    let first = d.engine().status().guest_ns;
    assert_eq!(g.req(&mut d, "c"), "T05thread:1;swbreak:;");
    assert!(d.engine().status().guest_ns > first);
    // the window's reload, taken while GDB holds the guest stopped
    tx.send(Command::Reload).unwrap();
    assert_eq!(g.req(&mut d, "qC"), "QC1");
    assert_eq!(*builds.lock().unwrap(), 2);
    let st = d.engine().status();
    assert_eq!(st.gdb.as_deref(), Some("test"), "still attached");
    assert!(st.paused, "GDB still holds it");
    assert_eq!(st.guest_ns, 0, "from reset");
    assert_eq!(g.req(&mut d, "c"), "T05thread:1;swbreak:;");
    assert_eq!(d.engine().status().guest_ns, first);
    assert_eq!(g.pc(&mut d, 1), AT_IDLE);
}

// Rewind (`frontend::rewind`, `docs/frontend.md` "Rewind") on the synthetic platform
// through the engine.

fn rewinding(every_ms: u64) -> Engine<Synth> {
    let cfg = RunConfig {
        rewind: Some(frontend::rewind::RewindConfig {
            every_ns: every_ms * 1_000_000,
            ..Default::default()
        }),
        ..unthrottled()
    };
    Engine::new(synth(), cfg, None)
}

fn debug(e: &mut Engine<Synth>, d: frontend::debug::DebugCommand) {
    e.handle(Command::Debug(d));
}

/// Run to `t` and note the machine's snapshot at every slice boundary; then rewind: the guest
/// lands at the boundary the target falls on (or the last before it) with the state it had
/// there, and runs from there to the same states again.
#[test]
fn a_rewind_replays_to_the_same_state() {
    use frontend::debug::DebugCommand;
    let mut e = rewinding(10);
    let mut seen = std::collections::BTreeMap::new();
    while e.status().guest_ns < 60 * SLICE_NS {
        e.run_slice().expect("slice");
        seen.insert(e.status().guest_ns, snapshot(&e.platform().m));
    }
    let end = e.status().guest_ns;
    assert!(e.status().rewind.is_none(), "filled at a publish");
    let mut out = Published::default();
    e.publish(&mut out, None);
    let (n, oldest, _) = out.status.rewind.expect("rewind on");
    assert_eq!((n, oldest), (6, 0), "a checkpoint every 10 ms from 0");
    debug(&mut e, DebugCommand::Rewind { ms: 25 });
    let st = e.status();
    assert!(st.paused, "{}", st.message);
    assert!(st.message.starts_with("rewound"), "{}", st.message);
    let t = st.guest_ns;
    assert_eq!(t, end - 25 * SLICE_NS, "a slice boundary: {}", st.message);
    assert!(
        snapshot(&e.platform().m) == seen[&t],
        "the state at {t} ns again"
    );
    // the future was dropped: the checkpoints after the one replayed from are gone
    e.publish(&mut out, None);
    assert_eq!(out.status.rewind.expect("on").0, 4);
    // and the run from there is the run it was
    debug(&mut e, DebugCommand::Continue);
    while e.status().guest_ns < end {
        e.run_slice().expect("slice");
        let now = e.status().guest_ns;
        assert!(snapshot(&e.platform().m) == seen[&now], "at {now} ns");
    }
    // further back than the ring: the oldest checkpoint
    debug(&mut e, DebugCommand::Rewind { ms: 1000 });
    assert_eq!(e.status().guest_ns, 0, "{}", e.status().message);
    assert!(
        e.status().message.contains("oldest"),
        "{}",
        e.status().message
    );
    assert!(snapshot(&e.platform().m) == snapshot(&machine(false)));
    // off: refused, nothing moves
    let mut off = Engine::new(synth(), unthrottled(), None);
    off.run_slice().expect("slice");
    debug(&mut off, DebugCommand::Rewind { ms: 1 });
    assert!(
        off.status().message.contains("--rewind"),
        "{}",
        off.status().message
    );
    assert_eq!(off.status().guest_ns, SLICE_NS);
}

/// Reverse-continue: with a breakpoint the loop meets every 25 µs, the guest goes back to the
/// hit before the one it stands at, in the same state as the first time; again to the one before;
/// a continue from there meets the later hits where they were. A breakpoint set after the run
/// (never armed in it) is found as well: a replay's stops leave the run as it was.
#[test]
fn reverse_continue_goes_back_to_the_last_hit() {
    use frontend::debug::DebugCommand;
    let mut e = rewinding(10);
    // past two checkpoints, no breakpoint armed
    while e.status().guest_ns < 23 * SLICE_NS {
        e.run_slice().expect("slice");
    }
    let mut plain = e.platform().m.now_ns();
    debug(
        &mut e,
        DebugCommand::Break {
            core: 0,
            addr: AT_IDLE,
        },
    );
    let mut hits = Vec::new();
    for _ in 0..4 {
        debug(&mut e, DebugCommand::Continue);
        while e.status().hit.is_none() {
            e.run_slice().expect("slice");
        }
        hits.push((e.platform().rewind_position(), snapshot(&e.platform().m)));
    }
    assert!(e.status().guest_ns > plain);
    // back one: hit 3 (of 4) again
    debug(&mut e, DebugCommand::ReverseContinue);
    let st = e.status();
    assert!(
        st.message.starts_with("reverse-continue: breakpoint"),
        "{}",
        st.message
    );
    assert_eq!(st.hit, Some((0, AT_IDLE)));
    assert!(st.paused);
    assert_eq!(e.platform().rewind_position(), hits[2].0, "{}", st.message);
    assert!(
        snapshot(&e.platform().m) == hits[2].1,
        "the state of that hit"
    );
    debug(&mut e, DebugCommand::ReverseContinue);
    assert_eq!(e.platform().rewind_position(), hits[1].0);
    assert!(snapshot(&e.platform().m) == hits[1].1);
    // forward again: hits 3 and 4 where they were
    for h in &hits[2..] {
        debug(&mut e, DebugCommand::Continue);
        while e.status().hit.is_none() {
            e.run_slice().expect("slice");
        }
        assert_eq!(e.platform().rewind_position(), h.0);
        assert!(snapshot(&e.platform().m) == h.1);
    }
    // back past the breakpoint's first hit: the hits before it, in the run that had no
    // breakpoint, are found too; the one before hit 1 is 25 us earlier
    for _ in 0..4 {
        debug(&mut e, DebugCommand::ReverseContinue);
    }
    let st = e.status();
    assert!(
        st.message.starts_with("reverse-continue: breakpoint"),
        "{}",
        st.message
    );
    assert!(e.platform().rewind_position() < hits[0].0);
    plain = e.status().guest_ns;
    assert!(
        plain < 23 * SLICE_NS,
        "before the breakpoint was set: {plain}"
    );
    // that state is the plain run's: a run with no breakpoint to the same time agrees
    debug(&mut e, DebugCommand::ClearBreaks);
    debug(&mut e, DebugCommand::Continue);
    let to = e.status().guest_ns.next_multiple_of(SLICE_NS) + 5 * SLICE_NS;
    while e.status().guest_ns < to {
        e.run_slice().expect("slice");
    }
    let mut m = machine(false);
    m.run_until(e.status().guest_ns);
    assert_eq!(m.now_ns(), e.platform().m.now_ns());
    assert!(
        snapshot(&m) == snapshot(&e.platform().m),
        "on the plain run's path"
    );
    // nothing to go back to: no breakpoint
    debug(&mut e, DebugCommand::ReverseContinue);
    assert!(
        e.status().message.contains("no breakpoint"),
        "{}",
        e.status().message
    );
    // a breakpoint never met: the guest stays where it was
    let here = (e.platform().rewind_position(), snapshot(&e.platform().m));
    debug(
        &mut e,
        DebugCommand::Break {
            core: 0,
            addr: BELOW,
        },
    );
    debug(&mut e, DebugCommand::ReverseContinue);
    assert!(
        e.status().message.contains("stays"),
        "{}",
        e.status().message
    );
    assert_eq!(e.platform().rewind_position(), here.0);
    assert!(snapshot(&e.platform().m) == here.1);
}

/// After the window's step the next slice starts a checkpoint at the stop (inside the quantum),
/// and a rewind to before the step still lands on the run's state.
#[test]
fn a_step_starts_a_new_checkpoint_at_the_stop() {
    use frontend::debug::DebugCommand;
    let mut e = rewinding(1000);
    let mut seen = std::collections::BTreeMap::new();
    while e.status().guest_ns < 5 * SLICE_NS {
        e.run_slice().expect("slice");
        seen.insert(e.status().guest_ns, snapshot(&e.platform().m));
    }
    debug(&mut e, DebugCommand::Step { core: 0, count: 3 });
    let mut out = Published::default();
    e.publish(&mut out, None);
    assert_eq!(out.status.rewind.expect("on").0, 1);
    debug(&mut e, DebugCommand::Continue);
    e.run_slice().expect("slice");
    e.publish(&mut out, None);
    assert_eq!(
        out.status.rewind.expect("on").0,
        2,
        "a checkpoint after the step"
    );
    for _ in 0..3 {
        e.run_slice().expect("slice");
    }
    let after = (e.status().guest_ns, snapshot(&e.platform().m));
    // back into the first log, before the step (the checkpoint at the step is at 5 ms too)
    debug(&mut e, DebugCommand::Rewind { ms: 5 });
    let t = e.status().guest_ns;
    assert!(t < 5 * SLICE_NS, "{}", e.status().message);
    assert!(snapshot(&e.platform().m) == seen[&t]);
    let _ = after;
}

/// The Timeline: the checkpoints and the stops met, published with the status; a click
/// on a stop goes back to it in its state, on a time to the slice boundary at or before it;
/// the stops after a landing go; the future is refused.
#[test]
fn the_timeline_shows_the_ring_and_a_click_goes_back() {
    use frontend::debug::DebugCommand;
    use frontend::debugger::timeline_click;
    use frontend::runner::Published;
    let mut e = rewinding(10);
    while e.status().guest_ns < 23 * SLICE_NS {
        e.run_slice().expect("slice");
    }
    debug(
        &mut e,
        DebugCommand::Break {
            core: 0,
            addr: AT_IDLE,
        },
    );
    let mut hits = Vec::new();
    for _ in 0..4 {
        debug(&mut e, DebugCommand::Continue);
        while e.status().hit.is_none() {
            e.run_slice().expect("slice");
        }
        let pos = e.platform().rewind_position();
        hits.push((e.status().guest_ns, pos, snapshot(&e.platform().m)));
    }
    let mut out = Published::default();
    e.publish(&mut out, None);
    let t = out
        .status
        .timeline
        .clone()
        .expect("a timeline with --rewind");
    assert_eq!(t.now_ns, e.status().guest_ns);
    assert_eq!(t.checkpoints.len(), e.rewind().expect("on").len());
    assert!(t.checkpoints.windows(2).all(|w| w[0] < w[1]));
    let met: Vec<(u64, u64)> = hits.iter().map(|h| (h.0, h.1)).collect();
    assert_eq!(t.hits, met, "the stops, in order");
    // a click on the second stop: there, in its state, at the breakpoint
    let fx = t.fraction(hits[1].0);
    let c = timeline_click(&t, fx, 0.002).expect("a command");
    assert_eq!(
        c,
        Command::Debug(DebugCommand::Goto {
            ns: hits[1].0,
            pos: Some(hits[1].1)
        })
    );
    e.handle(c);
    let st = e.status().clone();
    assert!(st.message.starts_with("goto: the stop"), "{}", st.message);
    assert_eq!(st.hit, Some((0, AT_IDLE)));
    assert_eq!(e.platform().rewind_position(), hits[1].1);
    assert!(
        snapshot(&e.platform().m) == hits[1].2,
        "the state of that stop"
    );
    // the stops after it are no longer the guest's past
    e.publish(&mut out, None);
    let t = out.status.timeline.clone().expect("timeline");
    assert_eq!(t.hits, met[..2]);
    // on from there: the third stop where it was
    debug(&mut e, DebugCommand::Continue);
    while e.status().hit.is_none() {
        e.run_slice().expect("slice");
    }
    assert_eq!(e.platform().rewind_position(), hits[2].1);
    assert!(snapshot(&e.platform().m) == hits[2].2);
    // `goto TIME` before the first stop: the slice boundary at or before it, paused
    let to = hits[0].0 - SLICE_NS / 2;
    debug(&mut e, DebugCommand::Goto { ns: to, pos: None });
    let st = e.status().clone();
    assert!(st.message.starts_with("rewound"), "{}", st.message);
    assert!(st.paused && st.hit.is_none());
    assert!(
        st.guest_ns <= to && to - st.guest_ns <= SLICE_NS,
        "{}",
        st.guest_ns
    );
    // a click away from every stop is a time; at or after now nothing
    e.publish(&mut out, None);
    let t = out.status.timeline.clone().expect("timeline");
    assert!(t.hits.is_empty(), "{:?}", t.hits);
    assert!(matches!(
        timeline_click(&t, 0.5, 0.002),
        Some(Command::Debug(DebugCommand::Goto { pos: None, .. }))
    ));
    assert_eq!(timeline_click(&t, 1.0, 0.002), None);
    let now = e.status().guest_ns;
    debug(
        &mut e,
        DebugCommand::Goto {
            ns: now + SLICE_NS,
            pos: None,
        },
    );
    assert!(
        e.status().message.contains("not before now"),
        "{}",
        e.status().message
    );
    assert_eq!(e.status().guest_ns, now);
    // without --rewind: none
    let mut plain = Engine::new(synth(), unthrottled(), None);
    plain.run_slice().expect("slice");
    plain.publish(&mut out, None);
    assert_eq!(out.status.timeline, None);
}

#[test]
fn rewind_commands_and_the_hotkey_parse() {
    use frontend::debug::DebugCommand;
    use frontend::debugger::{Action, DebuggerUi};
    let ui = DebuggerUi::new();
    let one = |s: &str| match ui.parse(s) {
        Ok(Action::Send(c)) => c,
        other => panic!("{s}: {other:?}"),
    };
    assert_eq!(
        one("rewind 2.5"),
        [Command::Debug(DebugCommand::Rewind { ms: 2500 })]
    );
    assert_eq!(
        one("rewind"),
        [Command::Debug(DebugCommand::Rewind { ms: 1000 })]
    );
    assert_eq!(one("rc"), [Command::Debug(DebugCommand::ReverseContinue)]);
    assert_eq!(
        one("rs slave"),
        [Command::Debug(DebugCommand::ReverseStep { core: 1 })]
    );
    assert_eq!(
        one("reverse-continue"),
        [Command::Debug(DebugCommand::ReverseContinue)]
    );
    assert_eq!(
        one("goto 4.25"),
        [Command::Debug(DebugCommand::Goto {
            ns: 4_250_000_000,
            pos: None
        })]
    );
    assert_eq!(
        one("goto 3s"),
        [Command::Debug(DebugCommand::Goto {
            ns: 3_000_000_000,
            pos: None
        })]
    );
    assert!(ui.parse("goto").is_err());
    assert!(ui.parse("goto later").is_err());
    assert!(ui.parse("rewind -1").is_err());
    assert!(ui.parse("rewind soon").is_err());
    assert_eq!(
        frontend::ui::hotkey_with("Left", true),
        Some(frontend::ui::Hotkey::Rewind)
    );
    assert_eq!(frontend::ui::hotkey_with("Left", false), None);
}

/// GDB's reverse execution in the window (`bc`, `bs`) with `--rewind`: `qSupported` offers it;
/// `bc` goes back to the hit before, in its state; `bs` after a step is the state before the
/// step; with nothing earlier `bc` stays and says `replaylog:begin`. Without `--rewind` the
/// packets have the empty reply.
#[test]
fn gdb_runs_backward_with_rewind() {
    let mut e = rewinding(10);
    while e.status().guest_ns < 15 * SLICE_NS {
        e.run_slice().expect("slice");
    }
    let (_tx, rx) = channel();
    let shared = Arc::new(Mutex::new(Published::default()));
    let mut d = Driver::new(e, rx, shared, None);
    frontend::gdb_server::attach(&mut d, "test").expect("attach");
    let mut g = Gdb::new();
    assert!(g
        .req(&mut d, "qSupported")
        .contains("ReverseContinue+;ReverseStep+"));
    assert_eq!(g.req(&mut d, &format!("Z0,{AT_IDLE:x},2")), "OK");
    let state = |d: &Driver<Synth>| {
        let p = d.engine().platform();
        (p.rewind_position(), snapshot(&p.m))
    };
    assert_eq!(g.req(&mut d, "c"), "T05thread:1;swbreak:;");
    let first = state(&d);
    assert_eq!(g.req(&mut d, "c"), "T05thread:1;swbreak:;");
    assert!(state(&d).0 > first.0);
    assert_eq!(g.req(&mut d, "bc"), "T05thread:1;swbreak:;");
    assert!(state(&d) == first, "the first hit again");
    // a step and a reverse step: where the step started
    let before = state(&d);
    let pc = g.pc(&mut d, 1);
    assert_eq!(g.req(&mut d, "s"), "T05thread:1;");
    assert_ne!(g.pc(&mut d, 1), pc);
    assert_eq!(g.req(&mut d, "bs"), "T05thread:1;");
    assert_eq!(g.pc(&mut d, 1), pc);
    assert!(state(&d) == before, "the state before the step");
    // forward from there as before
    assert_eq!(g.req(&mut d, "s"), "T05thread:1;");
    // nothing earlier to go back to: stays, the history's beginning
    assert_eq!(g.req(&mut d, &format!("z0,{AT_IDLE:x},2")), "OK");
    assert_eq!(g.req(&mut d, &format!("Z0,{BELOW:x},2")), "OK");
    let here = state(&d);
    assert_eq!(g.req(&mut d, "bc"), "T05thread:1;replaylog:begin;");
    assert!(state(&d) == here);

    // without --rewind
    let (mut d, _tx, _shared) = driver();
    frontend::gdb_server::attach(&mut d, "test").expect("attach");
    let mut g = Gdb::new();
    assert!(!g.req(&mut d, "qSupported").contains("Reverse"));
    assert_eq!(g.req(&mut d, "bc"), "");
    assert_eq!(g.req(&mut d, "bs"), "");
}

/// The two-core guest (`synth::guest_machine`) with `--rewind`, a client attached before its
/// first instruction. The sequences below are what GDB 18.1 sends (`gdb_real.rs` drives it).
fn guest_session() -> (Driver<Synth>, Gdb, Sender<Command>) {
    guest_session_with(false)
}

/// [`guest_session`], the cores' instruction counts drifting with `drift` (`synth::Drifting`).
fn guest_session_with(drift: bool) -> (Driver<Synth>, Gdb, Sender<Command>) {
    let cfg = RunConfig {
        rewind: Some(frontend::rewind::RewindConfig {
            every_ns: 10_000_000,
            ..Default::default()
        }),
        ..unthrottled()
    };
    let e = Engine::new(Synth::new(guest_machine_with(drift), false), cfg, None);
    let (tx, rx) = channel();
    let mut d = Driver::new(e, rx, Arc::new(Mutex::new(Published::default())), None);
    frontend::gdb_server::attach(&mut d, "test").expect("attach");
    (d, Gdb::new(), tx)
}

/// `square`'s first breakpoint address (after its prologue).
const IN_SQUARE: u32 = TEXT + 0x52;

fn word(g: &mut Gdb, d: &mut Driver<Synth>, thread: usize, addr: u32) -> u32 {
    assert_eq!(g.req(d, &format!("Hg{thread}")), "OK");
    let h = g.req(d, &format!("m{addr:x},4"));
    u32::from_le_bytes(
        gdb::packet::from_hex(h.as_bytes()).unwrap()[..4]
            .try_into()
            .unwrap(),
    )
}

/// `stepi` and `reverse-stepi` right after attaching, no slice run yet: the first step takes the
/// checkpoint there is to go back to.
#[test]
fn gdb_steps_back_right_after_attaching() {
    let (mut d, mut g, _tx) = guest_session();
    let mut pcs = Vec::new();
    for _ in 0..5 {
        pcs.push(g.pc(&mut d, 1));
        assert_eq!(g.req(&mut d, "vCont;s:1"), "T05thread:1;");
    }
    for pc in pcs.iter().rev() {
        assert_eq!(g.req(&mut d, "bs"), "T05thread:1;");
        assert_eq!(g.pc(&mut d, 1), *pc);
    }
    assert_eq!(g.req(&mut d, "bs"), "T05thread:1;replaylog:begin;");
    assert_eq!(g.pc(&mut d, 1), TEXT);
}

/// `bc` to a watchpoint goes back over the store, one just made included, and stands before it
/// with the memory it had: GDB compares the watched value with the one it saw last, and runs on
/// when it has not changed.
#[test]
fn gdb_goes_back_over_a_watched_store() {
    goes_back_over_a_watched_store(false);
}

/// The reverse steps and `bc` find where a core was by its clock, not its instruction count,
/// which the translator does not repeat in a replay (on the OS board after a few seconds it
/// differs by thousands; GDB's `reverse-stepi` then reached no instruction at all).
#[test]
fn gdb_goes_back_whatever_the_cores_count() {
    goes_back_over_a_watched_store(true);
    steps_back_off_a_breakpoint(true);
}

fn goes_back_over_a_watched_store(drift: bool) {
    let (mut d, mut g, _tx) = guest_session_with(drift);
    let total = COUNTER + 4;
    assert_eq!(g.req(&mut d, &format!("Z2,{total:x},4")), "OK");
    let mut met = Vec::new();
    for _ in 0..4 {
        let r = g.req(&mut d, "c");
        let th = if r.starts_with("T05thread:1;") { 1 } else { 2 };
        assert_eq!(r, format!("T05thread:{th};watch:{total:x};"));
        assert_eq!(g.pc(&mut d, th), TEXT + 0x48, "after the store");
        met.push((r, th, word(&mut g, &mut d, th, total)));
    }
    assert!(met.iter().any(|m| m.1 == 1) && met.iter().any(|m| m.1 == 2));
    for k in (0..4).rev() {
        let (r, th, _) = &met[k];
        assert_eq!(&g.req(&mut d, "bc"), r, "stop {k}");
        assert_eq!(g.pc(&mut d, *th), TEXT + 0x46, "before the store");
        let was = met[..k]
            .iter()
            .rev()
            .find(|m| m.1 == *th)
            .map_or(0, |m| m.2);
        assert_eq!(word(&mut g, &mut d, *th, total), was, "stop {k}");
    }
    assert!(g.req(&mut d, "bc").ends_with("replaylog:begin;"));
    // and forward from there the first again
    assert_eq!(g.req(&mut d, "c"), met[0].0);
}

/// A register GDB writes is part of the history from there on: a reverse step to after the write
/// keeps it, one past it goes to the state before.
#[test]
fn gdb_steps_back_to_after_its_own_write() {
    let (mut d, mut g, _tx) = guest_session();
    assert_eq!(g.req(&mut d, &format!("Z0,{IN_SQUARE:x},2")), "OK");
    assert_eq!(g.req(&mut d, "c"), "T05thread:1;swbreak:;");
    assert_eq!(g.req(&mut d, "P5=4d000000"), "OK");
    for _ in 0..2 {
        assert_eq!(g.req(&mut d, "s"), "T05thread:1;");
    }
    for r5 in ["4d000000", "4d000000", "00000000"] {
        assert_eq!(g.req(&mut d, "bs"), "T05thread:1;");
        assert_eq!(g.req(&mut d, "p5"), r5);
    }
}

/// A breakpoint whose condition does not hold, going back: GDB takes the breakpoint off, steps
/// the thread back one instruction, puts it back and goes on. Every hit of either core is met
/// all the same, in the order of `bc` alone.
#[test]
fn gdb_steps_back_off_a_breakpoint_and_misses_no_hit() {
    steps_back_off_a_breakpoint(false);
}

fn steps_back_off_a_breakpoint(drift: bool) {
    let z = |on: bool| format!("{}0,{IN_SQUARE:x},2", if on { 'Z' } else { 'z' });
    let run = |off: bool| {
        let (mut d, mut g, _tx) = guest_session_with(drift);
        assert_eq!(g.req(&mut d, &z(true)), "OK");
        for _ in 0..12 {
            assert_eq!(
                g.req(&mut d, "vCont;c"),
                "T05thread:1;swbreak:;".replace(
                    "thread:1",
                    &format!("thread:{}", d.engine().status().hit.expect("hit").0 + 1),
                )
            );
        }
        let mut hits = Vec::new();
        loop {
            let r = g.req(&mut d, "bc");
            let th = 1 + usize::from(r.starts_with("T05thread:2;"));
            if r.contains("replaylog") {
                return hits;
            }
            hits.push((r, word(&mut g, &mut d, th, COUNTER), {
                g.req(&mut d, "p0")
            }));
            if off {
                assert_eq!(g.req(&mut d, &z(false)), "OK");
                assert_eq!(g.req(&mut d, &format!("Hc{th}")), "OK");
                assert_eq!(g.req(&mut d, "bs"), format!("T05thread:{th};"));
                assert_eq!(g.req(&mut d, &z(true)), "OK");
                assert_eq!(g.req(&mut d, "Hc0"), "OK");
            }
        }
    };
    let plain = run(false);
    assert_eq!(plain.len(), 11);
    assert!(plain.iter().any(|h| h.0.contains(":1;")) && plain.iter().any(|h| h.0.contains(":2;")));
    assert_eq!(run(true), plain);
}

/// Steps are in the history: after steps forward and some of them back, `bc` meets a breakpoint
/// they passed, set only now, and then the ones before.
#[test]
fn gdb_meets_a_breakpoint_its_steps_passed() {
    let (mut d, mut g, _tx) = guest_session();
    assert_eq!(g.req(&mut d, "Hc1"), "OK");
    let mut pcs = Vec::new();
    for _ in 0..90 {
        pcs.push(g.pc(&mut d, 1));
        assert_eq!(g.req(&mut d, "s"), "T05thread:1;");
    }
    for _ in 0..10 {
        assert_eq!(g.req(&mut d, "bs"), "T05thread:1;");
    }
    assert_eq!(g.pc(&mut d, 1), pcs[80]);
    let n = pcs[..80].iter().filter(|&&pc| pc == IN_SQUARE).count();
    assert!(n >= 2, "{n}");
    assert_eq!(g.req(&mut d, &format!("Z0,{IN_SQUARE:x},2")), "OK");
    for _ in 0..n {
        assert_eq!(g.req(&mut d, "bc"), "T05thread:1;swbreak:;");
        assert_eq!(g.pc(&mut d, 1), IN_SQUARE);
    }
    assert_eq!(g.req(&mut d, "bc"), "T05thread:1;replaylog:begin;");
}
