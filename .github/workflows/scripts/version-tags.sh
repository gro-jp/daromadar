#!/usr/bin/env bash
# Filters the version tags (spec 00 §4.1) out of a list of tag names.
#
# Usage: version-tags.sh [--warn] < tag-names
#
# Reads one tag name per line on stdin and prints the canonical version tags, sorted by version
# (`sort -uV`). A canonical version tag matches VERSION_TAG_RE (release.yml): vA.B.C, each part 0-99
# without leading zeroes, and it is never v0.0.0 (the version the repository itself holds). Any other
# tag is ignored, so a hand-made `v0.01.0` or `v0.0.0` never drives the release rules, the `--version`
# check or the notes range.
#
# With --warn, a `::warning::` names every tag that looks like a version (v<digits>.<digits>.<digits>)
# but is not canonical. Only such digit-and-dot names are ever printed, so a tag name cannot inject a
# workflow command. Warnings go to stderr; stdout carries only the filtered list.
set -euo pipefail

: "${VERSION_TAG_RE:?VERSION_TAG_RE must be set (see the env block of release.yml)}"

warn=false
case "${1-}" in
  --warn) warn=true ;;
  "") ;;
  *)
    echo "usage: version-tags.sh [--warn] < tag-names" >&2
    exit 2
    ;;
esac

is_canonical() {
  [ "$1" != "v0.0.0" ] && printf '%s\n' "$1" | grep -Eq "$VERSION_TAG_RE"
}

tags="$(cat)"

if "$warn"; then
  printf '%s\n' "$tags" | { grep -E '^v[0-9]+\.[0-9]+\.[0-9]+$' || true; } | while IFS= read -r tag; do
    if ! is_canonical "$tag"; then
      echo "::warning::ignoring tag ${tag}: version tags have no leading zeroes and are never v0.0.0" >&2
    fi
  done
fi

printf '%s\n' "$tags" | { grep -E "$VERSION_TAG_RE" || true; } | { grep -vx 'v0\.0\.0' || true; } | sort -uV
