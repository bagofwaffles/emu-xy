# The emulator window (`emu-xy-gui`)

`crates/frontend` is the emulator's window and a debugging platform for firmware work, for the
OP-XY, the OP-1 Field (["The OP-1 Field"](#the-op-1-field)) and the TX-6 (["The
TX-6"](#the-tx-6)): a clickable device face drawn
from the project's own drawing of the unit with the display in it (its keys with their LEDs, the
four encoders, the volume knob), a panel under it
with live monitors (processor, memory, audio, I/O, translator, display, watches), the host
keyboard, mouse and MIDI as the unit's keys, encoders and controls, and the DAC to the host's audio
device. It drives a `Platform` (`crates/frontend/src/platform.rs`):

- `--board <toml>`: the OS board (`OsPlatform`, `crates/frontend/src/os.rs`, over `board::os`
  and `board::os_io`; [board.md](board.md)), built from a board file exactly as `emu-xy run` builds
  it. For a TX-6 the board file has `[tx6]`, and the platform is `tx6::platform::Tx6Platform`;
- `--fake`, or no `--board`: a test pattern with sines and an LED chase (`FakePlatform`), for
  trying the window without images. `--fake-device tx-6` is the same for the TX-6's window.

## Running it

```bash
tools/run-gui.sh
```

This rebuilds the window (release) and runs the OS board with the factory content. Without a board file it uses `target/os-content.toml` if that exists, and otherwise runs the device that was set up (["Set-up"](#set-up); on a new install the window opens with the two steps to the first start). A board file can go first, and any other arguments go to `emu-xy-gui` (`tools/run-gui.sh --usb-midi`, `tools/run-gui.sh my-board.toml --no-audio`). By hand:

```bash
cargo run --release -p frontend --bin emu-xy-gui -- --board board.toml
```

The board file needs `[os]` (`os = ".../os.ldr"`, optionally `content =` the factory content
directory, or `emmc =` a card image), as in [cli.md](cli.md). The master boots the downloaded
waffle-boot unless the board file names another boot source (`[images] flash`, a unit's SPI flash
image, or `[images] bootloader`, a bootloader LDR) or the window is given `--flash FILE` or
`--bootloader FILE|waffle-boot` ([board.md](board.md), "Boot source"); the window logs the source
it boots (`emu-xy-gui: boot source: ...`).

### Settings

**Settings** in the toolbar (Cmd+, on a Mac) opens a window of its own (`gui::settings_window`; the
pages are `gui::settings`, their state `bootsrc::Desk`). It is a second viewport that egui draws
only when something in it changes, so it takes nothing from the device's pictures. The categories
are at the left, one row a setting (its name, a line on what it is or does, its control) and a bar
at the foot when something waits. In a narrow window the categories go across the top and a control
that does not fit beside its text goes under it; a long page scrolls. It opens on the category last
looked at.

| Category | Rows | On the command line |
| --- | --- | --- |
| Devices | each device, its firmware and what it starts with | `--board`, `--flash`, `--bootloader` |
| Display | the theme; the large display under the device and its direction; the audio view; the text size; swap red and blue; invert; what the bar under the device shows while the panel is hidden; for a TX-6 its finish | `--display-zoom`, `--orientation`, `--ui-scale`, `--swap-rb`, `--invert` |
| Audio and MIDI | sound and its delay; the MIDI input; the USB MIDI port | `--no-audio`, `--audio-lead-ms`, `--no-midi`, `--midi-in`, `--usb-midi` |
| Keys | the key map in use, with a button to the Keys tab; the key legend; the shortcuts (the menus' own list) | `--config` |
| Folders | where screenshots and videos go; the saves; emu-xy's own folder | `--capture-dir`, `--snapshot` |
| Advanced | real-time speed; fast start; where the command-line runner is; the check for updates, and the version ("Updates"); waffle-boot's download | `--unthrottled`, `--no-fast-start`, `--boot-from-reset`, `--no-update-check` |

- **What acts when.** Most settings act at once. The firmware, what
  the device starts with, the sound, its delay, the USB MIDI port and fast start need the emulator
  started again: the bar then says what waits, with **Undo** (back to what runs) and **Restart
  now**. They are saved either way, so the next launch has them.
- **The command line wins** for that run and is not saved: the row says "Set on the command line
  for this run". A setting that needs a restart cannot be changed then; one that acts at once can,
  and the change is saved.
- **The menus and the hotkeys** change the same settings (`Gui::change`), so what Ctrl+T, Ctrl+Z,
  Ctrl+O, Ctrl+B and Ctrl+I set is on the page, and there at the next launch.
- **The keyboard** is the Settings window's own while that window is in front: Tab, the arrows, Space
  and Enter work the page (the control with the focus is outlined), and no key reaches the device.
  Escape leaves a field, then closes the window.
- **Folders.** A path too long for its row loses its start, not its end; the whole path is shown
  on hover, and **Copy path** copies it. **Open** opens the folder (Finder, Explorer or
  `xdg-open`; `settings::open_folder`). The command-line runner `emu-xy` is named when it is
  beside the window's program (inside the macOS app at `Contents/MacOS/emu-xy`, or in the Windows
  release's folder; `settings::cli_beside`), since it is not on `PATH`.

### Set-up

What was set up is saved in the per-user folder (`frontend::setup`, `board::boot::config_dir`), a file for
each unit: `setup.txt` for the OP-XY, `setup-op-1-field.txt` and `setup-tx-6.txt` once those have
something in them (`setup::Setups`). Each has the same lines:

```
boot = "waffle-boot"
firmware = "/…/emu-xy/firmware/1.2.1"
bootloader_file = "/…/my-bootloader.ldr"
flash_file = "/…/unit.bin"
```

`boot` is `waffle-boot`, `firmware`, `bootloader:PATH` or `flash:PATH`; `bootloader_file` and
`flash_file` are the files chosen last. `setup.txt` also says which unit is the current one, the
one the window runs: `device = "op-xy"`, `"op-1-field"` or `"tx-6"`. Versions
that know the OP-XY alone read `setup.txt` as they always did, skip that line, and run the OP-XY;
when one saves the file the line goes, and the OP-XY is the current unit again. They leave the other
files alone. A `setup.txt` with another unit's firmware is of a version that kept one setup for all
of them: it becomes that unit's setup, and that unit the current one.

- **Firmware.** **Choose folder…** or **Replace…** takes a firmware folder (one holding
  `blackfin/bin/os.ldr`, and for all but the TX-6 `blackfin/content/`, as a firmware package
  unpacks; picking its `blackfin` folder works too) and copies `blackfin/bin/`,
  `blackfin/content/`, the TX-6's `ble/bin/` and the version files into `firmware/<version>/` (an
  OP-1 Field's into `firmware/op-1-field-<version>/`, a TX-6's into `firmware/tx-6-<version>/`) on a
  helper thread, with its progress in the row. It goes into the setup of the unit its OS
  is for (`setup::firmware_model`: every version of the OP-XY's OS names the `OP-XY`, no version
  of the OP-1 Field's or the TX-6's does), which is the current one from then on; the other units'
  setups stay as they are.
- **Starts with** (a list for each device) one of four: **waffle-boot** (the default; the row on the
  Advanced page fetches the latest release, `cli::fetch`, only on the click), the firmware's **own
  bootloader** (the imported `blackfin/bin/bootloader.ldr`), a **bootloader file** or a **flash
  dump** (each of these two asks for its file).
  [board.md](board.md), "Boot source", has what each boots. A TX-6 starts with its firmware's own
  bootloader or a 2 MiB flash dump of a TX-6, and its list has those two alone
  (`setup::BootChoice::on`).
- **Restart now** writes `board.toml` (for an OP-1 Field `board-op-1-field.toml`, for a TX-6 `board-tx-6.toml`, so that each
  unit keeps its own storage) in the per-user folder from the choices, ends the emulator
  process as a quit does (waiting up to 30 s) and starts a new one on it. With the emulator on a
  thread of the window's process (`--single-process`, and always on Windows) it stops that thread
  and starts a new one, with the window's audio device unless the sound or its delay changed
  (`Gui::restart_thread`); `--scenario` is not applied again then. A window attached to a
  `--listen` emulator does not restart it.

- **Another device** is chosen in the toolbar's list (`gui::toolbar`, `Desk::switch`). While one
  runs, the message strip under it asks first (`strips::Message::Switch`), since it is turned off as
  a quit does it: the storage is saved, and what the OS had not written yet is lost. One without
  firmware is then set up in the panel (below). A TX-6 stays in the list, greyed, in a build that has
  no TX-6 in it (`tx6::runs_here`).

Without `--board` (or `--fake`) the window runs that board file, written again from `setup.txt`
at each start. **Until a device can start** nothing runs, and the panel has the two steps to it
instead of tabs (`gui::setup`, `Desk::steps`): get the firmware (**Choose folder…**; the firmware is
the user's own, none is included), and start the device (**Download and start** with waffle-boot,
the one suggested, or **Start** when what it starts with is there; the other choices are folded
under **Start with something else**). On the very first start there is no device yet, and the three
are shown side by side over the steps. The device starts when that button is pressed; after
**Download and start**, by itself once the download is done. A failed import or download says why in
its step.

The firmware folder picked may be the folder a package unpacks to, its `blackfin` or
`blackfin/bin` folder, or a folder holding exactly one such folder (`setup::firmware_root`).
Anything else gets a message that says what is wrong and what to pick: not a firmware folder (no
`blackfin/bin/os.ldr`), an incomplete one (a `blackfin` folder without the OS), several firmware
folders in it (pick one), or one that cannot be read (`setup::unreadable`; for a permission
error on macOS, where in System Settings to allow it, or to copy the folder into the home folder
first). A firmware without `blackfin/content` is imported, and the message says the unit starts
without its factory content. With `--board` the board file names the firmware, and Restart now starts the emulator again
on it with the chosen bootloader in place of its boot source, for that run (the firmware's own
bootloader cannot be picked then). An emulator that stops because waffle-boot is not downloaded
shows the two steps again; the device starts by itself when a download is finished then. `--tab settings` opens the Settings window at the start. `[cpu] tier`
picks `timed` (the board the window writes, and `tools/run-gui.sh`'s: the translator with
the timing model's cycles, so the panel's load is the unit's; [translator.md](translator.md),
"Timed translation"), `translator` (one cycle an instruction) or `interp`.
`[cpu] code_cache = "DIR"` (or `EMU_XY_CODE_CACHE=DIR`) keeps the translator's compiled code
between runs, so the second boot of the same firmware skips about 4 s of compiling
([cli.md](cli.md), "The code cache"): off by default, written when the window quits (the emulation
thread drops the cores), every 30 s while new blocks come in, and on Ctrl-C or SIGTERM (from
helper threads, so the emulation thread never waits on the disk; a killed window loses at most
30 s of compiles). `tools/run-gui.sh` has the window fill it ahead of time (`--precompile`: `emu-xy precompile`, [cli.md](cli.md)
"Pre-translation"; "Start-up status" below) when it holds nothing of the build. The cache is host code compiled from your images, so it is derived
from them: put it under `target/` or a user cache directory such as `~/Library/Caches/emu-xy`,
never in the repository. The board the window writes sets it to `code-cache/` in the per-user folder, so a
new user has it (and the fast-start snapshot kept there) without configuring anything. What it
holds depends on the host: on Apple silicon the pinned-register tier runs nearly every block and
its code is not cached ([translator.md](translator.md), "The pinned-register tier"; emitting it
again costs about 5 us a block), so a normal window run writes no cache file there and the
panel's Translator section says `code cache: not used`; the cache serves the Cranelift tier
(`EMU_XY_PIN=0`, a debugger breakpoint or step). On x86-64, which has no pinned tier, every
compiled block goes into it. Either way the second launch is fast through the fast-start snapshot ("Fast start").
`[io] audio_slots` picks the two DAC slots played as left and right. `[run] limit_ns` and
`[os] stall_ms` are ignored: the window runs until it is closed. The window builds the board with
no observers (`board::os::Observers::NONE`, [board.md](board.md), "Observers"): it reads the display,
the LEDs, the power state and the audio through `OsIo` and never asks for a report, so no
function-entry or MMR hook is installed and no report hash is computed. A file without `[os]` is refused
before the window opens; the images are read on the emulation thread
after it opens (the message strip says how far it is meanwhile; "Start-up status"), and a failure
there is in the strip as the reason it stopped.

Always build `--release`; a debug build runs roughly 30 times slower again.

Options (`--help` lists them all): `--scale S` (the face's starting width, 500 × S points),
`--ui-scale N` (the panel's), `--display-zoom Z` (the display under the face at 1, 1.5 or 2 ×
its 480 × 222 points, or `off`, the default, or as last set; "The window"), `--density N` (device pixels per point, 1 to
3; "Pixel density"), `--panel` and `--no-panel`, `--orientation landscape|panel` (the panel's
display), `--swap-rb`,
`--invert`, `--config PATH` (key/MIDI map, below), `--dump-config`, `--no-audio`,
`--audio-lead-ms N` (the audio cushion, under "Speed" below; default 80), `--no-midi`, `--window-shot-after S` ("Screenshots and video"),
`--midi-in NAME`, `--midi-out NAME`, `--list-ports`, `--unthrottled`, `--snapshot PATH`,
`--record PATH`, `--usb-midi`, `--usb-audio`, `--boot-from-reset`, `--no-fast-start` (both
under "Fast start" below), `--no-save-storage` ("Storage"), `--no-update-check` ("Updates"), `--single-process`, `--quit-after S`, `--listen SOCKET` and `--attach SOCKET` (under "Two
processes" below), `--break CORE:ADDR` (under "The debugger" below), `--gdb PORT` (under "GDB in
the window" below), `--watch-images` (under "Reload and reboot" below), `--rewind`,
`--rewind-every-ms N`, `--rewind-keep N`, `--rewind-mb N` (under "Rewind" below), `--history N`
(under "History" below), `--scenario FILE` (under "Recording, replay, snapshots" below),
`--ui-script FILE` ("Scripted runs" below), and
for the fake only `--fake-speed R`.

The MIDI ports (and `--usb-midi`'s virtual ports) open on their own thread after the emulation
thread has started: CoreMIDI's set-up takes about 0.6 s, at times several seconds (4.7 s once,
measured), and neither the window nor the board waits for it. MIDI that arrives before the
ports are open is not seen.

`--usb-midi` (with `--board`) plugs the USB host into the OS board (`[usb] host = true` added
to the board file if it has none; [devices/usb.md](devices/usb.md)) and opens two virtual MIDI ports
named `OP-XY (emu)` (or `OP-1 Field (emu)`), one in and one out (midir `create_virtual`: CoreMIDI on macOS, ALSA or
JACK on Linux; not on Windows, where the window says why and runs with the host but no ports). What a DAW sends to the
port goes to the OS over USB-MIDI bulk OUT; what the OS sends on bulk IN comes out of the port
(`crates/frontend/src/usb_midi.rs` gathers SysEx). The direct path (`--midi-in`, MIDI to keys)
stays as it is and skips the emulator's own ports. A snapshot taken without the host is
refused by a board with it.

`--usb-audio` (with `--board`) adds `[usb] host = true` and `audio = true` and plays the guest's
USB Audio capture stream (iso IN 0x85, 44.1 kHz, `devices::usb::host::uac`) through cpal
instead of the DAC tap: what a computer would record from the OP-XY. The sound starts once the
host has enumerated and started the stream. It is the same content as the tap
([devices/usb.md](devices/usb.md), "Audio class"). Host-to-device audio (a computer playing into the OP-XY)
is not wired to a host input device yet. A board file that already has `[usb] audio = true`
plays the USB stream too, without the flag.

### Updates

The window asks GitHub for the project's latest release and says so when it is newer than the
program running (`frontend::update`; the HTTP side, shared with waffle-boot's download, is
`cli::release`). Nothing else in emu-xy uses the network without a click or a command.

- **When.** 5 s after the window opens, and then once an hour, a helper thread looks whether a
  check is due: a day after the last one, whichever window made it, or an hour after one that did
  not reach the server. The time of the next is in `update.txt` in the per-user folder
  (`next_check`, Unix seconds), written before the request; where it cannot be kept (no per-user
  folder, a file that cannot be written) there is no automatic check. The window, the emulator
  and the audio never wait for it. A check that fails, for want of a network or of a sensible
  answer, says nothing.
- **What is sent.** One `GET` of
  `https://api.github.com/repos/bagofwaffles/emu-xy/releases/latest` with the header
  `User-Agent: emu-xy`: no version, no system, nothing of the user. GitHub sees the address it
  comes from, as with any request.
- **What is newer.** The tag, `vMAJOR.MINOR.N`, against `host::VERSION`, number by number. Drafts
  and previews do not count (that address leaves them out, and the answer's own fields are looked
  at). **A build whose version was not counted from git** (`host::VERSION_COUNTED`: a source
  archive, a shallow clone) shows the plain version of `Cargo.toml`, which every release is newer
  than, so it never checks by itself; **Check now** tells it what the latest release is. A
  developer's build past the last release is newer than it and hears nothing.
- **The notice** is a strip between the device and the tabs, so it covers nothing; the panel or the
  window gives the room, not the face ("The window's size")
  (`gui::update`). **Download** gets the package, **What's new** opens the release's page in the
  browser, **Skip this version** is remembered (`skipped` in `update.txt`: silent up to that
  version, a newer one is said), **Close** puts it away until the next day's check.
- **The download** takes `emu-xy-VERSION-macos-arm64.zip` or `emu-xy-VERSION-windows-x86_64.zip`
  ([release.md](release.md), "The names are an interface") into the user's Downloads folder, with
  its progress and **Cancel**. It has the name `….zip.part` until its SHA-256 is the one the
  release's `SHA256SUMS.txt` gives; with another hash, without one, cancelled, or when the window
  closes, the part is deleted. No file is ever written over: a file of that name with the right
  hash is used as it is, beside another one the new file is `… (2).zip`. At most 256 MB, and no
  more than the release says, are taken. On macOS the system may ask first whether emu-xy may use
  the Downloads folder. Then **Show in Finder** (Explorer), and a line on how to install:
  **emu-xy installs nothing and runs nothing it downloaded**. A file emu-xy writes has no
  quarantine mark (macOS) or Mark of the Web (Windows), so the system's first-start warning, which
  a browser's download gets, may not come: the hash and the HTTPS connection are the check.
- **Elsewhere** (Linux, an Intel Mac), or when a release lacks the package, the notice offers the
  release's page alone.
- **What GitHub sends is untrusted.** The tag must be `v` and three plain numbers; file names and
  the page's address are made from those numbers, never taken from the answer. Files come over
  https from GitHub's own hosts only (`cli::release::HOSTS`), at each redirect too. Every answer
  has a size limit, and what an error shows of it is cut and cleaned.
- **Settings > Advanced** has the switch (`check_for_updates`, on by default), the version, and
  **Check now**, which asks at once, due or not, also with the switch off, shows a skipped version
  too, and says "Up to date" or what went wrong.
- **Off for a run**: `--no-update-check`, or `EMU_XY_NO_UPDATE_CHECK=1` in the environment (the
  switch then says it was set on the command line). A scripted run (`--ui-script`, `--quit-after`,
  `--window-shot-after`) never uses the network for this, not even for Check now, and a
  `--listen` or `--engine` process has no window to check for.
- **For tests**: `EMU_XY_UPDATE_URL` names another server in place of the API's address (https, or
  http on this computer), which a scripted run then does ask, and files may come from that server
  too; `EMU_XY_DOWNLOADS_DIR` is used in place of the Downloads folder.

Tests, against a fake release on 127.0.0.1 (none reaches the network): `tests/update.rs`,
`gui::window::tests::the_notice_of_a_release_is_a_strip_under_the_face`,
`gui::settings::tests::the_update_check_is_turned_off_and_asked_for_and_says_what_it_found`.

## Two processes

The window and the emulator run in two processes on macOS and Linux
(`crates/frontend/src/remote.rs`, `wire.rs`). `emu-xy-gui` opens the window and starts the
emulator from its own executable with the same arguments plus `--engine SOCKET` (internal), a
Unix socket in the temporary directory, removed once the emulator has connected. The emulator
process builds the board, runs the emulation thread (`runner`, unchanged) and owns the audio
device, so pacing on the audio ring's fill works as in one process; the window process has the window,
the keyboard, the mouse and MIDI (MIDI in becomes inputs there; the guest's MIDI out arrives in
the snapshots and goes to the ports from the thread that waits for them, whatever the window is
doing). `--single-process` puts the emulator on a thread of the window's process; on
other platforms that is the only way.

- **Messages** (`wire.rs`): the window sends the same `Command`s as the in-process channel
  (inputs in the input-script format, which round-trips every input); the emulator sends the
  same `Published` snapshot as the in-process one (`runner::Shared`) each time the emulation
  thread publishes (about 60 Hz), plus the audio device's figures for the panel. The frame (about
  300 KiB) goes only when the picture changed, and the monitors' numbers when they were read
  again; a window that attaches gets both at once. A message is a `u32` length and its bytes; both
  ends are one build, so the format is not versioned.
- **Ending:** closing the window sends Quit and waits for the emulator process, which saves the
  code cache as the thread did (during `--precompile`'s pass it cancels the pass and ends at
  once: "Start-up status" below). A window that dies closes the socket, which the emulator takes
  as Quit (it exits within about a second, saving). Both save what the unit saved first ("Storage", "The
  unit's own writes"). An emulator process that has not ended 30 s
  after the quit (`remote::QUIT_WAIT`) is killed, and the log says so: one blocked in the system,
  for example opening an image while macOS waits for an answer to a folder-access prompt, never
  reads the Quit. (With `--single-process`, and on Windows, an emulation thread stuck that way
  is left after the same wait and ends with the window's process.) An emulator that dies leaves the window open with `STOPPED: the emulator
  process ended`.
- **Logs:** both processes write to the same stderr; the emulator's lines are the platform's
  (fast start, platform ready), the window's the window's. `emulator process PID at N ms` names
  the child.
- **Speed:** the same as in one process: the emulation thread is single-threaded
  either way and is the 100 % core; the window's drawing (about a quarter of a core) was already
  on another thread. What two processes give is isolation and a seam for a window, debugger or
  browser front end that attaches to a running emulator.

`--quit-after S` closes the window after S seconds as Ctrl+Q does and logs the guest time
reached (`quit at guest T s`), for scripted runs and A/Bs of the two arrangements.

### Restart, listen and attach

- **Restart.** When the emulator process has ended (it crashed, was killed, or stopped), the
  message strip says so, with **Restart**, and the panel has the hint
  `Ctrl+Shift+R starts the emulator again` in amber. Either starts a new emulator process from
  the window's executable with the window's own arguments (`remote::Spawned::restart`), so a
  fast start applies exactly as at the first start; an old process still running (the Settings
  window's **Restart now**, or another device) is told to quit, so that it saves, and killed if it does not. Every sender of commands (the window's loop, the MIDI thread's USB
  ports) goes through one `runner::CommandLink`, which the restart points at the new process's
  channel. What the old process held is gone with it: the guest state, a recording it was
  writing (Ctrl+R starts a new one), the inputs it had queued. Ctrl+Shift+R while the emulator
  runs boots its machine again ("Restart and the bootloader"); with `--single-process` an
  emulator thread that ended cannot be started again (the Restart buttons are greyed
  and say so).
- **Listen.** `emu-xy-gui --listen SOCKET [--board BOARD.toml | --fake] [emulator options]`
  runs the emulator without a window: the board, the fast start, the audio device and the
  emulation thread as in the emulator process above, running from the start whether a window
  is attached or not. SOCKET is a Unix socket path; a bare name (no directory) goes in the
  temporary directory (`remote::socket_at`). A socket some emulator still listens on is
  refused; a stale file (nothing listening) is replaced. The file is removed when the emulator
  ends. The log names it and the command to attach.
- **Attach.** `emu-xy-gui --attach SOCKET [window options]` opens a window onto that emulator
  (the window's options: `--scale`, `--ui-scale`, `--config`, MIDI, ...; the emulator's options
  belong to `--listen`, and `--board`, `--fake`, `--scenario` are refused here). One window at
  a time: one that attaches while another is attached shows
  `STOPPED: another window is attached to the emulator at SOCKET` and the first is unaffected.
  Ctrl+Q (or closing the window, or `--quit-after`) closes the window and leaves the emulator running
  (`Command::Detach`); a window that crashes or is killed closes its socket, which the
  listening emulator takes the same way; Ctrl+Shift+Q stops the emulator too (it saves the code
  cache as a window's quit does). The next `--attach` gets the frame at once and the guest time
  goes on from where it is. If the emulator goes away, Ctrl+Shift+R attaches again to the same
  socket (an emulator listening there again).

The default is unchanged: a window started without `--attach` starts its own emulator process
and stops it when it closes. Tests: `remote::tests::a_listening_emulator_outlives_its_windows`
(the sessions over a real socket with a stand-in emulation thread) and
`crates/frontend/tests/remote_processes.rs` (the real executable with the fake platform: two
windows attached in turn to `--listen` with the guest time going on between them, a window that
dies, attach again, Ctrl+Shift+Q's Quit; and a window's emulator process killed with SIGKILL and
started again, commands reaching the new process).

## Fast start

`tools/run-gui.sh` comes up at the OS's main screen in under a second when nothing has changed
since the last run (`crates/frontend/src/fast_start.rs`): the first window boots from reset
and, at the main screen, writes a board snapshot (`board::os_snap`, the same format as `emu-xy
run --snapshot-at`); the next window restores it instead of booting. On an M1 Pro with the code
cache warm, the main screen shows 0.72 s after the process starts (about 1.0 s after
`run-gui.sh` is started, its cargo check included), against about 7.3 s for the boot to the same
guest time.

- **What is saved:** the whole board, as `OsBoard::snapshot_file` writes it, at the first 1 ms
  slice boundary at or after `[os] fast_start_ms` of guest time (default 10000 ms: on the timed tier the OS
  draws its main screen between 4.86 s and 5.42 s, redraws once at 7.89 s and changes nothing
  from then to 14 s; observed with `emu-xy run` and its `screen.txt`). A restored window
  continues exactly as the boot would have from that time (test
  `crates/frontend/tests/fast_start.rs`), so whatever the OS still does after the mark runs in
  the window as usual.
- **Only a pristine boot is saved:** a run that started from reset and to which nothing was sent
  before the mark: no key, knob, MIDI note, USB MIDI, snapshot load (Ctrl+L) or replay (Ctrl+P).
  Otherwise nothing is written and the log says why (`fast start: not saved: ...`). A board file
  with `[os] restore` neither reads nor writes the file.
- **Where:** in the code cache's directory (`[cpu] code_cache` or `EMU_XY_CODE_CACHE`;
  `target/code-cache` under `run-gui.sh`), as `fast-start-CONFIG-IMAGES-HOST.snap` (about
  41 MB): the snapshot header's config and image hashes (what a restore checks) and a hash of
  the board file as the window built it (after `--usb-midi` and `--usb-audio` changed it; this
  covers `[cpu] tier`), the mark and the build (the executable's size and modification time).
  Any change to the images, the board file, the options that change the board or the emulator
  costs one boot, which writes a new file and deletes the older ones of the same configuration
  (config hash). Without a code cache directory there is no fast start (the log says so). The
  file is derived from the images: like the code cache it never goes in the repository.
- **When it is refused:** a file that does not restore (another snapshot version, a header that
  does not match, a short or damaged file) is reported as
  `fast start: FILE refused: REASON, booting from reset`, deleted, and the board is built again
  and boots from reset, which writes it anew. A successful one logs
  `fast start: restored FILE (N ms)`, and the panel and the title name the platform
  `OS BOARD (translator, FAST START)`.
- **Options:** `--boot-from-reset` ignores the file, boots from reset and writes it again at the
  mark; `--no-fast-start` neither reads nor writes it. `--scenario` turns it off: the run is not
  a pristine boot.
- **After the unit saved something** the storage file is another card, and with it the snapshot
  another file, which does not exist yet. So an emulator that wrote the storage file ("Storage")
  and has no snapshot for it starts, as it ends, a process nobody waits for: `emu-xy-gui
  --prepare-start --board BOARD.toml` (internal) boots the board on the new storage from reset
  without a window, writes the fast-start file at the mark, as a first window would, and ends (5
  to 10 s of one core on an idle machine). The next window then restores it. One that is opened
  sooner boots from reset itself: it takes the note `board-HASH.preparing` beside the storage file
  away, at which the process ends. Not after a kill or a signal, nor with `--no-fast-start`.
- The first window pays for the save: about 0.4 s at the mark, during which the window does not
  advance and the audio has one gap (the audio cushion, under "Speed", covers 80 ms of it).
- A recording started with `--record` on a fast-started window begins at the mark's guest time,
  not at power-on, so it replays only from that snapshot.
- Timing lines on stderr (`platform ready at N ms`, `first frame shown at N ms`) count from the
  start of `main`.

## Start-up status

The window opens at once, before any long start-up work, and the message strip under the device
(`frontend::gui::startup`) names what the emulator is doing, with a bar and the
time the phase has taken; it goes when the emulator runs normally. The
phases, sent from the emulator in its status (`Status::startup`, one field of the snapshot
message in `frontend::wire`; host-side only, nothing reaches the guest):

- **Translating the firmware ahead of time** (`--precompile`, which `tools/run-gui.sh` passes
  unless `EMU_XY_CODE_CACHE=off`): when the code cache holds no file of this build's code
  version, the emulator process runs `cli::precompile` (`emu-xy precompile BOARD --if-missing
  --prune`) on its emulation thread before the board is built. Step 1 of 3, the run from reset
  to the mark, has a bar of guest time towards it; steps 2 and 3, the master and the slave
  cores' passes, count the blocks found and compiled (`Translator::precompile_with`) under a
  sliding bar, since the number of blocks is known only when the discovery ends. On a 10-thread
  M-series host this takes about 35 s once per build. A failure goes to the foot and the
  window compiles as it runs. Closing the window (or Ctrl+Q, `--quit-after`, a window that
  dies) during the pass cancels it: a Quit or a closed command channel sets `RunConfig::quit` at
  once (`runner::watch_quit`, a thread in front of the emulation thread's channel, which the
  thread itself reads only between slices), the pass reads it between turns of the run and
  between blocks of the translation (`PrecompileArgs::cancel`, `Translator::precompile_with`),
  no board is built, and the emulator process ends within a fraction of a second (measured on
  the factory OS board, M-series: 0.05 to 0.08 s from the window's quit to the process's end,
  against 37 to 50 s before, when it finished the pass and built the board first). A core's cache file is written only when its translation completes: closed during the
  slave's pass the master's file stays and the slave's is not written; closed before, neither is
  (not the run's compiles either), and the next `--precompile` start does the pass again. Tests:
  `runner::tests::a_quit_reaches_a_factory_still_building_the_platform`,
  `crates/cli/tests/precompile_cancel.rs`.
- **Building the board** or **Restoring a snapshot** (`[os] restore`), then **Restoring the
  fast-start snapshot** when there is one. These read the images, which takes well under a
  second; from 8 s on (`startup::SLOW_READ`) the strip adds an amber note on what it may be
  waiting for (`startup::slow_note`). On macOS that is usually the system's prompt asking
  whether emu-xy may access files in a folder or on a volume (images on an external disk, or
  in Desktop, Documents or Downloads, of an app started from Finder): the read waits until the
  user answers, and the prompt can be behind the window.
- **Booting to the fast-start mark** (a run from reset that will write the fast-start file):
  the bar is guest time towards the mark; within `fast_start::SAVE_LEAD_NS` (100 ms guest) of
  it the strip says **Saving the fast-start snapshot** (the save runs inside the slice that
  crosses the mark, so it shows the phase just before it). It goes once the file
  is written, or as soon as an input reaches the guest (the run will not save).

`--single-process` shows the same (the status is the same struct, in one process).

## The window

The window is egui on winit (eframe, the glow renderer;
`crates/frontend/src/gui/`). It has, top to bottom:

- **the toolbar** (`gui::toolbar`, 44 points): the device's name with the list of the devices;
  Pause; the state and the speed; Screenshot; Record video, which reads `Stop recording m:ss` while
  one runs; Restart, with the other ways to start the device under its arrow; Settings. On Linux and
  Windows the menus are at its left end, in the same row. When the window is too narrow it leaves
  out Screenshot, then Record video, then the state (what stopped or starts is said under the
  device too, and a paused one's button reads Resume); never Stop recording. The window is at least 840 × 480 points
  (`window::LEAST`), which shows the rest of it;
- **the menus**: Emulator (pause, real-time pacing, restart, restart into the bootloader,
  reload, back one second, quit or detach, stop the emulator), File (snapshots, also to and
  from a file chosen in a native dialog; recording and replay, also of a chosen file;
  screenshots; video), View (the panel, the display under the face (off, 1x, 1.5x, 2x) and the next one, raw panel,
  swap red and blue, invert, the audio view), Tools (monitors, debugger, key
  editor, step), Help (the keys and hotkeys). Each item names its hotkey and does what the
  hotkey does (`gui::window::UiEvent::Hotkey`, the same code as the key); toggles are checked.
  The menus are one tree (`gui::menu::tree`). On macOS they are the system's menu bar
  (`gui::native_menu`, built with `muda`), after the application menu (About emu-xy, Settings,
  Services, Hide, Hide Others, Show All, Quit emu-xy with Cmd+Q, which is the window's Quit:
  the emulator is stopped or detached first) and before a Window menu (Minimize, Zoom, Full
  Screen, Close, Bring All to Front); the hotkeys are the items' key equivalents, so the menu
  takes Ctrl+S before the window sees it and does the same;
- **the device** on a grey background, the same in both themes, its glass showing the display
  1:1 where the window allows; under it, when turned on, the display enlarged;
- **the message**, when there is one (`gui::strips`): one at a time, the first of these that
  applies: whether to switch to another device, why the device stopped, how far a start is, that the
  storage changed, a newer release. Its buttons are beside its text;
- **the tabs** of the panel, in the middle of a strip: **Monitors** ("The panel"), **Storage**
  ("Storage"), **Debugger** (Ctrl+E, "The debugger") and **Keys** (Ctrl+K, "The key editor"); a
  TX-6 has **Connections** and **Keys**. At its right is the button that shows and hides the panel;
  a click on the open tab hides it too. At its left, while the panel is hidden, are the monitors in
  small (`gui::strips::Bar`): each processor's load (not of a TX-6), the speed and the audio level,
  each a setting ("In the bar while the panel is hidden"). The tabs move to the right for them; in
  a narrow window the audio goes first, then the speed. The toolbar says the speed when the bar
  does not;
- **the panel**, hidden until it is asked for, the window's width and the rest of its height (its
  text at `--ui-scale N`); beside a TX-6 it is at the right, 440 points wide. What is missing for a
  start is always shown;
- **the foot** (26 points): what was just done, for 5 s, with a button that shows the file it is
  about in the Finder or Explorer; where the typing goes; the guest time.

Sizes here are points, the units the window is sized in; the face is drawn in device pixels
("Pixel density", below). The face is vector, re-rasterised when its size changes, and sits at
the top of the column, centred.

**The display in the glass.** The drawing's lit area is 200 × 92.5 units inside the glass's
border (about 4 units), the display's 480:222. The face's scale is fitted to the window,
then brought down to one at which the glass shows the display without filtering
(`ui::snap_k`): 2:1 (960 × 444 device pixels), 1:1 (480 × 222, 2.4 device pixels a drawing
unit, a 2400-pixel face) or 1:2 (240 × 111, each pixel the mean of 2 × 2), the largest the
window reaches; only a face smaller than the 1:2 one is drawn at the scale that fits, filtered.
So a window from 1200 to 2399 device pixels across keeps the face at 1:2, and from 2400 to 4799
at 1:1, centred on the background. The panel's Display table says which ("On the
device", `1:1, 480 x 222`).

**The display under the face** is a setting (`ui::DisplayZoom`): off (the default), 1x
(480 × 222 points), 1.5x (720 × 333) or 2x (960 × 444); Ctrl+Z (or View) cycles off, 1x,
1.5x, 2x; the window remembers the last one set (`settings.txt`, "Settings" below) and
`--display-zoom` sets the start over it. The picture is a texture of the display's own pixels
scaled by the GPU: nearest (pixel replication) at a whole number of device pixels per display
pixel (2, 3 and 4 on a 2x screen), linear otherwise (1.5x on a 1x screen, a fit below 1x), so
it is a little soft there and the panel's "Large display" row says `filtered`.

The layout's rule (`ui::layout`): the panel's least height (`ui::PANEL_MIN_H` = 160 points
times the UI scale) and, when the display under the face is on, its room at 1x (480 × 222, or
222 × 480 for the raw portrait view) with a gap of `ui::DISPLAY_GAP` = 8 points (times the UI
scale) above and below it are reserved first; the face is fitted to the window's width and to
the height left, so a smaller window shrinks the face (down to 0.3 points a drawing unit)
before the display goes below 1x, then snapped as above. A margin of `ui::STAGE_MARGIN` = 26
points is left round them; it comes out of what the panel does not need, so it goes before the
face gets smaller. The display under the face then
takes the zoom set, or the largest lower one of 2x, 1.5x and 1x that fits the window's width
less a gap each side and the height under the face less the gaps, or a fit below 1x
(`view::fit_in`) when not even 1x fits, centred a gap under the face. A click on it does
nothing. The panel takes the rest of the window under them.

**The window's size** (`gui::size`). Ctrl+D (View > Panel) shows the panel and hides it again; so do
a tab, the debugger and the key editor. The window gets higher by the panel (wider, beside a TX-6)
and lower again, its top left corner where it was, and the device stays as it is. The display under
the face does the same. A new window opens with the panel hidden, later as it was left
(`--panel` and `--no-panel` say it for a run).

- **How it comes**: the face 1200 points wide and 437 high (`ui::default_face_w`), at which a 2x
  screen draws the glass 1:1 (a 1x screen 1:2), with the margin round it; the toolbar, the tabs and
  the foot add 110 points (`window::CHROME_H`, times the UI scale): 1252 × 599 points at UI scale 1,
  and 877 high with the panel's `ui::PANEL_H` = 278 points (times the UI scale), which fits a 14-inch
  MacBook's screen. A TX-6 has 840 × 877, 1280 wide with its panel. `--scale S` makes the face
  500 × S points wide for a run.
- **What is kept** is the user's own size, for both states alike: the device's part of the window
  (without the bars, the panel and the display under the face), the panel's height, and a TX-6's
  part for itself (`device_size`, `panel_height`, `tx6_size` in `settings.txt`). So a window made
  larger with the panel hidden is as much larger with it. Only a size the user made counts, once it
  has stood still for half a second or the window closes; not one the program asked for, nor a
  window that fills the screen (the green button, or Ctrl+Cmd+F on macOS). **View > Default window
  size** goes back to how it comes.
- **A higher or lower window, made by hand** with the panel shown: lower, the background the device
  does not need goes first, then the panel gives way to its least height, then the device; higher,
  the device takes what it can use and the panel the rest.
- **A message** under the device has its room from the panel, or without one from the background.
  Where the device would get smaller for it, the window gets higher instead, until it is gone.
- **The screen** has the last word. A window that would go past its end is moved up, and back down
  when it gets lower, unless it was moved in between. Where it cannot get as high as it is to be,
  the panel is lower, which is not kept. Where the system does not say where a window is (Wayland),
  it is not moved.

### Settings

The windows remember what the Settings window, the menus and the hotkeys set (["Settings"](#settings)) in
`settings.txt` beside the key editor's `keymap.txt` (the same directory: `$EMU_XY_CONFIG_DIR`,
else `~/Library/Application Support/emu-xy` on macOS, `%APPDATA%\emu-xy` on Windows,
`$XDG_CONFIG_HOME/emu-xy` or `~/.config/emu-xy` elsewhere; `crate::settings`), as `name = value`
lines. Only what is not the default is written (and `audio_view`, always):

| Name | Values (the default first) |
| --- | --- |
| `theme` | `dark`, `light`, `system` |
| `audio_view` | `waveform`, `spectrum` |
| `display_under` | `off`, `1`, `1.5`, `2` |
| `display_direction` | `landscape`, `panel` |
| `swap_red_blue`, `invert_colours` | `off`, `on` |
| `text_size` | `1` to `4` |
| `sound` | `on`, `off` |
| `audio_delay_ms` | `80`; 0 to 2000 |
| `midi_in` | `all`, `off`, `"port:NAME"` |
| `usb_midi` | `off`, `on` |
| `screenshots_folder`, `videos_folder` | a quoted path; without the line, the usual folders ("Screenshots and video") |
| `real_time`, `fast_start` | `on`, `off` |
| `check_for_updates` | `on`, `off` ("Updates") |
| `settings_page` | `setup`, `display`, `audio`, `keys`, `folders`, `advanced` |
| `panel` | `off`, `on` |
| `bar_load`, `bar_speed`, `bar_audio` | `on`, `off` |
| `device_size`, `tx6_size` | a width and a height in points, as `1252 x 489`; without the line, as it comes ("The window's size") |
| `panel_height` | `278`; 100 to 8000 points |

A missing file or line is the default. A name or a value the window does not know is the default
too, said in the foot and on stderr; the window opens all the same. An older `display_zoom`
line is not read, so such a window starts with the display off. A failed write is said in the
foot. The emulator process a window starts reads the same file under the window's own
options (`--window-settings`, internal), so a restart takes up what changed; one started with
`--listen` goes by its command line alone.

### The look

Dark, or as the setting says: light, or as the computer is (`theme::Theme`; `gui::follow` at the
start of each frame of either window). A colour in the code is a role, such as the panel's text or a
line between rows (`theme::palette`), and the theme in use says what it looks like
(`theme::shade`); the background of the device is the one grey in both. Text on what it stands on
keeps a contrast of at least 4.5 to 1 (`theme::tests`). The controls are the project's own
(`gui::controls`): buttons 28 points high with 6-point corners, menus with 8.

Files dropped on the window: a `.snap` loads as a snapshot (as Ctrl+L, from that file), a `.rec`
replays (as Ctrl+P, from that file); anything else is named in the message and left alone.

### Pixel density

The window is created in points, and egui lays out in points. The face's picture and the layout
are in device pixels: points times the density d, which is the screen's scale factor as winit
reports it for the window (2 on a Retina screen, scaled or not; 1.5 on a Windows screen at
150 %), from 1 to 3, followed as the window moves between screens; `--density N` (1 to 3) fixes it (the face
is then rasterised at N and the GPU scales it to the screen). Mouse positions are taken from
points to device pixels before hit-testing, so a click lands on the same key at any density.
The face is a texture at one texel per device pixel, drawn nearest; the glass's picture is the
display shrunk on the CPU by the area-weighted filter (`view::blit_resized`).

The window paints when something it shows changes: a waker thread waits for what the emulator
publishes and asks for a repaint when the picture, an LED or the emulator's state (paused,
stopped, a message) is new (so the window paints at the display's frame rate, about 60 a second
while the OS animates, and not for a still screen), the shown tab's values are rebuilt ten times a
second while the guest runs, blinking LEDs ask for a repaint every 50 ms, and input repaints as it
comes. A paused guest is published eight times a second and after each command. Textures are
uploaded only when their picture changed: the face when its look does (an LED, a key held, a knob,
the legend, the selection, the size), the glass and the display (when it is under the face) when
the picture does (`gui::face_view`, test `the_column_uploads_only_what_changed`).

### Assets

- **The device drawings** `crates/frontend/assets/op-xy.svg` and `op-1-field.svg` are the
  project's own drawings of the units, embedded with `include_str!`. They are ours to use: no
  photograph, render or font file of a device is in them.
  They have no text: the marks on the keys and the devices' own marks (`XY` and `OP`, `OP–1` and
  `field`) are shapes.
- **Text** is Inter 4.1 (SIL Open Font License 1.1, `crates/frontend/fonts/`): Regular, and
  SemiBold for titles, the open tab and the device's name (`gui::semibold`). In the
  window's egui text (toolbar, menus, panel) egui shapes with the default OpenType features
  only, so the features the panel wants are given the tags of default ones Inter does not have
  (`gui::retag_features`: four bytes of each feature record in the GSUB table, the font
  otherwise the same file): all of the window's text has Inter's tabular figures (`tnum` as
  `rlig`, every digit 1328 of 2048 units, so values do not move), and the values also its
  disambiguated capital I and lower-case l (`ss04` as `rclt`; `gui::VALUES`). The debugger's code
  and memory rows are Source Code Pro Regular 2.038 (Adobe, SIL Open Font License 1.1,
  `crates/frontend/fonts/SourceCodePro-Regular.ttf` with `SourceCodePro-OFL.txt` beside it),
  shipped so the window looks the same on macOS, Windows and Linux: no system font is
  read. Inter stands in for a character it lacks. egui's own fonts are not used (its `default_fonts`
  feature is off). The face's labels are drawn by the face's renderer: rasterised by
  `fontdue` by glyph index (`crates/frontend/src/text.rs`) with sRGB blending. Text in a
  drawing keeps its size, `text-anchor`, `letter-spacing` and italic (a 12° shear);
  weights 500 and 600 are thickened slightly, 300 is drawn as Regular.
- The goldens [`ui/golden/`](ui/golden/) `face-s1.png`, `face-s2.png` and
  `face-op-1-field-s1.png` are the faces as this
  renderer draws it (our drawing; `EMU_XY_BLESS=1 cargo test -p frontend golden` rewrites them).

### The face

`crates/frontend/src/svg.rs` draws the subset of SVG the drawing uses (`rect`, `circle`, `path`
with every command, `text`/`tspan`, `g` with `translate`/`rotate`/`scale`, the speaker grille's
`pattern`, dashes with `pathLength`, opacities; colours as `var(--dw-NAME, #fallback)`: the
fallback is drawn and the name kept, so a theme can override it later). Anything outside the
subset is an error when the drawing loads, never skipped. Shapes are flattened at a tenth of a
pixel and filled by exact-area coverage; only IEEE arithmetic is used, so the goldens are the
same on every platform.

`crates/frontend/src/face.rs` caches the drawing without its keys once per size, and each key,
knob and the volume knob once per look, so a frame is copies (`cargo run --release -p frontend
--example face_time`, M1 Pro: the first frame at a new size 13 to 96 ms for a 1000 to
3000-pixel face, then 0.1 to 0.6 ms). On top of the drawing:

- **LEDs.** LED i is key i. The sound, step and piano keys (those with an LED hole in the
  drawing) light the hole in the LED's colour with a soft glow; the other keys tint their cap
  toward it; an encoder's LED lights a ring round its collar.
- **Held keys** (keyboard, mouse or MIDI) drop their cap a shade and get a white ring.
- **The volume knob's** marker turns from −135° to +135° with control 5. The four encoders turn
  without an end and carry no mark, as on the unit.
- **The display** goes into the drawing's lit area (inside the glass's border, 200 × 92.5
  units): at 2:1, 1:1 or 1:2 as the face is snapped ("The window"), else shrunk to fit with
  each window pixel the area-weighted average of the display pixels it covers. It can be shown
  enlarged under the face as well (Ctrl+Z, above).
- **Help** (Ctrl+H, Help > Keys and hotkeys): each key's cap gets the host key that presses it
  (yellow, from the map in use, so a `--config` shows its own keys), and the help text (the
  hotkeys, what the mouse does, the encoders' keys) opens in a window of its own over the
  enlarged display, movable and closable.

The keys are where the drawing has them; which OP-XY key each drawn key is comes from the
firmware's key-test grid (`face::KEY_IDS`, `face::BOXES`). A click
within 26 drawing units of a key's centre presses it (31 for an encoder's dish), so every cap
and most of its tile is the key.

### The OP-1 Field

The emulator says which unit it runs (`Platform::model`, `runner::Status::model`), and the window
shows that unit's face and uses its keys, also when it changes while the window is open (a
firmware for the other unit was imported, or `--attach` found one). Both drawings have the same
size and the same lit area, so the layout is one. What differs:

- 58 keys with their own indices (`face::OP1F_KEY_IDS`, `keymap::keys`), found by pressing each in
  the OS and by the notes they play. The white keys are long: a cap is a rounded rectangle, and
  the whole of it is the key.
- The keys have no LEDs. The bar at the right of the case is drawn (the drawing's group `level`): 14
  LEDs from the bottom, 10 white and 4 red, each as bright as its level
  ([devices/psoc.md](devices/psoc.md), "The OP-1 Field"). The RGB status LED is not drawn: it is
  on the side by the power button, not visible from above.
- The face is light, so a held key's ring is orange and the key editor's is blue.
- Its keys are saved in a key map of its own ("The key editor").
- It has one core, which the CPU monitor, the Memory monitor and the debugger show as `master`.

### The TX-6

A mixer, and a machine of its own beside the OS board: `frontend::tx6` has what the window needs of
it, over the trait `tx6::unit::Unit`. `tx6::machine::open` makes the unit that runs the firmware,
from the crate `tx6` ([its README](../crates/tx6/README.md)): both processors, on `cpu-bf`'s core
and one of the crate's own, and the parts on their board. `FakeUnit` stands in for it in the tests
and with `--fake-device tx-6`: its lights and its display show its controls.

A process holds one such unit, once. Restart therefore takes its supply away and gives it back;
new settings start a new emulator process, and with `--single-process` they need a new window.

- **The drawing** is the crate `tx6-face`: two drawings of the project's own, one for each finish
  the unit is sold in, drawn at the size the window needs, with the lights, the display and every
  control as they are. Only what changed is drawn anew (`Face::changed`). `gui::unit_view` puts it
  in the window, as tall as its column; the unit is taller than wide, so the panel is beside
  it, not under it.
- **The mouse.** A button goes down and up with the mouse; a right click holds it until the next
  one. A knob follows a drag up or down, all of its way in 200 points, and a double click puts it
  in the middle. A fader's cap follows the pointer. The encoder turns with a drag in any direction
  or the wheel; a click presses it, and a press of a quarter of a second or more holds it. Shift
  makes a drag finer. The power switch and the main adapter change with a click.
- **What it shows.** A control stands where the window has put it at once. What the unit says of
  its controls is taken when the window has moved none for 250 ms (`UnitView::take`).
- **Connections**, the tab in the place of Monitors (`gui::unit_panel`): the output that is heard
  (main, aux or cue), what is at each of the six inputs (nothing, silence, a tone, or a WAV file,
  again and again), what is in the USB-C socket (nothing, a charger or a computer), the battery's
  charge, and the finish, which is the setting `tx6_finish`.
- **A computer in the socket** gets the unit's MIDI: while it is chosen the window has the ports
  `TX-6 (emu)`, unless MIDI input is off in the settings. Windows has no virtual ports, so there is
  none there.
- **It is switched off before it is left.** The firmware writes its settings to its flash when its
  power switch goes to off, and not before. So a quit, a restart and a switch to another device move
  the switch first and run the unit until its display has been dark for 500 ms, 2 s at the most
  (`Tx6Platform::switch_off`), also when it was paused.
- **Its memories** are kept in a folder of their own beside the other units' storage files
  (`tx6::kept`): written when the unit has changed them, at most every two seconds and at the end,
  with the places of the knobs and faders. The folder also says which firmware or flash dump they
  were made from. With another one the unit starts as new, and the old memories go into the folder
  `before` in it (`kept::same_unit`).
- **Restart in update mode** starts the unit with cue held, which is how its bootloader is asked
  for an update.
- **The processor's load** is only shown when more is asked for: the firmware waits in loops and
  never idles, so it is always 100 %.
- **Not there**: snapshots, recordings, fast start, rewind, the debugger, the Storage tab and the
  large display. Their menu items and tabs are not shown (`gui::menu::tree`, `window::Tab::of`),
  and a hotkey for one says so (`menu::applies`). It runs in the window only: `emu-xy run` refuses
  its board file.


### The panel

The Monitors tab: tables side by side, as many as fit (`gui::panel::monitors`), each with a name,
and a column of values for each core where there are two, master left. What most need is shown
first: Processor, Where the time goes, Memory written, Audio, and Watches when there are any. The
button under them ("Show translator, I/O and display") adds the rest (`ui::Section::more`). Digits
are tabular, so values do not move; a value too long for its place is cut with "…" and shown whole
in a tooltip; what does not fit scrolls. Values refresh ten times
a second, histories (30 s, four samples a second) as they come; the graphs slide left about 30
times a second, by the time since their newest sample (`gui::panel::graph_shift`, held at two
samples when sampling stops), the newest value carried to the right edge, less than a pixel a
step. The content is the panel model (`ui::panel_with`: `ui::Section`, `ui::Row`, `ui::Table`),
which `gui::panel` draws.

| Table | Row | What it is, where it comes from |
|---|---|---|
| Processor, per core | Load | the share of guest time the core spent executing rather than idle over the last reading's interval (about 64 ms): cycles executed (`bus::MachineStats::executed`, the machine's count, idle excluded) over the guest time elapsed times the core's clock; the graph is each quarter second's share |
| | Guest, Host, per second | guest instructions per guest second and per host (wall) second (`Cpu::instructions`) |
| | Program counter, Mode | the pc; user or supervisor (IPEND clear but for bit 4, or not; PRM, Events and Interrupts), the highest-priority event in service (IVG15, IVTMR, ...), and idle when the core executed IDLE |
| Where the time goes | each place | the places either core was most often over the last second, as many as the panel's height leaves room for (at least 5, at most 24, fitted each frame to the room the tab has, `gui::window::fit`; blank rows when there are fewer; a place with no samples is not shown, one under one percent shows `<1 %`): one sample per 1 ms slice (1000 samples, "Where samples" below), counted by function when the board file names functions (`[names] functions` and `[os] functions`, merged, then the functions of `[names] elf`, whose names win at a shared address; the nearest named entry at or below the pc, within the function's size when an ELF symbol gives one, else within 64 KiB), shown as `name+0x194`, the offset of the pc sampled most often under it (a table's names carry no sizes, so a large offset may be another, unnamed function; a pc past a sized function's end is counted by address), and by address otherwise (sampled addresses no name covers, each within 128 bytes of the next, are one place, shown as its lowest and highest sampled address: `8d01ba44..8d01bab6`, so a loop in unnamed code is one line); `Idle` for a core in the Idle state; `(woken)` for one executing in a stretch too short to see a pc of. On a steady workload the `Idle` share agrees with one less the load within a few points |
| Memory written, per core | each RAM region | bytes written since reset or restore (in 4 KiB pages), with the region's size, from the cores' written-page statistic (`cpu_bf::interp::Interp::track_writes`: every RAM store the core makes and every range written behind its back, DMA included; on in the window only, not machine state). A fast start counts from its snapshot |
| | Stack pointer | the stack pointer |
| Audio | L, R | the audio meter (`crate::meter`): per channel of what is played, the peak and the RMS in dBFS (`20 log10` against full scale 1.0 for both, so a full-scale sine reads 0 peak and -3.0 RMS), as a bar from -60 to 0 dBFS drawn every frame the window paints (the RMS filled, green, amber once the peak is above -6, red above -1; the peak a line; the held peak an amber one). The needles have ballistics, stepped by the wall clock each frame: the peak rises at once and falls 24 dB a second, the RMS follows with a 30 ms time constant rising and 300 ms falling, the held peak stays 1.5 s and then falls 24 dB a second to the peak; no audio for 100 ms (a paused or stopped guest) reads as silence, so the needles fall to the floor and stop; a red box at the bar's end while the clip indicator is lit (a sample within one 16-bit step of full scale in the last 3 s). The samples are the platform's output as the emulation thread pulls it each slice (the DAC tap's two slots, or the USB Audio stream with `--usb-audio`), at the platform's rate before the resampler, with or without an audio device |
| | trace or spectrum | the trace: the last 512 frames of both channels, from the first rising zero crossing in the newest 1024 frames, -1 to 1, new with each publish. Or (a click on it, or View > Audio spectrum; remembered, "Settings") the spectrum (`crate::spectrum`): the newest 1024 frames through a Hann window and an FFT, 24 bars from 50 Hz to 20 kHz evenly spaced in log frequency (about a third of an octave each), each the largest bin in its band (a band narrower than a bin, below about 200 Hz at 48 kHz, reads the spectrum interpolated at its centre), the channels' power averaged, from -72 to 0 dB against a full-scale sine, coloured as the bars, each with its held peak an amber line; a bar rises at once and falls 48 dB a second, its hold stays 1.5 s and falls 24 dB a second. Faint lines at -24 and -48 dB |
| Watches | each watch | `[monitor] watch` in the board file: entries separated by `;`, each `NAME CORE ADDR [WIDTH]` (`master` or `slave`, hex `0x...` or decimal, 1, 2 or 4 bytes, default 4), for example `watch = "tick master 0x80001234 4; flags slave 0x08000010 1"`; shown live in hex and decimal, with those the debugger's `watch` command adds ("The debugger"), read from the bus's copy of RAM or ROM only (no device register is read). Generic: the repository knows nothing of any firmware's variables |
| Translator, per core | Blocks, Host code | blocks held; host code emitted (`Translator::code_bytes`) |
| | Compiled | blocks compiled in the last second and in all; their compile time only under `EMU_XY_STATS` (the translator times compiles only then) |
| | Found in the code cache, Invalidated | blocks found in the persistent code cache, of those looked up (`not used` when none was: no cache, or the pinned tier ran every block); translations dropped by writes into code |
| I/O | Speed | guest seconds per real second over the last 30 s (now: the toolbar) |
| | GDB, Rewind | who has the cores ("GDB in the window"); the checkpoints kept ("Rewind") |
| | Power, Volume | the PSoC's power mode; control 5 as the window last set it: the knob's travel in percent and, in brackets, the level the guest makes of it (it squares the value: `70% (-6.2 dB)`); the window starts at 70 % ("Default host layout"). A TX-6 has its battery's charge and current instead |
| | Sound, Sound delay, Gaps in the sound, Sound frames lost | `audio::AudioOut::report` (device rate; ring fill plus the device's latency; short callbacks; frames dropped on a full ring), the last two amber once there are any |
| | Sound ahead | the audio queued ahead of the device in ms (`runner::Status::audio_fill_ms`), with `, sets the pace` while the emulation thread paces on it rather than on the wall clock ("The audio cushion") |
| | EMMC written, EMMC cache, Flash written, USB host | the platform's own rows: sectors written or erased since the image was loaded; sectors in the volatile cache and FLUSH_CACHE switches (`devices::rsi`); bytes programmed or erased (`devices::flash::FlashView`); the host's state (`devices::usb::host`), or none without `[usb] host` |
| | MIDI inputs, Inputs applied | MIDI inputs open; inputs applied to the guest |
| Display | Panel, Pictures scanned out, MADCTL | on, off or asleep, the panel's TE pulse count, its MADCTL (`devices::display::Frame`) |
| | On the device | the display in the face's glass: `1:1, 480 x 222` when one display pixel is one device pixel (`2:1`, `1:2` at twice and half), else the scale it is filtered to (`0.38, 183 x 85`) |
| | Large display | `off (Ctrl+Z)`, or the zoom of the enlarged display under the face and its size in points (`1.5x, 720 x 333`); the zoom set when a small window shows a lower one (`1x (2x set), 480 x 222`; a fit below 1x as `0.59x (1.5x set), …`); `filtered` when the zoom is not a whole number of device pixels (1.5x at density 1), so the resize filter draws it rather than pixel replication |

The meter's cost on the emulation thread is one pass over each slice's samples (about 48 frames
at 48 kHz: a peak, a sum of squares, a clip count, the newest 1024 frames into a ring) and a copy
of the ring at a publish; the dB, the ballistics, the holds, the trace's trigger and the
spectrum are the window's. The window paints every frame (at the display's rate) while the
meter shows anything moving above the bars' floor (signal, a falling needle or hold, a band, a
lit clip box) and the Monitors tab is on screen, and not for the meter otherwise, so a silent
guest costs nothing for it; the waker thread wakes it when sound arrives. Its
figures travel in `runner::Published::meter` and are taken, not copied: each publish adds to
them until the window takes them (in two processes the emulator's snapshot is taken with each
message and added to the window's), so a window that reads less often than the thread publishes
loses no peak. A listening emulator drops what it gathered with no window attached when one
attaches. Tests: `meter::tests` (a sine's peak and RMS, clip counting, publishes accumulating,
the hold and the latch, the trigger), `runner::tests` (the engine measures the fake's audio at its
rate), `wire::tests` (round trip), `remote::tests::the_meter_is_taken_and_accumulated`,
`ui::tests::the_audio_meter_is_in_the_panel` (the rows),
`gui::panel::tests::the_level_bar_shows_the_clip_box_red` (the drawn clip box),
`meter::tests` (attack, the steady fall, the RMS time constants, the hold's stay and fall,
silence after a gap, the spectrum's ballistics), `spectrum::tests` (a sine in its band at its
level, silence, the channels' power), `gui::panel::tests` (the spectrum drawn, a click asking
for the other view, the live needles), `settings::tests` (the view saved and read back).

Heap usage is firmware-specific and not shown; a watch on the allocator's own counters is the
generic way to see it.

Where the numbers come from: `metrics::Metrics`, plain data the platform fills on the emulation
thread at every fourth publish (`runner::METRICS_EVERY`, about 15 a second, and each one while
the guest stands still; `Platform::metrics`, `runner::Published::metrics`) from
read-only accessors, and the pc samples the platform takes in each slice. Rates and
histories are computed on the window's thread (`metrics::Monitor`). Nothing changes what the
guest does: no hook is installed (the board stays on `Observers::NONE`), no wall-clock time is
read below `crates/frontend`, nothing is in a snapshot (test
`crates/frontend/tests/monitor_no_effect.rs`: a board read every slice ends in the same machine
state as one never read).

Where samples (`sampling::Sampler`): each slice's sample
is for one guest time, a point spread uniformly over the slice by a fixed pseudo-random
sequence (no wall clock; the same points in every run). A sample at the slice's end would be
aliased with any guest tick at the slice boundaries: the tick fires at the quantum's end, the
machine marks the woken core running, and the run returns before the core has executed, so
the sample would always see the core at its `IDLE` (counted under the named entry below it) and
never the work the tick starts. The machine stops only between quanta, so the slice runs to two
coarse quanta short of the point, then quantum by quantum across it (about three runs a slice
on the OS board after boot, a few hundred in boot's fine-quantum windows), and on to its end; a
run stops only between quanta and the board's loop carries nothing from one run to the next, so
the machine runs the same quanta as in one run (`monitor_no_effect.rs`). The quantum that holds
the point is seen from both ends: in a quantum a core runs once, from its clock, until its
budget or an `IDLE`, so its clock at the start plus the cycles it executed in the quantum tell
whether it was executing at the point. If so, the pc is the one at the end (still executing
there) or at the start (executing then), both in the same stretch as the point; a stretch begun
by the wake at the quantum's start and over before its end shows no pc and counts as
`(woken)`. A core is idle from its `IDLE` until it takes the event that ends the Idle state,
which it does at the start of its next run (PRM, Operating Modes and States, "Idle State";
Program Sequencer), so a core the machine has marked running but that has executed nothing
since its `IDLE` is idle (`cpu_bf::interp::Interp::waiting`). Test:
`crates/frontend/tests/where_idle.rs` (a synthetic program).

The window paints only when something it shows has changed ("Pixel density").

## The debugger

Ctrl+E (or the panel's Debugger tab, or Tools > Debugger) opens the debugger
(`crates/frontend/src/debug.rs` for its commands and machine side, `debugger.rs` for its
sections): the panel's Debugger tab shows (the run state and the speed are in the toolbar, the guest
time in the foot),

- **Debugger**: the state (running, paused, or which core stopped at which breakpoint, with its
  symbol, or at a watchpoint), the breakpoints (core, address, symbol), the watchpoints (core,
  address, length, `r`/`w`/`rw`, the data object it is in), after a watchpoint stop the access
  (read or write, the address and its data object, the width), the instruction that made it
  (`by`), the value (a store's old and new, `?` for the old one where the core holds no RAM
  window there; a load's value) and where the core stands (`now at`, the next instruction, not
  executed), the last command's error or the help, and the command line;
- **Registers**: each core side by side (the selected one marked `*`): R0-R7, P0-P5, SP, FP,
  I0-I3, M0-M3, B0-B3, L0-L3, ASTAT, RETS, SEQSTAT, IPEND, A0 and A1 (40 bits, `xx_xxxxxxxx`)
  and the 64-bit cycle count (`CYCLES2:CYCLES`), and whether the core runs, idles or halted;
- **Code**: the selected core's pc with its symbol and 16 instructions around it (5 before),
  decoded by the repository's own decoder (`cpu_bf::decode`, [decoder.md](decoder.md); lower case, as
  `format_insn` prints them), the pc's line highlighted (`>`), breakpoints marked `*` in red,
  a function's entry as a `name:` line and a branch's or call's target followed by its symbol
  (`<name+0x1c>`). Blackfin instructions are 2, 4 or 8 bytes, so the ones before the pc are
  found by decoding forward: from a named entry in the 64 bytes before the pc when there is
  one, else from the earliest even offset whose decoding lands exactly on the pc with every
  instruction valid; a word that does not decode shows as `.word 0x....`;
- **Call stack**: the selected core's pc, RETS, and up to 16 frames of the frame-pointer chain, each
  return address with its symbol and the frame's FP, and why the chain ended there; a
  best-effort unwind, labelled so: `LINK` pushes RETS then FP and points FP at the saved FP, so a
  frame holds the caller's FP at `[FP]` and the return address at `[FP + 4]` (PRM, Stack
  Operations, "Linkage", p. 8-145, figure 8-10; `debug::unwind`). The chain is read from the
  buses' copies of RAM and ROM at each publish and stops at a saved FP of 0 (the outermost
  frame), one not word-aligned, not in RAM or ROM or not above the frame (the stack grows down),
  a return address of 0 or odd, or 16 frames. A function without a frame of its own (a leaf, code
  built with `-fomit-frame-pointer`, or one stopped before its `LINK`) is not in the chain; RETS
  is shown for it, which holds its caller only until it calls;
- **History** (with `--history N`, or on demand at a stop with `--rewind`, "History" below):
  the last 32 instructions the selected
  core executed, newest first, each with its symbol; `->` marks one after which control went
  elsewhere than the next instruction (a branch taken, a call, a return, an event), to the line
  above it;
- **Memory**: 96 bytes in rows of 16 (the address, the bytes in memory order in groups of four,
  the ASCII), of the core and address chosen with `x`, following a register when one is chosen
  (the stack pointer until then); it ends where the RAM or ROM ends.

**Fitting the panel.** The command line, with the last command's
error or output above it, stays at the tab's foot; the sections above it fit or scroll:

- The Code listing is as long as the tab has room for: 16 lines (5 before the pc) when
  everything fits, down to 6 (2 before) (`gui::window::fit` each frame on the room left,
  `debugger::ASM_MIN`).
- A click on a section's header folds it to the header (the triangle before the title points
  right) or opens it again; on the command line `fold NAME` does the same (NAME a prefix of the
  title: `fold reg`, `fold call`), `fold all` folds every one, `unfold [NAME]` opens one or all.
  `help` opens the Debugger section and goes to the top. Folds last until the window closes.
- What still does not fit scrolls (the wheel over the tab, or its scroll bar); the wheel over
  the panel never reaches the device, over the column it reaches the device.
- Checked by eye with `ui_shot ... --debugger [--fold NAME,..]` (pictures under `target/`).
  Tests `gui::window::tests` (`lists_grow_to_the_room_and_shrink_to_fit`, the fit;
  `the_debugger_folds_and_its_command_line_takes_text`: a header's click folds, typed text goes
  into the line), `ui::tests::the_debugger_folds_and_keeps_the_command_line`,
  `debugger::tests::fold_commands_and_the_footer`.

The symbols are the board file's function tables (`[names] functions`, `[os] functions`) and the
symbols of `[names] elf` (`board::elf`: an ELF file's `.symtab` functions with their sizes and its
data objects), as for the "where" lists, sent to the window once when the debugger first opens;
without them the listing has addresses only. A function with a size ends there: an address past
it has no `name+0x..` (a branch target, the pc), where a table's entry covers up to 64 KiB. A
location (LOC below) may be a function's or a data object's name, with or without the leading `_`
the Blackfin C compiler gives C names (`main` finds `_main`); the memory view names the data
object its start is in. Nothing in it knows any firmware.

**The command line.** Ctrl+E opens the debugger with the command line focused; Ctrl+E again
closes it; with the debugger open and the line not focused Ctrl+E focuses it, and so does a
click in it (a click elsewhere gives the keyboard back). It is an egui text field: the cursor,
selection, copy and paste (Cmd+C, Cmd+V on macOS) work as in any field, at most 96 characters.
While it has the focus every key goes to it and none to the device (keys held on the device
when it takes the focus are released); Escape gives the keyboard back to the device (and does
not quit then), Enter runs the line, Up and Down go through the last 50 lines, Tab selects the
other core. Ctrl hotkeys work as usual. The mouse, the wheel and MIDI still reach the device. Commands (`help` lists them in the panel):

| Command | What |
|---|---|
| `s [CORE] [N]` (`si`, `step`) | pause and run N instructions (default 1, at most 100000) of the core; stops early at a breakpoint |
| `c` (`cont`) | continue: resume from a pause or a breakpoint |
| `p` (`pause`) | pause |
| `b [CORE] LOC` (`break`) | a breakpoint (at most 64 a core) |
| `d [CORE] LOC` (`delete`), `d` | delete one, or every breakpoint |
| `w [CORE] LOC [LEN] [r\|w\|rw]` (`wp`, `watchpoint`) | a data watchpoint on `LEN` bytes from LOC (decimal or `0x` hex; default 4, or the data object's size when LOC is its name), on writes (`w`, the default), reads (`r`) or both (`rw`); at most 16 a core; one per core and address (a new one replaces it) |
| `dw [CORE] LOC`, `dw` | delete the watchpoint at LOC, or every watchpoint |
| `watch NAME [CORE] LOC [WIDTH]`, `unwatch NAME` | add a watch to the panel's Watches section at runtime, beside the board file's `[monitor] watch` (WIDTH 1, 2 or 4 bytes; default 4, or the data object's size when LOC names one of 1, 2 or 4 bytes; the name comes first, so it may be `master`); one of the same name is replaced; `unwatch` removes one by name, the board file's included. They last until the emulator stops (not in a snapshot or the board file). While the debugger is open the panel shows a Watches section under the Debugger one |
| `x [CORE] LOC` or `x [CORE] REG` (`m`, `mem`) | the memory view at LOC, or following REG (`sp`, `p0`, `fp`, ... as `gdb::regs` names them) |
| `core CORE`, `master`, `slave` | select the core (steps, breakpoints, the code listing default to it) |
| `reload` | rebuild the board from its files and boot from reset, as Ctrl+Shift+B ("Reload and reboot") |
| `rewind [SECONDS]` (`rw`, `back`) | back SECONDS of guest time (default 1; Ctrl+Shift+Left), paused there; needs `--rewind` ("Rewind") |
| `rc` (`reverse-continue`) | back to the last stop at a breakpoint or watchpoint before now, paused there; needs `--rewind` ("Rewind") |
| `rs [CORE]` (`rsi`, `reverse-stepi`) | the core back one instruction, paused there; needs `--rewind` ("Rewind") |
| `goto TIME` (`g`) | back to TIME seconds of guest time (`4.25`, `4.25s`), paused at the last slice boundary at or before it, as `rewind` lands; needs `--rewind` ("The Timeline") |
| `fold NAME`, `fold all`, `unfold [NAME]` | fold a section to its header or open it ("Fitting the panel") |

CORE is `master` or `slave` (also `core0`, `core1`, or `CORE:LOC` as one word); LOC is a hex
address (`0x` optional), a function name, or `NAME+0xN`. Ctrl+N steps the selected core one
instruction and Ctrl+Space pauses and resumes, as always, without the command line.
`--break CORE:ADDR` (repeatable; CORE `master`, `slave`, `0` or `1`, ADDR hex) sets breakpoints
from the start: an emulator the window starts (its own process, or `--single-process`) and a
`--listen` emulator arm them before their first slice; a window attached with `--attach` sends
them when it connects. A breakpoint stops the guest (paused, the Debugger section names it, the
code listing switches to that core).

**How it runs.** The commands go through the command channel (`runner::Command::Debug`) and are
applied between slices, as inputs are; the machine side follows the GDB stub's target
([gdb.md](gdb.md), "Breakpoints and resuming"; `crates/gdb`):

- Breakpoints are exact addresses in each core's `TrapSlot::Debug` (`Cpu::set_traps`); no memory
  is patched. A core stops before the instruction at one; the board's run then ends (the quantum
  suspended at that core's turn), the slice ends there and the runner pauses. On a board with
  `[report] only`, whose gate holds the cores' debugger traps, breakpoints are refused.
- A step is `bus::Machine::run_quantum_stepping`: one instruction of the stepped core (none on an
  idle core), the other core taking only the turns the uninterrupted schedule gives it, so it is
  held at the step's guest time (at most a quantum ahead; GDB's `scheduler-locking off`). A
  step never ends inside the ROM window unless a breakpoint is there: the ROM model services the
  call and the step ends after it. Another core may reach one of its breakpoints first, which
  ends the step there.
- A core sitting on a breakpoint (one it stopped at, stepped onto, or that was set at its pc)
  has that address lifted for the one instruction that leaves it, at the next step or resume.
- What the panel shows is read at each publish while the debugger is open, and only then
  (`DebugCommand::View`): the registers, 160 bytes around each pc and the memory view, from the
  buses' copies of RAM and ROM only (`SystemBus::memory`: no device register is read). The
  decoding, the symbols and the layout are the window's.
- With the debugger unused nothing of it runs: no trap is armed, nothing is read. With
  breakpoints set and never hit the guest runs exactly as without them: tests
  `crates/frontend/tests/debugger.rs` (a synthetic machine, interpreter and translator: the same
  machine snapshot and scheduling counters after 100 ms with breakpoints armed on an instruction
  never executed and the view read every slice) and `crates/frontend/tests/debugger_os.rs` (the
  OS board to 200 ms with a breakpoint on each core and the view read every slice, against a
  plain board: the same snapshot, counters and LEDs; needs `$OPXY_IMAGES`).
- Watchpoints are each core's `Cpu::set_watches` (`cpu_api::watch`, `debug::set_watches`):
  after an instruction whose data load or store touched a watched range (any byte of it; not an
  instruction fetch, not an MMR access, not DMA or the ROM model's own accesses) the core stops
  before the next instruction, which it has not executed (`Exit::Breakpoint` at its address, the
  quantum suspended at the core's turn as at a breakpoint), and keeps the first such access: the
  instruction's pc, the address, the width, the value, and for a store the bytes it replaced,
  read through the core's RAM window before the store (no bus access; `?` where there is none).
  The slice ends there and the runner pauses; a resume goes on from the next instruction. A step
  that makes a watched access completes and the step command ends there. A core stopped at a ROM
  entry by a watch goes into the ROM model's service (the model's stop is its own), so that stop
  pauses at the slice's end instead. Why not `Hooks::mem`: a hook observes only and cannot stop
  the core, has no view of the replaced bytes, and `set_hooks` replaces the board's own hooks.
  With no watchpoint set nothing of it runs (one test of a flag per data access and per
  instruction in the interpreter; the translated code is unchanged). While a core has any, its
  translator runs in its interpreter, the same guest, slower: about 12x the host time over the
  first 200 ms of the OS boot (`debugger_os.rs` prints it; boot's wait loops are where the
  translator gains most), so delete them when done.
- A breakpoint or watchpoint stop, resumed, leaves the run the uninterrupted one: the
  board's run returns at the stop with the quantum suspended, before anything of the quantum's
  end (resets, the quantum policy, the marks), which is seen once, when the next run completes
  the quantum ([board.md](board.md), "The debugger's stops"; test `crates/board/tests/os_stops.rs`,
  which fails without it: the policy's window log gains an entry at every stop). Leaving the
  breakpoint is one instruction inside the suspended quantum. A step is not: once a core has
  been stepped the run is no longer the uninterrupted one (a step's quanta skip the board's
  per-quantum policy; and leaving a breakpoint on a call into the ROM model steps through the
  call). Such a run writes no fast-start file (it is not an untouched boot).

Other tests: `debug`'s machine side in `tests/debugger.rs` (a breakpoint stops the core before the
instruction with the quantum suspended, a step executes it with the breakpoint lifted and armed
again, a step of the slave holds the master, a resume stops there the next time round, a deleted
one no longer stops it, steps walk the program's 4- and 2-byte instructions);
`debugger_os.rs` (a breakpoint at a pc the OS's master was seen executing is hit, stepped and
left; watchpoints on both cores never touched leave the OS board's run identical to a plain
one, and one on the 64 bytes below the master's stack pointer is hit and, deleted, no longer
stops it); `tests/debugger.rs` for watchpoints (never touched: the same run on both tiers; a
write watchpoint on the stack slot `LINK` saves RETS in stops after the `LINK` with the old and
new values and again the next round, a read one after the `UNLINK`, a step over a watched store
reports it) and the call stack (the `LINK` frame of the synthetic loop); `runner::tests::debugger_commands_reach_the_platform_between_slices` (the engine's
handling with a mock platform: arming, a refusal, the pause at a hit, steps, continue, the view
only while asked, the names once); `debugger::tests` (the disassembly's start before the pc,
labels and call targets; parsing; the command line takes keys only with the focus; memory rows);
`wire::tests` (every debugger command and the view round trip). `cargo run -p frontend --example
ui_shot -- OUT.png --debugger [--board BOARD.toml --ms N]` draws the window
with the Debugger tab (a made-up view on the fake).

## GDB in the window

`emu-xy-gui --board BOARD.toml --gdb PORT` serves the GDB stub (`crates/gdb`, [gdb.md](gdb.md)) on
127.0.0.1:PORT, and only there (whoever reaches the port can read and write the guest), from the
emulator while the window runs (`crates/frontend/src/gdb_server.rs`). The log says
`GDB server at 127.0.0.1:PORT`; in GDB: `target remote :PORT`. It is the emulator's: in two
processes the emulator process listens (the window process passes the option on and does not),
with `--single-process` the emulation thread, with `--listen` the listening emulator;
`--attach` refuses it (give it to the `--listen`). A port in use fails before the window opens.
PORT 0 takes a free port, which the log names.

- **One owner of the cores.** One client at a time (a second waits until the first has gone).
  While it is attached GDB has the cores: the guest stops when it connects; the debugger's own
  breakpoints and watchpoints (the panel's, `--break`) are put aside, disarmed, and armed again
  when it goes; the window's run control is GDB's: Ctrl+Space or the debugger's `p` while GDB
  continues is an interrupt GDB sees (`T02`, "Program received signal SIGINT"), and the
  debugger's `c`, `s`, `b`, `d`, `w`, `dw`, Ctrl+N and Ctrl+L (snapshot load) are refused with a
  message naming GDB. This is the simpler correct arrangement of the two (one notion of
  stopped and of breakpoints, owned by one side at a time, nothing to reconcile). Everything
  else works as usual: the face and the display draw, keys, knobs and MIDI reach the guest
  (while it runs), audio plays, and the panel shows the state (I/O: `GDB  ADDRESS, it has the
  cores`; Ctrl+E: the registers, code, call stack and memory of the stopped cores, GDB's
  breakpoints and watchpoints in the Debugger section, where a core stopped and why).
- **How it runs.** A continue is the emulation thread's own loop (`runner::Driver`): one
  paced slice at a time with the audio, the inputs, the commands and the publishing as without
  GDB. GDB's breakpoints and watchpoints are the platform's own (`Platform::set_breakpoints` and
  `set_watchpoints` on every core, the debugger's machine side above), so a stop is the
  platform's: the slice ends there, the panel shows it at once, then GDB hears of it
  (`T05thread:N;swbreak:;`, `watch:ADDR;`, ...). A step is `Platform::step_instruction`
  (`scheduler-locking off`, as in [gdb.md](gdb.md)). While GDB holds the guest stopped, the stub
  waits for its next packet a publish interval at a time and in between publishes and takes the
  window's commands (`gdb::Target::idle`). Registers and memory are the machine's
  (`Platform::machine`, `machine_mut`; memory through the bus untraced, as the stub always reads
  it). A core that halts or faults is reported with its signal.
- **Ending.** GDB's `detach` (and `kill`, which here leaves the emulator running: the window is
  still there), a closed connection or a lost one remove GDB's breakpoints and watchpoints, put
  the debugger's back, and the guest runs on. Closing the window while GDB is attached sends GDB
  an interrupt stop (if it was running) and closes the connection.
- **Fast start.** A run GDB has touched writes no fast-start file. A fast-started window begins
  at the snapshot's guest time, so breakpoints in the boot are never reached: use
  `--boot-from-reset` or `--no-fast-start` to debug a boot.
- **A real GDB.** GNU GDB 18.1 with its `bfin` architecture attaches, runs and reverses; what was
  checked, the commands, and what GDB does not do well: [gdb.md](gdb.md), "Running it against a real
  GDB". It gets the register layout it insists on; other clients the stub's full one.
- **Reverse execution** (with `--rewind`, "Rewind" below): `qSupported` offers
  `ReverseContinue+;ReverseStep+`, and GDB's `reverse-continue` (`bc`) and `reverse-stepi`
  (`bs`) are the debugger's `rc` and `rs` on GDB's breakpoints and watchpoints and the thread
  GDB names, with one difference: `bc` to a watchpoint goes back over the access and stands
  before the instruction that made it, as GDB expects ([gdb.md](gdb.md), "Reverse execution"),
  where `rc` stands after it, as the run stopped. GDB's own steps, and its steps off a breakpoint
  before a continue, are in the rewind log. A register or memory write is not: a checkpoint is
  taken after it, so a reverse step that goes back to after the write keeps it, and one that goes
  past it is in the history as it was before the write. The first step after attaching takes a
  checkpoint if there is none. With nothing earlier in the ring the reply is
  `T05thread:N;replaylog:begin;` and the guest stays (GDB: "Reached end of recorded history").
  Without `--rewind` both packets get the empty reply.
- With no `--gdb` nothing of this exists: no socket, nothing polled; the emulation thread's loop
  (`runner::Driver`) keeps the same order of commands, pacing, slices and publishes.

Tests (`crates/frontend/tests/debugger.rs`, on the synthetic machine as a platform):
`gdb_in_the_window_runs_the_guest_through_the_loop` (the stub's in-memory pipe through
`gdb_server::serve` and the real loop: attaching stops the guest and puts the panel's
breakpoint aside, a breakpoint hit through the loop's slices and shown in the published status, a
step, a continue to the next round, the panel's continue and breakpoint refused, a write
watchpoint, a pause while stopped not kept, a pause while continuing an interrupt, at the end the
panel's breakpoint back and the guest running), `quitting_the_window_ends_a_gdb_session`,
`a_gdb_continue_runs_the_guest_as_a_plain_run` (a continue with a breakpoint never hit, paused by
the window: the machine's snapshot and scheduling counters are the plain run's at the same guest
time), `a_gdb_client_connects_over_tcp` (`runner::spawn_with` and a `GdbListener` on port 0: a
TCP client attaches, a breakpoint, `p`, `m`, the published status, `D`, the guest runs on).
Backward, on a guest of two `cpu-bf` cores: `gdb_steps_back_right_after_attaching`,
`gdb_goes_back_over_a_watched_store`, `gdb_steps_back_to_after_its_own_write`,
`gdb_steps_back_off_a_breakpoint_and_misses_no_hit`, `gdb_meets_a_breakpoint_its_steps_passed`; and
`tests/gdb_real.rs`, a real GDB (skipped without one).

## Reload and reboot

For the edit-build-run loop on your own firmware: Ctrl+Shift+B, or `reload` on the debugger's
command line, rebuilds the board and boots it from reset without closing the window
(`runner::Command::Reload`, `runner::Driver::reload`).

- **What is rebuilt.** The board file is read again (with the boot source of `--flash` or
  `--bootloader`, and what `--usb-midi` and `--usb-audio` add to it) and the board built from it
  with every image read from disk (`[images] flash` or `bootloader`,
  `[os] os`, `emmc` or `content`, `[names] elf` and the function tables), then booted from
  reset; `--scenario`'s events are applied again from power-on. Before the build the code
  cache is written (`codecache::save_all`), so blocks of unchanged code are not compiled again.
  The old board is dropped once the new one is built; a build that fails (a missing image, a
  board file that does not parse) leaves the old board running and says why in the panel.
- **What is kept.** The window, the panel, the debugger's breakpoints and watchpoints (armed
  again on the new board), the watches added with `watch`, the debugger's view and its names
  (sent again from the new board), the GDB server and an attached GDB with its breakpoints and
  watchpoints. Without GDB the guest runs from reset at once (a pause or a breakpoint stop is
  ended). With GDB attached and the guest stopped, it stays stopped at reset and GDB's next
  `continue` runs the new boot; GDB's register cache still shows the old state until then
  (`maintenance flush register-cache` re-reads it). Not kept: the guest's state, a recording
  in progress (start a new one), inputs queued.
- **Fast start.** A reload boots from reset, as `--boot-from-reset` does: the fast-start file is
  not restored, and it is written again at the mark if the new boot is untouched; it is keyed on
  the images' hashes ("Fast start"), so new images write a new file and the next window
  started on them restores their own main screen. With `--no-fast-start` neither.
- **Two processes.** The emulator process rebuilds its board in place (it keeps its process,
  its socket to the window, its audio device and its GDB server), rather than being restarted:
  a restart would end a GDB session. A `--listen` emulator does the same for the window
  attached to it.
- **`--watch-images`** (with `--board`; the emulator's option, so not with `--attach`) reloads
  by itself when a file the board file names changes on disk: the board file, the boot source's
  file (`[images] flash` or `bootloader`, or the window's `--flash`/`--bootloader`),
  `[os] os` and `emmc`, `[names] elf` and `rom` (`frontend::reload`; not the content
  directory or the function tables). A helper thread polls their modification times and sizes
  twice a second and reloads once they have stayed the same for one more poll, so a build that
  writes a file in pieces reloads once, on the finished file; while one is missing nothing is
  reloaded; after a reload the list is read again from the board file. The log names the files
  watched and each change. The emulator never writes these files itself.
- With none of this used nothing of it runs: no thread, nothing polled.

Tests: `tests/debugger.rs` `a_reload_boots_from_reset_with_the_breakpoints` (the synthetic
platform through the loop: the breakpoint and watchpoint armed on the new platform, the
breakpoint hit at the first boot's guest time again, a failed build leaving the old platform
running, Ctrl+Shift+B and `reload` parsed), `a_reload_keeps_the_gdb_session` (GDB's breakpoint
on the new boot, hit at the same time); `tests/debugger_os.rs`
`a_reload_is_a_clean_boot_with_the_breakpoints_kept` (the OS board 100 ms, reloaded, 100 ms
more: the same machine snapshot and scheduling counters as a fresh board's at 100 ms, the
breakpoints armed; needs `$OPXY_IMAGES`); `reload::tests` (a change reloads once it has
settled, a missing file waits, the files a board file names); `wire::tests` (`Reload` round
trips).

## Rewind

`--rewind` (with `--board`; the emulator's option, so not with `--attach`) keeps a ring of
checkpoints of the guest for going back in guest time (`crates/frontend/src/rewind.rs`). Off
by default; without it nothing of this exists.

- **The ring.** Before a slice, every `--rewind-every-ms` of guest time (default 500), the
  emulation thread takes a checkpoint of the platform (`Platform::rewind_save`): on the OS
  board `board::os_snap::Checkpoint`, everything a board snapshot holds, in memory, with the RAM
  as 4 KiB pages, a zero page held as none and a page equal to the previous checkpoint's shared
  with it, compared and copied on four threads. After each checkpoint it logs what it does to
  the platform: each slice with its guest-time limit, each input and USB MIDI message it
  applies. At most `--rewind-keep` checkpoints (default 20: ten seconds) and `--rewind-mb` of
  memory (default 1024; the oldest go first) are kept. The I/O table shows
  `Rewind  N checkpoints back to T s, SIZE`.
- **Cost** (M1 Pro, OS board at the main screen, measured with `cargo run --release -p frontend
  --example rewind_cost -- BOARD.toml 4000 --restore FAST-START.snap`): a checkpoint takes about
  14 ms of host time (the first 26 ms), 3.9 % of the guest's host time at the default spacing;
  the first holds 48 MB and each later one 4 to 7 MB of new pages, so ten seconds of history
  hold about 130 MB. A restore takes about 15 ms.
- **`rewind SECONDS`** (Ctrl+Shift+Left: one second): the newest checkpoint at or before the
  target is restored and its log replayed, with the debugger's breakpoints and watchpoints
  lifted, to the last slice boundary at or before the target; the guest pauses there (no
  further back than the oldest checkpoint, which the message then says). The panel shows what
  the guest was then; the audio and MIDI of the replay are dropped. The checkpoints after it
  and the rest of its log go, and recording goes on from there: what is run after a rewind is
  the new history.
- **`rc`** (reverse-continue): the newest checkpoint's log is replayed with the breakpoints
  and watchpoints armed, every stop before now noted (the replay goes on through them: a stop
  changes nothing the guest does, "The debugger" above), and replayed again to the last of
  them; the guest pauses there as at a breakpoint (the Debugger section shows it, a continue
  leaves it). The stops are looked for over the last 8 slices of a log first, then the last
  128, then all of it, the replay to there running with nothing armed. With none in that log
  the checkpoint before is searched, and so on; with none in the ring the guest is put back
  where it was and the message says so. A breakpoint set after the stretch ran is found as well
  as one that was armed in it.
- **Why it is exact.** The guest is deterministic ([CONTRIBUTING.md](../CONTRIBUTING.md)): restored to a checkpoint,
  the same slices to the same limits with the same inputs between them reach the same states
  (tests below compare the board's state hash). A slice ends at the first quantum end at or
  after its limit, so a slice that a stop cut short and the one that resumed it end where a
  replay of the first, run through, and the second do.
- **Steps** (the debugger's and GDB's) are in the log, and replay as the same steps from the end
  of a slice or a checkpoint. From a breakpoint's stop, inside a slice, a step that stays in the
  stopped quantum is the slice's own instruction and needs no entry. The slice after the
  window's own steps starts a new checkpoint.
- **What the log cannot replay** closes it, and the next slice or step starts a new checkpoint: a
  step from a stop that went beyond the stopped quantum, a snapshot load (Ctrl+L), a replayed recording (Ctrl+P), GDB
  writing registers or memory, an input or USB MIDI while a core stands at a stop (inside the
  quantum, where a replay running through the stop would apply it at the slice's end), and
  leaving a breakpoint that took more than the stopped quantum. A checkpoint may be taken at a
  stop: the quantum the stop suspended is part of it (`bus::Machine::suspension`). A reload
  empties the ring.
- **`rs [CORE]`** (reverse-stepi; GDB's `bs`): the core back one instruction, to where it was
  about to execute its last one, as a breakpoint on that instruction stops; the other core where
  the schedule has it then. Where the core is is its clock (`Machine::core_cycles`), which a
  replay repeats; its instruction count does not do for this, as the translator's count of the
  same run differs from replay to replay (the wait loops it skipped add to it). Each checkpoint
  holds the cores' clocks. The log is replayed (nothing armed) to the op that brings the core's
  clock to now, and that op goes on quantum by quantum, as it ran, to the last quantum in which
  the core executed something before now (in an earlier op or checkpoint if it slept through
  this one); only inside that quantum the core is stepped (`Platform::step_instruction`).
  (Stepping over quantum ends would miss what the board does there, its resets and its quantum
  policy, and could leave the run's path.) Before it lands after the newest checkpoint, one step of
  the core from there must come back to where it stands now (its registers, its clock); where a replay does not repeat the
  run the reverse step is refused with that reason rather than landing elsewhere (GDB then says
  "Reached end of recorded history"). The log goes on from there. Back over a wake from
  `IDLE` the core stands before the `IDLE`, its last instruction. On the OS board a reverse step
  takes 0.7 to 4 s in a release build with checkpoints every 500 ms (longest early in the boot).
- **Exact on the untimed tiers only.** `[cpu] tier = "timed"` does not repeat a run after a
  restore: what its translator learns of the code is not in a checkpoint, so the blocks' prices
  and with them the schedule differ ([timing_model.md](timing_model.md), "Known limits of the
  exact timing"). A rewind there lands near the place, not at it, and a reverse step or `rc` can
  miss its target; the window says so at the start. Use `tier = "translator"` (or `interp`) to
  run backward. On the factory OS board the untimed translator does not repeat the slave's
  start-up either (about 0.6 s into the boot, where the master and the slave first talk over the
  bridge): a rewind to there lands a few cycles away, and reverse steps there are refused.
- **Refused** while recording (Ctrl+R: the recording's times would run backward) and, from the
  panel, while GDB has the cores (GDB's own `bc`/`bs` are under "GDB in the window").
- **The Timeline**: with the debugger open, a Timeline section under the Debugger one
  (and Watches) shows the ring against guest time: a strip from the oldest checkpoint to now,
  each checkpoint a grey tick, each breakpoint or watchpoint stop met since the oldest a red
  one, now a white line; under it the oldest checkpoint's time, the stops and checkpoints
  counted and now (`Status::timeline`, `rewind::Timeline`, sent over the wire with the
  status). A click on the strip goes back there (`DebugCommand::Goto`): within 5 points of a
  stop, to that stop (the replay arms the breakpoints and watchpoints from the first of the
  stopped slices before it and lands where the position is the stop's, paused there as at a
  breakpoint, as `rc` lands; if its breakpoint or watchpoint was deleted since and the replay
  does not meet it, to its time instead); elsewhere to that time, as `rewind` lands (`goto
  TIME` on the command line). Nothing at or after now: the ring holds the past only. The
  stops after a landing go from the strip with the rest of that history; at most the newest
  1024 are kept.
  Tests: `tests/debugger.rs` `the_timeline_shows_the_ring_and_a_click_goes_back` (the
  synthetic platform: the checkpoints and the four stops published; a click on the second
  stop lands in its state at the breakpoint and the later stops go; on from there the third
  where it was; `goto` a time before the first lands at the boundary before it; the future
  refused; none without `--rewind`), `ui::tests::the_timeline_places_the_ring_and_its_stops`,
  `gui::panel::tests::the_timeline_draws_its_stops_and_now`
  (the colours at a stop's, a checkpoint's and now's columns, a click's fraction),
  `rewind_commands_and_the_hotkey_parse` (`goto`), `wire::tests`.
- **Restored state.** The memory monitor's written pages count from the restore (the core's
  statistic starts afresh), the "where" samples start again, and the translator compiles the
  blocks again (from the code cache when it holds them). The run counts as touched: no
  fast-start file is written after a rewind.

Tests: `crates/frontend/tests/debugger.rs` (the synthetic platform through the engine:
`a_rewind_replays_to_the_same_state`, the machine snapshot at every slice boundary compared
after a rewind and on the run from there, the oldest point, `--rewind` off;
`reverse_continue_goes_back_to_the_last_hit`, hits two and three back with their states, the
later hits met again where they were, a breakpoint never armed in the run found, the state
then the plain run's, nothing to find; `a_step_starts_a_new_checkpoint_at_the_stop`;
`rewind_commands_and_the_hotkey_parse`), `crates/frontend/tests/rewind_os.rs` (the OS board from
reset with key presses: back to 200 ms in the same state and on to the same end state;
reverse-continue four hits back on a breakpoint set after the run, and from there with it
deleted the same end state; checkpoints every 50 ms leave the run as a plain board's; needs
`$OPXY_IMAGES`), `crates/board/tests/os_stops.rs` (stops and resumes leave the OS board's run,
its quantum ends and policy windows as without them; a checkpoint taken at a stop, restored,
runs on the same), `wire::tests` (the commands and the status round trip).

## History

`--history N` (with `--board`; the emulator's option) keeps the last N instructions each core
executed (`crates/frontend/src/history.rs`), which the debugger shows in its History
section ("The debugger"): how the core got where it stopped.

- **The mechanism**: the interpreter's own `insn` hook (`cpu_api::Hooks::insn`, called with each
  instruction's address before it executes, after the breakpoint check), set alone
  (`cpu_bf::interp::Interp::set_insn_hook`) so the board's hooks stay, into a ring per core.
  While it is set a translating core runs in its interpreter's step loop, which is the same
  run (`cpu-bf`'s `translate_parity.rs`): every executed pc, exactly. A record of the
  translator's block entries would cost less but is not exact (chained blocks never return to
  the dispatcher; a block can end early), so the history does not use it. Trips of a wait loop the
  interpreter accounts at once ([wait-loops.md](wait-loops.md)) are not each in the ring.
- **Cost**: the interpreter's speed. Measured on an M1 Pro with another job running: 9.3 times
  the host time over the first 150 ms of the boot (`crates/frontend/tests/history_os.rs`
  prints it), 25.9 times at the main screen (`rewind_cost ... --secs 2 --history 1024`). Use it
  to look at a stretch, not to run the OS.
- **Off** (the default) nothing of it exists: no hook, and the translator takes the
  interpreter's loop exactly as often as a plain board's (the same test checks the counts).
- Not state: a rewind clears the rings and its replay fills them again.

Test: `crates/frontend/tests/history_os.rs` (the OS board from reset to 150 ms: with the history
off and on the same state as a plain board; off, the translator's runs as the plain board's;
on, every run in the interpreter; after each of five steps the stepped instruction is the
newest entry; the view carries 32; needs `$OPXY_IMAGES`), `history::tests` (the ring),
`wire::tests` (the view with its history).

### The history on demand

With `--rewind` on and `--history` off, the History section is filled at a stop instead, at no
cost while the guest runs (`Engine::history_here` in `crates/frontend/src/rewind.rs`):

- **When.** At a publish while the debugger is open (its view asked for) and the guest is
  paused: at a breakpoint or watchpoint stop, a pause, where a rewind or `rc` landed. Once per
  position (`Platform::rewind_position`); not while GDB is attached. The foot
  says what it found after what the stop said: `history: 32 + 32 instructions, replayed from
  the checkpoint at T s (the hook from T' s) in N ms`.
- **How.** A checkpoint of the guest as it stands is taken first. The newest checkpoint of the
  ring is restored and its log replayed to the position now: the log's last 2 ops (slices and
  inputs) with the interpreter's `insn` hook on each core into a ring of 32 pcs a core
  (`Platform::history_start`, `history_hooks`), the ops before them as a plain replay on the
  translator. At a breakpoint or watchpoint stop the replay arms the debugger's breakpoints and
  watchpoints from the first of the stopped slices at the log's end and stops at the stop with
  the same position (it goes through others, as `rc`'s replays do). While a core's ring is not
  full the replay is done again with the hook on for the last 16 ops, then 128.
- **Exact.** The replay must reach the identical state: the same position and
  `Platform::rewind_same` (on the OS board `board::os_snap::Checkpoint::same_as`: the board's
  state, the suspended quantum, every RAM page, and whether the next run leaves a breakpoint)
  against the checkpoint taken first; otherwise no history is shown and the message says the
  replay did not reach this state. Then that checkpoint is put back, so the guest goes on from
  exactly where it stopped either way.
- **Steps.** After a capture, the debugger's steps run with the hooks on, so the History
  section goes on through them. Running on drops it.
- **Where none is shown.** A step, a snapshot load, a replayed recording or a leave from a
  breakpoint that ran past its quantum cut the log (see "Rewind"); at a stop after one, before
  the next slice opens a new checkpoint, the message says `history: none here`. A stop shortly
  after a checkpoint taken at such a cut has the instructions since the checkpoint only (fewer
  than 32). A core that executed fewer in the last 128 ops shows what it did.
- **Cost** (`cargo run --release -p frontend --example rewind_cost -- BOARD.toml 4000 --restore
  FAST-START.snap --secs 1 --demand 10`; M1 Pro with another job running, the OS board at the
  main screen, default ring): 0.25 to 0.85 s a stop, median 0.47 s. It is about the guest time
  since the newest checkpoint replayed at the plain run's speed, plus about 0.25 s (two
  restores, two checkpoints, the translator compiling again after the restore, the last 2 ms
  in the interpreter); `--rewind-every-ms` lower makes it shorter. During the boot
  (`history_demand_os.rs`, checkpoints every 50 ms) 0.04 to 0.3 s.
- Side effects outside the guest are those of a rewind ("Rewind", "Restored state"): the run
  counts as touched (no fast-start file), the "where" samples and the written-pages count start
  again.

Test: `crates/frontend/tests/history_demand_os.rs` (the OS board from reset, one engine with
`--rewind` and one with `--history 1024` as the reference, the same run: at a pause at 190 ms
and at breakpoint stops after it, the on-demand History of both cores equals the newest
entries of the reference's, 32 each once the log runs back far enough; the board's state
hash the same before and after each capture; three steps on, still equal; after a step's cut,
none; needs `$OPXY_IMAGES`), `crates/board/tests/os_stops.rs` (`Checkpoint::same_as`: yes as
taken, no after running on, yes after the restore).

## Speed

The emulation has its own thread; the window never waits for it. The toolbar
shows the measured speed as a fraction of real time (over the last second; green from 0.97×,
amber below), the I/O table its 30 s history and the foot the guest time. Inputs apply at the next slice
boundary (1 ms of guest time). A key that plays the unit is sent as the window's event loop gets
it, and MIDI in from the thread it arrives on. (The event loop stands while the window paints
and waits for the display's refresh, so a key can come up to a refresh late while something
moves every frame, as the meter does; MIDI does not. A hotkey,
and a key for the panel or typed after one the window has not yet dealt with, is handled at the
window's next frame, so the order of the keys holds.)

On an Apple M1 Pro the OS board runs at about real time, with little margin.

Ctrl+T (`--unthrottled`) turns real-time pacing off, so a machine faster than real time runs
ahead (and the audio ring overflows; the drops are counted).

### The audio cushion

The emulation steps the board in 1 ms slices, and on the factory OS board with a warm code cache
15 to 20 % of them take longer than 1 ms of wall time even though the average is 1.3 to 1.9x
real time (bursts leave the guest up to 74 ms behind while keys are pressed; measured on an
M1 Max). Paced on the wall clock alone, every such burst was an audible gap. So while
audio flows the emulation thread paces on the audio ring instead (`pacing::Cushion`,
`runner::run`):

- It keeps a **lead** of audio queued, `--audio-lead-ms` (default 80), plus one request of the
  audio callback (the device's period, typically 512 frames, 10.7 ms at 48 kHz). It runs slices
  while the ring holds less and sleeps 1 ms at a time while it holds that much or more. The fill
  is the measure, not the wall clock, because the device's clock and the host's drift apart;
  a wall-clock lead would slowly over- or under-fill. A burst up to the lead costs no sound;
  the emulator then catches up flat out until the cushion is full again.
- The **callback** (`Ring::play`) plays silence until the ring first holds the lead plus its
  request (the prefill), and after an underrun until it holds half the lead plus its request
  (the low-water mark), so a stall longer than the cushion is one gap, not a stutter. Silence
  while it waits is not an underrun; the panel's Audio section counts the gaps (`underruns`) and the
  frames a full ring refused (`overrun frames`).
- **No debt**: pacing on the fill keeps no time reference, so a machine slower than real time
  for a while does not sprint afterwards, and the fill it builds is capped at the lead plus one
  request plus a slice, far below the ring (250 ms, or twice the lead plus 100 ms).
- **When the wall clock paces instead**: without an audio device
  (`--no-audio`, or none found); before the guest makes audio (rate 0 during the boot) and
  20 ms of guest time after it stops; when the callback has taken nothing for 250 ms with the
  cushion full (the device stopped); and with `--audio-lead-ms 0`, which also makes the callback
  play whatever the ring holds and count every short read. The wall pacer is rebased
  at every check right after a slice that made audio, so the hand-over either way neither jumps
  nor sprints: from the wall clock to the fill the emulator runs ahead once by the cushion (the
  prefill, played as silence), and back it continues at real time from the last audio.
- **The boot catches up**: the wall pacer drops a lag of more than 100 ms, but in the first 10 s of
  guest time it keeps one of up to 1 s (`pacing::CatchUp`). A boot has short stretches that cost
  more than real time, and then runs faster than real time until it has caught up. Once audio
  flows, the fill paces and what is left of the lag is dropped.
- The panel's Audio section shows the ring's fill and `paced` while the fill paces (`cushion`)
  and the underruns; `runner::Status` carries them (`audio_fill_ms`, `audio_paced`,
  `audio_underruns`). The window's title names only the program, the platform and the board
  file (`ui::title`), and is set only when that changes.

**Latency.** The cushion is key-to-sound delay: a key reaches the guest at the next slice
boundary, and its sound comes out after the audio queued ahead of it, the lead plus between
zero and one callback period (the ring tops up right after each callback), plus the device's
own output latency. With the default 80 ms at 48 kHz and 512-frame callbacks that is about
80 to 91 ms plus the device's (`latency` in the panel's Audio section is the ring's fill plus the
device's reported latency). `--audio-lead-ms 0` gives the smallest delay (the ring's fill, near zero
when the machine keeps up) at the price of a gap at every burst; a lead below the bursts the
machine has (`stall_probe`, below) gives gaps at those.

### Measuring it: `stall_probe`

```bash
EMU_XY_CODE_CACHE=target/code-cache cargo run --release -p frontend --example stall_probe -- BOARD.toml
EMU_XY_CODE_CACHE=target/code-cache cargo run --release -p frontend --example stall_probe -- BOARD.toml --paced --lead-ms 80
```

It boots the board from reset and applies a fixed input timeline at exact guest times (an input
script from power-on): boot to 6 s, idle at the main screen to 10 s, PLAY to 16 s, a four-note
chord held to 22 s, a different key every 250 ms to 30 s, the encoders turned to 36 s. Without
`--paced` it steps the window's engine flat out and prints per stretch the speed, the slices over
1, 5 and 20 ms, the longest, and the worst backlog (how far behind real time a paced run would
fall, with catch-up). With `--paced` it runs the window's emulation thread itself
(`runner::spawn`) with a consumer thread in place of the audio device, reading `--period` frames
(default 512) every period of real time at `--rate` Hz (default 48000) through the gate, and
prints per stretch the speed, the underruns, the lowest fill a read saw, how much of it was
paced on the fill, and the slice times as above; `--lead-ms` (default 80) is the cushion,
`--unthrottled` runs without pacing (for comparing host cycles with `tools/cycles.py`). It
prints the load average at the start and the end: the stalls it measures are partly the
host's, so compare runs on a quiet machine. Run it once first to warm the code cache.

## Keys

Hotkeys (each also a menu item that names it, "The window"): Ctrl+H help and key legend, Ctrl+K
the key editor ("The key editor"), Ctrl+D the panel on/off, Ctrl+Space pause, Ctrl+T pacing on/off, Ctrl+O the enlarged display landscape/raw
panel, Ctrl+Z the display under the face (off, 1x, 1.5x, 2x), Ctrl+B swap red and blue, Ctrl+I invert, Ctrl+S / Ctrl+L
save / load the machine snapshot, Ctrl+R start/stop recording the inputs, Ctrl+P replay the
recording, Ctrl+Shift+R restart (boot the machine again; an emulator process that ended is
started again, attached: attached again; "Restart and the bootloader"), Ctrl+Shift+U restart into
the bootloader, Ctrl+G screenshot of the display (Ctrl+Shift+G of the whole window), Ctrl+V start /
stop a video of the display with its sound ("Screenshots and video"); Ctrl+E the debugger (and its
command line; Escape gives the keys back to the device), Ctrl+N step the debugger's core one
instruction ("The debugger"); Ctrl+Shift+Left back one second of guest time (`--rewind`,
"Rewind"); Ctrl+Shift+B reload: rebuild the board from its board file and images and boot from
reset ("Reload and reboot"); Ctrl+Q quit (attached: detach, leaving the emulator running),
Ctrl+Shift+Q attached: stop the emulator and quit. Closing the window quits as Ctrl+Q does.
**Escape does not quit**: it is a key like any other, the map's (unmapped by
default), the key editor's cancel and the debugger's command line's way out
(`ui::route_key`, test `ui::tests::escape_is_a_key_and_only_ctrl_q_quits`). The hotkeys are
Control (not Command on macOS).

The window reads the keys from winit's own events (the key's place on the keyboard, whatever
the layout), not egui's, which fold the keypad into the digit row and have no Shift key alone
(`crates/frontend/src/hostkeys.rs`: winit's key codes to the map's names, `Key1`, `NumPad1`,
`LeftShift`, ..., as the key map files have them). egui gets no key unless the debugger's
command line has the keyboard, so Tab, Space and Enter never move its focus or press its
buttons. A key held while the window loses the keyboard is released then. Auto-repeat reaches
only the command line.

Mouse (on the column; the panel, the menus and the help take their own clicks and wheel): a
click on a key's button presses it until the button is released (wherever the pointer
is then). On a knob, a drag turns the encoder (up or right turns up, one step per 10 drawing
units, 9 points on a 900-point face, and nothing is pressed); a click without a drag presses the encoder briefly (released
80 ms later, so the press is not lost in one input slice); holding still for 0.3 s presses it
until release. The wheel (or a two-finger scroll) over a knob turns that encoder, over the volume knob nudges it (512 per wheel unit), and anywhere else
turns the map's `wheel` encoder (1 by default). A drag on the volume knob sets the volume
(control 5, 0–0x7fff, the whole range over 270 drawing units); like a MIDI CC, nothing is
sent until it moves away from full.

Every other key goes to the machine through the map (`crates/frontend/src/keymap.rs`;
`emu-xy-gui --dump-config` prints it, `--config PATH` applies `name = value` lines over it).

### What the guest understands

The PSoC link carries a 72-bit key bitmap (message `0x42`) and `{index, value}` entries (`0x45`).
What each is comes from the OS (`// observed:` in `keymap.rs`):

| Key id | Key | Evidence |
|---|---|---|
| 0x00–0x05 | HELP, TEMPO, SYNTH, DRUM, TAPE, MIXER | OS key-id enum, key-name table 0x88a25584 |
| 0x06–0x09 | track 1–4 (T1–T4: the track's engine, envelope, filter and LFO pages, observed) | same |
| 0x0a–0x0d | encoder 1–4 click | same |
| 0x0e–0x15 | sound 1–8 | same |
| 0x16–0x19 | SEQ, MIC, USB, BAR | same |
| 0x1a–0x31 | notes F3–E5 (C4 = 0x21) | same; the note test `key − 0x1a < 0x18` (at 0x8d5b698c) |
| 0x32–0x37 | REC, PLAY, STOP, LEFT, RIGHT, SHIFT | same |
| 0x38–0x47 | step 1–16 | same |

| `0x45` index | Use in `psoc_poll` (8d5b0884) | Front end |
|---|---|---|
| 0–4 | the path at 0x8d5b09a2 into `key_handler.cpp`; 1–4 the four encoders, signed delta; how 0 is told apart (0x8d5b0902) is not decoded | encoders 1–4 |
| 5 | the volume: squared (Q15, 0x8d5b0994) into 0x84036694, sent to the slave as `0xab` type 5; 0 is silence, 0x3000 about −20 dB, no event full (observed, `cli/tests/os_controls.rs`) | control 5 |
| 6, 7 | pitch bend: 6 down, 7 up; the larger of the pair less a calibration (at 0x8d5b031e, range 0x52d) goes to the sequencer (from 0x8d5b0916 to the routine at 0x8d595818); 0x1000 bends C4 262 Hz to 235 / 295 Hz (observed) | controls 6, 7 |
| 8–13 | `key_value_event(index − 8, value)` (0x8d5b0988 → 0x8c0b6f74): 8–10 a signed 10-bit value scaled by −64, −64, +64 (saturating) into 0x0802e1b0..b4, sent to the slave as `0xab` type 4 (a 3-axis sensor, unidentified); 11–13 ignored. No audible effect on a held note or the playing factory project (observed) | controls 8–13 |

Which physical controls 5–13 are is not evidenced beyond what the OS does with them (above). They
take absolute values, which `psoc_poll` sign-extends to `i16` (8d5b08f2). The window starts each at
a rest value and keeps it in a range (`keymap::control_spec`): 5 rests at 0x7fff, range 0–0x7fff
(the square is signed Q15, so 0x8000 and up would be negative and rise back from full); 6 and 7
rest at 0 (assumed no bend), range 0–0x7fff; 8–10 rest at 0, range −511..511 (the ±64 scaling
saturates beyond);
11–13 rest at 0 over the whole `i16` range. Until a control is moved the guest gets no event for
it, which leaves the OS's own default (volume full, no bend), except the volume, which the window
sends at the fast start's mark ("Default host layout").

### Default host layout

The built-in map (`keymap::DEFAULT_KEYS`; `emu-xy-gui --dump-config` prints it). On a US keyboard, each key with what it plays under it:

```text
 Esc   F1   F2   F3   F4    F5   F6   F7   F8    F9  F10  F11  F12
  -    M1   M2   M3   M4    st1  st2  st3  st4   st5  st6  st7  st8

  `    1    2    3    4    5    6    7    8    9    0    -    =    Bksp
 HELP  S1   S2   S3   S4   S5   S6   S7   S8   SEQ  MIC  C#5  D#5  STOP

 Tab     Q    W    E    R    T    Y    U    I    O    P    [    ]    \
 TMPO    st9  st10 st11 st12 st13 st14 st15 st16 B4   C5   D5   E5   MIX

 Caps     A    S    D    F    G    H    J    K    L    ;    '    Enter
  -       SYN  F#3  G#3  A#3  DRUM C#4  D#4  TAPE F#4  G#4  A#4  REC

 Shift      Z    X    C    V    B    N    M    ,    .    /    Shift
 SHIFT      F3   G3   A3   B3   C4   D4   E4   F4   G4   A4   SHIFT

 Space PLAY, Left/Right < >, Up/Down PageUp/PageDown Home/End Insert/Delete encoders 1-4,
 keypad 1-4 encoder clicks E1-E4, keypad 5 USB, keypad 6 BAR, Escape nothing
```

The piano alone (the white keys on one row, the black keys on the row above, each between the
two white keys it sits between on a piano):

```text
 F3-A#4:     S   D   F       H   J       L   ;   '          B4-E5:       -   =
           Z   X   C   V   B   N   M   ,   .   /                     O   P   [   ]
           F3  G3  A3  B3  C4  D4  E4  F4  G4  A4                    B4  C5  D5  E5
```

Why this layout. The digits 1–8 are the eight tracks (the sound keys `0x0e`–`0x15`, S1–S8) and
F1–F4 are M1–M4 (`0x06`–`0x09`, the drawing's `key-m1`..`m4`; the OS's names T1–T4), so the digit
row is not free for black keys.
24 notes need 14 white keys, more than any letter row has (the top row 12 letters, the home
row 11, the bottom 10), so one stretch cannot hold them; the longest stretch is a white row
with its black keys on the row above, and the bottom row with the home row gives 18 notes,
F3 to A#4, without a gap (the home row's A, G and K stand over no black key: E–F and B–C have
none). The other 6, B4–E5, continue one row up at the right, piano-shaped again: white keys
O P [ ], black keys - = over them (0, over the B–C gap, is not a note). The alternative, white
keys on the home row and black keys on the top row (the layout some DAWs use), gives at most 19
in a row (A to ', F3–B4) but leaves C5–E5 with nowhere piano-shaped to go and takes the top row
the steps need. Test: `keymap::tests::the_piano_is_continuous_and_shaped_like_a_piano` (the
rows and positions of a US keyboard, staggered, checked for every note).

The rest, grouped:

| Host | OP-XY | Why there |
|---|---|---|
| `1`–`8` | the tracks S1–S8 | the digits as the track numbers |
| F1–F4 | M1–M4 (the OS's T1–T4) | the function row's first four |
| F5–F12 | steps 1–8 | the function row after M1–M4 |
| `Q W E R T Y U I` | steps 9–16 | eight letters in a row, left of the upper piano |
| `` ` ``, Tab | HELP (the drawing's `project`), TMPO (`tempo`) | the keyboard's top left, as on the device |
| `A G K`, `\` | SYN (`instrument`), DRUM (`aux`), TAPE (`arrange`), MIX | the home row's three gaps in the piano, and the key at the top row's end |
| `9 0` | SEQ (`players`), MIC (`sample`) | after the tracks' digits (SEQ follows S8 on the device) |
| Enter, Space, Backspace | REC, PLAY, STOP | the large keys |
| Left, Right, both Shifts | `<`, `>`, SHIFT | the matching host keys |
| keypad 1–4, 5, 6 | E1–E4 (the encoder clicks), USB (`com`), BAR | what is left; the encoder clicks are also the knobs' clicks with the mouse |
| Up/Down, PageUp/PageDown, Home/End, Insert/Delete | encoders 1–4, ±1 per press | the navigation block, one pair per encoder |
| mouse wheel | encoder 1 (over a knob: that encoder) | scrolling turns a knob |
| mouse click | the key, knob or volume under the pointer | direct |
| Escape | nothing | free for the key editor's cancel and the debugger's command line |
| MIDI notes 53–76 | F3–E5 (60 = C4); other notes are dropped | the OP-XY's own two octaves |
| MIDI CC 70–78 | controls 5–13 (0–127 scaled over each control's range) | one CC per control |

On the OP-1 Field the same computer keys do the same things where it has them: the piano, `1`–`8`
(its keys 1–8), F1–F4 (tape tracks 1–4), HELP, TMPO, SYN, DRUM, TAPE, MIX, SEQ, MIC, the transport,
`<`, `>`, SHIFT, the encoders and their clicks, and COM on keypad 5. F5, F6 and F7 are lift, drop
and split. F8–F12, `Q`–`I` and keypad 6 do nothing. MIDI notes 53–76 are its two octaves as well:
the notes its OS sends for the keys at octave 0 (observed on USB MIDI; the first factory synth
starts one octave down). Test: `keymap::tests::the_op1_fields_keys`.

The TX-6 has a table of its own (`keymap::keys`):

| Computer | TX-6 |
| --- | --- |
| `1`–`6` | the tracks' buttons |
| `Q W E R T Y`, `A S D F G H` | faders 1–6 up, and down; a held key goes on |
| Left, Down; Right, Up | the encoder, a step back or on; a held key goes on |
| Enter | press the encoder |
| `,` `.` | FX I, FX II |
| Space | SHIFT |
| `Z`, `X` | aux, cue |
| `M`, `P` | the main adapter in or out, the power switch |
| MIDI CC 70–75, 76–93 | the faders; the knobs, a row at a time from the top |

It has no note keys. Test: `keymap::tests::the_tx6_has_its_own_keys_controls_and_ccs`.

A laptop keyboard without a keypad has no key for the encoder clicks, USB and BAR by default
(the mouse has them; the key editor binds any free key to them). Every key id has exactly one
host key except SHIFT, on both Shift keys (test `default_table_covers_every_key_once`, which also
checks the tracks, M1–M4 and the steps). No host keys drive controls 5–13 by default;
`knob.KEY = INDEX:STEP` in a config, or the key editor's `VOL+` / `VOL-`, adds them.

**The volume starts at 70 %.** The window's volume (control 5) starts at 0x5999 of 0x7fff
(`keymap::DEFAULT_VOLUME`), which the panel shows as `70% (-6.2 dB)`: the percentage is the
knob's travel, and the guest squares the value as a Q15 fraction, so the level is 0.49 of full,
−6.2 dB. The OS itself stays at full until it gets a value, so the window sends it: once each boot,
when the guest time reaches the fast start's mark (`[os] fast_start_ms`, default 10000 ms, the OS
at its main screen and listening; `keyedit::VolumeSync`). A boot from reset that writes the
fast-start file is so untouched until the file is written, and a fast start, which begins at the
mark, gets it at once; a restart, reload, snapshot load or rewind (guest time going back) sends it
again; the fake platform gets it at once; an attached window uses the default mark. This is an
input like a turn of the knob, so window runs now differ from the CLI's from the mark on (the
CLI's runs are unchanged: nothing of this is outside the window). Test:
`keyedit::tests::the_volume_goes_to_each_boot_at_the_mark`, `keymap::tests::the_volume_starts_at_70_percent`.

## The key editor

Ctrl+K, the panel's Keys tab, **Edit…** in Settings > Keys or Tools > Key
editor turns the key editor on (`crates/frontend/src/keyedit.rs`). While it is on:

- The Keys tab shows a **Keys** section (what is selected, what the last
  action did, the buttons **Clear key**, **Reset to defaults** and **Done**, where the map is
  saved) and the **Key map**: every key of the OP-XY by its label, the encoders' directions
  (`E1+` .. `E4-`) and the volume's (`VOL+`, `VOL-`), each with the computer keys bound to it
  (`-`: none). The wheel scrolls it when it is taller than the panel.
- The face shows the legend (each key's computer key, as with Ctrl+H).
- A click on a key, knob or the volume knob of the face selects it (it gets a yellow ring; a
  knob selects its click, the volume knob `VOL+`), as does a click on an entry of the list (the
  only way to the encoder and volume directions). Nothing is pressed.
- The next computer key pressed is bound to the selection: whatever that key did before is
  replaced, and the keys the selection had are unbound, so the list shows one key per thing
  (`keymap::KeyMap::assign`); the panel says what changed (`PLAY = Z (Z was F3); SPC unbound`).
  Escape cancels the selection. **Clear key** unbinds the selection's keys. **Reset to defaults**
  goes back to the built-in map and removes the file.
- No key reaches the machine while the editor is on (the keys held when it opened are released),
  and the wheel over the face does nothing. Ctrl hotkeys work as usual; the debugger (Ctrl+E)
  closes the editor and the editor closes the debugger.

Every change is saved at once to the per-user key map file, `keymap.txt` (for the OP-1 Field,
whose keys have other numbers, `keymap-op-1-field.txt` beside it, for the TX-6 `keymap-tx-6.txt`) in the mapping-file
format (`KeyMap::to_text`, `clear = true` and every entry, so it reads back to the same map;
written to a temporary file and renamed): `~/Library/Application Support/emu-xy/keymap.txt` on
macOS, `$XDG_CONFIG_HOME/emu-xy/keymap.txt` (or `~/.config/emu-xy/keymap.txt`) on Linux,
`%APPDATA%\emu-xy\keymap.txt` on Windows, or `$EMU_XY_CONFIG_DIR/keymap.txt` when that is set
(`keymap::user_map_path`, written by hand: no crate). The window reads it at start; `--config PATH`
wins over it (and the editor's changes made then are saved to the per-user file, the map in use
being the config's). A file that does not parse is reported and the built-in map used. Tests:
`keymap::tests::the_editor_assigns_and_clears`,
`keymap::tests::the_user_map_persists_in_the_mapping_file_format`, `keyedit::tests`.

## Storage

The panel's **Storage** tab (View > Storage; `crate::gui::storage`, `crate::storage`) is a
file browser for the emulated unit's internal storage: both volumes of the slave's eMMC card,
read from the card's sectors directly (`images::card`, [images.md](images.md), "The storage
browser"), so it works whatever firmware runs and never asks the OS.

- **The places** at the left, each with its free space: "Your files", the FAT volume (the unit's
  `/fat32`: samples, projects, presets), and "System files", the yaffs2 volume (`/yaffs2`: the
  factory content, settings, logs), where a change can stop the unit from starting; the page says
  so. In a narrow panel they are above the list.
- **The folder** shown, with its path above it (each part a button). A double click or Enter opens
  a folder; "Back to ..." is the first row in one. Folders come first, with the number of items in
  them; the column headings sort (again: reversed). A date is UTC, and a dash when there is none
  or only a clock's first day. **Search** finds names in the whole place and shows each one's
  folder.
- **Selecting:** a click, Shift+click for a range, Cmd/Ctrl+click for one more, Cmd/Ctrl+A.
- **The toolbar:** Add files, Add folder, New folder; Rename, Duplicate, Move to, Save to Mac
  ("Save to computer" elsewhere), Delete, which are for the selection. A button that can do nothing
  now says why when pointed at. **More** has Copy, Paste, Select all, Copy path, Get info and Reset
  to factory. A right click has the same on a file or folder (selecting it first), on the empty
  part of the list and on a place; all of them are one table (`gui::storage::actions`).
- **Adding** (the buttons, File > Add files to storage…, or files dropped on the window while the
  tab is shown; a dropped `.snap` still loads and a `.rec` still replays) always goes into the
  folder shown, which the line under the list names. Folders go in whole (names starting with
  `.` left out).
- **Moving:** Move to, or dragging rows onto a folder, "Back to ...", a part of the path or a
  place. On one volume it is a rename in place; between the two, a copy and a deletion.
- **Rename and New folder** take the name in the list. One that the volume can't hold, or that is
  taken (FAT does not tell `A` from `a`), is refused with the reason beside it. Escape gives up;
  a new folder is made only once it has its name.
- **A name that is taken** when adding, moving or pasting asks: Replace (Merge for two folders),
  Keep both (`name 2.ext`) or Skip, for this one or all of them. Duplicate always keeps both.
- **Save to Mac** copies the selection (folders whole) into a folder chosen in the system's
  dialog, as the list shows it. Nothing on the Mac is overwritten: a name already there becomes
  `name 2.ext`. The files are written off the emulation thread; the line under the list says when
  they are. Dragging files out of the window is not supported.
- **Delete** always asks, naming what goes and how many files are in it.
- **Reset to factory** (in More, on "System files", and in the File menu) always asks and sets
  the storage file aside (as `board-HASH.previous.emmc`, below): the card is the one the board file
  builds again.
- **The listing** is asked for every 2 s while the tab is shown, and sent back only when
  something changed (a scan of the yaffs2 tags and the FAT directories: a few ms on the
  emulation thread, read-only).

**The keyboard** is the browser's after a click in the tab: the list has a blue edge and the
window's foot says "Typing goes to the file list, not to the device". Then no key reaches the unit (the keys it held
are let go), and the arrows, Home, End, Enter (open), F2 (rename), Delete or Backspace, Cmd/Ctrl+A,
+C, +V, +F (search) and Cmd/Ctrl+Up (the folder above) are the list's. The window's own Ctrl
hotkeys go on working, but for those five letters where Ctrl is the shortcut key (not on macOS).
A click outside the tab, another tab, a restart, or Escape once there is nothing left to cancel
gives the keyboard back (`gui::storage::keys`).

**A change stops the unit until it is restarted;** the first one says so and asks, those after it
don't. The running OS has its volumes mounted and
caches their directories and FAT; writing beside it could be lost or corrupt the volume. So at
the first change the emulator takes a copy of the card as it stands (with everything the OS has
written but its log), edits the copy, writes the copy's user area to the storage file and stops the machine
(`Status::stopped`). Later changes edit the same copy, and the tab
lists it; the message strip says that the storage changed, with **Restart**. What is asked for at once (`StorageCommand::Edit`) is one change, done whole or,
if a part of it fails, not at all.
It restarts the machine on the storage file (`Start::Restart`, as Ctrl+Shift+R, which
does the same): the OS boots and mounts the changed volumes as after a power cycle. What the OS had
not yet written out when the first change stopped it is lost, as at a power cut. After a reset
the tab shows nothing until the restart, and further changes wait for it. The
first boot on a changed card is a boot from reset (the fast-start file is keyed on the card's
hash), which writes a new fast-start file at the mark; later starts restore it. Snapshots taken
with `emu-xy run --snapshot-at` on the card before the change are refused after it (another image
hash); the window's own (Ctrl+S) bring their card along ("Recording, replay, snapshots").

**The storage file** keeps the change across runs of the window: a card container holding only
the user area, `storage/board-HASH.emmc` in the per-user directory beside `keymap.txt`
(`~/Library/Application Support/emu-xy/storage/` on macOS, `$EMU_XY_CONFIG_DIR/storage/` when
that is set), one per board file (HASH of its path; `board-HASH.txt` beside it names the board
file). When it exists the window's emulator sets `[os] user_area` to it, so the board takes the
yaffs2 and FAT volumes from it and the boot partitions (the OS) from the board file's `os` or
`emmc` as always: a new `os.ldr` boots on the stored volumes, as a firmware update keeps a
unit's storage. Until something is added or the unit saves something there is no file and the
board file is used as it is: the guest sees exactly the card it saw before. A board file that names `[os] user_area` itself keeps
its storage there (and `emu-xy run` reads that key too, [cli.md](cli.md)); one that starts from a
snapshot (`[os] restore`) keeps none and refuses edits. A changed factory content directory does
not reach a stored card: Reset to factory picks it up. The source content directory and the
images are never written.

### The unit's own writes

What the unit itself saves (projects, presets, tunings, its settings, the workspace it saves by
itself about a second after an edit) goes to the storage file too, without being asked
(`crate::saves`, `images::changes`).

- **What counts as saved.** The OS writes to the card by itself: it appends to its log
  (`/yaffs2/logs`, never pruned; some 10 KB for a boot, but 2.5 MB a minute with `[strict]
  irq_idle_high = false`, the default before 2026-12-24, when it logged the codec's interrupt
  line without end), and each boot writes a few files. So the card is compared with what the next start comes up with anyway (the card at
  the fast-start mark, or as it was last saved), file by file, by contents, without
  `/yaffs2/logs` and `/yaffs2/tmp`. When nothing differs nothing is written: the storage file
  stays the same bytes, and the fast-start file made for it stays good. What is stored is the
  storage file's card with the samples volume as it stands and the changed files of the yaffs2
  volume; the log is not stored, so the file does not grow with it.
- **When.** While the unit runs: once what differs has stayed the same for 3 s (or has kept
  changing for 30 s), at most once a minute. And, whatever the minute, when the machine goes:
  Ctrl+Q or closing the window, a restart, a reload, the Settings window's restart, another device, Ctrl+Shift+Q on
  a `--listen` emulator. There the guest first runs on for up to 0.3 s of its time, until the
  card has been quiet for 50 ms (not when paused or stopped). The foot says
  `storage: saved projects/user/a.xy (300 ms)`. A thread of its own compares and writes; the
  emulation thread hands it the sectors written once a second and waits for it only when the
  machine goes.
- **What is saved is what a power cut would leave** at that moment on the real unit: what the OS
  still holds in its memory (an edit in the last second or so before the quit, a project never
  saved) is not on the card.
- **Killed.** SIGINT and SIGTERM save too, what the thread has (at most a second old). After
  SIGKILL or a crash the last save made while running stands: up to about a minute is lost. A
  window that dies ends its emulator as a quit does. A window that detaches from a `--listen`
  emulator leaves it running and saving.
- **The file is written beside the old one and takes its place when it is whole and on the disk.**
  On an error (a full disk, a folder that cannot be written) the old file stays, the foot
  says `storage: NOT SAVED: ...`, and it is tried again a minute later and at the quit; at the
  quit itself the message is in the log only.
- **Copies kept beside it.** `board-HASH.previous.emmc` is the storage as it was before the last
  run that changed it, or before the last import, deletion or reset; also what another window on
  the same board file wrote meanwhile (the last to save wins, and says so). To go back, quit the
  emulator and rename the copy to `board-HASH.emmc`. Where the file system has hard links a copy
  takes no space until the storage changes.
- **Snapshots and rewind.** Loading a snapshot (Ctrl+L) or rewinding puts an older card under the
  guest. First, what was not saved yet is saved. The older card itself is not: the storage file
  stays as it is until the unit saves something after the load; then the storage as it stood
  goes to `board-HASH.before-snapshot.emmc` (the ones before it to `-2` and `-3`) and the foot
  says so.
- **Not saved:** a run with `--scenario` or with `--record PATH` (scripted: Ctrl+R in the window
  changes nothing; a `--ui-script` window is an ordinary one and does save), and from a replay (Ctrl+P) on until the next restart, so that replayed input
  never changes the storage; a board with `[os] restore`; a board file that names its own `[os]
  user_area`, which only the Storage tab's edits write, as before; `--fake`; and with
  `--no-save-storage`, where the tab's edits are kept and the unit's writes last as long as the
  emulator. `emu-xy run` writes no storage file.
- Only the user area is kept: what the bootloader writes to the boot partitions (a firmware
  update) lasts until the restart, since the OS always comes from the board file.

## Restart and the bootloader

**Restart** in the toolbar starts the device again, and the arrow on it has the other ways:
**Restart into bootloader**, a reload ("Reload and reboot") and one second back ("Rewind"). They are
also in the Emulator menu and on Ctrl+Shift+R, Ctrl+Shift+U, Ctrl+Shift+B and Ctrl+Shift+Left.

- **Restart** boots the machine again: `runner::Command::Restart { bootloader: false }`, which the
  emulation thread's loop handles as it does a reload (`runner::Driver::rebuild`, the machinery of
  "Reload and reboot": the board file and images read again, the breakpoints, watchpoints and GDB
  server kept) but builds the platform as the first start does (`runner::Start::Restart`): with
  fast start on, the fast-start file for these images is restored (a fast start continues exactly
  as the boot from reset would from the mark, `tests/fast_start.rs`), else the board boots from
  reset and writes it; `--scenario`'s events are applied again from power-on (fast start is off
  with them).
- **Restart into bootloader** boots from power-on with the OP-XY's bootloader-hold condition and
  fast start off (`runner::Start::Bootloader`): the key status set from power-on to
  `0000000100000000` (`runner::BOOTLOADER_KEY_STATUS`, the 8 bytes the PSoC reports until a key
  changes it; the input-script event `0ms keystatus 0000000100000000`, "Recording, replay,
  snapshots"), instead of `--scenario`'s events. No fast-start file is written by such a boot.
- **Two processes and attached.** The command goes to the emulator, which rebuilds its board in
  its own process (keeping its socket, audio device and GDB server), whether the window started
  it or is attached to a `--listen` emulator. If the emulator process has ended, Restart starts
  it again (attached: attaches again), as Ctrl+Shift+R does; Restart into bootloader then
  sends the bootloader restart to the new one. With `--single-process`, an emulation thread that
  ended cannot be started again: the button is greyed and says why under the pointer.
- A video being recorded stops at a restart (it is of the guest that was running).

## Screenshots and video

The toolbar has **Screenshot** and **Record video**, the File menu also a shot of the window
(`crates/frontend/src/capture.rs`); the hotkeys are Ctrl+G, Ctrl+Shift+G and Ctrl+V. (Ctrl+S is
the machine snapshot and Ctrl+R the input recording; neither is this.)

- **Screenshot**: the display (landscape, or the raw panel after Ctrl+O, with Ctrl+B / Ctrl+I as
  set) at 2x, each display pixel a 2 × 2 square (960 × 444), as a PNG (`crate::png`).
  **Screenshot of the window**: the whole window as the GPU drew it (egui's screenshot of the frame after
  the request), in device pixels; `--window-shot-after S` takes one S seconds after the window
  opens (scripted checks). Both go to
  `~/Pictures/emu-xy/` (or `--capture-dir DIR`) as `emu-xy-display-STAMP.png` /
  `emu-xy-window-STAMP.png`, STAMP the UTC time `YYYY-MM-DD_HH-MM-SS` (`-2`, `-3` added when
  taken); the foot names the file, with a button that shows it in the Finder or Explorer.
- **Record video** (again: **Stop recording**) records the display with the guest's sound, in sync by guest
  time: the emulator (the process that has the guest; `runner::Command::StartVideo` /
  `StopVideo`) hands, after each 1 ms slice, the slice's samples (the platform's output as the
  meter taps it, at the platform's rate, before the host resampler) and, when a frame is due, the
  display, to a writer thread. Frame k is the display at the first slice end at or after
  `start + k / 30 s` of guest time (`capture::VideoPacer`), so a run slower than real time still
  makes a video of the right speed (and a paused guest adds nothing); at the stop the audio is
  made exactly as long as the frames (`round(frames × rate / 30)` samples: silence added or the
  tail cut). While it records, the button is red and reads `Stop recording m:ss` (guest time recorded),
  and the title ends in `REC`. A restart, reload,
  snapshot load or rewind ends the recording. Files go to `~/Movies/emu-xy/` (`~/Videos/emu-xy`
  off macOS; or `--capture-dir`) as `emu-xy-video-STAMP.mp4`.
- **Encoding.** If an `ffmpeg` executable (`ffmpeg.exe` on Windows) is on `PATH`, the writer runs it as a
  separate program (it is not linked or shipped, and its licence is not ours): the frames are piped to it as raw
  RGB, encoded to H.264 (`libx264`, CRF 16, yuv420p) at 2x by pixel replication, the audio goes
  to a 16-bit WAV beside it, and at the stop the two are muxed into the `.mp4` with AAC audio and
  the intermediates removed. Without `ffmpeg` the recording stays lossless: `NAME.rgb` (raw RGB24
  frames, 480 × 222, 30 a second), `NAME.wav` and `NAME.txt` with the `ffmpeg` command that makes
  the `.mp4`. Why not AVFoundation: binding it (AVAssetWriter through the objc2 crates) means
  calls into the Objective-C runtime, and the crate forbids `unsafe`; `ffmpeg` as an external
  program needs neither. The emulation thread's cost is one copy of the slice's samples and,
  30 times a guest second, one copy of the frame (the publish copies it 60 times a wall second
  already); rendering, writing and encoding are the writer's and `ffmpeg`'s.
- Tests: `capture::tests` (UTC stamps; frames placed by guest time and the audio for them; the
  PNG at 2x; a recording without `ffmpeg`: frame count and audio length for 500 ms; with
  `ffmpeg` on `PATH`, a second's recording is an `.mp4` with a 960 × 444 H.264 stream and an
  audio stream, checked with `ffprobe`), `wire::tests` (the commands and status round trip).

## Scripted runs

`--ui-script FILE` drives the window from a script (`crates/frontend/src/gui/script.rs`), to check
it live without anyone at the mouse, and without any permission of the system's: the input is
made inside the program and reaches its own windows only.

```
# a comment
wait-text "OS BOARD" 60
click "Storage"
dialog "files/kick 1.wav"
click "Add files"
click "Continue"
wait-text "kick 1.wav" 20
click "New folder"
key Cmd+A
type "drums"
key Enter
drag "kick 1.wav" to "drums"
wait-no-text "kick 1.wav" 20
expect-presses 0
shot after-the-drag
quit
```

| Line | What it does |
| --- | --- |
| `wait S` | S seconds |
| `wait-text "T" [S]`, `wait-no-text "T" [S]` | until some text in the window holds T (or none does), 10 s if not said |
| `expect-text "T"`, `expect-no-text "T"` | the same, now |
| `expect-presses N` | the unit got N key presses since the last such line (or the start) |
| `click W`, `double-click W`, `right-click W`, `hover W` | the pointer on W |
| `drag W to W` | press on the first, move, let go on the second |
| `scroll W DY` | the wheel over W, DY points (above 0: towards the top) |
| `key [Ctrl+][Shift+][Alt+][Cmd+]NAME` | a key, by its name in the key map files ("Keys") |
| `type "T"` | text, a key at a time |
| `dialog PATH...`, `dialog cancel` | what the next file dialog answers; it is not opened. Paths are relative to the script's folder |
| `shot NAME` | a shot of the window the script is in, `NAME.png` in the screenshots folder (`--capture-dir`) |
| `window main`, `window settings` | the lines from here on are for that window; the Settings window is waited for until it is open |
| `resize W H` | make the window W × H points large, as if by its edge |
| `list` | print the window's place and every text in it with its own, to write scripts by |
| `quit` | close the window, as the end of the file does |

- **W** is `"TEXT"`, `"TEXT" #N` (the Nth, from the top) or `X Y` in points from the window's top
  left. A text is looked for as a whole label, then as one that ends in "…", then as part of one;
  where several fit, one that can be clicked goes first, and if that does not settle it the line
  fails and says so. It is waited for, up to 10 s, until it is in the window, enabled and still.
  The texts are those of the accessibility tree egui makes of each frame; the system's
  accessibility service is not involved. The face's keys have none: click them by `X Y`.
- **The way in is the real one.** Pointer, keys and text are egui's raw events; keys go into the
  window's own key queue as well, as real ones do, so what decides between the unit, the Storage
  tab, the set-up page and the debugger is what is tested. While the script runs, the
  computer's own mouse, keyboard and dropped files do nothing in the window, and its clipboard
  is not touched.
- **Failing.** A line that fails (a text not there in time, a check that does not hold, a file
  dialog no `dialog` line answers, a window not drawn for a minute) prints
  `--ui-script FILE: line N: ...`, closes the window and exits with status 1. A script with a
  line that cannot be read does not open the window at all.
- **An ordinary window otherwise**, in two processes or with `--single-process`: it keeps its
  settings and saves the unit's storage as any other ("The unit's own writes"). To leave your own
  alone, set `EMU_XY_CONFIG_DIR` to another folder. It asks nobody for a newer release unless
  `EMU_XY_UPDATE_URL` names a server, and opens no browser and no Finder for one ("Updates"). It opens without coming to the front, and on
  macOS its menus are in the window rather than in the menu bar, where a script can reach them.
- Not covered: what the system does before the window gets an input (keyboard layouts, input
  methods, the file dialogs, a drop from another program, the macOS menu bar).
- Tests: `gui::script::tests` (the lines, the key names, a script's keys against the Storage
  tab's routing, failing lines, picking by text), `gui::dialog::tests`.

## LEDs

LED i is key i (`seq_tick` 8c0bb674 sends one value per key id through `led_set` 8d5b6c8a; the
bootloader key test lights the key it tests). The window lights each key's LED on the face
(`crates/frontend/src/leds.rs` for the value, `face.rs` for the place). The device's key LEDs
are red and white. Each value has two channels: bits 14–8 (A) are red and bits 7–0 (B) white
(confirmed on the device; the OS lights the playing step with B alone, 0x00ff), and
both at once show a pink white. The OS blinks LEDs itself; bit 15 never reaches the PSoC. The bar level
and the RGB LED are other `0x40` sub-commands, not drawn yet.

The messages are known: `0x40 {2, n}` lights the first `n` of the bar's 14 LEDs and
`0x40 {3, r, g, b}` sets the RGB LED ([devices/psoc.md](devices/psoc.md), "The OP-1 Field", which
has the same bar and draws it). The PSoC model keeps only the last of the two
(`PsocOut::led_other`), so the face of the OP-XY has no value to draw yet.

## Screen colour

`board::os_io::screen` turns the panel's RGB565 words into colour relative to the state the
firmware leaves the panel in (MADCTL BGR set, INVON): in that state words are shown as written,
red high. If a frame departs from it, red and blue swap (BGR cleared) or the colour is
complemented (INVOFF) as the glass would (`os_io::glass_rgb`, [board.md](board.md)). Row and column
order and COLMOD are handled by the panel model. Ctrl+B and Ctrl+I still swap and invert on top.

## Recording, replay, snapshots

Ctrl+S / Ctrl+L use `--snapshot PATH`, and Ctrl+R / Ctrl+P `--record PATH`; without them the
files are `emu-xy.snap` and `emu-xy.rec` in `saves/` of the per-user folder
(`settings::default_save`; `~/Library/Application Support/emu-xy/saves` on macOS,
`%APPDATA%\emu-xy\saves` on Windows), made when first written, and the foot names the
full path. (They were in the working directory, which for an app started from Finder is `/`.)
File > Save snapshot as… and the other dialogs write where the user picks.

- **Recording** (Ctrl+R, or `--record PATH` from the start) writes the inputs the window applied,
  with their guest times, as an input script ([devices/input_script.md](devices/input_script.md)), one line per input
  as it is applied (so quitting while recording keeps it). A session recorded from power-on can
  be replayed headless with the same inputs at the same guest times:
  `emu-xy run board.toml --scenario emu-xy.rec --out out` ([cli.md](cli.md)). That the headless run
  then matches the window's run bit for bit is not verified: the window steps the board in 1 ms
  slices, `emu-xy run` in `[io] chunk_ms` chunks, and the board's quantum policy restarts at
  each step.
- **`--scenario FILE`** (with `--board`) applies an input script's events at their own guest
  times from power-on, as `emu-xy run --scenario` does, for example
  `0ms keystatus 0000000100000000` to start with that key status (the 8 bytes the PSoC reports
  until a key changes it), and timed key presses after it. The window boots from reset with
  fast start off and writes no fast-start file. Keys held in the window go through the map as
  usual and do not change the key status at power-on; a `keystatus` event is the way to set it.
  The script is read and checked before the window opens (a bad line names its file and line;
  `usb` events need `[usb] host = true`); `usb msc read` and `dump` are refused, because the
  window has no output directory. A board that starts from `[os] restore` refuses it.
  (`OsPlatform::apply_scenario`, `crates/frontend/tests/os_platform.rs`.)
- **Replay** (Ctrl+P) queues the recording's inputs on the running board. On a fresh board the
  times are kept; if the first input is in the past, all are shifted so that it lands now.
  It is only meaningful from the state the recording started in. From here to the next restart
  what the unit writes is not kept ("Storage").
- **Snapshots** (Ctrl+S / Ctrl+L) are the machine's own (`bus::Machine::snapshot`: timeline,
  cores, buses, devices, input queues). A restore into the same board reproduces the same
  guest time and panel (`crates/frontend/tests/os_platform.rs`). The board's progress marks
  (the function-entry log of `emu-xy run`'s report, which the window does not keep) are not in
  it, and a snapshot is only valid
  for the board file it was taken with. The machine holds only the card's sectors written since
  the start, so the file ends with the card they lie on (`board::os_snap::CardBase`: how the
  storage file's card differed from the factory card, and both hashes), and it loads on any later
  storage of the same factory content; on another it is refused and the guest runs on as it was.
  One written before this (2026-12-23) does not say its card: it loads while there is no storage
  file, or none newer than it. The first Ctrl+S of a run on a storage file builds the factory card
  to compare with (some 0.5 s more).

## Known limits

These are in the board and device models, not in the window:

- notes sound (the DAC words carry the OS's audio; `cli/tests/os_tracks.rs` checks S1-S8), but
  some note-ons can come out silent depending on the boot-time offset between the two cores'
  audio blocks ([devices/bridge.md](devices/bridge.md));
- the DAC slot pair played (`[io] audio_slots`, default 0 and 1) and the scaling (a word as a
  signed 32-bit sample over 2^31) are placeholders;
- controls 5–13 have no known physical names, and how `0x45` index 0 differs from 1–4 is not
  decoded (above);
- the bar level and RGB LED are not drawn on the OP-XY's face: the PSoC model keeps only the last
  of their messages ("LEDs" above);
- MIDI out from the guest: wired through `--usb-midi`, but the factory project has every
  track's MIDI channel off, so the OS sends no notes until one is set; clock out is off with
  `midi_clock` 1 ([devices/usb.md](devices/usb.md), "MIDI").
