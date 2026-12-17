# Operations the translator compiles natively, on both tiers with the func_entry hook
# installed: the 32-bit MNOP alone, push and pop multiple of D only, P only and both (PRM
# pp. 8-146 to 8-151), CLI/STI (p. 8-142), CALL with the hook (direct, indirect, PC-relative).
	.include "bfplus.inc"
	.text
	.align 2
_start:
	MNOP;
	R0 = 0x10; R1 = 0x11; R2 = 0x12; R3 = 0x13; R4 = 0x14; R5 = 0x15; R6 = 0x16; R7 = 0x17;
	P0 = 0x20; P1 = 0x21; P2 = 0x22; P3 = 0x23; P4 = 0x24; P5 = 0x25;
	MNOP;
	[--SP] = (R7:0);
	[--SP] = (P5:0);
	[--SP] = (R7:3, P5:1);
	R0 = 0; R1 = 0; R2 = 0; R3 = 0; R4 = 0; R5 = 0; R6 = 0; R7 = 0;
	P0 = 0; P1 = 0; P2 = 0; P3 = 0; P4 = 0; P5 = 0;
	(R7:3, P5:1) = [SP++];
	R0 = R3 + R7;
	(P5:0) = [SP++];
	(R7:0) = [SP++];
	R6 = 0x881f (Z);
	STI R6;
	CLI R5;
	STI R5;
	R4 = 3;
	P4.L = fn_a; P4.H = fn_a;
lp:	CALL fn_a;
	CALL (P4);
	P5 = 2;					# the next instruction
	CALL (PC + P5);
	R4 += -1;
	CC = R4 == 0;
	IF !CC JUMP lp;
	END
fn_b:	RTS;
	.align 2
fn_a:	R7 += 1;
	MNOP;
	RTS;
