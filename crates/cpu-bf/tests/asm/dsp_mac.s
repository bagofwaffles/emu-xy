// Dsp32Mac (p. 8-264), Dsp32Mult (p. 8-285), NOP32 (p. 8-327)
mnop;
a0 = r1.l * r2.l;
a0 += r3.h * r4.l (is);
a0 -= r5.l * r6.h (fu);
a0 = r7.h * r0.h (w32);
a1 = r1.l * r2.h;
a1 += r3.h * r4.h (m);
a1 -= r5.l * r6.l (m, is);
a1 = r2.l * r3.l, a0 = r2.h * r3.h;
a1 += r4.l * r5.h (m), a0 -= r4.h * r5.l (fu);
r0.l = a0;
r1.l = (a0 = r2.l * r3.l);
r4.l = (a0 += r5.h * r6.h) (s2rnd);
r7.l = (a0 -= r0.l * r1.h) (t);
r2.h = a1;
r3.h = (a1 = r4.l * r5.l) (iss2);
r6.h = (a1 += r7.h * r0.l) (m, ih);
r1.h = a1, r1.l = a0;
r2.h = (a1 += r3.l * r4.l), r2.l = (a0 += r3.h * r4.h) (tfu);
a1 += r5.l * r6.l, r7.l = (a0 = r5.h * r6.h);
r0.h = (a1 -= r1.l * r2.l) (m), a0 += r1.h * r2.h (is);
r0 = a0;
r2 = (a0 = r3.l * r4.l);
r4 = (a0 += r5.l * r6.h) (iu);
r1 = a1;
r3 = (a1 = r4.h * r5.h) (s2rnd);
r1 = a1, r0 = a0;
r3 = (a1 += r4.l * r5.l), r2 = (a0 += r4.h * r5.h) (is);
r0.l = r1.l * r2.l;
r3.h = r4.h * r5.l (m, t);
r6.h = r7.l * r0.l, r6.l = r7.h * r0.h (iss2);
r0 = r1.l * r2.l;
r3 = r4.h * r5.h (m, is);
r5 = r6.l * r7.l, r4 = r6.h * r7.h (fu);
r0 = r1 * r2;
.short 0xc201, 0x000a // expect: a1:0 = r1 * r2  (Mac32, Rev 2.1, p. 8-285)
.short 0xc241, 0x080a // expect: a1:0 += r1 * r2 (is)
.short 0xc221, 0x2053 // expect: r1 = (a1:0 = r2 * r3) (t)  (M32MMOD1 has no default)
.short 0xc289, 0x3101 // expect: r5:4 = (a1:0 -= r0 * r1) (fu)
.short 0xc201, 0x3880 // expect: r2 = a1:0
.short 0xc209, 0x3880 // expect: r3:2 = a1:0
.short 0xc219, 0x2001 // expect: r1:0 = r0 * r1
.short 0xc351, 0x2001 // expect: r0 = r0 * r1 (m, is)
.short 0xc1a0, 0x0011 // expect: a1:0 = cmul (r2, r1)  (Mac32Cmplx, Rev 2.0, p. 8-266)
.short 0xc1e1, 0x0811 // expect: a1:0 += cmul (r2, r1*) (is)
.short 0xc1c2, 0x2051 // expect: r1 = (a1:0 = cmul (r2*, r1*)) (t)
.short 0xc1a8, 0x3891 // expect: r3:2 = cmul (r2, r1)
