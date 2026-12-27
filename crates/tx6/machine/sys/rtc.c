/* RTC0 (0x200D1000 + 0x280): the clock, its events, an alarm and the stopwatch.

   A read of STAT clears the events in it, a write does nothing.  A write to CLK, ALM or STPWTCH counts at
   once here; on the chip it takes until the next second, and another one is ignored meanwhile.  */
#include "sim.h"

struct rtc
{
  bfsim_t *sd;
  uint32_t clk, alm, ien, stat, stpwtch, init;
  ev_t ev;
};

/* IEN has the same events one bit lower */
#define STAT_WRDONE (1u << 1)
#define STAT_SEC (1u << 2)
#define STAT_MIN (1u << 3)
#define STAT_HOUR (1u << 4)
#define STAT_DAY (1u << 5)
#define STAT_ALM (1u << 6)
#define STAT_DAYALM (1u << 7)
#define STAT_SWEXP (1u << 8)
#define STAT_STAYS (STAT_ALM | STAT_DAYALM)     /* these two a read leaves */

static void
rtc_update_irq (struct rtc *r)
{
  sec_assert (r->sd, SID_RTC0, (r->stat >> 1 & r->ien & 0xff) != 0);
}

/* seconds, minutes, hours and days from bits 0, 6, 12 and 17 */
static void
count (struct rtc *r)
{
  uint32_t s = r->clk & 63, m = r->clk >> 6 & 63, h = r->clk >> 12 & 31, d = r->clk >> 17;
  if (++s >= 60)
    {
      s = 0;
      r->stat |= STAT_MIN;
      if (++m >= 60)
        {
          m = 0;
          r->stat |= STAT_HOUR;
          if (++h >= 24)
            {
              h = 0;
              d++;
              r->stat |= STAT_DAY;
            }
        }
    }
  r->clk = d << 17 | h << 12 | m << 6 | s;
}

static void
rtc_second (bfsim_t *sd, void *arg)
{
  struct rtc *r = arg;
  count (r);
  r->stat |= STAT_SEC;
  if (r->stpwtch && !--r->stpwtch)
    r->stat |= STAT_SWEXP;
  if (r->clk == r->alm)
    r->stat |= STAT_ALM;
  rtc_update_irq (r);
  sched_in (sd, &r->ev, CCLK_HZ);
}

static uint32_t
rtc_read (bfdev_t *d, uint32_t off, int sz)
{
  struct rtc *r = d->priv;
  (void)sz;
  switch (off)
    {
    case 0x280: return r->clk;
    case 0x284: return r->alm;
    case 0x288: return r->ien;
    case 0x28c:
      {
        const uint32_t was = r->stat;
        r->stat &= STAT_STAYS;
        rtc_update_irq (r);
        return was;
      }
    case 0x290: return r->stpwtch;
    case 0x298: return r->init;
    case 0x29c: return 0;      /* INITSTAT: no init pending */
    }
  return 0;
}

static void
rtc_write (bfdev_t *d, uint32_t off, uint32_t val, int sz)
{
  struct rtc *r = d->priv;
  (void)sz;
  switch (off)
    {
    case 0x280: r->clk = val; r->stat |= STAT_WRDONE; rtc_update_irq (r); break;
    case 0x284: r->alm = val; r->stat = (r->stat & ~STAT_STAYS) | STAT_WRDONE; rtc_update_irq (r); break;
    case 0x288: r->ien = val; rtc_update_irq (r); break;
    case 0x290: r->stpwtch = val; r->stat |= STAT_WRDONE; rtc_update_irq (r); break;
    case 0x298: r->init = val; break;
    }
}

void
rtc_init (bfsim_t *sd)
{
  struct rtc *r = calloc (1, sizeof *r);
  r->sd = sd;
  r->ev.fn = rtc_second;
  r->ev.arg = r;
  r->ev.name = "rtc";
  r->clk = 5u << 17 | 9u << 12;     /* it runs on a battery: not zero at the start */
  sd->rtc = r;
  dev_add (sd, "RTC0", 0x200D1000, 0x1000, rtc_read, rtc_write, r);
  sched_in (sd, &r->ev, CCLK_HZ);
}
