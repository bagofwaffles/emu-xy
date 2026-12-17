# CYCLES while SYSCFG.CCEN is set: reads inside a run see the instruction count advance (one
# cycle per instruction without a timing model).
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R0 = SYSCFG;
	BITSET (R0, 1);				# CCEN
	SYSCFG = R0;
	R1 = CYCLES;
	NOP;
	NOP;
	R2 = CYCLES;				# R2 - R1 = 3
	R3 = 0x100 (Z);
	CYCLES = R3;				# the guest may write it
	NOP;
	R4 = CYCLES;				# 0x102
	END
