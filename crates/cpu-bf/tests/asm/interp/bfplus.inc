# Blackfin+ LSETUP forms the GNU assembler here does not know (PRM "LSETUP", Blackfin+ encodings;
# bit layout as decoded by the spec: second word IMM=15 REG=(12,14) LOP=(10,11) EOFF=(0,9)).
# The loop top of these forms is the instruction after the LSETUP.

# LSETUP (bot) LCunit = cnt   (ROP=10: 10-bit immediate count, split SOFF[3:0]:IMM:REG[2:0]:LOP[1:0])
.macro LSETUP_IMM unit, cnt, bot
1:	.short 0xe0c0 | (\unit << 4) | ((\cnt >> 6) & 0xf), ((((\cnt >> 5) & 1) << 15) | (((\cnt >> 2) & 7) << 12) | ((\cnt & 3) << 10) | ((\bot - 1b) >> 1))
.endm

# LSETUPZ (bot) LCunit = Ppreg   (LOP=01: the loop is skipped when the count is 0)
.macro LSETUPZ unit, preg, bot
1:	.short 0xe0a0 | (\unit << 4), ((\preg << 12) | (1 << 10) | ((\bot - 1b) >> 1))
.endm

# LSETUPLEZ (bot) LCunit = Ppreg   (LOP=10: skipped when the count is <= 0, signed)
.macro LSETUPLEZ unit, preg, bot
1:	.short 0xe0a0 | (\unit << 4), ((\preg << 12) | (2 << 10) | ((\bot - 1b) >> 1))
.endm

# End-of-program marker the harness recognises.
.macro END
	EMUEXCPT;
.endm
