# emu-xy

emu-xy is an emulator for the teenage engineering OP-XY, OP-1 Field and TX-6. It runs the operating system of the unit on a Mac or a PC, with the ADSP-BF703 (Blackfin+) processors (two in the OP-XY, one in the others) and the hardware around them.

![The emu-xy window: the device with the OS on its display, and the monitors below it](docs/ui/window.png)

## What it does

- **Play it.** The window shows the device. Use the mouse, the computer keyboard or a MIDI keyboard. The sound plays through your computer.
- **Keep your work.** Projects, presets and settings stay between runs. A file browser adds samples and saves files to your computer.
- **Capture it.** Take screenshots, record video with sound, and save snapshots of the full machine.
- **Debug firmware.** Set breakpoints and watchpoints, step both processors, go back in time, or attach GDB.
- **Automate it.** The command-line runner runs the same machine without a window, from an input script.

Many of the hardware models follow measurements from a real OP-XY. The OP-1 Field support is newer: it follows the OP-1 Field firmware, and nothing in it has been measured on a real OP-1 Field. The TX-6 support is the newest, for the Mac only, and does less: it has no snapshots, no debugger and no storage browser. [How It Works](https://github.com/bagofwaffles/emu-xy/wiki/How-It-Works) gives the details.

## You need

- A Mac with Apple silicon and macOS 11 or later, or a PC with 64-bit Windows 10 or later. The project has not tested the Windows program on a real PC yet.
- Your own copy of the OP-XY, OP-1 Field or TX-6 firmware, unpacked in a folder.

> **No firmware is included.** This repository and its releases contain no firmware, flash dumps, ROM images or factory content. emu-xy loads them from the files that you supply.

## Get started

1. Download the package for your computer from [Releases](https://github.com/bagofwaffles/emu-xy/releases).
2. Open emu-xy. The first start needs one more step, because the programs have no paid signature. See [Getting Started](https://github.com/bagofwaffles/emu-xy/wiki/Getting-Started).
3. In **Settings > Setup**, click **Choose folder…** and select the firmware folder.
4. Click **Download and start**. emu-xy downloads [waffle-boot](https://github.com/bagofwaffles/waffle-boot), an open-source bootloader, and starts the unit.

You can also start the unit with the bootloader from the firmware, another bootloader file, or a flash dump from a real OP-XY. A TX-6 needs no download: it starts with its own bootloader.

## Documentation

The [wiki](https://github.com/bagofwaffles/emu-xy/wiki) is the user guide:

- [Getting Started](https://github.com/bagofwaffles/emu-xy/wiki/Getting-Started)
- [Keys and Knobs](https://github.com/bagofwaffles/emu-xy/wiki/Keys-and-Knobs)
- [TX-6](https://github.com/bagofwaffles/emu-xy/wiki/TX-6)
- [Storage](https://github.com/bagofwaffles/emu-xy/wiki/Storage)
- [Debugging](https://github.com/bagofwaffles/emu-xy/wiki/Debugging)
- [Command Line](https://github.com/bagofwaffles/emu-xy/wiki/Command-Line)
- [Troubleshooting](https://github.com/bagofwaffles/emu-xy/wiki/Troubleshooting)

The [design pages](docs/README.md) in this repository describe how each part works.

## Build it

Install [rustup](https://rustup.rs). On a Mac, also install the Xcode command line tools. On Windows, also install the MSVC build tools. Then run:

```sh
cargo build --release --bin emu-xy --bin emu-xy-gui
```

The programs are in `target/release/`. [Building](docs/building.md) has the details for each system. Read [CONTRIBUTING.md](CONTRIBUTING.md) before you send a change.

## License

emu-xy has the [MIT license](LICENSE).

This is an independent project. It is not affiliated with, endorsed by or supported by teenage engineering. OP-XY, OP-1 Field, TX-6 and teenage engineering are names of their owner. This project uses them only to say what the emulator runs.
