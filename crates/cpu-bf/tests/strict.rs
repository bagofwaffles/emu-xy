//! The strict behaviours (`interp::Strict`), each on the interpreter and the translator, with
//! the behaviour off as the control.
mod harness;

use cpu_api::Cpu;
use cpu_bf::interp::Strict;
use harness::*;

/// Run `name` to its end on both tiers with `strict`; the cores' registers.
fn both(name: &str, strict: Strict) -> Option<[cpu_api::Regs; 2]> {
    let (mut i, mut ib, _) = load(name)?;
    i.set_strict(strict);
    run_to_end(&mut i, &mut ib, 100_000);
    let (mut t, mut tb, _) = load_translator(name)?;
    t.set_strict(strict);
    run_to_end(&mut t, &mut tb, 100_000);
    Some([i.regs().clone(), t.regs().clone()])
}

#[test]
fn self_nesting_takes_the_same_level_inside_its_handler() {
    let Some((_, _, prog)) = load("self_nest") else {
        return;
    };
    let after_raise = prog.sym("after_raise");
    let first_on = prog.sym("first_on");
    let on = Strict { self_nest: true };
    for r in both("self_nest", on).unwrap() {
        assert_eq!(r.r[7], 2, "IVG14 entered twice");
        assert_eq!(r.r[5], 0x21, "the second entry ran inside the first");
        assert_eq!(r.r[2], after_raise, "the first entry's RETI");
        assert_eq!(
            r.r[3],
            first_on | 1,
            "a same-level entry's RETI has bit 0 set"
        );
        assert_eq!(r.r[1], 0x4000, "IPEND in the second entry");
        assert_eq!(
            r.r[4], 0x4000,
            "the second's RTI kept IPEND[14] for the first"
        );
        assert_eq!(r.r[6], 0, "the first's RTI cleared it");
        assert_eq!(r.ipend, 0);
    }
    // a hook sees the same-level entry as a model line, on both tiers
    let lines = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    let hooked = |cpu: &mut dyn Cpu| {
        let l = lines.clone();
        cpu.set_hooks(cpu_api::Hooks {
            mmr: Some(Box::new(move |e: &cpu_api::MmrEvent<'_>| {
                if let cpu_api::MmrEvent::Line(s) = e {
                    if s.starts_with("nested ") {
                        l.borrow_mut().push(s.to_string());
                    }
                }
            })),
            ..cpu_api::Hooks::default()
        });
        cpu.set_strict(on);
    };
    let (mut i, mut ib, _) = load("self_nest").unwrap();
    hooked(&mut i);
    run_to_end(&mut i, &mut ib, 100_000);
    let (mut t, mut tb, _) = load_translator("self_nest").unwrap();
    hooked(&mut t);
    run_to_end(&mut t, &mut tb, 100_000);
    let want = format!("nested 14 at {first_on:08x}");
    assert_eq!(*lines.borrow(), [want.clone(), want]);
    // off: SNEN is stored and ignored, the raise waits for the first handler's RTI
    for r in both("self_nest", Strict::default()).unwrap() {
        assert_eq!(r.r[7], 2);
        assert_eq!(
            r.r[5], 0x12,
            "the second entry ran after the first returned"
        );
        assert_eq!(r.r[3], after_raise, "taken at task level: a plain RETI");
        assert_eq!(r.r[4], 0x4000);
        assert_eq!(r.r[6], 0);
    }
}
