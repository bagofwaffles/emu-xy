# Operations the translator compiles natively: the 33-bit rotate through CC (ShiftRot32,
# PRM p. 8-102) by an immediate and by a register (the low six bits of Dreg_lo, signed: 32 is
# -32, 0x3f is -1), the bit-field extract (ShiftExtract, p. 8-26, Table 8-5: (Z) and (X), a
# zero length, a field running off bit 31, pattern bits outside 12:8 and 4:0 ignored; AC0 and V
# cleared, VS sticky), and the accumulating 32 x 32 rows of Dsp32Mult (Mac32 p. 8-72,
# Mac32WithMv p. 8-74, the pair move p. 8-289; Rev 2.1, encoded by hand as in dsp.s: assign,
# add, subtract, IS/FU/M/T modes, the pair destination, AV0 on 72-bit saturation with AV0S
# sticky, V on extraction). Each also runs as slot 0 of a bundle whose load rewrites a source.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	P2.H = 0x1180; P2.L = 0x0200;
	# ---- ROT by an immediate ----
	R0.H = 0x8000; R0.L = 0x0001;
	CC = R0 < R0;				# CC = 0
	R1 = ROT R0 BY 1;			# 0x00000002, CC = 1
	R2 = ROT R1 BY 1;			# CC in at the bottom: 0x00000005, CC = 0
	[P2++] = R1; [P2++] = R2;
	R7 = ASTAT; [P2++] = R7;
	R3 = ROT R0 BY -1;			# 0x40000000, CC = 1
	R4 = ROT R3 BY -32;			# a 33-bit rotate right by 32 is left by 1
	[P2++] = R3; [P2++] = R4;
	R7 = ASTAT; [P2++] = R7;
	R5 = ROT R0 BY 31;
	R6 = ROT R5 BY 0;			# unchanged, CC kept
	[P2++] = R5; [P2++] = R6;
	R7 = ASTAT; [P2++] = R7;
	R0 = ROT R0 BY 7;			# same register as source and destination
	[P2++] = R0;
	R7 = ASTAT; [P2++] = R7;
	# ---- ROT by a register ----
	R0.H = 0xc000; R0.L = 0x0003;
	CC = R0 == R0;				# CC = 1
	R5 = 1;
	R1 = ROT R0 BY R5.L;
	R5 = -1;
	R2 = ROT R1 BY R5.L;
	[P2++] = R1; [P2++] = R2;
	R7 = ASTAT; [P2++] = R7;
	R5 = 32;				# low six bits 0x20: -32
	R1 = ROT R0 BY R5.L;
	R5 = 33;				# 0x21: -31
	R2 = ROT R0 BY R5.L;
	[P2++] = R1; [P2++] = R2;
	R7 = ASTAT; [P2++] = R7;
	R5 = 0x7f;				# 0x3f: -1
	R1 = ROT R0 BY R5.L;
	R5.H = 0x1234; R5.L = 0x0040;		# 0: unchanged; bits above five ignored
	R2 = ROT R1 BY R5.L;
	[P2++] = R1; [P2++] = R2;
	R7 = ASTAT; [P2++] = R7;
	R5 = 31;
	R1 = ROT R0 BY R5.L;
	[P2++] = R1;
	R7 = ASTAT; [P2++] = R7;
	# ---- EXTRACT ----
	R0.H = 0x7fff; R0.L = 0xffff;
	R1 = 1;
	R2 = R0 + R1 (NS);			# V, VS
	R2.H = 0xffff; R2.L = 0xffff;
	R2 = R2 + R1 (NS);			# AC0 (and V cleared, VS kept)
	R0 = R0 + R1 (NS);			# V again
	R4.H = 0xf00f; R4.L = 0x00f8;
	R5 = 0x0404;				# position 4, length 4
	R6 = EXTRACT (R4, R5.L) (Z);		# 0xf: AC0 and V cleared
	[P2++] = R6;
	R7 = ASTAT; [P2++] = R7;
	R6 = EXTRACT (R4, R5.L) (X);		# 0xffffffff: AN
	[P2++] = R6;
	R7 = ASTAT; [P2++] = R7;
	R5 = 0x0800;				# length 0: 0, AZ
	R6 = EXTRACT (R4, R5.L) (X);
	[P2++] = R6;
	R7 = ASTAT; [P2++] = R7;
	R5 = 0x1c08;				# position 28, length 8: the field runs off bit 31
	R6 = EXTRACT (R4, R5.L) (X);
	R3 = EXTRACT (R4, R5.L) (Z);
	[P2++] = R6; [P2++] = R3;
	R5 = 0x011f;				# position 1, length 31
	R6 = EXTRACT (R4, R5.L) (X);
	R3 = EXTRACT (R4, R5.L) (Z);
	[P2++] = R6; [P2++] = R3;
	R5 = 0x1f01;				# position 31, length 1
	R6 = EXTRACT (R4, R5.L) (X);
	[P2++] = R6;
	R7 = ASTAT; [P2++] = R7;
	R5.H = 0x5555; R5.L = 0xe4e4;		# bits 15:13 and 7:5 ignored: position 4, length 4
	R6 = EXTRACT (R4, R5.L) (Z);
	R4 = EXTRACT (R4, R5.L) (X);		# same register as source and destination
	[P2++] = R6; [P2++] = R4;
	R7 = ASTAT; [P2++] = R7;
	# ---- 32 x 32 MAC into A1:0 ----
	R0.H = 0x4000; R0.L = 0x0001;
	R1.H = 0x0003; R1.L = 0x8001;
	R2.H = 0xfff0; R2.L = 0x1234;
	R3.H = 0x0123; R3.L = 0x4567;
	.short 0xc201, 0x0001			# a1:0 = r0 * r1
	R6 = A1.W; R7 = A0.W; [P2++] = R6; [P2++] = R7;
	.short 0xc201, 0x0801			# a1:0 += r0 * r1
	R6 = A1.W; R7 = A0.W; [P2++] = R6; [P2++] = R7;
	.short 0xc241, 0x1013			# a1:0 -= r2 * r3 (is)
	R6 = A1.W; R7 = A0.W; [P2++] = R6; [P2++] = R7;
	R6 = A1.X; [P2++] = R6;
	.short 0xc241, 0x2901			# r4 = (a1:0 += r0 * r1) (is)
	.short 0xc221, 0x2941			# r5 = (a1:0 += r0 * r1) (t)
	[P2++] = R4; [P2++] = R5;
	R7 = ASTAT; [P2++] = R7;
	.short 0xc209, 0x2881			# r3:2 = (a1:0 += r0 * r1)
	[P2++] = R2; [P2++] = R3;
	.short 0xc281, 0x0001			# a1:0 = r0 * r1 (fu)
	R6 = A1.W; R7 = A0.W; [P2++] = R6; [P2++] = R7;
	.short 0xc301, 0x0802			# a1:0 += r0 * r2 (m): r2 unsigned
	R6 = A1.W; R7 = A0.W; [P2++] = R6; [P2++] = R7;
	# 72-bit saturation: the pair just below 2^71, then a positive product
	R6 = 0x7f; A1.X = R6.L;
	R6 = -1; A1.W = R6; A0.W = R6;
	.short 0xc201, 0x0801			# a1:0 += r0 * r1: AV0, AV0S
	R6 = A1.W; R7 = A0.W; [P2++] = R6; [P2++] = R7;
	R6 = A1.X; [P2++] = R6;
	R7 = ASTAT; [P2++] = R7;
	.short 0xc241, 0x3940			# r5 = a1:0 (is): saturates to 32 bits, V; AV0 kept
	[P2++] = R5;
	R7 = ASTAT; [P2++] = R7;
	.short 0xc201, 0x0001			# a1:0 = r0 * r1: AV0 cleared, AV0S kept
	R7 = ASTAT; [P2++] = R7;
	.short 0xc249, 0x3880			# r3:2 = a1:0 (is): the pair move
	[P2++] = R2; [P2++] = R3;
	# RND_MOD (biased rounding) set by the slow path in the same block
	R7 = ASTAT; BITSET (R7, 8); ASTAT = R7;
	.short 0xc209, 0x2881			# r3:2 = (a1:0 += r0 * r1)
	.short 0xc2c1, 0x2941			# r5 = (a1:0 += r0 * r1) (iu)
	[P2++] = R2; [P2++] = R3; [P2++] = R5;
	R7 = ASTAT; [P2++] = R7;
	# ---- in bundles: slot 0 reads R1 before the load rewrites it ----
	I0 = P2; L0 = 0;
	R7.H = 0x8001; R7.L = 0x7ffe; [P2] = R7;
	R7.H = 0x0102; R7.L = 0x0304; [P2 + 4] = R7;
	R7.H = 0xa5a5; R7.L = 0x0f0f; [P2 + 8] = R7;
	R7.H = 0x1111; R7.L = 0x2222; [P2 + 12] = R7;
	R0.H = 0x0002; R0.L = 0xfffe;
	R1.H = 0xffff; R1.L = 0x0001;
	R5 = 0x0408;
	CC = R0 == R0;
	R2 = ROT R1 BY 1 || R1 = [I0++] || NOP;
	R3 = ROT R1 BY R5.L || [I0++] = R1 || NOP;
	R6 = EXTRACT (R1, R5.L) (X) || R1 = [I0++] || NOP;
	.short 0xca01, 0x0801, 0x9c01, 0x0000	# a1:0 += r0 * r1 || r1 = [i0++] || nop
	.short 0xca41, 0x2901, 0x9c01, 0x0000	# r4 = (a1:0 += r0 * r1) (is) || r1 = [i0++] || nop
	[P2++] = R2; [P2++] = R3; [P2++] = R6; [P2++] = R4;
	R7 = ASTAT; [P2++] = R7;
	R6 = A1.W; R7 = A0.W; [P2++] = R6; [P2++] = R7;
	END
