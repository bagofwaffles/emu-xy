# Two loops ending on the same instruction (LB0 == LB1): the PRM has loop unit 1 (inner) loop
# back first and unit 0 only once LC1 is exhausted. R0 = 12, R1 = 3, R2 = 12.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R0 = 0; R1 = 0; R2 = 0;
	P0 = 3;
	P1 = 4;
	LSETUP (otop, bot) LC0 = P0;
otop:	R1 += 1;
	LSETUP (itop, bot) LC1 = P1;
itop:	R0 += 1;
bot:	R2 += 1;
	END
