//! Grants: the type, its lossless storage form, `grant_digest` and the `GrantStore` trait (spec 07 §11).
//!
//! Grants never become Cedar text. A grant discharges exactly one obligation of one evaluation when
//! [`matches`](crate::matches::matches) holds (§11.2). Every stored grant carries a control MAC over its
//! [`grant_digest`] (§9.5); `candidates()` returns only grants whose MAC verifies.

use std::collections::BTreeSet;

use daromadar_types::canon::{self, CanonError, Encoder, Value};
use daromadar_types::config::DurationMs;
use daromadar_types::{ActorId, ApprovalId, CallId, GrantId, RunId, TaintSet, WorkspaceId};
use serde::{Deserialize, Deserializer, Serialize};

use crate::action::PolicyAction;
use crate::error::{ConsumeError, StoreError};
use crate::request::ScheduleOp;
use crate::vocab::{ObligationKind, PolicyHash};

/// Canon domain of [`grant_digest`] (spec 00 §10.4, spec 07 §11.6).
pub const GRANT_DIGEST_DOMAIN: &str = "daromadar.grant.v1";

/// Who a grant applies to beyond its workspace and actor (spec 07 §11.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GrantScope {
    /// AllowOnce: the call whose approval created it, in its run.
    Once {
        /// The run of the call.
        run_id: RunId,
        /// The approved call.
        call_id: CallId,
    },
    /// AllowForRun: every evaluation of the run.
    Run {
        /// The run.
        run_id: RunId,
    },
    /// AlwaysAllowScoped (RuleAsk only).
    Permanent,
}

impl GrantScope {
    /// The stored scope name.
    pub const fn kind(&self) -> GrantScopeKind {
        match self {
            GrantScope::Once { .. } => GrantScopeKind::Once,
            GrantScope::Run { .. } => GrantScopeKind::Run,
            GrantScope::Permanent => GrantScopeKind::Permanent,
        }
    }

    /// The run of a once or run grant.
    pub const fn run_id(&self) -> Option<RunId> {
        match self {
            GrantScope::Once { run_id, .. } | GrantScope::Run { run_id } => Some(*run_id),
            GrantScope::Permanent => None,
        }
    }

    /// The call of a once grant (`grants.once_call_id`).
    pub const fn once_call_id(&self) -> Option<CallId> {
        match self {
            GrantScope::Once { call_id, .. } => Some(*call_id),
            GrantScope::Run { .. } | GrantScope::Permanent => None,
        }
    }
}

string_enum! {
    /// The stored scope names (`grants.scope`, spec 13).
    pub enum GrantScopeKind {
        /// [`GrantScope::Once`].
        Once => "once",
        /// [`GrantScope::Run`].
        Run => "run",
        /// [`GrantScope::Permanent`].
        Permanent => "permanent",
    }
}

/// The resource a grant covers (spec 07 §11.1). Serialised in the closed form of §11.6
/// (`{"kind":"origin","origin":"https://api.linear.app","methods":["POST"]}`): an absent optional field
/// and an explicit `null` are different, and `null` or an unknown field is a decode error.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum GrantConstraint {
    /// AllowOnce: the exact call digest.
    CallDigest([u8; 32]),
    /// An origin, optionally restricted to methods and to one credential.
    Origin {
        /// The normalised origin.
        origin: String,
        /// `None` = any method; `Some` = these upper-case methods.
        methods: Option<BTreeSet<String>>,
        /// `None` matches only calls without a handle.
        handle: Option<String>,
    },
    /// A credential filled into a frame of this origin.
    HandleAtOrigin {
        /// The vault handle.
        handle: String,
        /// The frame origin.
        origin: String,
    },
    /// The `workspace_exec` interpreter (always `sh`).
    Binary {
        /// The binary name.
        name: String,
    },
    /// One exact path.
    Path {
        /// The path.
        path: String,
    },
    /// A directory and everything below it.
    PathPrefix {
        /// The directory.
        dir: String,
    },
    /// One memory scope.
    MemoryScope {
        /// The scope.
        scope: String,
    },
    /// One schedule operation.
    ScheduleOp {
        /// The operation.
        op: ScheduleOp,
    },
    /// Actions whose resource is `Workspace`; for a `SoftBudget` grant, any action (§11.3).
    AnyResource,
}

impl GrantConstraint {
    /// The kind names of the serde form, in declaration order (`grants.resource_constraint->>'kind'`).
    pub const KINDS: &'static [&'static str] = &[
        "call_digest",
        "origin",
        "handle_at_origin",
        "binary",
        "path",
        "path_prefix",
        "memory_scope",
        "schedule_op",
        "any_resource",
    ];

    /// The `kind` of the serde form.
    pub const fn kind(&self) -> &'static str {
        match self {
            GrantConstraint::CallDigest(_) => "call_digest",
            GrantConstraint::Origin { .. } => "origin",
            GrantConstraint::HandleAtOrigin { .. } => "handle_at_origin",
            GrantConstraint::Binary { .. } => "binary",
            GrantConstraint::Path { .. } => "path",
            GrantConstraint::PathPrefix { .. } => "path_prefix",
            GrantConstraint::MemoryScope { .. } => "memory_scope",
            GrantConstraint::ScheduleOp { .. } => "schedule_op",
            GrantConstraint::AnyResource => "any_resource",
        }
    }

    /// The JSON value of the serde form, as canon input (`Json` field 7 of [`grant_digest`], whose encoding
    /// sorts keys). Its key order follows serde_json's `preserve_order` feature, so text is written through
    /// [`Serialize`], whose order is fixed.
    pub fn to_json(&self) -> serde_json::Value {
        let mut map = serde_json::Map::new();
        map.insert("kind".into(), self.kind().into());
        let mut put = |k: &str, v: serde_json::Value| {
            map.insert(k.to_owned(), v);
        };
        match self {
            GrantConstraint::CallDigest(d) => put("digest", crate::hex::encode(d).into()),
            GrantConstraint::Origin {
                origin,
                methods,
                handle,
            } => {
                put("origin", origin.as_str().into());
                if let Some(m) = methods {
                    put("methods", m.iter().map(String::as_str).collect());
                }
                if let Some(h) = handle {
                    put("handle", h.as_str().into());
                }
            }
            GrantConstraint::HandleAtOrigin { handle, origin } => {
                put("handle", handle.as_str().into());
                put("origin", origin.as_str().into());
            }
            GrantConstraint::Binary { name } => put("name", name.as_str().into()),
            GrantConstraint::Path { path } => put("path", path.as_str().into()),
            GrantConstraint::PathPrefix { dir } => put("dir", dir.as_str().into()),
            GrantConstraint::MemoryScope { scope } => put("scope", scope.as_str().into()),
            GrantConstraint::ScheduleOp { op } => put("op", op.as_str().into()),
            GrantConstraint::AnyResource => {}
        }
        serde_json::Value::Object(map)
    }
}

/// The wire form of [`GrantConstraint`] (spec 07 §11.6).
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum ConstraintRepr {
    CallDigest {
        digest: String,
    },
    Origin {
        origin: String,
        #[serde(default, deserialize_with = "present")]
        methods: Option<BTreeSet<String>>,
        #[serde(default, deserialize_with = "present")]
        handle: Option<String>,
    },
    HandleAtOrigin {
        handle: String,
        origin: String,
    },
    Binary {
        name: String,
    },
    Path {
        path: String,
    },
    PathPrefix {
        dir: String,
    },
    MemoryScope {
        scope: String,
    },
    ScheduleOp {
        op: ScheduleOp,
    },
    AnyResource {},
}

/// An optional field that, when present, must not be `null` (spec 07 §11.6).
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(d: D) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

/// The serialised form of [`GrantConstraint`] (spec 07 §11.6): `kind` first, then the fields in the order
/// of §11.6's examples, written in this order whatever serde_json's features are (a `serde_json::Map`
/// would sort its keys, or keep insertion order under `preserve_order`, which cedar-policy-core enables).
#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum ConstraintOut<'a> {
    CallDigest {
        digest: String,
    },
    Origin {
        origin: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        methods: Option<&'a BTreeSet<String>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        handle: Option<&'a str>,
    },
    HandleAtOrigin {
        handle: &'a str,
        origin: &'a str,
    },
    Binary {
        name: &'a str,
    },
    Path {
        path: &'a str,
    },
    PathPrefix {
        dir: &'a str,
    },
    MemoryScope {
        scope: &'a str,
    },
    ScheduleOp {
        op: &'static str,
    },
    AnyResource,
}

impl<'a> From<&'a GrantConstraint> for ConstraintOut<'a> {
    fn from(c: &'a GrantConstraint) -> Self {
        match c {
            GrantConstraint::CallDigest(d) => ConstraintOut::CallDigest {
                digest: crate::hex::encode(d),
            },
            GrantConstraint::Origin {
                origin,
                methods,
                handle,
            } => ConstraintOut::Origin {
                origin,
                methods: methods.as_ref(),
                handle: handle.as_deref(),
            },
            GrantConstraint::HandleAtOrigin { handle, origin } => {
                ConstraintOut::HandleAtOrigin { handle, origin }
            }
            GrantConstraint::Binary { name } => ConstraintOut::Binary { name },
            GrantConstraint::Path { path } => ConstraintOut::Path { path },
            GrantConstraint::PathPrefix { dir } => ConstraintOut::PathPrefix { dir },
            GrantConstraint::MemoryScope { scope } => ConstraintOut::MemoryScope { scope },
            GrantConstraint::ScheduleOp { op } => ConstraintOut::ScheduleOp { op: op.as_str() },
            GrantConstraint::AnyResource => ConstraintOut::AnyResource,
        }
    }
}

impl Serialize for GrantConstraint {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        ConstraintOut::from(self).serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for GrantConstraint {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(match ConstraintRepr::deserialize(deserializer)? {
            ConstraintRepr::CallDigest { digest } => {
                GrantConstraint::CallDigest(crate::hex::decode32(&digest).ok_or_else(|| {
                    serde::de::Error::custom("digest: expected 64 lowercase hex digits")
                })?)
            }
            ConstraintRepr::Origin {
                origin,
                methods,
                handle,
            } => GrantConstraint::Origin {
                origin,
                methods,
                handle,
            },
            ConstraintRepr::HandleAtOrigin { handle, origin } => {
                GrantConstraint::HandleAtOrigin { handle, origin }
            }
            ConstraintRepr::Binary { name } => GrantConstraint::Binary { name },
            ConstraintRepr::Path { path } => GrantConstraint::Path { path },
            ConstraintRepr::PathPrefix { dir } => GrantConstraint::PathPrefix { dir },
            ConstraintRepr::MemoryScope { scope } => GrantConstraint::MemoryScope { scope },
            ConstraintRepr::ScheduleOp { op } => GrantConstraint::ScheduleOp { op },
            ConstraintRepr::AnyResource {} => GrantConstraint::AnyResource,
        })
    }
}

/// One grant (spec 07 §11.1), stored in `daromadar.grants` (spec 13) in the lossless form of §11.6.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grant {
    /// The grant's id.
    pub id: GrantId,
    /// The workspace.
    pub workspace_id: WorkspaceId,
    /// Owner the grant applies to (the run's actor).
    pub actor_id: ActorId,
    /// Once, run or permanent.
    pub scope: GrantScope,
    /// The obligation it discharges: RuleAsk{rule_id} | TaintStepUp | SoftBudget.
    pub obligation: ObligationKind,
    /// The action (skipped by matching for SoftBudget, §11.3).
    pub action: PolicyAction,
    /// The resource it covers.
    pub constraint: GrantConstraint,
    /// SoftBudget only: the threshold it covers.
    pub soft_threshold: Option<u64>,
    /// TaintStepUp only: the run's taint when the grant was made.
    pub taint_snapshot: Option<TaintSet>,
    /// `Some(1)` for AllowOnce (0 once consumed), `None` otherwise.
    pub uses_remaining: Option<u32>,
    /// The approval whose decision created it.
    pub created_from_approval: ApprovalId,
    /// The deciding owner.
    pub created_by: ActorId,
    /// Creation time.
    pub created_at_ms: i64,
    /// Expiry, if any (permanent grants: `grants.permanent_ttl`).
    pub expires_at_ms: Option<i64>,
    /// Revocation time, if revoked.
    pub revoked_at_ms: Option<i64>,
    /// The hash of the policy when it was created.
    pub policy_hash_at_creation: PolicyHash,
}

/// `grant_digest` = `canon::digest` with domain `daromadar.grant.v1` over the immutable fields of a grant
/// (spec 07 §11.6). Mutable fields (`uses_remaining`, revocation) are not covered; tag 14 `max_uses` is
/// `Some(1)` iff the scope is once.
///
/// # Errors
///
/// [`CanonError::TooLarge`] when the encoding exceeds `canon::MAX_LEN`.
pub fn grant_digest(g: &Grant) -> Result<[u8; 32], CanonError> {
    grant_encoding(g).map(|bytes| canon::sha256(&bytes))
}

/// The canon bytes that [`grant_digest`] hashes.
pub(crate) fn grant_encoding(g: &Grant) -> Result<Vec<u8>, CanonError> {
    let constraint = g.constraint.to_json();
    let taint = g.taint_snapshot.map(|t| Value::U32(u32::from(t.bits())));
    let mut e = Encoder::new(GRANT_DIGEST_DOMAIN)?;
    e.field(1, g.workspace_id.to_canon())?
        .field(2, g.actor_id.to_canon())?
        .field(3, Value::Str(g.obligation.as_str()))?
        .opt_field(4, g.obligation.rule_id().map(Value::Str))?
        .field(5, Value::Str(g.action.cedar_name()))?
        .field(6, Value::Str(g.constraint.kind()))?
        .field(7, Value::Json(&constraint))?
        .field(8, Value::Str(g.scope.kind().as_str()))?
        .opt_field(9, g.scope.run_id().map(RunId::to_canon))?
        .field(10, Value::I64(g.created_at_ms))?
        .opt_field(11, g.expires_at_ms.map(Value::I64))?
        .opt_field(12, taint)?
        .opt_field(13, g.soft_threshold.map(Value::U64))?
        .opt_field(
            14,
            matches!(g.scope, GrantScope::Once { .. }).then_some(Value::U32(1)),
        )?
        .field(15, g.id.to_canon())?
        .field(16, g.created_by.to_canon())?
        .field(17, g.created_from_approval.to_canon())?
        .opt_field(18, g.scope.once_call_id().map(CallId::to_canon))?;
    Ok(e.finish())
}

/// The candidates query of one evaluation (spec 07 §11.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GrantQuery {
    /// The run's workspace.
    pub workspace_id: WorkspaceId,
    /// The run's actor.
    pub actor_id: ActorId,
    /// The run.
    pub run_id: RunId,
    /// The call's action.
    pub action: PolicyAction,
    /// The current time (expiry is `now_ms < expires_at_ms`).
    pub now_ms: i64,
}

/// What `GrantStore::list` returns, for `daromadar grants list` and `GET /api/v1/grants` (spec 09).
/// Results are newest first (`created_at_ms`, then `grant_id`, descending).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GrantFilter {
    /// The workspace.
    pub workspace_id: WorkspaceId,
    /// Only grants of this scope (`--permanent`, `?scope=`).
    pub scope: Option<GrantScopeKind>,
    /// Only grants of this run (`--run`, `?run_id=`).
    pub run_id: Option<RunId>,
    /// Include revoked grants (`--all`, `?include_revoked=`).
    pub include_revoked: bool,
    /// At most this many grants.
    pub limit: u32,
}

/// The grant store (spec 07 §11.5). Implemented by [`MemGrantStore`](crate::mem::MemGrantStore) and by
/// `daromadar-store-pg`; both pass `assert_grant_store_contract!` (feature `test-util`).
/// Both are constructed with an `Arc<dyn ControlMacKey>` (§9.5).
#[async_trait::async_trait]
pub trait GrantStore: Send + Sync {
    /// Computes grant_digest and control_mac (§9.5); KeyUnavailable while the vault is sealed.
    async fn insert(&self, grants: &[Grant]) -> Result<(), StoreError>;
    /// Unrevoked, unexpired grants for (workspace, actor, action) that are Permanent or scoped to run_id,
    /// plus SoftBudget grants of the run for any action — only those whose control MAC verifies (§9.5).
    /// While the vault is sealed: Ok(empty).
    async fn candidates(&self, q: &GrantQuery) -> Result<Vec<Grant>, StoreError>;
    /// Atomically decrements uses_remaining 1 → 0 for every id; fails without change if any is already 0.
    /// Each id must be a once grant whose `call_id` equals `call`; otherwise it fails without change.
    async fn consume_once(
        &self,
        ids: &[GrantId],
        call: CallId,
        now_ms: i64,
    ) -> Result<(), ConsumeError>;
    /// Revokes a grant; `Ok(false)` when it was already revoked, `NotFound` when it does not exist.
    /// Works while the vault is sealed (it only removes authority).
    async fn revoke(
        &self,
        id: GrantId,
        by: ActorId,
        reason: &str,
        now_ms: i64,
    ) -> Result<bool, StoreError>;
    /// The grants of a workspace for display (no MAC filtering; an undecodable row is skipped).
    async fn list(&self, filter: &GrantFilter) -> Result<Vec<Grant>, StoreError>;
}

/// `daromadar.toml [grants]` (key owned by spec 07 §11.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GrantConfig {
    /// Expiry of AlwaysAllowScoped grants; `"0"` = no expiry. Default `"90d"`.
    pub permanent_ttl: DurationMs,
}

impl Default for GrantConfig {
    fn default() -> Self {
        GrantConfig {
            permanent_ttl: DurationMs::from_ms(90 * 24 * 3_600_000),
        }
    }
}

impl GrantConfig {
    /// `expires_at_ms` of a permanent grant created at `now_ms`; `None` when `permanent_ttl` is `"0"`.
    pub fn permanent_expiry(&self, now_ms: i64) -> Option<i64> {
        if self.permanent_ttl.is_zero() {
            None
        } else {
            let ttl = i64::try_from(self.permanent_ttl.as_ms()).unwrap_or(i64::MAX);
            Some(now_ms.saturating_add(ttl))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uuid(n: u64) -> uuid::Uuid {
        format!("0190a0a0-0000-7000-8000-{n:012x}").parse().unwrap()
    }

    fn hex_file(text: &str) -> Vec<u8> {
        let hex: String = text
            .lines()
            .filter(|l| !l.starts_with('#'))
            .collect::<String>()
            .to_ascii_lowercase();
        (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect()
    }

    fn sha_line(text: &str) -> String {
        text.lines()
            .find_map(|l| l.strip_prefix("# sha256 "))
            .unwrap()
            .trim()
            .to_owned()
    }

    /// The GD1 grant of spec 07 §11.6.
    pub(crate) fn gd1() -> Grant {
        Grant {
            id: GrantId::from_uuid(uuid(3)),
            workspace_id: WorkspaceId::from_uuid(uuid(1)),
            actor_id: ActorId::from_uuid(uuid(2)),
            scope: GrantScope::Permanent,
            obligation: ObligationKind::RuleAsk {
                rule_id: "bal-http-mutate".into(),
            },
            action: PolicyAction::HttpMutate,
            constraint: GrantConstraint::Origin {
                origin: "https://api.linear.app".into(),
                methods: Some(BTreeSet::from(["POST".to_owned()])),
                handle: None,
            },
            soft_threshold: None,
            taint_snapshot: None,
            uses_remaining: None,
            created_from_approval: ApprovalId::from_uuid(uuid(4)),
            created_by: ActorId::from_uuid(uuid(2)),
            created_at_ms: 1_767_225_600_000,
            expires_at_ms: Some(1_775_001_600_000),
            revoked_at_ms: None,
            policy_hash_at_creation: PolicyHash([0; 32]),
        }
    }

    /// The GD2 grant of spec 07 §11.6.
    fn gd2() -> Grant {
        let digest = crate::hex::decode32(
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        )
        .unwrap();
        Grant {
            scope: GrantScope::Once {
                run_id: RunId::from_uuid(uuid(5)),
                call_id: CallId::from_uuid(uuid(6)),
            },
            constraint: GrantConstraint::CallDigest(digest),
            expires_at_ms: None,
            uses_remaining: Some(1),
            ..gd1()
        }
    }

    fn encoding(g: &Grant) -> Vec<u8> {
        grant_encoding(g).unwrap()
    }

    #[test]
    fn grant_digest_vector_gd1() {
        let text = include_str!("../testdata/grant_digest/gd1.hex");
        let bytes = hex_file(text);
        assert_eq!(bytes.len(), 324);
        assert_eq!(encoding(&gd1()), bytes);
        let digest = grant_digest(&gd1()).unwrap();
        assert_eq!(crate::hex::encode(&canon::sha256(&bytes)), sha_line(text));
        assert_eq!(crate::hex::encode(&digest), sha_line(text));
        assert_eq!(
            crate::hex::encode(&digest),
            "1bc675136813a5f3deb23900d82ede3d62131114e17241d8d7f8844f1f54928c"
        );
    }

    #[test]
    fn grant_digest_vector_gd2() {
        let text = include_str!("../testdata/grant_digest/gd2.hex");
        let bytes = hex_file(text);
        assert_eq!(bytes.len(), 384);
        assert_eq!(encoding(&gd2()), bytes);
        assert_eq!(
            crate::hex::encode(&grant_digest(&gd2()).unwrap()),
            "c7929e639219b6343c7295f6fa317a44458ae42ac232d5ae8bb8220855254e40"
        );
        assert_eq!(sha_line(text), crate::hex::encode(&canon::sha256(&bytes)));
    }

    #[test]
    fn grant_digest_covers_immutable_fields_only() {
        let base = grant_digest(&gd1()).unwrap();
        let changed: Vec<Grant> = vec![
            Grant {
                workspace_id: WorkspaceId::from_uuid(uuid(9)),
                ..gd1()
            },
            Grant {
                actor_id: ActorId::from_uuid(uuid(9)),
                ..gd1()
            },
            Grant {
                obligation: ObligationKind::RuleAsk {
                    rule_id: "other".into(),
                },
                ..gd1()
            },
            Grant {
                action: PolicyAction::HttpGet,
                ..gd1()
            },
            Grant {
                constraint: GrantConstraint::Origin {
                    origin: "https://b.test".into(),
                    methods: None,
                    handle: None,
                },
                ..gd1()
            },
            Grant {
                scope: GrantScope::Run {
                    run_id: RunId::from_uuid(uuid(5)),
                },
                ..gd1()
            },
            Grant {
                created_at_ms: 1,
                ..gd1()
            },
            Grant {
                expires_at_ms: None,
                ..gd1()
            },
            Grant {
                obligation: ObligationKind::TaintStepUp,
                taint_snapshot: Some(TaintSet::WEB),
                ..gd1()
            },
            Grant {
                obligation: ObligationKind::SoftBudget,
                soft_threshold: Some(5),
                ..gd1()
            },
            Grant {
                id: GrantId::from_uuid(uuid(9)),
                ..gd1()
            },
            Grant {
                created_by: ActorId::from_uuid(uuid(9)),
                ..gd1()
            },
            Grant {
                created_from_approval: ApprovalId::from_uuid(uuid(9)),
                ..gd1()
            },
        ];
        for (i, g) in changed.iter().enumerate() {
            assert_ne!(grant_digest(g).unwrap(), base, "case {i}");
        }
        // Mutable fields and the creation policy hash are not covered.
        let same = Grant {
            uses_remaining: Some(0),
            revoked_at_ms: Some(5),
            policy_hash_at_creation: PolicyHash([7; 32]),
            ..gd1()
        };
        assert_eq!(grant_digest(&same).unwrap(), base);
        // The once call id is covered (tag 18).
        let other_call = Grant {
            scope: GrantScope::Once {
                run_id: RunId::from_uuid(uuid(5)),
                call_id: CallId::from_uuid(uuid(7)),
            },
            ..gd2()
        };
        assert_ne!(
            grant_digest(&other_call).unwrap(),
            grant_digest(&gd2()).unwrap()
        );
        // Method order is irrelevant (a set, serialised sorted).
        let a = Grant {
            constraint: GrantConstraint::Origin {
                origin: "https://a.test".into(),
                methods: Some(BTreeSet::from(["PUT".to_owned(), "POST".to_owned()])),
                handle: None,
            },
            ..gd1()
        };
        let b = Grant {
            constraint: GrantConstraint::Origin {
                origin: "https://a.test".into(),
                methods: Some(BTreeSet::from(["POST".to_owned(), "PUT".to_owned()])),
                handle: None,
            },
            ..gd1()
        };
        assert_eq!(grant_digest(&a).unwrap(), grant_digest(&b).unwrap());
    }

    fn every_constraint() -> Vec<(GrantConstraint, &'static str)> {
        vec![
            (
                GrantConstraint::CallDigest([0xab; 32]),
                r#"{"kind":"call_digest","digest":"abababababababababababababababababababababababababababababababab"}"#,
            ),
            (
                GrantConstraint::Origin {
                    origin: "https://api.linear.app".into(),
                    methods: Some(BTreeSet::from(["PUT".to_owned(), "POST".to_owned()])),
                    handle: None,
                },
                r#"{"kind":"origin","origin":"https://api.linear.app","methods":["POST","PUT"]}"#,
            ),
            (
                GrantConstraint::Origin {
                    origin: "https://api.github.com".into(),
                    methods: None,
                    handle: Some("vault://gh/token".into()),
                },
                r#"{"kind":"origin","origin":"https://api.github.com","handle":"vault://gh/token"}"#,
            ),
            (
                GrantConstraint::Origin {
                    origin: "https://api.github.com".into(),
                    methods: Some(BTreeSet::from(["GET".to_owned()])),
                    handle: Some("vault://gh/token".into()),
                },
                r#"{"kind":"origin","origin":"https://api.github.com","methods":["GET"],"handle":"vault://gh/token"}"#,
            ),
            (
                GrantConstraint::HandleAtOrigin {
                    handle: "vault://gh/login".into(),
                    origin: "https://github.com".into(),
                },
                r#"{"kind":"handle_at_origin","handle":"vault://gh/login","origin":"https://github.com"}"#,
            ),
            (
                GrantConstraint::Binary { name: "sh".into() },
                r#"{"kind":"binary","name":"sh"}"#,
            ),
            (
                GrantConstraint::Path {
                    path: "/workspace/notes.md".into(),
                },
                r#"{"kind":"path","path":"/workspace/notes.md"}"#,
            ),
            (
                GrantConstraint::PathPrefix {
                    dir: "/workspace/src".into(),
                },
                r#"{"kind":"path_prefix","dir":"/workspace/src"}"#,
            ),
            (
                GrantConstraint::MemoryScope {
                    scope: "main".into(),
                },
                r#"{"kind":"memory_scope","scope":"main"}"#,
            ),
            (
                GrantConstraint::ScheduleOp {
                    op: ScheduleOp::Cancel,
                },
                r#"{"kind":"schedule_op","op":"cancel"}"#,
            ),
            (GrantConstraint::AnyResource, r#"{"kind":"any_resource"}"#),
        ]
    }

    /// The text form is fixed (kind first, §11.6's field order) whatever serde_json's features are; run
    /// with `--features serde_json/preserve_order` too. `to_json()`, the canon input, holds the same value.
    #[test]
    fn grant_constraint_json_roundtrip() {
        let mut kinds = Vec::new();
        for (c, json) in every_constraint() {
            assert_eq!(serde_json::to_string(&c).unwrap(), json);
            assert_eq!(serde_json::from_str::<GrantConstraint>(json).unwrap(), c);
            assert_eq!(serde_json::to_value(&c).unwrap(), c.to_json(), "{json}");
            if kinds.last() != Some(&c.kind()) {
                kinds.push(c.kind());
            }
        }
        assert_eq!(kinds, GrantConstraint::KINDS);
    }

    #[test]
    fn grant_constraint_decode_errors() {
        for bad in [
            r#"{"kind":"origin","origin":"https://a.test","methods":null}"#,
            r#"{"kind":"origin","origin":"https://a.test","handle":null}"#,
            r#"{"kind":"origin"}"#,
            r#"{"kind":"any_resource","x":1}"#,
            r#"{"kind":"binary","name":"sh","extra":true}"#,
            r#"{"kind":"call_digest","digest":"AB"}"#,
            r#"{"kind":"call_digest","digest":"ABABABABABABABABABABABABABABABABABABABABABABABABABABABABABABABAB"}"#,
            r#"{"kind":"schedule_op","op":"pause"}"#,
            r#"{"kind":"resource_kind"}"#,
            r#"{"origin":"https://a.test"}"#,
            r#"[]"#,
        ] {
            assert!(
                serde_json::from_str::<GrantConstraint>(bad).is_err(),
                "{bad}"
            );
        }
        // methods present but empty decodes (rejected at creation, spec 07 §11.6, not by the decoder).
        let empty: GrantConstraint =
            serde_json::from_str(r#"{"kind":"origin","origin":"https://a.test","methods":[]}"#)
                .unwrap();
        assert_eq!(
            empty,
            GrantConstraint::Origin {
                origin: "https://a.test".into(),
                methods: Some(BTreeSet::new()),
                handle: None
            }
        );
    }

    #[test]
    fn scope_helpers_and_config() {
        let run = RunId::from_uuid(uuid(5));
        let call = CallId::from_uuid(uuid(6));
        let once = GrantScope::Once {
            run_id: run,
            call_id: call,
        };
        assert_eq!(
            (once.kind(), once.run_id(), once.once_call_id()),
            (GrantScopeKind::Once, Some(run), Some(call))
        );
        let r = GrantScope::Run { run_id: run };
        assert_eq!(
            (r.kind(), r.run_id(), r.once_call_id()),
            (GrantScopeKind::Run, Some(run), None)
        );
        let p = GrantScope::Permanent;
        assert_eq!(
            (p.kind(), p.run_id(), p.once_call_id()),
            (GrantScopeKind::Permanent, None, None)
        );
        assert_eq!(GrantScopeKind::NAMES, ["once", "run", "permanent"]);

        let cfg = GrantConfig::default();
        assert_eq!(cfg.permanent_ttl.as_ms(), 7_776_000_000);
        assert_eq!(
            cfg.permanent_expiry(1_767_225_600_000),
            Some(1_775_001_600_000)
        );
        let none: GrantConfig = serde_json::from_str(r#"{"permanent_ttl":"0"}"#).unwrap();
        assert_eq!(none.permanent_expiry(5), None);
        let defaulted: GrantConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(defaulted, cfg);
        assert!(serde_json::from_str::<GrantConfig>(r#"{"ttl":"1d"}"#).is_err());
    }
}
