# GDB stub (`crates/gdb`)

A GDB remote serial protocol stub over the `cpu_api::Cpu` trait. Symbol-less, all-stop, one
GDB thread per core.

## Pieces

| Module | What |
|---|---|
| `packet` | `$data#cs` framing, modulo-256 checksum, `+`/`-`, the 0x03 interrupt byte, `}` escapes |
| `transport` | `Transport` (`try_read`, `read`, `write`, `wait` with a timeout); `pipe()` gives an in-memory pair for tests; `TcpTransport` behind the `tcp` feature |
| `target` | `Target`: threads, `cpu`/`cpu_mut`, untraced memory access, `step` (one instruction on one core), `resume` (one slice of everything); with defaults: `set_breakpoints` and `set_watches` (arm every core), `take_watch_hit`, `idle_every`/`idle` (work while the stub waits for its client). `CoreTarget { cpu, bus }` is one core on a bus; `MachineTarget` is every core of a `bus::Machine` |
| `regs` | Register numbering (the full layout and GNU GDB's own) and the XML target descriptions |
| `stub` | `Stub::serve(&mut dyn Target, &mut dyn Transport) -> Session` |

`serve` processes input until the transport has no more (`Session::InputEnd`), the client
detaches (`Detached`) or kills (`Killed`), or the target ends it (`Closed`: its `idle` said
no; breakpoints and watchpoints are removed as at `D`). Running the target happens inside it;
between slices it polls the transport for the interrupt byte. A target whose `idle_every` is
`Some(d)` is waited for with `Transport::wait(d)` and its `idle` called between waits (the
window's GDB server, [frontend.md](frontend.md), "GDB in the window"); otherwise the stub blocks in
`read`. `TcpTransport::try_read` on a closed connection is an `UnexpectedEof` error, so a
continue for a client that went away ends instead of running on.

## Packets

| Packet | Reply |
|---|---|
| `qSupported` | `PacketSize=1000;qXfer:features:read+;QStartNoAckMode+;swbreak+;hwbreak+;vContSupported+`, and `;ReverseContinue+;ReverseStep+` where the target runs backward (`Target::reverses`: the window with `--rewind`) |
| `QStartNoAckMode` | `OK`, then no more `+`/`-` |
| `qXfer:features:read:target.xml:off,len` | `m`/`l` chunks of the description |
| `?` | the last stop reply (`T05thread:1;` before any) |
| `g` / `G` | all registers / set all |
| `p n` / `P n=v` | one register |
| `m a,l` / `M a,l:data` | memory through the core's bus, untraced; widest aligned accesses; a short read stops at the first fault; `M` calls `Cpu::invalidate` on every core |
| `Z0`/`z0`, `Z1`/`z1` | breakpoints (below) |
| `Z2`/`z2`, `Z3`/`z3`, `Z4`/`z4` | write, read and access watchpoints (below); the empty reply where the cores take none |
| `c`, `C`, `s`, `S`, `vCont?`, `vCont;…` | resume (below) |
| `H g/c`, `T`, `qfThreadInfo`, `qsThreadInfo`, `qC`, `qThreadExtraInfo`, `qAttached` | threads: core *n* is thread *n*+1 |
| `D`, `k`, `vKill` | remove breakpoints and watchpoints, disarm traps, end the session (the target is left as it is) |
| `bc`, `bs` | reverse continue and reverse step (GDB's `reverse-continue`, `reverse-stepi`): `Target::reverse_continue` and `Target::reverse_step`; the stop reply where the target went back to ("Reverse execution" below), `T05thread:N;replaylog:begin;` when its history goes back no further (it stays where it was); the empty reply on a target that does not run backward (the default) |

Stop replies: `T05thread:N;` for a step, a stop or a halt (`swbreak:;`/`hwbreak:;` added for a
breakpoint, `watch:ADDR;`/`rwatch:ADDR;`/`awatch:ADDR;` for a watchpoint), `T02` for the interrupt byte, `T04` for an illegal-instruction fault, `T0a` for a
misaligned access, `T0b` for other faults, `T06` for a double fault. The stopped thread
becomes the current one.

## Registers

Every field of `cpu_api::Regs` in declaration order, numbered from 0: `r0`–`r7`, `p0`–`p5`,
`sp`, `fp`, `usp`, `i0`–`i3`, `m0`–`m3`, `l0`–`l3`, `b0`–`b3`, `a0`, `a1`, `astat`, `lc0`,
`lc1`, `lt0`, `lt1`, `lb0`, `lb1`, `rets`, `reti`, `retx`, `retn`, `rete`, `seqstat`,
`syscfg`, `cycles`, `cycles2`, `ipend`, `ilat`, `imask`, `pc` (55, `pc` = 0x36). All 32-bit
little-endian except `a0`/`a1`, the PRM's 40-bit accumulators, offered as 64-bit registers
whose writes keep the low 40 bits. The description names the architecture `bfin` and the
feature `org.emu-xy.bfin.core`.

That is the full layout, for a scripted client or a debugger that reads the description.

**GNU GDB has its own.** Its `bfin` architecture (seen in 18.1) reads no register description: it
has 54 fixed registers, numbered its own way, warns "Target-supplied registers are not supported
by the current architecture" about any in a description, and drops the connection when the `g`
reply is not their 216 bytes. So a client whose `qSupported` announces `qRelocInsn+`, which GNU
GDB always does, gets that layout (`regs::Layout::Gnu`) in `g`, `G`, `p` and `P`, and a
description that names the architecture only; any other client gets the full one. The numbers, as
`maintenance print remote-registers` lists them: `r0`-`r7`, `p0`-`p5`, `sp`, `fp`, `i0`-`i3`,
`m0`-`m3`, `b0`-`b3`, `l0`-`l3`, `a0x`, `a0w`, `a1x`, `a1w`, `astat`, `rets`, `lc0`, `lt0`, `lb0`,
`lc1`, `lt1`, `lb1`, `cycles`, `cycles2`, `usp`, `seqstat`, `syscfg`, `reti`, `retx`, `retn`,
`rete`, `pc` (53). An accumulator is two registers: `a0w` its low word, `a0x` its top 8 bits,
read sign-extended. GDB has no `ipend`, `ilat` or `imask`; the window's panel shows them.

## Breakpoints and resuming

Breakpoints never patch memory, so `m` shows the program's bytes. The stub enforces them
with the core's trap slots (`Cpu::set_traps`): at every `Z`/`z` it
puts the exact set of breakpoint addresses in `TrapSlot::Debug` on every core, and leaves the
set armed across stops. The other slots are not the stub's: the ROM model holds the ROM
window in `TrapSlot::Rom` ([rom.md](rom.md)) and the machine's stepping quantum uses
`TrapSlot::Step`; the core traps on the union, and a trap the stub does not own is reported
as a plain `T05`. A core sitting on a breakpoint has not executed it yet: to leave it, the
stub lifts that one address from the core's slot for one step and puts it back (on a
`MachineTarget`, every core sitting on a breakpoint has its address lifted for the step,
since the other cores take their turns meanwhile). `D` and `k` empty the slot. `Z1` is
limited to six addresses, the Blackfin+ watchpoint unit's WPIA[5:0] (PRM ch. 9, "Watchpoint
Unit", p. 9-1); `Z0` is unlimited. If a core answers `false` to `set_traps`, a continue
becomes single steps of every core in turn with the PC compared before each (slow, but on a
`MachineTarget` each step goes through the quantum loop, so time and events advance).

A breakpoint on a ROM entry (`break *0x0400xxxx`, the boot ROM's functional model, [rom.md](rom.md))
is reported once by the ROM model, which sees the address in the core's `Debug` slot; the next
step or continue services the call, so a step from there stops at the caller's return address.

- `s`: one instruction on the `Hc` thread (else the `Hg` thread). A `CoreTarget` runs the core
  with `Budget::ONE_INSTRUCTION`. A `MachineTarget` runs `Machine::run_quantum_stepping`,
  which is the plain quantum with the stepped core cut to one instruction and the quantum
  suspended right after it; the other cores take their turns and due events fire in the
  order a plain run has them (GDB's `scheduler-locking off`). A step never ends inside the
  ROM window unless a breakpoint is there: a step over a `CALL` into the ROM stops after
  the call.
- `c`: every core. A `CoreTarget` runs slices of 100,000 instructions; a `MachineTarget` runs
  whole quanta (`Machine::run_quantum`, devices and events as in a normal run). A trap
  suspends the quantum at the trapped core; the next step or continue resumes it there, so a
  session with breakpoints and steps leaves the schedule exactly as a run without one
  (`crates/board/tests/gdb_os.rs`). A core that halts or faults stops everything and is
  reported once.
- `vCont`: a step action for one thread steps that thread; otherwise any continue action
  continues all.

## Watchpoints

`Z2` (write), `Z3` (read) and `Z4` (access), `Ztype,addr,kind` with `kind` the length in
bytes (GDB manual, Appendix "Remote Serial Protocol", "Packets": the `z type,addr,kind`
entries), are every core's data watchpoints (`Cpu::set_watches`, `cpu_api::watch`; the
stub's `Target::set_watches`): after an instruction whose data load or store touched a watched
range (any byte; not an instruction fetch, not an MMR access, not DMA) the core stops before
the next instruction, which it has not executed (`Exit::Breakpoint` at its address, the quantum
suspended at that core's turn on a `MachineTarget`), and keeps the access. The stub then
answers `T05thread:N;watch:ADDR;` for a `Z2`, `rwatch:` for a `Z3`, `awatch:` for a `Z4`
(GDB manual, "Stop Reply Packets": the field names a watchpoint hit and carries the data
address in hex); ADDR is the first watched byte the access touched (a word store straddling a
watched halfword reports the halfword's address, which is inside the range GDB set). A store
that both a `Z2` and a `Z4` cover is the `Z2`'s, a load the `Z3`'s before the `Z4`'s. The
access is checked after every step and continue, including the step a continue makes off a
breakpoint. At most 16 (`stub::WATCHPOINTS`; `E28` beyond), as many as the window's debugger
gives a core: the Blackfin+'s own watchpoint unit has two data watchpoint registers, WPDA[1:0]
(PRM ch. 9, "Watchpoint Unit", p. 9-1), but these watches are the emulated core's, not the
unit's. A target whose cores take none (`Cpu::set_watches` answers false) gets the empty reply,
so GDB falls back to its own watchpoints (single steps). `D` and `k` remove them. While any
is set a translating core runs in its interpreter ([frontend.md](frontend.md), "The debugger").
Tests: `crates/gdb/tests/watch.rs` (write, read and access on `gdb_walk`'s store and load, the
reported address, a step over a watched store, a continue off a breakpoint over one, the limit,
a core without watchpoints, both cores of a machine).

## Reverse execution

A target that runs backward (the window's, with `--rewind`: [frontend.md](frontend.md), "Rewind")
answers `bc` and `bs`. What GDB expects of them:

- **`bs`** puts the thread back to where it was about to execute its last instruction, as a
  breakpoint on that instruction stops. GDB uses it for `reverse-stepi`, and between two `bc`: to
  leave a breakpoint whose condition did not hold it removes the breakpoint, sends `bs`, puts it
  back and sends `bc`. The other core must not go back further than that one instruction, or
  its hits in between would be missed.
- **`bc`** to a breakpoint stops as going forward does, before the instruction.
- **`bc`** to a watchpoint goes back over the access: it stops before the instruction that made it,
  with the memory as it was, and an access the core has just made (the guest standing at its
  forward stop) counts. GDB compares the watched value with the one it saw last and runs on when
  they are equal, so a stop after the store, where a forward run stops, would hide the store.
- At the beginning of the history the guest stays where it is (`replaylog:begin`; GDB: "Reached
  end of recorded history; stopping. Backward execution from here not possible."). It does not
  move to the oldest point.

## Running it against a real GDB

Checked with GNU GDB 18.1 as Homebrew builds it (`gdb`; every architecture is in it, `bfin`
included). From the window:

```sh
emu-xy-gui --board BOARD.toml --gdb 2331 --rewind
gdb firmware.elf
```

and in GDB:

```
set architecture bfin
target remote :2331
info threads
break some_function
continue
reverse-stepi
reverse-continue
watch some_variable
continue
reverse-continue
thread 2
reverse-stepi
detach
```

`set architecture bfin` is not needed with a Blackfin ELF file. Without one, `break *0x...`,
`x/8i $pc`, `stepi`, `reverse-stepi` and `reverse-continue` work all the same. The window's GDB
server is described in [frontend.md](frontend.md), "GDB in the window". Elsewhere, build with
`--features tcp`, then in the program that owns the target:

```rust
let mut io = gdb::transport::TcpTransport::accept_one("127.0.0.1:2331")?;
let session = gdb::Stub::new().serve(&mut target, &mut io)?;
```

**Verified** by `crates/frontend/tests/gdb_real.rs`, which runs that GDB in batch mode against the
window's server, with no window: attaching, `info registers`, `x`, writing registers and
memory, `info threads` and both threads, `break`, `tbreak`, `hbreak`, conditional and
thread-specific breakpoints, `watch`, `rwatch`, `awatch`, `stepi`, `continue`, `backtrace`,
`finish`, Ctrl+C, `detach`; and backward `reverse-stepi` (300 steps on each core through the same
states), `reverse-continue` to breakpoints (30 hits of both cores, conditional ones, ones set
after the run) and to watchpoints, `reverse-step`, `reverse-finish`. The states are compared with
a run without GDB. On the OS board: steps on each core and back, a breakpoint's hits and back. Reverse steps
on the OS board later in its run (0.3 s on the master core, 1.5 s to 7.4 s on both, busy and idle) were checked by hand
against forward steps, registers and clocks equal. The
test skips, saying so, where there is no `gdb` with the `bfin` architecture (`$EMU_XY_GDB`
names another one). The packet sequences that found faults are scripted as well, for a machine
without GDB: `crates/gdb/tests/rsp.rs` (`gnu_gdb_gets_its_own_register_layout`) and
`crates/frontend/tests/debugger.rs` (the `gdb_` tests on the two-core guest).

**What GDB itself does not do well here:**

- `reverse-next` over a call can stop inside the function called, at its last line. Backward, GDB
  enters a function through its `RTS`, where the frame is gone already; the compiler's call-frame
  information does not cover that point, so GDB takes the frame for another one and does not
  recognise the call. `reverse-finish` from there, or `reverse-continue` to a breakpoint on the
  line wanted, goes on. `backtrace` between `UNLINK` and `RTS` leaves out the caller for the same
  reason.
- Each core has its own L1 at the same addresses, and GDB keeps one last value per watchpoint. A
  `watch` hit on one core that finds the value GDB saw last on the other is taken for no change
  and passed over, forward and backward. `awatch` reports every access.
- Back over a wake from `IDLE` (a step from a core asleep in `IDLE` ends in the interrupt
  handler), `reverse-stepi` stands before the `IDLE`, the core's last instruction, not where the
  core slept.

**What the emulator does not do here (yet):**

- Running backward needs a board that replays exactly: `[cpu] tier = "translator"` or
  `"interp"`. The timed tier, the window's default, does not repeat a run after a restore
  ([frontend.md](frontend.md), "Rewind"), so its reverse steps and `reverse-continue` can land in
  the wrong place. A reverse step checks that one step forward from where it would land comes
  back to where the core stands, and is refused otherwise (GDB: "Reached end of recorded
  history"; the window's log says why). On the OS board that happens around the slave's start-up,
  where even the untimed tier does not repeat a run after a restore.
- A forward `stepi` of a core that never runs (the slave before the OS starts it) does not
  return: the step waits for the core's next instruction, and the emulation with it.
- `load`, checkpoints of GDB's own (`checkpoint`) and `record` are not offered; the history is the
  window's `--rewind`.

The other tests use a scripted client over the in-memory pipe (`crates/gdb/tests/rsp.rs`). The TCP
test (`crates/gdb/tests/tcp.rs`, feature `tcp`) reports itself skipped where binding a local port
is refused.

## A session against the OS

`crates/board/tests/gdb_os.rs` builds the OS board twice from the same board file and runs both
to the same point; one then runs on with no stub, the other wraps its machine in
`MachineTarget::new(machine)` and serves a scripted session (breakpoints in L1, L2 and DDR code
hit by continues, memory and register reads at every stop, a step over a `CALL` into the ROM,
steps, `D`) before running on. The audio and the board's state must come out identical. The stub
is symbol-less, so the test takes its breakpoint addresses from `$GDB_OS_BP` or
`$OPXY_IMAGES/fixtures/gdb_bp.txt` (`l1=<hex> l2=<hex> ddr=<hex> rom=<hex>`); they are not in the
repository. Without the images it reports itself skipped.

## Open questions

- **Scheduler locking.** A step lets the other cores run (`scheduler-locking off`); a frozen
  machine would need `Machine::run_core` semantics and a schedule that differs from the run
  without GDB, so the stub does not offer it. `run_core` stays for tests.
