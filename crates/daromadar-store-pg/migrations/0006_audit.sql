CREATE FUNCTION daromadar.audit_append_only() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    RAISE EXCEPTION '%: rows are append-only', TG_TABLE_NAME USING ERRCODE = 'check_violation';
END $$;

CREATE TABLE daromadar.audit_chains (
    chain_id              uuid   PRIMARY KEY,
    workspace_id          uuid   NOT NULL UNIQUE REFERENCES daromadar.workspaces (workspace_id),  -- one chain per workspace
    genesis_hash          bytea  NOT NULL CHECK (octet_length(genesis_hash) = 32),   -- spec 08 §5.3
    head_seq              bigint NOT NULL DEFAULT 0 CHECK (head_seq >= 0),
    head_hash             bytea  NOT NULL CHECK (octet_length(head_hash) = 32),
    head_recorded_at_ms   bigint,
    last_checkpoint_no    bigint NOT NULL DEFAULT 0 CHECK (last_checkpoint_no >= 0),
    last_checkpoint_seq   bigint NOT NULL DEFAULT 0 CHECK (last_checkpoint_seq >= 0),
    last_checkpoint_at_ms bigint,
    created_at_ms         bigint NOT NULL,
    CHECK (head_seq > 0 OR head_hash = genesis_hash),
    CHECK (last_checkpoint_seq <= head_seq),
    CHECK ((last_checkpoint_no = 0) = (last_checkpoint_at_ms IS NULL))
);

CREATE FUNCTION daromadar.audit_chains_guard() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF (NEW.chain_id, NEW.workspace_id, NEW.genesis_hash, NEW.created_at_ms)
       IS DISTINCT FROM (OLD.chain_id, OLD.workspace_id, OLD.genesis_hash, OLD.created_at_ms) THEN
        RAISE EXCEPTION 'audit_chains: identity is immutable' USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.head_seq < OLD.head_seq OR (NEW.head_seq = OLD.head_seq AND NEW.head_hash <> OLD.head_hash) THEN
        RAISE EXCEPTION 'audit_chains: head may only advance' USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.last_checkpoint_no < OLD.last_checkpoint_no OR NEW.last_checkpoint_seq < OLD.last_checkpoint_seq THEN
        RAISE EXCEPTION 'audit_chains: checkpoint position may only advance' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER audit_chains_guard BEFORE UPDATE ON daromadar.audit_chains FOR EACH ROW EXECUTE FUNCTION daromadar.audit_chains_guard();
CREATE TRIGGER audit_chains_no_delete BEFORE DELETE ON daromadar.audit_chains FOR EACH ROW EXECUTE FUNCTION daromadar.audit_append_only();

CREATE TABLE daromadar.audit_events (
    chain_id       uuid   NOT NULL REFERENCES daromadar.audit_chains (chain_id),
    seq            bigint NOT NULL CHECK (seq >= 1),
    recorded_at_ms bigint NOT NULL,
    event_type     text   NOT NULL CHECK (event_type ~ '^[a-z][a-z0-9_]*(\.[a-z][a-z0-9_]*)+$'
                                          AND octet_length(event_type) <= 64),   -- spec 08 §3.1 (e.g. tool_call.denied)
    run_id         uuid,                 -- no FK: audit outlives run GC
    actor_id       uuid,                 -- no FK: audit is independent of operational rows
    payload_hash   bytea  NOT NULL CHECK (octet_length(payload_hash) = 32),
    prev_hash      bytea  NOT NULL CHECK (octet_length(prev_hash) = 32),
    entry_hash     bytea  NOT NULL CHECK (octet_length(entry_hash) = 32),
    PRIMARY KEY (chain_id, seq),
    UNIQUE (chain_id, seq, payload_hash),
    UNIQUE (chain_id, seq, entry_hash)
);
CREATE INDEX audit_events_run  ON daromadar.audit_events (chain_id, run_id, seq) WHERE run_id IS NOT NULL;
CREATE INDEX audit_events_time ON daromadar.audit_events (chain_id, recorded_at_ms);
CREATE INDEX audit_events_head_mismatch ON daromadar.audit_events (chain_id, seq)
    WHERE event_type = 'audit.head_mismatch';   -- spec 08 §6.4: latest one per chain at startup
CREATE TRIGGER audit_events_append_only BEFORE UPDATE OR DELETE ON daromadar.audit_events
    FOR EACH ROW EXECUTE FUNCTION daromadar.audit_append_only();

CREATE TABLE daromadar.audit_payloads (
    chain_id           uuid     NOT NULL,
    seq                bigint   NOT NULL,
    payload_hash       bytea    NOT NULL CHECK (octet_length(payload_hash) = 32),
    payload_version    smallint NOT NULL CHECK (payload_version >= 1),     -- spec 08 §3.4
    payload            jsonb    NOT NULL CHECK (jsonb_typeof(payload) = 'object'),
    purged_at_ms       bigint,
    purge_seq          bigint,                                           -- seq of the audit.payload_purged event
    purge_reason       text     CHECK (purge_reason IN ('leaked_secret','personal_data','operator')),
    purged_by_actor_id uuid,
    PRIMARY KEY (chain_id, seq),
    FOREIGN KEY (chain_id, seq, payload_hash) REFERENCES daromadar.audit_events (chain_id, seq, payload_hash),
    FOREIGN KEY (chain_id, purge_seq) REFERENCES daromadar.audit_events (chain_id, seq),
    CHECK ((purged_at_ms IS NULL) = (purge_seq IS NULL)),
    CHECK ((purged_at_ms IS NULL) = (purge_reason IS NULL)),
    CHECK ((purged_at_ms IS NULL) = (purged_by_actor_id IS NULL)),
    CHECK (purge_seq IS NULL OR purge_seq > seq)
);
CREATE INDEX audit_payloads_purge ON daromadar.audit_payloads (chain_id, purge_seq) WHERE purge_seq IS NOT NULL;

CREATE FUNCTION daromadar.audit_payloads_guard() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF TG_OP = 'DELETE' THEN
        RAISE EXCEPTION 'audit_payloads: rows are never deleted' USING ERRCODE = 'check_violation';
    END IF;
    IF (NEW.chain_id, NEW.seq, NEW.payload_hash, NEW.payload_version)
       IS DISTINCT FROM (OLD.chain_id, OLD.seq, OLD.payload_hash, OLD.payload_version) THEN
        RAISE EXCEPTION 'audit_payloads: identity is immutable' USING ERRCODE = 'check_violation';
    END IF;
    -- spec 08 §5.4: every purge (a first one or a later one for a newly found leak) sets all five purge columns
    -- together with a purge_seq above the previous one (or above seq for the first purge); nothing else changes
    IF ROW(NEW.*) IS DISTINCT FROM ROW(OLD.*)
       AND NOT (NEW.purge_seq IS NOT NULL AND NEW.purge_seq > coalesce(OLD.purge_seq, OLD.seq)
                AND NEW.purged_at_ms IS NOT NULL AND NEW.purge_reason IS NOT NULL
                AND NEW.purged_by_actor_id IS NOT NULL) THEN
        RAISE EXCEPTION 'audit_payloads: changes only by a purge with a later purge_seq' USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.purge_seq IS NOT NULL AND NOT coalesce((NEW.payload->>'_purged')::boolean, false) THEN
        RAISE EXCEPTION 'audit_payloads: a purged payload carries "_purged": true' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER audit_payloads_guard BEFORE UPDATE OR DELETE ON daromadar.audit_payloads
    FOR EACH ROW EXECUTE FUNCTION daromadar.audit_payloads_guard();

CREATE TABLE daromadar.audit_checkpoints (                 -- spec 08 §7.1
    chain_id             uuid   NOT NULL,
    checkpoint_no        bigint NOT NULL CHECK (checkpoint_no >= 1),
    seq                  bigint NOT NULL CHECK (seq >= 1),
    entry_hash           bytea  NOT NULL CHECK (octet_length(entry_hash) = 32),
    entry_recorded_at_ms bigint NOT NULL,
    created_at_ms        bigint NOT NULL,
    prev_digest          bytea  CHECK (octet_length(prev_digest) = 32),
    digest               bytea  NOT NULL CHECK (octet_length(digest) = 32),
    public_key           bytea  CHECK (octet_length(public_key) = 32),      -- Ed25519 signing key, exported with the row (spec 08 §7.2)
    key_id               text   CHECK (key_id ~ '^[0-9a-f]{16}$'),          -- SHA-256(public key)[0..8], hex
    signed_at_ms         bigint,
    signature            bytea  CHECK (octet_length(signature) = 64),
    exported_at_ms       bigint,                                            -- set when the outbox row is delivered
    PRIMARY KEY (chain_id, checkpoint_no),
    FOREIGN KEY (chain_id, seq, entry_hash) REFERENCES daromadar.audit_events (chain_id, seq, entry_hash),
    CHECK ((checkpoint_no = 1) = (prev_digest IS NULL)),
    CHECK ((public_key IS NULL) = (key_id IS NULL) AND (key_id IS NULL) = (signed_at_ms IS NULL)
           AND (key_id IS NULL) = (signature IS NULL))
);
CREATE INDEX audit_checkpoints_seq      ON daromadar.audit_checkpoints (chain_id, seq, entry_hash);
CREATE INDEX audit_checkpoints_unsigned ON daromadar.audit_checkpoints (chain_id, checkpoint_no) WHERE signature IS NULL;

CREATE FUNCTION daromadar.audit_checkpoints_guard() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF TG_OP = 'DELETE' THEN
        RAISE EXCEPTION 'audit_checkpoints: rows are never deleted' USING ERRCODE = 'check_violation';
    END IF;
    IF (NEW.chain_id, NEW.checkpoint_no, NEW.seq, NEW.entry_hash, NEW.entry_recorded_at_ms, NEW.created_at_ms,
        NEW.prev_digest, NEW.digest)
       IS DISTINCT FROM (OLD.chain_id, OLD.checkpoint_no, OLD.seq, OLD.entry_hash, OLD.entry_recorded_at_ms,
        OLD.created_at_ms, OLD.prev_digest, OLD.digest) THEN
        RAISE EXCEPTION 'audit_checkpoints: content is immutable' USING ERRCODE = 'check_violation';
    END IF;
    IF OLD.signature IS NOT NULL AND (NEW.public_key, NEW.key_id, NEW.signed_at_ms, NEW.signature)
       IS DISTINCT FROM (OLD.public_key, OLD.key_id, OLD.signed_at_ms, OLD.signature) THEN
        RAISE EXCEPTION 'audit_checkpoints: a signature is set once' USING ERRCODE = 'check_violation';
    END IF;
    IF OLD.exported_at_ms IS NOT NULL AND NEW.exported_at_ms IS DISTINCT FROM OLD.exported_at_ms THEN
        RAISE EXCEPTION 'audit_checkpoints: exported_at_ms is set once' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER audit_checkpoints_guard BEFORE UPDATE OR DELETE ON daromadar.audit_checkpoints
    FOR EACH ROW EXECUTE FUNCTION daromadar.audit_checkpoints_guard();
