/* The machine: what its parts share.  */
#ifndef BF_SIM_H
#define BF_SIM_H

#include <inttypes.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include "../fast/fast.h"
#include "messages.h"

#define CCLK_HZ    400000000ULL
#define SYSCLK_HZ  200000000ULL
#define SCLK0_HZ   100000000ULL
#define CYC_PER_US (CCLK_HZ / 1000000ULL)
#define US(n)  ((uint64_t)(n) * CYC_PER_US)
#define MS(n)  (US (n) * 1000ULL)
#define NS(n)  ((uint64_t)(n) * CCLK_HZ / 1000000000ULL)
#define SCLK_TO_CYC(n) ((uint64_t)(n) * (CCLK_HZ / SCLK0_HZ))

typedef struct machine bfsim_t;
typedef struct dev bfdev_t;
typedef void (*ev_fn) (bfsim_t *sd, void *arg);

typedef struct ev
{
  uint64_t when;
  ev_fn fn;
  void *arg;
  struct ev *next;
  int armed;
  /* Of an event that returns all the time and mostly finds nothing to do.  IDLE:
     as long as nothing else happens it would only come again PERIOD cycles
     later.  PASSED: it did so, the last time at LAST.  With both the fast core
     goes on without a stop for each one.  */
  uint64_t period;
  int (*idle) (void *arg);
  void (*passed) (void *arg, uint64_t last);
  int outside;                  /* only when the fast core has stopped: FN may start, reset or stop it */
  const char *name;
} ev_t;

struct dev
{
  const char *name;
  uint32_t base, size;
  uint32_t (*read) (bfdev_t *d, uint32_t off, int sz);
  void (*write) (bfdev_t *d, uint32_t off, uint32_t val, int sz);
  void *priv;
  bfsim_t *sd;
  int trace;            /* log every access */
  int narrow;           /* takes each access as it is, not merged into a word */
  uint32_t *regs;       /* backing store for stub devices */
};

/* Memory map (ADSP-BF703).  */
#define L1I_BASE 0x11A00000u
#define L1I_SIZE 0x10000u
#define L1A_BASE 0x11800000u
#define L1A_SIZE 0x8000u
#define L1B_BASE 0x11900000u
#define L1B_SIZE 0x8000u
#define L1S_BASE 0x11B00000u
#define L1S_SIZE 0x2000u
#define L2_BASE  0x08000000u
#define L2_SIZE  0x40000u
#define ROM_BASE 0x04000000u
#define ROM_SIZE 0x80000u
#define DDR_BASE 0x80000000u
#define DDR_SIZE 0x4000000u
#define XIP_BASE 0x40000000u
#define XIP_SIZE 0x8000000u
#define OTP_BASE 0x38000000u
#define OTP_SIZE 0x1000u
#define MMR_BASE 0x1FC00000u
#define MMR_END  0x20300000u
#define MMR_PAGES ((MMR_END - MMR_BASE) >> 12)

/* Address the ROM-boot emulation returns to after an INIT block ran.  */
#define LOADER_RETURN_HOOK 0x0400FFF0u
/* Where a function returns to that the program around the machine called.  */
#define CALL_RETURN_HOOK 0x0400FFE0u

/* The interrupt sources (SEC SIDs) of the hardware reference that this machine raises.  */
enum
{
  /* The numbers of the hardware reference's interrupt list.  */
  SID_SEC_ERR = 1,
  SID_CGU0_EVT = 2,
  SID_WDOG0 = 3,
  SID_TIMER0_TMR0 = 11,        /* to 18 for TMR7 */
  SID_TIMER0_STAT = 19,
  SID_PINT0 = 20,              /* to 22 for PINT2 */
  SID_DMA_ERR = 26,
  SID_SPORT0_A_STAT = 28,
  SID_SPORT0_A_DMA = 29,
  SID_SPORT0_B_STAT = 30,
  SID_SPORT0_B_DMA = 31,
  SID_SPORT1_A_STAT = 32,
  SID_SPORT1_A_DMA = 33,
  SID_SPORT1_B_STAT = 34,
  SID_SPORT1_B_DMA = 35,
  SID_SPI2_ERR = 44,
  SID_SPI2_STAT = 45,
  SID_SPI2_TXDMA = 46,
  SID_SPI2_RXDMA = 47,
  SID_UART0_STAT = 48,
  SID_UART0_TXDMA = 49,
  SID_UART0_RXDMA = 50,
  SID_UART1_STAT = 51,
  SID_UART1_TXDMA = 52,
  SID_UART1_RXDMA = 53,
  SID_MDMA0_SRC = 54,          /* DMA16 */
  SID_MDMA0_DST = 55,          /* DMA17 */
  SID_MDMA1_SRC = 56,          /* DMA18, CRC0 */
  SID_MDMA1_DST = 57,
  SID_MDMA2_SRC = 58,          /* DMA20, CRC1 */
  SID_MDMA2_DST = 59,
  SID_RTC0 = 61,
  SID_TWI0 = 62,
  SID_CRC0_DCNTEXP = 63,
  SID_CRC0_ERR = 64,
  SID_CRC1_DCNTEXP = 65,
  SID_CRC1_ERR = 66,
  SID_USB0_STAT = 77,
  SID_USB0_DATA = 78,
  SID_SYS_SOFT0 = 86,          /* to 89 */
  SID_MAX = 106
};

/* A core that a program brings along, in the place of the fast one: a second
   opinion for tests.  GET and SET copy all registers; RUN goes on until RUNNING
   is 0 or a reset is asked for.  */
struct other_core
{
  int (*start) (bfsim_t *sd);           /* -1 = it cannot */
  void (*reset) (bfsim_t *sd);          /* its events only: the registers stay */
  void (*run) (bfsim_t *sd);
  void (*get) (bfsim_t *sd, struct fast_regs *r);
  void (*set) (bfsim_t *sd, const struct fast_regs *r);
  void (*line) (bfsim_t *sd, int event, int on);
  uint32_t (*event_read) (bfsim_t *sd, uint32_t addr);          /* the event controller's registers */
  void (*event_write) (bfsim_t *sd, uint32_t addr, uint32_t val);
  void (*advance) (bfsim_t *sd, uint64_t cycles);               /* time in which it did nothing */
  int (*wakes) (bfsim_t *sd);           /* while it waits: whether an interrupt is taken now */
};

/* The chip that proves to a phone what the unit is (twi.c), for a program that
   has a model of it.  WRITE returns 0 for a byte that it does not take.  */
struct auth_chip
{
  void (*init) (bfsim_t *sd);           /* once, before the unit starts: sim_keep its state */
  void (*start) (bfsim_t *sd, int read);
  int (*write) (bfsim_t *sd, uint8_t b);
  uint8_t (*read) (bfsim_t *sd);
};

struct symtab;
struct sec;
struct loader;

struct machine
{
  struct fast_regs regs;        /* the core's registers while REGS_HERE is set; of a stopped core the PC always */
  int idle;                     /* it waits for an interrupt */

  uint8_t *l1i, *l1a, *l1b, *l1s, *l2, *rom, *ddr, *otp;
  uint8_t *flash;
  uint32_t flash_size;
  const char *flash_path;
  int flash_dirty;

  bfdev_t *page[MMR_PAGES];
  bfdev_t *devs[512];
  int ndevs;

  uint64_t cycles;
  uint64_t run_end;             /* where the fast core's run ends: what comes earlier stops it */
  ev_t *turns_of;               /* it goes on past this event (ev_t idle), NULL = it does not */
  uint64_t turns_limit;         /* ... with turns that end before this */
  ev_t *events;
  int running;
  int halted;                   /* sim_halt ended the run */
  const char *halt_reason;
  int exit_code;

  FILE *evlog;                  /* the event log, NULL when there is none */
  int ev_i2c;                   /* in it every I2C transaction too */
  int ev_nordic;                /* ... the Nordic's pins, I2C and light */
  int ev_radio;                 /* ... every packet that its radio sends and hears */

  /* options */
  int trace_mmr, trace_unknown, trace_rom, trace_irq, trace_dma, trace_i2c,
      trace_uart, trace_spi, trace_calls, trace_events;
  int trace_insn_from;          /* enable insn trace after N instructions */
  const char *trace_calls_filter; /* "A,B,C*": only these names (NULL = all) */
  uint64_t max_insns;
  uint64_t max_cycles;
  int paced;                    /* a program outside runs it piece by piece: time goes on while nothing can happen */
  int stop_on_bus_error;
  int oled_ascii;
  int portc2_low;               /* the boot key is held at the start (PORTC2 low) */
  int key_ms;                   /* ... for this long after the supply comes */
  uint16_t pin_in[3];           /* levels that the board gives to the pins of ports A to C */

  struct sec *sec;
  struct loader *ldr;
  struct symtab *syms;
  void *twi, *spi2, *uart0, *uart1, *gpt, *rtc, *usb, *crc[2];
  void *dma[22];
  void *ports;
  void *rcu;
  struct nrf *nrf;              /* Nordic companion model, NULL if disabled */
  int nrf_trace_mmr, nrf_trace_irq, nrf_trace_uart, nrf_trace_i2c, nrf_trace_insn, nrf_trace_exc;
  const char *nrf_boot;         /* bl0 | app; NULL = the slot that its first stage chooses */
  const char *nrf_watch;        /* comma-separated RAM addresses to log writes to */
  int bf_powered;               /* Blackfin rails on (always 1 without the Nordic) */
  const struct air_link *air;   /* other radios (arm/air.h), NULL = there are none */
  const struct auth_chip *auth; /* NULL = a silent one */
  uint32_t random;              /* the state of the random number units, never 0 */
  int nordic_alone;             /* a serial peer (peer.c) stands in for the Blackfin */
  uint32_t bf_boot_off;

  uint64_t bus_errors;
  uint64_t insns;
  uint64_t slept;               /* cycles in IDLE */
  uint64_t host_nordic, host_devices;   /* paced: ns of the host for the events so far, nearly */
  int reset_requested;
  int resets;                   /* since RESETS_FROM */
  uint64_t resets_from;
  uint32_t boot_offset;         /* flash offset the current boot started at */

  /* the core (core.c): the fast one, or OTHER when a program brought one */
  const struct other_core *other;
  uint32_t event_override, event_priority;      /* registers of the event controller that do nothing here */
  int plain_cycles;             /* it counts one cycle an instruction, not the pipeline's */
  struct fast *fast;
  struct fast_machine link;
  int in_core;                  /* it runs: 1 this is one of its accesses, 2 it waits between two runs (run_next) */
  uint64_t together;            /* until then runs follow each other in it */
  int regs_here;                /* REGS has the registers, not the core */
  const uint32_t *core_pc;      /* in_core 1: who makes the access */
  const uint64_t *turn_end;     /* with turns_of: where the present turn ends, after link.from */
  const uint64_t *code_pages;   /* a bit for each 4 KB with code that it has translated */

  /* for a program that drives the machine by commands */
  uint32_t stop_pc;             /* stop before this instruction; odd = nowhere */
  int stop_at_entry;            /* stop when a boot stream is loaded */
  int in_call;                  /* an exception ends the call */
  int note_writes;              /* tell NOTE_WRITE where the core writes */
  void (*note_write) (bfsim_t *sd, uint32_t addr, int sz);
  const char *(*mmr_name) (uint32_t addr);      /* for the traces, or NULL */
  struct cost **profile;        /* what each instruction took: a table for each 64 KB, NULL = off */
  uint32_t profile_of;          /* ... from the start of the function there to its return only; 0 = always */
  uint64_t flash_erase, flash_program;  /* how long each keeps the flash busy, in cycles; 0 until a script says so */
  int noise;                    /* of a thousand bytes between the two chips so many are damaged */
  uint64_t noise_state;
};

/* events.c */
typedef struct { uint8_t buf[256]; uint32_t n; uint64_t start, last; } ev_run_t;
int ev_open (bfsim_t *sd, const char *path);
void ev_line (bfsim_t *sd, const char *fmt, ...) PRINTF_LIKE (2, 3);
void ev_hex (bfsim_t *sd, uint64_t when, const char *head, const uint8_t *p, uint32_t n);
void ev_run_byte (bfsim_t *sd, ev_run_t *r, const char *head, uint8_t b);
void ev_run_end (bfsim_t *sd, ev_run_t *r, const char *head);

/* sim.c */
void sched_at (bfsim_t *sd, ev_t *ev, uint64_t when);
void sched_in (bfsim_t *sd, ev_t *ev, uint64_t delta);
void sched_cancel (bfsim_t *sd, ev_t *ev);
void sched_run_due (bfsim_t *sd);
void sched_run_first (bfsim_t *sd);     /* the first one, which is due */
bfdev_t *dev_add (bfsim_t *sd, const char *name, uint32_t base, uint32_t size,
                uint32_t (*read) (bfdev_t *, uint32_t, int),
                void (*write) (bfdev_t *, uint32_t, uint32_t, int), void *priv);
bfdev_t *dev_stub (bfsim_t *sd, const char *name, uint32_t base, uint32_t size);
uint32_t stub_read (bfdev_t *d, uint32_t off, int sz);
void stub_write (bfdev_t *d, uint32_t off, uint32_t val, int sz);
void sim_log (bfsim_t *sd, const char *fmt, ...) PRINTF_LIKE (2, 3);
/* The run cannot go on.  This comes back: the caller leaves its work, and the
   loop of the run ends.  */
void sim_halt (bfsim_t *sd, const char *why);
void sim_request_reset (bfsim_t *sd, const char *why);
uint32_t sim_pc (bfsim_t *sd);
uint64_t host_time (void);        /* ns */
#define KEEP_RESET 0              /* put back at every reset of the chip */
#define KEEP_POWER 1              /* only when the supply goes off */
void sim_keep (void *state, size_t size, int what);
void sim_keep_now (void);
void sim_reset_state (bfsim_t *sd, int what);
void rcu_reset_reason (bfsim_t *sd, int software);
void bf_power (bfsim_t *sd, int on);
void bf_boot_key (bfsim_t *sd, int level);

/* bus.c */
int bus_init (bfsim_t *sd);
void bus_map (bfsim_t *sd);     /* when the flash is there too */
uint8_t *bus_memory (uint32_t base, uint32_t size);   /* zeroed, where BASE is for the fast core; NULL = no room */
uint8_t *bus_ptr (bfsim_t *sd, uint32_t addr, uint32_t len);
uint8_t *bus_ram (bfsim_t *sd, uint32_t addr, uint32_t len);
void bus_nothing (bfsim_t *sd, uint32_t addr, int sz, int write, uint32_t val);       /* an access to where nothing is */
/* Host pages of what can be read: memory, ROM and the flash window.  */
#define BUS_PAGE 0x1000u
extern uint8_t *bus_pages[1 << 20];
void core_wrote (bfsim_t *sd, uint32_t addr, uint32_t len);
/* Everything but the core that writes to RAM or to the flash calls this: the
   fast core may have translated what was there.  */
static inline void
bus_wrote (bfsim_t *sd, uint32_t addr, uint32_t len)
{
  if (sd->code_pages)
    core_wrote (sd, addr, len);
}
uint32_t bus_read (bfsim_t *sd, uint32_t addr, int sz);
void bus_write (bfsim_t *sd, uint32_t addr, uint32_t val, int sz);
uint32_t mmr_read (bfsim_t *sd, uint32_t addr, int sz);
void mmr_write (bfsim_t *sd, uint32_t addr, uint32_t val, int sz);
/* 0, or -1 when they ended where there is no memory */
int bus_write_block (bfsim_t *sd, uint32_t addr, const void *src, uint32_t len);
int bus_fill (bfsim_t *sd, uint32_t addr, uint32_t val, uint32_t len);
uint32_t bus_strlen (bfsim_t *sd, uint32_t addr);
void bus_read_str (bfsim_t *sd, uint32_t addr, char *dst, size_t max);

/* trace.c */
int syms_load (bfsim_t *sd, const char *path);
void syms_select (bfsim_t *sd, const char *tag);
void syms_autoselect (bfsim_t *sd, uint32_t flash_off);
const char *sym_lookup (bfsim_t *sd, uint32_t addr, uint32_t *off);
const char *sym_str (bfsim_t *sd, uint32_t addr);   /* "name+0x12" in static buf */
uint32_t sym_addr (bfsim_t *sd, const char *name);
void trace_call_hook (bfsim_t *sd, uint32_t pc, const uint32_t *r);     /* R: R0 and up */
int trace_call_entries (bfsim_t *sd, const uint32_t **entries);

/* core.c: the core in this machine */
enum { EVENT_CORE_TIMER = 6, EVENT_SEC = 11 };
int core_start (bfsim_t *sd);     /* -1 when there is none */
void core_reset (bfsim_t *sd);
void core_line (bfsim_t *sd, int event, int on);
void core_regs_here (bfsim_t *sd);        /* REGS is right after this, and may be changed */
void core_give_regs (bfsim_t *sd);        /* ... and the core has it again */
void core_advance (bfsim_t *sd, uint64_t cycles);         /* its own counter goes on while it does nothing */
uint32_t core_event_read (bfsim_t *sd, uint32_t addr);
void core_event_write (bfsim_t *sd, uint32_t addr, uint32_t val);
uint32_t core_swap_mask (bfsim_t *sd, uint32_t mask);     /* of the interrupts; the mask before */
const char *core_exception_name (uint32_t cause);
enum fast_end core_run (bfsim_t *sd, struct fast_turns *turns, struct fast_stop *stop);
struct cost { uint32_t cycles, times; };
struct cost *cost_of (bfsim_t *sd, uint32_t pc);        /* with a profile only */
void core_watch (bfsim_t *sd);            /* before the first run: what the options ask to see */

/* sec.c */
void sec_init (bfsim_t *sd);
void sec_assert (bfsim_t *sd, int sid, int level);
void sec_assert_line (bfsim_t *sd, int sid, int line, int level);
void sec_pulse (bfsim_t *sd, int sid);
uint32_t sec_cec_sid_read (bfsim_t *sd);
void sec_cec_sid_write (bfsim_t *sd, uint32_t val);

/* peripherals */
void periph_sys_init (bfsim_t *sd);
void timer_init (bfsim_t *sd);
void dma_init (bfsim_t *sd);
void uart_init (bfsim_t *sd);
void spi_init (bfsim_t *sd);
void twi_init (bfsim_t *sd);
void sport_init (bfsim_t *sd);
void rtc_init (bfsim_t *sd);
void usb_init (bfsim_t *sd);
void pkte_init (bfsim_t *sd);
void crc_init (bfsim_t *sd);
void uart_inject_rx (bfsim_t *sd, int idx, uint8_t b);     /* byte arriving at UARTn RX */
void uart_inject_tx (bfsim_t *sd, int idx, uint8_t b);     /* byte leaving UARTn */
void uart_set_tx_hook (bfsim_t *sd, int idx, void (*fn) (bfsim_t *, uint8_t));
void gpio_set_input (bfsim_t *sd, int port, int pin, int level);
void twi_mux_reset (bfsim_t *sd);
/* A plug in the CUE (codec) or AUX (second converter) jack: those the
   Blackfin finds itself.  */
enum { TWI_JACK_CUE, TWI_JACK_AUX };
void twi_jack (bfsim_t *sd, int which, int in, int mic);
/* What the display shows, 1 = lit, by rows: 1 when it is switched on.  */
int twi_picture (bfsim_t *sd, uint8_t pixel[64][48], int *contrast);
/* The level of an output of LED driver 0 or 1, 0 while it stands still.  */
int twi_led (bfsim_t *sd, int chip, int output);
int gpio_pin_read (bfsim_t *sd, int port, int pin);

/* dma.c: peripheral side */
int dma_pull (bfsim_t *sd, int ch, uint32_t *word);   /* mem->periph, 1 if data */
int dma_push (bfsim_t *sd, int ch, uint32_t word);    /* periph->mem, 1 if accepted */
int dma_active (bfsim_t *sd, int ch);
int dma_enabled (bfsim_t *sd, int ch);
void dma_on_start (bfsim_t *sd, int ch, void (*fn) (bfsim_t *, int ch));
void dma_mdma_kick (bfsim_t *sd, int srcch);      /* (re)try running a memory DMA stream */
/* crc.c: engine in the MDMA data path */
int crc_opmode (void *crc);                           /* 0 when disabled */
uint32_t crc_fillval (void *crc);
uint32_t crc_feed (void *crc, uint32_t word);         /* returns what a copy writes for it */

/* rom.c */
void rom_init (bfsim_t *sd);
void rom_dispatch (bfsim_t *sd, uint32_t pc);
int rom_plain (bfsim_t *sd, uint32_t pc, uint32_t *r);

/* loader.c */
void loader_init (bfsim_t *sd);
void loader_boot (bfsim_t *sd, uint32_t flash_off);
void loader_hook (bfsim_t *sd);   /* PC reached LOADER_RETURN_HOOK */
int loader_busy (bfsim_t *sd);

/* peer.c: the Nordic's side of the serial link when the Nordic is not emulated */
void peer_init (bfsim_t *sd, int dfu);
void peer_send (bfsim_t *sd, uint64_t delay, uint8_t id, const uint8_t *data, int len);
void peer_wire (const uint8_t *bytes, int len);
void peer_ask (bfsim_t *sd, int node, uint8_t id, const uint8_t *data, int len);   /* node 0: the Nordic */
void peer_alone (bfsim_t *sd);              /* ... and the other way round: the Blackfin's side */
void peer_button (int index, int down);
void peer_jack (int index, int in);
void peer_knobs (void);
void peer_encoder (int steps, int speed);
void peer_battery (void);
void peer_switch (int on);
void peer_power_cycle (void);

/* audio.c: what the converters hear and play, slot by slot.  Frame N of the
   48 kHz clock starts at audio_frame_time (N).  */
enum { AUDIO_OUTS = 6, AUDIO_INS = 13, AUDIO_MIC = 12 };
int audio_record (const char *path);                  /* the outputs go to a WAV file */
void audio_out (uint64_t frame, const uint32_t *slots, int n);
uint32_t audio_in (uint64_t frame, int slot);
/* From FRAME on, which may be a few to come: */
void audio_tone (uint64_t frame, int slot, double hz, double db);     /* hz 0 = a constant level */
int audio_wave (uint64_t frame, int first, int n, const char *path);  /* a WAV file from now on */
void audio_silence (uint64_t frame, int slot);
void audio_end (uint64_t frames);
/* For a window: the outputs as they are played, and samples from outside.  */
void audio_live (int on);
unsigned audio_take (bfsim_t *sd, float *frames, unsigned most);
void audio_give (bfsim_t *sd, int first, int channels, const float *frames, unsigned n);
uint64_t audio_frame_time (uint64_t frame);
uint64_t audio_frame_at (uint64_t cycles);
void audio_first_frame (int cycles);    /* a frame is to begin so long after the first port is switched on */
void audio_started (uint64_t now);      /* it is */

/* input.c: keys, knobs, jacks, supply */
int input_script (bfsim_t *sd, const char *path);
void input_init (bfsim_t *sd);
int input_do (bfsim_t *sd, const char *action);       /* a script line's action, now; -1 = not understood */
void input_button (bfsim_t *sd, int index, int down);
void input_knob (bfsim_t *sd, int index, int value);   /* as in g_input.knob */
void input_turn (bfsim_t *sd, int counts);             /* the encoder, 1024 to a turn */
int input_angle (void);           /* counts that the encoder has been turned */
void input_jack (bfsim_t *sd, int index, int in);      /* 0-6 as in g_input.jack, 7 cue, 8 aux, 9 cue with a microphone */
void input_switch (bfsim_t *sd, int on);
void input_battery (bfsim_t *sd, int percent, int temp, int milliamp, int millivolt);
struct input
{
  uint8_t button[12];           /* 1 = down */
  uint8_t jack[7];              /* 1 = in; 6 = main */
  uint8_t knob[24];             /* as in message 0x5a */
  int steps;                    /* encoder: total steps, clockwise positive */
  int percent, temp, milliamp, millivolt;
  int supply;                   /* external supply (USB) */
  int power_switch;             /* 1 = on */
};
extern struct input g_input;

/* run.c */
void sim_run (bfsim_t *sd);
int run_next (bfsim_t *sd, struct fast_turns *turns);   /* for core.c */
void run_in_rom (bfsim_t *sd, uint32_t pc);     /* for struct other_core: the PC is in the ROM and the registers are here */
void run_wait (bfsim_t *sd);                    /* ... and the core waits or has no supply */
extern volatile int g_stop;       /* set by SIGINT */

#endif
