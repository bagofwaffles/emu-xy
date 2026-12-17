# Benchmark: a tight zero-overhead loop, 10,000,000 iterations of four ALU instructions.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R0 = 0; R1 = 1; R2 = 2;
	P0.H = 0x0098; P0.L = 0x9680;		# 10,000,000
	LSETUP (top, bot) LC0 = P0;
top:	R0 = R0 + R1;
	R2 = R2 ^ R0;
	R1 += 1;
bot:	R3 = R2 >> 1;
	END
