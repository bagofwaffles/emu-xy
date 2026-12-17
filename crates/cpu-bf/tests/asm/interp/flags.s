# ASTAT after ALU, logic, compare, shift, rotate and bit instructions, hand-derived from the
# PRM ASTAT tables (chapter 8) and the bit definitions (p. 2-47). Each step records
# (ASTAT, R2) at P5.
	.include "bfplus.inc"
	.text
	.align 2
.macro REC
	R7 = ASTAT;
	[P5++] = R7;
	[P5++] = R2;
.endm
_start:
	P5.H = 0x1180; P5.L = 0x0400;
	R7 = 0; ASTAT = R7;
	R0.H = 0x7fff; R0.L = 0xffff;		# 0x7fffffff
	R1 = 1;
	R2 = 0;
	R2 = R0 + R1;				# 0x80000000: AN V VS
	REC
	R2 = R0 - R1;				# 0x7ffffffe: AC0 (no borrow)
	REC
	R2 = R1 - R0;				# 0x80000002: AN, borrow
	REC
	R2 = R0 + R1 (S);			# saturated 0x7fffffff: V
	REC
	R2 = R0 & R1;				# 1: AC0 and V cleared
	REC
	R2 = R1 - R1;				# 0: AZ AC0
	REC
	CC = R0 < R1;				# CC = 0; flags of R0 - R1
	REC
	CC = R1 < R0;				# CC = 1; flags of R1 - R0
	REC
	R2 = R0 << 1;				# logical: 0xfffffffe, V cleared
	REC
	R2 = R0 << 1 (S);			# arithmetic saturating: 0x7fffffff, V
	REC
	R2 = R0 >>> 31;				# 0: AZ
	REC
	R2 = -R0;				# 0x80000001: AN
	REC
	R3 = 0x8000 (Z); R3 <<= 16;		# 0x80000000
	R2 = -R3;				# 0x80000000: AN V
	REC
	R2 = ABS R3;				# 0x7fffffff: V, AN cleared
	REC
	R2 = MAX (R0, R3);			# 0x7fffffff
	REC
	R2 = MIN (R0, R3);			# 0x80000000: AN
	REC
	R4.L = 0x7000; R4.H = 0x2000;
	R2.L = R4.L + R4.H (NS);		# 0x9000: AN V
	REC
	R2.L = R4.L + R4.H (S);			# 0x7fff: V
	REC
	R6.L = 1; R6.H = 0xffff;
	R2 = R4 +|- R6;				# 0x1fff6fff: AC0 AC1
	REC
	R2 = R4 -|+ R6 (CO);			# crossed 0x70012001
	REC
	R2 = R1 - R1;				# AC0 = 1
	.short 0xc419, 0x0409			# r2 = r1 + r1 + ac0 (Rev 2.0, Figure 8-89): 3
	REC
	BITSET (R2, 31);			# 0x80000003: AN
	REC
	CC = BITTST (R2, 31);			# CC = 1
	REC
	R2 = ROT R2 BY 1;			# through CC: 7, CC = 1
	REC
	R2 = ROT R2 BY -1;			# 0x80000003, CC = 1
	REC
	END
