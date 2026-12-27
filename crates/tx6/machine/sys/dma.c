/* DMA channels (BF70x DDE).  Peripheral channels move data when the
   peripheral pulls/pushes; memory DMA pairs (18/19, 20/21) copy at once.

   The counts and the address steps go by elements of MSIZE bytes; the
   peripheral takes or gives words of PSIZE bytes.  A sound channel moves
   pairs of samples this way: MSIZE 8, PSIZE 4.  */
#include "sim.h"

struct dma
{
  bfsim_t *sd;
  int ch;
  uint32_t dscptr_nxt, addrstart, cfg, xcnt, xmod, ycnt, ymod;
  uint32_t dscptr_cur, dscptr_prv, addr_cur, stat, xcnt_cur, ycnt_cur;
  uint32_t part;           /* bytes of the current element that are done */
  int running;
  int done_irq_sid;        /* SID raised on completion, -1 none */
  void (*on_start) (bfsim_t *, int);
  ev_t ev;
  int moving;            /* of the source of a memory DMA: MOVING or AGAIN */
};

#define CFG_EN     (1u << 0)
#define CFG_WNR    (1u << 1)
#define CFG_SYNC   (1u << 2)
#define CFG_CADDR  (1u << 3)
#define CFG_PSIZE(c) (((c) >> 4) & 7)
#define CFG_MSIZE(c) (((c) >> 8) & 7)
#define CFG_FLOW(c)  (((c) >> 12) & 7)
#define CFG_NDSIZE(c) (((c) >> 16) & 0xf)
#define CFG_INT(c)   (((c) >> 20) & 3)
#define CFG_TRIG(c)  (((c) >> 22) & 3)
#define CFG_TWOD   (1u << 26)
#define CFG_PDRF   (1u << 28)
#define CFG_TOVEN  (1u << 24)
#define CFG_DESCIDCPY (1u << 25)

#define STAT_IRQDONE (1u << 0)
#define STAT_IRQERR  (1u << 1)
#define STAT_PIRQ    (1u << 2)

/* Channel -> completion interrupt SID (hardware reference, table of the interrupt sources).  */
static int
dma_default_sid (int ch)
{
  switch (ch)
    {
    case 0: return SID_SPORT0_A_DMA;
    case 1: return SID_SPORT0_B_DMA;
    case 2: return SID_SPORT1_A_DMA;
    case 3: return SID_SPORT1_B_DMA;
    case 8: return SID_SPI2_TXDMA;
    case 9: return SID_SPI2_RXDMA;
    case 10: return SID_UART0_TXDMA;
    case 11: return SID_UART0_RXDMA;
    case 12: return SID_UART1_TXDMA;
    case 13: return SID_UART1_RXDMA;
    case 16: return SID_MDMA0_SRC;
    case 17: return SID_MDMA0_DST;
    case 18: return SID_MDMA1_SRC;
    case 19: return SID_MDMA1_DST;
    case 20: return SID_MDMA2_SRC;
    case 21: return SID_MDMA2_DST;
    default: return -1;
    }
}

static uint32_t
dma_base (int ch)
{
  if (ch < 18)
    return 0x2007C000 + ch * 0x1000;
  return 0x200A0000 + (ch - 18) * 0x1000;
}

/* Bytes of an element in memory and of a peripheral word.  */
static uint32_t
dma_msize (struct dma *d)
{
  uint32_t n = 1u << CFG_MSIZE (d->cfg);
  return n > 32 ? 32 : n;
}

static uint32_t
dma_word (struct dma *d)
{
  uint32_t n = 1u << CFG_PSIZE (d->cfg);
  return n > 4 ? 4 : n;
}

static void dma_start (struct dma *d);
static void dma_mdma_run (struct dma *src);

static void
dma_load_descriptor (struct dma *d)
{
  bfsim_t *sd = d->sd;
  int flow = CFG_FLOW (d->cfg);
  int nd = CFG_NDSIZE (d->cfg);
  uint32_t p;
  uint32_t el[8];
  int i;

  if (flow == 0 || flow == 1)
    return;
  nd += 1;                /* NDSIZE = number of elements - 1 */
  p = d->dscptr_nxt;
  d->dscptr_prv = d->dscptr_cur;
  d->dscptr_cur = p;
  for (i = 0; i < 8; i++)
    el[i] = 0;
  if (flow == 5 || flow == 7)          /* descriptor array: elements start at ADDRSTART */
    {
      for (i = 0; i < nd && i < 7; i++)
        el[i + 1] = bus_read (sd, p + i * 4, 4);
      d->dscptr_nxt = p + nd * 4;
    }
  else                                 /* 4/6: descriptor list, first element = next pointer */
    {
      for (i = 0; i < nd && i < 8; i++)
        el[i] = bus_read (sd, p + i * 4, 4);
      if (nd >= 1)
        d->dscptr_nxt = el[0];
    }
  /* Element order: DSCPTR_NXT, ADDRSTART, CFG, XCNT, XMOD, YCNT, YMOD.  */
  if (nd >= 2) d->addrstart = el[1];
  if (nd >= 3) d->cfg = (el[2] & ~CFG_EN) | CFG_EN;
  if (nd >= 4) d->xcnt = el[3];
  if (nd >= 5) d->xmod = el[4];
  if (nd >= 6) d->ycnt = el[5];
  if (nd >= 7) d->ymod = el[6];
  if (sd->trace_dma)
    sim_log (sd, "DMA%d descriptor @%08x: start %08x cfg %08x x %u/%d y %u/%d next %08x", d->ch, p,
             d->addrstart, d->cfg, d->xcnt, (int32_t)d->xmod, d->ycnt, (int32_t)d->ymod, d->dscptr_nxt);
}

static void
dma_start (struct dma *d)
{
  bfsim_t *sd = d->sd;
  int flow = CFG_FLOW (d->cfg);

  if (flow >= 4)
    dma_load_descriptor (d);
  d->addr_cur = d->addrstart;
  d->xcnt_cur = d->xcnt;
  d->ycnt_cur = d->ycnt;
  d->part = 0;
  d->running = 1;
  d->stat = (d->stat & 0xff) | (3u << 8);     /* RUN = data transfer */
  if (d->addrstart & (dma_msize (d) - 1))
    sim_log (sd, "DMA%d: the start %08x is not aligned to elements of %u bytes: an error on the chip", d->ch,
             d->addrstart, dma_msize (d));
  if (sd->trace_dma)
    sim_log (sd, "DMA%d start: %s addr %08x cfg %08x xcnt %u xmod %d ycnt %u ymod %d flow %d psize %d msize %d int %d",
             d->ch, (d->cfg & CFG_WNR) ? "periph->mem" : "mem->periph", d->addr_cur, d->cfg, d->xcnt,
             (int32_t)d->xmod, d->ycnt, (int32_t)d->ymod, flow, 1 << CFG_PSIZE (d->cfg),
             1 << CFG_MSIZE (d->cfg), CFG_INT (d->cfg));
  if (d->ch >= 18)
    dma_mdma_run (sd->dma[d->ch & ~1]);
  if (d->on_start)
    d->on_start (sd, d->ch);
}

static void
dma_irq (struct dma *d)
{
  d->stat |= STAT_IRQDONE;
  if (d->done_irq_sid >= 0)
    sec_assert (d->sd, d->done_irq_sid, 1);
}

static void
dma_complete_work_unit (struct dma *d)
{
  bfsim_t *sd = d->sd;
  int flow = CFG_FLOW (d->cfg);
  int irq = CFG_INT (d->cfg);

  if (sd->trace_dma)
    sim_log (sd, "DMA%d work unit complete (flow %d int %d)", d->ch, flow, irq);
  if (irq == 1 || irq == 2)
    dma_irq (d);
  if (flow == 0)
    {
      d->running = 0;
      d->stat &= ~(7u << 8);         /* stopped, not disabled: EN stays */
    }
  else if (flow == 1)
    {
      d->addr_cur = d->addrstart;
      d->xcnt_cur = d->xcnt;
      d->ycnt_cur = d->ycnt;
    }
  else
    {
      dma_load_descriptor (d);
      d->addr_cur = d->addrstart;
      d->xcnt_cur = d->xcnt;
      d->ycnt_cur = d->ycnt;
      if (!(d->cfg & CFG_EN))
        {
          d->running = 0;
          d->stat &= ~(7u << 8);
        }
    }
}

/* Advance address/counters by one element.  Returns 1 if a work unit
   completed.  */
static int
dma_advance (struct dma *d)
{
  int32_t xmod = (int32_t)d->xmod;
  if (d->xcnt_cur > 0)
    d->xcnt_cur--;
  if (d->xcnt_cur == 0)
    {
      if ((d->cfg & CFG_TWOD) && d->ycnt_cur > 1)
        {
          d->ycnt_cur--;
          d->addr_cur += (int32_t)d->ymod;
          d->xcnt_cur = d->xcnt;
          if (CFG_INT (d->cfg) == 1)    /* at the end of every row */
            dma_irq (d);
          return 0;
        }
      d->addr_cur += xmod;
      dma_complete_work_unit (d);
      return 1;
    }
  d->addr_cur += xmod;
  return 0;
}

int
dma_active (bfsim_t *sd, int ch)
{
  struct dma *d = sd->dma[ch];
  return d->running && (d->cfg & CFG_EN);
}

/* A channel that is enabled, running or stopped, keeps the peripheral's own
   requests from the interrupt that it shares with it.  */
int
dma_enabled (bfsim_t *sd, int ch)
{
  struct dma *d = sd->dma[ch];
  return d->cfg & CFG_EN;
}

/* One word of the running channel between memory and the peripheral's side.  */
static uint32_t
dma_get (struct dma *d, uint32_t want)
{
  uint32_t have = 0, word = 0;
  while (have < want && d->running)
    {
      uint32_t size = dma_msize (d), n = size - d->part < want - have ? size - d->part : want - have;
      word |= bus_read (d->sd, d->addr_cur + d->part, n) << (8 * have);
      have += n;
      if ((d->part += n) == size)
        {
          d->part = 0;
          dma_advance (d);
        }
    }
  return word;
}

static void
dma_put (struct dma *d, uint32_t word, uint32_t left)
{
  while (left && d->running)
    {
      uint32_t size = dma_msize (d), n = size - d->part < left ? size - d->part : left;
      bus_write (d->sd, d->addr_cur + d->part, word, n);
      word = n < 4 ? word >> (8 * n) : 0;
      left -= n;
      if ((d->part += n) == size)
        {
          d->part = 0;
          dma_advance (d);
        }
    }
}

/* Memory -> peripheral.  */
int
dma_pull (bfsim_t *sd, int ch, uint32_t *word)
{
  struct dma *d = sd->dma[ch];
  if (!d->running || (d->cfg & CFG_WNR))
    return 0;
  *word = dma_get (d, dma_word (d));
  return 1;
}

/* Peripheral -> memory.  */
int
dma_push (bfsim_t *sd, int ch, uint32_t word)
{
  struct dma *d = sd->dma[ch];
  if (!d->running || !(d->cfg & CFG_WNR))
    return 0;
  dma_put (d, word, dma_word (d));
  return 1;
}

/* Memory DMA: source channel (even) feeds destination channel (odd), with
   the CRC engine of the stream in between when it is enabled (mode 3 scans
   the source only, mode 2 fills the destination from FILLVAL, mode 1 copies
   while computing).  The engine takes whole words, whatever the transfer size
   of the stream: a bootloader that sets one byte gets the right checksum on
   a unit.  */
#define CRC_WORD 4

/* A ring without an end is copied for so long at each start: all of the DDR.  */
#define MOST_STEPS 0x4000000

enum { MOVING = 1, AGAIN };

static void
move_memory (struct dma *src, uint32_t *steps)
{
  bfsim_t *sd = src->sd;
  struct dma *dst = sd->dma[src->ch + 1];
  void *crc = sd->crc[(src->ch - 18) / 2];
  int mode = crc_opmode (crc);

  if (mode == 3)
    {
      if (!src->running)
        return;
      while (src->running && !sd->halted && (*steps)++ < MOST_STEPS)
        {
          crc_feed (crc, dma_get (src, CRC_WORD));
        }
      if (sd->trace_dma)
        sim_log (sd, "MDMA%d: scanned into CRC (src run %d)", src->ch, src->running);
      return;
    }
  if (mode == 2)
    {
      if (!dst->running)
        return;
      while (dst->running && !sd->halted && (*steps)++ < MOST_STEPS)
        {
          const uint32_t w = crc_fillval (crc);
          crc_feed (crc, w);
          dma_put (dst, w, CRC_WORD);
        }
      if (sd->trace_dma)
        sim_log (sd, "MDMA%d: filled from CRC (dst run %d)", src->ch, dst->running);
      return;
    }
  if (!src->running || !dst->running)
    {
      if (sd->trace_dma)
        sim_log (sd, "MDMA%d: %s not enabled yet", src->ch, src->running ? "destination" : "source");
      return;
    }
  while (src->running && dst->running && !sd->halted && (*steps)++ < MOST_STEPS)
    {
      uint32_t w = dma_get (src, mode == 1 ? CRC_WORD : dma_word (src));
      if (mode == 1)
        w = crc_feed (crc, w);
      dma_put (dst, w, mode == 1 ? CRC_WORD : dma_word (dst));
    }
  if (sd->trace_dma)
    sim_log (sd, "MDMA%d: copied (src run %d dst run %d)", src->ch, src->running, dst->running);
}

/* A word that it writes may go to its own registers or to those of the CRC
   engine, and start it again while it runs: that is looked at when it is done.  */
static void
dma_mdma_run (struct dma *src)
{
  uint32_t steps = 0;
  if (src->moving)
    {
      src->moving = AGAIN;
      return;
    }
  do
    {
      src->moving = MOVING;
      move_memory (src, &steps);
    }
  while (src->moving == AGAIN && steps < MOST_STEPS && !src->sd->halted);
  src->moving = 0;
}

void
dma_mdma_kick (bfsim_t *sd, int srcch)
{
  if (srcch >= 18 && srcch < 22 && sd->dma[srcch])
    dma_mdma_run (sd->dma[srcch]);
}

static uint32_t
dma_read (bfdev_t *dv, uint32_t off, int sz)
{
  struct dma *d = dv->priv;
  (void)sz;
  switch (off)
    {
    case 0x00: return d->dscptr_nxt;
    case 0x04: return d->addrstart;
    case 0x08: return d->cfg;
    case 0x0c: return d->xcnt;
    case 0x10: return d->xmod;
    case 0x14: return d->ycnt;
    case 0x18: return d->ymod;
    case 0x24: return d->dscptr_cur;
    case 0x28: return d->dscptr_prv;
    case 0x2c: return d->addr_cur;
    case 0x30: return d->stat;
    case 0x34: return d->xcnt_cur;
    case 0x38: return d->ycnt_cur;
    }
  return 0;
}

static void
dma_write (bfdev_t *dv, uint32_t off, uint32_t val, int sz)
{
  struct dma *d = dv->priv;
  (void)sz;
  switch (off)
    {
    case 0x00: d->dscptr_nxt = val; break;
    case 0x04: d->addrstart = val; break;
    case 0x08:
      {
        int was = d->cfg & CFG_EN;
        if ((val & CFG_EN) && was && d->running)
          sim_log (d->sd, "DMA%d: CFG written while it runs", d->ch);
        d->cfg = val;
        if ((val & CFG_EN) && !(was && d->running))
          dma_start (d);
        else if (!(val & CFG_EN) && was)
          {
            d->running = 0;
            d->stat &= ~(7u << 8);
            if (d->done_irq_sid >= 0)
              sec_assert (d->sd, d->done_irq_sid, 0);
          }
        break;
      }
    case 0x0c: d->xcnt = val; break;
    case 0x10: d->xmod = val; break;
    case 0x14: d->ycnt = val; break;
    case 0x18: d->ymod = val; break;
    case 0x30:
      d->stat &= ~(val & 7);                       /* W1C of IRQDONE/IRQERR/PIRQ */
      if (!(d->stat & STAT_IRQDONE) && d->done_irq_sid >= 0)
        sec_assert (d->sd, d->done_irq_sid, 0);
      break;
    }
}

void
dma_on_start (bfsim_t *sd, int ch, void (*fn) (bfsim_t *, int))
{
  struct dma *d = sd->dma[ch];
  d->on_start = fn;
}

void
dma_init (bfsim_t *sd)
{
  int ch;
  for (ch = 0; ch < 22; ch++)
    {
      struct dma *d = calloc (1, sizeof *d);
      static char names[22][8];
      d->sd = sd;
      d->ch = ch;
      d->done_irq_sid = dma_default_sid (ch);
      snprintf (names[ch], 8, "DMA%d", ch);
      sd->dma[ch] = d;
      sim_keep (d, sizeof *d, KEEP_RESET);
      dev_add (sd, names[ch], dma_base (ch), 0x1000, dma_read, dma_write, d);
    }
}
