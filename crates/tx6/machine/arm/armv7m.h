/* ARMv7-M (Cortex-M4F) interpreter for the TX-6 emulator's nRF52840 side.  */
#ifndef ARMV7M_H
#define ARMV7M_H

#include <stdint.h>
#include <stdbool.h>

#define ARM_NUM_IRQ 48        /* the external interrupts of the nRF52840 */
#define ARM_NUM_EXC (16 + ARM_NUM_IRQ)

typedef struct armcpu armcpu_t;

struct armcpu
{
  uint32_t r[16];             /* r13 = current SP */
  uint32_t msp, psp;
  uint32_t xpsr;              /* N Z C V Q, GE, IT/ICI, T, IPSR */
  uint32_t primask, faultmask, basepri, control;
  uint32_t s[32];             /* FP single registers (bit patterns) */
  uint32_t fpscr;
  uint32_t vtor;
  uint32_t aircr, scr, ccr, shcsr, cfsr, hfsr, fpccr, cpacr;
  uint8_t prio[ARM_NUM_EXC];  /* 0 = highest; system exceptions fixed */
  /* a bit for each exception: */
  uint64_t enabled, pending, active;
  uint64_t irq_level;         /* external level inputs */
  int look;                   /* one of these has changed, or a mask: see whether an exception can be taken */
  /* SysTick */
  uint32_t syst_csr, syst_rvr, syst_cvr;
  uint64_t syst_last;
  int sleeping;               /* WFI/WFE executed */
  int event_reg;
  int halted;
  const char *halt_reason;
  int fetch_failed;             /* this instruction could not be read */
  int in_it;                    /* this instruction is in an IT block */
  uint64_t cycles, insns;
  int trace;                  /* print instructions */
  int trace_exc;
  /* The memories that the core reaches itself; NULL = by way of the functions.
     Writes to flash always go there.  */
  const uint8_t *flash;       /* at address 0 */
  uint8_t *ram;               /* at 0x20000000 */
  uint8_t *ram_w;             /* the same for writes, NULL when somebody watches them */
  uint32_t flash_size, ram_size;
  struct arm_op *ops;           /* what was worked out of the instructions in flash, one for each half word */
  /* everything else */
  void *ctx;
  uint32_t (*read) (void *ctx, uint32_t addr, int sz, int *fault);
  void (*write) (void *ctx, uint32_t addr, uint32_t val, int sz, int *fault);
  uint16_t (*fetch16) (void *ctx, uint32_t addr, int *fault);
  const char *(*sym) (void *ctx, uint32_t addr);
  /* IT block state is in xpsr; remember if the last insn was IT */
};

void arm_reset (armcpu_t *cpu, uint32_t vector_table);
void arm_run (armcpu_t *cpu, uint64_t until);           /* until so many cycles are done; asleep, time goes by */
void arm_flash_changed (armcpu_t *cpu, uint32_t from, uint32_t size);   /* somebody wrote it: no old instructions */
void arm_irq_set (armcpu_t *cpu, int irq, int level);   /* external IRQ line */
void arm_irq_pulse (armcpu_t *cpu, int irq);
int arm_irq_pending_any (armcpu_t *cpu);
int arm_wakeup_pending (armcpu_t *cpu);
/* System control space (0xE000E000..0xE000EFFF) */
uint32_t arm_scs_read (armcpu_t *cpu, uint32_t off, int sz);
void arm_scs_write (armcpu_t *cpu, uint32_t off, uint32_t val, int sz);
void arm_set_pending (armcpu_t *cpu, int exc);
void arm_systick_tick (armcpu_t *cpu, uint64_t cycles_now);
int arm_systick_on (const armcpu_t *cpu);
const char *arm_regs_str (armcpu_t *cpu);
void arm_dump (armcpu_t *cpu);

#define EXC_RESET 1
#define EXC_NMI 2
#define EXC_HARDFAULT 3
#define EXC_MEMMANAGE 4
#define EXC_BUSFAULT 5
#define EXC_USAGEFAULT 6
#define EXC_SVC 11
#define EXC_DEBUGMON 12
#define EXC_PENDSV 14
#define EXC_SYSTICK 15

#endif
