# For the machine test: a core that programs EVT11 and IMASK through the MMRs, leaves the reset
# event, and idles; a device's interrupt wakes it, the handler acknowledges the device through an
# MMR write, reads a status register, calls a helper and returns.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R6 = 0; R7 = 0;
	P0.H = 0x1fc0; P0.L = 0x2000;		# EVT base
	P1.H = isr; P1.L = isr;
	[P0 + 44] = P1;				# EVT11
	R0 = 0x800 (Z);
	[P0 + 0x104] = R0;			# IMASK = IVG11, through the MMR
	P1.H = main; P1.L = main;
	RETI = P1;
	RTI;
main:
	IDLE;
	JUMP main;
isr:
	[--SP] = RETI;
	P2.H = 0x2004; P2.L = 0x3000;		# the ticker device
	R1 = 1;
	[P2] = R1;				# acknowledge
	R2 = [P2 + 4];				# status
	CALL helper;
	R7 += 1;
	RETI = [SP++];
	RTI;
helper:
	R6 += 1;
	RTS;
