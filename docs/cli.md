# `emu-xy`: the headless runner

`emu-xy` (crate `cli`) runs a board file headless on `cpu-bf`, the interpreter or the
translator, and writes the run's traces. The `cost` subcommands
([timing_model.md](timing_model.md)) are separate and are not covered here.

```
emu-xy run    BOARD.toml [--scenario FILE] [--out DIR] [--core interp|translator]
                         [--clear-code-cache] [--flash FILE | --bootloader FILE|waffle-boot]
emu-xy replay BOARD.toml EVENTS            [--out DIR] [--core interp|translator]
emu-xy precompile BOARD.toml [--until-ms N] [--threads N] [--if-missing] [--for-report] [--prune]
                             [--flash FILE | --bootloader FILE|waffle-boot]
emu-xy memory-report BOARD.toml [--restore FILE] [--scenario FILE] [--from-ms N] [--ms N]
                       [--warm-up-ms N] [--elf FILE] [--assume WHAT=l1|l2|ddr]... [--top N]
                       [--tsv FILE] [--flash FILE | --bootloader FILE|waffle-boot]
```

(`precompile`: "Pre-translation" below; `memory-report`: "Memory report" below.)

```
emu-xy fetch-waffle-boot [--url URL] [--dir DIR]       (also: emu-xy --fetch-waffle-boot)
```

downloads the latest waffle-boot release into the per-user folder, where an `[os]` board with no
boot source boots it ([board.md](board.md), "Boot source"): only when run, never at start-up.
It prints what it installed, or that the latest release is already there. `--url` names another
GitHub API latest-release URL, `--dir` another folder.

`emu-xy --version` (also `emu-xy-gui --version`) prints the version and the commit it was built
from, for example `emu-xy 0.3.4 (0123456789)` (CONTRIBUTING.md, "Versions").

- `--scenario`: a run directory of the reference boot emulator (with its `<run>.json` beside
  it), a `<run>.json`, or an input script. The reference is the maintainers' whole-image
  emulator; its runs are not public, and the scenario board exists to compare against them. It
  replaces the board file's `[scenario] run` or `[scenario] script`, whichever kind it is.
- `--out`: the output directory, `./out` by default. It is created. An `[os]` board writes it
  only when an output is asked for: `--out`, `--snapshot-at`, `--record`, `--replay`, a file
  `[io]` writes, or `[os] log_from_ms`. Without any of them it is the **plain run** (below).
- `--core`: the `cpu-bf` tier. It replaces `[cpu] tier`.
- `--clear-code-cache`: delete the translator's code cache files (`*.ccache` in the directory
  `[cpu] code_cache` or `EMU_XY_CODE_CACHE` names; nothing else) before the run. See "The code
  cache" below.
- `--flash FILE`, `--bootloader FILE|waffle-boot`: the `[os]` board's boot source in place of
  the board file's ([board.md](board.md), "Boot source"): a unit's SPI flash image, or a
  bootloader LDR booted from a flash the emulator builds around it (`waffle-boot`: the
  downloaded one, also the default when the board file names neither). One of them at most; `replay` and
  `precompile` take them too. `--flash` also replaces a scenario board's `[images] flash`.
- `replay`'s `EVENTS`: an input script. It takes precedence over `--scenario` and
  `[scenario] script`.

`emu-xy run` prints one line, `end: ...`, with how the run ended and its counts. It exits
non-zero, with the message on stderr, when the run cannot be done.

**The plain run** (`[os]` boards). With no output asked for, `emu-xy run` writes nothing
and watches nothing: the board is built with no observers (`board::os::Observers::NONE`,
[board.md](board.md), "Observers"), so no function-entry or MMR hook, no report marks, no screen or
audio hash, no backing-store audit, no link capture. The guest runs exactly as in a run with `--out` (the same
schedule, the same machine state at every stop; `crates/cli/tests/os_observers.rs`). It prints
`end: <End>` and `time <ns> ns, executed [<master>, <slave>]`, the guest time and the
instructions each core executed (the `schedule:` line's `executed` of a run with
`EMU_XY_STATS`). `--restore` and `--scenario` keep it plain. The stall window differs: a
report run stalls after `[os] stall_ms` (default 2000 ms on the `timed` and `model` tiers, 200 ms on the others) without a new function entry; a plain
run watches for a stall only when `stall_ms` is set and not past the run's limit, and with
`stall_ms` unset it has no stall detector. A plain run that does reach a `stall_ms` it was not
watching (a last quantum past the limit) stops with an error instead of an end that might differ
from the report run's. `EMU_XY_STATS` turns on the `stats` observer, so its `marks:` and
`mmrtop` lines are filled, still without writing the report.

## Two kinds of board

The board file says what to run.

- **Program board** (`[program] file`). A flat binary is loaded at `base` and the core starts
  at `entry` in supervisor mode with the reset state (SP and FP at `sp`).
  - The devices are the bootloader subset (`devices::bootloader::install_with` with its
    defaults: no flash image and no UART peer rules).
  - The PSoC is on UART0 and the Nordic on UART1, both as DMA endpoints, so an input script
    reaches them.
  - The machine is `bus::Machine` with one core at `[cpu] hz` and the quantum
    `[run] quantum_ns`, so `IDLE` skips board time to the next event.
  - The run ends when one of these happens: the core halts (`EMUEXCPT`: `halt Emulation`) or
    faults; nothing can happen any more (`stuck`: idle, no event pending); a breakpoint; or
    board time reaches `[run] limit_ns` (`limit`).
  - This kind runs on both tiers.
- **Reference scenario** (`[scenario] run`, or `--scenario` naming a run). This is the OP-XY board
  of `docs/board.md`, which follows the reference step by step through the core's step controller
  (`cpu_api::Cpu::set_step_controller`).
  - Both `cpu-bf` tiers implement the step controller (`docs/interpreter.md` "Step control"):
    the translator runs the interpreter path while a controller is installed. The board
    invalidates translations after each run slice for RAM writes the core did not see
    ([board.md](board.md), "RAM a core keeps itself").
  - A core without it (`set_step_controller` answers `false`) stops before anything is written,
    with `core lacks step controller: ...`, which lists what the board needs: a
    `StepController::before` call before every instruction with the full `StepInfo`;
    `StepAction::stop` (`Exit::Breakpoint(pc)`, the instruction not executed, then a `Resumed`
    call); `StepAction::cycles` (`CYCLES2:CYCLES` preset for the instruction that reads them);
    RTI performed by the core after the call.
  - An input script cannot be combined with a scenario: the scenario's UART peers come from its
    json.

## Board file reference

The file is TOML (the subset `board::toml` reads: strings, integers in decimal or `0x` hex with
`_` separators, booleans; no arrays). Relative paths are resolved against the file's directory.
The `[cpu]`, `[run]`, `[program]`, `[trace]` and `[scenario]` tables reject unknown keys.

| Table | Key | Default | Applies to | Meaning |
|---|---|---|---|---|
| `[images]` | `regions` | none | scenario | the image's region table (`docs/board.md`) |
| `[images]` | `flash` | none | both | a 1 MiB SPI flash image (a unit's dump). On an `[os]` board one of the boot sources (`docs/board.md` "Boot source"); on a scenario board it replaces the scenario's flash |
| `[images]` | `bootloader` | `"waffle-boot"` | os | a bootloader LDR stream the master boots from a flash built around it, or `"waffle-boot"`, the downloaded one (`emu-xy fetch-waffle-boot`), which is also what a board with neither key boots; not with `flash` |
| `[names]` | `functions` | none | both | `ADDR<TAB>NAME` function table for `trace.log` |
| `[names]` | `rom` | none | both | the ROM's function table |
| `[names]` | `elf` | none | both | ELF files (space-separated paths, `"boot.elf os.elf"`): their `.symtab` functions (`STT_FUNC`, with sizes) and data objects (`STT_OBJECT`) name addresses beside the tables (an ELF name wins at a shared address): in `trace.log` and the stub lines of program and scenario runs, the OS board's `profile.txt` (not its `master.log`/`slave.log`, whose names stay `[os] functions`), the window's "where" lists and its debugger (`docs/frontend.md`). ELF32 little-endian Blackfin files only (`board::elf`); read when the board file loads, so a bad file fails it. Not in the config hash |
| `[paths]` | `root` | none | scenario | the root that the scenario's relative paths are under |
| `[rom]` | `i64_div_remainder` | `true` | scenario | whether the ROM model's 64-bit divisions, signed and unsigned, return the remainder in R3:R2; `false` selects the reference's behaviour (`docs/board.md`) |
| `[cpu]` | `master` | `"cpu-bf"` | both | `cpu-bf`, the only core |
| `[cpu]` | `slave` | none | scenario | a second core of that kind for the slave (`Board::with_slave`) |
| `[cpu]` | `tier` | `"timed"` | both | `interp`, `translator`, `model` or `timed`. `model`: the interpreter with the timing model (`docs/timing_model.md`), so the board advances by model cycles and `[io] perf`'s load is model cycles over clock cycles; an OS run with an output directory also writes `timing.txt`, each core's cycles by rule and memory counters; slow, for comparisons with a unit. `timed`: the translator charged with the model's costs (`docs/translator.md`, "Timed translation"), the model's load at translated speed (with the timing features, its exact memory pricing at about a third of the speed); its `timing.txt` has the run-time rules only. Build with `--features timing-fetch,timing-data` for the cache and memory rules |
| `[cpu]` | `timing_overrides` | none | both | with `tier = "model"` or `"timed"`: a file of rule values, lines `RULE-KEY VALUE [STATUS]` (the format of `emu-xy cost --overrides`) |
| `[cpu]` | `hz` | 400 000 000 | program | the core clock (CCLK) |
| `[cpu]` | `code_cache` | none (off) | both | a directory for the translator's persistent code cache ("The code cache" below) |
| `[run]` | `quantum_ns` | 10 000 | program | the machine quantum (`docs/interfaces.md`) |
| `[run]` | `limit_ns` | 1 000 000 000 | program | where a run stops: board time, ns |
| `[report]` | `only` | none | `[os]` | limit the OS run's report to these guest address ranges ("Limiting the report" below) |
| `[program]` | `file` | (required) | program | the flat binary |
| `[program]` | `base` | `0x11a00000` | program | the load address (L1 instruction SRAM) |
| `[program]` | `entry` | `base` | program | the start PC |
| `[program]` | `sp` | `0x11b01ff0` | program | SP and FP at the start |
| `[trace]` | `mmr` | `"mmr.log"` | program | the MMR log's name; `""` turns it off |
| `[trace]` | `functions` | `"trace.log"` | program | the function-entry log's name; `""` turns it off |
| `[trace]` | `events` | `"events.log"` | program | the events log's name; `""` turns it off |
| `[scenario]` | `run` | none | scenario | a reference run directory or its `.json` |
| `[scenario]` | `from_reset` | `false` | scenario | start at the reset vector (`docs/board.md` "From reset") |
| `[scenario]` | `script` | none | program | an input script |

An `[os]` board's `[os]` and `[io]` keys are in `docs/board.md` ("Headless run" has the `[io]`
table). Two of the `[os]` keys name OTP files, three shape the eMMC card, and one
gives the card a stored user area:

| Table | Key | Default | Applies to | Meaning |
|---|---|---|---|---|
| `[os]` | `otp` | none (empty OTP) | os | the master chip's OTP contents, a text file (`docs/board.md` "OTP contents"); read when the board file is loaded, a bad line fails the load with `path:line: message` |
| `[os]` | `otp_slave` | none (empty OTP) | os | the slave chip's, likewise |
| `[os]` | `emmc_flush_ns` | the card's program time (0) | os | a FLUSH_CACHE switch's busy time, ns (`docs/board.md` "The eMMC card's flush and cache") |
| `[os]` | `emmc_flush_fail` | none | os | the FLUSH_CACHE switches that fail, from 1: `2` or `"2 5"` |
| `[os]` | `emmc_cache` | `false` | os | the card's volatile cache, active while CACHE_CTRL is 1 |
| `[os]` | `user_area` | none | os | a card container whose user area (the yaffs2 and FAT volumes) replaces the card's when the file exists; the boot partitions stay those of `emmc`/`os` (`docs/frontend.md` "Storage": the window's storage browser keeps added files there) |

The `[strict]` table turns on behaviours of the silicon the emulator otherwise forgives, one
key each, all off by default: `self_nest` (SYSCFG.SNEN obeyed), `ram_fill` (a 32-bit word in
RAM at power-on instead of zeros), `unclaimed_mmr` (an unclaimed system MMR is a bus error that
raises the core's hardware error on the SEC), `emmc_cmd_ns`, `emmc_data_ns`, `emmc_busy_ns` (the
eMMC card's response latency, read access time and busy time after a write), `emmc_switch_ns`,
`emmc_erase_ns` (its busy time after a switch and after an erase, `emmc_busy_ns`'s when unset),
`cycles_offset` (the two cores' cycle counters start apart), `uart_baud` (UART transmit DMA at the line
rate), `uart_gate` (UART DMA only with `CTL.EN` and the `IMSK` request bits), `peer_crc` (the PSoC and Nordic
peers drop a frame with a wrong CRC-8), `codec_boot_ns` (the codec NAKs and reads unbooted for a time after
its software reset), `codec_clocks` (the TDM clocks only with the codec's clock set-up). Nine keys where a
unit and the reference boot emulator differ are on by default instead: `gp_timer_hardware`,
`dma_stat_hardware`, `port_inen_hardware`, `port_data_set_clr_hardware`, `imask_hardware`,
`sec_hardware`, `mdma0_hardware`, `rcu_hardware` and `irq_idle_high` (the slave's audio
interrupt inputs idle high); `hardware_true = false` turns all nine off (the reference's
readings). It applies to `[os]` boards;
the keys and what each models are in `docs/board.md` "Strict behaviours".

The `[nordic]` table chooses what the Nordic peer on UART1 does with the info exchange and
DFU: `behaviour` (`silent`, the default; `answer`, `refuse-dfu`, `no-greeting`, `fail-transfer
N`, `busy`), `sw_version`, `bl_version`, `boot_slot`, `enter_ms`, `exit_ms`, `reply_ms`. It needs `[os]`;
the frames, defaults and timing are in `docs/board.md` "The Nordic".

The `[psoc]` table gives the PSoC peer on UART0 its own bootloader: `behaviour` (`none`,
the default; `answer`, `enter-late N`, `fail-verify R`, `fail-status C`, `invalid-app`,
`no-greet`), `key`, `silicon_id`, `silicon_rev`, `bl_version`, `arrays`, `check`, `enter_ms`,
`return_ms`, `application` (a `.cyacd` path), `app_valid`, `version`, `before_enter`. It needs
`[os]`; the packets, defaults and timing are in `docs/board.md` "The PSoC's bootloader".
 A list of times is one string of times separated by spaces, since the subset has no
arrays: `screenshots = "7900ms 17900ms"` writes `screen_7900.bmp` and `screen_17900.bmp`.
Commas and a TOML list are refused.

A program board:

```toml
[program]
file = "prog.bin"
[names]
functions = "names.tsv"
[run]
limit_ns = 5_000_000
```

## The code cache

With `[cpu] tier = "translator"`, `[cpu] code_cache = "DIR"` keeps each compiled block's host
code in `DIR` (relative to the board file), one file per core (`master-<version>.ccache`,
`slave-<version>.ccache`), and a later run installs a block it would compile from there instead
of compiling it: a warm boot from reset compiles in about 0.1 s per core instead of 2 to 3 s,
a restore of a snapshot at 3600 ms in 0.1 s instead of 3 s.
How it works and why it is exact: `docs/translator.md`, "The persistent code cache".

- Off by default. `EMU_XY_CODE_CACHE=DIR` turns it on (or moves it) without editing the board
  file; `EMU_XY_CODE_CACHE=off` turns it off. Neither changes what the run does: the
  `schedule:` line and `os_report.txt` are the same with the cache off, cold or warm.
- **The cache is derived from your images** (it is host code compiled from TE's firmware), so
  keep it outside the repository: under `target/` (for example `code_cache =
  "/path/to/emu-xy/target/code-cache"`) or a user cache directory such as
  `~/Library/Caches/emu-xy`. `.gitignore` lists `code-cache/` as a safety net.
- A file is used only by the build that wrote it (its name carries the translator's code
  version); files of older builds stay until `--clear-code-cache` or a manual delete. A
  corrupt or mismatched entry is skipped and the block compiled.
- The files are read when the cores are built and written when they are dropped, at the end of
  the run; `emu-xy run` (and the window) also write them every 30 s while new blocks come in
  and on SIGINT or SIGTERM, then exit with status 130 or 143 (the timer and signal handling are
  in the host-side crate `crates/host`: the core keeps no clock). Those saves run on helper
  threads: the emulation thread only records each new block under a lock that a save holds
  while it copies the list of new entries (measured below 1 ms).
  A second signal during the save ends the process at once. A kill with SIGKILL loses what was
  compiled since the last save. Two runs sharing a directory at once: the last to write wins;
  the other's new blocks are compiled again next time.
- AArch64 and x86-64 hosts have it; elsewhere the run prints `code cache: ...` and compiles as
  before.
- `EMU_XY_STATS` adds `cache_hits`, `cache_misses`, `cache_rejected`, `cache_unpatchable` to
  the `translator:` lines. Blocks compiled with `EMU_XY_STATS` on carry an execution counter and
  are cached apart from those of a run without it.
- `EMU_XY_CACHE_LOG=PATH` (diagnostics) writes `PATH.master` and `PATH.slave`: one line per
  block the cache is consulted for (`hit-first`, `hit`, `miss`, `first-miss`, `s-` for a
  budget-tail single; and the pass's `pre...` lines), with its extent, key, wall-clock time and
  host time, and its instructions; and to stderr the cost of each periodic save. It changes no
  key. The lines hold guest addresses and disassembly: keep the files with the cache, outside
  the repository.

## Pre-translation

```
emu-xy precompile BOARD.toml [--until-ms N] [--threads N] [--if-missing] [--for-report] [--prune]
```

Fills the code cache of an `[os]` board before a run, so that a plain run or the window
installs a block from the cache instead of interpreting it 128 times and then spending about
300 us of Cranelift on the emulation thread (the stalls of a cold cache: boot at 0.40x against
0.59x warm, a key press reaching new code stalling one slice for over 100 ms).

- It builds the board as a plain run and the window do (no observers: the entries are the ones
  they look up; `--for-report` builds it with the report's instead, for runs with `--out`,
  whose function-entry hook keys `CALL` blocks apart), with `[cpu] tier = "translator"`
  whatever the board says, and the cache of `[cpu] code_cache` / `EMU_XY_CODE_CACHE` (refused
  without one).
- It runs the board headless from reset to the mark (`--until-ms`, default `[os]
  fast_start_ms`, else 10000 ms: the OS's main screen, where both cores' code is in guest
  memory). The booted memory image is the loaded `.ldr`, so the pass needs no loader parser of
  its own.
- Then each core's translator translates, without executing: every block it discovered, the
  static successors of every block transitively (both arms of a conditional branch, direct jump
  and call targets, the instruction after a call, the fall-through of a block cut by a loop
  bottom or the length cap, loop tops), the function tables the board file names (`[names]
  functions`, `[os] functions`), the words in guest RAM that point at a function prologue in
  code it found, and a budget-tail single for every instruction of the blocks the run compiled.
  How the keys are made to match a run's: `docs/translator.md`, "Pre-translation".
- It compiles on `--threads` threads (default: all the host has; the bytes are a
  single-threaded compile's) and writes the cache. On the factory OS board (M1 Max, load
  about 11): 45 s, 11 s of it the run to 3.6 s; master 181 K blocks (173 K added, 172 MiB),
  slave 152 K (146 K added, 155 MiB); peak memory 2.3 GiB.
- It prints one line: per core the blocks found, already cached, added, their KiB, the
  unpatchable ones, and the run's and the pass's times. `--if-missing` does nothing, silently,
  when the directory holds both cores' files of this build's code version (`emu-xy-gui --precompile`,
  which `tools/run-gui.sh` passes, does the same in the window's emulator process, with `--prune`).
  A core's file is written only once its translation completes (the stores are held until then,
  the run's compiles included), so a file present is a completed pass's; the window cancels its
  pass when it is closed (`docs/frontend.md`, "Start-up status"; `docs/translator.md`,
  "Pre-translation").
- `--prune`: once both cores' files of this build's code version are in the directory (written
  by this pass, or already there with `--if-missing`), delete the cache files of every other
  code version: the files named `<role>-<32 hex digits>.ccache` whose digits are not this
  build's, and nothing else (the fast-start snapshots, temporaries and any other file stay). A
  precompiled cache is about 410 MB per version and every change under `cpu-bf/src` makes a new
  version, so without it the directory only grows. It prints a line when it removed something.
- A pre-translated block is installed when a run promotes it (its 128th dispatch), not at first
  sight; once a run has promoted it the cache marks it and later runs install it at first sight
  (`docs/translator.md`), or, with a timing model, again at its promotion. So the first run after
  a pass interprets new code as a cold run does, but compiles almost nothing; the second is warm.

## Input scripts

The scenario format for `replay` and `--scenario` is `devices::script`, with timestamped input
events (keys, encoders, BLE and USB events). See `docs/devices/input_script.md`.
- A line is `<time> <event> [arguments]`, with the time an integer with a unit (`ns` or none,
  `us`, `ms`, `s`). Numbers are decimal or `0x` hex, hex payloads are digit pairs, and `#`
  starts a comment. The events and their arguments:

  | Event | Arguments | What it does |
  | --- | --- | --- |
  | `key` | `<0..71> down\|up` | presses or releases a key |
  | `keystatus` | 16 hex digits | the 8-byte key status the PSoC reports next |
  | `enc` | `<0..3> <delta>` (signed 16-bit) | turns an encoder by `delta` steps |
  | `knob` | `<0..5> <0..65535>` | sets a knob's raw value |
  | `ctl` | `<index> <value>` | sets one raw control value |
  | `power` | `active\|standby\|off\|charge\|lowbat\|grace\|<code>` | reports a power state |
  | `battery` | `<removed\|discharging\|charging\|n> <charge %> <temp °C> <current mA> <mV>` | reports the battery |
  | `psoc` | `<id> [hex payload]` | any frame from the PSoC |
  | `ble connect`, `ble disconnect` | `<conn 0..15>` | a BLE connection opens or closes |
  | `ble midi` | `<conn> <hex bytes>` | BLE MIDI bytes on a connection |
  | `ble greet` | `[flag hex, default aa]` | the Nordic's start-up greeting |
  | `nordic` | `<id> [hex payload]` | any frame from the Nordic |
  | `usb ...` | below | the host behind the USB0 cable |
  | `reset system` | none | a system reset of the board, as `RCU0_CTL.SYSRST` makes one |
  | `reset hardware` | none | a hardware reset (the `SYS_HWRST` pin) |
  | `power cycle` | none | power off and on: memory and every register lost, flash and eMMC kept |

  Events at the same time keep their file order.
- Each event is scheduled at its time as a DMA injection to its peer (the PSoC on UART0 or the
  Nordic on UART1), the way `devices::chip::attach_peers` makes them.
- The `usb` events (`usb plug`, `usb unplug`, `usb midi`, `usb msc write|read|dump`, `usb cdc
  send|sendfile`) go to the host behind the master's USB0 cable and
  need an `[os]` board with `[usb] host = true`; a run refuses them otherwise, before it starts.
  Their host files are relative to the script's directory. Syntax, waiting and failure rules:
  `docs/devices/input_script.md`, "USB".
- The reset events (`reset system`, `reset hardware`, `power cycle`) go to the board and need an `[os]` board; a `[program]` board refuses them. What each keeps
  and loses: `docs/devices/input_script.md`, "Resets"; how the board performs it:
  `docs/board.md`, "Resets".
- `events.log` records the events the run was fed, in the same format, so a run's events log
  replays it (record and replay). It is the script as parsed and formatted again, so
  the text can differ from the input while the events are the same (`3ms enc 0 1` is written
  `3000000ns ctl 1 1`).

## Snapshots and record/replay (`[os]` boards)

```
emu-xy run BOARD.toml [--scenario SCRIPT] [--snapshot-at MS [--snapshot-out FILE]]...
                      [--restore FILE] [--record DIR [--snapshot-every MS] | --replay DIR]
```

- `--snapshot-at MS` writes a board snapshot at the first step boundary at or after `MS` guest
  milliseconds, to `snap_<MS>ms.bin` or the `--snapshot-out` that follows it. It may repeat.
- `--restore FILE` starts from a snapshot instead of reset (the same as `[os] restore`). The
  file is a board snapshot or a machine snapshot, told apart by its first eight bytes
  (`OPXYSNAP`, `EMUXYMC1`); anything else is refused as neither.
  - A **board snapshot** (`--snapshot-at`, `--record`, the window's fast start): its header holds
    the hash of the timing keys and of the images; a board file or image that differs is
    refused. A scenario's first inputs that the snapshot already holds (its `sent` count) are not
    sent again, so `--restore` with the scenario of the run that wrote it continues that run.
  - A **machine snapshot** (the window's Ctrl+S, `bus::Machine::snapshot`: timeline, cores,
    buses with RAM and devices, input queues; `docs/frontend.md` "Recording, replay,
    snapshots") is restored into the board built from the board file, as the window's Ctrl+L
    does, and the run starts at its guest time. It has no header, so **it is valid only with the
    board file and images it was taken with**, and only part of that can be checked: refused are
    a snapshot taken with another flash image, another `[cpu] hz`, quanta (`[run] quantum_ns`,
    `[os] fine_quantum_ns`) that do not include the quantum it holds, and a device whose own
    snapshot differs in kind (a USB host on one side only, `[usb] host`; a `[nordic]` or `[psoc]`
    peer on where it was off, or off where it was on). Nothing else is checked: another card
    image (`[os] emmc`, `os`, `content`; the card's snapshot holds only the sectors written),
    another active peer behaviour or its values, and the other keys of a board snapshot's config
    hash (`docs/board.md`, "Snapshots and record/replay") are **not** detected, and the run goes
    ahead with the restored machine and this board's settings. What a board snapshot carries
    beyond the machine starts as on a fresh board: no inputs counted as sent, no fine-quantum
    window open (the policy opens one at its next trigger), the backing-store audit off, and the
    report's marks (`os from` is `None`: the OS's arrival is not known; the stall window and the
    other marks start at the snapshot). `os_report.txt` says so in a line after `time`:
    `restored from a machine snapshot at <ns> ns: ...`. A short file, one with bytes after the
    machine, or one whose structure is damaged is refused with a message that starts with its
    path (a damaged RAM byte is not structure and is not detected). With a machine snapshot:
    - `--scenario`/`[scenario] script`: every input is sent (none is known to be in the
      snapshot), so a script with an input timed before the snapshot is refused;
    - `--replay` is refused (the recording's inputs cannot be matched to a snapshot that keeps
      no count of them); `--record` is refused as from any snapshot (it starts from reset);
    - `--out`, the plain run, `--snapshot-at` (which writes an ordinary board snapshot, so it
      converts a machine snapshot into one), `EMU_XY_STATS` (its counts start at the restore)
      and the code cache work as with a board snapshot. Two runs from one machine snapshot with
      the same board file write the same files (test `crates/cli/tests/os_machine_snap.rs`).
- `--record DIR` writes `inputs.rec` (every input as sent: its line in the input-script format
  with a `# sent <ns>` comment, the guest time it was handed to the queue), `end.txt` (the end
  digest) and, with `--snapshot-every MS`, `snap_<ns>.bin` files. It starts from reset.
- `--replay DIR` sends `DIR`'s inputs at their recorded send times instead of the scenario's
  and fails unless the end digest equals `end.txt`. With `--restore` of one of `DIR`'s
  snapshots, the inputs the snapshot holds are skipped and every line but `audio` is compared
  (the audio hash covers only what was drained since the restore).
- `[os] fast_start_ms` is the window's (`emu-xy-gui`'s fast start, `docs/frontend.md` "Fast
  start"); `emu-xy run` ignores it, and it is not in the snapshot's config hash.

The end digest (`end.txt`, also appended to `os_report.txt`): the guest time; each core's PC,
cycles and instruction count; a hash of each core's bus snapshot (RAM, backing store, devices);
a hash of the whole board state (`OsBoard::state_bytes`); the frame's pixel hash; and the hash of
the DAC words drained. The format is in `crates/board/src/os_snap.rs`; `docs/board.md`
"Snapshots" says what is saved.

## Outputs

These files are written to the output directory of a program run. Nothing in them depends on
the wall clock, and the two tiers write identical files.

- `mmr.log`: every MMR access and every device model line (`docs/trace_formats.md`).
- `trace.log`: the entry counts of the functions that `[names]` names, at `CALL` targets.
- `events.log`: the input script as run.
- `end.json`: the end, `time_ns`, `cycles`, `instructions`, `pc`, and the line, entry and event
  counts.

A reference scenario writes the board's outputs (`docs/board.md` "Outputs").

An `[os]` board with an output (see `--out` above) writes `os_report.txt`, `mmr_*.tsv` and what
`[io]` asks for (`docs/board.md`); after a run in which the board was reset, `reset.log`:

- `reset.log`: one line per reset, in order, `<ns> <kind> <cause> requested <ns>`, ended by
  `\n`: the guest time the board performed it (the end of the quantum the request fell in), the
  kind (`system`, `hardware`, `power-cycle`), the cause (`watchdog`: the watchdog's expiry
  through the SEC's fault interface, HRM Table 22-2 and chapter 8; `fault <sid>` for another
  fault source; `software`: `RCU0_CTL.SYSRST`; `script`: an input-script event) and the guest
  time it was requested. A reset the slave chip asks for is not performed and its line ends
  ` slave (not performed)`. `os_report.txt` repeats each line as `reset <line>`. A run without a
  reset writes no `reset.log` and the same `os_report.txt` as before.

and, when the eMMC card took any CMD6 SWITCH:

- `emmc.log`: one line per CMD6 and per loss of the card's volatile cache, in time order, each
  ended by `\n`: `<ns> cmd6 <partition> <access> <index> 0x<value> r1 0x<r1> <status> busy
  <busy_ns>[ flush <n>][ committed <sectors>]` and `<ns> cache dropped <sectors> (<cause>)`.
  The fields are in `docs/devices/rsi.md` ("emmc.log"). It lists the switches since the board
  was built (with `--restore`, since the snapshot), resets included.

and always this one:

- `link.log`: the bytes on the master's two serial links, UART0 (the PSoC) and UART1 (the
  Nordic), in both directions and on both data paths (DMA and the `THR`/`RBR` registers), as
  they cross the wire, undecoded (`devices::link`). HRM chapter 25,
  "UART Port Controller (UART)", "UART Data Transfer Modes": core mode p. 1045 (Table 25-19,
  `THR`, p. 1083; Table 25-13, `RBR`, p. 1073), DMA mode p. 1049; the channels are DMA10/11
  (UART0 TX/RX) and DMA12/13 (UART1), Table 19-3, pp. 753–754.
  - One line per burst, `<ns> <dir> <port> <hex>`, each ended by `\n`, no header:
    - `ns`: the guest time of the burst's first byte, in ns, decimal;
    - `dir`: `tx` (sent by the master) or `rx` (towards the master: the peer models' replies,
      and the input script's injections, which reach the master as the peers' frames);
    - `port`: `uart0` or `uart1`;
    - `hex`: the raw bytes as lowercase hex without separators, framing and all.
  - Bursts:
    - each DMA transfer is one line: a memory-read transfer on DMA10/12 (`tx`), or a frame
      written into the DMA11/13 receive ring (`rx`);
    - register-path bytes (each `THR` write, `tx`; a frame queued for `RBR` while the ring is off,
      `rx`) join one line, per port and direction, while each follows the previous one by less
      than 100 µs of guest time. A gap of 100 µs or more starts a new line, and so does a DMA
      transfer in the same direction on the same port. A frame the sender pauses inside for
      100 µs or more is therefore split over two lines.
    - An `rx` frame arrives whole, at one guest time (the model does not pace the receive side
      at the baud rate; `docs/devices/uart.md`), and a `tx` byte is timed at its `THR` write or
      its transfer's start.
  - Order: by `ns`; at equal `ns`, `uart0` before `uart1`, then `tx` before `rx`, then the order
    the lines were started in.
  - It is written at the end of the run; with `--restore` it starts at the snapshot's time. Both
    tiers write the same file (`crates/cli/tests/os_link.rs`). A plain run (no output asked for)
    keeps no capture and writes no file.

With a `[nordic]` behaviour other than `silent` (`docs/board.md` "The Nordic") such a run
also writes what the Nordic peer saw of DFU (a `silent` peer keeps nothing, and the run writes
neither file):

- `nordic.log`: one line per DFU command, DFU request and restart, `<ns> <text>`, in guest-time
  order, each ended by `\n`; `ns` is the guest time the peer received the frame (for `mode`, the
  time the restart ended):
  - `enter, bootloader at <ns>`, `enter refused` (`refuse-dfu`), `enter ignored, in DFU`;
  - `exit, application at <ns>`, `exit ignored, not in DFU`;
  - `mode bootloader`, `mode application`: a restart ended (logged at the peer's next frame
    after it, with the restart's time);
  - `greeting at <ns>`: the greeting after DFU was reported, on the query that reported it,
    with the time it is sent;
  - `transfer <k> <command> <len> total <bytes> reply <status>`: a DFU request; `command`
    `prepare`, `chunk` or `perform`; `len` the payload bytes after the command byte (13 for a
    prepare, 64 for the header chunk); `total` the chunk bytes of transfer `k` so far, this
    request's included; `status` `54`, `46 (request <n>)`, `92, then 54 at <ns>` (`busy`), or
    `none (not in DFU)` / `none (restarting)` when no reply was sent. A transfer starts at each
    prepare (a chunk before any prepare starts one too), numbered from 1;
  - `dfu command <c> ignored`: another command byte.
- `nordic_dfu_<k>.bin`: transfer `k`'s chunk data as received, the chunks' bytes after the
  command byte, concatenated in order (so the 64-byte header chunk first, then the image), one
  file per transfer that had a chunk. The image is guest data (it may be the package's), written
  only into the run's output directory.

With a `[psoc]` behaviour other than `none` (`docs/board.md` "The PSoC's bootloader") such
a run also writes what the PSoC's bootloader saw (each file only when it has something):

- `psoc.log`: one line per bootloader packet received and per mode change, `<ns> <text>`, in
  guest-time order, each ended by `\n`; `ns` is the guest time the packet's last byte arrived
  (for `mode`, the time the restart ended):
  - `0xee, bootloader at <ns>`: the application took `0xEE {}`;
  - `mode bootloader`, `mode application`: a restart ended (logged at the peer's next byte
    after it, with the restart's time), with `, <n> bytes dropped before it` when bytes arrived
    during the restart;
  - `packet <code> [array <aa>] [row <rrrr>] len <n> status <ss>[ <detail>]`: a whole packet;
    `code` the command, `array` for `32`, `39`, `3A`, `row` for `39` and `3A`, `n` the data
    length, `ss` the status replied. Details: ` (row <bytes> bytes)` for a row programmed,
    ` check <cc>` for verify row (` check <cc> (fail-verify <k>, right <cc>)` when
    `fail-verify` changed it), ` valid <vv>` for verify application checksum, and the cause of
    an error (` (check)`, ` (key)`, ` (not entered)`, ` (fail-status)`, ` (last byte not 17)`,
    ` (unknown command)`, ` (row buffer)`);
  - `packet <code> … status none (<why>)`: no reply; `why` is `exit`, `not entered`
    (`before_enter = "none"`) or `enter-late, <k> of <N>`;
  - `packet <code> len <n> status 03 (longer than 512)`: a packet announcing too much data;
  - `<n> bytes before 01 skipped`;
  - `exit, application at <ns>, greeting at <ns>` (or `, no greeting`);
  - `raw exit packet ignored (application)`.
- `psoc_rows.cyacd`: every row programmed since power-on as last programmed, in the `.cyacd`
  text format version 0: a header of 12 hex digits (the `[psoc]` silicon id, big-endian, its
  silicon revision, and the check type, `00` sum or `01` CRC), then one line
  `:AARRRRLLLL<data>CC` per row in (array, row) order (array, row and length big-endian, `CC`
  the two's complement of the line's byte sum), uppercase hex, each line ended by `\n`. The
  rows are guest data (they may be the package's), written only into the run's output
  directory.

With `[usb] host = true` (`docs/devices/usb.md`, "On the OS board") such a run also writes
what the host did (`devices::usb::host::script`):

- `usb.log`: one line per thing that happened on the host side, `<ns> <text>`, in guest-time
  order, each ended by `\n`:
  - each USB script event as the host applied it, in the script's syntax (`<ns> usb msc read
    2048 16 back.bin`; a host path absolute);
  - the host's state: `host: enumerating`, `host: configured, address 1, bound: <bridge>
    [<interfaces>], ...`, `host: detached`, `host: failed: <reason>`;
  - the unit's bring-up: `msc ready: interface <n>, max lun <n>, inquiry <...>; read capacity
    last lba 0x<8 hex>, block length <n> (<blocks> blocks); write protected yes|no` (READ
    CAPACITY(10) as the device answered it, SBC-3 §5.15), then `msc: gone` when it goes;
    the serial port: `cdc open: interfaces <comm>/<data>, control lines 0x3`, `cdc line coding:
    <rate> bit/s, stop bits code <n>, parity code <n>, <n> data bits` (GET_LINE_CODING, PSTN
    1.2 Table 17), `cdc: closed`;
  - each SCSI command: `msc write10|read10 lba <lba> blocks <n>: <outcome>, residue <n>` with
    the outcome `passed, csw status 0`, `failed, csw status 1` (then `, sense key <kk> asc <aa>
    ascq <qq>` from REQUEST SENSE, SPC-4 §4.5.3), `phase error (csw status 2 or a stalled CBW;
    reset recovery done)` or `transport error: <what>` (`detached`: the device went away), and
    `, <n> of <m> bytes` when a read returned fewer bytes than asked;
  - each event's end: `msc write lba <lba> blocks <n> from <file>: done`, `msc read lba <lba>
    blocks <n> to <name>: done`, `msc dump lba 0 blocks <n> to <name>: done`, or `...: failed at
    lba <lba> (<k> of <n> blocks done)`, or `...: failed: <why>` before any command (no READ
    CAPACITY answer, a file that is not whole blocks or too short, a file that cannot be read);
  - the bridges' errors, `msc error: <request>: <answer>` and `cdc error: ...` (a STALLed
    CLEAR_FEATURE, a dropped transfer);
  - at the end, at the run's last guest time, what was left: `...: not done by the end of the
    run (<k> of <n> blocks)`, `...: not run by the end of the run (the unit was not ready)`,
    `cdc send <n> bytes: not sent by the end of the run (the port was not open)`, `<event>: not
    applied (due at <ns>)`.
- `cdc.log`: the CDC ACM data interface's bulk transfers, in `link.log`'s line format with the
  port `cdc`: `<ns> <dir> cdc <hex>`, `tx` from the host (each `usb cdc send` is one transfer,
  or several of at most 4096 bytes), `rx` from the device. One line per bulk transfer: on the IN
  side a transfer ends with a packet shorter than the endpoint's `wMaxPacketSize` (a
  zero-length one included) or at 4096 bytes (USB 2.0 §5.8.3). `ns` is the guest time of the
  transfer's first packet. By `ns`, at equal `ns` `tx` first; transfers without data are left
  out.
- `<name>` for each `usb msc read` and `usb msc dump`: the blocks as read, back to back
  (`blocks × block length` bytes when the event is done; fewer when it failed or the run ended
  first, see `usb.log`).
- In `os_report.txt`, after the host's descriptors: `msc: interface <n>, max lun <n>, ready
  <bool>, write protected <yes|no>, inquiry ...`, `msc read capacity: last lba 0x<8 hex>, block
  length <n> (<blocks> blocks, <bytes> bytes)` (the last answer, also after the device went
  away), `cdc: interfaces <c>/<d>, control lines 0x<n>, line coding <rate> <bits><parity><stop>`,
  and `script: <n> events applied, <n> pending; msc: <n> commands passed, <n> failed, read
  capacity ...; cdc: tx <n> bytes in <n> transfers, rx <n> bytes in <n> transfers`.

All of it is kept in the board's snapshot, so a run restored from a snapshot of an earlier run
writes the files that run would have. A plain run writes none of them (the events still run).

At the end of such a run it also writes the images as the run left them, so that a following
run can start from them (after an update, for example; `board::os_images`):

- `flash.bin`: the SPI flash, 1 MiB, the `[images] flash` file's layout (also when the board
  built the flash around a bootloader, "Boot source" in [board.md](board.md)): the input image with
  every page program (`02`) and 4 KiB sector erase (`20`) the run made applied, byte for byte
  what a READ (`03`) returns at the end of the run (`devices::flash`). A run that programs
  nothing writes a file identical to its input. Give it back as `[images] flash`; the board
  checks it as it checks any flash image (`images::flash::FlashImage::parse`: size, the
  first stage, the selected slot), so a run that left the selected slot unusable writes a file
  the next run refuses, with the reason.
- `card.emmc`, only with `[os] emmc`: the eMMC card in the container format the board reads
  (`docs/images.md` "The container file"), the input card with every sector the RSI wrote or
  erased applied, in all three partitions (user, boot1, boot2; erased sectors read as zero and
  are not stored). Give it back as `[os] emmc`. A container `opxy-mkemmc` wrote comes back
  byte-identical when the run wrote no sector. A card built from `[os] os` is not written:
  to keep a built card's writes, build it with `opxy-mkemmc` first and name it in `[os] emmc`.
  With `[os] emmc_cache`, writes still in the card's volatile cache at the end are not in it:
  it is what a power-off then would leave (after a `power cycle`, what survived it).

Both are images of guest state, not traces: a run that starts from them is a new run (the
snapshot header's image hash changes, so a snapshot of the earlier run does not restore onto
them). Both are derived from your images: keep them outside the repository, like the code
cache.

## Memory report

`emu-xy memory-report` tells a firmware's developer which functions and variables lose the most time
waiting for memory, and what to move between L1, L2 and DDR2 to win it back. It takes an `[os]`
board and the firmware's ELF file (`--elf`, or the last file of `[names] elf`), runs a short window
of a real run on the timing model with its caches ([timing_model.md](timing_model.md), "Who waits
for which memory") and prints a report.

It needs a build that models the caches; the released programs do not (they keep the default
features), and say so instead of printing numbers:

```
cargo build --release -p cli --features timing-fetch,timing-data,timing-dma
```

**Choosing the window.** The timing model is slow (a window takes about seventy times its guest time),
so the way there runs on the translator, whatever `[cpu] tier` says: from reset, or from a board
snapshot of any tier (`--restore`). The last `--warm-up-ms` before the window (default 10) already
run on the model, to fill the caches, and are not counted. `--from-ms` is the guest time the window
starts at (default: right after the warm-up), `--ms` its length (default 100). `--scenario` is an
input script; events a restored snapshot already had are skipped, as in `run`. For example, from a
snapshot of a build made while it played:

```
emu-xy run board.toml --scenario play.txt --snapshot-at 20000 --snapshot-out play.bin
emu-xy memory-report board.toml --restore play.bin --scenario play.txt
```

A snapshot holds the program it was taken with: take a new one for every build. An ELF file of another
build is noticed (its code is compared with the guest's memory) and refused.

**What is counted.** The cycles a core stood still for memory, charged to the function that waited
and to the function or variable whose bytes it waited for. A cache miss does not stop a core here:
it goes on until it needs the value, so a miss nobody waited for costs nothing, however long it
took. The charges add up to the timing model's own total for the window; the command refuses to
report when they do not. Heap, stack and everything else without a name have lines of their own.

The report has, per core, how busy it was, its waits by reason, what was waited for and who waited;
then what L1 and L2 hold and what is free; then numbered suggestions:

```
Moves that fit in what is free, most cycles per byte first:
   1. _mix_table to L1 data (from DDR2, 512 B): saves about master 81 200 (0.31 %)
      162 400 cycles per KB; it starts as zeros: check that its new section is cleared. Try: --assume _mix_table=l1

Swaps: something hardly used in this window must leave first. ...
   2. _render_block to L1 code (from DDR2, 2048 B): saves about slave 402 118 (1.29 %)
      in the place of _self_test (2100 B), not used in this window
```

- **Moves** that fit in what is free, and **swaps** that need something hardly used to leave first
  (it is used less than once per word in the window, and would cost less than half of what the move
  saves from DDR2). A suggestion must win a thousandth of a core's busy time.
- **Things that push each other out of the cache** although it has room for both.
- **Data read in wide steps**, of whose cache lines most bytes are never used.
- What **would pay but is held back**, and why: a DMA moved data in it during the run (L1 may be out
  of that DMA's reach, and the scratch memory always is), a function whose own bytes are read as data
  (constants among its code, which a load cannot reach in L1 code memory), too little is left
  once its calls are longer, or it is too large.

A call to a fixed address reaches 16 MB, so not from L1 to DDR2 or back. The calls and jumps counted
between moved code and code elsewhere are priced as calls through a register whose address is loaded
first, and taken off the code's estimate. Code built with long calls already has none to lose.

What is **free** comes from the run and the ELF file: outside the part set up as cache (each core's
cache control registers), in no section, and not touched by a core or a DMA since the warm-up began.
The report cannot see a reservation that only the linker script, a bootloader or another workload
knows. Where both cores ran the program, a byte counts as free only when it is free on both.

**What an estimate means.** The saving of a move is what that thing's own waits would have been
shorter by, each one computed again as it happened with only its own accesses priced elsewhere.
Moves interact, so estimates do not add up: a wait taken away can uncover the next, and what leaves
the cache leaves room for others, which often makes the real saving larger than the estimate.
`--assume WHAT=l1`, `=l2` or `=ddr` (any number of them; `WHAT` is a name from the report or
`0xSTART-0xEND`) runs the window a second time with that thing priced as if it were there, and puts
both runs side by side first:

```
  core        busy before     busy after          saved   of busy       estimate     instructions
  master       25 100 000     24 990 000        110 000    0.44 %         98 000              -20
```

Nothing is moved and no call is made longer (the comparison says what that would add), so the
program's other addresses stay as they are. In a real build they do not: everything behind the moved
thing shifts, and with it which lines share a cache set. That alone can change a core's load by more
than a small suggestion wins, in either direction. Judge a build over several moves together, and
against a build that differs only in its layout. A hot loop that a new layout broke shows up in that
build's own report, as things that push each other out of the instruction cache.

Without an ELF file (`[names] functions` or nothing), sizes and sections are unknown: the report is
the ranking alone. `--top` is the number of lines per list (default 15). `--tsv FILE` also writes
everything counted, tab-separated, one record per line named by its first field, with the fields
listed at the top of the file. The same command prints the same report every time. Boards with
`[report] only` are refused.

The report's last part lists the costs that applied and that nobody has measured on a unit. Not
covered: DMA into L1 holding up a core, allocations by who made them (the heap is one line), and
programs that wait in a loop rather than with IDLE, which are always busy.

## Limiting the report

`[report] only` limits what an `[os]` run's report shows to guest addresses in the given ranges, and
`[report] entry` holds it all back until a core has arrived at the image, for a run where another
image's addresses, names and memory must not reach the reader. Without the keys the report is byte for
byte what it was.

```toml
[report]
only = "0x10000000-0x10001000 0x20000000-0x20002000"   # made-up values
entry = "0x10000000:0123456789abcdef0123456789abcdef"  # made up
```

`only` is one string of space-separated ranges, `0xSTART-0xEND`, `END` exclusive; ranges may touch,
overlap or come in any order. (The board parser has no lists.)

`entry` is `0xADDR:HEXBYTES`, the image's entry address, inside `only`, and its first bytes there,
from the requester's own image: 16 to 4096 bytes. **Name as many as it takes to tell the image from
anything else at that address.** Images built with the same start-up code can agree for a long way,
and the gate opens on the first one that matches; a run shows it as `entry reached at` too early.

Each key needs the other. Refused when the board file loads: an empty value, a value of another type,
a range or an entry that does not parse, a bound without `0x`, `START >= END`, a bound past 32 bits,
an entry outside the ranges, too few or too many bytes, the keys on a board without `[os]`, and
`[os] log_from_ms` beside them. Refused on the command line: `--snapshot-at` and `--record`. An empty
`[report]` table is no filter.

The filter covers `os_report.txt`, stdout (`emu-xy run` prints the report and its own `end:` line),
and errors. It changes nothing in the run: the keys are not in the config hash, the machine state is
equal with and without them, and a snapshot taken without them restores with them (`--restore`). A
core restored past its entry has no arrival to see, so its gate stays shut.

### The gate

Each core has its own gate. Until that core arrives, everything below marked "the gate" is withheld
for it and counted, even at addresses inside the ranges. After that the same rules apply, and only to
what happened from the arrival on: entries, steps, labels and most model lines recorded before it stay
withheld. A board or system reset, or a restore, shuts the gate again.

**Arrival** is a trap on the core's next PC at the entry address (`Cpu::set_traps`), so a jump, a call,
a return, a vector and falling through all reach it; the turn is suspended and resumed without changing
the schedule. It counts only if guest memory at the address holds the key's bytes at that moment.
**It fails closed:** code at the address with other bytes leaves the gate shut, the trap is lifted for
the rest of that quantum, and an arrival in that remainder is missed for good. A core without traps never
opens.

A register value still unchanged since the arrival is the previous image's, whatever it looks like:
it is masked even inside the ranges, unless plainly no memory address. That covers `sp` until the
image's own stack set-up changes it. The frame chain stops at the frame pointer the core arrived
with, and a string needs a register changed since the arrival.

### Line by line

Default deny (`crates/board/src/os_only.rs`):

| Line | Under the keys |
| --- | --- |
| `end`, `end:` | a halt reason keeps its words; every address in it, hex or decimal, is masked, inside the ranges too while that core's gate is shut |
| `time`, `<core>:` | the time and counts stay. `entry reached at <ns>` (the quantum's start) once the gate is open; `pc` with `in name+off` when open and inside the ranges, else `pc xxxxxxxx (entry not reached)` or `pc xxxxxxxx (outside the ranges)`. `name+off` needs the named function inside the same range, else the bare address. The count of boot-step calls is left out, for the function name in its label |
| `steps`, `labels` | the gate; those whose address, and a label's whole text, are inside |
| `dmaN done` | withheld: it sums the whole run over every image |
| `nested ivgN` | withheld: it counts the whole run over every image |
| `polled` | the gate; the PC and a new function entry since the arrival both inside; the address and the last value masked individually |
| `new`, `tail` | the gate; those whose address is inside. An entry's label comes only from there |
| `regs` | the gate; the PC inside; each value masked individually (below) |
| `frames` | the gate; the frames inside; the line is left out with none |
| `str` | the gate; a register inside the ranges; the text is cut at the range's end |
| `line bootkernel` | the boot stream last started, kept apart from the ring so that its turnover loses nothing, prints when it names the entry address and memory there holds the key's bytes, addresses masked, a block outside the ranges with no field. Any other stream's lines are withheld |
| `line rsi` | by the ranges alone, the gate or not: masked addresses, kept |
| `line`, the rest | an allowlist of the model-line formats, each read. They print only when nothing in them needed masking, and from before the arrival an address inside the ranges needs masking too. Anything not on the list (`interrupt`, `flash`, `usb`, anything new) is withheld |
| `usb host:` and below | withheld: they quote descriptor bytes the guest sent |
| `reset`, `otp:`, `nordic:`, `psoc:`, the panel's `display:` lines | unchanged: times, counts, a cause, the board file's own values |
| `io:`, `display:`, the end digest | unchanged but for the digest's `pc` line, one value per core: the gate, then the ranges. The 64-bit hashes stay |

A **register value** prints when it is inside the ranges, a plain small number below guest memory
(below `0x04000000`, the boot ROM: HRM Table 11-1), or in the core or system MMRs
(`0x1fc00000..0x30000000`). Everything else is masked, memory or a reserved gap alike. A data
register that merely looks like an address cannot be told from one and is masked too, so an ordinary
large data value, or -1, reads `xxxxxxxx`.

Each core ends with its counts:

```text
  withheld: new 12, tail 48, frames 3, str 0, steps 0, labels 0, polled 4, regs 1, dma 6, lines 23
```

Times in the filtered report's own lines are grouped, `88_000_000`, so no time reads as a hex address.
A last pass over the finished text masks any `0x` number or 8-digit hex run that reads as an address
outside the ranges, so a number in `io:` or the digest's `cycles` and `insns` can also come out masked,
whatever it was.

**What still shows past an open gate:** the filter goes by address, so memory an earlier image left
inside the ranges can come through `str`, and a register the image has changed holds the image's own
value. Choose ranges that hold the image and nothing else you can avoid.

A limited run also refuses `EMU_XY_STATS`, `EMU_XY_TOP`, `EMU_XY_DUMP`, `EMU_XY_RUNPROF`,
`EMU_XY_SCHEDPROF` and `EMU_XY_IRSTATS` (their stderr can print guest addresses), and `emu-xy` then
prints a panic's location without its message.

**Not covered**, unchanged: every other file in the output directory ("Outputs" above), which can
reflect any image that ran. `master.log`/`slave.log` and snapshots are refused beside the keys, and so is
`--record` with its `end.txt`, for what they hold. `--replay` still reads a recording made without them.

## Tests

- `crates/cli/tests/run.rs` covers program boards end to end:
  - a golden `mmr.log` and `trace.log` of our own program, identical on both tiers and across
    runs;
  - script injection and the `events.log` round trip;
  - the limit;
  - the board-file checks;
  - reference scenarios accepted on both tiers;
  - the binary.
- `crates/cli/tests/os_images.rs` covers an `[os]` run's `flash.bin` and `card.emmc`: a run
  that changes nothing writes its inputs back byte for byte and a run from those files ends the
  same; programs and an erase sent through SPI2's registers and card-store writes and erases
  appear in the files, and a board built from them reads them back. It needs `$OPXY_IMAGES`.
- `crates/cli/tests/boot_source.rs` covers the three boot sources (`docs/board.md`, "Boot
  source"): a board with no flash refuses to build until waffle-boot is downloaded, then boots
  it and both OSes to `init_db` / `init_amp_start` (the download from a fake release on
  127.0.0.1 serving `$WAFFLE_BOOT_LDR`, a local waffle-boot image; no network); a bootloader file
  and a flash image each land in the flash and the master's ROM boots a slot from it. It needs
  `$OPXY_IMAGES` (the flash case also `opxy_flash.bin`) and `$WAFFLE_BOOT_LDR`.
- `crates/cli/tests/fetch.rs` covers `fetch-waffle-boot`'s download against fake releases on
  127.0.0.1 (no network).
- `crates/cli/tests/golden.rs` covers two reference scenarios (`hold_ui3/orig` and
  `boot_real5/spliced`), compared with the reference's runs by the maintainers' trace comparison
  script.
  - It needs the maintainers' reference runs and tools (`OPXY_REF_DIR`, `M1_HOLD_REF`,
    `M1_BOOT_REF`), which are not public; without them it reports itself skipped.
  - It runs on every tier that has the step controller, today both `cpu-bf` tiers; a tier
    without one prints `SKIPPED: ... core lacks step controller`. A skip is not a pass.
  - Golden files derived from TE's images are never committed.
- `crates/cli/tests/os_usb_script.rs` covers the `usb` events on a test-bootloader bench
  (`WB_USB_BENCH`, a board file that runs a USB-capable test bootloader with `[usb] host =
  true`): a file's blocks written
  at an LBA read back identically, a CDC frame draws an answer, an unplug and re-plug
  re-enumerates and the blocks read back again, and `usb.log`, `cdc.log`, `inputs.txt`, the read
  files and the report's end digest are equal on both tiers. `#[ignore]`, release, `--ignored`;
  SKIPPED without the bench. The host side's rules are `devices::usb::host::tests`' `script_*`
  tests (a scripted device: the write/read round trip, the dump, waiting for the unit, the CDC
  send and capture, unplug and re-plug, a snapshot mid-dump).
- `crates/cli/tests/os_link.rs` covers `link.log` on `[os]` boards: from reset on the
  content-less board, and from a snapshot of the booted board (`OS_OBS_SNAP`) with a song-playing
  input script,
  the file is the same on both tiers and well formed, and a plain board keeps no capture. Needs
  `$OPXY_IMAGES`; `#[ignore]`, run in release with `--ignored`. The burst rules themselves are
  `devices::link`'s unit tests (a scripted peer on both paths in both directions).
