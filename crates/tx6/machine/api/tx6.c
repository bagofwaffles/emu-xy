/* The unit for a program around it (tx6.h): one machine that runs piece by
   piece.  */
#include "tx6.h"
#include "../sys/machine.h"
#include "../sys/usb.h"
#include "../arm/nrf52.h"

static bfsim_t *unit;
static int halted;
static struct { uint64_t time, nordic, devices, cycles, slept, off; } seen;   /* at the last tx6_load */
static uint64_t host_running;   /* ns in tx6_run */
static uint64_t supply_off;     /* cycles without the Blackfin's supply */

static void
write_out (void)
{
  if (unit->evlog)
    fflush (unit->evlog);
  if (sim_messages)
    fflush (sim_messages);
}

int
tx6_open (const struct tx6_config *c, char *error, unsigned size)
{
  struct machine_setup m = { .flash = c->flash, .script = c->script, .events = c->events, .boot_offset = c->boot_offset,
                             .flash_data = c->flash_data, .flash_bytes = c->flash_bytes, .nordic_data = c->nordic_data };
  if (unit)
    {
      snprintf (error, size, "there is one unit already");
      return -2;
    }
  if (!c->flash && !c->flash_data)
    {
      snprintf (error, size, "no flash image given");
      return -1;
    }
  while (m.n_nordic < NORDIC_IMAGES && c->nordic[m.n_nordic])
    {
      m.nordic[m.n_nordic] = c->nordic[m.n_nordic];
      m.n_nordic++;
    }
  if (c->messages && !(sim_messages = host_open (c->messages, "wb")))
    {
      snprintf (error, size, "cannot write %s", c->messages);
      return -1;
    }
  unit = calloc (1, sizeof *unit);
  machine_defaults (unit);
  unit->paced = 1;
  unit->other = c->core;
  if (c->hold_key)
    {
      unit->portc2_low = 1;
      unit->key_ms = c->hold_key;
    }
  audio_live (1);
  if (machine_start (unit, &m, error, size))
    {
      write_out ();
      return -2;
    }
  return 0;
}

int
tx6_run (uint64_t cycles)
{
  const uint64_t end = unit->cycles + cycles, began = host_time ();
  if (halted)
    return 1;
  while (unit->cycles < end)
    {
      const uint64_t from = unit->cycles;
      const int powered = unit->bf_powered;
      unit->max_cycles = end;
      unit->halt_reason = NULL;
      sim_run (unit);
      if (!powered)
        supply_off += unit->cycles - from;
      if (unit->halted || unit->cycles < end)
        {
          halted = 1;
          break;
        }
    }
  host_running += host_time () - began;
  return halted;
}

void
tx6_close (void)
{
  machine_end (unit);
  write_out ();
}

const char *
tx6_halt_reason (void)
{
  return halted ? unit->halt_reason ? unit->halt_reason : "?" : NULL;
}

uint64_t
tx6_cycles (void)
{
  return unit->cycles;
}

void
tx6_reset (void)
{
  machine_power_cycle (unit);
  halted = 0;
}

/* ---- controls ---- */

void
tx6_button (int index, int down)
{
  input_button (unit, index, down);
}

void
tx6_knob (int row, int track, int value)
{
  if (row >= 0 && row < 3 && track >= 0 && track < 6)
    input_knob (unit, row * 6 + track, value);
}

void
tx6_fader (int track, int value)
{
  if (track >= 0 && track < 6)
    input_knob (unit, 18 + track, value);
}

void
tx6_turn (int counts)
{
  input_turn (unit, counts);
}

void
tx6_jack (int index, int in)
{
  input_jack (unit, index, in);
}

void
tx6_power_switch (int on)
{
  input_switch (unit, on);
}

void
tx6_battery (int percent, int temp, int milliamp, int millivolt)
{
  input_battery (unit, percent, temp, milliamp, millivolt);
}

int
tx6_do (const char *action)
{
  return input_do (unit, action);
}

/* ---- what it shows ---- */

/* The outputs of the LED drivers: a track's three colors on driver 0, and
   red and green of its five dots, from the fader up, on the driver that
   ROW_DRIVER names.  */
static const uint8_t track_outputs[6][3] = {
  { 23, 22, 21 }, { 26, 25, 24 }, { 28, 27, 29 }, { 39, 38, 37 }, { 42, 41, 40 }, { 44, 43, 45 },
};
static const uint8_t row_driver[6] = { 0, 0, 1, 1, 1, 1 };
static const uint8_t row_outputs[6][5][2] = {
  { { 12, 11 }, { 17, 18 }, { 19, 20 }, { 33, 34 }, { 35, 36 } },
  { { 1, 2 }, { 7, 6 }, { 14, 5 }, { 10, 9 }, { 3, 4 } },
  { { 31, 32 }, { 29, 30 }, { 27, 28 }, { 25, 26 }, { 23, 24 } },
  { { 47, 48 }, { 45, 46 }, { 43, 44 }, { 41, 42 }, { 39, 40 } },
  { { 15, 16 }, { 13, 14 }, { 11, 12 }, { 9, 10 }, { 7, 8 } },
  { { 18, 17 }, { 20, 19 }, { 6, 5 }, { 4, 3 }, { 2, 1 } },
};

void
tx6_look (struct tx6_look *l)
{
  static uint8_t last[64][48];
  static int last_on, last_contrast;
  static uint32_t picture;
  int t, r, i;
  memset (l, 0, sizeof *l);
  l->display_on = twi_picture (unit, l->pixel, &l->contrast);
  if (memcmp (last, l->pixel, sizeof last) || last_on != l->display_on || last_contrast != l->contrast)
    {
      memcpy (last, l->pixel, sizeof last);
      last_on = l->display_on;
      last_contrast = l->contrast;
      picture++;
    }
  l->picture = picture;
  for (t = 0; t < 6; t++)
    {
      for (i = 0; i < 3; i++)
        l->track[t][i] = twi_led (unit, 0, track_outputs[t][i]);
      for (r = 0; r < 5; r++)
        for (i = 0; i < 2; i++)
          l->row[t][4 - r][i] = twi_led (unit, row_driver[t], row_outputs[t][r][i]);
    }
  if (unit->nrf)
    nrf_light (unit->nrf, l->side);
  l->blackfin_on = unit->bf_powered;
  l->halted = halted;
}

void
tx6_hands (struct tx6_hands *h)
{
  memcpy (h->knob, g_input.knob, sizeof h->knob);
  memcpy (h->fader, g_input.knob + 18, sizeof h->fader);
  memcpy (h->button, g_input.button, sizeof h->button);
  h->main_jack = g_input.jack[6];
  h->power_switch = g_input.power_switch;
  h->encoder = input_angle ();
}

/* ---- sound and MIDI ---- */

unsigned
tx6_sound_out (float *frames, unsigned most)
{
  return audio_take (unit, frames, most);
}

void
tx6_sound_in (int first, int channels, const float *frames, unsigned n)
{
  audio_give (unit, first, channels, frames, n);
}

void
tx6_computer (int there)
{
  /* The Nordic finds out at the CC pins that the unit is the device; its stand-in says so.  */
  if (unit->nrf)
    input_do (unit, there ? "typec plug source" : "typec unplug");
  input_do (unit, there ? "usb plug" : "usb unplug");
  if (!unit->nrf)
    input_do (unit, there ? "send 56 01" : "send 56 02");
}

void
tx6_midi_in (const uint8_t *bytes, unsigned n)
{
  usb_midi_give (unit, bytes, n);
}

unsigned
tx6_midi_out (uint8_t *bytes, unsigned most)
{
  return usb_midi_take (bytes, most);
}

/* ---- what it keeps, and what it costs ---- */

const uint8_t *
tx6_flash (unsigned *size)
{
  *size = unit->flash_size;
  return unit->flash;
}

const uint8_t *
tx6_nordic_flash (unsigned *size)
{
  *size = unit->nrf ? 0x100000 : 0;
  return unit->nrf ? nrf_flash (unit->nrf) : NULL;
}

void
tx6_load (struct tx6_load *l)
{
  const uint64_t nordic = unit->host_nordic - seen.nordic, devices = unit->host_devices - seen.devices;
  const uint64_t time = host_running - seen.time, idle = unit->slept - seen.slept;
  l->host_nordic = nordic * 1e-9;
  l->host_devices = devices * 1e-9;
  l->host_blackfin = time > nordic + devices ? (time - nordic - devices) * 1e-9 : 0;
  l->idle = idle;
  l->busy = unit->cycles - seen.cycles - idle - (supply_off - seen.off);
  seen.time = host_running;
  seen.nordic = unit->host_nordic;
  seen.devices = unit->host_devices;
  seen.cycles = unit->cycles;
  seen.slept = unit->slept;
  seen.off = supply_off;
}
