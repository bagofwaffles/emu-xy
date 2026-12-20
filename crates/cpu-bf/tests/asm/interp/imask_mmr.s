# IMASK through its MMR against the register: the board's [strict] imask_hardware makes the MMR
# read bits 4:0 set (PRM Table 4-30, p. 4-77), and leaves CLI, STI and the register alone
# (tests/strict.rs).
	.include "bfplus.inc"
	.text
	.align 2
_start:
	P0.H = 0x1fc0; P0.L = 0x2104;		# IMASK's MMR
	R0 = 0x8800 (Z);
	STI R0;
	R0 = [P0];				# 0x8800, or 0x881f
	CLI R1;					# 0x8800: the register
	R2 = [P0];				# 0, or 0x1f
	CLI R4;					# 0
	STI R1;
	R3 = [P0];				# 0x8800, or 0x881f
	R5 = 0x8800 (Z);
	[P0] = R5;
	R5 = [P0];				# 0x8800, or 0x881f
	END
