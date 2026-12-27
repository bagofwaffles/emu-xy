#ifndef NRF52_H
#define NRF52_H
#include "../sys/sim.h"
#include "armv7m.h"

struct nrf;
struct nrf *nrf_create (bfsim_t *sd);
int nrf_flash_blank (struct nrf *n, uint32_t addr);
int nrf_load_image (struct nrf *n, const char *path, uint32_t addr);
#define NRF_FLASH_SIZE 0x100000
void nrf_start (struct nrf *n, uint32_t vector_table);  /* 0 = as the first stage chooses */
void nrf_power_cycle (struct nrf *n);                          /* the supply off and on */
void nrf_light (struct nrf *n, uint8_t color[3]);              /* at the power switch: red, green, blue */
armcpu_t *nrf_cpu (struct nrf *n);
void nrf_set_trace (struct nrf *n, int mmr, int irq, int uart, int i2c, int insn, int exc);
void nrf_set_uart_tx (struct nrf *n, void (*fn) (bfsim_t *, uint8_t));
void nrf_set_p022_hook (struct nrf *n, void (*fn) (bfsim_t *, int));
void nrf_uarte_rx_byte (struct nrf *n, uint8_t b);
void nrf_set_pin (struct nrf *n, int port, int pin, int level);
const char *nrf_halt_reason (struct nrf *n);
void nrf_set_rails_hook (struct nrf *n, void (*fn) (bfsim_t *, int));
void nrf_poke_flash (struct nrf *n, uint32_t addr, const void *data, uint32_t len);
uint8_t *nrf_flash (struct nrf *n);
int nrf_p022_level (struct nrf *n);
uint64_t radio_quiet (bfsim_t *sd);                              /* radio.c, for air_link.begin */
void nrf_add_watch (struct nrf *n, uint32_t addr);
/* The controls (sys/input.c).  */
void nrf_input_button (struct nrf *n, int index, int down);
void nrf_input_jack (struct nrf *n, int index, int in);
void nrf_input_knob (struct nrf *n, int index, int value);     /* 0..255 as in message 0x5a */
void nrf_input_angle (struct nrf *n, int counts);              /* clockwise, 1024 to a turn */
void nrf_input_battery (struct nrf *n, int percent, int temp, int milliamp, int millivolt);
void nrf_input_supply (struct nrf *n, int supply, int power_switch);
void nrf_input_socket (struct nrf *n, int there);
void nrf_gpio_set_input (struct nrf *n, int port, int pin, int level);
/* trace.c: switch the active symbol set to the Nordic one and back */
void symtab_select_nrf (bfsim_t *sd, int on);

#endif
