# The timed translator's price of an instruction that pinned code compiles and hands to the
# interpreter when an access misses the page-flag map (`tests/callout_cost.rs`). Every form with
# two or more accesses runs with its first access on a page the map holds and a later one on a
# page it does not (FRESH empties the map, then certifies one page), in cacheable L2 memory,
# whose accesses cost by the recent-line table, and again with every page held. MARK stores
# CYCLES after each, so a difference shows where it is.
	.include "bfplus.inc"
	.text
	.align 2

# Empty the map (a CPLB register given a new value) and certify the page of P4, loads and stores.
.macro FRESH
	P2 += 4;
	[P0] = P2;
	CSYNC;
	R6 = [P4];
	[P4] = R6;
.endm
.macro MARK
	R6 = CYCLES;
	[P3++] = R6;
.endm
# One pass of the bundles: P4 on the page the map holds, I0 and I1 on two it does not.
.macro FORMS
	FRESH
	A0 += R0.L * R1.H || R2 = W[P4] (X) || R3 = [I0];	# accumulator-only MAC, two loads
	MARK
	FRESH
	A0 += R0.L * R1.H, A1 += R0.H * R1.L || R2 = W[P4] (X) || [I0] = R3;
	MARK
	FRESH
	R4.H = (A1 += R0.H * R1.L), R4.L = (A0 += R0.L * R1.H) || R2 = [P4] || R3 = [I0];
	MARK
	FRESH
	MNOP || [P4 + 8] = R2 || R3 = [I0];			# a store, then a load
	MARK
	FRESH
	MNOP || R2 = [P4 + 4] || R3 = [I1];			# the same slot of the table
	MARK
	FRESH
	R4 = R0 + R1, R5 = R0 - R1 || R2 = [P4] || R3 = [I0];	# dual add and subtract
	MARK
	FRESH
	A0 += R0.L * R1.H || R2 = W[P4] (X) || [I2] = R3;	# a store the map never holds
	MARK
	FRESH
	R2 = [P4];						# single accesses
	R3 = [P5];
	[P5] = R3;
	MARK
.endm

_start:
	.include "wl_cacheable.inc"
	P0.L = 0x0100;				# L1DM_DCPLB_ADDR0
	P2 = 0;
	P3.H = 0x1180; P3.L = 0x0100;		# the marks
	R0.H = 0x1234; R0.L = 0x0567;
	R1.H = 0x0089; R1.L = 0x7abc;
	A0 = 0; A1 = 0;
	L0 = 0; L1 = 0; L2 = 0;
	I2.H = scratch; I2.L = scratch;
	R7 = 6;
outer:
	P4.H = 0x0800; P4.L = 0x1040;
	P5.H = 0x0800; P5.L = 0x3060;
	I0.H = 0x0800; I0.L = 0x2080;
	I1.H = 0x0800; I1.L = 0x9040;
	FORMS
# A loop of one bundle through several pages (the specialised loop's copy).
	FRESH
	I0.H = 0x0800; I0.L = 0x23f0;
	P1 = 300;
	LSETUP (1f, 1f) LC0 = P1;
1:	A0 += R0.L * R1.H || R2 = W[P4++] (X) || R3 = [I0++];
	MARK
# The stack forms, SP and FP on a page boundary.
	P5 = SP;
	P1 = FP;
	P4.H = 0x0800; P4.L = 0x5020;
	FRESH
	SP.H = 0x0800; SP.L = 0x5008;
	[--SP] = (R7:0, P5:4);			# two accesses on the held page, the rest below it
	MARK
	P4.H = 0x0800; P4.L = 0x4c20;
	FRESH
	(R7:0, P5:4) = [SP++];			# the last two above the held page
	MARK
	P4.H = 0x0800; P4.L = 0x5020;
	FRESH
	SP.H = 0x0800; SP.L = 0x5004;
	LINK 16;				# RETS on the held page, FP below it
	MARK
	P4.H = 0x0800; P4.L = 0x4c20;
	FRESH
	FP.H = 0x0800; FP.L = 0x4ffc;
	UNLINK;					# FP on the held page, RETS above it
	MARK
	SP.H = 0x0800; SP.L = 0x5040;
	R6 = 0x1000 (Z);			# AC0_COPY differs from AC0
	[SP] = R6;
	ASTAT = [SP++];				# handed over after its probe passed
	R6 = 0;
	ASTAT = R6;
	MARK
	SP = P5;
	FP = P1;
	R7 += -1;
	CC = R7 == 0;
	IF !CC JUMP outer (BP);
	END
	.align 4
scratch:
	.long 0
