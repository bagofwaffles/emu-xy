# Hardware loops entered through LSETUP as the PRM describes them: a classic form with register
# count, a one-instruction loop (top == bottom), and the Blackfin+ immediate-count form.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R0 = 0; R1 = 0; R2 = 0; R3 = 0;
	P0 = 5;
	LSETUP (top1, bot1) LC0 = P0;
top1:	R0 += 1;
bot1:	R1 += 1;			# R0 = R1 = 5
	P1 = 7;
	LSETUP (one, one) LC1 = P1;
one:	R2 += 1;			# R2 = 7
	LSETUP_IMM 0, 9, bot3
	R3 += 2;
bot3:	R3 += 1;			# R3 = 27
	P2 = 6;
	LSETUP (top4, bot4) LC0 = P2 >> 1;
top4:	R4 += 1;
	NOP;
bot4:	R5 += 1;			# 3 iterations
	R6 = LC0;			# 0 after the loop
	END
