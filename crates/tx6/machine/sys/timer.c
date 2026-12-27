/* General-purpose timers (TIMER0 @ 0x20043000, 8 timers) and the core
   timer (TCNTL @ 0x1FC03000).  */
#include "sim.h"

/* ---------------- GP timers ---------------- */

struct gpt_unit
{
  uint32_t cfg, per, wid, dly;
  uint64_t start;        /* cycle when the current period started */
  int running;
  ev_t ev;
  int idx;
};

struct gpt
{
  bfsim_t *sd;
  uint32_t run, stop_cfg, data_imsk, stat_imsk, trg_msk, trg_ie, data_ilat, stat_ilat;
  uint32_t bcast_per, bcast_wid, bcast_dly;
  struct gpt_unit t[8];
};

enum { SINGLE_PULSE = 13 };     /* TMODE: PWMOUT once */

static int
gpt_sid (int n)
{
  return SID_TIMER0_TMR0 + n;
}

/* How far the counter runs, in cycles of SCLK0: CLKSEL is taken for 0, no other
   clock is connected.  A single pulse is its delay and its width, and PER does
   not count.  With 0 it runs through all its 32 bits.  */
static uint64_t
gpt_length (const struct gpt_unit *u)
{
  const uint64_t n = (u->cfg & 0xf) == SINGLE_PULSE ? (uint64_t)u->dly + u->wid : u->per;
  return n ? n : 0x100000000ULL;
}

static void
gpt_update_irq (struct gpt *g)
{
  int n;
  for (n = 0; n < 8; n++)
    {
      int level = (g->data_ilat & (1u << n)) && !(g->data_imsk & (1u << n));
      sec_assert (g->sd, gpt_sid (n), level);
    }
}

static void
gpt_expire (bfsim_t *sd, void *arg)
{
  struct gpt_unit *u = arg;
  struct gpt *g = sd->gpt;
  if (!u->running)
    return;
  g->data_ilat |= 1u << u->idx;
  gpt_update_irq (g);
  u->start = sd->cycles;
  if ((u->cfg & 0xf) == SINGLE_PULSE)
    {
      u->running = 0;
      g->run &= ~(1u << u->idx);
      return;
    }
  sched_in (sd, &u->ev, SCLK_TO_CYC (gpt_length (u)));
}

static void
gpt_start (struct gpt *g, int n)
{
  struct gpt_unit *u = &g->t[n];
  if (u->running)
    return;
  u->running = 1;
  u->start = g->sd->cycles;
  sched_in (g->sd, &u->ev, SCLK_TO_CYC (gpt_length (u)));
  if (g->sd->trace_irq)
    sim_log (g->sd, "TIMER0 tmr%d start cfg %04x per %u (%.1f us)", n, u->cfg, u->per,
             (double)u->per / (SCLK0_HZ / 1000000.0));
}

static void
gpt_stop (struct gpt *g, int n)
{
  struct gpt_unit *u = &g->t[n];
  u->running = 0;
  sched_cancel (g->sd, &u->ev);
}

static uint32_t
gpt_read (bfdev_t *d, uint32_t off, int sz)
{
  struct gpt *g = d->priv;
  (void)sz;
  if (off >= 0x60 && off < 0x60 + 8 * 0x20)
    {
      int n = (off - 0x60) / 0x20;
      struct gpt_unit *u = &g->t[n];
      switch ((off - 0x60) % 0x20)
        {
        case 0x00: return u->cfg;
        case 0x04:
          if (!u->running)
            return 0;
          {
            uint64_t el = (d->sd->cycles - u->start) / (CCLK_HZ / SCLK0_HZ);
            return (uint32_t)(el % gpt_length (u));
          }
        case 0x08: return u->per;
        case 0x0c: return u->wid;
        case 0x10: return u->dly;
        }
      return 0;
    }
  switch (off)
    {
    case 0x04: return g->run;
    case 0x10: return g->stop_cfg;
    case 0x1c: return g->data_imsk;
    case 0x20: return g->stat_imsk;
    case 0x24: return g->trg_msk;
    case 0x28: return g->trg_ie;
    case 0x2c: return g->data_ilat;
    case 0x30: return g->stat_ilat;
    case 0x34: return 0;
    case 0x38: return g->bcast_per;
    case 0x3c: return g->bcast_wid;
    case 0x40: return g->bcast_dly;
    }
  return 0;
}

static void
gpt_write (bfdev_t *d, uint32_t off, uint32_t val, int sz)
{
  struct gpt *g = d->priv;
  int n;
  (void)sz;
  if (off >= 0x60 && off < 0x60 + 8 * 0x20)
    {
      struct gpt_unit *u = &g->t[(off - 0x60) / 0x20];
      switch ((off - 0x60) % 0x20)
        {
        case 0x00: u->cfg = val; break;
        case 0x08: u->per = val; break;
        case 0x0c: u->wid = val; break;
        case 0x10: u->dly = val; break;
        }
      return;
    }
  switch (off)
    {
    case 0x04:
      for (n = 0; n < 8; n++)
        if (val & (1u << n)) gpt_start (g, n); else gpt_stop (g, n);
      g->run = val & 0xff;
      break;
    case 0x08:
      for (n = 0; n < 8; n++) if (val & (1u << n)) gpt_start (g, n);
      g->run |= val & 0xff;
      break;
    case 0x0c:
      for (n = 0; n < 8; n++) if (val & (1u << n)) gpt_stop (g, n);
      g->run &= ~val;
      break;
    case 0x10: g->stop_cfg = val; break;
    case 0x14: g->stop_cfg |= val; break;
    case 0x18: g->stop_cfg &= ~val; break;
    case 0x1c: g->data_imsk = val; gpt_update_irq (g); break;
    case 0x20: g->stat_imsk = val; break;
    case 0x24: g->trg_msk = val; break;
    case 0x28: g->trg_ie = val; break;
    case 0x2c: g->data_ilat &= ~val; gpt_update_irq (g); break;   /* W1C */
    case 0x30: g->stat_ilat &= ~val; break;
    case 0x38: g->bcast_per = val; break;
    case 0x3c: g->bcast_wid = val; break;
    case 0x40: g->bcast_dly = val; break;
    }
}

/* ---------------- core timer ----------------

   Counts down every TSCALE + 1 cycles while it has its clock (PWR) and is
   enabled (EN), and raises IVTMR when it arrives at 0.  With AUTORLD it goes
   on from TPERIOD in the same moment, so a period is TPERIOD steps.  A count
   of 0 does not run: the OS stops the timer with a period of 0 and leaves EN
   set.  */

struct ctimer
{
  bfsim_t *sd;
  uint32_t tcntl, tperiod, tscale;
  uint32_t count;          /* at the cycle SINCE; now, when it does not run */
  uint64_t since;
  ev_t ev;
};

#define TCNTL_PWR 1
#define TCNTL_EN 2
#define TCNTL_AUTORLD 4
#define TCNTL_INT 8

static uint64_t
ctimer_step (const struct ctimer *c)
{
  return (uint64_t)(c->tscale & 0xff) + 1;
}

/* Take the count as it is now and set the event for its end.  */
static void
ctimer_go_on (struct ctimer *c, uint64_t since)
{
  c->since = since;
  if ((c->tcntl & TCNTL_PWR) && (c->tcntl & TCNTL_EN) && c->count)
    sched_at (c->sd, &c->ev, since + c->count * ctimer_step (c));
  else
    sched_cancel (c->sd, &c->ev);
}

static uint32_t
ctimer_count (const struct ctimer *c)
{
  uint64_t steps;
  if (!c->ev.armed)
    return c->count;
  steps = (c->sd->cycles - c->since) / ctimer_step (c);
  return steps >= c->count ? 0 : c->count - (uint32_t)steps;
}

static void
ctimer_expire (bfsim_t *sd, void *arg)
{
  struct ctimer *c = arg;
  uint64_t end = c->since + c->count * ctimer_step (c);
  c->tcntl |= TCNTL_INT;
  core_line (sd, EVENT_CORE_TIMER, 1);
  c->count = c->tcntl & TCNTL_AUTORLD ? c->tperiod : 0;
  ctimer_go_on (c, end);
}

static uint32_t
ctimer_read (bfdev_t *d, uint32_t off, int sz)
{
  struct ctimer *c = d->priv;
  (void)sz;
  switch (off)
    {
    case 0x0: return c->tcntl;
    case 0x4: return c->tperiod;
    case 0x8: return c->tscale;
    case 0xc: return ctimer_count (c);
    }
  return 0;
}

static void
ctimer_write (bfdev_t *d, uint32_t off, uint32_t val, int sz)
{
  struct ctimer *c = d->priv;
  int running = c->ev.armed;
  uint32_t count = ctimer_count (c);
  (void)sz;
  switch (off)
    {
    case 0x0:
      /* INT goes away when a 0 is written */
      c->tcntl = (val & 7) | (c->tcntl & val & TCNTL_INT);
      if (running && (val & 3) == 3)
        return;
      if ((val & 3) == 3 && d->sd->trace_irq)
        sim_log (d->sd, "core timer start: count %u scale %u period %u", count, c->tscale, c->tperiod);
      break;
    case 0x4:
      c->tperiod = val;
      if (running)
        return;
      count = val;
      break;
    case 0x8:
      c->tscale = val;
      break;
    case 0xc:
      if (running)
        return;
      count = val;
      break;
    }
  c->count = count;
  ctimer_go_on (c, d->sd->cycles);
}

void
timer_init (bfsim_t *sd)
{
  struct gpt *g = calloc (1, sizeof *g);
  struct ctimer *c = calloc (1, sizeof *c);
  int n;
  g->sd = sd;
  for (n = 0; n < 8; n++)
    {
      g->t[n].idx = n;
      g->t[n].ev.fn = gpt_expire;
      g->t[n].ev.arg = &g->t[n];
      g->t[n].ev.name = "gptimer";
    }
  sd->gpt = g;
  sim_keep (g, sizeof *g, KEEP_RESET);
  sim_keep (c, sizeof *c, KEEP_RESET);
  dev_add (sd, "TIMER0", 0x20043000, 0x1000, gpt_read, gpt_write, g);

  c->sd = sd;
  c->ev.fn = ctimer_expire;
  c->ev.arg = c;
  c->ev.name = "ctimer";
  dev_add (sd, "CTIMER", 0x1FC03000, 0x1000, ctimer_read, ctimer_write, c);
}
