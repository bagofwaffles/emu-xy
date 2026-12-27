/* The fast Blackfin core, which is in Rust, behind a C interface.

   The core has its registers, its event controller and its page tables (CPLBs).
   It reads and writes RAM through host pointers; every other access comes to
   the two functions of struct fast_machine.  Nothing here may be called from
   inside one of them or from fast_watch's.  */
#ifndef TX6_FAST_H
#define TX6_FAST_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

struct fast;                            /* the core */

/* A run: until the clock is at END.  A machine that would do nothing then but
   begin the next can leave that to the core: with a STEP one of so many cycles
   follows, as long as it would end before the clock is at LIMIT and nothing has
   asked for the end (STOP, OVER, an exception).  The outcome is that of as many
   calls.  LAST is set to the time where the last one began, 0 when none came
   after the first.  */
struct fast_turns
{
  uint64_t end, step, limit, last;
};

/* What the core sees of the machine, and what the machine tells the core while
   it runs.  It stays where it is as long as the core lives.  */
struct fast_machine
{
  void *who;                            /* handed back */
  uint64_t *clock;                      /* goes on with the core, before each access that is not RAM */
  uint32_t (*read) (void *who, uint32_t addr, int size);
  void (*write) (void *who, uint32_t addr, uint32_t value, int size);
  /* The interrupt lines: LEVEL is what is asserted, ROSE what was asserted since
     the core last looked, and LINES is set when one of both has changed.  */
  uint32_t level, rose, lines;
  uint32_t stop;                        /* set by an access: end the run after it */
  uint32_t over;                        /* set by an access: its turn is the last (struct fast_turns) */
  /* The core is at PC, in the range that always stops it.  When what is there
     only calculates with R0 to R7, the machine does it and says how many cycles
     it takes; the core then returns to RETS and goes on.  0 = stop.  */
  int (*call) (void *who, uint32_t pc, uint32_t *r);
  uint64_t from;                        /* set by the core: the clock where fast_turn_end counts from */
  /* The cycles of the run are used up, or STOP was set, and the core is at PC.
     What the machine does between two runs it may do here, if that needs none
     of the functions below, and say in TURNS what comes next; then the core
     goes on with it as in a new run.  0 = the run ends.  Not called once the
     run has had an exception.  */
  int (*next) (void *who, uint32_t pc, struct fast_turns *turns);
};


/* RAM that the core reaches itself.  All windows must have the same distance
   between HOST and BASE.  */
struct fast_window
{
  uint32_t base, size;
  uint8_t *host;
  int writable;
};

struct fast_regs
{
  uint32_t pc, astat;
  uint32_t r[8], p[6], sp, fp, usp;     /* R0 to FP one after the other */
  struct { uint32_t w, x; } a[2];       /* bits 0 to 31, 32 to 39 */
  uint32_t i[4], b[4], l[4], m[4];
  struct { uint32_t count, top, bottom; } loop[2];
  uint32_t rets, reti, retx, retn, rete;
  uint32_t syscfg, seqstat;
  uint32_t cycles[2];                   /* the low word first */
};

enum fast_end
{
  FAST_TIME,                            /* the cycles are used up, or the machine asked for the end */
  FAST_IDLE,                            /* it waits for an interrupt */
  FAST_TRAP,                            /* it is at an address that stops it; not yet executed */
  FAST_EXCEPTION,                       /* an exception without a handler (EVT3 = 0): CAUSE */
  FAST_DOUBLE_FAULT,
  FAST_EMULATION                        /* EMUEXCPT, not yet executed */
};

struct fast_stop
{
  uint32_t pc;
  uint32_t cause;                       /* EXCAUSE */
  uint32_t address;                     /* what the exception complains of, 0 = nothing */
  uint32_t raised;                      /* exceptions since the core began, also those with a handler: the
                                           last one is what CAUSE and ADDRESS tell of */
};

/* TIMED: cycles as the core's pipeline takes them, estimated; else one an
   instruction.  [TRAP, TRAP + TRAP_SIZE) always stops the core.  */
struct fast *fast_new (struct fast_machine *m, const struct fast_window *w, int n, int timed, uint32_t trap,
                       uint32_t trap_size);
void fast_free (struct fast *f);

/* Out of reset; the code that it has translated is forgotten.  */
void fast_reset (struct fast *f);

/* An instruction, an interrupt's entry or a piece of a loop may take it a
   little further than to the end.  TURNS then has those that it ended in.  */
enum fast_end fast_run (struct fast *f, struct fast_turns *turns, struct fast_stop *stop);

/* During fast_run: where the present turn ends, in cycles after FROM of struct
   fast_machine.  */
const uint64_t *fast_turn_end (const struct fast *f);

/* Time that passes while the core does nothing: only its counter goes on.  */
void fast_advance (struct fast *f, uint64_t cycles);
void fast_wake (struct fast *f);        /* leave IDLE without an interrupt */
void fast_go_on (struct fast *f);       /* after FAST_EXCEPTION and the two behind it */

void fast_get (const struct fast *f, struct fast_regs *r);
void fast_set (struct fast *f, const struct fast_regs *r);

/* The registers in the space of the MMRs that the core serves itself; 0 when
   the address is none of them.  */
int fast_core_read (const struct fast *f, uint32_t addr, uint32_t *value);
int fast_core_write (struct fast *f, uint32_t addr, uint32_t value);

/* Something else has written to RAM.  CODE_PAGES has a bit for each 4 KB of
   the address space, set where translated code is from: elsewhere the core
   need not be told.  */
void fast_written (struct fast *f, uint32_t addr, uint32_t size);
const uint64_t *fast_code_pages (const struct fast *f);

/* Stop before the instruction at PC (odd = nowhere).  */
void fast_stop_at (struct fast *f, uint32_t pc);

/* Called each time the core comes to one of the N instructions at PCS, with R0
   to R7; it runs on by itself.  */
void fast_entries (struct fast *f, const uint32_t *pcs, int n, void (*enter) (void *who, uint32_t pc, const uint32_t *r));

/* Called before every instruction, with R0 to R7, SP and RETS and the cycles that the clock
   does not have yet, and after every write to RAM.  With STEP the core
   interprets, which is slow.  NULL = not.  */
void fast_watch (struct fast *f, void (*step) (void *who, uint32_t pc, const uint32_t *r, uint64_t since),
                 void (*wrote) (void *who, uint32_t addr, int size));

uint64_t fast_instructions (const struct fast *f);
void fast_print_stats (const struct fast *f);   /* what the translator did, for work on its speed: to stderr */
/* Where the instruction is that makes the present access.  */
const uint32_t *fast_pc (const struct fast *f);

#ifdef __cplusplus
}
#endif
#endif
