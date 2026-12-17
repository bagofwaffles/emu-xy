# ASTAT across a chain (a bug an earlier chaining design had): block A writes CC and
# chains to block B, which writes no flag before its slow-path instruction. With ASTAT passed
# between blocks as an argument, B must still store it before the helper: `h_slow` executes the
# shift on `regs.astat` (it writes AZ, AN, V and keeps CC, PRM "ASHIFT"), so a stale ASTAT in
# memory would bring back the CC from before A, which `R5 = CC` then reads.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R0 = 0; R2 = 0; R3 = 1; R4 = 1; R6 = 0; R7 = 0;
	P2 = 200;
blk_a:	R0 += 1;
	CC = BITTST (R0, 0);
	JUMP blk_b;
blk_b:	R2 = ASHIFT R3 BY R4.L;			# slow path, reads and writes ASTAT
	R5 = CC;
	R6 = R6 + R5;
	R7 = R7 + R2;
	P2 += -1;
	CC = P2 == 0;
	IF !CC JUMP blk_a;
	END
