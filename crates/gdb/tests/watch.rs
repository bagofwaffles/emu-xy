//! Data watchpoints through the stub (`Z2` write, `Z3` read, `Z4` access; GDB manual, "Remote
//! Protocol", "Packets", `z type,addr,kind`; the stop replies' `watch:`, `rwatch:` and
//! `awatch:` fields, "Stop Reply Packets"), on the cores' own `Cpu::set_watches`, driven
//! by the scripted client against the `cpu-bf` interpreter running `gdb_walk`: `[P0] = R2` at
//! `i7` stores to DATA_BASE and `R3 = [P0]` at `brk` loads it. A watched access stops the core
//! after the instruction that made it, the pc at the next one (not executed), the reply naming
//! the first watched byte the access touched. Tests that need `bfin-elf-as` report themselves
//! skipped when the toolchain is not reachable.

#[path = "../../cpu-bf/tests/harness/mod.rs"]
mod harness;

mod common;

use bus::{CoreId, Machine, MemoryMap, SystemBus};
use common::{le_hex, Client};
use cpu_api::null::{NullCpu, Op};
use cpu_api::Cpu;
use cpu_bf::interp::Interp;
use gdb::packet::frame;
use gdb::regs;
use gdb::{CoreTarget, MachineTarget, Session};
use harness::{Program, RamBus, CODE_BASE, DATA_BASE, STACK_TOP};

const PC: usize = regs::PC;
const D: u32 = DATA_BASE;

fn walk() -> Option<(CoreTarget<Interp, RamBus>, Program)> {
    let (cpu, bus, prog) = harness::load("gdb_walk")?;
    Some((CoreTarget { cpu, bus }, prog))
}

/// Two cores of a `bus::Machine` on the same program (L1 data is per core).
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
        m.add_core(Box::new(cpu), bus, 400_000_000);
        prog = Some(p);
    }
    m.reset_devices();
    Some((MachineTarget::new(m), prog.unwrap()))
}

#[test]
fn watchpoints_stop_after_the_access() {
    let Some((mut t, prog)) = walk() else {
        return;
    };
    let mut c = Client::new();
    // a write watchpoint: the store at i7 stops the core before brk
    assert_eq!(c.req(&mut t, &format!("Z2,{D:x},4")), "OK");
    assert_eq!(c.req(&mut t, "c"), format!("T05thread:1;watch:{D:x};"));
    assert_eq!(c.reg32(&mut t, PC), prog.sym("brk"));
    assert_eq!(c.req(&mut t, "?"), format!("T05thread:1;watch:{D:x};"));
    assert_eq!(
        c.req(&mut t, &format!("m{D:x},4")),
        le_hex(0x1237),
        "the store ran"
    );
    assert_eq!(c.reg32(&mut t, 3), 0, "the load after it has not");
    // removed; a read watchpoint on the word's upper half: the load (a word from DATA_BASE)
    // touches it, and the address reported is the first watched byte, not the access's
    assert_eq!(c.req(&mut t, &format!("z2,{D:x},4")), "OK");
    assert_eq!(c.req(&mut t, &format!("Z3,{:x},2", D + 2)), "OK");
    assert_eq!(
        c.req(&mut t, "c"),
        format!("T05thread:1;rwatch:{:x};", D + 2)
    );
    assert_eq!(c.reg32(&mut t, PC), prog.sym("i9"));
    assert_eq!(c.reg32(&mut t, 3), 0x1237, "the load ran");
    // nothing else touches it: the run goes on to EMUEXCPT
    assert_eq!(c.req(&mut t, "c"), "T05thread:1;");
    assert_eq!(c.reg32(&mut t, PC), prog.sym("spin"));
}

#[test]
fn an_access_watchpoint_takes_both_and_detach_removes_it() {
    let Some((mut t, prog)) = walk() else {
        return;
    };
    let mut c = Client::new();
    assert_eq!(c.req(&mut t, &format!("Z4,{D:x},1")), "OK");
    assert_eq!(c.req(&mut t, "c"), format!("T05thread:1;awatch:{D:x};"));
    assert_eq!(c.reg32(&mut t, PC), prog.sym("brk"));
    assert_eq!(c.req(&mut t, "c"), format!("T05thread:1;awatch:{D:x};"));
    assert_eq!(c.reg32(&mut t, PC), prog.sym("i9"));
    assert_eq!(c.req(&mut t, "c"), "T05thread:1;");
    assert_eq!(c.stub.watchpoints().len(), 1);
    let (_, s) = c.raw(&mut t, &frame(b"D"));
    assert_eq!(s, Session::Detached);
    assert!(c.stub.watchpoints().is_empty());
    assert_eq!(
        t.cpu.take_watch_hit(),
        None,
        "the core holds no watchpoint and no hit"
    );
}

#[test]
fn a_step_reports_a_watched_access_and_a_write_wins_over_an_access() {
    let Some((mut t, prog)) = walk() else {
        return;
    };
    let mut c = Client::new();
    let i7 = prog.sym("i7");
    assert_eq!(c.req(&mut t, &format!("Z0,{i7:x},2")), "OK");
    assert_eq!(c.req(&mut t, "c"), "T05thread:1;swbreak:;");
    // a Z4 on the word and a Z2 on its top byte: the store is the Z2's
    assert_eq!(c.req(&mut t, &format!("Z4,{D:x},4")), "OK");
    assert_eq!(c.req(&mut t, &format!("Z2,{:x},1", D + 3)), "OK");
    assert_eq!(
        c.req(&mut t, "s"),
        format!("T05thread:1;watch:{:x};", D + 3)
    );
    assert_eq!(c.reg32(&mut t, PC), prog.sym("brk"));
    // the load is the Z4's; the step after it touches nothing
    assert_eq!(c.req(&mut t, "s"), format!("T05thread:1;awatch:{D:x};"));
    assert_eq!(c.req(&mut t, "s"), "T05thread:1;");
    assert_eq!(c.reg32(&mut t, PC), prog.sym("done"));

    // a continue that first steps off a breakpoint over a watched store reports the store
    let Some((mut t, prog)) = walk() else {
        return;
    };
    let mut c = Client::new();
    assert_eq!(c.req(&mut t, &format!("Z0,{i7:x},2")), "OK");
    assert_eq!(c.req(&mut t, "c"), "T05thread:1;swbreak:;");
    assert_eq!(c.req(&mut t, &format!("Z2,{D:x},4")), "OK");
    assert_eq!(c.req(&mut t, "c"), format!("T05thread:1;watch:{D:x};"));
    assert_eq!(c.reg32(&mut t, PC), prog.sym("brk"));
}

#[test]
fn watchpoint_limits_and_cores_without_them() {
    let mut cpu = Interp::new();
    cpu.reset(CODE_BASE);
    let mut t = CoreTarget {
        cpu,
        bus: RamBus::new(),
    };
    let mut c = Client::new();
    for k in 0..gdb::stub::WATCHPOINTS as u32 {
        assert_eq!(c.req(&mut t, &format!("Z2,{:x},4", 0x1000 + 8 * k)), "OK");
    }
    assert_eq!(c.req(&mut t, "Z2,9000,4"), "E28");
    assert_eq!(c.req(&mut t, "Z2,1000,4"), "OK", "re-inserting one is fine");
    assert_eq!(c.req(&mut t, "z2,1000,4"), "OK");
    assert_eq!(c.req(&mut t, "Z3,9000,4"), "OK");
    assert_eq!(c.req(&mut t, "z9,9000,4"), "", "no such type");
    // a core without watchpoints (`Cpu::set_watches` answers false): the empty reply, so GDB
    // uses its own
    let mut t = CoreTarget {
        cpu: NullCpu::new(vec![Op::Delay(10), Op::Jump(0)]),
        bus: RamBus::new(),
    };
    let mut c = Client::new();
    assert_eq!(c.req(&mut t, "Z2,1000,4"), "");
    assert!(c.stub.watchpoints().is_empty());
}

#[test]
fn watchpoints_on_both_cores_of_a_machine() {
    let Some((mut t, prog)) = machine() else {
        return;
    };
    let mut c = Client::new();
    // each core stores to its own DATA_BASE: core 1 has the first turn in the quantum
    assert_eq!(c.req(&mut t, &format!("Z2,{D:x},4")), "OK");
    assert_eq!(c.req(&mut t, "c"), format!("T05thread:1;watch:{D:x};"));
    assert_eq!(c.req(&mut t, "c"), format!("T05thread:2;watch:{D:x};"));
    assert_eq!(c.reg32(&mut t, PC), prog.sym("brk"));
    assert_eq!(c.req(&mut t, "qC"), "QC2", "the stopped thread is current");
}
