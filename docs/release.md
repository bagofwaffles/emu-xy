# Binary releases

How a binary release is built, what was decided and why, and what a public release still needs.
Only macOS on Apple silicon is covered so far.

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
a clean build takes about five minutes. Its header lists the environment variables.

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
- A look at the third-party notices (the crates that ship no licence file).
- The first-run problems above.
