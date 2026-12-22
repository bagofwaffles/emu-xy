# The timed wait-loop tests' memory set-up: the data CPLBs on (L1DM_DCTL.ENCPLB) with no
# entries, the default (L1DM_DCPLB_DFLT) granting supervisor and user access to L1 and system
# space without a miss exception and making system space write-back cacheable; SYSCFG.CCEN
# on. Clobbers P0 and R0.
	P0.H = 0x1fc0; P0.L = 0x0010;
	R0 = 0xff1 (Z);
	[P0] = R0;				# L1DM_DCPLB_DFLT
	P0.L = 0x0004;
	R0 = 2;
	[P0] = R0;				# L1DM_DCTL: ENCPLB
	CSYNC;
	R0 = SYSCFG;
	BITSET(R0, 1);
	SYSCFG = R0;
