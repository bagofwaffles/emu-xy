/* TWI0 (I2C master, 0x2004A000) and the I2C devices on the TX-6 board.
   On the bus itself: the 8-channel mux (0x70, one bit per channel, reset by
   PA00) and an authentication chip (0x10).  Behind the mux: channel
   1 the three input converters, 5 the display, 6 the two LED drivers and
   the memory with a serial number, 7 the codec and the two output
   converters.  A device answers only while its channel is selected.  */
#include "sim.h"

/* ---------------- I2C device framework ---------------- */

typedef struct i2c_dev
{
  const char *name;
  int addr;
  int chan;             /* behind this channel of the mux, -1 = on the bus itself */
  void (*start) (struct i2c_dev *d, int read);
  int (*write) (struct i2c_dev *d, uint8_t b);     /* 0 = NAK */
  uint8_t (*read) (struct i2c_dev *d);
  void (*stop) (struct i2c_dev *d);
  void *priv;
  bfsim_t *sd;
} i2c_dev_t;

/* Generic register file: addr_bytes address bytes, skip bytes without
   effect, then data; reads continue from the last address, auto-increment.
   A register is `width` bytes, high byte first.  */
struct regfile
{
  int addr_bytes;
  int skip;
  int width;
  uint32_t cur;
  int phase;              /* bytes of address (and skipped ones) received */
  int dpos;
  uint32_t nregs;
  uint8_t *regs;          /* nregs * width bytes */
  uint32_t mask;
  void (*on_write) (i2c_dev_t *d, uint32_t reg, uint8_t old, uint8_t now);   /* a whole register written */
  void (*on_read) (i2c_dev_t *d, uint32_t reg);
};

static void
rf_start (i2c_dev_t *d, int read)
{
  struct regfile *r = d->priv;
  if (!read)
    r->phase = 0;
  r->dpos = 0;
}

static int
rf_write (i2c_dev_t *d, uint8_t b)
{
  struct regfile *r = d->priv;
  if (r->phase < r->addr_bytes)
    {
      r->cur = (r->cur << 8) | b;
      if (++r->phase == r->addr_bytes)
        r->cur &= r->mask;
      return 1;
    }
  if (r->phase < r->addr_bytes + r->skip)
    {
      r->phase++;
      return 1;
    }
  if (r->cur < r->nregs)
    {
      uint8_t *p = r->regs + r->cur * r->width + r->dpos, old = *p;
      if (d->sd->trace_i2c)
        sim_log (d->sd, "I2C %s: reg[%0*x] <= %02x", d->name, r->addr_bytes * 2, r->cur, b);
      *p = b;
      if (r->on_write && r->dpos == r->width - 1)
        r->on_write (d, r->cur, old, b);
    }
  if (++r->dpos == r->width)
    {
      r->dpos = 0;
      r->cur = (r->cur + 1) & r->mask;
    }
  return 1;
}

static uint8_t
rf_read (i2c_dev_t *d)
{
  struct regfile *r = d->priv;
  uint8_t v = r->cur < r->nregs ? r->regs[r->cur * r->width + r->dpos] : 0;
  if (d->sd->trace_i2c)
    sim_log (d->sd, "I2C %s: reg[%0*x] => %02x", d->name, r->addr_bytes * 2, r->cur, v);
  if (r->on_read && r->dpos == r->width - 1)
    r->on_read (d, r->cur);
  if (++r->dpos == r->width)
    {
      r->dpos = 0;
      r->cur = (r->cur + 1) & r->mask;
    }
  return v;
}

static i2c_dev_t *
regfile_new (bfsim_t *sd, const char *name, int addr, int addr_bytes, int skip, int width, uint32_t nregs)
{
  i2c_dev_t *d = calloc (1, sizeof *d);
  struct regfile *r = calloc (1, sizeof *r);
  r->addr_bytes = addr_bytes;
  r->skip = skip;
  r->width = width;
  r->nregs = nregs;
  r->regs = calloc (nregs, width);
  sim_keep (r->regs, nregs * width, KEEP_POWER);
  r->mask = addr_bytes == 1 ? 0xff : addr_bytes == 2 ? 0xffff : 0xffffff;
  d->name = name;
  d->addr = addr;
  d->start = rf_start;
  d->write = rf_write;
  d->read = rf_read;
  d->priv = r;
  d->sd = sd;
  return d;
}

/* ---------------- the LED drivers ----------------

   Output N has its level in register N; bit 0 of register 0xA0 lets a
   driver run, and PA15 enables both.  */

static i2c_dev_t *led_driver[2];

int
twi_led (bfsim_t *sd, int chip, int output)
{
  const struct regfile *r = led_driver[chip]->priv;
  return sd->bf_powered && (r->regs[0xa0] & 1) && gpio_pin_read (sd, 0, 15) ? r->regs[output] : 0;
}

/* ---------------- the authentication chip ----------------

   What it says is for licensees of the accessory protocol only.  A program may
   bring a model along (sd->auth); without one it takes every byte and answers
   with zeros.  */

static void
auth_start (i2c_dev_t *d, int read)
{
  if (d->sd->auth)
    d->sd->auth->start (d->sd, read);
}

static int
auth_write (i2c_dev_t *d, uint8_t b)
{
  return d->sd->auth ? d->sd->auth->write (d->sd, b) : 1;
}

static uint8_t
auth_read (i2c_dev_t *d)
{
  return d->sd->auth ? d->sd->auth->read (d->sd) : 0;
}

static i2c_dev_t *
auth_new (bfsim_t *sd)
{
  i2c_dev_t *d = calloc (1, sizeof *d);
  if (sd->auth)
    sd->auth->init (sd);
  d->name = "auth";
  d->addr = 0x10;
  d->start = auth_start;
  d->write = auth_write;
  d->read = auth_read;
  d->sd = sd;
  return d;
}

/* The last byte of a register.  */
static uint8_t *
regfile_byte (i2c_dev_t *d, uint32_t reg)
{
  struct regfile *r = d->priv;
  return r->regs + reg * r->width + r->width - 1;
}

/* ---------------- jacks that the Blackfin finds itself ----------------

   CUE: the codec pulls PB07 low while 0x1806 (jack: 1 in, 2 out) or bit 8
   of 0x1805 (microphone detection done) is set; writing ones clears them.
   Bit 0 of 0x1886 is the jack itself: 1 while a plug is in.
   Bit 0 of 0x2a3 starts the detection, bit 2 of 0x2a5 = no microphone.
   AUX: the second converter pulls PC03 low; its status 0xf0000 (0x40 in,
   0x20 out) clears when it is read.  */

static i2c_dev_t *codec, *dac_aux;
static int cue_mic;
static ev_t mic_ev;

static void
codec_irq (bfsim_t *sd)
{
  uint8_t *mic = regfile_byte (codec, 0x1805) - 1;
  gpio_set_input (sd, 1, 7, !(*regfile_byte (codec, 0x1806) & 3 || *mic & 1));
}

static void
mic_detected (bfsim_t *sd, void *arg)
{
  uint8_t *r = regfile_byte (codec, 0x2a5);
  (void)arg;
  *r = (*r & ~4) | (cue_mic ? 0 : 4);
  regfile_byte (codec, 0x1805)[-1] |= 1;
  codec_irq (sd);
}

static void
codec_write (i2c_dev_t *d, uint32_t reg, uint8_t old, uint8_t now)
{
  uint8_t *low = regfile_byte (d, reg);
  switch (reg)
    {
    case 0x1806:
      *low = old & ~now;
      codec_irq (d->sd);
      break;
    case 0x1805:
      /* The high byte went in first; the flag that it clears is there.  */
      low[-1] = 0;
      *low = old & ~now;
      codec_irq (d->sd);
      break;
    case 0x2a3:
      if ((now & 1) && !(old & 1))
        sched_in (d->sd, &mic_ev, MS (20));
      break;
    }
}

static void
dac_aux_read (i2c_dev_t *d, uint32_t reg)
{
  if (reg == 0xf0000)
    {
      *regfile_byte (d, reg) = 0;
      gpio_set_input (d->sd, 2, 3, 1);
    }
}

void
twi_jack (bfsim_t *sd, int which, int in, int mic)
{
  if (which == TWI_JACK_CUE)
    {
      cue_mic = mic;
      *regfile_byte (codec, 0x1806) |= in ? 1 : 2;
      *regfile_byte (codec, 0x1886) = in ? 1 : 0;
      codec_irq (sd);
    }
  else
    {
      *regfile_byte (dac_aux, 0xf0000) = in ? 0x40 : 0x20;
      gpio_set_input (sd, 2, 3, 0);
    }
}

/* ---------------- mux ---------------- */

struct mux { uint8_t mask; };

static int
mux_write (i2c_dev_t *d, uint8_t b)
{
  struct mux *m = d->priv;
  if (m->mask != b && d->sd->trace_i2c)
    sim_log (d->sd, "I2C mux: channels %02x", b);
  m->mask = b;
  return 1;
}

static uint8_t
mux_read (i2c_dev_t *d)
{
  struct mux *m = d->priv;
  return m->mask;
}

/* ---------------- OLED (SSD1306 commands, 48 x 64 pixels in use) ----------------

   The controller has 128 columns; the panel shows the window that the
   column and page address commands (0x21, 0x22) select.  A frame is one
   data transfer; the ones that change the picture are logged when the
   transfer ends.  */

#define OLED_W 128
#define OLED_H 64

struct oled
{
  bfsim_t *sd;
  uint8_t fb[OLED_W * OLED_H / 8];   /* page-major like the controller */
  int ctrl;              /* control byte seen: 0 = none yet */
  int expect_ctrl;
  int cmd_pending;       /* command awaiting argument bytes */
  int cmd_args;
  int col, page;
  int col_lo, col_hi, page_lo, page_hi;
  int addr_mode;         /* 0 horizontal, 1 vertical, 2 page */
  int on, inverted, contrast;
  int dirty;
  int sent;              /* bytes of a picture in this transfer */
  unsigned frames;
  uint8_t cmds[64];      /* command bytes of this transfer */
  int ncmds;
};

static void
oled_start (i2c_dev_t *d, int read)
{
  struct oled *o = d->priv;
  (void)read;
  o->expect_ctrl = 1;
  o->ncmds = 0;
  o->sent = 0;
}

static void
oled_cmd (struct oled *o, uint8_t c)
{
  if (o->ncmds < (int)sizeof o->cmds)
    o->cmds[o->ncmds++] = c;
  if (o->cmd_pending)
    {
      switch (o->cmd_pending)
        {
        case 0x21:
          if (o->cmd_args == 0) { o->col_lo = c & 0x7f; o->col = c & 0x7f; }
          else o->col_hi = c & 0x7f;
          break;
        case 0x22:
          if (o->cmd_args == 0) { o->page_lo = c & 7; o->page = c & 7; }
          else o->page_hi = c & 7;
          break;
        case 0x20: o->addr_mode = c & 3; break;
        case 0x81: if (o->contrast != c) { o->contrast = c; o->dirty = 1; } break;
        default: break;
        }
      o->cmd_args++;
      if ((o->cmd_pending == 0x21 || o->cmd_pending == 0x22) ? o->cmd_args == 2 : 1)
        o->cmd_pending = 0;
      return;
    }
  switch (c & 0xf0)
    {
    case 0x00: o->col = (o->col & 0xf0) | (c & 0x0f); return;          /* lower column */
    case 0x10: o->col = (o->col & 0x0f) | ((c & 0x0f) << 4); return;   /* higher column */
    case 0xb0: o->page = c & 7; return;                                 /* page start */
    default: break;
    }
  switch (c)
    {
    case 0x20: case 0x81: case 0xd3: case 0xd5: case 0xd9: case 0xda: case 0xdb: case 0xa8:
    case 0x8d: case 0xad: case 0xd8:
      o->cmd_pending = c; o->cmd_args = 0;
      break;
    case 0x21: case 0x22:
      o->cmd_pending = c; o->cmd_args = 0;
      break;
    case 0xae: if (o->on) { o->on = 0; o->dirty = 1; } break;
    case 0xaf: if (!o->on) { o->on = 1; o->dirty = 1; } break;
    case 0xa6: if (o->inverted) { o->inverted = 0; o->dirty = 1; } break;
    case 0xa7: if (!o->inverted) { o->inverted = 1; o->dirty = 1; } break;
    default: break;   /* 0x40.. start line, 0xa0/a1 segment remap, 0xc0/c8 scan dir, 0xe3 nop ... */
    }
}

static void
oled_data (struct oled *o, uint8_t b)
{
  o->sent++;
  if (o->col < OLED_W && o->page < 8)
    {
      uint8_t *p = &o->fb[o->page * OLED_W + o->col];
      if (*p != b)
        {
          *p = b;
          o->dirty = 1;
        }
    }
  /* advance */
  if (o->addr_mode == 2)
    o->col = (o->col + 1) & 0x7f;
  else if (o->addr_mode == 0)
    {
      if (o->col++ >= o->col_hi)
        {
          o->col = o->col_lo;
          o->page = o->page >= o->page_hi ? o->page_lo : o->page + 1;
        }
    }
  else
    {
      if (o->page++ >= o->page_hi)
        {
          o->page = o->page_lo;
          o->col = o->col >= o->col_hi ? o->col_lo : o->col + 1;
        }
    }
}

static int
oled_write (i2c_dev_t *d, uint8_t b)
{
  struct oled *o = d->priv;
  if (o->expect_ctrl == 1)
    {
      o->ctrl = b;
      /* Co bit (0x80): a control byte precedes each payload byte; otherwise
         the rest of the transfer is all data or all commands.  */
      o->expect_ctrl = (b & 0x80) ? 2 : 0;
      return 1;
    }
  if (o->ctrl & 0x40)
    oled_data (o, b);
  else
    oled_cmd (o, b);
  if (o->expect_ctrl == 2)
    o->expect_ctrl = 1;
  return 1;
}

static int
oled_pixel (struct oled *o, int x, int y)
{
  int bit = (o->fb[(y / 8) * OLED_W + x] >> (y & 7)) & 1;
  return o->on ? bit ^ o->inverted : 0;
}

/* The window as text, two rows of pixels to a line.  */
static void
oled_ascii (struct oled *o)
{
  static const char *const cell[4] = { " ", "\xe2\x96\x80", "\xe2\x96\x84", "\xe2\x96\x88" };
  int x, y;
  sim_print ("frame %u at %.1f ms%s\n", o->frames, o->sd->cycles / (CCLK_HZ / 1000.0), o->on ? "" : " (off)");
  for (y = o->page_lo * 8; y < o->page_hi * 8 + 8; y += 2)
    {
      sim_print ("|");
      for (x = o->col_lo; x <= o->col_hi; x++)
        sim_print ("%s", cell[oled_pixel (o, x, y) | oled_pixel (o, x, y + 1) << 1]);
      sim_print ("|\n");
    }
}

/* The controller has no window before the firmware has selected one.  */
static struct oled *display;

int
twi_picture (bfsim_t *sd, uint8_t pixel[64][48], int *contrast)
{
  const struct oled *o = display;
  const int there = o->col_hi - o->col_lo == 47 && o->page_lo == 0 && o->page_hi == 7;
  int x, y;
  for (y = 0; y < 64; y++)
    for (x = 0; x < 48; x++)
      pixel[y][x] = there ? oled_pixel (display, o->col_lo + x, y) : 0;
  *contrast = o->contrast;
  return there && o->on;
}

/* End of a transfer to the display.  */
static void
oled_stop (i2c_dev_t *d)
{
  struct oled *o = d->priv;
  bfsim_t *sd = o->sd;
  int p, w = o->col_hi - o->col_lo + 1, h = o->page_hi - o->page_lo + 1;
  if (o->ncmds)
    ev_hex (sd, sd->cycles, "oledcmd", o->cmds, o->ncmds);
  o->ncmds = 0;
  if (!o->dirty && o->sent && sd->ev_i2c)
    ev_line (sd, "drawn");
  if (!o->dirty || w <= 0 || h <= 0)
    return;
  o->dirty = 0;
  o->frames++;
  if (sd->evlog)
    {
      uint8_t win[OLED_W * OLED_H / 8];
      char head[64];
      for (p = 0; p < h; p++)
        memcpy (win + p * w, o->fb + (o->page_lo + p) * OLED_W + o->col_lo, w);
      snprintf (head, sizeof head, "oled %d %d %d %d %d", w, h * 8, o->on, o->inverted, o->contrast);
      ev_hex (sd, sd->cycles, head, win, w * h);
    }
  if (sd->oled_ascii)
    oled_ascii (o);
}

/* ---------------- TWI controller ---------------- */

struct twi
{
  bfsim_t *sd;
  uint32_t clkdiv, ctl, slvctl, slvstat, slvaddr, mstrctl, mstrstat, mstraddr, istat, imsk, fifoctl;
  uint8_t txf[2]; int txn;
  uint8_t rxf[2]; int rxn;
  int dcnt;             /* bytes remaining in the current transfer */
  int busy;
  int ending;           /* the last byte is on the wire */
  int dir;              /* 1 = receive; MSTRCTL.DIR when the transfer started */
  int addressed;        /* device acked address */
  i2c_dev_t *cur;
  i2c_dev_t *devs[16];
  int ndevs;
  ev_t ev;
  struct mux mux;
  uint8_t ev_buf[4096]; /* the bytes of this transfer, for the event log */
  uint32_t ev_n;
};

#define MSTRCTL_MEN   (1u << 0)
#define MSTRCTL_MDIR  (1u << 2)
#define MSTRCTL_STOP  (1u << 4)
#define MSTRCTL_RSTART (1u << 5)
#define MSTRCTL_DCNT(v) (((v) >> 6) & 0xff)
#define MSTRSTAT_MPROG (1u << 0)
#define MSTRSTAT_ANAK  (1u << 2)
#define MSTRSTAT_DNAK  (1u << 3)
#define MSTRSTAT_BUFRDERR (1u << 4)
#define MSTRSTAT_BUFWRERR (1u << 5)
#define MSTRSTAT_BUSBUSY (1u << 8)
#define FIFOCTL_TXILEN (1u << 2)
#define FIFOCTL_RXILEN (1u << 3)
#define ISTAT_MCOMP  (1u << 4)
#define ISTAT_MERR   (1u << 5)
#define ISTAT_TXSERV (1u << 6)
#define ISTAT_RXSERV (1u << 7)

/* Nine bits at the programmed clock: CLKDIV counts periods of the prescaled
   clock, SCLK0 / CTL.PRESCALE.  */
static uint64_t
twi_byte_cycles (struct twi *t)
{
  uint32_t n = (t->clkdiv >> 8 & 0xff) + (t->clkdiv & 0xff), pre = t->ctl & 0x7f;
  return SCLK_TO_CYC (9ULL * (n ? n : 1) * (pre ? pre : 1));
}

/* The FIFO service flags: set when the count changes to one that asks for
   service; only software clears them.  */
static void
twi_set_txn (struct twi *t, int n)
{
  if (n != t->txn && (n == 0 || (n == 1 && !(t->fifoctl & FIFOCTL_TXILEN))))
    t->istat |= ISTAT_TXSERV;
  t->txn = n;
}

static void
twi_set_rxn (struct twi *t, int n)
{
  if (n != t->rxn && (n == 2 || (n == 1 && !(t->fifoctl & FIFOCTL_RXILEN))))
    t->istat |= ISTAT_RXSERV;
  t->rxn = n;
}

static void
twi_update_irq (struct twi *t)
{
  sec_assert (t->sd, SID_TWI0, (t->istat & t->imsk) != 0);
}

static i2c_dev_t *
twi_find (struct twi *t, int addr)
{
  int i;
  for (i = 0; i < t->ndevs; i++)
    if (t->devs[i]->addr == addr && (t->devs[i]->chan < 0 || (t->mux.mask >> t->devs[i]->chan & 1)))
      return t->devs[i];
  return NULL;
}

/* PA00 low resets the mux: no channel selected.  */
void
twi_mux_reset (bfsim_t *sd)
{
  struct twi *t = sd->twi;
  if (t)
    t->mux.mask = 0;
}

static void
twi_log_byte (struct twi *t, uint8_t b)
{
  if (t->ev_n < sizeof t->ev_buf)
    t->ev_buf[t->ev_n++] = b;
}

/* "i2c <mux mask> <address> w|r[!] <bytes>": ! = not acknowledged */
static void
twi_log (struct twi *t, int err)
{
  char head[40];
  int addr = t->mstraddr & 0x7f;
  if (!t->sd->evlog || !t->sd->ev_i2c || (addr == 0x3c && !err))
    return;
  snprintf (head, sizeof head, "i2c %02x %02x %c%s", t->mux.mask, addr, t->dir ? 'r' : 'w',
            err ? "!" : "");
  ev_hex (t->sd, t->sd->cycles, head, t->ev_buf, t->ev_n);
}

static void
twi_finish (struct twi *t, int err)
{
  twi_log (t, err);
  t->mstrctl &= ~MSTRCTL_MEN;
  t->mstrstat &= ~(MSTRSTAT_MPROG | MSTRSTAT_BUSBUSY);
  t->istat |= ISTAT_MCOMP | (err ? ISTAT_MERR : 0);
  t->busy = 0;
  if (t->cur && !(t->mstrctl & MSTRCTL_RSTART))
    {
      if (t->cur->stop)
        t->cur->stop (t->cur);
    }
  if (t->sd->trace_i2c)
    sim_log (t->sd, "TWI: transfer complete%s (mstrstat %03x)", err ? " with error" : "", t->mstrstat);
  twi_update_irq (t);
}

/* Advance the master transfer by one byte.  */
static void
twi_step (bfsim_t *sd, void *arg)
{
  struct twi *t = arg;
  if (!t->busy)
    return;
  if (t->ending)
    {
      twi_finish (t, 0);
      return;
    }
  if (!t->addressed)
    {
      t->cur = twi_find (t, t->mstraddr & 0x7f);
      if (!t->cur)
        {
          if (sd->trace_i2c)
            sim_log (sd, "TWI: address %02x NAK", t->mstraddr & 0x7f);
          t->mstrstat |= MSTRSTAT_ANAK;
          twi_finish (t, 1);
          return;
        }
      t->addressed = 1;
      if (t->cur->start)
        t->cur->start (t->cur, t->dir);
      if (t->dcnt == 0)
        {
          twi_finish (t, 0);
          return;
        }
      if (t->dir)
        {
          sched_in (sd, &t->ev, twi_byte_cycles (t));
          return;                 /* the first byte is still to come */
        }
    }
  if (t->dir)
    {
      if (t->rxn == 2)
        return;                   /* the clock is stretched until the core reads */
      t->rxf[t->rxn] = t->cur->read ? t->cur->read (t->cur) : 0xff;
      twi_log_byte (t, t->rxf[t->rxn]);
      twi_set_rxn (t, t->rxn + 1);
    }
  else
    {
      uint8_t b;
      if (t->txn == 0)
        {
          if (t->dcnt == 0)       /* STOP in unlimited-count mode */
            twi_finish (t, 0);
          return;                 /* the clock is stretched until the core writes */
        }
      b = t->txf[0];
      t->txf[0] = t->txf[1];
      twi_set_txn (t, t->txn - 1);
      twi_log_byte (t, b);
      if (t->cur->write && !t->cur->write (t->cur, b))
        {
          t->mstrstat |= MSTRSTAT_DNAK;
          twi_finish (t, 1);
          return;
        }
    }
  if (t->dcnt != 0xff)
    t->dcnt--;
  t->ending = t->dcnt == 0;
  twi_update_irq (t);
  sched_in (sd, &t->ev, twi_byte_cycles (t) / (t->ending && t->dir ? 4 : 1));
}

static void
twi_kick (struct twi *t)
{
  if (t->busy && !t->ev.armed)
    sched_in (t->sd, &t->ev, twi_byte_cycles (t));
}

static uint32_t
twi_read (bfdev_t *d, uint32_t off, int sz)
{
  struct twi *t = d->priv;
  (void)sz;
  switch (off)
    {
    case 0x00: return t->clkdiv;
    case 0x04: return t->ctl;
    case 0x08: return t->slvctl;
    case 0x0c: return t->slvstat;
    case 0x10: return t->slvaddr;
    case 0x14: return t->mstrctl;
    case 0x18: return t->mstrstat;
    case 0x1c: return t->mstraddr;
    case 0x20: return t->istat;
    case 0x24: return t->imsk;
    case 0x28: return t->fifoctl;
    case 0x2c: return (t->txn == 0 ? 0 : t->txn == 1 ? 1 : 3) | ((t->rxn == 0 ? 0 : t->rxn == 1 ? 1 : 3) << 2);
    case 0x88:
      {
        uint8_t b = 0;
        if (t->rxn)
          {
            b = t->rxf[0];
            t->rxf[0] = t->rxf[1];
            twi_set_rxn (t, t->rxn - 1);
          }
        twi_update_irq (t);
        twi_kick (t);
        return b;
      }
    case 0x8c:
      {
        uint16_t w = 0;
        if (t->rxn >= 1) w = t->rxf[0];
        if (t->rxn >= 2) w |= (uint16_t)t->rxf[1] << 8;
        t->rxn = 0;
        twi_kick (t);
        return w;
      }
    }
  return 0;
}

static void
twi_write (bfdev_t *d, uint32_t off, uint32_t val, int sz)
{
  struct twi *t = d->priv;
  (void)sz;
  switch (off)
    {
    case 0x00: t->clkdiv = val; break;
    case 0x04: t->ctl = val; break;
    case 0x08: t->slvctl = val; break;
    case 0x0c: t->slvstat &= ~val; break;
    case 0x10: t->slvaddr = val; break;
    case 0x14:
      {
        int was = t->mstrctl & MSTRCTL_MEN;
        t->mstrctl = val;
        if ((val & MSTRCTL_MEN) && !was && (t->ctl & 0x80))
          {
            t->dcnt = MSTRCTL_DCNT (val);
            t->busy = 1;
            t->addressed = 0;
            t->ending = 0;
            t->dir = (val & MSTRCTL_MDIR) != 0;
            t->ev_n = 0;
            t->mstrstat = (t->mstrstat & ~(MSTRSTAT_ANAK | MSTRSTAT_DNAK)) | MSTRSTAT_MPROG | MSTRSTAT_BUSBUSY;
            if (d->sd->trace_i2c)
              sim_log (d->sd, "TWI: start %s addr %02x dcnt %d%s%s", (val & MSTRCTL_MDIR) ? "read" : "write",
                       t->mstraddr & 0x7f, t->dcnt, (val & MSTRCTL_RSTART) ? " rstart" : "",
                       (val & MSTRCTL_STOP) ? " stop" : "");
            sched_in (d->sd, &t->ev, twi_byte_cycles (t));
          }
        else if (!(val & MSTRCTL_MEN) && was && t->busy)
          {
            /* aborted */
            twi_finish (t, 0);
          }
        else if ((val & MSTRCTL_STOP) && t->busy && t->dcnt == 0xff)
          {
            /* finish after any byte still queued */
            t->dcnt = t->txn;
            t->ending = t->dcnt == 0 && t->ev.armed;
            if (!t->ev.armed)
              sched_in (d->sd, &t->ev, twi_byte_cycles (t));
          }
        break;
      }
    case 0x18: t->mstrstat &= ~(val & 0x3e); break;     /* W1C */
    case 0x1c: t->mstraddr = val; break;
    case 0x20:
      t->istat &= ~val;
      twi_update_irq (t);
      break;
    case 0x24: t->imsk = val; twi_update_irq (t); break;
    case 0x28:
      t->fifoctl = val;
      if (val & 1) t->txn = 0;
      if (val & 2) t->rxn = 0;
      break;
    case 0x80:
      if (t->txn < 2)
        {
          t->txf[t->txn] = val & 0xff;
          twi_set_txn (t, t->txn + 1);
        }
      twi_update_irq (t);
      twi_kick (t);
      break;
    case 0x84:
      t->txf[0] = val & 0xff;
      t->txf[1] = (val >> 8) & 0xff;
      t->txn = 2;
      twi_kick (t);
      break;
    }
}

static void
twi_add (struct twi *t, int chan, i2c_dev_t *d)
{
  d->chan = chan;
  if (t->ndevs < 16)
    t->devs[t->ndevs++] = d;
}

void
twi_init (bfsim_t *sd)
{
  struct twi *t = calloc (1, sizeof *t);
  i2c_dev_t *d;
  t->sd = sd;
  t->ev.fn = twi_step;
  t->ev.arg = t;
  t->ev.name = "twi";
  sd->twi = t;
  sim_keep (t, sizeof *t, KEEP_RESET);
  dev_add (sd, "TWI0", 0x2004A000, 0x1000, twi_read, twi_write, t);

  d = calloc (1, sizeof *d);
  d->name = "mux"; d->addr = 0x70; d->write = mux_write; d->read = mux_read;
  d->priv = &t->mux; d->sd = sd;
  twi_add (t, -1, d);

  {
    struct oled *o = calloc (1, sizeof *o);
    o->sd = sd;
    o->col_hi = 127; o->page_hi = 7;
    o->addr_mode = 2;
    display = o;
    sim_keep (o, sizeof *o, KEEP_POWER);
    d = calloc (1, sizeof *d);
    d->name = "oled"; d->addr = 0x3C; d->start = oled_start; d->write = oled_write; d->stop = oled_stop;
    d->priv = o; d->sd = sd;
    twi_add (t, 5, d);
  }

  twi_add (t, 6, led_driver[0] = regfile_new (sd, "led34", 0x34, 1, 0, 1, 256));
  twi_add (t, 6, led_driver[1] = regfile_new (sd, "led37", 0x37, 1, 0, 1, 256));
  /* 18 characters at register 5; the number is made up.  */
  d = regfile_new (sd, "serial", 0x50, 1, 0, 1, 256);
  memset (regfile_byte (d, 0), 0xff, 256);
  memcpy (regfile_byte (d, 5), "BENCH-MEMORY-00001", 18);
  twi_add (t, 6, d);
  twi_add (t, 1, regfile_new (sd, "adc4c", 0x4c, 1, 0, 1, 256));
  twi_add (t, 1, regfile_new (sd, "adc4d", 0x4d, 1, 0, 1, 256));
  twi_add (t, 1, regfile_new (sd, "adc4e", 0x4e, 1, 0, 1, 256));
  /* CS47L35: 32-bit register addresses, 16-bit data.  */
  d = codec = regfile_new (sd, "cs47l35", 0x1A, 4, 0, 2, 0x8000);
  ((struct regfile *)d->priv)->mask = 0xffff;
  ((struct regfile *)d->priv)->on_write = codec_write;
  regfile_byte (d, 0)[-1] = 0x63;      /* its id */
  regfile_byte (d, 0)[0] = 0x60;
  twi_add (t, 7, d);
  mic_ev.fn = mic_detected;
  mic_ev.name = "mic-detect";
  sim_keep (&mic_ev, sizeof mic_ev, KEEP_POWER);
  /* CS43131: 24-bit register addresses, a control byte, 8-bit data.  */
  twi_add (t, 7, regfile_new (sd, "cs43131a", 0x30, 3, 1, 1, 0x100000));
  dac_aux = d = regfile_new (sd, "cs43131b", 0x33, 3, 1, 1, 0x100000);
  ((struct regfile *)d->priv)->on_read = dac_aux_read;
  twi_add (t, 7, d);
  twi_add (t, -1, auth_new (sd));
}
