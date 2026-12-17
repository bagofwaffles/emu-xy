# Status defaults and the post-INIT state (`devices::defaults`)

A register no device models is memory: it reads back what was last written, initially 0 or
`mmr_init`, with `read_or`/`read_and` masks on the few status registers whose bits the hardware
sets on its own (the reference emulator's model). The bus implements that model (`SystemBus` backing store, `read_or`,
`read_and`, `mmr_init`); this module is the table, with each entry's provenance. All **HRM
unverified**; the reason column rests on the firmware's own waits.

| Register | Addr | read_or | read_and | init | Reason |
| --- | --- | --- | --- | --- | --- |
| `RCU0_STAT` | `0x20000004` | — | — | `0x100` | BMODE 1 = SPI master boot, latched from the straps; the INIT stage branches on it (`0x100` SPI, `0x300` UART) |
| `CGU0_STAT` | `0x20002008` | `0x5` | `0x5` | — | PLL lock and alignment bits `init_cgu`/`pwr_set_freq` wait for; the and-mask keeps busy bits clear |
| `DMC0_STAT` | `0x200c0008` | `0x4` | — | — | MEMINITDONE: `dmc_program` waits for it |
| `UART0_STAT` | `0x2005f008` | `0xa0` | — | — | THRE and TEMT: the transmitter is always empty (the INIT's UART-boot path and `write_raw` wait on it) |
| `UART1_STAT` | `0x2005f408` | `0xa0` | — | — | as UART0 |

**The post-INIT state.** The reference emulator's main runs start every MMR at the last 32-bit
value the original INIT run wrote to it. `post_init_state`
derives that map from an INIT-stage `mmr.log` (last write per address, plus `RCU0_STAT`), so no
CGU/DMC value is embedded; `install_mmr_init` applies it. In the emulator the INIT stage runs for
real; this is for scenarios that start at the main image's `_start`.

**Tests:** `defaults::tests`; the replay runs apply the run's own `read_or`/`read_and`/`mmr_init`
(the oracle's) and every read of an unmodelled register matches (CGU, RCU, DMC, pads, the
CRC/PKTE block, SEC configuration registers); a negative control shows a wrong `CGU0_STAT`
default is caught.
