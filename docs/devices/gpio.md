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

**Hardware-true rules** (`gpio::PortRules`, each behind a board key under `[strict]`,
[board.md](../board.md); off by default):

- `inen_one` (`port_inen_hardware`): `INEN`, `INEN_SET` and `INEN_CLR` are one register.
  `INEN_SET` sets bits of `INEN`, `INEN_CLR` clears them, all three read `INEN` (HRM Tables 20-18
  to 20-20). A unit agrees: on every port of the master and on the slave's port C, all three
  read the same word (the hardware sweep's read passes: port A `0xc0`, B `0x400`, C `0x34` on
  the master, C `0x4000` on the slave). With it on, the reference replay differs in one read on
  `hold_ui3/orig` and `boot_real5/spliced`: port A's `INEN` at `mmr.log` line 338, 0 in the
  reference, `0x80` after the `INEN_SET` of `0x80` before it ([measured.md](measured.md),
  "Hardware-true keys").
- `data_set_clr_latch` (`port_data_set_clr_hardware`): `DATA_SET` and `DATA_CLR` read the
  output latch, as `DATA_TGL` does. The HRM says they read as `DATA`, the pins' state where the
  input driver is enabled (p. 20-45, Tables 20-9 and 20-10), which is the model's default. A unit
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

**Not modelled:** pin multiplexing, input enables (stored, or one register with `inen_one`; they
do not gate `DATA`), polarity (one stored register under its
three addresses; it does not invert the input), `LOCK`, `TRIG_TGL`; the pins' electrical side.

**Tests:** `gpio::tests`; the replay matches every `DATA` read (the slave boot stream polls PA6
per byte) and the injected `bridge pa6` and `bridge attention` edges and their lines.
