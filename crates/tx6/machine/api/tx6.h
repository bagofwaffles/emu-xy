/* The emulated unit for a program around it: a window, a test.  C, one unit
   to a process, one thread.

   The Blackfin core comes from outside, by the names of ../fast/fast.h.  */
#ifndef TX6_H
#define TX6_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

struct tx6_config
{
  const char *flash;            /* 2 MiB image file */
  const char *nordic[16];       /* "ADDR=FILE" for a part of the Nordic's flash; none = the small serial peer */
  const uint8_t *flash_data, *nordic_data;      /* in their place the memories themselves, which are copied: */
  unsigned flash_bytes;                         /* so many, and 1 MiB */
  const char *script, *events;  /* may be NULL */
  const char *messages;         /* a file for what the machine has to say, NULL = nothing */
  const struct other_core *core;        /* another Blackfin core (sys/sim.h), for a test; NULL = the fast one */
  int hold_key;                 /* ms, 0 = not held; without the Nordic only: with it hold the button cue */
  uint32_t boot_offset;         /* where in the flash the first start begins: 0 the first stage or, without
                                   one, the bootloader that it would take; 0x10000 the bootloader;
                                   0x92000 the OS */
};

/* 0 = fine; else ERROR says why.  -1: nothing was begun, and it may be tried again.  -2: it was, and this
   process can have no unit any more.  */
int      tx6_open (const struct tx6_config *c, char *error, unsigned size);
void     tx6_close (void);                     /* writes out what is left for the files; the unit stays as it is */
int      tx6_run (uint64_t cycles);            /* about so many of the 400 MHz; 0 = runs on, 1 = halted */
const char *tx6_halt_reason (void);            /* after a 1; NULL before */
uint64_t tx6_cycles (void);
void     tx6_reset (void);                     /* supply off and on, the flash stays */

/* controls, at once */
void tx6_button (int index, int down);         /* 0-5 track, then encoder, fx1, fx2, shift, aux, cue */
void tx6_knob (int row, int track, int value); /* 0-2, 0-5, 0..255 */
void tx6_fader (int track, int value);
void tx6_turn (int counts);                    /* the encoder, 1024 to a turn, clockwise positive; 26 are one step */
void tx6_jack (int index, int in);             /* 0-5 inputs, 6 main, 7 cue, 8 aux, 9 cue with a microphone */
void tx6_power_switch (int on);
void tx6_battery (int percent, int temp, int milliamp, int millivolt);
int  tx6_do (const char *action);              /* any action of a script line without "at TIME"; 0 = understood */

/* what it shows */
struct tx6_look
{
  uint8_t pixel[64][48];                       /* 1 = lit */
  int display_on, contrast;
  uint32_t picture;                            /* counts up when the picture changes */
  uint8_t row[6][5][2];                        /* the dots above the faders, top to bottom: red, green, as sent:
                                                  the firmware's brightest is 58 */
  uint8_t track[6][3];                         /* the dot above each track button: red and green to 58, blue to 255 */
  uint8_t side[3];                             /* the light at the power switch, 255 = all the time on */
  int blackfin_on, halted;
};
void tx6_look (struct tx6_look *l);

/* how its controls stand, whoever moved them: this program or a script */
struct tx6_hands
{
  uint8_t knob[3][6], fader[6];
  uint8_t button[12];                          /* 1 = down; as tx6_button counts them */
  uint8_t main_jack, power_switch;             /* 1 = in; 1 = on */
  int encoder;                                 /* counts since the start */
};
void tx6_hands (struct tx6_hands *h);

/* sound: 48 kHz frames, 1.0 = full scale */
unsigned tx6_sound_out (float *frames, unsigned most);  /* 6 channels: main L R, aux L R, cue L R; takes them out.
                                                           Silence while nothing plays, so there is a frame for every
                                                           1/48000 s of the unit; the last second stays at most */
void     tx6_sound_in (int first, int channels, const float *frames, unsigned n);  /* 0-11 tracks, 12 mic; queued,
                                                           0.2 s at most, from the unit's present time on */

/* a computer at the USB-C socket, or nobody.  It takes the unit for what it is: a disk, sound and MIDI */
void     tx6_computer (int there);
/* USB MIDI with that computer */
void     tx6_midi_in (const uint8_t *bytes, unsigned n);
unsigned tx6_midi_out (uint8_t *bytes, unsigned most);

const uint8_t *tx6_flash (unsigned *size);     /* to save it */
const uint8_t *tx6_nordic_flash (unsigned *size);      /* NULL without the Nordic */

/* Since the last call: seconds of the host for the Blackfin with its device
   registers, for the Nordic, and for the events of the devices (measured on
   one event of 16); cycles that the Blackfin ran and waited in IDLE.  */
struct tx6_load { double host_blackfin, host_nordic, host_devices; uint64_t busy, idle; };
void tx6_load (struct tx6_load *l);

#ifdef __cplusplus
}
#endif
#endif
