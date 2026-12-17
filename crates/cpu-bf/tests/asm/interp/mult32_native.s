# The 32 x 32 multiply to one register in the MAC syntax (PRM p. 8-288), compiled natively
# through the interpreter's own `mac::mult32`: the default fractional form, the
# integer, unsigned and mixed modes, truncation, saturation (V, VS sticky), ASTAT.RND_MOD
# (biased rounding) written by the slow path in the same block, and the multiply in a bundle.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R0.H = 0x4000; R0.L = 0x0001;
	R1.H = 0x0003; R1.L = 0x8001;
	R2 = R0 * R1;
	R3 = R0 * R1 (IS);
	R4 = R1 * R1 (FU);
	R5 = R0 * R1 (T);
	R6 = R0 * R1 (M);
	R7 = R0 * R1 (IU);
	R2 = R2 + R3;
	R2 = R2 + R4;
	R2 = R2 + R5;
	R2 = R2 + R6;
	R2 = R2 + R7;
	# saturation: -1.0 * -1.0 in fractional, and a large integer product
	R0.H = 0x8000; R0.L = 0;
	R3 = R0 * R0;
	R4.H = 0x7fff; R4.L = 0xffff;
	R5 = R4 * R4 (IS);
	R6 = 0;
	R6 = R6 * R4;				# V cleared again, VS stays
	# biased rounding: RND_MOD (ASTAT bit 8) set as a word, then a product exactly halfway
	R0 = ASTAT;
	BITSET (R0, 8);
	ASTAT = R0;
	R1.H = 0x0000; R1.L = 0x8000;
	R0.H = 0x0001; R0.L = 0x0000;
	R3 = R0 * R1;
	R4.H = 0x0003; R4.L = 0x0000;
	R5 = R4 * R1;
	R0 = ASTAT;
	BITCLR (R0, 8);
	ASTAT = R0;
	R6 = R4 * R1;
	# in bundles: the multiply reads R1 before the load rewrites it
	P2.H = 0x1180; P2.L = 0x0200;
	I0 = P2; L0 = 0;
	R7 = 7; [P2] = R7;
	R5 = R0 * R1 || R1 = [I0] || NOP;
	R2 = R1 * R4 || [I0++] = R2 || R3 = [I0];
	END
