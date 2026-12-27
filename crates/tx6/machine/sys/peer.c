/* The Nordic's side of the serial link for runs of the Blackfin alone: the
   application (handshake, controls, battery, shutdown) or, after a request
   to stay in the bootloader, the Nordic bootloader (reason of the restart,
   firmware update).  It holds the boot key and the supply like the chip.  */
#include "sim.h"
#include "../arm/nrf52.h"
#include <stdarg.h>

enum { NORDIC = 3, BLACKFIN = 1 };
enum { BYTE_TIME = 10 };           /* us, 1 Mbaud */

struct frame
{
  uint64_t when;
  int len;
  uint8_t raw[264];
};

struct peer
{
  bfsim_t *sd;
  int dfu;                         /* the bootloader runs, not the application */
  int target;                      /* of the last restart request: what 0x0d {10} answers */
  int greeted;                     /* the application may send events */
  int leaving;                     /* a shutdown was asked for */
  uint8_t seq;
  uint8_t in[264];
  int n_in;
  int blackfin;     /* speaks for the Blackfin, to an emulated Nordic */
  int alone;        /* there is no emulated Blackfin at all */
  int powered;      /* ... and it would have its supply */
  struct frame out[64];
  unsigned head, tail, pos;
  ev_t tx, second, power;
  int power_step;
  int battery_sent;
  ev_run_t log_tx, log_rx;
  struct { int kind, error; uint32_t got, len, crc_want; uint16_t crc; uint8_t head[64]; } image;
};

static struct peer *peer;

/* The link's check byte: reflected polynomial 0xb2, 0xea added each step.  */
static uint8_t
crc8 (const uint8_t *p, int n)
{
  uint8_t c = 0;
  int i;
  while (n--)
    {
      c ^= *p++;
      for (i = 0; i < 8; i++)
        c = c & 1 ? c >> 1 ^ 0xb2 : c >> 1;
      c ^= 0xea;
    }
  return c;
}

static void
peer_tx (bfsim_t *sd, void *arg)
{
  struct peer *p = arg;
  struct frame *f = &p->out[p->tail % 64];
  if (p->head == p->tail)
    return;
  if (f->when > sd->cycles)
    {
      sched_at (sd, &p->tx, f->when);
      return;
    }
  if (p->alone)
    {
      if (p->powered)
        {
          ev_run_byte (sd, &p->log_tx, "uart1 >", f->raw[p->pos]);
          nrf_uarte_rx_byte (sd->nrf, f->raw[p->pos]);
        }
    }
  else if (!sd->bf_powered)
    ;
  else if (p->blackfin)
    uart_inject_tx (sd, 1, f->raw[p->pos]);
  else
    uart_inject_rx (sd, 1, f->raw[p->pos]);
  if (++p->pos == (unsigned)f->len)
    {
      p->pos = 0;
      p->tail++;
    }
  if (p->head != p->tail)
    sched_in (sd, &p->tx, US (BYTE_TIME));
}

/* Room for a frame, or NULL.  */
static struct frame *
peer_room (struct peer *p)
{
  if (p->head - p->tail != 64)
    return &p->out[p->head % 64];
  sim_log (p->sd, "peer: too many messages waiting");
  return NULL;
}

/* The frame there goes after the ones before it.  */
static void
peer_goes (struct peer *p, struct frame *f, uint64_t delay)
{
  f->when = p->sd->cycles + delay;
  if (p->head != p->tail && p->out[(p->head - 1) % 64].when > f->when)
    f->when = p->out[(p->head - 1) % 64].when;
  p->head++;
  if (!p->tx.armed)
    sched_at (p->sd, &p->tx, f->when);
}

static void
peer_frame (struct peer *p, uint64_t delay, int dst, uint8_t id, const uint8_t *data, int len)
{
  uint8_t body[262];
  struct frame *f = peer_room (p);
  int i, code = 0, n = 1;
  if (!f)
    return;
  body[0] = (p->blackfin ? BLACKFIN : NORDIC) << 4 | dst;
  body[1] = p->seq++;
  body[2] = id;
  body[3] = len;
  memcpy (body + 4, data, len);
  body[4 + len] = crc8 (body, 4 + len);
  /* COBS: at most 254 bytes, so one code byte is enough for each block.  */
  for (i = 0; i < len + 5; i++)
    if (body[i])
      f->raw[n++] = body[i];
    else
      {
        f->raw[code] = n - code;
        code = n++;
      }
  f->raw[code] = n - code;
  f->raw[n++] = 0;
  f->len = n;
  peer_goes (p, f, delay);
}

/* Bytes of the wire as they are, for frames with faults.  */
void
peer_wire (const uint8_t *bytes, int len)
{
  struct frame *f = peer_room (peer);
  if (!f || !len)
    return;
  if (len > (int)sizeof f->raw)
    len = sizeof f->raw;
  memcpy (f->raw, bytes, len);
  f->len = len;
  peer_goes (peer, f, 0);
}

void
peer_send (bfsim_t *sd, uint64_t delay, uint8_t id, const uint8_t *data, int len)
{
  (void)sd;
  peer_frame (peer, delay, BLACKFIN, id, data, len);
}

/* A message to the emulated Nordic or to a node behind it, between those of the Blackfin.  */
void
peer_ask (bfsim_t *sd, int node, uint8_t id, const uint8_t *data, int len)
{
  static struct peer *line;
  if (peer && peer->alone)
    line = peer;
  if (!line)
    {
      line = calloc (1, sizeof *line);
      line->sd = sd;
      line->blackfin = 1;
      line->tx.fn = peer_tx; line->tx.arg = line; line->tx.name = "ask-tx";
    }
  peer_frame (line, 0, node ? node : NORDIC, id, data, len);
}

/* An event of the controls: only between the greeting and the end.  */
static void
peer_event (uint8_t id, const uint8_t *data, int len)
{
  if (peer->greeted && !peer->leaving && peer->sd->bf_powered)
    peer_send (peer->sd, 0, id, data, len);
}

void
peer_button (int index, int down)
{
  uint8_t d[2] = { index, down };
  if (!peer->dfu)
    peer_event (0x58, d, 2);
  else if (peer->sd->bf_powered)
    peer_send (peer->sd, 0, 0x58, d, 2);
}

void
peer_jack (int index, int in)
{
  uint8_t d[2] = { index, in };
  if (!peer->dfu)
    peer_event (0x59, d, 2);
}

void
peer_knobs (void)
{
  if (!peer->dfu)
    peer_event (0x5a, g_input.knob, 24);
}

void
peer_encoder (int steps, int speed)
{
  uint8_t d[2] = { steps, speed };
  if (!peer->dfu)
    peer_event (0x5b, d, 2);
}

void
peer_battery (void)
{
  uint8_t d[9] = { 1, g_input.percent, g_input.temp, g_input.milliamp >> 8, g_input.milliamp,
                   g_input.millivolt >> 8, g_input.millivolt, g_input.supply, !g_input.power_switch && g_input.supply };
  if (!peer->dfu)
    peer_event (0x37, d, 9);
}

static void
peer_second (bfsim_t *sd, void *arg)
{
  peer_battery ();
  sched_in (sd, &((struct peer *)arg)->second, MS (1000));
}

/* ---- supply and boot key ---- */

enum { OFF_NOW, KEY_UP, ON_AGAIN };

static void
peer_power (bfsim_t *sd, void *arg)
{
  struct peer *p = arg;
  switch (p->power_step)
    {
    case OFF_NOW:
      bf_power (sd, 0);
      p->greeted = p->leaving = 0;
      p->head = p->tail = p->pos = 0;
      break;
    case ON_AGAIN:
      bf_boot_key (sd, !p->dfu);
      bf_power (sd, 1);
      p->power_step = KEY_UP;
      if (p->dfu)
        sched_in (sd, &p->power, MS (sd->key_ms));
      break;
    case KEY_UP:
      bf_boot_key (sd, 1);
      break;
    }
}

static void
peer_restart (struct peer *p, int dfu)
{
  bfsim_t *sd = p->sd;
  bf_power (sd, 0);
  p->dfu = dfu;
  p->greeted = p->leaving = 0;
  p->head = p->tail = p->pos = 0;
  p->power_step = ON_AGAIN;
  sched_in (sd, &p->power, MS (100));
}

void
peer_switch (int on)
{
  struct peer *p = peer;
  if (!on && p->sd->bf_powered && !p->leaving)
    {
      if (p->greeted)
        {
          p->leaving = 1;
          peer_send (p->sd, 0, 0x5c, NULL, 0);
          /* The answer switches off; without one this does.  */
          p->power_step = OFF_NOW;
          sched_in (p->sd, &p->power, MS (10000));
        }
      else
        {
          p->power_step = OFF_NOW;
          sched_in (p->sd, &p->power, MS (1));
        }
    }
  else if (on && !p->sd->bf_powered)
    {
      p->dfu = 0;
      p->power_step = ON_AGAIN;
      sched_in (p->sd, &p->power, MS (50));
    }
}

/* The supply of the whole unit off and on: the application starts, whatever ran before.  */
void
peer_power_cycle (void)
{
  peer_restart (peer, 0);
}

/* ---- messages from the Blackfin ---- */

static uint16_t
crc16 (uint16_t c, uint8_t b)
{
  int i;
  c ^= (uint16_t)b << 8;
  for (i = 0; i < 8; i++)
    c = c & 0x8000 ? c << 1 ^ 0x1021 : c << 1;
  return c;
}

/* The update of a Nordic image: a header of 64 bytes, then the image.  */
static int
dfu_command (struct peer *p, const uint8_t *d, int len)
{
  int i;
  switch (d[0])
    {
    case 0x02:
      memset (&p->image, 0, sizeof p->image);
      p->image.kind = len > 9 ? d[9] : 0;
      return 1;
    case 0x03:
      for (i = 1; i < len; i++, p->image.got++)
        if (p->image.got < 64)
          p->image.head[p->image.got] = d[i];
        else
          p->image.crc = crc16 (p->image.crc, d[i]);
      return len > 1;
    case 0x05:
      {
        const uint8_t *h = p->image.head;
        uint32_t want = (uint32_t)h[5] << 24 | h[6] << 16 | h[7] << 8 | h[8];
        int good = h[0] == 0xbe && h[1] == 0xef && h[2] == 0xca && h[3] == 0xfe && p->image.got == want + 64
                   && p->image.crc == (h[9] << 8 | h[10]);
        ev_line (p->sd, "nordic image %02x %u bytes %s", p->image.kind, p->image.got, good ? "good" : "bad");
        return good;
      }
    }
  return 0;
}

static void
peer_say (struct peer *p, int dst, uint8_t id, const char *head, int nhead, const char *fmt, ...)
{
  char text[240];
  va_list ap;
  memcpy (text, head, nhead);
  va_start (ap, fmt);
  vsnprintf (text + nhead, sizeof text - nhead, fmt, ap);
  va_end (ap);
  peer_frame (p, US (1000), dst, id, (uint8_t *)text, nhead + (int)strlen (text + nhead));
}

static void
peer_message (struct peer *p, int src, uint8_t id, const uint8_t *d, int len)
{
  bfsim_t *sd = p->sd;
  uint8_t ok[2] = { 0x54, p->target };
  switch (id)
    {
    case 0x01:
      peer_frame (p, US (1000), src, 0x02, d, len);
      return;
    case 0x05:
      if (p->dfu)
        peer_frame (p, US (1000), src, 0x06, (const uint8_t *)"\x40", 1);
      else
        {
          uint8_t storage = !g_input.power_switch;
          peer_frame (p, MS (15), src, 0x5e, &storage, 1);
          p->greeted = 1;
          peer_frame (p, MS (32), BLACKFIN, 0x5a, g_input.knob, 24);
          sched_in (sd, &p->second, MS (100));
          for (int i = 0; i < 7; i++)
            if (g_input.jack[i])
              peer_frame (p, MS (32), BLACKFIN, 0x59, (uint8_t[2]) { i, 1 }, 2);
        }
      return;
    case 0x09:
      if (p->dfu)
        peer_say (p, src, 0x0a, "", 0, "mode:bootloader;product:TX-6;sw_version:1.3.1+0;bl_version:1000.2.8+0;boot_slot:1");
      else
        peer_say (p, src, 0x0a, "", 0, "mode:normal;product:TX-6;sw_version:1.3.1+0");
      return;
    case 0x0d:
      if (len && d[0] == 0xee)
        {
          p->target = len > 1 ? d[1] & 7 : 0;
          peer_restart (p, 1);
        }
      else if (len && d[0] == 0x10)
        peer_frame (p, US (1000), src, 0x0e, ok, p->dfu ? 2 : 1);
      else if (p->dfu && len && d[0] == 0x18)
        peer_restart (p, 0);
      else if (p->dfu)
        {
          uint8_t r = len && dfu_command (p, d, len) ? 0x54 : 0x84;
          peer_frame (p, US (1000), src, 0x0e, &r, 1);
        }
      return;
    case 0x5c:
      p->power_step = OFF_NOW;
      sched_in (sd, &p->power, MS (20));
      return;
    case 0x02: case 0x06: case 0xa0:
      return;
    }
  if (p->dfu)
    peer_say (p, src, 0x04, "\0\0\0\0", 4, "unknown command 0x%02x", id);
}

/* The Blackfin's side for a Nordic alone: it greets, answers pings and agrees
   to its shutdown; everything else comes from the script (ask).  */
static void
alone_message (struct peer *p, int src, uint8_t id, const uint8_t *d, int len)
{
  if (id == 0x01)
    peer_frame (p, US (1000), src, 0x02, d, len);
  else if (id == 0x5c)
    peer_frame (p, MS (5), NORDIC, 0x5c, NULL, 0);
}

static void
alone_second (bfsim_t *sd, void *arg)
{
  struct peer *p = arg;
  (void)sd;
  if (p->powered)
    peer_frame (p, 0, NORDIC, 0x05, NULL, 0);
}

static void
alone_power (bfsim_t *sd, int on)
{
  struct peer *p = peer;
  if (on == p->powered)
    return;
  ev_line (sd, on ? "power on" : "power off");
  p->powered = on;
  p->head = p->tail = p->pos = 0;
  sched_cancel (sd, &p->tx);
  if (on)
    sched_in (sd, &p->second, MS (300));      /* its start takes about that */
}

static void
peer_byte (bfsim_t *sd, uint8_t b)
{
  struct peer *p = peer;
  uint8_t m[264];
  int i, n = 0;
  if (p->alone)
    ev_run_byte (sd, &p->log_rx, "uart1 <", b);
  if (b)
    {
      if (p->n_in < (int)sizeof p->in)
        p->in[p->n_in++] = b;
      return;
    }
  for (i = 0; i < p->n_in; )
    {
      int code = p->in[i++], k;
      for (k = 1; k < code && i < p->n_in; k++)
        m[n++] = p->in[i++];
      if (code < 0xff && i < p->n_in)
        m[n++] = 0;
    }
  p->n_in = 0;
  if (n < 5 || n != m[3] + 5 || crc8 (m, n - 1) != m[n - 1])
    {
      if (n)
        sim_log (p->sd, "peer: broken message");
      return;
    }
  if (p->alone && (m[0] & 15) == BLACKFIN)
    alone_message (p, m[0] >> 4, m[2], m + 4, m[3]);
  else if (!p->alone && (m[0] & 15) == NORDIC)
    peer_message (p, m[0] >> 4, m[2], m + 4, m[3]);
}

void
peer_init (bfsim_t *sd, int dfu)
{
  peer = calloc (1, sizeof *peer);
  peer->sd = sd;
  peer->dfu = dfu;
  peer->target = 1;                /* as after a start with the key held */
  peer->tx.fn = peer_tx; peer->tx.arg = peer; peer->tx.name = "peer-tx";
  peer->second.fn = peer_second; peer->second.arg = peer; peer->second.name = "peer-second";
  peer->power.fn = peer_power; peer->power.arg = peer; peer->power.name = "peer-power";
  uart_set_tx_hook (sd, 1, peer_byte);
  if (dfu)
    {
      peer->power_step = KEY_UP;
      sched_in (sd, &peer->power, MS (sd->key_ms));
    }
}

void
peer_alone (bfsim_t *sd)
{
  peer = calloc (1, sizeof *peer);
  peer->sd = sd;
  peer->blackfin = peer->alone = 1;
  peer->tx.fn = peer_tx; peer->tx.arg = peer; peer->tx.name = "peer-tx";
  peer->second.fn = alone_second; peer->second.arg = peer; peer->second.name = "peer-greeting";
  nrf_set_uart_tx (sd->nrf, peer_byte);
  nrf_set_rails_hook (sd->nrf, alone_power);
}
