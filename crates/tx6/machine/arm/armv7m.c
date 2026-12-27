/* ARMv7-M (Cortex-M4F) interpreter: Thumb-16/Thumb-32, FPv4-SP, NVIC,
   SysTick, exception entry/return.  Written for the TX-6 emulator's
   nRF52840 model; no MPU, no debug, no bit-banding.  */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <math.h>
#include <stdarg.h>
#include "armv7m.h"
#include "../sys/messages.h"

/* ---------------- xPSR helpers ---------------- */
#define XPSR_N (1u << 31)
#define XPSR_Z (1u << 30)
#define XPSR_C (1u << 29)
#define XPSR_V (1u << 28)
#define XPSR_Q (1u << 27)
#define XPSR_T (1u << 24)
#define XPSR_IPSR 0x1ffu

#define FLAG_N(c) (((c)->xpsr >> 31) & 1)
#define FLAG_Z(c) (((c)->xpsr >> 30) & 1)
#define FLAG_C(c) (((c)->xpsr >> 29) & 1)
#define FLAG_V(c) (((c)->xpsr >> 28) & 1)

#define SP r[13]
#define LR r[14]
#define PC r[15]

#define RAM_BASE 0x20000000u
#define BIT(exc) (1ull << (exc))
#define SYSTEM_EXCEPTIONS 0xfffcull     /* 2 to 15: they need no enable bit */

static inline void
set_nz (armcpu_t *c, uint32_t v)
{
  c->xpsr = (c->xpsr & ~(XPSR_N | XPSR_Z)) | (v & XPSR_N) | (v == 0 ? XPSR_Z : 0);
}

static inline void
set_nzc (armcpu_t *c, uint32_t v, int carry)
{
  c->xpsr = (c->xpsr & ~(XPSR_N | XPSR_Z | XPSR_C)) | (v & XPSR_N) | (v == 0 ? XPSR_Z : 0) | (carry ? XPSR_C : 0);
}

static inline void
set_nzcv (armcpu_t *c, uint32_t v, int carry, int ov)
{
  c->xpsr = (c->xpsr & ~(XPSR_N | XPSR_Z | XPSR_C | XPSR_V)) | (v & XPSR_N) | (v == 0 ? XPSR_Z : 0)
            | (carry ? XPSR_C : 0) | (ov ? XPSR_V : 0);
}

/* IT state: xPSR[26:25] = IT[1:0], xPSR[15:10] = IT[7:2] */
static inline uint32_t
it_get (armcpu_t *c)
{
  return ((c->xpsr >> 25) & 3) | (((c->xpsr >> 10) & 0x3f) << 2);
}

static inline void
it_set (armcpu_t *c, uint32_t it)
{
  c->xpsr = (c->xpsr & ~((3u << 25) | (0x3fu << 10))) | ((it & 3) << 25) | (((it >> 2) & 0x3f) << 10);
}

static inline int
in_it_block (armcpu_t *c)
{
  return (it_get (c) & 0xf) != 0;
}

static inline void
it_advance (armcpu_t *c)
{
  uint32_t it = it_get (c);
  if ((it & 7) == 0)
    it_set (c, 0);
  else
    it_set (c, (it & 0xe0) | ((it << 1) & 0x1f));
}

static int
cond_pass (armcpu_t *c, int cond)
{
  int n = FLAG_N (c), z = FLAG_Z (c), cf = FLAG_C (c), v = FLAG_V (c);
  int r;
  switch (cond >> 1)
    {
    case 0: r = z; break;
    case 1: r = cf; break;
    case 2: r = n; break;
    case 3: r = v; break;
    case 4: r = cf && !z; break;
    case 5: r = n == v; break;
    case 6: r = (n == v) && !z; break;
    default: r = 1; break;
    }
  if ((cond & 1) && cond != 15)
    r = !r;
  return r;
}

/* ---------------- memory ---------------- */

static inline uint32_t
load (const uint8_t *p, int sz)
{
  uint32_t w;
  uint16_t h;
  switch (sz)
    {
    case 1: return *p;
    case 2: memcpy (&h, p, 2); return h;
    default: memcpy (&w, p, 4); return w;
    }
}

static __attribute__ ((noinline)) uint32_t
rd_far (armcpu_t *c, uint32_t addr, int sz)
{
  int fault = 0;
  return c->read (c->ctx, addr, sz, &fault);
}

static __attribute__ ((noinline)) void
wr_far (armcpu_t *c, uint32_t addr, uint32_t val, int sz)
{
  int fault = 0;
  c->write (c->ctx, addr, val, sz, &fault);
}

static inline uint32_t
rd (armcpu_t *c, uint32_t addr, int sz)
{
  if (addr - RAM_BASE < c->ram_size - 3)
    return load (c->ram + (addr - RAM_BASE), sz);
  if (addr < c->flash_size - 3)
    return load (c->flash + addr, sz);
  return rd_far (c, addr, sz);
}

static inline void
wr (armcpu_t *c, uint32_t addr, uint32_t val, int sz)
{
  if (addr - RAM_BASE < c->ram_size - 3 && c->ram_w)
    {
      uint8_t *p = c->ram_w + (addr - RAM_BASE);
      uint16_t h = (uint16_t)val;
      switch (sz)
        {
        case 1: *p = (uint8_t)val; return;
        case 2: memcpy (p, &h, 2); return;
        default: memcpy (p, &val, 4); return;
        }
    }
  wr_far (c, addr, val, sz);
}

static int exec_priority (armcpu_t *c);

/* A fault of the instruction at PC, which stays there for the frame.  One
   that is not enabled, or that the running handler does not let in, is a hard
   fault; within that one the core locks up, which resets the chip.  */
static void
take_fault (armcpu_t *c, int exc, uint32_t why)
{
  int prio = exec_priority (c);
  c->cfsr |= why;
  if (!(c->shcsr & (1u << (exc + 12))) || c->prio[exc] >= prio)
    {
      c->hfsr |= 1u << 30;
      exc = EXC_HARDFAULT;
    }
  if (exc == EXC_HARDFAULT && prio <= -1)
    {
      c->halted = 1;
      c->halt_reason = "lockup";
      return;
    }
  c->pending |= BIT (exc);
  c->look = 1;
}

static inline uint16_t
fetch16 (armcpu_t *c, uint32_t addr)
{
  int fault = 0;
  uint16_t v;
  if (addr < c->flash_size - 3)
    return (uint16_t)load (c->flash + addr, 2);
  v = c->fetch16 (c->ctx, addr, &fault);
  if (fault)
    {
      sim_print ("ARM: no code at %08x (lr %08x)\n", addr, c->LR);
      take_fault (c, EXC_BUSFAULT, 1u << 8);   /* IBUSERR */
      c->fetch_failed = 1;
    }
  return v;
}

/* ---------------- arithmetic helpers ---------------- */

static inline uint32_t
add_with_carry (uint32_t a, uint32_t b, int cin, int *cout, int *ov)
{
  uint64_t u = (uint64_t)a + b + cin;
  int64_t s = (int64_t)(int32_t)a + (int32_t)b + cin;
  uint32_t r = (uint32_t)u;
  *cout = (u >> 32) & 1;
  *ov = (s != (int32_t)r);
  return r;
}

enum { SRT_LSL, SRT_LSR, SRT_ASR, SRT_ROR, SRT_RRX };

static void
decode_imm_shift (int type, int imm5, int *srtype, int *amount)
{
  switch (type)
    {
    case 0: *srtype = SRT_LSL; *amount = imm5; break;
    case 1: *srtype = SRT_LSR; *amount = imm5 ? imm5 : 32; break;
    case 2: *srtype = SRT_ASR; *amount = imm5 ? imm5 : 32; break;
    default:
      if (imm5 == 0) { *srtype = SRT_RRX; *amount = 1; }
      else { *srtype = SRT_ROR; *amount = imm5; }
      break;
    }
}

static uint32_t
shift_c (uint32_t v, int type, int amount, int cin, int *cout)
{
  if (amount == 0)
    {
      *cout = cin;
      return v;
    }
  switch (type)
    {
    case SRT_LSL:
      if (amount >= 32) { *cout = amount == 32 ? v & 1 : 0; return 0; }
      *cout = (v >> (32 - amount)) & 1;
      return v << amount;
    case SRT_LSR:
      if (amount >= 32) { *cout = amount == 32 ? (v >> 31) & 1 : 0; return 0; }
      *cout = (v >> (amount - 1)) & 1;
      return v >> amount;
    case SRT_ASR:
      if (amount >= 32) { *cout = (v >> 31) & 1; return (v >> 31) ? 0xffffffffu : 0; }
      *cout = (v >> (amount - 1)) & 1;
      return (uint32_t)((int32_t)v >> amount);
    case SRT_ROR:
      amount &= 31;
      if (amount == 0) { *cout = (v >> 31) & 1; return v; }
      *cout = (v >> (amount - 1)) & 1;
      return (v >> amount) | (v << (32 - amount));
    case SRT_RRX:
      *cout = v & 1;
      return (v >> 1) | ((uint32_t)cin << 31);
    }
  return v;
}

static uint32_t
thumb_expand_imm_c (uint32_t imm12, int cin, int *cout)
{
  uint32_t imm8 = imm12 & 0xff;
  if (((imm12 >> 10) & 3) == 0)
    {
      *cout = cin;
      switch ((imm12 >> 8) & 3)
        {
        case 0: return imm8;
        case 1: return imm8 | (imm8 << 16);
        case 2: return (imm8 << 8) | (imm8 << 24);
        default: return imm8 | (imm8 << 8) | (imm8 << 16) | (imm8 << 24);
        }
    }
  else
    {
      uint32_t unrot = 0x80 | (imm12 & 0x7f);
      int rot = (imm12 >> 7) & 0x1f;
      uint32_t v = (unrot >> rot) | (unrot << (32 - rot));
      *cout = (v >> 31) & 1;
      return v;
    }
}

static inline uint32_t
sext (uint32_t v, int bits)
{
  uint32_t m = 1u << (bits - 1);
  v &= 2 * m - 1;               /* the bits above do not count */
  return (v ^ m) - m;
}

/* ---------------- exceptions ---------------- */

static int
exec_priority (armcpu_t *c)
{
  int p = 256;      /* thread mode, nothing active */
  uint64_t left;
  for (left = c->active; left; left &= left - 1)
    if (c->prio[__builtin_ctzll (left)] < p)
      p = c->prio[__builtin_ctzll (left)];
  if (c->basepri && (int)c->basepri < p)
    p = c->basepri;
  if (c->primask)
    p = 0;
  if (c->faultmask)
    p = -1;
  return p;
}

static int
pending_best (armcpu_t *c)
{
  int best = -1, bestp = 1000;
  uint64_t left;
  for (left = c->pending & (c->enabled | SYSTEM_EXCEPTIONS); left; left &= left - 1)
    {
      const int i = __builtin_ctzll (left);
      int p = c->prio[i];
      if (i == EXC_NMI) p = -2;
      if (i == EXC_HARDFAULT) p = -1;
      if (p < bestp)
        {
          bestp = p;
          best = i;
        }
    }
  if (best < 0)
    return -1;
  if (bestp >= exec_priority (c))
    return -1;
  return best;
}

/* Entry to an exception, and the return from it.  */
#define EXC_CYCLES 12

static void
exc_enter (armcpu_t *c, int exc)
{
  uint32_t ret_addr = c->PC;
  int fpca = (c->control >> 2) & 1;
  uint32_t frame_size = fpca ? 0x68 : 0x20;
  uint32_t sp, xpsr_saved;
  int align;
  int handler_mode = (c->xpsr & XPSR_IPSR) != 0;

  /* Choose the stack the frame goes on.  */
  if (!handler_mode && (c->control & 2))
    {
      c->psp = c->SP;
      sp = c->psp;
    }
  else
    sp = c->SP;
  align = (sp & 4) != 0;
  sp = (sp - frame_size) & ~7u;
  xpsr_saved = (c->xpsr & ~(1u << 9)) | (align ? (1u << 9) : 0);

  wr (c, sp + 0x00, c->r[0], 4);
  wr (c, sp + 0x04, c->r[1], 4);
  wr (c, sp + 0x08, c->r[2], 4);
  wr (c, sp + 0x0c, c->r[3], 4);
  wr (c, sp + 0x10, c->r[12], 4);
  wr (c, sp + 0x14, c->LR, 4);
  wr (c, sp + 0x18, ret_addr, 4);
  wr (c, sp + 0x1c, xpsr_saved, 4);
  if (fpca)
    {
      int i;
      for (i = 0; i < 16; i++)
        wr (c, sp + 0x20 + i * 4, c->s[i], 4);
      wr (c, sp + 0x60, c->fpscr, 4);
    }

  if (!handler_mode && (c->control & 2))
    {
      c->psp = sp;
      c->LR = fpca ? 0xFFFFFFED : 0xFFFFFFFD;
    }
  else
    {
      c->msp = sp;
      c->LR = handler_mode ? (fpca ? 0xFFFFFFE1 : 0xFFFFFFF1) : (fpca ? 0xFFFFFFE9 : 0xFFFFFFF9);
    }
  /* Handler always runs on MSP.  */
  c->SP = c->msp;
  c->control &= ~4u;          /* FPCA cleared on entry */

  c->cycles += EXC_CYCLES;
  c->pending &= ~BIT (exc);
  c->active |= BIT (exc);
  c->look = 1;
  c->xpsr = (c->xpsr & ~(XPSR_IPSR | (3u << 25) | (0x3fu << 10))) | exc;   /* clear IT state */
  c->PC = rd (c, c->vtor + exc * 4, 4) & ~1u;
  c->sleeping = 0;
  c->event_reg = 1;             /* the entry and the return both set it: a WFE behind them does not wait */
  if (c->trace_exc)
    sim_print ("ARM: exception %d entry -> %08x %s (lr %08x sp %08x)\n", exc, c->PC,
               c->sym ? c->sym (c->ctx, c->PC) : "", c->LR, c->SP);
}

static void
exc_return (armcpu_t *c, uint32_t exc_ret)
{
  int exc = c->xpsr & XPSR_IPSR;
  int fp = !(exc_ret & 0x10);
  uint32_t sp, xpsr;
  int to_psp = (exc_ret & 0xf) == 0xd;
  int to_handler = (exc_ret & 0xf) == 0x1;

  if (exc)
    {
      c->active &= ~BIT (exc);
      c->pending |= c->irq_level & BIT (exc);   /* what asked for it still does */
      c->look = 1;
    }
  c->cycles += EXC_CYCLES;
  c->msp = c->SP;               /* a handler runs on MSP: what it popped counts */
  sp = to_psp ? c->psp : c->msp;
  c->r[0] = rd (c, sp + 0x00, 4);
  c->r[1] = rd (c, sp + 0x04, 4);
  c->r[2] = rd (c, sp + 0x08, 4);
  c->r[3] = rd (c, sp + 0x0c, 4);
  c->r[12] = rd (c, sp + 0x10, 4);
  c->LR = rd (c, sp + 0x14, 4);
  c->PC = rd (c, sp + 0x18, 4) & ~1u;
  xpsr = rd (c, sp + 0x1c, 4);
  if (fp)
    {
      int i;
      for (i = 0; i < 16; i++)
        c->s[i] = rd (c, sp + 0x20 + i * 4, 4);
      c->fpscr = rd (c, sp + 0x60, 4);
      sp += 0x68;
    }
  else
    sp += 0x20;
  if (xpsr & (1u << 9))
    sp |= 4;
  if (to_psp)
    {
      c->psp = sp;
      c->SP = sp;
      c->control |= 2;
    }
  else
    {
      c->msp = sp;
      c->SP = sp;
      if (!to_handler)
        c->control &= ~2u;
    }
  if (fp)
    c->control |= 4;
  else
    c->control &= ~4u;
  c->xpsr = (xpsr & ~(1u << 9));
  if (!to_handler)
    c->xpsr &= ~XPSR_IPSR;
  c->xpsr |= XPSR_T;
  c->event_reg = 1;
  if (c->trace_exc)
    sim_print ("ARM: exception %d return -> %08x %s (sp %08x, ipsr %u)\n", exc, c->PC,
               c->sym ? c->sym (c->ctx, c->PC) : "", c->SP, c->xpsr & XPSR_IPSR);
}

/* Branch to an address: EXC_RETURN values perform an exception return.  */
static void
branch_write_pc (armcpu_t *c, uint32_t addr)
{
  if ((addr & 0xfffffff0u) == 0xfffffff0u && (c->xpsr & XPSR_IPSR))
    {
      exc_return (c, addr);
      return;
    }
  c->PC = addr & ~1u;
}

static void
bx_write_pc (armcpu_t *c, uint32_t addr)
{
  if ((addr & 0xfffffff0u) == 0xfffffff0u && (c->xpsr & XPSR_IPSR))
    {
      exc_return (c, addr);
      return;
    }
  if (!(addr & 1))
    {
      /* Switching to ARM state is a UsageFault on M-profile; treat as halt. */
      sim_print ("ARM: BX to ARM state at %08x (pc %08x)\n", addr, c->PC);
    }
  c->PC = addr & ~1u;
}

void
arm_set_pending (armcpu_t *c, int exc)
{
  if (exc > 0 && exc < ARM_NUM_EXC)
    {
      c->pending |= BIT (exc);
      c->look = 1;
    }
}

void
arm_irq_set (armcpu_t *c, int irq, int level)
{
  int exc = 16 + irq;
  if (irq < 0 || irq >= ARM_NUM_IRQ)
    return;
  if (!level)
    c->irq_level &= ~BIT (exc);
  else if (!(c->irq_level & BIT (exc)))
    {
      c->irq_level |= BIT (exc);
      c->pending |= BIT (exc);
      c->look = 1;
    }
}

void
arm_irq_pulse (armcpu_t *c, int irq)
{
  if (irq >= 0 && irq < ARM_NUM_IRQ)
    arm_set_pending (c, 16 + irq);
}

int
arm_irq_pending_any (armcpu_t *c)
{
  return pending_best (c) >= 0;
}

/* WFI/WFE wake-up: an enabled pending exception that would preempt the
   active ones if PRIMASK/FAULTMASK/BASEPRI were clear.  */
int
arm_wakeup_pending (armcpu_t *c)
{
  uint64_t left = c->pending & (c->enabled | SYSTEM_EXCEPTIONS), running;
  int act = 256;
  if (!left)
    return 0;
  for (running = c->active; running; running &= running - 1)
    if (c->prio[__builtin_ctzll (running)] < act)
      act = c->prio[__builtin_ctzll (running)];
  for (; left; left &= left - 1)
    if ((int)c->prio[__builtin_ctzll (left)] < act)
      return 1;
  return 0;
}

/* ---------------- SCS (NVIC, SCB, SysTick) ---------------- */

/* The registers with a bit for each external interrupt: which 32 of them, and
   the bits of a word written there, are those of the exceptions behind the 16
   of the system.  */
static uint32_t
irq_word (uint64_t exceptions, uint32_t off)
{
  return off < 8 ? (uint32_t)(exceptions >> 16 >> (off / 4 * 32)) : 0;
}

static uint64_t
irq_bits (uint32_t word, uint32_t off)
{
  return off < 8 ? (uint64_t)word << (off / 4 * 32) << 16 : 0;
}

uint32_t
arm_scs_read (armcpu_t *c, uint32_t off, int sz)
{
  (void)sz;
  if (off >= 0x100 && off < 0x120)
    return irq_word (c->enabled, off - 0x100);
  if (off >= 0x180 && off < 0x1a0)
    return irq_word (c->enabled, off - 0x180);
  if (off >= 0x200 && off < 0x220)
    return irq_word (c->pending, off - 0x200);
  if (off >= 0x280 && off < 0x2a0)
    return irq_word (c->pending, off - 0x280);
  if (off >= 0x300 && off < 0x320)
    return irq_word (c->active, off - 0x300);
  if (off >= 0x400 && off < 0x400 + ARM_NUM_IRQ)
    {
      int irq = off - 0x400;
      uint32_t v = 0; int i;
      for (i = 0; i < 4 && irq + i < ARM_NUM_IRQ; i++) v |= (uint32_t)c->prio[16 + irq + i] << (8 * i);
      return v;
    }
  switch (off)
    {
    case 0x010: return c->syst_csr;
    case 0x014: return c->syst_rvr;
    case 0x018: return c->syst_cvr;
    case 0x01c: return 0;
    case 0xd00: return 0x410FC241;    /* Cortex-M4 r0p1 */
    case 0xd04:
      {
        uint32_t v = c->xpsr & XPSR_IPSR;
        if (c->pending) v |= (uint32_t)__builtin_ctzll (c->pending) << 12 | (1u << 22);
        if (c->pending & BIT (EXC_PENDSV)) v |= 1u << 28;
        if (c->pending & BIT (EXC_SYSTICK)) v |= 1u << 26;
        return v;
      }
    case 0xd08: return c->vtor;
    case 0xd0c: return 0xFA050000 | (c->aircr & 0x700);
    case 0xd10: return c->scr;
    case 0xd14: return c->ccr;
    case 0xd18: return (uint32_t)c->prio[4] | (uint32_t)c->prio[5] << 8 | (uint32_t)c->prio[6] << 16;
    case 0xd1c: return (uint32_t)c->prio[11] << 24;
    case 0xd20: return (uint32_t)c->prio[12] | (uint32_t)c->prio[14] << 16 | (uint32_t)c->prio[15] << 24;
    case 0xd24: return c->shcsr;
    case 0xd28: return c->cfsr;
    case 0xd2c: return c->hfsr;
    case 0xd88: return c->cpacr;
    case 0xd40: return 0x00000030;   /* PFR0 */
    case 0xd48: return 0x00000110;   /* MMFR0 */
    case 0xf34: return c->fpccr;
    case 0xf38: return 0;
    case 0xf3c: return 0;
    case 0xf40: return 0x10110021;   /* MVFR0: single precision */
    case 0xf44: return 0x11000011;   /* MVFR1 */
    }
  return 0;
}

void
arm_scs_write (armcpu_t *c, uint32_t off, uint32_t val, int sz)
{
  int i;
  (void)sz;
  c->look = 1;
  if (off >= 0x100 && off < 0x120)
    {
      c->enabled |= irq_bits (val, off - 0x100);
      return;
    }
  if (off >= 0x180 && off < 0x1a0)
    {
      c->enabled &= ~irq_bits (val, off - 0x180);
      return;
    }
  if (off >= 0x200 && off < 0x220)
    {
      c->pending |= irq_bits (val, off - 0x200);
      return;
    }
  if (off >= 0x280 && off < 0x2a0)
    {
      const uint64_t bits = irq_bits (val, off - 0x280);
      c->pending = (c->pending & ~bits) | (c->irq_level & bits);
      return;
    }
  if (off >= 0x400 && off < 0x400 + ARM_NUM_IRQ)
    {
      int irq = off - 0x400;
      for (i = 0; i < 4 && irq + i < ARM_NUM_IRQ; i++) c->prio[16 + irq + i] = (val >> (8 * i)) & 0xe0;
      return;
    }
  switch (off)
    {
    case 0x010:
      c->syst_csr = (c->syst_csr & (1u << 16)) | (val & 7);
      if (val & 1) c->syst_last = c->cycles;
      break;
    case 0x014: c->syst_rvr = val & 0xffffff; break;
    case 0x018: c->syst_cvr = 0; c->syst_csr &= ~(1u << 16); break;
    case 0xd04:
      if (val & (1u << 28)) c->pending |= BIT (EXC_PENDSV);
      if (val & (1u << 27)) c->pending &= ~BIT (EXC_PENDSV);
      if (val & (1u << 26)) c->pending |= BIT (EXC_SYSTICK);
      if (val & (1u << 25)) c->pending &= ~BIT (EXC_SYSTICK);
      if (val & (1u << 31)) c->pending |= BIT (EXC_NMI);
      break;
    case 0xd08: c->vtor = val & ~0x7fu; break;
    case 0xd0c:
      if ((val >> 16) == 0x05FA)
        {
          c->aircr = val & 0x700;
          if (val & 4)
            {
              c->halted = 1;
              c->halt_reason = "SYSRESETREQ";
            }
        }
      break;
    case 0xd10: c->scr = val; break;
    case 0xd14: c->ccr = val; break;
    case 0xd18: c->prio[4] = val & 0xe0; c->prio[5] = (val >> 8) & 0xe0; c->prio[6] = (val >> 16) & 0xe0; break;
    case 0xd1c: c->prio[11] = (val >> 24) & 0xe0; break;
    case 0xd20: c->prio[12] = val & 0xe0; c->prio[14] = (val >> 16) & 0xe0; c->prio[15] = (val >> 24) & 0xe0; break;
    case 0xd24: c->shcsr = val; break;
    case 0xd28: c->cfsr &= ~val; break;
    case 0xd2c: c->hfsr &= ~val; break;
    case 0xd88: c->cpacr = val; break;
    case 0xf34: c->fpccr = val; break;
    }
}

int
arm_systick_on (const armcpu_t *c)
{
  return (c->syst_csr & 1) && c->syst_rvr;
}

void
arm_systick_tick (armcpu_t *c, uint64_t now)
{
  if (!(c->syst_csr & 1) || !c->syst_rvr)
    return;
  /* SysTick counts at the core clock; we are called often enough.  */
  while (now - c->syst_last >= (uint64_t)c->syst_rvr + 1)
    {
      c->syst_last += c->syst_rvr + 1;
      c->syst_csr |= 1u << 16;
      if (c->syst_csr & 2)
        arm_set_pending (c, EXC_SYSTICK);
    }
  c->syst_cvr = c->syst_rvr - (uint32_t)(now - c->syst_last);
}

void
arm_reset (armcpu_t *c, uint32_t vt)
{
  memset (c->r, 0, sizeof c->r);
  c->active = c->pending = c->enabled = c->irq_level = 0;
  c->look = 1;
  c->vtor = vt;
  c->msp = rd (c, vt, 4);
  c->SP = c->msp;
  c->psp = 0;
  c->PC = rd (c, vt + 4, 4) & ~1u;
  c->LR = 0xffffffff;
  c->xpsr = XPSR_T;
  c->primask = c->faultmask = c->basepri = c->control = 0;
  c->fpscr = 0;
  c->sleeping = 0;
  c->halted = 0;
  c->syst_csr = 0;
  memset (c->prio, 0, sizeof c->prio);
  c->aircr = c->scr = c->shcsr = c->cfsr = c->hfsr = c->cpacr = 0;
}

/* ---------------- FP helpers ---------------- */

static inline float
f32 (uint32_t u) { float f; memcpy (&f, &u, 4); return f; }
static inline uint32_t
u32f (float f) { uint32_t u; memcpy (&u, &f, 4); return u; }

static void
fp_cmp (armcpu_t *c, float a, float b)
{
  uint32_t nzcv;
  if (a != a || b != b) nzcv = 0x3;          /* unordered: N=0 Z=0 C=1 V=1 */
  else if (a == b) nzcv = 0x6;               /* Z C */
  else if (a < b) nzcv = 0x8;                /* N */
  else nzcv = 0x2;                           /* C */
  c->fpscr = (c->fpscr & 0x0fffffff) | (nzcv << 28);
}

/* ---------------- tracing ---------------- */

void
arm_dump (armcpu_t *c)
{
  int i;
  sim_print ("ARM state: pc %08x xpsr %08x primask %u faultmask %u basepri %u control %u execprio %d\n",
             c->r[15], c->xpsr, c->primask, c->faultmask, c->basepri, c->control, exec_priority (c));
  for (i = 2; i < ARM_NUM_EXC; i++)
    if ((c->active | c->pending) & BIT (i))
      sim_print ("  exc %d: active %d pending %d enabled %d prio %d\n", i, !!(c->active & BIT (i)),
                 !!(c->pending & BIT (i)), i < 16 || c->enabled & BIT (i), c->prio[i]);
}

const char *
arm_regs_str (armcpu_t *c)
{
  static char buf[256];
  snprintf (buf, sizeof buf, "r0=%08x r1=%08x r2=%08x r3=%08x r12=%08x sp=%08x lr=%08x xpsr=%08x",
            c->r[0], c->r[1], c->r[2], c->r[3], c->r[12], c->SP, c->LR, c->xpsr);
  return buf;
}

/* What it is asked to print costs nothing while nobody looks.  */
#define trace(c, ...) do { if (__builtin_expect ((c)->trace, 0)) trace_line (c, __VA_ARGS__); } while (0)

static void
trace_line (armcpu_t *c, uint32_t pc, const char *fmt, ...)
{
  va_list ap;
  if (!sim_messages)
    return;
  sim_print ("[ARM %10llu] %08x %-24s ", (unsigned long long)c->cycles, pc, c->sym ? c->sym (c->ctx, pc) : "");
  va_start (ap, fmt);
  vfprintf (sim_messages, fmt, ap);
  va_end (ap);
  sim_print ("\n");
}
#include <stdarg.h>

static void
undefined (armcpu_t *c, uint32_t pc, uint32_t insn, const char *what)
{
  sim_print ("ARM: undefined instruction %08x (%s) at %08x %s\n", insn, what, pc,
             c->sym ? c->sym (c->ctx, pc) : "");
  c->halted = 1;
  c->halt_reason = "undefined instruction";
}

/* The instructions that are undefined for good, and not only for us.  */
static void
trap (armcpu_t *c, uint32_t pc)
{
  sim_print ("ARM: trap at %08x %s\n", pc, c->sym ? c->sym (c->ctx, pc) : "");
  c->PC = pc;
  take_fault (c, EXC_USAGEFAULT, 1u << 16);    /* UNDEFINSTR */
}

/* ---------------- 16-bit instructions ---------------- */

static void
exec16 (armcpu_t *c, uint16_t op, uint32_t pc)
{
  uint32_t *r = c->r;
  int cout, ov;
  uint32_t res;

  switch (op >> 12)
    {
    case 0x0: case 0x1:
      {
        int opc = (op >> 11) & 3;
        if (opc != 3)
          {
            /* LSL/LSR/ASR (immediate) */
            int imm5 = (op >> 6) & 0x1f, rm = (op >> 3) & 7, rdn = op & 7, t, amt;
            decode_imm_shift (opc, imm5, &t, &amt);
            res = shift_c (r[rm], t, amt, FLAG_C (c), &cout);
            r[rdn] = res;
            if (!c->in_it) set_nzc (c, res, cout);
            trace (c, pc, "shift r%d = r%d by %d", rdn, rm, amt);
          }
        else
          {
            int rn = (op >> 3) & 7, rdn = op & 7;
            uint32_t b = (op & 0x400) ? (uint32_t)((op >> 6) & 7) : r[(op >> 6) & 7];
            if (op & 0x200)
              res = add_with_carry (r[rn], ~b, 1, &cout, &ov);
            else
              res = add_with_carry (r[rn], b, 0, &cout, &ov);
            r[rdn] = res;
            if (!c->in_it) set_nzcv (c, res, cout, ov);
            trace (c, pc, "%s r%d = r%d, %s%u", (op & 0x200) ? "sub" : "add", rdn, rn, (op & 0x400) ? "#" : "r", (op & 0x400) ? (op >> 6) & 7 : (op >> 6) & 7);
          }
        break;
      }
    case 0x2: case 0x3:
      {
        int opc = (op >> 11) & 3, rdn = (op >> 8) & 7;
        uint32_t imm = op & 0xff;
        switch (opc)
          {
          case 0: r[rdn] = imm; if (!c->in_it) set_nz (c, imm); trace (c, pc, "movs r%d, #%u", rdn, imm); break;
          case 1: res = add_with_carry (r[rdn], ~imm, 1, &cout, &ov); set_nzcv (c, res, cout, ov); trace (c, pc, "cmp r%d, #%u", rdn, imm); break;
          case 2: res = add_with_carry (r[rdn], imm, 0, &cout, &ov); r[rdn] = res; if (!c->in_it) set_nzcv (c, res, cout, ov); trace (c, pc, "adds r%d, #%u", rdn, imm); break;
          default: res = add_with_carry (r[rdn], ~imm, 1, &cout, &ov); r[rdn] = res; if (!c->in_it) set_nzcv (c, res, cout, ov); trace (c, pc, "subs r%d, #%u", rdn, imm); break;
          }
        break;
      }
    case 0x4:
      if ((op & 0xfc00) == 0x4000)
        {
          int opc = (op >> 6) & 0xf, rm = (op >> 3) & 7, rdn = op & 7;
          int setf = !c->in_it;
          uint32_t a = r[rdn], b = r[rm];
          switch (opc)
            {
            case 0: res = a & b; r[rdn] = res; if (setf) set_nz (c, res); break;
            case 1: res = a ^ b; r[rdn] = res; if (setf) set_nz (c, res); break;
            case 2: res = shift_c (a, SRT_LSL, b & 0xff, FLAG_C (c), &cout); r[rdn] = res; if (setf) set_nzc (c, res, cout); break;
            case 3: res = shift_c (a, SRT_LSR, b & 0xff, FLAG_C (c), &cout); r[rdn] = res; if (setf) set_nzc (c, res, cout); break;
            case 4: res = shift_c (a, SRT_ASR, b & 0xff, FLAG_C (c), &cout); r[rdn] = res; if (setf) set_nzc (c, res, cout); break;
            case 5: res = add_with_carry (a, b, FLAG_C (c), &cout, &ov); r[rdn] = res; if (setf) set_nzcv (c, res, cout, ov); break;
            case 6: res = add_with_carry (a, ~b, FLAG_C (c), &cout, &ov); r[rdn] = res; if (setf) set_nzcv (c, res, cout, ov); break;
            case 7: res = shift_c (a, SRT_ROR, b & 0xff, FLAG_C (c), &cout); r[rdn] = res; if (setf) set_nzc (c, res, cout); break;
            case 8: res = a & b; set_nz (c, res); break;
            case 9: res = add_with_carry (~b, 0, 1, &cout, &ov); r[rdn] = res; if (setf) set_nzcv (c, res, cout, ov); break;
            case 10: res = add_with_carry (a, ~b, 1, &cout, &ov); set_nzcv (c, res, cout, ov); break;
            case 11: res = add_with_carry (a, b, 0, &cout, &ov); set_nzcv (c, res, cout, ov); break;
            case 12: res = a | b; r[rdn] = res; if (setf) set_nz (c, res); break;
            case 13: res = a * b; r[rdn] = res; if (setf) set_nz (c, res); break;
            case 14: res = a & ~b; r[rdn] = res; if (setf) set_nz (c, res); break;
            default: res = ~b; r[rdn] = res; if (setf) set_nz (c, res); break;
            }
          trace (c, pc, "dp16 op%d r%d, r%d", opc, rdn, rm);
        }
      else if ((op & 0xfc00) == 0x4400)
        {
          int opc = (op >> 8) & 3, rm = (op >> 3) & 0xf, rdn = (op & 7) | ((op >> 4) & 8);
          uint32_t vm = rm == 15 ? pc + 4 : r[rm];
          switch (opc)
            {
            case 0:
              res = (rdn == 15 ? pc + 4 : r[rdn]) + vm;
              if (rdn == 15) { c->PC = res & ~1u; return; }
              r[rdn] = res;
              trace (c, pc, "add r%d, r%d", rdn, rm);
              break;
            case 1:
              res = add_with_carry (r[rdn], ~vm, 1, &cout, &ov); set_nzcv (c, res, cout, ov);
              trace (c, pc, "cmp r%d, r%d", rdn, rm);
              break;
            case 2:
              if (rdn == 15) { c->PC = vm & ~1u; trace (c, pc, "mov pc, r%d", rm); return; }
              r[rdn] = vm;
              trace (c, pc, "mov r%d, r%d", rdn, rm);
              break;
            default:
              if (op & 0x80)
                {
                  c->LR = (pc + 2) | 1;
                  trace (c, pc, "blx r%d (-> %08x)", rm, vm);
                  bx_write_pc (c, vm);
                }
              else
                {
                  trace (c, pc, "bx r%d (-> %08x)", rm, vm);
                  bx_write_pc (c, vm);
                }
              return;
            }
        }
      else
        {
          int rt = (op >> 8) & 7;
          uint32_t addr = ((pc + 4) & ~3u) + ((op & 0xff) << 2);
          r[rt] = rd (c, addr, 4);
          trace (c, pc, "ldr r%d, [pc, #%u] (=%08x)", rt, (op & 0xff) << 2, r[rt]);
        }
      break;
    case 0x5:
      {
        int opc = (op >> 9) & 7, rm = (op >> 6) & 7, rn = (op >> 3) & 7, rt = op & 7;
        uint32_t addr = r[rn] + r[rm];
        switch (opc)
          {
          case 0: wr (c, addr, r[rt], 4); break;
          case 1: wr (c, addr, r[rt], 2); break;
          case 2: wr (c, addr, r[rt], 1); break;
          case 3: r[rt] = sext (rd (c, addr, 1), 8); break;
          case 4: r[rt] = rd (c, addr, 4); break;
          case 5: r[rt] = rd (c, addr, 2); break;
          case 6: r[rt] = rd (c, addr, 1); break;
          default: r[rt] = sext (rd (c, addr, 2), 16); break;
          }
        trace (c, pc, "ldst(reg) op%d r%d, [r%d, r%d]", opc, rt, rn, rm);
        break;
      }
    case 0x6: case 0x7: case 0x8:
      {
        int rn = (op >> 3) & 7, rt = op & 7, imm5 = (op >> 6) & 0x1f, l = (op >> 11) & 1;
        if ((op >> 12) == 6)
          { uint32_t addr = r[rn] + imm5 * 4; if (l) r[rt] = rd (c, addr, 4); else wr (c, addr, r[rt], 4); trace (c, pc, "%s r%d, [r%d, #%d]", l ? "ldr" : "str", rt, rn, imm5 * 4); }
        else if ((op >> 12) == 7)
          { uint32_t addr = r[rn] + imm5; if (l) r[rt] = rd (c, addr, 1); else wr (c, addr, r[rt], 1); trace (c, pc, "%sb r%d, [r%d, #%d]", l ? "ldr" : "str", rt, rn, imm5); }
        else
          { uint32_t addr = r[rn] + imm5 * 2; if (l) r[rt] = rd (c, addr, 2); else wr (c, addr, r[rt], 2); trace (c, pc, "%sh r%d, [r%d, #%d]", l ? "ldr" : "str", rt, rn, imm5 * 2); }
        break;
      }
    case 0x9:
      {
        int rt = (op >> 8) & 7, l = (op >> 11) & 1;
        uint32_t addr = c->SP + (op & 0xff) * 4;
        if (l) r[rt] = rd (c, addr, 4); else wr (c, addr, r[rt], 4);
        trace (c, pc, "%s r%d, [sp, #%d]", l ? "ldr" : "str", rt, (op & 0xff) * 4);
        break;
      }
    case 0xa:
      {
        int rdn = (op >> 8) & 7;
        if (op & 0x800) r[rdn] = c->SP + (op & 0xff) * 4;
        else r[rdn] = ((pc + 4) & ~3u) + (op & 0xff) * 4;
        trace (c, pc, "%s r%d, #%d", (op & 0x800) ? "add sp" : "adr", rdn, (op & 0xff) * 4);
        break;
      }
    case 0xb:
      if ((op & 0xff00) == 0xb000)
        {
          uint32_t imm = (op & 0x7f) * 4;
          if (op & 0x80) c->SP -= imm; else c->SP += imm;
          trace (c, pc, "%s sp, #%u", (op & 0x80) ? "sub" : "add", imm);
        }
      else if ((op & 0xf500) == 0xb100)
        {
          int rn = op & 7, nz = (op >> 11) & 1;
          uint32_t imm = (((op >> 9) & 1) << 6) | (((op >> 3) & 0x1f) << 1);
          trace (c, pc, "cb%sz r%d, %08x", nz ? "n" : "", rn, pc + 4 + imm);
          if ((r[rn] == 0) != nz)
            { c->PC = pc + 4 + imm; return; }
        }
      else if ((op & 0xff00) == 0xb200)
        {
          int rm = (op >> 3) & 7, rdn = op & 7;
          switch ((op >> 6) & 3)
            {
            case 0: r[rdn] = sext (r[rm], 16); break;
            case 1: r[rdn] = sext (r[rm], 8); break;
            case 2: r[rdn] = r[rm] & 0xffff; break;
            default: r[rdn] = r[rm] & 0xff; break;
            }
          trace (c, pc, "xt r%d, r%d (=%08x)", rdn, rm, r[rdn]);
        }
      else if ((op & 0xfe00) == 0xb400)
        {
          int i;
          uint32_t regs = (op & 0xff) | ((op & 0x100) ? (1u << 14) : 0);
          uint32_t addr = c->SP - 4 * __builtin_popcount (regs);
          c->SP = addr;
          for (i = 0; i < 15; i++)
            if (regs & (1u << i)) { wr (c, addr, r[i], 4); addr += 4; }
          trace (c, pc, "push %04x", regs);
        }
      else if ((op & 0xfe00) == 0xbc00)
        {
          int i;
          uint32_t regs = (op & 0xff) | ((op & 0x100) ? (1u << 15) : 0);
          uint32_t addr = c->SP;
          for (i = 0; i < 15; i++)
            if (regs & (1u << i)) { r[i] = rd (c, addr, 4); addr += 4; }
          if (regs & (1u << 15))
            {
              uint32_t target = rd (c, addr, 4);
              addr += 4;
              c->SP = addr;
              trace (c, pc, "pop %04x (pc <- %08x)", regs, target);
              branch_write_pc (c, target);
              return;
            }
          c->SP = addr;
          trace (c, pc, "pop %04x", regs);
        }
      else if ((op & 0xffc0) == 0xba00 || (op & 0xffc0) == 0xba40 || (op & 0xffc0) == 0xbac0)
        {
          int rm = (op >> 3) & 7, rdn = op & 7;
          uint32_t v = r[rm];
          if ((op & 0xc0) == 0x00) r[rdn] = __builtin_bswap32 (v);
          else if ((op & 0xc0) == 0x40) r[rdn] = ((v & 0xff00ff00u) >> 8) | ((v & 0x00ff00ffu) << 8);
          else r[rdn] = sext (((v & 0xff) << 8) | ((v >> 8) & 0xff), 16);
          trace (c, pc, "rev r%d, r%d", rdn, rm);
        }
      else if ((op & 0xffe8) == 0xb660)
        {
          int en = !(op & 0x10);
          if (op & 2) c->primask = en ? 0 : 1;      /* I bit */
          if (op & 1) c->faultmask = en ? 0 : 1;    /* F bit */
          c->look = 1;
          trace (c, pc, "cps%s %s%s", en ? "ie" : "id", (op & 2) ? "i" : "", (op & 1) ? "f" : "");
        }
      else if ((op & 0xff00) == 0xbe00)
        {
          trace (c, pc, "bkpt #%u", op & 0xff);
          sim_print ("ARM: BKPT #%u at %08x\n", op & 0xff, pc);
        }
      else if ((op & 0xff00) == 0xbf00)
        {
          if (op & 0xf)
            {
              it_set (c, op & 0xff);
              trace (c, pc, "it %02x", op & 0xff);
              c->PC = pc + 2;
              return;   /* do not advance IT state for the IT insn itself */
            }
          switch ((op >> 4) & 0xf)
            {
            case 0: trace (c, pc, "nop"); break;
            case 1: trace (c, pc, "yield"); break;
            case 2: trace (c, pc, "wfe"); if (c->event_reg) c->event_reg = 0; else c->sleeping = 1; break;
            case 3: trace (c, pc, "wfi"); c->sleeping = 1; break;
            case 4: trace (c, pc, "sev"); c->event_reg = 1; break;
            default: break;
            }
        }
      else
        undefined (c, pc, op, "misc16");
      break;
    case 0xc:
      {
        int rn = (op >> 8) & 7, i;
        uint32_t regs = op & 0xff, addr = r[rn];
        if (op & 0x800)
          {
            for (i = 0; i < 8; i++) if (regs & (1u << i)) { r[i] = rd (c, addr, 4); addr += 4; }
            if (!(regs & (1u << rn))) r[rn] = addr;
            trace (c, pc, "ldm r%d!, %02x", rn, regs);
          }
        else
          {
            for (i = 0; i < 8; i++) if (regs & (1u << i)) { wr (c, addr, r[i], 4); addr += 4; }
            r[rn] = addr;
            trace (c, pc, "stm r%d!, %02x", rn, regs);
          }
        break;
      }
    case 0xd:
      {
        int cond = (op >> 8) & 0xf;
        if (cond == 0xf)
          {
            trace (c, pc, "svc #%u", op & 0xff);
            c->PC = pc + 2;
            arm_set_pending (c, EXC_SVC);
            return;
          }
        if (cond == 0xe)
          {
            trap (c, pc);
            return;
          }
        {
          uint32_t target = pc + 4 + (sext (op & 0xff, 8) << 1);
          trace (c, pc, "b<%x> %08x", cond, target);
          if (cond_pass (c, cond))
            { c->PC = target; return; }
        }
        break;
      }
    case 0xe:
      {
        uint32_t target = pc + 4 + (sext (op & 0x7ff, 11) << 1);
        trace (c, pc, "b %08x", target);
        c->PC = target;
        return;
      }
    default:
      undefined (c, pc, op, "16-bit");
      return;
    }
  c->PC = pc + 2;
}

/* ---------------- 32-bit instructions ---------------- */

static uint32_t
ldm_stm32 (armcpu_t *c, uint32_t pc, uint32_t hw1, uint32_t hw2)
{
  int rn = hw1 & 0xf, w = (hw1 >> 5) & 1, l = (hw1 >> 4) & 1, dec = !((hw1 >> 7) & 1);
  uint32_t regs = hw2, addr = c->r[rn], i;
  int n = __builtin_popcount (regs);
  uint32_t base = dec ? addr - 4 * n : addr;
  uint32_t a = base;
  uint32_t newpc = 0; int pcload = 0;
  for (i = 0; i < 16; i++)
    if (regs & (1u << i))
      {
        if (l)
          {
            uint32_t v = rd (c, a, 4);
            if (i == 15) { pcload = 1; newpc = v; }
            else c->r[i] = v;
          }
        else
          wr (c, a, c->r[i], 4);
        a += 4;
      }
  if (w && !(l && (regs & (1u << rn))))
    c->r[rn] = dec ? base : a;
  trace (c, pc, "%s r%d%s, %04x", l ? (dec ? "ldmdb" : "ldm") : (dec ? "stmdb" : "stm"), rn, w ? "!" : "", regs);
  if (pcload)
    {
      branch_write_pc (c, newpc);
      return 1;
    }
  return 0;
}

static void
exec32 (armcpu_t *c, uint32_t hw1, uint32_t hw2, uint32_t pc)
{
  uint32_t *r = c->r;
  uint32_t insn = (hw1 << 16) | hw2;
  int cout, ov;
  uint32_t res;
  int op1 = (hw1 >> 11) & 3;

  if (op1 == 1)
    {
      int op2 = (hw1 >> 4) & 0x7f;
      if ((op2 & 0x64) == 0x00)
        {
          /* load/store multiple */
          if (ldm_stm32 (c, pc, hw1, hw2))
            return;
          c->PC = pc + 4;
          return;
        }
      if ((op2 & 0x64) == 0x04)
        {
          /* load/store dual, exclusive, table branch */
          int rn = hw1 & 0xf, rt = (hw2 >> 12) & 0xf, rt2 = (hw2 >> 8) & 0xf;
          int p = (hw1 >> 8) & 1, u = (hw1 >> 7) & 1, w = (hw1 >> 5) & 1, l = (hw1 >> 4) & 1;
          if ((hw1 & 0xfe50) == 0xe840 || (hw1 & 0xfe50) == 0xe850)
            {
              if ((hw1 & 0xfff0) == 0xe8d0 && (hw2 & 0xffe0) == 0xf000)
                {
                  /* TBB/TBH */
                  int rm = hw2 & 0xf, h = (hw2 >> 4) & 1;
                  uint32_t base = rn == 15 ? pc + 4 : r[rn];
                  uint32_t off = h ? rd (c, base + r[rm] * 2, 2) : rd (c, base + r[rm], 1);
                  trace (c, pc, "tb%s [r%d, r%d] -> %08x", h ? "h" : "b", rn, rm, pc + 4 + off * 2);
                  c->PC = pc + 4 + off * 2;
                  return;
                }
              if ((hw1 & 0xfff0) == 0xe850 && (hw2 & 0x0f00) == 0x0f00)
                {
                  /* LDREX */
                  uint32_t addr = r[rn] + (hw2 & 0xff) * 4;
                  r[rt] = rd (c, addr, 4);
                  trace (c, pc, "ldrex r%d, [r%d, #%u]", rt, rn, (hw2 & 0xff) * 4);
                  c->PC = pc + 4; return;
                }
              if ((hw1 & 0xfff0) == 0xe840)
                {
                  /* STREX */
                  uint32_t addr = r[rn] + (hw2 & 0xff) * 4;
                  int rdn = (hw2 >> 8) & 0xf;
                  wr (c, addr, r[rt], 4);
                  r[rdn] = 0;
                  trace (c, pc, "strex r%d, r%d, [r%d]", rdn, rt, rn);
                  c->PC = pc + 4; return;
                }
              if ((hw1 & 0xfff0) == 0xe8d0 && (hw2 & 0x0fc0) == 0x0f40)
                {
                  /* LDREXB/H */
                  int sz = (hw2 >> 4) & 3;
                  r[rt] = rd (c, r[rn], sz == 0 ? 1 : 2);
                  trace (c, pc, "ldrex%c r%d, [r%d]", sz ? 'h' : 'b', rt, rn);
                  c->PC = pc + 4; return;
                }
              if ((hw1 & 0xfff0) == 0xe8c0 && (hw2 & 0x0fc0) == 0x0f40)
                {
                  int sz = (hw2 >> 4) & 3, rdn = hw2 & 0xf;
                  wr (c, r[rn], r[rt], sz == 0 ? 1 : 2);
                  r[rdn] = 0;
                  trace (c, pc, "strex%c r%d, r%d, [r%d]", sz ? 'h' : 'b', rdn, rt, rn);
                  c->PC = pc + 4; return;
                }
            }
          /* LDRD/STRD immediate */
          {
            uint32_t imm = (hw2 & 0xff) * 4;
            uint32_t base = rn == 15 ? ((pc + 4) & ~3u) : r[rn];
            uint32_t offaddr = u ? base + imm : base - imm;
            uint32_t addr = p ? offaddr : base;
            if (l)
              {
                r[rt] = rd (c, addr, 4);
                r[rt2] = rd (c, addr + 4, 4);
              }
            else
              {
                wr (c, addr, r[rt], 4);
                wr (c, addr + 4, r[rt2], 4);
              }
            if (w)
              r[rn] = offaddr;
            trace (c, pc, "%s r%d, r%d, [r%d, #%c%u]", l ? "ldrd" : "strd", rt, rt2, rn, u ? '+' : '-', imm);
            c->PC = pc + 4;
            return;
          }
        }
      if ((op2 & 0x60) == 0x20)
        {
          /* data processing (shifted register) */
          int opc = (hw1 >> 5) & 0xf, s = (hw1 >> 4) & 1, rn = hw1 & 0xf;
          int rdn = (hw2 >> 8) & 0xf, rm = hw2 & 0xf;
          int imm5 = (((hw2 >> 12) & 7) << 2) | ((hw2 >> 6) & 3), type = (hw2 >> 4) & 3;
          int srtype, amt;
          uint32_t shifted, a = r[rn];
          int sc;
          decode_imm_shift (type, imm5, &srtype, &amt);
          shifted = shift_c (r[rm], srtype, amt, FLAG_C (c), &sc);
          switch (opc)
            {
            case 0: res = a & shifted; if (rdn == 15) { set_nzc (c, res, sc); break; } r[rdn] = res; if (s) set_nzc (c, res, sc); break;
            case 1: res = a & ~shifted; r[rdn] = res; if (s) set_nzc (c, res, sc); break;
            case 2:
              if (rn == 15) { res = shifted; r[rdn] = res; if (s) set_nzc (c, res, sc); }   /* MOV/shift */
              else { res = a | shifted; r[rdn] = res; if (s) set_nzc (c, res, sc); }
              break;
            case 3:
              if (rn == 15) { res = ~shifted; r[rdn] = res; if (s) set_nzc (c, res, sc); }
              else { res = a | ~shifted; r[rdn] = res; if (s) set_nzc (c, res, sc); }
              break;
            case 4: res = a ^ shifted; if (rdn == 15) { set_nzc (c, res, sc); break; } r[rdn] = res; if (s) set_nzc (c, res, sc); break;
            case 6:
              /* PKHBT/PKHTB */
              if (hw2 & 0x20) res = (a & 0xffff0000u) | (shifted & 0xffff);
              else res = (a & 0xffff) | (shifted & 0xffff0000u);
              r[rdn] = res; break;
            case 8: res = add_with_carry (a, shifted, 0, &cout, &ov); if (rdn == 15) { set_nzcv (c, res, cout, ov); break; } r[rdn] = res; if (s) set_nzcv (c, res, cout, ov); break;
            case 10: res = add_with_carry (a, shifted, FLAG_C (c), &cout, &ov); r[rdn] = res; if (s) set_nzcv (c, res, cout, ov); break;
            case 11: res = add_with_carry (a, ~shifted, FLAG_C (c), &cout, &ov); r[rdn] = res; if (s) set_nzcv (c, res, cout, ov); break;
            case 13: res = add_with_carry (a, ~shifted, 1, &cout, &ov); if (rdn == 15) { set_nzcv (c, res, cout, ov); break; } r[rdn] = res; if (s) set_nzcv (c, res, cout, ov); break;
            case 14: res = add_with_carry (shifted, ~a, 1, &cout, &ov); r[rdn] = res; if (s) set_nzcv (c, res, cout, ov); break;
            default: undefined (c, pc, insn, "dp shifted reg"); return;
            }
          trace (c, pc, "dp32 op%d r%d, r%d, r%d sh%d #%d", opc, rdn, rn, rm, srtype, amt);
          c->PC = pc + 4;
          return;
        }
      /* coprocessor / FP */
      goto coproc;
    }

  if (op1 == 2)
    {
      if (!(hw2 & 0x8000))
        {
          int rn = hw1 & 0xf, rdn = (hw2 >> 8) & 0xf;
          uint32_t i = (hw1 >> 10) & 1, imm3 = (hw2 >> 12) & 7, imm8 = hw2 & 0xff;
          if (!(hw1 & 0x200))
            {
              /* data processing (modified immediate) */
              int opc = (hw1 >> 5) & 0xf, s = (hw1 >> 4) & 1;
              uint32_t imm12 = (i << 11) | (imm3 << 8) | imm8;
              int ic;
              uint32_t imm = thumb_expand_imm_c (imm12, FLAG_C (c), &ic);
              uint32_t a = r[rn];
              switch (opc)
                {
                case 0: res = a & imm; if (rdn == 15) { set_nzc (c, res, ic); break; } r[rdn] = res; if (s) set_nzc (c, res, ic); break;
                case 1: res = a & ~imm; r[rdn] = res; if (s) set_nzc (c, res, ic); break;
                case 2: res = (rn == 15) ? imm : (a | imm); r[rdn] = res; if (s) set_nzc (c, res, ic); break;
                case 3: res = (rn == 15) ? ~imm : (a | ~imm); r[rdn] = res; if (s) set_nzc (c, res, ic); break;
                case 4: res = a ^ imm; if (rdn == 15) { set_nzc (c, res, ic); break; } r[rdn] = res; if (s) set_nzc (c, res, ic); break;
                case 8: res = add_with_carry (a, imm, 0, &cout, &ov); if (rdn == 15) { set_nzcv (c, res, cout, ov); break; } r[rdn] = res; if (s) set_nzcv (c, res, cout, ov); break;
                case 10: res = add_with_carry (a, imm, FLAG_C (c), &cout, &ov); r[rdn] = res; if (s) set_nzcv (c, res, cout, ov); break;
                case 11: res = add_with_carry (a, ~imm, FLAG_C (c), &cout, &ov); r[rdn] = res; if (s) set_nzcv (c, res, cout, ov); break;
                case 13: res = add_with_carry (a, ~imm, 1, &cout, &ov); if (rdn == 15) { set_nzcv (c, res, cout, ov); break; } r[rdn] = res; if (s) set_nzcv (c, res, cout, ov); break;
                case 14: res = add_with_carry (imm, ~a, 1, &cout, &ov); r[rdn] = res; if (s) set_nzcv (c, res, cout, ov); break;
                default: undefined (c, pc, insn, "dp mod imm"); return;
                }
              trace (c, pc, "dpi op%d r%d, r%d, #%08x", opc, rdn, rn, imm);
            }
          else
            {
              /* data processing (plain binary immediate) */
              int opc = (hw1 >> 4) & 0x1f;
              uint32_t imm12 = (i << 11) | (imm3 << 8) | imm8;
              switch (opc)
                {
                case 0x00:  /* ADDW / ADR */
                  if (rn == 15) r[rdn] = ((pc + 4) & ~3u) + imm12;
                  else r[rdn] = r[rn] + imm12;
                  trace (c, pc, "addw r%d, r%d, #%u", rdn, rn, imm12);
                  break;
                case 0x0a:  /* SUBW / ADR */
                  if (rn == 15) r[rdn] = ((pc + 4) & ~3u) - imm12;
                  else r[rdn] = r[rn] - imm12;
                  trace (c, pc, "subw r%d, r%d, #%u", rdn, rn, imm12);
                  break;
                case 0x04:  /* MOVW */
                  r[rdn] = (((hw1 & 0xf) << 12) | (i << 11) | (imm3 << 8) | imm8);
                  trace (c, pc, "movw r%d, #%u", rdn, r[rdn]);
                  break;
                case 0x0c:  /* MOVT */
                  r[rdn] = (r[rdn] & 0xffff) | ((((hw1 & 0xf) << 12) | (i << 11) | (imm3 << 8) | imm8) << 16);
                  trace (c, pc, "movt r%d", rdn);
                  break;
                case 0x10: case 0x12:  /* SSAT */
                  {
                    int sat = (hw2 & 0x1f) + 1, sh = (imm3 << 2) | ((hw2 >> 6) & 3);
                    int srtype = (hw1 & 0x20) ? SRT_ASR : SRT_LSL;
                    int32_t v = (int32_t)shift_c (r[rn], srtype, sh ? sh : (srtype == SRT_ASR ? 32 : 0), 0, &cout);
                    const int32_t mx = (int32_t)((1u << (sat - 1)) - 1), mn = -mx - 1;
                    if (v > mx) { v = mx; c->xpsr |= XPSR_Q; } else if (v < mn) { v = mn; c->xpsr |= XPSR_Q; }
                    r[rdn] = (uint32_t)v;
                    trace (c, pc, "ssat r%d, #%d, r%d", rdn, sat, rn);
                    break;
                  }
                case 0x18: case 0x1a:  /* USAT */
                  {
                    int sat = hw2 & 0x1f, sh = (imm3 << 2) | ((hw2 >> 6) & 3);
                    int srtype = (hw1 & 0x20) ? SRT_ASR : SRT_LSL;
                    int32_t v = (int32_t)shift_c (r[rn], srtype, sh ? sh : (srtype == SRT_ASR ? 32 : 0), 0, &cout);
                    int64_t mx = ((int64_t)1 << sat) - 1;
                    if (v > mx) { v = (int32_t)mx; c->xpsr |= XPSR_Q; } else if (v < 0) { v = 0; c->xpsr |= XPSR_Q; }
                    r[rdn] = (uint32_t)v;
                    trace (c, pc, "usat r%d, #%d, r%d", rdn, sat, rn);
                    break;
                  }
                case 0x14:  /* SBFX */
                  {
                    int lsb = (imm3 << 2) | ((hw2 >> 6) & 3), width = (hw2 & 0x1f) + 1;
                    uint32_t v = (r[rn] >> lsb) & ((width == 32) ? 0xffffffffu : ((1u << width) - 1));
                    r[rdn] = sext (v, width);
                    trace (c, pc, "sbfx r%d, r%d, #%d, #%d", rdn, rn, lsb, width);
                    break;
                  }
                case 0x16:  /* BFI / BFC */
                  {
                    int lsb = (imm3 << 2) | ((hw2 >> 6) & 3), msb = hw2 & 0x1f;
                    int width = msb - lsb + 1;
                    uint32_t mask = width < 1 ? 0 : (width >= 32) ? 0xffffffffu : (((1u << width) - 1) << lsb);
                    uint32_t v = rn == 15 ? 0 : (r[rn] << lsb);
                    r[rdn] = (r[rdn] & ~mask) | (v & mask);
                    trace (c, pc, "bfi r%d, r%d, #%d, #%d", rdn, rn, lsb, width);
                    break;
                  }
                case 0x1c:  /* UBFX */
                  {
                    int lsb = (imm3 << 2) | ((hw2 >> 6) & 3), width = (hw2 & 0x1f) + 1;
                    r[rdn] = (r[rn] >> lsb) & ((width == 32) ? 0xffffffffu : ((1u << width) - 1));
                    trace (c, pc, "ubfx r%d, r%d, #%d, #%d", rdn, rn, lsb, width);
                    break;
                  }
                default: undefined (c, pc, insn, "dp plain imm"); return;
                }
            }
          c->PC = pc + 4;
          return;
        }
      else
        {
          /* branches and miscellaneous control */
          int op = (hw1 >> 4) & 0x7f;
          if ((hw2 & 0xd000) == 0x8000)
            {
              if ((op & 0x38) != 0x38)
                {
                  /* B<cond>.W */
                  int cond = (hw1 >> 6) & 0xf;
                  uint32_t s = (hw1 >> 10) & 1, j1 = (hw2 >> 13) & 1, j2 = (hw2 >> 11) & 1;
                  uint32_t imm = (s << 20) | (j2 << 19) | (j1 << 18) | ((hw1 & 0x3f) << 12) | ((hw2 & 0x7ff) << 1);
                  uint32_t target = pc + 4 + sext (imm, 21);
                  trace (c, pc, "b<%x>.w %08x", cond, target);
                  if (cond_pass (c, cond)) { c->PC = target; return; }
                  c->PC = pc + 4;
                  return;
                }
              switch (op)
                {
                case 0x38: case 0x39:   /* MSR */
                  {
                    int rn = hw1 & 0xf, sysm = hw2 & 0xff;
                    uint32_t v = r[rn];
                    c->look = 1;                /* it may be one of the masks */
                    switch (sysm)
                      {
                      case 0: case 1: case 2: case 3:
                        if (hw2 & 0x400) c->xpsr = (c->xpsr & 0x07ffffff) | (v & 0xf8000000u);
                        if (hw2 & 0x800) c->xpsr = (c->xpsr & ~0x000f0000u) | (v & 0x000f0000u);
                        break;
                      case 8: c->msp = v; if (!(c->control & 2) || (c->xpsr & XPSR_IPSR)) c->SP = v; break;
                      case 9: c->psp = v; if ((c->control & 2) && !(c->xpsr & XPSR_IPSR)) c->SP = v; break;
                      case 16: c->primask = v & 1; break;
                      case 17: c->basepri = v & 0xff; break;
                      case 18: if (v & 0xff && (!c->basepri || (v & 0xff) < c->basepri)) c->basepri = v & 0xff; break;
                      case 19: c->faultmask = v & 1; break;
                      case 20:
                        {
                          uint32_t old = c->control;
                          c->control = v & 7;
                          if (!(c->xpsr & XPSR_IPSR) && ((old ^ v) & 2))
                            {
                              if (v & 2) { c->msp = c->SP; c->SP = c->psp; }
                              else { c->psp = c->SP; c->SP = c->msp; }
                            }
                          break;
                        }
                      }
                    trace (c, pc, "msr sysm%d, r%d (%08x)", sysm, rn, v);
                    break;
                  }
                case 0x3a:   /* hints */
                  trace (c, pc, "hint");
                  break;
                case 0x3b:   /* barriers */
                  trace (c, pc, "barrier");
                  break;
                case 0x3e: case 0x3f:   /* MRS */
                  {
                    int rdn = (hw2 >> 8) & 0xf, sysm = hw2 & 0xff;
                    uint32_t v = 0;
                    switch (sysm)
                      {
                      case 0: v = c->xpsr & 0xf80f0000u; break;
                      case 1: v = c->xpsr & XPSR_IPSR; break;
                      case 2: v = c->xpsr & 0xf80f01ffu; break;
                      case 3: v = c->xpsr & 0xf80f0000u; break;
                      case 5: v = c->xpsr & XPSR_IPSR; break;
                      case 6: v = c->xpsr & 0xf80f01ffu; break;
                      case 8: v = (c->control & 2) && !(c->xpsr & XPSR_IPSR) ? c->msp : c->SP; break;
                      case 9: v = (c->control & 2) && !(c->xpsr & XPSR_IPSR) ? c->SP : c->psp; break;
                      case 16: v = c->primask; break;
                      case 17: v = c->basepri; break;
                      case 18: v = c->basepri; break;
                      case 19: v = c->faultmask; break;
                      case 20: v = c->control; break;
                      }
                    r[rdn] = v;
                    trace (c, pc, "mrs r%d, sysm%d (=%08x)", rdn, sysm, v);
                    break;
                  }
                case 0x7f:
                  trap (c, pc);
                  return;
                default:
                  undefined (c, pc, insn, "misc control");
                  return;
                }
              c->PC = pc + 4;
              return;
            }
          else
            {
              /* B.W / BL */
              uint32_t s = (hw1 >> 10) & 1, j1 = (hw2 >> 13) & 1, j2 = (hw2 >> 11) & 1;
              uint32_t i1 = !(j1 ^ s), i2 = !(j2 ^ s);
              uint32_t imm = (s << 24) | (i1 << 23) | (i2 << 22) | ((hw1 & 0x3ff) << 12) | ((hw2 & 0x7ff) << 1);
              uint32_t target = pc + 4 + sext (imm, 25);
              if (hw2 & 0x4000)
                {
                  c->LR = (pc + 4) | 1;
                  trace (c, pc, "bl %08x %s", target, c->sym ? c->sym (c->ctx, target) : "");
                }
              else
                trace (c, pc, "b.w %08x", target);
              c->PC = target;
              return;
            }
        }
    }

  /* op1 == 3 */
  {
    int op2 = (hw1 >> 4) & 0x7f;
    if ((op2 & 0x71) == 0x00 || (op2 & 0x67) == 0x01 || (op2 & 0x67) == 0x03 || (op2 & 0x67) == 0x05)
      {
        /* load/store single (store: op2 & 0x71 == 0; loads: byte 0x01/0x11, halfword 0x03/0x13, word 0x05/0x15) */
        int rn = hw1 & 0xf, rt = (hw2 >> 12) & 0xf;
        int size = (hw1 >> 5) & 3;       /* 0 byte, 1 half, 2 word */
        int l = (hw1 >> 4) & 1;
        int sgn = (hw1 >> 8) & 1;
        uint32_t addr, base = r[rn];
        int wback = 0; uint32_t wbval = 0;
        int preload = 0;

        if (rn == 15)
          {
            uint32_t imm12 = hw2 & 0xfff;
            base = (pc + 4) & ~3u;
            addr = (hw1 & 0x80) ? base + imm12 : base - imm12;
            if (rt == 15 && l && size != 2) { trace (c, pc, "pld"); c->PC = pc + 4; return; }
          }
        else if (hw1 & 0x80)
          {
            addr = base + (hw2 & 0xfff);     /* immediate 12 */
          }
        else if ((hw2 & 0x800) == 0)
          {
            /* register offset */
            int rm = hw2 & 0xf, sh = (hw2 >> 4) & 3;
            if ((hw2 & 0x0fc0) != 0 && (hw2 & 0x0fc0) != 0x0000)
              {
                if (hw2 & 0x0f00) { undefined (c, pc, insn, "ldst reg"); return; }
              }
            addr = base + (r[rm] << sh);
          }
        else
          {
            /* immediate 8: P/U/W in bits 10..8 */
            int p = (hw2 >> 10) & 1, u = (hw2 >> 9) & 1, w = (hw2 >> 8) & 1;
            uint32_t imm8 = hw2 & 0xff;
            uint32_t offaddr = u ? base + imm8 : base - imm8;
            if (p && !w && u)
              {
                /* LDRT etc.: treat as normal */
                addr = offaddr;
              }
            else
              {
                addr = p ? offaddr : base;
                if (w) { wback = 1; wbval = offaddr; }
                else if (!p) { wback = 1; wbval = offaddr; }
              }
            if (rt == 15 && l && size != 2 && !p) preload = 1;
          }
        if (preload) { c->PC = pc + 4; return; }
        if (l)
          {
            uint32_t v;
            switch (size)
              {
              case 0: v = rd (c, addr, 1); if (sgn) v = sext (v, 8); break;
              case 1: v = rd (c, addr, 2); if (sgn) v = sext (v, 16); break;
              default: v = rd (c, addr, 4); break;
              }
            if (rt == 15 && size == 2)
              {
                if (wback) r[rn] = wbval;
                trace (c, pc, "ldr pc, [r%d] -> %08x", rn, v);
                branch_write_pc (c, v);
                return;
              }
            if (rt == 15) { undefined (c, pc, insn, "ld pc"); return; }
            if (wback) r[rn] = wbval;
            r[rt] = v;
            trace (c, pc, "ldr%s%s.w r%d, [r%d] (=%08x @%08x)", sgn ? "s" : "", size == 0 ? "b" : size == 1 ? "h" : "", rt, rn, v, addr);
          }
        else
          {
            wr (c, addr, r[rt], size == 0 ? 1 : size == 1 ? 2 : 4);
            if (wback) r[rn] = wbval;
            trace (c, pc, "str%s.w r%d, [r%d] (@%08x)", size == 0 ? "b" : size == 1 ? "h" : "", rt, rn, addr);
          }
        c->PC = pc + 4;
        return;
      }
    if ((op2 & 0x70) == 0x20)
      {
        /* data processing (register): shifts, extends, misc */
        int rn = hw1 & 0xf, rdn = (hw2 >> 8) & 0xf, rm = hw2 & 0xf;
        int opa = (hw1 >> 4) & 0xf;
        if ((hw2 & 0xf000) == 0xf000 && (hw2 & 0x00f0) == 0x0000 && (opa & 0x8) == 0)
          {
            /* LSL/LSR/ASR/ROR register */
            int type = (hw1 >> 5) & 3, s = (hw1 >> 4) & 1;
            static const int map[4] = { SRT_LSL, SRT_LSR, SRT_ASR, SRT_ROR };
            res = shift_c (r[rn], map[type], r[rm] & 0xff, FLAG_C (c), &cout);
            r[rdn] = res;
            if (s) set_nzc (c, res, cout);
            trace (c, pc, "shift.w r%d, r%d, r%d", rdn, rn, rm);
          }
        else if ((hw2 & 0xf000) == 0xf000 && (hw2 & 0x0080) == 0x0080 && (opa & 0x8) == 0)
          {
            /* SXTH/UXTH/SXTB/UXTB (+ A variants with rn != 15) */
            int rot = (hw2 >> 4) & 3;
            uint32_t v = r[rm];
            v = (v >> (rot * 8)) | (v << (-rot * 8 & 31));
            switch ((hw1 >> 4) & 7)
              {
              case 0: v = sext (v, 16); break;
              case 1: v = v & 0xffff; break;
              case 4: v = sext (v, 8); break;
              case 5: v = v & 0xff; break;
              case 2: v = (sext (v & 0xff, 8) & 0xffff) | (sext ((v >> 16) & 0xff, 8) << 16); break;  /* SXTB16 */
              case 3: v = (v & 0xff) | ((v >> 16) & 0xff) << 16; break;
              default: undefined (c, pc, insn, "xt"); return;
              }
            if (rn != 15) v += r[rn];
            r[rdn] = v;
            trace (c, pc, "xt.w r%d, r%d, r%d", rdn, rn, rm);
          }
        else if ((hw2 & 0xf000) == 0xf000 && (opa & 0xc) == 0x8 && (hw2 & 0x80) == 0x80)
          {
            /* misc: CLZ, RBIT, REV, REV16, REVSH, SEL, QADD etc. */
            int o1 = (hw1 >> 4) & 3, o2 = (hw2 >> 4) & 3;
            uint32_t v = r[rm];
            if (o1 == 3 && o2 == 0) r[rdn] = v ? __builtin_clz (v) : 32;
            else if (o1 == 1 && o2 == 0) r[rdn] = __builtin_bswap32 (v);
            else if (o1 == 1 && o2 == 1) r[rdn] = ((v & 0xff00ff00u) >> 8) | ((v & 0x00ff00ffu) << 8);
            else if (o1 == 1 && o2 == 2)
              {
                uint32_t b = 0; int i; for (i = 0; i < 32; i++) if (v & (1u << i)) b |= 1u << (31 - i);
                r[rdn] = b;
              }
            else if (o1 == 1 && o2 == 3) r[rdn] = sext (((v & 0xff) << 8) | ((v >> 8) & 0xff), 16);
            else if (o1 == 2 && o2 == 0)
              {
                /* SEL */
                uint32_t ge = (c->xpsr >> 16) & 0xf, a = r[rn], out = 0; int i;
                for (i = 0; i < 4; i++)
                  out |= ((ge & (1u << i)) ? a : v) & (0xffu << (8 * i));
                r[rdn] = out;
              }
            else { undefined (c, pc, insn, "misc dp"); return; }
            trace (c, pc, "misc r%d, r%d", rdn, rm);
          }
        else if ((hw2 & 0xf000) == 0xf000 && (opa & 0x8) == 0x8 && (hw2 & 0xf0) != 0x80 && (hw2 & 0xf0) != 0x90 && (hw2 & 0xf0) != 0xa0 && (hw2 & 0xf0) != 0xb0)
          {
            /* parallel add/sub (UADD8, UHADD, SADD16 ...) : implement UADD8 and SADD16/USUB8 basics */
            int o1 = (hw1 >> 4) & 7, o2 = (hw2 >> 4) & 7;
            uint32_t a = r[rn], b = r[rm], ge = 0, out = 0; int i;
            if (o1 == 0 && o2 == 4)         /* UADD8 */
              {
                for (i = 0; i < 4; i++)
                  {
                    uint32_t s = ((a >> (8 * i)) & 0xff) + ((b >> (8 * i)) & 0xff);
                    out |= (s & 0xff) << (8 * i);
                    if (s >= 0x100) ge |= 1u << i;
                  }
                r[rdn] = out; c->xpsr = (c->xpsr & ~0xf0000u) | (ge << 16);
              }
            else if (o1 == 4 && o2 == 4)    /* USUB8 */
              {
                for (i = 0; i < 4; i++)
                  {
                    int32_t s = (int32_t)((a >> (8 * i)) & 0xff) - (int32_t)((b >> (8 * i)) & 0xff);
                    out |= ((uint32_t)s & 0xff) << (8 * i);
                    if (s >= 0) ge |= 1u << i;
                  }
                r[rdn] = out; c->xpsr = (c->xpsr & ~0xf0000u) | (ge << 16);
              }
            else if (o1 == 0 && o2 == 6)    /* UHADD8 */
              {
                for (i = 0; i < 4; i++)
                  out |= ((((a >> (8 * i)) & 0xff) + ((b >> (8 * i)) & 0xff)) >> 1) << (8 * i);
                r[rdn] = out;
              }
            else { undefined (c, pc, insn, "parallel add/sub"); return; }
            trace (c, pc, "parallel r%d", rdn);
          }
        else
          {
            undefined (c, pc, insn, "dp register");
            return;
          }
        c->PC = pc + 4;
        return;
      }
    if ((op2 & 0x78) == 0x30)
      {
        /* multiply, multiply accumulate, absolute difference */
        int rn = hw1 & 0xf, ra = (hw2 >> 12) & 0xf, rdn = (hw2 >> 8) & 0xf, rm = hw2 & 0xf;
        int o1 = (hw1 >> 4) & 7, o2 = (hw2 >> 4) & 3;
        uint32_t a = r[rn], b = r[rm];
        switch (o1)
          {
          case 0:
            if (o2 == 0) r[rdn] = (ra == 15) ? a * b : r[ra] + a * b;
            else if (o2 == 1) r[rdn] = r[ra] - a * b;
            else { undefined (c, pc, insn, "mul"); return; }
            break;
          case 1:
            {
              int32_t x = (hw2 & 0x20) ? (int16_t)(a >> 16) : (int16_t)a;
              int32_t y = (hw2 & 0x10) ? (int16_t)(b >> 16) : (int16_t)b;
              int64_t p = (int64_t)x * y;
              if (ra != 15)
                {
                  int64_t s = p + (int32_t)r[ra];
                  if (s != (int32_t)s) c->xpsr |= XPSR_Q;
                  r[rdn] = (uint32_t)s;
                }
              else
                r[rdn] = (uint32_t)p;
              break;
            }
          case 3:  /* SMULWB/T, SMLAWB/T */
            {
              int32_t y = (hw2 & 0x10) ? (int16_t)(b >> 16) : (int16_t)b;
              int64_t p = ((int64_t)(int32_t)a * y) >> 16;
              if (ra != 15) p += (int32_t)r[ra];
              r[rdn] = (uint32_t)p;
              break;
            }
          case 5:  /* SMMUL / SMMLA */
            {
              uint64_t p = (uint64_t)((int64_t)(int32_t)a * (int32_t)b);
              if (ra != 15) p += (uint64_t)r[ra] << 32;
              if (hw2 & 0x10) p += 0x80000000u;
              r[rdn] = (uint32_t)(p >> 32);
              break;
            }
          case 7:  /* USAD8 / USADA8 */
            {
              uint32_t s = 0; int i;
              for (i = 0; i < 4; i++) s += abs ((int)((a >> (8 * i)) & 0xff) - (int)((b >> (8 * i)) & 0xff));
              r[rdn] = (ra == 15) ? s : r[ra] + s;
              break;
            }
          default: undefined (c, pc, insn, "mul group"); return;
          }
        trace (c, pc, "mul r%d, r%d, r%d, r%d", rdn, rn, rm, ra);
        c->PC = pc + 4;
        return;
      }
    if ((op2 & 0x78) == 0x38)
      {
        /* long multiply, divide */
        int rn = hw1 & 0xf, rdlo = (hw2 >> 12) & 0xf, rdhi = (hw2 >> 8) & 0xf, rm = hw2 & 0xf;
        int o1 = (hw1 >> 4) & 7, o2 = (hw2 >> 4) & 0xf;
        uint32_t a = r[rn], b = r[rm];
        switch (o1)
          {
          case 0: { int64_t p = (int64_t)(int32_t)a * (int32_t)b; r[rdlo] = (uint32_t)p; r[rdhi] = (uint32_t)(p >> 32); break; }
          case 1: r[rdhi] = !b ? 0 : b == ~0u ? 0u - a : (uint32_t)((int32_t)a / (int32_t)b); break;   /* SDIV (rdhi = Rd) */
          case 2: { uint64_t p = (uint64_t)a * b; r[rdlo] = (uint32_t)p; r[rdhi] = (uint32_t)(p >> 32); break; }
          case 3: r[rdhi] = b ? a / b : 0; break;   /* UDIV */
          case 4:
            if (o2 == 0) { int64_t p = (int64_t)(int32_t)a * (int32_t)b + (int64_t)(((uint64_t)r[rdhi] << 32) | r[rdlo]); r[rdlo] = (uint32_t)p; r[rdhi] = (uint32_t)(p >> 32); }
            else if ((o2 & 0xc) == 0x8)
              {
                int32_t x = (o2 & 2) ? (int16_t)(a >> 16) : (int16_t)a;
                int32_t y = (o2 & 1) ? (int16_t)(b >> 16) : (int16_t)b;
                int64_t p = (int64_t)x * y + (int64_t)(((uint64_t)r[rdhi] << 32) | r[rdlo]);
                r[rdlo] = (uint32_t)p; r[rdhi] = (uint32_t)(p >> 32);
              }
            else { undefined (c, pc, insn, "smlal*"); return; }
            break;
          case 6:
            if (o2 == 0) { uint64_t p = (uint64_t)a * b + (((uint64_t)r[rdhi] << 32) | r[rdlo]); r[rdlo] = (uint32_t)p; r[rdhi] = (uint32_t)(p >> 32); }
            else if (o2 == 6) { uint64_t p = (uint64_t)a * b + r[rdlo] + r[rdhi]; r[rdlo] = (uint32_t)p; r[rdhi] = (uint32_t)(p >> 32); }
            else { undefined (c, pc, insn, "umlal*"); return; }
            break;
          default: undefined (c, pc, insn, "long mul"); return;
          }
        trace (c, pc, "lmul/div r%d:r%d, r%d, r%d", rdhi, rdlo, rn, rm);
        c->PC = pc + 4;
        return;
      }
  }

coproc:
  /* ---------------- FP (VFPv4-SP) and coprocessor ---------------- */
  {
    int cop = (hw2 >> 8) & 0xf;
    if (cop == 10 || cop == 11)
      {
        int D = (hw1 >> 6) & 1, N = (hw2 >> 7) & 1, M = (hw2 >> 5) & 1;
        int vd = ((hw1 & 0xf) << 0) ;
        int rn = hw1 & 0xf;
        int vn = rn, vm = hw2 & 0xf;
        int sd = ((hw2 >> 12) & 0xf) * 2 + D;
        int sn = vn * 2 + N;
        int sm = vm * 2 + M;
        int dp = cop == 11;
        (void)vd;
        if ((hw1 & 0xfe00) == 0xec00 || (hw1 & 0xfe00) == 0xed00)
          {
            /* extension register load/store */
            int p = (hw1 >> 8) & 1, u = (hw1 >> 7) & 1, w = (hw1 >> 5) & 1, l = (hw1 >> 4) & 1;
            uint32_t imm = (hw2 & 0xff) * 4;
            if ((hw1 & 0xfe00) == 0xec00 && !p && !u && !w)
              {
                /* VMOV between two core regs and two singles (64-bit transfer), or a double */
                int rt = (hw2 >> 12) & 0xf, rt2 = hw1 & 0xf;
                if (dp ? M : sm == 31)
                  {
                    undefined (c, pc, insn, "vfp register");
                    return;
                  }
                if (l) { r[rt] = c->s[sm]; r[rt2] = c->s[sm + 1]; }
                else { c->s[sm] = r[rt]; c->s[sm + 1] = r[rt2]; }
                trace (c, pc, "vmov 64 r%d,r%d <-> s%d", rt, rt2, sm);
                c->PC = pc + 4;
                return;
              }
            if (p && !w)
              {
                /* VLDR/VSTR */
                uint32_t base = rn == 15 ? ((pc + 4) & ~3u) : r[rn];
                uint32_t addr = u ? base + imm : base - imm;
                if (dp) sd = (hw2 >> 12) & 0xf;
                if (dp && D)            /* this FPU has 16 doubles */
                  {
                    undefined (c, pc, insn, "vfp register");
                    return;
                  }
                if (dp)
                  {
                    if (l) { c->s[sd * 2] = rd (c, addr, 4); c->s[sd * 2 + 1] = rd (c, addr + 4, 4); }
                    else { wr (c, addr, c->s[sd * 2], 4); wr (c, addr + 4, c->s[sd * 2 + 1], 4); }
                  }
                else
                  {
                    if (l) c->s[sd] = rd (c, addr, 4); else wr (c, addr, c->s[sd], 4);
                  }
                trace (c, pc, "%s s%d, [r%d, #%c%u]", l ? "vldr" : "vstr", sd, rn, u ? '+' : '-', imm);
                c->PC = pc + 4;
                return;
              }
            /* VLDM/VSTM/VPUSH/VPOP */
            {
              int regs = hw2 & 0xff, i;
              uint32_t base = r[rn];
              uint32_t addr = u ? base : base - imm;
              if (dp) { sd = ((D << 4) | ((hw2 >> 12) & 0xf)) * 2; }
              if (dp) regs &= ~1;       /* FLDMX and FSTMX: the last word is only passed over */
              if (sd + regs > 32)
                {
                  undefined (c, pc, insn, "vfp registers");
                  return;
                }
              for (i = 0; i < regs; i++)
                {
                  if (l) c->s[sd + i] = rd (c, addr, 4); else wr (c, addr, c->s[sd + i], 4);
                  addr += 4;
                }
              if (w) r[rn] = u ? base + imm : base - imm;
              trace (c, pc, "%s r%d%s, s%d..+%d", l ? "vldm" : "vstm", rn, w ? "!" : "", sd, regs);
              c->PC = pc + 4;
              return;
            }
          }
        if ((hw1 & 0xff00) == 0xee00 && (hw2 & 0x10))
          {
            /* 8/16/32-bit transfer between core and extension registers */
            int rt = (hw2 >> 12) & 0xf;
            int opc = (hw1 >> 4) & 0xf;
            if ((hw1 & 0xffe0) == 0xee00 || (hw1 & 0xffe0) == 0xee10)
              {
                /* VMOV single <-> core: opc bit4 = to core */
                int vn2 = rn * 2 + N;
                if (hw1 & 0x10) { r[rt] = c->s[vn2]; trace (c, pc, "vmov r%d, s%d", rt, vn2); }
                else { c->s[vn2] = r[rt]; trace (c, pc, "vmov s%d, r%d", vn2, rt); }
                c->PC = pc + 4;
                return;
              }
            if ((hw1 & 0xfff0) == 0xeee0 || (hw1 & 0xfff0) == 0xeef0)
              {
                /* VMSR / VMRS */
                int reg = hw1 & 0xf;
                if (hw1 & 0x10)
                  {
                    if (reg == 1)
                      {
                        if (rt == 15) c->xpsr = (c->xpsr & 0x0fffffff) | (c->fpscr & 0xf0000000u);
                        else r[rt] = c->fpscr;
                      }
                    else if (reg == 0) r[rt] = 0x41023040;   /* FPSID */
                    else if (reg == 7) r[rt] = 0x10110021;   /* MVFR0 */
                    else if (reg == 6) r[rt] = 0x11000011;   /* MVFR1 */
                    else r[rt] = 0;
                    trace (c, pc, "vmrs r%d, reg%d", rt, reg);
                  }
                else
                  {
                    if (reg == 1) c->fpscr = r[rt];
                    trace (c, pc, "vmsr reg%d, r%d", reg, rt);
                  }
                c->PC = pc + 4;
                return;
              }
            undefined (c, pc, insn, "vfp transfer");
            return;
            (void)opc;
          }
        if ((hw1 & 0xff00) == 0xee00 && !(hw2 & 0x10))
          {
            /* data processing, single precision */
            int o1 = ((hw1 >> 7) & 1) << 2 | ((hw1 >> 4) & 3);   /* bits 23, 21 and 20 */
            int opc3 = (hw2 >> 6) & 3;
            float a = f32 (c->s[sn]), b = f32 (c->s[sm]);
            float res_f;
            if (dp) { undefined (c, pc, insn, "double precision"); return; }
            switch (o1)
              {
              case 0: res_f = f32 (c->s[sd]) + ((opc3 & 1) ? -(a * b) : a * b); break;              /* VMLA/VMLS */
              case 1: res_f = (opc3 & 1) ? -f32 (c->s[sd]) - a * b : a * b - f32 (c->s[sd]); break; /* VNMLA/VNMLS */
              case 2: res_f = (opc3 & 1) ? -(a * b) : a * b; break;                                 /* VMUL/VNMUL */
              case 3: res_f = (opc3 & 1) ? a - b : a + b; break;                                    /* VADD/VSUB */
              case 4: res_f = a / b; break;                                                         /* VDIV */
              case 5: res_f = (opc3 & 1) ? fmaf (-a, b, -f32 (c->s[sd])) : fmaf (a, b, -f32 (c->s[sd])); break; /* VFNMA/VFNMS */
              case 6: res_f = (opc3 & 1) ? fmaf (-a, b, f32 (c->s[sd])) : fmaf (a, b, f32 (c->s[sd])); break;   /* VFMA/VFMS */
              case 7:
                if (!(opc3 & 1))
                  {
                    /* VMOV immediate */
                    uint32_t imm8 = ((hw1 & 0xf) << 4) | (hw2 & 0xf);
                    uint32_t imm = ((imm8 & 0x80) << 24) | (((imm8 & 0x40) ? 0x3e000000u : 0x40000000u)) | ((imm8 & 0x3f) << 19);
                    c->s[sd] = imm;
                    trace (c, pc, "vmov.f32 s%d, #%08x", sd, imm);
                    c->PC = pc + 4;
                    return;
                  }
                /* other: opc2 = hw1 & 0xf */
                switch (hw1 & 0xf)
                  {
                  case 0:
                    if (opc3 == 1) c->s[sd] = c->s[sm];                                  /* VMOV */
                    else c->s[sd] = c->s[sm] & 0x7fffffffu;                              /* VABS */
                    c->PC = pc + 4; trace (c, pc, "vmov/vabs s%d, s%d", sd, sm); return;
                  case 1:
                    if (opc3 == 1) c->s[sd] = c->s[sm] ^ 0x80000000u;                    /* VNEG */
                    else c->s[sd] = u32f (sqrtf (b));                                    /* VSQRT */
                    c->PC = pc + 4; trace (c, pc, "vneg/vsqrt s%d, s%d", sd, sm); return;
                  case 4: fp_cmp (c, f32 (c->s[sd]), b); c->PC = pc + 4; trace (c, pc, "vcmp s%d, s%d", sd, sm); return;
                  case 5: fp_cmp (c, f32 (c->s[sd]), 0.0f); c->PC = pc + 4; trace (c, pc, "vcmp s%d, #0", sd); return;
                  case 8:
                    /* VCVT from integer: opc3 bit0 (op) = signed */
                    c->s[sd] = (hw2 & 0x80) ? u32f ((float)(int32_t)c->s[sm]) : u32f ((float)c->s[sm]);
                    c->PC = pc + 4; trace (c, pc, "vcvt.f32 s%d, s%d", sd, sm); return;
                  case 12: case 13:
                    {
                      /* VCVT to integer: opc2 bit0 = signed; opc3 bit0 = round toward zero (1) else FPSCR */
                      float v = b;
                      int rz = (hw2 & 0x80) != 0;
                      if (hw1 & 1)
                        {
                          int32_t iv;
                          if (v != v) iv = 0;
                          else if (v >= 2147483648.0f) iv = 0x7fffffff;
                          else if (v <= -2147483648.0f) iv = (int32_t)0x80000000;
                          else iv = rz ? (int32_t)v : (int32_t)nearbyintf (v);
                          c->s[sd] = (uint32_t)iv;
                        }
                      else
                        {
                          uint32_t uv;
                          if (v != v || v <= 0) uv = 0;
                          else if (v >= 4294967296.0f) uv = 0xffffffffu;
                          else uv = rz ? (uint32_t)v : (uint32_t)nearbyintf (v);
                          c->s[sd] = uv;
                        }
                      c->PC = pc + 4; trace (c, pc, "vcvt.%c32.f32 s%d, s%d", (hw1 & 1) ? 's' : 'u', sd, sm); return;
                    }
                  case 7:
                    /* VCVT between single and double: unsupported */
                    undefined (c, pc, insn, "vcvt f64"); return;
                  default:
                    undefined (c, pc, insn, "vfp other"); return;
                  }
              default:
                undefined (c, pc, insn, "vfp dp"); return;
              }
            c->s[sd] = u32f (res_f);
            trace (c, pc, "vfp op%d s%d, s%d, s%d", o1, sd, sn, sm);
            c->PC = pc + 4;
            return;
          }
        undefined (c, pc, insn, "vfp");
        return;
      }
    /* other coprocessors (CP15 etc.) */
    undefined (c, pc, insn, "coprocessor");
  }
}

/* ---------------- step ---------------- */

/* Cycles as in the core's Technical Reference Manual, roughly: 1 for most
   instructions, 1 more for a load and to fill the pipeline after a branch that
   is taken; 2 for a 32-bit one, which stands for the wait states of the flash.  */
static int
is_load16 (uint16_t op)
{
  switch (op >> 12)
    {
    case 4: return op & 0x0800;                 /* LDR from the literal pool */
    case 5: return (op & 0x0e00) >= 0x0600;     /* a register offset */
    case 6: case 7: case 8: case 9: return op & 0x0800;
    case 11: return (op & 0x0e00) == 0x0c00;    /* POP */
    case 12: return op & 0x0800;                /* LDM */
    default: return 0;
    }
}

static inline void
step (armcpu_t *c)
{
  uint32_t pc;
  uint16_t hw1;

  if (c->look)
    {
      const int exc = pending_best (c);
      c->look = 0;
      if (exc >= 0)
        exc_enter (c, exc);
    }

  pc = c->PC;
  c->fetch_failed = 0;
  hw1 = fetch16 (c, pc);
  if (c->fetch_failed)
    return;

  /* IT block: skip instructions whose condition fails.  Its last instruction
     is still inside of it: that one sets no flags either.  */
  c->in_it = in_it_block (c);
  if (c->in_it)
    {
      uint32_t it = it_get (c);
      int cond = it >> 4;
      int pass = cond_pass (c, cond);
      it_advance (c);
      if (!pass)
        {
          uint32_t len = ((hw1 & 0xe000) == 0xe000 && (hw1 & 0x1800)) ? 4 : 2;
          trace (c, pc, "(skipped by IT)");
          c->PC = pc + len;
          c->cycles += 1;
          c->insns++;
          return;
        }
    }

  if ((hw1 & 0xe000) == 0xe000 && (hw1 & 0x1800))
    {
      uint16_t hw2 = fetch16 (c, pc + 2);
      if (c->fetch_failed)
        return;
      exec32 (c, hw1, hw2, pc);
      c->cycles += c->PC == pc + 4 ? 2 : 3;
    }
  else
    {
      exec16 (c, hw1, pc);
      c->cycles += 1 + (c->PC != pc + 2) + !!is_load16 (hw1);
    }
  c->insns++;
}

#include "armv7m_ops.h"

/* Asleep it wakes for an exception that it would take, or that only a mask
   holds back.  */
void
arm_run (armcpu_t *c, uint64_t until)
{
  if (!c->ops && c->flash)
    c->ops = make_ops (c);
  while (c->cycles < until && !c->halted)
    {
      if (c->sleeping)
        {
          if (!arm_wakeup_pending (c))
            {
              c->cycles = until;
              return;
            }
          c->sleeping = 0;
        }
      if (c->trace || !c->ops)
        step (c);
      else
        run_ops (c, until);
    }
}
