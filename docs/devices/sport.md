# SPORT0 / SPORT1 and the TDM links (`devices::sport`)

**HRM:** "Serial Port (SPORT)" chapter (ch. 31). Addresses Tables A-59/A-60; `CTL` bits Table 31-23
(bits 31:26 are read-only status: writes do not set them, they read 0; bits 23:22 are reserved
and keep nothing either, as a unit's SPORT0 showed in mask tier 2, [measured.md](measured.md)),
`MCTL` Table 31-29 (a write keeps its R/W fields, `0x03FF7FF5`, as measured too),
`CTL2` Table 31-21, DMA SIDs `0x1d`/`0x1f`/`0x21`/`0x23` from the SEC source list. Values from
`sport_init`'s writes. SPORT0 at
`0x2004d000` (the slave's, the codec's port, DMA0 receive / DMA1 transmit), SPORT1 at
`0x2004e000` (the master's, the inter-core port, DMA2 receive / DMA3 transmit).

**Modelled:** half A/B `CTL` (SPENPRI, SPENSEC, SPTRAN), `MCTL` (MCE, WSIZE = slots − 1,
MCPDE), `CS0`, `CTL2` (stored); one device owns the frame clock (the slave's SPORT0 at
`DEFAULT_FRAME_HZ` = 44.1 kHz: frame `k` at `t0 + k × 10^9 / hz` exactly) and tells the other
core's device each frame (`schedule_for`, delay 0); per frame a transmit half reads
`slots × lines` words from its paced DMA channel (a slot's primary word before its secondary),
sends the primary words to the codec port and the secondary ones to the `TdmLink`; a receive
half builds its frame from the codec port and the link and writes it to its channel. With
`MCTL.MCPDE` a frame's DMA words are those of the slots `CS0` enables, in slot order; without it,
those of every slot. A frame is a number of 32-bit words whatever the channel's `MSIZE`: a wider
element's rest stays in the channel's FIFO for the next words ([stream.md](stream.md)). The DMA
engine's list/2-D semantics and block interrupts ([stream.md](stream.md)); the sources DMA0 `0x1d`, DMA1
`0x1f`, DMA2 `0x21`, DMA3 `0x23` assigned by the board; traces `sport0 a enabled`.
`CodecPort` captures every DAC word and feeds queued ADC words (zeros when empty), and holds
the codec's I2C register map ([twi.md](twi.md)).

**Frame-sync pins** (`SportConfig::fs_pins`, wired by the board; the OS board wires the slave's
SPORT0 half A to PA12, `SPT0_AFS`, data sheet signal muxing: PA_12 function 2). A half's frame
sync is its own, or the other half's when its `CTL2.FSMUXSEL` is set (HRM "Multiplexer Logic",
Table 31-5: combination 7, `FSMUXSEL_B` set, gives both halves `SPA_FS`). An external sync
(`CTL.IFS` = 0) comes from the pin, and the pin reaches the SPORT only while its `PORT_FER` bit
gives it to its peripheral (HRM 20, "Port Multiplexing Control": with the bit clear the pin is a
GPIO). The sync restarts each multichannel frame and nothing is transferred without it (HRM
"Multichannel (TDM) Mode", "Frame Sync Options"). So when a frame starts while the pin is a GPIO,
every half on that pin is **held off** for the frame: no DMA word moves, the half's place in its
buffer does not advance, and its block (and block interrupt) ends one frame later. The codec,
which owns the clocks, still clocks the frame: its DAC takes zeros, its ADC frame goes by unread,
and the link carries nothing that frame. The device learns the pin's `FER` bit from the GPIO's
pin-listener notifications (`Gpio::add_pin_listener`, `Extras::gpio_pin_listeners`). An internal
sync, or a pin the board did not wire, is never held off. This is what the OS's link align rests
on: after a receive block whose 0..63 ramp from the master does not start at 0, the slave takes
PA12 off the SPORT for about 23 µs (one frame is 22.68 µs), which moves its blocks one frame
later against the master's, until the ramp starts at 0 (`0x8c0c5854` in the factory image).

**Observed:** the OS's set-up (slave A 6 slots both lines receive, B 8 slots both lines
transmit; master A 8 slots secondary receive, B 6 slots secondary transmit), the descriptor
chains in the LDR's L1 scratch image (`0x11b007d0` self-linked for transmit, `0x11b007d8` ⇄
`0x11b007e0` for receive), `XCNT = 64·n·s` / `n·s`, `XMOD = 4` / `0x100`, `YCNT = 64`,
`YMOD = 4 − 0x100·(n·s − 1)`, `CFG = 0x00114226` / `0x04214224`, `CTL = 0x000811f0` (+
`0x02000000` transmitting), `MCTL = (slots − 1) << 8 | 0x11`; `sport_dma_isr` on `0x1f`
reading `DMA1_STAT` (BFS) and on `0x21` reading `DMA2_STAT` (BFM). The OP-1 Field's OS, whose one
core has the codec on SPORT1: both halves 8 slots with `MCTL = 0x715` (MCPDE set), primary line
only; receive `CS0 = 0x3f`, `XCNT = 384` words (64 frames of 6 slots); transmit `CS0 = 0xff` in
8-byte elements, `XCNT = 4`, `XMOD = 0x200`, `YCNT = 64` (64 frames of 8 slots). Both end a block
689 times a second.

**Assumptions:** the source numbers (inferred from the priorities the OS sets and the ISR's
channel); the two data lines' words interleaved per slot in the DMA stream; the frame rate
(the codec's clocks are not visible in software); the owning core's frame running before the
peer's (so the slave→master words cross in the same frame and the master→slave words one frame
later); the codec port's DAC side is a plain capture and the ADC side a plain queue (the
codec's register semantics are unknown: no gain, mute or routing is applied). For the
frame-sync pins, where the manual leaves it open, the simplest reading: the sync is an instant at
the frame's start, so a frame is held off exactly when its start falls while the pin's `FER` bit is
clear (the frame tick is a slave event, and quanta end at due events, so the core's `FER` writes
up to the tick are in); a pin given back to the SPORT mid-pulse makes no extra edge; the SPORT's
input sees no sync while its pin is a GPIO (rather than the pin's level); a held-off transmit
line reads as zeros at the codec and the peer; `PORT_MUX` is not looked at (a set `FER` bit is
taken to select the SPORT's function).

**Not modelled:** the serial clock pins, the frame-sync pins' `PORT_MUX` selection, the master's
SPORT1 frame-sync pins (not wired: its frames always arrive), internally generated frame syncs'
own timing, `DIV`, SLEN ≠ 32, `CS1`–`CS3`, the
SPORT's own status and error sources, justification, companding, packing of slots past the
first 32, the receive FIFO.

**Tests:** `sport::tests` (a 64-frame block from the transmit buffer to the codec port and the
link, injected ADC words into the receive buffer interleaved with the link's words, one
interrupt per block per channel at the block's time, the receive ping-pong, exact frame
times); `tests/sport_link.rs` (both SPORTs on two buses in one machine: the slave's secondary
words in the master's receive buffer of the same frame, the master's in the slave's of the next,
the four block interrupts, identical traces across runs; the link align: the master's ramp in
slot 2, the slave holding PA12 off for 22.7 µs after each block whose ramp runs on from a value
other than 0, converging from 40, 1 and 0 with exactly `64 − v` hold-offs and none after).
`sport::tests` also hold the OP-1 Field's shape (packed slots, 8-byte elements: 64 frames a block on
both halves, every sample) and the frames held off while PA12 is a GPIO (the codec's clock runs
on, both halves resume where they stopped, the block ends three frames later) and the halves not on the
pin (`FSMUXSEL` clear, an internal sync) running on.

## Identification words

The last word of every `0x80` of each SPORT page (`+0x07C`, `+0x0FC`, ... `+0xFFC`) reads `0x40` on
a unit, where the HRM lists no register; past `+0x100` every other word faults. Probably a revision
ID; no public source places it. The OS board serves the 32 words of each page as read-only constants
([measured.md](measured.md), "Words a manual or a public source explains").
