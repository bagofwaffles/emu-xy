# The page-flag map (docs/translator.md): a loop sums a word of the data region; the test
# rewrites the word through the bus between runs, as DMA would, with no call into the core.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R1 = 0; R2 = 0;
	P1.H = 0x1180; P1.L = 0x0100;
	R0 = 1;
	[P1] = R0;
	P0 = 200;
	LSETUP (top, bot) LC0 = P0;
top:	R1 = [P1];
bot:	R2 = R2 + R1;
	END
