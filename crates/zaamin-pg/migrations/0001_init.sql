-- 0001_init.sql (schema zaamin and zaamin._migrations already exist: migrate step 2)
CREATE FUNCTION zaamin.now_ms() RETURNS BIGINT LANGUAGE sql VOLATILE
  AS $$ SELECT (extract(epoch FROM clock_timestamp()) * 1000)::bigint $$;
CREATE FUNCTION zaamin.key_hash(k TEXT) RETURNS BIGINT LANGUAGE sql IMMUTABLE
  AS $$ SELECT ('x' || substr(md5('zaamin.lock:' || k), 1, 16))::bit(64)::bigint $$;

-- Run incarnations: never repeat, so a lease token of a run deleted by retention cannot fence a new run that
-- reuses its id (spec 01 §8).
CREATE SEQUENCE zaamin.run_incarnation;
CREATE TABLE zaamin.runs (
  run_id                 UUID PRIMARY KEY,
  workflow_name          TEXT NOT NULL CHECK (length(workflow_name) BETWEEN 1 AND 128),
  workflow_version       INTEGER NOT NULL CHECK (workflow_version >= 1),
  status                 TEXT NOT NULL CHECK (status IN ('queued','running','waiting','version_missing',
                           'nondeterministic','completed','failed','cancelled')),
  wait_kind              TEXT CHECK (wait_kind IN ('timer','promise','lock','retry')),
  wait_ref               TEXT,
  priority               SMALLINT NOT NULL DEFAULT 0,
  idempotency_key        TEXT UNIQUE CHECK (length(idempotency_key) <= 256),
  input                  JSONB NOT NULL,
  input_digest           BYTEA NOT NULL CHECK (length(input_digest) = 32),
  output                 JSONB,
  failure                JSONB,            -- {"code","message"}
  block_detail           JSONB,
  labels                 JSONB NOT NULL DEFAULT '{}'::jsonb,
  parent_run_id          UUID REFERENCES zaamin.runs(run_id) ON DELETE SET NULL,
  parent_promise         TEXT,
  cancel_with_parent     BOOLEAN NOT NULL DEFAULT TRUE,
  schedule_id            UUID,             -- no FK: schedules may be deleted
  scheduled_for_ms       BIGINT,
  next_wake_at_ms        BIGINT,
  lease_epoch            BIGINT NOT NULL DEFAULT 0,
  incarnation            BIGINT NOT NULL DEFAULT nextval('zaamin.run_incarnation'),
  lease_worker_id        TEXT,
  lease_expires_at_ms    BIGINT,
  claim_count            INTEGER NOT NULL DEFAULT 0,
  reclaim_count          INTEGER NOT NULL DEFAULT 0,
  cancel_requested_at_ms BIGINT,
  cancel_reason          TEXT,
  created_at_ms          BIGINT NOT NULL,
  updated_at_ms          BIGINT NOT NULL,
  started_at_ms          BIGINT,
  finished_at_ms         BIGINT,
  CONSTRAINT runs_lease_ck CHECK ((status = 'running') =
      (lease_worker_id IS NOT NULL AND lease_expires_at_ms IS NOT NULL)),
  CONSTRAINT runs_wait_ck CHECK ((status = 'waiting') = (wait_kind IS NOT NULL)),
  CONSTRAINT runs_terminal_ck CHECK ((status IN ('completed','failed','cancelled')) =
      (finished_at_ms IS NOT NULL)),
  CONSTRAINT runs_idle_ck CHECK (status NOT IN ('completed','failed','cancelled','version_missing',
      'nondeterministic') OR next_wake_at_ms IS NULL)
);
CREATE INDEX runs_due_idx      ON zaamin.runs (priority DESC, next_wake_at_ms ASC, run_id)
                               WHERE next_wake_at_ms IS NOT NULL;
CREATE INDEX runs_status_idx   ON zaamin.runs (status, updated_at_ms);
CREATE INDEX runs_finished_idx ON zaamin.runs (finished_at_ms)
                               WHERE status IN ('completed','failed','cancelled');
CREATE INDEX runs_parent_idx   ON zaamin.runs (parent_run_id) WHERE parent_run_id IS NOT NULL;
CREATE INDEX runs_schedule_idx ON zaamin.runs (schedule_id, scheduled_for_ms) WHERE schedule_id IS NOT NULL;
CREATE INDEX runs_worker_idx   ON zaamin.runs (lease_worker_id) WHERE status = 'running';

CREATE TABLE zaamin.steps (
  run_id         UUID NOT NULL REFERENCES zaamin.runs(run_id) ON DELETE CASCADE,
  seq            INTEGER NOT NULL CHECK (seq >= 0),
  kind           TEXT NOT NULL CHECK (kind IN ('step','step_amo','now','random','new_id','timer',
                   'promise_create','promise_await','promise_peek','lock_acquire','lock_release','child')),
  name           TEXT NOT NULL CHECK (length(name) <= 256),
  input_hash     BYTEA NOT NULL CHECK (length(input_hash) = 32),
  state          TEXT NOT NULL CHECK (state IN ('completed','failed','retry_wait','started','indeterminate',
                   'waiting','fired')),
  attempt        INTEGER NOT NULL DEFAULT 0,
  output         JSONB,
  failure        JSONB,
  retry_at_ms    BIGINT,
  wake_at_ms     BIGINT,
  started_at_ms  BIGINT,
  recorded_at_ms BIGINT NOT NULL,
  lease_epoch    BIGINT NOT NULL,          -- epoch of the last writer (forensics)
  PRIMARY KEY (run_id, seq)
);
CREATE INDEX steps_amo_open_idx ON zaamin.steps (run_id) WHERE kind = 'step_amo' AND state = 'started';

CREATE TABLE zaamin.promises (
  run_id         UUID NOT NULL REFERENCES zaamin.runs(run_id) ON DELETE CASCADE,
  name           TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 256),
  state          TEXT NOT NULL CHECK (state IN ('pending','resolved','rejected','timed_out','cancelled')),
  value          JSONB,                    -- resolved value, or {"code","message"} for rejected
  value_digest   BYTEA,                    -- canon digest of (state, value) for duplicate detection
  deadline_at_ms BIGINT,
  created_by_run BOOLEAN NOT NULL DEFAULT FALSE,
  created_at_ms  BIGINT NOT NULL,
  settled_at_ms  BIGINT,
  settled_by     TEXT CHECK (length(settled_by) <= 128),
  PRIMARY KEY (run_id, name),
  CONSTRAINT promises_settled_ck CHECK ((state = 'pending') = (settled_at_ms IS NULL))
);
CREATE INDEX promises_deadline_idx ON zaamin.promises (deadline_at_ms)
  WHERE state = 'pending' AND deadline_at_ms IS NOT NULL;

CREATE TABLE zaamin.locks (
  lock_key       TEXT PRIMARY KEY CHECK (length(lock_key) BETWEEN 1 AND 256),
  holder_run_id  UUID NOT NULL REFERENCES zaamin.runs(run_id) ON DELETE CASCADE,
  acquire_seq    INTEGER NOT NULL,
  acquired_at_ms BIGINT NOT NULL
);
CREATE INDEX locks_holder_idx ON zaamin.locks (holder_run_id);

CREATE SEQUENCE zaamin.lock_waiter_order;
CREATE TABLE zaamin.lock_waiters (
  lock_key       TEXT NOT NULL,
  waiter_run_id  UUID NOT NULL REFERENCES zaamin.runs(run_id) ON DELETE CASCADE,
  waiter_order   BIGINT NOT NULL,
  acquire_seq    INTEGER NOT NULL,
  enqueued_at_ms BIGINT NOT NULL,
  PRIMARY KEY (lock_key, waiter_run_id)
);
CREATE INDEX lock_waiters_fifo_idx ON zaamin.lock_waiters (lock_key, waiter_order);
CREATE INDEX lock_waiters_run_idx  ON zaamin.lock_waiters (waiter_run_id);

CREATE TABLE zaamin.schedules (
  schedule_id      UUID PRIMARY KEY,
  name             TEXT NOT NULL UNIQUE CHECK (length(name) BETWEEN 1 AND 256),
  cron_expr        TEXT NOT NULL,
  time_zone        TEXT NOT NULL,          -- IANA name, e.g. 'Europe/Berlin', 'UTC'
  workflow_name    TEXT NOT NULL,
  workflow_version INTEGER,                -- NULL = current version at tick time
  input            JSONB NOT NULL,
  priority         SMALLINT NOT NULL DEFAULT 0,
  misfire_policy   TEXT NOT NULL CHECK (misfire_policy IN ('skip','run_once','run_all')),
  misfire_grace_ms BIGINT NOT NULL CHECK (misfire_grace_ms >= 0),
  max_catchup      INTEGER NOT NULL CHECK (max_catchup BETWEEN 1 AND 10000),
  enabled          BOOLEAN NOT NULL DEFAULT TRUE,
  next_tick_ms     BIGINT,                 -- NULL when the expression has no future tick
  last_tick_ms     BIGINT,
  skipped_ticks    BIGINT NOT NULL DEFAULT 0,
  labels           JSONB NOT NULL DEFAULT '{}'::jsonb,
  created_at_ms    BIGINT NOT NULL,
  updated_at_ms    BIGINT NOT NULL
);
CREATE INDEX schedules_due_idx ON zaamin.schedules (next_tick_ms) WHERE enabled AND next_tick_ms IS NOT NULL;

CREATE TABLE zaamin.workers (
  worker_id       TEXT PRIMARY KEY,
  host            TEXT NOT NULL,
  pid             INTEGER NOT NULL,
  registered      JSONB NOT NULL,          -- [{"name":…,"version":…}]
  started_at_ms   BIGINT NOT NULL,
  last_seen_at_ms BIGINT NOT NULL,
  stopped_at_ms   BIGINT
);

-- Timers are journal entries + runs.next_wake_at_ms; this view keeps the canonical name zaamin.timers (brief §4b).
CREATE VIEW zaamin.timers AS
  SELECT s.run_id, s.seq, s.name, s.wake_at_ms, s.state, r.status AS run_status
  FROM zaamin.steps s JOIN zaamin.runs r USING (run_id) WHERE s.kind = 'timer';
