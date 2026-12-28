# TX-6

emu-xy also runs the firmware of the TX-6 mixer. It needs a version after 0.3.214. If there is no such release yet, [build emu-xy from the source](Building-from-Source).

## Set it up

1. On the first start, click **Choose folder…**. If you use another device already, click its name at the left of the toolbar, select **TX-6** and click **Switch**. Then click **Choose folder…**.
2. Select the TX-6 firmware folder. The folder must contain `blackfin/bin/os.ldr` and `ble/bin/ble.bin`.
3. Click **Start**.

The device starts with the default settings of a new device. To start with the memory of a real TX-6, open **Settings > Devices**, select **Flash dump…** in the list beside the TX-6, and choose its 2 MiB flash dump.

To go back to another device, select it in the toolbar. Each device keeps its own memory.

On Windows, the TX-6 can start one time in each window. If you change its firmware, or select it again after another device, close the window and start emu-xy again.

## Controls

| Control | Use |
| --- | --- |
| Button | Click it. Right-click to hold it down. Right-click again to release it |
| Knob | Drag up or down. Double-click to set it to the middle |
| Fader | Drag it, or click a position |
| Encoder | Drag or scroll to turn it. Click to press it. Hold the mouse button to hold it down |
| Power switch, at the left | Click to turn the device on or off |
| Main plug, below the device | Click to connect or remove it |

Hold Shift while you drag to move a control in small steps.

## Keys

| Computer key | TX-6 |
| --- | --- |
| 1 to 6 | The track buttons |
| Q W E R T Y | Move faders 1 to 6 up |
| A S D F G H | Move faders 1 to 6 down |
| Left and Right, or Down and Up | Turn the encoder |
| Enter | Press the encoder |
| Comma and Period | FX I and FX II |
| Space | Shift |
| Z and X | Aux and cue |
| M | Connect or remove the main plug |
| P | The power switch |

MIDI CC 70 to 75 move the faders. MIDI CC 76 to 93 move the knobs, from the top row to the bottom row.

To change the keys, see [Keys and Knobs](Keys-and-Knobs#change-the-key-map).

## Connections

The **Connections** tab shows what is connected to the device:

| Row | Use |
| --- | --- |
| Listen to | The output that you hear: main, aux or cue |
| Input 1 to Input 6 | The sound at each input: nothing, silence, a tone, or a WAV file that repeats |
| USB-C | Nothing, a charger or a computer |
| Battery | The charge of the battery |
| Finish | The silver device or the black device |

When you select **computer**, your Mac gets a MIDI port with the name **TX-6 (emu)**. Music programs can use it to send MIDI to the device and to receive MIDI from it. Windows has no virtual MIDI ports, so this port is not available there.

## Memory

The TX-6 writes its settings to its memory when it turns off. For this reason, emu-xy turns it off with its power switch when you quit, restart it or switch to another device. emu-xy keeps the memory and the positions of the knobs and the faders for the next start.

If you import a different firmware version, the device starts as a new device. emu-xy keeps the old memory in the folder `before`, in the `storage` folder of [its own folder](Settings#folders).

**Restart in update mode** starts the device as if you hold the cue button. The device then waits for a firmware update.

## Not available for the TX-6

- Snapshots, input recordings and rewind
- The debugger and the storage browser
- The large display
- Runs without a window
- Bluetooth to other devices
- The CPU monitor
- The MIDI port **TX-6 (emu)** on Windows
