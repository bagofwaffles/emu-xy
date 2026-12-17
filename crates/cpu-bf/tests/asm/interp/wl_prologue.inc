# The wait-loop tests' set-up (`tests/wait_loops.rs`): IVG11 at `isr`, the main code at
# IVG15 (`main`) with IVG11 and IVG15 unmasked and nesting enabled; P2 points at the flag the
# loops poll (L1 data, cleared), P3 at a second word.
	R4 = 0; R7 = 0;
	P2.H = 0x1180; P2.L = 0x0000;
	P3.H = 0x1180; P3.L = 0x0010;
	R0 = 0;
	[P2] = R0;
	[P3] = R0;
	P0.H = 0x1fc0; P0.L = 0x2000;
	P1.H = main; P1.L = main;
	[P0 + 60] = P1;				# EVT15
	P1.H = isr; P1.L = isr;
	[P0 + 44] = P1;				# EVT11
	R0 = 0x8800 (Z);
	STI R0;
	RAISE 15;
	P1.H = spin; P1.L = spin;
	RETI = P1;
	RTI;
spin:	JUMP spin;
