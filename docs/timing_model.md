# Timing model (`cpu-bf::timing`)

The model prices every instruction the interpreter executes and gives the translator tier (`docs/translator.md`) a static cost per block.

**Calibration (2026-12-02, 2026-12-11).** 67 of the 88 rules are measured on a unit: the OP-XY's master, `SYSCFG = 0x306`, with the timing suite (`tools/timing-suite/`, its README; the results in `tools/timing-suite/results/`). 16 matched the PRM and 51 were corrected or had no PRM number; each rule's note names its benchmark and figure, and `timing::tests` holds a test per correction. With `SYSCFG.BPEN` set the forms the predictor handles take a table of measured steady-state costs (`BR-BP-*`); the predictor's own state is not modelled (`BR-DYNAMIC`). A second session measured L2, cold fetch, event entry, posted-write-off MMR writes and DMA against the core; DDR contention from DMA (`DMA-SYSTEM`, 66 a DDR miss at the full rate of a 16-byte MDMA copy, `DMA-DDR-FULL` 501 bytes a microsecond) is applied scaled by the bytes the board's DMA engines move in DDR (`Cpu::note_ddr_dma`, the bus counting device accesses to DDR, a 10 ms decayed rate). The slave measured the same as the master on every benchmark. Not measured yet: the exclusive accesses, a branch to a cold line. Those charge the PRM's number or nothing. No error band is claimed for a whole program yet: the stress kit's comparison is the check.

A second calibration (2026-12-11) used the unit bench's calibration round (the OS's `unit_calibrate` kernels, run on a unit's master and slave and on the emulator's timed tier, compared row by row). It replaced the blocking line fill with the Fill buffers' non-blocking one (item 5), queued stores in the Read/Write buffer, priced `FLUSHINV`, `LSETUP`'s one-instruction loop, the core timer, SEC and DMA registers and the boot ROM's divide, re-measured the `BR-BP-*` table with at most two branches per 64-bit line (the BP predicts two a line, p. 4-15; the timing suite's four a line thrashed it), and measured DDR contention against a paced MDMA0 copy (item 6). The round's second part priced the boot ROM's memcpy, memmove, memset and float and 64-bit routines (`B-ROM-*`: a call's cost, then the copy's words or bytes through the data side), made loads complete in order and a store overwrite its word in the newest Read/Write buffer entry (item 5), and re-measured the DDR fill latency and row change (`MEM-DDR-FILL`, `MEM-DDR-PAGE`, `MEM-DDR-LINE`) from cold pointer chases. The rule count above is the first calibration's; the table below is current.

**Sources.** ADI, *ADSP-BF7xx Blackfin+ Processor Programming Reference*, revision 1.0 (the PRM; page numbers are the PRM's own, `4-14`). The pipeline is in chapter 4 (Table 4-2 and pp. 4-4 to 4-6), branches and prediction on pp. 4-6 to 4-26, and hardware loops on pp. 4-27 to 4-31. Memory is chapter 7: L1, the caches, the Read/Write and Fill/Victim buffers, system and MMR access. The performance monitor's event list (pp. 9-29 to 9-31) names the stalls the core has. Numbers that would rest on the ADSP-BF70x Hardware Reference (HRM) have not been checked against it and are marked "HRM unverified". Nothing comes from the GNU simulator or QEMU.

## Numbers

| Kind | Default | Status |
| --- | --- | --- |
| The PRM states the number | that number | `documented` |
| The PRM states the structure (how costs combine, which unit waits) | applied as stated | `documented` |
| The PRM names the effect but gives no number | **0 extra cycles** | `unknown` |
| A hardware measurement gave it | the measured value (an override still replaces it) | `measured-matches` or `measured-corrected` |

- Unknown means unknown. A number that could be *derived* from the stage table (for example "load data returns in EX1, an address is needed in AC, so a back-to-back load-to-address costs 3 cycles") is a hypothesis. Such numbers are listed under "Hypotheses to measure" below and never used as defaults.
- An override replaces a rule's value: `TimingConfig::set_override(rule, value, status)` in code, or `--overrides FILE` (lines `RULE-KEY VALUE [STATUS]`) for the cost tool. This is how measured values enter and how the tests exercise the hazard machinery.
- An unknown rule that applies is still counted. The report shows how often each one occurred: for a hazard, the back-to-back producer/consumer pairs; for a memory rule, the accesses. That tells a calibration which unknowns matter.

## Rule table

123 rules, grouped by the seven areas of the notes below (the Item column).
- 82 are measured on a unit: 16 `measured-matches`, 66 `measured-corrected` (thirty-six of them added from the measurements: `B-PUSHPOP`, `H-DAG-RAW-I`, `H-DAG-RAW-M`, `H-TO-MAC`, `H-SYNC-STORE`, `H-SSYNC-MMR`, `LOOP-EXIT-FIRST`, the six `BR-BP-*`, `EVT-IRQ-ENTRY`, `H-MMR-SYS-WRITE-WAIT`, `MEM-L2-BEAT`, `F-FETCH-L2`, `F-FETCH-DDR`, `D-WRITE-L2` and `DMA-DDR-FULL` from the timing suite; `MEM-DDR-FILL`, `MEM-L2-FILL`, `MEM-DDR-LINE`, `MEM-L2-LINE`, `D-FILL-BUFFERS`, `D-FLUSHINV`, `D-WRITE-DDR`, `D-WRITE-GATHER`, `D-WRITE-WINDOW-DDR`, `D-WRITE-WINDOW-L2`, `LOOP-EXIT-FIRST-ONE`, `H-MMR-CORE-TIMER`, `H-MMR-SEC-READ`, `H-MMR-DMA-WRITE`, `B-ROM-DIV`, `DMA-SYSTEM-LINE` and `DMA-SYSTEM-STORE` from the unit bench's calibration round).
- 14 are `documented` and not measured; 7 are `unknown` (charged 0); 6 are `estimated`: the timed translator's averages (item 7), calibrated against the full model on the stress scenarios, not measured on a unit.
- `BR-INDIRECT` and `BR-RTS` read "all unconditional branches" as covering indirect jumps and returns; the unit confirmed it with prediction off. `BR-RTX` still rests on that reading.
- `EVT-IRQ-LATENCY` is documented but not applied by the core: interrupt delivery timing belongs to the board.

`emu-xy cost rules --markdown` prints this table from the code (`crates/cpu-bf/src/timing/rules.rs`). The test `timing::tests::every_rule_is_documented` fails if a rule key is missing from this document.

| Rule | Item | What | PRM | Value | Status | Feature |
| --- | --- | --- | --- | --- | --- | --- |
| `B-ONE` | 1 | One instruction per cycle | 4-5, 7-25 | 1 cycles | documented | - |
| `B-PUSHPOP-MULTI` | 1 | Push/pop multiple: one decode cycle per register | 4-6 | 1 cycles per register | measured-matches | - |
| `B-PUSHPOP` | 1 | Push or pop, single or multiple: one cycle more | 4-6 | 1 cycles beyond the registers | measured-corrected | - |
| `B-LINKAGE` | 1 | LINK/UNLINK extra cycles | 4-10, 8-146 | 3 cycles beyond one | measured-corrected | - |
| `B-MAC32` | 1 | 32 x 32 and complex MAC extra cycles | 1-1, 2-24, 4-5 | 0 cycles beyond one | measured-corrected | - |
| `B-TESTSET` | 1 | TESTSET bus-locked transaction | 7-37, 8-162 | 7 cycles beyond one | measured-corrected | - |
| `B-EXCL` | 1 | Exclusive load/store transaction | 7-31, 7-37 | unknown (cycles beyond one; charged 0) | unknown | - |
| `B-BUNDLE` | 1 | Multi-issue: the slowest slot sets the cost | 4-6 | structural | documented | - |
| `B-ROM-DIV` | 1 | Boot ROM integer division routine served by the ROM model | - | 42 cycles | measured-corrected | - |
| `B-ROM-F32-MUL` | 1 | Boot ROM single-precision multiply served by the ROM model | - | 39 cycles | measured-corrected | - |
| `B-ROM-F32-ADD` | 1 | Boot ROM single-precision add or subtract served by the ROM model | - | 51 cycles | measured-corrected | - |
| `B-ROM-F32-DIV` | 1 | Boot ROM single-precision divide served by the ROM model | - | 223 cycles | measured-corrected | - |
| `B-ROM-F32-CMP` | 1 | Boot ROM single-precision compare served by the ROM model | - | 8 cycles | measured-corrected | - |
| `B-ROM-TO-F32` | 1 | Boot ROM conversion of an integer to single precision served by the ROM model | - | 19 cycles | measured-corrected | - |
| `B-ROM-FROM-F32` | 1 | Boot ROM conversion of single precision to an integer or fraction served by the ROM model | - | 17 cycles | measured-corrected | - |
| `B-ROM-DIV64` | 1 | Boot ROM 64-bit division routine served by the ROM model | - | 219 cycles | measured-corrected | - |
| `B-ROM-MEM-CALL` | 1 | Boot ROM memcpy, memmove or memset: a call's own cycles | - | 16 cycles | measured-corrected | - |
| `B-ROM-MEM-WORD` | 1 | Boot ROM memcpy, memmove or memset: issue cycles a word | - | 1 cycles | measured-corrected | - |
| `B-ROM-MEM-BYTE` | 1 | Boot ROM memcpy or memmove: issue cycles a byte when source and destination are not word aligned alike | - | 3 cycles | measured-corrected | - |
| `H-LOAD-USE` | 2 | Load result used by a compute or store-data operand | 4-5, 4-6, 7-26, 7-34 | 0 stall cycles, back to back | measured-corrected | - |
| `H-LOAD-DAG` | 2 | Load result used as an address (DAG) operand | 4-6, 7-26, 7-34 | 3 stall cycles, back to back | measured-corrected | - |
| `H-DAG-RAW` | 2 | Data-side write of a DAG register, then DAG use | 4-6, 9-30 | 4 stall cycles, back to back | measured-corrected | - |
| `H-DAG-RAW-I` | 2 | Data-side write of an I, B or L register, then DAG use | 4-6, 9-30 | 5 stall cycles, back to back | measured-corrected | - |
| `H-DAG-RAW-M` | 2 | Data-side write of an M register, then DAG use | 4-6, 9-30 | 1 stall cycles, back to back | measured-corrected | - |
| `H-DAG-DAG` | 2 | DAG arithmetic result, then DAG use | 4-4, 4-6 | 0 stall cycles, back to back | measured-corrected | - |
| `H-DAG-DATA` | 2 | DAG register written, then read by a data-side operand | 4-6 | 0 stall cycles, back to back | measured-corrected | - |
| `H-COMPUTE-RAW` | 2 | ALU, shifter or move result used by a compute operand | 4-5, 4-6, 9-30 | 0 stall cycles, back to back | measured-corrected | - |
| `H-MAC-RESULT` | 2 | Multiplier result used by a later operand | 4-5 | 0 stall cycles, back to back | measured-corrected | - |
| `H-TO-MAC` | 2 | ALU, shifter or multiplier result used by a multiplier operand | 4-5 | 1 stall cycles, back to back | measured-corrected | - |
| `H-ACC-RESULT` | 2 | Accumulator written, then read | 4-5 | 0 stall cycles, back to back | measured-corrected | - |
| `H-CC-BRANCH` | 2 | CC written, then a conditional branch | 4-14 | 0 stall cycles, back to back | measured-corrected | - |
| `H-SYSREG` | 2 | Sequencer or system register written, then read | 4-3 | 0 stall cycles, back to back | measured-corrected | - |
| `H-CSYNC` | 2 | CSYNC: drain pending core operations | 7-29, 8-158, 9-30 | 14 cycles | measured-corrected | - |
| `H-SSYNC` | 2 | SSYNC: CSYNC plus system write-buffer flush and acknowledgement | 7-29, 8-158 | 11 cycles | measured-corrected | - |
| `H-SYNC-STORE` | 2 | CSYNC or SSYNC right after a store | 7-29 | 7 stall cycles, back to back | measured-corrected | - |
| `H-SSYNC-MMR` | 2 | SSYNC right after a system MMR write | 7-29, 7-37 | 12 stall cycles, back to back | measured-corrected | - |
| `H-MMR-CORE` | 2 | Core MMR read | 7-36 | 0 extra cycles | measured-matches | - |
| `H-MMR-CORE-ORDER` | 2 | Core MMR read waits for prior MMR writes to commit | 7-36 | 3 stall cycles, back to back | measured-corrected | - |
| `H-MMR-SYS-READ` | 2 | System MMR read (non-speculative, SCB, clock-domain crossing) | 7-30, 7-36, 7-37, 3-10 | 47 cycles | measured-corrected | - |
| `H-MMR-SYS-WRITE` | 2 | System MMR write | 7-37, 3-11 | 22 cycles | measured-corrected | - |
| `H-MMR-SYS-WRITE-WAIT` | 2 | System MMR write with SYSCFG.MPWEN clear | 7-37, 3-11 | 43 cycles | measured-corrected | - |
| `H-MMR-CORE-TIMER` | 2 | Core timer register read or write | 7-36 | 2 extra cycles | measured-corrected | - |
| `H-MMR-SEC-READ` | 2 | System MMR read of the SEC | 7-36, 3-10 | 35 cycles | measured-corrected | - |
| `H-MMR-DMA-WRITE` | 2 | Posted system MMR write to a DMA channel's registers | 7-37, 3-11 | 27 cycles | measured-corrected | - |
| `BR-COND-NT-OK` | 3 | Conditional branch predicted not taken, not taken | 4-14 | 0 cycles beyond one | measured-matches | - |
| `BR-COND-NT-MISS` | 3 | Conditional branch predicted taken (bp), not taken | 4-14 | 8 cycles beyond one | measured-matches | - |
| `BR-COND-T-OK` | 3 | Conditional branch predicted taken (bp), taken | 4-14 | 4 cycles beyond one | measured-matches | - |
| `BR-COND-T-MISS` | 3 | Conditional branch predicted not taken, taken | 4-14 | 8 cycles beyond one | measured-matches | - |
| `BR-UNCOND` | 3 | Unconditional direct JUMP or CALL | 4-14 | 4 cycles beyond one | measured-matches | - |
| `BR-INDIRECT` | 3 | Indirect JUMP/CALL through a P register | 4-8, 4-14 | 4 cycles beyond one | measured-matches | - |
| `BR-RTS` | 3 | RTS | 4-6, 4-14 | 4 cycles beyond one | measured-matches | - |
| `BR-RTX` | 3 | RTI, RTX, RTN, RTE | 4-6, 4-14 | 4 cycles beyond one | documented | - |
| `BR-DYNAMIC` | 3 | Dynamic branch prediction (SYSCFG.BPEN) | 4-13 to 4-26, 3-11 | unknown (cycles; charged 0) | unknown | - |
| `BR-BP-JUMP` | 3 | With BPEN: JUMP.L, JUMP.A or CALL to an immediate | 4-13 to 4-17 | 1 cycles beyond one | measured-corrected | - |
| `BR-BP-JUMP-S` | 3 | With BPEN: JUMP.S | 4-13 to 4-17 | 1 cycles beyond one | measured-corrected | - |
| `BR-BP-RTS` | 3 | With BPEN: RTS | 4-13 to 4-17 | 1 cycles beyond one | measured-corrected | - |
| `BR-BP-COND-T-BP` | 3 | With BPEN: conditional branch with (bp), taken | 4-13 to 4-17 | 1 cycles beyond one | measured-corrected | - |
| `BR-BP-COND-T` | 3 | With BPEN: conditional branch without (bp), taken | 4-13 to 4-17 | 1 cycles beyond one | measured-corrected | - |
| `BR-BP-COND-NT-BP` | 3 | With BPEN: conditional branch with (bp), not taken | 4-13 to 4-17 | 3 cycles beyond one | measured-corrected | - |
| `BR-BP-TABLE` | 3 | With BPEN: a predicted form's branch the BP table does not hold takes its static cost | 4-15 to 4-19 | 128 rows of two branches | measured-corrected | - |
| `BR-BP-REPLACE` | 3 | With BPEN: learns of a branch into a full BP row for each one that replaces a held branch | 4-18 | 8 learns | measured-corrected | - |
| `BR-BP-CONFIRM` | 3 | With BPEN: lookups of a newly learned branch before the BP predicts it | 4-15 | 1 lookups | measured-corrected | - |
| `LOOP-BACK` | 3 | Hardware loop-back (zero overhead) | 4-27 | 0 cycles | measured-matches | - |
| `LOOP-FIRST-SOFF` | 3 | First loop-back after an LSETUP whose loop top is not the next instruction | 4-28, 8-131 | 3 cycles | measured-corrected | - |
| `LOOP-SETUP` | 3 | LSETUP extra cycles | 4-28, 9-30 | 0 cycles beyond one | measured-corrected | - |
| `LOOP-EXIT` | 3 | Hardware loop exit (fall-through at the bottom with LC = 1) | 4-28 | 0 cycles | measured-corrected | - |
| `LOOP-EXIT-FIRST` | 3 | Hardware loop that ends on its first pass (LC 1 from the LSETUP) | 4-28 | 4 cycles | measured-corrected | - |
| `LOOP-EXIT-FIRST-ONE` | 3 | Hardware loop of one instruction that ends on its first pass | 4-28 | 10 cycles | measured-corrected | - |
| `LOOP-SKIP` | 3 | LSETUPZ/LSETUPLEZ skipping the loop | 4-27, 8-130 | unknown (cycles beyond one; charged 0) | unknown | - |
| `LOOP-REG-LC` | 3 | Write or pop of LC0/LC1: replay | 4-31 | 10 cycles | measured-matches | - |
| `LOOP-REG-LTLB-ACTIVE` | 3 | Write of LT/LB while the matching LC is non-zero: replay | 4-31 | 10 cycles | measured-matches | - |
| `LOOP-REG-LTLB-IDLE` | 3 | Write of LT/LB while the matching LC is zero | 4-31 | 10 extra cycles | measured-corrected | - |
| `EVT-ENTRY` | 3 | Interrupt or exception entry (pipeline abort and vector fetch) | 4-40, 4-46 | 13 cycles | measured-corrected | - |
| `EVT-IRQ-ENTRY` | 3 | Interrupt entry (taken between instructions, vector fetch) | 4-40 | 15 cycles | measured-corrected | - |
| `EVT-IRQ-LATENCY` | 3 | Interrupt input edge to IPEND, minimum | 4-40 | 3 cycles | documented | - |
| `F-L1-SRAM` | 4 | Fetch from L1 instruction SRAM | 4-5, 7-3 | 0 extra cycles | documented | timing-fetch |
| `F-ICACHE-HIT` | 4 | Instruction cache hit | 7-38 | 0 extra cycles | measured-matches | timing-fetch |
| `F-ICACHE-MISS` | 4 | Instruction cache miss: core halts until the target word returns | 7-6, 7-37 | structural | documented | timing-fetch |
| `F-FETCH-L2` | 4 | Instruction cache line fill from L2, sequential fetch | 7-6 | 0 cycles | measured-corrected | timing-fetch |
| `F-FETCH-DDR` | 4 | Instruction cache line fill from DDR, sequential fetch | 7-6 | 12 cycles | measured-corrected | timing-fetch |
| `F-FETCH-DDR-JUMP` | 4 | Instruction cache line fill from DDR that does not follow the last fill | 7-6 | 64 cycles | measured-corrected | timing-fetch |
| `F-UNCACHED` | 4 | Fetch outside L1 without the cache | 7-37 | structural | documented | timing-fetch |
| `F-TRAILER` | 4 | Taken branch to an instruction spanning two 64-bit fetch lines | 4-26, 7-3 | unknown (cycles; charged 0) | unknown | timing-fetch |
| `F-LOOP-BUFFER` | 4 | Loop buffer: loops of up to four instructions fetch nothing | 4-29 | structural | documented | timing-fetch |
| `D-L1-SRAM` | 5 | Load/store to L1 data SRAM | 7-8, 7-33 | 0 extra cycles | measured-matches | timing-data |
| `D-SUBBANK` | 5 | Two accesses in one cycle to the same L1 sub-bank | 7-33, 7-34, 7-8, 9-8 | 1 cycles | measured-matches | timing-data |
| `D-CROSSED` | 5 | Misaligned access crossing the 8-byte datapath | 7-35, 7-26 | 1 cycles | documented | timing-data |
| `D-DCACHE-HIT` | 5 | Data cache hit | 7-38 | 0 extra cycles | measured-matches | timing-data |
| `D-DCACHE-MISS` | 5 | Data cache read miss: line fill, critical word first | 7-42, 7-37 | structural | documented | timing-data |
| `D-VICTIM` | 5 | Write-back victim: DAG0 port stalled while the dirty line is read out | 7-42 | unknown (cycles; charged 0) | unknown | timing-data |
| `D-WRITE-BUFFER` | 5 | Read/Write buffer entries stores to system memory may hold | 7-35, 9-31 | 6 entries | measured-corrected | timing-data |
| `D-WRITE-DDR` | 5 | Drain of a Read/Write buffer entry of one word to DDR | 7-35 | 7 cycles | measured-corrected | timing-data |
| `D-WRITE-GATHER` | 5 | Each further word a DDR Read/Write buffer entry gathers adds to its drain | 7-35 | 1 cycles | measured-corrected | timing-data |
| `D-WRITE-WINDOW-DDR` | 5 | Cycles after a DDR Read/Write buffer entry is taken that a store to its 8-byte block still gathers into it | 7-35, 7-37 | 2 cycles | measured-corrected | timing-data |
| `D-WRITE-WINDOW-L2` | 5 | As D-WRITE-WINDOW-DDR, an L2 entry | 7-35, 7-37 | 1 cycles | measured-corrected | timing-data |
| `D-WRITE-L2` | 5 | Drain of a Read/Write buffer entry to L2 | 7-35 | 3 cycles | measured-corrected | timing-data |
| `D-SYS-LOAD` | 5 | Uncached load from L2, ROM, DDR or a memory window | 7-36 | structural | documented | timing-data |
| `MEM-L2-READ` | 5 | L2 SRAM (and boot ROM) read latency, first 64-bit word | 7-3, 7-37 | 9 cycles | measured-corrected | timing-data |
| `MEM-L2-BEAT` | 5 | Each further 64-bit beat of a line fill from L2 | 7-37 | 4 cycles | measured-corrected | timing-data |
| `MEM-DDR-READ` | 5 | DDR2 read latency, first 64-bit word | 7-3, 7-37 | 27 cycles | measured-corrected | timing-data |
| `MEM-WINDOW-READ` | 5 | SPI2 flash window and SMC read latency | 7-37 | unknown (cycles; charged 0) | unknown | timing-data |
| `MEM-BURST-BEAT` | 5 | Each further 64-bit beat of a 32-byte line fill from DDR | 7-37 | 2 cycles | measured-corrected | timing-data |
| `MEM-DDR-PAGE` | 5 | DDR page hit versus miss | HRM | 13 cycles | measured-corrected | timing-data |
| `MEM-DDR-FILL` | 5 | Data cache line fill from DDR: the critical word reaches the load's register | 7-36, 7-42 | 64 cycles after the fill starts | measured-corrected | timing-data |
| `MEM-L2-FILL` | 5 | Data cache line fill from L2: the critical word reaches the load's register | 7-36, 7-42 | 22 cycles after the fill starts | measured-corrected | timing-data |
| `MEM-DDR-LINE` | 5 | A data cache line fill holds the DDR interface | 7-37 | 23 cycles | measured-corrected | timing-data |
| `MEM-L2-LINE` | 5 | A data cache line fill holds the L2 interface | 7-37 | 9 cycles | measured-corrected | timing-data |
| `D-FILL-BUFFERS` | 5 | Data cache line fills in flight at once (Fill/Victim buffer entries) | 7-42 | 4 fills | measured-corrected | timing-data |
| `D-FLUSHINV` | 5 | FLUSHINV of a data cache line the cache holds | 7-12 | 4 cycles beyond one | measured-corrected | timing-data |
| `DMA-L1-READ` | 6 | DMA read of L1 occupies the sub-bank | 7-34 | 3 cycles | documented | timing-dma |
| `DMA-L1-WRITE` | 6 | DMA write of L1 occupies the sub-bank | 7-34 | 2 cycles | documented | timing-dma |
| `DMA-COLLISION` | 6 | Core access to a sub-bank a DMA access holds | 7-33 | 1 cycles per retry | documented | timing-dma |
| `DMA-FAIRNESS` | 6 | Delay after which DMA wins arbitration against the core | 7-8 | unknown (cycles; charged 0) | unknown | timing-dma |
| `DMA-SYSTEM` | 6 | DMA contention on DDR: a line fill's latency | HRM | 87 cycles | measured-corrected | timing-dma |
| `DMA-SYSTEM-LINE` | 6 | DMA contention on DDR: the time a line fill holds the interface | HRM | 38 cycles | measured-corrected | timing-dma |
| `DMA-SYSTEM-STORE` | 6 | DMA contention on DDR: a Read/Write buffer entry's drain | HRM | 18 cycles | measured-corrected | timing-dma |
| `DMA-DDR-FULL` | 6 | DDR traffic of the memory DMA copy the DMA-SYSTEM rules were measured with | HRM | 267 bytes a microsecond | measured-corrected | timing-dma |
| `EST-DATA-HIT` | 7 | Timed translator: a data access to a cacheable page outside L1 whose line the recent-line table holds, master core | - | 12 sixteenths of a cycle | estimated | - |
| `EST-DATA-MISS` | 7 | As EST-DATA-HIT, the line not in the table, master core | - | 1136 sixteenths of a cycle | estimated | - |
| `EST-DATA-HIT-SLAVE` | 7 | As EST-DATA-HIT, slave core | - | 19 sixteenths of a cycle | estimated | - |
| `EST-DATA-MISS-SLAVE` | 7 | As EST-DATA-MISS, slave core | - | 64 sixteenths of a cycle | estimated | - |
| `EST-FETCH` | 7 | Timed translator: an instruction outside L1 instruction memory, master core | - | 11 256ths of a cycle | estimated | - |
| `EST-FETCH-SLAVE` | 7 | As EST-FETCH, slave core | - | 2 256ths of a cycle | estimated | - |
123 rules

### Notes per item

**1. Classes and base costs.**
- The PRM has no per-instruction cycle table; chapter 8 has none. The decoder's `TimingClass` (32 variants, `docs/decoder.md`) is the key.
- Every instruction issues in one cycle (`B-ONE`). Push and pop multiple take one cycle per register (`B-PUSHPOP-MULTI`; `[--sp] = (r7:4, p5:3)` costs 7).
- LINK/UNLINK are "multi-cycle" with no count (`B-LINKAGE`). So are the 32-bit and complex MACs, TESTSET and the exclusive accesses, as far as the PRM says (`B-MAC32`, `B-TESTSET`, `B-EXCL`). Their extra cycles are 0 until measured.
- A multi-issue bundle costs its slowest slot (`B-BUNDLE`). Its operand stall is the largest over all three slots' operands.

**2. Hazards.** The pipeline state (`timing::pipe::PipeState`) is a scoreboard: for each register, when it was last written and by which kind of producer.
- Producers: a load, DAG arithmetic (including a post-modified pointer), a compute unit (ALU, shifter, video, move, immediate, CC, divide), the multiplier writing a data register, an accumulator write, or a sequencer/system register.
- A read waits until `written + 1 + latency(producer, consumer)`. The consumer roles are a compute operand, an address operand (DAG: P, I, M, B, L registers used by a memory access, DAG arithmetic, an indirect branch target, LSETUP's count), store data, CC read by a conditional branch, and a sequencer register.
- Each producer/consumer pair maps to one `H-*` rule (`pipe::hazard_rule`). Every latency is unknown, so by default the scoreboard records and never stalls.
- The PMU's events 16 ("DAG register read-after-write stall") and 19 ("compute register read-after-write hazards") show these stalls exist on the part.
- `CSYNC` and `SSYNC` wait for every pending load in the scoreboard and then cost their own fixed amount. The fixed amount is unknown, and `SSYNC` adds `H-SSYNC` to `H-CSYNC`.
- MMR accesses come from the interpreter's `note_access` calls:
  - a core MMR read costs the same as an L1 read (`H-MMR-CORE`, documented 0);
  - a core MMR read waits for prior MMR writes to commit (`H-MMR-CORE-ORDER`);
  - system MMR reads and writes cost `H-MMR-SYS-READ` and `H-MMR-SYS-WRITE`.

  - the core timer's registers cost `H-MMR-CORE-TIMER` more than other core MMRs; a read of the SEC's registers costs `H-MMR-SEC-READ` instead of `H-MMR-SYS-READ`, and a posted write to a DMA channel's registers `H-MMR-DMA-WRITE` (measured, the calibration round).

  All of these except `H-MMR-CORE` and the measured ones are unknown (HRM unverified). The SYSCFG bits that change them are legible in Table 3-7 (pp. 3-10, 3-11):

  | Bit | Name | Meaning (Table 3-7) | On the unit |
  | --- | --- | --- | --- |
  | 11 | MMRSBYP | MMR sync bypass | clear |
  | 10 | MEMSBYP | memory sync bypass | clear |
  | 9 | MPWEN | MMR posted writes enable ("when disabled, the processor waits for each response") | **set** |
  | 8 | BPEN | branch prediction enable: 0 static, 1 dynamic | **set** |
  | 7 | STRICT | strict supervisor access | clear |
  | 2 | SNEN | self-nesting interrupts enable | set |
  | 1 | CCEN | CYCLES counter enable | set |

  The firmware's first-stage loader writes `SYSCFG = 0x306` (`docs/board.md`) and the OS's start code does `SYSCFG |= 0x306`: CCEN, SNEN, BPEN and MPWEN are set from the first stage onward. So `H-MMR-SYS-WRITE` on the unit is the posted case, and a measurement of MMR writes with MPWEN set is the one that matters.

**3. Branches and loops.**
- Static prediction follows the `bp` bit of BrCC: correct not-taken 0, correct taken 4, either misprediction 8 (p. 4-14). "Correctly predicts a non-taken branch: 0 CCLK cycles" only makes sense as cycles *added* to the branch's own issue cycle, so all branch latencies are read that way. A taken `IF CC JUMP` with `(bp)` costs 5.
- Every unconditional change of flow costs 4: JUMP, CALL, the indirect forms, RTS, RTI/RTX/RTN/RTE.
- Hardware loops:
  - a loop-back costs nothing (p. 4-27);
  - the first loop-back after an LSETUP whose loop top is not the next instruction costs 4 (p. 4-28). The condition is the loop top's position, not the SOFF field: p. 8-131 says the loop has zero overhead "when the Begin_Loop address is the next sequential address after the LSETUP", and the GNU assembler encodes that address as SOFF = 2;
  - writing or popping LC0/LC1 replays for 10 cycles;
  - writing LT/LB costs 10 while the matching LC is non-zero, otherwise nothing extra (p. 4-31; the ISR save/restore listing there is a unit test).
- LSETUP itself, loop exit and the LSETUPZ/LEZ skip have no stated cost. Measured: a loop that ends on its first pass costs `LOOP-EXIT-FIRST`, and one of a single instruction (top and bottom the same) `LOOP-EXIT-FIRST-ONE`.
- A load whose result an address operand reads on the next pass of a loop (a pointer chase) stalls across the loop-back as within a pass (`H-LOAD-DAG`). The timed translator prices a loop's body once, from an empty scoreboard; for a block that is its own loop (its last instruction a loop bottom whose top is its first) it issues the body twice and charges the second pass's extra stalls before the body (`timeline_loop`).
- Dynamic branch prediction (`SYSCFG.BPEN`, pp. 4-13 to 4-26) is modelled in part (`BR-BP-*`; `BR-DYNAMIC` is the rest), and an accurate cycle count needs it:
  - the firmware runs with BPEN set (Table 3-7, bit 8; `SYSCFG = 0x306` in the first-stage loader, `SYSCFG |= 0x306` in the OS's start code), and the OS writes `BP_CFG = 0x02778001` (JUMPCCEN, JUMPEN, RTSEN, CALL32EN, CALL64EN and CLRBP set);
  - the BP predicts conditional JUMPs, `JUMP` imm, `CALL` imm and `RTS` (Table 4-6, p. 4-17). It does not predict `JUMP (Px)`, `JUMP (PC + Px)`, `CALL (Px)`, `CALL (PC + Px)`, RTE, RTI, RTX, RTN or LSETUP; those keep their static latency;
  - so on the unit every static branch figure above (`BR-COND-*`, `BR-UNCOND`, `BR-RTS`) is an upper bound ("never longer than ... statically mispredicted", p. 4-13), and `LOOP-BACK` = 0 is documented only "without the BP" (p. 4-17);
  - with BPEN set the model charges those forms the measured steady-state costs of the `BR-BP-*` rules (a trained branch in a loop on the unit) while the BP table holds the branch, and the static rules when it does not; with BPEN clear, the static rules. With `timing-fetch` built the table is core state (`BR-BP-TABLE`): 128 rows of two branches selected by address bits 9:3, a branch looked up and learned as it is fetched and predicted after `BR-BP-CONFIRM` more lookups, an empty set filled at once and a held branch replaced only every `BR-BP-REPLACE`'th learn into its full row, and a BP_CFG write with CLRBP set clearing the table. The timed translator looks the block's last branch up in its entry's fetch check (`timed::FetchCheck`: the row's count, moved only when the row changes, so a held branch costs nothing to check) and a taken exit through a branch not held costs as with BPEN clear; the interpreter and the tier-0 and single-step paths make the same lookup. Not modelled: prediction strength, the return stack, BP_CFG's enables and the clear's duration, a second taken branch in one 64-bit line;
  - the PRM's "savings of five cycles for static branches" (p. 4-15) against the 4-cycle unconditional latency (p. 4-14) stays open: either the predicted branch is folded out entirely (4 + 1) or the Blackfin+ static latency is 5. Measurement item 12 below settles it.
- Interrupt and exception entry has no stated cost (`EVT-ENTRY`). A fetch or decode fault is charged one issue cycle so that a run always advances.

**4. Fetch (`timing-fetch`).** The rules are written and the mechanism is implemented. Every latency it needs is unknown.
- One 64-bit fetch per new 8-byte line while fetch is sequential, restarting after any change of flow.
- L1 instruction SRAM costs nothing.
- Cacheable fetches go through the instruction cache's tag array:
  - 16 KB, 4-way, 128 sets of 32-byte lines (pp. 7-4 to 7-7);
  - a fetch is cacheable when `L1IM_ICTL.CFG` is set and `CBYPASS` is clear, and ICPLB `CPROPS` (or `SYSCPROPS` of the default register) marks the page cacheable;
  - replacement takes an invalid way first, then round-robin. The priority bit (line locking) is not modelled.
- A miss pays the source region's read latency (`MEM-L2-READ`, `MEM-DDR-READ`, `MEM-WINDOW-READ`). An uncached fetch pays it for every 64-bit line.
- A DDR miss on a line other than the one after the last line filled starts a new fill and waits for the critical word (`F-FETCH-DDR-JUMP`, plus `MEM-DDR-PAGE` in a new row with `timing-data`); lines one after another stream (`F-FETCH-DDR`).
- A taken branch to an instruction that spans two lines costs `F-TRAILER`. Its p. 4-26 citation is misattributed: the "trailer" there is the BP's second fetch for a predicted target that spans two 64-bit lines, and under the BP the trailer is prefetched with the target, so it costs nothing extra. Under static prediction the PRM says nothing about a spanning target; an extra alignment cycle is a hypothesis, not a named effect. The rule stays, charged 0, with p. 7-3 (the 64-bit fetch line) as its real citation; `rules.rs` still prints "4-26, 7-3".
- A loop body of at most four instructions fetches nothing after its first iteration (p. 4-29).

**5. Data (`timing-data`).** Implemented:
- L1 data SRAM costs nothing.
- Two loads of one bundle that select the same sub-bank stall 1 (p. 7-34; the PMU example on p. 9-8 is a unit test). The sub-bank comes from address bits 31:20, 19:15, 13, 12 and 2. The PMU example names bit 16 where p. 7-34 names 19:15; the model follows p. 7-34. The two readings coincide for the BF70x: bits 19:15 and bit 16 are both constant inside a 32 KB block, and blocks A and B are 32 KB each (p. 7-34's figure), so every address the model classifies as L1 data gets the same collision answer either way. The p. 9-8 sentence reads like the classic Blackfin's 16 KB half-bank text.
- A crossed misaligned L1 access costs 1 (p. 7-35).
- The data cache's tag arrays: 2 blocks × 2 ways × 256 sets of 32-byte lines, round-robin. A block is selected by `L1DM_DCTL.CFG` and `DCBS`. Cacheability comes from DCPLB `CPROPS` (or the default register's `SYSCPROPS`): write-back, write-through or I/O.
  - A read miss fills; a write-back store miss fills too; a write-through store does not.
  - A fill does not block the core (the Fill buffers, p. 7-42; `D-FILL-BUFFERS` of them, a miss with all taken waits for the oldest). It starts when its region's interface is free, holds it `MEM-DDR-LINE` or `MEM-L2-LINE` (plus `MEM-DDR-PAGE` for a new 2 KB DDR row), and delivers the critical word `MEM-DDR-FILL` or `MEM-L2-FILL` after its start, the line's other beats `MEM-BURST-BEAT` or `MEM-L2-BEAT` apart in the wrapping order. The load's destination is ready when its word arrives (`PipeState::load_arrives`): the reader stalls, not the load. A load that hits a line still filling waits for its beat.
  - Loads complete in order: a load's result, even from L1, is ready no sooner than the data of a load before it still filling. So a miss whose own result is never read still stalls the core at the first read of a later load's result (the unit's list kernel, `P1 = [P0++]; R1 = [P1];`, costs a full miss a line, `dc_indep_miss` 67.8), while loads no one reads stream at the interface's rate (`dc_line_s32_cold` 22.8 a line).
  - The timed translator learns, per load, how many cycles its block leaves between it and the first read of its result or of a later load's (`Timeline::slack`); its dynamic data price waits only for what that slack does not cover.
  - A dirty victim costs `D-VICTIM` before the fill starts.
  - `FLUSHINV` of a line the cache holds costs `D-FLUSHINV` and invalidates it; of a line it does not hold it is a NOP (p. 7-12).
- Uncached loads wait the region latency.
- Stores to system memory go through the Read/Write buffer (`D-WRITE-BUFFER` entries, p. 7-35): a store gathers into the newest entry while that entry holds its 8-byte block and was taken at most `D-WRITE-WINDOW-DDR` or `D-WRITE-WINDOW-L2` cycles before, otherwise it takes an entry; a store to a word the newest entry already holds overwrites it there until that entry starts to drain, at no cost (the PMU's event 53, "Pending Store Buffer Overwritten", p. 9-31; a store to one DDR address every cycle costs 1 on the unit, `st32_fixed_ddr`, and a push and pop of one register with the stack in DDR 4, `push_one_ddr`); entries drain one after another and take turns with line fills on the region's interface, `D-WRITE-DDR` (plus `D-WRITE-GATHER` a further word) or `D-WRITE-L2`; a store with every entry taken waits for the oldest. The PRM says writes "are deemed to be single cycle" (p. 4-47); they are until the buffer fills.
- Only tags are held: the data stays in the bus, so the caches cannot change what a program sees.

**6. DMA (`timing-dma`, implies `timing-data`).**
- `TimingModel::dma_access(addr, write, at)` marks the L1 sub-bank busy:
  - for 3 cycles on a read, 2 on a write (p. 7-34);
  - `at` is in the model's cycles (`TimingModel::now`).
- A core access to a busy sub-bank waits out the hold, retrying each cycle (p. 7-33). The core wins only after the DMA has waited `DMA-FAIRNESS`, which is unknown; with the default 0 the DMA always wins, the conservative reading.
- **Not wired.** The board's DMA engines (`devices::dma`, `mdma`) do not report their L1 accesses to the core yet. Doing so is a board change; the board must convert its nanosecond timeline to the core's cycles.
- DDR contention from DMA: a DDR line fill's latency gains `DMA-SYSTEM`, the time it holds the interface `DMA-SYSTEM-LINE`, a store's drain `DMA-SYSTEM-STORE`, each scaled by the DMA's DDR traffic against `DMA-DDR-FULL` (x min(1, rate / full)). The rate is the paced memory DMA streams' while they run (`Cpu::note_ddr_streams`) plus the other engines' bytes averaged over 10 ms (`Cpu::note_ddr_dma`; kept, and in the core's snapshot other than zero, only in a build with one of the exact memory sides, the only ones that price by it). The memory DMAs are paced at the unit's rates only when both cores keep exact memory time (`Cpu::exact_memory_timing`; `devices::dma::DmaPacing`, `docs/devices/dma.md`): a memory-to-memory transfer then takes its bytes' time instead of a fixed delay. L2 contention is not modelled.

**7. The timed translator's estimates.** Without `timing-data` and `timing-fetch` the timed translator (`docs/translator.md`, "Timed translation") charges cheap stand-ins instead of the caches' tags. A data access to a cacheable page outside L1 looks its 32-byte line up in a direct-mapped table of the last 1024 lines (`TimingModel::line_table`): `EST-DATA-HIT` sixteenths of a cycle when the table holds it, `EST-DATA-MISS` when not (an uncached page pays its region's read latency, an MMR its own rules). Each instruction of a block outside L1 instruction memory costs `EST-FETCH` 256ths of a cycle, charged with the block. The `-SLAVE` rules are the slave core's (`TimingConfig::slave`). The values are fitted so the timed tier's loads match the full model's on three stress scenarios (machine, engine-organ, engine-dissolve), so they also take up what a static price leaves out (cross-block stalls, SSYNC drains, fill waits); engine-axis and project are the check. On the master the table follows the miss rate (a miss costs 71 cycles, a hit nothing); on the slave hits and misses come out near one average. An overrides file can change them as any rule.

### Known limits of the exact timing

- **Loops and slack after a restore.** What the timed translator learns of the code is not in a snapshot: the loops its blocks' `LSETUP`s named (`loop_tops`) and the loads' slack (`TimingModel::note_slack`). A restore notes the loops the registers are inside of, so a one-block loop entered before the snapshot keeps its price. Not covered: an outer loop whose registers an interrupt handler or a called function has saved on the stack, when its block is priced before its `LSETUP` is seen again. A load in two overlapping blocks has the slack of the one priced last, so it can depend on the order the blocks are found in, and that order differs between a run and its restore.
- **MDMA1 and MDMA2 streams.** A source started before its destination is paced at the memory rate even when the destination is the panel, as the destination is not known yet; the destination's own rate is right. A channel stopped before its end leaves its stream's DDR traffic in place until the time it would have ended.
- **Boot ROM copies and fills.** memcpy, memmove and memset (`B-ROM-MEM-*`) are charged in one step: no interrupt is taken inside one, and the memory it writes changes at its start, so the other core and the DMA see all of it early.

### What items 4 to 6 still need

- The HRM: L2, ROM and DDR latencies, DMC page policy, SCB arbitration, the write-buffer depth, the SYSCFG bit positions.
- The board's DMA accesses fed to `dma_access`.
- Hardware measurements for `F-TRAILER`, `D-VICTIM` and `DMA-FAIRNESS`, and of the Read/Write buffer's depth on its own (`D-WRITE-BUFFER` is fitted to the burst and steady store rates).
- The instruction cache priority bit and `CPRIORST`.
- Victims produced by `FLUSH` and `FLUSHINV`. `IFLUSH`, `FLUSH` and `PREFETCH` do not touch the tags yet.
- Write-through stores, which update a line that is present (tags only, so nothing to update) but are not otherwise costed.
- Cache tags are invalidated when `CFG` is written: not yet. The tags start invalid and stay valid across a `CFG` change.

## Integration

**Mode.** `Interp::set_timing_mode(TimingMode::{OnePerInstruction, Model})`. The default is `OnePerInstruction`:
- `CYCLES` advances one per instruction before it executes;
- `run` returns instructions;
- the oracle corpus and the interpreter's tests run in this mode.

`set_timing_model(TimingModel::new(config))` installs a configured model.

**Call sites in `src/interp/mod.rs`.** The interpreter calls the model at two points per instruction in `step`:
- `pre(pc, insn, regs, mmu)` after decode and before execution: fetch (with the feature), operand stalls, base cost;
- `post(pc, insn, outcome, regs, mmu)` once the control-flow outcome is known: branch, loop and replay penalties, memory and MMR costs.

`load` and `store` report each data access with `note_access(addr, width, write)`. The run loop calls `exception()` when an instruction faults.

**CYCLES.** In `Model` mode the pre-execution cost is added to `CYCLES` before the instruction executes and the post-execution cost after. A `CYCLES` read therefore sees its own fetch, stall and issue cycles but not its own post-execution cost. (In `OnePerInstruction` mode `CYCLES` advances by one before each instruction.) `CYCLES` counts only while `SYSCFG.CCEN` is set; the model's own clock and `run`'s return always count.

**Budgets and the board.**
- In `Model` mode `run` counts model cycles against `Budget::cycles` and returns them, so `bus::Machine` advances the core's cycle counter and the timeline by model cycles.
- Instructions are counted separately against `Budget::instructions`.
- An overrun is at most one instruction, as `cpu-api` allows. With the default rules the dearest single instruction is a push or pop multiple of 14 registers: 14 cycles (p. 4-6, "from 1 to 14 Dregs and/or Pregs"). An LC write costs 11.
- `Model` mode changes the quantum boundaries under `bus::Machine`, and with them where device events and interrupts land relative to instructions. A `Model`-mode boot's `mmr.log` is therefore not expected to match a reference log recorded in `OnePerInstruction` mode or under another time policy. Comparisons between the two tiers must run both in the same timing mode with the same rule values. Only `emu-xy cost` selects `Model` mode today; the golden and boot comparisons run in `OnePerInstruction`, so a change to a rule value leaves them untouched, though it changes where turns end in every `Model`-mode run.

**Snapshots.** The snapshot tag is `CPUBF2`: the interpreter's fields, then the mode, and in `Model` mode the model:
- configuration and overrides;
- scoreboard, loop state, MMR-write state;
- counters;
- with the features, cache tags, line fills in flight, the Read/Write buffer, DMA holds and the
  branch predictor's table (`timing-fetch`).

A timed translator that restores one goes on from the model's clock (exact-timing builds). The bus's snapshot holds the paced DMA streams still running, when there are any. The mode is state: restoring a `Model` snapshot into a fresh interpreter continues in `Model` mode. The profile is observation, like the hooks, and is not in the snapshot. A snapshot from a build with different `timing-*` features is refused.

**Events.** Interrupt entry costs nothing beyond `EVT-ENTRY` (unknown). The scoreboard carries across an event, which is conservative. The profile attributes an interrupt handler's cycles to the function it interrupted unless the handler makes calls.

## Hypotheses to measure (not used by the model)

These numbers follow from Table 4-2's stage positions, assuming results forward from the end of the stage that produces them to the start of the stage that needs them. The stages are IF1 to IF3, DEC, AC, DF1, DF2, EX1, EX2, WB.
- Producer stages: ALU and shifter results at EX2; loads at EX1 (p. 7-34); DAG arithmetic at AC; accumulators at the end of EX2.
- Consumer stages: ALU operands at EX2, multiplier operands at EX1, addresses at AC, store data at WB (p. 7-35), CC for a branch at EX2 (p. 4-14).
- A back-to-back pair then stalls R − U cycles, where R is the producer's stage and U the consumer's.

None of this is stated as a cycle count in the PRM, and the forwarding assumption is itself unverified.

| Rule | Hypothesis, back to back | Alternative reading |
| --- | --- | --- |
| `H-LOAD-USE` | 0 (EX1 → EX2), 0 to a multiplier (EX1 → EX1) | 1 if operands are read only in DF2 ("Data register file reads occur in the DF2 pipeline stage") |
| `H-LOAD-DAG` | 3 (EX1 → AC) | 5 if the pointer file is written only in WB |
| `H-DAG-RAW` | 4 (EX2 → AC) | 5 if through WB |
| `H-DAG-DAG` | 0 (AC → AC) | |
| `H-DAG-DATA` | 0 | 1 if the pointer file is written in WB ("pointer updates" are listed under WB) |
| `H-COMPUTE-RAW` | 0 to an ALU operand, 1 to a multiplier operand (EX2 → EX1) | |
| `H-MAC-RESULT` | 0 to an ALU operand, 1 to a multiplier operand | |
| `H-ACC-RESULT` | 0 (accumulate in EX2) | 1 if a MAC reads its accumulator in EX1 |
| `H-CC-BRANCH` | 0 (EX2 → EX2; the misprediction penalty covers the rest) | |
| `H-MMR-CORE-ORDER` | 3 (a write commits in WB; the read holds in DF2) | |
| `H-CSYNC` | up to 6 (drain from DEC to WB) | |

Consistency check: the documented branch numbers fit the same table. A taken unconditional branch's target is computed in AC and fetched from DF1, which needs three fetch stages plus decode to refill, giving 4. A misprediction is found in EX2, giving 8.

## Block mode

`MODE block` in a timing-overrides file (`[cpu] timing_overrides`, `emu-xy cost --overrides`)
switches the model to block mode (`TimingConfig::block_mode`).
- **What changes:** the hazard state is forgotten at every point a translated block could begin:
  - after a change of flow, taken or not, including a loop-back;
  - at a loop bottom;
  - after an instruction that accessed an MMR;
  - at an interrupt or exception entry.
- **What is forgotten:** the register scoreboard, the store a sync would wait for, and the MMR
  writes in flight.
- **What stays:** the memory state (cache tags, the line fill in flight, the DDR row, the last
  store's address) and the loop state, which a translated block would carry at run time too.
- **Why:** a block's static cost then depends on its own instructions only. That is what lets a
  timed translator charge it per block. Block mode is the reference such a translator is
  measured against, and block mode against the full model is the difference documented for it.
- **Measured difference:** see "Block mode against the full model" below, once measured.

## Static block cost (`BlockCost`, for the translator)

`timing::block_cost(&TimingConfig, &[Insn]) -> BlockCost` issues a block through the same `PipeState`, starting from an empty scoreboard. It returns:
- `insns`;
- `issue`: base costs plus intra-block stalls, plus LC-write replays, plus `LOOP-SETUP` for an LSETUP inside the block;
- `stall`;
- `exit_fall` and `exit_taken`: the last instruction's cost for each outcome;
- `dynamic`: set when the block has costs the static figure leaves out:
  - LT/LB writes, whose cost depends on LC;
  - an LSETUP whose loop top is not the next instruction;
  - CSYNC or SSYNC;
  - memory accesses when any MMR rule is non-zero or any `timing-*` feature is on.

The translator adds `LOOP-BACK`, `LOOP-FIRST-SOFF` and `LOOP-EXIT` at the loop-back and exit points it recognises at the LSETUP.

**The documented difference between tiers.** The two tiers can differ in `cycles()` in two ways:
1. hazards whose producer lies in an earlier block (the static scoreboard starts empty);
2. the costs flagged `dynamic` above.

With the default rule values item 1 is 0 cycles. For a block with `dynamic == false` the static figure equals the interpreter's per-instruction sum exactly (`timing::tests::block_cost_matches_the_per_instruction_sum`). When overrides make hazards non-zero, item 1 is bounded per block entry by the largest hazard latency in force.

## Who waits for which memory

`TimingModel::record_waits(spans)` (`timing/waits.rs`; with `timing-fetch` and `timing-data`) charges
every cycle the model adds for memory to two things: the function whose instruction waited and the
span (a function, a variable, a section's rest) whose bytes it waited for. `emu-xy memory-report`
(`docs/cli.md`) is its user. It is observation, as the profile is: off by default, it changes no cycle,
is not in a snapshot and survives a restore.

- **A late value is charged at its reader.** A data miss's latency is not a wait: it moves the time
  the register is ready. The recorder keeps, per register, the line that made it late, and charges
  the reader's operand stall less the stall it would have had from an L1 hit.
- **The rest is charged where it happens:** fetches, uncached reads, no free fill buffer, a full write
  buffer, two accesses to one L1 bank, an access across an 8-byte boundary, DMA, flushes. MMR
  accesses are not memory and are left out. The boot ROM's copies are charged to their caller.
- **The check.** The charges equal the model's total: its cycles, plus the cycles hidden in hazards,
  less the instructions' own and less every rule of items 1 to 3 (`Recorder::model_total`).
- **Kinds of misses.** Beside the real tags runs a fully associative cache of the same size with
  perfect LRU: a miss it would have had too is one of size, else of placement, and then the line's
  last evictor is recorded.
- **What another memory would save.** The same stall is computed again with only that span's lines
  arriving as from L1 or as from L2. What something in L1 or L2 would cost in DDR2 comes from a second
  set of tags that sees only such accesses, so it leaves out their pressure on the real cache.

- **Calls** and jumps to fixed addresses in other code are counted, as moved code pays for longer ones.

`TimingModel::assume(Assume)` prices address ranges as if they were elsewhere: before pricing, an
address in one of them is replaced by a stand-in inside the other memory, with the cacheability the
program gave that memory. The program itself reads and writes where it always did.

A fetch from L2 that does not follow the last fill has no measured cost and is charged as a
sequential one (`F-FETCH-L2`, 0 cycles), so savings of code moved to L2 are upper bounds.

## The cost report

`emu-xy cost` (the `cli` crate's binary, `crates/cli/src/main.rs`; the library is `cli::cost`):

```
cargo run --release -p cli -- cost rules [--markdown] [--overrides FILE]
cargo run --release -p cli -- cost flat PROGRAM.bin --base 0x11a00000 [--entry ADDR] [--sp ADDR] [--max-insns N]
cargo run --release -p cli -- cost boot --images $OPXY_IMAGES [--ns 400000000]
cargo run --release -p cli -- cost call PROGRAM.bin --base ADDR [--entry ADDR] [--arg N] \
    [--poke ADDR=VALUE]... [--dump ADDR:WORDS]... [--report]
    common options: --overrides FILE  --names functions.tsv  --top N
cargo run --release -p cli --features timing-fetch,timing-data,timing-dma -- cost boot ...
```

The report contains:
- total cycles, instructions and cycles per instruction;
- the rule breakdown: every rule that applied, its value (`?` marks an unknown one), occurrences, cycles charged and status;
- memory counters: MMR accesses, and with the features cache hits and misses, victims, uncached accesses, sub-bank collisions and DMA collisions;
- functions (call targets) by exclusive cycles, with calls and inclusive cycles. A call that comes back without an RTS on the interpreter (a ROM routine the functional model serves through its trap, or a longjmp-like exit) closes when execution reaches its return address in a new block. Its inclusive cycles are then the interpreter's only: the functional ROM's own work costs no model cycles;
- blocks by cycles;
- the values `CYCLES` reads saw.

`--names` takes `ADDR<TAB>NAME` lines (a symbol list of your own). The tool only reads the file. Names made for one program's layout give misleading labels to other code that runs at the same addresses earlier in the boot.

`cost replay` is not available. A recorded `trace.log` holds function entries and MMR line counts, from which no cycle count can be derived, and the board records no instruction-level replay stream yet. Once it does, replaying that stream on the interpreter in `Model` mode is the `boot` path with the log as input.

## End-to-end check (the boot path)

`crates/cli/tests/timing_boot.rs`, with `OPXY_IMAGES` set, runs the boot chain the way `crates/cpu-bf/tests/interp_boot.rs` does:
- the functional ROM boots the first-stage loader from `opxy_flash.bin`;
- the loader runs on the interpreter and hands over to the bootloader's INIT block;
- the bootloader starts in DDR.

The interpreter runs in `Model` mode with the default rules and stops after the second `bootkernel done` line, about 1 ms of board time. The run exercises most hazard rules (all unknown, charged 0) and the system MMR rules; the first-stage loader's display reset pulse is a `CYCLES`/`CYCLES2` delay loop, so it shows directly how the model's cycle count sets the length of a firmware delay.

`crates/devices/src/time.rs` holds a different, much simpler time policy (a fixed charge per `CYCLES` read, per MMR read and per `IDLE`), the one the reference boot logs were recorded under. It orders device events for comparisons; it is not a timing model and not an oracle for cycles, and the two give different cycle counts for the same run. Neither is calibrated.

The test asserts only the model's consistency:
- cycles per instruction between 1 and 14;
- the profile's call stack balancing (calls still open at the stop are the bootloader's live stack);
- `CYCLES` never decreasing between reads at one site;
- two `bootkernel done` lines.

`cost call` calls a routine as `uint32_t f(uint32_t)`, the way a monitor on the unit calls an
uploaded one: R0 = `--arg`, RETS at an `IDLE` placed at `0x11A0FFF0`, the bootloader subset of
devices on the bus. It prints R0 at the return and the `--dump` words, and fails when the routine
does not return. The timing suite (`tools/timing-suite/`) runs through it.

## What a hardware calibration must measure

The timing suite, `tools/timing-suite/` (its README), implements these as `CYCLES`-bracketed
kernel and control loops that run unchanged on a unit and in emu-xy; `suite.py compare` puts the
PRM's figure, emu-xy's and the unit's side by side per benchmark.


Each item is a `CYCLES`-bracketed loop. Each needs a control loop without the effect, and is run with SYSCFG.BPEN both clear and set.
1. Load-to-use (`H-LOAD-USE`):
   - a load followed by an ALU use and by a multiplier use;
   - back to back and at distances 1 to 4;
   - from L1 A, B and C.
2. `H-LOAD-DAG`: `P0 = [P1]; R0 = [P0];`, with the same distances.
3. `H-DAG-RAW`:
   - `P0 = R0; R1 = [P0];`
   - `P0 = P1 + P2; R1 = [P0];` (that is `H-DAG-DAG`);
   - `I0 = R0;` before an `I0`-addressed load.
4. `H-DAG-DATA`: `P0 += 4; R0 = P0;`
5. Compute, multiplier and accumulator results (`H-COMPUTE-RAW`, `H-MAC-RESULT`, `H-ACC-RESULT`): ALU→ALU, ALU→MAC, MAC→ALU, MAC→MAC, `A0 +=` chains, and `R0 = A0` after a MAC.
6. `H-CC-BRANCH`: a compare followed immediately by `IF CC JUMP`, against one with a gap; both predictions; taken and not taken.
7. `H-SYSREG`: `RETS = R0; RTS;` and `RETS = [SP++]; RTS;`, plus ASTAT and SYSCFG writes followed by reads.
8. Sync:
   - `CSYNC` and `SSYNC` alone;
   - each after a load;
   - each after an L1 store;
   - `SSYNC` after a system MMR write.
9. MMR access:
   - core MMR read after a core MMR write (`H-MMR-CORE-ORDER`);
   - system MMR read latency for several peripherals (SEC, a timer, a port), with SYSCFG.MMRSBYP clear and set;
   - system MMR writes with MPWEN clear and set.
10. Multi-cycle classes: `LINK n`/`UNLINK`, `Mac32`, `TESTSET` to L1 and to L2, an exclusive load/store pair.
11. Branches:
    - the four static BrCC cases;
    - JUMP.S, JUMP.L, JUMP.XL and JUMP.A;
    - CALL and CALL (Px);
    - JUMP (Px) and JUMP (PC + Px);
    - RTS, RTI and RTX. This checks the reading behind `BR-INDIRECT`, `BR-RTS` and `BR-RTX`.
12. Dynamic prediction (BPEN set): the same branches, first and later executions, and the five-cycle claim.
13. Loops:
    - LSETUP cost;
    - loop-back with the loop top next and with a gap;
    - loop exit;
    - LSETUPZ skip;
    - LC, LT and LB writes with LC zero and non-zero (the 10-cycle replay);
    - loop bodies of 4 and 5 instructions executing from L2 (the loop buffer).
14. Event entry: `RAISE` to the handler's first `CYCLES` read, and `EXCPT`.
15. Fetch:
    - straight-line code from L2 and DDR, uncached and cached;
    - a cold line fill against a warm loop;
    - a taken branch to an instruction spanning two 8-byte lines.
16. Data:
    - L2 and DDR loads, uncached and cached (hit, miss, write-back victim);
    - write-through stores;
    - store bursts until the write buffer saturates;
    - the PRM's sub-bank example `R1 = R4.L * R5.H (IS) || R3 = [I0++] || R4 = [I1++]` with I0 and I1 in one sub-bank and in two;
    - a crossed misaligned load.
17. DMA:
    - an MDMA stream into L1 while the core loads from the same sub-bank and from another block, giving the fairness delay;
    - an MDMA stream to DDR or L2 while the core reads there.
18. End to end: a firmware routine's own `CYCLES` measurement of its per-block work on the unit against the emulator, which gives the model's error band.

## Open questions

- Whether the slave core's start path sets SYSCFG the same way as the master's (BPEN, MPWEN).
- The PRM's "savings of five cycles for static branches" with dynamic prediction, against a 4-cycle static latency (pp. 4-14, 4-15): two readings, settled by measurement item 12.
- Under BPEN, the cost of a hardware loop-back ("zero-latency without the BP", p. 4-17) and of a conditional branch the BP has not learned (static fallback, or predicted not taken?) are unstated.
- Whether p. 4-14's latencies apply to indirect jumps and returns: the readings behind `BR-INDIRECT`, `BR-RTS` and `BR-RTX`.
- Every HRM-dependent number: L2, ROM, DDR and DMC latency and page policy, the SCB and the system MMR path, the write-buffer depth.
- The board's DMA engines feeding `dma_access`: who converts nanoseconds to core cycles, and at what quantum.
