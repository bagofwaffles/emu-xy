# Troubleshooting

## The program does not open

macOS and Windows block programs that have no paid signature. See [Open it for the first time](Getting-Started#open-it-for-the-first-time).

## The window shows three devices and nothing runs

There is no firmware yet. Do the two steps below the devices. See [Getting Started](Getting-Started#set-up-the-device).

## emu-xy does not accept my firmware folder

Select the folder that contains `blackfin`. These two items must exist in it:

- `blackfin/bin/os.ldr`
- `blackfin/content`

If you have a zip file, unpack it first.

## The waffle-boot download fails

Check your internet connection and try again. You can also click **Start with something else** and use the firmware's own bootloader, which needs no download.

## The download of an update fails

The message below the device shows the cause. Click **Try again**. If the download fails again, get the package from the [Releases](https://github.com/bagofwaffles/emu-xy/releases) page.

If macOS asks for access to your Downloads folder, allow it. emu-xy puts the package there.

## The first start is slow

This is normal. emu-xy translates the firmware and does a full boot at less than real time. The next start uses the [fast-start](Snapshots-and-Recording#fast-start) state.

On Windows, emu-xy cannot keep the translated code. It translates the code again in each run.

## The sound has gaps, or the device is slow

Look at the speed in the toolbar. It must be near `1.00x`.

1. Close other programs that use the processor.
2. Increase **Settings > Audio and MIDI > Audio delay**.
3. Delete all watchpoints, and start without `--history`.
4. If you use your own board file, make sure that it does not set a slow [tier](Board-Files#tiers).

On an Apple M1 Pro, the device runs at about real time with little margin. A large project can run slower than real time.

## There is no sound

1. Make sure that **Settings > Audio and MIDI > Sound** is **On**.
2. Turn up the volume knob on the device.
3. Look at the level in the **Monitors** tab. If it moves, check the audio device of your computer.

## The computer keys do not play the device

A different part of the window has the keyboard, or the key editor is open. Close the key editor, then click the device or press Escape. To see the map, press Ctrl+H.

## The device stopped after I changed a file

This is normal. Click **Restart** in the message below the device. See [Add files](Storage#add-files).

## The device does not start after a change in System files

Use [Reset to factory](Storage#reset-to-factory), or go back to a [backup](Storage#backups).

## A snapshot does not load

A snapshot works only with the firmware and the setup that made it. A new version of emu-xy can also refuse an old snapshot. To keep your work for a long time, save it as a project on the device.

## Can emu-xy damage my real OP-XY?

No. emu-xy does not connect to it. It uses only copies of files.

## Report a problem

Open an [issue](https://github.com/bagofwaffles/emu-xy/issues). Give this information:

- The output of `emu-xy-gui --version`
- Your computer and its system version
- The firmware version and the bootloader
- What you did, what you expected and what occurred

Do not attach firmware, flash dumps or factory content.
