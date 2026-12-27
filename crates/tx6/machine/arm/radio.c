/* The nRF52840's RADIO in the Bluetooth Low Energy modes of 1 and 2 Mbit/s:
   states and their times, shortcuts, packet layout, addresses, whitening,
   CRC, address match, bit counter.  What it sends goes to the other emulated
   units through an air_link (air.h); without one it sends into the void and hears
   nothing.  The times are those of the product specification (RADIO,
   "Electrical specification").  */
#include "nrf52_parts.h"
#include "air.h"

enum { DISABLED = 0, RXRU, RXIDLE, RX, RXDISABLE, TXRU = 9, TXIDLE, TX, TXDISABLE };

enum
{
  EV_READY = 0x100, EV_ADDRESS = 0x104, EV_PAYLOAD = 0x108, EV_END = 0x10c, EV_DISABLED = 0x110,
  EV_DEVMATCH = 0x114, EV_DEVMISS = 0x118, EV_RSSIEND = 0x11c, EV_BCMATCH = 0x128, EV_CRCOK = 0x130,
  EV_CRCERROR = 0x134, EV_TXREADY = 0x154, EV_RXREADY = 0x158, EV_PHYEND = 0x16c
};

enum
{
  SHORTS = 0x200, CRCSTATUS = 0x400, RXMATCH = 0x408, RXCRC = 0x40c, DAI = 0x410, PACKETPTR = 0x504,
  FREQUENCY = 0x508, TXPOWER = 0x50c, MODE = 0x510, PCNF0 = 0x514, PCNF1 = 0x518, BASE0 = 0x51c, BASE1 = 0x520,
  PREFIX0 = 0x524, PREFIX1 = 0x528, TXADDRESS = 0x52c, RXADDRESSES = 0x530, CRCCNF = 0x534, CRCPOLY = 0x538,
  CRCINIT = 0x53c, TIFS = 0x544, RSSISAMPLE = 0x548, STATE = 0x550, DATAWHITEIV = 0x554, BCC = 0x560,
  DAB = 0x600, DAP = 0x620, DACNF = 0x640, MODECNF0 = 0x650
};

struct radio
{
  ev_t step, listen, bits;
  int next;                     /* what STEP is for */
  uint64_t heard_from;          /* air time: packets that began before are over */
  uint64_t start;               /* air time of the packet's preamble */
  uint64_t end;                 /* clock time of the last EVENTS_END */
  struct air_packet in;
  int receiving, damage;
  uint32_t ptr;                 /* PACKETPTR is taken over at START */
  uint8_t air[AIR_BYTES];       /* the packet without whitening: layout, payload, CRC */
  int bytes, in_ram;
  int warned;
};

enum { TO_READY, TO_ADDRESS, TO_DATA, TO_END, TO_DISABLED, TO_ENABLE_TX, TO_ENABLE_RX };

#define R(p, off) ((p)->regs[(off) / 4])

static int two_mbit (nperiph_t *p) { return R (p, MODE) == 4; }
static uint64_t bit_time (nperiph_t *p) { return two_mbit (p) ? CYC_PER_US / 2 : CYC_PER_US; }
/* The preamble has 8 bits at 1 Mbit/s and 16 at 2.  */
static uint64_t address_time (nperiph_t *p) { return two_mbit (p) ? 48 * bit_time (p) : 40 * bit_time (p); }
static uint64_t tx_delay (void) { return NS (600); }
static uint64_t rx_delay (nperiph_t *p) { return two_mbit (p) ? NS (5000) : NS (9400); }

static void
in_time (nperiph_t *p, int what, uint64_t delay)
{
  struct radio *r = p->priv;
  r->next = what;
  sched_in (p->n->sd, &r->step, delay);
}

static const char *
channel_text (nperiph_t *p)
{
  static char s[16];
  int f = R (p, FREQUENCY) & 0x7f, ch = f == 2 ? 37 : f == 26 ? 38 : f == 80 ? 39 : f < 26 ? f / 2 - 2 : f / 2 - 3;
  snprintf (s, sizeof s, "%d %dM", ch, two_mbit (p) ? 2 : 1);
  return s;
}

static int
pin (struct nrf *n, int port, int bit)
{
  nperiph_t *g = port ? n->gpio1 : n->gpio0;
  return g->regs[0x504 / 4] >> bit & g->regs[0x514 / 4] >> bit & 1;
}

static void
show (nperiph_t *p, const char *dir, uint32_t address, const uint8_t *d, int n, const char *tail)
{
  char hex[2 * AIR_BYTES + 1];
  int i;
  if (!p->n->sd->ev_radio)
    return;
  for (i = 0; i < n; i++)
    sprintf (hex + 2 * i, "%02x", d[i]);
  hex[2 * n] = 0;
  ev_line (p->n->sd, "radio %s %s %08x %s%s", dir, channel_text (p), address, hex, tail);
}

/* ---- the bits ---- */

static uint32_t
crc24 (uint32_t crc, uint32_t poly, const uint8_t *d, int n)
{
  int i;
  while (n--)
    {
      for (i = 0; i < 8; i++)
        crc = crc << 1 ^ ((crc >> 23 ^ (uint32_t)*d >> i) & 1 ? poly & 0xffffff : 0);
      d++;
    }
  return crc & 0xffffff;
}

/* The CRC goes out from its highest bit on, all else from the lowest.  */
static uint8_t
highest_first (uint32_t byte)
{
  uint8_t r = 0;
  int i;
  for (i = 0; i < 8; i++)
    if (byte & 1u << i)
      r |= 0x80 >> i;
  return r;
}

/* The whitening of the Bluetooth core specification (volume 6, part B, 3.2):
   a register of 7 positions for x^7 + x^4 + 1.  With every bit the content of
   position 6 is added to the data and to what goes from position 3 to 4, and
   comes back into position 0.  DATAWHITEIV has position 6 in bit 0, position 5
   in bit 1 and so on; position 0, its bit 6, always starts as 1.  */
static void
whiten (nperiph_t *p, uint8_t *d, int n)
{
  enum { POSITION_0 = 1 << 6, POSITION_4 = 1 << 2, POSITION_6 = 1 << 0 };
  unsigned lfsr = (R (p, DATAWHITEIV) & 0x3f) | POSITION_0;
  int at;
  if (!(R (p, PCNF1) & 1u << 25))
    return;
  for (at = 0; at < 8 * n; at++)
    {
      const unsigned out = lfsr & POSITION_6;
      lfsr >>= 1;
      if (out)
        {
          lfsr ^= POSITION_0 | POSITION_4;
          d[at / 8] ^= 1u << at % 8;
        }
    }
}

struct layout { int s0, lfbits, s1bits, s1ram, stat, max, crc; };

static struct layout
layout_of (nperiph_t *p)
{
  uint32_t a = R (p, PCNF0), b = R (p, PCNF1);
  struct layout l = { a >> 8 & 1, a & 15, a >> 16 & 15, (a >> 16 & 15) || (a >> 20 & 1), b >> 8 & 0xff, b & 0xff,
                      R (p, CRCCNF) & 3 };
  if ((l.lfbits + l.s1bits) % 8 || (R (p, CRCCNF) >> 8 & 3) != 1 || (R (p, MODE) != 3 && R (p, MODE) != 4))
    sim_log (p->n->sd, "NRF RADIO: a packet layout or mode that the model does not have (PCNF0 %08x CRCCNF %x MODE %u)",
             a, R (p, CRCCNF), R (p, MODE));
  return l;
}

static uint32_t
logical_address (nperiph_t *p, int i)
{
  uint32_t prefix = R (p, i < 4 ? PREFIX0 : PREFIX1) >> (i & 3) * 8 & 0xff;
  return prefix << 24 | R (p, i ? BASE1 : BASE0) >> 8;
}

/* ---- states ---- */

static uint64_t
air_time (bfsim_t *sd, uint64_t cycles)
{
  return sd->air ? sd->air->from_clock (cycles) : cycles;
}

static void
stop_steps (nperiph_t *p)
{
  struct radio *r = p->priv;
  bfsim_t *sd = p->n->sd;
  sched_cancel (sd, &r->step);
  sched_cancel (sd, &r->listen);
  sched_cancel (sd, &r->bits);
  if (R (p, STATE) == TX && r->bytes >= 0 && sd->air)
    sd->air->send_cut (air_time (sd, sd->cycles));
  r->receiving = 0;
}

static uint64_t
ramp_up (nperiph_t *p)
{
  return (R (p, MODECNF0) & 1) ? US (40) : US (140);
}

static void
enable (nperiph_t *p, int tx)
{
  struct radio *r = p->priv;
  struct nrf *n = p->n;
  if (R (p, STATE) != DISABLED)
    sim_log (n->sd, "NRF RADIO: %s in state %u (pc %08x)", tx ? "TXEN" : "RXEN", R (p, STATE), n->cpu.r[15]);
  if ((R (n->clock, 0x40c) & 0x10001) != 0x10001 && !r->warned++)
    sim_log (n->sd, "NRF RADIO: used without the crystal");
  stop_steps (p);
  R (p, STATE) = tx ? TXRU : RXRU;
  in_time (p, TO_READY, ramp_up (p));
}

static void
listen_on (nperiph_t *p, uint64_t delay)
{
  struct radio *r = p->priv;
  if (p->n->sd->air)
    sched_in (p->n->sd, &r->listen, delay);
}

static void
start (nperiph_t *p)
{
  struct radio *r = p->priv;
  bfsim_t *sd = p->n->sd;
  uint64_t now = air_time (sd, sd->cycles);
  if (R (p, STATE) == TXIDLE)
    {
      int a = R (p, TXADDRESS) & 7;
      R (p, STATE) = TX;
      r->ptr = R (p, PACKETPTR);
      r->bytes = 0;
      if (sd->air)
        sd->air->send (air_time (sd, sd->cycles + tx_delay ()), R (p, FREQUENCY) & 0x7f, R (p, MODE),
                       (int8_t)R (p, TXPOWER), logical_address (p, a));
      in_time (p, TO_ADDRESS, address_time (p));
    }
  else if (R (p, STATE) == RXIDLE)
    {
      R (p, STATE) = RX;
      r->ptr = R (p, PACKETPTR);
      r->receiving = r->in_ram = 0;
      /* Some bits of the preamble may be missing.  */
      r->heard_from = now > 3 * CYC_PER_US ? now - 3 * CYC_PER_US : 0;
      listen_on (p, US (4));
    }
  else
    sim_log (sd, "NRF RADIO: START in state %u (pc %08x)", R (p, STATE), p->n->cpu.r[15]);
}

static void
disable (nperiph_t *p)
{
  uint32_t s = R (p, STATE);
  stop_steps (p);
  if (s == TX || s == TXIDLE || s == TXRU || s == TXDISABLE)
    {
      R (p, STATE) = TXDISABLE;
      in_time (p, TO_DISABLED, two_mbit (p) ? US (4) : US (6));
    }
  else
    {
      R (p, STATE) = s == DISABLED ? DISABLED : RXDISABLE;
      in_time (p, TO_DISABLED, NS (100));
    }
}

static void
ready (nperiph_t *p)
{
  int tx = R (p, STATE) == TXRU;
  uint32_t shorts;
  R (p, STATE) = tx ? TXIDLE : RXIDLE;
  nrf_event (p, tx ? EV_TXREADY : EV_RXREADY);
  nrf_event (p, EV_READY);
  shorts = R (p, SHORTS);
  if (shorts & (1u << 0 | (tx ? 1u << 18 : 1u << 19)))
    start (p);
}

static void
after_address (nperiph_t *p)
{
  struct radio *r = p->priv;
  uint32_t shorts = R (p, SHORTS);
  nrf_event (p, EV_ADDRESS);
  if (shorts & 1u << 4)
    nrf_event (p, EV_RSSIEND);
  if ((shorts & 1u << 6) && R (p, STATE) == TX)
    sched_in (p->n->sd, &r->bits, R (p, BCC) * bit_time (p));
}

/* The bytes in the RAM that the packet has before its payload.  */
static int
head_in_ram (const struct layout *l)
{
  return l->s0 + (l->lfbits ? 1 : 0) + l->s1ram;
}

/* The last bit of the address left: take the packet from the RAM.  */
static void
send_bytes (nperiph_t *p)
{
  struct radio *r = p->priv;
  struct nrf *n = p->n;
  struct layout l = layout_of (p);
  const uint8_t *ram;
  uint8_t *a = r->air;
  uint32_t head = 0, crc;
  int len = 0, k = 0, i;
  if (!dma_reaches (p, r->ptr, 3))
    return;
  ram = nrf_ram_at (n, r->ptr);
  if (l.s0)
    a[k++] = *ram++;
  if (l.lfbits)
    head = len = *ram++ & ((1u << l.lfbits) - 1);
  if (l.s1ram)
    head |= (uint32_t)(*ram++ & ((1u << l.s1bits) - 1)) << l.lfbits;
  for (i = 0; i < l.lfbits + l.s1bits; i += 8)
    a[k++] = head >> i;
  len += l.stat;
  if (len > l.max)
    len = l.max;
  if (!dma_reaches (p, r->ptr, head_in_ram (&l) + len))
    return;
  memcpy (a + k, ram, len);
  k += len;
  show (p, ">", logical_address (p, R (p, TXADDRESS) & 7), a, k, pin (n, 1, 3) ? "" : " without the amplifier");
  crc = crc24 (R (p, CRCINIT), R (p, CRCPOLY), a, k);
  for (i = 0; i < l.crc; i++)
    a[k++] = highest_first (crc >> (8 * (l.crc - 1 - i)) & 0xff);
  whiten (p, a, k);
  r->bytes = k;
  if (p->n->sd->air)
    p->n->sd->air->send_data (a, 8 * k);
  after_address (p);
  in_time (p, TO_END, 8 * k * bit_time (p));
}

/* The model knows the bytes a little after the address: put them where the
   radio writes them, and see how long the packet is.  */
static void
receive_bytes (nperiph_t *p)
{
  struct radio *r = p->priv;
  struct nrf *n = p->n;
  struct layout l = layout_of (p);
  uint8_t head[4] = { 0 }, *a = r->air;
  uint32_t field = 0;
  int k = 0, h = 0, len, i;
  uint64_t end;
  memset (a, 0, AIR_BYTES);
  memcpy (a, r->in.data, (r->in.bits + 7) / 8);
  if (r->damage)
    a[r->in.bits / 16] ^= 0x10;
  whiten (p, a, AIR_BYTES);
  if (l.s0)
    head[h++] = a[k++];
  for (i = 0; i < l.lfbits + l.s1bits; i += 8)
    field |= (uint32_t)a[k++] << i;
  len = field & ((1u << l.lfbits) - 1);
  if (l.lfbits)
    head[h++] = len;
  if (l.s1ram)
    head[h++] = field >> l.lfbits & ((1u << l.s1bits) - 1);
  len += l.stat;
  if (len > l.max)
    len = l.max;
  if (dma_reaches (p, r->ptr, h + len))
    {
      memcpy (nrf_ram_at (n, r->ptr), head, h);
      memcpy (nrf_ram_at (n, r->ptr) + h, a + k, len);
    }
  r->bytes = k + len;
  r->in_ram = h + len;
  if (R (p, DACNF) & 0xff)
    {
      const uint8_t *d = a + k;
      int hit = -1;
      for (i = 0; i < 8; i++)
        if (R (p, DACNF) >> i & 1 && (R (p, DACNF) >> (8 + i) & 1) == (uint32_t)(a[0] >> 6 & 1)
            && R (p, DAB + 4 * i) == ((uint32_t)d[3] << 24 | d[2] << 16 | d[1] << 8 | d[0])
            && (R (p, DAP + 4 * i) & 0xffff) == (uint32_t)(d[5] << 8 | d[4]) && hit < 0)
          hit = i;
      if (hit >= 0)
        R (p, DAI) = hit;
      nrf_event (p, hit >= 0 ? EV_DEVMATCH : EV_DEVMISS);
    }
  end = n->sd->air->to_clock (r->start + address_time (p) + 8 * (uint64_t)(r->bytes + l.crc) * bit_time (p)) + rx_delay (p);
  if (R (p, SHORTS) & 1u << 6)
    {
      uint64_t at = n->sd->air->to_clock (r->start + address_time (p) + R (p, BCC) * bit_time (p)) + rx_delay (p);
      if (at < end)
        sched_at (n->sd, &r->bits, at);
    }
  r->next = TO_END;
  sched_at (n->sd, &r->step, end);
}

static void
packet_end (nperiph_t *p)
{
  struct radio *r = p->priv;
  struct nrf *n = p->n;
  uint32_t shorts;
  int tx = R (p, STATE) == TX;
  r->end = n->sd->cycles;
  if (tx)
    r->bytes = -1;
  else
    {
      struct layout l = layout_of (p);
      uint32_t crc = crc24 (R (p, CRCINIT), R (p, CRCPOLY), r->air, r->bytes), got = 0;
      int i, ok;
      char tail[64];
      for (i = 0; i < l.crc; i++)
        got = got << 8 | highest_first (r->air[r->bytes + i]);
      /* Broken off, or another length than it was sent with: no bits, no CRC.  */
      ok = crc == got && r->in.bits == 8 * (r->bytes + l.crc) && !r->in.cut;
      R (p, CRCSTATUS) = ok;
      R (p, RXCRC) = got;
      r->heard_from = air_time (n->sd, n->sd->cycles - rx_delay (p)) - US (1);
      r->receiving = 0;
      snprintf (tail, sizeof tail, " %s %d%s", ok ? "ok" : "bad", -(int)R (p, RSSISAMPLE),
                pin (n, 1, 1) ? "" : " without the amplifier");
      show (p, "<", r->in.address, r->air, r->bytes, tail);
      crypt_radio_end (n);
      nrf_event (p, EV_PAYLOAD);
      nrf_event (p, ok ? EV_CRCOK : EV_CRCERROR);
    }
  R (p, STATE) = tx ? TXIDLE : RXIDLE;
  if (tx)
    nrf_event (p, EV_PAYLOAD);
  nrf_event (p, EV_END);
  nrf_event (p, EV_PHYEND);
  shorts = R (p, SHORTS);
  if (shorts & (1u << 1 | 1u << 20))
    disable (p);
  else if (shorts & (1u << 5 | 1u << 21))
    start (p);
}

/* With the shortcut from DISABLED, TIFS sets the pause between the packets.  */
static void
enable_after_pause (nperiph_t *p, int tx)
{
  struct radio *r = p->priv;
  uint64_t at = r->end + US (R (p, TIFS)) - ramp_up (p);
  if (R (p, TIFS) && at > p->n->sd->cycles)
    in_time (p, tx ? TO_ENABLE_TX : TO_ENABLE_RX, at - p->n->sd->cycles);
  else
    enable (p, tx);
}

static void
radio_step (bfsim_t *sd, void *arg)
{
  nperiph_t *p = arg;
  struct radio *r = p->priv;
  switch (r->next)
    {
    case TO_READY: ready (p); break;
    case TO_ADDRESS:
      if (R (p, STATE) == TX)
        send_bytes (p);
      else
        {
          R (p, RSSISAMPLE) = -sd->air->rssi (&r->in);
          r->next = TO_DATA;
          sched_at (sd, &r->step, sd->air->to_clock (r->start + address_time (p) + AIR_AHEAD) + NS (100));
          after_address (p);
        }
      break;
    case TO_DATA:
      sd->air->look_again (sd, &r->in, air_time (sd, sd->cycles) - US (2));
      receive_bytes (p);
      break;
    case TO_END:
      if (R (p, STATE) == RX && r->receiving)
        sd->air->look_again (sd, &r->in, air_time (sd, sd->cycles) - US (2));
      packet_end (p);
      break;
    case TO_DISABLED:
      R (p, STATE) = DISABLED;
      nrf_event (p, EV_DISABLED);
      if (R (p, STATE) != DISABLED || r->step.armed)
        break;                  /* PPI went on */
      if (R (p, SHORTS) & 1u << 2)
        enable_after_pause (p, 1);
      else if (R (p, SHORTS) & 1u << 3)
        enable_after_pause (p, 0);
      break;
    case TO_ENABLE_TX: enable (p, 1); break;
    case TO_ENABLE_RX: enable (p, 0); break;
    }
}

static void
radio_listen (bfsim_t *sd, void *arg)
{
  nperiph_t *p = arg;
  struct radio *r = p->priv;
  const struct air_packet *in;
  if (R (p, STATE) != RX || r->receiving)
    return;
  while ((in = sd->air->hear (sd, r->heard_from, R (p, FREQUENCY) & 0x7f, R (p, MODE))))
    {
      int i;
      r->heard_from = in->start + 1;
      r->damage = sd->air->damage (in);
      if (r->damage == 2)
        continue;
      for (i = 0; i < 8; i++)
        if (R (p, RXADDRESSES) >> i & 1 && logical_address (p, i) == in->address)
          break;
      if (i == 8)
        continue;
      R (p, RXMATCH) = i;
      r->in = *in;
      r->start = in->start;
      r->receiving = 1;
      r->next = TO_ADDRESS;
      sched_at (sd, &r->step, sd->air->to_clock (r->start + address_time (p)) + rx_delay (p));
      return;
    }
  listen_on (p, US (4));
}

static void
radio_bits (bfsim_t *sd, void *arg)
{
  (void)sd;
  nrf_event (arg, EV_BCMATCH);
}

static void
radio_task (nperiph_t *p, uint32_t off)
{
  struct radio *r = p->priv;
  bfsim_t *sd = p->n->sd;
  switch (off)
    {
    case 0x000: enable (p, 1); break;
    case 0x004: enable (p, 0); break;
    case 0x008: start (p); break;
    case 0x00c:                                     /* STOP */
      stop_steps (p);
      if (R (p, STATE) == TX || R (p, STATE) == RX)
        R (p, STATE)--;
      break;
    case 0x010: disable (p); break;
    case 0x014: nrf_event (p, EV_RSSIEND); break;   /* RSSISTART */
    case 0x018: break;
    case 0x01c:                                     /* BCSTART */
      if (R (p, BCC) && (R (p, STATE) == TX || r->receiving))
        sched_in (sd, &r->bits, R (p, BCC) * bit_time (p));
      break;
    case 0x020: sched_cancel (sd, &r->bits); break;
    default: sim_log (sd, "NRF RADIO: task %03x is not modelled", off); break;
    }
}

/* For how long no packet can begin: the ramp-up takes that long.  */
uint64_t
radio_quiet (bfsim_t *sd)
{
  nperiph_t *p = sd->nrf->radio;
  switch (R (p, STATE))
    {
    case TXRU: case TXIDLE: case TX: return 0;
    default: return US (39);
    }
}

int
radio_receiving_to (nperiph_t *p, uint32_t ptr)
{
  struct radio *r = p->priv;
  return r->receiving && r->ptr == ptr;
}

void
radio_reset (nperiph_t *p)
{
  R (p, CRCSTATUS) = 0;
  R (p, MODECNF0) = 0x200;
  R (p, RSSISAMPLE) = 0x7f;
  R (p, 0xffc) = 1;
}

void
radio_stop (nperiph_t *p)
{
  stop_steps (p);
}

void
radio_make (nperiph_t *p)
{
  struct radio *r = calloc (1, sizeof *r);
  p->priv = r;
  p->task = radio_task;
  r->step.fn = radio_step; r->step.arg = p; r->step.name = "radio";
  r->listen.fn = radio_listen; r->listen.arg = p; r->listen.name = "radio-listen";
  r->bits.fn = radio_bits; r->bits.arg = p; r->bits.name = "radio-bits";
  radio_reset (p);
}
