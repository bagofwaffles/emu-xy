# The pinned tier's line map (docs/translator.md, `translate/map.rs`): accesses to cacheable
# memory whose price the recent-line table decides, with everything that takes a line or a grant
# from the map between them (`tests/line_map.rs`). MARK stores CYCLES, so a wrong price shows
# where it is. The table has 1024 slots of 32 bytes: lines 0x8000 apart share one.
	.include "bfplus.inc"
	.text
	.align 2

.macro MARK
	R6 = CYCLES;
	[P3++] = R6;
.endm
.macro AT reg, off
	\reg\().H = 0x0800 + (\off >> 16); \reg\().L = \off & 0xffff;
.endm

_start:
	.include "wl_cacheable.inc"
	SP.H = 0x1180; SP.L = 0x7c00;		# clear of the window's end, which a step below uses
	P3.H = 0x1180; P3.L = 0x0100;		# the marks
	P0.H = 0x1fc0; P0.L = 0x2000;		# EVT base
	P1.H = main; P1.L = main;
	[P0 + 60] = P1;				# EVT15
	P1.H = isr3; P1.L = isr3;
	[P0 + 12] = P1;				# EVT3
	R0 = 0x8000 (Z);
	STI R0;
	RAISE 15;
	P1.H = spin; P1.L = spin;
	RETI = P1;
	RTI;
spin:	JUMP spin;

main:
	[--SP] = RETI;
	R0.H = 0x1234; R0.L = 0x0567;
	R1.H = 0x0089; R1.L = 0x7abc;
	L0 = 0; L1 = 0; L2 = 0; L3 = 0;
	A0 = 0; A1 = 0;
	P5 = 12;
outer:
	[--SP] = P5;
# A walk over lines: misses, then hits; then again, all hits.
	P1 = 2;
	LSETUP (w0, w1) LC1 = P1;
w0:	AT P4, 0x10000
	P2 = 200;
	LSETUP (w2, w2) LC0 = P2;
w2:	R2 = [P4++];
w1:	NOP;
	MARK
# Lines that alias in the table, by turns: each access takes the slot from the other. Loads,
# stores and a bundle of both.
	AT P1, 0x10040
	AT P2, 0x18040
	AT I0, 0x20040
	AT I1, 0x20040
	P4 = 6;
	LSETUP (t0, t1) LC0 = P4;
t0:	R2 = [P1];
	[P2] = R2;
	R3 = [P2 + 4];
	A0 += R0.L * R1.H || R2 = [P1] || R3 = [I0];
t1:	MNOP || [I1] = R3 || R2 = W[P1] (X);
	R2 = [P1];
	R2 = [P1 + 8];
	MARK
# A page read first and stored to later: the store finds a grant for loads alone.
	AT P4, 0x12400
	R2 = [P4];
	R2 = [P4];
	[P4] = R0;
	[P4] = R1;
	R2 = [P4 + 4];
	MARK
# Accesses across a line's end and a page's end: priced by where they start.
	AT P4, 0x127e0
	R2 = B[P4 + 31] (X);
	W[P4 + 30] = R2;
	R2 = [P4 + 28];
	R2 = [P4 + 32];
	MARK
# The stack in L1, at the top of its window, where the last page is granted only for accesses
# that lie in it: its last line and the one before.
	P4 = SP;
	SP.H = 0x1180; SP.L = 0x8000;		# the end of L1 data memory's window
	[--SP] = (R7:0, P5:3);
	(R7:0, P5:3) = [SP++];
	[--SP] = R0;
	[--SP] = R1;
	R2 = [SP++];
	R2 = B[SP + 3] (X);
	R2 = [SP++];
	SP = P4;
	MARK
# The stack in cacheable memory: pushes and pops of several registers over a line's end, a
# frame.
	P4 = SP;
	AT SP, 0x14010
	P1 = 3;
	LSETUP (s0, s1) LC0 = P1;
s0:	[--SP] = (R7:0, P5:3);
s1:	(R7:0, P5:3) = [SP++];
	P1 = FP;
	LINK 40;
	[FP + -4] = R1;
	UNLINK;
	FP = P1;
	SP = P4;
	MARK
# A new CPLB value drops every grant; the table keeps its lines.
	R2 = P5;
	R2 <<= 10;
	P0.H = 0x1fc0; P0.L = 0x0100;		# L1DM_DCPLB_ADDR0
	[P0] = R2;
	CSYNC;
	AT P4, 0x10040
	R2 = [P4];
	R2 = [P4];
	R2 = [P4 + 32];
	[P4 + 32] = R2;
	MARK
# An instruction that always goes to the interpreter takes a slot from a line the map holds.
	AT P4, 0x10060
	AT P1, 0x18060
	R2 = [P4];
	R2 = [P4];
	TESTSET (P1);
	R2 = [P4];
	R2 = [P4];
	MARK
# Code copied to cacheable memory and called: its page is dropped for stores when its block is
# translated, and a store there afterwards goes the long way. The third pass stores first.
	AT P4, 0x16800
	AT P1, 0x16c00
	R2 = [P1];
	[P1] = R2;
	[P1 + 4] = R2;
	R3 = 0x6002 (Z);			# R2 = 0
	W[P4] = R3;
	R3 = 0x0010 (Z);			# RTS
	W[P4 + 2] = R3;
	CSYNC;
	CALL (P4);
	CALL (P4);
	CALL (P4);
	[P1] = R2;
	[P1 + 4] = R2;
	[P4 + 0x3c] = R2;
	[P4 + 0x3c] = R2;
	MARK
# User mode: the same lines through the other mode's map, and a line taken from the
# supervisor's. Exception 1 raises event 15, which comes back.
	AT P4, 0x10080
	AT P1, 0x18080
	R2 = [P4];
	R2 = [P4];
	P0.H = 0x1fc0; P0.L = 0x2000;
	P2.H = back; P2.L = back;
	[P0 + 60] = P2;
	P5 = [SP++];
	RETI = [SP++];
	P2.H = user; P2.L = user;
	RETI = P2;
	P2 = 3;
	RTI;
back:
	R2 = [P4];
	R2 = [P4];
	R2 = [P1];
	R2 = [P4];
	MARK
	[--SP] = RETI;
	P5 += -1;
	CC = P5 == 0;
	IF !CC JUMP outer;
	END
user:
	R2 = [P4];
	R2 = [P4];
	R2 = [P1];
	R2 = [P1];
	[P1] = R2;
	P2 += -1;
	CC = P2 == 0;
	IF !CC JUMP user;
	EXCPT 1;
over:	JUMP over;
isr3:
	RAISE 15;
	RTX;
