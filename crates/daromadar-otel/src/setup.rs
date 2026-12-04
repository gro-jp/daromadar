//! Logging setup (spec 08 §11), with the local layers only until `m4-telemetry` (spec 08 §11 "By milestone").
//!
//! [`init`] installs, as the process-wide `tracing` subscriber, one filter at `log.level` (spec 10 §9.2 `[log]`,
//! overridden by `DAROMADAR_LOG`, `EnvFilter` syntax) over two layers:
//! - the log file layer, JSON lines (or plain text with `[log] format = "text"`), written through the writer the
//!   daemon passes: spec 10 §12's size-based rotating writer in the daemon's `system` module;
//! - the human stderr layer, when the daemon passes a stderr writer (`[log] stderr`).
//!
//! There is no exporter, no `tracing_opentelemetry` layer and no log bridge, and the `[telemetry]` keys have no
//! effect. The crate never opens a file or the process's stderr itself: both writers are injected, so the daemon
//! can wrap them with the vault scrubber (spec 14 INV-02) and reopen the file on SIGHUP (spec 09 §10). Log records
//! never carry secret values, tokens, prompt text or tool output (spec 10 §12).

use std::time::Duration;

use serde::Deserialize;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::{EnvFilter, Layer, Registry, fmt};

/// The format of the log file (`[log] format`, spec 10 §9.2).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogFormat {
    /// One JSON object per line (the default).
    #[default]
    Json,
    /// Human-readable lines.
    Text,
}

/// What [`init`] needs from the `[log]` table (spec 10 §9.2), already resolved by the daemon's configuration code.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogConfig {
    /// `EnvFilter` directives: `DAROMADAR_LOG` when set, else `log.level` (default `"info"`).
    pub filter: String,
    /// `log.format`.
    pub file_format: LogFormat,
}

impl Default for LogConfig {
    fn default() -> Self {
        LogConfig {
            filter: "info".to_owned(),
            file_format: LogFormat::Json,
        }
    }
}

/// Why logging could not be set up.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum OtelError {
    /// `log.level` or `DAROMADAR_LOG` is not valid `EnvFilter` syntax. The text is the parser's message about the
    /// owner's directive.
    #[error("invalid log filter: {0}")]
    Filter(String),
    /// A process-wide `tracing` subscriber is already installed.
    #[error("logging is already initialised")]
    AlreadyInitialized,
}

/// Held by the daemon for the life of `serve`. Until `m4-telemetry` it holds no OpenTelemetry provider, so
/// [`TelemetryGuard::shutdown`] has nothing to flush.
#[derive(Debug)]
#[must_use = "keep the guard until shutdown"]
pub struct TelemetryGuard {
    _private: (),
}

impl TelemetryGuard {
    /// Called by the daemon on SIGTERM / SIGINT after the run loop has drained (spec 08 §11). Returns `Ok(())` at
    /// once until `m4-telemetry` adds the providers to flush, so the shutdown sequence keeps its order.
    pub async fn shutdown(self, _timeout: Duration) -> Result<(), OtelError> {
        Ok(())
    }
}

/// Builds the subscriber [`init`] installs, without installing it (for tests and for the daemon's own checks).
///
/// `file` receives the log file records; `stderr`, when `Some`, the human-readable stderr records. Both see only
/// what the filter of `cfg` lets through.
pub fn subscriber<F, E>(
    cfg: &LogConfig,
    file: F,
    stderr: Option<E>,
) -> Result<impl tracing::Subscriber + Send + Sync + 'static, OtelError>
where
    F: for<'w> MakeWriter<'w> + Send + Sync + 'static,
    E: for<'w> MakeWriter<'w> + Send + Sync + 'static,
{
    let filter = EnvFilter::try_new(&cfg.filter).map_err(|e| OtelError::Filter(e.to_string()))?;
    let file_layer = match cfg.file_format {
        LogFormat::Json => fmt::layer().json().with_writer(file).boxed(),
        LogFormat::Text => fmt::layer().with_ansi(false).with_writer(file).boxed(),
    };
    let stderr_layer = stderr.map(|w| fmt::layer().with_ansi(false).with_writer(w).boxed());
    Ok(Registry::default()
        .with(filter)
        .with(file_layer)
        .with(stderr_layer))
}

/// Installs the local log layers as the process-wide `tracing` subscriber and returns the guard (`serve` step 4,
/// spec 09 §10). Call it once per process; a second call fails with [`OtelError::AlreadyInitialized`].
pub fn init<F, E>(cfg: &LogConfig, file: F, stderr: Option<E>) -> Result<TelemetryGuard, OtelError>
where
    F: for<'w> MakeWriter<'w> + Send + Sync + 'static,
    E: for<'w> MakeWriter<'w> + Send + Sync + 'static,
{
    let sub = subscriber(cfg, file, stderr)?;
    tracing::subscriber::set_global_default(sub).map_err(|_| OtelError::AlreadyInitialized)?;
    Ok(TelemetryGuard { _private: () })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::Future;
    use std::io;
    use std::sync::{Arc, Mutex};
    use std::task::{Context, Poll, Waker};

    #[derive(Clone, Default)]
    struct Buf(Arc<Mutex<Vec<u8>>>);

    impl Buf {
        fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }

    impl io::Write for Buf {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(data);
            Ok(data.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl<'w> MakeWriter<'w> for Buf {
        type Writer = Buf;
        fn make_writer(&'w self) -> Buf {
            self.clone()
        }
    }

    fn cfg(filter: &str, file_format: LogFormat) -> LogConfig {
        LogConfig {
            filter: filter.to_owned(),
            file_format,
        }
    }

    fn emit() {
        tracing::info!(
            run_id = "01937a2e-0000-7000-8000-000000000003",
            "run started"
        );
        tracing::debug!("debug detail");
        tracing::warn!(target: "daromadar::audit", "chain head moved");
    }

    #[test]
    fn json_lines_at_the_configured_level() {
        let (file, err) = (Buf::default(), Buf::default());
        let sub = subscriber(
            &cfg("info", LogFormat::Json),
            file.clone(),
            Some(err.clone()),
        )
        .unwrap();
        tracing::subscriber::with_default(sub, emit);
        let lines: Vec<serde_json::Value> = file
            .text()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2, "debug is filtered out at info");
        assert_eq!(lines[0]["level"], "INFO");
        assert_eq!(lines[0]["fields"]["message"], "run started");
        assert_eq!(
            lines[0]["fields"]["run_id"],
            "01937a2e-0000-7000-8000-000000000003"
        );
        assert_eq!(lines[1]["level"], "WARN");
        assert_eq!(lines[1]["target"], "daromadar::audit");
        let human = err.text();
        assert!(human.contains("run started") && human.contains("chain head moved"));
        assert!(!human.contains("debug detail"));
        assert!(
            !human.trim_start().starts_with('{'),
            "stderr is the human format"
        );
    }

    #[test]
    fn directives_select_targets() {
        let file = Buf::default();
        let sub = subscriber(
            &cfg("warn,daromadar=debug", LogFormat::Json),
            file.clone(),
            None::<Buf>,
        )
        .unwrap();
        tracing::subscriber::with_default(sub, || {
            tracing::debug!(target: "daromadar::runtime", "kept");
            tracing::info!(target: "hyper", "dropped");
        });
        let text = file.text();
        assert_eq!(text.lines().count(), 1);
        assert!(text.contains("kept"));
    }

    #[test]
    fn text_file_format_and_no_stderr() {
        let file = Buf::default();
        let sub = subscriber(&cfg("debug", LogFormat::Text), file.clone(), None::<Buf>).unwrap();
        tracing::subscriber::with_default(sub, emit);
        let text = file.text();
        assert_eq!(text.lines().count(), 3);
        assert!(text.contains("debug detail"));
        assert!(text.lines().all(|l| !l.starts_with('{')));
    }

    #[test]
    fn invalid_filter_is_an_error() {
        let err = subscriber(&cfg("info,[", LogFormat::Json), Buf::default(), None::<Buf>)
            .err()
            .unwrap();
        assert!(matches!(err, OtelError::Filter(_)));
        assert!(err.to_string().starts_with("invalid log filter: "));
    }

    #[test]
    fn config_defaults_and_format_names() {
        assert_eq!(LogConfig::default(), cfg("info", LogFormat::Json));
        assert_eq!(
            serde_json::from_str::<LogFormat>("\"text\"").unwrap(),
            LogFormat::Text
        );
        assert_eq!(
            serde_json::from_str::<LogFormat>("\"json\"").unwrap(),
            LogFormat::Json
        );
        assert!(serde_json::from_str::<LogFormat>("\"xml\"").is_err());
    }

    #[test]
    fn init_installs_once_and_shutdown_returns_at_once() {
        let file = Buf::default();
        let guard = init(&LogConfig::default(), file.clone(), None::<Buf>).unwrap();
        tracing::info!("installed globally");
        assert!(file.text().contains("installed globally"));
        let again = init(&LogConfig::default(), Buf::default(), None::<Buf>);
        assert!(matches!(again, Err(OtelError::AlreadyInitialized)));
        assert_eq!(
            OtelError::AlreadyInitialized.to_string(),
            "logging is already initialised"
        );
        let mut fut = std::pin::pin!(guard.shutdown(Duration::from_secs(5)));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(
            matches!(fut.as_mut().poll(&mut cx), Poll::Ready(Ok(()))),
            "shutdown completes on its first poll"
        );
    }
}
