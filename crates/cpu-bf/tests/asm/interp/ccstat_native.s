# CC from an ASTAT bit (PRM p. 8-121, MvToCCStat: =, |=, &=, ^=), compiled natively:
# flags the block wrote itself (AZ, AN, AC0, V), flags from the ASTAT word at entry,
# AC0_COPY after a compiled AC0 write, and bits only the slow path writes (AV0, AQ, RND_MOD).
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R7 = 0;
	R0 = 1; R1 = 1;
	R2 = R0 - R1;				# AZ = 1, AN = 0, AC0 = 1
	CC = AZ;
	R3 = CC;
	CC |= AN;
	R4 = CC;
	CC &= AC0;
	R5 = CC;
	CC ^= AZ;
	R6 = CC;
	CC = AC0_COPY;
	R7 = CC;
	R1 = -1;
	R0.H = 0x7fff; R0.L = 0xffff;
	R2 = R0 + R1 (NS);			# AC0 = 1, V = 0
	R2 = R0 - R1 (NS);			# V = 1
	CC = V;
	R2 = CC;
	R3 = R3 + R2;
	CC = AV0;
	CC |= AQ;
	CC ^= V;
	R2 = CC;
	R4 = R4 + R2;
	DIVS (R0, R1);				# AQ through the slow path
	CC = AQ;
	R2 = CC;
	R5 = R5 + R2;
	CC &= AN;
	R2 = CC;
	R6 = R6 + R2;
	R0 = ASTAT;
	BITSET (R0, 2);				# AC0_COPY set, AC0 clear in the word
	BITCLR (R0, 12);
	ASTAT = R0;
	CC = AC0_COPY;
	R2 = CC;
	R7 = R7 + R2;
	CC = AC0;
	R2 = CC;
	R7 = R7 + R2;
	END
