/*
 * The hardware sweep's read routine (tools/hw-sweep/README.md).
 *
 * Called as uint32_t f(uint32_t arg) by the test OS's monitor (its RUN request: the C convention,
 * under the monitor's watchdog), on the master. It reads one block of the plan, every probe
 * twice, and appends what it saw to the results area, run-length encoded. It survives a read that
 * raises an exception: its own handler on EVT3 records the cause and steps over the load. With
 * arg bit 16 it also watches the SEC's source 7, the core's hardware error (SYS_C0_HW_ERR), which
 * a system bus access that cannot complete raises: the source is made able to go pending but not
 * to interrupt, and its pending bit is read and cleared after every probe. A read that never
 * completes cannot be caught by anything here: the monitor's note names the block.
 *
 * arg: bits 0-15 the block, bit 16 watch source 7, bit 17 empty the results area first.
 * Returns the records this run added (0 to RES_MAX), or an error, ERR_BASE + n:
 *   1 the plan's magic or version is wrong, 2 no such block, 3 the SEC's fault path could reset
 *   the chip on source 7 (FCTL.EN and FCTL.SREN with SCTL7.FEN), 4 the results area is full
 *   (the records so far are kept, the block is not finished), 5 a block marker would not fit.
 *
 * The plan (PLAN_ADDR, written by sweep.py): magic, version, blocks, segments; then per block
 * {first segment, segments}; then per segment {address, count, width | stride << 8}. The results
 * (RES_ADDR): a header (RES_HDR bytes) then records of four words {address, info, value, second
 * value}, info = count << 16 | aux << 8 | status. A record stands for `count` probes `stride`
 * apart with the same status, aux and value, read twice the same. Status: ST_OK, ST_HWERR (the
 * SEC's source 7 went pending), ST_EXC (an exception; aux its EXCAUSE), ST_REFUSED (in the
 * routine's own never-read list), ST_IVHW (the core's ILAT bit 5 was set after the read). A
 * block ends with a marker record: address the block, status ST_BLOCK, count its probes.
 *
 * Every probe load is a 16-bit instruction at a label the handler knows, so an exception's RETX
 * is one of them and the handler steps over it by 2. An exception anywhere else puts the saved
 * EVT3 back and returns to the instruction, which raises it again into the OS's own handler.
 *
 * Sources: ADSP-BF70x HRM (SEC chapter: SCTL Table 8-26, SSTAT Table 8-27, FCTL Table 8-15;
 * Appendix A for addresses); Blackfin+ PRM (EVT, IMASK, ILAT and the exception sequence,
 * chapter 4; SEQSTAT.EXCAUSE; RTX; SSYNC and CSYNC).
 */

	.section .text.entry, "ax"
	.global _sweep_entry
	.align 4
_sweep_entry:
	[--SP] = (R7:4, P5:3);
	[--SP] = FP;
	[--SP] = RETS;
	[--SP] = ASTAT;
	R7 = R0;				/* arg */
	LDA P5, _var
	R1 = 0;
	[P5 + V_ADDED] = R1;
	[P5 + V_LAST] = R1;			/* no record of this run yet */
	[P5 + V_FOREIGN] = R1;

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
	R0 = [P3 + P_MAGIC];
	LDI R1, PLAN_MAGIC
	CC = R0 == R1;
	IF !CC JUMP .Lerr1;
	R0 = [P3 + P_VERSION];
	R1 = VERSION;
	CC = R0 == R1;
	IF !CC JUMP .Lerr1;
	R0 = R7.L (Z);
	R1 = [P3 + P_BLOCKS];
	CC = R0 < R1 (IU);
	IF !CC JUMP .Lerr2;

	/* The SEC's fault path for source 7: refuse when a hardware error could reset the chip. */
	LDI P0, SEC_FCTL
	R0 = [P0];
	[P4 + R_FCTL] = R0;
	LDI P0, SEC_SCTL7
	R1 = [P0];
	[P4 + R_SCTL7] = R1;
	[P5 + V_SCTL7] = R1;
	CC = BITTST(R0, 0);			/* FCTL.EN */
	IF !CC JUMP 2f;
	CC = BITTST(R0, 6);			/* FCTL.SREN */
	IF !CC JUMP 2f;
	CC = BITTST(R1, 1);			/* SCTL7.FEN */
	IF CC JUMP .Lerr3;
2:
	/* Our exception handler. */
	LDI P0, EVT3_ADDR
	R0 = [P0];
	[P5 + V_EVT3] = R0;
	LDA R0, _exc_handler
	[P0] = R0;
	CSYNC;

	/* Source 7 able to go pending (SEN) but not to interrupt (IEN clear); its pending bit
	 * cleared (W1C). */
	CC = BITTST(R7, 16);
	IF !CC JUMP 3f;
	R1 = [P5 + V_SCTL7];
	BITCLR(R1, 0);				/* IEN */
	BITSET(R1, 2);				/* SEN */
	LDI P0, SEC_SCTL7
	[P0] = R1;
	LDI P0, SEC_SSTAT7
	R1 = 0x100 (Z);				/* PND */
	[P0] = R1;
	SSYNC;
3:
	/* The block's segments. */
	R0 = R7.L (Z);
	R0 <<= 3;
	P0 = R0;
	P1 = P3;
	P1 += P_TABLE;
	P0 = P0 + P1;
	R4 = [P0];				/* first segment */
	R5 = [P0 + 4];				/* segments */
	R1 = [P3 + P_BLOCKS];
	R1 <<= 3;
	P1 = R1;
	P1 = P1 + P3;
	P1 += P_TABLE;				/* the segment array */
	R0 = R4 << 2;
	R1 = R4 << 3;
	R0 = R0 + R1;				/* 12 bytes a segment */
	P0 = R0;
	P1 = P1 + P0;
	[P5 + V_SEG] = P1;
	[P5 + V_SEGS] = R5;
	R0 = 0;
	[P5 + V_PROBES] = R0;

.Lseg:
	LDA P5, _var
	R5 = [P5 + V_SEGS];
	CC = R5 == 0;
	IF CC JUMP .Lblock_end;
	R5 += -1;
	[P5 + V_SEGS] = R5;
	P1 = [P5 + V_SEG];
	R4 = [P1];				/* address */
	R5 = [P1 + 4];				/* count */
	R6 = [P1 + 8];				/* width | stride << 8 */
	P1 += 12;
	[P5 + V_SEG] = P1;

.Lprobe:
	CC = R5 == 0;
	IF CC JUMP .Lseg;
	R5 += -1;
	LDA P5, _var
	R0 = [P5 + V_PROBES];
	R0 += 1;
	[P5 + V_PROBES] = R0;
	R0 = R4;
	CALL _refused;				/* CC: never read */
	IF !CC JUMP .Lread;
	R2 = ST_REFUSED;
	R3 = 0;
	R0 = 0;
	R1 = 0;
	JUMP .Lemit;

.Lread:
	R0 = R6.B (Z);				/* width in bytes */
	P0 = R4;
	R1 = 0;
	[P5 + V_EXC] = R1;
	R1 = 4;
	CC = R0 == R1;
	IF CC JUMP .Lw32;
	CC = R0 == 2;
	IF CC JUMP .Lw16;

	R0 = 0;
	.global _probe8a
_probe8a:
	R0 = B[P0] (Z);
	SSYNC;
	R1 = [P5 + V_EXC];
	CC = R1 == 0;
	IF !CC JUMP .Lfault;
	R3 = R0;
	R0 = 0;
	.global _probe8b
_probe8b:
	R0 = B[P0] (Z);
	SSYNC;
	JUMP .Lread2;

.Lw16:
	R0 = 0;
	.global _probe16a
_probe16a:
	R0 = W[P0] (Z);
	SSYNC;
	R1 = [P5 + V_EXC];
	CC = R1 == 0;
	IF !CC JUMP .Lfault;
	R3 = R0;
	R0 = 0;
	.global _probe16b
_probe16b:
	R0 = W[P0] (Z);
	SSYNC;
	JUMP .Lread2;

.Lw32:
	R0 = 0;
	.global _probe32a
_probe32a:
	R0 = [P0];
	SSYNC;
	R1 = [P5 + V_EXC];
	CC = R1 == 0;
	IF !CC JUMP .Lfault;
	R3 = R0;
	R0 = 0;
	.global _probe32b
_probe32b:
	R0 = [P0];
	SSYNC;

.Lread2:
	/* R3 the first value, R0 the second. */
	R1 = R0;
	R0 = R3;
	R3 = 0;
	R2 = [P5 + V_EXC];
	CC = R2 == 0;
	IF CC JUMP .Lhw;
	/* the second read faulted where the first did not: record the fault, first value kept */
	R2 = ST_EXC;
	R3 = [P5 + V_CAUSE];
	R1 = 0;
	JUMP .Lemit;

.Lfault:
	R2 = ST_EXC;
	R3 = [P5 + V_CAUSE];
	R0 = 0;
	R1 = 0;
	JUMP .Lemit;

.Lhw:
	R2 = ST_OK;
	CC = BITTST(R7, 16);
	IF !CC JUMP 4f;
	LDI P0, SEC_SSTAT7
	R3 = [P0];
	CC = BITTST(R3, 8);			/* PND */
	R3 = 0;
	IF !CC JUMP 4f;
	R3 = 0x100 (Z);
	[P0] = R3;				/* W1C */
	SSYNC;
	R3 = 0;
	R2 = ST_HWERR;
	R0 = 0;
	R1 = 0;
	JUMP .Lemit;
4:	LDI P0, ILAT_ADDR
	R3 = [P0];
	CC = BITTST(R3, 5);			/* IVHW */
	R3 = 0;
	IF !CC JUMP .Lemit;
	R2 = ST_IVHW;

.Lemit:
	/* R0 value, R1 second value, R2 status, R3 aux; R4 the address, R6 width | stride. */
	CALL _emit;
	CC = R0 == 0;
	IF !CC JUMP .Lerr4;
	R0 = R6 >> 8;
	R4 = R4 + R0;
	JUMP .Lprobe;

.Lblock_end:
	LDA P5, _var
	R0 = 0;
	[P5 + V_LAST] = R0;			/* the marker never extends a record */
	R4 = R7.L (Z);				/* address: the block */
	R6 = 0;
	R0 = 0;
	R1 = 0;
	R2 = ST_BLOCK;
	R3 = 0;
	CALL _emit;
	CC = R0 == 0;
	IF !CC JUMP .Lerr5;
	/* the marker's count: the block's probes */
	LDA P5, _var
	P0 = [P5 + V_LAST];
	R0 = [P5 + V_PROBES];
	R0 <<= 16;
	R1 = ST_BLOCK;
	R0 = R0 | R1;
	[P0 + 4] = R0;
	R0 = 0;
	[P5 + V_LAST] = R0;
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
.Lerr:
	LDI R1, ERR_BASE
	R0 = R0 | R1;

.Lout:
	/* Put back what was changed: EVT3 when it was ours, source 7's SCTL. */
	LDI P4, RES_ADDR
	[P4 + R_RESULT] = R0;
	LDA P5, _var
	R1 = [P5 + V_EVT3];
	CC = R1 == 0;
	IF CC JUMP 5f;
	LDI P0, EVT3_ADDR
	[P0] = R1;
	CSYNC;
5:	CC = BITTST(R7, 16);
	IF !CC JUMP 6f;
	R1 = [P5 + V_SCTL7];
	LDI P0, SEC_SCTL7
	[P0] = R1;
	SSYNC;
6:	R1 = 0;
	[P5 + V_EVT3] = R1;
	ASTAT = [SP++];
	RETS = [SP++];
	FP = [SP++];
	(R7:4, P5:3) = [SP++];
	RTS;

/*
 * _refused: CC set when R0 is in a never-read range: the routine's own list, independent of
 * the plan. The OTP controller's page and SPI2's memory window are fixed here; the rest comes
 * from tools/hw-sweep/reads.tsv's `skip` rows, which sweep.py writes into _deny when it builds
 * the routine.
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

/*
 * _emit: R4 address, R6 width | stride << 8, R2 status, R3 aux, R0 value, R1 second value.
 * Extends this run's last record when it is the same kind, the next address and read the same
 * twice; else appends one. R0 0 done, 1 the area is full. Keeps R4-R7.
 */
_emit:
	LDA P5, _var
	LDI P4, RES_ADDR
	[P5 + V_SECOND] = R1;
	R3 <<= 8;
	R3 = R3 | R2;				/* aux << 8 | status, the info's low half */
	CC = R0 == R1;
	IF !CC JUMP .Lnew;
	P2 = [P5 + V_LAST];
	CC = P2 == 0;
	IF CC JUMP .Lnew;
	R2 = [P2 + 4];
	R1 = R2.L (Z);
	CC = R1 == R3;				/* status and aux */
	IF !CC JUMP .Lnew;
	R1 = [P5 + V_LASTW];
	CC = R1 == R6;				/* width and stride */
	IF !CC JUMP .Lnew;
	R1 = [P2 + 8];
	CC = R1 == R0;
	IF !CC JUMP .Lnew;
	R1 = [P2 + 12];
	CC = R1 == R0;				/* the record was read the same twice */
	IF !CC JUMP .Lnew;
	R1 = R2 >> 16;				/* count */
	R2 = 0xFFFF (Z);
	CC = R1 == R2;
	IF CC JUMP .Lnew;
	R2 = R6 >> 8;
	R2 *= R1;
	R1 = [P2];
	R1 = R1 + R2;
	CC = R1 == R4;				/* the next address */
	IF !CC JUMP .Lnew;
	R1 = [P2 + 4];
	R2 = 1;
	R2 <<= 16;
	R1 = R1 + R2;
	[P2 + 4] = R1;
	R0 = 0;
	RTS;
.Lnew:
	R2 = [P4 + R_COUNT];
	LDI R1, RES_MAX
	CC = R2 < R1 (IU);
	IF !CC JUMP 7f;
	R1 = R2 << 4;
	P2 = R1;
	P2 = P2 + P4;
	P2 += RES_HDR;
	[P2] = R4;
	R1 = 1;
	R1 <<= 16;
	R1 = R1 | R3;
	[P2 + 4] = R1;
	[P2 + 8] = R0;
	R1 = [P5 + V_SECOND];
	[P2 + 12] = R1;
	R2 += 1;
	[P4 + R_COUNT] = R2;
	[P5 + V_LAST] = P2;
	[P5 + V_LASTW] = R6;
	R1 = [P5 + V_ADDED];
	R1 += 1;
	[P5 + V_ADDED] = R1;
	R0 = 0;
	RTS;
7:	R0 = 1;
	RTS;

/*
 * The exception handler (EVT3). A probe's exception: EXCAUSE into _var's V_CAUSE, V_EXC set,
 * RETX past the 16-bit load. Any other: EVT3 back to the OS's handler, and the instruction runs
 * again into it.
 */
	.align 4
_exc_handler:
	[--SP] = ASTAT;
	[--SP] = (R7:6, P5:5);
	R6 = RETX;
	LDA P5, _probe_list
	R7 = [P5++];
	CC = R6 == R7;
	IF CC JUMP .Lours;
	R7 = [P5++];
	CC = R6 == R7;
	IF CC JUMP .Lours;
	R7 = [P5++];
	CC = R6 == R7;
	IF CC JUMP .Lours;
	R7 = [P5++];
	CC = R6 == R7;
	IF CC JUMP .Lours;
	R7 = [P5++];
	CC = R6 == R7;
	IF CC JUMP .Lours;
	R7 = [P5++];
	CC = R6 == R7;
	IF CC JUMP .Lours;
	/* not ours */
	LDA P5, _var
	R7 = 1;
	[P5 + V_FOREIGN] = R7;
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
	R6 = 0x3F (Z);
	R7 = R7 & R6;
	[P5 + V_CAUSE] = R7;
	R7 = 1;
	[P5 + V_EXC] = R7;
.Lexc_out:
	(R7:6, P5:5) = [SP++];
	ASTAT = [SP++];
	RTX;

	.section .data
	.align 4
_probe_list:
	.long _probe8a, _probe8b, _probe16a, _probe16b, _probe32a, _probe32b
	.global _var
_var:
	.space VAR_BYTES
	.global _deny
_deny:
	DENY
