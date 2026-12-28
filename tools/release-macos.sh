#!/bin/bash
# release-macos.sh: build emu-xy for macOS on Apple silicon (aarch64-apple-darwin) with the `dist`
# profile, package the window as emu-xy.app with the command-line runner beside it in the bundle,
# sign both, and zip the result (docs/release.md).
#
# Writes into target/release-macos/ (or $OUT):
#   emu-xy-VERSION-macos-arm64/            emu-xy.app, LICENSE, THIRD-PARTY-NOTICES.txt, README.txt
#   emu-xy-VERSION-macos-arm64.zip         that folder, zipped with ditto (what is distributed)
#   emu-xy-VERSION-macos-arm64-dSYM.zip    the binaries' line tables, for crash reports (kept, not shipped)
# VERSION is the built `emu-xy --version` (0.3.N, CONTRIBUTING.md "Versions").
#
# Signing. The binaries are signed ad hoc (`codesign -s -`) with the hardened runtime and
# tools/macos/emu-xy.entitlements (the translator's JIT); Apple silicon runs no unsigned code.
# The published releases are signed so (.github/workflows/release.yml): a downloaded copy is
# quarantined and the user allows it once (README.txt below says how). Optionally, for anyone
# with a Developer ID (the published releases use neither):
#   EMU_XY_SIGN_IDENTITY   a codesigning identity ("Developer ID Application: NAME (TEAMID)" or
#                          its SHA-1, see `security find-identity -v -p codesigning`); default "-"
#   EMU_XY_NOTARY_PROFILE  a notarytool keychain profile (`xcrun notarytool store-credentials`);
#                          with a Developer ID identity the zip is submitted, the app stapled and
#                          the zip made again. Unset: no notarization
#   EMU_XY_BUNDLE_ID       the bundle identifier (default io.github.bagofwaffles.emu-xy)
#   MACOSX_DEPLOYMENT_TARGET  the oldest macOS the binaries load on (default 11.0, the first for
#                          Apple silicon)
#   OUT                    the output folder (default target/release-macos)
#   CARGO_TARGET_DIR       Cargo's build folder (default target/)
#   CARGO_BUILD_JOBS       parallel jobs, as for Cargo
# Firmware is never packaged: the app loads the user's images at run time.
#
# Path hygiene. The build maps this machine's folders (the repository, the Cargo and Rustup homes,
# the build folder) to neutral names in everything rustc writes into the binaries and their
# debug info (tools/release-common.sh), and the dSYM's relocation map is rewritten the same way.
# Before it reports success the script scans the staging folder and both zips for this machine's
# user name, host names and folders (tools/check-leaks.py) and fails, listing the hits, if any
# is found (docs/release.md, "What the binaries do not contain").
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
# shellcheck source=tools/release-common.sh
. "$ROOT/tools/release-common.sh"
TARGET=aarch64-apple-darwin
OUT=${OUT:-$ROOT/target/release-macos}
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$ROOT/target}
IDENTITY=${EMU_XY_SIGN_IDENTITY:--}
NOTARY=${EMU_XY_NOTARY_PROFILE:-}
BUNDLE_ID=${EMU_XY_BUNDLE_ID:-io.github.bagofwaffles.emu-xy}
ENTITLEMENTS=$ROOT/tools/macos/emu-xy.entitlements
export MACOSX_DEPLOYMENT_TARGET=${MACOSX_DEPLOYMENT_TARGET:-11.0}

if [ "$(uname -s)" != Darwin ]; then echo "release-macos.sh: needs macOS (codesign, ditto)" >&2; exit 1; fi
if ! rustup target list --installed 2>/dev/null | grep -qx "$TARGET"; then
  echo "release-macos.sh: rustup target add $TARGET (for the toolchain in rust-toolchain.toml)" >&2
  exit 1
fi

# -oso_prefix: the linker's debug map (the stabs dsymutil reads before the binary is stripped)
# names the object files relative to the working folder, the checkout, instead of absolutely.
# The stabs are not shipped, but the linker's LC_UUID hashes them: with absolute paths two
# checkouts of the same commit gave different UUIDs, and so different signatures.
path_hygiene "$ROOT" "$CARGO_TARGET_DIR" -Clink-arg=-Wl,-oso_prefix,.
cargo build --locked --profile dist --target "$TARGET" --manifest-path "$ROOT/Cargo.toml" \
  -p cli --bin emu-xy -p frontend --bin emu-xy-gui
BIN=$CARGO_TARGET_DIR/$TARGET/dist

VERSION=$("$BIN/emu-xy" --version | awk '{print $2}')
NAME=emu-xy-$VERSION-macos-arm64
STAGE=$OUT/$NAME
APP=$STAGE/emu-xy.app
rm -rf "$STAGE" "$OUT/$NAME.zip" "$OUT/$NAME-dSYM.zip"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"

cp "$BIN/emu-xy-gui" "$BIN/emu-xy" "$APP/Contents/MacOS/"
cat > "$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleDevelopmentRegion</key>
	<string>en</string>
	<key>CFBundleExecutable</key>
	<string>emu-xy-gui</string>
	<key>CFBundleIdentifier</key>
	<string>$BUNDLE_ID</string>
	<key>CFBundleInfoDictionaryVersion</key>
	<string>6.0</string>
	<key>CFBundleName</key>
	<string>emu-xy</string>
	<key>CFBundleDisplayName</key>
	<string>emu-xy</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleShortVersionString</key>
	<string>$VERSION</string>
	<key>CFBundleVersion</key>
	<string>$VERSION</string>
	<key>LSMinimumSystemVersion</key>
	<string>$MACOSX_DEPLOYMENT_TARGET</string>
	<key>LSApplicationCategoryType</key>
	<string>public.app-category.music</string>
	<key>NSHighResolutionCapable</key>
	<true/>
	<key>NSSupportsAutomaticGraphicsSwitching</key>
	<true/>
</dict>
</plist>
EOF
plutil -lint -s "$APP/Contents/Info.plist"

cp "$ROOT/LICENSE" "$STAGE/LICENSE"
python3 -I "$ROOT/tools/notices.py" "$TARGET" "$STAGE/THIRD-PARTY-NOTICES.txt"
cp "$STAGE/LICENSE" "$STAGE/THIRD-PARTY-NOTICES.txt" "$APP/Contents/Resources/"
cat > "$STAGE/README.txt" <<EOF
emu-xy $VERSION for macOS on Apple silicon (macOS $MACOSX_DEPLOYMENT_TARGET or later)

An emulator for the teenage engineering OP-XY, OP-1 Field and TX-6. It is an independent
project, not affiliated with, endorsed by or supported by teenage engineering.

emu-xy.app is the window. Move it to Applications and open it. On a new install it shows
the three devices and asks for a firmware folder of any of them (one that holds
blackfin/bin/os.ldr, as a firmware package unpacks), then for a bootloader. No firmware is
included: the emulator runs images you supply.

The command-line runner is inside the app:

  /Applications/emu-xy.app/Contents/MacOS/emu-xy --help

Settings, the key map, the imported firmware's board file and the translator's code cache are
kept in ~/Library/Application Support/emu-xy.

THIRD-PARTY-NOTICES.txt lists the libraries and fonts built into the binaries and their licences.

Opening it the first time

The app is signed ad hoc, not with an Apple Developer ID, and Apple has not notarized it. A copy
downloaded with a web browser carries the downloaded mark (quarantine), and macOS refuses to open
it at first: it says Apple could not verify that the app is free of malware (the wording differs
between macOS versions; some say the app is damaged). To open it anyway:

  macOS 15 (Sequoia) and later
    1. Move emu-xy.app to Applications and double-click it. When macOS refuses, click Done.
    2. Open System Settings, Privacy & Security, and scroll down to Security, where a line says
       emu-xy.app was blocked. Click Open Anyway and confirm with your password.
    3. In the dialog that follows, click Open Anyway again.

  macOS 11 to 14
    Control-click (or right-click) emu-xy.app in Finder, choose Open, and click Open in the
    dialog. If the dialog offers no Open button, use Open Anyway as above (in System Settings,
    Privacy & Security; on macOS 12 and earlier System Preferences, Security & Privacy, General).

  Any version, from Terminal
    xattr -dr com.apple.quarantine /Applications/emu-xy.app
    removes the downloaded mark from the app, which then opens like one built on this Mac.

macOS asks once for each downloaded copy. By allowing it you run the app without Apple's check
of who made it and its scan for known malware: you are trusting this project and the copy you
downloaded. Download it only from https://github.com/bagofwaffles/emu-xy/releases and compare
its checksum with SHA256SUMS.txt there (shasum -a 256 emu-xy-$VERSION-macos-arm64.zip). There is
no need to turn Gatekeeper off as a whole; the steps above concern this app only.
EOF

# Extended attributes (provenance, quarantine) are not part of the release; codesign refuses some.
xattr -cr "$STAGE" 2>/dev/null || true

# Sign the runner, then the bundle (which seals the runner's signature in with its resources).
SIGN=(codesign --force --options runtime --entitlements "$ENTITLEMENTS" --sign "$IDENTITY")
if [ "$IDENTITY" = - ]; then SIGN+=(--timestamp=none); else SIGN+=(--timestamp); fi
"${SIGN[@]}" --identifier "$BUNDLE_ID.cli" "$APP/Contents/MacOS/emu-xy"
"${SIGN[@]}" "$APP"
codesign --verify --strict --deep --verbose=1 "$APP"

# Times set to the commit's and the zip made in UTC, so the same commit gives the same zip.
zip_stage() {
  rm -f "$OUT/$NAME.zip"
  stamp_tree "$STAGE"
  (cd "$OUT" && TZ=UTC ditto -c -k --norsrc --noextattr --keepParent "$NAME" "$NAME.zip")
}
zip_stage

# The line tables, for symbolicating crash reports of exactly these binaries. dsymutil records
# where it found each binary in the dSYM's relocation map (binary-path); that names the build
# folder, so it is rewritten to the same neutral name the debug info uses.
DSYM=()
if [ -d "$BIN/emu-xy.dSYM" ] && [ -d "$BIN/emu-xy-gui.dSYM" ]; then
  find -L "$BIN/emu-xy.dSYM" "$BIN/emu-xy-gui.dSYM" -path '*/Relocations/*' -name '*.yml' -print0 |
    while IFS= read -r -d '' y; do
      python3 -I -c 'import os, sys; p, a = sys.argv[1:]; t = open(p).read()
for d in {a, os.path.realpath(a)}: t = t.replace(d, "/target")
open(p, "w").write(t)' "$y" "$CARGO_TARGET_DIR"
    done
  stamp_tree "$BIN/emu-xy.dSYM/" "$BIN/emu-xy-gui.dSYM/"
  (cd "$BIN" && TZ=UTC zip -qrX "$OUT/$NAME-dSYM.zip" emu-xy.dSYM emu-xy-gui.dSYM)
  DSYM=("$OUT/$NAME-dSYM.zip")
else
  echo "release-macos.sh: no .dSYM beside the binaries; no $NAME-dSYM.zip" >&2
fi

# The gate, before anything leaves the machine (the notary service included). On a hit the
# zip is deleted; the staging folder stays for a look.
gate() {
  if ! check_leaks "$STAGE" "$OUT/$NAME.zip" ${DSYM[@]+"${DSYM[@]}"}; then
    rm -f "$OUT/$NAME.zip"
    echo "release-macos.sh: the release names this machine (above); not releasable" >&2
    exit 1
  fi
}
gate

if [ -n "$NOTARY" ]; then
  if [ "$IDENTITY" = - ]; then
    echo "release-macos.sh: EMU_XY_NOTARY_PROFILE needs a Developer ID EMU_XY_SIGN_IDENTITY" >&2
    exit 1
  fi
  xcrun notarytool submit "$OUT/$NAME.zip" --keychain-profile "$NOTARY" --wait
  xcrun stapler staple "$APP"
  zip_stage
  gate
fi

echo "release-macos.sh: $OUT/$NAME.zip ($(du -h "$OUT/$NAME.zip" | cut -f1 | tr -d ' '))"
if [ "$IDENTITY" = - ]; then
  echo "release-macos.sh: signed ad hoc; on another Mac a downloaded copy must be allowed once (README.txt)"
fi
