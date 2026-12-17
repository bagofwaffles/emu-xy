# Helper calls inside a chain of blocks: blocks A, B and C chain by static jumps; B
# accesses RAM (through the helper on the first access, then the map), C makes MMR accesses
# (the bus sees the progress), a slow-path CYCLES read and a CALL, none of them at a block's
# head. Translated code carries the budget and CCEN in registers through the chain and stores
# them to the context only for such calls: each must see what the interpreter has at that
# instruction (progress, CYCLES, the soft budget's decision to continue after an MMR access).
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R0 = SYSCFG;
	BITSET (R0, 1);				# CCEN
	SYSCFG = R0;
	P0.H = 0x2004; P0.L = 0x3000;		# a system MMR: the bus's, not the core's
	P1.H = 0x1180; P1.L = 0x0100;		# data RAM
	R0 = 0;
	R1 = 12;
	R2 = 1;
	[P1] = R0;
top:
	R0 = R0 + R2;				# block A
	JUMP blk_b;
blk_b:
	R3 = [P1];				# block B
	R3 += 1;
	[P1] = R3;
	JUMP blk_c;
blk_c:
	R4 = R0;				# block C
	R5 = [P0 + 4];
	R6 = CYCLES;
	[P0 + 8] = R6;
	CALL sub;
	CC = R0 < R1;
	IF CC JUMP top;
	R7 = [P0 + 12];
	END
sub:
	R5 = CYCLES;
	[P1 + 4] = R5;
	[P0 + 16] = R5;
	RTS;
