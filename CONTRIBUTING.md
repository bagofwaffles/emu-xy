# Contributing

## Licence

The code is MIT. By contributing you agree that your contribution is released under it and that you have the right to submit it.

Don't copy code from copyleft projects (GPL, LGPL and the like). Reading them to understand something is fine; write the result yourself, from the public manuals where you can.

## Dependencies and assets

- Crates and assets must carry a permissive licence (MIT, Apache-2.0, BSD, ISC, Zlib, OFL for fonts, and similar). `python3 -I tools/licenses.py` lists any crate in `Cargo.lock` outside that set; keep its output empty.
- Prefer the standard library or a little code of our own to a crate that is barely needed.
- The bundled fonts (Inter, Source Code Pro) are OFL 1.1, with the licence text beside each file in `crates/frontend/fonts/`. The device face and the golden images are our own drawings.

## Firmware and images

The repository doesn't ship teenage engineering's firmware, flash dumps, ROM images or factory content; they are theirs to distribute. The emulator loads them at run time from paths the user supplies. Learning from the firmware (reading it, tracing it, watching it run) is how much of the emulator was built and is fine; just don't commit the images themselves or large pieces copied out of them.

A comment pointing to the manual section a model follows, or saying a behaviour was observed on the device, is welcome where it helps the next reader.

## Testing

- Don't loosen a comparison just to make a test pass; if a comparison has to change, explain why.
- Fix differences in the emulator, not in the reference it is compared against.
- A test that cannot run (no images, no hardware) reports itself skipped, not passed. Tests that need real images read them from `$OPXY_IMAGES`.

## Determinism

Given the same images, configuration and input script, a run produces the same results on every platform. The core and device layers don't read wall-clock time or depend on thread scheduling; real time enters only through the front end, as timestamped input events.

## Versions

The workspace's `Cargo.toml` holds the version line, MAJOR.MINOR.0 (now 0.3.0); nobody edits it for an ordinary change. The patch number is counted at build time: `crates/host/build.rs` adds the number of commits since the line began, so the commit that set 0.3.0 builds as 0.3.0 and the tenth after it as 0.3.10. `emu-xy --version`, `emu-xy-gui --version` and the window's About item show it with the commit (`host::VERSION`, `host::COMMIT`).

- The line begins at the tag `vMAJOR.MINOR.0` when the checkout has it, otherwise at the last commit that changed the `version = ` line in `Cargo.toml`.
- To start a new line (0.4.0, 1.0.0), change the `version = ` line, update `Cargo.lock` (`cargo build` does it) and commit; optionally tag that commit `v0.4.0`. The count starts again from 0.
- Without git or its full history (a source archive, a shallow clone), the build shows the version in `Cargo.toml` as it is and no commit. Uncommitted changes are not marked.
- Release tags (`v0.3.16`) do not move the count; only the line's own tag does. Put `vMAJOR.MINOR.0` only on the commit that changed the line, if at all: anywhere else it renumbers every later build. `tools/version.sh` prints the version of a commit from git alone.
- A merge counts every commit it brings in, so the number is the same on every machine for the same commit, not a count of releases.

## Releases

Published release binaries are built only by GitHub's runners, never on a developer's machine. Pushing a tag `v` + the version a commit on `main` builds as (`tools/version.sh` prints it; for example `v0.3.20`) runs `.github/workflows/release.yml`, which checks the tag against the derived version, builds both packages, and makes a draft GitHub Release with the zips and their SHA-256 checksums; the owner reviews the draft and publishes it by hand. A tag that does not match the version, or is not on `main`, fails the run.

The workflow runs the same scripts a developer can run locally: `tools/release-macos.sh` builds, packages and signs ad hoc the macOS (Apple silicon) release with the `dist` profile, and `tools/release-windows.sh` cross-builds and packages the Windows (x86-64) one from a Mac with mingw-w64; both fail if anything in the release names the build machine. The macOS app is not signed with a Developer ID or notarized and the Windows programs are not signed, so users allow them once (each package's `README.txt`); the macOS script can sign with a Developer ID identity if someone has one. [`docs/release.md`](docs/release.md) has the steps, the choices behind them and what a public release still needs. Local release archives stay outside the repository and are not published; no release contains firmware or images.

## Code

- Rust, with the toolchain pinned in `rust-toolchain.toml`. `cargo fmt` and `cargo clippy --workspace --all-targets -- -D warnings` should be clean, and `cargo test --workspace` should pass.
- `unsafe` stays out of every crate except `cpu-bf`, where the translator's code emission and memory mapping need it, and `tx6`, where `src/core.rs`, `src/machine.rs` and `src/nothing.rs` meet the machine's C code; document each site.
- `$OPXY_IMAGES` is a directory holding the user's images: `opxy_flash.bin`, `blackfin/bin/os.ldr`, `blackfin/content/`, and optionally `rom/bf70x_rom.bin` and `fixtures/` for reference runs.
- `$OP1F_IMAGES` is the same for an OP-1 Field firmware: a directory with `blackfin/bin/` and `blackfin/content/`.
- `$TX6_IMAGES` is the same for a TX-6 firmware: a directory with `blackfin/bin/` and `ble/bin/`.
- `$WAFFLE_BOOT_LDR` names a waffle-boot image (a release's `waffle-boot.ldr` or a local build) for the boot-source tests; they serve it from a fake release on 127.0.0.1. No test reaches the network.
