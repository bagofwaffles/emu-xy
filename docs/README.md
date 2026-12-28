# docs

How emu-xy is built, one page per part. The crate rustdoc is the contract; these pages are the
map.

- `building.md`: building on macOS and Windows, and what differs on Windows.
- `interfaces.md`: the `Cpu`, `Bus` and `Device` interfaces, what a device may do in a callback,
  and the determinism rules.
- `decoder.md`, `interpreter.md`, `translator.md`: the Blackfin+ core: the instruction decoder,
  the accurate interpreter tier, and the Cranelift translator tier with its invalidation
  protocol and unsafe sites.
- `timing_model.md`: what each instruction costs, with its Programming Reference page, and what
  has not been calibrated against hardware.
- `wait-loops.md`: how the translator skips provably idle wait loops exactly.
- `board.md`: the board, of the OP-XY and of the OP-1 Field: the cores, the timeline, the devices,
  how a run is set up.
  It also names the TX-6, a machine of its own.
- `../crates/tx6/README.md`: that machine, what its scripts can do and where it comes from.
- `devices/`: one page per peripheral model.
- `rom.md`: the boot ROM model.
- `images.md`: image formats, the eMMC layout and `opxy-mkemmc`.
- `cli.md`: the `emu-xy` command line.
- `frontend.md`: the window: the three devices, the toolbar and the panel, the Settings window, audio, MIDI, the storage browser.
- `gdb.md`: the GDB server.
- `release.md`: binary releases: making one (tag, workflow, draft), opening a download, the `dist` profile, the packages, signing.
- `trace_formats.md`: the `mmr.log` and `trace.log` formats.
- `fixtures.md`: the oracle fixtures the core is compared against.
- `ui/golden/`: reference pictures for the face renderer's tests.
- `ui/window.png`, `ui/panel.png`, `ui/op-1-field.png`, `ui/tx-6.png`, `ui/setup.png`, `ui/devices.png`, `ui/storage.png`: the window, as the top README and the wiki show it.

The user guide is the wiki. Its pages are in [`../wiki/`](../wiki/Home.md), and `tools/wiki-publish.sh`
copies them to GitHub.
