# CLI clears IMASK to all zeros and saves the old value; STI restores it (PRM p. 8-142). Found
# by the oracle corpus (res/critical_enter: IMASK 0 after CLI, not the low bits kept).
	.include "bfplus.inc"
	.text
	.align 2
_start:
	P0.H = 0x1fc0; P0.L = 0x2104;		# IMASK's MMR
	R0 = 0x881f (Z);
	STI R0;
	CLI R1;					# R1 = 0x881f
	R2 = [P0];				# 0
	STI R1;
	R3 = [P0];				# 0x881f
	R4.H = 0x5b26; R4.L = 0xfa27;
	STI R4;					# the whole register is stored
	R4 = [P0];				# 0x5b26fa27
	CLI R5;					# and saved whole: 0x5b26fa27
	END
