# TWI0 and the I2C devices (`devices::twi`)

**HRM:** Rev 1.0 chapter 26, "Two-Wire Interface (TWI)"; addresses Table A-74 (p. 2207), every
offset the driver uses confirmed (`TWI0` at `0x2004a000`, 16-bit registers); source `TWI0_DATA`
62 = `0x3e`, level (Tables 26-2, 8-2). Fields confirmed (controller only): `CLKDIV` 26-7 (CLKHI
15:8, CLKLO 7:0), `CTL` 26-8 (PRESCALE 6:0, EN 7, SCCB 9), `FIFOCTL` 26-9 (TXFLUSH 0, RXFLUSH 1,
TXILEN 2, RXILEN 3), `FIFOSTAT` 26-10 (TXSTAT 1:0, RXSTAT 3:2, R/NW: 0 empty, 1 one byte, 3
full), `ISTAT` 26-12 (all R/W1C: MCOMP 4, MERR 5, TXSERV 6, RXSERV 7), `MSTRCTL` 26-14 (EN 0
self-clearing at the end of a transfer or an error, DIR 2 with 1 = master receive, FAST 3, STOP
4, RSTART 5, DCNT 13:6 counting down, `0xff` = no count), `MSTRSTAT` 26-15 (MPROG 0 and BUSBUSY
8 R/NW; LOSTARB 1, ANAK 2, DNAK 3, BUFRDERR 4, BUFWRERR 5 R/W1C). The family names the driver
uses are the HRM's (MEN = EN, MDIR = DIR, TWIEN = `CTL.EN`). 

**Modelled:** `CLKDIV`, `CTL` (PRESCALE, TWIEN), `MSTRCTL` (MEN, MDIR, FAST, STOP, RSTART,
DCNT, which counts down per byte, a NAK'ed byte counted; `0xff` = until STOP), `MSTRSTAT`
(MPROG, ANAK, DNAK, BUSBUSY; write-one-to-clear), `MSTRADDR`, `ISTAT` (MCOMP, MERR, TXSERV, RXSERV; write-one-to-clear), `IMSK`, `FIFOCTL`
(flushes), `FIFOSTAT`, `TXDATA8`/`16`, `RXDATA8`/`16`, 2-byte FIFOs; a transfer as events at
`9 × (CLKHI + CLKLO)` periods of `SCLK0 / PRESCALE` per byte; a repeated start when RSTART is
set (the device keeps its register pointer); the source as a level; traces `twi start <addr>
read|write dcnt <n>`, `twi done <addr> <n> bytes`, `twi nak <addr>`.

The devices (`I2cDevice`), with the wire formats the OS's drivers use: `Codec` `0x1a` (4-byte
address, 2- or 4-byte data, MSB first; register 0 reads `0x6360` and a write to it resets;
`0x1880`/`0x1980` read with bit 7 set; the registers live in the shared `sport::CodecPort`),
`ClassD` `0x38` (2-byte address, 1 byte; `0x24ff` the id; `0x2005`–`0x2007` = 0 unless
injected; "The class-D amplifier" below), `Cs43131` `0x33` (3 address bytes, a zero, 1 byte; `0x0f0003` bit 1 set),
`ByteRegs` `0x3e` (1-byte address), `CvDac` `0x48` (command + 2 bytes, recorded). An address
with no device NAKs (MERR + ANAK).

**The class-D amplifier.** On the board the amplifier's enable (PA11) and interrupt (PA15) are
wired (`Twi::wire_class_d`) with `[strict] irq_idle_high`, the default; without the key it is a store
of registers with the id `0x41`, whose lines do nothing. Wired, it does what a unit's did on
2026-12-24 ([gpio.md](gpio.md), "The slave's audio interrupt lines"):

- `0x24ff` reads `0x42` (the OS takes `0x41` to `0x43`) and `0x2011` reads 1 by default; every
  other register reads 0 until written, as before (on the unit `0x2002` to `0x2007` and `0x23ff`
  read 0).
- The enable low resets the registers to those defaults. Whether the chip acknowledges its address
  then was not tried: the model does, and drops what is written.
- The interrupt line is high while `0x2011` has bits 0 and 2 set and no status is pending, low
  otherwise. Assumed: a status is pending while one of `0x2005` to `0x2007` is not 0
  (`ClassD::inject_status`), the line then going low at the end of the next transfer to the chip;
  how the chip clears one is not modelled.
- A write of 1 to `0x2000`, the OS's software reset, resets the registers as well (assumed: not
  measured).
- An address written and ended by a stop, then a read of its own, gives register 0's value (0): the
  register pointer is not kept over a stop.

A snapshot has the enable's level after the registers. A machine snapshot from before (which no
configuration hash guards) loads: the amplifier counts as enabled if `0x2011` had been written, and
PA15 follows it from the next transfer to the chip on.

**Observed:** `init_i2c` (prescale 8, 400 kHz 50 %, `CLKDIV = 0x0d0c`, FAST, `IMSK = 0xf0`,
SID `0x3e`), the reset (`IMSK`, `SLVCTL`, `MSTRCTL`, `MSTRSTAT = 0x3e`, `ISTAT = 0xff`, FIFO
flush), `init_codec_power`'s polls of `0x1880`/`0x1980` bit 7, `init_codec`'s first writes and
the id check, `init_amp_start`'s sequence (id poll, reset, enables off, the table, enables on,
the `0x23ff` read-back, the status registers), `cs43131.cpp`'s poll of `0x0f0003` bit 1,
the CV devices' transfers.

**Assumptions:** the codec's `0x1880`/`0x1980` read "powered" from the start (the PA9 power pin is
not wired to the model); the 32-bit codec write stores a 32-bit value at the address; the
class-D's bulk table is accepted anywhere (the model stores any register); the CV regulator's
register contents (none known) read 0 unless written.

**Measured, not modelled** (a unit's slave, 2026-12-24, the class-D amplifier addressed):

- With the transmit FIFO empty and bytes still due the clock is held, with no deadline: `MSTRSTAT`
  `0x1c1`, `ISTAT` `0xc040`. The model waits as long, with `MSTRSTAT` `0x101` and `ISTAT` `0x40`.
- `MSTRSTAT` bit 7 reads 1 while the clock line is low, bit 6 while the data line is (0 in the model).
- `ISTAT` bits 14 and 15 are set after bus activity, write-one-to-clear (0 in the model).
- A register read (two address bytes, a repeated start, one byte) completed when `MDIR` was set in
  `MSTRCTL` while the clock was held before the last address byte, and then, after `MCOMP`,
  `MSTRCTL` was written with `RSTART` and at once without it, and without `STOP`. Written with
  `STOP` together with `MDIR` and `DCNT` 1 the read never started (`MSTRSTAT` `0x181`, the clock held);
  the model does that read.

**Not modelled:** slave mode, SCCB, device clock stretching, arbitration, general call, 10-bit
addresses, the flush bits' held state (a write flushes once), `TXILEN`/`RXILEN`, `BUFWRERR` (the
model stalls a receive while the FIFO is full instead), `SCLSEN`/`SDASEN`, the SCL/SDA overrides, the codec's, amplifier's and DAC's internal
behaviour beyond their registers.

**Tests:** `twi::tests` (each device's init sequence as the OS runs it, serviced from `ISTAT`
as the ADI ISR does; the 32-bit codec write; an absent device's NAK; the byte time from
`CLKDIV`; `the_class_d_interrupt_line_follows_its_registers`,
`a_class_d_snapshot_from_before_the_lines_loads`; `dcnt_counts_down_as_bytes_transfer`,
`dcnt_rewritten_mid_transfer_counts_the_remaining_bytes`).

## The OP-1 Field's bus

`Twi::with_op1f_devices`: the codec, the class-D amplifier and the `Cs43131` of the OP-XY, and

- `0x11`, an FM receiver and transmitter with the command set of the Si47xx family
  (`devices::fm`; Skyworks AN332). Each command completes at once, properties keep their values, and
  the interrupt output (PA2, active low) follows the enabled conditions. No station is ever
  received: the signal figures read 0 and a seek ends where it started.
- `0x10`, an authentication chip for Apple hosts: only the identification its driver checks.
