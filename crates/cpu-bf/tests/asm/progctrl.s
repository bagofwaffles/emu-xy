// ProgCtrl (p. 8-328), NOP16 (p. 8-327)
nop;
rts;
rti;
rtx;
rtn;
rte;
idle;
csync;
ssync;
emuexcpt;
cli r3;
sti r4;
jump (p0);
call (p1);
call (pc + p2);
jump (pc + p3);
raise 5;
excpt 15;
testset (p5);
.short 0x00c2 // expect: sti idle r2  (Rev 2.1.1, p. 8-328)
