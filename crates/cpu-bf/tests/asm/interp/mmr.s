# Core MMRs served by the core and the functional CPLBs (PRM pp. 7-13 to 7-19, 7-57 to 7-70):
# a DCPLB miss and a protection violation, each repaired by the handler and retried, with
# EXCAUSE, L1DM_DCPLB_FAULT_ADDR and L1DM_DSTAT recorded.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R7 = 0;
	P0.H = 0x1fc0; P0.L = 0x2000;		# EVT base
	P1.H = isr3; P1.L = isr3;
	[P0 + 12] = P1;				# EVT3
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
	I3.H = 0x1180; I3.L = 0x0800;		# record area
	P2.H = 0x1fc0; P2.L = 0x0100;
	R0.H = 0x1180; R0.L = 0x0000;
	[P2] = R0;				# DCPLB_ADDR0: the data region
	P2.L = 0x0200;
	R0.H = 0x0003; R0.L = 0x001d;		# 64 KB, valid, user and supervisor read/write
	[P2] = R0;				# DCPLB_DATA0
	P2.L = 0x0108;
	R0.H = 0x11a0; R0.L = 0x0000;
	[P2] = R0;				# DCPLB_ADDR2: the code region
	P2.L = 0x0208;
	R0.H = 0x0003; R0.L = 0x0005;		# 64 KB, valid, user read only
	[P2] = R0;				# DCPLB_DATA2
	P2.L = 0x0004;
	R0 = 2;
	[P2] = R0;				# L1DM_DCTL.ENCPLB
	P3.H = 0x1180; P3.L = 0x0700;
	R1 = 0x77;
	[P3] = R1;
	R2 = [P3];				# covered: 0x77
	P4.H = 0x0800; P4.L = 0x0000;
	R3 = [P4];				# L2: miss, handler installs entry 1, retried
	P5.H = 0x11a0; P5.L = 0xf000;
	[P5] = R1;				# supervisor write without SWRITE: violation, repaired
	R0 = 0;
	[P2] = R0;				# CPLBs off again
	R4 = [P0 + 0x108];			# IPEND through the MMR: 0x8000
	END
isr3:
	R5 = SEQSTAT;
	R5 <<= 26;
	R5 >>= 26;
	[I3++] = R5;
	P1.H = 0x1fc0; P1.L = 0x000c;
	R6 = [P1];				# DCPLB_FAULT_ADDR
	[I3++] = R6;
	P1.L = 0x0008;
	R6 = [P1];				# DSTAT
	[I3++] = R6;
	R7 += 1;
	R6 = 0x26;
	CC = R5 == R6;
	IF CC JUMP miss;
	P1.L = 0x0208;
	R6 = [P1];
	BITSET (R6, 4);				# SWRITE
	[P1] = R6;
	RTX;
miss:
	P1.L = 0x0104;
	R6.H = 0x0800; R6.L = 0x0000;
	[P1] = R6;				# DCPLB_ADDR1: L2
	P1.L = 0x0204;
	R6.H = 0x0005; R6.L = 0x001d;		# 1 MB, all access
	[P1] = R6;
	RTX;
