/*
 * The hardware sweep's second routine (tools/hw-sweep/README.md): the fault-status probe and the
 * write-mask pass. The read pass's routine (sweep.S) is not changed by either.
 *
 * Built once per pass from this one file, MODE set by sweep.py:
 *   MODE 1, the fault-status probe (pass-status.bin). One RUN is one case: the status set is
 *     read, one read the unit refuses is made, the status set is read again. With arg bit 18 the
 *     compiled-in clear list (_clear) is written first; nothing else is ever written.
 *   MODE 2, the write-mask pass (pass-mask.bin). One RUN is one block of registers. Each is
 *     written only when it is on the compiled-in allow list (_allow, made from writes.tsv's
 *     tier 1 when the routine is built): saved, all ones written and read back, zeros written
 *     and read back, the saved value written back and read back. Every path after the first
 *     write goes through the restore; a restore that does not read back the saved value ends
 *     the block. Without arg bit 19 the routine writes nothing and returns an error.
 *
 * Called as uint32_t f(uint32_t arg) by the test OS's monitor (RUN), on the master. arg: bits
 * 0-15 the case or block, bit 17 empty the results area first, bit 18 (MODE 1) write the clear
 * list first, bit 19 (MODE 2) armed. Returns the records added, or ERR_BASE + n: 1 the plan's
 * magic or version is wrong, 2 no such case or block, 3 the SEC's fault path could reset the
 * chip on source 7, 4 the results area is full, 5 a marker would not fit, 6 a restore failed
 * (the block's records so far and its marker are written), 7 the mask pass was not armed,
 * 8 the plan is for the other mode.
 *
 * The plan (PLAN_ADDR): magic PLAN2_MAGIC, version, mode, count (cases or blocks), items.
 *   MODE 1: items status addresses (0 is SEQSTAT, a system register), then per case
 *     {address, width}.
 *   MODE 2: per block {first register, registers}, then items registers {address, width,
 *     pattern}: the word written as "all ones" (the allow list's kept-clear bits left out).
 * The results (RES_ADDR): the read routine's header, then records of four words. Every record
 * of a case or a mask register has count 1, but the second record of a mask register, whose
 * count is 0. A block ends with a marker (address the block, status ST_BLOCK, count its
 * counted records).
 *   MODE 1 records, in order: the clear writes {address, ST_CLEAR or ST_EXC, value written};
 *     the status set before {address, ST_OK or ST_EXC, value}; the refused read {address,
 *     ST_EXC or ST_OK, value, SEQSTAT seen by the handler}; the handler's L1DM_DSTAT and
 *     L1DM_DCPLB_FAULT_ADDR {address, ST_OK (or ST_NOEXC when the read did not fault), value};
 *     the status set after.
 *   MODE 2, a pair per register: {address, info (status, aux), saved, pattern} and {after
 *     ones, info (count 0, aux step | restore step << 3 | IVHW << 7, ST_MDATA), after zeros,
 *     after restore}. Status ST_OK (restored and checked), ST_EXC (an exception at aux's step,
 *     restored and checked), ST_REFUSED (aux: 1 not on the allow list, 2 the pattern sets a
 *     kept-clear bit, 3 on the routine's never-read list, 4 not 32 bits; nothing written),
 *     ST_BUSY (a kept-clear bit is set already: not written), ST_RFAIL (the restore did not
 *     read back the saved value, or faulted).
 *   Steps: 1 save, 2 write ones, 3 read, 4 write zeros, 5 read, 6 write the saved value,
 *     7 read, 8 the read-back differs from the saved value.
 *
 * Every probe load and store is a 16-bit instruction at a label the handler knows, so an
 * exception's RETX is one of them and the handler steps over it by 2; any other exception goes
 * back to the OS's handler, as in sweep.S. Interrupts are masked (CLI) around one register's
 * sequence only.
 *
 * Sources: Blackfin+ PRM (chapter 4: EVT, ILAT, SEQSTAT Table 4-15, CLI and STI; chapter 7:
 * L1DM_DSTAT Table 7-26, L1DM_DCPLB_FAULT_ADDR Table 7-23); ADSP-BF70x HRM (SEC chapter 8,
 * TRU chapter 9 Tables 9-6 and 9-10; Appendix A for addresses).
 */

	.section .text.entry, "ax"
	.global _pass_entry
	.align 4
_pass_entry:
	[--SP] = (R7:4, P5:3);
	[--SP] = FP;
	[--SP] = RETS;
	[--SP] = ASTAT;
	R7 = R0;				/* arg */
	LDA P5, _var
	R1 = 0;
	[P5 + V_ADDED] = R1;
	[P5 + V_EVT3] = R1;
	[P5 + V_STOP] = R1;

	/* The results header; emptied when asked. */
	LDI P4, RES_ADDR
	CC = BITTST(R7, 17);
	IF !CC JUMP 1f;
	R1 = 0;
	[P4 + R_COUNT] = R1;
1:	LDI R1, RES_MAGIC
	[P4 + R_MAGIC] = R1;
	R1 = VERSION;
	[P4 + R_VERSION] = R1;
	R1 = R7.L (Z);
	[P4 + R_BLOCK] = R1;
	R1 = [P4 + R_RUNS];
	R1 += 1;
	[P4 + R_RUNS] = R1;

	/* The plan. */
	LDI P3, PLAN_ADDR
	R0 = [P3 + Q_MAGIC];
	LDI R1, PLAN2_MAGIC
	CC = R0 == R1;
	IF !CC JUMP .Lerr1;
	R0 = [P3 + Q_VERSION];
	R1 = VERSION;
	CC = R0 == R1;
	IF !CC JUMP .Lerr1;
	R0 = [P3 + Q_MODE];
	R1 = MODE;
	CC = R0 == R1;
	IF !CC JUMP .Lerr8;
	R0 = R7.L (Z);
	R1 = [P3 + Q_COUNT];
	CC = R0 < R1 (IU);
	IF !CC JUMP .Lerr2;

	/* The SEC's fault path for source 7: refuse when a hardware error could reset the chip. */
	LDI P0, SEC_FCTL
	R0 = [P0];
	[P4 + R_FCTL] = R0;
	LDI P0, SEC_SCTL7
	R1 = [P0];
	[P4 + R_SCTL7] = R1;
	CC = BITTST(R0, 0);			/* FCTL.EN */
	IF !CC JUMP 2f;
	CC = BITTST(R0, 6);			/* FCTL.SREN */
	IF !CC JUMP 2f;
	CC = BITTST(R1, 1);			/* SCTL7.FEN */
	IF CC JUMP .Lerr3;
2:
.if MODE == 2
	/* The mask pass writes nothing unless the run is armed. */
	CC = BITTST(R7, 19);
	IF !CC JUMP .Lerr7;
.endif
	/* Our exception handler. */
	LDI P0, EVT3_ADDR
	R0 = [P0];
	[P5 + V_EVT3] = R0;
	LDA R0, _exc_handler
	[P0] = R0;
	CSYNC;

.if MODE == 1
	/* The status set, and this case's address. */
	R0 = [P3 + Q_ITEMS];
	[P5 + V_NSTAT] = R0;
	R0 <<= 2;
	P0 = R0;
	P1 = P3;
	P1 += Q_TABLE;
	[P5 + V_STAT] = P1;
	P1 = P1 + P0;				/* the cases */
	R0 = R7.L (Z);
	R0 <<= 3;
	P0 = R0;
	P1 = P1 + P0;
	R4 = [P1];
	[P5 + V_TARGET] = R4;

	/* The clear, only when asked, and only the compiled-in list. */
	CC = BITTST(R7, 18);
	IF !CC JUMP 3f;
	CALL _clear_status;
	CC = R0 == 0;
	IF !CC JUMP .Lerr4;
3:	CALL _status_set;
	CC = R0 == 0;
	IF !CC JUMP .Lerr4;

	/* The one read the unit refuses. */
	LDA P5, _var
	R0 = 0;
	[P5 + V_EXC] = R0;
	[P5 + V_CAUSE] = R0;
	[P5 + V_HSEQ] = R0;
	[P5 + V_HDSTAT] = R0;
	[P5 + V_HFADDR] = R0;
	R0 = [P5 + V_TARGET];
	CALL _refused;				/* never the routine's never-read list */
	IF !CC JUMP 4f;
	R0 = [P5 + V_TARGET];
	R1 = 1;
	R1 <<= 16;
	R2 = ST_REFUSED;
	R1 = R1 | R2;
	R2 = 0;
	R3 = 0;
	CALL _put;
	CC = R0 == 0;
	IF !CC JUMP .Lerr4;
	R0 = 0;
	[P5 + V_EXC] = R0;
	JUMP 6f;
4:	P0 = [P5 + V_TARGET];
	R0 = 0;
	.global _tprobe
_tprobe:
	R0 = [P0];
	SSYNC;
	R2 = R0;				/* the value */
	R1 = 1;
	R1 <<= 16;
	R0 = [P5 + V_EXC];
	CC = R0 == 0;
	IF CC JUMP 5f;
	R0 = [P5 + V_CAUSE];
	R0 <<= 8;
	R1 = R1 | R0;
	R0 = ST_EXC;
	R1 = R1 | R0;
	R2 = 0;
5:	R0 = [P5 + V_TARGET];
	R3 = [P5 + V_HSEQ];
	CALL _put;
	CC = R0 == 0;
	IF !CC JUMP .Lerr4;
	/* What the handler saw in the core's CPLB status, where the manual says it is valid. */
6:	R1 = 1;
	R1 <<= 16;
	R0 = [P5 + V_EXC];
	CC = R0 == 0;
	IF !CC JUMP 7f;
	R0 = ST_NOEXC;
	R1 = R1 | R0;
7:	R4 = R1;
	LDI R0, DSTAT_ADDR
	R2 = [P5 + V_HDSTAT];
	R3 = 0;
	CALL _put;
	CC = R0 == 0;
	IF !CC JUMP .Lerr4;
	R1 = R4;
	LDI R0, FADDR_ADDR
	R2 = [P5 + V_HFADDR];
	R3 = 0;
	CALL _put;
	CC = R0 == 0;
	IF !CC JUMP .Lerr4;
	CALL _status_set;
	CC = R0 == 0;
	IF !CC JUMP .Lerr4;
	LDA P5, _var
	R0 = [P5 + V_ADDED];
	[P5 + V_PROBES] = R0;			/* the marker counts every record before it */
	JUMP .Lblock_end;
.endif

.if MODE == 2
	/* The block's registers. */
	R0 = R7.L (Z);
	R0 <<= 3;
	P0 = R0;
	P1 = P3;
	P1 += Q_TABLE;
	P0 = P0 + P1;
	R4 = [P0];				/* first register */
	R5 = [P0 + 4];				/* registers */
	R1 = [P3 + Q_COUNT];
	R1 <<= 3;
	P1 = R1;
	P1 = P1 + P3;
	P1 += Q_TABLE;				/* the register array */
	R0 = R4 << 2;
	R1 = R4 << 3;
	R0 = R0 + R1;				/* 12 bytes a register */
	P0 = R0;
	P1 = P1 + P0;
	[P5 + V_SEG] = P1;
	[P5 + V_SEGS] = R5;
	R0 = 0;
	[P5 + V_PROBES] = R0;

.Lreg:
	LDA P5, _var
	R5 = [P5 + V_SEGS];
	CC = R5 == 0;
	IF CC JUMP .Lblock_end;
	R5 += -1;
	[P5 + V_SEGS] = R5;
	P1 = [P5 + V_SEG];
	R4 = [P1];				/* address */
	R5 = [P1 + 4];				/* width in bytes */
	R6 = [P1 + 8];				/* the "ones" pattern */
	P1 += 12;
	[P5 + V_SEG] = P1;
	R0 = [P5 + V_PROBES];
	R0 += 1;
	[P5 + V_PROBES] = R0;
	R0 = 0;
	[P5 + V_SAVED] = R0;
	[P5 + V_ONES] = R0;
	[P5 + V_ZEROS] = R0;
	[P5 + V_REST] = R0;
	[P5 + V_FSTEP] = R0;
	[P5 + V_RSTEP] = R0;
	[P5 + V_FCAUSE] = R0;
	[P5 + V_CAUSE] = R0;
	[P5 + V_IVHW] = R0;

	/* Deny by default, here as well as in sweep.py: the compiled-in allow list. */
	CALL _allowed;				/* CC: listed, R0 its kept-clear bits */
	R3 = 1;
	IF !CC JUMP .Lm_refuse;
	LDA P5, _var
	[P5 + V_FORBID] = R0;
	R3 = 2;
	R1 = R6 & R0;
	CC = R1 == 0;
	IF !CC JUMP .Lm_refuse;
	R0 = R4;
	CALL _refused;
	R3 = 3;
	IF CC JUMP .Lm_refuse;
	R3 = 4;
	R0 = 4;
	CC = R5 == R0;
	IF !CC JUMP .Lm_refuse;

	/* One register's sequence, interrupts masked. */
	LDA P5, _var
	CLI R0;
	[P5 + V_IMASK] = R0;
	P0 = R4;
	R0 = 0;
	[P5 + V_EXC] = R0;
	.global _m_save
_m_save:
	R0 = [P0];
	SSYNC;
	[P5 + V_SAVED] = R0;
	R1 = [P5 + V_EXC];
	CC = R1 == 0;
	IF CC JUMP 1f;
	/* the save faulted: nothing was written */
	R1 = 1;
	[P5 + V_FSTEP] = R1;
	R1 = [P5 + V_CAUSE];
	[P5 + V_FCAUSE] = R1;
	R0 = 0;
	[P5 + V_SAVED] = R0;
	R2 = ST_EXC;
	JUMP .Lm_sti;
1:	R1 = [P5 + V_FORBID];
	R1 = R0 & R1;
	CC = R1 == 0;
	IF CC JUMP 2f;
	R2 = ST_BUSY;				/* an enable bit is set: not written */
	JUMP .Lm_sti;
2:	R0 = R6;
	.global _m_w1
_m_w1:
	[P0] = R0;
	SSYNC;
	R3 = 2;
	R1 = [P5 + V_EXC];
	CC = R1 == 0;
	IF !CC JUMP .Lm_exc;
	R0 = 0;
	.global _m_r1
_m_r1:
	R0 = [P0];
	SSYNC;
	R3 = 3;
	R1 = [P5 + V_EXC];
	CC = R1 == 0;
	IF !CC JUMP .Lm_exc;
	[P5 + V_ONES] = R0;
	R0 = 0;
	.global _m_w0
_m_w0:
	[P0] = R0;
	SSYNC;
	R3 = 4;
	R1 = [P5 + V_EXC];
	CC = R1 == 0;
	IF !CC JUMP .Lm_exc;
	R0 = 0;
	.global _m_r0
_m_r0:
	R0 = [P0];
	SSYNC;
	R3 = 5;
	R1 = [P5 + V_EXC];
	CC = R1 == 0;
	IF !CC JUMP .Lm_exc;
	[P5 + V_ZEROS] = R0;

	/* The restore, on every path after the first write. */
.Lm_restore:
	R0 = 0;
	[P5 + V_EXC] = R0;
	R0 = [P5 + V_SAVED];
	.global _m_wr
_m_wr:
	[P0] = R0;
	SSYNC;
	R3 = 6;
	R1 = [P5 + V_EXC];
	CC = R1 == 0;
	IF !CC JUMP .Lm_rfail;
	R0 = 0;
	.global _m_rr
_m_rr:
	R0 = [P0];
	SSYNC;
	R3 = 7;
	R1 = [P5 + V_EXC];
	CC = R1 == 0;
	IF !CC JUMP .Lm_rfail;
	[P5 + V_REST] = R0;
	R1 = [P5 + V_SAVED];
	R3 = 8;
	CC = R0 == R1;
	IF !CC JUMP .Lm_rfail;
	R2 = ST_OK;
	R1 = [P5 + V_FSTEP];
	CC = R1 == 0;
	IF CC JUMP .Lm_sti;
	R2 = ST_EXC;				/* an exception on the way, restored and checked */
	JUMP .Lm_sti;

.Lm_exc:
	/* an exception at step R3: the first is kept; on to the restore */
	R1 = [P5 + V_FSTEP];
	CC = R1 == 0;
	IF !CC JUMP .Lm_restore;
	[P5 + V_FSTEP] = R3;
	R1 = [P5 + V_CAUSE];
	[P5 + V_FCAUSE] = R1;
	JUMP .Lm_restore;

.Lm_rfail:
	[P5 + V_RSTEP] = R3;
	R1 = [P5 + V_FSTEP];
	CC = R1 == 0;
	IF !CC JUMP 3f;
	R1 = [P5 + V_CAUSE];
	[P5 + V_FCAUSE] = R1;
3:	R2 = ST_RFAIL;

.Lm_sti:
	/* a hardware error the sequence raised shows in ILAT before the interrupts come back */
	LDI P1, ILAT_ADDR
	R1 = [P1];
	CC = BITTST(R1, 5);			/* IVHW */
	R1 = CC;
	[P5 + V_IVHW] = R1;
	R0 = [P5 + V_IMASK];
	STI R0;
	JUMP .Lm_emit;

.Lm_refuse:
	LDA P5, _var
	[P5 + V_FCAUSE] = R3;			/* why, in the aux */
	R2 = ST_REFUSED;

.Lm_emit:
	/* {address, info, saved, pattern} and {ones, info, zeros, restore} */
	LDA P5, _var
	[P5 + V_STATUS] = R2;
	R1 = [P5 + V_FCAUSE];
	R1 <<= 8;
	R1 = R1 | R2;
	R0 = 1;
	R0 <<= 16;
	R1 = R1 | R0;
	R0 = R4;
	R2 = [P5 + V_SAVED];
	R3 = R6;
	CALL _put;
	CC = R0 == 0;
	IF !CC JUMP .Lerr4;
	R1 = [P5 + V_RSTEP];
	R1 <<= 3;
	R0 = [P5 + V_FSTEP];
	R1 = R1 | R0;
	R0 = [P5 + V_IVHW];
	R0 <<= 7;
	R1 = R1 | R0;
	R1 <<= 8;
	R0 = ST_MDATA;
	R1 = R1 | R0;
	R0 = [P5 + V_ONES];
	R2 = [P5 + V_ZEROS];
	R3 = [P5 + V_REST];
	CALL _put;
	CC = R0 == 0;
	IF !CC JUMP .Lerr4;
	R2 = [P5 + V_STATUS];
	R0 = ST_RFAIL;
	CC = R2 == R0;
	IF !CC JUMP .Lreg;
	/* a failed restore ends the block: its marker, then the error */
	R0 = 1;
	[P5 + V_STOP] = R0;
.endif

.Lblock_end:
	LDA P5, _var
	R0 = R7.L (Z);				/* address: the block */
	R1 = [P5 + V_PROBES];
	R1 <<= 16;
	R2 = ST_BLOCK;
	R1 = R1 | R2;
	R2 = 0;
	R3 = 0;
	CALL _put;
	CC = R0 == 0;
	IF !CC JUMP .Lerr5;
	R0 = [P5 + V_STOP];
	CC = R0 == 0;
	IF !CC JUMP .Lerr6;
	R0 = [P5 + V_ADDED];
	JUMP .Lout;

.Lerr1:	R0 = 1;
	JUMP .Lerr;
.Lerr2:	R0 = 2;
	JUMP .Lerr;
.Lerr3:	R0 = 3;
	JUMP .Lerr;
.Lerr4:	R0 = 4;
	JUMP .Lerr;
.Lerr5:	R0 = 5;
	JUMP .Lerr;
.Lerr6:	R0 = 6;
	JUMP .Lerr;
.Lerr7:	R0 = 7;
	JUMP .Lerr;
.Lerr8:	R0 = 8;
.Lerr:
	LDI R1, ERR_BASE
	R0 = R0 | R1;

.Lout:
	/* Put back EVT3 when it was ours. */
	LDI P4, RES_ADDR
	[P4 + R_RESULT] = R0;
	LDA P5, _var
	R1 = [P5 + V_EVT3];
	CC = R1 == 0;
	IF CC JUMP 5f;
	LDI P0, EVT3_ADDR
	[P0] = R1;
	CSYNC;
5:	R1 = 0;
	[P5 + V_EVT3] = R1;
	[P5 + V_STOP] = R1;
	ASTAT = [SP++];
	RETS = [SP++];
	FP = [SP++];
	(R7:4, P5:3) = [SP++];
	RTS;

/*
 * _put: append the record {R0, R1, R2, R3}. R0 0 done, 1 the area is full. Keeps R1-R7 and
 * P0-P5.
 */
_put:
	[--SP] = (R7:6, P5:4);
	LDI P4, RES_ADDR
	R6 = [P4 + R_COUNT];
	LDI R7, RES_MAX
	CC = R6 < R7 (IU);
	IF !CC JUMP 1f;
	R7 = R6 << 4;
	P5 = R7;
	P5 = P5 + P4;
	P5 += RES_HDR;
	[P5] = R0;
	[P5 + 4] = R1;
	[P5 + 8] = R2;
	[P5 + 12] = R3;
	R6 += 1;
	[P4 + R_COUNT] = R6;
	LDA P5, _var
	R7 = [P5 + V_ADDED];
	R7 += 1;
	[P5 + V_ADDED] = R7;
	R0 = 0;
	JUMP 2f;
1:	R0 = 1;
2:	(R7:6, P5:4) = [SP++];
	RTS;

/*
 * _refused: CC set when R0 is in a never-read range (as sweep.S's): the OTP controller's page,
 * SPI2's memory window and reads.tsv's `skip` rows (_deny). Uses R1, R2, P0, P1.
 */
_refused:
	LDI R1, 0x20075000
	LDI R2, 0x20075FFF
	CC = R0 < R1 (IU);
	IF CC JUMP 1f;
	CC = R2 < R0 (IU);
	IF CC JUMP 1f;
	CC = R0 == R0;
	RTS;
1:	LDI R1, 0x40000000
	LDI R2, 0x4FFFFFFF
	CC = R0 < R1 (IU);
	IF CC JUMP 2f;
	CC = R2 < R0 (IU);
	IF CC JUMP 2f;
	CC = R0 == R0;
	RTS;
2:	LDA P0, _deny
	P1 = [P0++];				/* ranges */
	CC = P1 == 0;
	IF CC JUMP 4f;
3:	R1 = [P0++];
	R2 = [P0++];
	CC = R0 < R1 (IU);
	IF CC JUMP 5f;
	CC = R2 < R0 (IU);
	IF CC JUMP 5f;
	CC = R0 == R0;
	RTS;
5:	P1 += -1;
	CC = P1 == 0;
	IF !CC JUMP 3b;
4:	CC = R0 < R0;
	RTS;

.if MODE == 1
/*
 * _status_set: the status set, each read once: SEQSTAT for address 0, else a probe load. R0 0
 * done, 1 the area is full.
 */
_status_set:
	[--SP] = RETS;
	[--SP] = (R7:4, P5:3);
	LDA P5, _var
	P3 = [P5 + V_STAT];
	R5 = [P5 + V_NSTAT];
1:	CC = R5 == 0;
	IF CC JUMP 3f;
	R5 += -1;
	R4 = [P3++];
	R1 = 1;
	R1 <<= 16;
	CC = R4 == 0;
	IF !CC JUMP 2f;
	R2 = SEQSTAT;
	JUMP 4f;
2:	R0 = 0;
	[P5 + V_EXC] = R0;
	P0 = R4;
	.global _sprobe
_sprobe:
	R0 = [P0];
	SSYNC;
	R2 = R0;
	R0 = [P5 + V_EXC];
	CC = R0 == 0;
	IF CC JUMP 4f;
	R0 = [P5 + V_CAUSE];
	R0 <<= 8;
	R1 = R1 | R0;
	R0 = ST_EXC;
	R1 = R1 | R0;
	R2 = 0;
4:	R0 = R4;
	R3 = 0;
	CALL _put;
	CC = R0 == 0;
	IF CC JUMP 1b;
	JUMP 5f;
3:	R0 = 0;
5:	(R7:4, P5:3) = [SP++];
	RETS = [SP++];
	RTS;

/*
 * _clear_status: write each {address, value} of the compiled-in clear list (_clear), recording
 * each. Only with arg bit 18. R0 0 done, 1 the area is full.
 */
_clear_status:
	[--SP] = RETS;
	[--SP] = (R7:4, P5:3);
	LDA P3, _clear
	R5 = [P3++];
1:	CC = R5 == 0;
	IF CC JUMP 3f;
	R5 += -1;
	R4 = [P3++];
	R6 = [P3++];
	LDA P5, _var
	R0 = 0;
	[P5 + V_EXC] = R0;
	P0 = R4;
	R0 = R6;
	.global _cprobe
_cprobe:
	[P0] = R0;
	SSYNC;
	R1 = 1;
	R1 <<= 16;
	R0 = [P5 + V_EXC];
	CC = R0 == 0;
	IF CC JUMP 2f;
	R0 = [P5 + V_CAUSE];
	R0 <<= 8;
	R1 = R1 | R0;
	R0 = ST_EXC;
	R1 = R1 | R0;
	JUMP 4f;
2:	R0 = ST_CLEAR;
	R1 = R1 | R0;
4:	R0 = R4;
	R2 = R6;
	R3 = 0;
	CALL _put;
	CC = R0 == 0;
	IF CC JUMP 1b;
	JUMP 5f;
3:	R0 = 0;
5:	(R7:4, P5:3) = [SP++];
	RETS = [SP++];
	RTS;
.endif

.if MODE == 2
/*
 * _allowed: CC set when R4 (address) with R5 (width) is on the compiled-in allow list; R0 then
 * the entry's kept-clear bits. Uses R0-R3, P0, P1.
 */
_allowed:
	LDA P0, _allow
	P1 = [P0++];
	CC = P1 == 0;
	IF CC JUMP 3f;
1:	R1 = [P0++];
	R2 = [P0++];
	R3 = [P0++];
	CC = R1 == R4;
	IF !CC JUMP 2f;
	CC = R2 == R5;
	IF !CC JUMP 2f;
	R0 = R3;
	CC = R0 == R0;
	RTS;
2:	P1 += -1;
	CC = P1 == 0;
	IF !CC JUMP 1b;
3:	R0 = 0;
	CC = R0 < R0;
	RTS;
.endif

/*
 * The exception handler (EVT3). A probe's exception: SEQSTAT, its EXCAUSE, L1DM_DSTAT and
 * L1DM_DCPLB_FAULT_ADDR (valid inside the handler, PRM chapter 7) into _var, V_EXC set, RETX past
 * the 16-bit instruction. Any other: EVT3 back to the OS's handler, and the instruction runs
 * again into it.
 */
	.align 4
_exc_handler:
	[--SP] = ASTAT;
	[--SP] = (R7:5, P5:4);
	R6 = RETX;
	LDA P5, _probe_list
	P4 = [P5++];
1:	R7 = [P5++];
	CC = R6 == R7;
	IF CC JUMP .Lours;
	P4 += -1;
	CC = P4 == 0;
	IF !CC JUMP 1b;
	/* not ours */
	LDA P5, _var
	R7 = [P5 + V_EVT3];
	R6 = 0;
	[P5 + V_EVT3] = R6;
	LDI P5, EVT3_ADDR
	[P5] = R7;
	CSYNC;
	JUMP .Lexc_out;
.Lours:
	R6 += 2;
	RETX = R6;
	LDA P5, _var
	R7 = SEQSTAT;
	[P5 + V_HSEQ] = R7;
	R6 = 0x3F (Z);
	R7 = R7 & R6;
	[P5 + V_CAUSE] = R7;
	R7 = 1;
	[P5 + V_EXC] = R7;
	LDI P4, DSTAT_ADDR
	R7 = [P4];
	[P5 + V_HDSTAT] = R7;
	R7 = [P4 + 4];				/* L1DM_DCPLB_FAULT_ADDR */
	[P5 + V_HFADDR] = R7;
.Lexc_out:
	(R7:5, P5:4) = [SP++];
	ASTAT = [SP++];
	RTX;

	.section .data
	.align 4
_probe_list:
.if MODE == 1
	.long 3
	.long _sprobe, _tprobe, _cprobe
.endif
.if MODE == 2
	.long 7
	.long _m_save, _m_w1, _m_r1, _m_w0, _m_r0, _m_wr, _m_rr
.endif
	.global _var
_var:
	.space VAR2_BYTES
	.global _deny
_deny:
	DENY
	.global _clear
_clear:
	CLEAR
	.global _allow
_allow:
	ALLOW
