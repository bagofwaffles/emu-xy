# Options spelled in the instruction syntax rather than in an encoding field: unsigned compares
# (PRM p. 8-138, 8-140), sign-extending moves (pp. 8-59, 8-62), extract (x) (p. 8-26), the W32
# accumulator add (p. 8-12), expadj (v) (p. 8-205), search modes (p. 8-34), vit_max (asr)
# (p. 8-239), bitmux (asr) (p. 8-18). Found by the oracle corpus (cybt/ProcessMetaRow_v1 case 1:
# `cc = r7 < 0x5 (iu)` with a negative r7 compared signed).
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R7.H = 0x8fa7; R7.L = 0xb6dc;
	CC = R7 < 0x5 (IU);			# unsigned: 0
	R0 = CC;
	CC = R7 < 0x3;				# signed (imm3): 1
	R1 = CC;
	R1 <<= 1;
	CC = R7 <= 0x5 (IU);			# 0
	R2 = CC;
	R1 = R1 | R2;
	P0.H = 0x8fa7; P0.L = 0xb6dc;
	P1 = 5;
	CC = P1 < P0 (IU);			# 1
	R2 = CC; R2 <<= 2; R1 = R1 | R2;	# R1 = 0b110 = 6
	R3.L = 0xfff0;
	R2 = R3.L (X);				# 0xfffffff0
	R3 = R3.B (X);				# 0xfffffff0
	R4.H = 0x0404; R4.L = 0x00f8;
	R4 = R4.L (Z);				# pattern 0x00f8: hmm, keep R4 = 0xf8
	R5.L = 0x0404;				# position 4, length 4
	R6 = EXTRACT (R4, R5.L) (X);		# field 0xf at bit 4 of 0xf8: sign-extended 0xffffffff
	A0 = 0; A1 = 0;
	R4.H = 0x7fff; R4.L = 0xffff;		# A0 = 0x7fffffff, A1 = 1
	A0 = R4; R5 = 1; A1 = R5;
	A0 += A1 (W32);				# saturates at 32 bits: 0x7fffffff
	R5 = A0.W;
	R4.H = 0xff74; R4.L = 0x0765;
	R7 = 12;
	R4.L = EXPADJ (R4, R7.L) (V);		# min over halves: 4 (PRM example)
	END
