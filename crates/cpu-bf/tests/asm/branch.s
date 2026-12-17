// BrCC (p. 8-244), UJump (p. 8-334), CallA (p. 8-251), Jump32 (p. 8-310); targets relative to 0
if cc jump 0x20;
if cc jump 0x3fe (bp);
if !cc jump -0x400; // expect: if !cc jump 0xfffffc00  (targets print as absolute addresses)
if !cc jump 0x10 (bp);
jump.s 0x7fe;
jump.s -0x1000; // expect: jump.s 0xfffff000
jump.l 0x123456;
jump.l -0x1000000; // expect: jump.l 0xff000000
call 0x3a0;
call -0x20; // expect: call 0xffffffe0
.short 0xdc00, 0x1234, 0x5678, 0x0000 // expect: jump.a 0x12345678  (p. 8-310)
.short 0xdc01, 0xffff, 0xff00, 0x0000 // expect: jump 0xffffff00  (p. 8-310, bimm32)
.short 0xde00, 0x0800, 0x1234, 0x0000 // expect: call.a 0x8001234  (p. 8-310)
.short 0xde01, 0x0001, 0x0000, 0x0000 // expect: call 0x10000  (p. 8-310)
