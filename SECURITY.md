# Security policy

daromadar is a personal AI agent that holds secrets, runs tools and drives browsers on your own computer, so
security reports matter to us even at this early stage. This page explains what to report, how to report it, and
what to expect afterwards.

## Supported versions

daromadar is **pre-alpha**. The releases so far (v0.0.x) hold two programs that only print their version and, from M1
on, the zaamin engine as a Rust library; the agent itself does not exist yet.

| Version | Supported |
|---|---|
| `main` branch | yes |
| releases v0.0.x | no: they are snapshots of `main`; a fix is in the next one |

## How to report a vulnerability

**Do not open a public issue, pull request or discussion for a vulnerability.**

Use GitHub private vulnerability reporting on this repository:

1. Open the repository's **Security** tab: <https://github.com/gro-jp/daromadar/security>.
2. Choose **Report a vulnerability** and fill in the form. The form is also reachable directly at
   <https://github.com/gro-jp/daromadar/security/advisories/new>.

Only you and the maintainers can see the report.

If the **Report a vulnerability** button is not shown, private reporting is not switched on yet. Open a public issue
that says only "please enable private vulnerability reporting", with no details of the problem, and wait until it is
enabled before you report.

Please include:

- **What is affected:** crate, file, or spec and section (for example "spec 06 §6.6"), and the commit you looked at.
- **What goes wrong:** the security property that breaks. If you can, name the invariant from the
  [threat model](specs/14-THREAT-MODEL.md) (for example `INV-05`).
- **How to reproduce:** steps, a test case or a proof-of-concept, and your platform (macOS or Linux, Intel or Arm,
  container runtime).
- **Impact:** what an attacker gains, and which attacker from the threat model's adversary list (§5) they would
  have to be.
- **A suggested fix**, if you have one.

Do not include real secrets, tokens or personal data in a report. Use placeholder values.

### Reports against the specs

While nothing is released, most real findings will be design flaws in the specs, for example an invariant that a
specified mechanism does not actually enforce. These put no user at risk today, but they would become real
vulnerabilities once the code is written. Report them privately as well. General questions about the threat model,
with no concrete way around a control, are welcome as normal issues.

## What is in scope

The [threat model (spec 14)](specs/14-THREAT-MODEL.md) defines what daromadar protects, from whom, and the invariants
that must hold. A report is in scope when it shows a way to break one of them. Examples:

| Area | Example finding | Invariant |
|---|---|---|
| Secrets | A vault secret's plaintext reaches a model prompt, transcript, log, trace span, error message or audit row | INV-01, INV-02 |
| Secret use | A secret is sent to an origin other than the one it is pinned to | INV-03 |
| Tool mediation | A side effect runs without passing the tool dispatcher and the policy check, or policy fails open | INV-05 |
| Vendor CLI lockdown | A vendor CLI run by daromadar can use its own built-in host tools (shell, file access) | INV-06 |
| Approvals | An approval is replayed, applied to a different action than the one shown, or given by someone other than the owner | INV-08 |
| Crash safety | An action runs twice after a crash, or an unknown outcome is retried automatically | INV-09 |
| Taint and egress | Untrusted web content lets a run reach new hosts without a fresh approval, or a container reaches anything other than the egress proxy | INV-10, INV-11, INV-16, INV-17 |
| Memory | A stored memory item grants authority, or untrusted memory escapes quarantine | INV-13 |
| Audit | The audit chain can be rewritten without detection by an attacker who cannot also rewrite the external checkpoint | INV-14 |
| Local servers | A loopback server (console, API, MCP) accepts a request without authentication or without Host and Origin checks | INV-15 |
| Build | Test or development features end up in a shipped binary, or a licence or dependency ban can be bypassed | spec 00 §3 (R8), trust boundary TB-14 (spec 14 §3) |

## What is out of scope

- The explicit non-goals of the threat model (spec 14 §1.3): attacks by root, the kernel, or malware running as the
  same OS user; vendor-side compromise or retention of prompts; kernel-level confinement of the vendor CLIs; a model
  doing something unwise that policy allows.
- The documented residual risks (spec 14 §8, R-01 to R-20), unless you show a way past the mitigation the spec
  describes.
- Risks the owner has accepted on purpose: using the `agy` subscription against Google's stated terms (decision D4),
  and approvals from the CLI without a password (decision D8, risk R-20). Both are recorded in
  [`docs/review/REVIEW-2026-11-29.md`](docs/review/REVIEW-2026-11-29.md) §3.
- Vulnerabilities in the vendor CLIs themselves (`claude`, `codex`, `agy`) or in third-party dependencies. Please
  report those to their maintainers. Tell us too if daromadar's use of them makes the problem worse.

## What to expect

daromadar is a small project. We handle reports on a best-effort basis and cannot promise fixed response times.

What we try to do:

1. Acknowledge your report.
2. Assess it against the threat model and tell you whether we consider it in scope.
3. Work on a fix, privately where needed, and keep you informed of progress.
4. Ask for your review of the fix if you are willing.

There is no bug bounty.

## Disclosure

We follow coordinated disclosure. Please give us a reasonable time to fix the problem before you publish details,
and agree a disclosure date with us. When a fix is ready, we publish a GitHub security advisory that describes the
problem and the fix. We credit you in the advisory unless you ask us not to.

If a finding changes the design, the affected spec is updated, with an entry under its "Decisions taken" heading,
and where it fits, a test is added to the security test catalogue in spec 14 §10.
