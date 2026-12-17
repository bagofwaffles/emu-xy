# The rest of the chip on a bus (`devices::chip`)

A board running the OS also builds its PINT with `pint::Pint::with_pint2` (the subset's
installer keeps two blocks, as the reference emulator has) so the display's TE reaches SID 0x16.

`chip::install(bus, sec, gpio, &ChipConfig)` registers, after the bootloader subset: CGU0, DMC0,
RCU0, WDOG0 (wired to the RCU), RTC0, `Mdma` (DMA18–21, CRC0/1) and, on the master, the display
(SMC0 bank 0 and the panel, sharing a `DisplayView` with `Mdma`). It returns the ids, the
`ResetSignal` the board polls between quanta and performs, and the panel view. The board calls
`reset_devices` afterwards (the display subscribes to the GPIO then). Nothing the subset installs
changes, so its replay test is unaffected.

`chip::attach_peers(&mut Dma, psoc, nordic, &script)` sets the PSoC on DMA10 and the Nordic on
DMA12 of a `Dma` that is not yet registered (the subset's installer builds its own `Dma` with
`UartPeer`s; a board that wants the full peers builds the `Dma` itself) and turns the script into
injections; `Peers::schedule(bus, dma)` puts them on the timeline. Slave: `display: false`, no
peers (its UART0 is TRS MIDI), its own boot mode.

**Tests:** `chip::tests` (beside the subset: no claim overlaps, the status reads, the OS's
CGU and DMC polls; the slave's set; peers and script on a `Dma`).
