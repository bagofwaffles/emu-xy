# irq_mmr.s with the IMASK store as the first access of a bundle whose second access, a load
# from data RAM, also goes through a helper (no RAM windows in the parity runs) and completes:
# the store's status (an exit after the instruction, IVG11 now pending) crosses the load's
# helper call in memory, so the interrupt is still taken right after the
# bundle. R1 counts the instructions main ran before it.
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
	RAISE 11;				# latched; IVG11 is masked
	R0.H = 0x0000; R0.L = 0x8800;
	P2.H = 0x1fc0; P2.L = 0x2104;		# IMASK
	I0.H = 0x1180; I0.L = 0x0400;		# data RAM
	MNOP || [P2] = R0 || R3 = [I0];		# IMASK |= IVG11 through the MMR, then the load
	R1 += 1;
	R1 += 1;
	R1 += 1;
	JUMP next;				# block boundary (the skipped NOP keeps it a real one)
	NOP;
next:
	R1 += 1;
	R1 += 1;
	END
isr:
	R2 = R1;				# how far main got before the interrupt
	R7 += 1;
	RTI;
