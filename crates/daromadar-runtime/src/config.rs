//! [`RuntimeConfig`]: the `daromadar.toml` tables that spec 12 §19 owns, plus `[daemon] max_concurrent_turns`.
//!
//! Durations are unit strings (`"20s"`, `"12h"`, `"0"` = off) parsed by [`daromadar_types::config`]; every table
//! uses `deny_unknown_fields`, so an unknown key stops the daemon with exit 78 (spec 10 §9.2). The daemon reads the
//! file, deserialises each table into its struct here, puts `[daemon] max_concurrent_turns` (spec 10 owns the table)
//! into [`RuntimeConfig::max_concurrent_turns`] and calls [`RuntimeConfig::validate`]. Every key parses from M2,
//! also the `[schedule]` and `[tribunal]` keys whose features arrive later, so the template of spec 10 §9.2 stays
//! valid.

use daromadar_types::config::DurationMs;
use serde::Deserialize;

string_enum! {
    /// What a cron tick does while an earlier run of its schedule is still going (spec 12 §9.2; `schedules.overlap`).
    pub enum Overlap {
        /// The tick is skipped.
        Skip => "skip",
        /// The tick waits for the earlier run (at most `max_queued` ticks).
        Queue => "queue",
        /// The tick starts its run at once.
        Allow => "allow",
    }
}

/// `[questions]`: `ask_user` expiry (spec 12 §8.1). Approval expiry is spec 07's `[approval]`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct QuestionsConfig {
    /// Deadline of a question of an interactive or API run; `"0"` = no deadline (default).
    pub ttl_interactive: DurationMs,
    /// Deadline of a question of a scheduled or followup run (default `"12h"`).
    pub ttl_unattended: DurationMs,
}

impl Default for QuestionsConfig {
    fn default() -> Self {
        Self {
            ttl_interactive: DurationMs::ZERO,
            ttl_unattended: DurationMs::from_ms(12 * 3_600_000),
        }
    }
}

/// `[context]`: context assembly (spec 12 §11).
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ContextConfig {
    /// Token share of block B3 (memory; empty until `m4-memory`).
    pub memory_tokens: u32,
    /// Characters of one tool result rendered in the history block B4.
    pub history_result_chars: u32,
    /// Turns that compaction never summarises.
    pub recent_turns_min: u32,
    /// Fraction of the context window at which compaction starts.
    pub compact_at: f64,
    /// Fraction of the context window compaction aims for.
    pub compact_to: f64,
    /// Tokens kept free for the model's answer.
    pub reserve_output_tokens: u32,
}

impl Default for ContextConfig {
    fn default() -> Self {
        Self {
            memory_tokens: 2000,
            history_result_chars: 2000,
            recent_turns_min: 4,
            compact_at: 0.6,
            compact_to: 0.4,
            reserve_output_tokens: 16000,
        }
    }
}

/// `[schedule]`: schedules and their ticks (spec 12 §9.2, §15; used from `m4-vault-wiring`).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ScheduleConfig {
    /// Shortest interval between two cron ticks (default `"5m"`).
    pub min_interval: DurationMs,
    /// Overlap rule of a schedule that names none (default `skip`).
    pub default_overlap: Overlap,
    /// Re-admission interval of a waiting tick under `queue` (default `"30s"`).
    pub queue_poll: DurationMs,
    /// Under `queue`, a tick whose queue position exceeds this is skipped (`queue_full`; default 10).
    pub max_queued: u32,
}

impl Default for ScheduleConfig {
    fn default() -> Self {
        Self {
            min_interval: DurationMs::from_ms(5 * 60_000),
            default_overlap: Overlap::Skip,
            queue_poll: DurationMs::from_ms(30_000),
            max_queued: 10,
        }
    }
}

/// `[tribunal]` (spec 12 §9.5; used from `m6-router`). Reviewers, quorum and timeout are `routing.toml`'s.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct TribunalConfig {
    /// Whether approvals of the listed actions get an advisory review (default `false`).
    pub enabled: bool,
    /// Cedar action names whose approvals get a review, e.g. `["http_mutate"]`.
    pub actions: Vec<String>,
}

/// `[runtime]` (spec 12 §10.3).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RuntimeSection {
    /// Interval of the periodic reconciler (default `"60s"`).
    pub reconcile_interval: DurationMs,
}

impl Default for RuntimeSection {
    fn default() -> Self {
        Self {
            reconcile_interval: DurationMs::from_ms(60_000),
        }
    }
}

/// The runtime's settings (spec 12 §19).
#[derive(Clone, Debug, PartialEq)]
pub struct RuntimeConfig {
    /// `[questions]`.
    pub questions: QuestionsConfig,
    /// `[context]`.
    pub context: ContextConfig,
    /// `[schedule]`.
    pub schedule: ScheduleConfig,
    /// `[tribunal]`.
    pub tribunal: TribunalConfig,
    /// `[runtime]`.
    pub runtime: RuntimeSection,
    /// `[daemon] max_concurrent_turns` (spec 10 §9.2 lists the key, spec 12 §19 owns its meaning): live turn
    /// attempts of `agent_run` runs across all runs; an integer of at least 1 (default 2).
    pub max_concurrent_turns: u32,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            questions: QuestionsConfig::default(),
            context: ContextConfig::default(),
            schedule: ScheduleConfig::default(),
            tribunal: TribunalConfig::default(),
            runtime: RuntimeSection::default(),
            max_concurrent_turns: Self::DEFAULT_MAX_CONCURRENT_TURNS,
        }
    }
}

/// A runtime setting outside its range (a configuration error, exit 78). Names the key, never a value.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("invalid configuration value: {key}")]
pub struct RuntimeConfigError {
    /// The dotted key, e.g. `daemon.max_concurrent_turns`.
    pub key: &'static str,
}

impl RuntimeConfig {
    /// The default of `[daemon] max_concurrent_turns`.
    pub const DEFAULT_MAX_CONCURRENT_TURNS: u32 = 2;

    /// Checks the ranges: `daemon.max_concurrent_turns ≥ 1` (spec 12 §19); `0 < context.compact_to <
    /// context.compact_at ≤ 1`, so compaction always shrinks the context; a non-zero `runtime.reconcile_interval`
    /// and `schedule.queue_poll`, because the reconciler and the tick queue are the wakers of waiting runs; and
    /// `schedule.max_queued ≥ 1`.
    pub fn validate(&self) -> Result<(), RuntimeConfigError> {
        let fail = |key| Err(RuntimeConfigError { key });
        if self.max_concurrent_turns < 1 {
            return fail("daemon.max_concurrent_turns");
        }
        let ctx = &self.context;
        if !(ctx.compact_at > 0.0 && ctx.compact_at <= 1.0) {
            return fail("context.compact_at");
        }
        if !(ctx.compact_to > 0.0 && ctx.compact_to < ctx.compact_at) {
            return fail("context.compact_to");
        }
        if self.runtime.reconcile_interval.is_zero() {
            return fail("runtime.reconcile_interval");
        }
        if self.schedule.queue_poll.is_zero() {
            return fail("schedule.queue_poll");
        }
        if self.schedule.max_queued < 1 {
            return fail("schedule.max_queued");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Default, Deserialize)]
    #[serde(deny_unknown_fields, default)]
    struct File {
        questions: QuestionsConfig,
        context: ContextConfig,
        schedule: ScheduleConfig,
        tribunal: TribunalConfig,
        runtime: RuntimeSection,
    }

    fn load(text: &str) -> Result<RuntimeConfig, String> {
        let f: File = toml::from_str(text).map_err(|e| e.to_string())?;
        Ok(RuntimeConfig {
            questions: f.questions,
            context: f.context,
            schedule: f.schedule,
            tribunal: f.tribunal,
            runtime: f.runtime,
            max_concurrent_turns: RuntimeConfig::DEFAULT_MAX_CONCURRENT_TURNS,
        })
    }

    #[test]
    fn spec_12_section_19_block_parses_to_the_defaults() {
        let text = r#"
            [questions]
            ttl_interactive = "0"
            ttl_unattended = "12h"

            [context]
            memory_tokens = 2000
            history_result_chars = 2000
            recent_turns_min = 4
            compact_at = 0.6
            compact_to = 0.4
            reserve_output_tokens = 16000

            [schedule]
            min_interval = "5m"
            default_overlap = "skip"
            queue_poll = "30s"
            max_queued = 10

            [tribunal]
            enabled = false
            actions = []

            [runtime]
            reconcile_interval = "60s"
        "#;
        let cfg = load(text).unwrap();
        assert_eq!(cfg, RuntimeConfig::default());
        assert_eq!(load("").unwrap(), RuntimeConfig::default());
        assert_eq!(cfg.validate(), Ok(()));
        assert_eq!(cfg.questions.ttl_unattended.as_ms(), 43_200_000);
        assert!(cfg.questions.ttl_interactive.is_zero());
        assert_eq!(cfg.schedule.min_interval.as_ms(), 300_000);
        assert_eq!(cfg.runtime.reconcile_interval.as_ms(), 60_000);
    }

    #[test]
    fn unknown_keys_and_bad_values_are_refused() {
        assert!(load("[runtime]\nreconcile_interval_ms = 5\n").is_err());
        assert!(load("[questions]\nttl = \"1h\"\n").is_err());
        assert!(load("[schedule]\ndefault_overlap = \"sometimes\"\n").is_err());
        assert!(load("[runtime]\nreconcile_interval = \"soon\"\n").is_err());
        let cfg = load("[schedule]\ndefault_overlap = \"queue\"\n[tribunal]\nenabled = true\nactions = [\"http_mutate\"]\n")
            .unwrap();
        assert_eq!(cfg.schedule.default_overlap, Overlap::Queue);
        assert_eq!(cfg.tribunal.actions, ["http_mutate"]);
    }

    #[test]
    fn ranges_are_checked() {
        let bad = |edit: fn(&mut RuntimeConfig)| {
            let mut cfg = RuntimeConfig::default();
            edit(&mut cfg);
            cfg.validate().unwrap_err().key
        };
        assert_eq!(
            bad(|c| c.max_concurrent_turns = 0),
            "daemon.max_concurrent_turns"
        );
        assert_eq!(bad(|c| c.context.compact_at = 0.0), "context.compact_at");
        assert_eq!(bad(|c| c.context.compact_at = 1.5), "context.compact_at");
        assert_eq!(
            bad(|c| c.context.compact_at = f64::NAN),
            "context.compact_at"
        );
        assert_eq!(bad(|c| c.context.compact_to = 0.6), "context.compact_to");
        assert_eq!(bad(|c| c.context.compact_to = 0.0), "context.compact_to");
        assert_eq!(
            bad(|c| c.runtime.reconcile_interval = DurationMs::ZERO),
            "runtime.reconcile_interval"
        );
        assert_eq!(
            bad(|c| c.schedule.queue_poll = DurationMs::ZERO),
            "schedule.queue_poll"
        );
        assert_eq!(bad(|c| c.schedule.max_queued = 0), "schedule.max_queued");
        assert_eq!(
            RuntimeConfigError {
                key: "context.compact_to"
            }
            .to_string(),
            "invalid configuration value: context.compact_to"
        );
        let mut ok = RuntimeConfig::default();
        ok.context.compact_at = 1.0;
        assert_eq!(ok.validate(), Ok(()));
    }

    #[test]
    fn overlap_round_trips() {
        assert_string_enums!(Overlap);
    }
}
