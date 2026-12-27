/* The core in this machine: the fast one, which translates to the host's code
   (fast/fast.h), or one that the program brought along (struct other_core).

   Its registers are its own while it runs.  Whoever wants them in REGS, as the
   ROM's routines, the loader and a program around it do, calls core_regs_here
   and may then change them; core_give_regs hands them back.  */
#include "sim.h"

/* ---- what else writes to code ---- */

#define MOST_RANGES 32
static struct { uint32_t from, to; } written[MOST_RANGES];
static int n_written;

/* The core may be running, so it is told before it runs on.  */
void
core_wrote (bfsim_t *sd, uint32_t addr, uint32_t len)
{
  uint32_t page = addr >> 12, last = (addr + len - 1) >> 12, to = addr + len;
  if (!len)
    return;
  while (!(sd->code_pages[page >> 6] >> (page & 63) & 1))
    if (page++ == last)
      return;
  sd->link.stop = 1;
  if (n_written && addr <= written[n_written - 1].to && to >= written[n_written - 1].from)
    n_written--;
  else if (n_written < MOST_RANGES)
    {
      written[n_written].from = addr;
      written[n_written++].to = to;
      return;
    }
  else
    while (--n_written)
      {
        if (written[n_written].from < addr) addr = written[n_written].from;
        if (written[n_written].to > to) to = written[n_written].to;
      }
  if (addr < written[n_written].from)
    written[n_written].from = addr;
  if (to > written[n_written].to)
    written[n_written].to = to;
  n_written++;
}

/* ---- registers ---- */

void
core_regs_here (bfsim_t *sd)
{
  if (sd->regs_here)
    return;
  if (sd->in_core)
    {
      sim_halt (sd, "the core's registers were asked for while it runs");
      return;
    }
  if (sd->other)
    sd->other->get (sd, &sd->regs);
  else
    fast_get (sd->fast, &sd->regs);
  sd->regs_here = 1;
}

void
core_give_regs (bfsim_t *sd)
{
  if (!sd->regs_here)
    return;
  if (sd->other)
    sd->other->set (sd, &sd->regs);
  else
    fast_set (sd->fast, &sd->regs);
  sd->regs_here = 0;
}

/* The core's own counter runs on while it waits in IDLE and in the ROM, whose
   routines are not run step by step.  */
void
core_advance (bfsim_t *sd, uint64_t cycles)
{
  if (sd->regs_here)
    {
      if (sd->regs.syscfg & 2)          /* CCEN */
        {
          cycles += (uint64_t)sd->regs.cycles[1] << 32 | sd->regs.cycles[0];
          sd->regs.cycles[0] = (uint32_t)cycles;
          sd->regs.cycles[1] = (uint32_t)(cycles >> 32);
        }
    }
  else if (sd->other)
    sd->other->advance (sd, cycles);
  else
    fast_advance (sd->fast, cycles);
}

/* ---- accesses and interrupts ---- */

static uint32_t
core_reads (void *who, uint32_t addr, int size)
{
  return bus_read (who, addr, size);
}

static void
core_writes (void *who, uint32_t addr, uint32_t val, int size)
{
  bus_write (who, addr, val, size);
}

/* The boot ROM's functions that only calculate.  The run goes on to its end
   after them, so that must still be the one that the main loop would give it.  */
static int
core_calls (void *who, uint32_t pc, uint32_t *r)
{
  bfsim_t *sd = who;
  if (sd->max_insns || sd->trace_calls || (!sd->turns_of && (!sd->events || sd->events->when != sd->run_end)))
    return 0;
  return rom_plain (sd, pc, r);
}

/* Code that was written must be told to the core first.  */
static int
core_next (void *who, uint32_t pc, struct fast_turns *turns)
{
  bfsim_t *sd = who;
  int on;
  if (n_written)
    return 0;
  sd->regs.pc = pc;
  sd->in_core = 2;
  sd->link.stop = 0;
  on = run_next (sd, turns);
  sd->in_core = 1;
  return on;
}

/* ON latches it once more, also when it was on already.  */
void
core_line (bfsim_t *sd, int event, int on)
{
  const uint32_t bit = 1u << event;
  if (sd->other)
    {
      sd->other->line (sd, event, on);
      return;
    }
  sd->link.lines = 1;
  if (on)
    {
      sd->link.level |= bit;
      sd->link.rose |= bit;
    }
  else
    {
      sd->link.level &= ~bit;
      sd->link.rose &= ~bit;
    }
}

/* ---- the event controller's registers ----

   The core serves the firmware's accesses to most of them itself; those of a
   program around the machine come here, and the few that belong to it.  */

enum
{
  EVENT_OVERRIDE = 0x1FC02100, INTERRUPT_MASK = 0x1FC02104, EVENT_PRIORITY = 0x1FC02110,
  SOURCE_ID = 0x1FC02118        /* the system event controller's */
};

uint32_t
core_event_read (bfsim_t *sd, uint32_t addr)
{
  uint32_t val;
  if (addr == SOURCE_ID)
    return sec_cec_sid_read (sd);
  if (sd->other)
    return sd->other->event_read (sd, addr);
  if (!sd->in_core && fast_core_read (sd->fast, addr, &val))
    return val;
  return addr == EVENT_OVERRIDE ? sd->event_override : addr == EVENT_PRIORITY ? sd->event_priority : 0;
}

void
core_event_write (bfsim_t *sd, uint32_t addr, uint32_t val)
{
  if (addr == SOURCE_ID)
    sec_cec_sid_write (sd, val);
  else if (sd->other)
    sd->other->event_write (sd, addr, val);
  else if (!sd->in_core && fast_core_write (sd->fast, addr, val))
    ;
  else if (addr == EVENT_OVERRIDE)
    sd->event_override = val;
  else if (addr == EVENT_PRIORITY)
    sd->event_priority = val;
}

/* For a call that must not be disturbed.  */
uint32_t
core_swap_mask (bfsim_t *sd, uint32_t mask)
{
  const uint32_t old = core_event_read (sd, INTERRUPT_MASK);
  core_event_write (sd, INTERRUPT_MASK, mask);
  return old;
}

/* What the programming reference has in its table of exceptions.  */
const char *
core_exception_name (uint32_t cause)
{
  static const char *const errors[] =
  {
    "undefined instruction", "illegal combination of instructions", "protection violation of a data access",
    "misaligned data access", "unrecoverable event", "no CPLB for a data access", "several CPLBs for a data access",
    "watchpoint match", NULL, "misaligned instruction fetch", "protection violation of an instruction fetch",
    "no CPLB for an instruction fetch", "several CPLBs for an instruction fetch", "use of a supervisor resource",
  };
  if (cause < 0x10)
    return "EXCPT instruction";
  if (cause == 0x10)
    return "single step";
  if (cause == 0x11)
    return "trace buffer overflow";
  if (cause - 0x21 < sizeof errors / sizeof errors[0] && errors[cause - 0x21])
    return errors[cause - 0x21];
  return "exception";
}

/* ---- what the options want to see ---- */

static uint64_t counted;                /* profile: up to here */
static struct cost *counts;             /* ... and where the cycles from there on go */

static void
count_to (uint64_t now)
{
  if (counts)
    counts->cycles += (uint32_t)(now - counted);
  counted = now;
}

/* With a function given: whether it runs, or what it calls, or an interrupt meanwhile.  */
static int
of_interest (const bfsim_t *sd, uint32_t pc, uint32_t sp, uint32_t rets)
{
  static uint32_t back, top;    /* where it returns to, and the stack then */
  if (!sd->profile_of)
    return 1;
  if (!top && pc == sd->profile_of)
    {
      back = rets;
      top = sp;
    }
  else if (top && pc == back && sp == top)
    top = 0;
  return top != 0;
}

static void
each_step (void *who, uint32_t pc, const uint32_t *r, uint64_t since)
{
  bfsim_t *sd = who;
  const uint64_t cycles = sd->cycles;
  sd->cycles += since;
  if (sd->profile && of_interest (sd, pc, r[8], r[9]))
    {
      count_to (sd->cycles);
      counts = cost_of (sd, pc);
      counts->times++;
    }
  else if (counts)
    {
      count_to (sd->cycles);
      counts = NULL;
    }
  sd->cycles = cycles;
}

static void
each_entry (void *who, uint32_t pc, const uint32_t *r)
{
  bfsim_t *sd = who;
  trace_call_hook (sd, pc, r);
}

static void
each_write (void *who, uint32_t addr, int size)
{
  bfsim_t *sd = who;
  if (sd->note_writes)
    sd->note_write (sd, addr, size);
}

/* A change costs all code translated so far, so the look at the writes stays
   when one call did not ask for it: the next one will.  */
void
core_watch (bfsim_t *sd)
{
  static int steps, writes;
  const int s = sd->profile != NULL, w = sd->note_writes || (writes && sd->in_call);
  counts = NULL;
  if (!sd->fast || (s == steps && w == writes))
    return;
  steps = s;
  writes = w;
  fast_watch (sd->fast, s ? each_step : NULL, w ? each_write : NULL);
}

/* ---- start, reset, run ---- */

static int
start_fast (bfsim_t *sd)
{
  const struct fast_window w[] =
  {
    { L1I_BASE, L1I_SIZE, sd->l1i, 1 },
    { L1A_BASE, L1A_SIZE, sd->l1a, 1 },
    { L1B_BASE, L1B_SIZE, sd->l1b, 1 },
    { L1S_BASE, L1S_SIZE, sd->l1s, 1 },
    { L2_BASE, L2_SIZE, sd->l2, 1 },
    { DDR_BASE, DDR_SIZE, sd->ddr, 1 },
    { ROM_BASE, ROM_SIZE, sd->rom, 0 },
    { XIP_BASE, sd->flash_size, sd->flash, 0 },
    { OTP_BASE, OTP_SIZE, sd->otp, 1 },
  };
  sd->link.who = sd;
  sd->link.clock = &sd->cycles;
  sd->link.read = core_reads;
  sd->link.write = core_writes;
  sd->link.call = core_calls;
  sd->link.next = core_next;
  sd->fast = fast_new (&sd->link, w, sizeof w / sizeof w[0], !sd->plain_cycles, ROM_BASE, ROM_SIZE);
  if (!sd->fast)
    return -1;
  sd->core_pc = fast_pc (sd->fast);
  sd->turn_end = fast_turn_end (sd->fast);
  sd->code_pages = fast_code_pages (sd->fast);
  return 0;
}

int
core_start (bfsim_t *sd)
{
  sd->regs_here = 1;
  if (sd->other)
    return sd->other->start (sd);
  return start_fast (sd);
}

/* The registers outside the event controller keep what they had.  Whoever cuts
   the core's supply ends its run first (run_next).  */
void
core_reset (bfsim_t *sd)
{
  core_regs_here (sd);
  sd->idle = 0;
  sd->event_override = sd->event_priority = 0;
  if (sd->other)
    {
      sd->other->reset (sd);
      return;
    }
  fast_reset (sd->fast);
  n_written = 0;
  sd->link.level = sd->link.rose = sd->link.lines = 0;
}

/* The core's own counter, or 0 when it stands still.  */
static uint64_t
own_counter (const bfsim_t *sd)
{
  struct fast_regs r;
  fast_get (sd->fast, &r);
  return r.syscfg & 2 ? (uint64_t)r.cycles[1] << 32 | r.cycles[0] : 0;
}

/* With an address to stop at or calls to trace the core takes a translation that counts all that the code
   costs for the clock, but not all of it for its own counter: the rest.  */
static void
counter_keeps_up (bfsim_t *sd, uint64_t counter, uint64_t clock)
{
  const uint64_t now = own_counter (sd), ran = sd->cycles - clock, counted_ran = now - counter;
  if (counter && now && counted_ran < ran)
    fast_advance (sd->fast, ran - counted_ran);
}

enum fast_end
core_run (bfsim_t *sd, struct fast_turns *turns, struct fast_stop *stop)
{
  const int stops = !(sd->stop_pc & 1) || sd->trace_calls;
  const uint64_t clock = sd->cycles;
  uint64_t counter = 0;
  static uint64_t insns;
  static uint32_t raised;
  enum fast_end end;
  while (n_written)
    {
      n_written--;
      fast_written (sd->fast, written[n_written].from, written[n_written].to - written[n_written].from);
    }
  if (sd->trace_calls)
    {
      /* another image has other functions */
      const uint32_t *entries;
      const int n = trace_call_entries (sd, &entries);
      if (n >= 0)
        fast_entries (sd->fast, entries, n, each_entry);
    }
  core_give_regs (sd);
  counted = sd->cycles;
  if (stops)
    counter = own_counter (sd);
  sd->in_core = 1;
  end = fast_run (sd->fast, turns, stop);
  sd->in_core = 0;
  if (stops)
    counter_keeps_up (sd, counter, clock);
  count_to (sd->cycles);
  sd->regs.pc = stop->pc;
  sd->insns += fast_instructions (sd->fast) - insns;
  insns = fast_instructions (sd->fast);
  if (stop->raised != raised)
    {
      raised = stop->raised;
      if (sd->trace_irq || stop->cause >= 0x20)
        sim_log (sd, "EXCEPTION %#x (%s, address %08x)", stop->cause, core_exception_name (stop->cause), stop->address);
    }
  return end;
}

