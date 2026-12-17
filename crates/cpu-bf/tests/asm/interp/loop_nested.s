# Nested loops with distinct bottoms: outer LC0 = 3, inner LC1 = 4.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R0 = 0; R1 = 0; R2 = 0;
	P0 = 3;
	P1 = 4;
	LSETUP (otop, obot) LC0 = P0;
otop:	R1 += 1;
	LSETUP (itop, ibot) LC1 = P1;
itop:	R0 += 1;
ibot:	R2 += 2;
obot:	R3 += 1;			# R0 = 12, R1 = 3, R2 = 24, R3 = 3
	END
