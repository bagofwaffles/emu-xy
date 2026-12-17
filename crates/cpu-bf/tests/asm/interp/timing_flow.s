# The timing model: CYCLES deltas over the documented branch, loop and push/pop costs (PRM pp. 4-6,
# 4-14, 4-28, 8-131). Expected deltas (model / one per instruction) are in the comments and in
# tests/timing_interp.rs.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R0 = SYSCFG;
	BITSET (R0, 1);				# CCEN
	SYSCFG = R0;
	R1 = CYCLES;
	JUMP.S 1f;				# unconditional: 1 + 4
1:	R2 = CYCLES;				# R2 - R1 = 6 / 2
	CC = R0 == R0;
	IF CC JUMP 2f (BP);			# taken, predicted taken: 1 + 4
2:	IF !CC JUMP 3f;				# not taken, predicted not taken: 1
	IF !CC JUMP 3f (BP);			# not taken, mispredicted: 1 + 8
3:	R3 = CYCLES;				# R3 - R2 = 17 / 5
	CALL sub;				# 1 + 4, then NOP and RTS (1 + 4)
	R4 = CYCLES;				# R4 - R3 = 12 / 4
	P0 = 3;
	LSETUP (4f, 5f) LC0 = P0;		# loop top is the next instruction
4:	NOP;
5:	NOP;					# three zero-overhead iterations
	R5 = CYCLES;				# R5 - R4 = 13 / 9 (H-DAG-RAW: P0 into LSETUP)
	P0 = 3;
	LSETUP (6f, 7f) LC1 = P0;		# loop top beyond the next instruction
	NOP;
6:	NOP;
7:	NOP;					# first loop-back + 3 (LOOP-FIRST-SOFF)
	R6 = CYCLES;				# R6 - R5 = 17 / 10 (and H-DAG-RAW)
	[--SP] = (R7:4);			# 4 registers (B-PUSHPOP-MULTI)
	(R7:4) = [SP++];			# the same
	R7 = CYCLES;				# R7 - R6 = 11 / 3
	END
sub:	NOP;
	RTS;
