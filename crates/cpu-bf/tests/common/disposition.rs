//! Disposition of every difference between the decoder and objdump. Each class names what
//! objdump does, the PRM page the decoder follows, and how the difference is recognised. A
//! difference no class recognises fails the test: it is either a decoder bug (fix it, with a
//! unit test first) or a new objdump deviation (add a class with its PRM reference).

use cpu_bf::decode::{decode, Rev};

use super::Diff;

/// A disposition class.
pub struct Class {
    pub id: &'static str,
    pub what: &'static str,
    pub prm: &'static str,
}

pub const CLASSES: &[Class] = &[
    Class { id: "OD-ABORT", what: "objdump aborts (SIGABRT) on the encoding; the harness isolates it and records the decoder's verdict", prm: "-" },
    Class { id: "OD-REV", what: "Blackfin+ form objdump does not know (PRM Rev 2.0 to 2.2 rows, and the MAIN64 class: LdStAbs, Jump32); objdump reports ILLEGAL", prm: "pp. 8-245, 8-255, 8-310, 8-316, 8-317, 8-325, 8-326, 8-328" },
    Class { id: "OD-REGMV", what: "objdump rejects some register moves between two registers outside the D and P groups (its own restriction matrix); the BF70x PRM states MvRegToReg supports all core registers and lists no restriction", prm: "pp. 8-64, 8-332, 8-333" },
    Class { id: "OD-PTR2OP", what: "objdump rejects Ptr2op OPC 010 (`Pd = Ps << 1`), which the PRM's Ptr2op table lists", prm: "p. 8-329" },
    Class { id: "OD-UNUSED-FIELD", what: "objdump requires a field the PRM row does not use to be zero (PushPopMult's unused register range, CCFlag's X/Y in accumulator compares, CC2Dreg's REG in `cc = !cc`); the decoder leaves fields a row does not use free", prm: "pp. 8-245, 8-247, 8-330" },
    Class { id: "OD-PUSH-SP", what: "objdump rejects `[--sp] = sp`; the PRM calls pushing SP meaningless, not illegal", prm: "pp. 8-150, 8-331" },
    Class { id: "OD-LDP-SAME", what: "objdump rejects a pointer load with post-modify of the destination pointer (`p0 = [p0++]`); the PRM restricts only `sp = [sp++]`, which the decoder rejects", prm: "pp. 8-150, 8-180, 8-314" },
    Class { id: "OD-LSETUP-IMM", what: "objdump rejects LoopSetup with the IMM bit set in the non-immediate forms; those PRM rows do not use the bit", prm: "p. 8-325" },
    Class { id: "OD-LSETUP-SIGN", what: "objdump sign-extends LoopSetup's SOFF and EOFF; the PRM defines them as unsigned (4 to 30 and 4 to 2046 bytes)", prm: "pp. 8-132, 8-133, 8-339" },
    Class { id: "OD-DSP-STRICT", what: "objdump rejects a Dsp32Mac/Dsp32Mult row the PRM's tables list: MM (`(m)`) on a MAC1 part that is only a move from A1 (TRADMAC rows `DREG_H = a1 MML`, `DREG_O = a1 MML`), and `(m, iu)` with a whole-register MUL1 result (MMLMMODE)", prm: "pp. 8-273, 8-280, 8-295" },
    Class { id: "OD-CBIT", what: "objdump decodes CBIT codes the PRM's CBIT table does not list (ac0_copy, v_copy, cc and unnamed codes)", prm: "p. 8-246" },
    Class { id: "OD-LDIMM-GRP", what: "objdump decodes LdImm with a 2-bit group (it ignores GRP bit 2 and hw0 bits 7:6); the PRM's GRP is 3 bits (100 accumulators, ASTAT, RETS; 110 SYSREG2; 111 SYSREG3; 101 unused)", prm: "p. 8-311" },
    Class { id: "OD-PSEUDO", what: "objdump decodes GNU simulator pseudo-instructions (DBG, DBGA, DBGAL, DBGAH, DBGCMPLX, DBGHALT, OUTC, PRNT, HLT, ABORT) in 0xF0xx to 0xF9xx; no PRM table covers them", prm: "p. 8-326 (Multi: 111-- is MAIN32B; no table)" },
    Class { id: "OD-DSP-LAX", what: "objdump accepts a Dsp32 word whose field values are not a row of the PRM's table (details by reason below)", prm: "pp. 8-255, 8-264, 8-285, 8-301, 8-305" },
    Class { id: "OD-MULTI-RULE", what: "objdump accepts a multi-issue instruction that breaks an issue rule the decoder enforces (Table 8-34 slot list, one store, P-register load only in slot 0, Search companions)", prm: "pp. 8-35, 8-351 to 8-357" },
    Class { id: "OD-SHIFT-ZERO", what: "objdump prints a zero shift of AShift16Vec as `>>> 0`; the PRM's AHSH4 table has `000000 <<< 0`", prm: "p. 8-306" },
    Class { id: "OD-ALU-LAX", what: "objdump accepts Dsp32Alu, Dsp32Shf or Dsp32ShfImm words with bits the PRM row fixes (X, S, HL, HLS, DEAD) set otherwise, or shift magnitudes outside the AHSH4/ASH5/LHSH4/LSH5 tables", prm: "pp. 8-255, 8-301, 8-305 to 8-308" },
];

fn hw(b: &[u8], i: usize) -> u32 {
    u32::from(u16::from_le_bytes([b[2 * i], b[2 * i + 1]]))
}

// Mode lists re-transcribed from the PRM for the classifier (independently of `dsp.rs`):
// MMOD0 p. 8-275, MMOD1 p. 8-276, MMODE p. 8-278, M32MMOD p. 8-287, M32MMOD1 p. 8-288,
// M32MMOD2 p. 8-289, CMODE p. 8-265, NARROWING_CMODE p. 8-280.
const MMOD0: &[u32] = &[0b0000, 0b0011, 0b0100, 0b1000];
const MMOD1: &[u32] = &[
    0b0000, 0b0001, 0b0010, 0b0100, 0b0110, 0b1000, 0b1001, 0b1011, 0b1100,
];
const MMODE: &[u32] = &[0b0000, 0b0001, 0b0100, 0b1000, 0b1001, 0b1100];
const M32MMOD: &[u32] = &[
    0b0000, 0b0010, 0b0011, 0b0100, 0b0110, 0b0111, 0b1000, 0b1010, 0b1011,
];
const M32MMOD1: &[u32] = &[
    0b0001, 0b0010, 0b0011, 0b0101, 0b0110, 0b0111, 0b1001, 0b1010, 0b1011,
];
const M32MMOD2: &[u32] = &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const CMODE: &[u32] = &[0b1101, 0b1111];
const NCMODE: &[u32] = &[0b1101, 0b1110, 0b1111];

/// Reason a Dsp32Mac or Dsp32Mult word is outside the PRM table, checked field by field;
/// `None` if no listed reason applies (the difference is then undispositioned).
pub fn mac_reason(w: u32) -> Option<&'static str> {
    let mult = (w >> 25) & 3 == 1;
    let mmod = (w >> 21) & 15;
    let mm = (w >> 20) & 1 == 1;
    let p = (w >> 19) & 1 == 1;
    let w1 = (w >> 18) & 1 == 1;
    let op1 = (w >> 16) & 3;
    let w0 = (w >> 13) & 1 == 1;
    let op0 = (w >> 11) & 3;
    let dst = (w >> 6) & 7;
    if mult {
        if op1 >= 2 {
            return Some("Dsp32Mult OP1 10 or 11 (no row)");
        }
        if op1 == 1 {
            if w1 {
                return Some("Dsp32Mult 32-bit form with W1 set");
            }
            let table = match (op0, mm, p, w0) {
                (0..=2, false, false, false) => M32MMOD,
                (0..=2, false, false, true) => M32MMOD1,
                (3, false, false, true) => M32MMOD2,
                (0..=2, false, true, true) | (3, false, true, true) => M32MMOD,
                (0, true, false, true) => M32MMOD2,
                (0, true, true, true) => M32MMOD,
                _ => return Some("Dsp32Mult 32-bit (OP0, MM, P, W0) not a row"),
            };
            if p && dst & 1 == 1 {
                return Some("odd DST code for DREG_PAIR");
            }
            return (!table.contains(&mmod)).then_some("mode not in the row's M32MMOD table");
        }
        if op0 != 0 {
            return Some("Dsp32Mult 16-bit form with OP0 not 00");
        }
        if !w0 && !w1 {
            return Some("no write (W0 = W1 = 0) where the row needs one");
        }
        if p && dst & 1 == 1 {
            return Some("odd DST code for DREG_E/DREG_O");
        }
        if mm && !w1 {
            return Some("MM set in a MUL0-only row");
        }
        let table = if p { MMODE } else { MMOD1 };
        return (!table.contains(&mmod)).then_some("mode not in the row's MMOD1/MMODE table");
    }
    if mmod >= 13 {
        if op1 == 3 {
            return Some("CMPLXOP 11 (no row)");
        }
        let table = match (w0, p, op0) {
            (false, false, 0..=2) => CMODE,
            (true, false, _) => NCMODE,
            (true, true, _) => CMODE,
            (false, true, _) => return Some("complex accumulate row with P set"),
            (false, false, _) => return Some("complex row W0 = 0, OP0 = 11"),
        };
        if p && dst & 1 == 1 {
            return Some("odd DST code for DREG_PAIR");
        }
        return (!table.contains(&mmod)).then_some("complex mode not in CMODE / NARROWING_CMODE");
    }
    let (mac1, mac0) = (op1 != 3, op0 != 3);
    if !mac1 && !mac0 && !w0 && !w1 {
        return Some("no MAC and no move (W = 0, OP = 11)");
    }
    if p && !w0 && !w1 {
        return Some("P set without a write (W0 = W1 = 0)");
    }
    if p && dst & 1 == 1 {
        return Some("odd DST code for DREG_E/DREG_O");
    }
    if mm && !mac1 && !w1 {
        return Some("MM set in a MAC0-only row");
    }
    let table = if w0 || w1 {
        if p {
            MMODE
        } else {
            MMOD1
        }
    } else {
        MMOD0
    };
    (!table.contains(&mmod)).then_some("mode not in the row's MMOD0/MMOD1/MMODE table")
}

/// Reason a Dsp32Alu, Dsp32Shf or Dsp32ShfImm word is outside the PRM table, from the figure's
/// fixed bits and the tables' selector columns (independently of the decoder); `None` if no
/// listed reason applies.
pub fn alu_reason(w: u32) -> Option<String> {
    let s = |x: &str| Some(x.to_string());
    match (w >> 25) & 3 {
        2 => {
            // Dsp32Alu (p. 8-255): DEAD 24:22; AOPC values the table lists; X is used only by
            // AOPC 00000, 00001 (SX, SXA), 00101 (rnd20), 01001 (XMODE) and 10000 (dual move)
            let aopc = (w >> 16) & 31;
            let x = (w >> 12) & 1;
            if (w >> 22) & 7 != 0 {
                return s("DEAD set");
            }
            if matches!(aopc, 0b10011 | 0b11010..=0b11111) {
                return s("AOPC not in the table");
            }
            // X is an option only in SX/SXA (00000, 00001), XMODE (01001 with S set) and the dual
            // move (10000, AOP 11, HL 1); 00101 fixes X to 0 for rnd12 and to 1 for rnd20
            let (aop0, hl0, s0) = ((w >> 14) & 3, (w >> 21) & 1, (w >> 13) & 1);
            if aopc == 0b00101 {
                if (aop0 < 2) == (x == 1) {
                    return s("X does not match rnd12 (0) / rnd20 (1)");
                }
            } else {
                let x_used = match aopc {
                    0 | 1 => true,
                    0b01001 => s0 == 1,
                    0b10000 => aop0 == 3 && hl0 == 1,
                    _ => false,
                };
                if x == 1 && !x_used {
                    return s("X set where the row fixes it to 0");
                }
            }
            // PAIR0 / PAIR1 codes are 00- and 01- only (p. 8-261)
            let pairs = match aopc {
                0b10010 => aop0 == 0,
                0b10100..=0b10111 => true,
                _ => false,
            };
            if (pairs && ((w >> 5) & 1 == 1 || (w >> 2) & 1 == 1))
                || (aopc == 0b11000 && aop0 == 1 && (w >> 5) & 1 == 1)
            {
                return s("PAIR0/PAIR1 code not in the table");
            }
            // S is an option bit only in these rows (SX, SXA, SAT, SAT2, NSAT, RS, RSC, SMODE,
            // the saturate/clear choice of 01000, XMODE moves of 01001, (w32) of 01011)
            let (aop, hl, sbit) = ((w >> 14) & 3, (w >> 21) & 1, (w >> 13) & 1);
            let s_used = match aopc {
                0..=4 | 0b01000 | 0b10001 | 0b10100..=0b10111 | 0b11001 => true,
                0b00111 => aop == 3,
                0b01001 => aop == 0 || aop == 2,
                0b01011 => aop >= 2,
                0b10000 => aop == 3 && hl == 1,
                0b10010 => aop == 0,
                0b11000 => aop == 1,
                _ => false,
            };
            if sbit == 1 && !s_used {
                return s("S set where the row fixes it to 0");
            }
            // HL selects a half or an accumulator only in these rows
            let hl_used = match aopc {
                0b00001 | 0b00010 | 0b00011 | 0b00101 | 0b01110 | 0b10000 => true,
                0b01001 => (aop == 0 || aop == 2) && sbit == 0,
                0b01011 => aop == 1,
                0b01100 => aop == 3,
                0b10110 => aop <= 1,
                0b10111 => aop == 0,
                _ => false,
            };
            if hl == 1 && !hl_used {
                return s("HL set where the row fixes it to 0");
            }
            if aopc == 1 && aop == 1 {
                return s("SXA with AOP 01 (not in the SXA table)");
            }
            None
        }
        3 => {
            // Dsp32Shf (p. 8-301) / Dsp32ShfImm (p. 8-305): DEAD 22:21; Shf bits 8:6 fixed 000;
            // HLS is a field only for SOPC 00000 (halves) and 00011 (accumulator, 00 or 01)
            let imm = (w >> 23) & 1 == 1;
            let sopc = (w >> 16) & 31;
            let hls = (w >> 12) & 3;
            if (w >> 21) & 3 != 0 {
                return s("DEAD set");
            }
            if !imm && (w >> 6) & 7 != 0 {
                return s("bits 8:6 set");
            }
            if (sopc != 0 && sopc != 3 && hls != 0) || (sopc == 3 && hls > 1) {
                return s("HLS set where the row fixes it");
            }
            if imm && sopc <= 3 {
                let v = (((w >> 3) & 63) as i32) << 26 >> 26;
                let lim = if sopc <= 1 { 15 } else { 31 };
                let sop = (w >> 14) & 3;
                let rot = (sopc == 2 && sop == 3) || (sopc == 3 && sop == 2);
                if !rot && !(-lim..=lim).contains(&v) {
                    return s("shift magnitude outside AHSH4/ASH5/LHSH4/LSH5");
                }
            }
            if sopc > 0b01101 || (imm && sopc > 3) {
                return s("SOPC not in the table");
            }
            // SOP values each SOPC row lists (pp. 8-301, 8-305)
            let sop = (w >> 14) & 3;
            let all: &[u32] = &[0, 1, 2, 3];
            let listed: &[u32] = match sopc {
                0 | 1 | 3 | 5 | 0b01101 => &[0, 1, 2],
                6 => &[0, 1, 3],
                8 | 0b01011 | 0b01100 => &[0, 1],
                _ => all,
            };
            if !listed.contains(&sop) {
                return s("SOP not listed for the SOPC");
            }
            None
        }
        _ => None,
    }
}

fn rev_of(bytes: &[u8]) -> Option<Rev> {
    let i = decode(bytes).ok()?;
    i.slots().iter().map(|s| s.rev).max()
}

/// Classify a difference; `None` means unrecognised.
pub fn classify(d: &Diff) -> Option<(&'static str, String)> {
    let b = &d.bytes;
    let h0 = hw(b, 0);
    let w32 = if b.len() >= 4 {
        (h0 << 16) | hw(b, 1)
    } else {
        h0 << 16
    };
    let theirs = d.theirs.1.to_ascii_lowercase();
    let table = d.key.0.as_str();
    let kind = d.key.1.as_str();
    let ours_text = d.ours.as_ref().map(|x| x.1.as_str()).unwrap_or("");
    let s = |x: &str| x.to_string();
    if kind == "objdump-abort" {
        return Some(("OD-ABORT", s(table)));
    }
    if kind == "objdump-invalid" && rev_of(b).is_some_and(|r| r > Rev::Base) {
        return Some(("OD-REV", s(table)));
    }
    match (table, kind) {
        // objdump's rejections are moves between two registers outside the D and P groups
        ("RegMv", "objdump-invalid")
            if (h0 >> 9) & 7 >= 2
                && (h0 >> 6) & 7 >= 2
                && ((h0 >> 9) & 7 != 5 && (h0 >> 6) & 7 != 5)
                && !((h0 >> 9) & 7 == 4 && matches!((h0 >> 3) & 7, 4 | 5))
                && !((h0 >> 6) & 7 == 4 && matches!(h0 & 7, 4 | 5)) =>
        {
            return Some(("OD-REGMV", s("")))
        }
        ("Ptr2op", "objdump-invalid") if (h0 >> 6) & 7 == 2 => return Some(("OD-PTR2OP", s(""))),
        ("PushPopMult", "objdump-invalid") => {
            let (d_, p_, dr, pr) = ((h0 >> 8) & 1, (h0 >> 7) & 1, (h0 >> 3) & 7, h0 & 7);
            if (d_ == 0 && dr != 0) || (p_ == 0 && pr != 0) {
                return Some(("OD-UNUSED-FIELD", s("PushPopMult unused range field")));
            }
        }
        ("CCFlag", "objdump-invalid") if (h0 >> 7) & 7 >= 5 && h0 & 0x3f != 0 => {
            return Some(("OD-UNUSED-FIELD", s("CCFlag accumulator compare X/Y")))
        }
        ("CC2Dreg", "objdump-invalid") if (h0 >> 3) & 3 == 3 && h0 & 7 != 0 => {
            return Some(("OD-UNUSED-FIELD", s("CC2Dreg REG in cc = !cc")))
        }
        ("PushPopReg", "objdump-invalid") if ours_text.starts_with("[--sp] = sp;") => {
            return Some(("OD-PUSH-SP", s("")))
        }
        ("Ldp", "objdump-invalid") if (h0 >> 3) & 7 == h0 & 7 => {
            return Some(("OD-LDP-SAME", s("")))
        }
        ("LoopSetup", "objdump-invalid") if (w32 >> 15) & 1 == 1 && (w32 >> 21) & 3 != 2 => {
            return Some(("OD-LSETUP-IMM", s("")))
        }
        ("LoopSetup", "text") if (w32 >> 16) & 15 >= 8 || w32 & 0x3ff >= 512 => {
            return Some(("OD-LSETUP-SIGN", s("")))
        }
        ("CC2Stat", "ours-invalid")
            if ![0, 1, 6, 8, 12, 13, 16, 17, 18, 19, 24, 25].contains(&(h0 & 31)) =>
        {
            return Some(("OD-CBIT", s("")))
        }
        // GRP bit 2 set, or bits 8:6 of the first parcel set (outside the LdImm figure)
        ("LdImm", _) | ("none", _) if h0 & 0xfe00 == 0xda00 && h0 & 0x01e0 != 0 => {
            return Some(("OD-LDIMM-GRP", s("")))
        }
        ("none", "ours-invalid") if (0xf000..0xfa00).contains(&h0) => {
            let m = theirs
                .split(|c: char| !c.is_ascii_alphabetic())
                .next()
                .unwrap_or("");
            return Some(("OD-PSEUDO", m.to_string()));
        }
        ("Dsp32Mac" | "Dsp32Mult", "ours-invalid") => {
            return mac_reason(w32).map(|r| ("OD-DSP-LAX", s(r)))
        }
        ("Dsp32Mac", "objdump-invalid")
            if (w32 >> 20) & 1 == 1 && (w32 >> 18) & 1 == 1 && (w32 >> 16) & 3 == 3 =>
        {
            return Some(("OD-DSP-STRICT", s("MM on a move from A1")))
        }
        ("Dsp32Mult", "objdump-invalid")
            if (w32 >> 20) & 1 == 1 && (w32 >> 19) & 1 == 1 && (w32 >> 21) & 15 == 12 =>
        {
            return Some(("OD-DSP-STRICT", s("(m, iu) with a whole-register result")))
        }
        ("Dsp32Alu" | "Dsp32Shf" | "Dsp32ShfImm", "ours-invalid") => {
            return alu_reason(w32).map(|r| ("OD-ALU-LAX", format!("{table}: {r}")))
        }
        _ => {}
    }
    if table == "Multi" {
        // classify by the part that differs; the 32-bit slot is checked with its M bit clear
        let w = w32 & !(1 << 27);
        let slot32 = decode(&[(w >> 16) as u8, (w >> 24) as u8, w as u8, (w >> 8) as u8]);
        let combination = matches!(
            decode(b),
            Err(cpu_bf::decode::DecodeError::IllegalCombination(_))
        );
        match kind {
            "ours-invalid" if slot32.is_err() => {
                let t = cpu_bf::decode::table_of((w >> 16) as u16);
                return match t {
                    "Dsp32Mac" | "Dsp32Mult" => {
                        mac_reason(w).map(|r| ("OD-DSP-LAX", format!("in a bundle: {r}")))
                    }
                    _ => alu_reason(w).map(|r| ("OD-ALU-LAX", format!("in a bundle: {t}: {r}"))),
                };
            }
            "ours-invalid" if combination => {
                return Some((
                    "OD-MULTI-RULE",
                    super::why_invalid(b, d.addr)
                        .rsplit_once('[')
                        .map(|x| x.1.trim_end_matches(']').to_string())
                        .unwrap_or_default(),
                ))
            }
            "objdump-invalid"
                if (w32 >> 20) & 1 == 1
                    && (w32 >> 18) & 1 == 1
                    && (w32 >> 16) & 3 == 3
                    && (w32 >> 25) & 3 == 0 =>
            {
                return Some(("OD-DSP-STRICT", s("in a bundle: MM on a move from A1")))
            }
            "text" if theirs.contains(">>> 0x0") && ours_text.contains("<<< 0x0") => {
                return Some(("OD-SHIFT-ZERO", s("")))
            }
            _ => {}
        }
    }
    None
}
