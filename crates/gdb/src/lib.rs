#![forbid(unsafe_code)]
//! `gdb`: a GDB remote serial protocol stub over the `cpu_api::Cpu` trait
//! (`docs/gdb.md`).
//!
//! - [`packet`]: framing, checksums, acknowledgements, escapes.
//! - [`transport`]: the byte stream ([`Transport`]); an in-memory [`pipe`] for tests and, with
//!   the `tcp` feature, a TCP listener for a real GDB.
//! - [`target`]: what is debugged ([`Target`]): one core on a bus ([`CoreTarget`]) or every core
//!   of a `bus::Machine` ([`MachineTarget`]), each core a thread.
//! - [`regs`]: the register numbering (`cpu_api::Regs` order) and the XML target description.
//! - [`stub`]: the protocol engine ([`Stub`]).
//!
//! Symbol-less: the stub knows addresses only. Nothing here reads wall-clock time; a session
//! driven by the same packets against the same target is deterministic (`CONTRIBUTING.md`).

pub mod packet;
pub mod regs;
pub mod stub;
pub mod target;
pub mod transport;

pub use stub::{Session, Stub};
pub use target::{CoreTarget, MachineTarget, Resumed, Reversed, Target};
pub use transport::{pipe, MemClient, MemTransport, Transport, Waited};
