/* The whole unit: what a program around it needs to build the machine and to
   start it.  api/tx6.h is the simpler way, for one that runs it piece by piece.  */
#ifndef BF_MACHINE_H
#define BF_MACHINE_H

#include "sim.h"

#define NORDIC_IMAGES 16

struct machine_setup
{
  const char *flash;            /* the SPI flash's image; NULL = an empty one */
  const uint8_t *flash_data;    /* ... or its FLASH_BYTES bytes, which are copied */
  uint32_t flash_bytes;
  uint32_t boot_offset;         /* where in it the first start begins */
  const char *syms;             /* names for the traces, or NULL */
  const char *script;           /* timed inputs, or NULL */
  const char *events;           /* the event log, or NULL */
  const char *sound;            /* a WAV file for the outputs, or NULL */
  const char *nordic[NORDIC_IMAGES];    /* ADDR=FILE each; none = the small serial peer */
  int n_nordic;
  const uint8_t *nordic_data;   /* ... or all of its flash, 1 MiB, which is copied */
  int serve;                    /* the Blackfin waits for the commands of the program around it */
};

/* Fills a zeroed bfsim_t with what holds before any option.  */
void machine_defaults (bfsim_t *sd);
/* Builds the machine and puts it in its first state; -1 with a text in ERROR.  */
int machine_start (bfsim_t *sd, const struct machine_setup *m, char *error, size_t size);
/* The supply off and on again, of the whole unit.  The flash memories stay.  */
void machine_power_cycle (bfsim_t *sd);
/* Closes the files.  */
void machine_end (bfsim_t *sd);

#endif
