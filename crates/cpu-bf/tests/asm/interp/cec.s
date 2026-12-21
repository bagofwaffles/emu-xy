# Interrupt and exception handling through the CEC: the reset-level handoff (EVT15, STI, RAISE
# 15, RTI), a nested higher-priority interrupt raised from the handler, an exception (EXCPT, RETX,
# RTX), and IDLE woken by a line the board raises.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R0 = 0; R1 = 0; R2 = 0; R3 = 0; R4 = 0; R5 = 0; R6 = 0; R7 = 0;
	P0.H = 0x1fc0; P0.L = 0x2000;		# EVT base
	P1.H = isr15; P1.L = isr15;
	[P0 + 60] = P1;				# EVT15
	P1.H = isr9; P1.L = isr9;
	[P0 + 36] = P1;				# EVT9
	P1.H = isr3; P1.L = isr3;
	[P0 + 12] = P1;				# EVT3 (exception)
	P1.H = isr11; P1.L = isr11;
	[P0 + 44] = P1;				# EVT11
	R0 = 0x8a00 (Z);			# IMASK: IVG9, IVG11, IVG15
	STI R0;
	R1 = [P0 + 0x104];			# IMASK read back through the MMR: 0x8a1f (4:0 read set)
	R2 = [P0 + 0x108];			# IPEND while in the reset event: 0x0002
	RAISE 15;
	R3 = [P0 + 0x10c];			# ILAT: 0x8000 (not taken below the reset level)
	P1.H = main; P1.L = main;
	RETI = P1;
	RTI;					# leaves the reset event; IVG15 is taken before main runs
main:
	R7 = 0x77;				# never reached before the test ends below
	END
isr15:
	[--SP] = RETI;				# enable nesting
	R4 = [P0 + 0x108];			# IPEND: 0x8000
	RAISE 9;				# nested, taken right away
	R5 += 0x10;				# runs after isr9: R5 = 0x11
	EXCPT 5;				# exception: taken before the next instruction
	R5 += 0x20;				# R5 = 0x31
	P2 = 0x200 (Z);				# a non-nested interrupt arrives from the board while idle
	IDLE;
after_idle:
	R5 += 0x30;				# R5 = 0x61 once isr11 ran
	R6 = [P0 + 0x108];			# IPEND back to 0x8000
	END
isr9:
	R5 += 1;
	R4 = R4 | R2;				# scratch
	R2 = [P0 + 0x108];			# IPEND: 0x8210 (IVG9, IPEND[4], IVG15)
	RTI;
isr3:
	R3 = SEQSTAT;				# EXCAUSE = 5
	R3 = R3 | R1;				# scratch
	R1 = [P0 + 0x108];			# 0x8008
	RTX;
isr11:
	[--SP] = RETI;
	R7 += 1;
	RETI = [SP++];
	RTI;
