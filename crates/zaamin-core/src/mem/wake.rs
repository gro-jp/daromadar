//! `MemWake`: in-process wake hints over `tokio::sync::Notify`, with injectable gaps and hint loss.

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use tokio::sync::Notify;

use crate::error::ZaaminError;
use crate::ids::RunId;
use crate::inject::Sleeper;
use crate::wake::{WakeEvent, WakeHint, WakeSignal, WakeSubscription};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One subscriber's queue of undelivered events.
#[derive(Debug, Default)]
struct SubShared {
    queue: Mutex<VecDeque<WakeEvent>>,
    notify: Notify,
}

impl SubShared {
    fn push(&self, e: WakeEvent) {
        lock(&self.queue).push_back(e);
        // `notify_one` stores a permit when nobody waits, so a push before `wait` is never lost.
        self.notify.notify_one();
    }
}

#[derive(Debug, Default)]
struct HubState {
    subs: Vec<Weak<SubShared>>,
    drop_hints: bool,
    published: u64,
    dropped: u64,
}

/// The hub shared by every clone of a `MemWake`.
#[derive(Debug, Default)]
struct Hub {
    state: Mutex<HubState>,
}

impl Hub {
    fn broadcast(&self, e: &WakeEvent, is_hint: bool) {
        let subs: Vec<Arc<SubShared>> = {
            let mut st = lock(&self.state);
            if is_hint {
                if st.drop_hints {
                    st.dropped += 1;
                    return;
                }
                st.published += 1;
            }
            st.subs.retain(|w| w.strong_count() > 0);
            st.subs.iter().filter_map(Weak::upgrade).collect()
        };
        for s in subs {
            s.push(e.clone());
        }
    }
}

/// In-memory [`WakeSignal`]: every subscription receives every hint published after it subscribed (like
/// `LISTEN`). Hints are only hints (G5); tests can drop them all ([`MemWake::set_drop_hints`]) or inject a
/// [`WakeEvent::Gap`] ([`MemWake::inject_gap`]).
///
/// Clones share one hub. A `MemWake` without a sleeper never blocks: `wait` returns a queued event or
/// `WakeEvent::Timeout` at once. With a sleeper ([`MemWake::with_sleeper`], e.g. a `SimulatedClock`), `wait`
/// blocks until an event arrives or the sleeper's `max_wait_ms` passes.
#[derive(Clone, Default)]
pub struct MemWake {
    hub: Arc<Hub>,
    sleeper: Option<Arc<dyn Sleeper>>,
}

impl fmt::Debug for MemWake {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MemWake")
            .field("hub", &self.hub)
            .field("sleeper", &self.sleeper.is_some())
            .finish()
    }
}

impl MemWake {
    /// A new hub with no subscribers and no sleeper.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The same hub; subscriptions made through the returned handle time out through `sleeper`.
    #[must_use]
    pub fn with_sleeper(&self, sleeper: Arc<dyn Sleeper>) -> Self {
        Self {
            hub: Arc::clone(&self.hub),
            sleeper: Some(sleeper),
        }
    }

    /// Delivers a hint to every live subscription (unless hints are being dropped).
    pub fn notify(&self, run_id: Option<RunId>) {
        self.hub
            .broadcast(&WakeEvent::Hint(WakeHint { run_id }), true);
    }

    /// Delivers [`WakeEvent::Gap`] to every live subscription (a simulated reconnect).
    pub fn inject_gap(&self) {
        self.hub.broadcast(&WakeEvent::Gap, false);
    }

    /// While `true`, hints are counted and discarded instead of delivered.
    pub fn set_drop_hints(&self, drop: bool) {
        lock(&self.hub.state).drop_hints = drop;
    }

    /// Hints delivered so far (dropped ones excluded).
    #[must_use]
    pub fn hints_published(&self) -> u64 {
        lock(&self.hub.state).published
    }

    /// Hints discarded while [`MemWake::set_drop_hints`] was on.
    #[must_use]
    pub fn hints_dropped(&self) -> u64 {
        lock(&self.hub.state).dropped
    }

    /// Live subscriptions.
    #[must_use]
    pub fn subscriber_count(&self) -> usize {
        let mut st = lock(&self.hub.state);
        st.subs.retain(|w| w.strong_count() > 0);
        st.subs.len()
    }

    fn subscribe_now(&self) -> MemSubscription {
        let shared = Arc::new(SubShared::default());
        lock(&self.hub.state).subs.push(Arc::downgrade(&shared));
        MemSubscription {
            shared,
            sleeper: self.sleeper.clone(),
        }
    }
}

/// A subscription of a [`MemWake`].
pub struct MemSubscription {
    shared: Arc<SubShared>,
    sleeper: Option<Arc<dyn Sleeper>>,
}

impl fmt::Debug for MemSubscription {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MemSubscription")
            .field("queued", &lock(&self.shared.queue).len())
            .field("sleeper", &self.sleeper.is_some())
            .finish()
    }
}

#[async_trait::async_trait]
impl WakeSignal for MemWake {
    async fn subscribe(&self) -> Result<Box<dyn WakeSubscription>, ZaaminError> {
        Ok(Box::new(self.subscribe_now()))
    }

    async fn publish(&self, hint: &WakeHint) -> Result<(), ZaaminError> {
        self.notify(hint.run_id);
        Ok(())
    }
}

#[async_trait::async_trait]
impl WakeSubscription for MemSubscription {
    async fn wait(&mut self, max_wait_ms: u64) -> WakeEvent {
        loop {
            if let Some(e) = lock(&self.shared.queue).pop_front() {
                return e;
            }
            let Some(sleeper) = self.sleeper.clone() else {
                return WakeEvent::Timeout;
            };
            if max_wait_ms == 0 {
                return WakeEvent::Timeout;
            }
            tokio::select! {
                () = self.shared.notify.notified() => {}
                () = sleeper.sleep_ms(max_wait_ms) => {
                    return lock(&self.shared.queue).pop_front().unwrap_or(WakeEvent::Timeout);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::SimulatedClock;

    fn rid(n: u128) -> RunId {
        RunId(uuid::Uuid::from_u128(n))
    }

    #[tokio::test]
    async fn hints_reach_only_later_subscribers() {
        let w = MemWake::new();
        w.notify(Some(rid(1)));
        let mut s = w.subscribe().await.unwrap();
        assert_eq!(s.wait(10).await, WakeEvent::Timeout);
        w.publish(&WakeHint {
            run_id: Some(rid(2)),
        })
        .await
        .unwrap();
        assert_eq!(
            s.wait(10).await,
            WakeEvent::Hint(WakeHint {
                run_id: Some(rid(2))
            })
        );
        assert_eq!(w.hints_published(), 2);
        assert_eq!(w.subscriber_count(), 1);
        drop(s);
        assert_eq!(w.subscriber_count(), 0);
        w.notify(None); // no subscriber: fine
    }

    #[tokio::test]
    async fn drop_hints_and_gap() {
        let w = MemWake::new();
        let mut s = w.subscribe().await.unwrap();
        w.set_drop_hints(true);
        w.notify(None);
        assert_eq!(w.hints_dropped(), 1);
        assert_eq!(s.wait(0).await, WakeEvent::Timeout);
        w.inject_gap();
        assert_eq!(s.wait(0).await, WakeEvent::Gap);
        w.set_drop_hints(false);
        w.notify(None);
        assert_eq!(s.wait(0).await, WakeEvent::Hint(WakeHint::default()));
        assert!(format!("{w:?}").contains("MemWake"));
        let direct = w.subscribe_now();
        assert!(format!("{direct:?}").contains("MemSubscription"));
    }

    #[tokio::test]
    async fn sleeper_bounds_the_wait() {
        let clock = SimulatedClock::new(0);
        let w = MemWake::new().with_sleeper(clock.clone());
        let mut s = w.subscribe().await.unwrap();
        assert_eq!(s.wait(0).await, WakeEvent::Timeout);
        let waiter = tokio::spawn(async move {
            let first = s.wait(1_000).await;
            let second = s.wait(1_000).await;
            (first, second)
        });
        // Wait until the subscription sleeps, then deliver a hint.
        while clock.pending_sleepers() == 0 {
            tokio::task::yield_now().await;
        }
        w.notify(Some(rid(3)));
        while clock.pending_sleepers() < 2 {
            tokio::task::yield_now().await;
        }
        clock.advance_ms(1_000);
        let (first, second) = waiter.await.unwrap();
        assert_eq!(
            first,
            WakeEvent::Hint(WakeHint {
                run_id: Some(rid(3))
            })
        );
        assert_eq!(second, WakeEvent::Timeout);
    }
}
