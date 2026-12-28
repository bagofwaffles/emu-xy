# Storage

The **Storage** tab shows the files on the device. Use it to add samples, make backups and organize your files.

![The Storage tab with the menu of a folder](https://raw.githubusercontent.com/bagofwaffles/emu-xy/main/docs/ui/storage.png)

## The two places

| Place | Contents |
| --- | --- |
| Your files | Samples, projects and presets |
| System files | The factory content, the settings and the logs |

> **Be careful with System files.** A change there can stop the device from starting. If this occurs, use [Reset to factory](#reset-to-factory).

## Add files

1. Open the folder that you want.
2. Click **Add files…** or **Add folder…**, or drop the files on the window.
3. If the window asks, confirm that the device stops.
4. Click **Restart** in the message below the device when all of your changes are done.

The running OS keeps its own copy of the file list. For this reason, the first change stops the device until you restart it. Save your work on the device before you change files.

## Work with files

Select a file or a folder. Then use the buttons, or click with the right mouse button to open the menu.

| Action | Result |
| --- | --- |
| New folder | Makes a folder in the current folder |
| Rename | Changes the name in the list |
| Duplicate | Makes a copy in the same folder |
| Move to… | Moves the selection. You can also drag it to a folder |
| Save to Mac… or Save to computer… | Copies the selection to your computer. It does not replace files there |
| Delete… | Deletes the selection after a question |
| More | Has Copy, Paste, Select all, Copy path, Get info and Reset to factory |

To find a file, type its name in the search box. The search includes all folders of the place.

If a name exists already, emu-xy asks what to do: replace the file, keep both, or skip it.

## Keyboard

After a click in the list, the keyboard controls the list and not the device. On a Mac, use Cmd in place of Ctrl.

| Key | Action |
| --- | --- |
| Enter | Open the folder |
| F2 | Rename |
| Delete | Delete |
| Ctrl+A, Ctrl+C, Ctrl+V | Select all, copy, paste |
| Ctrl+F | Search |
| Ctrl+Up | Go to the folder above |
| Escape | Cancel, then give the keyboard back to the device |

## What the device saves

emu-xy keeps the projects, presets and settings that the OS saves. It writes them to a storage file some seconds after the change, and again when you quit. The status bar shows `storage: saved` and the name.

Work that the OS has not saved yet is lost when you quit, as on a real OP-XY without power.

emu-xy does not keep the changes in these cases:

- You replay an input recording. This applies until the next restart.
- You start the window with `--scenario`, `--record` or `--no-save-storage`.

## Backups

The storage file is in the `storage` folder in [emu-xy's own folder](Settings#folders). Its name is `board-` and a code, with the ending `.emmc`.

| File | Contents |
| --- | --- |
| `board-CODE.emmc` | The current storage |
| `board-CODE.previous.emmc` | The storage before the last run that changed it, or before the last edit |
| `board-CODE.before-snapshot.emmc` | The storage before a loaded snapshot replaced it |

To go back to an older copy:

1. Quit emu-xy.
2. Move `board-CODE.emmc` to a different folder.
3. Rename the older copy to `board-CODE.emmc`.
4. Start emu-xy.

## Reset to factory

**Reset to factory** removes your changes and builds the storage from the firmware again. It is in the **More** menu and in **File > Reset storage to factory…**. emu-xy keeps the old storage as `board-CODE.previous.emmc`.
