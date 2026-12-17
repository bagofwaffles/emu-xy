# emu-xy

An emulator for the teenage engineering OP-XY: two ADSP-BF703 (Blackfin+) cores, their peripherals and the board around them.

![The emulator's window: the device face with the OS running on its display, and under it the monitors for speed, audio, both CPUs, memory, I/O and the translator](docs/ui/window.png)

Status: the OS boots and runs on the custom Blackfin+ core with its Cranelift translator; the window shows the device face, plays audio and takes keys, knobs and MIDI. Playing runs a little faster than real time on an Apple M1 Pro; a cold boot is about half speed. Not yet a release. [`docs/README.md`](docs/README.md) lists the design pages.

Run it with a board file that names your images (`docs/board.md` describes the format; `docs/cli.md` the command line):

```
tools/run-gui.sh path/to/board.toml
```

Without an argument, `tools/run-gui.sh` runs `target/os-content.toml` if it exists, and otherwise what the window's Settings tab set up (below).

The window needs no board file: on a new install its Settings tab takes a firmware folder to import (`blackfin/bin/os.ldr` and `blackfin/content`, as a firmware package unpacks) and a bootloader: [waffle-boot](https://github.com/bagofwaffles/waffle-boot), an open-source bootloader it downloads on request (GPL, not shipped with emu-xy), the firmware's own bootloader, another bootloader file, or a unit's SPI flash dump ([`docs/frontend.md`](docs/frontend.md), "Settings"; [`docs/board.md`](docs/board.md), "Boot source"). Headless, `emu-xy fetch-waffle-boot` downloads waffle-boot.

This repository contains no firmware, flash dumps, ROM images or factory content. The emulator loads them at run time from paths you supply. Tests that need real images read the `OPXY_IMAGES` environment variable and report themselves skipped when it is unset.

Some tests compare against reference runs and oracle fixtures made with the maintainers' own tools, which are not public; those tests report themselves skipped without them.

## Known issues

- **waffle-boot is untested with the current timing.** The OS board's default bootloader has not been booted since the timing model was last calibrated; a unit's SPI flash dump is the boot source that has.
- **The OS board's boot depends on one timing estimate.** On the `timed` tier (the window's default) the master's data-hit estimate, `EST-DATA-HIT`, defaults to 12 sixteenths of a cycle, chosen because the board boots with it. After the bootloader releases the slave, the two cores race on the bridge, and at other values (0, 2, 4, 8, 16) the OS board does not boot. The order on the hardware is not yet measured ([`docs/devices/bridge.md`](docs/devices/bridge.md), "The quantum near the bridge"). A board file can set another value through a `[cpu] timing_overrides` file ([`docs/timing_model.md`](docs/timing_model.md)).
- **SPI quad I/O is clocked one bit at a time.** The bridge runs SPI2 in quad mode (`SPI_CTL.MIOM`), and the model moves one bit per SCK, so those transfers take four times as long as on the hardware.
- **Speed.** A cold boot runs at about half real time; fast start (a snapshot at 10 s) hides it after the first run. Heavy songs can fall below real time.
- **The display model draws CPU writes into the SMC bank.** It draws a core's writes into SMC0 bank 0 as it does the memory DMA's, though that path is not proven on a real panel, so a bootloader that writes pixels from the core may draw here and not on the unit. It counts them, and `os_report.txt` reports the count in a `display:` line.
- **Hosts.** Built and run on macOS on Apple silicon only so far; the Windows and Linux code paths are untested.

This is an independent project. It is not affiliated with, endorsed by or supported by teenage engineering; OP-XY and teenage engineering are names of their owner, used here only to say what the emulator runs.

Licence: MIT. See [`CONTRIBUTING.md`](CONTRIBUTING.md).
