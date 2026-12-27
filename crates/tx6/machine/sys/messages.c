/* What the machine has to say.  */
#include "messages.h"
#include <stdarg.h>

FILE *sim_messages;

void
sim_print (const char *fmt, ...)
{
  va_list ap;
  if (!sim_messages)
    return;
  va_start (ap, fmt);
  vfprintf (sim_messages, fmt, ap);
  va_end (ap);
}
