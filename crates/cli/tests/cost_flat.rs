//! `emu-xy cost flat` end to end: a flat program in L1 instruction memory of the BF703 map,
//! run on the interpreter in `Model` mode until `EMUEXCPT`. The bytes are our own, assembled
//! by `bfin-elf-as -mcpu=bf706` from `nop; jump.s 1f; nop; 1: emuexcpt;`.

use cli::cost::{rules_table, run_flat, Options};
use cpu_api::{Exit, HaltReason};

#[test]
fn flat_program_report() {
    let prog = [0x00, 0x00, 0x02, 0x20, 0x00, 0x00, 0x25, 0x00];
    let r = run_flat(
        &prog,
        0x11a0_0000,
        None,
        0x11b0_1ff0,
        1000,
        &Options::default(),
    )
    .expect("flat run");
    assert_eq!(r.exit, Exit::Halt(HaltReason::Emulation));
    assert_eq!(r.instructions, 3, "the jump skips the second nop");
    // nop 1, jump.s 1 + 4 (BR-UNCOND), emuexcpt 1
    assert!(
        r.report.starts_with("cycles 7  instructions 3"),
        "{}",
        r.report
    );
    assert!(r.report.contains("BR-UNCOND"), "{}", r.report);
}

#[test]
fn rule_table_lists_every_rule() {
    let t = rules_table(&cpu_bf::timing::TimingConfig::new(), true);
    assert_eq!(
        t.lines().filter(|l| l.starts_with("| `")).count(),
        cpu_bf::timing::RULES.len()
    );
}
