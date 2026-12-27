/* SPI2 (0x20057000) master with the 2 MiB SPI NOR flash on SSEL1.
   DMA channels 8 (TX) and 9 (RX).  */
#include "sim.h"

/* ---------------- flash device ---------------- */

struct flash
{
  bfsim_t *sd;
  int cs;            /* asserted */
  int cmd, nargs;
  uint32_t addr;
  int phase;         /* 0 cmd, 1 addr, 2 data/dummy */
  int wel;
  int dummy_left;
  uint8_t sr;
  uint32_t pp_start, pp_len;
  uint8_t pp_data[256];
  uint64_t busy;     /* until then */
};

static void
flash_cs (struct flash *f, int asserted)
{
  if (f->cs && !asserted)
    {
      /* end of a command */
      if (f->cmd == 0x02 && f->pp_len)
        {
          if (f->sd->trace_spi)
            sim_log (f->sd, "FLASH: page program %06x len %u", f->pp_start, f->pp_len);
          {
            char head[32];
            snprintf (head, sizeof head, "flash write %06x", f->pp_start);
            ev_hex (f->sd, f->sd->cycles, head, f->pp_data, f->pp_len);
          }
          f->sd->flash_dirty = 1;
          f->wel = 0;
          f->busy = f->sd->cycles + f->sd->flash_program;
        }
    }
  f->cs = asserted;
  if (asserted)
    {
      f->cmd = -1;
      f->phase = 0;
      f->nargs = 0;
      f->pp_len = 0;
    }
}

static uint8_t
flash_xfer (struct flash *f, uint8_t in)
{
  bfsim_t *sd = f->sd;
  uint32_t size = sd->flash_size;
  uint8_t out = 0xff;

  if (f->phase == 0)
    {
      f->cmd = in;
      f->nargs = 0;
      f->addr = 0;
      if (sd->cycles < f->busy && in != 0x05 && in != 0x35)
        {
          ev_line (sd, "flash command %02x while it is busy", in);
          f->cmd = 0;
          f->phase = 2;
          return out;
        }
      switch (in)
        {
        case 0x03: case 0x0b: case 0x02: case 0x20: case 0x52: case 0xd8: case 0x5a:
          f->phase = 1;
          break;
        case 0x06: f->wel = 1; break;
        case 0x04: f->wel = 0; break;
        case 0xc7: case 0x60:
          if (f->wel) { memset (sd->flash, 0xff, size); bus_wrote (sd, XIP_BASE, size); sd->flash_dirty = 1; f->wel = 0;
                        ev_line (sd, "flash erase %06x %x", 0, size); }
          break;
        case 0x05: case 0x35: case 0x9f: case 0x90: case 0xab: case 0x4b: case 0x01: case 0xb9:
        case 0x66: case 0x99: case 0x75: case 0x7a:
          f->phase = 2;
          break;
        default:
          f->phase = 2;
          sim_log (sd, "FLASH: unknown command %02x", in);
          break;
        }
      return out;
    }
  if (f->phase == 1)
    {
      f->addr = (f->addr << 8) | in;
      if (++f->nargs == 3)
        {
          f->phase = 2;
          f->dummy_left = (f->cmd == 0x0b) ? 1 : 0;
          if (f->cmd == 0x20 || f->cmd == 0x52 || f->cmd == 0xd8)
            {
              uint32_t len = f->cmd == 0x20 ? 0x1000 : f->cmd == 0x52 ? 0x8000 : 0x10000;
              uint32_t a = f->addr & ~(len - 1) & (size - 1);
              if (f->wel)
                {
                  memset (sd->flash + a, 0xff, len);
                  bus_wrote (sd, XIP_BASE + a, len);
                  sd->flash_dirty = 1;
                  if (sd->trace_spi)
                    sim_log (sd, "FLASH: erase %06x len %x", a, len);
                  ev_line (sd, "flash erase %06x %x", a, len);
                  f->busy = sd->cycles + sd->flash_erase;
                }
              f->wel = 0;
            }
          if (f->cmd == 0x02)
            {
              f->pp_start = f->addr & (size - 1);
              f->pp_len = 0;
            }
        }
      return out;
    }
  /* phase 2 */
  switch (f->cmd)
    {
    case 0x03: case 0x0b:
      if (f->dummy_left) { f->dummy_left--; return 0xff; }
      out = sd->flash[f->addr & (size - 1)];
      f->addr++;
      break;
    case 0x02:
      if (f->wel && f->pp_len < 256)
        {
          uint32_t a = (f->pp_start & ~0xffu) | ((f->pp_start + f->pp_len) & 0xff);
          sd->flash[a & (size - 1)] &= in;      /* program clears bits */
          bus_wrote (sd, XIP_BASE + (a & (size - 1)), 1);
          f->pp_data[f->pp_len++] = in;
        }
      break;
    case 0x05: out = (f->wel ? 2 : 0) | (sd->cycles < f->busy); break;
    case 0x35: out = 0x00; break;
    case 0x9f:
      {
        static const uint8_t id[] = { 0xef, 0x40, 0x15 };   /* W25Q16-like, 2 MiB */
        out = f->nargs < 3 ? id[f->nargs] : 0;
        f->nargs++;
        break;
      }
    case 0x90: out = f->nargs < 3 ? 0 : 0xef; f->nargs++; break;
    case 0x4b: out = f->nargs < 4 ? 0 : (uint8_t)(0xa0 + f->nargs); f->nargs++; break;
    case 0xab: out = 0x14; break;
    default: break;
    }
  return out;
}

/* ---------------- SPI controller ---------------- */

struct spi
{
  bfsim_t *sd;
  struct flash fl;
  uint32_t ctl, rxctl, txctl, clk, dly, slvsel, rwc, rwcr, twc, twcr, imsk, stat, ilat, mmrdh, mmtop;
  uint32_t rfifo[8];
  int rh, rt, rn;
  uint32_t tfifo[8];
  int th, tt, tn;
  int txch, rxch;
  int sid_stat;
  int tx_words, rx_words;      /* counts within the current enable */
  int tf_pending;              /* last word shifting; TF next tick */
  ev_t ev;
};

#define SCTL_EN   (1u << 0)
#define SCTL_MSTR (1u << 1)
#define SCTL_SIZE(c) (((c) >> 9) & 3)
#define SCTL_LSBF (1u << 11)
#define RXCTL_REN (1u << 0)
#define RXCTL_RTI (1u << 2)
#define RXCTL_RWCEN (1u << 3)
#define RXCTL_RDR(c) (((c) >> 4) & 7)
#define TXCTL_TEN (1u << 0)
#define TXCTL_TTI (1u << 2)
#define TXCTL_TWCEN (1u << 3)
#define TXCTL_TDR(c) (((c) >> 4) & 7)

#define ILAT_RUWM (1u << 1)
#define ILAT_TUWM (1u << 2)
#define ILAT_ROE  (1u << 4)
#define ILAT_TUE  (1u << 5)
#define ILAT_TS   (1u << 8)
#define ILAT_RS   (1u << 9)
#define ILAT_RF   (1u << 10)  /* receive finished (RWC reached) */
#define ILAT_TF   (1u << 11)  /* transmit finished (TWC reached) */

/* FIFO watermark data requests (PIO mode): without DMA on the channel the
   TX/RX data-request conditions raise the channel's interrupt source.
   Thresholds assume a 4-word FIFO: RDR 1 >=1, 2 >=1, 3 >=2, 4 >=3, 5 full.  */
static void
spi_update_irq (struct spi *s)
{
  int rdr = RXCTL_RDR (s->rxctl), tdr = TXCTL_TDR (s->txctl);
  static const int rx_need[8] = { 99, 1, 1, 2, 3, 4, 99, 99 };
  static const int tx_room[8] = { -1, 3, 3, 2, 1, 0, -1, -1 };   /* tn must be <= */
  /* Once the receive word count has completed, the words left in the FIFO
     raise the request even below the watermark (1-word transfers).  */
  int rx_done = (s->rxctl & RXCTL_RWCEN) && s->rwc && !s->rwcr;
  int rx_req = (s->ctl & SCTL_EN) && rdr && !dma_enabled (s->sd, s->rxch)
               && (s->rn >= rx_need[rdr] || (rx_done && s->rn > 0));
  int tx_req = (s->ctl & SCTL_EN) && (s->txctl & TXCTL_TEN) && tdr && !dma_enabled (s->sd, s->txch) && tx_room[tdr] >= 0
               && s->tn <= tx_room[tdr];
  sec_assert_line (s->sd, s->sid_stat, 1, (s->ilat & s->imsk) != 0);
  sec_assert_line (s->sd, SID_SPI2_RXDMA, 1, rx_req);
  sec_assert_line (s->sd, SID_SPI2_TXDMA, 1, tx_req);
}

static int
spi_word_bytes (struct spi *s)
{
  static const int n[4] = { 1, 2, 4, 4 };
  return n[SCTL_SIZE (s->ctl)];
}

static void
spi_cs_update (struct spi *s)
{
  /* SSEL1: enable bit 1, value bit 9 (active low).  */
  int asserted = (s->slvsel & (1u << 1)) && !(s->slvsel & (1u << 9));
  if (!(s->ctl & SCTL_EN))
    asserted = 0;
  if (asserted != s->fl.cs)
    {
      if (s->sd->trace_spi)
        sim_log (s->sd, "SPI2: CS %s", asserted ? "assert" : "release");
      flash_cs (&s->fl, asserted);
    }
}

/* Shift one word out/in through the slave.  */
static uint32_t
spi_shift (struct spi *s, uint32_t out)
{
  int n = spi_word_bytes (s);
  uint32_t in = 0;
  int i;
  for (i = 0; i < n; i++)
    {
      uint8_t b, r;
      if (s->ctl & SCTL_LSBF)
        b = (out >> (8 * i)) & 0xff;
      else
        b = (out >> (8 * (n - 1 - i))) & 0xff;
      r = s->fl.cs ? flash_xfer (&s->fl, b) : 0xff;
      if (s->ctl & SCTL_LSBF)
        in |= (uint32_t)r << (8 * i);
      else
        in = (in << 8) | r;
    }
  if (s->sd->trace_spi)
    sim_log (s->sd, "SPI2: xfer out %0*x in %0*x", n * 2, out, n * 2, in);
  return in;
}

static void
spi_rx_word (struct spi *s, uint32_t w)
{
  if (!(s->rxctl & RXCTL_REN))
    return;
  if (dma_active (s->sd, s->rxch))
    {
      dma_push (s->sd, s->rxch, w);
    }
  else
    {
      if (s->rn == 8)
        {
          s->ilat |= ILAT_ROE;
          return;
        }
      s->rfifo[s->rt] = w;
      s->rt = (s->rt + 1) & 7;
      s->rn++;
    }
  s->rx_words++;
  if ((s->rxctl & RXCTL_RWCEN) && s->rwcr)
    {
      s->rwcr--;
      if (!s->rwcr)
        {
          s->ilat |= ILAT_RF;
          if (s->rxctl & RXCTL_RTI)
            s->rxctl &= ~RXCTL_REN;
        }
    }
}

/* Cycles to shift one word at the programmed SCK (SCLK0 / (BAUD + 1)).  */
static uint64_t
spi_word_cycles (struct spi *s)
{
  uint32_t baud = (s->clk & 0xffff) + 1;
  uint64_t sck = SCLK0_HZ / baud;
  return (CCLK_HZ * 8ULL * spi_word_bytes (s)) / (sck ? sck : 1) + 1;
}

/* One word of a DMA-driven or receive-only transfer; reschedules itself
   while there is work so the DMA-done and SPI-finished events happen in
   hardware order.  */
static void
spi_xfer_step (bfsim_t *sd, void *arg)
{
  struct spi *s = arg;
  uint32_t w;
  int did = 0;

  if (!(s->ctl & SCTL_EN))
    return;
  if (s->tf_pending)
    {
      s->tf_pending = 0;
      s->ilat |= ILAT_TF;
      if (s->txctl & TXCTL_TTI)
        s->txctl &= ~TXCTL_TEN;
      did = 1;
    }
  else if (s->txctl & TXCTL_TEN)
    {
      int have = 0;
      /* PIO receive with a full RX FIFO: hold the clock instead of overflowing
         (the real CPU drains faster than our instruction timing suggests).  */
      if ((s->rxctl & RXCTL_REN) && !dma_active (sd, s->rxch) && s->rn >= 8)
        {
          sched_in (sd, &s->ev, spi_word_cycles (s));
          return;
        }
      if (!((s->txctl & TXCTL_TWCEN) && !s->twcr))
        {
          if (dma_active (sd, s->txch))
            have = dma_pull (sd, s->txch, &w);
          else if (s->tn)
            {
              w = s->tfifo[s->th];
              s->th = (s->th + 1) & 7;
              s->tn--;
              have = 1;
            }
        }
      if (have)
        {
          spi_rx_word (s, spi_shift (s, w));
          s->tx_words++;
          did = 1;
          if (s->txctl & TXCTL_TWCEN)
            {
              s->twcr--;
              if (!s->twcr)
                s->tf_pending = 1;
            }
        }
    }
  else if (!(s->txctl & TXCTL_TEN) && (s->rxctl & RXCTL_REN) && (s->rxctl & RXCTL_RWCEN) && s->rwcr)
    {
      int room = dma_active (sd, s->rxch) ? 1 : s->rn < 8;
      if (room)
        {
          spi_rx_word (s, spi_shift (s, 0xffffffffu));
          did = 1;
        }
    }
  spi_update_irq (s);
  if (did)
    sched_in (sd, &s->ev, spi_word_cycles (s));
}

static void
spi_kick (struct spi *s)
{
  if (!s->ev.armed && (s->ctl & SCTL_EN))
    sched_in (s->sd, &s->ev, spi_word_cycles (s));
}

static void
spi_dma_kick (bfsim_t *sd, int ch)
{
  (void)ch;
  spi_kick (sd->spi2);
}

/* Words still to move: a burst that has not reached its count, a word in the
   transmit FIFO, or the last word on the wire.  */
static int
spi_moving (struct spi *s)
{
  if (!(s->ctl & SCTL_EN))
    return 0;
  if (s->tf_pending)
    return 1;
  if (s->txctl & TXCTL_TEN)
    {
      if ((s->txctl & TXCTL_TWCEN) && !s->twcr)
        return 0;
      return s->tn > 0 || dma_active (s->sd, s->txch);
    }
  return (s->rxctl & RXCTL_REN) && (s->rxctl & RXCTL_RWCEN) && s->rwcr;
}

static uint32_t
spi_stat (struct spi *s)
{
  uint32_t v = 0;
  int rfs = s->rn == 0 ? 0 : s->rn >= 8 ? 4 : (s->rn * 4 + 7) / 8;
  if (rfs > 4) rfs = 4;
  v |= !spi_moving (s);                     /* SPIF */
  v |= (uint32_t)rfs << 12;                 /* RFS */
  v |= (uint32_t)(s->tn == 0 ? 4 : s->tn >= 8 ? 0 : 4 - (s->tn * 4 + 7) / 8) << 16;   /* TFS */
  if (s->tn >= 8)
    v |= 1u << 23;                          /* TFF */
  if (s->rn == 0)
    v |= 1u << 22;                          /* RFE */
  v |= s->ilat & (ILAT_ROE | ILAT_TUE | ILAT_TF | ILAT_RF);
  return v;
}

static uint32_t
spi_read (bfdev_t *d, uint32_t off, int sz)
{
  struct spi *s = d->priv;
  (void)sz;
  switch (off)
    {
    case 0x04: return s->ctl;
    case 0x08: return s->rxctl;
    case 0x0c: return s->txctl;
    case 0x10: return s->clk;
    case 0x14: return s->dly;
    case 0x18: return s->slvsel;
    case 0x1c: return s->rwc;
    case 0x20: return s->rwcr;
    case 0x24: return s->twc;
    case 0x28: return s->twcr;
    case 0x30: return s->imsk;
    case 0x40: return spi_stat (s);
    case 0x44: return s->ilat;
    case 0x50:
      {
        uint32_t w = 0;
        if (s->rn)
          {
            w = s->rfifo[s->rh];
            s->rh = (s->rh + 1) & 7;
            s->rn--;
            spi_kick (s);
          }
        spi_update_irq (s);
        return w;
      }
    case 0x58: return 0;
    case 0x60: return s->mmrdh;
    case 0x64: return s->mmtop;
    }
  return 0;
}

static void
spi_write (bfdev_t *d, uint32_t off, uint32_t val, int sz)
{
  struct spi *s = d->priv;
  (void)sz;
  switch (off)
    {
    case 0x04:
      if ((s->ctl & SCTL_EN) && !(val & SCTL_EN))
        {
          /* Disabling the SPI flushes both FIFOs and the word counters.  */
          if (s->sd->trace_spi && (s->tn || s->rn))
            sim_log (s->sd, "SPI2: disabled, flushing %d tx / %d rx words", s->tn, s->rn);
          s->th = s->tt = s->tn = 0;
          s->rh = s->rt = s->rn = 0;
          s->tf_pending = 0;
          s->tx_words = s->rx_words = 0;
        }
      s->ctl = val;
      spi_cs_update (s);
      spi_kick (s);
      spi_update_irq (s);
      break;
    case 0x08:
      s->rxctl = val;
      if (val & RXCTL_RWCEN)
        s->rwcr = s->rwc;
      spi_kick (s);
      spi_update_irq (s);
      break;
    case 0x0c:
      s->txctl = val;
      if (val & TXCTL_TWCEN)
        s->twcr = s->twc;
      spi_kick (s);
      spi_update_irq (s);
      break;
    case 0x10: s->clk = val; break;
    case 0x14: s->dly = val; break;
    case 0x18: s->slvsel = val; spi_cs_update (s); break;
    case 0x1c: s->rwc = val; s->rwcr = val; break;
    case 0x24: s->twc = val; s->twcr = val; break;
    case 0x30: s->imsk = val; spi_update_irq (s); break;
    case 0x34: s->imsk &= ~val; spi_update_irq (s); break;
    case 0x38: s->imsk |= val; spi_update_irq (s); break;
    case 0x40: s->ilat &= ~val; spi_update_irq (s); break;
    case 0x48: s->ilat &= ~val; spi_update_irq (s); break;
    case 0x58:
      /* core-driven transmit: queue in the 8-deep TX FIFO (accepted even
         while the controller is disabled) */
      if (s->tn < 8)
        {
          s->tfifo[s->tt] = val;
          s->tt = (s->tt + 1) & 7;
          s->tn++;
        }
      else
        s->ilat |= ILAT_TUE;
      spi_kick (s);
      spi_update_irq (s);
      break;
    case 0x60: s->mmrdh = val; break;
    case 0x64: s->mmtop = val; break;
    }
}

void
spi_init (bfsim_t *sd)
{
  struct spi *s = calloc (1, sizeof *s);
  s->sd = sd;
  s->fl.sd = sd;
  s->txch = 8;
  s->rxch = 9;
  s->sid_stat = SID_SPI2_STAT;
  s->slvsel = 0xfe00;      /* all slave selects high */
  s->ev.fn = spi_xfer_step;
  s->ev.arg = s;
  s->ev.name = "spi";
  sd->spi2 = s;
  sim_keep (s, sizeof *s, KEEP_RESET);
  dev_add (sd, "SPI2", 0x20057000, 0x1000, spi_read, spi_write, s);
  dev_stub (sd, "SPI0", 0x20055000, 0x1000);
  dev_stub (sd, "SPI1", 0x20056000, 0x1000);
  dev_stub (sd, "SPIHP0", 0x20058000, 0x1000);
  dma_on_start (sd, 8, spi_dma_kick);
  dma_on_start (sd, 9, spi_dma_kick);
}
