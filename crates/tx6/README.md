# tx6

The TX-6 as a machine: an ADSP-BF703 and an nRF52840 with the parts on their board, running the unit's own
firmware. The window and the drawing are elsewhere (`crates/frontend`, `crates/tx6-face`).

| Path | What it holds |
| --- | --- |
| `machine/sys/` | The BF703's peripherals, the functions of its boot ROM, the loader, the board's parts behind SPI, I2C and the audio ports, and the computer or device at the USB port |
| `machine/sys/host.c` | What the machine takes from the computer it runs on: addresses, time, files and a second thread, for Unix and for Windows |
| `machine/arm/` | The nRF52840: its processor (ARMv7-M with the FPU), its peripherals, its radio, the USB-C port controller |
| `machine/api/` | The C interface for a program around it |
| `machine/fast/fast.h` | What the machine wants of a Blackfin core |
| `src/core.rs` | `cpu-bf` behind `fast.h` |
| `src/machine.rs` | The safe interface: `Machine` |
| `src/firmware.rs` | The two flash memories, put together from the files of a firmware |
| `src/nothing.rs` | Stand-ins for the C functions where the machine is not built |

`unsafe` is needed in `src/core.rs`, `src/machine.rs` and `src/nothing.rs`, where Rust and C meet, and nowhere else.

## Running one

```sh
cargo run --release -p tx6 --example unit -- FOLDER 5000 script.txt --events events.txt
TX6_IMAGES=FOLDER cargo test --release -p tx6
```

FOLDER holds `blackfin/bin` (`bootloader.ldr`, `os.ldr`) and `ble/bin` (`nordic_bootloader_0.bin`,
`nordic_bootloader_1.bin`, `ble.bin`), as in the archives of an update. Nothing of a real unit is needed. The first
4 KiB of a unit's flash hold a small loader that no update brings. When they are empty the machine does its work:
it goes on with the bootloader that the selector at 0xD000 names, or with the other when that one is missing.

One machine to a process, on one thread, for its memories lie at fixed places of one reservation of 4 GiB. It runs on
64-bit Unix and on 64-bit Windows with the target `x86_64-pc-windows-gnu`, which the releases are built for. The C code
is written for GCC and Clang, so with `x86_64-pc-windows-msvc` the crate builds without it and `Machine::open` is an
error.

It has been tried on macOS, on Apple silicon and as an Intel program there. For Windows only the tests that need no
firmware exist as a check (`.github/workflows/ci.yml`); nobody has run a firmware on a PC yet.

The files that a script or a `Config` names have the same bytes on every system, with `\n` at the end of a line, and
their names may have any letters. A script's own lines may end with `\r\n`.

## Time

The machine's clock is the Blackfin's 400 MHz. Everything happens at a cycle, in an order that depends on nothing but
the input; no part asks for the computer's time, except to report how long it took (`Machine::load`).

## Scripts

`Config::script` names a file with one action per line, `at TIME ACTION`: TIME in milliseconds of the machine from the
start, or `+MS` after the line before. Lines at time 0 set the state the unit starts in. `#` starts a comment.
`Machine::act` takes one action without its time.

| Action | Meaning |
| --- | --- |
| `button NAME down\|up\|press [MS]` | `track1` to `track6`, `encoder`, `fx1`, `fx2`, `shift`, `aux`, `cue`, or the number 0 to 11; a press takes 60 ms |
| `knob ROW.TRACK V [over MS]` | row 1 to 3, track 1 to 6; V is 0 to 255 |
| `fader TRACK V [over MS]` | the same for a fader |
| `encoder +N\|-N [over MS]` | N steps, 40 ms each |
| `jack 1..6\|main\|cue\|aux in\|out` | a plug; `jack cue in mic` is a headset with a microphone |
| `battery PERCENT [temp C] [current MA] [voltage MV]` | the fuel gauge |
| `supply on\|off`, `switch on\|off` | the USB supply (off at the start), the power switch (on) |
| `bootkey down\|up` | the level at PC02 |
| `tone INPUT HZ DB` | a sine at an input, DB against full scale; HZ 0 is a constant level |
| `wave INPUT FILE` | a WAV file from now on, once: PCM of 16, 24 or 32 bits, taken as 48 kHz; its channels go to the sides |
| `silence INPUT` | nothing again |
| `flash ERASE_MS PROGRAM_US` | from now on an erase and the write of a page keep the flash busy so long; before, they take no time |
| `typec ...` | who is plugged into the USB-C socket as its CC pins and VBUS see it, with both chips only, see below |
| `usb ...` | the USB cable and the computer at its other end, or a device in the socket, see below |
| `send ID HEX...` | any message from the Nordic; without the emulated Nordic only |
| `wire HEX...` | bytes on the wire from the Nordic as they are, for frames with faults; without the emulated Nordic only |
| `noise N [SEED]` | from now on N of a thousand bytes between the two chips, either way, are lost, changed in one bit or come twice; another seed picks others; 0 ends it. The log has what the Blackfin sends and what comes to it; with both chips only |
| `ask ID HEX...` | any message to the emulated Nordic, as if the Blackfin had sent it: not while that one sends |
| `pass NODE ID HEX...` | the same to another node (1 Blackfin, 2 host, 8 to 11 who waits for a reply): the Nordic passes it on over Bluetooth |
| `poke ADDR HEX...`, `peek ADDR LEN` | bytes into the Blackfin's memory; from it to the event log (the address in hexadecimal) |
| `stop` | end the run |

"With both chips" means that `Config::nordic` is given. Without it a small serial peer (`machine/sys/peer.c`) answers in
that chip's place: the greeting, knobs, battery and jacks, and the requests of the bootloader. Its messages come some
tens of milliseconds earlier or later than the real ones.

### The USB-C socket

`supply on` is a bare 5 V: nobody is at the CC pins. `typec` plugs in a partner for the port controller. The
partner answers by itself as the specification wants it, offers or requests power, and the event log shows
every message as its bytes: `nordic usb-c unit` and `nordic usb-c other`, `unheard` when nobody acknowledged it.

| Action | Meaning |
| --- | --- |
| `typec plug source\|sink ...` | a computer or charger; a device |
| `... pd` | it has power delivery messages |
| `... flipped`, `... ra`, `... both` | the other way around; a cable with a chip; the same pull at both CC pins |
| `... 1500`, `... 3000` | the current that a source shows without messages (else that of USB) |
| `... gives MA[@MV]...` | what a source offers (3000), at 5 V where no voltage stands |
| `... wants MA` | what a sink requests (100) |
| `... dual` | it accepts to swap the power and data roles |
| `... vendor ID` | who it says it is, in hexadecimal; `2367` answers as another unit of the maker |
| `typec plug cable`, `typec unplug` | a cable with nothing at its end; nothing |
| `typec say TYPE [OBJECT...]` | a message of this type, objects in hexadecimal; a swap that the unit accepts is carried out |
| `typec reset` | a hard reset; a source takes its 5 V away |
| `typec silent on\|off`, `typec busy N` | it acknowledges nothing; the next N messages of the unit collide |
| `typec vbus MV`, `typec overload on\|off` | what it drives; the unit's 5 V output reports too much current |

### The computer at the USB port

| Action | Meaning |
| --- | --- |
| `usb plug [full] [CONFIG]` | the cable, with its supply; `full` for a port without high speed; the configuration to select (1) |
| `usb unplug` | take the cable out |
| `usb suspend`, `usb resume` | the computer sleeps and wakes |
| `usb wait MS` | the next request comes so much later |
| `usb busy MS` | the computer does nothing for so long: it takes no MIDI either |
| `usb configure N` | select another configuration, 0 for none |
| `usb disk list` | log the volume and its files |
| `usb disk get NAME FILE`, `usb disk put FILE [NAME]` | copy a file from or to the disk |
| `usb disk read LBA COUNT FILE`, `usb disk write LBA FILE` | the same with sectors |
| `usb disk eject`, `usb disk wait [MS]` | eject the disk; wait until a medium is in |
| `usb midi HEX...`, `usb midi @FILE` | send a MIDI stream; what comes back is logged |
| `usb serial HEX...`, `usb serial @FILE` | the same for the serial port |
| `usb midi packets [HEX...]` | one transfer of USB MIDI packets as they are; without bytes it is empty |
| `usb midi ask ...`, `usb serial ask ...` | the same bytes one message after the other, each when the last was answered |
| `usb audio out on [RATE]`, `usb audio in on [RATE]`, `... off` | a sound stream; the log says at its end what it moved |
| `usb audio play count`, `tone HZ DB`, `FILE.wav`, `silence` | what goes out: a count shows lost and doubled frames |
| `usb audio record FILE.wav`, `usb audio record off` | what comes in |
| `usb audio clock PPM` | the computer's clock, which is the bus's, runs that much faster than the unit's |
| `usb audio say` | log the counts, the feedback's range and the breaks in a count that came in |
| `usb control TYPE REQUEST VALUE INDEX LENGTH [HEX]` | one control request, the numbers in hexadecimal |
| `usb serial open`, `usb serial close` | its control line; it is opened after a start |
| `usb reset` | a reset of the bus, and all from the address on again |

### A device at the USB port

| Action | Meaning |
| --- | --- |
| `usb attach [PORT] KIND [WORDS]`, `usb detach [PORT]` | a device goes in, or comes out; with `full` it has no high speed, `id=VENDOR:PRODUCT` sets its numbers; `refuse=LIST`, `mute=LIST`: requests that it stalls or never answers, as the first digits of their 8 bytes with commas between, a dot for any digit |
| `midi [jacks=N] [alone] [serial=TEXT]` | a keyboard; `alone`: without the audio control interface |
| `sound [in=N] [out=N] [bits=N] [rates=A,B] [any] [class=2] [interval=N] [ppm=N] [midi]` | a sound device of audio class 1 or 2; `any`: a range of rates; `interval`: 1 to 6, a packet each 125 us or 1 ms, or each second, fourth ... of them; `ppm`: how much its clock is faster |
| `disk FILE [locked] [empty] [each=US]` | a disk with 512-byte sectors in an image file, which is written to; how long each read or write takes |
| `disk ... [units=N] [cb] [cbi] [set=N] [uas]` | the medium in the last of N slots; the older ways to carry commands, without and with an interrupt; the subclass; a second setting for faster transfers |
| `other [config=HEX] [device=HEX]` | any device: its configuration and the first bytes of its device descriptor; endpoint 1 in and 2 out are a keyboard's |
| `hub` | a hub with four ports |
| `usb device [PORT] midi HEX...`, `packets HEX...` | it sends a MIDI stream, or USB MIDI packets as they are |
| `usb device [PORT] sound say` | log the packets, the frames, and how far the unit's sound is ahead of the device's clock |
| `usb device [PORT] sound record FILE.wav`, `record off`, `ppm N` | what it plays into a file; another clock |
| `usb device [PORT] disk out`, `in`, `fail N`, `busy MS`, `say` | the medium; the next reads or writes fail, or the next one takes so long; log the counts |
| `usb device [PORT] disk odd WHAT [N]` | the end of the next N commands is wrong: `tag`, `mark`, `phase`, `halt`, `short`, `less` (data) or `block` (the command itself is refused) |
| `usb device short N` | a port of the hub has too much current |
| `usb overload` | the unit's own supply for the port breaks down |

## Where it comes from

All of it is our own work, from public documents and from trying it against the firmware. No file is taken from another
emulator. One part follows `crates/rom` of this repository: the arithmetic rules of the ROM's functions in
`machine/sys/rom.c`. The documents that the sources name:

- ADSP-BF70x Blackfin+ Processor Hardware Reference and Programming Reference, Analog Devices
- nRF52840 Product Specification, Nordic Semiconductor
- ARMv7-M Architecture Reference Manual and Cortex-M4 Technical Reference Manual, Arm
- Bluetooth Core Specification
- USB Device Class Definition for MIDI Devices 1.0
- FIPS 197 (AES)
- Granlund and Montgomery on division by a constant; Lewis, Goodman and Miller on random numbers

The accessory protocol of a phone and the air between two units are only interfaces here (`struct usb_phone`,
`struct air_link`, `struct auth_chip`): nobody fills them in, so there is no phone, no other radio, and the
authentication chip answers with zeros.
