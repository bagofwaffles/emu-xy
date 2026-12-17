//! ROM services in the run: the pinned tier serves a call of an address the `Rom` trap slot holds
//! from its own code (`pin::p_rom`) instead of leaving for the dispatcher, which serves it in
//! `serve_trap` (`docs/rom.md`, "Services without an exit"). Both must give the run the
//! dispatcher's loop gives it: `tests/asm/interp/rom_call.s` on the pinned tier and on the
//! Cranelift tier alone, the same service on both (it computes in the registers, logs what it saw,
//! CYCLES included, raises an interrupt now and then, asks for a stop or declines), over runs of
//! many cycle budgets and overruns; compared after every run: the count and exit, the registers,
//! the service's log, and at the end the data memory.
//!
//! Negative control (run by hand): without `p_rom`'s CYCLES count around the service the log
//! differs at the second run (the service sees CYCLES short by the entry's instructions). That
//! the pinned tier served in the run at all is asserted at the end (`PinStats::rom_on`).
mod harness;

use std::cell::RefCell;
use std::rc::Rc;

use cpu_api::{Budget, Cpu, Exit, Regs, ServiceOutcome, TrapSlot, Traps};
use cpu_bf::translate::Translator;
use harness::*;

/// What the service saw at each call: (R0, R1, RETS, CYCLES, ILAT).
type Log = Rc<RefCell<Vec<(u32, u32, u32, u64, u32)>>>;

/// The service's work, shared with the owner's own service of a declined call.
fn serve(r: &mut Regs) {
    r.r[0] = r.r[0].wrapping_mul(3).wrapping_add(r.r[1]);
    r.pc = r.rets;
}

fn install(t: &mut Translator, rom: u32) -> Log {
    let log: Log = Rc::default();
    let l = log.clone();
    assert!(t.set_traps(TrapSlot::Rom, Traps::addrs([rom])));
    let ok = t.set_trap_service(Some(Box::new(move |r: &mut Regs, _bus| {
        let mut v = l.borrow_mut();
        v.push((r.r[0], r.r[1], r.rets, r.cycles64(), r.ilat));
        let k = v.len();
        if k.is_multiple_of(23) {
            // Declined: the owner serves it after the run's breakpoint exit.
            return ServiceOutcome::NotServed;
        }
        serve(r);
        if k.is_multiple_of(7) {
            // IVG14 latched by the service: taken at the dispatcher's next look.
            r.ilat |= 1 << 14;
        }
        if k.is_multiple_of(31) {
            return ServiceOutcome::Stopped;
        }
        ServiceOutcome::Continue
    })));
    assert!(ok, "the translator takes a trap service");
    log
}

#[test]
fn rom_services_in_the_run_match_the_dispatchers() {
    let Some((mut a, mut ba, prog)) = load_translator("rom_call") else {
        return;
    };
    let rom = prog.sym("rom_fn");
    let Some((mut c, mut bc, _)) = load_translator("rom_call") else {
        return;
    };
    if a.pin_stats().is_none() {
        eprintln!("SKIPPED: no pinned tier on this host");
        return;
    }
    assert!(c.set_pinned(false));
    let la = install(&mut a, rom);
    let lc = install(&mut c, rom);
    let mut x = 0x2545_f491_4f6c_dd1du64;
    let mut runs = 0;
    for step in 0..6000u64 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let cycles = match step % 4 {
            0 => 1 + x % 8,
            1 => 1 + x % 64,
            2 => 1 + x % 400,
            _ => 1 + x % 3000,
        };
        let overrun = [0, 0, 5, 64][(x >> 20) as usize % 4];
        let b = Budget {
            cycles,
            instructions: u64::MAX,
            overrun,
        };
        let ra = a.run(&mut ba, b);
        let rc = c.run(&mut bc, b);
        let what = format!("run {step} ({b:?})");
        assert_eq!(ra, rc, "{what}: count and exit");
        assert_eq!(a.regs(), c.regs(), "{what}: registers");
        assert_eq!(*la.borrow(), *lc.borrow(), "{what}: the service's log");
        // A breakpoint at the ROM address is a declined call: the owner serves it. One after
        // a call the service stopped is at the return address, served already.
        if ra.1 == Exit::Breakpoint(rom) {
            serve(a.regs_mut());
            serve(c.regs_mut());
        }
        runs += 1;
    }
    for at in (DATA_BASE..DATA_BASE + DATA_LEN).step_by(4) {
        assert_eq!(ba.read_u32(at), bc.read_u32(at), "data at {at:#x}");
    }
    let s = a.pin_stats().expect("pinned");
    eprintln!(
        "{runs} runs, {} services; pinned: {} ROM calls, {} served in the run, {} before, {} after",
        la.borrow().len(),
        s.rom_calls,
        s.rom_on,
        s.rom_before,
        s.rom_after
    );
    assert!(s.rom_on > 0, "the pinned tier served in the run");
    assert!(
        a.regs().r[7] > 0,
        "the interrupts the service raised were taken"
    );
}
