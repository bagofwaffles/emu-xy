# For the GDB stub tests (crates/gdb/tests/rsp.rs): a counted loop between two breakpoint
# sites, so a test can show that a continue from the first to the second runs the loop
# without stopping (exact traps, no silent steps). EMUEXCPT is the harness's end marker.
	.text
	.align 2
_start:
	R0 = 0;
first:
	R1 = 10;
again:
	R0 += 1;
	R1 += -1;
	CC = R1 == 0;
	IF !CC JUMP again;
last:
	R2 = R0;
	EMUEXCPT;
