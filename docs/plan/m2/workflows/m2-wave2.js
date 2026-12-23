export const meta = {
  name: 'm2-wave2',
  description: 'Build one M2 wave (packages from args; at most args.limit building at once): implement, independent review, fix',
  phases: [
    { title: 'Implement', detail: 'one agent per package in its own worktree' },
    { title: 'Review', detail: 'independent read-only review per package' },
    { title: 'Fix', detail: 'the implementing worktree takes the review findings' },
  ],
}

const BASE = args.base
const WAVE = args.wave
const PKGS = args.pkgs
const wt = p => `/Volumes/data/wt/m2-${p.pid.replace("'", '').toLowerCase()}-${p.name}`
const br = p => `m2-${p.pid.replace("'", '').toLowerCase()}-${p.name}`

const defaultTask = p => `Read first, completely: CLAUDE.md; specs 00 and 14; spec 11 §1, §3.4, §5-§7, §10 (from this worktree's specs/);
/Volumes/data/wt/m2-plan/PLAN-v3.md §0, §1, §3.1 and the entry of ${p.pid} in §3.3; the RESOLUTIONS.md items it names
(/Volumes/data/wt/m2-plan/RESOLUTIONS.md); /Volumes/data/wt/m2-plan/PLAN-v2.md §6 entry of the same package (for test
names) and §5 (interface sheet, as changed by PLAN-v3 §3.1); then the spec sections the entry's Read line names, plus
the Tests, Decisions and Open questions of each spec named. Before coding, check that every test the entry names can be
written against code that has landed (only the code in this base exists; the landing log /Volumes/data/wt/m2-plan/landing-log.md lists what has landed and
the open items handed to later packages; /Volumes/data/wt/m2-plan/spec-m2-types-notes.md lists types earlier packages
defined). A test that needs a
later package: stop and report it; never stub it.

Build: what PLAN-v3 §3.3's entry of ${p.pid} says under Crates and Content (crates: ${p.crates}). Tests and SEC rows to
make green: the entry's Tests and SEC lines. Done when: the entry's Done line and PLAN-v3 §3.1's definition of done
hold.

`

const brief = p => `Milestone M2, package ${p.pid} ${p.name}, wave ${WAVE}. Worktree ${wt(p)}, branch ${br(p)},
cut from m2-slice ${BASE} (m2-slice sits on the spec branch spec/m2-decisions, which holds the step P results and the
M2 spec changes that are not on main yet, plus the landed packages; treat its specs/ as the source of truth). Work only in this worktree. Do not
touch /Volumes/data/daromadar, m2-slice or any other worktree. Do not push, open pull requests, merge or tag.

${p.task || defaultTask(p)}Environment: run every cargo command as \`CARGO_BUILD_JOBS=2 NEXTEST_TEST_THREADS=4 nice -n 10 cargo ...\` with
PATH including $HOME/.cargo/bin. The target/ directory is a clone of another worktree's build cache; registry crates are
reused. Integration tests: \`set -a; . .config/it.env; set +a\` first (local PostgreSQL 18 at 127.0.0.1:55432); never
print that file. Never set DAROMADAR_IT_LIVE_PROVIDERS. Never run the real claude, codex or agy, never set
CLAUDE_CONFIG_DIR, never read a vendor profile or credential (INV-07). Use only committed, scrubbed fixtures under
crates/*/testdata/; never open raw probe recordings (they hold personal data).

Checks you run (scoped; no gates):
  cargo fmt --all -- --check
  cargo clippy -p <your crates> --all-targets --all-features --locked -- -D warnings
  cargo nextest run -p <your crates> --lib --locked            (and --profile slow for your own slow modules)
  cargo test -p <crate> --doc --locked                         (only if you add doctests)
  cargo nextest run -p <crate> --all-features --profile integration --test integration   (if the crate has them)
  cargo xtask dag; cargo xtask invariants                      (both static and cheap)
  cargo deny check                                             (only if Cargo.lock changed)
Never run: cargo xtask verify (any mode), cargo xtask test-budget, cargo xtask coverage, workspace-wide nextest or
clippy, release builds, live tests, cargo xtask probes run. The lead runs the gates. Each fast test must stay under
100 ms when run alone on this (often loaded) Intel Mac; measure your slowest ones alone with --status-level pass.

Rules: CLAUDE.md §3 in full (licences, DAG, #![forbid(unsafe_code)], determinism through injected Clock/IdGen/
Entropy/spawner/EnvSource with system modules only, no invented facts, versions only from spec 00 §12 with
workspace = true, no secret in any log, error, span or audit payload, loopback only). Shared files take additive,
sorted, one-line entries only (spec 11 §4 W2); a dependency missing from spec 00 §12 stops the package. Published
schemas: no \`format\`, no \`propertyNames\`. max_result_chars stays 45 000. Nothing relies on Claude honouring the
per-server timeout. Never weaken a spec 14 invariant. Where two specs, or a spec and the plan, disagree: stop and
report; do not pick. No todo!(), unimplemented!() or placeholder bodies.

Commits: subject \`<crate>: <imperative summary>\`, at most 72 characters, no trailing period; the body says what and
why and cites spec sections; end each message with the line
Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>
A few logical commits are fine. Commit everything before you report.

Docs: update the README of each crate you touch and docs/ where behaviour is user-visible; label user commands
"planned (available from milestone M2)".

Review: when the checks pass, review your own diff (\`git diff ${BASE}...HEAD\`) for correctness bugs, the CLAUDE.md
rules and the spec text, as a careful code reviewer would; fix real findings and re-run the checks.

Stop and report (do not decide) when: a spec conflict; an invariant would weaken; a frozen interface must change; a
dependency or integration variable the specs do not list; a test needs a later package; the package passes about 5.3k
lines (propose the split); a pending probe would be needed.${p.extra || ''}`

const REPORT = {
  type: 'object',
  properties: {
    status: { type: 'string', description: 'done, or blocked: why' },
    head: { type: 'string' },
    commits: { type: 'array', items: { type: 'string' } },
    files_summary: { type: 'string' },
    shared_file_lines: { type: 'array', items: { type: 'string' } },
    size_source_k: { type: 'number' },
    size_tests_k: { type: 'number' },
    tests: { type: 'string', description: 'fast/slow/integration/doctest counts and red-team test names' },
    sec_rows: { type: 'array', items: { type: 'string' } },
    checks: { type: 'string', description: 'each check and its result; slowest fast test in ms' },
    review: { type: 'string' },
    conflicts_gaps: { type: 'array', items: { type: 'string' } },
    frozen_interface_requests: { type: 'array', items: { type: 'string' } },
    tests_blocked: { type: 'array', items: { type: 'string' } },
    notes: { type: 'string' },
  },
  required: ['status', 'head', 'commits', 'checks', 'conflicts_gaps', 'tests_blocked'],
}

const FINDINGS = {
  type: 'object',
  properties: {
    verdict: { type: 'string', description: 'ready or not ready' },
    findings: { type: 'array', items: { type: 'object', properties: {
      severity: { type: 'string', description: 'important (bug, spec or invariant violation, missing named test) or minor' },
      file: { type: 'string' }, line: { type: 'integer' }, problem: { type: 'string' }, fix: { type: 'string' },
    }, required: ['severity', 'file', 'problem', 'fix'] } },
  },
  required: ['verdict', 'findings'],
}

const LIMIT = args.limit || 4
let active = 0
const waiters = []
const acquire = () => {
  if (active < LIMIT) { active++; return Promise.resolve() }
  return new Promise(r => waiters.push(r))
}
const release = () => { const w = waiters.shift(); if (w) w(); else active-- }

const implement = p => p.skipImpl
  ? Promise.resolve({ status: 'done (implemented earlier; rebased by the lead)', head: p.head || '', commits: [], checks: 'not run in this workflow', conflicts_gaps: [], tests_blocked: [] })
  : agent(brief(p), { label: `impl:${p.pid}`, phase: 'Implement', schema: REPORT })

const reviewStage = (rep, p) => {
    if (!rep || !String(rep.status).startsWith('done')) return { rep, review: null }
    return agent(`Independent code review of M2 package ${p.pid} ${p.name} in the worktree ${wt(p)} (branch ${br(p)}).
Read-only: do not edit, commit or push. The diff under review: \`git -C ${wt(p)} diff ${BASE}...HEAD\`.
The package's requirements: /Volumes/data/wt/m2-plan/PLAN-v3.md §3.1 (definition of done, frozen interfaces) and the
§3.3 entry of ${p.pid}; the spec sections that entry names, read from ${wt(p)}/specs/; CLAUDE.md §3's rules.
Look for: correctness bugs; a spec rule implemented differently from the spec text; a test the entry names that is
missing, misnamed or does not assert what the spec says; a SEC row (red-team test, module redteam, name
sec_<area>_<nn>_...) missing; a determinism leak (direct clock, uuid, randomness, env, process outside a system
module); unsafe code; a secret that could reach a log, error or audit payload; a placeholder body; a dependency not in
spec 00 §12; a shared-file edit that is not an additive sorted line. You may run the package's scoped tests
(CARGO_BUILD_JOBS=2 nice -n 10 cargo nextest run -p <crates> --lib --locked, PATH with $HOME/.cargo/bin) but no
workspace-wide command. Report each finding with file, line and a concrete fix. Do not report style preferences.`,
      { label: `review:${p.pid}`, phase: 'Review', schema: FINDINGS }).then(review => ({ rep, review }))
}

const fixStage = (r, p) => {
    if (!r || !r.review || !r.review.findings.length) return { ...r, fix: null }
    return agent(`You are continuing M2 package ${p.pid} ${p.name} in the worktree ${wt(p)} (branch ${br(p)}). An
independent reviewer reported the findings below. Verify each against the code and the specs; fix the real ones (skip
a wrong one and say why), re-run the package's scoped checks (cargo fmt --all -- --check; CARGO_BUILD_JOBS=2
NEXTEST_TEST_THREADS=4 nice -n 10 cargo clippy -p <crates> --all-targets --all-features --locked -- -D warnings;
the same prefix with cargo nextest run -p <crates> --lib --locked; cargo xtask dag; cargo xtask invariants), and commit
(subject \`<crate>: <summary>\`, body, last line "Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>").
Same rules as the package brief: no workspace-wide commands, no gates, stop and report on a spec conflict, an
invariant change, a frozen-interface change or a missing dependency. Findings (JSON):
${JSON.stringify(r.review.findings)}`,
      { label: `fix:${p.pid}`, phase: 'Fix', schema: { type: 'object', properties: {
        head: { type: 'string' }, applied: { type: 'integer' }, skipped: { type: 'array', items: { type: 'string' } },
        checks: { type: 'string' }, blockers: { type: 'array', items: { type: 'string' } },
      }, required: ['head', 'applied', 'skipped', 'checks', 'blockers'] } }).then(fix => ({ ...r, fix }))
}

const chain = async p => {
  if (!p.light) await acquire()
  try {
    const rep = await implement(p)
    const r = await reviewStage(rep, p)
    return await fixStage(r, p)
  } finally {
    if (!p.light) release()
  }
}

const results = await parallel(PKGS.map(p => () => chain(p)))
return results.map((r, i) => ({ pid: PKGS[i].pid, ...r }))