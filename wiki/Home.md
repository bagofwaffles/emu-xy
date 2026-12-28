# emu-xy

emu-xy is an emulator for the teenage engineering OP-XY, OP-1 Field and TX-6. It runs the operating system of the device on your computer.

![The emu-xy window: the device with the OS on its display, and the bar with the tabs below it](https://raw.githubusercontent.com/bagofwaffles/emu-xy/main/docs/ui/window.png)

> **No firmware is included.** You supply your own copy of the OP-XY, OP-1 Field or TX-6 firmware.

These pages describe version 0.3.178 and later. An older release does not have all of the functions. To see your version on a Mac, select **About emu-xy** in the application menu. On all systems, `emu-xy-gui --version` prints it.

The OP-1 Field and the TX-6 need a version after 0.3.214. If there is no such release yet, [build emu-xy from the source](Building-from-Source).

## Start here

- [Getting Started](Getting-Started): download, open and set up emu-xy.
- [Using the Window](Using-the-Window): the device, the tabs, the menus and the shortcuts.
- [Troubleshooting](Troubleshooting): problems, causes and answers.

## Use the device

- [Keys and Knobs](Keys-and-Knobs): the mouse, the computer keyboard and the key editor.
- [TX-6](TX-6): the mixer, its controls, its inputs and its outputs.
- [Audio and MIDI](Audio-and-MIDI): sound, MIDI keyboards and music programs.
- [Storage](Storage): samples, projects, backups and the factory reset.
- [Snapshots and Recording](Snapshots-and-Recording): snapshots, input recordings, screenshots and video.
- [Settings](Settings): each setting, and the folders that emu-xy uses.

## Work on firmware

- [Debugging](Debugging): breakpoints, watchpoints, rewind, history and GDB.
- [Command Line](Command-Line): runs without a window, input scripts and output files.
- [Board Files](Board-Files): the file that describes a machine.

## About emu-xy

- [How It Works](How-It-Works): the parts of the emulator, and how it compares with a real OP-XY.
- [Building from Source](Building-from-Source): build and test emu-xy.

## Words in these pages

| Word | Meaning |
| --- | --- |
| Device | The OP-XY, OP-1 Field or TX-6 that emu-xy emulates |
| Real OP-XY | The hardware |
| Window | The program `emu-xy-gui`, or the app on a Mac |
| Runner | The program `emu-xy`, which has no window |
| Device time | The time that the device has run. It can be slower or faster than the clock on your wall |
