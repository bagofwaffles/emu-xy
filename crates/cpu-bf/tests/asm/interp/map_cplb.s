# The page-flag map (docs/translator.md) and a CPLB change made by the program itself: a
# loop loads a data word (the map certifies its page), then the program sets
# L1DM_DCTL.ENCPLB (bit 1, docs/interpreter.md "CPLBs") with no valid DCPLB, and loads the same
# word again in the same straight-line block: a DCPLB miss (0x26, PRM "Exceptions", Table 4-12).
# The handler touches no memory (any access would miss too): it keeps EXCAUSE in R5, clears
# ENCPLB, counts in R7 and skips the load.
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
	P4.H = 0x1fc0; P4.L = 0x0004;		# L1DM_DCTL
	P2.H = 0x1180; P2.L = 0x0100;
	R0 = 5;
	[P2] = R0;
	P0 = 8;
	LSETUP (top, bot) LC0 = P0;
top:	R1 = [P2];
bot:	R4 = R4 + R1;
	R0 = 2;
	[P4] = R0;				# ENCPLB
	CSYNC;
	R1 = [P2];				# DCPLB miss: 0x26, skipped
	R4 = R4 + R1;
	END
isr3:
	R3 = SEQSTAT;
	R3 <<= 26;
	R5 = R3 >> 26;				# EXCAUSE
	R2 = RETX;
	R2 += 2;				# step over the excepting 16-bit instruction
	RETX = R2;
	R6 = 0;
	[P4] = R6;				# ENCPLB off
	CSYNC;
	R7 += 1;
	RTX;
