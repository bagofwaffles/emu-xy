//! Determinism properties (`CONTRIBUTING.md`): two runs of the same program from the same
//! state are identical in registers, memory and bus traffic; a snapshot taken mid-run restores
//! into a fresh core that finishes identically; restore then snapshot is the identity; hooks
//! do not change the run.
mod harness;

use std::cell::Cell;
use std::rc::Rc;

use cpu_api::{Budget, Cpu, Exit, Hooks};
use cpu_bf::interp::Interp;
use harness::*;

const PROGRAMS: &[&str] = &["alu_dag", "bundle", "cec", "exc", "loop_shared", "mmr"];

fn finish(cpu: &mut Interp, bus: &mut RamBus) -> Exit {
    let (_, exit) = cpu.run(bus, Budget::instructions(100_000));
    exit
}

fn state(cpu: &Interp, bus: &RamBus) -> (Vec<u8>, Vec<u8>, Vec<BusAccess>) {
    let mut s = Vec::new();
    cpu.snapshot(&mut s).unwrap();
    (s, bus.data.to_vec(), bus.log.clone())
}

#[test]
fn two_runs_are_identical() {
    for name in PROGRAMS {
        let Some((mut a, mut ba, _)) = load(name) else {
            return;
        };
        let (mut b, mut bb, _) = load(name).unwrap();
        ba.fail_from = Some(0x2fff_0000);
        bb.fail_from = Some(0x2fff_0000);
        let ea = finish(&mut a, &mut ba);
        let eb = finish(&mut b, &mut bb);
        assert_eq!(ea, eb, "{name}");
        assert_eq!(state(&a, &ba), state(&b, &bb), "{name}");
    }
}

#[test]
fn snapshot_mid_run_restores_and_finishes_identically() {
    for name in PROGRAMS {
        let Some((mut a, mut ba, _)) = load(name) else {
            return;
        };
        ba.fail_from = Some(0x2fff_0000);
        let (n, first) = a.run(&mut ba, Budget::instructions(23));
        if first != Exit::Budget {
            continue;
        }
        assert_eq!(n, 23);
        let mut snap = Vec::new();
        a.snapshot(&mut snap).unwrap();
        let mut b = Interp::new();
        b.restore(&mut snap.as_slice()).unwrap();
        let mut again = Vec::new();
        b.snapshot(&mut again).unwrap();
        assert_eq!(again, snap, "{name}: restore then snapshot is the identity");
        let mut bb = RamBus::new();
        bb.code.copy_from_slice(&ba.code);
        bb.data.copy_from_slice(&ba.data);
        bb.l2.copy_from_slice(&ba.l2);
        bb.values = ba.values.clone();
        bb.fail_from = ba.fail_from;
        let ea = finish(&mut a, &mut ba);
        let eb = finish(&mut b, &mut bb);
        assert_eq!(ea, eb, "{name}");
        let (sa, ma, _) = state(&a, &ba);
        let (sb, mb, _) = state(&b, &bb);
        assert_eq!(sa, sb, "{name}: core state");
        assert_eq!(ma, mb, "{name}: memory");
    }
}

#[test]
fn hooks_observe_without_changing_the_run() {
    let Some((mut a, mut ba, _)) = load("cec") else {
        return;
    };
    let (mut b, mut bb, _) = load("cec").unwrap();
    let insns = Rc::new(Cell::new(0u64));
    let blocks = Rc::new(Cell::new(0u64));
    let mems = Rc::new(Cell::new(0u64));
    let mmrs = Rc::new(Cell::new(0u64));
    let (i, bl, me, mm) = (insns.clone(), blocks.clone(), mems.clone(), mmrs.clone());
    b.set_hooks(Hooks {
        insn: Some(Box::new(move |_| i.set(i.get() + 1))),
        step: None,
        block: Some(Box::new(move |_| bl.set(bl.get() + 1))),
        mem: Some(Box::new(move |_| me.set(me.get() + 1))),
        mmr: Some(Box::new(move |_| mm.set(mm.get() + 1))),
        func_entry: None,
        func_entry_repeat: None,
    });
    let ea = finish(&mut a, &mut ba);
    let eb = finish(&mut b, &mut bb);
    assert_eq!(ea, eb);
    assert_eq!(a.regs(), b.regs());
    assert_eq!(ba.data, bb.data);
    assert!(insns.get() > 10 && blocks.get() > 3 && mems.get() > 10);
    assert!(
        mmrs.get() >= 7,
        "the core-served MMR accesses reached the hook"
    );
}
