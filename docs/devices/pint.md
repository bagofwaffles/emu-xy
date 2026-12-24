# PINT0/1: pin interrupts (`devices::pint`)

**HRM:** chapter 20, "Pin Interrupts (PINT)", checked. `PINT<n>` at `0x20041000 +
0x100 n` (Tables A-39..A-41): `MSK_SET` `0x00`, `MSK_CLR` `0x04`, `REQ` `0x08`, `ASSIGN` `0x0c`,
`EDGE_SET` `0x10`, `EDGE_CLR` `0x14`, `INV_SET` `0x18`, `INV_CLR` `0x1c`, `PINSTATE` `0x20`,
`LATCH` `0x24`. Sources `0x14`, `0x15`, `0x16` (Tables 20-2/20-3). `_SET` R/W1S; `_CLR`, `LATCH`
and `REQ` R/W1C (a `REQ` write clears the latch); `PINSTATE` is the pin state after `INV`;
`ASSIGN` resets to `0x101` (Figure 20-24), whose byte lanes give the fixed routing used here
(PINT0 upper = PA, PINT1 lower = PC, PINT2 lower = PA, upper = PC). With `[strict]
port_inen_hardware = false` (the replay's setting) PA2 latches PINT0 bit 18 with its `INEN`
clear, as the reference has it (the bootloader reads `LATCH` = `0x440000`). By default the PINT sees a pin only where its port's `INEN` is set, 0
elsewhere, driven outputs included, as a unit's read passes show ([gpio.md](gpio.md),
"Hardware-true rules").

**Modelled:** PINT0 bits 16–31 are port A's pins 0–15, PINT1 bits 0–15 port C's. The set/clear
aliases of `MSK`, `EDGE`, `INV` read back the one register; `REQ` reads `LATCH & MSK`;
`PINSTATE` the assigned pins. A level pin latches while `(pin ^ INV)` is 1; an edge pin when it
turns 1; `LATCH` is W1C. A request (`LATCH & MSK` non-zero) raises the block's source when it
appears, and again at its `SEC0_END` while it stays. Latches are re-evaluated after every PINT
write, after an input pin changes, and at the retire.

**Observed:**
- `// observed:` the pin assignment is what `board_gpio.c`'s `pint_pins` uses for PA6 and PC5;
  `ASSIGN` itself is stored, not interpreted.
- `// observed:` `spi_bridge_bfm_ready_isr` reads `INV_SET` to tell a rise from a fall, so
  the aliases must read back the register or the handshake stalls.
- `// observed:` PA2 (the master strap, high) is a level pin with no INV: it latches PINT0 bit 18
  at every evaluation, so `LATCH` reads `0x440000` after the firmware arms PA6. The unit tests leave PA2 low to isolate PA6.

**PINT2 (opt-in: `Pint::with_pint2`):** `0x20041200`, SEC source `0x16`, bits
0–15 port A, bits 16–31 port C. `// observed:` the OS's pin service at `0x8c044adc` shifts a mask
into the upper half only when the PINT and port pair (PINT0–A, PINT1–B, PINT2–C), so the display's
TE (PA7) and the class-D amplifier's PA15 are PINT2 bits 7 and 15 (what drives PA15, and the idle levels of the codec's
and the headphone DAC's: [gpio.md](gpio.md), "The slave's audio interrupt lines"); the bootloader and the OS both
touch PINT2. `Pint::new` keeps two blocks, because the reference emulator's logs read
`PINT2_LATCH` back as written (`ffffffff`), which a modelled PINT2 does not reproduce; a board
running the OS uses `with_pint2`.

**Not modelled:** `ASSIGN` as a routing register, the other halves the pairing implies (PINT0
bits 0–15 port B, PINT1 bits 16–31 port B: left out so the subset's replay is unchanged), PINT3,
latch on both edges.

**Tests:** `pint::tests` (level latch, masks, aliases, re-raise at retire, edge latch, snapshot;
PINT2 with the OS's TE set-up); `display::tests::te_line_pulses_at_the_frame_rate` (TE → PINT2 →
SID 0x16);
the replay matches every PINT read and every `sec raise 14`/`15`.
