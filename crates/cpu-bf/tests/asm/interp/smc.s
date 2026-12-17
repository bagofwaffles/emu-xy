# Self-modifying code: a called routine is patched between its two executions (the second
# instruction of `target` is overwritten with the bytes of `src`), so a translator must drop the
# translation it made of `target` on the first call. R3 accumulates 1 then 2.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R1 = 0; R3 = 0;
	P0.H = patch; P0.L = patch;
	P1.H = src; P1.L = src;
	R0 = W[P1] (Z);				# the bytes of `R1 = 2;`
	P2 = 2;
	LSETUP (top, bot) LC0 = P2;
top:	CALL target;
	R3 = R3 + R1;				# 1, then 2
bot:	W[P0] = R0;				# patch `target`'s second instruction
	R4 = 0x55;
	END
	.align 2
target:
	NOP;
patch:	R1 = 1;
	RTS;
src:	R1 = 2;
	NOP;
