# A wait loop of two blocks: the first reads a word of cacheable L2 memory (the timed
# translator's estimate, a fraction of a cycle a hit); the second reads it again through a
# pointer it has just set, which the witness under timing cannot place before the block runs, so
# it leaves the block to the pinned tier and gives the witness up. The first block's
# fractional cost then ends one dispatch and the second starts another, where the pinned tier
# alone would have run both in one: the run must end at the same place either way. Ended as
# `wl_ram_poll.s` is, by the handler's store.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	.include "wl_prologue.inc"
main:
	[--SP] = RETI;
	.include "wl_cacheable.inc"
	P4.H = 0x0800; P4.L = 0x0040;		# L2, cacheable
	R5 = 0;
wait:
	R6 = [P4];
	JUMP next;
next:
	P3 = P4;
	R7 = [P3];
	R0 = B[P2] (Z);
	R5 = R0;
	CC = R0 == 0;
	IF CC JUMP wait;
	R1 = R5;
	END
isr:
	[--SP] = R7;
	R7 = 0x2a;
	B[P2] = R7;
	R7 = [SP++];
	R4 += 1;
	RTI;
