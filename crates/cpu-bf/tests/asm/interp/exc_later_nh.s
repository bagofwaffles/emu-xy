# exc_later.s's first case with EVT3 never programmed: the refused second load of a block is
# registered, not delivered (Exit::Fault), and the PC stays at the excepting instruction, which
# a compiled block's shared exception exit stores.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	P0.H = 0x1fc0; P0.L = 0x2000;		# EVT base
	P1.H = main; P1.L = main;
	[P0 + 60] = P1;				# EVT15: leave the reset event into IVG15 as firmware does
	R0 = 0x8000 (Z);
	STI R0;
	RAISE 15;
	P1.H = spin; P1.L = spin;
	RETI = P1;
	RTI;
spin:	JUMP spin;				# user level until IVG15 is taken
main:
	[--SP] = RETI;				# enable nesting
	R0 = 5;
	P2.H = 0x2ffe; P2.L = 0x0000;		# a logged MMR read
	P3.H = 0x2fff; P3.L = 0x0000;		# the bus refuses this address
	R1 = [P2];
f_load:	R5 = [P3];				# refused, not delivered
	R0 = 6;					# never
	END
