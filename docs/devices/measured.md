# What a unit's master showed of its MMRs (`bus::measured`)

**Source:** a unit, not the manual. The hardware read pass (`tools/hw-sweep/`) read every
system MMR page and the core MMR pages of a unit's master core at the test OS's monitor, after
the chain the fixture's header names (the factory first stage, waffle-boot, the test OS started
from RAM). The masked record file is the fixture `crates/cli/tests/hw_sweep/
unit-master-p2-read.tsv`. Two tables are made from it by `tools/hw-sweep/sweep.py` and compiled
into the bus crate (`crates/bus/src/measured/`); neither is edited by hand.

Both apply to the **master only**, on the OS board, and both are on by default. The slave has
not been measured, and keeps today's behaviour.

## Reads that fault (`read_faults.tsv`, `[os] read_faults`)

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

`sweep.py read-faults` turns the faulting words into byte ranges, 526 of them. The bus parses
them once per process into a page table (`bus::ReadFaults`): per 4 KiB page, none, all, or a
bitmap of its words. A master read in a faulting word fails with `BusFault::ReadRefused`
before any device sees it, and the core raises 0x2E ([faults.md](faults.md)). The check is
two indexed loads with no allocation. A 30 s OS run took the same time with it on and off,
within 1 %.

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
