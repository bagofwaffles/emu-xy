# DMA channels 0–21 (`devices::dma`)

**HRM:** chapter 19, "Direct Memory Access (DMA)", checked. Channel `n` (0–17) at
`0x2007c000 + 0x1000 n` (Tables A-8..A-29); `DSCPTR_NXT` `0x00`, `ADDRSTART` `0x04`, `CFG`
`0x08`, `XCNT` `0x0c`, `XMOD` `0x10`, `YCNT` `0x14`, `YMOD` `0x18`, `DSCPTR_CUR` `0x24`,
`DSCPTR_PRV` `0x28`, `ADDR_CUR` `0x2c`, `STAT` `0x30`, `XCNT_CUR` `0x34`, `YCNT_CUR` `0x38`. `CFG`
(Table 19-26): EN bit 0, WNR bit 1, MSIZE bits 8–10, FLOW bits 12–14 (0 stop, 1 autobuffer, 4
list, 5 array, 6/7 on-demand), NDSIZE bits 16–18, INT bits 20–21, TWOD bit 26. `STAT` (Table
19-30): IRQDONE bit 0 (W1C bits 0–2), RUN bits 8–10, PBWID 12–13, MBWID 14–15; IRQDONE is set
only when the completion issues an interrupt (`CFG.INT`). SIDs as Table 8-2.

**`STAT`, two rule sets** (`Dma::set_stat_hardware`, the board's `[strict] dma_stat_hardware`,
[board.md](../board.md)):

| | Reference-compatible (`dma_stat_hardware = false`, the replay's) | Hardware-true (default) |
| --- | --- | --- |
| at rest | 0 | `0x6000`: MBWID 1, PBWID 2 (four bytes each side), read-only |
| running (any flow, a held UART transmit too) | RUN 1, `0x100` | RUN 2, data transfer, `0x200` |
| IRQDONE, W1C bits 0-2 | the same | the same |
| evidence | the reference boot emulator (bootloader's reads of DMA11 `0x100`, DMA4 1 after completion); the replay compares every `STAT` read | a unit's master: `0x6000` from every idle channel 0-17 and `0x6200` from the running UART receive ring (the hardware sweep's read and mask passes); HRM Table 19-30 and Figure 19-15's reset value |

The rule set changes only what a read returns: the model's `STAT` words, the snapshot and every
transfer are the same. Not modelled under either: RUN 1, 3 and 4 (descriptor fetch, waiting for
a trigger, draining), IRQERR and `ERRC`, PIRQ, `FIFOFILL`, `TWAIT` (read 0). With the key on, the
replay shows the `STAT` reads of the channels the firmware runs as mismatches: 51,390 on
`hold_ui3/orig` (DMA4, 5 and 10 to 13), 5,505 on `boot_real5/spliced` (DMA4, 5, 10, 11); both
firmware chains run the same, only their end-of-run state hashes change (the firmware keeps a
`STAT` value in RAM) ([measured.md](measured.md), "Hardware-true keys").

**Modelled:** `CFG` with EN starts a transfer. Autobuffer: `STAT` = RUN, `XCNT_CUR`/`ADDR_CUR`
reset, line `dma<n> autobuffer <addr>+<count>`, nothing arrives by itself. Other flows run at
once: memory-read units send their bytes to the channel's endpoint, memory-write units leave
memory alone; descriptors are fetched from RAM (list: `DSCPTR_NXT` chain; array: consecutive from
`DSCPTR_CUR`), `NDSIZE + 1` words in the order `[next,] addr, cfg, xcnt, xmod`; the line is
`dma<n>` + ` r<addr>+<bytes>` / ` w<addr>+<bytes>` per unit. Completion 4,000 core cycles later
(`done_cycles`): `STAT` loses RUN and gains IRQDONE when a unit asked for an interrupt, line `dma<n> done`,
the channel's source raised if any unit had INT and the board gave the channel a source
(`dma_sid`: SPI0 TX/RX `0x26`/`0x27`, UART0 TX/RX `0x31`/`0x32`, UART1 TX/RX `0x34`/`0x35`),
listeners notified (SPI0 for channel 4). `STAT` W1C of bits 0–2; `CFG` without EN drops RUN.
Everything else is backing: `XMOD`/`YMOD` are never touched by a transfer.

**What a write keeps** (`dma::write_keeps`; measured on a unit's master by the hardware sweep's
mask pass on DMA0-3, 14 and 15, [measured.md](measured.md), and each the HRM's): `CFG` keeps its
fields, `0xD7F7F77F` (Table 19-26; bits 7, 11, 19, 27 and 29 are reserved; the pass did not
write EN); `DSCPTR_PRV`, `XCNT_CUR` and `YCNT_CUR` ignore writes (R/NW, Tables 19-29, 19-32,
19-35); `DSCPTR_NXT`, `ADDRSTART`, `XCNT`, `XMOD`, `YCNT`, `YMOD`, `DSCPTR_CUR` and `ADDR_CUR`
keep every bit. The other channels, MDMA's included ([mdma.md](mdma.md)), were not measured and
follow the same table, as the HRM gives one register set for every channel. A transfer still
moves `XCNT_CUR` and `ADDR_CUR` itself.

**Pacing.** With `set_pacing(Some(DmaPacing))` (the OS board sets it when both cores keep exact
memory time, `Cpu::exact_memory_timing`; never in the default build) MDMA0 completes after its
bytes at its measured rate, 3.0 core cycles a byte (`DmaPacing::MEASURED`), or `done_cycles`
if that is longer; its DDR bytes reach the cores' timing models at that rate while it runs
(`DeviceCtx::ddr_stream`) rather than at once. MDMA1/2 likewise (`mdma.md`).

Peer frames (`Reply`) returned by an endpoint are written into the UART's RX ring (channels
11/13) a delay later: `ADDR_CUR` advances, `XCNT_CUR` counts down and wraps to `XCNT`/`ADDRSTART`;
line `uart<n> rx <k> bytes`, or `uart<n> rx dropped (dma off)` when the ring is not running
(with the UART's register path wired, `Dma::set_pio` as the subset installs it, the bytes go to
the UART's `RBR` queue instead: `uart<n> rx <k> bytes to rbr`). A `dma::Pio::Tx` notification
from the UART (a core `THR` write) sends one byte to the TX channel's endpoint.
Injections (`Inject`, fired by `Token::Inject`) ask the endpoint for an unsolicited frame.

**Observed:**
- `// observed:` the SPI bridge's DMA4/5 use descriptor arrays in L1 scratch (`DSCPTR_CUR` =
  `0x11b000e0`, `CFG` `0x35021`), split into bounce-slot head, aligned middle and tail
  (`spi_bridge_dma_add_rx_buf`).
- `// observed:` `CommUart` TX uses register mode with INT (`CFG` `0x100005`) and the RX ring is an
  autobuffer (`CFG` `0x1007`) that `CommUart__poll_rx` reads through `ADDR_CUR`/`XCNT_CUR`.
- `// observed:` spiboot leaves the display's reset timestamp in `DMA9_XMOD` (`0x12345678`) and
  `DMA9_YMOD` (`CYCLES / 400000`) for the bootloader: the
  registers must be plain and untouched by transfers; the unit test checks it.
- `// observed:` the drivers W1C `STAT` before every start (`w 20080030/4=1`).

**Not modelled:** 2-D transfers, `MSIZE` alignment faults, IRQERR/PIRQ, bandwidth, the
peripheral FIFOs on the other end (paced channels are [stream.md](stream.md)).

**Tests:** `dma::tests` (register mode with and without INT, the timestamp registers,
descriptor array and list, stop, autobuffer ring wrap, dropped reply, tokens); the replay matches
every `dma<n> done`, every register-mode line and every `STAT` read; the descriptor-mode lines
depend on RAM, which the replay does not have.
