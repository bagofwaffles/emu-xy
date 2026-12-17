// LdSt and Ldp (pp. 8-314, 8-322), LdStII and LdpII (pp. 8-318, 8-322), LdStIIFP and LdpIIFP
// (pp. 8-319, 8-323), LdStPmod (p. 8-321), DspLdSt (p. 8-308), LdStIdxI (p. 8-320),
// LdImmHalf (p. 8-312), LdImm (p. 8-311), LdStAbs (p. 8-316), LdStExcl (p. 8-317), CacheCtrl (p. 8-250)
r0 = [p1++];
r2 = [p3--];
r4 = [p5];
p0 = [p1++];
p2 = [fp--];
sp = [p4];
r1 = w[p2++] (z);
r3 = w[p4--] (x);
r5 = w[sp] (z);
r6 = b[p0++] (z);
r7 = b[p1] (x);
[p2++] = r0;
[p3--] = p4;
[fp] = r5;
w[p0++] = r1;
w[p2] = r3;
b[p4--] = r5;
r0 = [p1 + 0x3c];
r2 = w[p3 + 0x1e] (z);
r4 = w[p5 + 0x2] (x);
p0 = [sp + 0x10];
[p1 + 0x4] = r6;
w[fp + 0xa] = r7;
[p2 + 0x8] = p3;
r0 = [fp - 0x4];
r1 = [fp - 0x80];
p2 = [fp - 0x20];
[fp - 0x44] = r3;
[fp - 0x8] = p4;
r0 = [p1 ++ p2];
r3.l = w[p4 ++ p5];
r6.h = w[p0 ++ sp];
r7 = w[p1 ++ p2] (z);
r1 = w[p2 ++ p3] (x);
[p4 ++ p5] = r2;
w[p0 ++ p1] = r3.l;
w[p2 ++ p3] = r4.h;
r5 = [p0];
.short 0x85c0 // expect: r7.h = w[p0]  (LdStPmod PTR = IDX, "functions as" w[p0], p. 8-174)
r0 = [i0++];
r1 = [i1--];
r2 = [i2];
r3 = [i3 ++ m0];
r4.l = w[i0++];
r5.h = w[i1--];
r6.l = w[i2];
[i0++] = r0;
[i1--] = r1;
[i2] = r2;
[i3 ++ m3] = r3;
w[i0++] = r4.l;
w[i1] = r5.h;
r0 = [p1 + 0x1000];
r2 = [p3 + -0x20000];
p4 = [p5 + 0x1fffc];
r6 = w[p0 + 0x8000] (z);
r7 = w[sp + -0x2] (x);
r0 = b[p1 + 0x7fff] (z);
r1 = b[fp + -0x8000] (x);
[p2 + 0x40] = r3;
[p4 + -0x4] = p5;
w[p0 + 0x2] = r6;
b[p1 + -0x1] = r7;
r0.l = 0x1234;
r1.h = 0xabcd;
p2.l = 0x10;
i3.h = 0x8000;
m0.l = 0xffff;
b1.h = 0x2;
l2.l = 0x3;
r3 = -0x7f00 (x);
p4 = 0x7fff (x);
r5 = 0xfffe (z);
fp = 0x8000 (z);
r0 = 0x12345678;
p5 = 0x11a00000;
i2 = 0x80000000;
l3 = 0x10 (x);
.short 0xda20, 0x0000, 0x0012, 0x0000 // expect: a0.x = 0x12  (GRP 100, p. 8-311)
.short 0xda21, 0x1234, 0x5678, 0x0000 // expect: a0.w = 0x12345678
.short 0xda26, 0x0000, 0x0001, 0x0000 // expect: astat = 0x1
.short 0xda27, 0x11a0, 0x0000, 0x0000 // expect: rets = 0x11a00000
.short 0xda30, 0x0000, 0x0004, 0x0000 // expect: lc0 = 0x4  (GRP 110, SYSREG2)
.short 0xda3a, 0x0000, 0x0000, 0x0000 // expect: syscfg = 0x0  (GRP 111, SYSREG3)
.short 0xd800, 0x3000, 0x1230, 0x0000 // expect: r0 = [0x30001230]
.short 0xd800, 0x1fc0, 0x0120, 0x0041 // expect: p1 = [0x1fc00120]
.short 0xd800, 0x8000, 0x0000, 0x0442 // expect: r2 = w[0x80000000] (x)
.short 0xd800, 0x8000, 0x0000, 0x0803 // expect: r3 = b[0x80000000] (z)
.short 0xd800, 0x8000, 0x0000, 0x0c04 // expect: r4.l = w[0x80000000]
.short 0xd800, 0x8000, 0x0000, 0x0c45 // expect: r5.h = w[0x80000000]
.short 0xd800, 0x2004, 0x0000, 0x0206 // expect: [0x20040000] = r6
.short 0xd800, 0x2004, 0x0000, 0x0247 // expect: [0x20040000] = fp
.short 0xd800, 0x2004, 0x0000, 0x0601 // expect: w[0x20040000] = r1
.short 0xd800, 0x2004, 0x0000, 0x0a02 // expect: b[0x20040000] = r2
.short 0xd800, 0x2004, 0x0000, 0x0e43 // expect: w[0x20040000] = r3.h
.short 0xec01, 0x0000 // expect: r1 = [p0] (excl)  (Rev 2.2, p. 8-317)
.short 0xec52, 0x0000 // expect: r2 = w[p2] (z, excl)
.short 0xed53, 0x0000 // expect: r3 = w[p2] (x, excl)
.short 0xeca4, 0x0000 // expect: r4 = b[p4] (z, excl)
.short 0xedb5, 0x0000 // expect: r5 = b[sp] (x, excl)
.short 0xecc6, 0x0000 // expect: r6.l = w[p0] (excl)
.short 0xedcf, 0x0000 // expect: r7.h = w[p1] (excl)
.short 0xee01, 0x0000 // expect: cc = ([p0] = r1) (excl)
.short 0xee52, 0x0000 // expect: cc = (w[p2] = r2) (excl)
.short 0xeea3, 0x0000 // expect: cc = (b[p4] = r3) (excl)
.short 0xeee4, 0x0000 // expect: cc = (w[p4] = r4.h) (excl)
.short 0xeff0, 0x0000 // expect: syncexcl
prefetch [p0];
flushinv [p1++];
flush [p2];
iflush [p3++];
