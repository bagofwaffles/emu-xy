# Multi-issue bundles the translator compiles natively (PRM "Issuing Parallel
# Instructions", p. 8-351): every slot reads the registers as they were before the bundle, the
# slots run in order (slot 1's store is seen by slot 2's load), and an exception in slot 1 or 2
# leaves the earlier slots' writes in place, as the interpreter does. Runs in IVG15 after the
# reset-level handoff (as exc.s); the handler records EXCAUSE and RETX and steps over the 8-byte
# bundle that faulted.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R0 = 0; R1 = 0; R2 = 0; R3 = 0; R4 = 0; R5 = 0; R6 = 0; R7 = 0;
	P0.H = 0x1fc0; P0.L = 0x2000;		# EVT base
	P1.H = main; P1.L = main;
	[P0 + 60] = P1;				# EVT15
	R0 = 0x8000 (Z);
	STI R0;
	RAISE 15;
	P1.H = spin; P1.L = spin;
	RETI = P1;
	RTI;
spin:	JUMP spin;
main:
	[--SP] = RETI;				# enable nesting
	P1.H = isr3; P1.L = isr3;
	[P0 + 12] = P1;				# EVT3
	P5.H = 0x1180; P5.L = 0x0300;		# record area
	P2.H = 0x1180; P2.L = 0x0200;		# data
	R0 = 1; [P2] = R0; R0 = 2; [P2 + 4] = R0; R0 = 3; [P2 + 8] = R0;
	R0.H = 0x80ff; R0.L = 0x7f81; [P2 + 12] = R0;
	I0 = P2; I1 = P2; I2 = P2; I3 = P2;
	L0 = 0; L1 = 0; L2 = 0; L3 = 0;
	M0 = 4; M1 = 8;
	R0 = 10; R1 = 20; R2 = 30;
	# the store sees R2 before the DSP op rewrote it; the load sees memory before the store
	R2 = R0 + R1 (NS) || [I0++] = R2 || R3 = [I1++];
	# a store then a load of the same word: the load sees the store
	MNOP || [I2] = R1 || R4 = [I3];
	# a DSP op reading what a slot loads, and a half load
	R5 = R4 - R0 (NS) || R4.L = W[I1] || NOP;
	# a slot reading the register the DSP op overwrites, a DAG modify, an 8-bit and a P load
	R1 = R1 + R0 (NS) || [I0++] = R1 || I1 += M0;
	MNOP || P3 = [P2 + 4] || R6 = [I1];
	R6 = R6 + R0 (NS) || R4 = B[P2] (Z) || NOP;
	R7 = R1 - R0 (S) || R6 = [P2 + 12] || NOP;
	R7 = R7 >> 2 || I2 += M1 || R3 = [I3++M0];
	# a circular buffer of two words
	B0 = P2; I0 = P2; L0 = 8;
	R2 = R2 + R2 (NS) || R3 = [I0++] || R4 = [I1++];
	R2 = -R2 (NS) || R3 = [I0++] || R4 = [I1++];
	R2 = MAX (R2, R0) || R3 = [I0++] || NOP;
	L0 = 0;
	# exceptions: a misaligned load in slot 2 after the DSP op and the store; then in slot 1
	I1 = P2; I1 += 2;
	I0 = P2;
	R2 = R0 + R1 (NS) || [I0++] = R0 || R3 = [I1];
	R5 = R5 + R1 (NS) || R4 = [I1] || R6 = [I2++];
	R0 = R2 + R3;
	R0 = R0 + R4;
	R0 = R0 + R5;
	R0 = R0 + R6;
	END
isr3:
	R3 = SEQSTAT;
	R3 <<= 26;
	R3 >>= 26;				# EXCAUSE
	R2 = RETX;
	[P5++] = R3;
	[P5++] = R2;
	R2 += 8;				# step over the bundle
	RETX = R2;
	RTX;
