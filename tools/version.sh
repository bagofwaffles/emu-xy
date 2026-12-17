#!/bin/bash
# version.sh [REV]: print the version a build of REV (default HEAD) shows, MAJOR.MINOR.N, from
# git alone, without building (CONTRIBUTING.md "Versions"). It follows crates/host/build.rs: the
# workspace's `version = ` line, plus the number of commits from the line's base to REV, the base
# being the tag vMAJOR.MINOR.PATCH when it exists, otherwise the last commit that changed that
# line in Cargo.toml. A release of REV is tagged v + this.
#
# Where build.rs falls back to the plain Cargo.toml version (a shallow clone, no git history),
# this fails instead, so a caller never takes the fallback for a derived version.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
REV=${1:-HEAD}
g() { git -C "$ROOT" "$@"; }

if [ "$(g rev-parse --is-shallow-repository 2>/dev/null)" != false ]; then
  echo "version.sh: not a full git checkout (shallow or no git); the version cannot be derived" >&2
  exit 1
fi
commit=$(g rev-parse --verify --quiet "$REV^{commit}") || {
  echo "version.sh: no commit $REV" >&2
  exit 1
}
version=$(g show "$commit:Cargo.toml" | sed -n 's/^version = "\([^"]*\)".*/\1/p' | head -1)
if [ -z "$version" ]; then echo "version.sh: no version line in Cargo.toml at $REV" >&2; exit 1; fi
base=$(g rev-parse --verify --quiet "refs/tags/v$version^{commit}" ||
  g log -1 --format=%H -G '^version = "' "$commit" -- Cargo.toml)
if [ -z "$base" ]; then echo "version.sh: no base for the $version line" >&2; exit 1; fi
n=$(g rev-list --count "$base..$commit")
IFS=. read -r major minor patch <<<"$version"
patch=${patch%%[-+]*}
echo "$major.$minor.$((patch + n))"
