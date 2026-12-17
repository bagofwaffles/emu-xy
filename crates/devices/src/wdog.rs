//! WDOG0, the watchdog: a down-counter on SCLK0 that, when it expires, raises its SEC source;
//! the SEC's fault interface turns that into a system reset request to the RCU when the fault
//! path is armed (`sec`, `rcu`).
//!
//! HRM: chapter 22, "Watchdog Timer (WDOG)", reviewed against the HRM (Rev 1.0). Addresses,
//! Table A-78 (PDF p. 2223): `WDOG0_CTL` `0x20046000`, `WDOG0_CNT` `0x04`, `WDOG0_STAT` `0x08`.
//! `CTL`, Table 22-5 (p. 983): bits 4–11 WDEN, where `0xAD` disables and anything else
//! enables; bit 15 WDRO, set on expiry, W1C and cleared only while the watchdog is disabled;
//! power-on `0x0AD0` (Figure 22-3's reset row). `CNT` (p. 982): a write while disabled stores the
//! count and pre-loads `STAT`; a write while enabled is ignored. `STAT` (p. 984): the count,
//! decremented once per SCLK0 cycle while enabled, stopping at 0 with WDRO set; any write
//! reloads it from `CNT`, enabled or not. The expiry is SEC source 3, `WDOG0_EXP` (Table 22-2,
//! p. 981, level-sensitive).
//!
//! Behaviour:
//!
//! - Enabling (a `CTL` write whose WDEN is not `0xAD` while disabled) counts `STAT` down at SCLK0
//!   (`// observed:` the reboot path writes `WDOG0_CNT = 20000000`, `WDOG0_CTL = 1` and spins: 0.2
//!   s at the 100 MHz SCLK0 the INIT stage sets up). `STAT` reads the count now (computed from the
//!   timeline, no per-tick events). A write to `STAT` reloads it from `CNT`; a `CNT` write
//!   pre-loads `STAT` while disabled and is ignored while enabled. Enabled with a zero count, it
//!   expires at once.
//! - At zero: `CTL.WDRO` is set, the counter stops, the line `wdog expired` is logged, the SEC
//!   source is raised (`sec::Request::Raise`, source 3, `WDOG0_EXP` in Table 22-2; the reboot
//!   routes `SEC0_SCTL3` to the fault logic, `// observed:`). Whether that resets is the SEC's
//!   (`SCTL.SEN`/`FEN`, `GCTL.EN`, `FCTL.EN`/`SREN`, HRM ch. 8) and then the RCU's
//!   (`CTL.SRSTREQEN`, HRM Table 35-9) to decide; the watchdog itself has no reset output on this
//!   part (Table 22-2 lists `WDOG0_EXP` as its only signal to the system).
//! - Disabling (WDEN = `0xAD`) stops the counter, which holds its value; a pending expiry is
//!   dropped (the event carries a generation number). WDRO is cleared by a write of 1 that
//!   leaves the watchdog disabled (Table 22-5: "disabling ... and then writing a 1"; a single
//!   write doing both is accepted, which the sentence does not rule out).

use crate::sec::Request;
use bus::{Device, DeviceCtx, DeviceId, MmrRead, MmrWrite, Range};
use cpu_api::snap::{SnapRead, SnapWrite};
use cpu_api::Width;
use std::io::{Read, Write};

/// `WDOG0_CTL`.
pub const CTL: u32 = 0x2004_6000;
/// `WDOG0_CNT`.
pub const CNT: u32 = 0x2004_6004;
/// `WDOG0_STAT`.
pub const STAT: u32 = 0x2004_6008;
/// `CTL.WDRO`.
pub const CTL_WDRO: u32 = 1 << 15;
/// The `WDEN` value that disables.
pub const WDEN_DISABLE: u32 = 0xad;
/// The power-on `CTL` (HRM Figure 22-3).
pub const CTL_RESET: u32 = WDEN_DISABLE << 4;
/// WDOG0's SEC source, `WDOG0_EXP` (HRM Table 22-2).
pub const DEFAULT_SID: u32 = 3;
/// SCLK0 after the INIT stage (observed).
pub const DEFAULT_SCLK0_HZ: u64 = 100_000_000;

fn ticks_to_ns_ceil(ticks: u64, hz: u64) -> u64 {
    ((u128::from(ticks) * 1_000_000_000).div_ceil(u128::from(hz))) as u64
}

fn ns_to_ticks_floor(ns: u64, hz: u64) -> u64 {
    ((u128::from(ns) * u128::from(hz)) / 1_000_000_000) as u64
}

/// The watchdog.
pub struct Wdog {
    sec: DeviceId,
    sid: u32,
    sclk0_hz: u64,
    ctl: u32,
    cnt: u32,
    running: bool,
    start_ns: u64,
    start_count: u32,
    gen: u64,
}

impl Wdog {
    /// A watchdog raising its source on `sec`.
    pub fn new(sec: DeviceId) -> Wdog {
        Wdog {
            sec,
            sid: DEFAULT_SID,
            sclk0_hz: DEFAULT_SCLK0_HZ,
            ctl: CTL_RESET,
            cnt: 0,
            running: false,
            start_ns: 0,
            start_count: 0,
            gen: 0,
        }
    }

    /// The counting clock.
    pub fn set_sclk0_hz(&mut self, hz: u64) {
        self.sclk0_hz = hz.max(1);
    }

    /// The SEC source.
    pub fn set_sid(&mut self, sid: u32) {
        self.sid = sid;
    }

    fn enabled(ctl: u32) -> bool {
        (ctl >> 4) & 0xff != WDEN_DISABLE
    }

    fn count(&self, now: u64) -> u32 {
        if !self.running {
            return self.start_count;
        }
        let gone = ns_to_ticks_floor(now.saturating_sub(self.start_ns), self.sclk0_hz);
        u64::from(self.start_count).saturating_sub(gone) as u32
    }

    /// Count down from `count`.
    fn start(&mut self, ctx: &mut DeviceCtx<'_>, count: u32) {
        self.gen += 1;
        self.running = true;
        self.start_ns = ctx.now_ns();
        self.start_count = count;
        let delay = ticks_to_ns_ceil(u64::from(count), self.sclk0_hz);
        ctx.schedule(delay, self.gen);
    }

    fn stop(&mut self, now: u64) {
        self.start_count = self.count(now);
        self.running = false;
        self.gen += 1;
    }
}

impl Device for Wdog {
    fn name(&self) -> &str {
        "wdog"
    }

    fn claims(&self) -> Vec<Range> {
        vec![Range::new(CTL, 0x0c)]
    }

    fn reset(&mut self, _ctx: &mut DeviceCtx<'_>) {
        self.ctl = CTL_RESET;
        self.cnt = 0;
        self.running = false;
        self.start_count = 0;
        self.gen += 1;
    }

    fn read(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, width: Width) -> MmrRead {
        let v = match addr & !3 {
            CTL => self.ctl,
            CNT => self.cnt,
            STAT => self.count(ctx.now_ns()),
            _ => return MmrRead::Backing,
        };
        MmrRead::Value((u64::from(v) >> (8 * (addr & 3))) & width.mask())
    }

    fn write(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, width: Width, value: u64) -> MmrWrite {
        if width != Width::B4 {
            return MmrWrite::Backing;
        }
        let v = value as u32;
        match addr {
            CTL => {
                let was = Wdog::enabled(self.ctl);
                let now_on = Wdog::enabled(v);
                // WDRO is W1C only while disabled (HRM Table 22-5)
                let clear = if now_on { 0 } else { v & CTL_WDRO };
                self.ctl = (v & !CTL_WDRO) | ((self.ctl & CTL_WDRO) & !clear);
                if now_on && !was {
                    let from = self.start_count;
                    self.start(ctx, from);
                } else if !now_on && was {
                    self.stop(ctx.now_ns());
                }
            }
            CNT => {
                // ignored while enabled; pre-loads STAT while disabled (HRM p. 982)
                if !Wdog::enabled(self.ctl) {
                    self.cnt = v;
                    self.start_count = v;
                }
            }
            STAT => {
                let cnt = self.cnt;
                if Wdog::enabled(self.ctl) {
                    self.start(ctx, cnt);
                } else {
                    self.start_count = cnt;
                }
            }
            _ => return MmrWrite::Backing,
        }
        MmrWrite::Handled
    }

    fn event(&mut self, ctx: &mut DeviceCtx<'_>, token: u64) {
        if token != self.gen || !self.running {
            return;
        }
        self.running = false;
        self.start_count = 0;
        self.ctl |= CTL_WDRO;
        ctx.log("wdog expired");
        ctx.notify(self.sec, Request::Raise(self.sid).encode());
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.write_all(b"WDG1")?;
        w.put_u32(self.ctl)?;
        w.put_u32(self.cnt)?;
        w.put_u8(u8::from(self.running))?;
        w.put_u64(self.start_ns)?;
        w.put_u32(self.start_count)?;
        w.put_u64(self.gen)
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        r.expect_tag(b"WDG1", "wdog")?;
        self.ctl = r.get_u32()?;
        self.cnt = r.get_u32()?;
        self.running = r.get_u8()? != 0;
        self.start_ns = r.get_u64()?;
        self.start_count = r.get_u32()?;
        self.gen = r.get_u64()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rcu::{Rcu, ResetCause, ResetSignal, BMODE_SPI_MASTER, SEC0_FCTL};
    use crate::sec::{self, Sec};
    use crate::sec::{FCTL_EN, FCTL_SREN, FDLY, FSRDLY, SCTL_FEN, SCTL_SEN};
    use crate::testutil::*;

    /// The reboot path at `0x8c043304` / the bootloader's `system_reset`, as observed, ends in a
    /// fault reset 0.2 s after the watchdog is armed: WDOG0_EXP (Table 22-2) is pending at the SEC
    /// (SCTL3.SEN), a fault (SCTL3.FEN, GCTL.EN, FCTL.EN), whose system reset request (FCTL.SREN,
    /// no delays) the RCU honours (CTL.SRSTREQEN).
    #[test]
    fn reboot_sequence_resets_after_the_count() {
        let (mut b, log) = bus();
        let sec = add(&mut b, Sec::new());
        let signal = ResetSignal::new();
        add(
            &mut b,
            Rcu::new(BMODE_SPI_MASTER, signal.clone()).with_sec(sec),
        );
        let wd = add(&mut b, Wdog::new(sec));
        b.reset_devices();
        assert_eq!(r32(&mut b, CTL), CTL_RESET, "disabled at power-on");
        // RCU part of the sequence
        w32(&mut b, crate::rcu::MSG_CLR, 0xffff_ffff);
        w32(&mut b, crate::rcu::STAT, 0xf);
        let c = r32(&mut b, crate::rcu::CTL);
        w32(&mut b, crate::rcu::CTL, c | crate::rcu::CTL_FAULT_RESET);
        // SEC fault enables
        w32(&mut b, sec::GCTL, 1);
        w32(&mut b, sec::SCTL0 + 8 * 3, 6);
        w32(&mut b, SEC0_FCTL, 0x41);
        // arm
        w32(&mut b, CNT, 20_000_000);
        w32(&mut b, CTL, 1);
        log.borrow_mut().clear();
        run_events(&mut b, 100_000_000);
        assert_eq!(r32(&mut b, STAT), 10_000_000, "half way at 0.1 s");
        assert_eq!(signal.peek(), None);
        run_events(&mut b, 199_999_999);
        assert_eq!(signal.peek(), None);
        run_events(&mut b, 200_000_000);
        assert_eq!(
            model_lines(&log),
            [
                "wdog expired",
                "sec fault 3",
                "sec raise 3 (masked)",
                "rcu system reset (watchdog)",
            ]
        );
        assert_eq!(signal.take().unwrap().cause, ResetCause::Fault(3));
        assert_eq!(r32(&mut b, STAT), 0);
        assert_ne!(r32(&mut b, CTL) & CTL_WDRO, 0);
        w32(&mut b, CTL, CTL_RESET | CTL_WDRO);
        assert_eq!(r32(&mut b, CTL) & CTL_WDRO, 0, "W1C");
        let _ = wd;
    }

    /// Each gate of the chain on its own stops the reset (HRM Table 8-26 SEN and FEN, Table 8-23
    /// GCTL.EN, Table 8-15 FCTL.EN and SREN, Table 35-9 SRSTREQEN); with all of them open the
    /// request follows the expiry by `FDLY + FSRDLY` SEC clock periods (Tables 8-16, 8-20).
    #[test]
    fn every_gate_of_the_fault_path_and_the_delays() {
        let arm = |drop: u32, delays: (u32, u32)| {
            let (mut b, log) = bus();
            let sec = add(&mut b, Sec::new());
            let signal = ResetSignal::new();
            add(
                &mut b,
                Rcu::new(BMODE_SPI_MASTER, signal.clone()).with_sec(sec),
            );
            add(&mut b, Wdog::new(sec));
            b.reset_devices();
            let on = |bit: u32| drop != bit;
            if on(1) {
                w32(&mut b, crate::rcu::CTL, crate::rcu::CTL_SRSTREQEN);
            }
            if on(2) {
                w32(&mut b, sec::GCTL, 1);
            }
            let sctl = if on(3) { SCTL_SEN } else { 0 } | if on(4) { SCTL_FEN } else { 0 };
            w32(&mut b, sec::SCTL0 + 8 * 3, sctl);
            let fctl = if on(5) { FCTL_EN } else { 0 } | if on(6) { FCTL_SREN } else { 0 };
            w32(&mut b, SEC0_FCTL, fctl);
            w32(&mut b, FDLY, delays.0);
            w32(&mut b, FSRDLY, delays.1);
            w32(&mut b, CNT, 1000);
            w32(&mut b, CTL, 0);
            log.borrow_mut().clear();
            (b, log, signal)
        };
        // expiry at 10 us (1000 ticks of 100 MHz)
        for drop in 1..=6 {
            let (mut b, log, signal) = arm(drop, (0, 0));
            run_events(&mut b, 1_000_000);
            assert_eq!(signal.peek(), None, "gate {drop} closed");
            let lines = model_lines(&log);
            assert_eq!(lines[0], "wdog expired");
        }
        let (mut b, _log, signal) = arm(0, (0x100, 0x100));
        // 0x200 periods of SYSCLK 200 MHz: 2.56 us after the expiry
        run_events(&mut b, 12_559);
        assert_eq!(signal.peek(), None);
        run_events(&mut b, 12_560);
        let req = signal.take().unwrap();
        assert_eq!((req.cause, req.at_ns), (ResetCause::Fault(3), 12_560));
    }

    /// Servicing reloads the count; disabling drops the pending expiry; a snapshot round-trips.
    #[test]
    fn service_disable_and_snapshot() {
        let (mut b, log) = bus();
        let sec = add(&mut b, Sec::new());
        let wd = add(&mut b, Wdog::new(sec));
        w32(&mut b, CNT, 1000);
        w32(&mut b, CTL, 0);
        run_events(&mut b, 5_000);
        assert_eq!(r32(&mut b, STAT), 500);
        w32(&mut b, STAT, 0); // service
        run_events(&mut b, 10_000);
        assert_eq!(r32(&mut b, STAT), 500);
        let mut s = Vec::new();
        b.device(wd).snapshot(&mut s).unwrap();
        let mut w2 = Wdog::new(sec);
        w2.restore(&mut s.as_slice()).unwrap();
        let mut s2 = Vec::new();
        w2.snapshot(&mut s2).unwrap();
        assert_eq!(s, s2);
        w32(&mut b, CTL, CTL_RESET);
        run_events(&mut b, 100_000);
        assert!(model_lines(&log).is_empty(), "no expiry once disabled");
        assert_eq!(r32(&mut b, STAT), 500);
    }

    /// HRM `WDOG_CNT` description (p. 982) and `WDOG_STAT` description (p. 984): a `CNT`
    /// write while disabled pre-loads `STAT`; while enabled it is ignored; enabling counts
    /// down from `STAT`, it does not reload from `CNT`.
    #[test]
    fn cnt_preloads_when_disabled_and_is_locked_when_enabled() {
        let (mut b, _log) = bus();
        let sec = add(&mut b, Sec::new());
        add(&mut b, Wdog::new(sec));
        w32(&mut b, CNT, 1000);
        assert_eq!(r32(&mut b, STAT), 1000, "pre-loaded while disabled");
        w32(&mut b, CTL, 0);
        run_events(&mut b, 5_000);
        w32(&mut b, CNT, 7);
        assert_eq!(r32(&mut b, CNT), 1000, "CNT is ignored while enabled");
        w32(&mut b, CTL, CTL_RESET);
        assert_eq!(r32(&mut b, STAT), 500, "held while disabled");
        w32(&mut b, CTL, 0);
        assert_eq!(r32(&mut b, STAT), 500, "enabling resumes from STAT");
        run_events(&mut b, 6_000);
        assert_eq!(r32(&mut b, STAT), 400);
    }

    /// HRM Table 22-5: WDRO is cleared only by disabling the watchdog and writing 1 to it.
    #[test]
    fn wdro_clears_only_while_disabled() {
        let (mut b, _log) = bus();
        let sec = add(&mut b, Sec::new());
        add(&mut b, Wdog::new(sec));
        w32(&mut b, CNT, 10);
        w32(&mut b, CTL, 0);
        run_events(&mut b, 1_000);
        assert_ne!(r32(&mut b, CTL) & CTL_WDRO, 0, "expired");
        w32(&mut b, CTL, CTL_WDRO);
        assert_ne!(r32(&mut b, CTL) & CTL_WDRO, 0, "still enabled: WDRO stays");
        w32(&mut b, CTL, CTL_RESET);
        assert_ne!(r32(&mut b, CTL) & CTL_WDRO, 0, "disabled, no 1 written");
        w32(&mut b, CTL, CTL_RESET | CTL_WDRO);
        assert_eq!(r32(&mut b, CTL) & CTL_WDRO, 0);
    }
}
