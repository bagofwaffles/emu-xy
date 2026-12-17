# A loop whose trip leaves the registers as it found them but counts in memory: the store
# changes a word every trip, so no trip is steady and nothing may be skipped. With the negative
# control (a changing store counted as steady) the count comes out short.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	.include "wl_prologue.inc"
main:
	[--SP] = RETI;
wait:
	R0 = [P3];
	R0 += 1;
	[P3] = R0;
	R0 = 0;
	R1 = B[P2] (Z);
	CC = R1 == 0;
	IF CC JUMP wait;
	R2 = [P3];
	END
isr:
	[--SP] = R7;
	R7 = 0x2a;
	B[P2] = R7;
	R7 = [SP++];
	R4 += 1;
	RTI;
