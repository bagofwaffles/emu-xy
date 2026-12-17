# A wait loop polling a byte of RAM: nothing stored, no MMR access, so each trip leaves the
# core as it found it and is skippable. The test raises IVG11 between two runs; the handler
# stores the flag and the loop leaves.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	.include "wl_prologue.inc"
main:
	[--SP] = RETI;
	R5 = 0;
wait:
	R0 = B[P2] (Z);
	R5 = R0;
patch_at:
	NOP;					# a test replaces it with patch_src's R4 += 1
	CC = R0 == 0;
	IF CC JUMP wait;
	R1 = R5;
	END
patch_src:
	R4 += 1;
isr:
	R7 = 0x2a;
	B[P2] = R7;
	R4 += 1;
	RTI;
