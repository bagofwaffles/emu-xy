# Zero-count loops: LSETUPZ skips the body (bottom included) at count 0, LSETUPLEZ at count <= 0.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R0 = 0; R1 = 0; R2 = 0; R3 = 0; R4 = 0; R5 = 0; R6 = 0; R7 = 0;
	P1 = 0;
	LSETUPZ 0, 1, bot1
	R0 += 1;
bot1:	R1 += 1;			# skipped: R0 = R1 = 0
	P1 = 2;
	LSETUPZ 1, 1, bot2
	R2 += 1;
bot2:	R3 += 1;			# R2 = R3 = 2
	P2 = -1 (X);
	LSETUPLEZ 0, 2, bot3
	R4 += 1;
bot3:	R5 += 1;			# skipped: R4 = R5 = 0
	P2 = 3;
	LSETUPLEZ 1, 2, bot4
	R6 += 1;
bot4:	R7 += 1;			# R6 = R7 = 3
	END
