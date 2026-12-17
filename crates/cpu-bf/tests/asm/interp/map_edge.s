# The page-flag map's page-boundary rule (docs/translator.md): in a hardware loop, an
# aligned load from the last 1 KiB page of the L2 region, then a 4-byte load at offset 0x3fe of
# that page, which runs past the region's end. The successor page is in no RAM window, so the
# access must take the helper and fault where the interpreter faults (0x23, PRM "Exceptions",
# Tables 4-12/4-13); the handler records EXCAUSE and RETX from 0x11800300 and skips the load.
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
	P2.H = 0x0803; P2.L = 0xfff8;		# a word of the L2 region's last page
	P3.H = 0x0803; P3.L = 0xfffe;		# offset 0x3fe of that page
	R0 = 0x1234 (Z);
	[P2] = R0;
	P0 = 8;
	LSETUP (top, bot) LC0 = P0;
top:	R1 = [P2];
	R4 = R4 + R1;
	R2 = [P3];				# runs past the region: 0x23, skipped
bot:	R6 += 1;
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
