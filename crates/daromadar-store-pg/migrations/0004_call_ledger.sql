CREATE TABLE daromadar.tool_calls (
    call_id                uuid    PRIMARY KEY,
    workspace_id           uuid    NOT NULL,
    run_id                 uuid    NOT NULL,
    turn_id                uuid    NOT NULL,
    turn_no                integer NOT NULL CHECK (turn_no >= 1),      -- copied from the attempt row
    attempt                integer NOT NULL CHECK (attempt >= 1),
    call_seq               integer NOT NULL CHECK (call_seq >= 1),
    change_seq             bigint  NOT NULL CHECK (change_seq >= 1),   -- row version from runs.last_change_seq (§9.5)
    vendor_call_id         text    CHECK (length(vendor_call_id) BETWEEN 1 AND 200),   -- api:* (scoped to the model request, spec 05 §8.1) and claude (spec 16 §7.4 step 5); NULL when the client sends none (B14)
    origin                 text    NOT NULL CHECK (origin IN ('mcp','api_provider')),
    tool_name              text    NOT NULL CHECK (tool_name ~ '^[a-z][a-z0-9_]{0,63}$'),
    tool_class             text    NOT NULL CHECK (tool_class IN ('read','idempotent_write','effect')),
    cedar_action           text    NOT NULL CHECK (cedar_action ~ '^[a-z][a-z0-9_]{0,63}$'),
    args                   jsonb   NOT NULL,             -- normalised arguments (spec 16), scrubbed, redactable
    resource_binding       jsonb   NOT NULL CHECK (jsonb_typeof(resource_binding) = 'object'),
    call_digest            bytea   NOT NULL CHECK (octet_length(call_digest) = 32),
    state                  text    NOT NULL CHECK (state IN ('requested','denied','pending_approval','allowed',
                                     'approved','rejected','expired','cancelled','executing','done','failed','indeterminate')),
    deny_source            text    CHECK (deny_source IN ('policy','approval','policy_recheck','turn_paused','skill_scope',
                                     'audit_integrity','attempt_abandoned','run_cancelled')),   -- spec 12 DenySource
    deny_reason            text    CHECK (deny_reason ~ '^[a-z][a-z0-9_]{0,63}$'),   -- reason_code of the DENIED answer (spec 16 §6.6); NULL: spec 12 §6.2's code per deny_source
    reject_source          text    CHECK (reject_source IN ('owner')),              -- spec 12 RejectSource
    fail_kind              text    CHECK (fail_kind IN ('handler','timeout','client_cancelled','interrupted',
                                     'interrupted_idempotent','vault_sealed','binding_changed','reeval_blocked')),
    reason_text            text    CHECK (length(reason_text) <= 4000),           -- scrubbed text shown to the model
    approval_id            uuid,                          -- current approval (FK added below)
    verdict                text    CHECK (verdict IN ('allow','ask','deny')),
    obligations            jsonb   NOT NULL DEFAULT '[]' CHECK (jsonb_typeof(obligations) = 'array'),
    determining_policy_ids text[]  NOT NULL DEFAULT '{}',
    policy_version_id      uuid    REFERENCES daromadar.policy_versions (policy_version_id),
    taint_at_request       integer NOT NULL CHECK (taint_at_request BETWEEN 0 AND 65535),
    taint_added            integer NOT NULL DEFAULT 0 CHECK (taint_added BETWEEN 0 AND 65535),
    result                 jsonb,                         -- scrubbed MCP result content (text <= 50,000 chars), redactable
    result_artifact_id     uuid,
    result_trust           text    CHECK (result_trust IN ('owner','daemon','trusted_tool','untrusted')),
    is_error               boolean,
    execution_ms           bigint  CHECK (execution_ms >= 0),
    receipt_required       boolean NOT NULL DEFAULT false,   -- spec 12 §11.5
    receipt_turn_no        integer CHECK (receipt_turn_no >= 1),   -- turn whose input carried the receipt; NULL = owed
    owner_annotation       jsonb   CHECK (owner_annotation IS NULL OR jsonb_typeof(owner_annotation) = 'object'),
    owner_annotated_at_ms  bigint,
    requested_at_ms        bigint  NOT NULL,
    decided_at_ms          bigint,
    executing_at_ms        bigint,
    executing_from         text    CHECK (executing_from IN ('allowed','approved')),   -- state the marker left: in-turn / exec:{id}
    finished_at_ms         bigint,
    redacted_at_ms         bigint,                        -- latest redaction
    redaction_no           integer NOT NULL DEFAULT 0 CHECK (redaction_no >= 0),   -- number of redactions applied
    trace_id               text    CHECK (trace_id ~ '^[0-9a-f]{32}$'),
    span_id                text    CHECK (span_id ~ '^[0-9a-f]{16}$'),
    UNIQUE (workspace_id, call_id),
    UNIQUE (workspace_id, run_id, turn_id, call_id, call_digest),
    UNIQUE (turn_id, call_seq),
    FOREIGN KEY (workspace_id, run_id, turn_id) REFERENCES daromadar.turns (workspace_id, run_id, turn_id) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, result_artifact_id) REFERENCES daromadar.artifacts (workspace_id, artifact_id)
        ON DELETE SET NULL (result_artifact_id),
    CHECK (state NOT IN ('pending_approval','allowed','approved') OR verdict IS NOT NULL),
    CHECK ((verdict IS NULL) = (decided_at_ms IS NULL)),
    CHECK ((state = 'denied') = (deny_source IS NOT NULL)),
    CHECK ((state = 'rejected') = (reject_source IS NOT NULL)),
    CHECK ((state = 'failed') = (fail_kind IS NOT NULL)),
    CHECK (deny_source IS DISTINCT FROM 'policy' OR deny_reason IS NOT NULL),
    CHECK (fail_kind IS DISTINCT FROM 'interrupted_idempotent' OR tool_class = 'idempotent_write'),
    CHECK (state NOT IN ('pending_approval','approved') OR approval_id IS NOT NULL),
    CHECK (state NOT IN ('executing','indeterminate') OR executing_at_ms IS NOT NULL),
    CHECK ((executing_at_ms IS NULL) = (executing_from IS NULL)),
    CHECK ((state IN ('denied','rejected','expired','cancelled','done','failed','indeterminate')) = (finished_at_ms IS NOT NULL)),
    CHECK (state NOT IN ('done','failed') OR is_error IS NOT NULL),
    CHECK ((result IS NULL AND result_artifact_id IS NULL) OR result_trust IS NOT NULL),
    CHECK (state <> 'indeterminate' OR tool_class = 'effect'),
    CHECK (receipt_turn_no IS NULL OR receipt_required),
    CHECK ((owner_annotation IS NULL) = (owner_annotated_at_ms IS NULL)),
    CHECK (owner_annotation IS NULL OR state = 'indeterminate'),
    CHECK ((redaction_no = 0) = (redacted_at_ms IS NULL))
);
CREATE UNIQUE INDEX tool_calls_vendor_dedupe ON daromadar.tool_calls (turn_id, vendor_call_id) WHERE vendor_call_id IS NOT NULL;
CREATE INDEX tool_calls_run      ON daromadar.tool_calls (run_id, requested_at_ms);
CREATE INDEX tool_calls_turn_no  ON daromadar.tool_calls (run_id, turn_no, attempt, call_seq);
CREATE INDEX tool_calls_open     ON daromadar.tool_calls (run_id) WHERE state IN ('requested','pending_approval','allowed','approved','executing');
CREATE INDEX tool_calls_owed     ON daromadar.tool_calls (run_id) WHERE receipt_required AND receipt_turn_no IS NULL;
CREATE INDEX tool_calls_artifact ON daromadar.tool_calls (result_artifact_id) WHERE result_artifact_id IS NOT NULL;
CREATE INDEX tool_calls_policy   ON daromadar.tool_calls (policy_version_id) WHERE policy_version_id IS NOT NULL;
CREATE UNIQUE INDEX tool_calls_change ON daromadar.tool_calls (run_id, change_seq);

ALTER TABLE daromadar.messages ADD FOREIGN KEY (workspace_id, call_id)
    REFERENCES daromadar.tool_calls (workspace_id, call_id) ON DELETE CASCADE;
CREATE INDEX messages_call ON daromadar.messages (call_id) WHERE call_id IS NOT NULL;
ALTER TABLE daromadar.artifacts ADD FOREIGN KEY (workspace_id, source_call_id)
    REFERENCES daromadar.tool_calls (workspace_id, call_id) ON DELETE SET NULL (source_call_id);
CREATE INDEX artifacts_call ON daromadar.artifacts (source_call_id) WHERE source_call_id IS NOT NULL;

-- Generated from spec 12 §5.2 (the owner of the ledger) can_transition(from, to, class); tested exhaustively on
-- both sides. No approved -> done: post-turn execution always commits executing.
CREATE FUNCTION daromadar.call_transition_ok(from_s text, to_s text, cls text) RETURNS boolean
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog AS $$
    SELECT (from_s, to_s) IN (VALUES
        ('requested','denied'), ('requested','pending_approval'), ('requested','allowed'),
        ('pending_approval','approved'), ('pending_approval','rejected'), ('pending_approval','expired'),
        ('pending_approval','cancelled'),
        ('allowed','executing'), ('allowed','failed'),
        ('approved','executing'), ('approved','failed'), ('approved','pending_approval'), ('approved','cancelled'),
        ('executing','done'), ('executing','failed'))
    OR (cls = 'effect' AND (from_s, to_s) = ('executing','indeterminate'))
    OR (cls = 'read'   AND (from_s, to_s) = ('allowed','done'))
$$;

CREATE FUNCTION daromadar.tool_calls_guard() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF (NEW.workspace_id, NEW.run_id, NEW.turn_id, NEW.turn_no, NEW.attempt, NEW.call_seq, NEW.vendor_call_id,
        NEW.origin, NEW.tool_name, NEW.tool_class, NEW.cedar_action, NEW.call_digest, NEW.taint_at_request,
        NEW.requested_at_ms)
       IS DISTINCT FROM
       (OLD.workspace_id, OLD.run_id, OLD.turn_id, OLD.turn_no, OLD.attempt, OLD.call_seq, OLD.vendor_call_id,
        OLD.origin, OLD.tool_name, OLD.tool_class, OLD.cedar_action, OLD.call_digest, OLD.taint_at_request,
        OLD.requested_at_ms) THEN
        RAISE EXCEPTION 'tool_calls: identity columns are immutable' USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.state <> OLD.state AND NOT daromadar.call_transition_ok(OLD.state, NEW.state, OLD.tool_class) THEN
        RAISE EXCEPTION 'tool_calls: illegal transition % -> %', OLD.state, NEW.state USING ERRCODE = 'check_violation';
    END IF;
    -- every redaction takes redaction_no + 1 and may be repeated (spec 08 §9.2); the first result write is the only
    -- other change of args/result
    IF NEW.redaction_no <> OLD.redaction_no
       AND NOT (NEW.redaction_no = OLD.redaction_no + 1 AND NEW.redacted_at_ms IS NOT NULL) THEN
        RAISE EXCEPTION 'tool_calls: redaction_no advances by one per redaction' USING ERRCODE = 'check_violation';
    END IF;
    IF (NEW.args, NEW.result) IS DISTINCT FROM (OLD.args, OLD.result)
       AND NOT (NEW.redaction_no = OLD.redaction_no + 1 AND NEW.redacted_at_ms IS NOT NULL)
       AND NOT (OLD.result IS NULL AND NEW.args = OLD.args AND NEW.redaction_no = OLD.redaction_no) THEN
        RAISE EXCEPTION 'tool_calls: args/result change only by first write or a redaction (redaction_no + 1)' USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.redacted_at_ms IS DISTINCT FROM OLD.redacted_at_ms AND NEW.redaction_no = OLD.redaction_no THEN
        RAISE EXCEPTION 'tool_calls: redacted_at_ms changes only with redaction_no + 1' USING ERRCODE = 'check_violation';
    END IF;
    IF OLD.receipt_turn_no IS NOT NULL AND NEW.receipt_turn_no IS DISTINCT FROM OLD.receipt_turn_no
       AND NOT (NEW.receipt_turn_no IS NULL AND (
            NEW.owner_annotated_at_ms IS DISTINCT FROM OLD.owner_annotated_at_ms
            OR EXISTS (SELECT 1 FROM daromadar.turns t       -- end_turn / abandon_turn update the turn first
                       WHERE t.run_id = OLD.run_id AND t.turn_no = OLD.receipt_turn_no
                         AND NOT EXISTS (SELECT 1 FROM daromadar.turns l   -- the last attempt decides
                                         WHERE l.run_id = t.run_id AND l.turn_no = t.turn_no AND l.attempt > t.attempt)
                         AND ((t.state = 'finished'
                               AND t.outcome IN ('quota_exhausted','provider_error','interrupted','not_started'))
                              OR (t.state = 'abandoned' AND (t.stop_violation OR t.stop_refusal)))))) THEN
        RAISE EXCEPTION 'tool_calls: a reported receipt is owed again only by a new owner annotation or the failed end of the reporting turn' USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.change_seq <= OLD.change_seq          -- referential SET NULL of approval_id / result_artifact_id is exempt
       AND (to_jsonb(NEW) - 'approval_id' - 'result_artifact_id') IS DISTINCT FROM
           (to_jsonb(OLD) - 'approval_id' - 'result_artifact_id') THEN
        RAISE EXCEPTION 'tool_calls: every update takes a new change_seq' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER tool_calls_guard BEFORE UPDATE ON daromadar.tool_calls FOR EACH ROW EXECUTE FUNCTION daromadar.tool_calls_guard();

CREATE TABLE daromadar.approvals (
    approval_id            uuid    PRIMARY KEY,
    workspace_id           uuid    NOT NULL,
    run_id                 uuid    NOT NULL,
    kind                   text    NOT NULL CHECK (kind IN ('tool','egress','budget')),   -- spec 07 §13.1
    turn_id                uuid,                                 -- kind 'tool' only
    call_id                uuid,                                 -- kind 'tool' only
    call_digest            bytea   CHECK (octet_length(call_digest) = 32),
    egress_origin          text    CHECK (egress_origin ~ '^[a-z][a-z0-9+.-]*://[^/?#\s]+$' AND length(split_part(egress_origin, '://', 2)) <= 300),   -- kind 'egress'; authority 1..300 chars (PostgreSQL regex bounds max 255, so the length is checked outside the pattern)
    egress_attempts        integer NOT NULL DEFAULT 1 CHECK (egress_attempts >= 1),        -- refused connections counted on the card
    budget_threshold       bigint  CHECK (budget_threshold > 0),                           -- kind 'budget'
    obligations            jsonb   NOT NULL CHECK (jsonb_typeof(obligations) = 'array' AND jsonb_array_length(obligations) >= 1),
    card                   jsonb   NOT NULL CHECK (jsonb_typeof(card) = 'object'),         -- scrubbed ApprovalSummary (spec 07 §13.2)
    policy_version_id      uuid    NOT NULL REFERENCES daromadar.policy_versions (policy_version_id),
    promise_name           text,                                 -- zaamin named promise (brief §6.3); NULL for egress
    state                  text    NOT NULL CHECK (state IN ('pending','approved','rejected','expired','cancelled')),
    decision               text    CHECK (decision IN ('allow_once','allow_for_run','always_allow_scoped','deny')),
    feedback               text    CHECK (length(feedback) <= 4000),
    decided_by_actor_id    uuid,                                 -- an owner actor (trigger below)
    decided_via            text    CHECK (decided_via IN ('console','cli','api')),
    close_reason           text    CHECK (close_reason ~ '^[a-z][a-z0-9_]{0,63}$'),   -- expired / cancelled cause
    settled_at_ms          bigint,
    deadline_ms            bigint  NOT NULL,                     -- store clock (§2); TTL per spec 07 §13.3
    inline_wait_ms         bigint  NOT NULL CHECK (inline_wait_ms >= 0),
    tribunal_advisory      jsonb,                                 -- advisory only, never decides
    created_at_ms          bigint  NOT NULL,
    promise_resolved_at_ms bigint,
    control_mac            bytea   CHECK (octet_length(control_mac) = 32),   -- §6.10, Allow* decisions only
    UNIQUE (workspace_id, approval_id),
    FOREIGN KEY (workspace_id, run_id) REFERENCES daromadar.runs (workspace_id, run_id) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, run_id, turn_id, call_id, call_digest)
        REFERENCES daromadar.tool_calls (workspace_id, run_id, turn_id, call_id, call_digest) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, decided_by_actor_id) REFERENCES daromadar.actors (workspace_id, actor_id),
    CHECK ((kind = 'tool') = (call_id IS NOT NULL)),
    CHECK ((call_id IS NULL) = (turn_id IS NULL) AND (call_id IS NULL) = (call_digest IS NULL)),
    CHECK ((kind = 'egress') = (egress_origin IS NOT NULL)),
    CHECK ((kind = 'budget') = (budget_threshold IS NOT NULL)),
    CHECK (kind = 'egress' OR egress_attempts = 1),
    CHECK (CASE WHEN kind = 'egress' THEN promise_name IS NULL
                ELSE promise_name = 'approval:' || approval_id::text END),
    CHECK (kind <> 'egress' OR decision IS DISTINCT FROM 'allow_once'),    -- spec 07 §14.2
    CHECK ((state = 'pending') = (settled_at_ms IS NULL)),
    CHECK (CASE state
             WHEN 'approved' THEN coalesce(decision IN ('allow_once','allow_for_run','always_allow_scoped'), false)
             WHEN 'rejected' THEN coalesce(decision = 'deny', false)
             ELSE decision IS NULL END),
    CHECK ((decision IS NULL) = (decided_by_actor_id IS NULL)),
    CHECK ((decision IS NULL) = (decided_via IS NULL)),
    CHECK ((state IN ('expired','cancelled')) = (close_reason IS NOT NULL)),
    CHECK (feedback IS NULL OR decision = 'deny'),
    CHECK (promise_resolved_at_ms IS NULL OR (state <> 'pending' AND promise_name IS NOT NULL)),
    CHECK (coalesce(decision IN ('allow_once','allow_for_run','always_allow_scoped'), false) = (control_mac IS NOT NULL))
);
CREATE UNIQUE INDEX approvals_one_pending_per_call ON daromadar.approvals (call_id) WHERE state = 'pending' AND kind = 'tool';
CREATE UNIQUE INDEX approvals_one_egress_card      ON daromadar.approvals (run_id, egress_origin) WHERE state = 'pending' AND kind = 'egress';
CREATE UNIQUE INDEX approvals_one_budget_pending   ON daromadar.approvals (run_id) WHERE state = 'pending' AND kind = 'budget';
CREATE INDEX approvals_egress_deadline ON daromadar.approvals (deadline_ms) WHERE state = 'pending' AND kind = 'egress';
CREATE INDEX approvals_call     ON daromadar.approvals (call_id) WHERE call_id IS NOT NULL;
CREATE INDEX approvals_run      ON daromadar.approvals (run_id, created_at_ms);
CREATE INDEX approvals_pending  ON daromadar.approvals (workspace_id, created_at_ms, approval_id) WHERE state = 'pending';
CREATE INDEX approvals_unsynced ON daromadar.approvals (settled_at_ms)
    WHERE state <> 'pending' AND promise_name IS NOT NULL AND promise_resolved_at_ms IS NULL;
CREATE INDEX approvals_policy   ON daromadar.approvals (policy_version_id);
CREATE INDEX approvals_decider  ON daromadar.approvals (decided_by_actor_id) WHERE decided_by_actor_id IS NOT NULL;

ALTER TABLE daromadar.tool_calls ADD FOREIGN KEY (workspace_id, approval_id)
    REFERENCES daromadar.approvals (workspace_id, approval_id) ON DELETE SET NULL (approval_id);
CREATE INDEX tool_calls_approval ON daromadar.tool_calls (approval_id) WHERE approval_id IS NOT NULL;

CREATE FUNCTION daromadar.is_owner_actor(ws uuid, a uuid) RETURNS boolean
    LANGUAGE sql STABLE SET search_path = pg_catalog AS $$
    SELECT EXISTS (SELECT 1 FROM daromadar.actors
                   WHERE workspace_id = ws AND actor_id = a AND kind = 'human' AND role = 'owner'
                     AND disabled_at_ms IS NULL)
$$;

CREATE FUNCTION daromadar.approvals_guard() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF TG_OP = 'UPDATE' THEN
        IF daromadar.remac_only(TG_TABLE_NAME, to_jsonb(OLD), to_jsonb(NEW)) THEN RETURN NEW; END IF;   -- §6.10
        IF (NEW.workspace_id, NEW.run_id, NEW.kind, NEW.turn_id, NEW.call_id, NEW.call_digest, NEW.egress_origin,
            NEW.budget_threshold, NEW.obligations, NEW.promise_name, NEW.deadline_ms, NEW.inline_wait_ms, NEW.created_at_ms)
           IS DISTINCT FROM
           (OLD.workspace_id, OLD.run_id, OLD.kind, OLD.turn_id, OLD.call_id, OLD.call_digest, OLD.egress_origin,
            OLD.budget_threshold, OLD.obligations, OLD.promise_name, OLD.deadline_ms, OLD.inline_wait_ms, OLD.created_at_ms) THEN
            RAISE EXCEPTION 'approvals: identity columns are immutable' USING ERRCODE = 'check_violation';
        END IF;
        IF OLD.state <> 'pending' AND (NEW.state, NEW.decision, NEW.feedback, NEW.decided_by_actor_id, NEW.decided_via,
                                       NEW.close_reason, NEW.settled_at_ms, NEW.control_mac)
           IS DISTINCT FROM (OLD.state, OLD.decision, OLD.feedback, OLD.decided_by_actor_id, OLD.decided_via,
                             OLD.close_reason, OLD.settled_at_ms, OLD.control_mac) THEN
            RAISE EXCEPTION 'approvals: a settled approval is final' USING ERRCODE = 'check_violation';
        END IF;
        IF NEW.egress_attempts < OLD.egress_attempts THEN
            RAISE EXCEPTION 'approvals: egress_attempts may only grow' USING ERRCODE = 'check_violation';
        END IF;
        IF OLD.promise_resolved_at_ms IS NOT NULL AND NEW.promise_resolved_at_ms IS DISTINCT FROM OLD.promise_resolved_at_ms THEN
            RAISE EXCEPTION 'approvals: promise_resolved_at_ms is set once' USING ERRCODE = 'check_violation';
        END IF;
    END IF;
    IF NEW.decided_by_actor_id IS NOT NULL AND NOT daromadar.is_owner_actor(NEW.workspace_id, NEW.decided_by_actor_id) THEN
        RAISE EXCEPTION 'approvals: only an enabled owner actor decides (INV-08)' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER approvals_guard BEFORE INSERT OR UPDATE ON daromadar.approvals
    FOR EACH ROW EXECUTE FUNCTION daromadar.approvals_guard();

CREATE TABLE daromadar.grants (                            -- spec 07 §11.1 Grant, one row per grant
    grant_id                uuid    PRIMARY KEY,
    workspace_id            uuid    NOT NULL,
    actor_id                uuid    NOT NULL,                 -- principal the grant applies to (the run's actor)
    granted_by_actor_id     uuid    NOT NULL,                 -- the owner who decided
    source_approval_id      uuid    NOT NULL,                 -- created_from_approval (grant_digest tag 17); no FK, see below
    scope                   text    NOT NULL CHECK (scope IN ('once','run','permanent')),
    run_id                  uuid,
    once_call_id            uuid,                     -- spec 07 GrantScope::Once.call_id; grant_digest tag 18
    obligation_kind         text    NOT NULL CHECK (obligation_kind IN ('rule_ask','taint_step_up','soft_budget')),
    rule_id                 text    CHECK (rule_id ~ '^[A-Za-z0-9_.:-]{1,128}$'),
    cedar_action            text    NOT NULL CHECK (cedar_action ~ '^[a-z][a-z0-9_]{0,63}$'),   -- PolicyAction
    resource_constraint     jsonb   NOT NULL CHECK (jsonb_typeof(resource_constraint) = 'object'
                                      AND resource_constraint->>'kind' IN ('call_digest','origin','handle_at_origin','binary',
                                          'path','path_prefix','memory_scope','schedule_op','any_resource')),
    call_digest             bytea   CHECK (octet_length(call_digest) = 32),   -- copy of a call_digest constraint, for indexing
    taint_snapshot          integer CHECK (taint_snapshot BETWEEN 1 AND 65535),
    soft_threshold          bigint  CHECK (soft_threshold > 0),
    uses_remaining          integer CHECK (uses_remaining IN (0, 1)),          -- Some(1) for once grants, else NULL
    policy_hash_at_creation bytea   NOT NULL CHECK (octet_length(policy_hash_at_creation) = 32),
    grant_digest            bytea   NOT NULL CHECK (octet_length(grant_digest) = 32),   -- spec 07, domain daromadar.grant.v1
    created_at_ms           bigint  NOT NULL,
    expires_at_ms           bigint,
    last_used_at_ms         bigint,
    consumed_by_call_id     uuid,
    revoked_at_ms           bigint,
    revoked_by_actor_id     uuid,
    revoke_reason           text    CHECK (length(revoke_reason) <= 1000),
    control_mac             bytea   NOT NULL CHECK (octet_length(control_mac) = 32),   -- §6.10, over grant_digest
    UNIQUE (workspace_id, grant_id),
    FOREIGN KEY (workspace_id, actor_id) REFERENCES daromadar.actors (workspace_id, actor_id),
    FOREIGN KEY (workspace_id, granted_by_actor_id) REFERENCES daromadar.actors (workspace_id, actor_id),
    FOREIGN KEY (workspace_id, revoked_by_actor_id) REFERENCES daromadar.actors (workspace_id, actor_id),
    FOREIGN KEY (workspace_id, run_id) REFERENCES daromadar.runs (workspace_id, run_id) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, once_call_id) REFERENCES daromadar.tool_calls (workspace_id, call_id),
    CHECK ((scope = 'permanent') = (run_id IS NULL)),
    CHECK ((scope = 'once') = (uses_remaining IS NOT NULL)),
    CHECK ((scope = 'once') = (once_call_id IS NOT NULL)),
    CHECK (consumed_by_call_id IS NULL OR consumed_by_call_id = once_call_id),
    CHECK ((scope = 'once') = (resource_constraint->>'kind' = 'call_digest')),
    CHECK ((resource_constraint->>'kind' = 'call_digest') = (call_digest IS NOT NULL)),
    CHECK (call_digest IS NULL OR resource_constraint->>'digest' = encode(call_digest, 'hex')),
    CHECK ((obligation_kind = 'rule_ask') = (rule_id IS NOT NULL)),
    CHECK ((obligation_kind = 'taint_step_up') = (taint_snapshot IS NOT NULL)),
    CHECK ((obligation_kind = 'soft_budget') = (soft_threshold IS NOT NULL)),
    CHECK (obligation_kind = 'rule_ask' OR scope <> 'permanent'),       -- spec 07 §11.3: capped to Run
    CHECK ((consumed_by_call_id IS NULL) = (uses_remaining IS DISTINCT FROM 0)),
    CHECK ((revoked_at_ms IS NULL) = (revoked_by_actor_id IS NULL))
);
CREATE INDEX grants_candidates ON daromadar.grants (workspace_id, actor_id, cedar_action) WHERE revoked_at_ms IS NULL;
CREATE INDEX grants_run        ON daromadar.grants (run_id) WHERE run_id IS NOT NULL;
CREATE INDEX grants_once_call  ON daromadar.grants (once_call_id) WHERE once_call_id IS NOT NULL;
CREATE INDEX grants_approval   ON daromadar.grants (source_approval_id);
CREATE INDEX grants_list       ON daromadar.grants (workspace_id, created_at_ms DESC, grant_id DESC);

CREATE FUNCTION daromadar.grants_guard() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF TG_OP = 'INSERT' THEN
        IF NOT daromadar.is_owner_actor(NEW.workspace_id, NEW.granted_by_actor_id) THEN
            RAISE EXCEPTION 'grants: only an enabled owner actor grants' USING ERRCODE = 'check_violation';
        END IF;
        IF NOT EXISTS (SELECT 1 FROM daromadar.approvals a
                       WHERE a.workspace_id = NEW.workspace_id AND a.approval_id = NEW.source_approval_id
                         AND a.state = 'approved') THEN
            RAISE EXCEPTION 'grants: source approval must be an approved approval of the workspace' USING ERRCODE = 'check_violation';
        END IF;
        RETURN NEW;
    END IF;
    IF daromadar.remac_only(TG_TABLE_NAME, to_jsonb(OLD), to_jsonb(NEW)) THEN RETURN NEW; END IF;   -- §6.10
    IF (NEW.workspace_id, NEW.actor_id, NEW.granted_by_actor_id, NEW.source_approval_id, NEW.scope, NEW.run_id,
        NEW.once_call_id, NEW.obligation_kind, NEW.rule_id, NEW.cedar_action, NEW.resource_constraint, NEW.call_digest,
        NEW.taint_snapshot, NEW.soft_threshold, NEW.policy_hash_at_creation, NEW.grant_digest, NEW.created_at_ms,
        NEW.expires_at_ms, NEW.control_mac)
       IS DISTINCT FROM
       (OLD.workspace_id, OLD.actor_id, OLD.granted_by_actor_id, OLD.source_approval_id, OLD.scope, OLD.run_id,
        OLD.once_call_id, OLD.obligation_kind, OLD.rule_id, OLD.cedar_action, OLD.resource_constraint, OLD.call_digest,
        OLD.taint_snapshot, OLD.soft_threshold, OLD.policy_hash_at_creation, OLD.grant_digest, OLD.created_at_ms,
        OLD.expires_at_ms, OLD.control_mac) THEN
        RAISE EXCEPTION 'grants: content is immutable' USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.uses_remaining IS DISTINCT FROM OLD.uses_remaining AND NOT (OLD.uses_remaining = 1 AND NEW.uses_remaining = 0) THEN
        RAISE EXCEPTION 'grants: uses_remaining only goes 1 -> 0' USING ERRCODE = 'check_violation';
    END IF;
    IF OLD.revoked_at_ms IS NOT NULL AND (NEW.revoked_at_ms, NEW.revoked_by_actor_id, NEW.revoke_reason)
       IS DISTINCT FROM (OLD.revoked_at_ms, OLD.revoked_by_actor_id, OLD.revoke_reason) THEN
        RAISE EXCEPTION 'grants: revocation is final' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER grants_guard BEFORE INSERT OR UPDATE ON daromadar.grants FOR EACH ROW EXECUTE FUNCTION daromadar.grants_guard();

CREATE TABLE daromadar.budget_reservations (               -- spec 07 §12.3, one row per reservation
    reservation_id  uuid    PRIMARY KEY,                  -- ReserveRequest.reservation_id (idempotency key)
    workspace_id    uuid    NOT NULL,
    run_id          uuid    NOT NULL,
    turn_id         uuid,                                 -- the attempt row; NULL for auxiliary calls (tribunal, compaction: spec 12 D-10)
    attempt         integer CHECK (attempt >= 1),
    aux_key         text    CHECK (aux_key ~ '^(compact:[1-9][0-9]{0,9}|tribunal:(approval|plan):[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})$'),
                                                          -- spec 07 §12.3 durable operation key of an auxiliary reservation
    provider_id     text    NOT NULL CHECK (provider_id ~ '^(claude|codex|agy|api:[a-z0-9][a-z0-9_-]{0,62})$'),
    reserved_tokens bigint  NOT NULL CHECK (reserved_tokens >= 0),
    charged_tokens  bigint  CHECK (charged_tokens >= 0),
    usage_source    text    CHECK (usage_source IN ('reported','derived','unavailable')),
    state           text    NOT NULL CHECK (state IN ('open','reconciled','released','charged_unknown')),
    created_at_ms   bigint  NOT NULL,
    closed_at_ms    bigint,
    FOREIGN KEY (workspace_id, run_id) REFERENCES daromadar.runs (workspace_id, run_id) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, run_id, turn_id) REFERENCES daromadar.turns (workspace_id, run_id, turn_id) ON DELETE CASCADE,
    CHECK ((turn_id IS NULL) = (attempt IS NULL)),
    CHECK ((turn_id IS NULL) = (aux_key IS NOT NULL)),
    CHECK ((state = 'open') = (closed_at_ms IS NULL)),
    CHECK ((state = 'open') = (charged_tokens IS NULL)),
    CHECK (state <> 'released' OR charged_tokens = 0),
    CHECK (state <> 'charged_unknown' OR (charged_tokens = reserved_tokens AND usage_source = 'unavailable')),
    CHECK (state <> 'reconciled' OR usage_source IS NOT NULL)
);
CREATE UNIQUE INDEX budget_one_per_attempt ON daromadar.budget_reservations (turn_id) WHERE turn_id IS NOT NULL;
CREATE INDEX budget_open ON daromadar.budget_reservations (run_id) WHERE state = 'open';
CREATE INDEX budget_open_aux ON daromadar.budget_reservations (run_id, aux_key) WHERE state = 'open' AND aux_key IS NOT NULL;
CREATE INDEX budget_run  ON daromadar.budget_reservations (run_id, created_at_ms);
CREATE INDEX budget_gc   ON daromadar.budget_reservations (closed_at_ms) WHERE state <> 'open';

CREATE FUNCTION daromadar.budget_reservations_guard() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF (NEW.reservation_id, NEW.workspace_id, NEW.run_id, NEW.turn_id, NEW.attempt, NEW.aux_key, NEW.provider_id,
        NEW.reserved_tokens, NEW.created_at_ms)
       IS DISTINCT FROM (OLD.reservation_id, OLD.workspace_id, OLD.run_id, OLD.turn_id, OLD.attempt, OLD.aux_key,
        OLD.provider_id, OLD.reserved_tokens, OLD.created_at_ms) THEN
        RAISE EXCEPTION 'budget_reservations: identity is immutable' USING ERRCODE = 'check_violation';
    END IF;
    IF OLD.state <> 'open' AND ROW(NEW.*) IS DISTINCT FROM ROW(OLD.*) THEN
        RAISE EXCEPTION 'budget_reservations: a closed reservation is final' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER budget_reservations_guard BEFORE UPDATE ON daromadar.budget_reservations
    FOR EACH ROW EXECUTE FUNCTION daromadar.budget_reservations_guard();
