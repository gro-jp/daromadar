REVOKE ALL ON SCHEMA daromadar FROM PUBLIC;
GRANT USAGE ON SCHEMA daromadar TO :app;
REVOKE ALL ON ALL TABLES IN SCHEMA daromadar FROM :app;
REVOKE ALL ON ALL SEQUENCES IN SCHEMA daromadar FROM :app;
GRANT USAGE ON ALL SEQUENCES IN SCHEMA daromadar TO :app;         -- identity column of telemetry_outbox
GRANT EXECUTE ON FUNCTION daromadar.db_now_ms() TO :app;

GRANT SELECT ON daromadar._migrations TO :app;

GRANT SELECT, INSERT, UPDATE, DELETE ON
    daromadar.console_credentials, daromadar.console_sessions, daromadar.provider_profiles,
    daromadar.provider_status, daromadar.runs, daromadar.turns, daromadar.messages, daromadar.artifacts,
    daromadar.tool_calls, daromadar.approvals, daromadar.budget_reservations, daromadar.notifications,
    daromadar.telemetry_outbox, daromadar.memory_lexical_docs, daromadar.memory_index_jobs,
    daromadar.sandbox_volumes
TO :app;

GRANT SELECT, INSERT, UPDATE ON daromadar.api_tokens, daromadar.skills, daromadar.schedules,
    daromadar.schedule_ticks, daromadar.memory_index_generations TO :app;
GRANT DELETE ON daromadar.schedule_ticks TO :app;                -- §11 GC of settled ticks

GRANT SELECT, INSERT ON daromadar.workspaces, daromadar.actors, daromadar.policy_versions,
    daromadar.grants, daromadar.audit_chains, daromadar.audit_events, daromadar.audit_payloads,
    daromadar.audit_checkpoints, daromadar.memory_notes TO :app;
GRANT UPDATE (display_name, time_zone, archived_at_ms)            ON daromadar.workspaces      TO :app;
GRANT UPDATE (display_name, disabled_at_ms)                       ON daromadar.actors          TO :app;
GRANT UPDATE (active, activated_at_ms, deactivated_at_ms, control_mac)   -- control_mac: remac_rows only (§6.10)
                                                                   ON daromadar.policy_versions TO :app;
GRANT UPDATE (uses_remaining, last_used_at_ms, consumed_by_call_id, revoked_at_ms, revoked_by_actor_id, revoke_reason,
              control_mac)                                         ON daromadar.grants          TO :app;
GRANT UPDATE (head_seq, head_hash, head_recorded_at_ms, last_checkpoint_no, last_checkpoint_seq, last_checkpoint_at_ms)
                                                                   ON daromadar.audit_chains    TO :app;
GRANT UPDATE (payload, purged_at_ms, purge_seq, purge_reason, purged_by_actor_id)
                                                                   ON daromadar.audit_payloads  TO :app;
GRANT UPDATE (public_key, key_id, signed_at_ms, signature, exported_at_ms)
                                                                   ON daromadar.audit_checkpoints TO :app;
GRANT UPDATE (status, status_changed_at_ms, status_changed_by_actor_id, tx_to_ms, title, body, tags, provenance,
              purged_at_ms, purge_audit_event_id)                 ON daromadar.memory_notes    TO :app;
