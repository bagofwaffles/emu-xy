# DMA18–21, the memory-DMA streams (`devices::mdma`)

**Addresses:** `0x200a0000 + 0x1000 (n − 18)` (`DMA18_DSCPTR_NXT` `0x200a0000` … `DMA21_CFG` `0x200a3008`; the bootloader writes
`200a3004`–`200a3014`). These channels are not at `0x2007c000 + 0x1000 n` like 0–17, so `dma`
claims channels 0–17 only (`dma::CLAIMED_CHANNELS`) and this module is the only claimant of
`0x200a0000`–`0x200a3fff`. The subset's replay does not install `mdma`: the bootloader's display
fill there stays backing store.

**HRM:** reviewed against ch. 19 "Direct Memory Access (DMA)". Addresses: Appendix A
Tables A-18, A-19, A-21, A-22 (pp. 2144–2147), matching the observed block. Pairing DMA18/19 =
MDMA1 around CRC0, DMA20/21 = MDMA2 around CRC1 (p. 77; trigger list p. 314). Offsets
`ADDRSTART 0x04`, `CFG 0x08`, `XCNT 0x0c`, `XMOD 0x10`, `YCNT 0x14`, `YMOD 0x18`, `STAT 0x30`.
`CFG` Table 19-26 (EN 0, WNR 1, SYNC 2, PSIZE 6:4, MSIZE 10:8, INT 21:20, TWOD 26); `YMOD`
p. 824 (last element of a row to the next row's first, as modelled); `STAT` Table 19-30
(pp. 816–818). SEC sources 56–59 (Table 8-2, p. 267). CRC0/1's registers are claimed here too.

**From the HRM:** (1) `STAT.RUN` while running is 2, "Data Transfer" (`0x200`), not
`0x100` (1 is "Descriptor Fetch"). (2) IRQDONE is set at completion only when `CFG.INT` asked
for an interrupt (Table 19-30: "has issued an interrupt"); a channel with `INT` 0 ends with `STAT`
0x6000. (3) DMA18/19/20 raise SIDs 56/57/58 by default. (4) `STAT.MBWID` 1 and
`PBWID` 2 (read-only, 32-bit buses: Table 19-5, pp. 754–755; Figure 19-15's reset `0x6000`)
always read set, so an idle channel's `STAT` is `0x6000`, not 0; the tests' whole-`STAT` checks
expect it. The firmware is unaffected: it
polls `STAT & 0x700 == 0` (RUN, any value) and its no-interrupt fills poll RUN only; the
bootloader's DMA19 clear (`INT` 2) logs `sec raise 39 (masked)` when its source is not
enabled. Tests: `irqdone_only_when_an_interrupt_is_issued` for (1)–(3),
`stat_reads_the_bus_widths` for (4). These channels read so under both of DMA0-17's `STAT` rule
sets (`[strict] dma_stat_hardware`, [dma.md](dma.md)): no reference log constrains them (the
replay does not install `mdma`), so they keep the HRM's fields whatever the key.

**Modelled:** register mode. 2-D: `XCNT` elements of `MSIZE` bytes per row, `XMOD` after each
element, `YMOD` instead after a row's last, `YCNT` rows (1 when TWOD is clear or `YCNT` is 0).
Streams 18 → CRC0 → 19 and 20 → CRC1 → 21. A source reads its whole block when started and
pushes it through its CRC engine (straight on when disabled), completing `done_cycles` (4000
core cycles) later. A destination takes bytes as they come — the source's (after the copy) or
fill words on demand — may start first, writes RAM or SMC0 bank 0 (the panel), and completes
`done_cycles` after its last byte: RUN cleared, and if `CFG.INT` asked, IRQDONE set and the SEC
source raised (SIDs 56–59 by default). `STAT` bits 0–2 W1C, RUN 2 (`0x200`); `CFG` without EN
stops and drops pending bytes. Lines `dma<n> r…`/`w…`/`done` as the subset's. A write keeps what DMA0-17's
keep ([dma.md](dma.md), "What a write keeps": `CFG` its fields, `DSCPTR_PRV`, `XCNT_CUR` and
`YCNT_CUR` nothing); the MDMA channels were not in the unit's mask pass.

**Pacing.** With `set_pacing(Some(DmaPacing))` (the OS board's exact-timing build only, as
`dma.md`) a channel completes after its bytes at its stream's rate, or `done_cycles` if that
is longer: 1.6 core cycles a byte memory to memory, 28.0 into SMC0 bank 0 (the panel: the unit
moves a 215,040-byte frame in 15.05 ms). `XCNT_CUR` and `YCNT_CUR` then count down at that rate
while the channel runs; the bytes still move at the start. The paces are in the snapshot (tag
`MDM2`; unpaced, `MDM1` as before).

**Observed:** the frame start at `0x8c0c9d3c` (DMA21 `0x70000000`, `XCNT 0x34800`, `CFG
0x00100027`, before CRC1 and DMA20; DMA20 `XCNT 0x1c`, `XMOD 0x10`, `YCNT 0x1e0`, `YMOD 0x50`,
`CFG 0x04000425`: 27 × 16 + 0x50 = 512, the framebuffer row); the ISR at `0x8c0c9520` on SID
0x3b spins while `STAT` bit 1, then `CFG &= 0xffcffffe`, `CRC1_CTL = 0`, `STAT = 1`,
`SEC0_SSTAT59 = 0x200`, PA15 high; the fill at `0x8c0c9100` (DMA21 `CFG 0x27`, no interrupt,
polled with 1 ms delays); `display_fill` (CRC0 fill → DMA19 in the same 2-D pattern with a Y-count interrupt asked,
`FILLVAL` the colour in both halves, polled; the bootloader's copy).

**Not modelled:** descriptor modes on these channels, IRQERR, `ERRC` and the error SID, row
interrupts (`INT` 1 with TWOD), RUN 1/3/4, `STAT`'s FIFO-fill field (reads 0),
bandwidth (a frame completes 10 µs after its last byte, not at the bus's rate),
`ADDR_CUR` while a unit runs and after a 2-D one.

**`ADDR_CUR` after a 1-D work unit** (HRM Table 19-21) reads one element past the last, start +
`XCNT` × `XMOD`, from when the unit's bytes have moved (a source's at its start, a destination's
when its walk ends), and later writes of 0 to `CFG`, `ADDRSTART` and `XCNT` leave it: a unit's
read passes show DMA18 so on both chips after waffle-boot's CRC of the image.

**Tests:** `mdma::tests` (the frame through CRC1 to the panel with the firmware's polls, the GRAM checked
against the framebuffer; the white fill and the CRC0 framebuffer clear with theirs;
snapshot with a stream in flight; stop; RUN 2 and IRQDONE/SID only with `CFG.INT`).

**A copy with its count out.** `CRC<n>` enabled in the memory-transfer mode with `DCNT` run out and
`DCNTRLD` 0 holds its source's block: the source stays in RUN, the destination gets nothing, and the
block goes on when a `CTL` or `DCNT` write ends that state ([crc.md](crc.md), observed on a real unit). Stopping the source drops what is held.
