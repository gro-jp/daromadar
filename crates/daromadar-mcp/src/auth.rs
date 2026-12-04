//! Per-turn bearer verification (spec 16 §4.2): [`AuthCache`] over the runtime's
//! [`TurnCredentials`], and the [`AuthContext`] the perimeter attaches to every request it forwards.
//!
//! The cache is an optimisation, never the source of truth: the durable token hash on `daromadar.turns` is
//! (specs 12, 13). It keeps positive lookups only, for at most `mcp.auth_cache_ttl`, and drops a turn's or a
//! run's entries when [`McpAttemptWatch`](crate::McpAttemptWatch) reports the attempt or run ended.

use daromadar_types::dispatch::{AuthenticatedTurn, TokenHash, TurnBinding, TurnCredentials};
use daromadar_types::{Clock, ProviderId, RunId, TurnId};
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use subtle::ConstantTimeEq as _;

/// The first 8 bytes of a token hash: identifies a bearer in the in-flight index and in logs without revealing
/// anything about the token (spec 16 §4.2).
#[derive(Copy, Clone, PartialEq, Eq, Hash)]
pub struct TokenKey(pub [u8; 8]);

impl TokenKey {
    /// The key of a token hash.
    pub fn of(hash: &TokenHash) -> TokenKey {
        let mut key = [0u8; 8];
        key.copy_from_slice(&hash.0[..8]);
        TokenKey(key)
    }
}

impl fmt::Debug for TokenKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TokenKey(")?;
        for b in self.0 {
            write!(f, "{b:02x}")?;
        }
        f.write_str(")")
    }
}

/// Who a verified bearer belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Principal {
    /// A turn attempt's bearer: calls are dispatched under this binding.
    Turn(TurnBinding),
    /// A canary self-test bearer (spec 16 §4.2a). It has no binding, so it can never be dispatched.
    Canary(ProviderId),
}

/// The authenticated caller of one request, put into the request's extensions by the perimeter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthContext {
    /// The principal.
    pub principal: Principal,
    /// The bearer's [`TokenKey`].
    pub token_key: TokenKey,
}

/// Why a bearer was refused. The perimeter answers every `Invalid` with the same 401 and `Store` with 503.
#[derive(Copy, Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum AuthError {
    /// Missing, malformed, unknown, expired, ended-attempt or closed-gate bearer: all the same.
    #[error("invalid bearer")]
    Invalid,
    /// The credential store could not be reached.
    #[error("the credential store is unavailable")]
    Store,
}

/// The constant-time comparator of token hashes (spec 16 §4.2 step 3, SEC-NET-11). It returns
/// [`subtle::Choice`], so a caller cannot branch on a short-circuiting `==` by accident.
pub(crate) fn token_hash_eq(a: &TokenHash, b: &TokenHash) -> subtle::Choice {
    a.0.ct_eq(&b.0)
}

/// The positive-lookup cache in front of [`TurnCredentials`] (spec 16 §4.2).
pub struct AuthCache {
    clock: Arc<dyn Clock>,
    max_entries: usize,
    max_age_ms: u64,
    state: Mutex<CacheState>,
}

#[derive(Default)]
struct CacheState {
    entries: HashMap<TokenHash, CacheEntry>,
    /// Use counter for the least-recently-used eviction.
    tick: u64,
    /// Bumped by every `forget_*`: a lookup that was running across a revocation is answered but not cached.
    revocations: u64,
}

struct CacheEntry {
    turn: AuthenticatedTurn,
    cached_at_ms: i64,
    last_used: u64,
}

impl fmt::Debug for AuthCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthCache")
            .field("max_entries", &self.max_entries)
            .field("max_age_ms", &self.max_age_ms)
            .finish_non_exhaustive()
    }
}

impl AuthCache {
    /// A cache of at most `max_entries` positive lookups (`mcp.auth_cache_entries`), each served for at most
    /// `max_age_ms` (`mcp.auth_cache_ttl`). `max_entries = 0` caches nothing.
    pub fn new(clock: Arc<dyn Clock>, max_entries: usize, max_age_ms: u64) -> Self {
        Self {
            clock,
            max_entries,
            max_age_ms,
            state: Mutex::new(CacheState::default()),
        }
    }

    /// Verifies a presented bearer value (spec 16 §4.2 steps 1 to 4): the `dmcp_` format and SHA-256, the cache
    /// or else [`TurnCredentials::lookup`] (only positive answers are cached), a constant-time compare of the
    /// returned hash, and `clock.now_ms() < expires_at_ms`.
    pub async fn verify(
        &self,
        presented: &str,
        creds: &dyn TurnCredentials,
    ) -> Result<AuthContext, AuthError> {
        let hash =
            daromadar_types::dispatch::hash_presented(presented).ok_or(AuthError::Invalid)?;
        self.verify_hash(&hash, creds).await
    }

    /// [`Self::verify`] after step 1, for a caller that already hashed the bearer (the perimeter checks the
    /// canary registry with the same hash first).
    pub(crate) async fn verify_hash(
        &self,
        hash: &TokenHash,
        creds: &dyn TurnCredentials,
    ) -> Result<AuthContext, AuthError> {
        let now = self.clock.now_ms();
        let (cached, revocations) = self.cached(hash, now);
        if let Some(turn) = cached {
            return accept(hash, turn, now);
        }
        let turn = match creds.lookup(hash, now).await {
            Ok(Some(turn)) => turn,
            Ok(None) => return Err(AuthError::Invalid),
            Err(_) => return Err(AuthError::Store),
        };
        let now = self.clock.now_ms();
        let ctx = accept(hash, turn.clone(), now)?;
        self.insert(*hash, turn, now, revocations);
        Ok(ctx)
    }

    /// Drops every cached entry of the turn attempt `turn_id`.
    pub fn forget_turn(&self, turn_id: TurnId) {
        let mut state = self.lock();
        state
            .entries
            .retain(|_, e| e.turn.binding.turn_id != turn_id);
        state.revocations = state.revocations.wrapping_add(1);
    }

    /// Drops every cached entry of the run `run_id`.
    pub fn forget_run(&self, run_id: RunId) {
        let mut state = self.lock();
        state.entries.retain(|_, e| e.turn.binding.run_id != run_id);
        state.revocations = state.revocations.wrapping_add(1);
    }

    /// The cached turn for `hash` if its entry is no older than `max_age_ms` and unexpired, and the current
    /// revocation count. A stale or expired entry is removed.
    fn cached(&self, hash: &TokenHash, now: i64) -> (Option<AuthenticatedTurn>, u64) {
        let mut guard = self.lock();
        let state = &mut *guard;
        state.tick = state.tick.wrapping_add(1);
        let tick = state.tick;
        let revocations = state.revocations;
        let fresh = match state.entries.get_mut(hash) {
            None => return (None, revocations),
            Some(entry) => {
                let age_ms = now.saturating_sub(entry.cached_at_ms);
                let too_old = u64::try_from(age_ms).map_or(true, |age| age > self.max_age_ms);
                if too_old || now >= entry.turn.expires_at_ms {
                    None
                } else {
                    entry.last_used = tick;
                    Some(entry.turn.clone())
                }
            }
        };
        if fresh.is_none() {
            state.entries.remove(hash);
        }
        (fresh, revocations)
    }

    fn insert(&self, hash: TokenHash, turn: AuthenticatedTurn, now: i64, revocations_seen: u64) {
        if self.max_entries == 0 {
            return;
        }
        let mut guard = self.lock();
        let state = &mut *guard;
        if state.revocations != revocations_seen {
            return;
        }
        if !state.entries.contains_key(&hash) && state.entries.len() >= self.max_entries {
            let oldest = state
                .entries
                .iter()
                .min_by_key(|(_, e)| e.last_used)
                .map(|(h, _)| *h);
            if let Some(oldest) = oldest {
                state.entries.remove(&oldest);
            }
        }
        state.tick = state.tick.wrapping_add(1);
        let last_used = state.tick;
        state.entries.insert(
            hash,
            CacheEntry {
                turn,
                cached_at_ms: now,
                last_used,
            },
        );
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, CacheState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.lock().entries.len()
    }
}

/// Steps 3 and 4: the returned hash equals the presented one (constant time) and the token is unexpired.
fn accept(hash: &TokenHash, turn: AuthenticatedTurn, now: i64) -> Result<AuthContext, AuthError> {
    let same: bool = token_hash_eq(&turn.token_hash, hash).into();
    if !same || now >= turn.expires_at_ms {
        return Err(AuthError::Invalid);
    }
    Ok(AuthContext {
        principal: Principal::Turn(turn.binding),
        token_key: TokenKey::of(hash),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{RowState, Setup, send, tools_list};
    use axum::http::{StatusCode, header};
    use daromadar_types::dispatch::{AttemptRevocations as _, McpToken};

    #[test]
    fn verify_uses_constant_time_compare() {
        let a = TokenHash([7; 32]);
        let choice: subtle::Choice = token_hash_eq(&a, &a);
        assert!(bool::from(choice));
        // A difference in any single byte, first or last included, is seen.
        for i in 0..32 {
            let mut b = a;
            b.0[i] ^= 0x01;
            assert!(!bool::from(token_hash_eq(&a, &b)), "byte {i}");
        }
    }

    #[tokio::test]
    async fn store_answer_for_another_hash_is_refused() {
        let s = Setup::new();
        let (token, _) = s.mint_row(RowState::Running);
        let (_, other_hash) = s.mint_row(RowState::Running);
        s.creds.answer_with_hash(other_hash);
        assert_eq!(
            s.cache.verify(token.expose(), &*s.creds).await,
            Err(AuthError::Invalid)
        );
        assert_eq!(s.cache.len(), 0, "a refused answer is not cached");
    }

    #[tokio::test]
    async fn expiry_uses_injected_clock() {
        let s = Setup::new();
        let (token, _) = s.mint_row_expiring(RowState::Running, s.now() + 1_000);
        assert!(s.cache.verify(token.expose(), &*s.creds).await.is_ok());
        s.clock.advance_ms(999);
        assert!(s.cache.verify(token.expose(), &*s.creds).await.is_ok());
        s.clock.advance_ms(1);
        assert_eq!(
            s.cache.verify(token.expose(), &*s.creds).await,
            Err(AuthError::Invalid)
        );
        // Also when the store still answers with the (now expired) row: the cache checks the expiry itself.
        s.creds.ignore_expiry(true);
        assert_eq!(
            s.cache.verify(token.expose(), &*s.creds).await,
            Err(AuthError::Invalid)
        );
    }

    #[tokio::test]
    async fn ended_turn_lookup_none_401() {
        let s = Setup::new();
        for state in [RowState::Finished, RowState::Abandoned] {
            let (token, _) = s.mint_row(state);
            assert_eq!(
                s.cache.verify(token.expose(), &*s.creds).await,
                Err(AuthError::Invalid),
                "{state:?}"
            );
        }
        // In a running process: a token that authenticated is refused once its attempt was abandoned.
        let (token, hash) = s.mint_row(RowState::Running);
        assert!(s.cache.verify(token.expose(), &*s.creds).await.is_ok());
        let binding = s.creds.binding(&hash);
        s.creds.set_state(&hash, RowState::Abandoned);
        s.watch.attempt_ended(binding.turn_id);
        assert_eq!(
            s.cache.verify(token.expose(), &*s.creds).await,
            Err(AuthError::Invalid)
        );

        // C17 (RESOLUTIONS R24): after a restart. The startup reconciler abandoned the attempt the previous
        // process left open before the listener started, and the new process's cache is empty. The orphaned
        // child's request gets the same 401 as any unknown token.
        let restarted = Setup::new();
        let (token, _) = restarted.mint_row(RowState::Abandoned);
        let reply = send(&restarted.router(), tools_list(Some(token.expose()))).await;
        assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
        assert_eq!(
            reply.header(header::WWW_AUTHENTICATE.as_str()),
            Some(r#"Bearer error="invalid_token""#)
        );
        assert!(reply.body.is_empty());
        assert_eq!(restarted.cache.len(), 0);
        assert!(restarted.inner.seen().is_empty(), "nothing is forwarded");
    }

    #[tokio::test]
    async fn cache_hit_skips_store() {
        let s = Setup::new();
        let (token, _) = s.mint_row(RowState::Running);
        let first = s.cache.verify(token.expose(), &*s.creds).await.unwrap();
        let second = s.cache.verify(token.expose(), &*s.creds).await.unwrap();
        assert_eq!(first, second);
        assert_eq!(s.creds.lookups(), 1);
    }

    #[tokio::test]
    async fn cache_entry_older_than_ttl_asks_store_again() {
        let s = Setup::new(); // auth_cache_ttl = 5 s
        let (token, _) = s.mint_row(RowState::Running);
        s.cache.verify(token.expose(), &*s.creds).await.unwrap();
        s.clock.advance_ms(5_000);
        s.cache.verify(token.expose(), &*s.creds).await.unwrap();
        assert_eq!(s.creds.lookups(), 1, "exactly max_age old is still served");
        s.clock.advance_ms(1);
        s.cache.verify(token.expose(), &*s.creds).await.unwrap();
        assert_eq!(s.creds.lookups(), 2, "older than max_age asks the store");
    }

    #[tokio::test]
    async fn expired_cache_entry_is_looked_up_again() {
        let s = Setup::new();
        let (token, hash) = s.mint_row_expiring(RowState::Running, s.now() + 2_000);
        s.cache.verify(token.expose(), &*s.creds).await.unwrap();
        // The runtime extended nothing; the entry expires before its cache age runs out.
        s.creds.set_expiry(&hash, s.now() + 60_000);
        s.clock.advance_ms(2_000);
        assert!(s.cache.verify(token.expose(), &*s.creds).await.is_ok());
        assert_eq!(s.creds.lookups(), 2);
    }

    #[tokio::test]
    async fn negative_lookup_not_cached() {
        let s = Setup::new();
        let (token, _) = McpToken::generate(&*s.entropy);
        for expected_lookups in 1..=3 {
            assert_eq!(
                s.cache.verify(token.expose(), &*s.creds).await,
                Err(AuthError::Invalid)
            );
            assert_eq!(s.creds.lookups(), expected_lookups);
        }
        assert_eq!(s.cache.len(), 0);
    }

    #[tokio::test]
    async fn malformed_bearer_never_asks_the_store() {
        let s = Setup::new();
        for presented in ["", "dmcp_", "Bearer x", &"A".repeat(48)] {
            assert_eq!(
                s.cache.verify(presented, &*s.creds).await,
                Err(AuthError::Invalid)
            );
        }
        assert_eq!(s.creds.lookups(), 0);
    }

    #[tokio::test]
    async fn attempt_ended_removes_cache_entry() {
        let s = Setup::new();
        let (a, a_hash) = s.mint_row(RowState::Running);
        let (b, _) = s.mint_row(RowState::Running);
        s.cache.verify(a.expose(), &*s.creds).await.unwrap();
        s.cache.verify(b.expose(), &*s.creds).await.unwrap();
        let turn_a = s.creds.binding(&a_hash).turn_id;
        s.watch.attempt_ended(turn_a);
        assert_eq!(s.cache.len(), 1);
        assert_eq!(s.hooks.revoked_turns(), vec![turn_a]);
        // b is still a hit; a asks the store again.
        s.cache.verify(b.expose(), &*s.creds).await.unwrap();
        s.cache.verify(a.expose(), &*s.creds).await.unwrap();
        assert_eq!(s.creds.lookups(), 3);
    }

    #[tokio::test]
    async fn run_ended_removes_all_entries_of_run() {
        let s = Setup::new();
        let (a1, a1_hash) = s.mint_row(RowState::Running);
        let run = s.creds.binding(&a1_hash).run_id;
        let (a2, _) = s.mint_row_in_run(RowState::Paused, run);
        let (other, _) = s.mint_row(RowState::Running);
        for t in [&a1, &a2, &other] {
            s.cache.verify(t.expose(), &*s.creds).await.unwrap();
        }
        assert_eq!(s.cache.len(), 3);
        s.watch.run_ended(run);
        assert_eq!(s.cache.len(), 1);
        assert_eq!(s.hooks.revoked_runs(), vec![run]);
    }

    #[tokio::test]
    async fn cache_capacity_evicts_lru() {
        let s = Setup::with_cache(2, 5_000);
        let (a, _) = s.mint_row(RowState::Running);
        let (b, _) = s.mint_row(RowState::Running);
        let (c, _) = s.mint_row(RowState::Running);
        s.cache.verify(a.expose(), &*s.creds).await.unwrap();
        s.cache.verify(b.expose(), &*s.creds).await.unwrap();
        s.cache.verify(a.expose(), &*s.creds).await.unwrap(); // a is now the most recently used
        s.cache.verify(c.expose(), &*s.creds).await.unwrap(); // evicts b
        assert_eq!(s.creds.lookups(), 3);
        assert_eq!(s.cache.len(), 2);
        s.cache.verify(a.expose(), &*s.creds).await.unwrap();
        assert_eq!(s.creds.lookups(), 3, "a stayed");
        s.cache.verify(b.expose(), &*s.creds).await.unwrap();
        assert_eq!(s.creds.lookups(), 4, "b was evicted");
        // Capacity 0 caches nothing.
        let none = Setup::with_cache(0, 5_000);
        let (t, _) = none.mint_row(RowState::Running);
        none.cache.verify(t.expose(), &*none.creds).await.unwrap();
        none.cache.verify(t.expose(), &*none.creds).await.unwrap();
        assert_eq!(none.creds.lookups(), 2);
    }

    #[tokio::test]
    async fn lookup_store_error_is_503_not_401() {
        let s = Setup::new();
        let (token, _) = s.mint_row(RowState::Running);
        s.creds.set_store_down(true);
        assert_eq!(
            s.cache.verify(token.expose(), &*s.creds).await,
            Err(AuthError::Store)
        );
        assert_eq!(s.cache.len(), 0);
        s.creds.set_store_down(false);
        assert!(s.cache.verify(token.expose(), &*s.creds).await.is_ok());
    }

    #[tokio::test]
    async fn lookup_across_a_revocation_is_not_cached() {
        let s = Setup::new();
        let (token, hash) = s.mint_row(RowState::Running);
        let turn = s.creds.binding(&hash).turn_id;
        // The revocation lands while the lookup runs.
        let watch = s.watch.clone();
        s.creds.during_lookup(move || watch.attempt_ended(turn));
        assert!(s.cache.verify(token.expose(), &*s.creds).await.is_ok());
        assert_eq!(s.cache.len(), 0);
    }

    #[test]
    fn token_key_is_first_eight_bytes() {
        let mut h = TokenHash([0; 32]);
        h.0[..8].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 0xab]);
        h.0[8] = 9;
        assert_eq!(TokenKey::of(&h), TokenKey([1, 2, 3, 4, 5, 6, 7, 0xab]));
        assert_eq!(
            format!("{:?}", TokenKey::of(&h)),
            "TokenKey(01020304050607ab)"
        );
    }
}
