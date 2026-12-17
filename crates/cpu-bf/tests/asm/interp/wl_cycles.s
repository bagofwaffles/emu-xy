# A delay loop on the cycle counter: the trip leaves every other register as it found it,
# but when it ends depends on CYCLES, which the state key leaves out, so it may not be skipped.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R0 = SYSCFG;
	BITSET (R0, 1);				# CCEN
	SYSCFG = R0;
	R1.H = 0; R1.L = 0x4000;
wait:
	R0 = CYCLES;
	R0 = R0 & R1;
	CC = R0 == 0;
	R0 = 0;
	IF CC JUMP wait;
	R6 = CYCLES;
	END
