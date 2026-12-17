//! teserial framing for the serial peers beyond the bootloader subset (the PSoC and Nordic
//! responders): the frame splitter and encoder of [`crate::uart::UartPeer`], reused, plus a
//! CRC-8 table lookup that works under the bootloader and the OS alike.
//!
//! Frame (observed in the bootloader's host commands): `{route, seq, id, len, data..., crc8}`,
//! COBS-encoded ([`UartPeer::cobs_encode`]/[`UartPeer::cobs_decode`]) and `00`-delimited; the
//! CRC-8 runs over everything before it with the image's own 256-entry table, read from guest
//! memory, never embedded here.
//!
//! The table's address differs between the images: `// observed:` the bootloader keeps it at
//! `0x11900280`, and the OS image carries the same 256 bytes in its L1 data
//! A block at `0x11801200` (found by searching `os.ldr` for the bootloader run's table). A peer
//! lives through both, so it tries each candidate address and takes the first that holds a CRC
//! table: 256 distinct bytes with `t[a ^ b] = t[a] ^ t[b] ^ t[0]` (a CRC-8 table, with or without a
//! folded initial value, is affine in its index). The table found is cached and snapshotted.
//!
//! An image other than the factory's names its own table (for the open waffle-boot): the board
//! file's `[os] crc_table` replaces the candidates with that one address, and `[os] crc_whiten`
//! XORs every input byte into the index, `crc = t[crc ^ b ^ whiten]` (`// observed:` waffle-boot's
//! `wb_crc8_frame`, its spec S-06.003). Both come from that image's own open source; without them
//! the lookup is the factory one, whitening 0.
//!
//! A run where more than one image talks to the peers in one boot has no one table address that
//! holds through the boot: the board file's `[os] crc = "s06"` makes the framer compute the check
//! byte itself from the published parameters of waffle-boot's spec S-06.003 ([`s06_crc`]), reading
//! nothing from the guest. The incoming path checks no check byte unless [`Framer::set_check`]
//! is on (`[strict] peer_crc`): [`Framer::split`] takes a frame's fields and drops its last byte
//! unread.

use crate::dma::Reply;
use crate::uart::UartPeer;
use bus::DeviceCtx;
use cpu_api::snap::{SnapRead, SnapWrite};
use std::io::{Read, Write};

/// The bootloader's table.
pub const BOOTLOADER_CRC_TABLE: u32 = 0x1190_0280;
/// The OS's table.
pub const OS_CRC_TABLE: u32 = 0x1180_1200;
/// The node number of this Blackfin on its links (`// observed:` a plain send to the PSoC is
/// routed `0x14`).
pub const NODE_BLACKFIN: u8 = 1;

/// One step of the check byte of S-06.003 (polynomial `0x4D` least significant bit first,
/// reflected form `0xB2`; every input byte whitened with `0xA5`): register `c`, input byte `b`.
pub const fn s06_step(c: u8, b: u8) -> u8 {
    let mut c = c ^ b ^ 0xa5;
    let mut i = 0;
    while i < 8 {
        c = if c & 1 != 0 { (c >> 1) ^ 0xb2 } else { c >> 1 };
        i += 1;
    }
    c
}

/// The check byte of S-06.003 over `data`: from 0, with no final XOR.
pub fn s06_crc(data: &[u8]) -> u8 {
    data.iter().fold(0, |c, &b| s06_step(c, b))
}

/// One decoded frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    /// `{src << 4 | dst}` as sent.
    pub route: u8,
    /// The sequence number.
    pub seq: u8,
    /// The message id.
    pub id: u8,
    /// The payload (`len` bytes).
    pub data: Vec<u8>,
}

/// Whether 256 bytes are a CRC-8 lookup table.
pub fn is_crc_table(t: &[u8]) -> bool {
    if t.len() != 256 {
        return false;
    }
    let mut seen = [false; 256];
    for &b in t {
        if seen[usize::from(b)] {
            return false;
        }
        seen[usize::from(b)] = true;
    }
    (0..256).all(|a| (0..8).all(|k| t[a ^ (1 << k)] == t[a] ^ t[1 << k] ^ t[0]))
}

/// A link's framing state: the receive accumulator and the CRC table.
pub struct Framer {
    uart: u8,
    rx_ch: u8,
    delay_cycles: u64,
    table_addrs: Vec<u32>,
    whiten: u8,
    computed: bool,
    table: Option<Vec<u8>>,
    warned: bool,
    acc: Vec<u8>,
    /// Drop a received frame whose check byte is wrong ([`Framer::set_check`]).
    check: bool,
}

impl Framer {
    /// Framing for UART `uart`, replies landing in the ring of DMA `rx_ch` `delay_cycles` after
    /// they are queued.
    pub fn new(uart: u8, rx_ch: u8, delay_cycles: u64) -> Framer {
        Framer {
            uart,
            rx_ch,
            delay_cycles,
            table_addrs: vec![BOOTLOADER_CRC_TABLE, OS_CRC_TABLE],
            whiten: 0,
            computed: false,
            table: None,
            warned: false,
            acc: Vec::new(),
            check: false,
        }
    }

    /// Check every received frame's CRC-8 the way [`Framer::encode`] makes it and drop one that
    /// does not match (`uart<n> peer frame dropped (crc <got>, want <want>)`), as the factory
    /// decoder does (`[strict] peer_crc`). Without a table to check against a frame is kept.
    pub fn set_check(&mut self, on: bool) {
        self.check = on;
    }

    /// The candidate table addresses, tried in order.
    pub fn set_table_addrs(&mut self, addrs: Vec<u32>) {
        self.table_addrs = addrs;
    }

    /// The input whitening: every byte is XORed into the table index (0: none).
    pub fn set_whiten(&mut self, whiten: u8) {
        self.whiten = whiten;
    }

    /// Compute the check byte ([`s06_crc`]) instead of looking it up: no guest read, so no table
    /// is ever cached and the "no crc table" warning cannot fire.
    pub fn set_computed(&mut self, computed: bool) {
        self.computed = computed;
    }

    /// The reply delay.
    pub fn set_delay_cycles(&mut self, cycles: u64) {
        self.delay_cycles = cycles;
    }

    /// The UART number.
    pub fn uart(&self) -> u8 {
        self.uart
    }

    /// No partial frame is held: the next byte starts a frame (the PSoC bootloader's raw exit
    /// packet matcher).
    pub fn is_idle(&self) -> bool {
        self.acc.is_empty()
    }

    /// Forget a partial frame (a change of mode on the link, S-06.060's rule).
    pub fn clear(&mut self) {
        self.acc.clear();
    }

    /// Split transmitted bytes into frames at the delimiters (a frame may span transfers).
    pub fn split(&mut self, data: &[u8]) -> Vec<Frame> {
        self.split_frames(None, data)
    }

    /// [`Framer::split`], dropping the frames whose check byte is wrong when checking is on
    /// ([`Framer::set_check`]).
    pub fn split_checked(&mut self, ctx: &mut DeviceCtx<'_>, data: &[u8]) -> Vec<Frame> {
        if self.check {
            self.split_frames(Some(ctx), data)
        } else {
            self.split_frames(None, data)
        }
    }

    fn split_frames(&mut self, mut ctx: Option<&mut DeviceCtx<'_>>, data: &[u8]) -> Vec<Frame> {
        let mut out = Vec::new();
        for &b in data {
            if b != 0 {
                self.acc.push(b);
                continue;
            }
            let f = UartPeer::cobs_decode(&self.acc);
            self.acc.clear();
            if f.len() < 5 {
                continue;
            }
            let len = usize::from(f[3]).min(f.len() - 5);
            if let Some(ctx) = ctx.as_deref_mut() {
                let got = f[4 + len];
                if let Some(want) = self.crc(ctx, &f[..4 + len]) {
                    if got != want {
                        ctx.log_fmt(format_args!(
                            "uart{} peer frame dropped (crc {got:02x}, want {want:02x})",
                            self.uart
                        ));
                        continue;
                    }
                }
            }
            out.push(Frame {
                route: f[0],
                seq: f[1],
                id: f[2],
                data: f[4..4 + len].to_vec(),
            });
        }
        out
    }

    fn table(&mut self, ctx: &mut DeviceCtx<'_>) -> Option<&[u8]> {
        if self.table.is_none() {
            for &a in &self.table_addrs {
                let mut t = vec![0u8; 256];
                if ctx.ram_peek(a, &mut t).is_ok() && is_crc_table(&t) {
                    self.table = Some(t);
                    break;
                }
            }
            if self.table.is_none() && !self.warned {
                self.warned = true;
                ctx.log_fmt(format_args!("uart{} peer no crc table", self.uart));
            }
        }
        self.table.as_deref()
    }

    /// The check byte of `raw` (a frame's bytes before it), `None` without a table.
    fn crc(&mut self, ctx: &mut DeviceCtx<'_>, raw: &[u8]) -> Option<u8> {
        if self.computed {
            return Some(s06_crc(raw));
        }
        let whiten = self.whiten;
        self.table(ctx)
            .map(|t| raw.iter().fold(0, |c, &b| t[usize::from(c ^ b ^ whiten)]))
    }

    /// A frame's bytes on the wire.
    pub fn encode(&mut self, ctx: &mut DeviceCtx<'_>, route: u8, id: u8, data: &[u8]) -> Vec<u8> {
        let mut raw = Vec::with_capacity(data.len() + 5);
        raw.extend_from_slice(&[route, 0, id, data.len() as u8]);
        raw.extend_from_slice(data);
        let crc = self.crc(ctx, &raw).unwrap_or(0);
        raw.push(crc);
        UartPeer::cobs_encode(&raw)
    }

    /// A frame queued for the receive ring, logged as the bootloader subset's peer logs it.
    pub fn reply(&mut self, ctx: &mut DeviceCtx<'_>, route: u8, id: u8, data: &[u8]) -> Reply {
        let bytes = self.encode(ctx, route, id, data);
        ctx.log_fmt(format_args!(
            "uart{} peer frame {route:02x} {id:02x} +{}",
            self.uart,
            data.len()
        ));
        Reply {
            uart: self.uart,
            rx_ch: self.rx_ch,
            delay_cycles: self.delay_cycles,
            bytes,
        }
    }

    /// Serialize. A computing framer has no table and has not warned, so it writes the bytes of
    /// a lookup framer that has found none; which mode a restore is in is the board file's, which
    /// the config hash covers.
    pub fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        w.put_bytes(&self.acc)?;
        w.put_u8(u8::from(self.warned))?;
        match &self.table {
            Some(t) => {
                w.put_u8(1)?;
                w.put_bytes(t)
            }
            None => w.put_u8(0),
        }
    }

    /// The inverse of [`Framer::snapshot`].
    pub fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        self.acc = r.get_bytes(1 << 20)?;
        self.warned = r.get_u8()? != 0;
        self.table = if r.get_u8()? != 0 {
            Some(r.get_bytes(256)?)
        } else {
            None
        };
        Ok(())
    }
}

/// The reply route for a request's: nibbles swapped (`0x14` → `0x41`; a request from reply slot
/// `8 + n` completes on `0x4(8+n)`, observed).
pub const fn swap(route: u8) -> u8 {
    route.rotate_right(4)
}

/// An unsolicited frame's route from `node` to this Blackfin.
pub const fn from_node(node: u8) -> u8 {
    (node << 4) | NODE_BLACKFIN
}

#[cfg(test)]
pub(crate) mod testing {
    //! A CRC-8 table for tests (polynomial 0x07, initial value folded in so `t[0] != 0`, as the
    //! firmware's is); the models read whatever the guest's is.

    /// The test table.
    pub fn table() -> Vec<u8> {
        (0..256u32)
            .map(|i| {
                let mut c = i as u8;
                for _ in 0..8 {
                    c = if c & 0x80 != 0 {
                        (c << 1) ^ 0x07
                    } else {
                        c << 1
                    };
                }
                c ^ 0x5a
            })
            .collect()
    }

    /// Decode one wire frame (without its delimiter), checking the CRC with [`table`].
    pub fn decode(wire: &[u8]) -> super::Frame {
        let f = crate::uart::UartPeer::cobs_decode(wire);
        let t = table();
        let mut c = 0u8;
        for &b in &f[..f.len() - 1] {
            c = t[usize::from(c ^ b)];
        }
        assert_eq!(c, f[f.len() - 1], "frame CRC");
        super::Frame {
            route: f[0],
            seq: f[1],
            id: f[2],
            data: f[4..4 + usize::from(f[3])].to_vec(),
        }
    }

    /// Encode a request as the firmware would.
    pub fn encode(route: u8, seq: u8, id: u8, data: &[u8]) -> Vec<u8> {
        let t = table();
        let mut raw = vec![route, seq, id, data.len() as u8];
        raw.extend_from_slice(data);
        let mut c = 0u8;
        for &b in &raw {
            c = t[usize::from(c ^ b)];
        }
        raw.push(c);
        crate::uart::UartPeer::cobs_encode(&raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_check_accepts_crc_tables_only() {
        assert!(is_crc_table(&testing::table()));
        assert!(!is_crc_table(&[0u8; 256]));
        let mut t = testing::table();
        t.swap(3, 5);
        assert!(!is_crc_table(&t));
        let ident: Vec<u8> = (0..=255u8).collect();
        assert!(
            is_crc_table(&ident),
            "linear tables qualify; the guest's is the one read"
        );
        assert_eq!(swap(0x14), 0x41);
        assert_eq!(swap(0x94), 0x49);
        assert_eq!(from_node(4), 0x41);
    }

    /// A device whose write encodes one frame through a framer, for a context to read the guest
    /// in; it keeps the wire bytes and shares the framer for a look at its state.
    struct Enc(
        std::rc::Rc<std::cell::RefCell<Framer>>,
        std::rc::Rc<std::cell::RefCell<Vec<u8>>>,
    );
    impl bus::Device for Enc {
        fn name(&self) -> &str {
            "enc"
        }
        fn claims(&self) -> Vec<bus::Range> {
            vec![bus::Range::new(0x2005_f000, 4)]
        }
        fn write(
            &mut self,
            ctx: &mut DeviceCtx<'_>,
            _addr: u32,
            _width: cpu_api::Width,
            _value: u64,
        ) -> bus::MmrWrite {
            *self.1.borrow_mut() = self.0.borrow_mut().encode(ctx, 0x41, 0x06, &[0x40]);
            bus::MmrWrite::Handled
        }
        fn snapshot(&self, _w: &mut dyn Write) -> std::io::Result<()> {
            Ok(())
        }
        fn restore(&mut self, _r: &mut dyn Read) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A framer over the test table at `0x11800400`, with `whiten`.
    fn framer_crc(whiten: Option<u8>) -> u8 {
        use cpu_api::Bus;
        let (mut b, _log) = crate::testutil::bus();
        for (i, t) in testing::table().iter().enumerate() {
            b.write(0x1180_0400 + i as u32, cpu_api::Width::B1, u64::from(*t))
                .unwrap();
        }
        let mut f = Framer::new(0, 11, 0);
        f.set_table_addrs(vec![0x1180_0400]);
        if let Some(w) = whiten {
            f.set_whiten(w);
        }
        let out = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let f = std::rc::Rc::new(std::cell::RefCell::new(f));
        crate::testutil::add(&mut b, Enc(f, out.clone()));
        crate::testutil::w32(&mut b, 0x2005_f000, 0);
        let wire = out.borrow().clone();
        *UartPeer::cobs_decode(&wire[..wire.len() - 1])
            .last()
            .unwrap()
    }

    /// The default is the factory lookup, `t[crc ^ b]`, as `testing::decode` checks it.
    #[test]
    fn the_default_crc_is_unwhitened() {
        let t = testing::table();
        let mut c = 0u8;
        for b in [0x41u8, 0, 0x06, 1, 0x40] {
            c = t[usize::from(c ^ b)];
        }
        assert_eq!(framer_crc(None), c);
        assert_eq!(framer_crc(Some(0)), c);
    }

    /// With a whitening (waffle-boot's `0xa5`), each input byte is XORed into the index.
    #[test]
    fn a_whitened_crc_xors_each_byte_into_the_index() {
        let t = testing::table();
        let mut c = 0u8;
        for b in [0x41u8, 0, 0x06, 1, 0x40] {
            c = t[usize::from(c ^ b ^ 0xa5)];
        }
        assert_eq!(framer_crc(Some(0xa5)), c);
        assert_ne!(framer_crc(Some(0xa5)), framer_crc(None));
    }

    /// No mode verifies an incoming check byte: a frame is delivered whatever its last byte is.
    #[test]
    fn split_reads_no_check_byte() {
        let raw = [0x14u8, 7, 0x01, 1, 0x40];
        for mode in [false, true] {
            for check in [0x01u8, s06_crc(&raw), 0xff] {
                let mut wire = raw.to_vec();
                wire.push(check);
                let wire = UartPeer::cobs_encode(&wire);
                let mut f = Framer::new(0, 11, 0);
                f.set_computed(mode);
                assert_eq!(f.split(&wire).len(), 1, "check {check:02x}");
            }
        }
    }

    /// The check value of S-06.003's parameters over the customary string.
    #[test]
    fn the_s06_check_of_123456789_is_d8() {
        assert_eq!(s06_crc(b"123456789"), 0xd8);
        assert_eq!(s06_crc(b""), 0);
    }

    /// The same CRC by another route: the plain reflected CRC of polynomial `0x4D`, register
    /// started at `0xFF`, no whitening, result XORed with `0xFF`. They agree because eight shifts
    /// of `0xFF ^ 0xA5` give `0xFF`. A written-out second form guards against a slip in the step.
    #[test]
    fn s06_equals_the_plain_crc_with_init_and_xorout_ff() {
        fn plain(data: &[u8]) -> u8 {
            let mut c = 0xffu8;
            for &b in data {
                c ^= b;
                for _ in 0..8 {
                    c = if c & 1 != 0 { (c >> 1) ^ 0xb2 } else { c >> 1 };
                }
            }
            c ^ 0xff
        }
        // every byte alone, then a counter-driven run of every length to 300
        for b in 0..=255u8 {
            assert_eq!(s06_crc(&[b]), plain(&[b]));
        }
        let data: Vec<u8> = (0..300u32).map(|i| (i * 167 + 13) as u8).collect();
        for n in 0..data.len() {
            assert_eq!(s06_crc(&data[..n]), plain(&data[..n]));
        }
        // the S-06 table form: 256 distinct bytes, which the lookup path would accept
        let t: Vec<u8> = (0..=255u8).map(|i| s06_step(i, 0)).collect();
        assert!(is_crc_table(&t));
    }

    /// A framer over `addrs`, computing or not, with `fill` written at `addrs`' 256 bytes where
    /// they are mapped: the wire bytes of one frame, the framer, and the log.
    fn frame_over(
        computed: bool,
        addrs: Vec<u32>,
        fill: u8,
    ) -> (
        Vec<u8>,
        std::rc::Rc<std::cell::RefCell<Framer>>,
        crate::testutil::Log,
    ) {
        use cpu_api::Bus;
        let (mut b, log) = crate::testutil::bus();
        for &a in &addrs {
            for i in 0..256u32 {
                // a test of "unreadable" names an address where this write simply fails
                let _ = b.write(a.wrapping_add(i), cpu_api::Width::B1, u64::from(fill));
            }
        }
        let mut f = Framer::new(0, 11, 0);
        f.set_table_addrs(addrs);
        f.set_computed(computed);
        let f = std::rc::Rc::new(std::cell::RefCell::new(f));
        let out = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        crate::testutil::add(&mut b, Enc(f.clone(), out.clone()));
        crate::testutil::w32(&mut b, 0x2005_f000, 0);
        let wire = out.borrow().clone();
        (wire, f, log)
    }

    /// The wire frame's raw bytes, its check byte verified by S-06.003's own form.
    fn check_s06(wire: &[u8]) -> Vec<u8> {
        assert_eq!(wire.last(), Some(&0), "delimited");
        let raw = UartPeer::cobs_decode(&wire[..wire.len() - 1]);
        let (body, check) = raw.split_at(raw.len() - 1);
        assert_eq!(s06_crc(body), check[0], "check byte of {body:02x?}");
        raw
    }

    /// With nothing readable where a table was named: the frame is right, nothing warned, and
    /// the framer splits its own wire bytes back into the frame.
    #[test]
    fn a_computing_framer_needs_no_guest_table() {
        // the control: a lookup over the same address finds nothing, warns and sends check 0
        let (wire, _, log) = frame_over(false, vec![0], 0);
        let lines = crate::testutil::all_lines(&log).join("\n");
        assert!(lines.contains("no crc table"), "{lines}");
        assert_eq!(
            UartPeer::cobs_decode(&wire[..wire.len() - 1]).last(),
            Some(&0)
        );
        let (wire, f, log) = frame_over(true, vec![0], 0);
        check_s06(&wire);
        let lines = crate::testutil::all_lines(&log).join("\n");
        assert!(!lines.contains("no crc table"), "{lines}");
        let mut f = f.borrow_mut();
        assert!(f.table.is_none());
        assert!(!f.warned);
        assert_eq!(
            f.split(&wire),
            vec![Frame {
                route: 0x41,
                seq: 0,
                id: 0x06,
                data: vec![0x40]
            }]
        );
    }

    /// With checking on, a frame with a wrong check byte is dropped and logged, a right one kept;
    /// off, both are kept.
    #[test]
    fn a_checking_framer_drops_a_frame_with_a_wrong_crc() {
        struct Dec(Framer, Vec<u8>, std::rc::Rc<std::cell::RefCell<Vec<Frame>>>);
        impl bus::Device for Dec {
            fn name(&self) -> &str {
                "dec"
            }
            fn claims(&self) -> Vec<bus::Range> {
                vec![bus::Range::new(0x2005_f000, 4)]
            }
            fn write(
                &mut self,
                ctx: &mut DeviceCtx<'_>,
                _addr: u32,
                _width: cpu_api::Width,
                _value: u64,
            ) -> bus::MmrWrite {
                let wire = self.1.clone();
                *self.2.borrow_mut() = self.0.split_checked(ctx, &wire);
                bus::MmrWrite::Handled
            }
            fn snapshot(&self, _w: &mut dyn Write) -> std::io::Result<()> {
                Ok(())
            }
            fn restore(&mut self, _r: &mut dyn Read) -> std::io::Result<()> {
                Ok(())
            }
        }
        let (good, _, _) = frame_over(true, vec![0], 0);
        let mut raw = check_s06(&good);
        *raw.last_mut().unwrap() ^= 0x5a;
        let mut bad = UartPeer::cobs_encode(&raw);
        if bad.last() != Some(&0) {
            bad.push(0);
        }
        let mut wire = bad.clone();
        wire.extend_from_slice(&good);
        for check in [true, false] {
            let (mut b, log) = crate::testutil::bus();
            let mut f = Framer::new(0, 11, 0);
            f.set_computed(true);
            f.set_check(check);
            let got = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
            crate::testutil::add(&mut b, Dec(f, wire.clone(), got.clone()));
            crate::testutil::w32(&mut b, 0x2005_f000, 0);
            let lines = crate::testutil::all_lines(&log).join("\n");
            assert_eq!(
                got.borrow().len(),
                if check { 1 } else { 2 },
                "check {check}"
            );
            assert_eq!(
                lines.contains("uart0 peer frame dropped (crc"),
                check,
                "{lines}"
            );
        }
    }

    /// Junk at both factory addresses changes nothing: they are not read.
    #[test]
    fn a_computing_framer_ignores_the_guest_at_the_old_table_addresses() {
        let (reference, _, _) = frame_over(true, vec![0], 0);
        for fill in [0u8, 0x5a, 0xff] {
            let (wire, f, _) = frame_over(true, vec![BOOTLOADER_CRC_TABLE, OS_CRC_TABLE], fill);
            check_s06(&wire);
            assert_eq!(wire, reference);
            assert!(f.borrow().table.is_none());
        }
    }

    /// A computing framer's snapshot has the form of a lookup framer that has no table, keeps a
    /// partial frame, and restores to the same mode's frames.
    #[test]
    fn a_computing_framers_snapshot_is_well_formed() {
        let (_, f, _) = frame_over(true, vec![0], 0);
        let mut f = f.borrow_mut();
        assert!(f.split(&[0x11, 0x22]).is_empty());
        let mut snap = Vec::new();
        f.snapshot(&mut snap).unwrap();
        let mut lookup = Framer::new(0, 11, 0);
        assert!(lookup.split(&[0x11, 0x22]).is_empty());
        let mut want = Vec::new();
        lookup.snapshot(&mut want).unwrap();
        assert_eq!(snap, want);
        let mut back = Framer::new(0, 11, 0);
        back.set_computed(true);
        back.restore(&mut snap.as_slice()).unwrap();
        assert!(!back.is_idle());
        assert!(back.table.is_none());
        assert!(!back.warned);
    }
}
