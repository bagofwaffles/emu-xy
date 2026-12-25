// unsafe only in `ram.rs`, the RAM storage behind cores' host pointers (docs/translator.md,
// "Unsafe", and docs/interfaces.md, "Host pointers into RAM").
#![deny(unsafe_code)]
//! `bus`: the memory map, MMR dispatch, event scheduler and global timeline of one OP-XY core,
//! and the [`Machine`] that runs several cores against one timeline (`docs/interfaces.md`).
//!
//! - [`memmap`]: the BF703 address map with the sizes this crate relies on and their sources.
//! - [`device::Device`]: what a peripheral model implements; [`device::DeviceCtx`] is what it
//!   may do from inside a callback.
//! - [`system::SystemBus`]: one core's bus: memories, devices, MMR dispatch, interrupt lines,
//!   the MMR trace hook. Implements [`cpu_api::Bus`].
//! - [`timeline::Timeline`]: the global nanosecond event queue with deterministic ordering.
//! - [`measured`]: what a unit's master showed of its MMRs: the reads that fault
//!   and the read-only constants ([`measured::MeasuredReads`]) and reset values.
//! - [`machine::Machine`]: cores in quanta, `IDLE` ending a quantum early, time skipping,
//!   snapshot and restore of everything.
//!
//! Determinism rules are in `docs/interfaces.md`; in short, every order here is a function of
//! the inputs: events by (time, registration sequence), cores by index, notifications by
//! posting order, and nothing reads the host clock.

mod backing;
pub mod clock;
pub mod dcache;
pub mod device;
pub mod fnv;
pub mod machine;
pub mod measured;
pub mod memmap;
mod ram;
pub mod system;
pub mod timeline;

pub use device::{Device, DeviceCtx, DeviceId, MmrRead, MmrWrite, Range};
pub use machine::{
    CoreState, EventHook, FiredEvent, JoinStats, Machine, MachineStats, Progress, Suspension,
    TurnProbe,
};
pub use measured::{AddrError, AddrErrors, MeasuredRead, MeasuredReads, WriteMasks};
pub use memmap::{MemoryMap, Region, RegionKind};
pub use ram::{GuestArena, RamBuf};
pub use system::{BusError, SystemBus, TurnMark, UnmappedMmr};
pub use timeline::{Event, EventHandle, Timeline};

/// Which core (and so which bus) something belongs to. The OP-XY has two: the master BFM is
/// core 0 and the slave BFS core 1, by the board's convention.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct CoreId(pub u8);

impl std::fmt::Display for CoreId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "core{}", self.0)
    }
}
