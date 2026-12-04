CREATE TABLE daromadar.runs (
    run_id                    uuid    PRIMARY KEY,           -- = zaamin run id (§10)
    workspace_id              uuid    NOT NULL REFERENCES daromadar.workspaces (workspace_id),
    actor_id                  uuid    NOT NULL,              -- the workspace owner actor for every run, including scheduled and followup runs (spec 12 §9.2, D-39)
    parent_run_id             uuid,                          -- continuation or followup
    trigger_origin            text    NOT NULL CHECK (trigger_origin IN ('interactive','scheduled','followup','api')),
    schedule_id               uuid,                          -- FK added in 0005
    skill_id                  uuid,
    client_request_id         text    CHECK (client_request_id ~ '^[A-Za-z0-9._:-]{1,128}$'),
    title                     text    NOT NULL CHECK (length(title) BETWEEN 1 AND 300),
    routing_role              text    NOT NULL CHECK (routing_role ~ '^[a-z0-9_-]{1,64}$'),
    workflow_name             text    NOT NULL CHECK (workflow_name ~ '^[a-z][a-z0-9_]{0,63}$'),
    workflow_version          integer NOT NULL CHECK (workflow_version >= 1),
    policy_version_id         uuid    NOT NULL REFERENCES daromadar.policy_versions (policy_version_id),
    rules_digest              bytea   CHECK (octet_length(rules_digest) = 32),   -- B0 rules pinned in init (spec 12)
    status                    text    NOT NULL CHECK (status IN ('queued','running','waiting_approval','waiting_user',
                                         'waiting_quota','waiting_unseal','sleeping','completed','failed','cancelled')),
    status_detail             jsonb   NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(status_detail) = 'object'),
    wait_key                  text    CHECK (wait_key ~ '^[a-z_]+(:[A-Za-z0-9_-]{1,64}){0,3}$'),  -- promise / timer name
    wait_deadline_ms          bigint,
    blocked_reason            text    CHECK (blocked_reason IN ('version_missing')),
    fail_kind                 text    CHECK (fail_kind IN ('max_turns','budget_exhausted','budget_denied',
                                         'no_eligible_provider','context_overflow','refused','skill_missing',
                                         'integrity_check_failed','engine_terminal','internal')),   -- spec 12 §20 FailKind
    taint                     integer NOT NULL DEFAULT 0 CHECK (taint BETWEEN 0 AND 65535),
    tainted_at_ms             bigint,
    trusted_origins           text[]  NOT NULL DEFAULT '{}',
    workspace_origins         text[]  NOT NULL DEFAULT '{}',   -- workspace-only trusted origins (resolution B11, §10.5)
    budget_limits             jsonb   NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(budget_limits) = 'object'),
    tokens_used               bigint  NOT NULL DEFAULT 0 CHECK (tokens_used >= 0),        -- charged tokens (spec 07)
    turns_used                integer NOT NULL DEFAULT 0 CHECK (turns_used >= 0),         -- turn_count (spec 07)
    consecutive_tool_errors   integer NOT NULL DEFAULT 0 CHECK (consecutive_tool_errors >= 0),
    consecutive_unknown_usage integer NOT NULL DEFAULT 0 CHECK (consecutive_unknown_usage >= 0),
    usage_incomplete          boolean NOT NULL DEFAULT false,   -- some turn had usage_source = 'unavailable'
    last_message_seq          bigint  NOT NULL DEFAULT 0 CHECK (last_message_seq >= 0),
    last_change_seq           bigint  NOT NULL DEFAULT 0 CHECK (last_change_seq >= 0),   -- turns/tool_calls row versions (§9.5)
    current_provider_id       text    CHECK (current_provider_id ~ '^(claude|codex|agy|api:[a-z0-9][a-z0-9_-]{0,62})$'),
    vendor_session            jsonb   CHECK (vendor_session IS NULL OR jsonb_typeof(vendor_session) = 'object'),  -- spec 12 §13: canonical JSON of VendorSessionRef, written only by end_turn
    trace_id                  text    CHECK (trace_id ~ '^[0-9a-f]{32}$'),
    created_at_ms             bigint  NOT NULL,
    engine_started_at_ms      bigint,                         -- zaamin run known to exist
    started_at_ms             bigint,
    updated_at_ms             bigint  NOT NULL,
    cancel_requested_at_ms    bigint,
    engine_cancelled_at_ms    bigint,                         -- zaamin cancel_run delivered after request_cancel (§10.2)
    finished_at_ms            bigint,
    UNIQUE (workspace_id, run_id),
    FOREIGN KEY (workspace_id, actor_id) REFERENCES daromadar.actors (workspace_id, actor_id),
    FOREIGN KEY (workspace_id, skill_id) REFERENCES daromadar.skills (workspace_id, skill_id),
    CHECK ((taint = 0) = (tainted_at_ms IS NULL)),
    CHECK ((status IN ('completed','failed','cancelled')) = (finished_at_ms IS NOT NULL)),
    CHECK ((status = 'failed') = (fail_kind IS NOT NULL)),
    CHECK ((status IN ('waiting_approval','waiting_user','waiting_quota','waiting_unseal','sleeping')) = (wait_key IS NOT NULL)),
    CHECK (wait_deadline_ms IS NULL OR wait_key IS NOT NULL),
    CHECK (engine_cancelled_at_ms IS NULL OR cancel_requested_at_ms IS NOT NULL),
    CHECK (trigger_origin <> 'scheduled' OR schedule_id IS NOT NULL),
    CHECK (trigger_origin IN ('scheduled','followup') OR schedule_id IS NULL)
    -- "a followup has a parent" is an insert-only rule in runs_guard, not a CHECK: the self-referencing FK below
    -- nulls parent_run_id when retention GC deletes the parent (§11), and a CHECK would block that delete
);
ALTER TABLE daromadar.runs ADD FOREIGN KEY (workspace_id, parent_run_id)
    REFERENCES daromadar.runs (workspace_id, run_id) ON DELETE SET NULL (parent_run_id);
CREATE UNIQUE INDEX runs_client_request ON daromadar.runs (workspace_id, client_request_id)
    WHERE client_request_id IS NOT NULL;
CREATE INDEX runs_list        ON daromadar.runs (workspace_id, created_at_ms DESC, run_id DESC);
CREATE INDEX runs_by_status   ON daromadar.runs (workspace_id, status, created_at_ms DESC, run_id DESC);
CREATE INDEX runs_active      ON daromadar.runs (workspace_id, updated_at_ms DESC)
    WHERE status NOT IN ('completed','failed','cancelled');
CREATE INDEX runs_engine_todo ON daromadar.runs (created_at_ms) WHERE engine_started_at_ms IS NULL;
CREATE INDEX runs_cancel_todo ON daromadar.runs (cancel_requested_at_ms)
    WHERE cancel_requested_at_ms IS NOT NULL AND engine_cancelled_at_ms IS NULL;
CREATE INDEX runs_parent      ON daromadar.runs (parent_run_id) WHERE parent_run_id IS NOT NULL;
CREATE INDEX runs_schedule    ON daromadar.runs (schedule_id, created_at_ms DESC) WHERE schedule_id IS NOT NULL;
CREATE INDEX runs_policy      ON daromadar.runs (policy_version_id);
CREATE INDEX runs_gc          ON daromadar.runs (finished_at_ms) WHERE finished_at_ms IS NOT NULL;

CREATE FUNCTION daromadar.runs_guard() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF TG_OP = 'INSERT' THEN
        IF NEW.trigger_origin = 'followup' AND NEW.parent_run_id IS NULL THEN
            RAISE EXCEPTION 'runs: followup needs a parent' USING ERRCODE = 'check_violation';
        END IF;
        RETURN NEW;
    END IF;
    -- TG_OP = 'UPDATE' from here on; parent_run_id is not checked, so the FK's SET NULL is never blocked
    IF (NEW.workspace_id, NEW.actor_id, NEW.trigger_origin, NEW.created_at_ms)
       IS DISTINCT FROM (OLD.workspace_id, OLD.actor_id, OLD.trigger_origin, OLD.created_at_ms) THEN
        RAISE EXCEPTION 'runs: identity columns are immutable' USING ERRCODE = 'check_violation';
    END IF;
    IF (NEW.taint & OLD.taint) <> OLD.taint THEN
        RAISE EXCEPTION 'runs: taint may only grow' USING ERRCODE = 'check_violation';
    END IF;
    IF OLD.tainted_at_ms IS NOT NULL AND NEW.tainted_at_ms IS DISTINCT FROM OLD.tainted_at_ms THEN
        RAISE EXCEPTION 'runs: tainted_at_ms is set once' USING ERRCODE = 'check_violation';
    END IF;
    IF NOT (NEW.trusted_origins @> OLD.trusted_origins) OR NOT (NEW.workspace_origins @> OLD.workspace_origins) THEN
        RAISE EXCEPTION 'runs: trusted origin sets may only grow' USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.last_message_seq < OLD.last_message_seq OR NEW.last_change_seq < OLD.last_change_seq
       OR NEW.tokens_used < OLD.tokens_used OR NEW.turns_used < OLD.turns_used THEN
        RAISE EXCEPTION 'runs: counters may only grow' USING ERRCODE = 'check_violation';
    END IF;
    IF OLD.status IN ('completed','failed','cancelled') AND NEW.status <> OLD.status THEN
        RAISE EXCEPTION 'runs: terminal status is final' USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.status = 'queued' AND OLD.status <> 'queued' THEN
        RAISE EXCEPTION 'runs: cannot return to queued' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER runs_guard BEFORE INSERT OR UPDATE ON daromadar.runs FOR EACH ROW EXECUTE FUNCTION daromadar.runs_guard();

CREATE TABLE daromadar.turns (
    turn_id                  uuid    PRIMARY KEY,
    workspace_id             uuid    NOT NULL,
    run_id                   uuid    NOT NULL,
    turn_no                  integer NOT NULL CHECK (turn_no >= 1),
    attempt                  integer NOT NULL CHECK (attempt >= 1),
    provider_id              text    NOT NULL CHECK (provider_id ~ '^(claude|codex|agy|api:[a-z0-9][a-z0-9_-]{0,62})$'),
    model                    text    CHECK (length(model) <= 128),
    state                    text    NOT NULL CHECK (state IN ('starting','running','paused','finished','abandoned')),
    pause_reason             text    CHECK (pause_reason IN ('approval','user_question','vault_sealed')),  -- first wins
    session_mode             text    NOT NULL CHECK (session_mode IN ('resume','replay')),               -- spec 12 §13; first turn = replay
    provider_pid             integer CHECK (provider_pid > 0),
    outcome                  text    CHECK (outcome IN ('completed','paused_for_approval','asked_user',
                                        'quota_exhausted','provider_error','interrupted','not_started')),  -- §12 AttemptOutcome
    outcome_detail           jsonb   NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(outcome_detail) = 'object'),
    end_kind                 text    CHECK (end_kind ~ '^[a-z][a-z0-9_]{0,63}$'),   -- harness end class (spec 05)
    step_result              jsonb   CHECK (step_result IS NULL OR jsonb_typeof(step_result) = 'object'),
                                     -- spec 12 §4.2 step 10: the TurnStep that turn:{n} returns; replayed by §10.1 step 4a
    mcp_token_hash           bytea   UNIQUE CHECK (octet_length(mcp_token_hash) = 32),  -- SHA-256 of the per-attempt bearer
    mcp_token_expires_at_ms  bigint,                                                  -- store clock (§2)
    mcp_token_revoked_at_ms  bigint,   -- closed to admission: for every provider, api:* included (which has no token)
    stop_violation           boolean NOT NULL DEFAULT false,   -- both sticky and independent (spec 12 §4.3)
    stop_refusal             boolean NOT NULL DEFAULT false,
    vendor_session_id        text    CHECK (length(vendor_session_id) BETWEEN 1 AND 200),
    input_digest             bytea   NOT NULL CHECK (octet_length(input_digest) = 32),  -- SHA-256(canon(assembled input))
    context_manifest         jsonb   NOT NULL DEFAULT '{}',          -- item ids + digests (spec 12)
    skill_id                 uuid,
    last_call_seq            integer NOT NULL DEFAULT 0 CHECK (last_call_seq >= 0),
    change_seq               bigint  NOT NULL CHECK (change_seq >= 1),   -- row version from runs.last_change_seq (§9.5)
    input_tokens             bigint  CHECK (input_tokens >= 0),             -- inclusive of cache read/write
    cache_read_input_tokens  bigint  CHECK (cache_read_input_tokens >= 0),  -- subset of input_tokens
    cache_write_input_tokens bigint  CHECK (cache_write_input_tokens >= 0), -- subset of input_tokens
    output_tokens            bigint  CHECK (output_tokens >= 0),
    reasoning_output_tokens  bigint  CHECK (reasoning_output_tokens >= 0),  -- claude: Σ thinkingTokens (spec 05 §9.2); NULL when not reported
    usage_source             text    NOT NULL DEFAULT 'unavailable' CHECK (usage_source IN ('reported','derived','unavailable')),
    usage_field_sources      jsonb   NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(usage_field_sources) = 'object'),  -- field -> source (spec 05 UsageField)
    usage_raw                jsonb,                                  -- vendor usage object(s), verbatim (spec 05 §9.1)
    cost_estimate_usd_micros bigint  CHECK (cost_estimate_usd_micros >= 0),   -- list-price estimate, not billing
    compacted                boolean NOT NULL DEFAULT false,
    exit_code                integer,
    ttft_ms                  bigint  CHECK (ttft_ms >= 0),
    latency_ms               bigint  CHECK (latency_ms >= 0),
    trace_id                 text    CHECK (trace_id ~ '^[0-9a-f]{32}$'),
    span_id                  text    CHECK (span_id ~ '^[0-9a-f]{16}$'),
    started_at_ms            bigint  NOT NULL,
    running_at_ms            bigint,
    paused_at_ms             bigint,
    ended_at_ms              bigint,
    UNIQUE (run_id, turn_no, attempt),
    UNIQUE (workspace_id, run_id, turn_id),
    FOREIGN KEY (workspace_id, run_id) REFERENCES daromadar.runs (workspace_id, run_id) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, skill_id) REFERENCES daromadar.skills (workspace_id, skill_id),
    CHECK ((state IN ('finished','abandoned')) = (ended_at_ms IS NOT NULL)),
    CHECK (state <> 'finished' OR outcome IS NOT NULL),
    CHECK (state <> 'finished' OR outcome = 'not_started' OR step_result IS NOT NULL),
    CHECK (state <> 'paused' OR (pause_reason IS NOT NULL AND paused_at_ms IS NOT NULL)),
    CHECK ((pause_reason IS NULL) = (paused_at_ms IS NULL)),
    CHECK ((mcp_token_hash IS NULL) = (mcp_token_expires_at_ms IS NULL)),
    CHECK (state NOT IN ('finished','abandoned') OR mcp_token_hash IS NULL OR mcp_token_revoked_at_ms IS NOT NULL),
    CHECK (usage_source <> 'unavailable' OR (input_tokens IS NULL AND cache_read_input_tokens IS NULL
           AND cache_write_input_tokens IS NULL AND output_tokens IS NULL AND reasoning_output_tokens IS NULL))
);
CREATE INDEX turns_open ON daromadar.turns (run_id) WHERE state IN ('starting','running','paused');
CREATE INDEX turns_skill ON daromadar.turns (skill_id) WHERE skill_id IS NOT NULL;
CREATE UNIQUE INDEX turns_change ON daromadar.turns (run_id, change_seq);

CREATE FUNCTION daromadar.turn_state_ok(from_s text, to_s text) RETURNS boolean
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog AS $$
    SELECT (from_s, to_s) IN (VALUES
        ('starting','running'), ('starting','paused'), ('starting','finished'), ('starting','abandoned'),
        ('running','paused'), ('running','finished'), ('running','abandoned'),
        ('paused','finished'), ('paused','abandoned'))
$$;

CREATE FUNCTION daromadar.turns_guard() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF (NEW.workspace_id, NEW.run_id, NEW.turn_no, NEW.attempt, NEW.provider_id, NEW.input_digest, NEW.started_at_ms,
        NEW.session_mode)
       IS DISTINCT FROM
       (OLD.workspace_id, OLD.run_id, OLD.turn_no, OLD.attempt, OLD.provider_id, OLD.input_digest, OLD.started_at_ms,
        OLD.session_mode) THEN
        RAISE EXCEPTION 'turns: identity columns are immutable' USING ERRCODE = 'check_violation';
    END IF;
    IF OLD.state IN ('finished','abandoned') AND ROW(NEW.*) IS DISTINCT FROM ROW(OLD.*) THEN
        RAISE EXCEPTION 'turns: an ended attempt is final' USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.state <> OLD.state AND NOT daromadar.turn_state_ok(OLD.state, NEW.state) THEN
        RAISE EXCEPTION 'turns: illegal transition % -> %', OLD.state, NEW.state USING ERRCODE = 'check_violation';
    END IF;
    IF OLD.pause_reason IS NOT NULL AND NEW.pause_reason IS DISTINCT FROM OLD.pause_reason THEN
        RAISE EXCEPTION 'turns: pause_reason is set once (first wins)' USING ERRCODE = 'check_violation';
    END IF;
    IF (OLD.mcp_token_hash, OLD.mcp_token_expires_at_ms) IS DISTINCT FROM (NEW.mcp_token_hash, NEW.mcp_token_expires_at_ms) THEN
        RAISE EXCEPTION 'turns: the token hash is set at insert only' USING ERRCODE = 'check_violation';
    END IF;
    IF OLD.mcp_token_revoked_at_ms IS NOT NULL AND NEW.mcp_token_revoked_at_ms IS DISTINCT FROM OLD.mcp_token_revoked_at_ms THEN
        RAISE EXCEPTION 'turns: revocation is final' USING ERRCODE = 'check_violation';
    END IF;
    IF (OLD.stop_violation AND NOT NEW.stop_violation) OR (OLD.stop_refusal AND NOT NEW.stop_refusal) THEN
        RAISE EXCEPTION 'turns: stop facts are sticky' USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.last_call_seq < OLD.last_call_seq THEN
        RAISE EXCEPTION 'turns: last_call_seq may only grow' USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.change_seq <= OLD.change_seq THEN
        RAISE EXCEPTION 'turns: every update takes a new change_seq' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER turns_guard BEFORE UPDATE ON daromadar.turns FOR EACH ROW EXECUTE FUNCTION daromadar.turns_guard();

CREATE TABLE daromadar.artifacts (
    artifact_id    uuid    PRIMARY KEY,
    workspace_id   uuid    NOT NULL REFERENCES daromadar.workspaces (workspace_id),
    run_id         uuid,
    source_call_id uuid,                                   -- FK added in 0004
    sha256         bytea   NOT NULL CHECK (octet_length(sha256) = 32),
    size_bytes     bigint  NOT NULL CHECK (size_bytes >= 0),
    mime           text    NOT NULL CHECK (mime ~ '^[a-z0-9.+-]+/[a-z0-9.+-]+$'),
    path           text    NOT NULL CHECK (path ~ '^[0-9a-f]{2}/[0-9a-f]{64}$'),   -- relative to <data>/artifacts/
    sensitivity    text    NOT NULL CHECK (sensitivity IN ('normal','untrusted','secret_bearing')),
    taint          integer NOT NULL DEFAULT 0 CHECK (taint BETWEEN 0 AND 65535),
    label          text    CHECK (length(label) <= 300),
    created_at_ms  bigint  NOT NULL,
    expires_at_ms  bigint,
    deleted_at_ms  bigint,
    UNIQUE (workspace_id, artifact_id),
    FOREIGN KEY (workspace_id, run_id) REFERENCES daromadar.runs (workspace_id, run_id) ON DELETE CASCADE,
    CHECK (path = encode(substring(sha256 FROM 1 FOR 1), 'hex') || '/' || encode(sha256, 'hex'))
);
CREATE INDEX artifacts_run    ON daromadar.artifacts (run_id) WHERE run_id IS NOT NULL;
CREATE INDEX artifacts_sha    ON daromadar.artifacts (sha256);
CREATE INDEX artifacts_expiry ON daromadar.artifacts (expires_at_ms) WHERE deleted_at_ms IS NULL AND expires_at_ms IS NOT NULL;

CREATE TABLE daromadar.messages (
    workspace_id     uuid    NOT NULL,
    run_id           uuid    NOT NULL,
    seq              bigint  NOT NULL CHECK (seq >= 1),
    message_id       uuid    NOT NULL UNIQUE,
    turn_no          integer CHECK (turn_no >= 1),
    turn_id          uuid,                                 -- attempt row; NULL for run-level rows and turn_input
    call_id          uuid,                                 -- question / answer: the ask_user call (FK added in 0004)
    kind             text    NOT NULL CHECK (kind IN ('owner_input','owner_note','turn_input','assistant_text',
                                'question','answer','summary','notice')),
    role             text    NOT NULL CHECK (role IN ('owner','assistant','daemon')),
    trust            text    NOT NULL CHECK (trust IN ('owner','daemon','trusted_tool','untrusted')),
    taint            integer NOT NULL DEFAULT 0 CHECK (taint BETWEEN 0 AND 65535),
    content          jsonb   NOT NULL CHECK (jsonb_typeof(content) = 'object'),
    content_digest   bytea   NOT NULL CHECK (octet_length(content_digest) = 32),   -- of the original content
    artifact_id      uuid,
    provider_id      text    CHECK (provider_id ~ '^(claude|codex|agy|api:[a-z0-9][a-z0-9_-]{0,62})$'),
    is_final         boolean NOT NULL DEFAULT false,       -- last assistant_text of an attempt
    covers_from_turn integer CHECK (covers_from_turn >= 1),
    covers_to_turn   integer CHECK (covers_to_turn >= 1),
    provider_visible boolean NOT NULL DEFAULT true,
    created_at_ms    bigint  NOT NULL,
    redacted_at_ms   bigint,                               -- latest redaction
    redaction_reason text    CHECK (length(redaction_reason) BETWEEN 1 AND 1000),
    redaction_no     integer NOT NULL DEFAULT 0 CHECK (redaction_no >= 0),   -- number of redactions applied
    PRIMARY KEY (run_id, seq),
    FOREIGN KEY (workspace_id, run_id) REFERENCES daromadar.runs (workspace_id, run_id) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, run_id, turn_id) REFERENCES daromadar.turns (workspace_id, run_id, turn_id) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, artifact_id) REFERENCES daromadar.artifacts (workspace_id, artifact_id)
        ON DELETE SET NULL (artifact_id),
    CHECK ((redacted_at_ms IS NULL) = (redaction_reason IS NULL)),
    CHECK ((redaction_no = 0) = (redacted_at_ms IS NULL)),
    CHECK (role = CASE kind WHEN 'owner_input' THEN 'owner' WHEN 'owner_note' THEN 'owner' WHEN 'answer' THEN 'owner'
                            WHEN 'assistant_text' THEN 'assistant' WHEN 'question' THEN 'assistant'
                            ELSE 'daemon' END),
    CHECK (kind NOT IN ('question','answer') OR call_id IS NOT NULL),
    CHECK (kind <> 'turn_input' OR (turn_no IS NOT NULL AND turn_id IS NULL)),
    CHECK ((kind = 'summary') = (covers_from_turn IS NOT NULL)),
    CHECK ((covers_from_turn IS NULL) = (covers_to_turn IS NULL)),
    CHECK (covers_from_turn IS NULL OR covers_from_turn <= covers_to_turn),
    CHECK (NOT is_final OR kind = 'assistant_text')
);
CREATE INDEX messages_turn     ON daromadar.messages (turn_id) WHERE turn_id IS NOT NULL;
CREATE INDEX messages_artifact ON daromadar.messages (artifact_id) WHERE artifact_id IS NOT NULL;
CREATE UNIQUE INDEX messages_one_turn_input ON daromadar.messages (run_id, turn_no) WHERE kind = 'turn_input';
CREATE UNIQUE INDEX messages_one_summary    ON daromadar.messages (run_id, covers_from_turn, covers_to_turn) WHERE kind = 'summary';
CREATE UNIQUE INDEX messages_one_question   ON daromadar.messages (call_id) WHERE kind = 'question';
CREATE UNIQUE INDEX messages_one_answer     ON daromadar.messages (call_id) WHERE kind = 'answer';

CREATE FUNCTION daromadar.messages_guard() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF (NEW.workspace_id, NEW.run_id, NEW.seq, NEW.message_id, NEW.turn_no, NEW.turn_id, NEW.call_id, NEW.kind,
        NEW.role, NEW.trust, NEW.taint, NEW.content_digest, NEW.covers_from_turn, NEW.covers_to_turn, NEW.created_at_ms)
       IS DISTINCT FROM
       (OLD.workspace_id, OLD.run_id, OLD.seq, OLD.message_id, OLD.turn_no, OLD.turn_id, OLD.call_id, OLD.kind,
        OLD.role, OLD.trust, OLD.taint, OLD.content_digest, OLD.covers_from_turn, OLD.covers_to_turn, OLD.created_at_ms) THEN
        RAISE EXCEPTION 'messages: identity columns are immutable' USING ERRCODE = 'check_violation';
    END IF;
    -- a redaction is the only content change; every redaction takes redaction_no + 1 (spec 08 §9.2: repeatable,
    -- so a second leak found later in an already redacted row can still be removed)
    IF NEW.redaction_no <> OLD.redaction_no
       AND NOT (NEW.redaction_no = OLD.redaction_no + 1 AND NEW.redacted_at_ms IS NOT NULL) THEN
        RAISE EXCEPTION 'messages: redaction_no advances by one per redaction' USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.content IS DISTINCT FROM OLD.content
       AND NOT (NEW.redaction_no = OLD.redaction_no + 1 AND NEW.redacted_at_ms IS NOT NULL) THEN
        RAISE EXCEPTION 'messages: content changes only by a redaction (redaction_no + 1)' USING ERRCODE = 'check_violation';
    END IF;
    IF (NEW.redacted_at_ms, NEW.redaction_reason) IS DISTINCT FROM (OLD.redacted_at_ms, OLD.redaction_reason)
       AND NEW.redaction_no = OLD.redaction_no THEN
        RAISE EXCEPTION 'messages: redaction columns change only with redaction_no + 1' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER messages_guard BEFORE UPDATE ON daromadar.messages FOR EACH ROW EXECUTE FUNCTION daromadar.messages_guard();
