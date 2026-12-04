CREATE FUNCTION daromadar.db_now_ms() RETURNS bigint
    LANGUAGE sql VOLATILE SET search_path = pg_catalog
    AS $$ SELECT (extract(epoch FROM clock_timestamp()) * 1000)::bigint $$;

CREATE TABLE daromadar.workspaces (
    workspace_id   uuid   PRIMARY KEY,
    slug           text   NOT NULL UNIQUE CHECK (slug ~ '^[a-z0-9][a-z0-9-]{0,62}$'),
    display_name   text   NOT NULL CHECK (length(display_name) BETWEEN 1 AND 200),
    time_zone      text   NOT NULL CHECK (length(time_zone) BETWEEN 1 AND 64),   -- IANA name, validated with jiff
    created_at_ms  bigint NOT NULL,
    archived_at_ms bigint
);

CREATE TABLE daromadar.actors (
    actor_id       uuid   PRIMARY KEY,
    workspace_id   uuid   NOT NULL REFERENCES daromadar.workspaces (workspace_id),
    kind           text   NOT NULL CHECK (kind IN ('human','daemon')),
    role           text   NOT NULL CHECK (role IN ('owner','admin','operator','viewer','daemon')),
    handle         text   NOT NULL CHECK (handle ~ '^[a-z0-9][a-z0-9._-]{0,62}$'),   -- 'owner', 'daemon' in v1
    display_name   text   NOT NULL CHECK (length(display_name) BETWEEN 1 AND 200),
    created_at_ms  bigint NOT NULL,
    disabled_at_ms bigint,
    UNIQUE (workspace_id, actor_id),
    UNIQUE (workspace_id, handle),
    CHECK ((kind = 'daemon') = (role = 'daemon'))
);
CREATE UNIQUE INDEX actors_one_owner  ON daromadar.actors (workspace_id) WHERE role = 'owner';
CREATE UNIQUE INDEX actors_one_daemon ON daromadar.actors (workspace_id) WHERE kind = 'daemon';

CREATE TABLE daromadar.console_credentials (
    credential_id   uuid    PRIMARY KEY,
    workspace_id    uuid    NOT NULL,
    actor_id        uuid    NOT NULL,
    kind            text    NOT NULL CHECK (kind IN ('password')),
    login_name      text    NOT NULL CHECK (login_name ~ '^[a-z0-9][a-z0-9._-]{0,62}$'),
    phc             text    NOT NULL CHECK (phc LIKE '$argon2id$%'),   -- spec 09 "password_phc" is this column
    created_at_ms   bigint  NOT NULL,
    updated_at_ms   bigint  NOT NULL,
    failed_attempts integer NOT NULL DEFAULT 0 CHECK (failed_attempts >= 0),
    locked_until_ms bigint,
    auth_mac        bytea   NOT NULL CHECK (octet_length(auth_mac) = 32),   -- §6.11, K_auth (spec 14 INV-22)
    FOREIGN KEY (workspace_id, actor_id) REFERENCES daromadar.actors (workspace_id, actor_id),
    UNIQUE (actor_id, kind),
    UNIQUE (workspace_id, login_name)
);

CREATE TABLE daromadar.console_sessions (
    session_id         uuid   PRIMARY KEY,
    workspace_id       uuid   NOT NULL,
    actor_id           uuid   NOT NULL,
    token_hash         bytea  NOT NULL UNIQUE CHECK (octet_length(token_hash) = 32),  -- SHA-256 of cookie value
    created_at_ms      bigint NOT NULL,
    last_seen_at_ms    bigint NOT NULL,
    idle_expires_at_ms bigint NOT NULL,
    expires_at_ms      bigint NOT NULL,   -- absolute lifetime (spec 09 "absolute_expires_at_ms" is this column)
    reauth_at_ms       bigint,            -- last password re-entry (spec 09 §3.6)
    revoked_at_ms      bigint,
    user_agent         text   CHECK (length(user_agent) <= 512),
    auth_mac           bytea  NOT NULL CHECK (octet_length(auth_mac) = 32),   -- §6.11; rewritten with reauth_at_ms
    FOREIGN KEY (workspace_id, actor_id) REFERENCES daromadar.actors (workspace_id, actor_id),
    CHECK (expires_at_ms > created_at_ms AND idle_expires_at_ms <= expires_at_ms)
);
CREATE INDEX console_sessions_actor ON daromadar.console_sessions (workspace_id, actor_id) WHERE revoked_at_ms IS NULL;
CREATE INDEX console_sessions_gc    ON daromadar.console_sessions (expires_at_ms);

CREATE TABLE daromadar.api_tokens (
    token_id        uuid   PRIMARY KEY,
    workspace_id    uuid   NOT NULL,
    actor_id        uuid   NOT NULL,
    kind            text   NOT NULL CHECK (kind IN ('local_cli','device')),   -- 'device' reserved (spec 09 §3.8)
    name            text   NOT NULL CHECK (length(name) BETWEEN 1 AND 100),
    token_hash      bytea  NOT NULL UNIQUE CHECK (octet_length(token_hash) = 32),
    display_prefix  text   NOT NULL CHECK (display_prefix ~ '^[A-Za-z0-9_-]{4,12}$'),
    scopes          text[] NOT NULL CHECK (cardinality(scopes) >= 1),   -- scope names owned by spec 09
    created_at_ms   bigint NOT NULL,
    last_used_at_ms bigint,
    expires_at_ms   bigint,
    revoked_at_ms   bigint,
    auth_mac        bytea  NOT NULL CHECK (octet_length(auth_mac) = 32),   -- §6.11, K_auth (spec 14 INV-22)
    FOREIGN KEY (workspace_id, actor_id) REFERENCES daromadar.actors (workspace_id, actor_id),
    CHECK (kind <> 'device' OR expires_at_ms IS NOT NULL)
);
CREATE UNIQUE INDEX api_tokens_one_local_cli ON daromadar.api_tokens (workspace_id)
    WHERE kind = 'local_cli' AND revoked_at_ms IS NULL;
