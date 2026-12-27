//! CRC0/CRC1, the CRC engines, as register files and data paths: the memory-copy mode the
//! display's pixel stream runs through (with the byte mirroring that turns each RGB565 pixel
//! high byte first), the data-fill mode, CRC computation with its polynomial, result and compare
//! registers, and the status bits the firmware waits on.
//!
//! The engines have no device of their own: on this board they sit between memory-DMA streams
//! (CRC0 with DMA18/19, CRC1 with DMA20/21), so [`crate::mdma::Mdma`] claims their registers and
//! drives them; this module is the engine.
//!
//! HRM: chapter 14 "Cyclic Redundancy Check (CRC)", reviewed against the HRM (Rev 1.0). `CRC<n>`
//! at `0x200b0000 + 0x1000 n` (Appendix A Tables A-5/A-6, pp. 2135-2136) with `CTL` `0x00`,
//! `DCNT` `0x04`, `DCNTRLD` `0x08`, `COMP` `0x14`, `FILLVAL` `0x18`, `DFIFO` `0x1c`, `INEN` `0x20`
//! (set `0x24`, clear `0x28`), `POLY` `0x2c`, `STAT` `0x40`, `DCNTCAP` `0x44`, `RESULT_FIN`
//! `0x4c`, `RESULT_CUR` `0x50`; every register resets to 0 (the register diagrams, pp. 520-536).
//!
//! `CTL` fields (Table 14-6, pp. 521-523): bit 0 BLKEN; bits 7:4 OPMODE, 1 CRC compute/compare
//! memory transfer, 2 data fill memory transfer, 3 CRC compute/compare memory scan, 4 data verify
//! memory scan (`// observed:` the display writes `CTL = 0x10`, `|= 0xe0000`, `|= 1` for its frame
//! copy (at `0x8c0c9d3c`), and `0x20` then `|= 1` for its white fill (at `0x8c0c9100`, the
//! bootloader's `display_fill_gram`)); 8 AUTOCLRZ, 9 AUTOCLRF; 12 OBRSTALL, 13 IRRSTALL (stored;
//! these bits stall nothing here); 16 BITMIRR, 17 BYTMIRR, 18 W16SWP, 19 FDSEL; 20 RSLTMIRR, 21
//! POLYMIRR, 22 CMPMIRR. The input mirroring is Table 14-3's (pp. 502-503; all eight
//! combinations): the bits of each byte (16), the bytes of the word (17), its 16-bit halves (18);
//! the display's `0xe0000` swaps the bytes of each RGB565 pixel so the high byte goes out first
//! (observed on the firmware). With FDSEL the mirrored word goes on in transfer mode,
//! without it the word as it came.
//!
//! Register mirroring: Table 14-6 says the bit-reversed `POLY`/`COMP` "is used", §Data Mirroring
//! (p. 503) that the value is reversed "before the write". The model mirrors at use and reads
//! back what was written (no image sets these bits; the programming model writes `POLY` before
//! `CTL`, which only the at-use reading makes meaningful). `RESULT_CUR` reads mirrored under
//! RSLTMIRR and a write to it is mirrored into the engine. `RESULT_FIN` is mirrored when the
//! block ends and then stays (`// observed:` the TX-6's bootloader clears `CTL` before it
//! reads it).
//!
//! `STAT` (Table 14-18, pp. 535-536): bit 1 CMPERR and bit 4 DCNTEXP are W1C (`// observed:` `STAT
//! = 0x12` before every set-up); bit 19 LUTDONE is read-only and set by a `POLY` write
//! (`// observed:` the frame start at `0x8c0c9d3c` writes `POLY` and polls for bit 19). The HRM
//! clears LUTDONE on the write and sets it 16 cycles later (p. 502); the model sets it at once and
//! does not gate data requests on it. IBR (16), OBR (17), IRR (18) and FSTAT (22:20) read 0: the
//! model's FIFO never fills. `INEN` (Table 14-12): CMPERR 1, DCNTEXP 4, stored;
//! `INEN_SET`/`INEN_CLR` (Tables 14-13/14-14) are R0/WS and R0/WC. The interrupts (SEC IDs 63-66,
//! Table 14-2) are not raised.
//!
//! The computation (§Data Transfer Modes, pp. 504-506; the 32-bit word engine and its MSB-first
//! shift are the model's): each input word, mirrored per `CTL`, is XORed into the result, then
//! shifted out MSB first through `POLY` 32 times. `DCNT` counts words down; at zero DCNTEXP is
//! set, `RESULT_FIN` takes the result, both compute/compare modes compare it with `COMP` (CMPERR
//! on a difference), with IRRSTALL set AUTOCLRZ/AUTOCLRF reset the result to zeros/ones for the
//! next operation (each only with the other clear), and `DCNT` reloads from `DCNTRLD` (0 ends
//! the block: a fill stops producing, and a transfer takes no more of a source's words). The seed is whatever
//! `RESULT_CUR` holds (programming model step 3, p. 508). Data verify compares each mirrored
//! word with `COMP` and on a mismatch sets CMPERR and captures `DCNT` (assumed: before the
//! word's decrement) in `DCNTCAP`, unless CMPERR is already set. With bit mirror, byte mirror and
//! result mirror set, a ones seed and a final software XOR, the engine computes the reflected
//! CRC-32 the bootloader's software uses (`bf_crc32`, zlib's); the test checks it against
//! `images::crc32`.
//!
//! The stall at the end of a copy: `// observed:` waffle-boot on a real unit, 2026-11-06, one case
//! (`CTL` `0x000E0011`, the stream delivered nothing until `CTL` was written 0, then at once). In
//! the emulator the same run reaches that `CTL` with `DCNT` = `DCNTRLD` = 0 and DCNTEXP set, so the
//! model's reading is the count (§Data Transfer Modes and pp. 503-505: `DCNT` holds the words
//! remaining, and the DMA request generator serves them): an enabled memory-transfer copy with its
//! count out takes no more of the source's words, and what the source has read waits in the engine,
//! the destination channel with nothing to deliver. Assumed, as one case fixes none of them: that
//! it is the count and not the uncleared DCNTEXP or CMPERR that stalls it (CMPERR is also set in
//! that state here, `COMP` being 0); that a `DCNT` write while enabled ends the stall as `CTL` = 0
//! does; that CRC0 behaves as CRC1; that the source channel stays in RUN. The fill and scan modes
//! are as before, and a core's `DFIFO` writes still pass uncounted.

use cpu_api::snap::{SnapRead, SnapWrite};
use std::collections::VecDeque;
use std::io::{Read, Write};

/// CRC0's base; CRC `n` is at `CRC_BASE + 0x1000 n`.
pub const CRC_BASE: u32 = 0x200b_0000;
/// Bytes between the blocks.
pub const CRC_STRIDE: u32 = 0x1000;
/// The span each block claims.
pub const CRC_SPAN: u32 = 0x60;

/// `CTL`.
pub const CTL: u32 = 0x00;
/// `DCNT`.
pub const DCNT: u32 = 0x04;
/// `DCNTRLD`.
pub const DCNTRLD: u32 = 0x08;
/// `COMP`.
pub const COMP: u32 = 0x14;
/// `FILLVAL`.
pub const FILLVAL: u32 = 0x18;
/// `DFIFO`.
pub const DFIFO: u32 = 0x1c;
/// `INEN`.
pub const INEN: u32 = 0x20;
/// `INEN_SET`.
pub const INEN_SET: u32 = 0x24;
/// `INEN_CLR`.
pub const INEN_CLR: u32 = 0x28;
/// `POLY`.
pub const POLY: u32 = 0x2c;
/// `STAT`.
pub const STAT: u32 = 0x40;
/// `DCNTCAP`.
pub const DCNTCAP: u32 = 0x44;
/// `RESULT_FIN`.
pub const RESULT_FIN: u32 = 0x4c;
/// `RESULT_CUR`.
pub const RESULT_CUR: u32 = 0x50;

/// `CTL.BLKEN`.
pub const CTL_BLKEN: u32 = 1 << 0;
/// `CTL.AUTOCLRZ`.
pub const CTL_AUTOCLRZ: u32 = 1 << 8;
/// `CTL.AUTOCLRF`.
pub const CTL_AUTOCLRF: u32 = 1 << 9;
/// `CTL.IRRSTALL`.
pub const CTL_IRRSTALL: u32 = 1 << 13;
/// `CTL.BITMIRR`.
pub const CTL_BITMIRR: u32 = 1 << 16;
/// `CTL.BYTMIRR`.
pub const CTL_BYTMIRR: u32 = 1 << 17;
/// `CTL.W16SWP`.
pub const CTL_W16SWP: u32 = 1 << 18;
/// `CTL.FDSEL`.
pub const CTL_FDSEL: u32 = 1 << 19;
/// `CTL.RSLTMIRR`.
pub const CTL_RSLTMIRR: u32 = 1 << 20;
/// `CTL.POLYMIRR`.
pub const CTL_POLYMIRR: u32 = 1 << 21;
/// `CTL.CMPMIRR`.
pub const CTL_CMPMIRR: u32 = 1 << 22;
/// `STAT.CMPERR`.
pub const STAT_CMPERR: u32 = 1 << 1;
/// `STAT.DCNTEXP`.
pub const STAT_DCNTEXP: u32 = 1 << 4;
/// `STAT.LUTDONE`.
pub const STAT_LUTDONE: u32 = 1 << 19;

/// The operating modes (`CTL` bits 7:4): CRC compute/compare memory transfer (the copy).
pub const MODE_COPY: u32 = 1;
/// Data fill.
pub const MODE_FILL: u32 = 2;
/// CRC compute/compare memory scan.
pub const MODE_COMPUTE: u32 = 3;
/// Data verify memory scan.
pub const MODE_VERIFY: u32 = 4;

/// The address of `reg` on CRC `n`.
pub const fn reg(n: u8, reg: u32) -> u32 {
    CRC_BASE + CRC_STRIDE * n as u32 + reg
}

/// One CRC engine.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CrcEngine {
    ctl: u32,
    dcnt_reg: u32,
    dcntrld: u32,
    comp: u32,
    fillval: u32,
    inen: u32,
    poly: u32,
    stat: u32,
    dcntcap: u32,
    result_fin: u32,
    result: u32,
    dcnt: u32,
    /// The block is still counting (`DCNT` has not run out with nothing to reload).
    counting: bool,
    /// Input bytes not yet taken: a word not yet complete, or, with the count out, a stream
    /// held ([`CrcEngine::copy_held`]).
    partial: Vec<u8>,
    /// Output words a core reads through `DFIFO`.
    out_fifo: VecDeque<u32>,
    /// The update tables of the polynomial in use (a cache: not state, not compared).
    lut: Lut,
}

/// The register update for one word, bit by bit: XOR in, then 32 shifts, the polynomial
/// XORed in whenever a set bit leaves the top (the definition the tables are built from).
fn crc_bitwise(poly: u32, mut c: u32) -> u32 {
    for _ in 0..32 {
        c = if c & 0x8000_0000 != 0 {
            (c << 1) ^ poly
        } else {
            c << 1
        };
    }
    c
}

/// The update of one word as tables, one for each of its bytes.
type WordTables = [[u32; 256]; 4];

/// Words an update takes in one step ([`Lut::update`]).
const STEP: usize = 4;

/// Words mirrored at a time on the way through a block ([`CrcEngine::block`]).
const BLOCK_WORDS: usize = 64;

/// Update tables for one polynomial. [`crc_bitwise`] is linear over GF(2) in the register, so the
/// update of a word is the XOR of the updates of its four bytes in place, and the updates of
/// `STEP` words in a row the XOR of each word's, taken as many times as words follow it, itself
/// included: `t[j][k][b]` is `b << (24 - 8k)` after `j + 1` updates.
#[derive(Clone, Default)]
struct Lut {
    poly: u32,
    t: Option<Box<[WordTables; STEP]>>,
    /// Tests: run the bitwise definition instead.
    #[cfg(test)]
    bitwise: bool,
}

fn word_update(t: &WordTables, c: u32) -> u32 {
    t[0][(c >> 24) as usize]
        ^ t[1][((c >> 16) & 0xff) as usize]
        ^ t[2][((c >> 8) & 0xff) as usize]
        ^ t[3][(c & 0xff) as usize]
}

impl Lut {
    fn tables(&mut self, poly: u32) -> &[WordTables; STEP] {
        if self.poly != poly || self.t.is_none() {
            let mut t = Box::new([[[0u32; 256]; 4]; STEP]);
            for k in 0..4 {
                for b in 0..256 {
                    let mut c = (b as u32) << (24 - 8 * k);
                    for word in t.iter_mut() {
                        c = crc_bitwise(poly, c);
                        word[k][b] = c;
                    }
                }
            }
            self.poly = poly;
            self.t = Some(t);
        }
        self.t.as_deref().expect("built above")
    }

    /// The register `c` after `words`.
    fn update(&mut self, poly: u32, mut c: u32, words: &[u32]) -> u32 {
        #[cfg(test)]
        if self.bitwise {
            return words.iter().fold(c, |c, w| crc_bitwise(poly, c ^ w));
        }
        let t = self.tables(poly);
        let (steps, rest) = words.as_chunks::<STEP>();
        for w in steps {
            c = word_update(&t[3], c ^ w[0])
                ^ word_update(&t[2], w[1])
                ^ word_update(&t[1], w[2])
                ^ word_update(&t[0], w[3]);
        }
        for w in rest {
            c = word_update(&t[0], c ^ w);
        }
        c
    }
}

impl PartialEq for Lut {
    fn eq(&self, _: &Lut) -> bool {
        true
    }
}

impl Eq for Lut {}

impl std::fmt::Debug for Lut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Lut")
    }
}

fn mirror_bits_in_bytes(w: u32) -> u32 {
    u32::from_le_bytes(w.to_le_bytes().map(u8::reverse_bits))
}

impl CrcEngine {
    /// An engine at its reset state.
    pub fn new() -> CrcEngine {
        CrcEngine::default()
    }

    /// Enabled.
    pub fn enabled(&self) -> bool {
        self.ctl & CTL_BLKEN != 0
    }

    /// `CTL.OPMODE`.
    pub fn mode(&self) -> u32 {
        (self.ctl >> 4) & 0xf
    }

    /// The input mirroring `CTL` selects, applied to one word.
    pub fn mirror(&self, w: u32) -> u32 {
        let mut one = [w];
        self.mirror_words(&mut one);
        one[0]
    }

    fn mirror_words(&self, words: &mut [u32]) {
        if self.ctl & CTL_BITMIRR != 0 {
            words.iter_mut().for_each(|w| *w = mirror_bits_in_bytes(*w));
        }
        if self.ctl & CTL_BYTMIRR != 0 {
            words.iter_mut().for_each(|w| *w = w.swap_bytes());
        }
        if self.ctl & CTL_W16SWP != 0 {
            words.iter_mut().for_each(|w| *w = w.rotate_left(16));
        }
    }

    fn poly(&self) -> u32 {
        if self.ctl & CTL_POLYMIRR != 0 {
            self.poly.reverse_bits()
        } else {
            self.poly
        }
    }

    fn crc_word(&mut self, w: u32) {
        self.result = self.lut.update(self.poly(), self.result, &[w]);
    }

    fn result_view(&self, v: u32) -> u32 {
        if self.ctl & CTL_RSLTMIRR != 0 {
            v.reverse_bits()
        } else {
            v
        }
    }

    fn count(&mut self) {
        if !self.counting {
            return;
        }
        self.dcnt = self.dcnt.wrapping_sub(1);
        if self.dcnt == 0 {
            self.stat |= STAT_DCNTEXP;
            self.result_fin = self.result_view(self.result);
            // HRM Table 14-6 OPMODE: both compute/compare modes (1 transfer, 3 scan) compare.
            if matches!(self.mode(), MODE_COPY | MODE_COMPUTE) {
                let comp = if self.ctl & CTL_CMPMIRR != 0 {
                    self.comp.reverse_bits()
                } else {
                    self.comp
                };
                if comp != self.result_fin {
                    self.stat |= STAT_CMPERR;
                }
            }
            // HRM Table 14-6 AUTOCLRZ/AUTOCLRF: with IRRSTALL, at expiry, for the next
            // operation; each needs the other clear.
            if self.ctl & CTL_IRRSTALL != 0 {
                match self.ctl & (CTL_AUTOCLRZ | CTL_AUTOCLRF) {
                    CTL_AUTOCLRZ => self.result = 0,
                    CTL_AUTOCLRF => self.result = 0xffff_ffff,
                    _ => {}
                }
            }
            self.dcnt = self.dcntrld;
            self.counting = self.dcntrld != 0;
        }
    }

    /// A copy with its count out and nothing to reload: the engine takes no more of a source's
    /// words until `CTL` or `DCNT` changes that (see the module doc).
    pub fn copy_held(&self) -> bool {
        self.enabled() && self.mode() == MODE_COPY && !self.counting
    }

    /// Whether [`CrcEngine::copy_held`] applies and the engine has bytes of a stream waiting.
    pub fn holds_stream(&self) -> bool {
        self.copy_held() && !self.partial.is_empty()
    }

    /// What the engine holds of its source's stream, to go on now.
    pub fn take_held(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.partial)
    }

    /// Whether the fill mode can produce another word.
    pub fn can_fill(&self) -> bool {
        self.enabled() && self.mode() == MODE_FILL && self.counting
    }

    /// The next fill word.
    pub fn fill_word(&mut self) -> Option<u32> {
        if !self.can_fill() {
            return None;
        }
        let v = self.fillval;
        self.count();
        Some(v)
    }

    /// Up to `n` fill words at once: the word (`FILLVAL`) and how many, the same as that many
    /// calls of [`CrcEngine::fill_word`].
    pub fn fill_words(&mut self, n: usize) -> (u32, usize) {
        let mut made = 0;
        while made < n && self.can_fill() {
            let k = self.before_expiry(n - made);
            self.dcnt = self.dcnt.wrapping_sub(k as u32);
            made += k;
            if made < n {
                self.count();
                made += 1;
            }
        }
        (self.fillval, made)
    }

    /// How many of the next `n` words only count `DCNT` down: those before the one that runs it
    /// out.
    fn before_expiry(&self, n: usize) -> usize {
        n.min(self.dcnt.wrapping_sub(1) as usize)
    }

    /// Whole words through a counting copy or compute, none of which runs `DCNT` out
    /// ([`CrcEngine::before_expiry`]): the same as [`CrcEngine::input_word`] on each, a copy's
    /// words passed on in place.
    fn block(&mut self, data: &mut [u8]) {
        let poly = self.poly();
        let pass_mirrored = self.mode() == MODE_COPY && self.ctl & CTL_FDSEL != 0;
        let mut buf = [0u32; BLOCK_WORDS];
        for part in data.chunks_mut(4 * BLOCK_WORDS) {
            let words = part.as_chunks_mut::<4>().0;
            let m = &mut buf[..words.len()];
            for (m, w) in m.iter_mut().zip(words.iter()) {
                *m = u32::from_le_bytes(*w);
            }
            self.mirror_words(m);
            self.result = self.lut.update(poly, self.result, m);
            if pass_mirrored {
                for (w, m) in words.iter_mut().zip(m.iter()) {
                    *w = m.to_le_bytes();
                }
            }
            self.dcnt = self.dcnt.wrapping_sub(words.len() as u32);
        }
    }

    /// One input word; returns the word passed on (copy mode), if any.
    pub fn input_word(&mut self, w: u32) -> Option<u32> {
        if !self.enabled() {
            return Some(w);
        }
        let m = self.mirror(w);
        let counting = self.counting;
        let out = match self.mode() {
            MODE_COPY => {
                if counting {
                    self.crc_word(m);
                }
                Some(if self.ctl & CTL_FDSEL != 0 { m } else { w })
            }
            MODE_COMPUTE => {
                if counting {
                    self.crc_word(m);
                }
                None
            }
            MODE_VERIFY => {
                // HRM §Memory Scan Data Verify: against `COMP`; the failing word's `DCNT` is
                // captured unless CMPERR is already set (Table 14-18).
                if counting && m != self.comp {
                    if self.stat & STAT_CMPERR == 0 {
                        self.dcntcap = self.dcnt;
                    }
                    self.stat |= STAT_CMPERR;
                }
                None
            }
            _ => None,
        };
        self.count();
        out
    }

    /// Bytes from a source stream (little-endian words); returns the bytes passed on. A copy
    /// with the engine disabled passes everything; a partial word waits for the rest, and a
    /// copy with its count out ([`CrcEngine::copy_held`]) keeps what it has not taken.
    pub fn input_bytes(&mut self, data: &[u8]) -> Vec<u8> {
        if !self.enabled() {
            return data.to_vec();
        }
        let mut out = Vec::with_capacity(data.len());
        let mut data = data;
        if self.partial.is_empty() {
            let whole = data.len() & !3;
            let mut taken = 0;
            for c in data[..whole].as_chunks::<4>().0 {
                if self.copy_held() {
                    break;
                }
                if let Some(o) = self.input_word(u32::from_le_bytes(*c)) {
                    out.extend_from_slice(&o.to_le_bytes());
                }
                taken += 4;
            }
            data = &data[taken..];
        }
        for &b in data {
            self.partial.push(b);
            if self.partial.len() == 4 && !self.copy_held() {
                let w = u32::from_le_bytes([
                    self.partial[0],
                    self.partial[1],
                    self.partial[2],
                    self.partial[3],
                ]);
                self.partial.clear();
                if let Some(o) = self.input_word(w) {
                    out.extend_from_slice(&o.to_le_bytes());
                }
            }
        }
        out
    }

    /// [`CrcEngine::input_bytes`] in place: `data` becomes the bytes passed on, without a
    /// copy when the engine is disabled or holds no partial word.
    pub fn input_in_place(&mut self, data: &mut Vec<u8>) {
        if !self.enabled() {
            return;
        }
        if !self.partial.is_empty() {
            *data = self.input_bytes(data);
            return;
        }
        // Each word read is at or past each word written: `w <= r`, and equal in a copy, which
        // passes every word it takes.
        let whole = data.len() & !3;
        let copy = self.mode() == MODE_COPY;
        let (mut r, mut w) = (0, 0);
        while r < whole && !self.copy_held() {
            if self.counting && (copy || self.mode() == MODE_COMPUTE) {
                let n = 4 * self.before_expiry((whole - r) / 4);
                if n > 0 {
                    self.block(&mut data[r..r + n]);
                    r += n;
                    w += if copy { n } else { 0 };
                    continue;
                }
            }
            let word = u32::from_le_bytes([data[r], data[r + 1], data[r + 2], data[r + 3]]);
            if let Some(o) = self.input_word(word) {
                data[w..w + 4].copy_from_slice(&o.to_le_bytes());
                w += 4;
            }
            r += 4;
        }
        self.partial.extend_from_slice(&data[r..]);
        data.truncate(w);
    }

    fn start(&mut self) {
        self.dcnt = self.dcnt_reg;
        self.counting = self.dcnt_reg != 0;
        self.partial.clear();
        self.out_fifo.clear();
    }

    /// A register read (`off` within the block).
    pub fn read(&mut self, off: u32) -> Option<u32> {
        Some(match off {
            CTL => self.ctl,
            DCNT => {
                if self.enabled() {
                    self.dcnt
                } else {
                    self.dcnt_reg
                }
            }
            DCNTRLD => self.dcntrld,
            COMP => self.comp,
            FILLVAL => self.fillval,
            DFIFO => match self.out_fifo.pop_front() {
                Some(w) => w,
                None => self.fill_word().unwrap_or(0),
            },
            INEN => self.inen,
            INEN_SET | INEN_CLR => 0,
            POLY => self.poly,
            STAT => self.stat,
            DCNTCAP => self.dcntcap,
            RESULT_FIN => self.result_fin,
            RESULT_CUR => self.result_view(self.result),
            _ => return None,
        })
    }

    /// A register write; `false` for an offset the engine does not hold.
    pub fn write(&mut self, off: u32, v: u32) -> bool {
        match off {
            CTL => {
                let was = self.enabled();
                self.ctl = v;
                if self.enabled() && !was {
                    self.start();
                }
            }
            DCNT => {
                self.dcnt_reg = v;
                if self.enabled() {
                    self.dcnt = v;
                    self.counting = v != 0;
                }
            }
            DCNTRLD => self.dcntrld = v,
            COMP => self.comp = v,
            FILLVAL => self.fillval = v,
            DFIFO => {
                if let Some(o) = self.input_word(v) {
                    self.out_fifo.push_back(o);
                }
            }
            INEN => self.inen = v,
            INEN_SET => self.inen |= v,
            INEN_CLR => self.inen &= !v,
            POLY => {
                self.poly = v;
                self.stat |= STAT_LUTDONE;
            }
            STAT => self.stat &= !(v & (STAT_CMPERR | STAT_DCNTEXP)),
            DCNTCAP => self.dcntcap = v,
            RESULT_FIN => self.result_fin = v,
            RESULT_CUR => self.result = self.result_view(v),
            _ => return false,
        }
        true
    }

    /// Serialize.
    pub fn snapshot(&self, w: &mut dyn Write) -> std::io::Result<()> {
        for v in [
            self.ctl,
            self.dcnt_reg,
            self.dcntrld,
            self.comp,
            self.fillval,
            self.inen,
            self.poly,
            self.stat,
            self.dcntcap,
            self.result_fin,
            self.result,
            self.dcnt,
        ] {
            w.put_u32(v)?;
        }
        w.put_u8(u8::from(self.counting))?;
        w.put_bytes(&self.partial)?;
        w.put_u32(self.out_fifo.len() as u32)?;
        for &v in &self.out_fifo {
            w.put_u32(v)?;
        }
        Ok(())
    }

    /// The inverse of [`CrcEngine::snapshot`].
    pub fn restore(&mut self, r: &mut dyn Read) -> std::io::Result<()> {
        for v in [
            &mut self.ctl,
            &mut self.dcnt_reg,
            &mut self.dcntrld,
            &mut self.comp,
            &mut self.fillval,
            &mut self.inen,
            &mut self.poly,
            &mut self.stat,
            &mut self.dcntcap,
            &mut self.result_fin,
            &mut self.result,
            &mut self.dcnt,
        ] {
            *v = r.get_u32()?;
        }
        self.counting = r.get_u8()? != 0;
        self.partial = r.get_bytes(1 << 26)?;
        self.out_fifo.clear();
        for _ in 0..r.get_u32()? {
            self.out_fifo.push_back(r.get_u32()?);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The CRC-32 the bootloader's software computes (`bf_crc32` → zlib `crc32`; spiboot's slot
    /// check and `upgrade_crc32` use it), reproduced by the engine in compute mode: polynomial
    /// 0x04C11DB7, bit and byte mirrored input, result cleared to ones and mirrored, final XOR
    /// in software. Fed through `DFIFO` as the core would.
    #[test]
    fn compute_mode_matches_images_crc32() {
        let data: Vec<u8> = (0..1024u32).map(|i| (i * 37 + 11) as u8).collect();
        for len in [4usize, 8, 64, 1024] {
            let mut e = CrcEngine::new();
            e.write(POLY, 0x04c1_1db7);
            e.write(DCNT, (len / 4) as u32);
            e.write(COMP, images::crc32::crc32(&data[..len]) ^ 0xffff_ffff);
            e.write(RESULT_CUR, 0xffff_ffff); // the seed (HRM programming model step 3)
            e.write(
                CTL,
                (MODE_COMPUTE << 4) | CTL_BITMIRR | CTL_BYTMIRR | CTL_RSLTMIRR | CTL_BLKEN,
            );
            for c in data[..len].chunks(4) {
                e.write(DFIFO, u32::from_le_bytes([c[0], c[1], c[2], c[3]]));
            }
            assert_eq!(
                e.read(RESULT_FIN).unwrap() ^ 0xffff_ffff,
                images::crc32::crc32(&data[..len]),
                "{len} bytes"
            );
            assert_eq!(e.read(STAT).unwrap() & STAT_DCNTEXP, STAT_DCNTEXP);
            assert_eq!(e.read(STAT).unwrap() & STAT_CMPERR, 0, "COMP matched");
        }
        // the check value through the byte path
        let mut e = CrcEngine::new();
        e.write(POLY, 0x04c1_1db7);
        e.write(DCNT, 3);
        e.write(RESULT_CUR, 0xffff_ffff);
        e.write(
            CTL,
            (MODE_COMPUTE << 4) | CTL_BITMIRR | CTL_BYTMIRR | CTL_RSLTMIRR | 1,
        );
        assert!(e.input_bytes(b"123456789abc").is_empty());
        assert_eq!(
            e.read(RESULT_CUR).unwrap() ^ 0xffff_ffff,
            images::crc32::crc32(b"123456789abc")
        );
        // a wrong COMP sets CMPERR, and STAT = 0x12 clears it
        let mut e = CrcEngine::new();
        e.write(POLY, 0x04c1_1db7);
        e.write(DCNT, 1);
        e.write(COMP, 0);
        e.write(CTL, (MODE_COMPUTE << 4) | CTL_AUTOCLRF | 1);
        e.write(DFIFO, 0x1234_5678);
        assert_ne!(e.read(STAT).unwrap() & STAT_CMPERR, 0);
        e.write(STAT, 0x12);
        assert_eq!(e.read(STAT).unwrap() & (STAT_CMPERR | STAT_DCNTEXP), 0);
    }

    /// HRM Tables 14-13/14-14: `INEN_CLR` and `INEN_SET` are R0/WC and R0/WS: they read 0 and
    /// change only `INEN`.
    #[test]
    fn inen_set_and_clr_read_zero() {
        let mut e = CrcEngine::new();
        e.write(INEN_SET, 0x12);
        assert_eq!(e.read(INEN), Some(0x12));
        assert_eq!(e.read(INEN_SET), Some(0));
        assert_eq!(e.read(INEN_CLR), Some(0));
        e.write(INEN_CLR, 0x02);
        assert_eq!(e.read(INEN), Some(0x10));
    }

    /// HRM §Memory Scan Data Verify (p. 505): each word is compared with `COMP` (not
    /// `FILLVAL`); a mismatch sets CMPERR and captures `DCNT` in `DCNTCAP`, and while CMPERR is
    /// set `DCNTCAP` captures nothing more (Table 14-18).
    #[test]
    fn verify_mode_compares_comp_and_captures_dcnt() {
        let mut e = CrcEngine::new();
        e.write(POLY, 0x04c1_1db7);
        e.write(FILLVAL, 0xdead_beef);
        e.write(COMP, 0x5555_5555);
        e.write(DCNT, 5);
        e.write(CTL, (MODE_VERIFY << 4) | CTL_BLKEN);
        e.write(DFIFO, 0x5555_5555);
        e.write(DFIFO, 0x5555_5555);
        assert_eq!(
            e.read(STAT).unwrap() & STAT_CMPERR,
            0,
            "words equal to COMP pass"
        );
        e.write(DFIFO, 0xdead_beef);
        assert_ne!(
            e.read(STAT).unwrap() & STAT_CMPERR,
            0,
            "FILLVAL is not the reference"
        );
        assert_eq!(e.read(DCNTCAP), Some(3), "DCNT of the failing word");
        e.write(DFIFO, 0x0000_0001);
        assert_eq!(e.read(DCNTCAP), Some(3), "no capture while CMPERR is set");
        e.write(STAT, STAT_CMPERR);
        e.write(DFIFO, 0x0000_0002);
        assert_eq!(
            e.read(DCNTCAP),
            Some(1),
            "capture re-enabled once CMPERR is cleared"
        );
        assert_ne!(e.read(STAT).unwrap() & STAT_DCNTEXP, 0);
    }

    /// HRM Table 14-6 OPMODE 1 is "CRC compute/compare memory transfer": the data passes on and
    /// at `DCNT` expiry `RESULT_FIN` is compared with `COMP` as in the scan mode (p. 506).
    #[test]
    fn transfer_mode_compares_at_expiry() {
        let run = |comp: u32| {
            let mut e = CrcEngine::new();
            e.write(POLY, 0x04c1_1db7);
            e.write(COMP, comp);
            e.write(DCNT, 2);
            e.write(CTL, (MODE_COPY << 4) | CTL_BLKEN);
            assert_eq!(
                e.input_bytes(&[1, 2, 3, 4, 5, 6, 7, 8]),
                [1, 2, 3, 4, 5, 6, 7, 8]
            );
            assert_ne!(e.read(STAT).unwrap() & STAT_DCNTEXP, 0);
            (
                e.read(STAT).unwrap() & STAT_CMPERR,
                e.read(RESULT_FIN).unwrap(),
            )
        };
        let (err, fin) = run(0);
        assert_ne!(fin, 0);
        assert_ne!(err, 0, "a wrong COMP sets CMPERR in transfer mode");
        assert_eq!(run(fin).0, 0, "the right COMP does not");
    }

    /// HRM Table 14-6 AUTOCLRZ/AUTOCLRF: the result is cleared to zeros/ones when `DCNT`
    /// expires with IRRSTALL set (after `RESULT_FIN` is latched), not when the block is
    /// enabled; with both set neither acts; the seed is otherwise `RESULT_CUR` (programming
    /// model step 3, p. 508).
    #[test]
    fn auto_clear_at_expiry_with_irrstall() {
        let run = |ctl: u32| {
            let mut e = CrcEngine::new();
            e.write(POLY, 0x04c1_1db7);
            e.write(RESULT_CUR, 0x1234_5678);
            e.write(DCNT, 1);
            e.write(DCNTRLD, 1);
            e.write(CTL, (MODE_COMPUTE << 4) | ctl | CTL_BLKEN);
            let seeded = e.read(RESULT_CUR).unwrap();
            e.write(DFIFO, 0xa5a5_0f0f);
            (
                seeded,
                e.read(RESULT_FIN).unwrap(),
                e.read(RESULT_CUR).unwrap(),
            )
        };
        let (seed, fin, cur) = run(CTL_AUTOCLRF);
        assert_eq!(seed, 0x1234_5678, "enabling does not clear the seed");
        assert_eq!(cur, fin, "no IRRSTALL: no auto clear");
        let (_, fin1, cur) = run(CTL_IRRSTALL | CTL_AUTOCLRF);
        assert_eq!((fin1, cur), (fin, 0xffff_ffff), "AUTOCLRF after the latch");
        let (_, _, cur) = run(CTL_IRRSTALL | CTL_AUTOCLRZ);
        assert_eq!(cur, 0, "AUTOCLRZ");
        let (_, _, cur) = run(CTL_IRRSTALL | CTL_AUTOCLRZ | CTL_AUTOCLRF);
        assert_eq!(cur, fin, "both set: neither acts");
    }

    /// The display's copy set-up (`0x8c0c9d3c`): `CTL = 0`, `STAT = 0x12`, `DCNT`, `DCNTRLD
    /// = 0`, `CTL = 0x10`, `|= 0xe0000`, `|= 1`; each pixel's bytes come out high first. The
    /// poll on `STAT` bit 19 after the `POLY` write.
    #[test]
    fn display_copy_and_fill_set_ups() {
        let mut e = CrcEngine::new();
        e.write(POLY, 0x1234_5678);
        assert_eq!(
            e.read(STAT).unwrap() & STAT_LUTDONE,
            STAT_LUTDONE,
            "LUTDONE after POLY"
        );
        e.write(CTL, 0);
        e.write(STAT, 0x12);
        e.write(DCNT, 2);
        e.write(DCNTRLD, 0);
        e.write(CTL, 0x10);
        let c = e.read(CTL).unwrap();
        e.write(CTL, c | 0xe_0000);
        let c = e.read(CTL).unwrap();
        e.write(CTL, c | 1);
        // two RGB565 pixels 0xA1B2, 0xC3D4 in memory (little-endian), then two more
        let out = e.input_bytes(&[0xb2, 0xa1, 0xd4, 0xc3, 0x01, 0x02, 0x03, 0x04]);
        assert_eq!(out, [0xa1, 0xb2, 0xc3, 0xd4, 0x02, 0x01, 0x04, 0x03]);
        assert_ne!(e.read(STAT).unwrap() & STAT_DCNTEXP, 0);
        // without FDSEL the data passes unmirrored
        e.write(CTL, 0);
        e.write(DCNT, 1);
        e.write(CTL, 0x6_0011);
        assert_eq!(e.input_bytes(&[1, 2, 3, 4]), [1, 2, 3, 4]);
        // the fill (0x8c0c9100): DCNT words of FILLVAL, then nothing
        e.write(CTL, 0);
        e.write(STAT, 0x12);
        e.write(DCNT, 3);
        e.write(DCNTRLD, 0);
        e.write(FILLVAL, 0xffff_ffff);
        e.write(CTL, 0x20);
        let c = e.read(CTL).unwrap();
        e.write(CTL, c | 1);
        assert_eq!(e.fill_word(), Some(0xffff_ffff));
        assert_eq!(e.fill_word(), Some(0xffff_ffff));
        assert_eq!(e.read(DCNT), Some(1));
        assert_eq!(e.fill_word(), Some(0xffff_ffff));
        assert_eq!(e.fill_word(), None);
        // the OS's reset of every register (at 0x8c0c8f08) reads back
        for (off, v) in [(RESULT_FIN, 0), (RESULT_CUR, 0), (COMP, 0), (FILLVAL, 0)] {
            e.write(off, v);
            assert_eq!(e.read(off), Some(v));
        }
        let mut s = Vec::new();
        e.snapshot(&mut s).unwrap();
        let mut e2 = CrcEngine::new();
        e2.restore(&mut s.as_slice()).unwrap();
        assert_eq!(e, e2);
    }

    /// `// observed:` waffle-boot on a real unit, 2026-11-06, one case: with `CTL` left at
    /// `0x000E0011` the stream delivered nothing until `CTL` was written 0, then at once. The
    /// emulated run of that case shows why: the copy's count had run out with nothing to reload
    /// (`DCNT` = `DCNTRLD` = 0, DCNTEXP set). From there the engine takes no more of the source's
    /// words (HRM p. 503: `DCNT` holds "the number of words remaining"; p. 504: "words waiting for
    /// processing"). What it holds goes on when `CTL` turns it off, raw.
    #[test]
    fn a_copy_with_its_count_out_holds_the_stream() {
        let mut e = CrcEngine::new();
        e.write(DCNT, 1);
        e.write(CTL, 0x000e_0011);
        assert!(!e.copy_held());
        // the last word of the operation goes through, the next ones wait
        assert_eq!(
            e.input_bytes(&[0xb2, 0xa1, 0xd4, 0xc3, 1, 2, 3, 4, 5]),
            [0xa1, 0xb2, 0xc3, 0xd4]
        );
        assert_eq!(e.read(DCNT), Some(0));
        assert_ne!(e.read(STAT).unwrap() & STAT_DCNTEXP, 0);
        assert!(e.copy_held());
        assert_eq!(e.input_bytes(&[6, 7]), [], "still nothing");
        let mut more = vec![8, 9, 10, 11];
        e.input_in_place(&mut more);
        assert_eq!(more, [] as [u8; 0], "in place, the same");
        // a snapshot keeps what it holds, past 4 bytes
        let mut s = Vec::new();
        e.snapshot(&mut s).unwrap();
        let mut e2 = CrcEngine::new();
        e2.restore(&mut s.as_slice()).unwrap();
        assert_eq!(e, e2);
        assert_eq!(e.take_held(), [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]);
        // off, the data passes unmirrored
        e.write(CTL, 0);
        assert!(!e.copy_held());
        assert_eq!(e.input_bytes(&[1, 2]), [1, 2]);
        // enabled with no count at all: the same
        let mut e = CrcEngine::new();
        e.write(CTL, 0x000e_0011);
        assert!(e.copy_held());
        assert_eq!(e.input_bytes(&[1, 2, 3, 4]), []);
        // a reload keeps the block counting: no hold
        let mut e = CrcEngine::new();
        e.write(DCNT, 1);
        e.write(DCNTRLD, 1);
        e.write(CTL, 0x000e_0011);
        assert_eq!(e.input_bytes(&[1, 2, 3, 4, 5, 6, 7, 8]).len(), 8);
        assert!(!e.copy_held());
    }

    /// The table-driven update against the bitwise definition it replaced: random
    /// polynomials and register values, then whole engines in lockstep (one forced bitwise)
    /// over random streams in every `OPMODE` (copy, fill, compute, verify, and the unused
    /// ones) with random mirroring, auto-clear, reload and compare settings, polynomial and
    /// `RESULT_CUR` writes mid-stream. Every output and every register must agree.
    #[test]
    fn input_in_place_equals_input_bytes() {
        // every mode, both FDSEL settings, with and without a partial word held
        for mode in [MODE_COPY, MODE_COMPUTE, MODE_VERIFY, MODE_FILL] {
            for fdsel in [0, CTL_FDSEL] {
                for lead in [0usize, 1, 3, 5] {
                    let mk = || {
                        let mut e = CrcEngine::new();
                        e.write(DCNT, 7);
                        e.write(DCNTRLD, 3);
                        e.write(POLY, 0x04c1_1db7);
                        e.write(CTL, CTL_BLKEN | (mode << 4) | fdsel | CTL_BYTMIRR);
                        e
                    };
                    let (mut a, mut b) = (mk(), mk());
                    let data: Vec<u8> = (0..23u8).map(|x| x.wrapping_mul(37)).collect();
                    let first = &data[..lead];
                    let rest = &data[lead..];
                    let mut got = first.to_vec();
                    b.input_in_place(&mut got);
                    assert_eq!(got, a.input_bytes(first));
                    let mut got = rest.to_vec();
                    b.input_in_place(&mut got);
                    assert_eq!(got, a.input_bytes(rest), "mode {mode} lead {lead}");
                    assert_eq!(a, b);
                }
            }
        }
        let mut off = CrcEngine::new();
        let mut v = vec![1, 2, 3];
        off.input_in_place(&mut v);
        assert_eq!(v, [1, 2, 3]);
    }

    /// The block paths ([`CrcEngine::input_in_place`], [`CrcEngine::fill_words`]) against the word
    /// at a time with the bitwise update: every mode and mirroring, counts that run out before,
    /// at and after a block's end, once and with a reload, and streams cut anywhere.
    #[test]
    fn blocks_equal_words() {
        let mut s = 0x6a09_e667_f3bc_c908u64;
        let mut rnd = || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            s
        };
        let (mut expired_inside, mut held) = (0, 0);
        for round in 0..3000u32 {
            let ctl = CTL_BLKEN
                | ((1 + round % 5) << 4)
                | (rnd() as u32 & 0x7f << 16)
                | (rnd() as u32 & (CTL_IRRSTALL | CTL_AUTOCLRZ | CTL_AUTOCLRF));
            let (mut fast, mut slow) = (CrcEngine::new(), CrcEngine::new());
            slow.lut.bitwise = true;
            let near = |r: u64| match r % 4 {
                0 => 0,
                1 => 1 + (r >> 8) as u32 % 4,
                2 => 60 + (r >> 8) as u32 % 10,
                _ => (r >> 8) as u32 % 500,
            };
            let set = [
                (POLY, rnd() as u32),
                (DCNT, near(rnd())),
                (DCNTRLD, near(rnd())),
                (COMP, rnd() as u32),
                (FILLVAL, rnd() as u32),
                (RESULT_CUR, rnd() as u32),
                (CTL, ctl),
            ];
            for (off, v) in set {
                fast.write(off, v);
                slow.write(off, v);
            }
            for _ in 0..6 {
                // whole words mostly, so that few rounds stay on the partial word's path
                let cut = if rnd() % 8 == 0 { rnd() % 4 } else { 0 };
                let n = 4 * near(rnd()) as usize + cut as usize;
                let data: Vec<u8> = (0..n).map(|_| rnd() as u8).collect();
                let mut got = data.clone();
                let before = slow.dcnt;
                fast.input_in_place(&mut got);
                assert_eq!(got, slow.input_bytes(&data), "round {round} ctl {ctl:08x}");
                assert_eq!(fast, slow, "round {round} ctl {ctl:08x} {n} bytes");
                expired_inside += u32::from(before > 1 && (before as usize) < n / 4);
                held += u32::from(slow.holds_stream());
                let n = near(rnd()) as usize;
                let made = (0..n).map_while(|_| slow.fill_word()).count();
                let got = fast.fill_words(n);
                assert_eq!(got, (slow.fillval, made), "round {round}: fill of {n}");
                assert_eq!(fast, slow, "round {round} ctl {ctl:08x}: fill of {n}");
                if rnd() % 4 == 0 {
                    let v = near(rnd());
                    fast.write(DCNT, v);
                    slow.write(DCNT, v);
                }
            }
        }
        assert!(
            expired_inside > 1000 && held > 100,
            "{expired_inside} {held}"
        );
    }

    #[test]
    fn tables_equal_the_bitwise_update_in_every_mode() {
        let mut s = 0x9e37_79b9_7f4a_7c15u64;
        let mut rnd = || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            s
        };
        let mut lut = Lut::default();
        for _ in 0..5_000 {
            let (poly, c) = (rnd() as u32, rnd() as u32);
            let fast = word_update(&lut.tables(poly)[0], c);
            assert_eq!(fast, crc_bitwise(poly, c), "poly {poly:08x} reg {c:08x}");
        }
        let flags = [
            CTL_AUTOCLRZ,
            CTL_AUTOCLRF,
            CTL_IRRSTALL,
            CTL_BITMIRR,
            CTL_BYTMIRR,
            CTL_W16SWP,
            CTL_FDSEL,
            CTL_RSLTMIRR,
            CTL_POLYMIRR,
            CTL_CMPMIRR,
        ];
        let regs = [
            0, DCNT, DCNTRLD, COMP, FILLVAL, POLY, STAT, RESULT_CUR, RESULT_FIN,
        ];
        for round in 0..3000u32 {
            let mode = round % 8;
            let mut ctl = (mode << 4) | CTL_BLKEN;
            for f in flags {
                if rnd() & 1 != 0 {
                    ctl |= f;
                }
            }
            let mut fast = CrcEngine::new();
            let mut slow = CrcEngine::new();
            slow.lut.bitwise = true;
            let set = |a: &mut CrcEngine, b: &mut CrcEngine, off: u32, v: u32| {
                assert_eq!(a.write(off, v), b.write(off, v));
            };
            set(&mut fast, &mut slow, POLY, rnd() as u32);
            set(&mut fast, &mut slow, DCNT, (rnd() % 40) as u32);
            set(&mut fast, &mut slow, DCNTRLD, (rnd() % 3 * 7) as u32);
            set(&mut fast, &mut slow, COMP, rnd() as u32);
            set(&mut fast, &mut slow, RESULT_CUR, rnd() as u32);
            set(&mut fast, &mut slow, CTL, ctl);
            for _ in 0..30 {
                match rnd() % 8 {
                    0 => {
                        let v = rnd() as u32;
                        set(&mut fast, &mut slow, DFIFO, v);
                    }
                    1 => assert_eq!(fast.read(DFIFO), slow.read(DFIFO)),
                    2 => assert_eq!(fast.fill_word(), slow.fill_word()),
                    3 => {
                        let off = regs[(rnd() % regs.len() as u64) as usize];
                        let v = rnd() as u32;
                        if off != 0 && off != STAT {
                            set(&mut fast, &mut slow, off, v);
                        }
                    }
                    _ => {
                        let n = (rnd() % 23) as usize;
                        let data: Vec<u8> = (0..n).map(|_| rnd() as u8).collect();
                        assert_eq!(fast.input_bytes(&data), slow.input_bytes(&data));
                    }
                }
                assert_eq!(fast, slow, "round {round} ctl {ctl:08x}");
                for off in regs {
                    assert_eq!(fast.read(off), slow.read(off), "round {round} reg {off:x}");
                }
            }
        }
    }
}
