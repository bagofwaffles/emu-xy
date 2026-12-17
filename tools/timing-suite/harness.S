/*
 * The timing suite's harness (tools/timing-suite/README.md).
 *
 * Called as uint32_t f(uint32_t mode), the C convention the test OS's monitor uses for an
 * uploaded routine. It records the core's configuration, applies the preset table (empty on a
 * unit; the unit's recorded configuration in emu-xy), saves every memory area the benchmarks
 * touch, sets SYSCFG and BP_CFG for the mode, then runs each benchmark's kernel and control
 * loop REPS times from where the table places it, keeping the first and the least CYCLES count of
 * each. Interrupts are off throughout and SP is in L1 scratch while the kernels run. Everything
 * is put back before the return. Returns the number of benchmarks run.
 *
 * mode: bit 0 SYSCFG.BPEN (and BP_CFG = the OS's value, CLRBP set), bit 1 SYSCFG.MPWEN, bit 2
 * clear the predictor (CLRBP) before every repetition, bit 3 run only the benchmark in bits
 * 8-15, bit 4 stop after the stage in bits 16-23 (1 configuration recorded, 2 presets, 3 areas
 * saved, 4 SYSCFG and BP_CFG set, 5 SP in scratch) and return 0x100 + the stage, bit 5 copy
 * and flush each benchmark but run no kernel.
 *
 * Sources: ADSP-BF7xx Blackfin+ Programming Reference rev 1.0 (PRM): SYSCFG Table 3-7
 * (pp. 3-10, 3-11); BP_CFG Tables 4-32, 4-33; FLUSH and IFLUSH (ch. 8);
 * CLI and STI (chapter 8).
 */

	.include "layout.inc"

	.macro LDA reg, sym
	\reg\().L = lo(\sym);
	\reg\().H = hi(\sym);
	.endm

	.macro LDI reg, val
	\reg\().L = lo(\val);
	\reg\().H = hi(\val);
	.endm

	.section .text.entry, "ax"
	.global _suite_entry
	.align 4
_suite_entry:
	[--SP] = (R7:4, P5:3);
	[--SP] = FP;
	[--SP] = RETS;
	[--SP] = ASTAT;
	[--SP] = LC0;
	[--SP] = LT0;
	[--SP] = LB0;
	[--SP] = LC1;
	[--SP] = LT1;
	[--SP] = LB1;
	LDA P5, _hs
	[P5 + HS_ARG] = R0;
	[P5 + HS_SP] = SP;
	[P5 + HS_FP] = FP;
	R1 = 0;
	[P5 + HS_SAVED] = R1;
	[P5 + HS_DONE] = R1;
	CLI R1;
	[P5 + HS_IMASK] = R1;
	R1 = SYSCFG;
	[P5 + HS_SYSCFG] = R1;
	LDI P0, BP_CFG_ADDR
	R1 = [P0];
	[P5 + HS_BPCFG] = R1;
	LDI P0, DCTL_ADDR
	R1 = [P0];
	[P5 + HS_DCTL] = R1;
	LDI P0, TPERIOD_ADDR
	R1 = [P0];
	[P5 + HS_TPERIOD] = R1;
	CALL _record_config;
	R0 = 1;
	CALL _stage;
	IF CC JUMP .Lstop;
	CALL _apply_presets;
	CALL _record_config2;
	R0 = 2;
	CALL _stage;
	IF CC JUMP .Lstop;
	R0 = 0;
	CALL _move_regions;		/* save */
	LDA P5, _hs
	R0 = 1;
	[P5 + HS_SAVED] = R0;
	R0 = 3;
	CALL _stage;
	IF CC JUMP .Lstop;

	/* The mode's SYSCFG and BP_CFG. */
	LDA P5, _hs
	R0 = [P5 + HS_ARG];
	R1 = SYSCFG;
	LDI R2, SYSCFG_KEEP
	R1 = R1 & R2;
	BITSET(R1, 1);			/* CCEN */
	CC = BITTST(R0, 0);
	IF !CC JUMP 1f;
	BITSET(R1, 8);			/* BPEN */
1:	CC = BITTST(R0, 1);
	IF !CC JUMP 2f;
	BITSET(R1, 9);			/* MPWEN */
2:	SYSCFG = R1;
	CSYNC;
	R1 = [P5 + HS_BPCFG];
	CC = BITTST(R0, 0);
	IF !CC JUMP 3f;
	LDI R1, BP_CFG_OS
3:	[P5 + HS_BPRUN] = R1;
	LDI P0, BP_CFG_ADDR
	[P0] = R1;
	CSYNC;
	LDA P0, _results
	R1 = SYSCFG;
	[P0 + R_SYSCFG_RUN] = R1;
	LDI P1, BP_CFG_ADDR
	R1 = [P1];
	[P0 + R_BPCFG_RUN] = R1;
	R0 = 4;
	CALL _stage;
	IF CC JUMP .Lstop;

	/* Kernels run with SP in L1 scratch. */
	LDI SP, KSTACK_TOP
	FP = SP;
	R0 = 5;
	CALL _stage;
	IF CC JUMP .Lstop;

	R0 = 0;
	[P5 + HS_I] = R0;
	[P5 + HS_DONE] = R0;
.Lnext:
	LDA P5, _hs
	R0 = [P5 + HS_I];
	LDA P0, _bench_count
	R1 = [P0];
	CC = R0 < R1;
	IF !CC JUMP .Lall_done;
	R2 = [P5 + HS_ARG];
	CC = BITTST(R2, 3);
	IF !CC JUMP .Lrun_it;
	R3 = R2 >> 8;
	R4 = 0xff (Z);
	R3 = R3 & R4;
	CC = R0 == R3;
	IF !CC JUMP .Lskip;
.Lrun_it:
	CALL _run_bench;
	LDA P5, _hs
	R0 = [P5 + HS_DONE];
	R0 += 1;
	[P5 + HS_DONE] = R0;
.Lskip:
	LDA P5, _hs
	R0 = [P5 + HS_I];
	R0 += 1;
	[P5 + HS_I] = R0;
	JUMP .Lnext;

/* A stage limit reached (mode bit 4): the stage plus 0x100 as the result. */
.Lstop:
	LDA P5, _hs
	R0 = [P5 + HS_ARG];
	R0 >>= 16;
	R1 = 0xff (Z);
	R0 = R0 & R1;
	BITSET(R0, 8);
	[P5 + HS_DONE] = R0;
.Lall_done:
	LDA P5, _hs
	SP = [P5 + HS_SP];
	FP = [P5 + HS_FP];
	R1 = [P5 + HS_SYSCFG];
	SYSCFG = R1;
	CSYNC;
	R1 = [P5 + HS_BPCFG];
	LDI P0, BP_CFG_ADDR
	[P0] = R1;
	R1 = [P5 + HS_TPERIOD];
	LDI P0, TPERIOD_ADDR
	[P0] = R1;
	CSYNC;
	R0 = [P5 + HS_SAVED];
	CC = R0 == 0;
	IF CC JUMP 1f;
	R0 = 1;
	CALL _move_regions;		/* restore */
1:	LDA P5, _hs
	R1 = [P5 + HS_DCTL];
	LDI P0, DCTL_ADDR
	[P0] = R1;
	CSYNC;
	L0 = 0;
	L1 = 0;
	L2 = 0;
	L3 = 0;
	R0 = [P5 + HS_DONE];
	LDA P0, _results
	[P0 + R_DONE] = R0;
	R1 = [P5 + HS_IMASK];
	LB1 = [SP++];
	LT1 = [SP++];
	LC1 = [SP++];
	LB0 = [SP++];
	LT0 = [SP++];
	LC0 = [SP++];
	ASTAT = [SP++];
	RETS = [SP++];
	FP = [SP++];
	(R7:4, P5:3) = [SP++];
	STI R1;
	RTS;

/* CC = stop here: mode bit 4 set and stage R0 at or past the limit in bits 16-23. */
_stage:
	LDA P1, _hs
	R1 = [P1 + HS_ARG];
	CC = BITTST(R1, 4);
	IF !CC JUMP 1f;
	R1 >>= 16;
	R2 = 0xff (Z);
	R1 = R1 & R2;
	CC = R1 <= R0;
	RTS;
1:	CC = R0 < 0;			/* false */
	RTS;

/* The configuration as found: results words R_MAGIC to R_CPLB_END. */
_record_config:
	[--SP] = RETS;
	LDA P0, _results
	LDI R0, RESULTS_MAGIC
	[P0 + R_MAGIC] = R0;
	R0 = SUITE_VERSION;
	[P0 + R_VERSION] = R0;
	LDA P1, _bench_count
	R0 = [P1];
	[P0 + R_COUNT] = R0;
	LDA P1, _hs
	R0 = [P1 + HS_ARG];
	[P0 + R_ARG] = R0;
	R0 = [P1 + HS_SYSCFG];
	[P0 + R_SYSCFG] = R0;
	R0 = [P1 + HS_BPCFG];
	[P0 + R_BPCFG] = R0;
	R0 = [P1 + HS_IMASK];
	[P0 + R_IMASK] = R0;
	R0 = [P1 + HS_DCTL];
	[P0 + R_DCTL] = R0;
	LDI P1, ICTL_ADDR
	R0 = [P1];
	[P0 + R_ICTL] = R0;
	LDI P1, IPEND_ADDR
	R0 = [P1];
	[P0 + R_IPEND] = R0;
	LDI P1, ICPLB_DFLT_ADDR
	R0 = [P1];
	[P0 + R_ICPLB_DFLT] = R0;
	LDI P1, DCPLB_DFLT_ADDR
	R0 = [P1];
	[P0 + R_DCPLB_DFLT] = R0;
	/* The CPLB tables: 16 ICPLB_ADDR, 16 ICPLB_DATA, 16 DCPLB_ADDR, 16 DCPLB_DATA. */
	P2 = P0;
	LDI P1, R_CPLB
	P2 = P2 + P1;
	/* four groups of 16: I addr, I data, D addr, D data */
	LDI R2, ICPLB_ADDR0
	LDI R3, ICPLB_DATA0
	LDI R4, DCPLB_ADDR0
	LDI R5, DCPLB_DATA0
	P1 = R2;
	CALL _copy16;
	P1 = R3;
	CALL _copy16;
	P1 = R4;
	CALL _copy16;
	P1 = R5;
	CALL _copy16;
	RETS = [SP++];
	RTS;

/* After the presets: ICTL and DCTL as the kernels see them. */
_record_config2:
	LDA P0, _results
	LDI P1, ICTL_ADDR
	R0 = [P1];
	[P0 + R_ICTL_RUN] = R0;
	LDI P1, DCTL_ADDR
	R0 = [P1];
	[P0 + R_DCTL_RUN] = R0;
	LDA P1, _hs
	[P1 + HS_DCTL_RUN] = R0;
	RTS;

/* 16 words from [P1++] to [P2++]. */
_copy16:
	P0 = 16;
	LSETUP (1f, 2f) LC0 = P0;
1:	R0 = [P1++];
2:	[P2++] = R0;
	RTS;

/* The preset table: a count, then address/value pairs, each written in order with a CSYNC. */
_apply_presets:
	LDA P0, _presets
	R0 = [P0++];
	CC = R0 == 0;
	IF CC JUMP 9f;
	P1 = R0;
	LSETUP (1f, 2f) LC0 = P1;
1:	P2 = [P0++];
	R1 = [P0++];
	[P2] = R1;
2:	CSYNC;
9:	RTS;

/* Copy R2 words from P0 to P1 (zero: nothing). */
_copyw:
	CC = R2 == 0;
	IF CC JUMP 9f;
	P2 = R2;
	LSETUP (1f, 2f) LC0 = P2;
1:	R1 = [P0++];
2:	[P1++] = R1;
9:	RTS;

/* Save (R0 = 0) or restore (R0 = 1) every area the benchmarks touch (all plain SRAM). */
_move_regions:
	[--SP] = RETS;
	[--SP] = R0;
	LDA P3, _regions
	LDA P4, _save_area
.Lmr_loop:
	R3 = [P3++];			/* address */
	R2 = [P3++];			/* words */
	CC = R2 == 0;
	IF CC JUMP .Lmr_done;
	R0 = [SP];
	CC = R0 == 0;
	IF !CC JUMP .Lmr_restore;
	P0 = R3;
	P1 = P4;
	JUMP .Lmr_copy;
.Lmr_restore:
	P0 = P4;
	P1 = R3;
.Lmr_copy:
	R1 = R2 << 2;
	P2 = R1;
	P4 = P4 + P2;
	CALL _copyw;
	JUMP .Lmr_loop;
.Lmr_done:
	SSYNC;
	R0 = [SP++];
	RETS = [SP++];
	RTS;

/* One benchmark: the table entry HS_I. */
_run_bench:
	[--SP] = RETS;
	LDA P5, _hs
	R0 = [P5 + HS_I];
	R1 = ENTRY_SIZE;
	R0 *= R1;
	LDA P4, _bench_table
	P0 = R0;
	P4 = P4 + P0;
	[P5 + HS_ENTRY] = P4;
	/* Copy the code to its run address. */
	R0 = [P4 + E_VMA];
	CC = R0 == 0;
	IF CC JUMP 1f;
	LDA P5, _hs
	P4 = [P5 + HS_ENTRY];
	P0 = [P4 + E_LMA];
	P1 = [P4 + E_VMA];
	R2 = [P4 + E_END];
	R3 = P0;
	R2 = R2 - R3;
	R2 >>= 2;
	CALL _copyw;
	/* The copy is data: write it back from the data cache, drop the range from the
	 * instruction cache (PRM "FLUSH", "IFLUSH"). */
	LDA P5, _hs
	P4 = [P5 + HS_ENTRY];
	R2 = [P4 + E_END];
	R3 = [P4 + E_LMA];
	R2 = R2 - R3;
	R2 += 31;
	R2 >>= 5;
	P2 = R2;
	P0 = [P4 + E_VMA];
	P1 = P0;
	SSYNC;
	LSETUP (6f, 6f) LC0 = P2;
6:	FLUSH [P0++];
	SSYNC;
	LSETUP (7f, 7f) LC0 = P2;
7:	IFLUSH [P1++];
	SSYNC;
1:	LDA P5, _hs
	LDI R0, 0x7fffffff
	[P5 + HS_KMIN] = R0;
	[P5 + HS_CMIN] = R0;
	R0 = 0;
	[P5 + HS_REP] = R0;
.Lrep:
	LDA P5, _hs
	P4 = [P5 + HS_ENTRY];
	R0 = [P5 + HS_REP];
	R1 = [P4 + E_REPS];
	CC = R0 < R1;
	IF !CC JUMP .Lrep_done;
	/* mode bit 5: the copies and flushes only, no kernel or control */
	R2 = [P5 + HS_ARG];
	CC = BITTST(R2, 5);
	IF CC JUMP .Lrep_done;
	/* kernel */
	CALL _prepare;
	LDA P5, _hs
	P4 = [P5 + HS_ENTRY];
	P0 = [P4 + E_K];
	P4 = [P4 + E_ITERS];
	CALL (P0);
	L0 = 0;
	L1 = 0;
	L2 = 0;
	L3 = 0;
	LDA P5, _hs
	R1 = [P5 + HS_REP];
	CC = R1 == 0;
	IF !CC JUMP 2f;
	[P5 + HS_KFIRST] = R0;
2:	R1 = [P5 + HS_KMIN];
	R0 = MIN(R0, R1);		/* unsigned values below 2^31 */
	[P5 + HS_KMIN] = R0;
	/* control */
	CALL _prepare;
	LDA P5, _hs
	P4 = [P5 + HS_ENTRY];
	P0 = [P4 + E_C];
	P4 = [P4 + E_ITERS];
	CALL (P0);
	L0 = 0;
	L1 = 0;
	L2 = 0;
	L3 = 0;
	LDA P5, _hs
	R1 = [P5 + HS_REP];
	CC = R1 == 0;
	IF !CC JUMP 3f;
	[P5 + HS_CFIRST] = R0;
3:	R1 = [P5 + HS_CMIN];
	R0 = MIN(R0, R1);
	[P5 + HS_CMIN] = R0;
	R0 = [P5 + HS_REP];
	R0 += 1;
	[P5 + HS_REP] = R0;
	JUMP .Lrep;
.Lrep_done:
	LDA P5, _hs
	R0 = [P5 + HS_I];
	R0 <<= 4;			/* four words */
	LDA P0, _results
	LDI P1, R_BENCH
	P0 = P0 + P1;
	P1 = R0;
	P0 = P0 + P1;
	R0 = [P5 + HS_KFIRST];
	[P0] = R0;
	R0 = [P5 + HS_KMIN];
	[P0 + 4] = R0;
	R0 = [P5 + HS_CFIRST];
	[P0 + 8] = R0;
	R0 = [P5 + HS_CMIN];
	[P0 + 12] = R0;
	RETS = [SP++];
	RTS;

/* Before each kernel or control run: the entry's flushes and the predictor's clear. */
_prepare:
	LDA P5, _hs
	P4 = [P5 + HS_ENTRY];
	R0 = [P4 + E_FLAGS];
	CC = BITTST(R0, 0);
	IF !CC JUMP 1f;
	P0 = [P4 + E_FADDR];
	R1 = [P4 + E_FLEN];		/* lines */
	CC = R1 == 0;
	IF CC JUMP 1f;
	P1 = R1;
	LSETUP (4f, 4f) LC0 = P1;
4:	FLUSHINV [P0++];
	SSYNC;
1:	CC = BITTST(R0, 1);
	IF !CC JUMP 2f;
	P0 = [P4 + E_IADDR];
	R1 = [P4 + E_ILEN];
	CC = R1 == 0;
	IF CC JUMP 2f;
	P1 = R1;
	LSETUP (5f, 5f) LC0 = P1;
5:	IFLUSH [P0++];
	SSYNC;
2:	R1 = [P5 + HS_ARG];
	CC = BITTST(R1, 2);
	IF !CC JUMP 3f;
	R1 = [P5 + HS_BPRUN];
	BITSET(R1, 0);			/* CLRBP */
	LDI P0, BP_CFG_ADDR
	[P0] = R1;
	CSYNC;
3:	RTS;

	.section .bss
	.align 4
	.global _hs
_hs:	.space HS_SIZE
	.global _results
	.align 8
_results:
	.space RESULTS_BYTES
	.align 8
_save_area:
	.space SAVE_BYTES

	.section .data
	.align 4
	.global _presets
_presets:
	.long 0
	.space PRESET_MAX * 8
	.global _regions
_regions:
	REGIONS
	.long 0, 0

	.include "benches.inc"
