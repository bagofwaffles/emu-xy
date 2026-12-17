//! The small CPU interface the fixture runner drives, apart from `cpu-api`'s `Cpu` trait;
//! `cpu-bf` implements it for both of its tiers (`interp::fixture`, `translate::fixture`). The
//! runner needs only
//! what the function oracle used of the reference emulator: reset, registers by name, memory as
//! a flat byte space, one-instruction stepping with the instruction's data accesses reported to
//! hooks.
//!
//! Contract for an implementation:
//! - Memory is flat: every 32-bit address is RAM, MMR windows included (the fixtures record what
//!   the oracle's memory held there; reads return what was loaded or last written, never a device
//!   model). Bytes that were never loaded or written read as zero.
//! - `step` executes exactly one instruction (a 64-bit multi-issue bundle counts as one) at PC
//!   and reports each data load and store it makes to `hooks`, in program order, with the bytes
//!   as the instruction sees them; a load's bytes may be replaced by the hook (`read_seq`).
//!   Instruction fetches need not be reported; if they are, the runner ignores loads inside
//!   `[PC, PC + 8)`, as the oracle does.
//! - `IDLE`, `EMUEXCPT` and the cache-control instructions (`PREFETCH`, `FLUSHINV`, `FLUSH`,
//!   `IFLUSH`, with their post-increment forms) complete as no-ops: PC moves past them and nothing
//!   waits. The fixtures were recorded that way (`cache_ops_nop`, `idle_log`, `emuexcpt_log`).
//! - Hardware loops run as the PRM describes them (the fixtures' `hwloop*` rules are repairs for
//!   the reference emulator and need nothing from a real core).
//! - Register names are the fixtures' register names: `R0`-`R7`, `P0`-`P5`, `SP`, `FP`,
//!   `I0`-`I3`, `M0`-`M3`, `B0`-`B3`, `L0`-`L3`, `A0`, `A1` (40 bits in a u64), `LC0`, `LT0`, `LB0`,
//!   `LC1`, `LT1`, `LB1`, `RETS`, `RETI`, `RETX`, `RETN`, `RETE`, `ASTAT`, `CC`, `CYCLES`,
//!   `CYCLES2`, `USP`, `SEQSTAT`, `SYSCFG`, `IMASK`, `IPEND`, `ILAT`, `EMUDAT`, `PC`. A name the
//!   implementation does not have returns `None` from `get_reg` and `Err` from `set_reg`.

/// Data accesses an instruction makes, reported by `FixtureCpu::step`.
pub trait MemoryHooks {
    /// A load of `value.len()` bytes at `addr`. `value` holds the bytes read; the hook may replace
    /// them, and the instruction then uses the replaced bytes.
    fn read(&mut self, addr: u32, value: &mut [u8]);
    /// A store of `value` at `addr`, reported after the bytes are in memory.
    fn write(&mut self, addr: u32, value: &[u8]);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StepResult {
    /// The instruction completed; PC is the next instruction's.
    Ok,
    /// The instruction could not execute (undecodable, unimplemented, an exception the fixture
    /// cannot model). The run ends as the oracle's "fault at <pc>: <reason>".
    Fault(String),
}

pub trait FixtureCpu {
    /// Every register zero, memory empty (all zero).
    fn reset(&mut self);
    fn set_reg(&mut self, name: &str, value: u64) -> Result<(), String>;
    fn get_reg(&self, name: &str) -> Option<u64>;
    /// A harness write (initial memory, a stub's recorded effect): not reported to hooks.
    fn load(&mut self, addr: u32, bytes: &[u8]);
    /// A harness read: zeros for bytes never loaded or written.
    fn read(&self, addr: u32, buf: &mut [u8]);
    /// Execute one instruction at PC.
    fn step(&mut self, hooks: &mut dyn MemoryHooks) -> StepResult;
}

/// Convenience reads the harness uses.
pub fn read_u8(cpu: &dyn FixtureCpu, addr: u32) -> u8 {
    let mut b = [0u8; 1];
    cpu.read(addr, &mut b);
    b[0]
}

pub fn read_u16(cpu: &dyn FixtureCpu, addr: u32) -> u16 {
    let mut b = [0u8; 2];
    cpu.read(addr, &mut b);
    u16::from_le_bytes(b)
}

pub fn read_u32(cpu: &dyn FixtureCpu, addr: u32) -> u32 {
    let mut b = [0u8; 4];
    cpu.read(addr, &mut b);
    u32::from_le_bytes(b)
}

pub fn read_vec(cpu: &dyn FixtureCpu, addr: u32, len: usize) -> Vec<u8> {
    let mut v = vec![0u8; len];
    cpu.read(addr, &mut v);
    v
}

pub fn reg(cpu: &dyn FixtureCpu, name: &str) -> u64 {
    cpu.get_reg(name).unwrap_or(0)
}

/// The registers a spin-forever / idle-forever check snapshots: every architectural register the
/// runner knows. The function oracle snapshots every base register of the reference emulator
/// (which has the same state under other names, plus pseudo-registers that are constant between
/// two executions of the same instruction), so the comparison is the same.
pub const SNAPSHOT_REGS: &[&str] = &[
    "R0", "R1", "R2", "R3", "R4", "R5", "R6", "R7", "P0", "P1", "P2", "P3", "P4", "P5", "SP", "FP",
    "I0", "I1", "I2", "I3", "M0", "M1", "M2", "M3", "B0", "B1", "B2", "B3", "L0", "L1", "L2", "L3",
    "A0", "A1", "LC0", "LT0", "LB0", "LC1", "LT1", "LB1", "RETS", "RETI", "RETX", "RETN", "RETE",
    "ASTAT", "CC", "CYCLES", "CYCLES2", "USP", "SEQSTAT", "SYSCFG", "IMASK", "IPEND", "ILAT",
    "EMUDAT",
];
