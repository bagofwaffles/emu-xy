# Hardware loop edge cases (PRM pp. 4-28, 8-132): counts of 1 and 0, the LSETUP form without a
# count, LC written by a register move inside the loop, a jump out of a loop body, and a
# Blackfin+ immediate count near the field's limit.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R0 = 0; R1 = 0; R2 = 0; R3 = 0; R4 = 0; R5 = 0; R6 = 0; R7 = 0;
	P0 = 1;
	LSETUP (la, la) LC0 = P0;
la:	R0 += 1;				# once: R0 = 1
	P0 = 0;
	LSETUP (lb, lb) LC0 = P0;
lb:	R1 += 1;				# straight-line: R1 = 1
	R2 = 3;
	LC1 = R2;
	LSETUP (lc, lc) LC1;			# keeps LC1 = 3
lc:	R2 += 1;				# R2 = 6
	P0 = 10;
	R4 = 1;
	LSETUP (ld, lde) LC0 = P0;
ld:	R3 += 1;
	LC0 = R4;				# a move into LC0: count 1, so no loop-back
lde:	R5 += 1;				# R3 = R5 = 1
	P0 = 3;
	LSETUP (lp5, lp5b) LC0 = P0;
lp5:	R6 += 1;
	JUMP lp5c;				# leaves the body; LB0/LC0 stay armed
lp5b:	R7 += 1;
lp5c:	LSETUP_IMM 1, 991, lf
lf:	R7 += 1;				# R7 = 991
	END
