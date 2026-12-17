# Benchmark: a 16-tap FIR with accumulator-only MACs (P clear) bundled with two loads, over two
# circular 64-byte buffers. 100,000 frames, each: clear the accumulators, 16 taps on both units
# in a hardware loop, move the sums out. About 2 M instructions.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	P0.H = 0x1180; P0.L = 0x0000;		# samples, 16 words
	P1.H = 0x1180; P1.L = 0x0040;		# coefficients, 16 words
	R2.H = 0x7fff; R2.L = 0x8001;
	R3.H = 0x8000; R3.L = 0x4000;
	P2 = 16;
	LSETUP (fill, fill) LC0 = P2;
fill:	[P0++] = R2;
	LSETUP (fill2, fill2) LC0 = P2;
fill2:	[P1++] = R3;
	P0.L = 0x0000; P1.L = 0x0040;
	I0 = P0; B0 = P0; L0 = 64;
	I1 = P1; B1 = P1; L1 = 64;
	R0 = [I0++]; R1 = [I1++];
	P2.H = 1; P2.L = 0x86a0;		# 100,000 frames
	P3 = 16;
	R7 = 0;
outer:
	A1 = A0 = 0;
	LSETUP (tap, tap) LC0 = P3;
tap:	A1 += R0.H * R1.H, A0 += R0.L * R1.L || R0 = [I0++] || R1 = [I1++];
	R4 = A0.W;
	R5 = A1.W;
	R7 = R7 + R4;
	P2 += -1;
	CC = P2 == 0;
	IF !CC JUMP outer;
	END
