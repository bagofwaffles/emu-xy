//! The boot kernel's view of an LDR block header.
//!
//! This is deliberately the kernel's own small reader, not the image tooling's LDR parser
//! (`crates/images`): the kernel sees one 16-byte header at a time, from whatever source
//! it is booting from, and acts on it.
//!
//! Layout (16 bytes, little-endian words), HRM unverified (boot chapter not on disk); the same
//! layout is documented and exercised by the maintainers' `ldr_unpack.py` on every
//! image the OP-XY ships (spiboot, both bootloader slots, the OS):
//!
//! | Word | Field |
//! | --- | --- |
//! | 0 | block code: `[31:24]` signature `0xAD`, `[23:16]` header checksum, `[15:0]` flags |
//! | 1 | target address |
//! | 2 | byte count |
//! | 3 | argument (the fill word of a FILL block; the offset to the next application of a FIRST block) |
//!
//! The checksum byte makes the XOR of all 16 header bytes zero. Flags: `[3:0]` DMA code, bit 4
//! SAVE, 5 AUX, 8 FILL, 9 QUICKBOOT, 10 CALLBACK, 11 INIT, 12 IGNORE, 13 INDIRECT, 14 FIRST,
//! 15 FINAL.

use std::fmt;

/// The header's signature byte.
pub const SIGNATURE: u8 = 0xad;

/// Flag bits of the block code.
pub mod flags {
    /// The block has no payload in the stream; the kernel fills `count` bytes with the
    /// argument word.
    pub const FILL: u16 = 1 << 8;
    /// Quick boot: skipped on a warm boot. Not used by any OP-XY image; refused.
    pub const QUICKBOOT: u16 = 1 << 9;
    /// The payload goes through the boot hook's callback. Not used; refused.
    pub const CALLBACK: u16 = 1 << 10;
    /// After the block is loaded the kernel calls its target address (initcode).
    pub const INIT: u16 = 1 << 11;
    /// The payload is skipped, not loaded.
    pub const IGNORE: u16 = 1 << 12;
    /// Indirect boot through a buffer. Not used; refused.
    pub const INDIRECT: u16 = 1 << 13;
    /// First block of an application.
    pub const FIRST: u16 = 1 << 14;
    /// Last block: the kernel ends the boot after it.
    pub const FINAL: u16 = 1 << 15;
    /// SAVE. Not used; refused.
    pub const SAVE: u16 = 1 << 4;
    /// AUX. Not used; refused.
    pub const AUX: u16 = 1 << 5;
    /// The flags the model refuses (none of the OP-XY's streams carries them; the
    /// model's surface is kept to what the firmware uses).
    pub const UNSUPPORTED: u16 = QUICKBOOT | CALLBACK | INDIRECT | SAVE | AUX;
}

/// One block header.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct BlockHeader {
    /// The block code word (signature, checksum, flags).
    pub code: u32,
    /// Target address.
    pub addr: u32,
    /// Byte count.
    pub count: u32,
    /// Argument word.
    pub arg: u32,
}

/// Why a header was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LdrError {
    /// The signature byte is not `0xAD`.
    Signature { code: u32 },
    /// The XOR of the 16 header bytes is not zero.
    Checksum { code: u32 },
    /// A flag the model does not implement.
    Unsupported { code: u32 },
}

impl fmt::Display for LdrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LdrError::Signature { code } => write!(f, "bad block header {code:08x} (signature)"),
            LdrError::Checksum { code } => write!(f, "bad block header {code:08x} (checksum)"),
            LdrError::Unsupported { code } => {
                write!(
                    f,
                    "block header {code:08x} has a flag the model does not implement"
                )
            }
        }
    }
}

impl std::error::Error for LdrError {}

impl BlockHeader {
    /// Decode and check 16 header bytes.
    pub fn parse(b: &[u8; 16]) -> Result<BlockHeader, LdrError> {
        let w = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        let h = BlockHeader {
            code: w(0),
            addr: w(4),
            count: w(8),
            arg: w(12),
        };
        if (h.code >> 24) as u8 != SIGNATURE {
            return Err(LdrError::Signature { code: h.code });
        }
        if b.iter().fold(0u8, |x, y| x ^ y) != 0 {
            return Err(LdrError::Checksum { code: h.code });
        }
        if h.flags() & flags::UNSUPPORTED != 0 {
            return Err(LdrError::Unsupported { code: h.code });
        }
        Ok(h)
    }

    /// Encode, computing the checksum byte (for tests and tools building streams).
    pub fn encode(flags: u16, addr: u32, count: u32, arg: u32) -> [u8; 16] {
        let mut b = [0u8; 16];
        let code = (u32::from(SIGNATURE) << 24) | u32::from(flags);
        b[0..4].copy_from_slice(&code.to_le_bytes());
        b[4..8].copy_from_slice(&addr.to_le_bytes());
        b[8..12].copy_from_slice(&count.to_le_bytes());
        b[12..16].copy_from_slice(&arg.to_le_bytes());
        b[2] = b.iter().fold(0u8, |x, y| x ^ y);
        b
    }

    /// The flag half of the block code.
    pub const fn flags(&self) -> u16 {
        self.code as u16
    }

    /// Whether a flag is set.
    pub const fn has(&self, flag: u16) -> bool {
        self.flags() & flag != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_parse_round_trip_and_checks() {
        let b = BlockHeader::encode(flags::FIRST | flags::IGNORE | 4, 0x11a0_0000, 0, 0x86b0);
        let h = BlockHeader::parse(&b).unwrap();
        assert_eq!(h.addr, 0x11a0_0000);
        assert_eq!(h.arg, 0x86b0);
        assert!(h.has(flags::FIRST) && h.has(flags::IGNORE) && !h.has(flags::FINAL));
        assert_eq!(h.code >> 24, 0xad);
        let mut bad = b;
        bad[5] ^= 1;
        assert!(matches!(
            BlockHeader::parse(&bad),
            Err(LdrError::Checksum { .. })
        ));
        let mut bad = b;
        bad[3] = 0xac;
        assert!(matches!(
            BlockHeader::parse(&bad),
            Err(LdrError::Signature { .. })
        ));
        let q = BlockHeader::encode(flags::QUICKBOOT, 0, 0, 0);
        assert!(matches!(
            BlockHeader::parse(&q),
            Err(LdrError::Unsupported { .. })
        ));
    }
}
