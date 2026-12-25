# CRC0/CRC1 (`devices::crc`)

**HRM:** chapter 14 "Cyclic Redundancy Check (CRC)", **reviewed against the HRM** (Rev 1.0). `CRC<n>` at `0x200b0000 + 0x1000 n` (Appendix A Tables A-5/A-6, pp. 2135-2136):
`CTL` `0x00`, `DCNT` `0x04`, `DCNTRLD` `0x08`, `COMP` `0x14`, `FILLVAL` `0x18`, `DFIFO` `0x1c`,
`INEN` `0x20` (+set/clr), `POLY` `0x2c`, `STAT` `0x40`, `DCNTCAP` `0x44`, `RESULT_FIN` `0x4c`,
`RESULT_CUR` `0x50`; all reset to 0. The registers are claimed by `mdma` (the engines sit in the
memory-DMA streams); this module is the engine.

**Modelled:** `CTL` (Table 14-6, pp. 521-523): BLKEN 0; OPMODE 7:4 = 1 CRC compute/compare
memory transfer (the display's copy), 2 data fill, 3 compute/compare memory scan, 4 data verify
memory scan; AUTOCLRZ 8, AUTOCLRF 9; OBRSTALL 12, IRRSTALL 13 (stored, no stall); BITMIRR 16,
BYTMIRR 17, W16SWP 18, FDSEL 19; RSLTMIRR 20, POLYMIRR 21, CMPMIRR 22. Input mirroring as Table
14-3 (pp. 502-503, all eight combinations checked). A 32-bit word engine (the model's): each
mirrored input word is XORed into the result and shifted MSB first through `POLY`; `DCNT` counts
words; at zero DCNTEXP is set, `RESULT_FIN` latched, both compute/compare modes compare it with
`COMP` (CMPERR), with IRRSTALL AUTOCLRZ/AUTOCLRF reset the result for the next operation (each
only with the other clear), `DCNT` reloads from `DCNTRLD` (0 ends the block: a fill stops
producing, and a copy takes no more of a source's words, below). The seed is
`RESULT_CUR` as written (programming model step 3, p. 508). Verify compares each word with
`COMP`; a mismatch sets CMPERR and captures `DCNT` in `DCNTCAP` unless CMPERR is already set
(the value before the word's decrement is assumed). Fill produces `DCNT` words of `FILLVAL`.
`STAT` (Table 14-18, pp. 535-536): CMPERR 1 and DCNTEXP 4 W1C; LUTDONE 19 read-only, set at once
by a `POLY` write (the HRM: 16 cycles later). `INEN` (Table 14-12) CMPERR 1, DCNTEXP 4;
`INEN_SET`/`INEN_CLR` R0/WS, R0/WC (Tables 14-13/14-14). `DFIFO` takes core words in and gives
output (or fill) words out. Register mirroring (RSLTMIRR/POLYMIRR/CMPMIRR) is applied at use;
the HRM's §Data Mirroring wording ("before the write") would instead read the mirrored value
back. No image sets these bits.

**From the HRM** (each with a test in `crc::tests`): `INEN_SET`/`INEN_CLR` read 0; verify mode
compares with `COMP` and captures `DCNTCAP`; transfer mode (OPMODE 1) compares at expiry, so the
display's frame copy (`DCNT 0xd200`, `COMP 0`) ends with CMPERR set; the firmware clears it with
`STAT = 0x12` before each set-up and never reads bit 1 or enables the CRC interrupts; auto-clear
happens at `DCNT` expiry under IRRSTALL.

**Observed:** the frame copy `CTL = 0x10, |= 0xe0000, |= 1` and its `POLY` write then poll on
`STAT` bit 19; the fill `CTL = 0x20, |= 1`, `FILLVAL ~0`, `DCNT = pixels / 2` (the bootloader's
run writes `DCNT 0xd020`); `STAT = 0x12` before each set-up; a reset routine clears every
register and sets `POLY = ~0`; the copy swaps each RGB565 pixel's bytes. The CRC-32s are
software (the bootloader's and spiboot's slot checks use zlib's `crc32`). The images touch the
CRC engines only on the display path (CRC1 copy and fill, CRC0 fill), so no image computes a
CRC in the hardware; the compute-mode
test uses the bootloader's software polynomial.

**Blocks.** A source's whole words up to the one that runs `DCNT` out go through a copy or compute as a
block (`CrcEngine::block`): the mirroring decided once, the result brought on four words at a time
with tables of the polynomial. The word that ends the count goes alone, through the one place that sets
DCNTEXP, latches, compares, clears and reloads. Verify, a stream cut inside a word and a core's
`DFIFO` words go word by word. Fill words are counted the same way (`fill_words`).

**The stall at the end of a copy.** Observed on a real unit, one case: an image found `CRC1_CTL` at `0x000E0011`, and DMA21 delivered nothing to the panel's
bank or to L2 until `CTL` was written 0, then at once. Run in the emulator, that case reaches this
`CTL` with `DCNT` = `DCNTRLD` = 0 and DCNTEXP set: a copy of its count, never turned off. So the
model holds there: an enabled copy with its count out takes no more of a source's words (§Data
Transfer Modes, pp. 503-505: `DCNT` holds the words remaining), the source stays in RUN, the
destination gets nothing, and a `CTL` or `DCNT` write that ends the state lets the block go on,
raw when the engine is off. Stopping the source drops what is held. Assumed, since one case does
not fix them: that the count stalls it and not the uncleared DCNTEXP or CMPERR, that a `DCNT` write
ends it, that CRC0 behaves as CRC1, that the source stays in RUN. A core's `DFIFO` writes still
pass uncounted, and the scan modes are unchanged. The factory OS's frames set `DCNT` to the
frame's words, enable the engine and turn it off in the frame's ISR, so they never see this.

**Not modelled:** the CRC interrupts (SEC IDs 63-66, Table 14-2; no SID is installed by either
image), the stalls (OBRSTALL/IRRSTALL), IBR/OBR/IRR/FSTAT (read 0), the LUT-generation delay and
its gating of data requests, sub-word data.

**Tests:** `crc::tests` (compute mode with polynomial 0x04C11DB7, bit/byte/result mirroring and
a ones seed equals `images::crc32` for 4–1024 bytes and through the byte path, COMP/CMPERR; the
display's copy and fill set-ups, LUTDONE, FDSEL off, register read-back, snapshot; INEN set/clear, verify against COMP with DCNTCAP, transfer-mode
compare and auto-clear at expiry; `blocks_equal_words`: the block paths against the word at a time with
the bitwise update, in every mode and mirroring, the count running out anywhere).

## Revision ID

Each CRC's word at `+0x060`, which the HRM's register list leaves out, reads `0x11` on a unit (a
revision ID, `CRC_REVID` in a public BF60x header). The OS board serves it as a read-only constant
before the CRC model sees the access ([measured.md](measured.md), "Words a manual or a public source
explains").
