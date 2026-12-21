# SEC0: system event controller (`devices::sec`)

**HRM:** chapter 8, "System Event Controller (SEC)", reviewed.
Addresses Table A-51 (p. 2168): `SEC0_GCTL` `0x20004000`, `SEC0_RAISE` `0x20004008`,
`SEC0_END` `0x2000400c`, `SEC0_CCTL0` `0x20004400`, `SEC0_CSTAT0` `0x20004404`, `SEC0_CSID0`
`0x2000441c`, `SEC0_SCTL<n>` `0x20004800 + 8 n` (`SSTAT<n>` 4 above). Fields: `GCTL` EN 0,
RESET 1 (Table 8-23); `CCTL` EN 0, RESET 1, WFI 12, NMIEN 16 (Table 8-5); `SCTL` **IEN 0**,
FEN 1, **SEN 2**, ES 3, ERREN 4, PRIO 15:8, GRP 19:16, CTG 27:24 (Table 8-26); `END.SID` 7:0 (Table 8-12). Priority rule p. 274.
The core's `CEC_SID` at `0x1fc02118` is PRM Table 4-25. Source ids, Table 8-2 (p. 265–270),
all as the models use them: WDOG 3, TIMER0 `0xb`–`0x12` (STAT `0x13`), PINT0/1 `0x14`/`0x15`,
SPORT0 A/B DMA `0x1d`/`0x1f`, SPORT1 A/B DMA `0x21`/`0x23` (DMA0–3, assumed),
SPI0 STAT/TX/RX `0x25`–`0x27`, SPI2 STAT/TX/RX `0x2d`–`0x2f`, UART0 TX/RX `0x31`/`0x32`,
UART1 TX/RX `0x34`/`0x35`, RTC0 `0x3d`, TWI0 `0x3e`, MSI0 `0x48`; `SYS_C0_HW_ERR` 7, raised by
the bus for an unclaimed system MMR under `[strict] unclaimed_mmr`.

**Modelled:** a source raised with `SCTL.SEN` clear is logged `(masked)` and dropped. With SEN
set it is pending; it is forwarded when `SCTL.IEN`, `GCTL.EN` and `CCTL0.EN` are set, otherwise
held (also logged `(masked)`) and forwarded (`sec forward <sid>`) by the write that enables it. A
forwarded source pulses IVG11 on the bus (the core latches it in `ILAT`). `CEC_SID` reads the
highest-priority pending source (lowest `SCTL.PRIO`), the lowest SID among equals. `SEC0_CSID0`
(`0x2000441c`, Table 8-10, p. 286: the SID of the interrupt last issued to the core) reads the
same; a write to it is the interrupt acknowledge and leaves the value unchanged (p. 286; the
interrupt process, p. 272: the core reads `SEC_CSID[n]` "or core version", writes it, then
writes `SEC_END`). Without nesting (below) the acknowledge only sets `SSTAT.ACT`. `SEC0_END`
retires `SID` (bits 7:0), re-latches IVG11 if more are pending, and notifies the devices whose
levels must be re-evaluated (SPI2 for `0x2e`/`0x2f`, SPI0 for `0x25`, PINT for `0x14`/`0x15`;
wired by `bootloader::install`). A source raised while pending or in service does not latch a
second IVG11; with `redeliver` (default on) it is delivered again after its `SEC0_END`.
Peripherals ask through `sec::Request`: `Raise` (DMA done, timer tick) or `RaiseIfNotPending`
(SPI2 data requests, SPI0 TF, PINT), which keeps the "raise unless pending" test next to the
pending set it reads.

**Nesting by priority** (only with `Sec::set_nest`, which the OS board turns on with
`[strict] self_nest`, [board.md](../board.md) "Strict behaviours"; HRM "System Interrupt Flow"
and the two example flows, pp. 8-9 to 8-11): a write of a pending source's id to `SEC0_CSID0`
or `CEC_SID` acknowledges it and makes it active until its `SEC0_END`. The SEC asserts the core's
interrupt for the highest-priority pending source that is not active (what `CEC_SID` and
`CSID0` then read) only when its `PRIO` is lower than every active source's, at the raise that
makes it so or at the `SEC0_END` that does. `SEC_CPLVL0` is taken at its reset value (PLVL 7: all
eight `PRIO` bits compared, Table 8-7); `SEC_CPMSK0` and `SEC_CGMSK0` are not modelled. With
nesting, or with a source in service, the snapshot is `SEC3` (the active sources added);
otherwise `SEC2` (and `SEC4` below). Without nesting a source is
forwarded at once whatever is in service, which is harmless while the core does not self-nest
(the latched IVG11 waits for the handler's RTI) but would nest, under SYSCFG.SNEN, sources the
silicon holds back.

**Source status, `SEC0_SSTAT<n>`** (Table 8-27, pp. 310-311; the flows on pp. 8-9 to 8-10) is
composed from the model on every read (a write still lands in the backing store, which no read
sees). `PND` (bit 8) is set while the source is
held, forwarded and not yet acknowledged, or raised again while in service (the re-raise the
model delivers after `SEC0_END`). `ACT` (bit 9) is set from the acknowledge (a write of its id to
`CSID0` or `CEC_SID`, with or without nesting) to its `SEC0_END`. Writing 1 clears `PND` (the
source is no longer held, pending or remembered for re-delivery; one in service stays in service),
`ACT` and `ERR`; the other bits are read-only. A cleared `ACT` reads 0 until the END, but the
model keeps the source in service until then (its re-raise waits for the END; with nesting it
still holds back lower priorities): the manual does not say what clearing it does beyond the bit.
`ERR` (bit 1) with `ERRC` (5:4) keeps the first error while `SCTL.ERREN` (bit 4) is set: a source
overflow (0: a raise while `PND` is set, with `SCTL.ES` edge) or an end error (2: an END while
`ACT` is clear). `CHID` reads 0. A captured error or a cleared `ACT` makes the snapshot `SEC4`.
A unit's test OS reads every `SSTAT` as 0 after its write of `0x100` to each
([measured.md](measured.md)); the bootloader and the reference's logs never touch them. The
factory OS's display interrupt writes `SSTAT59 = 0x200` (`mdma.md`).

**Observed:**
- `// observed:` the dispatcher (`rtl_sec_vector`) reads `CEC_SID`, writes it back and writes
  `SEC0_END` with the id (the logs: `r 1fc02118`, `w 1fc02118`, `w 2000400c`).
- `// observed:` a stale IVG11 latch with an empty pending set makes the dispatcher read SID 0 and
  halt in `rtl_unhandled_event`: hence no second latch while
  pending.
- The `sec_init` sequence (reset the core interface: `CCTL0` = 2 then 1; `GCTL` = 2 then 1;
  `SCTL` written 0, 4, 5, i.e. PRIO, then SEN, then SEN|IEN in the HRM's order) is what the
  unit test performs.
- `// observed:` `GCTL.RESET` and `CCTL.RESET` (bit 1) are R0/W soft resets in the HRM, but the
  hold run reads `GCTL` and `CCTL0` back as 2 after writing 2 (`sec_init` then ORs in EN), so
  the model stores both (HRM contradiction left).
- `GCTL.RESET`'s soft reset (Table 8-23, p. 8-40) is performed on the rest: a 32-bit write with
  bit 1 set returns every source's `SCTL` and `SSTAT` and the fault interface (`FCTL` to
  `FCOPP_CUR`) to 0 and leaves no source pending, held, active or in error. `GCTL` itself and
  the core interface (`CCTL0` and its neighbours) keep what was written, as the hold run reads
  them. A unit shows it: waffle-boot's hand-over leaves sources 1, 19, 20 and 21 enabled, the
  test OS's SEC start-up writes `GCTL` = 2 then 1, and the read pass finds their `SCTL` 0
  ([measured.md](measured.md)). The reference runs never write an `SCTL` before the reset, so
  the replay is unchanged; the factory chain's OS start-up resets what its bootloader left
  enabled, with the same instructions, frames and audio as before. `CCTL.RESET` resets
  nothing.

**Fault interface, the system reset action only.** Addresses Table A-51:
`SEC0_FCTL` `0x20004010`, `FDLY` `0x20004020`, `FSRDLY` `0x20004028`. A raised source with
`SCTL.SEN` and `SCTL.FEN` (bit 1, Table 8-26, p. 308: forwards the pending request to the fault
interface; the interrupt path goes on as before) is a fault when `GCTL.EN` (Table 8-23: clearing
it halts the SFI) and `FCTL.EN` (bit 0, Table 8-15, p. 294) are set: logged `sec fault <sid>`.
With `FCTL.SREN` (bit 6, p. 293) the SEC sends its system reset request to the RCU (the device
that registered with `Request::ResetTarget`) after `FDLY` + `FSRDLY` SEC clock periods (Tables
8-16, 8-20; SYSCLK, 200 MHz after INIT; one scheduled event, none when both are 0, their reset
value). Not modelled: `FSTAT`/`FSID`/`FEND` and the `_CUR` counters (backing store), ending a
fault in its delay, `TOEN`/`FOEN`/`FIEN`, COP mode, `FCTL.RESET`. The boot ROM's preboot fault
configuration (HRM Table 36-5: faults enabled for WDOG and others, `FDLY` = `FSRDLY` = `0x100`)
is not modelled either: the guest's own writes arm the path.

**Software raise:** a write to `SEC0_RAISE` raises the source in its `SID` field (bits 7:0,
HRM Table 8-25, p. 306: "the SEC raises the source's event status to pending"), with the same
`sec raise <sid>` line. With the board's `[strict] sec_hardware` (on by default,
`Sec::set_hardware`) it pends the source whatever `SCTL.SEN` holds, and `RAISE` reads back the
value written: a unit's case-sec S1 (2026-12-21) pended source 18 with `SCTL18` 0 and read
`RAISE` back as `0x12`, as Table 8-26 has `SEN` gate only the source's input signal; the value
stays (the unit's read-only S0 after the armed cases read `0x12`). The enables past pending
(IEN, GCTL, CCTL) apply as to any source. Off (reference-compatible): a raise with `SEN` clear
is dropped, as a peripheral's, and `RAISE` reads 0.

**Source inputs** (with `sec_hardware`): a peripheral that reports its request line's level
(`Request::Input`; GP timer `n`'s latched request, `DATA_ILAT` bit `n` with its `DATA_IMSK` bit
clear, for source `TIMER0_TMRn`, `crate::timer`) lets the SEC see the input as a unit's case S4
showed it on source 18 (timer 7): a write of 1 to `PND` of a level source (`SCTL.ES` clear) with
`SEN` set leaves it pending while the input is asserted (steps 24 and 27), and sticks once the
timer's latch is cleared; an edge source's write sticks at once (step 44); setting `SEN` while
the input is asserted pends the source, edge (step 63, where the plan had predicted nothing) or
level (step 65). Each request still raises the source as before. Not measured, not modelled:
whether a level source pends again after its `SEC0_END` while the input stays asserted. An
asserted input makes the snapshot `SEC5` (the inputs added to `SEC4`'s fields); a SEC without
one snapshots as before. `SEC0_END` of a source pending and not active changes nothing visible,
as modelled (S5: `SSTAT18` stays `0x100`, `END` reads back `0x12`).

**Not modelled:** `CPND`/`CACT`/`CPMSK`/`CGMSK`/`CPLVL`
(stored), `GSTAT`'s summary of the source errors, nesting against the active source's priority, `CSTAT`'s R/NW and W1C bits
(`CCTL.NMIEN`, `CSTAT.NMI` are stored values), the rest of the fault interface (above), `LOCK`,
reset values (the diagrams show 0; the PDF tables were not rendered). The bootloader only
reads `CCTL0`/`CSTAT0`/`GCTL`/`SCTL` back. `GSTAT` is storage except ADRERR (bit 30,
Table 8-24): on the OS board's master the bus sets it when a read of a SEC0 hole is refused and
keeps it write-one-to-clear (measured on a unit, [measured.md](measured.md)).

**Tests:** `sec::tests` (latch, the software raise and its unit reading
(`a_software_raise_pends_a_source_whose_sen_is_clear_on_a_unit`), the level inputs
(`a_level_source_stays_pending_while_its_input_is_asserted`), lowest SID, retire, re-raise on/off, conditional raise,
listeners, snapshot; `csid0_reads_the_issued_source_and_a_write_only_acknowledges`, a dispatcher
that reads `SEC0_CSID0` instead of `CEC_SID`; SEN/IEN held and forwarded, held while GCTL/CCTL0
disabled, `END` bits 7:0, priority then SID; `SSTAT`'s `PND`/`ACT` from the model, its W1C bits
and errors); the replay matches every `sec raise` line and every `CEC_SID` read of the hold run; in the boot
run the few that differ follow from the RAM-dependent DMA descriptors, which the replay does not
have.
