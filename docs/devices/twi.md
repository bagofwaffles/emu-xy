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
`ClassD` `0x38` (2-byte address, 1 byte; `0x24ff` = `0x41`; `0x2005`–`0x2007` = 0 unless
injected), `Cs43131` `0x33` (3 address bytes, a zero, 1 byte; `0x0f0003` bit 1 set),
`ByteRegs` `0x3e` (1-byte address), `CvDac` `0x48` (command + 2 bytes, recorded). An address
with no device NAKs (MERR + ANAK).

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

**Not modelled:** slave mode, SCCB, device clock stretching, arbitration, general call, 10-bit
addresses, the flush bits' held state (a write flushes once), `TXILEN`/`RXILEN`, `BUFWRERR` (the
model stalls a receive while the FIFO is full instead), `SCLSEN`/`SDASEN`, the SCL/SDA overrides, the codec's, amplifier's and DAC's internal
behaviour beyond their registers.

**Tests:** `twi::tests` (each device's init sequence as the OS runs it, serviced from `ISTAT`
as the ADI ISR does; the 32-bit codec write; an absent device's NAK; the byte time from
`CLKDIV`; `dcnt_counts_down_as_bytes_transfer`,
`dcnt_rewritten_mid_transfer_counts_the_remaining_bytes`).
