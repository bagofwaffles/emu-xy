//! The register map the stub offers: every field of [`cpu_api::Regs`] in its declaration order,
//! numbered from 0, and the XML target description that names them (GDB manual, "Target
//! Descriptions"). The `g` packet is these registers in this order, each little-endian.
//!
//! Widths: 32 bits for everything but `A0`/`A1`, which the PRM gives as 40-bit accumulators
//! (Computational Units, "the Blackfin+ processor core contains ... two 40-bit accumulators");
//! they are offered as 64-bit registers and a write keeps the low 40 bits.

use cpu_api::Regs;

/// Mask of an accumulator's 40 bits.
const ACC_MASK: u64 = (1 << 40) - 1;

/// Register names in `Regs` order; the index is the GDB register number.
pub const NAMES: [&str; 55] = [
    "r0", "r1", "r2", "r3", "r4", "r5", "r6", "r7", "p0", "p1", "p2", "p3", "p4", "p5", "sp", "fp",
    "usp", "i0", "i1", "i2", "i3", "m0", "m1", "m2", "m3", "l0", "l1", "l2", "l3", "b0", "b1",
    "b2", "b3", "a0", "a1", "astat", "lc0", "lc1", "lt0", "lt1", "lb0", "lb1", "rets", "reti",
    "retx", "retn", "rete", "seqstat", "syscfg", "cycles", "cycles2", "ipend", "ilat", "imask",
    "pc",
];

/// Number of registers.
pub const COUNT: usize = NAMES.len();

/// GDB register number of the PC.
pub const PC: usize = COUNT - 1;

enum Slot<'a> {
    W(&'a mut u32),
    A(&'a mut u64),
}

fn slot(r: &mut Regs, n: usize) -> Option<Slot<'_>> {
    use Slot::{A, W};
    Some(match n {
        0..=7 => W(&mut r.r[n]),
        8..=13 => W(&mut r.p[n - 8]),
        14 => W(&mut r.sp),
        15 => W(&mut r.fp),
        16 => W(&mut r.usp),
        17..=20 => W(&mut r.i[n - 17]),
        21..=24 => W(&mut r.m[n - 21]),
        25..=28 => W(&mut r.l[n - 25]),
        29..=32 => W(&mut r.b[n - 29]),
        33 => A(&mut r.a0),
        34 => A(&mut r.a1),
        35 => W(&mut r.astat),
        36..=37 => W(&mut r.lc[n - 36]),
        38..=39 => W(&mut r.lt[n - 38]),
        40..=41 => W(&mut r.lb[n - 40]),
        42 => W(&mut r.rets),
        43 => W(&mut r.reti),
        44 => W(&mut r.retx),
        45 => W(&mut r.retn),
        46 => W(&mut r.rete),
        47 => W(&mut r.seqstat),
        48 => W(&mut r.syscfg),
        49 => W(&mut r.cycles),
        50 => W(&mut r.cycles2),
        51 => W(&mut r.ipend),
        52 => W(&mut r.ilat),
        53 => W(&mut r.imask),
        54 => W(&mut r.pc),
        _ => return None,
    })
}

/// Size of register `n` in bytes.
pub fn size(n: usize) -> Option<usize> {
    match n {
        33 | 34 => Some(8),
        _ if n < COUNT => Some(4),
        _ => None,
    }
}

/// Register `n` as little-endian bytes.
pub fn get(r: &Regs, n: usize) -> Option<Vec<u8>> {
    let mut c = r.clone();
    Some(match slot(&mut c, n)? {
        Slot::W(v) => v.to_le_bytes().to_vec(),
        Slot::A(v) => v.to_le_bytes().to_vec(),
    })
}

/// Set register `n` from little-endian bytes of its exact size; `false` if the number or size
/// is wrong.
pub fn set(r: &mut Regs, n: usize, bytes: &[u8]) -> bool {
    match slot(r, n) {
        Some(Slot::W(v)) if bytes.len() == 4 => {
            *v = u32::from_le_bytes(bytes.try_into().unwrap());
            true
        }
        Some(Slot::A(v)) if bytes.len() == 8 => {
            *v = u64::from_le_bytes(bytes.try_into().unwrap()) & ACC_MASK;
            true
        }
        _ => false,
    }
}

/// The `g` packet's payload bytes (before hex encoding).
pub fn all(r: &Regs) -> Vec<u8> {
    (0..COUNT).flat_map(|n| get(r, n).unwrap()).collect()
}

/// Set every register from a `G` payload; `false` (nothing changed) if the length is wrong.
pub fn set_all(r: &mut Regs, bytes: &[u8]) -> bool {
    let total: usize = (0..COUNT).map(|n| size(n).unwrap()).sum();
    if bytes.len() != total {
        return false;
    }
    let mut off = 0;
    for n in 0..COUNT {
        let s = size(n).unwrap();
        set(r, n, &bytes[off..off + s]);
        off += s;
    }
    true
}

/// The XML target description (`qXfer:features:read:target.xml`).
pub fn target_xml() -> String {
    let mut x = String::from(
        "<?xml version=\"1.0\"?>\n<!DOCTYPE target SYSTEM \"gdb-target.dtd\">\n\
         <target version=\"1.0\">\n  <architecture>bfin</architecture>\n  \
         <feature name=\"org.emu-xy.bfin.core\">\n",
    );
    for (n, name) in NAMES.iter().enumerate() {
        let (bits, ty, group) = match n {
            33 | 34 => (64, "uint64", "general"),
            14..=16 => (32, "data_ptr", "general"),
            PC => (32, "code_ptr", "general"),
            0..=41 => (32, "uint32", "general"),
            _ => (32, "uint32", "system"),
        };
        x.push_str(&format!(
            "    <reg name=\"{name}\" bitsize=\"{bits}\" type=\"{ty}\" regnum=\"{n}\" group=\"{group}\"/>\n"
        ));
    }
    x.push_str("  </feature>\n</target>\n");
    x
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_field_round_trips_in_order() {
        let mut r = Regs::default();
        for n in 0..COUNT {
            let s = size(n).unwrap();
            let v: Vec<u8> = (0..s).map(|i| (n * 8 + i) as u8 + 1).collect();
            assert!(set(&mut r, n, &v));
        }
        // Spot checks against the struct: declaration order is the numbering.
        assert_eq!(r.r[0], u32::from_le_bytes([1, 2, 3, 4]));
        assert_eq!(get(&r, 16).unwrap(), r.usp.to_le_bytes());
        assert_eq!(get(&r, 37).unwrap(), r.lc[1].to_le_bytes());
        assert_eq!(get(&r, PC).unwrap(), r.pc.to_le_bytes());
        assert_eq!(r.a0 >> 40, 0, "accumulator writes keep 40 bits");
        let g = all(&r);
        assert_eq!(g.len(), 53 * 4 + 2 * 8);
        let mut back = Regs::default();
        assert!(set_all(&mut back, &g));
        assert_eq!(back, r);
        assert!(!set_all(&mut back, &g[1..]));
        assert!(!set(&mut back, COUNT, &[0; 4]));
        assert!(!set(&mut back, 0, &[0; 8]));
    }

    #[test]
    fn xml_names_every_register_once() {
        let x = target_xml();
        assert_eq!(x.matches("<reg ").count(), COUNT);
        assert!(x.contains("<reg name=\"pc\" bitsize=\"32\" type=\"code_ptr\" regnum=\"54\""));
        assert!(x.contains("<reg name=\"a1\" bitsize=\"64\""));
    }
}
