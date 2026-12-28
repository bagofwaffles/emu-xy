# How It Works

emu-xy emulates the hardware of the OP-XY, the OP-1 Field and the TX-6. It does not imitate the OS. The OS and the bootloader run without changes, as they do on a real device.

## What emu-xy emulates

| Part | Function |
| --- | --- |
| ADSP-BF703 processors | Blackfin+ cores that run the firmware. The OP-XY has two, the master and the slave. The OP-1 Field and the TX-6 have one |
| Boot ROM | The routines in the processor that the firmware calls |
| Memory | The internal memory and the DDR2 memory of each processor |
| SPI flash | The bootloader and its settings |
| eMMC card | The OS, the factory content and your files |
| Display | The panel and its controller |
| Audio | The codec, the amplifier and the serial audio links |
| Key controller | The keys, the encoders, the LEDs and the battery |
| Bluetooth controller | The Bluetooth MIDI messages |
| USB | MIDI, audio, the disk and the serial port |

## How it runs the code

A translator changes Blackfin+ instructions into instructions for your computer. The result is fast enough for real time. An interpreter does the same work one instruction at a time. It is slow, and the tests use it to check the translator.

A timing model gives each instruction a cost. The device then runs its code at about the speed of the hardware. [Tiers](Board-Files#tiers) explains the choices.

## How accurate it is

Tests on a real OP-XY give many of the values in emu-xy:

- **Instruction times.** Most of the timing rules come from measurements. Most of the others come from the processor manual.
- **Boot ROM.** The project compared 44 routines with the ROM of a real OP-XY. 33 return the same bits. The others differ only in the last bits.
- **Registers.** Where a measured register behaves differently from the manual, emu-xy follows the measurement.

The OP-1 Field uses the same models, with the differences that its firmware shows. No value comes from a real OP-1 Field.

The TX-6 is a separate machine in emu-xy. It uses the same processor core, and has its own models of the hardware around it, with the second processor that runs its Bluetooth firmware. See [TX-6](TX-6).

These parts are different from a real device:

- The order of some events between the two processors depends on an estimate. In some runs, a note can start without sound.
- The Bluetooth radio does not exist. Input scripts can send Bluetooth MIDI messages.
- The FM radio of the OP-1 Field finds no stations.
- The serial number of the OP-1 Field is not a real one.
- The window does not show the status light of the OP-1 Field. On a real device, it is on the side, by the power button.
- A key press from the computer has no pressure.

The [design pages](https://github.com/bagofwaffles/emu-xy/tree/main/docs) give the source and the limits of each model. If you find a difference, please open an [issue](https://github.com/bagofwaffles/emu-xy/issues).

## The same input gives the same result

The runner does not read the clock of your computer. The same files, board file and input script give the same output each time. This makes it useful for tests.

## Legal

emu-xy is original work with the MIT license. It contains no firmware, ROM images or factory content.

waffle-boot is a separate project with the GPL license. emu-xy does not contain it. emu-xy downloads it only when you ask.
