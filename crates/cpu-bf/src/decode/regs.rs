//! Architectural registers, ASTAT bits and resource sets.
//!
//! Register names and encodings follow the PRM's register types (ADSP-BF7xx Blackfin+ Processor
//! Programming Reference rev 1.0, "Instruction Page Tables", pp. 8-342 to 8-350, PDF pp. 638-647).
//! ASTAT bit positions follow the Arithmetic Status Register description (PRM p. 2-47) and the CBIT
//! encode table (p. 8-246), whose codes are the bit numbers.

use core::fmt;

/// An architectural register or ASTAT bit: the unit of the read and write sets.
///
/// The numbering is internal (it indexes [`ResSet`]); it is not an encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum Reg {
    R0,
    R1,
    R2,
    R3,
    R4,
    R5,
    R6,
    R7,
    P0,
    P1,
    P2,
    P3,
    P4,
    P5,
    Sp,
    Fp,
    I0,
    I1,
    I2,
    I3,
    M0,
    M1,
    M2,
    M3,
    B0,
    B1,
    B2,
    B3,
    L0,
    L1,
    L2,
    L3,
    /// A0.X (bits 39:32 of accumulator 0)
    A0x,
    /// A0.W (bits 31:0 of accumulator 0)
    A0w,
    A1x,
    A1w,
    // ASTAT bits, each its own resource
    Az,
    An,
    Ac0Copy,
    VCopy,
    Cc,
    Aq,
    RndMod,
    Ac0,
    Ac1,
    Av0,
    Av0s,
    Av1,
    Av1s,
    V,
    Vs,
    Rets,
    Lc0,
    Lt0,
    Lb0,
    Lc1,
    Lt1,
    Lb1,
    Cycles,
    Cycles2,
    Usp,
    Seqstat,
    Syscfg,
    Reti,
    Retx,
    Retn,
    Rete,
    Emudat,
    /// IMASK (read and written by CLI and STI)
    Imask,
}

/// Number of [`Reg`] values.
pub const NREG: usize = Reg::Imask as usize + 1;

const ALL: [Reg; NREG] = {
    use Reg::*;
    [
        R0, R1, R2, R3, R4, R5, R6, R7, P0, P1, P2, P3, P4, P5, Sp, Fp, I0, I1, I2, I3, M0, M1, M2,
        M3, B0, B1, B2, B3, L0, L1, L2, L3, A0x, A0w, A1x, A1w, Az, An, Ac0Copy, VCopy, Cc, Aq,
        RndMod, Ac0, Ac1, Av0, Av0s, Av1, Av1s, V, Vs, Rets, Lc0, Lt0, Lb0, Lc1, Lt1, Lb1, Cycles,
        Cycles2, Usp, Seqstat, Syscfg, Reti, Retx, Retn, Rete, Emudat, Imask,
    ]
};

/// The ASTAT bits with their bit numbers in ASTAT (PRM p. 2-47).
pub const ASTAT_BITS: [(Reg, u8); 15] = [
    (Reg::Az, 0),
    (Reg::An, 1),
    (Reg::Ac0Copy, 2),
    (Reg::VCopy, 3),
    (Reg::Cc, 5),
    (Reg::Aq, 6),
    (Reg::RndMod, 8),
    (Reg::Ac0, 12),
    (Reg::Ac1, 13),
    (Reg::Av0, 16),
    (Reg::Av0s, 17),
    (Reg::Av1, 18),
    (Reg::Av1s, 19),
    (Reg::V, 24),
    (Reg::Vs, 25),
];

impl Reg {
    /// Register from its internal index.
    pub fn from_index(i: usize) -> Reg {
        ALL[i]
    }
    /// D register n (DREG, p. 8-343).
    pub fn d(n: u32) -> Reg {
        ALL[(n & 7) as usize]
    }
    /// P register n, with 6 = SP and 7 = FP (PREG, p. 8-348).
    pub fn p(n: u32) -> Reg {
        ALL[8 + (n & 7) as usize]
    }
    /// I register n (IREG, p. 8-346).
    pub fn i(n: u32) -> Reg {
        ALL[16 + (n & 3) as usize]
    }
    /// M register n (MREG, p. 8-347).
    pub fn m(n: u32) -> Reg {
        ALL[20 + (n & 3) as usize]
    }
    /// B register n (BREG, p. 8-342).
    pub fn b(n: u32) -> Reg {
        ALL[24 + (n & 3) as usize]
    }
    /// L register n (LREG, p. 8-346).
    pub fn l(n: u32) -> Reg {
        ALL[28 + (n & 3) as usize]
    }
    /// The register file index within its group (D n, P n, I n, ...).
    pub fn num(self) -> u32 {
        let i = self as u32;
        match i {
            0..=15 => i & 7,
            16..=31 => i & 3,
            _ => 0,
        }
    }
    pub fn is_dreg(self) -> bool {
        (self as u8) < 8
    }
    pub fn is_preg(self) -> bool {
        (8..16).contains(&(self as u8))
    }
    pub fn is_ireg(self) -> bool {
        (16..20).contains(&(self as u8))
    }
    /// True for an ASTAT bit.
    pub fn is_astat_bit(self) -> bool {
        (Reg::Az as u8..=Reg::Vs as u8).contains(&(self as u8))
    }
    /// Assembler name, lower case as in the PRM's register type tables.
    pub fn name(self) -> &'static str {
        use Reg::*;
        match self {
            R0 => "r0",
            R1 => "r1",
            R2 => "r2",
            R3 => "r3",
            R4 => "r4",
            R5 => "r5",
            R6 => "r6",
            R7 => "r7",
            P0 => "p0",
            P1 => "p1",
            P2 => "p2",
            P3 => "p3",
            P4 => "p4",
            P5 => "p5",
            Sp => "sp",
            Fp => "fp",
            I0 => "i0",
            I1 => "i1",
            I2 => "i2",
            I3 => "i3",
            M0 => "m0",
            M1 => "m1",
            M2 => "m2",
            M3 => "m3",
            B0 => "b0",
            B1 => "b1",
            B2 => "b2",
            B3 => "b3",
            L0 => "l0",
            L1 => "l1",
            L2 => "l2",
            L3 => "l3",
            A0x => "a0.x",
            A0w => "a0.w",
            A1x => "a1.x",
            A1w => "a1.w",
            Az => "az",
            An => "an",
            Ac0Copy => "ac0_copy",
            VCopy => "v_copy",
            Cc => "cc",
            Aq => "aq",
            RndMod => "rnd_mod",
            Ac0 => "ac0",
            Ac1 => "ac1",
            Av0 => "av0",
            Av0s => "av0s",
            Av1 => "av1",
            Av1s => "av1s",
            V => "v",
            Vs => "vs",
            Rets => "rets",
            Lc0 => "lc0",
            Lt0 => "lt0",
            Lb0 => "lb0",
            Lc1 => "lc1",
            Lt1 => "lt1",
            Lb1 => "lb1",
            Cycles => "cycles",
            Cycles2 => "cycles2",
            Usp => "usp",
            Seqstat => "seqstat",
            Syscfg => "syscfg",
            Reti => "reti",
            Retx => "retx",
            Retn => "retn",
            Rete => "rete",
            Emudat => "emudat",
            Imask => "imask",
        }
    }
    /// The ASTAT bit for a CBIT code (p. 8-246); `None` for codes the table does not list
    /// (it lists az, an, aq, rnd_mod, ac0, ac1, av0, av0s, av1, av1s, v, vs: not ac0_copy,
    /// v_copy or cc).
    pub fn astat_bit(code: u32) -> Option<Reg> {
        const CBIT: [u32; 12] = [0, 1, 6, 8, 12, 13, 16, 17, 18, 19, 24, 25];
        if !CBIT.contains(&code) {
            return None;
        }
        ASTAT_BITS
            .iter()
            .find(|(_, b)| u32::from(*b) == code)
            .map(|(r, _)| *r)
    }
}

impl fmt::Display for Reg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// A set of [`Reg`]s (registers and individual ASTAT bits).
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct ResSet(pub u128);

impl ResSet {
    pub const EMPTY: ResSet = ResSet(0);

    pub const fn of(r: Reg) -> ResSet {
        ResSet(1u128 << r as u8)
    }
    pub fn insert(&mut self, r: Reg) {
        self.0 |= 1u128 << r as u8;
    }
    pub fn contains(self, r: Reg) -> bool {
        self.0 & (1u128 << r as u8) != 0
    }
    pub fn union(self, o: ResSet) -> ResSet {
        ResSet(self.0 | o.0)
    }
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }
    /// Every ASTAT bit (what a whole-ASTAT read or write touches).
    pub fn astat() -> ResSet {
        let mut s = ResSet::EMPTY;
        for (r, _) in ASTAT_BITS {
            s.insert(r);
        }
        s
    }
    /// Both halves of an accumulator (n = 0 or 1).
    pub fn acc(n: u32) -> ResSet {
        if n == 0 {
            ResSet::of(Reg::A0x).union(ResSet::of(Reg::A0w))
        } else {
            ResSet::of(Reg::A1x).union(ResSet::of(Reg::A1w))
        }
    }
    pub fn iter(self) -> impl Iterator<Item = Reg> {
        (0..NREG)
            .filter(move |i| self.0 & (1u128 << i) != 0)
            .map(Reg::from_index)
    }
}

impl fmt::Debug for ResSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

impl FromIterator<Reg> for ResSet {
    fn from_iter<T: IntoIterator<Item = Reg>>(iter: T) -> Self {
        let mut s = ResSet::EMPTY;
        for r in iter {
            s.insert(r);
        }
        s
    }
}
