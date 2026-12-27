/* The parts of the Nordic model that its files share (nrf52.c, radio.c,
   radio_crypt.c).  */
#ifndef NRF52_PARTS_H
#define NRF52_PARTS_H
#include "../sys/sim.h"
#include "armv7m.h"

#define NRF_RAM_SIZE   0x40000

/* ---------------- generic Nordic peripheral ---------------- */

typedef struct nperiph nperiph_t;
struct nperiph
{
  const char *name;
  uint32_t base;
  int irq;                 /* -1 none */
  uint32_t regs[0x400];    /* 4 KiB register image */
  void (*task) (nperiph_t *p, uint32_t off);              /* TASKS_* written with 1 */
  void (*write) (nperiph_t *p, uint32_t off, uint32_t val); /* other writes (after store) */
  uint32_t (*read) (nperiph_t *p, uint32_t off, uint32_t stored);
  void *priv;
  struct nrf *n;
};

struct nrf
{
  bfsim_t *sd;
  armcpu_t cpu;
  uint8_t *flash, *ram;
  uint32_t ficr[0x400], uicr[0x400];
  nperiph_t *periph[0x60];      /* by (addr - 0x40000000) >> 12 */
  nperiph_t *gpio0, *gpio1;
  nperiph_t *clock, *uarte0, *twim0, *spim2, *saadc, *timer[5], *rtc[3], *wdt, *rng, *temp, *nvmc, *ppi, *gpiote, *egu[6], *pwm0, *radio, *ecb, *ccm, *usbd;
  uint32_t gpio_in[2];          /* external pin levels */
  uint32_t gpio_out_prev[2];
  int nvmc_wen;
  uint32_t reset_reason;        /* RESETREAS */
  uint32_t vector_table;
  uint32_t watch[8];
  int nwatch;
  ev_t run_ev;
  uint64_t armcyc_base;
  int trace_mmr, trace_irq, trace_uart, trace_i2c;
  /* host links */
  void (*uart_tx) (bfsim_t *sd, uint8_t b);     /* UARTE0 -> Blackfin UART1 */
  void (*p022_changed) (bfsim_t *sd, int level);
  void (*rails_changed) (bfsim_t *sd, int on);
  uint16_t adc[24];             /* knobs and faders: converter channel * 8 + multiplexer input */
  int angle;                    /* of the encoder, 0..1023 */
  int supply;                   /* 5 V at the socket: what the pin says */
  int bare_supply, socket_supply, power_switch;
  int rails_on;
  const char *halt;
  uint64_t bus_errors;
  int ppi_chain;                /* events that this one led to so far, 0 outside of one */
  uint32_t drive_shown[2], level_shown[2];     /* of the outputs, in the event log */
  uint32_t stored_from, stored_to;             /* words written since the last erase or mode change */
  char i2c_line[1024];                         /* the transaction so far, for the event log */
  /* i2c */
  struct ni2c_dev *i2c[16];
  int ni2c;
};

/* Raise EVENTS_<x> (offset 0x100..0x17c): interrupt and PPI follow.  */
void nrf_event (nperiph_t *p, uint32_t ev_off);
int dma_reaches (nperiph_t *p, uint32_t ptr, uint32_t len);
int is_enabled (nperiph_t *p, uint32_t value);

static inline uint8_t *
nrf_ram_at (struct nrf *n, uint32_t addr)
{
  return n->ram + (addr - 0x20000000);
}

/* radio.c */
void radio_make (nperiph_t *p);
void radio_stop (nperiph_t *p);
void radio_reset (nperiph_t *p);
int radio_receiving_to (nperiph_t *p, uint32_t ptr);     /* a packet is coming in there */

/* radio_crypt.c */
void crypt_make (nperiph_t *ecb, nperiph_t *ccm);
void crypt_stop (nperiph_t *ecb, nperiph_t *ccm);
void crypt_radio_end (struct nrf *n);                     /* the packet is in, or ended */
void aes128 (const uint8_t key[16], const uint8_t in[16], uint8_t out[16]);

#endif
