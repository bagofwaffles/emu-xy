//! The host peer: what sits at the other end of the USB cable.
//!
//! A class bridge (MSC, CDC, MIDI, MTP) attaches to the controller as a [`HostPeer`]. It plays the
//! USB host. It never touches the controller's registers: it sees the device only through a
//! [`HostPort`], the bus-level view a real host has (reset, SETUP, IN and OUT tokens, SOF, suspend
//! and resume), and it gets the same answers a real host would (ACK, NAK, STALL, or nothing at all
//! when the device is not on the bus or not at that address).
//!
//! **Timing.** The peer runs only inside the controller's own events, so it stays deterministic and
//! never calls another device:
//!
//! - the controller polls the peer shortly after the firmware changes something the host could see
//!   (a CSR write, `FADDR`, `POWER`, `PHY_CTL`, a DMA step, a VBUS or cable input): the "kick";
//! - [`HostPeer::poll`] returns the delay in ns after which it wants to be polled again (a NAK
//!   retry, the 2 ms after `SET_ADDRESS`), or `None` to wait for the next kick.
//! - a kick can poll the peer before the time it asked for; a peer that must wait (a recovery
//!   interval) checks [`HostPort::now_ns`] and returns the time still left.
//!
//! **Snapshots.** The controller writes the peer's state into its own snapshot through
//! [`HostPeer::snapshot`] and gives it back through [`HostPeer::restore`]; the peer must be
//! attached (with [`super::Usb::with_peer`]) before a restore, as the device itself is.
//!
//! What a transaction does to the controller (FIFO, CSR bits, interrupts) is in the module doc of
//! [`super`] and in `docs/devices/usb.md`.

use std::io::{Read, Write};

/// A device's answer to a SETUP or OUT token (USB 2.0 §8.4.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handshake {
    /// The device took the packet. For an isochronous OUT, which has no handshake (USB 2.0
    /// §5.6.4), the controller answers `Ack` whatever it did with the packet.
    Ack,
    /// The device is busy (its FIFO still holds the previous packet); retry later.
    Nak,
    /// The endpoint is halted (`SENDSTALL` was set).
    Stall,
    /// No device answered: not on the bus, wrong address, or endpoint out of range.
    NoResponse,
}

/// A device's answer to an IN token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InResponse {
    /// A data packet (empty for a zero-length packet).
    Data(Vec<u8>),
    /// Nothing ready yet; retry later.
    Nak,
    /// The endpoint is halted.
    Stall,
    /// No device answered.
    NoResponse,
}

/// The host's view of the bus, handed to [`HostPeer::poll`].
pub trait HostPort {
    /// The emulated time of this poll.
    fn now_ns(&self) -> u64;
    /// The device is visible on the bus: cable plugged, VBUS session valid, PHY enabled and
    /// `POWER.SOFTCONN` set.
    fn device_attached(&self) -> bool;
    /// The device's function address (`FADDR`), for assertions; a host normally tracks it itself.
    fn device_address(&self) -> u8;
    /// Bus reset (SE0 of at least 10 ms). `high_speed`: the host offers the high-speed chirp.
    fn bus_reset(&mut self, high_speed: bool);
    /// Bus idle long enough for the device to suspend.
    fn suspend(&mut self);
    /// Resume signalling from the host.
    fn resume(&mut self);
    /// A start-of-frame packet carrying `frame` (11 bits).
    fn sof(&mut self, frame: u16);
    /// A SETUP transaction to endpoint 0 of `addr`.
    fn setup(&mut self, addr: u8, packet: [u8; 8]) -> Handshake;
    /// An IN token to endpoint `ep` of `addr`.
    fn in_token(&mut self, addr: u8, ep: u8) -> InResponse;
    /// An OUT transaction carrying `data` to endpoint `ep` of `addr`.
    fn out_token(&mut self, addr: u8, ep: u8, data: &[u8]) -> Handshake;
}

/// Something that plays the USB host against the emulated controller.
pub trait HostPeer {
    /// A short name for logs.
    fn name(&self) -> &str;
    /// Do whatever the host does now. Returns the delay (ns) to the next poll it wants.
    fn poll(&mut self, port: &mut dyn HostPort) -> Option<u64>;
    /// The peer's own state, written inside the controller's snapshot.
    fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()>;
    /// The inverse of [`HostPeer::snapshot`].
    fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()>;
}
