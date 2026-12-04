//! Provider quota state (spec 05 §10): quota windows, provider states, rate-limit observations, the
//! `provider_status` row, the state machine of §10.3, lazy expiry, the effective state and the
//! blocked-until time.
//!
//! Everything here is a pure function of its inputs; `now` always comes from the caller (the injected
//! clock or the route request), so no timer is needed: a row whose reset or backoff time has passed
//! reads as `Available` and is written back by the next event for it.

use std::fmt;

use daromadar_types::{EpochMs, ProviderId};

use crate::types::ProviderErrorClass;

/// The prefix of a per-model seven-day window in `provider_status.quota_window`.
pub const SEVEN_DAY_MODEL_PREFIX: &str = "seven_day_model:";
/// The `quota_window` value of the provider-wide row (auth, certification, disabled, backoff).
pub const PROVIDER_WINDOW: &str = "provider";
/// Base of the transient-error backoff: `backoff_until = now + 2 000 × 2^failures` ms (§10.3).
pub const BACKOFF_BASE_MS: u64 = 2_000;
/// Cap of the transient-error backoff (§10.3).
pub const BACKOFF_CAP_MS: u64 = 300_000;

/// A vendor quota window (§10.1).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum QuotaWindow {
    /// `five_hour`.
    FiveHour,
    /// `seven_day`.
    SevenDay,
    /// `seven_day_model:<label>`: the vendor's label of a per-model weekly window, matching
    /// `[A-Za-z0-9._-]{1,64}` (spec 13's `quota_window` CHECK). Build it with [`QuotaWindow::seven_day_model`].
    SevenDayModel(String),
    /// `overage`.
    Overage,
    /// `api`: an API provider's limit.
    Api,
    /// `unknown`: no name, or a name outside the pattern.
    Unknown,
}

/// A `quota_window` value outside spec 13's pattern. Never echoes the input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("invalid quota window")]
pub struct InvalidQuotaWindow;

/// `true` if `label` may follow `seven_day_model:` (`[A-Za-z0-9._-]{1,64}`).
pub fn is_valid_model_label(label: &str) -> bool {
    (1..=64).contains(&label.len())
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

impl QuotaWindow {
    /// `SevenDayModel(label)`, or `None` when the label is outside the pattern.
    pub fn seven_day_model(label: &str) -> Option<Self> {
        is_valid_model_label(label).then(|| QuotaWindow::SevenDayModel(label.to_owned()))
    }

    /// The stored `quota_window` text.
    pub fn as_column(&self) -> String {
        match self {
            QuotaWindow::FiveHour => "five_hour".into(),
            QuotaWindow::SevenDay => "seven_day".into(),
            QuotaWindow::SevenDayModel(label) => format!("{SEVEN_DAY_MODEL_PREFIX}{label}"),
            QuotaWindow::Overage => "overage".into(),
            QuotaWindow::Api => "api".into(),
            QuotaWindow::Unknown => "unknown".into(),
        }
    }

    /// Parses a stored `quota_window` text (not `provider`, which is [`StatusWindow::Provider`]).
    pub fn parse_column(text: &str) -> Result<Self, InvalidQuotaWindow> {
        match text {
            "five_hour" => Ok(QuotaWindow::FiveHour),
            "seven_day" => Ok(QuotaWindow::SevenDay),
            "overage" => Ok(QuotaWindow::Overage),
            "api" => Ok(QuotaWindow::Api),
            "unknown" => Ok(QuotaWindow::Unknown),
            other => other
                .strip_prefix(SEVEN_DAY_MODEL_PREFIX)
                .and_then(QuotaWindow::seven_day_model)
                .ok_or(InvalidQuotaWindow),
        }
    }
}

/// The `provider_status.quota_window` column: a quota window, or the provider-wide row.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StatusWindow {
    /// A quota window's row.
    Window(QuotaWindow),
    /// The `provider` row: state that is not per window (auth, certification, disabled, backoff).
    Provider,
}

impl StatusWindow {
    /// The stored text (also spec 08's `provider.status_changed.window`).
    pub fn as_column(&self) -> String {
        match self {
            StatusWindow::Window(w) => w.as_column(),
            StatusWindow::Provider => PROVIDER_WINDOW.into(),
        }
    }

    /// Parses a stored `quota_window` text.
    pub fn parse_column(text: &str) -> Result<Self, InvalidQuotaWindow> {
        if text == PROVIDER_WINDOW {
            Ok(StatusWindow::Provider)
        } else {
            QuotaWindow::parse_column(text).map(StatusWindow::Window)
        }
    }
}

impl fmt::Display for StatusWindow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.as_column())
    }
}

string_enum! {
    /// The state of a status row (§10.1; also spec 08's `provider.status_changed` `from` and `to`).
    pub enum ProviderState {
        /// Usable.
        Available => "available",
        /// Usable, near its limit.
        Warning => "warning",
        /// Out of quota until `resets_at_ms`.
        Exhausted => "exhausted",
        /// Backing off after transient errors until `backoff_until_ms`.
        Backoff => "backoff",
        /// Needs a login.
        AuthRequired => "auth_required",
        /// Needs a passed self-test (for a CLI provider, a passed canary).
        Uncertified => "uncertified",
        /// Switched off in `routing.toml`.
        Disabled => "disabled",
    }
}

impl ProviderState {
    /// The order of §10.1's "worst row" (`Disabled` > `Uncertified` > `AuthRequired` > `Exhausted` >
    /// `Backoff` > `Warning` > `Available`): a higher rank is worse.
    pub const fn rank(self) -> u8 {
        match self {
            ProviderState::Available => 0,
            ProviderState::Warning => 1,
            ProviderState::Backoff => 2,
            ProviderState::Exhausted => 3,
            ProviderState::AuthRequired => 4,
            ProviderState::Uncertified => 5,
            ProviderState::Disabled => 6,
        }
    }
}

string_enum! {
    /// The status of a rate-limit observation (§10.1).
    pub enum RlStatus {
        /// Within the limit.
        Allowed => "allowed",
        /// Near the limit.
        AllowedWarning => "allowed_warning",
        /// Over the limit.
        Rejected => "rejected",
        /// A confirmation signal without a state of its own (a retry for `rate_limit`, a 429); it changes
        /// no row.
        Hint => "hint",
    }
}

string_enum! {
    /// Where a status row's quota information came from (`provider_status.source`).
    pub enum RlSource {
        /// A structured rate-limit event (claude `rate_limit_event`).
        RateLimitEvent => "rate_limit_event",
        /// Error text (codex, agy, a 429 result).
        ErrorText => "error_text",
        /// A usage command (agy `/usage`, the codex quota probe).
        UsageCommand => "usage_command",
        /// API rate-limit headers.
        HttpHeaders => "http_headers",
        /// The reset time is the unknown-reset cooldown of §10.3, not a vendor value.
        CooldownDefault => "cooldown_default",
    }
}

/// One rate-limit observation of a window (§10.1).
#[derive(Clone, Debug, PartialEq)]
pub struct RateLimitObservation {
    /// The window.
    pub window: QuotaWindow,
    /// Its status.
    pub status: RlStatus,
    /// Normalised to 0.0..=1.0.
    pub utilization: Option<f64>,
    /// When the window resets, if the vendor says.
    pub resets_at_ms: Option<EpochMs>,
    /// Where it came from.
    pub source: RlSource,
    /// When it was observed.
    pub observed_at_ms: EpochMs,
}

/// One `provider_status` row (spec 13 §6.2), one field per column under the column names.
#[derive(Clone, Debug, PartialEq)]
pub struct ProviderStatusRow {
    /// Primary key part 1.
    pub provider_id: ProviderId,
    /// Primary key part 2.
    pub quota_window: StatusWindow,
    /// The stored state (read it through [`ProviderStatusRow::effective_state`]).
    pub state: ProviderState,
    /// 0.0..=1.0.
    pub utilization: Option<f64>,
    /// Set whenever `state` is `Exhausted`.
    pub resets_at_ms: Option<EpochMs>,
    /// Set whenever `state` is `Backoff`.
    pub backoff_until_ms: Option<EpochMs>,
    /// Transient failures in a row.
    pub consecutive_failures: u32,
    /// Unknown-reset cooldown exponent.
    pub cooldown_step: u32,
    /// `None` for changes that do not come from a vendor signal (every `provider` row).
    pub source: Option<RlSource>,
    /// The class of the error that put the row in its state.
    pub last_error_class: Option<ProviderErrorClass>,
    /// When the row was last written.
    pub observed_at_ms: EpochMs,
    /// Scrubbed vendor fields; no prompt or stderr text.
    pub detail: Option<serde_json::Value>,
}

impl ProviderStatusRow {
    /// The row a missing one reads as: `Available`, no counters.
    pub fn available(provider_id: ProviderId, quota_window: StatusWindow, now_ms: EpochMs) -> Self {
        Self {
            provider_id,
            quota_window,
            state: ProviderState::Available,
            utilization: None,
            resets_at_ms: None,
            backoff_until_ms: None,
            consecutive_failures: 0,
            cooldown_step: 0,
            source: None,
            last_error_class: None,
            observed_at_ms: now_ms,
            detail: None,
        }
    }

    /// The state after lazy expiry: `Exhausted` with `resets_at_ms ≤ now` and `Backoff` with
    /// `backoff_until_ms ≤ now` read as `Available` (§10.1).
    pub fn effective_state(&self, now_ms: EpochMs) -> ProviderState {
        let passed = |t: Option<EpochMs>| t.is_none_or(|t| t <= now_ms);
        match self.state {
            ProviderState::Exhausted if passed(self.resets_at_ms) => ProviderState::Available,
            ProviderState::Backoff if passed(self.backoff_until_ms) => ProviderState::Available,
            s => s,
        }
    }

    /// The utilization while it is *active*: while `resets_at_ms > now`, or with no reset time while
    /// `observed_at_ms + max_unknown_reset_cooldown > now` (§10.1). An inactive one is ignored by the
    /// reserve check and routing.
    pub fn active_utilization(
        &self,
        now_ms: EpochMs,
        max_unknown_reset_cooldown_ms: u64,
    ) -> Option<f64> {
        let active = match self.resets_at_ms {
            Some(reset) => reset > now_ms,
            None => add_ms(self.observed_at_ms, max_unknown_reset_cooldown_ms) > now_ms,
        };
        self.utilization.filter(|_| active)
    }

    /// The spec 13 `provider_status` CHECK this row breaks, if any. A `seven_day_model:` label must match
    /// `[A-Za-z0-9._-]{1,64}` ([`QuotaWindow::SevenDayModel`] can be built without
    /// [`QuotaWindow::seven_day_model`]); utilization must be a number in 0..=1 (PostgreSQL's CHECK also
    /// refuses NaN).
    pub fn constraint_violation(&self) -> Option<&'static str> {
        if let StatusWindow::Window(QuotaWindow::SevenDayModel(label)) = &self.quota_window
            && !is_valid_model_label(label)
        {
            Some(
                "quota_window ~ '^(five_hour|seven_day|seven_day_model:[A-Za-z0-9._-]{1,64}|overage|api|unknown|provider)$'",
            )
        } else if self.utilization.is_some_and(|u| !(0.0..=1.0).contains(&u)) {
            Some("utilization IS NULL OR (utilization >= 0 AND utilization <= 1)")
        } else if self.state == ProviderState::Exhausted && self.resets_at_ms.is_none() {
            Some("state <> 'exhausted' OR resets_at_ms IS NOT NULL")
        } else if self.state == ProviderState::Backoff && self.backoff_until_ms.is_none() {
            Some("state <> 'backoff' OR backoff_until_ms IS NOT NULL")
        } else {
            None
        }
    }
}

/// The provider's effective state: the worst of its rows after lazy expiry; `Available` without rows
/// (§10.1).
pub fn effective_state(
    rows: &[ProviderStatusRow],
    provider: &ProviderId,
    now_ms: EpochMs,
) -> ProviderState {
    rows.iter()
        .filter(|r| &r.provider_id == provider)
        .map(|r| r.effective_state(now_ms))
        .max_by_key(|s| s.rank())
        .unwrap_or(ProviderState::Available)
}

/// The earliest moment when none of the provider's rows still blocks it: the maximum `resets_at_ms` over
/// its unexpired `Exhausted` rows and `backoff_until_ms` over its unexpired `Backoff` rows; `None` when
/// none blocks (§10.1).
pub fn blocked_until(
    rows: &[ProviderStatusRow],
    provider: &ProviderId,
    now_ms: EpochMs,
) -> Option<EpochMs> {
    rows.iter()
        .filter(|r| &r.provider_id == provider)
        .filter_map(|r| match r.effective_state(now_ms) {
            ProviderState::Exhausted => r.resets_at_ms,
            ProviderState::Backoff => r.backoff_until_ms,
            _ => None,
        })
        .max()
}

/// The unknown-reset cooldown (§10.3): `routing.toml` `defaults.unknown_reset_cooldown` and
/// `defaults.max_unknown_reset_cooldown`, in ms.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CooldownPolicy {
    /// The first cooldown.
    pub base_ms: u64,
    /// The longest cooldown.
    pub cap_ms: u64,
}

impl CooldownPolicy {
    /// `min(base × 2^step, cap)`.
    pub fn delay_ms(&self, step: u32) -> u64 {
        doubled(self.base_ms, step).min(self.cap_ms)
    }
}

/// The transient-error backoff for a row with `failures` transient errors in a row: `min(2 000 × 2^failures,
/// 300 000)` ms (§10.3).
pub fn backoff_delay_ms(failures: u32) -> u64 {
    doubled(BACKOFF_BASE_MS, failures).min(BACKOFF_CAP_MS)
}

fn doubled(base: u64, step: u32) -> u64 {
    base.checked_shl(step)
        .filter(|v| v >> step == base)
        .unwrap_or(u64::MAX)
}

fn add_ms(at: EpochMs, delta_ms: u64) -> EpochMs {
    at.saturating_add(i64::try_from(delta_ms).unwrap_or(i64::MAX))
}

/// A status event: one column of the §10.3 table.
#[derive(Clone, Debug, PartialEq)]
pub enum StatusEvent {
    /// "RL allowed", "RL warning(u)" and "RL rejected(t?)": an observation of one window. `Hint` changes
    /// nothing. A missing reset time on a rejection uses `cooldown`.
    RateLimit {
        /// The observation.
        obs: RateLimitObservation,
        /// The unknown-reset cooldown.
        cooldown: CooldownPolicy,
    },
    /// "quota error text(t?)": an exhaustion read from error text (codex, agy, a 429 result).
    QuotaErrorText {
        /// The window it names (`Unknown` when it names none).
        window: QuotaWindow,
        /// The reset time, if the text gives one.
        resets_at_ms: Option<EpochMs>,
        /// The unknown-reset cooldown.
        cooldown: CooldownPolicy,
    },
    /// "turn ok": a turn of the provider ended well. Applies to every row of the provider and resets the
    /// failure counter and the cooldown exponent.
    TurnOk,
    /// "transient error".
    TransientError {
        /// Its class.
        class: ProviderErrorClass,
    },
    /// "auth failure" (`AuthRequired` or `KeyringLocked`). For a CLI provider the store also sets
    /// `provider_profiles.login_status` to `logged_out` (`keyring_locked`).
    AuthFailure {
        /// Its class.
        class: ProviderErrorClass,
    },
    /// "gate/self-test fail": a lockdown violation, `ConfigDrift` or `VersionUncertified` seen in a turn or
    /// a self-test, or a failed canary (`canary = true`).
    GateFailed {
        /// The class (`LockdownViolation` for a violation).
        class: ProviderErrorClass,
        /// The failure is a finished canary's.
        canary: bool,
    },
    /// "self-test pass". For a CLI provider only a passed canary ends `Uncertified`.
    SelfTestPassed {
        /// The passed self-test was a canary.
        canary: bool,
    },
    /// "login ok".
    LoginOk,
    /// "config off": `enabled = false`.
    ConfigOff,
    /// "config on": `enabled = true` again; the row is `Uncertified` until a self-test passes.
    ConfigOn,
}

/// Which rows an event applies to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EventTarget {
    /// The row of one window (created if missing).
    Window(QuotaWindow),
    /// The `provider` row (created if missing).
    Provider,
    /// Every existing row of the provider.
    AllRows,
}

impl StatusEvent {
    /// The rows this event applies to.
    pub fn target(&self) -> EventTarget {
        match self {
            StatusEvent::RateLimit { obs, .. } => EventTarget::Window(obs.window.clone()),
            StatusEvent::QuotaErrorText { window, .. } => EventTarget::Window(window.clone()),
            StatusEvent::TurnOk => EventTarget::AllRows,
            _ => EventTarget::Provider,
        }
    }
}

/// Whether a row is held by the lockdown rule of §10.3: `Uncertified` (or `Disabled`) with
/// `last_error_class = lockdown_violation`. Such a row keeps its class and `observed_at_ms` through every
/// event but another lockdown violation and a finished canary, so the canary it needs stays due (§4.10).
pub fn is_lockdown_held(row: &ProviderStatusRow) -> bool {
    row.last_error_class == Some(ProviderErrorClass::LockdownViolation)
        && matches!(
            row.state,
            ProviderState::Uncertified | ProviderState::Disabled
        )
}

/// One row's next value under the §10.3 table, or `None` for a "–" cell and for an event that changes
/// nothing. The cell is chosen by the row's state after lazy expiry. `observed_at_ms` becomes `now_ms`,
/// except where the lockdown rule ([`is_lockdown_held`]) keeps it.
pub fn transition(
    row: &ProviderStatusRow,
    event: &StatusEvent,
    now_ms: EpochMs,
) -> Option<ProviderStatusRow> {
    use ProviderState::{
        AuthRequired, Available, Backoff, Disabled, Exhausted, Uncertified, Warning,
    };
    let st = row.effective_state(now_ms);
    let held = is_lockdown_held(row);
    let mut next = row.clone();
    // A lazily expired row is written back as what it reads as (`Available`).
    next.state = st;
    next.observed_at_ms = now_ms;
    match event {
        StatusEvent::RateLimit { obs, cooldown } => {
            if matches!(st, AuthRequired | Uncertified | Disabled) {
                return None;
            }
            match obs.status {
                RlStatus::Hint => return None,
                RlStatus::Allowed | RlStatus::AllowedWarning => {
                    next.state = if obs.status == RlStatus::Allowed {
                        Available
                    } else {
                        Warning
                    };
                    next.resets_at_ms = obs.resets_at_ms;
                    next.source = Some(obs.source);
                }
                RlStatus::Rejected => {
                    exhaust(&mut next, obs.resets_at_ms, obs.source, *cooldown, now_ms)
                }
            }
            next.utilization = obs.utilization;
        }
        StatusEvent::QuotaErrorText {
            resets_at_ms,
            cooldown,
            ..
        } => {
            if matches!(st, AuthRequired | Uncertified | Disabled) {
                return None;
            }
            exhaust(
                &mut next,
                *resets_at_ms,
                RlSource::ErrorText,
                *cooldown,
                now_ms,
            );
        }
        StatusEvent::TurnOk => {
            match st {
                Uncertified | Disabled => return None,
                AuthRequired | Backoff | Exhausted => next.state = Available,
                Available | Warning => {}
            }
            if row.state == Exhausted {
                next.resets_at_ms = None;
                next.utilization = None;
            }
            next.consecutive_failures = 0;
            next.cooldown_step = 0;
            let unchanged = ProviderStatusRow {
                observed_at_ms: row.observed_at_ms,
                ..settle(next.clone())
            };
            if &unchanged == row {
                return None;
            }
        }
        StatusEvent::TransientError { class } => {
            if !matches!(st, Available | Warning | Backoff) {
                return None;
            }
            next.state = Backoff;
            next.backoff_until_ms =
                Some(add_ms(now_ms, backoff_delay_ms(row.consecutive_failures)));
            next.consecutive_failures = row.consecutive_failures.saturating_add(1);
            next.last_error_class = Some(*class);
        }
        StatusEvent::AuthFailure { class } => {
            if matches!(st, Uncertified | Disabled) {
                return None;
            }
            next.state = AuthRequired;
            next.last_error_class = Some(*class);
        }
        StatusEvent::GateFailed { class, canary } => {
            if st == Disabled {
                return None;
            }
            if held {
                let auth = matches!(
                    class,
                    ProviderErrorClass::AuthRequired | ProviderErrorClass::KeyringLocked
                );
                let violation = *class == ProviderErrorClass::LockdownViolation;
                // Another violation, or a canary that finished without one and not for want of a login:
                // the row is written (its time moves), and the class stays `lockdown_violation`.
                if !(violation || (*canary && !auth)) {
                    return None;
                }
            } else {
                next.state = Uncertified;
                next.last_error_class = Some(*class);
            }
        }
        StatusEvent::SelfTestPassed { canary } => {
            if st != Uncertified || (!row.provider_id.is_api() && !canary) {
                return None;
            }
            next.state = Available;
        }
        StatusEvent::LoginOk => {
            if st != AuthRequired {
                return None;
            }
            next.state = Available;
        }
        StatusEvent::ConfigOff | StatusEvent::ConfigOn => {
            next.state = match (*event == StatusEvent::ConfigOff, st) {
                (true, Disabled) => return None,
                (true, _) => Disabled,
                (false, Disabled) => Uncertified,
                (false, _) => return None,
            };
            if held {
                next.observed_at_ms = row.observed_at_ms;
            }
        }
    }
    Some(settle(next))
}

/// The unknown-reset rule of §10.3 on a row becoming (or staying) `Exhausted`.
fn exhaust(
    next: &mut ProviderStatusRow,
    resets_at_ms: Option<EpochMs>,
    source: RlSource,
    cooldown: CooldownPolicy,
    now_ms: EpochMs,
) {
    next.state = ProviderState::Exhausted;
    match resets_at_ms {
        Some(t) => {
            next.resets_at_ms = Some(t);
            next.source = Some(source);
        }
        None => {
            next.resets_at_ms = Some(add_ms(now_ms, cooldown.delay_ms(next.cooldown_step)));
            next.cooldown_step = next.cooldown_step.saturating_add(1);
            next.source = Some(RlSource::CooldownDefault);
        }
    }
}

/// Clears what the new state no longer has: the backoff time outside `Backoff`, the error class in
/// `Available`.
fn settle(mut next: ProviderStatusRow) -> ProviderStatusRow {
    if next.state != ProviderState::Backoff {
        next.backoff_until_ms = None;
    }
    if next.state == ProviderState::Available {
        next.last_error_class = None;
    }
    next
}

#[cfg(test)]
mod tests;
