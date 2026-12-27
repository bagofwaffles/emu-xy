/* Instructions of the flash, worked out once.  Part of armv7m.c.

   Each half word of the flash has a record that says what the instruction
   there does: a form, registers and a constant.  The common forms are done
   here from the record; the others go to exec16 and exec32, which know them
   all, and so does everything inside of an IT block.  The state after each
   instruction is that of step ().  arm/ops_test.c compares the two. */

enum form
{
  F_NEW,                        /* not worked out yet */
  F_STEP,                       /* by step () */
  F_EXEC16, F_EXEC32,           /* by exec16 and exec32; IMM: the half words */
  F_NOP,
  /* without the flags: D = ... */
  F_MOV_I, F_MOV, F_MVN, F_MOVT,
  F_ADD_I, F_RSB_I, F_AND_I, F_ORR_I, F_EOR_I,
  F_ADD, F_SUB, F_AND, F_ORR, F_EOR, F_BIC,             /* with M << IMM */
  F_LSL_I, F_LSR_I, F_ASR_I,
  F_SXTB, F_SXTH, F_UXTB, F_UXTH, F_UBFX, F_MUL, F_MLA,
  /* with them */
  F_MOVS_I, F_MOVS, F_MVNS,
  F_LSLS_I, F_LSRS_I, F_ASRS_I, F_LSLS, F_LSRS,
  F_ADDS_I, F_SUBS_I, F_CMP_I, F_ANDS_I, F_TST_I,       /* S, the last two: the carry, 2 = stays */
  F_ADDS, F_SUBS, F_CMP, F_RSBS, F_MULS,                /* with M << IMM */
  F_ANDS, F_ORRS, F_EORS, F_BICS, F_TST,
  /* memory: at N + IMM, or at N + (M << IMM) */
  F_LDR_LIT,
  F_LDR_I, F_LDRH_I, F_LDRB_I, F_LDRSH_I, F_LDRSB_I, F_STR_I, F_STRH_I, F_STRB_I,
  F_LDR, F_LDRH, F_LDRB, F_LDRSH, F_LDRSB, F_STR, F_STRH, F_STRB,
  F_LDRD, F_STRD,                                       /* D and M */
  F_LDM, F_STM, F_STMDB,                                /* IMM: the registers, S: N follows */
  /* to IMM, but for BX and BLX: to M */
  F_B, F_BCOND, F_CBZ, F_CBNZ, F_BL, F_BX, F_BLX, F_TBB, F_TBH,
  F_MRS_PRIMASK, F_MSR_PRIMASK
};

struct arm_op
{
  uint32_t form : 8, d : 4, n : 4, m : 4, s : 2;
  uint32_t len : 3;             /* 2 or 4 */
  uint32_t cost : 2;            /* cycles, without those of a branch that is taken */
  uint32_t imm;
};

/* A shift of a register operand by a constant to the left, which leaves the
   carry alone when nothing asks for it.  */
static int
plain_shift (uint32_t hw2, uint32_t *amount)
{
  *amount = ((hw2 >> 12) & 7) << 2 | ((hw2 >> 6) & 3);
  return (hw2 & 0x30) == 0;
}

static struct arm_op
work_out16 (uint32_t op, uint32_t pc)
{
  const uint32_t d = op & 7, m = (op >> 3) & 7, d8 = (op >> 8) & 7, imm5 = (op >> 6) & 31, imm8 = op & 0xff;
  struct arm_op o = { .form = F_EXEC16, .imm = op, .len = 2, .cost = is_load16 (op) ? 2 : 1 };
#define OP(f, ...) (o = (struct arm_op){ .form = f, .len = 2, .cost = o.cost, __VA_ARGS__ })
  switch (op >> 11)
    {
    case 0: OP (imm5 ? F_LSLS_I : F_MOVS, .d = d, .m = m, .imm = imm5); break;
    case 1: if (imm5) OP (F_LSRS_I, .d = d, .m = m, .imm = imm5); break;
    case 2: if (imm5) OP (F_ASRS_I, .d = d, .m = m, .imm = imm5); break;
    case 3:
      if (op & 0x400)
        OP (op & 0x200 ? F_SUBS_I : F_ADDS_I, .d = d, .n = m, .imm = imm5 & 7);
      else
        OP (op & 0x200 ? F_SUBS : F_ADDS, .d = d, .n = m, .m = imm5 & 7);
      break;
    case 4: OP (F_MOVS_I, .d = d8, .imm = imm8); break;
    case 5: OP (F_CMP_I, .n = d8, .imm = imm8); break;
    case 6: OP (F_ADDS_I, .d = d8, .n = d8, .imm = imm8); break;
    case 7: OP (F_SUBS_I, .d = d8, .n = d8, .imm = imm8); break;
    case 8:
      if (op & 0x400)
        {
          const uint32_t hd = d | ((op >> 4) & 8), hm = (op >> 3) & 15;
          if (hm == 15 || (hd == 15 && (op & 0x300) != 0x300))
            break;
          switch ((op >> 8) & 3)
            {
            case 0: OP (F_ADD, .d = hd, .n = hd, .m = hm); break;
            case 1: OP (F_CMP, .n = hd, .m = hm); break;
            case 2: OP (F_MOV, .d = hd, .m = hm); break;
            default: OP (op & 0x80 ? F_BLX : F_BX, .m = hm); break;
            }
        }
      else
        switch ((op >> 6) & 15)
          {
          case 0: OP (F_ANDS, .d = d, .n = d, .m = m); break;
          case 1: OP (F_EORS, .d = d, .n = d, .m = m); break;
          case 2: OP (F_LSLS, .d = d, .n = d, .m = m); break;
          case 3: OP (F_LSRS, .d = d, .n = d, .m = m); break;
          case 8: OP (F_TST, .n = d, .m = m); break;
          case 9: OP (F_RSBS, .d = d, .m = m); break;
          case 10: OP (F_CMP, .n = d, .m = m); break;
          case 12: OP (F_ORRS, .d = d, .n = d, .m = m); break;
          case 13: OP (F_MULS, .d = d, .n = d, .m = m); break;
          case 14: OP (F_BICS, .d = d, .n = d, .m = m); break;
          case 15: OP (F_MVNS, .d = d, .m = m); break;
          }
      break;
    case 9: OP (F_LDR_LIT, .d = d8, .imm = ((pc + 4) & ~3u) + imm8 * 4); break;
    case 10: case 11:
      {
        static const uint8_t f[8] = { F_STR, F_STRH, F_STRB, F_LDRSB, F_LDR, F_LDRH, F_LDRB, F_LDRSH };
        OP (f[(op >> 9) & 7], .d = d, .n = m, .m = imm5 & 7);
        break;
      }
    case 12: OP (F_STR_I, .d = d, .n = m, .imm = imm5 * 4); break;
    case 13: OP (F_LDR_I, .d = d, .n = m, .imm = imm5 * 4); break;
    case 14: OP (F_STRB_I, .d = d, .n = m, .imm = imm5); break;
    case 15: OP (F_LDRB_I, .d = d, .n = m, .imm = imm5); break;
    case 16: OP (F_STRH_I, .d = d, .n = m, .imm = imm5 * 2); break;
    case 17: OP (F_LDRH_I, .d = d, .n = m, .imm = imm5 * 2); break;
    case 18: OP (F_STR_I, .d = d8, .n = 13, .imm = imm8 * 4); break;
    case 19: OP (F_LDR_I, .d = d8, .n = 13, .imm = imm8 * 4); break;
    case 20: OP (F_MOV_I, .d = d8, .imm = ((pc + 4) & ~3u) + imm8 * 4); break;
    case 21: OP (F_ADD_I, .d = d8, .n = 13, .imm = imm8 * 4); break;
    case 22: case 23:
      if ((op & 0xff00) == 0xb000)
        OP (F_ADD_I, .d = 13, .n = 13, .imm = op & 0x80 ? -((op & 0x7f) * 4) : (op & 0x7f) * 4);
      else if ((op & 0xf500) == 0xb100)
        OP (op & 0x800 ? F_CBNZ : F_CBZ, .n = d, .imm = pc + 4 + (((op >> 9) & 1) << 6 | ((op >> 3) & 31) << 1));
      else if ((op & 0xff00) == 0xb200)
        {
          static const uint8_t f[4] = { F_SXTH, F_SXTB, F_UXTH, F_UXTB };
          OP (f[(op >> 6) & 3], .d = d, .m = m);
        }
      else if ((op & 0xfe00) == 0xb400)
        OP (F_STMDB, .n = 13, .s = 1, .imm = imm8 | (op & 0x100) << 6);
      else if ((op & 0xfe00) == 0xbc00)
        OP (F_LDM, .n = 13, .s = 1, .imm = imm8 | (op & 0x100) << 7);
      else if (op == 0xbf00)
        OP (F_NOP, 0);
      break;
    case 26: case 27:
      if ((op & 0xf00) < 0xe00)
        OP (F_BCOND, .d = (op >> 8) & 15, .imm = pc + 4 + (sext (imm8, 8) << 1));
      break;
    case 28: OP (F_B, .imm = pc + 4 + (sext (op & 0x7ff, 11) << 1)); break;
    }
#undef OP
  return o;
}

static struct arm_op
work_out32 (uint32_t hw1, uint32_t hw2, uint32_t pc)
{
  const uint32_t n = hw1 & 15, d = (hw2 >> 8) & 15, t = hw2 >> 12, m = hw2 & 15, s = (hw1 >> 4) & 1;
  struct arm_op o = { .form = F_EXEC32, .imm = hw1 << 16 | hw2, .len = 4, .cost = 2 };
  uint32_t shift;
#define OP(f, ...) (o = (struct arm_op){ .form = f, .len = 4, .cost = 2, __VA_ARGS__ })
  if ((hw1 & 0xfe40) == 0xe800)
    {
      /* load and store multiple */
      const uint32_t w = (hw1 >> 5) & 1;
      if (n == 15 || !hw2)
        return o;
      if ((hw1 & 0x190) == 0x90 && !(w && (hw2 >> n & 1)))
        OP (F_LDM, .n = n, .s = w, .imm = hw2);
      else if (!(hw2 >> 15) && (hw1 & 0x190) == 0x80)
        OP (F_STM, .n = n, .s = w, .imm = hw2);
      else if (!(hw2 >> 15) && (hw1 & 0x190) == 0x100)
        OP (F_STMDB, .n = n, .s = w, .imm = hw2);
    }
  else if ((hw1 & 0xfff0) == 0xe8d0 && (hw2 & 0xffe0) == 0xf000)
    {
      if (m != 15)
        OP (hw2 & 0x10 ? F_TBH : F_TBB, .n = n, .m = m);
    }
  else if ((hw1 & 0xff60) == 0xe940 && n != 15 && t != 15 && d != 15)
    /* a pair of registers, no write-back */
    OP (s ? F_LDRD : F_STRD, .d = t, .m = d, .n = n, .imm = hw1 & 0x80 ? (hw2 & 0xff) * 4 : -((hw2 & 0xff) * 4));
  else if ((hw1 & 0xfe00) == 0xea00)
    {
      /* a register, shifted */
      const int plain = plain_shift (hw2, &shift);
      if (m == 15)
        return o;
      switch ((hw1 >> 5) & 15)
        {
        case 0:
          if (plain && n != 15 && d != 15 && !s) OP (F_AND, .d = d, .n = n, .m = m, .imm = shift);
          else if (plain && !shift && n != 15 && s) OP (d == 15 ? F_TST : F_ANDS, .d = d, .n = n, .m = m);
          break;
        case 1: if (plain && n != 15 && d != 15 && !s) OP (F_BIC, .d = d, .n = n, .m = m, .imm = shift); break;
        case 2:
          if (d == 15)
            break;
          if (n != 15)
            {
              if (plain && !s) OP (F_ORR, .d = d, .n = n, .m = m, .imm = shift);
              else if (plain && !shift) OP (F_ORRS, .d = d, .n = n, .m = m);
            }
          else if (plain && !shift)
            OP (s ? F_MOVS : F_MOV, .d = d, .m = m);
          else if (plain)
            OP (s ? F_LSLS_I : F_LSL_I, .d = d, .m = m, .imm = shift);
          else if ((hw2 & 0x30) == 0x10 && shift)
            OP (s ? F_LSRS_I : F_LSR_I, .d = d, .m = m, .imm = shift);
          else if ((hw2 & 0x30) == 0x20 && shift)
            OP (s ? F_ASRS_I : F_ASR_I, .d = d, .m = m, .imm = shift);
          break;
        case 3: if (plain && !shift && n == 15 && d != 15 && !s) OP (F_MVN, .d = d, .m = m); break;
        case 4: if (plain && n != 15 && d != 15 && !s) OP (F_EOR, .d = d, .n = n, .m = m, .imm = shift); break;
        case 8: if (plain && n != 15 && d != 15) OP (s ? F_ADDS : F_ADD, .d = d, .n = n, .m = m, .imm = shift); break;
        case 13:
          if (!plain || n == 15)
            break;
          if (d == 15) OP (F_CMP, .n = n, .m = m, .imm = shift);
          else OP (s ? F_SUBS : F_SUB, .d = d, .n = n, .m = m, .imm = shift);
          break;
        }
    }
  else if ((hw1 & 0xfa00) == 0xf000 && !(hw2 & 0x8000))
    {
      /* a constant */
      int carry;
      const uint32_t imm12 = ((hw1 >> 10) & 1) << 11 | ((hw2 >> 12) & 7) << 8 | (hw2 & 0xff);
      const uint32_t imm = thumb_expand_imm_c (imm12, 2, &carry), opc = (hw1 >> 5) & 15;
      if (n == 15)
        {
          if (d != 15 && !s && opc == 2) OP (F_MOV_I, .d = d, .imm = imm);
          else if (d != 15 && !s && opc == 3) OP (F_MOV_I, .d = d, .imm = ~imm);
          return o;
        }
      if (d == 15)
        {
          if (opc == 0) OP (F_TST_I, .n = n, .imm = imm, .s = carry);
          else if (opc == 13) OP (F_CMP_I, .n = n, .imm = imm);
          return o;
        }
      switch (opc)
        {
        case 0: OP (s ? F_ANDS_I : F_AND_I, .d = d, .n = n, .imm = imm, .s = carry); break;
        case 1: OP (s ? F_ANDS_I : F_AND_I, .d = d, .n = n, .imm = ~imm, .s = carry); break;
        case 2: if (!s) OP (F_ORR_I, .d = d, .n = n, .imm = imm); break;
        case 4: if (!s) OP (F_EOR_I, .d = d, .n = n, .imm = imm); break;
        case 8: OP (s ? F_ADDS_I : F_ADD_I, .d = d, .n = n, .imm = imm); break;
        case 13:
          if (s) OP (F_SUBS_I, .d = d, .n = n, .imm = imm);
          else OP (F_ADD_I, .d = d, .n = n, .imm = -imm);
          break;
        case 14: if (!s) OP (F_RSB_I, .d = d, .n = n, .imm = imm); break;
        }
    }
  else if ((hw1 & 0xfa00) == 0xf200 && !(hw2 & 0x8000))
    {
      const uint32_t imm12 = ((hw1 >> 10) & 1) << 11 | ((hw2 >> 12) & 7) << 8 | (hw2 & 0xff);
      if (d == 15)
        return o;
      switch ((hw1 >> 4) & 31)
        {
        case 0x00:
          if (n == 15) OP (F_MOV_I, .d = d, .imm = ((pc + 4) & ~3u) + imm12);
          else OP (F_ADD_I, .d = d, .n = n, .imm = imm12);
          break;
        case 0x0a:
          if (n == 15) OP (F_MOV_I, .d = d, .imm = ((pc + 4) & ~3u) - imm12);
          else OP (F_ADD_I, .d = d, .n = n, .imm = -imm12);
          break;
        case 0x04: OP (F_MOV_I, .d = d, .imm = n << 12 | imm12); break;
        case 0x0c: OP (F_MOVT, .d = d, .imm = (n << 12 | imm12) << 16); break;
        case 0x1c:
          if (n != 15)
            OP (F_UBFX, .d = d, .n = n, .imm = (((hw2 >> 12) & 7) << 2 | ((hw2 >> 6) & 3)) << 8 | (31 - (hw2 & 31)));
          break;
        }
    }
  else if ((hw1 & 0xf800) == 0xf000 && (hw2 & 0xd000) == 0x8000)
    {
      if ((hw1 & 0x380) != 0x380)
        {
          const uint32_t imm = ((hw1 >> 10) & 1) << 20 | ((hw2 >> 11) & 1) << 19 | ((hw2 >> 13) & 1) << 18
                               | (hw1 & 0x3f) << 12 | (hw2 & 0x7ff) << 1;
          OP (F_BCOND, .d = (hw1 >> 6) & 15, .imm = pc + 4 + sext (imm, 21));
        }
      else if ((hw1 & 0x7e0) == 0x3a0)
        OP (F_NOP, 0);
      else if ((hw1 & 0x7e0) == 0x3e0 && (hw2 & 0xff) == 16 && d != 15)
        OP (F_MRS_PRIMASK, .d = d);
      else if ((hw1 & 0x7e0) == 0x380 && (hw2 & 0xff) == 16 && n != 15)
        OP (F_MSR_PRIMASK, .n = n);
    }
  else if ((hw1 & 0xf800) == 0xf000 && (hw2 & 0x9000) == 0x9000)
    {
      const uint32_t sign = (hw1 >> 10) & 1, i1 = !((hw2 >> 13 & 1) ^ sign), i2 = !((hw2 >> 11 & 1) ^ sign);
      const uint32_t imm = sign << 24 | i1 << 23 | i2 << 22 | (hw1 & 0x3ff) << 12 | (hw2 & 0x7ff) << 1;
      OP (hw2 & 0x4000 ? F_BL : F_B, .imm = pc + 4 + sext (imm, 25));
    }
  else if ((hw1 & 0xfe00) == 0xf800 && (hw1 & 0x60) != 0x60 && !((hw1 & 0x100) && ((hw1 & 0x10) == 0 || (hw1 & 0x60) == 0x40)))
    {
      /* one register from or to memory */
      static const uint8_t with_imm[2][2][3] = { { { F_STRB_I, F_STRH_I, F_STR_I }, { F_LDRB_I, F_LDRH_I, F_LDR_I } },
                                                 { { 0, 0, 0 }, { F_LDRSB_I, F_LDRSH_I, 0 } } };
      static const uint8_t with_reg[2][2][3] = { { { F_STRB, F_STRH, F_STR }, { F_LDRB, F_LDRH, F_LDR } },
                                                 { { 0, 0, 0 }, { F_LDRSB, F_LDRSH, 0 } } };
      const uint32_t size = (hw1 >> 5) & 3, sign = (hw1 >> 8) & 1;
      if (t == 15)
        return o;
      if (n == 15)
        {
          if (s && size == 2)
            OP (F_LDR_LIT, .d = t, .imm = ((pc + 4) & ~3u) + (hw1 & 0x80 ? hw2 & 0xfff : -(hw2 & 0xfff)));
        }
      else if (hw1 & 0x80)
        OP (with_imm[sign][s][size], .d = t, .n = n, .imm = hw2 & 0xfff);
      else if (!(hw2 & 0xfc0))
        {
          if (m != 15)
            OP (with_reg[sign][s][size], .d = t, .n = n, .m = m, .imm = (hw2 >> 4) & 3);
        }
      else if ((hw2 & 0xd00) == 0xc00)
        OP (with_imm[sign][s][size], .d = t, .n = n, .imm = hw2 & 0x200 ? hw2 & 0xff : -(hw2 & 0xff));
    }
  else if ((hw1 & 0xff80) == 0xfa00 && (hw2 & 0xf0f0) == 0xf080 && n == 15 && d != 15 && m != 15)
    {
      static const uint8_t f[8] = { F_SXTH, F_UXTH, 0, 0, F_SXTB, F_UXTB, 0, 0 };
      if (f[(hw1 >> 4) & 7])
        OP (f[(hw1 >> 4) & 7], .d = d, .m = m);
    }
  else if ((hw1 & 0xfff0) == 0xfb00 && !(hw2 & 0x30) && n != 15 && d != 15 && m != 15)
    OP (t == 15 ? F_MUL : F_MLA, .d = d, .n = n, .m = m, .imm = t);
#undef OP
  return o;
}

static struct arm_op
work_out (const armcpu_t *c, uint32_t pc)
{
  uint32_t hw1;
  if (pc >= c->flash_size - 3)
    return (struct arm_op){ .form = F_STEP };
  hw1 = load (c->flash + pc, 2);
  if ((hw1 & 0xe000) != 0xe000 || !(hw1 & 0x1800))
    return work_out16 (hw1, pc);
  if (pc + 2 >= c->flash_size - 3)
    return (struct arm_op){ .form = F_STEP };
  return work_out32 (hw1, load (c->flash + pc + 2, 2), pc);
}

/* One more than there are half words: code that runs over the end gets there.  */
static struct arm_op *
make_ops (const armcpu_t *c)
{
  return calloc (c->flash_size / 2 + 1, sizeof (struct arm_op));
}

void
arm_flash_changed (armcpu_t *c, uint32_t from, uint32_t size)
{
  const uint32_t first = from >> 1, last = (from + size - 1) >> 1;
  uint32_t i;
  if (c->ops && size)
    for (i = first ? first - 1 : 0; i <= last && i < c->flash_size / 2; i++)
      c->ops[i].form = F_NEW;
}

#define FLAGS_NZ (XPSR_N | XPSR_Z)
#define FLAGS_ALL (XPSR_N | XPSR_Z | XPSR_C | XPSR_V)
#define IT_STATE (3u << 25 | 0x3fu << 10)

static inline uint32_t
nz_of (uint32_t v)
{
  return (v & XPSR_N) | (v ? 0 : XPSR_Z);
}

static inline uint32_t
flags_add (uint32_t x, uint32_t a, uint32_t b)
{
  const uint32_t v = a + b;
  return (x & ~FLAGS_ALL) | nz_of (v) | (v < a ? XPSR_C : 0) | (((a ^ v) & (b ^ v)) >> 31) << 28;
}

static inline uint32_t
flags_sub (uint32_t x, uint32_t a, uint32_t b)
{
  const uint32_t v = a - b;
  return (x & ~FLAGS_ALL) | nz_of (v) | (a >= b ? XPSR_C : 0) | (((a ^ b) & (a ^ v)) >> 31) << 28;
}

static inline uint32_t
flags_nz (uint32_t x, uint32_t v)
{
  return (x & ~FLAGS_NZ) | nz_of (v);
}

static inline uint32_t
flags_nzc (uint32_t x, uint32_t v, uint32_t carry)
{
  return (x & ~(FLAGS_NZ | XPSR_C)) | nz_of (v) | carry << 29;
}

static inline int
holds (uint32_t x, uint32_t cond)
{
  /* the condition codes of the ARMv7-M reference manual, for each a bit for each state of N Z C V */
  static const uint16_t when[16] =
  {
    0xf0f0, 0x0f0f, 0xcccc, 0x3333, 0xff00, 0x00ff, 0xaaaa, 0x5555,
    0x0c0c, 0xf3f3, 0xaa55, 0x55aa, 0x0a05, 0xf5fa, 0xffff, 0xffff
  };
  return when[cond] >> (x >> 28) & 1;
}

/* Until the time is over, the core sleeps or halts.  PC, the flags and the
   counters are kept here and put into C before anybody else looks.  */
static void
run_ops (armcpu_t *c, uint64_t until)
{
  uint32_t *const r = c->r;
  const uint8_t *const flash = c->flash;
  const uint32_t flash_end = c->flash_size - 3, ram_end = c->ram_size - 3;
  struct arm_op *const ops = c->ops;
  uint8_t *const ram = c->ram, *const ram_w = c->ram_w;
  uint64_t cycles, insns;
  uint32_t pc, x;
  int left;                     /* somebody else was asked: look at everything again */

#define PUT() (r[15] = pc, c->xpsr = x, c->cycles = cycles, c->insns = insns)
#define GET_COUNTS() (x = c->xpsr, cycles = c->cycles, insns = c->insns)
#define GET() (pc = r[15], GET_COUNTS ())
#define READ(addr, size) \
  ({ \
    const uint32_t a_ = (addr); \
    uint32_t v_; \
    if (a_ - RAM_BASE < ram_end) \
      v_ = load (ram + (a_ - RAM_BASE), size); \
    else if (a_ < flash_end) \
      v_ = load (flash + a_, size); \
    else \
      { \
        PUT (); \
        v_ = rd_far (c, a_, size); \
        GET_COUNTS (); \
        left = 1; \
      } \
    v_; \
  })
#define WRITE(addr, val, size, type) \
  do { \
    const uint32_t a_ = (addr), v_ = (val); \
    if (a_ - RAM_BASE < ram_end && ram_w) \
      { \
        const type t_ = (type)v_; \
        memcpy (ram_w + (a_ - RAM_BASE), &t_, size); \
      } \
    else \
      { \
        PUT (); \
        wr_far (c, a_, v_, size); \
        GET_COUNTS (); \
        left = 1; \
      } \
  } while (0)
#define D r[o->d]
#define N r[o->n]
#define M r[o->m]
#define MS (r[o->m] << o->imm)

  GET ();
  for (;;)
    {
      if (cycles >= until || c->halted || c->sleeping)
        break;
      if (c->look)
        {
          const int exc = pending_best (c);
          c->look = 0;
          if (exc >= 0)
            {
              PUT ();
              exc_enter (c, exc);
              GET ();
            }
        }
      if ((x & IT_STATE) || pc >= flash_end)
        {
          PUT ();
          step (c);
          GET ();
          continue;
        }
      left = c->look;           /* an exception that was just taken: look again after its first instruction */
      do
        {
          struct arm_op *o = &ops[pc >> 1];
          uint32_t to;
        again:
          switch ((enum form)o->form)
            {
            case F_NEW: *o = work_out (c, pc); goto again;
            case F_STEP: PUT (); step (c); GET (); left = 1; continue;
            case F_EXEC16:
              PUT ();
              c->in_it = 0;
              exec16 (c, o->imm, pc);
              c->cycles += o->cost + (r[15] != pc + 2);
              c->insns++;
              GET ();
              left = 1;
              continue;
            case F_EXEC32:
              PUT ();
              c->in_it = 0;
              exec32 (c, o->imm >> 16, o->imm & 0xffff, pc);
              c->cycles += r[15] == pc + 4 ? 2 : 3;
              c->insns++;
              GET ();
              left = 1;
              continue;
            case F_NOP: break;

            case F_MOV_I: D = o->imm; break;
            case F_MOV: D = M; break;
            case F_MVN: D = ~M; break;
            case F_MOVT: D = (D & 0xffff) | o->imm; break;
            case F_ADD_I: D = N + o->imm; break;
            case F_RSB_I: D = o->imm - N; break;
            case F_AND_I: D = N & o->imm; break;
            case F_ORR_I: D = N | o->imm; break;
            case F_EOR_I: D = N ^ o->imm; break;
            case F_ADD: D = N + MS; break;
            case F_SUB: D = N - MS; break;
            case F_AND: D = N & MS; break;
            case F_ORR: D = N | MS; break;
            case F_EOR: D = N ^ MS; break;
            case F_BIC: D = N & ~MS; break;
            case F_LSL_I: D = MS; break;
            case F_LSR_I: D = M >> o->imm; break;
            case F_ASR_I: D = (uint32_t)((int32_t)M >> o->imm); break;
            case F_SXTB: D = (uint32_t)(int8_t)M; break;
            case F_SXTH: D = (uint32_t)(int16_t)M; break;
            case F_UXTB: D = (uint8_t)M; break;
            case F_UXTH: D = (uint16_t)M; break;
            case F_UBFX: D = (N >> (o->imm >> 8)) & (0xffffffffu >> (o->imm & 31)); break;
            case F_MUL: D = N * M; break;
            case F_MLA: D = r[o->imm] + N * M; break;

            case F_MOVS_I: D = o->imm; x = flags_nz (x, o->imm); break;
            case F_MOVS: D = M; x = flags_nz (x, D); break;
            case F_MVNS: D = ~M; x = flags_nz (x, D); break;
            case F_LSLS_I: { const uint32_t v = M; D = v << o->imm; x = flags_nzc (x, D, v >> (32 - o->imm) & 1); break; }
            case F_LSRS_I: { const uint32_t v = M; D = v >> o->imm; x = flags_nzc (x, D, v >> (o->imm - 1) & 1); break; }
            case F_ASRS_I:
              {
                const uint32_t v = M;
                D = (uint32_t)((int32_t)v >> o->imm);
                x = flags_nzc (x, D, v >> (o->imm - 1) & 1);
                break;
              }
            case F_LSLS: case F_LSRS:
              {
                int carry;
                const uint32_t v = shift_c (N, o->form == F_LSLS ? SRT_LSL : SRT_LSR, M & 0xff, x >> 29 & 1, &carry);
                D = v;
                x = flags_nzc (x, v, carry);
                break;
              }
            case F_ADDS_I: { const uint32_t a = N; D = a + o->imm; x = flags_add (x, a, o->imm); break; }
            case F_SUBS_I: { const uint32_t a = N; D = a - o->imm; x = flags_sub (x, a, o->imm); break; }
            case F_CMP_I: x = flags_sub (x, N, o->imm); break;
            case F_ANDS_I: case F_TST_I:
              {
                const uint32_t v = N & o->imm;
                x = o->s == 2 ? flags_nz (x, v) : flags_nzc (x, v, o->s);
                if (o->form == F_ANDS_I)
                  D = v;
                break;
              }
            case F_ADDS: { const uint32_t a = N, b = MS; D = a + b; x = flags_add (x, a, b); break; }
            case F_SUBS: { const uint32_t a = N, b = MS; D = a - b; x = flags_sub (x, a, b); break; }
            case F_CMP: x = flags_sub (x, N, MS); break;
            case F_RSBS: { const uint32_t b = M; D = -b; x = flags_sub (x, 0, b); break; }
            case F_MULS: D = N * M; x = flags_nz (x, D); break;
            case F_ANDS: D = N & M; x = flags_nz (x, D); break;
            case F_ORRS: D = N | M; x = flags_nz (x, D); break;
            case F_EORS: D = N ^ M; x = flags_nz (x, D); break;
            case F_BICS: D = N & ~M; x = flags_nz (x, D); break;
            case F_TST: x = flags_nz (x, N & M); break;

            case F_LDR_LIT: D = READ (o->imm, 4); break;
            case F_LDR_I: D = READ (N + o->imm, 4); break;
            case F_LDRH_I: D = READ (N + o->imm, 2); break;
            case F_LDRB_I: D = READ (N + o->imm, 1); break;
            case F_LDRSH_I: D = (uint32_t)(int16_t)READ (N + o->imm, 2); break;
            case F_LDRSB_I: D = (uint32_t)(int8_t)READ (N + o->imm, 1); break;
            case F_STR_I: WRITE (N + o->imm, D, 4, uint32_t); break;
            case F_STRH_I: WRITE (N + o->imm, D, 2, uint16_t); break;
            case F_STRB_I: WRITE (N + o->imm, D, 1, uint8_t); break;
            case F_LDR: D = READ (N + MS, 4); break;
            case F_LDRH: D = READ (N + MS, 2); break;
            case F_LDRB: D = READ (N + MS, 1); break;
            case F_LDRSH: D = (uint32_t)(int16_t)READ (N + MS, 2); break;
            case F_LDRSB: D = (uint32_t)(int8_t)READ (N + MS, 1); break;
            case F_STR: WRITE (N + MS, D, 4, uint32_t); break;
            case F_STRH: WRITE (N + MS, D, 2, uint16_t); break;
            case F_STRB: WRITE (N + MS, D, 1, uint8_t); break;
            case F_LDRD:
              {
                const uint32_t a = N + o->imm;
                D = READ (a, 4);
                M = READ (a + 4, 4);
                break;
              }
            case F_STRD:
              {
                const uint32_t a = N + o->imm;
                WRITE (a, D, 4, uint32_t);
                WRITE (a + 4, M, 4, uint32_t);
                break;
              }
            case F_LDM:
              {
                uint32_t list = o->imm & 0x7fff, a = N;
                for (; list; list &= list - 1, a += 4)
                  r[__builtin_ctz (list)] = READ (a, 4);
                if (!(o->imm & 0x8000))
                  {
                    if (o->s)
                      N = a;
                    break;
                  }
                to = READ (a, 4);
                if (o->s)
                  N = a + 4;
                if (to >= 0xfffffff0u && (x & XPSR_IPSR))
                  {
                    PUT ();
                    exc_return (c, to);
                    c->cycles += o->cost + (r[15] != pc + o->len);
                    c->insns++;
                    GET ();
                    left = 1;
                    continue;
                  }
                to &= ~1u;
                goto branch;
              }
            case F_STM: case F_STMDB:
              {
                uint32_t list = o->imm, a = N;
                const uint32_t base = a - 4 * __builtin_popcount (list);
                const int down = o->form == F_STMDB;    /* asked now: a write can make the record void */
                if (down)
                  {
                    a = base;
                    if (o->len == 2)
                      N = base;         /* PUSH moves SP first */
                  }
                for (; list; list &= list - 1, a += 4)
                  WRITE (a, r[__builtin_ctz (list)], 4, uint32_t);
                if (o->s)
                  N = down ? base : a;
                break;
              }

            case F_BCOND: if (!holds (x, o->d)) break; to = o->imm; goto branch;
            case F_CBZ: if (N) break; to = o->imm; goto branch;
            case F_CBNZ: if (!N) break; to = o->imm; goto branch;
            case F_BL: r[14] = (pc + 4) | 1; /* fall through */
            case F_B: to = o->imm; goto branch;
            case F_BX: case F_BLX:
              to = M;
              if (o->form == F_BLX)
                r[14] = (pc + 2) | 1;
              if (to >= 0xfffffff0u || !(to & 1))
                {
                  PUT ();
                  bx_write_pc (c, to);
                  c->cycles += 1 + (r[15] != pc + 2);
                  c->insns++;
                  GET ();
                  left = 1;
                  continue;
                }
              to &= ~1u;
              goto branch;
            case F_TBB: case F_TBH:
              {
                const uint32_t base = o->n == 15 ? pc + 4 : N;
                const uint32_t off = o->form == F_TBH ? READ (base + M * 2, 2) : READ (base + M, 1);
                to = pc + 4 + off * 2;
                goto branch;
              }
            branch:
              cycles += o->cost + (to != pc + o->len);
              insns++;
              pc = to;
              if (pc >= flash_end)
                left = 1;
              continue;

            case F_MRS_PRIMASK: D = c->primask; break;
            case F_MSR_PRIMASK: c->primask = N & 1; c->look = 1; left = 1; break;
            }
          pc += o->len;
          cycles += o->cost;
          insns++;
        }
      while (cycles < until && !left);
    }
  PUT ();
#undef PUT
#undef GET
#undef GET_COUNTS
#undef READ
#undef WRITE
#undef D
#undef N
#undef M
#undef MS
}
