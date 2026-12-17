# Self-nesting (PRM p. 4-43): SYSCFG.SNEN set, IVG14's handler saves RETI and raises IVG14
# again. With self-nesting modelled the second entry is taken inside the first, with bit 0 of
# its RETI set, and its RTI returns to the first with IPEND[14] still set; without it the raise
# waits for the first handler's RTI. R5 logs the order: 1 the first handler went on, 2 the
# second ran.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R1 = 0; R2 = 0; R3 = 0; R4 = 0; R5 = 0; R6 = 0; R7 = 0;
	P0.H = 0x1fc0; P0.L = 0x2000;		# EVT base
	P1.H = isr14; P1.L = isr14;
	[P0 + 56] = P1;				# EVT14
	R0 = SYSCFG;
	BITSET (R0, 2);				# SNEN
	BITSET (R0, 6);				# SACC: supervisor access at task level
	SYSCFG = R0;
	R0 = 0x4000 (Z);			# IMASK: IVG14
	STI R0;
	P1.H = main; P1.L = main;
	RETI = P1;
	RTI;					# leave the reset event
main:
	RAISE 14;
after_raise:
	R6 = [P0 + 0x108];			# IPEND back at task level: 0
	END
isr14:
	[--SP] = RETI;				# enable nesting
	R7 += 1;
	R0 = [SP];				# the saved RETI
	CC = R7 == 1;
	IF !CC JUMP second;
	R2 = R0;
	RAISE 14;
first_on:
	R5 <<= 4;
	R5 += 1;
	R4 = [P0 + 0x108];			# IPEND after the raise (and the second handler, if nested)
	JUMP out;
second:
	R3 = R0;
	R5 <<= 4;
	R5 += 2;
	R1 = [P0 + 0x108];			# IPEND in the second handler
out:
	RETI = [SP++];
	RTI;
