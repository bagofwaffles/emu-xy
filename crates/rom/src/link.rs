//! The slave core's side of the SPI-slave boot: where its boot kernel gets the master's bytes
//! and how it tells the master it is ready.
//!
//! On the OP-XY the master's bootloader streams the bootloader slot to the slave over SPI0
//! (`boot_bfs_send_block`, observed): each 16-byte block header, then the payload in
//! 1 KB pieces, FILL blocks as their header only, until the FINAL block. The slave receives on
//! SPI2 in SPI-slave boot mode, chip select from the master on PB15, and drives its ready line
//! PA4, which the master reads on its PA6 and waits on before every byte (`bfs_wait_ready`;
//! "ready" there means PA6 low). The bytes the slave shifts out while booting must make the
//! master's first exchange read `0xFF`, or the master takes its `0x0F` x 12 fallback
//! (observed): [`IDLE_ANSWER`].
//!
//! The register-level path (SPI2 in slave mode with its DMA, the PA4 GPIO output) is the board's
//! and the device models': HRM unverified here, so the model talks to an abstract [`SlaveLink`] the board
//! implements, over whatever device models it has. [`QueueLink`] is an in-memory implementation
//! for tests and as a board building block.

use cpu_api::snap::{SnapRead, SnapWrite};
use cpu_api::Bus;
use std::collections::VecDeque;
use std::io::{Read, Write};

/// What the slave shifts out on MISO while its boot kernel receives. Observed: the master's
/// `boot_bfs_send_block` expects `0xFF` as the answer to its first byte (observed).
pub const IDLE_ANSWER: u8 = 0xff;

/// The slave's boot link as its ROM sees it.
///
/// Implementations must be deterministic (CONTRIBUTING.md) and keep their own state in the
/// board's snapshot: the ROM model does not snapshot the link.
pub trait SlaveLink {
    /// Drive the ready line: `true` = ready for more bytes (PA4 low on the OP-XY, observed:
    /// the master's `bfs_wait_ready` treats PA6 low as ready), `false` = busy.
    fn set_ready(&mut self, bus: &mut dyn Bus, ready: bool);

    /// Move up to `buf.len()` received bytes into `buf`; returns how many. Zero means nothing
    /// has arrived yet: the kernel waits.
    fn recv(&mut self, bus: &mut dyn Bus, buf: &mut [u8]) -> usize;

    /// Whether `recv` would give nothing now. The default is false: not known, so the core is
    /// never taken to be parked (`cpu_api::Cpu::parked`).
    fn empty(&self) -> bool {
        false
    }

    /// The core was reset: forget what the link remembers of the pins it drove (a reset
    /// returns them to their power-on state). The default does nothing.
    fn reset(&mut self) {}
}

/// A byte queue: the board (or a test) pushes what the master sent, the kernel pops it. The
/// ready line is recorded as a history of transitions for inspection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QueueLink {
    queue: VecDeque<u8>,
    ready: bool,
    /// Every change of the ready line, in order.
    pub ready_history: Vec<bool>,
}

impl QueueLink {
    /// An empty link, not ready.
    pub fn new() -> QueueLink {
        QueueLink::default()
    }

    /// Bytes the master sent.
    pub fn push(&mut self, bytes: &[u8]) {
        self.queue.extend(bytes);
    }

    /// Bytes waiting.
    pub fn pending(&self) -> usize {
        self.queue.len()
    }

    /// The ready line now.
    pub fn ready(&self) -> bool {
        self.ready
    }

    /// Serialize (queue and line).
    pub fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        let q: Vec<u8> = self.queue.iter().copied().collect();
        w.put_bytes(&q)?;
        w.put_u8(u8::from(self.ready))?;
        w.put_u64(self.ready_history.len() as u64)?;
        for r in &self.ready_history {
            w.put_u8(u8::from(*r))?;
        }
        Ok(())
    }

    /// The inverse of [`QueueLink::snapshot`].
    pub fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        self.queue = r.get_bytes(1 << 30)?.into();
        self.ready = r.get_u8()? != 0;
        let n = r.get_u64()?;
        self.ready_history.clear();
        for _ in 0..n {
            self.ready_history.push(r.get_u8()? != 0);
        }
        Ok(())
    }
}

impl SlaveLink for QueueLink {
    fn set_ready(&mut self, _bus: &mut dyn Bus, ready: bool) {
        if ready != self.ready || self.ready_history.is_empty() {
            self.ready_history.push(ready);
        }
        self.ready = ready;
    }

    fn recv(&mut self, _bus: &mut dyn Bus, buf: &mut [u8]) -> usize {
        let n = buf.len().min(self.queue.len());
        for b in buf.iter_mut().take(n) {
            *b = self.queue.pop_front().expect("counted");
        }
        n
    }

    fn empty(&self) -> bool {
        self.queue.is_empty()
    }
}

/// A shared handle, so a test or board keeps access to a link the model owns.
impl<T: SlaveLink> SlaveLink for std::rc::Rc<std::cell::RefCell<T>> {
    fn set_ready(&mut self, bus: &mut dyn Bus, ready: bool) {
        self.borrow_mut().set_ready(bus, ready);
    }

    fn recv(&mut self, bus: &mut dyn Bus, buf: &mut [u8]) -> usize {
        self.borrow_mut().recv(bus, buf)
    }

    fn empty(&self) -> bool {
        self.borrow().empty()
    }
}
