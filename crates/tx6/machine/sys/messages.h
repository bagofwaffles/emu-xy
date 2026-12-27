/* What the machine has to say, for whoever works on it: with SIM_MESSAGES at
   NULL, as at first, it says nothing.  */
#ifndef MESSAGES_H
#define MESSAGES_H
#include <stdio.h>

/* The compiler checks the arguments from number A on against the format, which is number F.  */
#define PRINTF_LIKE(f, a) __attribute__ ((format (printf, f, a)))

extern FILE *sim_messages;
void sim_print (const char *fmt, ...) PRINTF_LIKE (1, 2);

#endif
