//! The router (spec 05 §12): the pure [`decide`] function of §12.2 and [`Router`], which loads the status
//! rows and profiles through the [`ProviderStateStore`] and runs it.
//!
//! The runtime calls the router once per turn attempt (spec 12 §4.2 step 3) and maps the decision:
//! `Use` starts the attempt, `WaitUntil` parks the run on `quota:{n}` (`waiting_quota`), `WaitForUnseal`
//! parks it on `unseal:{n}`, `WaitForLogin` on a login (`waiting_user`), and `NoEligibleProvider` fails
//! the run with the skip list. Until `m6-router` `routing.toml` holds only `claude` (§11), so a re-route
//! after an exclusion or a skip ends `NoEligibleProvider`, after a quota end it waits for the reset, and
//! after an auth failure it waits for a login (§12.3). `Router::hold` and `Router::reload` arrive with
//! `m6-router` (§12.4, §11); until then nothing holds a provider and the configuration is the one read at
//! boot.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::{Arc, PoisonError, RwLock};

use daromadar_types::{Clock, EpochMs, ProviderId};

use crate::error::StoreError;
use crate::harness::{LoginStatusKind, ProviderCapabilities, ToolPath};
use crate::quota::{ProviderState, ProviderStatusRow, blocked_until, effective_state};
use crate::reports::InitBaseline;
use crate::router_api::{Harnesses, RouteDecision, RouteNeeds, RouteRequest, SkipReason, ToolNeed};
use crate::routing::{OnAllExhausted, ProviderConfig, RoutingConfig};
use crate::state::{ProviderProfileRow, ProviderStateStore};
use crate::terms::terms_acknowledged;
use crate::types::ProviderKind;

/// The router (§12.1). It holds its configuration in a `std::sync::RwLock<Arc<RoutingConfig>>` (spec 00
/// row 27 lists no `arc-swap`): a read clones the `Arc` and drops the lock at once, so no lock is held
/// across an `.await`.
pub struct Router {
    cfg: RwLock<Arc<RoutingConfig>>,
    store: Arc<dyn ProviderStateStore>,
    harnesses: Arc<Harnesses>,
    #[expect(
        dead_code,
        reason = "Router::hold (m6-router) times its 60 s drain on the injected clock (§12.4)"
    )]
    clock: Arc<dyn Clock>,
}

impl fmt::Debug for Router {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Router")
            .field("cfg", &self.config())
            .field("harnesses", &self.harnesses)
            .finish_non_exhaustive()
    }
}

impl Router {
    /// A router over `cfg`, the provider state in `store` and the capabilities of `harnesses`.
    pub fn new(
        cfg: RoutingConfig,
        store: Arc<dyn ProviderStateStore>,
        harnesses: Arc<Harnesses>,
        clock: Arc<dyn Clock>,
    ) -> Router {
        Router {
            cfg: RwLock::new(Arc::new(cfg)),
            store,
            harnesses,
            clock,
        }
    }

    /// Loads the status rows and profiles through the [`ProviderStateStore`], then runs [`decide`] (§12.1).
    ///
    /// A store failure routes nowhere: the decision is `NoEligibleProvider` with an empty skip list. The
    /// runtime must not call this method in `run_turn` step 3. Spec 12 §4.2 step 3 turns
    /// `NoEligibleProvider` into `Abort`, so a short database outage would fail the run for good, while
    /// spec 12 §9 retries a step on `Store(Unavailable | Backend)`. §12.1 gives `route` no way to report a
    /// store failure; this gap is reported and still open. Until it is settled, a caller that must tell a
    /// store failure from a routing answer uses [`Router::try_route`].
    pub async fn route(&self, req: RouteRequest) -> RouteDecision {
        self.try_route(&req)
            .await
            .unwrap_or_else(|_| RouteDecision::NoEligibleProvider {
                skipped: Vec::new(),
            })
    }

    /// [`Router::route`] that returns a store failure instead of turning it into `NoEligibleProvider`, so
    /// the runtime can treat it like its other store errors (`Unavailable` and `Backend` retry the step,
    /// spec 12 §9). Spec 05 §12.1 does not list this method yet (the gap reported on [`Router::route`]).
    pub async fn try_route(&self, req: &RouteRequest) -> Result<RouteDecision, StoreError> {
        let cfg = self.config();
        let status = self.store.load_status().await?;
        let mut profiles = Vec::new();
        for id in cfg.providers.keys() {
            if let Some(profile) = self.store.load_profile(id).await? {
                profiles.push(profile);
            }
        }
        let caps: BTreeMap<ProviderId, ProviderCapabilities> = self
            .harnesses
            .0
            .iter()
            .map(|(id, h)| (id.clone(), h.capabilities()))
            .collect();
        // Nothing holds a provider before `Router::hold` exists (m6-router, §12.4).
        Ok(decide(
            &cfg,
            &caps,
            &profiles,
            &status,
            &BTreeSet::new(),
            req,
        ))
    }

    fn config(&self) -> Arc<RoutingConfig> {
        Arc::clone(&self.cfg.read().unwrap_or_else(PoisonError::into_inner))
    }
}

/// The §12.2 algorithm: a pure function of the configuration, the capabilities, the profiles, the status
/// rows, the held set and the request. No I/O and no clock: `now` is `req.now_ms`. It never returns
/// `WaitUntil { at_ms }` with `at_ms ≤ req.now_ms`.
///
/// A role that `routing.toml` does not define gives `NoEligibleProvider` with an empty skip list.
pub fn decide(
    cfg: &RoutingConfig,
    caps: &BTreeMap<ProviderId, ProviderCapabilities>,
    profiles: &[ProviderProfileRow],
    status: &[ProviderStatusRow],
    held: &BTreeSet<ProviderId>,
    req: &RouteRequest,
) -> RouteDecision {
    let role_name = req.role.as_deref().unwrap_or(&cfg.defaults.role);
    let Some(role) = cfg.roles.get(role_name) else {
        return RouteDecision::NoEligibleProvider {
            skipped: Vec::new(),
        };
    };
    let unattended = req.trigger.is_unattended();
    let mut chain = role.chain.clone();
    let sticky = cfg.defaults.sticky
        && req
            .previous_provider
            .as_ref()
            .is_some_and(|prev| chain.contains(prev));
    if sticky
        && let Some(pos) = chain
            .iter()
            .position(|p| Some(p) == req.previous_provider.as_ref())
    {
        let prev = chain.remove(pos);
        chain.insert(0, prev);
    }
    let mut skipped = Vec::new();
    for p in &chain {
        let ctx = Candidate {
            id: p,
            cfg: cfg.providers.get(p),
            caps: caps.get(p),
            profile: profiles.iter().find(|r| &r.provider_id == p),
            status,
            held,
            req,
            unattended,
            max_unknown_reset_cooldown_ms: cfg.defaults.max_unknown_reset_cooldown.as_ms(),
        };
        match ctx.skip() {
            Some(reason) => skipped.push((p.clone(), reason)),
            None => {
                // `skip` returns `None` only for a provider the configuration defines.
                let pc = ctx.cfg;
                let model = role
                    .models
                    .get(p)
                    .map(String::as_str)
                    .or_else(|| pc.and_then(ProviderConfig::default_model))
                    .filter(|m| !m.is_empty())
                    .map(str::to_owned);
                let effort = role
                    .effort
                    .get(p)
                    .copied()
                    .or_else(|| pc.and_then(|c| c.effort));
                return RouteDecision::Use {
                    provider: p.clone(),
                    model,
                    effort,
                    sticky: sticky && req.previous_provider.as_ref() == Some(p),
                };
            }
        }
    }
    let wake = skipped
        .iter()
        .filter_map(|(_, reason)| match reason {
            SkipReason::Exhausted { resets_at_ms } => Some(*resets_at_ms),
            SkipReason::Backoff { until_ms } => Some(*until_ms),
            SkipReason::ReserveReached { wake_at_ms, .. } => Some(*wake_at_ms),
            _ => None,
        })
        // All later than now by construction; the filter keeps the guarantee whatever a row holds.
        .filter(|t| *t > req.now_ms)
        .min();
    if let Some(at_ms) = wake
        && cfg.defaults.on_all_exhausted == OnAllExhausted::SleepUntilEarliestReset
    {
        return RouteDecision::WaitUntil { at_ms, skipped };
    }
    let any = |pred: fn(&SkipReason) -> bool| skipped.iter().any(|(_, r)| pred(r));
    if any(|r| *r == SkipReason::VaultSealed) {
        RouteDecision::WaitForUnseal { skipped }
    } else if any(|r| matches!(r, SkipReason::AuthRequired | SkipReason::KeyringLocked)) {
        RouteDecision::WaitForLogin { skipped }
    } else {
        RouteDecision::NoEligibleProvider { skipped }
    }
}

/// One provider of the chain, with everything §12.2 reads about it.
struct Candidate<'a> {
    id: &'a ProviderId,
    cfg: Option<&'a ProviderConfig>,
    caps: Option<&'a ProviderCapabilities>,
    profile: Option<&'a ProviderProfileRow>,
    status: &'a [ProviderStatusRow],
    held: &'a BTreeSet<ProviderId>,
    req: &'a RouteRequest,
    unattended: bool,
    max_unknown_reset_cooldown_ms: u64,
}

impl Candidate<'_> {
    /// Why §12.2 skips the provider, in the order it checks; `None` when it is eligible.
    fn skip(&self) -> Option<SkipReason> {
        let now = self.req.now_ms;
        if self.req.exclude.contains(self.id) {
            return Some(SkipReason::Excluded);
        }
        let st = effective_state(self.status, self.id, now);
        // A chain entry the configuration does not define is treated as switched off. So is a provider whose
        // stored state is still `disabled` (the `config on` of §10.3 has not been applied yet). §12.2 skips
        // `Disabled` only when `!cfg[p].enabled`. Read literally, it would route to a row that §10.3 keeps
        // out until a self-test passes ("Uncertified until self-test"). The state clause is reported as a
        // gap in §12.2 for the spec pull request.
        let Some(cfg) = self
            .cfg
            .filter(|c| c.enabled && st != ProviderState::Disabled)
        else {
            return Some(SkipReason::Disabled);
        };
        if self.held.contains(self.id) {
            return Some(SkipReason::Held);
        }
        let cli = cfg.kind.is_cli();
        if cli && !self.profile.is_some_and(terms_acknowledged) {
            return Some(SkipReason::TermsNotAcknowledged);
        }
        if self.unattended && !cfg.allow_unattended {
            return Some(SkipReason::UnattendedNotAllowed);
        }
        if !self.caps.is_some_and(|c| satisfies(c, &self.req.needs)) {
            return Some(SkipReason::MissingCapability);
        }
        if st == ProviderState::Uncertified || self.uncertified_profile(cfg) {
            return Some(SkipReason::Uncertified);
        }
        let login = self.profile.map(|p| p.login_status);
        if login == Some(LoginStatusKind::KeyringLocked) {
            return Some(SkipReason::KeyringLocked);
        }
        if st == ProviderState::AuthRequired
            || (cli
                && matches!(
                    login,
                    Some(LoginStatusKind::LoggedOut | LoginStatusKind::Unknown)
                ))
        {
            return Some(SkipReason::AuthRequired);
        }
        if self.req.vault_sealed && self.profile.is_some_and(|p| p.credential_handle.is_some()) {
            return Some(SkipReason::VaultSealed);
        }
        let blocked = || blocked_until(self.status, self.id, now).unwrap_or(now.saturating_add(1));
        match st {
            ProviderState::Exhausted => {
                return Some(SkipReason::Exhausted {
                    resets_at_ms: blocked(),
                });
            }
            ProviderState::Backoff => {
                return Some(SkipReason::Backoff {
                    until_ms: blocked(),
                });
            }
            _ => {}
        }
        let limit = if self.unattended {
            cfg.reserve_utilization
        } else {
            cfg.interactive_ceiling
        };
        self.reserve(limit)
    }

    /// The certification predicates of §12.2 that read the profile (§4.10): a claude baseline without an
    /// `apiKeySource` for the configured auth mode, and for a CLI provider a certified pair that is absent
    /// or differs from the resolved one. (The codex model check arrives with the codex adapter, M6.)
    fn uncertified_profile(&self, cfg: &ProviderConfig) -> bool {
        let certified = |p: &ProviderProfileRow| {
            let pair = p.certified_version.is_some()
                && p.certified_version == p.cli_version
                && p.certified_binary_sha256 == p.binary_sha256;
            let baseline = p
                .init_baseline
                .as_ref()
                .and_then(InitBaseline::claude)
                .is_some_and(|b| b.api_key_source.contains_key(&cfg.auth));
            pair && (cfg.kind != ProviderKind::ClaudeCli || baseline)
        };
        cfg.kind.is_cli() && self.profile.is_none_or(|p| !certified(p))
    }

    /// `ReserveReached` when the highest active utilization of the provider's windows (§10.1) reaches
    /// `limit` (§10.4). Its wake time is the latest of the wake times of the windows at or over the limit:
    /// a window's reset, or `observed_at_ms + max_unknown_reset_cooldown` when the reset is unknown.
    fn reserve(&self, limit: f64) -> Option<SkipReason> {
        let now = self.req.now_ms;
        let cooldown = self.max_unknown_reset_cooldown_ms;
        let active: Vec<(f64, EpochMs)> = self
            .status
            .iter()
            .filter(|r| &r.provider_id == self.id)
            .filter_map(|r| {
                let u = r.active_utilization(now, cooldown)?;
                let wake = r.resets_at_ms.unwrap_or_else(|| {
                    r.observed_at_ms
                        .saturating_add(i64::try_from(cooldown).unwrap_or(i64::MAX))
                });
                Some((u, wake))
            })
            .collect();
        let utilization = active.iter().map(|(u, _)| *u).fold(f64::NAN, f64::max);
        let wake_at_ms = active
            .iter()
            .filter(|(u, _)| *u >= limit)
            .map(|(_, w)| *w)
            .max()?;
        Some(SkipReason::ReserveReached {
            utilization,
            wake_at_ms,
        })
    }
}

/// Whether a provider with `caps` can serve a turn with `needs` (§12.2 `MissingCapability`).
fn satisfies(caps: &ProviderCapabilities, needs: &RouteNeeds) -> bool {
    let tools = match needs.tools {
        ToolNeed::Mcp => caps.tool_path == ToolPath::McpHttp,
        ToolNeed::InProcess => caps.tool_path == ToolPath::InProcess,
        ToolNeed::NoneOk => caps.tool_less_turns,
    };
    tools
        && (!needs.structured_output || caps.structured_output)
        && (!needs.image_input || caps.image_input)
}

#[cfg(test)]
mod tests;
