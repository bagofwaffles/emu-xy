//! Blackfin+ instruction decoder (`docs/decoder.md`).
//!
//! Written from ADI's ADSP-BF7xx Blackfin+ Processor Programming Reference, revision 1.0 (October
//! 2016), chapter 8: the instruction page tables (pp. 8-243 to 8-350) give the encodings, the
//! instruction reference pages (pp. 8-2 to 8-242) give the operation names, ASTAT effects and
//! semantics, and "Issuing Parallel Instructions" (pp. 8-351 to 8-357) gives the multi-issue rules.
//! `docs/decoder.md` maps every table here to its PRM page and lists the decisions taken where the
//! PRM is ambiguous.
//!
//! Instruction words are numbered as the PRM draws them: the first 16-bit parcel in memory holds
//! the most significant bits. A 32-bit instruction is `(hw0 << 16) | hw1` and a 64-bit one
//! `(hw0 << 48) | (hw1 << 32) | (hw2 << 16) | hw3`, each parcel little-endian in memory.

mod disasm;
mod dsp;
mod engine;
mod feat;
pub use feat::Feat;
pub(crate) use feat::F;
mod ops;
mod regs;
mod tables;
mod timing;

pub use disasm::format_insn;
pub use dsp::{MacKind, MacText};
pub use ops::Op;
pub use regs::{Reg, ResSet, ASTAT_BITS, NREG};
pub use timing::TimingClass;

/// An operand, already decoded: registers identified, immediates sign- or zero-extended and
/// scaled as the PRM's constant types specify.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Operand {
    /// A whole register (`r0`, `p5`, `lc0`, `astat`, ...).
    Reg(Reg),
    /// Low half (`r0.l`, `i1.l`, `a0.l` = `Lo(A0w)`).
    Lo(Reg),
    /// High half (`r0.h`, `a1.h` = `Hi(A1w)`).
    Hi(Reg),
    /// Low byte of a D register (`r0.b`, DREG_B).
    Byte(Reg),
    /// A register pair `r(n+1):n` (DREG_PAIR); holds the even register.
    Pair(Reg),
    /// A whole 40-bit accumulator, `a0` or `a1`.
    Acc(u8),
    /// The accumulator pair `a1:0` used by the 32-bit and complex MACs.
    AccPair,
    /// The whole ASTAT register (as a move source or destination).
    Astat,
    /// An immediate, extended and scaled.
    Imm(i64),
    /// A PC-relative target: byte offset from the address of the instruction.
    PcRel(i64),
    /// An absolute address or target.
    Abs(u32),
    /// `r7:n` (DREG_RANGE).
    DRange(u8),
    /// `p5:n` (PREG_RANGE).
    PRange(u8),
    /// Option or keyword text chosen by an encoding field (may be empty).
    Text(&'static str),
}

/// Memory access kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MemKind {
    Load,
    Store,
    /// Exclusive load (`(excl)`, PRM pp. 8-181, 7-31).
    LoadExcl,
    /// Exclusive store, result in CC (pp. 8-199, 7-31).
    StoreExcl,
    /// Atomic read-modify-write (TESTSET, p. 8-162).
    ReadModifyWrite,
    /// Cache line operation (PREFETCH, FLUSH, FLUSHINV, IFLUSH; p. 8-155): no data transfer.
    CacheLine,
}

/// A data memory access made by one operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MemAccess {
    pub kind: MemKind,
    /// Bytes per access: 1, 2 or 4 (32 for a cache line).
    pub width: u8,
    /// Number of accesses (several for push or pop multiple and LINK/UNLINK; 0 when it depends on
    /// a register value, which never happens in this ISA).
    pub count: u8,
}

/// Branch target of a control-flow operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Target {
    /// PC-relative: byte offset from the instruction's address.
    PcRel(i64),
    /// Absolute address.
    Abs(u32),
    /// Absolute, from a P register: `jump (p0)`.
    Reg(Reg),
    /// PC-relative, offset in a P register: `jump (pc + p0)`.
    PcPlusReg(Reg),
}

/// Control-flow class.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Flow {
    /// Falls through to the next instruction.
    Seq,
    /// Unconditional jump.
    Jump(Target),
    /// Jump taken when CC equals `when_cc`; `bp` is the static branch-prediction bit (p. 8-125).
    CondJump {
        target: Target,
        when_cc: bool,
        bp: bool,
    },
    /// Call: writes RETS with the address of the next instruction.
    Call(Target),
    /// Return through RETS, RETI, RETX, RETN or RETE.
    Return(Reg),
    /// Hardware loop setup: loop `lc` (0 or 1), top and bottom as byte offsets from this
    /// instruction.
    LoopSetup { lc: u8, top: i64, bottom: i64 },
    /// Raises an event (RAISE, EXCPT, EMUEXCPT) or waits for one (IDLE): the next instruction is
    /// sequential but an event may intervene.
    Event,
}

/// The Blackfin+ revision marker of an encoding: `Base` where the PRM's tables carry no "Rev"
/// entry and the encoding class exists on Blackfin, otherwise the PRM's revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Rev {
    Base,
    /// Blackfin+ 64-bit instruction class (Multi table "MAIN64", Rev 2.0) or a table row marked
    /// 2.0.
    V2_0,
    V2_1,
    V2_1_1,
    V2_2,
}

/// The syntax of an operation: a template over its operands, or the multiply-accumulate grammar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Syntax {
    /// `{n}` is replaced by operand n.
    Template(&'static str),
    /// Dsp32Mac / Dsp32Mult text, produced by the MAC formatter from the fields.
    Mac(dsp::MacText),
}

/// One decoded operation: a whole instruction, or one slot of a multi-issue instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Slot {
    pub op: Op,
    /// Encoding length of this operation in bytes: 2, 4 or 8.
    pub len: u8,
    /// The encoding (PRM bit numbering; for 2 bytes the low 16 bits hold the parcel).
    pub raw: u64,
    /// Name of the PRM instruction page table the encoding came from (ALU2op, Dsp32Alu, ...).
    pub group: &'static str,
    pub syntax: Syntax,
    pub operands: [Option<Operand>; 8],
    /// Registers and ASTAT bits read.
    pub reads: ResSet,
    /// Registers and ASTAT bits written.
    pub writes: ResSet,
    pub mem: Option<MemAccess>,
    pub flow: Flow,
    pub timing: TimingClass,
    pub rev: Rev,
    /// Encoding may appear in a 16-bit slot of a multi-issue instruction (Table 8-34, p. 8-355).
    pub slot16_ok: bool,
    /// The interpreter's syntax tests, answered at decode time ([`feat`]).
    pub feat: Feat,
}

impl Slot {
    /// Syntax test `f` on this slot, from the bits resolved at decode time.
    #[inline]
    pub(crate) fn has(&self, f: F) -> bool {
        let r = self.feat.get(f);
        debug_assert_eq!(r, feat::test(self, f), "{f:?} on {:?}", self.syntax);
        r
    }

    pub fn operands(&self) -> impl Iterator<Item = &Operand> {
        self.operands.iter().flatten()
    }
}

/// A multi-issue rule of PRM pp. 8-351 to 8-357 that a bundle breaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IssueViolation {
    /// The 32-bit operation is not listed in Table 8-33.
    Slot32NotListed,
    /// A 16-bit operation is not listed in Table 8-34.
    Slot16NotListed(u8),
    /// Both 16-bit operations are stores ("Only one of the 16-bit instructions can be a store").
    TwoStores,
    /// A P-register load outside 16-bit slot 0, or two P-register loads.
    PregLoadSlot,
    /// Shift or rotate in the 32-bit slot with a store using Preg + offset (Table 8-33 note 1).
    ShiftWithPregOffsetStore,
    /// Search may only be issued with one 16-bit load through P0 and one 16-bit NOP (p. 8-35).
    SearchCompanions,
}

impl IssueViolation {
    /// Whether the decoder rejects a bundle for this rule. Table 8-33 membership and its shift or
    /// rotate footnote are advisory: the shipped firmware, built with ADI's compiler, issues
    /// `Rx = ROT Ry BY 0` in parallel with `[FP + offset] = Rz` (observed: OS and bootloader L1
    /// code, see `docs/decoder.md`), and Table 8-33 omits operations objdump and the PRM's own
    /// examples issue in parallel.
    pub fn enforced(self) -> bool {
        !matches!(
            self,
            IssueViolation::Slot32NotListed | IssueViolation::ShiftWithPregOffsetStore
        )
    }
}

/// A decoded instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Insn {
    /// Length in bytes: 2, 4 or 8.
    pub len: u8,
    /// True for a multi-issue instruction (32-bit slot plus two 16-bit slots, p. 8-351).
    pub bundle: bool,
    /// The operation, or the three slots of a bundle in issue order (32-bit, 16-bit slot 0,
    /// 16-bit slot 1). Only `slots[..nslots]` are meaningful.
    pub slots: [Slot; 3],
    pub nslots: u8,
    /// Union of the slots' read sets.
    pub reads: ResSet,
    /// Union of the slots' write sets.
    pub writes: ResSet,
    /// Multi-issue rules the bundle breaks: always empty in an `Ok` result; filled in the `Insn`
    /// carried by [`DecodeError::IllegalCombination`].
    pub violations: [Option<IssueViolation>; 4],
    /// PRM multi-issue rules the bundle breaks that are not enforced because the firmware breaks
    /// them (Table 8-33 membership, the Table 8-33 shift/store footnote); see `docs/decoder.md`.
    pub advisories: [Option<IssueViolation>; 4],
}

impl Insn {
    pub fn slots(&self) -> &[Slot] {
        &self.slots[..self.nslots as usize]
    }
    /// Control-flow class of the instruction (only the 32-bit and single forms branch).
    pub fn flow(&self) -> Flow {
        self.slots[0].flow
    }
    /// Memory accesses of all slots.
    pub fn mem(&self) -> impl Iterator<Item = MemAccess> + '_ {
        self.slots().iter().filter_map(|s| s.mem)
    }
    /// Timing class of the instruction: the first slot's for a single instruction; for a bundle the
    /// class of the slot the timing model must treat as slowest is not decided here, so all three
    /// slots keep their own and this returns slot 0's.
    pub fn timing(&self) -> TimingClass {
        self.slots[0].timing
    }
}

/// Why a bit pattern does not decode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// Fewer bytes than the instruction needs.
    Truncated { need: u8 },
    /// No PRM encoding matches; `len` is the length the first parcel announces (Multi table,
    /// p. 8-326).
    Invalid { len: u8 },
    /// A multi-issue instruction whose three slots decode but whose combination breaks a rule of
    /// "Issuing Parallel Instructions" (pp. 8-351 to 8-357); the decoded bundle and the rules it
    /// breaks are in the boxed [`Insn`] (`violations`).
    IllegalCombination(Box<Insn>),
}

/// Length announced by the first 16-bit parcel (Multi table, PRM p. 8-326): `0----` and `10---`
/// are 16-bit, `11011` is 64-bit, `11001` is a multi-issue instruction, the rest 32-bit.
pub fn parcel_len(hw0: u16) -> u8 {
    let top5 = hw0 >> 11;
    if top5 & 0b10000 == 0 || top5 & 0b11000 == 0b10000 {
        2
    } else if top5 == 0b11011 || top5 == 0b11001 {
        8
    } else {
        4
    }
}

/// Decode one instruction from `bytes` (little-endian parcels).
pub fn decode(bytes: &[u8]) -> Result<Insn, DecodeError> {
    engine::decode(bytes)
}

/// The PRM instruction page table a first parcel belongs to, from the fixed bits of the
/// figures (pp. 8-243 to 8-334). Used to group comparison results; a parcel no figure covers
/// gives `"none"`.
pub fn table_of(hw0: u16) -> &'static str {
    const T16: &[(u16, u16, &str)] = &[
        (0xffff, 0x0000, "NOP16"),
        (0xff00, 0x0000, "ProgCtrl"),
        (0xff80, 0x0100, "PushPopReg"),
        (0xffe0, 0x0200, "CC2Dreg"),
        (0xffc0, 0x0240, "CacheCtrl"),
        (0xff00, 0x0300, "CC2Stat"),
        (0xfe00, 0x0400, "PushPopMult"),
        (0xfe00, 0x0600, "CCMV"),
        (0xf800, 0x0800, "CCFlag"),
        (0xf000, 0x1000, "BrCC"),
        (0xf000, 0x2000, "UJump"),
        (0xf000, 0x3000, "RegMv"),
        (0xfc00, 0x4000, "ALU2op"),
        (0xfe00, 0x4400, "Ptr2op"),
        (0xf800, 0x4800, "Logi2Op"),
        (0xf000, 0x5000, "Comp3op"),
        (0xf800, 0x6000, "CompI2opD"),
        (0xf800, 0x6800, "CompI2opP"),
        (0xf000, 0x8000, "LdStPmod"),
        (0xff60, 0x9e60, "DAGModIm"),
        (0xfff0, 0x9f60, "DAGModIk"),
        (0xfc00, 0x9c00, "DspLdSt"),
        (0xfe40, 0x9040, "Ldp"),
        (0xf000, 0x9000, "LdSt"),
        (0xfe08, 0xb808, "LdpIIFP"),
        (0xfc00, 0xb800, "LdStIIFP"),
        (0xfc00, 0xac00, "LdpII"),
        (0xe000, 0xa000, "LdStII"),
    ];
    const T32: &[(u16, u16, &str)] = &[
        (0xf600, 0xc000, "Dsp32Mac"),
        (0xf600, 0xc200, "Dsp32Mult"),
        (0xf600, 0xc400, "Dsp32Alu"),
        (0xf780, 0xc600, "Dsp32Shf"),
        (0xf780, 0xc680, "Dsp32ShfImm"),
        (0xffff, 0xd800, "LdStAbs"),
        (0xffc0, 0xda00, "LdImm"),
        (0xfdfe, 0xdc00, "Jump32"),
        (0xff80, 0xe080, "LoopSetup"),
        (0xff00, 0xe100, "LdImmHalf"),
        (0xfe00, 0xe200, "CallA"),
        (0xfc00, 0xe400, "LdStIdxI"),
        (0xfffe, 0xe800, "Linkage"),
        (0xfc00, 0xec00, "LdStExcl"),
    ];
    let t = if parcel_len(hw0) == 2 { T16 } else { T32 };
    t.iter()
        .find(|(m, v, _)| hw0 & m == *v)
        .map(|x| x.2)
        .unwrap_or("none")
}
