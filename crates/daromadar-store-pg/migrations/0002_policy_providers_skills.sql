-- §6.10 host-root rotation: true only inside remac_rows' transaction for this table (SET LOCAL
-- daromadar.remac_table = '<table>') and only when the update replaces an existing MAC and changes nothing else.
CREATE FUNCTION daromadar.remac_only(tbl text, old_row jsonb, new_row jsonb) RETURNS boolean
    LANGUAGE sql STABLE SET search_path = pg_catalog AS $$
    SELECT coalesce(current_setting('daromadar.remac_table', true) = tbl, false)
       AND old_row ->> 'control_mac' IS NOT NULL AND new_row ->> 'control_mac' IS NOT NULL
       AND (old_row - 'control_mac') = (new_row - 'control_mac')
$$;

CREATE TABLE daromadar.policy_versions (                -- installation-wide (spec 07 §9.1)
    policy_version_id  uuid    PRIMARY KEY,
    version_no         integer NOT NULL UNIQUE CHECK (version_no >= 1),
    policy_hash        bytea   NOT NULL UNIQUE CHECK (octet_length(policy_hash) = 32),   -- PolicyHash (spec 07 §8.4)
    source_toml        text    NOT NULL,
    cedar_files        jsonb   NOT NULL DEFAULT '[]' CHECK (jsonb_typeof(cedar_files) = 'array'),  -- [[name, text], …]
    cedar_text         text    NOT NULL,
    warnings           text[]  NOT NULL DEFAULT '{}',
    loaded_by_actor_id uuid    NOT NULL REFERENCES daromadar.actors (actor_id),
    created_at_ms      bigint  NOT NULL,
    active             boolean NOT NULL DEFAULT false,
    activated_at_ms    bigint,                         -- latest activation
    deactivated_at_ms  bigint,                         -- latest deactivation
    control_mac        bytea   CHECK (octet_length(control_mac) = 32),   -- §6.10; NULL only for the built-in bundle
    CHECK (NOT active OR activated_at_ms IS NOT NULL)
);
CREATE UNIQUE INDEX policy_versions_one_active ON daromadar.policy_versions ((true)) WHERE active;

CREATE FUNCTION daromadar.policy_versions_guard() RETURNS trigger
    LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF daromadar.remac_only(TG_TABLE_NAME, to_jsonb(OLD), to_jsonb(NEW)) THEN RETURN NEW; END IF;   -- §6.10
    IF (NEW.policy_version_id, NEW.version_no, NEW.policy_hash, NEW.source_toml, NEW.cedar_files, NEW.cedar_text,
        NEW.warnings, NEW.loaded_by_actor_id, NEW.created_at_ms, NEW.control_mac)
       IS DISTINCT FROM
       (OLD.policy_version_id, OLD.version_no, OLD.policy_hash, OLD.source_toml, OLD.cedar_files, OLD.cedar_text,
        OLD.warnings, OLD.loaded_by_actor_id, OLD.created_at_ms, OLD.control_mac) THEN
        RAISE EXCEPTION 'policy_versions: content is immutable' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER policy_versions_guard BEFORE UPDATE ON daromadar.policy_versions
    FOR EACH ROW EXECUTE FUNCTION daromadar.policy_versions_guard();

CREATE TABLE daromadar.provider_profiles (              -- one row per vendor per installation (spec 05 §4.10)
    provider_id             text    PRIMARY KEY CHECK (provider_id ~ '^(claude|codex|agy|api:[a-z0-9][a-z0-9_-]{0,62})$'),
    kind                    text    NOT NULL CHECK (kind IN ('claude_cli','codex_cli','agy_cli',
                                      'anthropic_messages','openai_chat')),          -- spec 05 ProviderKind
    auth_mode               text    NOT NULL CHECK (auth_mode IN ('subscription','oauth_token','api_key','none')),
    binary_path             text    CHECK (length(binary_path) BETWEEN 1 AND 4096),   -- resolved absolute path (spec 05 §4.3); NULL for API kinds
    profile_dir             text,                    -- <data>/providers/<name>/ for CLI providers
    credential_handle       text    CHECK (credential_handle ~ '^vault://[a-z0-9][a-z0-9_-]{0,62}/[a-z0-9][a-z0-9_.-]{0,126}$'),
    config_snapshot         jsonb   NOT NULL,         -- routing.toml section applied at boot; display/audit only
    config_digest           bytea   NOT NULL CHECK (octet_length(config_digest) = 32),
    cli_version             text    CHECK (length(cli_version) <= 64),          -- observed version of binary_path
    binary_sha256           bytea   CHECK (octet_length(binary_sha256) = 32),   -- observed SHA-256 of binary_path
    certified_version       text    CHECK (length(certified_version) <= 64),
    certified_binary_sha256 bytea   CHECK (octet_length(certified_binary_sha256) = 32),
    certified_at_ms         bigint,
    init_baseline           jsonb,                    -- certified init snapshot (claude/agy) or feature list plus per-model catalog record `models[]` (codex, spec 05 §6.5)
    login_status            text    NOT NULL CHECK (login_status IN ('logged_in','logged_out','keyring_locked','api_key','unknown')),
    login_detail            jsonb   NOT NULL DEFAULT '{}' CHECK (jsonb_typeof(login_detail) = 'object'),  -- method, expires_at_ms; never credentials
    terms_ack_at_ms         bigint,
    terms_digest            bytea   CHECK (octet_length(terms_digest) = 32),    -- SHA-256 of the quote set accepted
    terms_quote_set_version integer CHECK (terms_quote_set_version >= 1),       -- spec 05 §14.4 / §15 quote_set_version
    context_window_tokens   bigint  CHECK (context_window_tokens > 0),          -- spec 12 §11.4
    last_selftest_at_ms     bigint,
    last_selftest_ok        boolean,
    last_selftest_report    jsonb,                    -- spec 05 SelfTestReport (version, binary_sha256, differences[], …)
    last_failed_canary_report jsonb,                  -- SelfTestReport of the last failed canary (spec 05 §4.10)
    updated_at_ms           bigint  NOT NULL,
    CHECK ((provider_id LIKE 'api:%') = (kind IN ('anthropic_messages','openai_chat'))),
    CHECK (provider_id LIKE 'api:%' OR kind = provider_id || '_cli'),
    CHECK ((kind IN ('claude_cli','codex_cli','agy_cli')) = (profile_dir IS NOT NULL)),
    CHECK (kind IN ('claude_cli','codex_cli','agy_cli') OR binary_path IS NULL),
    CHECK (auth_mode NOT IN ('api_key','oauth_token') OR credential_handle IS NOT NULL
           OR (auth_mode = 'api_key' AND kind IN ('claude_cli','codex_cli'))),   -- vendor login stores the key (spec 05 §4.10)
    CHECK (NOT (auth_mode = 'api_key' AND kind IN ('claude_cli','codex_cli')) OR credential_handle IS NULL),
    CHECK (auth_mode <> 'oauth_token' OR kind = 'claude_cli'),
    CHECK (auth_mode <> 'subscription' OR kind IN ('claude_cli','codex_cli','agy_cli')),
    CHECK (auth_mode <> 'none' OR kind IN ('anthropic_messages','openai_chat')),
    CHECK ((certified_version IS NULL) = (certified_binary_sha256 IS NULL)),
    CHECK ((certified_version IS NULL) = (certified_at_ms IS NULL)),
    CHECK ((terms_ack_at_ms IS NULL) = (terms_digest IS NULL)),
    CHECK ((terms_ack_at_ms IS NULL) = (terms_quote_set_version IS NULL)),
    CHECK ((last_selftest_at_ms IS NULL) = (last_selftest_ok IS NULL)),
    CHECK (last_failed_canary_report IS NULL OR last_selftest_at_ms IS NOT NULL)
);

CREATE TABLE daromadar.provider_status (                -- one row per (provider, quota window) (spec 05 §10.1)
    provider_id          text    NOT NULL REFERENCES daromadar.provider_profiles (provider_id),
    quota_window         text    NOT NULL CHECK (quota_window ~ '^(five_hour|seven_day|seven_day_model:[A-Za-z0-9._-]{1,64}|overage|api|unknown|provider)$'),
    state                text    NOT NULL CHECK (state IN ('available','warning','exhausted','backoff','auth_required','uncertified','disabled')),
    utilization          double precision CHECK (utilization IS NULL OR (utilization >= 0 AND utilization <= 1)),
    resets_at_ms         bigint,
    backoff_until_ms     bigint,
    consecutive_failures integer NOT NULL DEFAULT 0 CHECK (consecutive_failures >= 0),
    cooldown_step        integer NOT NULL DEFAULT 0 CHECK (cooldown_step >= 0),
    source               text    CHECK (source IN ('rate_limit_event','error_text','usage_command','http_headers','cooldown_default')),  -- spec 05 RlSource; NULL for provider-wide rows
    last_error_class     text    CHECK (last_error_class ~ '^[a-z][a-z0-9_]{0,63}$'),
    observed_at_ms       bigint  NOT NULL,
    detail               jsonb,                       -- scrubbed vendor fields; never credentials
    PRIMARY KEY (provider_id, quota_window),
    CHECK (state <> 'exhausted' OR resets_at_ms IS NOT NULL),
    CHECK (state <> 'backoff' OR backoff_until_ms IS NOT NULL)
);

CREATE TABLE daromadar.skills (
    skill_id             uuid    PRIMARY KEY,
    workspace_id         uuid    NOT NULL REFERENCES daromadar.workspaces (workspace_id),
    name                 text    NOT NULL CHECK (name ~ '^[a-z0-9][a-z0-9-]{0,62}$'),
    version              text    NOT NULL CHECK (version ~ '^\d{1,9}\.\d{1,9}\.\d{1,9}$'),
    content_digest       bytea   NOT NULL CHECK (octet_length(content_digest) = 32),   -- SkillDigest (spec 12 §14)
    manifest             jsonb   NOT NULL CHECK (jsonb_typeof(manifest) = 'object'),   -- parsed front matter
    body                 text    NOT NULL,                                             -- pinned instructions
    source               text    NOT NULL CHECK (source IN ('builtin','user_dir','imported')),
    path                 text    NOT NULL CHECK (length(path) BETWEEN 1 AND 1024),
    declared_domains     text[]  NOT NULL DEFAULT '{}',
    allowed_tools        text[],                                                       -- NULL = no narrowing
    trust                text    NOT NULL CHECK (trust IN ('owner','untrusted')),
    enabled              boolean NOT NULL DEFAULT false,
    approved_by_actor_id uuid,
    approved_at_ms       bigint,
    installed_at_ms      bigint  NOT NULL,
    removed_at_ms        bigint,
    control_mac          bytea   CHECK (octet_length(control_mac) = 32),   -- §6.10 (approval, enablement, trust)
    UNIQUE (workspace_id, name, version),
    UNIQUE (workspace_id, content_digest),
    UNIQUE (workspace_id, skill_id),
    FOREIGN KEY (workspace_id, approved_by_actor_id) REFERENCES daromadar.actors (workspace_id, actor_id),
    CHECK ((approved_at_ms IS NULL) = (approved_by_actor_id IS NULL)),
    CHECK (NOT enabled OR (approved_at_ms IS NOT NULL AND removed_at_ms IS NULL)),
    CHECK (approved_at_ms IS NULL OR control_mac IS NOT NULL)
);

CREATE FUNCTION daromadar.skills_guard() RETURNS trigger LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF (NEW.workspace_id, NEW.name, NEW.version, NEW.content_digest, NEW.manifest, NEW.body)
       IS DISTINCT FROM (OLD.workspace_id, OLD.name, OLD.version, OLD.content_digest, OLD.manifest, OLD.body) THEN
        RAISE EXCEPTION 'skills: a version is immutable' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END $$;
CREATE TRIGGER skills_guard BEFORE UPDATE ON daromadar.skills FOR EACH ROW EXECUTE FUNCTION daromadar.skills_guard();
