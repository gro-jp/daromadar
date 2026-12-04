# daromadar user guide

This guide is for people who want to run daromadar on their own computer. You do not need to write code, but in v1
you need to be comfortable with a terminal, installing developer tools and editing short text configuration files.

> **Status: pre-alpha. The agent is not installable or runnable yet.** This page is the table of contents written ahead of
> the code, so you can see the whole planned experience. Each chapter is written when the milestone that ships its
> feature closes. Every command below is the planned interface from
> [spec 09](../../specs/09-CONSOLE-CLI-AND-API.md) and is labelled with that milestone. Milestones are defined in
> [spec 11](../../specs/11-BUILD-PLAN-AND-QUALITY-GATES.md).

## What daromadar will do for you

daromadar is a personal AI agent that runs on your Mac or Linux computer. You give it a task in plain language. It
asks an AI model to work on it, using the official command-line tools of AI subscriptions you already pay for
(Claude Code, OpenAI Codex, Google Antigravity) or an API key, including a local model through Ollama. Whenever the
AI wants to do something with an effect, such as send an HTTP request, fill a login form or write a file,
daromadar checks the action against your policy first and, where your policy says so, asks you. Passwords stay in a
vault the AI never reads. Code and browsing run inside containers. Every action is written to an audit log that
shows if anyone changed it later.

You use it through two surfaces in v1: the `daromadar` command and a web console on your own machine at
`http://127.0.0.1:3939`. There are no chat-app integrations in v1; a mobile app is planned later.

## Before you start

What v1 is planned to need (spec 10 §1–§3):

- A Mac with macOS 14 or later (Intel or Apple silicon), or Linux with systemd.
- At least one way to reach an AI model: a Claude plan, a ChatGPT plan for Codex, Antigravity, an API key, or a local
  model through Ollama.
- PostgreSQL 16 or newer.
- For browser and code tasks, a container runtime: Colima on macOS, Docker Engine or rootless Podman on Linux. The
  planned Colima virtual machine uses 4 CPUs, 8 GB of memory and 60 GB of disk.
- Full-disk encryption is recommended (chapter 10).

To follow progress until the first milestone ships, watch the
[GitHub repository](https://github.com/gro-jp/daromadar).

## Chapters

The milestone column says when the chapter's feature becomes available. Where a feature arrives in steps, the first
milestone gives a basic form and the later ones complete it.

| # | chapter | planned file | available from |
|---|---|---|---|
| 1 | [Installing](#1-installing) | `installing.md` | M2 (build from source), complete in M7 |
| 2 | [First run: `daromadar init`](#2-first-run-daromadar-init) | `first-run.md` | M2 (minimal), complete in M7 |
| 3 | [Connecting your AI subscriptions](#3-connecting-your-ai-subscriptions) | `providers.md` | M2 (Claude), M6 (Codex, Antigravity, API keys, `providers login`) |
| 4 | [Your first task](#4-your-first-task) | `first-task.md` | M2 |
| 5 | [Approvals](#5-approvals) | `approvals.md` | M2 (once, deny), M4 (all four answers) |
| 6 | [The vault](#6-the-vault) | `vault.md` | M4, with browser logins and TOTP in M5 |
| 7 | [Memory](#7-memory) | `memory.md` | M4 |
| 8 | [Schedules](#8-schedules) | `schedules.md` | M4 |
| 9 | [The web console tour](#9-the-web-console-tour) | `console.md` | M7 |
| 10 | [Privacy and what data goes where](#10-privacy-and-what-data-goes-where) | `privacy.md` | M4, updated in M6 |
| 11 | [Troubleshooting with `daromadar doctor`](#11-troubleshooting-with-daromadar-doctor) | `troubleshooting.md` | M7 |
| 12 | [FAQ](#12-faq) | `faq.md` | M2, grows with each milestone |
| 13 | [Uninstalling](#13-uninstalling) | `uninstalling.md` | M7 |

The chapter files do not exist yet. The sections below describe what each one will cover.

### 1. Installing

Planned (available from milestone M2; the complete chapter in M7).

This chapter will walk through installation separately for macOS on Intel, macOS on Apple silicon and Linux with
systemd. v1 is built from source with Rust (`cargo build --release -p daromadar-cli`), then the `daromadar` binary
is copied to `~/.local/bin/`; there are no installer packages in v1. You also need PostgreSQL 16 or newer, and, for
the sandbox and browser tools, a container runtime: Colima on macOS, Docker Engine 25.0.5 or newer or rootless
Podman 5.8 or newer on Linux. The chapter will explain the optional services (ClickHouse with its embedded
ClickStack UI for browsing traces, an OpenTelemetry collector, Qdrant, Valkey), and the simplest route: `daromadar infra render` writes a
compose file that runs the infrastructure in containers, all bound to `127.0.0.1` (spec 10 §3–§4).

### 2. First run: `daromadar init`

Planned (available from milestone M2 in a minimal form; the vault step arrives in M4, the console password and the
remaining steps in M7).

`daromadar init` sets everything up in numbered steps and can be re-run safely after a failure: each step checks
whether it is already done. The chapter will explain each step in order: private directories, configuration files
(`daromadar.toml`, `policy.toml` with the `balanced` or `strict` preset, `routing.toml`), the database and two
database roles (logins: one that sets up tables, one for everyday use), your console password, the vault passphrase
(at least 12 characters, different from the console password), logging in to your AI tools, and an optional
background service. `init` runs the chapter 3 login for each installed tool (from M7); before that, see chapter 3. It will also say what to do when `init` stops and
prints a command for you to run first (spec 10 §6).

### 3. Connecting your AI subscriptions

Planned (Claude from milestone M2; `daromadar providers login`, Codex, Antigravity and API-key providers from M6).

`daromadar providers login <id>` runs each vendor's own sign-in inside a separate profile that belongs to
daromadar, so your normal setup is untouched and daromadar never reads or copies your login. Before the first login
the command prints the vendor's relevant terms word for word, with links, and you type `I accept` to go on. The
chapter will explain what those terms mean for you in plain words, without legal advice:

| vendor | what the terms say, in short | what daromadar does about it |
|---|---|---|
| Anthropic (`claude`) | the unmodified Claude Code binary signed in with your own plan may be used, and `claude -p` draws from your plan's limits; plan limits assume "ordinary, individual usage", which is not defined for an always-on personal agent | uses only the unmodified binary, signs in through Anthropic's own flow, serves only you; API-key mode is ready as a replacement |
| OpenAI (`codex`) | OpenAI's nearest statements (about app-server sign-in) tolerate local, non-commercial use, but none addresses an always-on personal agent; OpenAI recommends API keys for automation and says one `auth.json` copy should serve one job stream (spec 05 §15.2) | runs `codex exec` only; one login per daromadar profile, never a copy of your own `auth.json`; API-key mode available |
| Google (`agy`) | the terms and FAQ say that wrapping `agy` in third-party applications is not supported under consumer plans and can lead to suspension of your account | the project's owner accepted this risk for their own use (decision D4); you decide for yourself. The login screen labels it as such; Google recommends an API key, and daromadar supports that mode |

Each provider can be switched off, switched to API-key mode, or allowed to work unattended. The shipped templates set
`allow_unattended = false` for all three subscription providers. The full quotes are in
[spec 14 §9](../../specs/14-THREAT-MODEL.md#9-vendor-terms-risk-register).

Which provider runs a turn is set in `routing.toml` in your configuration directory (planned, available from milestone
M2). `daromadar init` writes it once and never overwrites it; the template is
[`config/routing.example.toml`](../../config/routing.example.toml). Until milestone M6 the file holds only `claude`,
and `daromadar serve` refuses to start (exit 78) when it names another provider, sets `auth = "oauth_token"` for
claude (available with the vault in M4), or sets `resume = true` for claude (vendor-session resume arrives in
M2b; until then every turn sends the whole conversation again). The error names the key and its line and column and
never repeats the value you typed, in case it was a password pasted into the wrong place. The template runs Claude on
`claude-sonnet-5-5`; change `models.default` to use another model, or set it to `""` for the vendor's default.

### 4. Your first task

Planned (available from milestone M2; browser and code tasks from M5).

The chapter will take one small task from start to finish. You start the daemon with `daromadar serve` (or as a
service), give it a task with `daromadar ask "<task>" --watch`, and watch the transcript and each tool call as they
happen. When the AI asks to do something your policy wants you to see, the CLI shows an approval card and the prompt
`[o]nce  [r]un  [a]lways  [d]eny  [s]kip`. `s` (skip) leaves the card open and keeps watching; you can decide
later. Afterwards `daromadar runs show <run-id> --all` shows the transcript,
every tool call and the tokens used, and `daromadar audit verify` checks the audit log. The chapter will also explain what "outcome
unknown" means: if daromadar crashed in the middle of an action, it never repeats that action by itself; it tells you
and the AI, and you decide.

### 5. Approvals

Planned (available from milestone M2 with `--once` and `--deny`; all four answers and their grants from M4; in the
console from M7).

Every approval card answers the question "may the AI do exactly this?", and you have four answers. The chapter will
explain each with examples:

| answer | CLI | what it allows | example |
|---|---|---|---|
| Once | `daromadar approve <id> --once` | this exact call, one time; a call with any other argument asks again | send this one POST request to `https://api.linear.app` |
| For this run | `--run` | the same kind of action on the same resource until this run ends | keep fetching pages from one site while researching one question |
| Always | `--always` | a permanent rule for this action on this resource, for example one origin and one HTTP method; it expires after 90 days by default (`grants.permanent_ttl`) and the CLI shows the exact rule and asks you to confirm | always allow `POST` to one API you trust |
| Deny | `--deny "<feedback>"` | nothing; your feedback goes back to the AI in its next turn | "not today, ask me again on Monday" |

Some answers are not offered for some actions. "Always" is never offered for running shell commands in the sandbox
or for changing schedules; network-connection cards have no "Once"; budget cards offer only "For this run" or "Deny".
Cards from your own tasks expire after 72 hours, cards from schedules and follow-ups after 12 hours; an expired card
means the action is not taken. Approval decisions from the CLI need no password (decision D8); the chapter will
explain the risk this accepts and how `daromadar grants list` and `daromadar grants revoke` let you review and
remove permanent rules (spec 07 §11, spec 09 §9.3.2).

### 6. The vault

Planned (available from milestone M4; using secrets for browser logins and TOTP codes from M5).

The vault keeps passwords, API keys and tokens encrypted. The AI only ever sees a handle such as
`vault://github/api-token`, never the value. The chapter will show how to add a secret with
`daromadar vault set <handle> --kind <kind> --pin <origin>` (the value is typed at a hidden prompt, never on the
command line), and why every secret needs at least one pin: a pin is the exact website origin, such as
`https://github.com`, where the secret may be sent, and daromadar refuses to send it anywhere else. It will cover
adding a TOTP seed so daromadar can fill one-time codes (`daromadar vault totp`), rotating and removing secrets, and
what happens after a reboot: the vault starts sealed, tasks that need a secret wait in `waiting_unseal`, and you
unlock it with `daromadar vault unseal`. Unlocking through the OS keychain is optional, and the chapter will explain
its trade-off (spec 04, spec 09 §9.3.4, spec 14 R-09).

### 7. Memory

Planned (available from milestone M4).

daromadar remembers facts ("Acme is my employer"), notes and short summaries about people and organisations, and it
keeps the history: when a fact changes, the old version is closed, not overwritten, so you can ask what was true at
a given time. The chapter will explain the three trust levels: what you tell it is `trusted`; what the AI concludes
from your messages is `agent_inferred` until you confirm it; and anything written by a task that read untrusted
content (a web page, a downloaded file) goes into quarantine and waits in a review queue, expiring after 30 days if
you do nothing. It will show `daromadar memory recall`, `remember`, `forget`, `restore`, `timeline` and the
interactive `daromadar memory review`. Forgetting hides an item from the AI but keeps the history; removing content
for good is a separate, audited purge. Memory is data only: a remembered preference never approves an action
(spec 15).

### 8. Schedules

Planned (available from milestone M4).

You can ask daromadar to run a task on a timetable with
`daromadar schedule add <name> --cron "<expression>" --tz <zone> --prompt "<task>"`, list schedules and remove
them. The chapter will explain cron expressions and time zones, the shortest allowed interval (5 minutes by
default), what happens to ticks missed while your computer was off (`--misfire skip`, `run-once` or `run-all`), and
why a schedule needs a provider marked `allow_unattended = true`. It will also explain that the AI can propose a
schedule itself, but under the `balanced` preset you approve it first, and that approvals asked for by a scheduled
run expire after 12 hours (spec 12 §15, spec 09 §9.3.6).

### 9. The web console tour

Planned (available from milestone M7).

The console runs at `http://127.0.0.1:3939` and only accepts connections from your own machine. You log in with the
console password from `init`. The tour will visit each page: the dashboard (what needs you now), runs and run
detail (transcript, every tool call, approvals, token usage), the approval queue with the four answers, memory
(recall, timeline and the review queue), the vault (handles and pins, never values), policies and grants, schedules,
providers, skills, analytics, audit and settings. It will explain why some actions ask for your password again
(vault changes, permanent grants decided in the console, policy changes) and why vendor logins are done in the
terminal, not in the browser (spec 09 §5).

### 10. Privacy and what data goes where

Planned (available from milestone M4; updated in M6 when more providers arrive).

This chapter will list what leaves your computer and what stays. The task text, the memory recalled for it and tool
results (with secrets removed) go to the AI vendor you chose for that turn; that is how a hosted model works, and
the vendor's own retention rules apply. If you do not want prompts to leave the machine, you can use a local model
through an OpenAI-compatible endpoint such as Ollama. Everything else stays local: the database, the audit log, memory,
artifacts and analytics (your own ClickHouse and collector on `127.0.0.1`). The chapter will also cover files the
vendor tools keep in daromadar's profile folders, logged-in browser sessions, why full-disk encryption is
recommended (`daromadar doctor` checks it), and encrypted backups (spec 14 R-14, R-15, spec 10 §10).

### 11. Troubleshooting with `daromadar doctor`

Planned (available from milestone M7).

`daromadar doctor` checks your installation and prints a table with one row per check: id, result (`pass`, `warn`,
`fail` or `skip`), a summary and how to fix it. The chapter will group the checks (platform and folder permissions,
configuration, database, clock, ClickHouse and collector, container runtime and sandbox network, provider binaries,
logins and terms, vault and audit checkpoints, disk space and encryption, the background service) and give the fix
for each common failure. It will explain the exit codes (0 all good, 14 warnings, 9 at least one failure;
daromadar uses one exit-code table for all commands, spec 09 §9.2), `--fix` for safe offline repairs such as folder permissions, and `--live`, which also tests each AI provider and
spends a little of your quota (spec 10 §8).

### 12. FAQ

Planned (first version at milestone M2; new questions are added at each milestone).

Short answers with links into the other chapters. Planned questions include: Do I need an API key? Can I use it with
no subscription at all? Does the AI ever see my passwords? What happens if my computer crashes during a task? Why
did my scheduled task not run? Can I use it on Windows? (No, not in v1.) Will it connect to Slack or Telegram? (Not
in v1.) Is there a mobile app? (Planned for later.)

### 13. Uninstalling

Planned (available from milestone M7).

`daromadar uninstall` removes daromadar step by step and reports each step. The chapter will explain the three
levels: the default (stop and remove the background service and the containers, networks and volumes daromadar
created; the binary is removed by you), `--keep-data` (keep your project and browser-profile volumes), and `--purge`
(also log out of each vendor profile, delete the database and roles (with `--db-admin-url`; otherwise it prints the SQL to run), the infrastructure containers and your config
and data folders). Every destructive step asks first. The last step deletes the checkpoint folder, and the chapter
will explain why that matters for any backup you keep (spec 10 §13).

## Where to go next

- [Documentation map](../README.md) for the other documents.
- [Glossary](../glossary.md) for words such as run, turn, taint, handle and pin.
- [SECURITY.md](../../SECURITY.md) to report a vulnerability privately.
