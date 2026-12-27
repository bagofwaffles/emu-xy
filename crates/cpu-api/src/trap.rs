//! Execution traps (`docs/gdb.md`): addresses before which a core stops
//! with [`crate::Exit::Breakpoint`], armed per owner in independent slots. The core traps on
//! the union of its slots; `Exit::Breakpoint(pc)` names no slot, each owner tests its own set.

/// Who armed a set of execution traps. Slots are independent; the core traps on the union.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TrapSlot {
    /// The boot ROM's functional model (`rom::RomCore`): the ROM window.
    Rom,
    /// A debugger (`crates/gdb`): breakpoint addresses.
    Debug,
    /// `bus::Machine::run_quantum_stepping`: every address but the stepped core's pc, armed
    /// for that core's one run (a deviation from the design note, which cut the budget to one
    /// instruction; `docs/gdb.md`, "Steps").
    Step,
}

impl TrapSlot {
    /// Every slot, in index order.
    pub const ALL: [TrapSlot; 3] = [TrapSlot::Rom, TrapSlot::Debug, TrapSlot::Step];

    /// The slot's index in [`TrapSlot::ALL`].
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// What a [`TrapService`] did at a trapped address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceOutcome {
    /// Nothing: the core stops with `Exit::Breakpoint` as it would without the service.
    NotServed,
    /// Served: the registers (the pc included) and memory are as the trap's owner would have
    /// left them after its own service of the breakpoint, and the core runs on.
    Continue,
    /// Served as with `Continue`, and it took so many cycles, which the bus has not been told of:
    /// the core counts them as its own and runs on as a new run would after them. A run whose
    /// cycles they use up has its next turn, or ends at the budget.
    Took(u64),
    /// Served, and the owner's service would have ended the run with `Exit::Breakpoint` at the
    /// address (the owner learns why from its own state); the core stops so.
    Stopped,
}

/// A service a core may run itself at an address only the [`TrapSlot::Rom`] slot traps,
/// instead of returning `Exit::Breakpoint` to the slot's owner and being run again
/// (`docs/rom.md`, "Services without an exit"). The owner installs it
/// with [`crate::Cpu::set_trap_service`]; the core calls it with its registers (`pc` the trapped
/// address) and the run's bus only where the owner's loop would have served the address and
/// run the core on, and must then continue exactly as a fresh run would.
pub type TrapService = Box<dyn FnMut(&mut crate::Regs, &mut dyn crate::Bus) -> ServiceOutcome>;

/// The values of R1:R0 and R3:R2, the higher number in the high half.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Quad {
    pub r10: u64,
    pub r32: u64,
}

/// A routine at a trapped address that only computes: R0 to R3 from R0 to R3, then a return to
/// RETS. Nothing else of the core or the bus is read or changed, and it cannot stop.
pub type PureService = extern "C" fn(r10: u64, r32: u64) -> Quad;

/// Addresses that trap: before executing an instruction at any of them the core stops with
/// `Exit::Breakpoint(pc)`, the instruction not executed and no state changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Traps {
    /// Half-open `[start, end)` ranges.
    pub ranges: Vec<(u32, u32)>,
    /// Exact instruction addresses, sorted and deduplicated.
    pub addrs: Vec<u32>,
}

/// [`Traps::EMPTY`] with a `'static` address, for `Cpu::traps` (a constant holding a `Vec`
/// is not promoted to a static).
pub static NO_TRAPS: Traps = Traps::EMPTY;

impl Traps {
    /// No traps: disarms a slot.
    pub const EMPTY: Traps = Traps {
        ranges: Vec::new(),
        addrs: Vec::new(),
    };

    /// The half-open range `[start, end)` (empty when `end <= start`).
    pub fn range(start: u32, end: u32) -> Traps {
        Traps {
            ranges: if end > start {
                vec![(start, end)]
            } else {
                Vec::new()
            },
            addrs: Vec::new(),
        }
    }

    /// Exact addresses (sorted and deduplicated here).
    pub fn addrs(addrs: impl IntoIterator<Item = u32>) -> Traps {
        let mut addrs: Vec<u32> = addrs.into_iter().collect();
        addrs.sort_unstable();
        addrs.dedup();
        Traps {
            ranges: Vec::new(),
            addrs,
        }
    }

    /// Whether nothing traps.
    pub fn is_empty(&self) -> bool {
        self.addrs.is_empty() && self.ranges.iter().all(|&(s, e)| e <= s)
    }

    /// Whether an instruction at `pc` traps.
    pub fn contains(&self, pc: u32) -> bool {
        self.ranges.iter().any(|&(s, e)| pc >= s && pc < e) || self.addrs.binary_search(&pc).is_ok()
    }

    /// The smallest `[lo, hi)` covering everything: the one-compare reject. `hi` saturates at
    /// `u32::MAX` (an address there is covered by its range only, never by an envelope test
    /// alone; [`Traps::contains`] decides).
    pub fn envelope(&self) -> Option<(u32, u32)> {
        let r = self.ranges.iter().filter(|&&(s, e)| e > s);
        let lo = r
            .clone()
            .map(|&(s, _)| s)
            .chain(self.addrs.first().copied())
            .min()?;
        let hi = r
            .map(|&(_, e)| e)
            .chain(self.addrs.last().map(|&a| a.saturating_add(1)))
            .max()?;
        Some((lo, hi))
    }

    /// Each range and each address (as `[a, a+2)`, the shortest instruction) in `self` and
    /// not in `old`: what a translating core drops when `old` becomes `self`.
    pub fn added_since(&self, old: &Traps) -> Vec<(u32, u32)> {
        let mut v: Vec<(u32, u32)> = self
            .ranges
            .iter()
            .filter(|r| r.1 > r.0 && !old.ranges.contains(r))
            .copied()
            .collect();
        v.extend(
            self.addrs
                .iter()
                .filter(|a| old.addrs.binary_search(a).is_err())
                .map(|&a| (a, a.saturating_add(2))),
        );
        v
    }
}
