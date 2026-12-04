//! Why the harness stops a turn, which cause decides the end, and the interrupt ladder (spec 05 §4.6a, §4.7).
//!
//! The harness records the cause of its stop before it signals. That cause, not the vendor's `result` or the exit
//! status, decides the `end` of a stopped turn ([`stopped_end`]). The first cause stands, with two exceptions: a
//! lockdown violation replaces any cause, and a refusal marker replaces a deadline, startup, idle, pause-grace or
//! `ProtocolError` cause and an init failure without a violation ([`StopCause::replaces`]).
//!
//! [`Ladder`] is the one interrupt ladder of §4.7 as a pure state machine: the attempt task feeds it the time and what
//! it saw, and it answers with the next [`LadderStep`]. Every signal step closes the attempt's gate first; the task
//! does that through its one signal function (`spawn.rs`).

use std::time::Duration;

use crate::harness::InterruptKind;
use crate::ports::Signal;
use crate::types::{ExitInfo, ProviderErrorClass, TurnEnd};

/// Why this daemon stops a turn (the left column of §4.7's stop mapping).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopCause {
    /// A lockdown violation (§4.6).
    LockdownViolation,
    /// A refusal marker (§5.6).
    Refusal,
    /// The wall-clock deadline (§4.8).
    Deadline,
    /// The idle timeout (§4.8).
    Idle,
    /// No init within the startup limit (§4.8).
    Startup,
    /// An init that fails without a violation (§5.5 rule 2): `ToolTransportFailed` or `AuthRequired`.
    InitFailed(ProviderErrorClass),
    /// A stream `ProtocolError` (§4.5).
    ProtocolError,
    /// The pause grace expired (§4.9).
    PauseGrace,
    /// Owner cancel, lease loss, shutdown (`interrupt(..)` or a gate the runtime closed), the closed-gate rule and a
    /// dropped or panicked `execute_turn` (§4.4).
    Interrupted,
    /// The reap after the terminal event (§4.4 step 8): the end is what the result says.
    ReapAfterResult,
}

impl StopCause {
    /// Whether `self`, observed now, replaces `current` (§4.7: the first cause stands, with two exceptions).
    pub fn replaces(self, current: Option<StopCause>) -> bool {
        let Some(current) = current else {
            return true;
        };
        if current == StopCause::LockdownViolation {
            return false;
        }
        match self {
            StopCause::LockdownViolation => true,
            StopCause::Refusal => matches!(
                current,
                StopCause::Deadline
                    | StopCause::Idle
                    | StopCause::Startup
                    | StopCause::PauseGrace
                    | StopCause::ProtocolError
                    | StopCause::InitFailed(_)
            ),
            _ => false,
        }
    }

    /// The short code used in a [`TurnEnd::ProviderError`] detail. Never content.
    pub const fn code(self) -> &'static str {
        match self {
            StopCause::LockdownViolation => "lockdown_violation",
            StopCause::Refusal => "refusal",
            StopCause::Deadline => "turn_deadline",
            StopCause::Idle => "idle_timeout",
            StopCause::Startup => "startup_timeout",
            StopCause::InitFailed(_) => "init_failed",
            StopCause::ProtocolError => "protocol_error",
            StopCause::PauseGrace => "pause_grace",
            StopCause::Interrupted => "interrupted",
            StopCause::ReapAfterResult => "reap_after_result",
        }
    }
}

/// The kind of an `Interrupted` end (§4.7): `Graceful` when SIGINT was the last signal sent, `Kill` when SIGTERM or
/// SIGKILL was; with no signal at all, the kind latched by `interrupt(..)`, else `Graceful` (§4.4 closed-gate rule).
pub fn interrupt_kind(
    last_signal: Option<Signal>,
    latched: Option<InterruptKind>,
) -> InterruptKind {
    match last_signal {
        Some(Signal::Int) => InterruptKind::Graceful,
        Some(Signal::Term | Signal::Kill) => InterruptKind::Kill,
        None => latched.unwrap_or(InterruptKind::Graceful),
    }
}

fn provider_error(class: ProviderErrorClass, cause: StopCause) -> TurnEnd {
    TurnEnd::ProviderError {
        class,
        detail: cause.code().to_owned(),
    }
}

/// The end of a turn that this daemon stopped (§4.7's table). `terminal_success` says whether a terminal success event
/// arrived (the pause-grace row); `result_end` is the end the vendor's `result` gives (the reap-after-result row) and
/// is used only there.
pub fn stopped_end(
    cause: StopCause,
    last_signal: Option<Signal>,
    latched: Option<InterruptKind>,
    terminal_success: bool,
    result_end: Option<TurnEnd>,
) -> TurnEnd {
    let interrupted = || TurnEnd::Interrupted {
        kind: interrupt_kind(last_signal, latched),
    };
    match cause {
        StopCause::LockdownViolation => {
            provider_error(ProviderErrorClass::LockdownViolation, cause)
        }
        StopCause::Refusal => provider_error(ProviderErrorClass::Refusal, cause),
        StopCause::Deadline | StopCause::Idle | StopCause::Startup => {
            provider_error(ProviderErrorClass::Timeout, cause)
        }
        StopCause::InitFailed(class) => provider_error(class, cause),
        StopCause::ProtocolError => provider_error(ProviderErrorClass::ProtocolError, cause),
        StopCause::PauseGrace if terminal_success => TurnEnd::Completed,
        StopCause::PauseGrace | StopCause::Interrupted => interrupted(),
        StopCause::ReapAfterResult => result_end.unwrap_or_else(interrupted),
    }
}

/// The exit status mapping when this daemon stopped nothing (§4.7): `None` for a clean exit 0 or when a terminal event
/// arrived (the result decides), else `ProviderError{ProcessFailed}` (143, signal 15, signal 9 and any other non-zero
/// exit without a terminal event). The agy codes 1, 2 and 3 are mapped by its adapter (M6).
pub fn unstopped_exit_end(exit: Option<ExitInfo>, terminal_seen: bool) -> Option<TurnEnd> {
    let clean = matches!(
        exit,
        Some(ExitInfo {
            code: Some(0),
            signal: None
        })
    );
    if terminal_seen || clean {
        return None;
    }
    let detail = match exit {
        Some(ExitInfo {
            signal: Some(sig), ..
        }) => format!("exit by signal {sig}"),
        Some(ExitInfo { code: Some(c), .. }) => format!("exit code {c}"),
        _ => "exit without status".to_owned(),
    };
    Some(TurnEnd::ProviderError {
        class: ProviderErrorClass::ProcessFailed,
        detail,
    })
}

/// The two ladders of §4.7.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LadderKind {
    /// SIGINT, then stdin closed, then SIGTERM, then SIGKILL.
    Graceful,
    /// SIGTERM, then SIGKILL.
    Kill,
}

impl LadderKind {
    /// The ladder an `interrupt(..)` kind asks for.
    pub const fn from_interrupt(kind: InterruptKind) -> LadderKind {
        match kind {
            InterruptKind::Graceful => LadderKind::Graceful,
            InterruptKind::Kill => LadderKind::Kill,
        }
    }
}

/// What the attempt task does next on the ladder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LadderStep {
    /// Close the gate, then send this signal to the process group.
    Signal(Signal),
    /// Close the vendor's stdin (Graceful step 3).
    CloseStdin,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rung {
    /// Graceful step 2: SIGINT sent, waiting for the terminal event or the exit.
    AwaitTerminal,
    /// Graceful step 3: stdin closed, waiting for the exit.
    AwaitExitAfterStdin,
    /// Graceful step 4 or Kill step 2: SIGTERM sent, waiting for the exit.
    AwaitExitAfterTerm,
    /// SIGKILL sent; only the exit is left.
    Killed,
}

/// The interrupt ladder of one attempt (§4.7). A pure state machine over `tokio` instants: [`Ladder::request`] starts
/// or hardens it, [`Ladder::on_terminal`] and [`Ladder::due`] advance it. A `Kill` request during a `Graceful` ladder
/// that has not sent SIGTERM yet goes to SIGTERM at once; a `Graceful` request during any ladder changes nothing.
#[derive(Clone, Copy, Debug)]
pub struct Ladder {
    rung: Option<Rung>,
    next_at: Option<tokio::time::Instant>,
    interrupt_grace: Duration,
    kill_grace: Duration,
}

impl Ladder {
    /// A ladder that has not started.
    pub fn new(interrupt_grace_ms: u64, kill_grace_ms: u64) -> Ladder {
        Ladder {
            rung: None,
            next_at: None,
            interrupt_grace: Duration::from_millis(interrupt_grace_ms),
            kill_grace: Duration::from_millis(kill_grace_ms),
        }
    }

    /// Whether any step has been taken.
    pub fn started(&self) -> bool {
        self.rung.is_some()
    }

    /// When [`Ladder::due`] must be called next, if the ladder waits on a timer.
    pub fn next_at(&self) -> Option<tokio::time::Instant> {
        self.next_at
    }

    /// Starts the ladder of `kind`, or hardens a running one. Returns the steps to take now, in order.
    pub fn request(&mut self, kind: LadderKind, now: tokio::time::Instant) -> Vec<LadderStep> {
        match (kind, self.rung) {
            (LadderKind::Graceful, None) => {
                self.rung = Some(Rung::AwaitTerminal);
                self.next_at = Some(now + self.interrupt_grace);
                vec![LadderStep::Signal(Signal::Int)]
            }
            (LadderKind::Kill, None | Some(Rung::AwaitTerminal | Rung::AwaitExitAfterStdin)) => {
                self.rung = Some(Rung::AwaitExitAfterTerm);
                self.next_at = Some(now + self.kill_grace);
                vec![LadderStep::Signal(Signal::Term)]
            }
            _ => Vec::new(),
        }
    }

    /// The terminal event arrived: Graceful step 2 ends early.
    pub fn on_terminal(&mut self, now: tokio::time::Instant) -> Vec<LadderStep> {
        if self.rung == Some(Rung::AwaitTerminal) {
            self.close_stdin(now)
        } else {
            Vec::new()
        }
    }

    fn close_stdin(&mut self, now: tokio::time::Instant) -> Vec<LadderStep> {
        self.rung = Some(Rung::AwaitExitAfterStdin);
        self.next_at = Some(now + self.kill_grace);
        vec![LadderStep::CloseStdin]
    }

    /// The timer of [`Ladder::next_at`] fired at `now`: the next rung.
    pub fn due(&mut self, now: tokio::time::Instant) -> Vec<LadderStep> {
        if self.next_at.is_none_or(|at| now < at) {
            return Vec::new();
        }
        match self.rung {
            Some(Rung::AwaitTerminal) => self.close_stdin(now),
            Some(Rung::AwaitExitAfterStdin) => {
                self.rung = Some(Rung::AwaitExitAfterTerm);
                self.next_at = Some(now + self.kill_grace);
                vec![LadderStep::Signal(Signal::Term)]
            }
            Some(Rung::AwaitExitAfterTerm) => {
                self.rung = Some(Rung::Killed);
                self.next_at = None;
                vec![LadderStep::Signal(Signal::Kill)]
            }
            Some(Rung::Killed) | None => {
                self.next_at = None;
                Vec::new()
            }
        }
    }

    /// The process exited: no step is left.
    pub fn on_exit(&mut self) {
        self.next_at = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [StopCause; 11] = [
        StopCause::LockdownViolation,
        StopCause::Refusal,
        StopCause::Deadline,
        StopCause::Idle,
        StopCause::Startup,
        StopCause::InitFailed(ProviderErrorClass::ToolTransportFailed),
        StopCause::InitFailed(ProviderErrorClass::AuthRequired),
        StopCause::ProtocolError,
        StopCause::PauseGrace,
        StopCause::Interrupted,
        StopCause::ReapAfterResult,
    ];

    #[test]
    fn first_cause_stands_except_violation_and_refusal() {
        for new in ALL {
            assert!(new.replaces(None));
            assert!(!new.replaces(Some(StopCause::LockdownViolation)), "{new:?}");
        }
        for current in ALL {
            if current != StopCause::LockdownViolation {
                assert!(StopCause::LockdownViolation.replaces(Some(current)));
            }
        }
        let refusal_beats = [
            StopCause::Deadline,
            StopCause::Idle,
            StopCause::Startup,
            StopCause::PauseGrace,
            StopCause::ProtocolError,
            StopCause::InitFailed(ProviderErrorClass::AuthRequired),
            StopCause::InitFailed(ProviderErrorClass::ToolTransportFailed),
        ];
        for current in ALL {
            let expected = refusal_beats.contains(&current);
            assert_eq!(
                StopCause::Refusal.replaces(Some(current)),
                expected,
                "{current:?}"
            );
        }
        for new in [
            StopCause::Deadline,
            StopCause::Interrupted,
            StopCause::ReapAfterResult,
        ] {
            assert!(!new.replaces(Some(StopCause::Idle)));
        }
    }

    #[test]
    fn stopped_end_follows_the_table() {
        use ProviderErrorClass as C;
        let class = |end: TurnEnd| match end {
            TurnEnd::ProviderError { class, detail } => {
                assert!(!detail.is_empty());
                Some(class)
            }
            _ => None,
        };
        let end = |c| stopped_end(c, Some(Signal::Term), None, false, None);
        assert_eq!(
            class(end(StopCause::LockdownViolation)),
            Some(C::LockdownViolation)
        );
        assert_eq!(class(end(StopCause::Refusal)), Some(C::Refusal));
        for c in [StopCause::Deadline, StopCause::Idle, StopCause::Startup] {
            assert_eq!(class(end(c)), Some(C::Timeout));
        }
        assert_eq!(
            class(end(StopCause::InitFailed(C::AuthRequired))),
            Some(C::AuthRequired)
        );
        assert_eq!(class(end(StopCause::ProtocolError)), Some(C::ProtocolError));
        assert_eq!(
            stopped_end(StopCause::PauseGrace, Some(Signal::Int), None, true, None),
            TurnEnd::Completed
        );
        assert_eq!(
            stopped_end(StopCause::PauseGrace, Some(Signal::Int), None, false, None),
            TurnEnd::Interrupted {
                kind: InterruptKind::Graceful
            }
        );
        assert_eq!(
            end(StopCause::Interrupted),
            TurnEnd::Interrupted {
                kind: InterruptKind::Kill
            }
        );
        let quota_end = TurnEnd::ProviderError {
            class: C::AuthRequired,
            detail: "x".into(),
        };
        assert_eq!(
            stopped_end(
                StopCause::ReapAfterResult,
                Some(Signal::Term),
                None,
                false,
                Some(quota_end.clone())
            ),
            quota_end
        );
        assert_eq!(
            stopped_end(
                StopCause::ReapAfterResult,
                None,
                Some(InterruptKind::Kill),
                false,
                None
            ),
            TurnEnd::Interrupted {
                kind: InterruptKind::Kill
            }
        );
    }

    #[test]
    fn interrupt_kind_follows_last_signal_then_latch() {
        assert_eq!(
            interrupt_kind(Some(Signal::Int), None),
            InterruptKind::Graceful
        );
        assert_eq!(
            interrupt_kind(Some(Signal::Kill), None),
            InterruptKind::Kill
        );
        assert_eq!(
            interrupt_kind(None, Some(InterruptKind::Kill)),
            InterruptKind::Kill
        );
        assert_eq!(interrupt_kind(None, None), InterruptKind::Graceful);
        assert_eq!(
            LadderKind::from_interrupt(InterruptKind::Graceful),
            LadderKind::Graceful
        );
    }

    #[test]
    fn exit_mapping_when_nothing_was_stopped() {
        let exit = |code, signal| Some(ExitInfo { code, signal });
        assert_eq!(unstopped_exit_end(exit(Some(0), None), false), None);
        assert_eq!(unstopped_exit_end(exit(Some(143), None), true), None);
        for (e, text) in [
            (exit(Some(143), None), "exit code 143"),
            (exit(None, Some(15)), "exit by signal 15"),
            (exit(None, Some(9)), "exit by signal 9"),
            (exit(Some(1), None), "exit code 1"),
            (None, "exit without status"),
        ] {
            assert_eq!(
                unstopped_exit_end(e, false),
                Some(TurnEnd::ProviderError {
                    class: ProviderErrorClass::ProcessFailed,
                    detail: text.into()
                })
            );
        }
    }

    #[test]
    fn graceful_ladder_steps_and_timings() {
        let t0 = tokio::time::Instant::now();
        let ms = Duration::from_millis;
        let mut l = Ladder::new(10_000, 5_000);
        assert!(!l.started() && l.next_at().is_none());
        assert!(l.due(t0).is_empty());
        assert_eq!(
            l.request(LadderKind::Graceful, t0),
            [LadderStep::Signal(Signal::Int)]
        );
        assert!(l.request(LadderKind::Graceful, t0).is_empty());
        assert_eq!(l.next_at(), Some(t0 + ms(10_000)));
        assert!(l.due(t0 + ms(9_999)).is_empty());
        assert_eq!(l.due(t0 + ms(10_000)), [LadderStep::CloseStdin]);
        assert_eq!(l.next_at(), Some(t0 + ms(15_000)));
        assert_eq!(l.due(t0 + ms(15_000)), [LadderStep::Signal(Signal::Term)]);
        assert!(l.request(LadderKind::Kill, t0 + ms(15_001)).is_empty());
        assert_eq!(l.due(t0 + ms(20_000)), [LadderStep::Signal(Signal::Kill)]);
        assert!(l.next_at().is_none());
        assert!(l.due(t0 + ms(30_000)).is_empty());
    }

    #[test]
    fn terminal_event_shortens_graceful_step_two_and_kill_hardens() {
        let t0 = tokio::time::Instant::now();
        let ms = Duration::from_millis;
        let mut l = Ladder::new(10_000, 5_000);
        l.request(LadderKind::Graceful, t0);
        assert_eq!(l.on_terminal(t0 + ms(100)), [LadderStep::CloseStdin]);
        assert!(l.on_terminal(t0 + ms(200)).is_empty());
        assert_eq!(
            l.request(LadderKind::Kill, t0 + ms(300)),
            [LadderStep::Signal(Signal::Term)]
        );
        assert_eq!(l.next_at(), Some(t0 + ms(5_300)));
        l.on_exit();
        assert!(l.next_at().is_none());
        assert!(l.due(t0 + ms(6_000)).is_empty());

        let mut k = Ladder::new(10_000, 5_000);
        assert_eq!(
            k.request(LadderKind::Kill, t0),
            [LadderStep::Signal(Signal::Term)]
        );
        assert!(k.request(LadderKind::Graceful, t0).is_empty());
        assert_eq!(k.due(t0 + ms(5_000)), [LadderStep::Signal(Signal::Kill)]);
    }
}
