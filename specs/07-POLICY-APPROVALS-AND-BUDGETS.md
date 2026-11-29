# 07 — Deterministic Policy Gate (`cedar-policy`), Human Approvals & Token Circuit Breakers

Every MCP tool proposal and outbound action passes through `crates/munshi-policy` (`cedar-policy` v4, `Apache-2.0`) in `<100µs`.

---

## 1. Three-State Resolution Model (`ALLOW` / `ASK` / `DENY`)

Cedar natively evaluates `permit` and `forbid` (with mathematical **forbid-overrides-permit** semantics). `munshi-policy` maps Cedar annotations to three deterministic operational states:

1. **`DENY`:** Any matching `forbid` policy OR zero matching `permit` policies -> hard reject immediately (`POLICY_DENY` span to ClickStack).
2. **`ASK` (`RequireHumanApproval`):** Matching `permit` policy carries `@ask("reason")` annotation (and no session/run approval grant yet covers this `(action, resource)`), OR live token/error counters cross a soft budget threshold -> dehydrate workflow via `zaamin::WorkflowContext::awakeable` and broadcast approval card to HARM SSE + active chat adapters.
3. **`ALLOW`:** Matching `permit` policy with no `@ask` requirement (or covered by an unexpired `AllowForRun` grant) and zero matching `forbid` rules -> execute immediately (`POLICY_ALLOW` span).

> **Safety Invariant:** Clicking **"Always Allow Scoped Rule"** in the HARM UI appends a narrow `permit` rule (e.g., `principal == Agent::"default", action == Action::"http_fetch", resource == Host::"api.linear.app"`). Because Cedar guarantees `forbid` always beats `permit`, a user-clicked `permit` can **never** override top-level `forbid` guardrails!

---

## 2. Cedar Entity & Context Schema (`munshi.cedarschema`)

```cedarschema
namespace Munshi {
    entity Workspace;
    entity Actor in [Workspace];
    entity ToolResource {
        domain: String,
        http_method: String,
        shell_bin: String,
        vault_handle: String,
    };

    action "memory_read", "memory_write",
           "http_get", "http_mutate",
           "browser_read", "browser_interact", "browser_secret_fill",
           "workspace_read", "workspace_write", "workspace_exec",
           "schedule_manage"
    appliesTo {
        principal: [Actor],
        resource: [ToolResource],
        context: {
            trigger_origin: String,       // "interactive" | "cron" | "webhook"
            tainted_untrusted_input: Bool,// true once run has ingested web/email/webhook text!
            run_total_tokens: Long,
            turn_count: Long,
            consecutive_tool_errors: Long
        }
    };
}
```

### Taint Tracking Against Indirect Prompt Injection
Once a workflow run reads untrusted external data (`browser_snapshot_aria`, `http_get` from external host, or inbound external webhook), `munshid` flips `run.tainted_untrusted_input = true` in the `zaamin` run state. Default Cedar policy enforces:
- When `context.tainted_untrusted_input == true`, any `http_mutate`, `workspace_exec`, or `browser_secret_fill` automatically upgrades from `ALLOW` to **`ASK`** unless explicitly exempted for a pinned domain!

---

## 3. Ergonomic `config/policy.example.toml` (Compiles to Cedar at Boot)

```toml
[budgets]
max_total_tokens_per_run = 250_000        # Hard DENY above cap
ask_human_at_tokens_per_run = 120_000     # Step-up ASK alert
max_cached_input_tokens_per_turn = 180_000
max_turns_per_run = 30
max_consecutive_tool_errors = 3           # Stops hallucinated retry loops

[guardrails]
# Compiles to top-level Cedar `forbid` rules (cannot be overridden)
blocked_shell_binaries = ["sudo", "su", "mount", "insmod", "docker", "podman", "ssh", "scp"]
blocked_domains = ["*.onion", "pastebin.com"]

[[rules]]
id = "allow_memory_and_readonly_workspace"
actions = ["memory_read", "memory_write", "workspace_read"]
effect = "allow"

[[rules]]
id = "allow_safe_web_reads"
actions = ["http_get", "browser_read"]
domains = ["*"]
effect = "allow"

[[rules]]
id = "ask_on_external_mutations_and_exec"
actions = ["http_mutate", "browser_interact", "browser_secret_fill", "workspace_write", "workspace_exec", "schedule_manage"]
effect = "ask"
reason = "Side-effecting action requires operator confirmation"
```

---

## 4. Human Approval Resolution Options

When an `ASK` card appears in HARM Web UI, CLI, Telegram, Slack, or Discord, the operator chooses one of four signed actions:
1. **`AllowOnce`** — Resolves the current `zaamin` `AwakeableId` only.
2. **`AllowForRun`** — Resolves `AwakeableId` and caches `(run_id, action, domain_or_bin)` in Postgres/Valkey for the remainder of that `RunId`.
3. **`AlwaysAllowScoped`** — Synthesizes a validated, narrow Cedar `permit` rule for `(workspace_id, action, exact_domain_or_bin)`, validates it against `munshi.cedarschema`, appends it to `policies/custom_scoped.cedar` + Postgres audit table, hot-reloads `ArcSwap<PolicySet>`, and resolves `AwakeableId`.
4. **`Deny { feedback }`** — Rejects `AwakeableId` and returns structured feedback to the LLM so it can adjust its plan without crashing the session.
