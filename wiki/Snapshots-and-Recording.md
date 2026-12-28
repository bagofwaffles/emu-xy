# Snapshots and Recording

| You want to | Use |
| --- | --- |
| Come back to this exact moment | A snapshot, Ctrl+S |
| Do the same key presses again | An input recording, Ctrl+R |
| Make a picture | A screenshot, Ctrl+G |
| Make a film | A video, Ctrl+V |
| Go back some seconds | [Rewind](Debugging#go-back-in-time) |

## Snapshots

A snapshot holds the full state of the device: the processors, the memory, the hardware and the storage.

1. Press Ctrl+S to save.
2. Press Ctrl+L to load.

There is one default snapshot file. Each Ctrl+S replaces it. To keep more, use **File > Save snapshot as…** and **File > Load snapshot from…**. You can also drop a `.snap` file on the window.

A snapshot works only with the firmware and the setup that made it. After you load one, emu-xy keeps your storage file until the device saves something. Then it moves the old storage to a [backup](Storage#backups).

## Input recordings

An input recording holds each key press and knob movement with its time. It does not hold sound or pictures.

1. Save a snapshot, so that you have the start state.
2. Press Ctrl+R and use the device.
3. Press Ctrl+R again to stop.
4. To replay, load the snapshot and press Ctrl+P.

A recording gives the same result only from the state in which it started. The file is plain text. The [runner](Command-Line#input-scripts) can use it as an input script.

## Screenshots

- Ctrl+G saves the display as a PNG file, at two times its size.
- Ctrl+Shift+G saves the full window.

## Video

Ctrl+V starts a video of the display with the sound. Ctrl+V again stops it. The video always has the correct speed, also when the device runs slower than real time.

emu-xy uses the free program [FFmpeg](https://ffmpeg.org) to make an MP4 file. Install it so that your command line finds `ffmpeg`. Without it, emu-xy saves the pictures and the sound as large raw files. It also writes a text file with the command that makes the MP4.

A restart, a loaded snapshot or a rewind stops the video.

## Where the files are

| File | Mac | Windows |
| --- | --- | --- |
| Screenshots | `~/Pictures/emu-xy` | `%USERPROFILE%\Pictures\emu-xy` |
| Videos | `~/Movies/emu-xy` | `%USERPROFILE%\Videos\emu-xy` |
| Snapshots and input recordings | `~/Library/Application Support/emu-xy/saves` | `%APPDATA%\emu-xy\saves` |

**Settings > Folders** shows the folders and changes the first two.

## Fast start

On the first start, emu-xy boots the device from power-on. At 10 seconds of device time, it saves the state. The next start loads this state, and the main screen shows in about one second.

emu-xy makes a new state when the firmware, the setup, the storage or the program changes. That start does a full boot again. If you press a key before the state is saved, emu-xy does not save it.

To always boot from power-on, set **Settings > Advanced > Fast start** to **Off**.
