#!/usr/bin/env bash
# Writes the release notes (spec 11 §8.2 step 6) to a file.
#
# Usage: release-notes.sh TAG SHA FIRST_RELEASE_BASE SUMS_FILE NOTES_FILE
#
# Run inside the repository with all history and tags, with `gh` authenticated (GH_TOKEN) and
# GITHUB_REPOSITORY set. The notes list the title and body of the pull request behind every commit of
# release-commits.sh, in merge order (a commit without a pull request is listed by its subject), then the
# checksums of SUMS_FILE.
#
# Pull-request titles and bodies and commit messages are untrusted: a line such as `::add-mask::x` or
# `::set-env ...` printed to a step's stdout or stderr would be run as a workflow command. They are only
# ever written to NOTES_FILE. This script prints one fixed status line and nothing taken from them.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

if [ "$#" -ne 5 ]; then
  echo "usage: release-notes.sh TAG SHA FIRST_RELEASE_BASE SUMS_FILE NOTES_FILE" >&2
  exit 2
fi
tag="$1"
sha="$2"
base="$3"
sums="$4"
notes="$5"

: "${GITHUB_REPOSITORY:?GITHUB_REPOSITORY must be set (owner/repo)}"

list="$(bash "$here/release-commits.sh" "$tag" "$sha" "$base")"
range="${list%%$'\n'*}"
commits="${list#*$'\n'}"

{
  printf '# %s\n\n' "$tag"
  printf 'daromadar is pre-alpha (see README.md). Pull requests merged into main (%s), in merge order.\n\n' "$range"
  printf '## Pull requests\n\n'
} > "$notes"

count=0
for commit in $commits; do
  pulls="$(gh api "repos/${GITHUB_REPOSITORY}/commits/${commit}/pulls")"
  pr="$(printf '%s' "$pulls" | jq -c --arg c "$commit" \
        '[.[] | select(.merged_at != null)] | ((map(select(.merge_commit_sha == $c)) + .) | first) // empty')"
  if [ -n "$pr" ]; then
    printf '%s' "$pr" | jq -r '"### \(.title) (#\(.number))\n\n\((.body // "") | gsub("\r"; ""))\n"' >> "$notes"
  else
    git log -1 --format='### %s (%h)%n' "$commit" >> "$notes"
  fi
  count=$((count + 1))
done

# Quoted heredocs: the backticks are Markdown, never command substitution.
{
  cat <<'EOF'
## Artifacts

Each archive holds `daromadar`, `tijori`, `LICENSE-MIT`, `LICENSE-APACHE` and `README.md`.

```text
EOF
  cat "$sums"
  cat <<'EOF'
```

Check a download with `sha256sum --check --ignore-missing SHA256SUMS` (Linux) or
`shasum -a 256 --check --ignore-missing SHA256SUMS` (macOS).
EOF
} >> "$notes"

echo "release notes for ${tag}: ${count} commit(s), ${range}"
