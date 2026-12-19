# SPI0: the link to the slave (`devices::spi0`)

**HRM:** "Serial Peripheral Interface (SPI)" chapter (ch. 29). Addresses Table A-55, `SLVSEL` SSE3/SSEL3 Table 29-30, `STAT` TF write-one-to-clear and RFE/TFF/RFS Table 29-31 (pp. 29-70–29-71; their use, p. 29-11), SID Table 29-2. `SPI0` at
`0x20055000` with the registers of `spi2`; `SLVSEL` bit 3 SSE3 / bit 11 SSEL3 is the slave.
Status source `0x25`.

**Modelled:** the polled boot stream: `SLVSEL` with SSE3 and SSEL3 low selects (`spi0 select`),
SSEL3 high deselects (`spi0 deselect <n>`, the bytes of the selection); each `TFIFO` write sends
one byte to the peer and latches its answer for `RFIFO`; `STAT` reads what was written with TF
set (a transfer always finishes), plus the FIFO fields, which the reference emulator does not
have. The
latched answer is the RX FIFO's one word from the `TFIFO` write until an `RFIFO` read. RFE
(bit 22) is 1 while no answer waits; RFS (14:12) reads 1 while one does. TFF (bit 23) is always
0, because the word leaves at once. These three fields replace what was written; the rest of
`STAT` reads what was written. A register-driven driver polls TFF clear before `TFIFO` and RFE clear
before `RFIFO`. The peer is a `Spi0Peer`: `FirstByteAnswer` (the reference emulator's rule: the
first byte of a selection answered with `spi0_answer`, `ff` otherwise) or `Scripted` (bytes in
order). Every byte sent can be captured. The bridge's status path: TF latches when DMA4
completes (the DMA model notifies), `ILAT` and `ILAT_CLR` read the latch, `IMSK` and
`IMSK_SET`/`CLR` the mask (Tables 29-19 to 29-23), `STAT` and `ILAT_CLR` W1C; latch
& mask raises `0x25`, re-evaluated after those writes and at the source's `SEC0_END`. Always
on (the reference emulator has it only with its `[bridge]` model; the one observable
difference is `ILAT` reading the latch instead of memory).

**Observed:** the slave answers the boot command
`03` with `ff`; the master waits on PA6 before every byte (`bfs_wait_ready`) and sends 1 KB
pieces (`boot_bfs_send_block`); the bridge uses PC11 as a GPIO chip select, DMA4 TX and DMA5 RX,
`IMSK_SET 0x800` after each TX start and `STAT` W1C `0xffffffff` before it.

**Not modelled:** the FIFOs beyond one byte in flight (a second `TFIFO` write before the read
replaces the answer), DMA data through the peripheral (the DMA
model's endpoints carry it; the slave's reply data is the slave core's), the data-request
sources, slave mode.

**Tests:** `spi0::tests` (the boot stream shape, both peers, TF latch and the status source with
its retire re-evaluation, snapshot, the register-driven RFE/TFF sequence); the replay matches
every `RFIFO` read, every `STAT` read except the FIFO fields (its rule `spi_fifo_derived`
derives those from the log, `refboot_replay.rs`), every select/deselect pair and every `sec
raise 25`, and the captured stream equals the run's `spi0_tx.bin` in both main runs.
