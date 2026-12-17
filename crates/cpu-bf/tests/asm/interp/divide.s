# DIVS/DIVQ (PRM p. 8-210): 0.25 / 0.5 in 1.31 / 1.15 formats gives 0.5 (0x4000); the unsigned
# integer sequence the page describes (dividend shifted left once, AQ cleared, 16 DIVQ) for
# 100 / 7 gives 14.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R0.H = 0x2000; R0.L = 0;		# 0.25
	R1 = 0x4000 (Z);			# 0.5
	DIVS (R0, R1);
	DIVQ (R0, R1); DIVQ (R0, R1); DIVQ (R0, R1); DIVQ (R0, R1); DIVQ (R0, R1);
	DIVQ (R0, R1); DIVQ (R0, R1); DIVQ (R0, R1); DIVQ (R0, R1); DIVQ (R0, R1);
	DIVQ (R0, R1); DIVQ (R0, R1); DIVQ (R0, R1); DIVQ (R0, R1); DIVQ (R0, R1);
	R2 = R0.L (Z);				# 0x4000
	R3 = 200;				# 100 << 1
	R4 = 7;
	R5 = 0; ASTAT = R5;			# AQ = 0
	DIVQ (R3, R4); DIVQ (R3, R4); DIVQ (R3, R4); DIVQ (R3, R4);
	DIVQ (R3, R4); DIVQ (R3, R4); DIVQ (R3, R4); DIVQ (R3, R4);
	DIVQ (R3, R4); DIVQ (R3, R4); DIVQ (R3, R4); DIVQ (R3, R4);
	DIVQ (R3, R4); DIVQ (R3, R4); DIVQ (R3, R4); DIVQ (R3, R4);
	R6 = R3.L (Z);				# 14
	END
