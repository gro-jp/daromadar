//! Cooperative cancellation signal (spec 01 §5.1, §9.2).

use tokio::sync::watch;

/// Receiving side: fires on a cancel request, lease loss or shutdown. Cloning is cheap; all clones observe the
/// same signal. Firing never aborts anything; the holder decides whether and how to stop.
#[derive(Debug, Clone)]
pub struct CancelSignal {
    rx: watch::Receiver<bool>,
}

/// Sending side of a [`CancelSignal`].
#[derive(Debug)]
pub struct CancelSource {
    tx: watch::Sender<bool>,
}

impl CancelSignal {
    /// A new unfired signal and its source.
    #[must_use]
    pub fn pair() -> (CancelSource, CancelSignal) {
        let (tx, rx) = watch::channel(false);
        (CancelSource { tx }, CancelSignal { rx })
    }

    /// A signal that never fires.
    #[must_use]
    pub fn never() -> Self {
        let (src, sig) = Self::pair();
        drop(src);
        sig
    }

    /// Whether the signal has fired.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        *self.rx.borrow()
    }

    /// Completes when the signal fires. If the source is dropped without firing, never completes.
    pub async fn cancelled(&self) {
        let mut rx = self.rx.clone();
        if rx.wait_for(|fired| *fired).await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

impl CancelSource {
    /// Fires the signal (idempotent).
    pub fn fire(&self) {
        self.tx.send_replace(true);
    }

    /// Whether [`CancelSource::fire`] was called.
    #[must_use]
    pub fn is_fired(&self) -> bool {
        *self.tx.borrow()
    }

    /// Another receiver of this source.
    #[must_use]
    pub fn signal(&self) -> CancelSignal {
        CancelSignal {
            rx: self.tx.subscribe(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn fire_wakes_waiters() {
        let (src, sig) = CancelSignal::pair();
        assert!(!sig.is_cancelled() && !src.is_fired());
        let other = src.signal();
        let waiter = tokio::spawn({
            let sig = sig.clone();
            async move { sig.cancelled().await }
        });
        tokio::task::yield_now().await;
        src.fire();
        src.fire();
        waiter.await.unwrap();
        assert!(sig.is_cancelled() && other.is_cancelled() && src.is_fired());
        sig.cancelled().await; // already fired: returns immediately
    }

    #[tokio::test(start_paused = true)]
    async fn never_does_not_fire() {
        let sig = CancelSignal::never();
        assert!(!sig.is_cancelled());
        let r = tokio::time::timeout(Duration::from_millis(10), sig.cancelled()).await;
        assert!(r.is_err());
    }
}
