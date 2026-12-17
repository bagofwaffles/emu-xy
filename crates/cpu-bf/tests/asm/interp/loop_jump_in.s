# The bottom is reached first by a jump that skipped the LSETUP (the body runs once, plain), then
# the LSETUP runs and the same bottom must loop; then the body is entered again by a jump with the
# count reloaded by a register move. Only an engine that re-decodes the bottom with the loop mark
# (or checks LB at run time) gets R0 = R1 = 6.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R0 = 0; R1 = 0; R3 = 0;
	JUMP top;
again:
	P0 = 3;
	LSETUP (top, bot) LC0 = P0;
top:	R0 += 1;
bot:	R1 += 1;
	R3 += 1;
	CC = R3 == 1;
	IF CC JUMP again;		# pass 2: the loop proper (R0 = R1 = 4)
	CC = R3 == 2;
	IF CC JUMP reenter;		# pass 3: two more iterations (R0 = R1 = 6)
	END
reenter:
	R2 = 2;
	LC0 = R2;
	JUMP top;
