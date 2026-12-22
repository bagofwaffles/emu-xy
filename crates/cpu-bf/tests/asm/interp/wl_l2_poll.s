# A wait loop that reads a word of cacheable L2 memory (the timed translator's estimate prices
# it through its table of recent lines) and polls the flag in L1. The first trip finds the
# line not held (a miss takes the table's slot); every later trip hits and costs the same, so
# under timing it is skippable. SYSCFG.CCEN is on, so CYCLES counts the cycles. Ended as
# `wl_ram_poll.s` is, by the handler's store. IVG12's handler (raised by a test between turns)
# reads a line that takes the polled line's slot in the table, so the next trip misses again
# (and with a short turn and a long overrun the turn ends at its RTI: the next turn's witness
# starts at the loop with the slot taken).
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
	P0.H = 0x1fc0; P0.L = 0x2000;
	P1.H = evict; P1.L = evict;
	[P0 + 48] = P1;				# EVT12
	CLI R0;
	BITSET(R0, 12);
	STI R0;
	R5 = 0;
wait:
	R6 = [P4];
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
evict:
	[--SP] = R7;
	R7 = [P5];
	R7 = [SP++];
	.rept 150				# long enough that a short turn ends at its RTI
	NOP;
	.endr
	RTI;
