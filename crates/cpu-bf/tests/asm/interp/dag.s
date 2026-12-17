# DAG addressing: circular buffering with post-increment, modify-register and immediate
# forms, halfword DSP loads, bit-reversed carry adds (PRM pp. 1-12, 6-8, 8-97).
	.include "bfplus.inc"
	.text
	.align 2
_start:
	P0.H = 0x1180; P0.L = 0x0500;
	R0 = 1; P1 = P0; P2 = 8;
	LSETUP (ft, fb) LC0 = P2;
ft:	[P1++] = R0;
fb:	R0 += 1;				# words 1..8 at P0
	I0 = P0; B0 = P0; L0 = 16; M0 = 8;
	R1 = [I0++];				# 1, I0 = P0 + 4
	R2 = [I0++M0];				# 2, I0 = P0 + 12
	R3 = [I0++];				# 4, I0 = P0 + 16 wraps to P0
	.short 0x9c84				# r4 = [i0--] (DspLdSt, Figure 8-94): 1, I0 = P0 - 4 wraps to P0 + 12
	I0 -= M0;				# P0 + 4
	R5 = 0;
	R5.L = W[I0++];				# low half of word 2: 2, I0 = P0 + 6
	I0 += 2;				# P0 + 8
	R6 = 0;
	R6.H = W[I0];				# 3 into the high half
	I1 = 0; L1 = 0; M1.H = 0x8000; M1.L = 0;
	I1 += M1 (BREV);			# 0x80000000
	I1 += M1 (BREV);			# 0x40000000
	I1 += M1 (BREV);			# 0xc0000000
	R7 = I1;
	P3 = 4; P4 = 8;
	P3 += P4 (BREV);			# 0xc
	I2 = P0; B2 = P0; L2 = 8;
	I2 -= 4;				# wraps to P0 + 4
	I2 += 4;				# P0 + 8 wraps to P0
	P5 = I2;
	END
