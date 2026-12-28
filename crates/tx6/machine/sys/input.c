/* The controls of the unit and a script that works them.  With the Nordic
   emulated they act on its pins and converters (arm/nrf52.c), without it
   on the serial peer (peer.c), so a script does the same in both.

   A script line is "at TIME WHAT": TIME in virtual milliseconds from the
   start, or +MS after the line before.  The README lists the actions.  */
#include "sim.h"
#include "../arm/nrf52.h"
#include "../arm/usb_c.h"
#include "usb.h"
#include <ctype.h>

struct input g_input = {
  .knob = { [0 ... 23] = 0x80 },
  .percent = 80, .temp = 25, .milliamp = -120, .millivolt = 3900,
  .supply = 0, .power_switch = 1,
};

enum action { BUTTON, KNOB, ENCODER, JACK, JACK_CUE, JACK_AUX, BATTERY, SUPPLY, SWITCH, BOOTKEY, SEND, ASK, USB, TYPEC, STOP, TONE, WAVE, SILENCE, POKE, PEEK, FLASH, WIRE, NOISE };

struct step
{
  uint64_t when;
  enum action what;
  int index, value, over;       /* over: duration in ms */
  int extra[3];
  int late;                     /* the debounce time is over */
  uint8_t data[250];
  int len;
  uint64_t frame;               /* of the sound clock: where a sound begins */
  double hz, db;                /* of a tone */
  char *path;                   /* of a WAV file */
  char *words[12];              /* USB, TYPEC */
};

static struct step *steps;
static int n_steps, next_step;
static ev_t step_ev, ramp_ev;

/* Values on their way: 24 knobs and faders, and the encoder.  */
static struct ramp { int from, to; uint64_t start, end; } ramps[25];

/* ---- the state reaches the machine ---- */

static void
knob_changed (bfsim_t *sd, int i)
{
  if (sd->nrf)
    nrf_input_knob (sd->nrf, i, g_input.knob[i]);
}

static void
supply_changed (bfsim_t *sd)
{
  if (sd->nrf)
    nrf_input_supply (sd->nrf, g_input.supply, g_input.power_switch);
}

static void
battery_changed (bfsim_t *sd)
{
  if (sd->nrf)
    nrf_input_battery (sd->nrf, g_input.percent, g_input.temp, g_input.milliamp, g_input.millivolt);
  else
    peer_battery ();
}

static void
ramp_tick (bfsim_t *sd, void *arg)
{
  int i, more = 0, knobs = 0;
  (void)arg;
  for (i = 0; i < 25; i++)
    {
      struct ramp *r = &ramps[i];
      uint64_t time = r->end - r->start;
      int v;
      if (!r->end)
        continue;
      if (sd->cycles >= r->end)
        {
          v = r->to;
          r->end = 0;
        }
      else
        {
          v = r->from + (int)((int64_t)(r->to - r->from) * (int64_t)(sd->cycles - r->start) / (int64_t)(r->end - r->start));
          more = 1;
        }
      if (i < 24)
        {
          if (g_input.knob[i] != v)
            {
              g_input.knob[i] = v;
              knob_changed (sd, i);
              knobs = 1;
            }
        }
      else if (sd->nrf)
        nrf_input_angle (sd->nrf, v);
      else
        {
          /* v counts in 26ths of a step, as the sensor does */
          int now = v / 26 - g_input.steps;
          if (now)
            {
              uint64_t ms = time / MS (1);
              int rpm = ms ? (int)((int64_t)abs (r->to - r->from) * 60000 / 1024 / (int64_t)ms) : 255;
              g_input.steps += now;
              peer_encoder (now, rpm > 255 ? 255 : rpm);
            }
        }
    }
  if (knobs && !sd->nrf)
    peer_knobs ();
  if (more)
    sched_in (sd, &ramp_ev, MS (2));
}

static void
ramp (bfsim_t *sd, int i, int from, int to, int ms)
{
  ramps[i].from = from;
  ramps[i].to = to;
  ramps[i].start = sd->cycles;
  ramps[i].end = sd->cycles + MS (ms) + 1;
  if (!ramp_ev.armed)
    sched_in (sd, &ramp_ev, ms ? MS (2) : 1);
}

static void add (struct step *s);
static int angle;               /* where the encoder will stand */

static void
act (bfsim_t *sd, struct step *s)
{
  int i;
  if (!sd->nrf && !s->late && !s->value && (s->what == BUTTON || s->what == JACK))
    {
      /* The Nordic reports the end of a press 20 ms later, of a plug 250 ms.  */
      struct step end = *s;
      end.late = 1;
      end.when = sd->cycles + MS (s->what == BUTTON ? 20 : 250);
      add (&end);
      return;
    }
  switch (s->what)
    {
    case BUTTON:
      g_input.button[s->index] = s->value;
      if (sd->nrf)
        nrf_input_button (sd->nrf, s->index, s->value);
      else
        peer_button (s->index, s->value);
      break;
    case KNOB:
      ramp (sd, s->index, g_input.knob[s->index], s->value, s->over);
      break;
    case ENCODER:
      ramp (sd, 24, angle, angle + 26 * s->value, s->over ? s->over : 40 * abs (s->value));
      angle += 26 * s->value;
      break;
    case JACK:
      g_input.jack[s->index] = s->value;
      if (sd->nrf)
        nrf_input_jack (sd->nrf, s->index, s->value);
      else
        peer_jack (s->index, s->value);
      break;
    case JACK_CUE:
    case JACK_AUX:
      twi_jack (sd, s->what == JACK_CUE ? TWI_JACK_CUE : TWI_JACK_AUX, s->value, s->index);
      break;
    case BATTERY:
      g_input.percent = s->value;
      if (s->extra[0] != INT32_MIN) g_input.temp = s->extra[0];
      if (s->extra[1] != INT32_MIN) g_input.milliamp = s->extra[1];
      if (s->extra[2] != INT32_MIN) g_input.millivolt = s->extra[2];
      battery_changed (sd);
      break;
    case SUPPLY:
      g_input.supply = s->value;
      supply_changed (sd);
      if (!sd->nrf)
        peer_battery ();
      break;
    case SWITCH:
      g_input.power_switch = s->value;
      supply_changed (sd);
      if (!sd->nrf)
        peer_switch (s->value);
      break;
    case BOOTKEY:
      bf_boot_key (sd, !s->value);
      break;
    case SEND:
      if (sd->nrf)
        sim_log (sd, "script: 'send' works without the Nordic only");
      else
        peer_send (sd, 0, s->index, s->data, s->len);
      break;
    case WIRE:
      if (sd->nrf)
        sim_log (sd, "script: 'wire' works without the Nordic only");
      else
        peer_wire (s->data, s->len);
      break;
    case ASK:
      if (sd->nrf)
        peer_ask (sd, s->value, s->index, s->data, s->len);
      else
        sim_log (sd, "script: 'ask' works with the Nordic only");
      break;
    case POKE:
      bus_write_block (sd, (uint32_t)s->index, s->data, (uint32_t)s->len);
      break;
    case PEEK:
      {
        uint8_t b[256];
        char head[24];
        int i;
        for (i = 0; i < s->value; i++)
          b[i] = (uint8_t)bus_read (sd, (uint32_t)s->index + i, 1);
        snprintf (head, sizeof head, "memory %08x", (unsigned)s->index);
        ev_hex (sd, sd->cycles, head, b, (uint32_t)s->value);
        break;
      }
    case USB:
      if (!strcmp (s->words[0], "plug") || !strcmp (s->words[0], "unplug"))
        {
          g_input.supply = s->words[0][0] == 'p';       /* the cable brings the supply too */
          supply_changed (sd);
        }
      usb_host_request (sd, s->len, s->words);
      break;
    case TYPEC:
      if (sd->nrf)
        usb_c_script (sd->nrf, s->len, s->words);
      else
        sim_log (sd, "script: 'typec' works with the Nordic only");
      break;
    case STOP:
      sd->running = 0;
      sd->halt_reason = "stopped by the script";
      break;
    case TONE:
      for (i = 0; i < s->value; i++)
        audio_tone (s->frame, s->index + i, s->hz, s->db);
      break;
    case WAVE:
      if (audio_wave (s->frame, s->index, s->value, s->path) < 0)
        {
          sd->running = 0;
          sd->exit_code = 1;
          sd->halt_reason = "the script names a sound file that is not 16, 24 or 32-bit PCM";
          sim_print ("cannot use %s\n", s->path);
        }
      break;
    case FLASH:
      sd->flash_erase = MS (s->value);
      sd->flash_program = US (s->len);
      break;
    case NOISE:
      if (!sd->nrf)
        sim_log (sd, "script: 'noise' works with the Nordic only");
      sd->noise = s->value;
      sd->noise_state = (uint64_t)s->len * 0x9e3779b97f4a7c15ull;
      break;
    case SILENCE:
      for (i = 0; i < s->value; i++)
        audio_silence (s->frame, s->index + i);
      break;
    }
}

static void
run_steps (bfsim_t *sd, void *arg)
{
  (void)arg;
  while (next_step < n_steps && steps[next_step].when <= sd->cycles)
    {
      struct step s = steps[next_step++];
      act (sd, &s);
    }
  if (next_step < n_steps)
    sched_at (sd, &step_ev, steps[next_step].when);
}

/* ---- the script ---- */

static const char *const button_names[12] = {
  "track1", "track2", "track3", "track4", "track5", "track6", "encoder", "fx1", "fx2", "shift", "aux", "cue"
};

static int
number (const char *s, int lo, int hi, int *v)
{
  char *end;
  long long n;
  if (!s)
    return 0;
  n = strtoll (s, &end, 10);
  if (end == s || *end || n < lo || n > hi)
    return 0;
  *v = (int)n;
  return 1;
}

static int
word (const char *s, const char *off, const char *on, int *v)
{
  if (s && !strcmp (s, off)) { *v = 0; return 1; }
  if (s && !strcmp (s, on)) { *v = 1; return 1; }
  return 0;
}

static void
add (struct step *s)
{
  int i = n_steps++;
  steps = realloc (steps, n_steps * sizeof *steps);
  while (i > 0 && steps[i - 1].when > s->when)
    {
      steps[i] = steps[i - 1];
      i--;
    }
  steps[i] = *s;
}

static int
real (const char *s, double lo, double hi, double *v)
{
  char *end;
  *v = strtod (s, &end);
  return end != s && !*end && *v >= lo && *v <= hi;
}

/* "1" to "6" are the two sides of a track, "1l" and "1r" one of them, "mic"
   the microphone.  The first slot goes to index, the number to value.  */
static int
audio_input (const char *w, struct step *s)
{
  int track = w[0] - '1';
  if (!strcmp (w, "mic"))
    {
      s->index = AUDIO_MIC;
      s->value = 1;
      return 1;
    }
  s->index = 2 * track + (w[1] == 'r');
  s->value = w[1] ? 1 : 2;
  return track >= 0 && track < 6 && (!w[1] || ((w[1] == 'l' || w[1] == 'r') && !w[2]));
}

/* One action from its words; 0 if it makes no sense.  */
static int
parse (struct step *s, char **w, int n)
{
  int i;
  char *over = n >= 3 && !strcmp (w[n - 2], "over") ? w[n - 1] : NULL;
  if (over)
    {
      if (!number (over, 0, 1000000, &s->over))
        return 0;
      n -= 2;
    }
  if (!strcmp (w[0], "button") && n >= 3)
    {
      for (i = 0; i < 12; i++)
        if (!strcmp (w[1], button_names[i]))
          break;
      if (i == 12 && !number (w[1], 0, 11, &i))
        return 0;
      s->what = BUTTON;
      s->index = i;
      if (!strcmp (w[2], "press"))
        {
          struct step up = *s;
          int ms = 60;
          if (n == 4 && !number (w[3], 1, 1000000, &ms))
            return 0;
          up.when += MS (ms);
          add (&up);
          s->value = 1;
          return n <= 4;
        }
      return n == 3 && word (w[2], "up", "down", &s->value);
    }
  if (!strcmp (w[0], "knob") && n == 3 && strlen (w[1]) == 3 && w[1][1] == '.')
    {
      int row = w[1][0] - '1', track = w[1][2] - '1';
      s->what = KNOB;
      s->index = row * 6 + track;
      return row >= 0 && row < 3 && track >= 0 && track < 6 && number (w[2], 0, 255, &s->value);
    }
  if (!strcmp (w[0], "fader") && n == 3 && number (w[1], 1, 6, &i))
    {
      s->what = KNOB;
      s->index = 18 + i - 1;
      return number (w[2], 0, 255, &s->value);
    }
  if (!strcmp (w[0], "encoder") && n == 2)
    {
      s->what = ENCODER;
      return number (w[1][0] == '+' ? w[1] + 1 : w[1], -1000, 1000, &s->value);
    }
  if (!strcmp (w[0], "jack") && n >= 3 && word (w[2], "out", "in", &s->value))
    {
      s->what = !strcmp (w[1], "cue") ? JACK_CUE : !strcmp (w[1], "aux") ? JACK_AUX : JACK;
      if (s->what == JACK_CUE && n == 4 && !strcmp (w[3], "mic"))
        {
          s->index = 1;
          return 1;
        }
      if (s->what != JACK)
        return n == 3;
      if (!strcmp (w[1], "main"))
        s->index = 6;
      else if (number (w[1], 1, 6, &i))
        s->index = i - 1;
      else
        return 0;
      return n == 3;
    }
  if (!strcmp (w[0], "battery") && n >= 2 && number (w[1], 0, 100, &s->value))
    {
      static const char *const names[3] = { "temp", "current", "voltage" };
      int k;
      s->what = BATTERY;
      s->extra[0] = s->extra[1] = s->extra[2] = INT32_MIN;
      for (i = 2; i + 1 < n; i += 2)
        {
          for (k = 0; k < 3; k++)
            if (!strcmp (w[i], names[k]))
              break;
          if (k == 3 || !number (w[i + 1], -30000, 30000, &s->extra[k]))
            return 0;
        }
      return i == n;
    }
  if (!strcmp (w[0], "supply") && n == 2)
    {
      s->what = SUPPLY;
      return word (w[1], "off", "on", &s->value);
    }
  if (!strcmp (w[0], "switch") && n == 2)
    {
      s->what = SWITCH;
      return word (w[1], "off", "on", &s->value);
    }
  if (!strcmp (w[0], "bootkey") && n == 2)
    {
      s->what = BOOTKEY;
      return word (w[1], "up", "down", &s->value);
    }
  if (!strcmp (w[0], "peek") && n == 3)
    {
      s->what = PEEK;
      s->index = (int)strtoull (w[1], NULL, 16);
      return number (w[2], 1, 256, &s->value);
    }
  if (!strcmp (w[0], "pass") && n >= 3 && number (w[1], 0, 15, &s->value))
    {
      w[1] = "ask";     /* the same behind the node */
      w++;
      n--;
    }
  if ((!strcmp (w[0], "send") || !strcmp (w[0], "ask") || !strcmp (w[0], "poke") || !strcmp (w[0], "wire")) && n >= 2)
    {
      s->what = w[0][0] == 's' ? SEND : w[0][0] == 'a' ? ASK : w[0][0] == 'p' ? POKE : WIRE;
      s->index = s->what == WIRE ? 0 : (int)strtoull (w[1], NULL, 16);
      for (i = s->what == WIRE ? 1 : 2; i < n; i++)
        {
          const char *p = w[i];
          for (; isxdigit ((unsigned char)p[0]) && isxdigit ((unsigned char)p[1]); p += 2)
            {
              char b[3] = { p[0], p[1], 0 };
              if (s->len == (int)sizeof s->data)
                return 0;
              s->data[s->len++] = (uint8_t)strtoull (b, NULL, 16);
            }
          if (*p)
            return 0;
        }
      return 1;
    }
  if (!strcmp (w[0], "tone") && n == 4)
    {
      s->what = TONE;
      return audio_input (w[1], s) && real (w[2], 0, 24000, &s->hz) && real (w[3], -200, 0, &s->db);
    }
  if (!strcmp (w[0], "wave") && n == 3)
    {
      s->what = WAVE;
      s->path = strdup (w[2]);
      return audio_input (w[1], s);
    }
  if (!strcmp (w[0], "silence") && n == 2)
    {
      s->what = SILENCE;
      return audio_input (w[1], s);
    }
  if (!strcmp (w[0], "flash") && n == 3)
    {
      s->what = FLASH;
      return number (w[1], 0, 10000, &s->value) && number (w[2], 0, 100000, &s->len);
    }
  if (!strcmp (w[0], "noise") && (n == 2 || n == 3))
    {
      s->what = NOISE;
      s->len = 1;
      return number (w[1], 0, 1000, &s->value) && (n == 2 || number (w[2], 1, 1000000, &s->len));
    }
  if (!strcmp (w[0], "usb") && n >= 2 && n <= 13 && usb_host_check (n - 1, w + 1))
    {
      s->what = USB;
      for (s->len = 0; s->len < n - 1; s->len++)
        s->words[s->len] = strdup (w[1 + s->len]);
      return 1;
    }
  if (!strcmp (w[0], "typec") && n >= 2 && n <= 13 && usb_c_script (NULL, n - 1, w + 1))
    {
      s->what = TYPEC;
      for (s->len = 0; s->len < n - 1; s->len++)
        s->words[s->len] = strdup (w[1 + s->len]);
      return 1;
    }
  if (!strcmp (w[0], "stop") && n == 1)
    {
      s->what = STOP;
      return 1;
    }
  return 0;
}

int
input_script (bfsim_t *sd, const char *path)
{
  FILE *f = host_open (path, "rb");
  char line[1024], copy[1024];
  int nr = 0;
  double at = 0;
  (void)sd;
  if (!f)
    {
      sim_print ("cannot read the script %s\n", path);
      return -1;
    }
  while (fgets (line, sizeof line, f))
    {
      char *w[64], *t, *end;
      int n = 0;
      struct step s;
      nr++;
      strcpy (copy, line);
      if ((t = strchr (line, '#')))
        *t = 0;
      for (t = strtok (line, " \t\r\n"); t && n < 64; t = strtok (NULL, " \t\r\n"))
        w[n++] = t;
      if (!n)
        continue;
      memset (&s, 0, sizeof s);
      if (n >= 3 && !strcmp (w[0], "at"))
        {
          double ms = strtod (w[1], &end);
          at = w[1][0] == '+' ? at + ms : ms;
          s.when = (uint64_t)(at * (double)MS (1));
          if (!*end && at >= 0 && parse (&s, w + 2, n - 2))
            {
              if (s.what == TONE || s.what == WAVE || s.what == SILENCE)
                {
                  /* known in time, so that it begins at the very sample */
                  s.frame = audio_frame_at (s.when);
                  s.when = s.when > US (50) ? s.when - US (50) : 0;
                }
              add (&s);
              continue;
            }
        }
      sim_print ("%s:%d: not understood: %s", path, nr, copy);
      fclose (f);
      return -1;
    }
  fclose (f);
  return 0;
}

/* Steps at time 0 set the state that the machine starts with.  */
void
input_init (bfsim_t *sd)
{
  int i;
  step_ev.fn = run_steps;
  step_ev.name = "script";
  step_ev.outside = 1;
  ramp_ev.fn = ramp_tick;
  ramp_ev.name = "ramp";
  while (next_step < n_steps && steps[next_step].when == 0)
    {
      struct step s = steps[next_step++];
      if (s.what == KNOB)
        g_input.knob[s.index] = s.value;
      else
        act (sd, &s);
    }
  if (sd->nrf)
    {
      for (i = 0; i < 24; i++)
        nrf_input_knob (sd->nrf, i, g_input.knob[i]);
      nrf_input_battery (sd->nrf, g_input.percent, g_input.temp, g_input.milliamp, g_input.millivolt);
      nrf_input_supply (sd->nrf, g_input.supply, g_input.power_switch);
    }
  if (next_step < n_steps)
    sched_at (sd, &step_ev, steps[next_step].when);
}

/* ---- from a program outside, at once ---- */

/* Steps that this one brought along, such as the end of a press.  */
static void
act_now (bfsim_t *sd, struct step *s)
{
  s->when = sd->cycles;
  if (next_step == n_steps)
    next_step = n_steps = 0;
  act (sd, s);
  if (next_step < n_steps)
    sched_at (sd, &step_ev, steps[next_step].when);
}

int
input_do (bfsim_t *sd, const char *action)
{
  char line[1024], *w[64], *t;
  struct step s = { .when = sd->cycles };
  int n = 0;
  if (strlen (action) >= sizeof line)
    return -1;
  strcpy (line, action);
  for (t = strtok (line, " \t\r\n"); t && n < 64; t = strtok (NULL, " \t\r\n"))
    w[n++] = t;
  if (next_step == n_steps)
    next_step = n_steps = 0;
  if (!n || !parse (&s, w, n))
    return -1;
  s.frame = audio_frame_at (sd->cycles);
  act_now (sd, &s);
  return 0;
}

void
input_button (bfsim_t *sd, int index, int down)
{
  struct step s = { .what = BUTTON, .index = index, .value = !!down };
  if (index >= 0 && index < 12)
    act_now (sd, &s);
}

void
input_knob (bfsim_t *sd, int index, int value)
{
  if (index < 0 || index >= 24)
    return;
  ramps[index].end = 0;
  g_input.knob[index] = value < 0 ? 0 : value > 255 ? 255 : value;
  if (sd->nrf)
    knob_changed (sd, index);
  else
    peer_knobs ();
}

/* Without the Nordic whole steps only: the rest waits for the next turn.  */
void
input_turn (bfsim_t *sd, int counts)
{
  if (ramps[24].end)
    {
      angle += counts;
      ramps[24].to += counts;
      return;
    }
  ramp (sd, 24, angle, angle + counts, sd->nrf ? 0 : 20);
  angle += counts;
}

int
input_angle (void)
{
  return angle;
}

void
input_jack (bfsim_t *sd, int index, int in)
{
  struct step s = { .what = JACK, .index = index, .value = !!in };
  if (index == 8)
    s.what = JACK_AUX;
  else if (index == 7 || index == 9)
    {
      s.what = JACK_CUE;
      s.index = index == 9;
    }
  if (index >= 0 && index < 10)
    act_now (sd, &s);
}

void
input_switch (bfsim_t *sd, int on)
{
  struct step s = { .what = SWITCH, .value = !!on };
  act_now (sd, &s);
}

void
input_battery (bfsim_t *sd, int percent, int temp, int milliamp, int millivolt)
{
  struct step s = { .what = BATTERY, .value = percent, .extra = { temp, milliamp, millivolt } };
  act_now (sd, &s);
}
