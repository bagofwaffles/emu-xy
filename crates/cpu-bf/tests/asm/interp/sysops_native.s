# System operations the translator compiles natively, each against the interpreter on its edge
# cases. Runs in IVG15 after the reset-level handoff (as exc.s); the loop runs three times, so
# every block also runs compiled at `tier_after` 3.
#   ASTAT pushed with flags the block wrote and not yet stored, popped as a whole word (AQ, AV0,
#   RND_MOD, V, VS and CC from it), read back by compiled CC moves and a multiply that rounds;
#   AQ = CC, |=, &=, ^= (CCToStat16, p. 8-135), read by CC = AQ and by DIVQ through the slow path;
#   ASHIFT ... BY with and without (S) and LSHIFT ... BY (pp. 8-110, 8-119): counts 0, +1, +31,
#   -1, -31, -32 and counts whose low half has bits above the six that count, both saturation
#   limits, V and VS; alone and in a bundle whose load writes the shifted register;
#   SIGNBITS of 0, -1, 1, both limits, and of either half (p. 8-16), alone and in a bundle;
#   A0 = A1 and A1 = A0 with an extension byte (p. 8-57), alone and in a bundle;
#   SYSCFG read and written (CCEN off, CYCLES stops, on again), SSYNC, CSYNC;
#   RAISE of a masked level (latched), of levels RAISE does not reach (0, 3, 4), of an enabled
#   level from IVG15 (taken at once) and of a higher one from its handler (nested: RETI pushed);
#   the handlers push and pop ASTAT, RETI and every register, and return with RTI;
#   [--SP] = RETI, RETI = [SP++], [--SP] = ASTAT and ASTAT = [SP++] refused by the bus: IPEND[4]
#   is changed before the access and stays changed, ASTAT keeps the block's flags;
#   IDLE at the end, which ends the run.
# Records go to memory from 0x11800300 (main, P5) and 0x11804000 (the handlers, I1).
	.include "bfplus.inc"

# SH v, n: v shifted by R2.L = n three ways, with ASTAT cleared first and read after each.
.macro SH vh, vl, n
	R0.H = \vh; R0.L = \vl;
	R2.H = 0x5a5a; R2.L = \n;
	ASTAT = R6;				# R6 = 0: VS clear
	R3 = ASHIFT R0 BY R2.L (S);
	CC = V;
	R4 = CC;
	CC = AN;
	R4 = R4 + R3;
	R7 = ASTAT;
	[P5++] = R4;
	[P5++] = R7;
	R3 = ASHIFT R0 BY R2.L;			# VS from the first stays set
	R7 = ASTAT;
	[P5++] = R3;
	[P5++] = R7;
	R3 = LSHIFT R0 BY R2.L;
	R7 = ASTAT;
	[P5++] = R3;
	[P5++] = R7;
.endm

# SB v: SIGNBITS of v and of its halves, into low halves whose high halves are set.
.macro SB vh, vl
	R0.H = \vh; R0.L = \vl;
	R1 = -1; R3 = -1; R4 = -1;
	R1.L = SIGNBITS R0;
	R3.L = SIGNBITS R0.L;
	R4.L = SIGNBITS R0.H;
	[P5++] = R1;
	[P5++] = R3;
	[P5++] = R4;
.endm

	.text
	.align 2
_start:
	R0 = 0; R1 = 0; R2 = 0; R3 = 0; R4 = 0; R5 = 0; R6 = 0; R7 = 0;
	P0.H = 0x1fc0; P0.L = 0x2000;		# EVT base
	P1.H = main; P1.L = main;
	[P0 + 60] = P1;				# EVT15
	P1.H = isr3; P1.L = isr3;
	[P0 + 12] = P1;				# EVT3
	P1.H = isr12; P1.L = isr12;
	[P0 + 48] = P1;				# EVT12
	P1.H = isr13; P1.L = isr13;
	[P0 + 52] = P1;				# EVT13
	P1.H = isr14; P1.L = isr14;
	[P0 + 56] = P1;				# EVT14
	R0 = 0x8000 (Z);
	STI R0;
	RAISE 15;
	P1.H = spin; P1.L = spin;
	RETI = P1;
	RTI;
spin:	JUMP spin;
main:
	[--SP] = RETI;				# enable nesting
	P5.H = 0x1180; P5.L = 0x0300;		# main's records
	I1.H = 0x1180; I1.L = 0x4000;		# the handlers'
	P2.H = 0x1180; P2.L = 0x0200;		# data
	R0 = 0x0011 (Z); [P2] = R0;
	P4 = SP;
	P1 = 0;					# passes
top:
	# ---- ASTAT pushed and popped ----
	R0 = 1; R1 = 1;
	R2 = R0 - R1;				# AZ = 1, AN = 0, AC0 = 1: not yet in ASTAT
	[--SP] = ASTAT;
	R2 = R0 + R1;				# AZ = 0
	R3 = [SP];				# the word pushed
	ASTAT = [SP++];				# AZ = 1 again
	CC = AZ;
	R4 = CC;
	CC = AC0;
	R5 = CC;
	[P5++] = R3;
	[P5++] = R4;
	[P5++] = R5;
	R0.H = 0x0301; R0.L = 0x0161;		# VS, V, AV0, RND_MOD, AQ, CC, AZ
	[--SP] = R0;
	R2 = R0 + R1;				# flags written before the pop: all replaced
	ASTAT = [SP++];
	[--SP] = ASTAT;				# the popped word, no flag of the add pending
	R6 = [SP++];
	[P5++] = R6;
	R4 = CC;				# 1, from the word
	CC = AQ;
	R5 = CC;
	CC = AV0;
	R5 = R5 + R4;
	R4 = CC;
	R1.H = 0x4000; R1.L = 0x8000;
	R3.H = 0x0000; R3.L = 0x8000;
	R1 = R1 * R3;				# rounds by RND_MOD (biased)
	R7 = ASTAT;
	[P5++] = R1;
	[P5++] = R4;
	[P5++] = R5;
	[P5++] = R7;
	R0 = 0;
	ASTAT = R0;
	R1 = R1 * R3;				# unbiased
	[P5++] = R1;
	# ---- AQ from CC ----
	R0 = 0;
	CC = R0;				# CC = 0
	AQ = CC;				# 0
	CC = !CC;
	AQ |= CC;				# 1
	CC = AQ;
	R1 = CC;				# 1
	CC = !CC;
	AQ &= CC;				# 0
	R7 = ASTAT;
	[P5++] = R1;
	[P5++] = R7;
	CC = !CC;
	AQ ^= CC;				# 1
	AQ ^= CC;				# 0
	AQ ^= CC;				# 1
	R0.H = 0x0100; R0.L = 0x0000;
	R1.H = 0x0000; R1.L = 0x0300;
	DIVQ (R0, R1);				# reads AQ
	CC = AQ;
	R2 = CC;
	R7 = ASTAT;
	[P5++] = R0;
	[P5++] = R2;
	[P5++] = R7;
	CC = R0 < R0;				# CC = 0
	R3 = [P2];				# a helper call between the write and the read
	AQ = CC;
	R3 = [P2];
	CC = AQ;
	R2 = CC;
	R7 = ASTAT;
	[P5++] = R2;
	[P5++] = R7;
	# ---- ASHIFT / LSHIFT by a register ----
	R6 = 0;
	SH 0x4000, 0x0001, 0
	SH 0x4000, 0x0001, 1
	SH 0x4000, 0x0001, 31
	SH 0xc000, 0x0000, 1
	SH 0xc000, 0x0000, 2
	SH 0x8000, 0x0000, 1
	SH 0x7fff, 0xffff, 1
	SH 0x0000, 0x0001, 31
	SH 0x0000, 0x0001, 30
	SH 0xffff, 0xffff, 31
	SH 0x8000, 0x0000, -1
	SH 0x8000, 0x0000, -31
	SH 0x8000, 0x0000, -32
	SH 0x7fff, 0xffff, -32
	SH 0x1234, 0x5678, 0xffe0		# low six bits 0x20: -32
	SH 0x1234, 0x5678, 0x7fe1		# 0x21: -31
	SH 0x1234, 0x5678, 0x0040		# 0: no shift
	SH 0x1234, 0x5678, 0x005f		# 0x1f: 31
	SH 0x0000, 0x0000, 5
	SH 0x0000, 0x0000, -5
	R2 = 4;
	R1 = ASHIFT R0 BY R2.L (S) || R0 = [P2] || NOP;	# the shift reads R0 before the load
	R7 = ASTAT;
	[P5++] = R0;
	[P5++] = R1;
	[P5++] = R7;
	R1 = LSHIFT R0 BY R2.L || R3 = [P2] || NOP;
	[P5++] = R1;
	# ---- SIGNBITS ----
	SB 0x0000, 0x0000
	SB 0xffff, 0xffff
	SB 0x0000, 0x0001
	SB 0x4000, 0x0000
	SB 0x8000, 0x0000
	SB 0x7fff, 0xffff
	SB 0xffff, 0x8000
	SB 0x0001, 0x7fff
	R0.H = 0x0000; R0.L = 0x0100;
	R1.L = SIGNBITS R0 || R0 = [P2] || NOP;
	[P5++] = R0;
	[P5++] = R1;
	# ---- A0 = A1, A1 = A0 ----
	R0.H = 0x89ab; R0.L = 0xcdef;
	A1 = A0 = 0;
	A1.W = R0;
	R1 = 0x80 (Z);
	A1.X = R1.L;
	A0 = A1;
	R4 = A0.X;
	R5 = A0.W;
	[P5++] = R4;
	[P5++] = R5;
	R1 = 0x7f (Z);
	A0.X = R1.L;
	A1 = A0;
	R4 = A1.X;
	R5 = A1.W;
	[P5++] = R4;
	[P5++] = R5;
	A0 = 0;
	A0 = A1 || [P2 + 4] = R4 || NOP;
	R4 = A0.X;
	[P5++] = R4;
	# ---- SYSCFG, SSYNC, CSYNC ----
	R0 = SYSCFG;
	[P5++] = R0;
	R1 = R0;
	BITCLR (R1, 1);
	SYSCFG = R1;				# CCEN off
	R2 = CYCLES;
	NOP;
	R3 = CYCLES;
	R3 = R3 - R2;				# 0
	SSYNC;
	SYSCFG = R0;				# on again
	R2 = CYCLES;
	NOP;
	CSYNC;
	R4 = CYCLES;
	R4 = R4 - R2;
	[P5++] = R3;
	[P5++] = R4;
	# ---- RAISE, the handlers, RTI ----
	R0 = 0xb000 (Z);			# IVG15, IVG13, IVG12; IVG14 masked
	STI R0;
	RAISE 14;				# latched
	R1 = [P0 + 0x10c];			# ILAT: 0x4000
	RAISE 4;
	RAISE 3;
	RAISE 0;				# none latched
	R2 = [P0 + 0x10c];
	[P5++] = R1;
	[P5++] = R2;
	R5 = 0;
	R0 = 1; R1 = 1;
	R2 = R0 - R1;				# AZ set across the interrupt
	RAISE 13;				# taken at once
	CC = AZ;
	R3 = CC;
	R5 += 1;
	[P5++] = R3;
	[P5++] = R5;
	R0 = 0xf000 (Z);
	STI R0;					# unmasks IVG14: taken here
	R5 += 2;
	[P5++] = R5;
	# ---- refused stack accesses ----
	I3.H = r_push; I3.L = r_push;
	R6 = RETI;
	RETI = R6;				# IPEND[4] set
	SP.H = 0x2fff; SP.L = 0x0004;		# the bus refuses 0x2fff0000
f_push:	[--SP] = RETI;				# IPEND[4] cleared, then refused
r_push:	SP = P4;
	I3.H = r_pop; I3.L = r_pop;
	SP.H = 0x2fff; SP.L = 0x0000;
f_pop:	RETI = [SP++];				# IPEND[4] set, then refused
r_pop:	SP = P4;
	R6 = RETI;				# nesting enabled again
	I3.H = r_apush; I3.L = r_apush;
	R0 = 1;
	R0 = R0 - R0;				# AZ, AC0 not yet stored
	SP.H = 0x2fff; SP.L = 0x0004;
f_apush:
	[--SP] = ASTAT;
r_apush:
	SP = P4;
	I3.H = r_apop; I3.L = r_apop;
	R0 = -1;
	R0 = R0 + R0;				# AN, AC0
	SP.H = 0x2fff; SP.L = 0x0000;
f_apop:	ASTAT = [SP++];				# refused: ASTAT stays
r_apop:	SP = P4;
	R6 = 0;
	P1 += 1;
	CC = P1 < 3;
	IF !CC JUMP fin;
	JUMP.L top;
fin:	IDLE;					# ends the run
	END
isr3:
	R4 = ASTAT;				# as the refused instruction left it
	R3 = SEQSTAT;
	R3 <<= 26;
	R3 >>= 26;				# EXCAUSE
	R2 = RETX;
	R1 = [P0 + 0x108];			# IPEND
	[P5++] = R3;
	[P5++] = R2;
	[P5++] = R1;
	[P5++] = R4;
	R2 = I3;
	RETX = R2;
	RTX;
isr13:
	[--SP] = ASTAT;
	[--SP] = RETI;				# nesting enabled
	[--SP] = (R7:0, P5:0);
	R2 = [P0 + 0x108];			# IPEND: IVG13, IVG15
	[I1++] = R2;
	RAISE 12;				# higher priority: nested
	R2 = [P0 + 0x108];
	[I1++] = R2;
	R0 = -1;
	R0 = R0 + R0;				# AN, AC0 in the handler
	(R7:0, P5:0) = [SP++];
	RETI = [SP++];				# nesting disabled
	[--SP] = R0;
	R0 = [P0 + 0x108];			# IPEND[4] set
	[I1++] = R0;
	R0 = [SP++];
	ASTAT = [SP++];
	RTI;
isr12:
	[--SP] = R0;
	R0 = [P0 + 0x108];			# IVG12, IVG13, IVG15
	[I1++] = R0;
	R0 = [SP++];
	RTI;
isr14:
	[--SP] = ASTAT;
	[--SP] = RETI;
	[--SP] = (R7:7);
	R7 = [P0 + 0x108];
	[I1++] = R7;
	R7 = 0;
	R7 = R7 - R7;
	(R7:7) = [SP++];
	RETI = [SP++];
	ASTAT = [SP++];
	RTI;
