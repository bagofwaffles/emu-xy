/* USB0 (0x200D0000): the dual-role controller, after the BF70x hardware
   reference, chapter 28.  As a peripheral the other end of the cable is
   usb_host.c, which calls the usb_token_* functions here; as a host it is
   the device of usb_device.c, which this file sends its tokens to.

   Modelled: endpoint 0 with its stages, 11 endpoints each way with single
   and double buffers, bulk, interrupt and isochronous (high bandwidth too),
   the eight DMA channels in both modes, reset, suspend, session; as a host
   the data toggles, the intervals, time-outs and the hub that a slower
   device is behind.  Not modelled: the data toggle as a peripheral, PING,
   test modes, the split of the FIFO memory (sizes and addresses are kept,
   not checked).  */
#include "usb.h"

enum { EPS = 12, CHANNELS = 8, FIFO_MAX = 3072 };

enum
{
  R_FADDR = 0x00, R_POWER = 0x01, R_INTRTX = 0x02, R_INTRRX = 0x04, R_INTRTXE = 0x06, R_INTRRXE = 0x08,
  R_IRQ = 0x0a, R_IEN = 0x0b, R_FRAME = 0x0c, R_INDEX = 0x0e, R_WINDOW = 0x10, R_FIFO = 0x20,
  R_DEV_CTL = 0x60, R_TXFIFOSZ = 0x62, R_RXFIFOSZ = 0x63, R_TXFIFOADDR = 0x64, R_RXFIFOADDR = 0x66,
  R_FUNCTION = 0x80, R_EPINFO = 0x78, R_RAMINFO = 0x79, R_LINKINFO = 0x7a, R_SOFT_RST = 0x7f, R_EP = 0x100, R_DMA_IRQ = 0x200,
  R_DMA = 0x204, R_PHY_CTL = 0x394, R_END = 0x400
};

/* within an endpoint's 16 registers */
enum { E_TXMAXP = 0, E_TXCSR = 2, E_RXMAXP = 4, E_RXCSR = 6, E_RXCNT = 8, E_TXTYPE = 10, E_TXINTERVAL = 11,
       E_RXTYPE = 12, E_RXINTERVAL = 13, E_CFGDATA = 15 };

enum { POWER_SUSPEND = 0x02, POWER_RESUME = 0x04, POWER_HSMODE = 0x10, POWER_HSEN = 0x20, POWER_SOFTCONN = 0x40 };
enum { POWER_RESET = 0x08 };
enum { IRQ_SUSPEND = 0x01, IRQ_RESUME = 0x02, IRQ_RESET = 0x04, IRQ_SOF = 0x08, IRQ_CON = 0x10, IRQ_DISCON = 0x20,
       IRQ_VBUSERR = 0x80 };
enum { DEV_SESSION = 0x01, DEV_HOSTMODE = 0x04, DEV_VBUS = 0x18, DEV_FSDEV = 0x40 };

enum
{
  C0_RXPKTRDY = 0x001, C0_TXPKTRDY = 0x002, C0_SENTSTALL = 0x004, C0_DATAEND = 0x008, C0_SETUPEND = 0x010,
  C0_SENDSTALL = 0x020, C0_SPKTRDY = 0x040, C0_SSETUPEND = 0x080, C0_FLUSHFIFO = 0x100
};
enum
{
  T_TXPKTRDY = 0x0001, T_NEFIFO = 0x0002, T_URUNERR = 0x0004, T_FLUSHFIFO = 0x0008, T_SENDSTALL = 0x0010,
  T_SENTSTALL = 0x0020, T_CLRTOGGLE = 0x0040, T_INCOMPTX = 0x0080, T_DMAREQMODE = 0x0400, T_DMAREQEN = 0x1000,
  T_ISO = 0x4000, T_AUTOSET = 0x8000
};
enum
{
  X_RXPKTRDY = 0x0001, X_FIFOFULL = 0x0002, X_ORUNERR = 0x0004, X_FLUSHFIFO = 0x0010, X_SENDSTALL = 0x0020,
  X_SENTSTALL = 0x0040, X_CLRTOGGLE = 0x0080, X_DMAREQMODE = 0x0800, X_DMAREQEN = 0x2000, X_ISO = 0x4000,
  X_AUTOCLR = 0x8000
};
/* the same registers' other meanings as a host */
enum
{
  H0_RXPKTRDY = 0x001, H0_TXPKTRDY = 0x002, H0_RXSTALL = 0x004, H0_SETUPPKT = 0x008, H0_TOERR = 0x010,
  H0_REQPKT = 0x020, H0_STATUSPKT = 0x040, H0_NAKTO = 0x080, H0_FLUSHFIFO = 0x100, H0_TOGGLE = 0x200,
  H0_TOGGLE_WR = 0x400, H0_DISPING = 0x800
};
enum { HT_TOERR = 0x04, HT_RXSTALL = 0x20, HT_CLRTOGGLE = 0x40, HT_NAKTO = 0x80, HT_TOGGLE = 0x100, HT_TOGGLE_WR = 0x200 };
enum
{
  HR_TOERR = 0x04, HR_NAKTO = 0x08, HR_REQPKT = 0x20, HR_RXSTALL = 0x40, HR_CLRTOGGLE = 0x80, HR_TOGGLE = 0x200,
  HR_TOGGLE_WR = 0x400, HR_AUTOREQ = 0x4000
};
enum { TYPE_CONTROL, TYPE_ISO, TYPE_BULK, TYPE_INTERRUPT };

enum { DMA_EN = 0x01, DMA_TX = 0x02, DMA_MODE1 = 0x04, DMA_IE = 0x08, DMA_ERR = 0x100 };

enum { DPB = 0x10 };            /* double buffered, in the FIFO size registers */

struct packet { uint8_t data[FIFO_MAX]; int len, at; };

/* One direction of an endpoint: up to two packets.  Going out, "load" is the
   one that the processor fills; coming in, queue[0] is the one it reads.  */
struct pipe
{
  struct packet queue[2], load;
  int n;
  uint16_t csr;                 /* the bits that are kept */
  uint8_t size;
  uint16_t address;
};

struct channel { uint32_t ctl, addr, cnt; ev_t ev; struct usb *u; };

/* As a host: an endpoint's transactions, one direction (both of endpoint 0).  */
struct turn
{
  struct usb *u;
  int ep, tx;
  ev_t ev;
  int toggle;                   /* of the next packet */
  int silent;                   /* tokens without an answer, one after another */
  int waits;                    /* the device was busy: until something changes there */
  uint64_t since;               /* when it was busy first */
  uint64_t due;                 /* the next interval of a periodic endpoint */
};

struct usb
{
  bfsim_t *sd;
  uint8_t r[R_END];             /* what has no behaviour of its own */
  uint16_t intrtx, intrrx;
  uint8_t irq, dma_irq;
  /* endpoint 0 */
  uint16_t csr0;
  uint8_t fifo0[64];
  int len0, at0;                /* the packet that came in, or the bytes loaded */
  int in0, status0;             /* the data stage goes to the host; only the status stage is left */
  int busy0;                    /* between a SETUP and the end of the status stage */
  struct pipe tx[EPS], rx[EPS];
  struct channel dma[CHANNELS];
  uint32_t last_frame;
  ev_t sof;
  /* as a host */
  struct turn turn[2][EPS];     /* [tx][endpoint] */
  uint64_t free;                /* the bus carries something until then */
  ev_t notice;                  /* a device was found */
};

/* Outlives a reset of the chip.  The cable leads to a computer, the port to a
   device; "found" is what the controller knows of that.  */
static struct { int cable; int bus; int high; int port; int found; } wire;
static struct usb *the_usb;

static uint16_t
get16 (const struct usb *u, uint32_t off)
{
  return (uint16_t)(u->r[off] | u->r[off + 1] << 8);
}

static uint16_t
ep_reg (const struct usb *u, int ep, int which)
{
  return get16 (u, R_EP + 16 * ep + which);
}

/* A session without a computer makes the controller the host.  */
static int
is_host (const struct usb *u)
{
  return !wire.cable && (u->r[R_DEV_CTL] & DEV_SESSION);
}

static void turns_go (struct usb *u);

/* The other end may find something new.  */
static void
changed (struct usb *u)
{
  if (is_host (u))
    turns_go (u);
  else
    usb_host_changed (u->sd);
}

/* ---- interrupts ---- */

static void
lines (struct usb *u)
{
  int stat = (u->intrtx & get16 (u, R_INTRTXE)) || (u->intrrx & get16 (u, R_INTRRXE)) || (u->irq & u->r[R_IEN]);
  sec_assert (u->sd, SID_USB0_STAT, stat);
  sec_assert (u->sd, SID_USB0_DATA, u->dma_irq != 0);
}

static void
raise_tx (struct usb *u, int ep)
{
  /* DMA request mode 1 takes the endpoint's own interrupt away */
  if (ep && (u->tx[ep].csr & (T_DMAREQEN | T_DMAREQMODE)) == (T_DMAREQEN | T_DMAREQMODE))
    return;
  u->intrtx |= 1u << ep;
  lines (u);
}

static int
max_packet (const struct usb *u, int ep, int tx)
{
  return ep_reg (u, ep, tx ? E_TXMAXP : E_RXMAXP) & 0x7ff;
}

/* Bytes that make a full packet, all pieces of a high-bandwidth one.  */
static int
full_packet (const struct usb *u, int ep, int tx)
{
  return max_packet (u, ep, tx) * ((ep_reg (u, ep, tx ? E_TXMAXP : E_RXMAXP) >> 11 & 3) + 1);
}

static void
raise_rx (struct usb *u, int ep)
{
  uint16_t csr = u->rx[ep].csr;
  if ((csr & X_DMAREQEN) && !((csr & X_DMAREQMODE) && u->rx[ep].queue[0].len < full_packet (u, ep, 0)))
    return;
  u->intrrx |= 1u << ep;
  lines (u);
}

static void
raise_bus (struct usb *u, int bits)
{
  u->irq |= bits;
  lines (u);
}

/* ---- the frame number ---- */

static uint32_t
frame_now (const struct usb *u)
{
  return wire.bus ? (uint32_t)(u->sd->cycles / MS (1)) & 0x7ff : u->last_frame;
}

/* The frames go on while nobody asks for their interrupt.  */
static uint64_t
to_next_frame (const bfsim_t *sd)
{
  const uint64_t frame = wire.high ? US (125) : MS (1);
  return frame - sd->cycles % frame;
}

static void
sof_tick (bfsim_t *sd, void *arg)
{
  struct usb *u = arg;
  if (!(u->r[R_IEN] & IRQ_SOF) || !wire.bus)
    return;
  raise_bus (u, IRQ_SOF);
  sched_in (sd, &u->sof, to_next_frame (sd));
}

static void
sof_check (struct usb *u)
{
  if ((u->r[R_IEN] & IRQ_SOF) && wire.bus && !u->sof.armed)
    sched_in (u->sd, &u->sof, to_next_frame (u->sd));
}

/* ---- packets ---- */

static int
depth (const struct pipe *p)
{
  return p->size & DPB ? 2 : 1;
}

static void
drop_first (struct pipe *p)
{
  if (p->n > 1)
    p->queue[0] = p->queue[1];
  if (p->n)
    p->n--;
}

static void dma_kick (struct usb *u, int ep);

/* The processor, or DMA, has finished loading a packet.  */
static void
tx_ready (struct usb *u, int ep)
{
  struct pipe *p = &u->tx[ep];
  if (p->csr & T_TXPKTRDY)
    return;
  p->queue[p->n++] = p->load;
  p->load.len = 0;
  if (p->n < depth (p))
    raise_tx (u, ep);           /* there is room for another one at once */
  else
    p->csr |= T_TXPKTRDY;
  changed (u);
}

static void
tx_gone (struct usb *u, int ep)
{
  struct pipe *p = &u->tx[ep];
  drop_first (p);
  p->csr &= ~T_TXPKTRDY;
  raise_tx (u, ep);
  dma_kick (u, ep);
}

static void
rx_free (struct usb *u, int ep)
{
  struct pipe *p = &u->rx[ep];
  if (!p->n)
    return;
  drop_first (p);
  if (p->n)
    raise_rx (u, ep);
  if (is_host (u) && (p->csr & HR_AUTOREQ))
    p->csr |= HR_REQPKT;
  changed (u);
  dma_kick (u, ep);
}

/* ---- the FIFO registers ---- */

static uint8_t
fifo_pop (struct usb *u, int ep)
{
  struct packet *q;
  if (!ep)
    return u->at0 < u->len0 ? u->fifo0[u->at0++] : 0;
  if (ep >= EPS || !u->rx[ep].n)
    return 0;
  q = &u->rx[ep].queue[0];
  if (q->at >= q->len)
    return 0;
  return q->data[q->at++];
}

static void
fifo_push (struct usb *u, int ep, uint8_t b)
{
  struct packet *q;
  if (!ep)
    {
      if (u->len0 < 64)
        u->fifo0[u->len0++] = b;
      return;
    }
  if (ep >= EPS)
    return;
  q = &u->tx[ep].load;
  if (q->len < FIFO_MAX)
    q->data[q->len++] = b;
}

/* After a FIFO access: whether a full packet moves by itself.  */
static void
fifo_moved (struct usb *u, int ep, int written)
{
  if (!ep || ep >= EPS)
    return;
  if (written)
    {
      if ((u->tx[ep].csr & T_AUTOSET) && u->tx[ep].load.len >= full_packet (u, ep, 1))
        tx_ready (u, ep);
    }
  else if ((u->rx[ep].csr & X_AUTOCLR) && u->rx[ep].n && u->rx[ep].queue[0].len == full_packet (u, ep, 0)
           && u->rx[ep].queue[0].at >= u->rx[ep].queue[0].len)
    rx_free (u, ep);
}

/* ---- DMA ---- */

static int
dma_ep (const struct channel *c)
{
  return c->ctl >> 4 & 0xf;
}

/* The bytes that a channel can move now, 0 for none, -1 for an empty end.  */
static int
dma_ready (struct usb *u, const struct channel *c)
{
  int ep = dma_ep (c), full;
  if (!(c->ctl & DMA_EN) || ep >= EPS || !ep)
    return 0;
  if (!c->cnt)
    return -1;
  if (c->ctl & DMA_TX)
    {
      struct pipe *p = &u->tx[ep];
      if (p->csr & T_TXPKTRDY)
        return 0;
      full = full_packet (u, ep, 1);
      if (!(c->ctl & DMA_MODE1))
        return (int)(c->cnt < FIFO_MAX ? c->cnt : FIFO_MAX);
      return (int)c->cnt < full ? (int)c->cnt : full;
    }
  if (!u->rx[ep].n)
    return 0;
  full = u->rx[ep].queue[0].len - u->rx[ep].queue[0].at;
  if ((c->ctl & DMA_MODE1) && full < full_packet (u, ep, 0))
    return 0;                   /* a short packet is for the processor */
  if (!full)
    return -1;
  return (int)c->cnt < full ? (int)c->cnt : full;
}

static void
dma_start (struct usb *u, struct channel *c)
{
  int n = dma_ready (u, c);
  if (n && !c->ev.armed)
    sched_in (u->sd, &c->ev, NS (200 + (n > 0 ? n * 5 : 0)));    /* 200 MB/s */
}

static void
dma_kick (struct usb *u, int ep)
{
  int i;
  for (i = 0; i < CHANNELS; i++)
    if ((u->dma[i].ctl & DMA_EN) && dma_ep (&u->dma[i]) == ep)
      dma_start (u, &u->dma[i]);
}

static void
dma_step (bfsim_t *sd, void *arg)
{
  struct channel *c = arg;
  struct usb *u = c->u;
  int n = dma_ready (u, c), ep = dma_ep (c), tx = (c->ctl & DMA_TX) != 0, i;
  if (!n)
    return;
  for (i = 0; i < n; i++)
    if (tx)
      fifo_push (u, ep, (uint8_t)bus_read (sd, c->addr + i, 1));
    else
      {
        uint8_t b = fifo_pop (u, ep);
        bus_write_block (sd, c->addr + i, &b, 1);
      }
  if (n > 0)
    {
      c->addr += n;
      c->cnt -= n;
      fifo_moved (u, ep, tx);
    }
  if (c->cnt && n > 0 && (c->ctl & DMA_MODE1))
    {
      dma_start (u, c);
      return;
    }
  c->ctl &= ~DMA_EN;
  if (c->ctl & DMA_IE)
    {
      u->dma_irq |= 1u << (c - u->dma);
      lines (u);
    }
}

/* ---- the control and status registers ---- */

static uint16_t
csr0_read (const struct usb *u)
{
  return is_host (u) ? u->csr0 | (u->turn[1][0].toggle ? H0_TOGGLE : 0) : u->csr0;
}

static void
csr0_write_host (struct usb *u, uint16_t v)
{
  const uint16_t zero_clears = H0_RXSTALL | H0_TOERR | H0_NAKTO, plain = H0_SETUPPKT | H0_REQPKT | H0_STATUSPKT | H0_DISPING;
  struct turn *t = &u->turn[1][0];
  if (v & H0_FLUSHFIFO)
    {
      u->csr0 &= ~(H0_RXPKTRDY | H0_TXPKTRDY);
      u->len0 = u->at0 = 0;
    }
  if (v & H0_TOGGLE_WR)
    t->toggle = (v & H0_TOGGLE) != 0;
  if (!(v & H0_RXPKTRDY) && (u->csr0 & H0_RXPKTRDY))
    {
      u->csr0 &= ~H0_RXPKTRDY;
      u->len0 = u->at0 = 0;
    }
  u->csr0 &= ~(zero_clears & ~v);
  u->csr0 = (u->csr0 & ~plain) | (v & plain);
  if (v & H0_TXPKTRDY)
    u->csr0 |= H0_TXPKTRDY;
  t->waits = 0;
  t->since = 0;
  changed (u);
}

static void
csr0_write (struct usb *u, uint16_t v)
{
  if (is_host (u))
    {
      csr0_write_host (u, v);
      return;
    }
  if (v & C0_FLUSHFIFO)
    {
      u->csr0 &= ~(C0_RXPKTRDY | C0_TXPKTRDY);
      u->len0 = u->at0 = 0;
    }
  if (v & C0_SSETUPEND)
    u->csr0 &= ~C0_SETUPEND;
  if (!(v & C0_SENTSTALL))
    u->csr0 &= ~C0_SENTSTALL;
  if ((v & C0_SPKTRDY) && (u->csr0 & C0_RXPKTRDY))
    {
      u->csr0 &= ~C0_RXPKTRDY;
      u->len0 = u->at0 = 0;
    }
  if (v & C0_SENDSTALL)
    u->csr0 |= C0_SENDSTALL;
  if (v & C0_TXPKTRDY)
    u->csr0 |= C0_TXPKTRDY;
  if (v & C0_DATAEND)
    u->csr0 |= C0_DATAEND;
  changed (u);
}

static uint16_t
txcsr_read (const struct usb *u, int ep)
{
  return u->tx[ep].csr | (u->tx[ep].n ? T_NEFIFO : 0) | (is_host (u) && u->turn[1][ep].toggle ? HT_TOGGLE : 0);
}

/* What a write to a host's endpoint does to its transactions.  */
static void
turn_written (struct turn *t, uint16_t v, uint16_t clear, uint16_t write, uint16_t toggle)
{
  if (v & clear)
    t->toggle = 0;
  if (v & write)
    t->toggle = (v & toggle) != 0;
  t->waits = 0;
  t->since = 0;
}

/* The bits outside of mask were not written.  */
static void
txcsr_write (struct usb *u, int ep, uint16_t v, uint16_t mask)
{
  const uint16_t zero_clears = T_URUNERR | T_SENTSTALL | T_INCOMPTX;
  const uint16_t plain = T_SENDSTALL | T_DMAREQMODE | T_DMAREQEN | T_ISO | T_AUTOSET | 0x0800;
  struct pipe *p = &u->tx[ep];
  if (is_host (u))
    turn_written (&u->turn[1][ep], v & mask, HT_CLRTOGGLE, HT_TOGGLE_WR, HT_TOGGLE);
  p->csr &= ~(zero_clears & mask & ~v);
  p->csr = (p->csr & ~(plain & mask)) | (v & plain & mask);
  if (v & mask & T_FLUSHFIFO)
    {
      p->load.len = 0;
      if (p->n)
        p->n--;                 /* the last one loaded */
      p->csr &= ~T_TXPKTRDY;
    }
  else if (v & mask & T_TXPKTRDY)
    tx_ready (u, ep);
  dma_kick (u, ep);
  changed (u);
}

static uint16_t
rxcsr_read (const struct usb *u, int ep)
{
  const struct pipe *p = &u->rx[ep];
  return p->csr | (p->n ? X_RXPKTRDY : 0) | (p->n >= depth (p) ? X_FIFOFULL : 0)
         | (is_host (u) && u->turn[0][ep].toggle ? HR_TOGGLE : 0);
}

static void
rxcsr_write (struct usb *u, int ep, uint16_t v, uint16_t mask)
{
  const uint16_t zero_clears = X_ORUNERR | X_SENTSTALL | (is_host (u) ? HR_NAKTO : 0);
  const uint16_t plain = X_SENDSTALL | X_DMAREQMODE | 0x1000 | X_DMAREQEN | X_ISO | X_AUTOCLR;
  struct pipe *p = &u->rx[ep];
  if (is_host (u))
    turn_written (&u->turn[0][ep], v & mask, HR_CLRTOGGLE, HR_TOGGLE_WR, HR_TOGGLE);
  p->csr &= ~(zero_clears & mask & ~v);
  p->csr = (p->csr & ~(plain & mask)) | (v & plain & mask);
  if ((v & mask & X_FLUSHFIFO) || (!(v & X_RXPKTRDY) && (mask & X_RXPKTRDY)))
    rx_free (u, ep);
  dma_kick (u, ep);
  changed (u);
}

static uint16_t
ep_count (const struct usb *u, int ep)
{
  if (!ep)
    return u->csr0 & C0_RXPKTRDY ? (uint16_t)(u->len0 - u->at0) : 0;     /* the same bit in both roles */
  return u->rx[ep].n ? (uint16_t)(u->rx[ep].queue[0].len - u->rx[ep].queue[0].at) : 0;
}

/* ---- resets ---- */

static void
endpoints_reset (struct usb *u)
{
  int i;
  for (i = 0; i < EPS; i++)
    {
      u->tx[i].n = u->rx[i].n = u->tx[i].load.len = 0;
      u->tx[i].csr = u->rx[i].csr = 0;
    }
  u->csr0 = 0;
  u->len0 = u->at0 = u->in0 = u->status0 = u->busy0 = 0;
}

static void
registers_reset (struct usb *u)
{
  uint8_t phy = u->r[R_PHY_CTL];
  int i;
  memset (u->r, 0, sizeof u->r);
  u->r[R_PHY_CTL] = phy;
  u->r[R_POWER] = POWER_HSEN;
  u->r[R_INTRTXE] = 0xff;
  u->r[R_INTRTXE + 1] = 0x0f;
  u->r[R_INTRRXE] = 0xfe;
  u->r[R_INTRRXE + 1] = 0x0f;
  u->r[R_EPINFO] = 0xcc;
  u->r[R_RAMINFO] = 0x8c;
  u->r[R_LINKINFO] = 0x5c;
  u->r[0x7b] = 0x3c;
  u->r[0x7c] = 0x80;
  u->r[0x7d] = 0x77;
  u->r[0x7e] = 0x72;
  endpoints_reset (u);
  for (i = 0; i < EPS; i++)
    u->tx[i].size = u->rx[i].size = 0;
  u->intrtx = u->intrrx = 0;
  u->irq = u->dma_irq = 0;
}

/* ---- the registers, a byte or a half word at a time ---- */

/* The indexed window shows the registers of the endpoint that INDEX names.  */
static uint32_t
flat (const struct usb *u, uint32_t off)
{
  if (off >= R_WINDOW && off < R_WINDOW + 16)
    return u->r[R_INDEX] < EPS ? R_EP + 16u * u->r[R_INDEX] + off - R_WINDOW : R_END;
  return off;
}

static uint8_t
read_byte (struct usb *u, uint32_t off)
{
  int ep = u->r[R_INDEX], shift = off & 1 ? 8 : 0;
  uint32_t v;
  off = flat (u, off);
  if (off >= R_END)
    return 0;
  if (off >= R_EP && off < R_EP + 16 * EPS)
    {
      ep = (off - R_EP) / 16;
      switch ((off & 15) & ~1u)
        {
        case E_TXCSR:
          return (uint8_t)((ep ? txcsr_read (u, ep) : csr0_read (u)) >> shift);
        case E_RXCSR:
          return ep ? (uint8_t)(rxcsr_read (u, ep) >> shift) : 0;
        case E_RXCNT:
          return (uint8_t)(ep_count (u, ep) >> shift);
        }
      if (off == R_EP + E_CFGDATA)
        return 0x1e;
      return u->r[off];
    }
  if (off >= R_DMA && off < R_DMA + 16 * CHANNELS - 4)
    {
      const struct channel *c = &u->dma[(off - R_DMA) / 16];
      v = (off - R_DMA) % 16 < 4 ? c->ctl : (off - R_DMA) % 16 < 8 ? c->addr : (off - R_DMA) % 16 < 12 ? c->cnt : 0;
      return (uint8_t)(v >> 8 * (off & 3));
    }
  switch (off)
    {
    case R_INTRTX: case R_INTRTX + 1:
      v = u->intrtx >> shift & 0xff;
      u->intrtx &= shift ? 0x00ff : 0xff00;
      lines (u);
      return (uint8_t)v;
    case R_INTRRX: case R_INTRRX + 1:
      v = u->intrrx >> shift & 0xff;
      u->intrrx &= shift ? 0x00ff : 0xff00;
      lines (u);
      return (uint8_t)v;
    case R_IRQ:
      v = u->irq;
      if (frame_now (u) != u->last_frame)
        v |= IRQ_SOF;
      u->last_frame = frame_now (u);
      u->irq = 0;
      u->r[R_POWER] &= ~POWER_SUSPEND;
      lines (u);
      return (uint8_t)v;
    case R_DMA_IRQ:
      v = u->dma_irq;
      u->dma_irq = 0;
      lines (u);
      return (uint8_t)v;
    case R_FRAME: case R_FRAME + 1:
      return (uint8_t)(frame_now (u) >> shift);
    case R_DEV_CTL:
      if (is_host (u))
        return DEV_SESSION | DEV_HOSTMODE | DEV_VBUS | (wire.found ? DEV_FSDEV : 0) | (u->r[off] & 0x02);
      return wire.cable ? 0x80 | DEV_VBUS | DEV_SESSION : u->r[off] & 0x02;
    case R_TXFIFOSZ:
      return ep < EPS ? u->tx[ep].size : 0;
    case R_RXFIFOSZ:
      return ep < EPS ? u->rx[ep].size : 0;
    case R_TXFIFOADDR: case R_TXFIFOADDR + 1:
      return ep < EPS ? (uint8_t)(u->tx[ep].address >> shift) : 0;
    case R_RXFIFOADDR: case R_RXFIFOADDR + 1:
      return ep < EPS ? (uint8_t)(u->rx[ep].address >> shift) : 0;
    }
  return u->r[off];
}

static void session_changed (struct usb *u);
static void host_power (struct usb *u, uint8_t v);

static void
put_byte (uint16_t *reg, uint32_t off, uint8_t v)
{
  *reg = off & 1 ? (uint16_t)((*reg & 0x00ff) | v << 8) : (uint16_t)((*reg & 0xff00) | v);
}

static void
write_byte (struct usb *u, uint32_t off, uint8_t v)
{
  int ep = u->r[R_INDEX];
  off = flat (u, off);
  if (off >= R_END)
    return;
  if (off >= R_DMA && off < R_DMA + 16 * CHANNELS - 4)
    {
      struct channel *c = &u->dma[(off - R_DMA) / 16];
      uint32_t *reg = (off - R_DMA) % 16 < 4 ? &c->ctl : (off - R_DMA) % 16 < 8 ? &c->addr
                      : (off - R_DMA) % 16 < 12 ? &c->cnt : NULL;
      int s = 8 * (off & 3);
      if (reg)
        *reg = (*reg & ~(0xffu << s)) | (uint32_t)v << s;
      return;
    }
  switch (off)
    {
    case R_INTRTX: case R_INTRTX + 1: case R_INTRRX: case R_INTRRX + 1: case R_IRQ: case R_FRAME:
    case R_FRAME + 1: case R_EPINFO: case R_RAMINFO: case R_DMA_IRQ:
      return;
    case R_DEV_CTL:
      if ((v & DEV_SESSION) && !(u->r[off] & DEV_SESSION))
        wire.found = 0;
      u->r[off] = v;
      session_changed (u);
      return;
    case R_POWER:
      if (is_host (u))
        {
          host_power (u, v);
          return;
        }
      {
        uint8_t kept = u->r[off] & (POWER_SUSPEND | POWER_HSMODE);
        u->r[off] = kept | (v & ~(POWER_SUSPEND | POWER_HSMODE | 0x08));
        changed (u);
        return;
      }
    case R_PHY_CTL:
      u->r[off] = v;
      changed (u);
      return;
    case R_IEN:
      u->r[off] = v;
      sof_check (u);
      lines (u);
      return;
    case R_INDEX:
      u->r[off] = v & 0xf;
      return;
    case R_TXFIFOSZ:
      if (ep < EPS)
        u->tx[ep].size = v;
      return;
    case R_RXFIFOSZ:
      if (ep < EPS)
        u->rx[ep].size = v;
      return;
    case R_TXFIFOADDR: case R_TXFIFOADDR + 1:
      if (ep < EPS)
        put_byte (&u->tx[ep].address, off, v);
      return;
    case R_RXFIFOADDR: case R_RXFIFOADDR + 1:
      if (ep < EPS)
        put_byte (&u->rx[ep].address, off, v);
      return;
    case R_SOFT_RST:
      if (v & 3)
        registers_reset (u);
      return;
    }
  u->r[off] = v;
  if (off >= R_INTRTXE && off < R_INTRRXE + 2)
    lines (u);
}

/* The control registers act once for an access, whatever its width.  */
static int
write_csr (struct usb *u, uint32_t off, uint32_t val, int sz)
{
  uint32_t at = flat (u, off), reg = at & ~1u;
  uint16_t mask = sz >= 2 ? 0xffff : at & 1 ? 0xff00 : 0x00ff, v = (uint16_t)(at & 1 ? val << 8 : val);
  int ep = (int)(at - R_EP) / 16;
  if (at < R_EP || at >= R_EP + 16 * EPS)
    return 0;
  if (reg % 16 == E_TXCSR)
    {
      if (ep)
        txcsr_write (u, ep, v, mask);
      else
        csr0_write (u, mask == 0xffff ? v : (uint16_t)((v & mask) | (C0_SENTSTALL & ~mask)));
      return 1;
    }
  if (reg % 16 == E_RXCSR)
    {
      if (ep)
        rxcsr_write (u, ep, v, mask);
      return 1;
    }
  return 0;
}

static uint32_t
usb_read (bfdev_t *d, uint32_t off, int sz)
{
  struct usb *u = d->priv;
  uint32_t v = 0;
  int i;
  if (off >= R_FIFO && off < R_DEV_CTL)
    {
      for (i = 0; i < sz; i++)
        v |= (uint32_t)fifo_pop (u, (off - R_FIFO) / 4) << 8 * i;
      fifo_moved (u, (off - R_FIFO) / 4, 0);
      return v;
    }
  for (i = 0; i < sz; i++)
    if (off + i < R_END)
      v |= (uint32_t)read_byte (u, off + i) << 8 * i;
  return v;
}

static void
usb_write (bfdev_t *d, uint32_t off, uint32_t val, int sz)
{
  struct usb *u = d->priv;
  int i;
  if (off >= R_FIFO && off < R_DEV_CTL)
    {
      for (i = 0; i < sz; i++)
        fifo_push (u, (off - R_FIFO) / 4, (uint8_t)(val >> 8 * i));
      fifo_moved (u, (off - R_FIFO) / 4, 1);
      return;
    }
  if (write_csr (u, off, val, sz))
    return;
  for (i = 0; i < sz; i++)
    if (off + i < R_END)
      write_byte (u, off + i, (uint8_t)(val >> 8 * i));
  if (off >= R_DMA && off < R_DMA + 16 * CHANNELS && (off - R_DMA) % 16 == 0)
    {
      struct channel *c = &u->dma[(off - R_DMA) / 16];
      if (c->ctl & DMA_EN)
        dma_start (u, c);
      else
        sched_cancel (u->sd, &c->ev);
    }
}

/* ---- as a host: the port ---- */

/* A device's pull-up is seen some time after the session starts.  */
static void
found (bfsim_t *sd, void *arg)
{
  struct usb *u = arg;
  if (!is_host (u) || !wire.port || wire.found)
    return;
  wire.found = 1;
  raise_bus (u, IRQ_CON);
}

static void
session_changed (struct usb *u)
{
  if (!is_host (u))
    {
      wire.found = 0;
      if (!wire.cable)
        wire.bus = 0;
    }
  else if (wire.port && !wire.found && !u->notice.armed)
    sched_in (u->sd, &u->notice, MS (2));
}

static void
host_power (struct usb *u, uint8_t v)
{
  const uint8_t before = u->r[R_POWER];
  u->r[R_POWER] = (before & POWER_HSMODE) | (v & ~POWER_HSMODE);
  if ((v & POWER_RESET) && !(before & POWER_RESET))
    {
      wire.bus = 0;
      u->r[R_POWER] &= ~POWER_HSMODE;
    }
  if (!(v & POWER_RESET) && (before & POWER_RESET) && wire.found)
    {
      wire.bus = 1;
      wire.high = (v & POWER_HSEN) && usb_device_high ();
      u->r[R_POWER] |= wire.high ? POWER_HSMODE : 0;
      usb_device_reset (u->sd, wire.high);
      sof_check (u);
    }
  changed (u);
}

void
usb_port (bfsim_t *sd, int in)
{
  struct usb *u = the_usb;
  wire.port = in;
  if (in)
    session_changed (u);
  else if (wire.found)
    {
      wire.found = wire.bus = 0;
      u->r[R_POWER] &= ~POWER_HSMODE;
      raise_bus (u, IRQ_DISCON);
    }
}

/* Too much current: the supply breaks down and the session ends with it.  */
void
usb_port_overload (bfsim_t *sd)
{
  struct usb *u = the_usb;
  if (!is_host (u))
    return;
  u->r[R_DEV_CTL] &= ~DEV_SESSION;
  session_changed (u);
  raise_bus (u, IRQ_VBUSERR);
}

/* ---- as a host: the transactions ---- */

/* The token that an endpoint has to send, or -1.  */
static int
turn_token (const struct turn *t)
{
  const struct usb *u = t->u;
  if (!t->ep)
    {
      if (u->csr0 & (H0_RXSTALL | H0_TOERR | H0_NAKTO))
        return -1;
      if (u->csr0 & H0_TXPKTRDY)
        return u->csr0 & H0_SETUPPKT ? USB_SETUP : USB_OUT;
      return (u->csr0 & H0_REQPKT) && !(u->csr0 & H0_RXPKTRDY) ? USB_IN : -1;
    }
  if (t->tx)
    return u->tx[t->ep].n && !(u->tx[t->ep].csr & (HT_RXSTALL | HT_TOERR | HT_NAKTO)) ? USB_OUT : -1;
  return (u->rx[t->ep].csr & HR_REQPKT) && !(u->rx[t->ep].csr & (HR_RXSTALL | HR_TOERR | HR_NAKTO))
         && u->rx[t->ep].n < depth (&u->rx[t->ep]) ? USB_IN : -1;
}

static int
turn_type (const struct turn *t)
{
  return t->ep ? t->u->r[R_EP + 16 * t->ep + (t->tx ? E_TXTYPE : E_RXTYPE)] >> 4 & 3 : TYPE_CONTROL;
}

/* The endpoint's own speed counts: a slower device behind a fast hub still
   has intervals of 1 ms.  */
static int
turn_high (const struct turn *t)
{
  return wire.high && t->u->r[R_EP + 16 * t->ep + (t->tx || !t->ep ? E_TXTYPE : E_RXTYPE)] >> 6 < 2;
}

static uint64_t
tick_length (const struct turn *t)
{
  return turn_high (t) ? US (125) : MS (1);
}

/* The time between two packets of a periodic endpoint, or how long a device
   may stay busy, 0 for ever.  */
static uint64_t
turn_interval (const struct turn *t)
{
  const int type = turn_type (t), v = t->u->r[R_EP + 16 * t->ep + (t->tx || !t->ep ? E_TXINTERVAL : E_RXINTERVAL)];
  if (type == TYPE_INTERRUPT && !turn_high (t))
    return tick_length (t) * (v ? v : 1);
  if (type == TYPE_CONTROL || type == TYPE_BULK)
    return v >= 2 && v <= 16 ? tick_length (t) << (v - 1) : 0;
  return tick_length (t) << (v >= 1 && v <= 16 ? v - 1 : 0);
}

static void
turn_go (struct turn *t)
{
  struct usb *u = t->u;
  const int what = turn_token (t), type = turn_type (t);
  const uint64_t now = u->sd->cycles;
  uint64_t at;
  int len;
  if (what < 0 || t->waits || t->ev.armed)
    return;
  len = what == USB_IN ? (t->ep ? max_packet (u, t->ep, 0) : 64) : t->ep ? u->tx[t->ep].queue[0].len : u->len0;
  at = now > u->free ? now : u->free;
  if (type == TYPE_ISO || type == TYPE_INTERRUPT)
    {
      at = t->due > at ? t->due : at;
      at = (at + tick_length (t) - 1) / tick_length (t) * tick_length (t);
      t->due = at + turn_interval (t);
    }
  at += wire.high ? NS (600 + (uint64_t)len * 17) : NS (8000 + (uint64_t)len * 670);
  if (type != TYPE_ISO && type != TYPE_INTERRUPT)
    u->free = at;
  sched_in (u->sd, &t->ev, at - now);
}

static void
turns_go (struct usb *u)
{
  int i;
  for (i = 0; i < EPS; i++)
    {
      turn_go (&u->turn[1][i]);
      if (i)
        turn_go (&u->turn[0][i]);
    }
}

void
usb_device_changed (bfsim_t *sd)
{
  struct usb *u = the_usb;
  int i, tx;
  if (!is_host (u))
    return;
  for (i = 0; i < EPS; i++)
    for (tx = 0; tx < 2; tx++)
      u->turn[tx][i].waits = 0;
  turns_go (u);
}

/* An endpoint gives up: the bit says why.  */
static void
turn_failed (struct turn *t, int stall, int busy)
{
  struct usb *u = t->u;
  t->silent = 0;
  t->since = 0;
  if (!t->ep)
    {
      u->csr0 |= stall ? H0_RXSTALL : busy ? H0_NAKTO : H0_TOERR;
      if (!busy)
        {
          u->csr0 &= ~(H0_TXPKTRDY | H0_REQPKT | H0_SETUPPKT);
          u->len0 = u->at0 = 0;
        }
      raise_tx (u, 0);
    }
  else if (t->tx)
    {
      struct pipe *p = &u->tx[t->ep];
      p->csr |= stall ? HT_RXSTALL : busy ? HT_NAKTO : HT_TOERR;
      if (!busy)
        {
          p->n = 0;
          p->csr &= ~T_TXPKTRDY;
        }
      u->intrtx |= 1u << t->ep;
      lines (u);
    }
  else
    {
      u->rx[t->ep].csr |= stall ? HR_RXSTALL : busy ? HR_NAKTO : HR_TOERR;
      if (!busy)
        u->rx[t->ep].csr &= ~HR_REQPKT;
      u->intrrx |= 1u << t->ep;
      lines (u);
    }
}

static enum usb_answer
send_token (const struct turn *t, enum usb_token what, int *toggle, struct usb_packet *p)
{
  const struct usb *u = t->u;
  const uint8_t *f = u->r + R_FUNCTION + 8 * t->ep + (t->tx || !t->ep ? 0 : 4);
  const struct usb_target to = {
    f[0] & 0x7f, f[2] & 0x7f, f[3] & 0x7f,
    t->ep ? u->r[R_EP + 16 * t->ep + (t->tx ? E_TXTYPE : E_RXTYPE)] & 0xf : 0, turn_type (t) == TYPE_ISO
  };
  return wire.bus && wire.port ? usb_device_token (u->sd, what, &to, toggle, p) : USB_SILENT;
}

static enum usb_answer
turn_out (struct turn *t, enum usb_token what)
{
  struct usb *u = t->u;
  struct packet *q = t->ep ? &u->tx[t->ep].queue[0] : NULL;
  const uint8_t *from = t->ep ? q->data : u->fifo0;
  const int len = t->ep ? q->len : u->len0, piece = t->ep ? max_packet (u, t->ep, 1) : 64;
  int toggle = what == USB_SETUP ? 0 : !t->ep && (u->csr0 & H0_STATUSPKT) ? 1 : t->toggle, at = 0;
  enum usb_answer a;
  struct usb_packet p;
  do
    {
      p.len = len - at < piece ? len - at : piece;
      p.more = at + p.len < len;
      memcpy (p.data, from + at, p.len);
      a = send_token (t, what, &toggle, &p);
      at += p.len;
    }
  while (a == USB_ACK && p.more && p.len);
  if (a != USB_ACK)
    return a;
  t->toggle = what == USB_SETUP ? 1 : !t->toggle;
  if (t->ep)
    tx_gone (u, t->ep);
  else
    {
      u->csr0 &= ~(H0_TXPKTRDY | H0_SETUPPKT | H0_STATUSPKT);
      u->len0 = u->at0 = 0;
      raise_tx (u, 0);
    }
  return a;
}

static enum usb_answer
turn_in (struct turn *t)
{
  struct usb *u = t->u;
  static struct packet q;
  const int iso = turn_type (t) == TYPE_ISO, wanted = !t->ep && (u->csr0 & H0_STATUSPKT) ? 1 : t->toggle;
  int toggle;
  enum usb_answer a;
  struct usb_packet p;
  q.len = q.at = 0;
  do
    {
      toggle = wanted;
      p.len = p.more = 0;
      a = send_token (t, USB_IN, &toggle, &p);
      if (a != USB_ACK)
        break;
      memcpy (q.data + q.len, p.data, p.len);
      q.len += p.len;
    }
  while (p.more && q.len + (int)sizeof p.data <= FIFO_MAX);
  if (iso && a != USB_ACK)
    a = USB_ACK;                /* the interval passes without a packet */
  if (a != USB_ACK)
    return a;
  if (!iso && toggle != wanted)
    return a;                   /* the packet that was there before: thrown away, and asked again */
  t->toggle = !wanted;
  if (t->ep)
    {
      struct pipe *r = &u->rx[t->ep];
      r->csr &= ~HR_REQPKT;
      r->queue[r->n++] = q;
      if (r->n == 1)
        raise_rx (u, t->ep);
      dma_kick (u, t->ep);
    }
  else
    {
      memcpy (u->fifo0, q.data, q.len > 64 ? 64 : q.len);
      u->len0 = q.len > 64 ? 64 : q.len;
      u->at0 = 0;
      u->csr0 = (u->csr0 & ~H0_REQPKT) | H0_RXPKTRDY;
      raise_tx (u, 0);
    }
  return a;
}

static void
turn_step (bfsim_t *sd, void *arg)
{
  struct turn *t = arg;
  struct usb *u = t->u;
  const int what = turn_token (t);
  const uint64_t patience = turn_type (t) == TYPE_CONTROL || turn_type (t) == TYPE_BULK ? turn_interval (t) : 0;
  enum usb_answer a;
  if (what < 0 || !is_host (u))
    return;
  if (t->waits)
    {
      if (t->since && patience && sd->cycles >= t->since + patience)
        turn_failed (t, 0, 1);
      return;
    }
  a = what == USB_IN ? turn_in (t) : turn_out (t, what);
  switch (a)
    {
    case USB_ACK:
      t->silent = 0;
      t->since = 0;
      break;
    case USB_NAK:
      t->silent = 0;
      t->waits = 1;
      if (!t->since)
        t->since = sd->cycles;
      if (patience)
        sched_in (sd, &t->ev, t->since + patience - sd->cycles);
      return;
    case USB_STALL:
      turn_failed (t, 1, 0);
      break;
    case USB_SILENT:
      if (++t->silent == 3)
        turn_failed (t, 0, 0);
      break;
    }
  turn_go (t);
}

/* ---- the cable ---- */

void
usb_cable (bfsim_t *sd, int in)
{
  struct usb *u = the_usb;
  const int seen = usb_attached (sd);           /* a controller that is off misses the end */
  if (wire.cable == in)
    return;
  wire.cable = in;
  if (!in)
    {
      wire.bus = 0;
      if (seen)
        raise_bus (u, IRQ_DISCON);
    }
  usb_host_changed (sd);
}

int
usb_attached (bfsim_t *sd)
{
  const struct usb *u = the_usb;
  int on = wire.cable && sd->bf_powered && (u->r[R_POWER] & POWER_SOFTCONN) && (u->r[R_PHY_CTL] & 0x90) == 0x80;
  if (!on && !is_host (u))      /* a device's bus is not the computer's */
    wire.bus = 0;
  return on;
}

int
usb_wants_high_speed (bfsim_t *sd)
{
  (void)sd;
  return (the_usb->r[R_POWER] & POWER_HSEN) != 0;
}

void
usb_bus_reset (bfsim_t *sd, int high_speed)
{
  struct usb *u = the_usb;
  (void)sd;
  endpoints_reset (u);
  u->intrtx = u->intrrx = 0;
  u->r[R_FADDR] = u->r[R_INDEX] = 0;
  memset (u->r + R_EP, 0, 16 * EPS);
  u->r[R_INTRTXE] = 0xff;
  u->r[R_INTRTXE + 1] = 0x0f;
  u->r[R_INTRRXE] = 0xfe;
  u->r[R_INTRRXE + 1] = 0x0f;
  u->r[R_POWER] = (u->r[R_POWER] & ~(POWER_HSMODE | POWER_SUSPEND)) | (high_speed ? POWER_HSMODE : 0);
  wire.bus = 1;
  wire.high = high_speed;
  raise_bus (u, IRQ_RESET);
  sof_check (u);
}

void
usb_bus_suspend (bfsim_t *sd, int suspended)
{
  struct usb *u = the_usb;
  (void)sd;
  wire.bus = !suspended;
  if (suspended)
    u->r[R_POWER] |= POWER_SUSPEND;
  else
    u->r[R_POWER] &= ~POWER_SUSPEND;
  raise_bus (u, suspended ? IRQ_SUSPEND : IRQ_RESUME);
  sof_check (u);
}

/* ---- tokens for endpoint 0 ---- */

static enum usb_answer
stall0 (struct usb *u)
{
  u->csr0 = (u->csr0 & ~(C0_SENDSTALL | C0_TXPKTRDY | C0_DATAEND)) | C0_SENTSTALL;
  u->len0 = u->at0 = u->busy0 = 0;
  raise_tx (u, 0);
  return USB_STALL;
}

static void
status_done (struct usb *u)
{
  u->busy0 = u->status0 = 0;
  u->csr0 &= ~C0_DATAEND;
  raise_tx (u, 0);
}

enum usb_answer
usb_token_setup (bfsim_t *sd, int addr, const uint8_t setup[8])
{
  struct usb *u = the_usb;
  if (!usb_attached (sd) || addr != u->r[R_FADDR])
    return USB_SILENT;
  if (u->busy0)
    u->csr0 |= C0_SETUPEND;
  u->csr0 = (u->csr0 & (C0_SETUPEND | C0_SENTSTALL)) | C0_RXPKTRDY;
  memcpy (u->fifo0, setup, 8);
  u->len0 = 8;
  u->at0 = 0;
  u->busy0 = 1;
  u->in0 = (setup[0] & 0x80) != 0;
  u->status0 = !(setup[6] | setup[7]);          /* no data stage */
  if (u->status0)
    u->in0 = 0;
  raise_tx (u, 0);
  return USB_ACK;
}

static enum usb_answer
in0 (struct usb *u, struct usb_packet *p)
{
  p->len = 0;
  if (u->csr0 & C0_SENDSTALL)
    return stall0 (u);
  if ((u->csr0 & C0_RXPKTRDY) || !u->busy0)
    return USB_NAK;
  if (u->csr0 & C0_TXPKTRDY)
    {
      memcpy (p->data, u->fifo0, u->len0);
      p->len = u->len0;
      u->len0 = u->at0 = 0;
      if (u->csr0 & C0_DATAEND)
        u->status0 = 1;
      u->csr0 &= ~(C0_TXPKTRDY | C0_DATAEND);
      raise_tx (u, 0);
      return USB_ACK;
    }
  if (!u->in0 && (u->csr0 & C0_DATAEND))
    {
      status_done (u);
      return USB_ACK;
    }
  return USB_NAK;
}

static enum usb_answer
out0 (struct usb *u, const struct usb_packet *p)
{
  if (u->csr0 & C0_SENDSTALL)
    return stall0 (u);
  if ((u->csr0 & C0_RXPKTRDY) || !u->busy0)
    return USB_NAK;
  if (u->in0)
    {
      if (!u->status0)
        {
          /* the host has had enough: the rest is thrown away */
          u->csr0 = (u->csr0 & ~(C0_TXPKTRDY | C0_DATAEND)) | C0_SETUPEND;
          u->len0 = u->at0 = 0;
        }
      status_done (u);
      return USB_ACK;
    }
  memcpy (u->fifo0, p->data, p->len > 64 ? 64 : p->len);
  u->len0 = p->len > 64 ? 64 : p->len;
  u->at0 = 0;
  u->csr0 |= C0_RXPKTRDY;
  raise_tx (u, 0);
  return USB_ACK;
}

/* ---- tokens for the others ---- */

int
usb_would_nak (bfsim_t *sd, int addr, int ep)
{
  struct usb *u = the_usb;
  const struct pipe *q;
  if (!usb_attached (sd) || addr != u->r[R_FADDR] || !ep || ep >= EPS || !max_packet (u, ep, 1))
    return 0;
  q = &u->tx[ep];
  return !q->n && !(q->csr & (T_SENDSTALL | T_ISO));
}

enum usb_answer
usb_token_in (bfsim_t *sd, int addr, int ep, struct usb_packet *p)
{
  struct usb *u = the_usb;
  struct pipe *q;
  int n, max;
  p->len = p->more = 0;
  if (!usb_attached (sd) || addr != u->r[R_FADDR] || ep >= EPS)
    return USB_SILENT;
  if (!ep)
    return in0 (u, p);
  q = &u->tx[ep];
  max = max_packet (u, ep, 1);
  if (!max)
    return USB_SILENT;          /* never opened */
  if ((q->csr & T_SENDSTALL) && !(q->csr & T_ISO))
    {
      q->csr |= T_SENTSTALL;
      q->n = 0;
      q->csr &= ~T_TXPKTRDY;
      raise_tx (u, ep);
      return USB_STALL;
    }
  if (!q->n)
    {
      if (!(q->csr & T_ISO))
        return USB_NAK;
      q->csr |= T_URUNERR;
      return USB_ACK;           /* an empty packet: there is no handshake */
    }
  n = q->queue[0].len - q->queue[0].at;
  if (n > max)
    {
      n = max;
      p->more = 1;
    }
  memcpy (p->data, q->queue[0].data + q->queue[0].at, n);
  p->len = n;
  q->queue[0].at += n;
  if (!p->more)
    {
      q->queue[0].at = 0;
      tx_gone (u, ep);
    }
  return USB_ACK;
}

enum usb_answer
usb_token_out (bfsim_t *sd, int addr, int ep, const struct usb_packet *p)
{
  struct usb *u = the_usb;
  struct pipe *q;
  int iso;
  if (!usb_attached (sd) || addr != u->r[R_FADDR] || ep >= EPS)
    return USB_SILENT;
  if (!ep)
    return out0 (u, p);
  q = &u->rx[ep];
  iso = (q->csr & X_ISO) != 0;
  if (!max_packet (u, ep, 0))
    return USB_SILENT;
  if ((q->csr & X_SENDSTALL) && !iso)
    {
      q->csr |= X_SENTSTALL;
      u->intrrx |= 1u << ep;
      lines (u);
      return USB_STALL;
    }
  if (q->n >= depth (q))
    {
      if (iso)
        q->csr |= X_ORUNERR;
      return iso ? USB_ACK : USB_NAK;
    }
  /* the pieces of a high-bandwidth packet collect in "load" */
  if (q->load.len + p->len <= FIFO_MAX)
    {
      memcpy (q->load.data + q->load.len, p->data, p->len);
      q->load.len += p->len;
    }
  if (p->more)
    return USB_ACK;
  q->load.at = 0;
  q->queue[q->n++] = q->load;
  q->load.len = 0;
  if (q->n == 1)
    raise_rx (u, ep);
  dma_kick (u, ep);
  return USB_ACK;
}

void
usb_init (bfsim_t *sd)
{
  struct usb *u = calloc (1, sizeof *u);
  int i;
  u->sd = sd;
  u->sof.fn = sof_tick;
  u->sof.arg = u;
  u->sof.name = "usb sof";
  u->notice.fn = found;
  u->notice.arg = u;
  u->notice.name = "usb device found";
  for (i = 0; i < 2 * EPS; i++)
    {
      struct turn *t = &u->turn[i / EPS][i % EPS];
      t->u = u;
      t->ep = i % EPS;
      t->tx = i / EPS;
      t->ev.fn = turn_step;
      t->ev.arg = t;
      t->ev.name = "usb turn";
    }
  for (i = 0; i < CHANNELS; i++)
    {
      u->dma[i].u = u;
      u->dma[i].ev.fn = dma_step;
      u->dma[i].ev.arg = &u->dma[i];
      u->dma[i].ev.name = "usb dma";
    }
  registers_reset (u);
  the_usb = u;
  sd->usb = u;
  sim_keep (u, sizeof *u, KEEP_RESET);
  dev_add (sd, "USB0", 0x200D0000, 0x1000, usb_read, usb_write, u)->narrow = 1;
}
