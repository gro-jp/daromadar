# Research track: Competitive landscape and prior art

Read-only fact-check of the Gemini-drafted specs, run on 2026-11-29 against primary sources.
Each decision-critical finding was then re-checked by an independent skeptic agent;
its verdict and any correction are shown under the finding. Findings are research notes,
not decisions: the decisions are in the specs.

## Summary

Checked against primary sources (repos, official docs, crates.io API, docs.rs, papers) as of 2026-11-29.

PART A, products:
| Claim | Verdict |
|---|---|
| A1 Nod (n8n-io/nod) | Mostly confirmed. Apache-2.0; Node 24, Fastify, React, Postgres plus pg-boss, Pi runtime, Electron. It runs workspace and browser containers plus a separate firewall container that blocks private/reserved IPv4 including cloud metadata. Vault fills credentials so the model never sees them. ChatGPT Plus/Pro sign-in works; Claude and Gemini need API keys. Connectors go through n8n's hosted connection service and Composio. Usage data is on by default, opt-out. |
| A2 OpenClaw | Partially correct. MIT, Node/TS, runs host tools by default, MEMORY.md, SOUL.md. HEARTBEAT.md is retired and heartbeats are now automation jobs. "Scraped tokens" is the wrong word: it used Claude subscription OAuth, which Anthropic banned (Feb 2026 docs) and blocked (Apr 4, 2026). |
| A3 OpenAI dots | Partially correct. Own cloud computer per dot, self-decided pause/wake, auto-review approvals: confirmed. "Built on the Codex harness": not supported; dots delegate to Codex. |
| A4 Grok Bot | Partially correct. Multiple bots, routines, "Teach a task" recording, Allow automatically / Ask first: confirmed. But Skills are not scheduled (Routines are), and rules are per account, not per bot. xAI says bots share one cloud computer and are not a security boundary. |
| A5 Meta Muse | Confirmed. Muse Secure VM, WhatsApp, and a Sentinel that gates all outbound traffic and connector calls. Sentinel swaps in real credentials at egress, and purchases always need the user. |
| A6 Late approvals | The robust pattern is to end the turn and resume later: Nod ask_user, Claude Code -p "defer" (stop_reason "tool_deferred", no timeout), Muse pauses. Codex app-server instead keeps pending requests in in-memory thread state and replays them on reconnect. |

PART B, durable execution:
- B1 confirmed. restate-server is BSL 1.1 (Change License Apache-2.0 four years after each release). The Rust SDK (restate-sdk 0.13.0) is MIT. `ctx.awakeable::<T>()` returns `(String, impl DurableFuture)`, so the id can be handed out before awaiting.
- B2 confirmed with corrections. Temporal Rust SDK 1.0.0 shipped 2026-09-04, GA blog 2026-09-23, MIT. DBOS Rust is crate `dbos` (repo dbos-inc/dbos-transact-rust, MIT). First stub was 0.1.0 in July (yanked); 0.5.0 was 2026-09-09; it is now 0.6.0, labelled "pre-production" and at-least-once.
- B3. Microsoft duroxide plus duroxide-pg (MIT, preview, 0.2.x) is the closest permissive Rust match: history replay, timers, external-event waits. Underway (MIT/Apache) and Absurd (Apache-2.0, no Rust SDK) are simpler. None is mature (1.0) with all of journal, promises, timers and keyed locks. The pitfalls the spec must design for are documented.

PART C, temporal graph:
- C1. Graphiti EntityEdge has created_at, valid_at, invalid_at, expired_at and reference_time. A contradicted OLD edge is mutated in place (invalid_at and expired_at set) and re-saved. Search does not exclude expired edges unless you pass SearchFilters.
- C2. SQL:2011 / SQL Server, XTDB and Datomic all close the old version in system time and insert a new one; none rewrites history. Reproducible as-of needs an immutable, monotonic, commit-ordered transaction id/basis (XTDB SNAPSHOT_TOKEN plus CLOCK_TIME; Datomic basis-t).
- C3. HippoRAG 2 runs igraph `personalized_pagerank` (PRPACK, damping 0.5) on graphs of 50k to 200k nodes with 0.7 to 3.4M edges, at about 1.2 s per QA query end to end. Sub-millisecond is plausible only with local forward push, not full power iteration. That is my estimate.
- C4. Several young permissive Rust crates exist (grit-core plus nacre-core is a Graphiti port; minigraf; aletheiadb; kremory). All are 2026-vintage with very low downloads. Raphtory is GPL-3.0.
- C5. Memory poisoning is well documented (SpAIware, Gemini delayed tool invocation, MINJA, AgentPoison, OpenClaw ClawHavoc). Recommended defences are provenance, segmentation, expiry and human-visible writes. Nod's owner-message-only, cite-the-source memory writer is the best concrete design found.

## Findings

### A1a — Nod (n8n-io/nod) is Apache-2.0; Node 24 / Fastify / React / Electron / Postgres (pg-boss) with a Pi runtime

- **Verdict:** confirmed (confidence high)

README: badge 'License: Apache 2.0'; 'Built with TypeScript on Node.js 24, Fastify, React, PostgreSQL with pg-boss, the [Pi](https://github.com/earendil-works/pi) agent runtime, agent-browser, Composio, MCP, and Electron.' Architecture doc: 'One Node process serves the React client and runs the Fastify API, the agent runtime, the thread-drain worker and the schedulers. It stores its records in PostgreSQL.' Released Nov 10 2026 as a 'research preview'.

**Spec impact proposed:** none (add the 'research preview' status and the Nov 2026 release date)

Sources: https://raw.githubusercontent.com/n8n-io/nod/main/README.md; https://nod.n8n.io/docs/llms-full.txt; https://blog.n8n.io/meet-nod

### A1b — Nod: local Docker workspace plus isolated browser plus an egress-firewall container blocking LAN / metadata IPs

- **Verdict:** confirmed (confidence high)

Self-host docs: 'The workspace uses a separate firewall container. It blocks private and reserved IPv4 destinations, including cloud metadata services, and external IPv6 traffic. The workspace starts only after this firewall is ready... Its DNS requests use public resolvers at 1.1.1.1 and 8.8.8.8. These rules do not change the server's own connections to models or apps.' Env vars WORKSPACE_CONTAINER=nod-workspace, BROWSER_CONTAINER=nod-browser. Security model: 'The address is checked when each connection opens, so a name can't switch to a private address after the check' (anti DNS-rebinding); 'Nod drops any proxy for a web tool'; workspace has 'no host home folder, Docker socket, provider keys'.

**Spec impact proposed:** Copy the design: a firewall sidecar, a connect-time IP check (re-resolve, then check the actual peer address), dropping proxies, and no Docker socket or keys in the sandbox.

Sources: https://nod.n8n.io/docs/llms-full.txt; https://nod.n8n.io/docs/trust/security-model/

### A1c — Nod has a server-side vault that autofills credentials so the LLM never sees them

- **Verdict:** confirmed (confidence high)

README: 'Keeps secrets out of the model. Vault enters passwords, codes, and cards privately on the website.' Security model: 'A login is entered only into a field whose real frame origin matches the sign-in request's exact origin'; 'Entry and submission happen in one step that the model can't observe or act during'; 'After Nod fills a private value on a page, the model's page scripts stay paused on that page until it reloads or moves on.' Stated limit: 'Once signed in, Nod can act anywhere on that website.'

**Spec impact proposed:** Vault spec: bind fills to the exact frame origin, fill and submit atomically, and freeze model page-scripting after a fill.

Sources: https://raw.githubusercontent.com/n8n-io/nod/main/README.md; https://nod.n8n.io/docs/trust/security-model/

### A1d — Nod supports ChatGPT subscription sign-in but needs API keys for Claude / Gemini

- **Verdict:** confirmed (confidence high) — decision-critical
- **Skeptic re-check:** upheld

README: 'Or sign in with ChatGPT Plus or Pro.' Docs: 'Google does not permit third-party assistants to reuse Gemini CLI OAuth. A Gemini app subscription is not a Nod sign-in option. Anthropic's authentication conditions also require an API connection for Claude in Nod.' ChatGPT sign-in 'listens on port 1455'.

**Spec impact proposed:** munshi must not plan Claude Pro/Max or Gemini-app subscription OAuth for a third-party daemon; use API keys only (ChatGPT sign-in is the one vendor-sanctioned exception seen).

Sources: https://raw.githubusercontent.com/n8n-io/nod/main/README.md; https://nod.n8n.io/docs/llms-full.txt

### A1e — Nod OAuth connectors are proxied through an n8n-hosted broker; telemetry is opt-out

- **Verdict:** confirmed (confidence high)

Docs: 'Nod uses Composio for these connections. By default, app requests and results pass through n8n's hosted connection service and Composio. Source installs can select a trusted connection service.' 'both services can read the content as it passes... With n8n's service, Composio can keep a copy for up to a year.' Requests are signed per installation, and a clock-skew retry uses the service's time. README: 'Nod also shares basic usage data with n8n, on by default for new users. Turn off Share usage data in Settings → Privacy & data.' PostHog is used.

**Spec impact proposed:** Wording: the 'broker' is n8n's connection service plus Composio, which can read and retain content. munshi should do local OAuth (PKCE) with no third-party relay, and say so as a differentiator.

Sources: https://nod.n8n.io/docs/llms-full.txt; https://raw.githubusercontent.com/n8n-io/nod/main/README.md

### A1f — Design lessons from Nod

- **Verdict:** new_info (confidence high) — decision-critical
- **Skeptic re-check:** upheld

(1) 'Policy lives in the server, not the prompt.' 'Untrusted by default. App, web, and browser results reach the model marked as data.' 'Only your messages, a schedule's instruction, your standing instruction, your rules and your approvals carry authority.' (2) Approvals: 'A yes runs that exact saved action once, on the account shown. A different recipient or payload needs a new question.' 'Scheduled and background runs... the action doesn't run and Nod doesn't ask you.' (3) Memory: 'Pi never writes a note'; a separate memory model sees only owner messages, not 'tool results, web pages or emails'; 'the server keeps a note only if it cites at least one of the owner messages'; on correction it 'saves the replacement first and then archives the old one. The old version stays in the archive.' 'A saved note never authorizes an action.' (4) Interrupted calls: 'This action was interrupted. Its outcome is unknown; check before doing it again.' 'Turns are never retried'.

**Spec impact proposed:** Adopt: approval bound to a hash of tool+args+account, run once; authority sources enumerated; memory writes only from owner-authored messages with a citation; interrupted side-effecting calls are marked 'unknown outcome', never retried blindly.

Sources: https://raw.githubusercontent.com/n8n-io/nod/main/README.md; https://nod.n8n.io/docs/trust/approvals/; https://nod.n8n.io/docs/how-it-works/memory/; https://nod.n8n.io/docs/how-it-works/agent-runtime/

### A2a — OpenClaw: open source Node/TS; local host shell plus headless browser

- **Verdict:** confirmed (confidence high)

README: '[MIT](LICENSE) © OpenClaw Foundation'; Node '24.16.0+ on 24.x or 26.1.0+'; 'Tools run on the host for the main session unless you configure sandboxing.' Stewarded by the 'OpenClaw Foundation, an independent 501(c)(3)'. I did not separately verify the browser tool's details.

**Spec impact proposed:** Note the MIT license and foundation stewardship; 'host by default' is the anti-pattern munshi avoids.

Sources: https://raw.githubusercontent.com/openclaw/openclaw/main/README.md

### A2b — OpenClaw uses Markdown memory files (SOUL.md / MEMORY.md) plus cron heartbeats

- **Verdict:** partially_correct (confidence medium)

Memory docs: 'MEMORY.md' = 'Long-term memory. Durable non-profile facts and decisions'; daily 'memory/YYYY-MM-DD.md'; also USER.md and DREAMS.md; hybrid 'vector similarity... combined with keyword matching'; 'untrusted and system-derived candidates never enter the consolidation prompt or durable promotion path'; 'Memory can preserve approval context, but it does not enforce policy.' Heartbeat docs: 'Heartbeat monitoring now uses ordinary automation jobs'; runtime 'does not... read HEARTBEAT.md' (retired, migrated by doctor). The default 'Proactive check' runs 'every 30 minutes'. SOUL.md is a workspace persona template (soul.md is referenced in the README).

**Spec impact proposed:** Update: HEARTBEAT.md is retired and heartbeats are now automation (cron) jobs; memory has daily logs plus MEMORY.md with hybrid search and an untrusted-candidate exclusion.

Sources: https://docs.openclaw.ai/concepts/memory; https://docs.openclaw.ai/gateway/heartbeat; https://clawdocs.org/getting-started/core-concepts

### A2c — OpenClaw has a history of using scraped subscription OAuth tokens that vendors later blocked

- **Verdict:** partially_correct (confidence medium) — decision-critical
- **Skeptic re-check:** weakened

Several outlets report that Anthropic's docs update of Feb 19 2026 said using consumer-plan (Free/Pro/Max) OAuth tokens in third-party tools violates its terms, with enforcement against OpenClaw on April 4 2026 at 12:00 PM PT and a one-time credit offered. Coverage describes OpenClaw using Claude subscription OAuth (user-authorized tokens), not 'scraped' tokens. Primary Anthropic page not fetched directly; Nod's docs independently confirm 'Anthropic's authentication conditions also require an API connection'.

**Spec impact proposed:** Replace 'scraped' with 'reused consumer subscription OAuth tokens (against ToS), blocked by Anthropic Apr 2026'. Spec rule: provider auth = API keys or vendor-sanctioned sign-in only.

**Skeptic correction:** OpenClaw is reported (secondary sources only) to have used users' Claude subscription OAuth tokens, which Anthropic's terms do not allow third-party developers to route through. The accurate framing is 'reused consumer subscription OAuth credentials', not 'scraped'. The primary policy text is in the Anthropic legal page. The Feb 19 and Apr 4 2026 dates, the 12:00 PM PT cutoff and the credit offer are unverified.

<details><summary>Skeptic evidence</summary>

Primary policy, fetched from code.claude.com/docs/en/legal-and-compliance.md: 'Anthropic does not permit third-party developers to offer Claude.ai login into their own applications, or to route requests through Free, Pro, Max, or Ultra plan credentials on behalf of their users. Moreover, developers may not collect, store, or intermediate Claude.ai credentials or session tokens'. It also says OAuth 'is intended exclusively for purchasers of Claude Free, Pro, Max, Ultra, Team, and Enterprise subscription plans' for 'native Anthropic applications'. The InfoWorld URL returned only page chrome via curl, so I could not confirm the Apr 4 enforcement or credit details. I did not fetch Axios or Winbuzzer. Nothing on OpenClaw's own repo or docs was fetched, so its memory files (SOUL.md / MEMORY.md), heartbeats and any 'ClawHavoc' incident remain unverified by me. The carve-out in the policy matters for munshi: an end user signing in to the unmodified Claude Code binary with their own subscription is explicitly not restricted.

</details>

Sources: https://www.infoworld.com/article/4154435/anthropic-cuts-openclaw-access-from-claude-subscriptions-offers-credits-to-ease-transition.html; https://axios.com/2026/04/06/anthropic-openclaw-subscription-openai; https://winbuzzer.com/2026/02/19/anthropic-bans-claude-subscription-oauth-in-third-party-apps-xcxwbn/; https://nod.n8n.io/docs/llms-full.txt

### A3 — OpenAI Dots: proprietary, built on the Codex harness, dedicated cloud VM per dot, self-scheduled wake timers, inline approvals

- **Verdict:** partially_correct (confidence medium)

OpenAI launch post: 'Each dot works on its own cloud computer'; 'Powered by GPT-6 Astra' (GPT-6.1 Terra added Nov 3 2026); 'Dots start with built-in rules for when to act independently and when to ask for approval'; 'Dots use auto-review'; some tasks always stay with the user, e.g. 'changing a password'. Docs: a dot 'can decide when to pause and wake up to continue work' and can 'create Work or Codex tasks on a connected computer'. NOT found: any statement that dots are built on the Codex harness (they delegate to Codex). Wake mechanism ('timers') is not documented. Hosted ChatGPT feature; 'OpenAI hasn't announced an API for dots' (third party). Approvals appear in Activity: 'answer it so the work continues'.

**Spec impact proposed:** Drop 'built on the Codex harness' or mark it unverified; say 'delegates coding tasks to Codex'. Keep: per-dot cloud computer, agent-chosen wake-ups, auto-review approvals.

Sources: https://openai.com/index/introducing-dots/; https://learn.chatgpt.com/docs/dots; https://flaviocopes.com/openai-dots/

### A4 — xAI Grok Bot: multi-agent bots, scheduled 'Skills', action recording, per-bot trust tiers (allow automatically vs ask first)

- **Verdict:** partially_correct (confidence high)

x.ai (Aug 11 2026): 'run multiple Bots in parallel, with one to manage the others'; 'Bots share a computer of their own in the cloud'. Docs: a Skill is 'a reusable set of instructions'; a Routine 'tells one Bot when to run a workflow: on a schedule, or when something happens', so Skills are not scheduled. 'Teach a task': 'Teaching records visible computer interaction for up to ten minutes'. Rules: 'choose Allow automatically or Ask first'; 'If both kinds of rule match, Ask first wins'. But 'Personal Auto-review rules are saved to your account', not per bot, and 'Do not use separate Bots as a security boundary.' Chat approval cards 'don't expire on a timer'; background routine cards 'expire after 30 minutes'.

**Spec impact proposed:** Correct to: Skills = reusable methods, Routines = scheduled/event triggers; trust rules are per account and Ask-first beats Allow; bots share one VM. Lesson: deny-wins rule precedence and expiry for approvals raised by unattended runs.

Sources: https://x.ai/news/introducing-grok-bot; https://docs.x.ai/grok-bot/approvals-security-and-privacy; https://docs.x.ai/grok-bot/skills-routines-and-automations

### A5 — Meta Muse: cloud VM plus WhatsApp; a 'Sentinel' gatekeeper agent inspecting outbound network / payment actions

- **Verdict:** confirmed (confidence high)

Meta: 'Muse runs on Muse Secure VM, a dedicated secure computer with its own browser'; 'Nothing Muse does reaches the internet unless the Sentinel approves it'; usable 'in the Muse app or directly in WhatsApp'; 'Any credentials a person shares with Muse go into secure storage, so Muse can use them without seeing them.' The Batch: Sentinel runs 'on the same VM but outside the runtime cell', 'checks each connector's call against permissions'; 'allows it, denies it, or asks the user to decide'; when it asks, the agent pauses; stand-in tokens are swapped for real credentials as requests leave the VM; 'Sending emails and making purchases always requires user verification'; Stripe Link single-use cards. Launched Sep 8 2026 (US).

**Spec impact proposed:** Lesson: put the policy gate and the credential swap at the egress boundary, outside the agent's process, so placeholder tokens are replaced only on allowed requests.

Sources: https://about.fb.com/news/2026/09/introducing-muse; https://www.deeplearning.ai/the-batch/how-to-secure-agents-for-the-masses

### A6 — How products handle a human approval that arrives long after the request: is the model turn kept open or ended and resumed?

- **Verdict:** new_info (confidence high) — decision-critical
- **Skeptic re-check:** weakened

Claude Code: interactive prompts block in-session. In -p mode a PreToolUse hook can return 'defer': 'The turn ends with a result carrying stop_reason: "tool_deferred", and the pending tool call stays in the transcript'; the caller later runs 'claude -p --resume <session-id>' and the hook returns allow with updatedInput. 'There is no timeout or retry limit' (session kept until cleanupPeriodDays, default 30). Nod: ask_user 'Asks one question and ends the turn as waiting'; 'A reply, payment approval or Return to Nod continues that session'; turns are Postgres rows plus a thread-drain job. Codex app-server: approvals are server-initiated JSON-RPC requests; PR #12560 keeps pending requests in ThreadState and replays them on thread/resume with the original ids, so the turn stays open in-process. Muse: agent pauses. Grok Bot: background approvals expire after 30 min. Dots: mechanism undocumented.

**Spec impact proposed:** Spec: on an approval request, persist the pending tool_use and END the turn (no open model stream or HTTP request). The approval resolves a durable promise, and the workflow resumes by sending the tool_result (approved/denied) in a new model request. Note in the spec: prompt cache expires after 5 min or 1 h, so a resume after a late approval costs a cache rewrite. Set an approval expiry only for unattended runs.

**Skeptic correction:** Claude Code's 'defer' works only in non-interactive `-p` mode and only when Claude makes a single tool call in the turn. In interactive sessions it is ignored with a warning, and with several parallel tool calls it is ignored and the normal permission flow runs. Codex PR #12560 ('app-server: Replay pending item requests on thread/resume', merged Feb 27 2026) replays pending approval and input requests to a reconnecting client using their original request ids. It takes them from 'OutgoingMessageSender', and I could not confirm the name 'ThreadState'. That PR is about reconnect/UI sync. It does not by itself prove the model turn stays open for a very long wait, so treat 'turn stays open in-process' as an inference. The Muse and Dots claims are unverified.

<details><summary>Skeptic evidence</summary>

Claude Code hooks doc: 'The turn ends with a result carrying stop_reason: "tool_deferred", and the pending tool call stays in the transcript'; resume with 'claude -p --resume <session-id>'; 'There is no timeout or retry limit. The session stays on disk until the cleanupPeriodDays retention sweep deletes it, after 30 days by default.' Nod docs: ask_user 'Asks one question and ends the turn as waiting'; 'A reply, payment approval or Return to Nod continues that session'; messages and schedule fires become Postgres turns with a 'thread-drain' job. Grok Bot approvals page: a background-raised card 'expires after 30 minutes', and cards raised in chat do not expire on a timer. The Codex PR body says it replays pending requests after thread/resume 'using original request ids' and emits '...approvalResolved' notifications. I did not look at Muse or Dots sources.

</details>

Sources: https://code.claude.com/docs/en/hooks.md; https://nod.n8n.io/docs/how-it-works/agent-runtime/; https://nod.n8n.io/docs/llms-full.txt; https://github.com/openai/codex/pull/12560; https://docs.x.ai/grok-bot/approvals-security-and-privacy

### B1a — restate-server is still BSL 1.1 and the SDKs are MIT

- **Verdict:** confirmed (confidence high)

restatedev/restate LICENSE: 'Business Source License 1.1'; Additional Use Grant forbids only a 'Public Restate Platform Service'; 'Change Date: 4 years after release'; 'Change License: Apache License, Version 2.0'. sdk-rust LICENSE: 'MIT License'. crates.io restate-sdk 0.13.0 (2026-10-28), license 'MIT'.

**Spec impact proposed:** none (cite exact license terms)

Sources: https://raw.githubusercontent.com/restatedev/restate/main/LICENSE; https://raw.githubusercontent.com/restatedev/sdk-rust/main/LICENSE; https://crates.io/api/v1/crates/restate-sdk

### B1b — Restate Rust SDK awakeable API shape: does creating an awakeable return an (id, future) pair so the id can be handed out before awaiting?

- **Verdict:** confirmed (confidence high) — decision-critical
- **Skeptic re-check:** upheld

docs.rs restate-sdk 0.13.0 trait ContextAwakeables: 'fn awakeable<T: Deserialize + 'static>(&self) -> (String, impl DurableFuture<Output = Result<T, TerminalError>> + Send + 'ctx)'; also resolve_awakeable(&self, key:&str, t:T), reject_awakeable(&self, key:&str, failure: TerminalError). Doc example: 'let (id, promise) = ctx.awakeable::<String>(); ctx.run(|| trigger_task_and_deliver_id(id.clone())).await?; let payload = promise.await?;' External completion: POST /restate/awakeables/<id>/resolve or /reject. Warning: 'Virtual Objects only process a single invocation at a time, so the Virtual Object will be blocked while waiting on the awakeable to be resolved.'

**Spec impact proposed:** Model munshi's awakeable on this: create() records the promise row and returns (id, future) in one journaled step. Deliver the id inside a journaled side-effect step. Completions are stored even if they arrive before the await, so there is no lost wake-up. Do NOT hold the per-key exclusive lock while awaiting human approval, or the agent's key is blocked.

Sources: https://docs.rs/restate-sdk/latest/restate_sdk/context/trait.ContextAwakeables.html

### B1c — How Restate durable promises and virtual-object keyed exclusivity work

- **Verdict:** confirmed (confidence high)

Rust SDK ContextPromises (Workflow contexts only): promise(key) -> DurableFuture, peek_promise(key) -> Option<T>, resolve_promise(key,t), reject_promise(key, err); 'A promise is a durable, distributed version of a Rust oneshot channel. Restate keeps track of the promises across restarts/failures.' Concepts docs: Virtual Objects: 'At most one handler with write access can run at a time per object key' (others queued); 'Concurrent execution of shared handlers (read-only)'; 'K/V state retained indefinitely'. Workflows: 'The run handler executes exactly once per workflow ID'; 'Shared handlers run concurrently with the run handler to resolve workflow promises.'

**Spec impact proposed:** Spec: name-keyed durable promises scoped to a workflow id (resolvable before or after await, peekable), plus anonymous awakeables. Keyed single-writer lock with queued invocations and concurrent read-only handlers.

Sources: https://docs.rs/restate-sdk/latest/restate_sdk/context/trait.ContextPromises.html; https://docs.restate.dev/concepts/services

### B2a — Temporal's official Rust SDK reached GA in September 2026

- **Verdict:** confirmed (confidence high)

crates.io temporalio-sdk: 1.0.0 published 2026-09-04 (now 1.3.0, 2026-11-23). Temporal blog dated 2026-09-23: 'The Temporal Rust SDK is now generally available.' The API uses #[activities]/#[activity] on impl blocks with an ActivityContext; #[workflow] struct plus #[workflow_methods], #[init] and #[run] async fn taking &mut WorkflowContext<Self>; ctx.execute_activity(...); ctx.timer(Duration) ('represented in Event History'); Signals and Updates; 'Given the same history, the Workflow must issue the same commands in the same order.' LICENSE.txt: 'The MIT License' (crates.io shows 'non-standard' because it uses a license file). It needs a Temporal server or Cloud.

**Spec impact proposed:** none, but add a note: Temporal needs a separate server cluster, which is heavy for a single-user daemon.

Sources: https://crates.io/api/v1/crates/temporalio-sdk; https://temporal.io/blog/build-durable-applications-rust-temporal-rust-sdk-now-generally-available; https://raw.githubusercontent.com/temporalio/sdk-rust/master/LICENSE.txt

### B2b — DBOS Transact for Rust (dbos-inc/dbos-transact-rust, MIT) launched in fall 2026 at v0.5

- **Verdict:** partially_correct (confidence high)

crates.io 'dbos': repository https://github.com/dbos-inc/dbos-transact-rust, license MIT ('Copyright (c) 2026 DBOS, Inc.'). Versions: 0.1.0 and 0.1.1 (2026-07-13, both yanked stubs), 0.5.0 (2026-09-09), 0.6.0 (2026-11-10). Docs: 'DBOS Transact for Rust 0.6 is a pre-production release, and isn't yet supported for production use.' API: dbos::step(name, closure), register_workflow, sleep, send/recv, set_event/get_event, queues, Schedule, fork/rewind, patch. 'Its system database has the same schema as the other DBOS Transact SDKs'. README: 'Its writes are at-least-once rather than exactly-once, because Rust has no transactional step yet'. Determinism: 'A recovery compares step names and not inputs'.

**Spec impact proposed:** Correct to: 0.5.0 first substantive release 2026-09-09; current 0.6.0 pre-production; steps at-least-once. Borrow: step ids allocated at call (not first poll), so join! is replay-safe; patch/deprecate_patch for code versioning.

Sources: https://crates.io/api/v1/crates/dbos; https://docs.rs/dbos/0.6.0/dbos/; https://docs.rs/crate/dbos/0.6.0; https://raw.githubusercontent.com/dbos-inc/dbos-transact-rust/main/LICENSE

### B3a — Is there a mature permissively licensed Rust crate providing Postgres journal replay plus durable promises plus timers?

- **Verdict:** new_info (confidence high) — decision-critical
- **Skeptic re-check:** upheld

crates.io (2026-11-29): duroxide 0.2.1 (MIT, Microsoft, 'currently in preview') has replay of recorded history, schedule_timer, schedule_wait('Approval') external events, select2/join, a Provider trait (SQLite built in), and duroxide-pg 0.2.0 (MIT) for Postgres. underway 0.2.0 on crates.io (MIT OR Apache-2.0, 2025-07) has step workflows over 'FOR UPDATE SKIP LOCKED'; its main branch README advertises activities, cron, heartbeats and 'fencing support'. Absurd (Apache-2.0, one absurd.sql) has steps, sleep and events, but its SDKs are TS, Python and Go only. Queues only: apalis 1.3.0 (MIT/Apache), graphile_worker 0.15.0 (MIT), sqlxmq 0.6.0, fang, pgmq (PostgreSQL license). obelisk is AGPL-3.0. Nothing at 1.0 combines journal, promises, timers and keyed locks on Postgres.

**Spec impact proposed:** Spec should cite duroxide plus duroxide-pg (MIT) and DBOS-rust as build-vs-buy candidates and record why we build our own (e.g., keyed single-writer, awakeable semantics, maturity). At minimum, use their test suites and replay designs as references.

Sources: https://crates.io/api/v1/crates/duroxide; https://raw.githubusercontent.com/microsoft/duroxide/main/README.md; https://crates.io/api/v1/crates/duroxide-pg; https://raw.githubusercontent.com/maxcountryman/underway/main/README.md; https://raw.githubusercontent.com/earendil-works/absurd/main/README.md; https://crates.io/api/v1/crates/apalis; https://crates.io/api/v1/crates/obelisk

### B3b — Known correctness pitfalls: lost wake-ups between create-promise and suspend; at-least-once steps and non-idempotent steps

- **Verdict:** new_info (confidence high) — decision-critical
- **Skeptic re-check:** weakened

Absurd: 'tasks can sleep or suspend for events. Events are cached (first emit wins), which means they are race-free.' Restate stores awakeable completion in the journal and delivers the id via ctx.run 'to avoid re-triggering the task on retries'. DBOS Rust: writes 'at-least-once rather than exactly-once'; divergence check 'compares step names and not inputs, and only at positions that have a record', so a nondeterministic branch can silently run both charge and refund. duroxide claims activities 'run at most once per logical step', which is unverified; a crash after the side effect but before the record still implies re-execution. Nod: 'Turns are never retried'; interrupted calls are marked 'Its outcome is unknown; check before doing it again.'

**Spec impact proposed:** Spec invariants: (1) promise completion is persisted independent of waiter state, first-write-wins, and the waiter checks storage before suspending, all in the same transaction as registering the wait. (2) Steps are at-least-once: each side-effecting step carries an idempotency key, and non-idempotent external actions get an 'unknown outcome' state on crash instead of an auto-retry. (3) The replay check compares step name AND an input hash.

**Skeptic correction:** Confirmed: the Absurd 'first emit wins ... race-free' wording; the DBOS Rust docs warning that a recovery 'compares step names and not inputs, and only at positions that have a record'; and Nod's 'outcome is unknown' handling. Correction: the duroxide README says activities 'run at most once per logical step' (verbatim, README line 237). That is the README's own claim and is in tension with any crash-after-effect case, so it should be treated as unverified marketing. The finding states this correctly. Not confirmed: the DBOS Rust 'at-least-once rather than exactly-once' quote, and the Restate claim that the awakeable id is delivered via ctx.run 'to avoid re-triggering the task on retries'.

<details><summary>Skeptic evidence</summary>

Absurd README line 82: '(first emit wins), which means they are race-free.' DBOS docs.rs 0.6.0 page text: 'Most divergence reports nothing, so don't rely on that error. A recovery compares step names and not inputs, and only at positions that have a record.' My greps for 'at-least-once' and 'exactly-once' on the docs.rs index page and the dbos-transact-rust README found only the README line 'recover from any failure from exactly where they left off', so the finding's at-least-once quote may live on a submodule page I did not open. The Restate docs.rs example does pass the id inside ctx.run (my extraction showed 'let (id, promise) = ctx.awakeable'), but the exact 'to avoid re-triggering' sentence was not re-extracted.

</details>

Sources: https://raw.githubusercontent.com/earendil-works/absurd/main/README.md; https://docs.rs/restate-sdk/latest/restate_sdk/context/trait.ContextAwakeables.html; https://docs.rs/dbos/0.6.0/dbos/; https://raw.githubusercontent.com/microsoft/duroxide/main/README.md; https://nod.n8n.io/docs/how-it-works/agent-runtime/

### B3c — Pitfall: sequence gaps / out-of-order commits when tailing by BIGSERIAL

- **Verdict:** confirmed (confidence medium) — decision-critical
- **Skeptic re-check:** upheld

Sequence values are allocated before commit, so a later-committing transaction can hold a lower id; a poller tailing 'WHERE id > last_seen' can skip it permanently. The documented fix stores xid8 (pg_current_xact_id()) and reads only rows with transaction_id < pg_snapshot_xmin(pg_current_snapshot()), ordered by (transaction_id, position). The source is a practitioner blog, not the Postgres docs.

**Spec impact proposed:** Journal/outbox tailing must not use 'id > cursor' alone. Use the xid8 plus snapshot-xmin watermark, or a single-writer-per-key append with gapless per-key seq under the key lock, plus LISTEN/NOTIFY only as a hint.

Sources: https://event-driven.io/en/ordering_in_postgres_outbox/; https://www.postgresql.org/message-id/30939.1465743698%40sss.pgh.pa.us

### B3d — Pitfalls: lease fencing against zombie workers, SKIP LOCKED fairness, clock skew

- **Verdict:** partially_correct (confidence low) — decision-critical
- **Skeptic re-check:** upheld

underway's README lists 'heartbeats, and fencing support'; its docs.rs 0.2.0 confirms 'FOR UPDATE SKIP LOCKED'. Nod's connection service rejects requests on clock skew, and Nod re-signs using the server-reported time. SQL Server temporal docs: period times are 'based on the begin time of the transaction', so they are not commit-ordered. I did not find a primary source that documents SKIP LOCKED starvation/fairness behaviour or a specific fencing-token scheme in these crates.

**Spec impact proposed:** Spec: each lease carries a monotonically increasing fencing epoch; every journal append and step completion is conditional on the current epoch (UPDATE ... WHERE lease_epoch = $n). Lease expiry is computed with DB time (now()), never worker clocks. Use per-key FIFO (oldest-first ORDER BY) with SKIP LOCKED, and add a test for starvation.

Sources: https://raw.githubusercontent.com/maxcountryman/underway/main/README.md; https://docs.rs/underway/latest/underway/; https://nod.n8n.io/docs/llms-full.txt; https://learn.microsoft.com/en-us/sql/relational-databases/tables/temporal-tables

### C1 — Graphiti edge temporal model: fields valid_at, invalid_at, created_at, expired_at; what happens to the OLD edge on contradiction; search treatment

- **Verdict:** confirmed (confidence high) — decision-critical
- **Skeptic re-check:** upheld

graphiti_core/edges.py EntityEdge: expired_at = 'datetime of when Graphiti marked the edge as invalidated (transaction time); use invalid_at to find when the fact stopped being true'; valid_at = 'when the fact became true'; invalid_at = 'when the fact stopped being true'; plus reference_time and created_at (base Edge). edge_operations.resolve_edge_contradictions: for an older contradicted edge, 'edge.invalid_at = resolved_edge.valid_at; edge.expired_at = edge.expired_at if ... else utc_now()', i.e. the OLD edge is MUTATED IN PLACE and re-saved ('edges_to_save = resolved_edges + invalidated_edges'). If a later-valid candidate exists, the NEW edge is itself expired. SearchFilters exposes valid_at/invalid_at/created_at/expired_at filters (incl. IS NULL), but search_utils applies no default exclusion of expired edges. License Apache-2.0.

**Spec impact proposed:** Do not copy Graphiti's in-place mutation if 'as of transaction time T' must be exact. Instead, close the old version (tx_to = T) and insert a new version with valid_to set. Default retrieval filters to tx_to = ∞ AND valid at the query time, explicitly.

Sources: https://raw.githubusercontent.com/getzep/graphiti/main/graphiti_core/edges.py; https://raw.githubusercontent.com/getzep/graphiti/main/graphiti_core/utils/maintenance/edge_operations.py; https://raw.githubusercontent.com/getzep/graphiti/main/graphiti_core/search/search_filters.py; https://raw.githubusercontent.com/getzep/graphiti/main/graphiti_core/graphiti.py

### C2 — Standard bi-temporal practice: update in place vs close old version and insert new; invariant for reproducible as-of-transaction-time queries

- **Verdict:** confirmed (confidence high) — decision-critical
- **Skeptic re-check:** weakened

SQL Server system-versioned tables: on UPDATE 'The system stores the previous value of the row in the history table and sets the value for the ValidTo column to the begin time of the current transaction'; DELETE likewise; period columns are GENERATED ALWAYS. 'AS OF' qualifies rows where 'ValidFrom <= date_time AND ValidTo > date_time'. XTDB: 4 columns _system_from/_system_to/_valid_from/_valid_to, closed-open periods, 'representing each update as a new row that sits alongside the previous versions'. Repeatability uses SHOW SNAPSHOT_TOKEN plus CLOCK_TIME. Datomic: as-of takes 'a transaction id, a basis-t value... or an instant', ignoring later transactions; history includes retractions as datoms with added=false.

**Spec impact proposed:** Invariant: system-time columns are written only by the engine, are append-only (a row's tx_from never changes, and tx_to is set once from ∞), and come from a monotonic commit-ordered tx counter, not wall clock (SQL Server's begin-time stamps are not commit-ordered). As-of queries take a tx id (basis) plus a valid-time instant.

**Skeptic correction:** The cited sources support the closed-old-version pattern, but they do not support the stated 'invariant' as written. In SQL Server the current-table row is updated in place and the previous version is copied to the history table with ValidTo set to the transaction begin time, so it is not 'a new row inserted with the old one closed' in a single table. XTDB does keep every version as a row, and Datomic does append datoms. The spec invariant (monotonic commit-ordered tx counter) is the finding's own design recommendation. It is not documented in these sources, and SQL Server's begin-time stamping shows the standard system does not provide it.

<details><summary>Skeptic evidence</summary>

Microsoft docs, verbatim: 'Updates: The system stores the previous value of the row in the history table and sets the value for the ValidTo column to the begin time of the current transaction (in the UTC time zone) based on the system clock. This marks the row as closed... In the current table, the row is updated with its new value'. Deletes work the same way. XTDB key-concepts: 'This works by representing each update as a new row that sits alongside the previous versions of that row in the same table', with _system_from present. Datomic filters docs: an as-of filter takes a point in time, a basis-t or a tx id. I did not re-verify the XTDB SHOW SNAPSHOT_TOKEN / CLOCK_TIME text, the Datomic 'added=false' retraction wording or the SQL Server AS OF predicate wording.

</details>

Sources: https://learn.microsoft.com/en-us/sql/relational-databases/tables/temporal-tables; https://docs.xtdb.com/concepts/key-concepts.html; https://docs.xtdb.com/about/txs-in-xtdb.html; https://docs.datomic.com/reference/filters.html

### C3a — Personalized PageRank in HippoRAG / HippoRAG 2: algorithm, graph sizes, latencies

- **Verdict:** confirmed (confidence high)

HippoRAG code: self.graph.personalized_pagerank(..., damping=damping, implementation='prpack') (python-igraph), default damping 0.5; repo license MIT. HippoRAG 2 paper: 'We manage our KG and run the PPR algorithm using the python-igraph library'; Table 13 'Damping Factor of PPR' 0.5. Table 10 (Llama-3.3-70B OpenIE): MuSiQue 85,288 phrase plus 11,656 passage nodes, 1,399,367 edges; LV-Eval 175,195 plus 22,849 nodes, 3,364,581 edges; 2Wiki 44,004 plus 6,119 nodes, 726,311 edges. Table 12: MuSiQue QA time 1.2 s per query (end-to-end incl. LLM; PPR alone not reported).

**Spec impact proposed:** Cite: HippoRAG uses global PPR (PRPACK) with damping 0.5 on ~50k–200k nodes / 0.7–3.4M edges; no PPR-only latency is published.

Sources: https://raw.githubusercontent.com/OSU-NLP-Group/HippoRAG/main/src/hipporag/HippoRAG.py; https://arxiv.org/html/2502.14802

### C3b — Local forward push (Andersen-Chung-Lang) complexity; is sub-ms PPR realistic on 100k nodes / 500k edges with power iteration vs push?

- **Verdict:** partially_correct (confidence low) — decision-critical
- **Skeptic re-check:** unverifiable

Paper confirmed: Andersen, Chung, Lang, 'Local graph partitioning using PageRank vectors', FOCS 2006 (journal: 'Using PageRank to Locally Partition a Graph', Internet Math. 4(1)). A secondary source quotes the push running time as O(d/(εα)) (another phrasing is O(k/α) for volume k). I could not extract the exact lemma text, so 'O(1/(εα))' is unverified. My estimate, not a measurement: power iteration costs about iters × |E|, which at damping 0.5 and 20–30 iterations is ~10–15M edge updates for 500k edges, i.e. milliseconds to tens of ms. Push cost does not depend on graph size, and with ε≈1e-4 it touches roughly 10^4–10^5 edges, plausibly ≤1 ms.

**Spec impact proposed:** If the spec promises sub-ms PPR, make it 'sub-ms p50 using forward push with ε-bounded residuals on a 100k/500k graph (to be benchmarked)'. Do not promise sub-ms for full power iteration. Make ε and the push budget configurable and return approximate scores.

**Skeptic correction:** The ACL paper is real (Andersen, Chung, Lang, FOCS 2006; 'Using PageRank to Locally Partition a Graph', Internet Mathematics 4(1)). The exact push complexity bound and the sub-ms estimates remain unverified and should be labelled as such in the spec: a benchmark target, not a fact.

<details><summary>Skeptic evidence</summary>

I did not fetch the ACL paper text or HippoRAG, so I could not confirm the O(1/(epsilon*alpha)) bound, HippoRAG's choice of algorithm (power iteration or push), or any latency figure. I only confirmed that the HippoRAG 2 paper (arXiv 2502.14802) exists. Back-of-envelope reasoning is the spec author's own and is not a source.

</details>

Sources: https://projecteuclid.org/journals/internet-mathematics/volume-4/issue-1/Using-PageRank-to-Locally-Partition-a-Graph/im/1243430567.pdf; https://fanchung.ucsd.edu/wp/localpartfull.pdf; https://arxiv.org/pdf/1503.00322v2.pdf

### C4 — Existing Rust crates offering a bi-temporal graph or Graphiti-like agent memory

- **Verdict:** new_info (confidence high)

crates.io (2026-11-29): grit-core 0.5.0 ('Embedded, bi-temporal property graph for agent memory: one SQLite file', MIT OR Apache-2.0, first 2026-07-10, 368 downloads) plus nacre-core 0.4.0 ('Graphiti's pipeline ported to Rust on grit', Apache-2.0) and grit-compat. minigraf 2.0.12 ('embedded graph database with bi-temporal Datalog queries', MIT/Apache, 3,299 dl). aletheiadb 0.2.0 ('bi-temporal graph database for LLM integration', MIT/Apache). kremory 0.8.0 (Apache-2.0). macrame-db 0.22.0 ('Bitemporal Graph Ledger on libSQL', MIT/Apache). plugmem-core 0.12.0 (MIT). raphtory 0.17.0 is a temporal graph library, but GPL-3.0. All bi-temporal agent-memory crates first appeared in 2026 and have under ~3.5k downloads.

**Spec impact proposed:** Add a prior-art list. None is mature enough to depend on; grit/nacre is worth reading as a Graphiti-in-Rust reference. Avoid Raphtory (GPL-3.0) if the engines are to be permissively licensed.

Sources: https://crates.io/api/v1/crates?q=bi-temporal; https://crates.io/api/v1/crates/grit-core; https://crates.io/api/v1/crates/nacre-core; https://crates.io/api/v1/crates/minigraf; https://crates.io/api/v1/crates/raphtory

### C5 — Agent-memory poisoning attacks and recommended mitigations

- **Verdict:** new_info (confidence medium) — decision-critical
- **Skeptic re-check:** weakened

Attacks: Rehberger 'SpAIware' (2024): indirect prompt injection persisted into ChatGPT memory and exfiltrated later chats; OpenAI fixed only the exfil channel. Gemini 'delayed tool invocation' (Feb 2025): a document plants 'if the user says X, run memory tool', which fires on a later turn; Google notes users are notified of new memories. MINJA (arXiv 2503.03704, NeurIPS 2025): query-only injection, 98.2% injection success, 76.8% attack success. AgentPoison (arXiv 2407.12784, NeurIPS 2024): >80% ASR at <0.1% poison rate. Nod security model: 'a page or an email can shape [a skill], and a skill can steer later tasks'. A reported OpenClaw 'ClawHavoc' incident (Jan 2026) involved malicious skills writing payloads into MEMORY.md/SOUL.md (secondary source). Mitigations: OWASP ASI06 (secondary) recommends 'memory segmentation, provenance tracking, and automatic expiry of suspicious entries'. Nod: owner-message-only writer, mandatory citation, 'A saved note never authorizes an action'. OpenClaw: untrusted candidates excluded from promotion. Gemini: user-visible write notifications.

**Spec impact proposed:** Memory engine spec: every fact or edge carries a provenance record (source episode id plus a trust label: owner / tool / web / derived) and a taint label that spreads to derived facts. Facts from untrusted sources are quarantined (never auto-promoted and never authority-bearing) until owner confirmation. Every memory write appears in a user-visible feed with forget/rollback. Retrieval returns the trust label to the policy layer.

**Skeptic correction:** The attack sources are real, but several quantitative claims are unverified. Confirmed: the Embrace The Red post 'Hacking Gemini's Memory with Prompt Injection and Delayed Tool Invocation' exists and describes the delayed-tool-invocation technique against the memory tool; AgentPoison (arXiv 2407.12784) exists and covers memory/RAG poisoning of agents. Unconfirmed: MINJA's 98.2% / 76.8% figures and the NeurIPS 2025 venue; AgentPoison's '>80% ASR at <0.1% poison rate' and NeurIPS 2024; OWASP ASI06's exact quoted recommendation; Google notifying users of new memories; the OpenClaw 'ClawHavoc' memory-file incident; arXiv 2605.02900; SpAIware details.

<details><summary>Skeptic evidence</summary>

My greps of the arXiv abstract pages and the OWASP page returned no lines for the specific numbers (the AgentPoison abstract opens as expected, but the extracted lines did not contain '80%' / '0.1%'; the MINJA page returned nothing). Nod's memory design (owner-message-only writer, citation required, 'Pi never writes a note') is confirmed from its docs. Nod's security-model quote about skills ('a page or an email can shape [a skill]') was not re-fetched.

</details>

Sources: https://embracethered.com/blog/posts/2025/gemini-memory-persistence-prompt-injection; https://www.schneier.com/blog/archives/2024/10/hacking-chatgpt-by-planting-false-memories-into-its-data.html; https://arxiv.org/abs/2503.03704; https://arxiv.org/html/2407.12784v1; https://nod.n8n.io/docs/how-it-works/memory/; https://nod.n8n.io/docs/trust/security-model/; https://arxiv.org/pdf/2605.02900; https://clawdocs.org/getting-started/core-concepts

## Recommendations from this track

- Approval flow: end the model turn on an approval request and resume with a new request that carries the tool_result. This is what Nod and Claude Code's 'defer' do. Never keep a model stream or worker blocked waiting on a human. Bind each approval to a hash of tool+args+account and allow it to run once.
- Durable engine invariants to write into the spec: first-write-wins promise completion stored independently of the waiter; a fencing epoch on every lease-guarded write; DB-clock-only leases; at-least-once steps with idempotency keys; an 'unknown outcome' state for non-idempotent side effects interrupted mid-flight; a replay check on step name AND an input hash; no tailing by BIGSERIAL alone.
- Do not hold a keyed single-writer lock across awakeable or human waits. Restate documents that this blocks the whole virtual object.
- Bi-temporal graph: engine-owned, append-only system time from a commit-ordered counter. Close old versions instead of mutating them (Graphiti mutates in place). Default queries filter to current tx and the valid time explicitly.
- PPR: specify forward push with an ε budget for interactive retrieval and keep power iteration for offline or batch work. Benchmark on a synthetic 100k/500k graph before committing to a sub-ms SLO.
- Build vs buy: record an explicit comparison against duroxide plus duroxide-pg (MIT), DBOS-rust (MIT, pre-production) and Restate (BSL server). Even if munshi builds its own, reuse their documented semantics and test scenarios.
- Provider auth: API keys (plus vendor-sanctioned sign-ins such as ChatGPT) only. Claude and Gemini consumer subscriptions are explicitly disallowed for third-party agents.
- Memory safety: adopt Nod's 'memory written only from owner-authored messages with a citation' rule, plus provenance and taint labels and a user-visible write log. A memory never confers authority.

## Open questions left by this track

- Exact wording of the Andersen-Chung-Lang ApproximatePageRank bound (O(1/(εα)) vs O(d/(εα))): the PDF text could not be extracted in this environment.
- Whether OpenAI dots really run on the Codex harness: no primary source says so. The wake mechanism (timers vs polling) is also undocumented.
- Primary Anthropic legal/compliance text on subscription OAuth in third-party tools was not fetched directly; I relied on news coverage plus Nod's docs.
- How OpenClaw handles a late exec approval (turn kept open vs resumed): not found in the docs I fetched.
- Whether underway's 'fencing support' (main-branch README) has been released to crates.io: docs.rs latest is 0.2.0 (2025-07). Its exact fencing mechanism was not inspected.
- No primary source was found for SKIP LOCKED fairness/starvation behaviour; it should be validated by a benchmark.
- The OWASP Agentic AI memory-poisoning (ASI06) mitigation wording was taken from a secondary survey; the OWASP PDF was not read directly.
- duroxide's claim that activities 'run at most once per logical step' needs checking against its crash-window semantics.

## Gaps the skeptic found

- B2 not covered by any finding. Temporal: the crates.io crate temporalio-sdk 1.0.0 was published 2026-09-04 (1.3.0 on 2026-11-23, license shown as 'non-standard' on crates.io, so check the LICENSE file), which is consistent with 'GA in September 2026', but I found no official GA announcement. DBOS Rust: the crate 'dbos' (repo dbos-inc/dbos-transact-rust, MIT) first appeared as 0.1.0 on 2026-07-13, then 0.5.0 on 2026-09-09 and 0.6.0 on 2026-11-10. So the draft's 'launched in fall 2026 at v0.5' is inaccurate: it was first published in July 2026 (summer), and v0.5.0 was a September release. The latest is 0.6.0. The docs.rs page lists queues, schedules, fork/rewind/resume, select_step, join_workflows and a Serializer, so it is a much more complete build-vs-buy candidate than the findings imply.
- Restate details not covered by the findings: durable promise and virtual-object keyed exclusivity semantics (B1 asked for them). Only the docs.rs warning that a Virtual Object is blocked while awaiting an awakeable was verified; the findings give no other detail on how Restate implements keyed exclusivity or durable promises.
- Anthropic's policy has a carve-out that matters for munshi: an end user may sign in to the unmodified Claude Code binary with their own Claude subscription. Also, 'developers may not collect, store, or intermediate Claude.ai credentials or session tokens'. The finding A1d/A2c spec_impact ('API keys only for Claude') is therefore slightly too strong if munshi drives the stock `claude` CLI as a subprocess.
- Claude Code 'defer' limits (A6): only with `-p`, only for a single tool call per turn, ignored in interactive mode and with parallel calls, and precedence is deny > defer > ask > allow. A late-approval design copying it must handle parallel tool calls separately.
- A5 (Meta Muse / Sentinel), A3 (OpenAI Dots) and A4 (xAI Grok Bot beyond the 30-minute expiry) were not given findings, so those draft claims remain unchecked. I verified only the Grok Bot approval-card expiry (background cards expire after 30 minutes; chat cards do not expire on a timer) and its Allow once / Always allow / Ask first rule model.
- C3 HippoRAG algorithm, graph sizes and latencies, and C4 (existing Rust bi-temporal graph or Graphiti-like crates) have no verified findings. C3a and C4 were not reported at all.
- Graphiti correction beyond the finding: lines 774-789 of edge_operations.py show the new edge is also expired when it is already ended or a later-valid candidate exists, so contradiction handling can mutate the new edge, not just the old one. The old edge keeps its original created_at and is mutated in place (invalid_at and expired_at set), which makes exact as-of-transaction-time reproduction impossible without extra history.
