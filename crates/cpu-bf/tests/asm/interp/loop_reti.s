# A hardware loop whose bottom is `RETI = [SP++]` (event-sensitive: a write of RETI ends its
# block, and its taken loop-back is a stop point of the turn-end rule; the Cranelift tier
# once ended a run one instruction early there).
# The body pops LC0 (as an interrupt epilogue does) and pushes RETI back, so the stack stays
# where it was and the loop runs on.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R0 = 0;
again:
	P0 = 7;
	LSETUP (top, bot) LC0 = P0;
top:	R0 += 1;
	R4 = 3;
	[--SP] = R4;
	LC0 = [SP++];			# as an epilogue pops the loop registers
	[--SP] = RETI;
	R1 = R0;
	R2 = R1 + R0;
bot:	RETI = [SP++];
	R3 = R0;
	JUMP again;
