# The hardware register sweep

A routine that reads every system and core MMR address of the BF703 a fixed number of times and
records what each read did, run the same way in emu-xy and (later) on an OP-XY, with a tool that
compares the two record files register by register. What the unit gives back is the reference
for the emulator's device models: values at a known point of the boot, which addresses fault, which
hold storage nobody models, which move by themselves.

Only the emulator side exists. Nothing here has been run on a unit, and nothing here talks to one.

- `hrm_registers.tsv`: the BF70x system registers (3000 addresses in 77 instances) with their
  widths, made from the hardware reference's Appendix A by `hrm_extract.py`. Facts only: the
  address, width, where the width came from, instance and name.
- `reads.tsv`: the addresses the read pass does not read plainly, each with its reason: `skip`
  (a read changes something: FIFOs, read-to-clear registers, the OTP and the flash), `labelled`
  (for a later pass of its own), `masked` (read, but the value is not written to the record file)
  and `live` (a counter: compared by class, not value).
- `writes.tsv`: the write table, deny by default, for the mask pass that has not been written.
  Each block the boot chain or the unit's links depend on is denied with its reason; tier 1 allows
  the master's idle timers, CRC units and DMA channels.
- `sweep.S`: the read routine, `uint32_t f(uint32_t arg)`, loaded and run by waffle-boot's test
  OS monitor at `0x89F00000`.
- `sweep.py`: builds the routine and its plan, runs the read pass in emu-xy, writes the record
  file, compares two record files and checks a write list against the table.
- `known.tsv`: the differences between the unit and emu-xy that are understood. Empty.
- `test_sweep.py`: tests of `sweep.py` on small made-up files.

## The read pass

The plan (`sweep.py plan`) has every address of every page a register of `hrm_registers.tsv`
is on, word by word with the registers at their own widths, then one word of each 4 KiB page of
the system MMR space no register is on (from `0x20000000` to `0x20400000`), one word every 1 MiB
from there to `0x30000000`, and every word of the core MMR pages `0x1FC00000`, `0x1FC01000`,
`0x1FC02000`, `0x1FC03000` and `0x1FC0A000` with one word of each other core page. On the master
that is 113958 probes in 148 blocks; `skip` and `labelled` addresses are left out of what the
routine is given.

The routine reads each address twice (so a register that moves on its own shows), with its own
exception handler in place of the OS's for the probe loads only: an exception at a probe records
its cause and steps past the load; any other exception goes to the OS's handler as before. It
refuses the OTP controller's page, the flash window (`0x40000000` to `0x4FFFFFFF`) and the
`skip` rows of `reads.tsv` itself, whatever the plan says, and refuses to start at all when a
bus error would reset the unit (the SEC's fault-reset armed for source 7). With `--watch-hwerr` it
also watches the SEC's source 7, the core's hardware error, by writing `SEC0_SCTL7` and `SSTAT7`
(both put back); emu-xy does not model `SSTAT`, so leave it off there.

One `RUN` of the monitor covers one block; the routine adds run-length records (address, count,
status, cause, both values) to a results area at `0x89F10000` that the host reads back.

## Build

Needs the Blackfin+ GNU binutils (`bfin-elf-as`, `-ld`, `-objcopy`, `-nm`). Set `BFIN_GNU_BIN` to
their directory.

```bash
python3 -I tools/hw-sweep/sweep.py build       # build/sweep.bin
python3 -I tools/hw-sweep/sweep.py selftest    # checks every record of a small plan
```

`selftest` runs the routine in `emu-xy cost call` (one core with the bootloader's devices, no
OS) on words of known values, a misaligned read, an OTP address, halfwords and a byte, and
fails on any record that is not the one expected.

## In emu-xy

```bash
export EMU_XY=target/release/emu-xy             # else cargo run
python3 -I tools/hw-sweep/sweep.py emu --bootloader waffle-boot.ldr --testos waffle-test-mon.ldr
```

`waffle-boot.ldr` is a waffle-boot release's image and `waffle-test-mon.ldr` the test OS with its
monitor (waffle-boot's `build/bf703-testos/`). The board is emu-xy's own first stage with
`waffle-boot.ldr` in flash and a USB host. By default (`--start ram-boot`) the test OS is started
as at the unit: a key held at power-on, the boot menu's Settings, Developer mode on, Developer
menu, Host link without hold, then the host link's `RAM_OPEN`, `RAM_DATA` and `RAM_END` and
`RUN` 07, which starts it from RAM. `--start os` boots it as the card's OS instead, which is
quicker to reach and gives the same records.

The input script sends every monitor request at a fixed guest time: the routine and the plan
(`LOAD`), one `RUN` a block, then `READ`s of the results area. The run's `cdc.log` holds the
replies; its `mmr_master.tsv` (the board's `[io] mmr_audit`) says what served each address.
About a minute with the translator; `--interp` takes far longer.

The record file is `build/emu-master-p2-read.tsv`. Two runs of the same images and emu-xy commit
give the same file, byte for byte.

## The record file

```
# hw-sweep 1
# side emu
# core master
# point p2-monitor
# pass read
# probe 9a89e456d71e7a5d v1
# chain first-stage=emu-xy waffle-boot=26095a4cf158517e testos=b11e9a21b2a5a599 start=ram-boot
# emu-xy 8c2c0cb82f
addr	width	step	result	value	class
1fc00004	32	r	ok	0000020f	emu=core
```

`probe` is the routine's SHA-256 prefix and the plan's version; `chain` the images'. `result` is
`ok`, `excNN` (the exception's cause, hex), `hwerr`, `ivhw`, `refused`, `masked`, `skipped` or
`hang` (the block's run never returned). `value` is the first read in hex at the access width,
or `-`. `class` is `-` or a comma-separated list: `live`, `second=V` (the second read, when it
differed), `expect=live`, `reason=skip|labelled|masked`, and on the emulator's side how it
answered the read: `emu=device:NAME` (a device model gave the value), `emu=storage:NAME` (the
device claims the address but the read came from plain storage), `emu=unmapped` (no device:
storage under the default policy) or `emu=core`.

The first run gave, on the master: 113958 rows; 102792 ok, 2051 masked, 9115 skipped; served by a
device model 339, by a device's storage 24504, unmapped 79908, inside the core 92. No read
faulted: under the default policy an address no device claims reads back storage.

## Compare

```bash
python3 -I tools/hw-sweep/sweep.py compare UNIT.tsv EMU.tsv --known tools/hw-sweep/known.tsv
```

writes a Markdown report: each difference with its kind (`missing`, `coverage`, `fault`, `live`,
`reset value`, `chain value`, `value`) and the differing bits, grouped by instance. Each row of
`known.tsv` (address, width, kind, the bits it covers or `*`, reason, what would remove it)
covers one understood difference. The exit status is 1 when a difference is on no row, or a row
covers no difference (a fix that has landed: take the row out).

```bash
python3 -I tools/hw-sweep/sweep.py check-writes LIST [--core master]
```

checks an address list (`addr [width]` lines) against `writes.tsv`, for the mask pass to come:
it exits 1 when any address is not allowed.

```bash
python3 -I tools/hw-sweep/test_sweep.py
```

## The register list

```bash
python3 -I tools/hw-sweep/hrm_extract.py HRM.txt --out tools/hw-sweep/hrm_registers.tsv
```

`HRM.txt` is a plain-text copy of the ADSP-BF70x hardware reference (not in the repository).
Widths come from each register's diagram in its chapter (`figure`); 3 have none and take the
address's alignment (`align`).

## On a unit: not yet run

None of this has been done, and the unit side of `sweep.py` is not written. A first session would
be, with the owner at the unit:

1. Start the test OS from RAM: `hostlink.py ram-boot waffle-test-mon.ldr` (waffle-boot's tools;
   Developer mode on, Host link without hold). Nothing is written to the unit; switching it off and
   on brings back its normal start.
2. `PING` the monitor; `READ` `SEC0_FCTL` (`0x20004010`) and `SEC0_SCTL7` (`0x20004838`) and stop
   if a bus error would reset the unit (the routine checks this too).
3. `LOAD` `build/sweep.bin` and `build/plan-master.bin` (the same requests `sweep.py` sends in
   emu-xy), then `RUN` block 0, a single core page, and `READ` its records. Compare them with the
   emulator's by hand.
4. `RUN` the remaining blocks one at a time, reading the results after each, so a block that
   resets or hangs the unit is known. A hang is written `hang` in the record file and that block
   is not run again until it is split.
5. Write `unit-master-p2-read.tsv` in the format above and run `compare` against the emulator's
   record file from the same images. Fill `known.tsv` from the report.

The slave core, the second measurement point (before the OS starts), the labelled pass and the
mask pass (`writes.tsv`) come after that, each its own session.
