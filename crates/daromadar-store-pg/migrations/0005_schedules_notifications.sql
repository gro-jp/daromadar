CREATE TABLE daromadar.schedules (
    schedule_id               uuid    PRIMARY KEY,           -- daromadar id; the engine's cron id is zaamin_schedule_id (§10.1)
    workspace_id              uuid    NOT NULL REFERENCES daromadar.workspaces (workspace_id),
    owner_actor_id            uuid    NOT NULL,
    kind                      text    NOT NULL CHECK (kind IN ('cron','once','followup')),   -- spec 12 §15
    name                      text    NOT NULL CHECK (name ~ '^[a-z0-9][a-z0-9_-]{0,62}$'),
    cron_expr                 text    CHECK (length(cron_expr) BETWEEN 1 AND 200),
    time_zone                 text    CHECK (length(time_zone) BETWEEN 1 AND 64),
    misfire_policy            text    CHECK (misfire_policy IN ('skip','run_once','run_all')),
    due_at_ms                 bigint,                         -- once / followup
    end_at_ms                 bigint,                         -- cron only: no tick at or after it is admitted (§6.5)
    overlap                   text    NOT NULL DEFAULT 'skip' CHECK (overlap IN ('skip','queue','allow')),   -- MAC'd, immutable
    task_text                 text    NOT NULL CHECK (length(task_text) BETWEEN 1 AND 20000),   -- owner-approved instruction
    skill_id                  uuid,
    routing_role              text    NOT NULL CHECK (routing_role ~ '^[a-z0-9_-]{1,64}$'),
    created_by_run_id         uuid,                          -- origin run (followup parent)
    created_by_call_id        uuid,                          -- the schedule_create call
    origin_call_digest        bytea   CHECK (octet_length(origin_call_digest) = 32),   -- schedule_create idempotency (spec 12 §15)
    taint_at_create           integer NOT NULL DEFAULT 0 CHECK (taint_at_create BETWEEN 0 AND 65535),
    trusted_origins_at_create text[]  NOT NULL DEFAULT '{}',
    zaamin_run_id             uuid,                          -- the 'followup' workflow run for kind once / followup
    zaamin_schedule_id        uuid,                          -- kind cron: id returned by RunAdmin::schedule (§10.1); set once
    enabled                   boolean NOT NULL DEFAULT true,
    created_at_ms             bigint  NOT NULL,
    updated_at_ms             bigint  NOT NULL,
    engine_registered_at_ms   bigint,
    cancelled_at_ms           bigint,
    last_tick_ms              bigint,
    last_tick_outcome         text    CHECK (last_tick_outcome IN ('started','skipped_overlap','skipped_disabled',
                                         'skipped_expired','skipped_queue_full','failed')),
    last_fired_at_ms          bigint,
    last_run_id               uuid,
    control_mac               bytea   NOT NULL CHECK (octet_length(control_mac) = 32),   -- §6.10, immutable
    UNIQUE (workspace_id, schedule_id),
    FOREIGN KEY (workspace_id, owner_actor_id) REFERENCES daromadar.actors (workspace_id, actor_id),
    FOREIGN KEY (workspace_id, skill_id) REFERENCES daromadar.skills (workspace_id, skill_id),
    FOREIGN KEY (workspace_id, created_by_run_id) REFERENCES daromadar.runs (workspace_id, run_id) ON DELETE SET NULL (created_by_run_id),
    FOREIGN KEY (workspace_id, last_run_id) REFERENCES daromadar.runs (workspace_id, run_id) ON DELETE SET NULL (last_run_id),
    FOREIGN KEY (workspace_id, created_by_call_id) REFERENCES daromadar.tool_calls (workspace_id, call_id) ON DELETE SET NULL (created_by_call_id),
    CHECK ((kind = 'cron') = (cron_expr IS NOT NULL)),
    CHECK ((kind = 'cron') = (time_zone IS NOT NULL)),
    CHECK ((kind = 'cron') = (misfire_policy IS NOT NULL)),
    CHECK ((kind = 'cron') = (due_at_ms IS NULL)),
    CHECK (end_at_ms IS NULL OR (kind = 'cron' AND end_at_ms > created_at_ms)),
    CHECK (kind <> 'followup' OR created_by_run_id IS NOT NULL OR engine_registered_at_ms IS NOT NULL),
    CHECK (zaamin_run_id IS NULL OR kind <> 'cron'),
    CHECK (zaamin_schedule_id IS NULL OR kind = 'cron'),
    CHECK (kind <> 'cron' OR engine_registered_at_ms IS NULL OR zaamin_schedule_id IS NOT NULL),
    CHECK ((taint_at_create = 0) OR created_by_run_id IS NOT NULL OR engine_registered_at_ms IS NOT NULL),
    CHECK (cancelled_at_ms IS NULL OR NOT enabled)
);
CREATE UNIQUE INDEX schedules_live_name   ON daromadar.schedules (workspace_id, name) WHERE cancelled_at_ms IS NULL;
CREATE UNIQUE INDEX schedules_call_digest ON daromadar.schedules (workspace_id, origin_call_digest) WHERE origin_call_digest IS NOT NULL;
CREATE INDEX schedules_engine_todo ON daromadar.schedules (created_at_ms) WHERE engine_registered_at_ms IS NULL AND cancelled_at_ms IS NULL;
CREATE INDEX schedules_created_by  ON daromadar.schedules (created_by_run_id) WHERE created_by_run_id IS NOT NULL;
CREATE INDEX schedules_call        ON daromadar.schedules (created_by_call_id) WHERE created_by_call_id IS NOT NULL;
CREATE INDEX schedules_last_run    ON daromadar.schedules (last_run_id) WHERE last_run_id IS NOT NULL;
ALTER TABLE daromadar.runs ADD FOREIGN KEY (workspace_id, schedule_id) REFERENCES daromadar.schedules (workspace_id, schedule_id);

CREATE FUNCTION daromadar.schedules_guard() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF daromadar.remac_only(TG_TABLE_NAME, to_jsonb(OLD), to_jsonb(NEW)) THEN RETURN NEW; END IF;   -- §6.10
    IF (NEW.workspace_id, NEW.owner_actor_id, NEW.kind, NEW.task_text, NEW.cron_expr, NEW.time_zone, NEW.misfire_policy,
        NEW.due_at_ms, NEW.end_at_ms, NEW.overlap, NEW.skill_id, NEW.routing_role, NEW.origin_call_digest,
        NEW.taint_at_create, NEW.trusted_origins_at_create, NEW.created_at_ms, NEW.control_mac)
       IS DISTINCT FROM (OLD.workspace_id, OLD.owner_actor_id, OLD.kind, OLD.task_text, OLD.cron_expr, OLD.time_zone,
        OLD.misfire_policy, OLD.due_at_ms, OLD.end_at_ms, OLD.overlap, OLD.skill_id, OLD.routing_role,
        OLD.origin_call_digest, OLD.taint_at_create, OLD.trusted_origins_at_create, OLD.created_at_ms, OLD.control_mac) THEN
        RAISE EXCEPTION 'schedules: identity and approved instruction are immutable' USING ERRCODE = 'check_violation';
    END IF;
    IF OLD.zaamin_schedule_id IS NOT NULL AND NEW.zaamin_schedule_id IS DISTINCT FROM OLD.zaamin_schedule_id THEN
        RAISE EXCEPTION 'schedules: zaamin_schedule_id is immutable once set' USING ERRCODE = 'check_violation';
    END IF;
    IF OLD.cancelled_at_ms IS NOT NULL AND (NEW.cancelled_at_ms IS DISTINCT FROM OLD.cancelled_at_ms OR NEW.enabled) THEN
        RAISE EXCEPTION 'schedules: cancellation is final' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER schedules_guard BEFORE UPDATE ON daromadar.schedules FOR EACH ROW EXECUTE FUNCTION daromadar.schedules_guard();

CREATE TABLE daromadar.schedule_ticks (                       -- admission record per (schedule, tick): inserted by enqueue_tick, settled by admit_tick
    workspace_id   uuid    NOT NULL,
    schedule_id    uuid    NOT NULL,
    tick_ms        bigint  NOT NULL,
    state          text    NOT NULL CHECK (state IN ('pending','started','skipped')),
    run_id         uuid,                                   -- the started run; NULL after run GC
    skip_reason    text    CHECK (skip_reason IN ('skipped_overlap','skipped_disabled','skipped_expired','skipped_queue_full')),
    created_at_ms  bigint  NOT NULL,
    updated_at_ms  bigint  NOT NULL,
    PRIMARY KEY (schedule_id, tick_ms),
    FOREIGN KEY (workspace_id, schedule_id) REFERENCES daromadar.schedules (workspace_id, schedule_id),
    FOREIGN KEY (workspace_id, run_id) REFERENCES daromadar.runs (workspace_id, run_id) ON DELETE SET NULL (run_id),
    CHECK ((state = 'skipped') = (skip_reason IS NOT NULL)),
    CHECK (state <> 'pending' OR run_id IS NULL)
);
CREATE INDEX schedule_ticks_pending ON daromadar.schedule_ticks (schedule_id, tick_ms) WHERE state = 'pending';
CREATE INDEX schedule_ticks_run     ON daromadar.schedule_ticks (run_id) WHERE run_id IS NOT NULL;
CREATE INDEX schedule_ticks_gc      ON daromadar.schedule_ticks (tick_ms) WHERE state <> 'pending';

CREATE FUNCTION daromadar.schedule_ticks_guard() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF (NEW.workspace_id, NEW.schedule_id, NEW.tick_ms, NEW.created_at_ms)
       IS DISTINCT FROM (OLD.workspace_id, OLD.schedule_id, OLD.tick_ms, OLD.created_at_ms) THEN
        RAISE EXCEPTION 'schedule_ticks: identity is immutable' USING ERRCODE = 'check_violation';
    END IF;
    -- pending -> started | skipped; settled rows change only by the referential SET NULL of run_id
    IF OLD.state <> 'pending' AND (NEW.state, NEW.skip_reason) IS DISTINCT FROM (OLD.state, OLD.skip_reason) THEN
        RAISE EXCEPTION 'schedule_ticks: a settled tick is final' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER schedule_ticks_guard BEFORE UPDATE ON daromadar.schedule_ticks
    FOR EACH ROW EXECUTE FUNCTION daromadar.schedule_ticks_guard();

CREATE TABLE daromadar.notifications (
    notification_id        uuid    PRIMARY KEY,
    workspace_id           uuid    NOT NULL,
    recipient_actor_id     uuid    NOT NULL,
    run_id                 uuid,
    kind                   text    NOT NULL CHECK (kind IN ('approval_requested','question','notify_user','run_completed',
                                     'run_failed','run_cancelled','run_waiting_quota','run_waiting_unseal',
                                     'call_indeterminate','schedule_tick_skipped','breaker_open',
                                     'provider_lockdown_failed','provider_auth_required',
                                     'provider_degraded','provider_certified','memory_review','audit_alert')),
    severity               text    NOT NULL CHECK (severity IN ('info','warning','action_required')),
    trust                  text    NOT NULL CHECK (trust IN ('owner','daemon','untrusted')),   -- INV-12 label
    source_taint           integer NOT NULL DEFAULT 0 CHECK (source_taint BETWEEN 0 AND 65535),  -- run taint at creation
    title                  text    NOT NULL CHECK (length(title) BETWEEN 1 AND 300),
    body                   text    NOT NULL CHECK (length(body) <= 20000),     -- plain text, scrubbed
    options                text[]  NOT NULL DEFAULT '{}',                      -- ask_user answer options
    ref                    jsonb   NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(ref) = 'object'),
    source_call_id         uuid    UNIQUE,                                     -- notify_user / ask_user call (idempotency)
    read_state             text    NOT NULL DEFAULT 'unread' CHECK (read_state IN ('unread','read','dismissed')),
    response_state         text    CHECK (response_state IN ('open','answered','expired','cancelled')),
    response_message_seq   bigint,
    responded_by_actor_id  uuid,
    deadline_ms            bigint,                                             -- store clock (§2); NULL = no expiry
    promise_resolved_at_ms bigint,                                             -- answer:<notification_id> resolved
    created_at_ms          bigint  NOT NULL,
    read_at_ms             bigint,
    responded_at_ms        bigint,
    redacted_at_ms         bigint,                                             -- latest redaction of body
    redaction_reason       text    CHECK (length(redaction_reason) BETWEEN 1 AND 1000),
    redaction_no           integer NOT NULL DEFAULT 0 CHECK (redaction_no >= 0),
    UNIQUE (workspace_id, notification_id),
    FOREIGN KEY (workspace_id, recipient_actor_id) REFERENCES daromadar.actors (workspace_id, actor_id),
    FOREIGN KEY (workspace_id, responded_by_actor_id) REFERENCES daromadar.actors (workspace_id, actor_id),
    FOREIGN KEY (workspace_id, run_id) REFERENCES daromadar.runs (workspace_id, run_id) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, source_call_id) REFERENCES daromadar.tool_calls (workspace_id, call_id) ON DELETE SET NULL (source_call_id),
    CHECK ((kind = 'question') = (response_state IS NOT NULL)),
    CHECK (kind <> 'question' OR run_id IS NOT NULL),
    CHECK (kind = 'question' OR cardinality(options) = 0),
    CHECK (source_taint = 0 OR trust = 'untrusted'),
    CHECK (trust <> 'untrusted' OR kind IN ('question','notify_user')),
    CHECK (coalesce(response_state = 'answered', false) = (response_message_seq IS NOT NULL)),
    CHECK (coalesce(response_state = 'answered', false) = (responded_by_actor_id IS NOT NULL)),
    CHECK (coalesce(response_state IN ('answered','expired','cancelled'), false) = (responded_at_ms IS NOT NULL)),
    CHECK (promise_resolved_at_ms IS NULL OR response_state IN ('answered','expired','cancelled')),
    CHECK ((redacted_at_ms IS NULL) = (redaction_reason IS NULL)),
    CHECK ((redaction_no = 0) = (redacted_at_ms IS NULL))
);
CREATE INDEX notifications_unread ON daromadar.notifications (workspace_id, recipient_actor_id, created_at_ms DESC)
    WHERE read_state = 'unread';
CREATE INDEX notifications_list   ON daromadar.notifications (workspace_id, recipient_actor_id, created_at_ms DESC, notification_id DESC);
CREATE INDEX notifications_open_q ON daromadar.notifications (workspace_id, created_at_ms) WHERE response_state = 'open';
CREATE INDEX notifications_unsynced ON daromadar.notifications (responded_at_ms)
    WHERE response_state IN ('answered','expired','cancelled') AND promise_resolved_at_ms IS NULL;
CREATE INDEX notifications_run    ON daromadar.notifications (run_id) WHERE run_id IS NOT NULL;
CREATE INDEX notifications_gc     ON daromadar.notifications (created_at_ms) WHERE read_state <> 'unread';
CREATE UNIQUE INDEX notifications_one_memory_review ON daromadar.notifications (workspace_id, run_id)
    WHERE kind = 'memory_review';

CREATE FUNCTION daromadar.notifications_guard() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF (NEW.workspace_id, NEW.recipient_actor_id, NEW.kind, NEW.severity, NEW.trust, NEW.source_taint, NEW.title,
        NEW.options, NEW.deadline_ms, NEW.created_at_ms)
       IS DISTINCT FROM
       (OLD.workspace_id, OLD.recipient_actor_id, OLD.kind, OLD.severity, OLD.trust, OLD.source_taint, OLD.title,
        OLD.options, OLD.deadline_ms, OLD.created_at_ms) THEN
        RAISE EXCEPTION 'notifications: content and trust label are immutable' USING ERRCODE = 'check_violation';
    END IF;
    -- body changes only by a redaction (redact_matches), which takes redaction_no + 1 and may be repeated
    IF NEW.redaction_no <> OLD.redaction_no
       AND NOT (NEW.redaction_no = OLD.redaction_no + 1 AND NEW.redacted_at_ms IS NOT NULL) THEN
        RAISE EXCEPTION 'notifications: redaction_no advances by one per redaction' USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.body IS DISTINCT FROM OLD.body
       AND NOT (NEW.redaction_no = OLD.redaction_no + 1 AND NEW.redacted_at_ms IS NOT NULL) THEN
        RAISE EXCEPTION 'notifications: body changes only by a redaction (redaction_no + 1)' USING ERRCODE = 'check_violation';
    END IF;
    IF (NEW.redacted_at_ms, NEW.redaction_reason) IS DISTINCT FROM (OLD.redacted_at_ms, OLD.redaction_reason)
       AND NEW.redaction_no = OLD.redaction_no THEN
        RAISE EXCEPTION 'notifications: redaction columns change only with redaction_no + 1' USING ERRCODE = 'check_violation';
    END IF;
    IF OLD.response_state IS DISTINCT FROM 'open' AND NEW.response_state IS DISTINCT FROM OLD.response_state THEN
        RAISE EXCEPTION 'notifications: a settled question is final' USING ERRCODE = 'check_violation';
    END IF;
    IF OLD.promise_resolved_at_ms IS NOT NULL AND NEW.promise_resolved_at_ms IS DISTINCT FROM OLD.promise_resolved_at_ms THEN
        RAISE EXCEPTION 'notifications: promise_resolved_at_ms is set once' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER notifications_guard BEFORE UPDATE ON daromadar.notifications
    FOR EACH ROW EXECUTE FUNCTION daromadar.notifications_guard();
