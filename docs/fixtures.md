# Oracle fixtures

A fixture records how one firmware function behaved in a reference run: for every case, the
state the function started from, what the stubbed callees did, and everything observable at the
end. A CPU implementation that offers `crates/oracle`'s `FixtureCpu` interface is driven through
each case by `crates/oracle` and compared with the recording.

The fixtures, and the reference runs they come from, are produced by the maintainers' own tools
and are not public. Those tools run each function in the maintainers' reference emulator under
a comparison harness, called the function oracle below; the rules named on this page are that
harness's, and the runner here applies the same ones. In those runs each original function was compared with a
candidate built from source with GCC, under a per-function spec (`cases.json`) that lists the
cases and the comparison options; a fixture keeps the original function's side.

A fixture contains the device's code and data (the bytes each case touched), so fixtures live under `$OPXY_IMAGES/fixtures/`, never in this repository; tests
that need them report themselves skipped when they are absent.

## Layout

```
$OPXY_IMAGES/fixtures/
  manifest.json                 functions, case counts, coverage and the rules per track (oracle-run manifest)
  <track>/program.json          the reference's program the track ran on: its function entries and memory blocks
  <track>/<function>.json       one fixture per function (the spec's directory name)
```

A track is a named group of functions verified against one program image (the main image, or
the INIT stage). A function verified on two tracks has two fixtures.

## Conventions

- JSON, written by Gson's streaming writer; keys may come in any order.
- Addresses and register values are hex strings without `0x`, addresses zero-padded to 8 digits.
  Byte runs are `{"addr": "<8 hex>", "hex": "<2 hex per byte>"}`. Counts are JSON numbers.
- `"version": 1` at the top of every file; a reader refuses another version.
- Register names are the fixtures' register names (`R0`, `P5`, `SP`, `FP`, `RETS`, `LC0`,
  `IMASK`, `CYCLES`, ...).
- "The frame" is `[frame_lo, stack_top + 12)`: the function's own stack and the caller's R0-R2
  shadow area, which the oracle never compares. `stack_top` is `8fff0000`, `frame_lo` is
  `8fef0000`, and the run ends when PC reaches `magic_ret` (`8ffffff0`, the RETS the function
  was entered with).

## `program.json`

```
{ "version": 1, "program": "s0_11a00000.bin", "language": "Blackfin:LE:32:BF70x",
  "blocks": [ {"name": "L1_11a00000", "start": "11a00000", "end": "11a0c000", "initialized": true}, ... ],
  "entries": [ "0803c678", ... ] }
```

`entries` are every function entry of the program. During a run, every entry except the function
under test and the case's `real` list is a **stub**: when PC reaches one, the runner logs the call
and applies its recorded effect instead of executing anything there.

## A function fixture

```
{ "version": 1, "track": "cybt", "function": "CyBtldr_FromAscii", "entry": "11a09e28",
  "program": "s0_11a00000.bin", "ret_bits": 32, "max_steps": 40000,
  "stack_top": "8fff0000", "magic_ret": "8ffffff0", "frame_lo": "8fef0000",
  "body_range": ["11a09e28", "11a09e7e"],      the function's body (code addresses)
  "body": ["11a09e28", "11a09e2a", ...],       its instruction addresses (coverage denominator)
  "rules": { ... },                            see below
  "cases": [ ... ],                            see below
  "image": [ {"addr", "hex"}, ... ],           program-image bytes some compared case touched, initial values
  "coverage": ["11a09e28", ...],               body instructions the recorded runs reached
  "summary": {"cases": 270, "compared": 221, "skipped": 49, "cov": 38, "body_instrs": 38, "sys_kinds": {...}} }
```

`image` holds only bytes that some compared case read, wrote or fetched (the function's code, the
code of callees run for real, the data it reached), with the value the program image gives them (zero
for uninitialized blocks and unmapped addresses, as in the reference emulator). Nothing else of the
image is in the fixture.

### `rules`

The spec's options verbatim (every key of `cases.json` except `cases`, `blob`, `cand`, `orig`,
`redirect`, `redirect_keep_regs`, `cov_of`, `cov_list`), so each rule keeps the oracle's name, plus what the fixture derives from them:

| key | meaning |
| --- | --- |
| `blob_range` | `[lo, hi)` where the GCC candidate's blob was mapped in the oracle's candidate run. Nothing is mapped there in a fixture, but the range is excluded from string reads under `arg_str_now`, from the masked-region access sets and classified as `code` by `sys_log`, exactly as in the recording |
| `rom_entries` | with `rom_model`: ROM entry address to routine name (the oracle's table plus the spec's `rom_extra`) |
| `defaults_applied` | the default options the reference run merged under the spec |
| `spin_regs` | the base registers of the reference emulator a spin/idle halt snapshot compared |
| `callee_args`, `printf_args` | argument-word counts per stubbed callee; the runner reads that many words at a call (R0-R2 then `[SP+12]...`) |

Rules the runner applies (all from the oracle, nothing added): the frame exclusion; `own_stack_args`;
`same_value_writes_ok`; the string-pointer rule for call arguments and `ret_str` for R0;
`arg_str_now`; `mem_str_ptrs`; `mem_frame_ptrs`; `frame_arg_bytes`, `frame_arg_deref` and
`frame_bytes_frame_ptrs`; `regs_compared`, `preserve_regs`; `mmr_log`, `mmr_log_core`,
`read_seq_log`, `cache_ops_log`, `idle_log`, `emuexcpt_log`, `call_seq_log`, `delay_loop_log` and
`sys_log` (the compared sequence); `cycles_per_read`; `spin_halt` and `idle_halt`; `ret_bits`;
per-case `expect` and `expect_ret`. The `hwloop*` rules and `cache_ops_nop` are repairs and no-ops
for the reference emulator: a real core runs hardware loops itself and executes cache operations as
no-ops with their post-increments.

One check is **stricter** than the oracle's: modelled ROM calls are compared by entry and inputs
(see `result.rom`). The oracle leaves them out because the GCC candidate uses libgcc instead of
the ROM; a CPU running the same original code must reach the same ROM entries with the same
arguments.

### A case

```
{ "index": 7, "status": "ok",
  "regs": {"R0": "d3286045", "R1": "88f00000", ..., "SP": "8fff0000", "FP": "8ffe0000",
           "RETS": "8ffffff0", "L0": "0", ..., "LC0": "0", "LC1": "0", "IMASK": "881f"},
  "args": 4,                      argument words (R0-R2, then stack words): sizes the own-argument window
  "max_steps": 40000,
  "real": ["11a08768", ...],      optional: this case's real callees (replaces the rules' list)
  "read_seq": {"200d0204": ["0106", "0006"]},   optional: scripted values of successive loads
  "expect": [{"addr", "hex"}], "expect_ret": "0x3",   optional: the case's independent oracle
  "mem": [ {"addr", "hex"}, ... ],   the case's own initial bytes (its mem, its stack arguments), touched part
  "result": { ... } }
```

A case whose original run did not complete in the oracle (`"status"` is the reason: a runaway, a
fault, a ROM division by zero, an unhonoured ZSKIP) has nothing else: the oracle compared nothing
for it, and neither does the runner (it counts as SKIP).

**Initial state**: every register in `regs`, every other register zero; memory is `image` then
`mem` (later bytes win), everything else zero; PC is the fixture's `entry`.

### `result`

The observable outcome, the oracle's `Run`:

```
{ "status": "ok", "steps": 1234, "end": "return" | "noreturn" | "idle" | "spin",
  "r0": "3", "r1": "0", "r0str": "<hex>",          r0str only under ret_str
  "saved": {"R4": .., "R5", "R6", "R7", "P3", "P4", "P5", "FP", "SP", <regs_compared>..., "IMASK"},
  "preserve_bad": [], "oracle": [], "frame_ptrs": 0,
  "writes": [ {"addr", "hex"}, ... ],                final value of every byte written outside the frame
  "str_words": {"<addr>": "<hex>"},                  mem_str_ptrs: written words that point at strings
  "seq": ["sys cli imask=881f", "mmr w 2004000c/4=1", "sys masked r=... w=...", "sys call 11a01f32", ...],
  "calls": [ { "pc": "11a01f32", "args": ["0", "88f00000", ...], "content": [null, "<hex>", ...],
               "frame_bytes": [...], "data": "<hex>",
               "effect": {"r0": "0", "r1": "0", "cycles": 8000000, "noreturn": true,
                          "writes": [ {"addr", "hex"}, ... ]} }, ... ],
  "rom": [ { "pc": "04020610", "op": "u32_div", "step": 61,
             "in": [R0, R1, R2, R3, P0], "out": [R0, R1, R2, R3, CC], "next": "11a03f04",
             "writes": [ ... ] }, ... ] }
```

- `seq` is the cache-op / MMR / system-instruction sequence with the oracle's entry strings.
- `calls` is the ordered stub-call log: callee, argument words, per argument the NUL-terminated
  bytes it pointed at (the string-pointer rule), the bytes behind in-frame pointer arguments
  (`frame_arg_bytes`), the data a `disk_write` received. `effect` is what the stub did: the return
  registers it set (absent: left alone, `stub_keep_r1`/`stub_keep_r0r1`), the cycles it consumed
  (`cycles_per_call`), whether it ended the run (`noreturn`), and the bytes its side effect wrote
  (`disk_read`, `store`, ... at the addresses the recorded arguments named). A runner applies the
  effect when the CPU reaches that call; if the CPU reaches a different stub than recorded the run
  cannot continue and is reported as `candidate: diverged: call k pc X vs Y`.
- `rom` is the sequence of modelled ROM routine calls with their inputs, outputs and memory writes;
  a runner applies `out`, `writes` and `next` at the entry instead of executing ROM code.

## The runner

`crates/oracle` (`FixtureCpu` in `src/cpu.rs`, the loop in `src/harness.rs`, the rules in
`src/diff.rs`). `report::run_fixture` drives a CPU through every compared case and returns
the oracle's per-case lines (`PASS`, `FAIL` with the first differences, `SKIP`) and summary
(`orig-vs-cand: pass= fail= skip= cfault= cov=`). `oracle-run compare` applies the same rules to a
result file produced elsewhere, such as a reference replay.

A reference replay drives the reference emulator through the fixture alone (initial state and stub
effects from the fixture, not from the original spec) and writes per-case results in the
`result` schema; any instruction read of a byte the fixture did not provide is reported, so the
replay also checks the fixture's completeness. `oracle-run compare-all <fixtures> <replays>`
compares a whole set of replays; `oracle-run mutate` makes the negative control (one body instruction turned into
NOP in `image`).
