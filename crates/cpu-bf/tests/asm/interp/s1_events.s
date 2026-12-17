# The event-sensitive instructions translated code chains past
# (docs/translator.md, "Fewer event exits"), each with an interrupt held or latched around it:
# `[--SP] = RETI` clears IPEND[4], so a held IVG11 is taken right after it; `RETI = [SP++]` sets
# it again (nothing can become pending); `RAISE 11` with nesting on is taken right after it and
# with nesting off is held; SSYNC and LSETUP need no visit at all. The loop runs three times, so
# the later passes enter each block through a linked chain cell rather than the dispatcher.
# With EMU_XY_EV_NEG (no inline pending test) the push's and the raise's interrupts are taken
# late and the trace differs.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R1 = 0; R2 = 0; R4 = 0; R7 = 0;
	P0.H = 0x1fc0; P0.L = 0x2000;
	P1.H = main; P1.L = main;
	[P0 + 60] = P1;				# EVT15
	P1.H = isr; P1.L = isr;
	[P0 + 44] = P1;				# EVT11
	R0 = 0x8000 (Z);
	STI R0;
	RAISE 15;
	P1.H = spin; P1.L = spin;
	RETI = P1;
	RTI;
spin:	JUMP spin;
main:
	R0 = 0x8800 (Z);			# IVG15 and IVG11
	STI R0;					# IPEND[4] is set: IVG11 would be held
	R5 = 3;
	P2 = 3;
again:
	RAISE 11;				# held: nesting is off
	R1 += 1;
	[--SP] = RETI;				# nesting on: IVG11 taken here
	R1 += 1;
	RAISE 11;				# nesting on: taken here
	R1 += 1;
	RETI = [SP++];				# nesting off again
	R1 += 1;
	SSYNC;
	R1 += 1;
	LSETUP (ltop, lbot) LC0 = P2;
ltop:	R1 += 1;
lbot:	R4 += 1;
	CSYNC;
	R5 += -1;
	CC = R5 == 0;
	IF !CC JUMP again;
	END
isr:
	R2 <<= 4;
	R2 = R2 + R1;				# R1 at each entry
	R7 += 1;
	RTI;
