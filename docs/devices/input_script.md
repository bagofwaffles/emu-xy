# The input script (record/replay format)

The front end emits timestamped events; the board logs them against the global
timeline; replay feeds the same log with the front end detached. This is that log's format, and
the format a test or scenario writes by hand. Parser and writer: `devices::script` (`parse`,
`format`); the board attaches the events with `chip::attach_peers` and schedules them with
`Peers::schedule`.

## Lines

```
<time> <event> [arguments]      # comment
```

- **Time** is absolute on the machine's timeline: an integer with a unit, `ns` (or none), `us`,
  `ms`, `s`. Events are applied in time order; events with the same time keep their file order.
  The writer always emits `ns`.
- Numbers are decimal or `0x` hex. Hex payloads are digit pairs, spaces allowed between pairs.
- Blank lines and `#` comments are ignored.

## Events

| Event | Arguments | Becomes (PSoC on UART0 unless noted) |
| --- | --- | --- |
| `key` | `<0..71> down\|up` | `0x42` 72-key bitmap of every key held |
| `enc` | `<0..3> <delta>` (signed 16-bit) | `0x45 {1 + n, delta}` |
| `knob` | `<0..5> <0..65535>` | `0x45 {8 + n, value}` (not knobs: the OS reads 8–10 as a signed 10-bit 3-axis value and ignores 11–13; `docs/frontend.md`) |
| `ctl` | `<index> <value>` | a raw `0x45 {index, value}` entry (index 5 the volume, 6 and 7 pitch bend down and up, and others) |
| `power` | `active\|standby\|off\|charge\|lowbat\|grace\|<code>` | `0x31 {0x10\|0x12\|0x14\|0x16\|0x18\|0x20}` |
| `battery` | `<removed\|discharging\|charging\|n> <charge %> <temp °C> <current mA> <mV>` | `0x37` (7 bytes) |
| `keystatus` | 16 hex digits | the 8 bytes the next `0x41` answers (no frame) |
| `psoc` | `<id> [hex payload]` | any frame from the PSoC |
| `ble connect` | `<conn 0..15>` | Nordic `0xa7 {conn, 1, address}` |
| `ble disconnect` | `<conn>` | Nordic `0xa8 {conn}` |
| `ble midi` | `<conn> <hex bytes>` | Nordic `0x22` (`0x23` when the bytes start `f0`) with the ms stamp |
| `ble greet` | `[flag hex, default aa]` | Nordic `0x05 {flag, revision}` |
| `nordic` | `<id> [hex payload]` | any frame from the Nordic |
| `usb plug`, `usb unplug` | | the cable into the host, or out (below) |
| `usb msc write` | `<lba> <file> [blocks]` | WRITE(10) of the file's blocks from `lba` on |
| `usb msc read` | `<lba> <blocks> <name>` | READ(10) of `blocks` blocks from `lba` into `<out>/<name>` |
| `usb msc dump` | `<name>` | READ(10) of every block READ CAPACITY counts into `<out>/<name>` |
| `usb msc eject` | | START STOP UNIT, LoEj 1, Start 0 (an eject), the cable left in |
| `usb reset` | | a bus reset with the cable in; the host enumerates again |
| `usb config` | `<value 0..255>` | SET_CONFIGURATION with that `bConfigurationValue` (0 unconfigures) |
| `usb cdc send` | `<hex bytes>` | one bulk OUT transfer on the CDC ACM data interface |
| `usb cdc sendfile` | `<file>` | the file's bytes, the same way |
| `usb midi` | `<hex bytes>` | MIDI bytes (messages or SysEx) on the USB-MIDI streaming interface, cable 0 |
| `reset system` | | a system reset of the board (below) |
| `reset hardware` | | a hardware reset, the `SYS_HWRST` pin (below) |
| `power cycle` | | power off and on (below) |

`off` and `charge` make the OS quit (`psoc_poll` sets `system_quit`); a script sends them only on
purpose. `0x42` and `0x45` are sent only after the OS's `0x43 {1, …}` subscription (configurable);
a key held before it is reported when the subscription arrives.

## USB (`usb ...`)

The `usb` events go to the host behind the master's USB0 cable, not to a UART peer. They need
an `[os]` board with `[usb] host = true` (`docs/devices/usb.md`, "On the OS board"); a script
with them is refused otherwise, before the run, and so is a `[program]` board. Implementation:
`devices::usb::host::script`. Class specifications: USB 2.0 (enumeration), MSC Bulk-Only
Transport 1.0 with SBC-3 and SPC-4 (mass storage), CDC 1.2 with PSTN 1.2 (the serial port).

- **`usb plug`, `usb unplug`**: the cable in or out at the event's time (VBUS valid or gone).
  Unplugged, the host drops the device and its bridges; plugged again, it enumerates afresh
  (attach debounce, reset, descriptors, SET_CONFIGURATION) and the bridges bind again. The
  board file's own plug at `[usb] plug_ms` (default 3000) still happens; `[usb] plug = false`
  leaves the cable out until the script's first `usb plug`.
- **Mass storage**, LUN 0, blocks only (no file system in the emulator):
  - `usb msc write <lba> <file> [blocks]`: the file's bytes from `lba` on, all of it (its
    length must be a whole number of blocks) or its first `blocks` blocks (it must be at least
    that long). The block length is the one READ CAPACITY(10) returned.
  - `usb msc read <lba> <blocks> <name>`: into the file `<name>` in the output directory.
  - `usb msc dump <name>`: blocks 0 to the last LBA, into `<name>`. A dump goes through the
    device like any read, so the run's `[run] limit_ns` must leave it the time: 454,656 blocks
    take about 9 s of guest time (about 25 s of host time on the translator).
  - Each event becomes READ(10)/WRITE(10) commands of at most 128 blocks, one at a time, in
    script order. **A command issued before the device is ready waits**: an event is applied
    at its time, and its commands start once the host has configured the device and the
    bridge has brought the unit up (GET_MAX_LUN, INQUIRY, TEST UNIT READY, READ CAPACITY(10),
    MODE SENSE(6)). An event the device never got ready for is listed at the end of `usb.log`
    as not run.
  - An event ends at its first command that does not pass with residue 0 (CSW status 1, whose
    sense is read with REQUEST SENSE; a phase error, after which the bridge does reset recovery;
    a transport error; a short transfer); the events after it still run. A command in flight
    when the device goes away (unplug, or the device detaching itself) fails with `transport
    error: detached`, and so do the rest of its event's blocks; the next events wait for the
    device again. A failed read leaves in `<name>` the blocks read before the failure.
  - `<name>` is a plain file name (no directory part), not one the run writes itself
    (`os_report.txt`, `usb.log`, `cdc.log`, `link.log`, `flash.bin`, `emmc.log`, ...), and two
    events may not name the same file.
  - `usb msc eject`: START STOP UNIT (operation code `1Bh`; SBC-3/SBC-4, section number
    not checked against the standard) with IMMED 0, POWER CONDITION 0, LOEJ 1 and START 0, no
    data stage, through the same Bulk-Only path and in the same order as the other mass-storage
    events (it waits for the unit like them). `usb.log` has `msc start stop unit loej 1 start
    0: <status>, residue <n>` (status as for READ(10): `passed, csw status 0`, `failed, csw
    status 1` with the sense, a phase or transport error) and then `msc eject (start stop unit,
    loej 1, start 0): done` or `: failed`. The cable stays in: the host stays configured and
    the next event goes to the same unit (what the device then answers is the device's).
- **`usb reset`**: a bus reset with the cable in (USB 2.0 §7.1.7.5): the bridges drop the
  device (a command in flight fails with `transport error: detached`), the host drives reset at
  once (no attach debounce) and enumerates again as after a plug: reset recovery, descriptors,
  SET_ADDRESS, SET_CONFIGURATION of the configuration `[usb] config` chooses; the bridges bind
  afresh. `usb.log`: `usb reset`, then `host: enumerating`, `host: configured ...` as for a
  plug. With nothing attached it does nothing and says `usb reset: no device attached, nothing
  done`.
- **`usb config <value>`**: SET_CONFIGURATION with `wValue` = `value` (USB 2.0 §9.4.7),
  the `bConfigurationValue`, not `[usb] config`'s ordinal. It waits until the device is
  configured and EP0 is free (no class request in flight), in order with the mass-storage
  events. When the request completes the bridges let the device go and bind again to the
  configuration whose `bConfigurationValue` is `value`; for 0 (unconfigure) or a value the
  device's descriptors do not have, none binds until a later `usb config` or `usb reset`.
  `usb.log`: `usb config <v> (set configuration): done, set configuration <v> passed`, or
  `: failed, set configuration <v>: <error>` (a STALL leaves the bridges as they were). One
  never run is listed at the end of `usb.log`.
- **CDC ACM**: `usb cdc send` and `sendfile` wait until the port is open (the bridge has set
  DTR and RTS after SET_LINE_CODING), then each is one bulk OUT transfer (a send longer than
  4096 bytes is split). Every bulk transfer both ways is in `cdc.log`.
- **USB-MIDI**: `usb midi` hands its bytes to the host's MIDI bridge (cable 0) when the event
  is due; the bridge packs them into USB-MIDI event packets (USB-MIDI 1.0 §4, Table 4-1) and
  sends them on the streaming interface's bulk OUT endpoint once it is bound, in order with the
  other `usb midi` events. A SysEx may span several events (its bytes are a stream). What the
  device sends back on bulk IN is written to `midi.log` with `[io] midi_log = true`
  (`docs/board.md`, "Headless run").
- **Files**: `<file>` (write, sendfile) is a host path, relative to the script's directory; the
  CLI makes it absolute, so `inputs.txt` and `inputs.rec` carry the absolute path. Its bytes are
  read when the event is queued (at the start of the run). Paths and names cannot contain
  whitespace or `#`. `/` separates a path's components on every host (on Windows `\` does
  too). A path with no root and no drive (`blocks.bin`, `sub/x.bin`, `../x.bin`) is taken
  from the script's directory; any other (`/abs/x.bin`, and on Windows `C:\x.bin`, `C:/x.bin`,
  `\x.bin`) is used as written. The resolved path joins the two with the host's separator: on
  macOS `/dir/sub/x.bin`, exactly as the script and directory spell them, and on Windows
  `C:\dir\sub\x.bin`, with the script's `/` in the relative part written `\`. That path is
  what `inputs.txt` and `inputs.rec` echo, and it reads back as the same path.
- **Outcomes** (`docs/cli.md`, "Outputs"): `usb.log` has one line per thing that happened,
  `cdc.log` the serial bytes, `os_report.txt` the device's READ CAPACITY answer and a summary.
  A USB event's time in `inputs.txt` is when the host applied it: one controller kick (1 µs)
  after its script time.

## Resets (`reset system`, `reset hardware`, `power cycle`)

The reset events go to the board, not to a peer: they need an `[os]` board (a `[program]` board
refuses them). Each is an event on the master's reset control unit at its time; the board
performs it at the end of the quantum it falls in (`docs/board.md`, "Resets"). Both chips are
reset together. There is no reset button.

- **`reset system`**: the same as the guest writing `RCU0_CTL.SYSRST` (HRM Table 35-9), cause
  `script`: every unit to its reset state except what HRM Table 35-4 keeps (`RCU0_BCODE`,
  `RCU0_STAT` with its sticky cause bits, to which `SWRST` is added; `RCU0_CRCTL`), and `RCU0_MSG`
  and `RCU0_CTL.SRSTREQEN`. L1, L2 and DDR are kept (`[os] reset_memory`), then the boot ROM runs
  again and initialises L2 and L1 unless `RCU0_BCODE.NOMEMINIT` is set.
- **`reset hardware`**: every unit to its power-on state, `RCU0_STAT` = `HWRST` with the boot
  mode, `RCU0_BCODE` = 0 (so the boot ROM initialises L2 and L1), memory otherwise kept as for
  `reset system`.
- **`power cycle`**: everything volatile is lost (L1, L2, DDR read as zeros; every register at
  its power-on value) and the board starts as at power-on.
- What survives all three: the SPI flash's and the eMMC's contents (writes included), the
  input script's events still to come, and the USB host at the cable (its own state; the
  device's controller is reset). The RTC survives `reset system` and `reset hardware` (HRM
  Table 35-4) and restarts on a `power cycle`. The serial peers (PSoC, Nordic) and the panel restart from
  their power-on state. Each reset is a line of `reset.log` (`docs/cli.md`, "Outputs").

## Example

```
# hold SHIFT and key 6 from 1.5 s, turn encoder 1 left, plug a charger
1500ms key 0x37 down
1500ms key 6 down
2s     key 6 up
2s     key 0x37 up
2100ms enc 0 -3
3s     battery charging 87 31 420 4012
4s     ble connect 0
4s     ble midi 0 903c64
```

A reboot test: a system reset at 2 s, a power cycle at 5 s:

```
2s     reset system
5s     power cycle
```

A USB session (firmware that offers a disk and a serial port over USB):

```
9s     usb cdc send 0221080104776166669c00
9s     usb msc write 2048 blocks.bin
9s     usb msc read 2048 16 back.bin
10s    usb unplug
10500ms usb plug
11s    usb msc dump lun.bin
```

Releases of the disk with the cable in, each counted by the device as the host letting
go:

```
12s    usb msc eject
13s    usb reset
14s    usb config 0
14500ms usb config 1
```

## Reserved

TRS MIDI on the slave's UART0, audio input. A replay of a session
reproduces it only with the same images, configuration and quantum (`docs/interfaces.md`,
determinism rule 5).
