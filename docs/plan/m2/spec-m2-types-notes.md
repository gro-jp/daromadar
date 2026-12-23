# Notes for spec/m2-types (S32: write back types the specs leave open, before M2 closes)

- P01: spec 00 §15.7 auth_mac field structs: ApiTokenFields { token_id, workspace_id, actor_id, role: &str, kind: &str,
  token_hash: &[u8;32], scopes: &[String], created_at_ms, expires_at_ms: Option<i64> }; ConsoleSessionFields with
  session_id and reauth_at_ms: Option<i64>; ConsoleCredentialFields with phc: &str (field 6); domain constants. The
  16 MiB cap is not applied; a duplicated scope is kept (the row then stops verifying).
- P01: AuthenticatedTurn.trace is Option<TraceContext> (spec wins over PLAN-v2 §5's sheet).
- P02': spec 08 §11 M2 setup interface: init<F, E>(cfg: &LogConfig, file: F, stderr: Option<E>) ->
  Result<TelemetryGuard, OtelError> (F, E: for<'w> MakeWriter<'w> + Send + Sync + 'static); LogConfig { filter,
  file_format: LogFormat }; LogFormat { Json, Text }; subscriber(..); TelemetryGuard::shutdown(self, Duration) Ok at once;
  OtelError { Filter(String), AlreadyInitialized }. provider.aux_lockdown_violation is typed at M2 (canary caller);
  audit.verification_failed stays untyped until its first emitter (m4-telemetry), but is in EVENT_TYPES.
- P03: NormOrigin defined as a validated newtype accepting only an already normalised origin (spec 07 §4.4);
  version_digest lives in P03 (versions.rs), P19' reuses it. matches() implements all 9 rules of spec 07 §11.2.
  Spec 07 tests no package lists: E2, E5, E7, G2, T1, T2, P1 -> P12 / P19'.
- P03 note for P12 and P37': record_and_activate(builtin) returns active=false (and records control.mac_invalid
  {Missing}) when a NULL-MAC row holds the built-in hash with different cedar_text; boot must treat active=false as a
  failure (fail closed).
- P04': spec 13 §3's `MigrateError` has no config variant (the migrator takes no configuration at M2).
- P28': `McpHttpServer::start` takes `McpServerParts { ..., entropy }`; spec 16 §2.4 does not list the entropy source.
- P06b: `MemControlStore` also holds the control MAC key and the id generator; a certify refusal is
  `Backend{23514}`; a mem storage failure is `Backend{XX000}` (`MEM_STORAGE_SQLSTATE`); `Emit` constraint names follow
  the DDL text. None of these is in specs 12 or 13 yet.
- W3a (2026-12-23): the store conventions, policy hash record, op fact and the other write-backs the agents listed in
  w3a-agent-reports.md (summarised in HANDOFF.md §6.3).
