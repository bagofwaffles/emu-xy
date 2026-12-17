// Multi-issue (Multi p. 8-326; "Issuing Parallel Instructions", pp. 8-351 to 8-357)
mnop || r1 = [i0++] || r3 = [i1++];
saa (r1:0, r3:2) || r0 = [i0++] || r2 = [i1++];
r5 = r3 +|- r4, r7 = r3 -|+ r4 (asr) || i0 += m0 (brev) || r1 = [i0];
a1 = r2.l * r1.l, a0 = r2.h * r1.h || r2.h = w[i2++] || [i3++] = r3;
r3.h = (a1 += r0.l * r1.h), r3.l = (a0 += r0.l * r1.l) || r0 = [p0++] || r1 = [i0];
r1 = pack (r1.h, r0.h) || [i0++] = r0 || r2.l = w[i2++];
r6 = (a0 += r3.h * r2.h) (fu) || i2 -= m0 || nop;
r0 = r1 + r2 (s) || p0 = [sp + 0x8] || nop;
r0 = r1 + r2 (s) || r3 = [fp - 0x10] || nop;
r4.l = r5.l + r6.h (ns) || [p1 ++ p2] = r7 || nop;
r0 = r1 << 2 (s) || r2 = w[p3 + 0x6] (x) || r4 = [i1++];
(r1, r0) = search r2 (lt) || r2 = [p0++] || nop;
.short 0xce82, 0xc605, 0xb1be, 0x0000 // expect: r3 = rot r5 by 0x0 || [fp + 0x18] = r6 || nop  (the form observed in firmware, see docs/decoder.md)
.short 0xcc19, 0x4202, 0x9213, 0x0000 // expect: r1 = r0 - r2 + ac0 - 1 (ns) || [p2++] = r3 || nop  (AddSubAC0 in a bundle)
