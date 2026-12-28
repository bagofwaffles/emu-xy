# Building

emu-xy builds with Cargo alone, and the toolchain is the one `rust-toolchain.toml` names (rustup
installs it on first use). The machine of the TX-6 (`crates/tx6`) is in C: its build script calls
the system's C compiler on macOS and Linux, and mingw-w64's GCC for `x86_64-pc-windows-gnu`, the
target of the Windows releases. For `x86_64-pc-windows-msvc` none is needed: that machine is left out
there, and a TX-6 does not start. Two hosts are targeted:
macOS on Apple silicon (`aarch64-apple-darwin`) and Windows on x86-64
(`x86_64-pc-windows-msvc`). Linux builds from the same code but is not checked.

The binaries are `emu-xy` (crate `cli`, [cli.md](cli.md)) and `emu-xy-gui` (crate `frontend`,
[frontend.md](frontend.md)):

```
cargo build --release --bin emu-xy --bin emu-xy-gui
```

They land in `target/release/`. The checks a change must pass are in `CONTRIBUTING.md`;
`.github/workflows/ci.yml` runs them on both hosts (and the tests for `x86_64-pc-windows-gnu`,
the target the Windows release is built for) and keeps each run's release binaries as
artifacts (nothing is published); the binaries are built in a job of their own, so they are kept
even when a check fails. Published releases come from `.github/workflows/release.yml`
([release.md](release.md), "Making a release").

## macOS (Apple silicon)

Xcode's command line tools (`xcode-select --install`) for the linker and the C compiler, and rustup.

## Windows (x86-64)

- **Rust**: rustup from rustup.rs, with the default host `x86_64-pc-windows-msvc`.
- **MSVC build tools**: the linker and the Windows SDK's import libraries. Install "Build Tools
  for Visual Studio" with the "Desktop development with C++" workload (or Visual Studio with
  it); rustup's installer offers this. Their licence is Microsoft's, accepted on install.
- Build from a "Developer PowerShell" or any shell where `link.exe` is found, with the commands
  above. `emu-xy.exe` and `emu-xy-gui.exe` need nothing beside them: the C runtime is the
  system's: `vcruntime140.dll`, which most Windows machines have and the Visual C++
  Redistributable installs.
- Clone with line-ending conversion off. `.gitattributes` turns it off for this repository;
  for a clone made before it existed, run `git config core.autocrlf false` and check out again.

The per-user folder (settings, key map, the downloaded waffle-boot, the Settings tab's firmware
import and board file) is `%APPDATA%\emu-xy`; `EMU_XY_CONFIG_DIR` overrides it on every host.
Screenshots go to `%USERPROFILE%\Pictures\emu-xy` and videos to `%USERPROFILE%\Videos\emu-xy`.

### What differs on Windows

- **One process.** The window runs the emulator on a thread of its own process, as
  `--single-process` does on macOS: the two-process mode talks over a Unix socket. So
  `--listen` and `--attach` are refused. The Settings tab's Restart now stops the emulation thread and
  starts a new one on the new settings (as `--single-process` does on macOS); a crashed
  emulation thread still needs the window started again. So does a TX-6 with new settings, or one
  chosen again after another unit: a process can hold one TX-6, once.
- **No pinned tier.** The translator's hand-emitted AArch64 tier ([translator.md](translator.md),
  "The pinned-register tier") exists only on Apple silicon; on x86-64 every block runs on the
  Cranelift tier, as `EMU_XY_PIN=0` does on a Mac. On an M-series Mac, booting the OS board on
  the `timed` tier with no code cache to 12 s of guest time took 16.0 s with the pinned tier and
  22.4 s without (one measurement each; on the untimed `translator` tier, 7.4 s against 25.2 s to
  4 s of guest time). A TX-6 ran there at 3.5 to 5.6 times a unit's speed with the pinned tier and at
  1.3 to 3.0 times without it (six scripts of 6.2 s each). How an x86-64 machine compares
  depends on the machine and has not been measured.
- **Code cache and code memory.** Both work as on a Mac with `EMU_XY_PIN=0`
  ([translator.md](translator.md), "The persistent code cache"). They are tested with x86-64
  code under Rosetta 2, which says nothing about speed on a PC. To measure that, both ways in turn in
  one process: `cargo test --release -p cpu-bf --test code_memory -- --ignored --nocapture`.
- **No virtual MIDI port.** WinMM has none, so `--usb-midi`'s virtual port is refused; real MIDI
  ports go through WinMM (untested).
- **No native menu bar.** The menus are drawn in the window, as on Linux.
- `emu-xy-gui.exe` is a console program: started from Explorer it opens a console beside the
  window, which shows its log.

- **The TX-6 needs the GNU target.** Its C code is written for GCC and Clang. A build for
  `x86_64-pc-windows-msvc` runs the other two units and says that it has no TX-6 in it. To build with
  it on a PC, put a mingw-w64 GCC (MSYS2's, for example) on `PATH` and run
  `cargo build --release --target x86_64-pc-windows-gnu`.

### Unverified

The Windows build is checked (`cargo check` and `cargo clippy` for `x86_64-pc-windows-msvc`
pass on macOS), but until the CI job has run, nothing here has linked, run or tested a Windows
binary: the guest memory reservation (`VirtualAlloc`), Cranelift's x86-64 code under the
Windows calling convention, audio through WASAPI, MIDI through WinMM, the file dialogs and the
GL window are untested there.

## Checking the Windows build from a Mac

```
rustup target add x86_64-pc-windows-msvc
cargo check --workspace --all-targets --target x86_64-pc-windows-msvc
cargo clippy --workspace --all-targets --target x86_64-pc-windows-msvc -- -D warnings
```

Nothing compiles C for this target, so the check needs no Windows SDK. Linking does: building a Windows
binary on a Mac needs the MSVC CRT and Windows SDK libraries (for example through `cargo-xwin`,
which downloads them under Microsoft's licence) or the `x86_64-pc-windows-gnu` target with a
mingw-w64 toolchain. The second is what `tools/release-windows.sh` uses:

```
brew install mingw-w64
rustup target add x86_64-pc-windows-gnu
tools/release-windows.sh
```

The script sets the linker for its own build only; nothing in `.cargo/config.toml` changes how
`cargo build` works. The result links and packages but has not been run (no Windows machine or
Wine here); [release.md](release.md) has the details and limits.

## Release builds

`tools/release-macos.sh` and `tools/release-windows.sh` build with the `dist` profile and map the
build machine's folders (the checkout, the Cargo and Rustup homes, the build folder) to fixed
names in the binaries with `--remap-path-prefix`, then refuse to finish if any file of the
release still names the machine's user, host or folders. Ordinary builds keep their real paths.
[release.md](release.md), "What the binaries do not contain", explains both.
