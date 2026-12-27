/* Boot ROM emulation: parse a BF70x boot stream (.ldr) from the flash
   image, load its blocks, run INIT blocks on the core, jump to the entry.  */
#include "sim.h"

#define BFLAG_FINAL     0x8000
#define BFLAG_FIRST     0x4000
#define BFLAG_INDIRECT  0x2000
#define BFLAG_IGNORE    0x1000
#define BFLAG_INIT      0x0800
#define BFLAG_CALLBACK  0x0400
#define BFLAG_QUICKBOOT 0x0200
#define BFLAG_FILL      0x0100
#define BFLAG_AUX       0x0020
#define BFLAG_SAVE      0x0010

/* The blocks take no time here: a few times all the memory there is.  */
#define MOST_FILLED (4ull * DDR_SIZE)

struct loader
{
  bfsim_t *sd;
  int active;            /* parsing a stream */
  int in_init;           /* core is executing an INIT block */
  uint32_t off;          /* current block header offset in flash */
  uint32_t start;
  uint32_t entry;
  int have_entry;
  int nblocks;
  uint64_t filled;       /* bytes, by blocks that only fill */
  uint32_t saved_pc, saved_rets;
};

void
loader_init (bfsim_t *sd)
{
  struct loader *l = calloc (1, sizeof *l);
  l->sd = sd;
  sd->ldr = l;
}

int
loader_busy (bfsim_t *sd)
{
  return sd->ldr->active;
}

static uint32_t
fl32 (bfsim_t *sd, uint32_t off)
{
  const uint8_t *p = sd->flash + (off % sd->flash_size);
  return p[0] | (p[1] << 8) | (p[2] << 16) | ((uint32_t)p[3] << 24);
}

static void
loader_finish (struct loader *l)
{
  bfsim_t *sd = l->sd;
  l->active = 0;
  sim_log (sd, "boot stream @%06x: %d blocks, entry %08x", l->start, l->nblocks, l->entry);
  syms_autoselect (sd, l->start);
  sd->boot_offset = l->start;
  sd->regs.pc = l->entry;
  /* The application starts with no hardware loops active.  */
  sd->regs.loop[0].count = sd->regs.loop[1].count = 0;
  if (sd->stop_at_entry)
    {
      sd->running = 0;
      sd->halt_reason = "loaded";
    }
}

static void
give_up (struct loader *l, const char *why)
{
  l->active = 0;
  sim_halt (l->sd, why);
}

/* Process blocks until an INIT block needs the core, or the stream ends.  */
static void
loader_run (struct loader *l)
{
  bfsim_t *sd = l->sd;
  while (l->active && !l->in_init)
    {
      uint32_t code, tgt, cnt, arg, flags;
      int bad = 0;
      uint8_t chk = 0;
      int i;

      if (l->off > sd->flash_size - 16)
        {
          sim_log (sd, "boot stream ran off the end of flash at %06x", l->off);
          give_up (l, "bad boot stream");
          return;
        }
      code = fl32 (sd, l->off);
      tgt = fl32 (sd, l->off + 4);
      cnt = fl32 (sd, l->off + 8);
      arg = fl32 (sd, l->off + 12);
      for (i = 0; i < 16; i++)
        chk ^= sd->flash[l->off + i];
      if ((code >> 24) != 0xAD || chk != 0)
        {
          sim_log (sd, "boot stream: bad block header at %06x (code %08x xor %02x)", l->off, code, chk);
          give_up (l, "bad boot block");
          return;
        }
      flags = code & 0xffff;
      if (!(flags & BFLAG_FILL) && cnt > sd->flash_size - 16 - l->off)
        {
          give_up (l, "boot block payload beyond flash");
          return;
        }
      l->nblocks++;
      if (sd->trace_rom)
        sim_log (sd, "block %06x: flags %04x tgt %08x cnt %08x arg %08x", l->off, flags, tgt, cnt, arg);

      if ((flags & BFLAG_FIRST) && !l->have_entry)
        {
          l->entry = tgt;
          l->have_entry = 1;
        }

      if (flags & BFLAG_FILL)
        {
          if (!(flags & BFLAG_IGNORE) && cnt)
            {
              bad = bus_fill (sd, tgt, arg, cnt);
              l->filled += cnt;
              if (!bad && l->filled > MOST_FILLED)
                {
                  give_up (l, "a boot stream that fills the memory again and again");
                  return;
                }
            }
          l->off += 16;
        }
      else
        {
          if (!(flags & BFLAG_IGNORE) && cnt)
            bad = bus_write_block (sd, tgt, sd->flash + l->off + 16, cnt);
          l->off += 16 + cnt;
        }
      if (bad)
        {
          give_up (l, "a boot block for memory that is not there");
          return;
        }

      if (flags & BFLAG_INIT)
        {
          /* Call the init code; it returns through RETS to our hook.  */
          sim_log (sd, "boot stream: INIT block, calling %08x", tgt);
          l->in_init = 1;
          sd->regs.rets = LOADER_RETURN_HOOK;
          sd->regs.pc = tgt;
          /* A new DXE follows the init block.  */
          l->have_entry = 0;
          return;
        }
      if (flags & BFLAG_FINAL)
        {
          loader_finish (l);
          return;
        }
    }
}

/* A unit has a small first stage at the start of its flash, which no update
   brings.  With nothing there, as in a flash that was put together from the
   files of an update, this does its work: it goes on with the bootloader in the
   slot that the selector names, or in the other one when that slot is empty.  */
static uint32_t
without_first_stage (bfsim_t *sd)
{
  enum { SELECTOR = 0xD000, SLOT_0 = 0x10000, SLOT_1 = 0x50000 };
  const uint32_t chosen = fl32 (sd, SELECTOR) & 0xff ? SLOT_1 : SLOT_0;
  const uint32_t off = fl32 (sd, chosen) == 0xffffffff ? SLOT_0 + SLOT_1 - chosen : chosen;
  sim_log (sd, "no first stage: on with the bootloader at %06x", off);
  return off;
}

void
loader_boot (bfsim_t *sd, uint32_t flash_off)
{
  struct loader *l = sd->ldr;
  if (!flash_off && fl32 (sd, 0) == 0xffffffff)
    flash_off = without_first_stage (sd);
  l->active = 1;
  l->in_init = 0;
  l->off = flash_off;
  l->start = flash_off;
  l->have_entry = 0;
  l->entry = 0;
  l->nblocks = 0;
  l->filled = 0;
  ev_line (sd, "boot %06x", flash_off);
  sim_log (sd, "ROM boot from flash offset %06x", flash_off);
  loader_run (l);
}

/* INIT block returned.  */
void
loader_hook (bfsim_t *sd)
{
  struct loader *l = sd->ldr;
  if (!l->active || !l->in_init)
    {
      sim_log (sd, "unexpected jump to the loader hook");
      sim_halt (sd, "loader hook");
      return;
    }
  sim_log (sd, "boot stream: INIT block returned");
  l->in_init = 0;
  loader_run (l);
}
