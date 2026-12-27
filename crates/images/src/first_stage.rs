//! The emulator's own first stage: the LDR stream at SPI flash offset 0 that the boot ROM loads
//! and starts, which then boots the bootloader slot the selector names. A flash built by
//! [`crate::flash::build`] carries it in place of the unit's own first stage, which is not ours
//! to ship.
//!
//! What it does, the trusted path of the slot choice (`flash` module, "Selection"):
//!
//! 1. reads the selector's index byte at `0xD000` through SPI2's memory-mapped window
//!    (`0x40000000`), still set up by the ROM's boot of this stream;
//! 2. picks slot 0 (`0x10000`) for index 0, slot 1 (`0x88000`) for any other;
//! 3. calls the ROM's boot entry `0x0400000C`, `adi_rom_Boot(0x40000000 + slot, 0, 0, NULL,
//!    0x207)`: a memory-mapped SPI boot on SPI2 in master mode (HRM, Boot ROM chapter; the same
//!    call the `rom` model takes). It does not return.
//!
//! It never checks a slot's record or CRC and writes nothing: the `verified` byte is not read.
//! It runs on the ROM's clocks and stack (20 bytes of it) and touches only L1.
//!
//! The stream is padded with an IGNORE block to `0x86C0` bytes and four of its bytes set so that
//! the CRC-32 over `[0, 0x86C0)` is `0xF3C93780`: the length and CRC by which a bootloader
//! following waffle-boot's device rule (its specification, S-18.003) tells an OP-XY's first
//! stage from an OP-1 Field's, which is `0x8600` bytes with the CRC-32 `0x49267EB8`
//! ([`ldr_for`]). The padding is otherwise zero; nothing of a unit's first stage is
//! in it.

use crate::crc32;
use crate::ldr::{flags, BlockHeader, HEADER_LEN};
use crate::model::Model;

/// Where the code is loaded and started: L1 instruction SRAM.
pub const LOAD_ADDR: u32 = 0x11a0_0000;
/// The stream's length, `[0, LEN)`, the FINAL block's header last.
pub const LEN: usize = 0x86C0;
/// The CRC-32 of the stream.
pub const CRC: u32 = 0xF3C9_3780;
/// The OP-1 Field's length and CRC-32.
pub const LEN_OP1F: usize = 0x8600;
pub const CRC_OP1F: u32 = 0x4926_7EB8;

/// The code, assembled with GNU as for `bfin-elf` from the listing beside each line.
#[rustfmt::skip]
const CODE: [u8; 0x3c] = [
    0x08, 0xe1, 0x00, 0xd0, //      P0.L = 0xD000;
    0x48, 0xe1, 0x00, 0x40, //      P0.H = 0x4000;        selector, SPI2 window
    0x01, 0x99,             //      R1 = B[P0] (Z);       its index byte
    0x00, 0xe1, 0x00, 0x00, //      R0.L = 0x0000;
    0x40, 0xe1, 0x01, 0x40, //      R0.H = 0x4001;        slot 0: 0x40010000
    0x02, 0xe1, 0x00, 0x80, //      R2.L = 0x8000;
    0x42, 0xe1, 0x08, 0x40, //      R2.H = 0x4008;        slot 1: 0x40088000
    0x01, 0x0c,             //      CC = R1 == 0;
    0x02, 0x06,             //      IF !CC R0 = R2;
    0x01, 0x60,             //      R1 = 0;               flags
    0x02, 0x60,             //      R2 = 0;               blocks
    0x66, 0x6f,             //      SP += -20;
    0x03, 0x60,             //      R3 = 0;
    0xf3, 0xb0,             //      [SP + 12] = R3;       hook: NULL
    0x83, 0xe1, 0x07, 0x02, //      R3 = 0x207 (Z);
    0x33, 0xb1,             //      [SP + 16] = R3;       command: memory-mapped SPI2 boot
    0x0a, 0xe1, 0x0c, 0x00, //      P2.L = 0x000C;
    0x4a, 0xe1, 0x00, 0x04, //      P2.H = 0x0400;
    0x62, 0x00,             //      CALL (P2);            adi_rom_Boot, does not return
    0x20, 0x00,             // 1:   IDLE;
    0xff, 0x2f,             //      JUMP.S 1b;
];

fn header(flag_bits: u16, addr: u32, count: u32, arg: u32) -> [u8; HEADER_LEN] {
    BlockHeader {
        flags: flag_bits | 4, // DMA code 4, 32-bit transfers
        addr,
        count,
        arg,
    }
    .encode()
}

/// The OP-XY's first stage's LDR stream, [`LEN`] bytes.
pub fn ldr() -> Vec<u8> {
    ldr_for(Model::OpXy)
}

/// `model`'s first stage: the same code, the length and CRC-32 that name the model. (The TX-6's
/// flash is laid out otherwise: `flash::build_for` refuses it.)
pub fn ldr_for(model: Model) -> Vec<u8> {
    let (len, crc) = match model {
        Model::OpXy | Model::Tx6 => (LEN, CRC),
        Model::Op1Field => (LEN_OP1F, CRC_OP1F),
    };
    let final_at = len - HEADER_LEN;
    let mut out = Vec::with_capacity(len);
    // FIRST: its argument is the offset to the DXE's last block, the FINAL one.
    out.extend(header(
        flags::FIRST | flags::IGNORE,
        LOAD_ADDR,
        0,
        final_at as u32,
    ));
    out.extend(header(0, LOAD_ADDR, CODE.len() as u32, 0));
    out.extend(CODE);
    let pad = final_at - out.len() - HEADER_LEN;
    out.extend(header(flags::IGNORE, LOAD_ADDR, pad as u32, 0));
    out.resize(final_at, 0);
    out.extend(header(flags::FINAL, LOAD_ADDR, 0, 0));
    // The last four padding bytes, just before the FINAL header, take the CRC to `crc`.
    let at = final_at - 4;
    let fix = forge(crc32::crc32(&out[..at]), &out[at + 4..], crc);
    out[at..at + 4].copy_from_slice(&fix.to_le_bytes());
    out
}

/// The four bytes (little-endian) that, put after data whose CRC-32 is `before` and followed by
/// `tail`, make the CRC-32 of the whole `target`. The CRC is linear over its register: feeding
/// four bytes `x` from register `r` gives what four zero bytes give from `r ^ x`, so the register
/// is run backwards from the target through `tail` and four zero bytes.
fn forge(before: u32, tail: &[u8], target: u32) -> u32 {
    let table = crc32::table();
    // The register after a byte: (r >> 8) ^ T[(r ^ b) & 0xff]. T's top bytes are all different,
    // so the register's top byte names the table entry, and with it the register before.
    let back = |r: u32, b: u8| -> u32 {
        let i = table
            .iter()
            .position(|t| t >> 24 == r >> 24)
            .expect("T's top bytes cover 0..=255") as u32;
        ((r ^ table[i as usize]) << 8) | (i ^ u32::from(b))
    };
    let mut r = !target;
    for &b in tail.iter().rev() {
        r = back(r, b);
    }
    for _ in 0..4 {
        r = back(r, 0);
    }
    r ^ !before
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ldr::Ldr;

    #[test]
    fn the_stream_parses_with_the_code_at_its_load_address_and_ends_in_final() {
        let s = ldr();
        assert_eq!(s.len(), LEN);
        let (blocks, end) = Ldr::parse_stream(&s, 0).unwrap();
        assert_eq!(end, LEN);
        let first = &blocks[0];
        assert!(first.header.has(flags::FIRST));
        assert_eq!(first.header.arg as usize, LEN - HEADER_LEN);
        assert_eq!(blocks[1].header.addr, LOAD_ADDR);
        assert_eq!(blocks[1].payload, CODE);
        assert!(blocks[2].header.has(flags::IGNORE));
        let last = blocks.last().unwrap();
        assert!(last.header.has(flags::FINAL));
        assert_eq!(
            last.header.addr, LOAD_ADDR,
            "the ROM starts the FINAL block's address"
        );
    }

    #[test]
    fn the_stream_has_the_op_xy_first_stage_length_and_crc() {
        let s = ldr();
        // S-18.003: n = the first header's argument + 16, then the CRC over [0, n).
        let n = u32::from_le_bytes(s[12..16].try_into().unwrap()) as usize + 16;
        assert_eq!(n, LEN);
        assert_eq!(crc32::crc32(&s[..n]), CRC);
        let s = ldr_for(Model::Op1Field);
        let n = u32::from_le_bytes(s[12..16].try_into().unwrap()) as usize + 16;
        assert_eq!((n, s.len()), (LEN_OP1F, LEN_OP1F));
        assert_eq!(crc32::crc32(&s), CRC_OP1F);
        assert_eq!(Ldr::parse_stream(&s, 0).unwrap().1, LEN_OP1F);
    }

    #[test]
    fn forge_hits_any_target() {
        let head = b"some bytes before";
        let tail = b"and a tail after";
        for target in [0, 1, 0xdead_beef, u32::MAX] {
            let x = forge(crc32::crc32(head), tail, target);
            let mut all = head.to_vec();
            all.extend(x.to_le_bytes());
            all.extend(tail);
            assert_eq!(crc32::crc32(&all), target);
        }
    }
}
