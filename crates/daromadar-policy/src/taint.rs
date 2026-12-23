//! Taint rules of the evaluator (spec 07 §10): the step-up set and `destination_trusted`.

use daromadar_types::TaintSet;

use crate::action::PolicyAction;
use crate::config::TrustConfig;
use crate::request::{ConnSource, NormOrigin, ResourceBinding, RunPolicyState};

/// The fixed card text of a `TaintStepUp` obligation (spec 07 §13.2): `This run has read untrusted content
/// ({bits}), so this action needs your confirmation.`, with the Cedar names of the run's taint bits (§10.1),
/// comma-joined.
pub fn taint_step_up_reason(taint: TaintSet) -> String {
    let bits: Vec<&str> = taint.names().collect();
    format!(
        "This run has read untrusted content ({}), so this action needs your confirmation.",
        bits.join(", ")
    )
}

/// Whether a call of a tainted run needs a post-taint approval (spec 07 §10.3).
///
/// At M2 (spec 07 §10.3 "By milestone", spec 11 §3.4) the step-up set holds the `DevEffect` arm only: a
/// tainted dev-build run's `dev_effect` call carries `TaintStepUp`. The other arms name actions that no M2 tool
/// has; they, the trusted host set and the binding and trust inputs they read arrive with `m4-policy`, so
/// `_binding` and `_trust` are not read yet. An untainted run never steps up.
pub fn needs_step_up(
    action: PolicyAction,
    _binding: &ResourceBinding,
    run: &RunPolicyState,
    _trust: &TrustConfig,
) -> bool {
    !run.taint.is_empty() && in_m2_step_up_set(action)
}

#[cfg(any(test, feature = "dev-tools"))]
fn in_m2_step_up_set(action: PolicyAction) -> bool {
    action == PolicyAction::DevEffect
}

#[cfg(not(any(test, feature = "dev-tools")))]
fn in_m2_step_up_set(_action: PolicyAction) -> bool {
    false
}

/// `destination_trusted` (spec 07 §10.4): true when the request opens no new destination (table §4.2), or its
/// destination origin is in the run's `trusted_origins` (classes 1, 2, 4) or `[trust].tool_origins` (class
/// 3), or, for a workspace-container `Connection` only, in `[trust].origins` (class 3w) or the run's
/// `workspace_origins` (class 5). The opaque origin `null` is never trusted by membership.
pub fn destination_trusted(b: &ResourceBinding, run: &RunPolicyState, trust: &TrustConfig) -> bool {
    match b {
        ResourceBinding::Web {
            origin,
            opens_destination,
            ..
        } => !opens_destination || tool_level_trusted(origin, run, trust),
        ResourceBinding::Connection { origin, source, .. } => {
            tool_level_trusted(origin, run, trust)
                || (*source == ConnSource::Workspace
                    && !origin.is_null()
                    && (trust.origins.contains(origin.as_str())
                        || run.workspace_origins.contains(origin.as_str())))
        }
        ResourceBinding::Memory { .. }
        | ResourceBinding::Workspace { .. }
        | ResourceBinding::SecretFill { .. }
        | ResourceBinding::Exec { .. }
        | ResourceBinding::File { .. }
        | ResourceBinding::Schedule { .. } => true,
    }
}

fn tool_level_trusted(origin: &NormOrigin, run: &RunPolicyState, trust: &TrustConfig) -> bool {
    !origin.is_null()
        && (run.trusted_origins.contains(origin.as_str())
            || trust.tool_origins.contains(origin.as_str()))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::net::IpAddr;

    use daromadar_types::TriggerOrigin;

    use super::*;

    fn run(taint: TaintSet) -> RunPolicyState {
        RunPolicyState {
            trigger_origin: TriggerOrigin::Interactive,
            taint,
            tainted_at_ms: (!taint.is_empty()).then_some(1_000),
            trusted_origins: BTreeSet::from(["https://owner.test".to_owned()]),
            workspace_origins: BTreeSet::from(["https://ws.test".to_owned()]),
        }
    }

    fn web(origin: &str, opens: bool) -> ResourceBinding {
        ResourceBinding::Web {
            origin: NormOrigin::parse(origin).unwrap(),
            method: Some("GET".into()),
            url_path: None,
            ip: None,
            operator_allowlisted: false,
            vault_handle: None,
            op: None,
            opens_destination: opens,
        }
    }

    fn conn(origin: &str, source: ConnSource) -> ResourceBinding {
        ResourceBinding::Connection {
            origin: NormOrigin::parse(origin).unwrap(),
            ip: "203.0.113.9".parse::<IpAddr>().unwrap(),
            source,
            method: None,
            provider_origin: false,
            operator_allowlisted: false,
        }
    }

    // S3 (step-up half) and the M2 step-up set: only dev_effect steps up, and only when tainted.
    #[test]
    fn s3_only_dev_effect_steps_up_at_m2() {
        let trust = TrustConfig::default();
        let ws = ResourceBinding::Workspace { op: None };
        assert!(needs_step_up(
            PolicyAction::DevEffect,
            &ws,
            &run(TaintSet::WEB),
            &trust
        ));
        assert!(!needs_step_up(
            PolicyAction::DevEffect,
            &ws,
            &run(TaintSet::EMPTY),
            &trust
        ));
        for a in PolicyAction::ALL
            .iter()
            .filter(|a| **a != PolicyAction::DevEffect)
        {
            assert!(
                !needs_step_up(*a, &ws, &run(TaintSet::WEB | TaintSet::HTTP), &trust),
                "{a}"
            );
        }
    }

    #[test]
    fn step_up_reason_names_the_bits() {
        assert_eq!(
            taint_step_up_reason(TaintSet::HTTP | TaintSet::WEB),
            "This run has read untrusted content (web, http), so this action needs your confirmation."
        );
        assert_eq!(
            taint_step_up_reason(TaintSet::FILE_FROM_NETWORK),
            "This run has read untrusted content (file_from_network), so this action needs your confirmation."
        );
    }

    #[test]
    fn destination_trusted_by_class() {
        let mut trust = TrustConfig::default();
        trust.tool_origins.insert("https://tool.test".into());
        let r = run(TaintSet::EMPTY);
        // No new destination.
        assert!(destination_trusted(
            &web("https://new.test", false),
            &r,
            &trust
        ));
        assert!(destination_trusted(
            &ResourceBinding::Workspace { op: None },
            &r,
            &trust
        ));
        assert!(destination_trusted(
            &ResourceBinding::File {
                path: "/workspace/a".into()
            },
            &r,
            &trust
        ));
        // Classes 1/2/4 and 3 for tool-level destinations; 3w and 5 never count there.
        assert!(destination_trusted(
            &web("https://owner.test", true),
            &r,
            &trust
        ));
        assert!(destination_trusted(
            &web("https://tool.test", true),
            &r,
            &trust
        ));
        assert!(!destination_trusted(
            &web("https://new.test", true),
            &r,
            &trust
        ));
        assert!(!destination_trusted(
            &web("https://github.com", true),
            &r,
            &trust
        ));
        assert!(!destination_trusted(
            &web("https://ws.test", true),
            &r,
            &trust
        ));
        assert!(!destination_trusted(&web("null", true), &r, &trust));
        // Workspace connections also count classes 3w and 5; other sources do not.
        assert!(destination_trusted(
            &conn("https://github.com", ConnSource::Workspace),
            &r,
            &trust
        ));
        assert!(destination_trusted(
            &conn("https://ws.test", ConnSource::Workspace),
            &r,
            &trust
        ));
        assert!(destination_trusted(
            &conn("https://owner.test", ConnSource::Browser),
            &r,
            &trust
        ));
        assert!(!destination_trusted(
            &conn("https://github.com", ConnSource::Browser),
            &r,
            &trust
        ));
        assert!(!destination_trusted(
            &conn("https://ws.test", ConnSource::DaemonTool),
            &r,
            &trust
        ));
        assert!(!destination_trusted(
            &conn("https://new.test", ConnSource::Workspace),
            &r,
            &trust
        ));
        // `null` is never trusted by membership, even if a set held it.
        let mut odd = r.clone();
        odd.trusted_origins.insert("null".into());
        odd.workspace_origins.insert("null".into());
        assert!(!destination_trusted(
            &conn("null", ConnSource::Workspace),
            &odd,
            &trust
        ));
    }
}
