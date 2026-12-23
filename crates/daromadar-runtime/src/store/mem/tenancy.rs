//! Spec 13's `TenancyStore` methods on [`MemControlStore`] (spec 13 §6.1, §6.11, §12, §13): workspaces, actors,
//! console credentials, console sessions and API tokens.
//!
//! Each method has its trait's signature and runs as an inherent method until the `impl TenancyStore for
//! MemControlStore` block lands (the table in [`super::control`]). Every write runs in [`MemControlStore::transact`],
//! so its rows, its `Emit` and the audit append commit together or not at all.
//!
//! Rules, as PostgreSQL applies them to the spec 13 §6.1 DDL:
//! - a new row is checked by its `CHECK`s in constraint-name order, then by its unique keys (`AlreadyExists` with the
//!   table name), then by its foreign keys (`Constraint` with the name of `testdata/schema.snapshot`);
//! - the store never verifies an `auth_mac`: it stores the caller's MAC verbatim and returns it with the actor's
//!   joined `role` (spec 13 §6.11), and the daemon's `AuthStore` verifies (spec 14 INV-22);
//! - token and session lookups go by SHA-256 hash only; no bearer, cookie or password is ever an input (SEC-CRD-04);
//! - `bootstrap_workspace` creates the workspace's audit chain inside its transaction, `audit.chain_created` as
//!   seq 1 with the daemon actor in its header, and appends its `Emit.audit` after it. Its notifications and outbox
//!   rows are checked against the tables as they were before the call, so a row that names the new workspace or its
//!   actors is refused by its foreign key; M2's `init` passes neither (spec 10 §6 step 6, spec 12 §17.2).
//!
//! A revocation of a revoked session or token is a replay: nothing is written and its `Emit` is not applied.

use daromadar_types::{ActorId, ApiTokenId, CredentialId, EpochMs, SessionId, WorkspaceId};

use super::control::{Planned, append_audit, map_audit_error};
use super::{MemControlStore, MemState};
use crate::store::conventions::{DAEMON_DISPLAY_NAME, DAEMON_HANDLE, OWNER_HANDLE};
use crate::store::{
    ActorKind, ActorRecord, ActorRole, ApiTokenKind, ApiTokenRecord, BootstrapWorkspace,
    CredentialKind, CredentialRecord, Emit, LoginAttempt, NewApiToken, NewSession, SessionRecord,
    Sha256, StoreError, StoreResult, WorkspaceBundle, WorkspaceRecord,
};

/// The prefix spec 13's `console_credentials_phc_check` requires (`phc LIKE '$argon2id$%'`).
const PHC_PREFIX: &str = "$argon2id$";

/// `NotFound` for `entity`.
pub(super) fn not_found(entity: &'static str) -> StoreError {
    StoreError::NotFound { entity }
}

/// `Constraint` with the constraint, trigger or input-rule name.
pub(super) fn constraint(name: &str) -> StoreError {
    StoreError::Constraint {
        name: name.to_owned(),
    }
}

/// The first refused rule of `rules`, which list a row's `CHECK`s in the order PostgreSQL runs them (by constraint
/// name), as `Constraint`.
pub(super) fn check(rules: &[(bool, &str)]) -> StoreResult<()> {
    match rules.iter().find(|(ok, _)| !ok) {
        Some((_, name)) => Err(constraint(name)),
        None => Ok(()),
    }
}

/// `length(s) BETWEEN min AND max`, in characters as PostgreSQL's `length` counts them.
pub(super) fn chars_in(s: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&s.chars().count())
}

/// An anchored ASCII pattern `^first rest{min_rest,max_rest}$`, the shape of every regex `CHECK` this store tests.
pub(super) fn pattern(
    s: &str,
    first: fn(u8) -> bool,
    rest: fn(u8) -> bool,
    min_rest: usize,
    max_rest: usize,
) -> bool {
    match s.as_bytes().split_first() {
        Some((head, tail)) => {
            first(*head)
                && (min_rest..=max_rest).contains(&tail.len())
                && tail.iter().all(|b| rest(*b))
        }
        None => false,
    }
}

fn lower_digit(b: u8) -> bool {
    b.is_ascii_lowercase() || b.is_ascii_digit()
}

/// `^[a-z0-9][a-z0-9-]{0,62}$` (`workspaces_slug_check`).
fn slug_ok(s: &str) -> bool {
    pattern(s, lower_digit, |b| lower_digit(b) || b == b'-', 0, 62)
}

/// `^[a-z0-9][a-z0-9._-]{0,62}$` (`console_credentials_login_name_check`, and `actors_handle_check`).
fn login_ok(s: &str) -> bool {
    pattern(
        s,
        lower_digit,
        |b| lower_digit(b) || matches!(b, b'.' | b'_' | b'-'),
        0,
        62,
    )
}

/// `^[A-Za-z0-9_-]{4,12}$` (`api_tokens_display_prefix_check`).
fn display_prefix_ok(s: &str) -> bool {
    let class = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-');
    pattern(s, class, class, 3, 11)
}

/// The actor's current `role`, as the lookups' join with `actors` returns it (spec 13 §6.11).
fn actor_role(st: &MemState, actor: ActorId, stored: ActorRole) -> ActorRole {
    st.actors.get(&actor).map_or(stored, |a| a.role)
}

/// The actor `actor` if it belongs to `ws` (the composite foreign keys of spec 13 §2).
fn ws_actor(st: &MemState, ws: WorkspaceId, actor: ActorId) -> Option<&ActorRecord> {
    st.actors.get(&actor).filter(|a| a.workspace_id == ws)
}

#[allow(
    dead_code,
    reason = "inherent `TenancyStore` methods; the trait impl that calls them lands with P13' (module docs)"
)]
impl MemControlStore {
    /// `TenancyStore::bootstrap_workspace`: the workspace, its owner and daemon actors, the owner's console
    /// credential when the input has one (its `auth_mac` verbatim), and the workspace's audit chain with
    /// `audit.chain_created` as seq 1, then `emit.audit`. A taken slug or id → `AlreadyExists`, nothing written.
    pub(crate) async fn bootstrap_workspace(
        &self,
        req: BootstrapWorkspace,
        emit: Emit,
    ) -> StoreResult<WorkspaceBundle> {
        let Emit {
            audit,
            outbox,
            notifications,
        } = emit;
        self.transact(req.workspace_id, move |st| {
            let bundle = bootstrap_rows(st, &req)?;
            let rows = bundle.clone();
            let daemon = req.daemon_actor_id;
            let row_emit = Emit {
                audit: Vec::new(),
                outbox,
                notifications,
            };
            let planned = Planned::write(bundle, row_emit, move |st: &mut MemState| {
                st.workspaces
                    .insert(rows.workspace.workspace_id, rows.workspace);
                st.actors.insert(rows.owner.actor_id, rows.owner);
                st.actors.insert(rows.daemon.actor_id, rows.daemon);
                if let Some(c) = rows.credential {
                    st.credentials.insert(c.credential_id, c);
                }
            });
            // The chain is created with the workspace (spec 08 §6.1 rule 5), so the Emit is appended after it.
            Ok(planned.last_step(move |tx, ws| {
                tx.set_daemon_actor(ws, daemon);
                tx.ensure_chain(ws).map_err(map_audit_error)?;
                append_audit(tx, ws, audit)
            }))
        })
    }

    /// `TenancyStore::workspace`.
    pub(crate) async fn workspace(&self, id: WorkspaceId) -> StoreResult<WorkspaceRecord> {
        self.state()
            .workspaces
            .get(&id)
            .cloned()
            .ok_or_else(|| not_found("workspace"))
    }

    /// `TenancyStore::workspace_by_slug`.
    pub(crate) async fn workspace_by_slug(&self, slug: &str) -> StoreResult<WorkspaceRecord> {
        self.state()
            .workspaces
            .values()
            .find(|w| w.slug == slug)
            .cloned()
            .ok_or_else(|| not_found("workspace"))
    }

    /// `TenancyStore::actor`: only an actor of `ws`.
    pub(crate) async fn actor(&self, ws: WorkspaceId, id: ActorId) -> StoreResult<ActorRecord> {
        ws_actor(&self.state(), ws, id)
            .cloned()
            .ok_or_else(|| not_found("actor"))
    }

    /// `TenancyStore::owner_actor`: the actor of `ws` with role `owner` (`actors_one_owner`).
    pub(crate) async fn owner_actor(&self, ws: WorkspaceId) -> StoreResult<ActorRecord> {
        self.state()
            .actors
            .values()
            .find(|a| a.workspace_id == ws && a.role == ActorRole::Owner)
            .cloned()
            .ok_or_else(|| not_found("actor"))
    }

    /// `TenancyStore::daemon_actor`: the actor of `ws` of kind `daemon` (`actors_one_daemon`).
    pub(crate) async fn daemon_actor(&self, ws: WorkspaceId) -> StoreResult<ActorRecord> {
        self.state()
            .actors
            .values()
            .find(|a| a.workspace_id == ws && a.kind == ActorKind::Daemon)
            .cloned()
            .ok_or_else(|| not_found("actor"))
    }

    /// `TenancyStore::credential_by_login`: the row with its stored `auth_mac` and the actor's joined `role`.
    pub(crate) async fn credential_by_login(
        &self,
        ws: WorkspaceId,
        login: &str,
    ) -> StoreResult<Option<CredentialRecord>> {
        let st = self.state();
        Ok(st
            .credentials
            .values()
            .find(|c| c.workspace_id == ws && c.login_name == login)
            .map(|c| CredentialRecord {
                role: actor_role(&st, c.actor_id, c.role),
                ..c.clone()
            }))
    }

    /// `TenancyStore::record_login_attempt`: `failed_attempts` and `locked_until_ms` (not MAC'd).
    pub(crate) async fn record_login_attempt(
        &self,
        id: CredentialId,
        a: LoginAttempt,
        emit: Emit,
    ) -> StoreResult<()> {
        let ws = self.credential_ws(id)?;
        self.transact(ws, move |_| {
            Ok(Planned::write((), emit, move |st: &mut MemState| {
                if let Some(c) = st.credentials.get_mut(&id) {
                    c.failed_attempts = a.failed_attempts;
                    c.locked_until_ms = a.locked_until_ms;
                }
            }))
        })
    }

    /// `TenancyStore::update_password`: `phc`, `updated_at_ms = now` and the caller's `auth_mac`, one update.
    pub(crate) async fn update_password(
        &self,
        id: CredentialId,
        phc: String,
        auth_mac: Sha256,
        now: EpochMs,
        emit: Emit,
    ) -> StoreResult<()> {
        let ws = self.credential_ws(id)?;
        self.transact(ws, move |_| {
            check(&[(phc.starts_with(PHC_PREFIX), "console_credentials_phc_check")])?;
            Ok(Planned::write((), emit, move |st: &mut MemState| {
                if let Some(c) = st.credentials.get_mut(&id) {
                    c.phc = phc;
                    c.updated_at_ms = now;
                    c.auth_mac = auth_mac;
                }
            }))
        })
    }

    /// `TenancyStore::create_session`: `NewSession.auth_mac` stored verbatim; `last_seen_at_ms` starts at
    /// `created_at_ms`.
    pub(crate) async fn create_session(
        &self,
        s: NewSession,
        emit: Emit,
    ) -> StoreResult<SessionRecord> {
        self.transact(s.workspace_id, move |st| {
            check(&[
                (
                    s.expires_at_ms > s.created_at_ms && s.idle_expires_at_ms <= s.expires_at_ms,
                    "console_sessions_check",
                ),
                (
                    s.user_agent.as_deref().is_none_or(|u| chars_in(u, 0, 512)),
                    "console_sessions_user_agent_check",
                ),
            ])?;
            let taken = st.sessions.contains_key(&s.session_id)
                || st.sessions.values().any(|o| o.token_hash == s.token_hash);
            if taken {
                return Err(StoreError::AlreadyExists {
                    entity: "console_sessions",
                });
            }
            let actor = ws_actor(st, s.workspace_id, s.actor_id)
                .ok_or_else(|| constraint("console_sessions_workspace_id_actor_id_fkey"))?;
            let row = SessionRecord {
                session_id: s.session_id,
                workspace_id: s.workspace_id,
                actor_id: s.actor_id,
                token_hash: s.token_hash,
                created_at_ms: s.created_at_ms,
                last_seen_at_ms: s.created_at_ms,
                idle_expires_at_ms: s.idle_expires_at_ms,
                expires_at_ms: s.expires_at_ms,
                reauth_at_ms: None,
                revoked_at_ms: None,
                user_agent: s.user_agent,
                auth_mac: s.auth_mac,
                role: actor.role,
            };
            let stored = row.clone();
            Ok(Planned::write(row, emit, move |st: &mut MemState| {
                st.sessions.insert(stored.session_id, stored);
            }))
        })
    }

    /// `TenancyStore::session_by_token_hash`: not revoked, `expires_at_ms > now` and `idle_expires_at_ms > now`;
    /// with the stored `auth_mac` and the actor's joined `role`.
    pub(crate) async fn session_by_token_hash(
        &self,
        h: &Sha256,
        now: EpochMs,
    ) -> StoreResult<Option<SessionRecord>> {
        let st = self.state();
        Ok(st
            .sessions
            .values()
            .find(|s| {
                s.token_hash == *h
                    && s.revoked_at_ms.is_none()
                    && s.expires_at_ms > now
                    && s.idle_expires_at_ms > now
            })
            .map(|s| SessionRecord {
                role: actor_role(&st, s.actor_id, s.role),
                ..s.clone()
            }))
    }

    /// `TenancyStore::touch_session`: `last_seen_at_ms = now` and the new idle expiry (not MAC'd), which may not pass
    /// the absolute expiry (`console_sessions_check`).
    pub(crate) async fn touch_session(
        &self,
        id: SessionId,
        now: EpochMs,
        idle_expires_at: EpochMs,
    ) -> StoreResult<()> {
        let ws = self.session_ws(id)?;
        self.transact(ws, move |st| {
            let s = st.sessions.get(&id).ok_or_else(|| not_found("session"))?;
            check(&[(idle_expires_at <= s.expires_at_ms, "console_sessions_check")])?;
            Ok(Planned::write(
                (),
                Emit::none(),
                move |st: &mut MemState| {
                    if let Some(s) = st.sessions.get_mut(&id) {
                        s.last_seen_at_ms = now;
                        s.idle_expires_at_ms = idle_expires_at;
                    }
                },
            ))
        })
    }

    /// `TenancyStore::mark_session_reauth`: `reauth_at_ms = now` and the caller's new `auth_mac`, one update.
    pub(crate) async fn mark_session_reauth(
        &self,
        id: SessionId,
        now: EpochMs,
        auth_mac: Sha256,
        emit: Emit,
    ) -> StoreResult<()> {
        let ws = self.session_ws(id)?;
        self.transact(ws, move |_| {
            Ok(Planned::write((), emit, move |st: &mut MemState| {
                if let Some(s) = st.sessions.get_mut(&id) {
                    s.reauth_at_ms = Some(now);
                    s.auth_mac = auth_mac;
                }
            }))
        })
    }

    /// `TenancyStore::revoke_session`: `revoked_at_ms = now`; an already revoked session is a replay.
    pub(crate) async fn revoke_session(
        &self,
        id: SessionId,
        now: EpochMs,
        emit: Emit,
    ) -> StoreResult<()> {
        let ws = self.session_ws(id)?;
        self.transact(ws, move |st| {
            let s = st.sessions.get(&id).ok_or_else(|| not_found("session"))?;
            if s.revoked_at_ms.is_some() {
                return Ok(Planned::nothing(()));
            }
            Ok(Planned::write((), emit, move |st: &mut MemState| {
                if let Some(s) = st.sessions.get_mut(&id) {
                    s.revoked_at_ms = Some(now);
                }
            }))
        })
    }

    /// `TenancyStore::create_api_token`: `NewApiToken.auth_mac` stored verbatim; at most one live `local_cli` token
    /// per workspace (`api_tokens_one_local_cli` → `AlreadyExists`).
    pub(crate) async fn create_api_token(
        &self,
        t: NewApiToken,
        emit: Emit,
    ) -> StoreResult<ApiTokenRecord> {
        self.transact(t.workspace_id, move |st| {
            check(&[
                (
                    t.kind != ApiTokenKind::Device || t.expires_at_ms.is_some(),
                    "api_tokens_check",
                ),
                (
                    display_prefix_ok(&t.display_prefix),
                    "api_tokens_display_prefix_check",
                ),
                (chars_in(&t.name, 1, 100), "api_tokens_name_check"),
                (!t.scopes.is_empty(), "api_tokens_scopes_check"),
            ])?;
            let live_local = |o: &ApiTokenRecord| {
                o.workspace_id == t.workspace_id
                    && o.kind == ApiTokenKind::LocalCli
                    && o.revoked_at_ms.is_none()
            };
            let taken = st.api_tokens.contains_key(&t.token_id)
                || st.api_tokens.values().any(|o| {
                    o.token_hash == t.token_hash
                        || (t.kind == ApiTokenKind::LocalCli && live_local(o))
                });
            if taken {
                return Err(StoreError::AlreadyExists {
                    entity: "api_tokens",
                });
            }
            let actor = ws_actor(st, t.workspace_id, t.actor_id)
                .ok_or_else(|| constraint("api_tokens_workspace_id_actor_id_fkey"))?;
            let row = ApiTokenRecord {
                token_id: t.token_id,
                workspace_id: t.workspace_id,
                actor_id: t.actor_id,
                kind: t.kind,
                name: t.name,
                token_hash: t.token_hash,
                display_prefix: t.display_prefix,
                scopes: t.scopes,
                created_at_ms: t.created_at_ms,
                last_used_at_ms: None,
                expires_at_ms: t.expires_at_ms,
                revoked_at_ms: None,
                auth_mac: t.auth_mac,
                role: actor.role,
            };
            let stored = row.clone();
            Ok(Planned::write(row, emit, move |st: &mut MemState| {
                st.api_tokens.insert(stored.token_id, stored);
            }))
        })
    }

    /// `TenancyStore::api_token_by_hash`: not revoked and not expired; with the stored `auth_mac` and the actor's
    /// joined `role`.
    pub(crate) async fn api_token_by_hash(
        &self,
        h: &Sha256,
        now: EpochMs,
    ) -> StoreResult<Option<ApiTokenRecord>> {
        let st = self.state();
        Ok(st
            .api_tokens
            .values()
            .find(|t| {
                t.token_hash == *h
                    && t.revoked_at_ms.is_none()
                    && t.expires_at_ms.is_none_or(|e| e > now)
            })
            .map(|t| ApiTokenRecord {
                role: actor_role(&st, t.actor_id, t.role),
                ..t.clone()
            }))
    }

    /// `TenancyStore::touch_api_token`: `last_used_at_ms = now` (not MAC'd); an unknown or revoked token writes
    /// nothing and returns `Ok(())`.
    pub(crate) async fn touch_api_token(&self, id: ApiTokenId, now: EpochMs) -> StoreResult<()> {
        let Some(ws) = self.state().api_tokens.get(&id).map(|t| t.workspace_id) else {
            return Ok(());
        };
        self.transact(ws, move |st| {
            if st
                .api_tokens
                .get(&id)
                .is_none_or(|t| t.revoked_at_ms.is_some())
            {
                return Ok(Planned::nothing(()));
            }
            Ok(Planned::write(
                (),
                Emit::none(),
                move |st: &mut MemState| {
                    if let Some(t) = st.api_tokens.get_mut(&id) {
                        t.last_used_at_ms = Some(now);
                    }
                },
            ))
        })
    }

    /// `TenancyStore::revoke_api_token`: only a token of `ws`; an already revoked token is a replay.
    pub(crate) async fn revoke_api_token(
        &self,
        ws: WorkspaceId,
        id: ApiTokenId,
        now: EpochMs,
        emit: Emit,
    ) -> StoreResult<()> {
        self.transact(ws, move |st| {
            let t = st
                .api_tokens
                .get(&id)
                .filter(|t| t.workspace_id == ws)
                .ok_or_else(|| not_found("api_token"))?;
            if t.revoked_at_ms.is_some() {
                return Ok(Planned::nothing(()));
            }
            Ok(Planned::write((), emit, move |st: &mut MemState| {
                if let Some(t) = st.api_tokens.get_mut(&id) {
                    t.revoked_at_ms = Some(now);
                }
            }))
        })
    }

    /// `TenancyStore::list_api_tokens`: every token of `ws`, revoked ones included, by `(created_at_ms, token_id)`.
    pub(crate) async fn list_api_tokens(
        &self,
        ws: WorkspaceId,
    ) -> StoreResult<Vec<ApiTokenRecord>> {
        let st = self.state();
        let mut rows: Vec<ApiTokenRecord> = st
            .api_tokens
            .values()
            .filter(|t| t.workspace_id == ws)
            .map(|t| ApiTokenRecord {
                role: actor_role(&st, t.actor_id, t.role),
                ..t.clone()
            })
            .collect();
        rows.sort_by_key(|t| (t.created_at_ms, t.token_id.as_uuid()));
        Ok(rows)
    }

    /// The workspace of a credential (immutable), for the transaction's audit chain.
    fn credential_ws(&self, id: CredentialId) -> StoreResult<WorkspaceId> {
        self.state()
            .credentials
            .get(&id)
            .map(|c| c.workspace_id)
            .ok_or_else(|| not_found("credential"))
    }

    /// The workspace of a session (immutable), for the transaction's audit chain.
    fn session_ws(&self, id: SessionId) -> StoreResult<WorkspaceId> {
        self.state()
            .sessions
            .get(&id)
            .map(|s| s.workspace_id)
            .ok_or_else(|| not_found("session"))
    }
}

/// The rows `bootstrap_workspace` inserts, checked in PostgreSQL's order: the workspace's `CHECK`s and unique keys,
/// then each actor's, then the credential's. The foreign keys all point at rows of the same transaction.
fn bootstrap_rows(st: &MemState, req: &BootstrapWorkspace) -> StoreResult<WorkspaceBundle> {
    let ws = req.workspace_id;
    check(&[
        (
            chars_in(&req.display_name, 1, 200),
            "workspaces_display_name_check",
        ),
        (slug_ok(&req.slug), "workspaces_slug_check"),
        (
            chars_in(&req.time_zone, 1, 64),
            "workspaces_time_zone_check",
        ),
    ])?;
    if st.workspaces.contains_key(&ws) || st.workspaces.values().any(|w| w.slug == req.slug) {
        return Err(StoreError::AlreadyExists {
            entity: "workspaces",
        });
    }
    let actor =
        |id: ActorId, kind: ActorKind, role: ActorRole, handle: &str, name: &str| ActorRecord {
            actor_id: id,
            workspace_id: ws,
            kind,
            role,
            handle: handle.to_owned(),
            display_name: name.to_owned(),
            created_at_ms: req.now,
            disabled_at_ms: None,
        };
    let owner = actor(
        req.owner_actor_id,
        ActorKind::Human,
        ActorRole::Owner,
        OWNER_HANDLE,
        &req.owner_display_name,
    );
    let daemon = actor(
        req.daemon_actor_id,
        ActorKind::Daemon,
        ActorRole::Daemon,
        DAEMON_HANDLE,
        DAEMON_DISPLAY_NAME,
    );
    for (row, earlier) in [(&owner, None), (&daemon, Some(owner.actor_id))] {
        check(&[
            (
                chars_in(&row.display_name, 1, 200),
                "actors_display_name_check",
            ),
            (login_ok(&row.handle), "actors_handle_check"),
        ])?;
        if st.actors.contains_key(&row.actor_id) || earlier == Some(row.actor_id) {
            return Err(StoreError::AlreadyExists { entity: "actors" });
        }
    }
    let credential = match &req.owner_credential {
        None => None,
        Some(c) => {
            check(&[
                (
                    login_ok(&c.login_name),
                    "console_credentials_login_name_check",
                ),
                (
                    c.phc.starts_with(PHC_PREFIX),
                    "console_credentials_phc_check",
                ),
            ])?;
            if st.credentials.contains_key(&c.credential_id) {
                return Err(StoreError::AlreadyExists {
                    entity: "console_credentials",
                });
            }
            Some(CredentialRecord {
                credential_id: c.credential_id,
                workspace_id: ws,
                actor_id: owner.actor_id,
                kind: CredentialKind::Password,
                login_name: c.login_name.clone(),
                phc: c.phc.clone(),
                created_at_ms: req.now,
                updated_at_ms: req.now,
                failed_attempts: 0,
                locked_until_ms: None,
                auth_mac: c.auth_mac,
                role: ActorRole::Owner,
            })
        }
    };
    Ok(WorkspaceBundle {
        workspace: WorkspaceRecord {
            workspace_id: ws,
            slug: req.slug.clone(),
            display_name: req.display_name.clone(),
            time_zone: req.time_zone.clone(),
            created_at_ms: req.now,
            archived_at_ms: None,
        },
        owner,
        daemon,
        credential,
    })
}

/// Fixtures of the P09' store tests (tenancy, runs, transcript, maintenance): a store whose clock starts at the
/// contract cases' instant, a bootstrapped workspace, and builders that a test edits field by field.
#[cfg(test)]
pub(crate) mod testkit {
    use std::sync::Arc;

    use daromadar_audit::payloads::{ApiTokenIssued, RunStatusChanged};
    use daromadar_audit::{AuditLog, NewAuditEvent, StoredEntry};
    use daromadar_otel::outbox::{AnalyticsTable, OutboxRecord};
    use daromadar_types::control_mac::FakeControlMacKey;
    use daromadar_types::{
        ActorId, NotificationId, PolicyVersionId, RunId, TaintSet, TriggerOrigin, WorkspaceId,
    };
    use uuid::Uuid;

    use super::*;
    use crate::store::contract::{CONTRACT_MAC_KEY, CONTRACT_START_MS};
    use crate::store::{
        NewCredential, NewNotification, NewRun, NotificationKind, NotificationTrust, Severity,
        TaintSource,
    };

    /// `StoreError` has no `PartialEq`: results are compared by their `Debug` text.
    macro_rules! assert_same {
        ($left:expr, $right:expr $(, $($msg:tt)+)?) => {
            assert_eq!(format!("{:?}", $left), format!("{:?}", $right) $(, $($msg)+)?)
        };
    }
    pub(crate) use assert_same;

    pub(crate) const T0: EpochMs = CONTRACT_START_MS;

    pub(crate) fn uuid(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    /// Workspace `n` (`1` is the default one) and its owner (`n + 100`) and daemon (`n + 200`) actors.
    pub(crate) fn ws(n: u128) -> WorkspaceId {
        WorkspaceId::from_uuid(uuid(n))
    }

    pub(crate) fn owner(n: u128) -> ActorId {
        ActorId::from_uuid(uuid(n + 100))
    }

    pub(crate) fn daemon(n: u128) -> ActorId {
        ActorId::from_uuid(uuid(n + 200))
    }

    pub(crate) fn run_id(n: u128) -> RunId {
        RunId::from_uuid(uuid(0x1000 + n))
    }

    /// An empty store with the contract cases' key and clock.
    pub(crate) fn empty_store() -> MemControlStore {
        MemControlStore::for_tests(Arc::new(FakeControlMacKey::new(CONTRACT_MAC_KEY)))
    }

    pub(crate) fn bootstrap_req(n: u128) -> BootstrapWorkspace {
        BootstrapWorkspace {
            workspace_id: ws(n),
            slug: format!("ws-{n}"),
            display_name: format!("Workspace {n}"),
            time_zone: "Asia/Tokyo".into(),
            owner_actor_id: owner(n),
            owner_display_name: "Owner".into(),
            daemon_actor_id: daemon(n),
            owner_credential: None,
            now: T0,
        }
    }

    pub(crate) fn credential(n: u128) -> NewCredential {
        NewCredential {
            credential_id: CredentialId::from_uuid(uuid(n + 300)),
            login_name: "owner".into(),
            phc: "$argon2id$v=19$m=65536,t=3,p=1$c2FsdA$aGFzaA".into(),
            auth_mac: [0xc1; 32],
        }
    }

    /// A store with workspaces 1 and 2 bootstrapped.
    pub(crate) async fn store() -> MemControlStore {
        let store = empty_store();
        for n in [1, 2] {
            store
                .bootstrap_workspace(bootstrap_req(n), Emit::none())
                .await
                .unwrap();
        }
        store
    }

    /// An interactive run of workspace `w` with id `run_id(n)`.
    pub(crate) fn new_run(w: u128, n: u128) -> NewRun {
        NewRun {
            run_id: run_id(n),
            workspace_id: ws(w),
            actor_id: owner(w),
            trigger_origin: TriggerOrigin::Interactive,
            parent_run_id: None,
            schedule_id: None,
            skill_id: None,
            client_request_id: None,
            title: format!("run {n}"),
            routing_role: "default".into(),
            workflow_name: "agent_run".into(),
            workflow_version: 1,
            policy_version_id: PolicyVersionId::from_uuid(uuid(9)),
            rules_digest: Some([3; 32]),
            taint_source: TaintSource::None,
            trusted_origins: vec!["https://a.example".into()],
            budget_limits: serde_json::json!({}),
            trace_id: None,
            now: T0 + i64::try_from(n).unwrap(),
        }
    }

    /// A `ws`-scoped event of `run` (lands on its workspace's chain only).
    pub(crate) fn ws_event(run: RunId) -> NewAuditEvent {
        NewAuditEvent {
            event: RunStatusChanged {
                run_id: run,
                from: "queued".into(),
                to: "running".into(),
                reason_code: "started".into(),
            }
            .into(),
            run_id: Some(run),
            actor_id: None,
        }
    }

    /// A `sys`-scoped event (lands on every chain).
    pub(crate) fn sys_event() -> NewAuditEvent {
        NewAuditEvent {
            event: ApiTokenIssued {
                token_id: ApiTokenId::from_uuid(uuid(77)),
                kind: daromadar_audit::payloads::ApiTokenKind::LocalCli,
                expires_at_ms: None,
            }
            .into(),
            run_id: None,
            actor_id: None,
        }
    }

    /// The entries of workspace `n`'s chain.
    pub(crate) async fn chain(store: &MemControlStore, n: u128) -> Vec<StoredEntry> {
        store.audit_log().read_range(ws(n), 1, 1_000).await.unwrap()
    }

    /// The event types on workspace `n`'s chain.
    pub(crate) async fn chain_types(store: &MemControlStore, n: u128) -> Vec<String> {
        chain(store, n)
            .await
            .into_iter()
            .map(|e| e.header.event_type)
            .collect()
    }

    /// An `Emit` with every part, for a write of workspace 1: a `ws` and a `sys` event, one notification to the
    /// owner and one outbox row, their ids taken from `n`. A write commits all of it; a refused write or a replay
    /// none of it (spec 13 Tests `audit_per_mutation`, `failed_cas_appends_no_audit_and_no_outbox`).
    pub(crate) fn full_emit(n: u128) -> Emit {
        Emit {
            audit: vec![ws_event(run_id(1)), sys_event()],
            outbox: vec![OutboxRecord {
                event_id: uuid(0x4000 + n),
                workspace_id: Some(ws(1)),
                target: AnalyticsTable::LlmTurns,
                entity_id: uuid(1),
                row: serde_json::json!({}),
            }],
            notifications: vec![NewNotification {
                notification_id: NotificationId::from_uuid(uuid(0x3000 + n)),
                workspace_id: ws(1),
                recipient_actor_id: owner(1),
                run_id: None,
                kind: NotificationKind::RunCompleted,
                severity: Severity::Info,
                trust: NotificationTrust::Daemon,
                source_taint: TaintSet::EMPTY,
                title: "Run completed".into(),
                body: String::new(),
                r#ref: serde_json::json!({}),
                source_call_id: None,
                now: T0,
            }],
        }
    }

    /// What the `Emit`s committed so far: the event types of each listed workspace's chain, then the number of
    /// notification rows and of outbox rows.
    pub(crate) type Emitted = (Vec<Vec<String>>, usize, usize);

    /// The [`Emitted`] state of the chains of workspaces `chains`.
    pub(crate) async fn emitted(store: &MemControlStore, chains: &[u128]) -> Emitted {
        let mut types = Vec::new();
        for n in chains {
            types.push(chain_types(store, *n).await);
        }
        let st = store.state();
        (types, st.notifications.len(), st.outbox.len())
    }

    /// `before` after a write of workspace 1 (the first listed chain) committed one [`full_emit`]: its `ws` and
    /// `sys` events on that chain, its `sys` event on each other chain, one notification and one outbox row.
    pub(crate) fn plus_full_emit(before: &Emitted) -> Emitted {
        let mut after = before.clone();
        for (i, types) in after.0.iter_mut().enumerate() {
            if i == 0 {
                types.push("run.status_changed".into());
            }
            types.push("api.token_issued".into());
        }
        (after.0, after.1 + 1, after.2 + 1)
    }

    /// A console session of workspace `w`'s owner, valid from `T0` (idle until `T0 + 100`, absolute `T0 + 1000`).
    pub(crate) fn session(n: u128, w: u128) -> NewSession {
        NewSession {
            session_id: SessionId::from_uuid(uuid(n)),
            workspace_id: ws(w),
            actor_id: owner(w),
            token_hash: [u8::try_from(n).unwrap(); 32],
            created_at_ms: T0,
            idle_expires_at_ms: T0 + 100,
            expires_at_ms: T0 + 1_000,
            user_agent: Some("curl/8".into()),
            auth_mac: [0xa5; 32],
        }
    }

    /// An API token of workspace `w`'s owner whose hash is `n` repeated.
    pub(crate) fn token(n: u128, w: u128, kind: ApiTokenKind) -> NewApiToken {
        NewApiToken {
            token_id: ApiTokenId::from_uuid(uuid(n)),
            workspace_id: ws(w),
            actor_id: owner(w),
            kind,
            name: "local cli".into(),
            token_hash: [u8::try_from(n).unwrap(); 32],
            display_prefix: "abcd_-12".into(),
            scopes: vec!["owner".into()],
            created_at_ms: T0,
            expires_at_ms: None,
            auth_mac: [0xb7; 32],
        }
    }

    /// A taint set with one known bit.
    pub(crate) fn web() -> TaintSet {
        TaintSet::WEB
    }
}

#[cfg(test)]
mod redteam;

#[cfg(test)]
mod tests {
    use daromadar_audit::AuditLog;
    use daromadar_types::auth_mac::{
        ApiTokenFields, AuthTable, ConsoleCredentialFields, ConsoleSessionFields, api_token_digest,
        auth_mac_input, console_credential_digest, console_session_digest,
    };
    use daromadar_types::canon::sha256;

    use super::testkit::*;
    use super::*;
    use crate::store::{NewCredential, RunFilter};

    fn exists(entity: &'static str) -> StoreResult<()> {
        Err(StoreError::AlreadyExists { entity })
    }

    fn violates(name: &str) -> StoreResult<()> {
        Err(constraint(name))
    }

    /// The tenancy tables' sizes, to show that a refused write wrote nothing.
    fn counts(store: &MemControlStore) -> [usize; 5] {
        let st = store.state();
        [
            st.workspaces.len(),
            st.actors.len(),
            st.credentials.len(),
            st.sessions.len(),
            st.api_tokens.len(),
        ]
    }

    #[test]
    fn patterns_follow_the_check_regexes() {
        assert!(slug_ok("a") && slug_ok("default") && slug_ok(&format!("a{}", "-".repeat(62))));
        assert!(!slug_ok("") && !slug_ok("-a") && !slug_ok("A") && !slug_ok(&"a".repeat(64)));
        assert!(login_ok("owner") && login_ok("0.a_b-c") && !login_ok(".a") && !login_ok("Owner"));
        assert!(display_prefix_ok("abcd") && display_prefix_ok("A-_9A-_9A-_9"));
        assert!(!display_prefix_ok("abc") && !display_prefix_ok(&"a".repeat(13)));
        assert!(!display_prefix_ok("ab cd") && !pattern("", |_| true, |_| true, 0, 9));
        assert!(chars_in("ééé", 3, 3) && !chars_in("", 1, 2));
    }

    #[tokio::test]
    async fn bootstrap_creates_owner_daemon_chain() {
        let store = empty_store();
        let emit = Emit::audit([ws_event(run_id(1)), sys_event()]);
        let bundle = store
            .bootstrap_workspace(bootstrap_req(1), emit)
            .await
            .unwrap();
        assert_eq!(bundle.workspace.slug, "ws-1");
        assert_eq!(bundle.workspace.created_at_ms, T0);
        assert_eq!(
            (
                bundle.owner.kind,
                bundle.owner.role,
                bundle.owner.handle.as_str()
            ),
            (ActorKind::Human, ActorRole::Owner, OWNER_HANDLE)
        );
        assert_eq!(
            (
                bundle.daemon.kind,
                bundle.daemon.role,
                bundle.daemon.handle.as_str()
            ),
            (ActorKind::Daemon, ActorRole::Daemon, DAEMON_HANDLE)
        );
        assert!(bundle.owner.is_enabled_owner() && !bundle.daemon.is_enabled_owner());
        assert!(bundle.credential.is_none());
        // The chain's genesis is seq 1, with the daemon actor in its header, and the Emit follows it.
        let entries = chain(&store, 1).await;
        let types: Vec<&str> = entries
            .iter()
            .map(|e| e.header.event_type.as_str())
            .collect();
        assert_eq!(
            types,
            [
                "audit.chain_created",
                "run.status_changed",
                "api.token_issued"
            ]
        );
        assert_eq!(entries[0].header.seq, 1);
        assert_eq!(entries[0].header.actor_id, Some(daemon(1)));
        // The reads see what was written.
        assert_eq!(store.workspace(ws(1)).await.unwrap(), bundle.workspace);
        assert_eq!(
            store.workspace_by_slug("ws-1").await.unwrap(),
            bundle.workspace
        );
        assert_eq!(store.owner_actor(ws(1)).await.unwrap(), bundle.owner);
        assert_eq!(store.daemon_actor(ws(1)).await.unwrap(), bundle.daemon);
        assert_eq!(store.actor(ws(1), daemon(1)).await.unwrap(), bundle.daemon);
        // A second workspace gets its own chain; the sys event of the first stays on the first.
        store
            .bootstrap_workspace(bootstrap_req(2), Emit::none())
            .await
            .unwrap();
        assert_eq!(chain_types(&store, 2).await, ["audit.chain_created"]);
    }

    #[tokio::test]
    async fn bootstrap_slug_unique() {
        let store = store().await;
        let before = counts(&store);
        let cases: Vec<(&str, BootstrapWorkspace, StoreResult<()>)> = vec![
            (
                "taken slug",
                BootstrapWorkspace {
                    slug: "ws-1".into(),
                    ..bootstrap_req(3)
                },
                exists("workspaces"),
            ),
            (
                "taken id",
                BootstrapWorkspace {
                    workspace_id: ws(1),
                    ..bootstrap_req(3)
                },
                exists("workspaces"),
            ),
            (
                "taken owner id",
                BootstrapWorkspace {
                    owner_actor_id: owner(1),
                    ..bootstrap_req(3)
                },
                exists("actors"),
            ),
            (
                "owner and daemon one actor",
                BootstrapWorkspace {
                    daemon_actor_id: owner(3),
                    ..bootstrap_req(3)
                },
                exists("actors"),
            ),
            (
                "a new workspace with a credential",
                BootstrapWorkspace {
                    owner_credential: Some(credential(0)),
                    ..bootstrap_req(3)
                },
                Ok(()),
            ),
        ];
        for (what, req, want) in cases {
            let got = store
                .bootstrap_workspace(req, Emit::audit([sys_event()]))
                .await;
            assert_same!(got.map(|_| ()), want, "{what}");
        }
        // The last case wrote workspace 3; its credential id is now taken.
        let again = BootstrapWorkspace {
            owner_credential: Some(credential(0)),
            ..bootstrap_req(4)
        };
        assert_same!(
            store
                .bootstrap_workspace(again, Emit::none())
                .await
                .map(|_| ()),
            exists("console_credentials")
        );
        assert_eq!(counts(&store), [before[0] + 1, before[1] + 2, 1, 0, 0]);
        // Workspace 1's chain did not see the refused sys events, only workspace 3's own.
        assert_eq!(
            chain_types(&store, 1).await,
            ["audit.chain_created", "api.token_issued"]
        );
        assert!(
            store.audit_log().head(ws(4)).await.is_err(),
            "no chain for a refused workspace"
        );
    }

    #[tokio::test]
    async fn bootstrap_checks_follow_the_ddl() {
        let store = empty_store();
        let long = "x".repeat(201);
        let cases: Vec<(BootstrapWorkspace, &str)> = vec![
            (
                BootstrapWorkspace {
                    display_name: String::new(),
                    slug: "BAD".into(),
                    ..bootstrap_req(1)
                },
                "workspaces_display_name_check",
            ),
            (
                BootstrapWorkspace {
                    slug: "-bad".into(),
                    ..bootstrap_req(1)
                },
                "workspaces_slug_check",
            ),
            (
                BootstrapWorkspace {
                    time_zone: "z".repeat(65),
                    ..bootstrap_req(1)
                },
                "workspaces_time_zone_check",
            ),
            (
                BootstrapWorkspace {
                    owner_display_name: long,
                    ..bootstrap_req(1)
                },
                "actors_display_name_check",
            ),
            (
                BootstrapWorkspace {
                    owner_credential: Some(NewCredential {
                        login_name: "Owner".into(),
                        ..credential(1)
                    }),
                    ..bootstrap_req(1)
                },
                "console_credentials_login_name_check",
            ),
            (
                BootstrapWorkspace {
                    owner_credential: Some(NewCredential {
                        phc: "$argon2i$v=19$x".into(),
                        ..credential(1)
                    }),
                    ..bootstrap_req(1)
                },
                "console_credentials_phc_check",
            ),
        ];
        for (req, name) in cases {
            assert_same!(
                store
                    .bootstrap_workspace(req, Emit::none())
                    .await
                    .map(|_| ()),
                violates(name),
                "{name}"
            );
        }
        assert_eq!(counts(&store), [0; 5]);
        assert!(store.audit_log().head(ws(1)).await.is_err());
    }

    #[tokio::test]
    async fn bootstrap_append_failure_writes_nothing() {
        let store = empty_store();
        store.audit_log().fail_next_appends(1);
        let req = BootstrapWorkspace {
            owner_credential: Some(credential(1)),
            ..bootstrap_req(1)
        };
        assert!(matches!(
            store.bootstrap_workspace(req.clone(), Emit::none()).await,
            Err(StoreError::Backend { .. })
        ));
        assert_eq!(counts(&store), [0; 5]);
        assert!(store.audit_log().head(ws(1)).await.is_err());
        // The same call then commits whole.
        let bundle = store.bootstrap_workspace(req, Emit::none()).await.unwrap();
        assert!(bundle.credential.is_some());
        assert_eq!(counts(&store), [1, 2, 1, 0, 0]);
    }

    #[tokio::test]
    async fn session_lookup_respects_expiry_idle_and_revocation() {
        let store = store().await;
        let s = store
            .create_session(session(41, 1), Emit::none())
            .await
            .unwrap();
        assert_eq!(
            (s.last_seen_at_ms, s.reauth_at_ms, s.revoked_at_ms),
            (T0, None, None)
        );
        let hash = s.token_hash;
        async fn store_lookup(store: &MemControlStore, h: &Sha256, now: EpochMs) -> bool {
            store.session_by_token_hash(h, now).await.unwrap().is_some()
        }
        assert!(store_lookup(&store, &hash, T0 + 99).await);
        assert!(!store_lookup(&store, &hash, T0 + 100).await, "idle expiry");
        assert!(!store_lookup(&store, &[9; 32], T0).await, "unknown hash");
        // Touching moves the idle expiry, never past the absolute one.
        store
            .touch_session(s.session_id, T0 + 90, T0 + 1_000)
            .await
            .unwrap();
        assert!(store_lookup(&store, &hash, T0 + 999).await);
        assert!(
            !store_lookup(&store, &hash, T0 + 1_000).await,
            "absolute expiry"
        );
        assert_same!(
            store.touch_session(s.session_id, T0 + 95, T0 + 1_001).await,
            violates("console_sessions_check")
        );
        let row = store
            .session_by_token_hash(&hash, T0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (row.last_seen_at_ms, row.idle_expires_at_ms),
            (T0 + 90, T0 + 1_000)
        );
        // Revocation hides it at once; a second revocation is a replay without its Emit.
        store
            .revoke_session(s.session_id, T0 + 5, Emit::audit([sys_event()]))
            .await
            .unwrap();
        assert!(!store_lookup(&store, &hash, T0 + 6).await);
        store
            .revoke_session(s.session_id, T0 + 7, Emit::audit([sys_event()]))
            .await
            .unwrap();
        assert_eq!(
            store.state().sessions[&s.session_id].revoked_at_ms,
            Some(T0 + 5)
        );
        assert_eq!(chain_types(&store, 2).await.len(), 2, "one sys event");
        // A refused write commits no part of its Emit.
        let before = emitted(&store, &[1, 2]).await;
        let unknown = SessionId::from_uuid(uuid(99));
        assert_same!(
            store.touch_session(unknown, T0, T0).await,
            Err::<(), _>(not_found("session"))
        );
        assert_same!(
            store.revoke_session(unknown, T0, full_emit(1)).await,
            Err::<(), _>(not_found("session"))
        );
        assert_same!(
            store
                .mark_session_reauth(unknown, T0, [0; 32], full_emit(2))
                .await,
            Err::<(), _>(not_found("session"))
        );
        assert_eq!(emitted(&store, &[1, 2]).await, before);
    }

    #[tokio::test]
    async fn session_rows_follow_the_ddl() {
        let store = store().await;
        store
            .create_session(session(41, 1), Emit::none())
            .await
            .unwrap();
        let cases: Vec<(&str, NewSession, StoreResult<()>)> = vec![
            (
                "taken id",
                NewSession {
                    token_hash: [1; 32],
                    ..session(41, 1)
                },
                exists("console_sessions"),
            ),
            (
                "taken hash",
                NewSession {
                    session_id: SessionId::from_uuid(uuid(42)),
                    ..session(41, 1)
                },
                exists("console_sessions"),
            ),
            (
                "ends at creation",
                NewSession {
                    expires_at_ms: T0,
                    idle_expires_at_ms: T0,
                    ..session(43, 1)
                },
                violates("console_sessions_check"),
            ),
            (
                "idle after absolute",
                NewSession {
                    idle_expires_at_ms: T0 + 1_001,
                    ..session(43, 1)
                },
                violates("console_sessions_check"),
            ),
            (
                "long user agent",
                NewSession {
                    user_agent: Some("u".repeat(513)),
                    ..session(43, 1)
                },
                violates("console_sessions_user_agent_check"),
            ),
            (
                "actor of another workspace",
                NewSession {
                    actor_id: owner(2),
                    ..session(43, 1)
                },
                violates("console_sessions_workspace_id_actor_id_fkey"),
            ),
            // CHECKs before unique keys, unique keys before foreign keys.
            (
                "taken id, ends at creation",
                NewSession {
                    expires_at_ms: T0,
                    ..session(41, 1)
                },
                violates("console_sessions_check"),
            ),
            (
                "taken id, foreign actor",
                NewSession {
                    actor_id: owner(2),
                    token_hash: [2; 32],
                    ..session(41, 1)
                },
                exists("console_sessions"),
            ),
        ];
        // Each refused insert commits no part of its Emit; the accepted one commits all of it.
        let before = emitted(&store, &[1, 2]).await;
        for (n, (what, s, want)) in (1..).zip(cases) {
            assert_same!(
                store.create_session(s, full_emit(n)).await.map(|_| ()),
                want,
                "{what}"
            );
        }
        assert_eq!(store.state().sessions.len(), 1);
        assert_eq!(emitted(&store, &[1, 2]).await, before);
        let ok = NewSession {
            user_agent: Some("é".repeat(512)),
            ..session(43, 1)
        };
        assert!(store.create_session(ok, full_emit(99)).await.is_ok());
        assert_eq!(emitted(&store, &[1, 2]).await, plus_full_emit(&before));
    }

    #[tokio::test]
    async fn api_token_lookup_by_hash_and_single_local_cli() {
        let store = store().await;
        let t = store
            .create_api_token(
                token(51, 1, ApiTokenKind::LocalCli),
                Emit::audit([sys_event()]),
            )
            .await
            .unwrap();
        assert_eq!(
            (t.last_used_at_ms, t.revoked_at_ms, t.role),
            (None, None, ActorRole::Owner)
        );
        // At most one live local_cli token per workspace; another workspace has its own.
        assert_same!(
            store
                .create_api_token(token(52, 1, ApiTokenKind::LocalCli), Emit::none())
                .await
                .map(|_| ()),
            exists("api_tokens")
        );
        store
            .create_api_token(token(53, 2, ApiTokenKind::LocalCli), Emit::none())
            .await
            .unwrap();
        let by_hash = store
            .api_token_by_hash(&t.token_hash, T0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(by_hash, t);
        assert!(
            store
                .api_token_by_hash(&[9; 32], T0)
                .await
                .unwrap()
                .is_none()
        );
        // touch writes last_used_at_ms; unknown and revoked tokens write nothing.
        store
            .touch_api_token(t.token_id, T0 + 60_000)
            .await
            .unwrap();
        store
            .touch_api_token(ApiTokenId::from_uuid(uuid(98)), T0)
            .await
            .unwrap();
        assert_eq!(
            store.state().api_tokens[&t.token_id].last_used_at_ms,
            Some(T0 + 60_000)
        );
        // Revocation hides the token and frees the local_cli slot; a replay writes nothing.
        let other_ws = store
            .revoke_api_token(ws(2), t.token_id, T0 + 1, Emit::none())
            .await;
        assert_same!(other_ws, Err::<(), _>(not_found("api_token")));
        store
            .revoke_api_token(ws(1), t.token_id, T0 + 2, Emit::audit([sys_event()]))
            .await
            .unwrap();
        store
            .revoke_api_token(ws(1), t.token_id, T0 + 3, Emit::audit([sys_event()]))
            .await
            .unwrap();
        assert_eq!(
            store.state().api_tokens[&t.token_id].revoked_at_ms,
            Some(T0 + 2)
        );
        assert_eq!(
            chain_types(&store, 1).await.len(),
            3,
            "issue and one revoke"
        );
        assert!(
            store
                .api_token_by_hash(&t.token_hash, T0 + 2)
                .await
                .unwrap()
                .is_none()
        );
        store
            .touch_api_token(t.token_id, T0 + 120_000)
            .await
            .unwrap();
        assert_eq!(
            store.state().api_tokens[&t.token_id].last_used_at_ms,
            Some(T0 + 60_000)
        );
        store
            .create_api_token(token(52, 1, ApiTokenKind::LocalCli), Emit::none())
            .await
            .unwrap();
        // A device token needs an expiry and is not found once it passed.
        let device = NewApiToken {
            expires_at_ms: Some(T0 + 10),
            ..token(54, 1, ApiTokenKind::Device)
        };
        store.create_api_token(device, Emit::none()).await.unwrap();
        assert!(
            store
                .api_token_by_hash(&[54; 32], T0 + 9)
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            store
                .api_token_by_hash(&[54; 32], T0 + 10)
                .await
                .unwrap()
                .is_none()
        );
        let listed: Vec<u128> = store
            .list_api_tokens(ws(1))
            .await
            .unwrap()
            .iter()
            .map(|t| t.token_id.as_uuid().as_u128())
            .collect();
        assert_eq!(
            listed,
            [51, 52, 54],
            "revoked tokens included, by creation then id"
        );
    }

    #[tokio::test]
    async fn api_token_rows_follow_the_ddl() {
        let store = store().await;
        let start = emitted(&store, &[1, 2]).await;
        store
            .create_api_token(token(51, 1, ApiTokenKind::LocalCli), full_emit(0))
            .await
            .unwrap();
        let before = emitted(&store, &[1, 2]).await;
        assert_eq!(before, plus_full_emit(&start), "an insert commits its Emit");
        let device = || token(55, 1, ApiTokenKind::Device);
        let cases: Vec<(&str, NewApiToken, StoreResult<()>)> = vec![
            (
                "device without expiry",
                device(),
                violates("api_tokens_check"),
            ),
            (
                "short prefix",
                NewApiToken {
                    display_prefix: "abc".into(),
                    expires_at_ms: Some(T0),
                    ..device()
                },
                violates("api_tokens_display_prefix_check"),
            ),
            (
                "empty name",
                NewApiToken {
                    name: String::new(),
                    expires_at_ms: Some(T0),
                    ..device()
                },
                violates("api_tokens_name_check"),
            ),
            (
                "no scope",
                NewApiToken {
                    scopes: vec![],
                    expires_at_ms: Some(T0),
                    ..device()
                },
                violates("api_tokens_scopes_check"),
            ),
            (
                "taken id",
                NewApiToken {
                    token_hash: [1; 32],
                    expires_at_ms: Some(T0),
                    ..token(51, 1, ApiTokenKind::Device)
                },
                exists("api_tokens"),
            ),
            (
                "taken hash",
                NewApiToken {
                    token_hash: [51; 32],
                    expires_at_ms: Some(T0),
                    ..device()
                },
                exists("api_tokens"),
            ),
            (
                "foreign actor",
                NewApiToken {
                    actor_id: owner(2),
                    expires_at_ms: Some(T0),
                    ..device()
                },
                violates("api_tokens_workspace_id_actor_id_fkey"),
            ),
            (
                "first refused CHECK by name",
                NewApiToken {
                    name: String::new(),
                    scopes: vec![],
                    ..device()
                },
                violates("api_tokens_check"),
            ),
        ];
        for (n, (what, t, want)) in (1..).zip(cases) {
            assert_same!(
                store.create_api_token(t, full_emit(n)).await.map(|_| ()),
                want,
                "{what}"
            );
        }
        assert_eq!(store.state().api_tokens.len(), 1);
        assert_eq!(
            emitted(&store, &[1, 2]).await,
            before,
            "a refused insert commits no part of its Emit"
        );
    }

    #[tokio::test]
    async fn credential_rows_store_and_change() {
        let store = empty_store();
        let req = BootstrapWorkspace {
            owner_credential: Some(credential(1)),
            ..bootstrap_req(1)
        };
        let bundle = store.bootstrap_workspace(req, Emit::none()).await.unwrap();
        let cred = bundle.credential.unwrap();
        assert_eq!(
            (cred.created_at_ms, cred.updated_at_ms, cred.failed_attempts),
            (T0, T0, 0)
        );
        assert_eq!(
            store.credential_by_login(ws(1), "owner").await.unwrap(),
            Some(cred.clone())
        );
        assert!(
            store
                .credential_by_login(ws(1), "other")
                .await
                .unwrap()
                .is_none()
        );
        let attempt = LoginAttempt {
            failed_attempts: 5,
            locked_until_ms: Some(T0 + 1_000),
        };
        store
            .record_login_attempt(cred.credential_id, attempt, Emit::audit([sys_event()]))
            .await
            .unwrap();
        let row = store
            .credential_by_login(ws(1), "owner")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (row.failed_attempts, row.locked_until_ms),
            (5, Some(T0 + 1_000))
        );
        assert_eq!(row.auth_mac, cred.auth_mac, "lockout columns are not MAC'd");
        assert_same!(
            store
                .update_password(
                    cred.credential_id,
                    "plain".into(),
                    [2; 32],
                    T0 + 5,
                    Emit::none()
                )
                .await,
            violates("console_credentials_phc_check")
        );
        let phc = "$argon2id$v=19$m=65536,t=3,p=1$bmV3$bmV3aGFzaA".to_owned();
        store
            .update_password(
                cred.credential_id,
                phc.clone(),
                [2; 32],
                T0 + 5,
                Emit::audit([sys_event()]),
            )
            .await
            .unwrap();
        let row = store
            .credential_by_login(ws(1), "owner")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (row.phc.as_str(), row.updated_at_ms, row.auth_mac),
            (phc.as_str(), T0 + 5, [2; 32])
        );
        assert_eq!(chain_types(&store, 1).await.len(), 3);
        let unknown = CredentialId::from_uuid(uuid(97));
        assert_same!(
            store
                .record_login_attempt(unknown, attempt, Emit::none())
                .await,
            Err::<(), _>(not_found("credential"))
        );
        assert_same!(
            store
                .update_password(unknown, phc, [0; 32], T0, Emit::none())
                .await,
            Err::<(), _>(not_found("credential"))
        );
    }

    /// Spec 13 Tests `auth_rows_store_and_return_mac` (§6.11).
    #[tokio::test]
    async fn auth_rows_store_and_return_mac() {
        let store = empty_store();
        let req = BootstrapWorkspace {
            owner_credential: Some(credential(1)),
            ..bootstrap_req(1)
        };
        store.bootstrap_workspace(req, Emit::none()).await.unwrap();
        let cred = store
            .credential_by_login(ws(1), "owner")
            .await
            .unwrap()
            .unwrap();
        assert_eq!((cred.auth_mac, cred.role), ([0xc1; 32], ActorRole::Owner));
        store
            .update_password(
                cred.credential_id,
                cred.phc.clone(),
                [0xc2; 32],
                T0 + 1,
                Emit::none(),
            )
            .await
            .unwrap();
        let cred = store
            .credential_by_login(ws(1), "owner")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(cred.auth_mac, [0xc2; 32]);

        // Each write commits exactly its Emit (spec 13 Tests `audit_per_mutation`).
        let before = emitted(&store, &[1]).await;
        let s = store
            .create_session(session(41, 1), full_emit(1))
            .await
            .unwrap();
        assert_eq!((s.auth_mac, s.role), ([0xa5; 32], ActorRole::Owner));
        let created = emitted(&store, &[1]).await;
        assert_eq!(created, plus_full_emit(&before));
        store
            .mark_session_reauth(s.session_id, T0 + 9, [0xa6; 32], full_emit(2))
            .await
            .unwrap();
        assert_eq!(emitted(&store, &[1]).await, plus_full_emit(&created));
        let s = store
            .session_by_token_hash(&s.token_hash, T0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (s.reauth_at_ms, s.auth_mac),
            (Some(T0 + 9), [0xa6; 32]),
            "one update"
        );

        let t = store
            .create_api_token(token(51, 1, ApiTokenKind::LocalCli), Emit::none())
            .await
            .unwrap();
        let t = store
            .api_token_by_hash(&t.token_hash, T0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((t.auth_mac, t.role), ([0xb7; 32], ActorRole::Owner));
        assert_eq!(store.list_api_tokens(ws(1)).await.unwrap(), [t]);
    }

    /// A stand-in for the daemon's HMAC under `K_auth` (the runtime has no `hmac`): any function of the key and
    /// `auth_mac_input` shows what the verifier compares.
    fn toy_mac(key: &[u8], table: AuthTable, digest: &[u8; 32]) -> Sha256 {
        let mut bytes = key.to_vec();
        bytes.extend(auth_mac_input(table, digest));
        sha256(&bytes)
    }

    fn token_digest(t: &ApiTokenRecord) -> [u8; 32] {
        api_token_digest(&ApiTokenFields {
            token_id: t.token_id,
            workspace_id: t.workspace_id,
            actor_id: t.actor_id,
            role: t.role.as_str(),
            kind: t.kind.as_str(),
            token_hash: &t.token_hash,
            scopes: &t.scopes,
            created_at_ms: t.created_at_ms,
            expires_at_ms: t.expires_at_ms,
        })
    }

    /// The auth-row case (spec 11 §3.4 exit, spec 13 §6.11): the store returns `auth_mac` and the joined role
    /// verbatim, also for a forged row, an edited MAC'd field and a row copied to another id, and verifies nothing;
    /// the daemon's recomputation over the returned row tells the genuine row from the others.
    #[tokio::test]
    async fn auth_row_returned_verbatim_for_the_daemon_to_verify() {
        let store = store().await;
        let key = [0x4b_u8; 32];
        let mut genuine = token(51, 1, ApiTokenKind::LocalCli);
        let digest = api_token_digest(&ApiTokenFields {
            token_id: genuine.token_id,
            workspace_id: genuine.workspace_id,
            actor_id: genuine.actor_id,
            role: "owner",
            kind: genuine.kind.as_str(),
            token_hash: &genuine.token_hash,
            scopes: &genuine.scopes,
            created_at_ms: genuine.created_at_ms,
            expires_at_ms: genuine.expires_at_ms,
        });
        genuine.auth_mac = toy_mac(&key, AuthTable::ApiTokens, &digest);
        store
            .create_api_token(genuine.clone(), Emit::none())
            .await
            .unwrap();
        // A forged row (a writer without K_auth), and a copy of the genuine MAC onto another id and hash.
        let forged = NewApiToken {
            auth_mac: [0xee; 32],
            ..token(61, 1, ApiTokenKind::Device)
        };
        let forged = NewApiToken {
            expires_at_ms: Some(T0 + 50),
            ..forged
        };
        store
            .create_api_token(forged.clone(), Emit::none())
            .await
            .unwrap();
        let copied = NewApiToken {
            expires_at_ms: Some(T0 + 50),
            auth_mac: genuine.auth_mac,
            ..token(62, 1, ApiTokenKind::Device)
        };
        store
            .create_api_token(copied.clone(), Emit::none())
            .await
            .unwrap();
        // An edited MAC'd field of the genuine row (as a database writer would edit it).
        store
            .state()
            .api_tokens
            .get_mut(&genuine.token_id)
            .unwrap()
            .scopes
            .push("admin".into());

        let verifies = |t: &ApiTokenRecord| {
            toy_mac(&key, AuthTable::ApiTokens, &token_digest(t)) == t.auth_mac
        };
        for (hash, mac) in [
            (genuine.token_hash, genuine.auth_mac),
            (forged.token_hash, forged.auth_mac),
            (copied.token_hash, copied.auth_mac),
        ] {
            let row = store.api_token_by_hash(&hash, T0).await.unwrap().unwrap();
            assert_eq!(
                (row.auth_mac, row.role),
                (mac, ActorRole::Owner),
                "returned verbatim"
            );
            assert!(!verifies(&row), "the daemon refuses {:?}", row.token_id);
        }
        // Undo the edit: the genuine row verifies again.
        store
            .state()
            .api_tokens
            .get_mut(&genuine.token_id)
            .unwrap()
            .scopes
            .pop();
        let row = store
            .api_token_by_hash(&genuine.token_hash, T0)
            .await
            .unwrap()
            .unwrap();
        assert!(verifies(&row));
        // The session and credential digests cover the joined role too: a changed actors.role no longer verifies.
        let s = store
            .create_session(session(41, 1), Emit::none())
            .await
            .unwrap();
        fn session_digest(s: &SessionRecord, role: &str) -> [u8; 32] {
            console_session_digest(&ConsoleSessionFields {
                session_id: s.session_id,
                workspace_id: s.workspace_id,
                actor_id: s.actor_id,
                role,
                token_hash: &s.token_hash,
                created_at_ms: s.created_at_ms,
                expires_at_ms: s.expires_at_ms,
                reauth_at_ms: s.reauth_at_ms,
            })
        }
        let mac = toy_mac(
            &key,
            AuthTable::ConsoleSessions,
            &session_digest(&s, "owner"),
        );
        store.state().actors.get_mut(&owner(1)).unwrap().role = ActorRole::Viewer;
        let row = store
            .session_by_token_hash(&s.token_hash, T0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.role, ActorRole::Viewer, "the role is joined at lookup");
        let digest = session_digest(&row, row.role.as_str());
        assert_ne!(toy_mac(&key, AuthTable::ConsoleSessions, &digest), mac);
        let cred = ConsoleCredentialFields {
            credential_id: CredentialId::from_uuid(uuid(1)),
            workspace_id: ws(1),
            actor_id: owner(1),
            role: row.role.as_str(),
            login_name: "owner",
            phc: "$argon2id$x",
            updated_at_ms: T0,
        };
        assert_ne!(
            console_credential_digest(&cred),
            console_credential_digest(&ConsoleCredentialFields {
                role: "owner",
                ..cred
            })
        );
    }

    /// Spec 13 Tests `workspace_isolation_on_every_read`: each read that takes a workspace sees only its rows.
    #[tokio::test]
    async fn workspace_isolation_on_every_read() {
        let store = store().await;
        let req = BootstrapWorkspace {
            owner_credential: Some(credential(1)),
            ..bootstrap_req(3)
        };
        store.bootstrap_workspace(req, Emit::none()).await.unwrap();
        store
            .create_api_token(token(51, 1, ApiTokenKind::LocalCli), Emit::none())
            .await
            .unwrap();
        store
            .create_run(new_run(1, 1), vec![], Emit::none())
            .await
            .unwrap();
        assert_same!(
            store.actor(ws(2), owner(1)).await,
            Err::<(), _>(not_found("actor"))
        );
        assert_eq!(store.owner_actor(ws(2)).await.unwrap().actor_id, owner(2));
        assert_eq!(store.daemon_actor(ws(2)).await.unwrap().actor_id, daemon(2));
        assert!(
            store
                .credential_by_login(ws(1), "owner")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .credential_by_login(ws(3), "owner")
                .await
                .unwrap()
                .is_some()
        );
        assert!(store.list_api_tokens(ws(2)).await.unwrap().is_empty());
        assert_same!(
            store.run(ws(2), run_id(1)).await,
            Err::<(), _>(not_found("run"))
        );
        let page = store
            .list_runs(
                RunFilter::workspace(ws(2)),
                crate::store::PageReq::first(10),
            )
            .await
            .unwrap();
        assert!(page.items.is_empty() && page.next.is_none());
        let unknown = ws(9);
        assert_same!(
            store.workspace(unknown).await,
            Err::<(), _>(not_found("workspace"))
        );
        assert_same!(
            store.workspace_by_slug("nope").await,
            Err::<(), _>(not_found("workspace"))
        );
        assert_same!(
            store.owner_actor(unknown).await,
            Err::<(), _>(not_found("actor"))
        );
        assert_same!(
            store.daemon_actor(unknown).await,
            Err::<(), _>(not_found("actor"))
        );
    }
}
