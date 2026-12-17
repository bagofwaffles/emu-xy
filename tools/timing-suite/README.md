# The timing suite

Small Blackfin+ programs that measure, in `CYCLES`, each rule of the timing model
(`docs/timing_model.md`), on an OP-XY and in emu-xy, with one table to compare them.

- `benches.py`: the benchmarks. Each row names the rule it checks, a kernel pattern with the effect,
  a control pattern without it, and where the code runs (L1 instruction SRAM, L2 or DDR).
- `harness.S`: the routine that runs them, called as `uint32_t f(uint32_t mode)`.
- `suite.py`: generates the kernels, builds `build/suite.bin`, runs it in emu-xy or on a unit, and
  compares.

## What a figure means

Kernel and control run the same hardware loop, `iters` trips over `k` copies of their pattern, with
interrupts off and from the same kind of memory. The figure is

    (kernel cycles - control cycles) / (iters * k)

the cycles the pattern's effect costs, using the least of `reps` runs (the first run is kept too, in
the results files, for cold caches and an untrained predictor). The `PRM` column is the figure the
PRM's number predicts; `-` where the PRM gives none. A rule's own value ("cycles beyond one") is
the figure less the pattern's issue cycles (`issue` in `benches.py`).

## Modes

`mode` is the routine's argument: bit 0 sets `SYSCFG.BPEN` and writes `BP_CFG = 0x02778001` (the
value the OS writes), bit 1 sets `SYSCFG.MPWEN`, bit 2 clears the predictor before each run, bit 3
runs only the benchmark in bits 8-15.

| Mode | Name | What |
| --- | --- | --- |
| 3 | `bp-on` | the unit's configuration: `SYSCFG = 0x306`-style, branch prediction and posted MMR writes on |
| 2 | `bp-off` | static prediction (the PRM's static branch figures) |
| 7 | `bp-cold` | prediction on, the predictor cleared before every run |

## Build

Needs the Blackfin+ GNU binutils (`bfin-elf-as`, `-ld`, `-objcopy`, `-nm`). Set `BFIN_GNU_BIN` to
their directory.

```bash
python3 -I tools/timing-suite/suite.py build
```

The image is linked at `0x89F00000`, where the test OS's monitor loads routines. Kernels placed
`l1` run in place from DDR through the instruction cache: the least of the repetitions is a warm
run, and a cache hit costs what L1 SRAM costs (PRM p. 7-38). Kernels placed `l2` are copied to
`0x08021000` first, written back from the data cache and flushed from the instruction cache. (An
earlier version copied kernels into L1 instruction SRAM under `L1DM_DCTL.ENX`; on a unit with the
data cache on that never returned, and `ENX` is not used now.) The routine saves and restores every L1 and L2 area it uses, its
SP while the kernels run is in L1 scratch, and SYSCFG, `BP_CFG`, `L1DM_DCTL` and the core timer's
period are put back before it returns.

## In emu-xy

```bash
python3 -I tools/timing-suite/suite.py emu --mode 3
```

runs `emu-xy cost call` (built with `timing-fetch,timing-data`): the image at its address, the
routine called with the mode, the results read back from memory. `--unit FILE` first writes the
configuration a unit run recorded (the CPLB descriptors, `ICTL`, `DCTL`) into the routine's
preset table, so the caches are set up as they were on the unit. `EMU_XY` names an `emu-xy`
binary to use instead of `cargo run`.

## On a unit

The unit runs waffle-boot's test OS with its USB monitor (`waffle-test-mon.ldr`; waffle-boot's
wiki, "Test OS"), which can load a routine into the master's DDR and run it under a watchdog. It
can be started from RAM over the host link (`hostlink.py ram-boot`), so nothing is written to the
unit; switching the unit off and on brings back its normal start.

```bash
export WAFFLE_BOOT_DIR=/path/to/waffle-boot        # for tools/testos_mon.py
python3 -I tools/timing-suite/suite.py unit --mode 3          # all benchmarks in one call
python3 -I tools/timing-suite/suite.py unit --mode 3 --one    # one call each, to find a fault
```

`TESTOS_PORT` names the serial port if the monitor does not find it.

## Compare

```bash
python3 -I tools/timing-suite/suite.py compare build/emu-bp-on.txt build/unit-bp-on.txt
python3 -I tools/timing-suite/suite.py all --unit 'build/unit-{mode}.txt'   # every mode, one command
```

`all` builds, runs emu-xy in every mode (replaying the unit's configuration where a unit file for
that mode exists) and writes `build/compare-<mode>.txt`.

## Results

`results/unit-<mode>.txt`: the first unit run (2026-12-02; OP-XY master, waffle-boot 0.9.57's test OS
with its monitor, started from RAM). `results/unit-config.txt`: the configuration the routine found
there: SYSCFG `0x306`, `BP_CFG` `0x02778000`, instruction cache on, both data blocks as cache, DDR
and L2 cacheable. `suite.py emu --unit results/unit-bp-on.txt` replays that configuration.

## Not covered yet

- The second processor (slave): the test OS's monitor reads and writes its words over the bridge
  but cannot run a routine there.
- Instructions this assembler does not know (32-bit MACs into the accumulators, exclusive loads
  and stores, `LSETUPZ`, `JUMP.XL`): `B-EXCL`, `LOOP-SKIP`.
- Event entry and return (`EVT-ENTRY`, `BR-RTX`), DMA against the core (`DMA-*`), a branch to an
  instruction spanning two fetch lines (`F-TRAILER`), crossed misaligned accesses (`D-CROSSED`).
