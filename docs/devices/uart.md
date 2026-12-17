# UART0/1 and the serial peer (`devices::uart`)

**HRM:** chapter 25, "UART Port Controller (UART)", checked. `UART<n>` at
`0x2005f000 + 0x400 n` (Tables A-75/A-76): `CTL` `0x04`, `STAT` `0x08` (THRE bit 5, TEMT bit 7,
reset `0xa0`; flags W1C or read-only, Table 25-17), `SCR` `0x0c`, `CLK` `0x10`, `IMSK` `0x14`
(+set `0x18`/clr `0x1c`, one mask read by all three, p. 1065), `RBR` `0x20`, `THR` `0x24`,
`TXCNT` `0x34`, `RXCNT` `0x38`. SIDs (Table 8-2): status `0x30`/`0x33`, TX/RX DMA
`0x31`/`0x32` and `0x34`/`0x35`. UART0 is the PSoC link, UART1 the Nordic's; TX DMA 10/12, RX DMA 11/13.

**Modelled:** the registers other than `STAT`, `RBR`, `THR` and the `IMSK` aliases read back
what was written. The register (core) data path (HRM p. 1045, "In core mode, the processor
core moves data to and from the UART"): a `THR` write (Table 25-19, p. 1083) sends its byte at
once to the TX channel's peer (`dma::Pio::Tx` to the DMA model, which owns it), and the peer's
replies are scheduled as a DMA send's are. `STAT` (Figure 25-20, Table 25-17, pp. 1077–1081)
reads THRE (bit 5) and TEMT (bit 7) always set (the byte leaves at once; also the reset value
`0xa0`), TFI (bit 8, sticky TEMT, W1C) set by each `THR` write, DR (bit 0) while bytes are
queued for `RBR`, and the W1C flags from the backing store. A reply that lands while the RX ring
is not running is queued for the core (`dma::Pio::Rx`, line `uart<n> rx <k> bytes to rbr`);
each `RBR` read (Table 25-13, p. 1073) takes the next byte, and with the queue empty returns the
last byte read with DR clear. While a ring runs, the ring keeps the bytes. The factory
bootloader and OS never read `STAT`/`RBR` or write `THR` (in both reference runs), so
their path is unchanged; `defaults`' `read_or` of `0xa0` on `STAT` gives the same bits. The peer (`UartPeer`, a `DmaEndpoint` the DMA model owns for the TX channel) splits
the TX bytes into teserial frames at the `00` delimiters, COBS-decodes them, and answers a frame
whose id has a rule after `delay` cycles (default 20,000): route with the nibbles swapped, seq 0,
the rule's id and data, CRC-8 over the header and payload with the image's own table read from
RAM (`0x11900280`, configurable) when first needed, COBS-encoded with the delimiter. Logged
`uart<n> peer frame <route> <id> +<len>` when queued; the DMA model writes it into the RX ring
later (`uart<n> rx <k> bytes`). An injection sends an unsolicited frame the same way.

**Capture** (`devices::link`, `link.log`): the DMA model, which owns both paths' peers, records
every byte crossing UART0/1 with its guest time when the board gives it a capture
(`Dma::set_link`; the OS board's master with an output, [cli.md](../cli.md) "Outputs").

**Observed:** the greeting `05` → `06 {40}` (GREETING_ACCEPT),
the key status `41` → 8 bytes with data[3] the hold bit; key bitmaps `42` (9 bytes) injected at
`bootloader_poll` entries; a `serial_request` from reply slot `8 + n` (route `0x(8+n)4`) is
answered on `0x4(8+n)`. The CRC table is the firmware's (not embedded here; the replay loads it
from the run's L1 data dump).

**Not modelled:** the 9-stage receive buffer and its overrun (`OE`, pp. 1046 and 1081: a
reply lands at once, so the `RBR` queue is unbounded; a polled reader keeps up at 1 Mbaud on the
hardware), bytes queued for `RBR` moving into a ring started later, `CTL.EN` gating, `TAIP`,
UART interrupts, bit timing, the Nordic's protocol and the other PSoC requests in this peer
(the full peers are [psoc.md](psoc.md) and [nordic.md](nordic.md)), hardware flow control.

**Tests:** `uart::tests` (COBS round trips, a rule reply with the guest's CRC table into the
ring, frame reassembly across transfers, an ignored id, an injection; the register path: STAT polled for THRE/TEMT, THR to the peer, the
reply through DR and RBR, a running ring keeping the reply, the queue across a snapshot); the replay matches every
peer frame and `rx` line, and `uart0_tx.bin` is identical.
