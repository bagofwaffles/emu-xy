# Using the Window

From top to bottom, the window has these parts:

| Part | Use |
| --- | --- |
| Toolbar | Choose the device, pause it, take a screenshot, record a video, restart it, and open Settings |
| Device | Play it with the mouse, the computer keyboard or MIDI |
| Message | Shows only when there is something to tell or to ask |
| Tabs | Select what the panel shows |
| Panel | The monitors, the files, the debugger or the keys |
| Foot | What emu-xy did last, where your typing goes, and the device time |

A [TX-6](TX-6) is taller than it is wide. Its panel is at the right.

The window is dark. For a light window, or for one that changes with your computer, open **Settings > Display > Theme**.

## The toolbar

- **The name of the device**, at the left, opens the list of the devices. Select one to switch to it. emu-xy asks first, because the device that runs turns off. Each device keeps its own memory. For a device without firmware, the window then shows how to set it up.
- **Pause** stops the device until you click **Resume**. The text beside it shows the state. It also shows the speed when the bar below the device does not. A speed of `1.00x` is real time.
- **Screenshot** saves the display of the device. **Record video** starts a video, and the same button then stops it.
- **Restart** starts the device again. The arrow on the button opens the other ways to start it.
- **Settings** opens the [Settings](Settings) window.

On Windows and Linux, the menus are in the toolbar. When the window is narrow, the toolbar leaves out **Screenshot** and **Record video**. They stay in the menus.

## The device

- Click a key to press it. Drag a knob to turn it. See [Keys and Knobs](Keys-and-Knobs).
- The display shows what the OS draws. Press Ctrl+Z to show a larger copy below the device.
- Change the size of the window to change the size of the device. emu-xy remembers the size. To go back to the first size, select **View > Default window size**.

## The tabs

| Tab | Use |
| --- | --- |
| Monitors | See the load of the processors, where the time goes, the memory and the audio level. The button under them shows more: the translator, the input and output, and the display |
| Storage | Manage the files on the device. See [Storage](Storage) |
| Debugger | Stop and inspect the firmware. See [Debugging](Debugging) |
| Keys | See and change the key map. See [Keys and Knobs](Keys-and-Knobs#change-the-key-map) |

A TX-6 has two tabs: **Connections**, with what is plugged into it, and **Keys**.

The panel is hidden at first. To show it, click a tab, click **Show panel**, or press Ctrl+D. The window becomes larger and the device keeps its size. To hide the panel, click **Hide panel**, click the open tab, or press Ctrl+D.

![The window with the panel: the monitors below the device](https://raw.githubusercontent.com/bagofwaffles/emu-xy/main/docs/ui/panel.png)

While the panel is hidden, the bar with the tabs shows the load of each processor, the speed and the audio level. To select what it shows, open **Settings > Display**. A TX-6 shows no processor load.

## Messages

One message at a time shows below the device. For example, it tells you that the device stopped, that you changed the storage, or that a [new release](Settings#updates) is available. The buttons for it are beside the text.

## Shortcuts

The shortcuts use the Control key on all systems, also on a Mac. Each shortcut is also in the menus.

| Shortcut | Action |
| --- | --- |
| Ctrl+H | Show which computer key is which key of the device |
| Ctrl+K | Open the key editor |
| Ctrl+D | Show or hide the panel |
| Ctrl+Space | Pause or resume |
| Ctrl+T | Turn real-time speed on or off |
| Ctrl+Z | Change the display below the device: off, 1x, 1.5x, 2x |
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
| Ctrl+Shift+R | Restart the device |
| Ctrl+Shift+U | Restart the device into the bootloader |
| Ctrl+Shift+B | Load the image files again and boot |
| Ctrl+E | Open the debugger |
| Ctrl+N | Step one instruction |
| Ctrl+Shift+Left | Go back one second. This needs `--rewind` |
| Ctrl+Q | Quit |

Escape does not quit.

## Restart

**Restart** starts the device again. It uses the saved fast-start state if there is one.

**Restart into bootloader** starts the device as if you hold the bootloader key at power-on. Use it to open the menu of the bootloader.
