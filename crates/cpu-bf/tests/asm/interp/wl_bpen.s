# A RAM poll with SYSCFG.BPEN set (the branch predictor on: the loop's conditional branch takes
# the predicted cost) and CYCLES counting. The tests flip BPEN between turns, so a proof kept
# from a turn under one setting is met under the other, where its exit costs differ. Ended by
# the handler's store.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	.include "wl_prologue.inc"
main:
	[--SP] = RETI;
	R0 = SYSCFG;
	BITSET(R0, 1);
	BITSET(R0, 8);
	SYSCFG = R0;
	R5 = 0;
wait:
	R0 = B[P2] (Z);
	R5 += 0;
	CC = R0 == 0;
	IF CC JUMP wait (BP);
	R1 = R5;
	END
isr:
	[--SP] = R7;
	R7 = 0x2a;
	B[P2] = R7;
	R7 = [SP++];
	R4 += 1;
	RTI;
