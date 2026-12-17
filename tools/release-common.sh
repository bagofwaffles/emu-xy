# release-common.sh: sourced by tools/release-macos.sh and tools/release-windows.sh (bash).
#
# path_hygiene ROOT TARGET_DIR [EXTRA_RUSTFLAG...]
#   Exports CARGO_ENCODED_RUSTFLAGS so that the paths rustc writes into the binaries (panic
#   locations, file!(), include!() of a build script's OUT_DIR, debug info) name neutral
#   prefixes instead of this machine's folders (docs/release.md, "What the binaries do not
#   contain"):
#     the rustup toolchain's rust-src    /rustc/COMMIT  (what the prebuilt standard library says)
#     RUSTUP_HOME                        /rustup
#     CARGO_HOME (registry, git deps)    /cargo
#     the repository (ROOT)              /emu-xy
#     the target folder (OUT_DIR)        /target
#   rustc applies the last prefix that matches, so the more specific ones come later; the real
#   path of each (symlinks resolved) is mapped too. The scope is `object` (what goes into the
#   binaries and their debug info), so compiler messages keep the real paths. With `--target`,
#   Cargo passes these flags to the target's crates only, not to build scripts and proc macros,
#   which run here and are not shipped. Fails if RUSTFLAGS or CARGO_ENCODED_RUSTFLAGS is already
#   set, rather than silently dropping it.
#
# check_leaks PATH...
#   tools/check-leaks.py over the release files: fails, listing the hits, if any names this
#   machine's user, host or folders.
#
# stamp_tree PATH...
#   Gives everything under PATH HEAD's commit time, for reproducible zips.

path_hygiene() {
  local root=$1 target_dir=$2
  shift 2
  if [ -n "${RUSTFLAGS:-}" ] || [ -n "${CARGO_ENCODED_RUSTFLAGS:-}" ]; then
    echo "release: unset RUSTFLAGS and CARGO_ENCODED_RUSTFLAGS; the release scripts set their own" >&2
    return 1
  fi
  local sysroot commit cargo_home rustup_home
  sysroot=$(rustc --print sysroot)
  commit=$(rustc -vV | sed -n 's/^commit-hash: //p')
  cargo_home=${CARGO_HOME:-$HOME/.cargo}
  rustup_home=${RUSTUP_HOME:-$HOME/.rustup}
  mkdir -p "$target_dir"
  local flags=(--remap-path-scope=object)
  local pairs=(
    "$rustup_home" /rustup
    "$sysroot/lib/rustlib/src/rust" "/rustc/$commit"
    "$cargo_home" /cargo
    "$root" /emu-xy
    "$target_dir" /target
  )
  local i p
  for ((i = 0; i < ${#pairs[@]}; i += 2)); do
    for p in "${pairs[i]}" "$(cd "${pairs[i]}" 2>/dev/null && pwd -P)"; do
      if [ -n "$p" ]; then flags+=("--remap-path-prefix=$p=${pairs[i + 1]}"); fi
    done
  done
  flags+=("$@")
  local IFS=$'\x1f'
  export CARGO_ENCODED_RUSTFLAGS="${flags[*]}"
}

check_leaks() {
  python3 -I "$(dirname "${BASH_SOURCE[0]}")/check-leaks.py" "$@"
}

# stamp_tree PATH...
#   Sets the modification (and access) time of everything under PATH to HEAD's commit time, so
#   that a zip of the same commit is the same file wherever and whenever it is made. Without a
#   commit (a source archive) it leaves the times alone.
stamp_tree() {
  local root t
  root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
  t=$(TZ=UTC git -C "$root" log -1 --format=%cd --date=format-local:%Y%m%d%H%M.%S 2>/dev/null) || return 0
  [ -n "$t" ] || return 0
  find "$@" -exec env TZ=UTC touch -h -t "$t" {} +
}
