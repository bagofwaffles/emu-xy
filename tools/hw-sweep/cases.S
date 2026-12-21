/*
 * The hardware sweep's case routine (tools/hw-sweep/README.md, "Behaviour cases"): it runs one
 * case of a device's behaviour, written as data by sweep.py's case compiler, and records what it
 * saw. The read routine (sweep.S) and the second routine (passes.S) are not changed by it.
 *
 * Called as uint32_t f(uint32_t arg) by the test OS's monitor (RUN), on the master. arg: bits
 * 0-15 the case, bit 17 empty the results area first, bit 19 armed. One RUN is one case.
 *
 * Kept here, in the routine itself, whatever the plan says:
 * - A case runs only on a timer of the compiled-in pin table (_pins), and only when that timer's
 *   pin is not given to a peripheral: its PORT_FER bit must read 0 (the pin is then a GPIO and
 *   no timer can drive it, whatever PORT_MUX selects). Refused otherwise, before anything else.
 * - Writes: only when the run is armed (arg bit 19) and the case's plan entry says it writes;
 *   only to an address of the compiled-in allow list (_allow), with the entry's kept-clear bits
 *   clear and its kept-set bits set (for a timer: OUTDIS set in every CFG, no RUN-type bit of
 *   another timer); never an address of the never-read list (_deny, the OTP, the flash). An
 *   unarmed run writes nothing at all: no save, no stop, no restore.
 * - Reads: only of the compiled-in read ranges (_rallow), never of the never-read list.
 * - Armed, before the first write: every timer stopped (TIMER0_RUN 0) and no other timer with a
 *   broadcast enable in its CFG; then every register of the allow list that holds state is read
 *   and kept (_gsave). At the end, on every path (an exception, a refused write, a failed check,
 *   a poll that timed out, a bound reached): interrupts back on, the case's timer stopped at once
 *   (STOP_CFG_SET, RUN_CLR, then RUN read until its bit is 0), every kept register written back
 *   in reverse order and read back, and the write-1-to-clear latches acknowledged. A read-back
 *   that differs (under the entry's verify mask), or a restore that faults or is refused, is a
 *   failed restore: the run returns error 6 after its marker, and the session stops.
 * - Interrupts are masked only between CLI and STI, for at most the CLI's operand and never
 *   more than CLI_CAP cycles: every op, and every wait and poll inside one, checks the window and
 *   aborts the case when it ends. A whole case is bounded by CASE_CAP cycles the same way.
 * - A tier with a guard table (GUARD, _gtab; case-mdma0 only, the other tiers' builds are byte
 *   for byte as before): a write of EN to a guarded start register (MDMA0's two CFGs) is refused
 *   (RF_GUARD) unless every guarded word, the channels' registers and the descriptor words in
 *   memory, was written by this case and holds a value its list entry allows (and, for a count,
 *   not 0): a start never runs on a value left from before the case.
 * - Every probe load and store is one 16-bit instruction at a label the exception handler
 *   knows (_c_rd, _c_wr); an exception there is recorded and stepped over, and aborts the case
 *   into its restore. Any other exception goes back to the OS's handler, as in sweep.S.
 *
 * Returns the records added, or ERR_BASE + n: 1 the plan's magic or version is wrong, 2 no such
 * case, 3 the SEC's fault path could reset the chip on source 7, 4 the results area is full,
 * 5 the marker would not fit, 6 a restore failed (records and marker written), 7 the case
 * writes and the run is not armed (nothing done), 8 the plan is for another routine, 9 the
 * case's timer has no entry in the pin table, 10 that timer's pin is given to a peripheral
 * (its FER bit is set), 11 armed and a timer runs or another timer has a broadcast enable
 * (or a tier's own pre-flight, PRECHECK, finds a masked bit set: case-coretimer's IVG6 unmasked
 * or the core timer enabled),
 * 12 a pre-flight read faulted. Errors 7 to 12 write no register (10 to 12 after the pin record).
 *
 * The plan (PLAN_ADDR): magic CASE_MAGIC, version, mode, cases, op words; per case {first op
 * word, timer, flags (bit 0: the case writes)}; then the op words. An op word is op | flags << 8
 * | step << 16, followed by its operands:
 *   1 RD addr                    read, record                   {addr, ST_OK, value}
 *   2 WR addr value              checked write, record          {addr, ST_WROTE, value}
 *   3 SAMPLE addr n gap          n reads gap cycles apart       n x {addr, ST_OK, value}
 *   4 POLL addr mask value max   read until (v & mask) == value, at most max cycles:
 *                                {addr, ST_OK or ST_TIMEOUT, aux reads (at most 255), value};
 *                                a timeout aborts the case unless the op's flag bit 0 is set
 *   5 WAIT cycles                busy wait on CYCLES
 *   6 STAMP                      {0, ST_OK, cycles since the case started}
 *   7 CLI max                    interrupts off, for at most max (and CLI_CAP) cycles
 *   8 STI                        interrupts back on: {0, ST_OK, cycles they were off}
 *   9 LOOP count / 10 NEXT       repeat the ops between, two levels at most
 *  11 CHECK addr mask value      {addr, ST_OK or ST_CHECK, value}; a failed check aborts
 *  12 SAVE addr                  {addr, ST_SAVED, value}: a register of the allow list that the
 *                                routine keeps and restores (the case's own statement of it)
 *  13 END
 * In a tier with scratch windows (EXTRAOPS; case-mdma0 only):
 *  14 FILL addr n first step     n words first, first + step, ...: an allow-list check per word
 *                                (the windows are on it), {addr, ST_WROTE, n}
 *  15 FLUSH addr bytes           FLUSHINV each 32-byte line, {addr, ST_OK, bytes}; only inside
 *                                the windows (the data cache is on: a DMA's bytes are read past it)
 * Records (four words, the read routine's results area): {address, step << 16 | aux << 8 |
 * status, value, cycles since the case started}. Before the ops: {FER address, PIN_STEP,
 * ST_PIN, FER, MUX}. An abort: {address, step, aux reason, ST_ABORT, value}. At the end, armed:
 * {RUN address, STOP_STEP, ST_STOP or ST_RFAIL, RUN read}, then per kept register {address,
 * RESTORE_STEP, ST_RESTORE or ST_RFAIL (aux what failed), saved value, read back}. The marker:
 * {case, records << 16 | ST_BLOCK, abort reason or 0, cycles}.
 *
 * Sources: Blackfin+ PRM (chapter 4: EVT, ILAT, IMASK, SEQSTAT, CLI, STI, RTX; CYCLES);
 * ADSP-BF70x HRM chapter 21 (TIMER: Tables 21-28 to 21-36, p. 960-972), chapter 20 (PORT_FER,
 * PORT_MUX), chapter 19 (DMA: Tables 19-26 and 19-30, the register-mode procedure p. 792-793),
 * chapter 8 (SEC0_SCTL, SEC0_SSTAT: Tables 8-26 and 8-27), Appendix A for addresses.
 */

	.section .text.entry, "ax"
	.global _case_entry
	.align 4
_case_entry:
	[--SP] = (R7:4, P5:3);
	[--SP] = FP;
	[--SP] = RETS;
	[--SP] = ASTAT;
	R7 = R0;				/* arg */
	LDA P5, _var
	R1 = 0;
	[P5 + V_ADDED] = R1;
	[P5 + V_EVT3] = R1;
	[P5 + V_RFAIL] = R1;
	[P5 + V_ARMED] = R1;
	[P5 + V_CLION] = R1;
	[P5 + V_ABORT] = R1;
	[P5 + V_ABORTV] = R1;
	[P5 + V_ABORTA] = R1;
	[P5 + V_LDEPTH] = R1;
	[P5 + V_STEP] = R1;
	[P5 + V_DONE] = R1;
	[P5 + V_RESULT] = R1;
	R1 = CYCLES;
	[P5 + V_T0] = R1;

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
	LDI R1, CASE_MAGIC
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

	/* The SEC's fault path for source 7, as the other routines. */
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
	/* The case: {first op word, timer, flags}. */
	R0 = R7.L (Z);
	R1 = R0 << 3;
	R0 = R0 << 2;
	R0 = R0 + R1;				/* 12 bytes a case */
	P0 = R0;
	P1 = P3;
	P1 += Q_TABLE;
	P1 = P1 + P0;
	R4 = [P1];				/* first op word */
	R5 = [P1 + 4];				/* timer */
	R6 = [P1 + 8];				/* flags */
	R0 = 7;
	R5 = R5 & R0;
	[P5 + V_TIMER] = R5;
	R0 = 1;
	R0 <<= R5;
	[P5 + V_TBIT] = R0;
	R0 = [P3 + Q_COUNT];
	R1 = R0 << 3;
	R0 = R0 << 2;
	R0 = R0 + R1;
	P0 = R0;
	P1 = P3;
	P1 += Q_TABLE;
	P1 = P1 + P0;				/* the op words */
	R0 = R4 << 2;
	P0 = R0;
	P1 = P1 + P0;
	[P5 + V_PC] = P1;

	/* Writes only in a case that says it writes, and only when the run is armed. */
	CC = BITTST(R6, 0);
	IF !CC JUMP 3f;
	CC = BITTST(R7, 19);
	IF !CC JUMP .Lerr7;
	R0 = 1;
	[P5 + V_ARMED] = R0;
3:
	/* Our exception handler. */
	LDI P0, EVT3_ADDR
	R0 = [P0];
	[P5 + V_EVT3] = R0;
	LDA R0, _exc_handler
	[P0] = R0;
	CSYNC;

	/* The timer's pin: refused unless its FER bit reads 0. */
	R0 = [P5 + V_TIMER];
	CALL _pin;
	IF !CC JUMP .Lerr9;
	P4 = P0;
	R0 = [P4 + 4];				/* PORT_FER */
	CALL _rd;
	IF !CC JUMP .Lerr12;
	R5 = R0;
	R0 = [P4 + 12];				/* PORT_MUX */
	CALL _rd;
	IF !CC JUMP .Lerr12;
	R3 = R0;
	R2 = R5;
	R0 = [P4 + 4];
	LDI R1, PIN_INFO
	CALL _put;
	CC = R0 == 0;
	IF !CC JUMP .Lerr4;
	R0 = [P4 + 8];				/* the pin's FER bit */
	R0 = R0 & R5;
	CC = R0 == 0;
	IF !CC JUMP .Lerr10;

	/* Armed: every timer stopped, no other timer listening to the broadcast registers; then
	   the state of every register the case may write is kept. */
	LDA P5, _var
	R0 = [P5 + V_ARMED];
	CC = R0 == 0;
	IF CC JUMP .Lgo;
	LDI R0, TIMER_RUN
	CALL _rd;
	IF !CC JUMP .Lerr12;
	CC = R0 == 0;
	IF !CC JUMP .Lerr11;
	R5 = 0;
4:	LDA P5, _var
	R1 = [P5 + V_TIMER];
	CC = R5 == R1;
	IF CC JUMP 5f;
	R0 = R5 << 5;
	LDI R1, TMR0_CFG
	R0 = R0 + R1;
	CALL _rd;
	IF !CC JUMP .Lerr12;
	R1 = 0x7000 (Z);			/* BPEREN, BWIDEN, BDLYEN */
	R0 = R0 & R1;
	CC = R0 == 0;
	IF !CC JUMP .Lerr11;
5:	R5 += 1;
	R1 = 8;
	CC = R5 < R1;
	IF CC JUMP 4b;
	PRECHECK
	CALL _save_all;
	IF !CC JUMP .Lerr12;

.Lgo:
	LDA P5, _var
	R0 = CYCLES;
	[P5 + V_T0] = R0;

	/* The ops, one at a time; each is a subroutine: CC clear aborts the case. */
.Lop:
	CALL _bounds;
	IF !CC JUMP .Labort;
	LDA P5, _var
	P3 = [P5 + V_PC];
	R0 = [P3++];
	[P5 + V_PC] = P3;
	R1 = R0 >> 16;
	[P5 + V_STEP] = R1;
	R1 = R0 >> 8;
	R2 = 0xFF (Z);
	R1 = R1 & R2;
	[P5 + V_FLAGS] = R1;
	R0 = R0 & R2;
	CC = R0 == 0;
	IF CC JUMP .Lbadop;
	R1 = OP_MAX;
	CC = R1 < R0 (IU);
	IF CC JUMP .Lbadop;
	R0 <<= 2;
	LDA P0, _optab
	P1 = R0;
	P0 = P0 + P1;
	P0 = [P0];
	CALL (P0);
	IF !CC JUMP .Labort;
	LDA P5, _var
	R0 = [P5 + V_DONE];
	CC = R0 == 0;
	IF CC JUMP .Lop;
	JUMP .Lend;

.Lbadop:
	LDA P5, _var
	R0 = A_BADOP;
	[P5 + V_ABORT] = R0;
	R0 = 0;
	[P5 + V_ABORTA] = R0;
	[P5 + V_ABORTV] = R0;
.Labort:
	/* the abort's record (none when the results area is full) */
	LDA P5, _var
	R0 = [P5 + V_ABORT];
	R1 = A_FULL;
	CC = R0 == R1;
	IF CC JUMP .Lend;
	R1 = R0 << 8;
	R0 = ST_ABORT;
	R1 = R1 | R0;
	R0 = [P5 + V_ABORTA];
	R2 = [P5 + V_ABORTV];
	CALL _rec;

.Lend:
	/* Every path: interrupts back on, the timer stopped, every kept register put back. */
	LDA P5, _var
	R0 = [P5 + V_ABORT];
	[P5 + V_RESULT] = R0;
	R0 = [P5 + V_CLION];
	CC = R0 == 0;
	IF CC JUMP 6f;
	R0 = [P5 + V_IMASK];
	STI R0;
	R0 = 0;
	[P5 + V_CLION] = R0;
6:	R0 = [P5 + V_ARMED];
	CC = R0 == 0;
	IF CC JUMP 7f;
	CALL _stop;
	CALL _restore_all;
7:	/* the marker: the case, its records, the abort reason, the cycles */
	LDA P5, _var
	R0 = R7.L (Z);
	R1 = [P5 + V_ADDED];
	R1 <<= 16;
	R2 = ST_BLOCK;
	R1 = R1 | R2;
	R2 = [P5 + V_RESULT];
	R3 = CYCLES;
	R4 = [P5 + V_T0];
	R3 = R3 - R4;
	CALL _put;
	CC = R0 == 0;
	IF !CC JUMP .Lerr5;
	LDA P5, _var
	R0 = [P5 + V_RFAIL];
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
	JUMP .Lerr;
.Lerr9:	R0 = 9;
	JUMP .Lerr;
.Lerr10: R0 = 10;
	JUMP .Lerr;
.Lerr11: R0 = 11;
	JUMP .Lerr;
.Lerr12: R0 = 12;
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
	IF CC JUMP 8f;
	LDI P0, EVT3_ADDR
	[P0] = R1;
	CSYNC;
8:	R1 = 0;
	[P5 + V_EVT3] = R1;
	ASTAT = [SP++];
	RETS = [SP++];
	FP = [SP++];
	(R7:4, P5:3) = [SP++];
	RTS;

/* --- The ops: each a subroutine with the same frame; CC set to go on, clear to abort. ---- */

_op_rd:
	[--SP] = RETS;
	[--SP] = (R7:4, P5:3);
	LDA P5, _var
	P3 = [P5 + V_PC];
	R4 = [P3++];
	[P5 + V_PC] = P3;
	R0 = R4;
	CALL _rd;
	IF !CC JUMP _ret_fail;
	R2 = R0;
	R0 = R4;
	R1 = ST_OK;
	CALL _rec;
	IF !CC JUMP _ret_full;
	JUMP _ret_ok;

_op_wr:
	[--SP] = RETS;
	[--SP] = (R7:4, P5:3);
	LDA P5, _var
	P3 = [P5 + V_PC];
	R4 = [P3++];
	R5 = [P3++];
	[P5 + V_PC] = P3;
	R0 = R4;
	R1 = R5;
	R2 = 0;
	CALL _wr;
	IF !CC JUMP _ret_fail;
	R0 = R4;
	R1 = ST_WROTE;
	R2 = R5;
	CALL _rec;
	IF !CC JUMP _ret_full;
	JUMP _ret_ok;

_op_sample:
	[--SP] = RETS;
	[--SP] = (R7:4, P5:3);
	LDA P5, _var
	P3 = [P5 + V_PC];
	R4 = [P3++];				/* address */
	R5 = [P3++];				/* reads */
	R6 = [P3++];				/* the gap, cycles */
	[P5 + V_PC] = P3;
	CC = R5 == 0;
	IF CC JUMP _ret_ok;
1:	R0 = R4;
	CALL _rd;
	IF !CC JUMP _ret_fail;
	R2 = R0;
	R0 = R4;
	R1 = ST_OK;
	CALL _rec;
	IF !CC JUMP _ret_full;
	R5 += -1;
	CC = R5 == 0;
	IF CC JUMP _ret_ok;
	R0 = R6;
	CALL _wait;
	IF !CC JUMP _ret_fail;
	JUMP 1b;

_op_poll:
	[--SP] = RETS;
	[--SP] = (R7:4, P5:3);
	LDA P5, _var
	P3 = [P5 + V_PC];
	R4 = [P3++];				/* address */
	R0 = [P3++];
	[P5 + V_OPB] = R0;			/* mask */
	R0 = [P3++];
	[P5 + V_OPC] = R0;			/* value */
	R6 = [P3++];				/* at most this many cycles */
	[P5 + V_PC] = P3;
	R7 = CYCLES;
	R5 = 0;					/* reads */
	R0 = R4;
	CALL _rd;				/* the first read: every check */
	IF !CC JUMP _ret_fail;
	JUMP 4f;
1:	CALL _bounds;
	IF !CC JUMP _ret_fail;
	R0 = R4;
	CALL _rdq;				/* the same address again: the quick read */
	IF !CC JUMP _ret_fail;
4:	R5 += 1;
	LDA P5, _var
	[P5 + V_OPA] = R0;
	R1 = [P5 + V_OPB];
	R1 = R1 & R0;
	R3 = [P5 + V_OPC];
	CC = R1 == R3;
	IF CC JUMP 2f;
	R1 = CYCLES;
	R1 = R1 - R7;
	CC = R1 < R6 (IU);
	IF CC JUMP 1b;
	R1 = ST_TIMEOUT;
	JUMP 3f;
2:	R1 = ST_OK;
3:	[P5 + V_OPD] = R1;
	R3 = R5;
	R0 = 255 (Z);
	CC = R0 < R3 (IU);
	IF CC R3 = R0;
	R3 <<= 8;
	R1 = R1 | R3;
	R0 = R4;
	R2 = [P5 + V_OPA];
	CALL _rec;
	IF !CC JUMP _ret_full;
	LDA P5, _var
	R1 = [P5 + V_OPD];
	R0 = ST_TIMEOUT;
	CC = R1 == R0;
	IF !CC JUMP _ret_ok;
	R0 = [P5 + V_FLAGS];
	CC = BITTST(R0, 0);			/* go on after a timeout */
	IF CC JUMP _ret_ok;
	R0 = A_TIMEOUT;
	[P5 + V_ABORT] = R0;
	[P5 + V_ABORTA] = R4;
	R0 = [P5 + V_OPA];
	[P5 + V_ABORTV] = R0;
	JUMP _ret_fail;

_op_wait:
	[--SP] = RETS;
	[--SP] = (R7:4, P5:3);
	LDA P5, _var
	P3 = [P5 + V_PC];
	R0 = [P3++];
	[P5 + V_PC] = P3;
	CALL _wait;
	IF !CC JUMP _ret_fail;
	JUMP _ret_ok;

_op_stamp:
	[--SP] = RETS;
	[--SP] = (R7:4, P5:3);
	LDA P5, _var
	R2 = CYCLES;
	R0 = [P5 + V_T0];
	R2 = R2 - R0;
	R0 = 0;
	R1 = ST_OK;
	CALL _rec;
	IF !CC JUMP _ret_full;
	JUMP _ret_ok;

_op_cli:
	[--SP] = RETS;
	[--SP] = (R7:4, P5:3);
	LDA P5, _var
	P3 = [P5 + V_PC];
	R0 = [P3++];
	[P5 + V_PC] = P3;
	R1 = [P5 + V_CLION];
	CC = R1 == 0;
	IF !CC JUMP _ret_bad;			/* no nesting */
	LDI R1, CLI_CAP
	CC = R1 < R0 (IU);
	IF CC R0 = R1;
	[P5 + V_CLIMAX] = R0;
	R0 = 1;
	[P5 + V_CLION] = R0;
	R0 = CYCLES;
	[P5 + V_CLIT0] = R0;
	CLI R0;
	[P5 + V_IMASK] = R0;
	JUMP _ret_ok;

_op_sti:
	[--SP] = RETS;
	[--SP] = (R7:4, P5:3);
	LDA P5, _var
	R1 = [P5 + V_CLION];
	CC = R1 == 0;
	IF CC JUMP _ret_bad;
	R0 = [P5 + V_IMASK];
	STI R0;
	R0 = 0;
	[P5 + V_CLION] = R0;
	R2 = CYCLES;
	R0 = [P5 + V_CLIT0];
	R2 = R2 - R0;
	R0 = 0;
	R1 = ST_OK;
	CALL _rec;
	IF !CC JUMP _ret_full;
	JUMP _ret_ok;

_op_loop:
	[--SP] = RETS;
	[--SP] = (R7:4, P5:3);
	LDA P5, _var
	P3 = [P5 + V_PC];
	R0 = [P3++];				/* the count */
	[P5 + V_PC] = P3;
	CC = R0 == 0;
	IF CC JUMP _ret_bad;
	R1 = [P5 + V_LDEPTH];
	R2 = 2;
	CC = R1 < R2;
	IF !CC JUMP _ret_bad;
	R2 = R1 << 3;
	P0 = R2;
	P1 = P5;
	P1 += V_L0CNT;
	P1 = P1 + P0;
	[P1] = R0;
	[P1 + 4] = P3;				/* the op after LOOP */
	R1 += 1;
	[P5 + V_LDEPTH] = R1;
	JUMP _ret_ok;

_op_next:
	[--SP] = RETS;
	[--SP] = (R7:4, P5:3);
	LDA P5, _var
	R1 = [P5 + V_LDEPTH];
	CC = R1 == 0;
	IF CC JUMP _ret_bad;
	R1 += -1;
	R2 = R1 << 3;
	P0 = R2;
	P1 = P5;
	P1 += V_L0CNT;
	P1 = P1 + P0;
	R0 = [P1];
	R0 += -1;
	[P1] = R0;
	CC = R0 == 0;
	IF CC JUMP 1f;
	P0 = [P1 + 4];
	[P5 + V_PC] = P0;
	JUMP _ret_ok;
1:	[P5 + V_LDEPTH] = R1;
	JUMP _ret_ok;

_op_check:
	[--SP] = RETS;
	[--SP] = (R7:4, P5:3);
	LDA P5, _var
	P3 = [P5 + V_PC];
	R4 = [P3++];				/* address */
	R5 = [P3++];				/* mask */
	R6 = [P3++];				/* value */
	[P5 + V_PC] = P3;
	R0 = R4;
	CALL _rd;
	IF !CC JUMP _ret_fail;
	R7 = R0;
	R2 = R0;
	R0 = R0 & R5;
	CC = R0 == R6;
	R1 = ST_OK;
	IF CC JUMP 1f;
	R1 = ST_CHECK;
1:	R5 = R1;
	R0 = R4;
	CALL _rec;
	IF !CC JUMP _ret_full;
	R0 = ST_CHECK;
	CC = R5 == R0;
	IF !CC JUMP _ret_ok;
	LDA P5, _var
	R0 = A_CHECK;
	[P5 + V_ABORT] = R0;
	[P5 + V_ABORTA] = R4;
	[P5 + V_ABORTV] = R7;
	JUMP _ret_fail;

_op_save:
	[--SP] = RETS;
	[--SP] = (R7:4, P5:3);
	LDA P5, _var
	P3 = [P5 + V_PC];
	R4 = [P3++];
	[P5 + V_PC] = P3;
	R7 = RF_ARMED;
	R0 = [P5 + V_ARMED];
	CC = R0 == 0;
	IF CC JUMP 1f;
	R0 = R4;
	CALL _lookup;
	R7 = RF_SAVE;
	IF !CC JUMP 1f;
	R0 = [P0 + 12];				/* kind: an action register holds nothing to keep */
	CC = R0 == 0;
	IF CC JUMP 1f;
	R0 = R4;
	CALL _rd;
	IF !CC JUMP _ret_fail;
	R2 = R0;
	R0 = R4;
	R1 = ST_SAVED;
	CALL _rec;
	IF !CC JUMP _ret_full;
	JUMP _ret_ok;
1:	LDA P5, _var
	R0 = A_REFUSED;
	[P5 + V_ABORT] = R0;
	[P5 + V_ABORTA] = R4;
	[P5 + V_ABORTV] = R7;
	JUMP _ret_fail;

_op_end:
	[--SP] = RETS;
	[--SP] = (R7:4, P5:3);
	LDA P5, _var
	R0 = 1;
	[P5 + V_DONE] = R0;
	JUMP _ret_ok;

/* The ops' common ways out. */
_ret_bad:
	LDA P5, _var
	R0 = A_BADOP;
	[P5 + V_ABORT] = R0;
	R0 = 0;
	[P5 + V_ABORTA] = R0;
	[P5 + V_ABORTV] = R0;
	JUMP _ret_fail;
_ret_full:
	LDA P5, _var
	R0 = A_FULL;
	[P5 + V_ABORT] = R0;
_ret_fail:
	(R7:4, P5:3) = [SP++];
	RETS = [SP++];
	CC = R0 < R0;
	RTS;
_ret_ok:
	(R7:4, P5:3) = [SP++];
	RETS = [SP++];
	CC = R0 == R0;
	RTS;
	EXTRAOPS

/* --- Helpers -------------------------------------------------------------------------------- */

/*
 * _bounds: CC set while the case is inside its cycle bound (CASE_CAP) and, interrupts off,
 * inside its window; else V_ABORT (A_CASE or A_CLI) and V_ABORTV (the cycles) are set. Uses
 * R0-R2, P0.
 */
_bounds:
	LDA P0, _var
	R0 = CYCLES;
	R1 = [P0 + V_T0];
	R1 = R0 - R1;
	LDI R2, CASE_CAP
	CC = R1 < R2 (IU);
	IF !CC JUMP 1f;
	R1 = [P0 + V_CLION];
	CC = R1 == 0;
	IF CC JUMP 2f;
	R1 = [P0 + V_CLIT0];
	R1 = R0 - R1;
	R2 = [P0 + V_CLIMAX];
	CC = R1 < R2 (IU);
	IF CC JUMP 2f;
	R2 = A_CLI;
	JUMP 3f;
1:	R2 = A_CASE;
3:	[P0 + V_ABORT] = R2;
	[P0 + V_ABORTV] = R1;
	R2 = 0;
	[P0 + V_ABORTA] = R2;
	CC = R0 < R0;
	RTS;
2:	CC = R0 == R0;
	RTS;

/* _wait: R0 cycles of busy waiting on CYCLES, inside the bounds. CC clear when one ended it. */
_wait:
	[--SP] = RETS;
	[--SP] = (R7:6);
	R7 = R0;
	R6 = CYCLES;
1:	CALL _bounds;
	IF !CC JUMP 2f;
	R0 = CYCLES;
	R0 = R0 - R6;
	CC = R0 < R7 (IU);
	IF CC JUMP 1b;
	CC = R0 == R0;
2:	(R7:6) = [SP++];
	RETS = [SP++];
	RTS;

/*
 * _rec: the record {R0, step << 16 | R1, R2, cycles since the case started}. CC clear when the
 * results area is full. Keeps R4-R7, P2-P5.
 */
_rec:
	[--SP] = RETS;
	[--SP] = R4;
	LDA P0, _var
	R4 = [P0 + V_STEP];
	R4 <<= 16;
	R1 = R1 | R4;
	R4 = [P0 + V_T0];
	R3 = CYCLES;
	R3 = R3 - R4;
	CALL _put;
	CC = R0 == 0;
	R4 = [SP++];
	RETS = [SP++];
	RTS;

/*
 * _put: append the record {R0, R1, R2, R3}. R0 0 done, 1 the area is full. Keeps R1-R7 and
 * P0-P5 (as passes.S's).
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
 * _rd: R0 the address; R0 its word and CC set, or CC clear with V_ABORT (A_READ: not readable;
 * A_EXC: an exception, V_ABORTV its cause) and V_ABORTA set. Uses R0-R3, P0-P2.
 */
_rd:
	[--SP] = RETS;
	R3 = R0;
	CALL _readable;
	IF !CC JUMP 2f;
.Lrd_go:
	LDA P2, _var
	R1 = 0;
	[P2 + V_EXC] = R1;
	P0 = R3;
	R0 = 0;
	.global _c_rd
_c_rd:
	R0 = [P0];
	SSYNC;
	R1 = [P2 + V_EXC];
	CC = R1 == 0;
	IF !CC JUMP 1f;
	RETS = [SP++];
	RTS;
1:	R1 = [P2 + V_CAUSE];
	R2 = A_EXC;
	JUMP 3f;
2:	LDA P2, _var
	R1 = 0;
	R2 = A_READ;
3:	[P2 + V_ABORT] = R2;
	[P2 + V_ABORTV] = R1;
	[P2 + V_ABORTA] = R3;
	R0 = 0;
	RETS = [SP++];
	CC = R0 < R0;
	RTS;

/*
 * _rdq: _rd of an address _rd has read already in this op (a poll's next read): the read
 * ranges are not searched again, so a poll sees a change within about 25 SCLK0 counts.
 */
_rdq:
	[--SP] = RETS;
	R3 = R0;
	JUMP .Lrd_go;

/*
 * _wr: write R1 to the address R0. R2 0: a case's write, every check; R2 1: a restore, the
 * address on the list but the value the one kept (its masks do not apply). CC set when written;
 * else V_ABORT (A_REFUSED with V_ABORTV the refusal: RF_ARMED, RF_LIST, RF_CLEAR, RF_SET,
 * RF_DENY; or A_EXC with the cause) and V_ABORTA. Uses R0-R3, P0-P2.
 */
_wr:
	[--SP] = RETS;
	[--SP] = (R7:4);
	R4 = R0;				/* address */
	R5 = R1;				/* value */
	R6 = R2;				/* restore */
	LDA P2, _var
	R7 = RF_ARMED;
	R0 = [P2 + V_ARMED];
	CC = R0 == 0;
	IF CC JUMP 4f;
	R0 = R4;
	CALL _lookup;				/* P0 the entry */
	R7 = RF_LIST;
	IF !CC JUMP 4f;
	CC = R6 == 0;
	IF !CC JUMP 1f;
	R0 = [P0 + 4];				/* kept clear */
	R0 = R0 & R5;
	R7 = RF_CLEAR;
	CC = R0 == 0;
	IF !CC JUMP 4f;
	R1 = [P0 + 8];				/* kept set */
	R0 = R1 & R5;
	R7 = RF_SET;
	CC = R0 == R1;
	IF !CC JUMP 4f;
	GUARD
1:	R0 = R4;
	CALL _refused;
	R7 = RF_DENY;
	IF CC JUMP 4f;
	LDA P2, _var
	R0 = 0;
	[P2 + V_EXC] = R0;
	P0 = R4;
	R0 = R5;
	.global _c_wr
_c_wr:
	[P0] = R0;
	SSYNC;
	R0 = [P2 + V_EXC];
	CC = R0 == 0;
	IF !CC JUMP 2f;
	(R7:4) = [SP++];
	RETS = [SP++];
	RTS;
2:	R7 = [P2 + V_CAUSE];
	R0 = A_EXC;
	JUMP 3f;
4:	R0 = A_REFUSED;
3:	LDA P2, _var
	[P2 + V_ABORT] = R0;
	[P2 + V_ABORTV] = R7;
	[P2 + V_ABORTA] = R4;
	(R7:4) = [SP++];
	RETS = [SP++];
	CC = R0 < R0;
	RTS;

/* _lookup: CC set when R0 is on the allow list; P0 its entry, R1 its index. Uses R1, R2, P0, P1. */
_lookup:
	LDA P0, _allow
	P1 = [P0++];
	R1 = 0;
	CC = P1 == 0;
	IF CC JUMP 3f;
1:	R2 = [P0];
	CC = R2 == R0;
	IF CC JUMP 2f;
	P0 += ENTRY_BYTES;
	R1 += 1;
	P1 += -1;
	CC = P1 == 0;
	IF !CC JUMP 1b;
3:	CC = R0 < R0;
	RTS;
2:	CC = R0 == R0;
	RTS;

/* _pin: CC set when the timer R0 is in the pin table; P0 its entry. Uses R1, P0, P1. */
_pin:
	LDA P0, _pins
	P1 = [P0++];
	CC = P1 == 0;
	IF CC JUMP 3f;
1:	R1 = [P0];
	CC = R1 == R0;
	IF CC JUMP 2f;
	P0 += PIN_BYTES;
	P1 += -1;
	CC = P1 == 0;
	IF !CC JUMP 1b;
3:	CC = R0 < R0;
	RTS;
2:	CC = R0 == R0;
	RTS;

/* _readable: CC set when R0 is in a read range and not on the never-read list. Uses R1, R2, P0,
 * P1. */
_readable:
	[--SP] = RETS;
	CALL _refused;
	IF CC JUMP 3f;
	LDA P0, _rallow
	P1 = [P0++];
	CC = P1 == 0;
	IF CC JUMP 3f;
1:	R1 = [P0++];
	R2 = [P0++];
	CC = R0 < R1 (IU);
	IF CC JUMP 2f;
	CC = R2 < R0 (IU);
	IF CC JUMP 2f;
	RETS = [SP++];
	CC = R0 == R0;
	RTS;
2:	P1 += -1;
	CC = P1 == 0;
	IF !CC JUMP 1b;
3:	RETS = [SP++];
	CC = R0 < R0;
	RTS;

/*
 * _refused: CC set when R0 is in a never-read range (as sweep.S's): the OTP controller's page,
 * the flash window and reads.tsv's `skip` rows (_deny). Uses R1, R2, P0, P1.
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
	P1 = [P0++];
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
 * _save_all: read and keep (_gsave) every allow-list register that holds state (kind not 0).
 * CC clear when a read faulted or was refused. Before any write.
 */
_save_all:
	[--SP] = RETS;
	[--SP] = (R7:4, P5:3);
	LDA P3, _allow
	R7 = [P3++];
	LDA P4, _gsave
1:	CC = R7 == 0;
	IF CC JUMP 3f;
	R7 += -1;
	R0 = [P3 + 12];				/* kind */
	CC = R0 == 0;
	IF CC JUMP 2f;
	R0 = [P3];
	CALL _rd;
	IF !CC JUMP 4f;
	[P4] = R0;
2:	P3 += ENTRY_BYTES;
	P4 += 4;
	JUMP 1b;
3:	CC = R0 == R0;
	JUMP 5f;
4:	CC = R0 < R0;
5:	(R7:4, P5:3) = [SP++];
	RETS = [SP++];
	RTS;

/*
 * _stop: the case's timer stopped at once (STOP_CFG_SET then RUN_CLR with its bit, HRM p. 935),
 * then TIMER0_RUN read until its bit is 0 (STOP_READS reads at most). Record {TIMER_RUN,
 * STOP_STEP, ST_STOP or ST_RFAIL, RUN}; a failure sets V_RFAIL.
 */
_stop:
	[--SP] = RETS;
	[--SP] = (R7:4, P5:3);
	LDA P5, _var
	R4 = [P5 + V_TBIT];
	R6 = 0;					/* what failed: 0 nothing */
	LDI R0, TIMER_STOP_CFG_SET
	R1 = R4;
	R2 = 0;
	CALL _wr;
	IF !CC JUMP 3f;
	LDI R0, TIMER_RUN_CLR
	R1 = R4;
	R2 = 0;
	CALL _wr;
	IF !CC JUMP 3f;
	R5 = STOP_READS;
1:	LDI R0, TIMER_RUN
	CALL _rd;
	IF !CC JUMP 3f;
	R2 = R0;
	R0 = R0 & R4;
	CC = R0 == 0;
	IF CC JUMP 2f;
	R5 += -1;
	CC = R5 == 0;
	IF !CC JUMP 1b;
	R6 = RS_VALUE;
	JUMP 4f;
2:	R1 = ST_STOP;
	JUMP 5f;
3:	LDA P5, _var
	R6 = [P5 + V_ABORT];
	R2 = 0;
4:	LDA P5, _var
	R0 = 1;
	[P5 + V_RFAIL] = R0;
	R1 = R6 << 8;
	R0 = ST_RFAIL;
	R1 = R1 | R0;
5:	LDI R0, STOP_INFO
	R1 = R1 | R0;
	R3 = R2;
	LDI R0, TIMER_RUN
	CALL _put;
	(R7:4, P5:3) = [SP++];
	RETS = [SP++];
	RTS;

/*
 * _restore_all: every kept register written back, last first, and read back; a write-1-to-
 * clear latch (kind KIND_W1C) is read, and only when the timer's bit (its verify mask) is set is
 * that bit written (the acknowledge; writing back the kept value would clear other timers'
 * latches); then the bit must read 0. Each a record {address, RESTORE_STEP, ST_RESTORE or
 * ST_RFAIL (aux what failed), kept, read back}; a failure sets V_RFAIL and the rest are still
 * put back.
 */
_restore_all:
	[--SP] = RETS;
	[--SP] = (R7:4, P5:3);
	LDA P3, _allow
	R7 = [P3++];
	CC = R7 == 0;
	IF CC JUMP 9f;
	R0 = R7;
	R0 += -1;
	R1 = R0 << 4;
	R2 = R0 << 2;
	R1 = R1 + R2;				/* ENTRY_BYTES (n - 1) */
	P0 = R1;
	P3 = P3 + P0;
	P0 = R2;
	LDA P4, _gsave
	P4 = P4 + P0;
1:	CC = R7 == 0;
	IF CC JUMP 9f;
	R7 += -1;
	R0 = [P3 + 12];				/* kind */
	CC = R0 == 0;
	IF CC JUMP 8f;
	R5 = [P4];				/* kept */
	R6 = [P3 + 16];				/* verify mask */
	R4 = R5;				/* expected */
	R1 = KIND_W1C;
	CC = R0 == R1;
	IF !CC JUMP 2f;
	R4 = 0;					/* its bit (the verify mask) must read 0 */
	R0 = [P3];
	CALL _rd;				/* written only when the bit is set */
	IF !CC JUMP 6f;
	R0 = R0 & R6;
	CC = R0 == 0;
	IF CC JUMP 3f;
	LDA P5, _var
	ACKVAL
	R0 = [P3];
	R2 = 0;
	CALL _wr;				/* the acknowledge, a checked write: the timer's bit
						   only, no other timer's latch is touched (ACKVAL:
						   case-mdma0 writes the bits read under the verify
						   mask, its list's kept-clear bits still checked) */
	IF !CC JUMP 6f;
	JUMP 3f;
2:	R0 = [P3];
	R1 = R4;
	R2 = 1;
	CALL _wr;
	IF !CC JUMP 6f;
3:	R0 = [P3];
	CALL _rd;
	IF !CC JUMP 6f;
	R3 = R0;				/* read back */
	R0 = R0 ^ R4;
	R0 = R0 & R6;
	CC = R0 == 0;
	R1 = ST_RESTORE;
	IF CC JUMP 7f;
	R1 = RS_VALUE;
	R1 <<= 8;
	R0 = ST_RFAIL;
	R1 = R1 | R0;
	JUMP 5f;
6:	LDA P5, _var
	R1 = [P5 + V_ABORT];
	R1 <<= 8;
	R0 = ST_RFAIL;
	R1 = R1 | R0;
	R3 = 0;
5:	LDA P5, _var
	R0 = 1;
	[P5 + V_RFAIL] = R0;
7:	LDI R0, RESTORE_INFO
	R1 = R1 | R0;
	R0 = [P3];
	R2 = R5;
	CALL _put;
8:	P3 += -ENTRY_BYTES;
	P4 += -4;
	JUMP 1b;
9:	(R7:4, P5:3) = [SP++];
	RETS = [SP++];
	RTS;

/*
 * The exception handler (EVT3). A probe's exception (RETX at _c_rd or _c_wr): its EXCAUSE into
 * _var, V_EXC set, RETX past the 16-bit instruction. Any other: EVT3 back to the OS's handler,
 * and the instruction runs again into it.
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
.Lexc_out:
	(R7:5, P5:4) = [SP++];
	ASTAT = [SP++];
	RTX;

	.section .data
	.align 4
_probe_list:
	.long 2
	.long _c_rd, _c_wr
_optab:
	.long 0, _op_rd, _op_wr, _op_sample, _op_poll, _op_wait, _op_stamp, _op_cli, _op_sti
	.long _op_loop, _op_next, _op_check, _op_save, _op_end
	EXTRATAB
	.global _var
_var:
	.space VAR3_BYTES
	.global _deny
_deny:
	DENY
	.global _allow
_allow:
	ALLOW
	.global _gsave
_gsave:
	GSAVE
	.global _pins
_pins:
	PINS
	.global _rallow
_rallow:
	RALLOW
	GTAB
