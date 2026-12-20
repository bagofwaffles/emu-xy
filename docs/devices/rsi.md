# MSI0 / RSI: the eMMC host and card (`devices::rsi`)

**HRM:** Rev 1.0 chapter 33, "Mobile Storage Interface (MSI)"; addresses Table A-36 (p. 2155-2156,
`MSI0` at `0x20076000`), all the firmware's offsets confirmed; source `MSI0_STAT` 72 = `0x48`,
level (Tables 33-2, 8-2). Fields confirmed: `CTL` Table 33-28 (resets 0-2 auto-clear, INTEN 4,
INTDMAC 25), `CMD` 33-26, `ISTAT` 33-38 (all R/W1C; bit 0 is card detect, bit 2 CMDDONE, the
firmware's "command done"; RE 1, DTO 3, RCRC 6, DCRC 7, RTO 8, DRTO 9, HTO 10, FRUN 11, HLE 12,
SBEBCI 13, ACD 14, EBE 15), `CTYPE` 33-29, `CLKDIV` 33-24 (divide by `2 × DIV0`, 0 bypass) with the
`SCLK0 / 2` source of Table 33-11, `CDETECT` 33-22 (1 = no card), `BUSMODE` 33-20 (SWR 0
self-clearing, DE 7, PBL 10:8 R/NW), the IDMAC descriptor Table 33-5 (OWN 31, CH 4, FS 3, LD 2,
BS1 12:0). The DesignWare names the firmware uses map one-to-one onto these.

**Modelled:** `CTL` (INT_ENABLE, USE_IDMAC, self-clearing resets), `CLKDIV`/`CLKEN` (the card
clock, `SCLK0 / 2 / (2 × CLKDIV)`), `CTYPE` (1/4/8-bit), `BLKSIZ`/`BYTCNT`, `CMDARG`, `CMD`
(START clears at once; update-clock commands; response expected/long; data expected/write),
`RESP0`–`RESP3` (`RESP3` = bits 127:96 of a long response), `ISTAT` (write-one-to-clear:
command done, data transfer over, RTO; the error bits exist), `MSKISTAT`, `IMSK`, `CDETECT`
(card present), `BUSMODE` (SWR clears itself, PBL read-only), `DBADDR` and the IDMAC descriptor chain (`{ctrl, size, buffer,
next}`, OWN cleared per descriptor), the source as a level. Command and data completion are
events at the card clock. The card: CMD0, CMD1 (OCR busy-ready after a configurable number of
polls), CMD2, CMD3, CMD9, CMD7, CMD6 (write-byte, set-bits, clear-bits; PARTITION_CONFIG
selects the user area or a boot partition; FLUSH_CACHE reads 0), CMD8, CMD12, CMD13 (R1 with
READY_FOR_DATA clear for a configurable program time after a write, erase or switch), CMD16,
CMD17/18, CMD23 (block count, bit 31 reliable), CMD24/25, CMD35/36/38 (erase groups of the
container's size, erased reads 0); R1 ADDRESS_OUT_OF_RANGE, ILLEGAL_COMMAND, SWITCH_ERROR; SD
commands unanswered (RTO). The contents are a `CardStore`: the loaded `images::emmc::EmmcImage`
plus a per-sector overlay of writes and erases (the snapshot carries the overlay only).
`CardStore::contents` is the image with the overlay applied, which the OS board writes to
`card.emmc` at the end of a run with `[os] emmc` ([cli.md](../cli.md) "Outputs").

**At rest.** The words a unit reads before any eMMC traffic (the master's read pass; the
master's MSI0 is unused, the slave's pass did not read MSI0), on the slave's model and the
master's storage alike:

| Word | Value | Where | From |
| --- | --- | --- | --- |
| `TMOUT`, `BLKSIZ`, `BYTCNT`, `STAT`, `FIFOTH`, `DEBNCE` | `0xFFFFFF40`, `0x200`, `0x200`, `0x106`, `0x00FF0000`, `0x00FFFFFF` | backing-store presets (`reset_values.tsv` on the master, `reset_values_hand.tsv` on the slave) | manual (HRM Table A-36) and measured |
| `CMD` | `0x20000000` (`USEHOLDREG`) | the model's `CMD`, `CMD_RESET` | manual and measured |
| `USRID` (+`0x068`) | `0x07967797` | backing-store preset (`reset_values_hand.tsv`) | public source (the offset) and measured |
| `VERID` (+`0x06C`) | `0x5342270A`, version 2.70a | read-only constant (`constants.tsv`) | public source and measured |
| `HCON` (+`0x070`) | `0x00C42C81`: one slot, 32-bit host bus, internal DMA | read-only constant (`constants.tsv`) | public source and measured |
| `RST_N` (+`0x078`) | 1, card reset released | backing-store preset (`reset_values_hand.tsv`) | public source (the offset) and measured |

The offsets of the four words the HRM leaves out, and that `VERID` and `HCON` are read-only,
come from Linux's DesignWare MMC header (`drivers/mmc/host/dw_mmc.h`, offsets and field
positions only). The firmware reads none of them; on the slave it reads `STAT` (the bootloader's
busy poll, bit 9, clear in `0x106` as in 0) and writes the others before reading them, so the
presets change no firmware run. `ISTAT` reads `0x00010001` on the master's unit (card detect and
bit 16) and stays listed in `known.tsv`: it is the master's unused controller's latched status.
Nothing about data transfer changed: there is still no data FIFO and no PIO path.

**Cache and flush.** Sources: JEDEC JESD84-B51 (eMMC 5.1) was not consulted; its cache text is
read as reproduced in a vendor data sheet (ISSI IS21/22TF16G-128G eMMC 5.1, Rev. A9, §8.5 "Write Cache", §8.6 "Cache
Enhancement Barrier", §8.3 "Power Off Notification", and its EXT_CSD table). Everything marked
"JEDEC unverified" below rests on no reading of the standard itself.

- **Latency** (`[strict]`, [board.md](../board.md) "Strict behaviours"): `emmc_cmd_ns` is added to
  every command that expects a response (`RsiConfig::cmd_ns`, the card's N_CR), `emmc_data_ns`
  before a read's data phase (`RsiConfig::data_ns`, N_AC), `emmc_busy_ns` is the program time
  (`RsiConfig::program_ns`), and `emmc_switch_ns` and `emmc_erase_ns` the busy times after a CMD6
  switch (other than a flush) and a CMD38 erase (`RsiConfig::switch_ns`, `erase_ns`; the program
  time when unset). JEDEC unverified: the names are the standard's timing parameters, the
  values are the board file's; all default to 0, a card that answers at the bus's speed.
- **Keys** (`[os]`, [board.md](../board.md)): `emmc_flush_ns` (a FLUSH_CACHE's busy time, default the
  program time, 0), `emmc_flush_fail` (the FLUSH_CACHE switches that fail, 1-based over the run:
  `2` or `"2 5"`), `emmc_cache` (`true`: the volatile cache below; default off). Without them
  every answer, EXT_CSD and the snapshot (`RSI2`) are those of a card with no cache.
- **FLUSH_CACHE** `[32]`: a switch that leaves bit 0 set is a flush. It is numbered (from 1,
  over the whole run, across resets), answers R1 at once (R1b: the card then holds
  READY_FOR_DATA clear, state `prg`, for `emmc_flush_ns`), commits the cache when the cache is
  on, and the byte reads 0 again. A flush whose number `emmc_flush_fail` lists commits nothing
  and sets R1 bit 19 ERROR in the first response after its busy time (CMD13, or any command;
  cleared once reported). Data sheet text: an error "can be read from the status register by
  CMD13 after the completion of the programming", and it "could affect any data written to the
  cache since the previous flush"; that the bit is ERROR (19) rather than SWITCH_ERROR (7) is
  JEDEC unverified. A FLUSH_CACHE with the cache off or not advertised is accepted the same way
  (busy, counted, failing when chosen, nothing to commit): JEDEC unverified, the smallest rule.
  The BARRIER bit (1) is not modelled (BARRIER_SUPPORT reads 0).
- **CACHE_CTRL** `[33]` (with `emmc_cache`): the card advertises CACHE_SIZE `[249..252]` =
  1024 (kilobits, 128 KiB; the model's cache never fills). The cache is on while bit 0 is 1.
  It is OFF after power-up, a hardware reset and CMD0 (data sheet: "OFF by default after power
  up, RST_n assertion or CMD0"). Turning it OFF (1 to 0) commits it ("shall trigger flushing"),
  busy for `emmc_flush_ns`; it is never a failing flush. Without `emmc_cache` the byte is
  stored and nothing else happens.
- **While the cache is on** every CMD24/CMD25 write and every CMD38 erase is held: reads see
  it, the non-volatile contents (`CardStore::contents`, `card.emmc`) do not. A write with CMD23
  bit 31 (reliable write) or bit 24 (forced programming) goes to the non-volatile storage
  (assumed, JEDEC unverified). A real card may also commit cached data on its own at any time;
  the model never does, so a power loss loses everything since the last successful flush, the
  worst case.
- **Lost**: at CMD0 (assumed: JEDEC says only that the cache is OFF afterwards) and at every
  board reset (`power cycle`, `reset hardware`, and `reset system`, since the board resets the
  card with the chips; `docs/board.md` "Resets"). Each loss of a nonempty cache is an
  `emmc.log` line.
- **POWER_OFF_NOTIFICATION** `[34]` and **BKOPS_EN** `[163]`: written as any byte, no error,
  busy for the program time. Not modelled: SWITCH_ERROR for POWER_OFF_NOTIFICATION set back to
  0, POWER_OFF_LONG's own timeout, background operations.
- **Snapshot**: with `emmc_cache` or `emmc_flush_fail` the controller's tag is `RSI3`: `RSI2`'s
  fields, then the deferred status bits, the forced-programming flag, the cache's sectors and
  the flush count. `RSI2` restores into an empty cache.
- **Checking the card after a power cycle**: name a card file in `[os] emmc` (built with
  `opxy-mkemmc`); `card.emmc` at the end of the run holds the non-volatile contents, which
  after a `power cycle` is exactly what survived (cached writes not in it). A read through the
  guest after the power cycle (`usb msc read`/`dump` over the device's disk) shows the same.

**`emmc.log`** (written at the end of a run with an output directory when the card took any
CMD6; `docs/cli.md` "Outputs"): one line per CMD6 and per loss of cached data, in time order,
each ended by `\n`, no header:

- `<ns> cmd6 <partition> <access> <index> 0x<value> r1 0x<r1> <status> busy <busy_ns>[ flush
  <n>][ committed <sectors>]`: `ns` the guest time the command was issued; `partition` the
  partition selected then (`user`, `boot1`, `boot2`); `access` `cmdset`, `set`, `clear` or
  `write` (argument bits 25:24 = 0..3); `index` the EXT_CSD index in decimal; `value` the
  argument's value byte; `r1` the CMD6's own R1 (READY_FOR_DATA and the state before the
  switch, ILLEGAL_COMMAND when the card was not in `tran`); `status` the bits the switch
  raised, `ok` or a `+`-joined list of `illegal_command` (in this response), `switch_error`
  (in the next response; a PARTITION_CONFIG naming no partition) and `error` (a failed flush,
  in the first response after `busy`); `busy_ns` how long READY_FOR_DATA stays clear (0 for an
  illegal command); `flush <n>` the FLUSH_CACHE number; `committed` the sectors the switch
  moved from the cache to the non-volatile contents.
- `<ns> cache dropped <sectors> (<cause>)`: the cache lost `sectors` sectors; cause `cmd0`,
  `power cycle`, `hardware reset` or `system reset`.

The log is diagnostics: it is kept across resets and not saved in a snapshot (a restored run's
log starts at the restore, like `reset.log`).

**What the firmware reads:** CSD
ERASE_GRP_SIZE = ERASE_GRP_MULT = 31 (`rsi_get_erase_grp_size` = `0x400`), EXT_CSD SEC_COUNT
= the container's user area, BOOT_SIZE_MULT = the container's, OPTIMAL_WRITE_SIZE = 8,
DEVICE_TYPE = 26 + 52 MHz (HS_TIMING 1 at 52 MHz), DRIVER_STRENGTH without bit 3, EXT_CSD_REV
7, ERASED_MEM_CONT 0; CSD_STRUCTURE 3, READ_BL_LEN 9; the card type the OS's
`rsi_mmc_send_op_cond` reports is MMC (3), which `yaffs_te_emmc_open`'s loop accepts. The CID
names this model (`EMUXY`), no vendor's id.

**Observed:** the OS's routine at `0x8c04a204` spins on `CMD` START; the card
detect poll; `adi_rsi_check_command` on `ISTAT` bit 2 then decodes and clears the error bits;
`adi_rsi_wait_transfer_done` on bit 3, then `CTL` USE_IDMAC and `BUSMODE` DE off; CMD1 until
`RESP0` bit 31; CMD13 until bit 8; `rsi_cmd` passes `0x40 | index` and the driver masks with
`0x3f`; `rsi_erase` sends CMD35 and CMD36 with the same sector (one group); `mmc_load_os`
selects partition 1, reads sector 0, falls back to partition 2, reads `(length >> 9) + 1`
sectors from sector 1 in 128-sector pieces, checks the CRC, selects the user area.

**Not modelled:** the data FIFO and PIO, FIFO thresholds, stream commands, boot mode, RPMB and
general-purpose partitions, write protection, HS200 tuning, response CRCs, card-detect
debounce, the clock's low-power mode, what the `CTL` and `BUSMODE` resets reset (the bits only
clear), ring (non-chained) descriptors and the second buffer, `STAT`, `IDSTS`/`IDINTEN`,
`UHS_EXT`.

**Tests:** `rsi::tests` (`every_cmd6_is_logged_with_its_fields`,
`the_chosen_flush_fails_with_error_after_its_busy_time`, `cache_size_only_with_the_key`,
`the_cache_holds_writes_while_cache_ctrl_is_on`, `a_flush_with_the_cache_off_is_accepted`,
`the_rsi3_snapshot_carries_the_cache`; `board::os_reset::tests::the_card_cache_is_lost_at_every_reset`;
identification with the OCR poll, R2 word order, RTO for a wrong RCA
and an SD command, the source raised; an IDMAC write, the busy poll, an erase, a read past the
end, the boot-partition switch and SWITCH_ERROR; `busmode_swr_clears_itself_and_pbl_is_read_only`); `tests/rsi_load_os.rs` (the whole
`rsi_card_init` + `mmc_load_os` sequence on a synthetic card and on one built from
`$OPXY_IMAGES/blackfin/bin/os.ldr` with `opxy-mkemmc`'s builder, the bytes equal to
`EmmcImage::load_os`'s).
