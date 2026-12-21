//! The register map the stub offers: every field of [`cpu_api::Regs`] in its declaration order,
//! numbered from 0, and the XML target description that names them (GDB manual, "Target
//! Descriptions"). The `g` packet is these registers in this order, each little-endian.
//!
//! Widths: 32 bits for everything but `A0`/`A1`, which the PRM gives as 40-bit accumulators
//! (Computational Units, "the Blackfin+ processor core contains ... two 40-bit accumulators");
//! they are offered as 64-bit registers and a write keeps the low 40 bits.
//!
//! GNU GDB's own `bfin` architecture does not read a register description: it has a fixed set of
//! 54 registers, numbered its own way, and refuses a `g` packet of any other size. [`Layout`]
//! holds both; the stub gives GNU GDB its own ([`Layout::Gnu`]) and every other client the
//! numbering above ([`Layout::Full`]).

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

/// A client's register numbering.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Layout {
    /// Every register, numbered as [`NAMES`] and described by [`target_xml`].
    #[default]
    Full,
    /// GNU GDB's `bfin` registers, numbered as [`GNU_NAMES`], all 32 bits wide.
    Gnu,
}

/// The registers GNU GDB's `bfin` architecture has, in its numbering (GDB's `maintenance print
/// remote-registers` after `set architecture bfin`). It has no `ipend`, `ilat` or `imask`, and
/// holds an accumulator as its extension (`a0x`: bits 39:32) and its word (`a0w`: bits 31:0).
pub const GNU_NAMES: [&str; 54] = [
    "r0", "r1", "r2", "r3", "r4", "r5", "r6", "r7", "p0", "p1", "p2", "p3", "p4", "p5", "sp", "fp",
    "i0", "i1", "i2", "i3", "m0", "m1", "m2", "m3", "b0", "b1", "b2", "b3", "l0", "l1", "l2", "l3",
    "a0x", "a0w", "a1x", "a1w", "astat", "rets", "lc0", "lt0", "lb0", "lc1", "lt1", "lb1",
    "cycles", "cycles2", "usp", "seqstat", "syscfg", "reti", "retx", "retn", "rete", "pc",
];

/// GNU GDB's number of the PC.
pub const GNU_PC: usize = GNU_NAMES.len() - 1;

/// What GNU GDB's register `n` is of ours: the number, and for an accumulator's part whether it
/// is the extension.
fn gnu(n: usize) -> Option<(usize, Option<bool>)> {
    let name = *GNU_NAMES.get(n)?;
    let (name, ext) = match name {
        "a0x" => ("a0", Some(true)),
        "a0w" => ("a0", Some(false)),
        "a1x" => ("a1", Some(true)),
        "a1w" => ("a1", Some(false)),
        name => (name, None),
    };
    Some((NAMES.iter().position(|&x| x == name)?, ext))
}

impl Layout {
    /// The layout for a client by its `qSupported` packet. `qRelocInsn+` is GNU GDB's own
    /// feature, which it always announces.
    pub fn of_client(q_supported: &str) -> Layout {
        if q_supported.contains("qRelocInsn+") {
            Layout::Gnu
        } else {
            Layout::Full
        }
    }

    /// Number of registers.
    pub fn count(self) -> usize {
        match self {
            Layout::Full => COUNT,
            Layout::Gnu => GNU_NAMES.len(),
        }
    }

    /// Register `n` as little-endian bytes. An accumulator's extension reads sign-extended, as
    /// the core moves it to a data register.
    pub fn get(self, r: &Regs, n: usize) -> Option<Vec<u8>> {
        if self == Layout::Full {
            return get(r, n);
        }
        let (own, part) = gnu(n)?;
        let b = get(r, own)?;
        Some(match part {
            None => b,
            Some(false) => b[..4].to_vec(),
            Some(true) => i32::from(b[4] as i8).to_le_bytes().to_vec(),
        })
    }

    /// Set register `n` from little-endian bytes of its exact size; `false` if the number or
    /// size is wrong. An accumulator's extension keeps its low 8 bits.
    pub fn set(self, r: &mut Regs, n: usize, bytes: &[u8]) -> bool {
        if self == Layout::Full {
            return set(r, n, bytes);
        }
        let Some((own, part)) = gnu(n) else {
            return false;
        };
        let Some(ext) = part else {
            return set(r, own, bytes);
        };
        let (Some(mut b), 4) = (get(r, own), bytes.len()) else {
            return false;
        };
        if ext {
            b[4] = bytes[0];
        } else {
            b[..4].copy_from_slice(bytes);
        }
        set(r, own, &b)
    }

    /// The `g` packet's payload bytes (before hex encoding).
    pub fn all(self, r: &Regs) -> Vec<u8> {
        (0..self.count())
            .flat_map(|n| self.get(r, n).unwrap())
            .collect()
    }

    /// Set every register from a `G` payload; `false` (nothing changed) if the length is wrong.
    pub fn set_all(self, r: &mut Regs, bytes: &[u8]) -> bool {
        if self == Layout::Full {
            return set_all(r, bytes);
        }
        if bytes.len() != 4 * self.count() {
            return false;
        }
        for (n, b) in bytes.chunks(4).enumerate() {
            self.set(r, n, b);
        }
        true
    }

    /// The target description. GNU GDB takes only the architecture's name from it, and warns
    /// about registers in one.
    pub fn target_xml(self) -> String {
        match self {
            Layout::Full => target_xml(),
            Layout::Gnu => "<?xml version=\"1.0\"?>\n<!DOCTYPE target SYSTEM \"gdb-target.dtd\">\n\
                            <target version=\"1.0\">\n  <architecture>bfin</architecture>\n\
                            </target>\n"
                .to_string(),
        }
    }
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
    fn gnu_gdb_has_its_own_numbering() {
        let g = Layout::Gnu;
        let mut r = Regs::default();
        for n in 0..g.count() {
            let v = (0x0101_0101 * (n as u32 + 1)).to_le_bytes();
            assert!(g.set(&mut r, n, &v), "{n}");
        }
        assert_eq!(r.p[5], 0x0e0e_0e0e);
        assert_eq!(r.i[0], 0x1111_1111, "16 is i0, not usp");
        assert_eq!((r.b[0], r.l[0]), (0x1919_1919, 0x1d1d_1d1d), "b before l");
        assert_eq!((r.a0, r.a1), (0x21_2222_2222, 0x23_2424_2424));
        assert_eq!((r.rets, r.lc[1]), (0x2626_2626, 0x2a2a_2a2a));
        assert_eq!((r.usp, r.pc), (0x2f2f_2f2f, 0x3636_3636));
        // 54 registers of 4 bytes: the size GDB insists on
        let all = g.all(&r);
        assert_eq!(all.len(), 216);
        let mut back = Regs::default();
        assert!(g.set_all(&mut back, &all));
        assert_eq!(back, r);
        assert!(!g.set_all(&mut back, &all[4..]));
        assert!(!g.set(&mut r, 54, &[0; 4]) && g.get(&r, 54).is_none());
        // the extension is 8 bits, read sign-extended
        assert!(g.set(&mut r, 32, &[0x80, 0xff, 0xff, 0xff]));
        assert_eq!(r.a0, 0x80_2222_2222);
        assert_eq!(g.get(&r, 32).unwrap(), [0x80, 0xff, 0xff, 0xff]);
        assert!(!g.target_xml().contains("<reg "));
    }

    #[test]
    fn xml_names_every_register_once() {
        let x = target_xml();
        assert_eq!(x.matches("<reg ").count(), COUNT);
        assert!(x.contains("<reg name=\"pc\" bitsize=\"32\" type=\"code_ptr\" regnum=\"54\""));
        assert!(x.contains("<reg name=\"a1\" bitsize=\"64\""));
    }
}
