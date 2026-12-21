//! RCU0, the reset control unit: the boot mode the straps latched, the software vector the boot
//! ROM jumps through, the message and boot-code registers that survive a warm reset, and the
//! system reset the firmware triggers (directly, or through a SEC fault such as the watchdog).
//!
//! HRM: chapter 35, "Reset Control Unit (RCU)", reviewed against the HRM (Rev 1.0). Addresses,
//! Table A-48 (PDF p. 2165): `RCU0_CTL` `0x20000000`, `RCU0_STAT` `0x04`, `CRCTL` `0x08`,
//! `CRSTAT` `0x0c`, `SIDIS` `0x10`, `SISTAT` `0x14`, `SVECT_LCK` `0x18`, `BCODE` `0x1c`, `SVECT0`
//! `0x20`, `SVECT1` `0x24` (reads `SVECT0`, below), `MSG` `0x60` with `MSG_SET`
//! `0x64` / `MSG_CLR` `0x68`, `REVID` `0x70`. `CTL`, Table 35-9 (p. 1856–1857): bit 0 SYSRST,
//! bit 1 RSTOUTASRT, bit 2 RSTOUTDSRT (all R0/W), bit 8 SRSTREQEN (SYSCLK-domain reset sources
//! such as the SEC may reset the system), bit 9 CRSTREQEN, bit 31 LOCK. `STAT`, Table 35-16
//! (p. 1866–1867): bit 0 HWRST, bit 1 HBRST, bit 2 SSRST, bit 3 SWRST (all W1C), bit 5 RSTOUT
//! (read-only), bits 8–11 BMODE, bits 16–18 error bits (W1C); its reset row is HWRST | RSTOUT |
//! BMODE. What a system reset leaves alone: Table 35-4 (p. 1848): `CRCTL.CRn`, `STAT`, `BCODE`
//! (and the RTC); `SIDIS` and `SVECT_LCK` reset on any system reset (their descriptions, p.
//! 1864 and 1870).
//!
//! Behaviour:
//!
//! - `STAT.BMODE` is the configured boot mode (`// observed:` 1, SPI master boot, on the master:
//!   the INIT stage tests `(STAT & 0xf00) == 0x100` to write `SPI2_CLK`, and `0x300` for UART
//!   boot). The power-on cause bits default to none, so
//!   `STAT` reads `0x100` as the reference boot emulator's `mmr_init` has it; the chip's
//!   configuration passes the HRM's power-on cause, HWRST ([`POWER_ON_CAUSE`]), through
//!   [`Rcu::set_power_on_cause`]. A system reset sets its cause bit when it is requested: SSRST
//!   (bit 2) for a SYSCLK-domain source such as the SEC's fault, SWRST (bit 3) for `CTL.SYSRST`
//!   (Table 35-16, p. 1867: the bits are sticky "since the last time a hardware reset occurred").
//!   Bits 0–3 are write-one-to-clear (Table 35-16; the reboot path at `0x8c043304` and the
//!   bootloader's `system_reset` write `STAT = 0xf`). RSTOUT (bit 5) and the error bits 16–18 are
//!   not modelled and read 0; on the OS board's master the bus shows ADDRERR (bit 16) over this
//!   value after a refused read of an RCU0 hole (`bus::AddrErrors`).
//! - `MSG`/`MSG_SET`/`MSG_CLR` hold one register (`// observed:` the routine at `0x08010270` reads
//!   bit 16, C0L1INIT in Table 35-10, and sets it with `MSG_SET = 0x10000`; the reboot clears it
//!   with `MSG_CLR = 0xffffffff`). `MSG_SET` and `MSG_CLR` read 0 (R0/W1S and R0/W1C, Tables
//!   35-11 and 35-12, pp. 1861-1862; a unit reads 0 there; no reference run reads them).
//! - `SVECT0` is storage (`_start` writes `0x11a00000`); the ROM model boots whatever it holds.
//!   `SVECT1` (`0x24`) and the unlisted words after it up to `MSG` read `SVECT0`: a unit's read
//!   pass reads the chain's vector at each of them on both chips, the BF70x having one core and
//!   one vector register (HRM Table 36-2). A write there is stored and not read back (whether
//!   it reaches `SVECT0` on the chip is not measured). With [`Rcu::set_echo`] (the board's
//!   `[strict] rcu_hardware`, on by default) `+0x24` reads instead the value of the RCU's
//!   previous 32-bit read, whichever register that was: a unit's slave, read one word at a
//!   time through its monitor, gave `+0x24` the value of `+0x20`, `+0x00`, `+0x04` and `+0x08`
//!   each time one of them was read just before it (`docs/devices/measured.md`). Measured on
//!   the slave only, and only in that order pattern (a read of another RCU0 register, then
//!   `+0x24`); the master's passes read `+0x20` just before `+0x24`, where both rules agree. The
//!   other words up to `MSG` still read `SVECT0`.
//! - `SISTAT` reads `SIDIS` (an interface disable completes at once).
//! - **System reset**, the RCU's part (the board performs the rest; `docs/board.md`, "Resets").
//!   A request is put on the [`ResetSignal`], an output the board polls between quanta, with
//!   its [`ResetCause`] and time:
//!   - a write of `CTL.SYSRST` (bit 0, Table 35-9, p. 1857: "reset for all system units");
//!   - the SEC's system reset request ([`fault_token`], `sec`'s fault interface), a SYSCLK-domain
//!     source (p. 1850), honoured only while `CTL.SRSTREQEN` (bit 8) is set (Table 35-9,
//!     p. 1856: whether "the SYSCLK domain sources of reset are enabled to do a system reset");
//!     otherwise logged `rcu fault <sid> (no reset)`;
//!   - an input-script event ([`script_token`], scheduled on this device): `reset system` is
//!     the same as `CTL.SYSRST` (SWRST), `reset hardware` and `power cycle` set no bit here (the
//!     board restarts this unit from its power-on state).
//!
//!   What the unit keeps through a system reset ([`Rcu::system_reset`], also its `reset`):
//!   `BCODE` and `STAT` (Table 35-4, p. 1848, both kinds of system reset), `CTL.SRSTREQEN`
//!   ("cleared by a hard reset", Table 35-9, p. 1856, unlike LOCK and CRSTREQEN, "cleared by
//!   hard reset or any system reset event"), `CRCTL` (Table 35-4 keeps `CRCTL.CRn`; Table 35-7
//!   says the opposite, and the model leaves it as it was), and `MSG` (Table 35-4 does not name
//!   it; the definition of a system reset on p. 1847 is "all functional units except the RCU",
//!   and the boot chapter passes flags to the debugger through it). It clears `CRSTAT`, `SIDIS`
//!   and `SVECT_LCK` (their descriptions, pp. 1855, 1864, 1870) and returns `SVECT0` to its
//!   power-on value (HRM p. 36-3: the `SVECTn` "are reset to default values upon a hardware or
//!   system reset event"; the model's power-on value is 0, as the reference runs read it).
//!   The device registers itself with the SEC ([`Rcu::with_sec`]) as the target of its system
//!   reset request.

use crate::script::ResetKind;
use crate::sec;
use bus::{Device, DeviceCtx, DeviceId, MmrRead, MmrWrite, Range};
use cpu_api::snap::{SnapRead, SnapWrite};
use cpu_api::Width;
use std::cell::Cell;
use std::io::{Read, Write};
use std::rc::Rc;

/// `RCU0_CTL`.
pub const CTL: u32 = 0x2000_0000;
/// `RCU0_STAT`.
pub const STAT: u32 = 0x2000_0004;
/// `RCU0_CRCTL`.
pub const CRCTL: u32 = 0x2000_0008;
/// `RCU0_CRSTAT`.
pub const CRSTAT: u32 = 0x2000_000c;
/// `RCU0_SIDIS`.
pub const SIDIS: u32 = 0x2000_0010;
/// `RCU0_SISTAT`.
pub const SISTAT: u32 = 0x2000_0014;
/// `RCU0_SVECT_LCK`.
pub const SVECT_LCK: u32 = 0x2000_0018;
/// `RCU0_BCODE`.
pub const BCODE: u32 = 0x2000_001c;
/// `RCU0_SVECT0`.
pub const SVECT0: u32 = 0x2000_0020;
/// `RCU0_SVECT1` (HRM Table A-48), which the BF70x's one core does not have: it and the words up
/// to `MSG` read `SVECT0`.
pub const SVECT1: u32 = 0x2000_0024;
/// `RCU0_MSG`.
pub const MSG: u32 = 0x2000_0060;
/// `RCU0_MSG_SET`.
pub const MSG_SET: u32 = 0x2000_0064;
/// `RCU0_MSG_CLR`.
pub const MSG_CLR: u32 = 0x2000_0068;
/// The block's span (through `REVID`).
pub const SPAN: u32 = 0x74;
/// `SEC0_FCTL` (the SEC's fault control).
pub const SEC0_FCTL: u32 = sec::FCTL;

/// `CTL.SYSRST` (HRM Table 35-9, R0/W).
pub const CTL_SYSRST: u32 = 1 << 0;
/// `CTL.SRSTREQEN` (HRM Table 35-9): SYSCLK-domain sources (the SEC) may reset the system.
pub const CTL_SRSTREQEN: u32 = 1 << 8;
/// The former name of [`CTL_SRSTREQEN`].
pub const CTL_FAULT_RESET: u32 = CTL_SRSTREQEN;
/// `BCODE.NOMEMINIT` (HRM Table 35-6, p. 1853): the boot ROM does not initialise memory.
pub const BCODE_NOMEMINIT: u32 = 1 << 4;
/// `MSG.C0L1INIT` (HRM Table 35-10, p. 1860).
pub const MSG_C0L1INIT: u32 = 1 << 16;
/// `STAT.HWRST`: a hardware (power-on) reset (HRM Table 35-16).
pub const STAT_HWRST: u32 = 1 << 0;
/// `STAT.SSRST`: a system source (fault) reset (HRM Table 35-16).
pub const STAT_SSRST: u32 = 1 << 2;
/// `STAT.SWRST`: a software reset (HRM Table 35-16).
pub const STAT_SWRST: u32 = 1 << 3;
/// The cause bits a power-on shows (HRM Table 35-16's reset row; RSTOUT is not modelled).
pub const POWER_ON_CAUSE: u32 = STAT_HWRST;
/// `CTL` bits that are R0/W: SYSRST, RSTOUTASRT, RSTOUTDSRT (HRM Table 35-9).
pub const CTL_ACTIONS: u32 = 0x7;
/// SPI master boot, the master's mode.
pub const BMODE_SPI_MASTER: u32 = 1;

const FAULT_TAG: u64 = 0xf << 40;
const SCRIPT_TAG: u64 = 0xe << 40;

/// The token of the SEC's system reset request for the fault of source `sid`.
pub fn fault_token(sid: u32) -> u64 {
    FAULT_TAG | u64::from(sid)
}

/// The event token an input-script reset is scheduled on this device with.
pub fn script_token(kind: ResetKind) -> u64 {
    SCRIPT_TAG
        | match kind {
            ResetKind::System => 0,
            ResetKind::Hardware => 1,
            ResetKind::PowerCycle => 2,
        }
}

/// Whether `token` is a [`script_token`] (a board keeps such events across a reset).
pub fn is_script_token(token: u64) -> bool {
    token & !0xffff_ffff == SCRIPT_TAG
}

/// Why the RCU asked for a reset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResetCause {
    /// The SEC's system reset request for a fault of source `sid` (the watchdog is source 3).
    Fault(u32),
    /// `CTL.SYSRST`.
    Software,
    /// An input-script event.
    Script(ResetKind),
}

impl ResetCause {
    /// What the board does: a system reset, except for the script's hardware reset and power
    /// cycle.
    pub fn kind(self) -> ResetKind {
        match self {
            ResetCause::Script(k) => k,
            _ => ResetKind::System,
        }
    }

    /// The cause as `reset.log` names it.
    pub fn label(self) -> String {
        match self {
            ResetCause::Fault(3) => "watchdog".into(),
            ResetCause::Fault(sid) => format!("fault {sid:x}"),
            ResetCause::Software => "software".into(),
            ResetCause::Script(_) => "script".into(),
        }
    }

    fn code(self) -> (u8, u32) {
        match self {
            ResetCause::Fault(sid) => (0, sid),
            ResetCause::Software => (1, 0),
            ResetCause::Script(ResetKind::System) => (2, 0),
            ResetCause::Script(ResetKind::Hardware) => (3, 0),
            ResetCause::Script(ResetKind::PowerCycle) => (4, 0),
        }
    }

    fn from_code(kind: u8, sid: u32) -> std::io::Result<ResetCause> {
        Ok(match kind {
            0 => ResetCause::Fault(sid),
            1 => ResetCause::Software,
            2 => ResetCause::Script(ResetKind::System),
            3 => ResetCause::Script(ResetKind::Hardware),
            4 => ResetCause::Script(ResetKind::PowerCycle),
            _ => return Err(cpu_api::snap::invalid("rcu: reset cause")),
        })
    }
}

/// A reset the board must perform.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResetRequest {
    /// Why.
    pub cause: ResetCause,
    /// When the RCU asked, ns.
    pub at_ns: u64,
}

/// The board's view of reset requests: an output handle shared with the RCU. The board takes the
/// request between quanta and performs it; nothing reads it back into a device's behaviour.
#[derive(Clone, Debug, Default)]
pub struct ResetSignal(Rc<Cell<Option<ResetRequest>>>);

impl ResetSignal {
    /// A signal with nothing pending.
    pub fn new() -> ResetSignal {
        ResetSignal::default()
    }

    /// The pending request, cleared.
    pub fn take(&self) -> Option<ResetRequest> {
        self.0.take()
    }

    /// The pending request, kept.
    pub fn peek(&self) -> Option<ResetRequest> {
        self.0.get()
    }

    fn set(&self, r: Option<ResetRequest>) {
        self.0.set(r);
    }
}

/// The RCU.
pub struct Rcu {
    bmode: u32,
    ctl: u32,
    cause: u32,
    crctl: u32,
    crstat: u32,
    sidis: u32,
    svect_lck: u32,
    bcode: u32,
    svect0: u32,
    msg: u32,
    signal: ResetSignal,
    /// The SEC this unit takes system reset requests from (wiring).
    sec: Option<DeviceId>,
    /// `+0x24` reads the previous read's value ([`Rcu::set_echo`]): configuration.
    echo: bool,
    /// The value of the last 32-bit read of the RCU's words, with `echo`.
    last: u32,
}

impl Rcu {
    /// An RCU latched in `bmode` (BMODE, 0–15) with no power-on cause bit, signalling resets on
    /// `signal`.
    pub fn new(bmode: u32, signal: ResetSignal) -> Rcu {
        Rcu {
            bmode: bmode & 0xf,
            ctl: 0,
            cause: 0,
            crctl: 0,
            crstat: 0,
            sidis: 0,
            svect_lck: 0,
            bcode: 0,
            svect0: 0,
            msg: 0,
            signal,
            sec: None,
            echo: false,
            last: 0,
        }
    }

    /// `+0x24` reads the value of the RCU's previous 32-bit read, as a unit's slave does
    /// (module doc); off, `SVECT0` (the boards' `[strict] rcu_hardware = false`).
    pub fn set_echo(&mut self, on: bool) {
        self.echo = on;
    }

    /// Take the system reset request of the SEC `sec` (registered at every reset).
    pub fn with_sec(mut self, sec: DeviceId) -> Rcu {
        self.sec = Some(sec);
        self
    }

    /// Set the cause bits a power-on shows (e.g. [`STAT_HWRST`]).
    pub fn set_power_on_cause(&mut self, bits: u32) {
        self.cause = bits & 0xf;
    }

    /// `SVECT0`, where the boot ROM vectors after a reset.
    pub fn svect0(&self) -> u32 {
        self.svect0
    }

    /// `BCODE`.
    pub fn bcode(&self) -> u32 {
        self.bcode
    }

    /// The value of the register word `word`, `None` for a word the backing store serves.
    fn value(&self, word: u32) -> Option<u32> {
        Some(match word {
            CTL => self.ctl,
            STAT => self.stat(),
            CRCTL => self.crctl,
            CRSTAT => self.crstat,
            SIDIS => self.sidis,
            SISTAT => self.sidis,
            SVECT_LCK => self.svect_lck,
            BCODE => self.bcode,
            SVECT0 => self.svect0,
            // `SVECT1` and the words up to `MSG` read `SVECT0` on both of a unit's chips (the
            // read pass): the BF70x has one core and one vector (HRM Table 36-2)
            a if (SVECT1..MSG).contains(&a) => self.svect0,
            MSG => self.msg,
            // HRM Tables 35-11 and 35-12 (pp. 1861-1862): R0/W1C and R0/W1S, reading 0 (a
            // unit reads 0 there, measured.md)
            MSG_SET | MSG_CLR => 0,
            _ => return None,
        })
    }

    /// `STAT` as it reads.
    pub fn stat_value(&self) -> u32 {
        self.stat()
    }

    /// `MSG`.
    pub fn msg(&self) -> u32 {
        self.msg
    }

    /// The registers after a system reset (module doc; HRM Table 35-4 and the register
    /// descriptions): `BCODE`, `STAT`, `CRCTL`, `MSG` and `CTL.SRSTREQEN` kept, the rest to their
    /// power-on values. The pending request is left to the board, which takes it.
    pub fn system_reset(&mut self) {
        self.ctl &= CTL_SRSTREQEN;
        self.crstat = 0;
        self.sidis = 0;
        self.svect_lck = 0;
        self.svect0 = 0;
    }

    fn request(&mut self, ctx: &mut DeviceCtx<'_>, cause: ResetCause) {
        let bit = match cause {
            ResetCause::Fault(_) => STAT_SSRST,
            ResetCause::Software | ResetCause::Script(ResetKind::System) => STAT_SWRST,
            ResetCause::Script(_) => 0,
        };
        self.cause |= bit;
        let what = match cause {
            ResetCause::Script(ResetKind::Hardware) => "rcu hardware reset (script)".to_string(),
            ResetCause::Script(ResetKind::PowerCycle) => "rcu power cycle (script)".to_string(),
            c => format!("rcu system reset ({})", c.label()),
        };
        ctx.log(&what);
        self.signal.set(Some(ResetRequest {
            cause,
            at_ns: ctx.now_ns(),
        }));
    }

    fn stat(&self) -> u32 {
        (self.bmode << 8) | self.cause
    }
}

impl Device for Rcu {
    fn name(&self) -> &str {
        "rcu"
    }

    fn claims(&self) -> Vec<Range> {
        vec![Range::new(CTL, SPAN)]
    }

    fn reset(&mut self, ctx: &mut DeviceCtx<'_>) {
        self.system_reset();
        if let Some(sec) = self.sec {
            ctx.notify(sec, sec::Request::ResetTarget.encode());
        }
    }

    fn read(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, width: Width) -> MmrRead {
        if self.echo {
            // the unit's `+0x24`: the previous read's value (module doc)
            let v = match addr & !3 {
                SVECT1 => self.last,
                a => match self.value(a) {
                    Some(v) => v,
                    None => ctx.backing_u32(a),
                },
            };
            if width == Width::B4 {
                self.last = v;
            }
            return MmrRead::Value((u64::from(v) >> (8 * (addr & 3))) & width.mask());
        }
        match self.value(addr & !3) {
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
            CTL => {
                self.ctl = v & !CTL_ACTIONS;
                if v & CTL_SYSRST != 0 {
                    self.request(ctx, ResetCause::Software);
                }
            }
            STAT => self.cause &= !(v & 0xf),
            CRCTL => self.crctl = v,
            CRSTAT => self.crstat &= !v,
            SIDIS => self.sidis = v,
            SISTAT => {}
            SVECT_LCK => self.svect_lck = v,
            BCODE => self.bcode = v,
            SVECT0 => self.svect0 = v,
            MSG => self.msg = v,
            MSG_SET => self.msg |= v,
            MSG_CLR => self.msg &= !v,
            _ => return MmrWrite::Backing,
        }
        MmrWrite::Handled
    }

    fn notify(&mut self, ctx: &mut DeviceCtx<'_>, _from: DeviceId, token: u64) {
        if token & !0xffff_ffff == FAULT_TAG {
            let sid = token as u32;
            if self.ctl & CTL_SRSTREQEN != 0 {
                self.request(ctx, ResetCause::Fault(sid));
            } else {
                ctx.log_fmt(format_args!("rcu fault {sid:x} (no reset)"));
            }
        }
    }

    fn event(&mut self, ctx: &mut DeviceCtx<'_>, token: u64) {
        if is_script_token(token) {
            let kind = match token as u32 {
                0 => ResetKind::System,
                1 => ResetKind::Hardware,
                _ => ResetKind::PowerCycle,
            };
            self.request(ctx, ResetCause::Script(kind));
        }
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        // `RCU2` adds the last read's value (`echo`), only when there is one
        w.write_all(if self.last != 0 { b"RCU2" } else { b"RCU1" })?;
        for v in [
            self.ctl,
            self.cause,
            self.crctl,
            self.crstat,
            self.sidis,
            self.svect_lck,
            self.bcode,
            self.svect0,
            self.msg,
        ] {
            w.put_u32(v)?;
        }
        match self.signal.peek() {
            None => w.put_u8(0)?,
            Some(r) => {
                w.put_u8(1)?;
                let (kind, sid) = r.cause.code();
                w.put_u8(kind)?;
                w.put_u32(sid)?;
                w.put_u64(r.at_ns)?;
            }
        }
        if self.last != 0 {
            w.put_u32(self.last)?;
        }
        Ok(())
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        let mut tag = [0u8; 4];
        r.read_exact(&mut tag)?;
        if &tag != b"RCU1" && &tag != b"RCU2" {
            return Err(cpu_api::snap::invalid("snapshot: bad rcu tag".to_string()));
        }
        for v in [
            &mut self.ctl,
            &mut self.cause,
            &mut self.crctl,
            &mut self.crstat,
            &mut self.sidis,
            &mut self.svect_lck,
            &mut self.bcode,
            &mut self.svect0,
            &mut self.msg,
        ] {
            *v = r.get_u32()?;
        }
        let pending = if r.get_u8()? != 0 {
            let kind = r.get_u8()?;
            let sid = r.get_u32()?;
            let at_ns = r.get_u64()?;
            Some(ResetRequest {
                cause: ResetCause::from_code(kind, sid)?,
                at_ns,
            })
        } else {
            None
        };
        self.signal.set(pending);
        self.last = if &tag == b"RCU2" { r.get_u32()? } else { 0 };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chip::testing::Poke;
    use crate::testutil::*;

    /// `_start`'s `SVECT0` write, the parity flag of the routine at `0x08010270` (read `MSG` bit
    /// 16, `MSG_SET = 0x10000`), and the reboot sequence up to the watchdog (`MSG_CLR = ~0`,
    /// `BCODE |= 0x10`, `STAT = 0xf`, `BCODE = 0` then `|= 0x10`, `CTL |= 0x100`); then the SEC's
    /// system reset request, gated by `CTL.SRSTREQEN` (HRM Table 35-9), and what a system reset
    /// keeps.
    #[test]
    fn firmware_sequences_and_warm_state() {
        let (mut b, log) = bus();
        let signal = ResetSignal::new();
        let mut rcu = Rcu::new(BMODE_SPI_MASTER, signal.clone());
        rcu.set_power_on_cause(STAT_HWRST);
        let id = add(&mut b, rcu);
        let poke = add(&mut b, Poke(id));
        assert_eq!(r32(&mut b, STAT), 0x101);
        assert_eq!(
            r32(&mut b, STAT) & 0xf00,
            0x100,
            "the INIT stage's SPI-boot test"
        );
        w32(&mut b, SVECT0, 0x11a0_0000);
        // the unit's read pass: SVECT1 and the words up to MSG read SVECT0
        for a in (SVECT1..MSG).step_by(4) {
            assert_eq!(r32(&mut b, a), 0x11a0_0000, "{a:08x}");
        }
        assert_eq!(r32(&mut b, MSG) & MSG_C0L1INIT, 0);
        w32(&mut b, MSG_SET, MSG_C0L1INIT);
        assert_eq!(r32(&mut b, MSG), MSG_C0L1INIT);
        // HRM Tables 35-11 and 35-12: the set and clear ports read 0
        assert_eq!(r32(&mut b, MSG_SET), 0);
        assert_eq!(r32(&mut b, MSG_CLR), 0);
        // the reboot
        w32(&mut b, MSG_CLR, 0xffff_ffff);
        assert_eq!(r32(&mut b, MSG), 0);
        let bc = r32(&mut b, BCODE);
        w32(&mut b, BCODE, bc | BCODE_NOMEMINIT);
        w32(&mut b, STAT, 0xf);
        assert_eq!(r32(&mut b, STAT), 0x100, "W1C causes, BMODE stays");
        w32(&mut b, BCODE, 0);
        let bc = r32(&mut b, BCODE);
        w32(&mut b, BCODE, bc | BCODE_NOMEMINIT);
        w32(&mut b, MSG_SET, 0x8000_0005);
        w32(&mut b, SIDIS, 3);
        assert_eq!(r32(&mut b, SISTAT), 3);
        assert_eq!(signal.peek(), None);
        // the SEC's request without SRSTREQEN does not reset
        b.fire(poke, fault_token(3));
        assert_eq!(model_lines(&log), ["rcu fault 3 (no reset)"]);
        let c = r32(&mut b, CTL);
        w32(&mut b, CTL, c | CTL_SRSTREQEN | 0x8000_0200);
        b.fire(poke, fault_token(3));
        assert_eq!(model_lines(&log), ["rcu system reset (watchdog)"]);
        let req = signal.take().unwrap();
        assert_eq!(req.cause, ResetCause::Fault(3));
        assert_eq!(req.cause.kind(), ResetKind::System);
        // the board performs it: BCODE, STAT, MSG, CTL.SRSTREQEN survive (HRM Table 35-4,
        // Table 35-9); SVECT0 returns to its default (HRM p. 36-3), SIDIS clears
        b.reset_devices();
        assert_eq!(r32(&mut b, BCODE), BCODE_NOMEMINIT);
        assert_eq!(r32(&mut b, SVECT0), 0);
        assert_eq!(r32(&mut b, STAT), 0x100 | STAT_SSRST);
        assert_eq!(r32(&mut b, MSG), 0x8000_0005);
        assert_eq!(
            r32(&mut b, CTL),
            CTL_SRSTREQEN,
            "LOCK and CRSTREQEN cleared"
        );
        assert_eq!(r32(&mut b, SIDIS), 0);
        // a software reset
        w32(&mut b, CTL, CTL_SRSTREQEN | CTL_SYSRST);
        assert_eq!(signal.take().unwrap().cause, ResetCause::Software);
        assert_eq!(model_lines(&log), ["rcu system reset (software)"]);
        assert_eq!(r32(&mut b, STAT), 0x100 | STAT_SSRST | STAT_SWRST, "sticky");
        // snapshot round trip, with a request pending
        b.fire(poke, fault_token(3));
        w32(&mut b, SVECT0, 0x11a0_0000);
        let mut s = Vec::new();
        b.device(id).snapshot(&mut s).unwrap();
        let sig2 = ResetSignal::new();
        let mut r2 = Rcu::new(BMODE_SPI_MASTER, sig2.clone());
        r2.restore(&mut s.as_slice()).unwrap();
        assert_eq!(r2.svect0(), 0x11a0_0000);
        assert_eq!(sig2.peek().map(|r| r.cause), Some(ResetCause::Fault(3)));
        let mut s2 = Vec::new();
        r2.snapshot(&mut s2).unwrap();
        assert_eq!(s, s2);
    }

    /// The input script's events are requests at their time: `reset system` sets SWRST as
    /// `CTL.SYSRST` does; `reset hardware` and `power cycle` set no bit (the board restarts the
    /// unit from power-on). Each survives a snapshot.
    #[test]
    fn script_events_request_resets_at_their_time() {
        let (mut b, log) = bus();
        let signal = ResetSignal::new();
        let id = add(&mut b, Rcu::new(BMODE_SPI_MASTER, signal.clone()));
        for (kind, line, stat) in [
            (ResetKind::System, "rcu system reset (script)", STAT_SWRST),
            (ResetKind::Hardware, "rcu hardware reset (script)", 0),
            (ResetKind::PowerCycle, "rcu power cycle (script)", 0),
        ] {
            w32(&mut b, STAT, 0xf);
            let at = b.timeline().now() + 1000;
            b.timeline_mut()
                .schedule_at(at, bus::CoreId(0), id, script_token(kind));
            run_events(&mut b, at);
            assert_eq!(model_lines(&log), [line]);
            let req = signal.peek().unwrap();
            assert_eq!(req.cause, ResetCause::Script(kind));
            assert_eq!(req.cause.kind(), kind);
            assert_eq!(req.at_ns, b.timeline().now());
            assert_eq!(r32(&mut b, STAT) & 0xf, stat);
            let mut s = Vec::new();
            b.device(id).snapshot(&mut s).unwrap();
            let sig2 = ResetSignal::new();
            Rcu::new(BMODE_SPI_MASTER, sig2.clone())
                .restore(&mut s.as_slice())
                .unwrap();
            assert_eq!(sig2.peek(), Some(req));
            signal.take();
        }
    }

    /// At reset the unit registers itself as the target of the SEC's system reset request.
    #[test]
    fn reset_registers_with_the_sec() {
        let (mut b, _log) = bus();
        let sec = add(&mut b, crate::sec::Sec::new());
        let signal = ResetSignal::new();
        add(
            &mut b,
            Rcu::new(BMODE_SPI_MASTER, signal.clone()).with_sec(sec),
        );
        b.reset_devices();
        w32(&mut b, CTL, CTL_SRSTREQEN);
        w32(&mut b, sec::GCTL, 1);
        w32(&mut b, sec::SCTL0 + 8 * 3, sec::SCTL_SEN | sec::SCTL_FEN);
        w32(&mut b, SEC0_FCTL, sec::FCTL_EN | sec::FCTL_SREN);
        let poke = add(&mut b, Poke(sec));
        b.fire(poke, sec::Request::Raise(3).encode());
        assert_eq!(signal.take().map(|r| r.cause), Some(ResetCause::Fault(3)));
    }

    /// HRM Table 35-9: `RCU_CTL` bits 0 (SYSRST), 1 (RSTOUTASRT) and 2 (RSTOUTDSRT) are R0/W;
    /// bit 8 (SRSTREQEN) and bit 9 (CRSTREQEN) are R/W.
    #[test]
    fn ctl_action_bits_read_zero() {
        let (mut b, _log) = bus();
        let signal = ResetSignal::new();
        add(&mut b, Rcu::new(BMODE_SPI_MASTER, signal.clone()));
        w32(&mut b, CTL, 0x301);
        assert_eq!(signal.take().unwrap().cause, ResetCause::Software);
        assert_eq!(r32(&mut b, CTL), 0x300);
        w32(&mut b, CTL, 0x106);
        assert_eq!(r32(&mut b, CTL), 0x100);
    }

    /// HRM Table 35-4: a system reset keeps `RCU_CRCTL.CRn`, `RCU_STAT` and `RCU_BCODE`; the
    /// `RCU_SVECT_LCK` description has it reset by any system reset event.
    #[test]
    fn system_reset_keeps_crctl_and_clears_svect_lck() {
        let (mut b, _log) = bus();
        add(&mut b, Rcu::new(BMODE_SPI_MASTER, ResetSignal::new()));
        w32(&mut b, CRCTL, 1);
        w32(&mut b, SVECT_LCK, 0x8000_0001);
        w32(&mut b, BCODE, 0x10);
        b.reset_devices();
        assert_eq!(r32(&mut b, CRCTL), 1, "CRCTL.CR0 survives a system reset");
        assert_eq!(r32(&mut b, SVECT_LCK), 0, "SVECT_LCK is reset");
        assert_eq!(r32(&mut b, BCODE), 0x10);
    }

    /// A unit's slave, read word by word through its monitor (2026-12-21): `+0x24` gave the value
    /// of the RCU0 register read just before it, for `+0x20`, `+0x00`, `+0x04` and `+0x08`.
    /// Without the echo (the reference's reading) it reads `SVECT0`. The snapshot keeps the
    /// last value.
    #[test]
    fn plus_24_reads_the_previous_read_as_a_units_slave_did() {
        let (mut b, _log) = bus();
        let mut rcu = Rcu::new(2, ResetSignal::new());
        rcu.set_echo(true);
        rcu.set_power_on_cause(STAT_HWRST);
        let id = add(&mut b, rcu);
        w32(&mut b, SVECT0, 0x11a0_0000);
        w32(&mut b, STAT, 0); // keep the cause bits: STAT is W1C
        let stat = r32(&mut b, STAT);
        assert_ne!(stat, 0);
        for (a, want) in [
            (SVECT0, 0x11a0_0000),
            (CTL, 0),
            (STAT, stat),
            (CRCTL, 0),
            (SVECT0, 0x11a0_0000),
        ] {
            assert_eq!(r32(&mut b, a), want, "{a:08x}");
            assert_eq!(r32(&mut b, SVECT1), want, "+24 after {a:08x}");
        }
        // the other words up to MSG still read SVECT0
        r32(&mut b, CTL);
        assert_eq!(r32(&mut b, SVECT1 + 4), 0x11a0_0000);
        r32(&mut b, STAT);
        let mut v = Vec::new();
        b.device(id).snapshot(&mut v).unwrap();
        assert_eq!(&v[..4], b"RCU2");
        let mut t = Rcu::new(2, ResetSignal::new());
        t.restore(&mut v.as_slice()).unwrap();
        assert_eq!(t.last, stat);
        let mut again = Vec::new();
        t.snapshot(&mut again).unwrap();
        assert_eq!(v, again);
        // the reference's reading
        let (mut b, _log) = bus();
        add(&mut b, Rcu::new(2, ResetSignal::new()));
        w32(&mut b, SVECT0, 0x11a0_0000);
        r32(&mut b, CTL);
        assert_eq!(r32(&mut b, SVECT1), 0x11a0_0000);
    }
}
