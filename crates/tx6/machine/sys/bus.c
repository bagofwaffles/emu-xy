/* Memory bus: RAM regions, flash XIP window, ROM, MMR dispatch.  */
#include "sim.h"
#include <sys/mman.h>

/* The memories lie in one reserved piece of the host's address space, each at
   the distance that its address says, so that the fast core finds all of them
   with one addition.  */
static uint8_t *space;

uint8_t *                       /* NULL = there is no room */
bus_memory (uint32_t base, uint32_t size)
{
  if (!space)
    {
      space = mmap (NULL, (size_t)1 << 32, PROT_NONE, MAP_PRIVATE | MAP_ANON | MAP_NORESERVE, -1, 0);
      if (space == MAP_FAILED)
        {
          space = NULL;
          return NULL;
        }
    }
  if (mprotect (space + base, size, PROT_READ | PROT_WRITE))
    return NULL;
  return space + base;
}

int                             /* below 0: there is no room */
bus_init (bfsim_t *sd)
{
  sd->l1i = bus_memory (L1I_BASE, L1I_SIZE);
  sd->l1a = bus_memory (L1A_BASE, L1A_SIZE);
  sd->l1b = bus_memory (L1B_BASE, L1B_SIZE);
  sd->l1s = bus_memory (L1S_BASE, L1S_SIZE);
  sd->l2 = bus_memory (L2_BASE, L2_SIZE);
  sd->rom = bus_memory (ROM_BASE, ROM_SIZE);
  sd->ddr = bus_memory (DDR_BASE, DDR_SIZE);
  sd->otp = bus_memory (OTP_BASE, OTP_SIZE);
  return sd->l1i && sd->l1a && sd->l1b && sd->l1s && sd->l2 && sd->rom && sd->ddr && sd->otp ? 0 : -1;
}

/* The two tables of pages: what can be read (and executed) and what can be
   written without a further look.  MMRs and holes stay NULL.  */
uint8_t *bus_pages[1 << 20];
static uint8_t *bus_pages_rw[1 << 20];

static void
map (uint32_t base, uint32_t size, uint8_t *mem, uint32_t mem_size, int writable)
{
  uint32_t off;
  for (off = 0; mem_size % BUS_PAGE == 0 && off < size; off += BUS_PAGE)
    {
      bus_pages[(base + off) / BUS_PAGE] = mem + off % mem_size;
      if (writable)
        bus_pages_rw[(base + off) / BUS_PAGE] = mem + off % mem_size;
    }
}

void
bus_map (bfsim_t *sd)
{
  map (L1I_BASE, L1I_SIZE, sd->l1i, L1I_SIZE, 1);
  map (L1A_BASE, L1A_SIZE, sd->l1a, L1A_SIZE, 1);
  map (L1B_BASE, L1B_SIZE, sd->l1b, L1B_SIZE, 1);
  map (L1S_BASE, L1S_SIZE, sd->l1s, L1S_SIZE, 1);
  map (L2_BASE, L2_SIZE, sd->l2, L2_SIZE, 1);
  map (ROM_BASE, ROM_SIZE, sd->rom, ROM_SIZE, 0);
  map (DDR_BASE, DDR_SIZE, sd->ddr, DDR_SIZE, 1);
  map (OTP_BASE, OTP_SIZE, sd->otp, OTP_SIZE, 1);
  map (XIP_BASE, XIP_SIZE, sd->flash, sd->flash_size, 0);
}

static inline uint32_t
load (const uint8_t *p, int sz)
{
  switch (sz)
    {
    case 1: return p[0];
    case 2: return p[0] | (p[1] << 8);
    default: return p[0] | (p[1] << 8) | (p[2] << 16) | ((uint32_t)p[3] << 24);
    }
}

static inline void
store (uint8_t *p, uint32_t val, int sz)
{
  switch (sz)
    {
    case 1: p[0] = val; break;
    case 2: p[0] = val; p[1] = val >> 8; break;
    default: p[0] = val; p[1] = val >> 8; p[2] = val >> 16; p[3] = val >> 24; break;
    }
}

/* Where LEN bytes at ADDR are, if they lie in one page of a table.  */
static inline uint8_t *
quick (uint8_t *const *pages, uint32_t addr, uint32_t len)
{
  uint8_t *p = pages[addr / BUS_PAGE];
  return p && addr % BUS_PAGE + len <= BUS_PAGE ? p + addr % BUS_PAGE : NULL;
}

/* Host pointer for a RAM/ROM/flash-mapped range, or NULL.  */
uint8_t *
bus_ptr (bfsim_t *sd, uint32_t addr, uint32_t len)
{
#define R(base, size, mem) \
  if (addr - (base) < (size) && len <= (size) - (addr - (base))) return (mem) + (addr - (base));
  R (L1I_BASE, L1I_SIZE, sd->l1i);
  R (L1A_BASE, L1A_SIZE, sd->l1a);
  R (L1B_BASE, L1B_SIZE, sd->l1b);
  R (L1S_BASE, L1S_SIZE, sd->l1s);
  R (L2_BASE, L2_SIZE, sd->l2);
  R (ROM_BASE, ROM_SIZE, sd->rom);
  R (DDR_BASE, DDR_SIZE, sd->ddr);
  R (OTP_BASE, OTP_SIZE, sd->otp);
#undef R
  if (addr - XIP_BASE < XIP_SIZE && len <= XIP_SIZE - (addr - XIP_BASE) && sd->flash)
    {
      uint32_t off = (addr - XIP_BASE) % sd->flash_size;
      if (off + len <= sd->flash_size)
        return sd->flash + off;
    }
  return NULL;
}

void
bus_nothing (bfsim_t *sd, uint32_t addr, int sz, int write, uint32_t val)
{
  sd->bus_errors++;
  if (sd->bus_errors <= 200)
    ev_line (sd, "buserror %s %08x %d (pc %08x)", write ? "write" : "read", addr, sz, sim_pc (sd));
  if (sd->bus_errors <= 200 || sd->trace_unknown)
    sim_log (sd, "BUS ERROR: %s %d bytes at %08x%s%08x", write ? "write" : "read", sz, addr,
             write ? " = " : "", write ? val : 0);
  if (!sd->stop_on_bus_error)
    return;
  sim_halt (sd, "bus error");
}

static bfdev_t *
dev_find (bfsim_t *sd, uint32_t addr)
{
  if (addr >= MMR_BASE && addr < MMR_END)
    {
      bfdev_t *d = sd->page[(addr - MMR_BASE) >> 12];
      if (d && addr >= d->base && addr < d->base + d->size)
        return d;
      /* Slow path: another device sharing the page.  */
      for (int i = 0; i < sd->ndevs; i++)
        {
          bfdev_t *e = sd->devs[i];
          if (addr >= e->base && addr < e->base + e->size)
            return e;
        }
    }
  return NULL;
}

static const char *
name_of (bfsim_t *sd, const bfdev_t *d, uint32_t addr)
{
  return sd->mmr_name ? sd->mmr_name (addr) : d->name;
}

uint32_t
mmr_read (bfsim_t *sd, uint32_t addr, int sz)
{
  bfdev_t *d = dev_find (sd, addr);
  uint32_t off, val, word;
  if (!d)
    {
      bus_nothing (sd, addr, sz, 0, 0);
      return 0;
    }
  off = addr - d->base;
  word = d->narrow ? d->read (d, off, sz) : d->read (d, off & ~3u, 4);
  if (sz == 4 || d->narrow)
    val = word;
  else if (sz == 2)
    val = (word >> ((off & 2) * 8)) & 0xffff;
  else
    val = (word >> ((off & 3) * 8)) & 0xff;
  if (sd->trace_mmr || d->trace)
    sim_log (sd, "MMR R%d %08x %-24s -> %08x", sz * 8, addr, name_of (sd, d, addr), val);
  return val;
}

void
mmr_write (bfsim_t *sd, uint32_t addr, uint32_t val, int sz)
{
  bfdev_t *d = dev_find (sd, addr);
  uint32_t off;
  if (!d)
    {
      bus_nothing (sd, addr, sz, 1, val);
      return;
    }
  off = addr - d->base;
  if (sd->trace_mmr || d->trace)
    sim_log (sd, "MMR W%d %08x %-24s <- %08x", sz * 8, addr, name_of (sd, d, addr), val);
  if (sz == 4 || d->narrow)
    d->write (d, off, val, sz);
  else
    {
      /* Sub-word write: read-modify-write of the 32-bit register.  */
      uint32_t word = d->read (d, off & ~3u, 4);
      uint32_t shift = (off & 3) * 8;
      uint32_t mask = (sz == 2 ? 0xffffu : 0xffu) << shift;
      word = (word & ~mask) | ((val << shift) & mask);
      d->write (d, off & ~3u, word, sz);
    }
}

static inline int
is_mmr (uint32_t addr)
{
  return addr >= MMR_BASE && addr < MMR_END;
}

uint32_t
bus_read (bfsim_t *sd, uint32_t addr, int sz)
{
  uint8_t *p = quick (bus_pages, addr, sz);
  if (p)
    return load (p, sz);
  if (is_mmr (addr))
    return mmr_read (sd, addr, sz);
  p = bus_ptr (sd, addr, sz);
  if (!p)
    {
      bus_nothing (sd, addr, sz, 0, 0);
      return 0;
    }
  return load (p, sz);
}

void
bus_write (bfsim_t *sd, uint32_t addr, uint32_t val, int sz)
{
  uint8_t *p = quick (bus_pages_rw, addr, sz);
  if (p && !sd->note_writes)
    {
      store (p, val, sz);
      bus_wrote (sd, addr, sz);
      return;
    }
  if (is_mmr (addr))
    {
      mmr_write (sd, addr, val, sz);
      return;
    }
  if (addr >= XIP_BASE && addr < XIP_BASE + XIP_SIZE)
    {
      bus_nothing (sd, addr, sz, 1, val);  /* flash window is read-only */
      return;
    }
  if (addr >= ROM_BASE && addr < ROM_BASE + ROM_SIZE)
    {
      bus_nothing (sd, addr, sz, 1, val);
      return;
    }
  p = bus_ptr (sd, addr, sz);
  if (!p)
    {
      bus_nothing (sd, addr, sz, 1, val);
      return;
    }
  if (sd->note_writes)
    sd->note_write (sd, addr, sz);
  store (p, val, sz);
  bus_wrote (sd, addr, sz);
}

/* The same for a range that can be written: not the flash's window, nor the ROM.  */
uint8_t *
bus_ram (bfsim_t *sd, uint32_t addr, uint32_t len)
{
  return addr - XIP_BASE < XIP_SIZE || addr - ROM_BASE < ROM_SIZE ? NULL : bus_ptr (sd, addr, len);
}

/* One access of a block that is not in one memory.  The block ends, and is an
   error, where nothing takes it.  */
static int
block_write (bfsim_t *sd, uint32_t addr, uint32_t val, int sz)
{
  bus_write (sd, addr, val, sz);
  return sd->halted || !(is_mmr (addr) ? dev_find (sd, addr) != NULL : bus_ram (sd, addr, sz) != NULL) ? -1 : 0;
}

int
bus_write_block (bfsim_t *sd, uint32_t addr, const void *src, uint32_t len)
{
  const uint8_t *s = src;
  uint8_t *p = bus_ram (sd, addr, len);
  if (p)
    {
      memcpy (p, src, len);
      bus_wrote (sd, addr, len);
      return 0;
    }
  for (uint32_t i = 0; i < len; i++)
    if (block_write (sd, addr + i, s[i], 1))
      return -1;
  return 0;
}

int
bus_fill (bfsim_t *sd, uint32_t addr, uint32_t val, uint32_t len)
{
  uint8_t *p = bus_ram (sd, addr, len);
  if (p)
    {
      if (val == 0)
        memset (p, 0, len);
      else
        for (uint32_t i = 0; len - i >= 4; i += 4)
          {
            p[i] = val; p[i + 1] = val >> 8; p[i + 2] = val >> 16; p[i + 3] = val >> 24;
          }
      bus_wrote (sd, addr, len);
      return 0;
    }
  for (uint32_t i = 0; len - i >= 4; i += 4)
    if (block_write (sd, addr + i, val, 4))
      return -1;
  return 0;
}

uint32_t
bus_strlen (bfsim_t *sd, uint32_t addr)
{
  uint32_t n = 0;
  while (bus_read (sd, addr + n, 1) && n < 0x100000)
    n++;
  return n;
}

void
bus_read_str (bfsim_t *sd, uint32_t addr, char *dst, size_t max)
{
  size_t i;
  for (i = 0; i + 1 < max; i++)
    {
      dst[i] = bus_read (sd, addr + i, 1);
      if (!dst[i])
        return;
    }
  dst[i] = 0;
}
