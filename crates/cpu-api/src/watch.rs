//! Data watchpoints (`Cpu::set_watches`): address ranges whose loads or stores by the core stop
//! it after the instruction that made them, for a debugger (the window's, `docs/frontend.md`
//! "Watchpoints").
//!
//! Why not a [`crate::Hooks::mem`] hook: a hook observes only and cannot end the run, it has no
//! view of the memory to report the value a store replaced, and `set_hooks` replaces every hook
//! the board installed (the OS board's MMR and entry hooks). A watch is configuration like the
//! traps: not core state, not in a snapshot, and it changes nothing the guest sees; the core
//! stops with `Exit::Breakpoint` at the next instruction's address, which it has not executed,
//! so a later `run` goes on exactly from there.

use crate::bus::Width;
use crate::hooks::AccessKind;

/// One watched range: `[start, start + len)`, on loads, stores or both.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WatchRange {
    pub start: u32,
    /// Bytes, at least 1.
    pub len: u32,
    /// Stop on a data load that touches the range.
    pub load: bool,
    /// Stop on a store that touches the range.
    pub store: bool,
}

impl WatchRange {
    /// Whether an access of `bytes` at `addr` (a load or a store) touches the range.
    pub fn touches(&self, addr: u32, bytes: u8, store: bool) -> bool {
        if (store && !self.store) || (!store && !self.load) {
            return false;
        }
        let (a0, a1) = (u64::from(addr), u64::from(addr) + u64::from(bytes));
        let (r0, r1) = (
            u64::from(self.start),
            u64::from(self.start) + u64::from(self.len.max(1)),
        );
        a0 < r1 && r0 < a1
    }
}

/// A core's watched ranges, with their envelope for the one-compare reject.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Watches {
    ranges: Vec<WatchRange>,
    /// `[lo, hi)` covering every range (64-bit: a range may end at 2^32).
    lo: u64,
    hi: u64,
}

impl Watches {
    /// None: `Cpu::set_watches` with it removes every watch.
    pub const EMPTY: Watches = Watches {
        ranges: Vec::new(),
        lo: 0,
        hi: 0,
    };

    pub fn new(ranges: impl IntoIterator<Item = WatchRange>) -> Watches {
        let ranges: Vec<WatchRange> = ranges.into_iter().filter(|r| r.load || r.store).collect();
        let lo = ranges.iter().map(|r| u64::from(r.start)).min().unwrap_or(0);
        let hi = ranges
            .iter()
            .map(|r| u64::from(r.start) + u64::from(r.len.max(1)))
            .max()
            .unwrap_or(0);
        Watches { ranges, lo, hi }
    }

    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    pub fn ranges(&self) -> &[WatchRange] {
        &self.ranges
    }

    /// Whether an access of `bytes` at `addr` touches a watched range.
    #[inline]
    pub fn hit(&self, addr: u32, bytes: u8, store: bool) -> bool {
        let a = u64::from(addr);
        a + u64::from(bytes) > self.lo
            && a < self.hi
            && self.ranges.iter().any(|r| r.touches(addr, bytes, store))
    }
}

/// The first watched access since the last `Cpu::take_watch_hit`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WatchHit {
    /// The instruction that made it.
    pub pc: u32,
    pub addr: u32,
    pub width: Width,
    /// `Load` or `Store`.
    pub kind: AccessKind,
    /// For a store: what the bytes held before it, when the core could read them without a
    /// bus access (RAM it holds a window on); `None` otherwise and for a load.
    pub old: Option<u64>,
    /// The value loaded or stored.
    pub value: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_touch_overlapping_accesses_of_their_kind() {
        let w = Watches::new([
            WatchRange {
                start: 0x100,
                len: 4,
                load: false,
                store: true,
            },
            WatchRange {
                start: 0xffff_fffe,
                len: 2,
                load: true,
                store: true,
            },
        ]);
        assert!(w.hit(0x100, 1, true));
        assert!(w.hit(0x0fe, 4, true), "a word straddling the start");
        assert!(w.hit(0x103, 2, true));
        assert!(!w.hit(0x104, 4, true));
        assert!(!w.hit(0x0fc, 4, true));
        assert!(!w.hit(0x100, 4, false), "loads are not watched there");
        assert!(w.hit(0xffff_ffff, 1, false), "the top of the address space");
        assert!(!Watches::EMPTY.hit(0x100, 4, true));
        assert!(Watches::new([WatchRange {
            start: 0,
            len: 4,
            load: false,
            store: false
        }])
        .is_empty());
    }
}
