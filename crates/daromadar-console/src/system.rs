//! The socket seam: serving the router on a listener the daemon bound (spec 09 §4.1).
//!
//! The daemon binds `console.listen` in its own `system` module and hands the listener over. This module only
//! checks that the listener is on loopback (spec 09 §2.1, spec 14 INV-15) and serves until `shutdown` completes.
//! It is measured by the merged coverage report, not the fast tier (spec 11 §6.1).

use crate::config::{ConfigError, ensure_loopback};
use std::future::Future;

/// Why [`serve`] stopped with an error.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ConsoleError {
    /// The listener is not on a loopback address; nothing was served.
    #[error(transparent)]
    Config(#[from] ConfigError),
    /// The listener failed.
    #[error("console listener: {0}")]
    Io(#[from] std::io::Error),
}

/// Serves `router` on `listener` until `shutdown` completes, then lets open requests finish.
pub async fn serve(
    listener: tokio::net::TcpListener,
    router: axum::Router,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), ConsoleError> {
    ensure_loopback(listener.local_addr()?)?;
    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown)
        .await?;
    Ok(())
}
