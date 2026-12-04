CREATE TABLE daromadar.telemetry_outbox (                   -- semantics: spec 08 §15.1
    id                 bigint  GENERATED ALWAYS AS IDENTITY PRIMARY KEY,   -- ClickHouse ReplacingMergeTree version
    event_id           uuid    NOT NULL UNIQUE,                            -- ClickHouse dedupe column
    workspace_id       uuid    REFERENCES daromadar.workspaces (workspace_id),   -- NULL for daemon-wide rows
    target             text    NOT NULL CHECK (target IN ('llm_turns','tool_calls','egress_events','approvals','audit_checkpoints')),
    entity_id          uuid    NOT NULL,                                   -- turn / call / approval / connection / checkpoint id
    row                jsonb   NOT NULL CHECK (jsonb_typeof(row) = 'object'),   -- row schema per target: spec 08 §14
    created_at_ms      bigint  NOT NULL,
    attempts           integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    next_attempt_at_ms bigint  NOT NULL,
    claimed_until_ms   bigint,
    delivered_at_ms    bigint,
    dead_at_ms         bigint,
    last_error_class   text    CHECK (last_error_class ~ '^[a-z][a-z0-9_]{0,63}$'),
    CHECK (delivered_at_ms IS NULL OR dead_at_ms IS NULL)
);
CREATE INDEX telemetry_outbox_ready ON daromadar.telemetry_outbox (id)
    WHERE delivered_at_ms IS NULL AND dead_at_ms IS NULL;
CREATE INDEX telemetry_outbox_target    ON daromadar.telemetry_outbox (target, id) WHERE delivered_at_ms IS NULL AND dead_at_ms IS NULL;
CREATE INDEX telemetry_outbox_delivered ON daromadar.telemetry_outbox (delivered_at_ms) WHERE delivered_at_ms IS NOT NULL;
CREATE INDEX telemetry_outbox_dead      ON daromadar.telemetry_outbox (dead_at_ms) WHERE dead_at_ms IS NOT NULL;
CREATE INDEX telemetry_outbox_ws        ON daromadar.telemetry_outbox (workspace_id) WHERE workspace_id IS NOT NULL;
