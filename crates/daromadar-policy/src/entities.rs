//! Cedar entities and the request (spec 07 §4.2, §4.3): from a [`PolicyRequest`] to a schema-checked
//! `cedar_policy::Request` and its `Entities`.
//!
//! Rule 1 of §4.3: the entities are exactly `Workspace::"<ws>"`, `Actor::"<actor>"` (parent Workspace),
//! `Run::"<run>"` (parents Actor and Workspace) and the resource entity, for `Origin` with its parent
//! `Host::"<host>"`, built with schema checking. Rule 3: any construction or validation error is
//! `Deny(InvalidRequest)`, never a retry with fewer attributes; the error detail is one of the fixed texts here,
//! never a runtime value (spec 14 INV-02). Rule 4: values come only from the normalised binding and daemon
//! state.

use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::str::FromStr;
use std::sync::OnceLock;

use cedar_policy::{
    Entities, Entity, EntityId, EntityTypeName, EntityUid, Request, RestrictedExpression, Schema,
};

use crate::action::PolicyAction;
use crate::context::build_context;
use crate::request::{EvalInput, HandleView, NormOrigin, ResourceBinding};

/// The kind of every actor in v1 (`Actor.kind`).
pub const ACTOR_KIND_OWNER: &str = "owner";

/// The resource id of a schedule that does not exist yet (`Schedule::"new"`, spec 07 §4.2).
pub const NEW_SCHEDULE_ID: &str = "new";

/// The container's workspace root (spec 16 §9.5, spec 06): every workspace path equals it or lies below it.
pub const WORKSPACE_ROOT: &str = "/workspace";

/// The interpreter of every `workspace_exec` call in v1 (spec 07 §4.2).
pub const EXEC_INTERPRETER: &str = "sh";

/// The longest `url_path` fact, in characters (spec 07 §4.4).
pub const MAX_URL_PATH_CHARS: usize = 2048;

/// The fixed details of `Deny(InvalidRequest)`.
pub(crate) mod detail {
    pub(crate) const MISMATCH: &str = "the resource binding does not fit the action";
    pub(crate) const TYPES: &str = "the schema's entity types are unavailable";
    pub(crate) const HANDLE: &str = "the vault handle is not a valid handle";
    pub(crate) const PATH: &str = "the workspace path is not normalised under /workspace";
    pub(crate) const OP: &str = "the workspace tool does not fit the action";
    pub(crate) const METHOD: &str = "the HTTP method is not an upper-case token";
    pub(crate) const INTERPRETER: &str = "the exec interpreter is not sh";
    pub(crate) const ENTITY: &str = "an entity does not conform to the schema";
    pub(crate) const CONTEXT: &str = "the context could not be built";
    pub(crate) const REQUEST: &str = "the request does not conform to the schema";
}

/// The entity type names of the schema, parsed once.
struct Types {
    workspace: EntityTypeName,
    actor: EntityTypeName,
    run: EntityTypeName,
    host: EntityTypeName,
    origin: EntityTypeName,
    path: EntityTypeName,
    binary: EntityTypeName,
    vault_handle: EntityTypeName,
    memory_scope: EntityTypeName,
    schedule: EntityTypeName,
    action: EntityTypeName,
}

fn types() -> Option<&'static Types> {
    static TYPES: OnceLock<Option<Types>> = OnceLock::new();
    TYPES
        .get_or_init(|| {
            let t = |name: &str| EntityTypeName::from_str(&format!("Daromadar::{name}")).ok();
            Some(Types {
                workspace: t("Workspace")?,
                actor: t("Actor")?,
                run: t("Run")?,
                host: t("Host")?,
                origin: t("Origin")?,
                path: t("Path")?,
                binary: t("Binary")?,
                vault_handle: t("VaultHandle")?,
                memory_scope: t("MemoryScope")?,
                schedule: t("Schedule")?,
                action: t("Action")?,
            })
        })
        .as_ref()
}

fn uid(ty: &EntityTypeName, id: &str) -> EntityUid {
    EntityUid::from_type_name_and_id(ty.clone(), EntityId::new(id))
}

/// Whether the binding variant is the one table §4.2 gives the action.
pub(crate) fn binding_fits(action: PolicyAction, b: &ResourceBinding) -> bool {
    use PolicyAction::*;
    match b {
        ResourceBinding::Memory { .. } => matches!(action, MemoryRead | MemoryWrite),
        ResourceBinding::Workspace { .. } => {
            matches!(action, VaultList | Interact | ArtifactRead | ScheduleRead)
                || is_dev_effect(action)
        }
        ResourceBinding::Web { .. } => {
            matches!(action, HttpGet | HttpMutate | BrowserRead | BrowserInteract)
        }
        ResourceBinding::SecretFill { .. } => action == BrowserSecretFill,
        ResourceBinding::Exec { .. } => action == WorkspaceExec,
        ResourceBinding::File { .. } => matches!(action, WorkspaceRead | WorkspaceWrite),
        ResourceBinding::Schedule { .. } => action == ScheduleManage,
        ResourceBinding::Connection { .. } => action == EgressConnect,
    }
}

#[cfg(any(test, feature = "dev-tools"))]
fn is_dev_effect(action: PolicyAction) -> bool {
    action == PolicyAction::DevEffect
}

#[cfg(not(any(test, feature = "dev-tools")))]
fn is_dev_effect(_action: PolicyAction) -> bool {
    false
}

/// `^vault://[a-z0-9][a-z0-9_-]{0,62}/[a-z0-9][a-z0-9_.-]{0,126}$` (the handle rule of spec 04, brief §4),
/// with `namespace` and `key` equal to the handle's parts.
pub(crate) fn handle_ok(h: &HandleView) -> bool {
    let Some(rest) = h.handle.strip_prefix("vault://") else {
        return false;
    };
    let Some((ns, key)) = rest.split_once('/') else {
        return false;
    };
    let part = |s: &str, max: usize, extra: &[u8]| {
        let first_ok = s
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
        first_ok
            && s.len() <= max
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || extra.contains(&b))
    };
    part(ns, 63, b"_-") && part(key, 127, b"_.-") && h.namespace == ns && h.key == key
}

/// Absolute, lexically normal (no empty, `.` or `..` component, no trailing `/`), equal to `/workspace` or
/// below it, no NUL (spec 07 §4.4, spec 16 §9.5).
pub(crate) fn path_ok(path: &str) -> bool {
    let under = path == WORKSPACE_ROOT
        || path
            .strip_prefix(WORKSPACE_ROOT)
            .is_some_and(|rest| rest.starts_with('/'));
    under
        && !path.contains('\0')
        && path
            .split('/')
            .skip(1)
            .all(|c| !c.is_empty() && c != "." && c != "..")
}

/// An upper-case ASCII token of 1 to 16 letters (spec 07 §4.4, the method pattern of §6.3).
pub(crate) fn method_ok(m: &str) -> bool {
    (1..=16).contains(&m.len()) && m.bytes().all(|b| b.is_ascii_uppercase())
}

/// IPv4-mapped IPv6 → IPv4 (spec 07 §4.4).
pub(crate) fn normalise_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 => v4,
    }
}

fn check_binding(b: &ResourceBinding) -> Result<(), &'static str> {
    match b {
        ResourceBinding::Web {
            method,
            vault_handle,
            ..
        } => {
            if method.as_deref().is_some_and(|m| !method_ok(m)) {
                return Err(detail::METHOD);
            }
            if vault_handle.as_ref().is_some_and(|h| !handle_ok(h)) {
                return Err(detail::HANDLE);
            }
        }
        ResourceBinding::Connection { method, .. } => {
            if method.as_deref().is_some_and(|m| !method_ok(m)) {
                return Err(detail::METHOD);
            }
        }
        ResourceBinding::SecretFill { handle, .. } => {
            if !handle_ok(handle) {
                return Err(detail::HANDLE);
            }
        }
        ResourceBinding::Exec { interpreter } => {
            if *interpreter != EXEC_INTERPRETER {
                return Err(detail::INTERPRETER);
            }
        }
        ResourceBinding::File { path } => {
            if !path_ok(path) {
                return Err(detail::PATH);
            }
        }
        ResourceBinding::Memory { .. }
        | ResourceBinding::Workspace { .. }
        | ResourceBinding::Schedule { .. } => {}
    }
    Ok(())
}

fn entity(
    uid: EntityUid,
    attrs: Vec<(&str, RestrictedExpression)>,
    parents: Vec<EntityUid>,
) -> Result<Entity, &'static str> {
    let attrs: HashMap<String, RestrictedExpression> =
        attrs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect();
    let parents: HashSet<EntityUid> = parents.into_iter().collect();
    Entity::new(uid, attrs, parents).map_err(|_| detail::ENTITY)
}

fn long(n: u64) -> RestrictedExpression {
    RestrictedExpression::new_long(i64::try_from(n).unwrap_or(i64::MAX))
}

fn origin_entities(
    t: &Types,
    origin: &NormOrigin,
) -> Result<(EntityUid, Vec<Entity>), &'static str> {
    let host = uid(&t.host, origin.host());
    let resource = uid(&t.origin, origin.as_str());
    let origin_entity = entity(
        resource.clone(),
        vec![
            (
                "scheme",
                RestrictedExpression::new_string(origin.scheme().to_owned()),
            ),
            (
                "host",
                RestrictedExpression::new_string(origin.host().to_owned()),
            ),
            ("port", long(u64::from(origin.port()))),
        ],
        vec![host.clone()],
    )?;
    Ok((
        resource,
        vec![origin_entity, Entity::new_no_attrs(host, HashSet::new())],
    ))
}

/// The resource uid and the resource's own entities (none for `Workspace`, which is always present).
fn resource_entities(
    t: &Types,
    workspace: &EntityUid,
    b: &ResourceBinding,
) -> Result<(EntityUid, Vec<Entity>), &'static str> {
    match b {
        ResourceBinding::Memory {
            scope, quarantine, ..
        } => {
            let id = uid(&t.memory_scope, scope);
            let e = entity(
                id.clone(),
                vec![("quarantine", RestrictedExpression::new_bool(*quarantine))],
                vec![],
            )?;
            Ok((id, vec![e]))
        }
        ResourceBinding::Workspace { .. } => Ok((workspace.clone(), vec![])),
        ResourceBinding::Web { origin, .. } | ResourceBinding::Connection { origin, .. } => {
            origin_entities(t, origin)
        }
        ResourceBinding::SecretFill { handle, .. } => {
            let id = uid(&t.vault_handle, &handle.handle);
            let pins = RestrictedExpression::new_set(
                handle
                    .pins
                    .iter()
                    .map(|p| RestrictedExpression::new_string(p.clone())),
            );
            let e = entity(
                id.clone(),
                vec![
                    (
                        "namespace",
                        RestrictedExpression::new_string(handle.namespace.clone()),
                    ),
                    ("key", RestrictedExpression::new_string(handle.key.clone())),
                    (
                        "kind",
                        RestrictedExpression::new_string(handle.kind.clone()),
                    ),
                    ("pins", pins),
                ],
                vec![],
            )?;
            Ok((id, vec![e]))
        }
        ResourceBinding::Exec { interpreter } => {
            let id = uid(&t.binary, interpreter);
            let e = entity(
                id.clone(),
                vec![(
                    "name",
                    RestrictedExpression::new_string((*interpreter).to_owned()),
                )],
                vec![],
            )?;
            Ok((id, vec![e]))
        }
        ResourceBinding::File { path } => {
            let id = uid(&t.path, path);
            let e = entity(
                id.clone(),
                vec![("path", RestrictedExpression::new_string(path.clone()))],
                vec![],
            )?;
            Ok((id, vec![e]))
        }
        ResourceBinding::Schedule {
            schedule_id,
            agent_created,
            ..
        } => {
            let id = uid(
                &t.schedule,
                schedule_id.as_deref().unwrap_or(NEW_SCHEDULE_ID),
            );
            let e = entity(
                id.clone(),
                vec![(
                    "agent_created",
                    RestrictedExpression::new_bool(*agent_created),
                )],
                vec![],
            )?;
            Ok((id, vec![e]))
        }
    }
}

/// Builds the schema-checked request and entity set of one evaluation (spec 07 §4.3). The error is a fixed
/// detail for `Deny(InvalidRequest)`.
pub(crate) fn build_cedar(
    schema: &Schema,
    inp: &EvalInput<'_>,
    destination_trusted: bool,
) -> Result<(Request, Entities), &'static str> {
    let req = inp.request;
    if !binding_fits(req.action, &req.binding) {
        return Err(detail::MISMATCH);
    }
    check_binding(&req.binding)?;
    let t = types().ok_or(detail::TYPES)?;
    let workspace = uid(&t.workspace, &req.workspace_id.to_string());
    let actor = uid(&t.actor, &req.actor_id.to_string());
    let run = uid(&t.run, &req.run_id.to_string());
    let (resource, resource_entities) = resource_entities(t, &workspace, &req.binding)?;
    let mut all = vec![
        Entity::new_no_attrs(workspace.clone(), HashSet::new()),
        entity(
            actor.clone(),
            vec![(
                "kind",
                RestrictedExpression::new_string(ACTOR_KIND_OWNER.to_owned()),
            )],
            vec![workspace.clone()],
        )?,
        entity(
            run.clone(),
            vec![(
                "trigger_origin",
                RestrictedExpression::new_string(inp.run.trigger_origin.as_str().to_owned()),
            )],
            vec![actor, workspace],
        )?,
    ];
    all.extend(resource_entities);
    let entities = Entities::from_entities(all, Some(schema)).map_err(|_| detail::ENTITY)?;
    let context = build_context(inp, destination_trusted)?;
    let action = uid(&t.action, req.action.cedar_name());
    let request =
        Request::new(run, action, resource, context, Some(schema)).map_err(|_| detail::REQUEST)?;
    Ok((request, entities))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn handle(h: &str, ns: &str, key: &str) -> HandleView {
        HandleView {
            handle: h.into(),
            namespace: ns.into(),
            key: key.into(),
            kind: "api_key".into(),
            pins: vec!["https://api.example:443".into()],
            pin_match: true,
        }
    }

    #[test]
    fn handle_rule() {
        assert!(handle_ok(&handle("vault://gh/login", "gh", "login")));
        assert!(handle_ok(&handle(
            "vault://a_b-1/k.e_y-2",
            "a_b-1",
            "k.e_y-2"
        )));
        for (h, ns, key) in [
            ("vault://GH/login", "GH", "login"),
            ("vault://gh/", "gh", ""),
            ("vault:///login", "", "login"),
            ("vault://gh", "gh", ""),
            ("http://gh/login", "gh", "login"),
            ("vault://-gh/login", "-gh", "login"),
            ("vault://gh/.login", "gh", ".login"),
            ("vault://gh/lo/gin", "gh", "lo/gin"),
            ("vault://gh/login", "other", "login"),
            ("vault://gh/login", "gh", "other"),
        ] {
            assert!(!handle_ok(&handle(h, ns, key)), "{h}");
        }
        let ns63 = "a".repeat(63);
        let key127 = "b".repeat(127);
        assert!(handle_ok(&handle(
            &format!("vault://{ns63}/{key127}"),
            &ns63,
            &key127
        )));
        let ns64 = "a".repeat(64);
        assert!(!handle_ok(&handle(
            &format!("vault://{ns64}/k"),
            &ns64,
            "k"
        )));
        let key128 = "b".repeat(128);
        assert!(!handle_ok(&handle(
            &format!("vault://n/{key128}"),
            "n",
            &key128
        )));
    }

    #[test]
    fn path_rule() {
        for ok in [
            "/workspace",
            "/workspace/a",
            "/workspace/a/b.txt",
            "/workspace/.hidden",
        ] {
            assert!(path_ok(ok), "{ok}");
        }
        for bad in [
            "",
            "/",
            "workspace/a",
            "/workspace/",
            "/workspacex",
            "/workspace//a",
            "/workspace/./a",
            "/workspace/a/..",
            "/etc/passwd",
            "/workspace/a\0b",
        ] {
            assert!(!path_ok(bad), "{bad:?}");
        }
    }

    #[test]
    fn method_rule_and_ip_normalisation() {
        assert!(method_ok("GET") && method_ok("PROPFIND"));
        assert!(
            !method_ok("get")
                && !method_ok("")
                && !method_ok("M-SEARCH")
                && !method_ok(&"A".repeat(17))
        );
        let mapped: IpAddr = "::ffff:10.1.2.3".parse().unwrap();
        assert_eq!(normalise_ip(mapped), "10.1.2.3".parse::<IpAddr>().unwrap());
        let v6: IpAddr = "2001:db8::1".parse().unwrap();
        assert_eq!(normalise_ip(v6), v6);
    }

    #[test]
    fn binding_fits_table_4_2() {
        let ws = ResourceBinding::Workspace { op: None };
        let file = ResourceBinding::File {
            path: "/workspace/a".into(),
        };
        let exec = ResourceBinding::Exec { interpreter: "sh" };
        for a in PolicyAction::ALL {
            let fits_ws = matches!(
                a,
                PolicyAction::VaultList
                    | PolicyAction::Interact
                    | PolicyAction::ArtifactRead
                    | PolicyAction::ScheduleRead
                    | PolicyAction::DevEffect
            );
            assert_eq!(binding_fits(*a, &ws), fits_ws, "{a}");
            assert_eq!(
                binding_fits(*a, &file),
                matches!(
                    a,
                    PolicyAction::WorkspaceRead | PolicyAction::WorkspaceWrite
                ),
                "{a}"
            );
            assert_eq!(
                binding_fits(*a, &exec),
                *a == PolicyAction::WorkspaceExec,
                "{a}"
            );
        }
    }
}
