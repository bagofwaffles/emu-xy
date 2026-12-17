# Operations the translator compiles that were once the OS's most frequent slow-path calls:
# vector MAX/MIN (PRM pp. 8-30, 8-31: signed per half, AZ/AN from either half, V cleared with
# VS sticky), the add/subtract with carry (AddSubAC0, p. 8-10, Rev 2.0, encoded by hand as in
# flags.s: only V written; (S) saturates on the exact sum), ABS (p. 8-38: 0x80000000 saturates,
# AN cleared, V), A0 = 0 / A1 = 0 (p. 8-164) and Dreg = CYCLES / CYCLES2 (p. 8-64) inside a block,
# across a CYCLES carry into CYCLES2. Results and ASTAT go to memory after each case; a native
# result also feeds the next native operation's flags without a slow call in between.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	P2.H = 0x1180; P2.L = 0x0200;
	# VS set first: the V clears below must keep it
	R0.H = 0x7fff; R0.L = 0xffff;
	R1 = 1;
	R0 = R0 + R1 (NS);			# V, VS
	# ---- MAX/MIN (V) ----
	R0.H = 0x8000; R0.L = 0x0005;
	R1.H = 0x0003; R1.L = 0xfffb;
	R2 = MAX (R0, R1) (V);			# 0x00030005
	[P2++] = R2;
	R7 = ASTAT; [P2++] = R7;
	R3 = MIN (R0, R1) (V);			# 0x8000fffb: AN
	[P2++] = R3;
	R7 = ASTAT; [P2++] = R7;
	R1.H = 0x0000; R1.L = 0x7fff;
	R4 = MIN (R0, R1) (V);			# 0x80000005: AN
	R5 = MAX (R4, R1) (V);			# 0x00007fff: AZ (high half zero)
	[P2++] = R4; [P2++] = R5;
	R7 = ASTAT; [P2++] = R7;
	R0 = 0;
	R6 = MAX (R0, R0) (V);			# 0: AZ
	R6 = MIN (R6, R1) (V);
	R7 = ASTAT; [P2++] = R7;
	R2 = MAX (R2, R2) (V);			# same register as source and destination
	[P2++] = R2;
	# ---- AddSubAC0 ----
	R0.H = 0xffff; R0.L = 0xffff;
	R1 = 1;
	R2 = R0 + R1;				# 0: AC0 (native carry feeds the next op)
	.short 0xc419, 0x0609			# r3 = r1 + r1 + ac0: 3
	.short 0xc419, 0x4809			# r4 = r1 - r1 + ac0 - 1: 0
	[P2++] = R3; [P2++] = R4;
	R7 = ASTAT; [P2++] = R7;
	R2 = R1 - R0;				# AC0 clear (borrow)
	.short 0xc419, 0x0609			# r3 = r1 + r1 + ac0: 2
	.short 0xc419, 0x4801			# r4 = r0 - r1 + ac0 - 1: 0xfffffffd
	[P2++] = R3; [P2++] = R4;
	R7 = ASTAT; [P2++] = R7;
	# overflow: wraps without (S), saturates with it
	R0.H = 0x7fff; R0.L = 0xffff;
	R2 = R1 - R1;				# AC0 = 1
	.short 0xc419, 0x0601			# r3 = r0 + r1 + ac0: 0x80000001
	.short 0xc419, 0x2801			# r4 = r0 + r1 + ac0 (s): 0x7fffffff
	R2 = R1 - R1;
	R5.H = 0x8000; R5.L = 0x0000;
	.short 0xc419, 0x6a28			# r5 = r5 - r0 + ac0 - 1 (s): 0x80000000
	R6.H = 0x8000; R6.L = 0x0000;
	.short 0xc419, 0x4c30			# r6 = r6 - r0 + ac0 - 1: 0x00000001 (wraps)
	[P2++] = R3; [P2++] = R4; [P2++] = R5; [P2++] = R6;
	R7 = ASTAT; [P2++] = R7;
	# AC0 from the ASTAT word the block loaded (a slow write before it)
	R7 = ASTAT;
	BITSET (R7, 12);			# AC0
	ASTAT = R7;
	.short 0xc419, 0x0609			# r3 = r1 + r1 + ac0: 3
	[P2++] = R3;
	# ---- ABS ----
	R0 = -5;
	R1 = ABS R0;				# 5
	R2 = 0;
	R2 = ABS R2;				# 0: AZ
	[P2++] = R1; [P2++] = R2;
	R7 = ASTAT; [P2++] = R7;
	R3.H = 0x8000; R3.L = 0x0000;
	R3 = ABS R3;				# 0x7fffffff: V, VS
	[P2++] = R3;
	R7 = ASTAT; [P2++] = R7;
	R4 = 7;
	R4 = ABS R4;				# V cleared
	R7 = ASTAT; [P2++] = R7;
	# ---- A0 = 0, A1 = 0 ----
	R0.H = 0x1234; R0.L = 0x5678;
	A0 = R0; A1 = R0;
	A0.X = R0.L; A1.X = R0.L;
	A0 = 0;
	R1 = A0.W; R2 = A0.X; R3 = A1.X;
	A1 = 0;
	R4 = A1.W; R5 = A1.X;
	[P2++] = R1; [P2++] = R2; [P2++] = R3; [P2++] = R4; [P2++] = R5;
	# ---- CYCLES / CYCLES2 ----
	R0 = SYSCFG;
	BITSET (R0, 1);				# CCEN
	SYSCFG = R0;
	R0 = -3;
	CYCLES = R0;
	R1 = 9;
	CYCLES2 = R1;
	R2 = CYCLES;
	R3 = CYCLES2;				# 9
	NOP;
	R4 = CYCLES;				# carried into CYCLES2
	R5 = CYCLES2;				# 10
	R6 = R4 - R2;
	[P2++] = R2; [P2++] = R3; [P2++] = R4; [P2++] = R5; [P2++] = R6;
	# ---- flag paths the cases above do not reach ----
	R0.H = 0x0001; R0.L = 0x8000;
	R1.H = 0x0002; R1.L = 0x9000;
	R2 = MIN (R0, R1) (V);			# 0x00018000: AN from the low half only
	R7 = ASTAT; [P2++] = R7;
	R0.H = 0x0001; R0.L = 0x0000;
	R1.H = 0x0002; R1.L = 0x0000;
	R2 = MAX (R0, R1) (V);			# 0x00020000: AZ from the low half only
	R7 = ASTAT; [P2++] = R7;
	R0 = -2;
	R1 = 1;
	R2 = R1 - R1;				# AC0 = 1
	.short 0xc419, 0x0601			# r3 = r0 + r1 + ac0: 0, the carry from the carry in
	[P2++] = R3;
	R7 = ASTAT; [P2++] = R7;
	# ---- in bundles: the vector op reads R1 before the load rewrites it ----
	I0 = P2; L0 = 0;
	R7.H = 0x8001; R7.L = 0x7ffe; [P2] = R7;
	R0.H = 0x0002; R0.L = 0xfffe;
	R1.H = 0xffff; R1.L = 0x0001;
	R2 = MAX (R0, R1) (V) || R1 = [I0] || NOP;
	R3 = MIN (R1, R0) (V) || R1.L = W[I0++] || NOP;
	R4 = ABS R1 || R0 = [I0] || NOP;
	END
