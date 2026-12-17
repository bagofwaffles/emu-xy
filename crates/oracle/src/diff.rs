//! The function oracle's comparison rules (`diff`, `diffCalls`), applied to a recorded result
//! (the oracle, "orig") and a candidate result (a CPU implementation's run, "cand"). The messages
//! are the oracle's own wording, so a difference reads the same here as in a `cand.out`.
//!
//! One check is stricter than the oracle's: the modelled ROM calls (`rom_model`) are compared by
//! entry, inputs (R0-R3, P0) and outputs. The oracle leaves them out of the call log because the
//! GCC candidate computes a quotient with libgcc instead of the ROM; a CPU running the same original
//! code must reach the same ROM entries with the same arguments, so here they are compared.

use std::collections::{BTreeSet, HashSet};

use crate::fixture::{Fixture, RunResult};
use crate::harness::Geometry;

fn hex_opt(b: &Option<Vec<u8>>) -> String {
    match b {
        Some(b) => crate::json::to_hex(b),
        None => "-".into(),
    }
}

fn str_opt(b: &Option<Vec<u8>>) -> String {
    match b {
        Some(b) => b.iter().map(|&c| c as char).collect(),
        None => "-".into(),
    }
}

/// `frame_bytes_frame_ptrs`: equal up to words that each point into the frame.
fn same_up_to_frame_ptrs(g: &Geometry, a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        let n = 4.min(a.len() - i);
        if a[i..i + n] == b[i..i + n] {
            i += 4;
            continue;
        }
        if n < 4 {
            return false;
        }
        let wa = u32::from_le_bytes([a[i], a[i + 1], a[i + 2], a[i + 3]]);
        let wb = u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        if !(g.in_frame(wa) && g.in_frame(wb)) {
            return false;
        }
        i += 4;
    }
    true
}

pub fn diff_calls(fx: &Fixture, g: &Geometry, a: &RunResult, b: &RunResult, d: &mut Vec<String>) {
    if a.calls.len() != b.calls.len() {
        let show = |r: &RunResult| {
            let v: Vec<String> = r
                .calls
                .iter()
                .map(|c| {
                    format!(
                        "{:08x}({})",
                        c.pc,
                        c.args
                            .iter()
                            .map(|x| format!("{:x},", x))
                            .collect::<String>()
                    )
                })
                .collect();
            format!("[{}]", v.join(", "))
        };
        d.push(format!(
            "calls {} vs {}: {} vs {}",
            a.calls.len(),
            b.calls.len(),
            show(a),
            show(b)
        ));
        return;
    }
    let rules = &fx.rules;
    let mut shown = 0;
    for (i, (ca, cb)) in a.calls.iter().zip(b.calls.iter()).enumerate() {
        if shown >= 6 {
            break;
        }
        if ca.pc != cb.pc {
            d.push(format!("call {} pc {:08x} vs {:08x}", i, ca.pc, cb.pc));
            shown += 1;
            continue;
        }
        let nargs = ca.args.len().min(cb.args.len());
        for j in 0..nargs {
            if shown >= 6 {
                break;
            }
            let fa = ca
                .frame_bytes
                .as_ref()
                .and_then(|f| f.get(j).cloned())
                .flatten();
            let fb = cb
                .frame_bytes
                .as_ref()
                .and_then(|f| f.get(j).cloned())
                .flatten();
            if (fa.is_some() || fb.is_some())
                && fa != fb
                && !(rules.frame_bytes_frame_ptrs
                    && match (&fa, &fb) {
                        (Some(x), Some(y)) => same_up_to_frame_ptrs(g, x, y),
                        _ => false,
                    })
            {
                d.push(format!(
                    "call {} {:08x} arg{} frame bytes {} vs {}",
                    i,
                    ca.pc,
                    j,
                    hex_opt(&fa),
                    hex_opt(&fb)
                ));
                shown += 1;
                continue;
            }
            let (xa, xb) = (ca.args[j], cb.args[j]);
            let (sa, sb) = (
                ca.content.get(j).cloned().flatten(),
                cb.content.get(j).cloned().flatten(),
            );
            if rules.arg_str_now && xa == xb && !g.in_frame(xa) && !g.in_blob(xa) && sa != sb {
                d.push(format!(
                    "call {} {:08x} arg{} string at the call \"{}\" vs \"{}\"",
                    i,
                    ca.pc,
                    j,
                    str_opt(&sa),
                    str_opt(&sb)
                ));
                shown += 1;
                continue;
            }
            if xa == xb {
                continue;
            }
            if sa.is_some() && sa == sb {
                continue; // same string bytes, different address
            }
            if g.in_frame(xa) && g.in_frame(xb) {
                continue; // each points into its own frame
            }
            d.push(format!(
                "call {} {:08x} arg{} {:x} vs {:x}",
                i, ca.pc, j, xa, xb
            ));
            shown += 1;
        }
        if (ca.data.is_some() || cb.data.is_some()) && ca.data != cb.data {
            shown += 1;
            if shown <= 6 {
                d.push(format!("call {} {:08x} written data differs", i, ca.pc));
            }
        }
    }
}

fn diff_rom(a: &RunResult, b: &RunResult, d: &mut Vec<String>) {
    if a.rom.len() != b.rom.len() {
        d.push(format!("rom calls {} vs {}", a.rom.len(), b.rom.len()));
        return;
    }
    let mut shown = 0;
    for (i, (ra, rb)) in a.rom.iter().zip(b.rom.iter()).enumerate() {
        if shown >= 6 {
            break;
        }
        if ra.pc != rb.pc {
            d.push(format!("rom {} pc {:08x} vs {:08x}", i, ra.pc, rb.pc));
            shown += 1;
            continue;
        }
        for (k, name) in ["R0", "R1", "R2", "R3", "P0"].iter().enumerate() {
            if ra.input[k] != rb.input[k] {
                d.push(format!(
                    "rom {} {:08x} {} in {} {:x} vs {:x}",
                    i, ra.pc, ra.op, name, ra.input[k], rb.input[k]
                ));
                shown += 1;
            }
        }
    }
}

/// Differences between the recorded run `a` (orig) and the candidate run `b` (cand); empty when
/// the case passes. `b.status != "ok"` is reported as the oracle reports a candidate fault.
pub fn diff(fx: &Fixture, a: &RunResult, b: &RunResult) -> Vec<String> {
    let g = Geometry::of(fx);
    let rules = &fx.rules;
    let mut d = Vec::new();
    if b.status != "ok" {
        d.push(format!("candidate: {}", b.status));
        if !b.unrecorded_reads.is_empty() {
            d.push(format!("unrecorded reads {:?}", b.unrecorded_reads));
        }
        diff_calls(fx, &g, a, b, &mut d);
        return d;
    }
    if !b.unrecorded_reads.is_empty() {
        d.push(format!("unrecorded reads {:?}", b.unrecorded_reads));
    }
    let mask: u64 = if fx.ret_bits >= 32 {
        0xffff_ffff
    } else {
        (1u64 << fx.ret_bits) - 1
    };
    if a.noreturn() != b.noreturn() {
        d.push(format!("noreturn {} vs {}", a.noreturn(), b.noreturn()));
    }
    let regs_line = |name: &str, d: &mut Vec<String>| {
        let (x, y) = (a.saved(name), b.saved(name));
        if x != y {
            let f = |v: Option<u64>| {
                v.map(|v| format!("{:x}", v))
                    .unwrap_or_else(|| "null".into())
            };
            d.push(format!("{} {} vs {}", name, f(x), f(y)));
        }
    };
    if !a.noreturn() && !b.noreturn() {
        let same_str = a.r0str.is_some() && a.r0str == b.r0str;
        if (a.r0 as u64 & mask) != (b.r0 as u64 & mask) && !same_str {
            d.push(format!(
                "R0 {:x} vs {:x}",
                a.r0 as u64 & mask,
                b.r0 as u64 & mask
            ));
        }
        if fx.ret_bits == 64 && a.r1 != b.r1 {
            d.push(format!("R1 {:x} vs {:x}", a.r1, b.r1));
        }
        for name in ["R4", "R5", "R6", "R7", "P3", "P4", "P5", "FP", "SP"] {
            regs_line(name, &mut d);
        }
        for name in &rules.regs_compared {
            regs_line(name, &mut d);
        }
        if rules.sys_imask {
            regs_line("IMASK", &mut d);
        }
    } else if a.idle_halt() && b.idle_halt() {
        for name in &rules.regs_compared {
            regs_line(name, &mut d);
        }
        if rules.sys_imask {
            regs_line("IMASK", &mut d);
        }
    }
    diff_calls(fx, &g, a, b, &mut d);
    if rules.rom_model {
        diff_rom(a, b, &mut d);
    }
    if !a.preserve_bad.is_empty() {
        d.push(format!(
            "orig preserve_regs (classification error) [{}]",
            a.preserve_bad.join(", ")
        ));
    }
    if !b.preserve_bad.is_empty() {
        d.push(format!(
            "cand preserve_regs [{}]",
            b.preserve_bad.join(", ")
        ));
    }
    for o in &a.oracle {
        d.push(format!("orig {}", o));
    }
    for o in &b.oracle {
        d.push(format!("cand {}", o));
    }
    let (ma, mb) = (a.mmr(), b.mmr());
    if ma != mb {
        d.push(format!("mmr [{}] vs [{}]", ma.join(", "), mb.join(", ")));
    }
    if a.seq != b.seq {
        let mut k = 0;
        while k < a.seq.len() && k < b.seq.len() && a.seq[k] == b.seq[k] {
            k += 1;
        }
        d.push(format!(
            "cache ops {} vs {}, first difference at {}: {} vs {}",
            a.seq.len(),
            b.seq.len(),
            k,
            a.seq.get(k).map(String::as_str).unwrap_or("-"),
            b.seq.get(k).map(String::as_str).unwrap_or("-")
        ));
    }
    if a.writes != b.writes {
        let keys: BTreeSet<u32> = a.writes.keys().chain(b.writes.keys()).copied().collect();
        let mut same: HashSet<u32> = HashSet::new();
        for (k, s) in &a.str_words {
            if b.str_words.get(k) == Some(s) {
                for q in 0..4 {
                    same.insert(k.wrapping_add(q));
                }
            }
        }
        if rules.mem_frame_ptrs {
            for &k in &keys {
                if k & 3 != 0 {
                    continue;
                }
                let word = |w: &std::collections::BTreeMap<u32, u8>| -> Option<u32> {
                    let mut v = 0u32;
                    for q in (0..4).rev() {
                        v = v << 8 | *w.get(&k.wrapping_add(q))? as u32;
                    }
                    Some(v)
                };
                if let (Some(va), Some(vb)) = (word(&a.writes), word(&b.writes)) {
                    if va != vb && g.in_frame(va) && g.in_frame(vb) {
                        for q in 0..4 {
                            same.insert(k.wrapping_add(q));
                        }
                    }
                }
            }
        }
        let mut shown = 0;
        for k in keys {
            if a.writes.get(&k) != b.writes.get(&k) && !same.contains(&k) {
                shown += 1;
                if shown <= 6 {
                    let f =
                        |v: Option<&u8>| v.map(|v| v.to_string()).unwrap_or_else(|| "null".into());
                    d.push(format!(
                        "mem {:08x} {} vs {}",
                        k,
                        f(a.writes.get(&k)),
                        f(b.writes.get(&k))
                    ));
                }
            }
        }
    }
    d
}
