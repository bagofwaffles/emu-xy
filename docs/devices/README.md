# Device models

The `devices` crate holds one module per peripheral, each a `bus::Device` (`../interfaces.md`).
The first models were the **bootloader subset**: the behaviour the bootloader needs from the
chip, ported from the reference boot emulator (the maintainers' whole-image emulator, not public),
whose model was checked against the real bootloader across a "boot" and a "hold" scenario. The rest
of the chip was added from the registers the OS touches. Each note here says what the model
does, where its register layout comes from and which firmware observations it rests on.

**HRM status.** Register layouts were first written from the firmware's own accesses and a
third-party register name list; most models have since been checked against the ADSP-BF70x
Hardware Reference (HRM), and each note's "HRM" line records the chapter and tables and any
correction. A note still marked **HRM unverified** rests on observation only. Core-level facts
cite the Blackfin+ Programming Reference.

## The bootloader subset

| Module | Device | Note |
| --- | --- | --- |
| `sec` | System event controller: sources, SCTL/GCTL/CCTL enables, the IVG11 latch, re-raise delivery, `CEC_SID`, retire notifications | [sec.md](sec.md) |
| `dma` | DMA channels 0–17: register, autobuffer, descriptor array/list; completion events; endpoints for the peripheral side; UART RX rings; HRM ch. 19 checked | [dma.md](dma.md) |
| `timer` | GP timers 0–7: periodic data events, `DATA_ILAT`/`DATA_IMSK`, SIDs `0xb + n` | [timer.md](timer.md) |
| `gpio` | Ports A–C: `DATA`/`DIR` and their set/clear/toggle, inputs injected by label; HRM ch. 20 checked | [gpio.md](gpio.md) |
| `pint` | PINT0/1 (PINT2 opt-in): level and edge latches, masks, aliases, SIDs `0x14`–`0x16`; HRM ch. 20 checked | [pint.md](pint.md) |
| `flash` | SPI NOR flash: READ/FAST READ/RDSR/RDID/WREN/WRDI/PP/SE over a per-run overlay | [flash.md](flash.md) |
| `spi2` | SPI2: FIFOs, TWC/RWC, TF/RF, data-request levels (SIDs `0x2e`/`0x2f`), the flash on SSEL1, the `0x40000000` window | [spi2.md](spi2.md) |
| `spi0` | SPI0: the link to the slave with a scriptable peer; TF latch, `ILAT`/`IMSK`, SID `0x25` | [spi0.md](spi0.md) |
| `uart` | UART0/1 registers; the teserial peer (`uart_peer` rules, `inject`) as a DMA endpoint; HRM ch. 25 checked | [uart.md](uart.md) |
| `defaults` | Status bits hardware sets by itself (`read_or`/`read_and`) and the post-INIT state | [defaults.md](defaults.md) |
| `time` | The event-driven time policy: cycles per MMR read/IDLE/`CYCLES` read, spin detector, forced ticks, events ordered with interrupts | [time.md](time.md) |
| `bootloader` | The installer wiring the subset onto a bus | (this page) |

## Storage and links

| Module | Device | Note |
| --- | --- | --- |
| `stream` | Paced DMA channels: the peripheral's element-by-element walk of a channel's registers and descriptors (`Dma::set_paced`); HRM ch. 19 checked | [stream.md](stream.md) |
| `spi` | A BF60x-style SPI controller in master or slave mode with paced DMA: SPI0 on the master and SPI2 on the slave, the bridge's two ends; HRM ch. 29 checked (`IMSK` at `0x30`, spi2 and spi0 too) | [spi.md](spi.md), [bridge.md](bridge.md) |
| `bridge` | The link between the cores: the shared word queues, the GPIO pin mirror, the boot ROM's `SlaveLink` over the same link; ADI registers HRM-checked (PA4 low likely SPI2_RDY) | [bridge.md](bridge.md) |
| `rsi` | MSI0, the eMMC host (DesignWare-style, IDMAC) and the card behind it over `images::emmc::EmmcImage` | [rsi.md](rsi.md) |
| `sport` | SPORT0/SPORT1 TDM halves at the frame rate, the inter-core TDM link, the codec port; HRM ch. 31 checked | [sport.md](sport.md) |
| `twi` | TWI0 and the codec, class-D amplifier, CS43131, CV regulator and CV DAC register models | [twi.md](twi.md) |

## The rest of the chip

| Module | Device | Note |
| --- | --- | --- |
| `cgu` | CGU0, succeed-instantly: lock bits, reconfiguration accepted, the clock tree | [cgu.md](cgu.md) |
| `dmc` | DMC0, succeed-instantly: IDLE, MEMINITDONE, SRACK | [dmc.md](dmc.md) |
| `rcu` | RCU0: boot mode, `SVECT0`, `MSG`/`BCODE` across resets, system reset requests | [rcu.md](rcu.md) |
| `wdog` | WDOG0: counting on the timeline, expiry to SEC source 3 and the RCU | [wdog.md](wdog.md) |
| `rtc` | RTC0: the field counter, delayed write completion with SID 0x3d | [rtc.md](rtc.md) |
| `can` | CAN0/1 at rest on the OS board: the control registers' repeats, the version words, `CANTX`, the unimplemented-address status bit; no controller | [can.md](can.md) |
| `usb` | USB0 controller, peripheral mode: registers, EP0 and bulk endpoints, DMA, SIDs 0x4d/0x4e, a scripted host peer; the host stack with CDC ACM, MSC (BOT/SCSI) and USB-MIDI bridges (`usb::host`) | [usb.md](usb.md) |
| (none) | MMRs the OS touches that no device claims: benign stubs and open items | [os_stubs.md](os_stubs.md) |
| `crc` | CRC0/1 engines: copy with byte mirroring, fill, compute, compare, LUTDONE | [crc.md](crc.md) |
| `mdma` | DMA18–21 at `0x200a0000` (2-D, streams through CRC0/1 to RAM or the panel) | [mdma.md](mdma.md) |
| `display` | SMC0 bank 0 and the ST7796 panel (GPIO bit-bang and SMC paths, reset, TE, `Frame`) | [display.md](display.md) |
| `psoc` | The PSoC responder: greeting, keys, LEDs, PMIC pass-through, power, battery, scripted input | [psoc.md](psoc.md) |
| `nordic` | The Nordic responder: greeting with the backplane revision, BLE-MIDI both ways | [nordic.md](nordic.md) |
| `teserial` | Framing for those peers, with the CRC-8 table found under either image | [teserial.md](teserial.md) |
| `script` | The input script (record/replay format) | [input_script.md](input_script.md) |
| `chip` | The installer for the above, the peers' attachment, the board's handles | [chip.md](chip.md) |
| — | What the bus and devices contribute to CPLB and protection faults | [faults.md](faults.md) |
| (bus) | `bus::measured`: the master's MMR reads that fault and the reset values of registers no model gives a value, measured on a unit by the hardware read pass | [measured.md](measured.md) |

These models also use a few hooks in the subset and the interfaces: the GPIO's listener and
input hooks (one listener API shared with the bridge's pin mirror: `gpio::add_listener`,
`subscribe_token`, `pin_token`/`Pins`; input tokens through `notify`, `quiet_input_token`), the
SMC0 bank 0 `Window` region in `bus::memmap::bf703()`, and `cpu_api::BusFault::illegal_address`.

## How the models fit together

- Every device returns `Backing` for registers it does not model, so those read back what was
  written. A device that reads a configuration register during a write (SPI2's
  `CTL`/`RXCTL`/`TXCTL`) stores it first (`util::store_backing`), because the bus stores a
  `Backing` write only after the callback.
- Interrupt sources reach the SEC through `DeviceCtx::notify` with a `sec::Request`:
  `Raise(sid)` for completion-style sources (DMA done, timer tick), `RaiseIfNotPending(sid)` for
  level-style sources re-evaluated after every access (SPI2's data requests, SPI0's TF, the
  PINTs); the SEC owns the pending set, so the "raise unless pending" test is where the state is.
  The SEC tells registered listeners when a source is retired by `SEC0_END` (token = the sid) so
  they re-evaluate their levels. The SEC pulses the bus's IVG11 line; the core latches it in
  `ILAT`.
- The GPIO tells the PINT a port's value after every change (a notification carrying the value);
  an input change asks for a re-evaluation, an output change only updates the mirror.
- The DMA model owns the peripheral side of its channels (`DmaEndpoint`): the UART peer answers
  the bytes a TX transfer sends, and the DMA model writes the replies into the RX autobuffer
  ring. `Capture` endpoints record streams (`spi0_tx.bin`, `uart0_tx.bin`).
- Inputs from outside (pin edges, injected frames) are scheduled events on the GPIO and DMA
  devices (`Gpio::input_token`, `dma::Token::Inject`), fired by the board or a test.
- Delays are expressed in core cycles at `cclk_hz` (400 MHz) and converted to the timeline's
  nanoseconds with `util::cycles_ns`.
- A **paced** DMA channel (`Dma::set_paced`) is walked by its peripheral
  (`stream::PacedChannel`) at the peripheral's rate; the `dma` device keeps `STAT` and the SID.
  Devices on different buses share a link object and tell each other with
  `DeviceCtx::schedule_for` ([bridge.md](bridge.md)); `gpio::Gpio::add_listener` lets
  `bridge::PinMirror` copy a pin's level onto the other core's GPIO input.

## Reviewed against the HRM

- `cgu`: Tables A-3, 3-10, 3-11, 3-16.
- `dmc`: Tables A-30, 12-12, 12-27; `CTL` bit 12 is PPREF, SRREQ is bit 3.
- `rcu`: Tables A-48, 35-4, 35-9, 35-16; `MSG`/`SVECT0` kept across a system reset as observed.
- `wdog`: Tables A-78, 22-2, 22-5; `CNT` locked while enabled, pre-loads `STAT` while disabled.
- `rtc`: Tables A-49, 23-8, 23-9, 23-12; `STAT` read-to-clear, writes complete at the next 1 Hz tick.
- `sec`: Tables A-51, 8-2, 8-5, 8-12, 8-23, 8-26; SCTL IEN is bit 0 and SEN bit 2, held sources forwarded on enable, priority arbitration; RESET bits kept stored as observed.
- `timer`: Tables A-71, 21-25, 21-26, 21-28, 21-29, 21-30, 21-36; `RUN` writable, aliases read 0, masked requests do not latch; mask reset values kept at the observed 0.
- `rsi`: Tables A-36, 33-2, 33-5, 33-20, 33-22, 33-26, 33-28, 33-29, 33-38; DesignWare names map one-to-one, `BUSMODE.SWR` self-clears.
- `twi`: Tables A-74, 26-2, 26-7, 26-8, 26-9, 26-10, 26-12, 26-14, 26-15; `MSTRCTL` bit 2 is DIR, `DCNT` counts down per byte.
- `crc`: ch. 14, Tables 14-3, 14-6, 14-12–14-14, 14-18, A-5/A-6; INEN set/clear reads,
  verify-mode reference and DCNTCAP, transfer-mode compare and auto-clear timing
  ([crc.md](crc.md)).
- `mdma`: ch. 19, Tables 19-26, 19-30, 8-2, A-18–A-22; `STAT.RUN` 2 while transferring,
  IRQDONE only with `CFG.INT`, SIDs 56–58 for DMA18–20, `STAT` bus widths read `0x6000`
  (Table 19-5) ([mdma.md](mdma.md)).
- `display` (SMC0 part only): ch. 10, Tables 10-3–10-5, A-52; bank 0 accesses fault while
  `SMC0_B0CTL.EN` is 0; `B0CTL`/`B0TIM`/`B0ETIM` reset to the Figure 10-13–10-15 values; the
  bank's address and size are data-sheet facts, not the HRM's ([display.md](display.md)).
- `psoc`, `nordic` (UART/DMA-facing parts only): Tables 19-3, 19-7, 19-26, §UART p. 1038;
  channel binding DMA10/11 and DMA12/13 confirmed ([psoc.md](psoc.md), [nordic.md](nordic.md)).

## The replay test

`crates/devices/tests/refboot_replay.rs` replays a reference run's `mmr.log` through the subset
and compares every read (see the test's doc comment); it needs the maintainers' reference runs
and skips without them. Lines the reference emulator's core and step loop produce are the
board's (`interrupt`, `rti`, `idle`, `raise`, `time-forced`, `delay`, `stub`, `bootkernel`);
their wording lives in `time.rs`.

## Not modelled

Not modelled yet: the PMIC behind the PSoC beyond pass-through, **PKTE** (the bootloader's CRC
and image handling use it; its registers are plain memory, and the bootloader only reads back
what it wrote), the **OTP** API, **UART** FIFOs and real serial timing, **timers** as counters
(`CNT`, PWM modes), and **DMA** error conditions.
