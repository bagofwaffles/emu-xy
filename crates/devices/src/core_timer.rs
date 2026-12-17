//! The Blackfin+ core timer (TMR): a down-counter in the core's clock domain that raises the
//! core's own event IVTMR (IVG6) directly, bypassing the SEC.
//!
//! PRM (ADSP-BF7xx Blackfin+ Programming Reference), chapter 5 "Core Timer (TMR)", pp. 5-1 to
//! 5-7, and p. 4-39 "Core Timer Interrupt":
//!
//! - `TCOUNT` decrements once every `TSCALE + 1` CCLK cycles while `TCNTL.PWR` and `TCNTL.EN`
//!   are set (p. 5-2, "TMR Operation"; Table 5-6: `TSCALE.SCALE` is bits 7:0).
//! - When `TCOUNT` reaches 0 the timer requests IVTMR and sets `TCNTL.INT`. With
//!   `TCNTL.AUTORLD` it reloads `TCOUNT` from `TPERIOD` "when the timer generates the
//!   interrupt" and keeps counting (Table 5-3), so an auto-reload period is `TPERIOD` decrements;
//!   without it the timer stops.
//! - Writes to `TPERIOD` also go to `TCOUNT` (p. 5-6); `TCOUNT` may then be overwritten for a
//!   different first period (p. 5-5). Writes to either are ignored while the timer runs.
//! - `TCNTL.INT` (bit 3) is sticky and R/W: "Programs must write a 0 (not W1C) to clear it"
//!   (p. 5-3). The request is edge-sensitive and cleared by hardware when serviced (p. 5-3).
//! - `TCNTL` bits (Table 5-3): 0 PWR, 1 EN, 2 AUTORLD, 3 INT; reset value 0 (Figure 5-2).
//!
//! Addresses: the PRM's register list gives names but not the BF70x core MMR addresses; they follow
//! the BF70x core MMR block (PRM, Memory-Mapped Registers: 0x1FC00000) in the classic Blackfin
//! order, as `bf70x.pspec` lists them (`TCNTL` 0x1FC03000, `TPERIOD` +4, `TSCALE` +8, `TCOUNT`
//! +0xC). `// observed:` the OS's FreeRTOS tick set-up (`0x8c03d934`) writes exactly these four
//! with the meanings above.
//!
//! The model counts in the owning core's CCLK, given at construction (the machine's core
//! clock), anchored in whole cycles so an auto-reload tick never drifts: the n-th expiry falls
//! on cycle `anchor + n * TPERIOD * (TSCALE + 1)` exactly and is scheduled on the timeline at
//! the first nanosecond that cycle has elapsed. No per-instruction polling: an idle core sleeps
//! until the event, and the machine skips time to it.
//!
//! Choices where the PRM is silent (documented, revisit if the firmware disagrees):
//!
//! - "Running" is `PWR && EN && TCOUNT != 0`. Clearing PWR or EN holds the count; setting
//!   both again resumes from it with a fresh prescaler phase. A `TSCALE` write while running
//!   restarts the prescaler from the current count.
//! - After a one-shot expiry `TCOUNT` reads 0 and `EN` stays as written; a later `TCOUNT` or
//!   `TPERIOD` write (accepted, the timer is not running) starts it again if PWR and EN are
//!   still set.
//! - An auto-reload from `TPERIOD = 0` stops the timer (no interrupt storm), as does enabling
//!   with `TCOUNT = 0` (nothing is counted, no interrupt).
//! - Only 32-bit accesses are modelled (core MMRs are 32-bit, PRM Memory-Mapped Registers);
//!   other widths fall through to the bus's backing store.

use bus::clock::{cycles_to_ns_ceil, ns_to_cycles_floor};
use bus::{Device, DeviceCtx, MmrRead, MmrWrite, Range};
use cpu_api::snap::{SnapRead, SnapWrite};
use cpu_api::{Ivg, Width};
use std::io::{Read, Write};

/// `TCNTL`.
pub const TCNTL: u32 = 0x1fc0_3000;
/// `TPERIOD`.
pub const TPERIOD: u32 = 0x1fc0_3004;
/// `TSCALE`.
pub const TSCALE: u32 = 0x1fc0_3008;
/// `TCOUNT`.
pub const TCOUNT: u32 = 0x1fc0_300c;
/// `TCNTL.PWR`: the timer is clocked.
pub const TCNTL_PWR: u32 = 1 << 0;
/// `TCNTL.EN`: the timer counts.
pub const TCNTL_EN: u32 = 1 << 1;
/// `TCNTL.AUTORLD`: reload from `TPERIOD` at zero.
pub const TCNTL_AUTORLD: u32 = 1 << 2;
/// `TCNTL.INT`: the timer has expired (sticky, cleared by writing 0).
pub const TCNTL_INT: u32 = 1 << 3;
/// The model line written at each expiry (board logs filter it as periodic).
pub const EXPIRED_LINE: &str = "coretmr expired";

/// The core timer of one core.
pub struct CoreTimer {
    hz: u64,
    tcntl: u32,
    tperiod: u32,
    tscale: u32,
    /// `TCOUNT` at `anchor` (while running) or now (while stopped).
    count: u32,
    /// The CCLK cycle counting started from (running only).
    anchor: u64,
    running: bool,
    gen: u64,
}

impl CoreTimer {
    /// A core timer counting at `cclk_hz`, the owning core's clock.
    pub fn new(cclk_hz: u64) -> CoreTimer {
        CoreTimer {
            hz: cclk_hz.max(1),
            tcntl: 0,
            tperiod: 0,
            tscale: 0,
            count: 0,
            anchor: 0,
            running: false,
            gen: 0,
        }
    }

    fn per_tick(&self) -> u64 {
        u64::from(self.tscale) + 1
    }

    fn cycle_now(&self, ctx: &DeviceCtx<'_>) -> u64 {
        ns_to_cycles_floor(ctx.now_ns(), self.hz)
    }

    fn count_at(&self, cycle: u64) -> u32 {
        if !self.running {
            return self.count;
        }
        let ticks = cycle.saturating_sub(self.anchor) / self.per_tick();
        u64::from(self.count).saturating_sub(ticks) as u32
    }

    fn enabled(&self) -> bool {
        self.tcntl & (TCNTL_PWR | TCNTL_EN) == TCNTL_PWR | TCNTL_EN
    }

    /// Count `self.count` down from cycle `anchor`; schedule the expiry.
    fn start(&mut self, ctx: &mut DeviceCtx<'_>, anchor: u64) {
        self.gen += 1;
        self.running = true;
        self.anchor = anchor;
        let due = anchor + u64::from(self.count) * self.per_tick();
        ctx.schedule_at(cycles_to_ns_ceil(due, self.hz), self.gen);
    }

    fn stop(&mut self, cycle: u64) {
        self.count = self.count_at(cycle);
        self.running = false;
        self.gen += 1;
    }

    /// Start or stop after a register write, from the state the write left.
    fn settle(&mut self, ctx: &mut DeviceCtx<'_>) {
        let want = self.enabled() && self.count != 0;
        if want && !self.running {
            let now = self.cycle_now(ctx);
            self.start(ctx, now);
        } else if !self.enabled() && self.running {
            let now = self.cycle_now(ctx);
            self.stop(now);
        }
    }
}

impl Device for CoreTimer {
    fn name(&self) -> &str {
        "coretmr"
    }

    fn claims(&self) -> Vec<Range> {
        vec![Range::new(TCNTL, 0x10)]
    }

    fn reset(&mut self, _ctx: &mut DeviceCtx<'_>) {
        self.tcntl = 0;
        self.tperiod = 0;
        self.tscale = 0;
        self.count = 0;
        self.anchor = 0;
        self.running = false;
        self.gen += 1;
    }

    fn read(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, width: Width) -> MmrRead {
        if width != Width::B4 {
            return MmrRead::Backing;
        }
        let v = match addr {
            TCNTL => self.tcntl,
            TPERIOD => self.tperiod,
            TSCALE => self.tscale,
            TCOUNT => {
                let now = self.cycle_now(ctx);
                self.count_at(now)
            }
            _ => return MmrRead::Backing,
        };
        MmrRead::Value(u64::from(v))
    }

    fn write(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, width: Width, value: u64) -> MmrWrite {
        if width != Width::B4 {
            return MmrWrite::Backing;
        }
        let v = value as u32;
        match addr {
            TCNTL => {
                // INT is plain R/W (PRM p. 5-3: write 0 to clear, not W1C)
                self.tcntl = v & 0xf;
                self.settle(ctx);
            }
            TPERIOD => {
                if !self.running {
                    self.tperiod = v;
                    self.count = v;
                    self.settle(ctx);
                }
            }
            TSCALE => {
                if self.running {
                    let now = self.cycle_now(ctx);
                    self.stop(now);
                    self.tscale = v & 0xff;
                    self.settle(ctx);
                } else {
                    self.tscale = v & 0xff;
                }
            }
            TCOUNT => {
                if !self.running {
                    self.count = v;
                    self.settle(ctx);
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
        let due = self.anchor + u64::from(self.count) * self.per_tick();
        self.tcntl |= TCNTL_INT;
        ctx.log(EXPIRED_LINE);
        // edge-sensitive (PRM p. 5-3): a pulse, latched in ILAT through the bus's rising edge
        ctx.set_irq(Ivg::IVTMR, true);
        ctx.set_irq(Ivg::IVTMR, false);
        if self.tcntl & TCNTL_AUTORLD != 0 && self.tperiod != 0 {
            self.count = self.tperiod;
            self.start(ctx, due);
        } else {
            self.count = 0;
            self.running = false;
            self.gen += 1;
        }
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.write_all(b"CTM1")?;
        w.put_u32(self.tcntl)?;
        w.put_u32(self.tperiod)?;
        w.put_u32(self.tscale)?;
        w.put_u32(self.count)?;
        w.put_u64(self.anchor)?;
        w.put_u8(u8::from(self.running))?;
        w.put_u64(self.gen)
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        r.expect_tag(b"CTM1", "coretmr")?;
        self.tcntl = r.get_u32()?;
        self.tperiod = r.get_u32()?;
        self.tscale = r.get_u32()?;
        self.count = r.get_u32()?;
        self.anchor = r.get_u64()?;
        self.running = r.get_u8()? != 0;
        self.gen = r.get_u64()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::*;
    use bus::{CoreId, CoreState, FiredEvent, Machine, MemoryMap, Progress, SystemBus};
    use cpu_api::null::{NullCpu, Observed, Op};
    use cpu_api::{Bus, Cpu};
    use std::cell::RefCell;
    use std::rc::Rc;

    const HZ: u64 = 400_000_000;

    fn expiries(log: &Log) -> usize {
        model_lines(log)
            .iter()
            .filter(|l| l.as_str() == EXPIRED_LINE)
            .count()
    }

    /// The IVTMR edges the core would latch since the last poll.
    fn ivtmr_rose(b: &mut SystemBus) -> bool {
        b.poll_irq().is_some_and(|l| l.rose & Ivg::IVTMR.bit() != 0)
    }

    /// The OS's FreeRTOS tick set-up as observed (`0x8c03d934`): power the timer, prescale 1, a
    /// count and period of one millisecond of CCLK, then PWR | EN | AUTORLD.
    fn os_tick_setup(b: &mut SystemBus, period: u32) {
        w32(b, TCNTL, TCNTL_PWR);
        w32(b, TSCALE, 0);
        w32(b, TCOUNT, period);
        w32(b, TPERIOD, period);
        w32(b, TCNTL, TCNTL_PWR | TCNTL_EN | TCNTL_AUTORLD);
    }

    #[test]
    fn os_tick_is_one_millisecond_and_reloads() {
        let (mut b, log) = bus();
        add(&mut b, CoreTimer::new(HZ));
        b.reset_devices();
        assert_eq!(r32(&mut b, TCNTL), 0, "reset value (PRM Figure 5-2)");
        os_tick_setup(&mut b, 400_000);
        assert_eq!(r32(&mut b, TPERIOD), 400_000);
        run_events(&mut b, 500_000);
        assert_eq!(r32(&mut b, TCOUNT), 200_000, "one decrement per CCLK");
        assert_eq!(r32(&mut b, TCNTL) & TCNTL_INT, 0);
        run_events(&mut b, 999_999);
        assert_eq!(expiries(&log), 0);
        assert!(!ivtmr_rose(&mut b));
        run_events(&mut b, 1_000_000);
        assert_eq!(expiries(&log), 1);
        assert!(ivtmr_rose(&mut b), "IVTMR requested at zero");
        assert_eq!(
            b.irq_lines() & Ivg::IVTMR.bit(),
            0,
            "a pulse (edge-sensitive)"
        );
        assert_eq!(r32(&mut b, TCNTL), 0xf, "INT set");
        assert_eq!(r32(&mut b, TCOUNT), 400_000, "reloaded from TPERIOD");
        run_events(&mut b, 10_250_000);
        assert_eq!(expiries(&log), 9);
        assert_eq!(r32(&mut b, TCOUNT), 300_000);
    }

    #[test]
    fn auto_reload_does_not_drift() {
        // 7 cycles at 300 MHz is 23.3 ns: the k-th expiry is on cycle 7k exactly.
        let hz = 300_000_000;
        let (mut b, log) = bus();
        add(&mut b, CoreTimer::new(hz));
        b.reset_devices();
        os_tick_setup(&mut b, 7);
        let mut seen = 0;
        for k in 1..=1000u64 {
            let t = cycles_to_ns_ceil(7 * k, hz);
            run_events(&mut b, t - 1);
            seen += expiries(&log);
            assert_eq!(seen as u64, k - 1, "before expiry {k}");
            run_events(&mut b, t);
            seen += expiries(&log);
            assert_eq!(seen as u64, k, "at expiry {k}");
        }
    }

    #[test]
    fn one_shot_stops_and_int_clears_by_writing_zero() {
        let (mut b, log) = bus();
        add(&mut b, CoreTimer::new(HZ));
        b.reset_devices();
        w32(&mut b, TCNTL, TCNTL_PWR);
        w32(&mut b, TPERIOD, 1000);
        assert_eq!(r32(&mut b, TCOUNT), 1000, "TPERIOD writes pass to TCOUNT");
        w32(&mut b, TCNTL, TCNTL_PWR | TCNTL_EN);
        run_events(&mut b, 2_499);
        assert_eq!(expiries(&log), 0);
        run_events(&mut b, 2_500);
        assert_eq!(expiries(&log), 1);
        assert!(ivtmr_rose(&mut b));
        run_events(&mut b, 1_000_000);
        assert_eq!(expiries(&log), 0, "stopped after one expiry");
        assert_eq!(r32(&mut b, TCOUNT), 0);
        assert_eq!(r32(&mut b, TCNTL), TCNTL_PWR | TCNTL_EN | TCNTL_INT);
        // writing 1 to INT is not a clear (not W1C, PRM p. 5-3)
        w32(&mut b, TCNTL, TCNTL_PWR | TCNTL_INT);
        assert_eq!(r32(&mut b, TCNTL), TCNTL_PWR | TCNTL_INT);
        w32(&mut b, TCNTL, TCNTL_PWR);
        assert_eq!(r32(&mut b, TCNTL), TCNTL_PWR, "writing 0 clears INT");
    }

    #[test]
    fn tscale_divides_the_clock() {
        let (mut b, log) = bus();
        add(&mut b, CoreTimer::new(HZ));
        b.reset_devices();
        w32(&mut b, TCNTL, TCNTL_PWR);
        w32(&mut b, TSCALE, 0x101);
        assert_eq!(r32(&mut b, TSCALE), 1, "SCALE is bits 7:0 (Table 5-6)");
        w32(&mut b, TPERIOD, 1000);
        w32(&mut b, TCNTL, TCNTL_PWR | TCNTL_EN | TCNTL_AUTORLD);
        run_events(&mut b, 2_500);
        assert_eq!(r32(&mut b, TCOUNT), 500, "TSCALE 1: every second CCLK");
        run_events(&mut b, 4_999);
        assert_eq!(expiries(&log), 0);
        run_events(&mut b, 5_000);
        assert_eq!(expiries(&log), 1);
        run_events(&mut b, 10_000);
        assert_eq!(expiries(&log), 1);
    }

    #[test]
    fn tcount_overwrite_sets_a_different_first_period() {
        // PRM p. 5-5: write TPERIOD first, then overwrite TCOUNT
        let (mut b, log) = bus();
        add(&mut b, CoreTimer::new(HZ));
        b.reset_devices();
        w32(&mut b, TCNTL, TCNTL_PWR);
        w32(&mut b, TPERIOD, 1000);
        w32(&mut b, TCOUNT, 250);
        w32(&mut b, TCNTL, TCNTL_PWR | TCNTL_EN | TCNTL_AUTORLD);
        run_events(&mut b, 624);
        assert_eq!(expiries(&log), 0);
        run_events(&mut b, 625);
        assert_eq!(expiries(&log), 1, "first period 250 cycles");
        run_events(&mut b, 3_124);
        assert_eq!(expiries(&log), 0);
        run_events(&mut b, 3_125);
        assert_eq!(expiries(&log), 1, "then TPERIOD");
    }

    #[test]
    fn writes_ignored_while_running_and_disable_holds() {
        let (mut b, log) = bus();
        add(&mut b, CoreTimer::new(HZ));
        b.reset_devices();
        os_tick_setup(&mut b, 1000);
        run_events(&mut b, 1_000);
        w32(&mut b, TPERIOD, 5);
        w32(&mut b, TCOUNT, 5);
        assert_eq!(
            r32(&mut b, TPERIOD),
            1000,
            "TPERIOD write ignored while running"
        );
        assert_eq!(
            r32(&mut b, TCOUNT),
            600,
            "TCOUNT write ignored while running"
        );
        // clearing EN holds the count; nothing expires while held
        w32(&mut b, TCNTL, TCNTL_PWR | TCNTL_AUTORLD);
        run_events(&mut b, 100_000);
        assert_eq!(r32(&mut b, TCOUNT), 600);
        assert_eq!(expiries(&log), 0);
        // resuming counts the remaining 600 cycles
        w32(&mut b, TCNTL, TCNTL_PWR | TCNTL_EN | TCNTL_AUTORLD);
        run_events(&mut b, 101_499);
        assert_eq!(expiries(&log), 0);
        run_events(&mut b, 101_500);
        assert_eq!(expiries(&log), 1);
        // EN without PWR does not count (PRM: EN is meaningful only with PWR)
        w32(&mut b, TCNTL, TCNTL_EN | TCNTL_AUTORLD);
        let held = r32(&mut b, TCOUNT);
        run_events(&mut b, 200_000);
        assert_eq!(r32(&mut b, TCOUNT), held);
        assert_eq!(expiries(&log), 0);
    }

    #[test]
    fn zero_period_reload_stops() {
        let (mut b, log) = bus();
        add(&mut b, CoreTimer::new(HZ));
        b.reset_devices();
        w32(&mut b, TCNTL, TCNTL_PWR);
        w32(&mut b, TCOUNT, 4);
        w32(&mut b, TCNTL, TCNTL_PWR | TCNTL_EN | TCNTL_AUTORLD);
        run_events(&mut b, 1_000_000);
        assert_eq!(expiries(&log), 1, "TPERIOD 0: one expiry, then stopped");
        assert_eq!(r32(&mut b, TCOUNT), 0);
    }

    #[test]
    fn snapshot_mid_count_resumes_identically() {
        let build = || {
            let (mut b, log) = bus();
            add(&mut b, CoreTimer::new(HZ));
            b.reset_devices();
            (b, log)
        };
        let (mut a, alog) = build();
        os_tick_setup(&mut a, 400);
        run_events(&mut a, 2_345);
        let _ = expiries(&alog);
        let mut s = Vec::new();
        a.snapshot(&mut s).unwrap();
        let (mut c, clog) = build();
        c.restore(&mut s.as_slice()).unwrap();
        for t in [2_400, 3_000, 7_777, 50_001] {
            run_events(&mut a, t);
            run_events(&mut c, t);
            assert_eq!(r32(&mut a, TCOUNT), r32(&mut c, TCOUNT), "at {t}");
            assert_eq!(expiries(&alog), expiries(&clog), "at {t}");
        }
    }

    /// The tick wakes an idle core inside `bus::Machine`: the core idles, time skips to each
    /// expiry, the core takes IVG6 there, and the expiries fall every `N` cycles exactly.
    #[test]
    fn tick_wakes_an_idle_core_in_the_machine() {
        const N: u64 = 4_000; // 10 us at 400 MHz, ten 1 us quanta
        let mut bus = SystemBus::new(CoreId(0), MemoryMap::bf703_with_ddr(0x1000));
        bus.add_device(Box::new(CoreTimer::new(HZ))).unwrap();
        let w = |addr, value| Op::Write {
            addr,
            width: Width::B4,
            value,
        };
        let mut s = vec![
            Op::Imask(1 << 6),
            Op::Rti,
            w(TCNTL, 1),
            w(TSCALE, 0),
            w(TCOUNT, N),
            w(TPERIOD, N),
            w(TCNTL, 7),
        ];
        let top = s.len();
        s.extend([
            Op::Idle,
            Op::Rti,
            Op::Read {
                addr: TCOUNT,
                width: Width::B4,
            },
            Op::Jump(top),
        ]);
        let mut cpu = NullCpu::new(s);
        cpu.reset(0);
        let mut m = Machine::new(1_000);
        m.add_core(Box::new(cpu), bus, HZ);
        m.reset_devices();
        let fired: Rc<RefCell<Vec<u64>>> = Rc::default();
        let f = fired.clone();
        m.set_event_hook(Some(Box::new(move |e: &FiredEvent| {
            f.borrow_mut().push(e.time)
        })));
        let mut skips = 0;
        while m.now_ns() < 200_500 {
            match m.run_quantum() {
                Progress::TimeSkipped { .. } => skips += 1,
                Progress::Ran => {}
                p => panic!("{p:?}"),
            }
        }
        assert!(
            skips >= 20,
            "the idle core sleeps; time skips to each tick ({skips})"
        );
        assert_eq!(m.core_state(CoreId(0)), CoreState::Idle);
        let times = fired.borrow().clone();
        assert_eq!(times.len(), 20, "{times:?}");
        let anchor = ns_to_cycles_floor(times[0], HZ) - N;
        for (k, &t) in times.iter().enumerate() {
            assert_eq!(
                t,
                cycles_to_ns_ceil(anchor + (k as u64 + 1) * N, HZ),
                "tick {k}"
            );
        }
        let cpu = m.cpu(CoreId(0)).as_any().downcast_ref::<NullCpu>().unwrap();
        let irqs = cpu
            .observed()
            .iter()
            .filter(|o| matches!(o, Observed::Irq { level: 6, .. }))
            .count();
        assert_eq!(irqs, 20, "IVG6 taken once per tick");
        assert!(
            cpu.instructions() < 7 + 20 * 4 + 4,
            "no polling: {} instructions",
            cpu.instructions()
        );
        for o in cpu.observed() {
            if let Observed::Read { value, .. } = o {
                assert!(
                    *value <= N && *value > N - 10,
                    "count just after the reload: {value}"
                );
            }
        }
    }
}
