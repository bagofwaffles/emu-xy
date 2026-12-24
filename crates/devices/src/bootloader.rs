//! The bootloader subset on a bus: the devices of this crate wired together as the reference boot
//! emulator wires its models, with the configuration a scenario supplies.

use crate::dma::{Capture, Dma, Inject};
use crate::flash::NorFlash;
use crate::gpio::Gpio;
use crate::pint::{Pint, PINT0_SID};
use crate::sec::Sec;
use crate::spi0::{FirstByteAnswer, Spi0, STATUS_SID, TOKEN_TX_DMA_DONE, TX_DMA};
use crate::spi2::{Spi2, RX_SID, TX_SID};
use crate::timer::Timer;
use crate::uart::{rx_dma, tx_dma, Rule, Uart, UartPeer};
use crate::util::DEFAULT_CCLK_HZ;
use bus::{BusError, DeviceId, SystemBus};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

/// A serial peer's configuration (the reference's `uart_peer` entry).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UartPeerConfig {
    /// Replies by request id.
    pub rules: BTreeMap<u8, Rule>,
    /// Reply delay in core cycles; `None` for the default.
    pub delay_cycles: Option<u64>,
}

/// Capture sinks a scenario may attach (the reference's `spi0_tx.bin` and `dma_sink` files).
#[derive(Clone, Default)]
pub struct Captures {
    /// Every byte SPI0 sends.
    pub spi0: Option<Rc<RefCell<Vec<u8>>>>,
    /// Every byte a DMA channel's memory-read transfers send, by channel.
    pub dma: BTreeMap<u8, Rc<RefCell<Vec<u8>>>>,
}

/// The scenario's configuration.
#[derive(Clone)]
pub struct Config {
    /// The core clock the devices' cycle delays are expressed at.
    pub cclk_hz: u64,
    /// The SPI flash image (a copy of the user's file; never written back).
    pub flash: Vec<u8>,
    /// The flash's RDID answer.
    pub flash_id: Vec<u8>,
    /// The port inputs at reset, ports A, B, C.
    pub inputs: [u32; 3],
    /// What the SPI0 peer answers the first byte of a selection with.
    pub spi0_answer: u8,
    /// DMA channel to SEC source.
    pub dma_sid: BTreeMap<u8, u32>,
    /// Serial peers by UART.
    pub uart_peers: BTreeMap<u8, UartPeerConfig>,
    /// Unsolicited frames, fired by index with [`crate::dma::Token::Inject`].
    pub injects: Vec<(u8, u8, u8, Vec<u8>)>,
    /// Input source labels, in order (see [`Gpio::add_label`]).
    pub input_labels: Vec<String>,
    /// SEC re-raise delivery.
    pub sec_redeliver: bool,
    /// SEC nesting by priority (`Sec::set_nest`), for a core that obeys SYSCFG.SNEN.
    pub sec_nest: bool,
    /// The GP timers' rule set ([`crate::timer::TimerRules`]; hardware-true by default).
    pub timer_rules: crate::timer::TimerRules,
    /// DMA `STAT` reads as a unit's ([`crate::dma::Dma::set_stat_hardware`]; on by default).
    pub dma_stat_hardware: bool,
    /// The ports' rule set ([`crate::gpio::PortRules`]; hardware-true by default).
    pub port_rules: crate::gpio::PortRules,
    /// The SEC's `SEC0_RAISE` and source-input rules as a unit's ([`Sec::set_hardware`]; on by
    /// default).
    pub sec_hardware: bool,
    /// MDMA0 as a unit's ([`crate::dma::Dma::set_mdma0_hardware`]; on by default).
    pub mdma0_hardware: bool,
    /// Where the guest keeps the teserial CRC-8 table.
    pub crc_table_addr: u32,
    /// DMA completion delay in core cycles.
    pub dma_done_cycles: u64,
    /// MDMA0's rate, when paced (`crate::dma::DmaPacing`; none by default).
    pub dma_pacing: Option<crate::dma::DmaPacing>,
    /// The UARTs' strict behaviours (`crate::dma::UartStrict`, off by default).
    pub uart_strict: crate::dma::UartStrict,
    /// Install [`crate::defaults::STATUS_DEFAULTS`].
    pub status_defaults: bool,
    /// Capture sinks.
    pub captures: Captures,
}

impl Default for Config {
    fn default() -> Self {
        Config::new()
    }
}

impl Config {
    /// The reference's defaults with an empty flash: the DMA sources the bootloader's drivers
    /// enable (SPI0 TX/RX `0x26`/`0x27`, UART0 TX/RX `0x31`/`0x32`, UART1 TX/RX
    /// `0x34`/`0x35`; the reference's `dma_sid`, HRM Table 8-2 sources 38, 39, 49, 50, 52,
    /// 53), no peers, no injections. The devices follow the unit where it and the reference
    /// differ (the timer, DMA `STAT` and port rules; [`Config::reference_compatible`] undoes it).
    pub fn new() -> Config {
        Config {
            cclk_hz: DEFAULT_CCLK_HZ,
            flash: Vec::new(),
            flash_id: NorFlash::default_id(),
            inputs: [0; 3],
            spi0_answer: 0xff,
            dma_sid: [
                (TX_DMA, 0x26),
                (TX_DMA + 1, 0x27),
                (tx_dma(0), 0x31),
                (rx_dma(0), 0x32),
                (tx_dma(1), 0x34),
                (rx_dma(1), 0x35),
            ]
            .into_iter()
            .collect(),
            uart_peers: BTreeMap::new(),
            injects: Vec::new(),
            input_labels: Vec::new(),
            sec_redeliver: true,
            sec_nest: false,
            timer_rules: crate::timer::TimerRules::HardwareTrue,
            dma_stat_hardware: true,
            port_rules: crate::gpio::PortRules::HARDWARE_TRUE,
            sec_hardware: true,
            mdma0_hardware: true,
            crc_table_addr: crate::uart::DEFAULT_CRC_TABLE_ADDR,
            dma_done_cycles: crate::dma::DEFAULT_DONE_CYCLES,
            dma_pacing: None,
            uart_strict: crate::dma::UartStrict::default(),
            status_defaults: true,
            captures: Captures::default(),
        }
    }

    /// The reference boot emulator's readings where a unit and it differ: the GP timers'
    /// reference-compatible rules, DMA `STAT` without the bus widths and with RUN 1, the ports'
    /// three `INEN` registers and `DATA_SET`/`DATA_CLR` as `DATA`, the SEC's raise without its
    /// source inputs and MDMA0 as before (the board's `[strict] hardware_true = false`; the
    /// replay test's setting).
    pub fn reference_compatible(&mut self) {
        self.timer_rules = crate::timer::TimerRules::ReferenceCompatible;
        self.dma_stat_hardware = false;
        self.port_rules = crate::gpio::PortRules::REFERENCE_COMPATIBLE;
        self.sec_hardware = false;
        self.mdma0_hardware = false;
    }
}

/// Wiring a board adds to the subset beyond what the scenario configuration carries: the devices
/// (by the ids they will have after the subset's eight) that stand in for the slave CPU's half of
/// the SPI bridge on a board without the controller-level bridge. Not part of the state; not cloned
/// with the configuration.
#[derive(Default)]
pub struct Extras {
    /// Peripheral endpoints by DMA channel (wrapped in a capture if the configuration captures
    /// that channel).
    pub endpoints: BTreeMap<u8, Box<dyn crate::dma::DmaEndpoint>>,
    /// DMA completion listeners registered *before* the subset's own (SPI0's TF latch), so
    /// they are told first: (channel, device, token). The reference's `evFire`: after a DMA4
    /// completion the bridge's handler runs before the SPI0 status interrupt is raised.
    pub dma_done_first: Vec<(u8, DeviceId, u64)>,
    /// GPIO `DATA_SET` watchers: (port, mask, device, token) ([`Gpio::add_set_listener`]).
    pub gpio_set_listeners: Vec<(u8, u32, DeviceId, u64)>,
    /// GPIO pin listeners: (port, mask, device) ([`Gpio::add_pin_listener`]), a peripheral told
    /// of its pins' level and FER (the slave's SPORT0 of its frame-sync pin).
    pub gpio_pin_listeners: Vec<(u8, u32, DeviceId)>,
    /// Inputs a chip holds low while its enable is driven low: (port, the enable, the inputs)
    /// ([`Gpio::add_held_low`]).
    pub gpio_held_low: Vec<(u8, u32, u32)>,
    /// PINT `INV_SET` watchers: (block, mask, device, token) ([`Pint::add_inv_set_listener`]).
    pub pint_inv_set_listeners: Vec<(u8, u32, DeviceId, u64)>,
    /// SPI0's far end in place of the scenario's [`FirstByteAnswer`] (the two-core board:
    /// `bridge::LinkPeer`, the slave's SPI2 over the shared link).
    pub spi0_peer: Option<Box<dyn crate::spi0::Spi0Peer>>,
    /// A device in the SPI2 slot (id base+5) in place of the flash controller (the slave CPU, whose
    /// SPI2 is the bridge's SPI slave, `spi::Spi`).
    pub spi2: Option<Box<dyn bus::Device>>,
    /// GPIO listeners told of every output or FER change ([`Gpio::add_listener`]): a
    /// `bridge::PinMirror`.
    pub gpio_listeners: Vec<DeviceId>,
    /// More `SEC0_END` retire listeners: (sid, device) ([`Sec::add_retire_listener`]).
    pub sec_retire_listeners: Vec<(u32, DeviceId)>,
    /// Paced DMA channels: (channel, peripheral) ([`Dma::set_paced`]).
    pub dma_paced: Vec<(u8, DeviceId)>,
    /// A device in the SPI0 slot (id base+6) in place of the scripted `spi0` (the OS board: the
    /// master end of the bridge, `spi::Spi` in `Role::Master`, which tells the slave's SPI2 of
    /// every burst through the machine's timeline). With it, `spi0_peer` is unused and the subset's
    /// DMA4 done listener for `spi0` is not registered (the channel is paced). It is also told of
    /// PA6's level and FER (`Gpio::add_pin_listener`): PA6's function 2 is `SPI0_RDY` (data sheet
    /// Table 8), the input of the master's flow-control stall.
    pub spi0: Option<Box<dyn bus::Device>>,
    /// Build the PINT with PINT2 (`Pint::with_pint2`, SEC source `0x16` retired to it) for a
    /// board running the OS; the default keeps the reference's two blocks (`pint.rs`).
    pub pint2: bool,
    /// The device that streams MDMA0's pairs (`crate::mdma::Mdma`, from `chip::install`), for
    /// [`Dma::set_mdma0`]; without it DMA16/17 stay generic channels.
    pub mdma0: Option<DeviceId>,
    /// The capture of UART0/1's bytes ([`Dma::set_link`], `link.log`), if the board keeps one.
    pub link: Option<crate::link::LinkCapture>,
}

/// The installed devices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ids {
    /// [`Sec`].
    pub sec: DeviceId,
    /// [`Gpio`].
    pub gpio: DeviceId,
    /// [`Pint`].
    pub pint: DeviceId,
    /// [`Timer`].
    pub timer: DeviceId,
    /// [`Dma`].
    pub dma: DeviceId,
    /// [`Spi2`].
    pub spi2: DeviceId,
    /// [`Spi0`].
    pub spi0: DeviceId,
    /// [`Uart`].
    pub uart: DeviceId,
    /// Input label to index, for [`Gpio::input_token`].
    pub input_labels: BTreeMap<String, usize>,
}

/// Install the subset on `bus` (ids are consecutive from the bus's current count), apply the
/// status defaults, and reset the devices.
pub fn install(bus: &mut SystemBus, cfg: Config) -> Result<Ids, BusError> {
    install_with(bus, cfg, Extras::default())
}

/// [`install`] with a board's extra wiring.
pub fn install_with(bus: &mut SystemBus, cfg: Config, extras: Extras) -> Result<Ids, BusError> {
    let base = bus.device_count() as u16;
    let id = |k: u16| DeviceId(base + k);
    let ids = Ids {
        sec: id(0),
        gpio: id(1),
        pint: id(2),
        timer: id(3),
        dma: id(4),
        spi2: id(5),
        spi0: id(6),
        uart: id(7),
        input_labels: cfg
            .input_labels
            .iter()
            .enumerate()
            .map(|(i, l)| (l.clone(), i))
            .collect(),
    };

    let mut sec = Sec::new();
    sec.set_redeliver(cfg.sec_redeliver);
    sec.set_nest(cfg.sec_nest);
    sec.set_hardware(cfg.sec_hardware);
    sec.add_retire_listener(TX_SID, ids.spi2);
    sec.add_retire_listener(RX_SID, ids.spi2);
    sec.add_retire_listener(STATUS_SID, ids.spi0);
    sec.add_retire_listener(PINT0_SID, ids.pint);
    sec.add_retire_listener(PINT0_SID + 1, ids.pint);
    if extras.pint2 {
        sec.add_retire_listener(PINT0_SID + 2, ids.pint);
    }
    for &(sid, dev) in &extras.sec_retire_listeners {
        sec.add_retire_listener(sid, dev);
    }

    let mut gpio = Gpio::new(cfg.inputs);
    gpio.set_rules(cfg.port_rules);
    for l in &cfg.input_labels {
        gpio.add_label(l);
    }
    gpio.set_pint(ids.pint);
    for &dev in &extras.gpio_listeners {
        gpio.add_listener(dev);
    }
    for &(port, mask, dev, token) in &extras.gpio_set_listeners {
        gpio.add_set_listener(port, mask, dev, token);
    }
    if extras.spi0.is_some() {
        gpio.add_pin_listener(crate::gpio::PORT_A, crate::spi::RDY_PIN_MASK, ids.spi0);
    }
    for &(port, mask, dev) in &extras.gpio_pin_listeners {
        gpio.add_pin_listener(port, mask, dev);
    }
    for &(port, output, inputs) in &extras.gpio_held_low {
        gpio.add_held_low(port, output, inputs);
    }

    let mut pint = if extras.pint2 {
        Pint::with_pint2(ids.sec)
    } else {
        Pint::new(ids.sec)
    };
    for &(n, mask, dev, token) in &extras.pint_inv_set_listeners {
        pint.add_inv_set_listener(n, mask, dev, token);
    }
    let mut timer = Timer::new(ids.sec, cfg.cclk_hz);
    timer.set_rules(cfg.timer_rules);

    let mut dma = Dma::new(ids.sec, cfg.cclk_hz);
    dma.set_done_cycles(cfg.dma_done_cycles);
    dma.set_pacing(cfg.dma_pacing);
    dma.set_uart_strict(cfg.uart_strict);
    dma.set_stat_hardware(cfg.dma_stat_hardware);
    dma.set_mdma0_hardware(cfg.mdma0_hardware);
    for (&ch, &sid) in &cfg.dma_sid {
        dma.set_sid(ch, sid);
    }
    for &(ch, dev, token) in &extras.dma_done_first {
        dma.add_done_listener(ch, dev, token);
    }
    if extras.spi0.is_none() {
        dma.add_done_listener(TX_DMA, ids.spi0, TOKEN_TX_DMA_DONE);
    }
    for &(ch, dev) in &extras.dma_paced {
        dma.set_paced(ch, dev);
    }
    if let Some(mdma) = extras.mdma0 {
        dma.set_mdma0(mdma);
    }
    if let Some(link) = extras.link {
        dma.set_link(link);
    }
    let mut endpoints: BTreeMap<u8, Box<dyn crate::dma::DmaEndpoint>> = extras.endpoints;
    for (&u, pc) in &cfg.uart_peers {
        let mut peer = UartPeer::new(u);
        for (&req, rule) in &pc.rules {
            peer.add_rule(req, rule.clone());
        }
        if let Some(d) = pc.delay_cycles {
            peer.set_delay_cycles(d);
        }
        peer.set_crc_table_addr(cfg.crc_table_addr);
        endpoints.insert(tx_dma(u), Box::new(peer));
    }
    for (&ch, sink) in &cfg.captures.dma {
        let inner = endpoints.remove(&ch);
        endpoints.insert(ch, Box::new(Capture::new(sink.clone(), inner)));
    }
    for (ch, ep) in endpoints {
        dma.set_endpoint(ch, ep);
    }
    // the UARTs' register path (THR, RBR) reaches the same peers (`uart.rs`)
    dma.set_pio(ids.uart);
    for (u, route, id, data) in &cfg.injects {
        dma.add_inject(Inject {
            tx_ch: tx_dma(*u),
            route: *route,
            id: *id,
            data: data.clone(),
        });
    }

    let spi2: Box<dyn bus::Device> = match extras.spi2 {
        Some(d) => d,
        None => Box::new(Spi2::new(NorFlash::new(cfg.flash, cfg.flash_id), ids.sec)),
    };
    let spi0: Box<dyn bus::Device> = match extras.spi0 {
        Some(d) => d,
        None => {
            let peer = extras
                .spi0_peer
                .unwrap_or_else(|| Box::new(FirstByteAnswer::new(cfg.spi0_answer)));
            let mut spi0 = Spi0::new(peer, ids.sec);
            if let Some(c) = &cfg.captures.spi0 {
                spi0.set_capture(c.clone());
            }
            Box::new(spi0)
        }
    };

    assert_eq!(bus.add_device(Box::new(sec))?, ids.sec);
    assert_eq!(bus.add_device(Box::new(gpio))?, ids.gpio);
    assert_eq!(bus.add_device(Box::new(pint))?, ids.pint);
    assert_eq!(bus.add_device(Box::new(timer))?, ids.timer);
    assert_eq!(bus.add_device(Box::new(dma))?, ids.dma);
    assert_eq!(bus.add_device(spi2)?, ids.spi2);
    assert_eq!(bus.add_device(spi0)?, ids.spi0);
    let mut uart = Uart::with_dma(ids.dma);
    uart.set_gate(cfg.uart_strict.gate);
    uart.set_sec(ids.sec);
    assert_eq!(bus.add_device(Box::new(uart))?, ids.uart);
    if cfg.status_defaults {
        crate::defaults::install_status_defaults(bus);
    }
    bus.reset_devices();
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::*;
    use crate::{dma, gpio, sec, spi0, spi2, timer};

    /// The subset installed, then the shape of the bootloader's `boot_spi_init` and the
    /// slave's first boot byte across SPI2 (flash read) and SPI0, with the SEC, a timer tick
    /// and a bridge-style input all on one bus.
    #[test]
    fn installed_subset_runs_the_init_shapes_together() {
        let (mut b, log) = bus();
        let mut cfg = Config::new();
        // the reference's run, which this subset reproduces: its readings (the PA2 strap in
        // `DATA` with its `INEN` clear, the timer's tick a period after the start)
        cfg.reference_compatible();
        cfg.flash = (0..0x1_0000u32).map(|i| (i & 0xff) as u8).collect();
        cfg.inputs = [0x4, 0, 0x20];
        cfg.input_labels = vec!["bridge pa6".into(), "bridge attention".into()];
        let cap = Rc::new(RefCell::new(Vec::new()));
        cfg.captures.spi0 = Some(cap.clone());
        let ids = install(&mut b, cfg).unwrap();
        assert_eq!(ids.uart, DeviceId(7));
        assert_eq!(b.device_count(), 8);
        assert_eq!(r32(&mut b, crate::defaults::RCU0_STAT), 0x100);
        assert_eq!(r32(&mut b, gpio::reg(gpio::PORT_A, gpio::DATA)), 0x4);
        // SEC and the timer tick
        w32(&mut b, sec::CCTL0, 1);
        w32(&mut b, sec::GCTL, 1);
        w32(&mut b, sec::SCTL0 + 8 * 0x12, sec::SCTL_SEN_IEN);
        w32(&mut b, timer::cfg(7), 0x2c);
        w32(&mut b, timer::per(7), 100_000);
        w32(&mut b, timer::RUN_SET, 0x80);
        run_events(&mut b, 1_000_000);
        assert_eq!(model_lines(&log), ["timer7 tick", "sec raise 12"]);
        assert_eq!(r32(&mut b, sec::CEC_SID), 0x12);
        w32(&mut b, sec::END, 0x12);
        w32(&mut b, timer::RUN_CLR, 0x80);
        // SPI2 polled read of one flash byte at 0x88000 (the slave's slot)
        w32(&mut b, spi2::CTL, 3);
        w32(&mut b, spi2::TXCTL, 0x10d);
        w32(&mut b, spi2::RXCTL, 0x9);
        w32(&mut b, spi2::SLVSEL, 0x2);
        for c in [0x03u32, 0x08, 0x80, 0x00, 0] {
            w32(&mut b, spi2::TWC, 1);
            w32(&mut b, spi2::RWC, 1);
            w32(&mut b, spi2::TFIFO, c);
            w32(&mut b, spi2::STAT, spi2::STAT_TF);
            r32(&mut b, spi2::RFIFO);
        }
        w32(&mut b, spi2::SLVSEL, 0x202);
        // SPI0: the boot command to the slave
        w32(&mut b, spi0::SLVSEL, 0x8);
        w32(&mut b, spi0::TFIFO, 0x03);
        assert_eq!(r32(&mut b, spi0::RFIFO), 0xff);
        w32(&mut b, spi0::SLVSEL, 0x808);
        assert_eq!(
            model_lines(&log),
            ["flash 03 n=5 at 088000", "spi0 select", "spi0 deselect 1"]
        );
        assert_eq!(cap.borrow().as_slice(), &[3]);
        // an input event by label, through the GPIO into the PINT
        let l = ids.input_labels["bridge pa6"];
        b.fire(ids.gpio, Gpio::input_token(gpio::PORT_A, 0x40, true, l));
        assert_eq!(model_lines(&log), ["bridge pa6 high"]);
        // the DMA done listener reaches SPI0
        w32(&mut b, dma::reg(spi0::TX_DMA, dma::XCNT), 0);
        w32(&mut b, dma::reg(spi0::TX_DMA, dma::CFG), 0x1);
        run_events(&mut b, 2_000_000);
        assert_eq!(model_lines(&log), ["dma4", "dma4 done"]);
        assert_eq!(r32(&mut b, spi0::ILAT), spi0::STAT_TF);
        // a second install on the same bus is refused: the claims overlap
        assert!(install(&mut b, Config::new()).is_err());
    }

    /// The installed UART has the SEC: an unsolicited 15-byte frame from UART0's peer, with
    /// nobody reading `RBR`, overruns the 9-stage buffer and latches `OE`. With `IMSK.ELSI`
    /// clear nothing is raised (the factory path, which never sets it); with it set the
    /// status source `0x30` (HRM Table 8-2) is raised and taken.
    #[test]
    fn installed_uart_raises_its_status_source_on_overrun_when_unmasked() {
        let (mut b, log) = bus();
        let mut cfg = Config::new();
        cfg.uart_peers.insert(0, UartPeerConfig::default());
        cfg.injects = vec![(0, 0x41, 0x42, vec![1; 9])];
        let ids = install(&mut b, cfg).unwrap();
        w32(&mut b, sec::CCTL0, 1);
        w32(&mut b, sec::GCTL, 1);
        w32(&mut b, sec::SCTL0 + 8 * 0x30, sec::SCTL_SEN_IEN);
        let stat = crate::uart::reg(0, crate::uart::STAT);
        let inject = |b: &mut bus::SystemBus, until: u64| {
            b.fire(ids.dma, dma::Token::Inject(0).encode());
            run_events(b, until);
            let lines = model_lines(&log);
            assert!(
                lines.iter().any(|l| l.starts_with("uart0 rx ")),
                "{lines:?}"
            );
            lines
        };
        // masked: the overrun latches OE and raises nothing
        let lines = inject(&mut b, 1_000_000);
        assert!(!lines.iter().any(|l| l.starts_with("sec")), "{lines:?}");
        assert_eq!(
            r32(&mut b, stat) & crate::uart::STAT_OE,
            crate::uart::STAT_OE
        );
        assert_eq!(r32(&mut b, sec::CEC_SID), 0);
        // drain and clear, then unmask ELSI: the next overrun raises 0x30
        while r32(&mut b, stat) & crate::uart::STAT_DR != 0 {
            r32(&mut b, crate::uart::reg(0, crate::uart::RBR));
        }
        w32(&mut b, stat, crate::uart::STAT_OE);
        w32(
            &mut b,
            crate::uart::reg(0, crate::uart::IMSK_SET),
            crate::uart::IMSK_ELSI,
        );
        let lines = inject(&mut b, 2_000_000);
        assert!(lines.iter().any(|l| l == "sec raise 30"), "{lines:?}");
        assert_eq!(r32(&mut b, sec::CEC_SID), 0x30);
    }
}
