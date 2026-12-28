# Getting Started

## You need

- A Mac with Apple silicon and macOS 11 or later, or a PC with 64-bit Windows 10 or later.
- Your own copy of the OP-XY, OP-1 Field or TX-6 firmware, unpacked in a folder. emu-xy finds out which device it is for. The folder must contain `blackfin/bin/os.ldr` and `blackfin/content`. A TX-6 folder contains `blackfin/bin/os.ldr` and `ble/bin/ble.bin`.
- An internet connection for the first start, if you use waffle-boot.

> The project has not tested the Windows program on a real PC yet. If you try it, please [report](https://github.com/bagofwaffles/emu-xy/issues) what you find.

## Download

1. Open the [Releases](https://github.com/bagofwaffles/emu-xy/releases) page.
2. Download the package for your computer:
   - Mac: `emu-xy-VERSION-macos-arm64.zip`
   - Windows: `emu-xy-VERSION-windows-x86_64.zip`
3. Unpack the package.

The OP-1 Field and the TX-6 need a version after 0.3.214. If there is no such release yet, [build emu-xy from the source](Building-from-Source).

To check the download, compare its SHA-256 checksum with `SHA256SUMS.txt` on the same page. With the GitHub command line tool, you can also check that GitHub built the file from this project:

```sh
gh attestation verify emu-xy-VERSION-macos-arm64.zip --repo bagofwaffles/emu-xy
```

## Open it for the first time

The programs have no paid signature from Apple or Microsoft, so your system warns you once.

### macOS 15 and later

1. Move `emu-xy.app` to the Applications folder.
2. Open it. Click **Done** in the warning.
3. Open **System Settings > Privacy & Security**.
4. Find the message about emu-xy and click **Open Anyway**.
5. Enter your password and click **Open Anyway** again.

### macOS 11 to 14

1. Move `emu-xy.app` to the Applications folder.
2. Hold Control and click the app. Select **Open**.
3. Click **Open** in the warning.

### If macOS says that the app is damaged

Remove the download mark in Terminal:

```sh
xattr -dr com.apple.quarantine /Applications/emu-xy.app
```

### Windows

1. Start `emu-xy-gui.exe`.
2. If you see "Windows protected your PC", click **More info**, then **Run anyway**.

A console opens beside the window. It shows the log. Smart App Control on Windows 11 can block the program completely.

## Set up the device

![The first start: the three devices, and the two steps to start one](https://raw.githubusercontent.com/bagofwaffles/emu-xy/main/docs/ui/setup.png)

On the first start, the window shows the three devices and two steps.

1. Click **Choose folder…** and select your firmware folder. emu-xy finds out which device it is for, and copies the files into its own folder.
2. Click **Download and start**. emu-xy downloads waffle-boot from GitHub, checks it, and starts the device.

The first start is slow, because emu-xy translates the firmware and does a full boot. Later starts use a saved state and are fast. See [Fast start](Snapshots-and-Recording#fast-start).

### Use a different bootloader

The device needs a bootloader. On the first start, click **Start with something else**. Later, select one under **Starts with** in **Settings > Devices**:

| Choice | Use it when |
| --- | --- |
| waffle-boot | You want the default. [waffle-boot](https://github.com/bagofwaffles/waffle-boot) is an open-source bootloader |
| Its own bootloader | Your firmware folder contains a bootloader, or you have no internet connection |
| Bootloader file | You have your own bootloader, as an LDR file |
| Flash dump | You have the 1 MiB SPI flash from a real OP-XY |

For a TX-6, emu-xy uses the bootloader in the firmware folder. You do not download anything. See [TX-6](TX-6).

### Add another device

![The list of the three devices, open under the name of the device](https://raw.githubusercontent.com/bagofwaffles/emu-xy/main/docs/ui/devices.png)

1. Click the name of the device, at the left of the toolbar.
2. Select the other device, then click **Switch**. The device that runs turns off.
3. Do the two steps for the new device: choose its firmware folder, and start it.

emu-xy keeps the firmware and the memory of each device, so you can go back at any time.

## Next

- [Keys and Knobs](Keys-and-Knobs) shows how to play the device.
- [Storage](Storage) shows how to add your samples.
- [Updates](Settings#updates) shows how to get a new release.
