# A wait loop that reads two words of cacheable L2 memory whose lines share a slot of the
# timed translator's table of recent lines (32 KiB apart): each read takes the slot from the
# other, so every trip misses twice, and leaves the slot holding the second line, as it found
# it: every trip costs the same, and under timing it is skipped.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	.include "wl_prologue.inc"
main:
	[--SP] = RETI;
	.include "wl_cacheable.inc"
	P4.H = 0x0800; P4.L = 0x0040;		# L2, cacheable
	P5.H = 0x0800; P5.L = 0x8040;		# the same slot of the table
wait:
	R6 = [P4];
	R6 = [P5];
	R0 = B[P2] (Z);
	CC = R0 == 0;
	IF CC JUMP wait;
	R1 = R0;
	END
isr:
	[--SP] = R7;
	R7 = 0x2a;
	B[P2] = R7;
	R7 = [SP++];
	R4 += 1;
	RTI;
