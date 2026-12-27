/* System-level peripherals with little behaviour: RCU, CGU, DPM, SPU,
   SMPU, TRU, L2CTL, SWU, PADS/PORT GPIO, PINT, WDOG, OTPC, TRNG, DMC,
   PKTE, SCB, core MMRs (L1 memory control, CPLBs, BP, DSPID, watchpoints).  */
#include "sim.h"

/* ---------------- RCU0 @ 0x20000000 ---------------- */

struct rcu
{
  uint32_t ctl, stat, crctl, crstat, sidis, sistat, svect_lck, bcode, svect0, msg;
};

static uint32_t
rcu_read (bfdev_t *d, uint32_t off, int sz)
{
  struct rcu *r = d->priv;
  (void)sz;
  switch (off)
    {
    case 0x00: return r->ctl;
    case 0x04: return r->stat;
    case 0x08: return r->crctl;
    case 0x0c: return r->crstat;
    case 0x10: return r->sidis;
    case 0x14: return r->sistat;
    case 0x18: return r->svect_lck;
    case 0x1c: return r->bcode;
    case 0x20: return r->svect0;
    case 0x60: return r->msg;
    case 0x70: return 0x00000001;   /* REVID */
    }
  return 0;
}

static void
rcu_write (bfdev_t *d, uint32_t off, uint32_t val, int sz)
{
  struct rcu *r = d->priv;
  (void)sz;
  switch (off)
    {
    case 0x00:
      r->ctl = val;
      if (val & 1)
        sim_request_reset (d->sd, "RCU0_CTL.SYSRST");
      break;
    case 0x04: r->stat &= ~val; break;          /* W1C reset reasons */
    case 0x08: r->crctl = val; break;
    case 0x0c: r->crstat &= ~val; break;
    case 0x10: r->sidis = val; break;
    case 0x14: r->sistat &= ~val; break;
    case 0x18: r->svect_lck = val; break;
    case 0x1c: r->bcode = val; break;
    case 0x20: r->svect0 = val; break;
    case 0x60: r->msg = val; break;
    case 0x64: r->msg |= val; break;
    case 0x68: r->msg &= ~val; break;
    }
}

/* After a reset of the system: why, for the software.  */
void
rcu_reset_reason (bfsim_t *sd, int software)
{
  struct rcu *r = sd->rcu;
  r->stat |= software ? 1u << 3 : 1u << 2;     /* SWRST, SSRST */
  r->ctl = 0;
}

/* ---------------- CGU0 @ 0x20002000 ---------------- */

struct cgu { uint32_t ctl, pllctl, div, clkoutsel, tsctl, tsvalue0, tsvalue1, ccbf_dis, scbf_dis; };

static uint32_t
cgu_read (bfdev_t *d, uint32_t off, int sz)
{
  struct cgu *c = d->priv;
  (void)sz;
  switch (off)
    {
    case 0x00: return c->ctl;
    case 0x04: return c->pllctl;
    case 0x08: return 0x5;   /* STAT: PLLEN, PLOCK; PLLBP=0, CLKSALGN=0 */
    case 0x0c: return c->div & ~0x40000000u;    /* UPDT self-clears */
    case 0x10: return c->clkoutsel;
    case 0x18: return c->tsctl;
    case 0x1c: return c->tsvalue0;
    case 0x20: return c->tsvalue1;
    case 0x24: return (uint32_t)(d->sd->cycles / 4);   /* TSCOUNT0: SCLK0 ticks */
    case 0x28: return (uint32_t)((d->sd->cycles / 4) >> 32);
    case 0x2c: return c->ccbf_dis;
    case 0x38: return c->scbf_dis;
    case 0x48: return 1;
    }
  return 0;
}

static void
cgu_write (bfdev_t *d, uint32_t off, uint32_t val, int sz)
{
  struct cgu *c = d->priv;
  (void)sz;
  switch (off)
    {
    case 0x00: c->ctl = val; sim_log (d->sd, "CGU0_CTL = %08x (MSEL %u, DF %u)", val, (val >> 8) & 0x7f, val & 1); break;
    case 0x04: c->pllctl = val; break;
    case 0x0c: c->div = val; sim_log (d->sd, "CGU0_DIV = %08x", val); break;
    case 0x10: c->clkoutsel = val; break;
    case 0x18: c->tsctl = val; break;
    case 0x1c: c->tsvalue0 = val; break;
    case 0x20: c->tsvalue1 = val; break;
    case 0x2c: c->ccbf_dis = val; break;
    case 0x38: c->scbf_dis = val; break;
    }
}

/* ---------------- PORTx / PADS0 @ 0x20040000 ---------------- */

struct port
{
  uint32_t fer, data, dir, inen, mux, pol, lock;
  uint32_t ev_drive, ev_level;   /* outputs as last logged */
};

struct ports
{
  struct port p[3];
  uint32_t pcfg0;
};

void
gpio_set_input (bfsim_t *sd, int port, int pin, int level)
{
  if (level) sd->pin_in[port] |= 1u << pin; else sd->pin_in[port] &= ~(1u << pin);
}

int
gpio_pin_read (bfsim_t *sd, int port, int pin)
{
  struct ports *ps = sd->ports;
  struct port *p = &ps->p[port];
  if (p->dir & (1u << pin))
    return (p->data >> pin) & 1;
  return (sd->pin_in[port] >> pin) & 1;
}

static uint32_t
port_read (bfdev_t *d, uint32_t off, int sz)
{
  struct ports *ps = d->priv;
  (void)sz;
  if (off == 0x404)
    return ps->pcfg0;
  if (off < 0x80 * 3)
    {
      struct port *p = &ps->p[off / 0x80];
      uint32_t r = off % 0x80;
      switch (r)
        {
        case 0x00: return p->fer;
        case 0x0c:
          {
            /* outputs read back, inputs come from the pin model */
            uint32_t v = (p->data & p->dir) | (d->sd->pin_in[off / 0x80] & ~p->dir & p->inen);
            return v ^ (p->pol & 0xffff);
          }
        case 0x18: return p->dir;
        case 0x24: return p->inen;
        case 0x30: return p->mux;
        case 0x38: return p->pol;
        case 0x44: return p->lock;
        }
    }
  return 0;
}

/* Output pins changed level (or became outputs): the event log and the
   lines that lead somewhere on the board.  */
static void
port_outputs (bfsim_t *sd, struct ports *ps, int n)
{
  struct port *p = &ps->p[n];
  uint32_t drive = p->dir & ~p->fer & 0xffff, level = p->data & drive;
  uint32_t changed = (drive ^ p->ev_drive) | (level ^ p->ev_level);
  int i;
  if (!changed)
    return;
  for (i = 0; i < 16; i++)
    if (changed & (1u << i))
      ev_line (sd, "pin P%c%02d %s", 'A' + n, i, !(drive & (1u << i)) ? "in" : (level & (1u << i)) ? "1" : "0");
  p->ev_drive = drive;
  p->ev_level = level;
  if (n == 0 && (drive & 1) && !(level & 1))
    twi_mux_reset (sd);
}

static void
port_write (bfdev_t *d, uint32_t off, uint32_t val, int sz)
{
  struct ports *ps = d->priv;
  (void)sz;
  if (off == 0x404)
    {
      ps->pcfg0 = val;
      return;
    }
  if (off < 0x80 * 3)
    {
      struct port *p = &ps->p[off / 0x80];
      uint32_t r = off % 0x80;
      switch (r)
        {
        case 0x00: p->fer = val; break;
        case 0x04: p->fer |= val; break;
        case 0x08: p->fer &= ~val; break;
        case 0x0c: p->data = val; break;
        case 0x10: p->data |= val; break;
        case 0x14: p->data &= ~val; break;
        case 0x18: p->dir = val; break;
        case 0x1c: p->dir |= val; break;
        case 0x20: p->dir &= ~val; break;
        case 0x24: p->inen = val; break;
        case 0x28: p->inen |= val; break;
        case 0x2c: p->inen &= ~val; break;
        case 0x30: p->mux = val; break;
        case 0x34: p->data ^= val; break;
        case 0x38: p->pol = val; break;
        case 0x3c: p->pol |= val; break;
        case 0x40: p->pol &= ~val; break;
        case 0x44: p->lock = val; break;
        }
      port_outputs (d->sd, ps, off / 0x80);
    }
}

/* ---------------- WDOG0 @ 0x20046000 ---------------- */

struct wdog { bfsim_t *sd; uint32_t ctl, cnt; uint64_t start; ev_t ev; };

#define WDOG_ON(w) (((w)->ctl >> 4 & 0xff) != 0xad)
#define WDOG_WDRO (1u << 15)

static void
wdog_load (struct wdog *w)
{
  w->start = w->sd->cycles;
  if (WDOG_ON (w))
    sched_in (w->sd, &w->ev, SCLK_TO_CYC (w->cnt));
  else
    sched_cancel (w->sd, &w->ev);
}

static void
wdog_expire (bfsim_t *sd, void *arg)
{
  struct wdog *w = arg;
  w->ctl |= WDOG_WDRO;
  sec_assert (sd, SID_WDOG0, 1);
}

static uint32_t
wdog_read (bfdev_t *d, uint32_t off, int sz)
{
  struct wdog *w = d->priv;
  (void)sz;
  switch (off)
    {
    case 0: return w->ctl;
    case 4: return w->cnt;
    case 8:
      {
        uint64_t gone = (d->sd->cycles - w->start) / (CCLK_HZ / SCLK0_HZ);
        return !WDOG_ON (w) ? w->cnt : gone >= w->cnt ? 0 : w->cnt - (uint32_t)gone;
      }
    }
  return 0;
}

static void
wdog_write (bfdev_t *d, uint32_t off, uint32_t val, int sz)
{
  struct wdog *w = d->priv;
  (void)sz;
  switch (off)
    {
    case 0:
      w->ctl = (val & 0xff0) | (w->ctl & WDOG_WDRO & ~val);
      if (!(w->ctl & WDOG_WDRO))
        sec_assert (d->sd, SID_WDOG0, 0);
      wdog_load (w);
      break;
    case 4:
      if (!WDOG_ON (w))
        w->cnt = val;
      break;
    case 8: wdog_load (w); break;    /* any write reloads */
    }
}

/* ---------------- DMC0 @ 0x200C0000 ---------------- */

static uint32_t
dmc_read (bfdev_t *d, uint32_t off, int sz)
{
  (void)sz;
  switch (off)
    {
    case 0x08: return 0x7;            /* STAT: ready, self refresh acknowledged, calibrated */
    case 0x1000: return d->regs[0x1000 / 4] | 0x0;
    case 0x1008: return 0x1;          /* PHY_CTL2: calibrated */
    }
  return stub_read (d, off, 4);
}

/* ---------------- TRNG0 @ 0x200F0000 ---------------- */

/* The same numbers in every run: a multiplier modulo a prime, after Lewis,
   Goodman and Miller.  */
static uint32_t
next_random (bfsim_t *sd)
{
  sd->random = (uint32_t)(sd->random * 16807ull % 0x7fffffff);
  return sd->random;
}

static uint32_t
trng_read (bfdev_t *d, uint32_t off, int sz)
{
  (void)sz;
  if (off < 0x10)
    {
      const uint32_t high = next_random (d->sd) << 1;
      return high ^ next_random (d->sd);
    }
  if (off == 0x14)
    return d->regs[off / 4] | 1;      /* CTL: ready */
  if (off == 0x10)
    return 0x1;                       /* STATUS/INTACK: ready */
  return stub_read (d, off, 4);
}

/* ---------------- core MMRs ---------------- */

static uint32_t
core_read (bfdev_t *d, uint32_t off, int sz)
{
  uint32_t addr = d->base + off;
  (void)sz;
  if (addr >= 0x1FC02000 && addr < 0x1FC02200)
    return core_event_read (d->sd, addr);
  if (addr == 0x1FC05000)
    return 0x00000000;                /* DSPID */
  return stub_read (d, off, 4);
}

static void
core_write (bfdev_t *d, uint32_t off, uint32_t val, int sz)
{
  uint32_t addr = d->base + off;
  (void)sz;
  if (addr >= 0x1FC02000 && addr < 0x1FC02200)
    {
      core_event_write (d->sd, addr, val);
      return;
    }
  stub_write (d, off, val, 4);
}

void
periph_sys_init (bfsim_t *sd)
{
  bfdev_t *d;

  /* core MMR window except the core timer (timer.c registers 0x1FC03000) */
  for (uint32_t a = 0x1FC00000; a < 0x1FC10000; a += 0x1000)
    {
      if (a == 0x1FC03000)
        continue;
      d = dev_add (sd, "CORE", a, 0x1000, core_read, core_write, NULL);
      d->regs = calloc (0x400, sizeof (uint32_t));
      sim_keep (d->regs, 0x1000, KEEP_RESET);
    }

  {
    struct rcu *r = calloc (1, sizeof *r);
    r->stat = 0x00000101;    /* HWRST, BMODE = 1 (SPI master boot) */
    r->bcode = 0;
    sd->rcu = r;
    sim_keep (r, sizeof *r, KEEP_POWER);
    dev_add (sd, "RCU0", 0x20000000, 0x1000, rcu_read, rcu_write, r);
  }
  {
    struct cgu *c = calloc (1, sizeof *c);
    c->ctl = 0x2000;         /* MSEL 32, DF 0: 800 MHz PLL */
    c->div = 0x04042442;
    sim_keep (c, sizeof *c, KEEP_RESET);
    dev_add (sd, "CGU0", 0x20002000, 0x1000, cgu_read, cgu_write, c);
  }
  dev_stub (sd, "TRU0", 0x20001000, 0x1000);
  dev_stub (sd, "DPM0", 0x20003000, 0x1000);
  dev_stub (sd, "SPU0", 0x20005000, 0x1000);
  dev_stub (sd, "SMPU0", 0x20006000, 0x1000);
  dev_stub (sd, "L2CTL0", 0x20008000, 0x1000);
  dev_stub (sd, "SWU0", 0x2000c000, 0x1000);
  dev_stub (sd, "SWU1", 0x2000e000, 0x1000);
  dev_stub (sd, "SWU2", 0x2000f000, 0x1000);
  {
    struct ports *ps = calloc (1, sizeof *ps);
    /* Default external pin levels: PORTC2 (bootloader hold, active low)
       reads high unless PORTC2_LOW is set.  Everything else high too
       (pull-ups) except where a driver needs otherwise.  */
    sd->pin_in[0] = 0xffff;
    sd->pin_in[1] = 0xffff;
    sd->pin_in[2] = sd->portc2_low ? 0xfffb : 0xffff;
    sd->ports = ps;
    sim_keep (ps, sizeof *ps, KEEP_RESET);
    dev_add (sd, "PORT", 0x20040000, 0x1000, port_read, port_write, ps);
  }
  dev_stub (sd, "PINT", 0x20041000, 0x1000);
  {
    struct wdog *w = calloc (1, sizeof *w);
    w->sd = sd;
    w->ctl = 0xad0;
    w->ev.fn = wdog_expire; w->ev.arg = w; w->ev.name = "wdog";
    sim_keep (w, sizeof *w, KEEP_RESET);
    dev_add (sd, "WDOG0", 0x20046000, 0x1000, wdog_read, wdog_write, w);
  }
  dev_stub (sd, "TAPC0", 0x20048000, 0x1000);
  dev_stub (sd, "SMC0", 0x2005d000, 0x1000);
  dev_stub (sd, "HADC0", 0x20074000, 0x1000);
  dev_stub (sd, "OTPC0", 0x20075000, 0x1000);
  dev_stub (sd, "SWU5", 0x20077000, 0x1000);
  dev_stub (sd, "SWU6", 0x20078000, 0x1000);
  dev_stub (sd, "SWU7", 0x20079000, 0x1000);
  d = dev_stub (sd, "DMC0", 0x200c0000, 0x2000);
  d->read = dmc_read;
  dev_stub (sd, "SMPU1", 0x200c8000, 0x1000);
  dev_stub (sd, "SWU4", 0x200cc000, 0x1000);
  pkte_init (sd);
  d = dev_stub (sd, "TRNG0", 0x200f0000, 0x1000);
  d->read = trng_read;
  dev_stub (sd, "PKA0", 0x200f4000, 0x4000);
  dev_stub (sd, "PKIC0", 0x200f8000, 0x1000);
  dev_stub (sd, "SCB0", 0x20205000, 0x1000);
  for (uint32_t a = 0x20242000; a < 0x20260000; a += 0x1000)
    dev_stub (sd, "SCB0", a, 0x1000);
  dev_stub (sd, "SCB0", 0x202c2000, 0x2000);
}
