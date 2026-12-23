//! The core's copy of the bus's RAM windows ([`cpu_api::RamWindow`]) for the length of one
//! `Cpu::run`: a load from a window, or a barrier-checked store into a writable one, reads or
//! writes the bytes through the host pointer in place of `Bus::read` / `Bus::write_checked`
//! (`docs/interfaces.md`, "Host pointers into RAM"; `docs/translator.md`, "Unsafe").
//!
//! The view is filled at the start of a run and emptied before the run returns, so a pointer
//! is never used after the `&mut dyn Bus` it came from has been given back.

#![allow(unsafe_code)]

use cpu_api::{Bus, RamWindow, Width};

#[derive(Default)]
pub(crate) struct RamView {
    /// The windows of the last `fill`; only the first `live` are the run's (`clear` keeps the
    /// rest to compare the next fill against, never to use).
    wins: Vec<RamWindow>,
    live: usize,
    /// The window of the last hit: a cache, not state.
    last: usize,
    /// A count of the fills that found a different set of windows from the fill before.
    gen: u64,
    /// `host - guest` shared by the windows of the last `fill` (the bus's arena,
    /// `bus::GuestArena`): the one most windows have, `None` when there are none. Only a
    /// window at this offset serves the translator's page-flag map (`translate/map.rs`).
    arena: Option<usize>,
    /// The bus's name for the windows of the last full fill (`Bus::ram_epoch`): while the bus
    /// gives the same `Some`, `wins` are its windows and a fill need not ask for them.
    epoch: Option<u64>,
}

impl RamView {
    /// Take the windows `bus` offers, for the run that starts now.
    /// The windows are compared in place with the last fill's as they arrive (one pass, no
    /// copy: a fill starts every run).
    pub(crate) fn fill(&mut self, bus: &mut dyn Bus) {
        self.last = 0;
        let epoch = bus.ram_epoch();
        if epoch.is_some() && epoch == self.epoch {
            // The windows of the last fill, as `fill` would find them again: unchanged.
            self.live = self.wins.len();
            return;
        }
        self.epoch = epoch;
        let wins = &mut self.wins;
        let mut n = 0;
        let mut changed = false;
        bus.ram_windows(&mut |w| {
            if w.is_empty() {
                return;
            }
            match wins.get_mut(n) {
                Some(old) if *old == w => {}
                Some(old) => {
                    *old = w;
                    changed = true;
                }
                None => {
                    wins.push(w);
                    changed = true;
                }
            }
            n += 1;
        });
        if n != self.wins.len() {
            self.wins.truncate(n);
            changed = true;
        }
        self.live = n;
        if changed {
            self.gen += 1;
            self.arena = Self::common_offset(&self.wins);
        }
    }

    /// The `host - guest` most of `wins` share (the first such on a tie).
    fn common_offset(wins: &[RamWindow]) -> Option<usize> {
        let off = |w: &RamWindow| (w.ptr() as usize).wrapping_sub(w.base() as usize);
        let mut best = None;
        let mut most = 0;
        for w in wins {
            let n = wins.iter().filter(|v| off(v) == off(w)).count();
            if n > most {
                (best, most) = (Some(off(w)), n);
            }
        }
        best
    }

    /// The host address of guest address 0 for the translator's map, if the windows have one.
    pub(crate) fn arena(&self) -> Option<usize> {
        self.arena
    }

    /// Changes whenever a run's windows differ from the previous run's.
    pub(crate) fn gen(&self) -> u64 {
        self.gen
    }

    /// Whether the 1 KiB page at `page` and, with `next`, the one after it lie in one window
    /// (writable, for `write`) whose host pointer is `arena + base` (`arena`): then every
    /// access starting in the page (with `next`), or lying in it (without), is one this view
    /// would serve from that window, at `arena + addr`. The translator's map keeps the answer
    /// for as long as the windows stay the same (`gen`), and translated code uses it only
    /// during a run whose windows those are (`translate/map.rs`).
    pub(crate) fn certify(&mut self, page: u32, next: bool, write: bool) -> bool {
        let Some(arena) = self.arena else {
            return false;
        };
        let Some((w, _)) = self.find(page, (1 + u32::from(next)) << 10) else {
            return false;
        };
        (w.writable() || !write) && (w.ptr() as usize).wrapping_sub(w.base() as usize) == arena
    }

    /// Forget the windows: the run is over.
    pub(crate) fn clear(&mut self) {
        self.live = 0;
    }

    /// Whether one window (a writable one for `write`) holds `addr..addr + n` entirely: an
    /// access there takes the host pointer, not the bus.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) fn holds(&self, addr: u32, n: u32, write: bool) -> bool {
        self.wins[..self.live].iter().any(|w| {
            addr >= w.base()
                && u64::from(addr - w.base()) + u64::from(n) <= u64::from(w.len())
                && (!write || w.writable())
        })
    }

    /// The window holding `addr..addr + n` entirely, and the offset of `addr` in it.
    #[inline]
    fn find(&mut self, addr: u32, n: u32) -> Option<(RamWindow, usize)> {
        let inside = |w: &RamWindow| {
            addr >= w.base() && u64::from(addr - w.base()) + u64::from(n) <= u64::from(w.len())
        };
        let wins = &self.wins[..self.live];
        let w = match wins.get(self.last) {
            Some(w) if inside(w) => *w,
            _ => {
                let i = wins.iter().position(inside)?;
                self.last = i;
                wins[i]
            }
        };
        Some((w, (addr - w.base()) as usize))
    }

    /// A little-endian load, if a window holds it.
    #[inline]
    pub(crate) fn read(&mut self, addr: u32, width: Width) -> Option<u64> {
        let n = width.bytes();
        let (w, off) = self.find(addr, u32::from(n))?;
        // SAFETY: `off + n <= w.len()` (`find`), and the window is valid for reads of `len`
        // bytes until this run returns (`RamWindow::new`); `fill` took it (or the bus named it unchanged, `Bus::ram_epoch`) at the start of the
        // run in progress and `clear` drops it before the run hands the bus back. The core is
        // not inside a bus call here, so no reference to the bytes is alive.
        let v = unsafe {
            let p = w.ptr().add(off);
            match n {
                1 => u64::from(p.read()),
                2 => u64::from(u16::from_le_bytes(p.cast::<[u8; 2]>().read())),
                4 => u64::from(u32::from_le_bytes(p.cast::<[u8; 4]>().read())),
                _ => u64::from_le_bytes(p.cast::<[u8; 8]>().read()),
            }
        };
        Some(v)
    }

    /// A little-endian store in place of `Bus::write_checked`, if a writable window holds it;
    /// false: take the bus.
    #[inline]
    pub(crate) fn write(&mut self, addr: u32, width: Width, value: u64) -> bool {
        let n = width.bytes();
        let Some((w, off)) = self.find(addr, u32::from(n)) else {
            return false;
        };
        if !w.writable() {
            return false;
        }
        let b = value.to_le_bytes();
        // SAFETY: as in `read`; the window is writable.
        unsafe {
            let p = w.ptr().add(off);
            match n {
                1 => p.write(b[0]),
                2 => p.cast::<[u8; 2]>().write([b[0], b[1]]),
                4 => p.cast::<[u8; 4]>().write([b[0], b[1], b[2], b[3]]),
                _ => p.cast::<[u8; 8]>().write(b),
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cpu_api::{BusFault, IrqLines};

    /// A bus with one 1 KiB window at 0x1000 and an epoch it can be told to change or drop;
    /// it counts the times it was asked for its windows.
    struct Fake {
        buf: Vec<u8>,
        epoch: Option<u64>,
        asked: usize,
    }

    impl Bus for Fake {
        fn read(&mut self, _: u32, _: Width) -> Result<u64, BusFault> {
            Ok(0)
        }
        fn write(&mut self, _: u32, _: Width, _: u64) -> Result<(), BusFault> {
            Ok(())
        }
        fn fetch(&mut self, _: u32, _: Width) -> Result<u64, BusFault> {
            Ok(0)
        }
        fn poll_irq(&mut self) -> Option<IrqLines> {
            None
        }
        fn ram_windows(&mut self, sink: &mut dyn FnMut(RamWindow)) {
            self.asked += 1;
            // SAFETY: the buffer outlives every use in these tests and is not moved.
            sink(unsafe { RamWindow::new(0x1000, 0x400, self.buf.as_mut_ptr(), true) });
        }
        fn ram_epoch(&self) -> Option<u64> {
            self.epoch
        }
    }

    fn fake(epoch: Option<u64>) -> Fake {
        let mut buf = vec![0; 0x400];
        buf[4] = 0x5a;
        Fake {
            buf,
            epoch,
            asked: 0,
        }
    }

    #[test]
    fn an_unchanged_epoch_reuses_the_windows_of_the_last_fill() {
        let mut bus = fake(Some(7));
        let mut v = RamView::default();
        v.fill(&mut bus);
        let (gen, arena) = (v.gen(), v.arena());
        assert_eq!(v.read(0x1004, Width::B1), Some(0x5a));
        v.clear();
        assert_eq!(v.read(0x1004, Width::B1), None);
        v.fill(&mut bus);
        assert_eq!(bus.asked, 1, "the second fill asked again");
        // The skipped fill leaves the view as a full fill would have.
        assert_eq!((v.gen(), v.arena()), (gen, arena));
        assert_eq!(v.read(0x1004, Width::B1), Some(0x5a));
        assert!(v.write(0x1008, Width::B1, 0x33));
        assert_eq!(bus.buf[8], 0x33);
    }

    #[test]
    fn a_new_epoch_or_none_asks_the_bus_again() {
        let mut bus = fake(Some(7));
        let mut v = RamView::default();
        v.fill(&mut bus);
        v.clear();
        bus.epoch = Some(8);
        v.fill(&mut bus);
        assert_eq!(bus.asked, 2);
        v.clear();
        bus.epoch = None;
        v.fill(&mut bus);
        v.clear();
        v.fill(&mut bus);
        assert_eq!(bus.asked, 4, "a bus without an epoch is asked every fill");
    }

    #[test]
    fn another_bus_with_the_same_epoch_is_not_mistaken_for_none() {
        // A view filled from a bus without an epoch keeps `None`, which never matches.
        let mut a = fake(None);
        let mut v = RamView::default();
        v.fill(&mut a);
        v.clear();
        let mut b = fake(Some(1));
        v.fill(&mut b);
        assert_eq!(b.asked, 1);
        assert_eq!(v.read(0x1004, Width::B1), Some(0x5a));
        // The window is `b`'s now, not `a`'s.
        assert!(v.write(0x1000, Width::B1, 1));
        assert_eq!((a.buf[0], b.buf[0]), (0, 1));
    }
}
