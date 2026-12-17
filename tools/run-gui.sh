#!/bin/bash
# run-gui.sh [BOARD.toml] [emu-xy-gui options...]: rebuild the emulator window (release) and run
# it.
# With a board file it runs the OP-XY OS board that file describes (docs/board.md). Without one it
# uses target/os-content.toml when that exists, and otherwise runs what the window's Settings tab
# set up: the imported firmware and the chosen bootloader (docs/frontend.md, "Settings"); on a new
# install the window opens on Settings to import them. Any other arguments go to emu-xy-gui (for
# example --flash FILE to boot a unit's flash dump instead, --bootloader FILE, --usb-midi,
# --no-audio, --scale 3; `--help` lists them).
set -e
ROOT=$(cd "$(dirname "$0")/.." && pwd)

BOARD=
if [ -n "$1" ] && [ "${1#-}" = "$1" ]; then BOARD=$1; shift; fi
if [ -z "$BOARD" ] && [ -f "$ROOT/target/os-content.toml" ]; then BOARD=$ROOT/target/os-content.toml; fi
if [ -n "$BOARD" ] && [ ! -f "$BOARD" ]; then
  echo "run-gui.sh: no board file $BOARD" >&2; exit 1
fi

if [ "$BOARD" = "$ROOT/target/os-content.toml" ]; then
  # A board written before the timed tier was the default says tier = "translator" (or nothing):
  # bring it to "timed". Any other tier set there is left as it is.
  if ! grep -q '^tier *= *"' "$BOARD" || grep -q '^tier *= *"translator"' "$BOARD"; then
    awk '
      /^tier *=/ { next }
      { print }
      /^\[cpu\]/ { print "tier = \"timed\""; done = 1 }
      END { if (!done) print "[cpu]\ntier = \"timed\"" }
    ' "$BOARD" > "$BOARD.tmp" && mv "$BOARD.tmp" "$BOARD"
    echo "run-gui.sh: $BOARD now uses tier = \"timed\""
  fi
fi

# The translator's persistent code cache (docs/cli.md, "The code cache"): host code compiled from
# the images, kept under target/ (gitignored); EMU_XY_CODE_CACHE=off disables it.
export EMU_XY_CODE_CACHE="${EMU_XY_CODE_CACHE:-$ROOT/target/code-cache}"

cargo build --release --manifest-path "$ROOT/Cargo.toml" -p frontend --bin emu-xy-gui -p cli --bin emu-xy

# Pre-translation (docs/cli.md, "Pre-translation"; docs/frontend.md, "Start-up status"): when the
# cache holds no file of this build's code version (a new build, an empty cache), the emulator
# translates the image ahead of time before its board starts (`--precompile`: what `emu-xy
# precompile BOARD --if-missing --prune` does), so that the window does not compile on its
# emulation thread. The window is up meanwhile and shows the progress on its start-up card; a
# failure goes to its status bar and leaves it to compile as it goes. It needs a board file.
if [ -z "$BOARD" ]; then exec "$ROOT/target/release/emu-xy-gui" "$@"; fi
PRECOMPILE=
if [ "$EMU_XY_CODE_CACHE" != off ]; then PRECOMPILE=--precompile; fi
exec "$ROOT/target/release/emu-xy-gui" --board "$BOARD" $PRECOMPILE "$@"
