# L1 data serving as cache (PRM "L1 Data Cache", p. 7-8, "Extended Data Access", pp. 7-12/7-13,
# Table 7-24 L1DM_DCTL): with CFG giving block A to the cache and ENX clear, a load or store to
# its upper 16 KB raises 0x23 whatever the CPLBs say; the 16 KB below stays SRAM, and ENX or
# CFG = 0 lets the access through. A loop first runs loads and stores to that range as SRAM, so
# translated code holds them on its page-flag map when the CFG write comes.
# The handler records EXCAUSE, RETX, L1DM_DSTAT and L1DM_DCPLB_FAULT_ADDR from 0x11800300 on,
# then skips the access.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R0 = 0; R1 = 0; R2 = 0; R3 = 0; R4 = 0; R5 = 0; R6 = 0; R7 = 0;
	SP.H = 0x1180; SP.L = 0x3f00;		# the harness's stack top is in the range under test
	FP = SP;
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
	P2.H = 0x1180; P2.L = 0x4000;		# block A's first word given to the cache
	P3.H = 0x1180; P3.L = 0x3ffc;		# the last word below it, SRAM always
	P4.H = 0x1fc0; P4.L = 0x0004;		# L1DM_DCTL
	R0 = 0x1234 (Z);
	P0 = 16;
	LSETUP (top, bot) LC0 = P0;
top:	[P2] = R0;
	R1 = [P2];
	R4 = R4 + R1;				# 16 x 0x1234: the range is SRAM
bot:	R6 += 1;
	# CFG = 1, block A as cache: the same accesses fault, this time from the map's pages.
	R0 = 1 << 2 (Z);
	SSYNC;
	[P4] = R0;
	SSYNC;
	R2 = 0x7777 (Z);
	R1 = [P2];				# fault 1: a load (R1 stays)
	[P2] = R2;				# fault 2: a store (memory keeps 0x1234)
	R5 = [P3];				# no fault: SRAM below the cache
	# ENX: the access goes through (PRM p. 7-13).
	R0.H = 1; R0.L = 1 << 2;
	[P4] = R0;
	SSYNC;
	R3 = [P2];				# 0x1234
	# ENX off again, then CFG = 0: SRAM again.
	R0 = 1 << 2 (Z);
	[P4] = R0;
	SSYNC;
	R1 = [P2];				# fault 3
	R0 = 0;
	[P4] = R0;
	SSYNC;
	R1 = [P2];				# 0x1234
	END
isr3:
	[--SP] = R3;
	[--SP] = R2;
	[--SP] = P1;
	R3 = SEQSTAT;
	R3 <<= 26;
	R3 >>= 26;				# EXCAUSE
	R2 = RETX;
	[P5++] = R3;
	[P5++] = R2;
	P1.H = 0x1fc0; P1.L = 0x0008;		# L1DM_DSTAT
	R3 = [P1];
	[P5++] = R3;
	P1.L = 0x000c;				# L1DM_DCPLB_FAULT_ADDR
	R3 = [P1];
	[P5++] = R3;
	R7 += 1;				# exceptions taken
	R2 += 2;				# step over the excepting 16-bit instruction
	RETX = R2;
	P1 = [SP++];
	R2 = [SP++];
	R3 = [SP++];
	RTX;
