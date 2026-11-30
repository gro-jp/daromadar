//! Stopping a run early: Ctrl-C, Ctrl-\ (SIGQUIT), SIGTERM and SIGHUP on `cargo xtask probes run` (or on
//! `probes server`).
//!
//! The vendor CLI runs in its own process group, so the terminal's Ctrl-C does not reach it. Without
//! a handler, xtask would die and leave the CLI running unattended on the owner's quota, the
//! token-bearing `mcp.json` in the turn directory and the canary hooks in the login profile. So
//! [`listen`] turns the signals into a flag ([`Interrupt`]); the driver reads in bounded slices and
//! checks the flag in each, stops the CLI with the `Kill` ladder, and the runner then removes the
//! token file and the canaries, stops the server and ends with [`Interrupted`] (exit status
//! [`EXIT_STATUS`]).
//!
//! Like the probe server this uses tokio's `signal` feature (spec 00 row 33, "probe server only":
//! `probes server` and `probes run`).

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use anyhow::Context as _;
use tokio::signal::unix::{Signal, SignalKind, signal};

/// The exit status of an interrupted run (128 + SIGINT).
pub const EXIT_STATUS: u8 = 130;

/// The stop flag, shared between the signal listener and the runner.
#[derive(Debug, Clone, Default)]
pub struct Interrupt(Arc<AtomicBool>);

impl Interrupt {
    /// Asks the run to stop.
    pub fn request(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    /// Whether the run was asked to stop.
    pub fn requested(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    /// [`Interrupted`] once the run was asked to stop.
    ///
    /// # Errors
    ///
    /// Returns [`Interrupted`].
    pub fn check(&self) -> anyhow::Result<()> {
        if self.requested() {
            Err(anyhow::Error::new(Interrupted))
        } else {
            Ok(())
        }
    }
}

/// The run was stopped by a signal. `main_entry` exits with [`EXIT_STATUS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Interrupted;

impl fmt::Display for Interrupted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "probes run: interrupted; the CLI was stopped, and the token file and the canaries of the current probe were removed unless another message says otherwise",
        )
    }
}

impl std::error::Error for Interrupted {}

/// Whether an error is an interruption.
pub fn is_interrupted(err: &anyhow::Error) -> bool {
    err.downcast_ref::<Interrupted>().is_some()
}

/// The four signals, registered with the current tokio runtime.
struct Signals {
    int: Signal,
    term: Signal,
    hup: Signal,
    quit: Signal,
}

impl Signals {
    fn register() -> anyhow::Result<Self> {
        let open = |kind, name: &str| signal(kind).with_context(|| format!("handling {name}"));
        Ok(Self {
            int: open(SignalKind::interrupt(), "SIGINT")?,
            term: open(SignalKind::terminate(), "SIGTERM")?,
            hup: open(SignalKind::hangup(), "SIGHUP")?,
            quit: open(SignalKind::quit(), "SIGQUIT")?,
        })
    }

    /// Completes when one of them arrives.
    async fn next(&mut self) {
        tokio::select! {
            _ = self.int.recv() => {}
            _ = self.term.recv() => {}
            _ = self.hup.recv() => {}
            _ = self.quit.recv() => {}
        }
    }
}

fn runtime() -> anyhow::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("cannot build the signal runtime")
}

/// A running listener; dropping it stops its thread (the signals stay handled, so a late Ctrl-C does
/// not kill xtask in the middle of its clean-up).
#[derive(Debug)]
pub struct Listener {
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Listener {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Starts turning SIGINT, SIGTERM, SIGHUP and SIGQUIT into `interrupt`; returns once they are handled.
///
/// # Errors
///
/// Fails when a signal handler or the thread cannot be installed.
pub fn listen(interrupt: &Interrupt) -> anyhow::Result<Listener> {
    let interrupt = interrupt.clone();
    let (stop, mut stopped) = tokio::sync::oneshot::channel::<()>();
    let (ready, installed) = std::sync::mpsc::channel::<anyhow::Result<()>>();
    let thread = std::thread::Builder::new()
        .name("probe-signals".to_owned())
        .spawn(move || {
            let runtime = match runtime() {
                Ok(runtime) => runtime,
                Err(err) => {
                    let _ = ready.send(Err(err));
                    return;
                }
            };
            runtime.block_on(async move {
                let mut signals = match Signals::register() {
                    Ok(signals) => {
                        let _ = ready.send(Ok(()));
                        signals
                    }
                    Err(err) => {
                        let _ = ready.send(Err(err));
                        return;
                    }
                };
                loop {
                    tokio::select! {
                        () = signals.next() => interrupt.request(),
                        _ = &mut stopped => return,
                    }
                }
            });
        })
        .context("starting the signal thread")?;
    installed
        .recv()
        .context("the signal thread ended early")??;
    Ok(Listener {
        stop: Some(stop),
        thread: Some(thread),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_flag_turns_into_the_error() {
        let interrupt = Interrupt::default();
        interrupt.check().unwrap();
        interrupt.clone().request();
        let err = interrupt.check().unwrap_err();
        assert!(is_interrupted(&err), "{err}");
        assert!(!is_interrupted(&anyhow::anyhow!("other")));
        // The context of a caller does not hide it.
        assert!(is_interrupted(&err.context("driving")));
    }

    mod slow {
        use super::*;
        use std::time::{Duration, Instant};

        #[test]
        fn a_signal_sets_the_flag_and_does_not_end_the_process() {
            let interrupt = Interrupt::default();
            let listener = listen(&interrupt).unwrap();
            let status = std::process::Command::new("/bin/kill")
                .args(["-HUP", &std::process::id().to_string()])
                .status()
                .unwrap();
            assert!(status.success());
            let deadline = Instant::now() + Duration::from_secs(10);
            while !interrupt.requested() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(interrupt.requested());
            drop(listener);
        }
    }
}
