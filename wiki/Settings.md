# Settings

The **Settings** tab has six pages. emu-xy saves each change immediately. If a change needs a restart, a bar shows **Undo** and **Restart now**.

An option on the command line has priority over a setting. It applies to that run only, and emu-xy does not save it.

## Setup

This page has the firmware and the bootloader. See [Getting Started](Getting-Started#set-up-the-unit). To use a different firmware version, click **Replace…** and select its folder.

## Display

| Setting | Use |
| --- | --- |
| Large display under the unit | Shows the display again, at 1x, 1.5x or 2x |
| Its direction | As the unit shows it, or as the raw portrait panel |
| Audio view | A waveform or a spectrum in the Monitors tab |
| Text size of this panel | The size of the text in the side panel |
| Swap red and blue, Invert colours | Checks for people who write display code |

## Audio and MIDI

| Setting | Use |
| --- | --- |
| Sound | Turns the sound on or off |
| Audio delay | The audio queue in milliseconds. A larger value prevents gaps. A smaller value makes the keys faster |
| MIDI input | The MIDI inputs that play the unit |
| USB MIDI port for a DAW | Makes the port **OP-XY (emu)** for music programs. Not available on Windows |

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
| `keymap.txt` | Your key map |
| `board.toml` | The [board file](Board-Files) that the Setup page writes |
| `firmware/` | The copy of your firmware |
| `waffle-boot/` | The downloaded bootloader |
| `storage/` | The files on the unit, and the [backups](Storage#backups) |
| `saves/` | Snapshots and input recordings |
| `code-cache/` | Translated code and the fast-start state. If you delete it, emu-xy makes it again |

## Advanced

| Setting | Use |
| --- | --- |
| Run at real-time speed | **Off** runs the unit as fast as your computer can |
| Fast start | **Off** boots from power-on each time. See [Fast start](Snapshots-and-Recording#fast-start) |
| Command-line tool | Shows the path of the [runner](Command-Line) |
