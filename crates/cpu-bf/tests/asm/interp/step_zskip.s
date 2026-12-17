# For the step-controller test of the zero-trip skip (`tests/interp_step.rs`): an LSETUPZ with
# a count of 0 and an LSETUPLEZ with a negative count, each skipped; the test raises IVG14 while
# the core is stopped at the second loop's bottom (in IVG15), and the skip survives the
# interrupt.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R0 = 0; R5 = 0; R7 = 0;
	P0.H = 0x1fc0; P0.L = 0x2000;		# EVT base
	P1.H = isr14; P1.L = isr14;
	[P0 + 56] = P1;				# EVT14
	P1.H = main; P1.L = main;
	[P0 + 60] = P1;				# EVT15
	R1 = 0xc000 (Z);
	STI R1;
	RAISE 15;
	P1.H = never; P1.L = never;
	RETI = P1;
	RTI;					# leave the reset event: IVG15 runs main
never:
	END
main:
	[--SP] = RETI;				# nesting on: clears IPEND[4] (PRM p. 4-36)
	P1 = 0;
	P2 = -3;
z:
	LSETUPZ 0, 1, zbot			# LC0 = 0: skipped
	R5 += 1;				# never executed
zbot:
	R0 += 1;				# never executed
zafter:
	R5 += 2;
lez:
	LSETUPLEZ 1, 2, lbot			# LC1 = -3: skipped
lbot:
	R0 += 2;				# never executed, also not after the interrupt
lafter:
	R5 += 4;
	END
isr14:
	R7 += 1;
	RTI;
