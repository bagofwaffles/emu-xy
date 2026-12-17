# SPI NOR flash (`devices::flash`)

**Reference:** the JEDEC-style SPI NOR command set common to 25-series parts (no HRM section:
this is the external part). RDID answers `ef 40 14` by default (a Winbond W25Q-class id, as the reference emulator
answers). The real part is not identified; `flash_id` is configurable.

**Modelled:** READ `03` (24-bit address, sequential data until deselect), FAST READ `0b` (one
dummy byte), RDSR `05` (bit 1 = WEL; never busy), RDID `9f`, WREN `06`, WRDI `04`, PP `02`
(256-byte page, the address wraps inside the page, bits only clear), SE `20` (4 KB sector,
applied at deselect, needs WEL). Any other command answers `ff` (the bootloader's `90` REMS, for
instance, logged `flash 90 n=6`). Writes go to a per-run overlay (`BTreeMap<u32, u8>`); the
image buffer is a copy of the user's file and is never written back. A `FlashView`
(`NorFlash::view`) shares the image and the overlay, so the OS board writes the flash as it
stands after a run to `flash.bin` ([cli.md](../cli.md) "Outputs"); bytes programmed past the image's
end are read back but are not in that file. Reads past the image are
`ff`. Lines at deselect: `flash erase <sector>`, `flash program <addr>+<n>`, `flash <cmd>
n=<bytes>[ at <addr>]` (READ/FAST READ: the start address).

**Observed:** the selector at `0xd000`,
the slot records at `0xe000`/`0xf000`, slots at `0x10000`/`0x88000`; the bootloader reads the
selector and streams the slave's slot with READ (`flash 03 n=5 at 00d000`, then 1 KB pieces).
RDSR is polled before every command (`flash 05 n=2`).

**Not modelled:** busy/erase timing (RDSR never shows WIP), block/chip erase, quad modes,
status writes, the window's timing. The window at `0x40000000` is served by `spi2`.

**Tests:** `flash::tests` (every command, page wrap, bit clearing, WEL, erase at deselect,
image untouched, snapshot with image checksum); the replay matches every READ, RDSR, RDID and
REMS line and every `RFIFO` word the bootloader reads back.
