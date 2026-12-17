//! The host side of the cable: a small USB host stack that enumerates the emulated device through
//! [`HostPort`] and then serves its functions through pluggable class bridges.
//!
//! Sources: USB 2.0 (chapter 9 for enumeration and the standard requests, §8.5 for the transaction
//! rules, §7.1.7.3 and §9.2.6 for the timings), the class specifications cited in each bridge, and
//! what the bootloader's smxUSBD stack is observed to present (marked
//! `// observed:`). Nothing here comes from teenage engineering's images.
//!
//! **Enumeration** ([`Host`], USB 2.0 §9.1.2): wait for the device to attach and debounce
//! (`TATTDB`, 100 ms, §7.1.7.3), bus reset with the high-speed chirp offered, reset recovery
//! (`TRSTRCY`, 10 ms), GET_DESCRIPTOR(DEVICE) at address 0 for `bMaxPacketSize0`, SET_ADDRESS,
//! the 2 ms SET_ADDRESS recovery (§9.2.6.3), GET_DESCRIPTOR(DEVICE) in full, GET_DESCRIPTOR
//! (CONFIGURATION) for 9 bytes and then for `wTotalLength`, once per configuration the device
//! descriptor counts (`bNumConfigurations`, descriptor indices 0 to n-1, §9.4.3), the bridges'
//! bind on the chosen one, then SET_CONFIGURATION with that one's `bConfigurationValue`
//! (§9.4.7). [`Host::with_configuration`] chooses by 1-based ordinal (descriptor index plus
//! one); the default is the first.
//!
//! **Bridges** ([`ClassBridge`]): after the configuration is read each bridge is offered it and
//! claims the interfaces it serves; interfaces no bridge claims are left alone. A bridge queues
//! class control requests for the one EP0 the host runs ([`control`]) and does its bulk work
//! through a [`BulkIo`]. Bridges: [`cdc`] (CDC ACM), [`msc`] (mass storage, bulk-only),
//! [`midi`] (USB-MIDI 1.0). MTP and host mode (the OS as the USB host) are not here.
//!
//! **Timing and determinism.** The host runs only inside the controller's peer polls
//! ([`super::peer`]). A NAK is retried after [`HostTiming::retry_ns`] (one high-speed
//! microframe) and an endpoint polled for data that may never come (CDC, MIDI IN) after
//! [`HostTiming::idle_ns`]; a controller kick polls earlier. A front end that puts data into a
//! bridge's pipe or queue fires [`super::input_host_wake`] so the host looks at once.
//!
//! **Periodic streams.** While a bound bridge has isochronous streams open
//! ([`ClassBridge::periodic`], the [`uac`] bridge after its SET_INTERFACE), the host sends a SOF
//! every microframe (125 µs; every frame, 1 ms, at full speed) and gives the bridge the
//! microframe for its isochronous transactions ([`ClassBridge::frame`]). Without one no SOF is
//! sent, as before.
//!
//! **Not modelled.** Data toggles ([`HostPort`] has none), SOF outside periodic streams,
//! suspend, string descriptors, other-speed configurations, the CDC notification endpoint,
//! interrupt endpoint scheduling (`bInterval`).

pub mod cdc;
pub mod control;
pub mod desc;
pub mod midi;
pub mod msc;
pub mod script;
#[cfg(test)]
mod tests;
pub mod uac;

use super::peer::{Handshake, HostPeer, HostPort, InResponse};
use control::{ControlRequest, ControlResult, ControlXfer, SetupPacket, Step};
use cpu_api::snap::{invalid, SnapRead, SnapWrite};
use desc::{Configuration, DeviceDescriptor};
use std::cell::RefCell;
use std::io::{Read, Write};
use std::rc::Rc;

/// A high-speed microframe (USB 2.0 §8.4.3.1); a full-speed frame is eight.
pub const UFRAME_NS: u64 = 125_000;

/// Largest byte string a host snapshot holds (a sanity bound on restore).
const SNAP_MAX: usize = 1 << 24;

pub(crate) fn put_vec(w: &mut dyn Write, v: &[u8]) -> std::io::Result<()> {
    w.put_bytes(v)
}

pub(crate) fn get_vec(r: &mut dyn Read) -> std::io::Result<Vec<u8>> {
    r.get_bytes(SNAP_MAX)
}

/// The host's timing, in emulated ns. The defaults are the USB 2.0 values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostTiming {
    /// Attach to reset (`TATTDB`, §7.1.7.3).
    pub attach_debounce_ns: u64,
    /// Reset to the first request (`TRSTRCY`, §7.1.7.5, §9.2.6.2).
    pub reset_recovery_ns: u64,
    /// SET_ADDRESS status to the first request at the new address (§9.2.6.3).
    pub set_address_recovery_ns: u64,
    /// A NAK on a transfer the host is waiting for is retried after this (a microframe, §8.4.3.1).
    pub retry_ns: u64,
    /// An IN endpoint polled for data that may not come is polled again after this (a frame).
    pub idle_ns: u64,
    /// Offer the high-speed chirp at reset.
    pub high_speed: bool,
}

impl Default for HostTiming {
    fn default() -> HostTiming {
        HostTiming {
            attach_debounce_ns: 100_000_000,
            reset_recovery_ns: 10_000_000,
            set_address_recovery_ns: 2_000_000,
            retry_ns: 125_000,
            idle_ns: 1_000_000,
            high_speed: true,
        }
    }
}

/// Where the host is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostState {
    /// No device on the bus.
    Detached,
    /// Attached; enumerating.
    Enumerating,
    /// SET_CONFIGURATION done: the bridges run.
    Configured,
    /// Enumeration failed; the host waits for the device to detach.
    Failed,
}

/// What the host learnt, for the front end and for tests.
#[derive(Clone, Debug)]
pub struct HostInfo {
    pub state: HostState,
    pub address: u8,
    pub device: Option<DeviceDescriptor>,
    /// The chosen configuration's descriptor set as read.
    pub config_raw: Vec<u8>,
    /// Every configuration's descriptor set, by descriptor index.
    pub configs_raw: Vec<Vec<u8>>,
    /// The names of the bridges that bound, with the interfaces each claimed.
    pub bound: Vec<(String, Vec<u8>)>,
    /// Interfaces (number, class) no bridge claimed.
    pub unclaimed: Vec<(u8, u8)>,
    /// What happened, in order: one line per enumeration step and failure.
    pub events: Vec<String>,
}

/// A shared view of [`HostInfo`].
#[derive(Clone)]
pub struct HostHandle(Rc<RefCell<HostInfo>>);

impl HostHandle {
    pub fn info(&self) -> HostInfo {
        self.0.borrow().clone()
    }
    pub fn state(&self) -> HostState {
        self.0.borrow().state
    }
    pub fn events(&self) -> Vec<String> {
        self.0.borrow().events.clone()
    }
}

/// The bus as a bound bridge sees it: its device's address is filled in.
pub struct BulkIo<'a> {
    port: &'a mut dyn HostPort,
    addr: u8,
    timing: HostTiming,
}

impl BulkIo<'_> {
    pub fn now_ns(&self) -> u64 {
        self.port.now_ns()
    }
    pub fn timing(&self) -> HostTiming {
        self.timing
    }
    /// An IN token to endpoint number `ep` (the low 4 bits of the address).
    pub fn in_token(&mut self, ep: u8) -> InResponse {
        self.port.in_token(self.addr, ep & 0x0f)
    }
    /// An OUT transaction to endpoint number `ep`.
    pub fn out_token(&mut self, ep: u8, data: &[u8]) -> Handshake {
        self.port.out_token(self.addr, ep & 0x0f, data)
    }
}

/// A class driver on the host side, serving one function of the device.
pub trait ClassBridge {
    /// A short name for logs.
    fn name(&self) -> &str;
    /// Offered the configuration before it is set: claim the interfaces this bridge serves and
    /// return their numbers (empty: not bound). Must depend only on `config`, since a restore
    /// binds again before [`ClassBridge::restore`].
    fn bind(&mut self, config: &Configuration) -> Vec<u8>;
    /// The device went away or was reset: drop everything in flight.
    fn unbind(&mut self);
    /// A control request to run now, if any; asked whenever EP0 is free.
    fn next_control(&mut self) -> Option<ControlRequest>;
    /// The end of the request [`ClassBridge::next_control`] gave.
    fn control_done(&mut self, result: ControlResult);
    /// Bulk work. Returns the delay to the next poll it wants, or `None` when idle.
    fn poll(&mut self, io: &mut BulkIo<'_>) -> Option<u64>;
    /// The bridge has periodic (isochronous) streams open: while any bound bridge says so, the
    /// host sends a SOF every (micro)frame and calls [`ClassBridge::frame`] after it.
    fn periodic(&self) -> bool {
        false
    }
    /// The start of microframe `uframe` (125 µs units of guest time; at full speed only every
    /// eighth is seen), right after its SOF: the bridge's isochronous transactions for it.
    fn frame(&mut self, _io: &mut BulkIo<'_>, _uframe: u64) {}
    /// The in-flight state (not what [`ClassBridge::bind`] derives from the configuration).
    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()>;
    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()>;
}

/// Enumeration steps, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Detached,
    Debounce,
    ResetRecovery,
    GetDevice0,
    SetAddress,
    AddressRecovery,
    GetDevice,
    GetConfigHead,
    GetConfig,
    SetConfiguration,
    Configured,
    Failed,
}

const PHASES: [Phase; 12] = [
    Phase::Detached,
    Phase::Debounce,
    Phase::ResetRecovery,
    Phase::GetDevice0,
    Phase::SetAddress,
    Phase::AddressRecovery,
    Phase::GetDevice,
    Phase::GetConfigHead,
    Phase::GetConfig,
    Phase::SetConfiguration,
    Phase::Configured,
    Phase::Failed,
];

/// EP0's packet size before the device descriptor says: 64, the only size a high-speed device
/// may use (USB 2.0 §5.5.3), and the largest a full-speed one may; a shorter packet ends the
/// first GET_DESCRIPTOR's data stage either way.
const MAXP0_FIRST: u16 = 64;

/// The address the host gives the device.
pub const DEVICE_ADDRESS: u8 = 1;

/// A control transfer still running: leave the poll and come back after `retry` (a NAK).
trait OrWait {
    fn or_wait(self, retry: u64) -> Result<ControlResult, Option<u64>>;
}

impl OrWait for Option<ControlResult> {
    fn or_wait(self, retry: u64) -> Result<ControlResult, Option<u64>> {
        self.ok_or(Some(retry))
    }
}

/// The host stack, a [`HostPeer`].
pub struct Host {
    timing: HostTiming,
    phase: Phase,
    /// The end of the current wait (debounce, recovery).
    wake: u64,
    addr: u8,
    maxp0: u16,
    config_len: u16,
    config_raw: Vec<u8>,
    /// The configuration to set, a 1-based ordinal (board configuration, not snapshotted).
    choice: u8,
    /// The descriptor index being read.
    cfg_index: u8,
    /// The descriptor sets read so far, by index.
    configs: Vec<Vec<u8>>,
    ctl: Option<ControlXfer>,
    /// The bridge whose request `ctl` is; `None` for the host's own.
    ctl_owner: Option<usize>,
    bridges: Vec<Box<dyn ClassBridge>>,
    /// The last microframe a SOF went out in, while a bridge streams.
    last_uframe: Option<u64>,
    /// Which bridges bound.
    active: Vec<bool>,
    info: Rc<RefCell<HostInfo>>,
    /// The end of a SET_CONFIGURATION the front end asked for ([`Host::set_configuration`]):
    /// the value and the result, taken by [`Host::take_set_configuration`] in the poll it
    /// ended in (so never in a snapshot).
    own_done: Option<(u8, Result<(), String>)>,
}

impl Host {
    pub fn new(timing: HostTiming) -> (Host, HostHandle) {
        let info = Rc::new(RefCell::new(HostInfo {
            state: HostState::Detached,
            address: 0,
            device: None,
            config_raw: Vec::new(),
            configs_raw: Vec::new(),
            bound: Vec::new(),
            unclaimed: Vec::new(),
            events: Vec::new(),
        }));
        let h = Host {
            timing,
            phase: Phase::Detached,
            wake: 0,
            addr: 0,
            maxp0: MAXP0_FIRST,
            config_len: 0,
            config_raw: Vec::new(),
            choice: 1,
            cfg_index: 0,
            configs: Vec::new(),
            ctl: None,
            ctl_owner: None,
            bridges: Vec::new(),
            last_uframe: None,
            active: Vec::new(),
            info: info.clone(),
            own_done: None,
        };
        (h, HostHandle(info))
    }

    /// Set the configuration with 1-based ordinal `n` (descriptor index `n - 1`) instead of the
    /// first. A device that offers fewer fails enumeration with an event saying so.
    pub fn with_configuration(mut self, n: u8) -> Host {
        self.choice = n;
        self
    }

    /// Add a class bridge; bridges are offered the configuration in the order they were added.
    pub fn with_bridge(mut self, b: Box<dyn ClassBridge>) -> Host {
        self.bridges.push(b);
        self.active.push(false);
        self
    }

    /// A bus reset now, the input script's `usb reset`: the bridges let the device go, and the
    /// next poll resets the bus (USB 2.0 §7.1.7.5) and enumerates again as after an attach,
    /// without the attach debounce. False, and nothing done, while detached.
    pub fn reset_bus(&mut self) -> bool {
        if self.phase == Phase::Detached {
            return false;
        }
        self.event("reset requested");
        self.drop_device();
        self.wake = 0;
        self.set_phase(Phase::Debounce);
        true
    }

    /// The device is configured and EP0 is free: [`Host::set_configuration`] can start.
    pub fn ep0_free(&self) -> bool {
        self.phase == Phase::Configured && self.ctl.is_none()
    }

    /// Start SET_CONFIGURATION(`value`) on EP0 at `now` (the input script's `usb config`;
    /// [`Host::ep0_free`] first). When it ends the bridges are bound afresh to the
    /// configuration with that `bConfigurationValue` (none for 0, USB 2.0 §9.4.7, or for a
    /// value the host has no descriptor for), and [`Host::take_set_configuration`] has the
    /// result.
    pub fn set_configuration(&mut self, value: u8, now: u64) {
        self.ctl = Some(ControlXfer::new(
            ControlRequest::new(SetupPacket::set_configuration(value)),
            now,
        ));
        self.ctl_owner = None;
    }

    /// The front end's SET_CONFIGURATION that ended in this poll: its value and result.
    pub fn take_set_configuration(&mut self) -> Option<(u8, Result<(), String>)> {
        self.own_done.take()
    }

    /// A front-end SET_CONFIGURATION(`value`) ended with `r`.
    fn configured_again(&mut self, value: u8, r: ControlResult) {
        if let Err(e) = r {
            // a request error leaves the device as it was (USB 2.0 §9.4.7)
            self.event(format!("SET_CONFIGURATION({value}): {e:?}"));
            self.own_done = Some((value, Err(format!("{e:?}"))));
            return;
        }
        self.last_uframe = None;
        for (b, a) in self.bridges.iter_mut().zip(&mut self.active) {
            if *a {
                b.unbind();
            }
            *a = false;
        }
        let found = self
            .configs
            .iter()
            .filter_map(|d| Configuration::parse(d).ok().map(|c| (c, d)))
            .find(|(c, _)| value != 0 && c.value == value)
            .map(|(c, d)| (c, d.clone()));
        match found {
            Some((cfg, d)) => {
                self.config_raw = d.clone();
                self.info.borrow_mut().config_raw = d;
                self.bind_all(&cfg);
                self.event(format!("configured {value} again"));
            }
            None => {
                self.config_raw.clear();
                let mut i = self.info.borrow_mut();
                i.config_raw.clear();
                i.bound.clear();
                i.unclaimed.clear();
                drop(i);
                self.event(format!("configuration {value}: no bridge bound"));
            }
        }
        self.own_done = Some((value, Ok(())));
    }

    fn event(&self, s: impl Into<String>) {
        self.info.borrow_mut().events.push(s.into());
    }

    fn set_phase(&mut self, p: Phase) {
        self.phase = p;
        let st = match p {
            Phase::Detached => HostState::Detached,
            Phase::Configured => HostState::Configured,
            Phase::Failed => HostState::Failed,
            _ => HostState::Enumerating,
        };
        let mut i = self.info.borrow_mut();
        i.state = st;
        i.address = self.addr;
    }

    fn fail(&mut self, what: &str) {
        self.event(format!("failed: {what}"));
        self.ctl = None;
        self.set_phase(Phase::Failed);
    }

    fn drop_device(&mut self) {
        self.last_uframe = None;
        for (b, a) in self.bridges.iter_mut().zip(&mut self.active) {
            if *a {
                b.unbind();
            }
            *a = false;
        }
        self.ctl = None;
        self.ctl_owner = None;
        self.addr = 0;
        self.maxp0 = MAXP0_FIRST;
        self.config_raw.clear();
        self.cfg_index = 0;
        self.configs.clear();
        let mut i = self.info.borrow_mut();
        i.device = None;
        i.config_raw.clear();
        i.configs_raw.clear();
        i.bound.clear();
        i.unclaimed.clear();
    }

    /// Run the host's own request for this phase; `Some` when it ended.
    fn own_control(&mut self, port: &mut dyn HostPort, req: SetupPacket) -> Option<ControlResult> {
        let now = port.now_ns();
        let x = self
            .ctl
            .get_or_insert_with(|| ControlXfer::new(ControlRequest::new(req), now));
        match x.step(port, self.addr, self.maxp0) {
            Step::Pending => None,
            Step::Done(r) => {
                self.ctl = None;
                Some(r)
            }
        }
    }

    fn bind_all(&mut self, cfg: &Configuration) {
        let mut claimed: Vec<u8> = Vec::new();
        let mut bound = Vec::new();
        for (b, a) in self.bridges.iter_mut().zip(&mut self.active) {
            let got = b.bind(cfg);
            *a = !got.is_empty();
            if *a {
                claimed.extend(&got);
                bound.push((b.name().to_string(), got));
            }
        }
        let mut unclaimed: Vec<(u8, u8)> = cfg
            .interfaces
            .iter()
            .filter(|i| i.alternate == 0 && !claimed.contains(&i.number))
            .map(|i| (i.number, i.class))
            .collect();
        unclaimed.dedup();
        let mut i = self.info.borrow_mut();
        i.bound = bound;
        i.unclaimed = unclaimed;
    }

    /// One step of enumeration: `Ok` to go on to the next, `Err(delay)` to leave the poll.
    fn enumerate(&mut self, port: &mut dyn HostPort) -> Result<(), Option<u64>> {
        let now = port.now_ns();
        let t = self.timing;
        match self.phase {
            Phase::Detached => {
                self.event("attach");
                self.wake = now + t.attach_debounce_ns;
                self.set_phase(Phase::Debounce);
            }
            Phase::Debounce => {
                if now < self.wake {
                    return Err(Some(self.wake - now));
                }
                port.bus_reset(t.high_speed);
                self.event("reset");
                self.addr = 0;
                self.wake = now + t.reset_recovery_ns;
                self.set_phase(Phase::ResetRecovery);
            }
            Phase::ResetRecovery | Phase::AddressRecovery => {
                if now < self.wake {
                    return Err(Some(self.wake - now));
                }
                if self.phase == Phase::AddressRecovery {
                    self.addr = DEVICE_ADDRESS;
                    self.set_phase(Phase::GetDevice);
                } else {
                    self.set_phase(Phase::GetDevice0);
                }
            }
            Phase::GetDevice0 | Phase::GetDevice => {
                let len = if self.phase == Phase::GetDevice0 {
                    64
                } else {
                    18
                };
                let req = SetupPacket::get_descriptor(control::DESC_DEVICE, 0, len);
                match self.own_control(port, req).or_wait(t.retry_ns)? {
                    Ok(d) => {
                        let Some(dd) = DeviceDescriptor::parse(&d) else {
                            self.fail("device descriptor");
                            return Err(None);
                        };
                        self.event(format!("device descriptor {} bytes", d.len()));
                        if self.phase == Phase::GetDevice0 {
                            self.maxp0 = u16::from(dd.max_packet0);
                            self.set_phase(Phase::SetAddress);
                        } else {
                            self.info.borrow_mut().device = Some(dd);
                            self.cfg_index = 0;
                            self.configs.clear();
                            self.set_phase(Phase::GetConfigHead);
                        }
                    }
                    Err(e) => {
                        self.fail(&format!("GET_DESCRIPTOR(DEVICE): {e:?}"));
                        return Err(None);
                    }
                }
            }
            Phase::SetAddress => {
                match self
                    .own_control(port, SetupPacket::set_address(DEVICE_ADDRESS))
                    .or_wait(t.retry_ns)?
                {
                    Ok(_) => {
                        self.event(format!("address {DEVICE_ADDRESS}"));
                        self.wake = now + t.set_address_recovery_ns;
                        self.set_phase(Phase::AddressRecovery);
                    }
                    Err(e) => {
                        self.fail(&format!("SET_ADDRESS: {e:?}"));
                        return Err(None);
                    }
                }
            }
            Phase::GetConfigHead | Phase::GetConfig => {
                let len = if self.phase == Phase::GetConfigHead {
                    9
                } else {
                    self.config_len
                };
                let req =
                    SetupPacket::get_descriptor(control::DESC_CONFIGURATION, self.cfg_index, len);
                match self.own_control(port, req).or_wait(t.retry_ns)? {
                    Ok(d) if self.phase == Phase::GetConfigHead => {
                        let Some(n) = Configuration::total_length_of(&d) else {
                            self.fail("configuration descriptor");
                            return Err(None);
                        };
                        self.config_len = n.max(9);
                        self.set_phase(Phase::GetConfig);
                    }
                    Ok(d) => {
                        self.event(format!(
                            "configuration index {} {} bytes",
                            self.cfg_index,
                            d.len()
                        ));
                        self.configs.push(d);
                        self.info.borrow_mut().configs_raw = self.configs.clone();
                        let n = self
                            .info
                            .borrow()
                            .device
                            .as_ref()
                            .map_or(1, |d| d.num_configurations.max(1));
                        if self.configs.len() < usize::from(n) {
                            self.cfg_index += 1;
                            self.set_phase(Phase::GetConfigHead);
                            return Ok(());
                        }
                        let Some(d) = usize::from(self.choice)
                            .checked_sub(1)
                            .and_then(|i| self.configs.get(i))
                            .cloned()
                        else {
                            self.fail(&format!(
                                "configuration {} chosen, the device offers {n}",
                                self.choice
                            ));
                            return Err(None);
                        };
                        let cfg = match Configuration::parse(&d) {
                            Ok(c) => c,
                            Err(e) => {
                                self.fail(&format!("configuration: {e:?}"));
                                return Err(None);
                            }
                        };
                        self.event(format!(
                            "chose configuration {} (value {}), {} bytes",
                            self.choice,
                            cfg.value,
                            d.len()
                        ));
                        self.config_raw = d.clone();
                        self.info.borrow_mut().config_raw = d;
                        self.bind_all(&cfg);
                        self.set_phase(Phase::SetConfiguration);
                    }
                    Err(e) => {
                        self.fail(&format!("GET_DESCRIPTOR(CONFIGURATION): {e:?}"));
                        return Err(None);
                    }
                }
            }
            Phase::SetConfiguration => {
                let value = Configuration::parse(&self.config_raw).map_or(1, |c| c.value);
                match self
                    .own_control(port, SetupPacket::set_configuration(value))
                    .or_wait(t.retry_ns)?
                {
                    Ok(_) => {
                        self.event(format!("configured {value}"));
                        self.set_phase(Phase::Configured);
                    }
                    Err(e) => {
                        self.fail(&format!("SET_CONFIGURATION: {e:?}"));
                        return Err(None);
                    }
                }
            }
            Phase::Configured => return Err(self.serve(port)),
            Phase::Failed => return Err(None),
        }
        Ok(())
    }

    /// Configured: EP0 for the bridges' requests, then each bridge's bulk work.
    fn serve(&mut self, port: &mut dyn HostPort) -> Option<u64> {
        let mut next: Option<u64> = Some(self.timing.idle_ns);
        let mut want = |d: Option<u64>| {
            if let Some(d) = d {
                next = Some(next.map_or(d, |n| n.min(d)));
            }
        };
        // periodic streams first in each (micro)frame (USB 2.0 §5.12.4, §8.4.3.1): one SOF per
        // frame at full speed, one per microframe at high speed, then the isochronous
        // transactions. A late poll serves the microframe it lands in; skipped ones are lost.
        let periodic =
            (0..self.bridges.len()).any(|i| self.active[i] && self.bridges[i].periodic());
        if periodic {
            let step = if self.timing.high_speed { 1 } else { 8 };
            let now = port.now_ns();
            let uf = now / UFRAME_NS / step * step;
            if self.last_uframe != Some(uf) {
                self.last_uframe = Some(uf);
                port.sof((uf / 8) as u16 & 0x7ff);
                let mut io = BulkIo {
                    port: &mut *port,
                    addr: self.addr,
                    timing: self.timing,
                };
                for (b, a) in self.bridges.iter_mut().zip(&self.active) {
                    if *a && b.periodic() {
                        b.frame(&mut io, uf);
                    }
                }
            }
            want(Some((uf + step) * UFRAME_NS - now));
        } else {
            self.last_uframe = None;
        }
        // EP0: run the current bridge request, or start the next one
        for _ in 0..self.bridges.len() + 1 {
            if self.ctl.is_none() {
                let now = port.now_ns();
                let found = (0..self.bridges.len())
                    .filter(|&i| self.active[i])
                    .find_map(|i| self.bridges[i].next_control().map(|r| (i, r)));
                let Some((i, r)) = found else { break };
                self.ctl = Some(ControlXfer::new(r, now));
                self.ctl_owner = Some(i);
            }
            let x = self.ctl.as_mut().expect("control");
            let value = x.request().setup.value as u8;
            match x.step(port, self.addr, self.maxp0) {
                Step::Pending => {
                    want(Some(self.timing.retry_ns));
                    break;
                }
                Step::Done(r) => {
                    self.ctl = None;
                    match self.ctl_owner.take() {
                        Some(i) => self.bridges[i].control_done(r),
                        // the host's own request while configured: the front end's
                        // SET_CONFIGURATION
                        None => self.configured_again(value, r),
                    }
                }
            }
        }
        let mut io = BulkIo {
            port,
            addr: self.addr,
            timing: self.timing,
        };
        for (b, a) in self.bridges.iter_mut().zip(&self.active) {
            if *a {
                want(b.poll(&mut io));
            }
        }
        next
    }
}

impl HostPeer for Host {
    fn name(&self) -> &str {
        "usb-host"
    }

    fn poll(&mut self, port: &mut dyn HostPort) -> Option<u64> {
        if !port.device_attached() {
            if self.phase != Phase::Detached {
                self.event("detach");
                self.drop_device();
                self.set_phase(Phase::Detached);
            }
            return None;
        }
        // bounded: each phase either moves on or returns
        for _ in 0..PHASES.len() * 8 {
            if let Err(r) = self.enumerate(port) {
                return r;
            }
        }
        Some(self.timing.retry_ns)
    }

    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.write_all(b"UHS3")?;
        w.put_u64(self.last_uframe.unwrap_or(u64::MAX))?;
        w.put_u8(self.phase as u8)?;
        w.put_u64(self.wake)?;
        w.put_u8(self.addr)?;
        w.put_u16(self.maxp0)?;
        w.put_u16(self.config_len)?;
        put_vec(w, &self.config_raw)?;
        w.put_u8(self.cfg_index)?;
        w.put_u32(self.configs.len() as u32)?;
        for c in &self.configs {
            put_vec(w, c)?;
        }
        match &self.ctl {
            Some(x) => {
                w.put_u8(1)?;
                w.put_u32(self.ctl_owner.map_or(u32::MAX, |i| i as u32))?;
                x.snapshot(w)?;
            }
            None => w.put_u8(0)?,
        }
        w.put_u32(self.bridges.len() as u32)?;
        for (b, a) in self.bridges.iter().zip(&self.active) {
            w.put_u8(u8::from(*a))?;
            if *a {
                b.snapshot(w)?;
            }
        }
        Ok(())
    }

    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        r.expect_tag(b"UHS3", "usb host")?;
        let last_uframe = r.get_u64()?;
        let p = usize::from(r.get_u8()?);
        let phase = *PHASES.get(p).ok_or_else(|| invalid("usb host: phase"))?;
        self.drop_device();
        self.wake = r.get_u64()?;
        self.addr = r.get_u8()?;
        self.maxp0 = r.get_u16()?;
        self.config_len = r.get_u16()?;
        self.config_raw = get_vec(r)?;
        self.cfg_index = r.get_u8()?;
        let n = r.get_u32()?;
        if n > 255 {
            return Err(invalid("usb host: configuration count"));
        }
        for _ in 0..n {
            self.configs.push(get_vec(r)?);
        }
        self.info.borrow_mut().configs_raw = self.configs.clone();
        if r.get_u8()? != 0 {
            let o = r.get_u32()?;
            self.ctl_owner = (o != u32::MAX).then_some(o as usize);
            self.ctl = Some(ControlXfer::restore(r)?);
        }
        if r.get_u32()? as usize != self.bridges.len() {
            return Err(invalid("usb host: a different set of bridges"));
        }
        if !self.config_raw.is_empty() {
            let cfg = Configuration::parse(&self.config_raw)
                .map_err(|e| invalid(format!("usb host: configuration {e:?}")))?;
            self.info.borrow_mut().config_raw = self.config_raw.clone();
            self.bind_all(&cfg);
        }
        for i in 0..self.bridges.len() {
            let a = r.get_u8()? != 0;
            if a != self.active[i] {
                return Err(invalid("usb host: bridge binding differs"));
            }
            if a {
                self.bridges[i].restore(r)?;
            }
        }
        self.last_uframe = (last_uframe != u64::MAX).then_some(last_uframe);
        self.set_phase(phase);
        Ok(())
    }
}

/// A bulk IN transfer: packets until a short one or `want` bytes (USB 2.0 §5.8.3).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InXfer {
    pub ep: u8,
    pub maxp: u16,
    pub want: usize,
    pub buf: Vec<u8>,
}

/// Where a bulk transfer is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XferStep {
    /// NAK: try again later.
    Pending,
    Done,
    /// The endpoint is halted: clear it (CLEAR_FEATURE(ENDPOINT_HALT)) before going on.
    Stalled,
    /// No answer from the device.
    Failed,
}

/// Packets one step may move at most (a bound, not a bus limit).
const PACKETS_PER_STEP: usize = 64;

impl InXfer {
    pub fn new(ep: u8, maxp: u16, want: usize) -> InXfer {
        InXfer {
            ep,
            maxp: maxp.max(1),
            want,
            buf: Vec::new(),
        }
    }

    pub fn step(&mut self, io: &mut BulkIo<'_>) -> XferStep {
        if self.want == 0 {
            return XferStep::Done;
        }
        for _ in 0..PACKETS_PER_STEP {
            match io.in_token(self.ep) {
                InResponse::Data(d) => {
                    let short = d.len() < usize::from(self.maxp);
                    self.buf.extend_from_slice(&d);
                    if short || self.buf.len() >= self.want {
                        self.buf.truncate(self.want);
                        return XferStep::Done;
                    }
                }
                InResponse::Nak => return XferStep::Pending,
                InResponse::Stall => return XferStep::Stalled,
                InResponse::NoResponse => return XferStep::Failed,
            }
        }
        XferStep::Pending
    }

    pub fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.put_u8(self.ep)?;
        w.put_u16(self.maxp)?;
        w.put_u64(self.want as u64)?;
        put_vec(w, &self.buf)
    }

    pub fn restore(r: &mut dyn Read) -> std::io::Result<InXfer> {
        Ok(InXfer {
            ep: r.get_u8()?,
            maxp: r.get_u16()?,
            want: r.get_u64()? as usize,
            buf: get_vec(r)?,
        })
    }
}

/// A bulk OUT transfer: `data` in `maxp` packets, no zero-length packet at the end (the class
/// protocols here carry their own lengths).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OutXfer {
    pub ep: u8,
    pub maxp: u16,
    pub data: Vec<u8>,
    pub sent: usize,
}

impl OutXfer {
    pub fn new(ep: u8, maxp: u16, data: Vec<u8>) -> OutXfer {
        OutXfer {
            ep,
            maxp: maxp.max(1),
            data,
            sent: 0,
        }
    }

    pub fn step(&mut self, io: &mut BulkIo<'_>) -> XferStep {
        for _ in 0..PACKETS_PER_STEP {
            if self.sent >= self.data.len() {
                return XferStep::Done;
            }
            let end = (self.sent + usize::from(self.maxp)).min(self.data.len());
            match io.out_token(self.ep, &self.data[self.sent..end]) {
                Handshake::Ack => self.sent = end,
                Handshake::Nak => return XferStep::Pending,
                Handshake::Stall => return XferStep::Stalled,
                Handshake::NoResponse => return XferStep::Failed,
            }
        }
        if self.sent >= self.data.len() {
            XferStep::Done
        } else {
            XferStep::Pending
        }
    }

    pub fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.put_u8(self.ep)?;
        w.put_u16(self.maxp)?;
        put_vec(w, &self.data)?;
        w.put_u64(self.sent as u64)
    }

    pub fn restore(r: &mut dyn Read) -> std::io::Result<OutXfer> {
        Ok(OutXfer {
            ep: r.get_u8()?,
            maxp: r.get_u16()?,
            data: get_vec(r)?,
            sent: r.get_u64()? as usize,
        })
    }
}
