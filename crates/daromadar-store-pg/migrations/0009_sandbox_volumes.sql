CREATE TABLE daromadar.sandbox_volumes (                     -- spec 06 persistent-volume trust record
    workspace_id           uuid    NOT NULL REFERENCES daromadar.workspaces (workspace_id),
    volume_name            text    NOT NULL CHECK (volume_name ~ '^dmr-[a-z0-9][a-z0-9_.-]{0,250}$'),  -- e.g. dmr-proj-<ws>-<p>
    taint                  integer NOT NULL DEFAULT 0 CHECK (taint BETWEEN 0 AND 65535),
    tainted_at_ms          bigint,
    last_tainted_by_run_id uuid,
    marked_trusted_at_ms   bigint,                       -- latest owner clear (resolution B9)
    marked_trusted_by_actor_id uuid,
    created_at_ms          bigint  NOT NULL,
    updated_at_ms          bigint  NOT NULL,
    PRIMARY KEY (workspace_id, volume_name),
    FOREIGN KEY (workspace_id, last_tainted_by_run_id) REFERENCES daromadar.runs (workspace_id, run_id)
        ON DELETE SET NULL (last_tainted_by_run_id),
    FOREIGN KEY (workspace_id, marked_trusted_by_actor_id) REFERENCES daromadar.actors (workspace_id, actor_id),
    CHECK ((taint = 0) = (tainted_at_ms IS NULL)),
    CHECK ((marked_trusted_at_ms IS NULL) = (marked_trusted_by_actor_id IS NULL))
);
CREATE INDEX sandbox_volumes_run ON daromadar.sandbox_volumes (last_tainted_by_run_id) WHERE last_tainted_by_run_id IS NOT NULL;
CREATE INDEX sandbox_volumes_marker ON daromadar.sandbox_volumes (marked_trusted_by_actor_id) WHERE marked_trusted_by_actor_id IS NOT NULL;

CREATE FUNCTION daromadar.sandbox_volumes_guard() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
DECLARE
    owner_clear boolean := NEW.taint = 0 AND NEW.tainted_at_ms IS NULL
        AND NEW.marked_trusted_at_ms IS NOT NULL
        AND NEW.marked_trusted_at_ms IS DISTINCT FROM OLD.marked_trusted_at_ms
        AND daromadar.is_owner_actor(NEW.workspace_id, NEW.marked_trusted_by_actor_id);
BEGIN
    IF (NEW.workspace_id, NEW.volume_name, NEW.created_at_ms) IS DISTINCT FROM (OLD.workspace_id, OLD.volume_name, OLD.created_at_ms) THEN
        RAISE EXCEPTION 'sandbox_volumes: identity is immutable' USING ERRCODE = 'check_violation';
    END IF;
    IF (NEW.marked_trusted_at_ms, NEW.marked_trusted_by_actor_id)
       IS DISTINCT FROM (OLD.marked_trusted_at_ms, OLD.marked_trusted_by_actor_id) AND NOT owner_clear THEN
        RAISE EXCEPTION 'sandbox_volumes: only an owner clear sets marked_trusted_*' USING ERRCODE = 'check_violation';
    END IF;
    IF (NEW.taint & OLD.taint) <> OLD.taint AND NOT owner_clear THEN
        RAISE EXCEPTION 'sandbox_volumes: taint only grows, except an owner clear to 0' USING ERRCODE = 'check_violation';
    END IF;
    IF OLD.tainted_at_ms IS NOT NULL AND NEW.tainted_at_ms IS DISTINCT FROM OLD.tainted_at_ms AND NOT owner_clear THEN
        RAISE EXCEPTION 'sandbox_volumes: tainted_at_ms is set once per tainting' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER sandbox_volumes_guard BEFORE UPDATE ON daromadar.sandbox_volumes
    FOR EACH ROW EXECUTE FUNCTION daromadar.sandbox_volumes_guard();
