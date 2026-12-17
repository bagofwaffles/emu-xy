# General-purpose timers (`devices::timer`)

**HRM:** Rev 1.0 chapter 21, "General-Purpose Timer (TIMER)"; addresses Table A-71 (p. 2200):
`TIMER0_RUN` `0x20043004`, `RUN_SET` `0x20043008`, `RUN_CLR` `0x2004300c`, `STOP_CFG`
`0x20043010`, `STOP_CFG_SET` `0x20043014`, `STOP_CFG_CLR` `0x20043018`, `DATA_IMSK`
`0x2004301c`, `STAT_IMSK` `0x20043020`, `TRG_MSK` `0x20043024`, `TRG_IE` `0x20043028`,
`DATA_ILAT` `0x2004302c`, `STAT_ILAT` `0x20043030`; timer `n`'s `CFG`/`CNT`/`PER`/`WID`/`DLY`
at `0x20043060 + 0x20 n`. Data interrupt source `TIMER0_TMR n` = `0xb + n` (Table 8-2). Field
tables: `RUN` 21-28 (R/W, write 1 starts, 0 stops), `RUN_CLR` 21-29 (R0/W1C), `RUN_SET` 21-30
(R0/W1S), `STOP_CFG_CLR`/`_SET` 21-34/21-35, `DATA_ILAT` 21-25 (R/W1C, latches unmasked
requests only), `DATA_IMSK` 21-26 (reset `0xFFFF`), `TMR_CFG` 21-36.

**Modelled:** writing `RUN`, or `RUN_SET`/`RUN_CLR` (which read 0), sets the running set; each
newly started timer makes a periodic event every `max(PER, 1000)` SCLK0 cycles × 4 core cycles
(SCLK0 = CCLK/4), the next due one period after the previous due
(drift-free; the due time rides in the event token). An unmasked tick latches `DATA_ILAT` bit
`n` (W1C) and raises source `0xb + n`; a masked tick does neither, and a latched bit holds while
masked. A stopped timer's pending tick is silent and ends its train. `PER` is re-read at every
tick. `STOP_CFG_SET`/`_CLR` set and clear `STOP_CFG` and read 0.

**Observed:**
- `// observed:` the bootloader's only timer is timer 7, a 1 ms tick (`PER` 100,000 at SCLK0
  100 MHz) for `usb_os_delay_busy` and the OSAL tick; the logs
  show `w 20043148/4=186a0`, `w 20043008/4=80`, then `timer7 tick` / `sec raise 12` pairs.
- `// observed:` `DATA_IMSK`, `STAT_IMSK`, `TRG_MSK`, `TRG_IE` read 0 before the firmware's first
  write; the HRM's reset value is `0xFFFF`. Kept at 0, since
  the firmware's read-modify-write is logged and the replay compares it.
- The 1000 floor is the reference emulator's guard, not a hardware property.

**Not modelled:** counting (`CNT`, read-only in the HRM, stores writes here), modes other than
the firmware's continuous PWMOUT with IRQMODE width-plus-delay (`CFG` `0x2c`; the hardware's
first interrupt is `WID + DLY` after start, the model's one period, as the reference emulator has it), `STOP_CFG`'s
effect, the status interrupts and `ERR_TYPE`, `TRG_*`, broadcast registers (all stored).
Stopping and restarting a timer before its pending tick lets the old tick through.

**Tests:** `timer::tests` (the timer-7 shape: period, latch, raise, mask, stop, floor,
single train, snapshot; `writing_run_starts_and_stops_timers`,
`the_set_and_clear_aliases_read_zero`, `a_masked_request_does_not_latch`); the replay matches
every tick in sequence.
