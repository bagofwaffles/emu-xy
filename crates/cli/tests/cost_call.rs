//! `emu-xy cost call`: a routine called as `uint32_t f(uint32_t)` returns its R0, and the pokes
//! and dumps reach memory (`cli::cost::run_call`).

use cli::cost::{run_call, Options};

/// `R0 += 1; RTS;` (PRM ch. 8: `Dreg += imm7` is 0x6408 for R0 and 1; RTS is 0x0010).
const INC_RTS: [u8; 4] = [0x08, 0x64, 0x10, 0x00];

#[test]
fn call_returns_r0_and_dumps_pokes() {
    let base = 0x89f0_0000;
    let r = run_call(
        &INC_RTS,
        base,
        base,
        41,
        &[(base + 0x100, 0xdead_beef)],
        &[(base + 0x100, 1)],
        0x89ff_0000,
        1000,
        &Options::default(),
    )
    .unwrap();
    assert!(r.returned, "exit {:?}", r.exit);
    assert_eq!(r.r0, 42);
    assert_eq!(r.dumps, vec![(base + 0x100, vec![0xdead_beef])]);
    assert_eq!(r.instructions, 3, "R0 += 1, RTS, the IDLE at the stop");
    assert!(
        r.cycles >= 6,
        "the RTS costs 5 by the PRM's figure: {}",
        r.cycles
    );
}

#[test]
fn a_routine_that_never_returns_is_reported() {
    // JUMP.S 0 (a branch to itself): 0x2000.
    let base = 0x89f0_0000;
    let r = run_call(
        &[0x00, 0x20],
        base,
        base,
        0,
        &[],
        &[],
        0x89ff_0000,
        100,
        &Options::default(),
    )
    .unwrap();
    assert!(!r.returned);
}
