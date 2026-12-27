# The display: SMC0 bank 0 and the ST7796 panel (`devices::display`)

**HRM (SMC0 part):** reviewed against ch. 10 "Static Memory Controller (SMC)".
Addresses: Table A-52 (p. 2176) lists `SMC0_B0CTL` `0x2005d00c`, `B0TIM` `0x2005d010`, `B0ETIM`
`0x2005d014`, banks 1–3 at `+0x10` each up to `B3ETIM` `0x2005d044`; the claim `0x2005d000`+`0x48`
covers them. `B0CTL` Table 10-3 (pp. 347–348): EN 0, MODE 5:4, SELCTRL 9:8, RDYEN 12, RDYPOL 13,
RDYABTEN 14, PGSZ 21:20; `B0ETIM` Table 10-4 (pp. 349–350), `B0TIM` Table 10-5 (pp. 351–352):
timing, stored but not modelled (`// observed:` the bootloader writes `B0TIM = 0x3c700241`,
`B0ETIM = 0x200`, then `B0CTL = 1`, before its DMA21 fill). Reset
values (register diagrams, pp. 347–351): `B0CTL` `0x0100_0000` (Figure 10-13; bit 24 reserved,
set; EN clear), `B0ETIM` `0x0002_0200` (Figure 10-14), `B0TIM` `0x0101_0101` (Figure 10-15). Banks 1
to 3's `CTL` read `0x0100_0000` too on a unit's two chips, where their own diagrams (Figures 10-16,
10-19, 10-22) and Appendix A give 0; the OS board presets them from `bus::measured`'s
`reset_values_hand.tsv` ([measured.md](measured.md)), the model itself only bank 0's. The
bank 0 window `0x70000000` and its size
are not in the HRM ("The processor data sheet shows the address range allocated to each bank",
p. 332): the 64 MB `bus::memmap` region stays the BF60x figure, assumed (outside this module).

**From the HRM:** (1) `B0CTL.EN` gates the bank: "When this bit is disabled, accesses to bank
0 return an error response" (Table 10-3). A core read or write of the window with EN 0 faults
(`BusFault::Unmapped`, the window's error) and reaches no panel. The firmware enables the bank
before any use (observed above); the SMC-path test writes `B0CTL = 1` first, as the firmware's
SMC set-up at `0x8c0c8e50` does (test: `bank0_needs_b0ctl_en`). (2) The three registers reset to
the diagram values above (test: `smc0_bank0_reset_values`). Not modelled: the memory DMA's writes into a disabled bank (they
reach the panel; the HRM's DMA error, `IRQERR`/`ERRC`, is not modelled), the access modes and
timing.

The panel is a Sitronix ST7796 (datasheet command set); the panel model rests on the datasheet
and the firmware, not the HRM.

**Two paths, one parser.** Commands, parameters and ID reads are bit-banged over GPIO
(`boe_239.cpp`, the routines at `0x8c0c9074`, `0x8c0c9228` and `0x8c0c92a0`: D/C PA5, data PB0–7
bit-reversed, WR PA14 latching on the rise, RD PA13, CS PA15 low, reset PA8). Pixel data and the
white fill arrive as SMC bank 0 write cycles from DMA21, D/C still from PA5, the data unreversed
(assumed: the pixels arrive with only CRC1's byte swap). The device watches the pins through the
GPIO's listener hook and drives read bytes onto PB0–7 through its input hook.

**Pin functions.** The panel sees each line at the level the pin has, not the GPIO latch
(HRM ch. 20 "Port Multiplexing Control", pp. 830–831; `PORT_MUX` Table 20-22, p. 880): a pin
with `PORT_FER` clear follows `PORT_DATA`; a pin with FER set does not. The SMC0 signals on
the panel's pins are each pin's multiplexed function 3 (data sheet Rev. D, Tables 8/9, p. 28:
PA13 `SMC0_ARE`, PA14 `SMC0_AWE`, PA15 `SMC0_AMS0`, PB7..PB0 `SMC0_D00..D07`); in that
function RD, WR and CS idle high (HRM p. 330, the strobes and select are low only while
asserted); a pin in any other peripheral function holds the level the panel last saw.

- The panel latches on a rising edge of the effective WR only. A GPIO strobe with any of PB0–7
  in a peripheral function latches nothing (counted as unrouted).
- A bank 0 write reaches the panel only with PB0–7 and PA14 in their SMC function (a read: PB0–7
  and PA13); CS is asserted by the SMC when PA15 is on `SMC0_AMS0`, else the line's level; D/C
  is PA5's level (PA11's on the OP-1 Field, `Panel::set_dc_pin`). Otherwise the cycle reaches
  nothing (counted as unrouted).
- FER comes with the GPIO's pin reports; `PORT_MUX` is read from the MMR store when used (the
  GPIO stores it unreported, so a MUX write alone takes effect at the panel's next look).
- CPU writes into bank 0 draw as DMA writes do but are counted (`Panel::cpu_writes`); the OS
  report then carries `display: N CPU writes into SMC0 bank 0 reached the panel (unproven on
  hardware: ...)`, and `display: N bus bytes reached nothing (...)` when anything was unrouted.
  Both lines appear only when their count is nonzero.
- Snapshot tag `DSP2` adds the ports' FER as last reported and the two counts. A `DSP1`
  snapshot restores with the ports untold (SMC path open, GPIO levels) until the
  display's next callback re-subscribes to the GPIO, which answers with every port's state;
  learning the pins is not an edge. The counts restart at zero.

**Panel model:** 320 × 480 RGB565 GRAM (sent 224 columns from 49, visible 222, framebuffer 256
wide); `CASET`/`RASET`, `RAMWR`/`RAMWRC` with the window-wrapping counter; `MADCTL` MY/MX/MV on
the GRAM address, BGR and inversion recorded; `COLMOD` 0x55 (and 0x66 converted); sleep,
display on/off, TE on/off; `SWRESET` and the PA8 reset (pulses recorded with their times;
registers to datasheet defaults, assumed: sleep in, off, `MADCTL 0`, `COLMOD 0x66`, full window);
every other command recorded with its parameters (the first 1024); `RDDID` (dummy + configured
ID) and `RDID4` (dummy, `00 77 96`). Bytes are dropped while CS is high or in reset. A transfer's
16-bit pixels are stored a window row at a time while MX and MV are clear (the firmware's `MADCTL`),
one by one otherwise, with the same result (`pixel_runs_equal_byte_cycles`).

**TE (PA7):** while `TEON` is in force and out of reset, PA7 rises once per frame (60 Hz) for
500 µs (assumed), driven as a quiet GPIO input. With `pint::Pint::with_pint2` on the bus the
rising edge latches PINT2 bit 7 and raises SID 0x16, the OS's TE interrupt (its set-up at
`0x8c0c97f4` registers PA7 on PINT2).

**Front end:** `DisplayView::frame()` → `Frame` (320 × 480, `pixel`, `window`, `visible`,
MADCTL, on/sleep/inversion, TE count). The view is shared with `mdma` (DMA21's bytes have no
other way to the panel); only the `Display` device snapshots it.

**Observed:** spiboot's 4000-cycle PA8 pulse; the pin set-up at `0x8c0c9020`;
the SMC set-up at `0x8c0c8e50`; the routines at `0x8c0c8df4`/`0x8c0c8e20` switching PB0–7 and PA14
between GPIO and SMC; the init sequence (the test uses its documented values and placeholders for
the rest, not the firmware's bytes); geometry from the DMA words.

**Tests:** `display::tests` (the reset pulse; ID reads; the init sequence over GPIO and the same
bytes over SMC give the same log; bank 0 faults while `B0CTL.EN` is 0; CS gating; TE at the frame rate, TEOFF; snapshot; pin functions:
WR strobed by `PORT_DATA` with PA14 on the SMC draws nothing; pins handed back to GPIO latch first
draw byte-exact, with a negative control that shows a hand-over glitch; bank cycles gated by
FER and MUX; CPU writes counted and reported; `DSP2` round trip and a `DSP1` restore relearning
the pins; WR to the SMC while CS is undriven latches a NOP);
`mdma::tests` (frames and fills into the GRAM).
