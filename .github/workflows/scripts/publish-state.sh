#!/usr/bin/env bash
# Decides whether the publish-release job still has work to do (step `state` of release.yml).
#
# Usage: publish-state.sh TAG SHA VERSION
#
# Run inside the repository (with an `origin` remote in CI), with `gh` authenticated (GH_TOKEN, GH_REPO),
# GITHUB_OUTPUT set and RELEASE_TARGETS listing the four build targets. Writes `done=true` or `done=false`
# to GITHUB_OUTPUT:
# - TAG points at another commit than SHA: error, exit 1 (a version tag is never moved).
# - TAG does not exist yet, or has no Release, or only a draft one: done=false (the job tags and publishes).
# - TAG points at SHA and a published Release holds exactly the four archives of VERSION and SHA256SUMS:
#   done=true, nothing to do. A "Re-run failed jobs" of a run whose Release is already out ends green,
#   even after the build artifacts have expired.
# - A published Release with any other set of assets: error naming the missing or extra assets, exit 1.
set -euo pipefail

if [ "$#" -ne 3 ]; then
  echo "usage: publish-state.sh TAG SHA VERSION" >&2
  exit 2
fi
tag="$1"
sha="$2"
version="$3"

: "${GITHUB_OUTPUT:?GITHUB_OUTPUT must be set}"
: "${RELEASE_TARGETS:?RELEASE_TARGETS must be set (see the env block of release.yml)}"

emit_done() { printf 'done=%s\n' "$1" >> "$GITHUB_OUTPUT"; }
summary() { printf '%s\n' "$1" >> "${GITHUB_STEP_SUMMARY:-/dev/null}"; echo "$1"; }

# The remote tag is the truth (an earlier attempt of this run may have pushed it).
git fetch --force origin "refs/tags/${tag}:refs/tags/${tag}" 2> /dev/null || true
existing="$(git rev-parse -q --verify "refs/tags/${tag}^{commit}" || true)"
if [ -z "$existing" ]; then
  echo "${tag} does not exist yet: tag and publish"
  emit_done false
  exit 0
fi
if [ "$existing" != "$sha" ]; then
  echo "::error::${tag} already exists on ${existing}, not on ${sha}; never move a version tag (see .github/workflows/README.md)"
  exit 1
fi

err_file="$(mktemp)"
trap 'rm -f "$err_file"' EXIT
if ! view="$(gh release view "$tag" --json isDraft,assets 2> "$err_file")"; then
  if grep -qi 'release not found' "$err_file"; then
    echo "${tag} points at ${sha} and has no Release yet: publish"
    emit_done false
    exit 0
  fi
  cat "$err_file" >&2
  echo "::error::could not query the GitHub Release for ${tag}"
  exit 1
fi

if [ "$(printf '%s' "$view" | jq -r '.isDraft')" = "true" ]; then
  echo "${tag} has only a draft Release: replace it"
  emit_done false
  exit 0
fi

expected="$( { for target in $RELEASE_TARGETS; do
                 printf 'daromadar-%s-%s.tar.gz\n' "$version" "$target"
               done
               printf 'SHA256SUMS\n'; } | LC_ALL=C sort)"
# Asset names are shown only after replacing anything outside a safe set of characters.
actual="$(printf '%s' "$view" | jq -r '.assets[].name' | tr -c 'A-Za-z0-9._+\n-' '?' | LC_ALL=C sort)"

if [ "$expected" = "$actual" ]; then
  summary "${tag} is already published on ${sha} with all five assets; nothing to do."
  emit_done true
  exit 0
fi

missing="$(LC_ALL=C comm -23 <(printf '%s\n' "$expected") <(printf '%s\n' "$actual") | paste -s -d ' ' -)"
extra="$(LC_ALL=C comm -13 <(printf '%s\n' "$expected") <(printf '%s\n' "$actual") | paste -s -d ' ' -)"
echo "::error::${tag} has a published Release with the wrong assets (missing: ${missing:-none}; extra: ${extra:-none}); fix it by hand, never delete a published Release"
exit 1
