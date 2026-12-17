# 64-bit multi-issue packets with both 16-bit slots, and the packet's register snapshot: the slots
# read registers as they were before the packet (PRM "Parallel Instructions": the 16-bit slots and
# the DSP op read the same register state).
	.include "bfplus.inc"
	.text
	.align 2
_start:
	P0.H = 0x1180; P0.L = 0x0200;
	I0 = P0;
	I1 = P0; I1 += 4; I1 += 4;		# I1 = P0 + 8
	L0 = 0; L1 = 0;
	R0 = 1; R1 = 2; R2 = 3;
	[P0] = R0; [P0 + 4] = R1; [P0 + 8] = R2;
	# DSP op plus two loads
	R3 = R1 + R2 (NS) || R4 = [I0++] || R5 = [I1++];	# R3 = 5, R4 = 1, R5 = 3, I0 = P0+4, I1 = P0+12
	# the store slot sees R3 before the DSP op rewrote it
	R3 = R0 + R1 (NS) || [P0 + 12] = R3 || NOP;		# memory gets 5, R3 = 3
	R6 = [P0 + 12];						# 5
	# MAC with a load in a slot
	A0 = 0;
	R7.L = 3; R7.H = 4;
	A0 += R7.L * R7.H || R0 = [I0++] || NOP;		# fractional mode: A0 = 2 * 3 * 4 = 24; R0 = [P0+4] = 2, I0 = P0+8
	R2 = A0.W;						# 24 (R2 = A0, the saturating dsp32alu move, is not in the spec: the corpus never used it)
	# both slots modify DAG registers; the DSP op reads R7 as before
	R1 = R7.L * R7.H (IS) || R4 = [I0++] || I1 -= 4;	# R1 = 12, R4 = [P0+8] = 3, I0 = P0+12, I1 = P0+8
	END
