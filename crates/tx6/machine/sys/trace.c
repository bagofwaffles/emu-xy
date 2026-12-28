/* Symbol tables and the trace of calls.  */
#include "sim.h"
#include <stdarg.h>

typedef struct sym { uint32_t addr; char *name; } sym_t;

typedef struct symset
{
  char *tag;
  sym_t *syms;
  int n, cap;
  struct symset *next;
} symset_t;

struct symtab
{
  symset_t *sets;
  symset_t *active;
};

static int
sym_cmp (const void *a, const void *b)
{
  const sym_t *x = a, *y = b;
  return x->addr < y->addr ? -1 : x->addr > y->addr;
}

static symset_t *
symset (bfsim_t *sd, const char *tag)
{
  symset_t *s;
  for (s = sd->syms->sets; s; s = s->next)
    if (!strcmp (s->tag, tag))
      return s;
  s = calloc (1, sizeof *s);
  s->tag = strdup (tag);
  s->next = sd->syms->sets;
  sd->syms->sets = s;
  return s;
}

/* Lines of "image, address, kind, name".  */
int
syms_load (bfsim_t *sd, const char *path)
{
  FILE *f = host_open (path, "rb");
  char line[4096];
  symset_t *s;
  int total = 0;
  if (!f)
    {
      sim_print ("symbols: cannot open %s\n", path);
      return -1;
    }
  if (!sd->syms)
    sd->syms = calloc (1, sizeof *sd->syms);
  while (fgets (line, sizeof line, f))
    {
      char tag[64], kind[8], name[512];
      unsigned addr;
      if (line[0] == '#' || sscanf (line, "%63s %x %7s %511s", tag, &addr, kind, name) != 4 || kind[0] != 'f')
        continue;
      s = symset (sd, tag);
      if (s->n == s->cap)
        {
          s->cap = s->cap ? s->cap * 2 : 1024;
          s->syms = realloc (s->syms, s->cap * sizeof (sym_t));
        }
      s->syms[s->n].addr = addr;
      s->syms[s->n].name = strdup (name);
      s->n++;
      total++;
    }
  fclose (f);
  for (s = sd->syms->sets; s; s = s->next)
    qsort (s->syms, s->n, sizeof (sym_t), sym_cmp);
  sim_print ("symbols: %d from %s\n", total, path);
  return 0;
}

/* Temporarily switch to the Nordic application's symbols (and back).  */
void
symtab_select_nrf (bfsim_t *sd, int on)
{
  static symset_t *saved;
  symset_t *s;
  if (!sd->syms)
    return;
  if (on)
    {
      saved = sd->syms->active;
      for (s = sd->syms->sets; s; s = s->next)
        if (!strcmp (s->tag, "napp"))
          {
            sd->syms->active = s;
            return;
          }
      sd->syms->active = NULL;
    }
  else
    sd->syms->active = saved;
}

void
syms_select (bfsim_t *sd, const char *tag)
{
  symset_t *s;
  if (!sd->syms)
    return;
  for (s = sd->syms->sets; s; s = s->next)
    if (!strcmp (s->tag, tag))
      {
        sd->syms->active = s;
        return;
      }
}

/* Pick the symbol set for the image booted from a flash offset.  */
void
syms_autoselect (bfsim_t *sd, uint32_t flash_off)
{
  if (flash_off == 0)
    syms_select (sd, "first");
  else if (flash_off == 0x10000 || flash_off == 0x50000)
    syms_select (sd, "boot");
  else if (flash_off == 0x92000)
    syms_select (sd, "os");
}

const char *
sym_lookup (bfsim_t *sd, uint32_t addr, uint32_t *off)
{
  symset_t *s = sd->syms ? sd->syms->active : NULL;
  int lo, hi;
  if (!s || !s->n)
    return NULL;
  lo = 0; hi = s->n - 1;
  if (addr < s->syms[0].addr)
    return NULL;
  while (lo < hi)
    {
      int mid = (lo + hi + 1) / 2;
      if (s->syms[mid].addr <= addr)
        lo = mid;
      else
        hi = mid - 1;
    }
  if (off)
    *off = addr - s->syms[lo].addr;
  /* Reject matches that are implausibly far away.  */
  if (addr - s->syms[lo].addr > 0x20000)
    return NULL;
  return s->syms[lo].name;
}

const char *
sym_str (bfsim_t *sd, uint32_t addr)
{
  static char buf[4][600];
  static int which;
  uint32_t off = 0;
  const char *n = sym_lookup (sd, addr, &off);
  char *b = buf[which++ & 3];
  if (!n)
    {
      b[0] = 0;
      return b;
    }
  if (off)
    snprintf (b, 600, "%s+%#x", n, off);
  else
    snprintf (b, 600, "%s", n);
  return b;
}

uint32_t
sym_addr (bfsim_t *sd, const char *name)
{
  symset_t *s = sd->syms ? sd->syms->active : NULL;
  if (!s)
    return 0;
  for (int i = 0; i < s->n; i++)
    if (!strcmp (s->syms[i].name, name))
      return s->syms[i].addr;
  return 0;
}

/* Function-entry trace: called when PC lands exactly on a symbol.  */
/* TRACE_CALLS_FILTER: function names with commas between; a trailing '*'
   matches a prefix.  */
static int
trace_call_match (bfsim_t *sd, const char *n)
{
  const char *f = sd->trace_calls_filter;
  size_t ln = strlen (n);
  if (!f)
    return 1;
  while (*f)
    {
      const char *e = strchr (f, ',');
      size_t l = e ? (size_t)(e - f) : strlen (f);
      if (l && f[l - 1] == '*' ? !strncmp (f, n, l - 1) : (l == ln && !memcmp (f, n, l)))
        return 1;
      if (!e)
        break;
      f = e + 1;
    }
  return 0;
}

/* The addresses that trace_call_hook prints a line for, of the symbols of now:
   how many, or -1 when they are those of the call before.  */
int
trace_call_entries (bfsim_t *sd, const uint32_t **entries)
{
  static const symset_t *of;
  static uint32_t *pcs;
  const symset_t *s = sd->syms ? sd->syms->active : NULL;
  int n = 0;
  if (!s || s == of)
    return -1;
  of = s;
  pcs = realloc (pcs, s->n * sizeof *pcs);
  for (int i = 0; i < s->n; i++)
    if (trace_call_match (sd, sym_lookup (sd, s->syms[i].addr, NULL)))
      pcs[n++] = s->syms[i].addr;
  *entries = pcs;
  return n;
}

void
trace_call_hook (bfsim_t *sd, uint32_t pc, const uint32_t *r)
{
  uint32_t off = 0;
  const char *n = sym_lookup (sd, pc, &off);
  if (n && off == 0 && trace_call_match (sd, n))
    sim_print ("[%12" PRIu64 "] CALL %08x %s (R0=%08x R1=%08x R2=%08x)\n", sd->cycles, pc, n,
               r[0], r[1], r[2]);
}
