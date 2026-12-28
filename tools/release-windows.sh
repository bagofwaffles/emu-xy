#!/bin/bash
# release-windows.sh: cross-build emu-xy for Windows on x86-64 from a Mac (or Linux) with
# mingw-w64, target x86_64-pc-windows-gnu, `dist` profile, and zip the two programs with their
# licences (docs/release.md, "Windows on x86-64").
#
# Writes into target/release-windows/ (or $OUT):
#   emu-xy-VERSION-windows-x86_64/       emu-xy.exe, emu-xy-gui.exe, LICENSE,
#                                        THIRD-PARTY-NOTICES.txt, README.txt
#   emu-xy-VERSION-windows-x86_64.zip    that folder, zipped (what is distributed)
# VERSION is the derived version (CONTRIBUTING.md "Versions"), read from the host crate's build
# script output, since a Windows binary cannot run here.
#
# Needs: the x86_64-pc-windows-gnu target of the pinned toolchain (rustup target add) and a
# mingw-w64 cross toolchain whose x86_64-w64-mingw32-gcc is on PATH (Homebrew: mingw-w64). The
# published releases are made by this script on a GitHub macOS runner with Homebrew's mingw-w64
# (.github/workflows/release.yml). The linker is chosen here, not in .cargo/config.toml, so developers' builds are unaffected.
# The mingw runtime pieces that get linked in (libgcc, libgcc_eh, winpthreads, the CRT start-up
# and mingwex) are linked statically, so the programs need only Windows' own DLLs; the script
# checks the import tables. The mingw-w64 licence text, which its binary distributions must carry,
# is appended to the notices; by default it is the COPYING beside the installed toolchain, or
# EMU_XY_MINGW_COPYING names it.
#
# Environment: OUT (default target/release-windows), CARGO_TARGET_DIR (default target/),
# CARGO_BUILD_JOBS, EMU_XY_MINGW_COPYING.
#
# Path hygiene and the leak gate are as in release-macos.sh (tools/release-common.sh,
# tools/check-leaks.py). The programs are not signed: Authenticode needs a certificate.
# Firmware is never packaged.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
# shellcheck source=tools/release-common.sh
. "$ROOT/tools/release-common.sh"
TARGET=x86_64-pc-windows-gnu
CC_PREFIX=x86_64-w64-mingw32
OUT=${OUT:-$ROOT/target/release-windows}
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$ROOT/target}

if ! rustup target list --installed 2>/dev/null | grep -qx "$TARGET"; then
  echo "release-windows.sh: rustup target add $TARGET (for the toolchain in rust-toolchain.toml)" >&2
  exit 1
fi
GCC=$(command -v "$CC_PREFIX-gcc" || true)
if [ -z "$GCC" ]; then
  echo "release-windows.sh: needs $CC_PREFIX-gcc on PATH (mingw-w64; Homebrew: brew install mingw-w64)" >&2
  exit 1
fi
OBJDUMP=$(command -v "$CC_PREFIX-objdump" || true)
MINGW_COPYING=${EMU_XY_MINGW_COPYING:-}
if [ -z "$MINGW_COPYING" ]; then
  # Homebrew keeps it at the top of the keg, two folders above the real compiler
  # (<keg>/toolchain-x86_64/bin/x86_64-w64-mingw32-gcc, <keg>/COPYING): look a few levels up.
  MINGW_COPYING=$(python3 -I -c 'import os, sys
d = os.path.dirname(os.path.realpath(sys.argv[1]))
for _ in range(4):
    d = os.path.dirname(d)
    if os.path.isfile(os.path.join(d, "COPYING")):
        print(os.path.join(d, "COPYING"))
        break' "$GCC")
fi
if [ ! -f "$MINGW_COPYING" ] || ! grep -q mingw-w64 "$MINGW_COPYING"; then
  echo "release-windows.sh: no mingw-w64 licence text found beside $GCC; set EMU_XY_MINGW_COPYING" >&2
  exit 1
fi

# The linker for this target, set for this build only. --no-insert-timestamp: the PE header's
# link time would make every build differ. split-debuginfo has nothing to split into on this
# target (no PDB from GNU ld) and the binaries are stripped, so no debug file is kept.
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=$CC_PREFIX-gcc
export CARGO_PROFILE_DIST_SPLIT_DEBUGINFO=off
path_hygiene "$ROOT" "$CARGO_TARGET_DIR" -Clink-arg=-Wl,--no-insert-timestamp
cargo build --locked --profile dist --target "$TARGET" --manifest-path "$ROOT/Cargo.toml" \
  -p cli --bin emu-xy -p frontend --bin emu-xy-gui
BIN=$CARGO_TARGET_DIR/$TARGET/dist

# The version the host crate's build script derived for this build (the newest of its outputs).
# shellcheck disable=SC2012
HOST_OUT=$(ls -t "$CARGO_TARGET_DIR/$TARGET/dist/build"/host-*/output | head -1)
VERSION=$(sed -n 's/^cargo:rustc-env=EMU_XY_VERSION=//p' "$HOST_OUT")
if [ -z "$VERSION" ]; then echo "release-windows.sh: no version in $HOST_OUT" >&2; exit 1; fi

# Only Windows' own DLLs may be imported: no libgcc_s_seh-1.dll, libwinpthread-1.dll or
# libstdc++-6.dll to ship beside the programs.
if [ -n "$OBJDUMP" ]; then
  for exe in emu-xy.exe emu-xy-gui.exe; do
    dlls=$("$OBJDUMP" -p "$BIN/$exe" | sed -n 's/^[[:space:]]*DLL Name: //p' | sort -fu)
    bad=$(echo "$dlls" | grep -iE '^(lib|.*gcc|.*pthread|.*stdc)' || true)
    if [ -n "$bad" ]; then
      echo "release-windows.sh: $exe imports non-system DLLs:" $bad >&2
      exit 1
    fi
    echo "release-windows.sh: $exe imports" $dlls
  done
else
  echo "release-windows.sh: no $CC_PREFIX-objdump; import tables not checked" >&2
fi

NAME=emu-xy-$VERSION-windows-x86_64
STAGE=$OUT/$NAME
rm -rf "$STAGE" "$OUT/$NAME.zip"
mkdir -p "$STAGE"
cp "$BIN/emu-xy.exe" "$BIN/emu-xy-gui.exe" "$STAGE/"
cp "$ROOT/LICENSE" "$STAGE/LICENSE"
python3 -I "$ROOT/tools/notices.py" "$TARGET" "$STAGE/THIRD-PARTY-NOTICES.txt"
{
  printf '\n\n==== mingw-w64 and GCC runtime ====\n\n'
  printf 'The programs are linked statically with the start-up code and support libraries of the\n'
  printf 'mingw-w64 runtime (crt2.o, libmingw32, libmingwex, libucrt), under the licence below, and\n'
  printf "with pieces of GCC's runtime (crtbegin.o, crtend.o, libgcc, libgcc_eh), under the GNU GPL\n"
  printf 'version 3 with the GCC Runtime Library Exception, version 3.1.\n\n'
  cat "$MINGW_COPYING"
} >> "$STAGE/THIRD-PARTY-NOTICES.txt"
cat > "$STAGE/README.txt" <<EOF
emu-xy $VERSION for Windows on x86-64 (64-bit Windows 10 or later)

An emulator for the teenage engineering OP-XY, OP-1 Field and TX-6. It is an independent
project, not affiliated with, endorsed by or supported by teenage engineering.

emu-xy-gui.exe is the window; emu-xy.exe is the command-line runner (emu-xy.exe --help). Both
run from this folder and need nothing else installed. On a new install the window shows the
three devices and asks for a firmware folder of any of them (one that holds
blackfin\\bin\\os.ldr, as a firmware package unpacks), then for a bootloader. No firmware is
included: the emulator runs images you supply.

emu-xy-gui.exe opens a console window beside the main window; it shows the log.

The programs are not signed (no Authenticode certificate), so Windows may warn before the first
start. Microsoft Defender SmartScreen says "Windows protected your PC": click More info, then
Run anyway. Clearing the downloaded mark before unpacking should avoid the question: right-click
the zip, Properties, tick Unblock, OK. With Smart App Control on (Windows 11) unsigned programs may
be blocked with no way to allow them one by one. By running them you are trusting this project
and the copy you downloaded: download it only from
https://github.com/bagofwaffles/emu-xy/releases and compare its checksum with SHA256SUMS.txt
there (in PowerShell: Get-FileHash emu-xy-$VERSION-windows-x86_64.zip).

Settings, the key map and the imported firmware's board file are kept in %APPDATA%\\emu-xy.

THIRD-PARTY-NOTICES.txt lists the libraries and fonts built into the programs and their
licences.
EOF
# Windows line endings for the text files a Windows user opens.
for f in LICENSE THIRD-PARTY-NOTICES.txt README.txt; do
  python3 -I -c 'import sys; p = sys.argv[1]; t = open(p, newline="").read().replace("\r\n", "\n")
open(p, "w", newline="").write(t.replace("\n", "\r\n"))' "$STAGE/$f"
done

# zip -X: no extra fields (owner ids, extended timestamps). Times set to the commit's and the
# zip made in UTC, so the same commit gives the same zip.
stamp_tree "$STAGE"
(cd "$OUT" && TZ=UTC zip -qrX "$NAME.zip" "$NAME")

if ! check_leaks "$STAGE" "$OUT/$NAME.zip"; then
  rm -f "$OUT/$NAME.zip"
  echo "release-windows.sh: the release names this machine (above); not releasable" >&2
  exit 1
fi
echo "release-windows.sh: $OUT/$NAME.zip ($(du -h "$OUT/$NAME.zip" | cut -f1 | tr -d ' '))"
echo "release-windows.sh: not run on Windows here; not signed"
