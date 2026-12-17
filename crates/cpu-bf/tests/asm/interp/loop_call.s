# A CALL at the loop bottom: the PRM (CALL) has RETS take the loop top while the loop continues.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R0 = 0; R1 = 0;
	P0 = 3;
	LSETUP (top, bot) LC0 = P0;
top:	R0 += 1;
bot:	CALL sub;			# R0 = 3, R1 = 3
	R2 = 1;
	END
sub:	R1 += 1;
	RTS;
