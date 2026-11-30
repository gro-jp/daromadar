//! `PgWakeSignal`: wake hints over PostgreSQL `LISTEN`/`NOTIFY` (spec 01 §10.8).
//!
//! Probe result (sqlx 0.9.1): `PgListener::{connect_with, listen, try_recv}` exist; `try_recv` returns `Ok(None)`
//! when the connection was lost. The adapter turns automatic reconnection off (`eager_reconnect(false)`) and
//! reconnects itself: it drops the broken listener, opens a new one, re-issues `LISTEN` and only then reports
//! `WakeEvent::Gap`, so a gap is never hidden by a silent reconnect.
//!
//! The listener runs on a dedicated one-connection pool built from the store's connect options, outside the
//! store's pool, and executes nothing but `LISTEN` (a long transaction in a listening session would block queue
//! cleanup).

use std::time::Duration;

use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgListener, PgPoolOptions};
use zaamin_core::{RunId, WakeEvent, WakeHint, WakeSignal, WakeSubscription, ZaaminError};

use crate::error::db_error;
use crate::tx::CHANNEL;

/// `application_name` of the listener connection when the options set none (diagnostics, `pg_stat_activity`).
pub const LISTENER_APPLICATION_NAME: &str = "zaamin-listener";

/// Pause between reconnect attempts while the database is unreachable.
const RECONNECT_PAUSE_MS: u64 = 200;
/// Upper bound of one connection attempt.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Wake hints via `LISTEN zaamin_wake`. `publish` is a no-op: `PgJournal` notifies inside its transactions.
#[derive(Debug, Clone)]
pub struct PgWakeSignal {
    options: PgConnectOptions,
}

impl PgWakeSignal {
    /// A signal that opens its listener connections with `options`.
    #[must_use]
    pub fn new(options: PgConnectOptions) -> Self {
        let options = if options.get_application_name().is_none() {
            options.application_name(LISTENER_APPLICATION_NAME)
        } else {
            options
        };
        Self { options }
    }

    /// A signal that connects like `pool` (same server, role and database) but on its own connection.
    #[must_use]
    pub fn from_pool(pool: &PgPool) -> Self {
        Self::new((*pool.connect_options()).clone())
    }

    async fn listen(&self) -> Result<PgListener, sqlx::Error> {
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .min_connections(0)
            .max_lifetime(None)
            .idle_timeout(None)
            .acquire_timeout(CONNECT_TIMEOUT)
            .connect_with(self.options.clone())
            .await?;
        let mut l = PgListener::connect_with(&pool).await?;
        l.eager_reconnect(false);
        l.ignore_pool_close_event(true);
        l.listen(CHANNEL).await?;
        Ok(l)
    }
}

#[async_trait::async_trait]
impl WakeSignal for PgWakeSignal {
    async fn subscribe(&self) -> Result<Box<dyn WakeSubscription>, ZaaminError> {
        let listener = self.listen().await.map_err(|e| db_error("subscribe", &e))?;
        Ok(Box::new(PgWakeSubscription {
            signal: self.clone(),
            listener: Some(listener),
        }))
    }

    async fn publish(&self, _hint: &WakeHint) -> Result<(), ZaaminError> {
        Ok(())
    }
}

/// An active `LISTEN zaamin_wake` subscription.
pub struct PgWakeSubscription {
    signal: PgWakeSignal,
    /// `None` after the connection was lost and before a reconnect succeeded.
    listener: Option<PgListener>,
}

impl std::fmt::Debug for PgWakeSubscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgWakeSubscription")
            .field("connected", &self.listener.is_some())
            .finish()
    }
}

/// The hint carried by a notification payload (a run id, or empty). Never trusted, only reported.
pub(crate) fn parse_payload(payload: &str) -> WakeHint {
    WakeHint {
        run_id: uuid::Uuid::parse_str(payload).ok().map(RunId),
    }
}

impl PgWakeSubscription {
    /// Waits for the next event without a time bound; the caller bounds it.
    async fn next_event(&mut self) -> WakeEvent {
        loop {
            let Some(listener) = self.listener.as_mut() else {
                match self.signal.listen().await {
                    Ok(l) => {
                        self.listener = Some(l);
                        tracing::info!("zaamin wake listener reconnected");
                        return WakeEvent::Gap;
                    }
                    Err(e) => {
                        tracing::warn!(error = %db_error("listen", &e), "zaamin wake listener reconnect failed");
                        tokio::time::sleep(Duration::from_millis(RECONNECT_PAUSE_MS)).await;
                        continue;
                    }
                }
            };
            match listener.try_recv().await {
                Ok(Some(n)) => return WakeEvent::Hint(parse_payload(n.payload())),
                Ok(None) => self.listener = None,
                Err(e) => {
                    tracing::warn!(error = %db_error("listen", &e), "zaamin wake listener failed");
                    self.listener = None;
                }
            }
        }
    }
}

#[async_trait::async_trait]
impl WakeSubscription for PgWakeSubscription {
    async fn wait(&mut self, max_wait_ms: u64) -> WakeEvent {
        tokio::time::timeout(Duration::from_millis(max_wait_ms), self.next_event())
            .await
            .unwrap_or(WakeEvent::Timeout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payloads() {
        let id = uuid::Uuid::from_u128(42);
        assert_eq!(
            parse_payload(&id.to_string()),
            WakeHint {
                run_id: Some(RunId(id))
            }
        );
        assert_eq!(parse_payload(""), WakeHint { run_id: None });
        assert_eq!(parse_payload("garbage"), WakeHint { run_id: None });
    }

    #[test]
    fn options_and_name() {
        let s = PgWakeSignal::new(PgConnectOptions::new());
        assert_eq!(
            s.options.get_application_name(),
            Some(LISTENER_APPLICATION_NAME)
        );
        let s = PgWakeSignal::new(PgConnectOptions::new().application_name("mine"));
        assert_eq!(s.options.get_application_name(), Some("mine"));
        assert!(format!("{s:?}").contains("PgWakeSignal"));
    }

    #[tokio::test]
    async fn publish_is_a_noop() {
        let s = PgWakeSignal::new(PgConnectOptions::new());
        assert!(s.publish(&WakeHint::default()).await.is_ok());
    }
}
