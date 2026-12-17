# The page-flag map (docs/translator.md): a misaligned store and a misaligned load that
# straddle a 1 KiB page boundary inside the data region (memory, so not exceptions: Table 4-12
# limits 0x24 to I/O, docs/interpreter.md), repeated in a hardware loop. Both pages are in one
# RAM window, so after the first access through the helper the rest hit.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R0 = 0; R1 = 0; R2 = 0;
	P1.H = 0x1180; P1.L = 0x03ff;		# the last byte of a 1 KiB page
	P0 = 16;
	LSETUP (top, bot) LC0 = P0;
top:	R0 += 7;
	[P1] = R0;				# misaligned, straddles the page
	R1 = [P1];
bot:	R2 = R2 + R1;
	END
