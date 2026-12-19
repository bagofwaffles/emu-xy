//! The bus side of the steady-loop record (W1, `docs/wait-loops.md`):
//! while the core runs one trip of a loop, note the MMR reads it makes and whether each could
//! read differently or act if repeated; then account the reads of the trips the core skips.
//!
//! A read is *stable* when no device claims its address (the backing store serves it: bytes
//! and masks, nothing else), or when the claiming device declares the register's read steady
//! (`Device::steady_read`, an opt-in citing the Hardware Reference) and the read acted through
//! no `DeviceCtx` method and read no time (`Shared::touched` unchanged: every method that does
//! either bumps it). Events fire only between core runs, and nothing but the running core
//! reaches this bus inside its run, so the same read later in the same run, with only stable
//! reads and the core's own RAM accesses in between, returns the same value and leaves the
//! same state. `EMU_XY_WAITLOOPS_VERIFY=1` (read when the bus is built) also compares the
//! device's snapshot before and after every read it declared steady and panics on a change:
//! the check of an opt-in, too slow for a plain run (a snapshot may hash a whole flash image).
//! Idea after bcore's SteadyLoopSkip (op1emu, MIT); no code is taken from it.

use super::SystemBus;
use cpu_api::{BusFault, MmrEvent, Width};

/// One read of the recorded trip, in order.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Rec {
    addr: u32,
    width: Width,
    value: u64,
    /// Served from the backing store: the audit counted it.
    backing: bool,
}

/// The record ([`cpu_api::Bus::steady_begin`] to the next one).
#[derive(Debug, Default)]
pub(crate) struct Steady {
    /// Recording: between `steady_begin` and `steady_end`.
    pub(crate) open: bool,
    /// Every access so far was a stable MMR read.
    ok: bool,
    reads: Vec<Rec>,
    /// Scratch for the device's state before and after a read (kept for their capacity).
    before: Vec<u8>,
    after: Vec<u8>,
}

impl SystemBus {
    pub(super) fn steady_start(&mut self) {
        let mut s = self.steady.take().unwrap_or_default();
        s.open = true;
        s.ok = true;
        s.reads.clear();
        self.steady = Some(s);
    }

    /// Close the record: the number of reads when every access was a stable read.
    pub(super) fn steady_finish(&mut self) -> Option<u32> {
        let s = self.steady.as_mut()?;
        let was = std::mem::replace(&mut s.open, false);
        (was && s.ok).then_some(s.reads.len() as u32)
    }

    /// An access other than an MMR read spoils an open record.
    #[inline]
    pub(super) fn steady_spoil(&mut self) {
        if let Some(s) = self.steady.as_mut() {
            if s.open {
                s.ok = false;
            }
        }
    }

    /// The trace hook's and the audit's view of reads `first..first + count` of the last record,
    /// once more.
    pub(super) fn steady_account(&mut self, first: u32, count: u32) {
        let Some(s) = self.steady.take() else {
            return;
        };
        let lo = (first as usize).min(s.reads.len());
        let hi = (first as usize + count as usize).min(s.reads.len());
        for r in &s.reads[lo..hi] {
            if r.backing {
                self.audit(r.addr, false);
            }
            self.emit(MmrEvent::Read {
                addr: r.addr,
                width: r.width,
                value: r.value,
            });
        }
        self.steady = Some(s);
    }

    /// An MMR read while the record is open: [`SystemBus::mmr_read`]'s, judged and noted.
    #[cold]
    #[inline(never)]
    pub(super) fn mmr_read_steady(&mut self, addr: u32, width: Width) -> Result<u64, BusFault> {
        let mut s = self.steady.take().expect("an open record");
        let touched = self.shared.touched.get();
        let claim = self.claim_for(addr);
        let declared = claim.is_none_or(|id| self.devices[id.0 as usize].steady_read(addr, width));
        let verify = declared && self.steady_verify && claim.is_some();
        if let (true, Some(id)) = (verify, claim) {
            s.before.clear();
            let _ = self.devices[id.0 as usize].snapshot(&mut s.before);
        }
        let r = self.mmr_read_inner(addr, width);
        if let (true, Some(id)) = (verify, claim) {
            s.after.clear();
            let _ = self.devices[id.0 as usize].snapshot(&mut s.after);
            assert!(
                s.after == s.before,
                "{}: a read of {addr:#010x} declared steady changed the device's state",
                self.names[id.0 as usize]
            );
        }
        if !declared || self.shared.touched.get() != touched {
            s.ok = false;
        }
        let out = match r {
            Ok((value, backing)) => {
                s.reads.push(Rec {
                    addr,
                    width,
                    value,
                    backing,
                });
                self.emit(MmrEvent::Read { addr, width, value });
                Ok(value)
            }
            Err(e) => {
                s.ok = false;
                Err(e)
            }
        };
        self.steady = Some(s);
        if let Err(e) = &out {
            self.refused(e);
        }
        out
    }
}

/// `EMU_XY_WAITLOOPS_VERIFY=1`: check every declared steady read against the device's snapshot.
pub(crate) fn verify_from_env() -> bool {
    std::env::var_os("EMU_XY_WAITLOOPS_VERIFY").is_some_and(|v| v != "0")
}

#[cfg(test)]
mod tests {
    use crate::device::{Device, DeviceCtx, MmrRead, MmrWrite, Range};
    use crate::memmap::MemoryMap;
    use crate::system::SystemBus;
    use crate::CoreId;
    use cpu_api::snap::{SnapRead, SnapWrite};
    use cpu_api::{Bus, MmrEvent, Width};
    use std::cell::RefCell;
    use std::io::{Read, Write};
    use std::rc::Rc;

    const BASE: u32 = 0x2004_3000;

    /// Four registers: `+0` a plain status (declared steady), `+4` declared steady but reads
    /// the time, `+8` not declared, `+0xc` declared steady but popping a count (a wrong
    /// opt-in, for the verify mode).
    struct Stat {
        status: u64,
        pops: u64,
    }

    impl Device for Stat {
        fn name(&self) -> &str {
            "stat"
        }
        fn claims(&self) -> Vec<Range> {
            vec![Range::new(BASE, 0x10)]
        }
        fn read(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, _w: Width) -> MmrRead {
            match addr - BASE {
                0 => MmrRead::Value(self.status),
                4 => MmrRead::Value(ctx.now_ns()),
                8 => MmrRead::Value(7),
                _ => {
                    self.pops += 1;
                    MmrRead::Value(self.pops)
                }
            }
        }
        fn write(&mut self, _: &mut DeviceCtx<'_>, _: u32, _: Width, v: u64) -> MmrWrite {
            self.status = v;
            MmrWrite::Handled
        }
        fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
            w.put_u64(self.status)?;
            w.put_u64(self.pops)
        }
        fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
            self.status = r.get_u64()?;
            self.pops = r.get_u64()?;
            Ok(())
        }
        fn steady_read(&self, addr: u32, _: Width) -> bool {
            addr != BASE + 8
        }
    }

    fn bus() -> (SystemBus, Rc<RefCell<Vec<u32>>>) {
        let mut b = SystemBus::new(CoreId(0), MemoryMap::bf703_with_ddr(0x1000));
        b.add_device(Box::new(Stat { status: 5, pops: 0 })).unwrap();
        let log = Rc::new(RefCell::new(Vec::new()));
        let l = log.clone();
        b.set_mmr_hook(Some(Box::new(move |e: &MmrEvent<'_>| {
            if let MmrEvent::Read { addr, .. } = *e {
                l.borrow_mut().push(addr);
            }
        })));
        (b, log)
    }

    /// A declared register and a backing-store one are stable; the record replays both to the
    /// hook and the backing one to the audit; the same reads with a time read, an undeclared
    /// register or a write in between are not.
    #[test]
    fn only_declared_reads_without_effects_are_stable() {
        let (mut b, log) = bus();
        b.set_backing_audit(true);
        let unclaimed = 0x2004_4000;
        assert!(b.steady_begin());
        assert_eq!(b.read(BASE, Width::B4), Ok(5));
        assert_eq!(b.read(unclaimed, Width::B4), Ok(0));
        assert_eq!(b.steady_end(), Some(2));
        let audit = |b: &SystemBus| b.backing_audit().iter().map(|e| e.1).sum::<u64>();
        assert_eq!(audit(&b), 1);
        b.steady_replay(0, 2);
        b.steady_replay(1, 1);
        assert_eq!(*log.borrow(), [BASE, unclaimed, BASE, unclaimed, unclaimed]);
        assert_eq!(audit(&b), 3, "replayed backing reads are audited");
        for spoil in [BASE + 4, BASE + 8] {
            assert!(b.steady_begin());
            b.read(BASE, Width::B4).unwrap();
            b.read(spoil, Width::B4).unwrap();
            assert_eq!(b.steady_end(), None, "{spoil:#x}");
        }
        assert!(b.steady_begin());
        b.read(BASE, Width::B4).unwrap();
        b.write(BASE, Width::B4, 6).unwrap();
        assert_eq!(b.steady_end(), None, "a write");
        assert_eq!(b.steady_end(), None, "closed");
    }

    /// `EMU_XY_WAITLOOPS_VERIFY`: a declared read that changes the device's state is reported.
    #[test]
    #[should_panic(expected = "declared steady changed the device's state")]
    fn the_verify_mode_catches_a_wrong_opt_in() {
        let (mut b, _) = bus();
        b.steady_verify = true;
        assert!(b.steady_begin());
        let _ = b.read(BASE + 0xc, Width::B4);
    }
}
