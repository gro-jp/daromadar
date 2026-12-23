# Owner decisions on step P, 2026-12-02 (AskUserQuestion answers, verbatim labels)

1. Question: May I run 5 more short Claude 2.1.332 turns with Sonnet 5.5 (step P from 30 to 35 of 40) to settle PC-4, PC-8,
   PC-9, PR-16-08 and a new question (P-CL-20), and move PC-13 (--effort) from M2 to M6?
   Answer: "Yes, 5 turns; PC-13 to M6 (Recommended)".
   Effect: P-CL-20 becomes its own registry entry (does an `initialize` control request, sent before any user message, make
   the CLI report its tools before the prompt). PC-13 consumers become ["M6"]; until then --effort is never passed to Claude
   and turns record effort_applied = false.
2. Question: May I narrow PC-3 to "does Claude's --safe-mode drop our MCP server" and PR-16-04 to "does a 90 s streamed tool
   call succeed with our timeout setting"?
   Answer: "Yes, narrow both (Recommended)". The dropped halves (settings hooks under --safe-mode; whether a keep-alive comment
   counts as first byte or activity) are recorded as not measured; nothing in the design uses them.
3. Question: May I mark P-CL-07 (plan limit mid-turn) and P-CL-12 (background updater during a run) as not-run and let M2
   start without them?
   Answer: "Yes, not-run; pin the binary (Recommended)". daromadar runs the versioned claude file (the resolved target, e.g.
   ~/.local/share/claude/versions/<v>), not the self-updating symlink on PATH. The probes are re-checked when such an event is
   first seen.
4. Question: Should M2 start now or after the 5 approved turns?  Answer: "After the 5 turns (Recommended)".
5. Not asked, safe default taken by the agent and told to the owner: a logged-out init whose `agents` differ from the baseline
   stays a LockdownViolation (no change to spec 14 INV-06); a re-login runs the canary and clears it.
Earlier the same day (2026-12-01): "Yes, with 2.1.332 (Recommended)" for 8 turns; "Yes, Sonnet 5.5 (Recommended)" for 5 turns.
Step P turn ledger: 30 of 40 used.
6. Owner decision 2026-12-03 (replaces item 5). Question: a logged-out Claude init lists one fewer agent (web-fetch) than the
   certified baseline; count it as a lockdown violation, or stop but don't count (owner decision 58 of 2026-12-01)?
   Answer: "Stop but don't count (Recommended)". Only an init that shows the logged-out state AND only lacks entries (nothing
   extra) is treated so; any extra tool, server or entry stays a violation. Spec 05 decision 72 changes accordingly.
7. Owner decision 2026-12-04. The 5 approved Sonnet turns of 2026-12-03 were all refused
   by the vendor's usage limit (429, $0; ledger 35 of 40). P-CL-20 was answered anyway (control_response before the prompt lists commands, agents,
   models, account, but no tools; system/init after the prompt: tools reported before the prompt = no). PR-16-08's init
   listed all 31 schema tools; the model API was not reached. Question: start M2 now on cautious assumptions with PC-4,
   PC-8, PC-9 and PR-16-08 re-run before M2 closes, or wait until the limit allows? Answer: "Start M2 now, verify later
   (Recommended)". The 4 probes run later (4 turns, 35 -> 39 of 40) and must pass before M2 closes; cautious
   choices meanwhile: tool results well below 49,000 characters, no reliance on the per-server timeout, no propertyNames
   or format in M2's published schemas until PR-16-08 passes, canary checks kept.
8. Owner decision 2026-12-04 (FIRST-CUT.md D1). Question: "Which first cut of daromadar M2 should be built? Every option
   takes about 2–3 weeks (the build order sets the time, not the size), and none gives Claude files, shell or a browser
   before the vault (M4) and sandbox (M5) exist." Answer: "Recommended cut (Recommended)". M2 = the recommended cut of
   /Volumes/data/wt/m2-plan/FIRST-CUT.md §2 (about 171k lines), closed by `M2: end-to-end slice`; M2b (claude resume,
   legacy MCP era, SSE) after it. The 8 IMPORTANT findings of FIRST-CUT-CRITIC.md are fixed in the plan revision.
9. Owner decision 2026-12-04 (FIRST-CUT.md D3). Question: "Two daromadar specs disagree about audit checkpoints before the
   vault exists: spec 11 §3.4 says M2 writes none, spec 08 §7.5 says unsigned ones are written while the vault is sealed.
   Which should M2 follow?" Answer: "Follow spec 08: unsigned (Recommended)". Spec 11 §3.4 is corrected; SEC-AUD-03/04
   stay at M2; the critic's §1.1 (rebuilt rows never a signing basis) and §1.2 (verify must not exit 12 without keys)
   are fixed in the spec PR.
10. Owner decision 2026-12-04 (bundle). Question: "May I take the M2 plan's recommended answer on all its remaining
    technical points as one bundle, so the build can start? ... FIRST-CUT.md §6 (D2, D4–D6) and PLAN-v2.md §10.1
    (O3–O8, O11) ..." Answer: "Accept the bundle (Recommended)". D2 (a) DevControlMacKey in dev builds only, no file key
    for release builds; D4 (a) ask_user, answer and the answer endpoint at M2 with C13/C14 integration; D5 (a) the G3
    moves of FIRST-CUT §2.4 plus the ones the critique adds, SEC-DSP-04 to M6; D6 (a) all four interim behaviours;
    O3 (a), O4 (a), O5 yes without reload, O6 (a), O7 as changed by D4, O8 yes, O11 as written. O2 is moot (the M3a cores
    are built; they only need gate time). O9 is decided at the end of wave 4, O10 stays "rely on CI's PostgreSQL 16".
    Anything found to weaken a spec 14 invariant still goes back to the owner.
11. Owner decision 2026-12-04 (OQ2 of PLAN-v3). Question: "Audit history daromadar writes before milestone M4 (when
    checkpoint signing arrives) will stay unprotected forever against someone who can change both the database and
    daromadar's checkpoint folder in <data>/checkpoints/. Someone who can change only the database is still caught. Do
    you accept that for the M2 period?" Answer: "Accept it (Recommended)". Spec 14 decision 65 and spec 08's first-cut
    decision record this residual (ADV-04b, pre-m4-telemetry history); audit.checkpoint_mirror_dir stays refused
    until m4-telemetry.
12. Owner decision 2026-12-04 (OQ1 of PLAN-v3, PLAN-v2 S46). Question: "At the end of M2, the live acceptance tests
    with your real Claude login (about 6 scenarios) must run somewhere. Spec 11 says each scenario starts from a fresh
    database and an empty data folder, but an empty folder can't hold your Claude login without copying it, which the
    security rules forbid (INV-07). How should they run?" Answer: "One shared database and folder (Recommended)". The
    live scenarios run one after another in one database and the logged-in DAROMADAR_IT_DATA_DIR, each asserting only
    its own run's rows and effects.log lines; about 14 Claude turns. Spec 11 scenario step 1 gets a live-tier exception.
13. Owner decision 2026-12-04 (OQ5 of PLAN-v3). Question: "daromadar's security test SEC-CRD-08 (an M7 test) says an
    approval made with the local CLI token "succeeds" while the vault is sealed. That contradicts invariant INV-21,
    under which only a deny can succeed while sealed. The spec pull request rewords the test: a deny succeeds, an allow
    is refused with "vault sealed" (exit 8), and never asks for a password. Do you accept the rewording?" Answer:
    "Accept the rewording (Recommended)". Spec 14 decision 65's SEC-CRD-08 bullet quotes this.
14. Owner decision 2026-12-04 (OQ4 of PLAN-v3). Question: "The Cedar policy engine that daromadar's policy layer is
    built on (cedar-policy 4.15.0, the newest release) always pulls in the `chrono` date crate, which daromadar's
    dependency rules ban and flag as unmaintained (RUSTSEC-2026-0543). The policy package in M2's third round cannot
    build until this is settled. How should it be handled?" Answer: "Allow it only inside Cedar (Recommended)". The
    chrono ban gets wrappers = ["cedar-policy-core"]; RUSTSEC-2026-0543 is ignored with a reason and review date
    2027-06-01; spec 00 §6, §12 and the Not-used line change with a decision bullet; deny.toml in the same PR
    (text in /Volumes/data/wt/m2-plan/E3-RESULTS.md, option A).
15. Owner decision 2026-12-23. Question: "The Cedar policy engine (every release since 2.0) depends on `stacker` and
    `psm`, two small Rust-project crates (MIT OR Apache-2.0) that assemble a few lines of CPU assembly at build time so
    Cedar can refuse deeply nested policies instead of crashing on a stack overflow. daromadar's dependency rule R7
    allows native build code only from `ring`, so the policy engine package (M2 round 3) is stopped. How should this
    be handled?" Answer: "Allow psm and stacker (Recommended)". R7's NATIVE_ALLOW becomes ["psm", "ring", "stacker"]
    (spec 00 §3.1 R7, §13, decision bullet; xtask dag rule).
16. Owner decision 2026-12-23 (spin-down before a reboot). Question: "GitHub has had no macOS arm64 machines for the
    required `test (macos-26)` check for about two hours, so nothing can merge into main yet: first #24 (serde security
    fix), then #25 (handoff and full plan). All work is already pushed to GitHub branches, and #22/#23 also need a
    quiet-machine gate. How should I finish before your reboot?" Answer: "Keep waiting; reboot anytime
    (Recommended)". The lead re-runs the macOS job every 20 minutes and merges #24, then #25, each after its release;
    no repository rule is changed. Whatever is not merged when the machine reboots, the next session merges. #22 and
    #23 wait for the next session.
