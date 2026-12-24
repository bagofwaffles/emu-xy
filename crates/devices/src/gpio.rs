//! GPIO ports A, B and C: data, direction, and inputs the board injects.
//!
//! HRM: "General-Purpose Ports (PORT)" chapter 20, checked (review D). Port `p` at
//! `0x20040000 + 0x80 p` (Tables A-45..A-47, p. 2163f), with `PORT_FER` `0x00`, `PORT_FER_SET`
//! `0x04`, `PORT_FER_CLR` `0x08`, `PORT_DATA` `0x0c`, `PORT_DATA_SET` `0x10`, `PORT_DATA_CLR`
//! `0x14`, `PORT_DIR` `0x18`, `PORT_DIR_SET` `0x1c`, `PORT_DIR_CLR` `0x20`, `PORT_INEN` `0x24`,
//! `PORT_INEN_SET` `0x28`, `PORT_INEN_CLR` `0x2c`, `PORT_MUX` `0x30`, `PORT_DATA_TGL` `0x34`,
//! `PORT_POL` `0x38`, `PORT_POL_SET` `0x3c`, `PORT_POL_CLR` `0x40`, `PORT_LOCK` `0x44`,
//! `PORT_TRIG_TGL` `0x48`; every register resets to 0 (Tables 20-8..20-26, p. 837–892). The
//! `_SET` forms are W1S and the `_CLR` forms W1C on the register they name, and each reads that
//! register (`DATA_SET`/`DATA_CLR` read as `DATA` does, Tables 20-9/20-10); `DATA_TGL` reads
//! the output flip-flop, not the input (Table 20-11, p. 847). `POL` and its aliases are one
//! stored register; its input inversion is **not modelled** (the hold run never writes it).
//!
//! Kept as the reference boot emulator has them, against the HRM (`// observed:`, `mmr.log` of
//! `hold_ui3/orig`):
//!
//! - `PORT_DATA` mixes by `DIR` alone; the HRM ("Input Mode", p. 829f; Table 20-8) gives the
//!   pin state only where `INEN` enables the input driver and the flip-flop elsewhere. Line 420
//!   reads port A `DATA` = 4 (the PA2 strap) while PA2's `INEN` is clear and its flip-flop 0.
//! - `PORT_INEN`, `INEN_SET` and `INEN_CLR` are three stored registers, not one: line 338
//!   reads port A `INEN` = 0 after line 238's `INEN_SET` 0x80 (the HRM would give 0x80).
//! - The PINT sees every pin's level, `INEN` or not (`pint.rs`).
//!
//! With [`PortRules::inen_hardware`] (the board's `[strict] port_inen_hardware`) the three are
//! one register, as the HRM (Tables 20-18 to 20-20) and a unit (all three read the same word on
//! every port of both chips, the hardware sweep's read passes) have it, and `INEN` gates the
//! input: `PORT_DATA` reads the pin where `INEN` is set and the flip-flop elsewhere, and the PINT
//! sees a pin's level only where `INEN` is set, 0 elsewhere, as a unit's read passes show on both
//! chips (master port A `DATA` `0x2160` with the latch `0x2120` and `INEN` `0xC0`; its PINTs'
//! `PINSTATE` without the driven outputs PA5, PA8, PA13 and PC11).
//! - `DATA_SET` and `DATA_CLR` read as `DATA` (HRM Tables 20-9, 20-10). A unit reads the output
//!   latch there, as `DATA_TGL`: with [`PortRules::data_set_clr_latch`] (`[strict]
//!   port_data_set_clr_hardware`) the model does too.
//!
//! Behaviour, from the reference's source, lines 276–280 (reads), 338–348 (writes) and 585–589
//! (`setInput`):
//!
//! - `PORT_DATA` reads `(data & dir) | (input & !dir)`: an output pin shows what was driven,
//!   an input pin what the board drives into it. `PORT_DIR` reads the direction.
//! - `DATA`, `DATA_SET`, `DATA_CLR`, `DATA_TGL`, `DIR`, `DIR_SET`, `DIR_CLR` update the model;
//!   every write is also stored, so the other registers (`FER`, `INEN`, `MUX`, ...) read back
//!   what was written.
//! - An **input** changes only when the board injects it (a scheduled event carrying the port,
//!   the bits, the level and a label). A change is logged `<label> high` or `<label> low` in
//!   the reference's words (its bridge model's `bridge pa6` / `bridge attention`), and the PINT
//!   model is told the port's new value so it can re-evaluate its latches.
//!
//! **Function enables:** `PORT_FER`/`FER_SET`/`FER_CLR` are modelled (the function enable hands a
//! pin to its peripheral; `// observed:` the slave's bridge sets PA4's FER while SPI2 owns the pin
//! and clears it after each transfer, `spi_bridge_bfs.cpp`). **Listeners** — the board's inter-core
//! pin mirror (`bridge::PinMirror`), the display panel — are registered with
//! [`Gpio::add_listener`], or by a device registered after the GPIO with a [`subscribe_token`]
//! notification (answered at once with every port's state); after any register write that changes a
//! port's `PORT_DATA` value or FER, each listener is told with a [`pin_token`] ([`Pins`]: port,
//! value, direction, FER; a direction change alone is not reported, so the mirror sees only level
//! changes). Injected input changes are not reported to listeners (the PINT is told, as before).
//! **Pin listeners** ([`Gpio::add_pin_listener`]) are the exception: a peripheral that samples an
//! input pin is told of every level change on its pins, injected or written, and of their FER
//! changes (SPI0's `SPI_RDY` on PA6, wired by `bootloader::install_with`). A device may **drive
//! inputs** by notifying the GPIO with an [`Gpio::input_token`] (logged as an injected input is) or
//! a [`Gpio::quiet_input_token`] (not logged: a periodic line such as the panel's TE). A peripheral
//! whose output on a pin it owns through FER changed has the GPIO **re-tell** the port to its
//! listeners with a [`retell_token`] (SPI2's `SPI_RDY` on PA4, so the pin mirror re-derives the
//! wire). Nothing listens or notifies unless a board wires it.
//!
//! Observed pins (the two-CPU boot and the SPI bridge): PA2 = 1 marks the master;
//! PA6 is the slave's ready line (low = ready); PC5 the slave's attention line; PC11 the
//! master's chip select to the slave; PA8 the display's reset; PA0/PA8 the board revision
//! straps. The scenarios start with port A = `0x4`, port C = `0x20`.

use crate::pint;
use bus::{Device, DeviceCtx, DeviceId, MmrRead, MmrWrite, Range};
use cpu_api::snap::{SnapRead, SnapWrite};
use cpu_api::Width;
use std::io::{Read, Write};

/// Port A's base; port `p` is at `PORT_BASE + 0x80 p`.
pub const PORT_BASE: u32 = 0x2004_0000;
/// Bytes per port.
pub const PORT_STRIDE: u32 = 0x80;
/// Ports A, B, C.
pub const PORTS: usize = 3;

/// `PORT_FER`.
pub const FER: u32 = 0x00;
/// `PORT_FER_SET`.
pub const FER_SET: u32 = 0x04;
/// `PORT_FER_CLR`.
pub const FER_CLR: u32 = 0x08;
/// `PORT_DATA`.
pub const DATA: u32 = 0x0c;
/// `PORT_DATA_SET`.
pub const DATA_SET: u32 = 0x10;
/// `PORT_DATA_CLR`.
pub const DATA_CLR: u32 = 0x14;
/// `PORT_DIR`.
pub const DIR: u32 = 0x18;
/// `PORT_DIR_SET`.
pub const DIR_SET: u32 = 0x1c;
/// `PORT_DIR_CLR`.
pub const DIR_CLR: u32 = 0x20;
/// `PORT_INEN`.
pub const INEN: u32 = 0x24;
/// `PORT_INEN_SET`.
pub const INEN_SET: u32 = 0x28;
/// `PORT_INEN_CLR`.
pub const INEN_CLR: u32 = 0x2c;
/// `PORT_MUX` (two bits per pin, the peripheral function a set FER bit selects; stored).
pub const MUX: u32 = 0x30;
/// `PORT_DATA_TGL`.
pub const DATA_TGL: u32 = 0x34;
/// `PORT_POL`.
pub const POL: u32 = 0x38;
/// `PORT_POL_SET`.
pub const POL_SET: u32 = 0x3c;
/// `PORT_POL_CLR`.
pub const POL_CLR: u32 = 0x40;

/// Port A.
pub const PORT_A: u8 = 0;
/// Port B.
pub const PORT_B: u8 = 1;
/// Port C.
pub const PORT_C: u8 = 2;

/// The register address of `reg` on `port`.
pub const fn reg(port: u8, reg: u32) -> u32 {
    PORT_BASE + PORT_STRIDE * port as u32 + reg
}

/// A port's state as a listener is told it (16 pins each).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pins {
    /// The port.
    pub port: u8,
    /// The pins' levels: driven outputs, injected inputs (what `PORT_DATA` reads, unless
    /// [`PortRules::inen_hardware`] gates it).
    pub value: u32,
    /// `PORT_DIR` (1 = output).
    pub dir: u32,
    /// `PORT_FER` (1 = the pin belongs to its peripheral).
    pub fer: u32,
}

/// The token a listener receives, tagged so it cannot be mistaken for another notification.
pub fn pin_token(p: Pins) -> u64 {
    (0x47 << 56)
        | (u64::from(p.port & 3) << 48)
        | (u64::from(p.fer & 0xffff) << 32)
        | (u64::from(p.dir & 0xffff) << 16)
        | u64::from(p.value & 0xffff)
}

/// The inverse of [`pin_token`], or `None` for another token.
pub fn decode_pin_token(token: u64) -> Option<Pins> {
    if token >> 56 != 0x47 {
        return None;
    }
    Some(Pins {
        port: ((token >> 48) & 3) as u8,
        value: (token & 0xffff) as u32,
        dir: ((token >> 16) & 0xffff) as u32,
        fer: ((token >> 32) & 0xffff) as u32,
    })
}

const SUBSCRIBE_TOKEN: u64 = 0xa << 60;
const RETELL_TOKEN: u64 = 0xb << 60;
const QUIET_FLAG: u64 = 1 << 3;

/// The token a device registered after the GPIO notifies it with to become a listener. The
/// subscription is configuration: re-established by the subscriber's `reset`, not snapshotted.
pub fn subscribe_token() -> u64 {
    SUBSCRIBE_TOKEN
}

/// The token a device notifies the GPIO with to have `port`'s state told again to every listener
/// ([`Gpio::add_listener`]), although no register changed: a peripheral whose output on a pin it
/// owns through FER changed (SPI2's `SPI_RDY` on PA4), so that the pin mirror re-derives the wire's
/// level.
pub fn retell_token(port: u8) -> u64 {
    RETELL_TOKEN | u64::from(port & 3)
}

/// Where the ports follow a unit rather than the reference boot emulator, each on by default
/// ([`PortRules::HARDWARE_TRUE`]; [`PortRules::REFERENCE_COMPATIBLE`] is the reference's; the
/// board's `[strict]` keys, `docs/board.md`). Configuration, not state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PortRules {
    /// `INEN`, `INEN_SET` and `INEN_CLR` are one register: `INEN_SET` sets bits of `INEN`,
    /// `INEN_CLR` clears them, and all three read `INEN` (HRM Tables 20-18 to 20-20; a unit's
    /// read passes). And `INEN` enables the input: `PORT_DATA` reads the pin where it is set and
    /// the output flip-flop elsewhere (HRM "Input Mode", Table 20-8), and the PINT sees the pin
    /// only where it is set (a unit's read passes, both chips). Off: three stored registers, each
    /// reading what it was written, and every pin's level in `PORT_DATA` and the PINT.
    pub inen_hardware: bool,
    /// `DATA_SET` and `DATA_CLR` read the output latch, as `DATA_TGL` does, where a unit's master
    /// and slave read it on every port the read passes covered (an input pin's level shows in
    /// `DATA` only). Off: they read as `DATA` (HRM Tables 20-9, 20-10 and p. 20-45: "reads from
    /// the PORT_DATA, PORT_DATA_SET, and PORT_DATA_CLR registers return the state of the
    /// respective GPIO pins"), as the reference boot emulator has them.
    pub data_set_clr_latch: bool,
}

impl PortRules {
    /// Both rules on: the unit's reading.
    pub const HARDWARE_TRUE: PortRules = PortRules {
        inen_hardware: true,
        data_set_clr_latch: true,
    };
    /// Both rules off: the reference boot emulator's reading.
    pub const REFERENCE_COMPATIBLE: PortRules = PortRules {
        inen_hardware: false,
        data_set_clr_latch: false,
    };
}

impl Default for PortRules {
    /// [`PortRules::HARDWARE_TRUE`].
    fn default() -> Self {
        PortRules::HARDWARE_TRUE
    }
}

/// The ports.
pub struct Gpio {
    data: [u32; PORTS],
    dir: [u32; PORTS],
    input: [u32; PORTS],
    fer: [u32; PORTS],
    labels: Vec<String>,
    pint: Option<DeviceId>,
    /// Told when a `DATA_SET` write sets any of `mask` on `port`: (port, mask, device, token).
    set_listeners: Vec<(usize, u32, DeviceId, u64)>,
    listeners: Vec<DeviceId>,
    /// Told when a pin of `mask` on `port` changes level or FER: (port, mask, device).
    pin_listeners: Vec<(usize, u32, DeviceId)>,
    /// Inputs a chip on the board holds low while the port drives its enable low: (port, the
    /// output, the inputs).
    held_low: Vec<(usize, u32, u32)>,
    rules: PortRules,
}

impl Gpio {
    /// Ports with these input levels (`inputs[p]` is port `p`'s input bits).
    pub fn new(inputs: [u32; PORTS]) -> Gpio {
        Gpio {
            data: [0; PORTS],
            dir: [0; PORTS],
            input: inputs,
            fer: [0; PORTS],
            labels: Vec::new(),
            pint: None,
            set_listeners: Vec::new(),
            listeners: Vec::new(),
            pin_listeners: Vec::new(),
            held_low: Vec::new(),
            rules: PortRules::default(),
        }
    }

    /// The rule set ([`PortRules`]).
    pub fn set_rules(&mut self, rules: PortRules) {
        self.rules = rules;
    }

    /// The inputs `inputs` of `port` read low while the port drives the pin `output` low, whatever
    /// level is injected: a chip whose enable is `output` and that lets its lines go high only
    /// when enabled (the class-D amplifier's interrupt). Wiring, not state.
    pub fn add_held_low(&mut self, port: u8, output: u32, inputs: u32) {
        self.held_low.push((usize::from(port), output, inputs));
    }

    /// Tell `device` of every value or FER change with a [`pin_token`].
    pub fn add_listener(&mut self, device: DeviceId) {
        if !self.listeners.contains(&device) {
            self.listeners.push(device);
        }
    }

    /// Tell `device` with a [`pin_token`] whenever a pin of `mask` on `port` changes level, by a
    /// register write or an injected input, or changes FER: a peripheral that samples an input pin
    /// (SPI0's `SPI_RDY` on PA6). Unlike [`Gpio::add_listener`] it hears input changes, and only
    /// for its pins. Wiring, not state.
    pub fn add_pin_listener(&mut self, port: u8, mask: u32, device: DeviceId) {
        self.pin_listeners.push((usize::from(port), mask, device));
    }

    fn tell_pin_listeners(&self, ctx: &mut DeviceCtx<'_>, port: usize, changed: u32) {
        for &(lp, mask, dev) in &self.pin_listeners {
            if lp == port && changed & mask != 0 {
                ctx.notify(dev, pin_token(self.pins(port)));
            }
        }
    }

    /// `port`'s state.
    pub fn pins(&self, port: usize) -> Pins {
        Pins {
            port: port as u8,
            value: self.value(port),
            dir: self.dir[port],
            fer: self.fer[port],
        }
    }

    /// [`Gpio::input_token`] without the log line, for a peripheral's periodic line.
    pub fn quiet_input_token(port: u8, mask: u32, high: bool) -> u64 {
        Gpio::input_token(port, mask, high, 0) | QUIET_FLAG
    }

    /// The function-enable word of `port`.
    pub fn fer(&self, port: usize) -> u32 {
        self.fer[port]
    }

    fn tell_listeners(&self, ctx: &mut DeviceCtx<'_>, port: usize) {
        for &l in &self.listeners {
            ctx.notify(l, pin_token(self.pins(port)));
        }
    }

    /// Notify `device` with `token` whenever a `DATA_SET` write to `port` carries a bit of
    /// `mask` (the bridge stand-in watches the master release its chip select, PC11; the
    /// reference's `modelWrite`: a port C `DATA_SET` with bit 11 calls `brMaybeLow`). Wiring, not
    /// state.
    pub fn add_set_listener(&mut self, port: u8, mask: u32, device: DeviceId, token: u64) {
        self.set_listeners
            .push((usize::from(port), mask, device, token));
    }

    /// Register the words an input source is logged under (`bridge pa6`), returning the label
    /// index for [`Gpio::input_token`]. Labels are part of the configuration, not the state.
    pub fn add_label(&mut self, label: &str) -> usize {
        self.labels.push(label.to_string());
        self.labels.len() - 1
    }

    /// The PINT device to tell about port value changes.
    pub fn set_pint(&mut self, pint: DeviceId) {
        self.pint = Some(pint);
    }

    /// The event token that drives the input bits `mask` of `port` to `high`, logged under
    /// `label` (from [`Gpio::add_label`]). Schedule it on the timeline for this device, or
    /// fire it directly.
    pub fn input_token(port: u8, mask: u32, high: bool, label: usize) -> u64 {
        u64::from(port & 3)
            | (u64::from(high) << 2)
            | ((label as u64 & 0xffff) << 8)
            | (u64::from(mask) << 32)
    }

    /// The levels of `port`'s pins: driven outputs, injected inputs (what `PORT_DATA` reads,
    /// unless [`PortRules::inen_hardware`] gates it by `INEN`).
    pub fn value(&self, port: usize) -> u32 {
        let driven_low = self.dir[port] & !self.data[port];
        let held = self.held_low.iter().fold(0, |h, &(p, output, inputs)| {
            h | if p == port && driven_low & output != 0 {
                inputs
            } else {
                0
            }
        });
        (self.data[port] & self.dir[port]) | (self.input[port] & !self.dir[port] & !held)
    }

    /// `port`'s `INEN` (the one register of [`PortRules::inen_hardware`]).
    fn inen(&self, ctx: &mut DeviceCtx<'_>, port: usize) -> u32 {
        ctx.backing_u32(reg(port as u8, INEN))
    }

    /// What `PORT_DATA` reads: the pins, or with [`PortRules::inen_hardware`] the pins where
    /// `INEN` is set and the output flip-flop elsewhere (HRM "Input Mode", Table 20-8).
    fn data_read(&self, ctx: &mut DeviceCtx<'_>, port: usize) -> u32 {
        if self.rules.inen_hardware {
            let inen = self.inen(ctx, port);
            (self.value(port) & inen) | (self.data[port] & !inen)
        } else {
            self.value(port)
        }
    }

    /// What the PINT sees of `port`: every pin's level, or with [`PortRules::inen_hardware`]
    /// only where `INEN` enables the input (a unit's read passes).
    fn pint_view(&self, ctx: &mut DeviceCtx<'_>, port: usize) -> u32 {
        if self.rules.inen_hardware {
            self.value(port) & self.inen(ctx, port)
        } else {
            self.value(port)
        }
    }

    fn tell_pint(&self, ctx: &mut DeviceCtx<'_>, port: usize, eval: bool) {
        if let Some(p) = self.pint {
            let v = self.pint_view(ctx, port);
            ctx.notify(p, pint::port_value_token(port as u8, v, eval));
        }
    }

    /// Drive input bits now (the event's body), logging a change under `label`.
    pub fn set_input(
        &mut self,
        ctx: &mut DeviceCtx<'_>,
        port: usize,
        mask: u32,
        high: bool,
        label: &str,
    ) {
        let old = self.input[port];
        let before = self.value(port);
        self.input[port] = if high { old | mask } else { old & !mask };
        if old != self.input[port] {
            ctx.log_fmt(format_args!(
                "{label} {}",
                if high { "high" } else { "low" }
            ));
            self.tell_pint(ctx, port, true);
            self.tell_pin_listeners(ctx, port, before ^ self.value(port));
        }
    }
}

impl Device for Gpio {
    fn name(&self) -> &str {
        "gpio"
    }

    fn claims(&self) -> Vec<Range> {
        vec![Range::new(PORT_BASE, PORT_STRIDE * PORTS as u32)]
    }

    fn reset(&mut self, ctx: &mut DeviceCtx<'_>) {
        for p in 0..PORTS {
            self.tell_pint(ctx, p, false);
        }
    }

    fn read(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, _width: Width) -> MmrRead {
        let p = ((addr - PORT_BASE) / PORT_STRIDE) as usize;
        let v = match addr & (PORT_STRIDE - 1) {
            // HRM Tables 20-8..20-10: DATA, DATA_SET and DATA_CLR read alike.
            // observed: mixed by DIR, ignoring INEN (mmr.log line 420 `r 2004000c/4=4` with
            // PA2's INEN clear; the HRM gives the flip-flop, 0, there)
            // a unit: SET and CLR read the latch, as DATA_TGL (the hardware sweep's read passes)
            DATA_SET | DATA_CLR if self.rules.data_set_clr_latch => self.data[p],
            // with `inen_hardware`: the pins where INEN is set, the flip-flop elsewhere
            DATA | DATA_SET | DATA_CLR => self.data_read(ctx, p),
            // HRM Table 20-11: the output flip-flop, not the input
            DATA_TGL => self.data[p],
            DIR | DIR_SET | DIR_CLR => self.dir[p],
            FER | FER_SET | FER_CLR => self.fer[p],
            POL | POL_SET | POL_CLR => ctx.backing_u32(reg(p as u8, POL)),
            // HRM Tables 20-18..20-20, a unit's read passes: one register
            INEN | INEN_SET | INEN_CLR if self.rules.inen_hardware => {
                ctx.backing_u32(reg(p as u8, INEN))
            }
            // observed: INEN, INEN_SET and INEN_CLR read back what each was written (mmr.log
            // line 338 `r 20040024/4=0` after line 238 `w 20040028/4=80`); the HRM makes them
            // one register (Tables 20-18..20-20)
            _ => return MmrRead::Backing,
        };
        MmrRead::Value(u64::from(v))
    }

    fn write(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, _width: Width, value: u64) -> MmrWrite {
        let p = ((addr - PORT_BASE) / PORT_STRIDE) as usize;
        let v = value as u32;
        let before = self.value(p);
        let fer_before = self.fer[p];
        let pint_before = self.pint_view(ctx, p);
        match addr & (PORT_STRIDE - 1) {
            DATA => self.data[p] = v,
            DATA_SET => {
                self.data[p] |= v;
                for &(lp, mask, dev, token) in &self.set_listeners {
                    if lp == p && v & mask != 0 {
                        ctx.notify(dev, token);
                    }
                }
            }
            DATA_CLR => self.data[p] &= !v,
            DATA_TGL => self.data[p] ^= v,
            DIR => self.dir[p] = v,
            DIR_SET => self.dir[p] |= v,
            DIR_CLR => self.dir[p] &= !v,
            FER => self.fer[p] = v,
            FER_SET => self.fer[p] |= v,
            FER_CLR => self.fer[p] &= !v,
            // HRM Tables 20-24/20-25: W1C/W1S forms of POL, kept at POL's address
            POL_SET => {
                let pol = ctx.backing_u32(reg(p as u8, POL));
                ctx.set_backing_u32(reg(p as u8, POL), pol | v);
            }
            POL_CLR => {
                let pol = ctx.backing_u32(reg(p as u8, POL));
                ctx.set_backing_u32(reg(p as u8, POL), pol & !v);
            }
            INEN | INEN_SET | INEN_CLR if self.rules.inen_hardware => {
                let off = addr & (PORT_STRIDE - 1);
                let inen = self.inen(ctx, p);
                let inen = match off {
                    INEN => v,
                    INEN_SET => inen | v,
                    _ => inen & !v,
                };
                ctx.set_backing_u32(reg(p as u8, INEN), inen);
                // a pin whose input is enabled or disabled changes what the PINT sees
                if self.pint_view(ctx, p) != pint_before {
                    self.tell_pint(ctx, p, true);
                }
                return if off == INEN {
                    MmrWrite::Backing
                } else {
                    MmrWrite::Handled
                };
            }
            _ => {}
        }
        if self.pint_view(ctx, p) != pint_before {
            // an input the write moved through its chip (`add_held_low`) is a pin change
            let moved = (self.value(p) ^ before) & !self.dir[p];
            let held = self
                .held_low
                .iter()
                .any(|&(hp, _, inputs)| hp == p && moved & inputs != 0);
            self.tell_pint(ctx, p, held);
        }
        if self.value(p) != before || self.fer[p] != fer_before {
            self.tell_listeners(ctx, p);
            self.tell_pin_listeners(
                ctx,
                p,
                (self.value(p) ^ before) | (self.fer[p] ^ fer_before),
            );
        }
        MmrWrite::Backing
    }

    fn notify(&mut self, ctx: &mut DeviceCtx<'_>, from: DeviceId, token: u64) {
        if token == SUBSCRIBE_TOKEN {
            self.add_listener(from);
            for p in 0..PORTS {
                ctx.notify(from, pin_token(self.pins(p)));
            }
        } else if token >> 60 == RETELL_TOKEN >> 60 {
            self.tell_listeners(ctx, (token & 3) as usize % PORTS);
        } else if token >> 60 == 0 {
            // Another device drives an input (the bridge stand-in's PA6/PC5): the same
            // token as an event's, so the change is logged and the PINT told in the
            // notifying device's order.
            self.event(ctx, token);
        }
    }

    fn event(&mut self, ctx: &mut DeviceCtx<'_>, token: u64) {
        let port = (token & 3) as usize;
        let high = token & 4 != 0;
        let label = ((token >> 8) & 0xffff) as usize;
        let mask = (token >> 32) as u32;
        if token & QUIET_FLAG != 0 {
            let old = self.input[port];
            let before = self.value(port);
            self.input[port] = if high { old | mask } else { old & !mask };
            if old != self.input[port] {
                self.tell_pint(ctx, port, true);
                self.tell_pin_listeners(ctx, port, before ^ self.value(port));
            }
            return;
        }
        let label = self
            .labels
            .get(label)
            .cloned()
            .unwrap_or_else(|| format!("input{label}"));
        self.set_input(ctx, port, mask, high, &label);
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.write_all(b"GPIO")?;
        for arr in [&self.data, &self.dir, &self.input, &self.fer] {
            for &v in arr {
                w.put_u32(v)?;
            }
        }
        Ok(())
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        r.expect_tag(b"GPIO", "gpio")?;
        for arr in [
            &mut self.data,
            &mut self.dir,
            &mut self.input,
            &mut self.fer,
        ] {
            for v in arr.iter_mut() {
                *v = r.get_u32()?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::*;

    /// Both rules are on unless chosen (the board's `[strict]` port keys, on by default).
    #[test]
    fn the_rules_are_hardware_true_by_default() {
        assert_eq!(PortRules::default(), PortRules::HARDWARE_TRUE);
        assert_eq!(Gpio::new([0; 3]).rules, PortRules::HARDWARE_TRUE);
    }

    /// The reference's `DATA`: outputs and inputs mixed by `DIR` alone, `INEN` not consulted
    /// (`PortRules::REFERENCE_COMPATIBLE`, the replay's).
    #[test]
    fn data_mixes_outputs_and_inputs() {
        let (mut b, log) = bus();
        let mut g = Gpio::new([0x4, 0, 0x20]);
        g.set_rules(PortRules::REFERENCE_COMPATIBLE);
        let l = g.add_label("bridge pa6");
        let gpio = add(&mut b, g);
        // the straps: PA2 reads 1 as an input
        assert_eq!(r32(&mut b, reg(PORT_A, DATA)), 0x4);
        // board_pinmux_master's shape: FER and MUX are stored, DIR_SET makes PC11 an output
        w32(&mut b, reg(PORT_C, 0x00), 0xbd3);
        assert_eq!(r32(&mut b, reg(PORT_C, 0x00)), 0xbd3);
        w32(&mut b, reg(PORT_C, DIR_SET), 0x800);
        w32(&mut b, reg(PORT_C, DATA_SET), 0x800);
        assert_eq!(r32(&mut b, reg(PORT_C, DATA)), 0x820);
        assert_eq!(r32(&mut b, reg(PORT_C, DIR)), 0x800);
        w32(&mut b, reg(PORT_C, DATA_CLR), 0x800);
        assert_eq!(r32(&mut b, reg(PORT_C, DATA)), 0x20);
        w32(&mut b, reg(PORT_C, DATA_TGL), 0x800);
        assert_eq!(r32(&mut b, reg(PORT_C, DATA)), 0x820);
        // an output bit driven while the pin is an input does not show
        w32(&mut b, reg(PORT_A, DATA), 0xff);
        assert_eq!(r32(&mut b, reg(PORT_A, DATA)), 0x4);
        w32(&mut b, reg(PORT_A, DIR), 0x1);
        assert_eq!(r32(&mut b, reg(PORT_A, DATA)), 0x5);
        w32(&mut b, reg(PORT_A, DIR_CLR), 0x1);
        // an injected input: logged under its label, only when it changes
        b.fire(gpio, Gpio::input_token(PORT_A, 0x40, true, l));
        b.fire(gpio, Gpio::input_token(PORT_A, 0x40, true, l));
        assert_eq!(r32(&mut b, reg(PORT_A, DATA)), 0x44);
        b.fire(gpio, Gpio::input_token(PORT_A, 0x40, false, l));
        assert_eq!(r32(&mut b, reg(PORT_A, DATA)), 0x4);
        assert_eq!(model_lines(&log), ["bridge pa6 high", "bridge pa6 low"]);
        let mut s = Vec::new();
        b.device(gpio).snapshot(&mut s).unwrap();
        let mut g2 = Gpio::new([0; 3]);
        g2.restore(&mut s.as_slice()).unwrap();
        assert_eq!(g2.value(2), 0x820);
    }

    /// An input a chip holds low while its enable is driven low (`add_held_low`): low only then,
    /// not while the enable is undriven or high, and the PINT latches the fall as it does an
    /// injected one.
    #[test]
    fn an_input_is_held_low_while_its_chips_enable_is_driven_low() {
        use crate::pint;
        let (mut b, _log) = bus();
        let sec = add(&mut b, crate::sec::Sec::new());
        let mut g = Gpio::new([0x8000, 0, 0]);
        g.add_held_low(PORT_A, 0x800, 0x8000);
        g.set_pint(DeviceId(sec.0 + 2));
        add(&mut b, g);
        add(&mut b, pint::Pint::with_pint2(sec));
        b.reset_devices();
        w32(&mut b, reg(PORT_A, INEN_SET), 0x8000);
        let pa15 = |b: &mut _| r32(b, reg(PORT_A, DATA)) & 0x8000;
        assert_eq!(pa15(&mut b), 0x8000, "the enable undriven");
        w32(&mut b, reg(PORT_A, DIR_SET), 0x800);
        assert_eq!(pa15(&mut b), 0, "driven low");
        w32(&mut b, reg(PORT_A, DATA_SET), 0x800);
        assert_eq!(pa15(&mut b), 0x8000, "driven high");
        // active low, by level: high nothing latches, the fall with the enable does
        w32(&mut b, pint::reg(2, pint::INV_SET), 0x8000);
        w32(&mut b, pint::reg(2, pint::LATCH), 0xffff_ffff);
        assert_eq!(r32(&mut b, pint::reg(2, pint::LATCH)) & 0x8000, 0);
        w32(&mut b, reg(PORT_A, DATA_CLR), 0x800);
        assert_eq!(r32(&mut b, pint::reg(2, pint::LATCH)) & 0x8000, 0x8000);
    }

    /// `INEN`, `INEN_SET`, `INEN_CLR`: three stored registers without `PortRules::inen_hardware`
    /// (the reference's: the hold run reads `INEN` 0 after an `INEN_SET` of 0x80); one register
    /// with it, the default (HRM Tables 20-18 to 20-20, a unit's read passes).
    #[test]
    fn inen_is_three_registers_or_one() {
        for one in [false, true] {
            let (mut b, _log) = bus();
            let mut g = Gpio::new([0; 3]);
            g.set_rules(PortRules {
                inen_hardware: one,
                ..PortRules::REFERENCE_COMPATIBLE
            });
            add(&mut b, g);
            w32(&mut b, reg(PORT_A, INEN), 0x40);
            w32(&mut b, reg(PORT_A, INEN_SET), 0x80);
            w32(&mut b, reg(PORT_B, INEN_SET), 0x400);
            w32(&mut b, reg(PORT_B, INEN_CLR), 0x401);
            let read = |b: &mut bus::SystemBus, p: u8| {
                [INEN, INEN_SET, INEN_CLR].map(|r| r32(b, reg(p, r)))
            };
            if one {
                assert_eq!(read(&mut b, PORT_A), [0xc0; 3]);
                assert_eq!(read(&mut b, PORT_B), [0; 3]);
            } else {
                assert_eq!(read(&mut b, PORT_A), [0x40, 0x80, 0]);
                assert_eq!(read(&mut b, PORT_B), [0, 0x400, 0x401]);
            }
            assert_eq!(read(&mut b, PORT_C), [0; 3], "port C untouched");
        }
    }

    /// `DATA_SET` and `DATA_CLR` read as `DATA` without `PortRules::data_set_clr_latch` (HRM
    /// Tables 20-9, 20-10), the output latch with it, the default: the shape of a unit's master port A in the read
    /// pass (`DATA` 0x2160, `DATA_SET`/`CLR`/`TGL` 0x2120, PA6 an input held high).
    #[test]
    fn data_set_and_clr_read_data_or_the_latch() {
        for latch in [false, true] {
            let (mut b, _log) = bus();
            let mut g = Gpio::new([0x40, 0, 0]);
            g.set_rules(PortRules {
                data_set_clr_latch: latch,
                ..PortRules::REFERENCE_COMPATIBLE
            });
            add(&mut b, g);
            w32(&mut b, reg(PORT_A, DIR), 0xa128);
            w32(&mut b, reg(PORT_A, DATA_SET), 0x2120);
            assert_eq!(r32(&mut b, reg(PORT_A, DATA)), 0x2160);
            assert_eq!(r32(&mut b, reg(PORT_A, DATA_TGL)), 0x2120);
            let want = if latch { 0x2120 } else { 0x2160 };
            assert_eq!(r32(&mut b, reg(PORT_A, DATA_SET)), want, "latch {latch}");
            assert_eq!(r32(&mut b, reg(PORT_A, DATA_CLR)), want, "latch {latch}");
        }
    }

    /// `PORT_DATA` reads every pin's level without `PortRules::inen_hardware` (the reference's: its
    /// hold run reads the PA2 strap with PA2's `INEN` clear); with it, the default, the pin where
    /// `INEN` is set and the output flip-flop elsewhere (HRM "Input Mode", Table 20-8): the shape of a
    /// unit's master ports A and C in the read pass (A: `DATA` 0x2160 with the latch 0x2120,
    /// `DIR` 0xa128, `INEN` 0xc0, PA2 and PA6 high; C: `DATA` 0x820, PC5 high with `INEN` 0x34).
    #[test]
    fn data_reads_the_pin_where_inen_is_set() {
        for hw in [false, true] {
            let (mut b, _log) = bus();
            let mut g = Gpio::new([0x44, 0, 0x20]);
            g.set_rules(PortRules {
                inen_hardware: hw,
                ..PortRules::REFERENCE_COMPATIBLE
            });
            add(&mut b, g);
            w32(&mut b, reg(PORT_A, DIR), 0xa128);
            w32(&mut b, reg(PORT_A, DATA_SET), 0x2120);
            w32(&mut b, reg(PORT_A, INEN), 0xc0);
            w32(&mut b, reg(PORT_C, DATA_SET), 0x800);
            w32(&mut b, reg(PORT_C, DIR_SET), 0x800);
            w32(&mut b, reg(PORT_C, INEN_SET), 0x34);
            let a = r32(&mut b, reg(PORT_A, DATA));
            let c = r32(&mut b, reg(PORT_C, DATA));
            if hw {
                assert_eq!((a, c), (0x2160, 0x820));
                // an input pin's flip-flop shows where INEN is clear, the pin where it is set
                w32(&mut b, reg(PORT_A, DATA_SET), 0x4);
                w32(&mut b, reg(PORT_A, DATA_CLR), 0x40);
                assert_eq!(r32(&mut b, reg(PORT_A, DATA)), 0x2164);
                w32(&mut b, reg(PORT_A, INEN_CLR), 0x40);
                assert_eq!(r32(&mut b, reg(PORT_A, DATA)), 0x2124);
            } else {
                assert_eq!((a, c), (0x2164, 0x820));
            }
        }
    }

    /// The reference's `modelWrite`: a `DATA_SET` that includes a watched bit (the master releasing
    /// its chip select PC11) tells the bridge; other bits and the other write forms do not.
    #[test]
    fn data_set_notifies_its_listener() {
        let (mut b, log) = bus();
        let rec = add(&mut b, Recorder);
        let mut g = Gpio::new([0; 3]);
        g.add_set_listener(PORT_C, 0x800, rec, 0x4b52_0003);
        add(&mut b, g);
        w32(&mut b, reg(PORT_C, DATA_SET), 0x20);
        w32(&mut b, reg(PORT_C, DATA_CLR), 0x800);
        w32(&mut b, reg(PORT_C, DATA_TGL), 0x800);
        assert_eq!(model_lines(&log), Vec::<String>::new());
        w32(&mut b, reg(PORT_C, DATA_SET), 0x820);
        assert_eq!(model_lines(&log), ["notified 4b520003"]);
    }

    /// A pin listener (SPI0 sampling `SPI_RDY` on PA6) hears its pins' injected input changes,
    /// quiet or logged, and their FER changes, and nothing for other pins.
    #[test]
    fn pin_listener_hears_its_input_and_fer() {
        let (mut b, log) = bus();
        let rec = add(&mut b, Recorder);
        let mut g = Gpio::new([0x40, 0, 0]);
        let pa6 = g.add_label("bridge pa6");
        g.add_pin_listener(PORT_A, 0x40, rec);
        let gp = add(&mut b, g);
        let told = |p: Pins| format!("notified {:x}", pin_token(p));
        let pins = |value, fer| Pins {
            port: PORT_A,
            value,
            dir: 0,
            fer,
        };
        // other pins, the same level again, another port: nothing
        b.fire(gp, Gpio::input_token(PORT_A, 0x80, true, pa6));
        b.fire(gp, Gpio::input_token(PORT_A, 0x40, true, pa6));
        w32(&mut b, reg(PORT_A, FER_SET), 0x10);
        b.fire(gp, Gpio::input_token(PORT_C, 0x40, true, pa6));
        assert_eq!(model_lines(&log), ["bridge pa6 high", "bridge pa6 high"]);
        b.fire(gp, Gpio::input_token(PORT_A, 0x40, false, pa6));
        assert_eq!(
            model_lines(&log),
            ["bridge pa6 low".to_string(), told(pins(0x80, 0x10))]
        );
        w32(&mut b, reg(PORT_A, FER_SET), 0x40);
        assert_eq!(model_lines(&log), [told(pins(0x80, 0x50))]);
        b.fire(gp, Gpio::quiet_input_token(PORT_A, 0x40, true));
        assert_eq!(model_lines(&log), [told(pins(0xc0, 0x50))]);
    }

    /// HRM Tables 20-9/20-10 (`PORT_DATA_CLR`/`SET`, p. 841ff): each reads as `PORT_DATA`
    /// does; Table 20-11 (`PORT_DATA_TGL`, p. 847): reads the output flip-flop, not the
    /// input; Tables 20-13/20-14 and 20-16/20-17: the `DIR` and `FER` set/clear aliases read
    /// the register they modify. Under the reference's rules (`DATA` mixed by `DIR` alone), which
    /// these values are.
    #[test]
    fn set_clear_toggle_aliases_read_their_register() {
        let (mut b, _log) = bus();
        let mut g = Gpio::new([0x4, 0, 0]);
        g.set_rules(PortRules::REFERENCE_COMPATIBLE);
        add(&mut b, g);
        w32(&mut b, reg(PORT_A, DATA), 0x30);
        w32(&mut b, reg(PORT_A, DIR_SET), 0x10);
        // PA4 an output driving 1, PA5 an input (its flip-flop 1 does not show), PA2 strapped
        assert_eq!(r32(&mut b, reg(PORT_A, DATA)), 0x14);
        assert_eq!(r32(&mut b, reg(PORT_A, DATA_SET)), 0x14);
        assert_eq!(r32(&mut b, reg(PORT_A, DATA_CLR)), 0x14);
        assert_eq!(r32(&mut b, reg(PORT_A, DATA_TGL)), 0x30);
        w32(&mut b, reg(PORT_A, DIR_SET), 0x1);
        assert_eq!(r32(&mut b, reg(PORT_A, DIR_SET)), 0x11);
        assert_eq!(r32(&mut b, reg(PORT_A, DIR_CLR)), 0x11);
        w32(&mut b, reg(PORT_A, FER_SET), 0x3);
        w32(&mut b, reg(PORT_A, FER_CLR), 0x1);
        assert_eq!(r32(&mut b, reg(PORT_A, FER_SET)), 0x2);
        assert_eq!(r32(&mut b, reg(PORT_A, FER_CLR)), 0x2);
    }

    /// HRM Tables 20-23..20-25 (`PORT_POL`, `POL_SET` R/W1S, `POL_CLR` R/W1C, p. 882ff): one
    /// register under three addresses.
    #[test]
    fn pol_set_and_clear_are_aliases() {
        let (mut b, _log) = bus();
        add(&mut b, Gpio::new([0; 3]));
        w32(&mut b, reg(PORT_B, POL), 0x5);
        w32(&mut b, reg(PORT_B, POL_SET), 0x8);
        w32(&mut b, reg(PORT_B, POL_CLR), 0x1);
        for off in [POL, POL_SET, POL_CLR] {
            assert_eq!(r32(&mut b, reg(PORT_B, off)), 0xc, "offset {off:#x}");
        }
        // another port's POL is separate
        assert_eq!(r32(&mut b, reg(PORT_A, POL)), 0);
    }

    /// A device's re-tell token has every listener told the port's state again although no register
    /// changed (SPI2's `SPI_RDY` output changed on a pin it owns through FER), and only for that
    /// port; pin listeners are not told.
    #[test]
    fn retell_tells_listeners_the_port_again() {
        /// Posts the token its event carries to the GPIO (device 0), as SPI2 does.
        struct Poster;
        impl Device for Poster {
            fn name(&self) -> &str {
                "poster"
            }
            fn claims(&self) -> Vec<Range> {
                Vec::new()
            }
            fn event(&mut self, ctx: &mut DeviceCtx<'_>, token: u64) {
                ctx.notify(DeviceId(0), token);
            }
            fn snapshot(&self, _w: &mut dyn Write) -> std::io::Result<()> {
                Ok(())
            }
            fn restore(&mut self, _r: &mut dyn Read) -> std::io::Result<()> {
                Ok(())
            }
        }
        let (mut b, log) = bus();
        let mut g = Gpio::new([0, 0, 0]);
        g.add_listener(DeviceId(1));
        g.add_pin_listener(PORT_A, 0x10, DeviceId(1));
        assert_eq!(add(&mut b, g), DeviceId(0));
        add(&mut b, crate::testutil::Recorder);
        let poster = add(&mut b, Poster);
        w32(&mut b, reg(PORT_A, FER_SET), 0x10);
        let told = |log: &crate::testutil::Log| {
            model_lines(log)
                .into_iter()
                .filter(|l| l.starts_with("notified"))
                .collect::<Vec<_>>()
        };
        let a = pin_token(Pins {
            port: PORT_A,
            value: 0,
            dir: 0,
            fer: 0x10,
        });
        assert_eq!(told(&log).len(), 2, "listener and pin listener");
        b.fire(poster, retell_token(PORT_A));
        assert_eq!(told(&log), [format!("notified {a:x}")]);
        b.fire(poster, retell_token(PORT_C));
        assert_eq!(told(&log).len(), 1, "port C told, once");
    }
}
