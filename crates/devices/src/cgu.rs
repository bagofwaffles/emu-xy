//! CGU0, the clock generation unit, as a succeed-instantly model: the PLL is always locked and
//! aligned, so every wait the firmware has on it ends at once, and a reprogramming takes effect
//! immediately.
//!
//! HRM: chapter 3, "Clock Generation Unit (CGU)", reviewed against the HRM (Rev 1.0). Addresses
//! and reset values: Table A-3 (PDF p. 2134): `CGU0_CTL` `0x20002000` (reset `0xC00`),
//! `CGU0_PLLCTL` `0x04`, `CGU0_STAT` `0x08` (reset `0x5`), `CGU0_DIV` `0x0c` (reset
//! `0x03084844`), `CGU0_CLKOUTSEL` `0x10`, the timestamp and clock-buffer registers up to
//! `CGU0_REVID` `0x48`. `CTL` fields, Table 3-10 (p. 170–171): bit 0 DF, bits 8–14 MSEL (0 =
//! 128), bit 30 WFI, bit 31 LOCK. `DIV` fields, Table 3-11 (p. 172–174): bits 0–4 CSEL, 5–7
//! S0SEL, 8–12 SYSSEL, 13–15 S1SEL, 16–20 DSEL, 22–28 OSEL, bit 29 ALGN (R0/W), bit 30 UPDT
//! (R/W), bit 31 LOCK; a zero divider is the field's maximum (32, 8 or 128). `STAT` fields,
//! Table 3-16 (p. 182–184): bit 0 PLLEN, bit 1 PLLBP, bit 2 PLOCK, bit 3 CLKSALGN (read-only),
//! error bits 16, 17, 19–21 (W1C). The bootloader's INIT stage getters decode the same fields
//! (`// observed:`) and its `CGU0_DIV` value decodes to CSEL 2,
//! S0SEL 2, SYSSEL 4, S1SEL 1, DSEL 4, OSEL 16 (observed).
//!
//! Behaviour:
//!
//! - `CGU0_STAT` always reads PLLEN | PLOCK (`0x5`), with PLLBP and CLKSALGN clear: the value HRM's
//!   reset value (Table A-3) and the one the reference boot emulator's `read_or`/`read_and` masks
//!   give (`defaults::STATUS_DEFAULTS`), so `init_cgu`'s waits (`// observed:` busy on !PLLEN,
//!   !PLOCK, CLKSALGN, PLLBP) and the OS's `cgu_wait_pll_lock` 8fed6448 (it polls for PLOCK = 1 and
//!   CLKSALGN = 0) end on their first read. Writes to `STAT` change nothing: its W1C error bits are
//!   never set.
//! - `CTL`, `DIV` and the other registers are plain storage in the backing store, so a post-INIT
//!   state (`defaults::install_mmr_init`) and the OS's reconfiguration writes are both accepted as
//!   written; a `DIV` write reads back as written except ALGN, which reads 0 (Table 3-11); UPDT is
//!   stored. No relock delay: `pwr_set_freq` would reprogram only if the PLL were not already at
//!   its target, and the model's answer is the same either way.
//! - [`clocks`] derives the clock tree from a `CTL`/`DIV` pair; a board reads the two registers
//!   from the backing store ([`Cgu::clocks_on`]) to set the other devices' clocks. Nothing here
//!   pushes a new frequency into another device: the timers, UARTs and watchdog take their
//!   clock from their own configuration.

use bus::{Device, DeviceCtx, MmrRead, MmrWrite, Range, SystemBus};
use cpu_api::Width;
use std::io::{Read, Write};

/// `CGU0_CTL`.
pub const CTL: u32 = 0x2000_2000;
/// `CGU0_STAT`.
pub const STAT: u32 = 0x2000_2008;
/// `CGU0_DIV`.
pub const DIV: u32 = 0x2000_200c;
/// The block's span (through `CGU0_REVID`).
pub const SPAN: u32 = 0x4c;

/// `STAT.PLLEN`.
pub const STAT_PLLEN: u32 = 1 << 0;
/// `STAT.PLLBP`.
pub const STAT_PLLBP: u32 = 1 << 1;
/// `STAT.PLOCK`.
pub const STAT_PLOCK: u32 = 1 << 2;
/// `STAT.CLKSALGN`.
pub const STAT_CLKSALGN: u32 = 1 << 3;
/// `DIV.UPDT`.
pub const DIV_UPDT: u32 = 1 << 30;
/// `DIV.ALGN`.
pub const DIV_ALGN: u32 = 1 << 29;
/// Power-on `CGU0_CTL` (HRM Table A-3).
pub const POWER_ON_CTL: u32 = 0xc00;
/// Power-on `CGU0_DIV` (HRM Table A-3).
pub const POWER_ON_DIV: u32 = 0x0308_4844;

/// The crystal the software declares: 25 MHz (observed in the INIT stage; the OS calls
/// `pwr_init(0, 25 MHz)`; the crystal itself is not provable from the binary).
pub const DEFAULT_CLKIN_HZ: u64 = 25_000_000;

/// `CGU0_CTL` from its fields.
pub const fn ctl(msel: u32, df: bool) -> u32 {
    ((msel & 0x7f) << 8) | df as u32
}

/// `CGU0_DIV` from its fields (without `UPDT`).
pub const fn div(csel: u32, s0sel: u32, syssel: u32, s1sel: u32, dsel: u32, osel: u32) -> u32 {
    (csel & 0x1f)
        | ((s0sel & 7) << 5)
        | ((syssel & 0x1f) << 8)
        | ((s1sel & 7) << 13)
        | ((dsel & 0x1f) << 16)
        | ((osel & 0x7f) << 22)
}

/// The clock tree, Hz.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Clocks {
    /// The PLL's VCO.
    pub vco: u64,
    /// The core clock.
    pub cclk: u64,
    /// The system clock.
    pub sysclk: u64,
    /// SCLK0 (the peripheral clock of the timers, UARTs, watchdog).
    pub sclk0: u64,
    /// SCLK1.
    pub sclk1: u64,
    /// The DDR clock.
    pub dclk: u64,
    /// The output clock.
    pub oclk: u64,
}

/// `src` divided by a divider field whose zero value means `max` (HRM Table 3-11).
fn per(src: u64, sel: u32, max: u64) -> u64 {
    match sel {
        0 => src / max,
        d => src / u64::from(d),
    }
}

/// The clocks a `CTL`/`DIV` pair gives at `clkin_hz` (HRM Tables 3-10 and 3-11: MSEL 0 means
/// 128; CSEL, SYSSEL and DSEL 0 mean 32, S0SEL and S1SEL 0 mean 8, OSEL 0 means 128). PLLBP is
/// never set in this model, so the tree is always the PLL's.
pub fn clocks(ctl: u32, div: u32, clkin_hz: u64) -> Clocks {
    let msel = match (ctl >> 8) & 0x7f {
        0 => 128,
        m => u64::from(m),
    };
    let vco = (clkin_hz * msel) >> (ctl & 1);
    let sysclk = per(vco, (div >> 8) & 0x1f, 32);
    Clocks {
        vco,
        cclk: per(vco, div & 0x1f, 32),
        sysclk,
        sclk0: per(sysclk, (div >> 5) & 7, 8),
        sclk1: per(sysclk, (div >> 13) & 7, 8),
        dclk: per(vco, (div >> 16) & 0x1f, 32),
        oclk: per(vco, (div >> 22) & 0x7f, 128),
    }
}

/// The CGU.
#[derive(Clone, Debug)]
pub struct Cgu {
    reset_ctl: Option<u32>,
    reset_div: Option<u32>,
    clkin_hz: u64,
}

impl Default for Cgu {
    fn default() -> Self {
        Cgu::new()
    }
}

impl Cgu {
    /// A CGU whose `CTL`/`DIV` read back whatever the backing store holds (0 or the board's
    /// `mmr_init` state).
    pub fn new() -> Cgu {
        Cgu {
            reset_ctl: None,
            reset_div: None,
            clkin_hz: DEFAULT_CLKIN_HZ,
        }
    }

    /// A CGU that loads `ctl`/`div` into the backing store at reset: a run that starts after
    /// the INIT stage (MSEL 32, DF 0 and the INIT dividers give CCLK 400, SYSCLK 200, SCLK0
    /// 100 MHz) or the boot ROM's own state ([`Cgu::power_on`] for the HRM's reset values).
    pub fn with_reset_state(ctl: u32, div: u32) -> Cgu {
        Cgu {
            reset_ctl: Some(ctl),
            reset_div: Some(div),
            clkin_hz: DEFAULT_CLKIN_HZ,
        }
    }

    /// A CGU that loads the power-on `CTL`/`DIV` at reset (HRM Table A-3).
    pub fn power_on() -> Cgu {
        Cgu::with_reset_state(POWER_ON_CTL, POWER_ON_DIV)
    }

    /// The state the INIT stage leaves (observed), from its fields.
    pub fn post_init() -> Cgu {
        Cgu::with_reset_state(ctl(32, false), div(2, 2, 4, 1, 4, 16))
    }

    /// The crystal.
    pub fn set_clkin_hz(&mut self, hz: u64) {
        self.clkin_hz = hz;
    }

    /// The clocks the registers in `bus`'s backing store give.
    pub fn clocks_on(bus: &SystemBus, clkin_hz: u64) -> Clocks {
        clocks(
            bus.backing(CTL, Width::B4) as u32,
            bus.backing(DIV, Width::B4) as u32,
            clkin_hz,
        )
    }

    /// The crystal this CGU was configured with.
    pub fn clkin_hz(&self) -> u64 {
        self.clkin_hz
    }
}

impl Device for Cgu {
    fn name(&self) -> &str {
        "cgu"
    }

    fn claims(&self) -> Vec<Range> {
        vec![Range::new(CTL, SPAN)]
    }

    fn reset(&mut self, ctx: &mut DeviceCtx<'_>) {
        if let Some(v) = self.reset_ctl {
            ctx.set_backing_u32(CTL, v);
        }
        if let Some(v) = self.reset_div {
            ctx.set_backing_u32(DIV, v);
        }
    }

    fn read(&mut self, _ctx: &mut DeviceCtx<'_>, addr: u32, _width: Width) -> MmrRead {
        if addr & !3 == STAT {
            let v = STAT_PLLEN | STAT_PLOCK;
            MmrRead::Value(u64::from(v >> (8 * (addr & 3))))
        } else {
            MmrRead::Backing
        }
    }

    fn write(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, width: Width, value: u64) -> MmrWrite {
        match addr {
            STAT => MmrWrite::Handled,
            DIV if width == Width::B4 => {
                // ALGN is R0/W (HRM Table 3-11); the new dividers apply at once
                ctx.set_backing_u32(DIV, value as u32 & !DIV_ALGN);
                MmrWrite::Handled
            }
            _ => MmrWrite::Backing,
        }
    }

    fn snapshot(&self, _w: &mut dyn Write) -> std::io::Result<()> {
        Ok(())
    }

    fn restore(&mut self, _r: &mut dyn Read) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chip::testing::poll_until;
    use crate::testutil::*;

    /// The INIT stage's `init_cgu` as the notes describe it (PLL already at MSEL 32, DF 0: only
    /// the dividers with UPDT, then CLKOUTSEL), its lock waits, and the OS's clock check
    /// (`pwr_get_core_freq`/`pwr_get_system_freq` ≥ 375/175 MHz).
    #[test]
    fn init_sequence_and_clock_check() {
        let (mut b, _log) = bus();
        add(&mut b, Cgu::new());
        b.reset_devices();
        w32(&mut b, CTL, ctl(32, false));
        w32(&mut b, DIV, div(2, 2, 4, 1, 4, 16) | DIV_UPDT);
        w32(&mut b, CTL + 0x10, 1); // CLKOUTSEL
        assert_eq!(
            r32(&mut b, DIV),
            div(2, 2, 4, 1, 4, 16) | DIV_UPDT,
            "UPDT is R/W (HRM Table 3-11)"
        );
        assert_eq!(r32(&mut b, CTL + 0x10), 1);
        let c = Cgu::clocks_on(&b, DEFAULT_CLKIN_HZ);
        assert_eq!(c.vco, 800_000_000);
        assert_eq!(c.cclk, 400_000_000);
        assert_eq!(c.sysclk, 200_000_000);
        assert_eq!(c.sclk0, 100_000_000);
        assert_eq!(c.sclk1, 200_000_000);
        assert_eq!(c.dclk, 200_000_000);
        assert_eq!(c.oclk, 50_000_000);
        assert!(c.cclk >= 375_000_000 && c.sysclk >= 175_000_000);
        // the other INIT path: a full reprogramming (DIV without UPDT, then CTL)
        w32(&mut b, DIV, div(2, 2, 4, 1, 4, 16));
        w32(&mut b, CTL, ctl(32, false));
        assert_eq!(Cgu::clocks_on(&b, DEFAULT_CLKIN_HZ).cclk, 400_000_000);
        // MSEL 0 is 128, DF halves
        assert_eq!(
            clocks(ctl(0, true), div(1, 1, 1, 1, 1, 1), 25_000_000).vco,
            1_600_000_000
        );
    }

    /// The OS's `cgu_wait_pll_lock` poll (PLOCK = 1 and CLKSALGN = 0) and `init_cgu`'s waits (PLLEN
    /// = 1, PLOCK = 1, CLKSALGN = 0, PLLBP = 0) end on the first read, whatever was written to
    /// `STAT` before.
    #[test]
    fn lock_polls_terminate() {
        let (mut b, _log) = bus();
        add(&mut b, Cgu::post_init());
        b.reset_devices();
        assert_eq!(r32(&mut b, CTL), ctl(32, false), "the post-INIT state");
        for junk in [0, 0xffff_ffff, STAT_CLKSALGN | STAT_PLLBP] {
            w32(&mut b, STAT, junk);
            let s = poll_until(&mut b, STAT, STAT_PLOCK | STAT_CLKSALGN, STAT_PLOCK, 1);
            assert_eq!(s & (STAT_PLLEN | STAT_PLLBP), STAT_PLLEN);
            assert_eq!(s, 5, "the reference's read_or/read_and value");
        }
    }

    /// HRM Table 3-11: a zero divider selects the field's maximum (CSEL, SYSSEL, DSEL 32;
    /// S0SEL, S1SEL 8; OSEL 128), it does not stop the clock.
    #[test]
    fn zero_divisors_are_the_maximum() {
        let c = clocks(ctl(32, false), 0, 25_000_000);
        assert_eq!(c.vco, 800_000_000);
        assert_eq!(c.cclk, 800_000_000 / 32);
        assert_eq!(c.sysclk, 800_000_000 / 32);
        assert_eq!(c.sclk0, 800_000_000 / 32 / 8);
        assert_eq!(c.sclk1, 800_000_000 / 32 / 8);
        assert_eq!(c.dclk, 800_000_000 / 32);
        assert_eq!(c.oclk, 800_000_000 / 128);
    }

    /// HRM Table 3-11: `DIV.UPDT` (bit 30) is R/W and reads back; `DIV.ALGN` (bit 29) is R0/W,
    /// an action that reads 0.
    #[test]
    fn div_keeps_updt_and_reads_algn_as_zero() {
        let (mut b, _log) = bus();
        add(&mut b, Cgu::new());
        b.reset_devices();
        let d = div(2, 2, 4, 1, 4, 16);
        w32(&mut b, DIV, d | DIV_UPDT | DIV_ALGN);
        assert_eq!(r32(&mut b, DIV), d | DIV_UPDT);
        w32(&mut b, DIV, d);
        assert_eq!(r32(&mut b, DIV), d);
    }

    /// HRM Table A-3: `CGU0_CTL` resets to `0xC00` (MSEL 12, DF 0) and `CGU0_DIV` to
    /// `0x03084844` (CSEL 4, S0SEL 2, SYSSEL 8, S1SEL 2, DSEL 8, OSEL 12); `CGU0_STAT` to `0x5`.
    #[test]
    fn power_on_values() {
        assert_eq!(POWER_ON_CTL, ctl(12, false));
        assert_eq!(POWER_ON_DIV, div(4, 2, 8, 2, 8, 12));
        let (mut b, _log) = bus();
        add(&mut b, Cgu::power_on());
        b.reset_devices();
        assert_eq!(r32(&mut b, CTL), 0xc00);
        assert_eq!(r32(&mut b, DIV), 0x0308_4844);
        assert_eq!(r32(&mut b, STAT), 0x5);
        let c = Cgu::clocks_on(&b, DEFAULT_CLKIN_HZ);
        assert_eq!(
            (c.vco, c.cclk, c.sysclk),
            (300_000_000, 75_000_000, 37_500_000)
        );
    }
}
