/* What a radio needs of the air, which a program may bring along (sd->air):
   packets of other emulated units come in and its own go out.  Without one the
   radio works all the same and nobody hears it.

   Times are air time: from_clock and to_clock change between it and the
   machine's cycles.  A packet can be noticed only AIR_AHEAD after its start.  */
#ifndef AIR_H
#define AIR_H
#include "../sys/sim.h"

#define AIR_AHEAD US (16)
#define AIR_BYTES 264

struct air_packet
{
  uint64_t start;               /* of the preamble, in air time */
  uint64_t cut;                 /* the sender broke it off then; 0 = it did not */
  uint32_t address;
  int32_t mhz, mode, power;     /* above 2400 MHz; the MODE register; dBm */
  int32_t bits;                 /* after the address, as sent (whitened, with the CRC) */
  uint8_t data[AIR_BYTES];
};

struct air_link
{
  int node;                     /* which unit this is: its keys and addresses follow from it */
  /* Wait for the others, then keep in step.  QUIET says for how many cycles
     from now the radio cannot begin a packet.  0 = they are there.  */
  int (*begin) (bfsim_t *sd, uint64_t (*quiet) (bfsim_t *sd));
  uint64_t (*from_clock) (uint64_t cycles);
  uint64_t (*to_clock) (uint64_t when);

  /* The sender: at the packet's start, when its bytes are known (at the end of
     the address), and when it stops early.  */
  void (*send) (uint64_t start, int mhz, int mode, int power, uint32_t address);
  void (*send_data) (const uint8_t *data, int bits);
  void (*send_cut) (uint64_t when);

  /* The receiver: the first packet of another unit that began at or after
     FROM and that the present moment lets it notice.  */
  const struct air_packet *(*hear) (bfsim_t *sd, uint64_t from, int mhz, int mode);
  /* Copy into P what is known about its packet when all have come to WHEN,
     which is over already.  */
  void (*look_again) (bfsim_t *sd, struct air_packet *p, uint64_t when);
  int (*rssi) (const struct air_packet *p);
  /* What becomes of it on the way: 0 it arrives, 1 with errors, 2 not at all.  */
  int (*damage) (const struct air_packet *p);
};

#endif
