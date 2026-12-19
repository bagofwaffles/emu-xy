//! The general-purpose timer block (TIMER0, timers 0–7): periodic and single-pulse data events
//! into the SEC.
//!
//! HRM Rev 1.0 chapter 21, "General-Purpose Timer (TIMER)". Addresses from Table A-71 (p. 2200):
//! `TIMER0_RUN` `0x20043004`, `TIMER0_RUN_SET` `0x20043008`, `TIMER0_RUN_CLR` `0x2004300c`,
//! `TIMER0_STOP_CFG` `0x20043010`, `TIMER0_STOP_CFG_SET` `0x20043014`, `TIMER0_STOP_CFG_CLR`
//! `0x20043018`, `TIMER0_DATA_IMSK` `0x2004301c`, `TIMER0_STAT_IMSK` `0x20043020`,
//! `TIMER0_TRG_MSK` `0x20043024`, `TIMER0_TRG_IE` `0x20043028`, `TIMER0_DATA_ILAT`
//! `0x2004302c`, `TIMER0_STAT_ILAT` `0x20043030`; timer `n`'s `TMR_CFG`, `TMR_CNT`, `TMR_PER`,
//! `TMR_WID`, `TMR_DLY` at `0x20043060 + 0x20 n`. Timer `n`'s data interrupt is SEC source
//! `TIMER0_TMR n` = `0xb + n` (Table 8-2, p. 265).
//!
//! Behaviour:
//!
//! - `RUN` bits 7:0 are R/W, write 1 starts and 0 stops (Table 21-28, p. 960); `RUN_SET` and
//!   `RUN_CLR` are its R0/W1S and R0/W1C aliases (Tables 21-30, 21-29, p. 961-963), and
//!   `STOP_CFG_SET`/`STOP_CFG_CLR` likewise for `STOP_CFG` (Tables 21-35, 21-34, p. 966-967;
//!   `STOP_CFG` is stored, its stop behaviour not modelled). A started timer makes a periodic
//!   data event every `max(PER, 1000)` SCLK0 cycles, `× 4` core cycles (SCLK0 = CCLK/4 after
//!   the INIT stage's CGU programming). The 1000 floor is
//!   the reference boot emulator's guard against a zero period (its source, lines 171–174, 238–247,
//!   320–328).
//! - `DATA_ILAT` bits 7:0 are R/W1C and latch only requests `DATA_IMSK` unmasks; a set bit holds
//!   while masked (Table 21-25, p. 956). An unmasked event latches bit `n` and raises source
//!   `0xb + n`; a masked one does neither. The next event is due one period after this one's
//!   due time, so the tick train does not drift. `PER` is re-read at each tick.
//! - The firmware's timer 7 (`CFG` `0x2c`: TMODE continuous PWMOUT, IRQMODE width-plus-delay,
//!   `WID` 1, `DLY` 0; Table 21-36, p. 971-972) interrupts once per period. The hardware's first
//!   interrupt comes `WID + DLY` after the start; the model's comes one period after it (as
//!   the reference's). Every `TMODE` but single-pulse is run as this periodic train.
//! - Single-pulse PWMOUT (`TMODE` 13, Table 21-36; "Single-Pulse PWMOUT Mode", p. 21-6/21-7):
//!   `DLY` places the pulse's assertion and `WID` its length, `PER` is unused. At the end of
//!   the pulse, `DLY + WID` SCLK0 cycles after the start, the timer stops itself and its `RUN`
//!   bit clears; a new 1 written to `RUN` (or `RUN_SET`) makes another pulse. The data request
//!   follows `IRQMODE` (p. 21-44): 1 (delay expired) at `DLY`, 2 (width plus delay) at the
//!   pulse's end, and 0 or 3 (not valid for single pulse) none. `CFG`, `DLY` and `WID` are
//!   read when the timer starts; there is no 1000-cycle floor (one pulse cannot flood the
//!   timeline), only a floor of one SCLK0 cycle per event.
//! - A tick of a timer that was stopped is silent; the train ends there, and a start begins a
//!   new train whose first tick is a period after it: a tick left from an earlier train is
//!   silent too (a timer stopped and started again within a period does not tick early). The
//!   timer is not
//!   counted: the bootloader only uses the 1 ms tick of timer 7 (`// observed:`
//!   `usb_os_delay_busy`). `CNT` is read-only (R/NW, Table 21-37) and reads 1, the count a
//!   timer starts from (p. 21-4; the diagrams count from 01): `// observed:` a unit's master
//!   read 1 from every stopped timer's `CNT`, before and after writing ones and zeros to it (the
//!   hardware sweep's mask pass, `docs/devices/measured.md`). A running timer's count is not
//!   modelled and reads 1 too.
//! - The registers keep only the bits the HRM defines, as the unit's mask pass showed for
//!   TIMER0: `DATA_IMSK`, `STAT_IMSK` and `TRG_MSK` bits 7:0 (Tables 21-26, 21-32, 21-42),
//!   `TMR_CFG` bits 16:0 (Table 21-36). `TRG_IE` was not measured and keeps every bit.
//! - Not modelled, `// observed:` on the unit: `PER`, `WID` and `DLY` read the active value and
//!   a write goes to a buffer that becomes active when the timer starts or at the end of a
//!   period (HRM "Period, Width and Delay Register Interaction", p. 21-5; Table 21-6 has them
//!   not writable in IDLE mode); the mask pass read 0 from them after writing ones while the
//!   timers were stopped and idle. The model stores what is written and reads it back, because
//!   the reference boot emulator does: its hold run reads back `TMR7_PER` = `0x186a0` right after
//!   writing it, before the start (`mmr.log` line 229), and the replay test compares that read.
//! - `// observed:` `DATA_IMSK`, `STAT_IMSK`, `TRG_MSK` and `TRG_IE` read 0 before the firmware's
//!   first write (hold run `mmr.log` lines 204-220); the HRM's reset value is `0xFFFF` (p. 957,
//!   964, and the TRG_IE/TRG_MSK descriptions). The model keeps the observed 0.

use crate::sec::Request;
use crate::util::{cycles_ns, DEFAULT_CCLK_HZ};
use bus::{Device, DeviceCtx, DeviceId, MmrRead, MmrWrite, Range};
use cpu_api::snap::{SnapRead, SnapWrite};
use cpu_api::Width;
use std::io::{Read, Write};

/// The block's base.
pub const TIMER_BASE: u32 = 0x2004_3000;
/// `TIMER0_RUN`.
pub const RUN: u32 = TIMER_BASE + 0x04;
/// `TIMER0_RUN_SET`.
pub const RUN_SET: u32 = TIMER_BASE + 0x08;
/// `TIMER0_RUN_CLR`.
pub const RUN_CLR: u32 = TIMER_BASE + 0x0c;
/// `TIMER0_STOP_CFG`.
pub const STOP_CFG: u32 = TIMER_BASE + 0x10;
/// `TIMER0_STOP_CFG_SET`, the write-one-to-set alias of `STOP_CFG`.
pub const STOP_CFG_SET: u32 = TIMER_BASE + 0x14;
/// `TIMER0_STOP_CFG_CLR`, the write-one-to-clear alias of `STOP_CFG`.
pub const STOP_CFG_CLR: u32 = TIMER_BASE + 0x18;
/// `TIMER0_DATA_IMSK`.
pub const DATA_IMSK: u32 = TIMER_BASE + 0x1c;
/// `TIMER0_STAT_IMSK`.
pub const STAT_IMSK: u32 = TIMER_BASE + 0x20;
/// `TIMER0_TRG_MSK`.
pub const TRG_MSK: u32 = TIMER_BASE + 0x24;
/// The bits `DATA_IMSK`, `STAT_IMSK` and `TRG_MSK` keep (one per timer).
pub const TIMER_BITS: u32 = 0xff;
/// The bits `TMR_CFG` keeps (Table 21-36: bits 16:0).
pub const CFG_BITS: u32 = 0x1_ffff;
/// `TMR_CNT` relative to `TMR_CFG`.
pub const CNT_OFFSET: u32 = 4;
/// What `TMR_CNT` reads.
pub const CNT_VALUE: u32 = 1;
/// `TIMER0_DATA_ILAT`.
pub const DATA_ILAT: u32 = TIMER_BASE + 0x2c;
/// Timer 0's `TMR_CFG`; timer `n`'s registers are `0x20 n` further.
pub const TMR0_CFG: u32 = TIMER_BASE + 0x60;
/// `TMR_PER` relative to `TMR_CFG`.
pub const PER_OFFSET: u32 = 8;
/// `TMR_WID` relative to `TMR_CFG`.
pub const WID_OFFSET: u32 = 0xc;
/// `TMR_DLY` relative to `TMR_CFG`.
pub const DLY_OFFSET: u32 = 0x10;
/// `TMR_CFG.TMODE` (bits 3:0) for single-pulse PWMOUT (Table 21-36).
pub const TMODE_SINGLE_PULSE: u32 = 13;
/// `TMR_CFG.TMODE` for continuous PWMOUT.
pub const TMODE_CONTINUOUS: u32 = 12;
/// `TMR_CFG.IRQMODE` (bits 5:4): the delay-expired request.
pub const IRQMODE_DELAY: u8 = 1;
/// `TMR_CFG.IRQMODE`: the width-plus-delay-expired request.
pub const IRQMODE_WIDTH_PLUS_DELAY: u8 = 2;
/// The SEC source of timer 0's data interrupt.
pub const TIMER0_SID: u32 = 0xb;
/// Timers in the block.
pub const TIMERS: u32 = 8;
/// The period floor the reference applies, in SCLK0 cycles.
pub const MIN_PER: u64 = 1000;
/// Core cycles per SCLK0 cycle.
pub const CCLK_PER_SCLK0: u64 = 4;

/// Timer `n`'s `TMR_PER`.
pub const fn per(n: u32) -> u32 {
    TMR0_CFG + 0x20 * n + PER_OFFSET
}

/// Timer `n`'s `TMR_CFG`.
pub const fn cfg(n: u32) -> u32 {
    TMR0_CFG + 0x20 * n
}

/// Timer `n`'s `TMR_WID`.
pub const fn wid(n: u32) -> u32 {
    TMR0_CFG + 0x20 * n + WID_OFFSET
}

/// Timer `n`'s `TMR_DLY`.
pub const fn dly(n: u32) -> u32 {
    TMR0_CFG + 0x20 * n + DLY_OFFSET
}

/// The block.
pub struct Timer {
    run: u32,
    ilat: u32,
    sec: DeviceId,
    cclk_hz: u64,
    /// Per timer, the due time of its train's next tick (`ANY_DUE`: any tick, a snapshot's
    /// before the dues were kept); for a single pulse, the due time of the pulse's end.
    due: [u64; TIMERS as usize],
    /// Bit `n`: timer `n`'s current run is a single pulse (its `TMODE` at the start was 13).
    single: u32,
    /// Per timer, the `IRQMODE` its single pulse started with.
    irqmode: [u8; TIMERS as usize],
}

/// A timer whose ticks are all its train's.
const ANY_DUE: u64 = u64::MAX;

/// Token bit marking a single pulse's delay-expired request (the token's due time is still the
/// pulse's end, which names the run).
const DELAY_EVENT: u64 = 1 << 3;

impl Timer {
    /// Timers raising their sources on `sec`, with delays at `cclk_hz`.
    pub fn new(sec: DeviceId, cclk_hz: u64) -> Timer {
        Timer {
            run: 0,
            ilat: 0,
            sec,
            cclk_hz,
            due: [ANY_DUE; TIMERS as usize],
            single: 0,
            irqmode: [0; TIMERS as usize],
        }
    }

    /// With the default core clock.
    pub fn with_default_clock(sec: DeviceId) -> Timer {
        Timer::new(sec, DEFAULT_CCLK_HZ)
    }

    fn period_ns(&self, ctx: &DeviceCtx<'_>, t: u32) -> u64 {
        let p = u64::from(ctx.backing_u32(per(t))).max(MIN_PER) * CCLK_PER_SCLK0;
        cycles_ns(p, self.cclk_hz)
    }

    /// `n` SCLK0 cycles (at least one) in nanoseconds.
    fn sclk0_ns(&self, n: u64) -> u64 {
        cycles_ns(n.max(1) * CCLK_PER_SCLK0, self.cclk_hz)
    }

    /// The event token of a tick of timer `t` due at `due_ns` (the due time rides in the token
    /// so that a train is drift-free and independent of any other train of the same timer).
    /// Bit 3 is [`DELAY_EVENT`].
    pub fn tick_token(t: u32, due_ns: u64) -> u64 {
        u64::from(t & 7) | (due_ns << 4)
    }

    /// The timer a tick token belongs to.
    pub fn token_timer(token: u64) -> u32 {
        (token & 7) as u32
    }

    /// `RUN` becomes `run`: every timer going from stopped to running starts a train; a
    /// stopped timer's pending tick is silent.
    fn set_run(&mut self, ctx: &mut DeviceCtx<'_>, run: u32) {
        for t in 0..TIMERS {
            if run & !self.run & (1 << t) != 0 {
                self.start(ctx, t);
            }
        }
        self.run = run;
    }

    fn start(&mut self, ctx: &mut DeviceCtx<'_>, t: u32) {
        let c = ctx.backing_u32(cfg(t));
        if c & 0xf == TMODE_SINGLE_PULSE {
            self.start_single(ctx, t, c);
            return;
        }
        self.single &= !(1 << t);
        let due = ctx.now_ns().saturating_add(self.period_ns(ctx, t));
        self.due[t as usize] = due;
        ctx.schedule_at(due, Timer::tick_token(t, due));
    }

    /// HRM p. 21-6: the pulse asserts at `DLY` and lasts `WID`; the timer then stops itself.
    fn start_single(&mut self, ctx: &mut DeviceCtx<'_>, t: u32, c: u32) {
        let d = u64::from(ctx.backing_u32(dly(t)));
        let w = u64::from(ctx.backing_u32(wid(t)));
        let now = ctx.now_ns();
        let end = now.saturating_add(self.sclk0_ns(d + w));
        let irqmode = ((c >> 4) & 3) as u8;
        self.single |= 1 << t;
        self.irqmode[t as usize] = irqmode;
        self.due[t as usize] = end;
        if irqmode == IRQMODE_DELAY {
            let at = now.saturating_add(self.sclk0_ns(d)).min(end);
            ctx.schedule_at(at, Timer::tick_token(t, end) | DELAY_EVENT);
        }
        ctx.schedule_at(end, Timer::tick_token(t, end));
    }

    /// The offset of `addr`'s word in its timer's `TMR_CFG`..`TMR_DLY` group, if it is in one.
    fn tmr_reg(addr: u32) -> Option<u32> {
        let off = addr.checked_sub(TMR0_CFG)?;
        (off < 0x20 * TIMERS && off & 0x1f <= DLY_OFFSET + 3).then_some(off & 0x1c)
    }

    /// An unmasked data request latches `DATA_ILAT` bit `t` and raises the timer's source.
    fn request(&mut self, ctx: &mut DeviceCtx<'_>, t: u32) {
        if ctx.backing_u32(DATA_IMSK) & (1 << t) == 0 {
            self.ilat |= 1 << t;
            ctx.notify(self.sec, Request::Raise(TIMER0_SID + t).encode());
        }
    }
}

impl Device for Timer {
    fn name(&self) -> &str {
        "timer"
    }

    fn claims(&self) -> Vec<Range> {
        vec![Range::new(TIMER_BASE, 0x200)]
    }

    fn read(&mut self, _ctx: &mut DeviceCtx<'_>, addr: u32, width: Width) -> MmrRead {
        match addr {
            RUN => MmrRead::Value(u64::from(self.run)),
            DATA_ILAT => MmrRead::Value(u64::from(self.ilat)),
            RUN_SET | RUN_CLR | STOP_CFG_SET | STOP_CFG_CLR => MmrRead::Value(0),
            _ if Timer::tmr_reg(addr) == Some(CNT_OFFSET) => {
                MmrRead::Value((u64::from(CNT_VALUE) >> (8 * (addr & 3))) & width.mask())
            }
            _ => MmrRead::Backing,
        }
    }

    fn write(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, width: Width, value: u64) -> MmrWrite {
        let v = value as u32 & 0xff;
        let keep = match (addr & !3, Timer::tmr_reg(addr)) {
            (DATA_IMSK | STAT_IMSK | TRG_MSK, _) => Some(TIMER_BITS),
            (_, Some(0)) => Some(CFG_BITS),
            (_, Some(CNT_OFFSET)) => return MmrWrite::Handled,
            _ => None,
        };
        if let Some(keep) = keep {
            let lane = u64::from(keep) >> (8 * (addr & 3));
            crate::util::store_backing(ctx, addr, width, value & lane);
            return MmrWrite::Handled;
        }
        match addr {
            RUN => self.set_run(ctx, v),
            RUN_SET => self.set_run(ctx, self.run | v),
            RUN_CLR => self.set_run(ctx, self.run & !v),
            STOP_CFG_SET => ctx.set_backing_u32(STOP_CFG, ctx.backing_u32(STOP_CFG) | v),
            STOP_CFG_CLR => ctx.set_backing_u32(STOP_CFG, ctx.backing_u32(STOP_CFG) & !v),
            DATA_ILAT => {
                self.ilat &= !v;
                return MmrWrite::Backing;
            }
            _ => return MmrWrite::Backing,
        }
        MmrWrite::Handled
    }

    fn event(&mut self, ctx: &mut DeviceCtx<'_>, token: u64) {
        let t = Timer::token_timer(token);
        let due = token >> 4;
        let mine = self.due[t as usize];
        if self.run & (1 << t) == 0 || (mine != ANY_DUE && mine != due) {
            return;
        }
        if self.single & (1 << t) != 0 {
            if token & DELAY_EVENT != 0 {
                ctx.log_fmt(format_args!("timer{t} delay"));
                self.request(ctx, t);
                return;
            }
            // HRM p. 21-7: at the end of the pulse the timer stops and its RUN bit clears.
            self.run &= !(1 << t);
            self.single &= !(1 << t);
            ctx.log_fmt(format_args!("timer{t} pulse end"));
            if self.irqmode[t as usize] == IRQMODE_WIDTH_PLUS_DELAY {
                self.request(ctx, t);
            }
            return;
        }
        if token & DELAY_EVENT != 0 {
            return;
        }
        let next = due.saturating_add(self.period_ns(ctx, t));
        self.due[t as usize] = next;
        ctx.schedule_at(next, Timer::tick_token(t, next));
        ctx.log_fmt(format_args!("timer{t} tick"));
        self.request(ctx, t);
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.write_all(b"TMR3")?;
        w.put_u32(self.run)?;
        w.put_u32(self.ilat)?;
        w.put_u64(self.cclk_hz)?;
        for &d in &self.due {
            w.put_u64(d)?;
        }
        w.put_u32(self.single)?;
        for &m in &self.irqmode {
            w.put_u8(m)?;
        }
        Ok(())
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        let mut tag = [0u8; 4];
        r.read_exact_into(&mut tag)?;
        if &tag != b"TMR1" && &tag != b"TMR2" && &tag != b"TMR3" {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "timer: bad snapshot tag",
            ));
        }
        self.run = r.get_u32()?;
        self.ilat = r.get_u32()?;
        self.cclk_hz = r.get_u64()?;
        self.due = [ANY_DUE; TIMERS as usize];
        self.single = 0;
        self.irqmode = [0; TIMERS as usize];
        if &tag != b"TMR1" {
            for d in &mut self.due {
                *d = r.get_u64()?;
            }
        }
        if &tag == b"TMR3" {
            self.single = r.get_u32()?;
            for m in &mut self.irqmode {
                *m = r.get_u8()?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sec::{self, Sec, SCTL_SEN_IEN};
    use crate::testutil::*;

    /// The bootloader's timer 7 setup as the notes describe it (a 1 ms tick: PER = SCLK0/1000
    /// = 100,000 at 100 MHz): mask the data interrupt, write CFG and PER, run.
    #[test]
    fn periodic_tick_latches_and_raises() {
        let (mut b, log) = bus();
        let sec = add(&mut b, Sec::new());
        let tmr = add(&mut b, Timer::with_default_clock(sec));
        w32(&mut b, sec::CCTL0, 1);
        w32(&mut b, sec::GCTL, 1);
        w32(&mut b, sec::SCTL0 + 8 * (TIMER0_SID + 7), SCTL_SEN_IEN);
        w32(&mut b, RUN_CLR, 0x80);
        w32(&mut b, DATA_ILAT, 0x80);
        w32(&mut b, DATA_IMSK, 0);
        w32(&mut b, TMR0_CFG + 0x20 * 7, 0x2c);
        w32(&mut b, per(7), 100_000);
        w32(&mut b, RUN_SET, 0x80);
        assert_eq!(r32(&mut b, RUN), 0x80);
        assert_eq!(b.timeline().peek_due(), Some(1_000_000), "1 ms at 400 MHz");
        run_events(&mut b, 1_000_000);
        assert_eq!(model_lines(&log), ["timer7 tick", "sec raise 12"]);
        assert_eq!(r32(&mut b, DATA_ILAT), 0x80);
        w32(&mut b, DATA_ILAT, 0x80);
        assert_eq!(r32(&mut b, DATA_ILAT), 0);
        w32(&mut b, sec::END, TIMER0_SID + 7);
        assert_eq!(b.timeline().peek_due(), Some(2_000_000), "no drift");
        // masked: the tick neither latches nor raises; a stopped timer ticks no more
        w32(&mut b, DATA_IMSK, 0x80);
        run_events(&mut b, 2_000_000);
        assert_eq!(model_lines(&log), ["timer7 tick"]);
        w32(&mut b, RUN_CLR, 0x80);
        run_events(&mut b, 5_000_000);
        assert_eq!(model_lines(&log), Vec::<String>::new());
        assert!(b.timeline().is_empty());
        // RUN_SET while running starts no second train; a zero period gets the floor
        w32(&mut b, per(0), 0);
        w32(&mut b, RUN_SET, 0x01);
        w32(&mut b, RUN_SET, 0x01);
        assert_eq!(b.timeline().len(), 1);
        assert_eq!(b.timeline().peek_due(), Some(5_000_000 + 10_000));
        let mut s = Vec::new();
        b.device(tmr).snapshot(&mut s).unwrap();
        let mut t2 = Timer::new(sec, 1);
        t2.restore(&mut s.as_slice()).unwrap();
        assert_eq!(t2.run, 1);
        assert_eq!(t2.cclk_hz, DEFAULT_CCLK_HZ);
    }

    /// A timer stopped and started again within a period: the tick left from the first train
    /// is silent, and the first tick comes a period after the new start.
    #[test]
    fn a_restarted_timer_ticks_a_period_after_its_new_start() {
        let (mut b, log) = timer7_bus();
        w32(&mut b, DATA_IMSK, 0);
        w32(&mut b, RUN_SET, 0x80);
        run_events(&mut b, 400_000);
        w32(&mut b, RUN_CLR, 0x80);
        w32(&mut b, RUN_SET, 0x80);
        run_events(&mut b, 1_000_000);
        assert_eq!(
            model_lines(&log),
            Vec::<String>::new(),
            "the old train's tick"
        );
        run_events(&mut b, 1_400_000);
        assert_eq!(model_lines(&log), ["timer7 tick", "sec raise 12"]);
        // and a snapshot keeps the train's due time
        let mut s = Vec::new();
        let mut t = Timer::with_default_clock(DeviceId(0));
        t.due[7] = 2_400_000;
        t.snapshot(&mut s).unwrap();
        let mut t2 = Timer::with_default_clock(DeviceId(0));
        t2.restore(&mut s.as_slice()).unwrap();
        assert_eq!(t2.due[7], 2_400_000);
    }

    fn timer7_bus() -> (bus::SystemBus, Log) {
        let (mut b, log) = bus();
        let sec = add(&mut b, Sec::new());
        add(&mut b, Timer::with_default_clock(sec));
        w32(&mut b, sec::CCTL0, 1);
        w32(&mut b, sec::GCTL, 1);
        w32(&mut b, sec::SCTL0 + 8 * (TIMER0_SID + 7), SCTL_SEN_IEN);
        w32(&mut b, per(7), 100_000);
        (b, log)
    }

    /// HRM Table 21-28: `TIMER_RUN` bits are R/W, write 1 starts and write 0 stops.
    #[test]
    fn writing_run_starts_and_stops_timers() {
        let (mut b, log) = timer7_bus();
        w32(&mut b, DATA_IMSK, 0);
        w32(&mut b, RUN, 0x80);
        assert_eq!(r32(&mut b, RUN), 0x80);
        assert_eq!(b.timeline().peek_due(), Some(1_000_000));
        run_events(&mut b, 1_000_000);
        assert_eq!(model_lines(&log), ["timer7 tick", "sec raise 12"]);
        w32(&mut b, RUN, 0);
        assert_eq!(r32(&mut b, RUN), 0);
        run_events(&mut b, 3_000_000);
        assert_eq!(model_lines(&log), Vec::<String>::new());
    }

    /// HRM Tables 21-29, 21-30, 21-34, 21-35: the `_SET` and `_CLR` aliases read 0 and set or
    /// clear bits of `RUN` and `STOP_CFG`.
    #[test]
    fn the_set_and_clear_aliases_read_zero() {
        let (mut b, _log) = timer7_bus();
        w32(&mut b, RUN_SET, 0x80);
        assert_eq!(r32(&mut b, RUN_SET), 0);
        assert_eq!(r32(&mut b, RUN), 0x80);
        w32(&mut b, RUN_CLR, 0x80);
        assert_eq!(r32(&mut b, RUN_CLR), 0);
        assert_eq!(r32(&mut b, RUN), 0);
        w32(&mut b, STOP_CFG_SET, 0x80);
        assert_eq!(r32(&mut b, STOP_CFG_SET), 0);
        assert_eq!(r32(&mut b, STOP_CFG), 0x80);
        w32(&mut b, STOP_CFG_CLR, 0x80);
        assert_eq!(r32(&mut b, STOP_CFG_CLR), 0);
        assert_eq!(r32(&mut b, STOP_CFG), 0);
    }

    /// HRM Table 21-25 and p. 956: `DATA_ILAT` latches only requests `DATA_IMSK` unmasks; a
    /// bit already set holds while masked.
    #[test]
    fn a_masked_request_does_not_latch() {
        let (mut b, log) = timer7_bus();
        w32(&mut b, DATA_IMSK, 0x80);
        w32(&mut b, RUN_SET, 0x80);
        run_events(&mut b, 1_000_000);
        assert_eq!(model_lines(&log), ["timer7 tick"]);
        assert_eq!(r32(&mut b, DATA_ILAT), 0);
        w32(&mut b, DATA_IMSK, 0);
        run_events(&mut b, 2_000_000);
        assert_eq!(r32(&mut b, DATA_ILAT), 0x80);
        w32(&mut b, DATA_IMSK, 0x80);
        run_events(&mut b, 3_000_000);
        assert_eq!(r32(&mut b, DATA_ILAT), 0x80, "held while masked");
        let _ = model_lines(&log);
    }

    /// Timer 6 as the OS's one-shots set it up: single-pulse PWMOUT, IRQMODE width-plus-delay,
    /// `WID` 1, `DLY` = `us · 100` (SCLK0 100 MHz, so 10 ns a cycle at the default clock).
    fn timer6_single_pulse(irqmode: u32, dly_cycles: u32) -> (bus::SystemBus, Log, DeviceId) {
        let (mut b, log) = bus();
        let sec = add(&mut b, Sec::new());
        let tmr = add(&mut b, Timer::with_default_clock(sec));
        w32(&mut b, sec::CCTL0, 1);
        w32(&mut b, sec::GCTL, 1);
        w32(&mut b, sec::SCTL0 + 8 * (TIMER0_SID + 6), SCTL_SEN_IEN);
        w32(&mut b, DATA_IMSK, 0);
        w32(&mut b, cfg(6), irqmode << 4 | TMODE_SINGLE_PULSE);
        w32(&mut b, wid(6), 1);
        w32(&mut b, dly(6), dly_cycles);
        w32(&mut b, per(6), 0);
        let _ = model_lines(&log);
        (b, log, tmr)
    }

    /// HRM p. 21-6/21-7 and Table 21-36: a single pulse ends `DLY + WID` cycles after the start
    /// (`PER` unused), interrupts there with IRQMODE 2, and its `RUN` bit clears itself; a new
    /// 1 written to `RUN_SET` makes another pulse.
    #[test]
    fn a_single_pulse_fires_once_and_stops() {
        let (mut b, log, _) = timer6_single_pulse(2, 100);
        w32(&mut b, RUN_SET, 0x40);
        assert_eq!(r32(&mut b, RUN), 0x40, "running during the pulse");
        assert_eq!(
            b.timeline().peek_due(),
            Some(1010),
            "DLY 100 + WID 1 cycles of 10 ns"
        );
        run_events(&mut b, 1009);
        assert_eq!(model_lines(&log), Vec::<String>::new());
        run_events(&mut b, 1010);
        assert_eq!(model_lines(&log), ["timer6 pulse end", "sec raise 11"]);
        assert_eq!(r32(&mut b, RUN), 0, "the timer stopped itself");
        assert_eq!(r32(&mut b, DATA_ILAT), 0x40);
        assert!(b.timeline().is_empty(), "no second pulse is scheduled");
        run_events(&mut b, 10_000_000);
        assert_eq!(model_lines(&log), Vec::<String>::new());
        // acknowledge, then start again: one more pulse, timed from the new start
        w32(&mut b, DATA_ILAT, 0x40);
        w32(&mut b, sec::END, TIMER0_SID + 6);
        assert_eq!(r32(&mut b, DATA_ILAT), 0);
        w32(&mut b, dly(6), 200);
        w32(&mut b, RUN_SET, 0x40);
        assert_eq!(r32(&mut b, RUN), 0x40);
        assert_eq!(b.timeline().peek_due(), Some(10_000_000 + 2010));
        run_events(&mut b, 20_000_000);
        assert_eq!(model_lines(&log), ["timer6 pulse end", "sec raise 11"]);
        assert_eq!(r32(&mut b, RUN), 0);
        assert_eq!(r32(&mut b, DATA_ILAT), 0x40);
    }

    /// Table 21-36, IRQMODE 1: the request comes when the count reaches `DLY`; the timer still
    /// runs to the pulse's end, then stops without a second request.
    #[test]
    fn a_delay_expired_single_pulse_requests_at_the_delay() {
        let (mut b, log, _) = timer6_single_pulse(1, 100);
        w32(&mut b, wid(6), 50);
        w32(&mut b, RUN_SET, 0x40);
        run_events(&mut b, 1000);
        assert_eq!(model_lines(&log), ["timer6 delay", "sec raise 11"]);
        assert_eq!(r32(&mut b, RUN), 0x40, "the pulse is still being driven");
        assert_eq!(r32(&mut b, DATA_ILAT), 0x40);
        run_events(&mut b, 1500);
        assert_eq!(model_lines(&log), ["timer6 pulse end"]);
        assert_eq!(r32(&mut b, RUN), 0);
        assert!(b.timeline().is_empty());
    }

    /// Table 21-36: IRQMODE 3 (period expired) does not apply to single pulse, so no request;
    /// a masked request neither latches nor raises. The timer stops either way.
    #[test]
    fn a_single_pulse_without_a_valid_request_still_stops() {
        let (mut b, log, _) = timer6_single_pulse(3, 100);
        w32(&mut b, RUN_SET, 0x40);
        run_events(&mut b, 2000);
        assert_eq!(model_lines(&log), ["timer6 pulse end"]);
        assert_eq!(r32(&mut b, RUN), 0);
        assert_eq!(r32(&mut b, DATA_ILAT), 0);
        w32(&mut b, cfg(6), 2 << 4 | TMODE_SINGLE_PULSE);
        w32(&mut b, DATA_IMSK, 0x40);
        w32(&mut b, RUN_SET, 0x40);
        run_events(&mut b, 4000);
        assert_eq!(model_lines(&log), ["timer6 pulse end"]);
        assert_eq!(r32(&mut b, RUN), 0);
        assert_eq!(r32(&mut b, DATA_ILAT), 0);
    }

    /// A single pulse stopped before its end is silent; a start after that is a fresh pulse.
    #[test]
    fn a_single_pulse_stopped_early_is_silent() {
        let (mut b, log, _) = timer6_single_pulse(2, 100);
        w32(&mut b, RUN_SET, 0x40);
        run_events(&mut b, 500);
        w32(&mut b, RUN_CLR, 0x40);
        run_events(&mut b, 5000);
        assert_eq!(model_lines(&log), Vec::<String>::new());
        assert_eq!(r32(&mut b, RUN), 0);
        w32(&mut b, RUN_SET, 0x40);
        run_events(&mut b, 6010);
        assert_eq!(model_lines(&log), ["timer6 pulse end", "sec raise 11"]);
    }

    /// The snapshot keeps a pulse in flight (its mode, IRQMODE and end) and a finished pulse
    /// finished; a `TMR2` snapshot restores as periodic.
    #[test]
    fn a_single_pulse_survives_a_snapshot() {
        let (mut b, log, tmr) = timer6_single_pulse(2, 100);
        w32(&mut b, RUN_SET, 0x40);
        let mut s = Vec::new();
        b.device(tmr).snapshot(&mut s).unwrap();
        let mut t2 = Timer::with_default_clock(DeviceId(0));
        t2.restore(&mut s.as_slice()).unwrap();
        assert_eq!(
            (t2.run, t2.single, t2.irqmode[6], t2.due[6]),
            (0x40, 0x40, 2, 1010)
        );
        run_events(&mut b, 2000);
        assert_eq!(model_lines(&log), ["timer6 pulse end", "sec raise 11"]);
        let mut s = Vec::new();
        b.device(tmr).snapshot(&mut s).unwrap();
        let mut t3 = Timer::with_default_clock(DeviceId(0));
        t3.restore(&mut s.as_slice()).unwrap();
        assert_eq!(
            (t3.run, t3.single, t3.ilat),
            (0, 0, 0x40),
            "finished stays finished"
        );
        // TMR2: run, ilat, clock, dues; no single-pulse state
        let mut old = Vec::new();
        old.extend_from_slice(b"TMR2");
        old.put_u32(0x40).unwrap();
        old.put_u32(0).unwrap();
        old.put_u64(DEFAULT_CCLK_HZ).unwrap();
        for _ in 0..TIMERS {
            old.put_u64(7).unwrap();
        }
        let mut t4 = Timer::with_default_clock(DeviceId(0));
        t4.single = 0xff;
        t4.restore(&mut old.as_slice()).unwrap();
        assert_eq!((t4.run, t4.single, t4.due[6]), (0x40, 0, 7));
    }

    /// Continuous PWMOUT (`TMODE` 12) with IRQMODE period-expired, and an idle `TMODE`, keep
    /// the periodic train: a tick every period, without drift, until stopped.
    /// What the registers keep of a write, as a unit's mask pass showed: the mask registers
    /// bits 7:0, `TMR_CFG` bits 16:0, `TMR_CNT` nothing (it reads 1); `PER`, `WID`, `DLY` still
    /// read back what was written (the reference replay reads `PER` back, module doc).
    #[test]
    fn the_registers_keep_what_a_unit_keeps() {
        use cpu_api::Bus;
        let (mut b, _log) = bus();
        add(&mut b, Timer::with_default_clock(DeviceId(0)));
        for r in [DATA_IMSK, STAT_IMSK, TRG_MSK] {
            w32(&mut b, r, 0xffff_ffff);
            assert_eq!(r32(&mut b, r), 0xff, "{r:08x}");
            b.write(r + 1, Width::B1, 0xff).unwrap();
            assert_eq!(r32(&mut b, r), 0xff, "{r:08x}");
        }
        w32(&mut b, TIMER_BASE + 0x28, 0xffff_ffff);
        assert_eq!(
            r32(&mut b, TIMER_BASE + 0x28),
            0xffff_ffff,
            "TRG_IE, not measured"
        );
        for t in 0..TIMERS {
            w32(&mut b, cfg(t), 0xffff_ffff);
            assert_eq!(r32(&mut b, cfg(t)), 0x1_ffff);
            w32(&mut b, cfg(t), 0);
            assert_eq!(r32(&mut b, cfg(t) + CNT_OFFSET), 1);
            w32(&mut b, cfg(t) + CNT_OFFSET, 0xffff_ffff);
            assert_eq!(r32(&mut b, cfg(t) + CNT_OFFSET), 1);
            assert_eq!(b.read(cfg(t) + CNT_OFFSET, Width::B1).unwrap(), 1);
            for r in [per(t), wid(t), dly(t)] {
                w32(&mut b, r, 0xffff_ffff);
                assert_eq!(r32(&mut b, r), 0xffff_ffff);
            }
        }
    }

    #[test]
    fn continuous_modes_still_repeat() {
        for c in [3 << 4 | TMODE_CONTINUOUS, 0x2c, 0] {
            let (mut b, log) = timer7_bus();
            w32(&mut b, DATA_IMSK, 0);
            w32(&mut b, cfg(7), c);
            w32(&mut b, RUN_SET, 0x80);
            for k in 1..=3u64 {
                run_events(&mut b, k * 1_000_000);
                assert_eq!(
                    model_lines(&log),
                    ["timer7 tick", "sec raise 12"],
                    "cfg {c:#x}"
                );
                assert_eq!(r32(&mut b, RUN), 0x80, "cfg {c:#x}");
                w32(&mut b, sec::END, TIMER0_SID + 7);
                assert_eq!(b.timeline().peek_due(), Some((k + 1) * 1_000_000));
            }
            w32(&mut b, RUN_CLR, 0x80);
            run_events(&mut b, 10_000_000);
            assert_eq!(model_lines(&log), Vec::<String>::new());
        }
    }
}
