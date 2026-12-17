// LoopSetup (p. 8-325); offsets relative to 0
lsetup (4, 8) lc0;
lsetup (0x1e, 0x7fe) lc1;
lsetup (4, 0x20) lc0 = p1;
lsetup (6, 0x40) lc1 = p5 >> 1;
.short 0xe0c0, 0x0c03 // expect: lsetup (0x6) lc0 = 0x3  (Rev 2.0, uimm10 in bits 19:10, p. 8-325)
.short 0xe0d0, 0x0006 // expect: lsetup (0xc) lc1 = 0xffffffff  (count field 0, p. 8-133)
.short 0xe0a2, 0x1405 // expect: lsetupz (0x4, 0xa) lc0 = p1  (Rev 2.0)
.short 0xe0f2, 0x2808 // expect: lsetuplez (0x4, 0x10) lc1 = p2 >> 1  (Rev 2.0)
