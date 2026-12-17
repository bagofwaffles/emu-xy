# USB0 (`devices::usb`)

**HRM:** chapter 28, "USB 2.0 On-The-Go Dual-Role Device Controller (USB)", HRM Rev 1.0, read for
peripheral (B-device) mode. Register addresses: Table A-77 (PDF p. 2209), base `0x200d0000`; the
device claims `0x200d0000..0x200d0400`. SEC sources, Table 28-3 (p. 1229): 77 (`0x4d`) `USB0_STAT`
and 78 (`0x4e`) `USB0_DATA` (the DMA interrupt). The host stack and its class bridges
(`usb::host`) are in the later sections.

Sources: the HRM chapter for every bit; the firmware's own accesses (its polls, access widths)
for what the firmware does, marked `// observed:` in the tests. No firmware code, strings, tables or register sequences
were copied. The tests' firmware sides were written from HRM bit names.

## Registers

Offsets are from the base. "Flat" endpoint registers sit at `0x100 + 0x10·n` (n = 0..11). The
`0x10`–`0x1f` window shows the flat registers of endpoint `INDEX`, so `TXMAXP` is at `0x10`, the
CSR at `0x12`, `RXMAXP` at `0x14`, `RXCSR` at `0x16` and the count at `0x18`. With `INDEX` ≥ 12
the window reads 0 and ignores writes. Reset values are those of Table A-77.

| Offset | Register | Table (PDF page) | Model |
| --- | --- | --- | --- |
| `0x00` | `FADDR` | 28-54 (p. 1392) | 7-bit function address; SETUP/IN/OUT answer only it |
| `0x01` | `POWER` | 28-83 (p. 1435) | reset `0x20` (HSEN); SOFTCONN, HSEN, RESUME, SUSEN, ISOUPDT R/W; HSMODE, SUSPEND RO; RESUME clears SUSPEND |
| `0x02` | `INTRTX` | 28-65 (p. 1408) | RC by byte; EP0 is bit 0 |
| `0x04` | `INTRRX` | 28-63 (p. 1402) | RC by byte |
| `0x06` | `INTRTXE` | 28-66 (p. 1411) | reset `0x0fff` |
| `0x08` | `INTRRXE` | 28-64 (p. 1405) | reset `0x0ffe` |
| `0x0a` | `IRQ` | 28-67 (p. 1414) | RC; a read also clears `POWER.SUSPEND` (Table 28-83) |
| `0x0b` | `IEN` | 28-61 (p. 1399) | reset 0 |
| `0x0c` | `FRAME` | 28-58 (p. 1396) | the 11-bit frame of the host's last SOF |
| `0x0e` | `INDEX` | 28-62 (p. 1401) | 4 bits |
| `0x0f` | `TESTMODE` | 28-89 (p. 1444) | stored only |
| `0x20 + 4n` | `FIFOn` | — | each byte of an access pops (read) or pushes (write) one FIFO byte, little-endian |
| `0x60` | `DEV_CTL` | 28-14 (p. 1304) | SESSION, HOSTREQ R/W; VBUS (4:3) from the input; BDEVICE while in session; HOSTMODE 0; writing SESSION = 1 sets SOFTCONN |
| `0x62`/`0x63` | `TXFIFOSZ`/`RXFIFOSZ` | 28-91 (p. 1446), 28-87 (p. 1441) | indexed; Tx capacity `8 << SZ` |
| `0x64`/`0x66` | `TXFIFOADDR`/`RXFIFOADDR` | 28-90 (p. 1445), 28-86 (p. 1440) | indexed; stored only |
| `0x78` | `EPINFO` | 28-31 (p. 1337) | RO `0xcc`: 12 Tx, 12 Rx endpoints |
| `0x79` | `RAMINFO` | 28-84 (p. 1438) | RO `0x8c`: 8 DMA channels |
| `0x7a` | `LINKINFO` | 28-68 (p. 1416) | stored, reset `0x5c` |
| `0x7b` | `VPLEN` | 28-93 (p. 1449) | stored, reset `0x3c` |
| `0x7c`–`0x7e` | `HS_EOF1`, `FS_EOF1`, `LS_EOF1` | 28-60, 28-59, 28-74 (pp. 1398, 1397, 1426) | stored, resets `0x80`, `0x77`, `0x72` |
| `0x7f` | `SOFT_RST` | 28-88 (p. 1443) | RST/RSTX reset the controller; self-clearing |
| flat `+0x0` | `EP[n]_TXMAXP` | 28-52 (p. 1389) | max packet in bits 10:0 |
| flat `+0x2`, n = 0 | `EP0_CSR0_P` | 28-28 (p. 1332) | see "EP0" |
| flat `+0x2` | `EP[n]_TXCSR_P` | 28-50 (p. 1384) | see "Endpoints" |
| flat `+0x4` | `EP[n]_RXMAXP` | 28-47 (p. 1377) | |
| flat `+0x6` | `EP[n]_RXCSR_P` | 28-45 (p. 1372) | see "Endpoints" |
| flat `+0x8` | `EP0_CNT0`, `EP[n]_RXCNT` | 28-26 (p. 1327), 28-43 (p. 1365) | RO: bytes still in the received packet |
| flat `+0xa`–`+0xd` | `TXTYPE`, `TXINTERVAL`, `RXTYPE`, `RXINTERVAL` | 28-53, 28-51, 28-48, 28-46 | stored only |
| flat `+0xf`, n = 0 | `EP0_CFGDATA` | 28-25 (p. 1325) | RO `0x1e` |
| `0x200` | `DMA_IRQ` | 28-18 (p. 1311) | RC; bit n set when channel n finishes with IE |
| `0x204 + 0x10n` | `DMA[n]_CTL` | 28-17 (p. 1308) | see "DMA" |
| `0x208 + 0x10n` | `DMA[n]_ADDR` | 28-15 (p. 1306) | advances as bytes move |
| `0x20c + 0x10n` | `DMA[n]_CNT` | 28-16 (p. 1307) | counts down to 0 |
| `0x380` | `VBUS_CTL` | 28-92 (p. 1448) | INVDRV, DRVOD, DRVIEN R/W; DRVINT W1C (never set); DRV 0 |
| `0x381` | `BAT_CHG` | 28-10 (p. 1300) | stored only |
| `0x394` | `PHY_CTL` | 28-81 (p. 1433) | EN (bit 7) and DIS (bit 4) gate the attach |

Everything else in the window, including the multipoint registers `0x80`–`0xdf`, the
`0x300`–`0x37f` area, `PLL_OSC` (`0x398`, Table 28-82), the LPM registers and the unknown 16-bit
read the OS makes at `0x6c`, goes to the bus's backing store (`MmrRead::Backing`). That
decision is made by the first byte of an access.

## Behaviour

- **Inputs**: VBUS level 0–3 ([`input_vbus`]) and the cable ([`input_cable`]: plugged = VBUS 3)
  come in as event tokens or as notifications from another device. If VBUS is 2 or more, the
  B-device session starts (`DEV_CTL.SESSION`). If VBUS falls below 2 during a session, the
  session ends with `IRQ.DISCON` and EP0 goes idle (HRM pp. 1262–1263). The inputs survive every
  reset.
- **Attach**: the host sees the device when the cable is in, SESSION is set, `PHY_CTL.EN` is set
  with DIS clear, and `POWER.SOFTCONN` is set. Otherwise every token gets `NoResponse`.
- **Interrupts**: the `USB0_STAT` level is `IRQ & IEN | INTRTX & INTRTXE | INTRRX & INTRRXE`. When
  it is high, the SEC is asked to `RaiseIfNotPending(77)`. This happens after every access, event
  and peer poll, and on the SEC's retire notification. `DMA_IRQ != 0` does the same for 78. **The
  board must register the controller with `Sec::add_retire_listener` for 77 and 78**; without
  that, a level still high at `END` is not raised again. The OS board does this
  (`board::os_usb`, "On the OS board" below).
- **Bus reset** (from the peer), HRM pp. 1270–1271: `FADDR` and `INDEX` go to 0, the FIFOs are
  flushed and the CSRs cleared, `INTRTXE`/`INTRRXE` go to all-enabled, and `IRQ.RSTBABBLE` is
  set. `HSMODE` is set when HSEN is set and the host offers high speed. `IRQ` and `VBUS_CTL` are
  untouched.
- **SOFT_RST** and **`Device::reset`**: all registers go to their reset values. SOFT_RST keeps
  `PHY_CTL` and `VBUS_CTL`; `Device::reset` (system reset) clears them. Both keep the inputs and
  the peer.
- **EP0** (`CSR0_P`, Table 28-28):
  - A SETUP is always ACKed. Its 8 bytes go to the FIFO, with RXPKTRDY and `INTRTX` bit 0 set.
  - If a SETUP arrives before the last transfer ended, it sets SETUPEND and drops the loaded Tx
    packet.
  - The CSR bits:
    - SPKTRDY clears RXPKTRDY;
    - DATAEND marks the last packet;
    - TXPKTRDY hands the packet to the next IN;
    - SENDSTALL answers the next data or status token with STALL and sets SENTSTALL (W0C);
    - SSETUPEND clears SETUPEND;
    - FLUSHFIFO flushes and self-clears.
  - Status stages:
    - In an IN-data request, the host's zero-length OUT after the DATAEND packet ends the
      transfer.
    - In a no-data or OUT-data request, an IN after DATAEND gets a zero-length packet and ends
      it.
    - Each stage end sets `INTRTX` bit 0.
- **Endpoints 1–11** (Tables 28-50, 28-45):
  - The model is single-buffered: DPB is ignored, and the Tx capacity is `8 << TXFIFOSZ.SZ`.
  - **IN side:**
    - An IN token takes the packet if TXPKTRDY is set and NAKs otherwise; SENDSTALL makes it
      STALL.
    - A sent packet sets `INTRTX` bit n unless DMAREQEN and DMAREQMODE are both set (Table 28-8).
    - NEFIFO reads 1 while Tx bytes are loaded.
  - **OUT side:**
    - An OUT token is NAKed while RXPKTRDY is set; FIFOFULL reads 1 with it.
    - Otherwise it sets RXPKTRDY and `INTRRX` bit n. With DMAREQEN set, the interrupt comes only
      for a short packet in DMA mode 1 (Table 28-7).
    - Writing RXPKTRDY = 0 releases the packet.
    - With AUTOCLR, unloading a full max-size packet clears RXPKTRDY.
  - INCOMPTX, SENTSTALL, URUNERR, INCOMPRX and ORUNERR are W0C. FLUSHFIFO and CLRDATATGL
    self-clear.
- **DMA** (Table 28-17, pp. 1294–1296, 1308–1311):
  - Setting EN schedules a step `DMA_STEP_NS` later. Each step works as follows:
    - Tx mode 0 copies `CNT` bytes from memory into the endpoint's FIFO.
    - Tx mode 1 copies one packet of at most `TXMAXP` bytes. With AUTOSET, a full packet sets
      TXPKTRDY, and the channel waits until that packet has gone out.
    - Rx copies the smaller of `CNT` and the bytes in the FIFO to memory; AUTOCLR applies.
  - `ADDR` advances and `CNT` counts down.
  - At the end, EN clears; with IE, the channel's `DMA_IRQ` bit is set (HRM p. 1311).
  - A bus fault on the memory side, or an endpoint above 11, sets ERR.
  - Writing EN = 0 drops a pending step.
- **Host peer** (`usb::peer`):
  - The controller polls the peer `PEER_KICK_NS` after anything the host could notice changes:
    a CSR, `FADDR`, `POWER`, `PHY_CTL` or `DEV_CTL` write, a DMA AUTOSET, or an input.
  - The peer also asks for its own next poll.
  - A kick can poll the peer early, so a peer that waits checks `now_ns`.
  - The peer's state is written inside the controller's snapshot. The peer must be attached
    before a restore.

## Firmware behaviour relied on (`// observed:`)

- The device-mode bring-up order (PHY on, SOFTCONN off with HSEN, `IEN` =
  SUSPEND|RESUME|RSTBABBLE, endpoint enables zeroed, SOFTCONN on): the OS's USB device init at
  `0x8c060244` and the bootloader's update path.
- The OS's routine at `0x8c0603a0` sets `CSR0.FLUSHFIFO` with a 16-bit access at the flat address
  and polls TXPKTRDY until it reads 0. The model clears TXPKTRDY on the flush, so the loop ends on
  its first read.
- The OS's routines at `0x8c05ff4c` and `0x8c07003c` loop while the channel's `DMA_IRQ` bit is 0,
  then read the channel's `CTL`. The model sets that bit when an `IE` channel finishes, so the
  loop ends a DMA step after `EN` is set.
- The bootloader polls `DMA0_CTL.EN` until it clears. The model clears EN when a channel
  finishes.

## Assumptions (not in the HRM, or not settled by it)

- Bus reset leaves `IEN` as it was. The HRM says only "enables all interrupts", which is read
  here as the endpoint enables.
- SOFT_RST leaves `PHY_CTL` and `VBUS_CTL`. The HRM gives no list.
- `FRAME` changes only on a peer SOF. There is no free-running frame counter.
- The DMA step latency (`DMA_STEP_NS` = 2 µs) and the peer kick delay (`PEER_KICK_NS` = 1 µs) are
  model choices. They are minimums: the machine fires due events at a quantum's end, so a
  step or poll can run later than its due time. The controller takes any event at or past the
  pending due time as that step (fixed on `os-usb`: an exact match dropped a late poll and
  left the stale due time blocking every later kick; `late_peer_poll_runs_and_later_kicks_reach_the_peer`,
  `tx_dma_with_late_events_completes`).
- Table 28-8 (titled for "Receive Packet Ready Bit = 0") is read as the Tx side's interrupt rule,
  following the text before it ("prompt the loading of all packets").
- `CNT0`/`RXCNT` count down as the FIFO is unloaded.
- The FIFOs are single-buffered.

## Isochronous endpoints

With `TXCSR_P.ISO` / `RXCSR_P.ISO` set:
- iso IN with TXPKTRDY clear: a zero-length packet goes out and URUNERR is set, no NAK (HRM
  Fig 28-18).
- iso OUT into an endpoint whose RXPKTRDY is still set: the packet is lost and ORUNERR is set;
  the host sees no handshake (`Handshake::Ack`, USB 2.0 §5.6.4; HRM Fig 28-19).
- SENDSTALL has no effect on an iso endpoint (Table 28-34).
- FRAME still changes only on a peer SOF; the host sends one every 125 µs at high speed or every
  1 ms at full speed (HRM p. 1252) while a periodic bridge streams, and none otherwise.

Test: `usb::tests::isochronous_in_and_out_endpoints`.

## Not modelled

- Host mode (HOSTMODE is always 0; the multipoint registers go to backing).
- OTG session request and HNP, LPM, test modes.
- `POWER.ISOUPDT` (an iso IN packet held until the next SOF): the bit is R/W only; a loaded
  packet goes out on the next IN. Iso endpoints are otherwise served as below.
- Rx DMA mode 1: it is run as mode 0 with a `usb dma<n> rx mode 1 not modelled` log line.
- Data toggles and double buffering.
- `VBUS_CTL.DRV`/`DRVINT`: the controller never drives VBUS as a B-device.

Tests: `crates/devices/src/usb/tests.rs` (24). They cover:

- reset values and the init sequence;
- the VBUS session and disconnect, and inputs by notification;
- read-to-clear and the level with re-raise;
- the three resets;
- a scripted enumeration (reset, GET_DESCRIPTOR, SET_ADDRESS(5) with 2 ms recovery,
  SET_CONFIGURATION(1));
- attach gating, SETUPEND and stall, and bulk IN/OUT;
- suspend, resume and SOF;
- polls 14 and 15 and the bootloader EN poll;
- Tx DMA mode 1 with AUTOSET, and DMA errors;
- a snapshot taken mid-enumeration.

## The host stack and class bridges (`usb::host`)

The host side of the cable, as a [`HostPeer`]: `Host` enumerates the device through `HostPort`
and then serves pluggable `ClassBridge`s. Front ends hold the bridges' handles (`Rc`, no
threads) and fire `usb::input_host_wake()` after queueing work, so the host polls at once
rather than at its next idle tick.

Sources: USB 2.0 (§5.5.3 the first GET_DESCRIPTOR at `bMaxPacketSize0` 64, §7.1.7.3 TATTDB
100 ms, §7.1.7.5 TRSTRCY 10 ms, §9.2.6.3 the 2 ms SET_ADDRESS recovery,
§9.4 the standard requests, §9.6 the descriptors; the IAD ECN), CDC 1.2 with PSTN 1.2 (§6.3.10-12 SET/GET_LINE_CODING,
SET_CONTROL_LINE_STATE, Table 17 the line coding), MSC BOT 1.0 (§3 the class requests, §5 the
CBW/CSW, §5.3.4 reset recovery, §6.3 CSW checks, §6.7 the host/device cases), T10 SPC-4 and SBC-3
(the commands below), USB-MIDI 1.0 (§4 and Table 4-1 the event packet, §6 the MIDIStreaming
interface). Each source file cites its sections.

- **Enumeration** (`host/mod.rs`, `control.rs`, `desc.rs`): attach debounce, a high-speed bus
  reset, GET_DESCRIPTOR(DEVICE, 64), SET_ADDRESS(1), GET_DESCRIPTOR(DEVICE, 18), the
  configuration's first 9 bytes then `wTotalLength`, SET_CONFIGURATION(1). The bridges bind to
  the parsed configuration; interfaces nobody claims are listed in `HostInfo::unclaimed`. A
  failed request leaves the host in `Failed` until the cable is pulled.
- **CDC ACM** (`host/cdc.rs`): binds the communication interface (02/02) and its data interface
  (the union descriptor's subordinate, else the next interface). SET_LINE_CODING,
  SET_CONTROL_LINE_STATE(DTR|RTS), GET_LINE_CODING, then bulk OUT from a `BytePipe` and bulk IN
  into it. `MemPipe` is the in-memory pipe; a pty is the front end's job. Every bulk transfer is
  also kept with its guest time (`CdcHandle::take_transfers`): an OUT transfer carries at most
  4096 bytes of the pipe, and an IN transfer ends with a short packet (a zero-length one
  included) or at 4096 bytes (USB 2.0 §5.8.3). A transfer cut by a detach: what came in is
  kept, an OUT one in flight is dropped with an error. Snapshot tag `CDC2` (with the transfer
  in progress).
- **MSC BOT** (`host/msc.rs`): GET_MAX_LUN (a STALL means one LUN), then INQUIRY (EVPD 0),
  TEST UNIT READY with REQUEST SENSE between tries (three), READ CAPACITY(10), MODE SENSE(6)
  for the WP bit. `MscHandle::read10`/`write10`/`submit` queue commands for LUN 0;
  `take_completion` gives the data, residue, outcome and, after CSW status 1, the sense. A
  STALLed data stage is cleared and the CSW read; a STALLed CSW is cleared and read once more;
  a phase error, a STALLed CBW or an invalid CSW leads to reset recovery. Commands are taken
  only once the bring-up is done, so one submitted earlier waits; one in flight or still queued
  when the device goes away (unbind) completes with `Outcome::Transport("detached")`.
- **The input script** (`host/script.rs`): `ScriptHost` wraps the
  `Host` as the controller's peer and applies the script's `usb` events at each poll
  ([input_script.md](input_script.md), "USB"): mass-storage events as READ(10)/WRITE(10) of at most
  128 blocks through the MSC bridge, CDC sends as single transfers through the CDC bridge's
  pipe, and a log of everything for `usb.log` and `cdc.log` ([cli.md](../cli.md), "Outputs").
  Snapshot tag `UST1`, after the host's `UHS3`, with the queue, the running event and the
  outputs. `usb msc eject` (START STOP UNIT, LoEj 1, Start 0, through the MSC
  bridge's `MscHandle::start_stop_unit`), and `usb reset` (`Host::reset_bus`: the bridges unbind,
  the host resets the bus at its next poll and enumerates again) and `usb config <value>`
  (`Host::set_configuration`: SET_CONFIGURATION on EP0 when it is free, the bridges bound
  afresh to the configuration with that value when it ends). The eject and the configuration
  are jobs of kinds 3 and 4 in the `UST1` job list; a
  SET_CONFIGURATION in flight is the host's own control transfer in `UHS3`.
- **USB-MIDI** (`host/midi.rs`): binds the MIDIStreaming interface (01/03) and its Audio
  Control interface (the IAD's first, else the 01/01 just before it). `MidiHandle` queues event
  packets both ways; `encode`/`decode` turn MIDI byte streams into packets and back (running
  status, SysEx, real time). Reserved CINs 0 and 1, which include the all-zero padding, are
  dropped.

Firmware behaviour relied on (`// observed:`): the composite is MIDI + CDC + MSC + MTP with IADs and a `wTotalLength` counting every
alternate, so the parser keeps all alternates; the MIDI OUT jack's source pins come out wrong
beyond the first, so the MIDI bridge does not read jack descriptors; the Device Identification
VPD page (0x83) reports a wrong length, so the MSC bridge sends INQUIRY with EVPD 0 only; the
firmware's endpoint-halt clear does not reset the data toggle, which does not matter here
because toggles are not modelled.

Assumptions and limits: data toggles are not tracked (the controller does not model them); no SOF is
sent unless a periodic bridge streams (audio); SET_INTERFACE is sent by the audio bridge
only; the CDC notification endpoint is not polled; one configuration (value 1) and device
address 1; MSC commands run on LUN 0 only, one at a time; NAKed transfers are retried every
125 µs and an idle host polls every 1 ms; a control transfer times out after 5 s.

Not done yet: MTP (the composite's fourth function, which the host leaves
unclaimed) and host mode (the controller as A-device).

Tests: `crates/devices/src/usb/host/tests.rs` runs a device-side responder written against
the controller's registers: the composite enumeration, a stalled descriptor and re-attach, the
CDC line coding and an echo, MIDI packets both ways, MSC bring-up with READ(10)/WRITE(10),
a stalled out-of-range READ(10) with its sense, and a snapshot in the middle of a READ(10);
and the input script's `script_*` tests: events waiting for the unit, then a write/read round
trip, a failed read with its sense and a whole-LUN dump; a write file that is not whole blocks;
CDC sends and their capture; unplug in the middle of a dump and re-plug; a snapshot mid-dump;
an eject answered GOOD with the cable still in and a read after it; a bus reset and
SET_CONFIGURATION 0 then 1 with the unit back; a snapshot with an eject and a configuration
queued.
Unit tests cover the descriptor parser, the line coding, the MIDI codec and the CBW/CSW and
SCSI codecs (12).

## On the OS board (`board::os_usb`)

- **Wiring**: the master's bus gets the controller as device 19, after the core timer. It is
  the SEC retire listener of 77 and 78 (`os_usb::retire_listeners`, passed to
  `bootloader::install_with` through `Extras::sec_retire_listeners`). The controller's DMA is
  its own bus master (`USB_DMAn_*`), so no system DMA channel or pacing entry is involved.
  The slave has no USB.
- **Detached** (the default, no `[usb]`): no peer, VBUS 0. The OS's `init usb` boot step
  (master, about 2.887 s into a content run) reads `POWER` = `0x20`, `IEN` = 0 and
  `PHY_CTL` = 0, the Table A-77 reset values. It then completes, and `init_controllers`
  follows at 3.094 s. observed: the bring-up
  writes `PHY_CTL` = `0x80` (EN), `POWER` = HSEN, `IEN` = SUSPEND|RESUME|RSTBABBLE,
  `INTRTXE`/`INTRRXE` = 0, `INDEX` = 0, both indexed max-packet registers = 64, `SOFT_RST` =
  RST|RSTX, and finally `POWER` = SOFTCONN|HSEN. SOFTCONN is set whether or not VBUS is
  present. Every one of those accesses is served by the device; none falls to the backing
  store (`crates/cli/tests/os_usb.rs`, the detached test).
- **`[usb]`** board option:
  - `host = true` puts the host behind the cable, with the USB-MIDI, CDC ACM (an
    in-memory pipe) and MSC BOT bridges.
  - `plug_ms` sets when the cable goes in (default 3000: after the `init usb` label at
    2.887 s, before the bring-up writes at 3.089–3.094 s). `plug = false` (default true) leaves
    it out until the input script's `usb plug`; it is in `config_hash` only when false.
  - The input script's `usb` events ([input_script.md](input_script.md), "USB") reach the host
    through `devices::usb::host::script`; the run's outputs are `usb.log`, `cdc.log` and the
    read files, and the report adds the MSC and CDC state and READ CAPACITY's answer
    ([cli.md](../cli.md), "Outputs"). The plug is an
    `input_cable(true)` event on the master's timeline, scheduled after the machine's reset.
    The host's first poll finds the PHY off and waits; the OS's `POWER` write with SOFTCONN
    kicks it, and it enumerates.
  - The run report (`os_report.txt`, and the board report printed by the tests) ends with the
    host's view: the device descriptor, the configuration, the IADs, each interface with its
    class and endpoints, the bridges that bound and the interfaces left unclaimed.
- **Enumeration from reset** (`[usb] host = true`, the content board, run to 3.4 s;
  `the_host_enumerates_the_os_from_reset`): the host reaches Configured at address 1.
  observed (all values below are what this OS image returns, not from a specification):
  - Device: bcdUSB 2.00, class 00/00/00 (per interface), EP0 64 bytes, VID 0x2367,
    PID 0x8021, bcdDevice 0x0257, **3 configurations**.
  - Configuration 1 (the one the host takes, as it always takes the first): 258 bytes,
    4 interfaces, attributes 0xc0 (self-powered), 500 mA, no IADs:

    | Interface | Alt | Class/sub/proto | Endpoints |
    |---|---|---|---|
    | 0 | 0 | 01/01/00 AudioControl | none |
    | 1 | 0 | 01/02/00 AudioStreaming | none |
    | 1 | 1 | 01/02/00 AudioStreaming | 0x85 isochronous IN, 368 |
    | 2 | 0 | 01/02/00 AudioStreaming | none |
    | 2 | 1 | 01/02/00 AudioStreaming | 0x06 isochronous OUT, 368; 0x83 isochronous IN, 4 |
    | 3 | 0 | 01/03/00 MIDIStreaming | 0x08 bulk OUT, 512; 0x87 bulk IN, 512 |

  - The USB-MIDI bridge binds interface 3. The audio interfaces 0–2 stay unclaimed unless
    `[usb] audio = true` (the UAC bridge, below).
- **Configurations.** The host reads every configuration
  (GET_DESCRIPTOR(CONFIGURATION) with descriptor index 0, 1, 2; USB 2.0 §9.4.3) and sets the one
  `[usb] config = N` names, a 1-based ordinal (default 1), with SET_CONFIGURATION of its
  bConfigurationValue (§9.4.7). A number past bNumConfigurations fails the enumeration
  (`configuration N chosen, the device offers M`). The run report lists every configuration
  with a raw hex line. observed (this OS image, `the_host_enumerates_the_os_from_reset`):

  | Index | bConfigurationValue | iConfiguration | bmAttributes | bMaxPower |
  |---|---|---|---|---|
  | 0 | 1 | 0x04 | 0xc0 | 0xfa (500 mA) |
  | 1 | 2 | 0x0f | 0xc0 | 0x32 (100 mA) |
  | 2 | 3 | 0x1a | 0xc0 | 0x01 (2 mA) |

  The three are byte for byte the same 258 bytes except bytes 5, 6 and 8 of the header and the
  string indices of the interfaces and jacks: the same audio + MIDI function, offered at three
  power levels. With `config = 2` the OS accepts SET_CONFIGURATION 2, the host reaches
  Configured and the MIDI bridge binds interface 3 (`configuration_two_is_set_and_binds_midi`);
  configuration 3 is not run on the OS (only in the unit tests). There is no CDC ACM, MSC or MTP interface in any of them, so the CDC and MSC
  bridges bind nothing on the OS board; they stay tested against the synthetic devices of
  `usb::host::tests`.
- **Plug after bring-up**: `plug_ms` later than the bring-up (3700 is used) works the same way:
  the cable event raises VBUS, the OS has SOFTCONN set already, and the host enumerates at
  once. A snapshot taken before the plug time restores into the same board file and is the
  fast start of `usb_midi_both_ways`. A snapshot of a board without `[usb]` is refused by one
  with it (`os_snap::config_hash`, and the USB1 device refuses a peer present on one side
  only); that is intended.
- **MIDI** (`usb_midi_both_ways`, host plugged at 3.7 s, content board from its 3.6 s
  snapshot; `board::os_usb::midi_send`/`midi_receive`). The descriptors (USB-MIDI 1.0 §6):
  one embedded IN jack 0x15 behind bulk OUT 0x08 and one embedded OUT jack 0x17 behind bulk
  IN 0x87, so one cable (0) each way. observed:
  - Host to OS: a note-on (`09 90 3c 64`, cable 0, CIN 9, USB-MIDI 1.0 Table 4-1) on bulk OUT
    at 5.0 s, the first input of the run, is taken (no packet left pending, no transfer error)
    and played: the audio tap's peak goes from 0 idle to 0x08882ef0 over the 300 ms after it
    (0x0008aded in the 300 ms after the note-off).
  - OS to host: nothing on bulk IN, idle, after a note key or after the USB note, because
    the factory project has every track's MIDI channel off: the sequencer (at 0x8d593a70)
    sends a note only when the signed byte `[0x8409d2c8] + 0x58 + track` (data.cpp's setter
    at 0x8d587c48, from the settings page's channel list) is 0..15, and it is -1 on all 16.
    With track 1's byte set to 5 the C4 key gives `09 95 3c 7f` then `08 85 3c 00` on bulk IN
    (channel 6, velocity 127). Clock out is bit 1 of midi.cpp's flags 0x84ec3b0c
    (`midi_clock` 1 sets only bit 0, receive); with it set, F8 runs at once (5 in the
    100 ms before PLAY), PLAY sends FA, then 48 F8 in the next second (24 per beat at 120 BPM).
    `crates/cli/tests/os_midi_out.rs` writes both bytes directly; the menu route to them is
    not scripted.
  - A note key (C4, PSoC key 0x21) with the host attached sounds as without one: peak
    0x09c77c71 at 5.6 s after a USB note (`os_usb::usb_midi_both_ways`, which asserts it) and
    at 5.000, 5.0005 and 5.001 s before any (CLI, host plugged at 3.7 s after the 3.6 s
    snapshot).
- **Audio class (UAC1)**, from the descriptors above
  (USB Audio 1.0, bInterfaceProtocol 00):
  - Formats: Type I PCM (format tag 0x0001), 2 channels, 4-byte subframes with 32 valid bits,
    one discrete rate, 44100 Hz (`0b 24 02 01 02 04 20 01 44 ac 00`, the same on both
    streaming interfaces).
  - OS to host (capture): interface 1 alt 1, iso IN 0x85, attributes 0x25 (asynchronous,
    implicit feedback data endpoint), max packet 368, bInterval 4 (one packet per 1 ms at high
    speed). 44.1 frames of 8 bytes per ms: 352 or 360 bytes a packet; 368 allows 46 frames.
    Terminal link 12 (an output terminal of type USB streaming fed by input terminal 11, type
    0x0602).
  - Host to OS (playback): interface 2 alt 1, iso OUT 0x06, attributes 0x05 (asynchronous),
    max packet 368, bInterval 4, bSynchAddress 0x83; iso IN 0x83, attributes 0x11 (feedback),
    4 bytes, bRefresh 2: the rate as 16.16 samples per microframe (USB 2.0 §5.12.4.2).
    Terminal link 1 (input terminal type USB streaming, feeding output terminal 2, a speaker,
    0x0301).
  - Requests: SET_INTERFACE alt 1 on each streaming interface to start it (alt 0 stops it), and
    SET_CUR of the sampling frequency control on each endpoint (bmRequestType 0x22, wValue
    0x0100, wIndex the endpoint, three bytes 0x44 0xac 0x00); both endpoints have the control
    (class-specific endpoint descriptor attributes 0x01).
  - **Bridged** (`devices::usb::host::uac`, `[usb] audio = true`). The
    bridge claims the AudioStreaming interfaces (the AC interface stays MIDI's), sends
    SET_INTERFACE alt 1 then SET_CUR 44100 per stream, and from then on the host's frame clock
    calls it every microframe: one iso transaction per endpoint per service interval
    (`2^(bInterval-1)` microframes), no retry. Capture frames (left-justified to 32 bits) queue
    for `UacHandle::take_captured` (10 s at most, oldest dropped); playback frames from
    `UacHandle::play` go out paced by the feedback value (zeros when the queue is empty).
  - Feedback: USB 2.0 §5.12.4.2 gives 16.16 per microframe at high speed. observed: the OS
    sends 10.14 frames per 1 ms frame (0xb0660, 44.0996 kHz) at high speed; as Linux's
    snd-usb-audio does, the bridge takes whichever reading is within 25 % of nominal.
  - Results (`cli/tests/os_usb.rs::usb_audio_both_ways`, 3.7 s plug, USB note-on at 5.0 s):
    capture runs at 1001.7 packets/s of 352 or 360 bytes; the stream is the DAC tap's default
    slots sample for sample (cross-correlation r 1.0000, gain 1.0000, 120 frames behind the
    tap; note peak 0x8884000 against the tap's 0x8882ef0). A 1 kHz sine sent over OUT 0x06 is
    read packet by packet: the OS keeps the newest dozen packets in L2 from about 0x080064e0
    (the newest is the one just sent). observed: the sine reaches neither the DAC tap nor the
    capture stream in this state (no monitor path found).
  - Unit tests: `uac::tests::binds_starts_and_streams_both_ways`,
    `feedback_sets_the_playback_rate_in_either_format`,
    `a_snapshot_mid_stream_continues_identically`.
  - Snapshots: the host's tag is `UHS3` (it holds the frame clock), so older host snapshots
    are refused; `[usb] audio` is in `config_hash` only when set.
- **Snapshots** with `[usb] host`: the host's peer state ends with the script's `UST1` block and
  the CDC bridge's tag is `CDC2`; older host snapshots are refused.
- **Snapshots**: the snapshot format is version 2 because the master bus has one more device;
  version 1 snapshots are refused with the version message. `[usb]` with `host` is part of
  `os_snap::config_hash`, so a snapshot taken without the host is refused by a board with it,
  and the other way round. A file without `[usb]` keeps its hash. The cable event is
  scheduled at board construction, so a restore keeps the plug time of the snapshot's own run.
