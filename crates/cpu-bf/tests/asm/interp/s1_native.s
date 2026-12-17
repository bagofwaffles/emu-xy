# Operations the translator compiles rather than leaving to its generic slow path:
# - every Dsp32Mac / Dsp32Mult row other than the pure 32 x 32 multiply, through `h_mac` and
#   the interpreter's own `apply_mac`: the 16-bit multiplies (Mult16 p. 8-83, both units
#   ParaMult16AndMult16 p. 8-93) with fractional rounding, (T), (IS), (FU) and (M), biased
#   rounding (ASTAT.RND_MOD), saturation (V, VS sticky); the 16-bit MACs (pp. 8-52 to 8-83)
#   with the result moves, the accumulator-to-register move (AZ/AN), (W32) overflow (AV0,
#   AV0S sticky); the 64-bit pair product (Mult32 p. 8-85, Rev 2.1, encoded by hand as in
#   dsp.s) with its saturation;
# - PACK (Pack16Vec, p. 8-189) and the 16-bit logical shift by an immediate (LShift16,
#   p. 8-115: AZ/AN of the half, V cleared, VS kept, the other half kept);
# each also as slot 0 of a bundle whose load rewrites a source.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	P2.H = 0x1180; P2.L = 0x0200;
	R0.H = 0x4000; R0.L = 0x8000;
	R1.H = 0x8000; R1.L = 0x7fff;
	# ---- Mult16 ----
	R2 = 0;
	R2.L = R0.L * R1.L;
	R2.H = R0.H * R1.H;
	[P2++] = R2; R7 = ASTAT; [P2++] = R7;
	R3.L = R1.H * R1.H;			# -1 * -1 saturates: V, VS
	[P2++] = R3; R7 = ASTAT; [P2++] = R7;
	R3 = R0.L * R1.L (IS);
	R4 = R0.H * R1.L (FU);
	[P2++] = R3; [P2++] = R4; R7 = ASTAT; [P2++] = R7;
	R5.H = R0.L * R1.H, R5.L = R0.H * R1.L;
	R6.L = R0.L * R1.H (T);
	R6.H = R0.L * R1.H (M);
	[P2++] = R5; [P2++] = R6; R7 = ASTAT; [P2++] = R7;
	# rounding at exactly one half: unbiased, then biased (RND_MOD, ASTAT bit 8)
	R0.L = 0x0001; R1.L = 0x4000;
	R2.L = R0.L * R1.L;
	R7 = ASTAT; BITSET (R7, 8); ASTAT = R7;
	R2.H = R0.L * R1.L;
	R7 = ASTAT; [P2++] = R2; [P2++] = R7;
	BITCLR (R7, 8); ASTAT = R7;
	# ---- 16-bit MACs ----
	R0.H = 0x4000; R0.L = 0x8000;
	R1.H = 0x8000; R1.L = 0x7fff;
	A0 = R0.L * R1.L;
	A0 += R0.H * R1.H;
	R2.L = (A0 += R0.L * R1.L);
	A1 = R0.H * R1.L, A0 -= R0.L * R1.H;
	R3.H = A1, R3.L = A0;
	R4 = A0;
	[P2++] = R2; [P2++] = R3; [P2++] = R4; R7 = ASTAT; [P2++] = R7;
	A1 = 0; A0 = 0;
	R3.H = A1, R3.L = A0;			# AZ from the move
	R7 = ASTAT; [P2++] = R3; [P2++] = R7;
	R4.H = 0x7fff; R4.L = 0xffff; A0 = R4;
	A0 += R1.H * R1.H (W32);		# (W32) overflow: AV0, AV0S
	R7 = ASTAT; [P2++] = R7;
	R5 = A0.W; [P2++] = R5;
	# ---- the 64-bit pair product ----
	R2.H = 0x1234; R2.L = 0x5678;
	R3.H = 0x9abc; R3.L = 0xdef0;
	.short 0xc219, 0x2013			# r1:0 = r2 * r3
	[P2++] = R0; [P2++] = R1; R7 = ASTAT; [P2++] = R7;
	.short 0xc259, 0x2013			# r1:0 = r2 * r3 (is)
	[P2++] = R0; [P2++] = R1; R7 = ASTAT; [P2++] = R7;
	R2.H = 0x8000; R2.L = 0; R3 = R2;
	.short 0xc219, 0x2013			# -1 * -1 saturates: V, VS
	[P2++] = R0; [P2++] = R1; R7 = ASTAT; [P2++] = R7;
	# ---- PACK and LShift16 by an immediate ----
	R0.H = 0x8421; R0.L = 0x0f0f;
	R1.H = 0xa5a5; R1.L = 0x0001;
	R4 = PACK (R0.L, R1.H);
	R5 = PACK (R1.L, R0.L);
	[P2++] = R4; [P2++] = R5;
	R5 = 0;
	R5.L = R0.H << 3;
	R5.H = R0.L >> 15;			# 0: AZ; V cleared, VS kept
	R7 = ASTAT; [P2++] = R5; [P2++] = R7;
	R6 = R0;
	R6.H = R6.H >> 1;
	R6.L = R1.L << 15;			# negative half: AN
	R7 = ASTAT; [P2++] = R6; [P2++] = R7;
	R2.L = 0x8000; R2.H = 0x0003;
	R2.L = R2.L << 1;			# the bit shifted out is lost: 0, AZ
	R7 = ASTAT; [P2++] = R2; [P2++] = R7;
	R2.H = R2.H << 14;			# 0xc000: AN
	R7 = ASTAT; [P2++] = R2; [P2++] = R7;
	# ---- as slot 0 of a bundle: the load rewrites a source after it is read ----
	I0 = P2; L0 = 0;
	R7.H = 0x1357; R7.L = 0x2468; [P2] = R7;
	R0.H = 0x4000; R0.L = 0x8000;
	R1.H = 0x8000; R1.L = 0x7fff;
	R2.L = R0.L * R1.L || R1 = [I0] || NOP;
	A0 = R0.H * R1.L || R0 = [I0] || NOP;
	R0.L = 0x8000;
	R3 = PACK (R0.L, R1.H) || R0 = [I0] || NOP;
	R4.L = R0.H << 2 || R0 = [I0] || NOP;
	R6 = A0;
	[P2++] = R0; [P2++] = R1; [P2++] = R2; [P2++] = R3; [P2++] = R4; [P2++] = R6;
	R7 = ASTAT; [P2++] = R7;
	END
