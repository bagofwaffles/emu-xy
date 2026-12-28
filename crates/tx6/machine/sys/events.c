/* The event log: what the machine did, one line per event,
   as "<virtual microseconds> <kind> <fields>".  */
#include "sim.h"
#include <stdarg.h>

int
ev_open (bfsim_t *sd, const char *path)
{
  sd->evlog = host_open (path, "wb");
  if (!sd->evlog)
    return -1;
  setvbuf (sd->evlog, NULL, _IOFBF, 1 << 16);
  return 0;
}

static void
ev_prefix (bfsim_t *sd, uint64_t cycles)
{
  uint64_t ns = cycles * 5 / 2;            /* 400 MHz */
  fprintf (sd->evlog, "%" PRIu64 ".%03u ", ns / 1000, (unsigned)(ns % 1000));
}

void
ev_line (bfsim_t *sd, const char *fmt, ...)
{
  va_list ap;
  if (!sd->evlog)
    return;
  ev_prefix (sd, sd->cycles);
  va_start (ap, fmt);
  vfprintf (sd->evlog, fmt, ap);
  va_end (ap);
  fputc ('\n', sd->evlog);
}

/* "<when> <head> <hex of the bytes>" */
void
ev_hex (bfsim_t *sd, uint64_t when, const char *head, const uint8_t *p, uint32_t n)
{
  static const char dig[] = "0123456789abcdef";
  uint32_t i;
  if (!sd->evlog)
    return;
  ev_prefix (sd, when);
  fputs (head, sd->evlog);
  fputc (' ', sd->evlog);
  for (i = 0; i < n; i++)
    {
      fputc (dig[p[i] >> 4], sd->evlog);
      fputc (dig[p[i] & 15], sd->evlog);
    }
  fputc ('\n', sd->evlog);
}

/* Bytes of a serial line, one event per run: a run ends at a zero byte (the
   end of a frame), at 256 bytes, or when another byte comes 1 ms later.  */
void
ev_run_byte (bfsim_t *sd, ev_run_t *r, const char *head, uint8_t b)
{
  if (!sd->evlog)
    return;
  if (r->n && (sd->cycles - r->last > MS (1) || r->n == sizeof r->buf))
    ev_run_end (sd, r, head);
  if (!r->n)
    r->start = sd->cycles;
  r->buf[r->n++] = b;
  r->last = sd->cycles;
  if (b == 0)
    ev_run_end (sd, r, head);
}

void
ev_run_end (bfsim_t *sd, ev_run_t *r, const char *head)
{
  if (r->n)
    ev_hex (sd, r->start, head, r->buf, r->n);
  r->n = 0;
}
