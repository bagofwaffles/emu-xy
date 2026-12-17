//! The capture of a core's two serial links, UART0 (the PSoC) and UART1 (the Nordic), as the bytes
//! cross the wire: `link.log` (`docs/cli.md` "Outputs").
//!
//! HRM: "UART Port Controller (UART)", chapter 25, "UART Data Transfer Modes": the data path is
//! either the core's (p. 1045, "core mode": a `THR` write sends a byte, Table 25-19, p. 1083;
//! `RBR` holds a received byte, Table 25-13, p. 1073) or the DMA's (p. 1049, "DMA mode": DMA10/12
//! transmit, DMA11/13 receive, Table 19-3, pp. 753–754). The DMA model
//! owns both paths' peers (`crate::dma`, `crate::uart`), so it reports every byte here:
//!
//! - a memory-read transfer on UART `n`'s TX channel, and a reply frame written into UART
//!   `n`'s RX ring (or dropped with the ring off and no register path), are **transfers**
//!   ([`LinkLog::transfer`]): one line each;
//! - a `THR` write, and a reply frame queued for `RBR` with the ring off, are **register**
//!   bytes ([`LinkLog::register`]): consecutive ones in one direction on one port join one line
//!   while each follows the one before by less than [`MERGE_GAP_NS`]; a gap of 100 µs or more,
//!   or a transfer in the same direction on the same port, ends the line.
//!
//! Each line is `<ns> <dir> <port> <hex>`: the guest time of its first byte in ns (decimal),
//! `tx` (sent by the core) or `rx` (towards the core: the peers' replies and the input
//! script's injections, which reach the core as the peers' frames), `uart0` or `uart1`, and the
//! bytes as lowercase hex without separators, undecoded. Lines are ordered by `ns`, then
//! `uart0` before `uart1`, then `tx` before `rx`, then the order in which they were started.
//!
//! The capture is an output, not state: it is never in a snapshot, and a board without one
//! ([`crate::dma::Dma::set_link`] never called) does not look at it.

use std::cell::RefCell;
use std::fmt::Write as _;
use std::rc::Rc;

/// A register-path line ends at a gap of this much guest time between two of its bytes.
pub const MERGE_GAP_NS: u64 = 100_000;

/// The direction of a line, as seen from the core whose links are captured.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Dir {
    /// Sent by the core.
    Tx = 0,
    /// Towards the core.
    Rx = 1,
}

impl Dir {
    fn name(self) -> &'static str {
        match self {
            Dir::Tx => "tx",
            Dir::Rx => "rx",
        }
    }
}

/// One line of the log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    /// The guest time of the first byte, ns.
    pub ns: u64,
    /// The UART, 0 or 1.
    pub port: u8,
    /// The direction.
    pub dir: Dir,
    /// The order the line was started in (the last tie-break).
    pub seq: u64,
    /// The bytes.
    pub bytes: Vec<u8>,
}

impl Line {
    fn key(&self) -> (u64, u8, Dir, u64) {
        (self.ns, self.port, self.dir, self.seq)
    }
}

/// A register-path line still open: its bytes so far and the time of the last.
struct Open {
    line: Line,
    last_ns: u64,
}

/// The lines of both links in both directions.
#[derive(Default)]
pub struct LinkLog {
    lines: Vec<Line>,
    /// The open register-path line per port and direction.
    open: [[Option<Open>; 2]; 2],
    seq: u64,
}

/// The capture as the DMA model and the board share it.
pub type LinkCapture = Rc<RefCell<LinkLog>>;

impl LinkLog {
    /// A new, empty capture to share.
    pub fn shared() -> LinkCapture {
        Rc::new(RefCell::new(LinkLog::default()))
    }

    fn next_seq(&mut self) -> u64 {
        self.seq += 1;
        self.seq - 1
    }

    /// A DMA transfer of `bytes` at `ns` on UART `port` (0 or 1; others are ignored): one line,
    /// which also ends the register-path line open in that direction on that port.
    pub fn transfer(&mut self, ns: u64, dir: Dir, port: u8, bytes: &[u8]) {
        if port > 1 || bytes.is_empty() {
            return;
        }
        self.close(port, dir);
        let seq = self.next_seq();
        self.lines.push(Line {
            ns,
            port,
            dir,
            seq,
            bytes: bytes.to_vec(),
        });
    }

    /// Register-path bytes at `ns` on UART `port` (0 or 1; others are ignored): they join the
    /// open line in that direction on that port if its last byte came less than
    /// [`MERGE_GAP_NS`] before, and start a new line otherwise.
    pub fn register(&mut self, ns: u64, dir: Dir, port: u8, bytes: &[u8]) {
        if port > 1 || bytes.is_empty() {
            return;
        }
        let slot = &mut self.open[usize::from(port)][dir as usize];
        if let Some(o) = slot {
            if ns.saturating_sub(o.last_ns) < MERGE_GAP_NS {
                o.line.bytes.extend_from_slice(bytes);
                o.last_ns = ns;
                return;
            }
        }
        self.close(port, dir);
        let seq = self.next_seq();
        self.open[usize::from(port)][dir as usize] = Some(Open {
            line: Line {
                ns,
                port,
                dir,
                seq,
                bytes: bytes.to_vec(),
            },
            last_ns: ns,
        });
    }

    fn close(&mut self, port: u8, dir: Dir) {
        if let Some(o) = self.open[usize::from(port)][dir as usize].take() {
            self.lines.push(o.line);
        }
    }

    /// Every line so far, the open ones included, in the log's order.
    pub fn lines(&self) -> Vec<&Line> {
        let mut v: Vec<&Line> = self.lines.iter().collect();
        v.extend(self.open.iter().flatten().flatten().map(|o| &o.line));
        v.sort_by_key(|l| l.key());
        v
    }

    /// The log's text: one line per [`Line`], each ended by `\n`.
    pub fn text(&self) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut s = String::new();
        for l in self.lines() {
            let _ = write!(s, "{} {} uart{} ", l.ns, l.dir.name(), l.port);
            s.reserve(2 * l.bytes.len() + 1);
            for &b in &l.bytes {
                s.push(char::from(HEX[usize::from(b >> 4)]));
                s.push(char::from(HEX[usize::from(b & 15)]));
            }
            s.push('\n');
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn register_bytes_merge_until_a_gap_of_100_us() {
        let mut l = LinkLog::default();
        l.register(1_000, Dir::Tx, 0, &[0x01]);
        l.register(50_000, Dir::Tx, 0, &[0x02]);
        // 99.999 µs after the last byte: still the same line
        l.register(149_999, Dir::Tx, 0, &[0x03]);
        // exactly 100 µs after the last byte: a new line
        l.register(249_999, Dir::Tx, 0, &[0xab, 0xcd]);
        assert_eq!(l.text(), "1000 tx uart0 010203\n249999 tx uart0 abcd\n");
    }

    #[test]
    fn a_transfer_is_one_line_and_ends_the_open_register_line() {
        let mut l = LinkLog::default();
        l.register(10, Dir::Rx, 1, &[0xaa]);
        l.transfer(20, Dir::Rx, 1, &[0x00, 0xff]);
        l.register(30, Dir::Rx, 1, &[0xbb]);
        // another port and direction leave it open
        l.transfer(40, Dir::Tx, 1, &[0x11]);
        l.transfer(40, Dir::Rx, 0, &[0x22]);
        l.register(50, Dir::Rx, 1, &[0xcc]);
        assert_eq!(
            l.text(),
            "10 rx uart1 aa\n20 rx uart1 00ff\n30 rx uart1 bbcc\n40 rx uart0 22\n40 tx uart1 11\n"
        );
    }

    #[test]
    fn ties_order_by_port_then_direction_then_start() {
        let mut l = LinkLog::default();
        l.transfer(5, Dir::Rx, 1, &[4]);
        l.transfer(5, Dir::Tx, 1, &[3]);
        l.register(5, Dir::Rx, 0, &[2]);
        l.transfer(5, Dir::Tx, 0, &[0]);
        l.transfer(5, Dir::Tx, 0, &[1]);
        l.transfer(4, Dir::Rx, 1, &[9]);
        assert_eq!(
            l.text(),
            "4 rx uart1 09\n5 tx uart0 00\n5 tx uart0 01\n5 rx uart0 02\n5 tx uart1 03\n5 rx uart1 04\n"
        );
    }

    #[test]
    fn other_ports_and_empty_bursts_are_ignored() {
        let mut l = LinkLog::default();
        l.transfer(1, Dir::Tx, 2, &[1]);
        l.register(1, Dir::Rx, 7, &[1]);
        l.transfer(1, Dir::Tx, 0, &[]);
        l.register(1, Dir::Tx, 0, &[]);
        assert_eq!(l.text(), "");
    }

    /// The capture wired as `bootloader::install_with` wires it, with a scripted peer on UART0
    /// (rule: id 0x05 is answered with 0x06 {0x40} 50 µs later, `uart::DEFAULT_DELAY_CYCLES`)
    /// and nothing on UART1: both paths in both directions, the 100 µs rule and the
    /// tie-break, through the DMA model and the UART's registers.
    mod wired {
        use super::super::*;
        use crate::dma::{self, Dma};
        use crate::sec::Sec;
        use crate::testutil::*;
        use crate::uart::{self, Rule, Uart, UartPeer};
        use bus::DeviceId;
        use cpu_api::{Bus, Width};

        const TABLE: u32 = 0x1180_0400;
        const TX_BUF: u32 = 0x1180_0100;
        const RING: u32 = 0x1180_0800;

        fn hex(b: &[u8]) -> String {
            b.iter().map(|x| format!("{x:02x}")).collect()
        }

        /// The request `{route 14, seq, id 05, len 2, 01 04, crc}` (CRC-8, polynomial 7),
        /// COBS, 00.
        fn request(seq: u8) -> Vec<u8> {
            let t: Vec<u8> = (0..256u32)
                .map(|i| {
                    (0..8).fold(
                        i as u8,
                        |c, _| {
                            if c & 0x80 != 0 {
                                (c << 1) ^ 7
                            } else {
                                c << 1
                            }
                        },
                    )
                })
                .collect();
            let mut raw = vec![0x14u8, seq, 5, 2, 1, 4];
            let crc = raw.iter().fold(0u8, |c, &x| t[usize::from(c ^ x)]);
            raw.push(crc);
            UartPeer::cobs_encode(&raw)
        }

        fn setup() -> (bus::SystemBus, LinkCapture) {
            let (mut b, _log) = bus();
            let sec = add(&mut b, Sec::new());
            let uart_id = DeviceId(b.device_count() as u16 + 1);
            let mut d = Dma::with_default_clock(sec);
            let mut peer = UartPeer::new(0);
            peer.add_rule(
                0x05,
                Rule {
                    id: 0x06,
                    data: vec![0x40],
                },
            );
            peer.set_crc_table_addr(TABLE);
            d.set_endpoint(uart::tx_dma(0), Box::new(peer));
            d.set_pio(uart_id);
            let link = LinkLog::shared();
            d.set_link(link.clone());
            let dma = add(&mut b, d);
            assert_eq!(add(&mut b, Uart::with_dma(dma)), uart_id);
            for i in 0..256u32 {
                let c = (0..8).fold(
                    i as u8,
                    |c, _| {
                        if c & 0x80 != 0 {
                            (c << 1) ^ 7
                        } else {
                            c << 1
                        }
                    },
                );
                b.write(TABLE + i, Width::B1, u64::from(c)).unwrap();
            }
            (b, link)
        }

        /// A memory-read transfer of `data` on `ch` (register mode, 1-byte units).
        fn dma_tx(b: &mut bus::SystemBus, ch: u8, data: &[u8]) {
            for (i, &x) in data.iter().enumerate() {
                b.write(TX_BUF + i as u32, Width::B1, u64::from(x)).unwrap();
            }
            w32(b, dma::reg(ch, dma::ADDRSTART), TX_BUF);
            w32(b, dma::reg(ch, dma::XCNT), data.len() as u32);
            w32(b, dma::reg(ch, dma::CFG), 0x5);
        }

        #[test]
        fn both_paths_both_directions_merged_and_ordered() {
            let (mut b, link) = setup();
            let (f1, f2) = (request(1), request(2));
            // 1. Two requests by THR, a byte every 10 µs from 1 ms: one tx line. Each reply
            //    lands 50 µs after its frame's delimiter with the RX ring off, so it is
            //    queued for RBR: the two replies come less than 100 µs apart, one rx line.
            //    The guest reads RBR every 10 µs, keeping up with the 9-stage buffer.
            let mut rbr = Vec::new();
            let read = |b: &mut bus::SystemBus, rbr: &mut Vec<u8>| {
                while r32(b, uart::reg(0, uart::STAT)) & uart::STAT_DR != 0 {
                    rbr.push(r32(b, uart::reg(0, uart::RBR)) as u8);
                }
            };
            let mut t = 1_000_000;
            for &x in f1.iter().chain(&f2) {
                run_events(&mut b, t);
                read(&mut b, &mut rbr);
                w32(&mut b, uart::reg(0, uart::THR), u32::from(x));
                t += 10_000;
            }
            let t_f1_end = 1_000_000 + 10_000 * (f1.len() as u64 - 1);
            let t_f2_end = t - 10_000;
            assert!(t_f2_end - t_f1_end < MERGE_GAP_NS);
            // 2. 100 µs after the last byte, a lone delimiter by THR: a new tx line.
            let mut t = t_f2_end;
            while t < t_f2_end + 2 * MERGE_GAP_NS {
                t += 10_000;
                run_events(&mut b, t);
                read(&mut b, &mut rbr);
                if t == t_f2_end + MERGE_GAP_NS {
                    w32(&mut b, uart::reg(0, uart::THR), 0);
                }
            }
            assert_eq!(rbr.len(), 16, "two 8-byte replies");
            // 3. With the RX ring running, a request by DMA10 is one tx line and its reply,
            //    written into the ring, one rx line.
            w32(&mut b, dma::reg(11, dma::ADDRSTART), RING);
            w32(&mut b, dma::reg(11, dma::XCNT), 0x100);
            w32(&mut b, dma::reg(11, dma::CFG), 0x1007);
            run_events(&mut b, 2_000_000);
            dma_tx(&mut b, uart::tx_dma(0), &request(3));
            run_events(&mut b, 2_100_000);
            let ring = b.memory(RING, 8).unwrap().to_vec();
            // 4. Ties at 3 ms: a DMA12 transfer (UART1, nobody on it) first, then a THR byte
            //    and a DMA10 transfer on UART0. UART0 sorts first; on UART0 the THR byte's line
            //    was started first, and the transfer ends it.
            run_events(&mut b, 3_000_000);
            dma_tx(&mut b, uart::tx_dma(1), &[0xaa, 0xbb]);
            w32(&mut b, uart::reg(0, uart::THR), 0x55);
            dma_tx(&mut b, uart::tx_dma(0), &[0x66]);
            w32(&mut b, uart::reg(0, uart::THR), 0x77);
            run_events(&mut b, 3_200_000);
            let mut tx12 = f1.clone();
            tx12.extend_from_slice(&f2);
            let want = [
                format!("1000000 tx uart0 {}", hex(&tx12)),
                format!("{} rx uart0 {}", t_f1_end + 50_000, hex(&rbr)),
                format!("{} tx uart0 00", t_f2_end + MERGE_GAP_NS),
                format!("2000000 tx uart0 {}", hex(&request(3))),
                format!("2050000 rx uart0 {}", hex(&ring)),
                "3000000 tx uart0 55".to_string(),
                "3000000 tx uart0 66".to_string(),
                "3000000 tx uart0 77".to_string(),
                "3000000 tx uart1 aabb".to_string(),
            ];
            let got = link.borrow().text();
            assert_eq!(got.lines().collect::<Vec<_>>(), want, "{got}");
            // the replies are the peer's frames: {41, seq 0, 06, 1, 40, crc}
            for r in [&rbr[..8], &rbr[8..], &ring[..]] {
                assert_eq!(&UartPeer::cobs_decode(&r[..7])[..5], &[0x41, 0, 6, 1, 0x40]);
            }
        }
    }
}
