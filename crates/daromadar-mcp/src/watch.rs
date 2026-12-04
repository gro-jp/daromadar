//! [`McpAttemptWatch`]: the one implementation of [`AttemptRevocations`] (spec 16 §4.3).
//!
//! The runtime calls `attempt_ended(turn_id)` when an attempt's gate closes, before any commit, and again after
//! the commit that ends the attempt or revokes its token; it calls `run_ended(run_id)` after the commit that
//! cancels a run. Each call drops the matching [`AuthCache`] entries and cancels the matching in-flight calls
//! with `TokenRevoked`. The calls are hints that make revocation immediate inside this process; the attempt
//! gate and the durable token row are the mechanism, so a missed call leaves a cached entry for at most
//! `mcp.auth_cache_ttl` while the dispatcher still refuses every call of the ended attempt.

use crate::auth::AuthCache;
use crate::guard::InflightHooks;
use daromadar_types::dispatch::AttemptRevocations;
use daromadar_types::{RunId, TurnId};
use std::fmt;
use std::sync::Arc;

/// Revocation callbacks from the runtime to the MCP server. Idempotent and non-blocking.
pub struct McpAttemptWatch {
    auth: Arc<AuthCache>,
    inflight: Arc<dyn InflightHooks>,
}

impl McpAttemptWatch {
    /// A watch over the server's cache and in-flight registry.
    pub fn new(auth: Arc<AuthCache>, inflight: Arc<dyn InflightHooks>) -> Self {
        Self { auth, inflight }
    }
}

impl fmt::Debug for McpAttemptWatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpAttemptWatch").finish_non_exhaustive()
    }
}

impl AttemptRevocations for McpAttemptWatch {
    fn attempt_ended(&self, turn_id: TurnId) {
        self.auth.forget_turn(turn_id);
        self.inflight.revoke_turn(turn_id);
    }

    fn run_ended(&self, run_id: RunId) {
        self.auth.forget_run(run_id);
        self.inflight.revoke_run(run_id);
    }
}

#[cfg(test)]
mod tests {
    use crate::test_support::{Hook, RowState, Setup};
    use daromadar_types::dispatch::AttemptRevocations as _;

    #[tokio::test]
    async fn attempt_ended_at_gate_close_then_again_after_commit_is_idempotent() {
        let s = Setup::new();
        let (token, hash) = s.mint_row(RowState::Running);
        let (other, _) = s.mint_row(RowState::Running);
        s.cache.verify(token.expose(), &*s.creds).await.unwrap();
        s.cache.verify(other.expose(), &*s.creds).await.unwrap();
        let turn = s.creds.binding(&hash).turn_id;

        // The gate closes: the runtime calls attempt_ended at once, while the row is still open.
        s.creds.close_gate(&hash);
        s.watch.attempt_ended(turn);
        assert!(s.cache.verify(token.expose(), &*s.creds).await.is_err());
        // The durable revocation commits: the runtime calls it again. Nothing changes, nothing fails.
        s.creds.set_state(&hash, RowState::Finished);
        s.watch.attempt_ended(turn);
        assert!(s.cache.verify(token.expose(), &*s.creds).await.is_err());
        assert_eq!(s.cache.len(), 1, "the other attempt's entry stays");
        assert!(s.cache.verify(other.expose(), &*s.creds).await.is_ok());
        assert_eq!(
            s.hooks.calls(),
            vec![Hook::RevokeTurn(turn), Hook::RevokeTurn(turn)]
        );
        assert!(format!("{:?}", s.watch).contains("McpAttemptWatch"));
    }
}
