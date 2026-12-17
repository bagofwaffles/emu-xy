# Self-modifying code through the 1 KiB page before a code page (docs/translator.md): a
# loop stores into the page before `target` while `target` is not yet translated (the page-flag
# map may let those stores hit), `target` is called (translated), then a 4-byte store at the
# last two bytes of that page writes its upper half over `target`'s first instruction. Block
# registration must have taken the page's store bit back, so the store meets the barrier and the
# second call runs the new instruction: R3 = 1 + 2.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R0 = 0; R3 = 0;
	P1.H = src; P1.L = src;
	R5 = W[P1] (Z);				# the bytes of `R1 = 2;`
	R5 <<= 16;
	P0.H = target - 8; P0.L = target - 8;	# in the page before `target`
	P1.H = target - 2; P1.L = target - 2;	# its last two bytes
	P2 = 8;
	LSETUP (top, bot) LC0 = P2;
top:	R0 += 1;
bot:	[P0] = R0;
	CALL target;
	R3 = R3 + R1;				# 1
	[P1] = R5;				# misaligned: the upper half patches `target`
	CALL target;
	R3 = R3 + R1;				# 1 + 2
	R4 = 0x55;
	END
src:	R1 = 2;
	.balign 8192				# `target` starts a 4 KiB code page; the page before it holds no code
target:
	R1 = 1;
	RTS;
