# Command Line

The runner, `emu-xy`, runs the device without a window. Use it for tests and for measurements.

The runner is part of the download:

| System | Path |
| --- | --- |
| Mac | `/Applications/emu-xy.app/Contents/MacOS/emu-xy` |
| Windows | `emu-xy.exe`, in the unpacked folder |

**Settings > Advanced** shows the exact path.

## Run the device

The runner needs a [board file](Board-Files). The window writes one that you can use:

```sh
emu-xy run ~/Library/Application\ Support/emu-xy/board.toml --out out
```

The run boots from power-on, stops after 10 seconds of device time, and writes its files to `out`.

| Option | Use |
| --- | --- |
| `--out DIR` | Write the output files to this folder |
| `--scenario FILE` | Use an input script |
| `--bootloader FILE` | Use this bootloader. `waffle-boot` selects the downloaded one |
| `--flash FILE` | Boot from a 1 MiB flash dump |
| `--snapshot-at MS` | Save a snapshot at this time |
| `--restore FILE` | Start from a snapshot |

`emu-xy --help` shows all commands and options.

## Output files

| File | Contents |
| --- | --- |
| `os_report.txt` | A summary of the run |
| `screen.txt` | The times at which the display changed |
| `display.txt` | The commands that the display got |
| `inputs.txt` | The input that the device got, as an input script |
| `link.log` | The bytes on the two serial links |
| `flash.bin` | The SPI flash after the run |

The board file can add more files. See [Pictures and sound](Board-Files#pictures-and-sound).

## Input scripts

An input script is a text file with one event on each line. Each line has a time and an event. The time counts from power-on.

```text
# press Play at 8 seconds, for 100 ms
8s      key 0x33 down
8100ms  key 0x33 up

# turn encoder 1 by two steps
9s      enc 0 2
```

| Event | Meaning |
| --- | --- |
| `key ID down`, `key ID up` | Press or release a key |
| `enc 0..3 STEPS` | Turn an encoder. A negative number turns it back |
| `ctl 5 VALUE` | Set the volume, 0 to 32767 |
| `usb midi HEX` | Send MIDI bytes to the USB port. The board file needs `[usb] host = true` |
| `reset system` | Reset the device |
| `power cycle` | Turn the power off and on |

These are the key numbers:

| Number | Key |
| --- | --- |
| `0x00` to `0x05` | Project, tempo, instrument, auxiliary, arrange, mixer |
| `0x06` to `0x09` | The keys 1 to 4 for the pages of the track |
| `0x0a` to `0x0d` | Encoder clicks 1 to 4 |
| `0x0e` to `0x15` | Tracks 1 to 8 |
| `0x16` to `0x19` | Players, sample, COM, BAR |
| `0x1a` to `0x31` | The musical keys F3 to E5 |
| `0x32` to `0x37` | Record, play, stop, minus, plus, shift |
| `0x38` to `0x47` | Steps 1 to 16 |

An [input recording](Snapshots-and-Recording#input-recordings) from the window uses the same format. [The input script page](https://github.com/bagofwaffles/emu-xy/blob/main/docs/devices/input_script.md) lists all events.

## Other commands

| Command | Use |
| --- | --- |
| `emu-xy fetch-waffle-boot` | Download the latest waffle-boot |
| `emu-xy precompile BOARD.toml` | Translate the firmware before the first run. This needs a Mac with Apple silicon |
| `emu-xy --version` | Print the version |

[The command line design page](https://github.com/bagofwaffles/emu-xy/blob/main/docs/cli.md) describes each option in detail.
