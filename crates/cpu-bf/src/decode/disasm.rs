//! Disassembler: decoded instruction to text in a normalised syntax close to the PRM's (lower
//! case, operands as in the PRM's syntax column, immediates in hexadecimal, branch targets as
//! absolute addresses, slots of a multi-issue instruction joined by ` || `, one `;` at the end).

use super::{dsp, Insn, Operand, Reg, Slot, Syntax};

fn reg_half(r: Reg, h: char) -> String {
    match r {
        Reg::A0w => format!("a0.{h}"),
        Reg::A1w => format!("a1.{h}"),
        _ => format!("{}.{h}", r.name()),
    }
}

/// Hexadecimal with a sign: `0x1f`, `-0x10`.
pub(crate) fn hex(v: i64) -> String {
    if v < 0 {
        format!("-0x{:x}", v.unsigned_abs())
    } else {
        format!("0x{v:x}")
    }
}

fn operand(o: &Operand, addr: u32) -> String {
    match *o {
        Operand::Reg(r) => r.name().to_string(),
        Operand::Lo(r) => reg_half(r, 'l'),
        Operand::Hi(r) => reg_half(r, 'h'),
        Operand::Byte(r) => format!("{}.b", r.name()),
        Operand::Pair(r) => format!("r{}:{}", r.num() + 1, r.num()),
        Operand::Acc(n) => format!("a{n}"),
        Operand::AccPair => "a1:0".to_string(),
        Operand::Astat => "astat".to_string(),
        Operand::Imm(v) => hex(v),
        Operand::PcRel(off) => format!("0x{:x}", addr.wrapping_add(off as u32)),
        Operand::Abs(a) => format!("0x{a:x}"),
        Operand::DRange(n) => format!("r7:{n}"),
        Operand::PRange(n) => format!("p5:{n}"),
        Operand::Text(t) => t.to_string(),
    }
}

/// Text of one slot (no terminating `;`). `addr` is the address of the instruction.
pub fn format_slot(s: &Slot, addr: u32) -> String {
    match s.syntax {
        Syntax::Mac(ref t) => dsp::format(t),
        Syntax::Template(t) => {
            let mut out = String::with_capacity(t.len() + 16);
            let mut it = t.chars().peekable();
            while let Some(c) = it.next() {
                if c == '{' {
                    let mut n = 0usize;
                    for d in it.by_ref() {
                        if d == '}' {
                            break;
                        }
                        n = n * 10 + d.to_digit(10).unwrap_or(0) as usize;
                    }
                    if let Some(o) = &s.operands[n] {
                        out.push_str(&operand(o, addr));
                    }
                } else {
                    out.push(c);
                }
            }
            out
        }
    }
}

/// Text of an instruction at `addr`, ending in `;`.
pub fn format_insn(i: &Insn, addr: u32) -> String {
    let parts: Vec<String> = i.slots().iter().map(|s| format_slot(s, addr)).collect();
    format!("{};", parts.join(" || "))
}
