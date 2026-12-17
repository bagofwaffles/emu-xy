# Binary releases

How a binary release is built, what was decided and why, and what a public release still needs.
macOS on Apple silicon is built and checked on a Mac; Windows on x86-64 is cross-built there
but not yet run.

## macOS on Apple silicon

```
tools/release-macos.sh
```

builds `emu-xy` and `emu-xy-gui` for `aarch64-apple-darwin` with the `dist` profile, packages
them and signs them. In `target/release-macos/` it leaves:

- `emu-xy-VERSION-macos-arm64/`: `emu-xy.app`, `LICENSE`, `THIRD-PARTY-NOTICES.txt`,
  `README.txt`.
- `emu-xy-VERSION-macos-arm64.zip`: that folder, the file to distribute (about 8 MB).
- `emu-xy-VERSION-macos-arm64-dSYM.zip`: the binaries' line tables, to symbolicate crash
  reports of exactly those binaries. Kept by the maintainer, not shipped.

VERSION is what the built `emu-xy --version` prints (CONTRIBUTING.md, "Versions"). The script
needs Xcode's command line tools and the `aarch64-apple-darwin` target of the pinned toolchain;
a clean build takes about five minutes. Its header lists the environment variables. Before it
reports success it checks that nothing in the release names the build machine
([below](#what-the-binaries-do-not-contain)).

### The `dist` profile

`[profile.dist]` in `Cargo.toml` inherits `release` and adds whole-program LTO, one codegen
unit, line tables only, split into a `.dSYM`, and stripped binaries. `release` is unchanged:
developers keep its faster builds and full debug info.

Measured on an M1 Pro (the host busy with other builds, so cycles are noisy):

| | `emu-xy` | `emu-xy-gui` |
| --- | --- | --- |
| `release` | 9.6 MB | 20.3 MB |
| `dist` | 5.6 MB | 11.2 MB |

Speed: `emu-xy run` of the OS board on the `timed` tier for 12 s of guest time, booted from a
flash dump, under `tools/cycles.py`, three runs of each build alternating: `release` 156.8 to
158.2 G host instructions and 39.8 to 49.7 G cycles, `dist` 156.1 to 157.3 G instructions and
41.7 to 47.4 G cycles. No difference beyond the noise, as expected: the guest runs as the
translator's code, which the profile does not touch. Both runs end at the same guest
instruction counts.

### The package

- A `.app` bundle, because a window app started from Finder needs one (a bare executable opens
  Terminal). `Contents/MacOS/emu-xy-gui` is the bundle's executable; the window starts its
  emulator process from the same file (`current_exe`), which works inside the bundle.
- The command-line runner is `Contents/MacOS/emu-xy`, signed with the bundle, so one download
  has both and both carry the same signature. `README.txt` gives its path.
- `Info.plist`: name `emu-xy`, bundle identifier `io.github.bagofwaffles.emu-xy` (a placeholder
  derived from the project's GitHub owner; `EMU_XY_BUNDLE_ID` changes it), both version strings
  the derived version, minimum macOS 11.0. No icon: the repository has none, so Finder shows the
  generic one.
- A zip made with `ditto`, not a disk image: it keeps the bundle intact, the notary service
  takes it as it is, and it needs nothing beyond what the script already uses. A `.dmg` with an
  Applications link is a nicety for later.
- `THIRD-PARTY-NOTICES.txt` (`tools/notices.py`): each crate linked into the two binaries for
  the target, its licence expression and the licence files in its source, then the fonts' OFL
  texts. 36 crates ship no licence file; for those it names the licence only.

### Signing

The translator maps its code with `MAP_JIT` and flips it between writable and executable per
thread (`crates/cpu-bf/src/translate/codemem.rs`). Under the hardened runtime, which
notarization requires, that needs one entitlement, `com.apple.security.cs.allow-jit`
(`tools/macos/emu-xy.entitlements`). Nothing else needs an entitlement: the app is not
sandboxed, it plays audio but does not record any, CoreMIDI, file dialogs, the Unix socket to
its emulator process, the loopback GDB stub and the HTTPS download of waffle-boot need none.

The script signs both binaries with the hardened runtime and that file: ad hoc (`codesign -s
-`) by default; with `EMU_XY_SIGN_IDENTITY` a Developer ID identity with a secure timestamp;
with `EMU_XY_NOTARY_PROFILE` as well, it submits the zip to the notary service, staples the
ticket to the app and zips it again. The last two have not been run: there is no signing
identity on the build machine.

### What the binaries need

`otool -L`: only system libraries and frameworks (AppKit, CoreAudio, AudioUnit, CoreMIDI,
OpenGL, Security, UniformTypeIdentifiers, libSystem, libobjc, libiconv and the like), so
nothing else has to be installed. `MACOSX_DEPLOYMENT_TARGET` is set to 11.0 (the Rust default
for this target, the first macOS on Apple silicon); the binaries say `minos 11.0`. Only macOS
26 has been tried.

### Checked

On the build machine, with the ad hoc signed package: `emu-xy --version` and
`emu-xy-gui --version` print the derived version; `codesign --verify --strict --deep` passes and
shows the hardened runtime flag and the JIT entitlement; the packaged `emu-xy` runs the OS board
on the `timed` tier for 12 s of guest time, the same instruction counts as the `release` build;
the app opened with `open` (as Finder does, working directory `/`, no `OPXY_IMAGES`) and an
empty configuration folder shows the test pattern with Settings open; the bundle's
`emu-xy-gui` started from a shell with a board file boots the OS on the `timed` tier in its
emulator process and runs (32 s of guest time in 45 s). `spctl` rejects the ad hoc signature, as
expected.

Not checked: a copy downloaded on another Mac, a Developer ID signature, notarization, macOS
versions before 26, Intel Macs (not a target).

### First run from Finder: problems for later

Observed:

- **Images on an external disk.** Opened with `open` (so with its own privacy identity, not the
  shell's), with a board file whose images are on another volume, the window stayed on the
  start-up card at "Building the board" and the emulator process sat in `open()` on the first
  image file. That is how macOS waits for the user's answer to its "access files on a removable
  volume" prompt; the prompt was not seen (nobody was at the screen), so this is inferred from
  the stack. The window gives no hint that it is waiting for the system. An ad hoc signature
  changes with every build, so such a grant would not even carry over to the next build.
- **`--quit-after` (and so presumably Ctrl+Q) does not end the app while the emulator process is
  blocked that way**: the window logged its quit, but both processes stayed until killed.
- **The translator's code cache stayed empty** in every run here, the `timed` tier with
  `EMU_XY_CODE_CACHE` set (the monitor showed "0 hit, 0 missed"), for the `release` build as for
  `dist`. Either the `timed` tier does not use the cache or something is wrong; each start then
  compiles from nothing. Worth a look before a release.

From reading the code, not observed:

- Started from Finder the working directory is `/`. The machine snapshot (Ctrl+S, default
  `emu-xy.snap`) and the input recording (Ctrl+R, default `emu-xy.rec`) are written relative to
  it and will fail. They belong in the per-user folder or a save dialog.
- A downloaded ad hoc signed zip is quarantined: Gatekeeper refuses to open the app ("cannot be
  verified" or "damaged"), and the way round (System Settings, Privacy and Security, Open
  Anyway, or `xattr -dr com.apple.quarantine`) is not something to ask of a new user.
- The command-line runner is inside the bundle, not on `PATH`.
- The per-user folder (`~/Library/Application Support/emu-xy`) holds the imported firmware, the
  board file and the code cache; nothing in the app says so or offers to open it.

### What a public release still needs from the owner

- An Apple Developer Program membership and a "Developer ID Application" certificate, for
  `EMU_XY_SIGN_IDENTITY`.
- Notary credentials stored with `xcrun notarytool store-credentials` (an app-specific password
  or an App Store Connect API key), for `EMU_XY_NOTARY_PROFILE`; then a first notarized build,
  checked on a second Mac from a real download.
- The bundle identifier, chosen for good (it keys the user's privacy grants and preferences).
- An app icon (`.icns`) if wanted; none is invented here.
- Where releases are published (GitHub Releases or other), and whether to keep the dSYM zips.
- For Windows: a run on a real machine, a code signing certificate if wanted, and the
  translator fix for Cranelift's x86-64 backend.
- A look at the third-party notices (the crates that ship no licence file).
- The first-run problems above.

## What the binaries do not contain

A release goes to other people, so nothing in it may name the machine or the person that built
it: no user name, home folder, folder layout of the checkout, host name or local tool paths.
An ordinary build is full of them: rustc writes the absolute path of each source file into panic
locations (`Location`, `file!()`, `unwrap` and `expect` messages, `dbg!`), the paths of files a
build script generates and `include!`s (Cranelift's ISLE code, under the build folder's
`OUT_DIR`) and the debug info. Before this was handled, `strings` found the builder's home folder
in 544 strings of the macOS `emu-xy-gui`, 167 of `emu-xy`, 444 of the Windows `emu-xy-gui.exe`
and 162 of `emu-xy.exe`, mostly crate sources under `~/.cargo/registry/src/` and the build
folder of the checkout.

### How

Cargo's `trim-paths` profile setting would do this, but it is not stable in the pinned
toolchain (1.99.1 refuses it without nightly). So the release scripts pass rustc's
`--remap-path-prefix` (stable), through `CARGO_ENCODED_RUSTFLAGS` so that paths with spaces
survive (`tools/release-common.sh`):

| on the build machine | in the binaries |
| --- | --- |
| Rustup home (toolchains) | `/rustup` |
| the toolchain's `rust-src` | `/rustc/COMMIT`, as the prebuilt standard library already says |
| Cargo home (registry and git checkouts) | `/cargo` |
| the checkout | `/emu-xy` |
| the build folder (`CARGO_TARGET_DIR`) | `/target` |

Each path is mapped as given and with symlinks resolved; rustc applies the last prefix that
matches, so the build folder inside the checkout becomes `/target`, not `/emu-xy/target`. With
`--remap-path-scope=object` only what goes into the binaries and their debug info is mapped:
compiler errors still show the real paths. With `--target`, Cargo gives these flags to the
target's crates only, not to build scripts and proc macros, which run on the build machine and
are not shipped. Ordinary builds (`cargo build`, `cargo build --release`) are unchanged.
CI's release build (`.github/workflows/ci.yml`), whose binaries are kept as run artifacts, maps
the runner's checkout and Cargo home the same way; the runner's paths are not anyone's own, but
the binaries then read the same wherever they were built.

So a panic message reads, for example,
`/cargo/registry/src/index.crates.io-1949cf8c6b5b557f/cranelift-codegen-0.137.0/src/...` or
`/target/aarch64-apple-darwin/dist/build/cranelift-codegen-HASH/out/isle_opt.rs`, and the
standard library's own `/rustc/COMMIT/library/...`. These name public sources and the compiler
version, which is fine. What else is in the files and was checked:

- **Our own crates.** Nothing they embed at build time comes from the environment except the
  version and commit (`crates/host/build.rs`, intended). `crates/cpu-bf/build.rs` hashes the
  translator's sources into the code cache version; it now hashes their paths relative to the
  checkout (it used to hash absolute paths, so the version, though not a path, differed by
  folder). `env!("CARGO_MANIFEST_DIR")` and `file!()` appear only in tests; nothing in shipped
  code finds files through a compile-time path, so remapping changes no behaviour. The default
  folders the programs use (`~/Library/Application Support/emu-xy`, `%APPDATA%\emu-xy`) are
  found at run time from `HOME` or `APPDATA`.
- **Debug info.** The binaries are stripped (no symbol table, no stabs naming object files).
  The macOS link passes `-oso_prefix .`, so the linker's debug map, which dsymutil reads before
  the strip, names object files relative to the checkout: the map is not shipped, but the
  linker's `LC_UUID` is a hash that covers it, and with absolute paths two checkouts of one
  commit got different UUIDs (and so different signatures).
  The macOS line tables in the `.dSYM` carry the mapped paths (`DW_AT_comp_dir` is
  `/cargo/...` or `/emu-xy`); dsymutil's relocation map in the dSYM
  (`Contents/Resources/Relocations/aarch64/*.yml`) records where the binary was
  (`binary-path`), so the script rewrites the build folder there to `/target`. The Windows
  binaries have no debug info at all (no PDB from GNU ld, and stripped) and an empty debug
  directory.
- **Mach-O load commands.** Only the system libraries' install names, `LC_UUID`,
  `LC_BUILD_VERSION` (minimum macOS, SDK and linker versions) and `LC_SOURCE_VERSION` (0).
- **The signature, `Info.plist` and `CodeResources`**: identifiers, versions and hashes; no
  paths. A Developer ID signature names the developer's certificate, which is meant to.
- **The zips.** `ditto` stores names, permissions, times and the numeric owner and group (501
  and 0 on a typical Mac: Unix ids, no names); `--norsrc --noextattr` keep extended attributes
  out. The Windows zip and the dSYM zip are made with `zip -X`, which stores no owner at all.
  Every file's time is set to the commit's before zipping, and the zips are made in UTC.
- **The PE header** of the Windows programs has no link time (`--no-insert-timestamp`).

### The gate

After packaging, both scripts run `tools/check-leaks.py` on the staging folder and the zips
(each member of a zip decompressed, and the zip as stored, for names and extra fields). It takes
from the build machine, at run time: the home folder, the checkout's path, the Cargo and Rustup
homes (each also with symlinks resolved, and with backslashes), the user name (`id -un`) and
the host names (`hostname`, its first label, and on macOS `scutil --get ComputerName` and
`LocalHostName`). None of them is written in the repository. Every file is searched as raw
bytes, which covers everything `strings -a` would show, and as UTF-16LE at both byte
alignments, for Windows strings. A hit fails the script with each hit and its context, deletes
the distributable zip and leaves the staging folder to look at.

A short user name could appear inside unrelated text, so the user name is matched only as a
whole word and with its case: not preceded by a letter, digit, `_`, `-` or `.`, and not followed
by a letter, digit, `_`, `-`, or a `.` with a letter or digit after it. So it matches `/NAME/`,
`\NAME\`, `NAME@host` or the name at the end of a sentence, but not a longer word containing it
or a capitalised author name in a licence text. Host names are matched without regard to case,
as substrings when six characters or longer and as whole words when shorter. Paths are matched
as plain substrings; they are long enough not to occur by chance.

### Reproducibility

Checked by building one commit from two clones in different folders and comparing:

- **macOS**, each clone with its own `target/`: byte-identical releases, the staging folders
  (binaries, signatures, `Info.plist`), the zip and the dSYM zip.
- **Windows**, each clone with its own `target/`: the zip's other files are identical, but the
  programs differ in a few thousand bytes. GNU ld orders the pieces of the import table by the
  paths of the files they come from, and the build folder is part of those paths, so the DLLs'
  import descriptors come in another order (the set of imports is the same). Relinking in the
  same folder gives the same bytes. With the same `CARGO_TARGET_DIR` for both clones (an
  absolute path outside them, for example `CARGO_TARGET_DIR=/tmp/emu-xy-release`) the two
  releases are byte-identical, zip included.

The binaries contain the version and commit but no time, path or name of the build machine;
the toolchain must be the same (the pinned Rust, the same Xcode linker and SDK, the same
mingw-w64). On macOS a build folder outside the checkout leaves no trace in the files either,
but the object paths in the linker's debug map are then absolute, so the `LC_UUID` (and with it
the signature) is the same only for builds that use the same build folder.

## Windows on x86-64

```
tools/release-windows.sh
```

cross-builds `emu-xy.exe` and `emu-xy-gui.exe` on a Mac for `x86_64-pc-windows-gnu` with the
`dist` profile and the same path mapping and gate, and in `target/release-windows/` leaves
`emu-xy-VERSION-windows-x86_64/` (the two programs, `LICENSE`, `THIRD-PARTY-NOTICES.txt` and
`README.txt`, the text files with Windows line endings) and that folder zipped (about 9 MB).
It needs the `x86_64-pc-windows-gnu` target of the pinned toolchain and a mingw-w64 cross
toolchain with `x86_64-w64-mingw32-gcc` on `PATH` (Homebrew's `mingw-w64`). A clean build takes
about three minutes. The version is read from the host crate's build script output, since the
programs cannot run on the Mac.

**Not for use yet.** No Windows binary has been run: there is no Windows machine here and no
Wine. The translator currently panics in Cranelift's x86-64 backend in some tests, so a build
from today's code checks the build and packaging route, not a usable emulator. The programs are
not signed (Authenticode needs a certificate), so SmartScreen warns on first start.

Choices:

- **GNU target, not MSVC.** The MSVC target needs Microsoft's linker and the Windows SDK's
  libraries, which only Visual Studio's build tools provide (or `cargo-xwin`, which downloads
  them under Microsoft's licence); mingw-w64 is open source and one Homebrew package. CI builds
  the MSVC target on a Windows runner ([building.md](building.md)); this script is the route
  from a Mac.
- **The linker is set in the script** (`CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER`), not in
  `.cargo/config.toml`, so developers' builds are untouched. The script also sets the `dist`
  profile's `split-debuginfo` to `off` for this target (GNU ld has no separate debug file to
  split into) and links with `--no-insert-timestamp`.
- **No runtime DLLs.** For this target rustc already links libgcc, libgcc_eh and winpthreads
  statically (`-Bstatic`), so no `libgcc_s_seh-1.dll` or `libwinpthread-1.dll` is needed. The
  script checks the import tables with `x86_64-w64-mingw32-objdump -p` and fails on any
  `lib*.dll` or GCC, pthread or C++ runtime DLL. They import only Windows' own DLLs: `KERNEL32`,
  `ntdll`, `advapi32`, `bcryptprimitives`, `crypt32`, `secur32`, `ws2_32` and the Universal C
  Runtime's `api-ms-win-crt-*` sets, and for the window also `user32`, `gdi32`, `opengl32`,
  `winmm`, `shell32`, `ole32`, `oleaut32`, `combase`, `dwmapi`, `uxtheme` and `imm32`.
  Homebrew's mingw-w64 builds against the Universal C Runtime, part of Windows 10 and later.
- **Licences of the linked runtime.** A link map shows what comes from the toolchain: the
  mingw-w64 runtime's start-up code (`crt2.o`) and members of `libmingw32` and `libmingwex`, and
  GCC's `crtbegin.o`, `crtend.o`, `libgcc` (`_ctors.o`) and `libgcc_eh` (`unwind-seh.o`);
  nothing from `libwinpthread`. The mingw-w64 licence (the `COPYING` in Homebrew's package, the
  Zope Public License 2.1 apart from parts marked public domain, BSD or LGPL) asks binary
  distributions to reproduce its copyright notice, conditions and disclaimer, so the script
  appends that file to `THIRD-PARTY-NOTICES.txt` (`EMU_XY_MINGW_COPYING` names another copy).
  GCC's runtime headers (`unwind.h`) state GPL version 3 with the GCC Runtime Library Exception
  3.1, which lets the compiled program be distributed under its own terms; the exception's text
  is not in Homebrew's package and asks for no notice, but the notices name it anyway.
- **The notices** list the crates for `x86_64-pc-windows-gnu` (`tools/notices.py`): the
  `windows`, `windows-sys`, `windows_x86_64_gnu`, `schannel` and `glutin_wgl_sys` crates, none
  of the macOS ones.
