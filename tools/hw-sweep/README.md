# The hardware register sweep

A routine that reads every system and core MMR address of the BF703 a fixed number of times and
records what each read did, run the same way in emu-xy and (later) on an OP-XY, with a tool that
compares the two record files register by register. What the unit gives back is the reference
for the emulator's device models: values at a known point of the boot, which addresses fault, which
hold storage nobody models, which move by themselves.

Both sides have run. The first unit pass (a unit's master at the test OS's monitor, 2026-12-18)
is the fixture `crates/cli/tests/hw_sweep/unit-master-p2-read.tsv`, masked by `reads.tsv`; emu-xy
takes its faulting reads and its reset values from it (`docs/devices/measured.md`), and
`crates/cli/tests/hw_sweep.rs` checks emu-xy's own pass against it.

- `hrm_registers.tsv`: the BF70x system registers (3000 addresses in 77 instances) with their
  widths and reset values, made from the hardware reference's Appendix A by `hrm_extract.py`.
  Facts only: the address, width, where the width came from, instance, name and reset value.
- `reads.tsv`: the addresses the read pass does not read plainly, each with its reason: `skip`
  (a read changes something: FIFOs, read-to-clear registers, the OTP and the flash), `labelled`
  (for a later pass of its own), `masked` (read, but the value is not written to the record file)
  and `live` (a counter: compared by class, not value).
- `writes.tsv`: the write table, deny by default, for the mask pass that has not been written.
  Each block the boot chain or the unit's links depend on is denied with its reason; tier 1 allows
  the master's idle timers, CRC units and DMA channels.
- `sweep.S`: the read routine, `uint32_t f(uint32_t arg)`, loaded and run by waffle-boot's test
  OS monitor at `0x89F00000`.
- `sweep.py`: builds the routine and its plan, runs the read pass in emu-xy, drives a session on
  a unit (or in emu-xy) request by request, writes the record file, compares two record files and
  checks a write list against the table.
- `known.tsv`: the differences between the fixture and emu-xy's pass, each with why it differs
  (or "not yet explained" and what it would take) and what would remove it.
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
as at the unit: a key held at power-on, then the number keys (sound keys 1 to 8) 2 Settings,
1 Developer mode on, 8 back, 3 Developer menu, 4 Host link without hold, then the host link's
`HELLO`, `APPROVE`, `RAM_OPEN`, `RAM_DATA` and `RAM_END` and `RUN` 07, which starts it from RAM.
`--start os` boots it as the card's OS instead, which is quicker to reach and gives the same
records.

The number keys choose a menu item by its digit in every waffle-boot release; M1 to M4 did too up
to 0.9.59, but from 0.9.60 the menu's view takes them as its tabs (M2 opens Install, M4 System),
so the script does not use them. It works with 0.9.59 and 0.9.66. The keys and the host link calls
are sent at fixed times, so after the run the script reads the bootloader's replies in `cdc.log`:
if `APPROVE` did not answer "approved, no hold" or a call was refused, it stops with that reason
(`the ram-boot did not start the test OS: ...`) instead of reading an empty results area. To see
where the keys went, add `screenshots = "8300ms 8800ms 9300ms 9800ms 10300ms"` to the run's
`[io]` table in `build/emu-run/board.toml` and run `emu-xy run` on it with `script.txt`.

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
covers understood differences: the address is one word (`20000000`), every word of a range
(`20000000-2000003c`) or every `s` bytes of one (`2004d07c-2004dffc/80`). The exit status is 1
when a difference is on no row, or a row covers no difference (a fix that has landed: take the
row out).

```bash
python3 -I tools/hw-sweep/sweep.py mask UNIT.tsv --out FIXTURE.tsv
python3 -I tools/hw-sweep/sweep.py read-faults FIXTURE.tsv --out crates/bus/src/measured/read_faults.tsv
python3 -I tools/hw-sweep/sweep.py emu --no-presets ... --out EMU-NP.tsv
python3 -I tools/hw-sweep/sweep.py reset-values FIXTURE.tsv EMU-NP.tsv \
    --out crates/bus/src/measured/reset_values.tsv
```

`mask` applies `reads.tsv` to a unit's record file as a pass would today, for a file whose
values must not be committed as they are (the header gets `# masked reads.tsv <sha>`).
`read-faults` and `reset-values` make emu-xy's two measured tables from the fixture
(`docs/devices/measured.md`): `reset-values` needs an emulator pass with the presets off.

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
address's alignment (`align`). Reset values come from Appendix A's reset value column, which the
text has apart from its addresses but in the same order: the extraction pairs them in order and
refuses when the counts differ.

## The session driver

`sweep.py unit` and `sweep.py emu-session` run the read pass with one driver that sends a monitor
request and waits for its reply before the next:

1. `PING`: the answer must be the monitor's `MON1`.
2. `LAST`, read without clearing: the note of a routine that never returned, if there is one.
3. The pre-flight reads: `SEC0_FCTL` (`0x20004010`) and `SEC0_SCTL7` (`0x20004838`). If a bus
   error would reset the unit (`FCTL.EN` and `FCTL.SREN` with `SCTL7.FEN`) the session stops
   before anything is loaded. `--allow-fault-reset` goes on past this check; the routine still
   makes its own and refuses to run, so the session then stops at block 0 with that answer.
4. `LOAD` of the routine and the plan.
5. Per block: `RUN` (the block's index as its argument, under the monitor's 2 s watchdog), `READ`
   of the results header, `READ`s of the block's records; the records are checked (they end with
   the block's marker and cover its probes), appended to the session's `records.tsv` and the
   block logged done in `session.json`, both written to disk, before the next block's `RUN`.

Each wait has a time limit (3 s, `RUN` its watchdog's time and 3 s more). The rules are in the
code, not only here:

- Only `PING`, `READ`, `LOAD`, `RUN` and `LAST` are ever sent: never `WRITE`, `CALL` or `BUS`.
  `LOAD` goes only to the routine's and the plan's place, `READ` only to the two SEC registers
  and the results area, `RUN` only to the routine, and `LAST` never clears the note. No request
  writes a register (other than what the routine itself does), the flash or the OTP. **One write
  remains, and it is on the eMMC**: the monitor's `RUN` itself writes a 12-byte note,
  `/yaffs2/wb_run_note.bin`, on the internal drive (the yaffs2 volume on the eMMC) before it calls
  the routine, and deletes it when the routine returns (waffle-boot's `src/testos/readouts.c`,
  `mon_run`). The design accepted it; the monitor offers no `RUN` without it.
- One block per `RUN`. A block that does not answer stops the session: it says which block and
  which addresses, that the power switch is the way back, and logs the block `hung`.
- `PING`, `READ` and `LAST` (never clearing) change nothing in the unit, so on a missing answer
  or a damaged frame they are sent again, 3 tries in all. The input is drained before each
  retry; after a retried request answers, a `PING` (a `LAST` if the answer was `MON1`) must come
  back next, with at most one late copy of the retried request's answer per failed try thrown
  away before it, or the session stops: replies are paired with requests by order, so this
  keeps them in step (the reasoning is at `Session.req`). Each retry is a `retry` event in
  `session.json`, and the block's line says how many requests were repeated. `LOAD` and `RUN`
  are never repeated; a `RUN` with no answer is a hung block as above.
- A damaged frame or a missing answer after those tries stops the session too; the block it
  happened in is logged `failed`.
- The record file is written when every block is `done` or `hung`; hung blocks' rows are
  `hang`.

The session's directory (`--session`, default `build/unit-session`) keeps `session.json` and
`records.tsv`. Starting again where a session exists is refused unless one of:

- `--resume`: carry on after the last block the session ran. Blocks logged `hung` are not run
  again; `failed` ones are. A block an earlier session left running is `hung` if the monitor's
  note names it, else `failed`. The exception: when the last block run was answered but its
  records were not read back, and the monitor holds no note, the results area is checked first
  (its magic, version, block number, the run's return value and the record count the log
  expects); if it still holds that block's records they are read back and the block is not run
  again. Otherwise it is run again.
- `--skip-hung`: the pass again from the start, leaving out the blocks logged `hung`. The old log
  and records are kept as `session-N.json` and `records-N.tsv`.

`--first-block-only` runs block 0 alone, prints its rows that differ from the emulator's record
file (`--emu-records`, default `build/emu-master-p2-read.tsv`), writes all of them side by side
to `block-0.txt` in the session's directory and stops; `--resume` carries on from block 1.

`--dry-run` prints every frame the session would send, in hex, and opens no device. The answers
then come from a stand-in monitor, so the number of `READ`s after each `RUN` is its, not a unit's.

### In emu-xy

```bash
python3 -I tools/hw-sweep/sweep.py emu-session --bootloader waffle-boot.ldr \
    --testos waffle-test-mon.ldr
```

emu-xy has no live channel to its USB serial port (the CDC host bridge writes to an in-memory
pipe; nothing outside the process can reach it), so the session is replayed. The driver is run
against the stand-in monitor to get the requests it would send; emu-xy runs them open loop
through the input script (the same ram-boot path as `emu`); then the driver is run again against
that run's `cdc.log`, each request checked against the one the run sent at that place and each
reply taken from the run. How many records are read after a `RUN` depends on its answer, so the
first emulator run gives each block's count and a second run sends exactly the driver's requests.
About two minutes. The record file (`build/emu-master-p2-session.tsv`) is byte for byte the one
`emu` writes from the same images.

## On a unit

`sweep.py unit` reaches the unit through waffle-boot's `tools/testos_mon.py` (its port handling
and its frames): set `WAFFLE_BOOT_DIR` to a waffle-boot checkout, or `TESTOS_MON` to that file.
The port is `--port`, else `TESTOS_PORT`, else the first `/dev/cu.usbmodem*`. It also needs
`BFIN_GNU_BIN` (it builds the routine and plan as `emu` does).

The first session, with the owner at the unit (run on 2026-12-18 with waffle-boot 0.9.66):

0. Before the unit: `export WAFFLE_BOOT_DIR=... BFIN_GNU_BIN=...`, and `sweep.py emu` with the
   same `waffle-boot.ldr` (the release on the unit) and `waffle-test-mon.ldr`, for the
   emulator's record file.
1. Connect the unit by USB. Hold com, or press and hold the white knob (knob 4), while switching
   it on, and let go when `Loading boot menu...` shows under the logo; the menu opens a few
   seconds later on its Boot tab. The steps below use the number keys, sound keys 1 to 8, as the
   emulator's script does (waffle-boot 0.9.66's wiki, "Boot Menu", "Keys"). Not M1 to M4: from
   0.9.60 they switch the tabs. Shift or tempo shows each row's digit in place of its icon.
   1. 2: the Settings tab. Read the Developer mode row first: if it says On already, skip the
      next press, since 1 switches it and would turn it off.
   2. 1: Developer mode On (saved in the running slot's settings, as any key on the unit saves
      it).
   3. 8: back to the Boot tab, which now lists Developer menu.
   4. 3: the Developer screen.
   5. 4: Host link without hold On. It is not saved: every start begins with it off. Settings'
      Host link row says `On, no hold` in red while it is on.

   With the knobs instead (the wiki's way): M3 for Settings, knob 1 to Developer mode, knob 2
   clockwise (or a knob click) to switch it on, M1 for Boot, knob 1 to Developer menu and a knob
   click, knob 1 to Host link without hold and a knob click or knob 2 clockwise.
2. `python3 -I $WAFFLE_BOOT_DIR/tools/hostlink.py approve`: it prints `approved, no hold` at once,
   and the unit shows no screen. `ram-boot` does not ask for the approval itself; without this
   step it stops with `hostlink: call 0x21: not approved: hold 1 on the unit`. The session lasts
   until the unit restarts, so the next command needs no second approval. (A computer that holds
   the unit's trusted key gets a trusted session instead with `--key` or `WB_HOST_KEY` in the
   environment, and needs neither Host link without hold nor this step.)
3. `python3 -I $WAFFLE_BOOT_DIR/tools/hostlink.py ram-boot waffle-test-mon.ldr`: it prints
   `388388 bytes in RAM, sha256 ...: checked`, `job N: queued` or `running`, then the job's
   lines, `to the second processor` with its percent and at the end `starting`. The boot menu's
   port goes away, and a few seconds later the test OS draws its own screen: the older boot menu's
   style, `Main Menu` with `waffle-boot v0.9.57` at the bottom right (the version the test OS was
   built from), as in emu-xy. The tool then returns status 1, because it stops on `starting`
   before the job says done: that is the success, not a failure. A refusal prints `the unit
   refused the image: ...`, a failed start a job line with the reason, and the boot menu comes
   back. The ram-boot writes nothing to the unit; switching it off and on brings
   back its normal start. (Each `RUN` later writes and deletes the monitor's run note, above.)
4. `python3 -I tools/hw-sweep/sweep.py unit --dry-run --first-block-only` (no device opened):
   check the frames look right.
5. `python3 -I tools/hw-sweep/sweep.py unit --first-block-only --bootloader waffle-boot.ldr --testos
   waffle-test-mon.ldr`. Expect `pre-flight: ... a bus error would not reset the unit`, then
   `block 0 page 20000000 ... records`, then block 0's rows that differ from the emulator's and
   `stopped after block 0`. If it stops at the pre-flight check, nothing was run: stop there.
6. Look at `build/unit-session/block-0.txt` by hand against the emulator's values.
7. `python3 -I tools/hw-sweep/sweep.py unit --resume ...` (the same options): the remaining 147
   blocks, one line each.
8. If it says `BLOCK N DID NOT ANSWER`: the unit is stuck. Switch it off with the power switch and
   on again, do steps 1 to 3 again, and run step 7 again: `--resume` reads the run note the hang
   left (without clearing it; the next `RUN` replaces it), carries on after the hung block, which
   stays `hung` (its rows `hang` in the record file) until the plan splits it.
9. When every block is done or hung it writes `build/unit-master-p2-read.tsv`. It holds values
   that identify the unit until masked: `sweep.py mask` it into the fixture (check `reads.tsv`
   first), then `sweep.py compare FIXTURE build/emu-master-p2-read.tsv --known
   tools/hw-sweep/known.tsv` and fill `known.tsv` from the report.

The slave core, the second measurement point (before the OS starts), the labelled pass and the
mask pass (`writes.tsv`) come after that, each its own session.

## What was tested against what

- `test_sweep.py` drives the real driver against `FakeMonitor`, an in-process stand-in that takes
  and answers the monitor's frames (`PING`, `READ`, `LOAD`, `RUN`, `LAST`) with a model of the
  routine: a whole master pass writes the same record file, byte for byte, as `decode` makes from
  the same frames; a missing reply, a damaged frame, a hung block and an armed fault reset each
  stop with their message and log; `--resume`, `--skip-hung`, `--first-block-only`, the request
  guard and `--dry-run` (with the unit link made to fail if touched) are covered. With
  `WAFFLE_BOOT_DIR` set, one test imports `testos_mon.py` and checks its frames are this file's.
- `emu-session` runs the driver against emu-xy by replay, as above: two sessions give the same
  file, the same as `emu`'s.
- The unit link (`UnitLink`) ran the first master pass on a unit, the fixture.
