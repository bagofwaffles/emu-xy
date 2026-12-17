# TESTSET (PRM p. 8-162) and the Blackfin+ exclusive load and store (pp. 8-181, 8-199,
# Rev 2.2, hand-encoded from Figure 8-100): the monitor arms on the load and the first
# exclusive store succeeds.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	P0.H = 0x1180; P0.L = 0x0600;
	R0 = 0; [P0] = R0;
	TESTSET (P0);
	R1 = CC;				# 1: the byte was zero
	TESTSET (P0);
	R2 = CC;				# 0
	R3 = B[P0] (Z);				# 0x80
	.short 0xec04, 0x0000			# r4 = [p0] (excl)
	R5 = 0x55;
	.short 0xee05, 0x0000			# cc = ([p0] = r5) (excl): 1
	R6 = CC;
	.short 0xee05, 0x0000			# cc = ([p0] = r5) (excl): 0, monitor cleared
	R7 = CC;
	END
