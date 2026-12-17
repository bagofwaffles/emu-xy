# RAM-window edges for the translator's direct RAM access, run in a hardware loop so the
# accesses are compiled and repeat: the last word of the data region, the last half and the next
# word across a 1 KiB page boundary, byte/half sign extension, an L2 page, a misaligned load
# straddling that page boundary and a misaligned store (memory, so not exceptions: Table 4-12
# limits 0x24 to I/O, docs/interpreter.md; translated code sends them to the helper), and a load
# just past the region (0x23), skipped by the handler (PRM "Exceptions", Tables 4-12/4-13), which
# records EXCAUSE and RETX in memory from 0x11800300.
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
	[--SP] = RETI;
	P1.H = isr3; P1.L = isr3;
	[P0 + 12] = P1;				# EVT3
	P5.H = 0x1180; P5.L = 0x0300;		# record area
	P2.H = 0x1180; P2.L = 0x7ffc;		# last word of the data region
	P3.H = 0x1180; P3.L = 0x03fc;		# last word of a 1 KiB page
	P4.H = 0x0800; P4.L = 0x0400;		# an L2 page
	R0 = 0;
	P0 = 8;
	LSETUP (top, bot) LC0 = P0;
top:	R0 += 1;
	[P2] = R0;
	R1 = [P2];
	B[P2 + 3] = R0;
	R2 = B[P2 + 3] (X);
	W[P3 + 2] = R0;
	R3 = W[P3 + 2] (X);
	[P3 + 4] = R1;				# first word of the next page
	R6 = [P3 + 4];
	[P4] = R6;
	R6 = [P4];
	R5 = 0x80 (Z);
	B[P4 + 1] = R5;
	R5 = B[P4 + 1] (X);			# -128
	R4 = W[P4] (Z);
	P1 = P3;
	P1 += 2;				# 0x118003fe
	R1 = [P1];				# misaligned, straddles the page: 0x00080008
	P1 += 1;
	W[P1] = R0;				# misaligned, straddles the page
	R1 = [P2 + 4];				# past the data region: 0x23, skipped
	R4 = R4 + R5;
bot:	R7 += 0;
	END
isr3:
	[--SP] = R3;
	[--SP] = R2;
	R3 = SEQSTAT;
	R3 <<= 26;
	R3 >>= 26;				# EXCAUSE
	R2 = RETX;
	[P5++] = R3;
	[P5++] = R2;
	R7 += 1;				# exceptions taken
	R2 += 2;				# step over the excepting 16-bit instruction
	RETX = R2;
	R2 = [SP++];
	R3 = [SP++];
	RTX;
