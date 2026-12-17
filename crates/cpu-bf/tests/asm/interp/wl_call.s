# A wait loop through called functions: the first call's frame (LINK, a pushed register
# pair, a local) and a status word are stored with the values they already hold from the trip
# before; the second call stores another value into the first one's local slot, so that slot
# changes twice in every trip and is back where it was at the trip's end. Every trip but the
# first leaves memory as it found it and is skippable. Ended as `wl_ram_poll.s` is, by the
# handler's store.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	.include "wl_prologue.inc"
main:
	[--SP] = RETI;
	R6 = 0x1234 (Z);
	R5 = 0;
wait:
	CALL poll;
	CALL other;
	R5 += 0;
	CC = R0 == 0;
	IF CC JUMP wait;
	R1 = R0;
	END
poll:
	LINK 8;
	[--SP] = (R7:6);
	R6 = 3;
	[P3] = R6;				# the same status every trip
	[FP + -4] = R6;				# a local
	R0 = B[P2] (Z);
	(R7:6) = [SP++];
	UNLINK;
	RTS;
other:
	LINK 8;
	R7 = 5;
	[FP + -4] = R7;				# poll's local slot, another value: no store of
	UNLINK;					# the trip finds its value, yet the trip leaves
	RTS;					# memory as it found it
isr:
	[--SP] = R7;
	R7 = 0x2a;
	B[P2] = R7;
	R7 = [SP++];
	R4 += 1;
	RTI;
