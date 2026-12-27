/* System Event Controller (SEC0 @ 0x20004000) model.
   Sources raise/lower a level (or pulse); the SEC forwards the highest
   priority enabled pending source to the core on IVG11 and exposes the
   source id through CEC_SID (0x1FC02118) / SEC0_CSID0.  */
#include "sim.h"

struct src
{
  uint32_t sctl;      /* IEN bit0, FEN bit1, SEN bit2, ES bit4, PRIO bits 8-15, CTG 24-27 */
  int asserted;       /* peripheral level */
  int pending;        /* latched request */
  uint64_t seq;       /* arrival order for equal priorities */
  int active;         /* being serviced (until END) */
};

struct sec
{
  bfsim_t *sd;
  uint32_t gctl, gstat, fctl, fstat;
  uint32_t cctl, cstat, cpmsk, cgmsk, cplvl;
  int csid;           /* source currently offered to the core, -1 none */
  uint64_t seq_ctr;
  uint64_t busy[(SID_MAX + 63) / 64];   /* the sources to look at: all that are asserted, pending or active */
  struct src src[SID_MAX];
};

#define SCTL_IEN  (1u << 0)
#define SCTL_FEN  (1u << 1)
#define SCTL_SEN  (1u << 2)
#define FCTL_EN   (1u << 0)
#define FCTL_SREN (1u << 6)
#define SCTL_ES   (1u << 4)
#define SCTL_PRIO(v) (((v) >> 8) & 0xff)

static int
sec_prio (struct sec *s, int sid)
{
  return SCTL_PRIO (s->src[sid].sctl);
}

static void
look_at (struct sec *s, int sid)
{
  s->busy[sid >> 6] |= 1ull << (sid & 63);
}

static void
sec_update (struct sec *s)
{
  int sids[SID_MAX], n = 0;
  bfsim_t *sd = s->sd;
  int best = -1, bestp = 256;
  int act_prio = 256;
  int i;

  if (!(s->gctl & 1) || !(s->cctl & 1))
    {
      if (s->csid >= 0)
        {
          s->csid = -1;
          core_line (sd, EVENT_SEC, 0);
        }
      return;
    }

  for (i = 0; i < (int)(sizeof s->busy / sizeof s->busy[0]); i++)
    for (uint64_t left = s->busy[i]; left; left &= left - 1)
      {
        const int sid = i * 64 + __builtin_ctzll (left);
        const struct src *r = &s->src[sid];
        if (r->active && sec_prio (s, sid) < act_prio)
          act_prio = sec_prio (s, sid);
        if (r->active || r->pending || r->asserted)
          sids[n++] = sid;
        else
          s->busy[i] &= ~(1ull << (sid & 63));
      }

  while (n)
    {
      struct src *r;
      int p;
      i = sids[--n];
      r = &s->src[i];
      if (!(r->sctl & SCTL_SEN) || !(r->sctl & SCTL_IEN))
        continue;
      if (!(r->pending || (r->asserted && !(r->sctl & SCTL_ES))))
        continue;
      if (r->active)
        continue;
      p = sec_prio (s, i);
      if (p >= act_prio)
        continue;                 /* blocked by an active higher/equal prio */
      if (s->cpmsk && p >= (int)(s->cpmsk & 0xff) && (s->cpmsk & 0xff) != 0xff)
        continue;
      if (p < bestp || (p == bestp && r->seq < s->src[best].seq))
        {
          best = i;
          bestp = p;
        }
    }

  if (best != s->csid)
    {
      s->csid = best;
      if (best >= 0)
        {
          if (sd->trace_irq)
            sim_log (sd, "SEC: offer SID %#x prio %d to core", best, bestp);
          core_line (sd, EVENT_SEC, 1);
        }
      else
        core_line (sd, EVENT_SEC, 0);
    }
}

/* A source may be driven by several lines (e.g. a UART's own status and
   its DMA channel); the SID is asserted while any line is high.  */
void
sec_assert_line (bfsim_t *sd, int sid, int line, int level)
{
  struct sec *s = sd->sec;
  struct src *r;
  int was;
  if (sid < 0 || sid >= SID_MAX)
    return;
  r = &s->src[sid];
  was = r->asserted != 0;
  if (level)
    {
      r->asserted |= 1 << line;
      look_at (s, sid);
    }
  else
    r->asserted &= ~(1 << line);
  if (r->asserted && !was)
    {
      r->pending = 1;
      r->seq = ++s->seq_ctr;
      if (sd->trace_irq)
        sim_log (sd, "SEC: SID %#x asserted%s", sid,
                 (r->sctl & SCTL_SEN) ? "" : " (source disabled)");
      /* The fault interface: a system reset at once.  */
      if ((s->gctl & 1) && (s->fctl & FCTL_EN) && (s->fctl & FCTL_SREN) && (r->sctl & SCTL_SEN)
          && (r->sctl & SCTL_FEN))
        {
          sim_request_reset (sd, sid == SID_WDOG0 ? "watchdog" : "SEC fault");
          return;
        }
    }
  if (!r->asserted && !(r->sctl & SCTL_ES))
    r->pending = 0;
  sec_update (s);
}

void
sec_assert (bfsim_t *sd, int sid, int level)
{
  sec_assert_line (sd, sid, 0, level);
}

void
sec_pulse (bfsim_t *sd, int sid)
{
  struct sec *s = sd->sec;
  if (sid < 0 || sid >= SID_MAX)
    return;
  s->src[sid].pending = 1;
  s->src[sid].seq = ++s->seq_ctr;
  look_at (s, sid);
  if (sd->trace_irq)
    sim_log (sd, "SEC: SID %#x pulsed", sid);
  sec_update (s);
}

uint32_t
sec_cec_sid_read (bfsim_t *sd)
{
  struct sec *s = sd->sec;
  return s->csid >= 0 ? (uint32_t)s->csid : 0;
}

/* The dispatcher writes the SID back: acknowledge = source becomes active.  */
void
sec_cec_sid_write (bfsim_t *sd, uint32_t val)
{
  struct sec *s = sd->sec;
  int sid = val & 0xff;
  if (sid < SID_MAX)
    {
      s->src[sid].active = 1;
      s->src[sid].pending = 0;
      look_at (s, sid);
      if (sd->trace_irq)
        sim_log (sd, "SEC: SID %#x acknowledged (active)", sid);
    }
  sec_update (s);
}

static void
sec_end (struct sec *s, int sid)
{
  if (sid < SID_MAX)
    {
      s->src[sid].active = 0;
      /* Level sources still asserted re-pend.  */
      if (s->src[sid].asserted && !(s->src[sid].sctl & SCTL_ES))
        {
          s->src[sid].pending = 1;
          s->src[sid].seq = ++s->seq_ctr;
        }
      if (s->sd->trace_irq)
        sim_log (s->sd, "SEC: END SID %#x%s", sid, s->src[sid].pending ? " (still pending)" : "");
    }
  sec_update (s);
}

static uint32_t
sec_read (bfdev_t *d, uint32_t off, int sz)
{
  struct sec *s = d->priv;
  (void)sz;
  if (off >= 0x800 && off < 0x800 + SID_MAX * 8)
    {
      int sid = (off - 0x800) / 8;
      struct src *r = &s->src[sid];
      if (off & 4)
        return (r->pending ? 4 : 0) | (r->active ? 8 : 0);   /* SSTAT: PND bit2, ACT bit3 */
      return r->sctl;
    }
  switch (off)
    {
    case 0x000: return s->gctl;
    case 0x004: return s->gstat;
    case 0x010: return s->fctl;
    case 0x014: return s->fstat;
    case 0x400: return s->cctl;
    case 0x404:
      {
        uint32_t v = 0;
        int i;
        for (i = 0; i < SID_MAX; i++)
          if (s->src[i].active)
            { v |= 2; break; }           /* ACT */
        if (s->csid >= 0)
          v |= 4 | ((uint32_t)s->csid << 16);   /* PND + SID */
        return v;
      }
    case 0x408: return s->csid >= 0 ? ((uint32_t)s->csid << 16) | sec_prio (s, s->csid) : 0;
    case 0x40c:
      {
        int i;
        for (i = 0; i < SID_MAX; i++)
          if (s->src[i].active)
            return ((uint32_t)i << 16) | sec_prio (s, i);
        return 0;
      }
    case 0x410: return s->cpmsk;
    case 0x414: return s->cgmsk;
    case 0x418: return s->cplvl;
    case 0x41c: return s->csid >= 0 ? (uint32_t)s->csid : 0;
    }
  return 0;
}

static void
sec_write (bfdev_t *d, uint32_t off, uint32_t val, int sz)
{
  struct sec *s = d->priv;
  (void)sz;
  if (off >= 0x800 && off < 0x800 + SID_MAX * 8)
    {
      int sid = (off - 0x800) / 8;
      if (off & 4)
        {
          /* SSTAT: W1C of PND/ERR */
          if (val & 4)
            s->src[sid].pending = 0;
        }
      else
        {
          s->src[sid].sctl = val;
          if (s->sd->trace_irq && (val & SCTL_SEN))
            sim_log (s->sd, "SEC: SID %#x enabled prio %d%s%s", sid, SCTL_PRIO (val),
                     (val & SCTL_IEN) ? " IEN" : "", (val & SCTL_ES) ? " edge" : " level");
        }
      sec_update (s);
      return;
    }
  switch (off)
    {
    case 0x000:
      s->gctl = val & ~2u;
      if (val & 2)              /* RESET */
        {
          int i;
          for (i = 0; i < SID_MAX; i++)
            {
              s->src[i].sctl = 0;
              s->src[i].pending = s->src[i].active = 0;
            }
          s->csid = -1;
          core_line (s->sd, EVENT_SEC, 0);
        }
      break;
    case 0x004: s->gstat &= ~val; break;       /* W1C */
    case 0x008: sec_pulse (s->sd, val & 0xff); return;   /* RAISE */
    case 0x00c: sec_end (s, val & 0xff); return;         /* END */
    case 0x010: s->fctl = val; break;
    case 0x014: s->fstat &= ~val; break;
    case 0x400:
      s->cctl = val & ~2u;
      if (val & 2)              /* core interface reset */
        {
          int i;
          for (i = 0; i < SID_MAX; i++)
            s->src[i].active = 0;
          s->csid = -1;
          core_line (s->sd, EVENT_SEC, 0);
        }
      break;
    case 0x404: break;
    case 0x410: s->cpmsk = val; break;
    case 0x414: s->cgmsk = val; break;
    case 0x418: s->cplvl = val; break;
    case 0x41c: sec_cec_sid_write (s->sd, val); return;  /* CSID: a write acknowledges, as one of CEC_SID does */
    }
  sec_update (s);
}

void
sec_init (bfsim_t *sd)
{
  struct sec *s = calloc (1, sizeof *s);
  s->sd = sd;
  s->csid = -1;
  sd->sec = s;
  sim_keep (s, sizeof *s, KEEP_RESET);
  dev_add (sd, "SEC0", 0x20004000, 0x1000, sec_read, sec_write, s);
}
