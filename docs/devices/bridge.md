# The SPI bridge at the controller level (`devices::bridge`, `devices::spi`)

How the master's SPI0 and the slave's SPI2 talk when each core is a real core on its own bus,
so that the slave's firmware answers the master's requests. The reference emulator's
protocol-level `[bridge]` responder is not ported: the slave's bootloader or OS runs its own
bridge driver.

**HRM:** "Serial Peripheral Interface (SPI)" chapter (ch. 29), checked:
addresses Tables A-55/A-57, `CTL` Table 29-17, `RXCTL`/`TXCTL` Tables 29-29/29-35, `STAT`
Table 29-31, `SLVSEL` Table 29-30; the GPIO registers the bridge writes (`DIR_SET`,
`DATA_SET`/`CLR`, `FER_SET`/`CLR`) Table A-45. The values are read from the firmware's writes (the master's and slave's bridge drivers and
the slave boot stream).

## The problem

A device sees only its own bus through `DeviceCtx` ([interfaces.md](../interfaces.md)): no data channel
between devices, none across buses. The bridge needs both: the
words the master clocks must land in the slave's DMA buffers, the slave's reply words must come
back, and the handshake pins (the master's PC11 chip select, the slave's PA4 ready line, the
slave's PB2 attention line) must appear on the other core's GPIO inputs.

## The design

1. **One additive door in `bus`:** `DeviceCtx::schedule_for(core, device, delay, token)`
   schedules an event for a device on another core's bus, on the machine's timeline. It fires
   through that device's `event` like any event, in (due, registration) order, delivered by
   `Machine::fire_due` with that bus's context. Nothing else in `bus` changed.
2. **Shared objects for the data:** `bridge::SpiLink` (the word queues of the SPI bridge) and
   `sport::TdmLink` (the slot words of the audio link) are `Rc<RefCell<_>>` handles the board
   gives to both sides. A device touches them only inside its own callback; the other side is
   told with `schedule_for`, so every cross-core effect happens at an event time. One side is
   constructed as the link's snapshot owner so a machine snapshot carries it exactly once.
3. **The pins:** `gpio::Gpio` has listeners (`add_listener`, shared with the
   display; told of every value or FER change with a `pin_token`, a `gpio::Pins`) and the FER registers; `bridge::PinMirror` is that listener. For each wire it
   derives the far end's level (`Level`: the `PORT_DATA` bit; `LowWhenFer`: the bit while the
   pin is a GPIO; while its FER bit hands it to SPI2, SPI2's ready output, high once SPI2 is
   disabled, else low, assumption 1) and, when it changes,
   schedules `Gpio::input_token` on the other core's GPIO with the wire's delay. The target
   GPIO logs the change under the label the board registered (`bridge pa6 low`, the reference
   emulator's wording), so the logs compare.

Determinism: the link holds no time and no order of its own; the master's burst completion
(its event) writes the link and schedules the slave's `Clocked` event at the same time (a
later registration sequence), so the slave's reaction always follows the master's in the same
event batch, whatever the quantum. The quantum bounds only when, in core time, a cross-core
event is seen ([interfaces.md](../interfaces.md)). The acceptance test runs the same exchange at
a 1 µs and a 100 µs quantum and checks the handshake order is the same and two runs at one
quantum are identical.

## The quantum near the bridge

The firmware has one race that the quantum decides: after the RELEASE (0x07) reply the master's
CS rise (from its PA6-rise ISR) must reach the slave's PB15 pin interrupt, armed by its
rx-DMA-done park path, before the slave's `bootloader_start_cpu` loop sees `released` and
masks PB15 (`PINT0_MSK_CLR`). The margin is about 300 ns of guest time (master ~600 ns from the
PA6 rise to PC11 high, slave ~900 ns from `FER_CLR` to `MSK_CLR`). If the slave wins, it boots
its OS with the master still in RELEASE. A fixed quantum of 10 µs loses it, and so do 1 µs,
500 ns and 250 ns. The ~300 ns margin is an artefact of zero MMR latency, so the 50 ns default
below is tuned against it (a documented risk).

The cores' prices decide it as much as the quantum. On the timed tier with the recent-line
table priced as fitted (a master cache hit at 0), the master's words reach the slave after it has
stopped its bridge and the boot stalls; `EST-DATA-HIT` defaults to 12 instead, a working point
chosen by trial (`docs/timing_model.md`, item 7), not a measurement. The outcome is not monotonic
in that price, so any change to the timed tier's costs is checked with a boot from reset. The
bridge's quad I/O words take a quarter of the single-I/O clocks, as the HRM's QIOM shifts 4
bits on each edge (`spi.md`, "Multi-I/O timing"; from the manual, not measured on a unit).
That moves a second race, at the RELEASE (0x07) exchange. The slave's DMA9-done ISR stages the
reply (8 bytes, `TWC` = 2, and an 8-byte pad), sets `released` and hands PA4 to SPI2; its main
loop then leaves the bridge loop and its shutdown disables DMA8, DMA9 and SPI2 (`CTL` = 0). Two
orders follow, depending on whether the master's 2-word read of the reply ends before that
disable:

- **The master reads first** (quad timing on the timed tier: the slave's ISRs end at 820.8607
  ms, the master's burst ends at 820.8611 ms, 2.4 µs after PA6 fell). The slave takes `STAT.TF`
  for the reply, raises PA4 (`FER_CLR`), re-arms for a header when CS rises and hands PA4 to SPI2
  again, then shuts down with PA4 still handed over and SPI2 disabled. The master starts its OS
  at 823.9 ms, the slave at 930.4 ms (it spends the time loading its OS from eMMC). PA4 is then
  handed to a disabled SPI2, which drives nothing: PA6 reads high ([assumption
  1](#assumptions), measured on a unit), so the master's OS waits for the slave until the
  slave's OS arms its bridge, and the boot completes.
- **The slave disables first** (the translator and interpreter tiers with quad timing: the
  disable at 327.7665 ms, while the master's burst is in flight until 327.7668 ms). The master
  reads no reply words and takes `dma5 done`; the line rises after the settle time and the
  master takes that as the slave done, raises CS and starts its OS (329.4 ms), before the
  slave's (416.6 ms); its OS then waits for the slave's as above. The factory bootloader's
  master still has PA6 routed to `SPI0_RDY` with FCEN here, so a rise inside the burst stops it
  after the word in flight and the master waits for a `SPI_RDY` that never returns: with an
  instant rise (a settle time of 0) both tiers stall there.

The settle time (`bridge::UNDRIVEN_RISE_NS`, 1 µs) is the model's choice, not a measurement:
the unit's trace resolves 1 ms, so it bounds the rise at under that. The boot does not depend on
it inside that range. The factory chain from reset, with the settle time changed in a test build
(OS start times master / slave; the final screen):

| Settle time | Interpreter, 0.8 s | Translator, 3 s | Timed, 3 s, fine quantum 25 / 50 / 100 ns |
| --- | --- | --- | --- |
| 0 | master's OS does not start | master's OS does not start | boots at all three |
| 0.25 µs | 329.45 / 416.65 ms | 329.45 / 416.65 ms, final screen at 2.65 s | 824.1 / 930.4, 823.9 / 930.2, 823.1 / 929.5 ms, final screen at 2.33 s |
| 1 µs (default) | 329.45 / 416.65 ms | the same | the same |
| 10 µs | 329.46 / 416.65 ms | the same | the same |
| 100 µs | 329.55 / 416.65 ms | the same | the same, the slave's OS up to 10 µs later |
| 900 µs | 330.35 / 416.65 ms | the same | the same, the slave's OS up to 10 µs later |

Every booting run reaches the same final screen on its tier (the interpreter's 0.8 s run its
first OS screen at 0.51 s). On the translator and interpreter tiers the rise has to come after
the master's burst ends, 250 ns after the disable (0.25 µs is that edge); on the timed tier the
master reads first and the rise has about 100 ms before the master's OS asks (its first request
at 924 ms). So the boot rests on the settle time only below 0.25 µs, which a pull-up's rise does
not reach in practice but which the unit's trace does not exclude.

A consequence not measured on a unit: with the slave disabling first, the master's OS now starts
without waiting for the slave's OS (329 ms against 443 ms on the translator tier before the
change, when PA6 stayed low until the slave's OS took PA4). Which the unit does is open; on the
timed tier the master's OS started first either way.

Which order the hardware produces is a question of microseconds of core time on both sides,
which the timed tier prices by trial, not by measurement; the HRM decides neither. Before PA6 read
high for a disabled SPI2, the master's OS took the observed low as the slave ready, clocked its
first request into the disabled SPI2, and the timed tier's factory boot stalled at every fine
quantum (the screen at 0.61 s). `cli/tests/timed_factory_boot.rs` (ignored; release) boots it
from reset at 25, 50 and 100 ns so that stall cannot come back unnoticed.

The OS board therefore runs a fine quantum (`[os] fine_quantum_ns`, default 50 ns) while the
bridge may have an edge in flight, and 10 µs otherwise (`board::os::QuantumPolicy`). Two
policies decide when:

- **`[os] fine_policy = "events"`** (the default). The fine window is open exactly while one of
  the three wires is off its rest level in its driver's view, or the master's SPI0 has a burst
  on the timeline (`devices::bridge::BridgeWatch`, `SpiLink::burst_pending`,
  `board::os::BridgeState`). The rest levels are observed, not from the HRM: CS (PC11 to PB15)
  high, ready (PA4 to PA6) low with the slave armed for the next header, attention (PB2 to PC5)
  high. Every SPI burst and every ready edge falls inside such a state; the only edges that
  leave the all-rest state are the master's CS assert (the start of a request) and the slave's
  attention fall. The mirror raises `BridgeWatch`'s edge flag as the first wire leaves rest,
  and `Machine::set_edge_signal` ends the running core's turn after that access when no earlier
  core is running in the quantum (the master is core 0, so always for CS); the slave runs only
  up to that point and the board runs fine quanta from there. So the CS assert reaches the
  slave at most one instruction late. The slave's attention fall while the master is also
  running stays up to one coarse quantum late; the OS polls attention with `GetAsyncStatus`, so
  it is not a race.

  **Idle close** (`[os] fine_idle_us`, default below). A firmware may leave a wire off its
  rest level between transfers: waffle-boot holds ready or CS off rest for seconds at a time
  with nothing moving, and the window above would run fine quanta all that while. With
  `fine_idle_us` set, a window held open only by wires off rest closes once no wire has changed,
  no word has moved over the link and no burst has been pending for that long, in guest time
  (`QuantumPolicy::bridge`, at quantum ends; `BridgeState::changes` counts wire changes and link
  words). While it is closed that way every wire change raises the edge flag, as the first wire
  leaving rest does (`BridgeWatch::set_idle`), and the board reopens the window at the end of
  that quantum; a burst or link word reopens it at the end of the quantum it happened in, as a
  burst from rest does. Like the window it shortens, the rule is seen at quantum ends, so where
  a window closes depends on the quantum size. The default, 300 ms (`DEFAULT_FINE_IDLE_US`), is
  chosen from `EMU_XY_SCHEDPROF`'s `schedgap:` lines on both chains and on the timed and
  translator tiers: the longest quiet gap inside an exchange is about 10 ms (the factory boot's
  first, at 0.5 ms; waffle-boot's are under 2 ms past its first), and the longest with wires off
  rest before they return to it is the factory boot's OS handover, about 196 ms, so the factory
  chain's schedule is unchanged. What it closes is waffle-boot's stall with a wire off rest from
  about 0.06 s to 2.15 s of its boot (timed tier; 0.01 s to 0.82 s on the translator).
- **`"window"`**: a window (`[os] fine_window_us`, default 100 µs) after any MMR write to GPIO
  ports A-C or to SPI0/SPI2 on either core, and after a fired event of the bridge SPI (the
  master's SPI0 burst completing, the slave's SPI2 told its words were clocked). The window
  opens at the end of the quantum holding its trigger, so the first edge after more than a
  window of silence crosses up to one coarse quantum late. It also opens on writes that move no
  bridge wire (the slave's and master's `PORTA_FER_CLR` of other pins).

Either way the triggers are guest activity and events scheduled from it, so the schedule is a
function of the inputs and the configuration (`cli/tests/os_snap.rs`
`stops_and_restores_do_not_move_the_schedule`); it also depends on `bridge_event_hook` being the
Machine's event hook. Both cores' marks are taken at the end of the quantum they were set in.
The policy is board state: the window's end is in the board's snapshot (`os_snap`), not in a
machine snapshot.

Silent notes in a key sweep (`crates/cli/tests/scenarios/key_sweep.sh`) are a different matter:
a firmware race on the slave between its audio block (SPORT0 `dma0 done`, every 1.451 ms) and
the two messages that start a note, which arrive about 50 µs apart. Whether a key time hits it
is set by the offset between the two cores' SPORT blocks, which each DMA's enable fixes at boot
(`devices::sport`); the quantum policy near the note does not decide it.

### Solo turns

`Machine::set_solo_ns`. Inside the fine window, a turn in which only one core is running (the
other idle or halted) does not stop every 50 ns: the core runs for up to a coarse quantum,
still clipped to the next due event but not to the run's limit (a run ends at the first turn
end at or after its limit, as a two-core quantum does, so a snapshot, send or chunk boundary
does not split a turn), and stops early after any instruction that made an MMR access when the
timeline then holds an event due before the turn's end (`Bus::yield_requested`). The turn then
ends at the core's own time (`cycles_to_ns_ceil` of its cycles, clamped to the turn). Inside a
turn, device time is the core's clock (`DeviceCtx::now_ns`, `SystemBus::begin_turn`), so an
event the access schedules is due at its cause plus its delay, as in a 50 ns turn. Events fire
only between turns, so an event fires at the later of its due time and the yield point. Why
each race resolves as it does with 50 ns turns:

- An idle core executes nothing, so the running core is invisible to it until an event fires:
  its wake (the PB15 or PA6 pin interrupt, an SPI or DMA completion) is raised by an event's
  handler (`Machine` wakes idle cores only after firing events, and first catches their clocks
  up to the quantum's end, so a woken core does not run its idle time as instructions; test
  `a_core_woken_at_a_quantum_end_has_idled_to_it`). Every cross-core path (`PinMirror`, the SPI
  link, the SPORT TDM link) reaches the other core with `DeviceCtx::schedule_for`, never
  inline. Any such event the running core causes comes from an MMR access (in translated code
  an MMR access ends the block, `ST_EXIT`, so the check follows the accessing instruction), and
  the core stops right after that instruction if the event is due inside the turn. Events
  already on the timeline clip the turn. So a cross-core edge reaches the idle core no later
  than in a 50 ns turn (at most one instruction after its due time, against up to 50 ns), and
  never earlier than due.
- Interrupts the running core raises on itself are polled after every MMR access
  (`cpu-bf` `Interp::poll`), as in any turn.
- When both cores run the turn is 50 ns, and a woken core makes the next turn two-core.
  RELEASE is such a case: the slave spins in `bootloader_start_cpu` while the master runs its
  PA6-rise ISR, so its ~300 ns margin is decided in 50 ns turns.
- ClockSync: the master polls PA6 for 800 cycles waiting for the slave. If the slave runs, the
  turn is 50 ns. If it is idle, it can drive PA6 only after an event wakes it, and that event
  clips or ends the master's turn, so the poll's cycle count when the slave sees the wake is
  the one a 50 ns schedule would give or up to 50 ns earlier.
- The burst-end handshakes and the note-parameter messages are SPI bursts: each burst end is an
  SPI0 or SPI2 event on the timeline, which clips a solo turn, and the ISRs it raises run on
  the woken core's turns. The burst-end hook (`bridge_event_hook`) still marks activity when it
  fires.
- Fine-window marks are read at the turn's end, so a GPIO or SPI write inside a solo turn
  extends the window from up to one coarse quantum later than a 50 ns turn would. Solo turns
  happen only inside the window, so this can only lengthen an open window, never shorten or
  delay its opening.

While the slave waits in its boot ROM for the master's bytes the turn stays 50 ns, but the master
runs many of them at once (`docs/interfaces.md`, "Turns run together"): the slave's turns do
nothing until a byte arrives, and the quantum that sends one is the last of the run.
With both cores at work each runs ahead on its own between its device accesses ("A core that runs
ahead" there); what may reach a core through the bridge is in `OsBoard::is_closed`.

### Turn ends past the budget

`Budget::overrun`, `Machine::set_overrun`, `[os] overrun`, default 20 instructions (50 ns at
400 MHz). A core turn that has used its budget goes on to the first stop point of its
instruction stream (an instruction with a terminating slot, a taken hardware loop-back, an MMR
access, a delivered exception, a ROM-model service), at most K instructions further, and the
Machine lowers K for each turn so that the turn never runs past the next event due on the
timeline as it is when the turn starts (events the other core scheduled earlier in the quantum
included). The stop points are a function of the executed instructions, not of translated block
boundaries, so the schedule stays a function of the inputs (`cpu-bf/tests/turn_end.rs`,
`cli/tests/os_snap.rs`). Events still fire between turns at the quantum's end, at their due
time or later; what moves is the core's own position: when an event fires a core may have
executed up to K instructions past the quantum's end. So an event already on the timeline at a
turn's start is never seen late, and one that a turn schedules (on its own core, or for the
other, which may itself have run past) is seen at most K instructions later in the seeing
core's stream than with exact budgets. The races:

- RELEASE is decided in two-core 50 ns turns. The CS rise reaches the slave's PB15 through a
  `PinMirror` event the master schedules in its turn; the slave sees it at most K = 20
  instructions (50 ns) later, so the worst case is about 100 ns (quantum plus overrun) against
  the ~300 ns margin. The bootloader-to-OS regression tests (the `hold_ui3` handshake order, the
  boot reaching the OS on both cores) pass at K = 20. A larger K (64: 160 ns, 210 ns worst
  case) is too close to the margin to be the default and gains little speed.
- Solo turns: an MMR access is a stop point, so a turn past its budget ends at the access that
  would have yielded; yields before the budget are unchanged. Interrupts a core raises on
  itself are still polled after every MMR access.
- ClockSync and every polling loop: the poll reads an MMR each iteration, so a turn past its
  budget ends at the next poll; the wake that ends the wait is an event on the timeline, which
  caps K, so the poll's count is the exact-budget one or one iteration more.
- The burst ends are SPI events on the timeline: they cap K and are never late. The ISRs they
  raise run on the woken core's turns.
- Fine-window marks are read at the turn's end, up to K instructions later: as for solo turns,
  this can only lengthen an open window.

The schedule still depends only on guest activity and events, so a run is a function of its
inputs.

## The wires

| From | To | Kind | Meaning |
| --- | --- | --- | --- |
| master PC11 (out) | slave PB15 (in) | level | chip select, active low; the slave arms a transfer only while it is high ("master ready", `spi_bridge_bfs_send`) |
| slave PA4 (out, or SPI2's `SPI2_RDY` while FER4 is set) | master PA6 (in) | low when FER | ready line: high = busy; while SPI2 owns the pin, SPI2's flow-control output, high once SPI2 is disabled (assumption 1) |
| slave PB2 (out) | master PC5 (in) | level | attention: low while a finished asynchronous request waits for `GetAsyncStatus` |

## The transfer

Both controllers are `spi::Spi`, one in `Role::Master` (SPI0, DMA4 TX / DMA5 RX, status source
`0x25`) and one in `Role::Slave` (SPI2, DMA8 TX / DMA9 RX, status source `0x2d`), each with
its DMA channels as paced channels of the `dma` device ([stream.md](stream.md)). A request, as the
firmware's ISRs drive it (the acceptance test `tests/bridge_link.rs` performs each step):

1. The slave arms its header receive: the DMA9 descriptor array, `RXCTL` REN+RTI, `CTL` EN,
   `PORTA_FER_SET` PA4 → the master's PA6 falls.
2. The master clears PC11, loads the DMA4 descriptor array (the 12-byte header), `TWC` = 3,
   `TXCTL` TEN+TTI, `CTL` EN. The master controller stages the DMA's words (the DMA completes
   into the FIFO: `dma4 done`, source `0x26`), schedules a burst of 3 words at the SPI clock
   (`CLK`), and at its completion pushes them to the link, takes the slave's queued words (its
   preloaded zero, then the idle word), latches TF, and schedules the slave's `Clocked` event.
   The slave controller pops the words into its RX DMA; the last descriptor's interrupt is
   `dma9 done`, source `0x2f`.
3. The master's TX-DMA handler unmasks TF; the TF handler masks, clears, disables TEN and EN,
   and waits for PA6 to rise. The slave's RX-DMA handler builds the reply, finds PB15 low, parks
   it, and releases SPI2 (`PORTA_FER_CLR`: PA6 rises).
4. The master raises PC11 (PB15 rises) and parks its receive while PA6 is high. The slave's
   PB15 interrupt starts the parked reply: the DMA8 descriptor array (header, then an 8-byte
   pad), `TWC` = words, TEN, EN, `PORTA_FER_SET`. The slave controller queues `TWC` words on
   the link (and stages the pad into its FIFO, so DMA8 completes: `dma8 done`, source `0x2e`);
   PA6 falls.
5. The master clears PC11, loads the DMA5 descriptor, `RWC` = words, REN+RTI, EN: a
   receive-initiated burst clocks the slave's words into DMA5 (`dma5 done`, `0x27`); the slave
   is told, counts its words, latches TF.
6. The slave's TX-DMA handler unmasks TF; its TF handler takes PA4 back (PA6 rises), masks,
   clears TEN (the pad is discarded) and stops DMA8. The master's RX-DMA handler disables REN
   and EN and raises PC11.

## Assumptions

1. **What PA6 reads while SPI2 owns PA4.** The master's `bfs_wait_ready` and the bridge's
   `slave_busy()` read PA6 low as "ready", and the reference emulator drives PA6 low when the
   slave arms a transfer and high when it finishes; the slave's firmware hands the pin to SPI2
   (`FER_SET`) exactly then. The HRM points at SPI2's flow-control output: the slave's `CTL`
   writes (`0x2510`, `0x2_2511`) set FCEN (bit 13) with FCPL (bit 15) clear, which makes
   `SPI_RDY` an active-low output in slave mode, deasserted at the `FCWM` FIFO watermark (Table
   29-17, p. 29-9). PA4's function 2 is SPI2_RDY (data sheet Table 8). While PA4's FER is set
   and its `PORT_MUX` is function 2:
   - **SPI2 an enabled slave with FCEN:** the mirror carries SPI2's output (low armed, high at
     the watermark; [spi.md](spi.md), "Flow control at the slave"). From the HRM; a driven
     pin, so a fall is immediate.
   - **SPI2 disabled (`CTL.EN` clear):** SPI2 drives nothing and PA6 reads high. Measured on a
     unit on 2026-12-21 (waffle-boot 0.9.66, 1 ms resolution): with the slave's PA4 handed to
     its disabled SPI2 from its server stop, the master read PA6 high from the release until
     the slave's OS took the line 378 ms later. Not measured: a control with the pin driven low
     in the same setup, and anything under 1 ms. So the line holds its level for a settle time,
     the rise through a pull-up (`bridge::UNDRIVEN_RISE_NS`, 1 µs, assumed; the trace bounds it
     at under 1 ms), and then reads high; the boot does not depend on the value in that range
     ("The quantum near the bridge"). A pending rise is cancelled when the pin is driven again
     (SPI2 enabled with FCEN) or changes owner (`FER_CLR`, another `PORT_MUX` function), and a
     new undriven spell starts its own.
   - **SPI2 enabled without FCEN, or enabled as a master:** it drives no slave `SPI_RDY`; the
     mirror keeps the observed low. Neither the HRM nor a measurement settles these states, and
     no firmware seen uses them with PA4 handed over.
   - With another `PORT_MUX` function the pin is not `SPI2_RDY`; the observed low, also not
     settled.

   With FER clear the pin is a GPIO and PA6 follows its output. The master's `CTL` (`0x2592`)
   also sets FCEN, and its stall on `SPI_RDY` is modelled ([spi.md](spi.md)): it samples PA6
   when PA6 is routed to `SPI0_RDY` (FER, mux function 2). The factory OS does not route it (the
   factory bootloader does, until 752 ms); other bootloaders may. See 7 for what stands in for
   the slave's watermark on the receive side.
2. **The word-count enables.** `TXCTL`/`RXCTL` bit 3 (TWCEN/RWCEN, Tables 29-35/29-29) are not
   consulted: a non-zero `TWC`/`RWC` is the count, zero means unlimited with TF after each
   transfer. The slave's bridge never sets bit 3 yet writes `TWC` and expects TF after that
   many words; the boot stream never writes `TWC` and polls TF per byte. This contradicts the
   HRM and is kept as observed.
3. **Clearing TEN empties the TX FIFO and withdraws unclocked words.** The slave's reply lists
   end in a pad past `TWC` and the firmware never flushes a FIFO; without this the pad would
   lead the next reply.
4. **Word size** from `CTL` bits 10:9 (SIZE, Table 29-17) (0 → 8-bit, 2 → 32-bit): `0x510` in the bridge, none in
   the byte-wise boot stream.
5. **Timing:** a DMA-fed burst takes `words × clocks × (CLK + 1) / SCLK0` with SCLK0 100 MHz,
   a word's clocks being its bits over the data lines the master's `CTL.MIOM` uses (one, two in
   dual I/O, four in quad; [spi.md](spi.md), "Multi-I/O timing"; the HRM's, not measured);
   polled words (`TFIFO` writes with no DMA) clock at once. The wire delays default to 0.
6. **The idle answer** is `ff` while the slave's SPI is disabled or the boot ROM receives, 0
   once the slave controller is enabled (it preloads a zero word; the reference emulator pads
   replies with zeros).
7. **Received words wait in the RX FIFO.** Words clocked in with REN pass through the RX FIFO
   and the running RX DMA drains it a word at a time; what a finished program leaves waits for
   the next one (the OS master sends a request's header and payload in one burst, and the slave
   re-arms DMA9 for the payload from its header-done ISR without disabling SPI2). The word that
   ends a program is taken whole, so a payload's pad byte does not lead the next header
   (`// observed:` payloads are padded to whole words; the slave counts the unpadded bytes).
   The HRM's RX FIFO holds 2 words at 32-bit (p. 29-61); a slave with RX flow control on
   (`CTL.FCEN`, `FCCH` = 0, as the bridge's `0x2_2511`) stalls the master instead of
   overrunning, so the model keeps every word such a slave receives, logged `rx held` past the
   FIFO's depth.
   A master that obeys the slave's `SPI_RDY` stops at the watermark instead; the held
   words, which only a master that does not obey (the factory OS's) can leave, do not count
   toward the watermark ([spi.md](spi.md), "Flow control at the slave").
   Side effects of standing in for the stall: the master's TX DMA, `TWCR` and TF finish when the
   words are clocked rather than when the slave drains them, and the slave's `RWCR` counts them
   then. Without flow control the FIFO keeps its depth (8 bytes: 2 words at 32 bits) and drops
   the rest (`rx overrun`).
   Disabling the controller clears the RX FIFO (p. 29-61).
8. **The TX DMA packs across descriptors.** The controller stages whole words from its TX DMA:
   the elements of consecutive descriptors in one chain fill a word together (a chain does not
   pause the channel, HRM p. 19-22), and only the program's last word may be partial
   (zero-filled). `// observed:` the OS's CPU-link stream request chains a 12-byte header
   (MSIZE 4) and a slice of its transmit ring from a half-word-aligned address (MSIZE 2);
   zero-filling a word mid-program would shift such payloads and lose their tails.

## The boot ROM's side

`bridge::RomLink` implements `rom::SlaveLink` over the same `SpiLink`: `recv` pops the bytes
the master clocked while the link's boot sink is on (every master word goes there until the
slave's firmware enables SPI2), and `set_ready` drives PA4 through the slave's GPIO with
untraced writes, so the mirror reports PA6 to the master as it does for the firmware.
`bridge::LinkPeer` is the same link as the subset's `spi0` peer, for a master bus that keeps the
bootloader-subset SPI0.

**Not modelled:** the chip-select signals' effect on the data path (the handshake orders the
transfers), clock phase and polarity, LSB-first, the FIFO watermarks and data-request sources
(the bridge's DMA sources are the channels' completions), the error sources, of the MIO modes
everything but their timing (quad and dual I/O words take a quarter and half the clocks, from
the HRM, not measured; [spi.md](spi.md), "Multi-I/O timing").

**Tests:** `spi`/`bridge` unit tests (the boot stream through `LinkPeer` and `RomLink`, PA4 to
PA6 through the mirror, the link snapshot); `tests/bridge_link.rs` (the exchange above on two
buses and two null cores in one machine, at a 1 µs and a 100 µs quantum, identical traces
across runs; a header and payload in one burst drained by a re-armed DMA, and a byte DMA ending
mid-word; `pa6_follows_pa4_in_each_state`, `release_read_first_then_the_master_waits_for_the_slave`,
`an_undriven_ready_line_rises_after_the_settle_time`,
`a_pending_rise_is_cancelled_when_the_pin_is_driven_or_changes_owner` and
`a_rise_survives_a_snapshot_and_older_snapshots_restore` for assumption 1; a machine saved at
every step of a quad I/O burst cut by ready, of a quad slave send with the small TX FIFO, and of
a flow-controlled receive, restored and run on beside the saver, holds the same bytes:
`a_quad_burst_restored_mid_flight_continues_identically`,
`a_quad_slave_send_restored_mid_exchange_continues_identically`,
`a_flow_controlled_receive_restored_mid_exchange_continues_identically`);
`cli/tests/timed_factory_boot.rs` (the factory chain on the timed tier, ignored).
