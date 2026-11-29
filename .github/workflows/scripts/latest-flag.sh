#!/usr/bin/env bash
# Prints the value for `gh release create --latest=<value>`: `true` or `false`.
#
# Usage: latest-flag.sh TAG CURRENT_LATEST
#
# CURRENT_LATEST is the tag of the Release GitHub marks "Latest" now, or empty when there is none.
# The new Release takes "Latest" unless CURRENT_LATEST is a higher canonical version tag: re-running an
# older failed run (rule c) after a newer release must not move "Latest" back to the older version.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

if [ "$#" -ne 2 ]; then
  echo "usage: latest-flag.sh TAG CURRENT_LATEST" >&2
  exit 2
fi
tag="$1"
current="$2"

is_version() { [ -n "$1" ] && [ "$(printf '%s\n' "$1" | bash "$here/version-tags.sh")" = "$1" ]; }

if ! is_version "$tag"; then
  echo "::error::not a canonical version tag: '${tag}'"
  exit 1
fi

if [ -n "$current" ] && [ "$current" != "$tag" ] && is_version "$current" \
   && [ "$(printf '%s\n%s\n' "$current" "$tag" | sort -V | tail -n 1)" = "$current" ]; then
  echo false
else
  echo true
fi
