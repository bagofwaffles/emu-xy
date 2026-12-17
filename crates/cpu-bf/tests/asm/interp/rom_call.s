# ROM services in the run (`tests/rom_in_run.rs`): a loop in IVG15 that calls a
# "ROM routine" at `rom_fn`, an address the test's Rom trap slot holds and whose service the test
# installs (the code there never runs while the slot holds it: it would give R0 = -1). The
# service can raise IVG14 (its handler counts in R7), ask for a stop, or decline. Between the
# calls: a static CALL to RAM code, a hardware loop, a CYCLES read and an MMR access, so that
# each kind of block end meets a call returning from the ROM.
	.include "bfplus.inc"
	.text
	.align 2
_start:
	R0 = 0; R1 = 0; R2 = 0; R3 = 0; R4 = 0; R5 = 0; R6 = 0; R7 = 0;
	R0 = SYSCFG;
	BITSET (R0, 1);				# CCEN: CYCLES counts (the service logs it)
	SYSCFG = R0;
	P0.H = 0x1fc0; P0.L = 0x2000;		# EVT base
	P1.H = main; P1.L = main;
	[P0 + 60] = P1;				# EVT15
	P1.H = isr14; P1.L = isr14;
	[P0 + 56] = P1;				# EVT14
	R0 = 0xc000 (Z);			# IMASK: IVG14, IVG15
	STI R0;
	RAISE 15;
	P1.H = spin; P1.L = spin;
	RETI = P1;
	RTI;
spin:	JUMP spin;
main:
	[--SP] = RETI;				# enable nesting
	R0 = 3; R1 = 0; R5 = 0;
	P2 = 3;
	P5.H = 0x1fc0; P5.L = 0x2104;		# IMASK, a core MMR
again:
	R1 += 1;
	CALL rom_fn;				# served: R0 = R0 * 3 + R1
	R5 = R5 + R0;
	CALL ram_fn;
	LSETUP (top, bot) LC0 = P2;
top:	R3 = R3 + R1;
	R4 = R0;
bot:	CALL rom_fn;				# a call at a loop bottom
	R6 = CYCLES;
	R2 = [P5];
	CALL rom_fn;
	JUMP again;
ram_fn:
	[--SP] = RETS;
	R4 = R4 + R1;
	CALL rom_fn;				# a call from a callee: RETS back into it
	RETS = [SP++];
	RTS;
rom_fn:
	R0 = -1;
	RTS;
isr14:
	R7 += 1;
	RTI;
