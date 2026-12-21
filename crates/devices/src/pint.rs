//! PINT0 and PINT1, the pin interrupt blocks: a latch per pin, masked into one SEC source each.
//!
//! HRM: "Pin Interrupts (PINT)", chapter 20, checked (review D). `PINT<n>` at `0x20041000 + 0x100
//! n` (Tables A-39..A-41, p. 2157f) with `MSK_SET` `0x00`, `MSK_CLR` `0x04`, `REQ` `0x08`, `ASSIGN`
//! `0x0c`, `EDGE_SET` `0x10`, `EDGE_CLR` `0x14`, `INV_SET` `0x18`, `INV_CLR` `0x1c`, `PINSTATE`
//! `0x20`, `LATCH` `0x24`. Sources (Tables 20-2/20-3): PINT0 is SEC source `0x14`, PINT1 `0x15`,
//! PINT2 `0x16`. Access (Tables 20-27..20-37): the `_SET` forms R/W1S, the `_CLR` forms, `LATCH`
//! and `REQ` R/W1C (a one written to `REQ` clears the latch as `LATCH` does), `REQ` reads `LATCH &
//! MSK`, `PINSTATE` (R/NW) the pin state after `INV`; `ASSIGN` resets to `0x00000101` (Figure
//! 20-24): its bytes 0–1 take the block's second port (PINT0 PB, PINT1 PC, PINT2 PA) and bytes 2–3
//! its first (PA, PB, PC), which is the fixed routing below, the port-B halves (PINT0 bits 0–15,
//! PINT1 bits 16–31) included (`// observed:` the slave's `spi_bridge_bfs_send` waits on PB15
//! through PINT0 bit 15). Not modelled: `ASSIGN` writes, and `PINSTATE`'s 0 for a pin with neither
//! driver enabled.
//!
//! Kept as observed: PA2 latches PINT0 bit 18 although its `INEN` is clear (the HRM would see
//! 0 on a pin whose input driver is off; `mmr.log` line 5149917 reads `LATCH` = `0x440000`).
//! With the ports' `PortRules::inen_hardware` (the board's `[strict] port_inen_hardware`) the
//! GPIO gives this model only the pins whose `INEN` is set, 0 for the others, as a unit's read
//! passes show on both chips: its `PINSTATE` has the inputs that read high with `INEN` set and
//! none of the driven outputs (master PA5, PA8, PA13, PC11), where the HRM (p. 20-7) has an
//! output's level too.
//!
//! Behaviour, from the reference boot emulator's source, lines 560–589 (its `[pint]` model):
//!
//! - Pin assignment: PINT0 bits 16–31 are port A's pins 0–15, PINT1 bits 0–15 port C's
//!   (`// observed:` the assignment `board_gpio.c`'s `pint_pins` uses for PA6 and PC5, the
//!   bridge's ready and attention lines; `ASSIGN` itself is stored and not interpreted).
//! - The set/clear aliases of `MSK`, `EDGE` and `INV` read back the one underlying register
//!   (`// observed:` `spi_bridge_bfm_ready_isr` reads `INV_SET` to tell a rise from a fall). `REQ` reads `LATCH & MSK`, `PINSTATE` the assigned pins.
//! - A level pin latches while `(pin ^ INV)` is 1; an edge pin when it turns 1. `LATCH` is
//!   write-one-to-clear.
//! - A request (`LATCH & MSK` non-zero) raises the block's source when it appears, and again
//!   at its `SEC0_END` while it stays (the SEC tells this device when `0x14`/`0x15` retire).
//! - Latches are re-evaluated after every write to a PINT register, after an input pin
//!   changes (the GPIO model tells this device the port's new value) and at the retire.
//!
//! **PINT2 (opt-in with [`Pint::with_pint2`]):** `PINT2` at `0x20041200`, SEC source `0x16`, bits
//! 0–15 port A's pins, bits 16–31 port C's. `// observed:` the OS's pin service at `0x8c044adc`
//! shifts a pin's mask into the upper half only when the PINT and the port pair (PINT0–A, PINT1–B,
//! PINT2–C), so PA7 (the display's TE, set up at `0x8c0c97f4`) and PA15 (the class-D amplifier,
//! `init_amp`) are PINT2 bits 7 and 15; the upper half follows from the pairing. The default
//! [`Pint::new`] keeps the reference's two blocks: the reference had no PINT2, and its logs read
//! `PINT2_LATCH` back as written (`ffffffff` in the `hold` runs, the bootloader's TE set-up), which
//! a modelled PINT2 would not reproduce.

use crate::sec::Request;
use bus::{Device, DeviceCtx, DeviceId, MmrRead, MmrWrite, Range};
use cpu_api::snap::{SnapRead, SnapWrite};
use cpu_api::Width;
use std::io::{Read, Write};

/// PINT0's base; PINT `n` is at `PINT_BASE + 0x100 n`.
pub const PINT_BASE: u32 = 0x2004_1000;
/// Bytes per block.
pub const PINT_STRIDE: u32 = 0x100;
/// The SEC source of PINT0; PINT1 is the next.
pub const PINT0_SID: u32 = 0x14;

/// `MSK_SET`.
pub const MSK_SET: u32 = 0x00;
/// `MSK_CLR`.
pub const MSK_CLR: u32 = 0x04;
/// `REQ`.
pub const REQ: u32 = 0x08;
/// `PINT_ASSIGN`.
pub const ASSIGN: u32 = 0x0c;
/// `EDGE_SET`.
pub const EDGE_SET: u32 = 0x10;
/// `EDGE_CLR`.
pub const EDGE_CLR: u32 = 0x14;
/// `INV_SET`.
pub const INV_SET: u32 = 0x18;
/// `INV_CLR`.
pub const INV_CLR: u32 = 0x1c;
/// `PINSTATE`.
pub const PINSTATE: u32 = 0x20;
/// `LATCH`.
pub const LATCH: u32 = 0x24;

/// The register address of `reg` on PINT `n`.
pub const fn reg(n: u8, reg: u32) -> u32 {
    PINT_BASE + PINT_STRIDE * n as u32 + reg
}

const PORT_VALUE_TAG: u64 = 1 << 48;
const EVAL_FLAG: u64 = 1 << 40;

/// The token the GPIO model notifies this device with: `port`'s `PORT_DATA` value, and whether
/// to re-evaluate the latches now (an input changed) or only remember it (an output changed).
pub fn port_value_token(port: u8, value: u32, eval: bool) -> u64 {
    PORT_VALUE_TAG | (u64::from(port) << 32) | u64::from(value) | if eval { EVAL_FLAG } else { 0 }
}

/// The blocks.
pub struct Pint {
    mask: [u32; 3],
    edge: [u32; 3],
    inv: [u32; 3],
    latch: [u32; 3],
    prev: [u32; 3],
    req: [bool; 3],
    port: [u32; 3],
    sec: DeviceId,
    /// Told when an `INV_SET` write to block `n` carries a bit of `mask`: (n, mask, device, token).
    inv_set_listeners: Vec<(usize, u32, DeviceId, u64)>,
    blocks: usize,
}

impl Pint {
    /// PINT0/1 raising their sources on `sec`.
    pub fn new(sec: DeviceId) -> Pint {
        Pint {
            mask: [0; 3],
            edge: [0; 3],
            inv: [0; 3],
            latch: [0; 3],
            prev: [0; 3],
            req: [false; 3],
            port: [0; 3],
            sec,
            inv_set_listeners: Vec::new(),
            blocks: 2,
        }
    }

    /// PINT0/1/2 (source `0x16` for PINT2).
    pub fn with_pint2(sec: DeviceId) -> Pint {
        Pint {
            blocks: 3,
            ..Pint::new(sec)
        }
    }

    /// Notify `device` with `token` whenever an `INV_SET` write to block `n` carries a bit of
    /// `mask` (the bridge stand-in watches the master arm PA6's falling edge; the
    /// reference's `modelWrite`: `PINT0_INV_SET` with bit 22 calls `brMaybeLow`). Wiring, not
    /// state.
    pub fn add_inv_set_listener(&mut self, n: u8, mask: u32, device: DeviceId, token: u64) {
        self.inv_set_listeners
            .push((usize::from(n), mask, device, token));
    }

    fn pins(&self, n: usize) -> u32 {
        match n {
            // HRM Figure 20-24: bytes 0-1 the second port (PB), bytes 2-3 the first (PA)
            0 => (self.port[1] & 0xffff) | ((self.port[0] & 0xffff) << 16),
            // bytes 0-1 PC, bytes 2-3 PB
            1 => (self.port[2] & 0xffff) | ((self.port[1] & 0xffff) << 16),
            _ => (self.port[0] & 0xffff) | ((self.port[2] & 0xffff) << 16),
        }
    }

    fn eval(&mut self, ctx: &mut DeviceCtx<'_>) {
        for n in 0..self.blocks {
            let act = self.pins(n) ^ self.inv[n];
            self.latch[n] |= (act & !self.edge[n]) | (act & !self.prev[n] & self.edge[n]);
            self.prev[n] = act;
            let req = self.latch[n] & self.mask[n] != 0;
            if req && !self.req[n] {
                ctx.notify(
                    self.sec,
                    Request::RaiseIfNotPending(PINT0_SID + n as u32).encode(),
                );
            }
            self.req[n] = req;
        }
    }
}

impl Device for Pint {
    fn name(&self) -> &str {
        "pint"
    }

    fn claims(&self) -> Vec<Range> {
        vec![Range::new(PINT_BASE, self.blocks as u32 * PINT_STRIDE)]
    }

    fn reset(&mut self, ctx: &mut DeviceCtx<'_>) {
        // HRM Figure 20-24: PINT_ASSIGN resets to 0x00000101 (stored, not interpreted)
        for n in 0..self.blocks {
            ctx.set_backing_u32(reg(n as u8, ASSIGN), 0x101);
        }
    }

    fn read(&mut self, _ctx: &mut DeviceCtx<'_>, addr: u32, _width: Width) -> MmrRead {
        let n = ((addr - PINT_BASE) / PINT_STRIDE) as usize;
        let v = match addr & (PINT_STRIDE - 1) {
            MSK_SET | MSK_CLR => self.mask[n],
            REQ => self.latch[n] & self.mask[n],
            EDGE_SET | EDGE_CLR => self.edge[n],
            INV_SET | INV_CLR => self.inv[n],
            // HRM Table 20-35: the pin state after the INV selection
            PINSTATE => self.pins(n) ^ self.inv[n],
            LATCH => self.latch[n],
            _ => return MmrRead::Backing,
        };
        MmrRead::Value(u64::from(v))
    }

    fn write(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, _width: Width, value: u64) -> MmrWrite {
        let n = ((addr - PINT_BASE) / PINT_STRIDE) as usize;
        let v = value as u32;
        match addr & (PINT_STRIDE - 1) {
            MSK_SET => self.mask[n] |= v,
            MSK_CLR => self.mask[n] &= !v,
            EDGE_SET => self.edge[n] |= v,
            EDGE_CLR => self.edge[n] &= !v,
            INV_SET => {
                self.inv[n] |= v;
                for &(ln, mask, dev, token) in &self.inv_set_listeners {
                    if ln == n && v & mask != 0 {
                        ctx.notify(dev, token);
                    }
                }
            }
            INV_CLR => self.inv[n] &= !v,
            // HRM Tables 20-34/20-36: LATCH and REQ are both W1C on the latch
            LATCH | REQ => self.latch[n] &= !v,
            _ => {}
        }
        self.eval(ctx);
        MmrWrite::Backing
    }

    fn notify(&mut self, ctx: &mut DeviceCtx<'_>, from: DeviceId, token: u64) {
        if token & PORT_VALUE_TAG != 0 {
            let port = ((token >> 32) & 0xff) as usize;
            if port < 3 {
                self.port[port] = token as u32;
            }
            if token & EVAL_FLAG != 0 {
                self.eval(ctx);
            }
        } else if from == self.sec {
            let sid = token as u32;
            if (PINT0_SID..PINT0_SID + self.blocks as u32).contains(&sid) {
                self.req[(sid - PINT0_SID) as usize] = false;
                self.eval(ctx);
            }
        }
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.write_all(b"PINT")?;
        let b = self.blocks;
        for arr in [&self.mask, &self.edge, &self.inv, &self.latch, &self.prev] {
            for &v in &arr[..b] {
                w.put_u32(v)?;
            }
        }
        for &r in &self.req[..b] {
            w.put_u8(u8::from(r))?;
        }
        for &p in &self.port {
            w.put_u32(p)?;
        }
        Ok(())
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        r.expect_tag(b"PINT", "pint")?;
        for arr in [
            &mut self.mask,
            &mut self.edge,
            &mut self.inv,
            &mut self.latch,
            &mut self.prev,
        ] {
            for v in arr[..self.blocks].iter_mut() {
                *v = r.get_u32()?;
            }
        }
        for q in self.req[..self.blocks].iter_mut() {
            *q = r.get_u8()? != 0;
        }
        for p in self.port.iter_mut() {
            *p = r.get_u32()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpio::{self, Gpio, PORT_A};
    use crate::sec::{self, Sec, SCTL_SEN_IEN};
    use crate::testutil::*;

    /// The bridge's ready-line setup as the notes describe it: PA6 is an input, PINT0 bit 22
    /// (PA6) is inverted (so a low pin, "ready", latches), masked in; the SEC source enabled.
    fn setup() -> (bus::SystemBus, Log, DeviceId, usize) {
        let (mut b, log) = bus();
        let mut s = Sec::new();
        s.add_retire_listener(PINT0_SID, DeviceId(2));
        let sec = add(&mut b, s);
        // PA2 (the master strap) is left low here: as a level pin with no INV it would
        // latch PINT0 bit 18 at every evaluation (the real log shows `LATCH` = 0x440000)
        let mut g = Gpio::new([0, 0, 0x20]);
        let l = g.add_label("bridge pa6");
        g.set_pint(DeviceId(2));
        let gpio = add(&mut b, g);
        let pint = add(&mut b, Pint::new(sec));
        assert_eq!(pint, DeviceId(2));
        b.reset_devices();
        w32(&mut b, sec::CCTL0, 1);
        w32(&mut b, sec::GCTL, 1);
        w32(&mut b, sec::SCTL0 + 8 * PINT0_SID, SCTL_SEN_IEN);
        w32(&mut b, gpio::reg(PORT_A, gpio::DIR_CLR), 0x40);
        // the inputs these tests drive, enabled as the firmware enables them (the PINT sees a
        // pin only where its `INEN` is set): PA6, PB15, PC5
        w32(&mut b, gpio::reg(PORT_A, gpio::INEN_SET), 0x40);
        w32(&mut b, gpio::reg(gpio::PORT_B, gpio::INEN_SET), 0x8000);
        w32(&mut b, gpio::reg(gpio::PORT_C, gpio::INEN_SET), 0x20);
        (b, log, gpio, l)
    }

    /// HRM Table 20-36 (`PINT_REQ`, R/W1C): a write of one clears the latch as a `LATCH`
    /// write does; Table 20-35 (`PINT_PINSTATE`): the pin state after `INV`; Figure 20-24
    /// (`PINT_ASSIGN`): resets to `0x00000101`.
    #[test]
    fn req_clears_pinstate_inverts_assign_resets() {
        let (mut b, _log, _gpio, _l) = setup();
        for n in 0..2 {
            assert_eq!(r32(&mut b, reg(n, ASSIGN)), 0x101, "PINT{n}_ASSIGN");
        }
        // PINT1 bit 5 is PC5, held high by the scenario
        assert_eq!(r32(&mut b, reg(1, PINSTATE)), 0x20);
        w32(&mut b, reg(1, EDGE_SET), 0x20);
        w32(&mut b, reg(1, INV_SET), 0x20);
        assert_eq!(r32(&mut b, reg(1, PINSTATE)), 0);
        w32(&mut b, reg(1, LATCH), 0xffff_ffff);
        // INV off again: a rising edge at the latch
        w32(&mut b, reg(1, INV_CLR), 0x20);
        w32(&mut b, reg(1, MSK_SET), 0x20);
        assert_eq!(r32(&mut b, reg(1, REQ)), 0x20);
        w32(&mut b, reg(1, REQ), 0x20);
        assert_eq!(r32(&mut b, reg(1, REQ)), 0);
        assert_eq!(r32(&mut b, reg(1, LATCH)), 0);
    }

    /// The reference's `modelWrite`: a `PINT0_INV_SET` that includes PA6's bit tells the bridge the
    /// master armed the falling edge; `INV_CLR` and other bits do not.
    #[test]
    fn inv_set_notifies_its_listener() {
        let (mut b, log) = bus();
        let sec = add(&mut b, Sec::new());
        let rec = add(&mut b, Recorder);
        let mut p = Pint::new(sec);
        p.add_inv_set_listener(0, 0x40_0000, rec, 0x4b52_0004);
        add(&mut b, p);
        w32(&mut b, reg(0, INV_SET), 0x80);
        w32(&mut b, reg(0, INV_CLR), 0x40_0000);
        assert_eq!(model_lines(&log), Vec::<String>::new());
        w32(&mut b, reg(0, INV_SET), 0x40_0080);
        assert_eq!(model_lines(&log), ["notified 4b520004"]);
    }

    #[test]
    fn level_latch_mask_and_aliases() {
        let (mut b, log, gpio, l) = setup();
        w32(&mut b, reg(0, INV_SET), 0x40_0000);
        w32(&mut b, reg(0, LATCH), 0xffff_ffff);
        assert_eq!(model_lines(&log), Vec::<String>::new());
        // PA6 low and inverted: the latch is set at once, no request until masked in;
        // PINSTATE shows the inverted state (HRM Table 20-35; the reference's raw pins gave 0)
        assert_eq!(r32(&mut b, reg(0, PINSTATE)), 0x40_0000);
        w32(&mut b, reg(0, LATCH), 0xffff_ffff);
        assert_eq!(r32(&mut b, reg(0, LATCH)), 0x40_0000);
        assert_eq!(r32(&mut b, reg(0, REQ)), 0);
        w32(&mut b, reg(0, MSK_SET), 0x40_0000);
        assert_eq!(model_lines(&log), ["sec raise 14"]);
        assert_eq!(r32(&mut b, reg(0, REQ)), 0x40_0000);
        assert_eq!(
            r32(&mut b, reg(0, MSK_CLR)),
            0x40_0000,
            "alias reads the register"
        );
        assert_eq!(r32(&mut b, reg(0, INV_CLR)), 0x40_0000);
        // the ISR: clear the mask and the latch, retire
        w32(&mut b, reg(0, MSK_CLR), 0x40_0000);
        w32(&mut b, reg(0, LATCH), 0x40_0000);
        w32(&mut b, sec::END, PINT0_SID);
        assert_eq!(model_lines(&log), Vec::<String>::new());
        // a level pin that stays active re-latches at once
        assert_eq!(r32(&mut b, reg(0, LATCH)), 0x40_0000);
        // arm the rise: INV_CLR, mask in; PA6 goes high (slave consumed), latch, request
        w32(&mut b, reg(0, INV_CLR), 0x40_0000);
        w32(&mut b, reg(0, LATCH), 0x40_0000);
        w32(&mut b, reg(0, MSK_SET), 0x40_0000);
        assert_eq!(model_lines(&log), Vec::<String>::new());
        b.fire(gpio, Gpio::input_token(PORT_A, 0x40, true, l));
        assert_eq!(model_lines(&log), ["bridge pa6 high", "sec raise 14"]);
        // retired while the request stays: raised again
        w32(&mut b, sec::END, PINT0_SID);
        assert_eq!(model_lines(&log), ["sec raise 14"]);
    }

    /// The PINT sees every pin's level without `PortRules::inen_hardware` (the reference's: PA2,
    /// the master strap, an input with `INEN` clear, latches PINT0 bit 18); with it, the default, only where
    /// the port's `INEN` enables the input, as a unit's read passes show (master port A: PA6 high
    /// with `INEN` set in `PINSTATE`, the driven outputs and PA2 not). Enabling a high pin's
    /// input latches it as a level.
    #[test]
    fn pins_whose_input_is_off_read_zero_with_inen_hardware() {
        for hw in [false, true] {
            let (mut b, _log) = bus();
            let sec = add(&mut b, Sec::new());
            let mut g = Gpio::new([0x44, 0, 0]);
            g.set_pint(DeviceId(2));
            g.set_rules(gpio::PortRules {
                inen_hardware: hw,
                ..gpio::PortRules::REFERENCE_COMPATIBLE
            });
            add(&mut b, g);
            assert_eq!(add(&mut b, Pint::new(sec)), DeviceId(2));
            b.reset_devices();
            w32(&mut b, gpio::reg(PORT_A, gpio::DIR), 0xa128);
            w32(&mut b, gpio::reg(PORT_A, gpio::DATA_SET), 0x2120);
            w32(&mut b, gpio::reg(PORT_A, gpio::INEN), 0x80);
            w32(&mut b, reg(0, LATCH), 0xffff_ffff);
            let (state, latch) = (r32(&mut b, reg(0, PINSTATE)), r32(&mut b, reg(0, LATCH)));
            if hw {
                assert_eq!((state, latch), (0, 0));
                w32(&mut b, gpio::reg(PORT_A, gpio::INEN_SET), 0x40);
                assert_eq!(r32(&mut b, reg(0, PINSTATE)), 0x40_0000);
                assert_eq!(r32(&mut b, reg(0, LATCH)), 0x40_0000);
                w32(&mut b, gpio::reg(PORT_A, gpio::INEN_CLR), 0x40);
                assert_eq!(r32(&mut b, reg(0, PINSTATE)), 0);
            } else {
                assert_eq!(state, 0x2164_0000);
                assert_eq!(latch, 0x2164_0000);
            }
        }
    }

    /// The OS's TE set-up (at `0x8c0c97f4`, through the pin service at `0x8c044adc`, as the
    /// bootloader's run shows it on PINT2: `INV_CLR`, `EDGE_SET`, `LATCH` cleared, `MSK_SET`
    /// bit 7): a rising PA7 latches PINT2 bit 7 and raises SID 0x16; the ISR's clear and `SEC0_END`
    /// re-arm it.
    #[test]
    fn pint2_takes_the_display_te_on_pa7() {
        let (mut b, log) = bus();
        let mut s = Sec::new();
        s.add_retire_listener(PINT0_SID + 2, DeviceId(2));
        let sec = add(&mut b, s);
        let mut g = Gpio::new([0; 3]);
        g.set_pint(DeviceId(2));
        let gpio = add(&mut b, g);
        let pint = add(&mut b, Pint::with_pint2(sec));
        b.reset_devices();
        w32(&mut b, sec::CCTL0, 1);
        w32(&mut b, sec::GCTL, 1);
        w32(&mut b, sec::SCTL0 + 8 * (PINT0_SID + 2), SCTL_SEN_IEN);
        w32(&mut b, reg(2, INV_CLR), 0x80);
        w32(&mut b, reg(2, EDGE_SET), 0x80);
        w32(&mut b, reg(2, LATCH), 0xffff_ffff);
        w32(&mut b, reg(2, MSK_SET), 0x80);
        // PA7's input enabled, as on the unit (its master reads port A's `INEN` as 0xc0, PA6 and
        // PA7): the PINT sees only enabled inputs
        w32(&mut b, gpio::reg(PORT_A, gpio::INEN_SET), 0x80);
        assert_eq!(r32(&mut b, reg(2, LATCH)), 0);
        assert_eq!(model_lines(&log), Vec::<String>::new());
        let te = |high| Gpio::quiet_input_token(PORT_A, 0x80, high);
        b.fire(gpio, te(true));
        assert_eq!(model_lines(&log), ["sec raise 16"]);
        assert_eq!(r32(&mut b, reg(2, REQ)), 0x80);
        assert_eq!(r32(&mut b, reg(2, PINSTATE)), 0x80);
        b.fire(gpio, te(false));
        w32(&mut b, reg(2, LATCH), 0x80);
        w32(&mut b, sec::END, PINT0_SID + 2);
        assert_eq!(model_lines(&log), Vec::<String>::new(), "edge: no re-raise");
        b.fire(gpio, te(true));
        assert_eq!(model_lines(&log), ["sec raise 16"]);
        // PINT0's upper half sees port A too (unmasked there: no request); the default model
        // stays two blocks
        assert_eq!(r32(&mut b, reg(0, REQ)), 0);
        assert_eq!(Pint::new(sec).claims()[0].len, 2 * PINT_STRIDE);
        let mut s1 = Vec::new();
        b.device(pint).snapshot(&mut s1).unwrap();
        let mut p = Pint::with_pint2(DeviceId(0));
        p.restore(&mut s1.as_slice()).unwrap();
        let mut s2 = Vec::new();
        p.snapshot(&mut s2).unwrap();
        assert_eq!(s1, s2);
    }

    /// HRM Figure 20-24 (`PINT_ASSIGN` reset `0x00000101`): PINT0 bits 0–15 are port B's pins
    /// and PINT1 bits 16–31 port B's too. `// observed:` the slave's bridge
    /// (`spi_bridge_bfs_send`) masks PINT0 bit 15 and waits for PB15 to rise.
    #[test]
    fn port_b_halves_latch() {
        let (mut b, log, gpio, l) = setup();
        w32(&mut b, gpio::reg(gpio::PORT_B, gpio::DIR_CLR), 0x8000);
        for n in 0..2 {
            w32(&mut b, reg(n, EDGE_SET), 0xffff_ffff);
            w32(&mut b, reg(n, LATCH), 0xffff_ffff);
        }
        w32(&mut b, reg(0, MSK_SET), 0x8000);
        assert_eq!(model_lines(&log), Vec::<String>::new());
        b.fire(gpio, Gpio::input_token(gpio::PORT_B, 0x8000, true, l));
        assert!(model_lines(&log).contains(&"sec raise 14".to_string()));
        assert_eq!(r32(&mut b, reg(0, LATCH)), 0x8000, "PINT0 bit 15 is PB15");
        assert_eq!(
            r32(&mut b, reg(1, LATCH)),
            0x8000_0000,
            "PINT1 bit 31 is PB15"
        );
        assert_eq!(r32(&mut b, reg(0, PINSTATE)) & 0x8000, 0x8000);
    }

    #[test]
    fn edge_latch_only_on_the_rise() {
        let (mut b, log, gpio, l) = setup();
        w32(&mut b, reg(0, EDGE_SET), 0x40_0000);
        w32(&mut b, reg(0, LATCH), 0xffff_ffff);
        w32(&mut b, reg(0, MSK_SET), 0x40_0000);
        assert_eq!(model_lines(&log), Vec::<String>::new());
        b.fire(gpio, Gpio::input_token(PORT_A, 0x40, true, l));
        assert_eq!(model_lines(&log), ["bridge pa6 high", "sec raise 14"]);
        w32(&mut b, reg(0, LATCH), 0x40_0000);
        assert_eq!(
            r32(&mut b, reg(0, LATCH)),
            0,
            "an edge pin does not re-latch while high"
        );
        b.fire(gpio, Gpio::input_token(PORT_A, 0x40, false, l));
        assert_eq!(model_lines(&log), ["bridge pa6 low"]);
        assert_eq!(r32(&mut b, reg(0, EDGE_CLR)), 0x40_0000);
        let mut s = Vec::new();
        b.device(DeviceId(2)).snapshot(&mut s).unwrap();
        let mut p = Pint::new(DeviceId(0));
        p.restore(&mut s.as_slice()).unwrap();
        let mut s2 = Vec::new();
        p.snapshot(&mut s2).unwrap();
        assert_eq!(s, s2);
    }
}
