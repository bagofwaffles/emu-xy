# The translator tier (`cpu-bf::translate`)

The translator compiles basic blocks of Blackfin+ code to host machine code with Cranelift and runs them chained, with the accurate interpreter tier (`docs/interpreter.md`) as the owner of every piece of architectural state and as the slow path for the operations that have no compiled form. It implements `cpu_api::Cpu` (`docs/interfaces.md`) as `translate::Translator`. Its contract is the interpreter's: the same architectural trace, instruction for instruction, for the same inputs; only `cycles()` may differ, and only when the timing model (`docs/timing_model.md`) gives the tiers different costs; in the default `OnePerInstruction` mode both count one cycle per instruction.

## Layout

| File | Contents |
| --- | --- |
| `crates/cpu-bf/src/translate/mod.rs` | `Translator`: the dispatcher loop, the translation cache, chaining links, invalidation, the `Cpu` impl |
| `block.rs` | block discovery: decode from an address to a block boundary |
| `plan.rs` | instruction analysis: a decoded slot becomes a fully resolved `Plan`, or `Slow` |
| `emit.rs` | Cranelift IR for one block: registers, lazy flags, cycles, helper calls, loop logic, chaining |
| `jit.rs` | the Cranelift JIT module, the block signature (`tail` convention), the entry trampoline |
| `helpers.rs` | the `extern "C"` functions translated code calls: load, store, slow path, DAG modify |
| `ctx.rs` | the `#[repr(C)]` run context, cache entries and exit/status codes shared with the IR |
| `codemem.rs` | the Cranelift tier's code memory: blocks back to back, writable only while one is written |
| `codecache.rs` | the persistent code cache: placeholders, the patcher, the key, the store, saves from any thread |
| `precompile.rs` | pre-translation: the cache filled ahead of a run; the `Shape` `promote` keys with |
| `fixture.rs` | the `FixtureCpu` adapter for the oracle corpus (feature `oracle`) |
| `tests/translate_parity.rs` | every program under `tests/asm/interp/` on both tiers, identical results and hook traces |
| `tests/translate_corpus.rs` | the whole oracle fixture corpus (`docs/fixtures.md`) on the translator |
| `tests/line_map.rs` | the pinned tier's line map: the prices with it are the interpreter's, and it never says more than the page-flag map and the table |
| `tests/translate_boot.rs` | the real boot chain on both tiers, MMR traces byte-identical |
| `tests/loop_skip.rs` | random hardware loops of every form and count, with bottoms rewritten, against the interpreter in every tier |
| `tests/held_loops.rs` | random one-instruction multiply loops against the interpreter and, timed, tier 0 |
| `tests/translate_smc.rs` | self-modifying code, DMA invalidation with its negative control, restore; the code cache across a store into code and a changed guest byte |
| `tests/translate_bench.rs` | instructions/s on the benchmark programs and on the boot path (ignored) |
| `tests/precompile.rs` | pre-translation: a precompiled program compiles nothing and runs as the interpreter; parallel and single-threaded passes write the same file; a cancelled pass writes no file, a cancel flag never set changes nothing |

## Why Cranelift

Cranelift (Apache-2.0 WITH LLVM-exception) gives register allocation, an optimising middle end with alias analysis (store-to-load forwarding and redundant-load elimination, which is what makes "registers live in memory" cheap), the `tail` calling convention for block chaining, and both target hosts (macOS arm64, Windows x64) from one emitter. It proved suitable: the tight loop benchmark runs at about a billion guest instructions per second. Its cost is compile time, about 150 µs per block at `opt_level = speed`, which dominates short runs (the boot chain's 400 K instructions) and is irrelevant to steady state. No template JIT was needed.

## The relationship with the interpreter

`Translator` owns an `Interp`. Registers, CEC, CPLBs, core MMRs, the exclusive monitor, the mode, hooks, the trap range and the snapshot format are the interpreter's, untouched: translated code reads and writes `interp.regs` directly through a raw pointer, and everything else goes through the interpreter's methods from the helpers. Nothing was extracted into a `common` module; the changes to `src/interp/` are visibility only (`pub(crate)` on the fields and methods the translator uses: `regs`, `cec`, `mmu`, `idle`, `stopped`, `emudat`, `hooks`, `trap`, `insns`, `last_exc`, `flat`, `sync_mode`, `poll`, `tick`, `block_hook`, `mmr_hook`, `take_event`, `raise_exception`, `fetch_decode`, `loop_fallthrough`, `step`, `core_mmr_write`, `is_mmr`, `exec_insn`, the `Ctl` enum, `exec::{Addr, addr_form, width_of, supervisor_only}`, and in `interp::fixture` the register-name helpers `place`/`get`/`set`). Snapshots are the interpreter's bytes, so a snapshot taken on one tier restores on the other (`translate_smc.rs`); the translator's caches are not state and are dropped on `restore`.

## Blocks

**Discovery** (`block.rs`) decodes from the entry address with the interpreter's `fetch_decode` (so the fetch goes through the bus, the ICPLBs are checked in the current mode and the `mem` hook sees the fetch once, at translation). A block ends:

- after an instruction whose flow is not sequential (jump, conditional jump, call, return, `LSETUP`, event);
- after an *event-sensitive* instruction (`plan::event_sensitive`): one that may change what the dispatcher checks before each instruction (`RTI`/`RTX`/`RTN`/`RTE`, `CLI`/`STI`, `RAISE`/`EXCPT`, `IDLE`, `EMUEXCPT`, a write of SYSCFG, IMASK, RETI, LB0 or LB1, a read of RETI);
- at an instruction whose address is a known hardware-loop bottom (below);
- before an instruction in the trap range, before one that does not fetch or decode (the dispatcher runs that one on the interpreter, which raises the exception), and at 64 instructions.

**Planning** (`plan.rs`) resolves every operand of a slot (register location in `Regs`, half, byte, immediate, addressing form, branch target) before any IR exists, so that emission never has to abandon a half-emitted instruction. An operation with no plan, a multi-issue bundle, or an operand the compiled path does not address (ASTAT as a word, the individual ASTAT bits except CC, CYCLES, SEQSTAT, SYSCFG, the RETx registers, EMUDAT, IMASK) becomes `Slow`.

**Emission** (`emit.rs`) produces one function per block, `fn(ctx, regs, budget, ccen, map, arena) -> i64` in Cranelift's `tail` convention (the chain state, below):

- *Prologue.* If the `budget` argument is smaller than the block's length, store the start address into `regs.pc` and the budget into `ctx.budget` and return `EXIT_BUDGET` with nothing executed. Else load the 64-bit `CYCLES` and ASTAT; the block's length is charged to the budget it passes on.
- *Registers* live in `Regs`; every read is a load and every write a store with trusted memory flags. Cranelift forwards stores to later loads within the block, so a block that uses R0 five times reads it once.
- *Lazy flags.* AZ, AN, AC0 (with AC0_COPY), AC1, V (with V_COPY), VS, CC and AQ are each an SSA value. An instruction that writes a flag defines a new value; one that reads a flag not yet defined in the block extracts it from the ASTAT word loaded at entry. The word is rebuilt, masking only the flags the block wrote, and stored at block exits and before slow-path calls; after a slow call ASTAT is reloaded and the flags forgotten. A flag no later instruction reads before it is redefined is dead and Cranelift removes its computation, which is "compute flags only when read" in SSA form. VS is sticky (`vs |= v`), so V computations feeding it stay live.
- *Cycles.* `CYCLES` after instruction *i* is `cycles_at_entry + CCEN × (i + 1)`, stored before every helper call and at every exit; after a slow call (which may have written CYCLES) the base is reloaded. In the flat-memory mode CYCLES does not count, as in the interpreter. With a timing model the increment is the block's cost through instruction *i* instead ("Timed translation").
- *Memory* goes through `h_load`/`h_store`, which call the interpreter's `load`/`store`: the bus, the mode and CPLB checks, the core MMRs, the `mem` and `mmr` hooks, the exclusive monitor's rules for the plain forms. The helper's status says whether the access was an MMR access (the interpreter polled the interrupt lines, so the block exits after the instruction with `EXIT_EVENT`), whether it hit translated code (below), or raised an exception (the block exits with `EXIT_EXC`, the instruction not committed, `regs.pc` at it).
- *Slow path.* `h_slow` runs the interpreter's `exec_insn` on the decoded instruction kept in the block and reports fall-through, a branch (the interpreter set `regs.pc`), an exception, `IDLE` or a halt. Before the call the flags and cycles are stored; after it they are reloaded.
- *Chaining.* A static successor (fall-through, direct jump or call target, both arms of a conditional branch) goes through a *cell* in the block: a word holding the successor's entry address, 0 until the dispatcher links it on the first miss; translated code loads it and `return_call_indirect`s (a tail call, so a chain of blocks runs without returning to Rust). A dynamic successor (`RTS`, `jump (p0)`, a hardware loop-back to LT) looks up a direct-mapped table of 16 K entries keyed on the address and tail-calls on a hit. Misses store `regs.pc` and return `EXIT_OK`; the dispatcher finds or compiles the target and links the cell.
- *Exits* return a code (`ctx.rs`): `OK`, `BUDGET`, `EVENT`, `EXC`, `IDLE`, `HALT`, `STOP`. Every exit stores the budget after the instructions completed (`ctx.budget`; the dispatcher counts `ctx.run_budget - ctx.budget` as executed), the flags, cycles and `regs.pc`.

### Chain state

What every block needs and no guest instruction changes inside a chain travels from block to block in registers instead of through `ctx`: the six arguments of the block signature, which is all the AArch64 `tail` convention passes in registers (x2 to x7; a seventh would go on the stack).

| Value | Where it lives | Stored to `ctx` | Taken from |
| --- | --- | --- | --- |
| `ctx` | argument | (it is the context) | the trampoline; after a helper call, the address in the code (`Env::ctx`, a placeholder patched at install with the translator's boxed `Ctx`, which never moves; "The persistent code cache") |
| `regs` | argument | no | the trampoline; after a call, `ctx.regs` |
| the remaining budget | argument, less the block's length on each transfer | at every exit, and before every helper call (the budget before the calling instruction) | `ctx.budget` (trampoline and after a call) |
| CCEN | argument | no | `ctx.ccen`, set by the dispatcher from SYSCFG at each entry. A chain cannot change it: a write of SYSCFG is event-sensitive and leaves the chain with `EXIT_EVENT` |
| the page-flag map | argument | by `h_slow` and an MMR `h_store` (they re-select it) | `ctx.map` |
| the arena base | argument | no | `ctx.arena`, set once per run (the run's windows, `RamView::fill`) |
| `executed` | nowhere | — | derived: `ctx.run_budget - ctx.budget` (the dispatcher at an exit; `Ctx::progress` in a helper, which replaces `ctx.at`) |
| `over` | `ctx` | — | loaded at a stop point's check |

CYCLES and ASTAT are guest registers and stay in `Regs`: loaded at the block's entry, stored at its exits and before helper calls as before.

### The turn path

A boot's fine-grained windows make tens of millions of short turns (most of them about 20 instructions), so what `Cpu::run` does around the blocks is a large share of the host time. What a run sets once and what each dispatch sets:

- **Once per run** (`run_blocks` before its loop): `ctx.over` and `ctx.soft` (the run's soft and hard budgets do not change inside it; `mmr_status` reads `ctx.soft` only from a helper, so after a dispatch of the same run) and `ctx.arena` (the windows are the run's). `stats.map_flushes` is copied from the map's counters at the end of the run (`run_translated`), not at every `map_sync`; `Translator::map_clears` reads the live counters (`translate_smc.rs` `map_flush_counts_are_current_after_each_run`, which fails if the copy is dropped).
- **Per dispatch**, as before: the budget, `stop`, `miss_cell`, `exc_code`, `run_n`, CCEN, the map selection (with the mode already computed for the lookup), and `ctx.tr`, `ctx.bus`, `ctx.regs`. The last three stay per dispatch on purpose: every `&mut self` or `bus` use between two dispatches (`take_event`, `get_block`, `yield_requested`) would invalidate a pointer derived earlier (Stacked Borrows).
- **Out of line** (`#[cold]`, `#[inline(never)]`): the budget tail (`budget_tail`), the interpreter step (`step_one`), linking a missed chain cell (`link_miss`) and the exception exit (`exc_exit`). The loop of `run_blocks` that a turn executes is then the short, common path; the work is the same, in the same order.
- **Loop bottoms**: LB0 and LB1 are compared one by one with the values last registered and only a changed one is registered (an unchanged one is in the set already; the sentinel is `u64::MAX`, which no register value equals). `known_bottoms` uses the translator's `AddrHasher` (it is only tested and grown, never iterated), not SipHash.

The SipHash left in a boot profile is the persistent code cache's key (`codecache::key`, at block installation, not per turn); its hasher is part of the cache's format, so it is not changed here.

The rule that makes this pay is that **nothing of the chain state is live across a helper call**. Each value is a `cranelift_frontend::Variable`, defined from the arguments at entry and again from memory right after every `h_load`, `h_store`, `h_slow`, `h_sys` and `h_entry` call (`Emitter::after_call`, `reload_chain`): `ctx` from the constant, the rest by loads from it, the budget as stored before the call plus the instruction's index, CYCLES' base as stored less CCEN times the instructions counted since it (the slow path takes the stored value as its new base, as before), ASTAT as stored. The SSA builder merges a reloaded value with the hot path's at the join after the call. So the register allocator never keeps chain state in a callee-saved register, and a block that calls a helper only on a cold path pays no callee-saved saves in its prologue and no restores before its tail call. The values are the same, only their home moves: the budget a block tests and passes on, the CCEN it counts with and the map it probes are those the old per-block loads read. The pure helper `h_mac` takes no context; values live across them stay in callee-saved registers as before.

A `CALL` with a `func_entry` hook reports its target (`h_entry`) at the end of its block, after the flags and CYCLES are stored, rather than right after writing RETS: the hook sees only the target and the `CALL` is the block's last instruction, so the report's position among the guest's effects is the interpreter's, and only the chain state is live there.

Tests: `progress.rs` `a_helper_inside_a_chain_sees_the_interpreters_progress_cycles_and_budget` (`chain_spill.s`: helpers in the third block of a chain, compared with the interpreter at every run length; negative control `EMU_XY_CHAIN_NEG=spill`, which skips the budget store before a call, fails it), and `chain_exits.rs`, `turn_end.rs`, `translate_parity.rs`, which fail under the same control.

### Lean IR

The emitter keeps each block's IR small and its hot path free of callee-saved saves:

- **Cold exits.** Every block that leaves the function except the chain's tail call is a cold block (`set_cold_block`): the exception exits, the status and event exits, the stop exit, a chain miss and the budget-short entry. They sink to the end of the function, out of the hot text.
- **One exception exit per function**, a cold block with the pc as its parameter. Before a memory helper's call the slow path already stores `cyc_at(i)`, the budget before instruction `i` and the flags into ASTAT; `ctx.stop` after an earlier `ST_MMR` access of the same instruction is stored before the call too, and set back to 0 on the path that continues. The exit stores `regs.pc` and returns `EXIT_EXC`, the instruction uncommitted. Exits through `exc_exit_here` (not after a memory helper) store their own state.
- **One end-of-block rebuild.** A conditional branch's two arms would rebuild and store the same ASTAT word and CYCLES; both are stored once, before the branch splits.
- **No trivial IR.** No multiply by CCEN × 1, add of 0 or shift by 0: `opt_level = none` does not fold them, and at that level Cranelift does no redundant-load elimination either.
- **Nothing live across a helper call**, beyond the chain state ("The turn path"). Every value used after a memory access's join is also defined after the call on the slow path:
  - the lazy flags are `Variable`s: the slow path writes them into ASTAT before the call and re-extracts each one from the reloaded word after it (exact, since the helpers never write ASTAT);
  - post-modify values are computed after the access, from the pointer register (a memory helper writes no register a post-modify reads);
  - LINK, UNLINK, PUSH, POP and their multiples read their registers again after each access;
  - the status of an earlier access of the same instruction is a `Variable` (`pend`) that crosses a later access's call in `Ctx::spill[0]`, as UNLINK's first value crosses its second access in `Ctx::spill[1]`;
  - the DAG modify is inline IR (selects in 64 bits), not a call;
  - a bundle's operand snapshot of a register is loaded just before the bundle's first write of that register, or before a helper that may write registers; reads before that read the register itself.

  What can still put a callee-saved save in a hot block's prologue is register pressure in the inline DAG modify and the accumulating MAC rows that call `h_mac`, which is treated as pure.

Not done, because they would not pay: a block-local register-forwarding cache (most remaining redundant reloads cross a block split, which such a cache would not remove); reusing one access's page-flag byte for a later access on the same page (the dynamic page compare costs as much as the probe it replaces); a shared slow-call stub per function (the call sites are cold already).

`EMU_XY_IRSTATS` (with `EMU_XY_STATS`; `translate/irstats.rs`) tags every IR instruction with the emitter phase that made it (`emit::tag`, as a source location, which does not change the code) and prints, per compile, the IR instructions, IR blocks, block parameters and host bytes by phase, with the bytes of cold blocks counted apart.

Compiled operations: `NOP`, register moves and immediate loads (whole registers, halves, A0/A1 parts), `IF CC` moves, 32-bit add/subtract (with `(s)`), `+=`, logic, `~`, negate, min/max, 16-bit add/subtract on halves, half and byte extension moves, `BITSET`/`BITCLR`/`BITTGL`/`BITTST`, `*=`, pointer arithmetic (`+=`, `-=`, `+ <<`, `(p + p << n)`, `<< 1/2`, `>> 1/2`), DAG index modifies (`I += M`, `I += 2/4`, with circular buffering inline), shifts by immediates (two- and three-operand, logical and arithmetic, arithmetic left with `(s)`) and the two-operand shifts by a register, compares (`CC = a == b`, `<`, `<=`, `(iu)`, with the flags of the D-register forms), `CC` moves (`R = CC`, `R = !CC`, `CC = R`, `CC = !CC`), loads and stores of every width through every addressing form (`[p]`, `[p++]`, `[p--]`, `[i ++ m]`, `[p + imm]`, `[p + p]`, `[fp - imm]`, `[--sp]`, `[sp++]`), `PUSH`/`POP` of one register, `LINK`/`UNLINK`, the cache-control pointer updates, `LSETUP`, `LSETUPZ` and `LSETUPLEZ` ("Hardware loops"), `IF CC JUMP`, `JUMP`, `JUMP.A`, `CALL`, `RTS`; `[--SP] = ASTAT`, `ASTAT = [SP++]`, `[--SP] = RETI` and `RETI = [SP++]` (IPEND[4] changed before the access, as `exec_slot` does), `RTI` and `RAISE n` (through `h_sys`, which updates IPEND or ILAT and reports the `rti` / `raise n` model line, then the block leaves for the dispatcher as the slow path did), `IDLE` (the slow path's `EXIT_IDLE`), `SSYNC`/`CSYNC` (no-ops that still end the block), the SYSCFG moves, `AQ = CC` and its `|=`, `&=`, `^=` forms, `ASHIFT`/`LSHIFT ... BY Dreg_lo` (with `(S)`, alone and in bundles), `SIGNBITS` of a register or a half, and `A0 = A1` / `A1 = A0`; the supervisor-only ones are planned in supervisor mode only, so a user-mode block keeps the interpreter's exception. The event-sensitive ones end their block where they did and exit exactly as the slow path's arm for them did, so the dispatcher's checks see the same state.

Also compiled: the 16-bit arithmetic shift by an immediate (`Dreg_lo_hi = Dreg_lo_hi >>> n`, `<<< n`, `<< n (S)`, `Plan::AShift16Imm`), alone and in bundles, the dual 16-bit vector add and subtract (`Dreg = Dreg +|+ Dreg` and the other three pairs with (S), (CO), (SCO), `Plan::AddSubVec16`, AC1 now a compiled flag) and `A1 = A0 = 0` (`Plan::AccZero` with `n` 2), and the logical shift of A0 or A1 by an immediate (`Plan::AccShift`) and `A0 += A1` (`Plan::AccAdd`), against the interpreter in `tests/acc_ops.rs`; `tests/s1_ops.rs` sweeps every low halfword of their high halfwords against the interpreter.

And the vector and half-register operations synthesis code leans on: `ABS (V)` and `-Dreg (V)` (`Plan::Abs16V`, `Plan::Neg16V`), the dual 32-bit add and subtract (`Dreg = Dreg + Dreg, Dreg = Dreg - Dreg`, `Plan::AddSub32Dual`), the vector shift by an immediate (`Plan::AShift16VImm`), the 16-bit arithmetic shift by a register (`Plan::AShift16By`) and the load of an accumulator from a D register (`A0 = Dreg`, `Plan::AccSet`), alone and in bundles, against the interpreter in `tests/half_ops.rs` in both tiers.

A bundle whose slots write the same register stays on the slow path, except for two slots that write the two halves of one D register (`R0.H = R0.L + R5.L || R0.L = W[P1++]`): each write merges with the register as it is at that moment, so both halves stay ("Operand snapshot" in [interpreter.md](interpreter.md)).

Through the slow path: the Dsp32 ALU, shift and video operations not listed above, the multi-issue bundles `plan_bundle` does not take, `DIVS`/`DIVQ`, the accumulator moves other than `A0 = A1` and `A0 = Dreg`, the vector shifts by a register, `DEPOSIT`, the 16-bit logical and accumulator shifts by a register, exclusive loads and stores, `TESTSET`, `EXCPT`, `RTX`/`RTN`/`RTE`, `STI IDLE`, `EMUEXCPT`, the supervisor operations in user mode, and any move touching ASTAT as a word (other than its push and pop), the ASTAT bits other than CC and AQ, CYCLES2, the supervisor registers other than SYSCFG, or IMASK. `CALL` goes through the slow path while a `func_entry` hook is installed (the hook is called from the interpreter). The slow path costs about 150 ns per instruction, mostly the interpreter's register-file clone and template dispatch in `exec_insn`.

**Tiers.** A block is discovered and planned on its first dispatch but compiled only on its `TIER_AFTER`th (128, measured: most OS blocks run a few times, and a Cranelift compile costs as much as thousands of interpreted instructions), or installed on its first dispatch when the persistent code cache holds it ("Promotion on a hit at first sight"); until then the dispatcher runs it on the interpreter from the cached decode (`run_tier0`), leaving where the compiled block would: after its last instruction, after a control transfer or an exception, and after a natively compiled instruction that accessed MMR space or stored into translated code (the helpers' `ST_EXIT`; the store barrier is also run when that instruction ends the block). Interpreted blocks are in the page map, so invalidation drops them too, and are never chained into: a cell links only to a compiled block. Budget-tail singles keep their own threshold (`SINGLE_AFTER`). `set_tier_after(1)` compiles on the first dispatch, as the tests of translated code (the harness's `load_translator`, `FixtureTranslator`) want; `translate_parity` also runs every program at 3 and with no block ever compiled.

### Multiply and MAC inline

`Dreg = Dreg * Dreg` (`Plan::Mult32`, every M32MMOD mode), the 16-bit MAC and multiply rows
(`MacKind::Trad`, `MacKind::Mult16`: both units, every MMOD mode, the (M) option, the
accumulations with 40-bit or (W32) 32-bit saturation, extraction to halves or (P) words, the
pure accumulator moves' AZ/AN) and the 32 x 32 product to a register pair (MM and P set) are
inline IR (`translate/emit/mac.rs`), specialised on the instruction's constant fields. The interpreter's arithmetic (`exec::apply_mac`) is
restated on 64-bit values: a 16-bit row's operands fit 41 bits and a 32 x 32 product fits a
signed or unsigned 64-bit value, except the doubled signed fractional product, which is kept
halved (`(2p) >> 32 = p >> 31`, and rounding `2p` at bit 32 is rounding `p` at bit 31; `2p`
overflows 64 bits only for MIN x MIN, the one saturating case of the pair product). Rounding
reads ASTAT.RND_MOD from the block's ASTAT word. AV0, AV0S, AV1 and AV1S
are lazy flags (AVnS sticky, as VS). The accumulating 32 x 32 rows (the 72-bit pair, Mac32,
Mac32WithMv, the pair move) and the complex rows still call `h_mac`. `tests/mac_inline.rs`
runs every Dsp32Mac and Dsp32Mult word with fixed register fields (2^15 option combinations
in each format, alone and as slot 0 of a bundle whose load rewrites a source; 30,048 of the
131,072 programs decode and execute) and a sweep of the register fields on the hot rows,
against the interpreter on edge and random operands; negative control in its header.

### Fewer event exits

`LSETUP`, interrupt prologues and epilogues (`[--SP] = RETI`, `RETI = [SP++]`), `SSYNC` and
`RAISE` are the commonest instructions before an `EXIT_EVENT`. A block chains on after:
- `LSETUP`, `LSETUPZ` and `LSETUPLEZ` and, in supervisor mode, `CSYNC`/`SSYNC` (`plan::event_exit`, `Decoded::event`
  false): the dispatcher's visit would only have registered the `LSETUP`'s bottom, which
  discovery registered before the block could run, and a sync does nothing. Both stay
  terminators, so the turn-end rule's stop check is at their block's end as before.
- `[--SP] = RETI`, `RETI = [SP++]` and `RAISE n`, with the inline pending-event test used
  for `CLI`/`STI` (`Emitter::pending_only`): they change only `Cec::pending`'s inputs (IPEND[4],
  ILAT), so the visit differs from a chained entry only by taking a pending event; the push
  and pop also leave on their access's `ST_EXIT`, as any access does.
`tests/asm/interp/s1_events.s` holds an interrupt across each (the parity suite; with
`EMU_XY_EV_NEG` it fails). The rest (`RTI`, which may change the mode; the slow-path event
operations; the RETI and SYSCFG moves) leave as before.

## Hardware loops

The interpreter checks every instruction's address against LB1 and LB0 after it falls through. The translator keeps the same result with the invariant that *no block runs across an address that is, or has ever been, a loop bottom*: `known_bottoms` collects every bottom named by an `LSETUP` the discovery sees (registered at translation time, before the loop body is translated) and every value LB0/LB1 hold when the dispatcher looks (after a run entry, a `restore`, a write through `regs_mut()`, or a `lb0 = reg` move, which is event-sensitive and so returns to the dispatcher). Registering a bottom drops any block that spans it. A block ending at a known bottom compiles the loop logic (PRM pp. 4-28, 4-29): unit 1 first, a loop-back to LT when LC >= 2 with the decrement, a decrement to 0 at LC == 1, unit 0 only when unit 1 did not loop back; the loop-back is a dynamic chain through the table. A taken branch at the bottom performs no loop action (the logic is on the fall-through arm only). A `CALL` at a known bottom writes the loop top into RETS and decrements LC (p. 8-128), compiled inline. The awkward cases (bounds written by register moves, loops entered by a jump, `CALL` at the bottom, `loop_jump_in`, `loop_jump_only`, `loop_call`, `loop_shared`, `loop_edge`) are covered by the parity test.

`LSETUPZ` and `LSETUPLEZ` skip their loop at a count of 0 (or, signed, of 0 or less). Their block writes LT, LB and LC and then ends as a conditional branch does, with two static successors: the next instruction, with the loop logic if the set-up is itself a bottom, or the instruction after the loop's bottom, with none (`plan::Skip`). Each arm has its exit cost and its stop check. Where the skip goes depends on the length of the instruction at the bottom, which the interpreter reads at every skip: `block::discover` reads that parcel once, and the block counts it as code it was made from (`BlockData::extents`), so a write there drops the block like a write to its own instructions. A bottom that does not fetch, an installed `mem` hook (it sees that fetch) and the exact data-side pricing leave the set-up to the slow path. `tests/loop_skip.rs` runs random loops of every form against the interpreter in every tier.

## Events, exceptions, modes, the trap range

The dispatcher reproduces `Interp::run`'s per-instruction preamble (mode sync, event delivery, `IDLE` wake-up, the trap range, the loop-bottom check) at every block entry from Rust. Nothing inside a chain of blocks can change the event state without ending the chain: event-sensitive instructions and MMR accesses exit with `EXIT_EVENT`, and `raise`/`lower` happen between runs. An exception from a helper or from translated code (a misaligned branch target) exits with the instruction uncommitted and its address in `regs.pc`, and the dispatcher registers it exactly as the interpreter does (`raise_exception`, double faults, `Exit::Fault` with no handler); a delivered exception counts its instruction, one that ends the run does not, as in the interpreter. Blocks are translated in the mode of the moment (the ICPLB check); supervisor blocks are chained and in the table, user-mode blocks are kept in a separate map and are never chained, so a mode change cannot reach a block checked under the other mode's fetch rights. A write to the ICPLB registers or `L1IM_ICTL` does not currently flush the cache ("Open questions", ICPLB changes). Trap-range addresses are never translated (the dispatcher stops before them) and no block extends into the range, so a chained successor cannot be in it; changing the range flushes the cache.

## Hooks

`mem`, `mmr` and `func_entry` hooks work under translation: loads and stores are reported by the interpreter's `load`/`store` from the helpers, MMR events and the model lines (`interrupt`, `rti`, `idle`) as on the interpreter, `func_entry` by routing `CALL` through the slow path. The `mem` hook sees each *fetch* once, when the block is translated, not on every execution: a trace of fetches is the interpreter's. An `insn` or `block` hook makes `run` take the interpreter's own loop (`Interp::run`) for that call, since both are per-instruction observations; the result is the same run (`translate_parity.rs`). `set_hooks` flushes the cache. A step controller (`Cpu::set_step_controller`, "Step control" in `docs/interpreter.md`) is a per-instruction call too and takes the same path: while one is installed every `run` is `Interp::run`, with no per-block approximation of the calls (`tests/interp_step.rs` compares the two tiers' calls); installing or removing one flushes the cache. A zero-trip skip pending when the controller is removed (the LT LSB mark, "Step control") also takes that path until the bottom is passed.

## Invalidation

Translations are keyed on the start address (and mode) and carry the decoded instructions they were made from. Three things drop them:

1. **The core's own stores** (the write barrier): `h_store` tests a bitmap with one bit per 4 KB page of the address space (set while a block overlaps the page, or the bottom of a loop it may skip is in it); on a hit it drops every block made from the written bytes and returns `ST_EXIT`, so the block leaves after the store and the dispatcher re-translates from the next instruction with the new bytes (`smc.s`: a routine patched between two calls). A block may invalidate itself: its code stays mapped (the module never frees single functions) and its `BlockData` goes to a graveyard that the dispatcher empties on its next iteration, after the chain has returned.
2. **Writes behind the core's back**: `Cpu::invalidate(start, end)`, a provided method of the trait (default no-op). `rom::RomCore` calls it after every model service with `RomModel::take_written()` (the kernel's FILL blocks and payloads, `docs/rom.md`); the bus's record of RAM written through it (DMA included) reaches it through `SystemBus::invalidate_ram_writes`, which `bus::Machine` calls after each quantum's events (`docs/interfaces.md`, "RAM written behind the core's back"). `translate_smc.rs` has the negative control: without the call the stale translation runs.
3. **State changes that make translations unsound**: `reset`, `restore`, `set_hooks`, `set_trap_range`, `set_flat_memory` flush everything; registering a new loop bottom drops the blocks spanning it.

Blocks lie back to back in a few large regions (`codemem.rs`). cranelift-jit's own provider maps fresh memory at every `finalize_definitions`, one per block here, so every block started at offset 0 of a page (of a 64 KB unit on Windows): an instruction-TLB entry each, and all entries on the same L1I sets. On macOS arm64 a region is one `MAP_JIT` mapping, switched per thread. On x86-64 (Windows, Linux, macOS) it is a reservation without access; a block's pages are committed or made read-write (`PAGE_READWRITE`), written, and made read-execute (`PAGE_EXECUTE_READ`) again, two protection calls a block, so no page is ever writable and executable. The first of these pages also holds finished blocks; none can run meanwhile, since a module's code runs only on the thread that compiles into it. `tests/code_memory.rs` (ignored) times both layouts in one process. Other hosts keep the default provider.

Code memory is owned by the `JITModule`, which frees it only as a whole: once 64 MB of code has been emitted the dispatcher flushes the cache between two blocks and recreates the module (`Jit::free`), never while translated code may run. (Without the bound, the single-instruction blocks of a full corpus run would exhaust memory.)

## The persistent code cache

A boot from reset compiles some 16 K blocks, seconds of Cranelift time across both cores, and a restore from a snapshot compiles thousands more; most of each compile is Cranelift codegen, so only not compiling removes it. The code cache keeps each compiled block's machine code on disk, and a later run that would compile the same block installs the stored code instead.

**Provenance.** The cache holds host code compiled from the user's firmware: it is derived from the images and, like them, never enters the repository. It lives where the user puts it (`[cpu] code_cache`, `EMU_XY_CODE_CACHE`; `docs/cli.md`), is off by default, and `--clear-code-cache` deletes its files. `.gitignore` lists `code-cache/` in case a board file beside the repository's root points there; the recommended place is under `target/` or a user cache directory.

### Position dependence: every block is a template plus patches

Cranelift's AArch64 backend picks a constant's instruction sequence by its value (`MOVZ`, `MOVN`, an `ORR` logical immediate, or `MOVZ`/`MOVK` skipping zero halfwords: `Inst::load_constant`), so code compiled with one run's addresses cannot be patched to another's. Instead every block is compiled, cache on or off, with **placeholders** where a run-specific address goes, and the result (the *template*) is patched with the run's values and installed with `JITModule::define_function_bytes`. A cache hit is the same path without the compile, so a cached block's installed bytes are a fresh compile's by construction (tested: compile, store, load, compare).

The absolute values the generated code contains, all of them `iconst`s in `emit.rs` (nothing else: the compiled code has no relocations, which the patcher checks, branches inside a block are PC-relative, and constant islands are in the block):

| Slot | Value | Lifetime |
| --- | --- | --- |
| `ctx` | the translator's `Box<Ctx>` | translator |
| `table` | the dynamic-target table | translator |
| `h_load`, `h_store`, `h_slow`, `h_sys` (slot 5), `h_entry`, `h_mac` (slots 8 to 23 are unused) | helper entry points in the binary (ASLR moves them per run) | process |
| `cell_next`, `cell_target` | the block's chaining cells (`Box<[Cell]>`) | block |
| `heat` | the block's execution counter (`EMU_XY_STATS`) | block |
| `id` | the block's id, passed to `h_slow` | block |

A placeholder is `0x0000_7A5C_01ss_2B4D` for slot `ss`: halfword 3 zero and the other three neither 0 nor `0xffff`, and not a logical immediate, so Cranelift materialises it as exactly `MOVZ x, #0x2B4D; MOVK x, #0x01ss, LSL 16; MOVK x, #0x7A5C, LSL 32` (the length today's macOS heap and binary addresses take, all at or above 4 GB and below 2^48, so the code's shape is main's). Lowering emits the three together; register allocation may put register moves (a `MOVK` reads and writes one register, so the partial value gets copied), spills and reloads between them, and in practice does so in a few percent of blocks. The patcher (`codecache::scan`) starts at each `MOVZ x, #0x2B4D` and follows the value through `MOV Xd, Xm` copies (a copy over a register holding it removes that register), `STR`/`STUR` (no register written) and `LDR`/`LDUR` (the loaded register no longer holds it), with no writeback; anything else ends the chain. It records the three instructions' offsets and the slot, and writes the real value's halfwords into their immediates. A value whose halfword 3 is not zero cannot be patched; `0x7A5C` in halfword 2 marks the placeholders. The block id was a 32-bit constant (`MOVZ w` for small ids); it is now a 64-bit placeholder and `h_slow` takes it as `u64`, since a 32-bit marker could collide with a guest constant and `ireduce` of a constant folds at `opt_level = speed`. Zero stays zero: a missing cell or counter is 0, not a placeholder, because the emitter branches on it.

The template is refused (compiled again with the real values, never cached, counted as `cache_unpatchable`) if Cranelift reported a relocation, if any move-wide instruction carries the marker outside a recognised triple (a value derived from a placeholder), or if a real value has halfword 3 set. No fixed base address is needed, so `DenseCode` places the code where it likes and nothing about the code region changes; a fixed-base design would have had to put `ctx`, the table, every block's cells and the helpers at fixed addresses as well.

**x86-64.** Cranelift has one instruction for a constant that no zero- or sign-extended 32-bit immediate gives: `movabs r64, imm64` (`Inst::imm`), so a placeholder is eight bytes behind `48/49 B8+r`. `codecache::x64` looks at every byte offset: the low half of a placeholder (`0x01ss2B4D`) must be the immediate of such an instruction with the high half behind it, and the high half (`0x00007A5C`) may be nowhere else. So a derived address, a value stored in two halves, one in a constant pool or an instruction form it does not know refuses the template. Bytes that only look like a half do so too, about one block in 200,000, which costs a compile. All 64 bits of a value fit. A patched block can be a few bytes longer than one compiled with its values, which may fit in 32 bits (block ids).

The template path and the cache exist on AArch64 and x86-64 hosts (`codecache::HOST`); elsewhere the translator compiles with the real values and `code_cache` is ignored with a note on stderr. The target and the host's instruction-set flags are in the code version, so a cache copied to another kind of processor is not read.

### The key

A block's code is a function of what `Emitter::emit` reads: the `Env` flags and `BlockInfo`. Discovery and planning have already run when `promote` compiles, so the key hashes their result rather than the guest bytes (re-reading the bytes through the bus would add `mem`-hook fetches): 128 bits (two seeded SipHash passes) over

- the **code version**: a hash `build.rs` takes of `cpu-bf/src`, `cpu-api/src` (the `Regs` layout), `cpu-bf/Cargo.toml`, the workspace `Cargo.lock` (the Cranelift version) and `rustc -V`, plus the Cranelift flags, the ISA flags (the host CPU's features) and the target triple as Cranelift prints them (which also covers `EMU_XY_JIT_OPT`);
- the block: every `Decoded` (pc, next, the whole decoded `Insn` with each slot's raw encoding, `slow`, the bundle's plans, `event`, `term`), the plans, `bottom`, `chain`, `table`, `func_entry`, and whether the cells and the counter exist;
- `Env`'s flags: `flat`, `ev_neg`, `spill_neg`.

`BlockInfo` and `Env` are destructured field by field where the key is taken, so a field added to either fails to compile until it is in the key or listed as a patch slot. A guest byte that changes the decode, the plan or the block's extent changes the key; the start pc is in it, so the same code at another address misses. `EMU_XY_DUMP` blocks bypass the cache (the dump prints the template, placeholders included).

### Invalidation and the tiers

The cache is consulted in `promote`, which installs a block: at its `TIER_AFTER`th dispatch, and (below) at its first sight when the cache holds it. Either way a hit is installed exactly as a compile is: the cells (empty, linked on first miss), the table entry, the page bits and `invalidate_range` see a block that was compiled. `SINGLE_AFTER` and the single-instruction blocks are unchanged. `flush`, `restore` and the 64 MB module rebuild drop translations as before; the cache's index is not translation state and survives them. A store into code, DMA into code and a changed trap range invalidate as before; the re-translation computes a new key from the new decode.

### Promotion on a hit at first sight

Left to `promote` alone, a cached block would still run `TIER_AFTER` (128) times in the interpreter before it was looked up, a sizeable share of a warm boot's host time. So `get_block`, where a block is discovered and planned on its first dispatch, also tries the cache (without a timing model; see below):

- **The filter.** The store keeps the set of start pcs of its entries (read and added). A block whose start pc is not in the set cannot hit (the start is in the key), so it is not keyed: tier 0 counts to `TIER_AFTER` and `promote` compiles it, as before. The set costs one hash lookup per discovered block; keying every discovered block would hash its whole decode (an `Insn` is about 1 KiB) twice for blocks that mostly miss.
- **A hit.** When the start is in the set, `promote` runs in its cache-only form: it builds the `BlockInfo` it would build at the `TIER_AFTER`th dispatch (the cells, the table flag, `func_entry`, the counter, `flat` as they are now), takes the key and, if the store holds a valid entry and it installs, installs it exactly as on a hit at promotion. The block is compiled from its first dispatch on, so the dispatcher runs it compiled at once and a predecessor's cell may link to it.
- **A miss.** If the key is not in the store (the same start with another decode, another mode or `Env`), the entry is corrupt, or installing fails, nothing is changed: the plans go back into the block, no counter or cell is touched, and the block stays in tier 0 to be promoted at its `TIER_AFTER`th dispatch, which keys it again with the `Env` of that moment. One expected kind: a block first seen in a fine-quantum stepping turn (the machine arms the `Step` trap slot) is the one instruction at the hole, without the table, so its key is not the stored full block's; arming and clearing the slot invalidate it (`set_traps`), so it never reaches its `TIER_AFTER`th dispatch, and deferring its lookup to a dispatch outside the turn would find no block to install.
- **Not affected.** Single-instruction blocks and `set_tier_after(1)` already promote at first sight (the existing path, counted as ordinary hits). `EMU_XY_DUMP` blocks bypass the cache. With the cache off nothing here runs.
- **Counters** (stats line only): `cache_hits` counts every hit, `cache_hits_first` the hits at first sight among them, `cache_first_misses` the first-sight keys that missed, `cache_first_miss_us` their time (with `EMU_XY_STATS`), and `blocks_discovered` the blocks discovered, so that `blocks_discovered - cache_hits_first - cache_first_misses` is what the filter spared (singles and blocks met with the cache off included).

**Not with a timing model.** Under the timed translator no block is installed at first sight: a cached block runs in tier 0 until its `TIER_AFTER`th dispatch, as an uncached one does, and is then installed instead of compiled. When a block changes tier is guest-visible there, because tier 0 and Cranelift's code do not price every step alike: Cranelift's CYCLES leaves out the estimates ("Timed translation"), an instruction that raises an exception keeps its cost in tier 0 and not in translated code, and a device access sees the time after its instruction's cost in tier 0 and before it in translated code. A run with a filled cache is so the run without a cache, block for block; the compile time, nearly all that the cache saves, is still saved.

**Determinism.** Without a timing model the tiers are interchangeable by construction: tier 0 leaves a block where its compiled code would, and both count one cycle per instruction, so when a block changes tier is not guest-visible. Promotion at first sight makes that claim load-bearing for promotion time: with the cache warm a block changes tier at its first dispatch rather than its 128th. The cold-and-warm parity tests below check it. The code's placement in host memory now follows first sights, not 128th dispatches; it is not guest-visible.

### The store

`[cpu] code_cache = "PATH"` in the board file (relative to the board file's directory), or `EMU_XY_CODE_CACHE=PATH` (`off` disables it, overriding the board file), names a directory; off by default. Each core keeps one file there, `<role>-<version>.ccache` (`master`, `slave`; `version` the code version above), read whole when the core is built and written back, only if something changed since the last write, when the core is dropped: to a temporary file in the same directory, then renamed over the old one (two processes on one directory: the last writer wins, the loser's new blocks are compiled again next time). Hand-rolled format, no new dependency: a header (magic `EMUXYCC2`, code version, count), then per entry the key, the start pc, the alignment, the patch list, a flags word, the template bytes and a checksum over the entry. The one flag, `PROMOTED`, says a run promoted the block (its `TIER_AFTER`th dispatch, or a single's `SINGLE_AFTER`th tail): only such an entry is installed at first sight. An entry without it (the pre-translation pass's, below) is installed at promotion and then gets the flag, in memory at once and in the file at the next write (the old entry is copied with the flag set and its checksum recomputed).

**Saves off the emulation thread.** What a write needs is shared with a process-wide registry (`codecache::save_all`): the file as read, which never changes, and the entries added and promoted since, behind a lock the core takes only to record one change. A save takes the lock while it copies the list of added entries (each is its own `Arc<[u8]>`, so the copy is of pointers), releases it, builds the file and writes it; saves are serialised in the process, and each rewrites the old entries and every added one. `cpu-bf` itself keeps no clock and handles no signal (CONTRIBUTING, "Determinism"): the host-side crate `crates/host` calls `codecache::save_all_marked` every 30 s (`host::start_periodic_save`, started by the window and `emu-xy run`) and on SIGINT or SIGTERM (`host::save_on_signals`: a flag set by a `signal-hook` handler, polled every 20 ms by a thread that saves and exits with 130 or 143), and times a save's hold of the lock from the `SaveMark`s it is given; a core's own drop still writes its store on a clean exit. The registry holds the stores weakly, so a dropped core's store leaves it. An entry is used only if its checksum matches, its key matches, every patch offset lies in the code and carries its slot's placeholder; anything else is skipped and compiled. A file of another version is ignored (its name says so); `--clear-code-cache` removes `*.ccache` in the directory, and `emu-xy precompile --prune` (`codecache::prune`) the `<role>-<version>.ccache` files of the other versions. Entries made with `EMU_XY_STATS` on carry the execution counter and so do not hit in a run without it (the key differs). `EMU_XY_CODE_CACHE_VERIFY=1` (or `Translator::set_code_cache_verify`) compiles every hit afresh as well and compares the bytes the two would install (`cache_verify_mismatch` on the `translator:` stats line).

Tests: `codecache.rs` unit tests (the placeholders' shape; the scanner on contiguous and interleaved chains, a derived placeholder, a reload or an add inside a chain; a value beyond 48 bits; the store's round trip, a flipped bit, another version, a truncated file, `clear`); `translate_parity.rs` `every_program_runs_identically_from_a_cold_and_a_warm_code_cache` (every program, with and without RAM windows: cold all misses, warm all hits with every hit's installed bytes equal to a fresh compile's, both equal to the interpreter, no unpatchable template; also at a tier threshold of 3, where the warm run installs every cached block at its first sight); `translate_smc.rs` `a_store_into_translated_code_drops_the_translation_with_the_code_cache` and `a_changed_guest_byte_misses_the_code_cache` and `a_cached_block_is_installed_at_first_sight_and_an_uncached_one_is_not` (warm: every block installed at its first dispatch, no tier-0 run; an empty cache and a changed byte: the block stays in tier 0); `timed_translator.rs` `a_filled_code_cache_leaves_a_timed_run_as_it_is` (with a timing model: no cache, an empty and a filled one give the same cycles, CYCLES, registers, memory and tier-0 runs); the harness takes `EMU_XY_CODE_CACHE=DIR` so that a whole suite can run cold and then warm. Counters (stats line only, never `schedule:`): `cache_hits`, `cache_misses`, `cache_unpatchable`, and `cache_hits_first`, `cache_first_misses`, `cache_first_miss_us`.

### Pre-translation

With a cold cache (a new build: the code version hashes all of `cpu-bf/src`) every block runs 128 times in the interpreter and then costs a few hundred microseconds of Cranelift on the emulation thread: the window runs noticeably slower than warm, and a key press reaching new code can stall a slice for over 100 ms. `Translator::precompile` (`precompile.rs`; `emu-xy precompile`, `docs/cli.md` "Pre-translation") fills the cache before the run instead. It runs on a translator whose guest has run to a mark (the window's fast-start mark: both cores' code is then in memory, the booted image being the loaded `.ldr`), and translates without executing:

- the translator's own blocks: one in tier 0 as it is (from its decode and plans); every start is discovered again (a compiled block is then found in the cache: a check that the pass keys as `promote` does);
- the static successors of every block, transitively (`precompile::successors`): the fall-through of a block cut by a known bottom, the cap or a trap, and after an event-sensitive instruction, `LSETUP` or an event; both arms of a conditional branch; direct jump and call targets and the instruction after a call; the tops `LSETUP`s name;
- the caller's seeds (a board's function tables);
- once, the aligned words of the guest RAM the bus offers as windows (`Bus::ram_windows`, read through `Bus::read`) that are even addresses in a 4 KiB page holding a discovered block, kept only where the block found there begins with `LINK` or a push (a function prologue) unless a static successor leads there too: function pointers in tables and structures. Without the prologue filter such words lead to several times the cache's starts for under 1 % more hits;
- the forms a run builds before it meets bottoms the pass found in code the run had not executed: every start again with the run's own bottoms only (kept where the key differs);
- a budget-tail single for every instruction of the blocks the run compiled (a turn ends anywhere in a hot block; `SINGLE_AFTER`).

**Same keys as a run.** A block is reached through the translator's own `block::discover` and planning, in the mode of the moment, with the loop bottoms a run would know (`known_bottoms` grown by each `LSETUP` as `get_block` grows it, and the block discovered again when a new bottom lies inside it), and its `BlockInfo` is built as `promote` builds it: the part that comes from the translator's state (chaining, the table, the `func_entry` hook, the counter) is `Translator::shape`, which `promote` now calls too; the cell and counter addresses are nonzero stand-ins (the template holds placeholders there and the key only whether they exist). Bottoms only grow, so discovery repeats in rounds until a round finds no new one; each round's blocks are keyed and deduplicated by key, and those the cache lacks are compiled.

**Parallel and exact.** The jobs are compiled in batches of 2,048 on `threads` threads, each with its own `Jit` (Cranelift module and contexts; the code version is checked equal), and inserted in the order found, so the file is the same as a single-threaded pass's (`tests/precompile.rs`, `parallel_compiles_store_a_single_threaded_compiles_bytes`). A template is a function of the block alone; `EMU_XY_CODE_CACHE_VERIFY` compares each hit with a fresh compile in the run's own module.

**Installed at promotion, not at first sight.** Installing every pre-translated block at first sight would install several times the blocks a warm run does and run slower than warm throughout (more code, more table conflicts). With the `PROMOTED` flag a pre-translated block waits for its promotion as an uncached one does, and is then installed from the cache instead of compiled; the run promotes the same blocks as a warm one, and from the next run on they are installed at first sight (with a timing model, at promotion in every run).

**Cancel.** `Translator::precompile_with` takes an optional `&AtomicBool` (the window sets it when it is closed during the pass: `docs/frontend.md`, "Start-up status"). The pass reads it before each block it discovers or keys, in each compile thread before each job, every 65,536 words of the pointer scan and once more before it writes; once set it returns at once with `PrecompileReport::cancelled`, the batch in flight dropped. Nothing of a cancelled pass is written: the pass holds its store (`Store::hold`, a flag behind the same lock as the store's changes, so a save running on another thread either copied its entries before the hold or sees it) from its start until it completes, and a held store writes nothing, neither the pass's own save, nor `save_all` (the window's periodic and signal saves), nor the core's drop. `emu-xy precompile` holds both cores' stores from the board's build, so the run to the mark's compiles are written only with that core's completed pass. A file present is therefore always a completed pass's (`--if-missing` stays right). The flag is host-side only: unset, the pass and its file are the same (`tests/precompile.rs`, `a_cancel_flag_never_set_changes_nothing`, `a_cancelled_pass_stops_and_writes_no_cache_file`).

**Not state.** The pass adds cache entries and nothing else; the run that reads them is the run without them, for the reasons given under promotion at first sight (the tiers are interchangeable, or with a timing model promotion does not depend on the cache, and a block's key covers everything its code depends on). The translator the pass ran on is dropped (its loop bottoms are ahead of its guest's).

**What it does not reach.** On the factory OS board nearly all the blocks a later run installs come from the cache, and most of those on code the pass's run had not executed. What is left is code first run after the mark: budget-tail singles and blocks starting where a turn ended inside a block of such code (turn boundaries are dynamic), and targets reached only through computed values.

### A firmware relink

The key holds the start pc and the absolute branch targets, so a block hits only if its address and its decode are unchanged. A relink that adds code shifts everything after the change: those blocks miss and are compiled once, and the blocks before the change (and in images the relink did not touch: the bootloader, the slave's DSP image if unchanged) hit. A change that moves nothing (a constant, a data table outside code) misses only in the blocks whose decode changed.

## Budgets

The dispatcher gives the chain the remaining instruction budget in `ctx.budget`; a block that does not fit returns `EXIT_BUDGET` at its entry with nothing executed, and the dispatcher finishes the tail with single-instruction blocks (translated like any other, kept in their own map, never chained). The oracle fixture runner's one-instruction steps therefore execute every corpus instruction in its compiled form (a corpus run is slow because the runner's per-case reloads invalidate and re-translate the blocks). `Budget::cycles` is honoured as instructions, as the interpreter does in `OnePerInstruction` mode.

**The turn-end rule** (`Budget::overrun`, `docs/interfaces.md`). The dispatcher
works to a hard limit, `cycles + overrun`, which `ctx.budget` holds as before (a block still
runs only whole), and a soft one, `cycles`: `ctx.over` is their difference. At the end of a
block whose last instruction is a stop point (a terminator, `Decoded::term`, or in a
known-bottom block the loop-back, the hardware-loop logic's result compared with the
fall-through) the code checks `budget <= over` (the soft budget is used up) and then returns
`EXIT_STOP` instead of chaining. An event exit after a stop point stores `ctx.stop`; an MMR
access sets the interpreter's `turn_end` (also after the slow path, which now leaves after an
MMR access as the native helpers do, `ST_EXIT`); tier-0 leaves on `turn_end`. The dispatcher
ends the run at the soft limit only after a stop point, so a block cut by `MAX_BLOCK`, a trap
split, a store into code or a tail never decides a run's end: where it ends is a function of
the instruction stream, the same on the interpreter (`Interp::run_steps`). Tests:
`cpu-bf/tests/turn_end.rs` (every tier and tail threshold against the interpreter, run by run)
and `cli/tests/os_snap.rs` `turn_ends_do_not_depend_on_the_translation_cache` (the OS board,
continuous, restored at four times, other thresholds, the interpreter: one digest).

### Turns ending at a block (behind a switch, off)

`EMU_XY_TURN_BLOCKS=1` makes a run that has made progress end where the next block does not fit
the rest of its (hard) budget, instead of finishing the budget with single-instruction blocks
and interpreter steps (a few percent of host time while a song plays). It is not exact and is off
by default: the turn then ends short of its budget by less than a block, at a place that
depends on the block extents, and those depend on the translation history (the loop bottoms
known when a block was discovered, the code cache), not on the instruction stream alone. So
the schedule changes (reference schedule digests change), the interpreter cannot reproduce it, and a
run restored from a snapshot, whose translator has seen less code, need not end its turns
where the continuous run did. That is why it is
off.

## Timed translation

With a timing model installed in its interpreter (`Translator::keep_timing_model`, the board's
`[cpu] tier = "timed"`, the window's default), the translator charges the model's costs at
translated speed (`translate/timed.rs`). The model tier (`tier = "model"`, the interpreter
alone) stays the reference. Two forms, by build:

- **The estimate** (the default build): the fixed block costs below, and for memory the
  timing model's stand-ins (item 7 of `docs/timing_model.md`): a data access to a cacheable page
  costs a hit or a miss price by a table of recent lines (`EST-DATA-HIT`, `EST-DATA-MISS`), and
  each instruction outside L1 instruction memory a fixed fetch price, charged with the block
  (`EST-FETCH`). Both by core. It runs at about 0.85 of the untimed translator's speed.
- **The exact pricing** (built with `--features timing-fetch,timing-data`): the caches' tags,
  fills, DDR rows and the write buffer at run time, as below. It runs at about a third of the
  untimed speed: a measurement tier.

**Static costs.** A block is priced once, at discovery, by `timing::timeline`: the model's pipeline
issues the block from an empty scoreboard (block mode, `docs/timing_model.md`), giving the
cycles through each instruction and the exit costs of the last one, taken or not, with
SYSCFG.BPEN off and on. Every tier charges that price: compiled code (Cranelift and the pinned
tier), tier-0 blocks, budget-tail singles and the dispatcher's single steps. So which tier ran a
block, the tier thresholds and the code cache do not change the cycles a run takes
(`tests/timed_translator.rs`), with one known exception: tier 0 leaves a block after every MMR
access and prices the rest as a block of its own, where compiled code goes on in the block when
nothing asks for the dispatcher (`mmr_status`), so a stall across the access (a CSYNC right after
the MMR store, H-SYNC-STORE's 7 cycles) is charged by compiled code only. BPEN changes often in the OS (a change leaves the chain, as any
SYSCFG write does); the dispatcher passes it in `Ctx::bp` and a block whose two exit prices
differ selects between them.

**One budget for cycles, ticks and instructions.** The chain's budget counts all three: a
dispatch enters with `UNIT * c + TICK * (15 - carry) + (TICK - 1)` for `c` cycles left (`UNIT` =
2^20; at most `CAP` = 2^15 cycles a dispatch) and the run's tick carry (`TICK` = 2^16, a sixteenth
of a cycle; the carry is the run's count's remainder in sixteenths, under 16), an instruction
takes `UNIT * cost + 1` and an estimate `TICK` a sixteenth. The instructions run are what the part
below `TICK` lost, exact while a dispatch runs fewer than `TICK` instructions (`CAP` is below
`TICK`, and every instruction costs at least one cycle); the ticks run are what the budget lost
in whole `TICK`s, which the dispatcher adds to its count after the dispatch with the carry. With
the carry in the budget, the cycles a dispatch has run, which its entry tests, the turn-end rule
and the time a helper reports to the bus use, are the whole cycles of the carry and its ticks: the
dispatcher's own count, wherever the dispatch began. (Without it a dispatch counted its ticks
as if the carry were 15, so a run that split the same code into other dispatches, as the
wait-loop witness does, could end a block earlier or later.) Translated code charges its blocks
by constants as before, so the static costs cost nothing per block over untimed code. The
dispatcher's `n` counts cycles, the turn-end rule's overrun is in cycles, and `run` returns
cycles.

**Whole blocks, no budget tails.** A block runs whole on any cycle of the hard budget left at its
entry (its entry test is `budget >= UNIT`), past the budget by less than its cost; the machine
takes an overrun off the core's next turn. So a turn never ends in one-instruction steps, which
would start each instruction with an empty scoreboard and lose the stalls between them, and
every block is priced as a whole. The dispatcher's single steps (an instruction that does not
translate) run while a cycle is left, as the model tier's interpreter does. An interrupt the
dispatcher takes is charged its entry (`EVT-IRQ-ENTRY`) at once; an entry that reaches the hard
budget ends the run there, at the handler's first instruction, past the budget by less than the
entry's cost (it started with a cycle left, so every run makes progress), and the next run starts
at the handler (`timed_translator.rs`, `an_interrupt_entry_past_the_runs_end_ends_the_run`).

**The estimate's memory costs.** A cacheable page outside L1 is granted to translated code with
`map::E`, and the access's 32-byte line is looked up in the model's table of recent lines
(`TimingModel::line_table`, 1024 slots, direct-mapped): a hit costs `EST-DATA-HIT`, a miss
`EST-DATA-MISS` and takes the slot, off the budget in sixteenths of a cycle (`timed::TICK`; the
budget's bits between the instructions and the cycles; the dispatcher carries the remainder,
`charge_ticks`). Cranelift's code reads the page-flag map and then the table. The pinned tier's
reads one byte of the line map (next paragraph), which answers for both. A pinned access that finds
no value scratch register free costs `EST-DATA-MISS` and leaves the table alone
(`emit::Out::est_fixed`). An access through the interpreter (a helper, tier 0, a call-out) pays the same through
the same table (`TimingModel::estimate`), an uncached page its region's read latency, an MMR its
own rules. Pinned code charges an access as its probe passes, before the instruction does anything;
when a later access of the same instruction misses the map (or `ASTAT = [SP++]` finds a word NZCV
cannot hold), the call-out runs the whole instruction, and is told how many accesses are charged
already, so that the interpreter makes those at no cost (`emit::E::exit_priced`, `PI_PRICED`). An
instruction so costs the same compiled, handed over and always called out
(`tests/callout_cost.rs`). A block outside L1 instruction memory carries `EST-FETCH` 256ths of a cycle an
instruction at its entry (`Timeline::entry_ticks`). Cranelift's CYCLES leaves the estimates out
between the dispatcher's entries (the pinned tier, the default on Apple silicon, does not); the
firmware reads CYCLES, so its scheduling, and the cycles a run takes, can differ on that tier.

**The line map** (`map::Lines`; the pinned tier under the estimate, not in a `timing-data` build). One
byte per 32-byte guest line and mode, 256 MiB of address space of which only the host pages touched
are backed. A line's byte has `R` or `W` only while its page's byte allows the access and, on a
priced page, while the table of recent lines holds the line. An access on the hit path
(`emit::line_probe`) loads the byte, tests one bit, and on a priced page takes `EST-DATA-HIT` off the
budget. The line map is a cache: a zero byte is always right. When the bit is clear, a shared cold
path (`PinTier::line_stub`) asks the page-flag map and the table, charges the access, takes the slot
on a miss, and writes the byte. A page granted only for accesses that lie in it (`R_IN`, `W_IN`)
gives its lines `R` and `W` except in its last line, where the cold path tests each access.

What takes a grant or a line away takes the bits too:

| What | Where |
|---|---|
| the page-flag map is emptied (a CPLB write, a RAM window change, hooks, timing on or off) | `Map::flush`, the lines of the pages it held |
| a block registers on a page | `Map::drop_stores`, `W` in the lines of the pages it covers |
| an access the interpreter prices takes a slot | `TimingModel::estimate_line`, the line that held it |
| the cold path takes a slot | `PinTier::line_stub`, the line that held it |
| Cranelift's code runs after pinned code (it takes slots without telling the map) | `Translator::lines_forget`, every line the table holds |
| the model is reset, restored or replaced (its table starts empty) | `Translator::lines_sync` finds the map not attached, and empties it |

`Ctx::pin_map` is the address pinned code reads: the line map, or the page-flag map when there is no
line map. It is set wherever `Ctx::map` is. `tests/line_map.rs` runs these cases, compares the
prices with the interpreter's, and checks the line map against the page-flag map and the table
(`Translator::check_line_map`).

**Data accesses (exact pricing).** Every data access outside L1 data memory is priced by the model
(`TimingModel::access`: the MMR rules, the data caches' tags, line fills in flight, DDR rows,
the write buffer, DMA contention on DDR) on a clock that is the core's cycles so far, at the end
of the instruction's issue, every access of one instruction at the same time (as
`TimingModel::post` does: a later access of the instruction to a line its first one missed waits
for the whole fill). An access that goes through the interpreter's `load` or `store` (a
helper, the slow path, tier 0, a pinned call-out) is priced there, and the helper takes the
price off the budget in `ctx` (`drain_timed`), which translated code reloads after the call, and
adds it to CYCLES where the code keeps CYCLES in `Regs` (Cranelift; the pinned tier leaves CYCLES
to the dispatcher, `Ctx::cyc_live`).

A page the CPLBs make write-back cacheable (for loads, write-through too) may be accessed
directly: the map grants it with `map::T` (and `map::B` for data cache block B), and translated
code tests the model's tags inline (`TimingModel::data_view`, through `Ctx::dtags`, `ddirty`,
`dfill`): when one of the set's two ways holds the line (for a store, dirty) and no fill of the
line is in flight, the model would charge nothing (D-DCACHE-HIT is 0) and change nothing (the
caches replace round-robin), and the access goes on at `arena + addr`. Otherwise the pinned
tier calls `timed::h_price` for the price and then makes the access itself (its value scratch
kept in `Ctx::pin_save` across the call); the Cranelift tier calls its helper. A push or pop of
several registers probes every access, in the interpreter's order. L1 data pages stay plain.

**Instruction fetch (exact pricing).** A block outside L1 instruction memory has a fetch check at its entry
(`timed::FetchCheck`): for each 32-byte line it spans, the instruction-cache slot that held it
when the block last fetched, and that slot's count (`TimingModel::fetch_gens`: a count per slot
that moves at every fill or IFLUSH of the slot and at a change of cacheability, `Mmu::inst_epoch`,
plus one that moves at every fetch of uncached code). While no count has moved, every line hits
again at no cost; otherwise `timed::h_fetch` prices the block's fetch (`TimingModel::fetch_range`:
F-FETCH-DDR and F-FETCH-L2 with DMA contention, uncached fetches) and notes the slots. Tier 0
prices each entry the same way.

**Loops and line fills (exact pricing).** A block that is its own hardware loop (its last
instruction a loop bottom whose top is the block's first, as the translator has seen run) is
priced with the stalls one pass takes from the previous pass's producers: the block issued twice,
the second pass's extra cycles charged before its first instruction (`timing::timeline_loop`).
A load's line fill does not block the core (`docs/timing_model.md`, item 5), so the block's
timeline also records, per load, the cycles to its first reader in the block (or to the block's
end, or none for a loop whose loads nothing reads); the model keeps them by pc
(`TimingModel::note_slack`) and a load's run-time price waits only for the arrival its slack does
not cover. `LSETUP`, its two skipping forms and the cache-control instructions go through the slow path on this form
only (the estimate keeps them compiled),
where the model charges the costs that depend on run-time values: the first loop-back or exit
by the loop's count and shape (`TimingModel::lsetup_cost`) and `FLUSHINV` by whether the line is
held (`TimingModel::cache_op`), through `timed_extra`. The boot ROM's routines, served by the
ROM model at no cycles, take the time the model gives them on this form (`Cpu::service_cycles`,
`B-ROM-DIV`).

**Left out** (the static figure's limits, `timing::block`, and what the run-time pricing does not
see): hazards whose producer is in an earlier block (but for a block that is its own loop),
SSYNC and CSYNC draining earlier stores, L1 data accesses (D-SUBBANK, D-CROSSED, DMA on L1), the
loop buffer and F-TRAILER. The branch predictor's table is modelled with `timing-fetch`
(`BR-BP-TABLE`), but not a second taken branch in one 64-bit line.

**Measured** (the OS on the stress kit's scenarios, ten guest seconds from a snapshot, load %
master / slave, against the model tier with the fetch and data models; machine, engine-organ and
engine-dissolve fitted the estimates, engine-axis and project were held out):

| scenario | estimate | full model |
| --- | --- | --- |
| machine | 82.3 / 81.1 | 81.7 / 80.6 |
| engine-organ | 37.8 / 86.2 | 38.1 / 85.0 |
| engine-dissolve | 40.4 / 83.2 | 41.8 / 82.6 |
| engine-axis (held out) | 60.7 / 85.1 | 59.0 / 84.6 |
| project (held out) | 65.4 / 61.7 | 68.0 / 62.8 |

These are with the master's `EST-DATA-HIT` at its fitted 0. The default is 12, so that the OS
board boots on the timed tier (`docs/devices/bridge.md`, "The quantum near the bridge"); that
raises the master's figures a little and is not yet remeasured.

Within 4 % on every core of every scenario. Speed, by host instructions over four guest seconds of
machine: 18 % more than untimed with the table looked up at every access (a fixed average per
access instead: 9.5 %), about 0.85 of untimed in wall time; the line map takes about a tenth off the
timed tier's host instructions there. The exact pricing matched block mode to 0.1 % on machine
(81.1 / 80.6) at 0.54x.

The wait-loop fast-forward (below) runs under the estimate, on the pinned tier, exactly: the same
run as with it off (`docs/wait-loops.md`, "Under timing"); it stays off under the exact pricing.

### Turns in pinned code

A run may be given many turns (`Cpu::run_turns`, [interfaces.md](interfaces.md), "Turns run
together"). `run_blocks` goes on with the next one where a turn ends in it. Pinned code does so
itself: where a timed block's stop check, its specialised loop's, or the entry's budget test would
leave because the turn is over, the cold path first calls `pin::PinTier::turn_stub`. The stub finds
the next turn with a cycle left at the count reached (a block may overrun several whole ones), adds
its cycles to the budget register, `Ctx::run_budget` and `Ctx::soft`, counts it and the overrun, and
the code goes on at the place it would have left; with none left, nothing has changed and it leaves
as in a single turn. The dispatcher lends the turns at the entry (`Ctx::turns`, no more than `CAP`
holds) and accounts them after it. It lends none when the bus says the run is over already
(`Bus::turns_over`) or while the timing model has DMA traffic to decay at each turn's start; a
helper whose access ends the run takes back what is left (`drain_timed`).

An MMR access that ends the turn does the same in its helper (`pin::turn_after_mmr`): it begins the
next turn, polls the interrupt lines as a turn's start does, and the code goes on at the next
instruction as at a block's start. The access itself, when it is a word of a system MMR in
supervisor mode, takes a short path (`pin::sys_mmr`, `Interp::sys_mmr_word`, `Bus::mmr_word`): the
steps of the general one without those such an access cannot need.

### Running ahead

`Translator::lead` (`translate/ahead.rs`) is `Cpu::run_ahead` ([interfaces.md](interfaces.md), "A
core that runs ahead"). The run is an ordinary one in the pinned tier. When the caller does not give
the turns it has turns of one cycle, so that each place where a turn could end is seen; the pinned
code's turn stub passes them all at once (`Ctx::ahead`).

- **Where it stops.** A plain access that is not to RAM leaves pinned code for `p_mem` anyway: there
  the run asks `leaves`, and stops before the access unless the bus allows it. The call-outs ask by
  the plan's addresses or, where it does not give them, by the pointer registers. Other blocks run
  instruction by instruction.
- **The rest of a block.** The stop can be inside a block, whose price is one for the whole. What is
  left (`Rest`) runs first in the next run, instruction by instruction, at the block's price and with
  the exits its compiled code has. A turn that goes on from there may have no cycle left; the rest is
  still its own.
- **An MMR read inside a block** ends a turn whose cycles were used up before it, and the dispatcher
  then begins a block after it; another turn goes on in the block, and the two can cost different
  cycles ("Static costs"). So only a run that knows its turns makes one.
- **Events.** A turn that begins where the last one ended takes a pending event first; one that goes
  on in a block does not see it. A `Rest` that begins where a turn may have ended gives way to a
  pending event (`take_rest`): none was there when the turn that goes on began.
- **Known limit: one instruction with two outside accesses.** A wide instruction can access cacheable
  DDR or L2 with one slot and an MMR or a window with the other. Pinned code prices the first access
  before it leaves for the second, and the second's time includes that price. When the run stops
  between the two, the interpreter makes the second in the next run, and its time does not include
  the first's price: the device sees it earlier by up to that price (71 cycles for a miss). The
  cycles charged are the same. The same happens without a run ahead when the page of the first access
  is not in the map yet.
- **Known limit: the exit of a slow branch.** Pinned code does not charge the exit of a branch it
  leaves to the interpreter (`RTX`, or a loop setup that skips its loop), the other tiers do. So
  which tier runs it shows in the cycles, in turns too.

## Wait loops

The dispatcher fast-forwards guest loops in a proven steady state: at a run's first dispatch it
may witness one trip of a loop on the interpreter (through the dispatcher's own per-instruction
checks), and when the trip leaves no lasting effect it skips the whole trips that fit before the
soft budget, accounting their instructions, `CYCLES` and hook events; a proof of a steady trip is
kept at its anchor's block and checked again at later dispatches. The run still ends at the
instruction it would have ended at: after the skip `n < soft`, so the turn-end rule above decides
as before. The rule, its proof obligations and why nothing outside the core can change inside a
run are in `docs/wait-loops.md` (code: `translate/wait.rs`, `crate::waitloop`). Not translator
state: a run with `EMU_XY_WAITLOOPS=off` is the same run (`tests/wait_loops.rs`).

## Unsafe

`cpu-bf` has `#![deny(unsafe_code)]`; each site below carries `#[allow(unsafe_code)]` and a safety comment.

| Site | What | Why it is sound |
| --- | --- | --- |
| `helpers::h_load`, `h_store`, `h_slow`, `h_sys` | dereference `ctx`, `ctx.tr`, `ctx.bus` | called only from translated code entered by `Translator::run_translated`, which built the pointers from its own `&mut self` and `&mut dyn Bus` and uses neither until the call returns |
| `jit::Jit::new` | `transmute` the trampoline's code address to a function pointer | the function was defined with that exact signature in the same module, which keeps it mapped for its lifetime |
| `jit::Jit::run` | call the trampoline | the caller's obligations: live `ctx`/`regs`, an entry address of a live block of this module, no Rust reference into the translator or bus held across the call |
| translated code's reload of the chain state (`emit::reload_chain`, no Rust `unsafe` but a host memory access) | read `ctx` at the address in the code (patched at install, "The persistent code cache"), and `regs` from it | the address is the translator's `Box<Ctx>` (the `ctx` slot is patched with this translator's own, in `Jit::patched`), allocated once in `Translator::new` and never replaced; the module that holds the code belongs to the same translator and is freed with it; `ctx.regs` is set before every entry (`run_blocks`) |
| `jit::Jit::free` | `JITModule::free_memory` | only from `flush`, between runs, after every block has been dropped |
| `Translator::run_translated` | erase the bus reference's lifetime into `ctx.bus` | the pointer is used only during the call, while the borrow is live, and overwritten before the next entry |
| `interp::ram::RamView::read`, `write` | read or write guest RAM through a `RamWindow`'s host pointer | the window came from the bus at the start of the run in progress and is dropped before it returns; the access lies inside it; no bus method (and so no reference to the bytes) is running (`docs/interfaces.md`, "Host pointers into RAM") |
| `bus::ram::RamBuf`, `GuestArena` (crate `bus`) | reserve the 32-bit guest space once (`mmap(PROT_NONE)` on unix; `VirtualAlloc(MEM_RESERVE)` under `cfg(windows)`, type-checked but not yet run, `docs/building.md`) and commit each region at `arena + base`, or own a region's bytes through a raw pointer from `Box::into_raw` where no reservation can be made; hand out `&`/`&mut` slices and the base | the reservation lives (`Rc`) until the last region of it is dropped, a region is never resized or moved; slices borrow the `RamBuf`; the base keeps the root's provenance |
| `SystemBus::ram_windows` (crate `bus`), `cpu_api::RamWindow::new` | build windows from the region buffers | `RamWindow::new`'s contract: valid for its length until the run that asked returns, writable only where `write_checked` is the bytes |
| `helpers::h_slow` | store the mode's map addresses in `ctx.map` and `ctx.pin_map` after the instruction | as the other `ctx` dereferences; the maps are boxed slices the translator owns and never resizes |
| `map::Lines::new` | turn a zeroed `Box<[u8]>` into a `Box<[AtomicU8]>` | the two have the same size, alignment and valid values, and the box's ownership passes through the pointer once |
| the pinned tier's line map (`emit::line_probe`, `PinTier::line_stub`, no Rust `unsafe` but host memory access) | read and write the line map's bytes and the table of recent lines | an index is a 32-bit guest address shifted right by 5, under the map's 2^27 bytes a mode, or a line number from the table, tested against the empty slot's; both live as long as the translator, and are used only on the thread that runs the code |
| translated loads and stores (`emit::map_probe`, `in_page`, no Rust `unsafe` but host memory access) | read or write guest RAM at `ctx.arena + addr` when the page's byte in `ctx.map` has `R` (`W` for stores), or `R_IN`/`W_IN` and the access lies wholly in its 1 KiB page | a bit is set by `h_load`/`h_store` only (`Translator::map_fill`) after the helper's own access to page `p` succeeded with no hook, no timing model, outside the MMR space, granted by the CPLBs, in a window at `arena + base` (writable, for stores) and, for stores, outside every 4 KiB page holding a block; `R`/`W` also need `p + 1` in the same window (and, for `W`, outside a code page), so an access of up to 4 bytes starting in `p` stays where the interpreter would have accessed it; otherwise the page gets only `R_IN`/`W_IN`; the map is emptied when the CPLB registers, the window set, the hooks or timing change and on `flush`, and `W`/`W_IN` are cleared on a block's code pages and the page before when the block is registered (`translate/map.rs`; `docs/interfaces.md`, "Host pointers into RAM") |
| `Translator::link_cell` | read a `Cell` through the address translated code stored | cells live in a `Box<[Cell]>` that never moves; the owning block is alive or in the graveyard, which is emptied only at the next dispatcher iteration |

Loads, and stores the store barrier follows, that fall in a RAM window the bus offers go through the window's host pointer; every other access goes through `Bus`. `SystemBus` commits its regions at `arena + guest address` in one reserved 4 GiB span (`bus::ram::GuestArena`), so every window has the same `host - guest`. Translated code reaches the windows without a call through a per-mode page-flag map, one byte per 1 KiB page (`translate/map.rs`): a hit is `lsr; ldrb; tbz; ldr [arena, addr]`, for a page the helper has already accessed under the same CPLBs, windows, mode and hooks; anything else calls the helper, which does what it did before and may set a bit. Nothing relies on host faults: the unreserved and uncommitted parts of the span are never accessed, and no signal handler is installed.

## Speed

The tight-loop benchmark runs at about a billion guest instructions per second; code that
leaves translated code often runs far slower. The costs that remain are compile time (about
150 µs per block at `opt_level = speed`, which is why the code cache and pre-translation
exist), the slow path for operations with no compiled form (about 150 ns per instruction,
mostly `exec_insn`'s register-file clone and template dispatch), and the bus's MMR path for
code that polls devices. `tests/translate_bench.rs` (ignored by default; run it in a release
build) measures instructions per second on both tiers.

## Differences found between the tiers

Each is now a parity test:
- `cec.s`: an instruction whose exception is delivered to a handler is counted, as `Interp::run`
  counts it (only an exception that ends the run leaves the count alone).
- `smc.s`, with tiering: a tier-0 block that ends on a loop-bottom store runs the store barrier
  before it leaves, so a patched routine is decoded again.

## Open questions

1. **Bundles and the DSP grammar.** Multi-issue bundles `plan_bundle` does not take and the Dsp32 operations not compiled inline go through the slow path.
2. **Slow-path cost.** `exec_insn` clones `Regs` per instruction. A single-slot variant that reads its operands first would cut the slow path roughly in half; it is an interpreter change.
3. **ICPLB changes.** Blocks keep the fetch check of their translation time; a later ICPLB or `L1IM_ICTL` write should flush. spiboot and the bootloader program the CPLBs before enabling them and never change them afterwards, so nothing observed this, but the flush belongs in `core_mmr_write` for `Mmu`'s instruction-side registers.
4. **Compile time** for short-lived code on hosts without the pinned tier: a cheaper first tier (a template or `opt_level = none` build for blocks executed few times, recompiled when hot) is the usual answer.
5. **Fetch hooks**: the `mem` hook sees fetches at translation only (above); if a consumer needs per-execution fetch events it must run the interpreter.

## The pinned-register tier (default on Apple silicon)

On macOS arm64 hosts the translator runs a second tier: an AArch64 emitter
that keeps the guest's data and pointer registers, SP and FP in host registers across blocks,
with flags in the host NZCV, patched direct links and one budget downcount
(`crates/cpu-bf/src/translate/pin/`).
A block is compiled into the tier at its second dispatch, without Cranelift (below); anything the emitter does not compile runs per instruction on the interpreter through
one call-out, so no block is refused. Outputs are identical with the tier on and off (the
corpus, the block harness `tests/pin_tier.rs`). `EMU_XY_PIN=0` turns it
off; other hosts run Cranelift alone. Pinned code is not written to the code cache; it is
emitted again at every launch (about 5 us a block for the fast form).
Pinned blocks link to each other directly, past the dispatcher's trap check, so the tier runs
only while the `Debug` and `Step` trap slots are empty: with a debugger breakpoint set, or
during a single step, the Cranelift tier runs (slower) until they are
cleared (`tests/traps.rs`, `the_dispatcher_refuses_to_link_a_cell_into_a_trapped_address`).

These stay in pinned code rather than leave it or run on the interpreter:

- **ROM services in the run.** A block whose last instruction calls an address the `Rom` trap
  slot holds (known at promote) serves it from pinned code (`pin::p_rom`): the dispatcher's loop
  between that exit and its next entry, done in the same order with the same tests, and the
  service through the dispatcher's own `serve_trap`. Wherever the loop would do anything else
  first (end the run, take an event, step a wait-loop witness, compile, enter the precise form)
  the code leaves for it at that point with the loop's state there (`tests/rom_in_run.rs`,
  `tests/rom_in_run_random.rs`). The timed translator's runs do this too, but for the builds with
  exact prices ([rom.md](rom.md), "Services without an exit"). A static `CALL` of a routine that only
  computes (`Cpu::set_pure_services`) does not need that loop: the code calls the function through a
  leaf thunk with R1:R0 and R3:R2 as its arguments and results, and goes on over a link to the block
  at the return address (`pure_call`). It does so while `ctx.pure` is set, at the entry, by the
  conditions of `serve_trap`, and counts the calls there. A call at a loop bottom, whose return
  address is not static, goes the long way.
- **Light call-outs.** Calls that read and write none of the pinned state go through a leaf thunk
  that keeps only the caller-saved pinned registers, NZCV and x30 on the host stack: the
  `func_entry` hook (`p_entry`), `RTI`/`RAISE`'s `h_sys` (`p_sys`), and a lone plain load or store
  whose probe misses the map (`p_mem`: `h_load`/`h_store` with the address and value as
  arguments, the rest of the instruction in pinned code; MMR polling is the common case).
- **Inline forms.** Every 32 x 32 row (`A1:0` accumulation with 72-bit saturation, every M32MMOD
  mode, the 32- and 64-bit extractions) and every `Dreg = Dreg * Dreg` mode; `RTI`, `RAISE` and
  `IDLE`. x30 is a sixth scratch register and the 16-bit MACs keep their saturation flag in x8's
  V bit, so the hot 16-bit MAC bundles with two loads compile inside specialised loops too,
  the accumulator-only form (`A0 += R0.L * R1.L`, P clear, default mode) among them.
- **Multiply loops held in registers** (`pin/emit/held.rs`). A hardware loop of one instruction, a
  16-bit MAC into one or both accumulators with one or two loads (a filter's inner loop), keeps
  the accumulators, the index registers and their bounds in host registers from pass to pass, where
  the ordinary pass goes through `Regs` and waits for its own stores. The registers the multiply
  writes, V and VS are set once at the end: no pass reads them, and VS remembers whether any pass's
  sum did not fit 32 bits. A pass runs in this form only if it would take the ordinary pass's hot
  path throughout: 3 to 130 passes left with accumulators of at most 38 bits (they then cannot leave
  their 40), both map bytes as at the entry (allowed, and priced or not), and the whole pass in the
  budget. Otherwise the state is stored and the ordinary pass goes on, with nothing of that pass
  charged or done. The instruction stores nothing and calls nothing, so nobody else changes the map
  or the budget meanwhile. Host registers beyond the scratch ones are lent by guest registers the
  loop does not touch. Builds with exact data-side prices do not use it. `tests/held_loops.rs` runs
  random ones against the interpreter and, with prices, tier 0.

Warm-up and layout: the tier has no warm-up tier of its own.

- **Second dispatch, no Cranelift.** While the tier would run a block (it is on, no timing model,
  the `Debug` and `Step` slots empty: `Translator::pin_takes`), the block runs once in tier 0
  and is compiled into the tier alone at its second dispatch (`PIN_AFTER`; `EMU_XY_PIN_AFTER`
  overrides it, for measuring), with its plans kept. Cranelift compiles such a block only if it
  must: after a decline (an ASTAT the trampoline cannot hold, AC0 differing from AC0_COPY), when
  the block runs in tier 0 and is promoted at its `TIER_AFTER`th dispatch there, and while a
  breakpoint or step is armed, when the Cranelift tier runs everything as before. Such blocks
  are not installed from the code cache at first sight either; the cache, `precompile` and promotion at first sight
  serve the Cranelift tier (`EMU_XY_PIN=0`, other hosts, debugger sessions) as before.
- **Precise forms when needed, out of the way.** A block's fast form is emitted at its compile;
  its precise form (budget tails) at the first tail that needs it, into a cold region of the
  code buffer (`pin/mod.rs`, `code::COLD`): the hot region holds the stubs and the fast forms
  only. The buffer's two regions lie within a branch's reach of the stubs; when either is nearly
  full the dispatcher flushes (`Translator::pin_full`). `EMU_XY_PIN_PRECISE=eager` emits each
  precise form right after its fast form (for measuring the layout).
- **The load-time walk** (`walk.rs`). After a restore, before the first instruction, the
  translator discovers what the restored state leads to (the pc, the return registers, the loop
  tops, the event vectors, and the function pointers in the small RAM windows, prologue-filtered
  as `precompile`'s scan) through its own discovery and compiles it into the tier, a function
  depth first with its calls queued after it, so its fast forms lie together (layout by
  function). It reads only the plain RAM windows, restores the instruction CPLB status a refused
  fetch records, and does not run under a memory hook or a wait-loop witness. `EMU_XY_PIN_WALK=0`
  turns it off. It does not find the code a restored task switch resumes (return addresses in
  task contexts in DDR); seeding saved return addresses is not done (data taken for
  code would make the guest's stores take the barrier's slow path).
- **`EMU_XY_WARMPROF=PATH`** writes, per core (`PATH.0`, `PATH.1`), the host time spent per guest
  millisecond in discovery, tier 0, Cranelift compiles, cache installs, pinned compiles and the
  walk (diagnostics; `warm.rs`). `EMU_XY_PRECOMPILE_PIN=1` makes `emu-xy precompile` also emit
  every full block its pass finds into a scratch pinned tier and report the time and code bytes
  (measuring only; nothing of it is kept).
