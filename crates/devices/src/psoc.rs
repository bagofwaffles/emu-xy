//! The PSoC backplane controller as a serial peer on the master's UART0: keys, knobs and
//! encoders in; the LEDs, the PMIC pass-through, the power state and the battery.
//!
//! It is a [`DmaEndpoint`] on UART0's TX channel (DMA10), like the bootloader subset's
//! [`crate::uart::UartPeer`]: what the Blackfin sends is split into teserial frames
//! ([`crate::teserial`]); replies and unsolicited frames go back through the DMA model into
//! UART0's RX ring (DMA11). Script events ([`crate::script`]) arrive as injections.
//!
//! HRM (the UART/DMA-facing part, reviewed): DMA10/DMA11 are UART0_TXDMA/UART0_RXDMA (Table
//! 19-7, p. 756), the UART's DMA bus 8 bits wide (§UART, p. 1038; Table 19-3, pp. 753–754, says
//! 32 for `PBWID`, and 1-byte `PSIZE` suits either); the peer reads and writes no UART register
//! itself.
//!
//! Protocol, from the firmware (`// observed:` throughout; function names and addresses are the OS
//! image's unless the bootloader is named):
//!
//! | Blackfin sends | This peer | Where it is seen |
//! | --- | --- | --- |
//! | `0x05 {01 04}` greeting | `0x06 {0x40}` (GREETING_ACCEPT) | `psoc_greet` (bootloader), `psoc_send` 8d5b1148 waits up to 100 ms |
//! | `0x01` ping | `0x02`, payload echoed | `init_pmic`'s closing request (the routine at `0x8d4d0f28`), Bootloader host command 1 |
//! | `0x41` key status | `0x41`, the configured 8 bytes | `bootloader_keys_held`: held = byte 3 bit 0 or byte 1 bit 5 |
//! | `0x43 {1, x}` subscribe | starts sending `0x42`/`0x45`; sends the bitmap if a key is held | the OS's routine at `0x8d5b05a4`; Bootloader: "subscribes the sender to the PSoC's unsolicited `0x42` key bitmaps" |
//! | `0x70 {1}` / `0x70 {0}` | opens / closes the PMIC pass-through | the OS's routine at `0x8d4d0f28` (= bootloader `boot_pmic_reg_set_bits`) |
//! | `0x73 {3, reg}` | `0x74 {3, reg, value}` from the PMIC register file | the requester reads payload byte 2 (frame byte 6) |
//! | `0x71 {3, reg, value}` | writes the register | |
//! | `0x33` VBUS status (a request) | `0x33 {0, limit / 10 mA}` (limit [`VBUS_ILIM_10MA`]; reply id assumed) | `power_update_vbus` 8d4d6438 via `serial_request` 8c046332, 100 ms |
//! | `0x34 {status, limit / 10 mA}` | logged, not applied | `power_update_vbus` raises the limit to its 1000 mA target |
//! | `0x30`, `0x36` | `0x31 {power mode}`, `0x37 {battery}` (assumed pairing) | `psoc_send` sends both after the greeting |
//! | `0x40 {0, index, b2, b3}` | LED `index` = `(b2 >> 1) << 8 \| b3`, bit 15 from `b2` bit 0 | `led_set` 8d5b6c8a, 72 LEDs, sent on change |
//! | `0x40 {1}` | all key LEDs off | the bootloader's host commands (`0x40` sub-commands) |
//! | `0x53 {channel, level}`, `0x51 {level, ...}` | recorded | `init_leds` 8d5b6d60; `0x51` brightness |
//! | `0x97 {de ad be ef}` | soft reset: greeting and subscription forgotten | the bootloader's host commands |
//!
//! Unsolicited, from the script (route `0x41`, PSoC node 4 to the Blackfin):
//!
//! - `0x42`: the 72-key bitmap (9 bytes, key `k` is byte `k >> 3` bit `k & 7`). `// observed:`
//!   the OS takes key presses from it: the link's receive hook at `0x8d5b110c` passes id `'B'`
//!   to the key handler at `0x8d5b0f08`, which compares the 0x48 bits with its last state and posts
//!   each change; the bootloader's `psoc_handle_key_bitmap` is the same shape.
//! - `0x45`: three-byte entries `{index, value_hi, value_lo}`. `// observed:` `psoc_poll` 8d5b0884:
//!   indices 1–4 go to `key_event(index − 1, signed value)`, which accumulates the value as a
//!   signed delta (so they are the four encoders); 5 is squared into a level; 6–7 are a pair the OS
//!   compares; 8–13 go to `key_value_event(index − 8, value)` (knobs and other continuous
//!   controls). Key events are therefore `0x42`, not `0x45`.
//! - `0x31 {mode}`: a power-mode request. `// observed:` `psoc_poll` switches on `id − 0x31`:
//!   case 0 is the power mode (0x10 active, 0x12 standby, 0x14 off, 0x16 charge, 0x18 low
//!   battery, 0x20 grace; 0x14 and 0x16 set `system_quit`). The notes' "type 0" is that case.
//! - `0x37 {state, charge %, temperature, current (BE s16, mA), voltage (BE u16, mV)}`, length 7:
//!   `// observed:` `psoc_poll` case 6 asserts the length, state 0 is "battery status:
//!   removed", state 2 charging; the OS's battery screen prints "cell charge", "temp",
//!   "current mA" and the voltage / 1000 from these fields.
//!
//! The **power state machine** and the **battery** are the script's: an event sets the mode or
//! the reading and the peer reports it; nothing changes on its own (no discharge model, no
//! automatic low-battery request). The **PMIC** is a 256-byte register file behind the
//! pass-through, initially the configured values (0 by default); its I2C address and meaning
//! are the PSoC firmware's, not visible from the Blackfin.
//!
//! Outputs for the front end and tests ([`PsocView`]): the 72 LED values, the channel levels,
//! the PMIC registers, the power mode and battery. Outputs only: nothing in them is read back
//! into behaviour.
//!
//! **The OP-1 Field** ([`PsocConfig::op1_field`]; observed in its OS 1.7.6) has the same link
//! with these differences:
//!
//! - `0x42` is 8 bytes for its [`OP1F_KEYS`] keys;
//! - the VBUS status asked with `0x33` comes back as `0x35 {0, limit / 10 mA}` (`0x8c0e362c` warns
//!   of any other id);
//! - `0x4c {}` asks for the USB-C state, `0x4d {0 attached, power, data}`: the answer is the
//!   state the OS assumes without one (`0x8c0e3be8`: `0x12`, `0x21`, a device powered by the host);
//! - `0x40 {2, l0..l13}` is the level of each LED of the bar at the right of the case ([`BAR`] of
//!   them: [`BAR_WHITE`] white, then the red ones), which the OS fills from the first (the sound's
//!   level, the battery's charge). The OP-XY has the same bar and sends `0x40 {2, n}`, the count lit;
//! - `0x40 {6, r, x, g, x, b, x}` is the color of the RGB status LED (`{3, r, g, b}` on the OP-XY).
//!
//! Both are kept in [`PsocOut::leds`], which has no key lights to hold here: the bar from 0, the
//! color at [`OP1F_RGB`].
//!
//! **The PSoC's own bootloader** ([`crate::psoc_boot`], `[psoc]` in the board file). With
//! [`BootBehaviour::None`], the default, the peer is the one above, byte for byte, snapshot
//! included. With any other behaviour:
//!
//! - the bytes from the Blackfin are taken one at a time, so the link can change mode between
//!   two of them;
//! - in the application, `0xEE {}` stops the application (greeting, subscription and PMIC
//!   pass-through forgotten, a partial frame dropped) and starts the bootloader `enter_ms`
//!   later. Until then the PSoC is off the link: every byte is dropped;
//! - the bootloader reads raw bytes and answers each whole packet ([`crate::psoc_boot`]); an
//!   exit restarts the application, which is off the link for `return_ms` and then greets with
//!   `0x05 {}` (route `0x41`), unless `no-greet`;
//! - in the application, a raw exit packet `01 3B 00 00 C4 FF 17` that starts between two
//!   frames is dropped whole (S-07.086) instead of reaching the frame splitter;
//! - with `[psoc] version`, `0x09` is answered `0x0a {sw_version:<v>}` on the request's
//!   reply route (`// observed:` the info request `0x09` and reply `0x0a`,
//!   as the Nordic's);
//! - while the PSoC is not in its running application, script inputs that would send a frame
//!   (keys, controls, power, battery, raw frames) send none; their state is kept.

use crate::dma::{DmaEndpoint, Reply};
use crate::psoc_boot::{
    AppByte, Behaviour as BootBehaviour, BootConfig, BootView, Bootloader, Mode,
    ID_ENTER_BOOTLOADER, ID_GREETING,
};
use crate::script::{Input, Target, SCRIPT_ROUTE};
use crate::teserial::{from_node, swap, Frame, Framer};
use crate::uart::{rx_dma, Rule, DEFAULT_DELAY_CYCLES};
use crate::util::DEFAULT_CCLK_HZ;
use bus::clock::ns_to_cycles_ceil;
use bus::DeviceCtx;
use cpu_api::snap::{SnapRead, SnapWrite};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::rc::Rc;

/// The PSoC's node number (`// observed:` routes `0x14`/`0x41`).
pub const NODE: u8 = 4;
/// Keys on the backplane (`// observed:` 0x48 bits in the OS's key handler at `0x8d5b0f08`).
pub const KEYS: usize = 72;
/// LEDs (`// observed:` `led_set` takes 0..71).
pub const LEDS: usize = 72;
/// Keys on the OP-1 Field (indices 0 to `0x39`).
pub const OP1F_KEYS: usize = 58;
/// LEDs of the bar at the right of the case; on the OP-1 Field their levels are the first entries
/// of [`PsocOut::leds`].
pub const BAR: usize = 14;
/// How many of them, from the first (the lowest), are white; the others are red (confirmed on the
/// device). `// observed:` the OP-XY's backplane gives LEDs 10 to 13 a current setting of their own
/// and blinks them with the status LED's red when the battery is empty.
pub const BAR_WHITE: usize = 10;
/// Where [`PsocOut::leds`] has the RGB status LED's red, green and blue on the OP-1 Field.
pub const OP1F_RGB: usize = BAR;
/// The PMIC pass-through selector the firmware uses.
pub const PMIC_SELECTOR: u8 = 3;
/// The reply id to a PMIC read (assumed: the request id + 1, as 1 → 2, 5 → 6, 9 → 0xa; the OS's
/// `psoc_poll` drops a stray `0x74`, and the waiting requester takes the reply by its slot).
pub const PMIC_READ_REPLY: u8 = 0x74;
/// The input-current limit, in 10 mA, that the `0x33` VBUS-status reply reports (assumed: 500 mA,
/// the USB 2.0 default; the PSoC firmware's real value is not visible from the Blackfin). The OS
/// raises it to its 1000 mA target with `0x34`, which this peer accepts but does not apply, so
/// the reply is a constant and the snapshot format is unchanged.
pub const VBUS_ILIM_10MA: u8 = 50;

/// A battery reading as `0x37` carries it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Battery {
    /// 0 removed, 1 discharging (assumed), 2 charging.
    pub state: u8,
    /// Charge, percent.
    pub charge: u8,
    /// Temperature, °C.
    pub temp_c: i8,
    /// Current, mA (negative: discharging).
    pub current_ma: i16,
    /// Cell voltage, mV.
    pub mv: u16,
}

impl Default for Battery {
    fn default() -> Self {
        Battery {
            state: 1,
            charge: 100,
            temp_c: 25,
            current_ma: -100,
            mv: 4100,
        }
    }
}

impl Battery {
    /// The 7-byte payload.
    pub fn payload(&self) -> [u8; 7] {
        let c = self.current_ma.to_be_bytes();
        let v = self.mv.to_be_bytes();
        [
            self.state,
            self.charge,
            self.temp_c as u8,
            c[0],
            c[1],
            v[0],
            v[1],
        ]
    }

    /// The inverse of [`Battery::payload`].
    pub fn from_payload(p: &[u8]) -> Option<Battery> {
        let p: &[u8; 7] = p.get(..7)?.try_into().ok()?;
        Some(Battery {
            state: p[0],
            charge: p[1],
            temp_c: p[2] as i8,
            current_ma: i16::from_be_bytes([p[3], p[4]]),
            mv: u16::from_be_bytes([p[5], p[6]]),
        })
    }
}

/// What the PSoC shows the outside world.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PsocOut {
    /// The 72 LED values as `led_set` sent them (bit 15: blink); on the OP-1 Field its bar
    /// and status LED ([`BAR`], [`OP1F_RGB`]).
    pub leds: [u16; LEDS],
    /// `0x53` channel levels.
    pub channel_level: [u8; 4],
    /// The last `0x51` payload.
    pub brightness: Vec<u8>,
    /// The last other `0x40` sub-command `{sub, ...}`.
    pub led_other: Vec<u8>,
    /// The PMIC registers.
    pub pmic: [u8; 256],
    /// The power mode last reported.
    pub power_mode: u8,
    /// The battery last reported.
    pub battery: Battery,
    /// Greeted and subscribed.
    pub greeted: bool,
    /// Subscribed to key bitmaps and events.
    pub subscribed: bool,
}

impl Default for PsocOut {
    fn default() -> Self {
        PsocOut {
            leds: [0; LEDS],
            channel_level: [0; 4],
            brightness: Vec::new(),
            led_other: Vec::new(),
            pmic: [0; 256],
            power_mode: 0x10,
            battery: Battery::default(),
            greeted: false,
            subscribed: false,
        }
    }
}

/// The front end's handle on the PSoC's outputs.
#[derive(Clone, Debug, Default)]
pub struct PsocView(Rc<RefCell<PsocOut>>);

impl PsocView {
    /// A copy of the outputs now.
    pub fn get(&self) -> PsocOut {
        self.0.borrow().clone()
    }
}

/// The PSoC's configuration.
#[derive(Clone, Debug)]
pub struct PsocConfig {
    /// The backplane is the OP-1 Field's (the module doc has the differences).
    pub op1_field: bool,
    /// Reply delay, core cycles.
    pub delay_cycles: u64,
    /// The `0x41` answer.
    pub key_status: [u8; 8],
    /// The PMIC registers at power-on.
    pub pmic: [u8; 256],
    /// The power mode at power-on.
    pub power_mode: u8,
    /// The battery at power-on.
    pub battery: Battery,
    /// Send `0x42`/`0x45` only after a `0x43 {1, ...}` subscription.
    pub require_subscription: bool,
    /// Extra fixed replies by request id (as the bootloader subset's rules).
    pub rules: BTreeMap<u8, Rule>,
    /// Candidate CRC-8 table addresses.
    pub crc_table_addrs: Vec<u32>,
    /// The CRC's input whitening ([`crate::teserial::Framer::set_whiten`]; 0: none).
    pub crc_whiten: u8,
    /// Compute the check byte ([`crate::teserial::Framer::set_computed`], `[os] crc = "s06"`)
    /// instead of reading a table; the two keys above are then unused.
    pub crc_computed: bool,
    /// Drop a received frame whose check byte is wrong (`[strict] peer_crc`,
    /// [`crate::teserial::Framer::set_check`]).
    pub crc_check: bool,
    /// The PSoC's own bootloader (`[psoc]`; [`BootBehaviour::None`] by default).
    pub boot: BootConfig,
    /// The core clock the reply delays count in (for the delays given in ns).
    pub cclk_hz: u64,
}

impl Default for PsocConfig {
    fn default() -> Self {
        PsocConfig {
            op1_field: false,
            delay_cycles: DEFAULT_DELAY_CYCLES,
            key_status: [0; 8],
            pmic: [0; 256],
            power_mode: 0x10,
            battery: Battery::default(),
            require_subscription: true,
            rules: BTreeMap::new(),
            crc_table_addrs: vec![
                crate::teserial::BOOTLOADER_CRC_TABLE,
                crate::teserial::OS_CRC_TABLE,
            ],
            crc_whiten: 0,
            crc_computed: false,
            crc_check: false,
            boot: BootConfig::default(),
            cclk_hz: DEFAULT_CCLK_HZ,
        }
    }
}

/// The PSoC peer.
pub struct PsocPeer {
    cfg: PsocConfig,
    framer: Framer,
    greeted: bool,
    subscribed: bool,
    pmic_open: bool,
    keys: [bool; KEYS],
    key_status: [u8; 8],
    power_mode: u8,
    battery: Battery,
    pmic: [u8; 256],
    out: PsocView,
    /// The bootloader (none with [`BootBehaviour::None`]).
    boot: Option<Bootloader>,
}

impl PsocPeer {
    /// A PSoC on UART0.
    pub fn new(cfg: PsocConfig) -> PsocPeer {
        let mut framer = Framer::new(0, rx_dma(0), cfg.delay_cycles);
        framer.set_table_addrs(cfg.crc_table_addrs.clone());
        framer.set_whiten(cfg.crc_whiten);
        framer.set_computed(cfg.crc_computed);
        framer.set_check(cfg.crc_check);
        let boot =
            (cfg.boot.behaviour != BootBehaviour::None).then(|| Bootloader::new(cfg.boot.clone()));
        let p = PsocPeer {
            boot,
            framer,
            greeted: false,
            subscribed: false,
            pmic_open: false,
            keys: [false; KEYS],
            key_status: cfg.key_status,
            power_mode: cfg.power_mode,
            battery: cfg.battery,
            pmic: cfg.pmic,
            out: PsocView::default(),
            cfg,
        };
        p.publish();
        p
    }

    /// The outputs.
    pub fn view(&self) -> PsocView {
        self.out.clone()
    }

    /// The bootloader's observation (`psoc.log`, the rows), with a bootloader.
    pub fn boot_view(&self) -> Option<BootView> {
        self.boot.as_ref().map(Bootloader::view)
    }

    /// The application stops or restarts: what it had agreed with the Blackfin is gone.
    fn app_restart(&mut self) {
        self.greeted = false;
        self.subscribed = false;
        self.pmic_open = false;
        self.framer.clear();
    }

    /// A bootloader reply packet, raw on the link.
    fn raw_reply(&self, ctx: &mut DeviceCtx<'_>, bytes: Vec<u8>) -> Reply {
        ctx.log_fmt(format_args!(
            "psoc bootloader reply {:02x} +{}",
            bytes.get(1).copied().unwrap_or(0),
            bytes.len().saturating_sub(7)
        ));
        Reply {
            uart: 0,
            rx_ch: rx_dma(0),
            delay_cycles: self.cfg.delay_cycles,
            bytes,
        }
    }

    /// Whether the application runs now (always, without a bootloader).
    fn app_running(&mut self, ctx: &DeviceCtx<'_>) -> bool {
        match &mut self.boot {
            None => true,
            Some(b) => {
                b.settle(ctx.now_ns());
                !b.restarting() && b.st.mode == Mode::Application
            }
        }
    }

    /// The bytes from the Blackfin, one at a time, with a bootloader.
    fn tx_boot(&mut self, ctx: &mut DeviceCtx<'_>, data: &[u8]) -> Vec<Reply> {
        let mut out = Vec::new();
        for &byte in data {
            let now = ctx.now_ns();
            let boot = self.boot.as_mut().expect("a bootloader");
            boot.settle(now);
            if boot.restarting() {
                boot.drop_byte();
                continue;
            }
            if boot.st.mode == Mode::Bootloader {
                let r = boot.raw_byte(now, byte);
                let greet = boot.greeting_at();
                for p in r.replies {
                    let reply = self.raw_reply(ctx, p);
                    out.push(reply);
                }
                if r.exit {
                    self.app_restart();
                    if let Some(at) = greet {
                        let g = self.framer.reply(ctx, from_node(NODE), ID_GREETING, &[]);
                        out.push(self.later(g, at - now));
                    }
                }
                continue;
            }
            let idle = self.framer.is_idle();
            match boot.app_byte(now, byte, idle) {
                AppByte::Held | AppByte::ExitIgnored => {}
                AppByte::Feed(bytes) => {
                    for f in self.framer.split_checked(ctx, &bytes) {
                        self.on_frame(ctx, &f, &mut out);
                    }
                }
            }
        }
        out
    }

    /// A frame `extra_ns` later than a plain reply.
    fn later(&self, mut r: Reply, extra_ns: u64) -> Reply {
        r.delay_cycles += ns_to_cycles_ceil(extra_ns, self.cfg.cclk_hz);
        r
    }

    /// The application's frames that only a peer with a bootloader handles: `true` if taken.
    fn on_boot_frame(&mut self, ctx: &mut DeviceCtx<'_>, f: &Frame, out: &mut Vec<Reply>) -> bool {
        let Some(boot) = self.boot.as_mut() else {
            return false;
        };
        match f.id {
            ID_ENTER_BOOTLOADER => {
                boot.start(ctx.now_ns());
                self.app_restart();
                ctx.log("psoc 0xee: bootloader");
                true
            }
            0x09 => match boot.cfg.version.clone() {
                Some(v) => {
                    let text = format!("sw_version:{v}");
                    out.push(self.framer.reply(ctx, swap(f.route), 0x0a, text.as_bytes()));
                    true
                }
                None => false,
            },
            _ => false,
        }
    }

    fn publish(&self) {
        let mut o = self.out.0.borrow_mut();
        o.pmic = self.pmic;
        o.power_mode = self.power_mode;
        o.battery = self.battery;
        o.greeted = self.greeted;
        o.subscribed = self.subscribed;
    }

    fn bitmap(&self) -> Vec<u8> {
        let keys = if self.cfg.op1_field { OP1F_KEYS } else { KEYS };
        let mut b = vec![0u8; keys.div_ceil(8)];
        for (k, &d) in self.keys[..keys].iter().enumerate() {
            if d {
                b[k >> 3] |= 1 << (k & 7);
            }
        }
        b
    }

    fn may_send_input(&self, ctx: &mut DeviceCtx<'_>, what: &str) -> bool {
        if self.cfg.require_subscription && !self.subscribed {
            ctx.log_fmt(format_args!("psoc {what} dropped (not subscribed)"));
            return false;
        }
        true
    }

    fn unsolicited(&mut self, ctx: &mut DeviceCtx<'_>, id: u8, data: &[u8]) -> Reply {
        self.framer.reply(ctx, from_node(NODE), id, data)
    }

    fn on_frame(&mut self, ctx: &mut DeviceCtx<'_>, f: &Frame, out: &mut Vec<Reply>) {
        if self.boot.is_some() && self.on_boot_frame(ctx, f, out) {
            return;
        }
        let back = swap(f.route);
        let d = &f.data;
        match f.id {
            0x01 => out.push(self.framer.reply(ctx, back, 0x02, d)),
            0x05 => {
                self.greeted = true;
                out.push(self.framer.reply(ctx, back, 0x06, &[0x40]));
            }
            0x30 => out.push(self.framer.reply(ctx, back, 0x31, &[self.power_mode])),
            // observed: `power_update_vbus` 8d4d6438 asks with `serial_request` 8c046332 (100 ms
            // timeout) and reads {status, limit / 10 mA}; status 0 is OK, a limit below its
            // target is raised with `0x34`. Unanswered, the link stays in its request and the
            // OS's deliver path 11a01230 queues the 0x42 key bitmaps to the greeting check.
            // The reply id is assumed (serial_on_message takes a reply by its slot, not id).
            0x33 => {
                let id = if self.cfg.op1_field { 0x35 } else { 0x33 };
                out.push(self.framer.reply(ctx, back, id, &[0, VBUS_ILIM_10MA]));
            }
            0x4c if self.cfg.op1_field => {
                out.push(self.framer.reply(ctx, back, 0x4d, &[0, 0x12, 0x21]));
            }
            // observed: `0x34 {status, limit / 10 mA}` from `power_update_vbus`; no reply read.
            0x34 => ctx.log_fmt(format_args!("psoc vbus ilim {:?}", d)),
            0x36 => {
                let p = self.battery.payload();
                out.push(self.framer.reply(ctx, back, 0x37, &p));
            }
            0x41 => {
                let s = self.key_status;
                out.push(self.framer.reply(ctx, back, 0x41, &s));
            }
            0x43 => {
                self.subscribed = d.first() == Some(&1);
                if self.subscribed && self.keys.iter().any(|&k| k) {
                    let b = self.bitmap();
                    out.push(self.unsolicited(ctx, 0x42, &b));
                }
            }
            0x40 => {
                let mut o = self.out.0.borrow_mut();
                match d.first() {
                    Some(0) if d.len() >= 4 => {
                        let i = usize::from(d[1]);
                        if i < LEDS {
                            o.leds[i] = (u16::from(d[2] >> 1) << 8)
                                | u16::from(d[3])
                                | (u16::from(d[2] & 1) << 15);
                        }
                    }
                    Some(1) => o.leds = [0; LEDS],
                    Some(2) if self.cfg.op1_field => {
                        for (l, &v) in o.leds[..BAR].iter_mut().zip(&d[1..]) {
                            *l = u16::from(v);
                        }
                    }
                    Some(6) if self.cfg.op1_field && d.len() >= 6 => {
                        for (l, &v) in o.leds[OP1F_RGB..][..3]
                            .iter_mut()
                            .zip([&d[1], &d[3], &d[5]])
                        {
                            *l = u16::from(v);
                        }
                    }
                    Some(_) => o.led_other = d.clone(),
                    None => {}
                }
            }
            0x51 => self.out.0.borrow_mut().brightness = d.clone(),
            0x53 if d.len() >= 2 => {
                if let Some(l) = self
                    .out
                    .0
                    .borrow_mut()
                    .channel_level
                    .get_mut(usize::from(d[0]))
                {
                    *l = d[1];
                }
            }
            0x70 => self.pmic_open = d.first() == Some(&1),
            0x73 if d.len() >= 2 => {
                let v = if d[0] == PMIC_SELECTOR {
                    self.pmic[usize::from(d[1])]
                } else {
                    0
                };
                out.push(
                    self.framer
                        .reply(ctx, back, PMIC_READ_REPLY, &[d[0], d[1], v]),
                );
            }
            0x71 if d.len() >= 3 => {
                if d[0] == PMIC_SELECTOR {
                    self.pmic[usize::from(d[1])] = d[2];
                    ctx.log_fmt(format_args!("psoc pmic w {:02x}={:02x}", d[1], d[2]));
                } else {
                    ctx.log_fmt(format_args!(
                        "psoc pmic w {:02x} ignored (selector {})",
                        d[1], d[0]
                    ));
                }
            }
            0x97 if d.starts_with(&[0xde, 0xad, 0xbe, 0xef]) => {
                self.greeted = false;
                self.subscribed = false;
                self.pmic_open = false;
                ctx.log("psoc soft reset");
            }
            id => {
                if let Some(rule) = self.cfg.rules.get(&id).cloned() {
                    out.push(self.framer.reply(ctx, back, rule.id, &rule.data));
                }
            }
        }
    }

    fn on_input(&mut self, ctx: &mut DeviceCtx<'_>, input: Input) -> Vec<Reply> {
        let mut out = Vec::new();
        match input {
            Input::Key { index, down } => {
                self.keys[usize::from(index) % KEYS] = down;
                if self.may_send_input(ctx, "key") {
                    let b = self.bitmap();
                    out.push(self.unsolicited(ctx, 0x42, &b));
                }
            }
            Input::Ctl { index, value } => {
                if self.may_send_input(ctx, "ctl") {
                    let [h, l] = value.to_be_bytes();
                    out.push(self.unsolicited(ctx, 0x45, &[index, h, l]));
                }
            }
            Input::Power { mode } => {
                self.power_mode = mode;
                out.push(self.unsolicited(ctx, 0x31, &[mode]));
            }
            Input::Battery(b) => {
                self.battery = b;
                let p = b.payload();
                out.push(self.unsolicited(ctx, 0x37, &p));
            }
            Input::KeyStatus(s) => self.key_status = s,
            Input::PsocRaw { id, data } => out.push(self.unsolicited(ctx, id, &data)),
            _ => {}
        }
        out
    }
}

impl DmaEndpoint for PsocPeer {
    fn tx(&mut self, ctx: &mut DeviceCtx<'_>, data: &[u8]) -> Vec<Reply> {
        if self.boot.is_some() {
            let out = self.tx_boot(ctx, data);
            self.publish();
            return out;
        }
        let mut out = Vec::new();
        for f in self.framer.split_checked(ctx, data) {
            self.on_frame(ctx, &f, &mut out);
        }
        self.publish();
        out
    }

    fn inject(&mut self, ctx: &mut DeviceCtx<'_>, route: u8, id: u8, data: &[u8]) -> Vec<Reply> {
        let running = self.app_running(ctx);
        let mut out = if route == SCRIPT_ROUTE {
            match Input::from_inject(Target::Psoc, id, data) {
                Some(i) => self.on_input(ctx, i),
                None => Vec::new(),
            }
        } else {
            vec![self.framer.reply(ctx, swap(route), id, data)]
        };
        if !running && !out.is_empty() {
            ctx.log_fmt(format_args!(
                "psoc {} frame(s) dropped (not in the application)",
                out.len()
            ));
            out.clear();
        }
        self.publish();
        out
    }

    /// The bytes of a peer without a bootloader; a peer with one adds its state after them (which
    /// behaviour a restore reads is the board file's, which the config hash covers).
    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.write_all(b"PSOC")?;
        self.framer.snapshot(w)?;
        w.put_u8(u8::from(self.greeted))?;
        w.put_u8(u8::from(self.subscribed))?;
        w.put_u8(u8::from(self.pmic_open))?;
        let keys: Vec<u8> = self.keys.iter().map(|&k| u8::from(k)).collect();
        w.put_bytes(&keys)?;
        w.put_bytes(&self.key_status)?;
        w.put_u8(self.power_mode)?;
        w.put_bytes(&self.battery.payload())?;
        w.put_bytes(&self.pmic)?;
        let o = self.out.0.borrow();
        for &l in &o.leds {
            w.put_u16(l)?;
        }
        w.put_bytes(&o.channel_level)?;
        w.put_bytes(&o.brightness)?;
        w.put_bytes(&o.led_other)?;
        match &self.boot {
            Some(b) => b.snapshot(w),
            None => Ok(()),
        }
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        r.expect_tag(b"PSOC", "psoc")?;
        self.framer.restore(r)?;
        self.greeted = r.get_u8()? != 0;
        self.subscribed = r.get_u8()? != 0;
        self.pmic_open = r.get_u8()? != 0;
        let keys = r.get_bytes(KEYS)?;
        for (k, v) in self.keys.iter_mut().zip(keys) {
            *k = v != 0;
        }
        let ks = r.get_bytes(8)?;
        self.key_status.copy_from_slice(&ks[..8.min(ks.len())]);
        self.power_mode = r.get_u8()?;
        self.battery = Battery::from_payload(&r.get_bytes(7)?)
            .ok_or_else(|| cpu_api::snap::invalid("psoc: battery"))?;
        let pm = r.get_bytes(256)?;
        self.pmic.copy_from_slice(&pm[..256.min(pm.len())]);
        {
            let mut o = self.out.0.borrow_mut();
            for l in o.leds.iter_mut() {
                *l = r.get_u16()?;
            }
            let cl = r.get_bytes(4)?;
            o.channel_level.copy_from_slice(&cl[..4.min(cl.len())]);
            o.brightness = r.get_bytes(256)?;
            o.led_other = r.get_bytes(256)?;
        }
        if let Some(b) = &mut self.boot {
            b.restore(r)?;
        }
        self.publish();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dma::{self, Dma, Inject};
    use crate::sec::Sec;
    use crate::teserial::testing::{decode, encode, table};
    use crate::testutil::*;
    use bus::{Device, DeviceId, SystemBus};
    use cpu_api::{Bus, Width};

    const RING: u32 = 0x1180_0800;
    const RING_LEN: u32 = 0x400;
    const TXBUF: u32 = 0x1180_0100;

    struct Rig {
        b: SystemBus,
        log: Log,
        dma: DeviceId,
        view: PsocView,
        read: u32,
    }

    impl Rig {
        fn new(cfg: PsocConfig, script: &[Input]) -> Rig {
            let (mut b, log) = bus();
            let sec = add(&mut b, Sec::new());
            let mut d = Dma::with_default_clock(sec);
            let peer = PsocPeer::new(PsocConfig {
                crc_table_addrs: vec![0x1180_1200],
                ..cfg
            });
            let view = peer.view();
            d.set_endpoint(10, Box::new(peer));
            for i in script {
                let (id, data) = i.to_inject();
                d.add_inject(Inject {
                    tx_ch: 10,
                    route: SCRIPT_ROUTE,
                    id,
                    data,
                });
            }
            let dma = add(&mut b, d);
            for (i, t) in table().iter().enumerate() {
                b.write(0x1180_1200 + i as u32, Width::B1, u64::from(*t))
                    .unwrap();
            }
            // CommUart's RX ring: autobuffer, 8-bit
            w32(&mut b, dma::reg(11, dma::ADDRSTART), RING);
            w32(&mut b, dma::reg(11, dma::XMOD), 1);
            w32(&mut b, dma::reg(11, dma::XCNT), RING_LEN);
            w32(&mut b, dma::reg(11, dma::CFG), 0x1007);
            log.borrow_mut().clear();
            Rig {
                b,
                log,
                dma,
                view,
                read: 0,
            }
        }

        /// Send a request as the bootloader's routine at `0x11a00acc` does (TX DMA
        /// `CFG = 0x00100005`), let the reply land and return every frame that arrived in the ring
        /// since the last call.
        fn send(&mut self, route: u8, id: u8, data: &[u8]) -> Vec<Frame> {
            self.put(route, id, data);
            self.settle()
        }

        /// The request's transfer, with no wait for its replies.
        fn put(&mut self, route: u8, id: u8, data: &[u8]) {
            let wire = encode(route, 7, id, data);
            for (i, x) in wire.iter().enumerate() {
                self.b
                    .write(TXBUF + i as u32, Width::B1, u64::from(*x))
                    .unwrap();
            }
            w32(&mut self.b, dma::reg(10, dma::ADDRSTART), TXBUF);
            w32(&mut self.b, dma::reg(10, dma::XCNT), wire.len() as u32);
            w32(&mut self.b, dma::reg(10, dma::XMOD), 1);
            w32(&mut self.b, dma::reg(10, dma::CFG), 0x10_0005);
        }

        fn fire(&mut self, i: u32) -> Vec<Frame> {
            self.b.fire(self.dma, dma::Token::Inject(i).encode());
            self.settle()
        }

        /// Run 1 ms and read the ring's new frames.
        fn settle(&mut self) -> Vec<Frame> {
            self.settle_bytes()
                .split(|&b| b == 0)
                .filter(|f| !f.is_empty())
                .map(decode)
                .collect()
        }

        /// Run 1 ms and read the ring the way the bootloader's routine at `0x11a009c0` does (from
        /// `XCNT_CUR`).
        fn settle_bytes(&mut self) -> Vec<u8> {
            let t = self.b.timeline().now() + 1_000_000;
            run_events(&mut self.b, t);
            let cur = r32(&mut self.b, dma::reg(11, dma::XCNT_CUR));
            let write = RING_LEN - cur;
            let mut bytes = Vec::new();
            while self.read != write {
                bytes.push(self.b.memory(RING + self.read, 1).unwrap()[0]);
                self.read = (self.read + 1) % RING_LEN;
            }
            bytes
        }
    }

    /// `[os] crc = "s06"`: every frame carries S-06.003's check byte although a table, which
    /// the lookup would use, is in the guest at the named address.
    #[test]
    fn a_computing_peer_frames_by_s06_with_a_table_in_the_guest() {
        let mut r = Rig::new(
            PsocConfig {
                crc_computed: true,
                ..PsocConfig::default()
            },
            &[],
        );
        r.put(0x14, 0x01, &[0x40]);
        let bytes = r.settle_bytes();
        let frames: Vec<&[u8]> = bytes.split(|&b| b == 0).filter(|f| !f.is_empty()).collect();
        assert!(!frames.is_empty());
        let t = table();
        for wire in frames {
            let raw = crate::uart::UartPeer::cobs_decode(wire);
            let (body, check) = raw.split_at(raw.len() - 1);
            assert_eq!(crate::teserial::s06_crc(body), check[0], "{raw:02x?}");
            let lookup = body.iter().fold(0, |c, &b| t[usize::from(c ^ b)]);
            assert_ne!(lookup, check[0], "the two forms differ on this frame");
        }
    }

    /// The acceptance sequence: the greeting, a key-status query, `init_pmic`'s
    /// read-modify-write of PMIC register 0x10 (bits 5–6) with its pass-through and ping, the
    /// LED message, then a scripted key press and an encoder turn after the subscription.
    #[test]
    fn greeting_keys_pmic_and_scripted_input() {
        let mut pmic = [0u8; 256];
        pmic[0x10] = 0x81;
        let mut ks = [0u8; 8];
        ks[3] = 1;
        let mut rig = Rig::new(
            PsocConfig {
                pmic,
                key_status: ks,
                ..PsocConfig::default()
            },
            &[
                Input::Key {
                    index: 0x37,
                    down: true,
                },
                Input::Ctl {
                    index: 1,
                    value: (-2i16) as u16,
                },
                Input::Key {
                    index: 0x37,
                    down: false,
                },
            ],
        );
        // psoc_send: greeting as a request from reply slot 0 (route 0x84)
        let r = rig.send(0x84, 5, &[1, 4]);
        assert_eq!(
            r,
            [Frame {
                route: 0x48,
                seq: 0,
                id: 0x06,
                data: vec![0x40]
            }]
        );
        assert!(rig.view.get().greeted);
        // bootloader_keys_held
        let r = rig.send(0x94, 0x41, &[]);
        assert_eq!(r[0].route, 0x49);
        assert_eq!(r[0].id, 0x41);
        assert_eq!(r[0].data.len(), 8);
        assert_eq!(r[0].data[3] & 1, 1, "held");
        // init_pmic: 0x73 {3, 0x36} fire-and-forget, then the routine at 0x8d4d0f28 with
        // (0x10, 0x60)
        let r = rig.send(0x14, 0x73, &[3, 0x36]);
        assert_eq!(r[0].id, PMIC_READ_REPLY);
        assert!(rig.send(0x14, 0x70, &[1]).is_empty());
        let r = rig.send(0x84, 0x73, &[3, 0x10]);
        assert_eq!(r[0].route, 0x48, "completes the waiting request");
        assert_eq!(r[0].data, [3, 0x10, 0x81]);
        let v = r[0].data[2] | 0x60;
        assert!(rig.send(0x14, 0x71, &[3, 0x10, v]).is_empty());
        assert!(rig.send(0x14, 0x70, &[0]).is_empty());
        let r = rig.send(0x84, 0x01, &[]);
        assert_eq!((r[0].route, r[0].id), (0x48, 0x02));
        assert_eq!(rig.view.get().pmic[0x10], 0xe1);
        assert!(model_lines(&rig.log).contains(&"psoc pmic w 10=e1".to_string()));
        // led_set(5, 0x1234) and a blinking LED 71
        let v: u16 = 0x1234;
        rig.send(0x14, 0x40, &[0, 5, ((v & 0x7f00) >> 7) as u8, v as u8]);
        assert_eq!(rig.view.get().leds[5], 0x1234);
        let v: u16 = 0x8a00; // negative: blink, bit 15 into b2 bit 0
        let b2 = (((v & 0x7f00) >> 7) as u8) | (v >> 15) as u8;
        rig.send(0x14, 0x40, &[0, 71, b2, 0x00]);
        assert_eq!(rig.view.get().leds[71], 0x8a00);
        // a key before the subscription is dropped
        rig.log.borrow_mut().clear();
        assert!(rig.fire(0).is_empty());
        assert_eq!(model_lines(&rig.log), ["psoc key dropped (not subscribed)"]);
        // subscribe (the bootloader's 0x43 {01 01}): the held key's bitmap comes at once
        let r = rig.send(0x14, 0x43, &[1, 1]);
        assert_eq!(r.len(), 1);
        assert_eq!((r[0].route, r[0].id), (0x41, 0x42));
        let mut want = [0u8; 9];
        want[0x37 >> 3] = 1 << (0x37 & 7);
        assert_eq!(r[0].data, want);
        // the encoder turn and the release
        let r = rig.fire(1);
        assert_eq!((r[0].id, r[0].data.clone()), (0x45, vec![1, 0xff, 0xfe]));
        let r = rig.fire(2);
        assert_eq!((r[0].id, r[0].data.clone()), (0x42, vec![0; 9]));
    }

    /// LED decoding as `led_set` encodes it, power and battery reports, the soft reset, and a
    /// snapshot round trip.
    #[test]
    fn leds_power_battery_and_snapshot() {
        let bat = Battery {
            state: 2,
            charge: 55,
            temp_c: -3,
            current_ma: 812,
            mv: 3987,
        };
        let mut rig = Rig::new(
            PsocConfig::default(),
            &[Input::Power { mode: 0x18 }, Input::Battery(bat)],
        );
        for i in 0..LEDS as u16 {
            let v = i * 0x111;
            let b2 = ((v & 0x7f00) >> 7) as u8;
            rig.send(0x14, 0x40, &[0, i as u8, b2, v as u8]);
        }
        let o = rig.view.get();
        for i in 0..LEDS {
            assert_eq!(o.leds[i], (i as u16) * 0x111, "led {i}");
        }
        rig.send(0x14, 0x53, &[2, 0x80]);
        assert_eq!(rig.view.get().channel_level, [0, 0, 0x80, 0]);
        rig.send(0x14, 0x40, &[1]);
        assert_eq!(rig.view.get().leds, [0; LEDS]);
        let r = rig.fire(0);
        assert_eq!(
            (r[0].route, r[0].id, r[0].data.clone()),
            (0x41, 0x31, vec![0x18])
        );
        let r = rig.fire(1);
        assert_eq!(r[0].id, 0x37);
        assert_eq!(Battery::from_payload(&r[0].data), Some(bat));
        let r = rig.send(0x14, 0x30, &[]);
        assert_eq!(r[0].data, [0x18]);
        let r = rig.send(0x14, 0x36, &[]);
        assert_eq!(r[0].data, bat.payload());
        // snapshot round trip
        let mut s = Vec::new();
        rig.b.device(rig.dma).snapshot(&mut s).unwrap();
        let mut d2 = Dma::with_default_clock(DeviceId(0));
        d2.set_endpoint(10, Box::new(PsocPeer::new(PsocConfig::default())));
        d2.restore(&mut s.as_slice()).unwrap();
        let mut s2 = Vec::new();
        d2.snapshot(&mut s2).unwrap();
        assert_eq!(s, s2);
        rig.send(0x14, 0x97, &[0xde, 0xad, 0xbe, 0xef]);
        assert!(!rig.view.get().greeted);
        assert!(model_lines(&rig.log).contains(&"psoc soft reset".to_string()));
    }

    #[test]
    fn the_op1_fields_backplane() {
        let cfg = PsocConfig {
            op1_field: true,
            ..PsocConfig::default()
        };
        let mut rig = Rig::new(
            cfg,
            &[Input::Key {
                index: 0x39,
                down: true,
            }],
        );
        rig.send(0x14, 0x05, &[1, 4]);
        rig.send(0x14, 0x43, &[1, 1]);
        let r = rig.fire(0);
        assert_eq!(
            (r[0].id, r[0].data.clone()),
            (0x42, vec![0, 0, 0, 0, 0, 0, 0, 2])
        );
        let r = rig.send(0x14, 0x33, &[]);
        assert_eq!(
            (r[0].id, r[0].data.clone()),
            (0x35, vec![0, VBUS_ILIM_10MA])
        );
        let r = rig.send(0x14, 0x4c, &[]);
        assert_eq!((r[0].id, r[0].data.clone()), (0x4d, vec![0, 0x12, 0x21]));
        rig.send(0x14, 0x40, &[6, 0x96, 0x48, 0x53, 0x48, 0x01, 0x48]);
        let mut bar = vec![2u8];
        bar.extend(1..=14u8);
        rig.send(0x14, 0x40, &bar);
        let o = rig.view.get();
        let want: Vec<u16> = (1..=14).chain([0x96, 0x53, 0x01]).collect();
        assert_eq!(o.leds[..17], want);
        assert!(o.leds[17..].iter().all(|&l| l == 0));
    }

    /// `0x33` (VBUS status) is a `serial_request` from reply slot 1 (route `0x94`); the reply
    /// goes back to that slot (`0x49`) as `{status 0, input limit / 10 mA}`, and `0x34 {0,
    /// limit}` is accepted without a reply. Without the reply the OS keeps its link in the
    /// awaiting-reply state and the 0x42 key bitmaps reach the greeting check instead.
    #[test]
    fn vbus_status_request_is_answered() {
        let mut rig = Rig::new(PsocConfig::default(), &[]);
        let r = rig.send(0x94, 0x33, &[]);
        assert_eq!(r.len(), 1);
        assert_eq!(
            (r[0].route, r[0].id, r[0].data.clone()),
            (0x49, 0x33, vec![0, VBUS_ILIM_10MA])
        );
        assert!(rig.send(0x14, 0x34, &[0, 100]).is_empty());
    }

    /// The PSoC's own bootloader. The Blackfin side is the test: [`Rig::raw`] writes bytes on UART0
    /// at the present guest time, and what reached the core is read, with each arrival time, from
    /// the link capture (`crate::link`). The keys, silicon values and rows are made up here.
    mod boot {
        use super::*;
        use crate::link::{Dir, LinkCapture, LinkLog};
        use crate::psoc_boot::{
            cmd, packet, row_check, status, BeforeEnter, BootConfig, BootOut, Check, Cyacd,
            EXIT_PACKET,
        };

        const MS: u64 = 1_000_000;
        const KEY: [u8; 6] = [0x0a, 0x1b, 0x2c, 0x3d, 0x4e, 0x5f];

        fn app() -> Cyacd {
            let mut c = Cyacd {
                silicon_id: 0x0bad_c0de,
                silicon_rev: 0x21,
                check_type: 0,
                rows: BTreeMap::new(),
            };
            c.rows
                .insert((0, 0x10), (0..120u8).map(|i| i.wrapping_mul(7)).collect());
            c.rows.insert((0, 0x11), vec![0x5a; 53]);
            c.rows.insert((0x40, 2), vec![1, 2, 3, 4]);
            c
        }

        fn cfg(behaviour: &str) -> BootConfig {
            BootConfig {
                behaviour: crate::psoc_boot::Behaviour::parse(behaviour).unwrap(),
                key: KEY,
                silicon_id: 0x0bad_c0de,
                silicon_rev: 0x21,
                bl_version: 0x01_0203,
                arrays: BootConfig::parse_arrays("0:0x10-0x1f").unwrap(),
                application: Some(app()),
                version: Some("9.8.7".into()),
                ..BootConfig::default()
            }
        }

        struct Rig {
            b: SystemBus,
            link: LinkCapture,
            boot: Option<crate::psoc_boot::BootView>,
            seen: usize,
            check: Check,
        }

        fn rig(boot: BootConfig) -> Rig {
            let (mut b, _log) = bus();
            let sec = add(&mut b, Sec::new());
            let mut d = Dma::with_default_clock(sec);
            let check = boot.check;
            let peer = PsocPeer::new(PsocConfig {
                crc_table_addrs: vec![0x1180_1200],
                boot,
                ..PsocConfig::default()
            });
            let bv = peer.boot_view();
            d.set_endpoint(10, Box::new(peer));
            let link = LinkLog::shared();
            d.set_link(link.clone());
            add(&mut b, d);
            for (i, t) in table().iter().enumerate() {
                b.write(0x1180_1200 + i as u32, Width::B1, u64::from(*t))
                    .unwrap();
            }
            w32(&mut b, dma::reg(11, dma::ADDRSTART), RING);
            w32(&mut b, dma::reg(11, dma::XMOD), 1);
            w32(&mut b, dma::reg(11, dma::XCNT), 0x4000);
            w32(&mut b, dma::reg(11, dma::CFG), 0x1007);
            Rig {
                b,
                link,
                boot: bv,
                seen: 0,
                check,
            }
        }

        /// What reached the core: a raw packet, or the frames of one landing.
        #[derive(Clone, Debug, PartialEq, Eq)]
        enum Rx {
            Raw(Vec<u8>),
            Frames(Vec<Frame>),
        }

        impl Rig {
            fn now(&self) -> u64 {
                self.b.timeline().now()
            }

            fn wait(&mut self, ns: u64) {
                let t = self.now() + ns;
                run_events(&mut self.b, t);
            }

            /// Bytes on the link now, as the Blackfin's TX DMA sends them.
            fn raw(&mut self, bytes: &[u8]) {
                for (i, x) in bytes.iter().enumerate() {
                    self.b
                        .write(TXBUF + i as u32, Width::B1, u64::from(*x))
                        .unwrap();
                }
                w32(&mut self.b, dma::reg(10, dma::ADDRSTART), TXBUF);
                w32(&mut self.b, dma::reg(10, dma::XCNT), bytes.len() as u32);
                w32(&mut self.b, dma::reg(10, dma::XMOD), 1);
                w32(&mut self.b, dma::reg(10, dma::CFG), 0x10_0005);
            }

            /// The same bytes one at a time, 10 µs apart (the register path's pace).
            fn raw_slow(&mut self, bytes: &[u8]) {
                for &x in bytes {
                    self.raw(&[x]);
                    self.wait(10_000);
                }
            }

            fn frame(&mut self, route: u8, id: u8, data: &[u8]) {
                let wire = encode(route, 1, id, data);
                self.raw(&wire);
            }

            /// What arrived since the last call, each with its delay from `t0`.
            fn rx(&mut self, t0: u64) -> Vec<(u64, Rx)> {
                let l = self.link.borrow();
                let all: Vec<(u64, Rx)> = l
                    .lines()
                    .into_iter()
                    .filter(|l| l.dir == Dir::Rx && l.port == 0)
                    .map(|l| {
                        let rx = if l.bytes.first() == Some(&0x01) {
                            Rx::Raw(l.bytes.clone())
                        } else {
                            Rx::Frames(
                                l.bytes
                                    .split(|&x| x == 0)
                                    .filter(|f| !f.is_empty())
                                    .map(decode)
                                    .collect(),
                            )
                        };
                        (l.ns, rx)
                    })
                    .collect();
                drop(l);
                let new = all[self.seen..]
                    .iter()
                    .map(|(t, r)| (t.saturating_sub(t0), r.clone()))
                    .collect();
                self.seen = all.len();
                new
            }

            /// A command packet now; the raw replies within 10 ms, each with its delay.
            fn cmd_with(&mut self, p: &[u8]) -> Vec<(u64, Vec<u8>)> {
                let t0 = self.now();
                self.raw(p);
                self.wait(10 * MS);
                self.rx(t0)
                    .into_iter()
                    .filter_map(|(t, r)| match r {
                        Rx::Raw(b) => Some((t, b)),
                        Rx::Frames(_) => None,
                    })
                    .collect()
            }

            /// A command in the rig's check variant; its one reply's (status, data), if any,
            /// checked for form, check and the 5 ms bound.
            fn cmd(&mut self, code: u8, data: &[u8]) -> Option<(u8, Vec<u8>)> {
                let p = packet(code, data, self.check);
                let r = self.cmd_with(&p);
                assert!(r.len() <= 1, "{r:02x?}");
                let (t, b) = r.into_iter().next()?;
                assert!(t < 5 * MS, "answered {t} ns after the last byte");
                let n = usize::from(u16::from_le_bytes([b[2], b[3]]));
                assert_eq!(b.len(), n + 7);
                assert_eq!(b[n + 6], 0x17);
                let c = self.check.of(&b[..4 + n]);
                assert_eq!(u16::from_le_bytes([b[4 + n], b[5 + n]]), c, "reply check");
                Some((b[1], b[4..4 + n].to_vec()))
            }

            fn out(&self) -> BootOut {
                self.boot.as_ref().unwrap().get()
            }

            fn log_has(&self, s: &str) -> bool {
                self.out().log.iter().any(|l| l.contains(s))
            }

            /// `0xEE {}` and the bootloader's start; `ms` later.
            fn enter_bootloader(&mut self, ms: u64) {
                self.frame(0x14, 0xee, &[]);
                self.wait(ms * MS);
            }
        }

        /// The row's packets as S-07.083 sends them: send data with 55 bytes while more than
        /// 52 are left (all that are left when 53 or 54 are), then program row with the rest.
        fn program(r: &mut Rig, a: u8, row: u16, d: &[u8]) -> Vec<u8> {
            let mut st = Vec::new();
            let mut i = 0;
            while d.len() - i > 52 {
                let n = if d.len() - i <= 54 { d.len() - i } else { 55 };
                st.push(r.cmd(cmd::SEND_DATA, &d[i..i + n]).unwrap().0);
                i += n;
            }
            let mut p = vec![a, row as u8, (row >> 8) as u8];
            p.extend_from_slice(&d[i..]);
            st.push(r.cmd(cmd::PROGRAM_ROW, &p).unwrap().0);
            st
        }

        fn verify(r: &mut Rig, a: u8, row: u16) -> (u8, Vec<u8>) {
            r.cmd(cmd::VERIFY_ROW, &[a, row as u8, (row >> 8) as u8])
                .unwrap()
        }

        /// A whole run of [`app`]: enter, rows in order (get flash size before an array below
        /// 0x40's first row), verify application checksum; (statuses, row checks, valid).
        fn run(r: &mut Rig) -> (Vec<u8>, Vec<u8>, u8) {
            let (s, d) = r.cmd(cmd::ENTER, &KEY).expect("enter answered");
            assert_eq!(s, status::SUCCESS);
            assert_eq!(d, [0xde, 0xc0, 0xad, 0x0b, 0x21, 0x03, 0x02, 0x01]);
            let mut sts = vec![];
            let mut checks = vec![];
            let mut sized = vec![];
            for (&(a, row), data) in &app().rows {
                if a < 0x40 && !sized.contains(&a) {
                    sized.push(a);
                    let (s, d) = r.cmd(cmd::GET_FLASH_SIZE, &[a]).unwrap();
                    assert_eq!((s, d), (status::SUCCESS, vec![0x10, 0, 0x1f, 0]));
                }
                sts.extend(program(r, a, row, data));
                let (s, d) = verify(r, a, row);
                sts.push(s);
                checks.push(d[0]);
            }
            let (s, d) = r.cmd(cmd::VERIFY_CHECKSUM, &[]).unwrap();
            sts.push(s);
            (sts, checks, d[0])
        }

        fn want_checks() -> Vec<u8> {
            app().rows.values().map(|d| row_check(d)).collect()
        }

        /// `answer`: `0xEE`, an enter packet before `enter_ms` unanswered, the run (every reply
        /// within 5 ms, the row checks right, the application valid), the exit unanswered, the
        /// greeting `return_ms` later, the application's protocol after it, the outputs.
        #[test]
        fn answer_enters_programs_returns_and_greets() {
            let mut r = rig(cfg("answer"));
            // the application before: the greeting accepted, the version reported
            r.frame(0x84, 0x05, &[1, 4]);
            r.wait(MS);
            let t0 = r.now();
            r.frame(0x94, 0x09, &[]);
            r.wait(MS);
            let f = r.rx(t0);
            let Rx::Frames(f) = &f.last().unwrap().1 else {
                panic!()
            };
            assert_eq!((f[0].route, f[0].id), (0x49, 0x0a));
            assert_eq!(f[0].data, b"sw_version:9.8.7");
            // 0xEE; 100 ms later the bootloader is not up: no reply
            r.enter_bootloader(100);
            assert_eq!(r.cmd(cmd::ENTER, &KEY), None);
            r.wait(150 * MS);
            let (sts, checks, valid) = run(&mut r);
            assert!(sts.iter().all(|&s| s == status::SUCCESS), "{sts:02x?}");
            assert_eq!(checks, want_checks());
            assert_eq!(valid, 1);
            // exit: no reply; the greeting 300 ms later, on route 0x41
            let t0 = r.now();
            r.raw(&packet(cmd::EXIT, &[], Check::Sum));
            r.wait(299 * MS);
            assert!(r.rx(t0).is_empty());
            r.wait(2 * MS);
            let g = r.rx(t0);
            assert_eq!(g.len(), 1);
            let Rx::Frames(f) = &g[0].1 else { panic!() };
            assert!(g[0].0 >= 300 * MS && g[0].0 < 301 * MS, "{}", g[0].0);
            assert_eq!((f[0].route, f[0].id, f[0].data.len()), (0x41, 0x05, 0));
            // the application again: the re-greeting accepted, a ping answered
            r.frame(0x84, 0x05, &[1, 4]);
            r.wait(MS);
            r.frame(0x84, 0x01, &[7]);
            r.wait(MS);
            let f: Vec<Frame> = r
                .rx(0)
                .into_iter()
                .flat_map(|(_, x)| match x {
                    Rx::Frames(f) => f,
                    Rx::Raw(_) => panic!("raw in the application"),
                })
                .collect();
            assert_eq!(
                f.iter().map(|f| f.id).collect::<Vec<_>>(),
                [0x06, 0x02],
                "{f:?}"
            );
            // the outputs: every row as programmed, the log's packets and mode changes
            let o = r.out();
            assert_eq!(o.rows, app().rows);
            assert_eq!(Cyacd::parse(&o.rows_text()).unwrap(), app());
            for l in [
                "0xee, bootloader at",
                "mode bootloader",
                "packet 38 len 6 status 00",
                "packet 32 array 00 len 1 status 00",
                "packet 39 array 00 row 0010 len 13 status 00 (row 120 bytes)",
                "packet 3a array 00 row 0010 len 3 status 00 check",
                "packet 31 len 0 status 00 valid 01",
                "packet 3b len 0 status none (exit)",
                "exit, application at",
                "mode application",
            ] {
                assert!(r.log_has(l), "{l}: {:#?}", o.log);
            }
            // the enter packet 100 ms after 0xEE was dropped, unanswered
            assert!(r.log_has("bytes dropped before it"), "{:#?}", o.log);
        }

        /// The register path's pace: one byte at a time, each answered packet answered within
        /// 5 ms of its last byte.
        #[test]
        fn byte_at_a_time_is_the_same() {
            let mut r = rig(cfg("answer"));
            r.enter_bootloader(250);
            let p = packet(cmd::ENTER, &KEY, Check::Sum);
            let t0 = r.now();
            r.raw_slow(&p);
            let last = t0 + 10_000 * (p.len() as u64 - 1);
            r.wait(10 * MS);
            let got = r.rx(last);
            assert_eq!(got.len(), 1);
            assert!(got[0].0 < 5 * MS);
            let Rx::Raw(b) = &got[0].1 else { panic!() };
            assert_eq!(&b[..4], &[0x01, 0x00, 0x08, 0x00]);
            assert_eq!(b.len(), 15);
        }

        /// The CRC variant: the enter packet and the replies by CRC; a sum-checked packet is a
        /// check error; the raw exit packet (sum) still ends the bootloader. And a wrong sum
        /// check, a wrong last byte, a wrong key and a wrong key length.
        #[test]
        fn check_variants_and_bad_packets() {
            let mut c = cfg("answer");
            c.check = Check::Crc;
            let mut r = rig(c);
            r.enter_bootloader(250);
            let p = packet(cmd::ENTER, &KEY, Check::Sum);
            let rep = r.cmd_with(&p);
            assert_eq!(rep[0].1, packet(status::ERR_CHECKSUM, &[], Check::Crc));
            assert_eq!(r.cmd(cmd::ENTER, &KEY).unwrap().0, status::SUCCESS);
            assert_eq!(r.cmd(cmd::GET_FLASH_SIZE, &[0]).unwrap().0, status::SUCCESS);
            let t0 = r.now();
            r.raw(&EXIT_PACKET);
            r.wait(400 * MS);
            assert!(matches!(&r.rx(t0)[..], [(_, Rx::Frames(_))]));
            assert!(r.log_has("packet 3b len 0 status none (exit)"));

            let mut r = rig(cfg("answer"));
            r.enter_bootloader(250);
            let mut p = packet(cmd::ENTER, &KEY, Check::Sum);
            p[10] ^= 1;
            assert_eq!(
                r.cmd_with(&p)[0].1,
                packet(status::ERR_CHECKSUM, &[], Check::Sum)
            );
            let mut p = packet(cmd::ENTER, &KEY, Check::Sum);
            *p.last_mut().unwrap() = 0x18;
            assert_eq!(
                r.cmd_with(&p)[0].1,
                packet(status::ERR_DATA, &[], Check::Sum)
            );
            let mut k = KEY;
            k[5] ^= 0x80;
            assert_eq!(r.cmd(cmd::ENTER, &k), Some((status::ERR_KEY, vec![])));
            assert_eq!(
                r.cmd(cmd::ENTER, &KEY[..5]),
                Some((status::ERR_LENGTH, vec![]))
            );
            // bytes before a packet's 01 are skipped
            let mut p = vec![0xff, 0x00];
            p.extend(packet(cmd::ENTER, &KEY, Check::Sum));
            assert_eq!(r.cmd_with(&p)[0].1[1], status::SUCCESS);
            assert!(r.log_has("2 bytes before 01 skipped"));
            // an unknown command, entered
            assert_eq!(r.cmd(0x35, &[]), Some((status::ERR_CMD, vec![])));
        }

        /// Packets before a successful enter: the error status by default, none with
        /// `before_enter = "none"`; a wrong key does not enter.
        #[test]
        fn packets_before_enter() {
            let mut r = rig(cfg("answer"));
            r.enter_bootloader(250);
            for (code, d) in [
                (cmd::GET_FLASH_SIZE, &[0u8][..]),
                (cmd::SEND_DATA, &[1, 2]),
                (cmd::PROGRAM_ROW, &[0, 0x10, 0]),
                (cmd::VERIFY_ROW, &[0, 0x10, 0]),
                (cmd::VERIFY_CHECKSUM, &[]),
            ] {
                assert_eq!(
                    r.cmd(code, d),
                    Some((status::ERR_UNK, vec![])),
                    "{code:02x}"
                );
            }
            let mut k = KEY;
            k[0] = 0;
            assert_eq!(r.cmd(cmd::ENTER, &k).unwrap().0, status::ERR_KEY);
            assert_eq!(r.cmd(cmd::GET_FLASH_SIZE, &[0]).unwrap().0, status::ERR_UNK);
            assert!(r.out().rows.is_empty());

            let mut c = cfg("answer");
            c.before_enter = BeforeEnter::None;
            let mut r = rig(c);
            r.enter_bootloader(250);
            assert_eq!(r.cmd(cmd::GET_FLASH_SIZE, &[0]), None);
            assert!(r.log_has("packet 32 array 00 len 1 status none (not entered)"));
            assert_eq!(r.cmd(cmd::ENTER, &KEY).unwrap().0, status::SUCCESS);
            assert_eq!(r.cmd(cmd::GET_FLASH_SIZE, &[0]).unwrap().0, status::SUCCESS);
        }

        /// Arrays and rows: an unlisted flash array is refused, a row outside the range too,
        /// an EEPROM array (0x40 and up) takes any row but has no flash size.
        #[test]
        fn arrays_and_rows() {
            let mut r = rig(cfg("answer"));
            r.enter_bootloader(250);
            r.cmd(cmd::ENTER, &KEY).unwrap();
            assert_eq!(
                r.cmd(cmd::GET_FLASH_SIZE, &[1]).unwrap().0,
                status::ERR_ARRAY
            );
            assert_eq!(
                r.cmd(cmd::GET_FLASH_SIZE, &[0x40]).unwrap().0,
                status::ERR_ARRAY
            );
            assert_eq!(
                r.cmd(cmd::PROGRAM_ROW, &[0, 0x20, 0, 1]).unwrap().0,
                status::ERR_ROW
            );
            assert_eq!(
                r.cmd(cmd::PROGRAM_ROW, &[1, 0x10, 0, 1]).unwrap().0,
                status::ERR_ARRAY
            );
            assert_eq!(
                r.cmd(cmd::VERIFY_ROW, &[0, 0x0f, 0]).unwrap().0,
                status::ERR_ROW
            );
            assert_eq!(
                r.cmd(cmd::PROGRAM_ROW, &[0x41, 0x34, 0x12, 9]).unwrap().0,
                0
            );
            assert_eq!(verify(&mut r, 0x41, 0x1234), (0, vec![row_check(&[9])]));
            // a row never programmed: the check of no bytes
            assert_eq!(verify(&mut r, 0, 0x1f), (0, vec![0]));
            // not every row of the application: invalid
            assert_eq!(r.cmd(cmd::VERIFY_CHECKSUM, &[]).unwrap(), (0, vec![0]));
        }

        /// `enter-late 2`: the first two enter packets of the running bootloader get no reply
        /// and do not enter; the third is answered (S-07.080's `backplane_enter_retry`).
        #[test]
        fn enter_late() {
            let mut r = rig(cfg("enter-late 2"));
            r.enter_bootloader(250);
            assert_eq!(r.cmd(cmd::ENTER, &KEY), None);
            r.wait(250 * MS);
            assert_eq!(r.cmd(cmd::ENTER, &KEY), None);
            r.wait(250 * MS);
            assert_eq!(r.cmd(cmd::GET_FLASH_SIZE, &[0]).unwrap().0, status::ERR_UNK);
            assert_eq!(r.cmd(cmd::ENTER, &KEY).unwrap().0, status::SUCCESS);
            assert!(r.log_has("packet 38 len 6 status none (enter-late, 2 of 2)"));
            let (sts, checks, valid) = run(&mut r);
            assert!(sts.iter().all(|&s| s == 0));
            assert_eq!((checks, valid), (want_checks(), 1));
        }

        /// `fail-verify 2`: the second verify row's check is wrong, every other one right; the
        /// next run's is right again (S-07.084's `backplane_run_retry`).
        #[test]
        fn fail_verify() {
            let mut r = rig(cfg("fail-verify 2"));
            r.enter_bootloader(250);
            let (_, checks, _) = run(&mut r);
            let want = want_checks();
            assert_eq!(checks[0], want[0]);
            assert_eq!(checks[1], want[1] ^ 0xff);
            assert_eq!(checks[2], want[2]);
            let (_, checks, valid) = run(&mut r);
            assert_eq!((checks, valid), (want, 1));
        }

        /// `fail-status 0x39`: the first program row gets status 05 and is not programmed; the
        /// rest succeed.
        #[test]
        fn fail_status() {
            let mut r = rig(cfg("fail-status 0x39"));
            r.enter_bootloader(250);
            let (sts, checks, valid) = run(&mut r);
            assert_eq!(sts.iter().filter(|&&s| s == status::ERR_CMD).count(), 1);
            assert_eq!(sts[2], status::ERR_CMD, "{sts:02x?}");
            assert_ne!(checks[0], want_checks()[0]);
            assert_eq!(valid, 0, "a row is missing");
            assert!(r.log_has("status 05 (fail-status)"));
            let (sts, _, valid) = run(&mut r);
            assert!(sts.iter().all(|&s| s == 0));
            assert_eq!(valid, 1);
            // fail-status on enter
            let mut r = rig(cfg("fail-status 0x38"));
            r.enter_bootloader(250);
            assert_eq!(r.cmd(cmd::ENTER, &KEY).unwrap().0, status::ERR_CMD);
            assert_eq!(r.cmd(cmd::ENTER, &KEY).unwrap().0, status::SUCCESS);
        }

        /// `invalid-app` answers 00 after a whole run; `app_valid` forces either answer; a
        /// programmed row that differs from the application is invalid; without an
        /// application, valid.
        #[test]
        fn invalid_app_and_app_valid() {
            let mut r = rig(cfg("invalid-app"));
            r.enter_bootloader(250);
            assert_eq!(run(&mut r).2, 0);
            for (v, want) in [(Some(false), 0), (Some(true), 1)] {
                let mut c = cfg("answer");
                c.app_valid = v;
                let mut r = rig(c);
                r.enter_bootloader(250);
                assert_eq!(run(&mut r).2, want);
            }
            let mut r = rig(cfg("answer"));
            r.enter_bootloader(250);
            run(&mut r);
            program(&mut r, 0, 0x11, &[0x5a; 52]);
            assert_eq!(r.cmd(cmd::VERIFY_CHECKSUM, &[]).unwrap().1, [0]);
            let mut c = cfg("answer");
            c.application = None;
            let mut r = rig(c);
            r.enter_bootloader(250);
            r.cmd(cmd::ENTER, &KEY).unwrap();
            assert_eq!(r.cmd(cmd::VERIFY_CHECKSUM, &[]).unwrap().1, [1]);
        }

        /// `no-greet`: the application returns `return_ms` after the exit and answers frames,
        /// but sends no greeting.
        #[test]
        fn no_greet() {
            let mut r = rig(cfg("no-greet"));
            r.enter_bootloader(250);
            run(&mut r);
            let t0 = r.now();
            r.raw(&EXIT_PACKET);
            r.wait(2000 * MS);
            assert!(r.rx(t0).is_empty());
            assert!(r.log_has("no greeting"));
            r.frame(0x84, 0x01, &[]);
            r.wait(MS);
            assert!(matches!(&r.rx(0)[..], [(_, Rx::Frames(f))] if f[0].id == 0x02));
        }

        /// The return wait's raw exit packets (S-07.085, S-07.086): in the application, one
        /// between frames is dropped whole and the next frame is answered; the bootloader is not
        /// re-entered. During the restart, bytes are dropped.
        #[test]
        fn raw_exit_packets_in_the_application() {
            let mut r = rig(cfg("answer"));
            r.raw(&EXIT_PACKET);
            r.frame(0x84, 0x01, &[3]);
            r.wait(MS);
            assert!(matches!(&r.rx(0)[..], [(_, Rx::Frames(f))] if f[0].id == 0x02));
            assert!(r.log_has("raw exit packet ignored (application)"));
            // byte by byte, the same
            r.raw_slow(&EXIT_PACKET);
            r.frame(0x84, 0x01, &[4]);
            r.wait(MS);
            assert!(matches!(&r.rx(0)[..], [(_, Rx::Frames(f))] if f[0].data == [4]));
            // a frame that starts like one is not held back
            r.raw(&[0x01, 0x3b, 0x00]);
            r.frame(0x84, 0x01, &[5]);
            r.wait(MS);
            assert!(matches!(&r.rx(0)[..], [(_, Rx::Frames(f))] if f[0].data == [5]));
            // after an exit, while the application restarts, frames are dropped
            r.enter_bootloader(250);
            r.raw(&EXIT_PACKET);
            r.wait(MS);
            r.frame(0x84, 0x01, &[6]);
            r.wait(MS);
            assert!(r.rx(0).is_empty());
            r.wait(400 * MS);
            let rx = r.rx(0);
            assert_eq!(rx.len(), 1, "only the greeting");
        }

        /// `none` is the peer without a bootloader: `0xEE`, raw packets and `0x09` get nothing, the
        /// snapshot is that peer's bytes (a peer of the default configuration restores it and
        /// consumes every byte), whatever the other keys say.
        #[test]
        fn none_is_the_peer_without_a_bootloader() {
            let mut c = cfg("answer");
            c.behaviour = crate::psoc_boot::Behaviour::None;
            let mut r = rig(c);
            assert!(r.boot.is_none());
            r.frame(0x94, 0x09, &[]);
            r.enter_bootloader(250);
            r.raw(&packet(cmd::ENTER, &KEY, Check::Sum));
            r.wait(10 * MS);
            r.raw(&[0]);
            r.frame(0x84, 0x05, &[1, 4]);
            r.wait(MS);
            let rx = r.rx(0);
            assert_eq!(rx.len(), 1, "{rx:?}");
            assert!(matches!(&rx[0].1, Rx::Frames(f) if f[0].id == 0x06));
            let mut snap = Vec::new();
            r.b.snapshot(&mut snap).unwrap();
            let d = rig(BootConfig::default());
            let mut d = d;
            d.b.restore(&mut snap.as_slice()).unwrap();
            let mut again = Vec::new();
            d.b.snapshot(&mut again).unwrap();
            assert_eq!(snap, again);
            // and the same sequence on a default peer gives the same bytes
            let mut r2 = rig(BootConfig::default());
            r2.frame(0x94, 0x09, &[]);
            r2.enter_bootloader(250);
            r2.raw(&packet(cmd::ENTER, &KEY, Check::Sum));
            r2.wait(10 * MS);
            r2.raw(&[0]);
            r2.frame(0x84, 0x05, &[1, 4]);
            r2.wait(MS);
            let mut s2 = Vec::new();
            r2.b.snapshot(&mut s2).unwrap();
            assert_eq!(snap, s2);
        }

        /// A snapshot taken mid-bootloader (entered, a row half sent) restores into a peer of
        /// the same configuration and goes on the same.
        #[test]
        fn snapshot_mid_bootloader_goes_on_the_same() {
            let mut a = rig(cfg("fail-verify 2"));
            a.enter_bootloader(250);
            a.cmd(cmd::ENTER, &KEY).unwrap();
            let row: Vec<u8> = (0..120u8).map(|i| i.wrapping_mul(7)).collect();
            a.cmd(cmd::SEND_DATA, &row[..55]).unwrap();
            a.raw(&packet(cmd::SEND_DATA, &row[55..110], Check::Sum)[..9]);
            let mut snap = Vec::new();
            a.b.snapshot(&mut snap).unwrap();
            let mut b = rig(cfg("fail-verify 2"));
            b.b.restore(&mut snap.as_slice()).unwrap();
            let go = |r: &mut Rig| {
                r.raw(&packet(cmd::SEND_DATA, &row[55..110], Check::Sum)[9..]);
                r.wait(10 * MS);
                let sent = r.rx(0);
                let mut p = vec![0, 0x10, 0];
                p.extend_from_slice(&row[110..]);
                let st = r.cmd(cmd::PROGRAM_ROW, &p);
                (sent, st, verify(r, 0, 0x10), verify(r, 0, 0x10))
            };
            let (ga, gb) = (go(&mut a), go(&mut b));
            assert_eq!(ga, gb);
            assert!(matches!(&ga.0[..], [(_, Rx::Raw(b))] if b[1] == 0));
            assert_eq!(ga.1, Some((0, vec![])));
            assert_eq!(ga.2 .1, [row_check(&row)]);
            assert_eq!(ga.3 .1, [row_check(&row) ^ 0xff]);
            // a snapshot without a bootloader does not restore into a peer with one (the
            // config hash keeps the two apart on a board)
            let none = rig(BootConfig::default());
            let mut s0 = Vec::new();
            none.b.snapshot(&mut s0).unwrap();
            assert!(rig(cfg("answer")).b.restore(&mut s0.as_slice()).is_err());
        }

        /// Script inputs while the PSoC is in its bootloader send no frame; in the
        /// application they do.
        #[test]
        fn inputs_in_the_bootloader_send_nothing() {
            let (mut b, log) = bus();
            let sec = add(&mut b, Sec::new());
            let mut d = Dma::with_default_clock(sec);
            let peer = PsocPeer::new(PsocConfig {
                crc_table_addrs: vec![0x1180_1200],
                require_subscription: false,
                boot: cfg("answer"),
                ..PsocConfig::default()
            });
            d.set_endpoint(10, Box::new(peer));
            for i in [Input::Power { mode: 0x12 }, Input::Power { mode: 0x10 }] {
                let (id, data) = i.to_inject();
                d.add_inject(Inject {
                    tx_ch: 10,
                    route: SCRIPT_ROUTE,
                    id,
                    data,
                });
            }
            let link = LinkLog::shared();
            d.set_link(link.clone());
            let dma = add(&mut b, d);
            for (i, t) in table().iter().enumerate() {
                b.write(0x1180_1200 + i as u32, Width::B1, u64::from(*t))
                    .unwrap();
            }
            w32(&mut b, dma::reg(11, dma::ADDRSTART), RING);
            w32(&mut b, dma::reg(11, dma::XCNT), 0x4000);
            w32(&mut b, dma::reg(11, dma::CFG), 0x1007);
            let wire = encode(0x14, 1, 0xee, &[]);
            for (i, x) in wire.iter().enumerate() {
                b.write(TXBUF + i as u32, Width::B1, u64::from(*x)).unwrap();
            }
            w32(&mut b, dma::reg(10, dma::ADDRSTART), TXBUF);
            w32(&mut b, dma::reg(10, dma::XCNT), wire.len() as u32);
            w32(&mut b, dma::reg(10, dma::CFG), 0x10_0005);
            run_events(&mut b, 300 * MS);
            log.borrow_mut().clear();
            b.fire(dma, dma::Token::Inject(0).encode());
            run_events(&mut b, 301 * MS);
            assert!(model_lines(&log)
                .iter()
                .any(|l| l.contains("dropped (not in the application)")));
            let rx = |b: &SystemBus| {
                let _ = b;
                link.borrow()
                    .lines()
                    .into_iter()
                    .filter(|l| l.dir == Dir::Rx)
                    .count()
            };
            assert_eq!(rx(&b), 0);
        }
    }
}
