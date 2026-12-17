# User mode (PRM chapter 3, Tables 3-2, 3-3, 4-12): leaving the last interrupt level with RTI
# enters user mode; a supervisor register, CLI and an MMR access then raise exceptions 0x2E
# and 0x23 (error class: the handler steps over them), EXCPT still works.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R0 = 0; R7 = 0;
	P0.H = 0x1fc0; P0.L = 0x2000;
	P1.H = isr3; P1.L = isr3;
	[P0 + 12] = P1;
	P1.H = main; P1.L = main;
	[P0 + 60] = P1;
	R1 = 0x8000 (Z);
	STI R1;
	RAISE 15;
	P1.H = spin; P1.L = spin;
	RETI = P1;
	RTI;
spin:	JUMP spin;
main:
	I3.H = 0x1180; I3.L = 0x0900;
	P1.H = user; P1.L = user;
	RETI = P1;
	RTI;					# IPEND becomes 0: user mode
user:
	R0 += 1;
	R1 = SEQSTAT;				# 0x2e, skipped
	CLI R3;					# 0x2e, skipped
	P2.H = 0x1fc0; P2.L = 0x2108;
	R4 = [P2];				# MMR from user mode: 0x23, skipped
	R0 += 2;
	EXCPT 9;				# service
	END
isr3:
	R7 += 1;
	R6 = SEQSTAT;
	R6 <<= 26;
	R6 >>= 26;
	[I3++] = R6;
	R5 = 9;
	CC = R6 == R5;
	IF CC JUMP done;
	R5 = RETX;
	R5 += 2;
	RETX = R5;
done:
	RTX;
