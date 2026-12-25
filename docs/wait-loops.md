# Exact wait-loop fast-forward

Guest code that waits by spinning costs the emulator as much per instruction as real work. The
translator skips whole trips of a loop that is provably in a steady state, with the result of
executing them: the same architectural state, guest time, device state, counters and reports.
Code: `crates/cpu-bf/src/waitloop.rs` (the shared types and the census),
`crates/cpu-bf/src/translate/wait.rs` (the dispatcher's side), the interpreter's record
(`Interp::wit`, `interp/mod.rs`), the bus's (`crates/bus/src/steady.rs`), the OS board's batched
entry marks (`Marks::entry_repeat`, `board/src/os.rs`). Tests: `crates/cpu-bf/tests/wait_loops.rs`,
the unit tests of `bus/src/steady.rs` and `board/src/os.rs` (`repeated_entries_...`).

## The rule

A **trip** runs from an instruction boundary, the **anchor** (a block start at a dispatch), back
to the same pc, at most `L_MAX` = 512 instructions later. It is **steady** when:

1. **The state key is equal** at both ends (`waitloop::Key`, `Interp::wl_key`): every register of
   `cpu_api::Regs` but `CYCLES2:CYCLES` and `ILAT` (so ASTAT, the loop registers, IMASK, IPEND,
   RETS, SYSCFG and through IPEND and SYSCFG the mode), the banked supervisor SP and which SP is
   live, the idle and stop flags, a registered undelivered exception, EMUDAT, the exclusive
   monitor and the CPLB registers (by their change epoch).
2. **No event was taken**: the dispatcher's per-instruction check found nothing pending at any of
   the trip's boundaries. (ILAT and the core's view of the lines change only when a device acts,
   which a steady trip does not make happen, so they are out of the key; the trip notes the
   IMASK/IPEND pairs at its boundaries instead, rule "Proofs kept across runs".)
3. **No MMR write** (core or system), **no model line** on the core's hook (`rti`, `raise n`).
4. **No lasting effect on what it reads**: every byte the trip reads before it writes it holds,
   after the trip's last store to it, the value the trip read. Bytes it writes before reading
   (a callee's frame, a local, a status word) may hold anything at the start: the trip does not
   depend on them, and its stores leave them the same at every trip's end. (Weaker than "every
   store writes the value already there" and as exact: a stack slot two callees write with
   different values in one trip, or one an interrupt handler scribbled on between two turns,
   does not stop the proof.)
5. **`CYCLES` neither read nor written**, and it advanced by the trip's length (counter on) or
   not at all (off).
6. **Every MMR read through the bus was stable** (`Bus::steady_begin`/`steady_end`): the bus
   served it from the backing store, or the claiming device declares the register's read steady
   (`Device::steady_read`, an opt-in that cites the HRM) and the read neither acted through its
   `DeviceCtx` nor read the time. Any other access reaching the bus (a write, a window region, an
   untraced access) spoils the record. Core-served MMR reads (CEC, CPLB registers) are functions
   of the core's state and are allowed.

The trip is witnessed on the interpreter, instruction by instruction through the dispatcher's own
per-instruction checks (`wl_step`, as a budget tail runs, with stores checked against translated
code as the interpreted tier's native instructions are): it is the run's real execution, not a
rehearsal. The interpreter notes every load and store, every fetch, every hook event, every
`CYCLES` use and the registers the instructions name (`waitloop::Recorder`); the bus notes every
MMR read. A witness stops as soon as an MMR write, a `CYCLES` use or a model line makes it
unprovable.

## Why the next trips are identical, and why a run can skip them

A trip is a deterministic function of the core state at its anchor, the memory bytes it reads
before writing them, the instructions it fetches, the device responses to its MMR reads and the
event state. A steady trip ends in the state it began in (1, 4), so the next trip, from the same
state, does the same; and so on, **until something outside the core changes. Inside one
`Cpu::run` nothing can**:

- Devices act only in their callbacks. Events fire between turns (`Machine::fire_due`), and inside
  a turn only the running core's own accesses reach its bus. A steady trip's accesses have no
  effect (3, 6), so no device changes, no event is scheduled or cancelled (the timeline is
  unchanged), no interrupt line moves (`poll_irq` finds nothing), no RAM is written behind the
  core (DMA is an effect), and the edge flag is not raised (a declared-steady read changes no
  shared state).
- `Bus::yield_requested` (solo runs, `Machine::set_solo_ns`; edge yields,
  `Machine::set_edge_signal`) depends on the planned end, the timeline's first due time and the
  edge flag: none moves inside the run, so it gives the answer it gave in the witness (false, or
  the run would have ended there) after every later MMR access.
- `raise`/`lower` and the board's own pokes happen between runs; a ROM-model service ends the
  inner run (`rom::RomCore` traps the ROM window), so no trip crosses one; each core has its own
  bus and RAM, and the other core does not run during this core's turn.
- The step controller, `insn`/`block` hooks and the zero-trip skip send `run` to the
  interpreter's loop; a `mem` hook, the flat test memory and the machine's stepping slot turn the
  fast-forward off, and so does a timing model except as "Under timing" below allows
  (`wl_enabled`).

So after a steady trip ending at instruction `n` of a run with soft budget `soft`, the dispatcher
skips `k = (soft - n - 1) / L` trips at once (`waitloop::trips`): `n`, `Interp::insns` and the
run's count advance by `kL`, `CYCLES` by `k` times the trip's advance, and the hooks see each
skipped trip's events again in order (the bus replays its recorded reads to the MMR hook and the
backing-store audit, `Bus::steady_replay`; the core replays core-served reads to its MMR hook and
calls to `func_entry`, or one `func_entry_repeat(entries, k)` when every event of the trip is an
entry and the hook is installed). **The turn-end rule is untouched**: after the skip `n < soft`,
so no point where the run could have ended (`n >= hard`, or `n >= soft` after a stop point) lies
inside the skipped trips, and the run goes on executing from the same instruction in the same
state, to the same end (`docs/translator.md`, "Budgets"). Device time stays right because the next
access reports the whole progress (`Bus::elapse` sums), and a skipped read reaches no device.

## Under timing

On the timed tier with the estimate (`[cpu] tier = "timed"`, the default build), on a host with
the pinned tier (Apple silicon), the fast-forward runs and stays exact: a run with it on is the run
with it off, to the cycle, the tick carry, `CYCLES` and every output (`wl_timed_ok`). It stays off
under the exact pricing (`timing-fetch`, `timing-data`: an access's price there depends on the
model's clocks and caches), in the census, on the Cranelift tier (which leaves the estimates out of
`CYCLES`), on other hosts, and while a debugger breakpoint or step is armed (blocks then run on
Cranelift). What changes:

- **The witness runs whole blocks on tier 0** (`run_tier0`), which charges a block as pinned code
  does: its static cost, the fetch estimate at its entry, each data estimate through the
  recent-line table, the exit cost by BPEN, and `CYCLES` with all of it. A block qualifies only
  when compiled in the pinned tier with every estimate through the table
  (`PinTier::estimates_exact`: an access that found no free register charges the miss price
  outright), with no pinned entry pending a decline, and with ASTAT such that the pinned entry
  would not decline (`wl_tier_ok`).
- **And only a block that observes no time** (`wl_quiet`). Tier 0 and pinned code agree on what a
  block costs, but not on the time an access in the middle of it reports to the bus (pinned code
  the budget before the instruction, tier 0 the count after its cost), nor on `CYCLES` read in
  the middle of a dispatch. So every access of the block must be placed, from the registers at
  its entry, in a RAM window (not an MMR, not the bus) where the CPLBs allow it (checked without
  the check's side effects), and the block reads no `CYCLES` and writes no SYSCFG. An address
  register written earlier in the block makes the access unknown, except SP and FP moved by
  pushes, pops, LINK and UNLINK, which are followed. Any other block ends the witness before it
  runs (cause `tier`), so what runs is the pinned tier's run.
- **Dispatches.** The witness runs each block as a dispatch of its own where the pinned tier
  chains them. The budget carries the run's tick carry (`docs/translator.md`, "One budget for
  cycles, ticks and instructions"), so where dispatches begin changes none of the budget's
  tests and no end of a run.
- **The trip's price** is its ticks, `16 (n - n0) + carry - carry0`. A trip is steady only if
  `CYCLES` advanced by the whole cycles the run's count did (CCEN on) or not at all, and every
  slot of the recent-line table it looked up holds at its end the line it held at the trip's
  first look there (cause `line-table`): then the next trip looks the same lines up in the same
  table, hits and misses alike, and costs the same ticks. Two lines taking turns in one slot
  qualify (every trip misses both); a slot taken by a handler between runs does not, and the
  trip that refills it is witnessed again at once, once a run.
- **The skip** charges `k` trips' ticks through `charge_ticks`, with
  `k = (16 (soft - n - 1) + 15 - carry) / ticks` (`waitloop::trips_timed`), the most that leave
  `n < soft`: the run's count, the carry and `CYCLES` advance as `k` executions would have
  advanced them (the carry's arithmetic is the same however the ticks are split).
- **A proof** is used again only while no block has been recompiled since it was made (the code
  epoch), no pinned entry is pending a decline, every table slot the trip looked up holds the
  line it held then, and the pricing it was made under is the one in force (proof checks failed,
  reason 6).
- **MMR polls are refused.** The model prices an MMR access by its pipeline state (the access
  stream, the order of MMR writes), not by a constant, and the access reports its time to the
  device; the witness gives such a block up before it runs (above), and an MMR access a witness
  meets anyway ends it (cause `priced`). `CYCLES` loops likewise.

Covered: RAM polls and loops over L1 and RAM-window memory, cacheable (priced by the table) or
not, through calls with stack frames, with BPEN either way. Not covered: status-register polls,
`CYCLES` deadline loops, and any loop with a block reaching an address the registers at the
block's entry do not give.

Measured (host cycles, `tools/cycles.py`, on and off the same run to the report and output
md5s): the factory bootloader's held menu, 10 s: the master skips 417 M of its 532 M
instructions, about 1 % fewer host cycles (its RAM poll costs little in pinned code; the slave's
main loop has blocks the witness may not run, through pointers formed inside the block and,
those aside, others, so it is not skipped); the factory boot to the
OS's screens, 3 s: the same within the noise; waffle-boot's held menu: its loops read `CYCLES` or
poll MMRs, nothing is skipped, and the witnesses cost nothing measurable.

## Proofs kept across runs

A witness costs some 30 to 100 translated trips (the interpreter's per-instruction cost), and a
wait loop is re-entered turn after turn. A steady trip that read no MMR through the bus and touched
only RAM-window memory leaves a `Proof` at its anchor's block: its length, `CYCLES` advance, key,
the bytes it reads first with their values, the bytes it writes first with the values its last
stores leave, every instruction it fetched, the IMASK/IPEND pairs at its boundaries, its events,
whether it made an MMR access, the RAM windows' generation and the trap epoch. At a later dispatch
of that block, in any run, with room for a skip of at least 64 instructions, the proof holds when:

- the trap epoch and the windows' generation are the same;
- the core equals the key, leaving out the event return registers (RETI, RETX, RETN, RETE) that no
  instruction of the trip names in its read or write set (`waitloop::ret_free`; the decoder's sets
  hold the implicit operands): an interrupt taken between two runs rewrites RETI and nothing the
  trip depends on;
- with ILAT as it is now, no event is pending at any of the recorded IMASK/IPEND pairs;
- no yield is asked, if the trip made an MMR access;
- every byte the trip reads first holds its recorded value;
- every core-served register the trip read reads the same;
- every instruction it fetched is unchanged: compared byte by byte, except that once a comparison
  has found the code unchanged and covered by live translated blocks, the proof notes the
  translator's code epoch (bumped whenever any translation is dropped), and while the epoch is the
  same the bytes cannot have changed (the store barrier and `Cpu::invalidate` drop a block before
  its bytes may differ; this is the coherence the translated blocks themselves rely on).

Then the trip from here is the witnessed one (the same inputs), and the dispatcher first writes
the bytes the trip writes first with their recorded values (what its stores would leave; through
the same RAM windows, past the store barrier) and skips the same `k`. Bus MMR reads are proven
stable only for the witness's run, so such a trip is skipped only right after its witness. A proof
lives in its block: block invalidation (a store into the code, DMA into it, `flush`, `restore`,
`set_hooks`) drops it, and `set_traps` bumps the trap epoch.

## When the dispatcher looks, and what it costs

- A witness starts only at the first dispatch of a run with at least 64 instructions of soft
  budget left (and three times the trip length last seen at that block), at a block whose back-off
  allows: a new block lets its first such dispatch pass (a wait loop's anchor is a block runs
  start at again and again; code run once, a short program or a boot path, is never witnessed);
  the `f`th failure in a row lets 2^(f+6) first dispatches pass (up to 2^20); a first dispatch
  with too little room for the trip length last seen there waits 16. A witness stops at its first
  fatal cause (MMR write, `CYCLES`, model line), and from that same dispatch on the dispatcher
  steps on, on the interpreter, to where a run starts a block anyway (an event, a block it
  already has, or the instruction after one that ends a block: a control transfer or
  event-sensitive instruction by `plan::terminates`, a known loop bottom, a trap; at most 64
  instructions) rather than make a block in the middle of code: one the pre-translation pass
  (`docs/translator.md`, "Pre-translation") never keys, so that from a pre-translated cache a
  failed witness adds no compile. The failed witnesses' instructions are kept under 1/32768 of
  the instructions run with the fast-forward on (past a first 4096).
- A block holding a proof is checked only at a dispatch with room for a skip of at least 64
  instructions. With no proof anywhere, a dispatch after a run's first looks at nothing.
- The dispatcher's own cost is two tests of fields per dispatch and one out-of-line call per
  looked-at dispatch: nothing is probed in translated code, and chains are untouched.

## The dynamic-target table

The translator's dynamic-target table (`docs/translator.md`, "Chaining") keeps a slot for
whichever block was promoted into it last: a hot `RTS` target that loses its slot to a colliding
block would stay out of it, and every transfer there would leave translated code (on an idle
unit, a large share of the slave core's dispatches). So the dispatcher puts a block back in its
slot after such a miss (`Translator::table_restore`, under the same conditions
`promote` sets a slot; `EMU_XY_TABLE_RESTORE=off` for measuring). A cache of the blocks, not state;
the `schedule:` and report md5s are the test.

## Switches

- `EMU_XY_WAITLOOPS`: unset or `on` skips (on the timed tier too, as "Under timing" allows);
  `off` executes everything; `census` (not under timing) runs every
  instruction on the interpreter inside a probe and prints, when the core is dropped, the share of
  instructions in steady trips, what an in-turn skip would skip, and the rest by cause, with the
  top loops (addresses: diagnostics, never for committed files). Census probes cross run ends and
  ROM services (counted apart as "steady but for a run end / a ROM call") and are abandoned on an
  event or after `L_MAX`; trips the skip would have skipped that do not come out steady are
  counted as violations (there should be none).
- `EMU_XY_WAITLOOPS_NEG=steady` (or `Translator::set_wait_loops_neg`): the negative control,
  declaring a trip whose only fault is a lasting store steady; `wait_loops.rs` shows it caught.
- `EMU_XY_WAITLOOPS_VERIFY=1` (read when a `SystemBus` is built): compares the device's snapshot
  before and after every read it declared steady and panics on a change, to check an opt-in. Too
  slow for plain runs (a snapshot may hash a whole flash image).
- With `EMU_XY_STATS`, the `waitloops:` line has the counters (`waitloop::WlStats`: witnesses,
  steady ones, proof checks and reuses, skips, trips and instructions skipped, witness and wasted
  instructions, failures by cause, proof checks failed by reason).

## Device opt-ins

| Device | Register | HRM | Why the read is steady |
| --- | --- | --- | --- |
| `devices::rsi` (MSI0) | `ISTAT` | Table 33-38, p. 1810, "Raw Interrupt Status Register" | every field R/W1C: a read clears nothing; the value moves only on a write of ones and on the controller's completions (events) |
| `devices::rsi` (MSI0) | `IDSTS`, `TCBCNT` | Table 33-36; the card byte count | W1C and read-only bits, a read-only count: a read clears nothing |
| `devices::gpio` | `PORT_DATA` | Table 20-8 | the pins' state: it changes by a write to the port or an input event only |
