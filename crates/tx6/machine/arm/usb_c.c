/* The USB-C socket: its port controller, a FUSB302B, with VBUS and the two CC
   pins, and whoever is plugged in: a source or a sink, with or without power
   delivery messages.

   The other end answers by itself what a well-behaved one answers and offers
   or requests the power; the script lets it say anything else.  Both images of
   the Nordic meet the same partner, so what counts is that it reacts to what
   they do in the times of the specification, not that it is complete.

   Not modelled: the levels of the CC pins during a message, the power that the
   chip itself needs, a cable with a chip that answers.  */
#include "usb_c.h"
#include "nrf52.h"
#include "nrf52_parts.h"
#include <ctype.h>

/* ---- registers ---- */

enum
{
  R_ID = 0x01, R_SWITCHES0 = 0x02, R_SWITCHES1 = 0x03, R_MEASURE = 0x04, R_CONTROL0 = 0x06, R_CONTROL1 = 0x07,
  R_CONTROL2 = 0x08, R_CONTROL3 = 0x09, R_MASK = 0x0a, R_POWER = 0x0b, R_RESET = 0x0c, R_MASKA = 0x0e, R_MASKB = 0x0f,
  R_STATUS0A = 0x3c, R_STATUS1A = 0x3d, R_INTA = 0x3e, R_INTB = 0x3f, R_STATUS0 = 0x40, R_STATUS1 = 0x41, R_INT = 0x42,
  R_FIFO = 0x43, REGS
};

/* interrupts */
enum { I_LEVEL = 0x01, I_COLLISION = 0x02, I_CHECKED = 0x10, I_COMPARATOR = 0x20, I_ACTIVITY = 0x40, I_VBUS = 0x80 };
enum { IA_HARD_RESET = 0x01, IA_SENT = 0x04, IA_HARD_SENT = 0x08, IA_NOT_SENT = 0x10, IA_TOGGLED = 0x40 };
enum { IB_ACKNOWLEDGED = 0x01 };

enum { FIFO_SIZE = 80 };

enum pull { OPEN, RA, RD, RP_USB, RP_1500, RP_3000 };

/* message types */
enum
{
  GOOD = 1, ACCEPT = 3, REJECT = 4, READY = 6, GET_SOURCE = 7, GET_SINK = 8, SWAP_DATA = 9, SWAP_POWER = 10,
  SWAP_CABLE = 11, WAIT = 12, SOFT_RESET = 13,
  SOURCE_CAPS = 1, REQUEST = 2, SINK_CAPS = 4, VENDOR = 15
};

struct message { int type, objects; uint32_t object[7]; };

/* What the other end does later.  */
enum job { SEND, VBUS, PULL, CAPS, AGAIN, SWAPPED };
struct later { uint64_t when; enum job what; int value; struct message m; };

static struct
{
  struct nrf *n;
  uint8_t r[REGS];
  uint8_t last_status;
  uint8_t rx[FIFO_SIZE + 48];
  int rx_n;
  uint8_t tx[64];
  int tx_n, tx_bytes;           /* bytes that the last token announced */
  int tx_to;                    /* 0 the other end, 1, 2 the cable's ends, -1 nothing sensible */
  int s_tokens[4], s_n;
  uint64_t busy_until;          /* the line */
  ev_t tx_ev, toggle_ev, partner_ev, vbus_ev;
  int boost;                    /* the unit's own 5 V: on, and what is there */
  int boost_mv;

  /* the other end */
  int plugged, source, pd, pin, both, ra, silent, host, dual, wants_ma;
  enum pull rp;
  unsigned vendor;
  int collisions;
  int vbus_mv;                  /* what it drives */
  uint32_t gives[7];
  int n_gives;
  int tx_id, rx_id;             /* rx_id -1: none yet */
  int seen_ms, up;              /* the unit's pull-down for so long; VBUS follows */
  int caps_left, asked;
  int swapping;                 /* the unit goes first */
  struct later later[24];
  int n_later;
} S;

static void changed (void);
static void partner_kick (void);

static int
vbus (void)
{
  int mv = S.vbus_mv > S.boost_mv ? S.vbus_mv : S.boost_mv;
  if (S.n && S.n->bare_supply && mv < 5000)
    mv = 5000;
  return mv;
}

static enum pull
at_pin (int pin)
{
  if (!S.plugged)
    return OPEN;
  if (pin == S.pin || S.both)
    return S.source ? S.rp : RD;
  return S.ra ? RA : OPEN;
}

/* The voltage of a CC pin with both ends' pulls.  */
static int
cc_mv (int pin)
{
  static const int source_ua[4] = { 0, 80, 180, 330 };
  int up = S.r[R_SWITCHES0] & (pin == 1 ? 0x40 : 0x80), down = S.r[R_SWITCHES0] & (pin == 1 ? 1 : 2);
  int ua = source_ua[S.r[R_CONTROL0] >> 2 & 3];
  switch (at_pin (pin))
    {
    case RA: return up ? ua : 0;
    case RD: return up ? ua * 51 / 10 : 0;
    case RP_USB: return down ? 410 : 3300;
    case RP_1500: return down ? 920 : 3300;
    case RP_3000: return down ? 1680 : 3300;
    default: return up ? 3300 : 0;
    }
}

static int
measured_pin (void)
{
  int s = S.r[R_SWITCHES0] >> 2 & 3;
  return s == 1 ? 1 : s == 2 ? 2 : 0;
}

static uint8_t
status0 (void)
{
  int pin = measured_pin (), step = S.r[R_MEASURE] & 0x3f, mv = pin ? cc_mv (pin) : 0;
  uint8_t v = 0;
  if (S.r[R_POWER] & 4)
    {
      if (S.r[R_MEASURE] & 0x40 ? vbus () > (step + 1) * 420 : mv > (step + 1) * 42)
        v |= 0x20;
      if (mv >= 200)
        v |= mv < 660 ? 1 : mv < 1230 ? 2 : 3;
    }
  if (vbus () > 4000)
    v |= 0x80;
  if (S.n->sd->cycles < S.busy_until)
    v |= 0x40;
  return v;
}

static void
interrupt_line (void)
{
  int on = !(S.r[R_CONTROL0] & 0x20) && ((S.r[R_INT] & ~S.r[R_MASK]) || (S.r[R_INTA] & ~S.r[R_MASKA])
                                         || (S.r[R_INTB] & ~S.r[R_MASKB]));
  nrf_gpio_set_input (S.n, 0, 31, !on);
}

/* While it toggles it finds a source or a sink within some milliseconds.  */
static int
toggle_finds (void)
{
  int mode = S.r[R_CONTROL2] >> 1 & 3, pin;
  for (pin = 1; pin <= 2; pin++)
    {
      enum pull at = at_pin (pin);
      if ((mode == 1 || mode == 3) && (at == RD || (at == RA && !(S.r[R_CONTROL2] & 0x20))))
        return pin;
      if ((mode == 1 || mode == 2) && at >= RP_USB)
        return 4 + pin;
    }
  return 0;
}

static void
toggle_event (bfsim_t *sd, void *arg)
{
  int found = toggle_finds ();
  (void)arg;
  if (!(S.r[R_CONTROL2] & 1) || !found)
    return;
  S.r[R_STATUS1A] = (S.r[R_STATUS1A] & ~0x38) | found << 3;
  S.r[R_INTA] |= IA_TOGGLED;
  interrupt_line ();
}

/* After any change: comparators, toggling, the line to the Nordic.  */
static void
changed (void)
{
  uint8_t now = status0 (), diff = now ^ S.last_status;
  S.last_status = now;
  if (diff & 0x03)
    S.r[R_INT] |= I_LEVEL;
  if (diff & 0x20)
    S.r[R_INT] |= I_COMPARATOR;
  if (diff & 0x80)
    S.r[R_INT] |= I_VBUS;
  if (diff & 0x40)
    S.r[R_INT] |= I_ACTIVITY;
  if ((S.r[R_CONTROL2] & 1) && !(S.r[R_STATUS1A] & 0x38) && toggle_finds () && !S.toggle_ev.armed)
    sched_in (S.n->sd, &S.toggle_ev, MS (5));
  interrupt_line ();
}

static void
vbus_changed (void)
{
  nrf_input_socket (S.n, vbus () > 4000);
  changed ();
}

/* ---- the line ---- */

/* At 300 kbit/s, five bits for four, with preamble, frame and check sum.  */
static uint64_t
on_the_line (int bytes)
{
  return US ((64 + 20 + 10 * bytes + 40 + 5) * 10 / 3);
}

static void
show (const char *who, const uint8_t *p, int n, const char *how)
{
  char text[80];
  int i;
  for (i = 0; i < n && i < 30; i++)
    sprintf (text + 2 * i, "%02x", p[i]);
  text[2 * i] = 0;
  ev_line (S.n->sd, "nordic usb-c %s %s%s", who, text, how);
}

static void
into_fifo (int to, const uint8_t *p, int n)
{
  if (S.rx_n + n + 5 > FIFO_SIZE)
    return;
  S.rx[S.rx_n++] = to == 0 ? 0xe0 : to == 1 ? 0xc0 : 0xa0;
  memcpy (S.rx + S.rx_n, p, n);
  S.rx_n += n;
  memset (S.rx + S.rx_n, 0, 4);
  S.rx_n += 4;
}

static int
header_of (int type, int objects, int id)
{
  return type | S.host << 5 | 1 << 6 | S.source << 8 | id << 9 | objects << 12;
}

static void unit_says (const uint8_t *p, int n);

/* The unit's message has left, or nobody heard it.  */
static void
tx_over (bfsim_t *sd, void *arg)
{
  int heard = S.plugged && S.pd && !S.silent && S.tx_to == 0 && S.tx_n >= 2 && (S.r[R_SWITCHES1] & 3) == S.pin;
  uint8_t good[2];
  (void)arg;
  if (S.collisions)
    {
      S.collisions--;
      S.r[R_INT] |= I_COLLISION;
      show ("collision", S.tx, S.tx_n, "");
    }
  else if (heard)
    {
      int id = S.tx[1] >> 1 & 7, h = header_of (GOOD, 0, id);
      good[0] = h;
      good[1] = h >> 8;
      into_fifo (0, good, 2);
      S.r[R_INT] |= I_CHECKED;
      S.r[R_INTA] |= IA_SENT;
      show ("unit", S.tx, S.tx_n, "");
      unit_says (S.tx, S.tx_n);
    }
  else
    {
      S.r[R_INTA] |= IA_NOT_SENT;
      show ("unit", S.tx, S.tx_n, S.tx_to == 0 ? " unheard" : S.tx_to == 1 ? " cable" : " cable far");
    }
  S.tx_n = 0;
  S.busy_until = 0;
  changed ();
}

static void
transmit (void)
{
  int heard = S.plugged && S.pd && !S.silent && S.tx_to == 0 && (S.r[R_SWITCHES1] & 3) == S.pin;
  int tries = heard || S.collisions || !(S.r[R_CONTROL3] & 1) ? 1 : 1 + (S.r[R_CONTROL3] >> 1 & 3);
  uint64_t time = tries * (on_the_line (S.tx_n) + US (100) + on_the_line (2));
  if (S.tx_ev.armed)
    return;
  S.busy_until = S.n->sd->cycles + time;
  sched_in (S.n->sd, &S.tx_ev, time);
}

static void
token (uint8_t v)
{
  if (S.tx_bytes)
    {
      if (S.tx_n < (int)sizeof S.tx)
        S.tx[S.tx_n++] = v;
      S.tx_bytes--;
      return;
    }
  if ((v & 0xe0) == 0x80)
    S.tx_bytes = v & 0x1f;
  else if (v == 0x12 || v == 0x13 || v == 0x1b)
    {
      static const int frame[3][4] = { { 0x12, 0x12, 0x12, 0x13 }, { 0x12, 0x12, 0x1b, 0x1b }, { 0x12, 0x1b, 0x12, 0x1b } };
      int i;
      S.s_tokens[S.s_n++ & 3] = v;
      if (S.s_n & 3)
        return;
      S.tx_to = -1;
      for (i = 0; i < 3; i++)
        if (!memcmp (frame[i], S.s_tokens, sizeof S.s_tokens))
          S.tx_to = i;
      S.tx_n = 0;
    }
  else if (v == 0xa1)
    transmit ();
}

/* ---- the unit's side of the bus ---- */

static void
defaults (void)
{
  memset (S.r, 0, sizeof S.r);
  S.r[R_ID] = 0x91;
  S.r[R_SWITCHES0] = 0x03;
  S.r[R_SWITCHES1] = 0x20;
  S.r[R_MEASURE] = 0x31;
  S.r[0x05] = 0x60;
  S.r[R_CONTROL0] = 0x24;
  S.r[R_CONTROL2] = 0x02;
  S.r[R_CONTROL3] = 0x06;
  S.r[R_POWER] = 0x01;
  S.rx_n = S.tx_n = S.tx_bytes = S.s_n = 0;
}

static void hard_reset_from_unit (void);

void
usb_c_write (uint8_t reg, uint8_t v)
{
  if (reg == R_FIFO)
    {
      token (v);
      return;
    }
  if (reg >= R_STATUS0A)
    return;
  if (reg == R_RESET)
    {
      if (v & 1)
        defaults ();
      if (v & 2)
        S.rx_n = S.tx_n = S.tx_bytes = S.s_n = 0;
      changed ();
      return;
    }
  if (reg == R_CONTROL2 && !(v & 1))
    {
      S.r[R_STATUS1A] &= ~0x38;
      sched_cancel (S.n->sd, &S.toggle_ev);
    }
  S.r[reg] = v;
  if (reg == R_CONTROL0)
    {
      if (v & 0x40)
        S.tx_n = S.tx_bytes = S.s_n = 0;
      else if (v & 1)
        transmit ();
      S.r[reg] &= ~0x41;
    }
  if (reg == R_CONTROL1 && (v & 4))
    {
      S.rx_n = 0;
      S.r[reg] &= ~4;
    }
  if (reg == R_CONTROL3 && (v & 0x40))
    {
      S.r[reg] &= ~0x40;
      hard_reset_from_unit ();
    }
  changed ();
}

uint8_t
usb_c_read (uint8_t reg)
{
  uint8_t v;
  if (reg == R_FIFO)
    {
      if (!S.rx_n)
        return 0;
      v = S.rx[0];
      memmove (S.rx, S.rx + 1, --S.rx_n);
      return v;
    }
  if (reg == R_STATUS0)
    return status0 ();
  if (reg == R_STATUS1)
    return (S.rx_n ? 0 : 0x20) | (S.tx_n ? 0 : 0x08);
  if (reg >= REGS)
    return 0;
  v = S.r[reg];
  if (reg == R_INT || reg == R_INTA || reg == R_INTB)
    {
      S.r[reg] = 0;
      interrupt_line ();
    }
  return v;
}

/* ---- the other end ---- */

static void
later (int ms, enum job what, int value, const struct message *m)
{
  struct later *l;
  if (S.n_later == (int)(sizeof S.later / sizeof S.later[0]))
    return;
  l = &S.later[S.n_later++];
  memset (l, 0, sizeof *l);
  l->when = S.n->sd->cycles + MS (ms);
  l->what = what;
  l->value = value;
  if (m)
    l->m = *m;
  partner_kick ();
}

static void
say (int ms, int type)
{
  struct message m = { type, 0, { 0 } };
  later (ms, SEND, 0, &m);
}

static void
say_with (int ms, int type, int n, const uint32_t *object)
{
  struct message m = { type, n, { 0 } };
  memcpy (m.object, object, n * sizeof *object);
  later (ms, SEND, 0, &m);
}

static void
forget_jobs (void)
{
  S.n_later = 0;
}

static void
partner_starts (void)
{
  S.tx_id = 0;
  S.rx_id = -1;
  S.asked = 0;
  S.swapping = 0;
}

static void
partner_kick (void)
{
  uint64_t first = 0;
  int i;
  for (i = 0; i < S.n_later; i++)
    if (!first || S.later[i].when < first)
      first = S.later[i].when;
  sched_cancel (S.n->sd, &S.partner_ev);
  if (first)
    sched_at (S.n->sd, &S.partner_ev, first > S.n->sd->cycles ? first : S.n->sd->cycles + 1);
}

/* The unit takes messages from this pin.  */
static int
unit_hears (void)
{
  return S.plugged && S.pd && !S.silent && measured_pin () == S.pin && (S.r[R_POWER] & 2) && (S.r[R_SWITCHES1] & 4);
}

static void
partner_sends (const struct message *m)
{
  uint8_t p[30];
  int n = 0, i, h = header_of (m->type, m->objects, S.tx_id), heard = unit_hears ();
  p[n++] = h;
  p[n++] = h >> 8;
  for (i = 0; i < 4 * m->objects; i++)
    p[n++] = m->object[i / 4] >> 8 * (i % 4);
  show ("other", p, n, heard ? "" : " unheard");
  if (!heard)
    {
      if (m->type == SOURCE_CAPS && m->objects && S.caps_left-- > 0)
        later (150, CAPS, 0, NULL);
      return;
    }
  S.tx_id = (S.tx_id + 1) & 7;
  if (!m->objects && (m->type == SWAP_POWER || m->type == SWAP_DATA || m->type == SOFT_RESET))
    S.asked = m->type;
  if (m->type == SOFT_RESET && !m->objects)
    {
      S.tx_id = 1;
      S.rx_id = -1;
    }
  S.r[R_INTB] |= IB_ACKNOWLEDGED;
  if (S.r[R_CONTROL3] & 0x20)                   /* a test: acknowledged, not kept */
    return;
  into_fifo (0, p, n);
  S.r[R_INT] |= I_CHECKED | I_ACTIVITY;
}

static void
partner_job (const struct later *l)
{
  switch (l->what)
    {
    case SEND:
      partner_sends (&l->m);
      break;
    case VBUS:
      S.vbus_mv = l->value;
      vbus_changed ();
      break;
    case PULL:
      S.source = l->value;
      break;
    case CAPS:
      if (S.source && S.pd)
        {
          struct message m = { SOURCE_CAPS, S.n_gives, { 0 } };
          memcpy (m.object, S.gives, sizeof S.gives);
          partner_sends (&m);
        }
      break;
    case SWAPPED:
      S.tx_id = 0;
      S.rx_id = -1;
      S.swapping = 0;
      break;
    case AGAIN:         /* is the unit there as a sink?  Then the 5 V follow. */
      if (!S.source || S.up)
        break;
      if ((S.r[R_SWITCHES0] & (S.pin == 1 ? 1 : 2)) && !(S.r[R_CONTROL2] & 1))
        S.seen_ms += 5;
      else
        S.seen_ms = 0;
      if (S.seen_ms < 100)
        {
          later (5, AGAIN, 0, NULL);
          break;
        }
      S.up = 1;
      later (20, VBUS, 5000, NULL);
      if (S.pd)
        {
          S.caps_left = 50;
          later (170, CAPS, 0, NULL);
        }
      break;
    }
}

static void
partner_event (bfsim_t *sd, void *arg)
{
  uint64_t now = sd->cycles;
  int i;
  (void)arg;
  for (i = 0; i < S.n_later; i++)
    if (S.later[i].when <= now)
      {
        struct later l = S.later[i];
        if (now < S.busy_until && (l.what == SEND || l.what == CAPS))
          {
            S.later[i].when = S.busy_until + US (200);
            continue;
          }
        memmove (&S.later[i], &S.later[i + 1], (--S.n_later - i) * sizeof l);
        partner_job (&l);
        i = -1;
        if (now < S.busy_until)
          break;
      }
  changed ();
  partner_kick ();
}

/* What a unit like this one says of itself, or another vendor's product.  */
static void
vendor_answer (const uint32_t *o, int n)
{
  int command = o[0] & 0x1f;
  uint32_t yes = (o[0] & ~0xc0u) | 0x40, no = (o[0] & ~0xc0u) | 0x80;
  if (!(o[0] & 0x8000) || (o[0] & 0xc0))
    return;                             /* not structured, or an answer */
  if (command == 0x10 && S.vendor == 0x2367 && o[0] >> 16 == S.vendor)
    {
      /* what a unit of the same kind says: product, number, supply */
      uint32_t a[4] = { yes, 0x1c, 0x12345678, 0x0200c800 };
      say_with (5, VENDOR, 4, a);
      return;
    }
  if (!S.vendor || command > 3 || command < 1)
    {
      say_with (5, VENDOR, 1, &no);
      return;
    }
  if (command == 1)
    {
      uint32_t a[5] = { yes, 0xd4000000u | S.vendor, 0, 0x001c0000, 0 };
      say_with (5, VENDOR, 4, a);
    }
  else if (command == 2)
    {
      uint32_t a[2] = { yes, S.vendor << 16 };
      say_with (5, VENDOR, 2, a);
    }
  else
    {
      uint32_t a[2] = { yes, 1 };
      say_with (5, VENDOR, 2, a);
    }
}

static void
unit_says (const uint8_t *p, int n)
{
  int h = p[0] | p[1] << 8, type = h & 0x1f, objects = h >> 12 & 7, id = h >> 9 & 7, i;
  static const uint32_t sink = 0x2401900a;
  uint32_t o[7] = { 0 };
  for (i = 0; i < 4 * objects && 2 + i < n; i++)
    o[i / 4] |= (uint32_t)p[2 + i] << 8 * (i % 4);
  if (type == GOOD && !objects)
    return;
  if (type == SOFT_RESET && !objects)
    {
      forget_jobs ();
      S.tx_id = 0;
      S.rx_id = id;
      S.asked = 0;
      say (3, ACCEPT);
      if (S.source)
        later (20, CAPS, 0, NULL);
      return;
    }
  if (id == S.rx_id)
    return;                             /* the last one again */
  S.rx_id = id;
  if (objects)
    switch (type)
      {
      case SOURCE_CAPS:
        if (!S.source)
          {
            int gives = o[0] & 0x3ff, ma10 = S.wants_ma / 10 < gives ? S.wants_ma / 10 : gives;
            uint32_t request = 1u << 28 | 1u << 25 | (S.wants_ma / 10 > gives ? 1u << 26 : 0) | ma10 << 10 | ma10;
            say_with (4, REQUEST, 1, &request);
          }
        break;
      case REQUEST:
        if (S.source)
          {
            say (3, ACCEPT);
            say (35, READY);
          }
        break;
      case VENDOR:
        vendor_answer (o, objects);
        break;
      }
  else
    switch (type)
      {
      case ACCEPT:
        if (S.asked == SWAP_DATA)
          S.host = !S.host;
        else if (S.asked == SWAP_POWER && S.source)
          {
            later (25, VBUS, 0, NULL);
            later (30, PULL, 0, NULL);
            say (32, READY);
            S.swapping = 1;
          }
        else if (S.asked == SWAP_POWER)
          S.swapping = 1;
        else if (S.asked == SOFT_RESET && S.source)
          later (10, CAPS, 0, NULL);
        S.asked = 0;
        break;
      case REJECT:
      case WAIT:
        S.asked = 0;
        break;
      case READY:
        if (!S.swapping)
          break;
        if (S.source || S.vbus_mv || S.boost)
          later (1, SWAPPED, 0, NULL);          /* the unit gives the 5 V now */
        else
          {
            later (3, PULL, 1, NULL);
            later (10, VBUS, 5000, NULL);
            say (30, READY);
            later (32, SWAPPED, 0, NULL);
            S.caps_left = 50;
            later (180, CAPS, 0, NULL);
          }
        break;
      case GET_SOURCE:
        if (S.source || S.dual)
          say_with (3, SOURCE_CAPS, S.n_gives, S.gives);
        else
          say (3, REJECT);
        break;
      case GET_SINK:
        if (!S.source || S.dual)
          say_with (3, SINK_CAPS, 1, &sink);
        else
          say (3, REJECT);
        break;
      case SWAP_DATA:
        say (3, S.dual ? ACCEPT : REJECT);
        if (S.dual)
          S.host = !S.host;
        break;
      case SWAP_POWER:
        say (3, S.dual ? ACCEPT : REJECT);
        if (S.dual)
          S.swapping = 1;
        if (S.dual && S.source)
          {
            later (28, VBUS, 0, NULL);
            later (33, PULL, 0, NULL);
            say (35, READY);
          }
        break;
      case SWAP_CABLE:
        say (3, REJECT);
        break;
      }
}

/* A source takes its 5 V away and starts again; a sink waits.  */
static void
partner_resets (void)
{
  forget_jobs ();
  partner_starts ();
  S.host = S.source;
  if (!S.source)
    return;
  later (30, VBUS, 0, NULL);
  later (760, VBUS, 5000, NULL);
  if (S.pd)
    {
      S.caps_left = 50;
      later (910, CAPS, 0, NULL);
    }
}

static void
hard_reset_from_unit (void)
{
  ev_line (S.n->sd, "nordic usb-c unit resets");
  S.r[R_INTA] |= IA_HARD_SENT;
  S.rx_n = 0;
  if (S.plugged && S.pd)
    partner_resets ();
}

/* ---- the unit's 5 V ---- */

static void
boost_event (bfsim_t *sd, void *arg)
{
  (void)sd;
  (void)arg;
  S.boost_mv = S.boost ? 5100 : 0;
  vbus_changed ();
}

void
usb_c_boost (int on)
{
  if (on == S.boost)
    return;
  S.boost = on;
  sched_cancel (S.n->sd, &S.vbus_ev);
  sched_in (S.n->sd, &S.vbus_ev, on ? MS (3) : MS (15));
}

int
usb_c_vbus (void)
{
  return vbus ();
}

/* ---- the script ---- */

static int
hex (const char *w, uint32_t *v)
{
  char *end;
  *v = strtoull (w, &end, 16);
  return isxdigit ((unsigned char)w[0]) && !*end;
}

static void
unplug (void)
{
  S.plugged = 0;
  S.vbus_mv = 0;
  forget_jobs ();
  partner_starts ();
  vbus_changed ();
  partner_kick ();
}

/* "MA" at 5 V or "MA@MV".  */
static int
offer (const char *w, uint32_t *object)
{
  char *end;
  long long ma = strtoll (w, &end, 10), mv = 5000;
  if (!isdigit ((unsigned char)w[0]) || (*end && *end != '@'))
    return 0;
  if (*end)
    mv = strtoll (end + 1, &end, 10);
  *object = (uint32_t)(mv / 50 << 10 | ma / 10);
  return !*end;
}

static int
plug (int run, int n, char **w)
{
  int i, source = 0, pd = 0, pin = 1, both = 0, ra = 0, dual = 0, wants = 100, n_gives = 0;
  enum pull rp = RP_USB;
  uint32_t vendor = 0, gives[7] = { 0 };
  if (n < 1 || (strcmp (w[0], "source") && strcmp (w[0], "sink") && strcmp (w[0], "cable")))
    return 0;
  source = w[0][1] == 'o';
  for (i = 1; i < n; i++)
    if (!strcmp (w[i], "pd"))
      pd = 1;
    else if (!strcmp (w[i], "flipped"))
      pin = 2;
    else if (!strcmp (w[i], "both"))
      both = 1;
    else if (!strcmp (w[i], "ra"))
      ra = 1;
    else if (!strcmp (w[i], "dual"))
      dual = 1;
    else if (!strcmp (w[i], "1500") && source)
      rp = RP_1500;
    else if (!strcmp (w[i], "3000") && source)
      rp = RP_3000;
    else if (!strcmp (w[i], "vendor") && i + 1 < n && hex (w[i + 1], &vendor))
      i++;
    else if (!strcmp (w[i], "wants") && i + 1 < n && isdigit ((unsigned char)w[i + 1][0]))
      wants = atoi (w[++i]);
    else if (!strcmp (w[i], "gives"))
      while (i + 1 < n && n_gives < 7 && offer (w[i + 1], &gives[n_gives]))
        n_gives++, i++;
    else
      return 0;
  if (!run)
    return 1;
  if (S.plugged)
    unplug ();
  if (!n_gives)
    gives[n_gives++] = 100 << 10 | 300;
  gives[0] |= dual ? 0x2a000000 : 0x08000000;
  S.plugged = 1;
  S.source = source;
  S.host = source;
  S.pd = pd;
  S.pin = pin;
  S.both = both;
  S.ra = ra;
  S.dual = dual;
  S.rp = rp;
  S.vendor = vendor;
  S.wants_ma = wants;
  S.n_gives = n_gives;
  S.silent = 0;
  S.collisions = 0;
  memcpy (S.gives, gives, sizeof gives);
  if (w[0][0] == 'c')
    {
      S.plugged = 1;            /* its chip only: nothing at the other end */
      S.pin = 0;
      S.ra = 1;
    }
  partner_starts ();
  S.up = S.seen_ms = 0;
  if (source)
    later (1, AGAIN, 0, NULL);
  changed ();
  return 1;
}

/* The words behind "typec".  Without run: are they right?  */
int
usb_c_script (struct nrf *n, int count, char **w)
{
  int run = n != NULL, i;
  if (!count)
    return 0;
  if (run)
    {
      char line[128] = "";
      for (i = 0; i < count; i++)
        snprintf (line + strlen (line), sizeof line - strlen (line), " %s", w[i]);
      ev_line (n->sd, "nordic usb-c script%s", line);
    }
  if (!strcmp (w[0], "plug"))
    return plug (run, count - 1, w + 1);
  if (!strcmp (w[0], "unplug") && count == 1)
    {
      if (run)
        unplug ();
      return 1;
    }
  if (!strcmp (w[0], "reset") && count == 1)
    {
      if (run && S.plugged && S.pd)
        {
          S.rx_n = 0;
          S.r[R_INTA] |= IA_HARD_RESET;
          partner_resets ();
          changed ();
        }
      return 1;
    }
  if (!strcmp (w[0], "silent") && count == 2)
    {
      if (run)
        S.silent = !strcmp (w[1], "on");
      return 1;
    }
  if (!strcmp (w[0], "busy") && count == 2)
    {
      if (run)
        S.collisions = atoi (w[1]);
      return 1;
    }
  if (!strcmp (w[0], "vbus") && count == 2)
    {
      if (run)
        {
          S.vbus_mv = atoi (w[1]);
          vbus_changed ();
        }
      return 1;
    }
  if (!strcmp (w[0], "overload") && count == 2)
    {
      if (run)
        nrf_gpio_set_input (n, 0, 23, strcmp (w[1], "on"));    /* the 5 V switch's fault output */
      return 1;
    }
  if (!strcmp (w[0], "say") && count >= 2 && count <= 9)
    {
      struct message m = { atoi (w[1]), count - 2, { 0 } };
      for (i = 2; i < count; i++)
        if (!hex (w[i], &m.object[i - 2]))
          return 0;
      if (run)
        later (0, SEND, 0, &m);
      return m.type > 0 && m.type < 32;
    }
  return 0;
}

void
usb_c_make (struct nrf *n)
{
  S.n = n;
  S.tx_ev.fn = tx_over;
  S.tx_ev.name = "usb-c line";
  S.toggle_ev.fn = toggle_event;
  S.toggle_ev.name = "usb-c toggle";
  S.partner_ev.fn = partner_event;
  S.partner_ev.name = "usb-c partner";
  S.vbus_ev.fn = boost_event;
  S.vbus_ev.name = "usb-c 5 V";
  defaults ();
  partner_starts ();
  S.last_status = status0 ();
}
