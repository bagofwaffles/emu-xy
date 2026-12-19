# General-purpose timers (`devices::timer`)

**HRM:** Rev 1.0 chapter 21, "General-Purpose Timer (TIMER)"; addresses Table A-71 (p. 2200):
`TIMER0_RUN` `0x20043004`, `RUN_SET` `0x20043008`, `RUN_CLR` `0x2004300c`, `STOP_CFG`
`0x20043010`, `STOP_CFG_SET` `0x20043014`, `STOP_CFG_CLR` `0x20043018`, `DATA_IMSK`
`0x2004301c`, `STAT_IMSK` `0x20043020`, `TRG_MSK` `0x20043024`, `TRG_IE` `0x20043028`,
`DATA_ILAT` `0x2004302c`, `STAT_ILAT` `0x20043030`; timer `n`'s `CFG`/`CNT`/`PER`/`WID`/`DLY`
at `0x20043060 + 0x20 n`. Data interrupt source `TIMER0_TMR n` = `0xb + n` (Table 8-2). Field
tables: `RUN` 21-28 (R/W, write 1 starts, 0 stops), `RUN_CLR` 21-29 (R0/W1C), `RUN_SET` 21-30
(R0/W1S), `STOP_CFG_CLR`/`_SET` 21-34/21-35, `DATA_ILAT` 21-25 (R/W1C, latches unmasked
requests only), `DATA_IMSK` 21-26 (reset `0xFFFF`), `TMR_CFG` 21-36 (`TMODE` 3:0, 12 continuous
PWMOUT, 13 single-pulse PWMOUT; `IRQMODE` 5:4, 1 delay, 2 width plus delay, 3 period).

**Modelled:** writing `RUN`, or `RUN_SET`/`RUN_CLR` (which read 0), sets the running set; each
newly started timer makes a periodic event every `max(PER, 1000)` SCLK0 cycles × 4 core cycles
(SCLK0 = CCLK/4), the next due one period after the previous due
(drift-free; the due time rides in the event token). An unmasked tick latches `DATA_ILAT` bit
`n` (W1C) and raises source `0xb + n`; a masked tick does neither, and a latched bit holds while
masked. A stopped timer's pending tick is silent and ends its train. `PER` is re-read at every
tick. `STOP_CFG_SET`/`_CLR` set and clear `STOP_CFG` and read 0.

**What a write keeps** (measured: the hardware sweep's mask pass on a unit's master, TIMER0,
[measured.md](measured.md); each also the HRM's field table): `DATA_IMSK`, `STAT_IMSK` and
`TRG_MSK` keep bits 7:0 (Tables 21-26, 21-32, 21-42); `TMR_CFG` keeps bits 16:0 (Table 21-36);
`TMR_CNT` is read-only (R/NW, Table 21-37) and reads 1, before and after a write, on every
stopped timer of the unit. The model does not count, so a running timer's `CNT` reads 1 as well.
`TRG_IE` was not in the pass and keeps every bit.

**Single pulse** (`TMODE` 13; "Single-Pulse PWMOUT Mode", p. 21-6/21-7): a start reads `CFG`,
`DLY` and `WID` (`PER` is unused). The pulse ends `DLY + WID` SCLK0 cycles after the start; there
the timer stops itself and its `RUN` bit clears. `IRQMODE` 2 requests at the end, `IRQMODE` 1 at
`DLY` (the timer runs on to the end), 0 and 3 not at all (Table 21-36: a mode/IRQMODE mismatch
makes no interrupt); a request latches and raises as a periodic tick does. Writing a 1 to `RUN`
or `RUN_SET` again makes another pulse; stopping the timer before the end makes it silent. No
1000-cycle floor (one event cannot flood the timeline); each event is at least one SCLK0 cycle
after the start. Model lines: `timer<n> delay`, `timer<n> pulse end`; like `timer<n> tick` they
hold no address and print in a report limited by `[report] only` (`board::os_only`). The snapshot (`TMR3`) keeps
which timers are mid-pulse and their `IRQMODE`; a `TMR1`/`TMR2` snapshot restores as periodic.

**Observed:**
- `// observed:` the bootloader's only timer is timer 7, a 1 ms tick (`PER` 100,000 at SCLK0
  100 MHz) for `usb_os_delay_busy` and the OSAL tick; the logs
  show `w 20043148/4=186a0`, `w 20043008/4=80`, then `timer7 tick` / `sec raise 12` pairs.
- `// observed:` `DATA_IMSK`, `STAT_IMSK`, `TRG_MSK`, `TRG_IE` read 0 before the firmware's first
  write; the HRM's reset value is `0xFFFF`. Kept at 0, since
  the firmware's read-modify-write is logged and the replay compares it.
- The 1000 floor is the reference emulator's guard, not a hardware property.

**Not modelled:** counting (`CNT` reads 1, above); the buffering of `PER`, `WID` and `DLY`
(HRM "Period, Width and Delay Register Interaction", p. 21-5: a write goes to a buffer that
becomes active at the start or at the end of a period, a read returns the active value, and
Table 21-6 makes all three unwritable in IDLE mode). The unit agrees: its mask pass read 0 from
all three after writing ones while the timers were stopped and idle. The model reads back what
was written, as the reference boot emulator does: its hold run reads `TMR7_PER` = `0x186a0`
right after writing it and before the start (`mmr.log` line 229), and the replay compares that
read. Every `TMODE` but
13 runs the periodic train, so continuous PWMOUT's own timing (the hardware's first interrupt is
`WID + DLY` after start, the model's one period, as the reference emulator has it) and IRQMODE
are not followed, nor are WIDCAP, WATCHDOG, EXTCLK and PININT; `STOP_CFG`'s effect (a graceful
stop finishing the pulse or period); the status interrupts and `ERR_TYPE` (including the
single-pulse startup error for `WID` 0, Table 21-12); `TRG_*`; broadcast registers (all stored).
The exact count at which a single pulse's events fire (the counter restarts at 0 or 1, p. 21-45)
is not pinned down; the model uses `DLY` and `DLY + WID` cycles. A PWMOUT timer stopped and
restarted before its period ends runs on as if nothing happened on the hardware (p. 21-8); the
model starts a new train or pulse from the restart.

**Tests:** `timer::tests` (the timer-7 shape: period, latch, raise, mask, stop, floor,
single train, snapshot; `writing_run_starts_and_stops_timers`,
`the_set_and_clear_aliases_read_zero`, `a_masked_request_does_not_latch`;
`a_single_pulse_fires_once_and_stops`, `a_delay_expired_single_pulse_requests_at_the_delay`,
`a_single_pulse_without_a_valid_request_still_stops`, `a_single_pulse_stopped_early_is_silent`,
`a_single_pulse_survives_a_snapshot`, `continuous_modes_still_repeat`); the replay matches every
tick in sequence.
