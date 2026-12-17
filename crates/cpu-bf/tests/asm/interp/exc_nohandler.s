# An exception with EVT3 never programmed: registered, not delivered (Exit::Fault).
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
	EXCPT 3;
after:
	R0 = 6;					# never
	END
