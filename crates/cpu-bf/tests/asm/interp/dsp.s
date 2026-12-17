# MAC modes and extraction (PRM pp. 2-21 to 2-33, 8-68 to 8-95): fractional and integer
# products, accumulation, rounding and saturation on extraction, W32, ISS2, and the Blackfin+
# 32-bit multiplies (Rev 2.1, hand-encoded from Figure 8-91).
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R0.L = 0x4000; R0.H = 0xc000;		# 0.5, -0.5
	R1.L = 0x2000; R1.H = 0x7fff;		# 0.25, 1 - 2^-15
	A0 = R0.L * R1.L;			# 0.125 = 0x1000_0000
	R2 = A0.W;
	A0 += R0.H * R1.L;			# -0.125: A0 = 0
	R3 = A0.W;
	R4 = 0;
	R4.L = (A0 += R0.L * R1.L);		# A0 = 0x1000_0000, rounded upper half 0x1000
	A1 = R0.L * R0.L (IS);			# integer 0x1000_0000
	R5 = (A1 += R0.L * R0.L) (IS);		# 0x2000_0000
	R6 = 0;
	R6.H = R0.L * R1.H;			# 0x3fff8000: the midpoint rounds to even, 0x4000
	R7 = R0.L * R1.L (IS);			# 0x0800_0000 into a 32-bit register
	R4.H = R0.L * R1.L (ISS2);		# integer 0x0800_0000 scaled x2: saturates to 0x7fff
	R1.L = 0x8000;
	A1 = R1.L * R1.L (W32);			# the W32 special case: 0x7fffffff
	R3.H = 0x0000; R3.L = 0x0000;
	R3 = A1.W;
	P0.H = 0x1180; P0.L = 0x0480;
	[P0++] = R2; [P0++] = R3; [P0++] = R4; [P0++] = R5; [P0++] = R6; [P0++] = R7;
	# 32 x 32 (Rev 2.1): R0 = 0.5, R1 = 0.25 as 1.31 fractions
	R0.H = 0x4000; R0.L = 0;
	R1.H = 0x2000; R1.L = 0;
	.short 0xc219, 0x2081			# r3:2 = r0 * r1 : 64-bit 0.125 = 0x1000_0000_0000_0000
	.short 0xc211, 0x2101			# r4 = r0 * r1   : rounded upper 32 bits 0x1000_0000
	.short 0xc201, 0x0001			# a1:0 = r0 * r1
	.short 0xc201, 0x3940			# r5 = a1:0      : 0x1000_0000
	R6 = A1.W; R7 = A0.W;			# A1 = 0x1000_0000, A0 = 0
	[P0++] = R2; [P0++] = R3; [P0++] = R4; [P0++] = R5; [P0++] = R6; [P0++] = R7;
	END
