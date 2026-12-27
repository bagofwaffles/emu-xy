/* CRC0 and CRC1 (0x200B0000, 0x200B1000), hardware reference, chapter 14: an
   engine for 32-bit polynomials between the two halves of a memory DMA pair
   (CRC0 with DMA18/19, CRC1 with DMA20/21).  By CRC_CTL (table 14-6) it copies
   and computes, fills, or reads and computes; the order of the bits, bytes and
   halves of a word can be turned before (table 14-3).  The core may hand it
   words as well, through CRC_DFIFO.  */
#include "sim.h"

struct crc
{
  bfsim_t *sd;
  int idx;
  uint32_t ctl, dcnt, dcntrld, comp, fillval, inen, poly, stat, dcntcap;
  uint32_t result;              /* as the engine has it */
  uint32_t result_fin;          /* as it was written: a later change of CRC_CTL does not turn it */
  int sid;                      /* the count is through; the next one: another result than expected */
};

#define CTL_BLKEN     (1u << 0)
#define CTL_OPMODE(c) (((c) >> 4) & 0xf)
#define CTL_AUTOCLRZ  (1u << 8)
#define CTL_AUTOCLRF  (1u << 9)
#define CTL_IRRSTALL  (1u << 13)
#define CTL_BITMIRR   (1u << 16)        /* the bits of each byte */
#define CTL_BYTMIRR   (1u << 17)        /* the bytes of the word */
#define CTL_W16SWP    (1u << 18)        /* its halves */
#define CTL_FDSEL     (1u << 19)        /* a copy gets the turned word */
#define CTL_RSLTMIRR  (1u << 20)        /* what goes into RESULT_CUR and RESULT_FIN is reversed */
#define CTL_POLYMIRR  (1u << 21)
#define CTL_CMPMIRR   (1u << 22)

#define STAT_CMPERR  (1u << 1)
#define STAT_DCNTEXP (1u << 4)
#define STAT_LUTDONE (1u << 19)

static uint32_t
bitrev32 (uint32_t v)
{
  v = ((v >> 1) & 0x55555555u) | ((v & 0x55555555u) << 1);
  v = ((v >> 2) & 0x33333333u) | ((v & 0x33333333u) << 2);
  v = ((v >> 4) & 0x0f0f0f0fu) | ((v & 0x0f0f0f0fu) << 4);
  v = ((v >> 8) & 0x00ff00ffu) | ((v & 0x00ff00ffu) << 8);
  return (v >> 16) | (v << 16);
}

static uint32_t
bitrev_bytes (uint32_t v)
{
  v = ((v >> 1) & 0x55555555u) | ((v & 0x55555555u) << 1);
  v = ((v >> 2) & 0x33333333u) | ((v & 0x33333333u) << 2);
  v = ((v >> 4) & 0x0f0f0f0fu) | ((v & 0x0f0f0f0fu) << 4);
  return v;
}

static uint32_t
bswap32 (uint32_t v)
{
  return (v >> 24) | ((v >> 8) & 0xff00) | ((v << 8) & 0xff0000) | (v << 24);
}

static void
crc_update_irq (struct crc *c)
{
  sec_assert (c->sd, c->sid, (c->stat & c->inen & STAT_DCNTEXP) != 0);
  sec_assert (c->sd, c->sid + 1, (c->stat & c->inen & STAT_CMPERR) != 0);
}

/* MSB-first polynomial division of one 32-bit word.  */
static uint32_t
crc_word (uint32_t crc, uint32_t data, uint32_t poly)
{
  int i;
  crc ^= data;
  for (i = 0; i < 32; i++)
    crc = (crc & 0x80000000u) ? (crc << 1) ^ poly : crc << 1;
  return crc;
}

static uint32_t
mirrored (struct crc *c, uint32_t bit, uint32_t v)
{
  return c->ctl & bit ? bitrev32 (v) : v;
}

int
crc_opmode (void *crc)
{
  struct crc *c = crc;
  if (!c || !(c->ctl & CTL_BLKEN))
    return 0;
  return CTL_OPMODE (c->ctl);
}

uint32_t
crc_fillval (void *crc)
{
  return ((struct crc *)crc)->fillval;
}

/* Takes a word and returns what a copy writes for it.  */
uint32_t
crc_feed (void *crc, uint32_t in)
{
  struct crc *c = crc;
  uint32_t w = in;
  if (!(c->ctl & CTL_BLKEN))
    return in;
  if (c->ctl & CTL_BITMIRR)
    w = bitrev_bytes (w);
  if (c->ctl & CTL_BYTMIRR)
    w = bswap32 (w);
  if (c->ctl & CTL_W16SWP)
    w = (w >> 16) | (w << 16);
  c->result = crc_word (c->result, w, mirrored (c, CTL_POLYMIRR, c->poly));
  if (c->dcnt && !--c->dcnt)
    {
      c->result_fin = mirrored (c, CTL_RSLTMIRR, c->result);
      c->stat |= STAT_DCNTEXP;
      if ((CTL_OPMODE (c->ctl) == 1 || CTL_OPMODE (c->ctl) == 3)
          && c->result_fin != mirrored (c, CTL_CMPMIRR, c->comp))
        c->stat |= STAT_CMPERR;
      if (c->sd->trace_dma)
        sim_log (c->sd, "CRC%d: count expired, result %08x (comp %08x)", c->idx, c->result_fin, c->comp);
      if (c->ctl & CTL_IRRSTALL && !(c->ctl & CTL_AUTOCLRZ) != !(c->ctl & CTL_AUTOCLRF))
        c->result = c->ctl & CTL_AUTOCLRF ? 0xffffffffu : 0;
      c->dcnt = c->dcntrld;
      crc_update_irq (c);
    }
  return c->ctl & CTL_FDSEL ? w : in;
}

static uint32_t
crc_read (bfdev_t *d, uint32_t off, int sz)
{
  struct crc *c = d->priv;
  (void)sz;
  switch (off)
    {
    case 0x00: return c->ctl;
    case 0x04: return c->dcnt;
    case 0x08: return c->dcntrld;
    case 0x14: return c->comp;
    case 0x18: return c->fillval;
    case 0x20: return c->inen;
    case 0x2c: return c->poly;
    case 0x40: return c->stat | STAT_LUTDONE;
    case 0x44: return c->dcntcap;
    case 0x4c: return c->result_fin;
    case 0x50: return mirrored (c, CTL_RSLTMIRR, c->result);
    }
  return 0;
}

static void
crc_write (bfdev_t *d, uint32_t off, uint32_t val, int sz)
{
  struct crc *c = d->priv;
  (void)sz;
  switch (off)
    {
    case 0x00:
      c->ctl = val;
      if (c->sd->trace_dma && (val & CTL_BLKEN))
        sim_log (c->sd, "CRC%d: enable ctl %08x poly %08x dcnt %u seed %08x", c->idx, val, c->poly,
                 c->dcnt, c->result);
      if (val & CTL_BLKEN)
        dma_mdma_kick (c->sd, 18 + 2 * c->idx);
      break;
    case 0x04: c->dcnt = val; break;
    case 0x08: c->dcntrld = val; break;
    case 0x14: c->comp = val; break;
    case 0x18: c->fillval = val; break;
    case 0x1c: crc_feed (c, val); break;
    case 0x20: c->inen = val; crc_update_irq (c); break;
    case 0x24: c->inen |= val; crc_update_irq (c); break;
    case 0x28: c->inen &= ~val; crc_update_irq (c); break;
    case 0x2c: c->poly = val; break;
    case 0x40: c->stat &= ~(val & 0xff); crc_update_irq (c); break;
    case 0x4c: c->result_fin = mirrored (c, CTL_RSLTMIRR, val); break;
    case 0x50: c->result = mirrored (c, CTL_RSLTMIRR, val); break;
    }
}

void
crc_init (bfsim_t *sd)
{
  int i;
  for (i = 0; i < 2; i++)
    {
      struct crc *c = calloc (1, sizeof *c);
      c->sd = sd;
      c->idx = i;
      c->sid = i ? SID_CRC1_DCNTEXP : SID_CRC0_DCNTEXP;
      c->poly = 0x04C11DB7u;
      dev_add (sd, i ? "CRC1" : "CRC0", 0x200B0000 + i * 0x1000, 0x1000, crc_read, crc_write, c);
      sd->crc[i] = c;
      sim_keep (c, sizeof *c, KEEP_RESET);
    }
}
