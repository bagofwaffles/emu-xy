/* What the machine wants of the computer that it runs on: time, addresses,
   files and a second thread.  Only host.c knows which system that is.  */
#ifndef HOST_H
#define HOST_H

#include <stddef.h>
#include <stdint.h>
#include <stdio.h>

uint64_t host_time (void);        /* ns, from some moment on */

/* SIZE addresses in a row with nothing behind them; NULL = there is no room.  */
uint8_t *host_addresses (size_t size);
/* Zeroed memory behind SIZE of them, from P on; below 0: there is none.  */
int host_memory (uint8_t *p, size_t size);

/* fopen for a path in UTF-8, on every system.  MODE has a "b", so that a file
   has the same bytes everywhere.  */
FILE *host_open (const char *path, const char *mode);
/* fseek and ftell, also past 2 GiB where a long has 32 bits.  */
int host_seek (FILE *f, int64_t at, int whence);
int64_t host_tell (FILE *f);

/* A second thread that takes turns with the first: one of them runs while the
   other waits, so what they do has one order.  RUN is called at the first turn
   that it is given, and never returns.  Below 0: there is no thread.  */
int host_second (void (*run) (void));
/* From the first thread with SECOND at 1, from the second with 0: the other one
   goes on, and this returns when the turn comes back.  */
void host_turn (int second);

#endif
