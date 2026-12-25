# Paced DMA channels (`devices::stream`)

**HRM:** chapter 19, checked with `dma`: registers a descriptor does not load keep
their values (p. 779), RUN clears only at a FLOW stop (p. 769). Register layout as [dma.md](dma.md);
`YCNT` `+0x14`, `DSCPTR_PRV` `+0x28`, `YCNT_CUR` `+0x38` added.

**What it is:** the peripheral's side of a channel the `dma` device marks as paced
(`Dma::set_paced(ch, listener)`, an additive hook): `CFG` with EN only marks the channel
running and tells the listener (`dma::Paced::Start`, with the configuration word in the token);
the peripheral owns a `stream::PacedChannel` that walks the registers and descriptors element by
element as data moves, and reports back with `Paced::Irq` (`STAT` gains IRQDONE, `dma<n> done`,
the SID is raised; RUN stays) and `Paced::Finished` (RUN clears).

**Modelled:** register mode; autobuffer (FLOW 1); descriptor list (FLOW 4, `DSCPTR_NXT`, the
next pointer first) and array (FLOW 5–7, `DSCPTR_CUR`, consecutive) with `NDSIZE + 1` words in
the order `[next,] addr, cfg, xcnt, xmod, ycnt, ymod`, a missing word keeping the register's
current value; 1-D and 2-D addressing with signed `XMOD`/`YMOD`; `MSIZE` bytes per element;
INT = 1 after each X row, INT = 2 after the Y count; `ADDR_CUR`, `XCNT_CUR`, `YCNT_CUR`,
`DSCPTR_CUR`/`NXT`/`PRV` kept live in the backing store; the per-unit `dma<n> r<addr>+<bytes>`
line as `dma` writes it.

**Rows at once.** What a peripheral moves in one call goes a row at a time, not an element at a time:
`DeviceCtx::ram_read_row` and `ram_write_row` take the elements up to the row's end, and only then
the position moves on, since a row's last element alone can raise an interrupt, end the unit or
fetch a descriptor. Nothing in the guest runs between two elements of a call, so what it can see is as
before; the call itself still moves only the elements the peripheral asked for, at the time it asks.

**Observed:** `sport_init` writes `XCNT`/`XMOD`/`YCNT`/`YMOD`/`CFG` once and chains 2-word
descriptors `{next, start}` (so the counts reload from the registers at each unit); the bridge
builds 4-word array descriptors `{addr, cfg, xcnt, xmod}` with the last one's FLOW cleared and
INT set; `sport_dma_isr` and the bridge's DMA ISRs acknowledge `STAT` bit 0 with a
write-one-to-clear and expect RUN to stay set on a continuing list.

**Not modelled:** `PSIZE`, `SYNC`, the error conditions and `IRQERR`, bandwidth.

**Tests:** `stream::tests` (the SPORT transmit shape: a self-linked 2-word list, 2-D rows
channel-interleaved, one irq per unit, the list continuing; the bridge shape: a two-descriptor
array ending in a stop with INT, bytes past the end dropped; register-mode autobuffer; `rows_equal_elements`: random programs and calls against one element at a
time, with stops, new starts and snapshots at every point of a row).
