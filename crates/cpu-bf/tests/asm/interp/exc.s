# Runs in IVG15 after the reset-level handoff (an exception at the reset level is a double fault).
# Exceptions through EVT3 (PRM "Exceptions", Tables 4-12/4-13): a service exception (EXCPT 7,
# returns to the next instruction), an undefined instruction (0x21, error: the handler skips it),
# a misaligned MMR read (0x24) and a read the bus refuses (0x23). The handler records EXCAUSE
# and RETX of each in R4..R7 / memory and steps over error-class instructions (2 bytes each).
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R0 = 0; R1 = 0; R2 = 0; R3 = 0; R4 = 0; R5 = 0; R6 = 0; R7 = 0;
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
	R0 = 0;
	P1.H = isr3; P1.L = isr3;
	[P0 + 12] = P1;				# EVT3
	P5.H = 0x1180; P5.L = 0x0300;		# record area
	EXCPT 7;
after_excpt:
	R0 += 1;				# runs after the service exception: R0 = 1
	.short 0x0001				# undefined instruction (error: RETX = here, skipped by the handler)
	R0 += 2;				# R0 = 3
	P1.H = 0x1fc0; P1.L = 0x2106;		# IMASK, misaligned
	R1 = [P1];				# 0x24; skipped
	R0 += 4;				# R0 = 7
	P1.H = 0x2fff; P1.L = 0x0000;		# the bus refuses this address
	R1 = [P1];				# 0x23; skipped
	R0 += 8;				# R0 = 15
	END
isr3:
	R3 = SEQSTAT;
	R3 <<= 26;
	R3 >>= 26;				# EXCAUSE
	R2 = RETX;
	[P5++] = R3;				# records: cause, retx pairs
	[P5++] = R2;
	R7 += 1;				# exceptions taken
	R4 = 7;
	CC = R3 == R4;
	IF CC JUMP done;			# service: return address already the next instruction
	R2 += 2;				# error: step over the excepting 16-bit instruction
	RETX = R2;
done:
	RTX;
