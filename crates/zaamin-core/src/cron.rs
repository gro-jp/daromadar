//! Cron schedules: expressions, misfire policy and tick planning (spec 01 §12).
//!
//! Only this module touches croner (features `std`, `jiff`) and jiff's tz database (bundled; the host zone is never
//! read).
//!
//! # Evaluation
//!
//! croner matches the pattern against the *wall clock* (a `jiff::civil::DateTime`, which has no time zone), and
//! this module maps each matching wall-clock time to an instant with zaamin's DST rule:
//!
//! - an unambiguous local time is that instant;
//! - a local time inside a spring-forward gap (it does not exist) fires at the first instant after the gap, the
//!   transition itself; several gap times collapse into that one tick;
//! - a local time inside an autumn overlap (it exists twice) fires once, at its first (earlier) occurrence.
//!
//! croner 5's own zoned search differs for interval patterns (it fires both halves of an overlap and skips gap
//! times instead of moving them to the gap end), so the adapter does not use it; the `probe_*` tests record
//! croner's native behaviour.
//!
//! The mapping is monotone in wall-clock order, so both directions reduce to one croner search from an anchor:
//! the wall-clock time of the instant, except when the instant lies in the *later* half of an overlap, where every
//! local time up to the end of the repeated range already fired in the earlier half and the anchor is that end.
//! `latest_at_or_before` uses croner's backward search (`find_previous_occurrence`) rather than the bounded
//! forward walk of the spec's fallback.
//!
//! Ticks are whole seconds; millisecond inputs are floored to the second (`div_euclid`).

use std::fmt;

use croner::Cron;
use croner::parser::{CronParser, Seconds, Year};
use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::{AmbiguousOffset, Offset, TimeZone};
use serde::{Deserialize, Serialize};

use crate::error::ZaaminError;
use crate::ids::{RunId, ScheduleId, validate_workflow_name};
use crate::limits::{MAX_SCHEDULE_NAME_BYTES, RESERVED_KEY_PREFIX};
use crate::state::str_enum;

/// Upper bound on the number of tick values one `plan_ticks` walk visits.
pub const TICK_WALK_CAP: u64 = 100_000;

/// What to do with ticks that were missed (the worker was down or the schedule was disabled).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MisfirePolicy {
    /// Fire the latest due tick only if it is within `misfire_grace_ms` of now.
    Skip,
    /// Fire the latest due tick.
    #[default]
    RunOnce,
    /// Fire the first `max_catchup` due ticks.
    RunAll,
}

str_enum!(MisfirePolicy, "misfire_policy", { Skip => "skip", RunOnce => "run_once", RunAll => "run_all" });

/// A schedule as given by the embedding application; upserted by `name`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleSpec {
    /// Unique name, 1..=256 bytes (the embedding application namespaces it).
    pub name: String,
    /// Cron expression (croner syntax: 5 fields, or 6 with a leading seconds field; no year field).
    pub cron_expr: String,
    /// IANA time-zone name, e.g. `Europe/Berlin`, `UTC`.
    pub time_zone: String,
    /// Workflow to start.
    pub workflow_name: String,
    /// Version to start; `None` = the current version at tick time.
    pub workflow_version: Option<u32>,
    /// Input of every run.
    pub input: serde_json::Value,
    /// Priority of every run.
    pub priority: i16,
    /// Misfire policy (default `RunOnce`).
    pub misfire_policy: MisfirePolicy,
    /// Grace window of `Skip` (default 60 s).
    pub misfire_grace_ms: u64,
    /// Upper bound of ticks fired by `RunAll`, 1..=10 000 (default 100).
    pub max_catchup: u32,
    /// Whether ticks are materialized.
    pub enabled: bool,
    /// Labels of every run.
    pub labels: serde_json::Value,
}

impl ScheduleSpec {
    /// A spec with the defaults of spec 01 §12: priority 0, `RunOnce`, 60 s grace, `max_catchup` 100, enabled,
    /// current version, labels `{}`.
    #[must_use]
    pub fn new(
        name: impl Into<String>,
        cron_expr: impl Into<String>,
        time_zone: impl Into<String>,
        workflow_name: impl Into<String>,
        input: serde_json::Value,
    ) -> Self {
        Self {
            name: name.into(),
            cron_expr: cron_expr.into(),
            time_zone: time_zone.into(),
            workflow_name: workflow_name.into(),
            workflow_version: None,
            input,
            priority: 0,
            misfire_policy: MisfirePolicy::RunOnce,
            misfire_grace_ms: 60_000,
            max_catchup: 100,
            enabled: true,
            labels: serde_json::json!({}),
        }
    }

    /// The store's checks of a schedule given in stored form: [`ScheduleSpec::validate`], and the input against the
    /// limit of run inputs, `payload_max`.
    pub fn validate_for(&self, payload_max: u32) -> Result<(), ZaaminError> {
        self.validate()?;
        crate::limits::check_payload("input", &self.input, payload_max)
    }

    /// The spec with its input and labels in stored form ([`crate::limits::normalize_json`]).
    #[must_use]
    pub fn normalized(mut self) -> Self {
        crate::limits::normalize_json(&mut self.input);
        crate::limits::normalize_json(&mut self.labels);
        self
    }

    /// Checks the field ranges (name length, workflow name, version 1..=`WorkflowKey::MAX_VERSION`, `max_catchup` 1..=10 000, grace fits
    /// `i64`), that the input and labels can be stored ([`crate::limits::check_storable`]: no U+0000, bounded
    /// nesting; they become every tick run's input and labels) and that the expression and zone parse.
    pub fn validate(&self) -> Result<(), ZaaminError> {
        if !(1..=MAX_SCHEDULE_NAME_BYTES).contains(&self.name.len()) || self.name.contains('\0') {
            return Err(ZaaminError::InvalidSchedule { field: "name" });
        }
        validate_workflow_name(&self.workflow_name)?;
        if self
            .workflow_version
            .is_some_and(|v| !(1..=crate::ids::WorkflowKey::MAX_VERSION).contains(&v))
        {
            return Err(ZaaminError::InvalidSchedule {
                field: "workflow_version",
            });
        }
        if !(1..=10_000).contains(&self.max_catchup) {
            return Err(ZaaminError::InvalidSchedule {
                field: "max_catchup",
            });
        }
        if i64::try_from(self.misfire_grace_ms).is_err() {
            return Err(ZaaminError::InvalidSchedule {
                field: "misfire_grace_ms",
            });
        }
        crate::limits::check_storable("input", &self.input)?;
        crate::limits::check_storable("labels", &self.labels)?;
        CronExpr::parse(&self.cron_expr, &self.time_zone).map(|_| ())
    }
}

/// A stored schedule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduleRecord {
    /// Stable id (kept across upserts of the same name).
    pub schedule_id: ScheduleId,
    /// The spec as last upserted.
    pub spec: ScheduleSpec,
    /// Next tick to materialize; `None` when the expression has no future tick.
    pub next_tick_ms: Option<i64>,
    /// Latest fired tick.
    pub last_tick_ms: Option<i64>,
    /// Ticks skipped by the misfire policy so far.
    pub skipped_ticks: u64,
    /// Store time of creation.
    pub created_at_ms: i64,
    /// Store time of the last update.
    pub updated_at_ms: i64,
    /// The stored row cannot be read (after an upgrade, or a change behind the store's back): its expression or zone
    /// does not parse, or a field of `spec` does not and holds its default here. It never fires. `list_schedules`
    /// shows it, so that the owner can switch it off, save it again under its name, or delete it.
    pub unreadable: bool,
}

/// One tick turned into a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FiredTick {
    /// Tick time.
    pub tick_ms: i64,
    /// The run: created now, or already present with this schedule and tick.
    pub run_id: RunId,
    /// False when the tick's run already existed.
    pub created: bool,
}

/// What one materialization transaction did for one schedule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TickReport {
    /// The schedule.
    pub schedule_id: ScheduleId,
    /// Ticks fired, in order.
    pub fired: Vec<FiredTick>,
    /// Ticks skipped by the misfire policy.
    pub skipped: u64,
    /// The schedule's new `next_tick_ms`.
    pub next_tick_ms: Option<i64>,
    /// The skip count is a lower bound (the walk hit [`TICK_WALK_CAP`]; logged as `cron_skip_count_saturated`).
    pub saturated: bool,
    /// The schedule was left due and not advanced: its workflow is not registered, its row cannot be read, or
    /// [`TickReport::blocked_by`].
    pub left_due: bool,
    /// A run that is not this tick's (another schedule, another tick, or none) has the key of a tick to fire. Keys
    /// of that form are reserved, so such a row was not written through the store.
    pub blocked_by: Option<RunId>,
}

impl TickReport {
    /// The report of a schedule whose row cannot be read ([`ScheduleRecord::unreadable`]): it is left due at
    /// `next_tick_ms`.
    #[must_use]
    pub fn unreadable(schedule_id: ScheduleId, next_tick_ms: Option<i64>) -> Self {
        Self::left(schedule_id, next_tick_ms, None)
    }

    /// Logs the report of an unreadable row (event `cron_schedule_unreadable`, by schedule id only).
    pub fn log_unreadable(&self) {
        tracing::error!(
            event = "cron_schedule_unreadable",
            schedule_id = %self.schedule_id,
            "zaamin schedule left due: its row cannot be read; switch it off, save it again under its name, or delete it"
        );
    }

    /// The report of a schedule that was left due at `next_tick_ms`, with the run in the way, if that is the reason.
    /// Logs it.
    #[must_use]
    pub fn not_fired(
        schedule_id: ScheduleId,
        next_tick_ms: Option<i64>,
        blocked_by: Option<RunId>,
    ) -> Self {
        match blocked_by {
            Some(run_id) => tracing::error!(
                event = "cron_tick_key_taken",
                schedule_id = %schedule_id,
                run_id = %run_id,
                "zaamin schedule left due: a run that is not its tick has the tick's key"
            ),
            None => tracing::info!(
                schedule_id = %schedule_id,
                "zaamin schedule left due: workflow not registered"
            ),
        }
        Self::left(schedule_id, next_tick_ms, blocked_by)
    }

    fn left(schedule_id: ScheduleId, next_tick_ms: Option<i64>, blocked_by: Option<RunId>) -> Self {
        Self {
            schedule_id,
            fired: Vec::new(),
            skipped: 0,
            next_tick_ms,
            saturated: false,
            left_due: true,
            blocked_by,
        }
    }
}

/// The idempotency key of the run materialized for one tick: `cron:{schedule_id}:{tick_ms}` (spec 01 §12, G9).
///
/// At most 63 bytes, so it always passes `limits::validate_idempotency_key`. Callers cannot enqueue under it
/// ([`crate::limits::RESERVED_KEY_PREFIX`]).
#[must_use]
pub fn tick_idempotency_key(schedule_id: &ScheduleId, tick_ms: i64) -> String {
    format!("{RESERVED_KEY_PREFIX}{schedule_id}:{tick_ms}")
}

/// A parsed cron expression in a time zone.
///
/// DST rules (spec 01 §12): a local time that does not exist (spring gap) fires at the first instant after the
/// gap; a repeated local time (autumn overlap) fires once, at its first occurrence. Equality compares the
/// expression and zone texts.
#[derive(Clone)]
pub struct CronExpr {
    expr: String,
    time_zone: String,
    cron: Cron,
    tz: TimeZone,
}

impl fmt::Debug for CronExpr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CronExpr")
            .field("expr", &self.expr)
            .field("time_zone", &self.time_zone)
            .finish_non_exhaustive()
    }
}

impl PartialEq for CronExpr {
    fn eq(&self, other: &Self) -> bool {
        self.expr == other.expr && self.time_zone == other.time_zone
    }
}

impl Eq for CronExpr {}

/// Where a croner search around one instant starts on the wall clock.
struct Anchor {
    /// The wall-clock time.
    civil: DateTime,
    /// The instant lies in the later half of an overlap and `civil` is the end of the repeated range.
    fold_end: bool,
}

impl CronExpr {
    /// Parses `expr` in the IANA zone `time_zone` (`InvalidCron` / `InvalidTimeZone`).
    ///
    /// Accepted syntax is croner's: 5 fields (`min hour dom month dow`) or 6 with a leading seconds field, the
    /// `@hourly`-style nicknames, `L`, `#`, `W`; day-of-month and day-of-week combine with OR (Vixie cron). A year
    /// field is not accepted. The zone comes from jiff's bundled tz database.
    pub fn parse(expr: &str, time_zone: &str) -> Result<Self, ZaaminError> {
        let cron = CronParser::builder()
            .seconds(Seconds::Optional)
            .year(Year::Disallowed)
            .build()
            .parse(expr)
            .map_err(|_| ZaaminError::InvalidCron)?;
        let tz = TimeZone::get(time_zone).map_err(|_| ZaaminError::InvalidTimeZone)?;
        Ok(Self {
            expr: expr.to_owned(),
            time_zone: time_zone.to_owned(),
            cron,
            tz,
        })
    }

    /// The expression text.
    #[must_use]
    pub fn expr(&self) -> &str {
        &self.expr
    }

    /// The zone name.
    #[must_use]
    pub fn time_zone(&self) -> &str {
        &self.time_zone
    }

    /// The first tick strictly greater than `after_ms`, or `None` (no further tick within croner's search range,
    /// up to year 5000).
    #[must_use]
    pub fn next_after(&self, after_ms: i64) -> Option<i64> {
        let anchor = self.anchor(after_ms)?;
        // In the later half of an overlap the end of the repeated range is the first local time that can still
        // fire after the instant, so it is included; otherwise the anchor itself is the instant (or earlier).
        let civil = self
            .cron
            .find_next_occurrence(&anchor.civil, anchor.fold_end)
            .ok()?;
        self.instant_ms(civil)
    }

    /// The greatest tick `<= t_ms`, or `None`.
    #[must_use]
    pub fn latest_at_or_before(&self, t_ms: i64) -> Option<i64> {
        let anchor = self.anchor(t_ms)?;
        // Every local time before the end of an overlap fired in its earlier half, which precedes the instant.
        let civil = self
            .cron
            .find_previous_occurrence(&anchor.civil, !anchor.fold_end)
            .ok()?;
        self.instant_ms(civil)
    }

    /// The search anchor of the instant `ms` (floored to the second).
    fn anchor(&self, ms: i64) -> Option<Anchor> {
        let ts = Timestamp::from_second(ms.div_euclid(1_000)).ok()?;
        let offset = self.tz.to_offset(ts);
        let civil = offset.to_datetime(ts);
        if let AmbiguousOffset::Fold { before, after } =
            self.tz.to_ambiguous_timestamp(civil).offset()
            && offset == after
            && before != after
            && let Some(end) = self.fold_end(ts, before)
        {
            return Some(Anchor {
                civil: end,
                fold_end: true,
            });
        }
        Some(Anchor {
            civil,
            fold_end: false,
        })
    }

    /// The wall-clock end of the repeated range whose later half holds `ts`: the transition read with the offset
    /// in force before it.
    fn fold_end(&self, ts: Timestamp, before: Offset) -> Option<DateTime> {
        // `preceding` yields transitions strictly before its argument; `ts` may be the transition itself.
        let probe = Timestamp::from_second(ts.as_second().checked_add(1)?).ok()?;
        let transition = self.tz.preceding(probe).next()?;
        Some(before.to_datetime(transition.timestamp()))
    }

    /// The instant at which the matching wall-clock time `civil` fires (module docs: DST rule).
    fn instant_ms(&self, civil: DateTime) -> Option<i64> {
        let ts = match self.tz.to_ambiguous_timestamp(civil).offset() {
            AmbiguousOffset::Unambiguous { offset } => offset.to_timestamp(civil).ok()?,
            // `before` is the larger offset, so it gives the earlier of the two instants.
            AmbiguousOffset::Fold { before, .. } => before.to_timestamp(civil).ok()?,
            // Read with the offset after the gap, `civil` lands before the transition; the next transition is
            // the first instant after the gap.
            AmbiguousOffset::Gap { after, .. } => {
                let probe = after.to_timestamp(civil).ok()?;
                self.tz.following(probe).next()?.timestamp()
            }
        };
        Some(ts.as_millisecond())
    }
}

/// The result of planning one schedule's due ticks.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TickPlan {
    /// Ticks to fire, ascending.
    pub fire: Vec<i64>,
    /// Due ticks not fired (`n_due − fire.len()`; a lower bound when the walk saturated).
    pub skipped: u64,
    /// `next_after(now)`.
    pub next_tick_ms: Option<i64>,
    /// The walk hit [`TICK_WALK_CAP`] before passing now: `skipped` is a lower bound (copied into
    /// [`TickReport::saturated`]).
    pub saturated: bool,
}

impl TickPlan {
    /// The maximum fired tick (`$latest_fired` of the materialization update), or `None` when none fired.
    #[must_use]
    pub fn latest_fired(&self) -> Option<i64> {
        self.fire.iter().copied().max()
    }

    /// The schedule's new `last_tick_ms`: `COALESCE($latest_fired, previous)`, so a `Skip` beyond grace keeps the
    /// previous value.
    #[must_use]
    pub fn last_tick_ms(&self, previous: Option<i64>) -> Option<i64> {
        self.latest_fired().or(previous)
    }
}

/// Plans the due ticks of a schedule (spec 01 §12): walk `t = next_tick_ms, next_after(t), …` while `t <= now`
/// (at most [`TICK_WALK_CAP`] values), then `Skip` fires the latest due tick iff within `grace_ms`, `RunOnce`
/// fires the latest due tick, `RunAll` fires the first `max_catchup`.
///
/// The latest due tick is the last walked one, or `latest_at_or_before(now)` when the walk stopped early; it is
/// never a stale tick. `skipped = n_due − fire.len()` and `next_tick_ms = next_after(now)`. When the walk saturates,
/// `n_due` counts the walked ticks plus the known-due tick after them and the latest tick (a lower bound), and the
/// event `cron_skip_count_saturated` is logged. A schedule that is not due (`next_tick_ms > now`) gets an empty
/// plan that keeps `next_tick_ms`.
#[must_use]
pub fn plan_ticks(
    expr: &CronExpr,
    next_tick_ms: i64,
    now_ms: i64,
    policy: MisfirePolicy,
    grace_ms: u64,
    max_catchup: u32,
) -> TickPlan {
    let plan = plan_with(
        |t| expr.next_after(t),
        |t| expr.latest_at_or_before(t),
        Window {
            next_tick_ms,
            now_ms,
            policy,
            grace_ms,
            max_catchup,
            cap: TICK_WALK_CAP,
        },
    );
    log_saturation(expr, &plan, next_tick_ms, now_ms);
    plan
}

/// Logs `cron_skip_count_saturated` once for a plan whose walk hit [`TICK_WALK_CAP`] (spec 01 §12). Returns whether
/// it logged.
fn log_saturation(expr: &CronExpr, plan: &TickPlan, next_tick_ms: i64, now_ms: i64) -> bool {
    if plan.saturated {
        tracing::warn!(
            event = "cron_skip_count_saturated",
            cron_expr = expr.expr(),
            time_zone = expr.time_zone(),
            next_tick_ms,
            now_ms,
            skipped_lower_bound = plan.skipped,
            "cron catch-up walk hit TICK_WALK_CAP; skip count is a lower bound"
        );
    }
    plan.saturated
}

/// The inputs of one plan besides the tick functions.
#[derive(Debug, Clone, Copy)]
struct Window {
    next_tick_ms: i64,
    now_ms: i64,
    policy: MisfirePolicy,
    grace_ms: u64,
    max_catchup: u32,
    cap: u64,
}

/// `plan_ticks` over arbitrary tick functions and walk cap (the cap is a parameter so tests reach it cheaply).
fn plan_with(
    next_after: impl Fn(i64) -> Option<i64>,
    latest_at_or_before: impl Fn(i64) -> Option<i64>,
    w: Window,
) -> TickPlan {
    let now = w.now_ms;
    let head_cap = usize::try_from(w.max_catchup).unwrap_or(usize::MAX);
    let mut head: Vec<i64> = Vec::new();
    let mut walked: u64 = 0;
    let mut last: Option<i64> = None;
    let mut cursor = Some(w.next_tick_ms);
    while let Some(t) = cursor {
        if t > now || walked >= w.cap {
            break;
        }
        walked += 1;
        if head.len() < head_cap {
            head.push(t);
        }
        last = Some(t);
        cursor = next_after(t);
    }
    let Some(last) = last else {
        return TickPlan {
            fire: Vec::new(),
            skipped: 0,
            next_tick_ms: Some(w.next_tick_ms),
            saturated: false,
        };
    };
    // The walk stopped early iff the tick after the last walked one is still due.
    let pending = cursor.filter(|&c| c <= now);
    let (t_latest, n_due) = match pending {
        None => (last, walked),
        Some(c) => {
            let latest = latest_at_or_before(now).map_or(c, |l| l.max(c));
            (latest, walked + 1 + u64::from(latest > c))
        }
    };
    let fire = match w.policy {
        MisfirePolicy::Skip => {
            if i128::from(now) - i128::from(t_latest) <= i128::from(w.grace_ms) {
                vec![t_latest]
            } else {
                Vec::new()
            }
        }
        MisfirePolicy::RunOnce => vec![t_latest],
        MisfirePolicy::RunAll => head,
    };
    let fired = u64::try_from(fire.len()).unwrap_or(u64::MAX);
    TickPlan {
        skipped: n_due.saturating_sub(fired),
        next_tick_ms: next_after(now),
        saturated: pending.is_some(),
        fire,
    }
}

#[cfg(test)]
mod tests {
    use std::str::FromStr as _;

    use jiff::ZonedDateTime;

    use super::*;

    const MIN: i64 = 60_000;
    const HOUR: i64 = 60 * MIN;

    /// Milliseconds of an RFC 3339 timestamp (`2026-03-08T03:00:00-04:00`).
    fn ms(s: &str) -> i64 {
        Timestamp::from_str(s).unwrap().as_millisecond()
    }

    fn cron(expr: &str, tz: &str) -> CronExpr {
        CronExpr::parse(expr, tz).unwrap()
    }

    /// `n` consecutive ticks after `from_ms` (exclusive).
    fn ticks_after(c: &CronExpr, from_ms: i64, n: usize) -> Vec<i64> {
        let mut out = Vec::with_capacity(n);
        let mut t = from_ms;
        for _ in 0..n {
            t = c.next_after(t).unwrap();
            out.push(t);
        }
        out
    }

    fn plan(
        c: &CronExpr,
        next: i64,
        now: i64,
        policy: MisfirePolicy,
        grace_ms: u64,
        max_catchup: u32,
    ) -> TickPlan {
        plan_ticks(c, next, now, policy, grace_ms, max_catchup)
    }

    #[test]
    fn spec_defaults_and_validation() {
        let s = ScheduleSpec::new(
            "daily",
            "0 9 * * *",
            "Europe/Berlin",
            "agent_run",
            serde_json::json!({}),
        );
        assert_eq!(
            (
                s.misfire_policy,
                s.misfire_grace_ms,
                s.max_catchup,
                s.enabled
            ),
            (MisfirePolicy::RunOnce, 60_000, 100, true)
        );
        assert_eq!(s.validate(), Ok(()));
        let bad = |f: fn(&mut ScheduleSpec)| {
            let mut x = s.clone();
            f(&mut x);
            x.validate()
        };
        assert_eq!(
            bad(|x| x.name.clear()),
            Err(ZaaminError::InvalidSchedule { field: "name" })
        );
        assert_eq!(
            bad(|x| x.workflow_name = "Bad".into()),
            Err(ZaaminError::InvalidName {
                what: "workflow_name"
            })
        );
        assert_eq!(
            bad(|x| x.workflow_version = Some(0)),
            Err(ZaaminError::InvalidSchedule {
                field: "workflow_version"
            })
        );
        assert_eq!(
            bad(|x| x.workflow_version = Some(crate::ids::WorkflowKey::MAX_VERSION + 1)),
            Err(ZaaminError::InvalidSchedule {
                field: "workflow_version"
            })
        );
        assert_eq!(
            bad(|x| x.max_catchup = 0),
            Err(ZaaminError::InvalidSchedule {
                field: "max_catchup"
            })
        );
        assert_eq!(
            bad(|x| x.max_catchup = 10_001),
            Err(ZaaminError::InvalidSchedule {
                field: "max_catchup"
            })
        );
        assert_eq!(
            bad(|x| x.misfire_grace_ms = u64::MAX),
            Err(ZaaminError::InvalidSchedule {
                field: "misfire_grace_ms"
            })
        );
        assert_eq!(
            bad(|x| x.name = "a\0b".into()),
            Err(ZaaminError::InvalidSchedule { field: "name" })
        );
        assert_eq!(
            bad(|x| x.input = serde_json::json!({"k": "a\0"})),
            Err(ZaaminError::NulCharacter { what: "input" })
        );
        assert_eq!(
            bad(|x| x.labels = serde_json::json!({"k\0": 1})),
            Err(ZaaminError::NulCharacter { what: "labels" })
        );
        assert_eq!(
            bad(|x| x.cron_expr = "61 * * * *".into()),
            Err(ZaaminError::InvalidCron)
        );
        assert_eq!(
            bad(|x| x.time_zone = "Mars/Olympus_Mons".into()),
            Err(ZaaminError::InvalidTimeZone)
        );
        assert_eq!(
            MisfirePolicy::parse("run_all").unwrap(),
            MisfirePolicy::RunAll
        );
        assert_eq!(MisfirePolicy::default(), MisfirePolicy::RunOnce);
        assert_eq!(MisfirePolicy::ALL.len(), 3);
    }

    #[test]
    fn parse_accepts_croner_syntax_and_keeps_texts() {
        for expr in [
            "* * * * *",
            "*/15 9-17 * * MON-FRI",
            "0 0 L * *",
            "0 12 * * 5#2",
            "*/10 * * * * *",
            "@hourly",
            "@daily",
        ] {
            let c = cron(expr, "UTC");
            assert_eq!((c.expr(), c.time_zone()), (expr, "UTC"));
        }
        let c = cron("0 9 * * *", "Europe/Berlin");
        assert_eq!(c, c.clone());
        assert_ne!(c, cron("0 9 * * *", "UTC"));
        assert_ne!(c, cron("0 10 * * *", "Europe/Berlin"));
        let dbg = format!("{c:?}");
        assert!(dbg.contains("0 9 * * *") && dbg.contains("Europe/Berlin"));
    }

    #[test]
    fn parse_errors() {
        for expr in [
            "",
            "   ",
            "* * *",
            "* * * *",
            "60 * * * *",
            "* 24 * * *",
            "* * 32 * *",
            "* * * 13 *",
            "* * * * 8",
            "0 0 0 1 1 * 2027", // 7 fields: year is disallowed
            "every minute",
            "*/0 * * * *",
        ] {
            assert_eq!(
                CronExpr::parse(expr, "UTC"),
                Err(ZaaminError::InvalidCron),
                "{expr:?}"
            );
        }
        for tz in [
            "",
            "Mars/Olympus_Mons",
            "Europe/Nowhere",
            "+05:00",
            "EST5EDT,M3.2.0,M11.1.0",
        ] {
            assert_eq!(
                CronExpr::parse("* * * * *", tz),
                Err(ZaaminError::InvalidTimeZone),
                "{tz:?}"
            );
        }
        // A bad expression is reported before a bad zone.
        assert_eq!(
            CronExpr::parse("nope", "Nowhere"),
            Err(ZaaminError::InvalidCron)
        );
    }

    #[test]
    fn next_after_is_strictly_greater() {
        let c = cron("*/5 * * * *", "UTC");
        let t0 = ms("2026-01-01T00:00:00Z");
        assert_eq!(c.next_after(t0), Some(t0 + 5 * MIN));
        assert_eq!(c.next_after(t0 - 1), Some(t0));
        assert_eq!(c.next_after(t0 + 1), Some(t0 + 5 * MIN));
        assert_eq!(c.next_after(t0 + 5 * MIN - 1), Some(t0 + 5 * MIN));
        // Before the epoch: flooring to the second keeps `> after`.
        assert_eq!(cron("* * * * *", "UTC").next_after(-1), Some(0));
        assert_eq!(cron("* * * * *", "UTC").next_after(-MIN - 1), Some(-MIN));
        // Seconds field.
        let s = cron("*/10 * * * * *", "UTC");
        assert_eq!(s.next_after(t0), Some(t0 + 10_000));
        assert_eq!(s.next_after(t0 + 9_999), Some(t0 + 10_000));
        // Every value is a whole second and matches the expression in its zone.
        let b = cron("30 9 * * MON", "Europe/Berlin");
        assert_eq!(
            ticks_after(&b, ms("2026-11-30T12:00:00Z"), 2),
            [
                ms("2026-12-07T09:30:00+01:00"),
                ms("2026-12-14T09:30:00+01:00")
            ]
        );
    }

    #[test]
    fn latest_at_or_before_greatest_tick() {
        let c = cron("*/5 * * * *", "UTC");
        let t0 = ms("2026-01-01T00:00:00Z");
        assert_eq!(
            c.latest_at_or_before(t0),
            Some(t0),
            "exact tick returns itself"
        );
        assert_eq!(c.latest_at_or_before(t0 + 1), Some(t0));
        assert_eq!(c.latest_at_or_before(t0 + 5 * MIN - 1), Some(t0));
        assert_eq!(c.latest_at_or_before(t0 - 1), Some(t0 - 5 * MIN));
        assert_eq!(cron("* * * * *", "UTC").latest_at_or_before(-1), Some(-MIN));
        let d = cron("0 9 * * *", "Asia/Tokyo");
        assert_eq!(
            d.latest_at_or_before(ms("2026-06-01T08:59:59.999+09:00")),
            Some(ms("2026-05-31T09:00:00+09:00"))
        );
        // Agrees with the forward iteration: latest(next_after(t) - 1) is the tick at or before t.
        let h = cron("17 */3 * * *", "America/New_York");
        let mut t = ms("2026-10-31T00:00:00Z");
        for _ in 0..40 {
            let n = h.next_after(t).unwrap();
            assert_eq!(h.latest_at_or_before(n), Some(n));
            assert_eq!(h.next_after(h.latest_at_or_before(n - 1).unwrap()), Some(n));
            t = n;
        }
    }

    #[test]
    fn never_matching_and_out_of_range() {
        let feb30 = cron("0 0 30 2 *", "UTC");
        assert_eq!(feb30.next_after(ms("2026-01-01T00:00:00Z")), None);
        assert_eq!(feb30.latest_at_or_before(ms("2026-01-01T00:00:00Z")), None);
        let c = cron("* * * * *", "UTC");
        assert_eq!(c.next_after(i64::MAX), None);
        assert_eq!(c.latest_at_or_before(i64::MIN), None);
        // croner searches up to year 5000.
        assert_eq!(c.next_after(ms("5000-12-31T23:59:00Z")), None);
    }

    #[test]
    fn dst_gap_new_york_2026_03_08() {
        // 02:00 EST jumps to 03:00 EDT (07:00Z); local 02:00..03:00 does not exist.
        let gap_end = ms("2026-03-08T03:00:00-04:00");
        // A fixed time inside the gap fires at the first instant after the gap.
        let fixed = cron("30 2 * * *", "America/New_York");
        assert_eq!(
            ticks_after(&fixed, ms("2026-03-07T00:00:00-05:00"), 3),
            [
                ms("2026-03-07T02:30:00-05:00"),
                gap_end,
                ms("2026-03-09T02:30:00-04:00")
            ]
        );
        assert_eq!(fixed.latest_at_or_before(gap_end), Some(gap_end));
        assert_eq!(
            fixed.latest_at_or_before(gap_end - 1),
            Some(ms("2026-03-07T02:30:00-05:00"))
        );
        assert_eq!(fixed.latest_at_or_before(gap_end + HOUR), Some(gap_end));
        // Interval jobs: every gap time collapses into one tick at the gap end, fired once.
        let half = cron("*/30 * * * *", "America/New_York");
        assert_eq!(
            ticks_after(&half, ms("2026-03-08T01:00:00-05:00"), 3),
            [
                ms("2026-03-08T01:30:00-05:00"),
                gap_end,
                ms("2026-03-08T03:30:00-04:00")
            ]
        );
        let quarter = cron("15,45 * * * *", "America/New_York");
        assert_eq!(
            ticks_after(&quarter, ms("2026-03-08T01:30:00-05:00"), 3),
            [
                ms("2026-03-08T01:45:00-05:00"),
                gap_end,
                ms("2026-03-08T03:15:00-04:00")
            ]
        );
        assert_eq!(
            quarter.latest_at_or_before(gap_end + 10 * MIN),
            Some(gap_end)
        );
        assert_eq!(
            quarter.latest_at_or_before(gap_end - 1),
            Some(ms("2026-03-08T01:45:00-05:00"))
        );
        // Europe/Berlin, 2026-03-29: 02:00 CET jumps to 03:00 CEST.
        let berlin = cron("30 2 * * *", "Europe/Berlin");
        assert_eq!(
            berlin.next_after(ms("2026-03-28T03:00:00+01:00")),
            Some(ms("2026-03-29T03:00:00+02:00"))
        );
    }

    #[test]
    fn dst_overlap_new_york_2026_11_01() {
        // 02:00 EDT falls back to 01:00 EST (06:00Z); local 01:00..02:00 happens twice.
        let first_0130 = ms("2026-11-01T01:30:00-04:00");
        let second_0130 = ms("2026-11-01T01:30:00-05:00");
        let fixed = cron("30 1 * * *", "America/New_York");
        assert_eq!(
            ticks_after(&fixed, ms("2026-10-31T12:00:00-04:00"), 3),
            [
                first_0130,
                ms("2026-11-02T01:30:00-05:00"),
                ms("2026-11-03T01:30:00-05:00")
            ]
        );
        // From inside the later half, the repeated time is not fired again.
        assert_eq!(
            fixed.next_after(second_0130 - 1),
            Some(ms("2026-11-02T01:30:00-05:00"))
        );
        assert_eq!(
            fixed.next_after(ms("2026-11-01T01:00:00-05:00")),
            Some(ms("2026-11-02T01:30:00-05:00"))
        );
        assert_eq!(fixed.latest_at_or_before(second_0130), Some(first_0130));
        assert_eq!(fixed.latest_at_or_before(first_0130), Some(first_0130));
        assert_eq!(
            fixed.latest_at_or_before(first_0130 - 1),
            Some(ms("2026-10-31T01:30:00-04:00"))
        );
        // Interval jobs fire each repeated local time once, in the earlier half.
        let half = cron("*/30 * * * *", "America/New_York");
        assert_eq!(
            ticks_after(&half, ms("2026-11-01T00:15:00-04:00"), 5),
            [
                ms("2026-11-01T00:30:00-04:00"),
                ms("2026-11-01T01:00:00-04:00"),
                first_0130,
                ms("2026-11-01T02:00:00-05:00"),
                ms("2026-11-01T02:30:00-05:00"),
            ]
        );
        assert_eq!(
            half.next_after(ms("2026-11-01T01:00:00-05:00")),
            Some(ms("2026-11-01T02:00:00-05:00"))
        );
        assert_eq!(
            half.latest_at_or_before(ms("2026-11-01T01:59:59-05:00")),
            Some(first_0130)
        );
        assert_eq!(
            half.latest_at_or_before(ms("2026-11-01T02:00:00-05:00")),
            Some(ms("2026-11-01T02:00:00-05:00"))
        );
        let hourly = cron("0 * * * *", "America/New_York");
        assert_eq!(
            ticks_after(&hourly, ms("2026-11-01T00:00:00-04:00"), 2),
            [
                ms("2026-11-01T01:00:00-04:00"),
                ms("2026-11-01T02:00:00-05:00")
            ]
        );
    }

    /// Probes of croner 5 (spec 01 §12). They pin croner's native zoned behaviour; if croner changes, these fail
    /// and the adapter's reason is re-checked. The adapter's own behaviour is in the `dst_*` tests.
    #[test]
    fn probe_croner_native_behaviour() {
        let ny = TimeZone::get("America/New_York").unwrap();
        let zoned = |s: &str| {
            Timestamp::from_str(s)
                .unwrap()
                .to_zoned_datetime(ny.clone())
        };
        let at = |z: ZonedDateTime| z.timestamp().as_millisecond();
        // 5 fields, optional seconds, and a backward search.
        let parser = CronParser::builder()
            .seconds(Seconds::Optional)
            .year(Year::Disallowed)
            .build();
        let half = parser.parse("*/30 * * * *").unwrap();
        assert!(parser.parse("0 */30 * * * *").is_ok());
        assert!(parser.parse("0 0 0 1 1 * 2027").is_err());
        let prev = half
            .find_previous_occurrence(&zoned("2026-01-01T00:10:00Z"), true)
            .unwrap();
        assert_eq!(at(prev), ms("2026-01-01T00:00:00Z"));
        // Overlap: croner fires an interval job on both halves (zaamin fires once).
        let n = half
            .find_next_occurrence(&zoned("2026-11-01T01:30:00-04:00"), false)
            .unwrap();
        assert_eq!(at(n), ms("2026-11-01T01:00:00-05:00"));
        // Overlap: a fixed-time job fires once, in the earlier half (same as zaamin).
        let fixed = parser.parse("30 1 * * *").unwrap();
        let n = fixed
            .find_next_occurrence(&zoned("2026-11-01T00:00:00-04:00"), false)
            .unwrap();
        assert_eq!(at(n), ms("2026-11-01T01:30:00-04:00"));
        // Gap: a fixed-time job moves to the gap end (same as zaamin).
        let gap = parser.parse("30 2 * * *").unwrap();
        let n = gap
            .find_next_occurrence(&zoned("2026-03-08T00:00:00-05:00"), false)
            .unwrap();
        assert_eq!(at(n), ms("2026-03-08T03:00:00-04:00"));
        // Gap: an interval job's gap times are skipped (zaamin fires them once at the gap end).
        let quarter = parser.parse("15,45 * * * *").unwrap();
        let n = quarter
            .find_next_occurrence(&zoned("2026-03-08T01:45:00-05:00"), false)
            .unwrap();
        assert_eq!(at(n), ms("2026-03-08T03:15:00-04:00"));
    }

    #[test]
    fn tick_key_and_last_tick_coalesce() {
        let id = ScheduleId(uuid::Uuid::from_u128(
            0x0190_0000_0000_7000_8000_0000_0000_0001,
        ));
        let key = tick_idempotency_key(&id, 1_767_225_600_000);
        assert_eq!(
            key,
            "cron:01900000-0000-7000-8000-000000000001:1767225600000"
        );
        let longest = tick_idempotency_key(&id, i64::MIN);
        assert!(longest.len() <= 63);
        assert!(crate::limits::validate_idempotency_key(&longest).is_ok());
        let none = TickPlan::default();
        assert_eq!(
            (none.latest_fired(), none.last_tick_ms(Some(5))),
            (None, Some(5))
        );
        let some = TickPlan {
            fire: vec![10, 30, 20],
            ..TickPlan::default()
        };
        assert_eq!(
            (some.latest_fired(), some.last_tick_ms(Some(5))),
            (Some(30), Some(30))
        );
        assert_eq!(some.last_tick_ms(None), Some(30));
    }

    // ---- plan_ticks ----

    const ALL_POLICIES: [MisfirePolicy; 3] = [
        MisfirePolicy::Skip,
        MisfirePolicy::RunOnce,
        MisfirePolicy::RunAll,
    ];

    #[test]
    fn plan_not_due_keeps_next_tick() {
        let c = cron("* * * * *", "UTC");
        let t0 = ms("2026-01-01T00:00:00Z");
        for p in ALL_POLICIES {
            assert_eq!(
                plan(&c, t0, t0 - 1, p, 60_000, 100),
                TickPlan {
                    fire: vec![],
                    skipped: 0,
                    next_tick_ms: Some(t0),
                    saturated: false
                }
            );
        }
    }

    #[test]
    fn plan_no_misfire() {
        let c = cron("* * * * *", "UTC");
        let t0 = ms("2026-01-01T00:00:00Z");
        for now in [t0, t0 + 5_000] {
            for p in ALL_POLICIES {
                assert_eq!(
                    plan(&c, t0, now, p, 60_000, 100),
                    TickPlan {
                        fire: vec![t0],
                        skipped: 0,
                        next_tick_ms: Some(t0 + MIN),
                        saturated: false
                    },
                    "{p:?} now={now}"
                );
            }
        }
    }

    #[test]
    fn plan_inside_grace() {
        // Three minutely ticks due, the latest 30 s ago (grace 60 s).
        let c = cron("* * * * *", "UTC");
        let t0 = ms("2026-01-01T00:00:00Z");
        let now = t0 + 2 * MIN + 30_000;
        let next = Some(t0 + 3 * MIN);
        let skip = plan(&c, t0, now, MisfirePolicy::Skip, 60_000, 100);
        assert_eq!(
            skip,
            TickPlan {
                fire: vec![t0 + 2 * MIN],
                skipped: 2,
                next_tick_ms: next,
                saturated: false
            }
        );
        assert_eq!(plan(&c, t0, now, MisfirePolicy::RunOnce, 60_000, 100), skip);
        assert_eq!(
            plan(&c, t0, now, MisfirePolicy::RunAll, 60_000, 100),
            TickPlan {
                fire: vec![t0, t0 + MIN, t0 + 2 * MIN],
                skipped: 0,
                next_tick_ms: next,
                saturated: false
            }
        );
        // The grace bound is inclusive.
        let edge = plan(&c, t0, t0 + 60_000 - 1, MisfirePolicy::Skip, 59_999, 100);
        assert_eq!(edge.fire, vec![t0]);
        let zero_grace = plan(&c, t0, t0, MisfirePolicy::Skip, 0, 100);
        assert_eq!(zero_grace.fire, vec![t0]);
    }

    #[test]
    fn plan_beyond_grace() {
        // Hourly; due H0, H1, H2; the latest 30 min ago (grace 60 s).
        let c = cron("0 * * * *", "UTC");
        let h0 = ms("2026-01-01T00:00:00Z");
        let now = h0 + 2 * HOUR + 30 * MIN;
        let next = Some(h0 + 3 * HOUR);
        assert_eq!(
            plan(&c, h0, now, MisfirePolicy::Skip, 60_000, 100),
            TickPlan {
                fire: vec![],
                skipped: 3,
                next_tick_ms: next,
                saturated: false
            }
        );
        assert_eq!(
            plan(&c, h0, now, MisfirePolicy::RunOnce, 60_000, 100),
            TickPlan {
                fire: vec![h0 + 2 * HOUR],
                skipped: 2,
                next_tick_ms: next,
                saturated: false
            }
        );
        assert_eq!(
            plan(&c, h0, now, MisfirePolicy::RunAll, 60_000, 100),
            TickPlan {
                fire: vec![h0, h0 + HOUR, h0 + 2 * HOUR],
                skipped: 0,
                next_tick_ms: next,
                saturated: false
            }
        );
        // Skip beyond grace fires nothing, so last_tick_ms keeps its previous value.
        let p = plan(&c, h0, now, MisfirePolicy::Skip, 60_000, 100);
        assert_eq!(p.last_tick_ms(Some(h0 - HOUR)), Some(h0 - HOUR));
    }

    #[test]
    fn plan_more_than_max_catchup_fires_true_latest() {
        // 250 missed minutely ticks t_0..t_249; now is 10 s after t_249; only t_249 is within the 60 s grace.
        let c = cron("* * * * *", "UTC");
        let t0 = ms("2026-01-01T00:00:00Z");
        let t = |i: i64| t0 + i * MIN;
        let now = t(249) + 10_000;
        let next = Some(t(250));
        for p in [MisfirePolicy::RunOnce, MisfirePolicy::Skip] {
            assert_eq!(
                plan(&c, t0, now, p, 60_000, 100),
                TickPlan {
                    fire: vec![t(249)],
                    skipped: 249,
                    next_tick_ms: next,
                    saturated: false
                },
                "{p:?} fires t_249, not t_99"
            );
        }
        let all = plan(&c, t0, now, MisfirePolicy::RunAll, 60_000, 100);
        assert_eq!(all.fire, (0..100).map(t).collect::<Vec<_>>());
        assert_eq!(
            (all.skipped, all.next_tick_ms, all.saturated),
            (150, next, false)
        );
        // Skip beyond grace with more than max_catchup: nothing fires, every due tick is skipped.
        let late = plan(&c, t0, now, MisfirePolicy::Skip, 5_000, 100);
        assert_eq!((late.fire.len(), late.skipped), (0, 250));
        // max_catchup = 1 with RunAll fires the oldest only.
        let one = plan(&c, t0, now, MisfirePolicy::RunAll, 60_000, 1);
        assert_eq!((one.fire, one.skipped), (vec![t0], 249));
    }

    #[test]
    fn plan_misfire_after_long_sleep() {
        // Daily 09:00 Berlin; the worker was down for about 400 days.
        let c = cron("0 9 * * *", "Europe/Berlin");
        let first = ms("2025-01-01T09:00:00+01:00");
        let now = ms("2026-02-05T10:00:00+01:00");
        let latest = ms("2026-02-05T09:00:00+01:00");
        let n_due = 401_u64; // 2025-01-01 ..= 2026-02-05
        let once = plan(&c, first, now, MisfirePolicy::RunOnce, 60_000, 100);
        assert_eq!(once.fire, vec![latest]);
        assert_eq!(once.skipped, n_due - 1);
        assert_eq!(once.next_tick_ms, Some(ms("2026-02-06T09:00:00+01:00")));
        let skip = plan(&c, first, now, MisfirePolicy::Skip, 60_000, 100);
        assert_eq!((skip.fire.len(), skip.skipped), (0, n_due));
        let all = plan(&c, first, now, MisfirePolicy::RunAll, 60_000, 100);
        assert_eq!(all.fire.len(), 100);
        assert_eq!(all.fire[0], first);
        assert_eq!(all.fire, ticks_after(&c, first - 1, 100));
        assert_eq!(all.skipped, n_due - 100);
        // Ticks crossed DST without drifting (summer ticks are 07:00Z).
        assert!(all.fire.contains(&ms("2025-04-01T09:00:00+02:00")));
    }

    #[test]
    fn plan_walk_cap_saturates() {
        // Same 250 missed minutely ticks, walk cap 10.
        let c = cron("* * * * *", "UTC");
        let t0 = ms("2026-01-01T00:00:00Z");
        let t = |i: i64| t0 + i * MIN;
        let now = t(249) + 10_000;
        let window = |policy, max_catchup| Window {
            next_tick_ms: t0,
            now_ms: now,
            policy,
            grace_ms: 60_000,
            max_catchup,
            cap: 10,
        };
        let run = |policy, max_catchup| {
            plan_with(
                |x| c.next_after(x),
                |x| c.latest_at_or_before(x),
                window(policy, max_catchup),
            )
        };
        // n_due lower bound = 10 walked + t_10 (known due) + t_249 (latest_at_or_before(now)).
        let once = run(MisfirePolicy::RunOnce, 100);
        assert_eq!(
            once,
            TickPlan {
                fire: vec![t(249)],
                skipped: 11,
                next_tick_ms: Some(t(250)),
                saturated: true
            }
        );
        assert_eq!(run(MisfirePolicy::Skip, 100), once);
        let all = run(MisfirePolicy::RunAll, 100);
        assert_eq!(all.fire, (0..10).map(t).collect::<Vec<_>>());
        assert_eq!((all.skipped, all.saturated), (2, true));
        let all5 = run(MisfirePolicy::RunAll, 5);
        assert_eq!((all5.fire.len(), all5.skipped), (5, 7));
        // When the walked successor is itself the latest due tick, it is counted once.
        let exact = plan_with(
            |x| c.next_after(x),
            |x| c.latest_at_or_before(x),
            Window {
                now_ms: t(10),
                ..window(MisfirePolicy::RunOnce, 100)
            },
        );
        assert_eq!(
            (exact.fire, exact.skipped, exact.saturated),
            (vec![t(10)], 10, true)
        );
        // Exactly `cap` due ticks: the walk finishes, nothing saturates.
        let full = plan_with(
            |x| c.next_after(x),
            |x| c.latest_at_or_before(x),
            Window {
                now_ms: t(9) + 1,
                ..window(MisfirePolicy::RunOnce, 100)
            },
        );
        assert_eq!(
            (full.fire, full.skipped, full.saturated),
            (vec![t(9)], 9, false)
        );
        // A latest_at_or_before that fails falls back to the known-due successor.
        let fallback = plan_with(
            |x| c.next_after(x),
            |_| None,
            window(MisfirePolicy::RunOnce, 100),
        );
        assert_eq!((fallback.fire, fallback.skipped), (vec![t(10)], 10));
    }

    #[test]
    fn saturation_is_logged_only_for_saturated_plans() {
        let c = cron("* * * * *", "UTC");
        let saturated = TickPlan {
            fire: vec![1],
            skipped: TICK_WALK_CAP,
            next_tick_ms: Some(2),
            saturated: true,
        };
        assert!(log_saturation(&c, &saturated, 0, 1));
        assert!(!log_saturation(&c, &TickPlan::default(), 0, 1));
    }

    mod slow {
        use super::*;

        #[test]
        fn plan_ticks_hits_tick_walk_cap() {
            // A per-second schedule 100 001 s behind: the real walk stops at TICK_WALK_CAP values.
            let c = cron("* * * * * *", "UTC");
            let t0 = ms("2026-01-01T00:00:00Z");
            let cap = i64::try_from(TICK_WALK_CAP).unwrap();
            let now = t0 + (cap + 5) * 1_000 + 500;
            let p = plan(&c, t0, now, MisfirePolicy::RunOnce, 60_000, 100);
            let latest = t0 + (cap + 5) * 1_000;
            assert_eq!(p.fire, vec![latest]);
            assert!(p.saturated);
            assert_eq!(p.skipped, TICK_WALK_CAP + 1);
            assert_eq!(p.next_tick_ms, Some(latest + 1_000));
        }
    }

    #[test]
    fn plan_fired_ticks_precede_next_tick() {
        let c = cron("*/7 * * * *", "America/New_York");
        let start = ms("2026-10-31T22:00:00-04:00");
        let now = ms("2026-11-01T03:00:00-05:00");
        for p in ALL_POLICIES {
            let plan = plan(&c, c.next_after(start).unwrap(), now, p, 3_600_000, 10_000);
            let next = plan.next_tick_ms.unwrap();
            assert!(next > now);
            assert!(plan.fire.iter().all(|&f| f <= now && f < next));
            assert!(plan.fire.windows(2).all(|w| w[0] < w[1]), "{p:?} ascending");
        }
        // RunAll fires exactly the forward iteration.
        let all = plan(
            &c,
            c.next_after(start).unwrap(),
            now,
            MisfirePolicy::RunAll,
            0,
            10_000,
        );
        let mut expect = Vec::new();
        let mut t = start;
        while let Some(n) = c.next_after(t).filter(|&n| n <= now) {
            expect.push(n);
            t = n;
        }
        assert_eq!(all.fire, expect);
        assert_eq!(all.skipped, 0);
    }
}
