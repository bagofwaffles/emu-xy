# Using the Window

The top part of the window is the unit. The bottom part is the side panel, with five tabs. The status bar is at the bottom.

A [TX-6](TX-6) is taller than it is wide. Its side panel is at the right, and has three tabs.

## The unit

- Click a key to press it. Drag a knob to turn it. See [Keys and Knobs](Keys-and-Knobs).
- The display shows what the OS draws. Press Ctrl+Z to show a larger copy below the unit.
- Change the size of the window to change the size of the unit.

## The tabs

| Tab | Use |
| --- | --- |
| Monitors | See the speed, the audio level, the load of the processors, the memory and the input and output |
| Debugger | Stop and inspect the firmware. See [Debugging](Debugging) |
| Keys | See and change the key map. See [Keys and Knobs](Keys-and-Knobs#change-the-key-map) |
| Storage | Manage the files on the unit. See [Storage](Storage) |
| Settings | Set up emu-xy. See [Settings](Settings) |

Press Ctrl+D to hide or show the side panel. Click the header of a section to fold it.

## The status bar

The status bar shows the state, the unit time and the speed. A speed of `1.00x` is real time. Messages also show here, for example the name of a file that emu-xy saved.

## The update bar

When a new release of emu-xy is available, a bar shows between the unit and the side panel. See [Updates](Settings#updates).

## Shortcuts

The shortcuts use the Control key on all systems, also on a Mac. Each shortcut is also in the menus.

| Shortcut | Action |
| --- | --- |
| Ctrl+H | Show which computer key is which key of the unit |
| Ctrl+K | Open the key editor |
| Ctrl+D | Show or hide the side panel |
| Ctrl+Space | Pause or resume |
| Ctrl+T | Turn real-time speed on or off |
| Ctrl+Z | Change the display below the unit: off, 1x, 1.5x, 2x |
| Ctrl+O | Show that display as the raw portrait panel |
| Ctrl+B | Exchange red and blue |
| Ctrl+I | Invert the colors |
| Ctrl+S | Save a snapshot |
| Ctrl+L | Load the snapshot |
| Ctrl+R | Start or stop an input recording |
| Ctrl+P | Replay the input recording |
| Ctrl+G | Save a screenshot of the display |
| Ctrl+Shift+G | Save a screenshot of the window |
| Ctrl+V | Start or stop a video |
| Ctrl+Shift+R | Restart the unit |
| Ctrl+Shift+U | Restart the unit into the bootloader |
| Ctrl+Shift+B | Load the image files again and boot |
| Ctrl+E | Open the debugger |
| Ctrl+N | Step one instruction |
| Ctrl+Shift+Left | Go back one second. This needs `--rewind` |
| Ctrl+Q | Quit |

Escape does not quit.

## Restart

**Restart** starts the unit again. It uses the saved fast-start state if there is one.

**Restart into bootloader** starts the unit as if you hold the bootloader key at power-on. Use it to open the menu of the bootloader.
