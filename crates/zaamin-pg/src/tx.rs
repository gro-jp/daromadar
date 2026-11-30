//! One `READ COMMITTED` transaction with its wake hints, and the retry loop of spec 01 §10.2.

use std::sync::Arc;

use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use zaamin_core::{RunId, WakeHint, WakeSignal, ZaaminError};

use crate::error::{commit_error, db_error};

/// The NOTIFY channel (spec 01 §10.8).
pub(crate) const CHANNEL: &str = "zaamin_wake";

/// The statement every journal transaction starts with.
pub(crate) const BEGIN: &str = "BEGIN ISOLATION LEVEL READ COMMITTED";

/// An open transaction plus the hints its writes produced.
pub(crate) struct Tx {
    inner: Transaction<'static, Postgres>,
    hints: Vec<Option<RunId>>,
}

impl Tx {
    /// `BEGIN ISOLATION LEVEL READ COMMITTED`. The level is explicit: the journal's lock-then-read steps rely on
    /// each statement seeing rows committed before its locks were granted (spec 01 §10.2), so a role, database or
    /// server default of `REPEATABLE READ` or `SERIALIZABLE` must not reach these transactions (codex M1 review
    /// Part 1 #4).
    pub(crate) async fn begin(pool: &PgPool, op: &'static str) -> Result<Self, ZaaminError> {
        let inner = pool.begin_with(BEGIN).await.map_err(|e| db_error(op, &e))?;
        Ok(Self {
            inner,
            hints: Vec::new(),
        })
    }

    /// The connection to run statements on.
    pub(crate) fn conn(&mut self) -> &mut PgConnection {
        &mut self.inner
    }

    /// `pg_notify('zaamin_wake', run_id)` inside the transaction (delivered after commit only). The hint is also
    /// handed to the store's publisher after a successful commit.
    pub(crate) async fn notify(&mut self, run: Option<RunId>) -> Result<(), sqlx::Error> {
        if self.hints.contains(&run) {
            return Ok(());
        }
        let payload = run.map(|r| r.to_string()).unwrap_or_default();
        sqlx::query("SELECT pg_notify($1, $2)")
            .bind(CHANNEL)
            .bind(payload)
            .execute(&mut *self.inner)
            .await?;
        self.hints.push(run);
        Ok(())
    }

    /// `COMMIT`; afterwards publishes the hints through `publisher` (best effort, errors logged).
    pub(crate) async fn commit(
        self,
        op: &'static str,
        publisher: Option<&Arc<dyn WakeSignal>>,
    ) -> Result<(), ZaaminError> {
        let hints = self.hints;
        self.inner
            .commit()
            .await
            .map_err(|e| commit_error(op, &e))?;
        if let Some(p) = publisher {
            for run_id in hints {
                if let Err(e) = p.publish(&WakeHint { run_id }).await {
                    tracing::warn!(op, error = %e, "zaamin wake publish failed");
                }
            }
        }
        Ok(())
    }

    /// `ROLLBACK`; errors are ignored (the connection is discarded by the pool if it is broken).
    pub(crate) async fn rollback(self) {
        let _ = self.inner.rollback().await;
    }
}

/// Runs `$body` (an expression using `$tx: &mut Tx`, returning `Result<T, TxError>`) in a transaction, retrying
/// deadlocks, serialization failures and restarts up to [`crate::error::MAX_RETRIES`] times with the backoff of
/// spec 01 §10.2, then commits. Evaluates to `Result<T, ZaaminError>`.
macro_rules! with_tx {
    ($store:expr, $op:expr, |$tx:ident| $body:expr) => {{
        let op: &'static str = $op;
        let mut attempt: u32 = 0;
        loop {
            let mut $tx = $crate::tx::Tx::begin(&$store.pool, op).await?;
            let result: Result<_, $crate::error::TxError> = $body;
            match result {
                Ok(v) => break $tx.commit(op, $store.publisher.as_ref()).await.map(|()| v),
                Err(e) => {
                    $tx.rollback().await;
                    if e.is_retryable() && attempt < $crate::error::MAX_RETRIES {
                        tokio::time::sleep(std::time::Duration::from_millis(
                            $crate::error::backoff_ms(attempt),
                        ))
                        .await;
                        attempt += 1;
                        continue;
                    }
                    break Err(e.into_zaamin(op));
                }
            }
        }
    }};
}
pub(crate) use with_tx;
