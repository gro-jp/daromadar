#!/usr/bin/env bash
# Tests for the release workflow: its scripts (in throwaway git repositories, with a fake `gh` on PATH)
# and static checks on release.yml and README.md. ci.yml's lint job runs it; locally:
#
#   bash .github/workflows/scripts/test.sh
#
# Needs bash (3.2 or later), git, jq, awk and `sort -V`. Uses no network and no GitHub token.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
workflows="$(dirname "$here")"
release_yml="${workflows}/release.yml"
readme="${workflows}/README.md"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

failures=0
pass() { printf 'ok - %s\n' "$1"; }
fail() { printf 'not ok - %s\n' "$1"; failures=$((failures + 1)); }
# expect_eq NAME EXPECTED ACTUAL
expect_eq() {
  if [ "$2" = "$3" ]; then
    pass "$1"
  else
    fail "$1"
    printf '  expected: %s\n  actual:   %s\n' "$(printf '%s' "$2" | tr '\n' '|')" "$(printf '%s' "$3" | tr '\n' '|')"
  fi
}

# A workflow-level env value of release.yml, written there as `  NAME: '<value>'`.
yaml_env() { sed -n "s/^  $1: '\\(.*\\)'\$/\\1/p" "$release_yml" | head -n 1; }

VERSION_TAG_RE="$(yaml_env VERSION_TAG_RE)"
RELEASE_TARGETS="$(yaml_env RELEASE_TARGETS)"
FIRST_RELEASE_BASE="$(yaml_env FIRST_RELEASE_BASE)"
export VERSION_TAG_RE RELEASE_TARGETS

# Git without the user's or the system's configuration (no signing, no hooks, fixed identity).
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
export GIT_AUTHOR_NAME=test GIT_AUTHOR_EMAIL=test@example.invalid
export GIT_COMMITTER_NAME=test GIT_COMMITTER_EMAIL=test@example.invalid

# A fake `gh` that answers only the calls the scripts make:
#   gh release view TAG --json ...   FAKE_GH_RELEASE: unset or "none" (not found), "error", or a JSON file
#   gh api repos/O/R/commits/SHA/pulls   FAKE_GH_PULLS/SHA.json, or [] when that file does not exist
mkdir -p "${tmp}/bin"
cat > "${tmp}/bin/gh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
case "$1 ${2-}" in
  "release view")
    case "${FAKE_GH_RELEASE:-none}" in
      none) echo 'release not found' >&2; exit 1 ;;
      error) echo 'HTTP 502: Bad Gateway (https://api.github.com/)' >&2; exit 1 ;;
      *) cat "$FAKE_GH_RELEASE" ;;
    esac
    ;;
  "api "*/pulls)
    sha="${2%/pulls}"
    sha="${sha##*/}"
    if [ -f "${FAKE_GH_PULLS:-/nonexistent}/${sha}.json" ]; then cat "${FAKE_GH_PULLS}/${sha}.json"; else echo '[]'; fi
    ;;
  *) echo "fake gh: unexpected call: $*" >&2; exit 99 ;;
esac
EOF
chmod +x "${tmp}/bin/gh"
export PATH="${tmp}/bin:${PATH}"

# new_repo DIR: a `main` of five first-parent commits; sets base, m0, fix, fix2, fix3.
new_repo() {
  git init -q -b main "$1"
  base="$(commit_in "$1" "specs: round-2 (#1)")"
  m0="$(commit_in "$1" "M0: scaffold and gates (#2)")"
  fix="$(commit_in "$1" "fix: a bug (#3)")"
  fix2="$(commit_in "$1" "fix: another bug (#4)")"
  fix3="$(commit_in "$1" "fix: a third bug (#5)")"
}
commit_in() { git -C "$1" commit -q --allow-empty -m "$2" && git -C "$1" rev-parse HEAD; }
tag_in() { git -C "$1" tag -a "$2" -m "$2" "$3"; }

# ---------------------------------------------------------------------------------------------------
# version-tags.sh: canonical tags only, v0.0.0 never, warnings name the ignored look-alikes.
# ---------------------------------------------------------------------------------------------------
vt_out="$(printf '%s\n' v0.0.99 v0.01.0 v0.1.0 v0.0.0 v1.2 release-x v0.0.1 v0.0.1 \
          | bash "${here}/version-tags.sh" --warn 2> "${tmp}/vt.err")"
expect_eq "version-tags: keeps canonical tags, sorted and unique" "$(printf 'v0.0.1\nv0.0.99\nv0.1.0')" "$vt_out"
expect_eq "version-tags: warns about v0.01.0 and v0.0.0 only" \
  "$(printf '%s\n' \
     '::warning::ignoring tag v0.01.0: version tags have no leading zeroes and are never v0.0.0' \
     '::warning::ignoring tag v0.0.0: version tags have no leading zeroes and are never v0.0.0')" \
  "$(cat "${tmp}/vt.err")"
expect_eq "version-tags: empty input gives empty output" "" "$(printf '' | bash "${here}/version-tags.sh")"
for bad in v00.0.1 v0.0.100 v0.0.01 v1.0 V0.0.1; do
  expect_eq "version-tags: rejects ${bad}" "" "$(printf '%s\n' "$bad" | bash "${here}/version-tags.sh")"
done

# ---------------------------------------------------------------------------------------------------
# release-commits.sh: the range of the first and of later releases (finding CX-3, AG-1.2).
# ---------------------------------------------------------------------------------------------------
rc() { (cd "$repo" && bash "${here}/release-commits.sh" "$@"); }

repo="${tmp}/commits"
new_repo "$repo"
expect_eq "release-commits: first release at a later fix lists M0 then the fix" \
  "$(printf 'first release\n%s\n%s' "$m0" "$fix")" "$(rc v0.0.1 "$fix" "$base")"
expect_eq "release-commits: first release at M0 lists only M0" \
  "$(printf 'first release\n%s' "$m0")" "$(rc v0.0.1 "$m0" "$base")"
if rc v0.0.1 "$base" "$m0" > /dev/null 2>&1; then
  fail "release-commits: a base that is not an ancestor fails"
else
  pass "release-commits: a base that is not an ancestor fails"
fi
if rc v0.0.1 "$base" "$base" > /dev/null 2>&1; then
  fail "release-commits: an empty range fails"
else
  pass "release-commits: an empty range fails"
fi
if rc v0.01.0 "$fix" "$base" > /dev/null 2>&1; then
  fail "release-commits: a non-canonical TAG fails"
else
  pass "release-commits: a non-canonical TAG fails"
fi
tag_in "$repo" v0.0.1 "$m0"
expect_eq "release-commits: the next release lists only the commits after the previous tag" \
  "$(printf 'since v0.0.1\n%s' "$fix")" "$(rc v0.0.2 "$fix" "$base")"
# Non-canonical tags never become the previous tag (with them, GNU `sort -uV` may drop v0.1.0 as equal).
tag_in "$repo" v0.0.99 "$fix"
tag_in "$repo" v0.01.0 "$fix2"
tag_in "$repo" v0.0.0 "$fix2"
expect_eq "release-commits: v0.01.0 and v0.0.0 are ignored; the previous tag is v0.0.99" \
  "$(printf 'since v0.0.99\n%s\n%s' "$fix2" "$fix3")" "$(rc v0.1.0 "$fix3" "$base")"

# ---------------------------------------------------------------------------------------------------
# release-notes.sh: untrusted pull-request text never reaches stdout or stderr (finding CX-4).
# ---------------------------------------------------------------------------------------------------
repo="${tmp}/notes"
new_repo "$repo"
export FAKE_GH_PULLS="${tmp}/pulls"
mkdir -p "$FAKE_GH_PULLS"
jq -n --arg sha "$m0" '[{
    number: 2,
    title: "M0: scaffold and gates",
    body: "Docs:\r\n::set-env name=X::y\r\n::add-path::/x\r\n::add-mask::v0\r\n",
    merged_at: "2026-11-30T00:00:00Z",
    merge_commit_sha: $sha
  }]' > "${FAKE_GH_PULLS}/${m0}.json"
printf 'abc  daromadar-0.0.1-x86_64-unknown-linux-gnu.tar.gz\n' > "${tmp}/SHA256SUMS"
if (cd "$repo" && GITHUB_REPOSITORY=owner/repo bash "${here}/release-notes.sh" \
      v0.0.1 "$fix" "$base" "${tmp}/SHA256SUMS" "${tmp}/notes.md") > "${tmp}/notes.log" 2>&1; then
  pass "release-notes: writes the notes"
else
  fail "release-notes: writes the notes"
  cat "${tmp}/notes.log"
fi
if grep -q '^::' "${tmp}/notes.log"; then
  fail "release-notes: no workflow command on stdout or stderr"
  grep '^::' "${tmp}/notes.log" | sed 's/^/  /'
else
  pass "release-notes: no workflow command on stdout or stderr"
fi
notes_text="$(cat "${tmp}/notes.md" 2> /dev/null || true)"
case "$notes_text" in
  *"### M0: scaffold and gates (#2)"*"::set-env name=X::y"*"### fix: a bug ("*"abc  daromadar-0.0.1"*)
    pass "release-notes: the file holds the pull request, the commit without one and the checksums" ;;
  *) fail "release-notes: the file holds the pull request, the commit without one and the checksums" ;;
esac
unset FAKE_GH_PULLS

# ---------------------------------------------------------------------------------------------------
# publish-state.sh: a re-run of an already-published Release has nothing to do (finding CX-2).
# ---------------------------------------------------------------------------------------------------
repo="${tmp}/state"
new_repo "$repo"
tag_in "$repo" v0.0.1 "$m0"
assets_json() {  # assets_json IS_DRAFT NAME...
  local draft="$1"
  shift
  printf '%s\n' "$@" | jq -R . | jq -s --argjson d "$draft" '{isDraft: $d, assets: map({name: .})}'
}
all_assets=()
for target in $RELEASE_TARGETS; do all_assets+=("daromadar-0.0.1-${target}.tar.gz"); done
all_assets+=(SHA256SUMS)
assets_json false "${all_assets[@]}" > "${tmp}/published.json"
assets_json true "${all_assets[@]}" > "${tmp}/draft.json"
assets_json false "${all_assets[@]:1}" "notes.txt" > "${tmp}/partial.json"

# state CASE-NAME EXPECTED-EXIT EXPECTED-DONE FAKE_GH_RELEASE TAG SHA
state() {
  local out="${tmp}/out-$$-${RANDOM}" code=0
  : > "$out"
  (cd "$repo" && FAKE_GH_RELEASE="$4" GITHUB_OUTPUT="$out" GITHUB_STEP_SUMMARY=/dev/null \
     bash "${here}/publish-state.sh" "$5" "$6" 0.0.1) > "${tmp}/state.log" 2>&1 || code=$?
  expect_eq "publish-state: ${1}: exit code" "$2" "$code"
  expect_eq "publish-state: ${1}: output" "$3" "$(cat "$out")"
}
state "published with all assets, tag on SHA" 0 "done=true" "${tmp}/published.json" v0.0.1 "$m0"
state "draft Release" 0 "done=false" "${tmp}/draft.json" v0.0.1 "$m0"
state "no Release" 0 "done=false" none v0.0.1 "$m0"
state "no tag yet" 0 "done=false" "${tmp}/published.json" v0.0.2 "$fix"
state "tag on another commit" 1 "" "${tmp}/published.json" v0.0.1 "$fix"
state "API error" 1 "" error v0.0.1 "$m0"
state "published with the wrong assets" 1 "" "${tmp}/partial.json" v0.0.1 "$m0"
case "$(cat "${tmp}/state.log")" in
  *"missing: daromadar-0.0.1-x86_64-unknown-linux-gnu.tar.gz; extra: notes.txt"*)
    pass "publish-state: names the missing and extra assets" ;;
  *) fail "publish-state: names the missing and extra assets"; cat "${tmp}/state.log" ;;
esac

# ---------------------------------------------------------------------------------------------------
# latest-flag.sh: an older Release never takes "Latest" from a newer one (finding AG-1.1).
# ---------------------------------------------------------------------------------------------------
while read -r tag current want; do
  [ "$current" = "-" ] && current=""
  expect_eq "latest-flag: ${tag} with latest '${current}'" "$want" "$(bash "${here}/latest-flag.sh" "$tag" "$current")"
done <<'EOF'
v0.0.1 v0.0.2 false
v0.0.9 v0.0.10 false
v0.0.2 v0.0.1 true
v0.1.0 v0.0.99 true
v0.0.1 - true
v0.0.3 v0.0.3 true
v0.0.3 nightly true
EOF

# ---------------------------------------------------------------------------------------------------
# Static checks on release.yml and README.md.
# ---------------------------------------------------------------------------------------------------
expect_eq "release.yml: VERSION_TAG_RE is the canonical pattern" \
  '^v(0|[1-9][0-9]?)\.(0|[1-9][0-9]?)\.(0|[1-9][0-9]?)$' "$VERSION_TAG_RE"

if printf '%s\n' "$FIRST_RELEASE_BASE" | grep -Eq '^[0-9a-f]{40}$'; then
  pass "release.yml: FIRST_RELEASE_BASE is a full commit SHA"
else
  fail "release.yml: FIRST_RELEASE_BASE is a full commit SHA"
fi

matrix_targets="$(sed -n 's/^          - target: \([A-Za-z0-9_-]*\)$/\1/p' "$release_yml" | paste -s -d ' ' -)"
expect_eq "release.yml: RELEASE_TARGETS equals the build matrix" "$matrix_targets" "$RELEASE_TARGETS"

# Concurrency: FIFO queue, never cancelled (finding CX-1).
concurrency="$(awk '/^concurrency:/ { on = 1; next } on && /^[^ #]/ { exit } on && /^  [a-z]/ { print }' "$release_yml")"
expect_eq "release.yml: concurrency queues every run" \
  "$(printf '  group: release\n  cancel-in-progress: false\n  queue: max')" "$concurrency"

# Artifacts outlive the 30-day re-run window (finding CX-2).
retention="$(sed -n 's/^ *retention-days: *\([0-9]*\) *$/\1/p' "$release_yml")"
if [ -n "$retention" ] && ! printf '%s\n' "$retention" | awk '$1 < 30 { bad = 1 } END { exit !bad }'; then
  pass "release.yml: every retention-days is at least 30"
else
  fail "release.yml: every retention-days is at least 30 (found: $(printf '%s' "$retention" | tr '\n' ' '))"
fi
build_retention="$(printf '%s\n' "$retention" | head -n 1)"
header="$(awk '/^name:/ { exit } { print }' "$release_yml")"
for doc in header readme; do
  if [ "$doc" = header ]; then text="$header"; else text="$(cat "$readme")"; fi
  case "$text" in
    *"30-day re-run window"*) pass "${doc}: names GitHub's 30-day re-run window" ;;
    *) fail "${doc}: names GitHub's 30-day re-run window" ;;
  esac
  case "$text" in
    *"retention-days: ${build_retention}"*) pass "${doc}: names the build artifacts' retention-days: ${build_retention}" ;;
    *) fail "${doc}: names the build artifacts' retention-days: ${build_retention}" ;;
  esac
done

# Every step of publish-release after `state` is skipped when the Release is already out (finding CX-2).
unguarded="$(awk -v guard="if: steps.state.outputs.done != 'true'" '
  function close_step() { if (in_step && after_state && !guarded) print step }
  /^  [A-Za-z0-9_-]+:[[:space:]]*$/ { close_step(); in_step = 0; in_job = ($0 ~ /^  publish-release:/); next }
  !in_job { next }
  /^      - name:/ { close_step(); in_step = 1; guarded = 0; after_state = seen_state; step = $0; next }
  /^        id: state[[:space:]]*$/ { seen_state = 1 }
  { line = $0; sub(/^[[:space:]]+/, "", line); sub(/[[:space:]]+$/, "", line); if (line == guard) guarded = 1 }
  END { close_step(); if (!seen_state) print "no step with id: state" }
' "$release_yml")"
expect_eq "release.yml: every publish-release step after state is guarded" "" "$unguarded"

# Every `gh release create` sets --latest explicitly (finding AG-1.1). Joins backslash continuations.
creates="$(awk '{ if (sub(/\\$/, "")) { buf = buf $0; next } print buf $0; buf = "" }' "$release_yml" \
           | grep 'gh release create' || true)"
if [ -n "$creates" ] && ! printf '%s\n' "$creates" | grep -v -- '--latest=' > /dev/null; then
  pass "release.yml: every gh release create passes --latest="
else
  fail "release.yml: every gh release create passes --latest="
fi

# The notes file is never printed to the log (finding CX-4): a `cat` of it must be redirected.
# shellcheck disable=SC2016  # the single-quoted `$notes` is the literal text searched for
printed="$(grep -nE 'cat[[:space:]]+"?(\$notes|\$\{notes\}|\$\{?RUNNER_TEMP\}?/notes\.md)"?' \
             "$release_yml" "$here"/*.sh | grep -v '>' | grep -v "^${here}/test.sh:" || true)"
expect_eq "release.yml and scripts: the notes file is never printed to stdout" "" "$printed"

echo
if [ "$failures" -ne 0 ]; then
  echo "${failures} check(s) failed"
  exit 1
fi
echo "all checks passed"
