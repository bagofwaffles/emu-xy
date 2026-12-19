# SPI2 and the flash window (`devices::spi2`)

**HRM:** "Serial Peripheral Interface (SPI)" chapter (ch. 29). Addresses Table A-57 (`IMSK` `0x30`), `CTL` Table 29-17, `MMRDH` Table 29-24, `RXCTL`/`TXCTL` bits 0/2/3 Tables 29-29/29-35, `SLVSEL` Table 29-30, `STAT` RF/TF/RFE/TFF Table 29-31 (pp. 29-70–29-71; RFE/TFF's use, p. 29-11); RDR/TDR/RFS/TFS positions as observed. `SPI2` at
`0x20057000`: `CTL` `0x04` (EN bit 0), `RXCTL` `0x08` (REN 0, RTI 2, RWCEN 3, RDR 4–6), `TXCTL`
`0x0c` (TEN 0, TTI 2, TWCEN 3, TDR 4–6), `CLK` `0x10`, `DLY` `0x14`, `SLVSEL` `0x18` (SSE1 bit 1,
SSEL1 bit 9), `RWC` `0x1c`, `RWCR` `0x20`, `TWC` `0x24`, `TWCR` `0x28`, `IMSK` `0x30`, `IMSK_CLR`
`0x34`, `IMSK_SET` `0x38`, `STAT` `0x40` (RF 10, TF 11, RFS 12–14, TFS 16–18), `ILAT` `0x44`,
`RFIFO` `0x50`, `TFIFO` `0x58`. Sources `0x2e` (TX data) and `0x2f` (RX data). The memory-mapped
window at `0x40000000` (the ROM's boot command `0x207`; [rom.md](../rom.md)).

**Modelled:** 8-deep TX and RX FIFOs (a write to a full TX FIFO is lost; an empty RX FIFO reads
the last word again). A word is clocked through the flash (SSEL1 low with SSE1) once `CTL.EN`
and `TXCTL.TEN` are set and the TX FIFO holds one, up to `TWC` words with `TWCEN`; with
`RXCTL.RTI` dummies are clocked while the RX FIFO has room and `RWC` (with `RWCEN`) is not
reached. Received words enter the RX FIFO with REN. `TF` latches when `TWC` words went out
(`TWCEN`), `RF` when `RWC` came in (`RWCEN`); in the polled path (neither) `TF` after each word.
`STAT` = `TF | RF | RFS | TFS | RFE` (RFS in halves, TFS always empty, RFE while the RX FIFO is
empty, TFF never); W1C of TF/RF. The TX data
request is a level while TEN, a TDR level and FIFO room; the RX request while REN, an RDR level
and a word waiting; both re-evaluated after every SPI2 access and at the source's `SEC0_END`.
`CTL`/`RXCTL`/`TXCTL` are stored before the pump runs. The window claims the flash's 24-bit space and reads bytes straight from the flash
(overlay included); writes fault.

**Observed:**
- `// observed:` the bootloader's polled `spi2_xfer`: `TWC` = `RWC` = 1, one `TFIFO` write,
  `STAT` polled for TF, `STAT` W1C of TF only (RF stays latched: `STAT` reads `0x41c00` every
  time), one `RFIFO` pop.
- `// observed:` ADI's interrupt-mode driver (`metadata_read`): `TXCTL` `0x139`/`0x138`,
  `RXCTL` `0x3d`/`0x38`, `IMSK_SET` of TF/RF, the TX handler clears TEN when done; TF/RF
  must not raise the status source by themselves or the handlers storm.
- `// observed:` the flash is on SSEL1, pins PB10/11/12/15.
- `IMSK_SET` and `IMSK_CLR` read `IMSK` (their fields are R/W1S and R/W1C bits of `IMSK`,
  Tables 29-22 and 29-23, pp. 29-50 to 29-56; a unit reads them as `IMSK` reads,
  [measured.md](measured.md)). `ILAT` and `ILAT_CLR` are storage here.

**Not modelled:** the status source (errors, DMA mode), TX FIFO occupancy (drained at once: TFS
reads 4 and TFF 0 even where TEN is off and the FIFO holds words, as in ADI's interrupt-mode
receive; the reference emulator's TFS is the same, so its logs cannot confirm a change),
`TTI`, word sizes above 8 bits, slave mode (the slave core's side), the window's timing and
the SPI clock.

**Tests:** `spi2::tests` (the polled path reading the selector, `STAT` fields, the window, the
interrupt-mode levels and their retire re-evaluation, snapshot, the register-driven RFE
sequence); the replay matches every `STAT` read (a few differ only by RFE where the log's RFS is 0, rule
`spi_fifo_derived`), every `RFIFO` read and every `sec raise 2e`/`2f`.
