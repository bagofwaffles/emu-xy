# Board Files

A board file tells emu-xy which firmware to run and how. It is a TOML text file. You do not need one for normal use, because the window writes it for you.

Write your own board file when you develop firmware, or when you want more than one setup.

## A small board file

```toml
[images]
bootloader = "waffle-boot"

[os]
os = "firmware/blackfin/bin/os.ldr"
content = "firmware/blackfin/content"
stall_ms = 100000

[cpu]
tier = "timed"
code_cache = "code-cache"

[run]
limit_ns = 20_000_000_000
```

A path that is not absolute starts at the folder of the board file. `limit_ns` is the length of a run in the runner. The window ignores it.

The runner also stops when the firmware runs no new function for `stall_ms`. The default is 2000 ms of device time in the `timed` and `model` modes, and 200 ms in the other modes. Set a high value for a long run.

Use the file with the window or with the runner:

```sh
emu-xy-gui --board my-board.toml
emu-xy run my-board.toml --out out
```

## Device

A board file runs an OP-XY. For OP-1 Field firmware, add:

```toml
[board]
device = "op-1-field"
```

A TX-6 board file is short. It has no other sections:

```toml
[board]
device = "tx-6"

[tx6]
firmware = "firmware"
```

`firmware` is the folder that contains `blackfin` and `ble`. To start from the memory of a real TX-6, add `flash = "PATH"` with its 2 MiB flash dump. The runner does not run a TX-6. Use the window.

## Boot source

Set one of these keys in `[images]`:

| Key | Boots from |
| --- | --- |
| `bootloader = "waffle-boot"` | The downloaded waffle-boot. This is the default. Download it first with `emu-xy fetch-waffle-boot` |
| `bootloader = "PATH"` | Your own bootloader, as an LDR file |
| `flash = "PATH"` | A 1 MiB flash dump from a real OP-XY |

## Tiers

`[cpu] tier` sets how emu-xy runs the processors:

| Tier | Speed | Use |
| --- | --- | --- |
| `timed` | Fast | Normal use. Instructions have an estimated cost. The window uses this tier |
| `translator` | Fast | Exact replay and rewind. It does not model the cost of instructions |
| `model` | Slow | The most accurate cost of each instruction |
| `interp` | Slow | A check of the other tiers |

> Without the key, the device runs in the `timed` tier.

## Pictures and sound

The runner writes more files when `[io]` asks for them:

```toml
[io]
screenshots = "4s 6500ms"
wav = true
perf = true
```

| Key | Output |
| --- | --- |
| `screenshots = "TIMES"` | A picture of the display at each time |
| `screenshot_every_ms = N` | A picture at each interval |
| `wav = true` | The sound, as `audio.wav` |
| `leds = true` | The changes of the LEDs, as `leds.txt` |
| `perf = true` | The load of each processor, as `perf.txt` |
| `profile = true` | The time in each function, as `profile.txt` |
| `midi_log = true` | The MIDI that the device sent, as `midi.log`. This needs `[usb] host = true` |

`adc_wav = "in.wav"` is an input. The device hears this sound file on its audio input.

## USB

```toml
[usb]
host = true
```

This connects the USB port of the device to an emulated computer. Input scripts can then use USB MIDI, the USB disk and the serial port.

## More keys

[The board design page](https://github.com/bagofwaffles/emu-xy/blob/main/docs/board.md) and [the command line design page](https://github.com/bagofwaffles/emu-xy/blob/main/docs/cli.md) list all keys.
