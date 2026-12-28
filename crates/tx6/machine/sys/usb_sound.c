/* A sound device for the unit's port, of audio class 1 or 2.

     sound in=N out=N [bits=16|24|32] [rates=A,B] [class=2] [interval=1..6]
           [ppm=N] [id=V:P] [midi] [any] [full]

   It has one setting for each way, asynchronous endpoints 3 without a
   feedback endpoint, and its own clock, which `ppm` moves against the
   machine's.  With `any` its rates are a range and not a list.  What it sends
   is a tone of -20 dB on each channel, 500 Hz on the first and 500 Hz more on
   each further one; an interval that the host leaves out is lost.  What it
   gets goes to a WAV file on request, and is held against its clock.  */
#include "usb_device.h"
#include <math.h>

enum { RATES = 4, CLOCK = 9, PACKET_MAX = 24 * 1024, INTERVAL_MAX = 6 };

struct way
{
  int channels, interface, bytes, max;  /* of a frame; of a packet */
  int on;
  uint64_t packets, empty, frames;
  int least, most;
  double low, high;             /* frames ahead of the clock, after the first 1000 packets */
  int fresh;                    /* the range starts again */
  uint64_t began;               /* the time of the first packet */
};

struct sound
{
  struct way in, out;
  int bits, class, interval, count, any;
  uint32_t rate[RATES], now;
  double ppm;
  int16_t volume;
  uint64_t lost;
  uint8_t rest[PACKET_MAX];     /* the pieces of a packet */
  int rest_at, rest_len;
  FILE *record;
  uint32_t recorded;
};

/* ---- its descriptors ---- */

static double
interval_time (const struct device *d, const struct sound *s)
{
  return (d->high ? 125e-6 : 1e-3) * (1 << (s->interval - 1));
}

static int
packet_size (struct device *d, struct sound *s, struct way *w)
{
  uint32_t top = 0;
  int i, pieces;
  d->high = !d->full;
  for (i = 0; i < s->count; i++)
    top = s->rate[i] > top ? s->rate[i] : top;
  w->max = ((int)ceil (top * interval_time (d, s)) + 1) * w->bytes;
  pieces = (w->max + 1023) / 1024;
  return pieces < 2 ? w->max : (w->max + pieces - 1) / pieces | (pieces - 1) << 11;
}

static void
add_way_1 (struct device *d, struct sound *s, struct way *w, int in)
{
  const int size = packet_size (d, s, w), n = 8 + 3 * s->count, itf = w->interface;
  uint8_t f[8 + 3 * RATES] = { (uint8_t)n, 0x24, 2, 1, (uint8_t)w->channels, (uint8_t)(s->bits / 8), (uint8_t)s->bits,
                               (uint8_t)(s->any ? 0 : s->count) };
  int i;
  for (i = 0; i < s->count; i++)
    f[8 + 3 * i] = (uint8_t)s->rate[i], f[9 + 3 * i] = (uint8_t)(s->rate[i] >> 8), f[10 + 3 * i] = (uint8_t)(s->rate[i] >> 16);
  device_add (d, (const uint8_t[]){ 9, 4, (uint8_t)itf, 0, 0, 1, 2, 0, 0, 9, 4, (uint8_t)itf, 1, 1, 1, 2, 0, 0 }, 18);
  device_add (d, (const uint8_t[]){ 7, 0x24, 1, in ? 4 : 1, 1, 1, 0 }, 7);
  device_add (d, f, n);
  device_add (d, (const uint8_t[]){ 9, 5, in ? 0x83 : 0x03, 5, (uint8_t)size, (uint8_t)(size >> 8), (uint8_t)s->interval, 0, 0,
                                    7, 0x25, 1, 1, 0, 0, 0 }, 16);
}

static void
class_1 (struct device *d, struct sound *s, int streams, int midi)
{
  const int listed = streams + midi, total = 8 + listed + (s->out.channels ? 12 + 9 : 0) + (s->in.channels ? 12 + 9 + 9 : 0);
  uint8_t head[8 + 4] = { (uint8_t)(8 + listed), 0x24, 1, 0, 1, (uint8_t)total, (uint8_t)(total >> 8), (uint8_t)listed, 1, 2, 3 };
  device_add (d, (const uint8_t[]){ 9, 4, 0, 0, 0, 1, 1, 0, 0 }, 9);
  device_add (d, head, 8 + listed);
  if (s->out.channels)
    device_add (d, (const uint8_t[]){ 12, 0x24, 2, 1, 1, 1, 0, (uint8_t)s->out.channels, 0, 0, 0, 0,
                                      9, 0x24, 3, 2, 1, 3, 0, 1, 0 }, 21);
  if (s->in.channels)
    device_add (d, (const uint8_t[]){ 12, 0x24, 2, 3, 1, 2, 0, (uint8_t)s->in.channels, 0, 0, 0, 0,
                                      9, 0x24, 6, 6, 3, 1, 3, 0, 0, 9, 0x24, 3, 4, 1, 1, 0, 6, 0 }, 30);
  if (s->out.channels)
    add_way_1 (d, s, &s->out, 0);
  if (s->in.channels)
    add_way_1 (d, s, &s->in, 1);
}

static void
add_way_2 (struct device *d, struct sound *s, struct way *w, int in)
{
  const int size = packet_size (d, s, w), itf = w->interface;
  device_add (d, (const uint8_t[]){ 9, 4, (uint8_t)itf, 0, 0, 1, 2, 0x20, 0, 9, 4, (uint8_t)itf, 1, 1, 1, 2, 0x20, 0 }, 18);
  device_add (d, (const uint8_t[]){ 16, 0x24, 1, in ? 4 : 1, 0, 1, 1, 0, 0, 0, (uint8_t)w->channels, 0, 0, 0, 0, 0 }, 16);
  device_add (d, (const uint8_t[]){ 6, 0x24, 2, 1, (uint8_t)(s->bits / 8), (uint8_t)s->bits }, 6);
  device_add (d, (const uint8_t[]){ 7, 5, in ? 0x83 : 0x03, 5, (uint8_t)size, (uint8_t)(size >> 8), (uint8_t)s->interval,
                                    8, 0x25, 1, 0, 0, 0, 0, 0 }, 15);
}

static void
class_2 (struct device *d, struct sound *s, int streams)
{
  const int total = 9 + 8 + (s->out.channels ? 17 + 12 : 0) + (s->in.channels ? 17 + 12 : 0);
  device_add (d, (const uint8_t[]){ 8, 11, 0, (uint8_t)(1 + streams), 1, 0, 0x20, 0, 9, 4, 0, 0, 0, 1, 1, 0x20, 0 }, 17);
  device_add (d, (const uint8_t[]){ 9, 0x24, 1, 0, 2, 8, (uint8_t)total, (uint8_t)(total >> 8), 0,
                                    8, 0x24, 10, CLOCK, 3, 7, 0, 0 }, 17);
  if (s->out.channels)
    device_add (d, (const uint8_t[]){ 17, 0x24, 2, 1, 1, 1, 0, CLOCK, (uint8_t)s->out.channels, 0, 0, 0, 0, 0, 0, 0, 0,
                                      12, 0x24, 3, 2, 1, 3, 0, 1, CLOCK, 0, 0, 0 }, 29);
  if (s->in.channels)
    device_add (d, (const uint8_t[]){ 17, 0x24, 2, 3, 1, 2, 0, CLOCK, (uint8_t)s->in.channels, 0, 0, 0, 0, 0, 0, 0, 0,
                                      12, 0x24, 3, 4, 1, 1, 0, 3, CLOCK, 0, 0, 0 }, 29);
  if (s->out.channels)
    add_way_2 (d, s, &s->out, 0);
  if (s->in.channels)
    add_way_2 (d, s, &s->in, 1);
}

static int
number (int argc, char **argv, const char *key, int other)
{
  const char *w = device_word (argc, argv, key);
  return w ? atoi (w) : other;
}

static int
make (struct device *d, int argc, char **argv)
{
  struct sound *s = calloc (1, sizeof *s);
  const char *w = device_word (argc, argv, "rates");
  const int midi = device_has (argc, argv, "midi");
  int vendor = 0x1209, product = 0x0002, streams;
  char *end;
  d->own = s;
  s->in.channels = number (argc, argv, "in", 2);
  s->out.channels = number (argc, argv, "out", 2);
  s->bits = number (argc, argv, "bits", 16);
  s->class = number (argc, argv, "class", 1);
  s->interval = number (argc, argv, "interval", 1);
  s->ppm = number (argc, argv, "ppm", 0);
  s->any = device_has (argc, argv, "any");
  for (w = w ? w : "48000"; *w && s->count < RATES; w = *end ? end + 1 : end)
    {
      s->rate[s->count++] = (uint32_t)strtoull (w, &end, 10);
      if (end == w)
        return 0;
    }
  if (s->in.channels < 0 || s->in.channels > 16 || s->out.channels < 0 || s->out.channels > 16
      || (s->bits != 16 && s->bits != 24 && s->bits != 32) || (s->class != 1 && s->class != 2) || s->interval < 1
      || s->interval > INTERVAL_MAX || (s->any && (s->class == 2 || s->count != 2))
      || !device_number_pair (device_word (argc, argv, "id"), &vendor, &product))
    return 0;
  s->now = s->rate[0];
  s->in.bytes = s->in.channels * s->bits / 8;
  s->out.bytes = s->out.channels * s->bits / 8;
  streams = !!s->in.channels + !!s->out.channels;
  s->out.interface = 1;
  s->in.interface = streams;
  device_is (d, vendor, product, s->class == 2 ? 0xef0201 : 0, "Bench", "Sound", NULL);
  device_config (d, 1 + streams + midi, 100);
  if (s->class == 2)
    class_2 (d, s, streams);
  else
    class_1 (d, s, streams, midi);
  if (midi)
    device_add_midi (d, 1 + streams, 1);
  return s->in.max <= PACKET_MAX && s->out.max <= PACKET_MAX;
}

/* ---- the clock ---- */

/* Frames of the device's own clock since a way began.  */
static double
passed (const struct device *d, const struct sound *s, const struct way *w)
{
  return (double)(d->sd->cycles - w->began) / (double)MS (1000) * s->now * (1 + s->ppm * 1e-6);
}

static void
counted (struct way *w, int frames, double ahead)
{
  if (!w->packets++)
    {
      w->least = frames;
      w->most = frames;
    }
  w->empty += !frames;
  w->frames += frames;
  if (frames < w->least)
    w->least = frames;
  if (frames > w->most)
    w->most = frames;
  if (w->packets < 1000)
    return;
  if (w->fresh || ahead < w->low)
    w->low = ahead;
  if (w->fresh || ahead > w->high)
    w->high = ahead;
  w->fresh = 0;
}

static void
begin (struct way *w)
{
  w->packets = w->empty = w->frames = 0;
  w->least = w->most = 0;
  w->low = w->high = 0;
  w->fresh = 1;
}

/* ---- sound files ---- */

static void
le (uint8_t *p, uint32_t v, int n)
{
  for (; n; n--, v >>= 8)
    *p++ = (uint8_t)v;
}

static void
header (struct sound *s)
{
  const uint32_t size = s->recorded * (uint32_t)s->out.bytes;
  uint8_t h[44] = "RIFF....WAVEfmt ";
  le (h + 4, 36 + size, 4);
  le (h + 16, 16, 4);
  le (h + 20, 1, 2);
  le (h + 22, (uint32_t)s->out.channels, 2);
  le (h + 24, s->now, 4);
  le (h + 28, s->now * (uint32_t)s->out.bytes, 4);
  le (h + 32, (uint32_t)s->out.bytes, 2);
  le (h + 34, (uint32_t)s->bits, 2);
  memcpy (h + 36, "data", 4);
  le (h + 40, size, 4);
  host_seek (s->record, 0, SEEK_SET);
  fwrite (h, 1, sizeof h, s->record);
  host_seek (s->record, 0, SEEK_END);
}

static void
record (struct sound *s, const char *path)
{
  if (s->record)
    {
      header (s);
      fclose (s->record);
    }
  s->recorded = 0;
  s->record = path ? host_open (path, "wb") : NULL;
  if (s->record)
    header (s);
}

/* ---- packets ---- */

static int
fill (const struct sound *s, uint8_t *b, int frames)
{
  uint8_t *q = b;
  int i, c, k;
  for (i = 0; i < frames; i++)
    for (c = 0; c < s->in.channels; c++)
      {
        const double at = (double)(s->in.frames + i) / s->now;
        const uint32_t v = (uint32_t)(int32_t)lrint (214748364.0 * sin (2 * M_PI * 500 * (c + 1) * at));
        for (k = 4 - s->bits / 8; k < 4; k++)
          *q++ = (uint8_t)(v >> 8 * k);
      }
  return (int)(q - b);
}

static enum usb_answer
in (struct device *d, int ep, struct usb_packet *p)
{
  struct sound *s = d->own;
  struct way *w = &s->in;
  const int piece = w->max > 1024 ? (w->max + (w->max + 1023) / 1024 - 1) / ((w->max + 1023) / 1024) : w->max;
  if (ep == 1 && d->midi)
    return device_in_midi (d, ep, p);
  if (!w->on)
    return USB_SILENT;
  if (s->rest_at >= s->rest_len)
    {
      double due;
      int frames;
      if (!w->packets)
        w->began = d->sd->cycles - (uint64_t)(interval_time (d, s) * MS (1000));
      due = passed (d, s, w) - (double)(w->frames + s->lost);
      frames = due > 0 ? (int)due : 0;
      if (frames > w->max / w->bytes)
        {
          s->lost += frames - w->max / w->bytes;
          frames = w->max / w->bytes;
        }
      s->rest_len = fill (s, s->rest, frames);
      s->rest_at = 0;
      counted (w, frames, 0);
    }
  p->len = s->rest_len - s->rest_at < piece ? s->rest_len - s->rest_at : piece;
  memcpy (p->data, s->rest + s->rest_at, p->len);
  s->rest_at += p->len;
  p->more = s->rest_at < s->rest_len;
  return USB_ACK;
}

static enum usb_answer
out (struct device *d, int ep, const struct usb_packet *p)
{
  struct sound *s = d->own;
  struct way *w = &s->out;
  int frames;
  if (ep == 2 && d->midi)
    return device_out_midi (d, ep, p);
  if (!w->on)
    return USB_ACK;
  if (w->max < p->len)
    device_say (d, "sound out: a packet of %d bytes, %d are the most", p->len, w->max);
  if (!w->packets)
    w->began = d->sd->cycles;
  frames = p->len / w->bytes;
  if (p->len % w->bytes && !p->more)
    device_say (d, "sound out: a packet of %d bytes is no whole number of frames", p->len);
  counted (w, frames, (double)(w->frames + frames) - passed (d, s, w));
  if (s->record)
    {
      fwrite (p->data, 1, p->len, s->record);
      s->recorded += frames;
    }
  return USB_ACK;
}

static void
way_says (struct device *d, const char *name, const struct way *w)
{
  device_say (d, "sound %s %llu packets, %llu empty, %llu frames, %d to %d", name, (unsigned long long)w->packets,
              (unsigned long long)w->empty, (unsigned long long)w->frames, w->least, w->most);
}

static void
says (struct device *d)
{
  struct sound *s = d->own;
  if (s->out.channels)
    {
      way_says (d, "out", &s->out);
      device_say (d, "sound out %.1f to %.1f frames ahead", s->out.low, s->out.high);
      s->out.fresh = 1;
    }
  if (s->in.channels)
    {
      way_says (d, "in", &s->in);
      device_say (d, "sound in lost %llu frames", (unsigned long long)s->lost);
    }
}

/* ---- requests ---- */

static void
alternate (struct device *d, int interface, int alt)
{
  struct sound *s = d->own;
  struct way *w = interface == s->in.interface && s->in.channels ? &s->in : &s->out;
  if (interface < 1 || interface > !!s->in.channels + !!s->out.channels)
    return;
  if (w->on && !alt)
    way_says (d, w == &s->in ? "in" : "out", w);
  w->on = alt;
  begin (w);
  if (w == &s->in)
    {
      s->rest_at = s->rest_len = 0;
      s->lost = 0;
    }
}

static int
give16 (uint8_t *b, int v)
{
  b[0] = (uint8_t)v;
  b[1] = (uint8_t)(v >> 8);
  return 2;
}

static int
control (struct device *d, const uint8_t r[8], uint8_t *b, int len)
{
  struct sound *s = d->own;
  const int what = r[0] << 8 | r[1], selector = r[3], entity = r[5];
  int i;
  if (s->class == 1 && (what == 0x2201 || what == 0xa281) && selector == 1)
    {
      if (what == 0xa281)
        return le (b, s->now, 3), 3;
      s->now = b[0] | b[1] << 8 | (uint32_t)b[2] << 16;
      return 0;
    }
  if (s->class == 1 && entity == 6 && selector == 2)
    switch (what)
      {
      case 0xa181: return give16 (b, s->volume);
      case 0xa182: return give16 (b, -0x3c00);
      case 0xa183: return give16 (b, 0x0600);
      case 0xa184: return give16 (b, 0x0100);
      case 0x2101: s->volume = (int16_t)(b[0] | b[1] << 8); return 0;
      }
  if (s->class == 1 && entity == 6 && selector == 1 && (what == 0x2101 || what == 0xa181))
    return what == 0x2101 ? 0 : (b[0] = 0, 1);
  if (s->class == 2 && entity == CLOCK && selector == 1)
    switch (what)
      {
      case 0xa101: return le (b, s->now, 4), 4;
      case 0x2101: s->now = b[0] | b[1] << 8 | b[2] << 16 | (uint32_t)b[3] << 24; return 0;
      case 0xa102:
        give16 (b, s->count);
        for (i = 0; i < s->count; i++)
          {
            le (b + 2 + 12 * i, s->rate[i], 4);
            le (b + 6 + 12 * i, s->rate[i], 4);
            le (b + 10 + 12 * i, 0, 4);
          }
        return 2 + 12 * s->count;
      }
  return -1;
}

static void
reset (struct device *d)
{
  struct sound *s = d->own;
  s->in.on = s->out.on = 0;
  device_reset_midi (d);
}

static int
check (int argc, char **argv)
{
  if (argc == 3 && !strcmp (argv[0], "sound") && (!strcmp (argv[1], "record") || !strcmp (argv[1], "ppm")))
    return 1;
  return argc == 2 && !strcmp (argv[0], "sound") && !strcmp (argv[1], "say") ? 1 : device_check_midi (argc, argv);
}

static void
request (struct device *d, int argc, char **argv)
{
  struct sound *s = d->own;
  if (strcmp (argv[0], "sound"))
    {
      if (d->midi)
        device_request_midi (d, argc, argv);
    }
  else if (!strcmp (argv[1], "say"))
    says (d);
  else if (!strcmp (argv[1], "ppm"))
    s->ppm = atof (argv[2]);
  else
    record (s, strcmp (argv[2], "off") ? argv[2] : NULL);
}

static void
gone (struct device *d)
{
  record (d->own, NULL);
}

const struct kind kind_sound = {
  .name = "sound", .make = make, .check = check, .request = request, .reset = reset, .alternate = alternate,
  .control = control, .in = in, .out = out, .gone = gone
};
