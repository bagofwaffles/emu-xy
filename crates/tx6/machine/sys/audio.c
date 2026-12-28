/* The far side of the serial audio ports: what the converters play goes to a
   WAV file, what they hear comes from tones and WAV files that a script puts
   on the inputs.  Sample N of a file recorded here is frame N of the 48 kHz
   clock, which runs from the start of the machine, so two runs share one
   time axis.  */
#include "sim.h"
#include <math.h>

/* ---- the clock ---- */

static int first = -1;          /* cycles from the ports' start to a frame, when that was asked for */
static uint64_t place;          /* how much later than at time 0 the frames begin */

uint64_t
audio_frame_time (uint64_t frame)
{
  return (frame * CCLK_HZ + 47999) / 48000 + place;
}

uint64_t
audio_frame_at (uint64_t cycles)
{
  if (cycles <= place)
    return 0;
  return ((cycles - place) * 48000 + CCLK_HZ - 1) / CCLK_HZ;    /* the next one to come */
}

void
audio_first_frame (int cycles)
{
  first = cycles;
}

void
audio_started (uint64_t now)
{
  const uint64_t then = now + (uint64_t)first;
  if (first < 0)
    return;
  place = then - audio_frame_time (then * 48000 / CCLK_HZ);
  first = -1;
}

/* ---- the outputs ---- */

static FILE *out;
static uint64_t out_frames;

static void
le (uint8_t *p, uint32_t v, int n)
{
  for (; n; n--, v >>= 8)
    *p++ = (uint8_t)v;
}

static void
write_header (void)
{
  uint8_t h[44] = "RIFF....WAVEfmt ";
  uint32_t bytes = (uint32_t)(out_frames * AUDIO_OUTS * 4);
  le (h + 4, 36 + bytes, 4);
  le (h + 16, 16, 4);
  le (h + 20, 1, 2);
  le (h + 22, AUDIO_OUTS, 2);
  le (h + 24, 48000, 4);
  le (h + 28, 48000 * AUDIO_OUTS * 4, 4);
  le (h + 32, AUDIO_OUTS * 4, 2);
  le (h + 34, 32, 2);
  memcpy (h + 36, "data", 4);
  le (h + 40, bytes, 4);
  host_seek (out, 0, SEEK_SET);
  fwrite (h, 1, sizeof h, out);
  host_seek (out, 0, SEEK_END);
}

int
audio_record (const char *path)
{
  out = host_open (path, "wb");
  if (!out)
    return -1;
  write_header ();
  return 0;
}

static void
fill_to (uint64_t frame)
{
  static const uint8_t silence[AUDIO_OUTS * 4];
  for (; out_frames < frame; out_frames++)
    fwrite (silence, 1, sizeof silence, out);
}

/* ---- the outputs, for a program outside ---- */

enum { LIVE = 48000 };          /* frames that wait for it at most */
static float (*live)[AUDIO_OUTS];
static uint64_t live_in, live_out;      /* frames of the clock */

void
audio_live (int on)
{
  if (on && !live)
    live = calloc (LIVE, sizeof *live);
}

/* A hole when no frame was played, while the unit is off for example.  */
static void
live_fill (uint64_t frame)
{
  if (frame > live_in + LIVE)
    live_in = frame - LIVE;
  for (; live_in < frame; live_in++)
    memset (live[live_in % LIVE], 0, sizeof *live);
  if (live_out + LIVE < live_in)
    live_out = live_in - LIVE;
}

unsigned
audio_take (bfsim_t *sd, float *frames, unsigned most)
{
  unsigned n = 0;
  if (!live)
    return 0;
  live_fill (audio_frame_at (sd->cycles));
  for (; n < most && live_out < live_in; n++, live_out++)
    memcpy (frames + n * AUDIO_OUTS, live[live_out % LIVE], sizeof *live);
  return n;
}

void
audio_out (uint64_t frame, const uint32_t *slots, int n)
{
  uint8_t b[AUDIO_OUTS * 4];
  int i;
  if (live && frame >= live_in)
    {
      float *f = live[frame % LIVE];
      live_fill (frame);
      for (i = 0; i < AUDIO_OUTS; i++)
        f[i] = i < n ? (float)((int32_t)slots[i] * (1.0 / 2147483648.0)) : 0;
      live_in = frame + 1;
      if (live_out + LIVE < live_in)
        live_out = live_in - LIVE;
    }
  if (!out || frame < out_frames)
    return;
  fill_to (frame);
  for (i = 0; i < AUDIO_OUTS; i++)
    le (b + 4 * i, i < n ? slots[i] : 0, 4);
  fwrite (b, 1, sizeof b, out);
  out_frames++;
}

void
audio_end (uint64_t frames)
{
  if (!out)
    return;
  fill_to (frames);
  write_header ();
  fclose (out);
  out = NULL;
}

/* ---- the inputs ---- */

struct wave
{
  uint8_t *data;
  uint64_t frames;
  int channels, bytes;
};

static struct source
{
  enum { SILENCE, TONE, WAVE } kind;
  uint64_t start;
  double step, level;
  const struct wave *wave;
  int channel;
} in[AUDIO_INS], before[AUDIO_INS];     /* what was there up to in[].start */

static struct source *
source (int slot, uint64_t frame)
{
  struct source *s = &in[slot];
  before[slot] = *s;
  memset (s, 0, sizeof *s);
  s->start = frame;
  return s;
}

/* ---- samples from a program outside ----

   They stand in the clock's own order: those given now begin with the next
   frame, or after the ones that still wait.  They are added to what a script
   put on the input.  */

enum { GIVEN = 16384, GIVEN_AHEAD = 9600 };
static struct given { float at[GIVEN]; uint64_t end; } *given[AUDIO_INS];

void
audio_give (bfsim_t *sd, int first, int channels, const float *frames, unsigned n)
{
  const uint64_t now = audio_frame_at (sd->cycles);
  int c;
  unsigned i;
  for (c = 0; c < channels; c++)
    {
      const int slot = first + c;
      struct given *g;
      if (slot < 0 || slot >= AUDIO_INS)
        continue;
      if (!given[slot])
        given[slot] = calloc (1, sizeof **given);
      g = given[slot];
      if (g->end < now)
        g->end = now;
      for (i = 0; i < n && g->end < now + GIVEN_AHEAD; i++)
        g->at[g->end++ % GIVEN] = frames[i * channels + c];
    }
}

/* The places behind the end hold old samples.  */
static uint32_t
with_given (const struct given *g, uint64_t frame, uint32_t v)
{
  double x;
  if (frame >= g->end || frame + GIVEN_AHEAD < g->end)
    return v;
  x = floor ((double)g->at[frame % GIVEN] * 2147483648.0 + 0.5) + (int32_t)v;
  return x >= 2147483647.0 ? 0x7fffffffu : x <= -2147483648.0 ? 0x80000000u : (uint32_t)(int32_t)x;
}

uint32_t
audio_in (uint64_t frame, int slot)
{
  const struct source *s = frame < in[slot].start ? &before[slot] : &in[slot];
  uint64_t n = frame - s->start;
  uint32_t v = 0;
  switch (s->kind)
    {
    case SILENCE:
      break;
    case TONE:
      {
        double x = s->step ? s->level * sin (s->step * (double)n) : s->level;
        x = floor (x * 2147483648.0 + 0.5);
        v = x >= 2147483647.0 ? 0x7fffffffu : x <= -2147483648.0 ? 0x80000000u : (uint32_t)(int32_t)x;
        break;
      }
    case WAVE:
      if (n < s->wave->frames)
        {
          const uint8_t *p = s->wave->data + (n * s->wave->channels + s->channel) * s->wave->bytes;
          int i;
          for (i = 0; i < s->wave->bytes; i++)      /* the samples stand at the top of the slot */
            v = v >> 8 | (uint32_t)p[i] << 24;
        }
      break;
    }
  if (given[slot])
    v = with_given (given[slot], frame, v);
  return v;
}

void
audio_silence (uint64_t frame, int slot)
{
  source (slot, frame);
}

void
audio_tone (uint64_t frame, int slot, double hz, double db)
{
  struct source *s = source (slot, frame);
  s->kind = TONE;
  s->step = 2 * M_PI * hz / 48000;
  s->level = pow (10, db / 20);
}

/* 16, 24 or 32-bit PCM.  Every file is read once and stays.  */
static struct wave *
wave_read (const char *path)
{
  static struct { char *path; struct wave w; } known[32];
  uint8_t h[12], c[40];
  struct wave w = { 0 };
  FILE *f;
  int i;
  for (i = 0; i < 32 && known[i].path; i++)
    if (!strcmp (known[i].path, path))
      return &known[i].w;
  if (i == 32 || !(f = host_open (path, "rb")))
    return NULL;
  if (fread (h, 1, 12, f) == 12 && !memcmp (h, "RIFF", 4) && !memcmp (h + 8, "WAVE", 4))
    while (!w.data && fread (h, 1, 8, f) == 8)
      {
        uint32_t size = h[4] | h[5] << 8 | h[6] << 16 | (uint32_t)h[7] << 24;
        if (!memcmp (h, "fmt ", 4) && size >= 16 && size <= sizeof c)
          {
            if (fread (c, 1, size, f) != size)
              break;
            if ((c[0] == 1 || (c[0] == 0xfe && size >= 26 && c[24] == 1)) && !(c[14] & 7))
              {
                w.channels = c[2] | c[3] << 8;
                w.bytes = c[14] / 8;
              }
          }
        else if (!memcmp (h, "data", 4) && w.channels && w.bytes >= 2 && w.bytes <= 4)
          {
            if (!(w.data = malloc (size ? size : 1)))
              break;
            size = (uint32_t)fread (w.data, 1, size, f);
            w.frames = size / (w.channels * w.bytes);
          }
        else if (host_seek (f, (int64_t)size + (size & 1), SEEK_CUR))
          break;
      }
  fclose (f);
  if (!w.data)
    return NULL;
  known[i].path = strdup (path);
  known[i].w = w;
  return &known[i].w;
}

int
audio_wave (uint64_t frame, int first, int n, const char *path)
{
  const struct wave *w = wave_read (path);
  int i;
  if (!w)
    return -1;
  for (i = 0; i < n; i++)
    {
      struct source *s = source (first + i, frame);
      s->kind = WAVE;
      s->wave = w;
      s->channel = i % w->channels;
    }
  return 0;
}
