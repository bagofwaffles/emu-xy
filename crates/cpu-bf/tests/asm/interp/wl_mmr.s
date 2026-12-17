# A loop polling an MMR until its bit 8 is set. With a register whose read is stable the
# trips are skippable and the bus replays the skipped reads; with one whose read has an effect
# (the test bus's counting register) none is.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	P1.H = 0x2000; P1.L = 0x0100;
	R1 = 0x100 (Z);
wait:
	R0 = [P1];
	R0 = R0 & R1;
	CC = R0 == 0;
	R0 = 0;
	IF CC JUMP wait;
	R6 = [P1];
	END
