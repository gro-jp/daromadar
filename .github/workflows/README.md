# GitHub Actions workflows

This directory holds the three workflows of [spec 11 §8](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md)
(owner decision D11). GitHub runs only the `.yml` files; this README is for people.

| file | runs on | what it does | blocks merging? |
|---|---|---|---|
| [`ci.yml`](ci.yml) | every pull request, every push to `main` | `lint`, `test` (Linux x86_64 and macOS arm64), `coverage`, `integration` (PostgreSQL 16 and 18) | yes: the pull-request gate |
| [`nightly.yml`](nightly.yml) | daily at 04:23 UTC, and by hand | `slow` (slow test tier on both OSes), `integration-full` (integration tier plus `cargo deny check advisories` against a fresh advisory database) | no; a red nightly is fixed in a normal pull request |
| [`release.yml`](release.yml) | every push to `main` | computes the next version, runs the gates, builds four targets, tags `v<version>` and publishes a GitHub Release | no; it runs after the merge |

None of them runs live vendor-CLI tests, spends quota, or uses any secret other than the workflow's own
`GITHUB_TOKEN`.

## Reproducing CI on your machine

| CI job | local command |
|---|---|
| `lint`, `test`, `coverage` together | `cargo xtask verify --ci` |
| `test` only | `RUST_BACKTRACE=0 cargo nextest run --workspace --lib --locked` (CI times this run without backtraces), then `cargo xtask test-budget --max-ms 300 --total-s 0` |
| doctests | `cargo test --workspace --doc --exclude tijori-cli --locked && cargo test -p tijori-cli --doc --locked` |
| `coverage` | `cargo xtask coverage fast` |
| `integration` | set the `DAROMADAR_IT_*` variables of spec 11 §5.3 (for example in `.config/it.env`), then `cargo xtask it-setup` and `cargo xtask coverage-merged-ci` |
| `lint`: release-stamp check | `cargo fetch --locked && cargo xtask set-version --check 0.0.1` (a temporary copy; the checkout keeps `0.0.0`) |
| `lint`: release workflow scripts | `bash .github/workflows/scripts/test.sh` (needs `git`, `jq`; a fake `gh`, no network) |
| `slow` (nightly) | `cargo fetch --locked && cargo nextest run --workspace --lib --profile slow --locked` (the fetch gives the version tests' offline `cargo metadata` every locked crate) |
| everything, the full local gate | `cargo xtask verify --full` |

Install the tools once with `cargo xtask install-tools` (cargo-deny, cargo-llvm-cov, cargo-nextest at the versions
of spec 00 §12, and the Rust 1.94 toolchain for the MSRV check).

`cargo xtask verify --full` stays the gate before a pull request that changes code is merged, even with CI green.
GitHub has no free Intel macOS runners, and CI never runs the live tests.

## How a release works

Every merged pull request is a push to `main`, and every push to `main` starts `release.yml`:

1. **version**: `cargo xtask next-version` reads the existing tags `vA.B.C` (each part 0–99) and prints the next
   one: `v0.0.1` first, then `v0.0.2`, … `v0.0.99`, `v0.1.0`, … Version tags are canonical: no leading zeroes,
   and never `v0.0.0` (the repository's own version). Any other tag, such as a hand-made `v0.01.0`, is ignored
   by every step, and the version job names it in a warning. Before that, three checks run in order:
   - (a) The commit is already covered by a later release (it is the commit of the highest tag or an
     ancestor of it, and has no tag of its own). The run stops, green.
   - (b) The commit already has a version tag and a published GitHub Release. The run stops, green.
   - (c) The commit has a version tag but no published Release, because an earlier run failed after
     pushing the tag. The run reuses that tag and finishes the job.
2. **gates**: `cargo xtask set-version <A.B.C>` stamps the version into the job's own checkout (the repository
   keeps `0.0.0`, which `ci.yml`'s lint job checks; nothing is committed), then `cargo xtask verify --ci` and `cargo xtask verify --release` run.
3. **build**: one job per target. `x86_64-unknown-linux-gnu` builds on `ubuntu-24.04`,
   `aarch64-unknown-linux-gnu` on `ubuntu-24.04-arm`, and `aarch64-apple-darwin` and `x86_64-apple-darwin` on
   `macos-26`. `daromadar-cli` and `tijori-cli` are built in two separate cargo invocations, never one, so
   `tijori-core/reveal` cannot end up in the `daromadar` binary. Native builds check that
   `daromadar --version` and `tijori --version` print the release version. Each target becomes
   `daromadar-<version>-<target>.tar.gz`, with a top-level directory of the same name holding `daromadar`,
   `tijori`, `LICENSE-MIT`, `LICENSE-APACHE` and `README.md`.
4. **publish-release**: first checks whether the Release is already published on the merged commit with all
   five assets. If it is, the job ends green and does nothing; this is the case for a re-run. Otherwise it writes
   `SHA256SUMS` over the four archives, creates the annotated tag `v<version>` on the merged commit (kept as it
   is when it already points there, as in case (c)), deletes any draft Release left by an earlier failed run, and
   runs `gh release create`. The notes hold the title and body of the pull request behind every commit since the
   previous version tag, in merge order, followed by the checksums. The first release has no previous tag. It
   covers every merge after the last specs-only commit `4db4531` (`FIRST_RELEASE_BASE` in `release.yml`),
   which is normally only M0's pull request. A commit without a pull request is listed by its subject. The new
   Release is marked "Latest" unless a higher version is already out. **Write your pull-request title and
   description for release readers.**

Only one release runs at a time (`concurrency: release`, never cancelled). Runs wait in a first-in, first-out
queue (`queue: max`, up to 100 pending), so every push gets its own run and its own release, in merge order. A
re-run of an older run queues behind the newer pushes. It is then skipped by rule (a) or resumed by rule (c),
and it never displaces a newer push.

### When a release run fails

- **Before the tag was pushed** (version, gates, build, or the start of publish-release): no tag exists. Fix the
  cause in a pull request. Its merge releases the same version number, and the notes include the earlier merges.
  For the first release, that means every merge after `4db4531`.
- **After the tag was pushed** (for example `gh release create` failed): open the failed run in the Actions tab
  and re-run it within GitHub's 30-day re-run window. A re-run waits in the queue behind any release runs
  already pending.
  - **Re-run all jobs** always works within that window. It rebuilds everything: rule (b) ends a run whose
    Release is already published green, and rule (c) picks up the existing tag and publishes.
  - **Re-run failed jobs** is quicker, because only publish-release runs again, but it works only while the
    first attempt's build artifacts exist. They are kept for 30 days (`retention-days: 30`), as long as the
    re-run window. If they are gone, the job fails with "artifacts expired or missing: use Re-run all jobs". If
    the Release is already published with all five assets, the job's first step ends it green.

  Either way the tag step sees that `v<version>` already points at the merged commit, keeps it, and the missing
  Release is created. If the tag points at a different commit, the run fails with an error instead of moving it.
  Re-running an older failed run after a newer release creates the older Release without taking "Latest".
  Never delete or move a version tag by hand.

To check a downloaded archive, run `sha256sum --check --ignore-missing SHA256SUMS` (Linux) or
`shasum -a 256 --check --ignore-missing SHA256SUMS` (macOS) in the download directory.

## Maintenance rules

- **Actions are pinned by full commit SHA**, with the release tag as a trailing comment
  (`uses: actions/checkout@<40-hex sha> # v7.0.1`). To update a pin, resolve the tag to its commit and replace
  every occurrence in all three files:

  ```bash
  curl -s https://api.github.com/repos/actions/checkout/git/refs/tags/v7.0.1
  # "object.type" is "commit": its "sha" is the pin. If it is "tag" (an annotated tag), fetch
  # https://api.github.com/repos/actions/checkout/git/tags/<that sha> and use its "object.sha".
  ```

  Only official or widely used actions are allowed. At M0 the workflows use `actions/checkout`, `actions/cache`,
  `actions/upload-artifact` and `actions/download-artifact`. The Rust toolchain comes from `rust-toolchain.toml`
  through the runner's preinstalled `rustup`. The cargo tools come from `cargo xtask install-tools`.
- **Service images** (`postgres`, `valkey`, `qdrant`, `clickhouse`) use the tags of spec 10's compose file.
  `ci.yml` and `nightly.yml` must list the same images. Once `deploy/compose.yaml` exists,
  `cargo xtask ci-images --check` fails when they differ.
- **Runner labels are explicit** (probe CI-1, checked 2026-11-29: `macos-latest` was macOS 26 arm64 and
  `ubuntu-latest` was Ubuntu 26.04 x64). The `test`, `slow` and `build` jobs check `uname -m` against their expected
  architecture, so a label that moves to different hardware fails loudly instead of building the wrong thing.
  Linux jobs use `ubuntu-24.04`, the same release as the arm64 runner `ubuntu-24.04-arm`, so both Linux archives
  need the same glibc.
- **Caches**: each job caches `~/.cargo/registry`, `~/.cargo/git` and `target/`, keyed by OS, architecture,
  job and `hashFiles('Cargo.lock')`, and caches the three cargo tool binaries keyed by `xtask/src/tools.rs`.
  The cargo-deny advisory database is never cached.
- **Shell steps** run under `bash` with `-e -o pipefail` (GitHub's default for `shell: bash`). Multi-line
  scripts start with `set -euo pipefail`. Values from `${{ … }}` expressions reach scripts through `env:`,
  never by pasting them into the script text. Release logic that needs tests lives in [`scripts/`](scripts)
  (GitHub does not read workflows from subdirectories), and `scripts/test.sh` tests it in `ci.yml`'s lint job.
- **Untrusted text never reaches the log.** The runner reads every stdout and stderr line of a step for
  workflow commands (`::set-env …`, `::add-mask::…`, and others). Text from the GitHub API (pull-request
  titles and bodies, commit messages) must therefore never be printed by a step. It goes only into files,
  `$GITHUB_STEP_SUMMARY` (Markdown, not parsed for commands) or `--notes-file`. `scripts/release-notes.sh`
  follows this rule, and `scripts/test.sh` checks it with a pull-request body full of such commands.
- **Permissions**: `ci.yml` and `nightly.yml` are read-only (`contents: read`). `release.yml` is read-only at
  the workflow level too; only its `publish-release` job gets `contents: write` (push the tag, create the
  Release) and `pull-requests: read` (the notes). The `version`, `gates` and `build` jobs run code from every
  dependency (build scripts, proc macros, tests), so their token can read but never push. Only the publish job
  keeps git credentials in its checkout, and it compiles nothing.
