# Benchmark: a mixed program. 40,000 outer iterations, each: a call with a stack frame, an inner
# hardware loop of 64 load / multiply / add / store / conditional-branch steps over a buffer, and a
# software-counted exit test. About 12.5 M instructions.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	P0.H = 0x1180; P0.L = 0x0000;		# buffer, 256 bytes
	P2.H = 0; P2.L = 40000;			# outer count
	R5 = 3; R6 = 7; R7 = 0;
	P4 = 64;
outer:
	CALL frame;
	P3 = P0;
	LSETUP (itop, ibot) LC1 = P4;
itop:	R0 = [P3];
	R1 = R0 * R5;
	R1 = R1 + R6;
	[P3++] = R1;
	CC = R1 < 0;
	IF CC JUMP skip;
	R7 += 1;
skip:	NOP;
ibot:	R2 = R2 + R1;
	P2 += -1;
	CC = P2 == 0;
	IF !CC JUMP outer;
	END
frame:
	LINK 8;
	[FP + -4] = R7;
	R4 = [FP + -4];
	R4 = R4 + R6;
	UNLINK;
	RTS;
