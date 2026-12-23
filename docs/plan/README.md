# Working plans and handoff notes

The specs in [`specs/`](../../specs/) are the source of truth. This folder holds the working documents that sit
between the specs and the code: the plan the lead (a Claude Code session) follows to build a milestone, the record of
what has landed, the owner's decisions as asked and answered, and the notes needed to pick the work up on another
machine or in a new session.

Start with **[HANDOFF.md](HANDOFF.md)**: where the work stands, what is in flight, and what to do next.

## What is here

| path | what it is | status |
|---|---|---|
| [HANDOFF.md](HANDOFF.md) | state of the work at the last pause, remaining work, how to resume | current |
| [owner-decisions.md](owner-decisions.md) | the owner's answers to the lead's questions since step P (decisions 1–16), with their effects | current; append new decisions |
| [lead-answers-2026-12-03.md](lead-answers-2026-12-03.md) | the lead's answers to the M3a engine agents (nuqta quantised storage, tijori `age` advisories) | reference for PRs #19–#21 |
| [original-plan-2026-11-29.md](original-plan-2026-11-29.md) | the first plan: verify the drafted specs, rewrite them, then build M0–M8 | history; the specs and spec 11 replaced it |
| [m2/PLAN-v3.md](m2/PLAN-v3.md) | **the M2 build plan**: 46 packages, their crates, inputs, tests, waves and the definition of done | current |
| [m2/PLAN-v2.md](m2/PLAN-v2.md) | the previous plan; PLAN-v3 refers to its §5 (interface sheet) and §6 (test names per package) | current where PLAN-v3 points to it |
| [m2/RESOLUTIONS.md](m2/RESOLUTIONS.md) | answers to the plan critics' findings (R-numbers, S-numbers) | current |
| [m2/FIRST-CUT.md](m2/FIRST-CUT.md), [m2/FIRST-CUT-CRITIC.md](m2/FIRST-CUT-CRITIC.md) | the "first usable cut" of M2 that the owner chose (decision 8) and its review | current |
| [m2/E3-RESULTS.md](m2/E3-RESULTS.md) | Cedar policy experiments (E3) that settled PZ-07-1, PZ-07-4 and PZ-13-6 | reference |
| [m2/landing-log.md](m2/landing-log.md) | every package that landed in `m2-slice`, the checks run, and items handed to later packages | current; append a row per landing |
| [m2/spec-m2-types-notes.md](m2/spec-m2-types-notes.md) | types the packages defined that must be written back into the specs before M2 closes | current |
| [m2/conflict-log.md](m2/conflict-log.md) | merge conflicts between packages (empty so far) | current |
| [m2/PLAN.md](m2/PLAN.md), [m2/CRITIC.md](m2/CRITIC.md), [m2/CRITIC-v2.md](m2/CRITIC-v2.md) | the first plan and the two critic rounds that led to v2 and v3 | history |
| [m2/workflows/](m2/workflows/) | the workflow scripts that build one wave of packages (implement, independent review, fix) | current; `m2-wave2.js` is the newer one |
| [step-p/](step-p/) | the lead's briefs for the step P spec rounds (the results themselves are in the specs and `xtask/probes.toml`) | history |
| [tools/](tools/) | small shell helpers: run `verify --full` or the fast-tier budget when the machine is quiet, wait for CI checks or a release run | current |

## Conventions in these files

- Paths such as `/Volumes/data/wt/<name>` are the worktrees on the machine where the work started: one worktree per
  branch (`m2-slice`, one `m2-<pid>-<name>` per package, one per pull request). On another machine, use any folder;
  [HANDOFF.md](HANDOFF.md) explains the layout.
- Package ids run from `P01` to `P46'`, plus `D1` (documentation) and `F1`; some are split (`P06'a`/`P06b`,
  `P34a'`/`P34b`). A prime (`P06'`) marks a package whose scope a later plan revision changed; PLAN-v3 §3.2 lists
  every package.
- Precedence: the specs win over every plan file. Among the plan files: `PLAN-v3.md`, then `RESOLUTIONS.md`, then
  `FIRST-CUT.md`, then `PLAN-v2.md` (PLAN-v3's opening paragraph).
- "Owner" is the person who owns the repository and answers decisions; "lead" is the coordinating Claude Code session;
  "agent" is a sub-agent that builds or reviews one package.
- Raw review outputs, probe recordings and gate logs are not published here: the recordings contain personal data, and
  the specs already carry every finding that mattered.
