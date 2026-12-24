#!/bin/bash
# wiki-publish.sh [--push]: make the GitHub wiki the same as the pages in wiki/.
#
# Without --push it only shows what would change. The wiki's own repository exists once its first
# page has been saved on the website. The commit uses this repository's user.name and user.email.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
ORIGIN=$(git -C "$ROOT" remote get-url origin)
URL=${EMU_XY_WIKI_URL:-${ORIGIN%.git}.wiki.git}
case "${1:-}" in
  "") PUSH= ;;
  --push) PUSH=1 ;;
  *) echo "usage: tools/wiki-publish.sh [--push]" >&2; exit 2 ;;
esac

python3 -I "$ROOT/tools/check-leaks.py" "$ROOT"/wiki/*.md

WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
git clone --quiet "$URL" "$WORK/wiki"
cd "$WORK/wiki"
git ls-files -z '*.md' | xargs -0 rm -f
cp "$ROOT"/wiki/*.md .
git add --all
if git diff --cached --quiet; then echo "The wiki is up to date."; exit 0; fi
git diff --cached --stat
if [ -z "$PUSH" ]; then echo "Nothing was published. Add --push to publish."; exit 0; fi

git config user.name "$(git -C "$ROOT" config user.name)"
git config user.email "$(git -C "$ROOT" config user.email)"
TZ=UTC git commit --quiet -m "wiki: the pages of the repository's wiki folder"
git push --quiet origin HEAD
echo "Published."
