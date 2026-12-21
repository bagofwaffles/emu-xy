# SPI controller, master and slave (`devices::spi`)

**HRM:** "Serial Peripheral Interface (SPI)" chapter (ch. 29). Addresses Tables A-55/A-57 (`IMSK` `0x30`), `CTL` Table 29-17, `RXCTL`/`TXCTL` Tables 29-29/29-35, `STAT` Table 29-31, `ILAT`/`ILAT_CLR` Tables 29-19/29-20, `SLVSEL` Table 29-30, SIDs Table 29-2. Layout as [spi2.md](spi2.md).
SPI0 at `0x20055000` (status source `0x25`), SPI2 at `0x20057000` (`0x2d`).

**What it is:** the two ends of the SPI bridge: `Role::Master` for the master's SPI0 (DMA4
TX, DMA5 RX) and `Role::Slave` for the slave's SPI2 (DMA8 TX, DMA9 RX), over a shared
`bridge::SpiLink`. The subset's `spi0` and `spi2` still serve the bootloader
replay; the board installs this module where the slave is a real core. The design and the
assumptions are in [bridge.md](bridge.md).

**Modelled:** `CTL` EN/MSTR/SIZE, and FCEN/FCCH/FCWM/FCPL (below); `TXCTL` TEN/TTI;
`RXCTL` REN/RTI; `TWC`/`RWC`, with `TWC` reading the words left and `TWCR`/`RWCR` the words
clocked; `STAT` (`ILAT` | RFS | TFS | RFE | TFF, write-one-to-clear; RFE while the RX
FIFO is empty, TFF while the TX FIFO is full, which on the slave counts the words queued
on the link that the master has not clocked yet and its shift register; RFS and TFS in quarters
of the FIFO; HRM Table 29-31, p. 29-11; "FIFO depth" below; SPIF, bit 0, below), `ILAT`, `ILAT_CLR`, `IMSK`,
`IMSK_SET`/`CLR` (the set and clear ports read `IMSK` and `ILAT_CLR` reads `ILAT`: their
fields are R/W1S and R/W1C bits of those registers, Tables 29-20, 29-22, 29-23, pp. 29-46 to
29-56; a unit reads them as `IMSK` and `ILAT` read, [measured.md](measured.md); a write is still
stored, never read); `TFIFO`/`RFIFO` (8 bytes: 8, 4 or 2 words by word size); `SLVSEL` select/deselect logging as `spi0`
(`spi0 select`, `spi0 deselect <n>`); master bursts at the `CLK` rate (polled words at once; a receive-initiated master with no RX DMA
clocks only what its RX FIFO has room for, HRM p. 29-12);
slave word supply ahead of the master's clocks, TF after `TWC` words; the paced TX and RX
DMA channels; the status source as a level re-evaluated at writes and at its retire; a
capture of every byte sent (`spi0_tx.bin`); traces `spi0 burst <n>` and
`spi2 clocked <n>`.

**Observed** (the bridge drivers of the bootloader and the OS): the master's
`CTL = 0x510`, `|= 0x2082`, `|= 0x240000` after the link check; `RXCTL = 0x10010 | 8`,
`TXCTL = 0x10018`; a send is `STAT = 0xffffffff`, the TX descriptor array, `TWC = len / 4`,
`TXCTL |= 0x15`, `CTL |= EN`; a receive is the RX array, `RWC = len / 4`, `RXCTL |= 5`,
`CTL |= EN`; the slave's `CTL |= 0x2000`, `TFIFO = 0`, `TXCTL = 0x10101`, the direction bits
14/16–17 set per transfer, `PORTA_FER_SET`/`CLR` around each transfer; the boot stream's
`CTL = 0x12`, `TXCTL = 0x10c`, `RXCTL = 8`, `SLVSEL 0x808`/`0x8`, a `TFIFO` write per byte with
`STAT.TF` polled and cleared.

**Not modelled:** chip-select gating of the data path, CPOL/CPHA, LSB-first, the data-request
watermarks and sources (TDR, RDR, TUWM, TRWM), `TXCTL.TDU`, the `TWCR` reload, the error
sources (`0x24`/`0x2c`; TUR and TC are latched in `STAT`, the other error bits are not), of
the MIO modes everything but their timing (below), the memory-mapped window (the master's flash
stays on the subset's `spi2`).

**Tests:** `tests/bridge_link.rs` (see [bridge.md](bridge.md); `register_driven_ends_poll_rfe_and_tff` drives
both ends by registers); the `bridge` unit test for the polled path
through `LinkPeer`.

**Multi-I/O timing.** `CTL.MIOM` (bits 21:20, Table 29-17, p. 29-39): 0 off, 1 dual I/O
(DIOM), 2 quad I/O (QIOM), 3 reserved, changed only while EN is clear. In DIOM, MOSI and MISO
both carry data in one direction and 2 bits move on each edge; in QIOM, `SPI_D3:0` carry 4 (pp.
29-2, 29-12, 29-13). So a word takes its bits over 1, 2 or 4 clocks: 8, 16 or 32 clocks single,
half that dual, a quarter quad (`spi::clocks_per_word`, the one place the model derives it), and
a DMA-fed burst lasts `words × clocks × (CLK + 1)` SCLK0 periods (`BAUD`, Table 29-16, p.
29-36).

- **Where it applies.** Only the master's burst has a length: the transmit DMA burst, the
  receive-initiated burst with the RX DMA running, and a burst cut short by `SPI_RDY` (the word
  in flight is a quad word). The slave is told of the words when the burst ends, so its side
  follows. Polled words with no DMA running are clocked at once whatever the mode, as before.
- **Assumed** (the HRM is silent): the master drives the clock, so its MIOM times the burst
  and the slave's is not consulted; a pair whose modes differ still passes whole words both
  ways. MIOM 3 (reserved) counts as single I/O. The one-channel rule (only transmit or receive
  enabled in DIOM and QIOM, pp. 29-12/29-13), `SOSI` (bit 22, Table 29-17, p. 29-38: which pin
  carries the first bit) and the pins are not modelled; the data path is the same in every mode.
- **Not measured.** The timing is the manual's; no SPI register is written on a unit, so it has
  not been checked against one.
- `// observed:` the factory bootloader and OS run the bridge in quad I/O from the link check
  on (the master's `CTL |= 0x240000`, MIOM 2 and FMODE, written with EN clear; the slave's
  `0x206511`, `0x222511`, `0x206510`, `0x222510`); waffle-boot's link switches to quad I/O for
  the OS copy and back. Their DMA bursts on the link take a quarter of the time they took
  before the mode was timed, which moved a factory boot's first OS screen about 0.28 s earlier
  on the translator tier (0.32 s with a disabled SPI2's PA6 high, which lets the master's OS
  start first). On the timed tier the RELEASE exchange then goes the master's way
  first, and the factory boot needs a disabled SPI2 to leave PA6 high, as a unit shows
  ([bridge.md](bridge.md), "The quantum near the bridge" and assumption 1).
  The factory slave writes MIOM with EN set (`0x6511` to `0x206511`), which Table 29-17 says is
  not allowed; the model stores it, and the slave's mode times nothing.
- **Tests:** `spi::tests::clocks_per_word_follows_size_and_miom`; `tests/bridge_link.rs`
  `mio_words_take_half_and_a_quarter_of_the_clocks` (both directions by DMA, each mode, and
  ends that disagree) and `quad_dma_burst_stops_after_the_word_in_flight`.

**`STAT.SPIF`.** The HRM gives SPIF as "a single word transfer is complete", R/NW (Table
29-31, p. 29-74), and `STAT` resets to `0x00440001` (Figure 29-35), so SPIF is 1 when the
controller is idle. It does not say when SPIF clears, and p. 29-11 warns that SPIF "can have a
slightly different behavior" from other SPI devices. The model's rule: SPIF is 1 while no word
is in flight and none waits to go out. That means the TX FIFO, counted as TFF counts it (on the
slave, with the link words the master has not clocked), is empty, and no burst is pending (the
master's own; on the slave, the master's burst on the link). Writing it does nothing.
`// observed:` a third-party bootloader's dual/quad I/O slave send has no receive side to count
its words and ends on TFS empty and SPIF set. The bit does not change the factory OS's path; the
bootloader replay does not use this model.

**FIFO depth.** The RX and TX FIFOs hold 8 bytes: 8 words of 8 bits, 4 of 16, 2 of 32
(Table 29-26, p. 29-61; Table 29-32, p. 29-75; `spi::fifo_words`). Before this the model kept 8
words at every size.

- **Transmit pipe.** A slave loads its transmit shift register from the TX FIFO ahead of the
  next transfer (slave DMA mode, p. 29-34 step 4c), so a slave's pipe is the FIFO and one word:
  `TFIFO` writes stop (TFF) at 3 words at 32 bits. A master loads its shift register at the
  start of a transfer (p. 29-31 step 5); its pipe is the FIFO.
- **`STAT`** (Table 29-31, pp. 29-70 to 29-71). RFS is the RX FIFO's occupancy in quarters,
  rounded up (0 empty, 4 full); TFS the TX FIFO's free room in quarters, rounded down (0 full,
  4 empty); on a slave the word in the shift register does not count toward TFS. TFF sets when
  the pipe is full. Before, RFS counted halves of 8 words and TFS read only 0 or 4.
- **The TX DMA reads ahead.** The SPI DMA channels have a 64-byte FIFO of their own (Table
  19-2, p. 19-3). Without `DMA_CFG.SYNC` (the bridge drivers' `0x3_5021`), a transmit work unit
  completes, and raises its interrupt, once the channel has read the last data from memory,
  with data still in its FIFO and not at the peripheral (p. 19-21). So the controller stages
  from its TX DMA up to the pipe plus 64 bytes past the words it may send: the slave's reply
  programs (8 bytes and an 8-byte pad past `TWC`) complete when they are armed, as before; a
  program longer than that completes once the master has clocked enough of it. A staging read
  takes whole DMA elements (MSIZE) only, unless nothing waits to go out or it completes a
  part-word. `SYNC` is not modelled.
- **Overrun and receive-initiated limits** use the depth: past it a word is lost (`rx overrun`)
  unless a slave holds the master with RX flow control; a receive-initiated master with no RX
  DMA clocks only what its RX FIFO has room for.
- **Tests:** `spi::tests::fifo_depth_follows_word_size` (TFF and TFS at 8, 16 and 32 bits);
  `tests/bridge_link.rs` `register_driven_ends_poll_rfe_and_tff` (TFF at 3 on the slave, the
  master stopping at a full 2-word RX FIFO), `quad_io_slave_send_ends_on_spif`,
  `master_stalls_on_an_empty_slave_tx_fifo` and `slave_rx_half_full_holds_the_master` (the
  master and slave read and write as the 2-word FIFOs allow), and
  `master_stalls_while_the_slave_drops_ready_mid_send` (8-bit words, so the 6-word payload
  waits in the master's 8-word TX FIFO; TFS reads 1, 25 % empty).
- **Not modelled:** the TX DMA's own data-request watermarks (TDR, TRWM, TUWM); the DMA FIFO
  is a count of words read ahead, not a timed fill.

**Flow control at the master.** HRM p. 29-9 ("Flow Control"): in master mode `SPI_RDY` is
an input. While the slave deasserts it the master starts no new transfer; a transfer in flight
continues; the controller waits with `STAT.FCS` set (bit 20, R/NW, Table 29-31: "1 Stall (RDY
pin deasserted)", valid only with MSTR and FCEN), and resumes, clearing FCS, when it is
asserted again. `CTL.FCEN` (bit 13) enables flow control and `CTL.FCPL` (bit 15) picks the
polarity, 0 = active low (Table 29-17); FCCH and FCWM apply only to a slave.

- **The input.** `SPI0_RDY` is PA6's multiplexed function 2 (data sheet Table 8: PA_06 is
  TM0_TMR1, SPI0_SEL2, SPI0_RDY, SMC0_A06; PA_04's function 2 is SPI2_RDY). The master samples
  PA6 while its FER is set and `PORTA_MUX` bits 13:12 are 2. `bootloader::install_with` wires
  SPI0 as a GPIO pin listener on PA6 (`Gpio::add_pin_listener`), which tells it PA6's level
  and FER on every change, injected or written.
- **Per word.** Figure 29-6 shows the clock pausing between words. A `TFIFO` word written
  while RDY is deasserted waits in the TX FIFO (TFS, TFF and SPIF count it; `TWCR` and TF wait
  for it). A scheduled DMA-fed burst is cut when RDY falls to the words started by then (the
  one in flight completes); the rest go in the burst that starts when RDY returns. A
  receive-initiated transfer waits too.
- **Assumed** (the HRM is silent): an `SPI_RDY` input with PA6 not routed to it counts as
  asserted; a stall begun by a `CTL` write (FCEN set while the pin is deasserted) does not cut a
  burst already scheduled.
- **Traces:** `spi0 rdy stall` / `spi0 rdy resume` when the pin changes the state.
- **Snapshot:** one trailing byte while PA6's FER is set (bit 0 set, bit 1 the level); absent
  otherwise, so a snapshot of a run that does not route PA6 is unchanged.
- `// observed:` a third-party bootloader's master writes `PORTA_MUX` `0x30002000` and `PORTA_FER` `0x4040`
  (PA6 as function 2) and `CTL` with FCEN, and its slave takes its ready line back between the
  header and the payload of a request. The factory bootloader routes PA6 the same way from
  0.44 ms and its boot stream toggles the stall 256 times, but no word ever waited on it (an
  instrumented 6 s boot counted none: the stream writes a byte only once PA6 is low); the factory OS clears PA6's FER at 752 ms (`PORTA_MUX`
  `0x30a80000`) and does not route it again, so its behaviour is unchanged.
- **Tests:** `spi::tests::fcen_fields_gate_the_master_stall` (FCEN, FCPL, MSTR, the pin's FER and
  mux, FCS); `tests/bridge_link.rs` `master_stalls_while_the_slave_drops_ready_mid_send` and
  `dma_burst_stops_after_the_word_in_flight`.

**Flow control at the slave.** HRM p. 29-9 ("Flow Control"): "In slave mode, the SPI_RDY
pin acts as an output signal", deasserted as the TX FIFO nears empty (flow control on the TX
channel) or the RX FIFO nears full (on the RX channel), at the FIFO level `CTL.FCWM` selects;
"purely based on the FIFO status", not the word counters. pp. 29-33/29-34 give the same for a
slave with DMA (the pin deasserts as the pipe breaches the level and the DMA cannot keep up).

- **The fields** (Table 29-17, pp. 29-39/29-40). FCEN (bit 13) enables it, on a slave (MSTR
  clear) that is enabled. FCCH (bit 14): 0 the RX FIFO, 1 the TX FIFO. FCWM (bits 17:16): 0 TX
  FIFO empty or RX FIFO full; 1 TX FIFO 75 % or more empty, or RX FIFO 75 % or more full; 2 the
  same at 50 %; 3 reserved (taken as 0, assumed). FCPL (bit 15): 0 active low, so deasserted is
  high.
- **The FIFO level.** The FIFOs hold 8 bytes: 8 words of 8 bits, 4 of 16, 2 of 32 (p. 29-75,
  `SPI_TFIFO`; p. 29-61 for the RX FIFO), and the watermark is a fraction of that. With 32-bit
  words the half-full RX watermark is one word waiting. The TX FIFO is what TFS/TFF count (the
  words written and those queued on the link that the master has not clocked); the RX FIFO is
  what RFE/RFS count ("FIFO depth" below).
- **To the pin.** The slave publishes its output on the link after every change of its FIFOs
  or control (`SpiLink::slave_fc`). While PA4 is handed to SPI2 (FER set) and `PORTA_MUX`
  selects function 2 (`SPI2_RDY`, data sheet Table 8), the slave mirror carries that level to
  the master's PA6 (`PinMirror::with_spi_rdy`); SPI2 has its GPIO re-tell port A when the level
  or its enable changes (`gpio::retell_token`). With FER set and SPI2 disabled the pin is
  undriven and reads high after a settle time (measured on a unit; the settle time assumed);
  with SPI2 enabled but driving no output (FCEN clear, or a master) the wire stays at the
  observed low ([bridge.md](bridge.md) assumption 1). The OS board wires this
  (`board::os`, and the bootloader board's slave).
- **At the master.** The master's stall acts on PA6. Since the model delivers a master burst's words
  at the burst's end, the slave also publishes how many words the master may clock before the
  watermark is met; a master that obeys `SPI_RDY` (PA6 routed, FCEN) clocks no more in a burst,
  and is woken when the slave publishes room again. So no word is clocked out of an empty TX
  FIFO (TX), and none past the RX watermark (RX): the master stalls between words, as Figure
  29-6 shows.
- **Assumed** (the HRM is silent, or the model compresses time): a running RX DMA keeps the RX
  FIFO off the watermark (no limit); words held past the end of an RX DMA program (`rx held`,
  [bridge.md](bridge.md) assumption 7) do not count toward it. The second keeps the factory OS's path: its
  slave receives with FCWM 2 and DMA, and a request's header and payload come in one burst from
  a master that does not route PA6 to `SPI0_RDY`; delivered at once, the payload waits behind
  the header program until the slave re-arms, and counting it deasserted the line about 5 us
  before the transfer's end, which the master reads as the slave done (a negative control
  that counts them changes the OS's run). Words that arrive with no RX program running (a slave
  that reads `RFIFO` with the core) count.
- **Traces:** `spi2 ready deassert` / `spi2 ready assert` when the output changes.
- **Snapshot:** the link's flow-control state and the held count follow the slave's section,
  only when they are not at rest (no output, or asserted low with no limit, and no master
  waiting), so a snapshot of the factory OS between transfers is unchanged.
- **Tests:** `spi::tests::slave_ready_follows_the_tx_fifo` and `slave_ready_follows_the_rx_fifo`;
  `tests/bridge_link.rs` `master_stalls_on_an_empty_slave_tx_fifo` (by registers, `CTL`
  `0x6510` and `0x206510`), `dma_burst_stalls_on_an_empty_slave_tx_fifo_and_resumes`,
  `slave_rx_half_full_holds_the_master` (`0x22510`, `0x222510`) and
  `words_held_past_the_rx_program_keep_ready_asserted`.

**Transmit status on the slave.**

- **`TWC`** reads the words left: one less per word clocked out (Table 29-13, p. 29-29: TF is
  issued when "SPI_TWC decrements to zero"; Table 29-33, p. 29-76), 0 when no count was
  loaded. `TWCR` still reads the words clocked (the HRM's reload register, Table 29-34, is not
  modelled).
- **`STAT.TF` on a slave** sets when the last counted word has been clocked out, at the end of
  the master's burst that carried it. The HRM gives TF and TWCEN for a master: TF "can only
  occur when SPI_TXCTL.TTI and SPI_TXCTL.TWCEN are enabled" (Table 29-31, p. 29-72), and TWCEN
  and TTI are "valid only when the SPI is a master" (Table 29-35, pp. 29-79/29-80). The model
  counts on the slave regardless of TWCEN ([bridge.md](bridge.md) assumption 2): the observed
  bridge needs it, and it is the best reading of the counter's purpose. Whether silicon sets TF
  on a slave is open.
- **`STAT.TUR`** (bit 5, R/W1C, Table 29-31, p. 29-73): Table 29-14 (p. 29-30), "a new transfer
  starts but SPI_TFIFO is empty". Latched when the master clocks words with the slave's TX FIFO
  empty and TEN on ("if a channel is disabled, all errors related to it are ignored"). The words
  sent are the idle word (`TXCTL.TDU` is not modelled). With TX flow control and a master that
  obeys it, it does not happen.
- **`STAT.TC`** (bit 6, R/W1C): Table 29-14, in slave mode the load of the transmit shift
  register too near the first transmitting edge. The model has no bit timing: a core `TFIFO`
  write into an empty TX FIFO, TEN on, while the master's burst is being shifted (assumed). The
  word still goes whole (the HRM says it is corrupt).
- Both are error interrupts (Table 29-14); the error source is not modelled, so they never raise
  the status source. Both are write-one-to-clear at `STAT` and `ILAT_CLR`.
- **Traces:** `spi2 tx underrun <n>`, `spi2 tx collision`.
- **Tests:** `spi::tests::slave_twc_counts_down_to_tf`, `tur_and_tc_latch_and_clear_by_writing_one`.
- The factory OS's slave runs with TEN on while it receives, and TUR is latched a few times in
  a boot; it never reads it into its path.

## Revision ID

Each SPI's word at `+0x000`, which the HRM's register list leaves out, reads `0x41` on a unit (a
revision ID, named in a public SPI register block description). The OS board serves it as a
read-only constant before any SPI model sees the access ([measured.md](measured.md), "Words a manual
or a public source explains").
