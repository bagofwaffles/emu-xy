# General-purpose timers (`devices::timer`)

**HRM:** Rev 1.0 chapter 21, "General-Purpose Timer (TIMER)"; addresses Table A-71 (p. 2200):
`TIMER0_RUN` `0x20043004`, `RUN_SET` `0x20043008`, `RUN_CLR` `0x2004300c`, `STOP_CFG`
`0x20043010`, `STOP_CFG_SET` `0x20043014`, `STOP_CFG_CLR` `0x20043018`, `DATA_IMSK`
`0x2004301c`, `STAT_IMSK` `0x20043020`, `TRG_MSK` `0x20043024`, `TRG_IE` `0x20043028`,
`DATA_ILAT` `0x2004302c`, `STAT_ILAT` `0x20043030`, `ERR_TYPE` `0x20043034`, `BCAST_PER`,
`BCAST_WID`, `BCAST_DLY` `0x20043038` to `0x20043040`; timer `n`'s `CFG`/`CNT`/`PER`/`WID`/`DLY`
at `0x20043060 + 0x20 n`. Data interrupt source `TIMER0_TMR n` = `0xb + n`, status interrupt
`TIMER0_STAT` = 19 (Table 8-2). Field tables: `RUN` 21-28 (R/W, write 1 starts, 0 stops),
`RUN_CLR` 21-29 (R0/W1C), `RUN_SET` 21-30 (R0/W1S), `STOP_CFG` 21-33, `STOP_CFG_CLR`/`_SET`
21-34/21-35, `DATA_ILAT` 21-25 (R/W1C, latches unmasked requests only), `DATA_IMSK` 21-26 (reset
`0xFFFF`), `ERR_TYPE` 21-27 (two bits a timer, read-only), `STAT_ILAT` 21-31 (R/W1C), the
broadcast registers 21-22 to 21-24 (R0/W), `TMR_CFG` 21-36 (`TMODE` 3:0: 0-7 idle, 12 continuous
PWMOUT, 13 single-pulse PWMOUT; `IRQMODE` 5:4, 1 delay, 2 width plus delay, 3 period; `BPEREN`,
`BWIDEN`, `BDLYEN` 14:12), `TMR_CNT` 21-37 (R/NW).

All eight timers follow the same rules, since the HRM gives each one register set. Only timer 7
was measured on a unit (the hardware sweep's timer cases T0 to T11, [measured.md](measured.md)).

## Two rule sets

Where the unit and the reference boot emulator differ, the model has two rule sets,
`devices::timer::TimerRules`, chosen by the board's `[strict] gp_timer_hardware`
([board.md](../board.md), "Strict behaviours"):

| | Reference-compatible (`gp_timer_hardware = false`, the replay's) | Hardware-true (default since 2026-12-20) |
| --- | --- | --- |
| Continuous PWMOUT requests | one a period, at its end, whatever `IRQMODE` says | per `IRQMODE` (Table 21-36): 1 at `DLY` counts into each period, 2 at `DLY + WID`, 3 at the period's end, 0 never; a count past the period, none. Case T4: 4000, 10000 and 20000 counts for `DLY` 4000, `WID` 6000, `PER` 20000, then every period |
| The period | at least 1000 counts (the reference's guard against a zero period) | `PER` counts, 0 taken as 2^32 |
| A stop (`RUN_CLR`, or a 0 written to `RUN`) | at once | with the timer's `STOP_CFG` bit 0, a PWMOUT timer finishes its period or pulse, its requests in it included, and clears its `RUN` bit at the end (model line `timer<n> stopped`); a start before then cancels the stop and the timer runs on (p. 21-7/21-8; case T6). With the bit 1, at once, a pending stop too |
| A timer started in IDLE mode (`TMODE` 0-7) | runs the periodic train | does nothing (Table 21-5) |
| `STAT_ILAT` | stored as written; an error sets its bit | the R/W1C latch of Table 21-31 |

Each row changes what the reference replay (`crates/devices/tests/refboot_replay.rs`) sees, or
what the real firmware does; the owner made the hardware-true rules the default on 2026-12-20,
and the replay sets the reference-compatible ones itself:

- the bootloader starts timer 7 with `IRQMODE` 2, `WID` 1, `DLY` 0, so the hardware's first tick
  comes one count after the start, where the reference's comes a period (1 ms) later;
- the spliced boot run stops timer 7 with `STOP_CFG` bit 7 clear (`mmr.log` line 7306693), which
  on the hardware is a graceful stop;
- the same run writes `0x80` to `STAT_ILAT` and reads `0x80` back (lines 202, 7306701), where the
  hardware's latch reads 0.

## Under both rule sets

- **Start and stop.** Writing `RUN`, or `RUN_SET`/`RUN_CLR` (which read 0), sets the running
  set. A second start of a running timer does nothing (case T11). `STOP_CFG` keeps bits 7:0, one
  a timer (Table 21-33; mask tier 2 read `0xff` after writing ones); `STOP_CFG_SET`/`_CLR` set
  and clear it and read 0. A stopped timer's pending events are silent, and a start begins a
  new train whose events are due from the new start (drift-free; the due time rides in the event
  token).
- **Requests.** An unmasked request latches `DATA_ILAT` bit `n` (W1C) and raises source `0xb +
  n`; a masked one does neither, and a latched bit holds while masked (case T5).
- **The count** (`TMR_CNT`, p. 21-46): computed from the time of the read, never stepped. While
  running it counts SCLK0 (case T1, 0.25 counts a core cycle): in continuous PWMOUT, and in every
  mode run as the periodic train, from 1 to the period and again from 1 (Fig. 21-1; case T2 read
  4 to 1997 for a period of 2000); in single pulse from 0 to `DLY + WID`, which it holds at the
  pulse's end (case T7 read `0x2711` after a pulse of 10000 + 1). A stopped timer holds the
  count it stopped at (case T1: the same value 4000 cycles later; case timer6 U0 read 534 on a
  unit, the count of timer 6's abrupt stop in the U2 run before it on the same boot); after reset
  it reads 1 (the read pass, every timer; U0 after a power-on). A graceful stop (hardware-true) holds the period. The reference rule
  set's period floor shapes its count as it shapes its train.
- **`PER`, `WID`, `DLY`** (p. 21-5, Table 21-6): a read returns the active value. A write in a
  mode where the register is not used or is read-only is lost: all three in IDLE (case T3a, and
  the mask pass: 0 after writing ones while idle), `WID` in WATCHDOG, all three in WIDCAP, `PER`
  in single pulse, `WID` and `DLY` in EXTCLK, all three in PININT. A write while the timer is
  stopped is active at once (case T3b read the values back before the start), one while it runs
  waits for the end of the period (case T3c: the new `PER` read 4000 counts after the start with
  a period of 4000), or in single pulse for the next start. A mode change clears nothing (case
  T3d). The reference replay's read of `TMR7_PER` right after writing it (hold run `mmr.log`
  line 229) comes after `CFG` was set to continuous PWMOUT with the timer stopped, so the unit
  reads the value written there too, as the replay expects.
- **`TMR_CFG`** keeps bits 16:0 (the mask pass) and cannot be changed while the timer runs
  (p. 21-8): the write is ignored (case T9 read `0x83c` after writing `0x82c`).
- **Broadcast** (p. 21-20, Tables 21-22 to 21-24): a write to `BCAST_PER`, `_WID` or `_DLY` is a
  write to the register of every timer whose `CFG` enables it, buffer included; they read 0 (case
  T10: `PER` took the broadcast at the period's end, 10000 counts after the start).
- **Errors** ("Timer Illegal States", p. 21-20/21-21, Tables 21-9, 21-10, 21-12): continuous
  PWMOUT started with `PER` <= 1 is a `PER` error (code 2), and (hardware-true) again at each
  rollover while it runs (Table 21-10); otherwise `WID + DLY` > `PER` found at the end of a
  period, a `WID`/`DLY` error (code 3); a single pulse started with `WID` 0, code 3; `WID +
  DLY` past 32 bits at either start, code 3. An error loads the timer's `ERR_TYPE` bits (cleared
  when the timer starts), logs `timer<n> error <code>`, and with `STAT_IMSK` unmasking the timer
  latches `STAT_ILAT` and raises `TIMER0_STAT`; the timer runs on (case T8: `0xc000`, `0x8000`,
  `0xc000` and `STAT_ILAT` bit 7). `ERR_TYPE` ignores writes, and loads whatever `STAT_IMSK`
  says (case T8m on a unit, 2026-12-20: `0xc000`, `0x8000`, `0xc000` with timer 7 masked, as the
  tables give it). A masked error leaves no latch behind: unmasked after the error, `STAT_ILAT`
  read 0 for the error at a pulse's start and for one at a 1000-count rollover, as a masked data
  request leaves `DATA_ILAT` clear (case T5); with `PER` 1 it read `0x80`, the error coming again
  at the next rollover one count later.

**Single pulse** (`TMODE` 13; "Single-Pulse PWMOUT Mode", p. 21-6/21-7): a start reads `CFG`,
`DLY` and `WID` (`PER` is unused). The pulse ends `DLY + WID` SCLK0 cycles after the start; there
the timer stops itself and its `RUN` bit clears. `IRQMODE` 2 requests at the end, `IRQMODE` 1 at
`DLY` (the timer runs on to the end), 0 and 3 not at all (Table 21-36: a mode/IRQMODE mismatch
makes no interrupt; case T7). Writing a 1 to `RUN` or `RUN_SET` again makes another pulse;
stopping the timer before the end makes it silent (reference-compatible, or with `STOP_CFG` set)
or lets the pulse finish (hardware-true, graceful). Each event is at least one SCLK0 cycle after
the start. Model lines: `timer<n> delay`, `timer<n> pulse end`; like `timer<n> tick` they hold
no address and print in a report limited by `[report] only` (`board::os_only`).

**Snapshot:** `TMR3` as before, or `TMR4` when the held counts, the waiting buffers, a pending
stop, `ERR_TYPE` or the hardware-true `STAT_ILAT` differ from their reset values; `TMR1` to
`TMR3` snapshots restore with them at reset. A buffer holds 0 unless its value waits: one taken
at a period's end or a start, or matched by a write of the active value, is cleared, so a
`TMR3` snapshot leaves nothing out and a restored timer holds the same state as the one saved.
A `TMR4` snapshot from before this rule restores a buffer that does not wait as 0. The rule set
is configuration, not state: it comes from the board file (and enters the config hash only when
on).

**Observed:**
- `// observed:` the bootloader's only timer is timer 7, a 1 ms tick (`PER` 100,000 at SCLK0
  100 MHz) for `usb_os_delay_busy` and the OSAL tick; the logs
  show `w 20043148/4=186a0`, `w 20043008/4=80`, then `timer7 tick` / `sec raise 12` pairs.
- `// observed:` `DATA_IMSK`, `STAT_IMSK`, `TRG_MSK`, `TRG_IE` read 0 before the firmware's first
  write; the HRM's reset value is `0xFFFF`. Kept at 0, since
  the firmware's read-modify-write is logged and the replay compares it.

- `// observed:` the OS on the slave writes timer 6's `WID`, `DLY` and one of two `PER` writes
  in a mode that does not use them and never starts it; those writes are now lost, which
  changes only the end-of-run state hashes of a 30 s run (both chains: screens, audio, logs
  the same). With `gp_timer_hardware` on, the factory bootloader's timer 7 (`IRQMODE` 2, `WID`
  1) requests one count after its start and its stop before the OS waits for the period's
  end; the OS's timing moves by tens of nanoseconds and its screens and audio are the same.
  waffle-boot 0.9.66's chain differs only in the slave's `STAT_ILAT` write being cleared.

**Not modelled:** WIDCAP, WATCHDOG, EXTCLK and PININT (they run the periodic train under both
rule sets, as before: their timing needs the pin), the counter overflow error and the other
modes' errors, the triggers (`TRG_*` stored), the pin and the alternate clocks. The exact count
at which an event fires (p. 21-45: the counter restarts at 0 or 1) is not pinned down: the
cases' reads cost 20 to 40 counts. The model uses `DLY`, `DLY + WID` and `PER` counts from the
period's start.

**Tests:** `timer::tests`: the timer-7 shape (period, latch, raise, mask, stop, floor, single
train, snapshot), the aliases, the mask, the single pulse's events and stop, and one test a
case: `the_count_runs_one_to_the_period_and_holds_after_a_stop` (T1, T2),
`a_single_pulse_counts_to_its_end_and_holds_it` (T7),
`period_width_and_delay_are_buffered_and_unwritable_while_idle` (T3a to T3d),
`requests_follow_irqmode_under_the_hardware_rules` (T4),
`a_graceful_stop_waits_for_the_period_under_the_hardware_rules` and
`a_graceful_stop_of_a_pulse_lets_it_finish` (T6), `programming_errors_load_err_type_and_latch_stat_ilat`
(T8), `cfg_is_kept_while_the_timer_runs` (T9),
`a_broadcast_reaches_the_enabled_timers_through_their_buffers` (T10),
`the_hardware_rules_have_no_floor_and_an_idle_timer_is_idle`,
`the_snapshot_keeps_the_new_state_only_when_needed`,
`a_tmr3_snapshot_of_a_timer_whose_buffer_was_used_restores_exactly` (the fast start's case:
timer 7 with a used `PER` buffer, saved as `TMR3`, then stopped),
`an_older_tmr4_snapshot_with_a_used_buffer_restores_it_as_nothing_waiting` and
`a_timer_restored_mid_activity_continues_identically` (mid-period, buffers waiting, a pending
stop, a pulse in flight, a `PER` error train; both rule sets). The hardware sweep's case pass against the
unit's record (`crates/cli/tests/hw_sweep.rs`, hardware-true rules, timed tier). The replay
matches every tick in sequence (reference-compatible rules).

## Revision ID

TIMER0's word at `+0x000`, which the HRM's register list leaves out, reads `0x40` on a unit (a
revision ID, `TIMER_REVID` in a public BF60x header). The OS board serves it as a read-only constant
before the timer model sees the access ([measured.md](measured.md), "Words a manual or a public
source explains").

## Repeats

A unit reads the register set again at `+0x400`, `+0x800` and `+0xC00` (`0x20043400` to
`0x20043DFF`): every word the read pass read there equals the word `0x400`, `0x800` or `0xC00`
below it (the revision ID, the masks' reset value `0xFF`, each timer's count), and the words
between the sets fault, as at `+0x200` to `+0x3FF`. The HRM lists the set once. The model
answers a read of a repeat as a read of the register it repeats (a counter reads its live
count); the revision ID's repeats are read-only constants (`constants.tsv`). Writes are not
repeated: what a write to a repeat does on the silicon is not measured, so it is stored at its
own address and changes no register, as before ([measured.md](measured.md), "Words a manual or a
public source explains").

