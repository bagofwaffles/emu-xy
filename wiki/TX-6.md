# TX-6

emu-xy also runs the firmware of the TX-6 mixer. It needs a version after 0.3.214. If there is no such release yet, [build emu-xy from the source](Building-from-Source).

## Set it up

1. Open **Settings > Setup**.
2. Click **Replace…**, or **Choose folder…** on the first start, and select the TX-6 firmware folder. The folder must contain `blackfin/bin/os.ldr` and `ble/bin/ble.bin`.
3. Click **Restart now**, or **Start** on the first start.

The unit starts with the default settings of a new unit. To start with the memory of a real TX-6, select **Flash dump from a unit** and choose its 2 MiB flash dump.

To go back to another unit, import its firmware again. Each unit keeps its own memory.

On Windows, the TX-6 can start one time in each window. If you change its firmware, or select it again after another unit, close the window and start emu-xy again.

## Controls

| Control | Use |
| --- | --- |
| Button | Click it. Right-click to hold it down. Right-click again to release it |
| Knob | Drag up or down. Double-click to set it to the middle |
| Fader | Drag it, or click a position |
| Encoder | Drag or scroll to turn it. Click to press it. Hold the mouse button to hold it down |
| Power switch, at the left | Click to turn the unit on or off |
| Main plug, below the unit | Click to connect or remove it |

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

The top of the **Monitors** tab shows what is connected to the unit:

| Row | Use |
| --- | --- |
| listen to | The output that you hear: main, aux or cue |
| input 1 to input 6 | The sound at each input: nothing, silence, a tone, or a WAV file that repeats |
| USB-C | Nothing, a charger or a computer |
| battery | The charge of the battery |
| finish | The silver unit or the black unit |

When you select **computer**, your Mac gets a MIDI port with the name **TX-6 (emu)**. Music programs can use it to send MIDI to the unit and to receive MIDI from it. Windows has no virtual MIDI ports, so this port is not available there.

## Memory

emu-xy saves the memory of the unit, and the positions of the knobs and the faders. The next start uses them.

If you import a different firmware version, the unit starts as a new unit. emu-xy keeps the old memory in the folder `before`, in the `storage` folder of [its own folder](Settings#folders).

**Restart in update mode** starts the unit as if you hold the cue button. The unit then waits for a firmware update.

## Not available for the TX-6

- Snapshots, input recordings and rewind
- The debugger and the storage browser
- The large display
- Runs without a window
- Bluetooth to other units
- The CPU monitor
- The MIDI port **TX-6 (emu)** on Windows
