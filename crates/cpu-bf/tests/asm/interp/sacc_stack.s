# The stack pointer at task level with SYSCFG.SACC set (PRM p. 3-5): SP is the supervisor stack
# pointer while an event is serviced (IPEND non-zero) and the user stack pointer at task level,
# "irrespective of whether the processor is running in Supervisor or User mode". Leaving IVG15
# with SACC set enters task level in supervisor mode (a FreeRTOS port starts its first task so);
# the task's pushes land on USP, RAISE 14 is allowed, and the IVG14 handler sees the task's SP
# through the USP alias and its own SP is the supervisor stack again.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	P0.H = 0x1fc0; P0.L = 0x2000;
	P1.H = isr14; P1.L = isr14;
	[P0 + 56] = P1;
	P1.H = main; P1.L = main;
	[P0 + 60] = P1;
	R1 = 0xc000 (Z);
	STI R1;
	RAISE 15;
	P1.H = spin; P1.L = spin;
	RETI = P1;
	RTI;
spin:	JUMP spin;
main:
	R0 = SYSCFG;
	BITSET (R0, 6);				# SACC
	SYSCFG = R0;
	P1.H = 0x1180; P1.L = 0x0800;
	USP = P1;				# the task's stack
	R2 = SP;				# the supervisor stack pointer
	P1.H = task; P1.L = task;
	RETI = P1;
	RTI;					# IPEND becomes 0, SACC: task level, supervisor
task:
	R3 = SP;				# the task's SP: 0x11800800
	R4 = 0x55;
	[--SP] = R4;				# lands at 0x118007fc
	RAISE 14;				# allowed: supervisor access
	R6 = SP;				# 0x118007fc again
	END
isr14:
	R5 = USP;				# the task's SP: 0x118007fc
	R7 = SP;				# the supervisor stack pointer
	RTI;
