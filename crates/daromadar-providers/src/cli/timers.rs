//! The timers of one attempt (spec 05 §4.8, §4.9, §4.4 step 8), on `tokio::time`, so fast tests run them on tokio's
//! paused clock.
//!
//! - deadline: `TurnLimits.deadline_ms` (wall clock), converted once to a monotonic instant; `Graceful`, `Timeout`;
//! - idle: no stdout line and no in-flight dispatch (`TurnSignal.inflight_calls`) for `idle_timeout`; `Graceful`,
//!   `Timeout`. A call held for an open gate is not in flight, so it does not suspend this timer;
//! - startup (providers with a tool inventory): from the written prompt until the gate opened or the process is gone;
//!   `Kill`, `Timeout`;
//! - pause grace: from `TurnSignal.paused` or `asked_user` until the terminal event; `Graceful`;
//! - after the terminal event: the exit awaited at most 10 s, before a passed init no longer than the startup limit;
//!   then `Kill`.

use std::time::Duration;

use tokio::time::Instant;

/// A timer that fired.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fired {
    Deadline,
    Idle,
    Startup,
    PauseGrace,
    AfterTerminal,
}

#[derive(Debug)]
pub(crate) struct Timers {
    deadline: Option<Instant>,
    idle_timeout: Duration,
    idle_since: Option<Instant>,
    startup_timeout: Duration,
    startup_at: Option<Instant>,
    pause_grace: Duration,
    pause_at: Option<Instant>,
    after_terminal_at: Option<Instant>,
    /// The terminal event arrived or the process exited: the deadline, idle and pause timers stay off.
    ended: bool,
}

impl Timers {
    /// `deadline_in_ms` is the time left until `deadline_ms` when the attempt starts.
    pub(crate) fn new(
        now: Instant,
        deadline_in_ms: u64,
        idle_timeout_ms: u64,
        startup_timeout_ms: u64,
        pause_grace_ms: u64,
    ) -> Timers {
        Timers {
            deadline: Some(now + Duration::from_millis(deadline_in_ms)),
            idle_timeout: Duration::from_millis(idle_timeout_ms),
            idle_since: Some(now),
            startup_timeout: Duration::from_millis(startup_timeout_ms),
            startup_at: None,
            pause_grace: Duration::from_millis(pause_grace_ms),
            pause_at: None,
            after_terminal_at: None,
            ended: false,
        }
    }

    /// A stdout line arrived: the idle period starts again, unless a dispatch is in flight.
    pub(crate) fn on_line(&mut self, now: Instant) {
        if self.idle_since.is_some() {
            self.idle_since = Some(now);
        }
    }

    /// The dispatcher's signal changed.
    pub(crate) fn on_signal(&mut self, now: Instant, inflight_calls: u32, pause: bool) {
        if self.ended {
            return;
        }
        if inflight_calls > 0 {
            self.idle_since = None;
        } else if self.idle_since.is_none() {
            self.idle_since = Some(now);
        }
        if pause && self.pause_at.is_none() {
            self.pause_at = Some(now + self.pause_grace);
        }
    }

    /// The prompt was written (providers with a tool inventory).
    pub(crate) fn start_startup(&mut self, now: Instant) {
        self.startup_at = Some(now + self.startup_timeout);
    }

    /// The gate opened: the startup limit no longer applies.
    pub(crate) fn init_passed(&mut self) {
        self.startup_at = None;
    }

    /// The terminal event arrived: the end is the result's, so the deadline, idle and pause timers stop, and the exit
    /// is awaited at most 10 s, but before a passed init no longer than the startup limit (§4.4 step 8).
    pub(crate) fn on_terminal(&mut self, now: Instant, exit_wait_ms: u64) {
        self.ended = true;
        self.deadline = None;
        self.idle_since = None;
        self.pause_at = None;
        let mut at = now + Duration::from_millis(exit_wait_ms);
        if let Some(startup) = self.startup_at {
            at = at.min(startup);
        }
        self.after_terminal_at.get_or_insert(at);
    }

    /// The process exited: every timer stops.
    pub(crate) fn on_exit(&mut self) {
        *self = Timers {
            deadline: None,
            idle_since: None,
            startup_at: None,
            pause_at: None,
            after_terminal_at: None,
            ended: true,
            ..*self
        };
    }

    /// When the next timer fires.
    pub(crate) fn next(&self) -> Option<Instant> {
        [
            self.deadline,
            self.idle_since.map(|s| s + self.idle_timeout),
            self.startup_at,
            self.pause_at,
            self.after_terminal_at,
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// The timers due at `now`; each fires once.
    pub(crate) fn due(&mut self, now: Instant) -> Vec<Fired> {
        let mut fired = Vec::new();
        let mut take = |slot: &mut Option<Instant>, what: Fired| {
            if slot.is_some_and(|at| at <= now) {
                *slot = None;
                fired.push(what);
            }
        };
        take(&mut self.startup_at, Fired::Startup);
        take(&mut self.deadline, Fired::Deadline);
        take(&mut self.after_terminal_at, Fired::AfterTerminal);
        take(&mut self.pause_at, Fired::PauseGrace);
        if self
            .idle_since
            .is_some_and(|s| s + self.idle_timeout <= now)
        {
            self.idle_since = None;
            fired.push(Fired::Idle);
        }
        fired
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn idle_restarts_on_lines_and_waits_for_inflight_calls() {
        let t0 = Instant::now();
        let mut t = Timers::new(t0, 1_000_000, 300, 25, 30);
        assert_eq!(t.next(), Some(t0 + ms(300)));
        t.on_line(t0 + ms(100));
        assert!(t.due(t0 + ms(300)).is_empty());
        t.on_signal(t0 + ms(150), 1, false);
        assert_eq!(t.next(), Some(t0 + ms(1_000_000)));
        t.on_line(t0 + ms(200));
        t.on_signal(t0 + ms(500), 0, false);
        t.on_signal(t0 + ms(600), 0, false);
        assert_eq!(t.next(), Some(t0 + ms(800)));
        assert_eq!(t.due(t0 + ms(800)), [Fired::Idle]);
        assert!(t.due(t0 + ms(900)).is_empty());
    }

    #[test]
    fn startup_pause_and_after_terminal() {
        let t0 = Instant::now();
        let mut t = Timers::new(t0, 60_000, 50_000, 25_000, 30_000);
        t.start_startup(t0 + ms(10));
        t.on_signal(t0 + ms(20), 0, true);
        t.on_signal(t0 + ms(30), 0, true);
        assert_eq!(t.next(), Some(t0 + ms(25_010)));
        t.on_terminal(t0 + ms(1_000), 10_000);
        assert_eq!(t.next(), Some(t0 + ms(11_000)));
        t.on_terminal(t0 + ms(2_000), 10_000);
        t.on_signal(t0 + ms(3_000), 0, true);
        t.on_line(t0 + ms(3_000));
        assert_eq!(t.next(), Some(t0 + ms(11_000)));
        assert_eq!(t.due(t0 + ms(11_000)), [Fired::AfterTerminal]);
        assert_eq!(t.due(t0 + ms(25_010)), [Fired::Startup]);

        let mut late = Timers::new(t0, 60_000, 50_000, 25_000, 30_000);
        late.start_startup(t0);
        late.on_terminal(t0 + ms(20_000), 10_000);
        assert_eq!(late.next(), Some(t0 + ms(25_000)));
        late.init_passed();
        assert_eq!(late.next(), Some(t0 + ms(25_000)));
    }

    #[test]
    fn pause_grace_and_deadline_fire_once_and_exit_stops_all() {
        let t0 = Instant::now();
        let mut t = Timers::new(t0, 1_000, 50_000, 25_000, 300);
        t.on_signal(t0, 0, true);
        assert_eq!(t.due(t0 + ms(1_000)), [Fired::Deadline, Fired::PauseGrace]);
        assert!(t.due(t0 + ms(1_001)).is_empty());
        t.on_signal(t0 + ms(2_000), 0, true);
        t.on_exit();
        assert_eq!(t.next(), None);
    }
}
