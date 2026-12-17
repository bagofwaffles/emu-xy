//! The step controller (`Cpu::set_step_controller`, "Step control" in `docs/interpreter.md`):
//! one call before every instruction with how the core arrived there, a stop that executes
//! nothing and resumes as `Resumed`, the controller's CYCLES value seen by a read, the guest's
//! CYCLES write reported once, an event taken after the call for the instruction it interrupts,
//! RTI's target reported as `Other`, IDLE returning without a wait, an exception taken at once;
//! and the translator tier giving the same calls.
mod harness;

use std::cell::RefCell;
use std::rc::Rc;

use cpu_api::{Budget, Cpu, Exit, HaltReason, StepAction, StepController, StepInfo, StepKind};
use harness::*;

const CTL_CYCLES: u64 = 0x1_0000_1234;

struct Recorder {
    seen: Rc<RefCell<Vec<StepInfo>>>,
    stop_at: u32,
    stopped: bool,
}

impl StepController for Recorder {
    fn before(&mut self, step: &StepInfo) -> StepAction {
        self.seen.borrow_mut().push(*step);
        let mut a = StepAction::default();
        if step.reads_cycles {
            a.cycles = Some(CTL_CYCLES);
        }
        if step.pc == self.stop_at && !self.stopped {
            self.stopped = true;
            a.stop = true;
        }
        a
    }
}

/// Run to the program's end, re-entering after each stop and IDLE; returns the calls and exits.
fn drive(
    cpu: &mut dyn Cpu,
    bus: &mut RamBus,
    prog: &harness::Program,
) -> (Vec<StepInfo>, Vec<Exit>) {
    let seen = Rc::new(RefCell::new(Vec::new()));
    assert!(cpu.set_step_controller(Some(Box::new(Recorder {
        seen: seen.clone(),
        stop_at: prog.sym("after_set"),
        stopped: false,
    }))));
    let mut exits = Vec::new();
    for _ in 0..10 {
        let (_, exit) = cpu.run(bus, Budget::instructions(1000));
        exits.push(exit);
        if exit == Exit::Halt(HaltReason::Emulation) {
            break;
        }
    }
    let v = seen.borrow().clone();
    (v, exits)
}

fn find(seen: &[StepInfo], pc: u32) -> Vec<StepInfo> {
    seen.iter().copied().filter(|s| s.pc == pc).collect()
}

#[test]
fn step_controller_calls_and_effects() {
    let Some((mut cpu, mut bus, prog)) = load("step") else {
        return;
    };
    let (seen, exits) = drive(&mut cpu, &mut bus, &prog);
    let s = |n: &str| prog.sym(n);
    assert_eq!(
        exits,
        vec![
            Exit::Breakpoint(s("after_set")),
            Exit::Idle,
            Exit::Halt(HaltReason::Emulation)
        ]
    );

    // The first call (after reset) is `Other`; the read sees the controller's value.
    assert_eq!(seen[0].pc, s("_start"));
    assert_eq!(seen[0].kind, StepKind::Other);
    let read = find(&seen, s("read"));
    assert_eq!(read.len(), 1);
    assert!(read[0].reads_cycles && !read[0].is_rti);
    assert_eq!(read[0].kind, StepKind::Executed);
    assert_eq!(cpu.regs().r[1], CTL_CYCLES as u32);

    // The write is reported once, at the next call; the stop executes nothing and the call
    // again is `Resumed`.
    assert!(!find(&seen, s("set"))[0].reads_cycles);
    let after = find(&seen, s("after_set"));
    assert_eq!(after.len(), 2);
    // `CYCLES = R2` leaves CYCLES2 as the read's controller value set it: the report is the
    // whole 64-bit counter.
    assert_eq!(
        after[0].wrote_cycles,
        Some(CTL_CYCLES & !0xffff_ffff | 0x40)
    );
    assert_eq!(after[0].kind, StepKind::Executed);
    assert_eq!(after[1].wrote_cycles, None);
    assert_eq!(after[1].kind, StepKind::Resumed);

    // RTI: the target (main) is called as `Other` with IVG15 latched; the event is taken then,
    // so main is not executed and the handler's first call is `Interrupt`.
    let leave = find(&seen, s("leave"));
    assert!(leave[0].is_rti);
    let main = find(&seen, s("main"));
    assert_eq!(main.len(), 1);
    assert_eq!(main[0].kind, StepKind::Other);
    assert_ne!(main[0].ilat & 0x8000, 0);
    let isr = find(&seen, s("isr15"));
    assert_eq!(isr.len(), 1);
    assert_eq!(isr[0].kind, StepKind::Interrupt);
    assert_ne!(isr[0].ipend & 0x8000, 0);
    assert_eq!(cpu.regs().r[6], 0, "main never ran");

    // IDLE returns with the PC after it, and the next run goes on without a wait.
    assert_eq!(find(&seen, s("after_idle"))[0].kind, StepKind::Executed);

    // The exception is taken at once: the handler is the next call, as `Interrupt`.
    let i = seen.iter().position(|x| x.pc == s("after_idle")).unwrap();
    assert_eq!(seen[i + 1].pc, s("exc"));
    assert_eq!(seen[i + 1].kind, StepKind::Interrupt);
    assert_eq!(find(&seen, s("after_excpt"))[0].kind, StepKind::Executed);
    assert_eq!(cpu.regs().r[3], 0x33);
    assert_eq!(cpu.regs().r[7], 0x11);

    // Every instruction executed had exactly one call, plus the one stop.
    assert_eq!(
        seen.len() as u64,
        cpu.instructions() + 1 + 1,
        "calls: {seen:#x?}"
    );
}

#[test]
fn translator_tier_gives_the_same_calls() {
    let Some((mut cpu, mut bus, prog)) = load("step") else {
        return;
    };
    let Some((mut tcpu, mut tbus, _)) = load_translator("step") else {
        return;
    };
    let (seen, exits) = drive(&mut cpu, &mut bus, &prog);
    let (tseen, texits) = drive(&mut tcpu, &mut tbus, &prog);
    assert_eq!(seen, tseen);
    assert_eq!(exits, texits);
    assert_eq!(cpu.regs(), tcpu.regs());
}

/// The model lines of the reset hand-over: the reference boot emulator logs `raise N` for a
/// `RAISE` (its `raise` callback; the first difference of both golden scenarios), then
/// `rti` and the interrupt.
fn lines(cpu: &mut dyn Cpu, bus: &mut RamBus, prog: &harness::Program) -> Vec<String> {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let s2 = seen.clone();
    cpu.set_hooks(cpu_api::Hooks {
        mmr: Some(Box::new(move |ev: &cpu_api::MmrEvent<'_>| {
            if let cpu_api::MmrEvent::Line(l) = ev {
                s2.borrow_mut().push(l.to_string());
            }
        })),
        ..Default::default()
    });
    drive(cpu, bus, prog);
    let v = seen.borrow().clone();
    v
}

#[test]
fn raise_is_a_model_line() {
    let Some((mut cpu, mut bus, prog)) = load("step") else {
        return;
    };
    let Some((mut tcpu, mut tbus, _)) = load_translator("step") else {
        return;
    };
    let l = lines(&mut cpu, &mut bus, &prog);
    let want = format!("interrupt 15 -> {:x}", prog.sym("isr15"));
    assert_eq!(l[..3], ["raise 15", "rti", want.as_str()], "{l:?}");
    assert_eq!(l, lines(&mut tcpu, &mut tbus, &prog));
}

/// Stops at `stop_at` once; records every call.
fn drive_zskip(
    cpu: &mut dyn Cpu,
    bus: &mut RamBus,
    prog: &harness::Program,
) -> (Vec<StepInfo>, Vec<Exit>, u32) {
    let seen = Rc::new(RefCell::new(Vec::new()));
    assert!(cpu.set_step_controller(Some(Box::new(Recorder {
        seen: seen.clone(),
        stop_at: prog.sym("lbot"),
        stopped: false,
    }))));
    let mut exits = Vec::new();
    let mut lt1_at_stop = 0;
    for _ in 0..10 {
        let (_, exit) = cpu.run(bus, Budget::instructions(1000));
        exits.push(exit);
        if exit == Exit::Breakpoint(prog.sym("lbot")) {
            lt1_at_stop = cpu.regs().lt[1];
            cpu.raise(cpu_api::Ivg::general(14));
        }
        if exit == Exit::Halt(HaltReason::Emulation) {
            break;
        }
    }
    let v = seen.borrow().clone();
    (v, exits, lt1_at_stop)
}

/// A skipped `LSETUPZ`/`LSETUPLEZ` loop (PRM p. 8-132): with a controller the core branches to
/// the bottom with the LSB of LTn set and the bottom has its own call, without executing; an
/// interrupt taken at that call returns to the bottom and the skip still happens.
/// observed: the reference boot emulator has this step (the ZSKIP branch
/// to the bottom in the reference emulator's instruction specification); its absence was the
/// step-count difference of `hold_ui3/orig`, 353 skips, the first at step 134795
/// (`_heap_lookup+22`).
#[test]
fn zero_trip_skip_has_a_bottom_step() {
    let Some((mut cpu, mut bus, prog)) = load("step_zskip") else {
        return;
    };
    let Some((mut tcpu, mut tbus, _)) = load_translator("step_zskip") else {
        return;
    };
    let s = |n: &str| prog.sym(n);
    let (seen, exits, lt1) = drive_zskip(&mut cpu, &mut bus, &prog);
    assert_eq!(
        exits,
        vec![
            Exit::Breakpoint(s("lbot")),
            Exit::Halt(HaltReason::Emulation)
        ]
    );
    assert_eq!(lt1, s("lbot") | 1, "the PRM's mark of a skip in progress");
    let kinds = |n: &str| find(&seen, s(n)).iter().map(|x| x.kind).collect::<Vec<_>>();
    assert_eq!(kinds("zbot"), [StepKind::Executed]);
    assert_eq!(find(&seen, s("z") + 4).len(), 0, "the body is not entered");
    let i = seen.iter().position(|x| x.pc == s("zbot")).unwrap();
    assert_eq!(seen[i + 1].pc, s("zafter"));
    assert_eq!(
        kinds("lbot"),
        [StepKind::Executed, StepKind::Resumed, StepKind::Other]
    );
    assert_eq!(kinds("isr14"), [StepKind::Interrupt]);
    assert_eq!(kinds("lafter"), [StepKind::Executed]);
    let r = cpu.regs();
    assert_eq!((r.r[0], r.r[5], r.r[7]), (0, 6, 1));
    assert_eq!(r.lt[0] & 1, 0);
    assert_eq!(r.lt[1] & 1, 0);
    // Calls: one per executed instruction, one per skipped bottom (two here, one of them
    // called again after the interrupt), the stop's `Resumed`, and `never` (the reset RTI's
    // target, where IVG15 is taken).
    assert_eq!(seen.len() as u64, cpu.instructions() + 2 + 1 + 1 + 1);

    let (tseen, texits, tlt1) = drive_zskip(&mut tcpu, &mut tbus, &prog);
    assert_eq!((seen, exits, lt1), (tseen, texits, tlt1));
    assert_eq!(cpu.regs(), tcpu.regs());
}

/// A controller removed while a skip is pending (the core stopped at the bottom): the free run
/// still skips the bottom on both tiers (the translator runs the interpreter while the mark is
/// set).
#[test]
fn zero_trip_skip_pending_without_controller() {
    let Some((mut cpu, mut bus, prog)) = load("step_zskip") else {
        return;
    };
    let Some((mut tcpu, mut tbus, _)) = load_translator("step_zskip") else {
        return;
    };
    for (cpu, bus) in [
        (&mut cpu as &mut dyn Cpu, &mut bus),
        (&mut tcpu as &mut dyn Cpu, &mut tbus),
    ] {
        let seen = Rc::new(RefCell::new(Vec::new()));
        assert!(cpu.set_step_controller(Some(Box::new(Recorder {
            seen,
            stop_at: prog.sym("lbot"),
            stopped: false,
        }))));
        let (_, exit) = cpu.run(bus, Budget::instructions(1000));
        assert_eq!(exit, Exit::Breakpoint(prog.sym("lbot")));
        cpu.set_step_controller(None);
        let (_, exit) = cpu.run(bus, Budget::instructions(1000));
        assert_eq!(exit, Exit::Halt(HaltReason::Emulation));
        let r = cpu.regs();
        assert_eq!((r.r[0], r.r[5], r.lt[1] & 1), (0, 6, 0));
    }
}
