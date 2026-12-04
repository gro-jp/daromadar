CREATE TABLE daromadar.memory_notes (                        -- spec 15 §12.2 NoteRevision
    workspace_id               uuid     NOT NULL REFERENCES daromadar.workspaces (workspace_id),
    note_id                    uuid     NOT NULL,
    revision                   integer  NOT NULL CHECK (revision >= 1),
    kind                       text     NOT NULL CHECK (kind IN ('note','entity_summary','forget_proposal')),
    status                     text     NOT NULL CHECK (status IN ('active','quarantined','rejected','forgotten',
                                          'expired','replaced','purged')),
    trust                      text     NOT NULL CHECK (trust IN ('quarantined','agent_inferred','trusted')),   -- MemoryTrust
    origin_trust               text     NOT NULL CHECK (origin_trust IN ('owner','daemon','trusted_tool','untrusted')),
    taint                      integer  NOT NULL DEFAULT 0 CHECK (taint BETWEEN 0 AND 65535),
    title                      text     CHECK (length(title) <= 300),
    body                       text     NOT NULL CHECK (length(body) <= 65536),
    tags                       text[]   NOT NULL DEFAULT '{}',
    entity_ids                 uuid[]   NOT NULL DEFAULT '{}',          -- silsila node ids (spec 03)
    entity_ns                  text     NOT NULL CHECK (entity_ns IN ('main','quarantine')),
    targets                    text[]   NOT NULL DEFAULT '{}',          -- MemId display strings ('f.<uuid>', 'n.<uuid>', 'e.<uuid>')
    provenance                 jsonb    NOT NULL CHECK (jsonb_typeof(provenance) = 'object'),   -- ProvenanceV1 (spec 15 §3)
    idempotency_key            bytea    CHECK (octet_length(idempotency_key) = 32),
    content_sha256             bytea    NOT NULL CHECK (octet_length(content_sha256) = 32),
    chunk_count                smallint NOT NULL CHECK (chunk_count BETWEEN 0 AND 64),
    tx_from_ms                 bigint   NOT NULL,
    tx_to_ms                   bigint,
    created_by_actor_id        uuid     NOT NULL,
    run_id                     uuid,                                     -- copied from provenance for indexing
    call_id                    uuid,
    status_changed_at_ms       bigint   NOT NULL,
    status_changed_by_actor_id uuid,
    purged_at_ms               bigint,
    purge_audit_event_id       uuid,                                     -- PurgeTicket.audit_event_id (spec 15 §9.3)
    PRIMARY KEY (workspace_id, note_id, revision),
    FOREIGN KEY (workspace_id, created_by_actor_id) REFERENCES daromadar.actors (workspace_id, actor_id),
    FOREIGN KEY (workspace_id, status_changed_by_actor_id) REFERENCES daromadar.actors (workspace_id, actor_id),
    FOREIGN KEY (workspace_id, run_id) REFERENCES daromadar.runs (workspace_id, run_id) ON DELETE SET NULL (run_id),
    FOREIGN KEY (workspace_id, call_id) REFERENCES daromadar.tool_calls (workspace_id, call_id) ON DELETE SET NULL (call_id),
    CHECK (status = 'purged' OR length(body) >= 1),
    CHECK ((status = 'purged') = (purged_at_ms IS NOT NULL)),
    CHECK ((status = 'purged') = (purge_audit_event_id IS NOT NULL)),
    CHECK (status <> 'purged' OR (body = '' AND title IS NULL AND cardinality(tags) = 0)),
    CHECK (tx_to_ms IS NULL OR tx_to_ms >= tx_from_ms),
    CHECK (kind <> 'entity_summary' OR cardinality(entity_ids) = 1),
    CHECK (kind <> 'forget_proposal' OR cardinality(targets) >= 1)
);
CREATE UNIQUE INDEX memory_notes_current     ON daromadar.memory_notes (workspace_id, note_id) WHERE tx_to_ms IS NULL;
CREATE UNIQUE INDEX memory_notes_one_summary ON daromadar.memory_notes (workspace_id, (entity_ids[1]))
    WHERE kind = 'entity_summary' AND status = 'active' AND tx_to_ms IS NULL;
CREATE UNIQUE INDEX memory_notes_idempotency ON daromadar.memory_notes (workspace_id, idempotency_key) WHERE idempotency_key IS NOT NULL;
CREATE INDEX memory_notes_content  ON daromadar.memory_notes (workspace_id, content_sha256) WHERE tx_to_ms IS NULL;
CREATE INDEX memory_notes_live     ON daromadar.memory_notes (workspace_id, status, tx_from_ms DESC) WHERE tx_to_ms IS NULL;
CREATE INDEX memory_notes_entities ON daromadar.memory_notes USING gin (entity_ids);
CREATE INDEX memory_notes_run      ON daromadar.memory_notes (run_id) WHERE run_id IS NOT NULL;
CREATE INDEX memory_notes_call     ON daromadar.memory_notes (call_id) WHERE call_id IS NOT NULL;

-- Exactly three UPDATE shapes (spec 15 §12.6): (0) a referential SET NULL of run_id / call_id; (1) closing a revision
-- (tx_to_ms NULL -> value, nothing else); (2) the ticketed purge. Every other status change is a new revision
-- (spec 15 §10.1). run_id / call_id are excluded from the comparisons so run GC is never blocked (§6 rule).
CREATE FUNCTION daromadar.memory_notes_guard() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
DECLARE
    ticket  text  := coalesce(current_setting('daromadar.purge_ticket', true), '');
    old_row jsonb := to_jsonb(OLD) - 'run_id' - 'call_id';
    new_row jsonb := to_jsonb(NEW) - 'run_id' - 'call_id';
    purge_cols text[] := ARRAY['status','title','body','tags','provenance','purged_at_ms','purge_audit_event_id',
                               'status_changed_at_ms','status_changed_by_actor_id'];
BEGIN
    IF new_row = old_row THEN
        RETURN NEW;                                                            -- (0)
    END IF;
    IF OLD.tx_to_ms IS NULL AND NEW.tx_to_ms IS NOT NULL
       AND (new_row - 'tx_to_ms') = (old_row - 'tx_to_ms') THEN
        RETURN NEW;                                                            -- (1)
    END IF;
    IF OLD.status <> 'purged' AND NEW.status = 'purged' THEN                   -- (2)
        IF ticket = '' OR ticket IS DISTINCT FROM NEW.purge_audit_event_id::text THEN
            RAISE EXCEPTION 'memory_notes: purge needs daromadar.purge_ticket = purge_audit_event_id'
                USING ERRCODE = 'check_violation';
        END IF;
        -- jsonb_set create_missing = false: only a source that already has a url key (ToolResult) is blanked
        IF NEW.title IS NOT NULL OR NEW.body <> '' OR cardinality(NEW.tags) <> 0
           OR NEW.provenance IS DISTINCT FROM jsonb_set(OLD.provenance, '{source,url}', 'null'::jsonb, false) THEN
            RAISE EXCEPTION 'memory_notes: purge blanks title, body, tags and provenance.source.url'
                USING ERRCODE = 'check_violation';
        END IF;
        IF (new_row - purge_cols) IS DISTINCT FROM (old_row - purge_cols) THEN
            RAISE EXCEPTION 'memory_notes: purge changes no other column' USING ERRCODE = 'check_violation';
        END IF;
        RETURN NEW;
    END IF;
    RAISE EXCEPTION 'memory_notes: only closing a revision and the ticketed purge update a row (status % -> %)',
        OLD.status, NEW.status USING ERRCODE = 'check_violation';
END $$;
CREATE TRIGGER memory_notes_guard BEFORE UPDATE ON daromadar.memory_notes FOR EACH ROW EXECUTE FUNCTION daromadar.memory_notes_guard();
CREATE TRIGGER memory_notes_no_delete BEFORE DELETE ON daromadar.memory_notes FOR EACH ROW EXECUTE FUNCTION daromadar.audit_append_only();

CREATE TABLE daromadar.memory_index_generations (            -- spec 15 §8.1, §8.6, §12.6
    workspace_id            uuid    NOT NULL REFERENCES daromadar.workspaces (workspace_id),
    generation_no           integer NOT NULL CHECK (generation_no >= 1),
    model_id                text    NOT NULL CHECK (length(model_id) BETWEEN 1 AND 256),   -- embedder tag <model>@<revision> (spec 02 §4)
    dims                    integer NOT NULL CHECK (dims BETWEEN 1 AND 4096),              -- spec 02 §4
    lexical_analyzer_id     text    NOT NULL CHECK (length(lexical_analyzer_id) BETWEEN 1 AND 64),   -- 'lexical:simple-v1'
    collection              text    NOT NULL UNIQUE CHECK (collection ~ '^[a-z0-9][a-z0-9_.:-]{0,127}$'),
                                    -- spec 02 §3 CollectionName; named daromadar.mem.<workspace_id>.g<n> (spec 15 §8.1)
    collection_spec         jsonb   NOT NULL CHECK (jsonb_typeof(collection_spec) = 'object'),   -- nuqta CollectionSpec (serde form)
    collection_spec_sha256  bytea   NOT NULL CHECK (octet_length(collection_spec_sha256) = 32),
    backend_id              text    NOT NULL CHECK (backend_id IN ('hnsw+pg','hnsw+redb','qdrant')),   -- spec 15 §8.6
    graph_store_id          text    NOT NULL CHECK (graph_store_id IN ('pg','redb')),
    state                   text    NOT NULL CHECK (state IN ('building','active','retired','failed','dropped')),
    backfill_cursor         jsonb   NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(backfill_cursor) = 'object'),
    graph_cursor_main       bigint  NOT NULL DEFAULT 0 CHECK (graph_cursor_main >= 0),         -- silsila Rev, namespace main
    graph_cursor_quarantine bigint  NOT NULL DEFAULT 0 CHECK (graph_cursor_quarantine >= 0),   -- silsila Rev, namespace quarantine
    failed_code             text    CHECK (failed_code ~ '^[a-z][a-z0-9_]{0,63}$'),
    created_at_ms           bigint  NOT NULL,
    activated_at_ms         bigint,
    retired_at_ms           bigint,
    finished_at_ms          bigint,                            -- failed / dropped
    PRIMARY KEY (workspace_id, generation_no),
    CHECK (state NOT IN ('active','retired') OR activated_at_ms IS NOT NULL),
    CHECK ((state IN ('failed','dropped')) = (finished_at_ms IS NOT NULL)),
    CHECK ((state = 'failed') = (failed_code IS NOT NULL))
);
CREATE UNIQUE INDEX memory_index_generations_one_active   ON daromadar.memory_index_generations (workspace_id) WHERE state = 'active';
CREATE UNIQUE INDEX memory_index_generations_one_building ON daromadar.memory_index_generations (workspace_id) WHERE state = 'building';

CREATE FUNCTION daromadar.memory_generation_ok(from_s text, to_s text) RETURNS boolean
    LANGUAGE sql IMMUTABLE SET search_path = pg_catalog AS $$
    SELECT (from_s, to_s) IN (VALUES ('building','active'), ('building','failed'), ('active','retired'),
                                     ('retired','dropped'))
$$;
CREATE FUNCTION daromadar.memory_index_generations_guard() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF (NEW.workspace_id, NEW.generation_no, NEW.model_id, NEW.dims, NEW.lexical_analyzer_id, NEW.collection,
        NEW.collection_spec, NEW.collection_spec_sha256, NEW.graph_store_id, NEW.created_at_ms)
       IS DISTINCT FROM (OLD.workspace_id, OLD.generation_no, OLD.model_id, OLD.dims, OLD.lexical_analyzer_id,
        OLD.collection, OLD.collection_spec, OLD.collection_spec_sha256, OLD.graph_store_id, OLD.created_at_ms) THEN
        RAISE EXCEPTION 'memory_index_generations: identity is immutable' USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.state <> OLD.state AND NOT daromadar.memory_generation_ok(OLD.state, NEW.state) THEN
        RAISE EXCEPTION 'memory_index_generations: illegal transition % -> %', OLD.state, NEW.state USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.backend_id IS DISTINCT FROM OLD.backend_id AND OLD.state NOT IN ('building','active') THEN
        RAISE EXCEPTION 'memory_index_generations: backend_id changes only on a building or active generation'
            USING ERRCODE = 'check_violation';
    END IF;
    IF NEW.graph_cursor_main < OLD.graph_cursor_main OR NEW.graph_cursor_quarantine < OLD.graph_cursor_quarantine THEN
        RAISE EXCEPTION 'memory_index_generations: graph cursors may only grow' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER memory_index_generations_guard BEFORE UPDATE ON daromadar.memory_index_generations
    FOR EACH ROW EXECUTE FUNCTION daromadar.memory_index_generations_guard();

CREATE TABLE daromadar.memory_lexical_docs (                 -- spec 15 §12.4 LexDoc
    workspace_id  uuid     NOT NULL,
    generation_no integer  NOT NULL,
    item_kind     text     NOT NULL CHECK (item_kind IN ('fact','note','entity')),
    item_id       uuid     NOT NULL,
    revision      bigint   NOT NULL CHECK (revision >= 0),
    chunk_no      smallint NOT NULL CHECK (chunk_no >= 0),
    ns            text     NOT NULL CHECK (ns IN ('main','quarantine')),
    state         text     NOT NULL CHECK (state IN ('open','closed')),
    analyzed      text     NOT NULL,               -- terms from lex::analyze joined by single spaces
    exact_keys    text[]   NOT NULL DEFAULT '{}',
    tsv           tsvector GENERATED ALWAYS AS (to_tsvector('simple'::regconfig, analyzed)) STORED,
    updated_at_ms bigint   NOT NULL,
    PRIMARY KEY (workspace_id, generation_no, item_kind, item_id, revision, chunk_no),
    FOREIGN KEY (workspace_id, generation_no)
        REFERENCES daromadar.memory_index_generations (workspace_id, generation_no) ON DELETE CASCADE
);
CREATE INDEX memory_lexical_docs_tsv   ON daromadar.memory_lexical_docs USING gin (tsv);
CREATE INDEX memory_lexical_docs_keys  ON daromadar.memory_lexical_docs USING gin (exact_keys);
CREATE INDEX memory_lexical_docs_count ON daromadar.memory_lexical_docs (workspace_id, generation_no, item_kind, ns, state);

CREATE TABLE daromadar.memory_index_jobs (                   -- spec 15 §8.2
    job_id              uuid    PRIMARY KEY,
    workspace_id        uuid    NOT NULL,
    generation_no       integer NOT NULL,
    model_id            text    NOT NULL CHECK (length(model_id) BETWEEN 1 AND 256),   -- = the generation's embedder tag
    item_kind           text    NOT NULL CHECK (item_kind IN ('fact','note','entity')),
    item_id             uuid    NOT NULL,
    revision            bigint  NOT NULL CHECK (revision >= 0),
    run_id              uuid,                                  -- writing run (read-your-writes)
    state               text    NOT NULL CHECK (state IN ('pending','running','done','dead','superseded')),
    attempts            integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    next_attempt_at_ms  bigint  NOT NULL,
    last_error_code     text    CHECK (last_error_code ~ '^[a-z][a-z0-9_]{0,63}$'),   -- codes only, never item text
    lease_owner         text    CHECK (length(lease_owner) BETWEEN 1 AND 128),
    lease_expires_at_ms bigint,                                -- store clock (§2)
    created_at_ms       bigint  NOT NULL,
    updated_at_ms       bigint  NOT NULL,
    UNIQUE (workspace_id, generation_no, item_kind, item_id, revision, model_id),
    FOREIGN KEY (workspace_id, generation_no)
        REFERENCES daromadar.memory_index_generations (workspace_id, generation_no) ON DELETE CASCADE,
    FOREIGN KEY (workspace_id, run_id) REFERENCES daromadar.runs (workspace_id, run_id) ON DELETE SET NULL (run_id),
    CHECK ((state = 'running') = (lease_expires_at_ms IS NOT NULL)),
    CHECK ((lease_owner IS NULL) = (lease_expires_at_ms IS NULL))
);
CREATE INDEX memory_index_jobs_ready ON daromadar.memory_index_jobs (created_at_ms, job_id) WHERE state IN ('pending','running');
CREATE INDEX memory_index_jobs_run   ON daromadar.memory_index_jobs (workspace_id, run_id) WHERE run_id IS NOT NULL AND state IN ('pending','running');
CREATE INDEX memory_index_jobs_item  ON daromadar.memory_index_jobs (workspace_id, generation_no, item_kind, item_id, revision DESC);
CREATE INDEX memory_index_jobs_dead  ON daromadar.memory_index_jobs (workspace_id, generation_no) WHERE state = 'dead';
CREATE INDEX memory_index_jobs_gc    ON daromadar.memory_index_jobs (updated_at_ms) WHERE state IN ('done','superseded');
