# The boot ROM (`crates/rom`)

> **The functional model is not ADI's ROM, and it is not bit-identical to ADI's libm.** The
> boot ROM's routines are modelled from their C/IEEE semantics and from what a unit's ROM returned
> when it was asked ("Measured on a unit" below), not from ADI's code, which has not been dumped.
> The integer and 64-bit routines, the float arithmetic, compares and conversions, `floorf`,
> `frexpf` and `modff` give the unit's bits in every measured call. `sinf`, `cosf`, `tanf`,
> `asinf`, `atanf`, `atan2f`, `expf`, `logf`, `log10f`, `sqrtf` and `fmodf` differ from it by 1 to
> 3 units in the last place in 5 to 52 % of the calls. The OS computes its filter coefficients,
> envelopes and pitch tables through these routines. **Audio and every other float-dependent
> behaviour will differ in low bits from a real unit until a real ROM image is used.** A ROM dump
> replaces the model wholesale (below).

Two back ends behind one `rom::Rom`:

| Back end | What | When |
| --- | --- | --- |
| `Rom::Image(RomImage)` | A dump of the BF703 boot ROM, loaded into the ROM region at `0x04000000` (512 KB window) and executed by the core like any other code | Preferred. Used whenever `$OPXY_IMAGES/rom/bf70x_rom.bin` exists (`Rom::select`). Obtaining a dump needs hardware access and is the user's job, as with any emulator's BIOS file. Nothing of the ROM is in this repository |
| `Rom::Model(RomModel)` | The functional model: the boot ROM's behaviour as the firmware uses it | The fallback. Covers only what spiboot, the bootloader and the OS use |

`Rom::attach(cpu, &mut bus)` loads the image into the bus and returns the core unchanged, or
wraps the core in a `RomCore` for the model.

Sources. The HRM's boot chapter (chapter 36) for the reset path, the boot kernel and the ROM
API, where it says enough. Where it does not, the behaviour is marked **HRM unverified** here
and in the code, with the observation it rests on instead: what the firmware's own boot code
(spiboot, the bootloader, the OS) does at its call sites, and the maintainers' reference
material, which is not public:
- the ROM table (`bf70x_rom.tsv`): the ROM's entry points with names and register signatures,
  read off the firmware's call sites. Its line numbers are the `tsv line` column below and
  `tsv_line` in `rom::routines`;
- the reference boot emulator, a whole-image reference emulator; its boot-kernel step is
  `bkStep`;
- the function oracle, a per-function comparison harness; its model of the ROM routines is
  `romCall`;
- `ldr_unpack.py`, an LDR stream unpacker.

The tests that need them report themselves skipped without them. Nothing from TE's images is in
the crate.

## How the board runs the model

The model runs when a core's PC enters the ROM window and no image is loaded.

**Why not a hook.** The obvious design is a `Hooks::insn` or `Hooks::block` hook that spots ROM
entry addresses. It does not work here:
- hooks observe and may not change core or bus state (`docs/interfaces.md`, determinism rule 3);
- a hook gets neither the register file nor the bus mutably;
- without an image, the ROM region reads as zeros (except the `rom::data` tables), so the core would go on executing them.

**The mechanism: an execution trap and a `Cpu` adaptor.**
1. `RomCore::new(inner, model)` arms the inner core's execution trap over the ROM window,
   `inner.set_traps(TrapSlot::Rom, Traps::range(0x04000000, 0x04080000))`.
2. Before executing any instruction in that range, the inner core stops with
   `Exit::Breakpoint(pc)`. The instruction is not executed and no state changes.
3. `RomCore::run` calls `RomModel::service(&mut *inner, bus)`. The model reads and writes the
   core's registers through `regs_mut()`, and memory and MMRs through the same `&mut dyn Bus`
   the core was running on. It then sets the PC:
   - RETS for a routine (the ROM ABI returns through RETS);
   - the case target for `rom_sparse_switch`, which is reached by `JUMP.A`;
   - a guest function for the boot kernel's calls into guest code;
   - the application's start after a FINAL block.
4. `RomCore::run` runs the inner core on from there, inside the same `run` call. The machine's
   quanta, the event order and the core's view of time are untouched. `Machine` needs no
   change, and the model works under any core that implements the trap.

Fallback: a core without trap support (the default `set_traps` returns `false`) is
single-stepped, `Budget { instructions: 1 }`, with the PC checked between instructions. That
is correct for any core that honours writes to `regs_mut().pc`, just slower. `NullCpu`
falls in this group. Its PC is script-driven, so it can be used with `RomModel::service`
directly (set the registers, call, check them), and wrapped in a `RomCore` it is transparent
as long as it never enters the ROM. Both cases are tested.

**The kernel calls guest code.** INIT blocks and `adi_rom_BootKernel`'s load hook are code on
the emulated core. The kernel is therefore a resumable state machine (`rom::kernel::Kernel`).
When it needs guest code it sets `R0` and `RETS = rom::RESUME` (`0x0407fff0`, an address in the
ROM window that is no known entry point) and points the PC at the target. When the guest
function returns, the core traps at `RESUME` and the model resumes. The suspended kernel is
part of `RomModel::snapshot`, so a snapshot taken mid-INIT restores into a fresh model and
finishes identically (tested).

**Costs.**
- A model call takes the cycles the inner core's timing model gives its routine
  (`Cpu::service_cycles`, asked before the call while the registers hold its arguments; none
  without a timing model or in a build without `timing-data`). The model prices the integer
  and 64-bit divides and the single-precision multiply, add, divide, compare and conversions by
  their measured cost (`B-ROM-DIV`, `B-ROM-DIV64`, `B-ROM-F32-*`, `B-ROM-TO-F32`,
  `B-ROM-FROM-F32`), and memcpy, memmove and memset by a call's cost plus their words or bytes
  run through the data side, the cache tags, line fills and the Read/Write buffer
  (`B-ROM-MEM-*`; [timing_model.md](timing_model.md)); every other routine takes none.
- A model call counts as one instruction against an instruction budget.
- While the slave's kernel waits for the master's bytes, the core spins: the rest of the cycle
  budget passes as idle time (`advance_idle`), much as the real ROM polls. The board feeds the
  link between quanta.
  With nothing on the link the core says it is parked (`Cpu::parked`), and the machine may pass
  many such turns at once ([interfaces.md](interfaces.md), "Turns run together").

**Stops.** A model stop has three causes: an unmodelled routine, a bad block header, or an
unsupported boot mode or command. It is reported as `Exit::Breakpoint(pc)` at the ROM
address, with the reason in `RomCore::stop()`. No new exit or halt kind was added to `cpu-api`.
Running again repeats the stop.

**The trace.** The model's own register effects (SPI2 configuration, `RCU0_SVECT0`, reading
`RCU0_STAT`) use `Bus::read_untraced` and `Bus::write_untraced`. They reach the devices and the
backing store but produce no `r`/`w` line. The trace shows what the model did through model
lines (`Bus::model_line`) in the reference's words instead. The real ROM's instruction-level register
sequence is the HRM's and unverified, so the trace does not pretend to show it. From `_start`
on, the region a whole-image trace comparison covers, this is also exactly the reference's behaviour:
- `bkStep` writes `RCU0_SVECT0` straight to memory and logs `bootkernel ...` lines;
- routine calls log nothing.

The `bootkernel` lines of a BootKernel run over the real `os.ldr` are identical to the reference's
(1,001 lines, tested).

### What the cores must provide

1. **`Cpu::set_traps(TrapSlot::Rom, Traps::range(start, end))`**: stop with `Exit::Breakpoint(pc)` before
   executing any instruction whose address is in `[start, end)`, and return `true`.
   - Interpreter: a range check on the next PC.
   - Translator: the check can be made at block entry. The ROM range is entered only by a
     branch, call, return or vector, and no translated block may extend into it.
2. **Writes through `regs_mut()` take effect before the next instruction**, including the PC
   (the `Cpu` contract already says so).
3. **CEC state in `Regs`**: the model writes `IPEND`, `ILAT` and `IMASK` when it hands over to a
   freshly booted application (below).
4. **`func_entry`**: the model's synthesized calls (an INIT block, the load hook) are not `CALL`
   instructions. A trace that should list them registers their addresses as entries.
5. **Invalidation**: the kernel writes code into L1 instruction SRAM and DDR. It reports every
   range it wrote itself through `RomModel::take_written()`, and `RomCore` hands them to the
   inner core as `Cpu::invalidate` after each `service` (the translator drops the
   translations they overlap, the interpreter ignores the call). Writes by guest hooks are
   ordinary stores.
6. **The ROM's data accesses**: the model maps the C library's character tables, `_Ctype`,
   `_Tolower` and `_Toupper`, and its float constants `_FInf` and `_FNan`, the only ROM data
   the OS is seen to read (`rom::data`; the OS's `_xHH_` SVG id decoder asserted on
   the zero table, jsoncpp's `Value(double)` on the zero infinity). The rest of the window
   reads as zeros. With an image, the core fetches from and loads the ROM region like any
   memory.

### Services without an exit

The OS calls the ROM's routines (the 64-bit shifts and divisions, `memcpy`, the float helpers)
about 7.7 (master) and 3.2 (slave) times per 1000 instructions while playing a song. Ending the
inner core's run at each call, returning through `RomCore::run`'s loop and starting a new run
would cost a run's start and end per call, so `RomCore` also gives the inner core a `cpu_api::TrapService`
(`Cpu::set_trap_service`, a provided method; the default ignores it) that serves those routines
exactly as `RomModel::service` does (`dispatch`'s routine arm: the routine, the pc at RETS or the
switch's target, the model's service count), with `RomCore`'s call observer and diagnostics
around it. The model's kernel entries (reset, `adi_rom_Boot`, `adi_rom_BootKernel`, `RESUME`),
the OTP calls and the unmodelled routines are not served there: the service declines them
before touching anything and the loop serves them as before.

The translator calls the service at a breakpoint only the `Rom` slot holds, from its dispatcher
(`Translator::serve_trap`), only where nothing of a fresh run's start would differ: an unlimited
instruction budget (this loop counts a service as an instruction), some of the soft budget left
(this loop ends a used-up turn before the service), no `mem` hook (its per-run map flush), no
wait-loop witness in progress, the `Debug` and `Step` slots not holding the pc, not in a run ahead
(a service may reach anything). It reports the run's progress first, as the run's end would, and
after the service does what this loop and the next run's start would: a requested yield ends the
run at the budget; a pc in the ROM again goes back to this loop (which serves it before any
event); otherwise the irq poll of a run's start, no MMR access seen, the last instruction not a
stop point, the wait-loop fast-forward's "first dispatch" moved to here, and in a run of several
turns the look at `Bus::turns_over` before pinned code begins another one.

With the timed translator the same holds: its clock is the sum of the cycles before the run and the
run's own, a sixteenth of a cycle left over goes from run to run, and the default build's services
cost nothing. In the builds with exact prices (`timing-data`, `timing-fetch`) this loop serves them
all: it prices them (`Cpu::service_cycles`).

Most calls are of routines that only compute: R0 to R3 from R0 to R3 (the float sums and
conversions, the divisions, the 64-bit shifts and the product). `RomCore` gives the inner core these
as plain functions too (`Cpu::set_pure_services`, `routines::pure_table`; the same code as the
service's), and pinned code calls them itself where it might have run the service, then goes on at
the next block over a link, as after any call ([translator.md](translator.md), "ROM services in the
run"). Such a routine reaches no device, so the interrupt lines, a yield and the turns are as they
were at the core's last access, which looked at them. The core counts the calls
(`Cpu::take_pure_calls`). There are none with a call observer or the per-routine diagnostics, which
would not see them.

A routine's stop (a bus fault) is reported by this loop as its own. The counts the service made
are added to the model's and to `Cpu::instructions` before `RomCore::run` returns.
`EMU_XY_ROM_INLINE=off` leaves every service to the loop (comparisons). The two paths give the
same run: `cli/tests/os_snap.rs` compares the translator, which uses the service, with the
interpreter, which has none; `cpu-bf/tests/rom_in_run_random.rs` compares the core with the service
and without over random programs and runs, timed and not, on both tiers, and
`cpu-bf/tests/run_ahead.rs` does so for two cores with turns run together and ahead.

### Bulk memory

`memcpy`, `memmove` and `memset`, the boot kernel's FILL blocks and the payloads it writes move
their bytes in one step where the bus allows it: `Bus::read_plain_run` and
`Bus::write_plain_run` (`docs/interfaces.md`) answer `true` only where the bytes are all the
accesses would have done, plain RAM (and ROM, for reads) inside one region, and the bus keeps the
record of RAM written behind the core's back that the byte or word writes would have left. Any
other range (an MMR, a window, a bus with a data cache in front, `cpu_api::CachedBus`, whose
default answers `false`) takes the loops of single accesses as before. The OS's own `memcpy` and
`memset` calls were a twelfth of a cold boot's host time that way.

### Loop registers at the hand-over (observed)

The model clears `LC0` and `LC1` whenever it hands control to guest code (an INIT block, the
load hook, the FINAL start). The real kernel runs hardware loops of its own, which complete and
leave the counters at zero before it calls guest code; the model runs none, so it would otherwise
hand over whatever the previous program left. A boot test found the case that matters:
spiboot leaves `LC1` from an `lsetup lc1 = 0xffffffff` loop it exits early, with `LB1` at an
address where the bootloader's INIT block (loaded over spiboot) has a `CALL`, and the stale loop
bottom captured every return (PRM p. 8-128). A ROM dump settles whether hardware clears or
preserves `LT`/`LB` as well; until then only the counters are touched.

### What the model uses of `cpu-api` and `bus`

All are provided methods with defaults, so a core or bus that does not need them compiles
without them:
- `cpu_api::Cpu::set_traps(&mut self, TrapSlot, Traps) -> bool`, default `false` (with
  `traps` and `instructions`; the GDB stub shares the trap slots, [gdb.md](gdb.md)).
- `cpu_api::Cpu::set_pure_services(&mut self, Vec<(u32, PureService)>)` and
  `take_pure_calls(&mut self) -> u64`, by default nothing and 0
- `cpu_api::Cpu::set_trap_service(&mut self, Option<TrapService>) -> bool`, default `false`
  (`TrapService` and `ServiceOutcome` in `cpu_api::trap`). `ServiceOutcome::Took(cycles)` is a
  service that takes time: the core counts the cycles as its own. The model here has none.
- `cpu_api::Bus::read_untraced` and `write_untraced`, defaulting to the traced access, and
  `model_line(&str)`, defaulting to a no-op. `bus::SystemBus` implements all three: MMR
  dispatch without the hook call, and the line through the hook.

## The functional model

### Entry points

| Address | What | Source |
| --- | --- | --- |
| `0x04000000` | Reset vector: the reset path | HRM unverified; the reference's ROM window |
| `0x04000008` | `adi_rom_BootKernel(cfg)` | ROM table line 76; the bootloader's calls |
| `0x0400000c` | `adi_rom_Boot(addr, flags, blocks, hook, command)` | not a table row. Observed: spiboot's `P2 = 0x0400000c; CALL (P2)` at `11a01066`–`11a01072`; ADI's `_adi_rom_Boot` stub calls it |
| `0x04000048`, `0x0400004c`, `0x04000054` | The OTP API | ROM table lines 77–79 |
| the other table rows | The routines (below) | ROM table |
| `0x0407fff0` | `RESUME`, the return address of the model's guest calls | model-only |

Any other ROM address stops the run (`UnknownEntry`).

### The reset path

1. The ROM's stack: `SP = 0x11b01ff0`. Observed: the reference boot runs give SP this value at
   the INIT call and at `_start`.
2. The boot mode, `RCU0_STAT` (`0x20000004`) bits 11:8 (HRM Table 35-16, `BMODE`, read
   only: "the input on the boot mode pins"), read untraced, logged `rom reset bmode N`.
   Observed: the bootloader's INIT stage tests `& 0xf00` against `0x100` (SPI master) and
   `0x300` (UART).
   - **1, SPI master boot** (the BFM):
     - SPI2 is put in memory-mapped read mode (below) and logged
       `rom spi2 memory-mapped ctl … mmrdh …`;
     - the kernel runs over the flash window at `0x40000000` from offset 0, which holds
       spiboot;
     - after FINAL the core continues at the start address.
   - **2, SPI slave boot** (the BFS): the kernel runs over the slave link (below). HRM
     Table 36-21 ("Booting Modes"): `SYS_BMODE[1:0]` 00 no boot, 01 SPI master boot ("from
     integrated Flash memory through the SPI2 peripheral configured for memory mapped mode"),
     10 SPI slave boot ("through the SPI2 peripheral configured as a slave"), 11 UART boot
     (UART0 as a slave receiver); `RCU_STAT.BMODE` is bits 11:8 (Table 35-16).
   - **3, UART boot; 0, no boot; anything else**: stop (`BootMode`). Not used by the OP-XY.
3. The board presets `RCU0_STAT` per core (`mmr_init`), as the reference boot runs do with `0x100`.

### Memory initialisation (`rom::preboot`)

HRM chapter 36: after a power-on, hardware or system reset the ROM initialises L2 through
`L2CTL_INIT` (p. 36-5; `L2CTL_INIT` fills every bank with zeros, p. 11-34) and zero-fills L1
(Table 36-11, p. 36-11: data bank A `0x11800000` and B `0x11900000`, `0x8000` bytes each; the
instruction SRAM `0x11a00000`, `0x10000`; data bank C, the scratchpad, `0x11b00000`, `0x2000`),
both skipped when `RCU_BCODE.NOMEMINIT` (bit 4, Table 35-6) is set. `rom::preboot::memory_init`
gives the ranges for a `BCODE`. The model does not run the step itself: the emulator's memory is
zero at the first power-on, so it would change nothing there. The OS board applies it when it
performs a reset ([board.md](board.md), "Resets"), with the master's kept `BCODE` after a system
reset and 0 otherwise. The flag of Table 36-11 is not set (its column names `C1L1INIT`, a core
the BF70x does not have), and `C0L1INIT` (bit 16) is the flag the firmware sets itself.

### Preboot's registers (`rom::preboot::registers`, `msg_set`)

What the preboot leaves in the registers, for an open device (no lock in OTP), which a unit's
read pass shows on both chips at the test OS's monitor (`tools/hw-sweep`,
[devices/measured.md](devices/measured.md)). The OS board writes them on each chip at power-on,
after its presets, and after each reset with that chip's `BCODE` ([board.md](board.md),
"Resets"):

| Registers | Value | HRM |
| --- | --- | --- |
| `SPU0_SECUREP0` to `SECUREP77` | 2: `SSECCLR` clears every `SSEC`, then `MSEC` is set in each | p. 36-7, "SPU Configuration"; Table 4-8 (reset value 1) |
| `SMPU0_SECURECTL`, `SMPU1_SECURECTL` | `0x500`, `WNSEN` \| `RNSEN` (and the seven words after each, which the unit reads as aliases of it) | Table 36-7; Table 5-17 |
| `L2CTL0_STAT`, `L2CTL0_ISTAT` | `INITDN` (`0x20`) and every bank done (`0xff`); 0 with `NOMEMINIT` | p. 36-6; Tables 11-34, 11-27 |
| `RCU0_MSG` | `L2INIT` (bit 22) set; untouched with `NOMEMINIT` | p. 36-6; Table 35-10 |

Not modelled: the fault configuration (Tables 36-5 and 36-12: the fault sources' `SCTL.FEN`,
`FDLY` and `FSRDLY` `0x100`, `FCTL.FIEN` and `FOEN`; the firmware's SEC start-up resets them,
[devices/sec.md](devices/sec.md), and with them armed a bus error before it would reset the
system), `SMPU_CTL.RSDIS` (p. 36-8: the unit reads `SMPU0_CTL` and `SMPU1_CTL` as 0 at the
monitor), the caches, the secure debug key and the CGU from OTP. The reference boot emulator's
runs read `RCU_MSG` as 0 after power-on; neither its comparison boards nor the replay use the OS
board, so they are unchanged. On a reset the model also resets the slave link's memory of the ready pin it drove
(`SlaveLink::reset`): the GPIO is back at its power-on state, so the next boot drives it again.

### SPI2 memory-mapped mode (HRM verified)

Before reading the window, the reset path and `adi_rom_Boot` write:
- `SPI2_MMRDH` (`0x20057060`, HRM Table A-57) = `0x303`: `OPCODE` bits 7:0 = `0x03` (READ,
  which the flash model serves) and `ADRSIZE` bits 10:8 = 3, three address bytes (HRM Table
  29-24; the field's codes are 0 or 1 = one byte, 2..7 = that many bytes). `DMYSIZE`
  (14:12), `MODE` (23:16), `TRIDMY` (25:24), `ADRPINS` (11), `CMDSKIP` (28) and `CMDPINS`
  (29) stay 0: no dummy bytes, command and address on MOSI alone.
- `SPI2_CTL` (`0x20057004`) |= `MMSE` (bit 31) | `MSTR` (bit 1) | `EN` (bit 0) (HRM Table
  29-17; "Memory-mapped mode is enabled by setting the SPI_CTL.MMSE bit", SPI chapter
  §Memory-Mapped SPI).

The window device (`devices::spi2`) keeps both registers in the backing store and serves
the window at `0x40000000` for any read, so it answers after this sequence; it does not gate
the window on `MMSE` (a documented simplification: nothing reads the window with `MMSE`
clear, and the HRM's fabric-error response to that is not modelled). Clock and chip-select
settings are not written. The bootloader's INIT stage itself sets `SPI2_CLK = 1` mid-load
(observed).

### The slave's SPI-slave boot

Observed in the master bootloader's slave-boot code (`boot_bfs_from_spi_flash`,
`boot_bfs_send_block`, `bfs_wait_ready`):
- the master streams the bootloader slot over its SPI0 into the slave's SPI2, with the
  slave's chip select on PB15;
- each 16-byte header goes first, then the payload in 1 KB pieces; a FILL block is sent as
  its header only;
- the stream ends after the FINAL block;
- before every byte the master waits for the slave's ready line, PA4 on the slave and PA6 on
  the master ("ready" = PA6 low);
- the master's first exchange must read `0xFF`, or it falls back to sending `0x0F` twelve
  times (`rom::link::IDLE_ANSWER`).

The register-level path (SPI2 slave mode, its DMA, the PA4 GPIO) belongs to the board and the
device models and is HRM unverified. The model talks to a `rom::SlaveLink`:
- `recv(bus, buf)`: bytes received so far;
- `set_ready(bus, ready)`: the ready line.

The kernel drives ready at these points:
- ready when it first wants bytes;
- busy while an INIT block runs;
- ready again after the INIT block;
- busy after FINAL.

With nothing to read, the model returns `Outcome::Wait` with the PC at `RESUME`, and
`RomCore` spins. `rom::QueueLink` is an in-memory link for tests and as a board building block.
The tests feed the stream in the master's framing and in arbitrary splits (1, 7, 15, 17, 1000
and 4096 bytes, so headers arrive in pieces), and check the memory image and the ready line's
history.

### `adi_rom_Boot` (`0x0400000c`)

- **Arguments**, as spiboot calls it (`adi_rom_Boot(0x40000000 + slot, 0, 0, NULL, 0x207)`):
  R0 = the slot's window address, R1 = flags, R2 = block count, `[SP+12]` = hook,
  `[SP+16]` = command.
- **Supported**: only command `0x207` (memory-mapped SPI boot on SPI2, master mode, as spiboot
  calls it), flags 0, no block limit, no hook. Anything else stops (`Unsupported`).
- **Logged**: `rom boot ADDR flags F blocks N hook H command C`.
- **Run**: SPI2 memory-mapped mode, then the kernel over memory from R0, on the ROM's stack.
- **Never returns**: the slot overwrites spiboot's L1 code. After FINAL the kernel reads
  `RCU_SVECT0` and calls that address (HRM 36-60 "Boot Termination and Application
  Execution"); nothing in the boot chapter resets the core (36-4), so the application starts
  in the caller's context:
  - `PC` = the start;
  - `SP = 0x11b01ff0` and `LC0 = LC1 = 0` (observed, as for the INIT call);
  - `IPEND`, `ILAT`, `IMASK` and `RETS` as spiboot had them: IVG15, IPEND `0x8000`, IMASK
    `0x8800` (measured at the call in a reference run). The bootloader's `_start` `STI`s the
    same mask, `RAISE 15`s and `RTI`s, and reaches `main` at IPEND `0x8000`, IMASK `0x8800` from
    either level. The reference starts `_start` at the reset level (IPEND `0x02`, IMASK 0) instead:
    an oracle difference, not the ROM's state; the reset path (`Mode::Reset`) keeps it.
- **DMA9**: the kernel leaves `DMA9_XMOD`/`DMA9_YMOD` as spiboot wrote them
  (`0x12345678`, then the display timestamp; HRM 36-25), so the bootloader takes the branch
  that makes no PA8 reset pulse of its own after `_start`; the reference's `_start` runs see 0/0
  and pulse PA8. A from-reset run compared with a
  `_start` reference run expects that difference on the display path.

**MDMA0 as the caller left it.** The boot mode loads over MDMA0 (HRM Table 36-19, p. 36-17; p. 36-19). The
model copies directly and keeps the one left-over state known to stop the ROM: DMA17's
`ADDRSTART` in SMC bank 0 at the call stops the run with `StopReason::DmaError` and the line
`rom boot dma17 error at <addr>`, where the hardware's error handler ends in an endless loop (HRM
36-58). Observed on a real unit, in one case: left from panel frames
the call stopped in the ROM with DMA17 in error at the panel's bank, and with `ADDRSTART`, `XCNT` and
`XMOD` written 0 it went on. The rule is the smallest that fits that case and assumes the rest
(`mdma0_as_left` lists it). `adi_rom_BootKernel` reads the stream only through the caller's load
function (HRM 36-64, 36-97), so it has no such check.

### `adi_rom_BootKernel` (`0x04000008`)

- **The config**, `ADI_ROM_BOOT_CONFIG` in R0 (offsets from the DWARF of ADI's CCES examples;
  the reference uses the same):

  | Field | Offset |
  | --- | --- |
  | `pSource` | `+0x00` |
  | `pDestination` | `+0x04` |
  | `dByteCount` | `+0x08` |
  | `pHeader` | `+0x7c` |
  | `bootRegistry.pLoadFunction` | `+0xc0` |

- **Each read** sets `pDestination` and `dByteCount`, then calls `pLoadFunction(cfg)`. The hook
  copies the bytes and advances `pSource`.
  - Every 16-byte header goes to `pHeader`.
  - Every payload goes to its block's address.
- **FILL blocks** are filled by the kernel itself, RAM in runs of up to 64 KiB
  (`Bus::write_plain_run`), other addresses word by word, with the same result (`kernel.rs`).
- **IGNORE blocks with a payload**: the kernel advances `pSource` past it.
- **After FINAL**:
  - `RCU0_SVECT0` = the FINAL address;
  - `R0` = `pSource` as the hook left it, the byte after the stream (HRM 36-64, "Pointer
    containing the address of the byte immediately following the end of the boot stream"). Never
    an error code: a stream of 16 bytes or more leaves it nonzero. Observed once on a real unit:
    `0x000900D8`, with a hook keeping an offset from 0 and a
    stream of exactly that many bytes (590,040). One run of one build; a load that ended early is
    not known;
  - return to the caller's RETS. The caller vectors itself through `RCU0_SVECT0`.
- **Lines**, in the reference's format exactly:
  - `bootkernel cfg %08x`;
  - `bootkernel block %08x %08x %x %x` (code, address, count, argument);
  - `bootkernel done, N blocks, start %08x`.
- **INIT blocks** (none in the OS) are called with `R0 = cfg`. The INIT block's parameter is
  HRM unverified.

### The boot kernel

The header is 16 bytes: code, address, count, argument. The checks:
- the `0xAD` signature;
- the XOR checksum;
- flags beyond FILL, INIT, IGNORE, FIRST and FINAL (QUICKBOOT, CALLBACK, INDIRECT, SAVE, AUX)
  stop the run. None of the OP-XY's streams uses them.

`rom::ldr` is the kernel's own small reader. The LDR parser in `crates/images` is the image
tooling's ([images.md](images.md)). The two are deliberately separate: the kernel sees one header at a time from
whatever source it boots from.

Per block (HRM unverified; this is the order the OP-XY's streams need):
1. FILL fills `count` bytes with the argument word; IGNORE skips the payload; any other block
   loads its payload to the target address.
2. INIT: call the target address. It returns to the kernel.
   - Arguments: R0 = 0 on the reset and `adi_rom_Boot` paths, `cfg` on the BootKernel path;
     `SP = 0x11b01ff0` on the ROM's own paths.
   - Observed: the bootloader's INIT stage `_start` is "called by the boot ROM and returning
     to it (LINK/RTS)". Its INIT block has count 0 at `0x11a00000`, after the blocks that load
     the INIT code.
3. FINAL: `RCU0_SVECT0` = the block's address (untraced), then hand over.

Choices where the two oracles disagree. No OP-XY stream exercises either; each is pinned by a
test:
- **A FILL count that is not a multiple of 4** fills exactly `count` bytes with the word's
  bytes in order (the reference). `ldr_unpack.py` writes `count / 4` words.
- **An IGNORE block with a payload** is skipped and the stream stays in step (`ldr_unpack.py`).
  The reference's `bkStep` neither loads it nor advances, which would desynchronise the stream.
- **`RCU0_SVECT0` = the FINAL block's address** (the reference). In every OP-XY stream (spiboot,
  both slots, the OS) the FIRST and FINAL blocks both carry `0x11a00000`, so which one the
  real ROM uses is not observable from them.

### OTP

`adi_rom_otp_get(cmd, buf)` and `adi_rom_otp_adi_get(cmd, buf)` serve `rom::Otp` (`rom::otp`),
a map from item to bytes per entry. HRM ch. 36 pp. 36-76/36-77 and ch. 13 p. 13-4:
`bool adi_rom_otp_get(OTPCMD cmd, uint32_t data[])` places the field at `data` and returns true
for a successful read; there is no length argument, the field's size is the layout's (Table
13-1), and the `OTPCMD` members are listed in enumeration order (Table 36-47).
`adi_rom_otp_adi_get` is not in the HRM. Their behaviour:
- **Absent item (the default)**: return 0 and write nothing. That is how the reference
  whole-image runs stub the OTP, so a comparison with them needs it.
- **Present item**: copy exactly its bytes, none past them, and return 1. Observed: callers
  check for 1 (the bootloader's `otp_read`). The OS needs at least 18 bytes of item 1, the
  serial. The model neither pads nor cuts an item to the Table 13-1 size: the
  board's file gives it at that size (assumed; the HRM gives sizes per field name, not per
  `OTPCMD` value).

`adi_rom_otp_cfg()` returns 0 on a chip with no contents (the stub) and 1 on a chip with
contents (assumed: the HRM's `bool adi_rom_otp_cfg(void)` names no failure, and the preboot has
already configured the OTPC). A board supplies contents per chip from a file, `[os] otp` and
`[os] otp_slave` ([board.md](board.md), "OTP contents"). Real OTP contents are per-unit data and are
never in this repository.

## The routines

The register ABI comes from the ROM table's header and the call sites:
- **Arguments**: R0, R1, R2; 64-bit values in R1:R0 and R3:R2.
- **Results**: R0, or R1:R0 for 64 bits; the 32-bit divmods also return the remainder in R1,
  the 64-bit divisions in R3:R2;
  float compares answer in `ASTAT.CC` (bit 5, PRM Table 2-18) only.
- **Return**: through RETS.
- **Other registers**: left as they were. The real routines clobber the C ABI's scratch
  registers, and no caller may rely on those, so leaving them is one of the behaviours the
  real ROM could have.

Authority, in order:
1. what a unit's ROM returned ("Measured on a unit");
2. the C standard of the routine;
3. the function oracle's `romCall`, for what C leaves open;
4. later analysis of the call sites that refines a table row.

Rows with signature `-` that nothing identifies stop the run with their name. They never
return an invented value.

**Coverage**:
- The ROM table has **66 rows**: 62 routines plus 4 boot-API slots. The model has one entry more,
  a proposed row (`rom_i64_to_f32`).
- The model also handles two entries that are not rows: the reset vector and `adi_rom_Boot`.
- **Every row is modelled**; none stops as `Unmodelled`. Several routines were identified from
  their OS call sites ("The OS's references into the ROM", below).
- `crates/rom/tests/routines.rs` checks the model's table against the ROM table's names and
  lines when the ROM table is available.

| tsv line | Address | Name | Model | Checked against |
| --- | --- | --- | --- | --- |
| 10 | `04021ac0` | `rom_f32_mul` | IEEE binary32 `*`, RNE, gradual underflow; NaNs as below | measured; hand-derived bit patterns (ties to even at 2^-150, overflow, inf·0); romCall `f32_mul` on a JVM |
| 11 | `040219e4` | `rom_f32_div` | `/`, RNE; results below 2^-126 → 0, subnormal operands and NaNs as below | measured; the rest as `rom_f32_mul`; romCall `f32_div` |
| 12 | `040218e2` | `rom_f32_add` | `+`; NaNs as below | measured; as `rom_f32_mul`; romCall `f32_add` |
| 13 | `040218e0` | `rom_f32_sub` | `-`: `+` with the sign of R1 flipped, a NaN's too | measured; as `rom_f32_mul`; romCall `f32_sub` |
| 14 | `04021854` | `rom_i32_to_f32` | RNE | measured; 2^24+1 ties to even; romCall |
| 15 | `04020fd8` | `rom_f32_to_i32` | truncation, saturating; a NaN saturates by its sign bit | measured; romCall (Java `(int)`) but for NaN |
| 16 | `0402101c` | `rom_f32_to_u32` | the magnitude truncated, mod 2^32 (-1.0 → 1); from 2^55 on shifted right instead; +inf → `0xffffffff`, -inf and NaN → 0 | measured; romCall for 0 to 2^55; a saturating variant is caught by the same comparison (negative control) |
| 17 | `040217d0` | `rom_f32_cmp_040217d0` | CC = `a >= b` (NaN → false) | measured; the OS's float printing (the 1e7 boundary); romCall `f32_ge` |
| 18 | `040217fc` | `rom_f32_cmp_040217fc` | CC = `a < b` | measured; the OS's float printing (the 1e6 boundary); romCall `f32_lt` |
| 19 | `040218a0` | `rom_u32_to_f32` | RNE | measured; romCall |
| 20 | `040212cc` | `rom_f32_to_fr32` | `x * 2^31` truncated, saturated to Q31; a NaN saturates by its sign bit | measured; hand-derived cases |
| 21 | `04021310` | `rom_f32_to_fr16` | `x * 2^15` truncated toward zero, saturated to Q15, sign-extended; a NaN saturates by its sign bit | measured; observed: its one site's knob step (below) |
| 22 | `0402173c` | `rom_u64_to_f32` | R1:R0 unsigned, round to nearest even | measured (14 values); rapidjson ParseNumber passes its uint64_t mantissa |
| - | `040216d8` | `rom_i64_to_f32` | R1:R0 signed, round to nearest even | not measured; observed: the MIDI clock fit of OS 1.2.5 (below). Proposed row; the rounding is that of the three conversions a unit was asked for |
| 23 | `04020f84` | `rom_f32_to_f64` | `float` to `long double`, binary32 to binary64 in R1:R0, exact; a NaN keeps its sign, high word `0x7ff00000` with the fraction's low 20 bits, low word the fraction shifted left by 9 | measured; observed: the OS scanf `L` store (below); exact widening on 50,000 random bit patterns |
| 25 | `04010d54` | `rom_asinf` | asinf; NaN outside [-1, 1] | measured: identified, ≤ 2 ulp (45 values); observed: `prism_screen_update` refracts with asin(n sin(t - A)) + A, n = 1.69 in R1 (Snell's law out of the prism); within 1 ulp of binary64 asin (bit-identical on 39,918 cases) |
| 26 | `04011354` | `rom_atan2f` | binary64 evaluation, one rounding; C99 F.9.1.4 special cases | measured: ≤ 1 ulp (45 pairs); host binary64 `atan2`, ≤ 1 ulp on 20,000 random pairs (all bit-identical, observed on macOS arm64); special cases |
| 27 | `04011830` | `rom_atanf` | binary64 evaluation, one rounding; C99 F.9.1.3 special cases | measured: identified, ≤ 1 ulp (45 values); host binary64 `atan`, ≤ 1 ulp on 20,000 random values (all bit-identical, observed on macOS arm64); special cases. Observed: its four sites (`prism_screen_setup` 0x8d52211a, 0x8d5221a6; `prism_screen_update` 0x8d5256ec, 0x8d525752) take the angle of a Q10 slope, then asin(n sin(t − A)) + A and `tanf` (Snell's law), and the order on the C names, asinf < atan2f < atanf < ceilf < cosf, fits. Modelled as `ceilf`, the prism page's line clip asserted |
| 28 | `04015188` | `rom_cosf` | exact reduction mod π/2 (256 bits of 2/π), binary64 kernel, one rounding | measured: ≤ 1 ulp (56 values); host binary64 `cos`, ≤ 1 ulp on 45,016 values incl. huge arguments (all bit-identical, observed on macOS arm64) |
| 29 | `04016a40` | `rom_expf` | binary64 Cody-Waite + Taylor, one rounding | measured: ≤ 1 ulp (48 values); host `exp`, 30,000 values (all bit-identical, observed on macOS arm64); overflow and underflow |
| 30 | `040175a4` | `rom_floorf` | exact; a zero of either sign → +0 | measured; special cases |
| 31 | `04017760` | `rom_fmodf` | exact, integer arithmetic | measured: identified, 19 of 20 pairs exact and one 1 ulp off; bit-identical to the host's exact `fmod` on 50,000 random pairs incl. NaN/inf/subnormal |
| 32 | `04017868` | `rom_frexpf` | exact; exponent stored at `[R1]` | measured: exact (14 values); `m * 2^e == x` exactly on 50,000 values incl. subnormals |
| 33 | `0401a450` | `rom_log10f` | binary64 `ln` / `ln 10`, one rounding | measured: ≤ 2 ulp (50 values); host `log10`, 30,000 values (all bit-identical, observed on macOS arm64); `log10(10^k) == k` exactly |
| 34 | `0401a76c` | `rom_logf` (the table's row: `rom_powf`) | the natural logarithm of R0: binary64 `ln`, one rounding; 0 → -inf, negative or NaN → NaN, inf → inf (C's, assumed) | measured on a unit: 120 arguments, one 2 ulp from `ln x` and the rest within 1, whatever R1 holds (below); host `ln`, 50,000 values, ≤ 1 ulp |
| 35 | `0401adec` | `rom_modff` | exact: IEEE truncation stored at `[R1]`, fraction (sign of `x`) in R0; C99 F.9.3.12 | measured: identified, exact (14 values); hand-derived cases (±0, ±inf, NaN, integral, subnormal, 2^23 − 0.5, `FLT_MAX`); `ip + frac == x` exactly, `ip == trunc(x)`, signs, on 50,000 random bit patterns |
| 36 | `0401cfb8` | `rom_sinf` | as `cosf` | measured: ≤ 1 ulp (56 values); as `cosf`; sin(-0) = -0 |
| 37 | `0401d7e0` | `rom_sqrtf` | IEEE squareRoot | measured: ≤ 1 ulp (294 values); special cases |
| 38 | `0401dc0c` | `rom_tanf` | tanf on the exact reduction | measured: identified, ≤ 3 ulp (44 values); observed: `prism_screen_update` uses tan(angle)*1024 as a Q10 ray slope; bit-identical to binary64 tan on 45,008 cases |
| 40 | `0402058c` | `rom_i32_div` | truncating, `MIN / -1` wraps; `/0`: below | romCall; measured |
| 41 | `04020610` | `rom_u32_div` | unsigned; `/0`: below | romCall; measured |
| 42 | `0402279c` | `rom_i32_mod` | C `%`; `/0`: below | romCall; measured |
| 43 | `0402287c` | `rom_u32_mod` | unsigned; `/0`: below | romCall; measured |
| 44 | `04020a70` | `rom_i32_divmod` | R0 quotient, R1 remainder; `/0`: below | romCall; measured |
| 45 | `04020b84` | `rom_u32_divmod` | the same, unsigned; `/0`: below | romCall; measured |
| 46 | `04020b22` | `rom_i64_div` | R1:R0 quotient, **R3:R2 remainder**, the full 64 bits; `/0`: below | measured, the remainder too; romCall `i64_divmod` (the OS's `_format_u64_digits` reads R2 as the remainder) |
| 47 | `04020c02` | `rom_u64_div` | R1:R0 quotient, **R3:R2 remainder**, the full 64 bits, unsigned; `/0`: below | measured, the remainder too; quotient: romCall. Three OS callers read R2 as the remainder (`0x8c1aceac`, `0x8c1ad314`, `0x8c17b96a`) |
| 48 | `04022340` | `rom_i64_shl` | signed count: `<<` for n ≥ 0, logical `>>` for n < 0, 0 for \|n\| ≥ 64 | measured: exact (57 calls); romCall's default `i64_lshift` (the OS's `sha256_final` passes `R2 = -n`) |
| 49 | `040224a2` | `rom_fn64_040224a2` | 64 × 64 → low 64 | measured: exact (16 calls); romCall `i64_mul` (the OS's yaffs and `mktime` call sites) |
| 50 | `04020920` | `rom_fn_04020920` | the divide-by-invariant reciprocal: R0 = m, R1 = ⌈log2 d⌉; `d = 0` → (2, -1) | measured (16 divisors); romCall `u32_recip`; ccblkfn's sequence is exact on 200,000 random (n, d) and the edges |
| 51 | `04020860` | `rom_i32_recip` | the signed divide-by-invariant reciprocal: R0 = m − 2^32, R1 = l − 1 (Granlund-Montgomery Fig. 5.2) | measured (ten positive divisors); both OS sites divide with that figure's sequence (below); exact on 100,000 random (n, d) and the edges |
| 52 | `040204ec` | `rom_fn_040204ec` | 64-bit shift by a signed count, arithmetic right | measured: exact (57 calls); romCall `i64_ashift` except count `i32::MIN` (below) |
| 54 | `040201c4` | `rom_memcpy` | reads all, then writes (overlap-safe) | C semantics; the function oracle's model |
| 55 | `04020218` | `rom_memmove` | same | overlap test |
| 56 | `04022ea8` | `rom_memset` | low byte of R1 | C |
| 57 | `04023048` | `rom_memchr` | low byte of R1; NULL if absent | C |
| 58 | `04023068` | `rom_memcmp` | difference of the first differing unsigned bytes | C; the function oracle's model |
| 59 | `040230c4` | `rom_memcpy_libc` | as memcpy | C |
| 60 | `04023174` | `rom_strcat` | C | C |
| 61 | `0402319c` | `rom_strchr` | the terminator is findable | C |
| 62 | `040231b4` | `rom_strcmp` | byte difference | C; the function oracle |
| 63 | `04023238` | `rom_strcpy` | C | C |
| 64 | `04023248` | `rom_strcspn` | length of the prefix of R0 with no byte of R1 | C; OS strtok_r call site |
| 65 | `040232b4` | `rom_strncmp` | byte difference | C |
| 66 | `040232e4` | `rom_strncpy` | zero padding, no terminator when full | C |
| 67 | `04023364` | `rom_strpbrk` | pointer to the first byte of R0 in R1's set, NULL if none | C; jsoncpp valueToQuotedString call site |
| 68 | `04023384` | `rom_strrchr` | C | C |
| 69 | `0402339c` | `rom_strspn` | length of the prefix of R0 made of bytes of R1 | C; OS strtok_r call site |
| 70 | `040233c4` | `rom_strstr` | empty needle → haystack | C |
| 71 | `04023434` | `rom_fdscale` | Dinkumware's `_FDscale(float *px, long lexp)`: `[R0] *= 2^R1`, class in R0 (2 NaN, 1 inf or overflow, 0 when the result is zero, -1 finite) | measured (110 calls, an exact 2^-150 among them: 0); observed: the OS's `ldexpf` at `0x8fed2f3a` and its unscale-multiply-rescale at `0x8fed354c`; ISO C `ldexpf` (`float::fdscale`) |
| 72 | `04023564` | `rom_fdnorm` | Dinkumware's `_FDnorm(unsigned short *ps)`: normalizes the zero-exponent float at `[R0]`, exponent character in R0 (1 for zero) | measured: identified, exact (6 values); observed: the OS's `_FDunscale` (below); frexpf's identity on 20,000 random subnormals |
| 73 | `04022a84` | `rom_sparse_switch` | P0 = {N, key[N], default, target[N]}, R0 = value; jumps, registers untouched | the function oracle's model |
| 74 | `04022e6c` | `rom_fdtest` | Dinkumware's `_FDtest(float *px)`: class of `[R0]` in R0 (2 NaN, 1 inf, 0 zero, -1 normal, -2 subnormal) | measured: identified, exact (24 values); observed: the OS's `ldexpf` (below); C99 7.12.3.1 classes on 20,000 random bit patterns |
| 76 | `04000008` | `adi_rom_BootKernel` | the kernel over the load hook | above |
| 77 | `04000048` | `adi_rom_otp_get` | `rom::Otp` | above |
| 78 | `0400004c` | `adi_rom_otp_adi_get` | `rom::Otp` | above |
| 79 | `04000054` | `adi_rom_otp_cfg` | R0 = 0, or 1 with contents | the reference runs' stub |

Rows only the OP-1 Field's OS (1.7.6) calls. None is measured; each is read from its call sites
there (`rom::routines`, `rom::float`), and the names are ours:

| Address | Name | Model |
|---|---|---|
| `0402051c` | `rom_fr32_to_f32` | R0 as a Q31 fraction to float |
| `04021bdc` | `rom_fr16_to_f32` | R0's low half as a Q15 fraction to float |
| `04017550` | `rom_f32_to_i64_scaled` | R0 times 2^R1 to a signed 64-bit integer in R1:R0 |
| `0401a39c` | `rom_u64_mul_high` | the high 64 bits of the product of two unsigned 64-bit integers |
| `0401d8e4` | `rom_tan_fr32` | tan(x π/2) of a Q31 fraction, in Q31 |

The memory and string routines stop with `Guard` past 64 MiB, a guard against a runaway scan
that only the model has.

### The OS's references into the ROM

Every reference the OS makes into the ROM window `0x04000000`-`0x0403ffff`, from a byte scan of
all 997 OS segments for `CALL.A`, `JUMP.A`, `reg = imm32`, absolute loads and stores (the
64-bit forms, PRM pp. 8-310 to 8-316), `reg.H = imm16` with its `.L` (none found), and aligned
32-bit words in the window (pointer tables). The call sites were read with `cpu-bf`'s
`bfdis`.

- **Calls**: 5,092 `CALL.A` and 5 `JUMP.A` (all to `rom_sparse_switch`); every target is a row
  of the table. OS 1.2.5 has 5,157 `CALL.A`; the one target the earlier OS does not call is
  `rom_i64_to_f32` (`0x040216d8`, 8 calls). Indirect: `P1 = 0x04000054` and `0x04000048` (`CALL (P1)`) only, the OTP API.
- **Data**: the only addresses the OS dereferences are the five already mapped in `rom::data`
  (`_Ctype` + 2 at 27 sites, `_Tolower` + 2 at 3, `_Toupper` + 2 at 2, `[_FInf]` at 5, `[_FNan]`
  at 1). The other immediates in the window are not reads: `0x04000000` (a 2^26 multiplier at
  `0x8d4d38e2` and `0x8d4d5902`, a stored constant at `0x8c05b128`, and with `0x04080000` the
  bounds of an address-range check at `0x8c043470`) and `0x04000425` (a constant stored into a
  struct at `0x8c0c9ec6`). Aligned words in the window: none equals a routine entry or points
  into the library data; the rest are instruction halves or constants.

The OP-1 Field's OS also reads `0x04023fcc` (by its place and use Dinkumware's `_FSnan`) and the
256 bytes at `0x0401f9d8`, the seeds of its reciprocal square root (U2.6, computed by the model
from what the routine needs of them). Both are in
`rom::data` and mapped for the OP-1 Field only: a snapshot holds a checksum of the ROM window, so
more in the OP-XY's would refuse its older snapshots.

Identified from their call sites and modelled:
- `0x04020f84`, float to long double: the OS's scanf float store (`0x8fed22ec`) gets the parsed
  float from `0x8fed3e1c`, then by the length modifier stores R0 (`l`, none) or calls
  `0x04020f84` and stores R0, R1 to `[p0]`, `[p0 + 4]` (`L`, at `0x8fed2316`). ADI's `double`
  is binary32 and `long double` binary64.
- `0x04020860`, signed reciprocal: at `0x8d4d4a62` and `0x8d4d4c8e`, R0 = `1000 << (4 - k)`;
  R0 and R1 are kept and used (`0x8d4d4ac0`) as `t = mulsh(n, R0)`, `q = ((t + n) >>> R1) -
  (n >>> 31)`, then `(q ^ s) - s` with `s` the divisor's sign: Granlund and Montgomery's
  Figure 5.2, which fixes R0 = m − 2^32 and R1 = l − 1 up to the choice among valid pairs. A
  unit returned that figure's pair for ten divisors.
- `0x04022e6c`, `_FDtest`: in the OS's `ldexpf` (`0x8fed2f34`), `if (n != 0 && _FDtest(&x) < 0)`
  then `_FDscale(&x, n)` and the overflow and underflow flags from its code.
- `0x04023564`, `_FDnorm`: in the OS's `_FDunscale` (`0x8fed36cc`), for exponent field 0 it
  calls `_FDnorm(px)`; a positive result is a zero (`*pex = 0`, returns 0), otherwise it sets
  the biased exponent to 126 and stores `R0 - 126` as `*pex`, returning -1.
- `0x0401adec`, `modff`: called only from the OS's own `powf`, four times. At each, R0 is the
  result of a `rom_f32_mul` by 16.0 just before and R1 the address of a stack float; after the
  call that float is multiplied by 0.0625 and R0 is overwritten unread. So the firmware observes
  only the stored integer part (truncation, as in Cody and Waite's REDUCE); the returned fraction
  follows C. Measured on a unit: the fraction in R0 and the integer part in the cell are C's.

Corrected by a unit:
- `0x0401a76c`, `logf`. The table names it `rom_powf`, from a call with R0 = 2.0 whose result is
  scaled by 1200 (cents) and from the ROM's alphabetical order (after `log10f`), and the model
  computed `pow(R0, R1)` until a unit was asked: 2.0 gives 0.693147 and 10.0 gives 2.302585 with
  any R1. The order and the cents (1200 / ln 2) fit `logf` as well. The OS calls it with one
  argument at its three sites, where the model took whatever R1 held as an exponent. In the
  key-pressure curve, `(ln p - 2.8) * 33.5` of the count a `0x42` key frame of 12 bytes carries
  (`0x8d5b01cc`), every press came out at the curve's lower end; the PSoC peer's own key frames
  have 9 bytes and do not reach it. In a drum's pitch, `1200 ln(rate / 44100) / ln 2` cents
  (`0x8d519ec8`), the sample's rate had no effect: a 22,050 Hz sample played an octave high.

Also identified from their call sites:
- `0x040216d8`, signed 64-bit integer to float. OS 1.2.5 calls it eight times, seven in the line
  fit of the MIDI clock's times (`0x8c17c260`) and once in the tempo estimate (`0x8c17c7c0`), with
  counts, sums of products and differences of microseconds, each sign-extended into R1:R0, and
  gives R0 to the float multiply, subtract and divide. It is right before `rom_u64_to_f32`
  (`0x0402173c`), as `rom_i32_to_f32` is before `rom_u32_to_f32`. Until it was modelled the OS
  stopped at the second MIDI clock (`UnknownEntry`).
- `0x04021310` (`0x8c098756`), float to Q15. R0 = `(float)v / 2^31` with `v` an encoder event's
  fract32; the result goes to ctl_knob `0x8c089cae` as R1, which sign-extends its low half and
  adds it to the knob's clamped value. R1 is not an argument: it is the first word of the
  page's 16-byte entry `{label, knob, callback, callback}`, a label pointer (the static
  initializer at `0x84009310` that the routine at `0x8c099848` copies holds "brightness", "led
  brightness", "country", ...), and the routine clobbers it. The settings page's other knobs pass
  the event's high half, `R1.L = R1.H` (`0x8c08d5ca` and three more), so the step is
  `v >> 16 = x * 2^15`: a float to fract16 conversion, next to `rom_f32_to_fr32` (`0x040212cc`,
  0x44 bytes before it). Modelled as `float::f32_to_fr16`.
- `0x04010d54` (`0x8d525782`): `c + f(sinf(t) * k)`; `acosf`, `asinf` and `atanf` all precede
  `atan2f` in the ROM's alphabetical order and all fit. A unit's results are `asinf`'s.
- `0x0401dc0c` (`0x8d525858`): `(int)(f(table[i]) * 1024)`; after `sqrtf` in ROM order, so
  `tanf` or `tanhf`. A unit's results are `tanf`'s.

### Measured on a unit

On 2026-12-24 a unit's boot ROM was asked for 5,702 results of 44 of these routines, and every call
returned. A small routine, loaded into RAM through the test OS's monitor, called each entry of a
table with the table's R0 to R3 and wrote R0 to R3, `ASTAT` and the stack pointer's change to RAM;
the routines that take a pointer got a cell in RAM. No register, flash or OTP was written.

The arguments were edge values (every pair of 18 special floats for the arithmetic and the
compares, divisors of 0, the saturation limits), ordinary random ones, and for the libm entries
values inside their domain only. `crates/rom/tests/unit_results.tsv` has them with the results,
without repeats and with 100 of the 250 ordinary random pairs of each arithmetic routine; the
150 left out agreed too. `tests/unit_results.rs` runs the model over all of it.

| Routines | Model against the unit |
| --- | --- |
| the 32 and 64-bit divisions and remainders, the two 64-bit shifts, the 64-bit multiply, the two reciprocals | every bit |
| `+ - * /`, the compares, the conversions | every bit |
| `floorf`, `frexpf`, `modff`, `_FDtest`, `_FDnorm`, `_FDscale` | every bit |
| `sinf`, `cosf` | 11 and 16 of 56 differ, by 1 ulp |
| `tanf` | 23 of 44, by up to 3 ulp |
| `asinf`, `atanf`, `atan2f` | 22, 17 and 16 of 45, by up to 2, 1 and 1 ulp |
| `expf` | 7 of 48, by 1 ulp |
| `logf`, `log10f` | 16 of 120 and 21 of 50, by up to 2 ulp |
| `sqrtf` | 77 of 294, by 1 ulp: the ROM's is not correctly rounded |
| `fmodf` | 1 of 20 (`fmodf(1000.0, 0.1)`), by 1 ulp: the ROM's is not exact |

In the last seven rows the model's values are the correctly rounded ones; the ROM's algorithms are
not reproduced. Not measured: the libm entries outside their domain, the memory and string
routines, the sparse switch, the boot and OTP calls.

The measurement also settled the names that rested on call sites alone: `rom_asinf`, `rom_atanf`,
`rom_tanf`, `rom_modff`, `rom_fmodf`, `rom_floorf`, `rom_fdtest`, `rom_fdnorm`, `rom_fdscale` and
`rom_i32_recip` compute what those names say, and `0x0401a76c` was not what its row said (below).

### A divisor of 0

C leaves it undefined; the ROM's division runs and leaves what it leaves. A unit's answers follow
one rule, which the model has, for all 480 calls measured. With `m` the dividend (its
magnitude, in the signed routines) and `t` the place of its top bit:

- the remainder is `m mod 2`;
- the quotient of a dividend below 2^32 is the complement of the `t` bits below the top bit,
  without the lowest: `(~m mod 2^t) >> 1`. The signed 32-bit routines add `2^t` and keep 31 bits;
- the quotient of a longer dividend (the 64-bit routines) is `2^(t+1) - 1`;
- a signed routine gives both results the dividend's sign;
- 0 / 0 gives quotient 1 and remainder 0 (`rom_i32_divmod`: `0x80000000` and 0), and in the
  unsigned routines and `rom_i64_div` 1 / 0 gives 0 and 0.

So 100 / 0 is `0xd` from `rom_u32_div` and `0x4d` from `rom_i32_div`, and `0x700000005` / 0 is
quotient `0x7ffffffff`, remainder 1. The model returned 0 (the divmods the dividend and 0)
before, as romCall does. With `[rom] i64_div_remainder = false` the two 64-bit divisions keep the
reference's quotient 0.

### Software float: rounding, special cases, determinism

- **`+ - * /`, the conversions, `sqrt`, `floor`**: IEEE 754 binary32 operations with
  round-to-nearest-even and, but for the division, gradual underflow. Rust specifies them exactly
  on both hosts. Every measured result of the arithmetic, the compares and the conversions is the
  model's, bit for bit.
  - The integer and arithmetic routines were also checked against a JVM running our own
    re-expression of `romCall`'s per-op Java expressions (`tests/romcall_oracle.rs`): 485,852
    cases over 22 ops, bit-identical. The cases were every pair of 56 edge values per op plus
    20,000 random ones. Where a unit answers otherwise the unit wins and the case is left out
    (23,028: a divisor of 0, `f32_to_u32` of negatives and from 2^55 on, conversions of a NaN,
    subnormal divisions); 4,279 NaN results count as equal when both are NaNs. One more
    exception is pinned by a test: `i64_ashift` by exactly `i32::MIN`, where Java's `-sh`
    overflows to a shift of 0; the model shifts by 63.
- **NaNs in the arithmetic** (measured). Rust and Java leave a NaN's sign and payload to the
  hardware, and x86 and ARM differ, so the model computes the ROM's bits itself:
  - an invalid operation (inf - inf, 0 · inf, 0 / 0, inf / inf) gives `0xffffffff`;
  - `+` with an infinity or a NaN returns the operand of the larger magnitude as it is, so a
    NaN's bits come back, and of two NaNs the one with the larger payload; two of the same
    magnitude and opposite signs give `0xffffffff`. `-` flips the sign of its second operand
    first, a NaN's as well;
  - `*` keeps the NaN's bits with the product's sign; with 0, with an infinity before it or with
    another NaN it gives `0xffffffff`;
  - `/` gives `0xffffffff` for any NaN operand.
- **Subnormals in the division** (measured; the other three are IEEE's there). A result below
  2^-126 is a zero with the quotient's sign. A subnormal operand is read as `1.fraction * 2^-127`,
  as if it had a normal number's hidden bit: `1.0 / 0x00000001` is `0x7efffffe`, not infinity,
  and `0x00800000 / 0x00400000` is `0x3faaaaab`, not 2.0. Divided by 1.0 or -1.0 a subnormal comes
  back as it is; whether it does for another power of two whose quotient is subnormal was not
  asked.
- **`f32_to_u32` from 2^55 on** (measured at 1e20, 1e30 and `FLT_MAX`): the shift count is
  a signed 6-bit number, as the core's shifts take it, so the significand goes right instead of
  left and 1e20 gives 5.
- **A libm routine's NaN result** is the quiet NaN `0x7fc00000`; the ROM's was not measured.
- **`sin cos tan exp log log10 asin atan atan2`** never call the platform's libm, whose low bits
  differ between macOS and Windows. They are evaluated in binary64 with basic operations only and
  rounded once to binary32:
  - argument reduction: exact Payne-Hanek for sin and cos, with 256 bits of 2/π computed with
    Machin's formula; Cody-Waite for exp;
  - polynomials: Taylor series, the atanh series for `ln`, a halved-argument series for `atan`.

  The binary64 error is about 1e-16 relative, so the result is the correctly rounded binary32
  except where the exact value lies within about 1e-16 of a rounding boundary.
  - Tested at ≤ 1 ulp against the host's binary64 libm, used as a reference only; that bound
    is what the tests assert on every host. On macOS arm64 every sample above was in fact
    identical to the reference. On Windows the reference is MSVC's CRT, which may differ in the
    last place; the model's own results are the same on both hosts.
  - Negative control: a 2-ulp error is caught by the same check.
- **`fmod` and `frexp`** are exact, computed with integer arithmetic; **`modf`** is exact
  (IEEE truncation, then an exact subtraction).
- **What this means for the OS**: the model is close to correctly rounded. ADI's libm is not, so
  the two differ in the last bit or two ("Measured on a unit"). That is the difference the
  warning at the top is about.

## Known differences against the oracles

| Oracle | Difference | Disposition |
| --- | --- | --- |
| `ldr_unpack.py` | none on the real images. Kernel over the master's flash window from offset 0 (spiboot: 27 blocks, 36,320 bytes in 5 regions); both bootloader slots via `adi_rom_Boot(0x207)` (264 and 266 blocks, about 10.7 MB each with the INIT suspension checked); slot 1 through the slave link in the master's framing; `os.ldr` through BootKernel and a load hook (999 blocks, 69.3 MB). Compared: the written ranges equal the regions' union, every region's bytes, the entry point, the block count. Negative controls: a flipped payload byte and a stray write are both caught | — |
| `ldr_unpack.py` | FILL with count % 4 ≠ 0 (exact bytes vs whole words) | model choice (the reference's); no real stream has one; pinned |
| Reference `bkStep` | IGNORE with a payload: skipped vs neither loaded nor skipped | model choice (`ldr_unpack.py`'s); no real stream has one; pinned |
| Reference `bkStep` | INIT blocks: called vs not handled | the reference never sees one on its path (the OS has none) |
| Reference `bkStep` | none in the `bootkernel` lines of the "boot" scenario's BootKernel call (1,001 lines) | — |
| Reference boot runs' ROM map | `0x04020b22` writes the remainder to R3:R2, as a unit does; the reference's default `i64_div` leaves R3:R2. The bootloader's boot and hold paths call it 18,734 and 154,287 times | the model follows the unit. A whole-image trace comparison would differ where a caller reads R2 or R3 after the call; `[rom] i64_div_remainder = false` selects the reference's behaviour for both divisions |
| Reference boot runs' ROM map, romCall | `0x04020c02` writes the remainder to R3:R2, as a unit does; the reference's `u64_div` leaves R3:R2 | the model follows the unit. Two OS callers compare R2 with a ring index of 0 to 99 after dividing by 100, and with the divisor left there their loop never ends |
| romCall | NaN bits, subnormal divisions, `f32_to_i32` of a NaN, `f32_to_u32` of a negative, a NaN or from 2^55 on | the unit's ("Software float"); counted |
| romCall | `i64_ashift` by `i32::MIN` | Java's overflow artefact not reproduced; pinned |
| romCall | `/0` results | the unit's ("A divisor of 0"); romCall returns stand-ins of its own, and the function oracle's `rom_div0_skip` leaves such cases out |
