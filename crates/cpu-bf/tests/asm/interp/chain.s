# Block chains: a hardware loop whose body is several blocks (a branch inside the loop,
# a static CALL to a routine that returns with RTS, slow-path instructions in later blocks),
# The blocks chain with the budget, CYCLES, CCEN, ASTAT and the
# turn-end bound as arguments. The slots s0..s7 are NOPs spread over every block of the loop
# body and the routine; `chain_exits.rs` patches one of them with an exit (the instructions at
# px_*: a service exception, a core MMR read, a store into translated code) to make a chain
# leave at every position.
# Runs in IVG15 after the reset-level handoff (an exception at the reset level is a double fault).
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R0 = 0; R1 = 0; R2 = 0; R3 = 0; R4 = 0; R5 = 0; R6 = 0; R7 = 0;
	P0.H = 0x1fc0; P0.L = 0x2000;		# EVT base
	P1.H = main; P1.L = main;
	[P0 + 60] = P1;				# EVT15
	R0 = 0x8000 (Z);
	STI R0;
	RAISE 15;
	P1.H = spin; P1.L = spin;
	RETI = P1;
	RTI;
spin:	JUMP spin;
main:
	[--SP] = RETI;				# enable nesting
	P1.H = isr3; P1.L = isr3;
	[P0 + 12] = P1;				# EVT3
	P5.H = 0x1fc0; P5.L = 0x2104;		# IMASK: a core MMR the patched read loads
	P1.H = s7; P1.L = s7;			# the NOP the patched store rewrites (with a NOP)
	R0 = 0; R1 = 5; R3 = 0;
	P2.H = 0; P2.L = 100;			# outer iterations
	P4 = 6;					# inner trip count
outer:
	LSETUP (top, bot) LC0 = P4;
top:	R0 = R0 + R1;
s0:	NOP;
	CC = BITTST (R0, 0);
s1:	NOP;
	IF CC JUMP odd;
s2:	NOP;
	R4.L = SIGNBITS R0;			# slow path
s3:	NOP;
	R7 = R7 + R4;
	JUMP join;
odd:
s4:	NOP;
	CALL leaf;
s5:	NOP;
join:	R2 = ASHIFT R0 BY R1.L;			# slow path
s6:	NOP;
bot:	R7 = R7 + R2;
	R1 += 1;
	P2 += -1;
	CC = P2 == 0;
	IF !CC JUMP outer;
	END
leaf:
s7:	NOP;
	R6 += 1;
	RTS;
isr3:
	R5 += 1;				# exceptions taken
	RTX;
	.align 2
px_exc:	EXCPT 1;
px_mmr:	P3 = [P5];
px_smc:	W[P1] = R3;
