# Settings

The **Settings** tab has six pages. emu-xy saves each change immediately. If a change needs a restart, a bar shows **Undo** and **Restart now**.

An option on the command line has priority over a setting. It applies to that run only, and emu-xy does not save it.

## Setup

This page has the firmware and the bootloader. See [Getting Started](Getting-Started#set-up-the-unit). To use a different firmware version, click **Replace…** and select its folder. The firmware can be for the OP-XY, the OP-1 Field or the TX-6. Each unit keeps its own storage.

## Display

| Setting | Use |
| --- | --- |
| Large display under the unit | Shows the display again, at 1x, 1.5x or 2x |
| Its direction | As the unit shows it, or as the raw portrait panel |
| The TX-6's finish | Silver or black. This row replaces the two rows above and the last row while a TX-6 runs |
| Audio view | A waveform or a spectrum in the Monitors tab |
| Text size of this panel | The size of the text in the side panel |
| Swap red and blue, Invert colours | Checks for people who write display code |

## Audio and MIDI

| Setting | Use |
| --- | --- |
| Sound | Turns the sound on or off |
| Audio delay | The audio queue in milliseconds. A larger value prevents gaps. A smaller value makes the keys faster |
| MIDI input | The MIDI inputs that play the unit |
| USB MIDI port for a DAW | Makes the port **OP-XY (emu)** or **OP-1 Field (emu)** for music programs. Not available on Windows |

See [Audio and MIDI](Audio-and-MIDI).

## Keys

| Setting | Use |
| --- | --- |
| Key map | Opens the [key editor](Keys-and-Knobs#change-the-key-map) |
| Key legend | Shows the computer keys on the unit |

The page also lists the shortcuts.

## Folders

| Folder | Contents |
| --- | --- |
| Screenshots | Pictures from Ctrl+G and Ctrl+Shift+G |
| Videos | Videos from Ctrl+V |
| Saves | Snapshots and input recordings |
| emu-xy's own folder | The settings, the firmware, waffle-boot, the storage, the caches and the saves |

emu-xy's own folder is in this place:

| System | Folder |
| --- | --- |
| Mac | `~/Library/Application Support/emu-xy` |
| Windows | `%APPDATA%\emu-xy` |
| Linux | `$XDG_CONFIG_HOME/emu-xy`, or `~/.config/emu-xy` |

To use a different folder, set the environment variable `EMU_XY_CONFIG_DIR`. This is useful for a second, separate setup.

The folder contains these items:

| Item | Contents |
| --- | --- |
| `settings.txt`, `setup.txt` | Your settings |
| `keymap.txt`, `keymap-op-1-field.txt`, `keymap-tx-6.txt` | Your key maps for the OP-XY, the OP-1 Field and the TX-6 |
| `board.toml`, `board-op-1-field.toml`, `board-tx-6.toml` | The [board files](Board-Files) that the Setup page writes |
| `firmware/` | The copy of your firmware |
| `waffle-boot/` | The downloaded bootloader |
| `update.txt` | The time of the next update check, and the version that you skipped |
| `storage/` | The files on the unit, and the [backups](Storage#backups) |
| `saves/` | Snapshots and input recordings |
| `code-cache/` | Translated code and the fast-start state. If you delete it, emu-xy makes it again |

## Advanced

| Setting | Use |
| --- | --- |
| Run at real-time speed | **Off** runs the unit as fast as your computer can |
| Fast start | **Off** boots from power-on each time. See [Fast start](Snapshots-and-Recording#fast-start) |
| Command-line tool | Shows the path of the [runner](Command-Line) |
| Check for updates | Asks GitHub once a day for a new release. The default is **On**. See [Updates](#updates) |
| Check now | Asks immediately, and shows the result. The line above it shows your version |

## Updates

When a new release is available, a bar shows below the unit.

| Button | Use |
| --- | --- |
| Download | Downloads the package for your computer to your Downloads folder |
| What's new | Opens the page of the release in your browser |
| Skip this version | Does not show this version again. emu-xy tells you about the next one |
| Close | Hides the bar until the check on the next day |

emu-xy compares the package with the checksum of the release. If they are different, emu-xy deletes the package.

emu-xy does not install the update. To install it:

1. Click **Show in Finder** or **Show in Explorer**.
2. Quit emu-xy.
3. Open the package.
4. On a Mac, move the new app to the place of the old one. On Windows, use the new folder in place of the old one.

Your settings, firmware and files stay, because they are in emu-xy's own folder.

The check gets one page from GitHub. emu-xy does not send your version, your files or other data about you. To stop the check, set **Check for updates** to **Off**. For one run, use the option `--no-update-check`.

On Linux and on a Mac with an Intel processor, the bar has no **Download** button. Click **Release page** to open the page of the release.
