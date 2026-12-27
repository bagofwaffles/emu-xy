/* A computer at the other end of the USB cable.  It resets the device, reads
   every descriptor, selects a configuration and works the device's classes:
   mass storage (usb_disk.c), sound (usb_audio.c), MIDI and a serial
   port, and what a phone brings along.  The requests of a script are done one after the other, once a
   configuration is selected.

   The host is written as straight code in a thread of its own.  The thread
   and the emulator take turns: the host runs from an event of the scheduler
   until it waits for time or for the device, so a run repeats exactly.  */
#include "usb.h"
#include <ctype.h>
#include <pthread.h>
#include <stdarg.h>

enum { ADDRESS = 5, CONFIG_MAX = 2048, SERIAL_MS = 5, ANSWER_MS = 10000 };

static struct host
{
  bfsim_t *sd;
  pthread_t thread;
  pthread_mutex_t lock;
  pthread_cond_t turn;
  int hosts_turn, started;
  int listens;                  /* the wait ends early when the device changes */
  int changed;                  /* it did since the last look at it, or during one */
  int idle;                     /* the wait of a computer that has nothing to do (work) */
  ev_t ev;

  int full_speed, configuration;        /* what the script asked for; 0: the first */
  int high, address, suspended;
  uint8_t device[18], config[CONFIG_MAX];
  int config_len;
  int ep_size[2][16];           /* [in][endpoint] of the configuration */
  int midi_in, midi_out, serial_in, serial_out, serial_control;
  int phone_in, phone_out;
  int disk;
  uint8_t sysex[0x4000];        /* a MIDI message, or serial bytes, on their way in */
  int sysex_len;
  uint64_t last_serial;
  int answers;                  /* whole messages that came in */
  int frame_at, frame_id;       /* of the serial frame that is coming in */
} h;

struct request { int argc; char *argv[8]; struct request *next; };
static struct request *requests, **requests_end = &requests;

const struct usb_phone *usb_phone;

static int
phone_listens (void)
{
  return usb_phone ? usb_phone->listens () : 0;
}

static void
phone_start (int in, int out)
{
  if (usb_phone)
    usb_phone->start (in, out);
}

/* ---- taking turns ---- */

static void
give_turn (int to_host)
{
  pthread_mutex_lock (&h.lock);
  h.hosts_turn = to_host;
  pthread_cond_broadcast (&h.turn);
  while (h.hosts_turn == to_host)
    pthread_cond_wait (&h.turn, &h.lock);
  pthread_mutex_unlock (&h.lock);
}

enum { LOOK_MS = 5 };            /* how often a computer looks that has nothing to do */

/* The device changes with every packet of sound, and a change of thread takes
   longer than all the rest.  So what the idle host would see is seen here.  */
static int
nothing_new (bfsim_t *sd)
{
  return h.idle && usb_attached (sd) && !requests && !h.suspended && !h.disk
         && (!h.midi_in || usb_would_nak (sd, h.address, h.midi_in))
         && (!h.serial_in || (!h.sysex_len && usb_would_nak (sd, h.address, h.serial_in)))
         && (!phone_listens () || usb_would_nak (sd, h.address, phone_listens ()));
}

static void
host_event (bfsim_t *sd, void *arg)
{
  (void)arg;
  if (nothing_new (sd))
    {
      sched_in (sd, &h.ev, MS (LOOK_MS));
      h.listens = 1;
      return;
    }
  give_turn (1);
}

static void
wait_for (uint64_t time, int listen)
{
  sched_in (h.sd, &h.ev, time);
  h.listens = listen;
  give_turn (0);
  h.listens = 0;
}

void
usb_sleep (uint64_t time)
{
  wait_for (time, 0);
}

uint64_t
usb_now (void)
{
  return h.sd->cycles;
}

int
usb_has_disk (void)
{
  return h.disk;
}

void
usb_host_changed (bfsim_t *sd)
{
  h.changed = 1;
  if (!h.started || h.hosts_turn || !h.listens)
    return;
  h.listens = 0;
  sched_in (sd, &h.ev, NS (500));
}

/* ---- the event log ---- */

void
usb_say (const char *fmt, ...)
{
  char line[1024];
  va_list ap;
  va_start (ap, fmt);
  vsnprintf (line, sizeof line, fmt, ap);
  va_end (ap);
  ev_line (h.sd, "usb %s", line);
}

void
usb_say_hex (const char *head, const uint8_t *p, int n)
{
  char line[80];
  snprintf (line, sizeof line, "usb %s", head);
  ev_hex (h.sd, h.sd->cycles, line, p, (uint32_t)n);
}

/* ---- transactions ---- */

/* On the wire: a token, the data and a handshake with the gaps between.  */
static uint64_t
wire_time (int len)
{
  return h.high ? NS (600 + (uint64_t)len * 17) : NS (8000 + (uint64_t)len * 670);
}

enum token { SETUP, IN, OUT };

/* One transaction, again and again while the device is busy.  */
static int
transact (enum token what, int ep, struct usb_packet *p, int timeout_ms)
{
  const uint64_t end = h.sd->cycles + MS (timeout_ms);
  int silent = 0;
  for (;;)
    {
      enum usb_answer a;
      if (!usb_attached (h.sd))
        return USB_GONE;
      h.changed = 0;
      a = what == SETUP ? usb_token_setup (h.sd, h.address, p->data)
          : what == IN ? usb_token_in (h.sd, h.address, ep, p) : usb_token_out (h.sd, h.address, ep, p);
      usb_sleep (wire_time (a == USB_ACK ? p->len : 0));
      if (a == USB_ACK)
        return p->len;
      if (a == USB_STALL)
        return USB_STALLED;
      if (a == USB_SILENT && ++silent == 3)
        return USB_TIMEOUT;
      if (h.sd->cycles >= end)
        return USB_TIMEOUT;
      if (!h.changed)           /* what it has done while its answer was on the wire counts too */
        wait_for (end - h.sd->cycles < MS (1) ? end - h.sd->cycles + 1 : MS (1), 1);
    }
}

int
usb_control (const uint8_t setup[8], uint8_t *data)
{
  const int want = setup[6] | setup[7] << 8, in = setup[0] & 0x80;
  struct usb_packet p = { .len = 8 };
  int n = 0, r;
  memcpy (p.data, setup, 8);
  r = transact (SETUP, 0, &p, 10);
  if (r < 0)
    return r;
  while (n < want)
    {
      if (!in)
        {
          p.len = want - n < 64 ? want - n : 64;
          memcpy (p.data, data + n, p.len);
        }
      r = transact (in ? IN : OUT, 0, &p, 1000);
      if (r < 0)
        return r;
      if (in)
        memcpy (data + n, p.data, r < want - n ? r : want - n);
      n += r;
      if (in && r < 64)
        break;
    }
  p.len = 0;
  r = transact (in && want ? OUT : IN, 0, &p, 1000);
  return r < 0 ? r : n < want ? n : want;
}

static int
control (int type, int request, int value, int index, int len, uint8_t *data)
{
  const uint8_t s[8] = { type, request, value, value >> 8, index, index >> 8, len, len >> 8 };
  return usb_control (s, data);
}

int
usb_clear_halt (int address)
{
  return control (0x02, 1, 0, address, 0, NULL);
}

int
usb_bulk_out (int ep, const uint8_t *data, int len, int timeout_ms)
{
  const int size = h.ep_size[0][ep];
  struct usb_packet p = { .len = 0 };
  int n, r;
  for (n = 0; n < len; n += p.len)
    {
      p.len = len - n < size ? len - n : size;
      memcpy (p.data, data + n, p.len);
      r = transact (OUT, ep, &p, timeout_ms);
      if (r < 0)
        return r;
    }
  return n;
}

int
usb_bulk_in (int ep, uint8_t *data, int len, int timeout_ms)
{
  const int size = h.ep_size[1][ep];
  struct usb_packet p;
  int n = 0, r;
  while (n < len)
    {
      r = transact (IN, ep, &p, timeout_ms);
      if (r < 0)
        return r;
      memcpy (data + n, p.data, r < len - n ? r : len - n);
      n += r;
      if (r < size)
        break;
    }
  return n < len ? n : len;
}

/* ---- the descriptors ---- */

static void
say_string (int index, int language)
{
  uint8_t d[256];
  char text[128];
  int i, n = control (0x80, 6, 0x300 | index, language, 255, d);
  if (n < 2)
    {
      usb_say ("string %d none", index);
      return;
    }
  for (i = 0; 2 * i + 3 < n && i < 126; i++)
    text[i] = d[2 * i + 3] || d[2 * i + 2] < ' ' ? '?' : (char)d[2 * i + 2];
  text[i] = 0;
  usb_say ("string %d \"%s\"", index, text);
}

static void
note_string (uint8_t *known, int index)
{
  if (index)
    known[index] = 1;
}

/* The strings that a configuration names.  */
static void
note_strings (uint8_t *known, const uint8_t *c, int len)
{
  int i;
  for (i = 0; i + 1 < len && c[i] >= 2; i += c[i])
    if (c[i + 1] == 2)
      note_string (known, c[i + 6]);
    else if (c[i + 1] == 4)
      note_string (known, c[i + 8]);
    else if (c[i + 1] == 11)
      note_string (known, c[i + 7]);
}

/* A whole configuration, of this speed (type 2) or of the other (7).  */
static int
read_config (int type, int index, uint8_t *c)
{
  int n = control (0x80, 6, type << 8 | index, 0, 9, c);
  if (n < 9)
    return n < 0 ? n : USB_TIMEOUT;
  n = c[2] | c[3] << 8;
  return control (0x80, 6, type << 8 | index, 0, n < CONFIG_MAX ? n : CONFIG_MAX, c);
}

static int
read_descriptors (void)
{
  uint8_t known[256] = { 0 }, c[CONFIG_MAX], d[64];
  char head[40];
  int i, n, count, language;
  n = control (0x80, 6, 0x100, 0, 18, h.device);
  if (n < 0)
    return n;
  usb_say_hex ("device", h.device, n);
  count = h.device[17];
  for (i = 14; i < 17; i++)
    note_string (known, h.device[i]);
  for (i = 0; i < count; i++)
    {
      n = read_config (2, i, c);
      if (n == USB_GONE)
        return n;
      if (n < 0)
        {
          usb_say ("configuration %d none", i);
          continue;
        }
      snprintf (head, sizeof head, "configuration %d", i);
      usb_say_hex (head, c, n);
      note_strings (known, c, n);
      if (i == 0 || c[5] == h.configuration)
        {
          memcpy (h.config, c, n);
          h.config_len = n;
        }
    }
  n = control (0x80, 6, 0x600, 0, 10, d);
  if (n > 0)
    {
      usb_say_hex ("qualifier", d, n);
      for (i = 0; i < d[8]; i++)
        {
          n = read_config (7, i, c);
          snprintf (head, sizeof head, "other speed %d", i);
          if (n > 0)
            usb_say_hex (head, c, n);
        }
    }
  else
    usb_say ("qualifier none");
  n = control (0x80, 6, 0x300, 0, 255, d);
  if (n < 4)
    return n == USB_GONE ? n : 0;
  language = d[2] | d[3] << 8;
  usb_say_hex ("languages", d + 2, n - 2);
  for (i = 1; i < 256; i++)
    if (known[i])
      say_string (i, language);
  return 0;
}

/* ---- the classes of the configuration ---- */

static void
note_endpoint (const uint8_t *e, const uint8_t *iface)
{
  const int ep = e[2] & 0xf, in = e[2] >> 7;
  h.ep_size[in][ep] = (e[4] | e[5] << 8) & 0x7ff;
  if (iface[5] == 1 && iface[6] == 3)
    *(in ? &h.midi_in : &h.midi_out) = ep;
  if (iface[5] == 10)
    *(in ? &h.serial_in : &h.serial_out) = ep;
  if (iface[5] == 0xff && iface[6] == 0xf0)
    *(in ? &h.phone_in : &h.phone_out) = ep;
}

static void
start_classes (void)
{
  const uint8_t *c = h.config, *iface = NULL;
  int i, disk = -1, serial = -1;
  memset (h.ep_size, 0, sizeof h.ep_size);
  h.midi_in = h.midi_out = h.serial_in = h.serial_out = h.phone_in = h.phone_out = h.disk = 0;
  h.sysex_len = 0;
  for (i = 0; i + 1 < h.config_len && c[i] >= 2; i += c[i])
    {
      if (c[i + 1] == 4)
        {
          iface = c + i;
          if (iface[5] == 8 && iface[6] == 6 && iface[7] == 0x50)
            disk = iface[2];
          if (iface[5] == 2 && iface[6] == 2)
            serial = iface[2];
        }
      if (c[i + 1] == 5 && iface)
        note_endpoint (c + i, iface);
    }
  usb_audio_configured (h.sd, h.address, h.high, h.config, h.config_len);
  phone_start (h.phone_in, h.phone_out);
  if (serial >= 0)
    {
      uint8_t format[7] = { 0x00, 0xc2, 0x01, 0x00, 0, 0, 8 };        /* 115200 8N1 */
      h.serial_control = serial;
      control (0x21, 0x20, 0, serial, 7, format);
      control (0x21, 0x22, 3, serial, 0, NULL);
      usb_say ("serial open");
    }
  if (disk >= 0)
    {
      int in = 0, out = 0;
      for (i = 1; i < 16; i++)
        {
          if (h.ep_size[1][i]) in = i;
          if (h.ep_size[0][i]) out = i;
        }
      h.disk = 1;
      disk_start (disk, in, out);
    }
}

/* ---- what the device sends by itself ---- */

static void
serial_said (void)
{
  if (h.sysex_len)
    usb_say_hex ("serial >", h.sysex, h.sysex_len);
  h.sysex_len = 0;
}

static void
serial_take (const struct usb_packet *p)
{
  int i;
  /* Frames end with a zero; the fourth byte is the message id.  Lines of the
     log, 3 and 4, answer nothing.  */
  for (i = 0; i < p->len; i++)
    if (p->data[i])
      {
        if (++h.frame_at == 4)
          h.frame_id = p->data[i];
      }
    else
      {
        h.answers += h.frame_at >= 4 && h.frame_id != 3 && h.frame_id != 4;
        h.frame_at = 0;
      }
  if (h.sysex_len + p->len > (int)sizeof h.sysex)
    serial_said ();
  memcpy (h.sysex + h.sysex_len, p->data, p->len);
  h.sysex_len += p->len;
  h.last_serial = h.sd->cycles;
}

/* What the device sent as MIDI, for a program outside.  */
static uint8_t heard[0x4000];
static unsigned heard_in, heard_out;

unsigned
usb_midi_take (uint8_t *bytes, unsigned most)
{
  unsigned n = 0;
  while (n < most && heard_out != heard_in)
    bytes[n++] = heard[heard_out++ % sizeof heard];
  return n;
}

/* A MIDI message ends with the last byte of system exclusive, or is whole in
   one event.  */
static void
midi_take (const struct usb_packet *p)
{
  /* USB MIDI 1.0, table 4-1: how many bytes a packet has by its code index number */
  static const uint8_t bytes[16] = { 0, 0, 2, 3, 3, 1, 2, 3, 3, 3, 3, 3, 2, 2, 3, 1 };
  int i, k;
  for (i = 0; i + 3 < p->len; i += 4)
    {
      const int code = p->data[i] & 0xf;
      if (!code)
        continue;
      for (k = 0; k < bytes[code]; k++)
        {
          if (heard_in - heard_out == sizeof heard)
            heard_out++;
          heard[heard_in++ % sizeof heard] = p->data[i + 1 + k];
        }
      for (k = 0; k < bytes[code]; k++)
        if (h.sysex_len < (int)sizeof h.sysex)
          h.sysex[h.sysex_len++] = p->data[i + 1 + k];
      if (code != 4)
        {
          usb_say_hex ("midi >", h.sysex, h.sysex_len);
          h.sysex_len = 0;
          h.answers++;
        }
    }
}

/* One look at every endpoint that may have something; 1 when one had.  */
static int
listen_once (void)
{
  struct usb_packet p;
  int any = 0;
  if (h.midi_in && usb_token_in (h.sd, h.address, h.midi_in, &p) == USB_ACK)
    {
      usb_sleep (wire_time (p.len));
      midi_take (&p);
      any = 1;
    }
  if (h.serial_in && usb_token_in (h.sd, h.address, h.serial_in, &p) == USB_ACK)
    {
      usb_sleep (wire_time (p.len));
      serial_take (&p);
      any = 1;
    }
  if (phone_listens () && usb_token_in (h.sd, h.address, phone_listens (), &p) == USB_ACK)
    {
      usb_sleep (wire_time (p.len));
      usb_phone->take (p.data, p.len);
      any = 1;
    }
  if (h.serial_in && h.sysex_len && h.sd->cycles - h.last_serial > MS (SERIAL_MS))
    serial_said ();
  return any;
}

/* ---- MIDI and serial bytes to the device ---- */

/* Sends while it listens: the device may answer before it has taken all.  */
static int
send_packet (int ep, const uint8_t *data, int len)
{
  const uint64_t end = h.sd->cycles + MS (10000);
  struct usb_packet p = { .len = len };
  memcpy (p.data, data, len);
  for (;;)
    {
      enum usb_answer a;
      if (!usb_attached (h.sd))
        return USB_GONE;
      a = usb_token_out (h.sd, h.address, ep, &p);
      usb_sleep (wire_time (a == USB_ACK ? len : 0));
      if (a == USB_ACK)
        return 0;
      if (a != USB_NAK || h.sd->cycles >= end)
        return USB_TIMEOUT;
      if (!listen_once ())
        wait_for (MS (1), 1);
    }
}

/* Data bytes after a status byte, for channel and system messages.  */
static int
midi_length (uint8_t status)
{
  if (status >= 0xf0)
    return status == 0xf2 ? 3 : status == 0xf1 || status == 0xf3 ? 2 : 1;
  return (status & 0xe0) == 0xc0 ? 2 : 3;
}

int
usb_midi_events (const uint8_t *m, int len, uint8_t *out)
{
  int i = 0, n = 0;
  while (i < len)
    {
      int k = 0, left = len - i, take = 3, end;
      memset (out + n, 0, 4);
      if (m[i] >= 0x80 && m[i] != 0xf0 && m[i] != 0xf7)
        {
          take = midi_length (m[i]);
          out[n] = m[i] < 0xf0 ? m[i] >> 4 : m[i] >= 0xf8 ? 0xf : take == 1 ? 5 : take;
        }
      else
        {
          for (end = 0; end < 3 && end < left && m[i + end] != 0xf7; end++)
            ;
          if (end < 3 && end < left)
            {
              take = end + 1;
              out[n] = (uint8_t)(4 + take);
            }
          else
            out[n] = 4;
        }
      for (; k < take && k < left; k++)
        out[n + 1 + k] = m[i + k];
      i += take;
      n += 4;
    }
  return n;
}

/* Bytes from the script in hexadecimal, or from a file.  */
uint8_t *
usb_bytes_of (int argc, char **argv, int *len)
{
  uint8_t *b = NULL;
  int i;
  *len = 0;
  if (argc == 1 && argv[0][0] == '@')
    {
      FILE *f = fopen (argv[0] + 1, "rb");
      long size;
      if (!f)
        return NULL;
      fseek (f, 0, SEEK_END);
      size = ftell (f);
      rewind (f);
      b = malloc (size + 1);
      *len = (int)fread (b, 1, size, f);
      fclose (f);
      return b;
    }
  for (i = 0; i < argc; i++)
    {
      const char *s = argv[i];
      for (; isxdigit ((unsigned char)s[0]) && isxdigit ((unsigned char)s[1]); s += 2)
        {
          char two[3] = { s[0], s[1], 0 };
          b = realloc (b, *len + 1);
          b[(*len)++] = (uint8_t)strtoul (two, NULL, 16);
        }
      if (*s)
        {
          free (b);
          return NULL;
        }
    }
  return b;
}

static int
send_all (const char *what, int ep, const uint8_t *b, int len)
{
  const int size = h.ep_size[0][ep], midi = !strcmp (what, "midi");
  uint8_t *events = midi ? malloc (4 * len + 4) : NULL;
  const uint8_t *out = midi ? events : b;
  int i, r = 0, n = midi ? usb_midi_events (b, len, events) : len;
  for (i = 0; i < n && r >= 0; i += size)
    r = send_packet (ep, out + i, n - i < size ? n - i : size);
  free (events);
  return r;
}

/* One message, then its answer, then the next one.  */
static int
ask (const char *what, int ep, const uint8_t *b, int len)
{
  const uint8_t last = !strcmp (what, "midi") ? 0xf7 : 0;
  int i, start = 0, sent = 0;
  for (i = 0; i < len; i++)
    if (b[i] == last)
      {
        const int before = h.answers;
        uint64_t end;
        int r = send_all (what, ep, b + start, i + 1 - start);
        if (r < 0)
          return r;
        end = h.sd->cycles + MS (ANSWER_MS);
        while (h.answers == before)
          {
            if (h.sd->cycles >= end || !usb_attached (h.sd))
              {
                usb_say ("%s: no answer to message %d", what, sent + 1);
                return USB_TIMEOUT;
              }
            if (!listen_once ())
              wait_for (MS (1), 1);
          }
        start = i + 1;
        sent++;
      }
  return 0;
}

/* One transfer of USB MIDI packets as they are, which may be cut short or empty.  */
static void
send_packets (int ep, int argc, char **argv)
{
  int len;
  uint8_t *b = usb_bytes_of (argc, argv, &len);
  if (ep)
    {
      usb_say_hex ("midi packets <", b, len);
      if (send_packet (ep, b, len) < 0)
        usb_say ("midi packets not taken");
    }
  free (b);
}

static void
send_bytes (const char *what, int ep, int argc, char **argv)
{
  const int asks = argc > 1 && !strcmp (argv[0], "ask");
  int len, r;
  if (what[0] == 'm' && argc && !strcmp (argv[0], "packets"))
    {
      send_packets (ep, argc - 1, argv + 1);
      return;
    }
  uint8_t *b = usb_bytes_of (argc - asks, argv + asks, &len);
  char head[20];
  if (!b || !ep)
    {
      usb_say ("%s failed: %s", what, ep ? "no such bytes" : "the device has none");
      free (b);
      return;
    }
  snprintf (head, sizeof head, "%s <", what);
  if (len <= 256)
    usb_say_hex (head, b, len);
  else
    usb_say ("%s < %d bytes", what, len);
  r = asks ? ask (what, ep, b, len) : send_all (what, ep, b, len);
  usb_say (r < 0 ? "%s not taken" : "%s taken", what);
  free (b);
}

/* ---- the requests of the script ---- */

/* plug and unplug are for the cable itself and never wait here.  */
int
usb_host_check (int argc, char **argv)
{
  int len, i;
  uint8_t *b;
  if (usb_device_check (argc, argv))
    return 1;
  if (argc < 1 || argc > 8)
    return 0;
  if (!strcmp (argv[0], "plug"))
    {
      for (i = 1; i < argc; i++)
        if (strcmp (argv[i], "full") && !isdigit ((unsigned char)argv[i][0]))
          return 0;
      return 1;
    }
  if (!strcmp (argv[0], "unplug") || !strcmp (argv[0], "suspend") || !strcmp (argv[0], "resume")
      || !strcmp (argv[0], "reset"))
    return argc == 1;
  if (!strcmp (argv[0], "wait") || !strcmp (argv[0], "busy"))
    return argc == 2 && atoi (argv[1]) > 0;
  if (!strcmp (argv[0], "configure"))
    return argc == 2;
  if (!strcmp (argv[0], "disk"))
    return disk_check (argc - 1, argv + 1);
  if (!strcmp (argv[0], "audio"))
    return usb_audio_check (argc - 1, argv + 1);
  if (!strcmp (argv[0], "phone"))
    return usb_phone && usb_phone->check (argc - 1, argv + 1);
  if (!strcmp (argv[0], "control"))
    return argc >= 6;
  if (!strcmp (argv[0], "midi") || !strcmp (argv[0], "serial"))
    {
      if (argc == 2 && argv[0][0] == 's' && (!strcmp (argv[1], "open") || !strcmp (argv[1], "close")))
        return 1;
      if (argc == 2 && argv[0][0] == 'm' && !strcmp (argv[1], "packets"))
        return 1;
      if (argc > 2 && (!strcmp (argv[1], "ask") || (argv[0][0] == 'm' && !strcmp (argv[1], "packets"))))
        argc--, argv++;
      if (argc == 2 && argv[1][0] == '@')
        return 1;
      b = usb_bytes_of (argc - 1, argv + 1, &len);
      free (b);
      return b != NULL;
    }
  return 0;
}

static int
configure (int value)
{
  uint8_t c[CONFIG_MAX];
  int i, n;
  for (i = 0; i < h.device[17]; i++)
    if ((n = read_config (2, i, c)) > 5 && c[5] == value)
      {
        memcpy (h.config, c, n);
        h.config_len = n;
      }
  n = control (0x00, 9, value, 0, 0, NULL);
  if (n < 0)
    {
      usb_say ("configuration %d refused", value);
      return n;
    }
  usb_say ("configured %d", value);
  if (value)
    start_classes ();
  else
    {
      h.midi_in = h.midi_out = h.serial_in = h.serial_out = h.disk = 0;
      phone_start (0, 0);
    }
  return 0;
}

/* A request of the script's own: type, request, value, index and length in
   hexadecimal, and the data that goes out.  */
static void
raw_control (int argc, char **argv)
{
  static uint8_t data[4096];
  char head[80];
  int v[5], i, n = 0, r;
  uint8_t *b;
  for (i = 0; i < 5; i++)
    v[i] = (int)strtoul (argv[i], NULL, 16);
  memset (data, 0, sizeof data);
  if ((b = usb_bytes_of (argc - 5, argv + 5, &n)))
    memcpy (data, b, n < (int)sizeof data ? n : (int)sizeof data);
  free (b);
  r = control (v[0], v[1], v[2], v[3], v[4] & 0xfff, data);
  snprintf (head, sizeof head, "control %02x %02x %04x %04x %04x", v[0], v[1], v[2], v[3], v[4]);
  if (r < 0)
    usb_say ("%s %s", head, r == USB_STALLED ? "stall" : "no answer");
  else if (v[0] & 0x80)
    usb_say_hex (head, data, r);
  else
    usb_say ("%s done", head);
}

static int enumerate (void);

static void
do_request (const struct request *q)
{
  char *const *w = q->argv;
  if (!strcmp (w[0], "wait"))
    {
      const uint64_t end = h.sd->cycles + MS (atoi (w[1]));
      while (h.sd->cycles < end && usb_attached (h.sd))
        if (!listen_once ())
          wait_for (end - h.sd->cycles < MS (5) ? end - h.sd->cycles + 1 : MS (5), 1);
    }
  else if (!strcmp (w[0], "busy"))
    usb_sleep (MS (atoi (w[1])));
  else if (!strcmp (w[0], "configure"))
    configure (atoi (w[1]));
  else if (!strcmp (w[0], "suspend") || !strcmp (w[0], "resume"))
    {
      h.suspended = w[0][0] == 's';
      usb_bus_suspend (h.sd, h.suspended);
      usb_say (h.suspended ? "suspended" : "resumed");
    }
  else if (!strcmp (w[0], "reset"))
    enumerate ();
  else if (!strcmp (w[0], "phone"))
    usb_phone->request (q->argc - 1, (char **)w + 1);
  else if (!strcmp (w[0], "disk"))
    disk_request (q->argc - 1, (char **)w + 1);
  else if (!strcmp (w[0], "audio"))
    usb_audio_request (q->argc - 1, (char **)w + 1);
  else if (!strcmp (w[0], "control"))
    raw_control (q->argc - 1, (char **)w + 1);
  else if (!strcmp (w[1], "open") || !strcmp (w[1], "close"))
    {
      control (0x21, 0x22, w[1][0] == 'o' ? 3 : 0, h.serial_control, 0, NULL);
      usb_say ("serial %s", w[1]);
    }
  else
    send_bytes (w[0], w[0][0] == 'm' ? h.midi_out : h.serial_out, q->argc - 1, (char **)w + 1);
}

/* ---- a device on the cable ---- */

static void
bus_reset (void)
{
  h.high = !h.full_speed && usb_wants_high_speed (h.sd);
  h.address = 0;
  h.suspended = 0;
  usb_bus_reset (h.sd, h.high);
  usb_sleep (MS (12));
}

static int
enumerate (void)
{
  int r;
  usb_sleep (MS (100));         /* until the contacts are quiet */
  if (!usb_attached (h.sd))
    return USB_GONE;
  bus_reset ();
  usb_say ("reset %s speed", h.high ? "high" : "full");
  r = control (0x80, 6, 0x100, 0, 64, h.device);
  if (r < 8)
    return r < 0 ? r : USB_TIMEOUT;
  bus_reset ();
  r = control (0x00, 5, ADDRESS, 0, 0, NULL);
  if (r < 0)
    return r;
  usb_sleep (MS (2));
  h.address = ADDRESS;
  r = read_descriptors ();
  if (r < 0)
    return r;
  return configure (h.configuration ? h.configuration : h.config[5]);
}

static void
work (void)
{
  while (usb_attached (h.sd))
    {
      if (requests)
        {
          struct request *q = requests;
          requests = q->next;
          if (!requests)
            requests_end = &requests;
          do_request (q);
          while (q->argc)
            free (q->argv[--q->argc]);
          free (q);
          continue;
        }
      if (h.suspended)
        {
          wait_for (MS (10), 1);
          continue;
        }
      if (h.disk)
        disk_idle ();
      if (!listen_once ())
        {
          h.idle = 1;
          wait_for (MS (LOOK_MS), 1);
          h.idle = 0;
        }
    }
  usb_say ("gone");
}

static void *
host_main (void *arg)
{
  (void)arg;
  pthread_mutex_lock (&h.lock);
  while (!h.hosts_turn)
    pthread_cond_wait (&h.turn, &h.lock);
  pthread_mutex_unlock (&h.lock);
  for (;;)
    {
      int r;
      if (!usb_attached (h.sd))
        {
          wait_for (MS (10), 1);
          continue;
        }
      usb_say ("attached");
      r = enumerate ();
      if (r < 0 && usb_attached (h.sd))
        {
          usb_say ("no answer (%s)", r == USB_STALLED ? "stall" : "time-out");
          usb_sleep (MS (500));
          continue;
        }
      work ();
    }
  return NULL;
}

/* ---- from the script ---- */

static void
start (bfsim_t *sd)
{
  h.sd = sd;
  h.ev.fn = host_event;
  h.ev.name = "usb host";
  pthread_mutex_init (&h.lock, NULL);
  pthread_cond_init (&h.turn, NULL);
  h.started = 1;
  if (pthread_create (&h.thread, NULL, host_main, NULL))
    {
      sim_log (sd, "usb: no thread for the host");
      h.started = 0;
      return;
    }
  sched_in (sd, &h.ev, 1);
}

void
usb_host_request (bfsim_t *sd, int argc, char **argv)
{
  struct request *q;
  int i;
  if (usb_device_check (argc, argv))
    {
      usb_device_request (sd, argc, argv);
      return;
    }
  if (!h.started)
    start (sd);
  if (!strcmp (argv[0], "plug"))
    {
      h.full_speed = h.configuration = 0;
      for (i = 1; i < argc; i++)
        if (!strcmp (argv[i], "full"))
          h.full_speed = 1;
        else
          h.configuration = atoi (argv[i]);
      usb_cable (sd, 1);
      return;
    }
  if (!strcmp (argv[0], "unplug"))
    {
      usb_cable (sd, 0);
      return;
    }
  q = calloc (1, sizeof *q);
  for (i = 0; i < argc; i++)
    q->argv[q->argc++] = strdup (argv[i]);
  *requests_end = q;
  requests_end = &q->next;
  usb_host_changed (sd);
}

/* Nothing without a device that has MIDI: old notes must not wait for one.  */
void
usb_midi_give (bfsim_t *sd, const uint8_t *bytes, unsigned n)
{
  char hex[2 * 1023 + 1], midi[] = "midi", *words[2] = { midi, hex };
  unsigned i, k;
  if (!h.started || !h.midi_out || !usb_attached (sd))
    return;
  for (i = 0; i < n; i += k)
    {
      for (k = 0; k < 1023 && i + k < n; k++)           /* whole events of system exclusive */
        snprintf (hex + 2 * k, 3, "%02x", bytes[i + k]);
      usb_host_request (sd, 2, words);
    }
}
