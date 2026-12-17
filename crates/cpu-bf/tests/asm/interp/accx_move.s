# Moving the 8-bit A0.X/A1.X to a 32-bit register sign-extends (PRM p. 8-64, MvRegToReg: "All
# moves from smaller to larger registers are sign extended", example `r3 = a1.x`; p. 2-4).
# Found by the OS's fract self-test (fract_test.cpp:624), which checks a negative A1:0 product
# as A1.W == 0x80000001 and ~A1.X == 0.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R0 = 0xff (Z);
	A1 = A0 = 0;
	A1.X = R0.L;
	R2 = A1.X;				# 0xffffffff
	R1 = ~R2;				# 0, AZ set
	R1 = ASTAT;				# AZ is bit 0
	R0 = 0x7f (Z);
	A0.X = R0.L;
	R3 = A0.X;				# 0x7f
	R0 = 0x80 (Z);
	A0.X = R0.L;
	R4 = A0.X;				# 0xffffff80
	R5.L = A0.X;				# 0xff80 (MvAxXToDregL, unchanged)
	END
