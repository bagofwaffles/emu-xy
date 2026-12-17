# Entries the pinned tier declines: an ASTAT whose AC0 differs from AC0_COPY (PRM,
# "Arithmetic Status Register": two copies of the carry) cannot be held in the host flags, so the
# trampoline declines and the dispatcher runs the block on another tier. A block
# is compiled into the pinned tier alone (no Cranelift function), so the decline runs it in tier
# 0, and after its 128th dispatch there on Cranelift. `ASTAT = R0` with AC0 set and AC0_COPY
# clear leaves pinned code after it; the next block is then entered with that ASTAT. `R1 = ASTAT`
# reads every flag back, so a tier that lost one shows in R6 or R7.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	P2 = 300;
	R6 = 0;
	R7 = 0;
top:
	R0 = 0x1000 (Z);
	ASTAT = R0;
	JUMP blk;
blk:
	R1 = ASTAT;
	R6 = R6 + R1;
	R0 = 0x0004 (Z);
	ASTAT = R0;
	JUMP blk2;
blk2:
	R1 = ASTAT;
	R7 = R7 + R1;
	R0 = 0x1004 (Z);
	ASTAT = R0;
	P2 += -1;
	CC = P2 == 0;
	IF !CC JUMP top;
	END
