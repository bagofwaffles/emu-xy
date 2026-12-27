/* UART0/UART1 (0x2005F000 / 0x2005F400) with DMA channels 10/11 and 12/13.
   UART1 is the link to the Nordic (1 Mbaud).  */
#include "sim.h"

#define RXFIFO 16

struct uart
{
  bfsim_t *sd;
  int idx;
  uint32_t ctl, stat, scr, clk, imsk, rbr, thr, txcnt;
  uint8_t rxq[RXFIFO];
  int rxh, rxt, rxn;
  int tx_busy;             /* a byte is being shifted out */
  int tx_dma_ch, rx_dma_ch;
  int sid_tx, sid_rx, sid_stat;
  ev_t tx_ev;
  uint64_t tx_bytes, rx_bytes;
  ev_run_t ev_tx, ev_rx;
};

/* What listens at the TXD pins: outside of struct uart, which a reset puts
   back.  */
static void (*tx_hooks[2]) (bfsim_t *, uint8_t);

#define CTL_EN   (1u << 0)
#define STAT_DR   (1u << 0)
#define STAT_OE   (1u << 1)
#define STAT_THRE (1u << 5)
#define STAT_TEMT (1u << 7)
#define STAT_TFI  (1u << 8)
#define STAT_RFCS (1u << 17)
#define IMSK_ERBFI (1u << 0)
#define IMSK_ETBEI (1u << 1)
#define IMSK_ELSI  (1u << 2)
#define IMSK_EDTPTI (1u << 4)
#define IMSK_ETFI  (1u << 5)
#define IMSK_ERFCI (1u << 6)

static uint64_t
uart_byte_cycles (struct uart *u)
{
  /* CLK: divisor in bits 0-15, EDBO bit 31 (divide by 1 instead of 16) */
  uint32_t div = u->clk & 0xffff;
  uint64_t bit_hz;
  if (!div)
    div = 1;
  bit_hz = (u->clk & 0x80000000u) ? SCLK0_HZ / div : SCLK0_HZ / (16 * div);
  if (!bit_hz)
    bit_hz = 1;
  return CCLK_HZ * 10 / bit_hz;
}

static void
uart_update_irq (struct uart *u)
{
  int tx = 0, rx = 0, st = 0;
  if ((u->imsk & IMSK_ETBEI) && (u->stat & STAT_THRE) && !dma_enabled (u->sd, u->tx_dma_ch))
    tx = 1;
  if ((u->imsk & IMSK_ERBFI) && (u->stat & STAT_DR) && !dma_enabled (u->sd, u->rx_dma_ch))
    rx = 1;
  /* line status, transmission finished etc. go to the STATUS interrupt */
  if ((u->imsk & IMSK_ELSI) && (u->stat & (STAT_OE | 0xe)))
    st = 1;
  if ((u->imsk & IMSK_ETFI) && (u->stat & STAT_TFI))
    st = 1;
  sec_assert_line (u->sd, u->sid_tx, 1, tx);
  sec_assert_line (u->sd, u->sid_rx, 1, rx);
  sec_assert_line (u->sd, u->sid_stat, 1, st);
}

static void
uart_tx_byte (struct uart *u, uint8_t b)
{
  bfsim_t *sd = u->sd;
  u->tx_bytes++;
  ev_run_byte (sd, &u->ev_tx, u->idx ? "uart1 >" : "uart0 >", b);
  if (sd->trace_uart)
    sim_log (sd, "UART%d TX %02x", u->idx, b);
  if (tx_hooks[u == sd->uart1])
    tx_hooks[u == sd->uart1] (sd, b);
}

/* Try to start the next byte (DMA-fed).  Returns 1 if a byte is now in flight.  */
static int
uart_tx_next (bfsim_t *sd, struct uart *u)
{
  uint32_t w;
  if (dma_active (sd, u->tx_dma_ch) && dma_pull (sd, u->tx_dma_ch, &w))
    {
      u->tx_busy = 1;
      u->stat &= ~(STAT_THRE | STAT_TEMT);
      uart_tx_byte (u, w & 0xff);
      sched_in (sd, &u->tx_ev, uart_byte_cycles (u));
      return 1;
    }
  return 0;
}

/* A byte finished shifting out.  */
static void
uart_tx_done (bfsim_t *sd, void *arg)
{
  struct uart *u = arg;
  u->tx_busy = 0;
  if (uart_tx_next (sd, u))
    return;
  /* transmitter idle: TFI = a transmission really finished */
  u->stat |= STAT_THRE | STAT_TEMT | STAT_TFI;
  uart_update_irq (u);
}

static void
uart_kick_tx (struct uart *u)
{
  if (!u->tx_busy && (u->ctl & CTL_EN))
    {
      if (!uart_tx_next (u->sd, u))
        u->stat |= STAT_THRE | STAT_TEMT;
      uart_update_irq (u);
    }
}

static void
uart_dma_kick (bfsim_t *sd, int ch)
{
  struct uart *u = (ch < 12) ? sd->uart0 : sd->uart1;
  if (ch == u->tx_dma_ch)
    uart_kick_tx (u);
}

/* Deliver one received byte into the UART (from the host link).  */
static void
uart_rx_byte (struct uart *u, uint8_t b)
{
  bfsim_t *sd = u->sd;
  u->rx_bytes++;
  ev_run_byte (sd, &u->ev_rx, u->idx ? "uart1 <" : "uart0 <", b);
  if (sd->trace_uart)
    sim_log (sd, "UART%d RX %02x", u->idx, b);
  if (dma_active (sd, u->rx_dma_ch))
    {
      dma_push (sd, u->rx_dma_ch, b);
      return;
    }
  if (u->rxn == RXFIFO)
    {
      u->stat |= STAT_OE;
      ev_line (sd, "uart%d overrun", u->idx);
      uart_update_irq (u);
      return;
    }
  u->rxq[u->rxt] = b;
  u->rxt = (u->rxt + 1) % RXFIFO;
  u->rxn++;
  u->stat |= STAT_DR;
  uart_update_irq (u);
}

void
uart_inject_rx (bfsim_t *sd, int idx, uint8_t b)
{
  uart_rx_byte (idx ? sd->uart1 : sd->uart0, b);
}

/* A byte on the line towards the other chip that this one did not send.  */
void
uart_inject_tx (bfsim_t *sd, int idx, uint8_t b)
{
  uart_tx_byte (idx ? sd->uart1 : sd->uart0, b);
}

void
uart_set_tx_hook (bfsim_t *sd, int idx, void (*fn) (bfsim_t *, uint8_t))
{
  (void)sd;
  tx_hooks[idx] = fn;
}

static uint32_t
uart_read (bfdev_t *d, uint32_t off, int sz)
{
  struct uart *u = d->priv;
  (void)sz;
  switch (off)
    {
    case 0x04: return u->ctl;
    case 0x08: return u->stat | (u->rxn ? STAT_DR : 0);
    case 0x0c: return u->scr;
    case 0x10: return u->clk;
    case 0x14: return u->imsk;
    case 0x20:
      {
        uint32_t b = 0;
        if (u->rxn)
          {
            b = u->rxq[u->rxh];
            u->rxh = (u->rxh + 1) % RXFIFO;
            u->rxn--;
          }
        if (!u->rxn)
          u->stat &= ~STAT_DR;
        uart_update_irq (u);
        return b;
      }
    case 0x24: return u->thr;
    case 0x28: return 0;
    case 0x2c: return u->tx_busy ? 0 : 0;   /* TSR */
    case 0x30: return 0;
    case 0x34: return u->txcnt;
    case 0x38: return u->rxn;
    }
  return 0;
}

static void
uart_write (bfdev_t *d, uint32_t off, uint32_t val, int sz)
{
  struct uart *u = d->priv;
  (void)sz;
  switch (off)
    {
    case 0x04:
      u->ctl = val;
      if (val & CTL_EN)
        {
          u->stat |= STAT_THRE | STAT_TEMT;
          uart_kick_tx (u);
        }
      uart_update_irq (u);
      break;
    case 0x08:
      u->stat &= ~(val & (STAT_OE | 0xe | STAT_TFI));    /* W1C */
      uart_update_irq (u);
      break;
    case 0x0c: u->scr = val; break;
    case 0x10: u->clk = val; break;
    case 0x14: u->imsk = val; uart_update_irq (u); break;
    case 0x18: u->imsk |= val; uart_update_irq (u); break;
    case 0x1c: u->imsk &= ~val; uart_update_irq (u); break;
    case 0x24:
      u->thr = val & 0xff;
      u->txcnt++;
      if (u->tx_busy)
        {
          /* Only one holding register: a second write overwrites.  */
          u->stat &= ~STAT_THRE;
        }
      else if (u->ctl & CTL_EN)
        {
          u->tx_busy = 1;
          u->stat &= ~(STAT_THRE | STAT_TEMT | STAT_TFI);
          uart_tx_byte (u, u->thr);
          sched_in (d->sd, &u->tx_ev, uart_byte_cycles (u));
          uart_update_irq (u);
        }
      break;
    case 0x34: u->txcnt = val; break;
    }
}

static struct uart *
uart_new (bfsim_t *sd, int idx, uint32_t base, int txch, int rxch, int sid_tx, int sid_rx, int sid_stat)
{
  struct uart *u = calloc (1, sizeof *u);
  u->sd = sd;
  u->idx = idx;
  u->tx_dma_ch = txch;
  u->rx_dma_ch = rxch;
  u->sid_tx = sid_tx;
  u->sid_rx = sid_rx;
  u->sid_stat = sid_stat;
  u->stat = STAT_THRE | STAT_TEMT;
  u->clk = 0x0001;
  u->tx_ev.fn = uart_tx_done; u->tx_ev.arg = u; u->tx_ev.name = "uart-tx";
  dev_add (sd, idx ? "UART1" : "UART0", base, 0x400, uart_read, uart_write, u);
  dma_on_start (sd, txch, uart_dma_kick);
  sim_keep (u, sizeof *u, KEEP_RESET);
  return u;
}

void
uart_init (bfsim_t *sd)
{
  sd->uart0 = uart_new (sd, 0, 0x2005F000, 10, 11, SID_UART0_TXDMA, SID_UART0_RXDMA, SID_UART0_STAT);
  sd->uart1 = uart_new (sd, 1, 0x2005F400, 12, 13, SID_UART1_TXDMA, SID_UART1_RXDMA, SID_UART1_STAT);
}
