//! [`McpCanaryTokens`]: in-memory bearers for the canary self-test (spec 16 §4.2a, spec 05 §4.10).
//!
//! A self-test turn has no run, no attempt and no `turns` row, so [`TurnCredentials`] cannot find its bearer.
//! This registry mints one with [`McpToken::generate`] and holds only its hash, at most one per provider (a
//! second `open` ends the first), until the [`CanaryGuard`] is dropped or `now ≥ expires_at_ms`. Then the bearer
//! gets 401 like any unknown token. Nothing is written to a store, and nothing survives a restart. The perimeter
//! asks this registry first, with the same constant-time compare; a canary hash never reaches the
//! [`AuthCache`](crate::AuthCache) or [`TurnCredentials`], and the [`Principal::Canary`](crate::Principal) it
//! makes has no binding, so nothing under it is ever dispatched. An ended bearer's hash is kept as retired (the
//! last [`RETIRED_KEPT`] of them), so its 401 comes from this registry and its hash is not asked of the store
//! either.
//!
//! [`TurnCredentials`]: daromadar_types::dispatch::TurnCredentials

use crate::auth::token_hash_eq;
use daromadar_types::dispatch::{
    CanaryEndpoint, CanaryGuard, CanaryTokens, CanaryUnavailable, McpToken, TokenHash,
};
use daromadar_types::{Clock, Entropy, ProviderId};
use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use tokio_util::sync::CancellationToken;

/// How many ended canary hashes the registry keeps, so that their 401 comes from it.
pub const RETIRED_KEPT: usize = 64;

/// What the registry knows about a bearer hash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CanaryCheck {
    /// A live canary bearer of this provider.
    Live(ProviderId),
    /// An ended canary bearer: 401, without asking the turn lookup.
    Retired,
    /// Not a canary bearer this registry remembers.
    Unknown,
}

/// The canary bearer registry; the one implementation of [`CanaryTokens`].
pub struct McpCanaryTokens {
    clock: Arc<dyn Clock>,
    entropy: Arc<dyn Entropy>,
    expected_tools: Vec<String>,
    client_timeout_ms: u64,
    state: Mutex<CanaryState>,
}

#[derive(Default)]
struct CanaryState {
    /// `Some(url)` while the listener serves.
    url: Option<String>,
    entries: Vec<CanaryEntry>,
    /// Hashes of ended bearers, oldest first, at most [`RETIRED_KEPT`].
    retired: VecDeque<TokenHash>,
}

impl CanaryState {
    fn retire(&mut self, entry: CanaryEntry) {
        entry.alive.cancel();
        if self.retired.len() == RETIRED_KEPT {
            self.retired.pop_front();
        }
        self.retired.push_back(entry.hash);
    }
}

struct CanaryEntry {
    provider: ProviderId,
    hash: TokenHash,
    expires_at_ms: i64,
    /// Cancelled when the guard is dropped, a second `open` replaces the entry, or the listener stops.
    alive: CancellationToken,
}

impl CanaryEntry {
    fn live(&self, now: i64) -> bool {
        !self.alive.is_cancelled() && now < self.expires_at_ms
    }
}

impl fmt::Debug for McpCanaryTokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpCanaryTokens")
            .field("expected_tools", &self.expected_tools)
            .field("client_timeout_ms", &self.client_timeout_ms)
            .finish_non_exhaustive()
    }
}

impl McpCanaryTokens {
    /// A registry that hands out `expected_tools` (the descriptor names, as a turn sees them) and
    /// `client_timeout_ms` (`mcp.client_timeout`) with each bearer. It serves nothing until the listener is up.
    pub fn new(
        clock: Arc<dyn Clock>,
        entropy: Arc<dyn Entropy>,
        expected_tools: Vec<String>,
        client_timeout_ms: u64,
    ) -> Self {
        Self {
            clock,
            entropy,
            expected_tools,
            client_timeout_ms,
            state: Mutex::new(CanaryState::default()),
        }
    }

    /// The listener serves at `url`: `open` mints bearers from now on.
    pub(crate) fn set_serving(&self, url: String) {
        self.lock().url = Some(url);
    }

    /// The listener stopped: `open` fails again, and every bearer ends.
    pub(crate) fn stop_serving(&self) {
        let mut state = self.lock();
        state.url = None;
        let ended = std::mem::take(&mut state.entries);
        for entry in ended {
            state.retire(entry);
        }
    }

    /// What the registry knows about `hash`. Every live and retired hash is compared in constant time.
    pub(crate) fn verify(&self, hash: &TokenHash) -> CanaryCheck {
        let now = self.clock.now_ms();
        let mut state = self.lock();
        let (live, ended): (Vec<CanaryEntry>, Vec<CanaryEntry>) =
            state.entries.drain(..).partition(|e| e.live(now));
        state.entries = live;
        for entry in ended {
            state.retire(entry);
        }
        let mut found = CanaryCheck::Unknown;
        for entry in &state.entries {
            if bool::from(token_hash_eq(&entry.hash, hash)) {
                found = CanaryCheck::Live(entry.provider.clone());
            }
        }
        let mut retired = false;
        for old in &state.retired {
            retired |= bool::from(token_hash_eq(old, hash));
        }
        if retired && found == CanaryCheck::Unknown {
            found = CanaryCheck::Retired;
        }
        found
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, CanaryState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl CanaryTokens for McpCanaryTokens {
    fn open(
        &self,
        provider: &ProviderId,
        expires_at_ms: i64,
    ) -> Result<CanaryEndpoint, CanaryUnavailable> {
        let mut state = self.lock();
        let url = state.url.clone().ok_or(CanaryUnavailable)?;
        let (bearer, hash) = McpToken::generate(&*self.entropy);
        if let Some(i) = state.entries.iter().position(|e| &e.provider == provider) {
            let replaced = state.entries.swap_remove(i);
            state.retire(replaced);
        }
        let alive = CancellationToken::new();
        state.entries.push(CanaryEntry {
            provider: provider.clone(),
            hash,
            expires_at_ms,
            alive: alive.clone(),
        });
        Ok(CanaryEndpoint {
            url,
            bearer,
            expected_tools: self.expected_tools.clone(),
            client_timeout_ms: self.client_timeout_ms,
            guard: CanaryGuard(alive.drop_guard()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{RowState, Setup};
    use daromadar_types::dispatch::hash_presented;

    fn hash_of(endpoint: &CanaryEndpoint) -> TokenHash {
        hash_presented(endpoint.bearer.expose()).unwrap()
    }

    #[test]
    fn canary_open_before_listener_is_err() {
        let s = Setup::new();
        let canary = s.new_canary();
        assert!(
            canary
                .open(&ProviderId::claude(), s.now() + 60_000)
                .is_err()
        );
        canary.set_serving("http://127.0.0.1:4242/mcp".into());
        let endpoint = canary
            .open(&ProviderId::claude(), s.now() + 60_000)
            .unwrap();
        assert_eq!(endpoint.url, "http://127.0.0.1:4242/mcp");
        assert_eq!(endpoint.expected_tools, s.tool_names());
        assert_eq!(endpoint.client_timeout_ms, 600_000);
        assert_eq!(endpoint.bearer.expose().len(), McpToken::LEN);
        let hash = hash_of(&endpoint);
        assert_eq!(
            canary.verify(&hash),
            CanaryCheck::Live(ProviderId::claude())
        );
        // Once the listener stops, nothing opens and the open bearer is dead.
        canary.stop_serving();
        assert!(
            canary
                .open(&ProviderId::claude(), s.now() + 60_000)
                .is_err()
        );
        assert_eq!(canary.verify(&hash), CanaryCheck::Retired);
    }

    #[test]
    fn canary_bearer_dead_after_guard_drop_and_expiry() {
        let s = Setup::new();
        let canary = s.serving_canary();
        let endpoint = canary
            .open(&ProviderId::claude(), s.now() + 60_000)
            .unwrap();
        let hash = hash_of(&endpoint);
        assert_eq!(
            canary.verify(&hash),
            CanaryCheck::Live(ProviderId::claude())
        );
        drop(endpoint.guard);
        assert_eq!(canary.verify(&hash), CanaryCheck::Retired);

        let endpoint = canary.open(&ProviderId::claude(), s.now() + 1_000).unwrap();
        let hash = hash_of(&endpoint);
        s.clock.advance_ms(999);
        assert_eq!(
            canary.verify(&hash),
            CanaryCheck::Live(ProviderId::claude())
        );
        s.clock.advance_ms(1);
        assert_eq!(
            canary.verify(&hash),
            CanaryCheck::Retired,
            "now >= expires_at_ms"
        );
        drop(endpoint);
    }

    #[test]
    fn canary_second_open_ends_first() {
        let s = Setup::new();
        let canary = s.serving_canary();
        let first = canary
            .open(&ProviderId::claude(), s.now() + 60_000)
            .unwrap();
        let other = canary.open(&ProviderId::agy(), s.now() + 60_000).unwrap();
        let second = canary
            .open(&ProviderId::claude(), s.now() + 60_000)
            .unwrap();
        assert_eq!(canary.verify(&hash_of(&first)), CanaryCheck::Retired);
        assert_eq!(
            canary.verify(&hash_of(&second)),
            CanaryCheck::Live(ProviderId::claude())
        );
        assert_eq!(
            canary.verify(&hash_of(&other)),
            CanaryCheck::Live(ProviderId::agy())
        );
        // Dropping the replaced bearer's guard does not end its successor.
        drop(first);
        assert_eq!(
            canary.verify(&hash_of(&second)),
            CanaryCheck::Live(ProviderId::claude())
        );
    }

    #[test]
    fn turn_token_never_matches_registry() {
        let s = Setup::new();
        let canary = s.serving_canary();
        let _endpoint = canary
            .open(&ProviderId::claude(), s.now() + 60_000)
            .unwrap();
        let (_, turn_hash) = s.mint_row(RowState::Running);
        assert_eq!(canary.verify(&turn_hash), CanaryCheck::Unknown);
        assert!(format!("{canary:?}").contains("McpCanaryTokens"));
    }

    #[test]
    fn retired_hashes_are_bounded() {
        let s = Setup::new();
        let canary = s.serving_canary();
        let first = hash_of(
            &canary
                .open(&ProviderId::claude(), s.now() + 60_000)
                .unwrap(),
        );
        for _ in 0..=RETIRED_KEPT {
            drop(
                canary
                    .open(&ProviderId::claude(), s.now() + 60_000)
                    .unwrap(),
            );
        }
        // More than RETIRED_KEPT bearers ended after the first one, so it is forgotten: Unknown, and the turn
        // lookup answers it (with 401, as it has no row).
        assert_eq!(canary.verify(&first), CanaryCheck::Unknown);
    }
}
