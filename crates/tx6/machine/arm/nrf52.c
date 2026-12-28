/* nRF52840 SoC model around the ARMv7-M core: memories, Nordic-style
   peripherals (TASKS/EVENTS/SHORTS/INTEN), PPI, EasyDMA UARTE/TWIM/SPIM,
   timers, RTC, WDT, NVMC, GPIO, and the TX-6 board's I2C devices.
   Shares the Blackfin emulator's scheduler (sys/sim.h).  */
#include "../sys/sim.h"
#include "armv7m.h"
#include "nrf52.h"
#include "nrf52_parts.h"
#include "usb_c.h"
#include "air.h"

#define NRF_CLK_HZ     64000000ULL
/* Blackfin scheduler cycles per nRF cycle: 400 MHz / 64 MHz */
#define NRF_SLICE US (2)
#define ARMCYC_TO_CYC(n) ((uint64_t)(n) * 25 / 4)

static struct nrf *g_nrf;   /* single instance */

static const char *nrf_sym (void *ctx, uint32_t addr);

/* ---------------- memory interface for the core ---------------- */

static uint32_t
nrf_periph_read (struct nrf *n, uint32_t addr, int sz);
static void
nrf_periph_write (struct nrf *n, uint32_t addr, uint32_t val, int sz);

/* The flash and the core share one bus: code in the flash stands still while a
   word is written or a page erased (product specification, NVMC: 41 us and
   85 ms).  Peripherals go on.  */
#define NVMC_WRITE_CYCLES (NRF_CLK_HZ * 41 / 1000000)
#define NVMC_ERASE_CYCLES (NRF_CLK_HZ * 85 / 1000)

/* Words written one after the other are one line of the event log.  */
static void
flash_line_end (struct nrf *n)
{
  if (n->stored_to != n->stored_from)
    ev_line (n->sd, "nordic flash write %06x %x", n->stored_from, n->stored_to - n->stored_from);
  n->stored_from = n->stored_to = 0;
}

static void
flash_stored (struct nrf *n, uint32_t addr, int len)
{
  n->cpu.cycles += NVMC_WRITE_CYCLES;
  arm_flash_changed (&n->cpu, addr, len);
  if (addr != n->stored_to || n->stored_to == n->stored_from)
    {
      flash_line_end (n);
      n->stored_from = addr;
    }
  n->stored_to = addr + len;
}

static uint32_t
nrf_read (void *ctx, uint32_t addr, int sz, int *fault)
{
  struct nrf *n = ctx;
  const uint8_t *p = NULL;
  uint32_t v;
  if (addr < NRF_FLASH_SIZE)
    p = n->flash + addr;
  else if (addr >= 0x20000000 && addr < 0x20000000 + NRF_RAM_SIZE)
    p = n->ram + (addr - 0x20000000);
  else if (addr >= 0x10000000 && addr < 0x10001000)
    return n->ficr[(addr & 0xfff) >> 2] >> ((addr & 3) * 8) & (sz == 4 ? 0xffffffffu : sz == 2 ? 0xffff : 0xff);
  else if (addr >= 0x10001000 && addr < 0x10002000)
    return n->uicr[(addr & 0xfff) >> 2] >> ((addr & 3) * 8) & (sz == 4 ? 0xffffffffu : sz == 2 ? 0xffff : 0xff);
  else if (addr >= 0xE000E000 && addr < 0xE000F000)
    {
      uint32_t w = arm_scs_read (&n->cpu, addr & 0xffc, 4);
      if (sz == 4) return w;
      w >>= (addr & 3) * 8;
      return sz == 2 ? (w & 0xffff) : (w & 0xff);
    }
  else if ((addr >= 0x40000000 && addr < 0x40060000) || (addr >= 0x50000000 && addr < 0x50001000)
           || (addr >= 0x5002A000 && addr < 0x5002C000))
    return nrf_periph_read (n, addr, sz);
  else
    {
      n->bus_errors++;
      if (n->bus_errors < 50)
        sim_log (n->sd, "NRF: bus error read %08x (pc %08x)", addr, n->cpu.r[15]);
      *fault = 1;
      return 0;
    }
  if ((addr & (sz - 1)) || addr + sz > ((addr < NRF_FLASH_SIZE) ? NRF_FLASH_SIZE : 0x20000000 + NRF_RAM_SIZE))
    {
      /* unaligned: byte assemble */
      v = 0;
      for (int i = 0; i < sz; i++)
        v |= (uint32_t)nrf_read (ctx, addr + i, 1, fault) << (8 * i);
      return v;
    }
  switch (sz)
    {
    case 1: return p[0];
    case 2: return p[0] | (p[1] << 8);
    default: return p[0] | (p[1] << 8) | (p[2] << 16) | ((uint32_t)p[3] << 24);
    }
}

static void
nrf_write (void *ctx, uint32_t addr, uint32_t val, int sz, int *fault)
{
  struct nrf *n = ctx;
  uint8_t *p = NULL;
  if (addr < NRF_FLASH_SIZE)
    {
      if (n->nvmc_wen != 1)
        {
          sim_log (n->sd, "NRF: flash write %08x without WEN (pc %08x)", addr, n->cpu.r[15]);
          return;
        }
      if (addr & (sz - 1))
        {
          for (int i = 0; i < sz; i++)
            nrf_write (ctx, addr + i, (val >> (8 * i)) & 0xff, 1, fault);
          return;
        }
      /* programming can only clear bits */
      for (int i = 0; i < sz; i++)
        n->flash[addr + i] &= (val >> (8 * i)) & 0xff;
      flash_stored (n, addr, sz);
      return;
    }
  else if (addr >= 0x20000000 && addr < 0x20000000 + NRF_RAM_SIZE)
    {
      p = n->ram + (addr - 0x20000000);
      if (n->nwatch)
        {
          int i;
          for (i = 0; i < n->nwatch; i++)
            if ((addr & ~3u) == (n->watch[i] & ~3u))
              sim_log (n->sd, "NRF watch %08x <- %0*x (sz %d, pc %08x %s)", addr, sz * 2, val & (sz == 4 ? 0xffffffffu : sz == 2 ? 0xffff : 0xff), sz, n->cpu.r[15], nrf_sym (n, n->cpu.r[15]));
        }
    }
  else if (addr >= 0x10001000 && addr < 0x10002000)
    {
      if (n->nvmc_wen == 1)
        {
          n->uicr[(addr & 0xfff) >> 2] &= val;
          n->cpu.cycles += NVMC_WRITE_CYCLES;
        }
      return;
    }
  else if (addr >= 0xE000E000 && addr < 0xE000F000)
    {
      if (n->trace_mmr)
        sim_log (n->sd, "NRF W SCS+%03x <- %08x sz%d (pc %08x)", addr & 0xfff, val, sz, n->cpu.r[15]);
      if (sz != 4)
        {
          /* byte/halfword writes (NVIC_SetPriority) become word RMW */
          uint32_t w = arm_scs_read (&n->cpu, addr & 0xffc, 4), shift = (addr & 3) * 8;
          uint32_t mask = (sz == 2 ? 0xffffu : 0xffu) << shift;
          w = (w & ~mask) | ((val << shift) & mask);
          arm_scs_write (&n->cpu, addr & 0xffc, w, 4);
          return;
        }
      arm_scs_write (&n->cpu, addr & 0xfff, val, sz);
      return;
    }
  else if ((addr >= 0x40000000 && addr < 0x40060000) || (addr >= 0x50000000 && addr < 0x50001000)
           || (addr >= 0x5002A000 && addr < 0x5002C000))
    {
      nrf_periph_write (n, addr, val, sz);
      return;
    }
  else
    {
      n->bus_errors++;
      if (n->bus_errors < 50)
        sim_log (n->sd, "NRF: bus error write %08x = %08x (pc %08x)", addr, val, n->cpu.r[15]);
      *fault = 1;
      return;
    }
  if (addr & (sz - 1))
    {
      for (int i = 0; i < sz; i++)
        nrf_write (ctx, addr + i, (val >> (8 * i)) & 0xff, 1, fault);
      return;
    }
  switch (sz)
    {
    case 1: p[0] = val; break;
    case 2: p[0] = val; p[1] = val >> 8; break;
    default: p[0] = val; p[1] = val >> 8; p[2] = val >> 16; p[3] = val >> 24; break;
    }
}

static uint16_t
nrf_fetch16 (void *ctx, uint32_t addr, int *fault)
{
  struct nrf *n = ctx;
  if (addr < NRF_FLASH_SIZE)
    return n->flash[addr] | (n->flash[addr + 1] << 8);
  if (addr >= 0x20000000 && addr < 0x20000000 + NRF_RAM_SIZE)
    return n->ram[addr - 0x20000000] | (n->ram[addr - 0x20000000 + 1] << 8);
  sim_log (n->sd, "NRF: fetch from unmapped %08x", addr);
  *fault = 1;
  return 0;
}

/* ---------------- symbols ---------------- */

static const char *
nrf_sym (void *ctx, uint32_t addr)
{
  struct nrf *n = ctx;
  static char buf[2][256];
  static int which;
  char *b = buf[which++ & 1];
  const char *s;
  symtab_select_nrf (n->sd, 1);
  s = sym_str (n->sd, addr);
  symtab_select_nrf (n->sd, 0);
  snprintf (b, 256, "%s", s);
  return b;
}

/* ---------------- peripheral framework ---------------- */

static nperiph_t *
periph_new (struct nrf *n, const char *name, uint32_t base, int irq)
{
  nperiph_t *p = calloc (1, sizeof *p);
  p->name = name;
  p->base = base;
  p->irq = irq;
  p->n = n;
  if (base >= 0x40000000 && base < 0x40060000)
    n->periph[(base - 0x40000000) >> 12] = p;
  return p;
}

static void
periph_update_irq (nperiph_t *p)
{
  uint32_t inten = p->regs[0x300 / 4];
  int level = 0, i;
  if (p->irq < 0)
    return;
  for (i = 0; i < 32; i++)
    if ((inten & (1u << i)) && p->regs[(0x100 + i * 4) / 4])
      level = 1;
  if (p->n->trace_irq)
    sim_log (p->n->sd, "NRF %s: IRQ %d level %d (nvic en %d prio %d, pending %d, primask %u basepri %u ipsr %u)", p->name, p->irq, level,
             (int)(p->n->cpu.enabled >> (16 + p->irq) & 1), p->n->cpu.prio[16 + p->irq],
             (int)(p->n->cpu.pending >> (16 + p->irq) & 1),
             p->n->cpu.primask, p->n->cpu.basepri, p->n->cpu.xpsr & 0x1ff);
  arm_irq_set (&p->n->cpu, p->irq, level);
}

static void ppi_event (struct nrf *n, uint32_t ev_addr);

/* Raise EVENTS_<x> (offset 0x100..0x17c), update IRQ, run PPI.  */
void
nrf_event (nperiph_t *p, uint32_t ev_off)
{
  struct nrf *n = p->n;
  p->regs[ev_off / 4] = 1;
  if (n->trace_irq)
    sim_log (n->sd, "NRF %s: event %03x%s", p->name, ev_off, (p->regs[0x300 / 4] & (1u << ((ev_off - 0x100) / 4))) ? " (int)" : "");
  periph_update_irq (p);
  ppi_event (n, p->base + ev_off);
}

static void
nrf_task (nperiph_t *p, uint32_t off)
{
  if (p->task)
    p->task (p, off);
}

static uint32_t
nrf_periph_read (struct nrf *n, uint32_t addr, int sz)
{
  nperiph_t *p = NULL;
  uint32_t off, v;
  /* P0 registers live at 0x50000500.., P1 at 0x50000300 + 0x500.. */
  if (addr >= 0x50000500 && addr < 0x50000800) p = n->gpio0, off = addr - 0x50000000;
  else if (addr >= 0x50000800 && addr < 0x50000B00) p = n->gpio1, off = addr - 0x50000300;
  else if (addr >= 0x40000000 && addr < 0x40060000) p = n->periph[(addr - 0x40000000) >> 12], off = addr & 0xfff;
  if (!p)
    {
      n->bus_errors++;
      if (n->bus_errors < 100)
        sim_log (n->sd, "NRF: read of unmodelled peripheral %08x (pc %08x)", addr, n->cpu.r[15]);
      return 0;
    }
  v = p->regs[off / 4];
  if ((off & ~3u) == 0x304 || (off & ~3u) == 0x308)
    v = p->regs[0x300 / 4];          /* INTENSET/INTENCLR read back INTEN */
  if (p->read)
    v = p->read (p, off & ~3u, v);
  if (sz == 2) v = (v >> ((off & 2) * 8)) & 0xffff;
  else if (sz == 1) v = (v >> ((off & 3) * 8)) & 0xff;
  if (n->trace_mmr)
    sim_log (n->sd, "NRF R %s+%03x -> %08x (pc %08x)", p->name, off, v, n->cpu.r[15]);
  return v;
}

static void
nrf_periph_write (struct nrf *n, uint32_t addr, uint32_t val, int sz)
{
  nperiph_t *p = NULL;
  uint32_t off;
  /* P0 registers live at 0x50000500.., P1 at 0x50000300 + 0x500.. */
  if (addr >= 0x50000500 && addr < 0x50000800) p = n->gpio0, off = addr - 0x50000000;
  else if (addr >= 0x50000800 && addr < 0x50000B00) p = n->gpio1, off = addr - 0x50000300;
  else if (addr >= 0x40000000 && addr < 0x40060000) p = n->periph[(addr - 0x40000000) >> 12], off = addr & 0xfff;
  if (!p)
    {
      n->bus_errors++;
      if (n->bus_errors < 100)
        sim_log (n->sd, "NRF: write to unmodelled peripheral %08x = %08x (pc %08x)", addr, val, n->cpu.r[15]);
      return;
    }
  if (sz != 4)
    {
      uint32_t word = p->regs[off / 4], shift = (off & 3) * 8, mask = (sz == 2 ? 0xffffu : 0xffu) << shift;
      val = (word & ~mask) | ((val << shift) & mask);
    }
  off &= ~3u;
  if (n->trace_mmr)
    sim_log (n->sd, "NRF W %s+%03x <- %08x (pc %08x)", p->name, off, val, n->cpu.r[15]);
  if (off < 0x100)
    {
      if (val & 1)
        nrf_task (p, off);
      return;
    }
  if (off >= 0x100 && off < 0x200)
    {
      /* EVENTS: writing 0 clears */
      p->regs[off / 4] = val & 1;
      periph_update_irq (p);
      return;
    }
  if (off == 0x304) { p->regs[0x300 / 4] |= val; periph_update_irq (p); return; }
  if (off == 0x308) { p->regs[0x300 / 4] &= ~val; periph_update_irq (p); return; }
  if (p == n->radio && off == 0x550)
    return;                     /* STATE can only be read, and the radio goes by it */
  p->regs[off / 4] = val;
  if (off == 0x300)
    periph_update_irq (p);
  if (p->write)
    p->write (p, off, val);
}

/* ---------------- PPI ---------------- */

/* The channels 20 to 31 have their ends fixed (product specification, PPI,
   "Pre-programmed channels").  */
static const struct { uint32_t event, task; } ppi_fixed[12] = {
  { 0x40008140, 0x40001000 },           /* TIMER0 COMPARE[0] -> RADIO TXEN */
  { 0x40008140, 0x40001004 },           /* TIMER0 COMPARE[0] -> RADIO RXEN */
  { 0x40008144, 0x40001010 },           /* TIMER0 COMPARE[1] -> RADIO DISABLE */
  { 0x40001128, 0x4000f000 },           /* RADIO BCMATCH -> AAR START */
  { 0x40001100, 0x4000f000 },           /* RADIO READY -> CCM KSGEN */
  { 0x40001104, 0x4000f004 },           /* RADIO ADDRESS -> CCM CRYPT */
  { 0x40001104, 0x40008044 },           /* RADIO ADDRESS -> TIMER0 CAPTURE[1] */
  { 0x4000110c, 0x40008048 },           /* RADIO END -> TIMER0 CAPTURE[2] */
  { 0x4000b140, 0x40001000 },           /* RTC0 COMPARE[0] -> RADIO TXEN */
  { 0x4000b140, 0x40001004 },           /* RTC0 COMPARE[0] -> RADIO RXEN */
  { 0x4000b140, 0x4000800c },           /* RTC0 COMPARE[0] -> TIMER0 CLEAR */
  { 0x4000b140, 0x40008000 },           /* RTC0 COMPARE[0] -> TIMER0 START */
};

/* The enabled channels that this event is connected to.  */
static uint32_t
ppi_channels (nperiph_t *ppi, uint32_t ev_addr)
{
  uint32_t mask = 0;
  int ch;
  for (ch = 0; ch < 32; ch++)
    if ((ch < 20 ? ppi->regs[(0x510 + ch * 8) / 4] : ppi_fixed[ch - 20].event) == ev_addr)
      mask |= 1u << ch;
  return mask & ppi->regs[0x500 / 4];
}

/* A task may raise its event at once, and that one lead on to another task.  A
   chain that never ends, as from an event to its own task, runs beside the
   program for ever on the chip.  Here it is cut after so many events: the next
   channels that it takes are switched off.  */
#define PPI_CHAIN 256

static void
ppi_event (struct nrf *n, uint32_t ev_addr)
{
  nperiph_t *ppi = n->ppi;
  uint32_t mask = ppi_channels (ppi, ev_addr);
  const int first = !n->ppi_chain;
  int i;
  if (!mask)
    return;
  if (n->ppi_chain >= PPI_CHAIN)
    {
      if (n->ppi_chain++ == PPI_CHAIN)
        {
          sim_log (n->sd, "NRF PPI: a chain without an end, cut at event %08x (channels %08x)", ev_addr, mask);
          ppi->regs[0x500 / 4] &= ~mask;
        }
      return;
    }
  n->ppi_chain++;
  for (i = 0; i < 32; i++)
    {
      const int ch = (i + 20) % 32;             /* the fixed ones first */
      uint32_t tep;
      if (!(mask & (1u << ch)))
        continue;
      tep = ch < 20 ? ppi->regs[(0x514 + ch * 8) / 4] : ppi_fixed[ch - 20].task;
      if (tep)
        nrf_periph_write (n, tep, 1, 4);
      tep = ppi->regs[(0x910 + ch * 4) / 4];    /* FORK.TEP */
      if (tep)
        nrf_periph_write (n, tep, 1, 4);
    }
  if (first)
    n->ppi_chain = 0;
}

static void
ppi_write (nperiph_t *p, uint32_t off, uint32_t val)
{
  if (off == 0x504) { p->regs[0x500 / 4] |= val; p->regs[0x504 / 4] = p->regs[0x500 / 4]; }
  else if (off == 0x508) { p->regs[0x500 / 4] &= ~val; p->regs[0x508 / 4] = p->regs[0x500 / 4]; }
}

static uint32_t
ppi_read (nperiph_t *p, uint32_t off, uint32_t v)
{
  if (off == 0x504 || off == 0x508)
    return p->regs[0x500 / 4];
  return v;
}

static void
ppi_task (nperiph_t *p, uint32_t off)
{
  /* TASKS_CHG[n].EN / DIS */
  int grp = off / 8;
  uint32_t chg = p->regs[(0x800 + grp * 4) / 4];
  if (off & 4)
    p->regs[0x500 / 4] &= ~chg;
  else
    p->regs[0x500 / 4] |= chg;
}

/* ---------------- CLOCK / POWER (0x40000000) ---------------- */

static void
clock_task (nperiph_t *p, uint32_t off)
{
  switch (off)
    {
    case 0x000: p->regs[0x40c / 4] = 0x10001; nrf_event (p, 0x100); break;   /* HFCLKSTART */
    case 0x004: p->regs[0x40c / 4] = 0; break;
    case 0x008: p->regs[0x418 / 4] = 0x10000 | (p->regs[0x518 / 4] & 3); nrf_event (p, 0x104); break;  /* LFCLKSTART */
    case 0x00c: p->regs[0x418 / 4] = 0; break;
    case 0x010: nrf_event (p, 0x10c); break;   /* CAL -> DONE */
    case 0x014: break;
    case 0x018: nrf_event (p, 0x110); break;   /* CTTO */
    }
}

static void
power_write (nperiph_t *p, uint32_t off, uint32_t val)
{
  struct nrf *n = p->n;
  if (off == 0x500 && (val & 1))
    {
      sim_log (n->sd, "NRF: SYSTEMOFF (GPREGRET %02x)", p->regs[0x51c / 4]);
      ev_line (n->sd, "nordic off");
      n->halt = "system off";
      n->cpu.halted = 1;
      n->cpu.halt_reason = "SYSTEMOFF";
    }
  if (off == 0x400)
    p->regs[0x400 / 4] = n->reset_reason &= ~val;      /* RESETREAS W1C */
  if (off >= 0x900 && off < 0x990)                     /* RAM[n].POWER, POWERSET, POWERCLR */
    {
      uint32_t *power = &p->regs[(off & ~0xfu) / 4];
      if ((off & 0xf) == 4) *power |= val;
      if ((off & 0xf) == 8) *power &= ~val;
    }
}

static uint32_t
power_read (nperiph_t *p, uint32_t off, uint32_t v)
{
  return off == 0x438 ? (p->n->supply ? 3 : 0) : v;    /* USBREGSTATUS */
}

/* ---------------- GPIO ---------------- */

static uint32_t
gpio_read (nperiph_t *p, uint32_t off, uint32_t v)
{
  struct nrf *n = p->n;
  int port = p == n->gpio1;
  if (off == 0x510)
    {
      /* IN: outputs read back where DIR is output and buffer connected; inputs from the pin model */
      uint32_t dir = p->regs[0x514 / 4], out = p->regs[0x504 / 4];
      return (out & dir) | (n->gpio_in[port] & ~dir);
    }
  if (off == 0x508 || off == 0x50c) return p->regs[0x504 / 4];
  if (off == 0x518 || off == 0x51c) return p->regs[0x514 / 4];
  return v;
}

static void gpiote_pin_changed (struct nrf *n, int port, uint32_t changed);

/* RESETREAS */
enum { RESET_PIN = 1u << 0, RESET_DOG = 1u << 1, RESET_SOFT = 1u << 2, RESET_LOCKUP = 1u << 3,
       RESET_OFF = 1u << 16, RESET_VBUS = 1u << 20 };

static void nrf_restart (struct nrf *n, uint32_t reason, const char *why);

static int
is_off (struct nrf *n)
{
  return n->cpu.halted && n->halt && !strcmp (n->halt, "system off");
}

/* P0.22 is the Blackfin's boot key.  */
static void
boot_key_show (struct nrf *n)
{
  static int last = -1;
  int level = (n->gpio0->regs[0x504 / 4] & n->gpio0->regs[0x514 / 4]) >> 22 & 1;
  if (level == last)
    return;
  last = level;
  if (n->p022_changed)
    n->p022_changed (n->sd, level);
}

/* The outputs that changed, for the event log.  */
static void
gpio_show (struct nrf *n, int port, uint32_t drive, uint32_t level)
{
  uint32_t changed = (drive ^ n->drive_shown[port]) | (drive & (level ^ n->level_shown[port]));
  int i;
  n->drive_shown[port] = drive;
  n->level_shown[port] = level;
  if (!changed || !n->sd->ev_nordic)
    return;
  for (i = 0; i < 32; i++)
    if (changed & (1u << i))
      ev_line (n->sd, "nordic pin P%d.%02d %s", port, i, !(drive & (1u << i)) ? "in" : (level & (1u << i)) ? "1" : "0");
}

/* DETECT: whether a pin has the level that its SENSE field waits for.  */
static int
gpio_detect (struct nrf *n)
{
  int port, i;
  for (port = 0; port < 2; port++)
    for (i = 0; i < 32; i++)
      {
        nperiph_t *p = port ? n->gpio1 : n->gpio0;
        uint32_t cnf = p->regs[(0x700 + i * 4) / 4];
        int sense = (cnf >> 16) & 3, high = (n->gpio_in[port] >> i) & 1;
        if ((sense == 2 && high) || (sense == 3 && !high))
          return 1;
      }
  return 0;
}

static void
gpio_write (nperiph_t *p, uint32_t off, uint32_t val)
{
  struct nrf *n = p->n;
  int port = p == n->gpio1;
  uint32_t *out = &p->regs[0x504 / 4], *dir = &p->regs[0x514 / 4];
  switch (off)
    {
    case 0x508: *out |= val; break;
    case 0x50c: *out &= ~val; break;
    case 0x518: *dir |= val; break;
    case 0x51c: *dir &= ~val; break;
    case 0x524: p->regs[0x520 / 4] &= ~val; break;    /* LATCH W1C */
    default:
      if (off >= 0x700 && off < 0x780)
        {
          int pin = (off - 0x700) / 4;
          if (val & 1) *dir |= 1u << pin; else *dir &= ~(1u << pin);
        }
      break;
    }
  gpio_show (n, port, *dir, *out);
  if (port == 0)
    boot_key_show (n);
  {
    uint32_t cur = (*out & *dir) | (n->gpio_in[port] & ~*dir);
    uint32_t changed = cur ^ n->gpio_out_prev[port];
    n->gpio_out_prev[port] = cur;
    if (changed)
      gpiote_pin_changed (n, port, changed);
  }
}

void
nrf_gpio_set_input (struct nrf *n, int port, int pin, int level)
{
  uint32_t before = n->gpio_in[port];
  if (level) n->gpio_in[port] |= 1u << pin; else n->gpio_in[port] &= ~(1u << pin);
  if (before != n->gpio_in[port])
    {
      nperiph_t *p = port ? n->gpio1 : n->gpio0;
      uint32_t cur = (p->regs[0x504 / 4] & p->regs[0x514 / 4]) | (n->gpio_in[port] & ~p->regs[0x514 / 4]);
      uint32_t changed = cur ^ n->gpio_out_prev[port];
      n->gpio_out_prev[port] = cur;
      /* DETECT / LATCH */
      {
        int i;
        for (i = 0; i < 32; i++)
          if (changed & (1u << i))
            {
              uint32_t cnf = p->regs[(0x700 + i * 4) / 4];
              int sense = (cnf >> 16) & 3;   /* 2 high, 3 low */
              int lv = (cur >> i) & 1;
              if ((sense == 2 && lv) || (sense == 3 && !lv))
                p->regs[0x520 / 4] |= 1u << i;
            }
      }
      gpiote_pin_changed (n, port, changed);
      if (is_off (n) && gpio_detect (n))
        nrf_restart (n, RESET_OFF, "wake-up by a pin");
    }
}

/* ---------------- GPIOTE ---------------- */

static void
gpiote_pin_changed (struct nrf *n, int port, uint32_t changed)
{
  nperiph_t *g = n->gpiote;
  int ch;
  if (!g)
    return;
  for (ch = 0; ch < 8; ch++)
    {
      uint32_t cnf = g->regs[(0x510 + ch * 4) / 4];
      int mode = cnf & 3, pin = (cnf >> 8) & 0x1f, pport = (cnf >> 13) & 1, pol = (cnf >> 16) & 3;
      if (mode != 1 || pport != port || !(changed & (1u << pin)))
        continue;
      {
        nperiph_t *gp = port ? n->gpio1 : n->gpio0;
        uint32_t cur = (gp->regs[0x504 / 4] & gp->regs[0x514 / 4]) | (n->gpio_in[port] & ~gp->regs[0x514 / 4]);
        int lv = (cur >> pin) & 1;
        if (pol == 3 || (pol == 1 && lv) || (pol == 2 && !lv))
          nrf_event (g, 0x100 + ch * 4);
      }
    }
  /* PORT event from LATCH */
  {
    nperiph_t *gp = port ? n->gpio1 : n->gpio0;
    if (gp->regs[0x520 / 4])
      nrf_event (g, 0x17c);
  }
}

static void
gpiote_task (nperiph_t *p, uint32_t off)
{
  struct nrf *n = p->n;
  int ch = (off < 0x30 ? off : off < 0x60 ? off - 0x30 : off - 0x60) / 4;    /* OUT, SET, CLR */
  uint32_t cnf = p->regs[(0x510 + ch * 4) / 4];
  int pin = (cnf >> 8) & 0x1f, port = (cnf >> 13) & 1, pol = (cnf >> 16) & 3;
  nperiph_t *gp = port ? n->gpio1 : n->gpio0;
  uint32_t bit = 1u << pin;
  if ((cnf & 3) != 3)
    return;
  if (off < 0x20)         /* OUT[n]: toggle/set/clear per polarity */
    {
      if (pol == 1) gp->regs[0x504 / 4] |= bit;
      else if (pol == 2) gp->regs[0x504 / 4] &= ~bit;
      else gp->regs[0x504 / 4] ^= bit;
    }
  else if (off < 0x60) gp->regs[0x504 / 4] |= bit;    /* SET */
  else gp->regs[0x504 / 4] &= ~bit;                  /* CLR */
  gpio_write (gp, 0x504, gp->regs[0x504 / 4]);
}

/* A channel in task mode takes its pin over and gives it the level OUTINIT.  */
static void
gpiote_write (nperiph_t *p, uint32_t off, uint32_t cnf)
{
  if (off >= 0x510 && off < 0x530 && (cnf & 3) == 3)
    {
      nperiph_t *gp = cnf >> 13 & 1 ? p->n->gpio1 : p->n->gpio0;
      uint32_t bit = 1u << (cnf >> 8 & 0x1f);
      gp->regs[0x514 / 4] |= bit;
      gpio_write (gp, cnf >> 20 & 1 ? 0x508 : 0x50c, bit);
    }
}

/* ---------------- EasyDMA ---------------- */

/* EasyDMA reaches the RAM only.  */
int
dma_reaches (nperiph_t *p, uint32_t ptr, uint32_t len)
{
  const uint32_t at = ptr - 0x20000000;
  if (!len || (at < NRF_RAM_SIZE && len <= NRF_RAM_SIZE - at))
    return 1;
  p->n->bus_errors++;
  sim_log (p->n->sd, "NRF BUS ERROR: %s moves %u bytes at %08x, which is no RAM", p->name, len, ptr);
  return 0;
}

/* A task of a peripheral that its ENABLE register keeps off does nothing.  */
int
is_enabled (nperiph_t *p, uint32_t value)
{
  if (p->regs[0x500 / 4] == value)
    return 1;
  sim_log (p->n->sd, "NRF %s: a task while ENABLE is %u (pc %08x)", p->name, p->regs[0x500 / 4], p->n->cpu.r[15]);
  return 0;
}

/* ---------------- UARTE0 ---------------- */

struct uarte
{
  ev_t tx_ev, rx_ev;
  int tx_active, rx_active;
  uint32_t tx_pos, rx_pos;
  uint8_t rxq[1024];
  int rxh, rxt, rxn;
};

static uint64_t
uarte_byte_cycles (nperiph_t *p)
{
  uint32_t br = p->regs[0x524 / 4];
  uint64_t baud = br == 0x10000000 ? 1000000 : br == 0x01D7E000 ? 115200 : br ? (uint64_t)br / 268 : 1000000;
  return CCLK_HZ * 10 / (baud ? baud : 1);
}

static void
uarte_tx_step (bfsim_t *sd, void *arg)
{
  nperiph_t *p = arg;
  struct uarte *u = p->priv;
  struct nrf *n = p->n;
  uint32_t ptr = p->regs[0x544 / 4], max = p->regs[0x548 / 4];
  if (!u->tx_active)
    return;
  if (u->tx_pos < max)
    {
      int f = 0;
      uint8_t b = nrf_read (n, ptr + u->tx_pos, 1, &f);
      u->tx_pos++;
      if (n->trace_uart)
        sim_log (sd, "NRF UARTE0 TX %02x", b);
      if (n->uart_tx)
        n->uart_tx (sd, b);
      nrf_event (p, 0x11c);   /* TXDRDY */
      sched_in (sd, &u->tx_ev, uarte_byte_cycles (p));
      return;
    }
  p->regs[0x54c / 4] = u->tx_pos;   /* TXD.AMOUNT */
  u->tx_active = 0;
  nrf_event (p, 0x120);   /* ENDTX */
  nrf_event (p, 0x158);   /* TXSTOPPED */
}

static void
uarte_rx_deliver (nperiph_t *p)
{
  struct uarte *u = p->priv;
  struct nrf *n = p->n;
  uint32_t ptr = p->regs[0x534 / 4], max = p->regs[0x538 / 4];
  while (u->rx_active && u->rxn && u->rx_pos < max)
    {
      int f = 0;
      uint8_t b = u->rxq[u->rxh];
      u->rxh = (u->rxh + 1) % sizeof u->rxq;
      u->rxn--;
      nrf_write (n, ptr + u->rx_pos, b, 1, &f);
      u->rx_pos++;
      p->regs[0x53c / 4] = u->rx_pos;
      nrf_event (p, 0x108);   /* RXDRDY */
      if (u->rx_pos >= max)
        {
          nrf_event (p, 0x110);   /* ENDRX */
          u->rx_active = 0;
          if (p->regs[0x200 / 4] & (1u << 5))   /* ENDRX_STARTRX */
            {
              u->rx_active = 1;
              u->rx_pos = 0;
              nrf_event (p, 0x14c);
            }
        }
    }
}

/* Byte arriving from the Blackfin.  */
void
nrf_uarte_rx_byte (struct nrf *n, uint8_t b)
{
  nperiph_t *p = n->uarte0;
  struct uarte *u = p->priv;
  if (n->trace_uart)
    sim_log (n->sd, "NRF UARTE0 RX %02x", b);
  if (u->rxn < (int)sizeof u->rxq)
    {
      u->rxq[u->rxt] = b;
      u->rxt = (u->rxt + 1) % sizeof u->rxq;
      u->rxn++;
    }
  uarte_rx_deliver (p);
}

static void
uarte_task (nperiph_t *p, uint32_t off)
{
  struct uarte *u = p->priv;
  if (!is_enabled (p, 8))
    return;
  switch (off)
    {
    case 0x000:   /* STARTRX */
      if (!dma_reaches (p, p->regs[0x534 / 4], p->regs[0x538 / 4]))
        break;
      u->rx_active = 1; u->rx_pos = 0;
      nrf_event (p, 0x14c);
      uarte_rx_deliver (p);
      break;
    case 0x004:   /* STOPRX */
      if (u->rx_active)
        {
          u->rx_active = 0;
          p->regs[0x53c / 4] = u->rx_pos;
          nrf_event (p, 0x110);
          nrf_event (p, 0x144);   /* RXTO */
        }
      break;
    case 0x008:   /* STARTTX */
      if (!dma_reaches (p, p->regs[0x544 / 4], p->regs[0x548 / 4]))
        break;
      u->tx_active = 1; u->tx_pos = 0;
      nrf_event (p, 0x150);
      if (!u->tx_ev.armed)
        sched_in (p->n->sd, &u->tx_ev, 1);
      break;
    case 0x00c:   /* STOPTX */
      if (u->tx_active)
        {
          u->tx_active = 0;
          p->regs[0x54c / 4] = u->tx_pos;
          nrf_event (p, 0x120);
        }
      nrf_event (p, 0x158);
      break;
    case 0x02c:   /* FLUSHRX */
      p->regs[0x53c / 4] = u->rx_pos;
      nrf_event (p, 0x110);
      break;
    }
}

/* Switched off without STOPRX and STOPTX: neither direction goes on, and what
   comes in waits for the next STARTRX behind the flow control.  */
static void
uarte_write (nperiph_t *p, uint32_t off, uint32_t val)
{
  struct uarte *u = p->priv;
  if (off == 0x500 && val != 8)
    u->rx_active = u->tx_active = 0;
}

/* ---------------- I2C devices (board) ---------------- */

typedef struct ni2c_dev
{
  const char *name;
  int addr;
  int addr_bytes;
  uint32_t nregs;
  uint8_t *regs;
  uint32_t cur;
  int phase;
  int wide16;             /* 16-bit registers: two data bytes per register (MAX17xxx gauge) */
  int dpos;
  uint8_t (*read_hook) (struct ni2c_dev *d, uint32_t reg, uint8_t stored);
  void (*write_hook) (struct ni2c_dev *d, uint32_t reg, uint8_t val);
  struct nrf *n;
} ni2c_dev_t;

static ni2c_dev_t *
ni2c_new (struct nrf *n, const char *name, int addr, int addr_bytes, uint32_t nregs)
{
  ni2c_dev_t *d = calloc (1, sizeof *d);
  d->name = name; d->addr = addr; d->addr_bytes = addr_bytes; d->nregs = nregs;
  d->regs = calloc (nregs, 1);
  d->n = n;
  if (n->ni2c < 16)
    n->i2c[n->ni2c++] = d;
  return d;
}

static ni2c_dev_t *
ni2c_find (struct nrf *n, int addr)
{
  int i;
  for (i = 0; i < n->ni2c; i++)
    if (n->i2c[i]->addr == addr)
      return n->i2c[i];
  return NULL;
}

/* MAX77818 fuel gauge: 16-bit registers, little endian on the wire.  */
static uint8_t
fg_read (ni2c_dev_t *d, uint32_t reg, uint8_t stored)
{
  /* The words of the cell model read as zero while they are locked.  */
  int locked = d->regs[0x62 * 2] != 0x59 || d->regs[0x63 * 2] != 0xc4;
  return reg >= 0x80 && reg < 0xb0 && locked ? 0 : stored;
}

static void
ni2c_set16 (ni2c_dev_t *d, int reg, uint16_t v)
{
  d->regs[reg * 2] = v & 0xff;
  d->regs[reg * 2 + 1] = v >> 8;
}

/* PCAL6524-style expander: registers 0-2 read the level of the inputs
   (high: pulled up) XOR the polarity registers 8-10.  Its interrupt line,
   P0.25, is low while an input that the mask (0x54) lets through differs
   from what was read last.  */
static uint8_t expander_seen[3] = { 0xff, 0xff, 0xff };

static void
expander_irq (struct nrf *n)
{
  ni2c_dev_t *d = ni2c_find (n, 0x23);
  int i, on = 0;
  for (i = 0; i < 3; i++)
    on |= (d->regs[i] ^ expander_seen[i]) & ~d->regs[0x54 + i];
  nrf_gpio_set_input (n, 0, 25, !on);
}

static uint8_t
expander_read (ni2c_dev_t *d, uint32_t reg, uint8_t stored)
{
  if (reg <= 2)
    {
      expander_seen[reg] = d->regs[reg];
      expander_irq (d->n);
      return d->regs[reg] ^ d->regs[0x08 + reg];
    }
  return stored;
}

static void
expander_input (struct nrf *n, int port, int bit, int level)
{
  ni2c_dev_t *d = ni2c_find (n, 0x23);
  if (level)
    d->regs[port] |= 1 << bit;
  else
    d->regs[port] &= ~(1 << bit);
  expander_irq (n);
}

/* Which input of the expander: port * 8 + bit.  All are low when pressed or
   plugged in.  */
static const uint8_t button_input[12] = { 0, 1, 2, 6, 4, 3, 21, 7, 8, 5, 17, 19 };
static const uint8_t jack_input[7] = { 10, 11, 12, 13, 14, 15, 18 };

void
nrf_input_button (struct nrf *n, int index, int down)
{
  expander_input (n, button_input[index] / 8, button_input[index] % 8, !down);
}

void
nrf_input_jack (struct nrf *n, int index, int in)
{
  expander_input (n, jack_input[index] / 8, jack_input[index] % 8, !in);
}

/* Which knob or fader (order of message 0x5a) each input of the three
   multiplexers sees, and the range of the converter: full scale is 0.  */
static const uint8_t adc_knob[24] = {
  19, 16, 21, 22, 20, 17, 18, 23, 1, 12, 6, 13, 0, 8, 7, 2, 5, 14, 3, 15, 4, 11, 9, 10
};

void
nrf_input_knob (struct nrf *n, int index, int value)
{
  enum { LOW = 0xa0, CENTRE = 0x7e8, HIGH = 0xf30 };
  int i;
  for (i = 0; i < 24; i++)
    if (adc_knob[i] == index)
      n->adc[i] = value < 128 ? HIGH - (value * (HIGH - CENTRE) + 64) / 128
                              : CENTRE - ((value - 128) * (CENTRE - LOW) + 63) / 127;
}

void
nrf_input_angle (struct nrf *n, int counts)
{
  n->angle = (512 - counts) & 0x3ff;
}

void
nrf_input_battery (struct nrf *n, int percent, int temp, int milliamp, int millivolt)
{
  ni2c_dev_t *d = ni2c_find (n, 0x36);
  int volt = (int)(millivolt * 1000.0 / 78.125), amp = (int)(milliamp / 0.15625);
  ni2c_set16 (d, 0x06, percent << 8);
  ni2c_set16 (d, 0x0e, percent << 8);
  ni2c_set16 (d, 0x08, temp << 8);
  ni2c_set16 (d, 0x16, temp << 8);
  ni2c_set16 (d, 0x09, volt);
  ni2c_set16 (d, 0x19, volt);
  ni2c_set16 (d, 0x0a, amp);
  ni2c_set16 (d, 0x0b, amp);
}

static void
supply_pins (struct nrf *n)
{
  int supply = n->bare_supply || n->socket_supply;
  if (supply != n->supply)
    nrf_event (n->clock, supply ? 0x11c : 0x120);      /* USBDETECTED, USBREMOVED */
  int came = supply && !n->supply;
  n->supply = supply;
  nrf_gpio_set_input (n, 0, 26, !supply);
  nrf_gpio_set_input (n, 1, 13, !n->power_switch);
  if (came && is_off (n))
    nrf_restart (n, RESET_VBUS, "wake-up by the supply");
}

/* A supply that nobody at the CC pins speaks for.  */
void
nrf_input_supply (struct nrf *n, int supply, int power_switch)
{
  n->bare_supply = supply;
  n->power_switch = power_switch;
  supply_pins (n);
}

/* The socket's 5 V: of who is plugged in, or the unit's own.  */
void
nrf_input_socket (struct nrf *n, int there)
{
  n->socket_supply = there;
  supply_pins (n);
}

/* The charger's settings, register 0xB7: 5 V for the socket.  */
static void
charger_write (ni2c_dev_t *d, uint32_t reg, uint8_t val)
{
  (void)d;
  if (reg == 0xb7)
    usb_c_boost ((val & 0x0f) == 0x0a);
}

/* The FIFO's address stays.  */
static uint8_t
port_read (ni2c_dev_t *d, uint32_t reg, uint8_t stored)
{
  (void)stored;
  if (reg == 0x43)
    d->cur--;
  return usb_c_read (reg);
}

static void
port_write (ni2c_dev_t *d, uint32_t reg, uint8_t val)
{
  if (reg == 0x43)
    d->cur--;
  usb_c_write (reg, val);
}

static void
pmic_write (ni2c_dev_t *d, uint32_t reg, uint8_t val)
{
  struct nrf *n = d->n;
  int on = n->rails_on;
  if (reg == 0x36 && (val & 2))
    on = 0;
  if (reg == 0x30 && (val & 8))
    on = 1;
  if (reg == 0x30 && !(val & 8))
    on = 0;
  if (on != n->rails_on)
    {
      n->rails_on = on;
      sim_log (n->sd, "NRF PMIC: Blackfin rails %s (reg %02x = %02x)", on ? "ON" : "OFF", reg, val);
      if (n->rails_changed)
        n->rails_changed (n->sd, on);
    }
}

/* ---------------- TWIM0 ---------------- */

struct twim
{
  ev_t ev;
  int busy, dir;        /* dir 1 = rx */
  uint32_t pos;
  ni2c_dev_t *dev;
};

static void twim_step (bfsim_t *sd, void *arg);

/* The transaction so far, for the event log: "nordic i2c 23 w 02 r ff", with
   ! where nobody answered.  */
static void
i2c_show (struct nrf *n, const char *fmt, int v)
{
  size_t len = strlen (n->i2c_line);
  if (n->sd->ev_nordic && len + 8 < sizeof n->i2c_line)
    snprintf (n->i2c_line + len, sizeof n->i2c_line - len, fmt, v);
}

static void
i2c_show_end (struct nrf *n)
{
  if (n->i2c_line[0])
    ev_line (n->sd, "nordic i2c%s", n->i2c_line);
  n->i2c_line[0] = 0;
}

/* The stop condition is on the bus.  */
static void
twim_stopped (nperiph_t *p)
{
  i2c_show_end (p->n);
  nrf_event (p, 0x104);
}

static void
twim_start (nperiph_t *p, int rx)
{
  struct twim *t = p->priv;
  struct nrf *n = p->n;
  int addr = p->regs[0x588 / 4] & 0x7f;
  if (!dma_reaches (p, p->regs[(rx ? 0x534 : 0x544) / 4], p->regs[(rx ? 0x538 : 0x548) / 4]))
    return;
  if (!n->i2c_line[0])
    i2c_show (n, " %02x", addr);
  i2c_show (n, rx ? " r" : " w", 0);
  t->dev = ni2c_find (n, addr);
  t->busy = 1;
  t->dir = rx;
  t->pos = 0;
  nrf_event (p, rx ? 0x14c : 0x150);
  if (n->trace_i2c)
    sim_log (n->sd, "NRF TWIM0: %s addr %02x maxcnt %u%s", rx ? "read" : "write", addr,
             p->regs[(rx ? 0x538 : 0x548) / 4], t->dev ? "" : " (no device)");
  if (!t->dev)
    {
      p->regs[0x4c4 / 4] |= 2;     /* ANACK */
      t->busy = 0;
      i2c_show (n, "!", 0);
      nrf_event (p, 0x124);        /* the stop condition is the firmware's to ask for */
      return;
    }
  if (!rx)
    t->dev->phase = 0;
  t->dev->dpos = 0;
  sched_in (n->sd, &t->ev, US (25));
}

static void
twim_step (bfsim_t *sd, void *arg)
{
  nperiph_t *p = arg;
  struct twim *t = p->priv;
  struct nrf *n = p->n;
  ni2c_dev_t *d = t->dev;
  if (!t->busy || !d)
    return;
  if (t->dir == 0)
    {
      uint32_t ptr = p->regs[0x544 / 4], max = p->regs[0x548 / 4];
      if (t->pos < max)
        {
          int f = 0;
          uint8_t b = nrf_read (n, ptr + t->pos, 1, &f);
          i2c_show (n, " %02x", b);
          t->pos++;
          if (d->phase < d->addr_bytes)
            {
              d->cur = (d->cur << 8) | b;
              if (++d->phase == d->addr_bytes)
                d->cur &= (d->addr_bytes == 1 ? 0xff : 0xffff);
            }
          else if (d->wide16)
            {
              uint32_t idx = d->cur * 2 + (d->dpos & 1);
              if (n->trace_i2c)
                sim_log (sd, "NRF I2C %s: reg[%02x].%c <= %02x", d->name, d->cur, (d->dpos & 1) ? 'h' : 'l', b);
              if (idx < d->nregs) d->regs[idx] = b;
              if (d->write_hook) d->write_hook (d, d->cur, b);
              if (d->dpos & 1) d->cur = (d->cur + 1) & 0xff;
              d->dpos++;
            }
          else
            {
              if (n->trace_i2c)
                sim_log (sd, "NRF I2C %s: reg[%02x] <= %02x", d->name, d->cur, b);
              if (d->write_hook) d->write_hook (d, d->cur, b);
              if (d->cur < d->nregs) d->regs[d->cur] = b;
              d->cur = (d->cur + 1) & (d->addr_bytes == 1 ? 0xff : 0xffff);
            }
          p->regs[0x54c / 4] = t->pos;
          sched_in (sd, &t->ev, US (25));
          return;
        }
      /* LASTTX */
      t->busy = 0;
      nrf_event (p, 0x160);
      {
        uint32_t shorts = p->regs[0x200 / 4];
        if (shorts & (1u << 7))        /* LASTTX_STARTRX */
          twim_start (p, 1);
        else if (shorts & (1u << 9))   /* LASTTX_STOP */
          twim_stopped (p);
        else if (shorts & (1u << 8))   /* LASTTX_SUSPEND */
          nrf_event (p, 0x148);
      }
    }
  else
    {
      uint32_t ptr = p->regs[0x534 / 4], max = p->regs[0x538 / 4];
      if (t->pos < max)
        {
          int f = 0;
          uint8_t v;
          if (d->wide16)
            {
              uint32_t idx = d->cur * 2 + (d->dpos & 1);
              v = idx < d->nregs ? d->regs[idx] : 0xff;
              if (d->read_hook) v = d->read_hook (d, d->cur, v);
              if (n->trace_i2c)
                sim_log (sd, "NRF I2C %s: reg[%02x].%c => %02x", d->name, d->cur, (d->dpos & 1) ? 'h' : 'l', v);
              if (d->dpos & 1) d->cur = (d->cur + 1) & 0xff;
              d->dpos++;
            }
          else
            {
              v = d->cur < d->nregs ? d->regs[d->cur] : 0xff;
              if (d->read_hook) v = d->read_hook (d, d->cur, v);
              if (n->trace_i2c)
                sim_log (sd, "NRF I2C %s: reg[%02x] => %02x", d->name, d->cur, v);
              d->cur = (d->cur + 1) & (d->addr_bytes == 1 ? 0xff : 0xffff);
            }
          nrf_write (n, ptr + t->pos, v, 1, &f);
          i2c_show (n, " %02x", v);
          t->pos++;
          p->regs[0x53c / 4] = t->pos;
          sched_in (sd, &t->ev, US (25));
          return;
        }
      t->busy = 0;
      nrf_event (p, 0x15c);   /* LASTRX */
      {
        uint32_t shorts = p->regs[0x200 / 4];
        if (shorts & (1u << 12))        /* LASTRX_STOP */
          twim_stopped (p);
        else if (shorts & (1u << 10))   /* LASTRX_STARTTX */
          twim_start (p, 0);
        else if (shorts & (1u << 11))
          nrf_event (p, 0x148);
      }
    }
}

static void
twim_task (nperiph_t *p, uint32_t off)
{
  struct twim *t = p->priv;
  if (!is_enabled (p, 6))
    return;
  switch (off)
    {
    case 0x000: twim_start (p, 1); break;
    case 0x008: twim_start (p, 0); break;
    case 0x014:   /* STOP */
      t->busy = 0;
      sched_cancel (p->n->sd, &t->ev);
      twim_stopped (p);
      break;
    case 0x01c: nrf_event (p, 0x148); break;   /* SUSPEND */
    case 0x020: break;                          /* RESUME */
    }
}

/* ---------------- SPIM2 (encoder angle sensor) ---------------- */

struct spim { ev_t ev; };

static void
spim_done (bfsim_t *sd, void *arg)
{
  nperiph_t *p = arg;
  struct nrf *n = p->n;
  uint32_t rxptr = p->regs[0x534 / 4], rxmax = p->regs[0x538 / 4] & 0xffff, txmax = p->regs[0x548 / 4] & 0xffff;
  uint32_t i;
  if (!dma_reaches (p, rxptr, rxmax))
    rxmax = 0;
  /* 10-bit absolute angle sensor: return angle in the top bits of two bytes */
  uint16_t angle = n->angle;
  for (i = 0; i < rxmax; i++)
    {
      int f = 0;
      uint8_t b = i == 0 ? (angle >> 8) : i == 1 ? (angle & 0xff) : 0;
      nrf_write (n, rxptr + i, b, 1, &f);
    }
  p->regs[0x53c / 4] = rxmax;
  p->regs[0x54c / 4] = txmax;
  nrf_event (p, 0x110);   /* ENDRX */
  nrf_event (p, 0x120);   /* ENDTX */
  nrf_event (p, 0x118);   /* END */
}

static void
spim_task (nperiph_t *p, uint32_t off)
{
  struct spim *s = p->priv;
  if (off == 0x010)
    {
      nrf_event (p, 0x14c);
      sched_in (p->n->sd, &s->ev, US (10));
    }
  else if (off == 0x014)
    nrf_event (p, 0x104);
}

/* ---------------- SAADC (pots) ---------------- */

struct saadc { ev_t ev; uint32_t pos; };

static void
saadc_sample_done (bfsim_t *sd, void *arg)
{
  nperiph_t *p = arg;
  struct nrf *n = p->n;
  uint32_t ptr = p->regs[0x62c / 4], max = p->regs[0x630 / 4];
  struct saadc *s = p->priv;
  int ch;
  for (ch = 0; ch < 8; ch++)
    {
      uint32_t pselp = p->regs[(0x510 + ch * 0x10) / 4];
      if (!pselp)
        continue;
      if (s->pos < max)
        {
          int f = 0;
          uint32_t p1 = n->gpio1->regs[0x504 / 4];
          int input = (p1 >> 11 & 1) | (p1 >> 10 & 1) << 1 | (p1 >> 14 & 1) << 2;
          nrf_write (n, ptr + s->pos * 2, ch < 3 ? n->adc[ch * 8 + input] : 0, 2, &f);
          s->pos++;
        }
    }
  nrf_event (p, 0x108);   /* DONE */
  nrf_event (p, 0x10c);   /* RESULTDONE */
  if (s->pos >= max)
    {
      p->regs[0x634 / 4] = s->pos;
      s->pos = 0;
      nrf_event (p, 0x104);   /* END */
    }
}

static void
saadc_task (nperiph_t *p, uint32_t off)
{
  struct saadc *s = p->priv;
  switch (off)
    {
    case 0x000: s->pos = 0; nrf_event (p, 0x100); break;
    case 0x004: sched_in (p->n->sd, &s->ev, US (20)); break;
    case 0x008: nrf_event (p, 0x114); break;
    case 0x00c: nrf_event (p, 0x110); break;   /* CALIBRATEDONE */
    }
}

/* ---------------- TIMER0-4 ---------------- */

struct ntimer
{
  int idx;
  ev_t ev;
  int running;
  uint64_t start_cyc;      /* Blackfin cycles when the counter was (re)started */
  uint32_t count_base;     /* counter value at start_cyc */
  uint32_t due;            /* the value that the event is set for, */
  uint64_t due_cyc;        /* and when the counter reaches it */
};

static uint64_t
ntimer_tick_cycles (nperiph_t *p)
{
  uint32_t pre = p->regs[0x510 / 4] & 0xf;
  return ARMCYC_TO_CYC ((uint64_t)4 << pre);   /* 16 MHz / 2^pre */
}

static uint32_t
ntimer_mask (nperiph_t *p)
{
  switch (p->regs[0x508 / 4] & 3)
    {
    case 0: return 0xffff;
    case 1: return 0xff;
    case 2: return 0xffffff;
    default: return 0xffffffffu;
    }
}

static uint32_t
ntimer_now (nperiph_t *p)
{
  struct ntimer *t = p->priv;
  if (!t->running || (p->regs[0x504 / 4] & 3))
    return t->count_base;
  return (uint32_t)((t->count_base + (p->n->sd->cycles - t->start_cyc) / ntimer_tick_cycles (p)) & ntimer_mask (p));
}

static void ntimer_arm_from (nperiph_t *p, uint32_t now, uint64_t since);

/* The event can run a little after its time, when the count is past the
   value already: what counts is the value that it was set for.  */
static void
ntimer_expire (bfsim_t *sd, void *arg)
{
  nperiph_t *p = arg;
  struct ntimer *t = p->priv;
  uint32_t now = t->due;
  uint64_t when = t->due_cyc;
  int i;
  (void)sd;
  for (i = 0; i < 6; i++)
    if ((p->regs[(0x540 + i * 4) / 4] & ntimer_mask (p)) == t->due)
      {
        nrf_event (p, 0x140 + i * 4);
        if (p->regs[0x200 / 4] & (1u << i))          /* COMPARE[i]_CLEAR */
          { now = t->count_base = 0; t->start_cyc = when; }
        if (p->regs[0x200 / 4] & (1u << (8 + i)))    /* COMPARE[i]_STOP */
          { t->count_base = now; t->running = 0; }
      }
  if (t->running)
    ntimer_arm_from (p, now, when);
}

static void
ntimer_arm (nperiph_t *p)
{
  struct ntimer *t = p->priv;
  uint64_t tick = ntimer_tick_cycles (p), done = p->n->sd->cycles - t->start_cyc;
  ntimer_arm_from (p, ntimer_now (p), t->start_cyc + done / tick * tick);
}

/* Set the event for the next compare value after NOW, which the counter
   reached at SINCE.  */
static void
ntimer_arm_from (nperiph_t *p, uint32_t now, uint64_t since)
{
  struct ntimer *t = p->priv;
  uint32_t mask = ntimer_mask (p);
  uint64_t best = ~0ull;
  int i;
  if (p->regs[0x504 / 4] & 3)
    return;   /* counter mode: no time events */
  for (i = 0; i < 6; i++)
    {
      uint32_t cc = p->regs[(0x540 + i * 4) / 4] & mask;
      uint64_t dt = ((uint64_t)cc - now) & mask;
      if (dt == 0) dt = (uint64_t)mask + 1;
      if (dt < best) best = dt;
    }
  if (best != ~0ull)
    {
      t->due = (uint32_t)(now + best) & mask;
      t->due_cyc = since + best * ntimer_tick_cycles (p);
      sched_at (p->n->sd, &t->ev, t->due_cyc);
    }
}

static void
ntimer_task (nperiph_t *p, uint32_t off)
{
  struct ntimer *t = p->priv;
  switch (off)
    {
    case 0x000:
      if (!t->running) { t->running = 1; t->start_cyc = p->n->sd->cycles; }
      ntimer_arm (p);
      break;
    case 0x004: t->count_base = ntimer_now (p); t->running = 0; sched_cancel (p->n->sd, &t->ev); break;
    case 0x008:   /* COUNT */
      if (p->regs[0x504 / 4] & 3)
        {
          t->count_base = (t->count_base + 1) & ntimer_mask (p);
          {
            int i;
            for (i = 0; i < 6; i++)
              if (p->regs[(0x540 + i * 4) / 4] == t->count_base)
                nrf_event (p, 0x140 + i * 4);
          }
        }
      break;
    case 0x00c: t->count_base = 0; t->start_cyc = p->n->sd->cycles; if (t->running) ntimer_arm (p); break;
    case 0x010: t->running = 0; t->count_base = 0; sched_cancel (p->n->sd, &t->ev); break;
    default:
      if (off >= 0x040 && off < 0x058)
        p->regs[(0x540 + (off - 0x040)) / 4] = ntimer_now (p);   /* CAPTURE */
      break;
    }
}

static void
ntimer_write (nperiph_t *p, uint32_t off, uint32_t val)
{
  struct ntimer *t = p->priv;
  (void)val;
  if ((off >= 0x540 && off < 0x558) || off == 0x510 || off == 0x508)
    if (t->running)
      ntimer_arm (p);
}

/* ---------------- RTC0-2 ---------------- */

struct nrtc { ev_t ev; int running; uint64_t start_cyc; uint32_t base, due; uint64_t due_cyc; };

#define RTC_TICK_CYC (CCLK_HZ / 32768)

static uint32_t
nrtc_now (nperiph_t *p)
{
  struct nrtc *r = p->priv;
  uint32_t pre = p->regs[0x508 / 4] & 0xfff;
  if (!r->running)
    return r->base;
  return (uint32_t)((r->base + (p->n->sd->cycles - r->start_cyc) / (RTC_TICK_CYC * (pre + 1))) & 0xffffff);
}

static void nrtc_arm_from (nperiph_t *p, uint32_t now, uint64_t since);

static void
nrtc_expire (bfsim_t *sd, void *arg)
{
  nperiph_t *p = arg;
  struct nrtc *r = p->priv;
  uint32_t now = r->due;                /* as in ntimer_expire */
  uint64_t when = r->due_cyc;
  int i;
  (void)sd;
  for (i = 0; i < 4; i++)
    if ((p->regs[(0x540 + i * 4) / 4] & 0xffffff) == now && (p->regs[0x340 / 4] & (1u << (16 + i))))
      nrf_event (p, 0x140 + i * 4);
  if (now == 0 && (p->regs[0x340 / 4] & 2))
    nrf_event (p, 0x104);
  if (r->running)
    nrtc_arm_from (p, now, when);
}

static void
nrtc_arm (nperiph_t *p)
{
  struct nrtc *r = p->priv;
  uint64_t tick = RTC_TICK_CYC * ((p->regs[0x508 / 4] & 0xfff) + 1), done = p->n->sd->cycles - r->start_cyc;
  nrtc_arm_from (p, nrtc_now (p), r->start_cyc + done / tick * tick);
}

static void
nrtc_arm_from (nperiph_t *p, uint32_t now, uint64_t since)
{
  struct nrtc *r = p->priv;
  uint32_t pre = p->regs[0x508 / 4] & 0xfff;
  uint64_t best = ((uint64_t)0 - now) & 0xffffff;   /* overflow */
  int i;
  if (best == 0) best = 0x1000000;
  for (i = 0; i < 4; i++)
    if (p->regs[0x340 / 4] & (1u << (16 + i)))
      {
        uint64_t dt = ((p->regs[(0x540 + i * 4) / 4] & 0xffffff) - now) & 0xffffff;
        if (dt == 0) dt = 0x1000000;
        if (dt < best) best = dt;
      }
  r->due = (uint32_t)(now + best) & 0xffffff;
  r->due_cyc = since + best * RTC_TICK_CYC * (pre + 1);
  sched_at (p->n->sd, &r->ev, r->due_cyc);
}

static void
nrtc_task (nperiph_t *p, uint32_t off)
{
  struct nrtc *r = p->priv;
  switch (off)
    {
    case 0x000: if (!r->running) { r->running = 1; r->start_cyc = p->n->sd->cycles; } nrtc_arm (p); break;
    case 0x004: r->base = nrtc_now (p); r->running = 0; sched_cancel (p->n->sd, &r->ev); break;
    case 0x008: r->base = 0; r->start_cyc = p->n->sd->cycles; if (r->running) nrtc_arm (p); break;
    case 0x00c: r->base = 0xfffff0; r->start_cyc = p->n->sd->cycles; if (r->running) nrtc_arm (p); break;
    }
}

static uint32_t
nrtc_read (nperiph_t *p, uint32_t off, uint32_t v)
{
  if (off == 0x504)
    return nrtc_now (p);
  if (off == 0x344 || off == 0x348)
    return p->regs[0x340 / 4];
  return v;
}

static void
nrtc_write (nperiph_t *p, uint32_t off, uint32_t val)
{
  struct nrtc *r = p->priv;
  if (off == 0x344) p->regs[0x340 / 4] |= val;
  else if (off == 0x348) p->regs[0x340 / 4] &= ~val;
  if (r->running)
    nrtc_arm (p);
}

/* ---------------- WDT ---------------- */

struct nwdt { ev_t ev; int running; };

static void
nwdt_expire (bfsim_t *sd, void *arg)
{
  nperiph_t *p = arg;
  struct nrf *n = p->n;
  (void)sd;
  nrf_event (p, 0x100);
  sim_log (n->sd, "NRF: watchdog expired -> reset");
  n->cpu.halted = 1;
  n->cpu.halt_reason = "watchdog reset";
  n->halt = "watchdog";
}

static void
nwdt_reload (nperiph_t *p)
{
  struct nwdt *w = p->priv;
  uint32_t crv = p->regs[0x504 / 4];
  if (!w->running)
    return;
  sched_in (p->n->sd, &w->ev, (uint64_t)(crv ? crv : 0xffffffff) * RTC_TICK_CYC);
}

static void
nwdt_task (nperiph_t *p, uint32_t off)
{
  struct nwdt *w = p->priv;
  if (off == 0x000)
    {
      w->running = 1;
      p->regs[0x400 / 4] = 1;
      nwdt_reload (p);
    }
}

static void
nwdt_write (nperiph_t *p, uint32_t off, uint32_t val)
{
  if (off >= 0x600 && off < 0x620 && val == 0x6E524635)
    nwdt_reload (p);
}

/* ---------------- RNG / TEMP ---------------- */

struct nrng { ev_t ev; int running; };

/* A stream of its own (xorshift): how many bytes an image takes here must not
   change the random words that the Blackfin draws after that.  */
static uint32_t nrng_state = 1;

static uint8_t
nrng_byte (void)
{
  nrng_state ^= nrng_state << 13;
  nrng_state ^= nrng_state >> 17;
  nrng_state ^= nrng_state << 5;
  return nrng_state >> 11;
}

static void
nrng_tick (bfsim_t *sd, void *arg)
{
  nperiph_t *p = arg;
  struct nrng *r = p->priv;
  if (!r->running)
    return;
  p->regs[0x508 / 4] = nrng_byte ();
  nrf_event (p, 0x100);
  if (p->regs[0x200 / 4] & 1)   /* VALRDY_STOP */
    r->running = 0;
  else
    sched_in (sd, &r->ev, US (30));
}

static void
nrng_task (nperiph_t *p, uint32_t off)
{
  struct nrng *r = p->priv;
  if (off == 0) { r->running = 1; sched_in (p->n->sd, &r->ev, US (30)); }
  else if (off == 4) { r->running = 0; }
}

static void
ntemp_task (nperiph_t *p, uint32_t off)
{
  if (off == 0)
    {
      p->regs[0x508 / 4] = 25 * 4;
      nrf_event (p, 0x100);
    }
}

/* ---------------- NVMC ---------------- */

static void
nvmc_write (nperiph_t *p, uint32_t off, uint32_t val)
{
  struct nrf *n = p->n;
  switch (off)
    {
    case 0x504: n->nvmc_wen = val & 3; flash_line_end (n); break;
    case 0x508:
      if (n->nvmc_wen == 2 && val < NRF_FLASH_SIZE)
        {
          memset (n->flash + (val & ~0xfffu), 0xff, 0x1000);
          arm_flash_changed (&n->cpu, val & ~0xfffu, 0x1000);
          n->cpu.cycles += NVMC_ERASE_CYCLES;
          sim_log (n->sd, "NRF: flash erase page %08x", val & ~0xfffu);
          ev_line (n->sd, "nordic flash erase %06x", val & ~0xfffu);
        }
      break;
    case 0x50c:
      if (n->nvmc_wen == 2)
        {
          memset (n->flash, 0xff, NRF_FLASH_SIZE);
          arm_flash_changed (&n->cpu, 0, NRF_FLASH_SIZE);
        }
      break;
    case 0x514:
      if (n->nvmc_wen == 2)
        memset (n->uicr, 0xff, sizeof n->uicr);
      break;
    }
}

static uint32_t
nvmc_read (nperiph_t *p, uint32_t off, uint32_t v)
{
  (void)p;
  if (off == 0x400 || off == 0x408) return 1;
  return v;
}

/* ---------------- EGU ---------------- */

static void
egu_task (nperiph_t *p, uint32_t off)
{
  if (off < 0x40)
    nrf_event (p, 0x100 + off);
}

/* ---------------- PWM0 (the light) ---------------- */

/* The sequence is taken again and again from the RAM, so the event log looks
   at it now and then: "nordic light 1234 0 16383", the four compare values.
   A change counts when a second look finds it too, since the values are written
   one after the other.  */
struct npwm { ev_t ev; int running; uint16_t shown[4], seen[4]; };

static void
pwm_look (bfsim_t *sd, void *arg)
{
  nperiph_t *p = arg;
  struct npwm *w = p->priv;
  uint16_t now[4];
  int i;
  if (!w->running)
    return;
  for (i = 0; i < 4; i++)
    {
      int f = 0;
      now[i] = nrf_read (p->n, p->regs[0x520 / 4] + i * 2, 2, &f);
    }
  if (memcmp (now, w->shown, sizeof now))
    {
      if (memcmp (now, w->seen, sizeof now))
        {
          memcpy (w->seen, now, sizeof now);
          sched_in (sd, &w->ev, MS (1) / 20);
          return;
        }
      memcpy (w->shown, now, sizeof now);
      ev_line (sd, "nordic light %u %u %u %u", now[0], now[1], now[2], now[3]);
    }
  sched_in (sd, &w->ev, MS (5));
}

static void
pwm_stop (struct nrf *n)
{
  struct npwm *w = n->pwm0->priv;
  if (w->running && n->sd->ev_nordic)
    ev_line (n->sd, "nordic light off");
  w->running = 0;
  memset (w->shown, 0xff, sizeof w->shown);
  memset (w->seen, 0xff, sizeof w->seen);
  sched_cancel (n->sd, &w->ev);
}

static void
pwm_task (nperiph_t *p, uint32_t off)
{
  struct npwm *w = p->priv;
  if (!is_enabled (p, 1))
    return;
  if (off == 0x004)             /* STOP */
    {
      pwm_stop (p->n);
      nrf_event (p, 0x104);
    }
  else if ((off == 0x008 || off == 0x00c) && dma_reaches (p, p->regs[0x520 / 4], (p->regs[0x524 / 4] & 0x7fff) * 2))
    {
      w->running = 1;
      if (!p->n->sd->ev_nordic)
        return;
      memset (w->shown, 0xff, sizeof w->shown);
      sched_in (p->n->sd, &w->ev, 1);
    }
}

/* The part of the time that each color is on, 255 = always.  */
void
nrf_light (struct nrf *n, uint8_t color[3])
{
  static const uint8_t pin[3] = { 32 + 7, 32 + 5, 32 + 6 };     /* P1.07 red, P1.05 green, P1.06 blue */
  const uint32_t *regs = n->pwm0->regs, top = regs[0x508 / 4] & 0x7fff;
  int channel, i, f = 0;
  memset (color, 0, 3);
  if (!((struct npwm *)n->pwm0->priv)->running || !top)
    return;
  for (channel = 0; channel < 4; channel++)
    {
      uint32_t v = nrf_read (n, regs[0x520 / 4] + channel * 2, 2, &f) & 0x7fff;
      for (i = 0; i < 3; i++)
        if (regs[0x560 / 4 + channel] == pin[i])
          color[i] = v >= top ? 255 : (v * 255 + top - 1) / top;
    }
}

/* ---------------- the SoC ---------------- */

static void
nrf_make_periphs (struct nrf *n)
{
  nperiph_t *p;
  int i;

  p = periph_new (n, "CLOCK/POWER", 0x40000000, 0);
  p->task = clock_task; p->write = power_write; p->read = power_read;
  p->regs[0x400 / 4] = n->reset_reason = RESET_PIN;
  p->regs[0x438 / 4] = 0;            /* USBREGSTATUS: no VBUS */
  p->regs[0x640 / 4] = 0;
  n->clock = p;

  p = periph_new (n, "RADIO", 0x40001000, 1); n->radio = p;
  radio_make (p);

  p = periph_new (n, "UARTE0", 0x40002000, 2);
  p->task = uarte_task; p->write = uarte_write; p->priv = calloc (1, sizeof (struct uarte));
  ((struct uarte *)p->priv)->tx_ev.fn = uarte_tx_step; ((struct uarte *)p->priv)->tx_ev.arg = p; ((struct uarte *)p->priv)->tx_ev.name = "uarte-tx";
  n->uarte0 = p;

  p = periph_new (n, "TWIM0", 0x40003000, 3);
  p->task = twim_task; p->priv = calloc (1, sizeof (struct twim));
  ((struct twim *)p->priv)->ev.fn = twim_step; ((struct twim *)p->priv)->ev.arg = p; ((struct twim *)p->priv)->ev.name = "twim";
  n->twim0 = p;

  periph_new (n, "TWIM1", 0x40004000, 4);
  periph_new (n, "NFCT", 0x40005000, 5);
  p = periph_new (n, "GPIOTE", 0x40006000, 6); p->task = gpiote_task; p->write = gpiote_write; n->gpiote = p;

  p = periph_new (n, "SAADC", 0x40007000, 7);
  p->task = saadc_task; p->priv = calloc (1, sizeof (struct saadc));
  ((struct saadc *)p->priv)->ev.fn = saadc_sample_done; ((struct saadc *)p->priv)->ev.arg = p; ((struct saadc *)p->priv)->ev.name = "saadc";
  n->saadc = p;

  {
    static const uint32_t tbase[5] = { 0x40008000, 0x40009000, 0x4000A000, 0x4001A000, 0x4001B000 };
    static const int tirq[5] = { 8, 9, 10, 26, 27 };
    static const char *tname[5] = { "TIMER0", "TIMER1", "TIMER2", "TIMER3", "TIMER4" };
    for (i = 0; i < 5; i++)
      {
        struct ntimer *t = calloc (1, sizeof *t);
        p = periph_new (n, tname[i], tbase[i], tirq[i]);
        p->task = ntimer_task; p->write = ntimer_write; p->priv = t;
        t->idx = i; t->ev.fn = ntimer_expire; t->ev.arg = p; t->ev.name = "ntimer";
        p->regs[0x508 / 4] = 0; p->regs[0x510 / 4] = 4;
        n->timer[i] = p;
      }
  }
  {
    static const uint32_t rbase[3] = { 0x4000B000, 0x40011000, 0x40024000 };
    static const int rirq[3] = { 11, 17, 36 };
    static const char *rname[3] = { "RTC0", "RTC1", "RTC2" };
    for (i = 0; i < 3; i++)
      {
        struct nrtc *r = calloc (1, sizeof *r);
        p = periph_new (n, rname[i], rbase[i], rirq[i]);
        p->task = nrtc_task; p->write = nrtc_write; p->read = nrtc_read; p->priv = r;
        r->ev.fn = nrtc_expire; r->ev.arg = p; r->ev.name = "nrtc";
        n->rtc[i] = p;
      }
  }
  p = periph_new (n, "TEMP", 0x4000C000, 12); p->task = ntemp_task; n->temp = p;
  p = periph_new (n, "RNG", 0x4000D000, 13);
  p->task = nrng_task; p->priv = calloc (1, sizeof (struct nrng));
  ((struct nrng *)p->priv)->ev.fn = nrng_tick; ((struct nrng *)p->priv)->ev.arg = p; ((struct nrng *)p->priv)->ev.name = "rng";
  n->rng = p;
  n->ecb = periph_new (n, "ECB", 0x4000E000, 14);
  n->ccm = periph_new (n, "CCM/AAR", 0x4000F000, 15);
  crypt_make (n->ecb, n->ccm);
  p = periph_new (n, "WDT", 0x40010000, 16);
  p->task = nwdt_task; p->write = nwdt_write; p->priv = calloc (1, sizeof (struct nwdt));
  ((struct nwdt *)p->priv)->ev.fn = nwdt_expire; ((struct nwdt *)p->priv)->ev.arg = p; ((struct nwdt *)p->priv)->ev.name = "wdt";
  p->regs[0x504 / 4] = 0xffffffff; p->regs[0x508 / 4] = 1;
  n->wdt = p;
  periph_new (n, "QDEC", 0x40012000, 18);
  periph_new (n, "COMP", 0x40013000, 19);
  for (i = 0; i < 6; i++)
    {
      static const char *en[6] = { "EGU0", "EGU1", "EGU2", "EGU3", "EGU4", "EGU5" };
      p = periph_new (n, en[i], 0x40014000 + i * 0x1000, 20 + i);
      p->task = egu_task;
      n->egu[i] = p;
    }
  p = periph_new (n, "PWM0", 0x4001C000, 28); n->pwm0 = p;
  p->task = pwm_task; p->priv = calloc (1, sizeof (struct npwm));
  ((struct npwm *)p->priv)->ev.fn = pwm_look; ((struct npwm *)p->priv)->ev.arg = p; ((struct npwm *)p->priv)->ev.name = "pwm";
  periph_new (n, "PDM", 0x4001D000, 29);
  p = periph_new (n, "NVMC", 0x4001E000, -1); p->write = nvmc_write; p->read = nvmc_read; n->nvmc = p;
  p = periph_new (n, "PPI", 0x4001F000, -1); p->write = ppi_write; p->read = ppi_read; p->task = ppi_task; n->ppi = p;
  periph_new (n, "MWU", 0x40020000, 32);
  periph_new (n, "PWM1", 0x40021000, 33);
  periph_new (n, "PWM2", 0x40022000, 34);
  p = periph_new (n, "SPIM2", 0x40023000, 35);
  p->task = spim_task; p->priv = calloc (1, sizeof (struct spim));
  ((struct spim *)p->priv)->ev.fn = spim_done; ((struct spim *)p->priv)->ev.arg = p; ((struct spim *)p->priv)->ev.name = "spim";
  n->spim2 = p;
  periph_new (n, "I2S", 0x40025000, 37);
  periph_new (n, "FPU", 0x40026000, 38);
  p = periph_new (n, "USBD", 0x40027000, 39); n->usbd = p;
  periph_new (n, "UARTE1", 0x40028000, 40);
  periph_new (n, "QSPI", 0x40029000, 41);
  periph_new (n, "CRYPTOCELL", 0x4002A000, 42);
  periph_new (n, "PWM3", 0x4002D000, 45);
  periph_new (n, "SPIM3", 0x4002F000, 47);

  n->gpio0 = calloc (1, sizeof *n->gpio0); n->gpio0->name = "P0"; n->gpio0->base = 0x50000000; n->gpio0->irq = -1; n->gpio0->n = n;
  n->gpio0->read = gpio_read; n->gpio0->write = gpio_write;
  n->gpio1 = calloc (1, sizeof *n->gpio1); n->gpio1->name = "P1"; n->gpio1->base = 0x50000300; n->gpio1->irq = -1; n->gpio1->n = n;
  n->gpio1->read = gpio_read; n->gpio1->write = gpio_write;
  for (i = 0; i < 32; i++)
    {
      n->gpio0->regs[(0x700 + i * 4) / 4] = 2;   /* input buffer disconnected */
      n->gpio1->regs[(0x700 + i * 4) / 4] = 2;
    }
}

static void
nrf_make_i2c (struct nrf *n)
{
  ni2c_dev_t *d;
  /* key matrix expander @0x23: inputs all high = no key pressed */
  d = ni2c_new (n, "expander", 0x23, 1, 256);
  d->regs[0] = d->regs[1] = d->regs[2] = 0xff;
  d->read_hook = expander_read;
  /* PMIC @0x40: reg 0x30 bit 3 = buck enable (Blackfin core rail), reg 0x36 bit 1 = all rails off */
  d = ni2c_new (n, "pmic", 0x40, 1, 256);
  d->write_hook = pmic_write;
  /* MAX77818: TOP @0x66, CHG @0x69, FG @0x36 (16-bit regs) */
  d = ni2c_new (n, "max77818-top", 0x66, 1, 256);
  d->regs[0x22] = 0;         /* INTSRC */
  d = ni2c_new (n, "max77818-chg", 0x69, 1, 256);
  d->regs[0xb0] = 0x00;      /* CHG_INT */
  d->regs[0xb4] = 0x00;      /* CHG_INT_OK? */
  d->write_hook = charger_write;
  d = ni2c_new (n, "max77818-fg", 0x36, 1, 512);
  d->wide16 = 1;
  d->read_hook = fg_read;
  ni2c_set16 (d, 0x00, 0x0000);     /* Status: no POR (bit 1), set up long ago */
  ni2c_set16 (d, 0x06, 0x5000);     /* RepSOC 80% */
  ni2c_set16 (d, 0x08, 0x1900);     /* Temp 25 C */
  ni2c_set16 (d, 0x09, 0xC300);     /* VCell ~3.9 V (0xC300 * 78.125uV = 3.9 V) */
  ni2c_set16 (d, 0x0a, 0x0000);     /* Current */
  ni2c_set16 (d, 0x0b, 0x0000);     /* AvgCurrent */
  ni2c_set16 (d, 0x19, 0xC300);     /* AvgVCell */
  ni2c_set16 (d, 0x0e, 0x5000);     /* AvSOC */
  ni2c_set16 (d, 0x16, 0x1900);     /* AvgTA */
  ni2c_set16 (d, 0x21, 0x0020);     /* Version */
  ni2c_set16 (d, 0x27, 0x8000);     /* AIN: thermistor/battery present (<= 0xD000) */
  ni2c_set16 (d, 0x3d, 0x0000);     /* FStat: DNR clear */
  /* FUSB302B @0x22 */
  d = ni2c_new (n, "fusb302", 0x22, 1, 256);
  d->read_hook = port_read;
  d->write_hook = port_write;
  usb_c_make (n);
}

/* What a peripheral was doing.  */
static void
nrf_stop_periphs (struct nrf *n)
{
  bfsim_t *sd = n->sd;
  struct uarte *u = n->uarte0->priv;
  struct twim *t = n->twim0->priv;
  int i;
  sched_cancel (sd, &u->tx_ev);
  u->tx_active = u->rx_active = 0;
  sched_cancel (sd, &t->ev);
  t->busy = 0;
  i2c_show_end (n);
  sched_cancel (sd, &((struct spim *)n->spim2->priv)->ev);
  sched_cancel (sd, &((struct saadc *)n->saadc->priv)->ev);
  sched_cancel (sd, &((struct nrng *)n->rng->priv)->ev);
  ((struct nrng *)n->rng->priv)->running = 0;
  for (i = 0; i < 5; i++)
    {
      struct ntimer *m = n->timer[i]->priv;
      sched_cancel (sd, &m->ev);
      m->running = 0;
      m->count_base = 0;
    }
  for (i = 0; i < 3; i++)
    {
      struct nrtc *r = n->rtc[i]->priv;
      sched_cancel (sd, &r->ev);
      r->running = 0;
      r->base = 0;
    }
  pwm_stop (n);
  radio_stop (n->radio);
  crypt_stop (n->ecb, n->ccm);
}

/* The RAM through System OFF: a section of 4 KB (32 KB in the last block)
   without its retention bit holds nothing to rely on.  */
static void
nrf_ram_off (struct nrf *n)
{
  int block, s;
  for (block = 0; block < 9; block++)
    for (s = 0; s < (block < 8 ? 2 : 6); s++)
      if (!(n->clock->regs[(0x900 + block * 0x10) / 4] & (1u << (16 + s))))
        {
          uint32_t size = block < 8 ? 0x1000 : 0x8000;
          memset (n->ram + (block < 8 ? block * 0x2000 : 0x10000) + s * size, 0xa5, size);
        }
}

/* What each reset reaches (product specification, POWER, "Reset behavior"):
   the core and the peripherals always; the pins not at a wake-up from System
   OFF; the watchdog and the retained registers only at a reset by the
   watchdog (or by the reset pin, which is not modelled).  */
static void
nrf_reset_periphs (struct nrf *n, uint32_t reason)
{
  int i, all = reason == RESET_DOG, wake = reason == RESET_OFF || reason == RESET_VBUS;
  uint32_t gpregret = n->clock->regs[0x51c / 4], gpregret2 = n->clock->regs[0x520 / 4];
  uint32_t dog_time = n->wdt->regs[0x504 / 4], dog_rren = n->wdt->regs[0x508 / 4], dog_config = n->wdt->regs[0x50c / 4];
  struct nwdt *dog = n->wdt->priv;
  if (wake)
    nrf_ram_off (n);
  nrf_stop_periphs (n);
  if (all || wake)
    {
      sched_cancel (n->sd, &dog->ev);
      dog->running = 0;
    }
  for (i = 0; i < 0x60; i++)
    if (n->periph[i])
      {
        nperiph_t *p = n->periph[i];
        memset (p->regs, 0, sizeof p->regs);
        if (p->irq >= 0)
          arm_irq_set (&n->cpu, p->irq, 0);
      }
  n->reset_reason |= reason;
  n->clock->regs[0x400 / 4] = n->reset_reason;
  if (!all)
    {
      n->clock->regs[0x51c / 4] = gpregret;
      n->clock->regs[0x520 / 4] = gpregret2;
    }
  n->wdt->regs[0x504 / 4] = 0xffffffff;
  n->wdt->regs[0x508 / 4] = 1;
  if (dog->running)
    {
      n->wdt->regs[0x400 / 4] = 1;
      n->wdt->regs[0x504 / 4] = dog_time;
      n->wdt->regs[0x508 / 4] = dog_rren;
      n->wdt->regs[0x50c / 4] = dog_config;
    }
  for (i = 0; i < 5; i++)
    n->timer[i]->regs[0x510 / 4] = 4;
  if (!wake)
    for (i = 0; i < 2; i++)
      {
        nperiph_t *p = i ? n->gpio1 : n->gpio0;
        int pin;
        memset (p->regs, 0, sizeof p->regs);
        for (pin = 0; pin < 32; pin++)
          p->regs[(0x700 + pin * 4) / 4] = 2;
        gpio_show (n, i, 0, 0);
      }
  boot_key_show (n);
  flash_line_end (n);
  n->nvmc_wen = 0;
  radio_reset (n->radio);
}

/* The check byte of a slot record is that of the serial link.  */
static uint8_t
record_crc (const uint8_t *p, int n)
{
  uint8_t c = 0;
  int i;
  while (n--)
    for (c ^= *p++ ^ 0xa5, i = 0; i < 8; i++)
      c = c & 1 ? c >> 1 ^ 0xb2 : c >> 1;
  return c;
}

/* What the first stage in the Nordic's flash does.  OPEN: it takes the
   bootloader slot whose record is valid and has the higher number; slot 0
   without records.  */
static uint32_t
nrf_first_stage (struct nrf *n)
{
  static const uint32_t record[2] = { 0x2000, 0x11000 }, slot[2] = { 0x3000, 0x12000 };
  int i, best = -1;
  uint32_t seq[2];
  for (i = 0; i < 2; i++)
    {
      const uint8_t *p = n->flash + record[i];
      uint32_t w[5];
      memcpy (w, p, sizeof w);
      seq[i] = w[1];
      if (w[0] == 0xab6db25d && w[4] == record_crc (p, 16) && (best < 0 || (int32_t)(seq[i] - seq[best]) > 0))
        best = i;
    }
  return slot[best < 0 ? 0 : best];
}

/* RAM, flash and UICR persist; RESETREAS records the cause.  */
static void
nrf_restart (struct nrf *n, uint32_t reason, const char *why)
{
  bfsim_t *sd = n->sd;
  n->vector_table = nrf_first_stage (n);
  sim_log (sd, "NRF: %s at %08x %s -> reset, slot at %08x", why, n->cpu.r[15], nrf_sym (n, n->cpu.r[15]), n->vector_table);
  ev_line (sd, "nordic reset %s", why);
  nrf_reset_periphs (n, reason);
  arm_reset (&n->cpu, n->vector_table);
  n->cpu.halted = 0;
  n->cpu.halt_reason = NULL;
  n->halt = NULL;
  n->armcyc_base = sd->cycles;
  n->cpu.cycles = 0;
  sched_in (sd, &n->run_ev, NRF_SLICE);
}

/* The supply off and on: nothing stays but the flash and UICR.  */
void
nrf_power_cycle (struct nrf *n)
{
  bfsim_t *sd = n->sd;
  ni2c_dev_t *pmic = ni2c_find (n, 0x40);
  memset (pmic->regs, 0, 256);
  if (n->rails_on)
    {
      n->rails_on = 0;
      if (n->rails_changed)
        n->rails_changed (sd, 0);
    }
  memset (n->ram, 0, NRF_RAM_SIZE);
  nrf_restart (n, RESET_DOG, "supply");
  n->clock->regs[0x400 / 4] = n->reset_reason = RESET_PIN;
  n->clock->regs[0x51c / 4] = n->clock->regs[0x520 / 4] = 0;
}

/* ---------------- run loop glue ---------------- */

static void
nrf_run_slice (bfsim_t *sd, void *arg)
{
  struct nrf *n = arg;
  armcpu_t *c = &n->cpu;
  /* Run the ARM core until its virtual time catches up with the Blackfin
     scheduler.  The peripherals see the time of the slice's end, so it is
     short: loops that wait for a timer or a transfer must not eat much.  */
  uint64_t target = (sd->cycles - n->armcyc_base) * 4 / 25;   /* nRF cycles elapsed */
  arm_run (c, target);
  arm_systick_tick (c, c->cycles);
  if (c->halted)
    {
      const char *why = c->halt_reason;
      if (why && (!strcmp (why, "SYSRESETREQ") || !strcmp (why, "watchdog reset") || !strcmp (why, "lockup")))
        {
          nrf_restart (n, *why == 'S' ? RESET_SOFT : *why == 'w' ? RESET_DOG : RESET_LOCKUP, why);
          return;
        }
      if (is_off (n) && gpio_detect (n))
        {
          nrf_restart (n, RESET_OFF, "wake-up by a pin");
          return;
        }
      if (!n->halt)
        n->halt = why;
      sim_log (sd, "NRF: core halted: %s at %08x %s", why, c->r[15], nrf_sym (n, c->r[15]));
      return;
    }
  sched_in (sd, &n->run_ev, NRF_SLICE);
}

/* The core sleeps on: a slice would only tell it the time.  */
static int
nrf_idle (void *arg)
{
  struct nrf *n = arg;
  armcpu_t *c = &n->cpu;
  return c->sleeping && !c->halted && !arm_systick_on (c) && !arm_wakeup_pending (c);
}

static void
nrf_passed (void *arg, uint64_t last)
{
  struct nrf *n = arg;
  arm_run (&n->cpu, (last - n->armcyc_base) * 4 / 25);  /* asleep: only the time */
}

struct nrf *
nrf_create (bfsim_t *sd)
{
  uint32_t node = 0;           /* which of several units this is */
  struct nrf *n = calloc (1, sizeof *n);
  n->sd = sd;
  n->flash = malloc (NRF_FLASH_SIZE);
  memset (n->flash, 0xff, NRF_FLASH_SIZE);
  n->ram = calloc (NRF_RAM_SIZE, 1);
  n->cpu.ctx = n;
  n->cpu.read = nrf_read;
  n->cpu.write = nrf_write;
  n->cpu.fetch16 = nrf_fetch16;
  n->cpu.sym = nrf_sym;
  n->cpu.flash = n->flash;
  n->cpu.flash_size = NRF_FLASH_SIZE;
  n->cpu.ram = n->cpu.ram_w = n->ram;
  n->cpu.ram_size = NRF_RAM_SIZE;
  /* FICR */
  if (sd->air)
    node = sd->air->node;
  memset (n->ficr, 0xff, sizeof n->ficr);
  n->ficr[0x010 / 4] = 0x1000;        /* CODEPAGESIZE */
  n->ficr[0x014 / 4] = 256;           /* CODESIZE */
  n->ficr[0x060 / 4] = 0x54583645;    /* DEVICEID[0] "TX6E" */
  n->ficr[0x064 / 4] = 0x4d550001;
  n->ficr[0x080 / 4] = 0x11111111; n->ficr[0x084 / 4] = 0x22222222; n->ficr[0x088 / 4] = 0x33333333; n->ficr[0x08c / 4] = 0x44444444;
  n->ficr[0x090 / 4] = 0x55555555; n->ficr[0x094 / 4] = 0x66666666; n->ficr[0x098 / 4] = 0x77777777; n->ficr[0x09c / 4] = 0x88888888;
  n->ficr[0x0a0 / 4] = 1;             /* DEVICEADDRTYPE random */
  n->ficr[0x0a4 / 4] = 0xdeadbeef + 0x101010 * node; n->ficr[0x0a8 / 4] = 0xffffc0de;
  n->ficr[0x080 / 4] += node; n->ficr[0x090 / 4] += node;   /* the roots of its keys */
  sd->random = 1 + node;
  nrng_state = 0x2545f491 + 0x9e3779b9u * node;
  n->ficr[0x100 / 4] = 0x52840;       /* INFO.PART */
  n->ficr[0x104 / 4] = 0x41414230;    /* INFO.VARIANT "AAB0" */
  n->ficr[0x108 / 4] = 0x2004;        /* INFO.PACKAGE */
  n->ficr[0x10c / 4] = 256;           /* INFO.RAM */
  n->ficr[0x110 / 4] = 1024;          /* INFO.FLASH */
  n->ficr[0x130 / 4] = 8;             /* used by the MDK errata checks */
  n->ficr[0x134 / 4] = 0;
  n->ficr[0x258 / 4] = 0x00000000;
  memset (n->uicr, 0xff, sizeof n->uicr);
  n->uicr[0x208 / 4] = 0xffffffff;    /* APPROTECT disabled */
  nrf_make_periphs (n);
  nrf_make_i2c (n);
  n->angle = 512;
  /* pin defaults: power switch P1.13 low (on); no supply (P0.26), no expander
     interrupt (P0.25) and no USB-C interrupt (P0.31): high */
  n->gpio_in[0] = 0xffffffffu;
  n->gpio_in[1] = 0xffffffffu & ~(1u << 13);
  n->run_ev.fn = nrf_run_slice;
  n->run_ev.arg = n;
  n->run_ev.name = "nrf-run";
  n->run_ev.period = NRF_SLICE;
  n->run_ev.idle = nrf_idle;
  n->run_ev.passed = nrf_passed;
  g_nrf = n;
  return n;
}

/* Nothing has been written to this word.  */
int
nrf_flash_blank (struct nrf *n, uint32_t addr)
{
  uint32_t w;
  memcpy (&w, n->flash + addr, 4);
  return w == 0xffffffff;
}

int
nrf_load_image (struct nrf *n, const char *path, uint32_t addr)
{
  FILE *f = host_open (path, "rb");
  size_t len;
  if (!f)
    return -1;
  len = fread (n->flash + addr, 1, NRF_FLASH_SIZE - addr, f);
  fclose (f);
  arm_flash_changed (&n->cpu, addr, len);
  sim_log (n->sd, "NRF: loaded %s at %08x (%u bytes)", path, addr, (unsigned)len);
  return 0;
}

void
nrf_start (struct nrf *n, uint32_t vector_table)
{
  if (!vector_table)
    vector_table = nrf_first_stage (n);
  n->vector_table = vector_table;
  arm_reset (&n->cpu, vector_table);
  n->armcyc_base = n->sd->cycles;
  n->cpu.cycles = 0;
  sim_log (n->sd, "NRF: reset, vector table %08x, pc %08x sp %08x", vector_table, n->cpu.r[15], n->cpu.r[13]);
  sched_in (n->sd, &n->run_ev, 1);
}

armcpu_t *
nrf_cpu (struct nrf *n)
{
  return &n->cpu;
}

void
nrf_set_trace (struct nrf *n, int mmr, int irq, int uart, int i2c, int insn, int exc)
{
  n->trace_mmr = mmr; n->trace_irq = irq; n->trace_uart = uart; n->trace_i2c = i2c;
  n->cpu.trace = insn; n->cpu.trace_exc = exc;
}

void
nrf_set_uart_tx (struct nrf *n, void (*fn) (bfsim_t *, uint8_t))
{
  n->uart_tx = fn;
}

void
nrf_set_p022_hook (struct nrf *n, void (*fn) (bfsim_t *, int))
{
  n->p022_changed = fn;
}

void
nrf_add_watch (struct nrf *n, uint32_t addr)
{
  if (n->nwatch < 8)
    n->watch[n->nwatch++] = addr;
  n->cpu.ram_w = NULL;
}

void
nrf_set_rails_hook (struct nrf *n, void (*fn) (bfsim_t *, int))
{
  n->rails_changed = fn;
}

void
nrf_poke_flash (struct nrf *n, uint32_t addr, const void *data, uint32_t len)
{
  if (addr + len <= NRF_FLASH_SIZE)
    {
      memcpy (n->flash + addr, data, len);
      arm_flash_changed (&n->cpu, addr, len);
    }
}

uint8_t *
nrf_flash (struct nrf *n)
{
  return n->flash;
}

int
nrf_p022_level (struct nrf *n)
{
  return (n->gpio0->regs[0x504 / 4] >> 22) & 1;
}

const char *
nrf_halt_reason (struct nrf *n)
{
  return n->halt;
}

void
nrf_set_pin (struct nrf *n, int port, int pin, int level)
{
  nrf_gpio_set_input (n, port, pin, level);
}
