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
`0xa0`), TFI (bit 8, sticky TEMT, W1C) set by each `THR` write, DR (bit 0) while the receive
buffer holds a character, RFCS (bit 17) while it holds four or more (seven with `CTL.RFIT`,
bit 29; Table 25-9's field enumeration, p. 1060), and the W1C flags from the backing store.
CTS (bit 16) reads set while `CTL.EN` is set with `FCPOL` clear, and SCTS (bit 12, W1C) latches
when a `CTL` write makes it so: `// observed:` a unit's master reads both on its two enabled
UARTs (`ACTS` clear), its slave, whose UARTs stay disabled, neither. Taken as the `CTS` input low
through the active-low polarity; the HRM ties the bit to `ACTS` (Table 25-9) and resets it to 0.

*Receive buffer and overrun* (pp. 1046, 1054, 1081). A reply that lands while the RX ring is not
running (`dma::Pio::Rx`, line `uart<n> rx <k> bytes to rbr`) goes onto the line; its characters
complete one character time apart: start bit, `5 + WLS` data bits, PEN's parity bit and one stop
bit, each `divisor × 16^(1-EDBO)` SCLK0 (100 MHz) cycles, or 10 µs (1 Mbaud 8N1) while
`CLK`'s divisor is 0. On an idle line the first completes at once, when the whole reply used to
land; a later reply waits for the line. A completed character enters the 9-stage buffer (`RBR`
plus the 8-deep FIFO; `RSR` is not a stage). With nine held, the new character (the one in
`RSR`) is lost, the nine are kept, and OE (bit 1, sticky) latches until software writes 1 to
it; nothing is logged. Each `RBR` read (Table 25-13, p. 1073) takes the next character, and with
the buffer empty returns the last byte read with DR clear. A reader that keeps up gets the same
bytes as before, paced at the line rate. While a ring runs, the ring keeps the bytes (DMA
receive is not bounded by the buffer).

*Status interrupt* (p. 1054), once the board gives the UART its SEC (`Uart::set_sec`;
`bootloader::install_with` does, so every board built on it has it: the scenario and program
boards, the OS board's master and slave, the standalone slave): source `0x30` / `0x33` is raised
(as a level source, once per rising request) while a
line error (OE; PE, FE and BI are never set) is set under `IMSK.ELSI` (bit 2), or RFCS under
`IMSK.ERFCI` (bit 6). The request falls when OE is cleared or the buffer drains below the
threshold. A guest that leaves `ELSI` and `ERFCI` clear sees no change. Observed: the factory
bootloader and OS do set `ELSI`: they write `IMSK_SET` `0x35` (ERBFI, ELSI, EDSSI, ETFI), the
bootloader to the master's UART0 (about 127 ms), the OS to the master's UART0 and UART1 (about
508 and 529 ms) and the slave's UART0 (about 1.56 s), but in
the first 3 s of a factory boot they never enable source `0x30` or `0x33` in the SEC (no
`SCTL` write), and no overrun happens there, the RX rings taking the replies. An overrun under
`ELSI` with the source disabled logs `sec raise 30 (masked)` and delivers nothing.

*Readings of the HRM:* p. 1081 says the buffer is protected "until the UART_STAT.OE bit is
cleared by software"; the model reads this as protection from being overwritten, so characters
are accepted again once there is room, OE staying set. The same table entry's "stop bit of the
sixth data word" is taken as a slip for the ninth of p. 1046. The RFIT prose (p. 1054, Table
25-9's description) also speaks of thresholds of two and four; the field enumeration's four and
seven are used. The factory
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

**Not modelled:** characters on the line or in the buffer moving into a ring started later,
`CTL.EN` gating, `TAIP`, the RX/TX interrupts and the other status interrupts (`ETFI`, `EDSSI`,
`EAWI`, the `ERXS`/`ETXS` redirection), transmit bit timing on the register path, the Nordic's protocol and the other PSoC requests in this peer
(the full peers are [psoc.md](psoc.md) and [nordic.md](nordic.md)), hardware flow control.

**Tests:** `uart::tests` (COBS round trips, a rule reply with the guest's CRC table into the
ring, frame reassembly across transfers, an ignored id, an injection; the register path: STAT polled for THRE/TEMT, THR to the peer, the
reply through DR and RBR, a running ring keeping the reply, the queue across a snapshot;
the receive buffer: nine held and read in order with RFCS at both thresholds, a reader keeping
up with a 40-byte reply, a tenth lost with OE sticky and W1C, the status interrupt only under
ELSI/ERFCI, the line rate from `CLK`/`CTL`, characters on the line across a snapshot); `bootloader::tests` (the installed UART raising
`0x30` on an overrun only once `ELSI` is set); the replay matches every
peer frame and `rx` line, and `uart0_tx.bin` is identical.

## Revision ID

Each UART's word at `+0x000`, which the HRM's register list leaves out, reads `0x40` on a unit (a
revision ID, `UART_REVID` in a public BF60x header). The OS board serves it as a read-only constant
before the UART model sees the access ([measured.md](measured.md), "Words a manual or a public
source explains").
