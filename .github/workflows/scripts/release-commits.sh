#!/usr/bin/env bash
# Lists the commits on `main` that a release covers (spec 11 §8.2 step 6).
#
# Usage: release-commits.sh TAG SHA FIRST_RELEASE_BASE
#
# Run inside the repository with all history and tags. Prints the range label on the first line
# ("since vX.Y.Z" or "first release"), then one commit per line, oldest first, following first parents:
# - With a previous version tag (the highest canonical version tag below TAG; see version-tags.sh), the
#   commits after it up to SHA.
# - Without one (the first release), the commits after FIRST_RELEASE_BASE up to SHA. FIRST_RELEASE_BASE is
#   the last specs-only commit of `main`, an exclusive bound; it must be an ancestor of SHA. Every merge
#   after it is released, so a run that failed before its tag push is covered by the next release.
# Fails when the range is empty: a run never publishes a release that covers no merge.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

if [ "$#" -ne 3 ]; then
  echo "usage: release-commits.sh TAG SHA FIRST_RELEASE_BASE" >&2
  exit 2
fi
tag="$1"
sha="$2"
base="$3"

: "${VERSION_TAG_RE:?VERSION_TAG_RE must be set (see the env block of release.yml)}"
if [ "$(printf '%s\n' "$tag" | bash "$here/version-tags.sh")" != "$tag" ]; then
  echo "::error::not a canonical version tag: '${tag}'"
  exit 1
fi

# The previous version tag: the highest canonical version tag below TAG.
prev="$( { git tag --list | bash "$here/version-tags.sh"; printf '%s\n' "$tag"; } \
         | sort -uV | awk -v t="$tag" '$0 == t { print p; exit } { p = $0 }')"

if [ -n "$prev" ]; then
  range="since ${prev}"
  commits="$(git log --first-parent --reverse --format=%H "${prev}..${sha}")"
else
  if ! git merge-base --is-ancestor "$base" "$sha" 2> /dev/null; then
    echo "::error::FIRST_RELEASE_BASE ${base} is not an ancestor of ${sha}"
    exit 1
  fi
  range="first release"
  commits="$(git log --first-parent --reverse --format=%H "${base}..${sha}")"
fi

if [ -z "$commits" ]; then
  echo "::error::no commits to release for ${tag} (${range}) at ${sha}"
  exit 1
fi

printf '%s\n%s\n' "$range" "$commits"
