//! The stub driven by a scripted RSP client against the `cpu-bf` interpreter: framing and
//! acknowledgements, the queries GDB opens a session with, registers and memory, breakpoints,
//! single steps checked against the program's own labels, the interrupt byte, both cores of a
//! `bus::Machine` as threads, detach and kill. Tests that need `bfin-elf-as` report themselves
//! skipped when the toolchain is not reachable (the cpu-bf harness's rule).

#[path = "../../cpu-bf/tests/harness/mod.rs"]
mod harness;

mod common;

use bus::{CoreId, Machine, MemoryMap, SystemBus};
use common::{decode, le_hex, Client};
use cpu_api::{Budget, Bus, Cpu, Exit, HaltReason, Hooks, Ivg, Regs, TrapSlot, Traps};
use cpu_bf::interp::Interp;
use gdb::packet::{frame, Event};
use gdb::regs;
use gdb::{CoreTarget, MachineTarget, Session, Target};
use harness::{Program, RamBus, CODE_BASE, DATA_BASE, STACK_TOP};

/// GDB register number of the PC (0x36).
const PC: usize = regs::PC;

fn walk() -> Option<(CoreTarget<Interp, RamBus>, Program)> {
    let (cpu, bus, prog) = harness::load("gdb_walk")?;
    Some((CoreTarget { cpu, bus }, prog))
}

/// A target that needs no program: an interpreter on an empty test bus.
fn bare() -> CoreTarget<Interp, RamBus> {
    let mut cpu = Interp::new();
    cpu.reset(CODE_BASE);
    CoreTarget {
        cpu,
        bus: RamBus::new(),
    }
}

#[test]
fn framing_acks_retransmit_and_no_ack_mode() {
    let mut t = bare();
    let mut c = Client::new();
    // A bad checksum is refused with `-` and nothing else.
    let (out, _) = c.raw(&mut t, b"$g#00");
    assert_eq!(out, b"-");
    // A good one is acknowledged and answered; `-` asks for the same reply again.
    let (out, _) = c.raw(&mut t, &frame(b"qC"));
    assert_eq!(out, [b"+".as_slice(), &frame(b"QC1")].concat());
    let (out, _) = c.raw(&mut t, b"-");
    assert_eq!(out, frame(b"QC1"));
    // Unknown packets get the empty reply.
    assert_eq!(c.req(&mut t, "qNoSuchThing"), "");
    assert_eq!(c.req(&mut t, "Z5,11a00000,4"), "", "no such type");
    // After QStartNoAckMode the stub sends no more `+`.
    assert_eq!(c.req(&mut t, "QStartNoAckMode"), "OK");
    let (out, _) = c.raw(&mut t, &frame(b"qAttached"));
    assert_eq!(out, frame(b"1"));
}

#[test]
fn opening_queries_threads_and_target_description() {
    let mut t = bare();
    let mut c = Client::new();
    let sup = c.req(
        &mut t,
        "qSupported:multiprocess+;swbreak+;hwbreak+;xmlRegisters=i386",
    );
    for f in [
        "PacketSize=1000",
        "qXfer:features:read+",
        "swbreak+",
        "hwbreak+",
    ] {
        assert!(sup.split(';').any(|x| x == f), "{f} in {sup}");
    }
    // The `g` reply (55 registers, two of 8 bytes) fits the advertised packet size.
    assert!(c.req(&mut t, "g").len() < 0x1000);
    assert_eq!(c.req(&mut t, "?"), "T05thread:1;");
    assert_eq!(c.req(&mut t, "qfThreadInfo"), "m1");
    assert_eq!(c.req(&mut t, "qsThreadInfo"), "l");
    assert_eq!(c.req(&mut t, "qC"), "QC1");
    assert_eq!(c.req(&mut t, "T1"), "OK");
    assert_eq!(c.req(&mut t, "T2"), "E01");
    assert_eq!(c.req(&mut t, "Hg2"), "E01");
    assert_eq!(c.req(&mut t, "vCont?"), "vCont;c;C;s;S");
    // The description in small chunks, reassembled: `m` while more follows, `l` at the end.
    let mut xml = String::new();
    loop {
        let r = c.req(
            &mut t,
            &format!("qXfer:features:read:target.xml:{:x},40", xml.len()),
        );
        let (kind, data) = r.split_at(1);
        xml.push_str(data);
        if kind == "l" {
            break;
        }
        assert_eq!(kind, "m");
        assert_eq!(data.len(), 0x40);
    }
    assert_eq!(xml, regs::target_xml());
    // Names in `cpu_api::Regs` order, numbered from 0.
    let names: Vec<&str> = xml
        .split("<reg name=\"")
        .skip(1)
        .map(|s| s.split('"').next().unwrap())
        .collect();
    assert_eq!(names, regs::NAMES);
    assert_eq!(c.req(&mut t, "qXfer:features:read:other.xml:0,40"), "E00");
}

#[test]
fn registers_read_and_write() {
    let mut t = bare();
    t.cpu.regs_mut().r[5] = 0xdead_beef;
    t.cpu.regs_mut().a1 = 0xab_1234_5678;
    let mut c = Client::new();
    let g = c.req(&mut t, "g");
    assert_eq!(g.len(), (53 * 4 + 2 * 8) * 2);
    assert_eq!(&g[5 * 8..6 * 8], le_hex(0xdead_beef));
    assert_eq!(c.reg32(&mut t, PC), CODE_BASE);
    // `P` on the PC and on a 40-bit accumulator (writes keep 40 bits).
    assert_eq!(
        c.req(&mut t, &format!("P{PC:x}={}", le_hex(0x11a0_0010))),
        "OK"
    );
    assert_eq!(t.cpu.regs().pc, 0x11a0_0010);
    assert_eq!(c.req(&mut t, "P21=ffffffffffffffff"), "OK");
    assert_eq!(t.cpu.regs().a0, (1 << 40) - 1);
    assert_eq!(c.req(&mut t, "p22"), "78563412ab000000");
    assert_eq!(c.req(&mut t, "P0=00"), "E01", "wrong size");
    assert_eq!(c.req(&mut t, "p37"), "E01", "no register 55");
    // `G` writes everything back; a changed R7 shows in the core.
    let mut r = Regs::reset(CODE_BASE);
    r.r[7] = 0x0102_0304;
    r.lc[1] = 9;
    let g2 = gdb::packet::to_hex(&regs::all(&r));
    assert_eq!(c.req(&mut t, &format!("G{g2}")), "OK");
    assert_eq!(*t.cpu.regs(), r);
    assert_eq!(c.req(&mut t, &format!("G{}", &g2[2..])), "E01");
}

#[test]
fn memory_through_the_bus() {
    let Some((mut t, prog)) = walk() else {
        return;
    };
    let mut c = Client::new();
    // The program's own bytes, read with mixed alignment.
    let m = c.req(&mut t, &format!("m{:x},7", CODE_BASE + 1));
    assert_eq!(m, gdb::packet::to_hex(&prog.bytes[1..8]));
    // A write lands in the bus's memory, unaligned and spanning widths.
    assert_eq!(
        c.req(&mut t, &format!("M{:x},5:0102030405", DATA_BASE + 3)),
        "OK"
    );
    assert_eq!(t.bus.read_u8(DATA_BASE + 3), 1);
    assert_eq!(t.bus.read_u32(DATA_BASE + 4), 0x0504_0302);
    assert_eq!(
        c.req(&mut t, &format!("m{:x},5", DATA_BASE + 3)),
        "0102030405"
    );
    assert_eq!(
        c.req(&mut t, &format!("M{:x},2:01", DATA_BASE)),
        "E01",
        "length mismatch"
    );
    // A refused address: an error when nothing could be read, a short read otherwise.
    t.bus.fail_from = Some(DATA_BASE + 0x100);
    assert_eq!(c.req(&mut t, &format!("m{:x},4", DATA_BASE + 0x100)), "E14");
    assert_eq!(
        c.req(&mut t, &format!("m{:x},8", DATA_BASE + 0xfc)),
        "00000000"
    );
    assert_eq!(
        c.req(&mut t, &format!("M{:x},4:00000000", DATA_BASE + 0x100)),
        "E14"
    );
}

#[test]
fn break_continue_read_write_and_finish() {
    let Some((mut t, prog)) = walk() else {
        return;
    };
    let brk = prog.sym("brk");
    let mut c = Client::new();
    let before = c.req(&mut t, &format!("m{brk:x},2"));
    assert_eq!(c.req(&mut t, &format!("Z0,{brk:x},2")), "OK");
    // A breakpoint does not patch memory.
    assert_eq!(c.req(&mut t, &format!("m{brk:x},2")), before);
    assert_eq!(c.req(&mut t, "c"), "T05thread:1;swbreak:;");
    assert_eq!(c.reg32(&mut t, PC), brk);
    assert_eq!(
        t.cpu.traps(TrapSlot::Debug),
        &Traps::addrs([brk]),
        "a stop leaves the breakpoint armed"
    );
    assert_eq!(c.reg32(&mut t, 2), 3 + 0x1234, "R2 = R0 + R1 ran");
    assert_eq!(c.req(&mut t, "?"), "T05thread:1;swbreak:;");
    // The store before the breakpoint is visible; change the value the next load reads.
    assert_eq!(c.req(&mut t, &format!("m{DATA_BASE:x},4")), le_hex(0x1237));
    assert_eq!(
        c.req(&mut t, &format!("M{DATA_BASE:x},4:{}", le_hex(41))),
        "OK"
    );
    // Continue from the breakpoint (stepped over, not reported again) to EMUEXCPT.
    assert_eq!(c.req(&mut t, "c"), "T05thread:1;");
    // The interpreter halts with the PC past the 16-bit EMUEXCPT (`spin` follows it).
    assert_eq!(c.reg32(&mut t, PC), prog.sym("spin"));
    assert_eq!(
        c.reg32(&mut t, 3),
        42,
        "R3 = [P0] + 1 saw the written value"
    );
    assert_eq!(
        t.cpu.traps(TrapSlot::Debug),
        &Traps::addrs([brk]),
        "stepping over it put it back"
    );
    assert_eq!(c.req(&mut t, &format!("z0,{brk:x},2")), "OK");
    assert!(c.stub.sw_breakpoints().is_empty());
    assert!(
        t.cpu.traps(TrapSlot::Debug).is_empty(),
        "z0 disarms at once"
    );
}

#[test]
fn step_five_instructions() {
    let Some((mut t, prog)) = walk() else {
        return;
    };
    let mut c = Client::new();
    assert_eq!(c.reg32(&mut t, PC), prog.sym("i0"));
    // `s`, `vCont;s:1`, `vCont;s:1;c` (the step wins), `s`, `vCont;s`: PCs from the labels
    // (i1 is 32-bit, i3 a taken short jump over `skipped`).
    let script = ["s", "vCont;s:1", "vCont;s:1;c", "s", "vCont;s"];
    let want = ["i1", "i2", "i3", "over", "i5"];
    for (cmd, label) in script.iter().zip(want) {
        assert_eq!(c.req(&mut t, cmd), "T05thread:1;", "{cmd}");
        assert_eq!(c.reg32(&mut t, PC), prog.sym(label), "after {cmd}");
    }
    assert_eq!(
        prog.sym("i2") - prog.sym("i1"),
        4,
        "a 32-bit instruction was stepped"
    );
    assert_eq!(prog.sym("over"), prog.sym("i4"));
    assert_eq!(c.reg32(&mut t, 0), 3);
    // `s addr` resumes at addr.
    assert_eq!(
        c.req(&mut t, &format!("s{:x}", prog.sym("i0"))),
        "T05thread:1;"
    );
    assert_eq!(c.reg32(&mut t, PC), prog.sym("i1"));
}

#[test]
fn hardware_breakpoints_trap_exactly() {
    let Some((t, prog)) = walk() else {
        return;
    };
    let mut t = CoreTarget {
        cpu: Counted(t.cpu, 0),
        bus: t.bus,
    };
    let mut c = Client::new();
    // Z1 at i2 and Z0 at done: only those two addresses trap; the five instructions between
    // run inside the continue's one `run` call.
    let (i2, done) = (prog.sym("i2"), prog.sym("done"));
    assert_eq!(c.req(&mut t, &format!("Z1,{i2:x},2")), "OK");
    assert_eq!(c.req(&mut t, &format!("Z0,{done:x},2")), "OK");
    assert_eq!(t.cpu.traps(TrapSlot::Debug), &Traps::addrs([i2, done]));
    assert_eq!(c.req(&mut t, "c"), "T05thread:1;hwbreak:;");
    assert_eq!(c.reg32(&mut t, PC), i2);
    let runs = t.cpu.1;
    assert_eq!(c.req(&mut t, "vCont;c"), "T05thread:1;swbreak:;");
    assert_eq!(c.reg32(&mut t, PC), done);
    assert_eq!(c.reg32(&mut t, 3), 0x1238);
    assert_eq!(t.cpu.1 - runs, 2, "one step off i2, one run to done");
    // Six instruction watchpoints (PRM p. 9-1), no more.
    let mut c = Client::new();
    for k in 0..6 {
        assert_eq!(c.req(&mut t, &format!("Z1,{:x},2", 0x100 + 2 * k)), "OK");
    }
    assert_eq!(c.req(&mut t, "Z1,200,2"), "E28");
    assert_eq!(c.req(&mut t, "Z1,100,2"), "OK", "re-inserting one is fine");
    assert_eq!(c.req(&mut t, "z1,100,2"), "OK");
    assert_eq!(c.req(&mut t, "Z1,200,2"), "OK");
}

#[test]
fn interrupt_stops_a_spinning_core() {
    let Some((mut t, prog)) = walk() else {
        return;
    };
    let mut c = Client::new();
    let spin = prog.sym("spin");
    assert_eq!(
        c.req_then(&mut t, &format!("c{spin:x}"), &[0x03]),
        "T02thread:1;"
    );
    assert_eq!(c.reg32(&mut t, PC), spin);
}

/// The interpreter with its trap slots hidden, so the stub falls back to single steps.
struct NoTrap(Interp);

impl Cpu for NoTrap {
    fn reset(&mut self, entry: u32) {
        self.0.reset(entry)
    }
    fn run(&mut self, bus: &mut dyn Bus, budget: Budget) -> (u64, Exit) {
        self.0.run(bus, budget)
    }
    fn raise(&mut self, ivg: Ivg) {
        self.0.raise(ivg)
    }
    fn lower(&mut self, ivg: Ivg) {
        self.0.lower(ivg)
    }
    fn regs(&self) -> &Regs {
        self.0.regs()
    }
    fn regs_mut(&mut self) -> &mut Regs {
        self.0.regs_mut()
    }
    fn cycles(&self) -> u64 {
        self.0.cycles()
    }
    fn advance_idle(&mut self, cycles: u64) {
        self.0.advance_idle(cycles)
    }
    fn snapshot(&self, w: &mut dyn std::io::Write) -> std::io::Result<()> {
        self.0.snapshot(w)
    }
    fn restore(&mut self, r: &mut dyn std::io::Read) -> std::io::Result<()> {
        self.0.restore(r)
    }
    fn set_hooks(&mut self, hooks: Hooks) {
        self.0.set_hooks(hooks)
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

/// The interpreter with its trap slots, counting its `run` calls.
struct Counted(Interp, u64);

impl Cpu for Counted {
    fn reset(&mut self, entry: u32) {
        self.0.reset(entry)
    }
    fn run(&mut self, bus: &mut dyn Bus, budget: Budget) -> (u64, Exit) {
        self.1 += 1;
        self.0.run(bus, budget)
    }
    fn raise(&mut self, ivg: Ivg) {
        self.0.raise(ivg)
    }
    fn lower(&mut self, ivg: Ivg) {
        self.0.lower(ivg)
    }
    fn regs(&self) -> &Regs {
        self.0.regs()
    }
    fn regs_mut(&mut self) -> &mut Regs {
        self.0.regs_mut()
    }
    fn cycles(&self) -> u64 {
        self.0.cycles()
    }
    fn advance_idle(&mut self, cycles: u64) {
        self.0.advance_idle(cycles)
    }
    fn snapshot(&self, w: &mut dyn std::io::Write) -> std::io::Result<()> {
        self.0.snapshot(w)
    }
    fn restore(&mut self, r: &mut dyn std::io::Read) -> std::io::Result<()> {
        self.0.restore(r)
    }
    fn set_hooks(&mut self, hooks: Hooks) {
        self.0.set_hooks(hooks)
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
    fn set_traps(&mut self, slot: TrapSlot, traps: Traps) -> bool {
        self.0.set_traps(slot, traps)
    }
    fn traps(&self, slot: TrapSlot) -> &Traps {
        self.0.traps(slot)
    }
    fn instructions(&self) -> Option<u64> {
        Cpu::instructions(&self.0)
    }
}

#[test]
fn a_loop_between_breakpoints_runs_in_one_call() {
    let Some((cpu, bus, prog)) = harness::load("gdb_loop") else {
        return;
    };
    let mut t = CoreTarget {
        cpu: Counted(cpu, 0),
        bus,
    };
    let mut c = Client::new();
    let (first, last) = (prog.sym("first"), prog.sym("last"));
    assert_eq!(c.req(&mut t, &format!("Z0,{first:x},2")), "OK");
    assert_eq!(c.req(&mut t, &format!("Z1,{last:x},2")), "OK");
    assert_eq!(c.req(&mut t, "c"), "T05thread:1;swbreak:;");
    assert_eq!(c.reg32(&mut t, PC), first);
    assert_eq!(t.cpu.1, 1);
    // From `first`: one step off it, then the 40 loop instructions and the stop at `last`
    // in one `run`. A bounding range would have trapped at each of them.
    assert_eq!(c.req(&mut t, "c"), "T05thread:1;hwbreak:;");
    assert_eq!(c.reg32(&mut t, PC), last);
    assert_eq!(c.reg32(&mut t, 0), 10);
    assert_eq!(t.cpu.1, 3);
    assert_eq!(t.cpu.traps(TrapSlot::Debug), &Traps::addrs([first, last]));
    let (out, s) = c.raw(&mut t, &frame(b"D"));
    assert_eq!(s, Session::Detached);
    assert_eq!(
        decode(&out),
        vec![Event::Ack, Event::Packet(b"OK".to_vec())]
    );
    assert!(
        t.cpu.traps(TrapSlot::Debug).is_empty(),
        "D empties the slot"
    );
}

#[test]
fn breakpoints_without_trap_slots() {
    let Some((t, prog)) = walk() else {
        return;
    };
    let mut t = CoreTarget {
        cpu: NoTrap(t.cpu),
        bus: t.bus,
    };
    let mut c = Client::new();
    assert_eq!(c.req(&mut t, &format!("Z0,{:x},2", prog.sym("brk"))), "OK");
    assert_eq!(c.req(&mut t, "c"), "T05thread:1;swbreak:;");
    assert_eq!(c.reg32(&mut t, PC), prog.sym("brk"));
    assert_eq!(c.req(&mut t, "c"), "T05thread:1;");
    assert_eq!(
        t.cpu.0.run(&mut t.bus, Budget::ONE_INSTRUCTION).1,
        Exit::Halt(HaltReason::Emulation)
    );
}

#[test]
fn detach_and_kill_end_the_session() {
    let Some((mut t, prog)) = walk() else {
        return;
    };
    let mut c = Client::new();
    assert_eq!(c.req(&mut t, &format!("Z0,{:x},2", prog.sym("brk"))), "OK");
    assert_eq!(c.req(&mut t, "c"), "T05thread:1;swbreak:;");
    assert_eq!(c.req(&mut t, &format!("Z0,{:x},2", prog.sym("i9"))), "OK");
    let (out, s) = c.raw(&mut t, &frame(b"D"));
    assert_eq!(s, Session::Detached);
    assert_eq!(
        decode(&out),
        vec![Event::Ack, Event::Packet(b"OK".to_vec())]
    );
    // No trap is left armed: the core runs to its end on its own.
    assert!(t.cpu.traps(TrapSlot::Debug).is_empty());
    let (_, exit) = t.cpu.run(&mut t.bus, Budget::instructions(100));
    assert_eq!(exit, Exit::Halt(HaltReason::Emulation));
    let mut t = bare();
    let mut c = Client::new();
    let (out, s) = c.raw(&mut t, &frame(b"k"));
    assert_eq!((out, s), (b"+".to_vec(), Session::Killed));
}

/// Two cores of a `bus::Machine` on the same program, told apart by R7.
fn machine() -> Option<(MachineTarget, Program)> {
    let mut m = Machine::new(1_000);
    let mut prog = None;
    for id in 0..2u8 {
        let p = match harness::assemble("gdb_walk") {
            Ok(p) => p,
            Err(e) => {
                eprintln!("SKIPPED: {e}");
                return None;
            }
        };
        let mut bus = SystemBus::new(CoreId(id), MemoryMap::bf703_with_ddr(0x1000));
        bus.load(CODE_BASE, &p.bytes).expect("load");
        let mut cpu = Interp::new();
        cpu.reset(CODE_BASE);
        cpu.regs_mut().sp = STACK_TOP;
        cpu.regs_mut().r[7] = 0x1111 * (u32::from(id) + 1);
        m.add_core(Box::new(cpu), bus, 400_000_000);
        prog = Some(p);
    }
    m.reset_devices();
    Some((MachineTarget::new(m), prog.unwrap()))
}

#[test]
fn two_cores_as_threads() {
    let Some((mut t, prog)) = machine() else {
        return;
    };
    let mut c = Client::new();
    assert_eq!(c.req(&mut t, "qfThreadInfo"), "m1,2");
    assert_eq!(c.req(&mut t, "T2"), "OK");
    assert_eq!(
        c.req(&mut t, "qThreadExtraInfo,2"),
        gdb::packet::to_hex(b"core 1")
    );
    // Hg selects whose registers `p`/`g` show.
    assert_eq!(c.reg32(&mut t, 7), 0x1111);
    assert_eq!(c.req(&mut t, "Hg2"), "OK");
    assert_eq!(c.reg32(&mut t, 7), 0x2222);
    assert_eq!(c.req(&mut t, "qC"), "QC2");
    // A breakpoint both cores reach: core 1 runs first in a quantum and stops first; the
    // next continue steps it over and core 2 stops there; then core 1's EMUEXCPT, reached in
    // the same quantum, is reported.
    let brk = prog.sym("brk");
    assert_eq!(c.req(&mut t, "Hc-1"), "OK");
    assert_eq!(c.req(&mut t, &format!("Z0,{brk:x},2")), "OK");
    assert_eq!(c.req(&mut t, "c"), "T05thread:1;swbreak:;");
    assert_eq!(c.reg32(&mut t, PC), brk);
    assert_eq!(c.req(&mut t, "c"), "T05thread:2;swbreak:;");
    assert_eq!(
        c.req(&mut t, "qC"),
        "QC2",
        "the stopped thread becomes current"
    );
    assert_eq!(c.reg32(&mut t, PC), brk);
    // Memory per core: each core's own store.
    assert_eq!(c.req(&mut t, &format!("m{DATA_BASE:x},4")), le_hex(0x1237));
    assert_eq!(c.req(&mut t, "c"), "T05thread:1;");
    assert_eq!(c.req(&mut t, "Hg1"), "OK");
    assert_eq!(c.reg32(&mut t, PC), prog.sym("spin"));
}

#[test]
fn a_step_lets_the_other_core_take_its_turn() {
    let Some((mut t, prog)) = machine() else {
        return;
    };
    let mut c = Client::new();
    // GDB's `scheduler-locking off`: a step of core 2 at the start of a quantum runs core 1's
    // turn first (here to its EMUEXCPT, reported at the next continue), then core 2's one
    // instruction.
    assert_eq!(c.req(&mut t, "vCont;s:2"), "T05thread:2;");
    assert_eq!(c.reg32(&mut t, PC), prog.sym("i1"));
    assert_eq!(c.req(&mut t, "Hc2"), "OK");
    assert_eq!(c.req(&mut t, "s"), "T05thread:2;");
    assert_eq!(c.reg32(&mut t, PC), prog.sym("i2"));
    assert_eq!(c.req(&mut t, "Hg1"), "OK");
    assert_eq!(c.reg32(&mut t, PC), prog.sym("spin"));
    assert_eq!(c.req(&mut t, "Hc-1"), "OK");
    assert_eq!(c.req(&mut t, "c"), "T05thread:1;");
    // A core sitting on a breakpoint does not hold up another core's step: its address is
    // lifted while core 2 steps (core 1 finishes its turn meanwhile) and put back.
    let Some((mut t, prog)) = machine() else {
        return;
    };
    let mut c = Client::new();
    let brk = prog.sym("brk");
    assert_eq!(c.req(&mut t, &format!("Z0,{brk:x},2")), "OK");
    assert_eq!(c.req(&mut t, "c"), "T05thread:1;swbreak:;");
    assert_eq!(c.req(&mut t, "vCont;s:2"), "T05thread:2;");
    assert_eq!(c.reg32(&mut t, PC), prog.sym("i1"));
    for th in 0..2 {
        assert_eq!(t.cpu(th).traps(TrapSlot::Debug), &Traps::addrs([brk]));
    }
    assert_eq!(c.req(&mut t, "Hg1"), "OK");
    assert_eq!(c.reg32(&mut t, PC), prog.sym("spin"));
}

/// A target that runs backward (the window's `--rewind`): `qSupported` offers it, `bc`
/// arms the stub's breakpoints first and reports where it went back to as a breakpoint stop,
/// `bs` as a step, the beginning of the history as `replaylog:begin`. A target that does not
/// (the default) gets the empty reply.
#[test]
fn reverse_packets_reach_a_target_that_runs_backward() {
    struct Back {
        inner: CoreTarget<Interp, RamBus>,
        armed: Vec<u32>,
        at_begin: bool,
    }
    impl Target for Back {
        fn threads(&self) -> usize {
            1
        }
        fn cpu(&self, t: usize) -> &dyn Cpu {
            self.inner.cpu(t)
        }
        fn cpu_mut(&mut self, t: usize) -> &mut dyn Cpu {
            self.inner.cpu_mut(t)
        }
        fn read(&mut self, t: usize, a: u32, w: cpu_api::Width) -> Result<u64, cpu_api::BusFault> {
            self.inner.read(t, a, w)
        }
        fn write(
            &mut self,
            t: usize,
            a: u32,
            w: cpu_api::Width,
            v: u64,
        ) -> Result<(), cpu_api::BusFault> {
            self.inner.write(t, a, w, v)
        }
        fn step(&mut self, t: usize) -> gdb::Resumed {
            self.inner.step(t)
        }
        fn resume(&mut self) -> gdb::Resumed {
            self.inner.resume()
        }
        fn set_breakpoints(&mut self, addrs: &[u32]) -> bool {
            self.armed = addrs.to_vec();
            true
        }
        fn reverses(&self) -> bool {
            true
        }
        fn reverse_continue(&mut self) -> Option<gdb::Reversed> {
            Some(match (self.at_begin, self.armed.first()) {
                (false, Some(&a)) => {
                    self.inner.cpu.regs_mut().pc = a;
                    gdb::Reversed::Stopped {
                        thread: 0,
                        exit: Exit::Breakpoint(a),
                    }
                }
                _ => gdb::Reversed::Begin,
            })
        }
        fn reverse_step(&mut self, t: usize) -> Option<gdb::Reversed> {
            self.inner.cpu.regs_mut().pc -= 2;
            Some(gdb::Reversed::Stopped {
                thread: t,
                exit: Exit::Budget,
            })
        }
    }
    let mut t = Back {
        inner: bare(),
        armed: Vec::new(),
        at_begin: false,
    };
    let mut c = Client::new();
    assert!(c
        .req(&mut t, "qSupported:swbreak+")
        .ends_with(";ReverseContinue+;ReverseStep+"));
    let bp = CODE_BASE + 0x10;
    assert_eq!(c.req(&mut t, &format!("Z0,{bp:x},2")), "OK");
    assert_eq!(c.req(&mut t, "bc"), "T05thread:1;swbreak:;");
    assert_eq!(t.armed, [bp], "armed before going back");
    assert_eq!(c.req(&mut t, "bs"), "T05thread:1;");
    assert_eq!(t.inner.cpu.regs().pc, bp - 2);
    t.at_begin = true;
    assert_eq!(c.req(&mut t, "bc"), "T05thread:1;replaylog:begin;");
    assert_eq!(c.req(&mut t, "?"), "T05thread:1;replaylog:begin;");
    assert_eq!(c.req(&mut t, "bx"), "");
    // the default: not offered
    let mut plain = bare();
    assert!(!c.req(&mut plain, "qSupported").contains("Reverse"));
    assert_eq!(c.req(&mut plain, "bc"), "");
    assert_eq!(c.req(&mut plain, "bs"), "");
}

/// GNU GDB (its own `qSupported`, as version 18.1 sends it) gets the registers its `bfin`
/// architecture has, in its numbering: it reads no description of them and refuses a `g` of
/// another size. A client that announces none of GDB's own features keeps the full layout.
#[test]
fn gnu_gdb_gets_its_own_register_layout() {
    let mut t = bare();
    let r = t.cpu.regs_mut();
    (r.i[0], r.usp, r.b[1], r.l[2], r.a0) = (1, 2, 3, 4, 0xff_8000_0005);
    let mut c = Client::new();
    c.req(
        &mut t,
        "qSupported:multiprocess+;swbreak+;hwbreak+;qRelocInsn+;fork-events+;vfork-events+;\
         exec-events+;vContSupported+;QThreadEvents+;QThreadOptions+;no-resumed+;\
         memory-tagging+;single-inf-arg+;xmlRegisters=i386;error-message+;multi-wp-addr+",
    );
    let xml = c.req(&mut t, "qXfer:features:read:target.xml:0,ffb");
    assert!(xml.contains("<architecture>bfin</architecture>") && !xml.contains("<reg "));
    let g = c.req(&mut t, "g");
    assert_eq!(g.len(), 2 * 216, "54 registers of 4 bytes");
    let at = |n: usize| &g[8 * n..8 * n + 8];
    assert_eq!(at(regs::GNU_PC), le_hex(CODE_BASE));
    for (n, v) in [
        (16, 1),
        (46, 2),
        (25, 3),
        (30, 4),
        (32, u32::MAX),
        (33, 0x8000_0005),
    ] {
        assert_eq!(at(n), le_hex(v), "{}", regs::GNU_NAMES[n]);
        assert_eq!(c.reg32(&mut t, n), v);
    }
    let to = CODE_BASE + 8;
    assert_eq!(c.req(&mut t, &format!("P35={}", le_hex(to))), "OK");
    assert_eq!(t.cpu.regs().pc, to);
    assert_eq!(c.req(&mut t, &format!("G{g}")), "OK");
    assert_eq!(t.cpu.regs().pc, CODE_BASE);
    assert_eq!(c.req(&mut t, "p36"), "E01");
    // another client: the full layout again
    c.req(&mut t, "qSupported:swbreak+");
    assert_eq!(c.req(&mut t, "g").len(), 2 * regs::all(t.cpu.regs()).len());
    assert_eq!(c.reg32(&mut t, PC), CODE_BASE);
}
