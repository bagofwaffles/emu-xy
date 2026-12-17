# GPIO ports A–C (`devices::gpio`)

**HRM:** chapter 20, "General-Purpose Ports (PORT)", checked. Port `p` at
`0x20040000 + 0x80 p` (Tables A-45..A-47, p. 2163f): `FER` `0x00` (+set/clr `0x04`/`0x08`),
`DATA` `0x0c`, `DATA_SET` `0x10`, `DATA_CLR` `0x14`, `DIR` `0x18`, `DIR_SET` `0x1c`, `DIR_CLR`
`0x20`, `INEN` `0x24` (+set/clr), `MUX` `0x30`, `DATA_TGL` `0x34`, `POL` `0x38` (+set/clr
`0x3c`/`0x40`), `LOCK` `0x44`, `TRIG_TGL` `0x48`; all reset to 0 (Tables 20-8..20-26). The
`_SET`/`_CLR` forms are R/W1S and R/W1C aliases of the register they name and read it
(`DATA_SET`/`DATA_CLR` read as `DATA`); `DATA_TGL` reads the output flip-flop (Table 20-11).

**Kept as observed, against the HRM** (the bootloader's hold run): `DATA` mixes by `DIR` and
ignores `INEN` (the bootloader reads PA2 = 1 with its `INEN` clear; HRM, "Input Mode" p. 829f:
the flip-flop, 0); `INEN`/`INEN_SET`/`INEN_CLR` are three stored registers (it reads `INEN` = 0
after an `INEN_SET` of 0x80; HRM: one register, 0x80).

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

**Not modelled:** pin multiplexing, input enables, polarity (one stored register under its
three addresses; it does not invert the input), `LOCK`, `TRIG_TGL`; the pins' electrical side.

**Tests:** `gpio::tests`; the replay matches every `DATA` read (the slave boot stream polls PA6
per byte) and the injected `bridge pa6` and `bridge attention` edges and their lines.
