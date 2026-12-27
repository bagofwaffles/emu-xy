# Interfaces: `Cpu`, `Bus`, `Device`

What the rest of the emulator codes against. The crates are
`cpu-api` (the core-facing interface and shared types) and `bus` (one core's bus, devices, the
timeline, the machine). Rustdoc on each item is the contract; this page is the map and the rules.

## Who implements what

| Interface | Implemented by | Used by |
| --- | --- | --- |
| `cpu_api::Cpu` | `cpu-bf` (both tiers), `cpu_api::null::NullCpu` (tests) | `bus::Machine`, the board, the GDB stub, the oracle runner |
| `cpu_api::Bus` | `bus::SystemBus`; test doubles | every `Cpu` |
| `bus::Device` | every peripheral model in `devices`, the ROM's flash window side | `bus::SystemBus` |
| `bus::Machine` | `bus` | the board, the CLI, tests |

## `Cpu`

```rust
pub trait Cpu {
    fn reset(&mut self, entry: u32);
    fn run(&mut self, bus: &mut dyn Bus, budget: Budget) -> (u64, Exit);
    fn raise(&mut self, ivg: Ivg);
    fn lower(&mut self, ivg: Ivg);
    fn regs(&self) -> &Regs;
    fn regs_mut(&mut self) -> &mut Regs;
    fn cycles(&self) -> u64;
    fn advance_idle(&mut self, cycles: u64);
    fn snapshot(&self, w: &mut dyn Write) -> io::Result<()>;
    fn restore(&mut self, r: &mut dyn Read) -> io::Result<()>;
    fn set_hooks(&mut self, hooks: Hooks);
    fn as_any(&self) -> &dyn Any;
    fn as_any_mut(&mut self) -> &mut dyn Any;
    fn set_traps(&mut self, slot: TrapSlot, traps: Traps) -> bool;     // provided: false
    fn traps(&self, slot: TrapSlot) -> &Traps;                         // provided: empty
    fn instructions(&self) -> Option<u64>;                             // provided: None
    fn invalidate(&mut self, start: u32, end: u32);                    // provided: no-op
    fn set_watches(&mut self, watches: Watches) -> bool;                // provided: false
    fn take_watch_hit(&mut self) -> Option<WatchHit>;                  // provided: None
    fn set_strict(&mut self, strict: Strict) -> bool;                  // provided: false
}
```

- `run` executes until `Budget` (cycles at the core's clock and/or instructions; `u64::MAX` is
  unlimited) is used up, or returns early with an `Exit`: `Idle` (the core executed `IDLE`),
  `Halt(reason)`, `Breakpoint(pc)` (not executed), `Fault(exception)` (registered in `SEQSTAT`/`RETX`,
  not delivered). The cycles returned may overrun the budget by one instruction.
  `Budget::overrun` (default 0) relaxes the cycle budget by a turn-end rule: past
  `cycles`, the run goes on to the first stop point of its instruction stream (an instruction
  with a terminating slot, a taken hardware loop-back, an MMR access, a delivered exception, a
  ROM-model service) and never more than `overrun` instructions past `cycles`. The stop points
  depend on the executed instructions only, so every core implementation ends a run at the
  same instruction. `instructions` stays exact; the rule is off with a timing model and for a
  zero cycle budget. `Machine::set_overrun` caps it at the next due event.
- Every load, store and fetch goes through `Bus`. The core never keeps memory of its own except
  caches, CPLBs and pipeline state, which are its state and go into its snapshot.
- Interrupts: the core polls `Bus::poll_irq` at the start of `run` and after every MMR access at
  least, and turns the result into its own `raise`/`lower` (see `IrqLines`). `raise` latches the
  level in `ILAT`; the CEC priority logic (levels 0–4 unmaskable, `IMASK` over the rest, a level
  is taken only above the lowest set bit of `IPEND`) is the core's. The reset state has
  `IPEND = 0x02` (PRM, "Reset State"), so nothing below the reset level is taken until the
  firmware's `RTI`; the null core models that too.
- `cycles()` is the guest's `CYCLES2:CYCLES` (counting while `SYSCFG.CCEN` is set, writable). The
  machine's time base is its own per-core count, not this.
- `advance_idle(n)`: the board skipped `n` cycles while the core was idle; `CYCLES` advances as
  the hardware's would, nothing executes.
- `Regs` is the full architectural set: R0–7, P0–5, SP, FP, USP, I/M/L/B 0–3, A0, A1 (40-bit),
  ASTAT, LC/LT/LB 0–1, RETS/RETI/RETX/RETN/RETE, SEQSTAT, SYSCFG, CYCLES/CYCLES2, IPEND/ILAT/IMASK,
  PC. A core serves the core-MMR addresses of IPEND/ILAT/IMASK/EVTn from its own state; if it
  does, it calls the MMR hook itself for those accesses so they appear in the trace as
  `r 1fc0....` lines ([trace_formats.md](trace_formats.md)).
- Exceptions: `Exception { cause: ExcCause, pc, addr }`; `ExcCause` has the PRM's `EXCAUSE`
  codes (Tables 4-12/4-13) and `code()`/`from_code()`. `BusFault::excause(fetch)` is the suggested
  cause for a bus fault.
- Hooks (`Hooks`): `insn(pc)`, `step(&Regs, cycles)` (before each instruction, with the cycles
  the bus has not been told of), `block(pc)`, `mem(&MemAccess)` (non-MMR accesses), `mmr(&MmrEvent)`
  (normally installed on the bus instead), `func_entry(pc)`, and optionally
  `func_entry_repeat(&[pc], k)`: the same as `func_entry` called for each address in order,
  `k` times over, for a consumer that can account a repeated sequence in fewer steps (the OS
  board's marks do; [wait-loops.md](wait-loops.md)). A core calls it only for `k` whole repetitions it
  skipped; absent, it calls `func_entry` one by one. Hooks observe; they are not part of the
  snapshot and they may not change core or bus state.
- `as_any`: downcasting for the board, GDB stub and tests; implement as `self`.
- `invalidate(start, end)`: memory in `[start, end)` was written behind the core's back,
  through the bus (see "RAM written behind the core's back" below), by the ROM model
  (`rom::RomCore` after each service) or by the board. A core that caches translated code drops
  what overlaps; the interpreter needs nothing. The core's own stores are its own business (the
  translator's write barrier).
- Optional, with defaults that say "not supported":
  `set_step_controller(Option<Box<dyn StepController>>) -> bool` installs a hook the core calls
  before every instruction (`StepController::before(&StepInfo) -> StepAction`: the pc, the kind
  of step, `ILAT`/`IPEND`/`IMASK`, whether it reads `CYCLES` or is an `RTI`, whether the last
  one wrote `CYCLES`; the answer may stop the core, which exits `Breakpoint(pc)` and resumes
  there, and may supply the `CYCLES` value the instruction sees). `set_traps(slot, Traps) -> bool`
  arms one owner's trap set (`TrapSlot::Rom` the ROM model's window, `Debug` the GDB stub's
  exact breakpoint addresses, `Step` the machine's stepping quantum; `Traps` holds ranges and
  exact addresses); a fetch at any address in the union of the slots exits
  `Breakpoint(pc)`, not executed, and each owner tests its own set ([gdb.md](gdb.md),
  "Breakpoints and resuming"). `traps(slot)` reads a slot back; `instructions()` counts
  instructions since `reset` (a ROM-model service counts one). A write
  to `regs_mut().pc` takes effect before the next instruction. `own_ram() -> Option<&mut dyn
  OwnRam>` is `Some` for a core that keeps the guest RAM itself; the board then
  loads images into it and mirrors the core's stores into the bus through `Hooks::mem`.
  `set_watches(Watches) -> bool` (`cpu_api::watch`) sets data watchpoints: ranges whose
  data loads or stores (not fetches, not MMR accesses) stop the core after the instruction, with
  `Breakpoint(pc)` at the next one, not executed; `take_watch_hit()` hands over the first such
  access (its pc, address, width, kind, the value, and a store's old value when the core holds
  that RAM). Configuration, not state; no `Hooks::mem` is involved (a hook cannot stop the core
  and `set_hooks` would replace the board's). `cpu-bf` implements it in the interpreter; the
  translator runs its interpreter while any is set; `rom::RomCore` forwards it.
  `set_strict(Strict) -> bool` turns on behaviours of the silicon the core otherwise forgives
  (`cpu_api::Strict`, the board's `[strict]` table, [board.md](board.md) "Strict behaviours"),
  each off by default. Configuration, not state: kept across `reset`, in no snapshot. Both
  `cpu-bf` tiers implement it; `rom::RomCore` forwards it.

## `Bus`

```rust
pub trait Bus {
    fn read(&mut self, addr: u32, width: Width) -> Result<u64, BusFault>;
    fn write(&mut self, addr: u32, width: Width, value: u64) -> Result<(), BusFault>;
    fn fetch(&mut self, addr: u32, width: Width) -> Result<u64, BusFault>;
    fn poll_irq(&mut self) -> Option<IrqLines>;
    fn elapse(&mut self, cycles: u64) {} // default: nothing
    fn yield_requested(&mut self) -> bool { false } // default: never
}
```

- `elapse`: the core's progress inside its current `run`, as cycles since the run
  began or since the last call. A core calls it before every access that may reach a device, with
  the cycles (instructions on the one-per-instruction tiers) completed before the accessing
  instruction, and once more before `run` returns with the rest. `SystemBus` adds it to the turn
  `Machine` opened with `begin_turn(quantum start, core hz, core cycles)`; `DeviceCtx::now_ns` and
  `schedule` then see the core's own clock (its cycles at turn start plus that progress, rounded
  down to ns, never before the quantum's start). A bus outside a `Machine` turn (a board that
  drives a `SystemBus` itself) ignores it and keeps the timeline's time.
- `yield_requested`: true when an event is due before the end `Machine` planned for a
  solo run (`Machine::set_solo_ns`: one running core, run for up to a coarse quantum inside the
  OS board's fine window). A core checks it after each instruction that made an MMR access and
  returns `Exit::Budget` early; the quantum then ends at the core's time.

- Widths 1, 2, 4, 8; values little-endian, masked to the width.
- `SystemBus` resolves an address through the `MemoryMap` (`bus::memmap`, with every size and its
  source): RAM and ROM are served from buffers (ROM writes fault `ReadOnly`); the system
  (`0x20000000`) and core (`0x1fc00000`) MMR spaces dispatch by address to the device that claimed
  the range, else to the **backing store** (a register reads back what was last
  written, initially 0 or `mmr_init`, with `read_or`/`read_and` masks), or fault if the policy is
  `UnmappedMmr::Fault`, or, under `UnmappedMmr::BusError` (system MMR space only), complete with
  nothing stored and notify a device (the SEC's hardware-error source); `Window` regions (the SPI2 flash window) go to the claiming device or
  fault. MMR accesses must be aligned to their width (PRM) and may not cross a region; `fetch`
  from MMR space faults. Holes fault `Unmapped`.
- `poll_irq` returns `Some` only when a device changed a line since the last poll: `level` (the
  sixteen lines now) and `rose` (lines that went up since the last poll, so a pulse shorter than
  the core's polling still latches).
- The MMR hook on the bus (`set_mmr_hook`) sees every MMR read (after the device produced the
  value) and write (before the device acts), and every `DeviceCtx::log` line, in order; the
  `trace` crate's writer turns them into `mmr.log`.
- `drain_ram_writes(&mut dyn FnMut(addr, bytes))` (default: nothing) hands a core that keeps its
  own RAM the writes made through the bus since the last call; see the next section.
- `steady_begin() -> bool`, `steady_end() -> Option<u32>`, `steady_replay(first, count)`
  ([wait-loops.md](wait-loops.md); defaults: `false`, `None`, nothing): the steady-loop record. Between
  begin and end the bus notes every MMR read the core makes and whether each was *stable*
  (unclaimed and served by the backing store, or claimed by a device whose `steady_read` declares
  the register and whose read used no `DeviceCtx` method that acts or reads the time); any other
  access reaching the bus (a write, a window region, an untraced access, a model line) spoils it.
  `steady_end` answers `Some(reads)` only for a record of stable reads. `steady_replay` accounts
  recorded reads again for the trace hook and the backing-store audit, not for the devices.
  `SystemBus` implements them (`bus/src/steady.rs`); `EMU_XY_WAITLOOPS_VERIFY=1` makes it check
  every declared read against the device's snapshot.
- `mmr_word(elapsed, addr, store) -> Result<MmrWord, BusFault>`: a load or store of an aligned MMR
  word with what a core does around it (`elapse` before, `poll_irq` after). The default makes these
  calls; `SystemBus` does them at once, with what its claims and tables say of the register kept
  from the last access (`SystemBus::reg_info`, a cache emptied when one of them changes).
- `reads_ahead(addr) -> bool` (default `false`): "A core that runs ahead", below.
- Notifications (`DeviceCtx::notify`) are delivered depth-first: a notification posted while one
  is being delivered is delivered before the rest of the queue, the order nested calls would log
  things in (a DMA completion's handlers before its interrupt line).

### RAM written behind the core's back

`SystemBus` keeps one record of the RAM written through it: every non-empty RAM write by a
device (`DeviceCtx::ram_write`, DMA), by `Bus::write`/`write_untraced` (a functional model on the
bus, a scripted core) as `[start, end)`, in order; a range that overlaps or touches the last
entry is merged into it (the consumers see the union either way, as ranges or as the
bus's bytes at drain time). `load` (images), `mirror_store` (the core's own store, mirrored),
`restore` and `Bus::write_checked` do not add to it. `Bus::write_plain_run` (a functional
model's bulk store, `docs/rom.md` "Bulk memory") adds what the writes it stands for would have:
its first write's range, then the rest, which touches it. `write_checked` is the store of a core that
has already checked it against the code it caches: cpu-bf's stores that the translator's store
barrier (`code_written`) follows use it, those of compiled code (`h_store`) and of natively
compiled instructions run in the interpreted tier (`run_tier0`); the core's other stores (the slow
path, `interp_step`, the interpreter) use `write` and are recorded, since nothing else invalidates
for them. Unrecorded or not, the bytes land in
the bus's RAM, where devices (DMA descriptors, transmit buffers) read them. Each core of
`bus::Machine` has its own `SystemBus` and its own RAM, so a core's stores have no other
consumer. On a bus whose core keeps RAM of its own, `write_checked` is `write` (recorded). The record has exactly one
consumer, chosen when the bus is built (`SystemBus::set_ram_write_log`):

| core | `set_ram_write_log` | drained by | the core gets |
|---|---|---|---|
| executes from the bus's buffers (interpreter, translator) | `false` (default) | `SystemBus::invalidate_ram_writes(&mut dyn Cpu)` | `Cpu::invalidate(start, end)` per entry |
| keeps RAM of its own (`Cpu::own_ram`) | `true` | `Bus::drain_ram_writes(sink)`, called by the core | `sink(start, bytes)`, the bus's copy of the range at drain time |

The other drain hands over nothing, so no entry reaches a core twice or is lost to the wrong
consumer. `bus::Machine` calls `invalidate_ram_writes` for each core after each quantum's events;
`board::slave` does the same after firing the slave's events; a board that drives a `SystemBus`
by itself must too: the master board (`Board::run`) does before each `Cpu::run` when the core
has no RAM of its own (cpu-bf); a core with RAM of its own takes the record through `drain_ram_writes`. A core with its own RAM drains at run entry and before the instruction after
any MMR access, applies the bytes and evicts the code they overlap ([board.md](board.md), "RAM a
core keeps itself"). The record is in the bus snapshot (it can be non-empty there: a `Breakpoint` ends a
quantum before its events, a device writes RAM inside an MMR access) and `restore` replaces it;
the consumer choice is configuration, like the devices, and is not. `rom::RomModel` keeps its own
list of the boot kernel's writes, which `rom::RomCore` hands to `invalidate` ([rom.md](rom.md)).

### Host pointers into RAM (`Bus::ram_windows`)

A bus may offer a core `RamWindow`s (`cpu_api::RamWindow`: guest base, length, host pointer,
writable): address ranges where `read` is nothing but the bytes, and, if writable,
`write_checked` is nothing but the bytes. The core reads or writes the bytes through the pointer
in place of those two calls, and keeps every other part of the access (timing, CPLB checks, the
MMR path, the store barrier, hooks). `SystemBus` offers its RAM regions writable and its ROM
read-only, and nothing on a bus whose core keeps RAM of its own (there `write_checked` records).
The default offers nothing; a forwarding bus offers what it forwards only where it adds nothing to
those two calls (`board::runner::BoardBus` drops windows meeting `0x4000_0000..0x4400_0000`,
whose reads it reports to the quantum policy).

The rules that make the pointers sound:

- **Lifetime.** A core asks at the start of each `Cpu::run` and forgets the windows before the
  run returns (`cpu-bf`: `interp::ram::RamView`, filled and cleared by `Interp::run` and
  `Translator::run_translated`). A pointer is never used after the `&mut dyn Bus` it came from has
  been given back, so it cannot outlive the buffer or see a moved one.
  The translator's page-flag map (`translate/map.rs`) keeps, across runs, one byte per
  1 KiB page saying a load or store there may go straight to `arena + addr`, but uses it only in
  a run whose window set (bases, lengths, pointers, writability) equals the one it was set under:
  `RamView` bumps a generation whenever a run's windows differ from the last run's, and the
  dispatcher empties the map on a new generation before entering translated code. A bit is set
  only for a page inside a window whose pointer is `arena + base`, so every host address
  translated code forms is one the current run's windows give, inside a window.
- **Provenance.** `SystemBus` keeps each region's bytes in a `bus::ram::RamBuf`: one allocation,
  made by `Box::into_raw` and freed only in `Drop`, never resized or moved (`load`, `mirror_store`
  and `restore` copy into it). The window pointer is that raw base, not derived from a reference,
  and every `&[u8]`/`&mut [u8]` the bus makes is derived from it too and lives only inside one bus
  method (or borrows the bus, `memory`). Under the Stacked and Tree Borrows models a pointer with
  the root's provenance stays valid across such transient references, so the core's later access
  through the pointer is defined (`bus` test `a_kept_base_pointer_survives_the_owners_references`,
  `cargo +nightly miri test -p bus ram::`).
- **No overlap with a reference.** The core uses a pointer only between bus calls, never while a
  bus method (which may hold a reference to the bytes) is running; cores are single-threaded and
  each `SystemBus` has one core, so no other thread touches the bytes.
- **What stays the same.** A window load is the value `read` would return; a window store is what
  `write_checked` would do (the bytes, unrecorded), so the record above, the store barrier, DMA
  (which reads the same bytes between and inside quanta through the bus) and snapshots (which copy
  the same bytes) see what they saw before.

## `Device`

```rust
pub trait Device {
    fn name(&self) -> &str;
    fn claims(&self) -> Vec<Range>;
    fn reset(&mut self, ctx: &mut DeviceCtx<'_>) {}
    fn read(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, width: Width) -> MmrRead;   // Value(v) | Backing
    fn write(&mut self, ctx: &mut DeviceCtx<'_>, addr: u32, width: Width, value: u64) -> MmrWrite; // Handled | Backing
    fn event(&mut self, ctx: &mut DeviceCtx<'_>, token: u64) {}
    fn notify(&mut self, ctx: &mut DeviceCtx<'_>, from: DeviceId, token: u64) {}
    fn snapshot(&self, w: &mut dyn Write) -> io::Result<()>;
    fn restore(&mut self, r: &mut dyn Read) -> io::Result<()>;
}
```

- Registration: `SystemBus::add_device(Box<dyn Device>) -> DeviceId`; claims are checked against
  the map (inside one MMR or window region) and against each other (no overlap). The id is the
  registration index and names the device in snapshots.
- `steady_read(addr, width) -> bool` (default `false`): the device declares that a read of
  this register changes no state (its own, state shared with other devices, the bus's), reads no
  time and returns a value only a write or an event of the device can change, so a core may skip
  repeating it inside one run. Each opt-in cites the HRM section that makes the read free of side
  effects ([wait-loops.md](wait-loops.md) has the table). The `DeviceCtx` methods that act or read the time
  bump a counter the bus checks around such a read.
- `MmrRead::Backing` / `MmrWrite::Backing`: "I do not model this register's value": the bus
  serves or stores it in the backing store, so a device models only the registers with side
  effects and the rest read back as written. `DeviceCtx::backing_u32` reads another register's
  stored value (for a configuration register another register's behaviour depends on).

### What a device may do inside a callback (`DeviceCtx`)

| May | How |
| --- | --- |
| read the clock | `now_ns()` (the quantum's time plus the running core's progress) |
| schedule and cancel its own events | `schedule(delay_ns, token)`, `schedule_at(due, token)`, `cancel(handle)`; events fire by (due, registration order) |
| drive its core's interrupt lines | `set_irq(line, asserted)`; a pulse is set then clear; the rising edge is kept until the core polls |
| talk to another device on the same bus | `notify(to, token)`, delivered after the current callback returns, in posting order, through the target's `notify` |
| move data to and from RAM (DMA) | `ram_read`, `ram_write` on RAM/ROM regions; not through MMR space, not across regions. `ram_read_row`, `ram_write_row`: a row of elements a step apart, the same as one call each (an element that cannot be read gives zeros, one that cannot be written is dropped), in one step where nothing watches the single calls |
| write to the trace | `log(line)`, a model line of `mmr.log` ([trace_formats.md](trace_formats.md)) |
| read or write the backing store | `backing_u32`, `set_backing_u32` |

| May not | Why |
| --- | --- |
| hold a reference to the bus, the timeline, the core or another device | the bus owns them; the context is the only door, and it is gone when the callback returns |
| call another device's methods directly | ordering would depend on call nesting; use `notify` |
| read host time, randomness, the environment, thread state | determinism ([CONTRIBUTING.md](../CONTRIBUTING.md)) |
| block, sleep, spin on another device | single-threaded; a wait is an event |
| perform an MMR access through the bus (recursion) | not reachable from the context; a device that needs another device's register value reads the backing store or is told by a notification |
| write RAM that is the core's instruction stream without saying so | it may (DMA to L1 instruction SRAM is real), but the core's translator must be told: the board wires a `mem` hook or an invalidation callback; documented here so device authors flag such writes with `// observed:` or an HRM reference |
| change its claims after registration | claims are read once |
| snapshot lossily | `restore` after `snapshot` must reproduce every future event; a pending `EventHandle` goes into the snapshot (`EventHandle::write_to`) |

Provenance ([CONTRIBUTING.md](../CONTRIBUTING.md)): the module's doc comment cites the HRM/PRM section;
behaviour observed on the device carries `// observed:`; no register sequence from TE's images
is embedded.

## Time and the machine (`bus::Machine`)

- One `Timeline` (ns) for the machine; each core has a clock (Hz) and a cycle count that is the
  machine's time base for it (`core_cycles`), separate from the guest's `CYCLES`.
- A quantum (`Machine::new(quantum_ns)`): every running core runs to the quantum's end at its own
  clock (`ns_to_cycles_ceil`), in core order; then the clock moves to the end and every event due
  fires in (time, registration) order; idle cores' cycle counts follow the clock through
  `advance_idle`. The quantum is also cut at the next event's due time, so no event fires late.
- `IDLE` ends a core's quantum early (`Exit::Idle`); the core is idle until a device changes its
  lines (`irq_dirty`); if every core is idle or halted, time skips to the next event
  (`Progress::TimeSkipped`); with no event pending the machine is `Stuck`. A `Breakpoint` ends the
  quantum at once.
- Devices see the timeline only while their bus's core runs or their event fires; the machine
  lends it to the bus (`with_bus`) so a device never holds it.
- Snapshot (`Machine::snapshot`) covers the timeline, each core's clock, cycles and state, each
  bus (RAM contents, ROM as a checksum that must match on restore, backing store and masks,
  interrupt lines, the device snapshots) and each CPU. `restore` into a machine built the same
  way is the identity on the next snapshot; the determinism tests check it.

### Turns run together

While one core waits in the boot ROM for the other one's bytes, every fine quantum is a turn of
the running core and an empty turn of the waiting one, and entering and leaving the running core
costs far more than its 20 cycles. `Machine::set_turns(n)` lets a quantum run up to `n` more with
it. The guest cannot tell: the turns are the same turns, with the same ends.

- The machine joins quanta when all running cores but the first are parked (`Cpu::parked`: a turn
  only passes time until another core acts on what it waits for; `rom::RomCore` says so while its
  kernel waits and the link is empty), a quantum is a whole number of each core's cycles, and
  none but the first has DMA traffic to be told of. The run stops short of the next due event and
  of the next change of the DDR streams' rate.
- The first core runs them in one `Cpu::run_turns(bus, budget, &mut Turns)`. `Turns` holds the
  cycles from one turn's end to the next one's, how many may follow, and where the running one
  ends. At each end the core applies the turn-end rule as in a single turn, asks
  `Bus::turns_over`, and begins the next turn that has a cycle left, doing what the machine does
  before a turn (`note_ddr_dma` with no bytes) and what a run does at its start (the interrupt
  lines). The default runs one turn. The timed translator goes on in its dispatcher, and pinned
  code without leaving ([translator.md](translator.md), "Turns in pinned code").
- `Bus::turns_over` is true from the first access on that did something acted on between turns:
  an event scheduled, bytes moved by DMA, a DDR stream begun, RAM written behind the core's back,
  or the board's mark changed (`Machine::set_turn_mark`: a number that changes with whatever the
  board looks at between quanta; the OS board's holds the bridge's changes, a burst pending and a
  reset asked for). The access's own turn is then the last of the run. The answer stands to the
  end of the run, and a core that enters code which cannot ask must ask before it does.
- `Turns::from_stop` is for a machine whose clock goes on from where a turn stopped, not from its
  end: each turn then ends `step` cycles after that place, and `left` counts cycles. Where such a
  run would end, the core asks `Bus::next_run`: a machine that can do there what it does between
  two runs does it, puts the next run into the `Turns` and answers true, and the core goes on
  without being left. No board of this crate's machine uses either.
- The waiting cores' turns up to there are passed at once (`Cpu::skip_parked`), and the quantum the
  run ended in goes on as an ordinary one: their turns in it, the clock, the events.
- The caller allows none (`0`, the default) that it would do something between: the OS board gives
  a number only inside a fine window whose end does not move (`QuantumPolicy::steady_quanta`),
  up to the run's limit, and none while a hook, a report, a profile, the cache checker or a log
  looks at each quantum. A step, a breakpoint's resumed quantum and a solo quantum are never
  joined. `EMU_XY_TURNS=off` turns it off, and the runs ahead below, for comparisons.

Tests: `bus/tests/join_turns.rs` (random programs and each kind of access, together against one by
one), `cpu-bf/tests/run_turns.rs` (the timed translator and the ROM core, snapshots compared), the
board's `steady_quanta...` and `quanta_run_together...`.

### A core that runs ahead

With both cores at work no quanta can be run together, and most of a fine window is then the entry
and exit of 20-cycle turns in which a core does nothing but compute in its own RAM. Before a fine
quantum the board may let the cores run ahead of the machine's time (`Machine::run_ahead(until,
same, closed)`): each up to the first thing that reaches outside it. The guest cannot tell: nothing
outside a core sees what it does in its RAM, and what it does next is done in the turn that comes to
that place, as without.

- `Cpu::run_ahead(bus, cycles, overrun, turns)` runs within the core and its RAM. It stops before
  the first instruction that may reach anything else (a store to a device, a read the bus does not
  allow, a service of the boot ROM), with nothing of the instruction done or charged; the next
  `Cpu::run` goes on from there. `Cpu::leads()` says whether a core can now: not with a debugger's
  trap, a hook on instructions or a data watchpoint. No core runs ahead beside one that cannot.
- How far is safe: no further than the next due event, less three quanta. Up to there only another
  core's access can act on this one. So a core runs up to the time that the other running cores have
  come to without doing anything (they may be ahead themselves), or, if `closed` says that no access
  of another core can reach it before the next due event, on alone. The OS board works that out
  from the bridge (`OsBoard::is_closed`): the wires' edges masked in the core's PINT, no flow
  control that a wire would release, no burst to or from its SPI. A core closes and opens itself by
  its own device accesses only, and it stops before those.
- `Bus::reads_ahead(addr)` allows a read of an MMR ahead of time to a core that was given its turns
  (below): a register no device claims, or one whose read is steady (`Device::steady_read`). A core
  that runs on alone stops before every access: another core's access can change a pin by then, and
  whether the read ends its turn is not known. A device reached without that leave is a panic.
- The turns are still the schedule: where each ends decides when the next access is made. The core
  passes many turns' ends in one run and reports them (`cpu_api::Ahead`): the last stop point of the
  turn-end rule (a turn whose budget ends there or before is over), and the places after it where
  only a turn at its cap ends (`Ahead::cuts`): a block's end that is no stop point.
  `Machine::quantum` compares each turn's budget with them: the turn is over there, or it is the
  one that goes on from where the core stands. Where the turns up to the limit are known (no other
  core did anything) they are given to the core and it ends them itself; that is only up to
  `same`, the end of the fine window, because the quantum changes there without any access.
- While every running core is ahead or parked, quanta pass with nothing run (`turns_room`).
- A run that ends by its own condition (`until` of `OsBoard::run`) goes on, with no new run ahead,
  to the first quantum end at which no core is ahead; one that ends at a time ends there: no core
  runs ahead of it. A snapshot is taken at such an end.

Two limits. If one core halts or stops at a fault for good, the run is over, and the other core may
be found up to a run ahead later than it would be. If the master asks for a reset of the chip
(`RCU0_CTL.SYSRST`), RAM that the reset keeps may hold what the slave did ahead, at most up to the
next due event. `EMU_XY_TURNS=off` turns runs ahead off with the joined turns, and both are then as
the turns have them.

Tests: `bus/tests/run_ahead.rs` (random programs and each kind of access, ahead against in turns),
`cpu-bf/tests/run_ahead.rs` (random code on the timed translator, with interrupts and RAM written by
events), the board's `a_core_is_closed_when_nothing_of_the_bridge_reaches_it`.

## Determinism rules, all layers

1. Every order is derived from the inputs: events by (due, sequence), cores by index, devices by
   registration, notifications by posting order. No `HashMap` iteration in anything that
   produces output or orders work (`BTreeMap` throughout).
2. No wall-clock, no randomness, no uninitialised memory (buffers are zeroed), no thread
   scheduling. The front end is the only place real time enters, as timestamped input events.
3. Hooks observe and do not change state; a run with and without hooks is the same run.
4. Snapshots are complete: whatever can change future behaviour is in them, including pending
   event handles and pulsed interrupt edges not yet polled.
5. A fixed quantum is part of a scenario's configuration: changing it may change inter-core
   ordering and so the trace; tests that need exact ordering set a one-instruction or
   one-nanosecond quantum.
