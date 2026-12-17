# For the step-controller test (`tests/interp_step.rs`): CYCLES read and written in the reset
# event, IVG15 raised and taken after the RTI that leaves it, IDLE in the handler, an exception
# taken from the handler and returned from.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R0 = 0; R1 = 0; R2 = 0; R3 = 0; R6 = 0; R7 = 0;
read:
	R1 = CYCLES;				# the controller's value
	R2 = 0x40 (Z);
set:
	CYCLES = R2;				# reported as wrote_cycles before the next instruction
after_set:
	NOP;
	P0.H = 0x1fc0; P0.L = 0x2000;		# EVT base
	P1.H = isr15; P1.L = isr15;
	[P0 + 60] = P1;				# EVT15
	P1.H = exc; P1.L = exc;
	[P0 + 12] = P1;				# EVT3
	R0 = 0x8000 (Z);
	STI R0;
	RAISE 15;
	P1.H = main; P1.L = main;
	RETI = P1;
leave:
	RTI;					# IVG15 is taken before main runs
main:
	R6 = 0x66;				# never reached
	END
isr15:
	R7 += 1;
idle:
	IDLE;
after_idle:
	EXCPT 1;
after_excpt:
	R3 = 0x33;
	END
exc:
	R7 += 0x10;
	RTX;
