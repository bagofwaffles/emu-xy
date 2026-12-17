# An interrupt unmasked by a store to the IMASK MMR (not STI): where it is taken depends on the
# adapter's interrupt check. IVG11 is latched (masked) first; IMASK is then written through the
# MMR; R1 counts straight-line instructions until the first block boundary (the JUMP), then more.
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
	[P0 + 0x104] = R0;			# IMASK |= IVG11 through the MMR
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
