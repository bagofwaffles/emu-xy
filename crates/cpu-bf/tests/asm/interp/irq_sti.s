# An interrupt unmasked by STI is taken before the next instruction (HRM "Servicing Interrupts":
# ILAT AND IMASK above the current level; PRM p. 8-142 STI). The loop passes STI twice, so
# translated code's second pass enters the block after STI through a linked chain cell rather
# than the dispatcher (the inline pending test; EMU_XY_EV_NEG skips it and fails here).
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R1 = 0; R2 = 0; R7 = 0;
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
	[--SP] = RETI;
	R0 = 0x8800 (Z);			# IVG15 and IVG11
	R5 = 2;
again:
	CLI R3;
	RAISE 11;				# latched; every interrupt is masked
	STI R0;					# unmasks IVG11: taken here
	R1 += 1;
	R1 += 1;
	R5 += -1;
	CC = R5 == 0;
	IF !CC JUMP again;
	END
isr:
	R2 <<= 4;
	R2 = R2 + R1;				# R1 at each entry: 0, then 2
	R7 += 1;
	RTI;
