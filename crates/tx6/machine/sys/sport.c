/* SPORT0 at 0x2004D000 and SPORT1 at 0x2004E000: serial audio in
   multichannel mode.  The converters own the clocks: every half transfers one
   frame at each tick of one 48 kHz clock, one word per enabled slot, through
   its DMA channel.

     SPORT0 A  DMA0  out  6 slots   three stereo outputs
     SPORT0 B  DMA1  in   8 slots   tracks 1 to 4
     SPORT1 A  DMA2  in   1 slot    the microphone
     SPORT1 B  DMA3  in   4 slots   tracks 5 and 6

   Not modelled: transfers by the core without DMA, the FIFOs (a word goes
   to and from memory at its frame, not ahead of it), clocks that the chip
   makes itself.  OPEN: the clock is there from the start, whatever the codec
   was told.  On a unit a frame may begin anywhere against the program: also
   between two ports that are switched on one after the other, and then one
   hears a frame less than the other for good (audio_first_frame).  */
#include "sim.h"

struct sport_half
{
  uint32_t ctl, div, mctl, cs[4], err, ctl2, txpri, txsec;
};

static struct sports
{
  struct sport_half h[4];       /* SPORT0 A, B, SPORT1 A, B; also the DMA channel */
  ev_t ev;
  uint64_t frame;
} sports;

#define CTL_SPENPRI (1u << 0)
#define CTL_SPTRAN  (1u << 25)
#define CTL_SPENSEC (1u << 24)
#define CTL_STATUS  0xfc000000u
#define CTL_DERRPRI (1u << 29)
#define MCTL_MCE    (1u << 0)
#define ERR_MASKS   0x7u
#define ERR_DERRP   (1u << 4)
#define ERR_STATUS  0x70u

/* The first input of the converters (sim.h) that a half hears.  */
static const uint8_t first_input[4] = { 0, 0, AUDIO_MIC, 8 };
static const uint8_t status_sid[4] = { SID_SPORT0_A_STAT, SID_SPORT0_B_STAT, SID_SPORT1_A_STAT, SID_SPORT1_B_STAT };

static void
error_line (bfsim_t *sd, int i)
{
  const struct sport_half *h = &sports.h[i];
  sec_assert (sd, status_sid[i], (h->err >> 4 & h->err & ERR_MASKS) != 0);
}

/* The next enabled slot from SLOT on, -1 after the last one.  */
static int
next_slot (const struct sport_half *h, int slot)
{
  int window = (h->mctl >> 8 & 0x7f) + 1;
  if (!(h->mctl & MCTL_MCE))
    return slot == 0 ? 0 : -1;
  for (; slot < window; slot++)
    if (h->cs[slot >> 5] >> (slot & 31) & 1)
      return slot;
  return -1;
}

static void
transfer (bfsim_t *sd, int i)
{
  struct sport_half *h = &sports.h[i];
  int out = (h->ctl & CTL_SPTRAN) != 0, slot, missed = 0;
  uint32_t played[AUDIO_OUTS] = { 0 };
  for (slot = next_slot (h, 0); slot >= 0; slot = next_slot (h, slot + 1))
    {
      uint32_t w = 0;
      if (out)
        {
          missed |= !dma_pull (sd, i, &w);
          if (i == 0 && slot < AUDIO_OUTS)
            played[slot] = w;
        }
      else
        {
          int input = first_input[i] + slot;
          if (i && input < AUDIO_INS)
            w = audio_in (sports.frame, input);
          missed |= !dma_push (sd, i, w);
        }
      if (h->ctl & CTL_SPENSEC)         /* the second data line, not connected */
        {
          w = 0;
          missed |= !(out ? dma_pull (sd, i, &w) : dma_push (sd, i, w));
        }
    }
  if (out && i == 0)
    audio_out (sports.frame, played, AUDIO_OUTS);
  if (missed && !(h->err & ERR_DERRP))
    {
      h->err |= ERR_DERRP;
      error_line (sd, i);
    }
}

static void
frame (bfsim_t *sd, void *arg)
{
  int i, any = 0;
  (void)arg;
  for (i = 0; i < 4; i++)
    if (sports.h[i].ctl & CTL_SPENPRI)
      {
        transfer (sd, i);
        any = 1;
      }
  sports.frame++;
  if (any)
    sched_at (sd, &sports.ev, audio_frame_time (sports.frame));
}

static uint32_t
sport_read (bfdev_t *d, uint32_t off, int sz)
{
  struct sport_half *h = (struct sport_half *)d->priv + (off >> 7 & 1);
  (void)sz;
  if (off >= 0x100)
    return 0;
  switch (off & 0x7f)
    {
    case 0x00: return h->ctl | (h->err & ERR_DERRP ? CTL_DERRPRI : 0);
    case 0x04: return h->div;
    case 0x08: return h->mctl;
    case 0x0c: case 0x10: case 0x14: case 0x18: return h->cs[(off & 0x7f) / 4 - 3];
    case 0x20: return h->err;
    case 0x28: return h->ctl2;
    case 0x40: return h->txpri;
    case 0x48: return h->txsec;
    }
  return 0;
}

static void
sport_write (bfdev_t *d, uint32_t off, uint32_t val, int sz)
{
  struct sport_half *h = (struct sport_half *)d->priv + (off >> 7 & 1);
  int i = (int)(h - sports.h);
  (void)sz;
  if (off >= 0x100)
    return;
  switch (off & 0x7f)
    {
    case 0x00:
      h->ctl = val & ~CTL_STATUS;
      if (!(val & CTL_SPENPRI))
        {
          h->err &= ~ERR_STATUS;
          error_line (d->sd, i);
        }
      else if (!sports.ev.armed)
        {
          audio_started (d->sd->cycles);
          sports.frame = audio_frame_at (d->sd->cycles);
          sched_at (d->sd, &sports.ev, audio_frame_time (sports.frame));
        }
      break;
    case 0x04: h->div = val; break;
    case 0x08: h->mctl = val; break;
    case 0x0c: case 0x10: case 0x14: case 0x18: h->cs[(off & 0x7f) / 4 - 3] = val; break;
    case 0x20:
      h->err = (h->err & ERR_STATUS & ~val) | (val & ERR_MASKS);
      error_line (d->sd, i);
      break;
    case 0x28: h->ctl2 = val; break;
    case 0x40: h->txpri = val; break;
    case 0x48: h->txsec = val; break;
    }
}

void
sport_init (bfsim_t *sd)
{
  sports.ev.fn = frame;
  sports.ev.name = "sport";
  sim_keep (&sports, sizeof sports, KEEP_RESET);
  dev_add (sd, "SPORT0", 0x2004D000, 0x1000, sport_read, sport_write, &sports.h[0]);
  dev_add (sd, "SPORT1", 0x2004E000, 0x1000, sport_read, sport_write, &sports.h[2]);
}
