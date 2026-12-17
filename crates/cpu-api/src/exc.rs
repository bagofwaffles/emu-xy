//! Exceptions and their `EXCAUSE` codes.

/// The `SEQSTAT.EXCAUSE[5:0]` values, from the PRM's "Events That Cause Exceptions"
/// (Table 4-12) and "Exceptions by Descending Priority" (Table 4-13).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ExcCause {
    /// `EXCPT m`: a service exception with the instruction's 4-bit `m` field as the cause.
    Excpt(u8),
    /// Single step (0x10, service).
    SingleStep,
    /// Undefined instruction (0x21).
    UndefinedInstruction,
    /// Illegal instruction combination (0x22): a multi-issue rule broken.
    IllegalCombination,
    /// Data access CPLB protection violation, or an illegal data memory access (0x23).
    DataProtection,
    /// Data access misaligned address (0x24).
    DataMisaligned,
    /// Unrecoverable event, e.g. an exception while processing one (0x25).
    Unrecoverable,
    /// Data access CPLB miss (0x26).
    DataCplbMiss,
    /// Data access multiple CPLB hits (0x27).
    DataCplbMultipleHits,
    /// Emulation watchpoint match (0x28).
    Watchpoint,
    /// Instruction fetch access exception (0x29): a fetch from a non-existent or non-instruction
    /// location.
    FetchAccess,
    /// Instruction fetch misaligned address (0x2A).
    FetchMisaligned,
    /// Instruction fetch CPLB protection violation (0x2B).
    FetchProtection,
    /// Instruction fetch CPLB miss (0x2C).
    FetchCplbMiss,
    /// Instruction fetch multiple CPLB hits (0x2D).
    FetchCplbMultipleHits,
    /// Illegal use of a supervisor resource (0x2E); also the catch-all code.
    IllegalSupervisorResource,
    /// A code the tables do not name.
    Other(u8),
}

impl ExcCause {
    /// The 6-bit `EXCAUSE` value.
    pub const fn code(self) -> u8 {
        match self {
            ExcCause::Excpt(m) => m & 0xf,
            ExcCause::SingleStep => 0x10,
            ExcCause::UndefinedInstruction => 0x21,
            ExcCause::IllegalCombination => 0x22,
            ExcCause::DataProtection => 0x23,
            ExcCause::DataMisaligned => 0x24,
            ExcCause::Unrecoverable => 0x25,
            ExcCause::DataCplbMiss => 0x26,
            ExcCause::DataCplbMultipleHits => 0x27,
            ExcCause::Watchpoint => 0x28,
            ExcCause::FetchAccess => 0x29,
            ExcCause::FetchMisaligned => 0x2a,
            ExcCause::FetchProtection => 0x2b,
            ExcCause::FetchCplbMiss => 0x2c,
            ExcCause::FetchCplbMultipleHits => 0x2d,
            ExcCause::IllegalSupervisorResource => 0x2e,
            ExcCause::Other(c) => c & 0x3f,
        }
    }

    /// The cause for a 6-bit code (the inverse of [`ExcCause::code`]).
    pub const fn from_code(code: u8) -> ExcCause {
        match code & 0x3f {
            m if m < 0x10 => ExcCause::Excpt(m),
            0x10 => ExcCause::SingleStep,
            0x21 => ExcCause::UndefinedInstruction,
            0x22 => ExcCause::IllegalCombination,
            0x23 => ExcCause::DataProtection,
            0x24 => ExcCause::DataMisaligned,
            0x25 => ExcCause::Unrecoverable,
            0x26 => ExcCause::DataCplbMiss,
            0x27 => ExcCause::DataCplbMultipleHits,
            0x28 => ExcCause::Watchpoint,
            0x29 => ExcCause::FetchAccess,
            0x2a => ExcCause::FetchMisaligned,
            0x2b => ExcCause::FetchProtection,
            0x2c => ExcCause::FetchCplbMiss,
            0x2d => ExcCause::FetchCplbMultipleHits,
            0x2e => ExcCause::IllegalSupervisorResource,
            c => ExcCause::Other(c),
        }
    }

    /// Service exceptions return to the following instruction; errors return to the excepting
    /// one (PRM Table 4-12, note 1).
    pub const fn is_service(self) -> bool {
        matches!(self, ExcCause::Excpt(_) | ExcCause::SingleStep)
    }
}

/// An exception as registered by the sequencer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Exception {
    /// The cause.
    pub cause: ExcCause,
    /// The address of the excepting instruction (what `RETX` holds for an error).
    pub pc: u32,
    /// The data or fetch address involved, if any (what the core reports in the fault address
    /// registers `L1DM_DSTAT`/`L1IM_ISTAT` context).
    pub addr: Option<u32>,
}

impl std::fmt::Display for Exception {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{:?} (EXCAUSE 0x{:02x}) at {:08x}",
            self.cause,
            self.cause.code(),
            self.pc
        )?;
        if let Some(a) = self.addr {
            write!(f, " addr {a:08x}")?;
        }
        Ok(())
    }
}
