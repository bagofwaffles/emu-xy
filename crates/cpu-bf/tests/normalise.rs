//! Negative controls for the comparison normalisation (`tests/common`): every rule makes a known
//! spelling difference compare equal, and the same comparison still fails when one register,
//! operand, option or number is changed (CONTRIBUTING: a loosened comparison needs a negative
//! control).

mod common;

use common::disposition::classify;
use common::{normalise, table_key, Diff};

fn same(a: &str, b: &str) -> bool {
    normalise(a) == normalise(b)
}

/// (ours, objdump, mutated ours) triples, one or more per rule.
const CASES: &[(&str, &str, &str, &str)] = &[
    // case, comments, `0x0x`, spacing, final `;`
    (
        "base",
        "jump.s 0x80001234;",
        "JUMP.S 0x0x80001234;",
        "jump.s 0x80001236;",
    ),
    (
        "base",
        "r4 = 0x25 (x);",
        "R4 = 0x25 (X);\t\t/*\t\tR4=0x0(  0) */",
        "r4 = 0x26 (x);",
    ),
    (
        "base",
        "r1 = [fp - 0x58];",
        "R1 = [FP -0x58];",
        "r1 = [fp - 0x5c];",
    ),
    (
        "base",
        "r1 = [fp - 0x58];",
        "R1 = [FP -0x58];",
        "r1 = [fp + 0x58];",
    ),
    (
        "base",
        "cc = bittst (r1, 0x1f);",
        "CC = BITTST (R1, 0x1f);\t\t/* bit 31 */",
        "cc = bittst (r1, 0x1e);",
    ),
    // numbers: decimal and hexadecimal, signed and unsigned 32-bit spellings of one value
    (
        "numbers",
        "r0 = 0x89abcdef;",
        "R0=-1985229329;",
        "r0 = 0x89abcdee;",
    ),
    (
        "numbers",
        "[p0 + -0x10] = r1;",
        "[P0 + -0x10] = R1;",
        "[p0 + 0x10] = r1;",
    ),
    (
        "numbers",
        "r4 = rot r5 by 0x1f;",
        "r4 = rot r5 by 31;",
        "r4 = rot r5 by 0x1e;",
    ),
    // R1: (ns)
    (
        "R1",
        "r0 = r1 + r2 (ns);",
        "R0 = R1 + R2;",
        "r0 = r1 + r2 (s);",
    ),
    (
        "R1",
        "r0.l = r1.l + r2.h (ns);",
        "R0.L = R1.L + R2.H (NS);",
        "r0.l = r1.l + r2.l (ns);",
    ),
    // R2: (A1:0)
    (
        "R2",
        "a1:0 += r6 * r1;",
        "(A1:0) += R6 * R1;",
        "a1:0 -= r6 * r1;",
    ),
    (
        "R2",
        "r7 = (a1:0 -= r5 * r5) (is);",
        "R7 = ((A1:0) -= R5 * R5) (IS);",
        "r7 = (a1:0 -= r5 * r4) (is);",
    ),
    // R3: default (x) of MvDregToAx
    ("R3", "a1 = r0 (x);", "A1 = R0;", "a1 = r1 (x);"),
    ("R3", "a1 = r0 (x);", "A1 = R0;", "a1 = r0 (z);"),
    (
        "R3",
        "a1 = r0 (x) || r1 = [fp + 0xc] || nop;",
        "A1 = R0 || R1 = [FP + 0xc] || NOP;",
        "a0 = r0 (x) || r1 = [fp + 0xc] || nop;",
    ),
    // R4: Pd = Ps + Ps spelled Pd = Ps << 1
    ("R4", "p0 = p1 + p1;", "P0 = P1 << 0x1;", "p0 = p1 + p2;"),
    ("R4", "p0 = p1 + p1;", "P0 = P1 << 0x1;", "p0 = p2 + p2;"),
    // R5: [Preg ++ Preg] with one register is [Preg]
    (
        "R5",
        "r7 = w[p5] (x);",
        "R7 = W[P5 ++ P5] (X);",
        "r7 = w[p4] (x);",
    ),
    ("R5", "r0 = [p0];", "R0 = [P0 ++ P0];", "r0 = [p0 ++ p1];"),
    // R6: bracketed register pair destination
    (
        "R6",
        "r5:4 = (a1:0 += r6 * r7);",
        "(R5:4) = ((A1:0) += R6 * R7);",
        "r3:2 = (a1:0 += r6 * r7);",
    ),
    (
        "R6",
        "r1:0 = r4 * r0 (is,ns) || [sp + 0x24] = r3 || nop;",
        "(R1:0) = R4 * R0 (IS,NS) || [SP + 0x24] = R3 || NOP;",
        "r1:0 = r4 * r0 (iu,ns) || [sp + 0x24] = r3 || nop;",
    ),
];

#[test]
fn rules_match_and_still_discriminate() {
    let mut bad = Vec::new();
    for (rule, ours, theirs, mutated) in CASES {
        if !same(ours, theirs) {
            bad.push(format!(
                "{rule}: `{ours}` and `{theirs}` should compare equal: `{}` vs `{}`",
                normalise(ours),
                normalise(theirs)
            ));
        }
        if same(mutated, theirs) {
            bad.push(format!(
                "{rule}: negative control `{mutated}` compares equal to `{theirs}`"
            ));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// Register names containing digits are not numbers.
#[test]
fn registers_are_not_numbers() {
    assert!(!same("r1 = r2;", "r1 = r3;"));
    assert!(!same("(r7:4, p5:3) = [sp++];", "(r7:4, p5:2) = [sp++];"));
    assert!(!same("a1:0 = r1 * r2;", "a1:1 = r1 * r2;"));
    assert!(!same("lc0 = p1;", "lc1 = p1;"));
}

/// Negative control for the disposition classes: valid encodings presented as differences (the
/// decoder rejecting them, or printing other text) must not be explained away by any class.
#[test]
fn dispositions_do_not_swallow_valid_encodings() {
    let mk = |parcels: &[u16], kind: &str| {
        let bytes: Vec<u8> = parcels.iter().flat_map(|p| p.to_le_bytes()).collect();
        Diff {
            addr: 0,
            key: (table_key(&bytes), kind.to_string()),
            bytes,
            ours: if kind == "ours-invalid" {
                None
            } else {
                Some((2, "wrong;".to_string()))
            },
            theirs: (parcels.len() as u32 * 2, "R0 = R1;".to_string()),
        }
    };
    let cases: &[(&[u16], &str)] = &[
        (&[0xc404, 0x200a], "ours-invalid"), // r0 = r1 + r2 (s)
        (&[0xc409, 0x3008], "ours-invalid"), // a0 = r1 (z)
        (&[0xc602, 0x0011], "ours-invalid"), // r0 = ashift r1 by r2.l
        (&[0xc682, 0x0019], "ours-invalid"), // r0 = r1 <<< 3
        (&[0xc683, 0x00f8], "ours-invalid"), // a0 = a0 >>> 1
        (&[0xc103, 0x0c1c], "ours-invalid"), // a0 += r3.h * r4.l (is)
        (&[0xc219, 0x2001], "ours-invalid"), // r1:0 = r0 * r1
        (&[0xc1a0, 0x0011], "ours-invalid"), // a1:0 = cmul (r2, r1)
        (&[0xc803, 0x1800, 0x9c01, 0x9c0b], "ours-invalid"), // mnop || r1 = [i0++] || r3 = [i1++]
        (&[0xda00, 0x1234, 0x5678, 0x0000], "text"), // r0 = 0x12345678
        (&[0x0306], "ours-invalid"),         // cc = aq
        (&[0x3001], "objdump-invalid"),      // r0 = r1, should objdump reject it
        (&[0x5011], "text"),                 // r0 = r1 + r2
        (&[0x9008], "text"),                 // r0 = [p1++]
        (&[0xe0a2, 0x1010], "text"),         // lsetup (4, 0x20) lc0 = p1
        (&[0x0488], "text"),                 // (p5:0) = [sp++], text difference
    ];
    let mut bad = Vec::new();
    for (p, kind) in cases {
        if let Some(c) = classify(&mk(p, kind)) {
            bad.push(format!("{p:04x?} {kind}: classified {c:?}"));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}
