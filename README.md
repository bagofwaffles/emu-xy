# emu-xy

emu-xy runs the operating system of a teenage engineering device on a Mac or a PC. Choose one of three:

<table>
<tr>
<td align="center" valign="bottom" width="38%"><img src="crates/frontend/assets/op-xy.svg" width="100%" alt="The OP-XY"></td>
<td align="center" valign="bottom" width="38%"><img src="crates/frontend/assets/op-1-field.svg" width="100%" alt="The OP-1 Field"></td>
<td align="center" valign="bottom" width="24%"><img src="crates/tx6-face/art/tx-6-flat-silver.svg" width="110" alt="The TX-6"></td>
</tr>
<tr>
<td valign="top"><b>OP-XY</b><br>Sequencer and synthesizer. Everything in emu-xy works with it, and many of the hardware models follow measurements from a real one.</td>
<td valign="top"><b>OP-1 Field</b><br>Synthesizer, sampler and tape. It has the same tools as the OP-XY. The models follow its firmware: nothing has been measured on a real one.</td>
<td valign="top"><b>TX-6</b><br>Six-channel mixer. The newest, with fewer tools.</td>
</tr>
</table>

You choose the device in the window, and each keeps its own firmware, files and key map.

![The emu-xy window with an OP-XY: the device with the OS on its display, and the monitors in the panel below it](docs/ui/panel.png)

The window opens in its compact form. The panel shows when you need it.

<table>
<tr>
<td align="center" valign="top" width="68%"><img src="docs/ui/op-1-field.png" width="100%" alt="The compact window with an OP-1 Field: the bar below the device shows the processor load, the speed and the audio level"></td>
<td align="center" valign="top" width="32%"><img src="docs/ui/tx-6.png" width="100%" alt="The compact window with a TX-6"></td>
</tr>
</table>

## What it does

- **Play it.** Use the mouse, the computer keyboard or a MIDI keyboard. The sound plays through your computer.
- **Keep your work.** Projects, presets and settings stay between runs. A file browser adds samples and saves files to your computer.
- **Capture it.** Take screenshots, record video with sound, and save snapshots of the full machine.
- **Debug firmware.** Set breakpoints and watchpoints, step the processors, go back in time, or attach GDB.
- **Automate it.** The command-line runner runs the same machine without a window, from an input script.

| | OP-XY | OP-1 Field | TX-6 |
| --- | --- | --- | --- |
| Mac with Apple silicon | Yes | Yes | Yes |
| Windows PC | Yes | Yes | Yes |
| Sound, MIDI, screenshots and video | Yes | Yes | Yes |
| Storage browser | Yes | Yes | No |
| Snapshots, input recordings and rewind | Yes | Yes | No |
| Debugger and GDB | Yes | Yes | No |
| Runs without a window | Yes | Yes | No |

emu-xy emulates the ADSP-BF703 (Blackfin+) processors, two in the OP-XY and one in the others, and the hardware around them. [How It Works](https://github.com/bagofwaffles/emu-xy/wiki/How-It-Works) gives the details.

## You need

- A Mac with Apple silicon and macOS 11 or later, or a PC with 64-bit Windows 10 or later. The project has not tested the Windows program on a real PC yet.
- Your own copy of the OP-XY, OP-1 Field or TX-6 firmware, unpacked in a folder.

> **No firmware is included.** This repository and its releases contain no firmware, flash dumps, ROM images or factory content. emu-xy loads them from the files that you supply.

## Get started

1. Download the package for your computer from [Releases](https://github.com/bagofwaffles/emu-xy/releases). The OP-1 Field and the TX-6 need a version after 0.3.214. If there is no such release yet, [build it](#build-it).
2. Open emu-xy. The first start needs one more step, because the programs have no paid signature. See [Getting Started](https://github.com/bagofwaffles/emu-xy/wiki/Getting-Started).
3. Click **Choose folder…** and select the firmware folder. emu-xy finds out which device it is for.
4. Click **Download and start**. emu-xy downloads [waffle-boot](https://github.com/bagofwaffles/waffle-boot), an open-source bootloader, and starts the device. A TX-6 needs no download: it starts with its own bootloader, and the button is **Start**.

To add another device, or to go from one to another, click the name of the device at the left end of the toolbar.

![The list of the three devices, open under the name of the device](docs/ui/devices.png)

You can also start a device with the bootloader from its firmware, another bootloader file, or a flash dump from a real one.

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
