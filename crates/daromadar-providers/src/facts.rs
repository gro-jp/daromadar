//! Audit facts (spec 05 §16): what the harness and the provider state store cause, as data.
//!
//! This crate does not depend on `daromadar-audit` (spec 00 row 27), so it never builds an audit event.
//! A fact is returned by the harness (a [`LockdownReport`], a self-test) or recorded by
//! [`ProviderStateStore`](crate::state::ProviderStateStore) in the transaction of its change. The one
//! mapping from a fact to spec 08's event is in `daromadar-runtime`; `daromadar-store-pg` reuses it
//! inside its own transactions, so the event strings are written in one place.

use daromadar_types::{ActorId, EpochMs, ProviderId, RunId, TurnId};

use crate::quota::{ProviderState, StatusWindow};
use crate::reports::{BaselineDifference, SelfTestKind};
use crate::types::{AuthMode, LockdownPhase, LockdownReport, ProviderErrorClass};

/// The violation code `abandon_turn` writes, alone, with [`ViolationPhase::Unknown`].
pub const VIOLATION_UNKNOWN: &str = "unknown";

/// One audit fact; one variant per spec 05 §16 row that the runtime does not write from a receipt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProviderAuditFact {
    /// `provider.lockdown_violation`: from the attempt's [`LockdownReport`] (`end_turn`), or with phase
    /// `unknown` when recovery finds `turns.stop_violation` on an attempt it abandons.
    LockdownViolation {
        /// The attempt.
        turn_id: TurnId,
        /// The provider.
        provider_id: ProviderId,
        /// Its version (`provider_profiles.cli_version` from `abandon_turn`).
        provider_version: String,
        /// The first violation's phase.
        phase: ViolationPhase,
        /// Whether the prompt had been written (`true` from `abandon_turn`: assumed).
        prompt_sent: bool,
        /// The violation codes (only `unknown` from `abandon_turn`).
        violations: Vec<String>,
    },
    /// `provider.aux_lockdown_violation`: the same for a call without a `turns` row (reviewer, summarizer,
    /// canary).
    AuxLockdownViolation {
        /// What the call was for.
        purpose: AuxPurpose,
        /// The auxiliary call's own turn id (absent for the canary).
        call_turn_id: Option<TurnId>,
        /// The run, when the call belongs to one.
        run_id: Option<RunId>,
        /// The provider.
        provider_id: ProviderId,
        /// Its version.
        provider_version: String,
        /// The first violation's phase.
        phase: LockdownPhase,
        /// Whether the prompt had been written.
        prompt_sent: bool,
        /// The violation codes.
        violations: Vec<String>,
    },
    /// `provider.status_changed`: a status row's state changed (§10.3).
    StatusChanged {
        /// The provider.
        provider_id: ProviderId,
        /// The row's `quota_window`.
        window: StatusWindow,
        /// The state before (after lazy expiry).
        from: ProviderState,
        /// The state after.
        to: ProviderState,
        /// The row's error class after the change.
        last_error_class: Option<ProviderErrorClass>,
        /// The row's utilization after the change, in permille.
        utilization_permille: Option<u16>,
        /// The row's reset time after the change.
        resets_at_ms: Option<EpochMs>,
        /// The row's backoff time after the change.
        backoff_until_ms: Option<EpochMs>,
    },
    /// `provider.login_changed`: the login state or the auth mode in `provider_profiles` changed.
    LoginChanged {
        /// The provider.
        provider_id: ProviderId,
        /// The new login state.
        state: LoginEventState,
        /// The profile's auth mode.
        auth_mode: AuthMode,
    },
    /// `provider.version_changed`: a version or SHA-256 change was detected (§4.3).
    VersionChanged {
        /// The provider.
        provider_id: ProviderId,
        /// The version before, if one was known.
        old_version: Option<String>,
        /// The version now.
        new_version: String,
        /// SHA-256 of the binary now.
        binary_sha256: [u8; 32],
    },
    /// `provider.self_test`: every self-test (§4.10).
    SelfTest {
        /// The provider.
        provider_id: ProviderId,
        /// Static or canary.
        kind: SelfTestKind,
        /// Whether it passed.
        passed: bool,
        /// The tested version.
        version: String,
        /// SHA-256 of the tested binary.
        binary_sha256: [u8; 32],
        /// Failure codes.
        failures: Vec<String>,
    },
    /// `provider.version_certified`: a passed self-test certified a version and stored its baseline.
    VersionCertified {
        /// The provider.
        provider_id: ProviderId,
        /// The certified version.
        version: String,
        /// SHA-256 of the certified binary.
        binary_sha256: [u8; 32],
        /// Digest of the stored `init_baseline`.
        baseline_digest: [u8; 32],
        /// What the new baseline accepted (§4.10).
        differences: Vec<BaselineDifference>,
        /// `--accept-changes` took effect.
        owner_accepted: bool,
        /// The owner who started the self-test; absent for an automatic one.
        actor_id: Option<ActorId>,
        /// Where it was started.
        via: CertificationVia,
    },
    /// `provider.terms_acknowledged`: the three terms columns of `provider_profiles` changed (§14.4).
    TermsAcknowledged {
        /// The provider.
        provider_id: ProviderId,
        /// The accepted quote set's digest.
        terms_digest: [u8; 32],
        /// The accepted quote set's version.
        quote_set_version: u32,
    },
}

impl ProviderAuditFact {
    /// The spec 08 `event_type` this fact becomes.
    pub const fn event_type(&self) -> &'static str {
        match self {
            ProviderAuditFact::LockdownViolation { .. } => "provider.lockdown_violation",
            ProviderAuditFact::AuxLockdownViolation { .. } => "provider.aux_lockdown_violation",
            ProviderAuditFact::StatusChanged { .. } => "provider.status_changed",
            ProviderAuditFact::LoginChanged { .. } => "provider.login_changed",
            ProviderAuditFact::VersionChanged { .. } => "provider.version_changed",
            ProviderAuditFact::SelfTest { .. } => "provider.self_test",
            ProviderAuditFact::VersionCertified { .. } => "provider.version_certified",
            ProviderAuditFact::TermsAcknowledged { .. } => "provider.terms_acknowledged",
        }
    }

    /// `provider.lockdown_violation` from an attempt's report (`end_turn`).
    pub fn lockdown(
        turn_id: TurnId,
        provider_id: ProviderId,
        provider_version: String,
        report: &LockdownReport,
    ) -> Self {
        ProviderAuditFact::LockdownViolation {
            turn_id,
            provider_id,
            provider_version,
            phase: report.phase.into(),
            prompt_sent: report.prompt_sent,
            violations: report.violations.clone(),
        }
    }

    /// `provider.lockdown_violation` written by recovery for an abandoned attempt whose
    /// `turns.stop_violation` is set: phase `unknown`, the code `unknown` alone, `prompt_sent` assumed.
    pub fn lockdown_unknown(
        turn_id: TurnId,
        provider_id: ProviderId,
        provider_version: String,
    ) -> Self {
        ProviderAuditFact::LockdownViolation {
            turn_id,
            provider_id,
            provider_version,
            phase: ViolationPhase::Unknown,
            prompt_sent: true,
            violations: vec![VIOLATION_UNKNOWN.to_owned()],
        }
    }
}

/// A utilization as spec 08's `utilization_permille`: rounded to the nearest permille, clamped to
/// 0..=1000; `None` for a value that is not a number.
pub fn utilization_permille(utilization: f64) -> Option<u16> {
    if utilization.is_nan() {
        return None;
    }
    let permille = (utilization * 1000.0).round().clamp(0.0, 1000.0);
    // In 0.0..=1000.0 after the clamp, so the conversion is exact.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Some(permille as u16)
}

string_enum! {
    /// The phase of a `provider.lockdown_violation` fact: spec 05's [`LockdownPhase`], or `unknown` when
    /// recovery abandoned the attempt.
    pub enum ViolationPhase {
        /// [`LockdownPhase::InitGate`].
        InitGate => "init_gate",
        /// [`LockdownPhase::MidStream`].
        MidStream => "mid_stream",
        /// Recovery found only the sticky flag.
        Unknown => "unknown",
    }
}

impl From<LockdownPhase> for ViolationPhase {
    fn from(phase: LockdownPhase) -> Self {
        match phase {
            LockdownPhase::InitGate => ViolationPhase::InitGate,
            LockdownPhase::MidStream => ViolationPhase::MidStream,
        }
    }
}

string_enum! {
    /// What a call without a `turns` row was for.
    pub enum AuxPurpose {
        /// A tribunal reviewer.
        Review => "review",
        /// A compaction summarizer.
        Compaction => "compaction",
        /// The canary self-test.
        Canary => "canary",
    }
}

string_enum! {
    /// The state of a `provider.login_changed` fact (spec 05 §14.4's mapping).
    pub enum LoginEventState {
        /// `LoggedIn`.
        LoggedIn => "logged_in",
        /// `LoggedOut`.
        LoggedOut => "logged_out",
        /// A vendor login that failed.
        LoginFailed => "login_failed",
        /// `KeyringLocked`.
        KeyringLocked => "keyring_locked",
        /// `ApiKey`.
        ApiKeySet => "api_key_set",
        /// An API key was removed.
        ApiKeyRemoved => "api_key_removed",
    }
}

string_enum! {
    /// Where a certification was started.
    pub enum CertificationVia {
        /// The console.
        Console => "console",
        /// The CLI.
        Cli => "cli",
        /// The `/api/v1` API.
        Api => "api",
        /// The daemon itself (a due canary).
        Daemon => "daemon",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daromadar_types::SeededIdGen;

    #[test]
    fn event_types_are_spec_08_strings() {
        let ids = SeededIdGen::new(1);
        let turn = TurnId::generate(&ids);
        let p = ProviderId::claude();
        let report = LockdownReport {
            phase: LockdownPhase::MidStream,
            prompt_sent: true,
            violations: vec!["native_item:x".into()],
        };
        let facts = [
            ProviderAuditFact::lockdown(turn, p.clone(), "2.1.332".into(), &report),
            ProviderAuditFact::AuxLockdownViolation {
                purpose: AuxPurpose::Canary,
                call_turn_id: None,
                run_id: None,
                provider_id: p.clone(),
                provider_version: "2.1.332".into(),
                phase: LockdownPhase::InitGate,
                prompt_sent: true,
                violations: vec![],
            },
            ProviderAuditFact::StatusChanged {
                provider_id: p.clone(),
                window: StatusWindow::Provider,
                from: ProviderState::Available,
                to: ProviderState::Uncertified,
                last_error_class: None,
                utilization_permille: None,
                resets_at_ms: None,
                backoff_until_ms: None,
            },
            ProviderAuditFact::LoginChanged {
                provider_id: p.clone(),
                state: LoginEventState::LoggedOut,
                auth_mode: AuthMode::Subscription,
            },
            ProviderAuditFact::VersionChanged {
                provider_id: p.clone(),
                old_version: None,
                new_version: "2".into(),
                binary_sha256: [0; 32],
            },
            ProviderAuditFact::SelfTest {
                provider_id: p.clone(),
                kind: SelfTestKind::Static,
                passed: true,
                version: "2".into(),
                binary_sha256: [0; 32],
                failures: vec![],
            },
            ProviderAuditFact::VersionCertified {
                provider_id: p.clone(),
                version: "2".into(),
                binary_sha256: [0; 32],
                baseline_digest: [1; 32],
                differences: vec![],
                owner_accepted: false,
                actor_id: None,
                via: CertificationVia::Daemon,
            },
            ProviderAuditFact::TermsAcknowledged {
                provider_id: p,
                terms_digest: [2; 32],
                quote_set_version: 1,
            },
        ];
        let types: Vec<&str> = facts.iter().map(ProviderAuditFact::event_type).collect();
        assert_eq!(
            types,
            [
                "provider.lockdown_violation",
                "provider.aux_lockdown_violation",
                "provider.status_changed",
                "provider.login_changed",
                "provider.version_changed",
                "provider.self_test",
                "provider.version_certified",
                "provider.terms_acknowledged",
            ]
        );
    }

    #[test]
    fn lockdown_facts_from_report_and_from_recovery() {
        let ids = SeededIdGen::new(2);
        let turn = TurnId::generate(&ids);
        let report = LockdownReport {
            phase: LockdownPhase::InitGate,
            prompt_sent: true,
            violations: vec!["extra_skill".into()],
        };
        let ProviderAuditFact::LockdownViolation {
            phase, violations, ..
        } = ProviderAuditFact::lockdown(turn, ProviderId::claude(), "v".into(), &report)
        else {
            panic!("not a lockdown fact");
        };
        assert_eq!(
            (phase, violations),
            (ViolationPhase::InitGate, vec!["extra_skill".to_owned()])
        );
        let unknown = ProviderAuditFact::lockdown_unknown(turn, ProviderId::claude(), "v".into());
        let ProviderAuditFact::LockdownViolation {
            phase,
            prompt_sent,
            violations,
            ..
        } = unknown
        else {
            panic!("not a lockdown fact");
        };
        assert_eq!(
            (phase, prompt_sent, violations),
            (ViolationPhase::Unknown, true, vec!["unknown".to_owned()])
        );
        assert_eq!(
            ViolationPhase::from(LockdownPhase::MidStream),
            ViolationPhase::MidStream
        );
    }

    #[test]
    fn permille_rounds_and_clamps() {
        assert_eq!(utilization_permille(0.0), Some(0));
        assert_eq!(utilization_permille(0.8125), Some(813));
        assert_eq!(utilization_permille(1.0), Some(1000));
        assert_eq!(utilization_permille(1.7), Some(1000));
        assert_eq!(utilization_permille(-0.2), Some(0));
        assert_eq!(utilization_permille(f64::NAN), None);
        assert_eq!(LoginEventState::NAMES.len(), 6);
        assert_eq!(AuxPurpose::NAMES, ["review", "compaction", "canary"]);
        assert_eq!(CertificationVia::NAMES, ["console", "cli", "api", "daemon"]);
    }
}
