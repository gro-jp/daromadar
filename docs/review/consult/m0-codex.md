**Merge after fixes.** The current workspace stamps and builds both CLIs at `0.0.1`. The reasons to hold M0 are release recovery, a cleanup command that can destroy unrelated databases, and gates that accept concrete violations. One correction to the premise matters here. Spec 11 §8.2 counts versions **per release** and allows several merges in one release. The guarantee is that every merge is eventually covered and appears once in the notes (`specs/11-BUILD-PLAN-AND-QUALITY-GATES.md:1318–1326`).

## Part 1 — Blockers and major defects

### Release and PR CI

1. **An older rerun can cancel the only release for the newest merge.** In `.github/workflows/release.yml:41–43,109–129`, suppose A is publishing, the newest main push B is pending, and someone reruns an older, already released SHA. The rerun replaces B in the single pending slot. It then correctly skips its own SHA. If main stays quiet, B never ships. Set `concurrency.queue: max` for this public GitHub repository, retaining serialization, or reconcile the latest uncovered main SHA when draining the queue. Build, verify and tag the same chosen SHA. [GitHub concurrency semantics](https://docs.github.com/en/actions/how-tos/write-workflows/choose-when-workflows-run/control-workflow-concurrency#example-queueing-multiple-pending-runs) · [SHA and job-output reuse on reruns](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/re-run-workflows-and-jobs)

2. **“Re-run failed jobs” can never turn a successful publication green.** At `.github/workflows/release.yml:450–455`, a published Release produces exit 1. If GitHub publishes successfully but the client loses the response, a failed-jobs retry reuses the successful version job's decision, reaches the existing Release and fails again. A second recovery hole is at `:322,346–362`. If the tag exists but publication failed, a day-eight retry needs four already-expired artifacts. Check the remote tag's peeled commit and the published asset set at the *start* of the publish job. Treat a complete matching publication as success and skip the remaining steps. Keep archives for the 30-day rerun window or provide a retry path that rebuilds them. [GitHub rerun window and output reuse](https://docs.github.com/en/actions/how-tos/manage-workflow-runs/re-run-workflows-and-jobs)

3. **The first successful release can omit M0 itself from the notes.** At `.github/workflows/release.yml:377–385`, the no-tag branch lists only the triggering SHA. If M0 fails before the tag and a follow-up merge fixes it, `v0.0.1` contains both changes but lists only the fix. The next version starts after both. Use the last specs-only main commit (`4db4531` here) as the exclusive lower bound for the first release and walk first parents as for later releases. This satisfies both the ordinary first-release example and the explicit recovery requirement in spec 11:1371–1379.

4. **PR bodies reach the Actions runner's command parser.** At `.github/workflows/release.yml:395–401,423–424`, PR text is safely written to a file via `jq`, then the entire file is printed to stdout. A PR body quoting an Actions command can change runner diagnostics or make the notes step fail before the tag. Remove the standalone `cat "$notes"`. The notes file and the redirect into `GITHUB_STEP_SUMMARY` already serve both readers. This finding concerns runner-command interpretation. [GitHub workflow command processing](https://docs.github.com/en/actions/reference/workflows-and-actions/workflow-commands#stopping-and-starting-workflow-commands)

5. **A valid padded tag cannot resume.** `.github/workflows/release.yml:55,139–152,291–293` preserves the spelling of a tag on the release SHA. For an existing `v0.00.01` without a published Release, the native check expects `daromadar 0.00.01`. The version parser stamps `0.0.1`, so the binary prints that and the build fails on every retry. Padded tags are explicitly accepted by `xtask/src/version.rs:130–152,673–675` and spec 00:652. Preserve the actual Git tag for lookup and publish, and emit the canonical numeric version separately for Cargo, archive names and CLI checks.

6. **PR CI misses two kinds of release-stamp breakage.** `.github/workflows/ci.yml:92–99` checks resolved versions, while `xtask/src/dag/rules/text.rs:65–71` omits `version` from the inheritance check. Replacing a member's `version.workspace = true` with literal `0.0.0` passes those checks and breaks the nonzero release stamp. Require version inheritance and run the existing disposable nonzero-stamp check in PR CI. Separately, `xtask/src/version.rs:433–446,497–510` updates lockfile package rows but leaves version-qualified entries in `dependencies` unchanged. This matters when a local crate and a registry crate share a name. In a two-member Cargo fixture, locked offline metadata exited **0** before the stamp, **101** after updating only the local version row and manifest, and **0** after updating the qualified dependency reference too. Rewrite references by package identity and validate the candidate manifest and lockfile together. Today's workspace passes the stamp.

### Tooling and shared types

7. **Blocker — `it-clean` can delete unrelated or active databases.** `xtask/src/it/pg.rs:169–171,190–202` accepts any lowercase `it_` name with letters, digits or underscores. `xtask/src/it.rs:156–164` force-drops each match. An unrelated `it_reporting` on a shared integration server qualifies, as does another live test run. Spec 11:1020–1021 authorizes cleanup of harness leftovers. Require the exact generated name and verify harness ownership or a creation marker. Coordinate cleanup with a run lease so a live database stays in use. This finding follows from the selection and drop predicates. No database operation was necessary.

8. **Two violating dependency graphs pass `xtask dag`.**

   - **R2.** `xtask/src/dag/rules/resolved.rs:89–102` records a forbidden crate's name before confirming the edge. A core's normal helper has optional HTTP support enabled only by another workspace member. The same core has a dev helper that genuinely pulls in `hyper`. Workspace metadata shows a normal hit, the per-core normal tree correctly downgrades it to a warning, and the recorded name suppresses the real dev hit. Confirm both edge kinds before deduplicating. Add this mixed normal/dev graph as a regression case.
   - **R8.** `xtask/src/dag/rules/declared.rs:326–340,467–505` follows local aliases and checks the literal feature name after a slash. If a consumer's default enables `daromadar-types/clock-support` and types defines `clock-support = ["test-util"]`, the production default enables test code while both manifest checks pass. Resolve feature forwarding across package boundaries from default normal/build roots. Exercise the alias in a two-member fixture, including the permitted dev-only case.

9. **Coverage and local full verification can pass with a required check missing.** `xtask/src/coverage.rs:403–412` calls a missing floor inactive even when a Ratchet crate has been activated. `xtask/src/coverage/ratchet.rs:103–125,194–223` accepts unknown keys and never evaluates them. At milestone close, renaming an established `zaamin-pg` floor to `zaamin-pgg` lets a regression through. Reject unknown floor keys and require a floor for every activated Ratchet crate due at closure, preserving M0's specified empty starting table. Separately, `xtask/src/verify.rs:443–444,479–504` never sets `DAROMADAR_IT_REQUIRED=1` for the full integration tier. A missing service variable can become a successful skip (`xtask/src/it.rs:89–101`). Set and propagate the required flag for the configured integration suite, and fail on a missing required service when that suite is active, as spec 11:1152–1157 requires.

10. **Credentials can escape through three ordinary error or fixture paths.**

    - `xtask/src/it/pg.rs:41–74,108–115` preserves the URI query in both “redacted” and “without password” renderings. A valid libpq URI with a query-string password exposes that password in `psql` argv and in setup diagnostics such as `xtask/src/it.rs:133–136`. Extract query credentials into the secret environment channel or reject that form with a value-free error.
    - `crates/daromadar-types/src/config.rs:37–65` retains the first 64 characters of rejected duration and size values in printable errors. A credential pasted into the wrong TOML field can be printed in full. Keep the field, expected format and error kind, and remove the rejected text from both Display and Debug. Spec 00:1172–1174 requires secret-free errors.
    - `xtask/src/fixtures/check.rs:89–90,108–113,148–159` checks secret JSON fields line by line and omits the plain-header rule the scrubber uses at `xtask/src/fixtures/scrub.rs:101–105,294–301`. A recorded plain `X-Api-Key` header with an opaque value can pass the commit gate, as can a JSON secret whose value starts on the following line. Share sensitive-header recognition and inspect structured JSON across lines. Report locations only.

11. **Fixture import can write outside its requested output.** `xtask/src/fixtures.rs:139–147,237–243,258–262` converts literal backslashes in POSIX filenames to slashes and then joins that string to the destination. Two distinct source names can consequently overwrite the same output, and a converted parent component can resolve outside it. Keep the original relative `PathBuf` for I/O, reject ambiguous or unsafe names, and validate all destination paths before writing the first file.

12. **Canonical maps and sets can exhaust memory before returning the 16 MiB size error.** `crates/daromadar-types/src/canon.rs:172–179,417–452,469–474` serializes every member into a separate buffer before checking the aggregate framing cost. Many distinct map keys can refer to the same borrowed 1 MiB value. The encoder copies it once per key before discovering that the output is oversized. Charge each entry, its frame and existing record bytes against a shared remaining budget during collection. Add a boundary test that verifies early termination and preserves the existing canonical bytes.

13. **Two policy gates accept forbidden changes.** `clippy.toml:9–10` bans the clock constructors but permits `SystemTime::UNIX_EPOCH.elapsed()` in a pure crate, yielding wall time with no injected clock. Ban `SystemTime::elapsed` and `Instant::elapsed` under the same domain/system boundary. In `xtask/src/dag/rules/text.rs:295–321,373–395`, the global licence list is checked exactly, but a named Rust-crate exception allowing `0BSD` with a reason passes the exception checks. Owner decision D9 explicitly excludes Rust crates (`CLAUDE.md:63–65`). Reject that licence in Rust exceptions and add a negative policy fixture.

## Part 2 — Spec conformance gaps

- **Image parity is weaker than the promised check.** `xtask/src/ci_images.rs:83–89,125–132,259–269` accepts CI using a mutable tag even when compose pins its digest. A shared service removed from both CI and nightly can disappear from comparison entirely. Spec 11:1199–1200 requires mismatches to fail. Enumerate the shared services, require their presence, and compare the digest whenever compose specifies one. Keep compose-only services explicitly outside that set.
- **The required two-crate toolchain regression is missing.** `xtask/probes.toml:1437–1462` records manual T-2/T-3 scratch results. Spec 11:1621 also requires repeatable integration tests showing that coverage from two runs accumulates and a spawned binary contributes lines. Check in the fixture and assertions. Separately, `xtask/probes.toml:1538–1548` defers the optimization-level coverage comparison to M3 although spec 00:968–974 says “at scaffold.” Run it on representative code, or explicitly move the deadline in the spec and record why empty skeletons cannot settle it.
- **The dependency table and offline contract are incomplete.** `Cargo.toml:192–197` identifies five direct xtask dependencies absent from spec 00 §12, contrary to `CLAUDE.md:81–84`. Record their approved version lines and features. `xtask/src/dag/load.rs:48–59,407–420` and `xtask/src/version.rs:501–509` request locked resolution without enforcing offline operation as specified at spec 00:247–250,656–662. Prefetch in setup and use full locked offline resolution in these checks.
- **Provider profile paths lack the promised containment.** `crates/daromadar-types/src/paths.rs:159–162` takes a free-form provider name. An absolute path makes `provider_dir` return a path outside `<data>/providers`. Accept the provider's typed name or validate exactly one normal path component before joining. This concerns the profile helper. The Linux/XDG, macOS and `DAROMADAR_HOME` resolution cases I checked matched §11.6.

**Evidence and confidence.** High for the source-level defects and the Cargo stamp results. I inspected `git diff main...m0-scaffold`, reviewed implementation commit `108c4b0`, and checked the subsequent spec-alignment commit `989421e` before finishing. Line numbers above refer to `989421e`; “spec 00” and “spec 11” mean the two files identified in the question. I stamped an archived checkout, ran separate `cargo build --release --locked --offline -p` invocations in a private target, and observed `daromadar 0.0.1` and `tijori 0.0.1`. I also ran 36 targeted tests using existing test executables copied to a private directory and independently checked the five canonical vector lengths and SHA-256 hashes. The targeted checks covered ID parsing, paths, the specified mapped/compatible IPv6, NAT64 and 6to4 behavior, and version rollover/exhaustion.

The four archive names agree between packaging and checksum generation (`.github/workflows/release.yml:299–322,346–369`). Only the publish job receives write permission (`:45–48,324–337`). The four action SHA pins match their published versions. [Checkout](https://github.com/actions/checkout/releases/tag/v7.0.1) · [Cache](https://github.com/actions/cache/releases/tag/v6.1.0) · [Upload artifact](https://github.com/actions/upload-artifact/releases/tag/v7.0.2) · [Download artifact](https://github.com/actions/download-artifact/releases/tag/v8.0.2)

Hosted Actions, tag/Release creation and the full workspace gate were outside my executed checks. Hosted ARM capacity and the macOS cross-build remain unverified here, consistent with pending CI-3 at `xtask/probes.toml:1509–1520`. No verdict depends on local timings.

## Part 3 — Verdict

Merge after listed fixes.

---

<!-- consult:metadata -->
## Consult metadata

| Field | Value |
|---|---|
| CLI | codex (codex-cli 0.172.0) |
| Model | gpt-6.2-astra |
| Effort | ultra |
| Request time | 2026-11-29 23:07:55 +0900 |
| Response time | 2026-11-29 23:24:12 +0900 |
| Time spent | 16m 17s (977.4 s) |
| Tokens used | 9,464,256 total = 276,857 new input + 9,161,984 cached input + 25,415 output (reasoning: 7,626) |
| Status | ok |
| Answer source | file written by the CLI |
| Session id | 01a227a2-4739-7b31-86ad-7c318eb4515f |
| Question file | ~/.consult/20261129-230752/codex/question.txt |
| Project dir | /Volumes/data/munshi |
