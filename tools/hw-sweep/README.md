# The hardware register sweep

A routine that reads every system and core MMR address of the BF703 a fixed number of times and
records what each read did, run the same way in emu-xy and (later) on an OP-XY, with a tool that
compares the two record files register by register. What the unit gives back is the reference
for the emulator's device models: values at a known point of the boot, which addresses fault, which
hold storage nobody models, which move by themselves.

Both sides have run. Four passes ran on a unit's master at the test OS's monitor (2026-12-18,
waffle-boot 0.9.66), all without a hang: the read pass (twice; the second differed from the first
only in a watchdog counter, a CRC result and two USB link words), the dense pass, the
fault-status probe and the mask pass. Their masked record files are the fixtures in
`crates/cli/tests/hw_sweep/` (`unit-master-p2-PASS.tsv`); emu-xy takes its faulting reads, its
reset values and the other measured behaviour from them (`docs/devices/measured.md`), and
`crates/cli/tests/hw_sweep.rs` checks emu-xy's own pass of each against its fixture.

- `hrm_registers.tsv`: the BF70x system registers (3000 addresses in 77 instances) with their
  widths and reset values, made from the hardware reference's Appendix A by `hrm_extract.py`.
  Facts only: the address, width, where the width came from, instance, name and reset value.
- `reads.tsv`: the addresses the read pass does not read plainly, each with its reason: `skip`
  (a read changes something: FIFOs, read-to-clear registers, the OTP and the flash), `labelled`
  (for a later pass of its own), `masked` (read, but the value is not written to the record file)
  and `live` (a counter: compared by class, not value).
- `writes.tsv`: the write table, deny by default, for the mask pass. Each block the boot chain or
  the unit's links depend on is denied with its reason; tier 1 allows the master's idle general
  purpose timers and DMA channels.
- `sweep.S`: the read routine, `uint32_t f(uint32_t arg)`, loaded and run by waffle-boot's test
  OS monitor at `0x89F00000`. The read pass and the dense pass run it.
- `passes.S`: the second routine, built once for the fault-status probe and once for the mask
  pass (below). The read routine's binary is left as it was.
- `cases.S` and `cases/`: the case routine and the behaviour cases it runs (`--pass case-timer`,
  below; run on a unit on 2026-12-19 with waffle-boot 0.9.66).
- `sweep.py`: builds the routine and its plan, runs the read pass in emu-xy, drives a session on
  a unit (or in emu-xy) request by request, writes the record file, compares two record files and
  checks a write list against the table.
- `known.tsv`: the differences between the read pass's fixture and emu-xy's pass, each with why
  it differs (or "not yet explained" and what it would take) and what would remove it;
  `known-dense.tsv`, `known-fault-status.tsv`, `known-fault-status-clear.tsv` and
  `-clear2.tsv` (the clear pass, its first and second run), `known-mask.tsv`, `known-mask-2.tsv`,
  `known-case-timer.tsv` and `known-slave.tsv` the same for the other passes (the case list by
  case and step); the records of 2026-12-20 have `known-case-timer2.tsv`, `known-case-timer6.tsv`
  (`-u2`, `-unarmed`), `known-case-coretimer.tsv` (`-k3`, `-unarmed`), `known-mask-bits.tsv`
  and `known-stage-bootloader.tsv` (`-slave`); those of 2026-12-21 `known-case-mdma0.tsv` (`-m1`,
  `-unarmed`) and `known-case-sec.tsv` (`-s1`, `-unarmed`, `-unarmed-after`).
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

**Two settings.** emu-xy's default is hardware-true (since 2026-12-20): every rule where a unit
and the reference boot emulator differ follows the unit (DMA `STAT`, the ports' `INEN` and
`DATA_SET`/`DATA_CLR`, `IMASK`'s unmaskable bits, the GP timers; `docs/board.md`, "Strict
behaviours", and `docs/devices/measured.md`, "Hardware-true keys"). `sweep.py emu` and
`emu-session` run it as it is; with `--reference-compatible` the emulator's board gets `[strict]
hardware_true = false`, the reference's readings. `--hardware-true` is still taken and does
nothing. An emulator record's header names its setting (`# setting hardware-true` or `# setting
reference-compatible`, with `# strict hardware_true=false` for the second), and `compare` uses
the entries of the known list that hold under that setting; a record from before the header
counts as `reference-compatible` unless its `strict` line has `hardware_true=true`. A known list
may have a seventh column, `setting`: `reference-compatible` for an entry that exists only
because of the reference's reading (it is checked, and must still differ, on a
`--reference-compatible` run), `hardware-true` for one that exists only with the unit's rules,
empty for both. A list without the column holds under both. The report's `emu` line names the
setting. Both settings of every pass are checked against the fixtures
(`crates/cli/tests/hw_sweep.rs`), so each list is exact under each. With `--reference-compatible`,
`--gp-timer-hardware` gives the timers their hardware-true rules back (`[strict]
gp_timer_hardware = true`); it still counts as the reference-compatible setting.

```bash
python3 -I tools/hw-sweep/sweep.py mask UNIT.tsv --out FIXTURE.tsv
python3 -I tools/hw-sweep/sweep.py read-faults READ-FIXTURE.tsv DENSE-FIXTURE.tsv \
    --out crates/bus/src/measured/read_faults.tsv
python3 -I tools/hw-sweep/sweep.py emu --no-presets ... --out EMU-NP.tsv
python3 -I tools/hw-sweep/sweep.py reset-values FIXTURE.tsv EMU-NP.tsv \
    --out crates/bus/src/measured/reset_values.tsv
python3 -I tools/hw-sweep/sweep.py emu-session --core slave --no-presets ... --out EMU-S-NP.tsv
python3 -I tools/hw-sweep/sweep.py reset-values SLAVE-FIXTURE.tsv EMU-S-NP.tsv \
    --out crates/bus/src/measured/reset_values_slave.tsv
```

`mask` applies `reads.tsv` to a unit's record file as a pass would today, for a file whose
values must not be committed as they are (the header gets `# masked reads.tsv <sha>`). With
`--compact` it writes each run of two or more consecutive 32-bit words that agree in step, result,
value and class as one row whose address is `first-last` (`20200000-20200ffc 32 r ok 00000000 -`);
every reader of a record file expands it back to one row a word, so the comparison is the same.
The dense fixture is written so: 256000 rows, 220 pages of them all zero, in 323 lines.
`read-faults` and `reset-values` make two of emu-xy's measured tables (`docs/devices/
measured.md`): `read-faults` from the read and the dense fixtures together (a word that faults in
one and reads in the other is an error), `reset-values` from a read fixture (the master's or the
slave's) and an emulator pass of the same core with the presets off. The others,
`constants.tsv` (the dense pass's read-only constants), `addr_errors.tsv` (what the fault-status
pass showed a refused read leaves) and `write_masks.tsv` (the bits mask tier 2 showed kept, where
the HRM confirms them), are edited by hand; `crates/cli/tests/hw_sweep.rs` checks each constant
against the dense fixture, the slave's reset values and `DSPID` against its fixture and each
measured write mask against the tier 2 fixture.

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

The slave core, the second measurement point (before the OS starts) and the labelled pass come
after that, each its own session. The dense pass, the fault-status probe and the mask pass are
below.

## The other passes

Each of the three below has run on a unit (the fixtures), in emu-xy, and against the stand-in
monitor in `test_sweep.py`. `--pass` picks one for `plan`, `build`, `emu`, `unit` and
`emu-session`; each has its own plan (its name and hash on the record file's `# plan` line), its
own session directory (`build/unit-session-PASS`) and its own record file
(`build/emu-master-p2-PASS.tsv`, `build/unit-master-p2-PASS.tsv`). `compare` refuses two files
of different passes and says when their plans differ. `plan --pass P` prints what the pass will
read and write without running anything.

### Dense (`--pass dense`)

Where the read pass read one word of a page and the unit answered with a value, every aligned
32-bit word of that page. The pages come from a record file's single probes (`--records`,
default the fixture): 250 on the master, among them the system control block's 224 pages from
`0x20200000`. It is the read routine, unchanged, with a plan of one page a `RUN`, so a page that
hangs the unit costs one page. The pages go nearest a page the read pass read whole first, and
pages next to a `skip` range or in the two pages beside the crypto engines (`0x200F1000` to
`0x200F3FFF`, `0x200F9000` to `0x200FFFFF`, values masked) last. `reads.tsv` applies as in the
read pass. Its record file can hold values that identify the unit: `sweep.py mask` it as the read
pass's.

### Fault status (`--pass fault-status`)

What a refused read leaves behind. For each of ten cases (`STATUS_CASES` in `sweep.py`: a
register that reads, for comparison, then holes in the core, L1DM, TIMER0, CGU0, SEC0, SMPU0 and
TRU0 pages, an empty page and `DMC0_CPHY_CTL`, all of which faulted in the fixture) one `RUN`
reads the status set, makes the one read, records what its exception handler saw (`SEQSTAT`,
`L1DM_DSTAT`, `L1DM_DCPLB_FAULT_ADDR`), and reads the status set again. The status set
(`STATUS_SET`) is `SEQSTAT` and the core's DSTAT, ISTAT, fault addresses and ILAT, the SEC's
global, fault and source 7 status, TRU0's error address and status, and the RCU, CGU, DPM, SPU
and both SMPUs' status words, each with the hardware or programming reference table that
describes it. Rows are named `cN-before`, `cN-read`, `cN-handler`, `cN-after`.

It writes nothing unless `--clear-status` is given. Then, before each case, it writes the clear
list (`STATUS_CLEAR`, printed by `plan` and `unit` before anything else): `TRU0_STAT` (`0x200017EC`)
<- `0x00000003` and `SEC0_GSTAT` (`0x20004004`) <- `0x40000000`, both write-1-to-clear address
error bits. Both addresses are denied in `writes.tsv`; the clear is its own opt-in, compiled
into the routine, which writes no other address. Without the option the session's guard refuses
to send the clear bit.

On the unit (the fixture) each of the nine reads set the fault address to the address read and
DSTAT to `0x00020000`; the CGU0, SEC0, SMPU0 and TRU0 holes also set their block's address error
bit (TRU0 its ERRADDR too); the other five left no block status. emu-xy does all of this since
the fixture (`docs/devices/measured.md`); what still differs is in `known-fault-status.tsv`.

With `--clear-status` it ran on a unit on 2026-12-19, twice in a row on one boot (fixtures
`unit-master-p2-fault-status-clear.tsv` and `-clear2.tsv`): each clear took the bit the case
before had set, `TRU0_ERRADDR` kept its offset through the clear, and `CGU0_STAT` and
`SMPU0_STAT`, which the clear list does not write, kept bit 16 into the second run. emu-xy's
passes (`sweep.py emu --pass fault-status --clear-status`, with `--repeat 2` for the second run:
the pass's requests twice on one boot) differ from them only as the pass without the clears
does.

### Write mask (`--pass mask`)

For each register of tier 1 in `writes.tsv` (121 on the master: TIMER0, DMA0 to DMA3,
DMA14 and DMA15; 32-bit registers only; nothing belonging to an SPI, SPI1's DMA6 and DMA7
included), with interrupts off: read and save it, write all
ones but its kept-clear bits (the `clear` column: a DMA channel's `CFG` enable bit), read, write
0, read, write the saved value back, read. All five values are recorded; `sweep.py mask-facts
FILE` prints each register's writable mask, the bits the read-backs differ in, write-1-to-clear
and write-1-to-set candidates and whether the restore held. `compare` adds the same table for
both files.

The routine is built with the register list compiled in, and refuses (writes nothing to) any
address not on it, any pattern that sets a kept-clear bit, and any address of the read routine's
own deny list, whatever the plan says. It does nothing at all unless the `RUN` carries the
armed bit, which only a mask session sends. If an exception happens during a write or read, it
still writes the saved value back. If the read-back after the restore differs (or the restore
write faults), it stops the block there, and the session stops with `A RESTORE FAILED`, keeps the
records and will not go on, even with `--resume`.

CRC0 and CRC1 left tier 1: the test OS uses CRC0 with MDMA1 for its flash and eMMC checks and
the installer, and CRC1 sits in the display's MDMA2 stream (waffle-boot's sources).

`sweep.py unit --pass mask` prints every register it will write first, and then opens the unit
only with `--i-have-the-owners-go-for-tier 1`, given when the owner has said go for tier 1 in
that session. `--dry-run` prints the list and every frame and opens nothing.

### At the unit

After steps 1 to 3 above, on a unit switched on fresh (so the status words hold only what the
boot left):

1. `sweep.py unit --pass fault-status --dry-run`, then `sweep.py unit --pass fault-status
   --bootloader waffle-boot.ldr --testos waffle-test-mon.ldr`: 10 blocks. First, so its first case
   sees the status the boot left, not the other passes'. Expect `pre-flight: ...`, then one line
   a case.
2. Optional, only if wanted: the same with `--clear-status --session
   build/unit-session-fault-status-clear --out build/unit-master-p2-fault-status-clear.tsv`. It
   prints the two writes first.
3. `sweep.py unit --pass dense --first-block-only ...`, look at `block-0.txt`, then `--resume`:
   250 blocks, one page each.
4. Only with the owner's go for tier 1: `sweep.py unit --pass mask --dry-run`, read the list,
   then `sweep.py unit --pass mask --i-have-the-owners-go-for-tier 1 ...`: 9 blocks, one an
   instance.

Watch for:

- `BLOCK N DID NOT ANSWER`: as in the read pass, the power switch, steps 1 to 3, `--resume`.
- `A RESTORE FAILED` (mask pass): a register may not hold the value it had. Switch the unit off
  with the power switch and on again; every register returns to its reset value. Do not run the
  mask pass again until the failure is understood.
- The pre-flight check stopping: nothing was run.
- Then `compare` each unit file against its emulator file.

## Behaviour cases (`--pass case-timer`)

Run on a unit on 2026-12-19 with waffle-boot 0.9.66 (the fixture
`crates/cli/tests/hw_sweep/unit-master-p2-case-timer.tsv`). The passes above read registers, or write each one in a fixed pattern;
a behaviour case drives one device through a short sequence (start a timer, wait for its
request, stop it) and records what it saw and when, so emu-xy's device model can be checked
against what the hardware does over time, not only against reset values. Built and tested in
emu-xy and against the stand-in monitor; the session at the unit is below.
`known-case-timer.tsv` lists what emu-xy's pass still differs in, and why.

- `cases.S`: the case routine, a third routine beside `sweep.S` and `passes.S` (whose binaries are
  unchanged). It interprets a case written as data (the plan) and enforces the safety rules
  itself, whatever the plan says.
- `cases/timer.case`: the timer cases, T0 to T11, timer 7 only.
- `writes.tsv`: the `case` rows of tier `case-timer` are the only registers the routine may
  write, each with the bits every value keeps clear and set.

### The case format

One op a line; `#` starts a comment; `; RULE` after an op says how `compare` treats its records;
`@NAME` on an op labels its record for a later `time from=NAME`. Register names are the HRM's
(`TIMER0_RUN`, or `RUN` for short; `WDOG0_STAT`, `PORTA_FER`, `SEC0_SCTL18`), `TMRn_CFG` and
the like, `TMR_CFG` for the case's own timer, or a hex address. Values are numbers, `TBIT` (the
case's timer's bit) or several joined by `|`.

```
tier case-timer
timer 7
block stop                      # ops `include stop` puts in place
  wr STOP_CFG_SET TBIT
  wr RUN_CLR TBIT
  poll RUN TBIT 0 20000
endblock
case T9
  predict the manual's prediction, printed by compare
  emu what emu-xy does today, printed by compare
  save TMR_CFG
  wr TMR_CFG 0x083c             # OUTDIS | IRQMODE 3 | continuous PWMOUT
  cli 800000
  wr RUN_SET TBIT @start
  poll DATA_ILAT TBIT TBIT 200000 ; time from=start sclk=10000 tol=50
  sti
  include stop
end
```

| Op | Operands | Does | Records |
| --- | --- | --- | --- |
| `rd` | addr | one read | the value |
| `wr` | addr value | one checked write | the value written |
| `sample` | addr n gap | `n` reads `gap` cycles apart | each value |
| `poll` | addr mask value cycles [`continue`] | reads until `(v & mask) == value`, at most `cycles` | the last value, `ok` or `timeout`, the reads made; a timeout aborts the case unless `continue` |
| `wait` | cycles | busy wait on `CYCLES` | nothing |
| `stamp` | | | the cycles since the case started |
| `cli` / `sti` | cycles (`cli`) | interrupts off for at most that long (and 800,000) | at `sti`, the cycles they were off |
| `loop` / `next` | count | repeat the ops between (two levels) | nothing |
| `check` | addr mask value | aborts the case unless `(v & mask) == value` | the value, `ok` or `check-failed` |
| `save` | addr | names a register the case changes (the compiler refuses a write without it) | the value |
| `end` | | the end of the case | |

Every record carries the core cycles since the case started. Rules: `exact [value=V]` (the
default for reads and writes: the two sides' values must be equal; with a value, each side is
also checked against it), `time from=LABEL sclk=N tol=T` (the SCLK0 counts since the label's
record, through r = CCLK/SCLK0 taken from T0's slope, must be within `T` of `N` on each side,
and of each other on the timed tier), `slope per=X tol=T` (a sample's counts per core cycle),
`range min=A max=B`, `report` (printed, never compared).

To add a case: write it in the case file, run `sweep.py plan --pass case-timer` (the compiler
checks it), `selftest --pass case-timer` and `emu --pass case-timer`, and `test_sweep.py`. A
write to a register not yet in the tier needs a new `case` row in `writes.tsv`, with its reason,
its kept bits, and its kind in `CASE_TIERS` (how it is put back); new assembly is needed only for
a new op.

### What the routine enforces itself

- Writes only in an armed run (the `RUN` argument's bit 19, sent only with the owner's go) of a
  case the plan marks as writing; only to an address of its compiled-in list, with the entry's
  kept-clear bits clear and kept-set bits set (`TMR7_CFG` always with `OUTDIS`; the
  `_SET`/`_CLR`/`ILAT` registers with timer 7's bit only); never to an address of the read
  routine's deny list. A run that is not armed writes nothing at all.
- Before every case: the timer's pin (timer 7: PA_04, `PORTA_FER` bit 4) must not be given to a
  peripheral, else nothing runs (error 10); armed, every timer must be stopped and no other timer
  may have a broadcast enable (error 11).
- Armed, before the first write, every register of its list that holds state is read and kept.
  At the end, on every path (an exception, a refused write, a failed check, a poll that timed out,
  a bound reached): interrupts back on, the timer stopped at once and `RUN` read until its bit
  is 0, every kept register written back in reverse order and read back, timer 7's request
  latches acknowledged (only when set). `PER`, `WID` and `DLY` are written back but not compared:
  on the hardware a read returns the active value, not the buffered one (HRM p. 932). A read-back
  that differs is a failed restore: error 6, and the session stops with `A RESTORE FAILED`.
- Interrupts off at most the `cli` operand and never more than 800,000 cycles (2 ms); a whole
  case at most 20,000,000 cycles (50 ms). Every op, and every wait, poll and sample inside one,
  checks the bounds and aborts the case into its restore when one ends.
- Reads only of TIMER0, PORTA to PORTC, WDOG0, `TRU0_GCTL` and the SEC's `FCTL` and timer 7's
  `SCTL`/`SSTAT`; never the OTP, the flash or the read routine's never-read list. No SPI, USB,
  eMMC, clock, DDR, watchdog configuration or SEC register is ever written.

`case_allow` in `sweep.py` makes the list from `writes.tsv` (`sweep.py plan --pass case-timer`
prints it); the compiler refuses a case that writes outside it, breaks a kept bit, writes a
register it has not `save`d, uses a `TMODE` other than 0, 12 or 13, reads outside the ranges,
or can exceed a bound by its own count.

### The timer cases

All on timer 7, with its output disabled and its SEC sources not enabled (the cases poll the
latches). P, W, D are in SCLK0 counts (100 MHz; 4 core cycles each).

| Case | Measures | The manual says | The unit (2026-12-19) |
| --- | --- | --- | --- |
| T0 | reads only, not armed: TIMER0, PORTA to PORTC, TRU0, the SEC's timer 7 sources; 32 samples of `WDOG0_STAT` | WDOG0 counts down at SCLK0: slope -0.25 per cycle | -0.25 |
| T1 | `CNT` against `CYCLES` while running; `CNT` after the stop | counts SCLK0 (slope 0.25), keeps its value after a stop | 0.25; kept |
| T2 | `CNT` read back to back for P = 2000; again after a restart | runs 1 to P; 0 or 1 at enable | 4 to 1997; counts again from the restart |
| T3a | `PER`, `WID`, `DLY` written in IDLE | not writable: read 0 | 0 |
| T3b | written while stopped in PWMOUT, read before and after the start | buffered: 0 before, the values after | the values at once (the manual's 0 is wrong) |
| T3c | `PER` written while running | old value until the period ends | new value 4019 counts after the start (P 4000) |
| T3d | a `PER` written in IDLE, then the mode set | lost | lost; a value set in PWMOUT kept across mode changes |
| T4 | first request per IRQMODE (P 20000, D 4000, W 6000) | D, D + W, P; then each period | 4027, 10039, 20030; then each period |
| T5 | masking and the latch | latches unmasked only; holds while masked | the same |
| T6 | graceful stop, abrupt stop, graceful stop then restart in the period | RUN until the period ends; at once; runs on | RUN cleared at 20020; stopped by the first read; request at 20041 |
| T7 | single pulse, IRQMODE 2, 1 and 3 | request at the end, at D, none; RUN clears itself | the same; `CNT` holds D + W |
| T8 | programming errors: pulse with W 0, P 1, W + D > P | `ERR_TYPE` and `STAT_ILAT` set, the timer runs on | `0xc000`, `0x8000`, `0xc000`; `STAT_ILAT` bit 7 |
| T9 | `CFG` written while running | ignored | ignored |
| T10 | `BCAST_PER` with `BPEREN` | reaches `PER` at the period's end [inference] | reads 0; `PER` took it at 10042 |
| T11 | a second `RUN_SET` while running | no restart | no restart |

In emu-xy (`sweep.py emu --pass case-timer`, translator tier, `[run] quantum_ns = 250` set by the
tool; `--timed` for the timed tier): every case runs to its end. The timer model follows the
unit's column ([docs/devices/timer.md](../../docs/devices/timer.md)), the request timing, the
graceful stop and `STAT_ILAT`'s write-one-to-clear included (the board's `[strict]
gp_timer_hardware`, on by default). With `--reference-compatible` alone the T4 and T6 request
times are a period after the start and T6's graceful stop is immediate, and from T8 on each case
fails to put `STAT_ILAT` back. `time` rules are compared between the sides only on the timed
tier; on the others each side is still checked against the manual. The test
(`crates/cli/tests/hw_sweep.rs`) runs the pass with `--timed`, and again with
`--reference-compatible --gp-timer-hardware --timed`.

T6's abrupt stop misses its tolerance of 150 counts on both sides (unit 162): the poll's first
read saw the timer stopped, and the 162 counts are the cost of the op that wrote `RUN_CLR`
(about 520 core cycles a case op on the unit) and the read. This pass's plan keeps it (changing it
would change the plan's hash, so the fixture's plan would no longer match); `case-timer2` runs T6
again with 250, and both sides met it there on 2026-12-20 (unit 134, emu-xy 90): resolved.

From the design: `TIMER0_RUN` itself and `STOP_CFG` are not writable by a case (a write to either
reaches every timer); the cases use the `_SET` and `_CLR` registers, so the design's T6(d) and
the `RUN` write of T11 are left out. T12 (the SEC's pending bit) and the core timer cases are not
written: both need writes the owner has not allowed (the SEC and core MMRs are denied).

### At the unit (run on 2026-12-19)

With the test OS started from RAM as under "On a unit", steps 1 to 3:

1. `sweep.py unit --pass case-timer --dry-run`: prints the write list (16 registers and the
   kept bits), the pin check, the bounds, the cases, then the frames. Without the owner's go only
   T0 is in the plan. Nothing is opened.
2. `sweep.py unit --pass case-timer --bootloader waffle-boot.ldr --testos waffle-test-mon.ldr`:
   T0, unarmed (writes nothing): one RUN, a line `block 0 case T0 ... records`, and
   `build/unit-master-p2-case-timer-unarmed.tsv`. Check its rows: `T0.pin` `00004040` (PA_04 not a
   function pin), `T0.end done`, the `WDOG0_STAT` samples falling about 5,000 per 20,000 cycles.
   An error 10 (`PORT_FER bit is set`) means the pin map is not what the cases assume: stop there.
3. Only with the owner's go for tier `case-timer`: `sweep.py unit --pass case-timer --dry-run
   --i-have-the-owners-go-for-tier case-timer`, read the list.
4. The smallest armed case first, in a session of its own: `sweep.py unit --pass case-timer
   --i-have-the-owners-go-for-tier case-timer --cases T3a --session build/unit-session-case-t3a
   --out build/unit-master-p2-case-t3a.tsv ...`. It writes only `TMR7_CFG`, `PER`, `WID`, `DLY`
   and never starts the timer. Expect `T3a.end done` and a `held` row for each register put back.
5. The whole pass: `sweep.py unit --pass case-timer --i-have-the-owners-go-for-tier case-timer
   --first-case-only ...` (T0 again, its rows printed), then the same with `--resume`: 15 RUNs in
   all, each under 4 ms of work. Writes `build/unit-master-p2-case-timer.tsv`.
6. `sweep.py emu --pass case-timer ...` and `compare build/unit-master-p2-case-timer.tsv
   build/emu-master-p2-case-timer.tsv`: per case, the manual's prediction, the unit's result and
   emu-xy's, with whether each side matches the manual. A second emulator file with `--timed`
   compares the `time` rules between the sides too (the timers have their hardware-true rules by
   default). Give `--known known-case-timer.tsv` to `compare` to leave out the
   differences it explains.

Watch for:

- `BLOCK N DID NOT ANSWER`: the case hung (the routine bounds itself, so this would be a bus
  read that never completes). Power switch off and on: every timer and mask returns to its reset
  value. Start the test OS again and run with `--resume`; the hung case is logged and left out.
- `A RESTORE FAILED`: a timer register did not read back what it held before. Power switch off
  and on (every register returns to its reset value); the session will not go on, even with
  `--resume`, until the failure is understood. The message names the register and both values.
- A routine error before anything was written (`a timer is running`, `the case's timer is not in
  the routine's pin table`, `a pre-flight read faulted`): nothing was written; stop and report.

## What was tested against what

- `test_sweep.py` drives the real driver against `FakeMonitor`, an in-process stand-in that takes
  and answers the monitor's frames (`PING`, `READ`, `LOAD`, `RUN`, `LAST`) with a model of the
  routine: a whole master pass writes the same record file, byte for byte, as `decode` makes from
  the same frames; a missing reply, a damaged frame, a hung block and an armed fault reset each
  stop with their message and log; `--resume`, `--skip-hung`, `--first-block-only`, the request
  guard and `--dry-run` (with the unit link made to fail if touched) are covered. With
  `WAFFLE_BOOT_DIR` set, one test imports `testos_mon.py` and checks its frames are this file's.
- The other passes: the stand-in also models the second routine, with registers that store,
  have read-only bits, clear on a write of 1, or raise an exception on a write. Covered: the
  dense pages and their order, the status rows, the clear list only when asked, the mask
  sequence and facts, a restore after an exception, a failed restore stopping the block and the
  session, an unarmed run writing nothing, the guard, and `unit --pass mask` refusing without the
  owner's go and opening nothing on `--dry-run`. With `BFIN_GNU_BIN` and `EMU_XY` set, `selftest
  --pass fault-status` and `selftest --pass mask` run the real routines under `emu-xy cost call`:
  a refused read and its handler's cause, the clear list, the mask routine refusing a RAM word,
  `SEC0_FCTL` and a pattern with `CFG`'s enable bit, an unarmed run writing nothing, and two DMA0
  registers restored.
- The case pass: the compiler's refusals (a write outside the tier, a missing `save`, `OUTDIS`
  cleared, another timer's bit, `TIMER0_RUN`, a read outside the ranges, the bounds); the
  stand-in's model of `cases.S` with a simple timer (`CNT`, the request by IRQMODE, the single
  pulse): only T0 unarmed, every case armed and put back, the pin check, a running timer, a poll
  timeout and an exception each aborting into the restore, a failed restore stopping the session,
  an unarmed run of a writing case; `unit --pass case-timer` needing the go named for its tier,
  printing the list first, and opening nothing on `--dry-run`; `compare` of case files with a
  known list. With `BFIN_GNU_BIN` and `EMU_XY` set, `selftest --pass case-timer` runs the real
  routine under `emu-xy cost call` (where the timer's registers are storage and no event fires):
  an unarmed writing case returns error 7 and writes nothing; a write in a case marked read-only
  is refused; a RAM word, `OUTDIS` cleared, `CLKSEL` set, timer 6's `RUN_SET` bit and `TIMER0_RUN`
  are refused; the pin check (FER pointed at a RAM word) refuses; a misaligned MMR read after a
  write aborts and `TMR7_PER` is put back; a latch that does not clear fails its restore with
  error 6; a poll and both interrupts-off bounds end their cases just past the bound.
- `emu-session` runs the driver against emu-xy by replay, as above: two sessions give the same
  file, the same as `emu`'s.
- The unit link (`UnitLink`) ran the first master pass on a unit, the fixture.

## Write mask, tier 2 (`--pass mask --tier 2`)

Run on a unit on 2026-12-19 with waffle-boot 0.9.66 (the fixture
`crates/cli/tests/hw_sweep/unit-master-p2-mask-2.tsv`; what the unit kept, and what emu-xy now
does with it, is in `docs/devices/measured.md`; `known-mask-2.tsv` lists what still differs).
The mask pass as above (the same routine code, `passes.S` MODE 2), built
with tier 2's list from `writes.tsv`: 119 registers of the master in 7 blocks, one an instance.
It is a pass of its own, `mask-2`: its routine `build/pass-mask-2.bin`, its plan, its session
directory `build/unit-session-mask-2` and its record files `build/unit-master-p2-mask-2.tsv` and
`build/emu-master-p2-mask-2.tsv`. Tier 1's routine, plan and fixture are unchanged.

| Block | Registers | Kept clear in the ones word |
| --- | --- | --- |
| TIMER0 | 7: `STOP_CFG`, `DATA_ILAT`, `STAT_ILAT`, `ERR_TYPE`, `BCAST_PER`, `BCAST_WID`, `BCAST_DLY` | none |
| SPORT0 (master) | 20: `CTL`, `DIV`, `MCTL`, `CS0`-`CS3`, `ERR`, `MSTAT`, `CTL2` of halves A and B | `CTL`: `SPENPRI`, `ICLK`, `IFS`, `SPENSEC`, `SPTRAN` (`03004401`); `MCTL`: `MCE` |
| EPPI0 | 19: `STAT` to `CTL2` | `CTL`: `EN`, `DIR`, `ICLKGEN`, `IFSGEN` (`00000603`) |
| CAN0, CAN1 | 32 each: the eight words of mailboxes 0, 1, 30 and 31 | the upper 16 bits (`ffff0000`); `LENGTH` all but `DLC` (`fffffff0`) |
| CNT0 | 6: `CFG`, `IMSK`, `STAT`, `DEBNCE`, `MAX`, `MIN` | `CFG`: `EN` |
| HADC0 | 3: `CHAN_MSK`, `IMSK`, `STAT` | none |

Why these are safe with the blocks idle: waffle-boot has no SPORT0 (master), EPPI, CNT, HADC or
CAN driver and the test OS never starts a GP timer; every enable, every bit that would drive a
clock or frame sync out, and the transmit direction stay clear, so no pin is driven; the
blocks' SEC sources are not enabled by the test OS; the write-1-to-clear status registers
(`DATA_ILAT`, `STAT_ILAT`, `EPPI0_STAT`, `CNT0_STAT`, `HADC0_STAT`, the `ERR` status bits) read 0
at rest on the unit, so the pattern clears nothing and the restore writes 0. A register holding a
kept-clear bit set already is not written (`busy`), as in tier 1.

Left out, with the reason (each is in `writes.tsv`'s tier 2 comment):

- `TIMER0_RUN`, `RUN_SET`, `RUN_CLR`: they start timers, and timers 0, 1 and 3 share pins with
  SPI0's selects, the bridge's ready line and the eMMC's command line. The behaviour cases cover
  `RUN_SET` and `RUN_CLR` for timer 7 alone.
- `TIMER0_STOP_CFG_SET`, `_CLR`: their effect lands in `STOP_CFG`, which their own restore cannot
  put back (the pass assumes a plain restore).
- `TIMER0_TRG_IE`: lets a trigger start or stop a timer. TRU0 is off, but no path that could
  start a timer is opened.
- `CNT0_CMD` (actions), `CNT0_CNTR` (the manual does not say whether a software write sets a
  zero or overflow status).
- `HADC0_CTL` (the zeros word would clear `PD` and power the converter up), `HADC0_DATA` (results).
- SPORT0's `TXPRI`/`TXSEC` (a write pushes a word) and `RXPRI`/`RXSEC` (a read pops).
- CAN0/1 control, mailbox enable, transmit request and abort registers, the acceptance masks and
  mailboxes 2 to 29 (the same RAM as the four measured).
- Everything the test OS uses or that belongs to an SPI, as in tier 1's deny rows.

The CAN mailbox words are RAM with undefined power-on contents, which `reads.tsv` masks: the
saved and restored values on those rows may identify the chip. In a mask pass's record file
`sweep.py mask` masks only the `save` and `restore` rows of those addresses (result `masked`),
and `compare` masks the same rows of the emulator's file, so the `ones` and `zeros` read-backs,
the writable bits, stay in the fixture and are compared. On the unit eight of the 64 `LENGTH`
words held bits outside their pattern at power-on, so the routine left them unwritten (`busy`).

In emu-xy: `sweep.py emu --pass mask --tier 2 --bootloader waffle-boot.ldr --testos
waffle-test-mon.ldr` (about 40 s); every register is restored there.

At the unit, after steps 1 to 3 of "On a unit", and only with the owner's go for tier 2:

1. `sweep.py unit --pass mask --tier 2 --dry-run`: prints the 119 registers with their kept-clear
   bits and every frame; opens nothing.
2. `sweep.py unit --pass mask --i-have-the-owners-go-for-tier 2 --bootloader waffle-boot.ldr
   --testos waffle-test-mon.ldr`: the go names the tier, so `--tier 2` is not needed (a go for 1
   with `--tier 2` stops before anything is built). Expect `pre-flight: ...`, then 7 lines
   `block N mask INSTANCE ... records` (TIMER0 14, SPORT0 40, EPPI0 38, CAN0 64, CAN1 64, CNT0
   12, HADC0 6, each plus its marker), and `build/unit-master-p2-mask-2.tsv`.
3. `sweep.py mask-facts build/unit-master-p2-mask-2.tsv`, then `sweep.py mask` it into a fixture
   and `compare` it with the emulator's file.

Watch for the same messages as tier 1: `A RESTORE FAILED` (power switch; do not run again until
understood), `BLOCK N DID NOT ANSWER` (power switch, steps 1 to 3, `--resume`).

## The slave's read pass (`unit --core slave`)

Run on a unit on 2026-12-19 (the fixture `crates/cli/tests/hw_sweep/unit-slave-p2-read.tsv`,
compact): all 1530 registers read, none hung. What it showed and what emu-xy now does with it
is in `docs/devices/measured.md`; `known-slave.tsv` lists what still differs, with why. The
emulator's classes in a slave session's record file (`emu=`) come from the slave's MMR audit.

The first look at the second processor's registers. It reaches the slave through the master's
monitor only: each step is one `BUS` request whose program is one bridge session of the shape
`testos_mon.py`'s `srd` sends (select, the 12-byte request, the ready line's rise, the reply's
fall, eight bytes back, the last rise, then SPI0's reset), and the slave's own server answers
it. The pass sends no `RUN`, so the master writes no run note; it writes no register, flash, OTP
or drive on either processor.

What the monitor offers, from waffle-boot's sources: `PEEK` (0x0e) reads a word of the slave that
its `opxy_testos_mem_ok` allows (its image and heap, the MMRs, the core MMRs; not the OTP), and
`POKE` (0x0d) writes one. `SRUN` (0x10, the slave runs a routine from its load region) came
with waffle-boot 1f7387d, after the test OS on the unit was built: that test OS (testos
`b11e9a21`) has no 0x10, and its slave takes one for a request of another kind (in emu-xy the
reply is eight zero bytes and the session's last rise never comes). So the read routine cannot
run on the slave today. The pass reads with `PEEK` instead (the peek way, the default); the
routine way is built (`--slave-srun`) for a later test OS, and refuses the one on the unit.

A `PEEK` that raises an exception is not caught: the slave's fault handler idles until the
power switch, and the slave has no watchdog. The master keeps answering; its own requests that
do not reach the slave still work, but a `RUN` writes its note through the slave and would fail.

The plan (`sweep.py plan --core slave` prints it): the 32-bit registers of
`hrm_registers.tsv` that read `ok` on the master in the committed fixture, and the core MMR
words that did, 1530 in all, in 130 blocks of at most 16 (one instance a block, USB0 last, as it
may not be clocked on the slave). Each is read twice (as the routine does, for `live`). Left
out besides everything that did not read `ok` on the master and what `reads.tsv` skips or
labels for the slave:

- every SPI block (SPI0, SPI1, SPI2, SPIHP0) and the SPI2 memory window; the slave's SPI2 is
  the bridge;
- DMA4 to DMA9, the SPIs' channels (DMA8 and DMA9 serve the bridge on the slave);
- MSI0, the eMMC host the slave's test OS drives, with its FIFO;
- PORTA and PORTB (the bridge's ready, attention and select lines);
- SEC0, which the slave's test OS sets up (the pass reads `SEC0_FCTL` and `SEC0_SCTL7` first and
  stops if a bus error would reset the slave);
- 8- and 16-bit registers (a `PEEK` is a 32-bit load), and so most of USB0.

The session (`build/unit-session-slave-peek`) PINGs the master, reads its note without clearing
it, PEEKs one word of the slave's RAM (does the slave answer), then `SEC0_FCTL` and
`SEC0_SCTL7`, then the blocks. If a register's PEEK gets no answer, a PEEK of RAM follows: if
the slave answers it, the register is read again (three tries); if not, the slave stopped on
that register. The log keeps that register (`bad` in `session.json`), and `--resume` runs its
block again without it (its row `hang`). Before each register the log names it, so a session
the host lost in the middle of a block leaves that register out too. `--skip-hung` is not used
here. Its record file is `build/unit-slave-p2-read.tsv`, header `core slave`.

In emu-xy: `sweep.py emu-session --core slave --bootloader waffle-boot.ldr --testos
waffle-test-mon.ldr` (about 50 s; `--first-block-only` prints block 0, about 30 s) writes
`build/emu-slave-p2-session.tsv`: every register `ok`, the driver's 3065 requests matched the
run's. `--slave-srun` there shows the missing 0x10.

At the unit, after steps 1 to 3 of "On a unit" (the ram-boot of the test OS):

1. `sweep.py unit --core slave --dry-run --first-block-only`: the plan and block 0's frames
   (PING, LAST, three checks, 28 PEEKs); opens nothing.
2. `sweep.py unit --core slave --first-block-only --bootloader waffle-boot.ldr --testos
   waffle-test-mon.ldr`. Expect `pre-flight (slave): SEC0_FCTL ..., SEC0_SCTL7 ...: a bus error
   would not reset the slave`, `block 0 RCU0 15 records`, then block 0's rows beside the
   emulator's (`build/emu-slave-p2-session.tsv`; `RCU0_STAT` there is `00000201`) and `stopped
   after block 0`. If it stops at the pre-flight check, nothing was read past the SEC: stop.
3. `sweep.py unit --core slave --resume` (the same options): the other 129 blocks, one line each,
   about 3100 sessions.
4. If it prints `THE SLAVE DID NOT ANSWER ... AT <address>`: send the unit nothing else; switch
   it off with the power switch and on again; do steps 1 to 3 of "On a unit" again; run step 3
   again. The register stays out (`hang`).
5. When every block is done it writes `build/unit-slave-p2-read.tsv`. `sweep.py mask` it before
   it is kept, then compare it with the emulator's file and the master's fixture.

## Timer cases, second set (`--pass case-timer2`, `--pass case-timer6`)

Run on a unit on 2026-12-20 with waffle-boot 0.9.66 (the fixtures
`crates/cli/tests/hw_sweep/unit-master-p2-case-timer2.tsv`, `unit-master-p2-case-timer6.tsv`,
and the runs before the whole pass, `-case-timer6-unarmed` (U0 alone after a power-on) and
`-case-timer6-u2` (U2 alone)). What they showed:

- T6 with the tolerance of 250: the abrupt stop at 134 counts on the unit, 90 in emu-xy; the
  graceful stops as before. T6's tolerance question of `case-timer` is resolved.
- T8m: `ERR_TYPE` `c000`, `8000`, `c000` whatever the mask, as predicted; `STAT_ILAT` 0 while
  masked and 0 once unmasked for the errors at the start and at the 1000-count rollover, but
  `80` once unmasked with `PER` 1. A masked error leaves no latch (as a masked data request, T5);
  with `PER` 1 the `PER` error comes again at every rollover, one count apart, so it latched as
  soon as the mask was off. emu-xy now raises it at each rollover (hardware-true timer rules,
  `docs/devices/timer.md`).
- T13, U1 to U4: as emu-xy.
- U0 read `TMR6_CNT` `216` (534) in the whole pass, 1 in the unarmed run after a power-on: the
  whole pass ran after U2 on the same boot (step 5, then 6 below), and U2's abrupt stop came
  4534 counts after its start, 534 into its second period; timer 6 held that count. emu-xy's pass
  starts from a fresh boot and reads 1 (`known-case-timer6.tsv`); the model holds the count of a
  stop as the unit did.

`known-case-timer2.tsv` is empty; `known-case-timer6.tsv` has U0's count. The cli tests run each
record's pass (the whole pass, `--cases U2`, `--cases U0`) under both settings.

Two more case passes, each a tier of its own with its own `case` rows in `writes.tsv`, its own
build of the same `cases.S` (`build/cases-case-timer2.bin`, `build/cases-case-timer6.bin`), plan,
session directory and record file. `case-timer`'s rows, routine (`fc2edb1f325c9e28`), plan
(`68a169db553898a4`) and fixture are unchanged. Neither tier lists a broadcast register, so
every `CFG` written also keeps `BPEREN`, `BWIDEN` and `BDLYEN` clear (kept clear `fffff740`).

`cases/timer2.case`, timer 7 again (pin PA_04, as `case-timer`):

| Case | Measures | The manual says |
| --- | --- | --- |
| T6 | T6 again, the abrupt stop's tolerance 250 counts (the unit read 162 against 150) | as T6 |
| T8m | T8's three errors with `STAT_IMSK` masking timer 7 (left at `ff`), `STAT_ILAT` acknowledged before each start; then `STAT_IMSK` unmasked for one read | the illegal-state tables: `ERR_TYPE` set whatever the mask, `STAT_ILAT` only when enabled; `ERR_TYPE`'s own description: loaded only with a latched error |
| T13 | (a) 64 samples of `CNT` back to back with P 7; (b) four times `RUN_SET` then `RUN_CLR` at once (abrupt), `CNT` read after; 16 samples from the start; (c) per IRQMODE three times: the request's poll, then `CNT` at once | (a) every count 1 to 7, never 0; (b) the start value, 0 or 1, is `CNT` less the cycles between the two writes' records / 4; (c) the count at the request, within a poll read (about 12 counts) |

`cases/timer6.case`, the core cases on timer 6:

| Case | Measures | As on timer 7 |
| --- | --- | --- |
| U0 | reads only, not armed: TIMER0, timer 6's registers, `PORTA_FER`, `MUX`, `DIR`, `INEN`, `DATA`, `TRU0_GCTL`, `SEC0_SCTL16` to `19` | T0 |
| U1 | `CNT` against `CYCLES`; kept after an abrupt stop | T1 |
| U2 | `PER` written while running: the old value until the period ends | T3c |
| U3 | the first two requests of IRQMODE 1, 2 and 3 (P 20000, W 6000, D 4000) | T4 |
| U4 | a graceful stop: `RUN` until the period ends | T6 (a) |

Why timer 6. Timers 0, 1 and 3 may never drive a pin and timer 7 has its cases. Of the others,
timer 2's pin PA_07 is the display's TE input on the master (`PORTA_INEN` bit 7 set); timers 4
and 5 (PA_09, PA_10) are as idle on the master as timer 6, which is chosen for the reason at the
end of this paragraph. Timer 6's pin PA_11 on the master is not a function pin
(`PORTA_FER` bit 11 0), not a GPIO output (`PORTA_DIR` `a128`, bit 11 0) and not an input
(`PORTA_INEN` `c0`) in the read pass's fixture; waffle-boot names PA11 only as the OP-1F's
panel D/C line (the OP-XY's is PA5). The pass is for the OP-XY: on an OP-1F PA11 would be a GPIO
output the timer still never drives (`OUTDIS`), but run it there only after the owner
has looked at that case again.
The routine refuses every case while `PORTA_FER` bit 11 reads 1 (`PORTA_MUX` field 22-23 is
recorded), and the list forces `OUTDIS` in every `CFG`: the pin is never routed to the timer and
never driven. Timer 6 is also the timer the OS on the slave programs (docs/devices/timer.md), so
its behaviour is worth having from the hardware. The `_SET`, `_CLR` and `ILAT` registers carry
timer 6's bit only (kept clear `ffffffbf`); `DATA_IMSK` and `STAT_IMSK` may clear timer 6's mask
bit only (kept set `000000bf`).

Width capture and the other input modes are left out: they count against the timer's pin or its
alternate capture input (the UART receive lines on this part, live links to the PSoC and the
radio), so a case could not be shown to touch no pin.

`selftest --pass case-timer2` and `--pass case-timer6` run the real routines under `emu-xy cost
call` (the same seven checks as `case-timer`, with the tier's own timer: `OUTDIS` cleared and
`CLKSEL` set refused, the other timer's `RUN_SET` bit refused, `TIMER0_RUN` refused, the pin
check, an exception put back, a latch that does not clear, the bounds). `test_sweep.py`'s
`CaseSecondSet` covers the lists, the compiler's refusals for timer 6, the stand-in sessions (only
U0 unarmed and nothing written; every case armed and put back; the pin check; a running timer; a
poll timeout and an exception put back; a failed restore; an unarmed run of a writing case), the
go named for each tier, and the dry runs.

In emu-xy (`sweep.py emu --pass case-timer2 --timed`, about 40 s, and the same
for `case-timer6`): every case `done`, every register put back.

- T6: (a) and (c) 20000 counts, (b) `RUN` 0 on the poll's first read.
- T8m: `ERR_TYPE` `c000`, `8000`, `c000` though masked; `STAT_ILAT` 0, and still 0 once
  unmasked.
- T13: (a) every count 1 to 7 seen; (b) `CNT` 239 for 954 cycles between the two writes' records
  (the start at 1 in the model); (c) `CNT` read 177 to 211 counts past the request.
- U0: as the read pass's fixture, except `PORTA_DATA` (`2124`, unit `2160`), `PORTA_INEN` (0,
  unit `c0`) and `SEC0_SCTL19` (5, unit 0), which the read pass's known list already has. These
  are `report` rows.
- U1 to U4: as T1, T3c, T4 and T6 (a) on timer 7.

### At the unit (run on 2026-12-20)

With the test OS started from RAM as under "On a unit", steps 1 to 3. The least risky first:
timer 7 again (already run on this unit), then timer 6's read-only case, then one armed case of
timer 6, then the rest.

1. `sweep.py unit --pass case-timer2 --dry-run --i-have-the-owners-go-for-tier case-timer2`:
   prints the 13 registers and their kept bits, the pin check, the bounds, the 3 cases, the
   frames. Nothing is opened. Without the go the pass has no case to run (each writes) and stops.
2. Only with the owner's go for tier `case-timer2`: `sweep.py unit --pass case-timer2
   --i-have-the-owners-go-for-tier case-timer2 --bootloader waffle-boot.ldr --testos
   waffle-test-mon.ldr`: 3 RUNs, writes `build/unit-master-p2-case-timer2.tsv`. Expect three
   `end done` rows and `held` rows on every restore; T6's (b) about 160 counts; T8m's
   `ERR_TYPE` rows (masked) are the answer to the question.
3. `sweep.py unit --pass case-timer6 --dry-run`: the 13 registers of timer 6, the pin check
   (`PORT_FER 20040000 bit 00000800`), only U0 in the plan. Nothing is opened.
4. `sweep.py unit --pass case-timer6 --bootloader waffle-boot.ldr --testos waffle-test-mon.ldr`:
   U0 unarmed (writes nothing), `build/unit-master-p2-case-timer6-unarmed.tsv`. Check `U0.pin`
   `00004040` (PA_11 not a function pin) and the `PORTA_DIR` row `0000a128`. An error 10 (`PORT_FER
   bit is set`) or a `DIR` with bit 11 set means PA_11 is in use: stop there.
5. Only with the owner's go for tier `case-timer6`: the smallest armed case alone,
   `sweep.py unit --pass case-timer6 --i-have-the-owners-go-for-tier case-timer6 --cases U2
   --session build/unit-session-case6-u2 --out build/unit-master-p2-case6-u2.tsv ...` (one
   period of 4000 counts, about 40 us of running). Expect `U2.end done`.
6. The whole pass: `sweep.py unit --pass case-timer6 --i-have-the-owners-go-for-tier case-timer6
   --first-case-only ...`, then the same with `--resume`: 5 RUNs. Writes
   `build/unit-master-p2-case-timer6.tsv`.
7. `sweep.py emu --pass case-timer2 --timed ...` and the same for
   `case-timer6`, then `compare` each unit file with its emulator file.

Watch for the same messages as `case-timer`: `BLOCK N DID NOT ANSWER` (power switch off and on,
"On a unit" steps 1 to 3 again, `--resume`; the case is logged and left out), `A RESTORE FAILED`
(power switch; do not run again until it is understood: the message names the register and both
values), and a routine error before any write (`a timer is running`, the pin check): nothing was
written, stop and report.

## Single-bit masks (`--pass mask-bits`)

Run on a unit on 2026-12-20 with waffle-boot 0.9.66 (the fixture
`crates/cli/tests/hw_sweep/unit-master-p2-mask-bits.tsv`): every bit of the six registers held
alone exactly where tier 2's `ones` read-back had it (`00000007`, `00000007`, `00000003`,
`0001bffe`, `00007fff`, `0000801f`), no bit showed another, every zeros write read 0 and every
restore held. The kept bits are now write masks (`crates/bus/src/measured/write_masks.tsv`,
source `measured`; `CNT0_CFG` also keeps its `EN`, bit 0, which no pass writes and the HRM gives
as R/W), and their `known-mask-2.tsv` rows are gone. SPORT1's same registers are not given them:
the table's manual rows follow the HRM, which leaves those bits reserved. `known-mask-bits.tsv`
is empty under both settings.

Tier 2 left six registers keeping bits the HRM's field tables do not explain
(`known-mask-2.tsv`): `SPORT0_CTL2_A` and `_B` (bits 2:0, the HRM has 1:0), `EPPI0_CTL2` (1:0,
the HRM has 1), `CNT0_CFG` (`0001bffe`, reserved bits among them), `CNT0_IMSK` (14:0, the HRM has
10:0) and `CNT0_DEBNCE` (`0000801f`, the HRM has 4:0). An all-ones word cannot tell a bit that
is storage from one that reads back because another bit was written. This pass writes each bit
alone: per register and bit, save, the bit alone, read back, 0, read back, the saved value back
and read back. One block a register, 191 writes of one bit in 6 RUNs.

It is the mask routine (`passes.S` MODE 2) built with tier 2's whole list, so its binary is
byte for byte mask-2's (`b0c3812c4abdc5ea`; the build is `build/pass-mask-bits.bin`): the routine
itself refuses any register not on tier 2's list and any pattern with a kept-clear bit. Only
the plan is new (`bits_plan` in `sweep.py`): it never writes a kept-clear bit (`CNT0_CFG`'s `EN`,
bit 0, is never written). Mask-2's routine, plan (`bfcea64154e94582`) and fixture are unchanged.
The record file's steps carry the bit (`b05.save`, `b05.ones`, `b05.zeros`, `b05.restore`), and
`mask-facts` prints per register the bits written and the bits that held alone, with a note for
a bit whose read-back showed another bit, a 0 write that did not read 0, or a failed restore.

Why it is safe: every word written is one bit of the ones word tier 2 wrote to the same
register on this unit on 2026-12-19, restored and read back each time, or 0. The six registers
read 0 at rest, and their blocks are disabled: `SPORT0_CTL_A`/`_B`, `EPPI0_CTL` and `CNT0_CFG`
read 0 (no enable) and this pass does not write them; waffle-boot has no SPORT0, EPPI or CNT
driver and the blocks' SEC sources are not enabled. `CNT0_IMSK` is an interrupt mask of a
disabled counter whose source is not enabled; `CNT0_DEBNCE` the prescale of its input filter.
The pass runs only with the owner's go for tier 2 (`--i-have-the-owners-go-for-tier 2`); it is not
a tier of `--pass mask --tier` (which still means mask-2).

In emu-xy (`sweep.py emu --pass mask-bits --bootloader waffle-boot.ldr --testos
waffle-test-mon.ldr`, about 40 s): every register is restored. The six registers are
unmodelled storage there (`emu=unmapped`), so every bit holds alone; the unit's answer will
differ where its tier 2 read-back did.

`test_sweep.py`'s `MaskBits` checks the plan (one register a block, one bit a write, no
kept-clear bit, a register not on tier 2 refused), that the tables compiled in are mask-2's,
the pass names, the go for tier 2, the dry run, and a session with the stand-in (bits kept as the
unit showed, every register restored).

### At the unit (run on 2026-12-20)

After steps 1 to 3 of "On a unit", and only with the owner's go for tier 2:

1. `sweep.py unit --pass mask-bits --dry-run`: prints the routine (mask-2's sha256), the six
   registers with the bits each will write alone, and every frame; opens nothing.
2. `sweep.py unit --pass mask-bits --i-have-the-owners-go-for-tier 2 --first-block-only
   --bootloader waffle-boot.ldr --testos waffle-test-mon.ldr`: `SPORT0_CTL2_A` alone, 32 writes
   of one bit; expect `block 0 bits SPORT0_CTL2_A 65 records` (64 plus the marker).
3. The same with `--resume`: the other five blocks. Writes `build/unit-master-p2-mask-bits.tsv`.
4. `sweep.py mask-facts build/unit-master-p2-mask-bits.tsv`: per register the bits that held
   alone. Expect them to equal tier 2's `ones` read-back (`00000007`, `00000007`, `00000003`,
   `0001bffe`, `00007fff`, `0000801f`); a note on a bit is the finding.

Watch for the same messages as tier 2: `A RESTORE FAILED` (power switch; do not run again until
understood), `BLOCK N DID NOT ANSWER` (power switch, "On a unit" steps 1 to 3, `--resume`).

## The boot stage's read pass (`--stage bootloader`)

Run on a unit on 2026-12-20 with waffle-boot 0.9.66 (the fixtures
`crates/cli/tests/hw_sweep/unit-master-stage-bootloader.tsv` and
`unit-slave-stage-bootloader.tsv`): every word read on both chips. 12 words differ from emu-xy on
the master and 8 on the slave, each in `known-stage-bootloader.tsv` and
`known-stage-bootloader-slave.tsv` with the stage its value comes from. waffle-boot's source
writes none of them, so each value is there before it runs: `RCU0_STAT` bit 13 (both chips),
`CGU0` +014 (`7600`), `PADS0_PCFG0` (1) and the core word `1fc09000` (1) are a reset value or the
ROM's or the factory first stage's; `DMC0_STAT` the DDR controller's state after the first stage
set it up; `L1DM_DSTAT` (both) and the slave's `DCPLB_FAULT_ADDR` (`c`) a fault recorded before
the held mode; the ports and PINTs the board's pin levels and the edges latched since reset. The
slave's `RCU0` +024 read `2201`, its `RCU0_STAT` read just before, not `SVECT0`: the master read
`SVECT0` there at the same point and the slave did under the test OS, so the aliasing stays and
the word is listed to be read again. `SMC0`'s +000, its bank controls and `EVT_OVERRIDE`, which
an earlier comparison listed, already read as the unit.

The read pass reads the registers under the test OS, after the factory first stage, waffle-boot
and the test OS have each set some. This pass reads a short list of them one stage earlier, at
waffle-boot's held mode (the boot menu), before any test OS runs, so a value can be put down to
the stage that set it. It needs no change to waffle-boot: from 0.9.66 the bootloader answers
developer requests on the monitor's frame id from held mode (`src/board/dev/devhost.c`):

- `PING` answers `DEV1` (the test OS's monitor answers `MON1`: the pass stops on that);
- `READ` (address, 1 to 60 words) reads the master's registers and core MMRs with a plain
  load: no exception handler is behind it, so a word that faults would stop the unit;
- `SREAD` (address) reads one word of the slave over the bridge (the slave's server reads it;
  a failed bridge request answers `ffffffff`).

They answer only with Developer mode on and the host link's session `approved` (with the hold)
or `trusted`: an `approved, no hold` session (Developer menu, "4 Host link without hold") is
refused with status 4. The pass reads the session first with hostlink.py's `SESSION` call (it
changes nothing on the unit) and goes on only when it is `approved` or `trusted`; it never asks
for the approval itself and never handles a key (the trusted way is hostlink.py's, which reads
the key from its environment).

`stages.tsv` lists the words (core, address or range, name, why): 173 on the master in 41
`READ`s, 106 on the slave, one `SREAD` each. They are the registers `known.tsv` and
`known-slave.tsv` put down to the chain or leave unexplained (`SPU0_SECUREP`, `SMPU0` and `SMPU1`
`SECURECTL`, `RCU0_STAT`, `SVECT`, `MSG`, `SMC0`'s bank controls, `EVT_OVERRIDE`, the core words
at `1fc00000` and `1fc09000`, `L1DM_DCPLB_FAULT_ADDR`, `SEC0_SCTL1` and `SCTL19` to `21`), and
a few that show the stage: the CGU, the SEC's global registers, the ports and pin interrupts,
timer 7 (the bootloader's tick), `WDOG0_CTL`, the UARTs' status and the DMC. `sweep.py` refuses a
word that did not read `ok` in that core's read-pass fixture, any SPI's or the OTP's, and any
outside the MMRs and core MMRs. `SEQSTAT` is a core register, not an MMR: no request reads it.
The pass sends only `PING` and its plan's `READ`s or `SREAD`s (the guard refuses anything else):
no `WRITE`, no `RUN`, no hand-over.

The session (`build/unit-session-stage-bootloader`, `-slave` for the slave) logs each request as
sent before it goes and done after: a request that never answered (the unit stopped on it) or
that was sent when the host was lost is left out on `--resume` (its words `hang`), never sent
again. The record files are `build/unit-master-stage-bootloader.tsv` and
`build/unit-slave-stage-bootloader.tsv` (pass `stage-bootloader`, point `bootloader-held`); `compare`
takes the unit's and the emulator's file of the same core.

In emu-xy (`sweep.py emu --stage bootloader [--core slave] --bootloader waffle-boot.ldr --testos
waffle-test-mon.ldr`, about 25 s): the script holds a key at power-on, presses 2, 1, 8 (Developer
mode on, no Host link without hold), sends `HELLO` and `APPROVE` (`pending`), holds the number key
1 for 6 s, then sends the requests. The approval is given, `PING` answers `DEV1`, and every word
reads `ok` on both cores. On the master 128 of the 173 differ from the unit's values under the
test OS: emu-xy's own first stage and the test OS's writes between the two points.

`test_sweep.py`'s `StagePass` covers the list and its refusals, the requests, whole sessions of
both cores against a stand-in held mode (`FakeBootloader`), the session check (`none`, `pending`,
`approved, no hold` and `refused` stop before anything is sent; `trusted` goes on), `PING`
answering `MON1` or Developer mode off, a `not approved` answer then `--resume`, a word that stops
the unit then `--resume` after the power switch (left out, never sent again), a request the host
lost, the guard, a failed bridge word, the dry run opening nothing, and (with `WAFFLE_BOOT_DIR`)
that the frames and the session names are waffle-boot's.

### At the unit (run on 2026-12-20)

Before the unit: `export WAFFLE_BOOT_DIR=...`, `sweep.py plan --stage bootloader` and the same
with `--core slave` (the lists), and the two `emu --stage bootloader` runs.

1. `sweep.py unit --stage bootloader --dry-run`, then with `--core slave`: the words, the
   `SESSION` call and every frame; nothing is opened.
2. Switch the unit on into the boot menu as in "On a unit", step 1, and do steps 1.1 to 1.3 only
   (2, 1 if Developer mode is off, 8). Leave "4 Host link without hold" off: with it on the
   session is `approved, no hold`, which the developer requests refuse.
3. `python3 -I $WAFFLE_BOOT_DIR/tools/hostlink.py approve`: the unit shows the approval screen;
   hold the number key 1 until it is allowed (5 s), and only while that screen shows. The tool
   returns once the unit has answered. (With the
   trusted key in the environment, `hostlink.py auth` gives `trusted` instead.)
4. `sweep.py unit --stage bootloader --bootloader waffle-boot.ldr`: `PING` (`DEV1`), then 41
   `READ`s. Writes `build/unit-master-stage-bootloader.tsv`. If it says the session is not
   approved, or `PING` answered `MON1`, nothing was read: go back to step 2 or 3.
5. `sweep.py unit --stage bootloader --core slave --bootloader waffle-boot.ldr`: 106 `SREAD`s.
   Writes `build/unit-slave-stage-bootloader.tsv`. A row `ffffffff` with `bridge-failed?` is a
   bridge request that failed, not a value.
6. `sweep.py mask` each file before it is kept (`reads.tsv`), then `compare` it with the emulator's
   file of the same core, and set it beside the read pass's fixture by address.

Watch for `THE UNIT DID NOT ANSWER ...`: the unit stopped on that read. Send it nothing else;
switch it off with the power switch and on again, steps 2 and 3 again, and the same command with
`--resume`: that request is left out. A slave word that stops the slave shows as `ffffffff`
(`bridge-failed?`) and the master keeps answering; the slave comes back with the power switch.

## The core timer (`--pass case-coretimer`)

Run on a unit on 2026-12-20 with waffle-boot 0.9.66 (the fixtures
`crates/cli/tests/hw_sweep/unit-master-p2-case-coretimer.tsv`, and the runs before the whole pass,
`-case-coretimer-unarmed` (K0 alone) and `-case-coretimer-k3` (K3 alone)): no difference from
emu-xy under the default. With `--reference-compatible` only the `IMASK` reads differ (`8800`,
the reference's reading; `known-case-coretimer*.tsv`).

A case pass of its own (`cases/coretimer.case`, `build/cases-case-coretimer.bin`) on the core
timer: `TCNTL`, `TPERIOD`, `TSCALE`, `TCOUNT` and its latch, `ILAT` bit 6 (IVTMR). The other
tiers' rows, routines and plans are unchanged.

| Case | Measures | The manual says |
| --- | --- | --- |
| K0 | reads only, not armed: the four registers, `IMASK`, `IPEND`, `ILAT` | the read pass's fixture: all 0, `IMASK` `881f` |
| K1 | 32 samples of `TCOUNT` with `TSCALE` 0; then `EN` cleared, `TCOUNT` read twice 4000 cycles apart | one count a core cycle; held once `EN` is clear |
| K2 | the same with `TSCALE` 3 | one count every four core cycles |
| K3 | one shot, `TCOUNT` 4000: when `INT` sets, then `TCOUNT`, `ILAT`, `INT` written 0, `ILAT` bit 6 written 1 | `INT` at 4000 cycles (1000 SCLK counts), `TCOUNT` stops at 0, `ILAT` bit 6 latched though IVG6 is masked; `INT` sticky until written 0; `ILAT` write 1 to clear |
| K4 | auto-reload, `TPERIOD` 4000: the first two `INT`s | at 1000 and 2000 SCLK counts |

Why this is safe on the test OS. The test OS never starts the core timer: waffle-boot only
stops it (`wb_coretmr_stop`), its `TCNTL` reads 0 in the read pass's fixture, and `EVT6` is the
fault entry. IVG6 stays masked (`IMASK` `881f`), so the timer's interrupt is latched in `ILAT`
and never taken. Three guards keep it that way:

- The routine's armed pre-flight (this tier's build only, `PRECHECK` in `cases.S`; the other
  tiers' builds are byte for byte as before) reads `IMASK` and `TCNTL` and refuses with error 11,
  nothing written, when IVG6 is unmasked or the core timer is enabled.
- The compiler refuses a case of this tier that writes before `check IMASK 0x40 0`, so a case
  also aborts into its restore if IVG6 were unmasked later in a session.
- The list: `TCNTL` keeps bits 4 to 31 clear, `TSCALE` bits 8 to 31, `ILAT` every bit but 6 (a
  write of 1 clears, in supervisor mode, with IVG6 masked, as the PRM asks); `IMASK`, `IPEND`
  and every other core MMR are not on it. The restore puts `TCNTL` back to 0 (stopped, low
  power) before the other registers and acknowledges `ILAT` bit 6 last, on every path.

`writes.tsv` denies the core MMRs (`1fc00000`-`1fffffff`) to every pass. This tier alone lifts
that row (`deny_lifted` in `CASE_TIERS`), and only for its own five `case` rows; a core MMR row of
any other tier is still refused. The routine needs a GP timer for its pin check and its stop at
the end of each case: it is timer 6, never started here (`RUN_CLR` and `STOP_CFG_SET` with its
bit only; PA_11 checked as in `case-timer6`). Its bit, `40`, is also `ILAT`'s IVTMR bit, which is
what the restore acknowledges.

`selftest --pass case-coretimer` runs the real routine (40 checks: the seven of `case-timer`,
with `TCNTL` bit 4, `ILAT` bit 7, `IMASK`, `TMR6_CFG` and `RUN_SET` refused). `test_sweep.py`'s
`CoreTimer` covers the list and the lifted row, the compiler's refusals, the pre-flight (in this
build only; IVG6 unmasked or the timer on refuses with nothing written), unarmed K0 only, and an
armed stand-in session put back.

In emu-xy (`sweep.py emu --pass case-coretimer --timed`): every case `done`, every register put
back. K1 counts 80460 in 80460 cycles, K2 a quarter; K3's `INT` within its 1000 counts, `TCOUNT`
0 and `ILAT` `40`, then 0 after the write; K4's two `INT`s at 1000 and 2000 counts. K0's `IMASK`
reads `8800` in emu-xy against the unit's `881f` (bits 0 to 4 read as set on the unit): an
emulator difference this pass shows.

### The SEC latch case (T12): left out (now `case-sec`)

T12 would measure how a timer request reaches the SEC (`SEC0_SSTAT` of the timer's source, its
pending and active bits). It needs `SEC0_SCTL` written to enable the source, and `SEC0_SSTAT`
written to clear it. The SEC is the test OS's interrupt controller and its fault-to-reset path:
an enabled source raises IVG11 into the test OS's dispatcher, which knows no timer source, and a
wrong write to the SEC's fault registers can reset the chip. Neither can be shown safe from the
routine's side, so `writes.tsv` keeps SEC0 denied to every tier. What can be had without a
write is in `case-timer6`'s U0 (`SEC0_SCTL16` to `19` and `SSTAT16` to `19`, read only).

### At the unit (run on 2026-12-20)

With the test OS started from RAM as under "On a unit", steps 1 to 3.

1. `sweep.py unit --pass case-coretimer --dry-run`: the 8 registers and their kept bits, the pin
   check, the bounds, only K0 in the plan. Nothing is opened.
2. `sweep.py unit --pass case-coretimer --bootloader waffle-boot.ldr --testos
   waffle-test-mon.ldr`: K0 unarmed, writes nothing. Check `TCNTL` 0 and `IMASK` bit 6 clear
   (`881f`). If either is not so, stop: the test OS is not the one this tier assumes.
3. Only with the owner's go for tier `case-coretimer`: K3 alone first,
   `--i-have-the-owners-go-for-tier case-coretimer --cases K3
   --session build/unit-session-core-k3 --out build/unit-master-p2-core-k3.tsv ...` (10 us of a one-shot timer). Expect `K3.end done`, `ILAT`
   `40` then 0, and `held` restore rows.
4. The whole pass with the go, `--first-case-only`, then `--resume`: 5 RUNs, writes
   `build/unit-master-p2-case-coretimer.tsv`.
5. `sweep.py emu --pass case-coretimer --timed ...`, then `compare` the two files.

Watch for error 11 before any write (IVG6 unmasked or the core timer on: nothing written, stop
and report) and the same messages as `case-timer`.

## MDMA0 memory to memory (`--pass case-mdma0`)

Run on a unit on 2026-12-21 (routine `69773c2a4586f4b1`; M7 and M8 refused by its guard, below),
and M7 and M8 again on 2026-12-22 with routine `33d5dc0a232088ca`. A case pass of its own
(`cases/mdma0.case`, `build/cases-case-mdma0.bin`, routine `33d5dc0a232088ca`, plan
`742c7d69b2254826`, M1 alone `cf0cae3c537516e3`, M0 alone `c6e1d570a42af6cf`, M7 and M8 alone
`2acd20f88e59bc40`) on memory DMA
stream 0: DMA16 its source (memory read), DMA17 its destination (memory write) (HRM Table 19-5).
The other tiers' rows, routines and plans are unchanged (their builds are byte for byte as
before; the new code is in this tier's build only). The expectations are the ADSP-BF70x HRM's,
chapter 19: `CFG` Table 19-26, `STAT` Table 19-30, the descriptor sets Tables 19-14 and 19-15, the
start-up and stop rules pp. 768-769 and 773-774, the errors p. 775, the register-mode procedure
pp. 792-793; `SEC0_SCTL` and `SEC0_SSTAT` Tables 8-26 and 8-27. Each case's `predict` lines give
its source; where the manual leaves a choice open, the line says it is emu-xy's choice.

| Case | Measures | The manual says |
| --- | --- | --- |
| M0 | reads only, not armed: both channels' registers, `SEC0_SCTL54`/`55`, `SSTAT54`/`55`, `SEC0_FCTL`, the timers, `WDOG0` | the read pass's fixture: `CFG` 0, `STAT` `6000` (the bus widths), the SEC rows 0, `FCTL` 0 |
| M1 | register mode, 1-D, 32-bit, 1 KiB; `CFG` and `STAT` while running; the time to `IRQDONE`; `SSTAT55`'s pending bit with `SEN` set and `IEN` clear; the write-1-to-clears | `STAT` `6200` running (the unit: `76200`, `FIFOFILL` 7), `6001` done; destination as the source, nothing past it; `PND` set and kept after `IRQDONE` is cleared, cleared by a write of 1; at least 256 SCLK0 counts (MDMA0's ceiling, p. 767); the unit's 2724 within 128 (first 768, the unit bench's 3 cycles a byte); `SSTAT54` pending (the unit: the destination's enable, the source's data request) |
| M2 | 2-D destination: 3 rows of 16 words, `YMOD` 68, so the rows start 128 bytes apart | the rows land with the gaps between them untouched; one `IRQDONE`, at the end (`INT` on Y) |
| M3 | 8-bit elements, 64 bytes, to a destination one byte in | every byte one up; the byte below and the byte after stay 0 |
| M4 | 16-bit elements to a destination two bytes in | as M3 |
| M5 | `MSIZE` 8, 4088 bytes, timed | the bytes as they are; at least 1022 counts; the unit's 5141 within 256 (first 3066) |
| M6 | a stop: the destination's `EN` cleared about 400 cycles after the start of a 2044-byte copy | no `IRQDONE`; the copy stops short (its last word not written); the unit: `STAT` `36000` |
| M7 | descriptor list (`FLOW` 4, `NDSIZE` 4) on both channels | the descriptors' `CFG` loaded, `DSCPTR_CUR` past the set, the 256 bytes copied |
| M8 | descriptor array (`FLOW` 5, `NDSIZE` 3) | as M7, the destination's start from its descriptor (+`400`) |
| M9 | a 32-bit destination at `+2` | an alignment error: `STAT` `6022` (`IRQERR`, `ERRC` 2), nothing written |
| M10 | `INT` 2 (on Y) in a 1-D transfer | a configuration error: `STAT` `6002`, nothing written |
| M11 | the manual's own order: the source enabled first, the destination about 30000 cycles later | the source waits for its partner (`STAT` `6200`; the unit: `76200`), then the copy as M1 |

Why this is safe on the test OS. The test OS does not use MDMA0: its display path is MDMA2
(DMA20/21) and its CRC is on MDMA1 (DMA18); the unit's read pass has DMA16/17 idle (`CFG` 0,
`STAT` `6000`), their SEC sources 54 and 55 disabled (`SCTL` 0) and the fault path off
(`SEC0_FCTL` 0). The guards:

- The routine's armed pre-flight (`PRECHECK`, this tier's build only) refuses with error 11,
  nothing written, unless both `CFG`s read 0, neither `STAT` shows `RUN` or a latch, both `SCTL`s
  read 0 and neither `SSTAT` shows pending or active.
- `writes.tsv`'s `case-mdma0` rows (51): the two channels' address, count, step and pointer
  registers with every start bounded to a 4 KiB range at the bottom of its window and every
  count and step bounded so that the furthest byte stays inside it; the descriptor pointers
  exact; `CFG` with `CADDR`, `TWAIT`, `TRIG`, `TOVEN`, `PDRF` and the reserved bits kept clear and
  `WNR` kept set on DMA17 and clear on DMA16; `SCTL54`/`55` with `IEN`, `FEN`, `ERREN`, the
  priority, group and lock kept clear (only `SEN` and `ES` may be set: the source may pend, it is
  never delivered to the core and never faults); `STAT` and `SSTAT` acknowledged only through
  their write-1-to-clear bits. The descriptor words in memory are on the list the same way (26
  slots, the same masks). `FLOW` 1 (autobuffer, which would never stop) and `NDSIZE` 7 are refused
  by the compiler (the masks cannot exclude a single value).
- A start (`EN` written to either `CFG`) is refused (error 7, the case aborts into its restore)
  unless the case itself wrote every guarded word: both channels' registers and every
  descriptor word, the counts nonzero. A start can never use a value left from before the case.
  One exception since 2026-12-21 (`guard_running` in `sweep.py`, routine `33d5dc0a232088ca`):
  the *other* channel's `DSCPTR_CUR`, while that channel's `CFG` reads `EN` set, need only point
  inside the descriptor sets (`89ff0000`-`89ff00fc`, word aligned). On the unit the destination
  of M7 and M8, enabled first in a descriptor flow, fetched its set at its enable and left
  `DSCPTR_CUR` past it (`89ff0054`, `89ff00d0`), outside that word's exact bound, so the source's
  start was refused and neither case ran (with the exception both ran on 2026-12-22, below). The
  exception is safe: the channel being started is
  always held to the exact value; the other channel has already passed the guard at its own
  start and has fetched its set, whose `CFG` word the masks keep at `FLOW` stop and `NDSIZE` 0,
  so it never reads its pointer again; and the pointer still cannot leave the descriptor block.
  Every address either channel can reach is as before: the data windows `89fe0000`-`89feffff`
  and the descriptor words `89ff0000`-`89ff00ff`. The enable order stays as it was (the
  destination first, as M1): the source first (M11's order) would only move the problem to the
  destination's start, the source's own fetch advancing its `DSCPTR_CUR`.
- MDMA0 is the one DMA that may reach system MMR space (p. 767). With the masks above no
  register or descriptor can hold an address outside the windows.
- The restore, on every path: DMA17's `CFG` then DMA16's put back (0: stopped), then the SEC
  rows (`SEN` off), then the address and count registers, then the `SSTAT` and `STAT` latches
  acknowledged. `ADDR_CUR`, `XCNT_CUR`, `YCNT_CUR` and `DSCPTR_PRV` are written by the DMA, not put
  back; they are left as the last case left them.

`writes.tsv` denies DMA16/17 (`2008c000`-`2008dfff`), the SEC (`20004000`-`20004fff`) and the
load region (`89f00000`-`89ffffff`) to every pass; this tier alone lifts those rows, and only
for its own `case` rows. The scratch windows, `89fe0000`-`89feffff` for the data and
`89ff0000`-`89ff00ff` for the descriptor sets, are above the results area in the test OS's load
region; they are not put back. The data cache is on (`L1DM_DCTL` `20f`, DDR write-through):
every case flushes (`FLUSHINV`) its source before the start and its destination before reading
it, two ops this tier's build adds (`fill`, `flush`; only inside the windows). The routine's timer
is 6, never started (its stop at the end of each case, PA_11 checked as in `case-timer6`).

`selftest --pass case-mdma0` runs the real routine under `emu-xy cost call` (the checks of
`case-timer` with this tier's refusals: a start past its range, `WNR` clear on DMA17, `CADDR`,
`IEN`, DMA18, a start before the guarded words are written, a fill or flush outside the windows;
then every guarded word written in bounds and a start that goes through, the same with one
descriptor word left as a wild value and refused, and a fill's pattern). `test_sweep.py`'s
`Mdma0` covers the list and the lifted rows, every address a case can reach, the compiler's
refusals, the guard table, the other tiers' builds, the stand-in sessions (unarmed M0 only;
every case armed and put back; a stale word refused; a busy channel or a source in use refused
before any write) and the dry run.

On the unit (2026-12-21, waffle-boot 0.9.66, test OS `b11e9a21`; fixtures
`unit-master-p2-case-mdma0{,-m1,-unarmed}.tsv`): M0, M2, M3 and M4 as the manual. M1: `STAT`
`76200` while running (`FIFOFILL`, bits 18:16, is live: 7, full; M1 run alone read `36200`), done
2724 counts after the start, and `SSTAT54` pending as well as `SSTAT55`: the destination's
enable, its source not yet enabled, is the source's peripheral data request (HRM p. 19-36). M5:
5141 counts. M6: the stop works: `STAT` `36000`, no `IRQDONE`, 47 of 511 words written, the
source `76000` after its own stop, 73 words read. M9 and M10: the errors as the manual (`6022`,
`6002`), nothing written; the alignment error's W1C clears `ERRC` with it, the configuration
error stays while the channel is enabled. M11: the source waits with its FIFO full (`76200`),
streams at `16200`, then the copy as M1. M7 and M8: refused at the source's start (above).

M7 and M8 again (2026-12-22, routine `33d5dc0a232088ca`, the same test OS `b11e9a21` started by
ram-boot; fixture `unit-master-p2-case-mdma0-m78.tsv`): both `done`, all 46 restore rows `held`,
every `exact` row as the manual predicts. M7: `DMA17_CFG` `00100223` and `DMA16_CFG` `00000221`
(the descriptors' words), `DMA17_DSCPTR_NXT` the fetched `89ff0040`, `DSCPTR_CUR` past the
five-word sets (`89ff0054`, `89ff0014`), the 64 words copied and nothing past them. M8: the
array's sets from `DSCPTR_CUR` (`89ff00d0`, `89ff0090` after them), `DMA17_DSCPTR_NXT` untouched,
`DMA17_ADDRSTART` the descriptor's `89fe8400` and the 64 words there, nothing at the register's
own start. The unarmed M0 before them read as on 2026-12-21 (its `exact` rows the same; only the
`report` and timer sample values moved; not kept as a fixture). The bootloader on the unit was
waffle-boot 0.9.67 this time; the cases run on the test OS, and the record's `chain` header names
the image given to `sweep.py` (0.9.66's `437f51098485f93e`, the one the other fixtures name).

In emu-xy (`sweep.py emu --pass case-mdma0 --timed`, about 45 s; two runs give the same
records): MDMA0 now follows the unit under `[strict] mdma0_hardware` (on by default;
`docs/devices/dma.md`): every case `done`, every register put back, and no difference from the
unit but M7 and M8, which the unit did not run in that record (`known-case-mdma0.tsv`); against
their own run of 2026-12-22 (`sweep.py emu --pass case-mdma0 --cases M7,M8 --timed`) none
(`known-case-mdma0-m78.tsv` lists nothing for the default). The stream's time is
348 core cycles plus 39.5 an element, fitted to M1 and M5 (two points; M1 2628 counts against the
unit's 2724, M5 5161 against 5141). M7 and M8 run as the manual predicts (the descriptors' `CFG`
loaded, `DSCPTR_CUR` past the set, the words copied), as the unit did. M1 run alone: `FIFOFILL` 7
where the unit read 3 (known: the fill level from one moment to the next is not modelled).

With `--reference-compatible --dma-stat-hardware` (the reference's readings but DMA `STAT`'s, so
that only MDMA0's own model shows) MDMA0 is as before: the time 4000 core cycles whatever the
length (1041 and 1033 counts), the stop not stopping the copy, no errors, the source first
completing alone and M11 copying nothing, no `SSTAT54`: 15 entries of the known list, their
`setting` `reference-compatible`. M7 and M8 alone: no descriptor fetch (`CFG`, `DSCPTR_CUR` and
M8's `ADDRSTART` read as written, nothing copied, `STAT` done): the 12 entries of
`known-case-mdma0-m78.tsv`. Plain `--reference-compatible` also reads `STAT` without its
bus-width fields (`0000` for `6000`).

Counts, against `unit-master-p2-case-mdma0.tsv` (`compare`, no known list): before (tree
`4269bed`) 44 differences (15 rows of M1, M5, M6, M9, M10, M11 and 29 of M7 and M8); after 29
(M7 and M8 alone); the reference-compatible setting with `--dma-stat-hardware` 44, as before.
Against `unit-master-p2-case-mdma0-m78.tsv` (tree `f3082d8`): 0 under the default, 12 with
`--reference-compatible --dma-stat-hardware`.

### At the unit: M7 and M8 again (run on 2026-12-22)

With the test OS started from RAM as under "On a unit", steps 1 to 3 (build `b11e9a21`), and the
owner's go for tier `case-mdma0`. Nothing else in the plan changed (plan `742c7d69b2254826`);
the routine is `33d5dc0a232088ca`.

1. `sweep.py unit --pass case-mdma0 --dry-run --i-have-the-owners-go-for-tier case-mdma0`: check
   the guard line names the running-channel bound on `DMA16_DSCPTR_CUR` and `DMA17_DSCPTR_CUR`.
2. M0 unarmed as below (step 2), then `--cases M7,M8` with the go, `--session
   build/unit-session-mdma0-m78 --out build/unit-master-p2-case-mdma0-m78.tsv`: expect
   `M7.end done` and `M8.end done` and `held` on every restore row.
3. `sweep.py emu --pass case-mdma0 --cases M7,M8 --timed ...`, then `compare`. emu-xy predicts
   the manual's readings (the case file's `exact` rows); a difference is the descriptor model's.

### At the unit (the first run, 2026-12-21)

With the test OS started from RAM as under "On a unit", steps 1 to 3 (it must be build
`b11e9a21`, the one the fixtures name). About five minutes with the owner at the unit.

1. `sweep.py unit --pass case-mdma0 --dry-run --i-have-the-owners-go-for-tier case-mdma0`: prints
   the 51 rows and their kept bits, the pre-flight, the guard, the windows, the 12 cases, the
   frames. Nothing is opened. Without the go only M0 is in the plan.
2. `sweep.py unit --pass case-mdma0 --session build/unit-session-mdma0-m0 --out
   build/unit-master-p2-case-mdma0-unarmed.tsv --bootloader waffle-boot.ldr --testos
   waffle-test-mon.ldr`: M0 unarmed, writes nothing. Check both `CFG` rows 0, both `STAT` rows
   `6000`, `SEC0_SCTL54`/`55` and `SSTAT54`/`55` 0 and `SEC0_FCTL` 0. If any is not so, stop: the
   test OS is using MDMA0 or its sources, or the fault path is armed.
3. Only with the owner's go for tier `case-mdma0`: M1 alone, `sweep.py unit --pass case-mdma0
   --i-have-the-owners-go-for-tier case-mdma0 --cases M1 --session
   build/unit-session-mdma0-m1 --out build/unit-master-p2-case-mdma0-m1.tsv ...` (a 1 KiB copy,
   a few microseconds). Expect `M1.end done`, `held` on every restore row, `DMA16_CFG` and
   `DMA17_CFG` put back to 0.
4. The whole pass with the go, `--first-case-only`, then `--resume`: 12 RUNs, writes
   `build/unit-master-p2-case-mdma0.tsv`.
5. `sweep.py emu --pass case-mdma0 --timed ...`, then `compare` the two files.

Watch for error 11 before any write (a channel busy or a source in use: nothing written, stop
and report), error 7 in an abort row (a start refused by the guard: the case aborted into its
restore; report it, it is a plan fault), and the same messages as `case-timer`. If a case does
not answer (`BLOCK N DID NOT ANSWER`): switch the unit off with the power switch and on again
(the DMA stops with the chip), "On a unit" steps 1 to 3, then step 2 above again (M0 must read
idle) before `--resume`, which leaves the hung case out.

## SEC latching (`--pass case-sec`)

Run on a unit on 2026-12-21 (S0 to S4, then S5 alone on the same boot, joined into one record;
S1 alone first; the unarmed S0 before and after). What T12 above left out, as a tier of its own
(`cases/sec.case`, `build/cases-case-sec.bin`, routine `263ce8e75aaf4e4f`, plan
`743a67435cb80c31`, S1 alone `30a73e260d97f011`, S0 alone `ff84aa127478ab37`): how SEC0 latches one source the test OS never enables. The source is 18,
`TIMER0_TMR7` (HRM Table 8-2), driven by `SEC0_RAISE` and by timer 7's data request. The
expectations are the HRM's chapter 8: `SCTL` Table 8-26, `SSTAT` Table 8-27, `RAISE` Table 8-25,
`END` Table 8-12, the interrupt flow pp. 8-9 to 8-11; timer 7's request a level source (Table
21-2). The other tiers' rows, routines and plans are unchanged.

| Case | Measures | The manual says |
| --- | --- | --- |
| S0 | reads only, not armed: `GCTL`, `GSTAT`, `RAISE`, `END`, `FCTL`, `FSTAT`, SCI 0's registers, the test OS's sources' `SCTL`, source 18's `SCTL` and `SSTAT`, `WDOG0` | `GCTL` 1, `CCTL0` 1, `FCTL` 0, source 18 0; the rest reported |
| S1 | `RAISE` of 18 with `SCTL18` 0 (`SEN` clear); `RAISE` read back | `PND` set (`SEN` gates only the source's input signal); `RAISE` reads 18 (R/W); `PND` cleared by a write of 1 |
| S2 | `RAISE` with `SEN`, level then edge: `PND`, a write of 1 to `ACT`, to `PND`, a raise while pending | `PND` set; `ACT` write leaves it; `PND` write clears it for good; a second raise sets no `ERR` (`ERREN` clear) |
| S3 | `SCTL18`'s `PRIO`, `GRP`, `ES`, `SEN` written and read back | as written; nothing pends |
| S4 | timer 7's request (its latch held set) as source 18's input: level, edge, `SEN` set while the input is asserted | level: a write of 1 to `PND` is undone while the input is asserted, and sticks once the timer's latch is cleared; edge: it sticks at once; an enable with the input asserted pends a level source (and, the unit showed, an edge one: the plan had predicted not) |
| S5 | `SEC0_END` of 18 while pending and not active | `ACT` stays 0, `PND` stays set, no end error (`ERREN` clear), `END` reads 18 |

Why this is safe on the test OS. The test OS enables sources 3 (WDOG0), 48 (UART0 status) and
77 and 78 (USB) only; source 18 reads `SCTL` 0 in the read pass. The guards:

- `writes.tsv`'s `case-sec` rows (17): `SCTL18` with `IEN` (to the core), `FEN` (to the fault
  interface), `ERREN`, `CTG`, `LOCK` and the reserved bits kept clear, so source 18 can pend and
  nothing more; `SSTAT18` through its write-1-to-clear bits only; `SEC0_RAISE` and `SEC0_END`
  with the value 18 only; timer 7's rows as `case-timer2` (`OUTDIS` forced, its pin PA_04
  checked). No `GCTL`, `CCTL`, `FCTL`, `CSID` (no acknowledge) or other source's row: the
  compiler and the routine refuse them.
- The armed pre-flight (`PRECHECK`) refuses with error 11, nothing written, unless `SCTL18`
  reads 0, `SSTAT18` shows nothing pending or active, and `SEC0_FCTL` reads 0 (the fault
  interface off, so nothing can reset the chip); the routine's own pre-flight needs every timer
  stopped.
- The restore, on every path: timer 7 stopped, `SCTL18` put back to 0 (the source off), the
  timer's registers, then timer 7's latches and `SSTAT18` acknowledged. `RAISE` and `END` are
  not put back (a write raises or ends a source): `RAISE` keeps 18, which nothing reads; `END`
  keeps 18 until the test OS's next interrupt writes its own.
- Interrupts stay on through every case: the test OS's USB and UART go on, which is why SCI 0's
  `CPND`, `CACT` and `CSID` are reported, never ruled.

`writes.tsv` denies SEC0 (`20004000`-`20004fff`) to every pass; this tier lifts that row for
its own rows only. `selftest --pass case-sec` runs the real routine with the timer refusals of
`case-timer` and the SEC's (`RAISE` or `END` of 77, `SCTL18` with `IEN`, `FEN`, `ERREN` or
`LOCK`, `SCTL77`, `FCTL`, `GCTL`, `CCTL0`). `test_sweep.py`'s `Sec` covers the rows, the
compiler's refusals, the pre-flight, unarmed S0 only, an armed stand-in session put back and the
dry run.

On the unit (2026-12-21; fixtures `unit-master-p2-case-sec{,-s1,-unarmed,-unarmed-after}.tsv`):
S0, S2, S3 and S5 as the manual (S5: `SEC0_END` of a pending, inactive source changes nothing,
`END` reads back `12`). S1: the raise with `SEN` clear pends (`SSTAT18` `100`) and `RAISE` reads
back `12`, as the manual. S4: a level source re-pends at once after a write of 1 while timer 7's
latch is set (steps 24 and 27), and setting `SEN` with the input asserted pends the source, edge
(step 63, where the plan had 0) and level (65). The unarmed S0 after the armed cases read
`RAISE` `12`, left by them.

In emu-xy (`sweep.py emu --pass case-sec --timed`, about 20 s; two runs give the same records):
the SEC now follows the unit under `[strict] sec_hardware` (on by default,
`docs/devices/sec.md`): a software raise is not gated by `SEN` and `RAISE` reads back; timer 7's
latched request is source 18's input, so the level and enable rows read as the unit's. Every case
`done`, every register put back, no difference from the unit.

With `--reference-compatible --gp-timer-hardware` (as `case-timer2`; without the GP timers' rules
timer 7's first request comes one period late, about 20000 counts in place of 4000) the SEC is as
before: S1's raise dropped and `RAISE` reading 0, S4's W1C sticking and the enable pending
nothing: 6 entries of the known list, `reference-compatible`.

Counts, against `unit-master-p2-case-sec.tsv` (no known list): before (tree `4269bed`) 6
differences (S1 steps 11 and 12, S4 steps 24, 27, 63, 65); after 0; reference-compatible with
`--gp-timer-hardware` the same 6.

### At the unit (the run of 2026-12-21)

With the test OS started from RAM as under "On a unit", steps 1 to 3 (build `b11e9a21`). About
three minutes with the owner at the unit.

1. `sweep.py unit --pass case-sec --dry-run --i-have-the-owners-go-for-tier case-sec`: the 17
   rows and their kept bits, the pin check, the pre-flight, the 6 cases, the frames. Nothing is
   opened.
2. `sweep.py unit --pass case-sec --session build/unit-session-sec-s0 --out
   build/unit-master-p2-case-sec-unarmed.tsv --bootloader waffle-boot.ldr --testos
   waffle-test-mon.ldr`: S0 unarmed, writes nothing. Check `SEC0_FCTL` 0, `SEC0_SCTL18` and
   `SSTAT18` 0, `GCTL` and `CCTL0` 1, and that `SCTL3`, `SCTL48`, `SCTL77` and `SCTL78` are the
   test OS's (`5`, `305`, `405`, `405` in the read pass). If `FCTL` is not 0 or source 18 is not
   0, stop.
3. Only with the owner's go for tier `case-sec`: S1 alone, `--i-have-the-owners-go-for-tier
   case-sec --cases S1 --session build/unit-session-sec-s1 --out
   build/unit-master-p2-case-sec-s1.tsv ...` (one raise of a disabled source). Expect `S1.end
   done` and `held` restore rows.
4. The whole pass with the go, `--first-case-only`, then `--resume`: 6 RUNs, writes
   `build/unit-master-p2-case-sec.tsv`. S5 (the one `SEC0_END` write) runs last; to hold it
   back, give `--cases S0,S1,S2,S3,S4` and run S5 alone after looking at the rest.
5. `sweep.py emu --pass case-sec --timed ...`, then `compare` the two files.

Watch for error 11 before any write (source 18 in use or the fault interface on: nothing
written, stop and report) and the same messages as `case-timer`. If a case does not answer:
power switch off and on (the SEC resets with the chip), "On a unit" steps 1 to 3, step 2 again
(S0 must read as before), then `--resume`.
