/* The computer's sound streams: an audio class 1 device's isochronous
   endpoints, a packet each way in every bus interval.  The computer's clock
   is the bus's; `usb audio clock PPM` moves it against the machine's.

   Going out the computer sends as many frames as the device's feedback asks
   for.  What it sends is a tone, a count that shows a lost or doubled frame,
   or a WAV file; what comes in can go to a WAV file and is checked for a
   count.  This runs from events of its own, beside the requests of the
   script, as sound does beside everything else.  */
#include "usb.h"
#include <ctype.h>
#include <math.h>

enum { RATE = 48000, MAX_CHANNELS = 12, PACKET_MAX = 3 * 1024 };

enum source { SILENCE, COUNT, SINE, FILE_OF };

struct way
{
  int interface, ep, channels, bytes, max, piece;       /* from the descriptors; a packet goes in pieces */
  int on;
  int rate;
  uint64_t packets, empty, frames;
  int least, most;              /* frames in a packet */
};

static struct
{
  bfsim_t *sd;
  ev_t ev;
  int address, high;
  double ppm, next;             /* the time of the next interval, in cycles */
  struct way out, in;
  int feedback_ep;
  double asked, rest;           /* frames per interval, and what of one is left over */
  double asked_least, asked_most;
  uint64_t asks;
  enum source source;
  double hz, level;
  uint8_t *file;
  uint32_t file_frames;
  int file_channels, file_bytes;
  uint64_t at;                  /* the next frame to send */
  FILE *record;
  uint64_t recorded;
  int64_t last[MAX_CHANNELS];   /* the sample before, to follow a count */
  uint64_t breaks;
} a;

/* ---- WAV files ---- */

static void
le (uint8_t *p, uint32_t v, int n)
{
  for (; n; n--, v >>= 8)
    *p++ = (uint8_t)v;
}

static void
record_header (void)
{
  const uint32_t frame = (uint32_t)(a.in.channels * a.in.bytes), size = (uint32_t)(a.recorded * frame);
  uint8_t h[44] = "RIFF....WAVEfmt ";
  le (h + 4, 36 + size, 4);
  le (h + 16, 16, 4);
  le (h + 20, 1, 2);
  le (h + 22, (uint32_t)a.in.channels, 2);
  le (h + 24, (uint32_t)a.in.rate, 4);
  le (h + 28, (uint32_t)a.in.rate * frame, 4);
  le (h + 32, frame, 2);
  le (h + 34, (uint32_t)(8 * a.in.bytes), 2);
  memcpy (h + 36, "data", 4);
  le (h + 40, size, 4);
  host_seek (a.record, 0, SEEK_SET);
  fwrite (h, 1, sizeof h, a.record);
  host_seek (a.record, 0, SEEK_END);
}

void
usb_audio_end (void)
{
  if (!a.record)
    return;
  record_header ();
  fclose (a.record);
  a.record = NULL;
}

/* The canonical header only: 44 bytes, PCM.  */
static int
load (const char *path)
{
  FILE *f = host_open (path, "rb");
  uint8_t h[44];
  uint32_t size;
  if (!f)
    return -1;
  if (fread (h, 1, 44, f) != 44 || memcmp (h, "RIFF", 4) || memcmp (h + 36, "data", 4))
    {
      fclose (f);
      return -1;
    }
  size = h[40] | h[41] << 8 | h[42] << 16 | (uint32_t)h[43] << 24;
  free (a.file);
  a.file = malloc (size + 1);
  size = (uint32_t)fread (a.file, 1, size, f);
  fclose (f);
  a.file_channels = h[22];
  a.file_bytes = h[34] / 8;
  a.file_frames = a.file_channels && a.file_bytes ? size / (uint32_t)(a.file_channels * a.file_bytes) : 0;
  return 0;
}

/* ---- samples ---- */

/* The sample at the top of 32 bits.  */
static int32_t
sample (uint64_t frame, int channel)
{
  switch (a.source)
    {
    case COUNT:                 /* 20 bits of the frame and 4 of the channel */
      return (int32_t)((uint32_t)(frame & 0xfffff) << 12 | (uint32_t)(channel + 1) << 8);
    case SINE:
      return (int32_t)lrint (a.level * 2147483647.0 * sin (2 * M_PI * a.hz * (double)frame / a.out.rate));
    case FILE_OF:
      if (frame < a.file_frames)
        {
          const uint8_t *p = a.file + (frame * a.file_channels + channel % a.file_channels) * a.file_bytes;
          uint32_t v = 0;
          int i;
          for (i = 0; i < a.file_bytes; i++)
            v |= (uint32_t)p[i] << (32 - 8 * a.file_bytes + 8 * i);
          return (int32_t)v;
        }
      return 0;
    default:
      return 0;
    }
}

/* Whether what comes in goes on as a count does, once it is one.  */
static void
follow (const uint8_t *p, int frames)
{
  int n, c, i;
  for (n = 0; n < frames; n++)
    for (c = 0; c < a.in.channels; c++)
      {
        uint32_t v = 0;
        for (i = 0; i < a.in.bytes; i++)
          v |= (uint32_t)*p++ << (32 - 8 * a.in.bytes + 8 * i);
        if (a.last[c] >= 0 && a.last[c] != 0 && (v >> 12) != (((uint32_t)a.last[c] >> 12) + 1 & 0xfffff))
          a.breaks += c == 0;
        a.last[c] = v;
      }
}

/* ---- packets ---- */

static void
counted (struct way *w, int frames)
{
  w->packets++;
  w->frames += frames;
  w->empty += !frames;
  if (frames < w->least)
    w->least = frames;
  if (frames > w->most)
    w->most = frames;
}

static void
read_feedback (void)
{
  struct usb_packet p;
  double v;
  if (!a.feedback_ep || usb_token_in (a.sd, a.address, a.feedback_ep, &p) != USB_ACK || p.len < 3)
    return;
  v = (p.data[0] | p.data[1] << 8 | p.data[2] << 16) / 16384.0;
  if (!a.asks++)
    usb_say ("audio feedback %.4f frames", v);
  a.asked = v;
  if (v < a.asked_least)
    a.asked_least = v;
  if (v > a.asked_most)
    a.asked_most = v;
}

static void
send_out (void)
{
  uint8_t b[PACKET_MAX], *q = b;
  struct usb_packet p;
  int frames, i, c, k, n, at;
  const int limit = a.out.max / (a.out.channels * a.out.bytes);
  a.rest += a.asked;
  frames = (int)a.rest;
  a.rest -= frames;
  if (frames > limit)
    frames = limit;
  for (i = 0; i < frames; i++, a.at++)
    for (c = 0; c < a.out.channels; c++)
      {
        const uint32_t v = (uint32_t)sample (a.at, c);
        for (k = 4 - a.out.bytes; k < 4; k++)
          *q++ = (uint8_t)(v >> 8 * k);
      }
  n = (int)(q - b);
  for (at = 0; at == 0 || at < n; at += p.len)
    {
      p.len = n - at < a.out.piece ? n - at : a.out.piece;
      p.more = at + p.len < n;
      memcpy (p.data, b + at, p.len);
      usb_token_out (a.sd, a.address, a.out.ep, &p);
      if (!p.len)
        break;
    }
  counted (&a.out, frames);
}

static void
take_in (void)
{
  uint8_t b[PACKET_MAX];
  struct usb_packet p;
  int n = 0, frames;
  do
    {
      if (usb_token_in (a.sd, a.address, a.in.ep, &p) != USB_ACK || n + p.len > (int)sizeof b)
        break;
      memcpy (b + n, p.data, p.len);
      n += p.len;
    }
  while (p.more);
  frames = n / (a.in.channels * a.in.bytes);
  counted (&a.in, frames);
  follow (b, frames);
  if (a.record)
    {
      fwrite (b, 1, n, a.record);
      a.recorded += frames;
    }
}

static void
way_says (const char *name, const struct way *w)
{
  usb_say ("audio %s %llu packets, %llu empty, %llu frames, %d to %d", name, (unsigned long long)w->packets,
           (unsigned long long)w->empty, (unsigned long long)w->frames, w->packets ? w->least : 0, w->most);
}

static void
interval (bfsim_t *sd, void *arg)
{
  (void)arg;
  if (!usb_attached (sd))
    {
      a.out.on = a.in.on = 0;
      return;
    }
  if (a.out.on)
    {
      send_out ();
      read_feedback ();
    }
  if (a.in.on)
    take_in ();
  if (!a.out.on && !a.in.on)
    return;
  a.next += (double)MS (1) * (1.0 - a.ppm * 1e-6);
  sched_in (sd, &a.ev, a.next > (double)sd->cycles ? (uint64_t)a.next - sd->cycles : 1);
}

/* ---- the configuration ---- */

void
usb_audio_configured (bfsim_t *sd, int address, int high, const uint8_t *c, int len)
{
  const uint8_t *iface = NULL;
  int i;
  a.sd = sd;
  a.address = address;
  a.high = high;
  a.ev.fn = interval;
  a.ev.name = "usb audio";
  memset (&a.out, 0, sizeof a.out);
  memset (&a.in, 0, sizeof a.in);
  a.feedback_ep = 0;
  for (i = 0; i + 1 < len && c[i] >= 2; i += c[i])
    {
      const uint8_t *d = c + i;
      if (d[1] == 4)
        iface = d;
      if (!iface || iface[5] != 1 || iface[6] != 2 || !iface[3])
        continue;
      if (d[1] == 5)
        {
          struct way *w = d[2] & 0x80 ? &a.in : &a.out;
          if ((d[3] & 0x30) == 0x10)
            {
              a.feedback_ep = d[2] & 0xf;
              continue;
            }
          w->interface = iface[2];
          w->ep = d[2] & 0xf;
          w->piece = (d[4] | d[5] << 8) & 0x7ff;
          w->max = w->piece * ((d[5] >> 3 & 3) + 1);
        }
      if (d[1] == 0x24 && d[2] == 2)
        {
          /* the format comes before the endpoint, which says which way it is */
          const uint8_t *e;
          for (e = d; e + 1 < c + len && e[0] >= 2 && e[1] != 5; e += e[0])
            ;
          if (e + 6 < c + len)
            {
              struct way *w = e[2] & 0x80 ? &a.in : &a.out;
              w->channels = d[4];
              w->bytes = d[5];
            }
        }
    }
}

/* ---- the requests ---- */

int
usb_audio_check (int argc, char **argv)
{
  if (argc < 1)
    return 0;
  if (!strcmp (argv[0], "in") || !strcmp (argv[0], "out"))
    return argc >= 2 && argc <= 3 && (!strcmp (argv[1], "on") || !strcmp (argv[1], "off"))
           && (argc == 2 || atoi (argv[2]) > 0);
  if (!strcmp (argv[0], "clock"))
    return argc == 2;
  if (!strcmp (argv[0], "play"))
    return argc == (argc > 1 && !strcmp (argv[1], "tone") ? 4 : 2);
  if (!strcmp (argv[0], "record"))
    return argc == 2;
  return argc == 1 && !strcmp (argv[0], "say");
}

static void
begin (struct way *w)
{
  w->packets = w->frames = w->empty = 0;
  w->least = 1 << 30;
  w->most = 0;
  w->on = 1;
  if (!a.ev.armed)
    {
      a.next = (double)a.sd->cycles + MS (1);
      sched_in (a.sd, &a.ev, MS (1));
    }
}

static void
switch_way (const char *name, struct way *w, int on, int rate)
{
  const uint8_t set[8] = { 0x01, 11, on, 0, w->interface, 0, 0, 0 };
  const uint8_t ep = w == &a.in ? w->ep | 0x80 : w->ep;
  const uint8_t freq[8] = { 0x22, 1, 0, 1, ep, 0, 3, 0 };
  uint8_t hz[3] = { rate, rate >> 8, rate >> 16 };
  int r;
  if (!w->ep)
    {
      usb_say ("audio %s: the device has none", name);
      return;
    }
  if (!on && w->on)
    way_says (name, w);
  w->on = 0;
  r = usb_control (set, NULL);
  if (r >= 0 && on)
    r = usb_control (freq, hz);
  usb_say ("audio %s %s%s", name, on ? "on" : "off", r < 0 ? " refused" : "");
  if (r < 0 || !on)
    return;
  w->rate = rate;
  if (w == &a.out)
    {
      a.asked = rate / 1000.0;
      a.asked_least = 1e9;
      a.asked_most = a.rest = 0;
      a.asks = 0;
    }
  else
    {
      for (r = 0; r < MAX_CHANNELS; r++)
        a.last[r] = -1;
      a.breaks = 0;
    }
  begin (w);
}

void
usb_audio_request (int argc, char **argv)
{
  if (!strcmp (argv[0], "in") || !strcmp (argv[0], "out"))
    switch_way (argv[0], argv[0][0] == 'i' ? &a.in : &a.out, !strcmp (argv[1], "on"), argc > 2 ? atoi (argv[2]) : RATE);
  else if (!strcmp (argv[0], "clock"))
    a.ppm = atof (argv[1]);
  else if (!strcmp (argv[0], "record"))
    {
      usb_audio_end ();
      a.recorded = 0;
      a.record = strcmp (argv[1], "off") ? host_open (argv[1], "wb") : NULL;
      if (a.record)
        record_header ();
    }
  else if (!strcmp (argv[0], "say"))
    {
      way_says ("out", &a.out);
      if (a.asks)
        usb_say ("audio feedback %.4f, from %.4f to %.4f", a.asked, a.asked_least, a.asked_most);
      a.asked_least = 1e9;
      a.asked_most = 0;
      way_says ("in", &a.in);
      usb_say ("audio in breaks %llu", (unsigned long long)a.breaks);
      a.breaks = 0;
    }
  else
    {
      a.at = 0;
      a.source = !strcmp (argv[1], "count") ? COUNT : !strcmp (argv[1], "tone") ? SINE
                 : !strcmp (argv[1], "silence") ? SILENCE : FILE_OF;
      if (a.source == SINE)
        {
          a.hz = atof (argv[2]);
          a.level = pow (10, atof (argv[3]) / 20);
        }
      if (a.source == FILE_OF && load (argv[1]))
        usb_say ("audio play: cannot read %s", argv[1]);
    }
}
