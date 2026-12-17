//! Timing classes: the pipeline behaviours the timing model ([`crate::timing`]) prices.
//!
//! The PRM (rev 1.0) has no per-instruction cycle table: a search of the instruction reference
//! (chapter 8) finds none. The classes below are therefore derived from the pipeline description in
//! chapter 4 ("Instruction Pipeline", pp. 4-4 to 4-6: MACs and video units in EX1, ALUs and shifter
//! in EX2, accumulators written at the end of EX2, data register file read in DF2, "multi-cycle
//! instructions behave as multiple single-cycle instructions being issued from the decoder", push
//! and pop multiple stay in decode one cycle per register; "Branches" and "Branch Prediction", pp.
//! 4-6 to 4-26; "Hardware Loops", p. 4-27) and chapter 7 ("Synchronizing Instructions",
//! "Memory-Mapped Registers", "Exclusive Load, Store, and Sync", "Atomic TESTSET Instruction").
//! Each variant names one pipeline behaviour the timing model assigns a cost to; no cycle counts
//! are given here.

/// One variant per pipeline behaviour the PRM distinguishes (see the module documentation).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TimingClass {
    /// No operation (NOP, MNOP).
    Nop,
    /// Single-cycle ALU operation on data registers, result in EX2 (p. 4-5).
    Alu,
    /// ALU operation that writes or reads an accumulator (accumulators written at end of EX2).
    AluAcc,
    /// Shifter operation, EX2 (p. 4-5).
    Shift,
    /// Video ALU (byte) operation; video units are active in EX1 (p. 4-5).
    Video,
    /// 16 x 16 multiply or MAC; MACs active in EX1 (p. 4-5).
    Mac16,
    /// 32 x 32 multiply or MAC through the Blackfin+ 32-bit MAC (Mult32, Mac32, MultInt).
    Mac32,
    /// Complex 16-bit MAC (Mac32Cmplx and variants).
    MacCmplx,
    /// DIVS or DIVQ step.
    Divide,
    /// Register move between register files (including system registers).
    Move,
    /// Move to or from a sequencer or system register (SYSCFG, SEQSTAT, RETx, LCx, LTx, LBx, ...).
    SysRegMove,
    /// Immediate load into a register.
    LoadImm,
    /// DAG or pointer arithmetic (address calculation stage, p. 4-5).
    Dag,
    /// Data memory load.
    Load,
    /// Data memory store.
    Store,
    /// Exclusive load or store (p. 7-31).
    Exclusive,
    /// Push or pop of one register.
    PushPop,
    /// Push or pop multiple: one decode cycle per register (p. 4-6).
    PushPopMulti,
    /// LINK or UNLINK: multi-cycle (p. 4-9).
    Linkage,
    /// Conditional branch, statically predicted by the `bp` bit (p. 4-13).
    BranchCond,
    /// Unconditional direct jump (short, long or extra-long, p. 4-7).
    Jump,
    /// Direct call (p. 4-8).
    Call,
    /// Indirect jump or call, absolute or PC-relative (p. 4-8).
    BranchIndirect,
    /// Return from subroutine, interrupt, exception, NMI or emulation (p. 4-6).
    Return,
    /// Hardware loop setup (p. 4-27; a non-zero start offset costs a first-loopback penalty, p.
    /// 4-30).
    LoopSetup,
    /// CC manipulation and compares.
    CcOp,
    /// CSYNC or SSYNC (p. 7-29).
    Sync,
    /// IDLE or STI IDLE.
    Idle,
    /// RAISE, EXCPT, EMUEXCPT (event generation).
    Event,
    /// CLI or STI.
    InterruptMask,
    /// Cache control (PREFETCH, FLUSH, FLUSHINV, IFLUSH; p. 7-12).
    Cache,
    /// TESTSET: atomic read-modify-write (p. 7-33).
    TestSet,
}
