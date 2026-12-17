//! ADSP-BF70x LDR boot streams: the format of `os.ldr`, `bootloader.ldr`, spiboot and the two
//! SPI-flash bootloader slots.
//!
//! Sources: the block header layout and flag bits as the maintainers' `ldr_unpack.py` documents
//! them, which follow the BF70x boot ROM's block format; the FIRST-block argument and
//! the checksum rule as `tools/ldr/ldr_pack.py` rebuilds them; the two-DXE shape of the
//! bootloader (an INIT stage ending in an INIT block, then the main stage ending in FINAL) as
//! observed in the bootloader's LDR; the `0xAD` check `boot_bfs_send_block` makes and the FINAL
//! block (code bit 15) that ends a stream as observed in the two-CPU boot.
//!
//! A block is a 16-byte little-endian header followed by `count` payload bytes, except a FILL
//! block, which has no payload (the ROM fills `count` bytes with the argument word):
//!
//! | Word | Bits | Field |
//! | --- | --- | --- |
//! | 0 | 31:24 | `0xAD` signature |
//! | 0 | 23:16 | header checksum: the XOR of all 16 header bytes is zero |
//! | 0 | 15:0 | flags ([`flags`]) |
//! | 1 | | target address |
//! | 2 | | byte count |
//! | 3 | | argument (FILL value; for a FIRST block, the offset from it to its DXE's last block) |
//!
//! A file can hold several streams; after a FINAL block the next header starts at the next
//! 4-byte step whose fourth byte is `0xAD` (as `ldr_unpack.py` skips padding). Bytes between a
//! FINAL block and the next header, and after the last block, are kept as the block's
//! [`Block::trailer`] so a parsed file writes back byte-identically.

use std::fmt;

/// Length of a block header.
pub const HEADER_LEN: usize = 16;
/// The block code's signature byte (bits 31:24).
pub const SIGNATURE: u8 = 0xAD;

/// Block code flag bits (bits 15:0 of word 0).
pub mod flags {
    /// DMA code (bits 3:0): the transfer width the ROM uses.
    pub const DMACODE_MASK: u16 = 0x000F;
    pub const SAVE: u16 = 1 << 4;
    pub const AUX: u16 = 1 << 5;
    /// No payload in the stream; the ROM fills `count` bytes with the argument.
    pub const FILL: u16 = 1 << 8;
    pub const QUICKBOOT: u16 = 1 << 9;
    pub const CALLBACK: u16 = 1 << 10;
    /// The ROM calls the code at the target address after loading, then continues the stream.
    pub const INIT: u16 = 1 << 11;
    /// The ROM skips the payload.
    pub const IGNORE: u16 = 1 << 12;
    pub const INDIRECT: u16 = 1 << 13;
    /// First block of a DXE; its argument is the offset to the DXE's last (INIT or FINAL) block.
    pub const FIRST: u16 = 1 << 14;
    /// Last block of a stream; the ROM then starts the application.
    pub const FINAL: u16 = 1 << 15;

    /// Flag names in the order `ldr_unpack.py` prints them.
    pub const NAMES: [(u16, &str); 10] = [
        (FINAL, "FINAL"),
        (FIRST, "FIRST"),
        (INDIRECT, "INDIRECT"),
        (IGNORE, "IGNORE"),
        (INIT, "INIT"),
        (CALLBACK, "CALLBACK"),
        (QUICKBOOT, "QUICKBOOT"),
        (FILL, "FILL"),
        (AUX, "AUX"),
        (SAVE, "SAVE"),
    ];
}

/// Errors from parsing an LDR stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LdrError {
    /// The header at `offset` does not carry the `0xAD` signature.
    BadSignature { offset: usize, code: u32 },
    /// The header at `offset` fails the XOR checksum.
    BadChecksum { offset: usize },
    /// The block at `offset` runs past the end of the data.
    Truncated { offset: usize },
    /// The data ended before a FINAL block (only for [`Ldr::parse_stream`]).
    NoFinal { end: usize },
    /// No block at all.
    Empty,
}

impl fmt::Display for LdrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LdrError::BadSignature { offset, code } => {
                write!(f, "no 0xAD signature at offset {offset:#x}: {code:#010x}")
            }
            LdrError::BadChecksum { offset } => {
                write!(f, "header checksum fails at offset {offset:#x}")
            }
            LdrError::Truncated { offset } => {
                write!(f, "block at offset {offset:#x} runs past the end")
            }
            LdrError::NoFinal { end } => write!(f, "no FINAL block before offset {end:#x}"),
            LdrError::Empty => write!(f, "no LDR block"),
        }
    }
}

impl std::error::Error for LdrError {}

/// The fields of a block header; the signature and checksum are derived on encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockHeader {
    pub flags: u16,
    pub addr: u32,
    pub count: u32,
    pub arg: u32,
}

impl BlockHeader {
    /// The checksum byte that makes the XOR of the 16 header bytes zero.
    pub fn checksum(&self) -> u8 {
        let mut h = self.raw(0);
        h[2] = 0;
        h.iter().fold(0, |x, b| x ^ b)
    }

    fn raw(&self, checksum: u8) -> [u8; HEADER_LEN] {
        let code = (SIGNATURE as u32) << 24 | (checksum as u32) << 16 | self.flags as u32;
        let mut h = [0u8; HEADER_LEN];
        h[0..4].copy_from_slice(&code.to_le_bytes());
        h[4..8].copy_from_slice(&self.addr.to_le_bytes());
        h[8..12].copy_from_slice(&self.count.to_le_bytes());
        h[12..16].copy_from_slice(&self.arg.to_le_bytes());
        h
    }

    /// The 16 header bytes, with the signature and a correct checksum.
    pub fn encode(&self) -> [u8; HEADER_LEN] {
        self.raw(self.checksum())
    }

    /// Decodes a header at `offset` of `data` (which must hold 16 bytes there). Returns the
    /// header and whether its checksum holds; a missing signature is an error.
    pub fn decode(data: &[u8], offset: usize) -> Result<(BlockHeader, bool), LdrError> {
        let h = data
            .get(offset..offset + HEADER_LEN)
            .ok_or(LdrError::Truncated { offset })?;
        let code = crate::le::u32_at(h, 0);
        if (code >> 24) as u8 != SIGNATURE {
            return Err(LdrError::BadSignature { offset, code });
        }
        let hdr = BlockHeader {
            flags: code as u16,
            addr: crate::le::u32_at(h, 4),
            count: crate::le::u32_at(h, 8),
            arg: crate::le::u32_at(h, 12),
        };
        let ok = h.iter().fold(0u8, |x, b| x ^ b) == 0;
        Ok((hdr, ok))
    }

    pub fn has(&self, flag: u16) -> bool {
        self.flags & flag != 0
    }

    pub fn dmacode(&self) -> u8 {
        (self.flags & flags::DMACODE_MASK) as u8
    }

    /// Payload bytes the block carries in the stream (zero for FILL).
    pub fn stream_payload_len(&self) -> usize {
        if self.has(flags::FILL) {
            0
        } else {
            self.count as usize
        }
    }

    /// The flag names, `ldr_unpack.py` style (`FIRST+IGNORE`, or `-` for none).
    pub fn flag_names(&self) -> String {
        let n: Vec<&str> = flags::NAMES
            .iter()
            .filter(|(b, _)| self.has(*b))
            .map(|(_, n)| *n)
            .collect();
        if n.is_empty() {
            "-".into()
        } else {
            n.join("+")
        }
    }
}

/// One block: its header, its payload (empty for FILL) and any bytes that follow it before the
/// next header (padding after a FINAL block, or the tail of the file after the last block).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    pub header: BlockHeader,
    pub payload: Vec<u8>,
    pub trailer: Vec<u8>,
    /// Offset of the header in the parsed data (informational; the writer lays blocks out anew).
    pub offset: usize,
}

impl Block {
    /// The bytes the block places in memory: the payload, or for FILL the argument repeated
    /// (`count / 4` words, as `ldr_unpack.py` expands it). IGNORE blocks place nothing.
    pub fn memory_bytes(&self) -> Vec<u8> {
        let h = &self.header;
        if h.has(flags::IGNORE) {
            Vec::new()
        } else if h.has(flags::FILL) {
            h.arg.to_le_bytes().repeat(h.count as usize / 4)
        } else {
            self.payload.clone()
        }
    }

    fn stream_len(&self) -> usize {
        HEADER_LEN + self.payload.len() + self.trailer.len()
    }
}

/// A parsed LDR file: its blocks in stream order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ldr {
    pub blocks: Vec<Block>,
}

/// Where the padding after a FINAL block ends: the next 4-byte step whose fourth byte is the
/// signature, or the end of the data (`ldr_unpack.py`'s rule).
fn skip_padding(data: &[u8], mut off: usize) -> usize {
    while off + 4 <= data.len() && data[off + 3] != SIGNATURE {
        off += 4;
    }
    off
}

fn parse_block(data: &[u8], off: usize) -> Result<(Block, usize), LdrError> {
    let (header, ok) = BlockHeader::decode(data, off)?;
    if !ok {
        return Err(LdrError::BadChecksum { offset: off });
    }
    let start = off + HEADER_LEN;
    let end = start
        .checked_add(header.stream_payload_len())
        .filter(|&e| e <= data.len())
        .ok_or(LdrError::Truncated { offset: off })?;
    let block = Block {
        header,
        payload: data[start..end].to_vec(),
        trailer: Vec::new(),
        offset: off,
    };
    Ok((block, end))
}

impl Ldr {
    /// Parses a whole LDR file: every stream in it, with the padding between streams and the
    /// tail after the last block kept as trailers. Every header must carry the signature and a
    /// correct checksum.
    pub fn parse(data: &[u8]) -> Result<Ldr, LdrError> {
        let mut blocks: Vec<Block> = Vec::new();
        let mut off = 0;
        while off + HEADER_LEN <= data.len() {
            let (block, end) = parse_block(data, off)?;
            let is_final = block.header.has(flags::FINAL);
            blocks.push(block);
            off = end;
            if is_final {
                let next = skip_padding(data, off);
                let last = blocks.last_mut().unwrap();
                if next + HEADER_LEN <= data.len() {
                    last.trailer = data[off..next].to_vec();
                    off = next;
                } else {
                    last.trailer = data[off..].to_vec();
                    off = data.len();
                }
            }
        }
        match blocks.last_mut() {
            None => return Err(LdrError::Empty),
            Some(last) => last.trailer.extend_from_slice(&data[off..]),
        }
        Ok(Ldr { blocks })
    }

    /// Parses one stream starting at `start`, up to and including its FINAL block, as the boot
    /// ROM and `boot_bfs_send_block` walk a flash slot. Returns the blocks (with empty trailers)
    /// and the offset just past the FINAL block.
    pub fn parse_stream(data: &[u8], start: usize) -> Result<(Vec<Block>, usize), LdrError> {
        let mut blocks = Vec::new();
        let mut off = start;
        loop {
            if off + HEADER_LEN > data.len() {
                return Err(LdrError::NoFinal { end: off });
            }
            let (block, end) = parse_block(data, off)?;
            let is_final = block.header.has(flags::FINAL);
            blocks.push(block);
            off = end;
            if is_final {
                return Ok((blocks, off));
            }
        }
    }

    /// For each FIRST block, the index of its DXE's last block: the first INIT or FINAL block
    /// from it on, before the next FIRST block (`ldr_pack.py`'s rule).
    fn dxe_ends(&self) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        for (k, b) in self.blocks.iter().enumerate() {
            if !b.header.has(flags::FIRST) {
                continue;
            }
            for (j, x) in self.blocks.iter().enumerate().skip(k) {
                if j > k && x.header.has(flags::FIRST) {
                    break;
                }
                if x.header.has(flags::INIT) || x.header.has(flags::FINAL) {
                    out.push((k, j));
                    break;
                }
            }
        }
        out
    }

    /// Offsets each block would have in [`Ldr::to_bytes`]'s output.
    pub fn layout(&self) -> Vec<usize> {
        let mut off = 0;
        self.blocks
            .iter()
            .map(|b| {
                let o = off;
                off += b.stream_len();
                o
            })
            .collect()
    }

    /// The FIRST-block arguments the writer computes, as `(block index, argument)`.
    pub fn first_args(&self) -> Vec<(usize, u32)> {
        let lay = self.layout();
        self.dxe_ends()
            .into_iter()
            .map(|(k, j)| (k, (lay[j] - lay[k]) as u32))
            .collect()
    }

    /// FIRST blocks whose stored argument differs from the computed one:
    /// `(index, stored, computed)`.
    pub fn first_arg_mismatches(&self) -> Vec<(usize, u32, u32)> {
        self.first_args()
            .into_iter()
            .filter(|&(k, a)| self.blocks[k].header.arg != a)
            .map(|(k, a)| (k, self.blocks[k].header.arg, a))
            .collect()
    }

    /// Serialises the blocks: every header rebuilt from its fields (signature, checksum), every
    /// FIRST argument recomputed from the layout, payloads and trailers in order.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut args: Vec<Option<u32>> = vec![None; self.blocks.len()];
        for (k, a) in self.first_args() {
            args[k] = Some(a);
        }
        let mut out = Vec::with_capacity(self.layout().last().map_or(0, |&o| o) + 0x10000);
        for (b, a) in self.blocks.iter().zip(args) {
            let mut h = b.header;
            if let Some(a) = a {
                h.arg = a;
            }
            out.extend_from_slice(&h.encode());
            out.extend_from_slice(&b.payload);
            out.extend_from_slice(&b.trailer);
        }
        out
    }

    /// Number of DXEs (FIRST blocks).
    pub fn dxe_count(&self) -> usize {
        self.blocks
            .iter()
            .filter(|b| b.header.has(flags::FIRST))
            .count()
    }

    /// The target address of the last FINAL block, if any (where the stream's DXE starts).
    pub fn final_block(&self) -> Option<&Block> {
        self.blocks
            .iter()
            .rev()
            .find(|b| b.header.has(flags::FINAL))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn blk(flags: u16, addr: u32, payload: &[u8], count: u32, arg: u32) -> Block {
        Block {
            header: BlockHeader {
                flags,
                addr,
                count,
                arg,
            },
            payload: payload.to_vec(),
            trailer: Vec::new(),
            offset: 0,
        }
    }

    /// A synthetic two-DXE file shaped like the bootloader (INIT stage, then a main stage), then
    /// padding and a second stream, then a tail.
    pub(crate) fn synthetic() -> Ldr {
        let code: Vec<u8> = (0..40u8).collect();
        let mut b = vec![
            blk(flags::FIRST | flags::IGNORE | 4, 0x11a0_0000, &[], 0, 0),
            blk(4, 0x11a0_0000, &code, code.len() as u32, 0),
            blk(flags::INIT | 4, 0x11a0_0000, &[], 0, 0),
            blk(flags::FIRST | flags::IGNORE | 4, 0x11a0_0000, &[], 0, 0),
            blk(flags::FILL | 4, 0x0803_ca38, &[], 0x44, 0x1234_5678),
            blk(2, 0x0800_2000, &[1, 2, 3, 4, 5, 6], 6, 0),
            blk(flags::FINAL | 4, 0x11a0_0000, &[], 0, 0),
            blk(flags::FIRST | flags::IGNORE | 4, 0x11a0_0000, &[], 0, 0),
            blk(flags::FINAL | 4, 0x11a0_0000, &[], 0, 0),
        ];
        b[6].trailer = vec![0xff; 8];
        b[8].trailer = vec![0xff, 0xff, 0x00];
        Ldr { blocks: b }
    }

    #[test]
    fn header_checksum_and_signature() {
        let h = BlockHeader {
            flags: flags::FIRST | flags::IGNORE | 4,
            addr: 0x11a0_0000,
            count: 0,
            arg: 0x1164,
        };
        let e = h.encode();
        assert_eq!(e[3], SIGNATURE);
        assert_eq!(e.iter().fold(0u8, |x, b| x ^ b), 0);
        assert_eq!(BlockHeader::decode(&e, 0).unwrap(), (h, true));
        let mut bad = e;
        bad[5] ^= 1;
        assert!(!BlockHeader::decode(&bad, 0).unwrap().1);
        bad[3] = 0xAC;
        assert!(matches!(
            BlockHeader::decode(&bad, 0),
            Err(LdrError::BadSignature { .. })
        ));
        assert_eq!(h.flag_names(), "FIRST+IGNORE");
        assert_eq!(h.dmacode(), 4);
    }

    #[test]
    fn roundtrip_synthetic() {
        let l = synthetic();
        let bytes = l.to_bytes();
        let p = Ldr::parse(&bytes).unwrap();
        assert_eq!(p.blocks.len(), l.blocks.len());
        assert_eq!(p.to_bytes(), bytes);
        assert!(p.first_arg_mismatches().is_empty());
        assert_eq!(p.dxe_count(), 3);
        // FIRST args point at the INIT block, then at the FINAL blocks.
        let lay = p.layout();
        assert_eq!(p.blocks[0].header.arg as usize, lay[2]);
        assert_eq!(p.blocks[3].header.arg as usize, lay[6] - lay[3]);
        assert_eq!(p.blocks[7].header.arg as usize, lay[8] - lay[7]);
        assert_eq!(p.blocks[6].trailer, vec![0xff; 8]);
        assert_eq!(p.blocks[8].trailer, vec![0xff, 0xff, 0]);
        assert_eq!(
            p.blocks[4].memory_bytes(),
            0x1234_5678u32.to_le_bytes().repeat(0x11)
        );
        assert!(p.blocks[0].memory_bytes().is_empty());
    }

    #[test]
    fn writer_rebuilds_headers_from_fields() {
        // Negative controls: changing one field changes the output, and a stale FIRST argument
        // in the model is recomputed rather than copied.
        let l = synthetic();
        let base = l.to_bytes();
        let mut m = l.clone();
        m.blocks[5].header.addr ^= 0x10;
        assert_ne!(m.to_bytes(), base);
        let mut m = l.clone();
        m.blocks[3].header.arg = 0xdead;
        assert_eq!(m.to_bytes(), base);
        let mut m = l.clone();
        m.blocks[1].payload.push(0);
        m.blocks[1].header.count += 1;
        let out = m.to_bytes();
        let p = Ldr::parse(&out).unwrap();
        assert_eq!(p.blocks[0].header.arg as usize, p.layout()[2]);
    }

    #[test]
    fn parse_errors() {
        let bytes = synthetic().to_bytes();
        let mut b = bytes.clone();
        b[16 + 4] ^= 0xff; // second header's address
        assert_eq!(Ldr::parse(&b), Err(LdrError::BadChecksum { offset: 16 }));
        let mut b = bytes.clone();
        b[16 + 3] = 0;
        assert!(matches!(
            Ldr::parse(&b),
            Err(LdrError::BadSignature { offset: 16, .. })
        ));
        assert_eq!(
            Ldr::parse(&bytes[..16 + 16 + 10]),
            Err(LdrError::Truncated { offset: 16 })
        );
        assert_eq!(Ldr::parse(&[]), Err(LdrError::Empty));
    }

    #[test]
    fn parse_one_stream() {
        let bytes = synthetic().to_bytes();
        let (blocks, end) = Ldr::parse_stream(&bytes, 0).unwrap();
        assert_eq!(blocks.len(), 7);
        assert_eq!(end, synthetic().layout()[6] + HEADER_LEN);
        assert!(matches!(
            Ldr::parse_stream(&bytes[..end - 16], 0),
            Err(LdrError::NoFinal { .. })
        ));
    }
}
