**Build one restartable, single-owner run before parallelizing the engines.** The first acceptance test should request a tool, persist an approval, stop the daemon, approve after restart, execute the action and show its receipt. Repeat with a crash between effect and receipt. Keep Rust, PostgreSQL, independent engines, Cedar and brokered tools. Revise the guarantees for external effects, historical memory, subscription access and secret capture.

## Part 1

Paths are relative to `/Volumes/data/munshi`. I read both root documents, specs 00–11 and the supplied context. Checks included `rg --files --hidden -g '!.git'`, `uname -m`, `sw_vers`, compiler/CLI versions, `pg_config --version`, `claude --help`, `codex {app-server,exec} --help`, `codex features list` and `agy acp --help`. The Intel host runs macOS 26.7.3 with Rust 1.100.1 and a PostgreSQL 14.7 client. There is no Cargo project. I started no sessions or services. Runtime interoperability, image contents by digest, performance and owner-corpus recall are **(unverified)**.

### CLAUDE.md

- **Blocker, lines 42–45.** A daemon can journal every call it accepts. It cannot reconstruct missing provider usage, unseen native calls or the final totals of a killed subprocess. Record observed calls and attempts durably, distinguish reported, estimated and unavailable fields, and make provider eligibility depend on the required isolation and accounting level. Scrubbing is defense in depth.
- **Major, lines 3–7, 15–31, 34–40.** Separate workspace authorship/license, permitted dependency licenses, native dependencies and shipped image/model contents. A workspace unsafe-code lint does not audit dependencies. Apply the fast-test and coverage gates to defined suites (Q17). Keep the zero-I/O cores and reusable adapter contracts.

### README.md

- **Major, lines 3–13, 33–34.** The table promises implementation readiness, production timings, multi-worker support and Restate/OpenBao switches. The manifest lists no such adapters (00:61–87), and the owner's selected defaults are self-built. Publish a supported-v1 column and a roadmap. Move backend migration, parallel build instructions and timings behind demonstrated acceptance tests.

### specs/00-WORKSPACE-AND-UNIX-DAG.md

- **Major, lines 171–211.** Global MPL permission contradicts CLAUDE.md:18–19. Remove it or specify a named, approved exception. `cargo metadata --no-deps` omits the resolved graph the transitive check needs. Traverse full `cargo metadata --locked --format-version 1` for supported features/targets, distinguishing runtime, build and test edges. Members must opt into workspace lints. [Cargo metadata](https://doc.rust-lang.org/cargo/commands/cargo-metadata.html)
- **Major, lines 17–51, 107–133, 215–229.** A migration filename provides no control-plane contract. Keep standalone engine types independent, adapt clocks/IDs at their boundaries, and keep sensitive randomness in a production CSPRNG. A simulated clock alone cannot reproduce a workflow that reads a different time or ID on replay. Journal nondeterministic inputs. Make ONNX and Valkey optional.

### specs/01-ZAAMIN-DURABLE-ENGINE.md

- **Blocker, lines 9–13, 52–64, 75–93, 182–211.** The API withholds the promise ID, lacks fenced mutations and cannot guarantee once-only effects across a crash. Change the trait and tests as in Q1–Q2. Retain the unique step slot and short `SKIP LOCKED` claim transaction. That SQL takes row locks.
- **Major, lines 102–128, 141–179, 189–199.** There is no path in the claim query for expired pending promises or waiters. Define deadline processing, maximum attempts, terminal cleanup and durable lock handoff. Define cron misfires/DST, enqueue + tick advancement in one transaction, and distinguish reclaims from activity retries. Drop unconditional 2 ms wake and 900-line parity claims.

### specs/02-SURAAGH-VECTOR-ENGINE.md

- **Blocker for replicas, lines 151–164.** A mutable point row and a sequence default are insufficient for change propagation. Updates need records and sequence allocation can precede commit. Remove the convergence promise (Q3).
- **Major, lines 9–12, 27–38, 71–100, 127–135, 168–172.** The filter spec names `Prefix` but the enum omits it. Define empty/mixed filter semantics, query validation, stable ties and one external score convention, e.g. cosine similarity, dot, negative squared L2, all descending. Specify conversions for each adapter. Two-stage rescoring needs original vectors and only reranks retrieved candidates. Measure f16 recall and total resident memory. Backend changes need backfill, parity checks and an atomic cutover. Keep the exact oracle.

### specs/03-SILSILA-BITEMPORAL-GRAPH.md

- **Blocker, lines 33–44, 66–76, 146–149.** Updating an old valid endpoint or recording time changes past answers. The proposed test only examines the diagonal of two independent time axes. Preserve belief revisions and test arbitrary pairs (Q6).
- **Major, lines 80–86, 93–130, 135–142.** Endpoints can refer to nodes in other workspaces under these foreign keys. Add composite workspace FKs, serialize updates to each functional key, and enforce interval validity. Full PageRank, graph copying and the graph/vector dual write need separate fixes (Q7–Q8). Move model-specific token packing to the context assembler. A characters-per-token heuristic cannot enforce a hard limit.

### specs/04-TIJORI-CAPABILITY-VAULT.md

- **Blocker, lines 9–24, 63–94, 112–138.** An authentic old row can still be used after rollback. A valid top-level host does not authenticate a receiving frame. The receiver has arbitrary output and plaintext strings it can clone. Limit use to trusted, operation-specific sinks. Define rollback detection, key slots and capture boundaries (Q9).
- **Major, lines 22–24, 94, 145–148.** The API accepts a whole string, the tests require transformations beyond the stated patterns, and the global matcher retains secret-derived data. Specify a per-stream redactor and its limits. The daemon and authorized recipient see plaintext. Call this an envelope-encrypted credential broker.

### specs/05-SUBSCRIPTION-MULTIPLEXER-AND-MCP.md

- **Blocker, lines 3–12, 47–73, 101–105.** Five denied Claude tools, Codex approval callbacks and an interactive trigger for Antigravity establish neither complete mediation nor entitlement. A turn replay can repeat earlier calls. Gate by verified provider profile, persist individual tool operations and resume from receipts (Q10–Q12).
- **Major, lines 32–41, 51–70, 120–126.** Make usage fields nullable with scope/source. Parse Claude terminal `result.usage`, `modelUsage` and structured `rate_limit_event`, with cost labeled as a list-price estimate. Codex `thread/tokenUsage/updated` includes `last` and `total`. Never sum cumulative snapshots. Use `account/rateLimits/read` where available. ACP `session/new` HTTP config takes `type: "http"`, URL and header pairs. ACP context usage lacks billing splits. agy print-mode `result.usage` exposes more fields. Keep versioned interrupted/parallel fixtures. [Codex app-server](https://developers.openai.com/codex/app-server/) [Antigravity ACP](https://antigravity.google/docs/cli/acp/) [Print usage](https://antigravity.google/docs/cli/headless/)

### specs/06-SANDBOX-PLAYWRIGHT-AND-EGRESS.md

- **Blocker, lines 13–44, 50–59.** Proxy environment variables do not confine arbitrary code, CONNECT conceals HTTPS paths/methods, and always-on screenshots/DOM snapshots can persist a filled secret. Specify packet confinement, an authenticated control channel, and a credential path with capture disabled (Q14). An ARIA tree can contain visible malicious instructions. Keep provenance/taint after parsing.

### specs/07-POLICY-APPROVALS-AND-BUDGETS.md

- **Blocker, lines 9–15, 51–53, 72–97.** Mixed permits give conflicting instructions. Domain-only grants allow a different request to reuse approval. Tainted reads and unrestricted memory writes allow disclosure and lasting instructions. Specify obligation precedence and exact grant scope (Q13).
- **Major, lines 15, 22–47, 60–69, 97.** The example uses Agent/Host/http_fetch while the schema declares Actor/ToolResource/http_get and http_mutate. Validate every policy fixture. Persist grants in PostgreSQL, version the policy and enforce counters atomically.

### specs/08-AUDIT-LEDGER-AND-CLICKSTACK.md

- **Blocker, lines 9–10, 100–106.** An unanchored hash chain permits suffix replacement and truncation. Upstream's deployment guide says its local bundle starts MongoDB, contradicting the stated license guarantee. FerretDB 2 requires the DocumentDB extension, absent from the stock Postgres image. Use a pinned ClickHouse with embedded ClickStack UI and separate collector for local use, verify the exact artifacts, and defer the cluster profile. [ClickStack deployment](https://github.com/ClickHouse/ClickStack/blob/main/DEPLOY.md#local-development-mode) [Embedded ClickStack](https://clickhouse.com/blog/clickstack-embedded-clickhouse) [FerretDB dependencies](https://docs.ferretdb.io/installation/documentdb/deb/)
- **Major, lines 16–46, 52–75, 113–115.** No stable event ID, singular matched rule, nonnullable counts, and blanket prompt/completion retention undermine the analytics. Preserve all determining rules and usage provenance. Normalize inclusive/exclusive cache counts per provider before computing ratios. Store minimal diagnostic fields by default and use one writer per analytical table (Q15).

### specs/09-HARM-UI-AND-CHANNELS.md

- **Blocker, lines 17, 46–59.** A signed callback proves the card's integrity, not the clicker's authority. Bind provider account, stable user/chat ID, workspace, role, proposal digest, expiry and one-use nonce. Deduplicate ingress and decision races. Require owner reauthentication for durable grants and vault changes. A public inbound webhook needs a reachable ingress or relay.
- **Major, lines 13–24, 56–69.** Display only provider-exposed messages/summaries. Authenticate and authorize SSE, escape untrusted output, emit event IDs, reconnect from PostgreSQL or resnapshot after lag. Test CSRF with an authenticated session and invalid token independently of unauthenticated access. “Every table” already disagrees with 01:130–165 and 02:142–159. Specify tenant ownership through keys/parents and actor identity on actions. Keep Maud/HTMX and loopback defaults.

### specs/10-DOCKER-COMPOSE-AND-OPS.md

- **Blocker, lines 12–17, 77–115, 133–137, 166–170.** Both workers name a missing `host-egress` service. The proxy binds host loopback, shared volumes cross runs, and browser IPC is host-wide. Define the control/data paths for both VM and native runtimes, and create disposable workers (Q14).
- **Major, lines 28–75, 133–164.** Remove fallback database passwords and use a least-privilege runtime role distinct from migration/admin. Discover the engine socket from its context. Pin images by digest and inventory distributed packages as well as primary component licenses. Specify launchd/user-systemd login and sealed startup, health/degraded status, migrations, encrypted backup, restore and checkpoint verification. The supplied 14.7 client is evidence of installation only. Choose a supported server release. [PostgreSQL support dates](https://www.postgresql.org/support/versioning/)

### specs/11-PHASED-CLAUDE-CODE-PROMPTS.md

- **Major, lines 3–18, 33–62, 86–110.** The first real provider, sandbox and database integration arrives after most code has been written against mocks. The last command doesn't even start the Qdrant profile used for parity. Implement the vertical slice first, then parallelize against proven interfaces. Give each adapter a live integration job with recovery cases (Q17–Q19).

## Part 2

### Q1. Durable promises and ownership

**Recommendation.** Split allocation from waiting. For example, `p = ctx.promise::<Verdict>("approval", absolute_deadline)`, commit the proposal and a notification outbox row containing `p.id()`, then `ctx.await_promise(&p)`. Replay returns the same handle and original deadline. Only the authenticated approval service can resolve it.

**Reasoning.** In 01:85–89 the first unresolved call returns suspension, so the caller cannot send its ID. Give each logical command a stable slot. On claim, increment a fencing epoch. Every worker mutation, renewal, step append, park, release and completion compares the current epoch, running state and unexpired lease using database time in the transaction. Reject stale owners even if the same worker ID is reused. External sinks need independent idempotency/fencing.

Lock the promise/run in a consistent order. Await atomically returns a terminal value or registers this exact wait, parks the run and relinquishes the lease. An early resolve records the value without requeuing a running worker. A later resolve requeues only its matching parked run. Resolve, reject, timeout and cancellation race through conditional terminal transitions. Enforce expiry at resolution even if the deadline sweeper is late. Return the existing receipt for an identical retry, reject conflicting decisions, and prevent resurrection. Sweep due deadlines even without signals. Add durable release/handoff and ordered, cancellable waiters, with resource scopes and fencing. Never depend on Rust guard destruction after a crash. Persist workflow/codec versions, operation kind, name and input digest, recorded clock/random choices, retry schedule and output. Retain the old handler or explicitly migrate suspended runs. Test stale writes, early resolve, deadline races, lock orphaning and version mismatch.

**Confidence** high.  
**Would change my mind** if an explicit approval-first primitive committed the same handle, outbox and wait atomically.

### Q2. Non-idempotent steps

**Recommendation.** Promise at most one committed logical outcome and replay of that outcome. Retryable activities have at-least-once attempt semantics. Give irreversible actions a stable operation ID and a distinct indeterminate state.

**Reasoning.** Crashes immediately before and after a remote submission can leave identical PostgreSQL rows. Commit intent first, then send the same recipient idempotency key on retries or query by operation ID. A local SQL effect can share the journal transaction. An outbox alone cannot deduplicate a remote receiver. Where the recipient provides no safe reconciliation, record `OutcomeUnknown`, stop automatic retries and require evidence or an explicit operator decision before a new attempt. Exercise both crash windows with a separately durable fake recipient. [Temporal activity semantics](https://docs.temporal.io/activity-definition)

**Confidence** high.  
**Would change my mind** if the recipient guaranteed deduplication for the full recovery window.

### Q3. Wakeups and replicas

**Recommendation.** Ship one host daemon with concurrent tasks, PostgreSQL deadlines/cooldowns and transactional NOTIFY hints. Keep Valkey as an optional wake adapter.

**Reasoning.** Commit LISTEN on a dedicated connection, scan durable state, then drain hints and periodically rescan. Repeat on reconnect. In 02:151–164 writer A allocates 41, B commits 42, a replica advances to 42, then A commits 41. That change is lost to the cursor. A default also does not advance on UPDATE, and 03 uses separate node and edge sequences. If replicas become necessary, serialize revision allocation per workspace/collection under a lock held to commit and append every change/deletion in the same transaction, or use logical decoding with a commit position. Define a consistent initial snapshot, checkpoints, retention, resync and read-your-writes behavior. [PostgreSQL LISTEN](https://www.postgresql.org/docs/14/sql-listen.html) [Sequence semantics](https://www.postgresql.org/docs/14/functions-sequence.html)

**Confidence** high.  
**Would change my mind** about replicas after measured load or an availability requirement that survives loss of the CLI host.

### Q4. Vector index

**Recommendation.** Start with exact f32 search, then wrap a pinned `hnsw_rs` behind the same contract. Use a per-collection reader/writer lock or serialized batched writes. Use ArcSwap to publish completed rebuilds.

**Reasoning.** The crate exposes insertion and filtered search and documents limits on concurrent insertion/search. Use external UUIDs mapped to generation-tagged internal IDs, tombstone overwritten/deleted generations, and build replacements offline with catch-up before publication. Filter results without cutting off necessary traversal through ineligible nodes. Exact-scan small eligible sets. Prove filter semantics and measure recall before adding reduced precision, with version-matched f32 originals for rescoring. Deterministic test inputs are feasible. Identical HNSW topology requires control over RNG, insertion order and concurrency. The 18-case recall matrix belongs in optimized CI with held-out queries, tie rules, selectivity buckets, recall denominator for fewer than ten eligible points, timing and RSS. A two-second bound here is **(unverified)**. [hnsw_rs API](https://docs.rs/hnsw_rs/latest/hnsw_rs/hnsw/struct.Hnsw.html)

**Confidence** high on the architecture, medium on the crossover size.  
**Would change my mind** about owning HNSW if reproducible workloads demonstrated an upstream limitation that an adapter or upstream patch could not address.

### Q5. Local embeddings

**Recommendation.** For an initial English corpus on this Intel CPU, use a local, pinned Model2Vec `potion-base-8M` through `model2vec-rs`. Put inference in a memory embedding adapter usable with any vector backend. Keep model loading out of the geometric index.

**Reasoning.** Static inference avoids ONNX Runtime and transformer execution, at a cost in contextual and word-order sensitivity. Evaluate held-out personal queries, including names, negation and actual working languages. Offer Candle with a small contextual model if it wins, or fastembed/ORT as an explicitly native option. Record model/tokenizer revision, digest, license, dimensions, pooling/normalization and query/passage conventions. Populate a new index generation on model change. Do not assume 768 dimensions. Intel latency and corpus quality are **(unverified)**. [Official Rust implementation](https://github.com/MinishLab/model2vec-rs) [Model card](https://huggingface.co/minishlab/potion-base-8M)

**Confidence** medium.  
**Would change my mind** if a multilingual or contextual model materially improved the owner's held-out retrieval at acceptable CPU latency.

### Q6. Bi-temporal correctness

**Recommendation.** Keep immutable belief versions with independent half-open valid and transaction intervals. Put functional/multivalued cardinality on a workspace predicate definition. Permit typed literal objects as well as node references.

**Reasoning.** At ledger 1, A is believed valid over [0,∞). At ledger 10, learn B took over at valid time 5. The present rule now returns nothing for (ledger 2, valid 8), where A was believed, and nothing for today's view of valid 3, where A remains correct. Preserve the original A with valid [0,∞), transaction [1,10). At 10 insert A valid [0,5) and B valid [5,∞), both current. For bounded corrections split both surviving sides. Query by containment on both axes. Use ordered commit revisions to disambiguate equal timestamps and define the timestamp-to-revision mapping. Same-value evidence or revised confidence creates a revision, deduplicated by source event ID. Version visible node summaries and predicate definitions too. Test future-dated, retroactive, bounded, duplicate and concurrent assertions.

**Confidence** high.  
**Would change my mind** about storing intervals if a replayable assertion/retraction log produced the same answers for arbitrary time pairs.

### Q7. PageRank and graph writes

**Recommendation.** Keep converged power iteration as an offline reference. For live recall, use weighted local residual push with a work limit and deterministic ties. Start with per-workspace locks and batch mutations.

**Reasoning.** Twenty passes over 500,000 edges entail 10 million visits. Finishing in 200 µs requires 50 billion visits/s before temporal filtering, ranking or allocation. Damping 0.85 gives no general 20-iteration guarantee at tolerance 1e-5. Specify direction, nonnegative seed normalization, visible edges, recency clock and redistribution of dangling mass. Return truncation/residual and measure top-k agreement with the reference. I would target warm p95 ≤20 ms **(unverified)** on the named Mac for 20 seeds with a 10,000-edge-examination cap on the 100k/500k fixture. Whole-graph clones per write impose linear time and extra memory. Publish snapshots in batches if contention warrants it. [Local PageRank algorithm](https://fanchung.ucsd.edu/wp/localpartition.pdf)

**Confidence** high on rejecting the original target, medium on the replacement target.  
**Would change my mind** with reproducible latency *and* retrieval-quality measurements across representative graph degrees and temporal views.

### Q8. Memory composition

**Recommendation.** Make facts and notes authoritative in PostgreSQL. Commit a versioned indexing job with each change. Embed evidence-backed fact text and note chunks, plus aliases/entity summaries where useful.

**Reasoning.** A crash or model failure between 03:138's writes leaves one system ahead. Use idempotent jobs keyed by workspace, document, revision and model. Reject stale jobs, propagate tombstones, expose indexing lag and support rebuilds. Hydrate and authorize hits against canonical rows with the requested temporal view before ranking/returning text, including historical revisions for historical recall. Add PostgreSQL GIN full-text search and exact normalized lookup for IDs, paths and aliases. Fuse lexical and vector ranks, then expand graph seeds. Persist source, author, original trust and derivation for memories. Quarantine untrusted-run assertions until corroboration or approval, propagate taint across recall/runs, and keep them out of instruction, preference and grant channels. [PostgreSQL text-search indexes](https://www.postgresql.org/docs/current/textsearch-indexes.html)

**Confidence** high.  
**Would change my mind** about asynchronous indexing if a demonstrated read-after-write requirement could not be met by exact/lexical reads or a revision barrier.

### Q9. Vault, origin and redaction

**Recommendation.** Generate a random vault master key. Wrap it in versioned unlock slots, including a salted Argon2id passphrase slot and optional keychain or age recipient slot. Keep the fresh per-version DEKs and authenticated encryption.

**Reasoning.** Passphrase changes rewrap the master. Compromise of the master requires a separate rotation/revocation procedure. Bound KDF parameters before allocating memory. Use distinct wrap/payload purpose tags, algorithm and format version, vault/workspace identity, expected handle, version, kind, and normalized sorted allowed origins in an unambiguous authenticated encoding. Validate against the requested identity. Random XChaCha nonces make collisions negligible. Enforce a single current version via transactional compare-and-swap. AEAD authenticates old ciphertext too. To detect DB-writer rollback, compare the current head with a version/digest retained outside the DB's write and restore authority, including tombstones. Document the exposure since the last checkpoint. [Canonical JSON](https://www.rfc-editor.org/rfc/rfc8785.html)

Default to exact HTTPS origins including port. Reject public-suffix/shared-tenant wildcards and require explicit authority over any delegated subdomain. Validate DNS at connect and each redirect. Before filling, bind the approved page, actual frame and ancestors, document generation, target field, form action and submit overrides to allowed origins. Recheck at use, restrict subsequent network destinations, reject ambiguous or changed flows. Same-origin scripts can read a DOM value. Prefer scoped service credentials. Treat TOTP and authenticated session cookies as sensitive too.

Keep values out of prompts, generic IPC logs, artifacts and telemetry by construction. Zeroizing an owned buffer doesn't wipe the automaton, stale Arc readers, browser or copies. Use scoped patterns for known exposure windows and separate incremental byte-stream state, withholding up to longest-pattern-minus-one bytes until matches can be decided, including EOF, overlaps and rotation. Test raw, URL-escaped, JSON and Base64/Basic forms across every split. Short secrets, arbitrary transformations and images defeat a universal redaction promise. Default to sealed reboot and permit nonsecret work. Opt-in unattended unlock requires an available service-identity keystore or protected age identity separate from DB/backups. A login keychain may remain locked until login. Access to the unsealing identity plus the DB grants decryption.

**Confidence** high on the threat model, medium on unattended key availability **(unverified)** on this Mac.  
**Would change my mind** about automatic unseal after a cold-boot test under the intended service identity and an agreed host-compromise model.

### Q10. Approval during a CLI turn

**Recommendation.** Make approval independent of the MCP connection. Return an explicit pending result and let the daemon own execution after approval. Support native deferral only as an adapter optimization with one execution owner.

**Reasoning.**

1. Authenticate the call, normalize arguments, bind resource versions, destination and tool schema, and assign a durable operation ID. Commit intent, decision, wait and card outbox together. Deduplicate the vendor call within its attempt. A transport request ID alone is insufficient across attempts.
2. Atomically close this turn's authority for new effects, account for sibling/in-flight calls, reply `pending_approval(id)`, and explicitly end or interrupt the turn. A model can continue after a tool result. Release the worker and CLI slot. Queue the card after commit. A five-second decision can use the same path as a three-day one.
3. On a verified reply, compare-and-swap the pending proposal. Denial, expiry and cancellation are terminal. For approval, recheck current policy, grants, taint, target identity and preconditions. A changed browser document or materially changed effect needs a new decision.
4. Execute from the stored intent using Q2. Persist receipt, transcript and next-turn work. Recover by operation ID on restart. Start a fresh turn with the result or denial. After a partial turn, reuse receipts and reconcile unknowns before failover. Bind the daemon's operation ID across attempts. Matching arguments alone cannot distinguish an accidental repeat from a second intended action.
5. Claude's trusted `PreToolUse` hook can return `permissionDecision: "defer"` in a single-tool `-p` turn. Persist vendor session/tool IDs and `stop_reason: "tool_deferred"`. Resume with `-p --resume <id>` and the same tool available. In this path the resumed call consumes the stored grant/receipt. Never independently dispatch it a second time. Have a fresh-turn path if the transcript expires or the session cannot resume. Default Claude HTTP limits include 60 s to first byte and 5 min idle, Codex defaults to 60 s per tool and agy to 180 s. Longer timers cannot preserve a dead process. [Claude hooks](https://code.claude.com/docs/en/hooks#defer-a-tool-call) [Claude timeouts](https://code.claude.com/docs/en/mcp) [Codex MCP](https://developers.openai.com/codex/mcp/) [agy MCP](https://antigravity.google/docs/mcp)

**Confidence** high.  
**Would change my mind** about the transport if all clients provided interoperable persisted tasks with restart, reconciliation and equivalent authorization semantics.

### Q11. Provider lockdown

**Recommendation.** Certify a specific binary version, configuration and OS boundary for each adapter. I would promise that every *Munshi-dispatched effect* is mediated. The proposed all-provider, all-tools guarantee is unsupported.

**Reasoning.** Use a dedicated, normally authenticated vendor profile/service identity, empty working directory and controlled environment. Do not copy the user's credentials or inherit their plugins, project files or hooks. Isolate host files, sockets, network and other users' state at the OS boundary. Inspect effective configuration and run negative conformance tests after upgrades. Actual tool exposure for these profiles is **(unverified)** without live sessions.

| Installed CLI | Configuration I would test and residual risk |
|---|---|
| Claude Code 2.1.332 | `-p --restricted --tools "" --strict-mcp-config --mcp-config <private-file> --disable-slash-commands --allowedTools 'mcp__munshi__*' --permission-mode dontAsk`, with stream-json I/O and `--verbose`. Pin `CLAUDE_CONFIG_DIR`, `CLAUDE_CODE_DISABLE_CLAUDE_MDS=1`, `CLAUDE_CODE_DISABLE_AUTO_MEMORY=1`, `ENABLE_CLAUDEAI_MCP_SERVERS=false`. Check `system/init` in a trusted bootstrap before exposing sensitive input. Managed settings still apply. `--bare` skips OAuth. The CLI documents an `EndConversation` exception when MCP tools remain. Approve only known harmless lifecycle controls alongside broker tools. [CLI reference](https://code.claude.com/docs/en/cli-reference) |
| Codex 0.172.0 | Launch `codex app-server --listen stdio:// --strict-config` with a dedicated authenticated `CODEX_HOME`, controlled cwd and `[mcp_servers.munshi]` with `url`, `bearer_token_env_var`, `required=true`, `enabled_tools`, `tool_timeout_sec`. Use `sandbox_mode="read-only"`, `approval_policy="never"`, `web_search="disabled"`, `project_doc_max_bytes=0`, and disable exposed native surfaces, including `features.shell_tool`, `unified_exec`, `view_image`, `image_generation`, `browser_use`, `computer_use`, `apps`, `plugins`, `hooks`, `skill_search`, and subagents where enabled. Reconcile the installed `features list` and managed requirements. Wire sequence is JSONL without the `jsonrpc` member, `initialize(clientInfo, capabilities)`, `initialized`, `thread/start → result.thread.id`, `turn/start`. Reject unexpected server-initiated approvals. `mcpServerStatus/list` inventories MCP only. Read-only shell sandboxing permits reads, and denied callbacks cover only actions that request approval. For one-shot `exec`, use `--ignore-user-config --ignore-rules --ephemeral -s read-only --json` with explicit config. The ignore switches apply to `exec`. [App-server protocol](https://developers.openai.com/codex/app-server/) [Config](https://developers.openai.com/codex/config-reference/) |
| Antigravity 1.5.18 | For an authorized deployment, `agy acp --process-per-session --agent <controlled-agent> --include-default-customizations=false --app-data-dir <private> --gemini-dir <private> --sandbox`. Supply only daemon MCP via `session/new`. Put `toolPermission: "strict"`, deny rules for native file/URL/command/unsandboxed capabilities and a trusted default-deny pre-tool hook in controlled settings. Decline unexpected ACP permission requests and omit client filesystem/terminal capabilities. ACP has no `--settings` flag. Ordinary workspace reads and native harness access make an empty cwd, OS confinement and tests essential. No verified global built-in-off switch. [ACP](https://antigravity.google/docs/cli/acp/) [Client-supplied MCP schema](https://agentclientprotocol.com/protocol/v1/session-setup) |

**Confidence** high on local flags and protocol corrections, medium on attainable isolation.  
**Would change my mind** with a versioned model-visible allowlist and tested confinement for each adapter.

### Q12. Subscriptions and unattended work

**Recommendation.** Ship every subscription provider off until explicitly enrolled. Enable a bounded, local, single-owner Codex route first if its terms cover the deployment. Keep API-key/local-model fallbacks opt-in per data destination and spending limit.

**Reasoning.**

- **Codex.** OpenAI expressly acknowledges continuing local/open-source app-server integrations, excludes commercial/hosted services from app-server authentication and recommends its separate Sign in with ChatGPT integration. Its noninteractive guide documents user-account CI on trusted runners and prefers API keys for automation. Allow owner-authorized unattended jobs within applicable terms/limits, default cron to API/local, and never pool credentials or route around account restrictions. General consumer terms also restrict programmatic extraction. Specific documented automation is evidence for a bounded use case, not a blanket license for a hosted proxy. [App-server authentication](https://developers.openai.com/codex/app-server/#authentication) [Noninteractive mode](https://developers.openai.com/codex/noninteractive/) [Terms](https://openai.com/policies/terms-of-use/)
- **Claude.** Owner-initiated, private use of the unmodified, normally signed-in CLI is a plausible opt-in. Anthropic documents ordinary individual CLI/Agent SDK usage. Running the published binary in a product has commercial conditions, including preserving native authentication. Intermediating users' consumer-plan requests is prohibited. Keep public subscription routing and unattended consumer cron off. Use the Anthropic API or supported cloud provider. Exact authorization for this new general-purpose wrapper is **(unverified)**. [Claude Code legal and compliance](https://code.claude.com/docs/en/legal-and-compliance)
- **Antigravity.** Disable consumer OAuth in the wrapper for interactive *and* unattended triggers. Google distinguishes direct headless scripting from third-party wrappers. ACP editor support grants no general exception to a Telegram-triggered personal agent. Use a Gemini API key/approved enterprise integration. [Google FAQ](https://antigravity.google/docs/faq) [Terms](https://antigravity.google/terms)

**Confidence** high on the Google rule and cited distinctions, medium on applicability to a particular owner/account.  
**Would change my mind** on a provider default with explicit written terms covering this distribution and trigger model.

### Q13. Cedar, grants, taint and budgets

**Recommendation.** Treat `@ask` as application metadata on a matching permit. Give ASK precedence over a plain permit while any approval obligation is unsatisfied. Keep budget reservation/accounting in transactional code.

**Reasoning.** Validate policy/schema and trusted request attributes. (1) Evaluation error, any satisfied forbid, no satisfied permit, or hard ceiling reached → DENY. Cedar skips errored policies, so inspect diagnostics. (2) From *all* satisfied permits collect ASK obligations, then add taint step-up and soft-budget obligations. (3) Apply only current grants covering the specific obligation, actor, workspace, resource, arguments, taint level and scope/expiry. Outstanding obligations → ASK, otherwise ALLOW. A plain persistent permit cannot discharge another rule's ASK. Record run/permanent approvals as revocable narrow grants, with meaningful argument constraints and an exact digest for AllowOnce. Give permanent grants a visible revocation path and prevent a pre-taint grant from satisfying a later step-up. No grant overrides DENY. Re-evaluate before dispatch. [Cedar authorization](https://docs.cedarpolicy.com/auth/authorization.html)

Reserve tokens/turns before dispatch, reconcile actual usage by attempt, and specify how unknown usage holds or caps further work. A hard exact token limit requires provider enforcement or a conservative enforceable upper bound. Mark taint durably before releasing external bytes to a model. GET paths, queries, headers and browser subrequests transmit data. For tainted runs allow only preapproved destination/method/data templates, ASK for new disclosures and DENY forbidden destinations. Keep secret use, durable memory promotion and scheduling separately scoped. Binary-name blocklists are advisory. Confine arbitrary shell or expose narrowly typed commands.

**Confidence** high.  
**Would change my mind** about annotations if a separate explicit obligation policy gave simpler, equivalently tested decisions.

### Q14. Worker isolation and browser capture

**Recommendation.** Create a disposable worker/profile per run, with a networkless shell by default. Use engine exec/attach with framed stdio for control. Use a pinned official Playwright MCP server inside the browser container as a private daemon backend, extended only for tightly scoped credential operations.

**Reasoning.** An internal bridge can still expose host services on native Linux. On macOS the bridge is in the Colima/Podman Linux VM and host loopback is a different endpoint. Use the runtime's actual socket/context. Put the browser alone with a trusted application-layer proxy on its own isolated network. Give only the proxy a separate egress uplink, no control-plane subnet, forwarding or runtime socket. Authenticate run identity. Block other host/peer/DNS/UDP/IPv6 paths and test direct connection attempts on both platforms. Resolve once, validate addresses, dial the selected address with the original TLS hostname, repeat on redirects. At CONNECT enforce destination/port. Handle HTTP-level policy where requests are visible. Configure the browser proxy explicitly and restrict uncontrolled redirects/subrequests, WebSockets and service workers. [Docker gateway modes](https://docs.docker.com/engine/network/port-publishing/#gateway-modes)

Expose selected browser operations with session-bound references. Keep arbitrary eval/code, file upload and the private MCP endpoint inaccessible to the model. If the standard server cannot atomically bind the frame/document and secret sink, add one trusted helper or defer fills. Disable trace, HAR, video, screenshots, DOM/ARIA argument capture and console/body logging before entering a sensitive session and through its teardown. Pixel masks alone miss DOM, network and trace arguments. Keep only operation metadata. Use non-root browser sandboxing, private bounded shared memory instead of `ipc: host`, resource limits, explicit artifact export, teardown and orphan reaping. [Playwright MCP](https://github.com/microsoft/playwright-mcp) [Tracing API](https://playwright.dev/docs/api/class-tracing)

**Confidence** high on the design faults, medium on platform enforcement **(unverified)**.  
**Would change my mind** about a purpose-built browser worker if the official server could not enforce the narrow control and capture boundaries.

### Q15. Audit and telemetry

**Recommendation.** PostgreSQL is authoritative. Serialize the chain head per workspace. Export committed events asynchronously to typed ClickHouse tables from one outbox consumer, using OTLP separately for diagnostic spans.

**Reasoning.** SHA-256 chaining is sound given versioned, domain-separated, unambiguous bytes (field lengths/types, byte order, canonical payload and chain ID). Lock the chain head, append event and advance it in the transaction owning the state transition. Record intent before dispatch and outcome/unknown separately. A DB writer can recompute a suffix or restore a valid prefix. Independently retain signed monotonic checkpoints of chain ID, sequence and hash outside that writer's authority. Verify against the latest trusted checkpoint, and document the unanchored tail. A signing key or a stored signature in the same restored DB alone does not prove freshness.

Use event IDs, at-least-once export, idempotent analytical reads/deduplication, backlog monitoring, bounded retention and rebuild from PostgreSQL. Materialized views over a single reliable event feed are a valid alternative. Feeding the same table from both paths double-counts. A ClickStack outage delays analytics. A failure to commit the governing audit intent prevents the action.

**Confidence** high.  
**Would change my mind** about the export path if a tested span pipeline provided the same delivery, replay, event identity and retention guarantees.

### Q16. MCP server and useful tools

**Recommendation.** Use the official Rust SDK `rmcp` with a narrow tools-only capability surface. Keep policy, run identity and idempotency in the application.

**Reasoning.** Negotiate the protocol and lifecycle, validate Host/Origin and a scoped bearer per request, bind sessions to the run/turn, expire or revoke them, bound JSON/results and paginate artifacts. A session ID grants no authority. Keep bearer secrets out of argv/logs, use private config files or the vendor's env-var reference, and reissue per resumed attempt. Test each client against the pinned SDK. Add scoped `ask_user` and reply/message delivery, workspace list/search, artifact describe/read, run status/cancel and schedule list/cancel. Provide citations for memory and bounded browser wait/back/tab operations as workflows require them. Keep approval resolution and vault administration on an authenticated human interface. [Rust SDK](https://github.com/modelcontextprotocol/rust-sdk) [MCP transports](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports)

**Confidence** high.  
**Would change my mind** about hand-writing transport only for a demonstrated incompatibility that could not be fixed upstream or isolated in an adapter.

### Q17. Quality gates

**Recommendation.** Target a two-second *warm, already-built core smoke suite* on a named CI runner, after establishing a baseline. Retain ≥95% line coverage for deterministic engine/policy cores with a distinct integration and coverage job.

**Reasoning.** Workspace command time includes varying compilation and startup. Real Argon2 parameters, recall matrices, crash properties and network adapters exercise different failure modes. Run small offline fixtures on edit, bounded properties and real KDF vectors on PRs, live PG/redb and supported adapters in CI, and full recall/load/crash suites in release or nightly jobs. Measure all workspace code exercised across library, binary and integration targets, merge coverage profiles from compatible builds, report adapter coverage separately and ratchet it. `--lib` alone misses integration entry points and binaries. Keep real KDF/security tests even when fast tests inject a cheap fixture. [cargo-llvm-cov](https://github.com/taiki-e/cargo-llvm-cov)

**Confidence** high on the gate changes, actual runtimes **(unverified)**.  
**Would change my mind** about a wider two-second gate after reproducible measurements with its exact tests, hardware and build conditions.

### Q18. Scope and sequence

**Recommendation.** Keep one workspace and independent engine contracts. Create crates when there is a real consumer/backend. Implement one provider, PostgreSQL, CLI approval and a harmless broker tool before engine optimization.

**Reasoning.** First probe lawful provider access, wire events, visible tools and container connectivity. Next build the Q1/Q2/Q10 slice, including kill/restart and ambiguous effect. Add a real confined action, minimal vault, PostgreSQL audit/export, then lexical/exact memory and corrected temporal facts. Add the owner UI and HNSW when justified. Defer redb/Qdrant parity, Valkey, replicas, quantization, advanced PPR, tribunal, cluster ClickStack, broad cron and three chat gateways. Estimate **(unverified)** 12–22k hand-written Rust lines including tests for a usable single-provider v1, 40–80k for the specified multi-adapter suite, excluding generated bindings, SQL, assets and deployment files. Scope and assurance dominate the range.

**Confidence** medium on ordering, low on LOC.  
**Would change my mind** on parallel engine work after a representative slice passed and contracts stopped changing across adapters.

### Q19. Missing contracts

**Recommendation.** Write a run-loop spec, a data model for `0005_munshi_control_plane.sql`, and a provider capability/compatibility contract first.

**Reasoning.** Specify turn attempts, tool-call IDs and parallel ordering, receipts and indeterminate outcomes, pending grants, cancellation, quota waits and terminal conditions. Define authoritative transcript events and attachment references, vendor session mapping, interruption/resume, redaction, TTL, and what crosses provider boundaries. Define context assembly in trust order, versioned skills with provenance, allowed tools and approval scope, model budgets, compaction and citations. Preserve exact input revision/digest for post-mortems. The migration needs actor/workspace membership, sessions, run/turn links, messages, proposals, grants/revocations, quotas/reservations, audit heads/events, idempotent ingress/outbox and constraints. Specify service bootstrap, key recovery, deletion vs audit retention, upgrade/restore and provider schema compatibility. 00:17–25 merely names the migration, 05:101–105 assumes the transcript and 08:31–33 assumes a skill registry.

**Confidence** high.  
**Would change my mind** on separate documents if executable schema, state-transition tables and acceptance fixtures covered the same contracts.

### Q20. Public names

**Recommendation.** Choose **daromadar** for the app and **nuqta** for the vector library.

**Reasoning.** **daromadar** is easier to find among public projects. Accept the awkward daemon name or use a `serve` subcommand.  
**nuqta** overlaps an OCR name, while QurbSpace already ships a Rust binary named `qurb` in the same ecosystem.

**Confidence** medium, based on the supplied registry snapshot in `context-verified-facts.md:91–98`, current availability **(unverified)**.  
**Would change my mind** after an updated collision or trademark check, or if retaining the Munshi name mattered more to the owner than public discoverability.

## Part 3

1. Replace turn replay with a durable per-operation intent/receipt ledger and explicit indeterminate outcomes.
2. Split promise creation from waiting, fence every worker mutation, and implement atomic resolution, timeout and cancellation.
3. Establish one consented provider profile with demonstrated confinement and honest usage accounting.
4. Implement pending approvals end to end, including authorization, sibling calls, daemon restart and a fresh continuation.
5. Remove arbitrary tainted egress and specify Cedar obligation precedence, revocation and budget reservation.
6. Make workers disposable, test actual egress on both runtimes, and disable capture throughout credential-bearing browser sessions.
7. Specify the control-plane migration, transcript, context assembly and skill trust boundaries.
8. Version temporal beliefs on both axes and index canonical memory with an idempotent outbox plus lexical search.
9. Anchor PostgreSQL audit heads externally and choose a license-verified ClickStack deployment that can go offline independently.
10. Ship one PostgreSQL-backed vertical slice with tiered tests before adding replicas, alternative stores or performance contracts.

---

<!-- consult:metadata -->
## Consult metadata

| Field | Value |
|---|---|
| CLI | codex (codex-cli 0.172.0) |
| Model | gpt-6.2-astra |
| Effort | ultra |
| Request time | 2026-11-29 13:35:36 +0900 |
| Response time | 2026-11-29 13:46:25 +0900 |
| Time spent | 10m 48s (648.4 s) |
| Tokens used | 3,465,230 total = 118,210 new input + 3,325,696 cached input + 21,324 output (reasoning: 2,303) |
| Status | ok |
| Answer source | file written by the CLI |
| Session id | 01a22596-4ce0-7f91-842f-ad93d3954c72 |
| Question file | ~/.consult/20261129-133413/codex/question.txt |
| Project dir | /Volumes/data/munshi |
