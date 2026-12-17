//! The instruction history (`--history N`, `docs/frontend.md` "History"): the last N
//! instructions each core executed, for the debugger's "how did I get here".
//!
//! The mechanism is the interpreter's own `insn` hook (`cpu_api::Hooks::insn`, called with the
//! address of each instruction it is about to execute, after the breakpoint check), set alone
//! with `cpu_bf::interp::Interp::set_insn_hook` so the board's other hooks stay. While it is set
//! a translating core runs in its interpreter's step loop (`cpu_bf::translate`, `run`), the same
//! run (`cpu-bf`'s `translate_parity.rs`): exact, every executed pc, at the interpreter's speed.
//! A translator-side record of block entries would be cheaper but not exact (chained blocks
//! never return to the dispatcher, and a block can end early), so it was not built. Off, nothing
//! of it exists: no hook, the translator runs as before.
//!
//! Each core's ring is shared between its hook (on the emulation thread) and the platform,
//! which reads it at a publish while the debugger is open. Not state: no snapshot holds it, a
//! rewind clears it (and its replay fills it again).

use std::cell::RefCell;
use std::rc::Rc;

/// The most pcs a publish sends per core.
pub const SHOWN: usize = 32;

/// One core's last pcs, oldest overwritten.
#[derive(Debug)]
struct Ring {
    buf: Vec<u32>,
    /// The next slot written.
    at: usize,
    /// Pcs held (at most `buf.len()`).
    len: usize,
}

impl Ring {
    fn push(&mut self, pc: u32) {
        self.buf[self.at] = pc;
        self.at += 1;
        if self.at == self.buf.len() {
            self.at = 0;
        }
        if self.len < self.buf.len() {
            self.len += 1;
        }
    }

    /// The newest `k`, oldest first.
    fn last(&self, k: usize) -> Vec<u32> {
        let k = k.min(self.len);
        let n = self.buf.len();
        (0..k)
            .map(|i| self.buf[(self.at + n - k + i) % n])
            .collect()
    }
}

/// Every core's ring.
#[derive(Clone, Debug)]
pub struct History {
    rings: Vec<Rc<RefCell<Ring>>>,
}

impl History {
    /// Rings of `n` pcs (at least 1) for `cores` cores.
    pub fn new(cores: usize, n: usize) -> History {
        let n = n.max(1);
        History {
            rings: (0..cores)
                .map(|_| {
                    Rc::new(RefCell::new(Ring {
                        buf: vec![0; n],
                        at: 0,
                        len: 0,
                    }))
                })
                .collect(),
        }
    }

    /// The hook that fills core `core`'s ring.
    pub fn hook(&self, core: usize) -> cpu_api::PcHook {
        let r = self.rings[core].clone();
        Box::new(move |pc| r.borrow_mut().push(pc))
    }

    /// Core `core`'s newest `k` pcs, oldest first.
    pub fn last(&self, core: usize, k: usize) -> Vec<u32> {
        self.rings
            .get(core)
            .map_or_else(Vec::new, |r| r.borrow().last(k))
    }

    /// The pcs each core's ring holds.
    pub fn held(&self) -> Vec<usize> {
        self.rings.iter().map(|r| r.borrow().len).collect()
    }

    /// Forget every pc (a rewind: the replay fills the rings again).
    pub fn clear(&self) {
        for r in &self.rings {
            let mut r = r.borrow_mut();
            (r.at, r.len) = (0, 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ring_keeps_the_newest_in_order() {
        let h = History::new(2, 4);
        let mut f = h.hook(1);
        for pc in 1..=3 {
            f(pc);
        }
        assert_eq!(h.last(1, 10), [1, 2, 3]);
        assert_eq!(h.last(0, 10), Vec::<u32>::new());
        for pc in 4..=9 {
            f(pc);
        }
        assert_eq!(h.last(1, 10), [6, 7, 8, 9]);
        assert_eq!(h.last(1, 2), [8, 9]);
        h.clear();
        assert!(h.last(1, 4).is_empty());
        f(10);
        assert_eq!(h.last(1, 4), [10]);
    }
}
