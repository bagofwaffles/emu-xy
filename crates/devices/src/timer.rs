//! The general-purpose timer block (TIMER0, timers 0–7): periodic and single-pulse data events
//! into the SEC.
//!
//! HRM Rev 1.0 chapter 21, "General-Purpose Timer (TIMER)". Addresses from Table A-71 (p. 2200):
//! `TIMER0_RUN` `0x20043004`, `TIMER0_RUN_SET` `0x20043008`, `TIMER0_RUN_CLR` `0x2004300c`,
//! `TIMER0_STOP_CFG` `0x20043010`, `TIMER0_STOP_CFG_SET` `0x20043014`, `TIMER0_STOP_CFG_CLR`
//! `0x20043018`, `TIMER0_DATA_IMSK` `0x2004301c`, `TIMER0_STAT_IMSK` `0x20043020`,
//! `TIMER0_TRG_MSK` `0x20043024`, `TIMER0_TRG_IE` `0x20043028`, `TIMER0_DATA_ILAT`
//! `0x2004302c`, `TIMER0_STAT_ILAT` `0x20043030`, `TIMER0_ERR_TYPE` `0x20043034`,
//! `TIMER0_BCAST_PER`/`_WID`/`_DLY` `0x20043038`/`3c`/`40`; timer `n`'s `TMR_CFG`, `TMR_CNT`,
//! `TMR_PER`, `TMR_WID`, `TMR_DLY` at `0x20043060 + 0x20 n`. Timer `n`'s data interrupt is SEC
//! source `TIMER0_TMR n` = `0xb + n`, the block's status interrupt `TIMER0_STAT` = 19 (Table
//! 8-2, p. 265). The eight timers are identical (one register set each); a unit's timer 7 was
//! measured (`docs/devices/measured.md`, the hardware sweep's timer cases).
//!
//! Two rule sets, [`TimerRules`]: where the reference boot emulator, whose logs the replay test
//! compares, and the hardware differ, `HardwareTrue` (the default) follows the unit and
//! `ReferenceCompatible` keeps the reference's behaviour (the replay sets it). What each covers
//! is in `docs/devices/timer.md`.
//!
//! Behaviour under both rule sets:
//!
//! - `RUN` bits 7:0 are R/W, write 1 starts and 0 stops (Table 21-28, p. 960); `RUN_SET` and
//!   `RUN_CLR` are its R0/W1S and R0/W1C aliases (Tables 21-30, 21-29, p. 961-963), and
//!   `STOP_CFG_SET`/`STOP_CFG_CLR` likewise for `STOP_CFG` (Tables 21-35, 21-34, p. 966-967). A
//!   second start of a running timer does nothing (`// observed:` case T11).
//! - `DATA_ILAT` bits 7:0 are R/W1C and latch only requests `DATA_IMSK` unmasks; a set bit holds
//!   while masked (Table 21-25, p. 956; case T5). An unmasked request latches bit `n` and raises
//!   source `0xb + n`; a masked one does neither.
//! - `PER`, `WID` and `DLY` ("Period, Width and Delay Register Interaction", p. 21-5, Table
//!   21-6): a read returns the active value. A write in a mode where the register is not used
//!   or read-only (IDLE, `TMODE` 0-7, for all three; `PER` in single pulse; Table 21-6 and the
//!   text below it) is lost (`// observed:` cases T3a, T3d and the mask pass: 0 after a write
//!   while idle, and still 0 once the mode is PWMOUT). Written while the timer is stopped, the
//!   value is active at once (`// observed:` case T3b reads it back before the start). Written
//!   while it runs, it waits in a buffer for the end of the period, or for the next start in
//!   single pulse (`// observed:` case T3c, the new `PER` read 4000 SCLK0 cycles after the start
//!   with a period of 4000). A mode change clears none of them (p. 21-6; case T3d).
//! - `BCAST_PER`, `_WID`, `_DLY` (Tables 21-23, 21-24, 21-22, p. 21-26/27; "Using the Timer
//!   Broadcast Feature", p. 21-20): a write goes to the register of each timer whose `CFG`
//!   enables it (`BPEREN` bit 14, `BWIDEN` 13, `BDLYEN` 12, Table 21-36), as a write to that
//!   register would, buffer included; a read returns 0 (`// observed:` case T10: `PER` took the
//!   broadcast at the period's end, about 10000 counts after the start).
//! - `TMR_CFG` keeps bits 16:0 (Table 21-36; the mask pass) and cannot be changed while the timer
//!   runs, until `RUN` reads 0 (p. 21-8): such a write is ignored (`// observed:` case T9).
//! - `TMR_CNT` (Table 21-37, p. 21-46) is read-only and counts SCLK0 (`// observed:` case T1,
//!   0.25 counts a core cycle). It is computed from the time of the read, never stepped. In
//!   continuous PWMOUT (and in every mode the model runs as a periodic train) it runs 1 to the
//!   period and starts again at 1 (Fig. 21-1, p. 21-8; case T2); in single pulse it runs from 0
//!   and stops at `DLY + WID` (`// observed:` case T7 read `0x2711` after a pulse of 10000 + 1).
//!   A stopped timer holds the count it stopped at (p. 21-46; cases T1, T2), 1 after reset (the
//!   read pass); a start counts from the start again (case T2).
//! - Programming errors ("Timer Illegal States", p. 21-20/21-21, Tables 21-9, 21-10, 21-12):
//!   continuous PWMOUT started with `PER` <= 1 is a `PER` error (`ERR_TYPE` code 2), and
//!   (hardware-true) again at each rollover while it runs; at each period's end, otherwise,
//!   `WID + DLY` > `PER` a `WID`/`DLY` error (code 3); a single pulse started with
//!   `WID` 0 a `WID`/`DLY` error (code 3); and `WID + DLY` past 32 bits code 3 at the start of
//!   either. `// observed:` case T8: `0xc000` and `STAT_ILAT` bit 7 for the pulse with `WID` 0,
//!   `0x8000` for `PER` 1, `0xc000` for `WID + DLY` > `PER`, and the timer ran on. An error loads
//!   the timer's two bits of `ERR_TYPE` (Table 21-27, p. 21-31: read-only, cleared when the timer
//!   starts) and, when `STAT_IMSK` unmasks it, latches `STAT_ILAT` and raises `TIMER0_STAT`. A
//!   masked error leaves no latch behind (`// observed:` case T8m: an error at the start, the
//!   timer then stopped or between rollovers, read 0 in `STAT_ILAT` once unmasked, as a masked
//!   data request in `DATA_ILAT`, case T5); with `PER` 1 the rollover's error, every count, set
//!   it as soon as the mask was off.
//!   Counter overflow (code 1) and the errors of the other modes are not modelled.
//!
//! Where the rule sets differ:
//!
//! - **Request timing.** Reference-compatible: every `TMODE` but single pulse runs as a train
//!   that requests once a period, the first a period after the start, whatever `IRQMODE` says,
//!   with the period floored at 1000 SCLK0 cycles (the reference boot emulator's guard against a
//!   zero period, its source lines 171–174, 238–247, 320–328). Hardware-true, continuous PWMOUT
//!   requests as `IRQMODE` says (Table 21-36, p. 21-44): 1 at `DLY` counts into each period, 2
//!   at `DLY + WID`, 3 at the period's end, 0 never (`// observed:` case T4: 4000, 10000 and
//!   20000 counts for `DLY` 4000, `WID` 6000, `PER` 20000, then every period); a request whose
//!   count is past the period does not come. There is no floor (`PER` 0 is taken as 2^32,
//!   where the counter would come back to 0). An IDLE timer (`TMODE` 0-7) does nothing.
//! - **Stopping.** Reference-compatible: a stop is immediate. Hardware-true, with the timer's
//!   `STOP_CFG` bit 0 a PWMOUT timer finishes its period or pulse (its requests in it included)
//!   and only then clears its `RUN` bit; a start in between cancels the stop, and the timer runs
//!   on as if nothing happened (p. 21-7/21-8; `// observed:` case T6: `RUN` cleared 20000 counts
//!   after the start of a period of 20000, and a restart in the period kept the request at the
//!   period's end). With the bit 1 the stop is immediate, also of a pending one.
//! - **`STAT_ILAT`.** Reference-compatible: storage (the reference's spliced run writes `0x80`
//!   and reads `0x80` back, `mmr.log` lines 202 and 7306701); an error sets its bit in the
//!   stored value. Hardware-true: the R/W1C latch of Table 21-31 (p. 21-36).
//!
//! Single pulse (`TMODE` 13, "Single-Pulse PWMOUT Mode", p. 21-6/21-7), both rule sets: `DLY`
//! places the pulse's assertion and `WID` its length, `PER` is unused. At the end of the pulse,
//! `DLY + WID` SCLK0 cycles after the start, the timer stops itself and its `RUN` bit clears; a
//! new 1 written to `RUN` (or `RUN_SET`) makes another pulse. The data request follows `IRQMODE`
//! (p. 21-44): 1 at `DLY`, 2 at the pulse's end, 0 or 3 none (`// observed:` case T7). No
//! 1000-cycle floor, only one of one SCLK0 cycle per event.
//!
//! The exact count at which an event fires (p. 21-45: the counter restarts at 0 or 1) is not
//! pinned down by the cases, whose reads cost about 20 to 40 counts; the model uses `DLY`,
//! `DLY + WID` and `PER` counts from the period's start. A tick of a timer that was stopped is
//! silent; a start begins a new train whose events are due from the new start (a tick left from
//! an earlier train is silent too). `// observed:` `DATA_IMSK`, `STAT_IMSK`, `TRG_MSK` and
//! `TRG_IE` read 0 before the firmware's first write (hold run `mmr.log` lines 204-220); the
//! HRM's reset value is `0xFFFF` (p. 957, 964). The model keeps the observed 0. Not modelled:
//! WIDCAP, WATCHDOG, EXTCLK and PININT (run as the periodic train, reference-compatible; as
//! before under both rule sets), the triggers (`TRG_*` stored), the pin, the alternate clocks.

use crate::sec::Request;
use crate::util::{cycles_ns, DEFAULT_CCLK_HZ};
use bus::{Device, DeviceCtx, DeviceId, MmrRead, MmrWrite, Range};
use cpu_api::snap::{SnapRead, SnapWrite};
use cpu_api::Width;
use std::io::{Read, Write};

/// The block's base.
pub const TIMER_BASE: u32 = 0x2004_3000;
/// The register set's span; a unit reads it again every [`ALIAS_STEP`] up to [`ALIAS_SPAN`]
/// (`docs/devices/timer.md`, "Repeats").
pub const REGS_SPAN: u32 = 0x200;
/// The repeat's step.
pub const ALIAS_STEP: u32 = 0x400;
/// The span the repeats fill.
pub const ALIAS_SPAN: u32 = 0x1000;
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
/// The bits `DATA_IMSK`, `STAT_IMSK`, `TRG_MSK` and `STOP_CFG` keep (one per timer).
pub const TIMER_BITS: u32 = 0xff;
/// The bits `TMR_CFG` keeps (Table 21-36: bits 16:0).
pub const CFG_BITS: u32 = 0x1_ffff;
/// `TMR_CNT` relative to `TMR_CFG`.
pub const CNT_OFFSET: u32 = 4;
/// What `TMR_CNT` reads after reset (Table 21-37).
pub const CNT_VALUE: u32 = 1;
/// `TIMER0_DATA_ILAT`.
pub const DATA_ILAT: u32 = TIMER_BASE + 0x2c;
/// `TIMER0_STAT_ILAT`.
pub const STAT_ILAT: u32 = TIMER_BASE + 0x30;
/// `TIMER0_ERR_TYPE`.
pub const ERR_TYPE: u32 = TIMER_BASE + 0x34;
/// `TIMER0_BCAST_PER`.
pub const BCAST_PER: u32 = TIMER_BASE + 0x38;
/// `TIMER0_BCAST_WID`.
pub const BCAST_WID: u32 = TIMER_BASE + 0x3c;
/// `TIMER0_BCAST_DLY`.
pub const BCAST_DLY: u32 = TIMER_BASE + 0x40;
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
/// `TMR_CFG.IRQMODE`: the period-expired request.
pub const IRQMODE_PERIOD: u8 = 3;
/// `TMR_CFG.BPEREN`, `BWIDEN`, `BDLYEN` (bits 14, 13, 12; Table 21-36): a broadcast reaches the
/// timer's `PER`, `WID`, `DLY`.
pub const CFG_BCAST_EN: [u32; 3] = [1 << 14, 1 << 13, 1 << 12];
/// The SEC source of timer 0's data interrupt.
pub const TIMER0_SID: u32 = 0xb;
/// The SEC source of the block's status interrupt, `TIMER0_STAT` (Table 8-2).
pub const STAT_SID: u32 = 19;
/// Timers in the block.
pub const TIMERS: u32 = 8;
/// The period floor the reference applies, in SCLK0 cycles.
pub const MIN_PER: u64 = 1000;
/// Core cycles per SCLK0 cycle.
pub const CCLK_PER_SCLK0: u64 = 4;
/// `ERR_TYPE` code 2: a `PER` programming error (Table 21-27).
pub const ERR_PER: u32 = 2;
/// `ERR_TYPE` code 3: a `WID` or `DLY` programming error (Table 21-27).
pub const ERR_WID_DLY: u32 = 3;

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

/// Timer `n`'s `TMR_CNT`.
pub const fn cnt(n: u32) -> u32 {
    TMR0_CFG + 0x20 * n + CNT_OFFSET
}

/// Which rules the timers follow where the reference boot emulator and the hardware differ
/// (module doc; the board's `[strict] gp_timer_hardware`, `docs/board.md`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TimerRules {
    /// The reference boot emulator's: one request a period whatever `IRQMODE` says, the
    /// 1000-cycle floor, immediate stops, `STAT_ILAT` stored.
    ReferenceCompatible,
    /// The unit's and the manual's: requests per `IRQMODE`, no floor, graceful stops, an idle
    /// timer idle, `STAT_ILAT` a W1C latch. The default.
    #[default]
    HardwareTrue,
}

/// `PER`, `WID`, `DLY` as an index into a timer's three (the offset's order).
const REG_OFFSETS: [u32; 3] = [PER_OFFSET, WID_OFFSET, DLY_OFFSET];

/// The block.
pub struct Timer {
    run: u32,
    ilat: u32,
    sec: DeviceId,
    cclk_hz: u64,
    /// Per timer, the due time of its train's next period end (`ANY_DUE`: any tick, a snapshot's
    /// before the dues were kept); for a single pulse, the due time of the pulse's end.
    due: [u64; TIMERS as usize],
    /// Bit `n`: timer `n`'s current run is a single pulse (its `TMODE` at the start was 13).
    single: u32,
    /// Per timer, the `IRQMODE` its single pulse started with.
    irqmode: [u8; TIMERS as usize],
    /// The rule set: configuration, not state.
    rules: TimerRules,
    /// Per timer, the count a stopped timer holds.
    held: [u32; TIMERS as usize],
    /// Per timer, the buffered `PER`, `WID`, `DLY` (index as [`REG_OFFSETS`]); 0 unless its
    /// bit of `pend` is set, so that a value no longer waiting is not state (a snapshot without
    /// the buffers, `TMR3`, then restores the timer exactly).
    buf: [[u32; 3]; TIMERS as usize],
    /// Bit `3 n + r`: timer `n`'s buffered register `r` waits to become active.
    pend: u32,
    /// Bit `n`: a graceful stop of timer `n` is pending (its `RUN` bit still reads 1).
    stopping: u32,
    /// `ERR_TYPE`.
    err_type: u32,
    /// `STAT_ILAT` under the hardware-true rules.
    stat_ilat: u32,
}

/// A timer whose ticks are all its train's.
const ANY_DUE: u64 = u64::MAX;

/// A running timer with no train (hardware-true, IDLE): no tick is its.
const NO_TRAIN: u64 = u64::MAX - 1;

/// Token bit marking a request inside a period or a single pulse (the token's due time is still
/// the period's or the pulse's end, which names the run).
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
            rules: TimerRules::HardwareTrue,
            held: [CNT_VALUE; TIMERS as usize],
            buf: [[0; 3]; TIMERS as usize],
            pend: 0,
            stopping: 0,
            err_type: 0,
            stat_ilat: 0,
        }
    }

    /// With the default core clock.
    pub fn with_default_clock(sec: DeviceId) -> Timer {
        Timer::new(sec, DEFAULT_CCLK_HZ)
    }

    /// Choose the rule set (module doc); configuration, set before the run.
    pub fn set_rules(&mut self, rules: TimerRules) {
        self.rules = rules;
    }

    fn hw(&self) -> bool {
        self.rules == TimerRules::HardwareTrue
    }

    /// The period of timer `t` in SCLK0 cycles as the rule set takes `PER`: floored at
    /// [`MIN_PER`] (reference), or `PER` with 0 as 2^32 (hardware).
    fn period_sclk(&self, ctx: &DeviceCtx<'_>, t: u32) -> u64 {
        let p = u64::from(ctx.backing_u32(per(t)));
        if self.hw() {
            if p == 0 {
                1 << 32
            } else {
                p
            }
        } else {
            p.max(MIN_PER)
        }
    }

    fn period_ns(&self, ctx: &DeviceCtx<'_>, t: u32) -> u64 {
        self.counts_ns(self.period_sclk(ctx, t))
    }

    /// `n` SCLK0 cycles in nanoseconds.
    fn counts_ns(&self, n: u64) -> u64 {
        cycles_ns(n * CCLK_PER_SCLK0, self.cclk_hz)
    }

    /// `n` SCLK0 cycles (at least one) in nanoseconds.
    fn sclk0_ns(&self, n: u64) -> u64 {
        self.counts_ns(n.max(1))
    }

    /// Whole SCLK0 cycles in `ns`.
    fn ns_counts(&self, ns: u64) -> u64 {
        bus::clock::ns_to_cycles_floor(ns, self.cclk_hz) / CCLK_PER_SCLK0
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

    /// The width and delay of timer `t` (active).
    fn wid_dly(ctx: &DeviceCtx<'_>, t: u32) -> (u64, u64) {
        (
            u64::from(ctx.backing_u32(wid(t))),
            u64::from(ctx.backing_u32(dly(t))),
        )
    }

    /// `RUN` becomes `want`: a timer going from stopped to running starts; one going from running
    /// to stopped stops, at once or (hardware-true, `STOP_CFG` bit 0, PWMOUT) at the end of its
    /// period or pulse; a start of a timer whose stop is pending cancels the stop.
    fn set_run(&mut self, ctx: &mut DeviceCtx<'_>, want: u32) {
        for t in 0..TIMERS {
            let b = 1 << t;
            match (self.run & b != 0, want & b != 0) {
                (false, true) => {
                    self.run |= b;
                    self.start(ctx, t);
                }
                (true, true) => self.stopping &= !b,
                (true, false) => {
                    if self.graceful(ctx, t) {
                        self.stopping |= b;
                    } else {
                        self.stop_now(ctx, t);
                    }
                }
                (false, false) => {}
            }
        }
    }

    /// Whether a stop of timer `t` waits for the end of its period or pulse (p. 21-7).
    fn graceful(&self, ctx: &DeviceCtx<'_>, t: u32) -> bool {
        let mode = ctx.backing_u32(cfg(t)) & 0xf;
        self.hw()
            && ctx.backing_u32(STOP_CFG) & (1 << t) == 0
            && (mode == TMODE_CONTINUOUS || mode == TMODE_SINGLE_PULSE)
    }

    /// Stop timer `t` now: it holds its count, and its pending events are silent.
    fn stop_now(&mut self, ctx: &DeviceCtx<'_>, t: u32) {
        let now = ctx.now_ns();
        self.held[t as usize] = self.count(ctx, t, now);
        self.run &= !(1 << t);
        self.stopping &= !(1 << t);
    }

    /// The count of running timer `t` at `now` (module doc).
    fn count(&self, ctx: &DeviceCtx<'_>, t: u32, now: u64) -> u32 {
        let due = self.due[t as usize];
        if self.run & (1 << t) == 0 || due == ANY_DUE || due == NO_TRAIN {
            return self.held[t as usize];
        }
        if self.single & (1 << t) != 0 {
            let (w, d) = Timer::wid_dly(ctx, t);
            let start = due.saturating_sub(self.sclk0_ns(d + w));
            return self.ns_counts(now.saturating_sub(start)).min(d + w) as u32;
        }
        let p = self.period_sclk(ctx, t);
        let start = due.saturating_sub(self.counts_ns(p));
        ((self.ns_counts(now.saturating_sub(start)) % p) + 1) as u32
    }

    /// Hardware-true: timer `t`'s mode is IDLE (`TMODE` 0-7), so it does nothing.
    fn idle(&self, ctx: &DeviceCtx<'_>, t: u32) -> bool {
        self.hw() && ctx.backing_u32(cfg(t)) & 0xf < 8
    }

    /// Copy timer `t`'s waiting buffers to its active registers.
    fn take_buffers(&mut self, ctx: &mut DeviceCtx<'_>, t: u32) {
        for (r, off) in REG_OFFSETS.iter().enumerate() {
            let b = 1 << (3 * t + r as u32);
            if self.pend & b != 0 {
                ctx.set_backing_u32(cfg(t) + off, self.buf[t as usize][r]);
                self.drop_buffer(t, r);
            }
        }
    }

    fn start(&mut self, ctx: &mut DeviceCtx<'_>, t: u32) {
        // p. 21-5: at the start the buffers are copied through; ERR_TYPE's bits clear (Table
        // 21-27)
        self.take_buffers(ctx, t);
        self.err_type &= !(3 << (2 * t));
        let c = ctx.backing_u32(cfg(t));
        if c & 0xf == TMODE_SINGLE_PULSE {
            self.start_single(ctx, t, c);
            return;
        }
        self.single &= !(1 << t);
        if self.idle(ctx, t) {
            self.due[t as usize] = NO_TRAIN;
            return;
        }
        if c & 0xf == TMODE_CONTINUOUS {
            let (w, d) = Timer::wid_dly(ctx, t);
            if ctx.backing_u32(per(t)) <= 1 {
                self.error(ctx, t, ERR_PER);
            } else if w + d > u64::from(u32::MAX) {
                self.error(ctx, t, ERR_WID_DLY);
            }
        }
        let now = ctx.now_ns();
        let due = now.saturating_add(self.period_ns(ctx, t));
        self.due[t as usize] = due;
        ctx.schedule_at(due, Timer::tick_token(t, due));
        self.schedule_request(ctx, t, now, due);
    }

    /// Hardware-true, continuous PWMOUT: the request `IRQMODE` 1 or 2 makes inside the period
    /// from `from` to `end` (Table 21-36), if its count falls before the period's end.
    fn schedule_request(&mut self, ctx: &mut DeviceCtx<'_>, t: u32, from: u64, end: u64) {
        let c = ctx.backing_u32(cfg(t));
        if !self.hw() || c & 0xf != TMODE_CONTINUOUS {
            return;
        }
        let (w, d) = Timer::wid_dly(ctx, t);
        let at = match ((c >> 4) & 3) as u8 {
            IRQMODE_DELAY => d,
            IRQMODE_WIDTH_PLUS_DELAY => d + w,
            _ => return,
        };
        if at >= self.period_sclk(ctx, t) {
            return;
        }
        let when = from.saturating_add(self.counts_ns(at));
        ctx.schedule_at(when, Timer::tick_token(t, end) | DELAY_EVENT);
    }

    /// HRM p. 21-6: the pulse asserts at `DLY` and lasts `WID`; the timer then stops itself.
    fn start_single(&mut self, ctx: &mut DeviceCtx<'_>, t: u32, c: u32) {
        let (w, d) = Timer::wid_dly(ctx, t);
        if w == 0 || w + d > u64::from(u32::MAX) {
            // Table 21-12: the start goes on
            self.error(ctx, t, ERR_WID_DLY);
        }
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

    /// A programming error of timer `t` (module doc): its `ERR_TYPE` bits, and with
    /// `STAT_IMSK` unmasking it the `STAT_ILAT` latch and the status interrupt.
    fn error(&mut self, ctx: &mut DeviceCtx<'_>, t: u32, code: u32) {
        self.err_type = (self.err_type & !(3 << (2 * t))) | (code << (2 * t));
        ctx.log_fmt(format_args!("timer{t} error {code}"));
        if ctx.backing_u32(STAT_IMSK) & (1 << t) != 0 {
            return;
        }
        if self.hw() {
            self.stat_ilat |= 1 << t;
        } else {
            let v = ctx.backing_u32(STAT_ILAT) | (1 << t);
            ctx.set_backing_u32(STAT_ILAT, v);
        }
        ctx.notify(self.sec, Request::Raise(STAT_SID).encode());
    }

    /// The offset of `addr`'s word in its timer's `TMR_CFG`..`TMR_DLY` group, if it is in one.
    fn tmr_reg(addr: u32) -> Option<u32> {
        let off = addr.checked_sub(TMR0_CFG)?;
        (off < 0x20 * TIMERS && off & 0x1f <= DLY_OFFSET + 3).then_some(off & 0x1c)
    }

    /// Whether register `r` (index as [`REG_OFFSETS`]) of a timer in `TMODE` `mode` takes a
    /// write (Table 21-6 and p. 21-6: not in IDLE; in WATCHDOG not `WID`, which it captures; in
    /// WIDCAP none, `PER` and `WID` being captured and `DLY` unused; in single pulse not `PER`;
    /// in EXTCLK only `PER`; in PININT none).
    fn writable(mode: u32, r: usize) -> bool {
        match mode {
            8 | 9 => r != 1,
            12 => true,
            13 => r != 0,
            14 => r == 0,
            _ => false,
        }
    }

    /// A write of `v` to timer `t`'s register `r` (module doc): lost, buffered, or (the timer
    /// stopped) to be stored at once as the active value, which the caller does and is told by
    /// `true`.
    fn write_reg(&mut self, ctx: &DeviceCtx<'_>, t: u32, r: usize, v: u32) -> bool {
        if !Timer::writable(ctx.backing_u32(cfg(t)) & 0xf, r) {
            return false;
        }
        if self.run & (1 << t) == 0 {
            self.drop_buffer(t, r);
            return true;
        }
        // a value equal to the active one changes nothing at the period's end
        if v == ctx.backing_u32(cfg(t) + REG_OFFSETS[r]) {
            self.drop_buffer(t, r);
        } else {
            self.buf[t as usize][r] = v;
            self.pend |= 1 << (3 * t + r as u32);
        }
        false
    }

    /// Timer `t`'s buffer `r` holds nothing waiting: its pending bit clear and its value 0.
    fn drop_buffer(&mut self, t: u32, r: usize) {
        self.pend &= !(1 << (3 * t + r as u32));
        self.buf[t as usize][r] = 0;
    }

    /// An unmasked data request latches `DATA_ILAT` bit `t` and raises the timer's source. The
    /// latched bit is the source's input line as the SEC sees it (`crate::sec`, "Source
    /// inputs"): asserted from the latch to the write of 1 that clears it.
    fn request(&mut self, ctx: &mut DeviceCtx<'_>, t: u32) {
        if ctx.backing_u32(DATA_IMSK) & (1 << t) == 0 {
            let rose = self.ilat & (1 << t) == 0;
            self.ilat |= 1 << t;
            ctx.notify(self.sec, Request::Raise(TIMER0_SID + t).encode());
            if rose {
                let input = Request::Input {
                    sid: TIMER0_SID + t,
                    asserted: true,
                };
                ctx.notify(self.sec, input.encode());
            }
        }
    }

    /// The end of a single pulse of timer `t`.
    fn pulse_end(&mut self, ctx: &mut DeviceCtx<'_>, t: u32) {
        // HRM p. 21-7: at the end of the pulse the timer stops and its RUN bit clears
        let (w, d) = Timer::wid_dly(ctx, t);
        self.held[t as usize] = (d + w).min(u64::from(u32::MAX)) as u32;
        self.run &= !(1 << t);
        self.stopping &= !(1 << t);
        self.single &= !(1 << t);
        ctx.log_fmt(format_args!("timer{t} pulse end"));
        if self.irqmode[t as usize] == IRQMODE_WIDTH_PLUS_DELAY {
            self.request(ctx, t);
        }
    }

    /// The end of a period of timer `t`, due at `due`.
    fn period_end(&mut self, ctx: &mut DeviceCtx<'_>, t: u32, due: u64) {
        let c = ctx.backing_u32(cfg(t));
        let continuous = c & 0xf == TMODE_CONTINUOUS;
        // reference-compatible, and the modes not modelled: one request a period, at its end
        let requests = !self.hw() || !continuous || ((c >> 4) & 3) as u8 == IRQMODE_PERIOD;
        if self.stopping & (1 << t) != 0 {
            // p. 21-7: a pending stop takes effect here, after the period's own request
            if requests {
                ctx.log_fmt(format_args!("timer{t} tick"));
                self.request(ctx, t);
            }
            self.held[t as usize] = self.period_sclk(ctx, t).min(u64::from(u32::MAX)) as u32;
            self.run &= !(1 << t);
            self.stopping &= !(1 << t);
            ctx.log_fmt(format_args!("timer{t} stopped"));
            return;
        }
        // p. 21-5: the buffers become active at the period's end
        self.take_buffers(ctx, t);
        if continuous {
            let (w, d) = Timer::wid_dly(ctx, t);
            let p = ctx.backing_u32(per(t));
            if self.hw() && p <= 1 {
                // Table 21-10: the PER error comes again at each rollover (`// observed:` case
                // T8m, `STAT_ILAT` 0x80 once `STAT_IMSK` unmasked the running timer)
                self.error(ctx, t, ERR_PER);
            } else if w + d > u64::from(p) {
                // Table 21-10: found at the rollover
                self.error(ctx, t, ERR_WID_DLY);
            }
        }
        let next = due.saturating_add(self.period_ns(ctx, t));
        self.due[t as usize] = next;
        ctx.schedule_at(next, Timer::tick_token(t, next));
        self.schedule_request(ctx, t, due, next);
        if requests {
            ctx.log_fmt(format_args!("timer{t} tick"));
            self.request(ctx, t);
        }
    }

    /// `value` written at `addr` with `width`, merged into the 32-bit word `old`.
    fn merge(old: u32, addr: u32, width: Width, value: u64) -> u32 {
        if width == Width::B4 || width == Width::B8 {
            return value as u32;
        }
        let shift = 8 * (addr & 3);
        let mask = (width.mask() as u32) << shift;
        (old & !mask) | (((value as u32) << shift) & mask)
    }

    /// Whether anything the `TMR3` snapshot does not hold differs from its value after reset.
    fn beyond_tmr3(&self) -> bool {
        self.held != [CNT_VALUE; TIMERS as usize]
            || self.pend != 0
            || self.stopping != 0
            || self.err_type != 0
            || self.stat_ilat != 0
    }
}

impl Device for Timer {
    fn name(&self) -> &str {
        "timer"
    }

    fn claims(&self) -> Vec<Range> {
        // the registers at +000 to +1ff, repeated for reads at +400, +800 and +c00
        vec![Range::new(TIMER_BASE, ALIAS_SPAN)]
    }

    fn read(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, width: Width) -> MmrRead {
        let off = addr - TIMER_BASE;
        if off & (ALIAS_STEP - 1) >= REGS_SPAN {
            // between the register sets: storage, as before (the measured faults come first)
            return MmrRead::Backing;
        }
        if off >= ALIAS_STEP {
            // a repeat reads the register it repeats (docs/devices/timer.md, "Repeats")
            let reg = TIMER_BASE + (off & (ALIAS_STEP - 1));
            return match self.read(ctx, reg, width) {
                MmrRead::Backing => {
                    let word = ctx.backing_u32(reg & !3);
                    MmrRead::Value((u64::from(word) >> (8 * (addr & 3))) & width.mask())
                }
                v => v,
            };
        }
        let lane = |v: u32| MmrRead::Value((u64::from(v) >> (8 * (addr & 3))) & width.mask());
        match addr & !3 {
            RUN => lane(self.run),
            DATA_ILAT => lane(self.ilat),
            STAT_ILAT if self.hw() => lane(self.stat_ilat),
            ERR_TYPE => lane(self.err_type),
            RUN_SET | RUN_CLR | STOP_CFG_SET | STOP_CFG_CLR | BCAST_PER | BCAST_WID | BCAST_DLY => {
                lane(0)
            }
            _ if Timer::tmr_reg(addr) == Some(CNT_OFFSET) => {
                let t = (addr - TMR0_CFG) / 0x20;
                let now = ctx.now_ns();
                lane(self.count(ctx, t, now))
            }
            _ => MmrRead::Backing,
        }
    }

    fn write(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, width: Width, value: u64) -> MmrWrite {
        if addr - TIMER_BASE >= REGS_SPAN {
            // a repeat or the space between: stored at its own address, as before
            return MmrWrite::Backing;
        }
        let v = value as u32 & 0xff;
        let keep = match (addr & !3, Timer::tmr_reg(addr)) {
            (DATA_IMSK | STAT_IMSK | TRG_MSK | STOP_CFG, _) => Some(TIMER_BITS),
            (_, Some(0)) => {
                // p. 21-8: CFG cannot be changed while the timer runs
                if self.run & (1 << ((addr - TMR0_CFG) / 0x20)) != 0 {
                    return MmrWrite::Handled;
                }
                Some(CFG_BITS)
            }
            (_, Some(CNT_OFFSET)) => return MmrWrite::Handled,
            (_, Some(off)) => {
                let t = (addr - TMR0_CFG) / 0x20;
                let r = REG_OFFSETS.iter().position(|&o| o == off).unwrap_or(0);
                let word = addr & !3;
                let old = if self.pend & (1 << (3 * t + r as u32)) != 0 {
                    self.buf[t as usize][r]
                } else {
                    ctx.backing_u32(word)
                };
                // stored by the bus as written when it is active at once, as before
                if self.write_reg(ctx, t, r, Timer::merge(old, addr, width, value)) {
                    return MmrWrite::Backing;
                }
                return MmrWrite::Handled;
            }
            _ => None,
        };
        if let Some(keep) = keep {
            let lane = u64::from(keep) >> (8 * (addr & 3));
            crate::util::store_backing(ctx, addr, width, value & lane);
            return MmrWrite::Handled;
        }
        match addr & !3 {
            BCAST_PER | BCAST_WID | BCAST_DLY => {
                let r = ((addr & !3) - BCAST_PER) as usize / 4;
                let b = Timer::merge(0, addr, width, value);
                for t in 0..TIMERS {
                    if ctx.backing_u32(cfg(t)) & CFG_BCAST_EN[r] != 0
                        && self.write_reg(ctx, t, r, b)
                    {
                        ctx.set_backing_u32(cfg(t) + REG_OFFSETS[r], b);
                    }
                }
                return MmrWrite::Handled;
            }
            ERR_TYPE => return MmrWrite::Handled,
            STAT_ILAT if self.hw() => {
                self.stat_ilat &= !(v << (8 * (addr & 3)));
                return MmrWrite::Handled;
            }
            _ => {}
        }
        match addr {
            RUN => self.set_run(ctx, v),
            RUN_SET => self.set_run(ctx, self.run | v),
            RUN_CLR => self.set_run(ctx, self.run & !v),
            STOP_CFG_SET => ctx.set_backing_u32(STOP_CFG, ctx.backing_u32(STOP_CFG) | v),
            STOP_CFG_CLR => ctx.set_backing_u32(STOP_CFG, ctx.backing_u32(STOP_CFG) & !v),
            DATA_ILAT => {
                let fell = self.ilat & v & 0xff;
                self.ilat &= !v;
                for t in (0..TIMERS).filter(|t| fell & (1 << t) != 0) {
                    let input = Request::Input {
                        sid: TIMER0_SID + t,
                        asserted: false,
                    };
                    ctx.notify(self.sec, input.encode());
                }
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
            self.pulse_end(ctx, t);
            return;
        }
        if token & DELAY_EVENT != 0 {
            if self.hw() {
                // a request inside the period (IRQMODE 1 or 2)
                ctx.log_fmt(format_args!("timer{t} tick"));
                self.request(ctx, t);
            }
            return;
        }
        self.period_end(ctx, t, due);
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        // `TMR4` adds the held counts, the buffers, the pending stops and the error state; it is
        // written only when one of them differs from its reset value, so a timer without them
        // snapshots as before
        let tmr4 = self.beyond_tmr3();
        w.write_all(if tmr4 { b"TMR4" } else { b"TMR3" })?;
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
        if tmr4 {
            for &h in &self.held {
                w.put_u32(h)?;
            }
            for b in &self.buf {
                for &v in b {
                    w.put_u32(v)?;
                }
            }
            w.put_u32(self.pend)?;
            w.put_u32(self.stopping)?;
            w.put_u32(self.err_type)?;
            w.put_u32(self.stat_ilat)?;
        }
        Ok(())
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        let mut tag = [0u8; 4];
        r.read_exact_into(&mut tag)?;
        if !matches!(&tag, b"TMR1" | b"TMR2" | b"TMR3" | b"TMR4") {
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
        self.held = [CNT_VALUE; TIMERS as usize];
        self.buf = [[0; 3]; TIMERS as usize];
        self.pend = 0;
        self.stopping = 0;
        self.err_type = 0;
        self.stat_ilat = 0;
        if &tag != b"TMR1" {
            for d in &mut self.due {
                *d = r.get_u64()?;
            }
        }
        if &tag == b"TMR3" || &tag == b"TMR4" {
            self.single = r.get_u32()?;
            for m in &mut self.irqmode {
                *m = r.get_u8()?;
            }
        }
        if &tag == b"TMR4" {
            for h in &mut self.held {
                *h = r.get_u32()?;
            }
            for b in &mut self.buf {
                for v in b.iter_mut() {
                    *v = r.get_u32()?;
                }
            }
            self.pend = r.get_u32()?;
            self.stopping = r.get_u32()?;
            self.err_type = r.get_u32()?;
            self.stat_ilat = r.get_u32()?;
            // a snapshot from before the buffers were kept at 0 when nothing waits may hold a
            // value taken or matched long ago: not state, so it restores as a timer of now
            // would hold it
            for t in 0..TIMERS {
                for r in 0..REG_OFFSETS.len() {
                    if self.pend & (1 << (3 * t + r as u32)) == 0 {
                        self.buf[t as usize][r] = 0;
                    }
                }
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
    use cpu_api::Bus;

    /// A timer under the reference-compatible rules, which the tests from before the rule sets
    /// (the reference's one request a period, the floor, immediate stops) were written for.
    fn reference_timer(sec: DeviceId) -> Timer {
        let mut t = Timer::with_default_clock(sec);
        t.set_rules(REF);
        t
    }

    /// The rule set is the hardware-true one unless chosen (the board's `[strict]
    /// gp_timer_hardware`, on by default).
    #[test]
    fn the_rules_are_hardware_true_by_default() {
        assert_eq!(Timer::with_default_clock(DeviceId(0)).rules, HW);
        assert_eq!(TimerRules::default(), HW);
    }

    /// The bootloader's timer 7 setup as the notes describe it (a 1 ms tick: PER = SCLK0/1000
    /// = 100,000 at 100 MHz): mask the data interrupt, write CFG and PER, run. Reference-compatible.
    #[test]
    fn periodic_tick_latches_and_raises() {
        let (mut b, log) = bus();
        let sec = add(&mut b, Sec::new());
        let tmr = add(&mut b, reference_timer(sec));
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

    /// The register set reads again at +400, +800 and +c00, as a unit shows; a write there is
    /// stored at its own address and reaches no register.
    #[test]
    fn the_registers_repeat_for_reads() {
        let (mut b, _log) = bus();
        let sec = add(&mut b, Sec::new());
        add(&mut b, Timer::with_default_clock(sec));
        w32(&mut b, DATA_IMSK, 0xff);
        w32(&mut b, TMR0_CFG + 0x20 * 3, 0x2c);
        w32(&mut b, per(3), 1234);
        w32(&mut b, RUN_SET, 0x08);
        for k in 1..4 {
            let at = |a: u32| a + ALIAS_STEP * k;
            assert_eq!(r32(&mut b, at(RUN)), 0x08);
            assert_eq!(r32(&mut b, at(DATA_IMSK)), 0xff);
            let own = r32(&mut b, per(3));
            assert_eq!(r32(&mut b, at(per(3))), own, "PER as at its own address");
            assert_eq!(
                r32(&mut b, at(RUN_SET)),
                0,
                "write-only, as at its own address"
            );
            assert_eq!(b.read(at(RUN) + 1, Width::B1).unwrap(), 0, "any width");
        }
        w32(&mut b, RUN_CLR + ALIAS_STEP, 0x08);
        assert_eq!(r32(&mut b, RUN), 0x08, "a write to a repeat stops nothing");
        assert_eq!(
            b.backing(RUN_CLR + ALIAS_STEP, Width::B4),
            0x08,
            "it is stored"
        );
        // between the sets: storage
        w32(&mut b, TIMER_BASE + 0x600, 5);
        assert_eq!(r32(&mut b, TIMER_BASE + 0x600), 5);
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

    /// Timer 7 as the bootloader sets it up, under the reference-compatible rules.
    fn timer7_bus() -> (bus::SystemBus, Log) {
        let (mut b, log) = bus();
        let sec = add(&mut b, Sec::new());
        add(&mut b, reference_timer(sec));
        w32(&mut b, sec::CCTL0, 1);
        w32(&mut b, sec::GCTL, 1);
        w32(&mut b, sec::SCTL0 + 8 * (TIMER0_SID + 7), SCTL_SEN_IEN);
        // the firmware's order: the mode first, then the period (an idle timer drops a PER)
        w32(&mut b, cfg(7), 0x2c);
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
    /// `WID` 1, `DLY` = `us · 100` (SCLK0 100 MHz, so 10 ns a cycle at the default clock); under
    /// the reference-compatible rules.
    fn timer6_single_pulse(irqmode: u32, dly_cycles: u32) -> (bus::SystemBus, Log, DeviceId) {
        let (mut b, log) = bus();
        let sec = add(&mut b, Sec::new());
        let tmr = add(&mut b, reference_timer(sec));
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

    /// What the registers keep of a write, as a unit's mask passes showed: the mask registers
    /// and `STOP_CFG` (tier 2) bits 7:0, `TMR_CFG` bits 16:0, `TMR_CNT` nothing (it reads 1); `PER`, `WID`, `DLY`
    /// nothing while the timer is idle (Table 21-6), under both rule sets.
    #[test]
    fn the_registers_keep_what_a_unit_keeps() {
        let (mut b, _log) = bus();
        add(&mut b, Timer::with_default_clock(DeviceId(0)));
        for r in [DATA_IMSK, STAT_IMSK, TRG_MSK, STOP_CFG] {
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
                assert_eq!(r32(&mut b, r), 0, "{r:08x} idle");
            }
        }
    }

    /// Reference-compatible: continuous PWMOUT (`TMODE` 12) with IRQMODE period-expired, and
    /// an idle `TMODE`, keep the periodic train: a tick every period, without drift, until
    /// stopped.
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

    /// A bus with timer 7 under `rules`: its sources enabled, `DATA_IMSK` and `STAT_IMSK`
    /// unmasking timer 7, continuous PWMOUT with `IRQMODE` `irqmode`, `PER`, `WID`, `DLY` as
    /// given (in SCLK0 counts of 10 ns at the default clock).
    fn hw7(
        rules: TimerRules,
        irqmode: u32,
        p: u32,
        w: u32,
        d: u32,
    ) -> (bus::SystemBus, Log, DeviceId) {
        let (mut b, log) = bus();
        let sec = add(&mut b, Sec::new());
        let mut t = Timer::with_default_clock(sec);
        t.set_rules(rules);
        let tmr = add(&mut b, t);
        w32(&mut b, sec::CCTL0, 1);
        w32(&mut b, sec::GCTL, 1);
        w32(&mut b, sec::SCTL0 + 8 * (TIMER0_SID + 7), SCTL_SEN_IEN);
        w32(&mut b, sec::SCTL0 + 8 * STAT_SID, SCTL_SEN_IEN);
        w32(&mut b, DATA_IMSK, 0x7f);
        w32(&mut b, STAT_IMSK, 0x7f);
        w32(&mut b, cfg(7), 0x800 | irqmode << 4 | TMODE_CONTINUOUS);
        w32(&mut b, per(7), p);
        w32(&mut b, wid(7), w);
        w32(&mut b, dly(7), d);
        let _ = model_lines(&log);
        (b, log, tmr)
    }

    const HW: TimerRules = TimerRules::HardwareTrue;
    const REF: TimerRules = TimerRules::ReferenceCompatible;

    /// Case T1/T2 (Table 21-37, Fig. 21-1): `CNT` counts SCLK0 from 1 to the period and starts
    /// again; it holds its value after an abrupt stop and counts from the start again after a
    /// restart. Under both rule sets.
    #[test]
    fn the_count_runs_one_to_the_period_and_holds_after_a_stop() {
        for rules in [HW, REF] {
            let (mut b, _log, _) = hw7(rules, 3, 2000, 1, 0);
            assert_eq!(r32(&mut b, cnt(7)), 1, "reset");
            w32(&mut b, RUN_SET, 0x80);
            assert_eq!(r32(&mut b, cnt(7)), 1, "at the start");
            run_events(&mut b, 10 * 100);
            assert_eq!(r32(&mut b, cnt(7)), 101);
            run_events(&mut b, 10 * 1999);
            assert_eq!(r32(&mut b, cnt(7)), 2000);
            run_events(&mut b, 10 * 2000);
            assert_eq!(r32(&mut b, cnt(7)), 1, "the rollover");
            run_events(&mut b, 10 * 2494);
            assert_eq!(r32(&mut b, cnt(7)), 495);
            w32(&mut b, STOP_CFG_SET, 0x80);
            w32(&mut b, RUN_CLR, 0x80);
            run_events(&mut b, 10 * 9000);
            assert_eq!(r32(&mut b, cnt(7)), 495, "held after the stop");
            w32(&mut b, RUN_SET, 0x80);
            run_events(&mut b, 10 * 9124);
            assert_eq!(r32(&mut b, cnt(7)), 125, "from the restart");
            assert_eq!(b.read(cnt(7) + 1, Width::B1).unwrap(), 0);
        }
    }

    /// The reference's floor still shapes the reference-compatible train's count; a single
    /// pulse counts from 0 and holds `DLY + WID` at its end (case T7 read `0x2711`).
    #[test]
    fn a_single_pulse_counts_to_its_end_and_holds_it() {
        let (mut b, _log, _) = timer6_single_pulse(2, 10000);
        w32(&mut b, RUN_SET, 0x40);
        run_events(&mut b, 10 * 4000);
        assert_eq!(r32(&mut b, cnt(6)), 4000);
        run_events(&mut b, 10 * 20000);
        assert_eq!(r32(&mut b, RUN), 0);
        assert_eq!(r32(&mut b, cnt(6)), 10001);
        let (mut b, _log, _) = hw7(REF, 3, 10, 1, 0);
        w32(&mut b, RUN_SET, 0x80);
        run_events(&mut b, 10 * 500);
        assert_eq!(r32(&mut b, cnt(7)), 501, "the train's period is 1000");
    }

    /// Cases T3a to T3d (p. 21-5, Table 21-6): idle drops a write, a stopped PWMOUT timer takes
    /// it at once, a running one at the end of the period; a mode change keeps the value. Under
    /// both rule sets.
    #[test]
    fn period_width_and_delay_are_buffered_and_unwritable_while_idle() {
        for rules in [HW, REF] {
            let (mut b, _log, _) = hw7(rules, 3, 4000, 1, 0);
            w32(&mut b, cfg(7), 0x800);
            w32(&mut b, per(7), 0x1234);
            w32(&mut b, wid(7), 0x567);
            w32(&mut b, dly(7), 0x89);
            assert_eq!(
                [
                    r32(&mut b, per(7)),
                    r32(&mut b, wid(7)),
                    r32(&mut b, dly(7))
                ],
                [4000, 1, 0],
                "T3a: idle keeps the active values"
            );
            w32(&mut b, cfg(7), 0x83c);
            assert_eq!(r32(&mut b, per(7)), 4000, "T3d: the idle write is lost");
            w32(&mut b, per(7), 6000);
            w32(&mut b, cfg(7), 0x800);
            w32(&mut b, cfg(7), 0x83c);
            assert_eq!(r32(&mut b, per(7)), 6000, "T3d: a mode change keeps it");
            w32(&mut b, per(7), 4000);
            assert_eq!(r32(&mut b, per(7)), 4000, "T3b: stopped, at once");
            w32(&mut b, RUN_SET, 0x80);
            run_events(&mut b, 10 * 2000);
            w32(&mut b, per(7), 8000);
            b.write(per(7) + 2, Width::B2, 0).unwrap();
            assert_eq!(
                r32(&mut b, per(7)),
                4000,
                "T3c: the old value while running"
            );
            run_events(&mut b, 10 * 3999);
            assert_eq!(r32(&mut b, per(7)), 4000);
            run_events(&mut b, 10 * 4000);
            assert_eq!(
                r32(&mut b, per(7)),
                8000,
                "T3c: the new one from the period's end"
            );
            assert_eq!(
                b.timeline().peek_due(),
                Some(10 * 12000),
                "the next period is the new one"
            );
            // single pulse: PER is not writable, WID and DLY are
            w32(&mut b, STOP_CFG_SET, 0x80);
            w32(&mut b, RUN_CLR, 0x80);
            w32(&mut b, cfg(7), 0x82d);
            w32(&mut b, per(7), 5);
            w32(&mut b, wid(7), 5);
            assert_eq!((r32(&mut b, per(7)), r32(&mut b, wid(7))), (8000, 5));
        }
    }

    /// Case T4 (Table 21-36): hardware-true, continuous PWMOUT requests at `DLY` (IRQMODE 1),
    /// `DLY + WID` (2) or the period's end (3), then once a period; reference-compatible, at the
    /// period's end whatever the mode.
    #[test]
    fn requests_follow_irqmode_under_the_hardware_rules() {
        for (irqmode, first) in [(1u32, 4000u64), (2, 10000), (3, 20000)] {
            let (mut b, log, _) = hw7(HW, irqmode, 20000, 6000, 4000);
            w32(&mut b, RUN_SET, 0x80);
            run_events(&mut b, 10 * first - 1);
            assert_eq!(r32(&mut b, DATA_ILAT), 0, "IRQMODE {irqmode}");
            run_events(&mut b, 10 * first);
            assert_eq!(r32(&mut b, DATA_ILAT), 0x80, "IRQMODE {irqmode}");
            assert_eq!(model_lines(&log), ["timer7 tick", "sec raise 12"]);
            w32(&mut b, DATA_ILAT, 0x80);
            w32(&mut b, sec::END, TIMER0_SID + 7);
            run_events(&mut b, 10 * (first + 20000) - 1);
            assert_eq!(r32(&mut b, DATA_ILAT), 0, "IRQMODE {irqmode}");
            run_events(&mut b, 10 * (first + 20000));
            assert_eq!(
                r32(&mut b, DATA_ILAT),
                0x80,
                "IRQMODE {irqmode}, the next period"
            );
            let (mut b, _log, _) = hw7(REF, irqmode, 20000, 6000, 4000);
            w32(&mut b, RUN_SET, 0x80);
            run_events(&mut b, 10 * 20000 - 1);
            assert_eq!(r32(&mut b, DATA_ILAT), 0, "reference, IRQMODE {irqmode}");
            run_events(&mut b, 10 * 20000);
            assert_eq!(r32(&mut b, DATA_ILAT), 0x80, "reference, IRQMODE {irqmode}");
        }
        // IRQMODE 0 is not valid for PWMOUT: no request; a count past the period: none either
        for (irqmode, w, d) in [(0u32, 1u32, 0u32), (2, 600, 500)] {
            let (mut b, log, _) = hw7(HW, irqmode, 1000, w, d);
            w32(&mut b, RUN_SET, 0x80);
            run_events(&mut b, 10 * 5000);
            assert_eq!(r32(&mut b, DATA_ILAT), 0, "IRQMODE {irqmode}");
            let lines = model_lines(&log);
            assert!(!lines.iter().any(|l| l == "timer7 tick"), "{lines:?}");
        }
        // the firmware's tick (IRQMODE 2, WID 1, DLY 0): one count after each period's start
        let (mut b, _log, _) = hw7(HW, 2, 100_000, 1, 0);
        w32(&mut b, RUN_SET, 0x80);
        assert_eq!(b.timeline().peek_due(), Some(10));
        run_events(&mut b, 10);
        assert_eq!(r32(&mut b, DATA_ILAT), 0x80);
    }

    /// Hardware-true, no floor: a period of 10 counts requests every 10 counts; an IDLE timer
    /// does nothing.
    #[test]
    fn the_hardware_rules_have_no_floor_and_an_idle_timer_is_idle() {
        let (mut b, log, _) = hw7(HW, 3, 10, 1, 0);
        w32(&mut b, RUN_SET, 0x80);
        assert_eq!(b.timeline().peek_due(), Some(100));
        run_events(&mut b, 1000);
        let ticks = model_lines(&log)
            .iter()
            .filter(|l| *l == "timer7 tick")
            .count();
        assert_eq!(ticks, 10);
        w32(&mut b, STOP_CFG_SET, 0x80);
        w32(&mut b, RUN_CLR, 0x80);
        w32(&mut b, cfg(7), 0x800);
        w32(&mut b, RUN_SET, 0x80);
        assert_eq!(r32(&mut b, RUN), 0x80);
        let held = r32(&mut b, cnt(7));
        run_events(&mut b, 1_000_000);
        assert_eq!(r32(&mut b, cnt(7)), held, "an idle timer does not count");
        let lines = model_lines(&log);
        assert!(!lines.iter().any(|l| l == "timer7 tick"), "{lines:?}");
    }

    /// Case T6 (p. 21-7/21-8): hardware-true, a graceful stop (`STOP_CFG` bit 0) keeps `RUN` set
    /// to the period's end, with the period's request; a start before then cancels the stop and
    /// the timer runs on; `STOP_CFG` set makes the stop immediate, of a pending one too.
    /// Reference-compatible: every stop is immediate.
    #[test]
    fn a_graceful_stop_waits_for_the_period_under_the_hardware_rules() {
        let (mut b, log, _) = hw7(HW, 3, 20000, 1, 0);
        w32(&mut b, RUN_SET, 0x80);
        run_events(&mut b, 10 * 5000);
        w32(&mut b, RUN_CLR, 0x80);
        assert_eq!(r32(&mut b, RUN), 0x80, "(a) still running");
        run_events(&mut b, 10 * 19999);
        assert_eq!(r32(&mut b, RUN), 0x80);
        run_events(&mut b, 10 * 20000);
        assert_eq!(r32(&mut b, RUN), 0, "(a) stopped at the period's end");
        assert_eq!(r32(&mut b, DATA_ILAT), 0x80, "with the period's request");
        assert_eq!(
            model_lines(&log),
            ["timer7 tick", "timer7 stopped", "sec raise 12"]
        );
        assert_eq!(r32(&mut b, cnt(7)), 20000);
        assert!(b.timeline().is_empty());
        // (c) a stop and a start within the period: runs on, request at the period's end
        w32(&mut b, DATA_ILAT, 0x80);
        w32(&mut b, sec::END, TIMER0_SID + 7);
        w32(&mut b, RUN_SET, 0x80);
        let c = 10 * 20000;
        run_events(&mut b, c + 10 * 5000);
        w32(&mut b, RUN_CLR, 0x80);
        run_events(&mut b, c + 10 * 7000);
        w32(&mut b, RUN_SET, 0x80);
        run_events(&mut b, c + 10 * 20000);
        assert_eq!(r32(&mut b, DATA_ILAT), 0x80, "(c)");
        assert_eq!(r32(&mut b, RUN), 0x80, "(c) runs on");
        assert_eq!(model_lines(&log), ["timer7 tick", "sec raise 12"]);
        // (b) abrupt, and abrupt over a pending stop
        w32(&mut b, RUN_CLR, 0x80);
        assert_eq!(r32(&mut b, RUN), 0x80);
        w32(&mut b, STOP_CFG_SET, 0x80);
        w32(&mut b, RUN_CLR, 0x80);
        assert_eq!(r32(&mut b, RUN), 0, "(b) at once");
        run_events(&mut b, c + 10 * 100_000);
        assert_eq!(model_lines(&log), Vec::<String>::new());
        // reference-compatible: at once, STOP_CFG or not
        let (mut b, log, _) = hw7(REF, 3, 20000, 1, 0);
        w32(&mut b, RUN_SET, 0x80);
        run_events(&mut b, 10 * 5000);
        w32(&mut b, RUN_CLR, 0x80);
        assert_eq!(r32(&mut b, RUN), 0);
        run_events(&mut b, 10 * 100_000);
        assert_eq!(model_lines(&log), Vec::<String>::new());
    }

    /// Hardware-true: a graceful stop of a single pulse lets the pulse finish, request
    /// included.
    #[test]
    fn a_graceful_stop_of_a_pulse_lets_it_finish() {
        let (mut b, log, _) = timer6_single_pulse(2, 100);
        let (mut h, hlog, _) = {
            let (mut h, hlog) = bus();
            let sec = add(&mut h, Sec::new());
            let mut t = Timer::with_default_clock(sec);
            t.set_rules(HW);
            let id = add(&mut h, t);
            w32(&mut h, sec::CCTL0, 1);
            w32(&mut h, sec::GCTL, 1);
            w32(&mut h, sec::SCTL0 + 8 * (TIMER0_SID + 6), SCTL_SEN_IEN);
            w32(&mut h, DATA_IMSK, 0);
            w32(&mut h, cfg(6), 2 << 4 | TMODE_SINGLE_PULSE);
            w32(&mut h, wid(6), 1);
            w32(&mut h, dly(6), 100);
            (h, hlog, id)
        };
        for (bus, log, ends) in [(&mut b, &log, false), (&mut h, &hlog, true)] {
            let _ = model_lines(log);
            w32(bus, RUN_SET, 0x40);
            run_events(bus, 500);
            w32(bus, RUN_CLR, 0x40);
            run_events(bus, 5000);
            let want: Vec<String> = if ends {
                vec!["timer6 pulse end".into(), "sec raise 11".into()]
            } else {
                Vec::new()
            };
            assert_eq!(model_lines(log), want);
            assert_eq!(r32(bus, RUN), 0);
        }
    }

    /// Case T8 (Tables 21-9, 21-10, 21-12, 21-27, 21-31): a pulse with `WID` 0 is a `WID`/`DLY`
    /// error at the start, continuous with `PER` 1 a `PER` error at the start, `WID + DLY` >
    /// `PER` a `WID`/`DLY` error at the period's end; each loads `ERR_TYPE`, latches `STAT_ILAT`
    /// and raises `TIMER0_STAT`, and the timer runs on. `ERR_TYPE` is read-only and clears at the
    /// next start. Hardware-true, `STAT_ILAT` is W1C; reference-compatible it is stored, the
    /// error setting its bit.
    #[test]
    fn programming_errors_load_err_type_and_latch_stat_ilat() {
        for rules in [HW, REF] {
            let (mut b, log, _) = hw7(rules, 2, 1, 1, 0);
            w32(&mut b, cfg(7), 0x82d);
            w32(&mut b, wid(7), 0);
            w32(&mut b, dly(7), 100);
            w32(&mut b, RUN_SET, 0x80);
            assert_eq!(r32(&mut b, ERR_TYPE), 0xc000, "{rules:?}");
            assert_eq!(r32(&mut b, STAT_ILAT), 0x80);
            assert_eq!(model_lines(&log), ["timer7 error 3", "sec raise 13"]);
            assert_eq!(r32(&mut b, sec::CEC_SID), STAT_SID);
            w32(&mut b, sec::END, STAT_SID);
            run_events(&mut b, 10 * 1000);
            assert_eq!(r32(&mut b, RUN), 0, "the pulse ended");
            w32(&mut b, ERR_TYPE, 0);
            assert_eq!(r32(&mut b, ERR_TYPE), 0xc000, "read-only");
            w32(&mut b, STAT_ILAT, 0x80);
            let want = if rules == HW { 0 } else { 0x80 };
            assert_eq!(r32(&mut b, STAT_ILAT), want, "{rules:?}");
            w32(&mut b, STAT_ILAT, 0);
            // continuous, PER 1: at the start, and the timer runs
            w32(&mut b, cfg(7), 0x83c);
            w32(&mut b, per(7), 1);
            w32(&mut b, wid(7), 1);
            w32(&mut b, dly(7), 0);
            let _ = model_lines(&log);
            w32(&mut b, RUN_SET, 0x80);
            assert_eq!(r32(&mut b, ERR_TYPE), 0x8000);
            assert_eq!(r32(&mut b, STAT_ILAT), 0x80);
            run_events(&mut b, 10 * 2000);
            assert_eq!(r32(&mut b, RUN), 0x80);
            w32(&mut b, STOP_CFG_SET, 0x80);
            w32(&mut b, RUN_CLR, 0x80);
            w32(&mut b, STAT_ILAT, 0x80);
            w32(&mut b, STAT_ILAT, 0);
            // W + D > P: found at the period's end
            w32(&mut b, per(7), 1000);
            w32(&mut b, wid(7), 800);
            w32(&mut b, dly(7), 400);
            w32(&mut b, RUN_SET, 0x80);
            assert_eq!(r32(&mut b, ERR_TYPE), 0, "cleared at the start");
            assert_eq!(r32(&mut b, STAT_ILAT), 0);
            run_events(&mut b, 10 * 2000 + 10 * 1000);
            assert_eq!(r32(&mut b, ERR_TYPE), 0xc000);
            assert_eq!(r32(&mut b, STAT_ILAT), 0x80);
            assert_eq!(r32(&mut b, RUN), 0x80);
            // masked: ERR_TYPE still, no latch, no raise
            w32(&mut b, STOP_CFG_SET, 0x80);
            w32(&mut b, RUN_CLR, 0x80);
            w32(&mut b, STAT_ILAT, 0x80);
            w32(&mut b, STAT_ILAT, 0);
            w32(&mut b, STAT_IMSK, 0xff);
            w32(&mut b, per(7), 1);
            let _ = model_lines(&log);
            w32(&mut b, RUN_SET, 0x80);
            assert_eq!(r32(&mut b, ERR_TYPE), 0x8000);
            assert_eq!(r32(&mut b, STAT_ILAT), 0);
            assert_eq!(model_lines(&log), ["timer7 error 2"]);
        }
    }

    /// Case timer6 U2 then U0 (p. 21-46): timer 6 runs a period of 4000 with 8000 written in it,
    /// which takes effect at the period's end; stopped abruptly 4534 counts after the start, it
    /// holds 535 (counting from 1 in the second period) through the save and restore of its
    /// other registers. `// observed:` a unit's U0 read `0x216` (534) in `TMR6_CNT` after a U2
    /// run in the same session, whose stop came about 4534 counts after its start; U0 after a
    /// power-on read 1.
    #[test]
    fn timer6_holds_the_count_of_an_abrupt_stop() {
        let (mut b, _log) = bus();
        let sec = add(&mut b, Sec::new());
        add(&mut b, Timer::with_default_clock(sec));
        assert_eq!(r32(&mut b, cnt(6)), 1, "after reset");
        w32(&mut b, cfg(6), 0x83c);
        w32(&mut b, per(6), 0xfa0);
        w32(&mut b, wid(6), 1);
        w32(&mut b, dly(6), 0);
        w32(&mut b, RUN_SET, 0x40);
        run_events(&mut b, 10 * 742);
        w32(&mut b, per(6), 0x1f40);
        run_events(&mut b, 10 * 4534);
        w32(&mut b, STOP_CFG_SET, 0x40);
        w32(&mut b, RUN_CLR, 0x40);
        assert_eq!(r32(&mut b, RUN), 0);
        for (r, v) in [(cfg(6), 0), (per(6), 0), (wid(6), 0), (dly(6), 0)] {
            w32(&mut b, r, v);
        }
        run_events(&mut b, 10 * 100_000);
        assert_eq!(r32(&mut b, cnt(6)), 535);
    }

    /// Case T8m (Table 21-10): a masked error leaves no `STAT_ILAT` latch behind; continuous
    /// with `PER` 1, hardware-true, the `PER` error comes again at each rollover, so unmasking
    /// the running timer latches it within a count. Reference-compatible, the error is the
    /// start's only, as before.
    #[test]
    fn a_per_error_comes_again_at_each_rollover() {
        for rules in [HW, REF] {
            let (mut b, log, _) = hw7(rules, 3, 1, 1, 0);
            w32(&mut b, STAT_IMSK, 0xff);
            w32(&mut b, RUN_SET, 0x80);
            run_events(&mut b, 10 * 100);
            assert_eq!(r32(&mut b, ERR_TYPE), 0x8000, "{rules:?}");
            assert_eq!(r32(&mut b, STAT_ILAT), 0, "masked: no latch");
            assert_eq!(r32(&mut b, RUN), 0x80);
            let _ = model_lines(&log);
            w32(&mut b, STAT_IMSK, 0x7f);
            assert_eq!(r32(&mut b, STAT_ILAT), 0, "a masked error is not kept");
            run_events(&mut b, 10 * 100 + 10 * 4);
            let want = if rules == HW { 0x80 } else { 0 };
            assert_eq!(r32(&mut b, STAT_ILAT), want, "{rules:?}");
            let raised = model_lines(&log).iter().any(|l| l == "sec raise 13");
            assert_eq!(raised, rules == HW, "{rules:?}");
            w32(&mut b, STOP_CFG_SET, 0x80);
            w32(&mut b, RUN_CLR, 0x80);
        }
    }

    /// Case T9 (p. 21-8): `CFG` cannot be changed while the timer runs, under both rule sets.
    #[test]
    fn cfg_is_kept_while_the_timer_runs() {
        for rules in [HW, REF] {
            let (mut b, _log, _) = hw7(rules, 3, 10000, 3000, 2000);
            w32(&mut b, RUN_SET, 0x80);
            w32(&mut b, cfg(7), 0x82c);
            assert_eq!(r32(&mut b, cfg(7)), 0x83c, "{rules:?}");
            run_events(&mut b, 10 * 10000);
            assert_eq!(r32(&mut b, DATA_ILAT), 0x80);
            w32(&mut b, STOP_CFG_SET, 0x80);
            w32(&mut b, RUN_CLR, 0x80);
            w32(&mut b, cfg(7), 0x82c);
            assert_eq!(r32(&mut b, cfg(7)), 0x82c);
        }
    }

    /// Case T10 (Tables 21-22 to 21-24, p. 21-20): a broadcast reaches the timers whose `CFG`
    /// enables it, through their buffers; the broadcast registers read 0.
    #[test]
    fn a_broadcast_reaches_the_enabled_timers_through_their_buffers() {
        for rules in [HW, REF] {
            let (mut b, _log, _) = hw7(rules, 3, 10000, 1, 0);
            w32(&mut b, cfg(7), 0x483c);
            w32(&mut b, cfg(6), 0x83c);
            w32(&mut b, per(6), 3000);
            w32(&mut b, RUN_SET, 0x80);
            w32(&mut b, BCAST_PER, 6000);
            assert_eq!(r32(&mut b, BCAST_PER), 0);
            assert_eq!(r32(&mut b, per(7)), 10000);
            run_events(&mut b, 10 * 10000);
            assert_eq!(r32(&mut b, per(7)), 6000, "{rules:?}");
            assert_eq!(r32(&mut b, per(6)), 3000, "not enabled");
            w32(&mut b, BCAST_WID, 7);
            w32(&mut b, BCAST_DLY, 8);
            assert_eq!((r32(&mut b, BCAST_WID), r32(&mut b, BCAST_DLY)), (0, 0));
            assert_eq!(r32(&mut b, wid(7)), 1, "BWIDEN clear");
        }
    }

    /// The new state rides in a `TMR4` snapshot, written only when it differs from reset;
    /// a timer at reset still snapshots as `TMR3`.
    #[test]
    fn the_snapshot_keeps_the_new_state_only_when_needed() {
        let t = Timer::with_default_clock(DeviceId(0));
        let mut s = Vec::new();
        t.snapshot(&mut s).unwrap();
        assert_eq!(&s[..4], b"TMR3");
        let (mut b, _log, tmr) = hw7(HW, 3, 20000, 1, 0);
        w32(&mut b, RUN_SET, 0x80);
        w32(&mut b, per(7), 9000);
        run_events(&mut b, 10 * 100);
        w32(&mut b, RUN_CLR, 0x80);
        let mut s = Vec::new();
        b.device(tmr).snapshot(&mut s).unwrap();
        assert_eq!(&s[..4], b"TMR4");
        let mut t2 = Timer::with_default_clock(DeviceId(0));
        t2.restore(&mut s.as_slice()).unwrap();
        assert_eq!(
            (t2.run, t2.pend, t2.stopping, t2.buf[7][0]),
            (0x80, 1 << 21, 0x80, 9000)
        );
        let mut s2 = Vec::new();
        t2.snapshot(&mut s2).unwrap();
        assert_eq!(s, s2);
        // an older snapshot restores the new state at its reset values
        let mut t3 = Timer::with_default_clock(DeviceId(0));
        t3.held[1] = 9;
        t3.err_type = 3;
        let old = &s[..s.len() - (8 * 4 + 24 * 4 + 4 * 4)];
        let mut old = old.to_vec();
        old[..4].copy_from_slice(b"TMR3");
        t3.restore(&mut old.as_slice()).unwrap();
        assert_eq!((t3.held[1], t3.err_type, t3.run), (1, 0, 0x80));
    }

    /// The whole bus (registers, timeline, devices) as snapshot bytes.
    fn bus_bytes(b: &bus::SystemBus) -> Vec<u8> {
        let mut v = Vec::new();
        b.snapshot(&mut v).unwrap();
        v
    }

    /// The timer's own section.
    fn timer_bytes(b: &bus::SystemBus, tmr: DeviceId) -> Vec<u8> {
        let mut v = Vec::new();
        b.device(tmr).snapshot(&mut v).unwrap();
        v
    }

    /// The factory OS's state at its fast-start mark: timer 7 running its 1 ms tick with
    /// `PER` written again while it runs (the same value, and a new one taken at the period's
    /// end), nothing else away from reset, so the snapshot is `TMR3`. A board restored from it
    /// and the board that saved it then stop the timer gracefully, which holds a count and
    /// makes the snapshot `TMR4` with the buffers in it: both must hold the same bytes. A
    /// buffer value that no longer waited stayed in the saver and was not in `TMR3`.
    #[test]
    fn a_tmr3_snapshot_of_a_timer_whose_buffer_was_used_restores_exactly() {
        for retake in [false, true] {
            let (mut a, _la, tmr) = hw7(HW, 2, 100_000, 1, 0);
            w32(&mut a, RUN_SET, 0x80);
            run_events(&mut a, 10 * 500);
            if retake {
                w32(&mut a, per(7), 50_000);
                run_events(&mut a, 10 * 100_000);
                assert_eq!(r32(&mut a, per(7)), 50_000);
            } else {
                w32(&mut a, per(7), 100_000);
            }
            let saved = bus_bytes(&a);
            assert_eq!(&timer_bytes(&a, tmr)[..4], b"TMR3", "retake {retake}");
            let (mut b, _lb, _) = hw7(HW, 2, 100_000, 1, 0);
            b.restore(&mut saved.as_slice()).unwrap();
            assert_eq!(bus_bytes(&b), saved, "retake {retake}: at the restore");
            for x in [&mut a, &mut b] {
                w32(x, RUN_CLR, 0x80);
                run_events(x, 10 * 400_000);
                assert_eq!(r32(x, RUN), 0);
            }
            assert_eq!(&timer_bytes(&a, tmr)[..4], b"TMR4");
            assert_eq!(
                timer_bytes(&a, tmr),
                timer_bytes(&b, tmr),
                "retake {retake}"
            );
            assert_eq!(bus_bytes(&a), bus_bytes(&b), "retake {retake}");
        }
    }

    /// A `TMR4` snapshot written before the buffers were kept at 0 may hold a value with no
    /// pending bit: it restores as 0, as the timer would hold it now.
    #[test]
    fn an_older_tmr4_snapshot_with_a_used_buffer_restores_it_as_nothing_waiting() {
        let mut t = Timer::with_default_clock(DeviceId(0));
        t.held[7] = 100_000;
        let mut s = Vec::new();
        t.snapshot(&mut s).unwrap();
        // the buffers follow the eight held counts; timer 7's PER is the 22nd of 24 words
        let at = s.len() - (4 * 4 + 24 * 4) + 21 * 4;
        s[at..at + 4].copy_from_slice(&100_000u32.to_le_bytes());
        let mut t2 = Timer::with_default_clock(DeviceId(0));
        t2.restore(&mut s.as_slice()).unwrap();
        assert_eq!((t2.held[7], t2.buf[7][0], t2.pend), (100_000, 0, 0));
        let mut s2 = Vec::new();
        t2.snapshot(&mut s2).unwrap();
        let mut want = Vec::new();
        t.snapshot(&mut want).unwrap();
        assert_eq!(s2, want);
    }

    /// A restore at any point of a timer's activity continues as the saver does: mid-period
    /// with a request inside it due, with buffered `PER`, `WID`, `DLY` waiting, mid graceful
    /// stop, mid single pulse with its delay request due, mid graceful stop of a pulse, and in
    /// a `PER` error train; under both rule sets. The bus's bytes and the model lines agree at
    /// each step after.
    #[test]
    fn a_timer_restored_mid_activity_continues_identically() {
        type Setup = fn(&mut bus::SystemBus);
        let cases: [(&str, u32, u32, u32, u32, Setup); 6] = [
            ("mid-period, IRQMODE 1", 1, 20_000, 6000, 4000, |b| {
                w32(b, RUN_SET, 0x80);
                run_events(b, 10 * 1000);
            }),
            ("buffers waiting", 2, 20_000, 1, 0, |b| {
                w32(b, RUN_SET, 0x80);
                run_events(b, 10 * 5000);
                w32(b, per(7), 30_000);
                w32(b, wid(7), 7);
                w32(b, dly(7), 3);
            }),
            ("graceful stop pending", 3, 20_000, 1, 0, |b| {
                w32(b, RUN_SET, 0x80);
                run_events(b, 10 * 25_000);
                w32(b, RUN_CLR, 0x80);
                w32(b, per(7), 9000);
            }),
            ("single pulse, delay due", 1, 0, 300, 2000, |b| {
                w32(b, cfg(7), 0x800 | 1 << 4 | TMODE_SINGLE_PULSE);
                w32(b, wid(7), 300);
                w32(b, dly(7), 2000);
                w32(b, RUN_SET, 0x80);
                run_events(b, 10 * 500);
                w32(b, wid(7), 900);
            }),
            ("graceful stop of a pulse", 2, 0, 300, 2000, |b| {
                w32(b, cfg(7), 0x800 | 2 << 4 | TMODE_SINGLE_PULSE);
                w32(b, wid(7), 300);
                w32(b, dly(7), 2000);
                w32(b, RUN_SET, 0x80);
                run_events(b, 10 * 500);
                w32(b, RUN_CLR, 0x80);
            }),
            ("PER error train", 3, 1, 1, 0, |b| {
                w32(b, RUN_SET, 0x80);
                run_events(b, 10 * 50);
            }),
        ];
        for rules in [HW, REF] {
            for (name, irqmode, p, w, d, setup) in cases {
                let (mut a, la, _) = hw7(rules, irqmode, p, w, d);
                setup(&mut a);
                let _ = model_lines(&la);
                let saved = bus_bytes(&a);
                let (mut b, lb, _) = hw7(rules, irqmode, p, w, d);
                b.restore(&mut saved.as_slice()).unwrap();
                let _ = model_lines(&lb);
                assert_eq!(bus_bytes(&b), saved, "{rules:?} {name}: at the restore");
                let t0 = a.timeline().now();
                for k in 1..=8u64 {
                    for x in [&mut a, &mut b] {
                        run_events(x, t0 + k * 10 * 7_000);
                        let _ = r32(x, cnt(7));
                        if k == 3 {
                            w32(x, DATA_ILAT, 0x80);
                            w32(x, STAT_ILAT, 0x80);
                        }
                        if k == 5 {
                            w32(x, RUN_SET, 0x80);
                        }
                    }
                    assert_eq!(model_lines(&la), model_lines(&lb), "{rules:?} {name} {k}");
                    assert_eq!(bus_bytes(&a), bus_bytes(&b), "{rules:?} {name} {k}");
                }
            }
        }
    }
}
