//! RTC0, the real-time clock: a seconds/minutes/hours/days counter, and the delayed completion of
//! register writes that the CCES RTC driver queues on.
//!
//! HRM: chapter 23, "Real-Time Clock (RTC)", reviewed against the HRM (Rev 1.0). Addresses,
//! Table A-49 (PDF p. 2165): `RTC0_CLK` `0x200d1280`, `ALM` `0x04`, `IEN` `0x08`, `STAT` `0x0c`,
//! `STPWTCH` `0x10`, `INIT` `0x18`, `INITSTAT` `0x1c`; all reset 0. Only these `0x20` bytes are
//! claimed (USB0 sits at `0x200d0000`). `IEN`, Table 23-9 (p. 998): bit 0 WRDONE, 1 SEC, 2 MIN,
//! 3 HOUR, 4 DAY, 5 ALM, 6 DAYALM, 7 SW, 8 CLKFAIL, 9 EMUDIS. `STAT`, Table 23-12 (p. 1002–1004):
//! bit 0 WRPEND, 1 WRDONE, 2 SEC, 3 MIN, 4 HOUR, 5 DAY, 6 ALM, 7 DAYALM, 8 SWEXP, 9 CLKFAIL,
//! 10 WRZONE; so `IEN` bit `n` enables `STAT` bit `n + 1`. Event bits are cleared by reading
//! `STAT` (all but WRPEND, ALM, DAYALM) and writes to `STAT` have no effect (§"RTC Status and
//! Error Signals", p. 993). Writes to `CLK`, `ALM`, `STPWTCH`, `INIT` complete at the next 1 Hz
//! tick, up to a second later, with WRPEND set meanwhile, and a second write to a register
//! with a write pending is ignored (§"Writes to the 1 Hz Registers", p. 989; programming model,
//! p. 994). The RTC's SEC source is 61 (`0x3d`), `RTC0_EVT`.
//!
//! Behaviour:
//!
//! - **`CLK`** counts in fields: bits 0–5 seconds, 6–11 minutes, 12–16 hours, 17–31 days
//!   (HRM Table 23-8, p. 997; the OS's count conversions at `0x8fed6cc0`/`0x8fed6f08`, under
//!   `rtc_set_count`/`rtc_get_count`). It advances once per second of the timeline from the
//!   configured start value (default 0), computed on read, so no per-second events exist.
//! - **Writes** to `CLK`, `ALM`, `STPWTCH` and `INIT` do not take effect at once: each completes
//!   at the next 1 Hz tick of the counter (or `write_delay_ns` later when one is set), then sets
//!   `STAT` bit 1 (WRDONE) and, when `IEN` bit 0 is set, raises SEC source `0x3d`. `STAT` bit 0
//!   (WRPEND) reads 1 while any write is in flight; a second write to the same register in
//!   flight is ignored.
//!   - `// observed:` `rtc_write_reg` 8fed6b5a writes one register and marks it pending, and
//!     queues a second write in software instead of writing; `rtc_irq_handler` 8fed6a18
//!     performs the queued `INIT` write when it finds `STAT` bit 1 with a write pending.
//!   - `// observed:` `rtc_driver_open` 8fed6bac sets `IEN` bit 0 and clears bits 1–7, then
//!     writes `INIT` with bit 4 cleared, so the first completion has its interrupt; the
//!     bootloader later sets `IEN` bit 1 (its run's log). Pairing `IEN` bit `n` with `STAT`
//!     bit `n + 1` matches the ISR's dispatch of `STAT` bits 1–8 to callbacks 0–7 (Tables 23-9
//!     and 23-12).
//!   - Until it completes, a register reads its old value.
//! - A read of `STAT` clears WRDONE (and would clear the other event bits, which this model
//!   never sets); writes to `STAT` are ignored.
//! - Not modelled (storage only): the alarm and stopwatch events, `INITSTAT`, the other `IEN` bits'
//!   sources. No firmware wait depends on them (the firmware never busy-waits on the RTC).

use crate::sec::Request;
use bus::{Device, DeviceCtx, DeviceId, MmrRead, MmrWrite, Range};
use cpu_api::snap::{SnapRead, SnapWrite};
use cpu_api::Width;
use std::collections::BTreeMap;
use std::io::{Read, Write};

/// `RTC0_CLK`.
pub const CLK: u32 = 0x200d_1280;
/// `RTC0_ALM`.
pub const ALM: u32 = 0x200d_1284;
/// `RTC0_IEN`.
pub const IEN: u32 = 0x200d_1288;
/// `RTC0_STAT`.
pub const STAT: u32 = 0x200d_128c;
/// `RTC0_STPWTCH`.
pub const STPWTCH: u32 = 0x200d_1290;
/// `RTC0_INIT`.
pub const INIT: u32 = 0x200d_1298;
/// `STAT.WRPEND`: a register write is in flight (HRM Table 23-12).
pub const STAT_WRPEND: u32 = 1 << 0;
/// `STAT` bits a read does not clear: WRPEND, ALM, DAYALM (HRM p. 993).
pub const STAT_STICKY: u32 = STAT_WRPEND | (1 << 6) | (1 << 7);
/// `STAT.WRDONE`: a register write completed (HRM Table 23-12).
pub const STAT_WRITE_DONE: u32 = 1 << 1;
/// The RTC's SEC source, `RTC0_EVT` = 61 (HRM SEC interrupt list; `rtc_driver_open` installs
/// its handler on it).
pub const SID: u32 = 0x3d;

const NS_PER_S: u64 = 1_000_000_000;

/// `CLK` from its fields.
pub const fn clk(days: u32, hours: u32, minutes: u32, seconds: u32) -> u32 {
    (days << 17) | ((hours & 0x1f) << 12) | ((minutes & 0x3f) << 6) | (seconds & 0x3f)
}

/// `CLK` advanced by `secs` seconds, carrying through the fields.
pub fn clk_add(c: u32, secs: u64) -> u32 {
    let total = ((u64::from(c >> 17) * 24 + u64::from((c >> 12) & 0x1f)) * 60
        + u64::from((c >> 6) & 0x3f))
        * 60
        + u64::from(c & 0x3f)
        + secs;
    let (s, m) = (total % 60, total / 60);
    let (mi, h) = (m % 60, m / 60);
    let (hr, d) = (h % 24, h / 24);
    clk(d as u32, hr as u32, mi as u32, s as u32)
}

/// The RTC.
pub struct Rtc {
    sec: DeviceId,
    write_delay_ns: Option<u64>,
    irq: bool,
    base_clk: u32,
    base_ns: u64,
    alm: u32,
    ien: u32,
    stat: u32,
    stpwtch: u32,
    init: u32,
    seq: u64,
    pending: BTreeMap<u64, (u32, u32)>,
}

impl Rtc {
    /// An RTC raising its source on `sec`, `CLK` starting at `start` when the timeline is at 0.
    pub fn new(sec: DeviceId, start: u32) -> Rtc {
        Rtc {
            sec,
            write_delay_ns: None,
            irq: true,
            base_clk: start,
            base_ns: 0,
            alm: 0,
            ien: 0,
            stat: 0,
            stpwtch: 0,
            init: 0,
            seq: 0,
            pending: BTreeMap::new(),
        }
    }

    /// A fixed write completion delay instead of the HRM's next 1 Hz tick.
    pub fn set_write_delay_ns(&mut self, ns: u64) {
        self.write_delay_ns = Some(ns);
    }

    /// The delay until a write posted now completes: the next 1 Hz tick (HRM p. 989).
    fn write_delay(&self, now: u64) -> u64 {
        if let Some(d) = self.write_delay_ns {
            return d;
        }
        let since = now.saturating_sub(self.base_ns);
        (since / NS_PER_S + 1) * NS_PER_S - since
    }

    /// Whether a completion raises SEC source `0x3d` (on by default; off reproduces a run in
    /// which the RTC never interrupts, as the reference boot emulator's).
    pub fn set_irq(&mut self, on: bool) {
        self.irq = on;
    }

    fn clk_now(&self, now: u64) -> u32 {
        clk_add(self.base_clk, now.saturating_sub(self.base_ns) / NS_PER_S)
    }

    fn reg_value(&self, addr: u32, now: u64) -> Option<u32> {
        Some(match addr {
            CLK => self.clk_now(now),
            ALM => self.alm,
            IEN => self.ien,
            STAT => self.stat,
            STPWTCH => self.stpwtch,
            INIT => self.init,
            _ => return None,
        })
    }

    fn complete(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, v: u32) {
        let now = ctx.now_ns();
        match addr {
            CLK => {
                // the counter restarts from the new value at a whole second of its own
                self.base_clk = v;
                self.base_ns = now;
            }
            ALM => self.alm = v,
            STPWTCH => self.stpwtch = v,
            INIT => self.init = v,
            _ => return,
        }
        self.stat |= STAT_WRITE_DONE;
        if self.irq && self.ien & 1 != 0 {
            ctx.notify(self.sec, Request::Raise(SID).encode());
        }
    }
}

impl Device for Rtc {
    fn name(&self) -> &str {
        "rtc"
    }

    fn claims(&self) -> Vec<Range> {
        vec![Range::new(CLK, 0x20)]
    }

    fn read(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, width: Width) -> MmrRead {
        if addr & !3 == STAT {
            let wrpend = if self.pending.is_empty() {
                0
            } else {
                STAT_WRPEND
            };
            let v = self.stat | wrpend;
            // reading clears the event bits (HRM p. 993)
            self.stat &= STAT_STICKY;
            return MmrRead::Value((u64::from(v) >> (8 * (addr & 3))) & width.mask());
        }
        match self.reg_value(addr & !3, ctx.now_ns()) {
            Some(v) => MmrRead::Value((u64::from(v) >> (8 * (addr & 3))) & width.mask()),
            None => MmrRead::Backing,
        }
    }

    fn write(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, width: Width, value: u64) -> MmrWrite {
        if width != Width::B4 {
            return MmrWrite::Backing;
        }
        let v = value as u32;
        match addr {
            IEN => self.ien = v,
            STAT => {} // no effect (HRM p. 993)
            CLK | ALM | STPWTCH | INIT => {
                // a second write before the first completes is ignored (HRM p. 994)
                if self.pending.values().any(|&(a, _)| a == addr) {
                    return MmrWrite::Handled;
                }
                let seq = self.seq;
                self.seq += 1;
                self.pending.insert(seq, (addr, v));
                ctx.schedule(self.write_delay(ctx.now_ns()), seq);
            }
            _ => return MmrWrite::Backing,
        }
        MmrWrite::Handled
    }

    fn event(&mut self, ctx: &mut DeviceCtx<'_>, token: u64) {
        if let Some((addr, v)) = self.pending.remove(&token) {
            self.complete(ctx, addr, v);
        }
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.write_all(b"RTC1")?;
        w.put_u32(self.base_clk)?;
        w.put_u64(self.base_ns)?;
        for v in [self.alm, self.ien, self.stat, self.stpwtch, self.init] {
            w.put_u32(v)?;
        }
        w.put_u64(self.seq)?;
        w.put_u32(self.pending.len() as u32)?;
        for (&s, &(a, v)) in &self.pending {
            w.put_u64(s)?;
            w.put_u32(a)?;
            w.put_u32(v)?;
        }
        Ok(())
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        r.expect_tag(b"RTC1", "rtc")?;
        self.base_clk = r.get_u32()?;
        self.base_ns = r.get_u64()?;
        for v in [
            &mut self.alm,
            &mut self.ien,
            &mut self.stat,
            &mut self.stpwtch,
            &mut self.init,
        ] {
            *v = r.get_u32()?;
        }
        self.seq = r.get_u64()?;
        self.pending.clear();
        for _ in 0..r.get_u32()? {
            let s = r.get_u64()?;
            let a = r.get_u32()?;
            let v = r.get_u32()?;
            self.pending.insert(s, (a, v));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sec::{self, Sec, SCTL_SEN_IEN};
    use crate::testutil::*;

    #[test]
    fn fields_carry() {
        assert_eq!(clk_add(clk(0, 23, 59, 59), 1), clk(1, 0, 0, 0));
        assert_eq!(clk_add(clk(5, 1, 2, 3), 3600 + 61), clk(5, 2, 3, 4));
    }

    /// `rtc_driver_open` (read STAT, `IEN |= 1`, `IEN &= ~0xfe`, read INIT, write INIT & ~0x10)
    /// and then `rtc_set_count` queued behind it: the first completion interrupts, the "ISR"
    /// performs the queued write, and the second completion interrupts too. The counter ticks
    /// from the value written.
    #[test]
    fn driver_open_and_queued_write_complete_by_interrupt() {
        let (mut b, log) = bus();
        let sec = add(&mut b, Sec::new());
        add(&mut b, Rtc::new(sec, clk(10, 0, 0, 0)));
        w32(&mut b, sec::CCTL0, 1);
        w32(&mut b, sec::GCTL, 1);
        w32(&mut b, sec::SCTL0 + 8 * SID, SCTL_SEN_IEN);
        assert_eq!(r32(&mut b, STAT), 0);
        let i = r32(&mut b, IEN);
        w32(&mut b, IEN, i | 1);
        let i = r32(&mut b, IEN);
        w32(&mut b, IEN, i & !0xfe);
        let init = r32(&mut b, INIT);
        w32(&mut b, INIT, init & !0x10 | 0x20);
        assert_eq!(r32(&mut b, INIT), 0, "pending: the old value");
        // the driver now queues rtc_set_count's CLK value in software
        log.borrow_mut().clear();
        run_events(&mut b, NS_PER_S);
        assert_eq!(model_lines(&log), ["sec raise 3d"]);
        assert_eq!(r32(&mut b, INIT), 0x20);
        assert_eq!(r32(&mut b, sec::CEC_SID), SID);
        // the ISR: STAT bit 1 with a write pending -> the queued write
        assert_ne!(r32(&mut b, STAT) & STAT_WRITE_DONE, 0);
        w32(&mut b, STAT, STAT_WRITE_DONE);
        w32(&mut b, sec::END, SID);
        w32(&mut b, CLK, clk(20, 12, 0, 0));
        run_events(&mut b, 2 * NS_PER_S);
        assert_eq!(model_lines(&log), ["sec raise 3d"]);
        assert_eq!(r32(&mut b, CLK), clk(20, 12, 0, 0));
        run_events(&mut b, 2 * NS_PER_S + 61 * NS_PER_S);
        assert_eq!(r32(&mut b, CLK), clk(20, 12, 1, 1));
    }

    /// Without `IEN` bit 0 a completion sets the status bit only; a snapshot round-trips with
    /// a write in flight.
    #[test]
    fn no_interrupt_when_disabled_and_snapshot() {
        let (mut b, log) = bus();
        let sec = add(&mut b, Sec::new());
        let id = add(&mut b, Rtc::new(sec, 0));
        w32(&mut b, ALM, 7);
        let mut s = Vec::new();
        b.device(id).snapshot(&mut s).unwrap();
        let mut r2 = Rtc::new(sec, 0);
        r2.restore(&mut s.as_slice()).unwrap();
        let mut s2 = Vec::new();
        r2.snapshot(&mut s2).unwrap();
        assert_eq!(s, s2);
        run_events(&mut b, NS_PER_S);
        assert!(model_lines(&log).is_empty());
        assert_eq!(r32(&mut b, ALM), 7);
        assert_eq!(r32(&mut b, STAT), STAT_WRITE_DONE);
    }

    /// HRM §"RTC Status and Error Signals" (p. 993): `RTC_STAT` event bits are cleared by a
    /// read of the register (except WRPEND, ALM, DAYALM), and writes to it have no effect.
    #[test]
    fn stat_is_read_to_clear_and_ignores_writes() {
        let (mut b, _log) = bus();
        let sec = add(&mut b, Sec::new());
        add(&mut b, Rtc::new(sec, 0));
        w32(&mut b, ALM, 7);
        run_events(&mut b, NS_PER_S);
        w32(&mut b, STAT, STAT_WRITE_DONE);
        assert_eq!(r32(&mut b, STAT), STAT_WRITE_DONE, "a write does not clear");
        assert_eq!(r32(&mut b, STAT), 0, "the read did");
    }

    /// HRM §"Writes to the 1 Hz Registers" (p. 989) and the programming model (p. 994): a write
    /// completes at the next 1 Hz tick, WRPEND (STAT bit 0) is set until then, and a second write
    /// to the same register before completion is ignored.
    #[test]
    fn writes_complete_at_the_next_tick_with_wrpend() {
        let (mut b, _log) = bus();
        let sec = add(&mut b, Sec::new());
        add(&mut b, Rtc::new(sec, clk(0, 0, 0, 5)));
        run_events(&mut b, NS_PER_S / 4);
        w32(&mut b, ALM, 7);
        w32(&mut b, ALM, 9);
        assert_eq!(r32(&mut b, STAT), 1, "WRPEND");
        run_events(&mut b, NS_PER_S - 1);
        assert_eq!(r32(&mut b, ALM), 0, "not before the tick");
        assert_eq!(r32(&mut b, STAT) & 1, 1);
        run_events(&mut b, NS_PER_S);
        assert_eq!(r32(&mut b, ALM), 7, "the second write was ignored");
        assert_eq!(
            r32(&mut b, STAT),
            STAT_WRITE_DONE,
            "WRPEND clear, WRDONE set"
        );
        assert_eq!(r32(&mut b, CLK), clk(0, 0, 0, 6));
    }
}
