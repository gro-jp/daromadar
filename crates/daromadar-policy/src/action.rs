//! `PolicyAction`: the Cedar action names (spec 07 §2, §3).

use serde::{Deserialize, Serialize};

/// Cedar action names (exact strings in spec 07 §3). One per row of the brief's §5 table, plus
/// `egress_connect`, plus the dev-only `dev_effect` under feature `dev-tools`. `dev_effect` is also compiled in
/// this crate's own unit tests, so that the fast tier (which runs without `--all-features`) covers it; a
/// library build without the feature has no such variant (checked by the doctest below).
///
/// The serde form and [`PolicyAction::cedar_name`] are the same snake_case string; it is also the
/// `cedar_action` column of `daromadar.grants` (spec 07 §11.6).
///
/// ```
/// use daromadar_policy::PolicyAction;
/// assert_eq!(PolicyAction::HttpMutate.cedar_name(), "http_mutate");
/// assert_eq!(PolicyAction::from_cedar_name("egress_connect"), Some(PolicyAction::EgressConnect));
/// assert_eq!(PolicyAction::from_cedar_name("http_fetch"), None);
/// assert_eq!(PolicyAction::from_cedar_name("dev_effect").is_some(), cfg!(feature = "dev-tools"));
/// assert_eq!(PolicyAction::ALL.len(), if cfg!(feature = "dev-tools") { 17 } else { 16 });
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyAction {
    /// `memory_read` (`memory_recall`, `memory_timeline`).
    MemoryRead,
    /// `memory_write` (`memory_remember`, `memory_forget`).
    MemoryWrite,
    /// `vault_list` (`vault_list_handles`).
    VaultList,
    /// `http_get` (`http_request` GET or HEAD).
    HttpGet,
    /// `http_mutate` (`http_request` with any other method).
    HttpMutate,
    /// `browser_read` (navigation and page reads).
    BrowserRead,
    /// `browser_interact` (clicks, typing, selection, key presses).
    BrowserInteract,
    /// `browser_secret_fill` (`browser_fill_secret`).
    BrowserSecretFill,
    /// `workspace_exec`.
    WorkspaceExec,
    /// `workspace_read` (read, list, glob, grep).
    WorkspaceRead,
    /// `workspace_write` (write and edit).
    WorkspaceWrite,
    /// `schedule_manage` (create and cancel).
    ScheduleManage,
    /// `schedule_read` (`schedule_list`).
    ScheduleRead,
    /// `interact` (`ask_user`, `notify_user`).
    Interact,
    /// `artifact_read`.
    ArtifactRead,
    /// `egress_connect` (proxy and `HttpClient` connections, spec 07 §14).
    EgressConnect,
    /// `dev_effect`: the dev-only action of spec 11's `dev_effect_append` (spec 07 §3).
    #[cfg(any(test, feature = "dev-tools"))]
    DevEffect,
}

impl PolicyAction {
    /// Every action of this build, in declaration order.
    #[cfg(not(any(test, feature = "dev-tools")))]
    pub const ALL: &'static [PolicyAction] = &[
        PolicyAction::MemoryRead,
        PolicyAction::MemoryWrite,
        PolicyAction::VaultList,
        PolicyAction::HttpGet,
        PolicyAction::HttpMutate,
        PolicyAction::BrowserRead,
        PolicyAction::BrowserInteract,
        PolicyAction::BrowserSecretFill,
        PolicyAction::WorkspaceExec,
        PolicyAction::WorkspaceRead,
        PolicyAction::WorkspaceWrite,
        PolicyAction::ScheduleManage,
        PolicyAction::ScheduleRead,
        PolicyAction::Interact,
        PolicyAction::ArtifactRead,
        PolicyAction::EgressConnect,
    ];

    /// Every action of this build, in declaration order.
    #[cfg(any(test, feature = "dev-tools"))]
    pub const ALL: &'static [PolicyAction] = &[
        PolicyAction::MemoryRead,
        PolicyAction::MemoryWrite,
        PolicyAction::VaultList,
        PolicyAction::HttpGet,
        PolicyAction::HttpMutate,
        PolicyAction::BrowserRead,
        PolicyAction::BrowserInteract,
        PolicyAction::BrowserSecretFill,
        PolicyAction::WorkspaceExec,
        PolicyAction::WorkspaceRead,
        PolicyAction::WorkspaceWrite,
        PolicyAction::ScheduleManage,
        PolicyAction::ScheduleRead,
        PolicyAction::Interact,
        PolicyAction::ArtifactRead,
        PolicyAction::EgressConnect,
        PolicyAction::DevEffect,
    ];

    /// The Cedar action name: `"memory_read"`, …, `"egress_connect"` (and `"dev_effect"` with `dev-tools`).
    pub const fn cedar_name(self) -> &'static str {
        match self {
            PolicyAction::MemoryRead => "memory_read",
            PolicyAction::MemoryWrite => "memory_write",
            PolicyAction::VaultList => "vault_list",
            PolicyAction::HttpGet => "http_get",
            PolicyAction::HttpMutate => "http_mutate",
            PolicyAction::BrowserRead => "browser_read",
            PolicyAction::BrowserInteract => "browser_interact",
            PolicyAction::BrowserSecretFill => "browser_secret_fill",
            PolicyAction::WorkspaceExec => "workspace_exec",
            PolicyAction::WorkspaceRead => "workspace_read",
            PolicyAction::WorkspaceWrite => "workspace_write",
            PolicyAction::ScheduleManage => "schedule_manage",
            PolicyAction::ScheduleRead => "schedule_read",
            PolicyAction::Interact => "interact",
            PolicyAction::ArtifactRead => "artifact_read",
            PolicyAction::EgressConnect => "egress_connect",
            #[cfg(any(test, feature = "dev-tools"))]
            PolicyAction::DevEffect => "dev_effect",
        }
    }

    /// The action with this Cedar name, if this build has it (`dev_effect` only with `dev-tools`).
    pub fn from_cedar_name(s: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|a| a.cedar_name() == s)
    }
}

impl std::fmt::Display for PolicyAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.cedar_name())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cedar_names_round_trip_and_equal_serde_names() {
        for a in PolicyAction::ALL {
            assert_eq!(PolicyAction::from_cedar_name(a.cedar_name()), Some(*a));
            assert_eq!(
                serde_json::to_string(a).unwrap(),
                format!("\"{}\"", a.cedar_name())
            );
            let back: PolicyAction =
                serde_json::from_str(&format!("\"{}\"", a.cedar_name())).unwrap();
            assert_eq!(back, *a);
            assert_eq!(a.to_string(), a.cedar_name());
        }
    }

    #[test]
    fn the_sixteen_release_actions() {
        let names: Vec<&str> = PolicyAction::ALL.iter().map(|a| a.cedar_name()).collect();
        let release = [
            "memory_read",
            "memory_write",
            "vault_list",
            "http_get",
            "http_mutate",
            "browser_read",
            "browser_interact",
            "browser_secret_fill",
            "workspace_exec",
            "workspace_read",
            "workspace_write",
            "schedule_manage",
            "schedule_read",
            "interact",
            "artifact_read",
            "egress_connect",
        ];
        assert_eq!(&names[..16], release);
        // Unit tests always see the dev action (the doctest on the type checks the release build).
        assert_eq!(names.len(), 17);
        assert_eq!(names[16], "dev_effect");
    }
}
