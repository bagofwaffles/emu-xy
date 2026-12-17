# Loop bounds written only by register moves (never an LSETUP): the context never marks the
# bottom, so only a run-time LB check loops. R0 = R1 = 4.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R0 = 0; R1 = 0;
	R2 = 4;
	LC0 = R2;
	R2.H = top; R2.L = top;
	LT0 = R2;
	R2.H = bot; R2.L = bot;
	LB0 = R2;
	JUMP top;
	NOP;
top:	R0 += 1;
bot:	R1 += 1;
	END
