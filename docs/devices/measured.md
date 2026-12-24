# What a unit showed of its MMRs (`bus::measured`)

**Source:** a unit, not the manual. The hardware sweep (`tools/hw-sweep/`) read every system
MMR page and the core MMR pages of a unit's master core at the test OS's monitor, after the
chain the fixtures' headers name (the factory first stage, waffle-boot 0.9.66, the test OS
started from RAM), and the slave core's registers through the master's monitor. These passes ran
on the same unit; their record files (masked where a read could hold a unit value) are the
fixtures in `crates/cli/tests/hw_sweep/`:

| Pass | Fixture | What it read |
| --- | --- | --- |
| read | `unit-master-p2-read.tsv` | every word of each page a register is on, one word of every other page |
| dense | `unit-master-p2-dense.tsv` | every word of the 250 pages whose one word read a value |
| fault-status | `unit-master-p2-fault-status.tsv` | the status registers before and after one refused read, ten cases |
| mask | `unit-master-p2-mask.tsv` | the bits TIMER0's and six DMA channels' registers keep |
| case-timer | `unit-master-p2-case-timer.tsv` | timer 7 driven through the cases of `tools/hw-sweep/cases/timer.case` (T0 to T11), with the core cycle of each access; run on 2026-12-19 with waffle-boot 0.9.66 |
| fault-status, clearing | `unit-master-p2-fault-status-clear.tsv`, `-clear2.tsv` | the fault-status pass writing the clear list before each case, twice on one boot (2026-12-19) |
| mask tier 2 | `unit-master-p2-mask-2.tsv` | the bits 119 registers of SPORT0, EPPI0, CAN0/1, CNT0, HADC0 and TIMER0 keep (2026-12-19) |
| slave read | `unit-slave-p2-read.tsv` | 1530 32-bit registers of the slave core, by the master monitor's `PEEK` (2026-12-19) |

The tables below are made from them and compiled into the bus crate (`crates/bus/src/
measured/`). They apply on the OS board and are on by default. The read faults and what a
refused read leaves are the master's only (the slave's pass read nothing that faults); the
constants, the reset values (each core its own) and the write masks apply to both cores: the OP-XY
has two BF703 chips, and the slave read the same `DSPID`. A second read pass on the
same unit differed from the first in five words only (the watchdog's counter and its alias, a
CRC result and two USB link words), so the values are repeatable.

## Reads that fault (`read_faults.tsv`, `[os] read_faults`)

Made by `sweep.py read-faults` from the read and the dense pass fixtures.

On the unit, a read of an MMR address the hardware reference does not list as a register
raises an exception: `EXCAUSE` 0x2E, which the Blackfin+ Programming Reference's table of
exception causes gives for an illegal use of a supervisor resource and for errors no other
cause covers. The hardware reference says the peripherals answer an unimplemented address with
a bus error. On this chip that error reaches the core as the read's own exception, at the
instruction that read. The pass recorded 59,303 such reads:

- every address of a page that holds no register (one probe a page; the whole 4 KiB page is
  taken to fault);
- the gaps between the registers of the pages that hold them, read word by word;
- one listed register, `DMC0_CPHY_CTL` (`0x200c01c0`).

The dense pass then read every word of the 250 pages whose one probe had read a value. 220 read
0 everywhere; 14 read everywhere, some words with a value; 6 fault but at a few words, and
those 5835 faulting words are in the table too: the core pages `0x1FC05000` (3 words read),
`0x1FC07000` (19), `0x1FC08000` (3) and `0x1FC09000` (1), page `0x20007000` (its first 257
words read) and the core debug component at `0x20011000` (26 words read).

`sweep.py read-faults` turns the faulting words into byte ranges, 543 of them. The bus parses
them once per process, with the constants below, into a page table (`bus::MeasuredReads`): per
4 KiB page, nothing, all faulting, or a map of its words. A master read in a faulting word fails
with `BusFault::ReadRefused` before any device sees it, and the core raises 0x2E
([faults.md](faults.md)). The check is two indexed loads with no allocation. A 30 s OS run took
the same time with it on and off, within 1 %.

What it does not cover:

- **Writes.** They keep today's behaviour: a device's model, or the backing store for an
  address no device claims. The read pass did not write.
- **Status.** What a refused read leaves behind is the next section's.
- **Addresses the pass did not read**: OTP, the skipped and masked ranges of
  `tools/hw-sweep/reads.tsv`, and anything past `0x30000000`. They keep today's behaviour.

Neither real firmware chain took the exception in a 30 s run (the factory flash with the OS and
its content, and waffle-boot 0.9.66 with the OS): every output was byte-identical with the
model on and off.

`[os] read_faults = false` turns it off: those reads return the backing store again, as before
the measurement.

## What a refused read leaves (`addr_errors.tsv`, `[os] read_faults`)

The fault-status pass read ten addresses one at a time, each in its own run, and read 22 status
registers before and after (and the core's fault registers in the exception handler). Nine of the
reads were refused. What they left on the unit:

- **The core**: `SEQSTAT.EXCAUSE` 0x2E; `L1DM_DCPLB_FAULT_ADDR` the address read; `L1DM_DSTAT`
  `0x00020000`, which is MODE (bit 17, supervisor) with RW 0 (a read) and no other bit (PRM
  Table 7-26). emu-xy now does the same (`Mmu::note_refused_read` in `cpu-bf`); before, it left
  both registers as they were. Only a supervisor reaches an MMR, so MODE is always set.
- **The owning block**, for four of the nine: `CGU0_STAT.ADDRERR` (bit 16) after a CGU0 hole,
  `SEC0_GSTAT.ADRERR` (bit 30) after a SEC0 hole, `SMPU0_STAT.ADRERR` (bit 16) after an SMPU0
  hole, `TRU0_STAT.ADDRERR` (bit 1) with `TRU0_ERRADDR` = `0x1A0`, the hole's offset in the
  block, after a TRU0 hole. The bits stayed set through the later cases.
- **The clears** (the same pass with its clear list, `--clear-status`, run twice in a row on one
  boot on 2026-12-19: `unit-master-p2-fault-status-clear.tsv` and `-clear2.tsv`). Before every
  case the routine wrote 1 to `TRU0_STAT` bits 1:0 and `SEC0_GSTAT` bit 30. `GSTAT.ADRERR`, set
  by the SEC0 hole (case 7), read 0 again before case 8; `TRU0_STAT`, 2 after the TRU0 hole (the
  last case of the first run), read 0 at the start of the second run, while `TRU0_ERRADDR` kept
  `0x1A0`: the clear takes the status bits and leaves the error address. `CGU0_STAT` bit 16 and
  `SMPU0_STAT` bit 16, which the routine did not write, stayed set across the cases and into the
  second run. So the write-one-to-clear rule of these four is measured, not only the manual's.
  emu-xy did all of this already: its pass of each run (`sweep.py emu --pass fault-status
  --clear-status`, with `--repeat 2` for the second) differs from the unit's only where the pass
  without the clears does (`known-fault-status-clear.tsv`, `-clear2.tsv`).
- **Nothing** for a hole in a core page, in L1DM's page, in an empty page, in TIMER0's page,
  or for `DMC0_CPHY_CTL`.

`addr_errors.tsv` (edited by hand) lists, per block, the status register, the bit a refused
read sets, its write-one-to-clear bits and the ERRADDR register when there is one. Each row is
marked `measured` (the four above: the bit a refused read sets and that it stays; for TRU0 and
SEC0 also the clear by a write of 1, and that TRU0's error address survives it) or `manual`:
blocks whose address error bit the HRM documents but no pass has measured. CGU0's and SMPU0's
clears were not written, so their write-one-to-clear rule is still the manual's.

| Block | Register, bit | From | HRM |
| --- | --- | --- | --- |
| TRU0 | `TRU0_STAT` bit 1, `TRU0_ERRADDR` | measured | Tables 9-10, 9-6 (pp. 9-17, 9-12) |
| CGU0 | `CGU0_STAT` bit 16 | measured | Table 3-16 (p. 3-31), p. 3-7 |
| SEC0 | `SEC0_GSTAT` bit 30 | measured | Table 8-24 (p. 8-41) |
| SMPU0 | `SMPU0_STAT` bit 16 | measured | Table 5-19 (p. 5-29) |
| RCU0 | `RCU0_STAT` bit 16 | manual | Table 35-16 (p. 35-22) |
| DPM0 | `DPM0_STAT` bit 16 | manual | Table 7-12 (p. 7-15), p. 7-5 |
| SPU0 | `SPU0_STAT` bit 30 | manual | Table 4-9 (p. 4-16) |
| SMPU1 | `SMPU1_STAT` bit 16 | manual | Table 5-19, as SMPU0 |
| SWU0 to SWU7 | `SWUn_GSTAT` bit 30 | manual | Table 38-10 (p. 38-17), p. 38-6 |

What the bus does (`bus::AddrErrors`, `SystemBus::set_addr_errors`), on the master of the OS
board while `[os] read_faults` is on:

- a core read the bus refuses inside a listed block sets the block's bit; a block with an
  ERRADDR register takes the address's offset there when none of its kept bits was set (the
  TRU keeps the first error until LWERR and ADDRERR are both clear, Table 9-6);
- a write to the status register clears the kept bits written 1 and never sets one, whether a
  device model or the backing store serves the rest of the register;
- a read of the status register shows the kept bits over the device model's value;
- the bits live in the backing store at the status register, so snapshots keep them and the
  snapshot format did not change;
- a debugger's read (`Bus::read_untraced`) is refused the same way but leaves nothing.

Not modelled: the SMPU's interrupt address and details registers (`SMPU0_IADDR`, `IDTLS`) read
0 on the unit after the refused read, as emu-xy's storage does; the TRU's lock write error; OTP's
read-only ADDRERR. The pass's fresh unit also had `DSTAT` `0x00020000` and the fault address
`0x508` before its first case, and the fault address back at `0x508` before every case: some
access between cases records a fault that emu-xy does not, not yet explained
(`tools/hw-sweep/known-fault-status.tsv`).

## Read-only constants (`constants.tsv`, `[os] id_registers`)

The dense pass found the system's CoreSight debug and trace components, which HRM ch. 37
describes without a register list, at `0x20010000` to `0x2001B000`: each page ends with the
CoreSight identification registers (ARM IHI 0029, the CoreSight Architecture Specification),
and the ROM table at `0x20010000` lists the other eleven pages. Read by their peripheral IDs:

| Page | Component |
| --- | --- |
| `0x20010000` | ROM table (Analog Devices part 0x80A) |
| `0x20011000` | the core's debug component (Analog Devices part 0x000; mostly faults) |
| `0x20012000` | CSPFT0, the program flow trace (masked by `reads.tsv`) |
| `0x20013000`, `0x20019000`, `0x2001A000` | three CTIs (ARM part 0x906) |
| `0x20014000` | STM (ARM part 0x962) |
| `0x20015000` | funnel (ARM part 0x908) |
| `0x20016000`, `0x20017000` | two TMCs (ARM part 0x961) |
| `0x20018000` | TPIU (ARM part 0x912) |
| `0x2001B000` | SWO (ARM part 0x914) |

`constants.tsv` (edited by hand) holds the registers whose value a public specification
fixes and the unit showed, and the revision IDs below ("Words a manual or a public source
explains"): 272 words.

- the ROM table's eleven entries (ARM IHI 0031, ADIv5, which HRM ch. 37 names);
- each component's `DEVID` and `DEVTYPE` (`+FC8`, `+FCC`) and peripheral and component
  identification registers (`+FD0` to `+FFC`), and those of the SCB's interconnect page at
  `0x20201000` (ARM part 0x301);
- the core's `DSPID` at `0x1FC05000`: `0xE5050000`, COMPANY 0xE5 (Analog Devices), MAJOR 5
  (Blackfin+), COREID 0 (the master), as the PRM's DSPID figure gives (Figure 9-1, Table 9-7).
- the core's `L1DM_SRAM_BASE_ADDR` at `0x1FC00000`: `0x11800000`, the L1 SRAM base the core
  latches at reset, read-only (PRM Figure 7-22 gives that reset value, Table 7-27 the `ADDR`
  field, bits 31:22, R/NW). The dense pass did not read the core page; the read pass did, on
  both chips, and the check takes this one word from it.

A master read of one gets its value before any device sees it, at any width; a write changes
nothing a read sees. `crates/cli/tests/hw_sweep.rs` checks each value against the dense fixture,
and `L1DM_SRAM_BASE_ADDR`, the one word the dense pass did not read, against the read pass's.
The other readable words of these pages are left as storage and listed in
`tools/hw-sweep/known-dense.tsv` with what each probably is: the lock, claim and authentication
registers change with what is written to them, the control registers read their reset values
but are read/write, the integration registers read input levels, and some words have no
documentation at all (the core debug component's, a word of core page `0x1FC09000`, a word in
three SCB pages).

The slave read pass read two of them, `DSPID` and `L1DM_SRAM_BASE_ADDR`, and got the same values
(each core is a BF703 of its own, COREID 0 in each). The board gives the slave the same
constants. On 2026-12-19 the real firmware chains read none of them on either core in their
first 30 s.

`[os] id_registers = false` turns them off on both cores: those reads return the backing store
again.

## Reset values (`reset_values.tsv`, `[os] reset_values`)

Some registers come out of reset with a value that is not 0, and no device model gives it:
revision IDs, the L2 controller's error address registers, the SCB's quality-of-service
defaults, SPU0's control word, the reset values of peripherals emu-xy does not model on the
master. Before the measurement, the backing store gave 0 for all of them.

`sweep.py reset-values` takes a register only when all of these hold:

- the hardware reference's register list (`tools/hw-sweep/hrm_registers.tsv`, Appendix A's
  reset value column) gives it a reset value that is not 0;
- the unit read exactly that value;
- emu-xy read 0 from plain storage after the same boot (no device gives the register a value);
- the register does not move.

A register for which the unit and the manual agree, while the emulator never wrote it, keeps its
reset value through the boot. 114 registers qualify. The OS board writes them into the
master's backing store at power-on (`SystemBus::mmr_init`), so a firmware write still replaces
one, and a reset restores it. A register the unit read with a value the manual does not give
is never preset. Those differences are listed in `tools/hw-sweep/known.tsv` with what would
explain them.

The two real firmware chains above ran byte-identical with the presets on and off, apart from
the state hashes in `os_report.txt` (the master's backing store now holds the presets): neither
reads these registers in its first 30 s.

The slave has its own table, `reset_values_slave.tsv`, made the same way from the slave read
pass and a slave session with the presets off: 106 registers, the same kinds as the master's
(the CAN, CGU, DPM, L2 controller, SMPU and SPU words, the SCB's 52 quality-of-service and
synchronisation defaults, EPPI0's clip registers, HADC0, TIMER0's mask registers), plus SMC0's
bank 0 control and timing words and the UARTs' `CLK`, which the master's chain changes and the
slave's does not. The board presets the slave's backing store with them. The real firmware
chains ran with them the same (screens, audio, MMR accesses, logs) and only the slave's state
hash in `os_report.txt` changed: the slave's chain writes `UART0_CLK` and the SCB words it
touches before reading them, and its reads of `TIMER0_STAT_IMSK` and `TRG_MSK` come after its own
writes, as on the master.

`reset_values_hand.tsv` (edited by hand) holds the reset values these rules cannot take, where
the HRM's register list gives another value or none and the unit's reading is backed by a
register diagram, a public description or both chips ("Words a manual or a public source
explains" below); `crates/cli/tests/hw_sweep.rs` checks each against the master's and the
slave's read passes.

`[os] reset_values = false` leaves them at 0 from power-on on both cores, as before.

## What a write keeps (the mask pass)

The mask pass wrote all ones, then all zeros, to each register of TIMER0 and of DMA0-3, 14 and
15 (the channels no SPI uses), read each back, and restored it. What the unit kept, and what
emu-xy does now (in the device models, not in a table: [timer.md](timer.md), [dma.md](dma.md)):

| Registers | The unit | emu-xy | HRM |
| --- | --- | --- | --- |
| `TIMER0_DATA_IMSK`, `STAT_IMSK`, `TRG_MSK` | bits 7:0 | the same | Tables 21-26, 21-32, 21-42 |
| `TMRn_CFG` | bits 16:0 | the same | Table 21-36 |
| `TMRn_CNT` | reads 1, ignores writes | the same | Table 21-37 (R/NW) |
| `TMRn_PER`, `WID`, `DLY` | read 0 after ones while stopped and idle | the same (the write is lost in IDLE mode) | p. 21-5, Table 21-6 |
| DMA `CFG` | `0xD7F7F77E` (EN not written) | `0xD7F7F77F` | Table 19-26 |
| DMA `DSCPTR_PRV`, `XCNT_CUR`, `YCNT_CUR` | ignore writes | the same | Tables 19-29, 19-32, 19-35 (R/NW) |
| DMA `STAT` | reads `0x6000`, ignores writes but the W1C bits | `0x6000` by default; 0 when idle with `[strict] dma_stat_hardware = false` ("Hardware-true keys" below) | Table 19-30 |
| the other DMA registers | every bit | the same | |

Only TIMER0 (the BF703 has one timer block) and those six channels were measured. The other
channels, MDMA's included, follow the same rules because the HRM gives every channel one
register set. The timer's `PER`, `WID` and `DLY` were thought to break the reference boot
emulator's replay, which reads `TMR7_PER` back right after writing it (the hold run's `mmr.log`
line 229); the timer cases showed that a write while the timer is stopped in PWMOUT mode is
read back at once (case T3b), and the firmware sets PWMOUT before that write, so the replay is
unchanged. One difference is kept because the replay (`crates/devices/tests/refboot_replay.rs`)
compares reads that the change would alter:

- Every DMA `STAT` read: the unit reads the bus-width fields, MBWID 1 and PBWID 2 (`0x6000`, four
  bytes each side), on every channel; the reference has 0 there. With them set, the replay
  finds 51,384 read mismatches (DMA4, 5, 10, 11, 12, 13's `STAT`, from line 5149953 on). Both
  real firmware chains ran the same with them set: the same screens, audio, MMR accesses and
  stdout, and only the end-of-run state hashes changed (the firmware keeps a copy of a `STAT`
  value in RAM). The bootloader's interrupt handlers read `STAT` and write the value back to
  clear it (`w 20080030/4=1`), and its UART receive loop polls `STAT` with `XCNT_CUR`; the OS's
  SPORT handler does the same on DMA2. The unit also reads RUN 2 (data transfer, `0x6200`)
  from the running UART receive ring, where the reference and emu-xy read 1. Both are now
  behind `[strict] dma_stat_hardware` ("Hardware-true keys" below).

### Mask tier 2 (2026-12-19)

The same pass over SPORT0 (the master's, which nothing on the master uses), EPPI0, CAN0 and CAN1
(four mailboxes each), CNT0, HADC0 and the TIMER0 registers tier 1 left out. A register's kept
bits are applied only where the HRM's field table gives exactly those bits as R/W (or the
register as write-one-to-clear and read-only, so a write keeps nothing); the registers that kept
a bit the HRM calls reserved are left as they were and listed in `known-mask-2.tsv`.

| Registers | The unit kept | emu-xy now | HRM |
| --- | --- | --- | --- |
| `TIMER0_STOP_CFG` | bits 7:0 | the same, in the timer model ([timer.md](timer.md)) | Table 21-33, p. 965 |
| SPORT `CTL_A`/`_B` | `003FBBFE` of the pattern: the R/W fields (bits 25:24, 21:0) | `0x033FFFFF` kept, in the SPORT model and for the master's SPORT0 in the table | Tables 31-23, 31-24 |
| SPORT `MCTL_A`/`_B` | `03FF7FF4` | `0x03FF7FF5` kept, likewise | Tables 31-29, 31-30 |
| SPORT `ERR_A`/`_B` | bits 2:0 (bits 4 and 6 are write-one-to-clear) | bits 2:0 | Tables 31-27, 31-28 |
| SPORT `MSTAT_A`/`_B` | nothing (read-only) | nothing | Tables 31-31, 31-32 |
| SPORT `DIV`, `CS0`-`CS3` | every bit | every bit, as before | |
| `EPPI0_STAT` | nothing | nothing | Table 32-64 (W1C and read-only) |
| `EPPI0_HCNT`, `HDLY`, `VCNT`, `VDLY`, `FRAME`, `LINE`, `CLKDIV` | bits 15:0 | bits 15:0 | Tables 32-59, 32-60, 32-65, 32-66, 32-52, 32-62, 32-48 |
| `EPPI0_IMSK` | bits 7:0 | bits 7:0 | Table 32-61 |
| `CNT0_STAT` | nothing | nothing | Table 24-15 (W1C and read-only) |
| `HADC0_CHAN_MSK`, `IMSK`, `STAT` | bits 15:0, 17:0, nothing | the same | Tables 34-7, 34-10, 34-11 |
| `SPORT0_CTL2_A`/`_B`, `EPPI0_CTL2`, `CNT0_CFG`, `CNT0_IMSK`, `CNT0_DEBNCE` | bits the HRM gives as reserved too: 2:0, 2:0, 1:0, `0001BFFE`, 14:0, `0000801F` | those bits, each kept alone in the single-bit pass (2026-12-20; `CNT0_CFG` also bit 0, `EN`, R/W in the table and never written by a pass) | Tables 31-21, 31-22, 32-50, 24-8, 24-12, 24-11 |
| `TIMER0_STAT_ILAT` | nothing (W1C) | the same with `[strict] gp_timer_hardware` only ([timer.md](timer.md)) | Table 21-31 |
| CAN mailbox words | every bit of the pattern | every bit, as before | |

The registers no device model serves (or whose model leaves the register to the backing store)
are in `write_masks.tsv` (edited by hand): address, kept bits, `measured` or `manual` (SPORT1's
same registers, by the same tables), and the HRM table and page of the PDF. The bus keeps only
those bits of a write that falls to the backing store (`SystemBus::set_write_masks`), on both
cores: on the slave SPORT0 is the codec's port, its `CTL` and `MCTL` in the SPORT model and its
`ERR` and `MSTAT` in storage, and the master's SPORT1 the same. A write to a register not in the
table costs one more indexed load. `crates/cli/tests/hw_sweep.rs` checks that the unit kept no bit
outside a measured row.

Before applying them the firmware's writes were checked (`[os] log_from_ms = 0`, both chains, 4
s): the SPORT `CTL` values (`0x000811F0`, `0x010811F0`, `0x020811F0`, `0x030811F0`, and
`0x010811F1`, `0x030811F1` on the slave) and `MCTL` values (`0x511`, `0x711`) keep every bit
written, and no chain writes `ERR`, `MSTAT`, EPPI0, CNT0, HADC0 or `TIMER0_STOP_CFG` (it uses
`STOP_CFG_SET`). No firmware write sets a bit the unit does not keep. Both chains ran the same
with the masks on and off.

`[os] write_masks = false` keeps every bit again.

## The slave read pass (2026-12-19)

1530 registers of the slave, all read. The slave's MMRs are its own chip's: the same reset
values as the master's, after its own boot (the ROM booting it from the master over SPI, then
the test OS's slave image). emu-xy's slave differed in 226 registers before; now in 119, each
in `known-slave.tsv` with why:

- 106 were reset values the HRM gives and the unit read where emu-xy's slave read 0 from
  storage: the slave's presets above. SCB0's 52 are the bus fabric's per-master read and write
  quality-of-service registers (`MSTnn_RQOS`/`WQOS`, reset 1) and the synchronisation registers
  of its bridges (`IBn_SYNC`, `MST30_SYNC`, `MST31_SYNC`, reset 4). SPU0's 3 are `CTL` and the
  secure-check words.
- 1 was `DSPID`: the constants above.
- 119 are run or chain values, as on the master (each also in `known.tsv`): SPU0's 78
  `SECUREPn` read 2 where the HRM's reset value is 1, eight DMA `STAT` bus-width fields (kept
  for the reference replay, [dma.md](dma.md)), the pin levels of port C, PADS0 and the PINTs,
  CAN `INT.CANTX`, the DDR controller's status, the L2 controller's status, RCU0's `STAT` bit
  13, `SVECT1` and `MSG` bit 22, CRC1's last result, DMA18's last address, SMC0's bank 1 to 3
  control words (01000000 where the HRM gives 0, now presets, below), the SMPUs' `SECURECTL` (500), and seven core
  words (the first word of the core block, a read fault recorded at address 0xC,
  `EVT_OVERRIDE`, `IMASK` bits 4:0, the word of page `0x1FC09000`, the counter beside
  `BP_CFG`). The SPU, SMPU and L2 controller values and `MSG` bit 22 have since been explained
  as the boot ROM's preboot (below), the first word of the core block is
  `L1DM_SRAM_BASE_ADDR`, now a constant (above), and `EVT_OVERRIDE` is its reset value ("Words a
  manual or a public source explains").

None is a model bug the pass could show cheaply: the core words and SMC0's are not yet
explained, and reading them at the unit after each boot stage would say which come from the
chain.

## What the boot ROM's preboot leaves

Four groups of the read passes' "chain values" are what the boot ROM's preboot does for an open
device, as the HRM's boot chapter describes it, on both chips: every `SPU0_SECUREPn` 2 (`SSEC`
cleared, `MSEC` set; p. 36-7), both SMPUs' `SECURECTL` `0x500` (`WNSEN` | `RNSEN`, Table 36-7,
read at its seven following words too), `L2CTL0_STAT` `0x20` and `ISTAT` `0xff` (the L2
initialisation done, p. 36-6) and `RCU0_MSG.L2INIT` (bit 22). No guest code of waffle-boot or
the test OS touches the SPU, the SMPUs or the L2 controller. emu-xy's OS board now writes them
as the ROM leaves them ([rom.md](../rom.md), "Preboot's registers"), at power-on and after each
reset (the L2 ones not with `NOMEMINIT`), and 97 rows of the master's read pass and 83 of the
slave's no longer differ. The reference replay does not use the OS board; 30 s of both firmware
chains ran the same instructions, frames and audio (only the end-of-run state hashes changed).

`SMPU_CTL.RSDIS`, which the same chapter says the preboot sets, reads 0 on the unit at the
monitor on both SMPUs, and the fault configuration (Tables 36-5, 36-12) is gone after the test
OS's SEC soft reset: neither is modelled, and a read at an earlier boot stage would settle both.

## Words a manual or a public source explains (2026-12-20)

Differences the read passes left as "not yet explained", explained since by the vendor manuals or
by a public register description, each checked against both chips' fixtures. Each says where its
value comes from: **measured** (a unit's read passes), **manual** (the HRM or the PRM, figure or
table and page), or **public source** (a named document, file and section; facts only, nothing
copied).

- **`EVT_OVERRIDE` (`0x1FC02100`) resets to `0x8000`** (manual and measured): the PRM's register
  diagram prints bit 15, IVG1, as 1 and every other bit as 0 (Figure 4-19, p. 4-71; Table 4-28
  names the bit), and p. 4-38 says software clears it to have `RAISE 1` take EVT1. Both chips
  read `0x8000` at the monitor. `cpu-bf`'s CEC now resets it so on both cores
  ([interpreter.md](../interpreter.md)); `RAISE 1` still vectors through EVT1, since the RCU's
  vector has no source in the model.
- **SMC0 `B1CTL` to `B3CTL` (`0x2005D01C`, `2C`, `3C`) reset to `0x01000000`** (measured): both
  chips read it; the slave's chain never touches the SMC and the master's writes only bank 0
  (`B0CTL` reads 1 there, the display model's). The manual disagrees with itself: bank 0's
  diagram prints bit 24 as 1 (HRM Figure 10-13, p. 10-19), and Appendix A gives `B0CTL`
  `0x01000000`, but banks 1 to 3's own diagrams (Figures 10-16, 10-19, 10-22, pp. 10-25, 10-31,
  10-37) and Appendix A (Table A-52) give 0. The unit reads bank 0's value on all four, so bit 24
  is taken as a reset value of every bank. The generated tables take only the Appendix's values,
  so these three are in `reset_values_hand.tsv` (edited by hand: address, value, cores, `from`
  measured, manual or public, and the source), preset on both cores with the generated ones,
  under `[os] reset_values`. Whether bit 24 is writable is not measured; a write is stored.

- **Revision IDs the HRM's register lists leave out, now read-only constants** (`constants.tsv`,
  80 words). The unit read each at a block's edge where the HRM lists no register; a public
  register header of the BF60x family (Linux v4.16, `arch/blackfin/mach-bf609/include/mach/
  defBF60x_base.h`, dual licensed Clear BSD or GPL-2+; offsets only) names five of the kinds:

  | Word | Value | Name | From |
  | --- | --- | --- | --- |
  | TIMER0 +`0x000` | `0x40` | `TIMER_REVID` | public source and measured |
  | UART0, UART1 +`0x000` | `0x40` | `UARTn_REVID` | public source and measured |
  | CRC0, CRC1 +`0x060` | `0x11` | `CRCn_REVID` | public source and measured |
  | PORTA, B, C +`0x07C` | 1 | `PORTx_REVID` | public source and measured |
  | SPI0, SPI1, SPI2 +`0x000` | `0x41` | `revid` (Linux v4.16 `include/linux/spi/adi_spi3.h`, the SPI register block) | public source and measured |
  | SMC0 +`0x000`, CNT0 +`0x0F0`, RTC0 +`0x2A0`, TRU0 +`0x7F0`, DMC0 +`0x000` | `0x30`, `0x20`, `0x0C`, 1, `0x10` | none | measured only |
  | SPORT0, SPORT1: +`0x07C` of every `0x80` of the page (64 words) | `0x40` | none | measured only |

  The SPORT words: the page's two half-SPORTs fill `+0x000` to `+0x0FF`; past that every word
  faults but the last of each `0x80`, which reads `0x40` as the halves' own `+0x07C` do. The
  register files do not repeat there (their words fault), so this is not an alias of the
  half-SPORT: only the identification word repeats. Linux's BF60x SPORT register struct has a
  `revid` member, at another offset, so no source places it. The SPI words are read-only
  constants on SPI pages the read pass read safely; no SPI register is touched. Two of the PORT
  words (`0x2004007C`, `0x200400FC`) had been put down to the chains' pin levels; they are the
  ports' revision IDs.

  No firmware chain writes any of them: the MMR audits of 30 s of both chains (both settings)
  and the logs of their first 1.5 s from reset (the bootloaders) show no access to these words.
  A write to one changes nothing a read sees; whether the silicon ignores writes too is not
  measured.

- **The STM's and the TPIU's feature words, now read-only constants** (`constants.tsv`, 10
  words; public source and measured). The offsets come from public register descriptions, used
  for offsets and names only: Linux's CoreSight STM driver (`drivers/hwtracing/coresight/
  coresight-stm.c`) for the STM at `0x20014000` and the TPIU register list of Nordic's nRF9160
  product specification for the TPIU at `0x20018000`. Read-only there, and read by the dense pass:
  `STMDMAIDR` (+`0xCFC`, 2), `STMHEMASTR` (+`0xDF4`, `0x80`), `STMHEFEAT1R` (+`0xDF8`,
  `0x00100035`), `STMHEIDR` (+`0xDFC`, 1), `STMSPFEAT1R` to `3R` (+`0xEA0` to +`0xEA8`,
  `0x006587D1`, `0x000104F2`, `0x7F`), and the TPIU's supported port sizes (+`0x000`, `0xFF`),
  trigger modes (+`0x100`, `0x11F`) and test patterns (+`0x200`, `0x3000F`). The rows left in
  `known-dense.tsv` now carry the names these sources give, and stay there because a write
  changes them or the boot chain may have written them: the STM's `STMHEMCR` and `STMTCSR` (trace
  ID 3, which software sets), the funnel's control and priority words, the two TMCs' (one an ETF,
  one an ETR by their `DEVID`) RAM size, status, read data and formatter status words, the TPIU's
  current port size, formatter control and integration words. The three SCB0 words at
  `0x202C4040`, `0x202C5040` and `0x202C6040` that read 4 are the `wr_tidemark` registers of the
  interconnect's internal bridges IB2 to IB4 (Arm NIC-301 technical reference manual, DDI 0397G,
  Tables 3-1 and 3-2, matched by the GPV layout and the interconnect's identification at
  `0x20201FE0`): read/write, reset to the tidemark the interconnect was built with. They stay
  listed (a write could change them; a preset needs a measured write first).

- **`PADS0` +`0x040` and `DPM0` +`0x008` to +`0x018`: named, not modelled** (public source and
  measured). A public BF60x register header (`defBF60x_base.h`, offsets and names only) names
  `PADS0` +`0x040` `PORTS_HYST`, the ports' input hysteresis enables (the unit reads `0x7F`), and
  `DPM0` +`0x008` to +`0x018` `CCBF_DIS`, `CCBF_EN`, `CCBF_STAT`, `CCBF_STAT_STKY` and
  `SCBF_DIS`, clock-buffer controls and their status (each reads 1). Neither the HRM nor the
  header gives a value, and the controls are written by software, so a constant could shadow a
  write: they stay in `known.tsv` under these names until a read before any boot stage, or a
  write and read back, says whether 1 and `0x7F` are reset values. `PADS0` +`0x020` (`0x2AAA`)
  and +`0x024` (`0x0A`) have no public name.

- **MSI0 at rest** (`devices::rsi`, [rsi.md](rsi.md) "At rest"; manual, public source and
  measured). The DesignWare MMC host's version (`VERID`, +`0x06C`, `0x5342270A`) and hardware
  configuration (`HCON`, +`0x070`, `0x00C42C81`) are read-only constants on both cores; its
  user ID (+`0x068`, `0x07967797`) and card reset (`RST_N`, +`0x078`, 1) are presets on both
  (`reset_values_hand.tsv`): the HRM lists none of the four, Linux's `dw_mmc.h` gives their
  offsets. The slave's model gets the HRM's reset values the master's storage had already
  (`TMOUT`, `BLKSIZ`, `BYTCNT`, `STAT`, `FIFOTH`, `DEBNCE` as presets, `CMD` in the model).
  `ISTAT` (`0x00010001` on the master) stays listed. `USRID` is a preset, not a constant: no source
  read here makes it read-only.

- **CAN0 and CAN1 read as both chips show** (`devices::can`, [can.md](can.md); manual, public
  source and measured). The 48 read-pass rows and the slave's two are gone: below `+0x200` the
  control registers repeat every `0x100` (measured, both blocks, reads only); `+0x2A8` and
  `+0x2D4` read `0xF5C0` and `0x0104` (the `version` words of Linux's Blackfin CAN header,
  offsets only); `CAN_INT` reads `CANTX` set (HRM Table 27-21: the transmit pin's level, idle
  recessive); and `CAN_GIS.UIAIS` is set by an access to an offset the HRM lists no register at
  (p. 27-19, Table 27-20, R/W1C), which is why the master, whose pass read the holes, reads
  `0x20` and the slave, whose pass did not, reads 0. Nothing in the firmware, the test OS's
  other passes or the reference replay touches CAN, so the model is not behind a `[strict]`
  key.

- **WDOG0 +`0x800`: named, not a second watchdog** (measured; public source for the BF60x
  name). A public BF60x header puts a second watchdog, `WDOG1`, at WDOG0 +`0x800`, which suggests
  modelling one. The fixture does not support it: the BF70x HRM lists only
  WDOG0 (Table A-78) and one expiry source (`WDOG0_EXP`, Table 22-2), and on the unit +`0x800`
  reads `CTL` 0 and `CNT` `0x0BEBC200` exactly as WDOG0's own words do, with `STAT` lower by
  the time between the two reads, while +`0x400` and +`0xC00` fault. That is WDOG0 repeated at
  +`0x800`; a second watchdog would read its reset `CTL` (`0x0AD0`, disabled) unless the chain
  had started it with WDOG0's count. Nothing is instantiated; the two rows stay in `known.tsv`
  with this reading. A unit pass that writes WDOG0's `CNT` and reads +`0x804` would settle it.

- **TIMER0 repeats its register set every `0x400` for reads; the SPORT pages do not** (measured).
  At `+0x400`, `+0x800` and `+0xC00` the read pass read every timer word equal to the one it
  repeats, so `devices::timer` now answers those reads from the register repeated (timer.md,
  "Repeats"), and the three repeats of the revision ID are constants; writes there are stored at
  their own address, as before. The SPORT pages' `0x40` words at `+0x07C` of every `0x80`
  could be read as the half-SPORT's register file repeating; the fixture does not show that: past
  `+0x100` every other word of the page faults, so only the identification word repeats, and it
  is modelled as 64 constants (above), not as an alias.

## Status and set/clear registers the models now read as the manual says

Where the read pass showed a model reading something the manual rules out, and the manual says
what the register reads, the model was changed in its device (not in a table), and the known
list's entry went. Each change was checked against the reference boot emulator's replay
(`crates/devices/tests/refboot_replay.rs`, all three runs: no change) and against 30 s of both
real firmware chains above: every output the same, apart from the end-of-run state hashes after
the `BP_CFG` change (the OS's start code writes `0x02778001` there once on each core, and the
backing store now keeps `0x02778000`) and after the SEC's soft reset (the stored `SCTL` and
`SSTAT` words the bootloader left; both factory OS and waffle-boot chains then run the same
instructions, frames and audio).

| Register | The unit | emu-xy before | emu-xy now | Manual |
| --- | --- | --- | --- | --- |
| SEC0 `SSTAT<n>` | 0 at rest, after the test OS's write of `0x100` to each | what was written (`0x100`) | `PND`/`ACT` from the model, write-one-to-clear, `ERR`/`ERRC` with `ERREN` ([sec.md](sec.md)) | HRM Table 8-27, pp. 310-311 |
| SEC0 `SCTL1`, `SCTL19` to `SCTL21` | 0 | 5, 5, `0x105`, `0x105`: waffle-boot's hand-over enables them, and emu-xy kept them through the test OS's `GCTL` write of 2 | 0: `GCTL.RESET` resets every source's `SCTL` and status and the fault interface; `GCTL` and the core interface keep what was written ([sec.md](sec.md)) | HRM Table 8-23, p. 8-40 (`RESET`, a soft reset of the SEC's registers) |
| SPI0/SPI2 `IMSK_SET`, `IMSK_CLR`; SPI0 `ILAT_CLR` | read as `IMSK` and `ILAT` read (0 at rest) | what was written | `IMSK` and `ILAT` ([spi.md](spi.md), [spi2.md](spi2.md)) | HRM Tables 29-20, 29-22, 29-23 (R/W1C and R/W1S bits of those registers) |
| RCU0 `MSG_SET`, `MSG_CLR` | 0 | `MSG` | 0 ([rcu.md](rcu.md)) | HRM Tables 35-11, 35-12 (R0/W1C, R0/W1S: reading returns 0) |
| core `BP_CFG` (`0x1FC0A000`) | `0x02778000` | `0x02778001`, as the OS wrote it | `CLRBP` (bit 0) not kept ([os_stubs.md](os_stubs.md)) | PRM Table 4-33, p. 4-82 (R0/W) |

Behind a key, on by default since 2026-12-20 ("Hardware-true keys" below): PORTA-C `INEN`, `INEN_SET` and
`INEN_CLR` as one register, PORTA-C `DATA_SET` and `DATA_CLR` reading the output latch, core
`IMASK` bits 4:0 read set, and DMA `STAT`'s bus-width and run fields. Left as it is, with its
known-list entries:

- UART `STAT` `CTS` and `SCTS`: they follow the CTS pin's level on the board, which no manual
  gives; the counters need the UART chapter read first.

## The timer cases (`case-timer`)

The case pass drove timer 7 through starts, stops, requests, buffered writes and programming
errors and recorded each access's core cycle (`tools/hw-sweep/cases/timer.case`, README "Case
passes"). Run on a unit on 2026-12-19 with waffle-boot 0.9.66; only timer 7 was measured. What
it showed, and what the model does now, is in [timer.md](timer.md): the count computed on read,
the `IRQMODE` request timing, graceful and abrupt stops, `ERR_TYPE` and `STAT_ILAT`, `CFG` kept
while running, the broadcast registers, and `PER`/`WID`/`DLY` buffered and lost while idle. The
request timing, the graceful stop, the missing period floor and `STAT_ILAT`'s write-one-to-clear
change the reference replay or the firmware's timing, so they are behind the board's `[strict]
gp_timer_hardware` ([board.md](../board.md)), on by default since 2026-12-20 (off before); the
rest is on for every run.

With the key on, on the timed tier, emu-xy's pass differs from the unit's in one place
(`tools/hw-sweep/known-case-timer.tsv`): the counts the T2 samples happen to read, inside the
rule. (`SEC0_SCTL19`, `TIMER0_STAT`'s source control, differed too until the SEC's soft reset
above.) Without the key the request times of T4 and T6 differ (a period after the
start, not at `DLY`, `DLY + WID` or the period), T6's graceful stop is immediate, and from T8 on
each case fails to put `STAT_ILAT` back: the routine clears it by writing ones, which the
reference-compatible rules store.

T6's abrupt-stop poll misses its tolerance of 150 counts on both sides (unit 162, emu-xy 177 on
the timed tier): the poll's first read already saw the timer stopped, and the 162 counts are the
cost of the op that wrote `RUN_CLR` (about 520 cycles a case op on the unit) and the read. The
case file keeps the tolerance so the plan stays the one the unit ran; the next unit run of the
cases should widen it.

## Hardware-true keys

Where a unit (and mostly the manual) and the reference boot emulator disagree, and the
reference's reading is one its replay (`crates/devices/tests/refboot_replay.rs`) compares or an
existing test expects, each behaviour has a board key under `[strict]` ([board.md](../board.md),
"Strict behaviours"). Since 2026-12-20 every one is on by default: emu-xy reads as the unit.
`[strict] hardware_true = false` turns all of them off, the reference's readings (the default
before); each key given still wins.

**Why hardware-true is the default.** The unit is the reference: what emu-xy models is the
OP-XY, and where the reference boot emulator and the unit disagree the reference is the one
that is wrong. The reference's readings were kept as the default only because its replay
compares them; the replay now runs with the reference-compatible setting, set by the test's own
setup (`Config::reference_compatible`), and compares exactly what it compared before, so nothing
it checks is lost. Both real firmware chains run normally under every key (below), and four of
the five readings are the manual's as well as the unit's.

| Behaviour | The unit | The manual | The reference boot emulator | Key | Default |
| --- | --- | --- | --- | --- | --- |
| GP timers: `IRQMODE` request timing, graceful stop, no period floor, `STAT_ILAT` W1C, an idle timer idle | timer 7 in the case pass ([timer.md](timer.md)) | the same where it says (Tables 21-5, 21-31) | one request a period, the first a period after the start, every stop at once, a 1000-count floor, `STAT_ILAT` stored | `gp_timer_hardware` | the unit's |
| DMA0-17 `STAT`: bus widths and RUN | `0x6000` at rest on every channel, `0x6200` (RUN 2) on the running UART receive ring | MBWID 1 and PBWID 2 read-only, RUN 2 data transfer (Table 19-30, Figure 19-15) | 0 at rest, RUN 1 (`0x100`) | `dma_stat_hardware` | the unit's |
| PORTA-C `INEN`, `INEN_SET`, `INEN_CLR`, and what `INEN` gates | one register: all three read the same word on every port of both chips; `DATA` reads the output latch where `INEN` is clear, and the PINTs see only the pins whose `INEN` is set, driven outputs not (master ports A to C, slave port C, both chips' PINTs) | one register (Tables 20-18 to 20-20); `DATA` the pin where `INEN` is set, the flip-flop elsewhere (p. 20-5, Table 20-8); `PINSTATE` a pin's level whether an input or an output (p. 20-7) | three stored registers; `DATA` and the PINTs every pin's level | `port_inen_hardware` | the unit's |
| PORTA-C `DATA_SET`, `DATA_CLR` read | the output latch, as `DATA_TGL`, on all four ports read (master A, B, C, slave C) | as `DATA`: the pins' state where the input is enabled (p. 20-45, Tables 20-9, 20-10) | as `DATA` | `port_data_set_clr_hardware` | the unit's (off: the manual's and the reference's) |
| core `IMASK` read through its MMR, bits 4:0 | set (`0x881F` at the monitor, both cores) | read-only, always set (PRM Table 4-30, p. 4-77) | no core in the replay; the oracle corpus (a reference emulator's function runs) constrains `CLI`'s saved value and the register, never the MMR | `imask_hardware` | the unit's (off: stored, as `cpu-bf`'s `cli_clears_imask_reference_compatible` expects) |

What each key changes, measured on 2026-12-20 before the default changed (the replay with the key set in its
configuration, the test itself unchanged; 30 s of both real firmware chains on the translator,
the factory flash with `os.ldr` and its content, and waffle-boot 0.9.66 with the same):

- **The reference replay** (`hold_ui3/orig`, `boot_real5/spliced`, `boot_real5/init_orig`; with
  every key off all three pass as before). `dma_stat_hardware`: every `STAT` read of the running
  or finished channels differs: on `hold_ui3/orig` 51,390 reads (DMA4 33, DMA5 34, DMA10 89, DMA11
  6,803, DMA12 1,002, DMA13 43,429, from line 5149953 on: the reference reads 1 or `0x100`, the
  model `0x6001` or `0x6200`), on `boot_real5/spliced` 5,505 (DMA4 84, DMA5 84, DMA10 38, DMA11
  5,299; DMA4's and DMA5's were counted as derived from RAM-dependent descriptors before, and
  are model bugs to the replay now that more than IRQDONE differs). `port_inen_hardware`, on each
  of the two longer runs: port A `INEN` at `mmr.log` line 338 (the reference 0, the model
  `0x80`, after the `INEN_SET` of `0x80` before it); every port A `DATA` read but one, 393,419
  of 393,420 on `hold_ui3/orig` and 393,621 of 393,622 on `boot_real5/spliced`, from line 420
  on (the reference 4, the PA2 strap, the model 0: PA2's `INEN` is clear; most are the slave
  boot stream's polls of PA6); and two PINT latches, PINT0 `LATCH` at line 5149917 (the
  reference `0x440000`, the model `0x400000`: PA2) and PINT1 `LATCH` at line 5149902 (the
  reference `0x800`, the model 0: PC11, a driven output). The `DATA` and PINT ones came with
  the input gating (2026-12-20); before it the key changed only the `INEN` read. `gp_timer_hardware`: none on
  `hold_ui3/orig`; one on `boot_real5/spliced`, `TIMER0_STAT_ILAT` at line 7306701 (the
  reference `0x80`, the model 0: the firmware's write of ones cleared it). `port_data_set_clr_hardware`
  and `imask_hardware`: nothing (no run reads `DATA_SET` or `DATA_CLR`; the replay has no core).
  `init_orig` (189 lines) is unchanged under every key.
- **The real firmware** (screens, audio, LEDs, display commands, eMMC, UART link, logs and the
  MMR audit, against the same chain with every key off). With `hardware_true`, waffle-boot's
  chain gives the same screens, audio, LEDs, eMMC log, link log and stdout; only the end-of-run
  state hashes and the MMR audit's columns differ. The factory chain gives the same 23 screens
  (the same frames) and the same audio, LEDs and display commands; its timing moves, all of it
  from `gp_timer_hardware`: the factory bootloader's timer 7 (`IRQMODE` 2, `WID` 1) requests one
  count after its start, so the bootloader's millisecond counter runs one ahead (its log lines
  on UART0 carry the stamp one higher, the CRC with it), the OS's first SPORT DMA comes 40 ns
  earlier, the bridge moves 28 fewer DMA4 blocks in 30 s, and the last screen change comes at
  5.48 s instead of 5.46 s. 120 s of the factory chain with `hardware_true` reach the same 23
  screens as the default run, in the same order, the same audio and LEDs. Per key:
  `gp_timer_hardware` as above (waffle-boot's chain: only the slave's `STAT_ILAT` write is
  cleared); `dma_stat_hardware` only the state hashes (the firmware keeps a `STAT` value in
  RAM); `port_inen_hardware` only the state hashes and the MMR audit (the `INEN_SET` and
  `INEN_CLR` accesses are served by the model, not storage), and with the input gating
  (2026-12-20) the value the master's port A `DATA` polls read (the OS report's last value
  `0xE160` for `0xE164`: PA2, its `INEN` clear, reads 0), against the key without the gating:
  every screen, the audio, LEDs, display commands, eMMC and link logs and the MMR audit stay
  byte-identical on both chains; `port_data_set_clr_hardware` and
  `imask_hardware` nothing at all, not even the hashes: neither chain reads those registers.
- **The hardware sweep's passes** (`crates/cli/tests/hw_sweep.rs` runs each both ways, emu-xy's
  pass against the unit's fixture; `sweep.py emu`, and `--reference-compatible` for the other
  setting): with every key on, no pass differs from the unit anywhere it did not before, and 54
  known-list entries hold only for the reference-compatible setting (their `setting` is
  `reference-compatible`, `default` before the change: the read pass's 30, the mask pass's 6,
  mask tier 2's `STAT_ILAT`, the slave's 17). Among them the read pass's PORTA-C `INEN`, `INEN_SET`,
  `INEN_CLR`, `DATA_SET` and `DATA_CLR` words, which the list had put down to the chains' pin
  settings: with the two port keys on they read what the unit read. With the input gating port
  A's `DATA` and PINT2's `PINSTATE` on the master match too, and the other PINT words and port
  B's `DATA` differ only in the pins the boards drive (the master's PB10 high, edges on PB4, PC2
  and PC4; the slave's PA1, PB4, PB15 and PC14 high, edges on PA8, PA15 and PB10), which emu-xy's
  boards did not then (since 2026-12-24 the slave's drives PB4 and PC14 high, below): 12
  entries with the narrower bits hold for that run alone (`hardware-true`, six
  in each list), each beside its `reference-compatible` entry.

  The counts after the chain values above and `L1DM_SRAM_BASE_ADDR` (2026-12-20):

  | Pass | Rows | Differences, reference-compatible | Differences, hardware-true |
  | --- | --- | --- | --- |
  | read | 113,958 | 1,013 | 985 |
  | dense | 256,000 | 66 | 66 |
  | fault-status | 470 | 74 | 74 |
  | fault-status, clearing | 490 | 74 | 74 |
  | fault-status, clearing, second run | 490 | 71 | 71 |
  | mask | 484 | 24 | 0 |
  | mask tier 2 | 476 | 31 | 30 |
  | slave read | 1,530 | 33 | 22 |
  | case-timer (timed) | 15 cases | 1 known (with `gp_timer_hardware`) | the same 1 |

  After the words a manual or a public source explains (above, same day), the passes that
  changed:

  | Pass | Rows | Differences, reference-compatible | Differences, hardware-true |
  | --- | --- | --- | --- |
  | read | 113,958 | 840 | 812 |
  | dense | 256,000 | 56 | 56 |
  | slave read | 1,530 | 27 | 16 |

Nothing measured argued against the keys: the unit's reading is the manual's in four of the five
(the port `DATA_SET`/`DATA_CLR` readback is the unit's against the manual), both firmware chains
run normally with all of them on, and what moves is the factory chain's timing through the GP
timers' first request, which is the unit's behaviour. What argued for the old default was only
the reference replay, whose `STAT`, `INEN` and `STAT_ILAT` reads were recorded from the
reference emulator, not from a unit; it now sets the reference-compatible setting itself.

## The unit records of 2026-12-20

Five more passes ran on a unit on 2026-12-20 with waffle-boot 0.9.66 (fixtures in
`crates/cli/tests/hw_sweep/`, README sections of each):

- **Second timer set** (`case-timer2`, `case-timer6`, with timer 6's U2 alone and U0 unarmed
  before the whole pass): T6's tolerance is met with 250 counts (unit 134); T8m showed that
  `ERR_TYPE` loads with the timer masked and that a masked error leaves no `STAT_ILAT` latch, but
  `PER` 1 latches it as soon as `STAT_IMSK` unmasks the running timer: the `PER` error comes
  again at each rollover (Table 21-10), which the hardware-true timer rules now model
  ([timer.md](timer.md)). U0's `TMR6_CNT` `0x216` in the whole pass is the count timer 6 held
  from the U2 run before it on the same boot; after a power-on it read 1, as emu-xy does.
- **Core timer** (`case-coretimer`, with K0 unarmed and K3 alone): as emu-xy under the default.
- **Single-bit masks** (`mask-bits`): each of tier 2's unexplained bits is storage kept alone, so
  the six registers' kept bits are now write masks (above).
- **The boot stage** (`stage-bootloader`, at waffle-boot's held mode, both chips): every word that
  still differs is there before waffle-boot runs, as its source writes none of them: `RCU0_STAT`
  bit 13 (both chips; Table 35-16, pp. 1866-1867, does not list it), `CGU0` +`0x014` `0x7600`,
  `PADS0_PCFG0` 1 and the core word at `0x1FC09000` (1) are reset values or the ROM's or the
  factory first stage's; `DMC0_STAT` the DDR controller's state after the first stage set it up;
  `L1DM_DSTAT` `0x20000` (both chips) with the slave's fault address `0xC` a fault recorded before
  the held mode; the port and PINT words the boards' pins. None is modelled from this alone: a
  reset value cannot be told from the first stage's write without a read before any stage. The
  slave's `RCU0` +`0x24` read `0x2201` (its `RCU0_STAT`, read just before) where the master read
  `SVECT0`: read again on 2026-12-21 (below), it reads the RCU's previous read.

The counts, each pass under both settings (the timer cases reference-compatible with
`gp_timer_hardware`, as `case-timer`):

| Pass | Rows | Differences, reference-compatible | Differences, hardware-true |
| --- | --- | --- | --- |
| mask tier 2 (after the new write masks) | 476 | 25 | 24 |
| mask-bits | 764 | 0 | 0 |
| case-timer2 (timed) | 3 cases | 0 | 0 |
| case-timer6 (timed) | 5 cases | 1 known | 1 known |
| case-timer6 U2, U0 unarmed | 1 case each | 0 | 0 |
| case-coretimer (timed) | 5 cases | 5 known (`IMASK`) | 0 |
| case-coretimer K3, K0 unarmed | 1 case each | 1 known each (`IMASK`) | 0 |
| stage-bootloader, master | 173 | 27 | 12 |
| stage-bootloader, slave | 106 | 10 | 8 |

## The unit records of 2026-12-21

Two case passes ran on a unit on 2026-12-21 with waffle-boot 0.9.66 and test OS `b11e9a21`
(fixtures `unit-master-p2-case-mdma0*.tsv` and `unit-master-p2-case-sec*.tsv` in
`crates/cli/tests/hw_sweep/`; the README's "MDMA0 memory to memory" and "SEC latching"), and the
slave's `RCU0` words were read one at a time. Three hardware-true keys came of them, on by
default, each off under `hardware_true = false` ([board.md](../board.md), "Strict behaviours"):

| Behaviour | The unit | The manual | The reference boot emulator | Key | Default |
| --- | --- | --- | --- | --- | --- |
| `SEC0_RAISE` with `SCTL.SEN` clear; a level source's input | S1: pends, `RAISE` reads back `0x12`; S4: a level source re-pends while timer 7's latch is set, `SEN` set with the input asserted pends it (edge too) | `SEN` gates the input signal only (Table 8-26); `RAISE` R/W (Table 8-25); level and edge (Table 21-2) | dropped; `RAISE` reads 0; no inputs | `sec_hardware` | `true` |
| MDMA0 (DMA16/17): order, rate, stop, errors, `FIFOFILL`, the source's data request | either enabled first; 2724 SCLK0 for 256 words (M1), 5141 for 511 (M5); a stop keeps what moved (M6); `ERRC` 0 and 2 (M9, M10); `SSTAT54` pending at the destination's enable | the errors (Table 19-30, p. 775); the start-up and stop rules (pp. 768-769, 773-774); the rate not given | the source completes alone, 4000 core cycles a stream, no errors | `mdma0_hardware` | `true` |
| `RCU0` +`0x24` on the slave | the previous 32-bit read of the RCU (`+0x20`, `+0x00`, `+0x04`, `+0x08`, each read just before) | `SVECT1` (Table 35-16): the BF70x has one core | `SVECT0` | `rcu_hardware` | `true` |

The MDMA0 rate rests on two timed points (M1 and M5) and is a straight line through them, less
the routine's poll: 348 core cycles plus 39.5 a destination element. The untimed cases (M2 to M4,
the stop in M6) land within 6 % of it; nothing measured says how it scales with the element size
beyond those two (4-byte and 8-byte words). M7 and M8 (descriptor list and array) were refused
on the unit by the routine's guard (the destination's own fetch advanced its `DSCPTR_CUR`); the
guard now bounds a running channel's pointer to the descriptor block, and they ran on 2026-12-22
(below). The `RCU0` echo was seen on the slave only, in one order of reads; the
master's passes read `+0x20` just before `+0x24`, where both readings agree.

What the keys change elsewhere (2026-12-21): the reference replay (`hold_ui3/orig`,
`boot_real5/spliced`, `boot_real5/init_orig`) runs reference-compatible and reports 0 model
bugs, its output as before; the factory chain on the timed tier (`timed_factory_boot`) reaches
the same OS starts and screens as before at all three quanta. The counts, each pass under both
settings (`--dma-stat-hardware` and `--gp-timer-hardware` with the reference-compatible ones, so
that only the new keys show):

| Pass | Differences before (tree `4269bed`) | Hardware-true | Reference-compatible |
| --- | --- | --- | --- |
| case-mdma0 | 44 | 29 known (M7, M8: not run on the unit) | 44 known |
| case-mdma0 M1 alone | 3 | 1 known (`FIFOFILL` 3 against 7) | 3 known |
| case-sec | 6 | 0 | 6 known |
| case-sec S1 alone | 2 | 0 | 2 known |
| unarmed M0, S0 before and after | 0 | 0 | 0 |
| stage-bootloader, slave | 8 | 8 known (`+0x24` now `RCU0_STAT`'s bit 13 only) | 10 known |

## The unit record of 2026-12-22

MDMA0's M7 and M8 ran on a unit on 2026-12-22 with the routine whose guard lets the running
channel's fetched pointer through (`33d5dc0a232088ca`), test OS `b11e9a21` started by ram-boot
(waffle-boot 0.9.67 on the unit; the cases do not run on it). Fixture
`unit-master-p2-case-mdma0-m78.tsv`: both cases `done`, all 46 restore rows `held`, every `exact`
row as the manual predicts (the descriptors' `CFG` loaded, `DSCPTR_CUR` past the set, the array's
`ADDRSTART` and the words copied; the README's "MDMA0 memory to memory"). emu-xy's descriptor
fetch under `mdma0_hardware` agrees on every row: 0 differences (tree `f3082d8`); the
reference-compatible setting, which fetches no descriptor, 12 known. No model change came of it.

## The slave's audio interrupt lines (2026-12-24)

One more hardware-true key, from the slave's read pass of 2026-12-19 and, for PA15, a unit run of
2026-12-24.
`irq_idle_high` had been there since before, off by default; it is on by default now and off
under `hardware_true = false` ([board.md](../board.md), "Strict behaviours").

| Behaviour | The unit | The reference boot emulator | Key | Default |
| --- | --- | --- | --- | --- |
| the slave's audio interrupt inputs, active low, at rest | PB4 (codec) and PC14 (headphone DAC) high; PA15 (class-D amplifier) low with the amplifier's enable, PA11, low, and still low with it raised; high at once when the amplifier's `0x2011` is written with 5; low again, some seconds late, with PA11, which resets the register to 1 | every input low (no audio chips) | `irq_idle_high` | `true`: PB4 and PC14 high; PA15 high while the amplifier's `0x2011` has bits 0 and 2 set and no status is pending, low otherwise; PA11 low resets the amplifier |

All three are measured ([gpio.md](gpio.md), "The slave's audio interrupt lines", has PA15's steps).
Inferred: which of `0x2011`'s bits 0 and 2 does what (values 0 and 4 were not tried), and the
software reset and the pending status in the model ([twi.md](twi.md), "The class-D amplifier"). The
same run gave the amplifier's id, `0x42`, and the facts of TWI0 listed in [twi.md](twi.md).

What the key changes (each chain with the key on against off, 20 s of guest time with a key press
and PLAY; measured with PA15 high whenever PA11 was, and with the amplifier driving PA15 the
factory chain runs the same, to the instruction, on both tiers):

- **The factory chain, translator and timed tier:** the same main screen at 6, 9, 13 and 17 s
  and the same sounds, each sample for sample, moved in time: by 20 samples (the start-up sound)
  and 44 (the rest) on the translator, 10 and 630 (14 ms) on the timed tier, because the OS
  reaches its main screen up to 80 ms sooner. The OS's log on the card is the same text but for
  its times and the codec's interrupt lines: 8,054 in the first 13 s with the key off, none with
  it on (the log is then 10 KB, not 428 KB). On the timed tier the slave's PINT1 handler runs
  1,750 times a second with the key off and never with it on, PINT2's 1,000 times a second and
  twice in all, and the slave reads 145,102 bytes from the audio chips over TWI0, and 48.
- **waffle-boot 0.9.66 with the factory OS, timed tier:** the same screens and the same 22 clicks
  after PLAY, the first 13 sample for sample. The 14th comes one audio block (64 samples) later
  than with the key off and the ones after it are on the old grid again, but no longer the same
  samples (the same level; what a click sounds like in detail depends on the blocks before it).
  The clicks land on whole blocks, 343 to 346 apart, so where one falls moves with the start
  of the sequence against the block clock, and the key moves that by 780 samples. Shifting PLAY
  by 1 to 14 ms with the key off did not bring such a click about.
- **waffle-boot with its test OS:** nothing but the state hashes: it uses none of the three
  interrupts.
- **Host work** (`/usr/bin/time -l`, 30 s of guest time less 10 s, the median of three pairs): a
  third fewer host instructions on the timed tier (idle 103.5 to 68.2 thousand million, playing
  108.0 to 73.5) and 38 % fewer on the translator (84.9 to 52.1, 87.1 to 54.5). The slave's load
  falls from 24 % to 12 % on the translator and from 51 % to 22 % on the timed tier, playing or
  not; the master's stays.
- **The reference replay** does not change: it runs reference-compatible and drives its own
  inputs.
- **The hardware sweep:** nothing new differs from the unit.

| Pass | Rows | Differences, reference-compatible | Differences, hardware-true |
| --- | --- | --- | --- |
| slave read | 1,530 | 27 | 15 (16 before: port C's `DATA` matches) |
| stage-bootloader, slave | 106 | 10 | 7 (8 before: port C's `DATA`) |

The six PINT words of the slave read pass still differ, now without PB4's and PC14's bits.

## The check

`crates/cli/tests/hw_sweep.rs` checks:

- each pass's fixture is whole and masked (the case pass's is whole: every case done, every
  register put back, only the registers the routine may touch);
- the fault table agrees with the read and dense fixtures, each constant with the dense
  fixture and each reset value with the read fixture;
- with the images the unit ran and the Blackfin toolchain, emu-xy's own pass of each kind
  differs from that pass's fixture only where its known list says why (`known.tsv` for the
  read pass, `known-PASS.tsv` for the others), with the default (every hardware-true rule) and
  again with the reference's readings (`--reference-compatible`), each against the list's
  entries for its setting.

A new unit pass is applied as follows:

1. Mask it with `sweep.py mask --compact` and replace the fixture.
2. Regenerate the tables: `read-faults` from the read and dense fixtures, and `reset-values`
   against an emulator pass made with `sweep.py emu --no-presets` (with the presets on, every
   preset would read as written). Check `constants.tsv` and `addr_errors.tsv` by hand.
3. Update the pass's known list until the test passes.
