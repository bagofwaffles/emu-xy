# Runs in IVG15 after the reset-level handoff, as exc.s. Exceptions on a later access of a block
# or of one instruction (translator: every memory helper of a compiled block leaves through
# one shared exception exit that adds the excepting instruction's address; an earlier access's
# status and an UNLINK's first value cross the later access's helper call in memory):
#   f_load:   the second load of a block, after a logged MMR read, is refused;
#   f_pop:    the third access of a multi-register pop is refused (the first two in data RAM);
#   f_unlink: UNLINK's second access is refused (its first is a logged MMR read).
# Each sits in a loop that runs three times, so it also runs compiled. The handler records
# EXCAUSE and RETX of each (memory from 0x11800300) and resumes at the address in I3.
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
	P2.H = 0x2ffe; P2.L = 0x0000;		# a logged MMR read
	P3.H = 0x2fff; P3.L = 0x0000;		# the bus refuses this address
	P4 = SP;
	P1 = 0;					# passes
top:
	I3.H = r_load; I3.L = r_load;
	R1 = [P2];
f_load:	R5 = [P3];				# refused: RETX = f_load
r_load:	R0 += 1;
	I3.H = r_pop; I3.L = r_pop;
	SP.H = 0x1180; SP.L = 0x7ff8;		# the data region ends at 0x11808000
f_pop:	(R7:5) = [SP++];			# two reads, the third refused: RETX = f_pop
r_pop:	SP = P4;
	R0 += 2;
	I3.H = r_unlink; I3.L = r_unlink;
	FP.H = 0x2ffe; FP.L = 0xfffc;		# [FP] a logged MMR read, [FP + 4] refused
f_unlink:
	UNLINK;					# RETX = f_unlink; SP and FP as before it
r_unlink:
	SP = P4;
	FP = P4;
	R0 += 4;
	P1 += 1;
	CC = P1 < 3;
	IF CC JUMP top;
	END
isr3:
	R3 = SEQSTAT;
	R3 <<= 26;
	R3 >>= 26;				# EXCAUSE
	R2 = RETX;
	[P5++] = R3;				# records: cause, retx pairs
	[P5++] = R2;
	R2 = I3;
	RETX = R2;
	RTX;
