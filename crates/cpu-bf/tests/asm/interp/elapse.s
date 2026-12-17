# Progress reported to the bus before each MMR access (`Bus::elapse`): system MMR
# reads and writes that are not the first instruction of their block, in a loop whose block
# chains to itself, and one more after it. The bus sees the instructions completed before
# each access.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	P0.H = 0x2004; P0.L = 0x3000;		# a system MMR: the bus's, not the core's
	R0 = 0;
	R1 = 5;
	R2 = 1;
	[P0] = R0;
again:
	R0 = R0 + R2;
	R3 = [P0 + 4];
	R3 += 1;
	[P0 + 8] = R0;
	CC = R0 < R1;
	IF CC JUMP again;
	R5 = 2;
	R4 = [P0 + 12];
	END
