# A plain ALU / DAG / load-store / call mix with hand-computed results (PRM instruction set).
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R0 = 7;
	R1 = -3 (X);
	R2 = R0 + R1;			# 4
	R3 = R0 * R1;			# -21 = 0xffffffeb
	R4 = R0 << 3;			# 56
	R5 = R1 >>> 1;			# -2 (arithmetic)
	R6 = R1 >> 28;			# 0xf (logical)
	R7 = R0 & R1;			# 7 & 0xfffffffd = 5
	R0 = R0 | R1;			# 0xffffffff
	R0 = R0 ^ R2;			# 0xfffffffb
	# compare into CC and a conditional move
	CC = R2 < R4;			# 4 < 56: CC = 1
	IF CC R1 = R4;			# R1 = 56
	CC = !CC;
	IF CC R1 = R2;			# not taken, R1 stays 56
	# data memory: words, halfwords, bytes
	P0.H = 0x1180;
	P0.L = 0x0100;
	[P0] = R2;
	[P0 + 4] = R4;
	W[P0 + 8] = R0;			# 0xfffb
	B[P0 + 10] = R7;		# 5
	R2 = [P0 + 4];			# 56
	R4 = W[P0 + 8] (Z);		# 0xfffb
	R5 = W[P0 + 8] (X);		# 0xfffffffb
	R6 = B[P0 + 10] (Z);		# 5
	# circular buffer: 4 words at P0, I0 wraps after the end
	B0 = P0;
	I0 = P0;
	L0 = 16;
	M0 = 12;
	R7 = [I0++];			# [P0+0] = 4, I0 = P0+4
	R7 = [I0++M0];			# [P0+4] = 56, I0 = P0+16 -> wraps to P0
	R3 = [I0++];			# [P0+0] = 4 again, I0 = P0+4
	P1 = I0;
	P1 -= P0;			# 4
	# stack frame and a call
	LINK 16;
	CALL sub;
	UNLINK;
	# a software loop
	R0 = 0;
	P2 = 10;
sloop:	R0 += 3;
	P2 += -1;
	CC = P2 == 0;
	IF !CC JUMP sloop;		# R0 = 30
	END
sub:
	[--SP] = R7;
	R7 = 0x1234 (Z);
	R7 = R7 + R7;			# 0x2468, lost on return
	R6 = R7;			# 0x2468 survives
	R7 = [SP++];
	RTS;
