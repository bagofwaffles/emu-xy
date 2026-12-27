/* Simulation kernel: scheduler, device registry, run loop glue.  */
#include "sim.h"
#include <stdarg.h>
#include <time.h>

/* ---------------- scheduler ---------------- */

void
sched_cancel (bfsim_t *sd, ev_t *ev)
{
  ev_t **pp = &sd->events;
  if (!ev->armed)
    return;
  while (*pp)
    {
      if (*pp == ev)
        {
          *pp = ev->next;
          break;
        }
      pp = &(*pp)->next;
    }
  ev->armed = 0;
  ev->next = NULL;
}

void
sched_at (bfsim_t *sd, ev_t *ev, uint64_t when)
{
  ev_t **pp;
  if (ev->armed)
    sched_cancel (sd, ev);
  if (when <= sd->cycles)
    when = sd->cycles + 1;
  ev->when = when;
  ev->armed = 1;
  pp = &sd->events;
  while (*pp && (*pp)->when <= when)
    pp = &(*pp)->next;
  ev->next = *pp;
  *pp = ev;
  if (sd->turns_of)
    {
      if (when < sd->turns_limit)
        sd->link.over = 1;
      if (when < sd->link.from + *sd->turn_end)
        sd->link.stop = 1;
    }
  else if (when < sd->run_end)
    sd->link.stop = 1;
}

void
sched_in (bfsim_t *sd, ev_t *ev, uint64_t delta)
{
  sched_at (sd, ev, sd->cycles + delta);
}

uint64_t
host_time (void)
{
  struct timespec t;
  clock_gettime (CLOCK_MONOTONIC, &t);
  return (uint64_t)t.tv_sec * 1000000000 + (uint64_t)t.tv_nsec;
}

/* One event of MEASURED is measured and stands for them all.  */
static void
run_timed (bfsim_t *sd, ev_t *ev)
{
  enum { MEASURED = 17 };
  static unsigned turn;
  uint64_t before;
  int nordic;
  if (++turn < MEASURED)
    {
      ev->fn (sd, ev->arg);
      return;
    }
  turn = 0;
  nordic = ev->name && !strcmp (ev->name, "nrf-run");
  before = host_time ();
  ev->fn (sd, ev->arg);
  *(nordic ? &sd->host_nordic : &sd->host_devices) += MEASURED * (host_time () - before);
}

void
sched_run_first (bfsim_t *sd)
{
  ev_t *ev = sd->events;
  sd->events = ev->next;
  ev->armed = 0;
  ev->next = NULL;
  if (sd->trace_events)
    sim_log (sd, "event %s", ev->name ? ev->name : "?");
  if (sd->paced)
    run_timed (sd, ev);
  else
    ev->fn (sd, ev->arg);
}

void
sched_run_due (bfsim_t *sd)
{
  while (sd->events && sd->events->when <= sd->cycles)
    sched_run_first (sd);
}

/* ---------------- reset ----------------

   A module registers the state that a reset puts back; the copy is taken
   when the machine starts for the first time.  Events inside it end.  */

struct keep
{
  void *live, *copy;
  size_t size;
  int what;
  struct keep *next;
};

static struct keep *keeps;

void
sim_keep (void *state, size_t size, int what)
{
  struct keep *k = calloc (1, sizeof *k);
  k->live = state;
  k->size = size;
  k->what = what;
  k->next = keeps;
  keeps = k;
}

void
sim_keep_now (void)
{
  struct keep *k;
  for (k = keeps; k; k = k->next)
    {
      k->copy = malloc (k->size);
      memcpy (k->copy, k->live, k->size);
    }
}

void
sim_reset_state (bfsim_t *sd, int what)
{
  struct keep *k;
  for (k = keeps; k; k = k->next)
    if (k->copy && k->what <= what)
      {
        ev_t *ev = sd->events, *next;
        for (; ev; ev = next)
          {
            next = ev->next;
            if ((char *)ev >= (char *)k->live && (char *)ev < (char *)k->live + k->size)
              sched_cancel (sd, ev);
          }
        memcpy (k->live, k->copy, k->size);
      }
}

/* ---------------- the Blackfin's supply and its boot key ---------------- */

void
bf_boot_key (bfsim_t *sd, int level)
{
  ev_line (sd, "bootkey %d", level);
  gpio_set_input (sd, 2, 2, level);
}

void
bf_power (bfsim_t *sd, int on)
{
  if (on == sd->bf_powered)
    return;
  sd->bf_powered = on;
  ev_line (sd, on ? "power on" : "power off");
  if (!on)
    {
      sim_log (sd, "Blackfin rails off");
      /* The memories lose their contents.  */
      memset (sd->l1i, 0, L1I_SIZE);
      memset (sd->l1a, 0, L1A_SIZE);
      memset (sd->l1b, 0, L1B_SIZE);
      memset (sd->l1s, 0, L1S_SIZE);
      memset (sd->l2, 0, L2_SIZE);
      memset (sd->ddr, 0, DDR_SIZE);
      /* The fast core forgets its code when it is reset (core_reset), which
         comes before it runs again.  */
      sim_reset_state (sd, KEEP_POWER);
      return;
    }
  sd->reset_requested = 0;
  core_reset (sd);
  sim_log (sd, "Blackfin powered: booting from flash offset %06x (PORTC2=%d)", sd->bf_boot_off, gpio_pin_read (sd, 2, 2));
  loader_boot (sd, sd->bf_boot_off);
  sd->bf_boot_off = 0;                /* the next time from the first stage */
}

/* ---------------- devices ---------------- */

bfdev_t *
dev_add (bfsim_t *sd, const char *name, uint32_t base, uint32_t size,
         uint32_t (*read) (bfdev_t *, uint32_t, int),
         void (*write) (bfdev_t *, uint32_t, uint32_t, int), void *priv)
{
  bfdev_t *d = calloc (1, sizeof *d);
  uint32_t a;
  d->name = name;
  d->base = base;
  d->size = size;
  d->read = read;
  d->write = write;
  d->priv = priv;
  d->sd = sd;
  if (sd->ndevs < (int)(sizeof sd->devs / sizeof sd->devs[0]))
    sd->devs[sd->ndevs++] = d;
  for (a = base & ~0xfffu; a < base + size; a += 0x1000)
    {
      if (a >= MMR_BASE && a < MMR_END)
        {
          uint32_t pg = (a - MMR_BASE) >> 12;
          /* A later, smaller device inside a page wins only if the page
             was still unowned; peripherals own whole pages here.  */
          if (!sd->page[pg])
            sd->page[pg] = d;
          else if (sd->page[pg]->size > size)
            {
              /* Two devices in one page: keep the first (bus.c looks at
                 both via dev_find).  */
            }
        }
    }
  return d;
}

uint32_t
stub_read (bfdev_t *d, uint32_t off, int sz)
{
  (void)sz;
  if (off / 4 < d->size / 4)
    return d->regs[off / 4];
  return 0;
}

void
stub_write (bfdev_t *d, uint32_t off, uint32_t val, int sz)
{
  (void)sz;
  if (off / 4 < d->size / 4)
    d->regs[off / 4] = val;
}

bfdev_t *
dev_stub (bfsim_t *sd, const char *name, uint32_t base, uint32_t size)
{
  bfdev_t *d = dev_add (sd, name, base, size, stub_read, stub_write, NULL);
  d->regs = calloc (size / 4 + 1, sizeof (uint32_t));
  sim_keep (d->regs, size, KEEP_RESET);
  return d;
}

/* ---------------- logging ---------------- */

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

uint32_t
sim_pc (bfsim_t *sd)
{
  return sd->in_core == 1 || (sd->other && !sd->regs_here) ? *sd->core_pc : sd->regs.pc;
}

void
sim_log (bfsim_t *sd, const char *fmt, ...)
{
  va_list ap;
  if (!sim_messages)
    return;
  sim_print ("[%12" PRIu64 "] %08x %-28s ", sd->cycles, sim_pc (sd), sym_str (sd, sim_pc (sd)));
  va_start (ap, fmt);
  vfprintf (sim_messages, fmt, ap);
  va_end (ap);
  sim_print ("\n");
}

void
sim_halt (bfsim_t *sd, const char *why)
{
  sd->running = 0;
  sd->halted = 1;
  sd->halt_reason = why;
  sd->exit_code = 1;
  sd->link.stop = 1;
  sim_log (sd, "HALT: %s", why);
}

void
sim_request_reset (bfsim_t *sd, const char *why)
{
  ev_line (sd, "reset %s", why);
  sim_log (sd, "SYSTEM RESET requested: %s", why);
  sd->reset_requested = 1;
  sd->link.stop = 1;
}
