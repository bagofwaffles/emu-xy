/* The run loop: one instruction after the other, events when they are due,
   sleep, and what comes after a reset.  */
#include "sim.h"

volatile int g_stop;

struct cost *
cost_of (bfsim_t *sd, uint32_t pc)
{
  struct cost **part = &sd->profile[pc >> 16];
  if (!*part)
    *part = calloc (0x8000, sizeof **part);
  return *part + ((pc & 0xffff) >> 1);
}

/* The core waits for the next event, or for the end of this piece of time.  */
static void
sleep_to_next (bfsim_t *sd)
{
  uint64_t to = sd->events ? sd->events->when : UINT64_MAX;
  if (sd->paced && sd->max_cycles && to > sd->max_cycles)
    to = sd->max_cycles;
  if (to <= sd->cycles)
    return;
  if (sd->bf_powered)
    {
      core_advance (sd, to - sd->cycles);
      sd->slept += to - sd->cycles;
    }
  sd->cycles = to;
}

/* The PC is in the boot ROM, whose routines are rom.c's.  */
void
run_in_rom (bfsim_t *sd, uint32_t pc)
{
  if (pc == LOADER_RETURN_HOOK)
    loader_hook (sd);
  else if (pc == CALL_RETURN_HOOK)
    {
      sd->running = 0;
      sd->halt_reason = "returned";
    }
  else
    {
      const uint64_t before = sd->cycles;
      rom_dispatch (sd, pc);
      core_advance (sd, sd->cycles - before);
    }
}

/* The core waits or has no supply: on to the next event.  */
void
run_wait (bfsim_t *sd)
{
  if (!sd->events && !sd->paced)
    {
      sim_log (sd, "IDLE with nothing scheduled: nothing can ever wake the core");
      sim_halt (sd, "idle forever");
      return;
    }
  sleep_to_next (sd);
  sched_run_due (sd);
  if (sd->halted)
    return;
  if (sd->bf_powered && (sd->other ? sd->other->wakes (sd) : sd->link.lines))
    sd->idle = 0;               /* the fast core sees for itself whether that wakes it */
  if (sd->max_cycles && sd->cycles >= sd->max_cycles)
    {
      sd->running = 0;
      sd->halt_reason = "time limit";
    }
}

/* The chip's reset: from the start of the flash again.  */
static void
reset (bfsim_t *sd)
{
  sd->reset_requested = 0;
  if (sd->cycles - sd->resets_from > MS (1))
    {
      sd->resets_from = sd->cycles;
      sd->resets = 0;
    }
  if (++sd->resets > 100)       /* a start takes no time here: this would go on for ever */
    {
      sim_halt (sd, "a program that only resets the chip");
      return;
    }
  sim_reset_state (sd, KEEP_RESET);
  rcu_reset_reason (sd, 0);
  core_reset (sd);
  sim_log (sd, "rebooting from flash offset 0");
  loader_boot (sd, 0);
}

/* The fast core has stopped before its time was up.  */
static void
fast_stopped (bfsim_t *sd, enum fast_end end, const struct fast_stop *stop)
{
  switch (end)
    {
    case FAST_TIME:
      break;
    case FAST_IDLE:
      sd->idle = 1;
      break;
    case FAST_TRAP:
      if (stop->pc == sd->stop_pc)
        {
          sd->running = 0;
          sd->halt_reason = "arrived";
        }
      else if (stop->pc == ROM_BASE)
        sim_request_reset (sd, "RAISE 1 (core reset)");
      else
        {
          core_regs_here (sd);
          run_in_rom (sd, stop->pc);
        }
      break;
    case FAST_EXCEPTION:
    case FAST_DOUBLE_FAULT:
      fast_go_on (sd->fast);
      sim_halt (sd, sd->in_call ? core_exception_name (stop->cause)
                    : end == FAST_EXCEPTION ? "an exception without a handler" : "double fault");
      break;
    case FAST_EMULATION:
      fast_go_on (sd->fast);
      core_regs_here (sd);
      sim_log (sd, "EMUEXCPT at %08x ignored", stop->pc);
      break;
    }
}

/* The first event is one that has nothing to do: the core may go on past it, and
   past those that follow it, to the next one of another kind.  */
static ev_t *
passes_by (bfsim_t *sd, uint64_t end)
{
  ev_t *ev = sd->events;
  return ev && ev->idle && ev->when == end && end > sd->cycles && ev->idle (ev->arg) ? ev : NULL;
}

/* It has come a few times meanwhile, and will come again: before what has been
   scheduled for the same time since.  */
static void
passed_by (bfsim_t *sd, uint64_t last)
{
  ev_t **pp = &sd->events, *ev = sd->turns_of;
  sd->turns_of = NULL;
  if (!last)
    return;
  sched_cancel (sd, ev);
  ev->when = last + ev->period;
  ev->armed = 1;
  while (*pp && (*pp)->when < ev->when)
    pp = &(*pp)->next;
  ev->next = *pp;
  *pp = ev;
  ev->passed (ev->arg, last);
}

/* The core's next run: up to the next event.  */
static void
plan_run (bfsim_t *sd, struct fast_turns *t)
{
  uint64_t end = sd->events ? sd->events->when : sd->cycles + MS (1);
  ev_t *idle;
  if (sd->max_cycles && end > sd->max_cycles)
    end = sd->max_cycles;
  sd->run_end = end;
  t->end = end > sd->cycles ? end : sd->cycles + 1;
  t->step = t->limit = t->last = 0;
  idle = sd->together ? passes_by (sd, end) : NULL;
  if (idle)
    {
      sd->turns_of = idle;
      sd->turns_limit = idle->next ? idle->next->when : UINT64_MAX;
      if (sd->max_cycles && sd->turns_limit > sd->max_cycles)
        sd->turns_limit = sd->max_cycles;
      t->step = idle->period;
      t->limit = sd->turns_limit;
    }
}

/* The core has come to the end of a run: what is between that and the next one,
   and the next one.  Or 0, and the main loop does the rest.  */
int
run_next (bfsim_t *sd, struct fast_turns *t)
{
  if (sd->cycles >= sd->together || !sd->running || sd->reset_requested || !sd->bf_powered)
    return 0;
  sd->run_end = 0;
  if (sd->turns_of)
    passed_by (sd, t->last);
  while (sd->events && sd->events->when <= sd->cycles)
    {
      if (sd->events->outside)
        return 0;
      sched_run_first (sd);
      if (sd->link.stop || !sd->running || g_stop || sd->reset_requested || !sd->bf_powered)
        return 0;
    }
  if (g_stop || (sd->max_cycles && sd->cycles >= sd->max_cycles))
    return 0;
  sd->link.over = 0;
  plan_run (sd, t);
  return 1;
}

/* The fast core runs from one event to the next.  */
static void
run_fast (bfsim_t *sd)
{
  while (sd->running && !g_stop && !sd->reset_requested)
    {
      /* whoever looks at every event or every run gets them all; the calls may be traced from some moment on */
      const int apart = sd->max_insns || sd->profile || sd->trace_events || sd->trace_irq || sd->trace_calls ||
        sd->note_writes;
      struct fast_stop stop;
      struct fast_turns turns;
      enum fast_end why;

      if (sd->idle || !sd->bf_powered)
        {
          run_wait (sd);
          continue;
        }
      sd->together = apart ? 0 : sd->cycles + MS (1);
      plan_run (sd, &turns);
      if (sd->max_insns)
        {
          /* an instruction takes a cycle or more */
          const uint64_t left = sd->max_insns > sd->insns ? sd->max_insns - sd->insns : 0;
          if (!left)
            {
              sd->running = 0;
              sd->halt_reason = "instruction limit";
              break;
            }
          if (turns.end > sd->cycles + left)
            turns.end = sd->cycles + left;
        }
      why = core_run (sd, &turns, &stop);
      sd->run_end = 0;
      if (sd->turns_of)
        passed_by (sd, turns.last);
      if (why != FAST_TIME)
        fast_stopped (sd, why, &stop);
      if (sd->halted)
        break;

      if (sd->events && sd->cycles >= sd->events->when)
        sched_run_due (sd);
      if (sd->halted)
        break;
      if (sd->max_cycles && sd->cycles >= sd->max_cycles)
        {
          sd->running = 0;
          sd->halt_reason = "time limit";
        }
    }
}

void
sim_run (bfsim_t *sd)
{
  sd->running = 1;
  sd->halted = 0;
  if (sd->fast)
    {
      fast_stop_at (sd->fast, sd->stop_pc);
      core_watch (sd);
      if (!sd->idle)
        fast_wake (sd->fast);
    }
  while (sd->running)
    {
      if (sd->other)
        sd->other->run (sd);
      else
        run_fast (sd);
      if (sd->halted)
        break;
      if (g_stop)
        {
          sd->running = 0;
          sd->halt_reason = "interrupted";
        }
      if (sd->reset_requested)
        reset (sd);
    }
  core_regs_here (sd);
}
