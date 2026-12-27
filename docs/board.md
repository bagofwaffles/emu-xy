# The board

`crates/board` is the OP-XY, and with `[board] device = "op-1-field"` the OP-1 Field
(["The OP-1 Field"](#the-op-1-field)), built on the `bus`, `devices`, `rom` and `trace` crates and generic
over `Cpu`. It has two kinds of board: the **OS board** (`board::os`, the later sections), which
runs a bootloader (by default the downloaded waffle-boot, "Boot source" below) and the OS on both
cores, and the **bootloader comparison board**
(`board::Board`, the sections up to "Outputs"), which runs the whole bootloader image from
`_start` the way the reference boot emulator does, so that a comparison of the two runs' logs
finds no difference. The reference is the maintainers' whole-image emulator; it and the
reference runs are not public, and the tests that need them skip without them.

## Structure

- `board::Board::new(cpu, &BoardFile, Scenario, out)`: a `SystemBus` over the BF703 map with the
  bootloader subset of devices (`devices::bootloader::install_with`: SEC, GPIO, PINT, DMA, timers,
  UARTs, SPI0, SPI2 with the flash and its window, the status defaults), the bridge stand-in on
  the master's SPI0 (`board::bridge`, below), the UART peers and injects of the scenario, the name
  table for `trace.log`, the region images and the spliced image's patches loaded into both the
  core's RAM and the bus's, the reset state and the scenario's registers, the ROM (an image under
  `$OPXY_IMAGES/rom/`, else the functional model trapped at the ROM range), and the step
  controller that drives the reference emulator's iteration. `Board::run` loops the core until
  the scenario ends; `finish` writes the outputs.
- `board::scenario::Scenario`: a reference run's `<run>.json` beside its run directory, every key
  it reads (`entry`, `regs`, `max_steps`, `max_mmr`, `flash`, `inputs`,
  `read_or`/`read_and`/`mmr_init`, the time parameters, `dma_sid`/`dma_sink`, `stop`/`stop_after`,
  `stub`, `boot_kernel`, `check_regions`, `dump`, `pint`, `bridge`, `uart_peer`, `inject`,
  `patches`, `guard`, `stack`). Keys the board does not act on are listed in `Scenario::ignored`
  (`out`, `progress`, `rom_extra`, `watch`); a `stub` with `load_file` and a C-only
  `patches.json` are refused.
- `board::BoardFile`: the TOML board file, `[images] regions` (the region table of the image),
  `[names] functions`/`rom` (the function and ROM tables), `[paths] root` (the root the
  scenario's relative paths are under), `[rom] i64_div_remainder`, and `[cpu]`, `[run]`,
  `[program]`, `[trace]` and `[scenario]` for `emu-xy run` ([cli.md](cli.md)).
- `board::runner`: the reference emulator's step loop as a `StepController` (`Sim`,
  `Controller`), the request protocol between the controller and `Board::run`, the `BoardBus`
  wrapper that feeds the time policy from MMR accesses.
- `board::names`: the name table (`functions.tsv` with namespaces stripped and `-` rows skipped,
  `bf70x_rom.tsv`, `_start` at the entry, the spliced image's `new` map and `syms`), `where`
  (`gcc:<sym>+off` inside the blob).
- `board::bridge`: the slave CPU's half of the SPI bridge, a port of the reference emulator's
  `[bridge]` responder.
- `board::json`, `board::toml`: the two small readers (no dependencies).

## How the run follows the reference

The reference emulator steps one instruction at a time and, around every step, applies its
model: stops, at most one device event, the interrupt check, injects, `trace.log` names, stubs,
the boot kernel, the ROM model, the `RTI` pseudo-step, the `CYCLES` read, the quiet fallback;
after the step the spin detector. The board does the same through the core:

- **`StepController`** (`cpu_api::step`): the core calls `before(&StepInfo)` before every
  instruction with the pc, the kind of step (executed, resumed after a stop, interrupt taken,
  other), `ILAT`/`IPEND`/`IMASK`, whether the instruction reads `CYCLES`, is an `RTI`, and
  whether the last one wrote `CYCLES`. The controller runs the reference's iteration in that
  order (`runner::PHASES`) and answers with `StepAction { stop, cycles }`: `stop` makes the core
  exit with `Exit::Breakpoint(pc)` so `Board::run` can act (fire an event, inject, stub, service
  the ROM model, end), after which the core resumes at the same pc and the controller continues
  the iteration where it left off (`Sim::resume`); `cycles` is the value the instruction reading
  `CYCLES`/`CYCLES2` must see, written by the core before it executes.
- **CYCLES.** The guest's counter is not the core's instruction count: it is the time policy's
  time (`devices::time::TimePolicy`, [devices/time.md](devices/time.md)), handed to the core per
  read through `StepAction::cycles`, and a guest write of `CYCLES` sets the time
  (`StepInfo::wrote_cycles`). The mechanism was chosen over a bus-side `CYCLES` MMR because
  `CYCLES` is a core register (no bus access) and over an instruction hook because the value
  must be in place before the instruction executes.
- **Time** is a cycle count. Devices are configured at `M1_CLOCK_HZ` = 1 GHz so that one timeline
  nanosecond is one cycle and the reference's constants (`mmr_read_cycles` 40, `idle_cycles`
  400,000, the DMA completion 4,000, the timer period in SCLK ticks × 4, the bridge's
  `rise`/`fall`/`exec`) convert without rounding. The policy's rules are in `devices::time`'s
  module doc; the board feeds it every MMR read (+40), every `IDLE`, every `CYCLES` read
  (+`cycles_read_cycles`), the read signature and write count of every RAM access
  (`Hooks::mem`), the fetch of every instruction as a pseudo-read unless it is the instruction
  just parsed (the reference's one-entry instruction cache), and every backward branch (the spin
  detector). Where the reference `continue`s without a step (interrupt entry, `RTI`, stubs, the
  ROM model, the boot kernel) the board does not count a spin-detector branch either.
- **Events** fire from the controller at the top of an iteration when the policy says so (due,
  idled, quiet, or the `blocked` rule for IVG11), one per iteration, as `Request::FireEvent`;
  `Board::run` pops the timeline's head and fires it.
- **Interrupts** are the core's own (the CEC rules); the board's lines `interrupt <lv> -> <evt>`,
  `rti`, `raise <n>`, `idle` are written by the controller or the core's events in the
  reference's wording.
- **Depth-first notifications.** The reference's device model is Java method calls, so a DMA
  completion's consequences (the bridge's handler, the SPI0 status latch) are logged before the
  completion's own interrupt line. `SystemBus::drain_outbox` delivers nested notifications
  depth-first for the same order.

### RAM a core keeps itself

A core may keep the guest RAM itself (`Cpu::own_ram` is `Some`; no core in this
workspace does, but a core with a JIT that reads and writes its own memory directly would). The bus's RAM buffers
are then a mirror kept for the devices and the dumps: every guest store reaches it through
`Hooks::mem` (`SystemBus::mirror_store`), and every write a device or the ROM model makes
through the bus is in the bus's record of RAM written behind the core's back, which the board
(master and slave) hands to the core as bytes (`set_ram_write_log(true)`,
[interfaces.md](interfaces.md), "RAM written behind the core's back"); the core drains it
(`Bus::drain_ram_writes`) and evicts code it compiled from the written range. The images and
patches are loaded into both at `Board::new`. A core that does not keep its own RAM
(`own_ram()` is `None`, cpu-bf) simply uses the bus's: `Board::run` hands it the record as
`Cpu::invalidate` ranges (`SystemBus::invalidate_ram_writes`) before each `Cpu::run`, which also
keeps the record (every core store is in it) from growing.

## The bridge stand-in

On one core (`Board::new`; see "Two cores" for `Board::with_slave`), the
master's SPI0 talks to `board::bridge`, a port of the reference's `[bridge]` responder: a device
with no registers that the DMA tells when DMA4 (requests) and DMA5 (replies) complete, the GPIO
when the chip select PC11 is released (`Gpio::add_set_listener`) and the PINT when PA6's falling
edge is armed (`Pint::add_inv_set_listener`); two `DmaEndpoint`s, DMA4's collecting the request
bytes and DMA5's supplying the queued reply (`DmaEndpoint::rx`, a memory-write transfer filled
by the peripheral side). It drives PA6 (ready) and PC5 (attention) through the GPIO's input
tokens and schedules its edges and the finishing of io requests on the timeline. The eMMC is
partition images with a write overlay, the file system an in-memory tree loaded from the
scenario's `fs` directory. Its lines (`bridge req …`, `bridge slave released`, `bridge reply
short …`) are the reference's.

## Two cores

`Board::with_slave(master_cpu, slave_cpu, …)` builds a second core (`CoreId(1)`) on its own
`SystemBus` (`board::slave`). It carries the bootloader devices as the slave's firmware sees
them:
- SEC, GPIO, PINT, timer, DMA and UART;
- SPI2 as `devices::spi::Spi` in `Role::Slave` on the link, with DMA8/9 paced by it and SEC
  source 0x2d retiring it.

The parts of the bridge are wired as follows:
- **The master's SPI0.** It sends every byte to `devices::bridge::LinkPeer` instead of the
  stand-in above. `scenario.bridge` is ignored in this mode.
- **The slave's ROM.** It runs on the functional model (`rom::RomCore`), with
  `RomModel::with_link(RomLink)`, `RCU0_STAT = 0x200` (boot mode 2, SPI slave; HRM Table
  35-16) and its first instruction at the reset vector `0x04000000`.
- **The slave's kernel.** It takes SPICMD 0x03 first (HRM 36-27, Table 36-24) and then the
  LDR stream.
- **The wires.** `PinMirror`s carry them ([devices/bridge.md](devices/bridge.md)):
  - slave PA4 to master PA6 (ready; low while PA4's FER hands it to SPI2);
  - slave PB2 to master PC5 (attention);
  - master PC11 to slave PB15 (the chip select).
- **The straps.** The slave's PA2 strap is low and the master's is high, which is how the
  bootloader's `read_board_straps` tells the two cores apart.
- **Initial levels.** Every wire starts high on both sides. A mirror reports only a change of
  level (`Gpio` listeners fire on a changed `PORT_DATA` or FER). If the slave's PA4 started low,
  the ROM's first "ready" (`DATA_CLR`) would change nothing, and the master would wait for PA6
  forever in `bfs_wait_ready`.

### Quantum and ordering

- **Who drives what.** The step controller (`sim.policy`) drives the master only. The
  master runs in slices of at most `MASTER_SLICE` = 20,000 cycles. After each slice, the slave
  runs until its clock reaches the master's policy time.
- **The slave's quantum.** The slave runs in fixed quanta of `slave::QUANTUM_NS` = 10,000 ns
  (10,000 cycles at its 1 GHz CCLK). A quantum is cut short at the slave's next due event and
  at the limit, so slave events fire at their exact times. An idle slave (IDLE, or the ROM
  waiting for bytes) skips straight to its next event or to the limit.
- **Order.** The slave is always at or behind the master, never ahead.
- **Events across the cores.** Each core's `Timeline` holds the events addressed to the other
  core until they are moved:
  - **Master to slave.** `BoardBus::route` moves them after every MMR access and every
    untraced access, and again after each slice. They land in the slave's future, at their
    exact time.
  - **Slave to master.** `Slave::run_until` hands them back (`Timeline::take_core`), and the
    board schedules them on the master with `schedule_at`, which clamps a past time to now.
    Such an event can arrive up to one master slice late. The hold run passes with this
    error; a test that needs it exact must shrink `MASTER_SLICE`.
  - **Cancelling.** A moved event cannot be cancelled by the core that scheduled it, because
    its key belongs to the other timeline. Nothing in the hold run needs that, but a device
    that cancels a cross-core edge will need a new mechanism.
- **Yields.** If the master's ROM model returns `Wait`, the slave runs one quantum and the
  master retries. Without a slave, `Wait` ends the run (`rom wait`).
- **End of the run.** When the slave ends (a stop-at function, its instruction cap, or a ROM
  stop), the master stops with `slave ended`. When the master ends first, the slave runs on
  alone until it ends, and `RunResult::slave` reports it.
- **Determinism.** Two runs give identical master and slave `mmr.log` and `trace.log`.
- **Outputs.** The slave's files go to `out/slave/`: `mmr.log` and `trace.log`.

## From reset

`Scenario::from_reset` turns a `_start` run's json into the same run from the master's reset
vector: entry `0x04000000`, the reset registers, no `stop`/`stop_after`, and of `mmr_init` only
`RCU0_STAT` (`BMODE` = 1, SPI master boot, HRM Tables 35-16 and 36-21); `read_or`/`read_and`
stay. The board file has no `[images] regions`, so memory starts empty. The functional ROM
([rom.md](rom.md)) boots spiboot from flash offset 0 through SPI2's memory-mapped window,
spiboot runs on the core, reads the selector and calls
`adi_rom_Boot(0x40088000, 0, 0, NULL, 0x207)`; the model loads slot 1, calls its INIT block and
starts `_start`. `Board::set_stop_at_boot_handover` ends the run there (`rom handover 11a00000`);
`RunResult::rom_handovers` has each hand-over's registers, time and line count
(`rom::Handover`, `RomModel::last_handover`), `Board::set_mmr_probe` reads MMRs at the end.

Registers at `_start` against a run started there: R/P/I/A1/ASTAT/FP/USP hold scratch from
spiboot and the INIT stage (the reference starts from zeros; `_start` writes before it reads);
LT/LB come from the INIT stage's own loops; RETS = `RESUME` (the kernel's return address); RETI
from spiboot's last interrupt; SYSCFG = `0x306` (spiboot's CRT); CYCLES (time has passed). At
the INIT call only, IPEND/IMASK = spiboot's IVG15 context (`0x8000`/`0x8800`) where the
reference's INIT run starts at reset level: the model calls the INIT block from `adi_rom_Boot`
in its caller's context, which is HRM unverified. At `_start` IPEND = 2, IMASK = ILAT = 0,
LC = 0, SP = `0x11b01ff0`, as in the reference. Not preset by the reference and different
here: `DMA9_XMOD`/`YMOD` = `0x12345678`/0 (spiboot's display timestamp, which the bootloader
reads). The `trace.log` names during spiboot are the bootloader's table's (spiboot has none), so
they are not meaningful there.

## Outputs

In the output directory: `mmr.log` and `trace.log` ([trace_formats.md](trace_formats.md)),
`spi0_tx.bin` (every byte the master sends on SPI0, the slave-boot oracle), the `dma_sink`
captures (`uart0_tx.bin`, `uart1_tx.bin`, `spi0_dma_tx.bin`), `dump_<addr>.bin` for each `dump`
range, `guard.log` (`blob-write`/`blob-pointer` lines: writes into the `guard` range and 32-bit
stores of a blob address outside the stack and the patched entry windows that differ from the
original image's word, each with `where` of the writer), and `end.json` (the end, steps, pc,
`where`, `rets`, time, line counts, `IPEND`/`IMASK`, the last 40 function entries, the
`check_regions` results, plus the board's own `instructions`, `seconds` and `regs`). `rom.log` is
not written.

## Running the comparison

`emu-xy run` runs a scenario from a board file with a `[scenario] run = "<run dir>"` key
([cli.md](cli.md)); `<run dir>` is a reference run directory with its `<run>.json` beside it. A
board file for it looks like this (`<root>` is where the region table, the name tables and the
scenario's relative paths live):

```toml
[images]
regions = "<root>/regions.tsv"
[names]
functions = "<root>/functions.tsv"
rom = "<root>/bf70x_rom.tsv"
[paths]
root = "<root>"
[rom]
i64_div_remainder = false
[scenario]
run = "<run dir>"
```

`crates/cli/tests/golden.rs` runs the two reference scenarios (`hold_ui3/orig`, the original
image through the slave boot, the bridge and the UI hold-off; `boot_real5/spliced`, a patched
image) on both `cpu-bf` tiers and compares the outputs with the reference runs using the
maintainers' comparison script, unchanged and never loosened. It needs `OPXY_REF_DIR` (the
maintainers' reference tools) and the reference runs (`M1_HOLD_REF`, `M1_BOOT_REF`) and prints
`SKIPPED` without them. Debug aids, none of which changes any output: `M1_PROGRESS=n` (a line
per n steps), `M1_DEBUG_EVENTS=<mmr line>` (every event, cycles-read and spin decision from that line on), `M1_REGTRACE=lo-hi` with
`M1_REGTRACE_FROM=<mmr line>` (the registers after every instruction in a pc range),
`M1_BUDGET=n` (stop after n steps), `M1_HOT=1` (the function at every 4096th step).

One divergence from the `rom` crate's default is deliberate: the reference's `i64_div` and
`u64_div` models leave R3:R2 alone where the `rom` crate, as a unit, returns the remainder there
(and the unit's results for a divisor of 0, [rom.md](rom.md)); the board
file's `[rom] i64_div_remainder = false` selects the reference's behaviour for the comparison
(`RomModel::with_i64_div_remainder`). The step counts differ from the reference's by its
pseudo-steps (interrupt entries, `RTI`, stubs, ROM calls are iterations there); `end.json`'s
`steps` is the reference's count and `instructions` the core's.

## Observers (`board::os::Observers`)

The OS board runs the same guest whatever watches it. What watches it is chosen by the caller
when the board is built (`OsBoard::new(.., obs)`, `os::board_from_file(.., obs)`), and nothing
is watched unless the caller asks: a hook nobody consumes is not installed, so it costs nothing.

| Observer | Asked for by | Installs | Feeds |
| --- | --- | --- | --- |
| `report` | `emu-xy run` with an output (`--out`, `--snapshot-at`, `--record`, `--replay`, a file `[io]` asks for, `[os] log_from_ms`); the tests that read the marks | the function-entry hook, the MMR hooks (the core's and the bus's), the ROM-call observer, the backing-store audit from `ram_boot` on | `os_report.txt`, `mmr_*.tsv`; in `os_io::run_file_with` also the screen hash (`screen.txt`), the audio levels and peaks, the LED changes, `inputs.txt`, `display.txt` and the end digest (`os_snap::Digest`, with its audio hash) |
| `stall` | a run with a stall window it can reach | the function-entry hook | `End::Stall`: no core entered a function new to it for `stall_ns` of guest time |
| `log` | `[os] log_from_ms` (with `report`) | the entry and MMR hooks | `master.log`, `slave.log` |
| `stats` | `EMU_XY_STATS` (read once, when the board is built) | the entry and MMR hooks | the `marks:` and `mmrtop` lines on stderr |
| `link` | with `report` (`Observers::REPORT`) | the capture on the master's DMA model (`Dma::set_link`, `devices::link`): every UART0/1 byte on either path, no core hook | `link.log` (`os_io::run_file_with`, `OsBoard::link_log`; [cli.md](cli.md) "Outputs") |

`Observers::NONE` is the plain run: the window (`crates/frontend/src/os.rs`) and `emu-xy run`
of an `[os]` board with no output ([cli.md](cli.md)). `Observers::REPORT` is `report` and `stall`
with `log` and `link`. One hook is not an observer and is always installed: with
`[os] fine_policy = "window"` the MMR hooks mark bridge MMR writes, which open fine windows and
so shape the schedule; with the default `"events"` policy the windows follow the bridge's own
state and the marks are only counted (`both_marked`, `EMU_XY_STATS`). Under `"events"`, `[os] fine_idle_us`
closes a window that only wires left off rest hold open once the bridge has been still that long
in guest time ([devices/bridge.md](devices/bridge.md), "Idle close"); like the window, where it
closes depends on the quantum size. The machine's event hook
(a bridge SPI event marks activity) is cheap and stays.

**Exactness.** No observer feeds the guest: the cores report a function entry after the
block's flags and cycles are stored, from the same point with or without the hook
(`cpu-bf` `emit::func_entry`, `h_entry`), and an MMR hook only sees an access the bus has
already served. The translator keys a block on whether the entry hook is installed
(`codecache::key`), so blocks compiled for a plain run are cached apart from a report run's.
The schedule, the guest's state and `os_report.txt` are the same with any set of observers
whenever they are produced; a test builds one board with none and one with `REPORT` from the
same snapshot and compares the machine's snapshot and counters after the same run
(`crates/cli/tests/os_observers.rs`).

**What a plain board does not keep.** The progress marks are diagnostics, filled by the hooks.
Without the entry hook a core's `os_ns` (when it entered `ram_boot`) and `last_new_ns` (the
stall detector's last new entry) stay at what the board was built or restored with, and the
backing-store audit is not started; these three are in `OsBoard::snapshot` and `state_hash`, so
the CLI takes snapshots, records and replays only with `report` on (its snapshot bytes are
unchanged), and the window saves the machine's snapshot alone ([frontend.md](frontend.md)). A board
without `stall` never ends with `End::Stall`; `run`'s `stall_ns` is not looked at.

**The stall window of a plain run.** With the report on, the stall window is `[os] stall_ms` or
its default (`os::default_stall_ms`: 2000 ms on the `timed` and `model` tiers, whose time is a
unit's, 200 ms on the others). A plain `emu-xy run` watches for a stall only when the board
file sets `stall_ms` and the window can close before the run's limit (`stall_ns <= limit_ns`):
a stall needs `now - last_new >= stall_ns` and `last_new >= 0`, so a run whose guest time stays
below `stall_ns` cannot stall. Should a plain run without the stall observer still end at or
past `stall_ns` (a last quantum or time skip past the limit), the CLI stops with an error
naming the report run instead of returning an end that might differ from it. A plain run with
`stall_ms` unset has no stall detector; its end is the limit, a halt, or a stuck machine.

## The per-quantum path

A boot's fine windows run about 16 M quanta in 6 s of guest time, two turns each, so the work
around a turn is paid tens of millions of times. What keeps a quantum and a turn cheap, none of
it guest-visible (the `schedule:` line and `os_report.txt` are unchanged by it):

- **The timeline is lent by a pointer swap.** `Machine` and each `SystemBus` hold the timeline
  boxed; a turn (and `with_bus`, `run_core`) lends the machine's to the core's bus with
  `SystemBus::swap_timeline` and takes it back the same way, so no turn builds or drops a
  timeline.
- **The next due time is a field.** `Timeline` keeps the first key's due time beside the queue,
  updated by `schedule_at`, `cancel`, `pop_due`, `take_core` and `read_from`; `peek_due` (asked
  at each quantum's start, for each turn's overrun cap, and by every yield test of a solo run)
  reads it, and `pop_due` answers "nothing due" from it. It is not in a snapshot, and two
  timelines with the same queue have the same value (`timeline.rs`
  `first_due_follows_the_queue` checks it against the queue through every operation and a
  snapshot round trip).
- **The edge signal is armed, not handed over.** `Machine::set_edge_signal` (and `add_core`)
  give every bus the flag once, disarmed; a turn the signal may end arms its bus
  (`SystemBus::arm_yield_edge`) and disarms it after, with no `Rc` clone and drop per
  turn. The flag is lowered at every turn's start.
- **What only a step or a breakpoint needs is read only then.** The pc and the instruction
  count before a turn are read only for a step, and the breakpoint and step handling after a
  turn is out of line (`Machine::stop_in_turn`); a plain turn makes three fewer calls through the
  core's `dyn Cpu`.

The board's own loop (`OsBoard::run_inner`): its per-quantum reads (the policy,
both cores' bridge marks, the halt test, the marks for `until` and the stall test) feed the
`schedule:` and `windows:` lines or the run's end, and together they are under 1.5 % of a boot.

## Boot source (`board::boot`)

The OS board's master boots from its 1 MiB SPI flash. Where that flash comes from is the board's
**boot source**, one of three:

| Source | Board file | Command line | The flash |
| --- | --- | --- | --- |
| the downloaded waffle-boot (default) | neither key, or `[images] bootloader = "waffle-boot"` | `--bootloader waffle-boot` | built around waffle-boot |
| a bootloader of your own | `[images] bootloader = "PATH"` | `--bootloader PATH` | built around the file, an LDR stream |
| a unit's SPI flash image | `[images] flash = "PATH"` | `--flash PATH` | the file, 1 MiB, as dumped |

`flash` and `bootloader` together are refused. The command-line options (`emu-xy run`,
`emu-xy precompile`, `emu-xy-gui`) replace the board file's source; at most one is given.

**waffle-boot** (<https://github.com/bagofwaffles/waffle-boot>) is an open-source, clean-room
bootloader for the OP-XY, GPL-2.0-or-later. emu-xy does not ship it: the user downloads it, and
only when asked (`emu-xy fetch-waffle-boot`, or the window's Settings tab, `docs/frontend.md`
"Settings"). `cli::fetch` asks the GitHub API for the latest release, downloads its
`waffle-boot.ldr`, checks it against the release's `SHA256SUMS` (else the asset's `sha256:`
digest), checks that it is an LDR stream that fits a slot, and only then writes it, with a
`release.txt` (tag, SHA-256, release page), into `waffle-boot/` of the per-user folder
(`board::boot::config_dir`: `$EMU_XY_CONFIG_DIR`, else `~/Library/Application Support/emu-xy` on
macOS, `%APPDATA%\emu-xy` on Windows, `$XDG_CONFIG_HOME/emu-xy` or `~/.config/emu-xy`
elsewhere; the window keeps its key map, settings and storage there too). Fetching the release
that is already there downloads nothing. A board whose source is waffle-boot with none
downloaded fails to build with `board::boot::NOT_DOWNLOADED`, which says what to do.

**The built flash** (`images::flash::build`): everything erased (`0xFF`) except

- offset 0: the emulator's own first stage (`images::first_stage`), in place of the unit's own,
  which is not ours to ship. The boot ROM loads it as it loads any first stage; it reads the
  selector's index through SPI2's window and calls `adi_rom_Boot(0x40000000 + slot, 0, 0, NULL,
  0x207)` for slot 0 (index 0) or slot 1. It takes only the trusted path: it never checks a
  slot's record or CRC and never writes the selector, so a selector with `verified` ≠ 1 boots
  its slot unchecked. It is padded to the length and CRC-32 by which waffle-boot tells an
  OP-XY's first stage (waffle-boot's specification, S-18.003), so waffle-boot identifies the
  unit as an OP-XY; for an OP-1 Field, to those of an OP-1 Field's first stage
  (`first_stage::ldr_for`).
- `0xD000`: the selector `{0, 1}`: slot 0, trusted.
- `0xE000`/`0xF000` and `0x10000`/`0x88000`: the bootloader in both slots, each with its record
  `{crc32, length, 0xb004}`.
- the metadata record at `0xC000` stays erased; its readers take a zeroed record.

The bootloader's writes to the flash (settings, start logs, installs) land in the flash model and
are lost at exit unless a run writes `flash.bin` ([cli.md](cli.md), "Outputs"); give that file
back as `[images] flash` to keep them.

**The peers' check byte.** With a built flash and none of the `[os] crc` keys, the PSoC and
Nordic peers compute their check byte (`crc = "s06"`, "The peers' check byte" below;
`BoardFile::peers_compute_crc`): the table they would otherwise look for is the factory
bootloader's. A flash image keeps the table lookup, so its snapshots' config hash is unchanged.

**Names.** The bootloader's name table (`[names] functions`) belongs to the bootloader it names:
leave it out with waffle-boot. The report's OS part (`Marks::os_ns`) starts at the table's
`ram_boot`, or, with no `ram_boot` in the table, at the end of the turn in which the core's ROM
finished an `adi_rom_BootKernel` load (`OsBoard::os_loaded`): the OS, for any bootloader that
loads it through the ROM. From there `[os] functions` names the entries, as before.

Tests: `crates/cli/tests/boot_source.rs` (all three sources; waffle-boot "downloaded" from a fake
release on 127.0.0.1 serving `$WAFFLE_BOOT_LDR`; needs `OPXY_IMAGES`), `crates/cli/tests/fetch.rs`
(the fetch against fake releases: install, already current, newer, no sums, wrong hash, bad
image, no server), the unit tests of `board::boot`, `images::first_stage`, `images::flash`'s
`build` and `cli::fetch` (SHA-256 vectors).

## The OP-1 Field

`[board] device` in a board file names the unit: `"op-xy"` (the default) or `"op-1-field"`
(`images::Model`). It applies to the OS board only. A run of the OP-XY with the key is the run
without it, snapshots included; an OP-1 Field snapshot does not load on an OP-XY.

The OP-1 Field has one BF703, which does the work of the OP-XY's two. Its board is the
master's, with these differences (observed in its OS 1.7.6 where nothing else is said):

| Part | On the OP-1 Field |
|---|---|
| CPU | one, `CoreId` 0, named `master`; no bridge, no `slave` in the outputs |
| eMMC | on the CPU's own RSI |
| Codec, I2C devices | on the CPU's own SPORT0 and TWI0: the OP-XY's codec, amplifier and headphone DAC, an FM radio chip (`devices::fm`) and an Apple authentication chip that identifies itself and signs nothing |
| Display | the same panel; its D/C line is PA11, not PA5 |
| Backplane | 58 keys without LEDs in place of 72 with them, and messages of its own for the LED bar and the status LED ([devices/psoc.md](devices/psoc.md), "The OP-1 Field") |
| Built flash | the emulator's first stage has the length and CRC-32 by which waffle-boot tells an OP-1 Field ("Boot source") |
| OTP | without `[os] otp`, item 1 is a made-up serial number: the OS stops on an assertion without one |

It boots its own bootloader and waffle-boot (`crates/cli/tests/op1_field.rs` starts it, plays a
note and continues a snapshot). Its first start sets up the storage and copies the
factory content, as the unit's does.

Not modelled: radio reception (the chip takes its commands and finds no station), Apple's
authentication, and what no measurement on an OP-1 Field has confirmed. The measured register
behavior below was read from an OP-XY and applies here because the chip is the same.

## The TX-6

`[board] device = "tx-6"` is not a board of this crate but a machine of its own, which the window
runs ([frontend.md](frontend.md), "The TX-6"). The board file says what it starts with
(`board::Tx6Section`), and `[os]` is refused in it:

```toml
[board]
device = "tx-6"
[tx6]
firmware = "firmware"   # a firmware folder: blackfin/bin/ and ble/bin/
flash = "flash.bin"     # or a unit's whole 2 MiB SPI flash
```

One of the two is needed. With both, the flash is the dump's and the second processor's firmware
the folder's.

## The OS board's I/O (`board::os_io`)

For the front end and headless runs. `OsBoard::io()` returns an `OsIo`, a clone of
shared handles; it holds `Rc`s, so it is `!Send`: the front end owns the board and its `OsIo`
on the emulator thread and passes frames, LED values and audio to the UI and audio threads by
value. Everything `OsIo` reads is a model output; only `OsBoard::send` changes behaviour.

| Need | Call | What it gives |
| --- | --- | --- |
| Display | `io.frame()` | `devices::display::Frame`: the 320 × 480 GRAM (RGB565, portrait), `MADCTL`, on/sleep/invert flags, TE count |
| Display, ready to show | `io.screen()` / `os_io::screen(&frame)` | RGB888 480 × 222: the visible columns 49–270 turned to the unit's landscape (GRAM row = screen column, GRAM column 49 = bottom row); black while the panel is off or asleep; colour per `os_io::glass_rgb`: the words as written while `MADCTL` BGR is set and `INVON` in force (the firmware's state, which compensates the glass), red/blue exchanged or complemented when the OS departs from it |
| LEDs | `io.leds()` | the 72 values the OS sent with `0x40` (`devices::psoc`) |
| Power, battery, PMIC | `io.psoc()` | `PsocOut` (power mode, battery, PMIC registers, brightness, LEDs) |
| Keys, encoders, knobs, power, battery, BLE | `board.send(at_ns, Input)` | queues a `devices::script::Input` for guest time `at_ns` (the present if earlier; returns the time used) |
| Audio | `io.take_audio()` | the DAC words the slave's SPORT0 sent to the codec since the last call: `Audio { slots, words }` (frame-major), `.stereo(DEFAULT_AUDIO_SLOTS)` as `[i32; 2]` frames, `.levels()` |
| Sample rate | `io.sample_rate()` | 44 100 (`os::SAMPLE_HZ`, the SPORT0 model's frame rate. The codec supplies the clocks, so no Blackfin register says it; observed from the OS's audio code, which assumes 44.1 kHz: `devices::sport::DEFAULT_FRAME_HZ`) |
| Record | `io.input_log()` | the inputs applied, at the time they reached the peer, as `script::Event`s (`script::format` writes the replay file) |

**Input path.** The PSoC (UART0) and Nordic (UART1) peers sit behind `os_io::InputPort`, a
time-ordered queue per port. One injection per port (route `0xfe`, `os_io::QUEUE_ROUTE`) is
registered with the master's DMA when the board is built; `send` queues the input and puts that
injection on the master's timeline at the input's time; when it fires, the port pops the
earliest input and gives it to the peer as a script event. Same-time inputs keep their send
order. An input script given to a run takes the same path, so a live session and its replay
are the same machine events. Keys reach the OS only after its `0x43` subscription (a key held
before it is reported then).

**Key map** (from the OS's key-name table and its note-key test, `key - 0x1a < 0x18`): 0x00–0x05 help, tempo, synth, drum, tape,
mixer; 0x06–0x09 track 1–4 (T1–T4: the engine, envelope, filter and LFO pages, observed); 0x0a–0x0d encoder clicks 1–4; 0x0e–0x15 sound 1–8; 0x16–0x19 seq,
mic, usb, bar; **0x1a–0x31 the 24 note keys, F3 to E5 (0x21 = C4)**; 0x32–0x37 rec, play,
stop, left, right, shift; 0x38–0x47 step 1–16.

**Headless run.** `emu-xy run <board.toml> [--scenario <input script>] --out <dir>` on an `[os]`
board runs `os_io::run_file_with` (with no output asked for, its plain run: no observers, no
files): the board in `[io] chunk_ms` pieces, collecting after each.
`[io]` keys:

| Key | Default | Writes |
| --- | --- | --- |
| `screenshots = "4s 6500ms"` | none | `screen_<ms>.bmp` at those guest times |
| `screenshot_every_ms` | none | one every that many ms as well |
| `wav = true` | false | `audio.wav`: stereo 32-bit PCM at `io.sample_rate()` (44.1 kHz) from `audio_slots` (the words as the OS wrote them) |
| `levels = true` | false | `levels.txt`: per chunk, guest s then each slot's `peak/rms` |
| `leds = true` | false | `leds.txt`: guest s, power mode and the 72 LEDs at each change |
| `audio_slots = "0 1"` | `0 1` | the DAC slots taken as left and right |
| `chunk_ms` | 10 | collection interval |
| `profile = true` | false | `profile.txt`: each core's samples by function (below) |
| `profile_from_ms` | 0 | the profile's window starts at this guest time |
| `profile_to_ms` | the run's end | and ends before this one |
| `profile_every_us` | 100 | the sample interval, guest µs |
| `perf = true` | false | `perf.txt`: each core's load and instruction rate and the host's speed (below) |
| `perf_every_ms` | 1000 | one `perf.txt` line per that many guest ms |
| `midi_log = true` | false | `midi.log`: the MIDI the device sent the USB host (below; needs `[usb] host`) |
| `adc_wav = "in.wav"` | none | an input, not a file written: the codec's ADC delivers this PCM WAV (below) |
| `adc_at = "8s"` | 0 | the guest time of the WAV's first frame (needs `adc_wav`) |
| `mmr_audit = true` | false | `mmr_master.tsv` and `mmr_slave.tsv`: every MMR each core touched from the OS's start, its reads and writes, and what served it (`OsBoard::mmr_audit`; the format is in [devices/os_stubs.md](devices/os_stubs.md)) |

**`profile.txt`** (`board::os_profile`). The run stops every `profile_every_us` of guest time
inside the window (at the first quantum boundary at or after each point: stops between quanta
leave the guest exactly as it was, test `crates/cli/tests/os_profile.rs`, so every other output
file is byte-identical with the profile on) and reads each core's pc. A sample is the function
the pc is in: the nearest entry at or below it in the board file's tables (`[names] functions`,
`[os] functions` and `[names] rom`, merged, then the functions of `[names] elf`, whose names win
at a shared address), within the function's size when an ELF symbol gives one (a pc past the end
of the sized function below it is `(other)`, exactly), else at most 64 KiB past the entry, since
the tables carry no sizes; `(other)` when no entry covers it; `(idle)` when the core executed nothing since the
previous sample (in `IDLE`, or woken and not yet run); `(halted)` when it has stopped. A
quantum that steps over several points counts once per point. The file is a `#` line with the
window and interval, then per core (master, then slave) one line per function, most samples
first, then `(other)`, `(idle)`, `(halted)` (only when any) and `(total)`, each
`core<TAB>name<TAB>samples<TAB>percent`, the percent of that core's total with two decimals.
Without a window end, the point at the run's last guest time is included. Nothing in it depends
on the wall clock. It has no measurable cost at the default interval.

**`perf.txt`** (`os_io::Perf`). The run also stops at every `perf_every_ms` of guest time (stops
between quanta, like the profile's, so the guest runs as without them) and writes a line: the
guest time in s; per core the load, the cycles it executed (`bus::MachineStats::executed`,
idle excluded) over the cycles its clock had in the window, in percent (the window's CPU load);
per core its guest instructions per guest second, in millions (`Cpu::instructions`); the wall
time the window took in s and the host's speed, guest time over wall time. The first line is a
`#` header of the columns; a run whose end is not at a line's time ends with a line for the
shorter window up to it; the last two are `# all`, the same over the whole run, and
`# after first`, over the run after its first window (a boot's or a restore's start-up is in the
first). The wall-clock columns are the only ones in a headless run's files that depend on the
host; a report run's speed includes its observers' cost, so the plain run (`emu-xy run` without
`--out`, timed from outside) is the one to quote as the window's speed.

**`adc_wav`** (`os_io::read_adc_wav`, `devices::sport::AdcSignal`). Without it the codec's ADC
sends zeros, so the OS's inputs (the microphones, line in) hear silence. With it the receive
frames of SPORT0's primary line carry the WAV (16, 24 or 32-bit PCM, any rate and channel count;
the path relative to the board file): the frame whose time falls `t` after `adc_at` takes the
WAV's frame `floor(t × rate)`, its slot `s` the WAV's channel `s mod channels` with the sample at
the top of the 32-bit word (a 16-bit sample `v` is `v << 16`); before `adc_at` and after the
WAV's end the slots read 0. A mono WAV so reaches every input slot; a six-channel one sets each.
The signal is read by guest time, so a run restored from a snapshot hears it at the same times;
it is configuration, not in the snapshot, and not in the config hash: a snapshot taken before
`adc_at` can be restored with any WAV, and one taken after it holds what the guest heard until
then, so restore that one (or replay over it) with the same WAV. The window's fast-start image
does follow the WAV's contents.

**`midi.log`**. After each chunk (`chunk_ms`) the run takes what the device sent on its
USB-MIDI bulk IN endpoint since the last chunk and, when there is any, writes one line:
`<guest ns> <hex bytes>`, the MIDI byte stream of those packets (cable 0, `devices::usb::host::midi::decode`),
SysEx included as it came. The time is the chunk's end, so it is `chunk_ms` coarse. Taking the
packets empties the host's receive queue, which is board state (it is in the snapshot), so a run
with `midi_log` ends with another board hash than one without it; the guest runs the same.
With the input script's `usb midi` event (`docs/devices/input_script.md`, "USB") a run can talk
to firmware over USB MIDI both ways, headless.

Always written by a run with an output (the plain run writes nothing, [cli.md](cli.md)):
`os_report.txt` (the board report plus `io:` and `display:` lines; `[report] only` limits it, [cli.md](cli.md) "Limiting the report"),
`screen.txt` (guest s and a hash of the visible area each time it changed, 0 when the panel is
off or asleep), `inputs.txt` (the applied inputs, a replay script) and `display.txt` (every panel
command with its parameters, then the reset pulses in ns), and the images as the run left
them: `flash.bin` and, with `[os] emmc`, `card.emmc` ([cli.md](cli.md) "Outputs",
`board::os_images`). With `[usb] host`, `usb.log`, `cdc.log` and the files the input script's
`usb msc read`/`dump` events name (`board::os_usb::write_outputs`).
`[os] log_from_ms` still writes `master.log`/`slave.log`.

## Snapshots and record/replay (`board::os_snap`)

`OsBoard::snapshot(w)` / `restore(r)` (and `snapshot_file` / `restore_file`) save and load the
whole OS board; a restored board continues bit-identically (test `crates/cli/tests/os_snap.rs`,
both tiers). `[os] restore = "FILE"` starts a board from a snapshot instead of reset; the CLI's
`--restore` sets it ([cli.md](cli.md)). Restore goes into a freshly built board of the same board
file and images: the snapshot carries no images and no device configuration. `[os] restore`
also takes a bare machine snapshot (the window's Ctrl+S, `OsBoard::restore_machine`, told
apart by its first bytes in `OsBoard::restore_any`; the card it was taken on, which it ends with,
must be the board's or have the same factory card, `os_snap::CardBase`): the machine is restored, and the board
state of item 2 below starts as on a fresh board ([cli.md](cli.md) says what is checked and what
cannot be). The window's
fast start ([frontend.md](frontend.md)) is such a snapshot, taken at `[os] fast_start_ms` and restored
by the next window of the same build, board file and images.

Format (`OPXYSNAP`, version 1, little-endian):

1. Header: magic, `u32` version, `u64` config hash (`[cpu] hz`, `[run] quantum_ns`,
   `[os] fine_quantum_ns`, `fine_window_us` and `overrun` (when not 0), `fine_idle_us` (when not
   0, under the `"events"` policy), `crc_table`,
   `crc_whiten` and `crc` (when given: the peers' replies), `reset_memory` (when `"lost"`),
   `emmc_flush_ns`, `emmc_flush_fail` and `emmc_cache` (when given: the card's answers), the contents
   of `otp` and `otp_slave` (when given: what the guest reads from OTP; "OTP contents" below),
   `[rom] i64_div_remainder`: the keys that change the machine's timing, a ROM routine, a peer or
   a reset), `u64` image hash (the flash and the card container),
   `u64` guest time, `u64` inputs sent so far. Restore refuses a different version or hash.
2. Board state: the fine-quantum window's end, the two audit flags, and per core whether the OS
   name table is in use (with the time it took over) and the stall detector's last-new time.
3. The `bus::Machine` snapshot (timeline, both cores' clocks and states, both buses with RAM,
   backing store and every device, both CPUs), stored in 4 KiB blocks with all-zero blocks as
   one byte (the dense DDR is mostly zero: 538 MB raw, 0.8 MB at 40 ms, 23.7 MB at 760 ms).

Not saved: the `Marks` diagnostics (function-entry counts, the `seen` set, the windowed logs,
the bridge flag, which is consumed every quantum), and the reset log (`reset.log` of a restored
run lists the resets after the restore). A reset still to come (an input-script event, a
pending request) is in the timeline or the RCU's state, so it is saved. They do not change the guest. After a
restore the `seen` set is empty, so the first entry of any function counts as new for the stall
detector (a restored run can stall-stop later than the original, never earlier), and
`os_report.txt`'s mark counts start again. `OsBoard::state_bytes` is the snapshot without the header's hashes and
without the packing, and is what the tests compare.

In-memory checkpoints (`OsBoard::checkpoint`, `restore_checkpoint`; the window's rewind
ring, [frontend.md](frontend.md) "Rewind"): the same state as a snapshot, never written to a file:
the board state and the machine without its RAM (`bus::Machine::snapshot_with(.., false)`),
the RAM regions of both buses (`SystemBus::ram_regions`) as 4 KiB pages, a zero page held as
none and a page equal to the previous checkpoint's shared with it (`Arc`), compared and written
back on four threads; and the quantum a debugger stop left suspended
(`bus::Machine::suspension`), so a checkpoint may be taken at a stop. About 14 ms at the main
screen, 48 MB for the first and 4 to 7 MB a checkpoint after it every 500 ms.

### The debugger's stops

A breakpoint or watchpoint (`Progress::Breakpoint` other than the `[report] only` gate's) ends
`OsBoard::run` at once, the quantum suspended (`bus::Machine`, [gdb.md](gdb.md)), before
anything of the quantum's end: the reset service, the quantum policy's bridge marks and window,
the marks. The next run resumes the quantum and sees its end once, when it completes, as an
uninterrupted run does; running the quantum's end at the stop as well would open the policy's
fine window earlier than a run without the stop (`crates/board/tests/os_stops.rs` checks that
the window log gains no entry at a stop).

Record/replay: `os_snap::Recorder` logs each input with the guest time it was sent at; the run
stops at those times, so a `Player` sends the same inputs at the same step boundaries and the
timeline sees the same insertions in the same order. `Digest` is the end state compared
([cli.md](cli.md)). `os_snap::diff(a, b)` names the device whose snapshot differs between two
boards; that is how a device with an incomplete snapshot is found.

## The peers' check byte (`devices::teserial`)

The PSoC and Nordic peers end every frame they send with a CRC-8 check byte. Three `[os]` keys say
where it comes from; [devices/teserial.md](devices/teserial.md) has the framing.

| Key | Value | What it does |
| --- | --- | --- |
| (none) | | the peer looks for a table at the factory candidate addresses and keeps the first it finds |
| `crc_table` | an address | the peer looks for its table there instead, once found kept for the run |
| `crc_whiten` | a byte | every input byte is XORed into the lookup's index (default 0) |
| `crc` | `"s06"` | the peer computes the byte, reading nothing from the guest |

`crc = "s06"` computes the check byte of the published specification S-06.003 of waffle-boot (an
open bootloader for the OP-XY): polynomial
`0x4D` least significant bit first (reflected form `0xB2`), initial value 0, every input byte XORed
with `0xA5` before it enters the register, no final XOR. The check of the ASCII string `123456789`
is `0xD8`. `"s06"` is the only value; anything else is refused, and so is `crc` beside `crc_table` or
`crc_whiten`.

**Use `crc = "s06"` for a run where more than one image talks to the peers in one boot,** for
example one bootloader handing over to an OS built apart from it. A table address belongs to one
image: read while another image is running, it holds something else, and the found table is kept
afterwards. A computed byte does not depend on what is loaded. It is also right before any image's
table is in memory, when a lookup sends check byte 0.

The key enters the config hash, so a snapshot restores only into the same mode; a file without it
keeps its hash. The peers verify no incoming check byte in any mode.

## OTP contents (`rom::otp`)

Each chip has its own OTP, which the ROM's OTP API reads ([rom.md](rom.md) "OTP"). Without a key
both are empty, and every OTP read fails (R0 = 0, nothing written). `[os] otp =
"<path>"` gives the master's contents and `[os] otp_slave = "<path>"` the slave's; a relative
path is the board file's directory's. The file is read when the board file is loaded, so a
missing file or a bad line fails the load, before any run, with `path:line: message`.

The format, one item per line:

```text
# comment; also after an item. Blank lines are ignored.
get 1    5859 2d30 3031 3233        # adi_rom_otp_get item 1 (OTPCMD), 8 bytes
get 0x9  00112233 44556677          # item 9 (a real file gives all 64 bytes)
adi 0x13 00112233445566778899aabbccddeeff   # adi_rom_otp_adi_get item 0x13 (OTPADICMD)
```

- `get` items answer `adi_rom_otp_get` by `OTPCMD` (HRM Table 36-47 lists the members in
  enumeration order: 1 `huk`, 2 `gp0`, 3 to 6 `pvt_128key0` to `3`, 7 `ek`, 8
  `secure_emu_key`, 9 and 10 `public_key0`/`1`, 11 `boot_info`, 12 `otpTiming`, 13
  `antiroll_nv_cntr`, 14 `gp1`, 15 `bootModeDisable`, 16 `preboot_ddr_cfg`, 17 `stageID`);
  `adi` items answer `adi_rom_otp_adi_get` by `OTPADICMD` (not in the HRM; 0x13 is the factory
  serial number, `fsn`, 128 bits in Table 13-1).
- The item number is decimal or `0x` hex, 32 bits.
- The bytes are hex digit pairs in memory order (the order the ROM writes them at `data`), in
  one or more tokens of whole pairs separated by spaces or tabs: 1 to 1280 bytes (the whole OTP,
  Table 13-1). Give each item at its field's size in Table 13-1 (for example 32 bytes for
  `huk`, 64 for `public_key0`): the model writes exactly the bytes given, no more, no fewer.
- An item appears once per kind (`get 1` and `adi 1` are two items).

The bad lines: a first word other than `get`/`adi`, a missing or malformed item number, no
bytes, a token that is not whole hex digit pairs, too many bytes, and a repeated item. The
message names the line and the token's position, never a token.

**Secrets.** The contents are the unit's keys and, like the flash dump, are passed by path and
never enter this repository. The emulator never prints them: `os_report.txt` has one line,
`otp: master <items>; slave <items>`, naming each item and its length (`get 0x1 (32 bytes)`)
or `none`; `rom::Otp`'s `Debug` is the same summary; parse errors carry no bytes; and on a board
with OTP contents the report's halt context leaves out the strings registers point at (a guest
buffer may hold a key). The config hash (below) holds a 64-bit FNV of the contents, not the
contents. Guest memory itself (a snapshot, `flash.bin`, `card.emmc`, `master.log` MMR data) is
the guest's and holds whatever the guest copied there.

**Snapshots.** The contents are configuration: a snapshot does not carry them, and a restore
goes into a board built from the board file, whose ROM models already have them. Because the
guest copies OTP into its RAM, the contents are in the config hash, so a snapshot taken with
other contents (or none, or on the other chip) is refused, and the window's fast-start file is
another file. A board file without the keys keeps its hash.

## The eMMC card's flush and cache (`devices::rsi`)

Three `[os]` keys shape the slave's eMMC card ([devices/rsi.md](devices/rsi.md), "Cache and flush", which
has the rules and their sources):

| Key | Default | Meaning |
| --- | --- | --- |
| `emmc_flush_ns` | the card's program time (0) | how long a FLUSH_CACHE switch (EXT_CSD `[32]` bit 0), and CACHE_CTRL turned off with the cache on, keep the card busy, ns |
| `emmc_flush_fail` | none | the FLUSH_CACHE switches that fail, numbered from 1 over the run (resets included): one integer (`2`) or several in a string (`"2 5"`; the board file takes no arrays). A failing flush commits nothing and reports R1 ERROR (bit 19) in the first response after its busy time |
| `emmc_cache` | `false` | the card advertises a volatile cache (CACHE_SIZE 1024 Kbit) and holds writes and erases in it while CACHE_CTRL (`[33]`) bit 0 is 1, until a successful flush or CACHE_CTRL back to 0 commits them; CMD0 and every board reset lose them |

Each key enters the config hash only when given (`emmc_cache = false` hashes as no key), so a
file without them keeps its hash and its snapshots, and the card answers as one with no cache.
With `emmc_cache` or `emmc_flush_fail` the card's snapshot is `RSI3` (the cache, the flush
count, a pending ERROR); otherwise it is `RSI2`. Every run with an
output directory writes `emmc.log` when the card took a CMD6 ([cli.md](cli.md) "Outputs").

## Measured MMR behaviour (`bus::measured`)

Four `[os]` keys turn off what the hardware sweep measured on a unit
([devices/measured.md](devices/measured.md), which has the rules and their sources). All are on
by default. `read_faults` applies to the master only; the others to both cores (two BF703s).

| Key | Default | Meaning |
| --- | --- | --- |
| `read_faults` | `true` | a master read of an MMR address whose read faulted on the unit raises `EXCAUSE` 0x2E, as on the unit, before any device sees it. Writes keep today's behaviour. `false`: such reads return the backing store, as before the measurement |
| `id_registers` | `true` | a read of one of the 272 read-only constants the dense and read passes found (the CoreSight components' identification registers and ROM table, the core's `DSPID` and `L1DM_SRAM_BASE_ADDR`, the peripherals' revision IDs) returns its value, before any device sees it, on either core. `false`: those addresses read the backing store, as before the measurement |
| `reset_values` | `true` | at power-on each core's backing store holds the reset values the unit and the HRM agree on for that core: 114 registers on the master, 106 on the slave, none of which a device model gives a value (revision IDs, the L2 controller's error address registers, the SCB's defaults and others), and on both the few of `reset_values_hand.tsv` that the unit shows where the HRM's register list gives another value (SMC0's bank 1 to 3 control words, MSI0's user ID and card reset; on the slave also MSI0's HRM reset values, which its generated table leaves out). `false`: they read 0 until written |
| `write_masks` | `true` | a write to one of the registers of `write_masks.tsv` that falls to the backing store keeps only the bits mask tier 2 showed kept and the HRM gives as R/W (SPORT, EPPI0, CNT0, HADC0), on either core. `false`: every bit is stored, as before the measurement |

Each key enters the config hash only when `false`, so a file without them keeps its hash and its
snapshots. A snapshot holds the backing store, so a restored run keeps the reset values it was
made with.

## The Nordic (`devices::nordic`)

The Nordic BLE chip is a serial peer on the master's UART1 (DMA12 transmit, DMA13 receive,
HRM Table 19-3, pp. 753–754, and Table 19-7, p. 756; the peer reads and writes no UART
register). It always greets once when the
master first transmits (`0x05 {0xaa, revision}`, route `0x31`), answers the master's `0x05`
with the same greeting and a ping `0x01` with `0x02`, and carries BLE-MIDI. What it does with
the info exchange and DFU is chosen in the board file's `[nordic]` table, which needs `[os]`:

| Key | Default | Meaning |
| --- | --- | --- |
| `behaviour` | `"silent"` | `silent`, `answer`, `refuse-dfu`, `no-greeting`, `fail-transfer N` (N ≥ 1), `busy` (below) |
| `sw_version` | `"0.0.0"` | the info reply's `sw_version` value (text; a number is taken as its digits) |
| `bl_version` | `"0.0.0"` | its `bl_version` value |
| `boot_slot` | `"0"` | its `boot_slot` value (text, so a scenario can give one that is not a slot) |
| `enter_ms` | 400 | from the enter command to `mode:bootloader` |
| `exit_ms` | 300 | from the exit command to `mode:application` |
| `reply_ms` | 0 | added to every reply to a request (info and DFU), on top of the peers' 50 µs: the Nordic's answer latency. The greeting after DFU and `busy`'s `T` keep their spacing from the reply they follow. More than 100 ms makes an info reply later than waffle-boot allows |

A value may not hold `;` and must be ASCII, and the info reply must fit one frame (249 bytes);
the board load fails otherwise, as it does for an unknown behaviour or key.

**The frames** (a request's reply goes back on the request's route with its nibbles swapped:
a request from reply slot `8 + n`, route `0x83`, `0x93`, `0xa3` or `0xb3`, is answered on
`0x38` … `0x3b`; a message is route `0x13`, and the Nordic's own messages are route `0x31`):

- `0x09 {}` (info) is answered `0x0a` with `mode:<mode>;sw_version:<v>;bl_version:<v>;boot_slot:<s>`,
  `<mode>` `application` or `bootloader`, 20 000 core cycles after the request (50 µs at
  400 MHz, the peers' reply delay).
- `0x0d {0xee}` (enter DFU, a message) restarts the peer into `bootloader`, `enter_ms` later;
  `0x0d {0x18}` (exit) restarts it into `application`, `exit_ms` later. While it restarts it
  answers neither `0x09` nor a DFU request. After an enter, the first `0x09` that reports
  `bootloader` is followed 20 ms after its reply by the greeting `0x05 {0xaa, revision}` on route
  `0x31`; an exit sends no greeting. An enter while in DFU (or entering it) and an exit while
  out of it change nothing; in particular the master's answer `0x0d {0xee}` to the greeting
  that follows an enter is ignored.
- In `bootloader` mode a DFU request `0x0d {c, …}`, `c` = `0x02` prepare, `0x03` chunk,
  `0x05` perform, is answered `0x0e {0x54}` ("T"). Out of DFU, or while restarting, it gets no
  reply.

**Behaviours:**

| `behaviour` | Info | Enter | Transfer |
| --- | --- | --- | --- |
| `silent` | no reply to `0x09` | ignored | no reply (the default peer, byte for byte) |
| `answer` | answered | restart, `mode:bootloader`, greeting | `T` to each request |
| `refuse-dfu` | answered | ignored: stays `mode:application` | no reply (never in DFU) |
| `no-greeting` | answered | restart, `mode:bootloader`, no greeting | `T` |
| `fail-transfer N` | answered | as `answer` | the N-th DFU request of the power-on (from 1, every prepare, chunk and perform the peer receives) gets `0x0e {0x46, "emu-xy fail-transfer"}`, every other `T` |
| `busy` | answered | as `answer` | the first prepare of the power-on gets `0x0e {0x92}` in its reply slot, and `0x0e {0x54}` follows 1 s later as a plain message (route `0x31`); later requests `T` |

Every time is the request's guest time plus a delay, on the board's timeline: the restart is a
time the peer compares at its next frame, and a delayed frame (the greeting, `busy`'s `T`) is a
reply the DMA model schedules with a longer delay. Runs are deterministic and both tiers see the
same frames.

**Observation.** `link.log` carries every byte ([cli.md](cli.md) "Outputs"). A run with an output
also writes, for every behaviour but `silent`, `nordic.log` (one line per DFU command, request
and restart) and `nordic_dfu_<k>.bin` (transfer `k`'s chunk data); the formats are in
[cli.md](cli.md) "Outputs". `os_report.txt` has one line `nordic: <behaviour> (sw_version …,
bl_version …, boot_slot …, enter … ms, exit … ms, reply … ms)` when the table is given.

**Snapshots.** The mode, a restart in progress, the pending greeting, the DFU request count and
`busy`'s flag are in the peer's snapshot (after the default peer's bytes, which
`silent` writes alone); the delayed frames are in the DMA model's pending replies. The table is
in the config hash unless the behaviour is `silent` (which reads no other key), so a board
without the table and one with `silent` restore each other's snapshots,
and every other behaviour or value restores only its own. A reset of the Blackfins restarts the
peer from its power-on state, `mode:application` (as the greeting before it, "Resets" below);
`nordic.log` and the images are outputs and keep their lines across it.

Tests: `devices::nordic::tests::dfu` (each behaviour, the reply slots, the timing bounds, the
N-th request, `busy`'s timing, `reply_ms`, `silent` unchanged, a snapshot mid-restart),
`board::os_snap::tests::nordic` (the keys, the hash and the restore rule).

## The PSoC's bootloader (`devices::psoc_boot`)

The PSoC peer on the master's UART0 (DMA10 transmit, DMA11 receive, HRM Table 19-7, p. 756;
or the `THR`/`RBR` register path, HRM ch. 25, p. 1045 and Tables 25-13 and 25-19) can run the PSoC's own bootloader, the one an upgrade uses to
reprogram the PSoC's application. Its protocol is Cypress's published bootloader-host protocol
(AN68272, "PSoC 3, PSoC 4, and PSoC 5LP UART Bootloader", document 001-68272 Rev. *O,
§"Bootloading Packet Format", Tables 10 and 11; Cypress's bootloader host sources for the CRC,
the key error and the row check). It is chosen in the board file's `[psoc]` table, which needs
`[os]`:

| Key | Default | Meaning |
| --- | --- | --- |
| `behaviour` | `"none"` | `none` (no bootloader: the default peer, byte for byte), `answer`, `enter-late N`, `fail-verify R`, `fail-status C`, `invalid-app`, `no-greet` (below) |
| `key` | `"000000000000"` | the 6 bytes the enter packet must carry, hex: 12 digits, or 6 bytes separated by commas, colons or spaces with or without `0x` (`"0x01,0x02,0x03,0x04,0x05,0x06"`, waffle-boot's `OPXY_PSOC_KEY` form) |
| `silicon_id` | 0 | the silicon id enter reports (a number; sent little-endian) |
| `silicon_rev` | 0 | the silicon revision enter reports |
| `bl_version` | `0x010000` | the bootloader version enter reports, 24 bits, sent little-endian (so `0x01xxxx` ends in `01`) |
| `arrays` | `""` | the flash arrays: `"ARRAY:FIRST-LAST, …"`, numbers decimal or `0x` hex (`"0:0x0010-0x00ff"`); get flash size reports a listed array's first and last row |
| `check` | `"sum"` | the packets' check in both directions: `sum`, (−Σ bytes) mod 2^16, or `crc`, CRC-16/X-25 with its two bytes swapped; sent least significant byte first |
| `enter_ms` | 200 | from `0xEE {}` to the bootloader listening |
| `return_ms` | 300 | from the exit to the application's greeting |
| `application` | none | a `.cyacd` file (text format 0) that says what the application is: verify application checksum is valid when every row of it is programmed with its bytes. Read when the board file is loaded (a bad file fails the load), by path only |
| `app_valid` | from `application` | `true` or `false`: verify application checksum's answer, whatever was programmed |
| `version` | none | when given, the application answers the info request `0x09 {}` with `0x0a {sw_version:<version>}` on the request's reply route; without it, `0x09` gets no reply |
| `before_enter` | `"error"` | what a command before a successful enter gets: `error` (status `0F`) or `none` (no reply; AN68272 Table 10: "all the commands are ignored until [enter] is received") |

With `behaviour = "none"` the other keys are read and checked but change nothing. The board
load fails on an unknown behaviour or key, a value out of range, a `version` with `;` or
non-ASCII, or a bad `.cyacd`.

**Entry.** In its application the peer takes `0xEE {}` (route `0x14`) as the start of its
bootloader: the application stops (its greeting, subscription and PMIC pass-through are
forgotten) and the bootloader listens `enter_ms` later. Until then the PSoC is off the link
and every byte is dropped (`psoc.log` counts them), so an enter packet that arrives earlier
gets no reply.

**Packets.** The bootloader reads raw bytes, no frames. A packet is `01 | code | n (2, LE) | n
data bytes | check (2, LE) | 17`; bytes before a packet's `01` are skipped. Each whole packet
is answered 20 000 core cycles after its last byte (50 µs at 400 MHz, the peers' reply delay),
all bytes at once, with `01 | status | n | data | check | 17` in the configured check:

| Code | Command | Data | Reply on success (`00`) |
| --- | --- | --- | --- |
| `38` | enter bootloader | the 6-byte key | silicon id (4, LE), silicon revision (1), bootloader version (3, LE) |
| `32` | get flash size | array id | first row (2, LE), last row (2, LE) |
| `37` | send data | row bytes | none: appended to the row buffer |
| `39` | program row | array id, row (2, LE), the rest of the row | none: the row buffer and these bytes are the row's new contents |
| `3A` | verify row | array id, row (2, LE) | the row check (1): the two's complement of the 8-bit sum of the row's bytes (0 for a row never programmed) |
| `31` | verify application checksum | none | `01` valid or `00` invalid (`app_valid`, else `application`, else valid) |
| `3B` | exit bootloader | none | no reply: the application restarts |

Errors (AN68272 Table 11, and `01` from Cypress's host sources): `01` a wrong key, `03` a wrong
data length (also a send-data buffer over 4096 bytes, or a packet announcing more than 512
data bytes, answered at once), `04` a last byte other than `17`, `05` an unknown command (and
`fail-status`), `08` a wrong check, `09` an array not listed (below `0x40`; arrays `0x40` and
up, Cypress's EEPROM arrays, take any row in program and verify row but have no flash size),
`0A` a row outside its array's range, `0F` a command before a successful enter (with
`before_enter = "error"`). A wrong check or last byte is found before anything else; then
`enter-late`, then `fail-status`, then the exit, then the enter rule. The exit packet
`01 3B 00 00 C4 FF 17` (sum check) ends the bootloader in either check variant, entered or
not. Program row empties the row buffer, whatever its status (a packet `fail-status` fails does
nothing at all); a successful enter empties it
too.

**Return.** After an exit the application is off the link for `return_ms` (bytes dropped),
then greets with `0x05 {}` on route `0x41` (not with `no-greet`) and takes up its framed
protocol. In the application, a raw exit packet that starts between two frames is dropped
whole and the next frame is read normally (as waffle-boot's specification S-07.086 expects); bytes that only begin like
one go to the frame reader.

While the PSoC is not in its running application (starting, in its bootloader, restarting),
input-script events that would send a frame (keys, controls, power, battery, `psoc` raw
frames) send none; key state is kept.

**Behaviours:**

| `behaviour` | What changes from `answer` |
| --- | --- |
| `none` | no bootloader at all: `0xEE` is an unknown frame, raw bytes go to the frame reader (the default peer) |
| `answer` | nothing |
| `enter-late N` | the first N enter packets the running bootloader receives (from power-on, any key) get no reply and do not enter |
| `fail-verify R` | the R-th verify row answered with a row check (from power-on, from 1) gets the right check XOR `0xFF` |
| `fail-status C` | the first packet with code `C` (a byte, `0x39` or 57) gets status `05` and does nothing |
| `invalid-app` | verify application checksum answers `00` |
| `no-greet` | no greeting after the return |

**Observation.** `link.log` carries every byte. A run with an output also writes, with a
bootloader, `psoc.log` (one line per bootloader packet received and per mode change) and
`psoc_rows.cyacd` (every row programmed, as last programmed); the formats are in
[cli.md](cli.md) "Outputs". `os_report.txt` has one line `psoc: <behaviour> (check …, arrays
[…], enter … ms, return … ms, application <n rows|none>, app_valid …, version …, before_enter
…)` when the table is given (the key and silicon values are not in it).

**Snapshots.** The mode, a restart in progress, the packet being received, the raw exit
packet matcher, whether entered, the row buffer, the counters and the rows programmed are in
the peer's snapshot, after the default peer's bytes (which `none` writes alone); the
greeting after a return is in the DMA model's pending replies. The table is in the config hash
unless the behaviour is `none` (which reads no other key), with a 64-bit FNV of the
application's rows (never the bytes), so a board without the table and one with `none` restore
each other's snapshots, and every other behaviour or value restores only
its own. A reset of the Blackfins restarts the peer from its power-on state (the application,
nothing programmed); `psoc.log` and `psoc_rows.cyacd` are outputs and keep their contents
across it.

Tests: `devices::psoc::tests::boot` (each behaviour, both checks, a wrong key, packets before
enter, the timing bounds, byte-at-a-time delivery, the return and greeting, raw exit packets in
the application, `none` unchanged, a snapshot mid-bootloader), `devices::psoc_boot::tests`
(the checks against their published values, `.cyacd`), `board::os_snap::tests::psoc` (the keys,
the hash and the restore rule).

## Resets (`board::os_reset`)

The guest's system reset and the input script's `reset system`, `reset hardware` and `power
cycle` are performed by the OS board. The chain, from the HRM:

1. **Watchdog expiry.** `WDOG0` counts `STAT` down at SCLK0 and at zero raises its one system
   signal, SEC source 3 `WDOG0_EXP` (HRM ch. 22, Table 22-2, p. 981; `devices::wdog`).
2. **SEC source.** With `SEC0_SCTL3.SEN` the source is pending; with `SCTL3.FEN` it is forwarded
   to the fault interface (Table 8-26, p. 308). The interrupt path is unaffected.
3. **SEC fault interface.** It runs while `SEC0_GCTL.EN` (Table 8-23, p. 303) and `SEC0_FCTL.EN`
   (Table 8-15, p. 294) are set; the fault becomes active after `SEC0_FDLY` SEC clock periods
   (Table 8-16, p. 295) and, with `SEC0_FCTL.SREN` (Table 8-15, p. 293), the SEC asserts its system
   reset request `SEC0_FSRDLY` periods later (Table 8-20, p. 299; `devices::sec`).
4. **RCU.** The SEC is a SYSCLK-domain reset source (HRM p. 35-6); `RCU0_CTL.SRSTREQEN` enables
   such sources to reset the system (Table 35-9, p. 35-12). `RCU0_STAT.SSRST` is set (Table
   35-16). A write of `RCU0_CTL.SYSRST` (Table 35-9, p. 35-13) requests a software reset
   (`STAT.SWRST`). `devices::rcu` puts the request on its `ResetSignal`.
5. **The board** takes the request after the quantum it was made in and performs it
   (`os_reset`): every unit of both chips to its power-on state, built by a scratch board at the
   present time and restored into the live buses beside RAM (`SystemBus::restore_with`), the
   power-on timeline put in place of the old one; the SPI flash's and eMMC's changes, the input
   queues and the script's later events, the RTCs (not on a power cycle) and the USB host at the
   cable carried across; on a
   system reset, the master RCU's kept registers put back (`Rcu::system_reset`: `BCODE`,
   `STAT`, `CRCTL`, `MSG`, `CTL.SRSTREQEN`; HRM Table 35-4 and the register descriptions,
   [devices/rcu.md](devices/rcu.md)); memory kept or lost; the boot ROM's memory initialisation per
   `BCODE` (`rom::preboot`, HRM Table 36-11 and p. 36-5) and the registers its preboot leaves
   (SPU, SMPU, L2 status, `RCU0_MSG.L2INIT`; [rom.md](rom.md), "Preboot's registers"), as at
   power-on; both cores reset to the ROM's reset
   vector (`Cpu::reset`) and running.

| | system reset | `reset hardware` | `power cycle` |
| --- | --- | --- | --- |
| units, registers | power-on state, except the master RCU's kept registers | power-on state | power-on state |
| `RCU0_STAT` | sticky causes + `SSRST` (watchdog) or `SWRST` (software, script) | `HWRST` | `HWRST` |
| `RCU0_BCODE`, `RCU0_MSG` | kept | 0 | 0 |
| L1, L2, DDR before the ROM | kept (`[os] reset_memory = "lost"`: zero) | as system reset | zero (`[strict] ram_fill`: its word) |
| the ROM's memory init | L2 and L1 zeroed unless `BCODE.NOMEMINIT` | L2 and L1 zeroed | (already zero) |
| slave chip | hardware reset (memory kept, then its ROM's init) | the same | power cycle |
| RTC (each chip) | kept (Table 35-4: "except RTC") | kept | restarts |
| flash, eMMC contents | kept | kept | kept |
| eMMC volatile cache (`[os] emmc_cache`) | lost | lost | lost |

Assumptions: the slave is reset with the
master (the board does not model its reset wiring; the master's bootloader boots it, so it must
start again); a reset requested by the slave's own RCU is logged and not performed; memory is
kept across a reset that keeps power (`os_reset::ResetMemory`, `[os] reset_memory`); the PSoC,
Nordic and panel models restart from their power-on state (on the unit they are other chips),
and so does the eMMC card (EXT_CSD as at power-on, its volatile cache lost);
the reset happens at the end of the quantum the request falls in (up to a coarse quantum,
10 µs, later), not inside a core's turn.

A run with no reset is unchanged: the board only checks the two RCUs' request outputs after each
quantum. `reset.log` ([cli.md](cli.md), "Outputs") has one line per reset. Tests:
`board::os_reset::tests` (the watchdog path with NOMEMINIT and without, `reset_memory = "lost"`,
the script events and a power cycle, snapshots before and after a reset), `rcu::tests`,
`wdog::tests` (every gate of the chain, the fault delays), `script::tests`.

## Strict behaviours (`board::strict`, `[strict]`)

Behaviours of the silicon the emulator otherwise forgives, each behind its own key in the
`[strict]` table of an `[os]` board. Two related checks need no key: an instruction fetch no
ICPLB covers while `L1IM_ICTL.ENCPLB` is set raises the I-fetch CPLB miss (0x2C) unless the
`ICPLB_DFLT` default covers it (`cpu_bf::interp::cplb`), and a misaligned data access raises
0x24 only for MMR space: the BF70x serves misaligned L1 and system memory accesses (PRM pp. 5-5
and 7-35; Table 4-12 gives 0x24 for "misaligned I/O or test data access"), so the classic
Blackfin's misalignment exception for memory would model a different chip. Each key enters the config hash only when it differs from
its default (a time of 0 hashes as no key), so a file without the table keeps its hash and its snapshots and runs as before.
A core that does not model them (`Cpu::set_strict` false) refuses a board that turns one on.

The nine hardware-true keys (`gp_timer_hardware`, `dma_stat_hardware`, `port_inen_hardware`,
`port_data_set_clr_hardware`, `imask_hardware`, since 2026-12-21 `sec_hardware`,
`mdma0_hardware`, `rcu_hardware`, and since 2026-12-24 `irq_idle_high`, which existed before,
off by default, and keeps its name) are the exception: on by default since 2026-12-20, where a
unit and the reference boot emulator differ the unit wins
([devices/measured.md](devices/measured.md), "Hardware-true keys"). `hardware_true = false` turns
all of them off, the documented way to get the reference's readings (the old default); each key
given still wins. They enter the config hash by their value (a tag for each that is on), so a
file without the table hashes as one that writes `hardware_true = true` out, and as such a file
did before the change (the later keys add their tags, so a default board's hash
and its snapshots' identity changed with them). A board snapshot taken under the old default (all of them off) is refused by
a board with the new default, the message saying to restore it with `[strict] hardware_true =
false`, under which it restores and runs as it did; one taken under the default from 2026-12-21
to 2026-12-24 is refused with a message naming `[strict] irq_idle_high = false`, and one taken
with that key on before the class-D amplifier's line followed its registers with a message that no
key gives that back (`os_snap::former_config_hashes`). A machine snapshot (the window's Ctrl+S)
carries no board configuration, as before: it restores under the rules the board file gives.

| Key | Default | What it models |
| --- | --- | --- |
| `self_nest` | `false` | SYSCFG.SNEN (PRM p. 4-43): an interrupt at the level being serviced is taken once RETI is saved, the same-level entry marked in RETI's bit 0 and its RTI keeping the level's IPEND bit ([interpreter.md](interpreter.md), "Semantics decisions" 24); and, on both chips, the SEC's nesting by priority against the active source (HRM pp. 8-9 to 8-11, [devices/sec.md](devices/sec.md)), without which SNEN would nest sources the silicon holds back. Each same-level entry is a model line `nested <level> at <pc>` (the interrupted PC), and `os_report.txt` counts them per core and level: `nested ivg<level>: <n> entries, first at <ns> ns, pc <pc> in <function>`. Off: SNEN is stored and ignored, and every forwarded source latches IVG11 |
| `ram_fill` | none (zeros) | the power-on contents of every RAM region of both chips: the 32-bit word given (`ram_fill = 0xa5a5a5a5`), little-endian, repeated from each region's base, at the board's power-on and wherever "Resets" loses memory (a power cycle, `[os] reset_memory = "lost"`). The boot ROM's memory initialisation then runs as it does (HRM Table 36-11 and p. 36-5: L2 and L1 zeroed unless `BCODE.NOMEMINIT`), so after a power-on the word is left in DDR, which no ROM step clears. SRAM and DDR come up undefined on silicon; a fixed word is a stand-in that makes a read of memory nobody wrote visible and repeatable |
| `unclaimed_mmr` | `false` | a system MMR access no device model claims is a bus error: it completes with nothing stored (a read returns 0) and raises the core's hardware error on the chip's SEC, source `SYS_C0_HW_ERR` (7) (PRM "Hardware Error Interrupt", p. 4-47; HRM Table 8-2), logged `bus error <addr>` and then as any SEC raise (`(masked)` while the firmware has not enabled source 7). Core MMR space keeps its storage. "Unclaimed" is the emulator's view: a real register no model claims yet answers the same way, so the key finds both a firmware's stray accesses and the registers still to model. Off: an unclaimed MMR reads back what was written (`bus::UnmappedMmr::Backing`) |
| `emmc_cmd_ns` | 0 | the eMMC card's response latency, ns: added to every command that expects a response before its command done (JEDEC's N_CR) |
| `emmc_data_ns` | 0 | the card's read access time, ns: added before a read's data phase (JEDEC's N_AC); a write's data phase is not delayed |
| `emmc_busy_ns` | 0 | how long the card stays busy after a write, and after an erase or a switch the two keys below do not time (READY_FOR_DATA clear, state `prg` in R1), ns: the card's program time (`devices::rsi::RsiConfig::program_ns`, [devices/rsi.md](devices/rsi.md)); also a FLUSH_CACHE's time unless `[os] emmc_flush_ns` is given |
| `emmc_switch_ns` | `emmc_busy_ns` | the card's busy time after a CMD6 switch other than a flush, ns (`RsiConfig::switch_ns`): a card bounds it by EXT_CSD GENERIC_CMD6_TIME and PARTITION_SWITCH_TIME, far below a slow write's program time, so a long `emmc_busy_ns` with this key short keeps a bootloader's partition switch working |
| `emmc_erase_ns` | `emmc_busy_ns` | the card's busy time after a CMD38 erase, ns (`RsiConfig::erase_ns`; a card bounds it by ERASE_TIMEOUT_MULT) |
| `cycles_offset` | 0 | the cores' `CYCLES2:CYCLES` start this many cycles apart at power-on and after every reset: the slave's at the value when positive, the master's at its magnitude when negative, the other at 0 (the PRM's reset value). The two chips are separate parts whose counters nothing synchronises, while the emulator starts both together, so a firmware that compares one chip's count with the other's sees equal counts it would not see on the unit. The counters then advance as before (while `SYSCFG.CCEN` is set) |
| `uart_baud` | `false` | a UART transmit DMA transfer (DMA10, DMA12) completes when its bytes have left at the line rate: bytes × frame bits × divisor × 16^(1−EDBO) / SCLK0 (HRM "Bit Rate Generation", p. 25-5; the frame from `UART_CTL`, Table 25-9: start bit, 5 + WLS data bits, PEN's parity bit, one stop bit and STB's, STBH's half; SCLK0 100 MHz). The bytes still reach the peer when the transfer starts. Off, or with `UART_CLK`'s divisor 0: 4000 core cycles whatever the length (`devices::dma::UartStrict`) |
| `uart_gate` | `false` | a UART transmit transfer moves its bytes only while `UART_CTL.EN` and `UART_IMSK.ETBEI` are set (HRM p. 25-26, the interrupt request lines double as DMA requests): started without them it runs but holds (`dma<n> held (uart<u> off)`) until a `CTL`/`IMSK` write sets both. A reply lands in the receive ring only with `EN` and `IMSK.ERBFI`, else `uart<n> rx dropped (uart off)` |
| `peer_crc` | `false` | the PSoC and Nordic peers check every received frame's CRC-8 (computed as they compute their own: the guest's table, or S-06.003's with `[os] crc = "s06"`) and drop one that is wrong, logged `uart<n> peer frame dropped (crc <got>, want <want>)`, as the factory's decoder drops it. With no table found the frame is kept. Off: the check byte is not read |
| `codec_boot_ns` | none | after a software reset (a write to register 0) the codec's registers are at their defaults, its address is NAKed for this many ns and its boot flags (`0x1880`, `0x1980` bit 7) read clear until then. None: the reset is instant |
| `codec_clocks` | `false` | the codec clocks the TDM bus (both SPORTs, so both cores' audio blocks) only while FLL1 (`0x171` bit 0), SYSCLK (`0x101` bit 6) and AIF1's bit-clock and frame masters (`0x500` bit 5, `0x502` bit 1) are set; a reset stops it. Off: frames from reset |
| `emmc_ri_enabled` | `false` | the eMMC controller's IDMAC sets `IDSTS.TI`/`RI` at a transfer's end only when `IDINTEN` enables the bit (HRM p. 33-13, IDMAC transmission and reception step 10, "by setting the receive interrupt, when enabled"). The register table (Table 33-36) states no condition, so the manual is ambiguous; off, the bits are set whatever `IDINTEN` holds. With any of these eMMC keys, or `[dcache] check`, on, a done bit asked for (a descriptor closed without DIC) with its enable clear is logged `rsi flag idsts RI ...` (whichever way this key decides the bit; no line without one of them): a firmware that polls it with `IDINTEN` clear relies on the reading the model takes |
| `emmc_stream` | `false` | the eMMC data phase moves each block (`BLKSIZ`) to or from memory as the card's bus delivers it, descriptor by descriptor (HRM p. 33-13 steps 7 and 8), `DTO` with the last; the phase takes as long as before. A command issued before the phase ends drops the rest of it. Off: every byte moves at the phase's end, with `DTO` |
| `emmc_idmac_lag_ns` | 0 | (implies `emmc_stream`) a read's last block reaches memory, its descriptor closes and `RI` is set this long after `DTO`, ns: `DTO` says the card's bytes are in the FIFO, not that the IDMAC has written them (HRM p. 33-14, "Abort Operation"). The card itself is ready at `DTO`: it takes the next command within the lag, and a data phase started then lands the late block first. The bound is assumed, not measured: a firmware that reads the buffer right after `DTO` is exposed for this long |
| `gp_timer_hardware` | `true` | the GP timers (TIMER0, both chips) follow the hardware-true rules where a unit and the reference boot emulator differ (`devices::timer::TimerRules`, [devices/timer.md](devices/timer.md)): continuous PWMOUT requests as `IRQMODE` says (at `DLY`, at `DLY + WID` or at the period's end, the first in the first period) with no 1000-count period floor; with the timer's `STOP_CFG` bit 0 a PWMOUT stop waits for the end of the period or pulse, and a start before then cancels it; a timer started in IDLE mode does nothing; `STAT_ILAT` is a write-one-to-clear latch. The request timing, the stops and the missing floor are what a unit's timer 7 showed (the hardware sweep's timer cases, [devices/measured.md](devices/measured.md)); the idle timer and the latch are the HRM's (Tables 21-5, 21-31). Off (reference-compatible, the reading before 2026-12-20): one request a period, the first a period after the start, whatever `IRQMODE` says, the period at least 1000 counts, every stop at once, `STAT_ILAT` stored as written; the reference replay (`crates/devices/tests/refboot_replay.rs`) compares that behaviour. The rest of the timer model (the count, the buffered `PER`, `WID`, `DLY`, `CFG` kept while running, the errors, the broadcast registers) is the hardware's under both |
| `dma_stat_hardware` | `true` | DMA `STAT` of channels 0-17 (both chips) reads as a unit's master did in the hardware sweep's read and mask passes: the bus-width fields always (MBWID 1, PBWID 2, `0x6000`, read-only) and RUN 2, data transfer (`0x6200`), while a channel runs, whatever its flow (HRM Table 19-30). The W1C bits (IRQDONE, IRQERR, PIRQ) are the same under both; the model has no state for IRQERR, `ERRC`, PIRQ, `FIFOFILL` or `TWAIT`, which read 0, but on MDMA0 with `mdma0_hardware`. Off (reference-compatible): no bus widths, RUN 1 (`0x100`), as the reference boot emulator, whose replay (`crates/devices/tests/refboot_replay.rs`) compares every `STAT` read. DMA18-21 (`devices::mdma`) read the bus widths and RUN 2 under both ([devices/dma.md](devices/dma.md)) |
| `port_inen_hardware` | `true` | each GPIO port's (A to C, both chips) `INEN`, `INEN_SET` and `INEN_CLR` are one register: `INEN_SET` sets bits of `INEN`, `INEN_CLR` clears them, all three read `INEN` (HRM Tables 20-18 to 20-20; a unit's read passes read the same word at all three on every port, [devices/gpio.md](devices/gpio.md)). And `INEN` enables the input: `DATA` reads the pin where it is set and the output flip-flop elsewhere (HRM Table 20-8), and the PINT sees a pin only where it is set, as a unit's read passes show. Off (reference-compatible): three stored registers, each reading what was written to it, and every pin's level in `DATA` and the PINT, as the reference boot emulator, whose hold run reads port A's `INEN` as 0 after an `INEN_SET` of `0x80` and the PA2 strap with its `INEN` clear |
| `port_data_set_clr_hardware` | `true` | each GPIO port's (both chips) `DATA_SET` and `DATA_CLR` read the output latch, as `DATA_TGL` does, as a unit's master and slave read them on every port the hardware sweep's read passes covered ([devices/gpio.md](devices/gpio.md)): an input pin's level shows in `DATA` only. Off (reference-compatible): they read as `DATA`, as the HRM says (p. 20-45, Tables 20-9 and 20-10) and the reference boot emulator has them. Unit and manual disagree here |
| `imask_hardware` | `true` | both cores' `IMASK` read through its MMR (`0x1FC02104`) has bits 4:0 set: they are read-only and always set (PRM Table 4-30, p. 4-77), and a unit's master reads `0x881F` there. The register, what `CLI` saves and what `STI` stores are unchanged ([interpreter.md](interpreter.md), semantics decision 25). Off (reference-compatible): the MMR reads the register as stored, as `cpu-bf`'s `cli_clears_imask_reference_compatible` test expects |
| `sec_hardware` | `true` | the SEC (both chips) as a unit's case-sec showed it: a write to `SEC0_RAISE` pends its source whatever `SCTL.SEN` holds and reads back the value written (HRM Table 8-26 has `SEN` gate only the source's input), and a source's input is seen as a level where its peripheral reports one (GP timer `n`'s latched request, `DATA_ILAT`, for source `TIMER0_TMRn`): a write of 1 to a level source's `PND` while its input is asserted leaves it pending, and setting `SEN` while the input is asserted pends the source, level or edge ([devices/sec.md](devices/sec.md)). Off (reference-compatible): a raise with `SEN` clear is dropped and `RAISE` reads 0, the inputs are not looked at |
| `mdma0_hardware` | `true` | MDMA0 (DMA16/17, both chips) as a unit's case-mdma0 showed it: either channel may be enabled first (a source waits with its FIFO full instead of completing alone), a destination enabled before its source pends the source's SEC source, the stream completes 348 core cycles plus 39.5 an element after both run (two timed points), a stop mid-stream keeps what has moved, INT on Y count in 1-D and a start address not aligned to `MSIZE` are errors (`ERRC` 0 and 2), `STAT.FIFOFILL` reads the stream's states, and the descriptor list and array fetch at the enable (not measured) ([devices/dma.md](devices/dma.md)). Off (reference-compatible): the destination waits for its source, which runs alone as any channel, and the pair completes `done_cycles` (4,000 core cycles) after pairing, or at its bytes' rate on the exact-timing tier |
| `rcu_hardware` | `true` | RCU0's word at `+0x24` (`SVECT1`, both chips) reads the value of the RCU's previous 32-bit read, as a unit's slave did, read one word at a time in one order ([devices/rcu.md](devices/rcu.md)); the other words up to `MSG` read `SVECT0`. Off (reference-compatible): `+0x24` reads `SVECT0` too |
| `irq_idle_high` | `true` | the slave's three audio interrupt inputs, active low, as a unit's slave read them: PB4 (codec) and PC14 (headphone DAC) idle high, their chip models never asserting them; PA15 (class-D amplifier) is high while the amplifier's registers have it driven (`0x2011` = 5, which the OS writes just before it unmasks the interrupt) and no status is pending, low otherwise, and the amplifier's enable, PA11, low resets those registers ([devices/gpio.md](devices/gpio.md), "The slave's audio interrupt lines"). Off (reference-compatible): all three low, which the OS takes as interrupts that never end: on the timed tier its slave serves PINT1 1750 times a second and PINT2 1000 times, reads the chips' status over I2C each time and logs `codec pint(1): 0x100000` 760 times a second |
| `hardware_true` | `true` | every hardware-true key at once: `gp_timer_hardware`, `dma_stat_hardware`, `port_inen_hardware`, `port_data_set_clr_hardware`, `imask_hardware`, `sec_hardware`, `mdma0_hardware`, `rcu_hardware` and `irq_idle_high` take it as their default, and each one given in the table wins (`hardware_true = false` with `dma_stat_hardware = true` is the reference's readings but the DMA's). These are the places where a unit (and mostly the HRM) and the reference boot emulator differ; the unit's reading is the default, and `hardware_true = false` gives the reference's, which its replay compares ([devices/measured.md](devices/measured.md), "Hardware-true keys"). The config hash sees the keys it sets, so a file with it hashes, and its snapshots load, as one with those keys written out |

## Data cache contents and coherency (`bus::dcache`, `[dcache]`)

Off by default: a board without the table runs, hashes and snapshots as before, and costs
nothing (the core asks the bus once per run). With it the bus of each chip chosen keeps the
data cache's lines (PRM ch. 7: 16 KB per block, 2-way, 256 sets of 32-byte lines, one or two
blocks as `L1DM_DCTL.CFG` gives) and the core reports every data access outside L1, every
`FLUSH`, `FLUSHINV`, `PREFETCH` and every `L1DM_DCTL` write, decoding cacheability from its
CPLBs and `DCTL` (write-back, write-through, uncached, `CBYPASS`). The translator then sends
every access outside L1 through its helper and runs cache instructions on the interpreter, and
the wait-loop fast-forward is off, so a run is several times slower.

| Key | Default | Meaning |
| --- | --- | --- |
| `contents` | `false` | the core sees the cache's bytes and a DMA sees memory: dirty lines reach memory only on replacement, `FLUSH`, `FLUSHINV` (or a reconfiguration with `reconfig = "write_back"`), a DMA under a line is not seen until the line is invalidated. Off: memory stays coherent, as without the table |
| `check` | `false` | record the coherency findings below (with `contents` off the model still tracks what the cache would hold) |
| `cores` | `"both"` | `"master"`, `"slave"` or `"both"`. The two chips have separate memories, so there is no cross-core sharing to check |
| `policy` | `"round_robin"` | replacement in a full set: `round_robin` (PRM p. 7-44), `lru`, `random` |
| `seed` | 1 | the seed of `random`; each one gives its own order |
| `reconfig` | `"drop"` | a change of `DCTL.CFG` or `DCBS` re-initialises every line invalid (PRM p. 7-12): `drop` loses dirty lines, `write_back` writes them first |
| `stop` | `false` | end the run (`End::Halt`, "dcache: corruption (CLASS)") after the quantum in which the first real finding of a corrupting class was seen |
| `log_limit` | 100 | findings kept in full per class (real ones up to four times as many) |

Findings, each with the core's pc and function, the line's fill and last store, the address,
and the DMA (device and channel) involved: `dma_write_under_line` (a DMA wrote memory under a
valid line: a hazard), `stale_read` (the core then read such bytes from the line), `dma_read_dirty`
(a DMA read memory under bytes a dirty line holds), `clobber` (a dirty line written back over
bytes a DMA wrote since the fill), `lost_dirty` (a reconfiguration dropped a dirty line),
`bypass_read_dirty` and `bypass_store_under_line` (an uncached or `CBYPASS` access met a line).
A finding is `real` when the bytes involved differ, counting for each byte its newest writer: a
core store over bytes a DMA wrote makes the line's the current ones, and a DMA over stored bytes
makes memory's so. The run's out directory gets `dcache.log`
(per site counts, then the findings) and `dcache.json` (per class and per site counts). The
boot ROM model's routines make their accesses as the core (`cpu_api::CachedBus`); the DMA
paths of every device go through `DeviceCtx::ram_read`/`ram_write`, which name their channel. A
misaligned access that crosses a line is one access to each line, each by its own page's
cacheability. In the window, which writes no out directory, the stop names the finding's class.

A debugger (the GDB stub, the window) reads what the core sees. Its writes go to both copies, the
line's and memory's, and are not findings, so neither a write-back, an invalidation nor a DMA
brings the old bytes back. A checkpoint (the debugger's way back) holds the lines, the
replacement state and the generator with the RAM; returning to one from before a `stop` clears
the stop, while the findings and counts stay those of everything the run saw. A scenario run (a
board without the OS) has no data cache model and refuses the table.

Not modelled: the instruction cache's contents (fetches read what the core sees through the
data cache, so a missing `IFLUSH` after writing code is forgiven), the cache's timing (the timing
model has its own tags), the boot kernel's payload loads as DMA (they are modelled as the core's
stores through the cache, though the boot modes load over MDMA0, HRM Table 36-19, so a line held
across a boot call is not seen as a hazard), parity, extended data access to the tags, and tag
state surviving a reset (a reset drops every line; enabling the cache, `CFG` 0 to non-zero,
initialises the lines invalid per PRM p. 7-12).
