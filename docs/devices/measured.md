# What a unit's master showed of its MMRs (`bus::measured`)

**Source:** a unit, not the manual. The hardware sweep (`tools/hw-sweep/`) read every system
MMR page and the core MMR pages of a unit's master core at the test OS's monitor, after the
chain the fixtures' headers name (the factory first stage, waffle-boot 0.9.66, the test OS
started from RAM). Four passes ran on the same unit; their masked record files are the fixtures
in `crates/cli/tests/hw_sweep/`:

| Pass | Fixture | What it read |
| --- | --- | --- |
| read | `unit-master-p2-read.tsv` | every word of each page a register is on, one word of every other page |
| dense | `unit-master-p2-dense.tsv` | every word of the 250 pages whose one word read a value |
| fault-status | `unit-master-p2-fault-status.tsv` | the status registers before and after one refused read, ten cases |
| mask | `unit-master-p2-mask.tsv` | the bits TIMER0's and six DMA channels' registers keep |

The tables below are made from them and compiled into the bus crate (`crates/bus/src/
measured/`). Everything here applies to the **master only**, on the OS board, and is on by
default. The slave has not been measured, and keeps today's behaviour. A second read pass on the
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
- **Status.** The core's `DSTAT` and the fault address are left as they are: the pass recorded
  only `EXCAUSE`. On the unit, the peripheral's own address-error status is also set (for
  example `TRU0_STAT` and `TRU0_ERRADDR` after the pass's read of a TRU hole); the model does
  not set it.
- **Addresses the pass did not read**: OTP, the skipped and masked ranges of
  `tools/hw-sweep/reads.tsv`, and anything past `0x30000000`. They keep today's behaviour.

Neither real firmware chain took the exception in a 30 s run (the factory flash with the OS and
its content, and waffle-boot 0.9.66 with the OS): every output was byte-identical with the
model on and off.

`[os] read_faults = false` turns it off: those reads return the backing store again, as before
the measurement.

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
fixes and the unit showed: 176 words.

- the ROM table's eleven entries (ARM IHI 0031, ADIv5, which HRM ch. 37 names);
- each component's `DEVID` and `DEVTYPE` (`+FC8`, `+FCC`) and peripheral and component
  identification registers (`+FD0` to `+FFC`), and those of the SCB's interconnect page at
  `0x20201000` (ARM part 0x301);
- the core's `DSPID` at `0x1FC05000`: `0xE5050000`, COMPANY 0xE5 (Analog Devices), MAJOR 5
  (Blackfin+), COREID 0 (the master), as the PRM's DSPID figure gives (Figure 9-1, Table 9-7).

A master read of one gets its value before any device sees it, at any width; a write changes
nothing a read sees. `crates/cli/tests/hw_sweep.rs` checks each value against the dense fixture.
The other readable words of these pages are left as storage and listed in
`tools/hw-sweep/known-dense.tsv` with what each probably is: the lock, claim and authentication
registers change with what is written to them, the control registers read their reset values
but are read/write, the integration registers read input levels, and some words have no
documentation at all (the core debug component's, a word of core page `0x1FC09000`, a word in
three SCB pages).

`[os] id_registers = false` turns them off: those reads return the backing store again.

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

`[os] reset_values = false` leaves them at 0 from power-on, as before.

## The check

`crates/cli/tests/hw_sweep.rs` has three tests:

- the fixture is whole and masked;
- both tables agree with the fixture;
- with the images the unit ran and the Blackfin toolchain, emu-xy's own read pass differs from
  the fixture only where `known.tsv` says why.

A new unit pass is applied as follows:

1. Mask it with `sweep.py mask` and replace the fixture.
2. Regenerate both tables: `read-faults`, and `reset-values` against an emulator pass made
   with `sweep.py emu --no-presets` (with the presets on, every preset would read as written).
3. Update `known.tsv` until the test passes.
