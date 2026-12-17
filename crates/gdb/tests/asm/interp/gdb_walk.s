# For the GDB stub tests (crates/gdb/tests/rsp.rs): a short straight-line walk with 16- and
# 32-bit encodings and one taken branch, a store and a load, then EMUEXCPT (the harness's end
# marker), and a spin loop for the interrupt test. Every instruction has a label so the test
# can check the PC after each step.
	.text
	.align 2
_start:
i0:	R0 = 1;
i1:	R1.L = 0x1234;
i2:	R0 += 2;
i3:	JUMP.S over;
skipped:
	R0 = 99;
over:
i4:	R2 = R0 + R1;
i5:	P0.L = 0x0000;
i6:	P0.H = 0x1180;
i7:	[P0] = R2;
brk:
	R3 = [P0];
i9:	R3 += 1;
done:
	EMUEXCPT;
spin:
	JUMP.S spin;
