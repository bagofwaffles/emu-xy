# The time policy (`devices::time`)

The reference emulator's rule that **time is a function of the event stream, not of
instruction counts**, so that two images with different instruction counts
see the same timed waits. A board-level type (`TimePolicy`) applied through the core's and
bus's hooks; nothing in the bus knows it. Not a hardware model: the hardware's `CYCLES` counts
core clocks. This policy is what the bootloader comparison against the reference emulator needs; for
real-time behaviour the core's timing model ([timing_model.md](../timing_model.md)) is used
instead.

| Rule | Parameter | Default | Method |
| --- | --- | --- | --- |
| An MMR read costs cycles | `mmr_read_cycles` | 40 | `on_read(step, addr, is_mmr)` |
| `IDLE` costs cycles; the next event fires at the next step with time jumped to it | `idle_cycles` | 400,000 | `on_idle(step)` → `"idle"` |
| An instruction reading `CYCLES`/`CYCLES2` costs cycles and sees the time | `cycles_read_cycles` | 20 (scenarios: 4,000) | `on_cycles_read(step)` |
| A write of the counter sets the time | — | — | `on_cycles_written(v)` |
| Quiet fallback: a forced tick after N steps without a time source | `quiet_steps`, `forced_tick` | 5 M, 400,000 | `before_step(step)` → `Some("time-forced")` |
| A spin (N backward branches to one target, no writes, same reads) jumps time to the next event, or forces a tick | `spin_iters`, `spin_reads` | 64, on | `after_step(step, pc, npc, next_due)` |
| Events fire when due, at an `IDLE`, or after `event_quiet` steps; with ordered events none fires while IVG11 is latched and not taken unless idled, spun or blocked `event_block_max` steps | `event_quiet`, `ordered_events`, `event_block_max` | 0, on, 200,000 | `event_decision(step, ivg11_latched, next_due)` |

Core-level line wording lives here too: `interrupt <lv> -> <evt>`, `raise <n>`, `rti`,
`event after blocked wait`.

**What the replay could and could not check.** The log carries `idle` and `time-forced`
(applied), but not `CYCLES` reads, spins or step counts; so the replay fires events on the log's
say-so and reports how many were not yet due by this policy's clock (most of them: the
`CYCLES`-read cost of the bootloader's `cycles_now` polling, 4,000 cycles each in the scenarios,
is what moves the reference clock between MMR reads).
The policy's rules are checked by unit tests (`time::tests`): costs, the spin detector's
iteration count and its `spin_reads` discrimination (a CRC loop is not a spin), the quiet
fallback, event firing by time, at idle, and the blocking with its timeout.

**The board's choice:** the policy's `time` is what `CYCLES` reads under the reference
emulator's rules; the board decides whether the guest's `CYCLES` follows it (to compare with the
reference runs) or the core's own count (real-time behaviour). The spiboot `DMA9_YMOD` timestamp (`CYCLES / 400000`) depends on that
choice.
