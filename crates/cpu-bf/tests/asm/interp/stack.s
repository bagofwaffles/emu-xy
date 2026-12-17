# Push and pop multiple, LINK/UNLINK (PRM pp. 8-146 to 8-154), ASTAT through the stack.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R5 = 0x15; R6 = 0x16; R7 = 0x17;
	P3 = 0x23; P4 = 0x24; P5 = 0x25;
	[--SP] = (R7:5, P5:3);			# lowest index first: R5 at the highest address, P5 at SP
	R0 = [SP];				# 0x25
	R1 = [SP + 20];				# 0x15
	R7 = 0; R5 = 0; P3 = 0; P5 = 0;
	(R7:5, P5:3) = [SP++];
	P1 = 0x1234 (Z);
	RETS = P1;
	LINK 16;
	R2 = [FP + 4];				# RETS saved
	R3 = [FP];				# the old FP
	P2 = FP;
	P2 -= SP;				# 16
	UNLINK;
	R6 = SP;
	R4 = 0x25 (Z); ASTAT = R4;
	[--SP] = ASTAT;
	R4 = 0; ASTAT = R4;
	ASTAT = [SP++];
	R4 = ASTAT;				# 0x25
	END
