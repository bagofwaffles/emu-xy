/* Builds the machine out of its parts and starts it.  */
#include "machine.h"
#include "usb.h"
#include "../arm/nrf52.h"
#include "../arm/air.h"

void
machine_defaults (bfsim_t *sd)
{
  sd->trace_insn_from = -1;
  sd->random = 1;
  sd->key_ms = 100;
  sd->stop_pc = 1;
}

static int
load_file (const char *path, uint8_t **buf, uint32_t *size)
{
  FILE *f = host_open (path, "rb");
  int64_t n;
  if (!f)
    return -1;
  host_seek (f, 0, SEEK_END);
  n = host_tell (f);
  host_seek (f, 0, SEEK_SET);
  *buf = n > 0 ? malloc (n) : NULL;
  if (!*buf || fread (*buf, 1, n, f) != (size_t)n)
    {
      free (*buf);
      *buf = NULL;
      fclose (f);
      return -1;
    }
  fclose (f);
  *size = (uint32_t)n;
  return 0;
}

/* ---- the Nordic and its wires to the Blackfin ---- */

/* With noise on the wire a byte is lost, changed in one bit, or comes twice.  */
static void
over_wire (bfsim_t *sd, uint8_t b, void (*deliver) (bfsim_t *, uint8_t))
{
  uint64_t x = sd->noise_state;
  if (sd->noise)
    {
      x ^= x << 13;
      x ^= x >> 7;
      x ^= x << 17;
      sd->noise_state = x;
      if ((int)(x % 1000) < sd->noise)
        switch ((x >> 32) % 3)
          {
          case 0: return;
          case 1: b ^= 1 << ((x >> 40) & 7); break;
          case 2: deliver (sd, b); break;
          }
    }
  deliver (sd, b);
}

static void
to_bfin (bfsim_t *sd, uint8_t b)
{
  uart_inject_rx (sd, 1, b);
}

static void
to_nrf (bfsim_t *sd, uint8_t b)
{
  nrf_uarte_rx_byte (sd->nrf, b);
  sd->link.over = 1;            /* it may be awake now */
}

static void
nrf_uart_to_bfin (bfsim_t *sd, uint8_t b)
{
  over_wire (sd, b, to_bfin);
}

static void
bfin_uart_to_nrf (bfsim_t *sd, uint8_t b)
{
  over_wire (sd, b, to_nrf);
}

static int
nordic_setup (bfsim_t *sd, const struct machine_setup *m, char *error, size_t size)
{
  /* the mark that an application was checked, for one that did not come through an update */
  static const uint8_t app_record[12] = { 0x19, 0xb6, 0x82, 0x5a, 1, 0, 3, 0, 1, 0, 0, 0 };
  struct nrf *n = nrf_create (sd);
  int i;
  sd->nrf = n;
  if (m->nordic_data)
    nrf_poke_flash (n, 0, m->nordic_data, NRF_FLASH_SIZE);
  for (i = 0; i < m->n_nordic; i++)
    {
      const char *eq = strchr (m->nordic[i], '=');
      if (!eq || nrf_load_image (n, eq + 1, (uint32_t)strtoull (m->nordic[i], NULL, 0)) < 0)
        {
          snprintf (error, size, "cannot load the Nordic image %s", m->nordic[i]);
          return -1;
        }
    }
  nrf_set_trace (n, sd->nrf_trace_mmr, sd->nrf_trace_irq, sd->nrf_trace_uart, sd->nrf_trace_i2c,
                 sd->nrf_trace_insn, sd->nrf_trace_exc);
  nrf_set_uart_tx (n, nrf_uart_to_bfin);
  uart_set_tx_hook (sd, 1, bfin_uart_to_nrf);
  nrf_set_p022_hook (n, bf_boot_key);
  nrf_set_rails_hook (n, bf_power);
  if (sd->nrf_watch)
    {
      char *w = strdup (sd->nrf_watch), *tok = strtok (w, ",");
      while (tok)
        {
          nrf_add_watch (n, (uint32_t)strtoull (tok, NULL, 0));
          tok = strtok (NULL, ",");
        }
    }
  /* a flash that a run left has its own record */
  if (!nrf_flash_blank (n, 0x20000) && nrf_flash_blank (n, 0x1000))
    nrf_poke_flash (n, 0x1000, app_record, sizeof app_record);
  nrf_start (n, !sd->nrf_boot ? 0 : !strcmp (sd->nrf_boot, "app") ? 0x20000 : !strcmp (sd->nrf_boot, "bl0") ? 0x3000 : 0);
  return 0;
}

/* ---- the whole ---- */

int
machine_start (bfsim_t *sd, const struct machine_setup *m, char *error, size_t size)
{
  uint8_t *data = NULL;

  if (bus_init (sd))
    {
      snprintf (error, size, "no room for the memories");
      return -1;
    }
  if (m->flash_data)
    sd->flash_size = m->flash_bytes;
  else if (!m->flash)
    sd->flash_size = 0x200000;
  else if (load_file (m->flash, &data, &sd->flash_size) < 0)
    {
      snprintf (error, size, "cannot read flash image %s", m->flash);
      return -1;
    }
  if (sd->flash_size > XIP_SIZE || sd->flash_size < 0x1000 || sd->flash_size & (sd->flash_size - 1))
    {
      snprintf (error, size, "the flash cannot have %u bytes", sd->flash_size);
      free (data);
      return -1;
    }
  sd->flash = bus_memory (XIP_BASE, sd->flash_size);
  if (!sd->flash)
    {
      snprintf (error, size, "no room for the flash");
      free (data);
      return -1;
    }
  if (data || m->flash_data)
    memcpy (sd->flash, data ? data : m->flash_data, sd->flash_size);
  else
    memset (sd->flash, 0xff, sd->flash_size);
  free (data);
  sd->flash_path = m->flash;
  bus_map (sd);

  if (m->syms)
    syms_load (sd, m->syms);

  sec_init (sd);
  periph_sys_init (sd);
  timer_init (sd);
  dma_init (sd);
  uart_init (sd);
  spi_init (sd);
  twi_init (sd);
  sport_init (sd);
  rtc_init (sd);
  usb_init (sd);
  crc_init (sd);
  rom_init (sd);
  loader_init (sd);

  if (m->events && ev_open (sd, m->events) < 0)
    {
      snprintf (error, size, "cannot write the event log %s", m->events);
      return -1;
    }
  if (m->sound && audio_record (m->sound) < 0)
    {
      snprintf (error, size, "cannot write %s", m->sound);
      return -1;
    }

  if (core_start (sd) < 0)
    {
      snprintf (error, size, "this program was built without the fast core");
      return -1;
    }
  sd->regs.syscfg = 0x30;       /* as out of reset */
  sd->regs.sp = L1S_BASE + L1S_SIZE - 16;
  sd->bf_boot_off = m->boot_offset;
  sim_keep_now ();
  if (m->script && input_script (sd, m->script) < 0)
    {
      snprintf (error, size, "cannot use the script %s", m->script);
      return -1;
    }
  sd->bf_powered = 0;
  if (m->serve)
    peer_init (sd, sd->portc2_low);
  else if (m->n_nordic || m->nordic_data)
    {
      if (nordic_setup (sd, m, error, size) < 0)         /* it powers the Blackfin through the PMIC */
        return -1;
      if (sd->nordic_alone)
        peer_alone (sd);
      if (sd->air && sd->air->begin (sd, radio_quiet))
        {
          snprintf (error, size, "the other units of this radio did not come");
          return -1;
        }
    }
  else
    {
      peer_init (sd, sd->portc2_low);
      bf_power (sd, 1);
    }
  input_init (sd);
  if (sd->halted)
    {
      snprintf (error, size, "it does not start: %s", sd->halt_reason);
      return -1;
    }
  return 0;
}

void
machine_power_cycle (bfsim_t *sd)
{
  sd->halted = 0;
  ev_line (sd, "supply off and on");
  if (sd->nrf)
    nrf_power_cycle (sd->nrf);
  else
    peer_power_cycle ();
}

void
machine_end (bfsim_t *sd)
{
  audio_end (audio_frame_at (sd->cycles));
  usb_audio_end ();
  usb_device_end ();
}
