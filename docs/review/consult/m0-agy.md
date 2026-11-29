**Recommendation: `merge after listed fixes`.** M0 builds cleanly on Rust 1.100.1 and MSRV 1.94, passes `cargo fmt`, `cargo clippy`, `cargo deny`, fast/slow unit tests, doctests, `xtask` static checks, and `Fast95` coverage (`98.80%` on `daromadar-types`), with no untrusted-input injection flaws in its GitHub Actions workflows. However, two gate bypasses (`xtask dag` R2 and `xtask coverage` merged/ratchet evaluation) and nine major defects/conformance gaps across `release.yml`, `xtask`, `daromadar-types::paths`, `deny.toml`, and `clippy.toml` can corrupt release metadata or let violating PRs pass gates and should be fixed before merging PR #2.

---

## Part 1 — Defects (Blockers and Majors Only)

### Priority 1 — `.github/workflows/release.yml` and `ci.yml`

#### 1.1 [Major] `.github/workflows/release.yml:462-469` — Resuming an older failed tag under Rule (c) steals GitHub's `Latest` release pointer
- **Bug:** Rule (c) (`release.yml:15-20, 122-140`) supports re-running a failed `release.yml` run after its annotated tag was pushed (`line 444`). Step `Create the GitHub Release` (`lines 465-469`) calls `gh release create "$TAG"` with no `--latest` flag; GitHub's REST API defaults `make_latest` to `"true"`, unconditionally marking the newly created release `Latest`.
- **Failing scenario:** Commit `C1` pushes `v0.0.1` (`line 444`) and fails in `gh release create` (`line 465`). Commit `C2` merges next and publishes `v0.0.2` (`Latest`). Operator re-runs `C1`'s failed workflow per `.github/workflows/README.md` → `gh release create "v0.0.1"` runs with default `make_latest=true` → **`v0.0.1` overwrites `v0.0.2` as `Latest`** (`/releases/latest` redirects to `v0.0.1`).
- **Fix:** Query published releases (`gh release list --exclude-drafts --exclude-pre-releases --json tagName --jq '.[].tagName'`), filter by `$VERSION_TAG_RE`, and check with `sort -V` whether any published tag sorts above `$TAG`; pass `--latest=false` if so, `--latest=true` otherwise.

#### 1.2 [Major] `.github/workflows/release.yml:55, 107-110, 152, 292, 377-378` and `xtask/src/version.rs:40, 131-154, 673-675` — Leading-zero tags and `v0.0.0` pass validation, breaking version verification and release-note ranges
- **Bug:** `VERSION_TAG_RE` (`release.yml:55`) and `TAG_PATTERN` (`version.rs:40`) use `^v[0-9]{1,2}\.[0-9]{1,2}\.[0-9]{1,2}$` (Spec 00 §4.1), and `Version::parse` (`version.rs:131-145`) accepts leading zeroes (`"01"` → `1`, tested at `version.rs:673-675`) and `"0.0.0"`. SemVer 2.0 §2 forbids leading zeroes, and `Version::Display` normalizes `00.01.09` to `0.1.9`.
- **Failing scenarios:**
  1. Tag `v0.01.0` on `$SHA` without a Release (Rule c) → `release.yml:152` emits `VERSION=0.01.0` → `xtask set-version 0.01.0` writes `"0.1.0"` → `daromadar --version` prints `"daromadar 0.1.0"` → **`release.yml:292` (`[ "$got" != "${bin} ${VERSION}" ]`) aborts the build**.
  2. Historical tag `v0.01.0` exists when `v0.1.0` is released → `release.yml:377-378` pipes tags + `$TAG` into `sort -uV` → GNU `strverscmp` compares `v0.01.0` and `v0.1.0` equal and `-u` **drops `$TAG` (`v0.1.0`)** → `awk -v t="v0.1.0"` never matches, sets `prev=""`, and **misclassifies `v0.1.0` as `"first release"`**, omitting PR notes since `v0.0.99`.
  3. Tag `v0.0.0` on `$SHA` without a Release → Rule (c) stamps and publishes `0.0.0`, violating Spec 00 §4.1.
- **Fix:** Reject leading zeroes (`text.len() > 1 && text.starts_with('0')`) in `Version::parse`, reject `0.0.0` in `Version::from_tag` and `set-version` target arguments, and change `TAG_PATTERN` / `VERSION_TAG_RE` (and Spec 00 §4.1) to `^v(0|[1-9][0-9]?)\.(0|[1-9][0-9]?)\.(0|[1-9][0-9]?)$` excluding `v0.0.0`.

---

### Priority 2 — `xtask` (`dag`, `coverage`, `verify`, `ci-images`, `fixtures`)

#### 1.3 [Blocker] `xtask/src/dag/rules/resolved.rs:91-101` — `r2` deduplicates `reported` across `normal` and `dev` closures before confirming per-package reachability
- **Bug:** In `r2()`, `let mut reported = BTreeSet::new();` (`line 91`) spans both `[(&normal, EdgeKind::Normal, TreeEdges::Normal), (&dev, EdgeKind::Dev, TreeEdges::NormalDev)]` passes and calls `reported.insert(name)` (`line 98`) *before* `confirmed(trees, krate, &graph.target, edges, name)` (`line 101`).
- **Failing scenario:** `daromadar-egress` enables an optional `reqwest` feature on a shared helper crate `u` that `nuqta-core` (`CORE_SET`) also uses without that feature, AND `nuqta-core` illegally declares `reqwest = { workspace = true }` in `[dev-dependencies]` (violating Spec 00 R2). In the `normal` pass, `reported.insert("reqwest")` returns `true` and `confirmed(..., TreeEdges::Normal, "reqwest")` returns `false` → emits `warning (unified-only)`. In the `dev` pass, `reported.insert("reqwest")` returns `false` and `continue`s (`line 99`) without running `confirmed(..., TreeEdges::NormalDev, "reqwest")` → **0 errors; `cargo xtask dag` exits 0**.
- **Fix:** Suppress `name` in `dev` only if `normal` already produced a *confirmed* error for `name` (track `confirmed_names` separately from a per-pass `seen` set).

#### 1.4 [Major] `xtask/src/dag/rules/declared.rs:272-275` — `r1_dev` allows any workspace crate to dev-depend on any `*-core` engine crate
- **Bug:** Line 273 sets `let core_contract = to.ends_with("-core");` regardless of `from`. Spec 00 §2 (`lines 98-99`) permits `*-core` contract macros in `[dev-dependencies]` for crates implementing those contracts, whereas `r1_dev` permits every crate outside R6's `RUNTIME_NEVER` check.
- **Failing scenario:** `crates/daromadar-types/Cargo.toml` (row 17: zero workspace deps), `crates/daromadar-relay/Cargo.toml` (row 24: zero workspace deps), `xtask/Cargo.toml` (row 33: only `nuqta-embed`), or `crates/zaamin-core/Cargo.toml` adds `[dev-dependencies] tijori-core = { workspace = true }` → **`cargo xtask dag` exits 0**.
- **Fix:** Limit `core_contract` to same-family adapters (`own_engine_family`), `daromadar-*` crates whose normal set already includes that `*-core`, and `daromadar-store-pg`; exclude `daromadar-types`, `daromadar-relay`, `xtask`, and cross-family `*-core` crates.

#### 1.5 [Blocker] `xtask/src/coverage.rs:403-420` and `xtask/src/coverage/ratchet.rs:94-138` — Active `Ratchet` crates and `system` modules without a valid floor pass `coverage merged` and `coverage-merged-ci`
- **Bug:** (1) `evaluate_merged()` (`coverage.rs:408-413`) maps `floor == None` to `Verdict::Inactive` even when `entry.active == true`. (2) `parse_floors()` (`ratchet.rs:103-136`) validates neither `is_valid_key(key)` nor `tenths < 800` (`80.0%`) requiring a non-empty `reason`.
- **Failing scenarios:**
  1. M1 sets `active = true` on `zaamin-pg` (`Gate::Ratchet`) in `xtask/src/crates.rs`, and `zaamin-pg` is omitted or misspelled (`"zaamin_pg"`) in `xtask/coverage-ratchet.toml` → `evaluate_merged` returns `Verdict::Inactive` → **`coverage-merged-ci` and `verify --full` exit 0 with 0% coverage**. (In M0 today, active `daromadar-types/system` at `88.88%` prints `no floor yet` and exits 0.)
  2. Hand-editing `zaamin-pg = { lines = 5.0, commit = "abc1234", date = "2026-12-01" }` without `reason` → `parse_floors` accepts it and `coverage-merged-ci` passes at 5%, bypassing Spec 11 §6.3–§6.4.
- **Fix:** Fail `evaluate_merged()` when `entry.active && floor.is_none()` (and record `daromadar-types/system`'s initial `88.5` floor in `xtask/coverage-ratchet.toml`), and fail `parse_floors()` when `!is_valid_key(key)` or `tenths < FIRST_FLOOR_MIN_TENTHS` without non-empty `reason`.

#### 1.6 [Major] `xtask/src/verify/release.rs:196-216` — `serve_check` passes even if `[dev] tools = true` is accepted because later startup checks also exit `78`
- **Bug:** `serve_check` writes only `config/daromadar.toml` (`[dev]\ntools = true\n`), creates `scratch/data` via `std::fs::create_dir_all` (`0755` under `0022` umask), creates no `policy.toml`, `routing.toml`, or `auth-mac.key`, and checks only `out.status.code == Some(78)` (`line 209`). Per Spec 09 §9.2 & §10 (steps 1–2, 7) and Spec 10 §7.3, missing `policy.toml`/`routing.toml`, `0755` `<data>` permissions, missing `auth-mac.key`, and pending migrations all exit `78`.
- **Failing scenario:** A release binary accidentally enables `dev-tools` or drops the `[dev]` guard. `daromadar --config-dir <scratch>/config --data-dir <scratch>/data serve --check` accepts `[dev] tools = true`, hits `0755` `scratch/data` or missing `policy.toml`, and exits `78` → **`verify --release` exits 0**.
- **Fix:** Create scratch dirs with mode `0700` on Unix and assert `out.stderr` names `[dev]` / `dev.tools` (required by Spec 00 §3.4: *"a configuration error naming the key"*).

#### 1.7 [Major] `xtask/src/ci_images.rs:82-90, 125-138` — `ci-images --check` ignores compose repositories missing from `ci.yml` and unpinned digests in `ci.yml`
- **Bug:** `compare()` (`line 127`) uses `by_repo.get(image.repository.as_str())?` inside `filter_map`, dropping any `deploy/compose.yaml` repository absent from `ci.yml`; `ImageRef::matched_by()` (`line 86`) treats `(Some(a), None)` as `true`.
- **Failing scenario:** At `m7-ops`, `images pin` writes `postgres:18.7-trixie@sha256:deadbeef...` into `deploy/compose.yaml` while `ci.yml` keeps unpinned `postgres:18.7-trixie` → **`ci-images --check` exits 0**, violating Spec 11 §8 (*"Service images use the same tags/digests as spec 10's compose file"*).
- **Fix:** Report missing repositories in `compare()` and require `other.digest == self.digest` whenever `self.digest.is_some()`.

#### 1.8 [Major] `xtask/src/fixtures/scrub.rs:345-354` — Hostname scrubbing rewrites earlier placeholders and its own `HOST-n` tokens
- **Bug:** Rule 9 runs last over scrubbed text with `(?i)\b<escaped_host>\b` for `hostname -f` and `hostname -s`.
- **Failing scenarios:**
  1. Hostname `host.local` (`host_names = ["host.local", "host"]`): `"host.local"` → `"HOST-1.local"` → `"HOST-2-1.local"`, and a second `fixtures scrub` run produces `"HOST-3-2-1.local"` (non-idempotent, violating Spec 11 §9).
  2. Short hostname `user` or `invalid`: Rule 6's `"user@example.invalid"` becomes `"HOST-1@example.invalid"` or `"user@example.HOST-1"`, failing `fixtures check`.
- **Fix:** Exclude placeholder tokens (`host`, `user`, `example`, `invalid`, `home`, `tmp`, `redacted`) from `host_names` and skip already-emitted placeholder spans.

---

### Priority 3 — `daromadar-types` Correctness

#### 1.9 [Major] `crates/daromadar-types/src/paths.rs:238-245` — `paths::resolve(Os::Linux, &env)` fails with `PathsError::NoHome` when all three `DAROMADAR_*_DIR` overrides are set and `HOME` is unset
- **Bug:** `Os::MacOs` (`lines 224-230, 449-455`) needs no `HOME` when `DAROMADAR_CONFIG_DIR`, `DAROMADAR_DATA_DIR`, and `DAROMADAR_LOG_DIR` are all set. `Os::Linux` (`line 241`) unconditionally calls `level(&None, &|| xdg(env, XDG_STATE_HOME, &[".local", "state"]))?` → `home(env)?`.
- **Failing scenario:** Spec 10 §7.2 (`specs/10-OPS-AND-DEPLOYMENT.md:725-730`) renders `daromadar.service` with `PATH`, `DAROMADAR_CONFIG_DIR`, `DAROMADAR_DATA_DIR`, `DAROMADAR_LOG_DIR` (and no `HOME` or `DAROMADAR_HOME` on default installs), and Spec 10 `Tests` (`line 1418`) requires `` `resolve` over the rendered unit's environment alone yields the install-time config, data and log dirs ``. Calling `paths::resolve(Os::Linux, &rendered_unit_env)` returns **`Err(PathsError::NoHome)`**.
- **Fix:** On `Os::Linux`, when `log_dir` is `Some(ref dir)` and `app_home` is `None`, if neither `XDG_STATE_HOME` (absolute) nor `HOME` (non-empty) is set, fall back `state` to `dir.clone()` (still rejecting relative `HOME`), and assert `resolve(Os::Linux, &e).is_ok()` at `paths.rs:455`.

---

### Priority 4 — `deny.toml` and `clippy.toml`

#### 1.10 [Major] `Cargo.toml:192-197` and `deny.toml:86-102` — Undeclared `xtask` crates (`anyhow`, `regex`, `semver`, `toml_edit`, `walkdir`) lack `wrappers` in `deny.toml`
- **Bug:** Unlike `cargo_metadata` (`deny.toml:101`, `wrappers = ["xtask"]`), none of `anyhow`, `regex`, `semver`, `toml_edit`, or `walkdir` is wrapper-restricted in `deny.toml`, and `walkdir` is missing from `IO_CRATES`.
- **Failing scenario:** `crates/nuqta-core/Cargo.toml` (`Kind::Core`) adds `walkdir = { workspace = true }` and `anyhow = { workspace = true }` and performs host directory I/O → `clippy`, `xtask dag`, and `cargo deny check` **all exit 0**, violating Spec 00 R2 and §11.3.
- **Fix:** Add `wrappers` entries in `deny.toml` for `anyhow`, `regex`, `semver`, `toml_edit`, and `walkdir` (allowing `xtask` plus external transitive callers), and add `walkdir` to `IO_CRATES`.

#### 1.11 [Major] `clippy.toml:8-32` — Missing `disallowed-methods` entries allow `jiff::tz::TimeZone::system`, `std::env::{current_dir,temp_dir,args,args_os}`, and `rand::random`
- **Bug:** `clippy.toml` bans `jiff::Zoned::now`, `std::env::var*`/`home_dir`, and `rand::{thread_rng, rng}`, but omits `jiff::tz::TimeZone::system` (reads `/etc/localtime` and `TZ` directly), `std::env::{current_dir, temp_dir, args, args_os}`, and `rand::random` (`allow-invalid = true`; `age 0.12` pulls `rand 0.8` in M3).
- **Failing scenario:** `zaamin-core` calls `ts.to_zoned(jiff::tz::TimeZone::system())` → `cargo clippy -- -D warnings` passes, making schedule evaluation depend on the host OS timezone.
- **Fix:** Add those six paths to `clippy.toml` `disallowed-methods`.

---

## Part 2 — Spec Conformance Gaps That Matter

1. **`Cargo.toml:111-197` vs Spec 00 §12 (`lines 1244-1365`) and `CLAUDE.md` §7:** Five unlisted crates (`anyhow`, `regex`, `semver`, `toml_edit`, `walkdir`) were added without amending Spec 00 §12, and 13 `**Probe**` rows in Spec 00 §12 (`parking_lot`, `tokio-util`, `hex`, `image`, `sha1`, `base64`, `rustls`, `hyper-util`, `http`, `opentelemetry-appender-tracing`, `rustix`, `tempfile`, `subtle`) were pinned in `Cargo.toml` without updating Spec 00 §12.
2. **`xtask/coverage-ratchet.toml:1-2` vs Spec 11 §3.1 (`line 92`) and §6.2–§6.3:** Spec 11 §3.1 specifies an empty `[floors]` table at M0, contradicting §6.2–§6.3 because `daromadar-types` is active at M0 and already owns `src/system.rs` (`88.88%` line coverage, excluded from `Fast95`).
3. **`crates/daromadar-types/src/ids.rs:160-235` vs Spec 00 row 17 (`line 128`) and Spec 15 (`specs/15-MEMORY.md:45`):** `NoteId` (`daromadar.memory_notes` PK) is missing from `daromadar-types::ids`.
4. **`Cargo.toml:52-56` and `clippy.toml:31` vs Spec 00 §4, §5, §7:** `[workspace.lints.cargo]` emits 34 `unused manifest key lints.cargo` warnings under `cargo +1.94 check` (`ci.yml:123`), and `clippy.toml:31` (`daromadar_tools::ToolRegistry::new`) lacks `allow-invalid = true` while `daromadar-tools` is a skeleton, emitting compiler warnings on `daromadar-tools`.

---

## Evidence, Checked Non-Issues, and Confidence

- **Commands run (read-only against `/Volumes/data/munshi`, isolated `CARGO_TARGET_DIR`):** `git diff main...m0-scaffold --stat` (239 files); `cargo fmt --all -- --check`; `cargo deny --offline check licenses bans sources`; `cargo clippy --workspace --all-targets --all-features --locked --offline -- -D warnings`; `cargo +1.94 check --workspace --all-targets --all-features --locked --offline`; `cargo test --workspace --lib --locked --offline` (fast + `slow::`); `cargo test --workspace --doc --exclude tijori-cli --locked --offline`; `xtask dag`; `xtask probes list --check`; `xtask ci-images --check`; `xtask fixtures check`; `cargo llvm-cov test -p daromadar-types --lib --locked --offline --lcov` + `xtask coverage {fast,merged} --input ...`.
- **Audited and disagreed with potential fault hypotheses (verified sound):**
  - *Workflow injection & permissions:* `ci.yml` uses `contents: read` and `persist-credentials: false`; `release.yml:394-403` passes PR titles/bodies exclusively through `jq` to `--notes-file` and quoted heredocs, never shell interpolation.
  - *Action SHAs & Docker tags:* Verified all four commit SHAs (`checkout` `v7.0.1`, `cache` `v6.1.0`, `upload-artifact` `v7.0.2`, `download-artifact` `v8.0.2`) and all five service image tags on Docker Hub.
  - *`xtask` 99-rollover & lockfile stamping:* Carries at 99, exhausts at `v99.99.99`, checks exact occurrence counts (`1 + 29 + 33`), and validates post-write via full `cargo metadata --locked`.
  - *`canon`, `netblocks`, `ids`:* Unambiguous `u32be` length framing, `-0.0 → +0.0`, sorted sets/maps/JSON keys, byte-exact `.hex` vectors; `netblocks` unwraps `::ffff:0:0/96` to IPv4 before `BLOCKED_V6`, longest-matches `::1/128` over `::/96`, blocks NAT64/6to4/Teredo/non-`2000::/3`; `ids` enforces strict 8-4-4-4-12 hex.
- **Confidence & unchecked items:** High confidence on all code, gate, and workflow logic. Could not verify live GitHub runner availability (`ubuntu-24.04-arm`, probe `CI-3`), live container service startup (`it-setup` against PG 16/18), online `cargo deny check advisories` (sandbox read-only `~/.cargo/advisory-dbs/db.lock`), or local wall-clock test budgets (loaded host).

---

## Part 3 — Verdict

merge after listed fixes

---

<!-- consult:metadata -->
## Consult metadata

| Field | Value |
|---|---|
| CLI | agy (1.5.18) |
| Model | gemini-4-carbon |
| Effort | high |
| Request time | 2026-11-29 23:07:55 +0900 |
| Response time | 2026-11-29 23:44:45 +0900 |
| Time spent | 36m 50s (2209.9 s) |
| Tokens used | 23,344,814 total = 930,388 new input + 22,310,320 cached input + 104,106 output (reasoning: 68,308) |
| Status | ok |
| Answer source | file written by the CLI |
| Session id | 9c67310d-406c-480d-915e-e2ef818fff25 |
| Question file | ~/.consult/20261129-230752/agy/question.txt |
| Project dir | /Volumes/data/munshi |
