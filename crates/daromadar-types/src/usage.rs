//! Normalised token usage of one turn attempt: `Usage` and its helpers (spec 00 §15.3, spec 08 §13.3).
//!
//! One type for every consumer: providers produce it (spec 05 owns the per-vendor mapping into
//! [`RawUsage`]), policy budgets charge from it (spec 07), telemetry writes it to spans and
//! ClickHouse (spec 08), the runtime stores it in `daromadar.turns` (spec 13). Field names follow
//! the GenAI semantic conventions (`gen_ai.usage.cache_read.input_tokens`, …).
//!
//! Semantics after normalisation: `input_tokens` includes cache reads and cache writes;
//! `output_tokens` includes reasoning. Uncached input is derived, never stored:
//! `input − cache_read − cache_write`. Normalisation never invents a value: a field the vendor
//! does not report stays [`UsageSource::Unavailable`].
//!
//! ```
//! use daromadar_types::usage::{normalise, CacheAccounting, RawUsage, ReasoningAccounting, UsageSource};
//! // A vendor whose input count excludes the cache counts (normalised input = 10 + 70 + 20).
//! let raw = RawUsage { input: Some(10), cache_read: Some(70), cache_write: Some(20), output: Some(5), ..RawUsage::default() };
//! let u = normalise(&raw, CacheAccounting::InputExcludesCache, ReasoningAccounting::OutputIncludesReasoning, UsageSource::Reported);
//! assert_eq!(u.input_tokens.value, Some(100));
//! assert_eq!(u.uncached_input_tokens(), Some(10));
//! assert_eq!(u.reasoning_output_tokens.source, UsageSource::Unavailable);
//! assert_eq!(u.source(), UsageSource::Reported);
//! ```

use serde::{Deserialize, Serialize};

string_enum! {
    /// Where a usage value came from.
    #[derive(Default)]
    pub enum UsageSource {
        /// Taken from the vendor's final per-turn record.
        Reported => "reported",
        /// Computed: differenced cumulative counters, summed per-request records, or reconstructed.
        Derived => "derived",
        /// No value.
        #[default]
        Unavailable => "unavailable",
    }
}

/// One usage number with its source. Invariant: `value` is `None` exactly when `source` is
/// [`UsageSource::Unavailable`]. The constructors and deserialisation enforce it; code that sets
/// the public fields directly can check [`UsageField::is_consistent`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "UsageFieldRepr")]
pub struct UsageField {
    /// The number of tokens (or micro-dollars, or the context window size).
    pub value: Option<u64>,
    /// Where it came from.
    pub source: UsageSource,
}

/// A [`UsageField`] whose `value` and `source` disagree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("usage field: value must be absent exactly when source is unavailable")]
pub struct InconsistentUsageField;

#[derive(Deserialize)]
struct UsageFieldRepr {
    value: Option<u64>,
    source: UsageSource,
}

impl TryFrom<UsageFieldRepr> for UsageField {
    type Error = InconsistentUsageField;

    fn try_from(r: UsageFieldRepr) -> Result<Self, Self::Error> {
        UsageField::new(r.value, r.source)
    }
}

impl UsageField {
    /// No value.
    pub const UNAVAILABLE: UsageField = UsageField {
        value: None,
        source: UsageSource::Unavailable,
    };

    /// A value the vendor reported.
    pub const fn reported(value: u64) -> Self {
        Self {
            value: Some(value),
            source: UsageSource::Reported,
        }
    }

    /// A value daromadar computed.
    pub const fn derived(value: u64) -> Self {
        Self {
            value: Some(value),
            source: UsageSource::Derived,
        }
    }

    /// Checked constructor: `value` must be `None` exactly when `source` is `Unavailable`.
    pub fn new(value: Option<u64>, source: UsageSource) -> Result<Self, InconsistentUsageField> {
        let field = Self { value, source };
        if field.is_consistent() {
            Ok(field)
        } else {
            Err(InconsistentUsageField)
        }
    }

    /// `value` with `source`, or [`Self::UNAVAILABLE`] when `value` is `None` or `source` is
    /// `Unavailable`.
    const fn of(value: Option<u64>, source: UsageSource) -> Self {
        match (value, source) {
            (Some(_), UsageSource::Unavailable) | (None, _) => Self::UNAVAILABLE,
            (Some(_), _) => Self { value, source },
        }
    }

    /// `true` when the invariant holds.
    pub const fn is_consistent(&self) -> bool {
        self.value.is_none() == matches!(self.source, UsageSource::Unavailable)
    }
}

/// Normalised usage of one turn attempt (spec 08 §13.3).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    /// All input tokens, including cache reads and cache writes.
    pub input_tokens: UsageField,
    /// Input tokens read from the prompt cache (subset of `input_tokens`).
    pub cache_read_input_tokens: UsageField,
    /// Input tokens written to the prompt cache (subset of `input_tokens`).
    pub cache_write_input_tokens: UsageField,
    /// All output tokens, including reasoning.
    pub output_tokens: UsageField,
    /// Reasoning tokens (subset of `output_tokens`); unavailable when the vendor reports none.
    pub reasoning_output_tokens: UsageField,
    /// Total tokens as the vendor reports them.
    pub total_tokens: UsageField,
    /// List-price cost estimate in micro-USD; never billing data.
    pub cost_estimate_usd_micros: UsageField,
    /// The model's context window, when known.
    pub context_window: UsageField,
    /// The vendor's usage object(s), verbatim, for recomputation.
    pub raw: serde_json::Value,
}

impl Usage {
    fn fields(&self) -> [&UsageField; 8] {
        [
            &self.input_tokens,
            &self.cache_read_input_tokens,
            &self.cache_write_input_tokens,
            &self.output_tokens,
            &self.reasoning_output_tokens,
            &self.total_tokens,
            &self.cost_estimate_usd_micros,
            &self.context_window,
        ]
    }

    /// Record-level source (`turn.finished.usage.source`, ClickHouse `usage_source`):
    /// `Unavailable` if input and output are both unavailable; else `Derived` if any field with
    /// a value is derived; else `Reported`.
    pub fn source(&self) -> UsageSource {
        let unavailable = |f: &UsageField| f.source == UsageSource::Unavailable;
        if unavailable(&self.input_tokens) && unavailable(&self.output_tokens) {
            UsageSource::Unavailable
        } else if self
            .fields()
            .iter()
            .any(|f| f.value.is_some() && f.source == UsageSource::Derived)
        {
            UsageSource::Derived
        } else {
            UsageSource::Reported
        }
    }

    /// `input − cache_read − cache_write` (saturating at 0); `None` if input is unavailable. A
    /// missing cache field counts as 0.
    pub fn uncached_input_tokens(&self) -> Option<u64> {
        let input = self.input_tokens.value?;
        let read = self.cache_read_input_tokens.value.unwrap_or(0);
        let write = self.cache_write_input_tokens.value.unwrap_or(0);
        Some(input.saturating_sub(read).saturating_sub(write))
    }

    /// [`Self::uncached_input_tokens`] as a field: always `Derived` when input is known.
    pub fn uncached_input(&self) -> UsageField {
        UsageField::of(self.uncached_input_tokens(), UsageSource::Derived)
    }

    /// `true` when every field satisfies the [`UsageField`] invariant.
    pub fn is_consistent(&self) -> bool {
        self.fields().iter().all(|f| f.is_consistent())
    }
}

/// Whether a vendor's input count already includes the cache counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CacheAccounting {
    /// `input` includes cache reads and writes (normalised input = input).
    InputIncludesCache,
    /// `input` excludes them (normalised input = input + cache_read + cache_write).
    InputExcludesCache,
}

/// Whether a vendor's output count already includes reasoning tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReasoningAccounting {
    /// `output` includes reasoning (normalised output = output).
    OutputIncludesReasoning,
    /// `output` excludes it (normalised output = output + reasoning).
    OutputExcludesReasoning,
}

/// A vendor's usage numbers before normalisation (spec 05 maps each vendor's wire fields here).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RawUsage {
    /// Input tokens as the vendor counts them.
    pub input: Option<u64>,
    /// Cache-read input tokens.
    pub cache_read: Option<u64>,
    /// Cache-write (cache creation) input tokens.
    pub cache_write: Option<u64>,
    /// Output tokens as the vendor counts them.
    pub output: Option<u64>,
    /// Reasoning ("thinking") tokens.
    pub reasoning: Option<u64>,
    /// Total tokens.
    pub total: Option<u64>,
    /// Vendor-reported list-price estimate in micro-USD (for example claude `total_cost_usd`).
    pub cost_usd_micros: Option<u64>,
}

/// Converts a vendor's counts to the inclusive semantics of [`Usage`]; every present field gets
/// `source`. With `source = Unavailable` every field is unavailable. `context_window` is left
/// unavailable and `raw` is `null`: the caller sets both.
pub fn normalise(
    raw: &RawUsage,
    cache: CacheAccounting,
    reasoning: ReasoningAccounting,
    source: UsageSource,
) -> Usage {
    let input = match cache {
        CacheAccounting::InputIncludesCache => raw.input,
        CacheAccounting::InputExcludesCache => raw.input.map(|i| {
            i.saturating_add(raw.cache_read.unwrap_or(0))
                .saturating_add(raw.cache_write.unwrap_or(0))
        }),
    };
    let output = match reasoning {
        ReasoningAccounting::OutputIncludesReasoning => raw.output,
        ReasoningAccounting::OutputExcludesReasoning => raw
            .output
            .map(|o| o.saturating_add(raw.reasoning.unwrap_or(0))),
    };
    let f = |value| UsageField::of(value, source);
    Usage {
        input_tokens: f(input),
        cache_read_input_tokens: f(raw.cache_read),
        cache_write_input_tokens: f(raw.cache_write),
        output_tokens: f(output),
        reasoning_output_tokens: f(raw.reasoning),
        total_tokens: f(raw.total),
        cost_estimate_usd_micros: f(raw.cost_usd_micros),
        context_window: UsageField::UNAVAILABLE,
        raw: serde_json::Value::Null,
    }
}

/// The per-turn value from cumulative counters, field by field (`cost_usd_micros` included).
/// `None` if any field decreased (spec 05 §9.2 handles the counter reset). A field missing now is
/// missing in the result; a field missing before counts as 0.
pub fn delta(cumulative_now: &RawUsage, cumulative_prev: &RawUsage) -> Option<RawUsage> {
    fn d(now: Option<u64>, prev: Option<u64>) -> Result<Option<u64>, ()> {
        match now {
            None => Ok(None),
            Some(n) => n.checked_sub(prev.unwrap_or(0)).map(Some).ok_or(()),
        }
    }
    let (n, p) = (cumulative_now, cumulative_prev);
    Some(RawUsage {
        input: d(n.input, p.input).ok()?,
        cache_read: d(n.cache_read, p.cache_read).ok()?,
        cache_write: d(n.cache_write, p.cache_write).ok()?,
        output: d(n.output, p.output).ok()?,
        reasoning: d(n.reasoning, p.reasoning).ok()?,
        total: d(n.total, p.total).ok()?,
        cost_usd_micros: d(n.cost_usd_micros, p.cost_usd_micros).ok()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use CacheAccounting::*;
    use ReasoningAccounting::*;

    fn raw(
        input: Option<u64>,
        cr: Option<u64>,
        cw: Option<u64>,
        out: Option<u64>,
        reas: Option<u64>,
    ) -> RawUsage {
        RawUsage {
            input,
            cache_read: cr,
            cache_write: cw,
            output: out,
            reasoning: reas,
            total: None,
            cost_usd_micros: None,
        }
    }

    #[test]
    fn field_constructor_enforces_invariant() {
        assert_eq!(
            UsageField::new(Some(1), UsageSource::Reported),
            Ok(UsageField::reported(1))
        );
        assert_eq!(
            UsageField::new(None, UsageSource::Unavailable),
            Ok(UsageField::UNAVAILABLE)
        );
        assert_eq!(
            UsageField::new(None, UsageSource::Derived),
            Err(InconsistentUsageField)
        );
        assert_eq!(
            UsageField::new(Some(1), UsageSource::Unavailable),
            Err(InconsistentUsageField)
        );
        assert_eq!(UsageField::default(), UsageField::UNAVAILABLE);
        assert!(UsageField::derived(3).is_consistent());
        assert!(InconsistentUsageField.to_string().contains("unavailable"));
    }

    #[test]
    fn field_serde_enforces_invariant() {
        let json = serde_json::to_string(&UsageField::derived(7)).unwrap();
        assert_eq!(json, r#"{"value":7,"source":"derived"}"#);
        assert_eq!(
            serde_json::from_str::<UsageField>(&json).unwrap(),
            UsageField::derived(7)
        );
        assert!(
            serde_json::from_str::<UsageField>(r#"{"value":null,"source":"reported"}"#).is_err()
        );
        assert!(
            serde_json::from_str::<UsageField>(r#"{"value":1,"source":"unavailable"}"#).is_err()
        );
        assert_eq!(UsageSource::NAMES, ["reported", "derived", "unavailable"]);
    }

    /// Per-provider table (spec 08 §13.3): claude excludes cache and its output includes its
    /// `thinkingTokens`, codex includes cache and reasoning, agy's answer is a probe, `api:*`
    /// summed records are `Derived`.
    #[test]
    fn normalise_per_provider() {
        // claude: the `modelUsage` of probe PC-6 (claude 2.1.332, 2026-11-30, spec 05 §9.2):
        // inputTokens 34 excludes the cache counts, outputTokens 165 includes thinkingTokens 30
        let claude = normalise(
            &RawUsage {
                cost_usd_micros: Some(1_234),
                ..raw(Some(34), Some(2_450), Some(972), Some(165), Some(30))
            },
            InputExcludesCache,
            OutputIncludesReasoning,
            UsageSource::Reported,
        );
        assert_eq!(claude.input_tokens, UsageField::reported(3_456));
        assert_eq!(claude.cache_read_input_tokens, UsageField::reported(2_450));
        assert_eq!(claude.cache_write_input_tokens, UsageField::reported(972));
        assert_eq!(claude.output_tokens, UsageField::reported(165));
        assert_eq!(claude.reasoning_output_tokens, UsageField::reported(30));
        assert_eq!(claude.cost_estimate_usd_micros, UsageField::reported(1_234));
        assert_eq!(claude.uncached_input_tokens(), Some(34));
        assert_eq!(claude.source(), UsageSource::Reported);
        // a claude result whose models report no thinkingTokens: reasoning stays unavailable
        let claude_without_thinking = normalise(
            &raw(Some(34), Some(2_450), Some(972), Some(165), None),
            InputExcludesCache,
            OutputIncludesReasoning,
            UsageSource::Reported,
        );
        assert_eq!(
            claude_without_thinking.reasoning_output_tokens,
            UsageField::UNAVAILABLE
        );
        assert_eq!(
            claude_without_thinking.output_tokens,
            UsageField::reported(165)
        );

        // codex: input includes cached, output includes reasoning
        let codex = normalise(
            &raw(Some(1_000), Some(800), None, Some(300), Some(120)),
            InputIncludesCache,
            OutputIncludesReasoning,
            UsageSource::Derived,
        );
        assert_eq!(codex.input_tokens, UsageField::derived(1_000));
        assert_eq!(codex.output_tokens, UsageField::derived(300));
        assert_eq!(codex.reasoning_output_tokens, UsageField::derived(120));
        assert_eq!(codex.uncached_input_tokens(), Some(200));
        assert_eq!(codex.source(), UsageSource::Derived);

        // agy (one of the two probe outcomes): output excludes thinking tokens
        let agy = normalise(
            &RawUsage {
                total: Some(1_150),
                ..raw(Some(1_000), Some(100), None, Some(100), Some(50))
            },
            InputIncludesCache,
            OutputExcludesReasoning,
            UsageSource::Reported,
        );
        assert_eq!(agy.output_tokens, UsageField::reported(150));
        assert_eq!(agy.total_tokens, UsageField::reported(1_150));

        // api: summed per request records
        let api = normalise(
            &raw(Some(10), None, None, Some(2), None),
            InputIncludesCache,
            OutputExcludesReasoning,
            UsageSource::Derived,
        );
        assert_eq!(api.output_tokens, UsageField::derived(2));
        assert_eq!(api.uncached_input_tokens(), Some(10));
        assert!(api.is_consistent());
    }

    #[test]
    fn normalise_never_invents() {
        let u = normalise(
            &raw(None, Some(5), None, None, Some(2)),
            InputExcludesCache,
            OutputExcludesReasoning,
            UsageSource::Reported,
        );
        assert_eq!(u.input_tokens, UsageField::UNAVAILABLE);
        assert_eq!(u.output_tokens, UsageField::UNAVAILABLE);
        assert_eq!(u.cache_read_input_tokens, UsageField::reported(5));
        assert_eq!(u.source(), UsageSource::Unavailable);
        assert_eq!(u.uncached_input_tokens(), None);
        assert_eq!(u.uncached_input(), UsageField::UNAVAILABLE);
        assert_eq!(u.raw, serde_json::Value::Null);
        assert_eq!(u.context_window, UsageField::UNAVAILABLE);

        let none = normalise(
            &raw(Some(1), Some(1), Some(1), Some(1), Some(1)),
            InputIncludesCache,
            OutputIncludesReasoning,
            UsageSource::Unavailable,
        );
        assert_eq!(none, Usage::default());
        assert_eq!(none.source(), UsageSource::Unavailable);
    }

    #[test]
    fn uncached_input_saturates_and_is_derived() {
        let u = normalise(
            &raw(Some(10), Some(8), Some(8), Some(1), None),
            InputIncludesCache,
            OutputIncludesReasoning,
            UsageSource::Reported,
        );
        assert_eq!(u.uncached_input_tokens(), Some(0));
        assert_eq!(u.uncached_input(), UsageField::derived(0));
        // the derived helper value does not change the record source
        assert_eq!(u.source(), UsageSource::Reported);
    }

    #[test]
    fn source_rules() {
        let mut u = Usage {
            output_tokens: UsageField::reported(1),
            ..Usage::default()
        };
        assert_eq!(u.source(), UsageSource::Reported);
        u.context_window = UsageField::derived(200_000);
        assert_eq!(u.source(), UsageSource::Derived);
        u.output_tokens = UsageField::UNAVAILABLE;
        assert_eq!(u.source(), UsageSource::Unavailable);
        u.output_tokens = UsageField {
            value: None,
            source: UsageSource::Reported,
        };
        assert!(!u.is_consistent());
    }

    #[test]
    fn delta_of_cumulative_counters() {
        let prev = RawUsage {
            input: Some(100),
            output: Some(10),
            cost_usd_micros: Some(5),
            ..RawUsage::default()
        };
        let now = RawUsage {
            input: Some(150),
            output: Some(10),
            cache_read: Some(7),
            cost_usd_micros: Some(9),
            ..RawUsage::default()
        };
        assert_eq!(
            delta(&now, &prev),
            Some(RawUsage {
                input: Some(50),
                output: Some(0),
                cache_read: Some(7),
                cost_usd_micros: Some(4),
                ..RawUsage::default()
            })
        );
        let decreased = RawUsage {
            output: Some(9),
            ..now
        };
        assert_eq!(delta(&decreased, &prev), None);
        let cost_reset = RawUsage {
            cost_usd_micros: Some(1),
            ..now
        };
        assert_eq!(delta(&cost_reset, &prev), None);
        // a field missing now stays missing
        assert_eq!(
            delta(&RawUsage::default(), &prev),
            Some(RawUsage::default())
        );
    }

    /// Claude's token counts are cumulative across `--resume` (probe PC-7, claude 2.1.332,
    /// 2026-11-30; spec 05 §9.2 `CumulativeSession`): the delta of PC-7's `modelUsage` against
    /// PC-6's equals the turn's own `model_usage_since_last_result`.
    #[test]
    fn claude_resume_delta_is_the_turn() {
        let pc6 = raw(Some(34), Some(2_450), Some(972), Some(165), Some(30));
        let pc7 = raw(Some(68), Some(6_246), Some(1_169), Some(253), Some(30));
        let turn = delta(&pc7, &pc6);
        assert_eq!(
            turn,
            Some(raw(Some(34), Some(3_796), Some(197), Some(88), Some(0)))
        );
        let u = normalise(
            &turn.unwrap(),
            InputExcludesCache,
            OutputIncludesReasoning,
            UsageSource::Derived,
        );
        assert_eq!(u.input_tokens, UsageField::derived(4_027));
        assert_eq!(u.output_tokens, UsageField::derived(88));
        assert_eq!(u.reasoning_output_tokens, UsageField::derived(0));
        assert_eq!(u.source(), UsageSource::Derived);
        // a counter that went down is no delta (spec 05 §9.2 rule 2 takes the current value)
        assert_eq!(delta(&pc6, &pc7), None);
    }

    #[test]
    fn usage_serde_round_trip() {
        let mut u = normalise(
            &raw(Some(3), None, None, Some(4), None),
            InputIncludesCache,
            OutputIncludesReasoning,
            UsageSource::Reported,
        );
        u.raw = serde_json::json!({"input_tokens": 3});
        let json = serde_json::to_string(&u).unwrap();
        assert_eq!(serde_json::from_str::<Usage>(&json).unwrap(), u);
        let r = RawUsage {
            total: Some(1),
            ..RawUsage::default()
        };
        let json = serde_json::to_string(&r).unwrap();
        assert_eq!(serde_json::from_str::<RawUsage>(&json).unwrap(), r);
    }
}
