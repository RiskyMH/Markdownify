#!/bin/sh
# Print the product version. VERSION at the repo root is the only source.
#
#   scripts/version.sh              # 0.1.0-dev.<sha7>  (development build)
#   scripts/version.sh --release    # 0.1.0             (real release)
#   MARKDOWNIFY_RELEASE=1 scripts/version.sh   # same as --release
#
# The development suffix is the first 7 characters of HEAD. When git is
# unavailable or the tree has no commit, the suffix is "unknown".
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
BASE=$(tr -d '[:space:]' < "$ROOT/VERSION")

RELEASE=${MARKDOWNIFY_RELEASE:-0}
for arg in "$@"; do
  case "$arg" in
    --release) RELEASE=1 ;;
    -h|--help) sed -n '2,9p' "$0"; exit 0 ;;
    *) echo "unknown argument: $arg (want --release)" >&2; exit 2 ;;
  esac
done

if [ "$RELEASE" = 1 ]; then
  printf '%s\n' "$BASE"
  exit 0
fi

SHA=$(git -C "$ROOT" rev-parse --short=7 HEAD 2>/dev/null || true)
[ -n "$SHA" ] || SHA=unknown
printf '%s-dev.%s\n' "$BASE" "$SHA"
