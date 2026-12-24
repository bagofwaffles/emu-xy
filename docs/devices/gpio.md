# GPIO ports A–C (`devices::gpio`)

**HRM:** chapter 20, "General-Purpose Ports (PORT)", checked. Port `p` at
`0x20040000 + 0x80 p` (Tables A-45..A-47, p. 2163f): `FER` `0x00` (+set/clr `0x04`/`0x08`),
`DATA` `0x0c`, `DATA_SET` `0x10`, `DATA_CLR` `0x14`, `DIR` `0x18`, `DIR_SET` `0x1c`, `DIR_CLR`
`0x20`, `INEN` `0x24` (+set/clr), `MUX` `0x30`, `DATA_TGL` `0x34`, `POL` `0x38` (+set/clr
`0x3c`/`0x40`), `LOCK` `0x44`, `TRIG_TGL` `0x48`; all reset to 0 (Tables 20-8..20-26). The
`_SET`/`_CLR` forms are R/W1S and R/W1C aliases of the register they name and read it
(`DATA_SET`/`DATA_CLR` read as `DATA`); `DATA_TGL` reads the output flip-flop (Table 20-11).

**The reference's readings, against the HRM** (`port_inen_hardware = false`, the replay's
setting; the bootloader's hold run): `DATA` mixes by `DIR` and
ignores `INEN` (the bootloader reads PA2 = 1 with its `INEN` clear; HRM, "Input Mode" p. 829f:
the flip-flop, 0); `INEN`/`INEN_SET`/`INEN_CLR` are three stored registers (it reads `INEN` = 0
after an `INEN_SET` of 0x80; HRM: one register, 0x80).

**Hardware-true rules** (`gpio::PortRules`, each behind a board key under `[strict]`,
[board.md](../board.md); on by default since 2026-12-20, `PortRules::REFERENCE_COMPATIBLE` and
`hardware_true = false` give the reference's readings above, which the replay sets):

- `inen_hardware` (`port_inen_hardware`): `INEN`, `INEN_SET` and `INEN_CLR` are one register,
  and `INEN` enables the input.
  - One register: `INEN_SET` sets bits of `INEN`, `INEN_CLR` clears them, all three read `INEN`
    (HRM Tables 20-18 to 20-20). A unit agrees: on every port of the master and on the slave's
    port C, all three read the same word (the hardware sweep's read passes: port A `0xc0`, B
    `0x400`, C `0x34` on the master, C `0x4000` on the slave).
  - The input: `DATA` reads the pin where `INEN` is set and the output flip-flop elsewhere (HRM
    "Input Mode", p. 20-5, and Table 20-8), and the PINT sees a pin's level only where `INEN` is
    set, 0 elsewhere. In the four ports the read passes covered, `DATA` is `(pin & INEN) |
    (latch & !INEN)` (the table below): master port A reads `0x2160`, the latch `0x2120` with
    PA6 high, and not PA2, the master strap, high on the board but with its `INEN` clear. The
    master's PINTs' `PINSTATE` hold exactly the high pins whose `INEN` is set: PINT0
    `0x00400400` (PA6, PB10), PINT1 `0x04000020` (PB10, PC5), PINT2 `0x00200000` (PC5; PA6,
    the slave's ready line, had moved). The slave's PINT1 and PINT2 have PC14, its one high
    input of port C (the pass did not read the slave's ports A and B). The driven outputs (master
    PA5, PA8, PA13, PC11, their `INEN` clear) are in none of them, although the HRM says a pin's
    level shows whether it is an input or an output (p. 20-7): the unit's reading is kept.
  - With it on, the reference replay differs where it reads `INEN` after a write to `INEN_SET`
    and where it reads a pin whose `INEN` is clear (the PA2 strap in `DATA`, PINT0's latch of
    it): [measured.md](measured.md), "Hardware-true keys", has the counts.
- `data_set_clr_latch` (`port_data_set_clr_hardware`): `DATA_SET` and `DATA_CLR` read the
  output latch, as `DATA_TGL` does. The HRM says they read as `DATA`, the pins' state where the
  input driver is enabled (p. 20-45, Tables 20-9 and 20-10), which is the model's reading with
  the key off. A unit
  reads the latch: in every port the read passes covered, `DATA_SET` and `DATA_CLR` read what
  `DATA_TGL` reads, and differ from `DATA` exactly in the input pins that read high:

  | Port | `DATA` | `DATA_SET`, `DATA_CLR`, `DATA_TGL` | `DIR` | `INEN` | Differing bit |
  | --- | --- | --- | --- | --- | --- |
  | master A | `0x2160` | `0x2120` | `0xa128` | `0xc0` | PA6 (the slave's ready line) |
  | master B | `0x400` | 0 | 0 | `0x400` | PB10 |
  | master C | `0x820` | `0x800` | `0x800` | `0x34` | PC5 (the slave's attention line) |
  | slave C | `0x4004` | `0x4` | `0x4` | `0x4000` | PC14 (the headphone DAC's interrupt) |

  Four ports, two chips, four different pins: the evidence is consistent. It cannot tell the
  latch from `DATA & DIR` or `DATA & !INEN` (in all four the latch has no bit outside `DIR` and
  `INEN`); the latch is the reading `DATA_TGL` is documented to give, and the three read alike. No
  reference run reads `DATA_SET` or `DATA_CLR`, and neither firmware chain does: the key changes
  nothing in the replay or in either chain's outputs.

**The slave's audio interrupt lines** (`[strict] irq_idle_high`, on by default since 2026-12-24;
[board.md](../board.md)). Three inputs of the slave are interrupt lines, active low, that the OS
serves by level: PB4 (the codec's), PC14 (the headphone DAC's) and PA15 (the class-D
amplifier's). What a unit's slave showed of them at the test OS's monitor (the read pass of
2026-12-19; its `MSK`, `EDGE` and `INV` read 0, so a `LATCH` bit says that the pin read high at
some time since the slave's reset, with its `INEN` set):

| Line | `PINSTATE` | `LATCH` | On the board model |
| --- | --- | --- | --- |
| PB4 | high (PINT0 bit 4, PINT1 bit 20) | set | high: measured, with the codec's power pin PA9 driven low |
| PC14 | high (PINT1 bit 14, PINT2 bit 30; port C's `DATA`, also at the bootloader's held mode) | set | high: measured |
| PA15 | low (PINT0 bit 31, PINT2 bit 15) | set | low until the amplifier's registers have it driven: measured (below) |

PA15's reading is the pin's, not a closed input's: waffle-boot's slave sets its `INEN` and no
later step clears it. The same set-up drives PA11, the amplifier's enable, low just before.

PA15 was measured on a unit on 2026-12-24, its slave at the test OS's monitor, over TWI0 with only
the amplifier at `0x38` addressed:

| Step | PA15 | The amplifier's `0x2011` (its interrupt control) |
| --- | --- | --- |
| PA11 low | low | |
| PA11 raised, nothing else, watched for 2 s | low | 1 |
| `0x2011` written with 5 | high at once, and in three reads over 1.1 s | 5 |
| PA11 low | high 0.1 s later, low some seconds later | |
| PA11 raised | low | 1 |

So the enable alone does not raise the line, the enable low resets the amplifier's registers, and
the line is high only once `0x2011` has it driven. The slow fall is the line left undriven; the
model's falls at once. The reading: bit 0 of `0x2011` enables the output, bit 2 has the amplifier
drive it both ways instead of as an open drain, and the board has no working pull-up. That split
is inferred from the values 1 and 5; 0 and 4 were not tried. The OS writes 5 last in its amplifier
set-up, just before it unmasks PA15's interrupt.

The model: `devices::twi::ClassD::wired` ([twi.md](twi.md), "The class-D amplifier"). The TWI hears
PA11 as a pin listener (`Gpio::add_pin_listener`) and drives PA15 as an injected input, logged
`class-d irq high|low`. An undriven PA11 is low, as every undriven pin without an input is.

**Modelled:** `DATA` reads `(data & dir) | (input & !dir)`; `DIR` reads the direction; the
set/clear/toggle writes update the model and the aliases read as above; every write is also
stored (so `INEN`, `MUX` read back). Inputs change only by injection: a scheduled event (`Gpio::input_token`)
carrying port, bits, level and a label registered with `add_label`; a change is logged
`<label> high|low` (`bridge pa6` / `bridge attention`) and the PINT model is told the
port's new value. Output or direction changes also update the PINT's mirror (without a
re-evaluation).

**Observed:**
PA2 = 1 marks the master; PA0/PA8 are revision straps; PA6 is the slave's ready line (low =
ready); PC5 the slave's attention line (high = nothing finished); PC11 the master's chip select
to the slave; PA8 the display reset; PA12 the slave's `SPT0_AFS`, whose `FER` bit SPORT0 is told
of as a pin listener ([sport.md](sport.md)). Scenario inputs: port A `0x4`, port C `0x20`.

**Not modelled:** pin multiplexing, input enables by default (stored; one register that gates
`DATA` and the PINT with `inen_hardware`), polarity (one stored register under its
three addresses; it does not invert the input), `LOCK`, `TRIG_TGL`; the pins' electrical side.

**Tests:** `gpio::tests`; `board::os`'s `the_boards_audio_interrupt_lines_idle_as_the_units`; the replay matches every `DATA` read (the slave boot stream polls PA6
per byte) and the injected `bridge pa6` and `bridge attention` edges and their lines.

## Revision ID

Each port's word at `+0x07C`, which the HRM's register list leaves out, reads 1 on a unit (a
revision ID, `PORT_REVID` in a public BF60x header). The OS board serves it as a read-only constant
before the port model sees the access ([measured.md](measured.md), "Words a manual or a public
source explains").
