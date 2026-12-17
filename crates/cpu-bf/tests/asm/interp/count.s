# For the two-core test: counts instructions forever (two per iteration).
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R0 = 0;
again:	R0 += 1;
	JUMP again;
