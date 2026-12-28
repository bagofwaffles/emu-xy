# Binary releases

How a binary release is built and published, what was decided and why, and what a public
release still needs. macOS on Apple silicon is built and checked on a Mac; Windows on x86-64 is
cross-built there but not yet run.

The binaries that are published come only from GitHub's runners
(`.github/workflows/release.yml`), never from a developer's machine. The workflow runs the same
two scripts, `tools/release-macos.sh` and `tools/release-windows.sh`; they stay usable locally,
to try the route or look at a package, but zips made locally are not uploaded anywhere.

## Making a release

### The tag

A release is named after the version its binaries print, and that version is counted, not
written down (CONTRIBUTING.md, "Versions"): 0.3.N at the Nth commit after the 0.3.0 line began.
So the tag is not chosen: it is `v` followed by what `emu-xy --version` prints at that commit,
`v0.3.16` for 0.3.16. `tools/version.sh` prints it from git alone, without building (for HEAD,
or for the commit given), following `crates/host/build.rs`; it fails on a shallow clone rather
than give the fallback version.

Release tags do not change the count. The build script looks for one tag only, `v` and the
version in `Cargo.toml` (`v0.3.0`), as the start of the line; `v0.3.16` and the like are never
read. Two rules follow:

- Tag a commit with the version it builds as. Anything else would be a release whose binaries
  print another number; the workflow refuses it.
- Do not create `v0.3.0` (the line's own tag) anywhere but on the commit that set the
  `version = "0.3.0"` line (4d0e1e7), where the count is 0 anyway. On another commit it would
  move the start of the line and renumber every build after it, released ones included. For a
  new line (0.4.0) the same holds: tag `v0.4.0` on the commit that changes the line, or not at
  all.

Only `main` is pushed to GitHub, and a release tag must be on it.

### Steps

1. On an up to date `main` that is to be released: `tools/version.sh` prints, say, `0.3.20`.
2. `git tag v0.3.20` (annotated or not) and `git push origin v0.3.20`.
3. The push starts the `release` workflow. Its `version` job checks out the full history and
   the tags (`fetch-depth: 0`; a shallow clone would build with the plain `Cargo.toml` version)
   and fails unless the tag is `v` plus the derived version, points at the commit checked out,
   and that commit is on `main`. Then two jobs, both on `macos-latest` (Apple silicon; checked at
   run time), run `tools/release-macos.sh` and, with Homebrew's mingw-w64,
   `tools/release-windows.sh`, each with its leak gate, and check that the build prints that
   version and commit. Each keeps its zip as a run artifact; the macOS job also keeps the
   dSYM zip (90 days), which is not a release file.
4. The `draft release` job writes `SHA256SUMS.txt`, records a build provenance attestation for
   the two zips (`actions/attest-build-provenance`), and creates a draft release named
   `emu-xy VERSION` for the tag with the two zips and the checksums. Its text says which run
   and commit made it, what the two downloads are, and lists the commit subjects since the
   previous `v` tag; it describes no features.
5. Review the draft on GitHub: the files, the text (replace or shorten the commit list, add what
   the release brings), then publish it by hand. Download the dSYM zip from the run if crash
   reports of this release are to be symbolicated later.

To try the route without a release, run the workflow by hand (Actions, release, Run workflow)
with a branch or commit: it builds and keeps the zips as run artifacts and makes no release.
Given a release tag as the ref, it does what a push of the tag does.

If a run fails after the draft was made, or the draft should be made again, delete the draft
first: the workflow refuses to make a second one for a tag. A tag pushed by mistake is
deleted with `git push origin :refs/tags/vX.Y.Z` (before a release is published).

### The names are an interface

Released windows look for the next release by these names ([frontend.md](frontend.md), "Updates"),
so a change to one leaves every copy already out unable to download the update (it then offers the
release's page):

- the tag: `v`, then the version as three plain numbers, `v0.3.20`; anything else (`v0.4.0-rc1`)
  is not taken for a release;
- the packages: `emu-xy-VERSION-macos-arm64.zip` and `emu-xy-VERSION-windows-x86_64.zip`;
- the checksums: `SHA256SUMS.txt`, with a line `HASH  NAME` for each package.

Publishing the draft is what makes windows say "emu-xy VERSION is available", within a day; a
release marked as a pre-release, or not as the latest one, is not said. To replace a zip of a
published release, replace `SHA256SUMS.txt` with it: a zip with another hash is refused.

### What the workflow is allowed to do

- Every action is pinned by a commit SHA (checked with `git ls-remote` against the tag named
  in the comment); `actions/attest-build-provenance` in turn pins `actions/attest` by SHA.
- Every checkout has `persist-credentials: false`. The workflow's permissions are
  `contents: read`; only the draft release job has `contents: write`, and `id-token: write` and
  `attestations: write` for the attestation. No secret is used beyond the workflow's own
  `GITHUB_TOKEN`; there is no signing key or Apple account.
- Values from the event (the tag, the input ref) reach the shell only through `env:`.
- It runs on tag pushes and by hand only, never for pull requests. One run per ref at a time;
  a second waits rather than cancelling the first.

### Checking a download

`SHA256SUMS.txt` beside the zips: `shasum -a 256 FILE` (macOS) or `Get-FileHash FILE`
(PowerShell) must give the same hash. That catches a damaged or swapped file but not a release
page that was changed as a whole. `gh attestation verify FILE --repo bagofwaffles/emu-xy` checks
the attestation: that the file was built by this repository's workflow, from which commit.

### What the owner still decides

When to release and from which commit, the release text, and publishing the draft. The rest of
the open points are in "What a public release still needs from the owner" below.

## Opening a downloaded copy

The macOS app is signed ad hoc and not notarized, and the Windows programs are not signed, by
decision: there is no Apple Developer ID or code signing certificate. So both systems warn on
first start. Each package's `README.txt` says what to do; this is the same text with what was
and was not checked.

### macOS

A zip downloaded with a browser carries the quarantine attribute, and unpacking it (Archive
Utility, `ditto`) passes it on to the app. Gatekeeper then refuses to open the app at first,
saying Apple cannot verify it is free of malware (some macOS versions say the app is damaged).

- **macOS 15 (Sequoia) and later**: the Control-click Open shortcut no longer gets past
  Gatekeeper. Try to open the app once and click Done; then System Settings, Privacy &
  Security, scroll to Security, where the app is named as blocked: Open Anyway, the user's
  password, and Open Anyway again in the dialog that follows.
- **macOS 11 to 14**: Control-click (or right-click) the app in Finder, Open, then Open in the
  dialog. The Open Anyway button exists there too (System Preferences, Security & Privacy,
  General, on macOS 12 and earlier).
- **Any version, Terminal**: `xattr -dr com.apple.quarantine /Applications/emu-xy.app` removes
  the attribute from the app and everything in it; it then opens as a locally built app does.

What the user trusts by doing this: that the zip is the one this project's workflow built, and
the project itself. Gatekeeper's two checks, a known developer and Apple's malware scan of a
notarized app, are skipped for this app (not turned off for others). The checksums and the
attestation above are how a user can check the first part.

Checked on this machine (macOS 26): a quarantined zip unpacked with `ditto` gives a quarantined
app, `spctl --assess` rejects it, and after `xattr -dr com.apple.quarantine` the attribute is
gone and the bundle's `emu-xy` runs. Not checked: the dialogs and the Open Anyway route on any
macOS version (nothing here was clicked through), which message a given version shows, and
macOS 11 to 15 at all. The steps follow Apple's documentation for opening an app from an
unidentified developer.

### Windows

A downloaded zip carries the Mark of the Web, and Explorer passes it on to the files it unpacks.
Microsoft Defender SmartScreen then shows "Windows protected your PC" on the first start of an
unsigned program: More info, then Run anyway. Unblocking the zip before unpacking it
(Properties, Unblock) removes the mark, so the question should not come. With Smart App Control
on (Windows 11) unsigned programs may be blocked outright, with no exception for one program.
The trust is the same as on macOS. None of this has been checked: there is no Windows machine
here.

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
its emulator process, the loopback GDB stub and the HTTPS requests (waffle-boot, the update
check and its download) need none.

The script signs both binaries with the hardened runtime and that file, ad hoc (`codesign -s
-`). Apple silicon runs no unsigned code, and the entitlement is attached at signing, so the ad
hoc signature is needed even without a Developer ID. The published releases are signed this way
and are not notarized ([Opening a downloaded copy](#opening-a-downloaded-copy)). For anyone who
has a Developer ID, the script can also sign with it (`EMU_XY_SIGN_IDENTITY`, with a secure
timestamp) and notarize (`EMU_XY_NOTARY_PROFILE`: submit the zip, staple the ticket, zip
again); neither has been run, and the workflow uses neither.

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

### First run from Finder

What a new user meets, and what the window does about it ([frontend.md](frontend.md),
"Settings"):

- **No firmware.** The window opens on the test pattern with the Settings tab open on Setup, whose
  page starts with two steps: get the firmware (the user's own; the folder to choose, with its
  layout) and start the unit, with waffle-boot suggested. The unit starts when the second step's
  button is pressed, or once the download it asked for is done. A wrong, partial or unreadable folder gets a message
  that says what is wrong and what to pick.
- **Images on an external disk.** Observed: an app opened with `open` (its own privacy
  identity, not the shell's), with a board file whose images are on another volume, stayed on
  "Building the board" while the emulator process sat in `open()` on the first image, which is
  how macOS waits for the answer to its "access files on a removable volume" prompt (not seen:
  nobody was at the screen). An ad hoc signature changes with every build, so such a grant does
  not carry over to the next release. Now the start-up card says, after 8 s, that the
  emulator may be waiting for such a prompt, and a quit kills an emulator process that has not
  ended 10 s after it (before, both processes stayed until killed). Imported firmware is
  copied into the per-user folder, so only a bootloader file or flash image chosen elsewhere,
  or a `--board` file's images, can hit this.
- **The code cache.** It looked empty in every run (the monitor showed "0 hit, 0 missed"). It
  is not broken: the Settings tab's board turns it on (`code-cache/` in the per-user folder),
  but on Apple silicon the pinned-register tier runs nearly every block and its code is not
  cached. The monitor now says `not used`. Second launches
  are fast through the fast-start snapshot kept in the same folder (measured with a `release`
  build: restored in 0.7 s, the first frame 2.2 s after the start, at 10 s of guest time).
- **Saves.** Ctrl+S and Ctrl+R wrote `emu-xy.snap` and `emu-xy.rec` into the working directory,
  `/` from Finder. They now go to `saves/` in the per-user folder.
- **Where things are.** The Settings tab's Folders page names the per-user folder, the saves and the
  screenshot and video folders, each with an Open button; its Advanced page has the path of the
  command-line runner inside the bundle, which is not on `PATH`.
- A downloaded copy still has to be allowed once ([Opening a downloaded copy](#opening-a-downloaded-copy));
  the README in the zip says how, but a new user may not read it first.

### What a public release still needs from the owner

- A first run of the release workflow, and its macOS zip downloaded on a second Mac and opened
  as `README.txt` says.
- The bundle identifier, chosen for good (it keys the user's privacy grants and preferences).
- An app icon (`.icns`) if wanted; none is invented here.
- Whether to keep the dSYM zips beyond the run's 90 days.
- For Windows: a run on a real machine and the translator fix for Cranelift's x86-64 backend.
- A look at the third-party notices (the crates that ship no licence file).
- The first-run points above that are still open.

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

On a GitHub-hosted runner (`GITHUB_ACTIONS=true` and `RUNNER_ENVIRONMENT=github-hosted`) the user
is `runner` and the host names are the runner image's: they name nobody, and `runner` is an
ordinary word. Searched for as on a developer's machine, with the user `runner` and a host name
`Mac` (made up: the runner's real host names were not seen), they gave 894 hits on a macOS
release: the README's "command-line runner", the notices, and "MAC" in the binaries' strings. There the gate searches for the user name only as a
folder (`/runner/`, `\runner\`) or an account (`runner@`), and not for the host names; the
paths (home folder, checkout, Cargo and Rustup homes) are searched as everywhere, and they are
what a build that leaked its machine would show. A self-hosted runner, which may run under a
person's account, is checked in full, as is every developer's machine.
`tools/check-leaks-test.py` tests the patterns with made-up values for both kinds of machine.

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
not signed (Authenticode needs a certificate), so SmartScreen warns on first start
([Opening a downloaded copy](#opening-a-downloaded-copy)).

Choices:

- **GNU target, not MSVC.** The MSVC target needs Microsoft's linker and the Windows SDK's
  libraries, which only Visual Studio's build tools provide (or `cargo-xwin`, which downloads
  them under Microsoft's licence); mingw-w64 is open source and one Homebrew package.
- **The published build takes the same route.** The release workflow runs this script on a
  GitHub macOS runner with Homebrew's mingw-w64, rather than building the MSVC target natively
  on a Windows runner. So a local build and the published one are the same build (the same
  script, path mapping, leak gate, import table check and notices, mingw-w64 licence included),
  and the reproducibility above applies to them. A native MSVC build would need its own gate
  and notices, and MSVC's linker writes the PDB's absolute path into the program unless told
  otherwise. Since what is shipped is the GNU target, CI runs the tests for
  `x86_64-pc-windows-gnu` on a Windows runner (`test-windows-gnu` in `ci.yml`, with the image's
  mingw-w64 or MSYS2's), beside its MSVC check.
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
  mingw-w64 runtime's start-up code (`crt2.o`) and members of `libmingw32`, `libmingwex` and
  `libucrt_extra` (`fprintf` and its like, for the C code of `crates/tx6`), and GCC's
  `crtbegin.o`, `crtend.o`, `libgcc` (`_ctors.o`) and `libgcc_eh` (`unwind-seh.o`); nothing from
  `libwinpthread`. The mingw-w64 licence (the `COPYING` in Homebrew's package, the
  Zope Public License 2.1 apart from parts marked public domain, BSD or LGPL) asks binary
  distributions to reproduce its copyright notice, conditions and disclaimer, so the script
  appends that file to `THIRD-PARTY-NOTICES.txt` (`EMU_XY_MINGW_COPYING` names another copy).
  GCC's runtime headers (`unwind.h`) state GPL version 3 with the GCC Runtime Library Exception
  3.1, which lets the compiled program be distributed under its own terms; the exception's text
  is not in Homebrew's package and asks for no notice, but the notices name it anyway.
- **The notices** list the crates for `x86_64-pc-windows-gnu` (`tools/notices.py`): the
  `windows`, `windows-sys`, `windows_x86_64_gnu`, `schannel` and `glutin_wgl_sys` crates, none
  of the macOS ones.
