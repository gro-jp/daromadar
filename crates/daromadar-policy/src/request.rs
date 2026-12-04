//! The policy request: `PolicyRequest`, `ResourceBinding`, `RunPolicyState`, `EvalInput` (spec 07 §4.1, §5.2).
//!
//! The runtime converts spec 16's tool-side binding (`daromadar_tools::ResourceBinding`) into the
//! [`ResourceBinding`] here; `call_digest` is computed from spec 16's encoding, never from this type
//! (spec 07 §4.1). Entity and context construction from these values (§4.3) belongs to the engine.

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use daromadar_types::{
    ActorId, CallId, ProviderId, RunId, TaintSet, TriggerOrigin, TurnId, WorkspaceId,
};

use crate::action::PolicyAction;
use crate::budget::BudgetView;
use crate::grants::Grant;

/// A normalised origin, `scheme://host[:port]` (spec 07 §4.4), or the opaque origin `null`.
///
/// [`NormOrigin::parse`] accepts only text that is already normalised, so two origins are equal exactly
/// when their strings are equal: scheme `http` or `https`; a lower-case ASCII host (punycode for IDNA,
/// no trailing dot); an IPv6 host in brackets in its canonical form, never IPv4-mapped (§4.4 converts
/// those to IPv4); the default port (80, 443) omitted. Normalising arbitrary input (IDNA, case folding)
/// happens before, in the code that binds a call (spec 16 `Origin`).
///
/// ```
/// use daromadar_policy::NormOrigin;
/// let o = NormOrigin::parse("https://[2001:db8::1]:8443")?;
/// assert_eq!((o.scheme(), o.host(), o.port()), ("https", "2001:db8::1", 8443));
/// assert!(NormOrigin::parse("https://Example.com").is_err());   // not lower case
/// assert!(NormOrigin::parse("https://example.com:443").is_err());  // default port written
/// assert!(NormOrigin::parse("null")?.is_null());
/// # Ok::<(), daromadar_policy::InvalidOrigin>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NormOrigin(String);

/// Text that is not a normalised origin. Never echoes the input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("not a normalised origin")]
pub struct InvalidOrigin;

impl NormOrigin {
    /// The text of the opaque origin (`about:blank` and other opaque pages, spec 07 §4.2).
    pub const NULL: &'static str = "null";

    /// The opaque origin `null`: scheme `about`, empty host, port 0. Never grantable (spec 07 §4.2).
    pub fn null() -> Self {
        NormOrigin(Self::NULL.to_owned())
    }

    /// Checks that `text` is a normalised origin (see the type docs) and wraps it.
    pub fn parse(text: &str) -> Result<Self, InvalidOrigin> {
        if text == Self::NULL {
            return Ok(Self::null());
        }
        split(text)?;
        Ok(NormOrigin(text.to_owned()))
    }

    /// The origin text.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// `true` for the opaque origin `null`.
    pub fn is_null(&self) -> bool {
        self.0 == Self::NULL
    }

    /// `http`, `https`, or `about` for `null`.
    pub fn scheme(&self) -> &str {
        self.parts().map_or("about", |p| p.scheme)
    }

    /// The host without brackets (the Cedar `host` fact); empty for `null`.
    pub fn host(&self) -> &str {
        self.parts().map_or("", |p| p.host)
    }

    /// The port: the written one, else the scheme's default (80, 443); 0 for `null`.
    pub fn port(&self) -> u16 {
        self.parts().map_or(0, |p| p.port.unwrap_or(p.default_port))
    }

    /// The host as an address when it is an IP literal.
    pub fn ip(&self) -> Option<IpAddr> {
        self.parts().and_then(|p| p.host.parse().ok())
    }

    fn parts(&self) -> Option<Parts<'_>> {
        if self.is_null() {
            None
        } else {
            split(&self.0).ok()
        }
    }
}

impl std::fmt::Display for NormOrigin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::str::FromStr for NormOrigin {
    type Err = InvalidOrigin;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        NormOrigin::parse(s)
    }
}

struct Parts<'a> {
    scheme: &'a str,
    host: &'a str,
    port: Option<u16>,
    default_port: u16,
}

fn split(text: &str) -> Result<Parts<'_>, InvalidOrigin> {
    let (scheme, rest) = text.split_once("://").ok_or(InvalidOrigin)?;
    let default_port = match scheme {
        "http" => 80,
        "https" => 443,
        _ => return Err(InvalidOrigin),
    };
    let (host, port_text) = if let Some(inner) = rest.strip_prefix('[') {
        let (v6, after) = inner.split_once(']').ok_or(InvalidOrigin)?;
        let addr: Ipv6Addr = v6.parse().map_err(|_| InvalidOrigin)?;
        if addr.to_string() != v6 || addr.to_ipv4_mapped().is_some() {
            return Err(InvalidOrigin);
        }
        let port_text = match after {
            "" => None,
            p => Some(p.strip_prefix(':').ok_or(InvalidOrigin)?),
        };
        (v6, port_text)
    } else {
        let (host, port_text) = match rest.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (rest, None),
        };
        check_host(host)?;
        (host, port_text)
    };
    let port = match port_text {
        None => None,
        Some(p) => {
            let starts_with_zero = p.starts_with('0');
            if p.is_empty() || starts_with_zero || !p.bytes().all(|b| b.is_ascii_digit()) {
                return Err(InvalidOrigin);
            }
            let n: u16 = p.parse().map_err(|_| InvalidOrigin)?;
            if n == default_port {
                return Err(InvalidOrigin);
            }
            Some(n)
        }
    };
    Ok(Parts {
        scheme,
        host,
        port,
        default_port,
    })
}

fn check_host(host: &str) -> Result<(), InvalidOrigin> {
    if host.is_empty() || host.len() > 253 || host.ends_with('.') {
        return Err(InvalidOrigin);
    }
    let labels: Vec<&str> = host.split('.').collect();
    let label_ok = |l: &&str| {
        !l.is_empty()
            && l.len() <= 63
            && l.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    };
    if !labels.iter().all(label_ok) {
        return Err(InvalidOrigin);
    }
    // A host whose last label is numeric is an IPv4 address; only its canonical dotted form is normalised.
    let numeric_tail = labels
        .last()
        .is_some_and(|l| l.bytes().all(|b| b.is_ascii_digit()));
    if numeric_tail {
        let v4: Ipv4Addr = host.parse().map_err(|_| InvalidOrigin)?;
        if v4.to_string() != host {
            return Err(InvalidOrigin);
        }
    }
    Ok(())
}

/// A vault handle as the policy sees it (spec 07 §4.1). `pin_match` is computed by trusted daemon code
/// with `Vault::pin_check` before the request is built; the policy never sees secret values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandleView {
    /// `vault://<namespace>/<key>`.
    pub handle: String,
    /// The handle's namespace.
    pub namespace: String,
    /// The handle's key.
    pub key: String,
    /// The secret kind.
    pub kind: String,
    /// The secret's pinned origins.
    pub pins: Vec<String>,
    /// Whether the destination matches a pin.
    pub pin_match: bool,
}

string_enum! {
    /// Where an egress connection comes from (Cedar `context.source`, spec 07 §3, §14.3).
    pub enum ConnSource {
        /// Any process in the workspace container.
        Workspace => "workspace",
        /// The browser container (page loads and sub-resources).
        Browser => "browser",
        /// The `http_request` tool's own connection.
        DaemonTool => "daemon_tool",
        /// `api:*` provider traffic inside a run.
        Provider => "provider",
    }
}

string_enum! {
    /// The memory tool operation (Cedar `context.op`, spec 07 §4.2).
    pub enum MemoryOp {
        /// `memory_recall`.
        Recall => "recall",
        /// `memory_timeline`.
        Timeline => "timeline",
        /// `memory_remember`.
        Remember => "remember",
        /// `memory_forget`.
        Forget => "forget",
    }
}

string_enum! {
    /// The schedule tool operation (Cedar `context.op`, spec 07 §4.2; the `schedule_op` grant constraint).
    pub enum ScheduleOp {
        /// `schedule_create`.
        Create => "create",
        /// `schedule_cancel`.
        Cancel => "cancel",
    }
}

/// The resource of one request, normalised (spec 07 §4.1, table §4.2).
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)] // the shape is spec 07 §4.1's; a request is built once per evaluation
pub enum ResourceBinding {
    /// `memory_*`: resource `MemoryScope::"<scope>"`.
    Memory {
        /// The memory scope.
        scope: String,
        /// Whether the scope is the quarantine (run tainted, spec 15).
        quarantine: bool,
        /// The operation.
        op: MemoryOp,
    },
    /// `vault_list`, `interact`, `artifact_read`, `schedule_read` (and `dev_effect`): resource
    /// `Workspace::"<ws>"`.
    Workspace {
        /// The operation (`ask`, `notify`), if the tool has one.
        op: Option<String>,
    },
    /// `http_request`, `browser_*` reads and interactions: resource `Origin::"<origin>"`.
    Web {
        /// The destination (or target frame) origin.
        origin: NormOrigin,
        /// The upper-case HTTP method.
        method: Option<String>,
        /// The path only, no query, at most 2,048 characters.
        url_path: Option<String>,
        /// Only for IP-literal URLs.
        ip: Option<IpAddr>,
        /// Whether `ip` matched an operator allowlist entry (spec 06 §6.5).
        operator_allowlisted: bool,
        /// The credential the call uses, if any.
        vault_handle: Option<HandleView>,
        /// The browser sub-operation (`navigate`, `back`, …).
        op: Option<String>,
        /// Whether the call opens a new destination (table §4.2).
        opens_destination: bool,
    },
    /// `browser_fill_secret`: resource `VaultHandle::"<handle>"`.
    SecretFill {
        /// The handle being filled.
        handle: HandleView,
        /// The target frame's origin.
        frame_origin: NormOrigin,
    },
    /// `workspace_exec`: resource `Binary::"sh"`; the interpreter is always `"sh"` in v1 (§4.2).
    Exec {
        /// The interpreter.
        interpreter: &'static str,
    },
    /// `workspace_read`, `workspace_write`: resource `Path::"<path>"`.
    File {
        /// The normalised absolute path inside the container.
        path: String,
    },
    /// `schedule_create`, `schedule_cancel`: resource `Schedule::"<id>"` or `Schedule::"new"`.
    Schedule {
        /// The schedule, `None` for a new one.
        schedule_id: Option<String>,
        /// Whether a run created it.
        agent_created: bool,
        /// The operation.
        op: ScheduleOp,
    },
    /// An egress connection: resource `Origin::"<origin>"` (spec 07 §14).
    Connection {
        /// The normalised origin.
        origin: NormOrigin,
        /// The address that will be dialled.
        ip: IpAddr,
        /// Who connects.
        source: ConnSource,
        /// The method of a plain-HTTP absolute-form request.
        method: Option<String>,
        /// Whether the origin is a configured provider origin.
        provider_origin: bool,
        /// Whether `ip` matched an operator allowlist entry.
        operator_allowlisted: bool,
    },
}

impl ResourceBinding {
    /// `true` when the Cedar resource type is `Workspace` (spec 07 §4.2), the only type an
    /// `AnyResource` grant covers outside `SoftBudget` (§11.2 rule 7).
    pub(crate) fn is_workspace_resource(&self) -> bool {
        matches!(self, ResourceBinding::Workspace { .. })
    }
}

/// One policy request (spec 07 §4.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PolicyRequest {
    /// The run's workspace.
    pub workspace_id: WorkspaceId,
    /// The run's owning actor.
    pub actor_id: ActorId,
    /// The run.
    pub run_id: RunId,
    /// The turn attempt, if any.
    pub turn_id: Option<TurnId>,
    /// The call; `None` for `egress_connect`.
    pub call_id: Option<CallId>,
    /// The MCP tool name.
    pub tool: Option<String>,
    /// The Cedar action.
    pub action: PolicyAction,
    /// Normalised; derived from the binding that `call_digest` covers.
    pub binding: ResourceBinding,
    /// Brief §6.1 step 2; `None` for `egress_connect`.
    pub call_digest: Option<[u8; 32]>,
    /// The provider of the current turn.
    pub provider: Option<ProviderId>,
}

/// Per-run facts read by the dispatcher from the run row (spec 13 `daromadar.runs`) before each evaluation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunPolicyState {
    /// What started the run.
    pub trigger_origin: TriggerOrigin,
    /// The run's taint.
    pub taint: TaintSet,
    /// The first moment taint became non-empty.
    pub tainted_at_ms: Option<i64>,
    /// Spec 07 §10.4 classes 1, 2, 4 (classes 3 and 3w come from the policy config).
    pub trusted_origins: BTreeSet<String>,
    /// Spec 07 §10.4 class 5: workspace egress only.
    pub workspace_origins: BTreeSet<String>,
}

impl RunPolicyState {
    /// `Ctx.unattended`: no owner is present when the run acts (`scheduled`, `followup`).
    pub fn unattended(&self) -> bool {
        self.trigger_origin.is_unattended()
    }
}

/// Everything one evaluation reads (spec 07 §5.2). `evaluate` is synchronous and deterministic for
/// equal inputs: `now_ms` is passed in.
#[derive(Clone, Copy, Debug)]
pub struct EvalInput<'a> {
    /// The request.
    pub request: &'a PolicyRequest,
    /// The run's facts.
    pub run: &'a RunPolicyState,
    /// The run's budget counters.
    pub budget: &'a BudgetView,
    /// Candidate grants from `GrantStore::candidates`, loaded just before evaluation.
    pub grants: &'a [Grant],
    /// The current time.
    pub now_ms: i64,
    /// `true` only when built by the re-evaluation before execution (spec 07 §13.4); it lets the once
    /// grant of this call match (§11.2 rule 5).
    pub execution_recheck: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalised_origins_accepted() {
        for (text, scheme, host, port) in [
            ("https://api.linear.app", "https", "api.linear.app", 443),
            ("http://example.com", "http", "example.com", 80),
            ("http://example.com:8080", "http", "example.com", 8080),
            (
                "https://xn--bcher-kva.example",
                "https",
                "xn--bcher-kva.example",
                443,
            ),
            ("https://[2001:db8::1]:8443", "https", "2001:db8::1", 8443),
            ("https://[2001:db8::1]", "https", "2001:db8::1", 443),
            ("http://127.0.0.1:11434", "http", "127.0.0.1", 11434),
            ("https://my_host.internal", "https", "my_host.internal", 443),
        ] {
            let o = NormOrigin::parse(text).unwrap();
            assert_eq!(o.as_str(), text);
            assert_eq!(o.to_string(), text);
            assert_eq!(
                (o.scheme(), o.host(), o.port()),
                (scheme, host, port),
                "{text}"
            );
            assert!(!o.is_null());
        }
        assert_eq!(
            NormOrigin::parse("http://127.0.0.1:11434").unwrap().ip(),
            Some(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)))
        );
        assert_eq!(
            NormOrigin::parse("https://[2001:db8::1]").unwrap().ip(),
            Some("2001:db8::1".parse().unwrap())
        );
        assert_eq!(NormOrigin::parse("https://a.test").unwrap().ip(), None);
    }

    #[test]
    fn non_normalised_origins_rejected() {
        for text in [
            "",
            "https://",
            "ftp://example.com",
            "HTTPS://example.com",
            "https://Example.com",
            "https://example.com/",
            "https://example.com/path",
            "https://example.com.",
            "https://example.com:443",
            "http://example.com:80",
            "https://example.com:0443",
            "https://example.com:",
            "https://example.com:99999",
            "https://user@example.com",
            "https://exa mple.com",
            "https://a..b",
            "https://[2001:DB8::1]",
            "https://[2001:db8:0::1]",
            "https://[::ffff:1.2.3.4]",
            "https://2001:db8::1",
            "https://[2001:db8::1]8443",
            "https://01.2.3.4",
            "https://1.2.3",
            "https://example.com?q=1",
            "https://[2001:db8::1:8443]x",
        ] {
            assert_eq!(NormOrigin::parse(text), Err(InvalidOrigin), "{text:?}");
        }
        // N1 (spec 07 §4.4): the bracket position decides; these two are different origins.
        assert_ne!(
            NormOrigin::parse("https://[2001:db8::1]:8443").unwrap(),
            NormOrigin::parse("https://[2001:db8::1:8443]").unwrap()
        );
        assert_eq!(InvalidOrigin.to_string(), "not a normalised origin");
    }

    #[test]
    fn null_origin() {
        let n = NormOrigin::null();
        assert!(n.is_null());
        assert_eq!(n.as_str(), "null");
        assert_eq!((n.scheme(), n.host(), n.port()), ("about", "", 0));
        assert_eq!(n.ip(), None);
        assert_eq!("null".parse::<NormOrigin>(), Ok(n));
    }

    #[test]
    fn small_enums_and_run_state() {
        assert_eq!(
            ConnSource::NAMES,
            ["workspace", "browser", "daemon_tool", "provider"]
        );
        assert_eq!(
            MemoryOp::NAMES,
            ["recall", "timeline", "remember", "forget"]
        );
        assert_eq!(ScheduleOp::NAMES, ["create", "cancel"]);
        assert_eq!("cancel".parse::<ScheduleOp>(), Ok(ScheduleOp::Cancel));
        let mut run = RunPolicyState {
            trigger_origin: TriggerOrigin::Interactive,
            taint: TaintSet::EMPTY,
            tainted_at_ms: None,
            trusted_origins: BTreeSet::new(),
            workspace_origins: BTreeSet::new(),
        };
        assert!(!run.unattended());
        for (t, unattended) in [
            (TriggerOrigin::Interactive, false),
            (TriggerOrigin::Api, false),
            (TriggerOrigin::Scheduled, true),
            (TriggerOrigin::Followup, true),
        ] {
            run.trigger_origin = t;
            assert_eq!(run.unattended(), unattended, "{t}");
        }
        assert!(ResourceBinding::Workspace { op: None }.is_workspace_resource());
        assert!(!ResourceBinding::Exec { interpreter: "sh" }.is_workspace_resource());
    }
}
