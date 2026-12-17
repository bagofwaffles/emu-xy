# PRM-literal cases a semantics review found both tiers deviating from (numbered F1 to F5
# here), with the vit_max examples of pp. 8-242 and
# 8-243. Results at 0x11800480; the expectations are in tests/interp_prm_semantics.rs.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	P0.H = 0x1180; P0.L = 0x0480;
	# F1: ">>>=" by a register magnitude of 32 or more gives 0xffffffff for a negative
	# value (AShift32 page, p. 8-111), not 0.
	R0.H = 0x8000; R0.L = 0;
	R1 = 32 (z);
	R0 >>>= R1;				# PRM: 0xffffffff
	R2.H = 0x8000; R2.L = 1;
	R3 = 40 (z);
	R2 >>>= R3;				# PRM: 0xffffffff
	R4.H = 0x4000; R4.L = 0;
	R4 >>>= R1;				# 0 either way
	[P0++] = R0; [P0++] = R2; [P0++] = R4;
	# F2: bxorshift (A0, Dreg) shifts A0 left before the XOR reduction (BXOR_NF, p. 8-220,
	# Figure 8-36): A0 = 1, mask 2 -> (A0 << 1) & 2 has odd parity.
	R5 = 1 (z);
	A0 = R5;
	R6 = 2 (z);
	R7 = 0;
	R7.L = CC = BXORSHIFT (A0, R6);		# PRM: 1
	R6 = A0.W;				# 2 either way
	[P0++] = R7; [P0++] = R6;
	# F3: saa saturates each unsigned 16-bit accumulator lane (p. 8-234): A0.L = 0xfff0
	# plus |0x20 - 0| saturates to 0xffff.
	R0.L = 0xfff0; R0.H = 0xfff0;
	A0 = 0; A1 = 0;
	A0.L = R0.L; A0.H = R0.H;
	R0 = 0x20 (z); R1 = 0; R2 = 0; R3 = 0;
	R5 = 0; I0 = R5; I1 = R5;
	SAA (R1:0, R3:2);
	R5 = A0.W;				# PRM: 0xfff0ffff
	[P0++] = R5;
	# F4: vit_max (asr) enters the history bit at A0.W bit 31 (Figure 8-75) and leaves
	# A0.X zero. Two selections, one from each half, so one bit is set whichever value
	# the figure assigns to "high half won".
	A0 = 0;
	R0.H = 5; R0.L = 3;			# high half wins
	R1.H = 3; R1.L = 5;			# low half wins
	R6.L = VIT_MAX (R0) (ASR);
	R6.L = VIT_MAX (R1) (ASR);
	R7 = A0.W;				# PRM: 0x80000000 or 0x40000000
	R4 = 0; R4.L = A0.X;			# PRM: 0
	[P0++] = R7; [P0++] = R4;
	# F5: the dual form enters src_reg_1's bit first, then src_reg_0's (p. 8-238): A0 ends
	# as (bit of R1) << 1 | (bit of R0). The single (asl) form gives the convention bit c.
	A0 = 0;
	R2.L = VIT_MAX (R0) (ASL);
	R3 = A0.W;				# c
	A0 = 0;
	R2 = VIT_MAX (R0, R1) (ASL);
	R1 = A0.W;				# PRM: (!c << 1) | c
	[P0++] = R3; [P0++] = R1;
	# F4, the p. 8-243 example: r3.l = vit_max (r1) (asr) with A0 = 0x00FFFFFFFF gives
	# R3.L = 0x1234 and A0 = 0x00FFFFFFFF (A0.W shifts right, the bit enters at bit 31).
	R0 = -1;
	A0.W = R0;
	R5 = 0;
	A0.X = R5.L;
	R1.H = 0x1234; R1.L = 0xfade;
	R3 = 0;
	R3.L = VIT_MAX (R1) (ASR);
	R6 = A0.W;
	R4 = 0; R4.L = A0.X;
	[P0++] = R3; [P0++] = R6; [P0++] = R4;
	# F5, the p. 8-242 examples. r7 = vit_max (r1, r0) (asr): R7 = 0xFEED0000 and
	# A0 = 0x0080000000 (src_reg_1's bit 0 first, then src_reg_0's bit 1 at bit 31).
	A0 = 0;
	R1.H = 0xfeed; R1.L = 0xbeef;
	R0.H = 0xdeaf; R0.L = 0;
	R7 = VIT_MAX (R1, R0) (ASR);
	R6 = A0.W;
	R4 = 0; R4.L = A0.X;
	[P0++] = R7; [P0++] = R6; [P0++] = R4;
	# r5 = vit_max (r3, r2) (asl): R5 = 0 and A0 = 2.
	A0 = 0;
	R3.H = 0xffff; R3.L = 0;
	R2.H = 0; R2.L = 0xffff;
	R5 = VIT_MAX (R3, R2) (ASL);
	R6 = A0.W;
	[P0++] = R5; [P0++] = R6;
	END
